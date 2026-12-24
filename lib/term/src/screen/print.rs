//! Printing text into the grid: character sets, grapheme clusters, wide and
//! zero-width characters, autowrap, REP and the OSC 66 text sizing protocol.
//!
//! The text path groups characters into
//! grapheme clusters ([`Segmenter`]), a cluster's continuation characters join
//! the cell its base character was written into, and a variation selector
//! (or Thai and Lao AM) widens or narrows that cell. Runs of printable ASCII
//! are written in one go, with no allocation.

use xutf::is_emoji_presentation_base;

use super::{Charset, Screen};
use crate::{
	cell::{Cell, Line, Multicell, Width},
	parser::Osc,
	width::{
		MAX_CLUSTER_CHARS, Segmenter, char_width, cluster_width, simple_width, widens_narrow_cell,
		width_neutral,
	},
};

/// Variation selector 15: asks for the narrow (text) presentation.
const VS15: char = '\u{fe0e}';
/// Variation selector 16: asks for the wide (emoji) presentation.
const VS16: char = '\u{fe0f}';
/// ASCII runs shorter than this print character by character.
const SHORT_RUN: usize = 4;
/// Most characters one REP repeats.
const REP_MAX: usize = 65_535;

impl Screen {
	/// Prints a run of text at the cursor: `text` has no controls (what
	/// [`crate::parser::Handler::print`] and
	/// [`crate::parser::Handler::print_ascii`] receive), and is all printable
	/// ASCII when `ascii` says so.
	pub(super) fn print_text(&mut self, text: &str, ascii: bool) {
		// A command printing before any `hello` draws in the cells: Tern
		// stops holding typing for it (`hermes` without its Tern frontend).
		self.shell.command_drew |= !self.shell.command_hello;
		let bytes = text.as_bytes();
		self.writing_row(self.cursor.row);
		if ascii
			&& let Some(&last) = bytes.last()
			&& self.can_draw_ascii()
		{
			let (style, link) = (self.cursor.style, self.vt.active_link);
			self.draw_ascii_rows(bytes.len(), |line, col, span| {
				line.write_ascii(col, &bytes[span], style, link);
			});
			self.vt.last_char = Some(char::from(last));
			return;
		}
		let mut state = TextLoop::new(self);
		let mut i = 0;
		while i < bytes.len() {
			// A few ASCII characters between others cost less one by one than
			// setting up the batch.
			if (ascii
				|| is_printable_ascii(bytes[i])
					&& xutf::plain_prefix(&bytes[i..bytes.len().min(i + SHORT_RUN)]) == SHORT_RUN)
				&& self.can_batch(&state)
			{
				// Two printable ASCII characters never share a cell, so the
				// scalar path reduces to writing cells and moving the cursor,
				// wrapping first when a wrap is pending.
				if self.cursor.wrap_pending {
					if !self.modes.autowrap {
						self.print_char(char::from(bytes[i]), &mut state);
						i += 1;
						continue;
					}
					self.wrap();
				}
				// No further than the row's end: scanning the whole run each
				// row would be quadratic.
				let room = self.cols - self.cursor.col;
				let run = &bytes[i..bytes.len().min(i + room)];
				let run = if ascii {
					run
				} else {
					&run[..xutf::plain_prefix(run)]
				};
				let written = self.batch_ascii(run, &mut state);
				if written == 0 {
					// A wide character or block owns the cell: kitty's clearing
					// rules apply.
					self.print_char(char::from(bytes[i]), &mut state);
					i += 1;
				}
				i += written;
				continue;
			}
			let c = text[i..].chars().next().expect("nonempty text");
			let width = usize::from(simple_width(c));
			if width != 0 && self.can_batch_simple(&mut state, c) {
				let written = self.batch_simple(&text[i..], (c, width), &mut state);
				if written > 0 {
					i += written;
					continue;
				}
			} else if !self.scroll.blocks && is_plain_mark(c) {
				let taken = self.attach_marks(&text[i..], &mut state);
				if taken > 0 {
					i += taken;
					continue;
				}
			}
			i += c.len_utf8();
			self.print_char(c, &mut state);
		}
	}

	/// SCS: designates `designation` (the final byte of `ESC ( x` / `ESC ) x`)
	/// as G0 (`g == 0`) or G1.
	pub(super) const fn designate_charset(&mut self, g: usize, designation: u8) {
		self.vt.charsets[g] = Charset::designate(designation);
	}

	/// OSC 66: the text sizing protocol.
	///
	/// The command is `CSI ] 66 ; [key=value[:…]] ; text ST`, where the keys
	/// are `w` (width in cells), `s` (integer scale), `n`/`d` (fractional
	/// scale numerator and denominator) and `v`/`h` (vertical and horizontal
	/// alignment of fractionally scaled text). With `w == 0` the terminal
	/// splits the text into cells itself. Everything malformed is ignored,
	/// exactly as kitty does.
	pub(super) fn text_size(&mut self, osc: &Osc<'_>) {
		// `osc.data` is the payload with the command code, e.g. `66;s=2;hi`.
		let Some(rest) = osc
			.data
			.iter()
			.position(|&b| b == b';')
			.map(|i| &osc.data[i + 1..])
		else {
			return;
		};
		let (meta, payload) = match rest.iter().position(|&b| b == b';') {
			Some(i) => (&rest[..i], &rest[i + 1..]),
			None => (rest, &[][..]),
		};
		let Some(command) = SizeCommand::parse(meta) else {
			return;
		};
		self.scroll.blocks = true;
		if payload.is_empty() {
			return;
		}
		let text = decode_safe_utf8(payload);
		if text.is_empty() {
			return;
		}
		if command.width != 0 {
			// A fixed width: all of the text is rendered in one block.
			let text: String = text.chars().take(MAX_CLUSTER_CHARS).collect();
			if let Some(block) = Multicell::new(
				command.width as u8,
				command.scale as u8,
				command.subscale_n as u8,
				command.subscale_d as u8,
				command.vertical_align as u8,
				command.horizontal_align as u8,
				false,
			) {
				self.place_block(block, &text);
			}
			return;
		}
		// No width: split the text into clusters, each becoming its own block
		// as wide as the cluster.
		let mut segmenter = Segmenter::new();
		let mut cluster = String::new();
		for c in text.chars() {
			let continues = segmenter.step(c);
			if continues || (char_width(c) == 0 && !cluster.is_empty()) {
				cluster.push(c);
				continue;
			}
			segmenter.reset();
			segmenter.step(c);
			self.place_cluster(&command, &cluster);
			cluster.clear();
			cluster.push(c);
		}
		self.place_cluster(&command, &cluster);
	}

	/// REP: repeats the last printed character `n` times (`n == 0` means once,
	/// as in kitty, and kitty's cap of 65535 repetitions applies). Repetitions
	/// are drawn as text. For ordinary
	/// ASCII the source character is already a complete cell template.
	pub(super) fn repeat(&mut self, n: usize) {
		/// Bytes of repetitions per [`Self::print_text`] call.
		const BUF: usize = 256;
		let Some(c) = self.vt.last_char else {
			return;
		};
		let mut n = n.clamp(1, REP_MAX);
		if c.is_ascii() && is_printable_ascii(c as u8) && self.can_draw_ascii() {
			self.writing_row(self.cursor.row);
			let cell = self.text_cell(c);
			self.draw_ascii_rows(n, |line, col, span| line.repeat_cell(col, col + span.len(), cell));
			return;
		}
		let mut unit = [0; char::MAX_LEN_UTF8];
		let unit = c.encode_utf8(&mut unit).as_bytes();
		let per_call = BUF / unit.len();
		let mut buf = [unit[0]; BUF];
		if unit.len() > 1 {
			// Doubled into place: a few copies, not one per character.
			let len = n.min(per_call) * unit.len();
			buf[..unit.len()].copy_from_slice(unit);
			let mut filled = unit.len();
			while filled < len {
				let copy = filled.min(len - filled);
				buf.copy_within(..copy, filled);
				filled += copy;
			}
		}
		let ascii = is_printable_ascii(unit[0]) && unit.len() == 1;
		while n > 0 {
			let count = n.min(per_call);
			// SAFETY: whole copies of the UTF-8 of `c`, as filled above.
			let text = unsafe { std::str::from_utf8_unchecked(&buf[..count * unit.len()]) };
			self.print_text(text, ascii);
			n -= count;
		}
	}
}

/// Printing internals: the text loop and its helpers.
impl Screen {
	/// ASCII can bypass the text loop entirely when it starts a new cell.
	/// Inspect the actual anchor, not `last_char`: the cursor may have moved
	/// to a cluster ending in Prepend, which takes even ASCII along with it.
	#[inline]
	fn can_draw_ascii(&self) -> bool {
		if self.scroll.blocks
			|| self.modes.insert
			|| self.vt.charsets[self.vt.shift] != Charset::Ascii
			|| self.cursor.col >= self.cols
			|| (self.cursor.wrap_pending && self.cursor.col + 1 != self.cols)
		{
			return false;
		}
		let x = self.cursor_x();
		let (row, col) = if x > 0 {
			(self.cursor.row, x - 1)
		} else if self.cursor.row > 0 && self.grid[self.cursor.row - 1].wrapped {
			(self.cursor.row - 1, self.cols - 1)
		} else {
			return true;
		};
		let line = &self.grid[row];
		if line.known_blank(col, col + 1) {
			return true;
		}
		let cell = line.cell(col);
		cell.is_plain() && cell.ch().is_ascii()
	}

	/// Overwrites ordinary rows, dividing the input only where the cursor
	/// wraps. `span` indexes the input, which can be bytes or a single cell
	/// repeated that many times. Blocks, insertion and character mapping
	/// have already been excluded.
	fn draw_ascii_rows(
		&mut self,
		count: usize,
		mut write: impl FnMut(&mut Line, usize, std::ops::Range<usize>),
	) {
		let mut at = 0;
		while at < count {
			if self.cursor.wrap_pending {
				if self.modes.autowrap {
					self.wrap();
				} else {
					// All remaining characters replace the same last cell.
					at = count - 1;
					self.cursor.wrap_pending = false;
				}
			}
			let room = (count - at).min(self.cols - self.cursor.col);
			let wrote = self.overwrite_ascii_row(room, |line, col, n| write(line, col, at..at + n));
			self.advance(wrote);
			at += wrote;
		}
	}

	/// Writes up to `count` narrow cells of the current row, applying the
	/// same boundary clearing as individual writes. The caller guarantees
	/// room for them and that the screen has no OSC 66 blocks.
	fn overwrite_ascii_row(
		&mut self,
		mut count: usize,
		write: impl FnOnce(&mut Line, usize, usize),
	) -> usize {
		let (row, col) = (self.cursor.row, self.cursor.col);
		let line = &self.grid[row];
		if line.known_blank(col, col + count) {
			write(&mut self.grid[row], col, count);
			return count;
		}
		let mut last = col + count - 1;
		let mut tail_wide = line.cell(last).width() == Width::Wide;
		if tail_wide && last > col && line.cell(last - 1).width() != Width::Narrow {
			// Clearing the preceding cell could change the tail's width.
			// Settle one cell first; inspect the new edges on the next pass.
			count = 1;
			last = col;
			tail_wide = line.cell(col).width() == Width::Wide;
		}
		if line.cell(col).width() == Width::Spacer {
			self.clear_wide(row, col, true);
		}
		let line = &mut self.grid[row];
		line.split_output_tab(col);
		line.split_output_tab(col + count);
		write(line, col, count);
		if tail_wide
			&& let Some(mut next) = line.get_cell(last + 1)
			&& next.width() != Width::Narrow
		{
			next.clear_char();
			line.set(last + 1, next);
		}
		count
	}

	/// Whether the batched ASCII path may write at the cursor.
	fn can_batch(&self, state: &TextLoop) -> bool {
		state.ascii
			&& self.vt.charsets[self.vt.shift] == Charset::Ascii
			&& !self.modes.insert
			&& self.cursor.col < self.cols
	}

	/// Writes printable ASCII up to the row's end, leaving blocks (and wide
	/// characters it cannot settle at its edges) to the scalar path. Returns
	/// how many cells were written.
	///
	/// The cells are written in one pass with the cursor's packed pen, and
	/// the cursor moves once: kitty's per-character rules reduce to that for
	/// narrow characters. A wide character the run covers whole is
	/// overwritten whole, so only the cells at the run's edges can need
	/// clearing outside it: a spacer under the first character (its wide
	/// half is to the left) and a wide character under the last one (its
	/// spacer is to the right).
	fn batch_ascii(&mut self, run: &[u8], state: &mut TextLoop) -> usize {
		if run.is_empty() || self.cursor.wrap_pending || self.cursor.col >= self.cols {
			return 0;
		}
		let (row, col) = (self.cursor.row, self.cursor.col);
		let (style, link) = (self.cursor.style, self.vt.active_link);
		let run = &run[..run.len().min(self.cols - col)];
		let written = if self.scroll.blocks {
			self.grid[row].fill_ascii(col, run, style, link)
		} else {
			self.overwrite_ascii_row(run.len(), |line, col, n| {
				line.write_ascii(col, &run[..n], style, link);
			})
		};
		if written == 0 {
			return 0;
		}
		let last = col + written - 1;
		if last + 1 >= self.cols {
			self.cursor.col = self.cols - 1;
			self.cursor.wrap_pending = true;
		} else {
			self.cursor.col = last + 1;
		}
		// Only the final ASCII character can take a following combining mark.
		let c = char::from(run[written - 1]);
		self.vt.last_char = Some(c);
		state.start_cell(c);
		state.prev = Some((row, last));
		state.anchor_ok = true;
		state.ascii = true;
		written
	}

	/// Whether [`Self::batch_simple`] may write the simple character `first`
	/// at the cursor: it starts a cell of its own there (after a simple
	/// character always, after anything else when the segmenter breaks
	/// before it, as after a base and its combining marks), and nothing it
	/// writes over needs more than kitty's narrow and wide character rules.
	fn can_batch_simple(&self, state: &mut TextLoop, first: char) -> bool {
		self.vt.charsets[self.vt.shift] == Charset::Ascii
			&& !self.modes.insert
			&& !self.scroll.blocks
			&& (!state.anchor_ok || state.breaks_before_simple() || !state.segmenter(self).peek(first))
	}

	/// Writes simple bases ([`simple_width`]) with their width-neutral marks,
	/// wrapping as needed, and returns how many bytes they took.
	///
	/// A simple character after another starts a new cell, so kitty's
	/// per-character loop reduces to writing the character (and a wide one's
	/// spacer) and moving the cursor. Cells that hold a wide character take
	/// [`Self::write_new_cell`]'s clearing rules one character at a time;
	/// what the batch leaves (a cell that needs clearing at a wrap, a
	/// character that is not simple) goes to [`Self::print_char`].
	fn batch_simple(&mut self, text: &str, first: (char, usize), state: &mut TextLoop) -> usize {
		let cols = self.cols;
		let mut at = 0;
		while at < text.len() {
			let tail = &text[at..];
			let (c, width) = if at == 0 {
				first
			} else {
				let c = tail.chars().next().expect("nonempty text");
				(c, usize::from(simple_width(c)))
			};
			if width == 0 {
				break;
			}
			let x = self.cursor_x();
			if x + width > cols {
				if !self.modes.autowrap
					|| width > cols
					|| (x < cols && self.grid[self.cursor.row].cell(x).is_occupied())
				{
					break;
				}
				self.wrap();
			}
			let (row, col) = (self.cursor.row, self.cursor.col);
			let (style, link) = (self.cursor.style, self.vt.active_link);
			let clusters =
				self.grid[row].write_clusters(col, cols, tail, Cell::text(c, style, link), width);
			let marked = clusters.is_some();
			let filled = clusters
				.unwrap_or_else(|| self.grid[row].write_text(col, cols, tail.as_bytes(), style, link));
			if filled.bytes == 0 {
				// The cells under the character hold a wide one.
				self.write_new_cell(c, width as u8, state);
				state.start_cell(c);
				state.ascii = c.is_ascii() && is_printable_ascii(c as u8);
				at += c.len_utf8();
				continue;
			}
			at += filled.bytes;
			self.vt.last_char = Some(filled.last);
			state.prev = Some((row, filled.last_col));
			state.anchor_ok = true;
			if marked {
				// REP remembers the base; segmentation remembers the whole
				// cell, but need only replay its marks for a non-simple join.
				state.seed = Seed::Cell { row, col: filled.last_col, breaks_simple: true };
				state.ascii = false;
			} else {
				state.start_cell(filled.last);
				state.ascii = filled.last.is_ascii() && is_printable_ascii(filled.last as u8);
			}
			if filled.end >= cols {
				self.cursor.col = cols - 1;
				self.cursor.wrap_pending = true;
			} else {
				self.cursor.col = filled.end;
				self.cursor.wrap_pending = false;
			}
		}
		at
	}

	/// Appends the [plain marks](is_plain_mark) leading `text` to the
	/// cluster of the cell before the cursor and returns how many bytes they
	/// took: what [`Self::print_char`] does with each (a zero-width character
	/// joins that cell whether or not the segmenter breaks before it),
	/// without its setup per character. Leaves a block's cell, an empty
	/// cell and input past kitty's length cap to the scalar path, and
	/// like the other batches is not used once OSC 66 was seen.
	fn attach_marks(&mut self, text: &str, state: &mut TextLoop) -> usize {
		let Some((row, col)) = state.prev else {
			return 0;
		};
		let line = &self.grid[row];
		let cell = line.cell(col);
		if cell.multicell().is_some() {
			return 0;
		}
		let origin = if cell.width() == Width::Spacer {
			col.saturating_sub(1)
		} else {
			col
		};
		let base = line.cell(origin);
		if base.ch() == '\0' {
			return 0;
		}
		let extra = line.extra_of(base).unwrap_or_default();
		let room = (MAX_CLUSTER_CHARS - 1).saturating_sub(extra.chars().count());
		if room == 0 {
			return 0;
		}
		let seg = state.segmenter(self);
		let mut at = 0;
		for c in text.chars().take(room) {
			if !is_plain_mark(c) {
				break;
			}
			// On a break `step` already starts a new cluster. These marks
			// aren't regional indicators, so there's no RI state to reset.
			seg.step(c);
			at += c.len_utf8();
		}
		if at > 0 {
			self.grid[row].push_extra(origin, &text[..at]);
			state.ascii = false;
		}
		at
	}

	/// A fresh cell holding `c` with the current pen.
	const fn text_cell(&self, c: char) -> Cell {
		Cell::text(c, self.cursor.style, self.vt.active_link)
	}

	/// Prints one character.
	fn print_char(&mut self, c: char, state: &mut TextLoop) {
		let c = self.map_char(c);
		let continues = state.segmenter(self).step(c);
		state.ascii = is_printable_ascii(c as u8) && c as u32 <= 0x7f;
		if state.anchor_ok && continues {
			// The character joins the cluster of the cell before the cursor.
			self.attach_to_prev(c, state);
			return;
		}
		if !continues {
			// The segmenter buffer held the previous cluster: start the new
			// cell's cluster with this character.
			state.start_cell(c);
		}
		let width = char_width(c);
		if width == 0 {
			// A zero-width character that starts a new cell (a soft hyphen,
			// say) still attaches to the previous cell; with none it is
			// dropped, as in kitty.
			self.attach_to_prev(c, state);
			return;
		}
		self.write_new_cell(c, width, state);
	}

	/// Writes `c`, which occupies `width` cells, at the cursor: kitty's
	/// overwrite, autowrap, insert-mode and wide-character rules.
	fn write_new_cell(&mut self, c: char, width: u8, state: &mut TextLoop) {
		let width = usize::from(width);
		if width > self.cols {
			return; // wider than the screen: discarded
		}
		self.vt.last_char = Some(c);
		// The character about to be written clears the block under the cursor
		// (a pending wrap has nothing under it yet).
		let x = self.cursor_x();
		if x < self.cols {
			let row = self.cursor.row;
			let block = self.grid[row].cell(x).multicell();
			if block.is_some_and(|block| block.y() > 0) {
				// A block that started on an earlier row is stepped over
				// instead of overwritten.
				self.move_cursor_past(1);
				state.restart(self, c);
			} else if self.grid[row].cell(x).is_occupied() {
				self.clear_under(row, x);
			}
		}
		if self.cursor_x() + width > self.cols {
			if self.modes.autowrap {
				self.wrap();
				state.restart(self, c);
			} else {
				// Without autowrap the character goes as far right as it
				// fits, overwriting what was there.
				self.cursor.col = self.cols - width;
				self.cursor.wrap_pending = false;
			}
			let (row, col) = (self.cursor.row, self.cursor.col);
			let block = self.grid[row].cell(col).multicell();
			if block.is_some_and(|block| block.y() > 0) {
				self.move_cursor_past(width);
				state.restart(self, c);
			} else if self.grid[row].cell(col).is_occupied() {
				self.clear_under(row, col);
			}
		}
		if self.modes.insert {
			self.insert_blanks(width);
		}
		let (row, col) = (self.cursor.row, self.cursor.col);
		if width == 2 {
			if let Some(block) = self.grid[row].cell(col + 1).multicell()
				&& block.y() > 0
			{
				// The second cell belongs to a block from an earlier row:
				// step the whole pair past it.
				self.cursor.col += 1;
				self.move_cursor_past(2);
				state.restart(self, c);
			} else {
				self.clear_second_cell(row, col + 1);
			}
			let (row, col) = (self.cursor.row, self.cursor.col);
			let mut wide = self.text_cell(c);
			wide.set_width(Width::Wide);
			let mut spacer = self.text_cell('\0');
			spacer.set_width(Width::Spacer);
			self.grid[row].set(col, wide);
			self.grid[row].set(col + 1, spacer);
			state.prev = Some((row, col));
			state.anchor_ok = true;
			self.advance(width);
			return;
		}
		let cell = self.text_cell(c);
		self.grid[row].set(col, cell);
		state.prev = Some((row, col));
		state.anchor_ok = true;
		self.advance(width);
	}

	/// Moves the cursor `width` columns right; landing on the last column
	/// leaves the cursor one past the row's end (`wrap_pending`).
	const fn advance(&mut self, width: usize) {
		if self.cursor.col + width >= self.cols {
			self.cursor.col = self.cols.saturating_sub(1);
			self.cursor.wrap_pending = true;
		} else {
			self.cursor.col += width;
			self.cursor.wrap_pending = false;
		}
	}

	/// Autowrap: marks the row as continued and moves to the next row's start,
	/// dropping any selection on the row the text continues on.
	fn wrap(&mut self) {
		self.grid[self.cursor.row].wrapped = true;
		self.linefeed();
		self.cursor.col = 0;
		self.cursor.wrap_pending = false;
		self.writing_row(self.cursor.row);
	}

	/// Text is about to land on row `row`. kitty clears a selection touching
	/// the row it draws into, so typing over selected text drops it. An
	/// anchor row ([`Line::surface`]) holds no text: a program printing into
	/// it (a full-screen program such as `top` redrawing the main screen in
	/// place) takes the row back, and the surface anchored there goes at the
	/// end of the feed ([`Screen::sweep_surface_anchors`]), as it does when
	/// the row is erased. Not behind a `ConPTY`: it repaints rows from a
	/// screen of its own that never saw the anchor (`Write-Progress`
	/// restoring what it covered), which takes nothing back.
	fn writing_row(&mut self, row: usize) {
		self.clear_selection_on_line(row);
		if !self.behind_conpty()
			&& let Some(line) = self.grid.get_mut(row)
		{
			line.surface = None;
		}
	}

	/// Appends `c` to the cluster of the cell before the cursor, widening or
	/// narrowing it for a variation selector, widening it for Thai or Lao AM.
	fn attach_to_prev(&mut self, c: char, state: &mut TextLoop) {
		let Some((row, col)) = state.prev else {
			return;
		};
		let cell = self.grid[row].cell(col);
		let origin = match cell.multicell() {
			// Only the first row of a block can take combining characters.
			Some(block) if block.y() > 0 => return,
			Some(block) => col.saturating_sub(usize::from(block.x())),
			None if cell.width() == Width::Spacer => col.saturating_sub(1),
			None => col,
		};
		let line = &self.grid[row];
		let cell = line.cell(origin);
		if cell.ch() == '\0' {
			return; // an empty cell cannot take a mark, as in kitty
		}
		let extra = line.extra_of(cell).unwrap_or("");
		// kitty's cap, a DoS guard; a character takes at least a byte, so
		// only a long continuation needs counting.
		if extra.len() + 1 >= MAX_CLUSTER_CHARS && 1 + extra.chars().count() >= MAX_CLUSTER_CHARS {
			return;
		}
		let (width, block) = (cell.width(), cell.multicell());
		// VS15 narrows a two-column character: a plain wide one (also a
		// VS16-widened emoji) or an OSC 66 block whose `w` key was 2. VS16 only
		// widens a one-column cell that is not a block, as in kitty, and so
		// does Thai or Lao AM. The character before the selector decides
		// whether it is an emoji.
		let emoji =
			|| is_emoji_presentation_base(extra.chars().next_back().unwrap_or_else(|| cell.ch()));
		let narrows = c == VS15
			&& (width == Width::Wide || block.is_some_and(|block| block.width() == 2))
			&& emoji();
		let widens = width == Width::Narrow
			&& block.is_none()
			&& if c == VS16 {
				emoji()
			} else {
				widens_narrow_cell(c)
			};
		self.grid[row].push_extra(origin, c.encode_utf8(&mut [0; char::MAX_LEN_UTF8]));
		if widens {
			self.widen(row, origin, state);
		} else if narrows {
			self.narrow(row, origin, state);
		}
	}

	/// Grows the cell at (`row`, `col`) from one column to two, moving it
	/// (wrapping if needed) when its second column is not free.
	fn widen(&mut self, row: usize, col: usize, state: &mut TextLoop) {
		if col + 1 >= self.cols {
			self.move_widened(row, col, state);
			return;
		}
		let second = self.grid[row].cell(col + 1);
		if second.multicell().is_some_and(|block| block.y() > 0) {
			self.move_widened(row, col, state);
			return;
		}
		if second.is_occupied() {
			self.clear_second_cell_spaces(row, col + 1);
		}
		let mut cell = self.grid[row].cell(col);
		let spacer = spacer_for(cell);
		cell.set_width(Width::Wide);
		self.grid[row].set(col, cell);
		// The second column takes the base's pen and link, not the current
		// ones (kitty copies the whole cell over).
		self.grid[row].set(col + 1, spacer);
		state.prev = Some((row, col));
		state.anchor_ok = true;
		state.ascii = false;
		// The cursor sat right after the base cell and now has one more
		// column to step over.
		if self.cursor.row == row && self.cursor.col == col + 1 {
			self.advance(1);
		}
	}

	/// Moves a character that just widened out of the way. The original cell is
	/// cleared whether or not a new home was found.
	fn move_widened(&mut self, row: usize, col: usize, state: &mut TextLoop) {
		let (cell_row, cell_col) = (self.cursor.row, self.cursor.col);
		let mut cell = self.grid[row].cell(col);
		let extra = self.grid[row].extra(col).map(str::to_owned);
		let spacer = spacer_for(cell);
		cell.drop_extra();
		cell.set_width(Width::Wide);
		self.cursor.row = row;
		self.cursor.col = col;
		// First, for its row may scroll and its new home be the same cells.
		self.grid[row].set(col, Cell::default());
		let moved = self.move_cursor_past(2);
		if moved {
			let (row, col) = (self.cursor.row, self.cursor.col);
			self.grid[row].set(col, cell);
			self.grid[row].set_extra(col, extra.as_deref());
			self.grid[row].set(col + 1, spacer);
			self.cursor.col = (col + 2).min(self.cols - 1);
			self.cursor.wrap_pending = col + 2 >= self.cols;
		} else {
			self.cursor.row = cell_row;
			self.cursor.col = cell_col;
		}
		state.reinit(self);
	}

	/// Narrows the two-column character at (`row`, `col`) to one column after
	/// VS15.
	///
	/// The cell is either a plain wide character (or a VS16-widened emoji),
	/// whose second column is dropped, or an OSC 66 block two cells wide per
	/// column, whose right half is cleared on every row and whose left half
	/// keeps the block, now one cell wide per column. Cleared cells keep their
	/// colors and attributes.
	///
	/// Two deliberate differences from kitty: it refuses when any part of a
	/// block is missing (kitty's check covers a block reaching
	/// above the retained scrollback, and here the grid code clears a block as
	/// soon as an edit would split it, so a block is always whole), and it only
	/// moves the cursor when the cursor sits on one of the block's rows, while
	/// kitty subtracts the half width unconditionally (kitty's loop also
	/// rewrites rows above the block, which we do not).
	fn narrow(&mut self, row: usize, col: usize, state: &mut TextLoop) {
		if self.grid[row].cell(col).multicell().is_none() {
			let next = col + 1;
			if next < self.cols && self.grid[row].cell(next).multicell().is_none() {
				self.grid[row].cells_mut()[next].clear_text();
			}
			self.grid[row].cells_mut()[col].set_width(Width::Narrow);
			if self.cursor.row == row && self.cursor.col > col {
				self.cursor.col -= 1;
			}
			state.prev = Some((row, col));
			state.anchor_ok = true;
			state.ascii = false;
			return;
		}
		let block = self.grid[row].cell(col).multicell().expect("just checked");
		let high = usize::from(block.cells_high());
		let wide = usize::from(block.cells_wide());
		let half = wide / 2;
		if half == 0 || row + high > self.rows || col + wide > self.cols {
			return; // a fragment of a block has nothing to halve
		}
		let whole = self
			.grid
			.range(row..row + high)
			.enumerate()
			.all(|(dy, line)| {
				line.cells()[col..col + wide]
					.iter()
					.enumerate()
					.all(|(dx, cell)| {
						cell.multicell().is_some_and(|cell| {
							cell.cells_wide() == block.cells_wide()
								&& cell.cells_high() == block.cells_high()
								&& cell.x() == dx as u8
								&& cell.y() == dy as u8
						})
					})
			});
		if !whole {
			return; // not whole: leave it alone, as kitty does
		}
		let (numerator, denominator) = block.subscale();
		let Some(narrowed) = Multicell::new(
			1,
			block.scale(),
			numerator,
			denominator,
			block.valign(),
			block.halign(),
			block.natural_width(),
		) else {
			return;
		};
		for (dy, line) in self.grid.range_mut(row..row + high).enumerate() {
			let (left, right) = line.cells_mut()[col..col + wide].split_at_mut(half);
			for (dx, cell) in left.iter_mut().enumerate() {
				cell.set_multicell(Some(narrowed.offset(dx as u8, dy as u8)));
			}
			right.iter_mut().for_each(Cell::clear_text);
		}
		// The cursor loses the old half width.
		if (row..row + high).contains(&self.cursor.row) {
			let x = self.cursor_x().saturating_sub(half);
			if x >= self.cols {
				self.cursor.col = self.cols - 1;
				self.cursor.wrap_pending = true;
			} else {
				self.cursor.col = x;
				self.cursor.wrap_pending = false;
			}
		}
		state.prev = Some((row, col));
		state.anchor_ok = true;
		state.ascii = false;
	}

	/// Maps `c` through the active character set (the translation tables only
	/// hold the low 256 code points).
	const fn map_char(&self, c: char) -> char {
		if c as u32 >= 256 {
			return c;
		}
		match self.vt.charsets[self.vt.shift] {
			Charset::Ascii => c,
			Charset::LineDrawing => line_drawing(c),
			Charset::Cp437 => cp437(c),
			Charset::Vax42 => vax42(c),
			Charset::Uk => {
				if c == '#' {
					'£'
				} else {
					c
				}
			},
		}
	}

	/// The cell whose text is continued at the cursor: the cell before it, or
	/// the last cell of the row above when the cursor is at the start of a row
	/// that continues it.
	fn anchor(&self) -> Option<(usize, usize)> {
		// A pending wrap means the cursor sits one column past the row's end.
		let x = self.cursor_x();
		if x > 0 {
			Some((self.cursor.row, x - 1))
		} else if self.cursor.row > 0 && self.grid[self.cursor.row - 1].wrapped {
			Some((self.cursor.row - 1, self.cols - 1))
		} else {
			None
		}
	}

	/// The text-holding cell of the character at (`row`, `col`): a wide
	/// character's second column and a block's non-origin cells point at the
	/// cell that holds the cluster.
	fn text_origin(&self, row: usize, col: usize) -> Option<(usize, Cell)> {
		let line = &self.grid[row];
		let cell = line.cell(col);
		let origin = match cell.multicell() {
			Some(block) => col.checked_sub(usize::from(block.x()))?,
			None if cell.width() == Width::Spacer => col.checked_sub(1)?,
			None => col,
		};
		let cell = if origin == col {
			cell
		} else {
			line.cell(origin)
		};
		(cell.ch() != '\0').then_some((origin, cell))
	}

	/// Clears the character under (`row`, `col`) before it is overwritten:
	/// spaces when the cursor is not on a wide character's or block's top-left
	/// cell, an erased cell when it is.
	fn clear_under(&mut self, row: usize, col: usize) {
		if col >= self.cols {
			return;
		}
		if let Some(block) = self.grid[row].cell(col).multicell() {
			self.nuke_block(row, col, !block.is_origin());
			return;
		}
		let spaces = self.grid[row].cell(col).width() == Width::Spacer;
		self.clear_wide(row, col, spaces);
	}

	/// Clears whatever the second column of a wide character would overwrite,
	/// replacing a block or wide character there with spaces.
	fn clear_second_cell(&mut self, row: usize, col: usize) {
		if col >= self.cols {
			return;
		}
		if self.grid[row].cell(col).multicell().is_some() {
			self.nuke_block(row, col, true);
			return;
		}
		self.clear_wide(row, col, true);
	}

	/// [`Self::clear_second_cell`] with erased cells.
	fn clear_second_cell_spaces(&mut self, row: usize, col: usize) {
		if col >= self.cols {
			return;
		}
		if self.grid[row].cell(col).multicell().is_some() {
			self.nuke_block(row, col, false);
			return;
		}
		self.clear_wide(row, col, false);
	}

	/// Clears both cells of the wide character at (`row`, `col`), keeping each
	/// cell's attributes and only replacing its text. A narrow cell there
	/// belongs to no wide character: the wide one that may start in the next
	/// column is left alone.
	fn clear_wide(&mut self, row: usize, col: usize, spaces: bool) {
		if col >= self.cols {
			return;
		}
		let start = match self.grid[row].cell(col).width() {
			Width::Narrow => return,
			Width::Spacer => col.saturating_sub(1),
			Width::Wide => col,
		};
		// Through `Line::set`, which keeps the row's blank end: most calls
		// change nothing.
		let line = &mut self.grid[row];
		for x in start..(start + 2).min(self.cols) {
			let mut cell = line.cell(x);
			if cell.multicell().is_none() && cell.width() != Width::Narrow {
				cell.clear_char();
				if spaces {
					cell.set_ch(' ');
				}
				line.set(x, cell);
			}
		}
	}

	/// Clears the whole OSC 66 block containing (`row`, `col`). Every cell of
	/// the block is cleared, on every row it spans; the cells keep their
	/// attributes.
	pub(super) fn nuke_block(&mut self, row: usize, col: usize, spaces: bool) {
		let Some(block) = self.grid[row].cell(col).multicell() else {
			return;
		};
		let (wide, high) = (usize::from(block.cells_wide()), usize::from(block.cells_high()));
		let first_row = row.saturating_sub(usize::from(block.y()));
		let first_col = col.saturating_sub(usize::from(block.x()));
		for y in first_row..(first_row + high).min(self.rows) {
			for x in first_col..(first_col + wide).min(self.cols) {
				let cell = &mut self.grid[y].cells_mut()[x];
				if let Some(cell_block) = cell.multicell()
					&& cell_block.cells_wide() == block.cells_wide()
					&& cell_block.cells_high() == block.cells_high()
					&& cell_block.x() == (x - first_col) as u8
				{
					cell.clear_text();
					if spaces {
						cell.set_ch(' ');
					}
				}
			}
		}
	}

	/// Clears every OSC 66 block that overlaps the cells `rows` × `cols`,
	/// each block whole, on every row and column it spans.
	///
	/// The erase, insert, delete, line and scroll operations in `screen.rs`
	/// must call this before they move or clear cells: a block's cells only
	/// make sense together, since each carries its offset from the block's
	/// origin, so a block split by an edit must not survive. Pass the rows and
	/// columns the operation rewrites; cells of a cleared block that lie
	/// outside them are cleared too. `spaces` replaces the block's text with
	/// spaces instead of erased cells, which is what kitty's editing controls
	/// ask for.
	pub(super) fn clear_multicells_intersecting(
		&mut self,
		rows: std::ops::Range<usize>,
		cols: std::ops::Range<usize>,
		spaces: bool,
	) {
		// Every scroll lands here; output that never sized text skips it.
		if !self.scroll.blocks {
			return;
		}
		let end = cols.end.min(self.cols);
		for row in rows.start.min(self.rows)..rows.end.min(self.rows) {
			let mut col = cols.start.min(end);
			while let Some(at) = self.grid[row].cells()[col..end]
				.iter()
				.position(|cell| cell.multicell().is_some())
			{
				self.nuke_block(row, col + at, spaces);
				col += at + 1;
			}
		}
	}

	/// [`Self::clear_multicells_intersecting`] for the cells `from..to` of one
	/// row, the shape the per-line editing controls need.
	pub(super) fn clear_multicells_in(&mut self, row: usize, from: usize, to: usize, spaces: bool) {
		self.clear_multicells_intersecting(row..row + 1, from..to, spaces);
	}

	/// Whether the `count` cells at (`row`, `start`) include one belonging to
	/// a block that starts on an earlier row.
	fn has_block_from_above(&self, row: usize, start: usize, count: usize) -> bool {
		(start..start + count).any(|x| {
			x < self.cols
				&& self.grid[row]
					.cell(x)
					.multicell()
					.is_some_and(|block| block.y() > 0)
		})
	}

	/// Advances the cursor (wrapping, or backing up when autowrap is off) to
	/// `width` consecutive columns that do not overlap a block from an earlier
	/// row, clearing a block that starts on this row. Blocks that leave no room
	/// on the last row below the scroll region, which has no row after it and
	/// scrolls nothing up, are cleared as well. Returns false when `width`
	/// cannot fit on a row at all.
	fn move_cursor_past(&mut self, width: usize) -> bool {
		if width > self.cols {
			return false;
		}
		loop {
			let row = self.cursor.row;
			let start = self.cursor_x();
			let mut x = start;
			while x + width <= self.cols {
				if !self.has_block_from_above(row, x, width) {
					self.cursor.col = x;
					self.cursor.wrap_pending = false;
					self.clear_under(row, x);
					return true;
				}
				x += 1;
			}
			if !self.modes.autowrap && !self.has_block_from_above(row, self.cols - width, width) {
				let x = self.cols - width;
				self.cursor.col = x;
				self.cursor.wrap_pending = false;
				self.clear_under(row, x);
				return true;
			}
			if start == 0 && row > self.vt.bottom && row + 1 == self.rows {
				for x in 0..width {
					self.nuke_block(row, x, true);
					// Whatever is left of a block that was not whole.
					self.grid[row].cells_mut()[x].clear_text();
				}
			} else {
				self.wrap();
			}
		}
	}

	/// Places one cluster as its own block, as the variable-width OSC 66 path
	/// does.
	fn place_cluster(&mut self, command: &SizeCommand, cluster: &str) {
		let width = cluster_width(cluster);
		if width == 0 {
			return;
		}
		if let Some(block) = Multicell::new(
			width,
			command.scale as u8,
			command.subscale_n as u8,
			command.subscale_d as u8,
			command.vertical_align as u8,
			command.horizontal_align as u8,
			true,
		) {
			self.place_block(block, cluster);
		}
	}

	/// Places one block of text at the cursor. `block` describes the top-left
	/// cell; `text` is the block's text, kept in that cell.
	fn place_block(&mut self, block: Multicell, text: &str) {
		let width = usize::from(block.cells_wide());
		let height = usize::from(block.cells_high());
		let region = self.vt.bottom + 1 - self.vt.top;
		if width > self.cols || height > region {
			return; // too big for the screen: the block is discarded
		}
		self.move_cursor_past(width);
		if self.cursor.row > self.vt.bottom {
			// Nothing scrolls below the region: the block ends on the last row
			// at the lowest.
			self.cursor.row = self.cursor.row.min(self.rows - height);
		} else if height > 1 {
			let available = self.vt.bottom + 1 - self.cursor.row;
			if height > available {
				let extra = height - available;
				self.scroll_up(extra);
				self.cursor.row = self.cursor.row.saturating_sub(extra);
			}
		}
		if self.modes.insert {
			let row = self.cursor.row;
			for y in row..(row + height).min(self.rows) {
				self.cursor.row = y;
				self.insert_blanks(width);
			}
			self.cursor.row = row;
		}
		let (row, col) = (self.cursor.row, self.cursor.col);
		// Clear the blocks the new one is written over (kitty does this cell by
		// cell, but clearing first keeps a fresh block from being nuked by a
		// stale one).
		for y in row..(row + height).min(self.rows) {
			for x in col..(col + width).min(self.cols) {
				if self.grid[y].cell(x).multicell().is_some() {
					self.clear_under(y, x);
				}
			}
		}
		for y in row..(row + height).min(self.rows) {
			for x in col..(col + width).min(self.cols) {
				let mut cell = self.text_cell('\0');
				cell.set_multicell(Some(block.offset((x - col) as u8, (y - row) as u8)));
				self.grid[y].set(x, cell);
			}
		}
		let mut chars = text.chars();
		let first = chars.next().unwrap_or('\0');
		let line = &mut self.grid[row];
		line.cells_mut()[col].set_ch(first);
		line.set_extra(col, Some(chars.as_str()));
		self.advance(width);
	}
}

/// The segmentation state carried through one text run.
struct TextLoop {
	/// Splits the text into cells, once brought up to date ([`Seed`]).
	seg:       Segmenter,
	/// What `seg` still has to be fed.
	seed:      Seed,
	/// The cell the cursor sits after, which a continuation character would
	/// join.
	prev:      Option<(usize, usize)>,
	/// Whether `prev` holds text (an empty cell cannot take a mark).
	anchor_ok: bool,
	/// Whether the segmenter's buffer ends with a printable ASCII character,
	/// which is what the batched ASCII path needs (two ASCII characters never
	/// share a cell).
	ascii:     bool,
}

impl TextLoop {
	/// A loop for a run starting at the cursor: the cell before the cursor
	/// seeds the segmenter, so a character that continues its cluster joins
	/// it.
	fn new(screen: &Screen) -> Self {
		let mut state = Self {
			seg:       Segmenter::new(),
			seed:      Seed::Empty,
			prev:      None,
			anchor_ok: false,
			ascii:     true,
		};
		state.reinit(screen);
		state
	}

	/// Re-derives the state from the cursor and starts a fresh cell whose
	/// first character is `c`: the cursor moved in the middle of writing it, so
	/// the segmenter no longer describes the cell being built.
	fn restart(&mut self, screen: &Screen, c: char) {
		self.reinit(screen);
		self.start_cell(c);
		self.ascii = is_printable_ascii(c as u8) && c as u32 <= 0x7f;
	}

	/// Re-derives the state from the cursor position.
	fn reinit(&mut self, screen: &Screen) {
		self.prev = screen.anchor();
		self.anchor_ok = false;
		self.ascii = true;
		self.seed = Seed::Empty;
		if let Some((row, col)) = self.prev
			&& let Some((col, cell)) = screen.text_origin(row, col)
		{
			let last = screen.grid[row]
				.extra_of(cell)
				.and_then(|extra| extra.chars().next_back())
				.unwrap_or_else(|| cell.ch());
			self.anchor_ok = true;
			// What the cluster ends with decides whether ASCII may join it: a
			// prepend character takes the next one along.
			self.ascii = is_printable_ascii(last as u8) && last as u32 <= 0x7f;
			self.seed = Seed::Cell { row, col, breaks_simple: self.ascii || simple_width(last) != 0 };
		}
	}

	/// Starts a new cell whose first character is `c`.
	const fn start_cell(&mut self, c: char) {
		self.seed = Seed::Char(c);
	}

	/// The segmenter, brought up to date: the cell's cluster is read from
	/// `screen`, which must not have changed since [`Self::reinit`].
	fn segmenter(&mut self, screen: &Screen) -> &mut Segmenter {
		match std::mem::replace(&mut self.seed, Seed::Ready) {
			Seed::Ready => {},
			Seed::Empty => self.seg.reset(),
			Seed::Char(c) => {
				self.seg.reset();
				self.seg.step(c);
			},
			Seed::Cell { row, col, .. } => {
				self.seg.reset();
				let line = &screen.grid[row];
				self.seg.step(line.cell(col).ch());
				for c in line.extra(col).unwrap_or_default().chars() {
					self.seg.step(c);
				}
			},
		}
		&mut self.seg
	}

	/// [`Segmenter::breaks_before_simple`] of the up-to-date segmenter.
	fn breaks_before_simple(&self) -> bool {
		match self.seed {
			Seed::Ready => self.seg.breaks_before_simple(),
			Seed::Empty => false,
			Seed::Char(last) => simple_width(last) != 0,
			Seed::Cell { breaks_simple, .. } => breaks_simple,
		}
	}
}

/// What a [`TextLoop`]'s segmenter has yet to be fed: stepping it costs a
/// table lookup a character, which the batched paths, starting a cell per
/// character, never need, so it is fed only when the per-character path
/// runs.
#[derive(Clone, Copy)]
enum Seed {
	/// Nothing: the segmenter is up to date.
	Ready,
	/// A reset: nothing was stepped into the cell.
	Empty,
	/// A reset and the cell's first character.
	Char(char),
	/// Replay the cell at (`row`, `col`) if needed. `breaks_simple` proves
	/// a simple base cannot join, without replaying the marks.
	Cell { row: usize, col: usize, breaks_simple: bool },
}

/// The metadata of an OSC 66 command, all zero when absent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SizeCommand {
	/// `w`: width in cells (0: the terminal measures the text).
	width:            u32,
	/// `s`: integer scale (clamped to 1–7 when used).
	scale:            u32,
	/// `n`: fractional scale numerator.
	subscale_n:       u32,
	/// `d`: fractional scale denominator.
	subscale_d:       u32,
	/// `v`: vertical alignment (0 top, 1 bottom, 2 centered).
	vertical_align:   u32,
	/// `h`: horizontal alignment (0 left, 1 right, 2 centered).
	horizontal_align: u32,
}

impl SizeCommand {
	/// Parses the `key=value(:key=value)*` metadata, rejecting anything
	/// malformed.
	fn parse(meta: &[u8]) -> Option<Self> {
		let mut command = Self::default();
		let mut i = 0;
		while i < meta.len() {
			let field = match meta[i] {
				b'w' => &mut command.width,
				b's' => &mut command.scale,
				b'n' => &mut command.subscale_n,
				b'd' => &mut command.subscale_d,
				b'v' => &mut command.vertical_align,
				b'h' => &mut command.horizontal_align,
				_ => return None,
			};
			i += 1;
			if meta.get(i) != Some(&b'=') {
				return None;
			}
			i += 1;
			let start = i;
			let end = (i + 10).min(meta.len());
			let mut value: u64 = 0;
			while i < end && meta[i].is_ascii_digit() {
				value = value * 10 + u64::from(meta[i] - b'0');
				i += 1;
			}
			if i == start || value > u64::from(u32::MAX) {
				return None;
			}
			*field = value as u32;
			if i == meta.len() {
				break;
			}
			match meta[i] {
				b':' => i += 1,
				_ => return None,
			}
		}
		Some(command)
	}
}

/// Whether `c` is a zero-width character no character set maps and that
/// changes no cell's width (a combining mark, a joiner; not a variation
/// selector): [`Screen::print_char`] only ever appends it to the cell before
/// the cursor.
fn is_plain_mark(c: char) -> bool {
	c as u32 >= 256 && width_neutral(c)
}

/// Whether `byte` is a printable ASCII character (which the batched path may
/// write).
const fn is_printable_ascii(byte: u8) -> bool {
	byte >= 0x20 && byte < 0x7f
}

/// The second column of `cell` widened to two: the base's colors, link and
/// mark, no text.
const fn spacer_for(cell: Cell) -> Cell {
	let mut spacer = Cell::erased(cell.style());
	spacer.set_link(cell.link());
	spacer.set_mark(cell.mark());
	spacer.set_width(Width::Spacer);
	spacer
}

/// Decodes an OSC 66 payload: invalid UTF-8 is dropped and C0 and C1 control
/// characters are removed.
fn decode_safe_utf8(bytes: &[u8]) -> String {
	let mut out = String::with_capacity(bytes.len());
	// Invalid sequences, an incomplete one at the end included, are dropped.
	for chunk in bytes.utf8_chunks() {
		push_visible(&mut out, chunk.valid());
	}
	out
}

/// Appends the characters of `text` that are neither C0 nor C1 controls.
fn push_visible(out: &mut String, text: &str) {
	for c in text.chars() {
		let value = c as u32;
		if value >= 0x20 && !(0x7f..=0x9f).contains(&value) {
			out.push(c);
		}
	}
}

/// Maps a character through the DEC special graphics set (the VT100
/// translation table).
const fn line_drawing(c: char) -> char {
	match c {
		'+' => '→',
		',' => '←',
		'-' => '↑',
		'.' => '↓',
		'0' => '█',
		'_' => '\u{a0}',
		'`' => '◆',
		'a' => '▒',
		'b' => '␉',
		'c' => '␌',
		'd' => '␍',
		'e' => '␊',
		'f' => '°',
		'g' => '±',
		'h' => '░',
		'i' => '␋',
		'j' => '┘',
		'k' => '┐',
		'l' => '┌',
		'm' => '└',
		'n' => '┼',
		'o' => '⎺',
		'p' => '⎻',
		'q' => '─',
		'r' => '⎼',
		's' => '⎽',
		't' => '├',
		'u' => '┤',
		'v' => '┴',
		'w' => '┬',
		'x' => '│',
		'y' => '≤',
		'z' => '≥',
		'{' => 'π',
		'|' => '≠',
		'}' => '£',
		'~' => '·',
		_ => c,
	}
}

/// Maps a character through IBM code page 437 (`U`).
const fn cp437(c: char) -> char {
	let value = c as usize;
	match value {
		0x00..=0x1f => DOS_CONTROL[value],
		0x20..=0x7e => c,
		0x7f => '⌂',
		_ => DOS_HIGH[value - 0x80],
	}
}

/// Maps a character through the VAX 42 map (`V`): code page 437 with eight
/// letters replaced by Cyrillic ones.
const fn vax42(c: char) -> char {
	match c {
		'!' => 'л',
		'>' => 'е',
		'`' => 'с',
		'h' => 'е',
		'o' => 'к',
		'r' => 'т',
		't' => 'л',
		'u' => 'е',
		_ => cp437(c),
	}
}

/// Code page 437's control ranges (`0x00..=0x1f`), shared with the VAX 42 map.
const DOS_CONTROL: [char; 32] = [
	'\u{0}', '\u{263a}', '\u{263b}', '\u{2665}', '\u{2666}', '\u{2663}', '\u{2660}', '\u{2022}',
	'\u{25d8}', '\u{25cb}', '\u{25d9}', '\u{2642}', '\u{2640}', '\u{266a}', '\u{266b}', '\u{263c}',
	'\u{25b6}', '\u{25c0}', '\u{2195}', '\u{203c}', '\u{b6}', '\u{a7}', '\u{25ac}', '\u{21a8}',
	'\u{2191}', '\u{2193}', '\u{2192}', '\u{2190}', '\u{221f}', '\u{2194}', '\u{25b2}', '\u{25bc}',
];

/// Code page 437's high half (`0x80..=0xff`), shared with the VAX 42 map.
const DOS_HIGH: [char; 128] = [
	'\u{c7}', '\u{fc}', '\u{e9}', '\u{e2}', '\u{e4}', '\u{e0}', '\u{e5}', '\u{e7}', '\u{ea}',
	'\u{eb}', '\u{e8}', '\u{ef}', '\u{ee}', '\u{ec}', '\u{c4}', '\u{c5}', '\u{c9}', '\u{e6}',
	'\u{c6}', '\u{f4}', '\u{f6}', '\u{f2}', '\u{fb}', '\u{f9}', '\u{ff}', '\u{d6}', '\u{dc}',
	'\u{a2}', '\u{a3}', '\u{a5}', '\u{20a7}', '\u{192}', '\u{e1}', '\u{ed}', '\u{f3}', '\u{fa}',
	'\u{f1}', '\u{d1}', '\u{aa}', '\u{ba}', '\u{bf}', '\u{2310}', '\u{ac}', '\u{bd}', '\u{bc}',
	'\u{a1}', '\u{ab}', '\u{bb}', '\u{2591}', '\u{2592}', '\u{2593}', '\u{2502}', '\u{2524}',
	'\u{2561}', '\u{2562}', '\u{2556}', '\u{2555}', '\u{2563}', '\u{2551}', '\u{2557}', '\u{255d}',
	'\u{255c}', '\u{255b}', '\u{2510}', '\u{2514}', '\u{2534}', '\u{252c}', '\u{251c}', '\u{2500}',
	'\u{253c}', '\u{255e}', '\u{255f}', '\u{255a}', '\u{2554}', '\u{2569}', '\u{2566}', '\u{2560}',
	'\u{2550}', '\u{256c}', '\u{2567}', '\u{2568}', '\u{2564}', '\u{2565}', '\u{2559}', '\u{2558}',
	'\u{2552}', '\u{2553}', '\u{256b}', '\u{256a}', '\u{2518}', '\u{250c}', '\u{2588}', '\u{2584}',
	'\u{258c}', '\u{2590}', '\u{2580}', '\u{3b1}', '\u{df}', '\u{393}', '\u{3c0}', '\u{3a3}',
	'\u{3c3}', '\u{b5}', '\u{3c4}', '\u{3a6}', '\u{398}', '\u{3a9}', '\u{3b4}', '\u{221e}',
	'\u{3c6}', '\u{3b5}', '\u{2229}', '\u{2261}', '\u{b1}', '\u{2265}', '\u{2264}', '\u{2320}',
	'\u{2321}', '\u{f7}', '\u{2248}', '\u{b0}', '\u{2219}', '\u{b7}', '\u{221a}', '\u{207f}',
	'\u{b2}', '\u{25a0}', '\u{a0}',
];

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		CaptureFormat,
		cell::{Line, Pen},
	};

	/// A fresh `cols`×`rows` screen.
	fn screen(cols: u16, rows: u16) -> Screen {
		Screen::new(cols, rows)
	}

	/// Every cell's text: erased cells (and the cells of a block that hold no
	/// text) contribute nothing.
	fn line(screen: &Screen, row: usize) -> String {
		let mut out = String::new();
		let l = &screen.grid[row];
		for (col, cell) in l.cells().iter().enumerate() {
			if cell.ch() != '\0' {
				out.push(cell.ch());
				if let Some(extra) = l.extra(col) {
					out.push_str(extra);
				}
			}
		}
		out
	}

	/// The multicell tests' `line_text`: text, `_` for a block cell without
	/// text, `\0` for an erased cell.
	fn block_line(screen: &Screen, row: usize) -> String {
		let mut out = String::new();
		let l = &screen.grid[row];
		for (col, cell) in l.cells().iter().enumerate() {
			if cell.ch() != '\0' {
				out.push(cell.ch());
				if let Some(extra) = l.extra(col) {
					out.push_str(extra);
				}
			} else if cell.multicell().is_some() {
				out.push('_');
			} else {
				out.push('\0');
			}
		}
		out
	}

	/// The cursor column, which may be one past the row's end.
	fn cx(screen: &Screen) -> usize {
		screen.cursor_x()
	}

	/// The cursor row.
	fn cy(screen: &Screen) -> usize {
		screen.cursor.row
	}

	/// Draws `text` and asserts the cursor column afterwards.
	fn draw_expect(screen: &mut Screen, text: &str, x: usize) {
		screen.feed(text.as_bytes());
		assert_eq!(cx(screen), x, "after drawing {text:?}");
	}

	/// An OSC 66 command with all six metadata keys.
	fn block_cmd(
		screen: &mut Screen,
		text: &str,
		w: u32,
		scale: u32,
		n: u32,
		d: u32,
		v: u32,
		h: u32,
	) {
		screen.feed(format!("\x1b]66;w={w}:s={scale}:n={n}:d={d}:v={v}:h={h};{text}\x07").as_bytes());
	}

	/// The number of cells belonging to an OSC 66 block.
	fn count_blocks(screen: &Screen) -> usize {
		(0..screen.rows)
			.flat_map(|row| (0..screen.cols).map(move |col| (row, col)))
			.filter(|&(row, col)| screen.grid[row].cell(col).multicell().is_some())
			.count()
	}

	/// Moves the cursor to a 0-based (`row`, `col`).
	fn goto(screen: &mut Screen, row: usize, col: usize) {
		screen.feed(format!("\x1b[{};{}H", row + 1, col + 1).as_bytes());
	}

	fn block_at(screen: &Screen, row: usize, col: usize) -> Option<Multicell> {
		screen.grid[row].cell(col).multicell()
	}

	#[test]
	fn draws_wrapped_wide_and_combining_text() {
		let mut s = screen(5, 5);
		s.feed("ココx".as_bytes());
		assert_eq!(line(&s, 0), "ココx");
		assert_eq!((cx(&s), cy(&s)), (5, 0));
		s.feed("ニチハ".as_bytes());
		assert_eq!(line(&s, 0), "ココx");
		assert_eq!(line(&s, 1), "ニチ");
		assert_eq!(line(&s, 2), "ハ");
		assert_eq!((cx(&s), cy(&s)), (2, 2));
		s.feed("Ƶ̧\u{308}".as_bytes());
		assert_eq!(line(&s, 2), "ハƵ̧\u{308}");
		assert_eq!((cx(&s), cy(&s)), (3, 2));
		s.feed(b"xy");
		s.feed("\u{306}".as_bytes());
		assert_eq!(line(&s, 2), "ハƵ̧\u{308}xy\u{306}");
		assert_eq!((cx(&s), cy(&s)), (5, 2));
		s.feed("c".repeat(15).as_bytes());
		assert_eq!(line(&s, 0), "ニチ");
	}

	#[test]
	fn combining_marks_join_across_draws_and_after_a_full_row() {
		// The mark in the same run as the base.
		let mut s = screen(5, 5);
		let text = format!("{}\u{306}", "a".repeat(5));
		s.feed(text.as_bytes());
		assert_eq!(line(&s, 0), text);
		// The mark in its own run, with the cursor past the row's last column.
		let mut s = screen(5, 5);
		s.feed(b"aaaaa");
		s.feed("\u{306}".as_bytes());
		assert_eq!(line(&s, 0), text);
		// A carriage return drops the mark (there is no cell to join).
		let mut s = screen(5, 5);
		s.feed(b"aaaaa");
		s.feed(b"\r");
		s.feed("\u{306}".as_bytes());
		assert_eq!(line(&s, 0), "aaaaa");
	}

	#[test]
	fn ascii_after_a_prepend_joins_its_cluster_in_any_draw() {
		// U+0605 (Prepend) takes the next character into its cluster, which
		// here sits in the cell of the `q` it attached to.
		let whole = {
			let mut s = screen(6, 2);
			s.feed("q\u{605}MN".as_bytes());
			(line(&s, 0), cx(&s))
		};
		assert_eq!(whole, ("q\u{605}MN".to_owned(), 2));
		let mut s = screen(6, 2);
		s.feed("q\u{605}".as_bytes());
		s.feed(b"M");
		s.feed(b"N");
		assert_eq!((line(&s, 0), cx(&s)), whole);
	}

	#[test]
	fn draws_without_autowrap() {
		let mut s = screen(5, 5);
		s.feed(b"\x1b[?7l");
		s.feed("0\u{306}12345\u{306}6789\u{306}".as_bytes());
		assert_eq!(line(&s, 0), "0\u{306}1239\u{306}");
		assert_eq!((cx(&s), cy(&s)), (5, 0));
		s.feed("ab\u{306}".as_bytes());
		assert_eq!(line(&s, 0), "0\u{306}123b\u{306}");
		assert_eq!((cx(&s), cy(&s)), (5, 0));
	}

	#[test]
	fn draws_in_insert_mode() {
		let mut s = screen(5, 5);
		let text = "1\u{306}2345";
		s.feed(b"\x1b[4h");
		s.feed(text.repeat(5).as_bytes());
		assert_eq!(line(&s, 0), text);
		s.feed(b"\x1b[5D");
		assert_eq!((cx(&s), cy(&s)), (0, 4));
		s.feed("a\u{306}b".as_bytes());
		assert_eq!(line(&s, 4), "a\u{306}b1\u{306}23");
		assert_eq!((cx(&s), cy(&s)), (2, 4));
	}

	#[test]
	fn batched_ascii_run_crosses_wraps() {
		let mut s = screen(5, 5);
		s.feed(b"abcdefghijkl");
		assert_eq!(line(&s, 0), "abcde");
		assert_eq!(line(&s, 1), "fghij");
		assert_eq!(line(&s, 2), "kl");
		// Rows 0 and 1 continue onto the next row.
		assert!(s.grid[0].wrapped && s.grid[1].wrapped);
		assert!(!s.grid[2].wrapped);
		assert_eq!((cx(&s), cy(&s)), (2, 2));
	}

	#[test]
	fn batched_ascii_run_overwrites_the_last_column_without_autowrap() {
		let mut s = screen(5, 5);
		s.feed(b"\x1b[?7l");
		s.feed(b"abcdefgh");
		assert_eq!(line(&s, 0), "abcdh");
		assert_eq!((cx(&s), cy(&s)), (5, 0));
	}

	#[test]
	fn batched_ascii_run_applies_the_charset() {
		let mut s = screen(5, 5);
		s.feed(b"\x1b(0qqq\x1b(B");
		assert_eq!(line(&s, 0), "───");
	}

	#[test]
	fn batched_ascii_run_is_bypassed_by_insert_mode() {
		let mut s = screen(5, 5);
		s.feed(b"12345");
		goto(&mut s, 0, 0);
		s.feed(b"\x1b[4habc");
		assert_eq!(line(&s, 0), "abc12");
		assert_eq!((cx(&s), cy(&s)), (3, 0));
	}

	#[test]
	fn batched_ascii_run_overwrites_wide_characters() {
		// Overwriting the first cell of a wide character nukes it whole.
		let mut s = screen(5, 5);
		s.feed("ニチ".as_bytes());
		goto(&mut s, 0, 0);
		s.feed(b"ab");
		assert_eq!(line(&s, 0), "abチ");
		// Overwriting the second cell replaces the character with spaces.
		let mut s = screen(5, 5);
		s.feed("ニチ".as_bytes());
		goto(&mut s, 0, 1);
		s.feed(b"a");
		assert_eq!(line(&s, 0), " aチ");
		// A wide leading half after the scalar-first character must still
		// clear its spacer; copying exposes a leftover spacer as a lost blank.
		let mut batched = screen(5, 1);
		batched.feed("aニx\rab".as_bytes());
		let mut scalar = screen(5, 1);
		scalar.feed("aニx\r".as_bytes());
		scalar.feed(b"a");
		scalar.feed(b"b");
		for s in [&mut batched, &mut scalar] {
			s.select((0, 0), (0, 3));
			assert_eq!(s.selection_text().as_deref(), Some("ab x"));
			assert_eq!(s.grid[0].cells()[2].width(), Width::Narrow);
			assert_eq!(s.grid[0].cells()[2].ch(), '\0');
			assert_eq!(s.cursor(), Some((0, 2)));
		}
		assert_eq!(batched.runs(0), scalar.runs(0));
	}

	#[test]
	fn ascii_spans_preserve_clusters_styles_links_and_blocks_across_chunks() {
		for chunks in [vec!["ab\u{306}"], vec!["ab", "\u{306}"]] {
			let mut s = screen(5, 2);
			for chunk in chunks {
				s.feed(chunk.as_bytes());
			}
			assert_eq!(line(&s, 0), "ab\u{306}");
			assert_eq!(s.grid[0].extra(1), Some("\u{306}"));
			assert_eq!(s.cursor(), Some((0, 2)));
		}

		let input = "ab\u{306}\x1b[31m red\x1b[m\x1b]8;;https://stencil.so\x1b\\ link\x1b]8;;\x1b\\ \
		             ニ\rxy\x1b[2;1H\x1b]66;s=2;Z\x1b\\\x1b[4;1Htail";
		let mut batched = screen(20, 6);
		batched.feed(input.as_bytes());
		let mut scalar = screen(20, 6);
		for byte in input.as_bytes() {
			scalar.feed(std::slice::from_ref(byte));
		}
		assert_eq!(batched.cursor(), scalar.cursor());
		assert_eq!(batched.cursor(), Some((3, 4)));
		for row in 0..batched.rows() {
			assert_eq!(batched.runs(row), scalar.runs(row), "row {row}");
		}
		assert_eq!(
			batched
				.capture(CaptureFormat::Ansi, crate::Capture { scrollback: true, surfaces: false }),
			scalar
				.capture(CaptureFormat::Ansi, crate::Capture { scrollback: true, surfaces: false })
		);
		batched.select((0, 0), (3, 3));
		scalar.select((0, 0), (3, 3));
		assert_eq!(batched.selection_text(), scalar.selection_text());
	}

	#[test]
	fn rep_repeats_the_last_character() {
		let mut s = screen(5, 5);
		s.feed(b"a");
		s.feed(b"\x1b[b");
		assert_eq!(line(&s, 0), "aa");
		s.feed(b"\x1b[3b");
		assert_eq!(line(&s, 0), "aaaaa");
		s.feed(b" ");
		s.feed(b"\x1b[3b");
		assert_eq!(line(&s, 1), "    ");
		assert_eq!(line(&s, 0), "aaaaa");
	}

	#[test]
	fn rep_uses_the_cluster_at_the_cursor_not_the_last_character_as_its_anchor() {
		let mut s = screen(8, 2);
		s.feed("q\u{605}\x1b[5GZ\x1b[2G\x1b[3b".as_bytes());
		// The first repeated Z joins the Prepend, without advancing. The
		// other two occupy their own cells. The Z at column five survives.
		assert_eq!(s.grid[0].extra(0), Some("\u{605}Z"));
		assert_eq!(cx(&s), 3);
		assert_eq!(line(&s, 0), "q\u{605}ZZZZ");
		assert_eq!(s.grid[0].cell(3), Cell::BLANK);

		assert_same_as_scalar(9, 3, &[
			"中中中中x\r".as_bytes(),
			b".\x1b[31m\x1b]8;;https://example.org\x1b\\\x1b[5b",
			b"\x1b[?1049h_\x1b[40b",
			b"\x1b[?7l!\x1b[15b",
			b"\x1b[4h\x1b[4G\x1b[5b",
		]);
	}

	#[test]
	fn rep_counts_hold_past_one_buffer() {
		// 299 repetitions take more than one buffer for every UTF-8 length.
		for c in ['a', 'é', '中', '🙂'] {
			let mut s = screen(10, 80);
			s.feed(c.to_string().as_bytes());
			s.feed(b"\x1b[299b");
			let drawn: usize = (0..80)
				.map(|row| line(&s, row).chars().filter(|&x| x == c).count())
				.sum();
			assert_eq!(drawn, 300, "{c:?}");
		}
	}

	#[test]
	fn rep_needs_a_printed_character() {
		let mut s = screen(5, 5);
		s.feed(b"\x1b[5b");
		assert_eq!(line(&s, 0), "");
		assert_eq!((cx(&s), cy(&s)), (0, 0));
	}

	#[test]
	fn emoji_skin_tone_modifier_is_part_of_the_cluster() {
		let mut s = screen(5, 5);
		s.feed("\u{1f469}\u{1f3fd}".as_bytes());
		assert_eq!(line(&s, 0), "\u{1f469}\u{1f3fd}");
		assert_eq!(cx(&s), 2);
	}

	#[test]
	fn regional_indicators_pair_into_one_cell() {
		let mut s = screen(5, 5);
		s.feed("\u{1f1ee}\u{1f1f3}".as_bytes());
		assert_eq!(line(&s, 0), "\u{1f1ee}\u{1f1f3}");
		assert_eq!(cx(&s), 2);
		let mut s = screen(5, 5);
		s.feed(b"a");
		s.feed("\u{1f1ee}".as_bytes());
		s.feed(b"b");
		assert_eq!(line(&s, 0), "a\u{1f1ee}b");
		assert_eq!(cx(&s), 4);
	}

	#[test]
	fn zwj_sequences_and_joiners_join_the_previous_cell() {
		let mut s = screen(20, 5);
		let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}";
		s.feed(family.as_bytes());
		assert_eq!(line(&s, 0), family);
		assert_eq!(cx(&s), 2);
		for joiner in ['\u{200b}', '\u{200c}', '\u{200d}'] {
			let mut s = screen(20, 5);
			let text = format!("X{joiner}Y");
			s.feed(text.as_bytes());
			assert_eq!(line(&s, 0), text);
			assert_eq!(cx(&s), 2);
		}
	}

	#[test]
	fn variation_selectors_change_the_cell_width() {
		// An emoji-presentation character narrowed by VS15, and a second VS15
		// that finds nothing to narrow.
		let mut s = screen(5, 5);
		draw_expect(&mut s, "\u{1f610}", 2);
		draw_expect(&mut s, "\u{fe0e}", 1);
		draw_expect(&mut s, "\u{fe0e}", 1);
		let mut s = screen(5, 5);
		draw_expect(&mut s, "\u{1f610}\u{fe0e}", 1);
		draw_expect(&mut s, "\u{fe0e}", 1);
		// A text-presentation character widened by VS16.
		let mut s = screen(5, 5);
		draw_expect(&mut s, "\u{25b6}", 1);
		draw_expect(&mut s, "\u{fe0f}", 2);
		let mut s = screen(5, 5);
		draw_expect(&mut s, "\u{25b6}\u{fe0f}", 2);
		// Already wide, so VS16 changes nothing.
		let mut s = screen(5, 5);
		draw_expect(&mut s, "\u{26d4}\u{fe0f}", 2);
		draw_expect(&mut s, "\u{fe0f}", 2);
		let mut s = screen(5, 5);
		draw_expect(&mut s, "\u{26d4}", 2);
		draw_expect(&mut s, "\u{fe0f}", 2);
		// Already narrow, so VS15 changes nothing.
		let mut s = screen(5, 5);
		draw_expect(&mut s, "\u{25b6}", 1);
		draw_expect(&mut s, "\u{fe0e}", 1);
		let mut s = screen(5, 5);
		draw_expect(&mut s, "\u{25b6}\u{fe0e}", 1);
		// The last two characters must be the base and the selector.
		let mut s = screen(5, 5);
		draw_expect(&mut s, "\u{25b6}", 1);
		draw_expect(&mut s, "\u{fe0f}", 2);
		draw_expect(&mut s, "\u{fe0e}", 2);
		let mut s = screen(5, 5);
		draw_expect(&mut s, "\u{1f610}", 2);
		draw_expect(&mut s, "\u{fe0e}", 1);
		draw_expect(&mut s, "\u{fe0f}", 1);
	}

	#[test]
	fn thai_and_lao_am_widen_the_cell() {
		// SARA AM joins its consonant's cluster and takes a column of its own,
		// as the program printing it counts, so what follows stays in step.
		let mut s = screen(20, 5);
		let text = "คำ น้ำ ทำ|";
		draw_expect(&mut s, text, 9);
		assert_eq!(line(&s, 0), text);
		assert_eq!(s.grid[0].cell(0).width(), Width::Wide);
		assert_eq!(s.grid[0].cell(1).width(), Width::Spacer);
		// Lao AM, and an AM arriving after its base was drawn.
		let mut s = screen(20, 5);
		draw_expect(&mut s, "ຄຳ", 2);
		draw_expect(&mut s, "ຄ", 3);
		draw_expect(&mut s, "ຳ", 4);
		// Only a one-column cell widens, and only once.
		let mut s = screen(20, 5);
		draw_expect(&mut s, "\u{4e00}ำ", 2);
		draw_expect(&mut s, "คำำ", 4);
		// With no cell before it, AM takes a cell of its own.
		let mut s = screen(20, 5);
		draw_expect(&mut s, "ำ", 1);
		// A cell widened in the last column moves to the next row.
		let mut s = screen(3, 5);
		s.feed("abคำ".as_bytes());
		assert_eq!(line(&s, 0), "ab");
		assert_eq!(line(&s, 1), "คำ");
		assert_eq!((cy(&s), cx(&s)), (1, 2));
	}

	#[test]
	fn variation_selectors_round_trip_and_report_widths() {
		let mut s = screen(8, 5);
		s.feed("abc\u{1f44d}\u{fe0e}d".as_bytes());
		assert_eq!(line(&s, 0), "abc\u{1f44d}\u{fe0e}d");
		let mut s = screen(8, 5);
		s.feed("\u{4e00}\u{4e00}\u{26ab}\u{fe0e}".as_bytes());
		let widths: Vec<u8> = (0..5)
			.map(|col| match block_at(&s, 0, col) {
				Some(block) => block.cells_wide(),
				None => match s.grid[0].cell(col).width() {
					Width::Wide | Width::Spacer => 2,
					Width::Narrow => 1,
				},
			})
			.collect();
		assert_eq!(widths, [2, 2, 2, 2, 1]);
	}

	#[test]
	fn widened_emoji_wraps_to_the_next_row() {
		let mut s = screen(3, 5);
		let q = "*\u{fe0f}";
		s.feed(q.repeat(4).as_bytes());
		assert_eq!(line(&s, 0), q);
		assert_eq!(line(&s, 1), q);
	}

	#[test]
	fn writing_on_the_trailer_of_a_wide_character() {
		fn check(text: &str, x: usize, expected: &str) {
			let mut s = screen(5, 5);
			s.feed("😸".as_bytes());
			assert_eq!(cx(&s), 2);
			goto(&mut s, 0, 1);
			s.feed(text.as_bytes());
			assert_eq!(cx(&s), x, "after drawing {text:?}");
			assert_eq!(line(&s, 0), expected);
		}
		check("a", 2, " a");
		check("😸", 3, " 😸");
		check("\u{304}", 1, "😸\u{304}");
		check("\r", 0, "😸");
	}

	#[test]
	fn wide_character_over_a_wide_one_keeps_its_right_neighbor() {
		let mut s = screen(10, 3);
		s.feed("\x1b[2J\x1b[1;1H好好好\x1b[1;3H好\n".as_bytes());
		assert_eq!(line(&s, 0), "好好好");
		assert_eq!(s.grid[0].cells()[4].width(), Width::Wide);
		assert_eq!(s.grid[0].cells()[5].width(), Width::Spacer);
	}

	#[test]
	fn soft_hyphen_attaches_and_does_not_advance() {
		let mut s = screen(5, 5);
		s.feed("a\u{ad}b".as_bytes());
		assert_eq!(cx(&s), 2);
		assert_eq!(line(&s, 0), "a\u{ad}b");
	}

	#[test]
	fn charsets_designate_and_shift() {
		// SO selects G1, SI selects G0 again.
		let mut s = screen(5, 5);
		s.feed(b"\x1b)0\x0e/_");
		assert_eq!(line(&s, 0), "/\u{a0}");
		let mut s = screen(5, 5);
		s.feed(b"\x1b(0/_");
		assert_eq!(line(&s, 0), "/\u{a0}");
		let mut s = screen(5, 5);
		s.feed(b"\x1b(0qq\x1b(Bq");
		assert_eq!(line(&s, 0), "──q");
		// Both G0 and G1 are the line-drawing set: 'q' is '─' with G0 active,
		// with G1 shifted in (SO) and again after SI.
		let mut s = screen(5, 5);
		s.feed(b"\x1b(0\x1b)0q\x0eq\x0fq");
		assert_eq!(line(&s, 0), "───");
		// An unknown designation leaves the other set in place (only 'B', '0',
		// 'A', 'U' and 'V' have a table), so G1 stays ASCII here.
		let mut s = screen(5, 5);
		s.feed(b"\x1b(0\x1b)qq\x0eq");
		assert_eq!(line(&s, 0), "─q");
		// Every character the VT100 table redefines: the arrow entries, `0` as
		// a solid block, `` ` `` and the letters, `{ | } ~`; `^` is *not* in
		// the table.
		let mut s = screen(20, 5);
		s.feed(b"\x1b(0+,-.0^_`abc{|}~");
		assert_eq!(line(&s, 0), "→←↑↓█^\u{a0}◆▒␉␌π≠£·");
		// United Kingdom: `#` is a pound sign.
		let mut s = screen(5, 5);
		s.feed(b"\x1b(A#!");
		assert_eq!(line(&s, 0), "£!");
		// Code page 437: the translation table is indexed by code point.
		let mut s = screen(5, 5);
		s.feed(b"\x1b(U!\x7f");
		assert_eq!(line(&s, 0), "!");
		let mut s = screen(5, 5);
		s.feed("\x1b(U\u{e9}".as_bytes());
		assert_eq!(line(&s, 0), "Θ");
		// The VAX 42 map replaces a few letters with Cyrillic ones.
		let mut s = screen(5, 5);
		s.feed(b"\x1b(V!>");
		assert_eq!(line(&s, 0), "ле");
		// An unknown designation selects plain ASCII.
		let mut s = screen(5, 5);
		s.feed(b"\x1b(Zq");
		assert_eq!(line(&s, 0), "q");
	}

	#[test]
	fn osc66_places_a_one_row_block() {
		let mut s = screen(6, 6);
		block_cmd(&mut s, "a", 0, 1, 0, 0, 0, 0);
		let cell = &s.grid[0].cell(0);
		let block = cell.multicell().expect("a block");
		assert_eq!((block.width(), block.scale(), block.x(), block.y()), (1, 1, 0, 0));
		assert!(block.natural_width());
		assert_eq!((cell.ch(), s.grid[0].extra(0)), ('a', None));
		assert_eq!((cx(&s), cy(&s)), (1, 0));
		assert!(s.grid[0].cells()[1].multicell().is_none());
		assert!(s.grid[1].cells()[0].multicell().is_none());
		// An ordinary wide character next to it leaves the block alone.
		s.feed("庄".as_bytes());
		assert!(block_at(&s, 0, 0).is_some());
		assert_eq!((cx(&s), cy(&s)), (3, 0));
	}

	#[test]
	fn osc66_block_geometry() {
		let mut s = screen(6, 6);
		block_cmd(&mut s, "a", 2, 2, 3, 0, 0, 0);
		// A 2×2 block is four columns wide and two rows tall.
		assert_eq!((cx(&s), cy(&s)), (4, 0));
		for col in 0..4 {
			let block = block_at(&s, 0, col).expect("block cell");
			let (width, scale, x, y, subscale, natural) = (
				block.width(),
				block.scale(),
				block.x(),
				block.y(),
				block.subscale(),
				block.natural_width(),
			);
			assert_eq!((width, scale, x, y, subscale, natural), (2, 2, col as u8, 0, (3, 0), false));
		}
		for col in 0..4 {
			let block = block_at(&s, 1, col).expect("block cell");
			assert_eq!((block.x(), block.y()), (col as u8, 1));
		}
		// The text lives in the top-left cell only.
		assert_eq!(s.grid[0].cells()[0].ch(), 'a');
		assert_eq!(s.grid[1].cells()[0].ch(), '\0');
		assert_eq!(count_blocks(&s), 8);
	}

	#[test]
	fn osc66_variable_width_splits_into_clusters() {
		let mut s = screen(6, 6);
		block_cmd(&mut s, "aüa", 0, 2, 0, 0, 0, 0);
		assert_eq!((cx(&s), cy(&s)), (6, 0));
		for col in [0, 2, 4] {
			assert!(block_at(&s, 0, col).is_some(), "a cluster starts at column {col}");
			assert!(block_at(&s, 0, col + 1).is_some());
		}
		// Each cluster of a multi-codepoint text becomes its own block.
		let mut s = screen(24, 6);
		block_cmd(&mut s, "ab", 0, 1, 0, 0, 0, 0);
		assert_eq!((s.grid[0].cells()[0].ch(), s.grid[0].cells()[1].ch()), ('a', 'b'));
		assert!(
			s.grid[0].cells()[0]
				.multicell()
				.is_some_and(Multicell::is_origin)
		);
		assert!(
			s.grid[0].cells()[1]
				.multicell()
				.is_some_and(Multicell::is_origin)
		);
		let mut s = screen(24, 6);
		let flag = "\u{1f1ee}\u{1f1f3}CD";
		block_cmd(&mut s, flag, 0, 1, 0, 0, 0, 0);
		// The flag takes two columns, 'C' and 'D' one each.
		assert_eq!((cx(&s), cy(&s)), (4, 0));
		assert_eq!(s.grid[0].cells()[0].ch(), '\u{1f1ee}');
		assert_eq!(s.grid[0].extra(0), Some("\u{1f1f3}"));
		assert_eq!(block_at(&s, 0, 0).map(Multicell::cells_wide), Some(2));
		assert_eq!(s.grid[0].cells()[2].ch(), 'C');
		assert_eq!(block_at(&s, 0, 2).map(Multicell::cells_wide), Some(1));
		assert_eq!(s.grid[0].cells()[3].ch(), 'D');
		// Zero-width characters stay inside their cluster.
		for preserved in ['\u{ad}', '\u{200b}', '\u{2060}'] {
			let mut s = screen(6, 6);
			let text = format!("|{preserved}|");
			block_cmd(&mut s, &text, 0, 2, 0, 0, 0, 0);
			assert_eq!((cx(&s), cy(&s)), (4, 0));
			assert_eq!(line(&s, 0), text);
		}
	}

	#[test]
	fn osc66_scale_seven_fills_the_screen() {
		let mut s = screen(49, 7);
		block_cmd(&mut s, "a", 7, 7, 0, 0, 0, 0);
		assert_eq!(count_blocks(&s), 49 * 7);
		assert_eq!((cx(&s), cy(&s)), (49, 0));
	}

	#[test]
	fn osc66_wraps_when_the_block_does_not_fit() {
		let mut s = screen(6, 6);
		s.feed(b"xxxxx");
		block_cmd(&mut s, "a", 0, 2, 0, 0, 0, 0);
		assert!(s.grid[0].wrapped, "the row the cursor was on is continued");
		assert!(s.grid[0].cells()[5].multicell().is_none());
		assert_eq!(block_at(&s, 1, 0).map(Multicell::cells_wide), Some(2));
		assert_eq!((cx(&s), cy(&s)), (2, 1));
		// A run of text written after the block stops before its rows: the
		// block still covers columns 0 and 1 of row 2, so the wrapped text
		// steps past it and lands on columns 2 and 3 (kitty's rule for text
		// overwriting a row after a block's first).
		s.feed(&b"x".repeat(6));
		assert!(block_at(&s, 1, 0).is_some());
		assert!(block_at(&s, 1, 1).is_some());
		assert!(block_at(&s, 2, 0).is_some());
		assert_eq!((s.grid[2].cells()[2].ch(), s.grid[2].cells()[3].ch()), ('x', 'x'));
		assert_eq!(s.grid[2].cells()[1].ch(), '\0');
		assert!(!s.grid[2].wrapped);
	}

	#[test]
	fn osc66_combining_char_joins_the_blocks_first_row_only() {
		// (row, column, whether the mark joins the block's text).
		for (row, col, joins) in
			[(0, 1, true), (0, 2, true), (1, 0, false), (1, 1, false), (1, 2, false)]
		{
			let mut s = screen(6, 6);
			block_cmd(&mut s, "a", 0, 2, 0, 0, 0, 0);
			goto(&mut s, row, col);
			let at = (cx(&s), cy(&s));
			s.feed("\u{301}".as_bytes());
			assert_eq!((cx(&s), cy(&s)), at, "the mark does not move the cursor");
			assert_eq!(s.grid[0].cells()[0].ch(), 'a');
			assert_eq!(
				s.grid[0].extra(0),
				if joins { Some("\u{301}") } else { None },
				"block text with the cursor at ({row},{col})"
			);
		}
	}

	#[test]
	fn osc66_cursor_inside_a_block_steps_past_it() {
		// A 4×2 block, the cursor on the block's second row.
		let mut s = screen(6, 6);
		block_cmd(&mut s, "a", 2, 2, 3, 4, 0, 0);
		goto(&mut s, 1, 1);
		s.feed(b"b");
		assert_eq!(count_blocks(&s), 8, "the block survives");
		assert_eq!((cx(&s), cy(&s)), (5, 1));
		assert_eq!(s.grid[1].cells()[4].ch(), 'b');
		// A 4×4 block at (1,1): a 2×2 block placed inside it destroys it.
		fn big_a(x: usize, y: usize, spaces: bool, skip: bool) {
			let mut s = screen(6, 6);
			goto(&mut s, 1, 1);
			block_cmd(&mut s, "a", 0, 4, 0, 0, 0, 0);
			assert_eq!(block_at(&s, 1, 1).map(|b| (b.scale(), b.width())), Some((4, 1)));
			goto(&mut s, y, x);
			block_cmd(&mut s, "b", 0, 2, 0, 0, 0, 0);
			if skip {
				// The cursor was stepped past the block row by row until the
				// block fitted, which wrapped it to the last row and scrolled
				// the screen one line up: the cursor ends two columns into row
				// 4. kitty keeps a block whose rows all move together, so all
				// 20 cells survive; that requires the scroll code in
				// `screen.rs` to clear only the blocks touching the rows that
				// leave the region or are blanked (see
				// `clear_multicells_intersecting`), otherwise the 4×4 block is
				// dropped and the count is 4.
				assert_eq!(count_blocks(&s), 20);
				assert_eq!((cx(&s), cy(&s)), (2, 4));
				assert!(line(&s, 0).contains('a'));
				return;
			}
			assert_eq!(count_blocks(&s), 4, "the 4×4 block is gone ({x},{y})");
			assert_eq!((cx(&s), cy(&s)), (x + 2, y));
			for (offset, cell) in s.grid[4].cells()[1..5].iter().enumerate() {
				let col = offset + 1;
				assert_eq!(
					cell.ch(),
					if spaces { ' ' } else { '\0' },
					"cleared cell ({col},4) for ({x},{y})"
				);
			}
		}
		big_a(0, 0, false, false);
		big_a(1, 0, false, false);
		big_a(2, 0, true, false);
		big_a(1, 1, false, false);
		big_a(2, 1, true, false);
		big_a(2, 2, false, true);
		big_a(5, 1, false, true);
	}

	#[test]
	fn a_block_filling_the_last_row_makes_way_below_the_scroll_region() {
		// The block's second row fills the last row, and with the scroll region
		// above it there is no row to go on to.
		let blocked = |autowrap: &str| {
			let mut s = screen(14, 4);
			s.feed(autowrap.as_bytes());
			goto(&mut s, 2, 0);
			block_cmd(&mut s, "a", 7, 2, 0, 0, 0, 0);
			assert_eq!(count_blocks(&s), 28);
			s.feed(b"\x1b[1;2r");
			s
		};
		for autowrap in ["\x1b[?7h", "\x1b[?7l"] {
			for (text, col, end) in [("x", 0, 1), ("中", 0, 2), ("x", 13, 1), ("中", 13, 2)] {
				let mut s = blocked(autowrap);
				goto(&mut s, 3, col);
				s.feed(text.as_bytes());
				assert_eq!(line(&s, 3).trim_end(), text);
				assert_eq!((cx(&s), cy(&s)), (end, 3));
				assert_eq!(count_blocks(&s), 0, "the block is gone whole");
			}
		}
		// A character of the row that widens stays where it is.
		let mut s = screen(15, 4);
		goto(&mut s, 2, 1);
		block_cmd(&mut s, "a", 7, 2, 0, 0, 0, 0);
		s.feed(b"\x1b[1;2r");
		goto(&mut s, 3, 0);
		s.feed("\u{25b6}\u{fe0f}".as_bytes());
		assert_eq!(line(&s, 3).trim_end(), "\u{25b6}\u{fe0f}");
		assert_eq!(s.grid[3].cells()[0].width(), Width::Wide);
		assert_eq!((cx(&s), cy(&s)), (2, 3));
	}

	#[test]
	fn a_block_below_the_scroll_region_scrolls_nothing() {
		for (row, origin) in [(2, 2), (3, 2)] {
			let mut s = screen(6, 4);
			s.feed(b"one\r\ntwo\x1b[1;2r");
			goto(&mut s, row, 1);
			block_cmd(&mut s, "a", 0, 2, 0, 0, 0, 0);
			assert_eq!((line(&s, 0), line(&s, 1)), ("one".into(), "two".into()));
			assert!(block_at(&s, origin, 1).is_some_and(Multicell::is_origin));
			assert_eq!(count_blocks(&s), 4);
			assert_eq!((cx(&s), cy(&s)), (3, origin));
		}
	}

	#[test]
	fn a_character_widening_as_its_row_scrolls_away_moves_to_the_next() {
		let mut s = screen(3, 2);
		s.feed("\r\nab\u{25b6}\u{fe0f}".as_bytes());
		assert_eq!((line(&s, 0), line(&s, 1)), ("ab".into(), "\u{25b6}\u{fe0f}".into()));
		// With nowhere to wrap to, it moves back a column.
		let mut s = screen(3, 2);
		s.feed("\x1b[?7lab\u{25b6}\u{fe0f}".as_bytes());
		assert_eq!(line(&s, 0), "a\u{25b6}\u{fe0f}");
		assert_eq!(s.grid[0].cells()[1].width(), Width::Wide);
		assert_eq!(s.grid[0].cells()[2].width(), Width::Spacer);
	}

	#[test]
	fn vs15_halves_a_two_column_block() {
		// A `w=2:s=2` emoji block: four columns wide, two rows tall.
		let mut s = screen(8, 8);
		block_cmd(&mut s, "\u{1f600}", 2, 2, 0, 0, 0, 0);
		assert_eq!(count_blocks(&s), 8);
		assert_eq!(
			block_at(&s, 0, 0).map(|b| (b.width(), b.scale(), b.cells_wide())),
			Some((2, 2, 4))
		);
		assert_eq!((cx(&s), cy(&s)), (4, 0));
		s.feed("\u{fe0e}".as_bytes());
		// The block is halved: still two rows, but one column per scale.
		assert_eq!((cx(&s), cy(&s)), (2, 0));
		assert_eq!(count_blocks(&s), 4);
		let origin = block_at(&s, 0, 0).expect("the block survived");
		assert_eq!(
			(origin.width(), origin.scale(), origin.cells_wide(), origin.cells_high()),
			(1, 2, 2, 2)
		);
		assert!(origin.is_origin());
		assert_eq!(block_at(&s, 0, 1).map(|b| (b.x(), b.y())), Some((1, 0)));
		assert_eq!(block_at(&s, 1, 0).map(|b| (b.x(), b.y())), Some((0, 1)));
		assert_eq!(block_at(&s, 1, 1).map(|b| (b.x(), b.y())), Some((1, 1)));
		// The right half is cleared on both rows.
		for row in 0..2 {
			for col in 2..4 {
				assert!(block_at(&s, row, col).is_none(), "cleared at ({row},{col})");
				assert_eq!(s.grid[row].cells()[col].ch(), '\0');
			}
		}
		// The text, with the selector, stays in the top-left cell.
		assert_eq!(s.grid[0].cells()[0].ch(), '\u{1f600}');
		assert_eq!(s.grid[0].extra(0), Some("\u{fe0e}"));
		assert_eq!(line(&s, 0), "\u{1f600}\u{fe0e}");
	}

	#[test]
	fn vs15_halves_a_one_row_block() {
		let mut s = screen(8, 4);
		block_cmd(&mut s, "\u{1f600}", 2, 1, 0, 0, 0, 0);
		assert_eq!(
			(block_at(&s, 0, 0).map(|b| (b.width(), b.cells_wide())), (cx(&s), cy(&s))),
			(Some((2, 2)), (2, 0))
		);
		s.feed("\u{fe0e}".as_bytes());
		assert_eq!((cx(&s), cy(&s)), (1, 0));
		assert_eq!(
			block_at(&s, 0, 0).map(|b| (b.width(), b.scale(), b.cells_wide())),
			Some((1, 1, 1))
		);
		assert!(block_at(&s, 0, 1).is_none());
		assert_eq!(s.grid[0].cells()[1].ch(), '\0');
		assert_eq!(count_blocks(&s), 1);
	}

	#[test]
	fn vs15_leaves_a_block_whose_base_is_not_an_emoji_base() {
		let mut s = screen(8, 4);
		block_cmd(&mut s, "ab", 2, 1, 0, 0, 0, 0);
		s.feed("\u{fe0e}".as_bytes());
		// The selector joins the block's text, but the width is unchanged.
		assert_eq!(block_at(&s, 0, 0).map(|b| (b.width(), b.cells_wide())), Some((2, 2)));
		assert_eq!(s.grid[0].extra(0), Some("b\u{fe0e}"));
		assert_eq!((cx(&s), cy(&s)), (2, 0));
		assert_eq!(count_blocks(&s), 2);
	}

	#[test]
	fn vs16_does_not_widen_an_existing_block() {
		let mut s = screen(8, 4);
		block_cmd(&mut s, "\u{25b6}", 2, 1, 0, 0, 0, 0);
		s.feed("\u{fe0f}".as_bytes());
		// VS16 does nothing on a multicell cell.
		assert_eq!(block_at(&s, 0, 0).map(|b| (b.width(), b.cells_wide())), Some((2, 2)));
		assert_eq!(s.grid[0].extra(0), Some("\u{fe0f}"));
		assert_eq!((cx(&s), cy(&s)), (2, 0));
		assert_eq!(count_blocks(&s), 2);
	}

	#[test]
	fn vs15_inside_an_osc66_payload_gives_a_one_column_block() {
		// The cluster is measured with the variation selector in it: `😀︎` is
		// one column wide, so a scale-2 block is two cells wide and two tall.
		let mut s = screen(8, 8);
		block_cmd(&mut s, "\u{1f600}\u{fe0e}", 0, 2, 0, 0, 0, 0);
		assert_eq!((cx(&s), cy(&s)), (2, 0));
		assert_eq!(count_blocks(&s), 4);
		let origin = block_at(&s, 0, 0).expect("a block");
		assert_eq!(
			(origin.width(), origin.scale(), origin.cells_wide(), origin.natural_width()),
			(1, 2, 2, true)
		);
		assert_eq!(block_at(&s, 0, 1).map(|b| (b.x(), b.y())), Some((1, 0)));
		assert_eq!(block_at(&s, 1, 0).map(|b| (b.x(), b.y())), Some((0, 1)));
		assert_eq!(s.grid[0].cells()[0].ch(), '\u{1f600}');
		assert_eq!(s.grid[0].extra(0), Some("\u{fe0e}"));
	}

	#[test]
	fn halving_a_block_at_the_row_end_keeps_the_cursor_in_range() {
		let mut s = screen(4, 4);
		s.feed(b"ab");
		block_cmd(&mut s, "\u{1f600}", 2, 1, 0, 0, 0, 0);
		// The block ends at the row's end, so the cursor sits one past it.
		assert_eq!((cx(&s), cy(&s)), (4, 0));
		s.feed("\u{fe0e}".as_bytes());
		assert_eq!((cx(&s), cy(&s)), (3, 0));
		assert_eq!(block_at(&s, 0, 2).map(|b| (b.width(), b.cells_wide())), Some((1, 1)));
		assert!(block_at(&s, 0, 3).is_none());
		assert_eq!(s.grid[0].cells()[3].ch(), '\0');
		assert_eq!(line(&s, 0), "ab\u{1f600}\u{fe0e}");
	}

	#[test]
	fn osc66_malformed_commands_are_ignored() {
		for command in [
			"\x1b]66;s=;hi\x07",
			"\x1b]66;x=1;hi\x07",
			"\x1b]66;s=2;\x07",
			"\x1b]66;s=2\x07",
			"\x1b]66;s=2:9;hi\x07",
			"\x1b]66;;\x07",
			"\x1b]66;z=1;hi\x07",
		] {
			let mut s = screen(6, 4);
			s.feed(command.as_bytes());
			assert_eq!(count_blocks(&s), 0, "ignored: {command:?}");
			assert_eq!(s.grid[0].cells()[0].ch(), '\0', "ignored: {command:?}");
		}
		// A well-formed command with an empty metadata block works.
		let mut s = screen(6, 4);
		s.feed(b"\x1b]66;;hi\x07");
		assert_eq!(count_blocks(&s), 2);
		assert_eq!(s.grid[0].cells()[0].ch(), 'h');
	}

	#[test]
	fn osc66_oversized_width_is_discarded() {
		let mut s = screen(6, 6);
		block_cmd(&mut s, "abc", 7, 1, 0, 0, 0, 0);
		assert_eq!(count_blocks(&s), 0);
	}

	#[test]
	fn runs_expose_blocks() {
		let mut s = screen(8, 2);
		s.feed(b"a");
		block_cmd(&mut s, "b", 1, 1, 0, 0, 0, 0);
		s.feed(b"c");
		let runs = s.runs(0);
		let summary: Vec<(&str, u16, Option<Multicell>)> = runs
			.iter()
			.map(|run| (run.text.as_str(), run.cols, run.multicell))
			.collect();
		assert_eq!(summary.len(), 3);
		assert_eq!((summary[0].0, summary[0].1, summary[0].2), ("a", 1, None));
		assert_eq!((summary[1].0, summary[1].1), ("b", 1));
		assert_eq!(summary[1].2.map(Multicell::cells_wide), Some(1));
		assert_eq!((summary[2].0, summary[2].1, summary[2].2), ("c", 1, None));
		// A block wider than one cell is one run covering its columns, and a
		// multi-row block reports nothing on its later rows.
		let mut s = screen(8, 4);
		s.feed("中".as_bytes());
		block_cmd(&mut s, "XY", 2, 1, 0, 0, 0, 0);
		let runs = s.runs(0);
		let summary: Vec<(&str, u16)> = runs
			.iter()
			.map(|run| (run.text.as_str(), run.cols))
			.collect();
		assert_eq!(summary, [("中", 2), ("XY", 2)]);
		let mut s = screen(8, 4);
		block_cmd(&mut s, "X", 0, 2, 0, 0, 0, 0);
		assert!(s.runs(1).is_empty());
	}

	/// A screen whose text takes the per-character path only: once OSC 66
	/// was seen (here with no text, which changes nothing else) the batched
	/// paths for simple characters leave every cell to it.
	fn scalar_screen(cols: u16, rows: u16) -> Screen {
		let mut s = screen(cols, rows);
		s.feed(b"\x1b]66;w=1;\x07");
		assert!(s.scroll.blocks);
		s
	}

	/// Feeds `chunks` to a screen and to [`scalar_screen`] and checks that
	/// they agree on every row, the scrollback, the cursor and what REP
	/// repeats.
	fn assert_same_as_scalar(cols: u16, rows: u16, chunks: &[&[u8]]) {
		let mut fast = screen(cols, rows);
		let mut slow = scalar_screen(cols, rows);
		for chunk in chunks {
			fast.feed(chunk);
			slow.feed(chunk);
			let what = String::from_utf8_lossy(chunk);
			for row in 0..usize::from(rows) {
				assert!(fast.grid[row].blank_bounds_hold(), "row {row} after {what:?}");
				assert_eq!(fast.grid[row], slow.grid[row], "row {row} after {what:?}");
			}
			assert_eq!(
				(fast.cursor.row, fast.cursor.col, fast.cursor.wrap_pending, fast.vt.last_char),
				(slow.cursor.row, slow.cursor.col, slow.cursor.wrap_pending, slow.vt.last_char),
				"cursor after {what:?}"
			);
		}
		assert_eq!(fast.scroll.history.len(), slow.scroll.history.len());
		for i in 0..fast.scroll.history.len() {
			assert_eq!(fast.scroll.history.get(i), slow.scroll.history.get(i), "history line {i}");
		}
	}

	#[test]
	fn simple_runs_print_like_the_scalar_path() {
		// Wide characters meeting the row's end, with and without room.
		assert_same_as_scalar(5, 3, &["ab中文字xy中中中".as_bytes()]);
		assert_same_as_scalar(6, 3, &["中文字中文字中".as_bytes()]);
		assert_same_as_scalar(1, 3, &["中a中".as_bytes()]);
		// Combining marks, variation selectors, ZWJ sequences, regional
		// indicators, Hangul jamo and prepend characters between simple
		// characters, and at a wrap.
		assert_same_as_scalar(7, 4, &["e\u{301}中\u{301}x❤\u{fe0f}y🙂\u{fe0e}z👩\u{200d}👩\\
		                               u{200d}👧q🇩🇪🇫r\u{1100}\u{1161}\u{11a8}가\u{600}a"
			.as_bytes()]);
		assert_same_as_scalar(4, 3, &["abc\u{301}d\u{301}中\u{301}".as_bytes()]);
		// Simple characters after a base and its marks start cells of their
		// own, except a consonant a virama joins to the cluster before it
		// (UAX #29 GB9c), with marks between them or not.
		assert_same_as_scalar(5, 3, &["a\u{300}\u{301}\u{302}b\u{303}\u{304}中\u{305}c".as_bytes()]);
		assert_same_as_scalar(6, 3, &["क्षa\u{915}\u{301}\u{94d}\u{937}b\u{94d}\u{915}".as_bytes()]);
		// Runs of marks: with nothing before them, after a wide character, at
		// a pending wrap, across a joiner and past kitty's cluster cap.
		let capped = format!("a{}b", "\u{301}".repeat(30));
		assert_same_as_scalar(4, 3, &[
			"\u{301}\u{302}x".as_bytes(),
			"中\u{300}\u{301}y\u{302}".as_bytes(),
			"\u{303}".as_bytes(),
			"👩\u{200d}\u{301}👩q".as_bytes(),
			capped.as_bytes(),
		]);
		// Overwriting wide characters with narrow ones and the reverse, off
		// the cell boundaries.
		assert_same_as_scalar(8, 3, &[
			"中文字中".as_bytes(),
			b"\x1b[1;2H",
			"ab中cd".as_bytes(),
			b"\x1b[1;1H",
			"x中".as_bytes(),
			b"\x1b[2;1Habcdefgh\x1b[2;2H",
			"中文".as_bytes(),
		]);
		// No autowrap, insert mode and a line-drawing character set take
		// the scalar path, as does REP after a batch.
		assert_same_as_scalar(4, 2, &[b"\x1b[?7l", "中文字中ab".as_bytes(), b"\x1b[?7h"]);
		assert_same_as_scalar(6, 2, &[b"abcdef", b"\x1b[1;1H\x1b[4h", "中x".as_bytes()]);
		assert_same_as_scalar(6, 2, &[
			b"\x1b(0",
			"qx中".as_bytes(),
			b"\x1b(B",
			"é中\x1b[3b".as_bytes(),
		]);
		// Styles and links between runs.
		assert_same_as_scalar(6, 2, &[
			"中\x1b[31mé\x1b]8;;http://x\x1b\\字\x1b]8;;\x1b\\\x1b[mz".as_bytes()
		]);
		// Runs of three-byte characters long enough to be written many at a
		// time into blank rows: from even and odd columns, across row ends,
		// with kana outside the ideographs, narrow characters and a mark
		// among them, and over rows written before.
		let ideographs =
			"旦海司有幼雞讀松鼻種比門真目怪少：扒裝虎怕您跑綠蝶黃，位香法士錯乙音".repeat(3);
		let mixed =
			"ひらがなカタカナ가나다라마바사아자차카타파하거너더러머버서어…—中\u{302a}字".repeat(3);
		assert_same_as_scalar(80, 4, &[
			ideographs.as_bytes(),
			format!("x{ideographs}").as_bytes(),
			mixed.as_bytes(),
			b"\x1b[H",
			ideographs.as_bytes(),
		]);
	}

	#[test]
	fn marked_rows_match_scalar_at_every_byte_split() {
		// Overwrite and compact live spans, wrap a wide marked cell, then
		// exercise the segmentation state left for GB11, GB9c, RI and VS.
		let before = "a\u{301}b\u{300}c\u{302}d\u{303}e\u{304}f\u{306}g\u{307}\r\x1b[31m\x1b]8;;https://x\x1b\\";
		let marked = concat!(
			"é\u{34f}中\u{20dd}\u{301}👩\u{303}\u{200d}👧",
			"क\u{302}\u{94d}ष🇩🇪❤\u{fe0f}🙂\u{fe0e}x\u{36f}",
		);
		let after = "\u{1dc1}\x1b[2b\x1b]8;;\x1b\\\rZ\u{300}Ω\u{301}";
		for cut in 0..=marked.len() {
			let (head, tail) = marked.as_bytes().split_at(cut);
			assert_same_as_scalar(7, 2, &[before.as_bytes(), head, tail, after.as_bytes()]);
		}

		// Store the maximum-sized prefix; the discarded joiner must still
		// participate in segmentation in the same print call.
		let full = format!("áb̀👩{}\u{200d}👧x\u{303}", "\u{301}".repeat(MAX_CLUSTER_CHARS - 1));
		for cut in 0..=full.len() {
			let (head, tail) = full.as_bytes().split_at(cut);
			assert_same_as_scalar(4, 2, &[head, tail, b"\x1b[2b"]);
		}
	}

	#[test]
	fn simple_runs_survive_any_chunking() {
		// Random text over every kind of character the text path tells apart,
		// with controls, invalid UTF-8, cursor moves, erases and REP, cut into
		// chunks at random bytes so UTF-8 sequences straddle them.
		const PIECES: [&str; 32] = [
			"a",
			"Q ",
			"é",
			"ж",
			"中",
			"字",
			"가",
			"क",
			"🙂",
			"\u{e000}",
			"\u{50000}",
			"\u{301}",
			"\u{200d}",
			"\u{fe0f}",
			"\u{fe0e}",
			"\u{1f1e9}",
			"\u{1100}",
			"\u{1161}",
			"\u{600}",
			"\u{85}",
			"\u{ad}",
			"\u{94d}",
			"\r\n",
			"\x1b[31m",
			"\x1b[H",
			"\x1b[2;5H",
			"\x1b[3@",
			"\x1b[2K",
			"\x1b[K",
			"\x1b[2X",
			"\x1b[3b",
			"\x1b[300b",
		];
		let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
		let mut next = |bound: usize| {
			seed ^= seed << 13;
			seed ^= seed >> 7;
			seed ^= seed << 17;
			(seed % bound as u64) as usize
		};
		for round in 0..60 {
			let mut bytes = Vec::new();
			for _ in 0..400 {
				match next(40) {
					0 => bytes.push(0x80 | next(0x40) as u8),
					1 => bytes.push(0xe4),
					n => bytes.extend_from_slice(PIECES[n % PIECES.len()].as_bytes()),
				}
			}
			let mut chunks = Vec::new();
			let mut rest = &bytes[..];
			while !rest.is_empty() {
				let (chunk, tail) = rest.split_at(next(64).min(rest.len()).max(1));
				chunks.push(chunk);
				rest = tail;
			}
			let cols = 3 + (round % 11) as u16;
			assert_same_as_scalar(cols, 4, &chunks);
		}
	}

	#[test]
	fn rows_scrolled_through_the_alternate_screen_read_like_fresh_ones() {
		// The alternate screen leaves the rows output scrolls out to be
		// blanked when next read or written (`Line::reset`); the main screen
		// takes freshly blanked ones. Both must read the same, cell by cell
		// after every piece (without blanking anything) and whole now and
		// then, whatever writes, moves and erases follow.
		const PIECES: [&str; 25] = [
			"abc",
			"Hello, world ",
			"中文字中文字中文字中文字中文字中文字中文字中文字中文字中文字中文字",
			"é",
			"\u{301}",
			"🙂",
			"\t",
			"\n",
			"\r\n",
			"\r",
			"\x1b[31m",
			"\x1b[42m",
			"\x1b[m",
			"\x1b[K",
			"\x1b[1K",
			"\x1b[2K",
			"\x1b[3X",
			"\x1b[2@",
			"\x1b[2P",
			"\x1b[5G",
			"\x1b[3A",
			"\x1b[2B",
			"\x1b[3b",
			"\x1b[J",
			"\x1b[4h\x1b[4l",
		];
		let mut seed = 0x2545_f491_4f6c_dd1d_u64;
		let mut next = |bound: usize| {
			seed ^= seed << 13;
			seed ^= seed >> 7;
			seed ^= seed << 17;
			(seed % bound as u64) as usize
		};
		for round in 0..40u16 {
			let (cols, rows) = (9 + round % 5 * 13, 4);
			let mut main = screen(cols, rows);
			let mut alt = screen(cols, rows);
			alt.feed(b"\x1b[?1049h");
			for step in 0..400 {
				let piece = PIECES[next(PIECES.len())].as_bytes();
				main.feed(piece);
				alt.feed(piece);
				/// What cell `col` reads as, its continuation text included.
				fn reads(line: &Line, col: usize) -> (char, Width, Pen, u32, Option<&str>) {
					let cell = line.cell(col);
					(cell.ch(), cell.width(), cell.pen(), cell.link(), line.extra(col))
				}
				for row in 0..usize::from(rows) {
					let (line, fresh) = (&alt.grid[row], &main.grid[row]);
					for col in 0..usize::from(cols) {
						assert_eq!(
							reads(line, col),
							reads(fresh, col),
							"round {round} step {step} row {row} col {col}"
						);
					}
				}
				if step % 50 != 49 {
					continue;
				}
				for row in 0..usize::from(rows) {
					let line = &alt.grid[row];
					let read: Vec<Cell> = (0..).map_while(|col| line.get_cell(col)).collect();
					assert_eq!(read, line.cells(), "round {round} step {step} row {row}");
					assert!(line.blank_bounds_hold(), "round {round} step {step} row {row}");
					assert_eq!(*line, main.grid[row], "round {round} step {step} row {row}");
				}
			}
		}
	}

	#[test]
	fn block_lines_read_like_the_kitty_tests() {
		let mut s = screen(6, 6);
		block_cmd(&mut s, "a", 2, 1, 0, 0, 0, 0);
		assert_eq!(block_line(&s, 0), "a_\0\0\0\0");
		// Erasing the block's top-left cell clears all of it.
		goto(&mut s, 0, 0);
		s.feed(b"\rx");
		assert_eq!(block_line(&s, 0), "x\0\0\0\0\0");
	}
}
