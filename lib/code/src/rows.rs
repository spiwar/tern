//! Laying out: which visual rows the frame holds, filled from the document
//! into recycled rows (text, token spans, phantom base lines, indent
//! guides), long lines' row starts measured on workers.

use std::{ops::Range, rc::Rc};

use smallvec::SmallVec;
use stencil_highlight::overlay;
use stencil_textbuf::encoding::Indent;
use stencil_ui::css::Property as P;

use crate::{
	Anchor, CodeView, Document, Layout, LongRows, LongRowsRun, Metrics, Slot,
	cells::{Clusters, advance},
	git, limits,
	paint::{Row, RowInlay, token_ink},
	work,
	wrap::RowStart,
};

impl CodeView {
	/// Rebuilds the frame's rows for the current anchor (reusing rows that
	/// stay), then the marks and the scrollbar.
	pub fn layout(&mut self, ui: &mut stencil_ui::Document, doc: &Document) {
		self.catch_up(doc);
		let Some(m) = self.font.metrics else {
			return;
		};
		let _span = tracing::trace_span!("code_layout", rows = self.text.map.rows()).entered();
		self.rows.stale = false;
		let h = f64::from(m.h);
		// Lines measured here whose rows the frame holds (filled while their
		// count was a guess).
		let held = self.shown_lines();
		let mut reshaped: SmallVec<[usize; 4]> = SmallVec::new();
		if self.layout == Layout::Inline {
			// As tall as its rows; never scrolls vertically. Every line is
			// measured first: the height counts wrapped rows.
			if self.text.map.wraps() {
				for line in self.text.map.lines() {
					if self.text.map.measure(&doc.text, line) != 0 && held.contains(&line) {
						reshaped.push(line);
					}
				}
			}
			self.scroll.anchor = Anchor { line: self.text.map.lines().start, sub: 0, px: 0.0 };
			self.text.size[1] = (self.text.map.rows() as f64 * h) as f32;
			if self.text.size[1] != self.rows.height {
				self.rows.height = self.text.size[1];
				ui.style(self.nodes.root)
					.set(P::Height, self.text.size[1] / self.font.zoom);
			}
		}
		// Measure what shows (wrap), then settle the anchor's row.
		let view_rows = (f64::from(self.text.size[1]) / h).ceil() as u64 + 1;
		if self.text.map.wraps() {
			let mut row = self.anchor_row();
			let end = row + view_rows + limits::OVERSCAN as u64;
			while row < end.min(self.text.map.rows()) {
				let Some(line) = self.text.map.line_to_wrap(row) else {
					break;
				};
				if self.text.map.measure(&doc.text, line) != 0 && held.contains(&line) {
					reshaped.push(line);
				}
				row = self.text.map.row_of(line) + u64::from(self.text.map.line_rows(line));
			}
		}
		self.unfill(&reshaped);
		let offset = self.offset().min(self.max_offset());
		self.set_offset(offset);
		let top_row = self.anchor_row();
		let shown = match self.layout {
			Layout::Block => top_row..top_row + view_rows,
			Layout::Inline => self.inline_band(ui, h),
		};
		let first = shown.start.saturating_sub(limits::OVERSCAN as u64);
		let last = (shown.end + limits::OVERSCAN as u64).min(self.text.map.rows());
		self.want_long_rows(doc, first..last);
		self.fill_rows(doc, first, last);
		self.rows.filled = first..last;
		// The horizontal extent includes the newly filled rows' hints. If a
		// shorter extent clamps the scroll, recenter any long-line windows.
		self.fold_marks(doc);
		let x = self.scroll.x.clamp(0.0, self.max_x(doc));
		if self.scroll.x != x {
			self.scroll.x = x;
			if self.invalidate_windows() {
				self.fill_rows(doc, first, last);
				self.fold_marks(doc);
			}
		}
		let gutter = self.gutter_cols(doc);
		let blame_cols = self.blame_gutter_cols();
		{
			let mut frame = self.rows.frame.borrow_mut();
			frame.first = first;
			frame.top = (first as f64 - top_row as f64).mul_add(h, -f64::from(self.scroll.anchor.px));
			let scale = ui.scale.max(1.0);
			frame.scroll_x = ((self.scroll.x * f64::from(scale)).round() / f64::from(scale)) as f32;
			frame.tab = self.text.map.tab();
			frame.gutter = gutter;
			frame.blame_cols = blame_cols;
			frame.line_numbers = self.effective_line_numbers();
			frame.whitespace = self.text.whitespace;
			frame.rulers.clone_from(&self.text.rulers);
			frame.ligatures = self.text.ligatures;
			frame.number_offset = self.number_offset();
			frame.unit = match doc.meta.indent {
				Indent::Tabs => self.text.map.tab(),
				Indent::Spaces(n) => u32::from(n.max(1)),
			};
		}
		self.guides(doc);
		self.sync_ast_chrome(doc);
		let span = {
			let frame = self.rows.frame.borrow();
			let lines = doc.text.len_lines();
			let first = frame
				.rows
				.iter()
				.find(|r| r.line != usize::MAX && r.line < lines)
				.map(|r| r.line);
			let last = frame
				.rows
				.iter()
				.rev()
				.find(|r| r.line != usize::MAX && r.line < lines)
				.map(|r| r.line);
			first
				.zip(last)
				.map(|(a, b)| doc.text.line_to_byte(a)..doc.text.line_range(b).end)
		};
		if let Some(span) = span {
			self.search.find.scan(&doc.text, span.clone());
			self.scan_occur(ui, doc, span);
		}
		self.rows.frame.borrow_mut().marks_fade = self.search.find.fade();
		self.marks(doc);
		self.sync_bar(ui, doc);
		self.sync_minimap(ui, doc);
		if self.git.peek.is_some() {
			self.place_peek(ui, doc);
		}
		if self.git.hover.is_some() {
			self.place_hover(ui, doc);
		}
		if self.blame.card.is_some() {
			self.place_blame_card(ui, doc);
		}
		if self.input.hunk_bar.is_some() {
			self.place_hunk_bar(ui);
		}
		if self.inline_ai.is_some() {
			self.place_inline_ai(ui, doc);
		}
		if !self.diags.list.is_empty() || self.diags.note.is_some() {
			self.sync_note(ui, doc);
		}
		ui.mark_paint(self.nodes.text);
	}

	/// An inline view's visual rows its clip viewport shows (empty at the
	/// edge it is past when off screen), rows of `h` px; every row when
	/// it has no more than the overscan (they all fill wherever it is, so
	/// its place need not be laid out).
	fn inline_band(&self, ui: &stencil_ui::Document, h: f64) -> Range<u64> {
		let rows = self.text.map.rows();
		if rows <= limits::OVERSCAN as u64 {
			return 0..rows;
		}
		let [top, bottom] = ui.visible_part(self.nodes.text).unwrap_or_default();
		let end = rows as f64 * h;
		let top = f64::from(top).min(end);
		let bottom = f64::from(bottom).clamp(top, end);
		(top / h).floor() as u64..((bottom / h).ceil() as u64).min(rows)
	}

	/// The page around an inline view scrolled: refills its rows when the
	/// window's viewport left the ones it holds. [`CodeView::tick`] checks
	/// too; a host calling this from its scroll container's `Scroll` keeps
	/// long views filled in the frame the page moved.
	pub fn page_scrolled(&mut self, ui: &mut stencil_ui::Document, doc: &Document) {
		if self.layout == Layout::Inline && self.band_moved(ui) {
			self.layout(ui, doc);
		}
	}

	/// Whether an inline view's viewport band came within half the
	/// overscan of the rows it holds (the page scrolled): time to refill.
	pub(crate) fn band_moved(&self, ui: &stencil_ui::Document) -> bool {
		let Some(m) = self.font.metrics else {
			return false;
		};
		if self.rows.filled == (0..self.text.map.rows()) {
			return false;
		}
		let band = self.inline_band(ui, f64::from(m.h));
		let margin = limits::OVERSCAN as u64 / 2;
		(self.rows.filled.start > 0 && band.start < self.rows.filled.start + margin)
			|| (self.rows.filled.end < self.text.map.rows()
				&& band.end + margin > self.rows.filled.end)
	}

	/// Wants the row starts of the long lines in visual rows `rows` (the
	/// rows the frame fills), keeping every one of them. Lines elsewhere
	/// only need their counts (an inline view counts its whole range) and
	/// keep stand-in rows, so a view of many long lines never evicts row
	/// starts it shows only to measure them again.
	fn want_long_rows(&mut self, doc: &Document, rows: Range<u64>) {
		if !self.text.map.wraps() {
			return;
		}
		let mut long: SmallVec<[usize; 8]> = SmallVec::new();
		let mut row = rows.start;
		while row < rows.end {
			let Some(line) = self.text.map.line_to_wrap(row) else {
				break;
			};
			if doc.text.line_range(line).len() > limits::WRAP_SYNC_BYTES {
				long.push(line);
			}
			row = self.text.map.row_of(line) + u64::from(self.text.map.line_rows(line));
		}
		self.text.map.keep_rows(long.len());
		for line in long {
			self.long_line_rows(doc, line);
		}
	}

	/// Starts measuring long wrapped line `line`'s row starts on a worker,
	/// unless they are kept (they become the last evicted) or already being
	/// measured for this version.
	fn long_line_rows(&mut self, doc: &Document, line: usize) {
		if self.text.map.touch_rows(line)
			|| self
				.work
				.long_rows
				.iter()
				.any(|run| run.line == line && run.version == doc.version)
		{
			return;
		}
		let waker = self.work.waker.clone();
		let task = LongRows {
			text: doc.text.snapshot(),
			line,
			width: self.text.map.width(),
			tab: self.text.map.tab(),
			hang: self.text.map.hang(),
			mode: self.text.map.mode(),
		};
		self.work.long_rows.push(LongRowsRun {
			line,
			version: doc.version,
			handle: work::spawn(task, waker),
		});
	}

	/// A horizontal reveal or clamp moved the viewport out of the old slice.
	pub(crate) fn invalidate_windows(&self) -> bool {
		let mut changed = false;
		for row in &mut self.rows.frame.borrow_mut().rows {
			if row.window {
				row.line = usize::MAX;
				changed = true;
			}
		}
		changed
	}

	/// Puts visual rows `first..last` in the frame, reusing rows that were
	/// there (same line and row, not re-marked) and filling the rest from
	/// the document into recycled buffers.
	fn fill_rows(&mut self, doc: &Document, first: u64, last: u64) {
		let _span = tracing::trace_span!("fill_rows", rows = last.saturating_sub(first)).entered();
		let frame = Rc::clone(&self.rows.frame);
		let mut frame = frame.borrow_mut();
		let mut old = std::mem::take(&mut self.rows.spare);
		std::mem::swap(&mut old, &mut frame.rows);
		// Pair each wanted row with an old one (both in visual order; old
		// rows re-marked by an edit carry `usize::MAX` and never pair).
		self.rows.sources.clear();
		self.rows.used.clear();
		self.rows.used.resize(old.len(), false);
		let mut j = 0;
		let mut row = first;
		// Rows in visual order: a line's phantom rows, then its text rows.
		let key = |r: &Row| (r.line, u32::from(r.ghost.is_none()), r.ghost.unwrap_or(r.sub));
		while row < last {
			let want = match self.text.map.slot(row) {
				Slot::Text(line, sub) => (line, 1, sub),
				Slot::Phantom(line, k) => (line, 0, k),
			};
			while j < old.len() && (old[j].line == usize::MAX || key(&old[j]) < want) {
				j += 1;
			}
			let hit = j < old.len() && old[j].line != usize::MAX && key(&old[j]) == want;
			if hit {
				self.rows.used[j] = true;
			}
			self
				.rows
				.sources
				.push(if hit { j as u32 } else { u32::MAX });
			row += 1;
		}
		// Old rows not reused go to the pool, buffers and all.
		for (k, row) in old.iter_mut().enumerate() {
			if !self.rows.used[k] {
				let mut r = std::mem::take(row);
				r.line = usize::MAX;
				self.rows.pool.push(r);
			}
		}
		for (i, row) in (first..first + self.rows.sources.len() as u64).enumerate() {
			let src = self.rows.sources[i];
			let slot = self.text.map.slot(row);
			let mut r = if src == u32::MAX {
				self.rows.pool.pop().unwrap_or_else(Row::sized)
			} else {
				std::mem::take(&mut old[src as usize])
			};
			if src == u32::MAX {
				match slot {
					Slot::Text(line, sub) => self.fill_row(doc, &mut r, line, sub, frame.metrics),
					Slot::Phantom(line, k) => self.fill_ghost(&mut r, line, k),
				}
			}
			frame.rows.push(r);
		}
		old.clear();
		self.rows.spare = old;
	}

	/// Fills `row` with phantom row `k` above `line`: ghost continuation lines,
	/// the inline AI prompt block's room, its inserted preview lines, hunk bar
	/// room, or git base lines cut at [`limits::GIT_PHANTOM_BYTES`].
	fn fill_ghost(&self, row: &mut Row, line: usize, k: u32) {
		row.clear();
		row.line = line;
		row.sub = 0;
		row.ghost = Some(k);
		row.byte0 = 0;
		row.col0 = 0;
		row.x0 = 0;
		// 1. Multi-line ghost continuation rows (belonging to `line - 1`).
		let ghost_n = self.ghost_phantoms_above(line);
		if k < ghost_n {
			row.phantom_kind = crate::paint::PHANTOM_COMPLETION;
			if let Some(text) = self.ghost_continuation_text(line, k) {
				let end = floor_byte(text, limits::GIT_PHANTOM_BYTES);
				row.text.push_str(&text[..end]);
			}
			row.trailing = row.text.len() as u32;
			row.dirty = true;
			return;
		}
		let k = k - ghost_n;
		// 2. The inline AI prompt block's room: blank.
		let ai_room = self.inline_ai.as_ref().map_or(0, |ai| ai.room_above(line));
		if k < ai_room {
			row.phantom_kind = crate::paint::PHANTOM_ROOM;
			row.dirty = true;
			return;
		}
		let k = k - ai_room;
		// 3. Inline-AI inserted preview lines.
		let ai_n = self
			.inline_ai
			.as_ref()
			.map_or(0, |ai| ai.phantoms_above(line));
		if k < ai_n {
			row.phantom_kind = crate::paint::PHANTOM_AI_ADD;
			if let Some((text, _)) = self
				.inline_ai
				.as_ref()
				.and_then(|ai| ai.phantom_line(line, k))
			{
				let end = floor_byte(text, limits::GIT_PHANTOM_BYTES);
				row.text.push_str(&text[..end]);
			}
			row.trailing = row.text.len() as u32;
			row.dirty = true;
			return;
		}
		let k = k - ai_n;
		// 4. The hunk bar's room: blank.
		let room = self.room_rows(line);
		if k < room {
			row.phantom_kind = crate::paint::PHANTOM_ROOM;
			row.dirty = true;
			return;
		}
		let k = k - room;
		// 5. Git deleted base lines.
		row.phantom_kind = crate::paint::PHANTOM_GIT;
		let old = git::above(self.git.changes.hunks(), line)
			.map(|i| self.git.changes.hunks()[i].old.start + k as usize);
		if let (Some(base), Some(old)) = (self.git.changes.base(), old)
			&& old < base.len_lines()
		{
			let range = base.line_range(old);
			let mut end = range.start + range.len().min(limits::GIT_PHANTOM_BYTES);
			while !base.is_char_boundary(end) {
				end -= 1;
			}
			row.text.extend(base.chunks_in(range.start..end));
		}
		row.trailing = row.text.len() as u32;
		row.dirty = true;
	}

	/// Fills `row` with visual row `sub` of `line`.
	fn fill_row(
		&mut self,
		doc: &Document,
		row: &mut Row,
		line: usize,
		sub: u32,
		metrics: Option<Metrics>,
	) {
		row.clear();
		row.line = line;
		row.sub = sub;
		let text = &doc.text;
		let range = text.line_range(line);
		let len = range.len();
		// The row's byte range and first column. A wrapped line's row starts
		// come from the map, which wraps a line once for all its rows.
		let start = if self.text.map.wraps() && self.text.map.line_rows(line) > 1 {
			let (s, n) = self.text.map.row(text, line, sub);
			row.text
				.extend(text.chunks_in(range.start + s.byte as usize..range.start + n));
			s
		} else if len > limits::COLUMN_INDEX_BYTES {
			// A window of a long line around the horizontal scroll.
			let w = f64::from(metrics.map_or(7.0, |m| m.w));
			let mut from_col = (self.scroll.x / w).floor() - 256.0;
			// A window starts at a *source* column, even when scrolled
			// into a hint. Keep its span bounded by the viewport, not by
			// the sum of all the preceding labels.
			let from = self.inlays.list.partition_point(|h| h.byte < range.start);
			let mut before_window = from_col > 0.0;
			for hint in self.inlays.list[from..]
				.iter()
				.take_while(|h| h.byte <= range.end)
			{
				let cells = hint.cells();
				row.hinted_end += cells;
				if before_window {
					let byte = text.floor_char(hint.byte) - range.start;
					let anchor = f64::from(self.text.map.col(text, line, byte));
					if from_col > anchor {
						from_col = (from_col - f64::from(cells)).max(anchor);
					}
					before_window = from_col > anchor;
				}
			}
			if row.hinted_end > 0 {
				row.hinted_end += self.text.map.col(text, line, len);
			}
			let to_col = from_col + f64::from(self.text.size[0]) / w + 512.0;
			let a = self
				.text
				.map
				.hit(text, self.text.map.row_of(line), from_col.max(0.0))
				- range.start;
			row.inlay_prefix = self.inlays.list[from..]
				.iter()
				.take_while(|h| h.byte < range.start + a)
				.map(|h| h.cells())
				.sum();
			let b = self.text.map.hit(text, self.text.map.row_of(line), to_col) - range.start;
			let col = self.text.map.col(text, line, a);
			row.text
				.extend(text.chunks_in(range.start + a..range.start + b));
			row.window = true;
			RowStart { byte: a as u32, col, indent: col }
		} else {
			row.text.extend(text.chunks_in(range.clone()));
			RowStart { byte: 0, col: 0, indent: 0 }
		};
		row.byte0 = start.byte as usize;
		row.col0 = start.col;
		row.x0 = start.indent;
		// Token spans in the row, the server's semantic tokens over the
		// grammar's, clamped (an edited line keeps its old spans until
		// re-lexed).
		let (lo, hi) = (row.byte0 as u32, (row.byte0 + row.text.len()) as u32);
		let grammar = self.spans(doc, line).map_or(&[][..], |(spans, _)| spans);
		overlay(grammar, self.semantic.line(range.clone()), |token, r| {
			let (a, b) = (r.start.max(lo), r.end.min(hi).min(len as u32));
			if a < b {
				row.spans.push((token_ink(token), a - lo, b - lo));
			}
		});
		// Leading and trailing whitespace boundaries (for WhitespaceMode
		// rendering).
		row.leading = if row.byte0 == 0 {
			row.text
				.as_bytes()
				.iter()
				.take_while(|&&b| b == b' ' || b == b'\t')
				.count() as u32
		} else {
			0
		};
		row.trailing = row.text.len() as u32;
		if row.byte0 + row.text.len() == len {
			let trimmed = row.text.trim_end_matches([' ', '\t']).len();
			row.trailing = trimmed as u32;
		}
		// Inline color swatches on visible rows (skip huge files and windowed
		// long lines).
		if doc.meta.tier() == limits::Tier::Full && !row.window {
			row.swatches =
				crate::swatch::scan_swatches(&row.text, row.col0, row.x0, self.text.map.tab());
		}
		row.lossy = doc.meta.lossy && row.text.contains('\u{fffd}');
		// IME composition at the primary caret.
		if let Some((pre, _)) = &self.input.preedit {
			let head = self.sels.primary().head;
			let line_start = range.start;
			if text.byte_to_line(head) == line
				&& head >= line_start + row.byte0
				&& head <= line_start + row.byte0 + row.text.len()
			{
				let at = head - line_start - row.byte0;
				row.text.insert_str(at, pre);
				for span in &mut row.spans {
					if span.1 >= at as u32 {
						span.1 += pre.len() as u32;
					}
					if span.2 > at as u32 {
						span.2 += pre.len() as u32;
					}
				}
				row.trailing += pre.len() as u32;
				row.preedit = Some((at as u32, (at + pre.len()) as u32));
			}
		} else if let Some((anchor, inline)) = self.ghost_inline_for_line(doc, line) {
			// Inline ghost-text suffix at the primary caret: spliced visually
			// without changing document bytes, pushing trailing characters right.
			let line_start = range.start;
			if anchor >= line_start + row.byte0 && anchor <= line_start + row.byte0 + row.text.len() {
				let at = anchor - line_start - row.byte0;
				let end_inline = floor_byte(inline, limits::GIT_PHANTOM_BYTES);
				let inline = &inline[..end_inline];
				row.text.insert_str(at, inline);
				let add = inline.len() as u32;
				let at32 = at as u32;
				for span in &mut row.spans {
					if span.1 >= at32 {
						span.1 += add;
					}
					if span.2 > at32 {
						span.2 += add;
					}
				}
				if row.trailing >= at32 {
					row.trailing += add;
				}
				row.ghost_inline = Some((at32, at32 + add));
			}
		}
		if !self.inlays.list.is_empty() {
			self.fill_inlays(row, range);
		}
		row.dirty = true;
	}

	/// Hints live as long as the source slice they displace. Walk it once
	/// in anchor order; a hint at a wrap break belongs to the following row.
	fn fill_inlays(&self, row: &mut Row, line: Range<usize>) {
		let start = line.start + row.byte0;
		let extra = row.preedit.or(row.ghost_inline);
		let end = start + row.text.len() - extra.map_or_default(|(a, b)| (b - a) as usize);
		let from = self.inlays.list.partition_point(|h| h.byte < start);
		let mut clusters = Clusters::from(&row.text, 0).peekable();
		let mut col = row.col0;
		let tab = self.text.map.tab();
		for (index, h) in self.inlays.list.iter().enumerate().skip(from) {
			if h.byte > end || (h.byte == end && end != line.end) {
				break;
			}
			let local = h.byte - start;
			let at = local + splice_shift(extra, local);
			while let Some((_, c)) = clusters.next_if(|&(byte, _)| byte < at) {
				col += advance(c, col, tab);
			}
			row.inlays.push(RowInlay {
				index,
				col: col - row.col0 + row.x0,
				width: h.cells(),
				text: h.display_text(),
				kind: h.kind.code(),
			});
		}
		if !row.window && !row.inlays.is_empty() {
			for (_, c) in clusters {
				col += advance(c, col, tab);
			}
			row.hinted_end = row.visual_col_glyph(col - row.col0 + row.x0);
		}
	}

	/// Indent guides for the rows (blank lines take the smaller indentation
	/// of their neighbors).
	pub(crate) fn guides(&self, doc: &Document) {
		// An inline view (a Markdown code block) is a snippet in a card: no
		// guides (an indented code block would show its indent as one).
		if self.layout == Layout::Inline {
			for row in &mut self.rows.frame.borrow_mut().rows {
				row.guides = 0;
			}
			return;
		}
		fn indent(chars: impl Iterator<Item = char>, tab: u32, unit: u32) -> Option<u16> {
			let mut col = 0u32;
			for c in chars {
				match c {
					' ' => col += 1,
					'\t' => col += tab - col % tab,
					'\n' | '\r' => return None,
					_ => return Some((col / unit) as u16),
				}
				if col > 4096 {
					break;
				}
			}
			None
		}

		let unit = self.rows.frame.borrow().unit.max(1);
		let tab = self.text.map.tab();
		let text = &doc.text;
		// Rows advance in document order; all probes fit in [line - 64, line +
		// 63]. Keep that entire window, including blank results, without
		// allocating.
		let mut levels = [None; 128];
		let mut level = |line: usize, row: Option<&Row>| -> Option<u16> {
			let slot = &mut levels[line % 128];
			if let Some((cached_line, value)) = *slot
				&& cached_line == line
			{
				return value;
			}
			let value = row
				.filter(|row| row.byte0 == 0 && !row.window && row.preedit.is_none())
				.and_then(|row| indent(row.text.chars(), tab, unit))
				.or_else(|| {
					let range = text.line_range(line);
					indent(text.chars_at(range.start), tab, unit)
				});
			*slot = Some((line, value));
			value
		};
		let last = text.len_lines();
		let mut frame = self.rows.frame.borrow_mut();
		let mut cache: Option<(usize, u16)> = None;
		for row in &mut frame.rows {
			if row.line == usize::MAX || row.ghost.is_some() {
				continue;
			}
			let lv = match cache {
				Some((l, v)) if l == row.line => v,
				_ => {
					let v = level(row.line, Some(row)).unwrap_or_else(|| {
						let above = (row.line.saturating_sub(64)..row.line)
							.rev()
							.find_map(|line| level(line, None))
							.unwrap_or(0);
						let below = (row.line + 1..(row.line + 64).min(last))
							.find_map(|line| level(line, None))
							.unwrap_or(0);
						above.min(below)
					});
					cache = Some((row.line, v));
					v
				},
			};
			row.guides = lv;
		}
	}

	/// The display column of byte `byte` (document offset) in frame row
	/// `row`, when the row holds it.
	pub(crate) fn col_in_row(row: &Row, line_start: usize, byte: usize, tab: u32) -> Option<u32> {
		let local = byte.checked_sub(line_start + row.byte0)?;
		let extra = row.preedit.or(row.ghost_inline);
		let end = row.text.len() - extra.map_or_default(|(a, b)| (b - a) as usize);
		if local > end {
			return None;
		}
		let local = local + splice_shift(extra, local);
		let mut col = row.col0;
		for (at, cluster) in Clusters::from(&row.text, 0) {
			if at >= local {
				break;
			}
			col += advance(cluster, col, tab);
		}
		Some(col - row.col0 + row.x0)
	}
}

/// An IME composition or ghost occupies row bytes, but not document bytes.
/// Its anchor stays before the inserted text.
fn splice_shift(extra: Option<(u32, u32)>, local: usize) -> usize {
	match extra {
		Some((a, b)) if local > a as usize => (b - a) as usize,
		_ => 0,
	}
}

/// Largest UTF-8 character boundary in `s` at or below `limit`.
fn floor_byte(s: &str, limit: usize) -> usize {
	let mut end = s.len().min(limit);
	while end > 0 && !s.is_char_boundary(end) {
		end -= 1;
	}
	end
}
