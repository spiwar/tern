//! Long command output: a budget per command in the scrollback, and folds.
//!
//! With [`crate::Config::fold_long_output`] on and a fold length set
//! ([`crate::SurfaceEnv::fold_lines`]), a shell command's output (from its
//! `OSC 133;C` row to its `D` or the next prompt) keeps at most a budget of
//! lines in the scrollback, an eighth of its cap or the fold length if that
//! is more ([`Screen::output_budget`]), so one command can no longer push
//! every earlier one out. Past the first half of the budget a marker line
//! goes in; once the lines after it outgrow the other half, whole cold
//! pages right after the marker leave the scrollback as they were packed
//! (the *overflow*) while the newest lines keep coming. The overflow stays
//! aside (up to [`KEEP_BYTES`] of packed lines per screen, the oldest going
//! first, so a `seq 1 500000` or a long `git log` is kept whole), the
//! marker counts it, and clicking the marker hands the embedder the
//! command's whole output as text ([`Screen::click_marker`]).
//!
//! A finished command that printed more lines than the fold length folds:
//! the scrollback lines between its first [`FOLD_HEAD`] and last [`FOLD_TAIL`]
//! lines (some of those may be on the grid) leave it for a marker line that
//! counts every line not shown, and clicking the marker, or
//! [`Screen::toggle_fold_in_view`], puts them back after it and takes them
//! out again. Folded lines still count against the scrollback cap, as if
//! they were shown; markers among them (an overflow) fold with them.
//! [`Screen::toggle_command_fold`] folds a finished command's shorter output
//! the same way on request.
//!
//! Markers are ordinary dim lines that the screen indexes by absolute line,
//! as it indexes prompt bars: the index follows lines leaving either end, a
//! resize rewrapping them, a restore prepending history, and the splices
//! themselves. Nothing of it is in snapshots: a restored screen shows its
//! markers as text that does nothing. Output that anchors surfaces, carries
//! prompt bars, places images (their placements follow rows) or feeds a
//! lens is left alone, and folds stay as they are while images are placed.

use std::{collections::VecDeque, fmt::Write as _};

use super::{Screen, marks::Marker as SearchMarker, packer::Packed, scrollback::PAGE};
use crate::{
	cell::{Attrs, Color, Line, Pen, Prompt, Style},
	prompt_bar::RowBar,
	reflow::{self, Reflow},
};

/// Output lines a fold keeps above its marker.
const FOLD_HEAD: usize = 10;
/// Output lines a fold keeps below its marker (the grid's among them).
const FOLD_TAIL: usize = 10;
/// The share of the scrollback cap one command's output may keep: an
/// eighth.
const BUDGET_SHARE: usize = 8;
/// The least budget, however small the cap.
const MIN_BUDGET: usize = 8 * PAGE;
/// Packed bytes of overflow a screen keeps, as much as its surfaces may
/// take; the oldest go first.
const KEEP_BYTES: usize = 64 << 20;
/// Most lines after a splice that move by being popped off the end and
/// pushed back; past this the scrollback is rebuilt a page at a time.
const NEAR: usize = 4 * PAGE;

/// What a click on a marker did ([`Screen::click_marker`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkerClick {
	/// Its lines went back into the scrollback.
	Unfolded,
	/// Its lines left the scrollback again.
	Folded,
	/// It stands for output past its command's budget: the command's whole
	/// output, for the embedder to show.
	Output(String),
}

/// How a finished command's output shows, when it folds or can
/// ([`Screen::toggle_command_fold`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputFold {
	/// Every line shows.
	Open,
	/// Its middle is folded away behind a marker.
	Folded,
}

/// Lines out of the scrollback, oldest first, packed a run at a time.
#[derive(Debug, Default)]
struct Store {
	/// Packed runs, each with its line count.
	runs:  VecDeque<(Packed, usize)>,
	/// Lines held.
	len:   usize,
	/// Packed bytes held.
	bytes: usize,
	/// The width they were laid out at.
	cols:  usize,
}

impl Store {
	/// An empty store of `cols`-wide lines.
	fn new(cols: usize) -> Self {
		Self { cols, ..Self::default() }
	}

	/// Appends `lines`, packed and compressed on this thread.
	fn push(&mut self, lines: Vec<Line>) {
		if lines.is_empty() {
			return;
		}
		let n = lines.len();
		// Nothing here reuses the cells' buffers; compress so bounded overflow
		// stores retain as much output as possible.
		let packed = Packed::here(lines).into_compressed();
		self.bytes += packed.bytes().len();
		self.runs.push_back((packed, n));
		self.len += n;
	}

	/// Appends a page as the scrollback packed it (waiting for a packer
	/// still at it, releasing its buffers and compressing uncompressed pages).
	fn push_page(&mut self, packed: Packed) {
		let packed = packed.into_compressed();
		self.bytes += packed.bytes().len();
		self.runs.push_back((packed, PAGE));
		self.len += PAGE;
	}

	/// Drops the oldest run, returning the lines and bytes it held.
	fn drop_front(&mut self) -> (usize, usize) {
		let Some((packed, n)) = self.runs.pop_front() else {
			return (0, 0);
		};
		let bytes = packed.bytes().len();
		self.len -= n;
		self.bytes -= bytes;
		(n, bytes)
	}

	/// Every line, oldest first, a run decoded at a time.
	fn lines(&self) -> impl Iterator<Item = Line> + '_ {
		self.runs.iter().flat_map(|(packed, n)| decode(packed, *n))
	}

	/// Runs `f` on every line (`f` says whether it changed it), packing a
	/// changed run again.
	fn for_each_mut<F: FnMut(&mut Line) -> bool>(&mut self, f: &mut F) {
		for (packed, n) in &mut self.runs {
			let mut lines = decode(packed, *n);
			if lines
				.iter_mut()
				.fold(false, |changed, line| f(line) | changed)
			{
				let again = Packed::here(lines).into_compressed();
				self.bytes = self.bytes - packed.bytes().len() + again.bytes().len();
				*packed = again;
			}
		}
	}
}

/// The `n` lines `packed` holds (blank ones if it does not decode).
fn decode(packed: &Packed, n: usize) -> Vec<Line> {
	packed
		.decode_lines()
		.ok()
		.filter(|lines| lines.len() == n)
		.unwrap_or_else(|| vec![Line::default(); n])
}

/// A marker line in the scrollback and the lines it stands for.
#[derive(Debug)]
struct Marker {
	/// The marker's absolute line.
	abs:  u64,
	/// What it stands for.
	kind: Kind,
}

impl Marker {
	/// Output lines it stands for.
	fn lines(&self) -> u64 {
		match &self.kind {
			Kind::Overflow { store, dropped } => store.len as u64 + dropped,
			Kind::Fold { hidden, .. } => *hidden,
		}
	}
}

/// What a marker stands for.
#[derive(Debug)]
enum Kind {
	/// Output past its command's budget, shown nowhere; `dropped` of its
	/// oldest lines are no longer kept either.
	Overflow { store: Store, dropped: u64 },
	/// A finished command's output folded away: in `store` (with the
	/// markers among it, by line within it) while folded, the `len` lines
	/// right after the marker while `open`; `hidden` output lines in all.
	Fold { store: Store, open: bool, len: usize, hidden: u64, nested: Vec<(usize, Marker)> },
}

/// Whether `m` folds.
const fn is_fold(m: &Marker) -> bool {
	matches!(m.kind, Kind::Fold { .. })
}

/// The running command's output.
#[derive(Clone, Copy, Debug)]
struct Running {
	/// Absolute line it starts on.
	start:    u64,
	/// The newest marker is its overflow marker.
	overflow: bool,
}

/// The screen's markers and the running command's budget.
#[derive(Debug, Default)]
pub(super) struct Elided {
	/// Markers in the scrollback, by ascending absolute line.
	markers: VecDeque<Marker>,
	/// The running command's output, while one started with `OSC 133;C`.
	running: Option<Running>,
	/// Lines folded markers hold: they count against the scrollback cap.
	folded:  usize,
	/// Packed bytes overflow stores hold, folded ones included.
	kept:    usize,
}

impl Elided {
	/// Lines held by folds, which count against the scrollback cap.
	pub(super) const fn folded(&self) -> usize {
		self.folded
	}

	/// Forgets every marker (the scrollback was cleared).
	pub(super) fn clear(&mut self) {
		self.markers.clear();
		self.folded = 0;
		self.kept = 0;
		if let Some(run) = &mut self.running {
			run.overflow = false;
		}
	}

	/// Takes what marker `m` holds off the counts (it left).
	fn forget(&mut self, m: &Marker) {
		match &m.kind {
			Kind::Overflow { store, .. } => self.kept = self.kept.saturating_sub(store.bytes),
			Kind::Fold { store, open, nested, .. } => {
				if !open {
					self.folded = self.folded.saturating_sub(store.len);
				}
				for (_, inner) in nested {
					self.forget(inner);
				}
			},
		}
	}

	/// Runs `f` on every line the markers hold (`f` says whether it
	/// changed it): renumbering hyperlinks.
	pub(super) fn for_each_mut<F: FnMut(&mut Line) -> bool>(&mut self, f: &mut F) {
		/// [`Elided::for_each_mut`] for one marker and those it holds.
		fn visit<F: FnMut(&mut Line) -> bool>(m: &mut Marker, f: &mut F) {
			match &mut m.kind {
				Kind::Overflow { store, .. } => store.for_each_mut(f),
				Kind::Fold { store, nested, .. } => {
					store.for_each_mut(f);
					for (_, inner) in nested {
						visit(inner, f);
					}
				},
			}
		}
		/// The packed bytes the overflow stores of `m` and those it holds take.
		fn kept(m: &Marker) -> usize {
			match &m.kind {
				Kind::Overflow { store, .. } => store.bytes,
				Kind::Fold { nested, .. } => nested.iter().map(|(_, inner)| kept(inner)).sum(),
			}
		}
		for m in &mut self.markers {
			visit(m, f);
		}
		// Packed again, the stores may take more or less.
		self.kept = self.markers.iter().map(kept).sum();
	}

	/// The running command's overflow marker is gone: a later line starts
	/// another.
	fn check_running(&mut self) {
		let Some(start) = self.running.map(|run| run.start) else {
			return;
		};
		let kept = self
			.markers
			.back()
			.is_some_and(|m| m.abs >= start && !is_fold(m));
		if let Some(run) = &mut self.running {
			run.overflow &= kept;
		}
	}
}

/// Rows a reflow writes, as a list.
struct Rows(Vec<Line>);

impl reflow::Output for Rows {
	fn len(&self) -> usize {
		self.0.len()
	}

	fn push(&mut self, line: Line) {
		self.0.push(line);
	}

	fn put_bar(&mut self, index: usize, bar: RowBar) {
		if let Some(line) = self.0.get_mut(index) {
			line.bar.get_or_insert(bar);
		}
	}
}

/// The `count` lines of `lines` rewrapped to `cols` columns, rewriting the
/// points in `track` to rows of the result.
fn rewrap(
	lines: impl Iterator<Item = Line>,
	count: usize,
	cols: usize,
	track: &mut [(usize, usize)],
) -> Vec<Line> {
	let mut reflow = Reflow::new(Rows(Vec::with_capacity(count)), cols, track, count);
	for line in lines {
		reflow.push(line);
	}
	reflow.finish().0
}

/// `n` with thousands separated by commas.
fn count(n: u64) -> String {
	let digits = n.to_string();
	let mut out = String::with_capacity(digits.len() + digits.len() / 3);
	for (i, c) in digits.chars().enumerate() {
		if i > 0 && (digits.len() - i).is_multiple_of(3) {
			out.push(',');
		}
		out.push(c);
	}
	out
}

/// An overflow marker's text for `lines` lines out.
fn overflow_text(lines: u64) -> String {
	if lines == 0 {
		String::from("⋯ lines over this command's output limit are taken out here")
	} else {
		format!(
			"⋯ {} lines over this command's output limit · click for the whole output",
			count(lines)
		)
	}
}

/// A fold marker's text for `lines` lines folded away (`open`: shown).
fn fold_text(lines: u64, open: bool) -> String {
	if open {
		format!("▾ {} lines", count(lines))
	} else {
		format!("▸ {} more lines", count(lines))
	}
}

/// Appends `line`'s text to `out`, a newline after it unless it continues
/// on the next.
fn push_line(line: &Line, out: &mut String) {
	for col in 0..line.content_len() {
		line.push_text(col, out);
	}
	if !line.wrapped {
		out.push('\n');
	}
}

/// Appends the text of the lines `store` holds to `out`, a marker among
/// them (`nested`, by line within it) by what it stands for.
fn store_text(store: &Store, nested: &[(usize, Marker)], out: &mut String) {
	let mut nested = nested.iter().peekable();
	for (at, line) in store.lines().enumerate() {
		if let Some((_, m)) = nested.next_if(|(n, _)| *n == at) {
			marker_text(m, out);
		} else {
			push_line(&line, out);
		}
	}
}

/// Appends the text of the lines `m` stands for to `out`; nothing for an
/// open fold, whose lines follow it.
fn marker_text(m: &Marker, out: &mut String) {
	match &m.kind {
		Kind::Overflow { store, dropped } => {
			if *dropped > 0 {
				let _ = writeln!(out, "[⋯ {} lines no longer kept ⋯]", count(*dropped));
			}
			store_text(store, &[], out);
		},
		Kind::Fold { store, open: false, nested, .. } => store_text(store, nested, out),
		Kind::Fold { open: true, .. } => {},
	}
}

impl Screen {
	/// Lines one command's output keeps in the scrollback: an eighth of the
	/// cap, or the fold length if more, so output too short to fold keeps
	/// every line.
	fn output_budget(&self) -> usize {
		(self.scroll.history_cap / BUDGET_SHARE)
			.max(MIN_BUDGET)
			.max(self.fold_lines().unwrap_or(0))
	}

	/// Whether visible row `row` is a marker standing for output out of the
	/// scrollback: a click on it does something ([`Screen::click_marker`]).
	#[must_use]
	pub fn marker_at(&self, row: u16) -> bool {
		self.marker_index(row).is_some()
	}

	/// Range-row counterpart of [`Screen::marker_at`].
	#[must_use]
	pub fn marker_at_range(&self, row: i64) -> bool {
		self.marker_index_at_range(row).is_some()
	}

	/// The fold whose marker visible row `row` shows: the output lines it
	/// stands for and whether they show (open); `None` off a fold's marker
	/// (an overflow's included). Touch hosts draw a control over it.
	#[must_use]
	pub fn fold_at(&self, row: u16) -> Option<(u64, bool)> {
		match self.shell.elided.markers[self.marker_index(row)?].kind {
			Kind::Fold { hidden, open, .. } => Some((hidden, open)),
			Kind::Overflow { .. } => None,
		}
	}

	/// Range-row counterpart of [`Screen::fold_at`].
	#[must_use]
	pub fn fold_at_range(&self, row: i64) -> Option<(u64, bool)> {
		match self.shell.elided.markers[self.marker_index_at_range(row)?].kind {
			Kind::Fold { hidden, open, .. } => Some((hidden, open)),
			Kind::Overflow { .. } => None,
		}
	}

	/// A click on visible row `row`: a fold's marker folds or unfolds its
	/// lines, an overflow's gives its command's whole output; `None` off a
	/// marker.
	pub fn click_marker(&mut self, row: u16) -> Option<MarkerClick> {
		let i = self.marker_index(row)?;
		self.activate(i)
	}

	/// Range-row counterpart of [`Screen::click_marker`].
	pub fn click_marker_at_range(&mut self, row: i64) -> Option<MarkerClick> {
		let i = self.marker_index_at_range(row)?;
		self.activate(i)
	}

	/// Folds or unfolds the fold nearest the view: the last one at or above
	/// its bottom row, else the newest. False when there is none.
	pub fn toggle_fold_in_view(&mut self) -> bool {
		if self.alt_screen() {
			return false;
		}
		let bottom = self.abs_row(self.rows - 1);
		let markers = &self.shell.elided.markers;
		let Some(i) = markers
			.iter()
			.rposition(|m| is_fold(m) && m.abs <= bottom)
			.or_else(|| markers.iter().rposition(is_fold))
		else {
			return false;
		};
		self.activate(i).is_some()
	}

	/// Unfolds every folded command output holding a line `marker` finds,
	/// so a search of the scrollback marks and reaches what folds hide: as
	/// a click on each fold's marker, which also folds it back. Nothing on
	/// the alternate screen or while images are placed. True when one
	/// opened.
	pub fn unfold_matches(&mut self, marker: &SearchMarker) -> bool {
		if self.alt_screen() || self.gfx.main.has_any_images() {
			return false;
		}
		let mut opened = false;
		// Newest first: unfolding puts the markers a fold held after it.
		for i in (0..self.shell.elided.markers.len()).rev() {
			let Kind::Fold { store, open: false, .. } = &self.shell.elided.markers[i].kind else {
				continue;
			};
			if store.lines().any(|line| marker.finds(&line)) {
				self.unfold(i);
				opened = true;
			}
		}
		opened
	}

	/// The index of the marker visible row `row` shows.
	fn marker_index(&self, row: u16) -> Option<usize> {
		let row = usize::from(row);
		if self.alt_screen() || row >= self.rows {
			return None;
		}
		self.marker_index_at_range(self.range_row(row))
	}

	/// The index of the marker range row `row` shows.
	fn marker_index_at_range(&self, row: i64) -> Option<usize> {
		if self.alt_screen() {
			return None;
		}
		let min = -(self.scroll.history.len() as i64);
		let max = (self.rows as i64).saturating_sub(1);
		if row < min || row > max {
			return None;
		}
		let abs = self.abs_of_range(row);
		self
			.shell
			.elided
			.markers
			.binary_search_by_key(&abs, |m| m.abs)
			.ok()
	}

	/// Does what clicking marker `i` does: nothing for a fold while images
	/// are placed, whose placements would not follow the lines.
	fn activate(&mut self, i: usize) -> Option<MarkerClick> {
		let abs = self.shell.elided.markers[i].abs;
		let open = match &self.shell.elided.markers[i].kind {
			Kind::Overflow { .. } => None,
			Kind::Fold { open, .. } => Some(*open),
		};
		if open.is_some() && self.gfx.main.has_any_images() {
			return None;
		}
		Some(match open {
			None => MarkerClick::Output(self.whole_output(abs)),
			Some(false) => {
				self.unfold(i);
				MarkerClick::Unfolded
			},
			Some(true) => {
				self.refold(i);
				MarkerClick::Folded
			},
		})
	}

	/// Lines past which a finished command's output folds, while long
	/// output keeps to a budget and folds: [`crate::Config::fold_long_output`]
	/// on and a length set ([`crate::SurfaceEnv::fold_lines`]).
	fn fold_lines(&self) -> Option<usize> {
		let lines = self
			.tsp
			.surfaces
			.env
			.fold_lines
			.filter(|_| self.config.fold_long_output)?;
		Some(usize::try_from(lines.get()).unwrap_or(usize::MAX))
	}

	/// Whether long command output keeps to a budget and folds.
	fn folds_output(&self) -> bool {
		self.fold_lines().is_some()
	}

	/// Whether output from absolute line `start` on may leave the
	/// scrollback: none of it anchors a surface or carries a prompt bar, no
	/// image is placed (placements follow rows, not lines) and no lens reads
	/// it.
	fn elidable(&self, start: u64) -> bool {
		self.folds_output()
			&& !self.alt_screen()
			&& self.shell.lens.is_none()
			&& !self.gfx.main.has_any_images()
			&& self.tsp.anchors.back().is_none_or(|&(abs, _)| abs < start)
			&& self
				.grid
				.iter()
				.enumerate()
				.all(|(r, line)| line.surface.is_none() || self.scroll.pushed + (r as u64) < start)
			&& self
				.shell
				.bar_index
				.back()
				.is_none_or(|(abs, _)| *abs < start)
	}

	/// `OSC 133;C`: a command's output starts on the cursor's row.
	pub(super) fn elide_started(&mut self) {
		let running = (self.folds_output() && !self.alt_screen()).then(|| Running {
			start:    self.scroll.pushed + self.cursor.row as u64,
			overflow: false,
		});
		self.shell.elided.running = running;
	}

	/// A line entered the scrollback ([`Screen::push_history`]): past half
	/// the running command's budget its overflow marker goes in, and past
	/// the budget pages after the marker leave.
	pub(super) fn elide_pushed(&mut self) {
		let Some(run) = self.shell.elided.running else {
			return;
		};
		let budget = self.output_budget();
		let head = budget / 2;
		if !run.overflow {
			// The marker takes a page's last line, so the lines after it
			// come in whole pages.
			if self.scroll.pushed.saturating_sub(run.start) < head as u64
				|| self.scroll.history.slot(self.scroll.history.len()) != PAGE - 1
				|| !self.elidable(run.start)
			{
				return;
			}
			// The line above may not continue into the marker.
			if let Some(last) = self.scroll.history.len().checked_sub(1)
				&& let Some(line) = self.scroll.history.get_mut(last)
			{
				line.wrapped = false;
			}
			let abs = self.scroll.pushed;
			let store = Store::new(self.cols);
			self
				.shell
				.elided
				.markers
				.push_back(Marker { abs, kind: Kind::Overflow { store, dropped: 0 } });
			if let Some(run) = &mut self.shell.elided.running {
				run.overflow = true;
			}
			let line = self.marker_line(&overflow_text(0));
			self.push_history(line);
			return;
		}
		let Some(marker) = self.shell.elided.markers.back().map(|m| m.abs) else {
			return;
		};
		let tail = budget - head;
		let chunk = (tail / 2 / PAGE).max(1) * PAGE;
		let after = self.scroll.pushed.saturating_sub(marker + 1);
		if after < (tail + chunk) as u64 || !self.elidable(run.start) {
			return;
		}
		let len = self.scroll.history.len();
		let oldest = self.scroll.pushed - len as u64;
		let Some(first) = marker
			.checked_sub(oldest)
			.and_then(|i| usize::try_from(i).ok())
			.map(|i| i + 1)
		else {
			return;
		};
		let pages = (usize::try_from(after).unwrap_or(usize::MAX) - tail) / PAGE;
		let taken = self.scroll.history.remove_pages(first, pages);
		if taken.is_empty() {
			// A resize moved the pages off their bounds: the next page's
			// end starts another marker.
			if self.scroll.history.slot(first) != 0
				&& let Some(run) = &mut self.shell.elided.running
			{
				run.overflow = false;
			}
			return;
		}
		let removed = taken.len() * PAGE;
		self.history_spliced(marker + 1, removed as u64, 0, len);
		let (mut lines, mut bytes) = (0, 0);
		if let Some(Marker { kind: Kind::Overflow { store, dropped }, .. }) =
			self.shell.elided.markers.back_mut()
		{
			let before = store.bytes;
			for page in taken {
				store.push_page(page);
			}
			lines = store.len as u64 + *dropped;
			bytes = store.bytes - before;
		}
		self.shell.elided.kept += bytes;
		self.shed();
		self.set_marker_text(marker, &overflow_text(lines));
	}

	/// Drops the oldest overflow lines past [`KEEP_BYTES`], oldest command
	/// first, counting them in their markers.
	fn shed(&mut self) {
		/// [`Screen::shed`] in marker `m` and those it holds.
		fn shed_in(m: &mut Marker, kept: &mut usize, limit: usize) -> bool {
			match &mut m.kind {
				Kind::Overflow { store, dropped } => {
					let before = *dropped;
					while *kept > limit && store.len > 0 {
						let (n, bytes) = store.drop_front();
						*kept = kept.saturating_sub(bytes);
						*dropped += n as u64;
					}
					*dropped != before
				},
				Kind::Fold { nested, .. } => {
					let mut changed = false;
					for (_, inner) in nested {
						if *kept <= limit {
							break;
						}
						changed |= shed_in(inner, kept, limit);
					}
					changed
				},
			}
		}
		let limit = KEEP_BYTES;
		let Elided { markers, kept, .. } = &mut self.shell.elided;
		let mut texts = Vec::new();
		for m in markers.iter_mut() {
			if *kept <= limit {
				break;
			}
			if shed_in(m, kept, limit) && !is_fold(m) {
				texts.push((m.abs, overflow_text(m.lines())));
			}
		}
		for (abs, text) in texts {
			self.set_marker_text(abs, &text);
		}
	}

	/// The running command ended (`OSC 133;D`, or the next prompt): output
	/// longer than the fold length folds.
	pub(super) fn elide_finished(&mut self) {
		let Some(run) = self.shell.elided.running.take() else {
			return;
		};
		let Some(least) = self.fold_lines().filter(|_| self.elidable(run.start)) else {
			return;
		};
		let oldest = self.scroll.pushed - self.scroll.history.len() as u64;
		let row = self.cursor.row.min(self.rows - 1);
		let end = self.scroll.pushed + row as u64 + u64::from(self.cursor.col > 0);
		let start = run.start.max(oldest);
		let least = least.max(FOLD_HEAD + FOLD_TAIL + 2);
		if end.saturating_sub(start) <= least as u64 {
			return;
		}
		let lo = start + FOLD_HEAD as u64;
		let hi = end.saturating_sub(FOLD_TAIL as u64).min(self.scroll.pushed);
		if hi < lo + 2 {
			return;
		}
		self.fold(lo, hi);
	}

	/// How the finished output starting on range row `output` shows; `None`
	/// when it can't fold: too few of its lines are in the scrollback, or
	/// images are placed, whose placements would not follow the lines.
	pub(super) fn output_fold(&self, output: i64) -> Option<OutputFold> {
		if !self.config.fold_long_output || self.gfx.main.has_any_images() {
			return None;
		}
		if let Some(i) = self.output_marker(output) {
			return match self.shell.elided.markers[i].kind {
				Kind::Fold { open: false, .. } => Some(OutputFold::Folded),
				_ => Some(OutputFold::Open),
			};
		}
		// Reads only the rows the least output that folds takes: this is
		// asked for every command a draw shows. With them there,
		// [`Screen::toggle_output_fold`] has lines to fold whatever follows.
		let least = FOLD_HEAD + FOLD_TAIL + 2;
		let end = output + least as i64;
		let in_history = self.scroll.pushed >= self.abs_of_range(output) + FOLD_HEAD as u64 + 2;
		(in_history
			&& end <= self.output_limit()
			&& (output + 1..end).all(|row| {
				self
					.line_at_range(row)
					.is_some_and(|line| line.prompt != Prompt::Start && line.surface.is_none())
			}))
		.then_some(OutputFold::Open)
	}

	/// The range row the newest output ends before while no prompt follows
	/// it: the cursor's, or the one below when that holds text.
	fn output_limit(&self) -> i64 {
		self.cursor.row as i64 + i64::from(self.cursor.col > 0)
	}

	/// Folds the finished output starting on range row `output`, or unfolds
	/// it; how it shows then, `None` when nothing changed. A surface among
	/// its lines can't go behind a marker: it stays, the lines before it fold.
	pub(super) fn toggle_output_fold(&mut self, output: i64) -> Option<OutputFold> {
		if let Some(i) = self.output_marker(output) {
			return match self.activate(i)? {
				MarkerClick::Unfolded => Some(OutputFold::Open),
				MarkerClick::Folded => Some(OutputFold::Folded),
				MarkerClick::Output(_) => None,
			};
		}
		let start = self.abs_of_range(output);
		let limit = self.output_limit();
		let end = (output + 1..limit)
			.find(|&row| self.starts_prompt(row))
			.unwrap_or(limit);
		let lo = start + FOLD_HEAD as u64;
		let anchors = &self.tsp.anchors;
		let surface = anchors
			.get(anchors.partition_point(|&(abs, _)| abs < lo))
			.map_or(u64::MAX, |&(abs, _)| abs);
		let hi = self
			.abs_of_range(end)
			.saturating_sub(FOLD_TAIL as u64)
			.min(self.scroll.pushed)
			.min(surface);
		if hi < lo + 2 {
			return None;
		}
		self.fold(lo, hi);
		Some(OutputFold::Folded)
	}

	/// The index of the fold of the output starting on range row `output`:
	/// its first marker, near its start and before the next prompt.
	fn output_marker(&self, output: i64) -> Option<usize> {
		/// Rows the lines above a fold's marker may take, wrapped.
		const REACH: u64 = 512;
		let start = self.abs_of_range(output);
		let markers = &self.shell.elided.markers;
		let i = markers.partition_point(|m| m.abs < start);
		let rows = markers.get(i).filter(|m| is_fold(m))?.abs - start;
		(rows <= REACH
			&& !(output + 1..output + rows.cast_signed()).any(|row| self.starts_prompt(row)))
		.then_some(i)
	}

	/// Folds scrollback lines `lo..hi` (absolute) away behind a marker.
	fn fold(&mut self, lo: u64, hi: u64) {
		let len = self.scroll.history.len();
		let oldest = self.scroll.pushed - len as u64;
		let (Ok(at), Ok(n)) = (usize::try_from(lo - oldest), usize::try_from(hi - lo)) else {
			return;
		};
		let nested = self.take_markers(lo, hi);
		let hidden = (n - nested.len()) as u64 + nested.iter().map(|(_, m)| m.lines()).sum::<u64>();
		// The line above may not continue into the marker.
		if let Some(line) = at
			.checked_sub(1)
			.and_then(|i| self.scroll.history.get_mut(i))
		{
			line.wrapped = false;
		}
		let marker = self.marker_line(&fold_text(hidden, false));
		let store = self.splice(at, n, std::iter::once(marker));
		self.history_spliced(lo, n as u64, 1, len);
		let i = self.shell.elided.markers.partition_point(|m| m.abs < lo);
		let kind = Kind::Fold { store, open: false, len: n, hidden, nested };
		self
			.shell
			.elided
			.markers
			.insert(i, Marker { abs: lo, kind });
		self.shell.elided.folded += n;
	}

	/// Puts fold `i`'s lines back after its marker.
	fn unfold(&mut self, i: usize) {
		let abs = self.shell.elided.markers[i].abs;
		let len = self.scroll.history.len();
		let oldest = self.scroll.pushed - len as u64;
		let Some(at) = abs
			.checked_sub(oldest)
			.and_then(|i| usize::try_from(i).ok())
			.map(|i| i + 1)
		else {
			return;
		};
		let Kind::Fold { store, open, nested, hidden, .. } = &mut self.shell.elided.markers[i].kind
		else {
			return;
		};
		if *open {
			return;
		}
		*open = true;
		let store = std::mem::take(store);
		let mut nested = std::mem::take(nested);
		let hidden = *hidden;
		let n = if store.cols == self.cols {
			self.splice(at, 0, store.lines());
			store.len
		} else {
			// Laid out at another width: rewrapped first, the markers among
			// the lines going with theirs.
			let mut track: Vec<(usize, usize)> = nested.iter().map(|&(off, _)| (off, 0)).collect();
			let rows = rewrap(store.lines(), store.len, self.cols, &mut track);
			for ((off, _), &(row, _)) in nested.iter_mut().zip(&track) {
				*off = row;
			}
			let n = rows.len();
			self.splice(at, 0, rows.into_iter());
			n
		};
		self.history_spliced(abs + 1, 0, n as u64, len);
		let mut texts = Vec::new();
		for (k, (off, mut m)) in nested.into_iter().enumerate() {
			m.abs = abs + 1 + off as u64;
			// An overflow may have shed lines while folded.
			if !is_fold(&m) {
				texts.push((m.abs, overflow_text(m.lines())));
			}
			self.shell.elided.markers.insert(i + 1 + k, m);
		}
		for (line, text) in texts {
			self.set_marker_text(line, &text);
		}
		if let Kind::Fold { len, .. } = &mut self.shell.elided.markers[i].kind {
			*len = n;
		}
		self.shell.elided.folded = self.shell.elided.folded.saturating_sub(store.len);
		self.set_marker_text(abs, &fold_text(hidden, true));
	}

	/// Takes open fold `i`'s lines out again.
	fn refold(&mut self, i: usize) {
		let abs = self.shell.elided.markers[i].abs;
		let (n, hidden) = match &self.shell.elided.markers[i].kind {
			Kind::Fold { open: true, len, hidden, .. } => (*len, *hidden),
			_ => return,
		};
		let len = self.scroll.history.len();
		let oldest = self.scroll.pushed - len as u64;
		let Some(at) = abs
			.checked_sub(oldest)
			.and_then(|i| usize::try_from(i).ok())
			.map(|i| i + 1)
		else {
			return;
		};
		let n = n.min(len.saturating_sub(at));
		let nested = self.take_markers(abs + 1, abs + 1 + n as u64);
		let store = self.splice(at, n, std::iter::empty());
		self.history_spliced(abs + 1, n as u64, 0, len);
		if let Kind::Fold { store: kept, open, nested: held, .. } =
			&mut self.shell.elided.markers[i].kind
		{
			*kept = store;
			*open = false;
			*held = nested;
		}
		self.shell.elided.folded += n;
		self.set_marker_text(abs, &fold_text(hidden, false));
	}

	/// Takes the markers on absolute lines `lo..hi` out of the index, by
	/// line from `lo`.
	fn take_markers(&mut self, lo: u64, hi: u64) -> Vec<(usize, Marker)> {
		let markers = &mut self.shell.elided.markers;
		let from = markers.partition_point(|m| m.abs < lo);
		let to = markers.partition_point(|m| m.abs < hi);
		let taken = markers
			.drain(from..to)
			.map(|m| (usize::try_from(m.abs - lo).unwrap_or(usize::MAX), m))
			.collect();
		self.shell.elided.check_running();
		taken
	}

	/// Replaces scrollback lines `at..at + remove` (indices) with `insert`,
	/// returning the removed ones packed; the caller fixes what is indexed
	/// by line ([`Screen::history_spliced`]). A few lines after the splice
	/// move by being popped off and pushed back, more by rebuilding the
	/// scrollback a page at a time, as a resize does.
	fn splice(&mut self, at: usize, remove: usize, insert: impl Iterator<Item = Line>) -> Store {
		let mut store = Store::new(self.cols);
		let after = self.scroll.history.len().saturating_sub(at + remove);
		if after <= NEAR {
			let mut kept: Vec<Line> = (0..after)
				.filter_map(|_| self.scroll.history.pop_back())
				.collect();
			// Popped newest first: the removed lines a page at a time, each
			// turned back around.
			let mut runs = Vec::new();
			let mut run = Vec::new();
			for _ in 0..remove {
				let Some(line) = self.scroll.history.pop_back() else {
					break;
				};
				run.push(line);
				if run.len() == PAGE {
					run.reverse();
					runs.push(std::mem::take(&mut run));
				}
			}
			run.reverse();
			runs.push(run);
			for run in runs.into_iter().rev() {
				store.push(run);
			}
			for line in insert {
				self.scroll.history.push_back(line);
			}
			kept.reverse();
			for line in kept {
				self.scroll.history.push_back(line);
			}
		} else {
			let old = std::mem::take(&mut self.scroll.history);
			let mut insert = Some(insert);
			let mut run = Vec::new();
			for (i, line) in old.into_lines().enumerate() {
				if i == at
					&& let Some(lines) = insert.take()
				{
					for line in lines {
						self.scroll.history.push_back(line);
					}
				}
				if (at..at + remove).contains(&i) {
					run.push(line);
					if run.len() == PAGE {
						store.push(std::mem::take(&mut run));
					}
				} else {
					self.scroll.history.push_back(line);
				}
			}
			if let Some(lines) = insert {
				for line in lines {
					self.scroll.history.push_back(line);
				}
			}
			store.push(run);
		}
		store
	}

	/// Scrollback lines `at..at + removed` (absolute; `len` lines before)
	/// gave way to `inserted` others: the absolute numbers after them move,
	/// with everything indexed by them, and the view stays on its text (on
	/// the splice when its text left). A selection reaching the splice
	/// goes.
	fn history_spliced(&mut self, at: u64, removed: u64, inserted: u64, len: usize) {
		let oldest = self.scroll.pushed - len as u64;
		let index = usize::try_from(at - oldest).unwrap_or(usize::MAX);
		let (gone, came) = (removed as usize, inserted as usize);
		let top = len - self.scroll.offset.min(len);
		let top = if top < index {
			top
		} else if top < index + gone {
			index
		} else {
			top - gone + came
		};
		let now = self.scroll.history.len();
		self.scroll.offset = now.saturating_sub(top);
		self.scroll.pushed = self.scroll.pushed - removed + inserted;
		self.renumber(at);
		let end = at + removed;
		let shift = move |abs: &mut u64| {
			if *abs >= end {
				*abs = *abs - removed + inserted;
			}
		};
		for (abs, _) in &mut self.tsp.anchors {
			shift(abs);
		}
		for (abs, _) in &mut self.shell.bar_index {
			shift(abs);
		}
		for m in &mut self.shell.elided.markers {
			shift(&mut m.abs);
		}
		if let Some(run) = &mut self.shell.elided.running {
			shift(&mut run.start);
		}
		if let Some(row) = &mut self.shell.command_row {
			shift(row);
		}
		if self.selection.extent().is_some_and(|(_, last)| last >= at) {
			self.set_selection(None);
		}
		self.scroll.last_visited_prompt = None;
		self.touch();
	}

	/// Lines left either end of the scrollback: the markers on them go,
	/// with what they hold.
	pub(super) fn elide_trim(&mut self) {
		if self.shell.elided.markers.is_empty() {
			return;
		}
		let oldest = self.scroll.pushed - self.scroll.history.len() as u64;
		while let Some(m) = self.shell.elided.markers.pop_front() {
			if m.abs >= oldest {
				self.shell.elided.markers.push_front(m);
				break;
			}
			self.shell.elided.forget(&m);
		}
		while let Some(m) = self.shell.elided.markers.pop_back() {
			if m.abs < self.scroll.pushed {
				self.shell.elided.markers.push_back(m);
				break;
			}
			self.shell.elided.forget(&m);
		}
		self.shell.elided.check_running();
	}

	/// `added` older lines went before the scrollback: absolute numbers
	/// moved up by that.
	pub(super) fn elide_prepended(&mut self, added: u64) {
		for m in &mut self.shell.elided.markers {
			m.abs += added;
		}
		if let Some(run) = &mut self.shell.elided.running {
			run.start += added;
		}
	}

	/// The smallest absolute line any marker or the running output holds.
	pub(super) fn elide_oldest_abs(&self) -> Option<u64> {
		self
			.shell
			.elided
			.markers
			.iter()
			.map(|m| m.abs)
			.chain(self.shell.elided.running.map(|r| r.start))
			.min()
	}

	/// Shifts every marker and the running output by `delta` lines.
	pub(super) fn elide_shift(&mut self, delta: i64) {
		for m in &mut self.shell.elided.markers {
			m.abs = m.abs.wrapping_add_signed(delta);
		}
		if let Some(run) = &mut self.shell.elided.running {
			run.start = run.start.wrapping_add_signed(delta);
		}
	}

	/// The points a resize tracks through its reflow for the markers
	/// (`history_len` scrollback lines before it): each marker's row, the
	/// row after an open fold's lines, then the running output's first row.
	pub(super) fn elide_track(&self, history_len: usize) -> Vec<(usize, usize)> {
		let oldest = self.scroll.pushed - history_len as u64;
		let row = |abs: u64| usize::try_from(abs.saturating_sub(oldest)).unwrap_or(usize::MAX);
		let mut track = Vec::new();
		for m in &self.shell.elided.markers {
			track.push((row(m.abs), 0));
			if let Kind::Fold { open: true, len, .. } = &m.kind {
				track.push((row(m.abs) + 1 + len, 0));
			}
		}
		if let Some(run) = self.shell.elided.running {
			track.push((row(run.start), 0));
		}
		track
	}

	/// The scrollback was rewrapped with the points of
	/// [`Screen::elide_track`] rewritten to rows of the new one: markers
	/// follow their lines, those that went to the grid go.
	pub(super) fn elide_rebuilt(&mut self, track: &[(usize, usize)]) {
		let len = self.scroll.history.len();
		let oldest = self.scroll.pushed - len as u64;
		let mut rows = track.iter().map(|&(row, _)| row);
		for mut m in std::mem::take(&mut self.shell.elided.markers) {
			let row = rows.next().unwrap_or(usize::MAX);
			let end = matches!(m.kind, Kind::Fold { open: true, .. }).then(|| rows.next());
			if row >= len {
				self.shell.elided.forget(&m);
				continue;
			}
			m.abs = oldest + row as u64;
			if let (Some(Some(end)), Kind::Fold { len: n, .. }) = (end, &mut m.kind) {
				*n = end.min(len).saturating_sub(row + 1);
			}
			self.shell.elided.markers.push_back(m);
		}
		if let Some(run) = &mut self.shell.elided.running
			&& let Some(row) = rows.next()
		{
			run.start = oldest + row as u64;
		}
		self.shell.elided.check_running();
	}

	/// A marker line reading `text`, dim and italic.
	fn marker_line(&self, text: &str) -> Line {
		let mut attrs = Attrs::DIM;
		attrs.insert(Attrs::ITALIC);
		let style = Style::new(&Pen { attrs, ..Pen::default() });
		let mut line = Line::blank(self.cols, Color::Default);
		let _ = line.write_text(0, self.cols, text.as_bytes(), style, 0);
		line.truncate(line.content_len());
		line
	}

	/// Rewrites the marker on absolute line `abs` to read `text`.
	fn set_marker_text(&mut self, abs: u64, text: &str) {
		let oldest = self.scroll.pushed - self.scroll.history.len() as u64;
		let line = self.marker_line(text);
		if let Some(slot) = abs
			.checked_sub(oldest)
			.and_then(|i| usize::try_from(i).ok())
			.and_then(|i| self.scroll.history.get_mut(i))
		{
			*slot = line;
		}
		self.touch();
	}

	/// The whole output of the command around the marker on absolute line
	/// `abs`: from the row it started on (or the oldest line) to the next
	/// prompt (or the cursor), every marker among it by what it stands for.
	pub(super) fn whole_output(&self, abs: u64) -> String {
		let oldest = self.scroll.pushed - self.scroll.history.len() as u64;
		let prompt = |line: &Line| matches!(line.prompt, Prompt::Start | Prompt::Secondary);
		let mut start = abs;
		while start > oldest {
			if self
				.line_at_abs(start)
				.is_some_and(|line| line.prompt == Prompt::Output)
				|| self.line_at_abs(start - 1).is_some_and(prompt)
			{
				break;
			}
			start -= 1;
		}
		let end = self.scroll.pushed + self.cursor.row.min(self.rows - 1) as u64 + 1;
		let mut out = String::new();
		let mut line_abs = start;
		while line_abs < end {
			let Some(line) = self.line_at_abs(line_abs) else {
				break;
			};
			if line_abs > abs && (prompt(line) || line.prompt == Prompt::Output) {
				break;
			}
			match self
				.shell
				.elided
				.markers
				.binary_search_by_key(&line_abs, |m| m.abs)
			{
				Ok(i) => marker_text(&self.shell.elided.markers[i], &mut out),
				Err(_) => push_line(line, &mut out),
			}
			line_abs += 1;
		}
		while out.ends_with("\n\n") {
			out.pop();
		}
		out
	}
}

#[cfg(test)]
mod tests {
	use std::num::NonZeroU32;

	use super::*;
	use crate::{Config, SurfaceEnv};

	/// A 40×10 screen keeping `lines` of scrollback, folding output longer
	/// than `fold` lines.
	fn folding(lines: usize, fold: u32) -> Screen {
		let config = Config { scrollback_lines: lines, fold_long_output: true, ..Config::default() };
		let mut s = Screen::with_config(40, 10, config);
		s.set_surface_env(SurfaceEnv { fold_lines: NonZeroU32::new(fold), ..s.surface_env() });
		s
	}

	/// A 40×10 screen keeping `lines` of scrollback, folding output longer
	/// than 100 lines.
	fn screen(lines: usize) -> Screen {
		folding(lines, 100)
	}

	/// Runs a command at a prompt printing `lines` (each ended by a newline).
	fn run(screen: &mut Screen, command: &str, lines: impl Iterator<Item = String>) {
		screen.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07").as_bytes());
		let mut out = String::new();
		for line in lines {
			out.push_str(&line);
			out.push_str("\r\n");
		}
		screen.feed(out.as_bytes());
		screen.feed(b"\x1b]133;D;0\x07");
	}

	/// The text of the scrollback line on absolute line `abs`.
	fn text(screen: &Screen, abs: u64) -> String {
		let mut out = String::new();
		if let Some(line) = screen.line_at_abs(abs) {
			push_line(line, &mut out);
		}
		out.trim_end().to_owned()
	}

	/// Scrolls `screen` so absolute line `abs` is its top row, returning that
	/// row.
	fn show(screen: &mut Screen, abs: u64) -> u16 {
		let offset = usize::try_from(screen.scroll.pushed - abs).expect("in the scrollback");
		screen.set_offset(offset);
		assert_eq!(screen.abs_row(0), abs);
		0
	}

	#[test]
	fn a_long_output_keeps_its_budget_and_earlier_commands() {
		let mut s = screen(20_000);
		run(&mut s, "echo early", (1..=5).map(|n| format!("early {n}")));
		run(&mut s, "seq 1 30000", (1..=30_000).map(|n| n.to_string()));
		// Without a budget 30,000 lines would have pushed out every early one.
		assert!(s.scrollback_text().contains("$ echo early\nearly 1\n"));
		// The fold left the head, its marker and the scrollback's tail; the
		// overflow and the folded lines are aside.
		assert!(s.history_len() + s.shell.elided.folded() <= s.output_budget() * 2);
		let fold = s
			.shell
			.elided
			.markers
			.iter()
			.rfind(|m| is_fold(m))
			.map(|m| m.abs)
			.expect("the output folded");
		assert_eq!(text(&s, fold - 1), "10");
		let marker = text(&s, fold);
		let hidden: u64 = marker
			.trim_start_matches("▸ ")
			.trim_end_matches(" more lines")
			.replace(',', "")
			.parse()
			.expect("a count");
		// Every output line is shown or counted: 10 above the marker, the
		// rest of the scrollback and the grid's rows above the cursor below.
		let below = s.scroll.pushed - fold - 1 + s.cursor.row as u64;
		assert_eq!(hidden + 10 + below, 30_000);
	}

	#[test]
	fn a_fold_unfolds_and_its_overflow_gives_the_whole_output() {
		let mut s = screen(20_000);
		run(&mut s, "echo early", (1..=5).map(|n| format!("early {n}")));
		run(&mut s, "seq 1 30000", (1..=30_000).map(|n| n.to_string()));
		let folded_len = s.history_len();
		let fold = s
			.shell
			.elided
			.markers
			.iter()
			.rfind(|m| is_fold(m))
			.expect("fold")
			.abs;
		let row = show(&mut s, fold);
		assert!(s.marker_at(row));
		assert_eq!(s.click_marker(row), Some(MarkerClick::Unfolded));
		// The view stays on the marker; the lines after it are back.
		assert_eq!(s.abs_row(0), fold);
		assert!(text(&s, fold).starts_with("▾ "));
		assert_eq!(text(&s, fold + 1), "11");
		// Among them the overflow's marker, which opens the whole output.
		let overflow = s
			.shell
			.elided
			.markers
			.iter()
			.find(|m| !is_fold(m))
			.expect("an overflow")
			.abs;
		// The 40-column screen cuts the marker's tail; its count leads.
		let label = text(&s, overflow);
		assert!(label.starts_with("⋯ 27,136 lines over"), "the overflow marker reads {label:?}");
		let row = show(&mut s, overflow);
		let Some(MarkerClick::Output(output)) = s.click_marker(row) else {
			panic!("the overflow marker gives the output");
		};
		let numbers: Vec<String> = (1..=30_000).map(|n| n.to_string()).collect();
		assert_eq!(output.lines().collect::<Vec<_>>(), numbers);
		// Folding again takes the same lines out.
		let row = show(&mut s, fold);
		assert_eq!(s.click_marker(row), Some(MarkerClick::Folded));
		assert_eq!(s.history_len(), folded_len);
		assert!(s.scrollback_text().contains("early 5\n$ seq 1 30000\n1\n"));
	}

	#[test]
	fn short_output_and_output_without_the_setting_stay_whole() {
		let mut s = screen(20_000);
		run(&mut s, "seq 1 100", (1..=100).map(|n| n.to_string()));
		assert!(s.shell.elided.markers.is_empty());
		run(&mut s, "seq 1 101", (1..=101).map(|n| n.to_string()));
		assert_eq!(s.shell.elided.markers.len(), 1, "one line past the length folds");
		let mut plain =
			Screen::with_config(40, 10, Config { scrollback_lines: 20_000, ..Config::default() });
		plain.set_surface_env(SurfaceEnv { fold_lines: NonZeroU32::new(100), ..plain.surface_env() });
		run(&mut plain, "seq 1 500", (1..=500).map(|n| n.to_string()));
		assert!(plain.shell.elided.markers.is_empty());
		assert!(plain.scrollback_text().contains("\n250\n"));
	}

	#[test]
	fn output_shorter_than_the_fold_length_keeps_every_line_past_the_share() {
		// An eighth of 20,000 lines is 2,500: the length raises the budget.
		let mut s = folding(20_000, 8_000);
		run(&mut s, "seq 1 7000", (1..=7_000).map(|n| n.to_string()));
		assert!(!s.shell.elided.markers.iter().any(is_fold));
		let all = s.scrollback_text();
		let kept = all.lines().filter(|l| l.parse::<u32>().is_ok()).count();
		assert_eq!(kept, 7_000, "no line taken out");
		run(&mut s, "seq 1 9000", (1..=9_000).map(|n| n.to_string()));
		assert!(s.shell.elided.markers.iter().any(is_fold));
	}

	#[test]
	fn output_asked_whole_neither_folds_nor_keeps_to_a_budget() {
		let mut s = screen(20_000);
		s.set_surface_env(SurfaceEnv { fold_lines: None, ..s.surface_env() });
		// Twice the budget: kept to it, it would fold and overflow.
		run(&mut s, "seq 1 5000", (1..=5_000).map(|n| n.to_string()));
		assert!(s.shell.elided.markers.is_empty());
		let all = s.scrollback_text();
		assert!(all.contains("$ seq 1 5000\n1\n2\n"));
		assert!(all.contains("\n2500\n2501\n"));
	}

	#[test]
	fn a_search_unfolds_the_folds_it_finds_text_in() {
		let mut s = screen(20_000);
		run(&mut s, "seq 1 300", (1..=300).map(|n| format!("first {n}")));
		run(&mut s, "seq 1 300", (1..=300).map(|n| format!("second {n}")));
		assert_eq!(s.shell.elided.markers.iter().filter(|m| is_fold(m)).count(), 2);
		let none = SearchMarker::itext("nowhere", 1).expect("marker");
		assert!(!s.unfold_matches(&none));
		let marker = SearchMarker::itext("FIRST 150", 1).expect("marker");
		assert!(s.unfold_matches(&marker));
		let all = s.scrollback_text();
		assert!(all.contains("first 149\nfirst 150\nfirst 151\n"));
		assert!(all.contains("second 10\n▸ 280 more lines\n"));
		// Found again once open: it stays as it is.
		assert!(!s.unfold_matches(&marker));
		s.set_marker(Some(marker));
		assert!(!s.marker_hits().is_empty());
	}

	#[test]
	fn an_old_fold_unfolds_under_newer_output() {
		let mut s = screen(20_000);
		run(&mut s, "seq 1 300", (1..=300).map(|n| format!("first {n}")));
		let fold = s.shell.elided.markers.front().expect("fold").abs;
		// Output outside any command: pages of it after the fold.
		let plain = (1..=1000).fold(String::new(), |mut out, n| {
			use std::fmt::Write as _;
			let _ = write!(out, "plain {n}\r\n");
			out
		});
		s.feed(plain.as_bytes());
		let row = show(&mut s, fold);
		assert_eq!(s.click_marker(row), Some(MarkerClick::Unfolded));
		assert_eq!(text(&s, fold + 1), "first 11");
		let all = s.scrollback_text();
		assert!(all.contains("first 10\n▾ 280 lines\nfirst 11\n"));
		assert!(all.contains("first 300\n"));
		assert!(all.contains("plain 500\nplain 501\n"));
		let row = show(&mut s, fold);
		assert_eq!(s.click_marker(row), Some(MarkerClick::Folded));
		assert!(
			s.scrollback_text()
				.contains("first 10\n▸ 280 more lines\nfirst 291\n")
		);
	}

	#[test]
	fn a_marker_follows_its_lines_through_a_resize() {
		let mut s = screen(20_000);
		run(&mut s, "seq 1 300", (1..=300).map(|n| format!("line {n}")));
		s.resize(25, 10);
		s.resize(40, 10);
		let fold = s.shell.elided.markers.front().expect("fold").abs;
		assert!(text(&s, fold).starts_with("▸ "));
		assert_eq!(text(&s, fold - 1), "line 10");
		let row = show(&mut s, fold);
		assert_eq!(s.click_marker(row), Some(MarkerClick::Unfolded));
		assert_eq!(text(&s, fold + 1), "line 11");
	}

	#[test]
	fn overflow_store_compresses_repetitive_output_and_recovers_it_whole() {
		let mut s = screen(8_000);
		let line = "repeated-overflow-log-payload-012345";
		let total = 4_000usize;
		run(&mut s, "yes", (0..total).map(|_| line.to_owned()));
		let fold = s.shell.elided.markers.front().expect("fold").abs;
		let row = show(&mut s, fold);
		assert_eq!(s.click_marker(row), Some(MarkerClick::Unfolded));
		let overflow = s
			.shell
			.elided
			.markers
			.iter()
			.find(|m| matches!(m.kind, Kind::Overflow { .. }))
			.expect("overflow marker");
		let Kind::Overflow { store, dropped } = &overflow.kind else {
			unreachable!();
		};
		assert_eq!(*dropped, 0);
		let raw_bytes = store.len * line.len();
		assert!(
			store.bytes * 4 < raw_bytes,
			"expected repetitive overflow store ({} B) to compress well below raw ({raw_bytes} B)",
			store.bytes
		);
		let overflow_abs = overflow.abs;
		let row = show(&mut s, overflow_abs);
		let Some(MarkerClick::Output(output)) = s.click_marker(row) else {
			panic!("overflow marker gives output");
		};
		let recovered: Vec<&str> = output.lines().collect();
		assert_eq!(recovered.len(), total);
		assert!(recovered.iter().all(|&l| l == line));
	}
}
