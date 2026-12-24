//! The display map: document lines ↔ visual rows ↔ cells.
//!
//! Without wrap a line is one row and row ↔ line is the identity. With
//! wrap, a [`WrapMap`] counts rows per line and [`wrap::rows`] finds where
//! a line's rows start. Positions on screen are (visual row, display
//! column): a row's display column 0 is its left edge, its continuation
//! indent is added, and the cells within come from [`cells`].
//!
//! Every query takes the document text; line text is borrowed from the
//! rope (it nearly always sits in one leaf). Lines longer than
//! [`limits::COLUMN_INDEX_BYTES`] never get copied whole on a query: a
//! [`ColumnIndex`] (built on first need, kept for a handful of lines)
//! starts every walk at a checkpoint and only the window from it is read,
//! and their wrap rows are measured on a worker and kept the same way (for
//! at least every long line shown); until they are in, stand-in rows split
//! the line's columns evenly over its counted rows.
//!
//! An inline view (a code block inside rendered Markdown) maps only the
//! document lines of its range; line numbers stay document lines.
//!
//! **Phantom rows.** Rows can sit above a document line without being part
//! of the text (an inline git diff's deleted lines): [`Phantoms`] keeps
//! them sparsely, as (line, rows) pairs in line order with running totals,
//! so a text without them pays nothing, and every row ↔ line query adds
//! one binary search over the pairs to the wrap map's. [`DisplayMap::row_of`]
//! and [`DisplayMap::line_of`] keep meaning the text's rows (a phantom row
//! reads as its line's first text row); [`DisplayMap::slot`] tells them
//! apart, and [`DisplayMap::top_of`] / [`DisplayMap::span_of`] count a
//! line's rows from its first phantom, which is what the scroll anchor
//! names.
//!
//! **Folds.** A fold hides the lines under a shown header line (see
//! `fold.rs` for which lines fold): folds are (header, last hidden line)
//! pairs by header, nested ones kept, and their hidden lines merge into
//! runs. One Fenwick tree over the runs sums, per run, the lines from the
//! previous run's first line to its own, the rows it hides (its lines'
//! wrap rows and the phantom rows above them) and the folds hanging in
//! it, which are kept relative to its first line: finding a line's run is
//! one walk down the tree, and the runs below an edit move with one
//! update, however many there are. A text without folds pays one
//! emptiness check per query. A hidden line has no rows:
//! [`DisplayMap::row_of`] and [`DisplayMap::point`] put it at its header's
//! last row (its end), [`DisplayMap::slot`] never returns it. Folds follow
//! edits by line ([`DisplayMap::splice`]): an edit above shifts them, one
//! within the hidden lines resizes them, one of the header line alone
//! keeps them on what is left of it, and one crossing a fold's edge drops
//! it. An edit's runs and folds change in place while none comes or goes;
//! from the first splice of an edit that adds or drops one, the index is
//! rebuilt once for all of the edit's splices ([`DisplayMap::splice_all`]).

use std::ops::Range;

use stencil_textbuf::Rope;

use super::{
	cells::{self, ColumnIndex},
	wrap::{self, RowStart, WrapMap, WrapMode},
};
use crate::{document::Splice, limits};

/// Long lines whose column index or wrap rows are kept (at least).
const KEEP: usize = 16;

/// A few per-line values for long lines, most recently used last.
#[derive(Debug)]
struct Keep<T> {
	/// (document line, value).
	items: Vec<(usize, T)>,
	/// Most values kept (never below [`KEEP`]).
	cap:   usize,
}

impl<T> Default for Keep<T> {
	fn default() -> Self {
		Self { items: Vec::new(), cap: KEEP }
	}
}

impl<T> Keep<T> {
	/// The value for `line`.
	fn get(&self, line: usize) -> Option<&T> {
		self.items.iter().find(|(l, _)| *l == line).map(|(_, v)| v)
	}

	/// Whether a value for `line` is kept, making it the most recently used.
	fn touch(&mut self, line: usize) -> bool {
		let Some(i) = self.items.iter().position(|(l, _)| *l == line) else {
			return false;
		};
		self.items[i..].rotate_left(1);
		true
	}

	/// Keeps at least `n` values (never fewer than [`KEEP`]), dropping the
	/// least recently used past it.
	fn set_cap(&mut self, n: usize) {
		self.cap = n.max(KEEP);
		let over = self.items.len().saturating_sub(self.cap);
		self.items.drain(..over);
	}

	/// Stores `value` for `line`, dropping the least recently used past the
	/// cap.
	fn put(&mut self, line: usize, value: T) {
		self.items.retain(|(l, _)| *l != line);
		let over = (self.items.len() + 1).saturating_sub(self.cap);
		self.items.drain(..over);
		self.items.push((line, value));
	}

	/// Lines `at..at + removed` became `inserted` lines: their values go,
	/// later lines shift.
	fn splice(&mut self, at: usize, removed: usize, inserted: usize) {
		self.items.retain(|(l, _)| *l < at || *l >= at + removed);
		for (l, _) in &mut self.items {
			if *l >= at + removed {
				*l = *l + inserted - removed;
			}
		}
	}

	/// Forgets everything.
	fn clear(&mut self) {
		self.items.clear();
	}
}

/// Phantom rows above document lines (see the module docs).
#[derive(Debug, Default)]
struct Phantoms {
	/// (document line, rows above it), by line, no line twice, no zero rows.
	at:     Vec<(usize, u32)>,
	/// Rows of the pairs before each index (`at.len() + 1` entries).
	before: Vec<u64>,
}

impl Phantoms {
	/// Total phantom rows.
	fn total(&self) -> u64 {
		self.before.last().copied().unwrap_or(0)
	}

	/// The phantoms of `(line, rows)` pairs in line order (zero counts
	/// skipped, a line named twice adds up).
	fn build(rows: impl IntoIterator<Item = (usize, u32)>) -> Self {
		let mut at: Vec<(usize, u32)> = Vec::new();
		for (line, n) in rows {
			if n == 0 {
				continue;
			}
			match at.last_mut() {
				Some(last) if last.0 == line => last.1 += n,
				_ => at.push((line, n)),
			}
		}
		let mut before = Vec::with_capacity(at.len() + 1);
		let mut sum = 0u64;
		before.push(0);
		for &(_, n) in &at {
			sum += u64::from(n);
			before.push(sum);
		}
		Self { at, before }
	}

	/// Phantom rows above lines before `line`, and above `line` itself.
	fn upto(&self, line: usize) -> (u64, u32) {
		let i = self.at.partition_point(|&(l, _)| l < line);
		let own = self
			.at
			.get(i)
			.filter(|&&(l, _)| l == line)
			.map_or_default(|&(_, n)| n);
		(self.before.get(i).copied().unwrap_or(0), own)
	}
}

/// What fold runs add up to (a node of the [`Folds`] tree).
#[derive(Clone, Copy, Debug, Default)]
struct Sum {
	/// Lines from line 0 to the last run's first line (the runs' gaps).
	lines: usize,
	/// Rows hidden.
	rows:  u64,
	/// Folds hanging in the runs.
	folds: usize,
}

impl Sum {
	/// `self + other`, wrapping (the tree adds a change as a difference).
	const fn plus(self, other: Self) -> Self {
		Self {
			lines: self.lines.wrapping_add(other.lines),
			rows:  self.rows.wrapping_add(other.rows),
			folds: self.folds.wrapping_add(other.folds),
		}
	}

	/// `self − other`, wrapping.
	const fn minus(self, other: Self) -> Self {
		Self {
			lines: self.lines.wrapping_sub(other.lines),
			rows:  self.rows.wrapping_sub(other.rows),
			folds: self.folds.wrapping_sub(other.folds),
		}
	}
}

/// One run of hidden lines in the [`Folds`] index.
#[derive(Clone, Copy, Debug)]
struct Run {
	/// Its part of the sums: the lines from the previous run's first line
	/// (line 0 for the first run) to its own, the rows it hides (its text
	/// rows and the phantom rows above them), the folds hanging in it.
	sum:  Sum,
	/// Hidden lines past its first (it hides `first..=first + span`).
	span: usize,
}

impl Run {
	/// The run `span` lays out, after a run starting at line `prev` (0:
	/// none).
	const fn of(span: Span, prev: usize) -> Self {
		Self {
			sum:  Sum { lines: span.first - prev, rows: span.rows, folds: span.folds },
			span: span.last - span.first,
		}
	}
}

/// A run in lines: what [`merge`] makes of folds before it is placed.
#[derive(Clone, Copy, Debug)]
struct Span {
	/// First hidden line.
	first: usize,
	/// Last hidden line.
	last:  usize,
	/// Rows hidden.
	rows:  u64,
	/// Folds hanging in it.
	folds: usize,
}

/// Fold `(header, last)` as kept, relative to its run's first line `first`.
const fn relative(first: usize, (header, last): (usize, usize)) -> (usize, usize) {
	(header + 1 - first, last - first)
}

/// A fold kept relative to its run's first line `first`, in lines.
const fn absolute(first: usize, (header, last): (usize, usize)) -> (usize, usize) {
	(first + header - 1, first + last)
}

/// Merges the hidden lines of folds `list` (by header) into the runs `out`
/// gets (a fold whose header is hidden joins the run hiding it), their
/// rows not counted.
fn merge(list: &[(usize, usize)], out: &mut Vec<Span>) {
	for &(header, last) in list {
		match out.last_mut() {
			Some(run) if header <= run.last => {
				run.last = run.last.max(last);
				run.folds += 1;
			},
			_ => out.push(Span { first: header + 1, last, rows: 0, folds: 1 }),
		}
	}
}

/// Fold `(header, last)` after splice `s` (see the module docs): where it
/// went and whether `s` replaced its header line (the fold then hangs
/// under the last line of what replaced it); `None` when `s` dropped it.
const fn fold_after((header, last): (usize, usize), s: Splice) -> Option<((usize, usize), bool)> {
	let Splice { at, removed, inserted } = s;
	let end = at + removed;
	if end <= header {
		// Above the header.
		Some(((header + inserted - removed, last + inserted - removed), false))
	} else if at > last {
		// Below the fold.
		Some(((header, last), false))
	} else if end == header + 1 {
		// The header line (and lines above it).
		if inserted == 0 {
			return None;
		}
		Some(((at + inserted - 1, last + inserted - removed), true))
	} else if at > header && end <= last + 1 {
		// Within the hidden lines.
		if last + inserted < removed + header + 1 {
			return None;
		}
		Some(((header, last + inserted - removed), false))
	} else {
		None
	}
}

/// Folded lines (see the module docs).
#[derive(Debug, Default)]
struct Folds {
	/// Hidden line runs, by line: the folds' hidden lines merged. The line
	/// above each is shown (the header).
	runs:    Vec<Run>,
	/// Fenwick tree over the runs' sums (1-based).
	tree:    Vec<Sum>,
	/// Rows all runs hide.
	total:   u64,
	/// The folds run by run, by header then last line, each relative to its
	/// run's first line ([`relative`]); nested folds stay listed.
	list:    Vec<(usize, usize)>,
	/// Headers an edit of their own line moved since the last
	/// [`DisplayMap::drop_blank_folds`].
	moved:   Vec<usize>,
	/// The folds a splice touches (kept for the next).
	touched: Vec<(usize, usize)>,
	/// The runs they merge into (kept for the next).
	spans:   Vec<Span>,
}

impl Folds {
	/// The most runs `0..n` that `keep(i, through)` holds for, each run `i`
	/// with the runs `0..=i` summed (`keep` holds for the runs up to some
	/// point and not after), and their sum: one walk down the tree.
	fn find(&self, mut keep: impl FnMut(usize, Sum) -> bool) -> (usize, Sum) {
		let n = self.runs.len();
		let (mut pos, mut acc) = (0, Sum::default());
		if n == 0 {
			return (pos, acc);
		}
		let mut step = n.isolate_highest_one();
		while step > 0 {
			let next = pos + step;
			if next <= n {
				let through = acc.plus(self.tree[next]);
				if keep(next - 1, through) {
					pos = next;
					acc = through;
				}
			}
			step >>= 1;
		}
		(pos, acc)
	}

	/// The runs starting at or above `line`, summed (`lines`: the last
	/// one's first line).
	fn upto(&self, line: usize) -> (usize, Sum) {
		self.find(|_, through| through.lines <= line)
	}

	/// The run hiding `line`: its index, first and last line.
	fn hiding(&self, line: usize) -> Option<(usize, usize, usize)> {
		let (n, sum) = self.upto(line);
		let i = n.checked_sub(1)?;
		let last = sum.lines + self.runs[i].span;
		(line <= last).then_some((i, sum.lines, last))
	}

	/// Rows hidden by the runs ending above `line`.
	fn before(&self, line: usize) -> u64 {
		let (n, sum) = self.upto(line);
		match n.checked_sub(1) {
			Some(i) if line <= sum.lines + self.runs[i].span => sum.rows - self.runs[i].sum.rows,
			_ => sum.rows,
		}
	}

	/// Run `i` becomes `run`.
	fn set(&mut self, i: usize, run: Run) {
		let delta = run.sum.minus(self.runs[i].sum);
		self.runs[i] = run;
		self.total = self.total.wrapping_add(delta.rows);
		let mut k = i + 1;
		while k < self.tree.len() {
			self.tree[k] = self.tree[k].plus(delta);
			k += k.isolate_lowest_one();
		}
	}

	/// Run `i` starts `lines` lines below the run before it.
	fn regap(&mut self, i: usize, lines: usize) {
		let mut run = self.runs[i];
		run.sum.lines = lines;
		self.set(i, run);
	}

	/// Builds the tree and the total over the runs.
	fn build(&mut self) {
		self.tree.clear();
		self.tree.push(Sum::default());
		self.tree.extend(self.runs.iter().map(|run| run.sum));
		for i in 1..self.tree.len() {
			let j = i + i.isolate_lowest_one();
			if j < self.tree.len() {
				self.tree[j] = self.tree[j].plus(self.tree[i]);
			}
		}
		self.total = self.runs.iter().map(|run| run.sum.rows).sum();
	}

	/// Makes the runs and folds `w` placed the index.
	fn install(&mut self, w: Rebuild) {
		self.runs = w.runs;
		self.list = w.list;
		self.build();
	}

	/// The folds: (header line, last hidden line), by header.
	fn listed(&self) -> Vec<(usize, usize)> {
		let mut out = Vec::with_capacity(self.list.len());
		let (mut first, mut k) = (0, 0);
		for run in &self.runs {
			first += run.sum.lines;
			let n = run.sum.folds;
			out.extend(
				self.list[k..k + n]
					.iter()
					.map(|&fold| absolute(first, fold)),
			);
			k += n;
		}
		out
	}

	/// The runs in lines, by line.
	fn spans(&self) -> Vec<Span> {
		let mut first = 0;
		self
			.runs
			.iter()
			.map(|run| {
				first += run.sum.lines;
				Span { first, last: first + run.span, rows: run.sum.rows, folds: run.sum.folds }
			})
			.collect()
	}

	/// Moved headers follow splice `s`: the ones below shift, the ones it
	/// replaced go.
	fn shift_moved(&mut self, s: Splice) {
		let end = s.at + s.removed;
		self.moved.retain_mut(|m| {
			if end <= *m {
				*m = *m + s.inserted - s.removed;
				return true;
			}
			*m < s.at
		});
	}
}

/// Fold runs placed anew in line order: from scratch, or through the rest
/// of an edit's splices once one adds or drops a run or a fold
/// ([`DisplayMap::splice_all`]) — the runs placed so far, then the old
/// runs still to come, moved by `shift`.
#[derive(Debug, Default)]
struct Rebuild {
	/// Runs placed.
	runs:  Vec<Run>,
	/// Their folds (as [`Folds::list`]).
	list:  Vec<(usize, usize)>,
	/// The last placed run's first line (0: none yet).
	first: usize,
	/// The next old run.
	next:  usize,
	/// The old runs before it summed (in the old lines).
	done:  Sum,
	/// Lines the splices so far moved the old runs still to come by.
	shift: isize,
}

impl Rebuild {
	/// The first line old run `run` (the next) starts at now.
	const fn first_of(&self, run: &Run) -> usize {
		(self.done.lines + run.sum.lines).wrapping_add_signed(self.shift)
	}

	/// Steps past the next old run: the first line it starts at now, the
	/// run and its folds (as kept).
	fn advance<'a>(&mut self, old: &'a Folds) -> (usize, Run, &'a [(usize, usize)]) {
		let run = old.runs[self.next];
		let first = self.first_of(&run);
		let k = self.done.folds;
		self.done = self.done.plus(run.sum);
		self.next += 1;
		(first, run, &old.list[k..k + run.sum.folds])
	}

	/// Places the next old run as it is.
	fn copy(&mut self, old: &Folds) {
		let (first, run, folds) = self.advance(old);
		self.list.extend_from_slice(folds);
		self
			.runs
			.push(Run { sum: Sum { lines: first - self.first, ..run.sum }, span: run.span });
		self.first = first;
	}

	/// Passes the next old run, its folds (in lines) into `out`.
	fn take(&mut self, old: &Folds, out: &mut Vec<(usize, usize)>) {
		let (first, _, folds) = self.advance(old);
		out.extend(folds.iter().map(|&fold| absolute(first, fold)));
	}

	/// Takes the last placed run back, its folds (in lines) into `out`.
	fn pop(&mut self, out: &mut Vec<(usize, usize)>) {
		let Some(run) = self.runs.pop() else {
			return;
		};
		let k = self.list.len() - run.sum.folds;
		let first = self.first;
		out.extend(self.list[k..].iter().map(|&fold| absolute(first, fold)));
		self.list.truncate(k);
		self.first -= run.sum.lines;
	}

	/// Places runs `spans` and their folds `folds` (in lines, by header).
	fn push(&mut self, spans: &[Span], folds: &[(usize, usize)]) {
		let mut k = 0;
		for &span in spans {
			self.runs.push(Run::of(span, self.first));
			let n = span.folds;
			self.list.extend(
				folds[k..k + n]
					.iter()
					.map(|&fold| relative(span.first, fold)),
			);
			self.first = span.first;
			k += n;
		}
	}
}

/// What a visual row shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
	/// Row `sub` of document line `line`'s text.
	Text(usize, u32),
	/// Phantom row `k` above document line `line`.
	Phantom(usize, u32),
}

/// The display map (see the module docs).
#[derive(Debug)]
pub struct DisplayMap {
	/// Row counts per line while wrapping.
	wrap:     Option<WrapMap>,
	/// The wrap width in cells (0: no wrap).
	width:    u32,
	/// Where rows may break.
	mode:     WrapMode,
	/// Tab stops every this many cells.
	tab:      u32,
	/// Continuation rows of `key: value` lines hang under the value.
	hang:     bool,
	/// The document lines shown.
	lines:    Range<usize>,
	/// Column indexes of long lines.
	columns:  Keep<ColumnIndex>,
	/// Row starts of long wrapped lines.
	starts:   Keep<Vec<RowStart>>,
	/// Row starts of the last short line asked for.
	scratch:  Vec<RowStart>,
	/// That line's text (reused between lines).
	line_buf: String,
	/// The line `scratch` holds.
	cached:   Option<usize>,
	/// Phantom rows.
	phantoms: Phantoms,
	/// Folded lines.
	folds:    Folds,
}

impl DisplayMap {
	/// A map of document lines `lines`, unwrapped, with tab stops every
	/// `tab` cells.
	pub fn new(lines: Range<usize>, tab: u32) -> Self {
		Self {
			wrap: None,
			width: 0,
			mode: WrapMode::Never,
			tab: tab.max(1),
			hang: false,
			lines,
			columns: Keep::default(),
			starts: Keep::default(),
			scratch: Vec::with_capacity(64),
			line_buf: String::new(),
			cached: None,
			phantoms: Phantoms::default(),
			folds: Folds::default(),
		}
	}

	/// The document lines shown.
	pub fn lines(&self) -> Range<usize> {
		self.lines.clone()
	}

	/// Tab stops every this many cells.
	pub const fn tab(&self) -> u32 {
		self.tab
	}

	/// The wrap width in cells (0: not wrapping).
	pub const fn width(&self) -> u32 {
		self.width
	}

	/// Where rows may break ([`WrapMode::Never`]: not wrapping).
	pub const fn mode(&self) -> WrapMode {
		self.mode
	}

	/// Whether `key: value` lines hang their continuation rows under the
	/// value ([`wrap::rows`]).
	pub const fn hang(&self) -> bool {
		self.hang
	}

	/// Hangs `key: value` continuation rows under the value (or not); true
	/// when rows may change.
	pub fn set_hang(&mut self, hang: bool) -> bool {
		if hang == self.hang {
			return false;
		}
		self.hang = hang;
		self.starts.clear();
		self.cached = None;
		if let Some(wrap) = &mut self.wrap {
			wrap.invalidate();
		}
		true
	}

	/// Whether lines wrap.
	pub const fn wraps(&self) -> bool {
		self.wrap.is_some()
	}

	/// Shows document lines `lines` (a new document, an inline view's new
	/// range): every count and cache starts over.
	pub fn reset(&mut self, lines: Range<usize>) {
		self.lines = lines;
		self.phantoms = Phantoms::default();
		self.folds = Folds::default();
		self.columns.clear();
		self.starts.clear();
		self.cached = None;
		if self.wrap.is_some() {
			self.wrap = Some(WrapMap::new(self.lines.len()));
		}
	}

	/// Sets the tab width; true when it changed (every measurement is
	/// stale).
	pub fn set_tab(&mut self, tab: u32) -> bool {
		let tab = tab.max(1);
		if tab == self.tab {
			return false;
		}
		self.tab = tab;
		self.columns.clear();
		self.starts.clear();
		self.cached = None;
		if let Some(wrap) = &mut self.wrap {
			wrap.invalidate();
		}
		true
	}

	/// Wraps at `width` cells breaking per `mode` (`None` or
	/// [`WrapMode::Never`]: no wrap); true when it changed.
	pub fn set_wrap(&mut self, width: Option<u32>, mode: WrapMode) -> bool {
		let (width, mode) = match width {
			Some(w) if mode.wraps() => (w.max(8), mode),
			_ => (0, WrapMode::Never),
		};
		if width == self.width && mode == self.mode {
			return false;
		}
		self.width = width;
		self.mode = mode;
		self.starts.clear();
		self.cached = None;
		match (&mut self.wrap, width) {
			(_, 0) => self.wrap = None,
			(Some(wrap), _) => wrap.invalidate(),
			(None, _) => self.wrap = Some(WrapMap::new(self.lines.len())),
		}
		self.recount();
		true
	}

	/// Total visual rows (phantom rows included, folded rows not).
	pub fn rows(&self) -> u64 {
		self.raw_rows() - self.folds.total
	}

	/// Visual rows as if nothing were folded.
	fn raw_rows(&self) -> u64 {
		self.text_rows() + self.phantoms.total()
	}

	/// The first row of document line `line` (in range, or the range's end)
	/// as if nothing were folded, its phantom rows included.
	fn raw_top(&self, line: usize) -> u64 {
		self.text_row_of(line) + self.phantoms.upto(line).0
	}

	/// Visual rows of the text alone.
	fn text_rows(&self) -> u64 {
		self
			.wrap
			.as_ref()
			.map_or_else(|| self.lines.len() as u64, WrapMap::rows)
	}

	/// `line` clamped into the range.
	fn clamp_line(&self, line: usize) -> usize {
		line.clamp(self.lines.start, self.lines.end.max(self.lines.start + 1) - 1)
	}

	/// The text-only row of document line `line` (in range, or `self.lines.end`
	/// for EOF phantoms).
	fn text_row_of(&self, line: usize) -> u64 {
		if line >= self.lines.end {
			return self.text_rows();
		}
		let i = line - self.lines.start;
		self.wrap.as_ref().map_or(i as u64, |w| w.row_of(i))
	}

	/// The document line and row within it of text-only row `row`.
	fn text_line_of(&self, row: u64) -> (usize, u32) {
		let last = self.lines.len().saturating_sub(1);
		let (i, sub) = match &self.wrap {
			Some(w) => w.line_of(row),
			None => ((row as usize).min(last), 0),
		};
		(self.lines.start + i, sub)
	}

	/// The first visual row of document line `line`'s text (clamped into
	/// the range; its phantom rows are above it; a hidden line: its
	/// header's last row).
	pub fn row_of(&self, line: usize) -> u64 {
		let line = self.clamp_line(line);
		if let Some(header) = self.header_of(line) {
			return self.row_of(header) + u64::from(self.line_rows(header)) - 1;
		}
		let (before, own) = self.phantoms.upto(line);
		self.text_row_of(line) + before + u64::from(own) - self.folds.before(line)
	}

	/// The first visual row of document line `line`, its phantom rows
	/// included (a hidden line: its header's last row).
	pub fn top_of(&self, line: usize) -> u64 {
		let line = self.clamp_line(line);
		if self.header_of(line).is_some() {
			return self.row_of(line);
		}
		self.raw_top(line) - self.folds.before(line)
	}

	/// Phantom rows above document line `line`.
	pub fn phantoms_above(&self, line: usize) -> u32 {
		self.phantoms.upto(line).1
	}

	/// Visual row `row` (clamped) counted as if nothing were folded.
	fn raw_row(&self, row: u64) -> u64 {
		let f = &self.folds;
		if f.runs.is_empty() {
			return row;
		}
		let row = row.min(self.rows().saturating_sub(1));
		// The runs whose hidden rows would start at or before `row` (they
		// start further down with each run: a shown header is between).
		let (_, hidden) = f.find(|i, through| {
			self.raw_top(through.lines) - (through.rows - f.runs[i].sum.rows) <= row
		});
		row + hidden.rows
	}

	/// What visual row `row` shows (clamped).
	pub fn slot(&self, row: u64) -> Slot {
		let row = self.raw_row(row);
		let p = &self.phantoms;
		if p.at.is_empty() {
			let (line, sub) = self.text_line_of(row);
			return Slot::Text(line, sub);
		}
		let row = row.min(self.raw_rows().saturating_sub(1));
		// The pairs whose first phantom row is at or before `row` (the pairs'
		// first rows grow with the line).
		let (mut lo, mut hi) = (0, p.at.len());
		while lo < hi {
			let mid = lo.midpoint(hi);
			let line = p.at[mid].0.clamp(self.lines.start, self.lines.end);
			let top = self.text_row_of(line) + p.before[mid];
			if top <= row {
				lo = mid + 1;
			} else {
				hi = mid;
			}
		}
		let j = lo;
		if j > 0 {
			let (line, n) = p.at[j - 1];
			let clamped = line.clamp(self.lines.start, self.lines.end);
			let top = self.text_row_of(clamped) + p.before[j - 1];
			if row < top + u64::from(n) {
				return Slot::Phantom(line, (row - top) as u32);
			}
		}
		let (line, sub) = self.text_line_of(row - p.before[j]);
		Slot::Text(line, sub)
	}

	/// The text line to measure at or after this row. Unlike `line_of`,
	/// keep EOF distinct: trailing phantom rows have no following text.
	pub(crate) fn line_to_wrap(&self, row: u64) -> Option<usize> {
		let (Slot::Text(line, _) | Slot::Phantom(line, _)) = self.slot(row);
		(line < self.lines.end).then_some(line)
	}

	/// The document line and its row index of visual row `row` (clamped);
	/// a phantom row reads as its line's first text row.
	pub fn line_of(&self, row: u64) -> (usize, u32) {
		match self.slot(row) {
			Slot::Text(line, sub) => (line, sub),
			Slot::Phantom(line, _) => (self.clamp_line(line), 0),
		}
	}

	/// The document line of visual row `row` and the row's index among the
	/// line's rows counted from its first phantom row (the scroll anchor's
	/// terms).
	pub fn span_of(&self, row: u64) -> (usize, u32) {
		match self.slot(row) {
			Slot::Text(line, sub) => (line, self.phantoms_above(line) + sub),
			Slot::Phantom(line, k) => {
				if line >= self.lines.end {
					let last = self.clamp_line(line);
					(last, self.phantoms_above(last) + self.line_rows(last) + k)
				} else {
					(line, k)
				}
			},
		}
	}

	/// Whether visual row `row` is a phantom row.
	pub fn is_phantom(&self, row: u64) -> bool {
		!self.phantoms.at.is_empty() && matches!(self.slot(row), Slot::Phantom(..))
	}

	/// Sets the phantom rows: `(document line, rows above it)` in line
	/// order (`self.lines.end` names phantom rows below the last line; lines
	/// outside `lines.start..=lines.end` and zero counts are skipped, a line
	/// named twice adds up). True when they changed.
	pub fn set_phantoms(&mut self, rows: impl IntoIterator<Item = (usize, u32)>) -> bool {
		let lines = self.lines.clone();
		let phantoms = Phantoms::build(
			rows
				.into_iter()
				.filter(|&(line, _)| line >= lines.start && line <= lines.end),
		);
		if phantoms.at == self.phantoms.at {
			return false;
		}
		self.phantoms = phantoms;
		self.recount();
		true
	}

	/// Rows document line `line` takes.
	pub fn line_rows(&self, line: usize) -> u32 {
		self
			.wrap
			.as_ref()
			.map_or(1, |w| w.count(line.saturating_sub(self.lines.start)))
	}

	/// The folds: (header line, last hidden line), by header (collected:
	/// O(folds)).
	pub fn folds(&self) -> Vec<(usize, usize)> {
		self.folds.listed()
	}

	/// Whether any line is folded.
	pub const fn has_folds(&self) -> bool {
		!self.folds.runs.is_empty()
	}

	/// Whether a fold hangs under document line `line`.
	pub fn is_folded(&self, line: usize) -> bool {
		let f = &self.folds;
		// The run hiding the line below (a shown header's) or the line itself
		// (a hidden header's).
		let (n, sum) = f.upto(line.saturating_add(1));
		let Some(i) = n.checked_sub(1) else {
			return false;
		};
		let first = sum.lines;
		if line > first + f.runs[i].span {
			return false;
		}
		let folds = &f.list[sum.folds - f.runs[i].sum.folds..sum.folds];
		let header = line + 1 - first;
		let k = folds.partition_point(|&(h, _)| h < header);
		folds.get(k).is_some_and(|&(h, _)| h == header)
	}

	/// The shown line whose folds hide document line `line`, when hidden.
	pub fn header_of(&self, line: usize) -> Option<usize> {
		self.folds.hiding(line).map(|(_, first, _)| first - 1)
	}

	/// The last line the folds under shown line `header` hide, when it is a
	/// folded header.
	pub fn fold_end(&self, header: usize) -> Option<usize> {
		self
			.folds
			.hiding(header.saturating_add(1))
			.filter(|&(_, first, _)| first == header + 1)
			.map(|(.., last)| last)
	}

	/// Folds `(header, last)` pairs: lines `header + 1..=last` hide (pairs
	/// outside the range or hiding nothing are skipped); true when any is
	/// new.
	pub fn fold(&mut self, folds: impl IntoIterator<Item = (usize, usize)>) -> bool {
		let lines = self.lines.clone();
		let mut list = self.folds.listed();
		let n = list.len();
		list.extend(
			folds
				.into_iter()
				.filter(|&(header, last)| header < last && lines.contains(&header) && last < lines.end),
		);
		if list.len() == n {
			return false;
		}
		list.sort_unstable();
		list.dedup();
		if list.len() == n {
			return false;
		}
		let keep = self.folds.spans();
		self.refold(&list, &keep);
		true
	}

	/// Removes the folds `drop` picks (by header and last line); true when
	/// any went.
	pub fn unfold(&mut self, mut drop: impl FnMut(usize, usize) -> bool) -> bool {
		if self.folds.runs.is_empty() {
			return false;
		}
		let mut list = self.folds.listed();
		let n = list.len();
		list.retain(|&(header, last)| !drop(header, last));
		if list.len() == n {
			return false;
		}
		let keep = self.folds.spans();
		self.refold(&list, &keep);
		true
	}

	/// Byte `at`, or, when its line is hidden, the nearest shown position on
	/// the side a caret moving onto it came from: past the fold (`forward`,
	/// when a line follows it), else its header's end.
	pub fn skip_folds(&self, text: &Rope, at: usize, forward: bool) -> usize {
		if self.folds.runs.is_empty() {
			return at;
		}
		let Some((_, first, last)) = self.folds.hiding(text.byte_to_line(at)) else {
			return at;
		};
		if forward && last + 1 < self.lines.end {
			text.line_to_byte(last + 1)
		} else {
			text.line_range(first - 1).end
		}
	}

	/// Byte `at` moved past the fold hiding its line: the start of the first
	/// line after the fold, or the text's end when the fold reaches it. A
	/// line pick through a folded header so takes the hidden lines along
	/// instead of ending inside them (which would unfold them).
	pub fn past_folds(&self, text: &Rope, at: usize) -> usize {
		if self.folds.runs.is_empty() {
			return at;
		}
		let Some((.., last)) = self.folds.hiding(text.byte_to_line(at)) else {
			return at;
		};
		if last + 1 < text.len_lines() {
			text.line_to_byte(last + 1)
		} else {
			text.len()
		}
	}

	/// Drops the folds whose header an edit left blank (Enter at a header's
	/// end moved it to the empty line); true when any went.
	pub fn drop_blank_folds(&mut self, text: &Rope) -> bool {
		if self.folds.moved.is_empty() {
			return false;
		}
		let moved = std::mem::take(&mut self.folds.moved);
		let blank = |line: usize| {
			line >= text.len_lines()
				|| text
					.chars_at(text.line_to_byte(line))
					.take(text.line_range(line).len())
					.all(|c| c == ' ' || c == '\t' || c == '\r')
		};
		let gone: Vec<usize> = moved.into_iter().filter(|&line| blank(line)).collect();
		!gone.is_empty() && self.unfold(|header, _| gone.contains(&header))
	}

	/// Rows lines `first..=last` take as if nothing were folded, the phantom
	/// rows above them included.
	fn hidden_rows(&self, first: usize, last: usize) -> u64 {
		self.raw_top(last + 1) - self.raw_top(first)
	}

	/// Lays the runs of folds `list` (by header, none twice) out anew, their
	/// rows counted except for the runs `keep` (by line) has.
	fn refold(&mut self, list: &[(usize, usize)], keep: &[Span]) {
		let mut spans = Vec::new();
		merge(list, &mut spans);
		let mut k = 0;
		for span in &mut spans {
			while keep.get(k).is_some_and(|old| old.first < span.first) {
				k += 1;
			}
			span.rows = match keep.get(k) {
				Some(old) if (old.first, old.last) == (span.first, span.last) => old.rows,
				_ => self.hidden_rows(span.first, span.last),
			};
		}
		let mut w = Rebuild::default();
		w.push(&spans, list);
		self.folds.install(w);
	}

	/// Counts every run's rows anew (its lines' rows changed).
	fn recount(&mut self) {
		let mut runs = std::mem::take(&mut self.folds.runs);
		let mut first = 0;
		for run in &mut runs {
			first += run.sum.lines;
			run.sum.rows = self.hidden_rows(first, first + run.span);
		}
		self.folds.runs = runs;
		self.folds.build();
	}

	/// Document lines `at..at + removed` became `inserted` lines (an edit
	/// already applied to `text`): counts, caches and folds follow.
	pub fn splice(&mut self, at: usize, removed: usize, inserted: usize) {
		self.splice_all(&[Splice { at, removed, inserted }]);
	}

	/// [`Self::splice`] for each of an edit's splices in order (each in the
	/// lines the ones before left). The fold runs below a splice move with
	/// one tree update and the ones it touches change in place; from the
	/// first splice that adds or drops a run or a fold, the index is rebuilt
	/// once for all the rest.
	pub fn splice_all(&mut self, splices: &[Splice]) {
		if self.folds.runs.is_empty() {
			for s in splices {
				self.splice_rows(s.at, s.removed, s.inserted);
			}
			return;
		}
		let mut rebuild: Option<Rebuild> = None;
		for &s in splices {
			self.folds.shift_moved(s);
			match &mut rebuild {
				Some(w) => self.splice_rebuilding(w, s),
				None => rebuild = self.splice_in_place(s),
			}
		}
		if let Some(mut w) = rebuild {
			// The old runs left, as they are.
			let old = &self.folds;
			if w.next < old.runs.len() {
				w.copy(old);
				w.runs.extend_from_slice(&old.runs[w.next..]);
				w.list.extend_from_slice(&old.list[w.done.folds..]);
			}
			self.folds.install(w);
		}
	}

	/// Splice `s` applied to the folds' index in place; when it adds or
	/// drops a run or a fold, the rebuild it starts instead (see
	/// [`Self::splice_all`]).
	fn splice_in_place(&mut self, s: Splice) -> Option<Rebuild> {
		let Splice { at, removed, inserted } = s;
		let f = &self.folds;
		// The runs it touches, `i..j`: from the one holding line `at` (or the
		// next) through the last whose header line or lines it replaces.
		let (p, above) = f.upto(at);
		let (i, before) = match p.checked_sub(1) {
			Some(h) if at <= above.lines + f.runs[h].span => (h, above.minus(f.runs[h].sum)),
			_ => (p, above),
		};
		let (j, through) = f.upto(at + removed);
		// Where the first run below starts, before the splice.
		let below = f.runs.get(j).map(|run| through.lines + run.sum.lines);
		if i == j {
			// Clear of every fold: the runs below move with their lines.
			self.splice_rows(at, removed, inserted);
			if let Some(first) = below {
				self
					.folds
					.regap(j, first + inserted - removed - before.lines);
			}
			return None;
		}
		let mut touched = std::mem::take(&mut self.folds.touched);
		touched.clear();
		let (mut first, mut k) = (before.lines, before.folds);
		for run in &self.folds.runs[i..j] {
			first += run.sum.lines;
			let n = run.sum.folds;
			touched.extend(
				self.folds.list[k..k + n]
					.iter()
					.map(|&fold| absolute(first, fold)),
			);
			k += n;
		}
		let n = touched.len();
		self.respan(&mut touched, s);
		let spans = std::mem::take(&mut self.folds.spans);
		let rebuild = if spans.len() == j - i && touched.len() == n {
			// The same runs and folds: their entries change in place.
			let (mut prev, mut k) = (before.lines, before.folds);
			for (t, &span) in spans.iter().enumerate() {
				self.folds.set(i + t, Run::of(span, prev));
				let to = k + span.folds;
				let new = &touched[k - before.folds..to - before.folds];
				for (kept, &fold) in self.folds.list[k..to].iter_mut().zip(new) {
					*kept = relative(span.first, fold);
				}
				prev = span.first;
				k = to;
			}
			if let Some(first) = below {
				self.folds.regap(j, first + inserted - removed - prev);
			}
			None
		} else {
			let f = &self.folds;
			let mut w = Rebuild {
				runs:  f.runs[..i].to_vec(),
				list:  f.list[..before.folds].to_vec(),
				first: before.lines,
				next:  j,
				done:  through,
				shift: inserted as isize - removed as isize,
			};
			w.push(&spans, &touched);
			Some(w)
		};
		self.folds.spans = spans;
		self.folds.touched = touched;
		rebuild
	}

	/// Splice `s` applied while the folds' index is rebuilt (see
	/// [`Self::splice_all`]): the old runs above it are placed as they are,
	/// and the runs it touches (old ones, or ones the splices before placed)
	/// are placed anew.
	fn splice_rebuilding(&mut self, w: &mut Rebuild, s: Splice) {
		let Splice { at, removed, inserted } = s;
		let mut touched = std::mem::take(&mut self.folds.touched);
		touched.clear();
		let old = &self.folds;
		while let Some(run) = old.runs.get(w.next) {
			if w.first_of(run) + run.span >= at {
				break;
			}
			w.copy(old);
		}
		while w.runs.last().is_some_and(|run| w.first + run.span >= at) {
			w.pop(&mut touched);
		}
		while let Some(run) = old.runs.get(w.next) {
			if w.first_of(run) > at + removed {
				break;
			}
			w.take(old, &mut touched);
		}
		self.respan(&mut touched, s);
		w.push(&self.folds.spans, &touched);
		w.shift += inserted as isize - removed as isize;
		self.folds.touched = touched;
	}

	/// The folds `touched` (in the lines before splice `s`) after it, by
	/// header (the headers it moved noted), merged into runs in
	/// `self.folds.spans` with the rows they hide once the rows follow `s`
	/// too.
	fn respan(&mut self, touched: &mut Vec<(usize, usize)>, s: Splice) {
		let moved = &mut self.folds.moved;
		touched.retain_mut(|fold| match fold_after(*fold, s) {
			Some((after, by_header)) => {
				if by_header {
					moved.push(after.0);
				}
				*fold = after;
				true
			},
			None => false,
		});
		touched.sort_unstable();
		touched.dedup();
		let mut spans = std::mem::take(&mut self.folds.spans);
		spans.clear();
		merge(touched, &mut spans);
		self.splice_rows(s.at, s.removed, s.inserted);
		for span in &mut spans {
			span.rows = self.hidden_rows(span.first, span.last);
		}
		self.folds.spans = spans;
	}

	/// [`Self::splice`] for the row counts, caches and phantom rows.
	fn splice_rows(&mut self, at: usize, removed: usize, inserted: usize) {
		self.columns.splice(at, removed, inserted);
		self.starts.splice(at, removed, inserted);
		self.cached = None;
		// Phantom rows below follow their lines; the ones above replaced
		// lines move to the first line of what replaced them.
		if !self.phantoms.at.is_empty() {
			let moved: Vec<(usize, u32)> = self
				.phantoms
				.at
				.iter()
				.map(|&(l, n)| match l {
					l if l >= at + removed => (l + inserted - removed, n),
					l if l >= at => (at, n),
					l => (l, n),
				})
				.collect();
			self.phantoms = Phantoms::build(moved);
		}
		// Lines above the range shift it; lines inside resize it.
		let (start, end) = (self.lines.start, self.lines.end);
		if at + removed <= start && at < start {
			let delta = inserted as isize - removed as isize;
			self.lines = (start as isize + delta) as usize..(end as isize + delta) as usize;
			return;
		}
		if at >= end && !(at == end && removed == 0) {
			return;
		}
		let local = at.saturating_sub(start);
		let removed = removed.min(end - at.max(start));
		self.lines.end = self.lines.end + inserted - removed;
		if let Some(wrap) = &mut self.wrap {
			wrap.splice(local, removed, inserted);
		}
	}

	/// Whether document line `line` needs measuring at the current width.
	pub fn needs_measure(&self, line: usize) -> bool {
		self
			.wrap
			.as_ref()
			.is_some_and(|w| self.lines.contains(&line) && !w.is_measured(line - self.lines.start))
	}

	/// Measures line `line` synchronously when it is short enough (long
	/// lines go to a worker: [`Self::set_rows`]); returns the change in
	/// total rows.
	pub fn measure(&mut self, text: &Rope, line: usize) -> i64 {
		if !self.needs_measure(line) {
			return 0;
		}
		let range = text.line_range(line);
		if range.len() > limits::WRAP_SYNC_BYTES {
			return 0;
		}
		let s = text.line(line);
		let n = wrap::rows(&s, self.width, self.tab, self.hang, self.mode, |_| {});
		self.set_count(line, n)
	}

	/// Keeps the row starts and column indexes of at least `lines` long
	/// lines (never fewer than a handful): every long line shown at once
	/// stays measured, so none is evicted only to be measured again.
	pub fn keep_rows(&mut self, lines: usize) {
		self.starts.set_cap(lines);
		self.columns.set_cap(lines);
	}

	/// Whether long line `line`'s row starts are kept ([`Self::set_rows`]),
	/// making them the last to be evicted.
	pub fn touch_rows(&mut self, line: usize) -> bool {
		self.starts.touch(line)
	}

	/// Records long line `line`'s row starts measured on a worker; true when
	/// its rows changed (they replace stand-ins, or other row starts).
	pub fn set_rows(&mut self, line: usize, starts: Vec<RowStart>) -> bool {
		let n = starts.len() as u32;
		let same = self.starts.get(line) == Some(&starts);
		self.starts.put(line, starts);
		let moved = self.set_count(line, n) != 0;
		!same || moved
	}

	/// Records a measured row count (a worker's batch, or a sync measure).
	pub fn set_count(&mut self, line: usize, rows: u32) -> i64 {
		let delta = match &mut self.wrap {
			Some(w) if self.lines.contains(&line) => w.set(line - self.lines.start, rows.max(1)),
			_ => 0,
		};
		if delta != 0
			&& let Some((i, ..)) = self.folds.hiding(line)
		{
			let mut run = self.folds.runs[i];
			run.sum.rows = run.sum.rows.wrapping_add_signed(delta);
			self.folds.set(i, run);
		}
		delta
	}

	/// The first unmeasured document line in `from..to`.
	pub fn next_unmeasured(&self, from: usize, to: usize) -> Option<usize> {
		let w = self.wrap.as_ref()?;
		let s = self.lines.start;
		w.next_unmeasured(from.max(s) - s, to.saturating_sub(s))
			.map(|i| i + s)
	}

	/// Row `sub` of line `line`: where it starts and the byte (in the line)
	/// where the next row starts (the line's length on its last row).
	pub fn row(&mut self, text: &Rope, line: usize, sub: u32) -> (RowStart, usize) {
		let range = text.line_range(line);
		let len = range.len();
		let first = RowStart { byte: 0, col: 0, indent: 0 };
		if self.wrap.is_none() || self.line_rows(line) <= 1 {
			return (first, len);
		}
		if len > limits::WRAP_SYNC_BYTES {
			if let Some(starts) = self.starts.get(line) {
				return row_in(starts, sub, len);
			}
			// Counted but its row starts not in yet (a worker is on them):
			// stand-in rows ([`Self::stand_in`]) share the line's columns
			// evenly, so no row holds the whole line and the rows counted
			// cover all of it.
			let rows = self.line_rows(line);
			let sub = sub.min(rows - 1);
			let start = self.stand_in(text, line, sub, rows);
			let next = self.stand_in(text, line, sub + 1, rows).byte as usize;
			return (start, next);
		}
		if self.cached != Some(line) {
			self.scratch.clear();
			self.line_buf.clear();
			self.line_buf.extend(text.chunks_in(range));
			let scratch = &mut self.scratch;
			wrap::rows(&self.line_buf, self.width, self.tab, self.hang, self.mode, |r| {
				scratch.push(r);
			});
			self.cached = Some(line);
		}
		row_in(&self.scratch, sub, len)
	}

	/// The row of line `line` holding byte `byte` (in the line); a byte at
	/// a row break belongs to the next row.
	pub fn sub_of(&mut self, text: &Rope, line: usize, byte: usize) -> u32 {
		let rows = self.line_rows(line);
		if rows <= 1 {
			return 0;
		}
		// The last row starting at or before `byte` (a long line has
		// thousands).
		let sub = if text.line_range(line).len() > limits::WRAP_SYNC_BYTES {
			if let Some(starts) = self.starts.get(line) {
				starts
					.partition_point(|r| r.byte as usize <= byte)
					.saturating_sub(1)
			} else {
				// The stand-in rows ([`Self::stand_in`]): the last whose column
				// is left of the byte's starts before it; the ones after it may
				// start at the byte's own cluster.
				let col = u64::from(self.col(text, line, byte));
				let cols = u64::from(self.index(text, line).map_or_default(ColumnIndex::cols)).max(1);
				let n = u64::from(rows);
				let mut k = ((col * n).saturating_sub(1) / cols).min(n - 1) as u32;
				while k + 1 < rows && self.stand_in(text, line, k + 1, rows).byte as usize <= byte {
					k += 1;
				}
				k as usize
			}
		} else {
			self.row(text, line, 0);
			self
				.scratch
				.partition_point(|r| r.byte as usize <= byte)
				.saturating_sub(1)
		};
		sub.min(rows as usize - 1) as u32
	}

	/// Where stand-in row `sub` of the `rows` rows of long line `line`
	/// starts: row `k` at the cluster covering column `k × cols / rows` (the
	/// line's end from row `rows` on). The rows split the line's columns
	/// evenly — the counted rows cover the whole line, each about as wide
	/// as a measured row — and a row's column is its first cluster's logical
	/// column, which positions on it subtract.
	fn stand_in(&mut self, text: &Rope, line: usize, sub: u32, rows: u32) -> RowStart {
		let range = text.line_range(line);
		let Some(ix) = self.index(text, line) else {
			return RowStart { byte: 0, col: 0, indent: 0 };
		};
		let cols = ix.cols();
		if sub >= rows {
			return RowStart { byte: range.len() as u32, col: cols, indent: 0 };
		}
		let col = (u64::from(sub) * u64::from(cols) / u64::from(rows.max(1))) as u32;
		let (from, end) = ix.around_col(col);
		let s = text.text(range.start + from.0..range.start + end.unwrap_or_else(|| range.len()));
		let (b, c) = cells::cluster_at(&s, (0, from.1), col, self.tab);
		RowStart { byte: (from.0 + b) as u32, col: c, indent: 0 }
	}

	/// The logical column of byte `byte` (in the line) of line `line`.
	pub fn col(&mut self, text: &Rope, line: usize, byte: usize) -> u32 {
		let range = text.line_range(line);
		let byte = byte.min(range.len());
		let from = self.checkpoint_byte(text, line, byte);
		let s = text.text(range.start + from.0..range.start + byte);
		cells::col_from(&s, (0, from.1), s.len(), self.tab)
	}

	/// The display position of document byte `at`: its line, visual row and
	/// display column (continuation indent included); a hidden byte is at
	/// its header's end.
	pub fn point(&mut self, text: &Rope, at: usize) -> (usize, u64, u32) {
		let line = text.byte_to_line(at);
		if let Some(header) = self.header_of(line) {
			return self.point(text, text.line_range(header).end);
		}
		let byte = at - text.line_to_byte(line);
		let col = self.col(text, line, byte);
		let sub = self.sub_of(text, line, byte);
		let (start, _) = self.row(text, line, sub);
		let row = self.row_of(line) + u64::from(sub);
		(line, row, col - start.col + start.indent)
	}

	/// The document byte nearest display column `x` (fractional cells) on
	/// visual row `row`, snapped to a cluster boundary; a point past a
	/// wrapped row's end lands before its break.
	pub fn hit(&mut self, text: &Rope, row: u64, x: f64) -> usize {
		let (line, sub) = self.line_of(row);
		let (start, next) = self.row(text, line, sub);
		let range = text.line_range(line);
		let last = sub + 1 >= self.line_rows(line);
		let target = x - f64::from(start.indent) + f64::from(start.col);
		let from = if range.len() > limits::COLUMN_INDEX_BYTES {
			// A point right of a wrapped row's end reaches columns of later
			// rows: their checkpoints lie past `next`.
			let cp = self.checkpoint_col(text, line, target);
			if (start.byte as usize..=next).contains(&cp.0) {
				cp
			} else {
				(start.byte as usize, start.col)
			}
		} else {
			(start.byte as usize, start.col)
		};
		// Read from the checkpoint to the row's end (bounded for long lines
		// by the index step).
		let end = if range.len() > limits::COLUMN_INDEX_BYTES {
			next.min(
				from.0
					+ (limits::COLUMN_STEP as usize + (target - f64::from(from.1)).max(0.0) as usize)
						* 4
					+ 64,
			)
		} else {
			next
		};
		let end = floor_char(text, range.start + end) - range.start;
		let s = text.text(range.start + from.0..range.start + end);
		let (b, _) = cells::byte_from(&s, (0, from.1), target, self.tab);
		let mut byte = from.0 + b;
		if !last && byte >= next {
			// Stay on this row: before the last cluster.
			byte = prev_boundary(&text.line(line), next);
		}
		range.start + byte
	}

	/// The checkpoint at or before byte `byte` of line `line` (`(0, 0)` for
	/// short lines).
	fn checkpoint_byte(&mut self, text: &Rope, line: usize, byte: usize) -> (usize, u32) {
		self
			.index(text, line)
			.map_or_default(|ix| ix.before_byte(byte))
	}

	/// The checkpoint at or before logical column `col` of line `line`.
	fn checkpoint_col(&mut self, text: &Rope, line: usize, col: f64) -> (usize, u32) {
		self
			.index(text, line)
			.map_or_default(|ix| ix.before_col(col))
	}

	/// The column index of line `line` when it is long, built on first
	/// need.
	pub fn index(&mut self, text: &Rope, line: usize) -> Option<&ColumnIndex> {
		let range = text.line_range(line);
		if range.len() <= limits::COLUMN_INDEX_BYTES {
			return None;
		}
		if self.columns.get(line).is_none() {
			let s = text.text(range);
			self.columns.put(line, ColumnIndex::build(&s, self.tab));
		}
		self.columns.get(line)
	}
}

/// Row `sub` of `starts` and where the next begins.
fn row_in(starts: &[RowStart], sub: u32, len: usize) -> (RowStart, usize) {
	let i = (sub as usize).min(starts.len().saturating_sub(1));
	let start = starts
		.get(i)
		.copied()
		.unwrap_or(RowStart { byte: 0, col: 0, indent: 0 });
	let next = starts.get(i + 1).map_or(len, |r| r.byte as usize);
	(start, next)
}

/// The last char boundary at or before `at`.
fn floor_char(text: &Rope, mut at: usize) -> usize {
	at = at.min(text.len());
	while !text.is_char_boundary(at) {
		at -= 1;
	}
	at
}

/// The cluster boundary before `at` in `line`.
fn prev_boundary(line: &str, at: usize) -> usize {
	let mut prev = 0;
	for (b, c) in cells::Clusters::from(line, 0) {
		if b + c.len() >= at {
			return b;
		}
		prev = b + c.len();
	}
	prev
}

#[cfg(test)]
mod tests {
	use stencil_textbuf::Builder;

	use super::*;

	fn rope(s: &str) -> Rope {
		let mut b = Builder::new();
		b.push(s);
		b.finish()
	}

	#[test]
	fn hit_and_point_round_trip_with_tabs_and_wide_chars() {
		let text = rope("fn main() {\n\tlet 中 = 1;\n}\n");
		let mut map = DisplayMap::new(0..text.len_lines(), 4);
		// Line 1: "\tlet 中 = 1;" — `l` at display column 4, 中 at 8..10.
		let l = text.line_to_byte(1) + 1;
		assert_eq!(map.point(&text, l), (1, 1, 4));
		assert_eq!(map.hit(&text, 1, 4.2), l);
		let wide = text.line_to_byte(1) + 5;
		assert_eq!(map.point(&text, wide), (1, 1, 8));
		assert_eq!(map.hit(&text, 1, 8.9), wide, "left half of 中");
		assert_eq!(map.hit(&text, 1, 9.1), wide + 3, "right half of 中");
		assert_eq!(map.hit(&text, 1, 1.9), text.line_to_byte(1), "left half of the tab");
		assert_eq!(map.hit(&text, 1, 500.0), text.line_range(1).end);
	}

	#[test]
	fn wrapped_rows_map_both_ways() {
		let text = rope("aaaaaaa bbbbbbb ccccccc ddddddd\nx\n");
		let mut map = DisplayMap::new(0..text.len_lines(), 4);
		map.set_wrap(Some(16), WrapMode::Whitespace);
		// "aaaaaaa bbbbbbb " / "ccccccc " / "ddddddd": continuation rows have
		// 16 − 2 cells.
		assert_eq!(map.measure(&text, 0), 2);
		assert_eq!(map.rows(), 5);
		assert_eq!(map.line_of(1), (0, 1));
		assert_eq!(map.line_of(2), (0, 2));
		assert_eq!(map.line_of(3), (1, 0));
		// "ccccccc" starts row 1 at display column 2 (the continuation indent).
		assert_eq!(map.point(&text, 16), (0, 1, 2));
		assert_eq!(map.hit(&text, 1, 2.0), 16);
		// Past the end of row 0 stays on row 0 (before the break).
		assert!(map.hit(&text, 0, 80.0) < 16);
	}

	#[test]
	fn phantom_rows_sit_above_their_line_and_never_hold_the_text() {
		let text = rope("a\naaa bbb ccc\nc\n");
		let mut map = DisplayMap::new(0..text.len_lines(), 4);
		map.set_wrap(Some(8), WrapMode::Whitespace);
		// "aaa bbb " / "ccc".
		assert_eq!(map.measure(&text, 1), 1);
		assert!(map.set_phantoms([(1, 2), (3, 1)]));
		assert!(!map.set_phantoms([(1, 2), (3, 1)]), "unchanged");
		// Rows: a · ph · ph · "aaa bbb " · "ccc" · c · ph · "".
		assert_eq!(map.rows(), 8);
		let slots: Vec<Slot> = (0..8).map(|r| map.slot(r)).collect();
		assert_eq!(slots, [
			Slot::Text(0, 0),
			Slot::Phantom(1, 0),
			Slot::Phantom(1, 1),
			Slot::Text(1, 0),
			Slot::Text(1, 1),
			Slot::Text(2, 0),
			Slot::Phantom(3, 0),
			Slot::Text(3, 0),
		]);
		assert_eq!((map.top_of(1), map.row_of(1)), (1, 3));
		assert_eq!(map.span_of(4), (1, 3));
		assert_eq!(map.span_of(2), (1, 1));
		// Positions in the text land on text rows; a phantom row hits its
		// line's first text row.
		assert_eq!(map.point(&text, text.line_to_byte(2)), (2, 5, 0));
		assert_eq!(map.hit(&text, 2, 0.0), text.line_to_byte(1));
		assert!(map.is_phantom(6) && !map.is_phantom(7));
		// An edit above moves them; an edit of their line keeps them above
		// it.
		map.splice(0, 1, 2);
		assert_eq!((map.phantoms_above(2), map.phantoms_above(4)), (2, 1));
		map.splice(2, 1, 1);
		assert_eq!(map.phantoms_above(2), 2);
		assert!(map.set_phantoms([]));
		assert_eq!(map.slot(1), Slot::Text(1, 0));
	}

	#[test]
	fn folds_hide_their_lines_wrap_rows_and_phantom_rows() {
		let text = rope("a\nb {\nccc ccc ccc\nd\n}\nf\n");
		let mut map = DisplayMap::new(0..text.len_lines(), 4);
		map.set_wrap(Some(8), WrapMode::Whitespace);
		assert!(map.set_phantoms([(3, 2), (5, 1)]));
		assert!(map.fold([(1, 3)]));
		assert!(!map.fold([(1, 3)]), "already folded");
		assert_eq!(map.rows(), 6);
		// Line 2 measures two rows while hidden: the shown rows hold.
		assert_eq!(map.measure(&text, 2), 1);
		assert_eq!(map.rows(), 6);
		let slots: Vec<Slot> = (0..6).map(|r| map.slot(r)).collect();
		assert_eq!(slots, [
			Slot::Text(0, 0),
			Slot::Text(1, 0),
			Slot::Text(4, 0),
			Slot::Phantom(5, 0),
			Slot::Text(5, 0),
			Slot::Text(6, 0),
		]);
		assert_eq!((map.row_of(4), map.top_of(5), map.row_of(5)), (2, 3, 4));
		assert_eq!(map.span_of(3), (5, 0));
		// Hidden lines sit at the header's end.
		assert_eq!(map.header_of(3), Some(1));
		assert_eq!(map.row_of(2), 1);
		assert_eq!(map.point(&text, text.line_to_byte(3)), (1, 1, 3));
		assert_eq!(map.hit(&text, 2, 0.0), text.line_to_byte(4));
		assert!(map.unfold(|header, _| header == 1));
		assert_eq!(map.rows(), 11);
		assert_eq!(map.slot(4), Slot::Phantom(3, 0));
	}

	#[test]
	fn nested_and_touching_folds_merge_into_runs() {
		let mut map = DisplayMap::new(0..10, 4);
		assert!(map.fold([(0, 3), (1, 2), (5, 6), (6, 8)]));
		// Lines 1–3 and 6–8 hide; (6, 8) hangs under a hidden header.
		assert_eq!(map.rows(), 4);
		let lines: Vec<usize> = (0..4).map(|r| map.line_of(r).0).collect();
		assert_eq!(lines, [0, 4, 5, 9]);
		assert_eq!(map.header_of(7), Some(5));
		assert!(map.is_folded(6) && !map.is_folded(4));
		// Unfolding the outer one keeps the inner one folded.
		assert!(map.unfold(|header, last| (header, last) == (0, 3)));
		assert_eq!(map.rows(), 6);
		assert_eq!(map.header_of(2), Some(1));
		assert_eq!(map.header_of(3), None);
	}

	#[test]
	fn folds_follow_edits_and_drop_when_crossed() {
		let mut map = DisplayMap::new(0..10, 4);
		map.fold([(2, 5)]);
		// An Enter above shifts it; typing in the header keeps it.
		map.splice(0, 1, 2);
		assert_eq!(map.folds(), [(3, 6)]);
		map.splice(3, 1, 1);
		assert_eq!(map.folds(), [(3, 6)]);
		// Lines pasted inside grow it; an Enter at the header's start moves
		// the header down with its text.
		map.splice(4, 1, 3);
		assert_eq!(map.folds(), [(3, 8)]);
		map.splice(3, 1, 2);
		assert_eq!(map.folds(), [(4, 9)]);
		assert_eq!(map.rows(), 14 - 5);
		assert_eq!(map.line_of(5).0, 10);
		// Deleting the header with a hidden line drops it.
		map.splice(4, 2, 1);
		assert!(map.folds().is_empty());
		assert_eq!(map.rows(), 13);
		// An edit crossing the fold's end drops it too.
		map.fold([(2, 4)]);
		map.splice(4, 2, 1);
		assert!(map.folds().is_empty());
	}

	#[test]
	fn an_enter_at_a_headers_end_unfolds_but_one_at_its_start_keeps_it() {
		let mut map = DisplayMap::new(0..5, 4);
		map.fold([(0, 2)]);
		// "f {" ⏎ at the end: the header's text is on line 0, the fold under
		// the new blank line 1.
		let text = rope("f {\n\n  a\n  b\n}\n");
		map.splice(0, 1, 2);
		assert_eq!(map.folds(), [(1, 3)]);
		assert!(map.drop_blank_folds(&text));
		assert!(map.folds().is_empty());
		let mut map = DisplayMap::new(0..5, 4);
		map.fold([(0, 2)]);
		let text = rope("\nf {\n  a\n  b\n}\n");
		map.splice(0, 1, 2);
		assert!(!map.drop_blank_folds(&text));
		assert_eq!(map.folds(), [(1, 3)]);
	}

	/// The map's folds and rows against a model: `model` the folds (by
	/// header), `counts` each line's rows.
	fn check(map: &DisplayMap, model: &[(usize, usize)], counts: &[u32]) {
		assert_eq!(map.folds(), model);
		let n = counts.len();
		let mut shown = vec![true; n];
		for &(header, last) in model {
			shown[header + 1..=last].fill(false);
		}
		let (mut row, mut header) = (0u64, 0);
		for line in 0..n {
			let folded = model.binary_search_by(|&(h, _)| h.cmp(&line)).is_ok();
			assert_eq!(map.is_folded(line), folded, "is_folded {line}");
			if shown[line] {
				header = line;
				assert_eq!(map.header_of(line), None, "header_of {line}");
				assert_eq!(map.row_of(line), row, "row_of {line}");
				let mut end = line;
				while end + 1 < n && !shown[end + 1] {
					end += 1;
				}
				assert_eq!(map.fold_end(line), (end > line).then_some(end), "fold_end {line}");
				for sub in 0..counts[line] {
					assert_eq!(map.slot(row + u64::from(sub)), Slot::Text(line, sub), "slot");
				}
				row += u64::from(counts[line]);
			} else {
				assert_eq!(map.header_of(line), Some(header), "header_of {line}");
				let end = map.row_of(header) + u64::from(counts[header]) - 1;
				assert_eq!(map.row_of(line), end, "row_of {line}");
				assert_eq!(map.fold_end(line), None, "fold_end {line}");
			}
		}
		assert_eq!(map.rows(), row);
	}

	#[test]
	fn folds_follow_random_folds_counts_and_multi_splice_edits_like_a_plain_list() {
		let mut seed = 0x9e37_79b9_7f4a_7c15u64;
		let mut next = move |n: usize| {
			seed ^= seed << 13;
			seed ^= seed >> 7;
			seed ^= seed << 17;
			(seed % n as u64) as usize
		};
		for _ in 0..20 {
			let mut counts = vec![1u32; 50 + next(200)];
			let mut map = DisplayMap::new(0..counts.len(), 4);
			map.set_wrap(Some(8), WrapMode::Whitespace);
			let mut model: Vec<(usize, usize)> = Vec::new();
			for _ in 0..60 {
				let lines = counts.len();
				match next(8) {
					0 | 1 if lines > 1 => {
						let mut folds = Vec::new();
						for _ in 0..=next(6) {
							let header = next(lines - 1);
							folds.push((header, header + 1 + next((lines - header - 1).min(12))));
						}
						let n = model.len();
						model.extend(&folds);
						model.sort_unstable();
						model.dedup();
						assert_eq!(map.fold(folds), model.len() > n);
					},
					2 if !model.is_empty() => {
						let header = model[next(model.len())].0;
						model.retain(|&(h, _)| h != header);
						assert!(map.unfold(|h, _| h == header));
					},
					3 => {
						let line = next(lines);
						let rows = 1 + next(3) as u32;
						map.set_count(line, rows);
						counts[line] = rows;
					},
					_ => {
						// One edit: up to six splices down the text, each from the
						// last line of what the one before inserted on.
						let mut splices = Vec::new();
						let mut from = next(lines);
						for _ in 0..=next(6) {
							let lines = counts.len();
							if from >= lines {
								break;
							}
							let at = from + next((lines - from).min(20));
							let removed = 1 + next((lines - at).min(4));
							let inserted = next(5).max(usize::from(lines == removed));
							let s = Splice { at, removed, inserted };
							model = model
								.iter()
								.filter_map(|&fold| fold_after(fold, s).map(|(fold, _)| fold))
								.collect();
							model.sort_unstable();
							model.dedup();
							counts.splice(at..at + removed, std::iter::repeat_n(1, inserted));
							splices.push(s);
							from = at + inserted.saturating_sub(1);
						}
						map.splice_all(&splices);
					},
				}
				check(&map, &model, &counts);
			}
		}
	}

	#[test]
	fn a_counted_long_line_never_puts_the_whole_line_in_one_row() {
		// Counted by the background pass before its row starts are in (or
		// after they left the kept few).
		let line = "word ".repeat(100_000);
		let text = rope(&format!("{line}\nx\n"));
		let mut map = DisplayMap::new(0..text.len_lines(), 4);
		map.set_wrap(Some(80), WrapMode::Whitespace);
		let n = wrap::rows(&line, 80, 4, false, WrapMode::Whitespace, |_| {});
		map.set_count(0, n);
		assert!(!map.touch_rows(0));
		for sub in [0, 1, n / 2, n - 1] {
			let (start, next) = map.row(&text, 0, sub);
			assert!(next - start.byte as usize <= 80, "row {sub}: {start:?}..{next}");
		}
		// The worker's row starts replace the stand-ins (the count held, the
		// rows moved); the same ones again change nothing.
		let mut starts = Vec::new();
		wrap::rows(&line, 80, 4, false, WrapMode::Whitespace, |r| starts.push(r));
		assert!(map.set_rows(0, starts.clone()));
		assert!(!map.set_rows(0, starts.clone()));
		assert!(map.touch_rows(0));
		assert_eq!(map.row(&text, 0, 1).0, starts[1]);
		let last = starts[n as usize - 1].byte as usize;
		assert_eq!(map.sub_of(&text, 0, last), n - 1);
		assert_eq!(map.sub_of(&text, 0, last - 1), n - 2);
	}

	#[test]
	fn stand_in_rows_of_a_wide_long_line_cover_it_and_keep_carets_on_them() {
		// 中 is 3 bytes and 2 columns: byte offsets and columns part ways.
		let line = "中".repeat(100_000);
		assert!(line.len() > limits::WRAP_SYNC_BYTES);
		let text = rope(&format!("{line}\nx\n"));
		let mut map = DisplayMap::new(0..text.len_lines(), 4);
		map.set_wrap(Some(80), WrapMode::Character);
		let n = wrap::rows(&line, 80, 4, false, WrapMode::Character, |_| {});
		map.set_count(0, n);
		assert!(!map.touch_rows(0));
		// The counted rows cover the whole line: the first starts at its
		// start, the last ends at its end, and each starts at a char, with
		// that char's column, no wider than a measured row.
		assert_eq!(map.row(&text, 0, 0).0.byte, 0);
		assert_eq!(map.row(&text, 0, n - 1).1, line.len(), "the last row ends the line");
		for sub in (0..20).chain(n / 2..n / 2 + 20).chain(n - 20..n) {
			let (start, next) = map.row(&text, 0, sub);
			let byte = start.byte as usize;
			assert!(next > byte && line.is_char_boundary(byte), "row {sub}: {byte}..{next}");
			assert_eq!(start.col as usize, byte / 3 * 2, "row {sub}");
			assert!((next - byte) / 3 * 2 <= 80, "row {sub}: {byte}..{next}");
		}
		// Every char of the first and the last rows, and the line's end: the
		// caret's row holds its byte, its display column fits the row, and
		// hitting it there comes back.
		let tail = line.len() - 600..line.len() + 1;
		for byte in (0..600).step_by(3).chain(tail.step_by(3)) {
			let (l, row, x) = map.point(&text, byte);
			let (start, next) = map.row(&text, 0, row as u32);
			assert_eq!(l, 0);
			let last = row == u64::from(n) - 1;
			assert!(
				start.byte as usize <= byte && (byte < next || (last && byte == next)),
				"byte {byte} on row {row}: {start:?}..{next}"
			);
			assert!(x <= 80, "byte {byte}: column {x}");
			assert_eq!(map.hit(&text, row, f64::from(x)), byte, "byte {byte}");
		}
		assert_eq!(map.point(&text, line.len()).1, u64::from(n) - 1, "the end is on the last row");
	}

	#[test]
	fn splices_above_an_inline_range_shift_it() {
		let mut map = DisplayMap::new(10..20, 4);
		map.splice(2, 1, 3);
		assert_eq!(map.lines(), 12..22);
		map.splice(15, 2, 0);
		assert_eq!(map.lines(), 12..20);
		map.splice(30, 1, 5);
		assert_eq!(map.lines(), 12..20);
	}

	#[test]
	fn long_lines_use_the_index_and_agree_with_short_walks() {
		let line: String = "ab\t中".repeat(20_000);
		let text = rope(&format!("{line}\n"));
		let mut map = DisplayMap::new(0..text.len_lines(), 4);
		for byte in [0, 3, 6, 70_001, 139_999] {
			let byte = line.floor_char_boundary(byte);
			let (_, _, col) = map.point(&text, byte);
			assert_eq!(col, cells::col_from(&line, (0, 0), byte, 4));
			assert_eq!(map.hit(&text, 0, f64::from(col)), byte, "{byte}");
		}
	}

	#[test]
	fn a_hit_past_a_wrapped_rows_end_ignores_checkpoints_on_later_rows() {
		// Rows of under 80 columns over an indexed line: a point far right
		// of the row ending just before the 4096 checkpoint reaches past it,
		// onto the next row.
		let line = "x".repeat(limits::COLUMN_INDEX_BYTES * 2);
		let text = rope(&format!("{line}\n"));
		let mut map = DisplayMap::new(0..text.len_lines(), 4);
		map.set_wrap(Some(80), WrapMode::Character);
		map.measure(&text, 0);
		let sub = (0..map.line_rows(0))
			.find(|&sub| map.row(&text, 0, sub).1 > 4096)
			.unwrap()
			- 1;
		let (start, next) = map.row(&text, 0, sub);
		assert!(next < 4096);
		let hit = map.hit(&text, u64::from(sub), 200.0);
		assert!((start.byte as usize..next).contains(&hit), "{hit} not in {start:?}..{next}");
	}
}
