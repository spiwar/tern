//! Cursor motion, tab stops, scrolling, erasing and resets: the grid edits
//! escape sequences make.

use super::*;

impl Screen {
	/// An erased cell in the cursor's colors and attributes.
	pub(super) const fn blank(&self) -> Cell {
		Cell::erased(self.cursor.style)
	}

	/// A blank row of default cells: rows scrolled in, inserted or moved from
	/// the scrollback are plain.
	pub(super) fn default_line(&self) -> Line {
		Line::blank(self.cols, Color::Default)
	}

	/// A row erased in the cursor's colors (erase in display).
	pub(super) fn erased_line(&self) -> Line {
		Line::from_cells(vec![self.blank(); self.cols])
	}

	/// The cursor's column: one past the last column while a wrap is
	/// pending.
	pub(super) const fn cursor_x(&self) -> usize {
		self.cursor.col + if self.cursor.wrap_pending { 1 } else { 0 }
	}

	/// Whether the cursor is inside the scroll region.
	pub(super) const fn in_margins(&self) -> bool {
		self.vt.top <= self.cursor.row && self.cursor.row <= self.vt.bottom
	}

	/// Clamps the column to the grid and the row to the scroll region when
	/// the cursor is inside it and origin mode is on (or `force_margins`),
	/// and to the whole grid otherwise. A pending wrap cannot survive: the
	/// column is clamped to the last column.
	pub(super) fn ensure_bounds(&mut self, force_margins: bool, in_margins: bool) {
		let (top, bottom) = if in_margins && (force_margins || self.modes.origin) {
			(self.vt.top, self.vt.bottom)
		} else {
			(0, self.rows - 1)
		};
		self.cursor.col = self.cursor.col.min(self.cols - 1);
		self.cursor.row = self.cursor.row.clamp(top, bottom);
		self.cursor.wrap_pending = false;
	}

	/// CUP/HVP/VPA: 1-based and relative to the scroll region in origin mode.
	pub(super) fn cursor_position(&mut self, line: usize, column: usize) {
		let in_margins = self.in_margins();
		let mut line = line.max(1) - 1;
		let column = column.max(1) - 1;
		if self.modes.origin {
			line += self.vt.top;
			line = line.clamp(self.vt.top, self.vt.bottom);
		}
		self.cursor.row = line;
		self.cursor.col = column;
		self.ensure_bounds(false, in_margins);
	}

	/// VPA: moves to `line`, keeping the column.
	pub(super) fn cursor_to_line(&mut self, line: usize) {
		self.cursor_position(line, self.cursor_x() + 1);
	}

	/// CHA/HPA: moves to 1-based `column`.
	pub(super) fn cursor_to_column(&mut self, column: usize) {
		let x = column.max(1) - 1;
		if x != self.cursor_x() {
			self.cursor.col = x;
			self.cursor.wrap_pending = false;
			let in_margins = self.in_margins();
			self.ensure_bounds(false, in_margins);
		}
	}

	/// CUF: moves forward, clamping at the last column.
	pub(super) fn cursor_forward(&mut self, count: usize) {
		let count = count.max(1);
		let in_margins = self.in_margins();
		self.cursor.col = self.cursor_x() + count;
		self.cursor.wrap_pending = false;
		self.ensure_bounds(false, in_margins);
	}

	/// CUB and BS: moves back `count` columns. With `previous_line` (BS) the
	/// cursor moves to the last column of the previous row instead of stopping
	/// at column 0; CUB does not.
	pub(super) fn cursor_back(&mut self, count: usize, previous_line: bool) {
		let count = count.max(1);
		let in_margins = self.in_margins();
		let top = if in_margins && self.modes.origin {
			self.vt.top
		} else {
			0
		};
		let mut left = count;
		let mut x = self.cursor_x();
		let mut row = self.cursor.row;
		while left > 0 {
			if left <= x {
				x -= left;
				left = 0;
			} else if x > 0 {
				left -= x;
				x = 0;
			} else if row == top || !previous_line {
				left = 0;
			} else {
				left -= 1;
				row -= 1;
				x = self.cols - 1;
			}
		}
		self.cursor.row = row;
		self.cursor.col = x;
		self.cursor.wrap_pending = false;
	}

	/// CUU/CUD/CNL/CPL: moves `count` rows up or down, clamping at the scroll
	/// region when the cursor is inside it.
	pub(super) fn cursor_vertical(&mut self, count: usize, up: bool, carriage_return: bool) {
		let in_margins = self.in_margins();
		let count = count.max(1);
		self.cursor.row = if up {
			self.cursor.row.saturating_sub(count)
		} else {
			self.cursor.row.saturating_add(count)
		};
		if carriage_return {
			self.cursor.col = 0;
			self.cursor.wrap_pending = false;
		}
		self.ensure_bounds(true, in_margins);
	}

	/// Under autowrap, HT at a pending wrap continues the line on the next
	/// row. PTYs consume the HT there; output views still place its text.
	pub(super) fn control_tab(&mut self) {
		let output = self.config.output_tab_width.is_some();
		if self.cursor_x() >= self.cols {
			if self.modes.autowrap {
				self.grid[self.cursor.row].wrapped = true;
				self.linefeed();
				self.cursor.col = 0;
				if !output {
					return;
				}
			} else {
				self.cursor.col = self.cols - 1;
				self.cursor.wrap_pending = false;
				self.split_wide(self.cursor.row, self.cols - 1);
			}
		}
		self.tab(output);
	}

	/// Advances to the next stop (or the last column). Only a literal HT
	/// on an output view can give the traversed cells tab provenance.
	pub(super) fn tab(&mut self, literal_output: bool) {
		let x = self.cursor_x();
		let found = self
			.vt
			.tabs
			.get(x + 1..)
			.and_then(|tabs| {
				// SAFETY: `bool` is layout-identical to `u8` with values `0` / `1`.
				let raw = unsafe { std::slice::from_raw_parts(tabs.as_ptr().cast::<u8>(), tabs.len()) };
				memchr::memchr(1, raw)
			})
			.map_or(self.cols - 1, |at| x + 1 + at);
		if literal_output {
			// At the last column a blank HT still has one column to occupy.
			let end = found.max(x + 1);
			if self.grid[self.cursor.row].write_output_tab(x, end) {
				self.clear_selection_on_line(self.cursor.row);
				if found == x {
					self.cursor.wrap_pending = self.modes.autowrap;
					return;
				}
			}
		} else if found != x && x < self.cols && self.config.output_tab_width.is_none() {
			self.grid[self.cursor.row].space_out(x, found);
		}
		self.cursor.col = found;
		self.cursor.wrap_pending = false;
	}

	/// CBT: moves back `count` tab stops.
	pub(super) fn back_tab(&mut self, count: usize) {
		let mut left = count.max(1);
		while left > 0 && self.cursor_x() > 0 {
			left -= 1;
			let mut found = None;
			for col in (0..self.cursor_x()).rev() {
				if self.vt.tabs[col] {
					found = Some(col);
					break;
				}
			}
			self.cursor.col = found.unwrap_or(0);
			self.cursor.wrap_pending = false;
		}
	}

	/// HTS: sets a tab stop at the cursor column.
	pub(super) fn set_tab_stop(&mut self) {
		let x = self.cursor_x();
		if x < self.cols {
			self.vt.tabs[x] = true;
		}
	}

	/// TBC: `0` clears the stop at the cursor, `3` clears every stop.
	pub(super) fn clear_tab_stop(&mut self, how: u32) {
		match how {
			0 => {
				let x = self.cursor_x();
				if x < self.cols {
					self.vt.tabs[x] = false;
				}
			},
			3 => self.vt.tabs.fill(false),
			_ => {},
		}
	}

	/// DECST8C (`CSI ? 5 W`): every-8-columns stops again.
	pub(super) fn reset_tab_stops(&mut self) {
		self.vt.tabs = default_tabs(self.cols, None);
	}

	/// Scrolls rows `top..=bottom` up by `n`, blanking the bottom rows. With
	/// `add_to_history`, rows leaving the top of a main-screen region whose
	/// top margin is 0 enter the scrollback.
	pub(super) fn index_up(&mut self, top: usize, bottom: usize, n: usize, add_to_history: bool) {
		let n = n.min(bottom + 1 - top);
		if n == 0 {
			return;
		}
		self.clear_scrolled_multicells(top, bottom, n);
		self.reline_within(top, bottom);
		let add_to_history = add_to_history && top == 0 && !self.alt_screen();
		let end = self.scroll.pushed + bottom as u64 + 1;
		if !add_to_history {
			self
				.selection
				.scroll(self.scroll.pushed + top as u64..end, -(n as i64));
		} else if bottom + 1 < self.rows {
			// The history and the scrolling rows keep their absolute numbers.
			// Only the fixed rows below the margin acquire new ones.
			self.selection.scroll(end..u64::MAX, n as i64);
		}
		if top == 0 && bottom + 1 == self.grid.len() {
			self.grid.rotate_left(n);
		} else {
			self.grid.make_contiguous()[top..=bottom].rotate_left(n);
		}
		for row in bottom + 1 - n..=bottom {
			if add_to_history {
				// A row leaving for the scrollback gives its place to one
				// in a buffer the packer returned, blanked as far as it was
				// written.
				let blank = self
					.scroll
					.history
					.spare(self.cols)
					.unwrap_or_else(|| Line::blank(self.cols, Color::Default));
				let old = std::mem::replace(&mut self.grid[row], blank);
				self.push_history(old);
			} else {
				self.grid[row].reset(self.cols);
			}
		}
	}

	/// Scrolls rows `top..=bottom` down by `n`, blanking the top rows.
	pub(super) fn index_down(&mut self, top: usize, bottom: usize, n: usize) {
		let n = n.min(bottom + 1 - top);
		if n == 0 {
			return;
		}
		let start = self.scroll.pushed + top as u64;
		let end = self.scroll.pushed + bottom as u64 + 1;
		self.selection.scroll(start..end, n as i64);
		self.rotate_down(top, bottom, n);
	}

	/// Moves the grid cells after selection accounting, shared with scrollback
	/// restoration.
	pub(super) fn rotate_down(&mut self, top: usize, bottom: usize, n: usize) {
		self.clear_scrolled_multicells(top, bottom, n);
		self.reline_within(top, bottom);
		if top == 0 && bottom + 1 == self.grid.len() {
			self.grid.rotate_right(n);
		} else {
			self.grid.make_contiguous()[top..=bottom].rotate_right(n);
		}
		for row in top..top + n {
			self.grid[row] = self.default_line();
		}
	}

	/// Rows `top..=bottom` shift: the cursor's row takes another line when
	/// among them ([`Screen::line_generation`]).
	pub(super) const fn reline_within(&mut self, top: usize, bottom: usize) {
		if top <= self.cursor.row && self.cursor.row <= bottom {
			self.scroll.relined += 1;
		}
	}

	/// The `n` rows at each edge of a scrolling region lose their content
	/// (the wrapped-around rows are blanked and the rows leaving it either
	/// enter the scrollback or come back blank), so a block reaching into
	/// them must go whole; a block strictly inside the region survives, as
	/// in kitty.
	pub(super) fn clear_scrolled_multicells(&mut self, top: usize, bottom: usize, n: usize) {
		if !self.scroll.blocks {
			return;
		}
		self.clear_multicells_intersecting(top..(top + n).min(bottom + 1), 0..self.cols, false);
		self.clear_multicells_intersecting(bottom + 1 - n..bottom + 1, 0..self.cols, false);
	}

	/// SU: scrolls the scroll region up by `count`.
	pub(super) fn scroll_up(&mut self, count: usize) {
		let count = count.min(self.rows);
		self.graphics_scroll(-(count as i32), self.vt.top, self.vt.bottom);
		self.index_up(self.vt.top, self.vt.bottom, count, true);
	}

	/// SD: scrolls the scroll region down by `count`.
	pub(super) fn scroll_down(&mut self, count: usize) {
		let count = count.min(self.rows);
		self.graphics_scroll(count as i32, self.vt.top, self.vt.bottom);
		self.index_down(self.vt.top, self.vt.bottom, count.min(self.rows));
	}

	/// `CSI Ps + T`: scrolls the region down, filling the new top rows from
	/// the scrollback.
	pub(super) fn unscroll(&mut self, count: usize) {
		let fill = !self.alt_screen();
		let limit = if fill {
			self.rows.max(self.scroll.history.len())
		} else {
			self.rows
		};
		let n = count.min(limit).min(self.vt.bottom + 1 - self.vt.top);
		self.graphics_scroll(n as i32, self.vt.top, self.vt.bottom);
		for _ in 0..n {
			if let Some(mut line) = fill.then(|| self.pop_history()).flatten() {
				// The popped row becomes grid row zero. The scrolling rows keep
				// their absolute numbers, except the discarded bottom row. Fixed
				// rows outside the margins now have absolute numbers one smaller.
				let old_top = self.scroll.pushed + 1;
				if self.vt.top > 0 {
					self
						.selection
						.scroll(old_top..old_top + self.vt.top as u64, -1);
				}
				self
					.selection
					.scroll(old_top + self.vt.bottom as u64..u64::MAX, -1);
				self.rotate_down(self.vt.top, self.vt.bottom, 1);
				line.fit(self.cols);
				line.wrapped = false;
				self.grid[0] = line;
				// The rest of a block this line was part of is still in the
				// scrollback, so its cells cannot refer to it any more.
				self.clear_multicells_in(0, 0, self.cols, false);
			} else {
				self.index_down(self.vt.top, self.vt.bottom, 1);
			}
		}
	}

	/// INDEX/IND/LF: moves down a row, scrolling at the bottom margin.
	pub(super) fn index(&mut self) {
		if self.cursor.row == self.vt.bottom {
			if self.vt.top == 0
				&& self.vt.bottom + 1 == self.rows
				&& !self.scroll.blocks
				&& matches!(self.selection, SelectionState::None)
			{
				if self.alt_screen() {
					// A full-screen alternate-buffer index just recycles its first
					// row at the back. There's no history or selection to move.
					if self.gfx.alt.has_any_images() {
						self.graphics_scroll(-1, self.vt.top, self.vt.bottom);
					}
					self.grid[0].reset(self.cols);
					self.grid.rotate_left(1);
					self.scroll.relined += 1;
				} else {
					// Fast path for full-screen main-screen streaming scroll.
					if self.gfx.main.has_any_images() {
						self.graphics_scroll(-1, self.vt.top, self.vt.bottom);
					}
					self.scroll.relined += 1;
					let blank = self
						.scroll
						.history
						.spare(self.cols)
						.unwrap_or_else(|| Line::blank(self.cols, Color::Default));
					let old = self.grid.pop_front().expect("non-empty grid");
					self.grid.push_back(blank);
					self.push_history(old);
				}
			} else {
				self.graphics_scroll(-1, self.vt.top, self.vt.bottom);
				self.index_up(self.vt.top, self.vt.bottom, 1, true);
			}
		} else {
			self.cursor_vertical(1, false, false);
		}
		self.prompt_bar_newline();
	}

	/// LF/VT/FF: index, plus a carriage return in LNM mode.
	pub(super) fn linefeed(&mut self) {
		let in_margins = self.in_margins();
		self.index();
		if self.modes.newline {
			self.cursor.col = 0;
			self.cursor.wrap_pending = false;
		}
		self.ensure_bounds(false, in_margins);
	}

	/// RI (`ESC M`): moves up a row, scrolling down at the top margin.
	pub(super) fn reverse_index(&mut self) {
		if self.cursor.row == self.vt.top {
			self.graphics_scroll(1, self.vt.top, self.vt.bottom);
			self.index_down(self.vt.top, self.vt.bottom, 1);
		} else {
			self.cursor_vertical(1, true, false);
		}
	}

	/// Takes the oldest line out of the scrollback (unscroll), keeping the
	/// absolute line numbers of what is left and the viewport on its text.
	pub(super) fn pop_history(&mut self) -> Option<Line> {
		if self.scroll.history.is_empty() && self.scroll.deferred_history.is_some() {
			self.settle_reflow();
		}
		let line = self.scroll.history.pop_back();
		if let Some(line) = &line {
			self.scroll.pushed -= 1;
			// The next line pushed takes its number: a mirror whose
			// scrollback ended past it (or lacks it) numbers it otherwise.
			self.renumber(self.scroll.pushed);
			self.scroll.offset = self
				.scroll
				.offset
				.saturating_sub(1)
				.min(self.scroll.history.len());
			self.surface_line_popped(line);
			self.bar_index_trim();
			self.elide_trim();
		}
		line
	}

	/// Blanks the other half of a wide character overlapping (`row`, `col`)
	/// before that cell is overwritten.
	pub(super) fn split_wide(&mut self, row: usize, col: usize) {
		// Through `Line::set`, which keeps the row's blank end.
		let line = &mut self.grid[row];
		let mut cell = line.cell(col);
		let partner = match cell.width() {
			Width::Narrow => return,
			Width::Wide => col + 1,
			Width::Spacer => col.wrapping_sub(1),
		};
		if let Some(mut other) = line.get_cell(partner) {
			other.clear_char();
			line.set(partner, other);
		}
		cell.set_width(Width::Narrow);
		line.set(col, cell);
	}

	/// Erases the left half of a wide character that lost its spacer
	/// (the spacer itself is dropped by whatever erase took it).
	pub(super) fn erase_wide_half(&mut self, row: usize, col: usize) {
		let cell = &mut self.grid[row].cells_mut()[col];
		if cell.width() == Width::Wide {
			cell.clear_char();
		}
	}

	/// EL/ECH: erases columns `from..to` of `row` to the cursor's colors, or
	/// only their text when `text_only` (`CSI ? … K`, which keeps the colors
	/// it leaves alone). Erasing the last cell clears the row's wrap flag, as
	/// it does in kitty.
	pub(super) fn erase(&mut self, row: usize, from: usize, to: usize, text_only: bool) {
		let to = to.min(self.cols);
		if from >= to {
			return;
		}
		self.clear_selection_on_line(row);
		self.clear_multicells_in(row, from, to, true);
		let whole = from == 0 && to == self.cols;
		if !whole {
			self.grid[row].split_output_tab(from);
			self.grid[row].split_output_tab(to);
			self.split_wide(row, from);
			self.split_wide(row, to - 1);
		}
		if text_only {
			for cell in &mut self.grid[row].cells_mut()[from..to] {
				cell.clear_char();
				cell.set_link(0);
			}
		} else {
			let blank = self.blank();
			if whole && blank == Cell::BLANK {
				self.grid[row].reset_cells(self.cols);
			} else {
				self.grid[row].erase(from, to, blank);
			}
		}
		if to >= self.cols {
			self.grid[row].wrapped = false;
		}
	}

	/// ED: erases whole rows `from..to` to the cursor's colors, dropping
	/// their shell-integration marks.
	pub(super) fn erase_rows(&mut self, from: usize, to: usize) {
		let to = to.min(self.rows);
		self.clip_covered_blocks_at(from);
		self.clear_multicells_intersecting(from..to, 0..self.cols, true);
		for row in from..to {
			self.clear_selection_on_line(row);
			self.grid[row] = self.erased_line();
		}
	}

	/// Selective ED (`CSI ? … J`): erases the text of whole rows `from..to`,
	/// keeping every cell's colors and attributes.
	pub(super) fn erase_rows_text(&mut self, from: usize, to: usize) {
		let to = to.min(self.rows);
		self.clear_multicells_intersecting(from..to, 0..self.cols, true);
		for row in from..to {
			self.clear_selection_on_line(row);
			let line = &mut self.grid[row];
			for cell in line.cells_mut() {
				cell.clear_char();
				cell.set_link(0);
			}
			line.wrapped = false;
			line.prompt = Prompt::None;
			line.bar = None;
		}
	}

	/// ICH / insert mode: shifts the row right of the cursor by `n` cells
	/// erased in the cursor's colors.
	pub(super) fn insert_blanks(&mut self, n: usize) {
		let row = self.cursor.row;
		let col = self.cursor_x();
		let n = n.min(self.cols.saturating_sub(col));
		if n == 0 {
			return;
		}
		self.clear_selection_on_line(row);
		self.clear_multicells_in(row, col, self.cols, true);
		self.split_wide(row, col);
		let blank = self.blank();
		self.grid[row].split_output_tab(col);
		self.grid[row].split_output_tab(self.cols - n);
		let cells = self.grid[row].cells_mut();
		cells[col..].rotate_right(n);
		cells[col..col + n].fill(blank);
		if cells.last().is_some_and(|cell| cell.width() == Width::Wide) {
			self.erase_wide_half(row, self.cols - 1);
		}
	}

	/// DCH: deletes `n` cells at the cursor, pulling the rest left and
	/// erasing the freed cells in the cursor's colors.
	pub(super) fn delete_chars(&mut self, n: usize) {
		let row = self.cursor.row;
		let col = self.cursor_x();
		let n = n.min(self.cols.saturating_sub(col));
		if n == 0 {
			return;
		}
		self.clear_selection_on_line(row);
		self.clear_multicells_in(row, col, self.cols, true);
		self.split_wide(row, col);
		self.split_wide(row, col + n - 1);
		let blank = self.blank();
		self.grid[row].split_output_tab(col);
		self.grid[row].split_output_tab(col + n);
		let cells = self.grid[row].cells_mut();
		cells[col..].rotate_left(n);
		cells[self.cols - n..].fill(blank);
		// A wide character whose spacer was just erased must go with it.
		let edge = self.cols - n;
		if edge > 0 {
			self.erase_wide_half(row, edge - 1);
		}
		self.grid[row].wrapped = false;
	}

	/// Saves the cursor state (DECSC), per screen buffer.
	pub(super) const fn save_cursor(&mut self) {
		self.vt.saved[self.alt_screen() as usize] = Some(Saved {
			cursor:        self.cursor,
			origin:        self.modes.origin,
			autowrap:      self.modes.autowrap,
			reverse_video: self.modes.reverse_video,
			shape:         self.look.cursor_shape,
			shape_set:     self.look.cursor_shape_set,
			blink:         self.modes.cursor_blink,
			charsets:      self.vt.charsets,
			shift:         self.vt.shift,
		});
	}

	/// DECRC: restores the cursor state of this buffer; with nothing saved,
	/// homes the cursor and clears origin mode, reverse video and the
	/// charsets, keeping the pen and shape.
	pub(super) fn restore_cursor(&mut self) {
		let Some(saved) = self.vt.saved[self.alt_screen() as usize] else {
			self.cursor_position(1, 1);
			self.modes.origin = false;
			self.modes.reverse_video = false;
			self.cursor_position(1, 1);
			self.vt.charsets = [Charset::Ascii; 2];
			self.vt.shift = 0;
			return;
		};
		self.modes.origin = saved.origin;
		self.modes.autowrap = saved.autowrap;
		self.modes.reverse_video = saved.reverse_video;
		self.cursor = saved.cursor;
		self.look.cursor_shape = saved.shape;
		self.look.cursor_shape_set = saved.shape_set;
		self.modes.cursor_blink = saved.blink;
		self.vt.charsets = saved.charsets;
		self.vt.shift = saved.shift;
		self.ensure_bounds(false, false);
	}

	/// Switches to the other buffer, saving (`?1049`) or restoring the cursor
	/// and homing it, and resetting its colors and shape.
	pub(super) fn toggle_alt(&mut self, save_cursor: bool) {
		if self.alt_screen() {
			let Some(main) = self.scroll.main_stash.take() else {
				return;
			};
			self.grid = main;
			if save_cursor {
				self.restore_cursor();
			}
		} else {
			if save_cursor {
				self.save_cursor();
			}
			let main = std::mem::replace(&mut self.grid, blank_grid(self.cols, self.rows));
			self.scroll.main_stash = Some(main);
			self.cursor_position(1, 1);
			self.cursor_reset();
		}
		self.vt.active_link = 0;
		self.scroll.offset = 0;
		self.scroll.relined += 1;
		self.selection = SelectionState::None;
		self.scroll.reached = 0;
		self.look.extra_cursors.clear();
		self.graphics_switch_buffer();
		self.surface_buffer_switched();
	}

	/// No pen, the default shape, blinking, at the origin.
	pub(super) fn cursor_reset(&mut self) {
		self.cursor = Cursor::default();
		self.look.cursor_shape = CursorShape::Block;
		self.look.cursor_shape_set = false;
		self.modes.cursor_blink = true;
	}

	/// DECSTR (a soft reset): modes, pen, shape, region, tab stops, charsets,
	/// savepoints, key flags, the color stack and the extra cursors are reset
	/// and the cursor is homed; the text, the scrollback and the alternate
	/// screen stay.
	pub(super) fn soft_reset(&mut self) {
		let (row, col, wrap_pending) = (self.cursor.row, self.cursor.col, self.cursor.wrap_pending);
		self.reset_state(false);
		self.cursor = Cursor::default();
		self.cursor.row = row;
		self.cursor.col = col;
		self.cursor.wrap_pending = wrap_pending;
	}

	/// RIS: everything `soft_reset` does, plus the text of the active buffer,
	/// the scrollback and the graphics are dropped and the alternate screen
	/// is left.
	pub(super) fn full_reset(&mut self) {
		self.surfaces_reset();
		self.shell.bars = bar::Bars::default();
		if self.alt_screen() {
			self.toggle_alt(true);
		}
		self.reset_state(true);
	}

	/// The shared part of DECSTR and RIS.
	pub(super) fn reset_state(&mut self, hard: bool) {
		if hard {
			self.grid = blank_grid(self.cols, self.rows);
			self.scroll.relined += 1;
			self.clear_history();
			self.scroll.reached = 0;
			self.graphics_reset(true);
		}
		self.modes = Modes { win32_input: self.modes.win32_input, ..Modes::default() };
		// The mode's reset ends a held synchronized update.
		self.vt.frozen = None;
		self.vt.saved_modes = SavedModes::default();
		self.vt.active_link = 0;
		self.palette.reset();
		self.vt.charsets = [Charset::Ascii; 2];
		self.vt.shift = 0;
		self.vt.top = 0;
		self.vt.bottom = self.rows - 1;
		self.vt.tabs = default_tabs(self.cols, self.config.output_tab_width);
		self.cursor_reset();
		self.vt.saved = [None, None];
		self.selection = SelectionState::None;
		self.look.extra_cursors.clear();
		self.look.extra_cursor_color = [ExtraCursorColor::None; 2];
		self.vt.key_flags = [KeyFlagStack::new(), KeyFlagStack::new()];
		self.shell.command_input = None;
		self.vt.last_char = None;
		self.titles.title_stack.clear();
		self.host.pointers[0].reset();
		self.host.pointers[1].reset();
		self.reset_extended_state(hard);
		self.scroll.offset = 0;
		self.cursor_position(1, 1);
	}
}
