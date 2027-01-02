//! Command lenses on the screen.
//!
//! At `OSC 133;C` a recognized command gets a block surface anchored at the
//! cursor row, and until `133;D` its output is diverted there: the parser's
//! callbacks are re-encoded to canonical bytes, streamed into the block's
//! `raw` node and fed to a scratch screen (pane width, a few rows) whose rows
//! become [`OutputLine`]s for the [`Lens`] as they scroll off; the rows still
//! on it reach the lens as its tail before every view while the command runs,
//! so a prompt waiting for input shows. The grid is
//! not touched meanwhile, so when the command turns interactive (alternate
//! screen, input modes, cursor reports, DCS/APC, the byte cap) or the lens
//! can't read its output, the block goes and every captured byte replays
//! into the grid exactly as a plain terminal would have shown it.
//!
//! A lens may take long over a long output, so the background parser has it
//! read off the screen's lock ([`LensRead`]): the capture leaves the screen,
//! parsing stops behind it, and the shell mark that ended the command is
//! handled once the capture is back.
//!
//! Each view patches the one before it ([`native_ops`]): its nodes are named
//! by their place, so the nodes a growing output left as they were stay
//! drawn and only what changed is redrawn.

use std::path::PathBuf;

use serde_json::{Map, Value, json};

#[cfg(native)]
use super::surface::DeferredSurface;
use super::{Screen, surface::Anchored};
use crate::{
	Config,
	cell::{Line, Style},
	lens::{Invocation, LENS_CAP, LENS_TICK, Lens, OutputLine},
	parser::{Csi, Handler, Osc, Parser},
	surface::{Buffer, Document, Kind, Node, Surface, SurfaceId, SurfaceMode},
};

/// Rows of a capture's scratch screen.
const SCRATCH_ROWS: u16 = 8;
/// Scrollback of a scratch screen: the rows a capture hasn't read yet, or
/// the whole output when a block's text is wanted.
const SCRATCH_HISTORY: usize = 1 << 20;

/// Captured bytes from which a lens reads its output off the screen lock
/// where it can: about a parse chunk, so the block of a shorter output still
/// shows whole at once.
#[cfg(native)]
const DEFER_LENS_BYTES: usize = 16 * 1024;

/// A command's output being diverted into its block.
pub(super) struct Capture {
	/// The block surface.
	key:       SurfaceId,
	/// The command's reader.
	lens:      Box<dyn Lens>,
	/// The terminal the output is replayed on to resolve it into lines.
	scratch:   Box<Screen>,
	/// The logical line being joined from wrapped rows.
	line:      OutputLine,
	/// Captured bytes not yet appended to the `raw` node.
	pending:   String,
	/// Bytes captured so far.
	len:       usize,
	/// A line the lens read had visible text.
	printed:   bool,
	/// Output reached the capture since the lens's last view.
	dirty:     bool,
	/// The surface clock at the last view.
	viewed:    Option<u64>,
	/// A view the block does not show yet.
	view:      Option<Value>,
	/// The lens read the whole output of the finished command.
	ended:     bool,
	/// The surface clock when the command ended, if the lens read its output
	/// after that ([`Screen::lens_defers_end`]).
	end_clock: Option<u64>,
	/// What the anchor row replaced; `None` for a capture resumed from a
	/// snapshot or shadowing a `ConPTY` screen whose grid rows remain intact.
	undo:      Option<Anchored>,
	/// Whether output continues into the main grid alongside this capture
	/// (Windows `ConPTY` shadow mode) rather than being diverted away.
	shadow:    bool,
}

/// Where a CSI sequence goes while a command's output is diverted.
enum Route {
	/// Captured into the block.
	Block,
	/// Answered or applied by the screen as usual (queries, window ops).
	Screen,
	/// The command turned interactive: replay into the grid.
	Abort,
}

impl Capture {
	/// A capture into `key` resolved at `cols` columns.
	fn new(
		key: SurfaceId,
		lens: Box<dyn Lens>,
		cols: u16,
		undo: Option<Anchored>,
		shadow: bool,
	) -> Self {
		Self {
			key,
			lens,
			scratch: Box::new(Screen::scratch(cols)),
			line: OutputLine::default(),
			pending: String::new(),
			len: 0,
			printed: false,
			dirty: false,
			viewed: None,
			view: None,
			ended: false,
			end_clock: None,
			undo,
			shadow,
		}
	}

	/// Whether output continues into the main grid alongside this capture
	/// (Windows `ConPTY` shadow mode) rather than being diverted away.
	pub(super) const fn shadow(&self) -> bool {
		self.shadow
	}

	/// The block surface.
	pub(super) const fn key(&self) -> SurfaceId {
		self.key
	}

	/// Hands the rows the scratch screen scrolled off to the lens.
	fn drain_history(&mut self) {
		let (lens, printed) = (&mut self.lens, &mut self.printed);
		let mut emit = |line: &OutputLine| {
			*printed |= !line.text.is_empty();
			lens.line(line);
		};
		// In the streaming case the previous callback drained the history:
		// a newline just retired one row. Keep its storage for the next one.
		// A bulk replay (e.g. on resume) still drains packed pages by move.
		let history = &mut self.scratch.scroll.history;
		match history.len() {
			0 => {},
			1 => {
				let row = history.pop_front().expect("one retired row");
				push_row(&self.scratch, &mut self.line, &row, &mut emit);
				self.scratch.scroll.history.recycle(row);
			},
			_ => drain_history(&mut self.scratch, &mut self.line, &mut emit),
		}
	}

	/// Hands every remaining row to the lens.
	fn drain_all(&mut self) {
		let (lens, printed) = (&mut self.lens, &mut self.printed);
		drain_all(&mut self.scratch, &mut self.line, &mut |line| {
			*printed |= !line.text.is_empty();
			lens.line(line);
		});
	}

	/// The lines [`Self::drain_all`] would hand the lens now, left in place.
	fn tail(&self) -> Vec<OutputLine> {
		let mut line = self.line.clone();
		let mut tail = Vec::new();
		grid_lines(&self.scratch, &mut line, &mut |l| tail.push(l.clone()));
		tail
	}

	/// Whether a live view is due at `now`: output came since the last one,
	/// [`LENS_TICK`] ago or longer.
	fn due(&self, now: u64) -> bool {
		self.dirty
			&& self.lens.live()
			&& self
				.viewed
				.is_none_or(|at| u128::from(now.saturating_sub(at)) >= LENS_TICK.as_millis())
	}

	/// Has the lens view the output so far.
	fn refresh(&mut self) {
		let tail = self.tail();
		self.lens.tail(tail);
		if self.lens.dirty() {
			self.view = self.lens.view();
		}
	}

	/// Has the lens read the rest of the output and view all of it, once.
	fn finish(&mut self, status: i32) {
		if self.ended {
			return;
		}
		self.ended = true;
		self.drain_all();
		self.lens.finish(status);
		self.view = self.lens.view();
	}

	/// The op appending the pending bytes to `raw`, if any.
	fn flush(&mut self, ops: &mut Vec<Value>) {
		if !self.pending.is_empty() {
			let bytes = Value::String(std::mem::take(&mut self.pending));
			ops.push(Value::Array(vec!["text".into(), "raw".into(), "append".into(), bytes]));
		}
	}
}

/// A capture taken off the screen for its lens to read a long output without
/// the screen's lock. The output that follows waits for it.
#[cfg(native)]
pub(crate) struct LensRead {
	capture: Box<Capture>,
	/// The shell mark that ended the command, to handle once its output is
	/// read; `None` for a view while it runs.
	end:     Option<EndMark>,
}

/// A shell mark that ends the running command.
#[cfg(native)]
struct EndMark {
	/// The command's exit status.
	status:  i32,
	/// The `OSC 133` payload.
	payload: Box<[u8]>,
}

#[cfg(native)]
impl LensRead {
	/// Has the lens read the output, without the screen.
	pub(super) fn prepare(mut self) -> Self {
		let _span = tracing::trace_span!("lens_read", bytes = self.capture.len).entered();
		match &self.end {
			Some(mark) => self.capture.finish(mark.status),
			None => self.capture.refresh(),
		}
		self
	}
}

/// Hands the rows `scratch` scrolled off to `emit`, joining them in `line`.
fn drain_history(scratch: &mut Screen, line: &mut OutputLine, emit: &mut dyn FnMut(&OutputLine)) {
	if scratch.scroll.history.is_empty() {
		return;
	}
	for row in std::mem::take(&mut scratch.scroll.history).into_lines() {
		push_row(scratch, line, &row, emit);
	}
}

/// Hands every remaining row of `scratch` to `emit`: the scrolled-off ones,
/// then the grid down to its last row with visible text (zsh's `PROMPT_SP`
/// padding, written before 133;D, is only spaces).
fn drain_all(scratch: &mut Screen, line: &mut OutputLine, emit: &mut dyn FnMut(&OutputLine)) {
	drain_history(scratch, line, emit);
	grid_lines(scratch, line, emit);
}

/// Hands `line` continued by the grid rows of `scratch`, down to its last
/// row with visible text, to `emit`, ending the last line; the grid stays.
fn grid_lines(scratch: &Screen, line: &mut OutputLine, emit: &mut dyn FnMut(&OutputLine)) {
	let used = scratch
		.grid
		.iter()
		.rposition(|row| {
			row.cells()
				.iter()
				.any(|c| !c.is_blank() && !c.ch().is_whitespace())
		})
		.map_or_default(|row| row + 1);
	for row in scratch.grid.range(..used) {
		push_row(scratch, line, row, emit);
	}
	if !line.text.is_empty() {
		end_line(line, emit);
	}
}

/// Appends a row of `scratch` to the line being joined, ending the line
/// unless the row wraps.
fn push_row(
	scratch: &Screen,
	line: &mut OutputLine,
	row: &Line,
	emit: &mut dyn FnMut(&OutputLine),
) {
	let used = if row.wrapped {
		row.cells().len()
	} else {
		row.cells()
			.iter()
			.rposition(|c| !c.is_blank())
			.map_or_default(|i| i + 1)
	};
	for (col, cell) in row.cells()[..used].iter().enumerate() {
		let start = line.text.len();
		row.push_text(col, &mut line.text);
		let end = line.text.len();
		if end == start {
			continue;
		}
		if cell.style() != Style::DEFAULT {
			let cell_pen = cell.pen();
			match line.styles.last_mut() {
				Some((range, pen)) if range.end == start && *pen == cell_pen => range.end = end,
				_ => line.styles.push((start..end, cell_pen)),
			}
		}
		if cell.link() != 0
			&& let Some(url) = scratch.hyperlink(cell.link())
		{
			match line.links.last_mut() {
				Some((range, href)) if range.end == start && href == url => range.end = end,
				_ => line.links.push((start..end, url.to_owned())),
			}
		}
	}
	if !row.wrapped {
		end_line(line, emit);
	}
}

/// Delivers the joined line, its trailing blanks trimmed, and clears it.
fn end_line(line: &mut OutputLine, emit: &mut dyn FnMut(&OutputLine)) {
	let len = line.text.trim_end_matches(' ').len();
	line.text.truncate(len);
	line.styles.retain_mut(|(range, _)| {
		range.end = range.end.min(len);
		range.start < range.end
	});
	line.links.retain_mut(|(range, _)| {
		range.end = range.end.min(len);
		range.start < range.end
	});
	emit(line);
	line.text.clear();
	line.styles.clear();
	line.links.clear();
}

/// The ops putting `view` in as the native view of block document `doc` (its
/// `native` child, before `raw`), `None` removing it. A view whose nodes carry
/// no ids of their own patches the children of the one there by place
/// ([`patch_children`]), so a view that grew with its command's output costs
/// what it gained, and what stayed keeps its drawing and the state the reader
/// gave it (a folded card); any other view replaces it.
fn native_ops(doc: &Document, view: Option<Value>, ops: &mut Vec<Value>) {
	let old = doc.get("native");
	let Some(mut view) = view else {
		if old.is_some() {
			ops.push(json!(["del", "native"]));
		}
		return;
	};
	if let Some(old) = old
		&& !has_own_id(&view)
	{
		patch_children(doc, old, vec![view], ops);
		return;
	}
	assign_ids(&mut view, "native.0".into());
	let mut native = Map::new();
	native.insert("id".into(), "native".into());
	native.insert("k".into(), "col".into());
	native.insert("c".into(), Value::Array(vec![view]));
	let native = Value::Object(native);
	if old.is_some() {
		ops.push(json!(["del", "native"]));
	}
	ops.push(Value::Array(vec!["add".into(), "native".into(), "b".into(), "raw".into(), native]));
}

/// Whether `node` or any descendant carries a non-empty `"id"` of its own.
fn has_own_id(node: &Value) -> bool {
	let Some(object) = node.as_object() else {
		return false;
	};
	if object
		.get("id")
		.and_then(Value::as_str)
		.is_some_and(|id| !id.is_empty())
	{
		return true;
	}
	object
		.get("c")
		.and_then(Value::as_array)
		.is_some_and(|children| children.iter().any(has_own_id))
}

/// Whether `id` equals `"{parent}.{index}"`, without allocating.
fn is_positional_id(id: &str, parent: &str, index: usize) -> bool {
	let Some(rest) = id.strip_prefix(parent).and_then(|s| s.strip_prefix('.')) else {
		return false;
	};
	if rest.is_empty() || (rest.len() > 1 && rest.starts_with('0')) {
		return false;
	}
	rest.bytes().all(|b| b.is_ascii_digit()) && rest.parse::<usize>() == Ok(index)
}

/// The ops turning document node `old` into wire node `new` of the same id and
/// kind: its changed props set (a numeric `age` always: it re-anchors on
/// arrival), then each child patched where `old`'s child at its place has its
/// id and kind, else put in that one's place, and `old`'s children past
/// `new`'s deleted.
fn patch(doc: &Document, old: &Node, new: Value, ops: &mut Vec<Value>) {
	let Value::Object(mut new) = new else {
		return;
	};
	let props = match new.remove("p") {
		Some(Value::Object(props)) => props,
		_ => Map::new(),
	};
	let mut set: Map<String, Value> = old
		.props()
		.keys()
		.filter(|key| props.get(*key).is_none_or(Value::is_null))
		.map(|key| (key.clone(), Value::Null))
		.collect();
	for (key, value) in props {
		if !value.is_null() && (key == "age" || old.prop(&key) != Some(&value)) {
			set.insert(key, value);
		}
	}
	if !set.is_empty() {
		ops.push(Value::Array(vec!["set".into(), old.id().into(), Value::Object(set)]));
	}
	let kids = match new.remove("c") {
		Some(Value::Array(kids)) => kids,
		_ => Vec::new(),
	};
	patch_children(doc, old, kids, ops);
}

/// The ops putting unnamed wire children `kids` in as the children of document
/// node `old`: each child matching `old`'s child at its place by positional id
/// and kind is patched recursively without assigning ids; replaced or added
/// subtrees get ids assigned lazily right before insertion, and `old`'s
/// children past `kids` are deleted.
fn patch_children(doc: &Document, old: &Node, kids: Vec<Value>, ops: &mut Vec<Value>) {
	let was = old.children();
	let count = kids.len();
	for (i, mut kid) in kids.into_iter().enumerate() {
		let kind = kid.get("k").and_then(Value::as_str).and_then(Kind::parse);
		let before = match was.get(i).and_then(|id| doc.get(id)) {
			Some(o) if is_positional_id(o.id(), old.id(), i) && kind == Some(o.kind()) => {
				patch(doc, o, kid, ops);
				continue;
			},
			Some(o) => {
				ops.push(json!(["del", o.id()]));
				was.get(i + 1).map_or(Value::Null, |b| Value::from(&**b))
			},
			None => Value::Null,
		};
		let id = format!("{}.{i}", old.id());
		assign_ids(&mut kid, id.clone());
		ops.push(Value::Array(vec!["add".into(), id.into(), old.id().into(), before, kid]));
	}
	for gone in was.iter().skip(count) {
		ops.push(json!(["del", &**gone]));
	}
}

impl Screen {
	/// An empty scratch screen `cols` wide that keeps what scrolls off.
	fn scratch(cols: u16) -> Self {
		let config = Config { scrollback_lines: SCRATCH_HISTORY, ..Config::default() };
		Self::with_config(cols, SCRATCH_ROWS, config)
	}

	/// A block's `raw` output replayed on a scratch screen `cols` wide, for
	/// its text.
	pub(crate) fn block_screen(raw: &str, cols: u16) -> Self {
		let mut screen = Self::scratch(cols);
		screen.feed(raw.as_bytes());
		screen
	}

	/// A block's `raw` output as the lines a capture hands its lens.
	pub(crate) fn output_lines(raw: &str, cols: u16) -> Vec<OutputLine> {
		let mut scratch = Self::scratch(cols);
		let mut line = OutputLine::default();
		let mut lines = Vec::new();
		scratch.feed(raw.as_bytes());
		drain_all(&mut scratch, &mut line, &mut |l| lines.push(l.clone()));
		lines
	}

	/// Puts `view` in as the native view of the block surface `block`
	/// (`None` removes it); `false` when there is no such block.
	pub fn set_lens_view(&mut self, block: SurfaceId, view: Option<Value>) -> bool {
		let Some(surface) = self.tsp.surfaces.get(block) else {
			return false;
		};
		if surface.mode != SurfaceMode::Block {
			return false;
		}
		let mut ops = Vec::new();
		native_ops(&surface.doc, view, &mut ops);
		self.lens_apply(block, ops);
		true
	}

	/// `OSC 133;C`: asks the lenses about the command (`expanded` is the
	/// alias-expanded line, when the shell sent one) and, when one reads
	/// it, anchors a block at the cursor and starts capturing. Only on the
	/// main screen, with lenses on, while no program surface is live. Behind
	/// a `ConPTY` ([`Screen::behind_conpty`]), output continues into the
	/// main grid as well so the `ConPTY`'s own screen and the terminal's keep
	/// identical row numbers, and only a blank cursor row starts a block.
	pub(super) fn lens_open(&mut self, typed: &str, expanded: Option<&str>) {
		let shadow = self.behind_conpty();
		if self.shell.lens.is_some()
			|| (shadow && !self.cursor_at_blank_row())
			|| !self.tsp.surfaces.env.lenses
			|| self.tsp.surfaces_restoring
			|| self.alt_screen()
			|| self.tsp.surfaces.live().is_some()
		{
			return;
		}
		let Some(lenses) = self.config.lenses.clone() else {
			return;
		};
		let line = expanded.unwrap_or(typed);
		let run = Invocation { line, typed, cwd: self.shell.cwd.as_deref() };
		let Some(mut lens) = lenses.open(&run) else {
			return;
		};
		tracing::debug!("command lens opened");
		let key = self.tsp.surfaces.allocate();
		lens.opened(key);
		let id = format!("lens{}", key.get());
		let anchored = if shadow {
			let row = self.cursor.row;
			self.clear_selection_on_line(row);
			self.grid[row].surface = Some(key);
			None
		} else {
			let anchored = self.anchor_inline(key);
			if let Some(row) = anchored
				.row
				.checked_sub(usize::try_from(anchored.after).unwrap_or(0))
			{
				self.grid[row].prompt = anchored.replaced.prompt;
			}
			Some(anchored)
		};
		let mut props = Map::new();
		props.insert("cmd".into(), typed.into());
		props.insert("line".into(), line.into());
		if let Some(cwd) = &self.shell.cwd {
			props.insert("cwd".into(), cwd.to_string_lossy().into());
		}
		props.insert("lens".into(), lens.id().into());
		props.insert("state".into(), "running".into());
		props.insert("age".into(), 0.into());
		props.insert("cols".into(), self.cols.into());
		let raw = json!({"id": "raw", "k": "ansi", "p": {"text": ""}});
		let block = json!({"id": "b", "k": "block", "p": props, "c": [raw]});
		let main = json!({"id": "main", "k": "col", "c": [block]});
		let mut surface = Surface::new(key, &id, SurfaceMode::Block, Buffer::Main);
		surface.closed = true;
		surface.title = Some(typed.to_owned());
		surface.role = Some(format!("lens.{}", lens.id()));
		surface
			.doc
			.apply_frame(&[json!(["add", "main", id, null, main])], self.tsp.surfaces.clock);
		self.tsp.surfaces.insert(surface);
		self.surface_changed(key);
		let cols = self.cols();
		self.shell.lens = Some(Box::new(Capture::new(key, lens, cols, anchored, shadow)));
	}

	/// Whether an active lens capture diverts output away from the main grid
	/// (always true outside `ConPTY`, false during a `ConPTY` shadow capture).
	pub(super) fn lens_diverts(&self) -> bool {
		self.shell.lens.as_ref().is_some_and(|c| !c.shadow())
	}

	/// The screen the program's output goes to: a capture's scratch screen
	/// while it diverts the output, else this one.
	pub(super) fn output(&self) -> &Self {
		match self.shell.lens.as_deref() {
			Some(cap) if !cap.shadow => &cap.scratch,
			_ => self,
		}
	}

	/// Updates a `ConPTY` shadow capture's covered row count after output
	/// reached the main grid, aborting if the command entered the alternate
	/// screen, erased its anchor or moved the cursor above its anchor.
	pub(super) fn lens_shadow_after(&mut self) {
		let Some(key) = self
			.shell
			.lens
			.as_ref()
			.filter(|c| c.shadow())
			.map(|c| c.key)
		else {
			return;
		};
		if self.alt_screen() {
			self.lens_abort();
			return;
		}
		let Some(anchor_abs) = self.surface_anchor_abs(key) else {
			self.lens_abort();
			return;
		};
		let cur_abs = self.scroll.pushed + self.cursor.row as u64;
		if cur_abs < anchor_abs {
			self.lens_abort();
			return;
		}
		let end_abs = cur_abs + u64::from(self.cursor.col > 0);
		let want = usize::try_from(end_abs.saturating_sub(anchor_abs))
			.unwrap_or(1)
			.max(1);
		if let Some(surface) = self.tsp.surfaces.get_mut(key)
			&& surface.covered_rows < want
		{
			surface.covered_rows = want;
			self.touch();
		}
	}

	/// Before a prompt starts on `OSC 133;A`, trims or removes any multi-row
	/// lens block covering the cursor row (for example a command whose output
	/// ended without a trailing newline) so the new prompt stays visible.
	pub(super) fn lens_clamp_before_prompt(&mut self) {
		if self.alt_screen()
			|| !self
				.tsp
				.surfaces
				.list
				.iter()
				.any(|s| s.mode == SurfaceMode::Block && (s.covered_rows > 1 || self.behind_conpty()))
		{
			return;
		}
		let cur_abs = self.scroll.pushed + self.cursor.row as u64;
		let mut drop = Vec::new();
		let mut shrink = Vec::new();
		for surface in &self.tsp.surfaces.list {
			if surface.mode != SurfaceMode::Block {
				continue;
			}
			let Some(anchor) = self.surface_anchor_abs(surface.key) else {
				continue;
			};
			let end = anchor.saturating_add(surface.covered_rows as u64);
			if cur_abs == anchor && (self.behind_conpty() || surface.covered_rows > 1) {
				drop.push(surface.key);
			} else if anchor < cur_abs && cur_abs < end {
				shrink.push((surface.key, usize::try_from(cur_abs - anchor).unwrap_or(1).max(1)));
			}
		}
		for key in drop {
			self.clear_block_anchor(key);
			self.remove_surface(key);
			self.touch();
		}
		for (key, rows) in shrink {
			if let Some(surface) = self.tsp.surfaces.get_mut(key) {
				surface.covered_rows = rows;
				self.touch();
			}
		}
	}

	/// Diverted text.
	pub(super) fn lens_print(&mut self, text: &str) {
		self.lens_take(|out| out.push_str(text), |s| s.print(text));
	}

	/// A diverted C0 control.
	pub(super) fn lens_execute(&mut self, byte: u8) {
		self.lens_take(|out| out.push(char::from(byte)), |s| s.execute(byte));
	}

	/// A CSI sequence while diverting; `false` when the screen handles it
	/// (a query, or after an abort).
	pub(super) fn lens_csi(&mut self, csi: &Csi<'_>) -> bool {
		match route(csi) {
			Route::Block => {
				self.lens_take(|out| encode_csi(csi, out), |s| s.csi(csi));
				true
			},
			Route::Screen => false,
			Route::Abort => {
				self.lens_abort();
				false
			},
		}
	}

	/// An ESC sequence while diverting; `false` when the screen handles it
	/// (after `ESC =` or RIS `ESC c` aborts, or a final byte no sequence uses).
	pub(super) fn lens_esc(&mut self, intermediates: &[u8], final_byte: u8) -> bool {
		if intermediates.is_empty() && matches!(final_byte, b'=' | b'c') {
			self.lens_abort();
			return false;
		}
		if !(0x20..=0x7e).contains(&final_byte) {
			return false;
		}
		self.lens_take(
			|out| {
				out.push('\x1b');
				out.extend(intermediates.iter().copied().map(char::from));
				out.push(char::from(final_byte));
			},
			|s| s.esc(intermediates, final_byte),
		);
		true
	}

	/// An OSC string while diverting: hyperlinks (8) and sized text (66)
	/// are output, everything else (titles, cwd, notifications, marks,
	/// clipboard, colors) goes to the screen.
	pub(super) fn lens_osc(&mut self, osc: &Osc<'_>) -> bool {
		let code = osc.data.split(|&b| b == b';').next().unwrap_or_default();
		if !matches!(code, b"8" | b"66") {
			return false;
		}
		self.lens_take(
			|out| {
				out.push_str("\x1b]");
				out.push_str(&String::from_utf8_lossy(osc.data));
				out.push_str(if osc.bell { "\x07" } else { "\x1b\\" });
			},
			|s| s.osc(osc),
		);
		true
	}

	/// Captures one callback: `encode` appends its canonical bytes, `feed`
	/// applies it to the scratch screen. Past [`LENS_CAP`] the capture
	/// aborts.
	fn lens_take(&mut self, encode: impl FnOnce(&mut String), feed: impl FnOnce(&mut Self)) {
		let Some(cap) = self.shell.lens.as_deref_mut() else {
			return;
		};
		let before = cap.pending.len();
		encode(&mut cap.pending);
		cap.len += cap.pending.len() - before;
		let printed = cap.scratch.vt.printed;
		feed(&mut cap.scratch);
		if !cap.shadow {
			self.vt.printed += cap.scratch.vt.printed - printed;
		}
		cap.scratch.replies.clear();
		cap.scratch.events.clear();
		cap.drain_history();
		cap.dirty = true;
		if cap.len > LENS_CAP {
			self.lens_abort();
		}
	}

	/// After a feed, and on every pump: streams the captured bytes into
	/// `raw` and, at most every [`LENS_TICK`] and only after new output,
	/// refreshes the native view with the lens's tail; whether the block
	/// changed. The background parser views a long output off the lock.
	pub(crate) fn lens_fed(&mut self) -> bool {
		let now = self.tsp.surfaces.clock;
		let Some(cap) = self.shell.lens.as_deref_mut() else {
			return false;
		};
		let _span = tracing::trace_span!("lens_update").entered();
		let key = cap.key;
		let mut ops = Vec::new();
		cap.flush(&mut ops);
		cap.dirty &= cap.lens.live();
		let due = cap.due(now);
		if due {
			cap.dirty = false;
			cap.viewed = Some(now);
			#[cfg(native)]
			if self.tsp.defer_surface_work && cap.len >= DEFER_LENS_BYTES {
				let changed = self.lens_apply(key, ops);
				self.lens_put_off(None);
				return changed;
			}
			cap.refresh();
			if let Some(view) = cap.view.take()
				&& let Some(surface) = self.tsp.surfaces.get(key)
			{
				native_ops(&surface.doc, Some(view), &mut ops);
			}
		}
		self.lens_apply(key, ops)
	}

	/// Whether [`Screen::lens_fed`] would now have a lens view an output long
	/// enough for the background parser to do it off the lock.
	#[cfg(native)]
	pub(crate) fn lens_read_due(&self) -> bool {
		let now = self.tsp.surfaces.clock;
		self
			.shell
			.lens
			.as_deref()
			.is_some_and(|cap| cap.len >= DEFER_LENS_BYTES && cap.due(now))
	}

	/// Takes the capture off the screen for its lens to read the output
	/// ([`LensRead`]). `raw` must hold what was captured: until the capture is
	/// back, its block shows and saves as a running command's.
	#[cfg(native)]
	fn lens_put_off(&mut self, end: Option<EndMark>) {
		if let Some(capture) = self.shell.lens.take() {
			self.tsp.deferred_surface = Some(DeferredSurface::Lens(LensRead { capture, end }));
		}
	}

	/// Whether the shell mark `payload`, which ends the running command with
	/// `status`, waits for its lens to read a long output off the lock; the
	/// mark is then handled again ([`Screen::apply_lens_read`]).
	#[cfg(native)]
	pub(super) fn lens_defers_end(&mut self, status: i32, payload: &[u8]) -> bool {
		let defers = self.tsp.defer_surface_work;
		let Some(cap) = self
			.shell
			.lens
			.as_deref_mut()
			.filter(|cap| defers && !cap.ended && cap.len >= DEFER_LENS_BYTES)
		else {
			return false;
		};
		cap.end_clock = Some(self.tsp.surfaces.clock);
		let key = cap.key;
		let mut ops = Vec::new();
		cap.flush(&mut ops);
		self.lens_apply(key, ops);
		self.lens_put_off(Some(EndMark { status, payload: payload.into() }));
		true
	}

	/// Puts a capture whose lens read its output back and shows the view, or
	/// handles the mark that ended the command. A block that went meanwhile (a
	/// reset) takes its capture along, but its command still ends.
	#[cfg(native)]
	pub(super) fn apply_lens_read(&mut self, read: LensRead) {
		self.touch();
		let LensRead { mut capture, end } = read;
		let key = capture.key;
		if self.tsp.surfaces.get(key).is_some() {
			let view = capture.view.take_if(|_| end.is_none());
			self.shell.lens = Some(capture);
			if let Some(view) = view
				&& let Some(surface) = self.tsp.surfaces.get(key)
			{
				let mut ops = Vec::new();
				native_ops(&surface.doc, Some(view), &mut ops);
				self.lens_apply(key, ops);
			}
		}
		if let Some(mark) = end {
			self.shell_mark(&mark.payload);
			// Output a lens gives back to the grid may leave an update open.
			self.end_batch();
			self.sweep_surface_anchors();
		}
	}

	/// Surface-clock ms until [`Screen::lens_fed`] may refresh a native
	/// view that output arriving within [`LENS_TICK`] left behind; `None`
	/// when it shows all the output.
	pub(crate) fn lens_wait(&self) -> Option<u64> {
		let cap = self
			.shell
			.lens
			.as_deref()
			.filter(|cap| cap.dirty && cap.lens.live())?;
		let tick = u64::try_from(LENS_TICK.as_millis()).unwrap_or(u64::MAX);
		let due = cap.viewed.map_or_default(|at| at.saturating_add(tick));
		Some(due.saturating_sub(self.tsp.surfaces.clock).max(1))
	}

	/// `133;D` (or a `133;A` that came without one): the lens reads the
	/// rest and finishes; with a view the block is done, without one it
	/// unwraps into the grid. So does a command that printed nothing (`ls`
	/// in an empty directory): its block would show nothing, and the grid
	/// is left as a plain terminal's, with the cursor where the shell put
	/// it. Under Windows a `ConPTY` keeps a screen of its own that never saw
	/// the anchor row, and draws the prompt and its echo from that.
	pub(super) fn lens_finish(&mut self, status: i32) {
		let Some(mut cap) = self.shell.lens.take() else {
			return;
		};
		tracing::debug!(status, "command lens finished");
		cap.finish(status);
		let view = cap.view.take();
		if (view.is_none() || !cap.printed) && !cap.lens.keeps() {
			self.lens_unwind(*cap);
			return;
		}
		let clock = cap.end_clock.unwrap_or(self.tsp.surfaces.clock);
		let surface = self.tsp.surfaces.get(cap.key);
		let took = surface
			.and_then(|s| s.doc.get("b"))
			.and_then(|b| b.age_at(clock))
			.map_or_default(|a| a.max(0));
		let mut ops = Vec::new();
		cap.flush(&mut ops);
		if let Some(view) = view
			&& let Some(surface) = surface
		{
			native_ops(&surface.doc, Some(view), &mut ops);
		}
		ops.push(json!(["set", "b", {"state": "done", "exit": status, "took": took, "age": null}]));
		self.lens_apply(cap.key, ops);
		if !cap.shadow() {
			self.shell.finished_lens = Some(cap.key);
		}
		// Every line a lens kept takes a while to free.
		#[cfg(native)]
		if cap.len >= DEFER_LENS_BYTES {
			stencil_thread::pool(stencil_thread::Qos::Background).spawn(move || drop(cap));
		}
		self.enforce_surface_budget();
	}

	/// The command can't be heard from again: its block shows all it has
	/// printed and stops running, with no exit status. Without a native view
	/// the output replays into the grid.
	pub(super) fn lens_lost(&mut self) {
		if let Some(mut cap) = self.shell.lens.take() {
			// One that reads only finished output has no view of this one.
			let view = if cap.lens.live() {
				let tail = cap.tail();
				cap.lens.tail(tail);
				cap.lens.view()
			} else {
				None
			};
			match view {
				Some(view) => {
					let mut ops = Vec::new();
					cap.flush(&mut ops);
					if let Some(surface) = self.tsp.surfaces.get(cap.key) {
						native_ops(&surface.doc, Some(view), &mut ops);
					}
					self.lens_apply(cap.key, ops);
				},
				None => self.lens_unwind(*cap),
			}
		}
		self.lens_restored(false);
	}

	/// The command turned interactive: the block goes and its output
	/// replays into the grid.
	pub(super) fn lens_abort(&mut self) {
		if let Some(cap) = self.shell.lens.take() {
			self.lens_unwind(*cap);
			tracing::debug!(reason = "interactive output or capture limit", "command lens aborted");
		}
	}

	/// Removes the block and its anchor row, then replays every captured
	/// byte through a parser of its own when the output was diverted; in
	/// `ConPTY` shadow mode the grid already holds the output so only the
	/// block and its anchor are dropped. Nothing of it counts as printed anew
	/// ([`Screen::printed`]).
	fn lens_unwind(&mut self, cap: Capture) {
		let _span = tracing::trace_span!("lens_replay").entered();
		let shadow = cap.shadow();
		let Capture { key, pending, undo, .. } = cap;
		if shadow {
			self.clear_block_anchor(key);
			self.remove_surface(key);
			self.touch();
			return;
		}
		let mut raw = self
			.tsp
			.surfaces
			.get(key)
			.and_then(Surface::block_raw)
			.unwrap_or_default()
			.to_owned();
		raw.push_str(&pending);
		self.unanchor(key, undo);
		self.remove_surface(key);
		let printed = self.vt.printed;
		let mut parser = Parser::new();
		parser.advance(self, raw.as_bytes());
		self.vt.printed = printed;
	}

	/// Clears `key`'s anchor from both the grid and scrollback without
	/// replaying or restoring blank cells.
	fn clear_block_anchor(&mut self, key: SurfaceId) {
		for line in self
			.grid
			.iter_mut()
			.chain(self.scroll.main_stash.iter_mut().flatten())
		{
			if line.surface == Some(key) {
				line.surface = None;
			}
		}
		let oldest = self.scroll.pushed - self.scroll.history.len() as u64;
		let in_history: Vec<usize> = self
			.tsp
			.anchors
			.iter()
			.filter(|(_, k)| *k == key)
			.filter_map(|&(abs, _)| {
				abs.checked_sub(oldest)
					.and_then(|i| usize::try_from(i).ok())
			})
			.collect();
		for idx in in_history {
			if let Some(line) = self.scroll.history.get_mut(idx)
				&& line.surface == Some(key)
			{
				line.surface = None;
			}
		}
	}

	/// Gives the anchor row of `key` back: exactly as it was before
	/// anchoring while the grid hasn't moved since, else as a blank row with
	/// the cursor at its start.
	fn unanchor(&mut self, key: SurfaceId, undo: Option<Anchored>) {
		let Some(at) = self.grid.iter().position(|line| line.surface == Some(key)) else {
			return;
		};
		self.clear_selection_on_line(at);
		match undo {
			Some(a) if self.anchor_intact(at, &a) => self.restore_anchor(a),
			_ => {
				let mut line = self.default_line();
				line.prompt = self.grid[at].prompt;
				self.grid[at] = line;
				self.cursor.row = at;
				self.cursor.col = 0;
				self.cursor.wrap_pending = false;
			},
		}
	}

	/// Applies `ops` to the block `key` and tells the embedder; whether there
	/// were any.
	fn lens_apply(&mut self, key: SurfaceId, mut ops: Vec<Value>) -> bool {
		if ops.is_empty() {
			return false;
		}
		let clock = self.tsp.surfaces.clock;
		if let Some(surface) = self.tsp.surfaces.get_mut(key) {
			surface.doc.apply_frame_owned(&mut ops, clock);
			self.surface_changed(key);
		}
		true
	}

	/// After a snapshot's surfaces are replayed: the newest block that was
	/// still running reopens its lens (with `resume`, through
	/// `Config::lenses`), is re-read from its `raw` output and captures
	/// again; any other running block is done.
	pub(super) fn lens_restored(&mut self, resume: bool) {
		let running: Vec<SurfaceId> = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| s.mode == SurfaceMode::Block && block_running(&s.doc))
			.map(Surface::key)
			.collect();
		for key in running.into_iter().rev() {
			if resume && self.shell.lens.is_none() && self.lens_resume(key) {
				continue;
			}
			self.lens_apply(key, vec![json!(["set", "b", {"state": "done", "age": null}])]);
		}
	}

	/// Reopens the lens of the running block `key` and feeds it the output
	/// captured so far; `false` when no lens reads it any more.
	fn lens_resume(&mut self, key: SurfaceId) -> bool {
		let Some(lenses) = self.config.lenses.clone() else {
			return false;
		};
		let Some(surface) = self.tsp.surfaces.get(key) else {
			return false;
		};
		let Some(b) = surface.doc.get("b") else {
			return false;
		};
		let text = |prop: &str| b.prop(prop).and_then(Value::as_str).map(str::to_owned);
		let typed = text("cmd").unwrap_or_default();
		let line = text("line").unwrap_or_else(|| typed.clone());
		let cwd = text("cwd").map(PathBuf::from);
		let raw = surface.block_raw().unwrap_or_default().to_owned();
		let cols = surface.block_cols();
		let run = Invocation { line: &line, typed: &typed, cwd: cwd.as_deref() };
		let Some(mut lens) = lenses.open(&run) else {
			return false;
		};
		let shadow = self.behind_conpty();
		if shadow && self.surface_anchor_abs(key).is_none() {
			return false;
		}
		lens.opened(key);
		let mut cap = Capture::new(key, lens, cols, None, shadow);
		cap.len = raw.len();
		cap.scratch.feed(raw.as_bytes());
		cap.scratch.replies.clear();
		cap.scratch.events.clear();
		cap.drain_history();
		cap.dirty = true;
		self.shell.lens = Some(Box::new(cap));
		true
	}
}

/// Whether a block document's command is still running.
pub(super) fn block_running(doc: &Document) -> bool {
	doc.get("b")
		.and_then(|b| b.prop("state"))
		.and_then(Value::as_str)
		== Some("running")
}

/// Where `csi` goes while diverting.
fn route(csi: &Csi<'_>) -> Route {
	let first = csi.params.get(0);
	match (csi.leader, csi.intermediates, csi.final_byte) {
		(Some(b'?'), [], b'h' | b'l')
			if csi
				.params
				.iter()
				.any(|group| group.first().copied().is_some_and(aborts)) =>
		{
			Route::Abort
		},
		(Some(b'>' | b'=' | b'?' | b'<'), [], b'u') => Route::Abort,
		(None | Some(b'?'), [], b'n') if first == 6 => Route::Abort,
		(_, [], b'c' | b'n') | (_, [b'$'], b'p') | (None, [], b't' | b'x') => Route::Screen,
		(Some(b'>'), [], b'q') if csi.params.len() <= 1 && first == 0 => Route::Screen,
		// modifyOtherKeys and its query belong to the terminal, not the block.
		(Some(b'>' | b'?'), [], b'm') => Route::Screen,
		_ => Route::Block,
	}
}

/// Whether setting or resetting DEC private mode `mode` makes a command
/// interactive: cursor keys, the alternate screen, mouse reporting,
/// bracketed paste.
const fn aborts(mode: u32) -> bool {
	matches!(mode, 1 | 9 | 47 | 1047 | 1049 | 1000..=1016 | 2004)
}

/// Appends `csi` as canonical bytes: the parser reads them back as the same
/// sequence.
fn encode_csi(csi: &Csi<'_>, out: &mut String) {
	let mut buf = std::fmt::NumBuffer::<u32>::new();
	out.push_str("\x1b[");
	if let Some(leader) = csi.leader {
		out.push(char::from(leader));
	}
	for (i, group) in csi.params.iter().enumerate() {
		if i > 0 {
			out.push(';');
		}
		for (j, value) in group.iter().enumerate() {
			if j > 0 {
				out.push(':');
			}
			out.push_str(value.format_into(&mut buf));
		}
	}
	out.extend(csi.intermediates.iter().copied().map(char::from));
	out.push(char::from(csi.final_byte));
}

/// Gives every node of the wire tree `node` that has no id one by its place:
/// `id` to `node`, and to each child its parent's id, a dot and its index
/// (`native.0.3`).
fn assign_ids(node: &mut Value, mut id: String) {
	let Some(object) = node.as_object_mut() else {
		return;
	};
	match object.get("id").and_then(Value::as_str) {
		Some(own) if !own.is_empty() => {
			own.clone_into(&mut id);
		},
		_ => {
			object.insert("id".into(), id.as_str().into());
		},
	}
	if let Some(Value::Array(children)) = object.get_mut("c") {
		for (i, child) in children.iter_mut().enumerate() {
			assign_ids(child, format!("{id}.{i}"));
		}
	}
}

#[cfg(test)]
#[path = "lens_tests.rs"]
mod tests;
