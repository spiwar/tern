//! User marks: coloring the cells a pattern matches, so an
//! embedder can highlight search hits in the grid.
//!
//! A mark is a group number 1…3 carried by a cell (kitty stores it in two bits
//! of the cell attributes); the embedder draws each group with its own
//! `mark1_foreground`/`mark1_background` … color. [`Screen::set_marker`] takes
//! a [`Marker`] — a literal text, a case-insensitive literal or a regular
//! expression — and applies it virtually without mutating or re-packing cold
//! scrollback pages (kitty re-marks each line as the renderer draws it);
//! [`Run::mark`](crate::Run::mark) reports the group of each cell a renderer
//! draws, and [`Screen::scroll_to_mark`] jumps between marked lines.

use std::sync::{
	Arc,
	atomic::{AtomicBool, Ordering},
};

use regex::Regex;

use super::{
	Screen,
	pack::{self, Codec},
	scrollback::PAGE,
};
use crate::cell::{Line, Width};

/// The highest mark group a cell can carry.
pub const MAX_MARK_GROUP: u8 = 3;

/// Reusable scratch buffers for matching lines without per-line heap churn.
#[derive(Default)]
pub(crate) struct LineScratch {
	text:    String,
	columns: Vec<(usize, usize, usize, usize)>,
}

/// A pattern to mark cells with.
///
/// Every line is matched as one string: erased cells read as spaces, a wide
/// character once (matching it marks both of its columns), and a tab is not
/// distinguishable from the spaces it skipped because this crate moves the
/// cursor over a tab instead of storing one in a cell.
#[derive(Clone, Debug)]
pub struct Marker {
	/// The pattern and group of every alternative, in matching order.
	patterns: Vec<(u8, Regex)>,
}

impl Marker {
	/// Literal case-sensitive text in `group` (`1..=3`).
	///
	/// # Errors
	/// Never fails in practice; returns [`regex::Error`] for uniformity with
	/// [`Self::regex`].
	pub fn text(text: &str, group: u8) -> Result<Self, regex::Error> {
		Ok(Self { patterns: vec![(group, Regex::new(&regex::escape(text))?)] })
	}

	/// Literal case-insensitive text in `group` (`1..=3`).
	///
	/// # Errors
	/// Never fails in practice; returns [`regex::Error`] for uniformity with
	/// [`Self::regex`].
	pub fn itext(text: &str, group: u8) -> Result<Self, regex::Error> {
		Ok(Self { patterns: vec![(group, Regex::new(&format!("(?i){}", regex::escape(text)))?)] })
	}

	/// Regular expression in `group` (`1..=3`).
	///
	/// # Errors
	/// When `pattern` is not a valid regular expression.
	pub fn regex(pattern: &str, group: u8) -> Result<Self, regex::Error> {
		Ok(Self { patterns: vec![(group, Regex::new(pattern)?)] })
	}

	/// Case-insensitive regular expression in `group` (`1..=3`).
	///
	/// # Errors
	/// When `pattern` is not a valid regular expression.
	pub fn iregex(pattern: &str, group: u8) -> Result<Self, regex::Error> {
		Ok(Self { patterns: vec![(group, Regex::new(&format!("(?i){pattern}"))?)] })
	}

	/// Combines alternatives so earlier ones take precedence over later ones
	/// on overlapping cells.
	#[must_use]
	pub fn combine(markers: impl IntoIterator<Item = Self>) -> Self {
		let patterns = markers
			.into_iter()
			.flat_map(|marker| marker.patterns)
			.collect();
		Self { patterns }
	}

	/// Whether `line` holds any match of this marker, matching it as
	/// [`Screen::set_marker`] would mark it.
	pub(crate) fn matches_line(&self, line: &Line) -> bool {
		let mut scratch = LineScratch::default();
		self.matches_line_with(line, &mut scratch)
	}

	pub(crate) fn finds(&self, line: &Line) -> bool {
		self.matches_line(line)
	}

	/// [`Self::matches_line`] reusing `scratch`.
	pub(crate) fn matches_line_with(&self, line: &Line, scratch: &mut LineScratch) -> bool {
		line_text_into(line, &mut scratch.text, &mut scratch.columns);
		!scratch.text.is_empty()
			&& self
				.patterns
				.iter()
				.any(|(_, regex)| regex.is_match(&scratch.text))
	}

	/// Whether `line` holds a match in `group` (0 accepts any group), reusing
	/// `scratch`.
	pub(crate) fn matches_group_with(
		&self,
		line: &Line,
		group: u8,
		scratch: &mut LineScratch,
	) -> bool {
		line_text_into(line, &mut scratch.text, &mut scratch.columns);
		if scratch.text.is_empty() {
			return false;
		}
		if group == 0 {
			return self
				.patterns
				.iter()
				.any(|(_, regex)| regex.is_match(&scratch.text));
		}
		// Earlier alternatives win overlapping cells, so check exact per-cell
		// winners only when multiple groups are present.
		if self.patterns.len() == 1 {
			let (g, regex) = &self.patterns[0];
			return *g == group && regex.is_match(&scratch.text);
		}
		let mut marks = Vec::new();
		mark_columns_into(line, self, &mut marks, scratch);
		marks.contains(&group)
	}

	/// Clamps every pattern's group into `1..=MAX_MARK_GROUP`.
	fn clamped(mut self) -> Self {
		for (group, _) in &mut self.patterns {
			*group = (*group).clamp(1, MAX_MARK_GROUP);
		}
		self
	}
}

/// One page inside a [`SearchSnapshot`]: either shared compressed bytes
/// (unpacked lazily on the search thread) or already-unpacked lines.
pub(crate) enum SnapshotPage {
	/// Compressed cold page sharing its underlying `Arc<[u8]>`.
	Packed { bytes: Arc<[u8]>, codec: Codec, skip: usize },
	/// Lines copied from an already-unpacked page, hot tail, or grid.
	Lines(Vec<Line>),
}

/// Cheaply captured snapshot of a screen's scrollback and grid for off-thread
/// cancellable search. Cold pages share their compressed [`Arc<[u8]>`] buffers
/// without copying or decompressing on the UI thread.
pub struct SearchSnapshot {
	/// Total lines in history (matching `Screen::history_len()` at capture).
	history_len: usize,
	/// Pages in oldest-first order covering history and the active grid.
	pages:       Vec<SnapshotPage>,
	/// Range-row `[start, end)` intervals hidden behind multi-row lens blocks.
	hidden:      Vec<(i64, i64)>,
}

/// Whether range row `row` falls inside any sorted half-open `[start, end)`
/// hidden interval.
fn range_in_hidden(hidden: &[(i64, i64)], row: i64) -> bool {
	if hidden.is_empty() {
		return false;
	}
	let i = hidden.partition_point(|r| r.1 <= row);
	hidden.get(i).is_some_and(|r| row >= r.0 && row < r.1)
}

impl SearchSnapshot {
	/// Scans every line in the snapshot for `marker`, returning `(range_row,
	/// first_col, cols)` oldest first, or `None` if `cancel` becomes true.
	#[must_use]
	pub fn find_hits(&self, marker: &Marker, cancel: &AtomicBool) -> Option<Vec<(i64, u16, u16)>> {
		let marker = marker.clone().clamped();
		let mut out = Vec::new();
		let mut scratch = LineScratch::default();
		let mut i = 0usize;
		for page in &self.pages {
			if cancel.load(Ordering::Relaxed) {
				return None;
			}
			match page {
				SnapshotPage::Packed { bytes, codec, skip } => {
					let lines = pack::decode_packed(*codec, bytes)
						.ok()
						.filter(|lines| lines.len() == PAGE)
						.unwrap_or_else(|| vec![Line::default(); PAGE]);
					for line in lines.iter().skip(*skip) {
						let row = i as i64 - self.history_len as i64;
						i += 1;
						if line.surface.is_none() && !range_in_hidden(&self.hidden, row) {
							collect_line_hits(line, row, &marker, &mut scratch, &mut out);
						}
					}
				},
				SnapshotPage::Lines(lines) => {
					for line in lines {
						let row = i as i64 - self.history_len as i64;
						i += 1;
						if line.surface.is_none() && !range_in_hidden(&self.hidden, row) {
							collect_line_hits(line, row, &marker, &mut scratch, &mut out);
						}
					}
				},
			}
		}
		if cancel.load(Ordering::Relaxed) {
			return None;
		}
		Some(out)
	}
}

impl Screen {
	/// Marks the cells matching `marker`, replacing all existing marks; `None`
	/// clears them.
	///
	/// Marks are evaluated virtually on draw and query rather than mutating
	/// and re-packing cold scrollback pages, so setting or clearing a marker
	/// is O(1) regardless of scrollback length.
	pub fn set_marker(&mut self, marker: Option<Marker>) {
		self.touch();
		self.scroll.marker_version = self.scroll.marker_version.wrapping_add(1);
		self.scroll.marker = marker.map(Marker::clamped);
	}

	/// Whether a marker is set.
	#[must_use]
	pub const fn has_marker(&self) -> bool {
		self.scroll.marker.is_some()
	}

	/// Captures a lightweight snapshot of the active screen (and scrollback on
	/// the main screen) for off-thread cancellable search without mutating or
	/// decompressing cold pages on the calling thread.
	#[must_use]
	pub fn search_snapshot(&self) -> SearchSnapshot {
		let mut pages = Vec::new();
		let history_len = if self.alt_screen() {
			0
		} else {
			let mut len = 0;
			if let Some(deferred) = &self.scroll.deferred_history {
				len += deferred.history.len();
				deferred.history.push_snapshot_pages(&mut pages);
			}
			len += self.scroll.history.len();
			self.scroll.history.push_snapshot_pages(&mut pages);
			len
		};
		pages.push(SnapshotPage::Lines(self.grid.iter().cloned().collect()));
		SearchSnapshot { history_len, pages, hidden: self.covered_range_rows() }
	}

	/// How many matches the marker finds in the active screen's lines: the
	/// scrollback and the grid, or only the alternate grid (which has no
	/// scrollback); 0 without a marker. Lines are matched one at a time, as
	/// [`Screen::set_marker`] marks them, so adjacent matches count apart.
	#[must_use]
	pub fn marker_matches(&self) -> usize {
		let Some(marker) = &self.scroll.marker else {
			return 0;
		};
		let hidden = self.covered_range_rows();
		let history = if self.alt_screen() {
			0
		} else {
			self.history_len()
		};
		let mut count = 0;
		let mut scratch = LineScratch::default();
		let mut i = 0usize;
		let mut visit = |line: &Line| {
			let row = i as i64 - history as i64;
			i += 1;
			if line.surface.is_some() || range_in_hidden(&hidden, row) {
				return;
			}
			line_text_into(line, &mut scratch.text, &mut scratch.columns);
			if scratch.text.is_empty() {
				return;
			}
			count += marker
				.patterns
				.iter()
				.map(|(_, regex)| regex.find_iter(&scratch.text).count())
				.sum::<usize>();
		};
		if !self.alt_screen() {
			if let Some(deferred) = &self.scroll.deferred_history {
				deferred.history.visit(&mut visit);
			}
			self.scroll.history.visit(&mut visit);
		}
		self.grid.iter().for_each(visit);
		count
	}

	/// Every match of the marker in the active screen's lines, oldest first,
	/// as (range row, first column, columns): grid rows count from 0 at the
	/// top of the grid and scrollback lines from -1 (the newest) down, so a
	/// match shows at visible row `row + display_offset` (see
	/// [`Screen::display_offset`], [`Screen::scroll_display`]). Empty
	/// without a marker; lines are matched one at a time, as they are marked.
	#[must_use]
	pub fn marker_hits(&self) -> Vec<(i64, u16, u16)> {
		let Some(marker) = &self.scroll.marker else {
			return Vec::new();
		};
		let hidden = self.covered_range_rows();
		let history = if self.alt_screen() {
			0
		} else {
			self.history_len()
		};
		let mut out = Vec::new();
		let mut scratch = LineScratch::default();
		let mut i = 0usize;
		let mut visit = |line: &Line| {
			let row = i as i64 - history as i64;
			i += 1;
			if line.surface.is_none() && !range_in_hidden(&hidden, row) {
				collect_line_hits(line, row, marker, &mut scratch, &mut out);
			}
		};
		if history > 0 {
			if let Some(deferred) = &self.scroll.deferred_history {
				deferred.history.visit(&mut visit);
			}
			self.scroll.history.visit(&mut visit);
		}
		self.grid.iter().for_each(visit);
		out
	}

	/// The marks of the visible rows, as (row, column, group), oldest first.
	#[must_use]
	pub fn marked_cells(&self) -> Vec<(u16, u16, u8)> {
		let Some(marker) = &self.scroll.marker else {
			return Vec::new();
		};
		let mut out = Vec::new();
		let mut marks = Vec::new();
		let mut scratch = LineScratch::default();
		for row in 0..self.rows {
			let Some(line) = self.visible_line(row) else {
				continue;
			};
			mark_columns_into(line, marker, &mut marks, &mut scratch);
			for (col, &group) in marks.iter().enumerate() {
				if group != 0 {
					out.push((row as u16, col as u16, group));
				}
			}
		}
		out
	}
}

/// Appends every match of `marker` in `line` at range row `row` to `out`.
fn collect_line_hits(
	line: &Line,
	row: i64,
	marker: &Marker,
	scratch: &mut LineScratch,
	out: &mut Vec<(i64, u16, u16)>,
) {
	line_text_into(line, &mut scratch.text, &mut scratch.columns);
	if scratch.text.is_empty() {
		return;
	}
	for (_, regex) in &marker.patterns {
		for found in regex.find_iter(&scratch.text) {
			let mut cells = scratch
				.columns
				.iter()
				.filter(|&&(start, end, ..)| start < found.end() && end > found.start());
			let Some(&(_, _, first, width)) = cells.next() else {
				continue;
			};
			let last = cells
				.next_back()
				.map_or(first + width, |&(_, _, col, w)| col + w);
			out.push((row, first as u16, (last - first) as u16));
		}
	}
}

/// Fills `marks` with the virtual mark group (0…[`MAX_MARK_GROUP`]) of each
/// cell in `line` under `marker`, without mutating `line`.
pub(crate) fn mark_columns_into(
	line: &Line,
	marker: &Marker,
	marks: &mut Vec<u8>,
	scratch: &mut LineScratch,
) {
	let len = line.cells().len();
	marks.clear();
	marks.resize(len, 0);
	line_text_into(line, &mut scratch.text, &mut scratch.columns);
	if scratch.text.is_empty() {
		return;
	}
	for (group, regex) in &marker.patterns {
		for found in regex.find_iter(&scratch.text) {
			for &(start, end, col, width) in &scratch.columns {
				if start >= found.end() || end <= found.start() {
					continue;
				}
				for slot in &mut marks[col..(col + width).min(len)] {
					// Earlier alternatives win overlapping cells, as kitty's single
					// combined regular expression does.
					if *slot == 0 {
						*slot = *group;
					}
				}
			}
		}
	}
}

/// Populates `text` and `columns` with the row's text and, for every character
/// of it, `(byte_start, byte_end, col, width)`.
///
/// Erased cells read as one space each, the second
/// column of a wide character carries no character of its own, and the erased
/// cells trailing the row's text are dropped, as kitty does when it hands a
/// line to a marker.
fn line_text_into(line: &Line, text: &mut String, columns: &mut Vec<(usize, usize, usize, usize)>) {
	text.clear();
	columns.clear();
	let cells = line.cells();
	let mut len = cells.len();
	while len > 0 {
		let cell = &cells[len - 1];
		if cell.width() == Width::Spacer || (cell.ch() == '\0' && !cell.has_extra()) {
			len -= 1;
			continue;
		}
		break;
	}
	let mut col = 0;
	while col < len {
		let cell = &cells[col];
		if cell.width() == Width::Spacer {
			// The second column of a wide character: no character of its own.
			col += 1;
			continue;
		}
		if let Some(block) = cell.multicell()
			&& !block.is_origin()
		{
			// The rest of an OSC 66 block holds no text of its own; the origin
			// carries the whole block.
			col += 1;
			continue;
		}
		let width = match cell.multicell() {
			Some(block) => usize::from(block.cells_wide()),
			None
				if cell.width() == Width::Wide
					&& cells
						.get(col + 1)
						.is_some_and(|next| next.width() == Width::Spacer) =>
			{
				2
			},
			None => 1,
		};
		let start = text.len();
		text.push(if cell.ch() == '\0' { ' ' } else { cell.ch() });
		if let Some(extra) = line.extra(col) {
			text.push_str(extra);
		}
		columns.push((start, text.len(), col, width));
		col += width;
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::config::Config;

	/// A `cols`×2 screen fed `input`.
	fn screen(cols: u16, input: &str) -> Screen {
		let mut screen = Screen::new(cols, 2);
		screen.feed(input.as_bytes());
		screen
	}

	#[test]
	fn marks_cells_matching_a_regular_expression() {
		let mut s = screen(10, "abaa\r\nxyxyx");
		s.set_marker(Some(Marker::regex("a", 3).unwrap()));
		assert_eq!(s.marked_cells(), [(0, 0, 3), (0, 2, 3), (0, 3, 3)]);
		assert!(s.has_marker());
		s.set_marker(None);
		assert_eq!(s.marked_cells(), []);
		assert!(!s.has_marker());
	}

	#[test]
	fn counts_matches_through_the_scrollback() {
		let mut s = screen(10, "aa\r\nba\r\nxx\r\nna");
		assert_eq!(s.marker_matches(), 0);
		s.set_marker(Some(Marker::text("a", 1).unwrap()));
		// Two lines scrolled into history, two on the grid; adjacent matches
		// count apart even though their cells form one marked run.
		assert_eq!(s.marker_matches(), 4);
		s.feed(b"\x1b[?1049h\x1b[2J\x1b[Hxa");
		s.set_marker(Some(Marker::text("a", 1).unwrap()));
		assert_eq!(s.marker_matches(), 1);
	}

	#[test]
	fn hits_carry_their_range_row_and_columns() {
		let mut s = screen(10, "a moo\r\nmoo\r\nx\r\nmoo moo");
		assert_eq!(s.marker_hits(), []);
		s.set_marker(Some(Marker::text("moo", 1).unwrap()));
		// Two lines in the scrollback (-2, -1), two on the grid (0, 1).
		assert_eq!(s.marker_hits(), [(-2, 2, 3), (-1, 0, 3), (1, 0, 3), (1, 4, 3)]);
		// A wide character counts both of its columns.
		let mut s = screen(10, "中moo");
		s.set_marker(Some(Marker::text("中m", 1).unwrap()));
		assert_eq!(s.marker_hits(), [(0, 0, 3)]);
	}

	#[test]
	fn marks_literal_text_with_and_without_case() {
		let mut s = screen(10, "Moo moo");
		s.set_marker(Some(Marker::text("moo", 1).unwrap()));
		assert_eq!(s.marked_cells(), [(0, 4, 1), (0, 5, 1), (0, 6, 1)]);
		s.set_marker(Some(Marker::itext("moo", 2).unwrap()));
		assert_eq!(s.marked_cells(), [
			(0, 0, 2),
			(0, 1, 2),
			(0, 2, 2),
			(0, 4, 2),
			(0, 5, 2),
			(0, 6, 2)
		]);
	}

	#[test]
	fn marks_whole_wide_characters() {
		let mut s = screen(20, "テスト世界");
		s.set_marker(Some(Marker::regex("テ", 3).unwrap()));
		assert_eq!(s.marked_cells(), [(0, 0, 3), (0, 1, 3)]);
		s.set_marker(Some(Marker::regex("世", 3).unwrap()));
		assert_eq!(s.marked_cells(), [(0, 6, 3), (0, 7, 3)]);
		s.set_marker(Some(Marker::text("世界", 3).unwrap()));
		assert_eq!(s.marked_cells(), [(0, 6, 3), (0, 7, 3), (0, 8, 3), (0, 9, 3)]);
	}

	#[test]
	fn runs_split_on_the_mark_group() {
		let mut s = screen(8, "ab");
		s.set_marker(Some(Marker::text("b", 2).unwrap()));
		let runs = s.runs(0);
		assert_eq!(
			runs
				.iter()
				.map(|run| (run.text.as_str(), run.mark))
				.collect::<Vec<_>>(),
			[("a", 0), ("b", 2)]
		);
	}

	#[test]
	fn marks_are_clamped_to_the_three_groups() {
		let mut s = screen(8, "ab");
		s.set_marker(Some(Marker::text("b", 9).unwrap()));
		assert_eq!(s.marked_cells(), [(0, 1, MAX_MARK_GROUP)]);
	}

	#[test]
	fn scroll_to_mark_walks_marked_lines() {
		let config = Config { scrollback_lines: 10, ..Config::default() };
		let mut s = Screen::with_config(5, 5, config);
		for i in 0..15 {
			s.feed(format!("{i}\r\n").as_bytes());
		}
		s.set_marker(Some(Marker::regex(r"\d+", 3).unwrap()));
		for offset in 1..=10 {
			assert!(s.scroll_to_mark(0, true));
			assert_eq!(s.display_offset(), offset);
		}
		assert!(!s.scroll_to_mark(0, true));
		for offset in 1..=10 {
			assert!(s.scroll_to_mark(0, false));
			assert_eq!(s.display_offset(), 10 - offset);
		}
		assert!(!s.scroll_to_mark(0, false));
	}

	#[test]
	fn scroll_to_mark_needs_a_marker_and_a_scrollback() {
		let mut s = Screen::new(5, 5);
		for i in 0..15 {
			s.feed(format!("{i}\r\n").as_bytes());
		}
		assert!(!s.scroll_to_mark(0, true));
		s.feed(b"\x1b[?1049h");
		s.set_marker(Some(Marker::regex(r"\d+", 1).unwrap()));
		assert!(!s.scroll_to_mark(0, true), "the alternate screen has no scrollback");
	}

	#[test]
	fn search_snapshot_matches_sync_hits_and_honors_cancel() {
		let config = Config { scrollback_lines: 1000, ..Config::default() };
		let mut s = Screen::with_config(20, 4, config);
		for i in 0..400 {
			let tag = if i % 37 == 0 { "needle" } else { "straw" };
			s.feed(format!("row {i} {tag}\r\n").as_bytes());
		}
		let marker = Marker::itext("NEEDLE", 1).unwrap();
		s.set_marker(Some(marker.clone()));
		let expected = s.marker_hits();
		let snap = s.search_snapshot();
		let cancel = AtomicBool::new(false);
		assert_eq!(snap.find_hits(&marker, &cancel), Some(expected));
		cancel.store(true, Ordering::Relaxed);
		assert_eq!(snap.find_hits(&marker, &cancel), None);
	}
}
