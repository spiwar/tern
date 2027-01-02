//! The code painter draws the visible rows of a [`Frame`].
//!
//! One painted element draws row fills (current line, find marks, the
//! selection's other occurrences, selections, bracket
//! boxes, indent guides, the goto flash, fold placeholder chips), glyphs
//! pinned to the cell grid (a bracket fold's closer text after its chip
//! too), underlines, the primary caret's trails and
//! pulses, carets in the host's shape (the primary's box mid-glide), the
//! drop caret of dragged text — and the gutter (line numbers at a fixed x,
//! the git lane, fold chevrons).
//!
//! Glyphs never go through per-row shaping.
//!
//! Each distinct grapheme cluster
//! is laid out once at the current font ([`Clusters`]'s arena, ASCII by
//! table) and a row's glyphs are those clusters placed at their cells, so
//! code needs no ligatures and a row costs a table lookup per cluster. A
//! row keeps its placed glyphs (atlas key, device-pixel pen, ink) until its
//! text, the device scale, the sub-pixel phase of its origin, the pen
//! snapping (`-stencil-text-snap`) or the theme changes; scrolling
//! vertically reuses them, and a keystroke re-places one row. Every scratch
//! buffer lives in the frame and is cleared, not reallocated: steady-state
//! painting allocates nothing.
//!
//! Colors come from custom properties at paint time (`--ed-*`, `--tk-*`,
//! `--tv-m1`/`--tv-m2`), re-parsed only when their text changes, so themes
//! and stylesheet hot-patches restyle the view with no rebuild.

use std::{cell::RefCell, rc::Rc};

use smallvec::SmallVec;
use stencil_hash::HashMap;
use stencil_highlight::Token;
use stencil_kit::caret::{self, CaretShape};
use stencil_ui::{
	ComputedStyle, PaintCx, Painted, VarColor,
	color::Rgba,
	css::{Property, Value},
	gfx,
	style::{font_smoothing, text_snap, text_style},
	text::{
		self, FontSmoothing, GlyphMask, GlyphRun, InlineItem, LineHeight, Paragraph, ParagraphStyle,
		TextSnap, TextStyle, WhiteSpace,
	},
};

use super::{
	LineNumberMode, WhitespaceMode,
	cells::{
		Clusters, advance, control_picture, has_ligature_candidate, is_blank, is_ligature_byte, width,
	},
	find::SCOPE_FADE,
};

/// The mono cell at the current font size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
	/// Font size as painted (window px: the view's size times its zoom).
	pub font: f32,
	/// Cell width (the face's advance in px).
	pub w:    f32,
	/// Row height (px).
	pub h:    f32,
}

/// Ink slots: plain text, the nineteen tokens, then the view's own.
pub mod ink {
	/// Plain text (`--ed-fg`).
	pub const FG: u8 = 0;
	/// Control pictures and selected trailing whitespace (`--ed-dim`).
	pub const DIM: u8 = 20;
	/// Line numbers (`--ed-num`).
	pub const NUM: u8 = 21;
	/// The current line's number (`--ed-num-cur`).
	pub const NUM_CUR: u8 = 22;
	/// Invalid-byte underlines (`--ed-bad`).
	pub const BAD: u8 = 23;
	/// Deleted lines shown inline (`--ed-ghost`).
	pub const GHOST: u8 = 24;
	/// Inline inlay hints (`--ed-inlay-fg`).
	pub const INLAY: u8 = 25;
	/// Inline git blame annotation (`--ed-blame`).
	pub const BLAME: u8 = 26;
	/// Gutter git blame text (`--ed-blame-gutter`).
	pub const BLAME_GUTTER: u8 = 27;
	/// Hex view: null bytes (`--ed-hex-null`).
	pub const HEX_NULL: u8 = 28;
	/// Hex view: ASCII control bytes (`--ed-hex-control`).
	pub const HEX_CONTROL: u8 = 29;
	/// Hex view: bytes outside ASCII (`--ed-hex-high`).
	pub const HEX_HIGH: u8 = 30;
	/// Number of ink slots.
	pub const COUNT: usize = 31;
}

/// The ink of a highlight token.
pub const fn token_ink(token: Token) -> u8 {
	match token {
		Token::Comment => 1,
		Token::Keyword => 2,
		Token::Function => 3,
		Token::Variable => 4,
		Token::String => 5,
		Token::Number => 6,
		Token::Type => 7,
		Token::Operator => 8,
		Token::Punctuation => 9,
		Token::Inserted => 10,
		Token::Deleted => 11,
		Token::DocComment => 12,
		Token::Macro => 13,
		Token::Property => 14,
		Token::Escape => 15,
		Token::Constant => 16,
		Token::Tag => 17,
		Token::Heading => 18,
		Token::Link => 19,
	}
}

/// Custom properties of the inks, by slot.
const INK_VARS: [&str; ink::COUNT] = [
	"--ed-fg",
	"--tk-comment",
	"--tk-keyword",
	"--tk-function",
	"--tk-variable",
	"--tk-string",
	"--tk-number",
	"--tk-type",
	"--tk-operator",
	"--tk-punct",
	"--tk-inserted",
	"--tk-deleted",
	"--tk-doc",
	"--tk-macro",
	"--tk-property",
	"--tk-escape",
	"--tk-constant",
	"--tk-tag",
	"--tk-heading",
	"--tk-link",
	"--ed-dim",
	"--ed-num",
	"--ed-num-cur",
	"--ed-bad",
	"--ed-ghost",
	"--ed-inlay-fg",
	"--ed-blame",
	"--ed-blame-gutter",
	"--ed-hex-null",
	"--ed-hex-control",
	"--ed-hex-high",
];

/// Fill slots.
mod fill {
	/// The current line.
	pub const LINE: usize = 0;
	/// Selections.
	pub const SEL: usize = 1;
	/// Find marks.
	pub const MARK: usize = 2;
	/// The current find match.
	pub const HIT: usize = 3;
	/// Bracket boxes.
	pub const BRACKET: usize = 4;
	/// Indent guides.
	pub const GUIDE: usize = 5;
	/// The goto flash.
	pub const FLASH: usize = 6;
	/// Carets.
	pub const CARET: usize = 7;
	/// The copy flash over selections.
	pub const COPIED: usize = 8;
	/// Git: added lines.
	pub const GIT_ADD: usize = 9;
	/// Git: modified lines.
	pub const GIT_MOD: usize = 10;
	/// Git: deleted lines.
	pub const GIT_DEL: usize = 11;
	/// Inline diff: an added line's tint.
	pub const TINT_ADD: usize = 12;
	/// Inline diff: a modified line's tint.
	pub const TINT_MOD: usize = 13;
	/// Inline diff: a deleted line's tint.
	pub const TINT_DEL: usize = 14;
	/// Inline diff: changed words of a modified line.
	pub const WORD_MOD: usize = 15;
	/// Inline diff: changed words of a deleted line.
	pub const WORD_DEL: usize = 16;
	/// Diagnostics: error squiggles (then warning, info, hint: by severity
	/// code).
	pub const DIAG: usize = 17;
	/// The ⌘-hovered link's underline.
	pub const LINK: usize = 21;
	/// The drop caret of dragged text.
	pub const DROP: usize = 22;
	/// Fold chevrons and the placeholder's dots.
	pub const FOLD: usize = 23;
	/// The fold placeholder chip.
	pub const FOLD_BG: usize = 24;
	/// The selection's other occurrences.
	pub const OCCUR: usize = 25;
	/// Atom pills: images (then videos, text, audio: by kind code).
	pub const ATOM: usize = 26;
	/// Snippet tabstop outline: active stop.
	pub const SNIPPET_ACTIVE: usize = 30;
	/// Snippet tabstop outline: remaining stop.
	pub const SNIPPET_STOP: usize = 31;
	/// Sticky Scroll header backdrop.
	pub const STICKY_BG: usize = 32;
	/// Sticky Scroll hovered row fill.
	pub const STICKY_HOVER: usize = 33;
	/// Sticky Scroll bottom hairline.
	pub const STICKY_LINE: usize = 34;
	/// Gutter runnable play triangle (`▶`).
	pub const RUN: usize = 35;
	/// Gutter runnable hover pill.
	pub const RUN_HOVER: usize = 36;
	/// Inline inlay hint pill background (`--ed-inlay-bg`).
	pub const INLAY_BG: usize = 37;
	/// Vertical column rulers / wrap guides (`--ed-ruler`).
	pub const RULER: usize = 38;
	/// Blame gutter: recent commit heat color (`--ed-blame-new`).
	pub const BLAME_NEW: usize = 39;
	/// Blame gutter: old commit heat color (`--ed-blame-old`).
	pub const BLAME_OLD: usize = 40;
	/// Blame gutter: uncommitted local line color (`--ed-blame-local`).
	pub const BLAME_LOCAL: usize = 41;
	/// The inline AI band over its range (`--ed-ai-lane`).
	pub const AI_LANE: usize = 42;
	/// The band where the answer hasn't reached (`--ed-ai-lane-wait`).
	pub const AI_LANE_WAIT: usize = 43;
	/// Number of fill slots.
	pub const COUNT: usize = 44;
}

/// Custom properties of the fills, by slot.
const FILL_VARS: [&str; fill::COUNT] = [
	"--ed-line",
	"--ed-sel",
	"--ed-mark",
	"--ed-hit",
	"--ed-bracket",
	"--ed-guide",
	"--ed-flash",
	"--ed-caret",
	"--ed-copied",
	"--ed-git-add",
	"--ed-git-mod",
	"--ed-git-del",
	"--ed-git-add-bg",
	"--ed-git-mod-bg",
	"--ed-git-del-bg",
	"--ed-git-mod-word",
	"--ed-git-del-word",
	"--ed-diag-error",
	"--ed-diag-warn",
	"--ed-diag-info",
	"--ed-diag-hint",
	"--ed-link",
	"--ed-drop",
	"--ed-fold",
	"--ed-fold-bg",
	"--ed-occur",
	"--ed-atom-image",
	"--ed-atom-video",
	"--ed-atom-text",
	"--ed-atom-audio",
	"--ed-snippet-active",
	"--ed-snippet-stop",
	"--ed-sticky-bg",
	"--ed-sticky-hover",
	"--ed-sticky-line",
	"--ed-run",
	"--ed-run-hover",
	"--ed-inlay-bg",
	"--ed-ruler",
	"--ed-blame-new",
	"--ed-blame-old",
	"--ed-blame-local",
	"--ed-ai-lane",
	"--ed-ai-lane-wait",
];

/// Git marker: added lines.
pub const GIT_ADD: u8 = 1;
/// Git marker: modified lines.
pub const GIT_MOD: u8 = 2;
/// Git marker: lines deleted above the row.
pub const GIT_DEL: u8 = 3;
/// Git marker: a deleted line shown inline (a phantom row).
pub const GIT_PHANTOM: u8 = 4;
/// Git lane: the inline AI band over a row of its range the answer reached.
pub const GIT_AI: u8 = 5;
/// Git lane: the inline AI band where no answer reached yet.
pub const GIT_AI_WAIT: u8 = 6;
/// Inline diff tint: an added line.
pub const TINT_ADD: u8 = 1;
/// Inline diff tint: a modified line.
pub const TINT_MOD: u8 = 2;
/// Inline diff tint: a deleted line (a phantom row).
pub const TINT_DEL: u8 = 3;
/// Phantom row kind: a git-deleted base line.
pub const PHANTOM_GIT: u8 = 0;
/// Phantom row kind: a multi-line ghost-text completion continuation line.
pub const PHANTOM_COMPLETION: u8 = 1;
/// Phantom row kind: an inline-AI deleted line preview.
pub const PHANTOM_AI_DEL: u8 = 2;
/// Phantom row kind: an inline-AI inserted line preview.
pub const PHANTOM_AI_ADD: u8 = 3;
/// Phantom row kind: blank spacing room (e.g. a finger's hunk bar).
pub const PHANTOM_ROOM: u8 = 4;
/// Width of the git lane (px).
pub const GIT_LANE: f32 = 3.0;
/// Fold lane: a foldable line's ▾ (shown while the pointer is over the
/// gutter).
pub const FOLD_OPEN: u8 = 1;
/// Fold lane: a folded line's ▸.
pub const FOLD_SHUT: u8 = 2;
/// Cells between a folded line's end and its placeholder chip.
pub const CHIP_GAP: f32 = 0.5;
/// Width of the placeholder chip (cells).
pub const CHIP_COLS: f32 = 2.0;
/// Display columns from a folded line's end to the closer text after its
/// chip: the chip's gap, the chip, and a gap again.
pub const CLOSER_COL: u32 = 3;
/// Corner radius of find marks (px).
const MARK_RADIUS: f32 = 2.0;
/// The opacity of a [`Row::fade`] row's text.
const FADE_ALPHA: f32 = 0.4;
/// How long the goto flash lasts (ms).
pub const FLASH_MS: f64 = 600.0;
/// How long the copy flash lasts (ms).
pub const COPIED_MS: f64 = 950.0;
/// Space before the line numbers, at the block's edge (cells).
pub const GUTTER_LEAD: u32 = 2;
/// Space between the line numbers and the text (cells): half a cell of air,
/// the git lane, the fold lane (one cell), a cell before the text.
pub const GUTTER_PAD: u32 = 3;
/// Fewest digit cells the numbers column takes, so short files keep a
/// stable column and the text does not shift at line 10 or 100.
pub const GUTTER_MIN_DIGITS: u32 = 3;

/// The gutter's width in cells for a document of `lines` lines: the lead,
/// the numbers column sized to the digit count, the marker gap.
pub const fn gutter_cols(lines: usize) -> u32 {
	let mut digits = 1;
	let mut n = if lines == 0 { 1 } else { lines };
	while n >= 10 {
		n /= 10;
		digits += 1;
	}
	let digits = if digits < GUTTER_MIN_DIGITS {
		GUTTER_MIN_DIGITS
	} else {
		digits
	};
	GUTTER_LEAD + digits + GUTTER_PAD
}

/// The git lane's left edge from the gutter's left edge (px), for a gutter
/// of `gutter` cells of width `cell`: half a cell right of the numbers (a
/// view without a gutter has none: 0 cells).
pub fn git_lane_x(gutter: u32, cell: f32) -> f32 {
	gutter.saturating_sub(GUTTER_PAD) as f32 * cell + (cell * 0.5).round()
}

/// The fold lane's left edge from the gutter's left edge (px): the cell
/// after the numbers' half cell of air and the git lane, one cell wide.
pub fn fold_lane_x(gutter: u32, cell: f32) -> f32 {
	gutter.saturating_sub(GUTTER_PAD - 1) as f32 * cell
}

/// The runnable play-button (`▶`) lane's left edge from the gutter's left edge
/// (px), nestled in the leading gutter space before line numbers.
pub fn run_lane_x(cell: f32) -> f32 {
	cell * 0.25
}

/// Width of the runnable play-button hit target (px).
pub fn run_lane_w(cell: f32) -> f32 {
	cell * 1.5
}

/// A placed glyph of a row.
#[derive(Clone, Copy, Debug)]
struct Placed {
	/// Atlas key.
	key: u64,
	/// Integer device-pixel pen from the row origin's device pixel.
	pen: f32,
	/// Offset from the baseline.
	y:   f32,
	/// Ink slot.
	ink: u8,
}

/// One inline inlay hint positioned on a [`Row`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowInlay {
	/// Index in the view's sorted hint list (also disambiguates equal anchors).
	pub(crate) index: usize,
	/// Logical display column where the hint is anchored.
	pub col:          u32,
	/// Width of the hint in monospace cells.
	pub width:        u32,
	/// Rendered hint label text.
	pub text:         String,
	/// Hint kind code (`1` = type, `2` = parameter, `0` = other).
	pub kind:         u8,
}

/// One visible (or overscanned) row: its text and what the view computed
/// for it; the painter places its glyphs.
#[derive(Debug, Default)]
pub struct Row {
	/// Document line.
	pub line:         usize,
	/// Row within the line (wrap).
	pub sub:          u32,
	/// First byte of `text` in the line.
	pub byte0:        usize,
	/// Logical column of `byte0` (tab stops count from the line's start).
	pub col0:         u32,
	/// Display column `text` starts at (continuation indent, or the
	/// window's start for long lines).
	pub x0:           u32,
	/// The row's text (a window of it for long lines), IME composition
	/// spliced in.
	pub text:         String,
	/// Token spans `(ink, start, end)` in `text`, in order.
	pub spans:        SmallVec<[(u8, u32, u32); 16]>,
	/// Bytes of `text` where leading indentation ends.
	pub leading:      u32,
	/// Bytes of `text` from which the line's trailing whitespace starts.
	pub trailing:     u32,
	/// Inline color swatches detected on this row.
	pub swatches:     SmallVec<[crate::swatch::ColorSwatch; 4]>,
	/// Gutter blame hunk label (non-empty on hunk start rows when gutter blame
	/// is active).
	pub blame_label:  String,
	/// Gutter blame age tint `(heat 0.0..=1.0, uncommitted)` for this row.
	pub blame_heat:   Option<(f32, bool)>,
	/// An IME composition in `text`: its byte range (underlined).
	pub preedit:      Option<(u32, u32)>,
	/// Inline ghost-text suffix in `text`: its byte range (muted ghost ink).
	pub ghost_inline: Option<(u32, u32)>,
	/// U+FFFD in `text` marks invalid bytes (underlined).
	pub lossy:        bool,
	/// Indent guide levels to draw.
	pub guides:       u16,
	/// The text is a window of a long line around the horizontal scroll
	/// (refilled when the scroll leaves it).
	pub window:       bool,
	/// Git marker: 0 none, [`GIT_ADD`], [`GIT_MOD`], [`GIT_DEL`] (lines
	/// were deleted above this row), [`GIT_PHANTOM`], or the inline AI band
	/// ([`GIT_AI`], [`GIT_AI_WAIT`]).
	pub git:          u8,
	/// A phantom row: phantom `k` shown above `line` (an inline diff,
	/// inline-AI preview, or ghost continuation), not part of the text;
	/// `None`: the line's text.
	pub ghost:        Option<u32>,
	/// Kind of phantom row when [`Self::ghost`] is `Some`: [`PHANTOM_GIT`],
	/// [`PHANTOM_COMPLETION`], [`PHANTOM_AI_DEL`], [`PHANTOM_AI_ADD`] or
	/// [`PHANTOM_ROOM`].
	pub phantom_kind: u8,
	/// Fold lane: 0 none, [`FOLD_OPEN`] or [`FOLD_SHUT`] (a line's first
	/// row).
	pub fold:         u8,
	/// Runnable play button (`▶`) shown in the leading gutter lane.
	pub runnable:     bool,
	/// The fold placeholder chip after a folded line's end: the display
	/// column of the end (the line's last row).
	pub chip:         Option<u32>,
	/// A bracket fold's closer line, trimmed, painted after the chip (from
	/// [`CLOSER_COL`] past the end); empty for none.
	pub closer:       String,
	/// Token spans `(ink, start, end)` in `closer`, in order.
	pub closer_spans: SmallVec<[(u8, u32, u32); 4]>,
	/// Inline diff tint: 0 none, [`TINT_ADD`], [`TINT_MOD`], [`TINT_DEL`].
	pub tint:         u8,
	/// The text is drawn faded: an original line a streaming inline AI
	/// answer has not reached.
	pub fade:         bool,
	/// Changed words (inline diff): display-column ranges.
	pub words:        SmallVec<[(u32, u32); 2]>,
	/// Selected display-column ranges; `true`: runs past the line's end.
	pub sel:          SmallVec<[(u32, u32, bool); 2]>,
	/// Text in the search scope ([`crate::find::FindBar::scope`]), as
	/// display-column ranges.
	pub scope:        SmallVec<[(u32, u32); 1]>,
	/// Find marks: display-column ranges; `true`: the current match.
	pub marks:        SmallVec<[(u32, u32, bool); 4]>,
	/// The selection's other occurrences: display-column ranges.
	pub occur:        SmallVec<[(u32, u32); 2]>,
	/// Diagnostic squiggles: display-column ranges and the severity code
	/// ([`super::Severity`]).
	pub diags:        SmallVec<[(u32, u32, u8); 1]>,
	/// Highest diagnostic severity on this line for the gutter indicator
	/// (`0`: none, `1`: error, `2`: warn, `3`: info, `4`: hint).
	pub diag_gutter:  u8,
	/// Inline inlay hints anchored on this row, sorted by logical column.
	pub inlays:       SmallVec<[RowInlay; 2]>,
	/// Cells occupied by hints before the window of a long line.
	pub inlay_prefix: u32,
	/// Right edge in cells of a hinted row, including any off-window text.
	pub hinted_end:   u32,
	/// Atom pills: display-column ranges and the kind code
	/// ([`super::AtomKind::code`]).
	pub atoms:        SmallVec<[(u32, u32, u8); 1]>,
	/// Snippet tabstop pills: display-column ranges and whether active.
	pub snippets:     SmallVec<[(u32, u32, bool); 4]>,
	/// Whether the text changed since the glyphs were placed.
	pub dirty:        bool,
	/// Placed glyphs.
	glyphs:           Vec<Placed>,
	/// What the glyphs were placed for: (scale, origin phase, epoch, pen
	/// snapping, ligatures).
	placed:           Option<(u32, u32, u64, TextSnap, bool)>,
}

/// Text bytes a new row reserves: rows are pooled and refilled with
/// whichever line scrolls in, so each would otherwise grow (allocate) the
/// first few times a longer line lands in it, well into steady scrolling.
const ROW_TEXT: usize = 256;
/// Token spans a new row reserves (see [`ROW_TEXT`]).
const ROW_SPANS: usize = 64;

impl Row {
	/// An empty row sized for typical code lines (see [`ROW_TEXT`]); unlike
	/// `Row::default()`, refilling it rarely allocates.
	pub fn sized() -> Self {
		let mut spans = SmallVec::new();
		spans.reserve_exact(ROW_SPANS);
		Self { text: String::with_capacity(ROW_TEXT), spans, ..Self::default() }
	}

	/// Resets the row for new content, keeping its buffers' capacity.
	pub fn clear(&mut self) {
		self.text.clear();
		self.spans.clear();
		self.sel.clear();
		self.scope.clear();
		self.marks.clear();
		self.occur.clear();
		self.diags.clear();
		self.diag_gutter = 0;
		self.inlays.clear();
		self.inlay_prefix = 0;
		self.hinted_end = 0;
		self.atoms.clear();
		self.snippets.clear();
		self.preedit = None;
		self.ghost_inline = None;
		self.lossy = false;
		self.leading = 0;
		self.trailing = 0;
		self.swatches.clear();
		self.blame_label.clear();
		self.blame_heat = None;
		self.guides = 0;
		self.window = false;
		self.git = 0;
		self.ghost = None;
		self.phantom_kind = PHANTOM_GIT;
		self.fold = 0;
		self.runnable = false;
		self.chip = None;
		self.closer.clear();
		self.closer_spans.clear();
		self.tint = 0;
		self.fade = false;
		self.words.clear();
		self.dirty = true;
		self.placed = None;
	}

	/// The visual start of each hint, in display order even at a shared anchor.
	pub(crate) fn inlay_positions(&self) -> impl Iterator<Item = (u32, &RowInlay)> {
		let mut shift = self.inlay_prefix;
		self.inlays.iter().map(move |hint| {
			let start = hint.col + shift;
			shift += hint.width;
			(start, hint)
		})
	}

	/// Maps a logical display column to its visual display column for glyphs
	/// and text starting at `logical` (hints anchored at `<= logical` shift
	/// the glyph right).
	#[must_use]
	pub fn visual_col_glyph(&self, logical: u32) -> u32 {
		let mut shift = self.inlay_prefix;
		for h in &self.inlays {
			if h.col <= logical {
				shift += h.width;
			} else {
				break;
			}
		}
		logical + shift
	}

	/// Maps a logical display column to its visual display column for carets
	/// and selection endpoints (a caret at a hint's anchor stays immediately
	/// before the hint).
	#[must_use]
	pub fn visual_col_caret(&self, logical: u32) -> u32 {
		let mut shift = self.inlay_prefix;
		for h in &self.inlays {
			if h.col < logical {
				shift += h.width;
			} else {
				break;
			}
		}
		logical + shift
	}

	/// Maps a visual fractional column (from pointer hit-testing) back to the
	/// logical column on this row.
	#[must_use]
	pub fn logical_col(&self, visual: f64) -> f64 {
		let mut shift = self.inlay_prefix;
		for h in &self.inlays {
			let start = f64::from(h.col + shift);
			let end = start + f64::from(h.width);
			if visual < start {
				break;
			}
			if visual < end {
				return f64::from(h.col);
			}
			shift += h.width;
		}
		(visual - f64::from(shift)).max(0.0)
	}
}

/// Visual spans of the source cells in `a..b`, excluding every hint.
/// Taking the hint slice separately lets marks append directly to the row.
pub(crate) fn source_cells(
	hints: &[RowInlay],
	mut shift: u32,
	mut a: u32,
	b: u32,
) -> impl Iterator<Item = (u32, u32)> {
	hints
		.iter()
		.take_while(move |h| h.col < b)
		.map(|h| (h.col, h.width))
		.chain(std::iter::once((b, 0)))
		.filter_map(move |(col, width)| {
			let span = (a < col).then_some((a + shift, col + shift));
			a = a.max(col);
			shift += width;
			span
		})
}

/// The ink of byte `at` of a text with token spans `spans` (in order),
/// advancing `span` through them.
fn ink_in(spans: &[(u8, u32, u32)], at: u32, span: &mut usize) -> u8 {
	while let Some(&(_, _, end)) = spans.get(*span) {
		if end > at {
			break;
		}
		*span += 1;
	}
	match spans.get(*span) {
		Some(&(ink, start, _)) if start <= at => ink,
		_ => ink::FG,
	}
}

/// A caret: visual row and display column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caret {
	/// Visual row.
	pub row: u64,
	/// Display column.
	pub col: u32,
}

/// What the painter draws, shared between the view (which updates it) and
/// its painter.
#[derive(Default)]
pub struct Frame {
	/// The cell; nothing paints before it is measured.
	pub metrics:        Option<Metrics>,
	/// Rows in visual order, starting at visual row `first`.
	pub rows:           Vec<Row>,
	/// Visual row of `rows[0]`.
	pub first:          u64,
	/// y of visual row `first` from the content box's top (px; negative
	/// when it is above the viewport).
	pub top:            f64,
	/// Horizontal scroll (px, on device pixels).
	pub scroll_x:       f32,
	/// Tab stops every this many cells.
	pub tab:            u32,
	/// Gutter width in cells (0: no gutter; see [`gutter_cols`]): the
	/// numbers end [`GUTTER_PAD`] cells before the text.
	pub gutter:         u32,
	/// Leftmost cells of the gutter reserved for the blame lane (0 when off).
	pub blame_cols:     u32,
	/// Line number display mode (`Off`, `Absolute`, `Relative`, `Hybrid`).
	pub line_numbers:   LineNumberMode,
	/// 0-based document line of the primary caret (for relative/hybrid numbers).
	pub primary_line:   usize,
	/// Whitespace rendering mode.
	pub whitespace:     WhitespaceMode,
	/// Vertical column rulers / wrap guides (display columns).
	pub rulers:         SmallVec<[u32; 4]>,
	/// Whether programming font ligatures are enabled.
	pub ligatures:      bool,
	/// Inline git blame annotation `(visual_row, start_col, text)` on the
	/// primary caret's line.
	pub inline_blame:   Option<(u64, u32, String)>,
	/// Added to every line number (0: document line `n` shows `n + 1`; an
	/// inline view numbering its lines from a host's first number).
	pub number_offset:  isize,
	/// Document lines showing a caret (numbers in the current ink).
	pub current:        SmallVec<[usize; 4]>,
	/// Visual rows filled as the current line (focused, nothing selected).
	pub lines:          SmallVec<[u64; 4]>,
	/// Carets; the first is the primary.
	pub carets:         Vec<Caret>,
	/// The carets' shape (`None`: the editor's bar).
	pub shape:          Option<CaretShape>,
	/// How far the blink has hidden the carets (0 shown, 1 hidden; between
	/// while a smooth blink fades).
	pub blink:          f32,
	/// The primary caret mid-glide: the caret it glides to and the box it
	/// shows now, in text px from the top of visual row `fx_row` (x from
	/// column 0, before horizontal scroll).
	pub glide:          Option<(Caret, gfx::Rect)>,
	/// The primary caret's trails and pulses this frame, in the same px.
	pub fx:             Vec<caret::Shape>,
	/// The visual row `glide` and `fx` count y from.
	pub fx_row:         u64,
	/// The view has keyboard focus in a focused window (else carets are
	/// dimmed or outlined and no line is current).
	pub focused:        bool,
	/// Bracket boxes: (visual row, display column, columns).
	pub brackets:       SmallVec<[(u64, u32, u32); 2]>,
	/// The link under the pointer with ⌘ held, underlined: (visual row,
	/// display column, end column) per row it spans.
	pub link:           SmallVec<[(u64, u32, u32); 2]>,
	/// Where dragged text would drop (a steady bar in `--ed-drop`).
	pub drop:           Option<Caret>,
	/// Cells per indent level (indent guides).
	pub unit:           u32,
	/// The goto flash: document line and start time (ms).
	pub flash:          Option<(usize, f64)>,
	/// The copy flash's end time (ms).
	pub copied:         f64,
	/// The find marks fade out until this time (ms; 0: not fading).
	pub marks_fade:     f64,
	/// Bumped when every row must re-place its glyphs (font, theme).
	pub epoch:          u64,
	/// Pinned Sticky Scroll scope header row buffers (reused across scrolls).
	pub sticky:         Vec<crate::sticky::StickyRow>,
	/// Number of active Sticky Scroll rows in `sticky`.
	pub sticky_len:     usize,
	/// Document version the active Sticky Scroll rows were filled from.
	pub sticky_version: u64,
	/// Index in `sticky[..sticky_len]` under the pointer, if any.
	pub sticky_hover:   Option<usize>,
	/// Document line whose gutter runnable `▶` button is under the pointer.
	pub runnable_hover: Option<usize>,
	/// Paint-side caches.
	cache:              Cache,
}

impl Frame {
	/// Forgets every placed glyph and cached cluster (new font or size).
	pub fn invalidate(&mut self) {
		self.epoch += 1;
		self.cache.clusters.clear();
		self.cache.style = None;
	}

	/// The index in `rows` of visual row `row`.
	pub fn index(&self, row: u64) -> Option<usize> {
		let i = row.checked_sub(self.first)? as usize;
		(i < self.rows.len()).then_some(i)
	}
}

/// Clusters laid out once at the current font.
struct ClusterCache {
	/// Laid-out clusters.
	arena: Vec<SmallVec<[GlyphRun; 1]>>,
	/// ASCII clusters: arena index + 1 (0: not yet laid out).
	ascii: [u32; 128],
	/// Other clusters by text.
	other: HashMap<Box<str>, u32>,
}

impl Default for ClusterCache {
	fn default() -> Self {
		Self { arena: Vec::new(), ascii: [0; 128], other: HashMap::default() }
	}
}

impl ClusterCache {
	/// Forgets everything.
	fn clear(&mut self) {
		self.arena.clear();
		self.ascii = [0; 128];
		self.other.clear();
	}

	/// The arena index of `cluster` laid out in `style`.
	fn get(&mut self, fonts: &mut text::FontSystem, style: &TextStyle, cluster: &str) -> usize {
		let bytes = cluster.as_bytes();
		if bytes.len() == 1 && bytes[0] < 0x80 {
			let slot = self.ascii[bytes[0] as usize];
			if slot > 0 {
				return slot as usize - 1;
			}
			let i = self.lay_out(fonts, style, cluster);
			self.ascii[bytes[0] as usize] = i as u32 + 1;
			return i;
		}
		if let Some(&i) = self.other.get(cluster) {
			return i as usize;
		}
		let i = self.lay_out(fonts, style, cluster);
		self.other.insert(cluster.into(), i as u32);
		i
	}

	/// Lays `cluster` out and stores its glyph runs.
	fn lay_out(&mut self, fonts: &mut text::FontSystem, style: &TextStyle, cluster: &str) -> usize {
		let item = InlineItem::Text { text: cluster.to_owned(), style: style.clone(), span: 0 };
		let para = ParagraphStyle { white_space: WhiteSpace::Pre, ..ParagraphStyle::default() };
		let laid = text::layout(fonts, &[item], None, &para);
		let runs = laid
			.lines
			.into_iter()
			.next()
			.map_or_default(|line| line.runs.into_iter().collect());
		self.arena.push(runs);
		self.arena.len() - 1
	}
}

/// Colors read from custom properties, re-parsed when they change.
struct Inks {
	/// The properties, ink slots then fill slots.
	vars:      Vec<VarColor>,
	/// Text colors by ink slot.
	ink:       [Rgba; ink::COUNT],
	/// Glyph masks by ink slot.
	masks:     [GlyphMask; ink::COUNT],
	/// The smoothing the masks were made with (`-stencil-font-thicken`).
	smoothing: Option<FontSmoothing>,
	/// Fill colors by fill slot.
	fill:      [Rgba; fill::COUNT],
}

impl Default for Inks {
	fn default() -> Self {
		Self {
			vars:      Vec::new(),
			ink:       [Rgba::default(); ink::COUNT],
			masks:     std::array::from_fn(|_| GlyphMask::default()),
			smoothing: None,
			fill:      [Rgba::default(); fill::COUNT],
		}
	}
}

impl Inks {
	/// Brings the colors and the glyph masks' smoothing up to date with
	/// `style`; true when any changed.
	fn update(&mut self, style: &ComputedStyle) -> bool {
		let names = INK_VARS.iter().chain(FILL_VARS.iter());
		if self.vars.len() != INK_VARS.len() + FILL_VARS.len() {
			self.vars = vec![VarColor::default(); INK_VARS.len() + FILL_VARS.len()];
		}
		let mut changed = false;
		for (i, name) in names.enumerate() {
			changed |= self.vars[i].sync(style, name);
		}
		if changed {
			// Tokens without their property fall back to the plain ink.
			self.ink[0] = self.vars[0].get(Rgba::new(0.5, 0.5, 0.5, 1.0));
			for i in 1..ink::COUNT {
				self.ink[i] = self.vars[i].get(self.ink[0]);
			}
			for i in 0..fill::COUNT {
				self.fill[i] = self.vars[ink::COUNT + i].get(Rgba::new(0.0, 0.0, 0.0, 0.0));
			}
		}
		let smoothing = font_smoothing(style);
		if changed || self.smoothing != Some(smoothing) {
			self.smoothing = Some(smoothing);
			for i in 0..ink::COUNT {
				self.masks[i] = GlyphMask::new(smoothing, self.ink[i].to_rgba8().rgb());
			}
			return true;
		}
		false
	}
}

/// Paint-side caches of a frame.
#[derive(Default)]
struct Cache {
	/// Laid-out clusters.
	clusters: ClusterCache,
	/// Colors.
	inks:     Inks,
	/// The base text style and the `font-family` value it was built from.
	style:    Option<(TextStyle, Value, f32)>,
	/// The [`text::FontSystem::cascade_generation`] the clusters were shaped
	/// at: one shaped before a fallback font was found shows a missing glyph.
	cascade:  u64,
	/// The baseline within a row.
	baseline: f32,
	/// A paragraph to call `glyph_key` on.
	para:     Paragraph,
	/// Glyphs to emit, by ink slot.
	buckets:  [Vec<gfx::GlyphInstance>; ink::COUNT],
	/// Glyphs of [`Row::fade`] rows, by ink slot.
	faded:    [Vec<gfx::GlyphInstance>; ink::COUNT],
}

/// Painted content drawing a shared `frame` (the view's text node, or a
/// mirror of it).
pub struct TextPainted(pub Rc<RefCell<Frame>>);

impl Painted for TextPainted {
	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		paint(&mut self.0.borrow_mut(), cx);
	}

	fn ink(
		&self,
		_border_box: stencil_ui::PxRect<stencil_ui::LocalPx>,
	) -> Option<stencil_ui::PxRect<stencil_ui::LocalPx>> {
		None
	}
}

/// Brings the base text style up to date (font family or size changed, or
/// the fonts characters fall back to): true when it changed.
fn update_style(cache: &mut Cache, cx: &mut PaintCx<'_>, m: Metrics) -> bool {
	let family = cx.style.get(Property::FontFamily);
	let cascade = cx.fonts.cascade_generation();
	if let Some((_, f, size)) = &cache.style
		&& f == family
		&& *size == m.font
		&& cache.cascade == cascade
	{
		return false;
	}
	cache.cascade = cascade;
	let mut style = text_style(cx.style);
	style.size = m.font;
	style.line_height = LineHeight::Px(m.h);
	style.letter_spacing = 0.0;
	style.weight = 400.0;
	style.italic = false;
	let probe = InlineItem::Text { text: "0".to_owned(), style: style.clone(), span: 0 };
	let para = ParagraphStyle { white_space: WhiteSpace::Pre, ..ParagraphStyle::default() };
	cache.baseline = text::layout(cx.fonts, &[probe], None, &para)
		.lines
		.first()
		.map_or(m.h * 0.75, |l| l.baseline);
	cache.style = Some((style, family.clone(), m.font));
	cache.clusters.clear();
	true
}

/// Paints `frame` into the content box of `cx`.
fn paint(frame: &mut Frame, cx: &mut PaintCx<'_>) {
	let Some(m) = frame.metrics else {
		return;
	};
	let _span = tracing::trace_span!("code_paint", rows = frame.rows.len()).entered();
	if update_style(&mut frame.cache, cx, m) | frame.cache.inks.update(cx.style) {
		frame.epoch += 1;
	}
	let scale = cx.scale;
	let snap = |v: f32| (v * scale).round() / scale;
	let snapping = text_snap(cx.style);
	let content = cx.content.raw();
	let text_x = frame.gutter as f32 * m.w;
	let clip = gfx::Rect::from_origin_size(
		content.origin() + gfx::Vec2::new(text_x, 0.0),
		gfx::Size::new((content.w - text_x).max(0.0), content.h),
	);
	// The row origin in device px: its integer part moves glyphs, its
	// fraction selects their sub-pixel bins (part of the placement key).
	let origin_dev = (content.x + text_x - frame.scroll_x) * scale;
	let origin_floor = origin_dev.floor();
	let phase = ((origin_dev - origin_floor) * 64.0).round() as u32;
	let origin_x = content.x + text_x - frame.scroll_x;
	let now = cx.now;
	let marks_a = if frame.marks_fade > 0.0 {
		((frame.marks_fade - now) / crate::find::FADE_MS).clamp(0.0, 1.0) as f32
	} else {
		1.0
	};
	let number_offset = frame.number_offset;
	let Frame {
		rows,
		first,
		top,
		tab,
		gutter,
		blame_cols,
		line_numbers,
		primary_line,
		whitespace,
		rulers,
		ligatures,
		inline_blame,
		current,
		lines,
		carets,
		shape,
		blink,
		glide,
		fx,
		fx_row,
		focused,
		brackets,
		link,
		drop,
		unit,
		flash,
		copied,
		epoch,
		sticky,
		sticky_len,
		sticky_hover,
		runnable_hover,
		cache,
		..
	} = frame;
	let (first, top, tab) = (*first, *top, *tab);
	let (blame_cols, line_numbers, primary_line, whitespace, ligatures) =
		(*blame_cols, *line_numbers, *primary_line, *whitespace, *ligatures);
	let inks = &cache.inks;
	let row_top = |row: u64| -> Option<f32> {
		let dy = (row as f64 - first as f64).mul_add(f64::from(m.h), top);
		(dy > -f64::from(m.h) && dy < f64::from(content.h)).then(|| snap(content.y + dy as f32))
	};
	let x_of = |col: u32| origin_x + col as f32 * m.w;
	cx.scene.push_clip(clip, gfx::Radii::ZERO);
	// Current lines, the goto flash, marks, selections, brackets, guides,
	// rulers.
	let solid = |i: usize| gfx::Paint::Solid(inks.fill[i]);
	// Column rulers / wrap guides behind text across the viewport height.
	if !rulers.is_empty() && inks.fill[fill::RULER].a() > 0.0 {
		let ruler_w = 1.0 / scale.max(1.0);
		let ruler_paint = solid(fill::RULER);
		for &col in rulers.iter() {
			if col == 0 {
				continue;
			}
			let x = snap(x_of(col));
			if x >= clip.x && x < clip.right() {
				cx.scene.fill(
					gfx::Rect::new(x, clip.y, ruler_w, clip.h),
					gfx::Radii::ZERO,
					&ruler_paint,
				);
			}
		}
	}
	// Inline diff tints under everything, across the text's width.
	for (i, row) in rows.iter().enumerate() {
		let slot = match row.tint {
			TINT_ADD => fill::TINT_ADD,
			TINT_MOD => fill::TINT_MOD,
			TINT_DEL => fill::TINT_DEL,
			_ => continue,
		};
		if let Some(y) = row_top(first + i as u64) {
			cx.scene
				.fill(gfx::Rect::new(clip.x, y, clip.w, m.h), gfx::Radii::ZERO, &solid(slot));
		}
	}
	if *focused {
		for &row in lines.iter() {
			if let Some(y) = row_top(row) {
				cx.scene.fill(
					gfx::Rect::new(clip.x, y, clip.w, m.h),
					gfx::Radii::ZERO,
					&solid(fill::LINE),
				);
			}
		}
	}
	let flash_a =
		flash.map(|(line, start)| (line, 1.0 - ((now - start) / FLASH_MS).clamp(0.0, 1.0)));
	let copied_a = if *copied > now {
		((*copied - now) / COPIED_MS).clamp(0.0, 1.0)
	} else {
		0.0
	};
	for (i, row) in rows.iter().enumerate() {
		let Some(y) = row_top(first + i as u64) else {
			continue;
		};
		if let Some((line, a)) = flash_a
			&& line == row.line
			&& row.ghost.is_none()
			&& a > 0.0
		{
			let c = inks.fill[fill::FLASH];
			cx.scene.fill(
				gfx::Rect::new(clip.x, y, clip.w, m.h),
				gfx::Radii::ZERO,
				&gfx::Paint::Solid(c.with_alpha(c.a() * a as f32)),
			);
		}
		for level in 1..=row.guides {
			let x = snap(x_of(row.visual_col_glyph(u32::from(level - 1) * *unit)));
			if x > clip.x {
				cx.scene.fill(
					gfx::Rect::new(x, y, 1.0 / scale.max(1.0), m.h),
					gfx::Radii::ZERO,
					&solid(fill::GUIDE),
				);
			}
		}
		let run = |a: u32, b: u32, eol: bool| {
			let left = snap(x_of(a));
			let right = snap(x_of(b) + if eol { m.w * 0.5 } else { 0.0 });
			gfx::Rect::new(left, y, right - left, m.h)
		};
		for &(a, b) in &row.scope {
			let ink = inks.fill[fill::SEL].fade(SCOPE_FADE);
			cx.scene
				.fill(run(a, b, false), gfx::Radii::ZERO, &gfx::Paint::Solid(ink));
		}
		let word =
			if (row.ghost.is_some() && row.phantom_kind != PHANTOM_AI_ADD) || row.tint == TINT_DEL {
				fill::WORD_DEL
			} else {
				fill::WORD_MOD
			};
		let words = row.words.iter().map(|&(a, b)| (a, b, word));
		let occur = row.occur.iter().map(|&(a, b)| (a, b, fill::OCCUR));
		for (a, b, slot) in words.chain(occur) {
			let rect = gfx::Rect::new(snap(x_of(a)), y, snap(x_of(b)) - snap(x_of(a)), m.h);
			cx.scene
				.fill(rect, gfx::Radii::all(MARK_RADIUS), &solid(slot));
		}
		for &(a, b, kind) in &row.atoms {
			let inset = (m.h * 0.08).round().max(1.0);
			let x = snap(x_of(a));
			let pill = gfx::Rect::new(x, y + inset, snap(x_of(b)) - x, m.h - 2.0 * inset);
			cx.scene.fill(
				pill,
				gfx::Radii::all((pill.h * 0.3).min(5.0)),
				&solid(fill::ATOM + usize::from(kind)),
			);
		}
		// Inline inlay hint pill backgrounds.
		if !row.inlays.is_empty() {
			let inset = (m.h * 0.1).round().max(1.0);
			for (vcol, hint) in row.inlay_positions() {
				let x = snap(x_of(vcol));
				let w = snap(x_of(vcol + hint.width)) - x;
				let pill = gfx::Rect::new(x, y + inset, w, m.h - 2.0 * inset);
				cx.scene
					.fill(pill, gfx::Radii::all((pill.h * 0.25).min(4.0)), &solid(fill::INLAY_BG));
			}
		}
		for &(a, b, active) in &row.snippets {
			let inset = (m.h * 0.08).round().max(1.0);
			let x = snap(x_of(a));
			let w = (snap(x_of(b)) - x).max((m.w * 0.35).max(3.0));
			let pill = gfx::Rect::new(x, y + inset, w, m.h - 2.0 * inset);
			let slot = if active {
				fill::SNIPPET_ACTIVE
			} else {
				fill::SNIPPET_STOP
			};
			let c = inks.fill[slot];
			cx.scene.fill(
				pill,
				gfx::Radii::all(3.0),
				&gfx::Paint::Solid(c.with_alpha(c.a() * if active { 0.16 } else { 0.08 })),
			);
			let t = 1.0 / scale.max(1.0);
			let border = gfx::Paint::Solid(c.with_alpha(c.a() * if active { 0.72 } else { 0.36 }));
			cx.scene
				.fill(gfx::Rect::new(pill.x, pill.y, pill.w, t), gfx::Radii::ZERO, &border);
			cx.scene.fill(
				gfx::Rect::new(pill.x, pill.bottom() - t, pill.w, t),
				gfx::Radii::ZERO,
				&border,
			);
			cx.scene
				.fill(gfx::Rect::new(pill.x, pill.y, t, pill.h), gfx::Radii::ZERO, &border);
			cx.scene.fill(
				gfx::Rect::new(pill.right() - t, pill.y, t, pill.h),
				gfx::Radii::ZERO,
				&border,
			);
		}
		for &(a, b, current) in &row.marks {
			let rect = gfx::Rect::new(snap(x_of(a)), y, snap(x_of(b)) - snap(x_of(a)), m.h);
			let slot = if current { fill::HIT } else { fill::MARK };
			let c = inks.fill[slot];
			cx.scene.fill(
				rect,
				gfx::Radii::all(MARK_RADIUS),
				&gfx::Paint::Solid(c.with_alpha(c.a() * marks_a)),
			);
		}
		for &(a, b, eol) in &row.sel {
			let rect = run(a, b, eol);
			cx.scene.fill(rect, gfx::Radii::ZERO, &solid(fill::SEL));
			if copied_a > 0.0 {
				let c = inks.fill[fill::COPIED];
				cx.scene.fill(
					rect,
					gfx::Radii::ZERO,
					&gfx::Paint::Solid(c.with_alpha(c.a() * copied_a as f32)),
				);
			}
		}
	}
	for &(row, col, cols) in brackets.iter() {
		if let Some(y) = row_top(row) {
			let rect = gfx::Rect::from_origin_size(
				gfx::Vec2::new(snap(x_of(col)), y),
				gfx::Size::new(snap(x_of(col + cols)) - snap(x_of(col)), m.h),
			);
			let t = 1.0 / scale.max(1.0);
			let paint = solid(fill::BRACKET);
			cx.scene.fill(
				gfx::Rect::from_origin_size(rect.origin(), gfx::Size::new(rect.w, t)),
				gfx::Radii::ZERO,
				&paint,
			);
			cx.scene.fill(
				gfx::Rect::from_origin_size(
					gfx::Vec2::new(rect.x, rect.bottom() - t),
					gfx::Size::new(rect.w, t),
				),
				gfx::Radii::ZERO,
				&paint,
			);
			cx.scene.fill(
				gfx::Rect::from_origin_size(rect.origin(), gfx::Size::new(t, rect.h)),
				gfx::Radii::ZERO,
				&paint,
			);
			cx.scene.fill(
				gfx::Rect::from_origin_size(
					gfx::Vec2::new(rect.right() - t, rect.y),
					gfx::Size::new(t, rect.h),
				),
				gfx::Radii::ZERO,
				&paint,
			);
		}
	}
	// Fold placeholders: a chip of three dots after a folded line's end.
	for (i, row) in rows.iter().enumerate() {
		let (Some(col), Some(y)) = (row.chip, row_top(first + i as u64)) else {
			continue;
		};
		let x = snap(x_of(row.visual_col_glyph(col)) + CHIP_GAP * m.w);
		let w = snap(CHIP_COLS * m.w);
		let inset = (m.h * 0.18).round().max(2.0);
		let chip = gfx::Rect::new(x, y + inset, w, m.h - 2.0 * inset);
		cx.scene
			.fill(chip, gfx::Radii::all((chip.h * 0.35).min(4.0)), &solid(fill::FOLD_BG));
		let r = (m.h * 0.07).clamp(1.0, 1.6);
		let mid = chip.center().y;
		for k in 1..=3 {
			let dx = chip.x + chip.w * k as f32 / 4.0;
			cx.scene.fill(
				gfx::Rect::new(dx - r, mid - r, 2.0 * r, 2.0 * r),
				gfx::Radii::all(r),
				&solid(fill::FOLD),
			);
		}
	}
	// Inline color swatches: rounded square in the preceding space cell when
	// present, plus a subtle color underline beneath the literal token.
	let swatch_border = gfx::Paint::Solid(Rgba::new(0.5, 0.5, 0.5, 0.45));
	let border_t = 1.0 / scale.max(1.0);
	for (i, row) in rows.iter().enumerate() {
		if row.swatches.is_empty() {
			continue;
		}
		let Some(y) = row_top(first + i as u64) else {
			continue;
		};
		let sq = (m.h * 0.56).min(m.w * 0.88).round().max(6.0);
		let sq_y = snap(y + (m.h - sq) * 0.5);
		let bar_y = snap(y + m.h - 2.0);
		for sw in &row.swatches {
			let fill_paint = gfx::Paint::Solid(sw.color);
			// Crisp rounded swatch square in an empty preceding space cell.
			if let Some(scol) = sw.square_col {
				let sq_x = snap(x_of(row.visual_col_glyph(scol)) + (m.w - sq) * 0.5);
				let outer = gfx::Rect::new(
					sq_x - border_t,
					sq_y - border_t,
					sq + 2.0 * border_t,
					sq + 2.0 * border_t,
				);
				cx.scene.fill(outer, gfx::Radii::all(2.5), &swatch_border);
				cx.scene
					.fill(gfx::Rect::new(sq_x, sq_y, sq, sq), gfx::Radii::all(2.0), &fill_paint);
			}
			// Subtle color bar beneath the token so colors without a preceding
			// space still display their swatch clearly.
			for (a, b) in source_cells(&row.inlays, row.inlay_prefix, sw.start_col, sw.end_col) {
				let x0 = snap(x_of(a));
				let x1 = snap(x_of(b));
				cx.scene.fill(
					gfx::Rect::new(x0, bar_y, x1 - x0, 1.5),
					gfx::Radii::all(0.75),
					&fill_paint,
				);
			}
		}
	}
	// Glyphs, bucketed by ink.
	let Some((style, ..)) = &cache.style else {
		cx.scene.pop_clip();
		return;
	};
	let key = (scale.to_bits(), phase, *epoch, snapping, ligatures);
	for bucket in cache.buckets.iter_mut().chain(&mut cache.faded) {
		bucket.clear();
	}
	let baseline = cache.baseline;
	for (i, row) in rows.iter_mut().enumerate() {
		let Some(y) = row_top(first + i as u64) else {
			continue;
		};
		if row.dirty || row.placed != Some(key) {
			place(
				row,
				m,
				tab,
				scale,
				origin_dev - origin_floor,
				style,
				&mut cache.clusters,
				&cache.inks.masks,
				snapping,
				ligatures,
				&cache.para,
				cx.fonts,
			);
			row.placed = Some(key);
			row.dirty = false;
		}
		let base = snap(y + baseline);
		let buckets = if row.fade {
			&mut cache.faded
		} else {
			&mut cache.buckets
		};
		for g in &row.glyphs {
			buckets[g.ink as usize].push(gfx::GlyphInstance {
				key: gfx::GlyphKey(g.key),
				x:   (origin_floor + g.pen) / scale,
				y:   snap(base + g.y),
			});
		}
		let pen = Pen {
			style,
			para: &cache.para,
			masks: &cache.inks.masks,
			snap: snapping,
			scale,
			origin: (origin_floor, origin_dev - origin_floor),
			cell: m.w,
			base,
		};
		// Whitespace rendering (`·` for spaces, `→` for tabs) per WhitespaceMode.
		let draw_ws = row.ghost.is_none()
			&& match whitespace {
				WhitespaceMode::None => false,
				WhitespaceMode::Selection => !row.sel.is_empty(),
				WhitespaceMode::Trailing => (row.trailing as usize) < row.text.len(),
				WhitespaceMode::Boundary | WhitespaceMode::All => true,
			};
		if draw_ws {
			let bytes = row.text.as_bytes();
			let leading = row.leading as usize;
			let trailing = row.trailing as usize;
			let mut col = row.col0;
			for (at, cluster) in Clusters::from(&row.text, 0) {
				let w = advance(cluster, col, tab);
				if is_blank(cluster) {
					let dcol = row.visual_col_glyph(col - row.col0 + row.x0);
					let in_sel =
						!row.sel.is_empty() && row.sel.iter().any(|&(a, b, _)| dcol >= a && dcol < b);
					let prev_ws = at > 0 && matches!(bytes[at - 1], b' ' | b'\t');
					let next_at = at + cluster.len();
					let next_ws = next_at < bytes.len() && matches!(bytes[next_at], b' ' | b'\t');
					if whitespace.should_render(at, leading, trailing, in_sel, prev_ws || next_ws) {
						let mark = if cluster == "\t" { "→" } else { "·" };
						stamp(
							&pen,
							&mut cache.clusters,
							&mut cache.buckets,
							cx.fonts,
							mark,
							ink::DIM,
							dcol,
						);
					}
				}
				col += w;
			}
		}
		// Inline inlay hint text glyphs in muted `--ed-inlay-fg`.
		if !row.inlays.is_empty() {
			for (mut vcol, hint) in row.inlay_positions() {
				for (_, cluster) in Clusters::from(&hint.text, 0) {
					let w = width(cluster).max(1);
					if !is_blank(cluster) {
						stamp(
							&pen,
							&mut cache.clusters,
							&mut cache.buckets,
							cx.fonts,
							cluster,
							ink::INLAY,
							vcol,
						);
					}
					vcol += w;
				}
			}
		}
		// A bracket fold's closer after its chip, in its tokens' inks.
		if let Some(end) = row.chip {
			let end = row.visual_col_glyph(end);
			let (mut col, mut span) = (0, 0);
			for (at, cluster) in Clusters::from(&row.closer, 0) {
				let w = advance(cluster, col, tab);
				if !is_blank(cluster) {
					let ink = ink_in(&row.closer_spans, at as u32, &mut span);
					let dcol = end + CLOSER_COL + col;
					stamp(&pen, &mut cache.clusters, &mut cache.buckets, cx.fonts, cluster, ink, dcol);
				}
				col += w;
			}
		}
	}
	// Inline git blame annotation at the end of the primary caret's line.
	if let Some((vis_row, start_col, text)) = inline_blame.as_ref()
		&& let Some(y) = row_top(*vis_row)
	{
		let base = snap(y + baseline);
		let pen = Pen {
			style,
			para: &cache.para,
			masks: &cache.inks.masks,
			snap: snapping,
			scale,
			origin: (origin_floor, origin_dev - origin_floor),
			cell: m.w,
			base,
		};
		let mut col = *start_col;
		for (_, cluster) in Clusters::from(text, 0) {
			let w = advance(cluster, col, tab);
			if !is_blank(cluster) {
				stamp(
					&pen,
					&mut cache.clusters,
					&mut cache.buckets,
					cx.fonts,
					cluster,
					ink::BLAME,
					col,
				);
			}
			col += w;
		}
	}
	for (i, bucket) in cache.buckets.iter().enumerate() {
		if !bucket.is_empty() {
			cx.scene.glyphs(bucket, &gfx::Paint::Solid(inks.ink[i]));
		}
	}
	for (i, bucket) in cache.faded.iter().enumerate() {
		if !bucket.is_empty() {
			let c = inks.ink[i];
			cx.scene
				.glyphs(bucket, &gfx::Paint::Solid(c.with_alpha(c.a() * FADE_ALPHA)));
		}
	}
	// Underlines: invalid bytes and the IME composition.
	let t = (1.0 / scale).max(1.0);
	for (i, row) in rows.iter().enumerate() {
		let Some(y) = row_top(first + i as u64) else {
			continue;
		};
		let uy = snap(y + baseline + 2.0);
		if row.lossy || row.preedit.is_some() {
			let mut col = row.col0;
			for (at, cluster) in Clusters::from(&row.text, 0) {
				let w = advance(cluster, col, tab);
				let in_pre = row
					.preedit
					.is_some_and(|(a, b)| at as u32 >= a && (at as u32) < b);
				let bad = row.lossy && cluster == "\u{fffd}";
				if in_pre || bad {
					let dcol = row.visual_col_glyph(col - row.col0 + row.x0);
					let color = if bad {
						inks.ink[ink::BAD as usize]
					} else {
						inks.ink[ink::FG as usize]
					};
					cx.scene.fill(
						gfx::Rect::new(x_of(dcol), uy, w as f32 * m.w, t),
						gfx::Radii::ZERO,
						&gfx::Paint::Solid(color),
					);
				}
				col += w;
			}
		}
	}
	// The ⌘-hovered link.
	for &(row, a, b) in link.iter() {
		if let Some(y) = row_top(row) {
			let x = snap(x_of(a));
			cx.scene.fill(
				gfx::Rect::new(x, snap(y + baseline + 2.0), snap(x_of(b)) - x, t),
				gfx::Radii::ZERO,
				&solid(fill::LINK),
			);
		}
	}
	// Diagnostic squiggles: a zigzag under the marked cells.
	for (i, row) in rows.iter().enumerate() {
		if row.diags.is_empty() {
			continue;
		}
		let Some(y) = row_top(first + i as u64) else {
			continue;
		};
		let base = y + m.h - 2.5;
		for &(a, b, severity) in &row.diags {
			let paint = solid(fill::DIAG + usize::from(severity.min(3)));
			let (x0, x1) = (x_of(a), x_of(b));
			let mut points: SmallVec<[gfx::Vec2; 64]> = SmallVec::new();
			let steps = ((x1 - x0) / 2.0).ceil().max(0.0) as usize;
			for k in 0..steps {
				let x = x0 + 2.0 * k as f32;
				points.push(gfx::Vec2::new(x, if k % 2 == 1 { base - 1.5 } else { base + 0.5 }));
			}
			let up = steps % 2 == 1;
			points.push(gfx::Vec2::new(x1, if up { base - 1.5 } else { base + 0.5 }));
			cx.scene.stroke(&points, 1.0, &paint, None, true);
		}
	}
	// The primary caret's trails and pulses, then the carets over them.
	let caret = inks.fill[fill::CARET];
	// Where the glide's and effects' px start.
	let fx_y = content.y + (*fx_row as f64 - first as f64).mul_add(f64::from(m.h), top) as f32;
	if !fx.is_empty() {
		caret::draw(cx.scene, fx, caret, [origin_x, fx_y].into());
	}
	let fill_a = crate::cursor::fill_alpha(*shape, *focused, *blink);
	for (k, c) in carets.iter().enumerate() {
		let gliding = glide.filter(|(to, _)| k == 0 && to == c);
		let b = if let Some((_, at)) = gliding {
			let at = at + gfx::Vec2::new(origin_x, fx_y);
			gfx::Rect::from_origin_size(at.origin().map(snap), at.size())
		} else {
			let Some(y) = row_top(c.row) else {
				continue;
			};
			let b = crate::cursor::shaped(
				*shape,
				gfx::Rect::from_origin_size(gfx::Vec2::new(x_of(c.col), y), gfx::Size::new(m.w, m.h)),
			);
			gfx::Rect::from_origin_size(b.origin().map(snap), b.size())
		};
		if let Some(fill_a) = fill_a {
			if fill_a > 0.0 {
				let ink = if fill_a < 1.0 {
					caret.with_alpha(caret.a() * fill_a)
				} else {
					caret
				};
				let radii = crate::cursor::radii(*shape, b);
				cx.scene.fill(b, radii, &gfx::Paint::Solid(ink));
			}
		} else {
			// Hollow: a hairline ring around the caret's box.
			let ring = gfx::Paint::Solid(caret.with_alpha(caret.a() * 0.7));
			let t = 1.0 / scale.max(1.0);
			cx.scene
				.fill(gfx::Rect::new(b.x - t, b.y, b.w + 2.0 * t, t), gfx::Radii::ZERO, &ring);
			cx.scene.fill(
				gfx::Rect::new(b.x - t, b.y + b.h - t, b.w + 2.0 * t, t),
				gfx::Radii::ZERO,
				&ring,
			);
			cx.scene
				.fill(gfx::Rect::new(b.x - t, b.y, t, b.h), gfx::Radii::ZERO, &ring);
			cx.scene
				.fill(gfx::Rect::new(b.x + b.w, b.y, t, b.h), gfx::Radii::ZERO, &ring);
		}
	}
	// The drop caret: steady, in its own ink, so it never reads as a caret.
	if let Some(c) = drop
		&& let Some(y) = row_top(c.row)
	{
		cx.scene.fill(
			gfx::Rect::new(snap(x_of(c.col) - 1.0), y, 2.0, m.h),
			gfx::Radii::all(1.0),
			&solid(fill::DROP),
		);
	}
	cx.scene.pop_clip();
	if flash_a.is_some_and(|(_, a)| a > 0.0) || copied_a > 0.0 || marks_a < 1.0 {
		cx.request_frame();
	}
	// Gutter diagnostic indicator dots in the leading margin.
	if *gutter > GUTTER_PAD {
		let dot_r = (m.h * 0.19).clamp(2.2, 3.6);
		let cx_dot = snap(content.x + m.w * 0.85);
		for (i, row) in rows.iter().enumerate() {
			if row.diag_gutter == 0 || row.sub != 0 || row.ghost.is_some() {
				continue;
			}
			let Some(y) = row_top(first + i as u64) else {
				continue;
			};
			let sev = (row.diag_gutter - 1).min(3) as usize;
			let paint = gfx::Paint::Solid(cache.inks.fill[fill::DIAG + sev]);
			let cy = y + m.h * 0.5;
			cx.scene.fill(
				gfx::Rect::new(cx_dot - dot_r, cy - dot_r, dot_r * 2.0, dot_r * 2.0),
				gfx::Radii::all(dot_r),
				&paint,
			);
		}
	}
	// The git lane in the gap right of the numbers.
	if *gutter > GUTTER_PAD {
		let x = snap(content.x + git_lane_x(*gutter, m.w));
		for (i, row) in rows.iter().enumerate() {
			if row.git == 0 {
				continue;
			}
			let Some(y) = row_top(first + i as u64) else {
				continue;
			};
			match row.git {
				GIT_PHANTOM | GIT_AI | GIT_AI_WAIT => {
					let slot = match row.git {
						GIT_AI => fill::AI_LANE,
						GIT_AI_WAIT => fill::AI_LANE_WAIT,
						_ => fill::GIT_DEL,
					};
					let c = gfx::Paint::Solid(cache.inks.fill[slot]);
					cx.scene
						.fill(gfx::Rect::new(x, y, GIT_LANE, m.h), gfx::Radii::ZERO, &c);
				},
				GIT_DEL => {
					// A wedge pointing into the text, on the row's top edge.
					let c = gfx::Paint::Solid(cache.inks.fill[fill::GIT_DEL]);
					let (w, h) = (GIT_LANE + 2.0, 6.0);
					let r = gfx::Vec2::splat(h * 0.5);
					let radii = gfx::Radii {
						tl:       gfx::Vec2::ZERO,
						tr:       r,
						br:       r,
						bl:       gfx::Vec2::ZERO,
						exponent: 2.0,
					};
					cx.scene
						.fill(gfx::Rect::new(x, y - h * 0.5, w, h), radii, &c);
				},
				kind => {
					let slot = if kind == GIT_ADD {
						fill::GIT_ADD
					} else {
						fill::GIT_MOD
					};
					let c = gfx::Paint::Solid(cache.inks.fill[slot]);
					cx.scene
						.fill(gfx::Rect::new(x, y, GIT_LANE, m.h), gfx::Radii::ZERO, &c);
				},
			}
		}
	}
	// Fold chevrons centered in the fold lane: ▸ folded, ▾ foldable.
	if *gutter > GUTTER_PAD {
		let ink = gfx::Paint::Solid(cache.inks.fill[fill::FOLD]);
		let mid_x = snap(content.x + fold_lane_x(*gutter, m.w) + m.w * 0.5);
		let s = (m.h * 0.15).clamp(2.0, 3.5);
		for (i, row) in rows.iter().enumerate() {
			if row.fold == 0 {
				continue;
			}
			let Some(y) = row_top(first + i as u64) else {
				continue;
			};
			let mid = gfx::Vec2::new(mid_x, y + m.h * 0.5);
			let points = if row.fold == FOLD_SHUT {
				[
					mid + gfx::Vec2::new(-s * 0.5, -s),
					mid + gfx::Vec2::new(s * 0.5, 0.0),
					mid + gfx::Vec2::new(-s * 0.5, s),
				]
			} else {
				[
					mid + gfx::Vec2::new(-s, -s * 0.5),
					mid + gfx::Vec2::new(0.0, s * 0.5),
					mid + gfx::Vec2::new(s, -s * 0.5),
				]
			};
			cx.scene.stroke(&points, 1.3, &ink, None, true);
		}
	}
	// Gutter blame lane (leftmost `blame_cols` cells): age-tinted strip + hunk
	// label.
	if blame_cols > 0 {
		let lane_w = blame_cols as f32 * m.w;
		let blame_clip = gfx::Rect::new(content.x, content.y, lane_w, content.h);
		cx.scene.push_clip(blame_clip, gfx::Radii::ZERO);
		cache.buckets[ink::BLAME_GUTTER as usize].clear();
		let c_new = cache.inks.fill[fill::BLAME_NEW];
		let c_old = cache.inks.fill[fill::BLAME_OLD];
		let c_local = cache.inks.fill[fill::BLAME_LOCAL];
		for (i, row) in rows.iter().enumerate() {
			let Some(y) = row_top(first + i as u64) else {
				continue;
			};
			if let Some((heat, uncommitted)) = row.blame_heat {
				let bar_c = if uncommitted {
					c_local
				} else {
					let t = heat.clamp(0.0, 1.0);
					Rgba::new(
						c_old.r() + (c_new.r() - c_old.r()) * t,
						c_old.g() + (c_new.g() - c_old.g()) * t,
						c_old.b() + (c_new.b() - c_old.b()) * t,
						c_old.a() + (c_new.a() - c_old.a()) * t,
					)
				};
				if bar_c.a() > 0.0 {
					// Subtle age-tinted background wash across the blame lane.
					cx.scene.fill(
						gfx::Rect::new(content.x, y, lane_w, m.h),
						gfx::Radii::ZERO,
						&gfx::Paint::Solid(bar_c.with_alpha(bar_c.a() * 0.14)),
					);
					// Crisp 2px heat bar on the leading edge.
					cx.scene.fill(
						gfx::Rect::new(content.x, y, 2.0, m.h),
						gfx::Radii::ZERO,
						&gfx::Paint::Solid(bar_c.with_alpha(bar_c.a() * 0.85)),
					);
				}
			}
			if !row.blame_label.is_empty() {
				let base = snap(y + baseline);
				let mut col = 1u32; // 1 cell padding after the heat bar
				for (_, cluster) in Clusters::from(&row.blame_label, 0) {
					let w = width(cluster).max(1);
					if col + w > blame_cols {
						break;
					}
					if !is_blank(cluster) {
						let idx = cache.clusters.get(cx.fonts, style, cluster);
						let cell_x = content.x + col as f32 * m.w;
						for run in &cache.clusters.arena[idx] {
							let run_glyphs = cache.para.run_glyphs(
								cx.fonts,
								run,
								cache.inks.masks[ink::BLAME_GUTTER as usize],
								snapping,
								scale,
							);
							for g in &run.glyphs {
								let dev = (cell_x + g.x) * scale;
								let (key, pen) = run_glyphs.key(g, dev);
								cache.buckets[ink::BLAME_GUTTER as usize].push(gfx::GlyphInstance {
									key: gfx::GlyphKey(key.0),
									x:   pen / scale,
									y:   snap(base + g.y),
								});
							}
						}
					}
					col += w;
				}
			}
		}
		let bucket = &cache.buckets[ink::BLAME_GUTTER as usize];
		if !bucket.is_empty() {
			cx.scene
				.glyphs(bucket, &gfx::Paint::Solid(cache.inks.ink[ink::BLAME_GUTTER as usize]));
		}
		// Hairline divider separating the blame lane from line numbers.
		let div_x = snap(content.x + lane_w - 1.0 / scale.max(1.0));
		cx.scene.fill(
			gfx::Rect::new(div_x, content.y, 1.0 / scale.max(1.0), content.h),
			gfx::Radii::ZERO,
			&gfx::Paint::Solid(cache.inks.fill[fill::GUIDE]),
		);
		cx.scene.pop_clip();
	}
	// The gutter: line numbers right-aligned after the lead (and blame lane),
	// before the gap.
	if line_numbers.shows_gutter() && *gutter > blame_cols + GUTTER_PAD {
		for bucket in &mut cache.buckets[ink::NUM as usize..=ink::NUM_CUR as usize] {
			bucket.clear();
		}
		let digits_end = content.x + (*gutter - GUTTER_PAD) as f32 * m.w;
		for (i, row) in rows.iter().enumerate() {
			if row.sub != 0 || row.ghost.is_some() {
				continue;
			}
			let Some(y) = row_top(first + i as u64) else {
				continue;
			};
			let Some(mut n) = line_numbers.display_number(row.line, primary_line, number_offset)
			else {
				continue;
			};
			let slot = if current.contains(&row.line) {
				ink::NUM_CUR
			} else {
				ink::NUM
			};
			let base = snap(y + baseline);
			let mut k = 0u32;
			while n > 0 || k == 0 {
				let d = (n % 10) as u8;
				n /= 10;
				k += 1;
				let digit = [b'0' + d];
				let digit = std::str::from_utf8(&digit).unwrap_or("0");
				let idx = cache.clusters.get(cx.fonts, style, digit);
				let cell_x = digits_end - k as f32 * m.w;
				for run in &cache.clusters.arena[idx] {
					let run_glyphs = cache.para.run_glyphs(
						cx.fonts,
						run,
						cache.inks.masks[slot as usize],
						snapping,
						scale,
					);
					for g in &run.glyphs {
						let dev = (cell_x + g.x) * scale;
						let (key, pen) = run_glyphs.key(g, dev);
						cache.buckets[slot as usize].push(gfx::GlyphInstance {
							key: gfx::GlyphKey(key.0),
							x:   pen / scale,
							y:   snap(base + g.y),
						});
					}
				}
			}
		}
		for slot in [ink::NUM, ink::NUM_CUR] {
			let bucket = &cache.buckets[slot as usize];
			if !bucket.is_empty() {
				cx.scene
					.glyphs(bucket, &gfx::Paint::Solid(cache.inks.ink[slot as usize]));
			}
		}
	}
	// Gutter runnable play buttons (`▶`) in the leading gutter lane.
	if *gutter > GUTTER_PAD {
		let run_ink = gfx::Paint::Solid(cache.inks.fill[fill::RUN]);
		let run_hover_bg = gfx::Paint::Solid(cache.inks.fill[fill::RUN_HOVER]);
		let mid_x = snap(content.x + run_lane_x(m.w) + run_lane_w(m.w) * 0.5);
		let half_h = (m.h * 0.24).clamp(3.0, 5.5);
		let half_w = (half_h * 0.85).max(2.5);
		let pill_r = (half_h + 2.5).min(m.h * 0.45);
		for (i, row) in rows.iter().enumerate() {
			if !row.runnable {
				continue;
			}
			let Some(y) = row_top(first + i as u64) else {
				continue;
			};
			let cy = y + m.h * 0.5;
			if *runnable_hover == Some(row.line) {
				let pill = gfx::Rect::new(mid_x - pill_r, cy - pill_r, pill_r * 2.0, pill_r * 2.0);
				cx.scene
					.fill(pill, gfx::Radii::all(pill_r * 0.6), &run_hover_bg);
			}
			let mut pb = gfx::PathBuilder::new();
			pb.move_to(gfx::Vec2::new(mid_x - half_w * 0.65, cy - half_h));
			pb.line_to(gfx::Vec2::new(mid_x + half_w * 0.95, cy));
			pb.line_to(gfx::Vec2::new(mid_x - half_w * 0.65, cy + half_h));
			pb.close();
			if let Some(path) = pb.finish() {
				cx.scene.fill_path(
					&path,
					gfx::FillRule::NonZero,
					stencil_math::Affine2::IDENTITY,
					&run_ink,
				);
			}
		}
	}
	// Sticky Scroll: pinned enclosing scope headers over the top of the
	// viewport.
	let active_sticky = &sticky[..(*sticky_len).min(sticky.len())];
	if !active_sticky.is_empty()
		&& let Some((style, ..)) = &cache.style
	{
		let total_h = (active_sticky.len() as f32 * m.h).min(content.h);
		let sticky_box = gfx::Rect::new(content.x, content.y, content.w, total_h);
		let bg = cache.inks.fill[fill::STICKY_BG];
		cx.scene
			.fill(sticky_box, gfx::Radii::ZERO, &gfx::Paint::Solid(bg));
		let hover_paint = gfx::Paint::Solid(cache.inks.fill[fill::STICKY_HOVER]);
		let hairline_paint = gfx::Paint::Solid(cache.inks.fill[fill::STICKY_LINE]);
		let baseline = cache.baseline;
		for (idx, srow) in active_sticky.iter().enumerate() {
			let y = snap(content.y + idx as f32 * m.h);
			if *sticky_hover == Some(idx) {
				cx.scene.fill(
					gfx::Rect::new(content.x, y, content.w, m.h),
					gfx::Radii::ZERO,
					&hover_paint,
				);
			}
			let base = snap(y + baseline);
			// Paint the sticky row's line number in the gutter.
			if line_numbers.shows_gutter() && *gutter > GUTTER_PAD {
				let slot = if *sticky_hover == Some(idx) {
					ink::NUM_CUR
				} else {
					ink::NUM
				};
				cache.buckets[slot as usize].clear();
				let digits_end = content.x + (*gutter - GUTTER_PAD) as f32 * m.w;
				let mut n = (srow.line as isize + 1 + number_offset).max(0) as usize;
				let mut k = 0u32;
				while n > 0 || k == 0 {
					let d = (n % 10) as u8;
					n /= 10;
					k += 1;
					let digit = [b'0' + d];
					let digit = std::str::from_utf8(&digit).unwrap_or("0");
					let cidx = cache.clusters.get(cx.fonts, style, digit);
					let cell_x = digits_end - k as f32 * m.w;
					for run in &cache.clusters.arena[cidx] {
						let run_glyphs = cache.para.run_glyphs(
							cx.fonts,
							run,
							cache.inks.masks[slot as usize],
							snapping,
							scale,
						);
						for g in &run.glyphs {
							let dev = (cell_x + g.x) * scale;
							let (key, pen) = run_glyphs.key(g, dev);
							cache.buckets[slot as usize].push(gfx::GlyphInstance {
								key: gfx::GlyphKey(key.0),
								x:   pen / scale,
								y:   snap(base + g.y),
							});
						}
					}
				}
				if !cache.buckets[slot as usize].is_empty() {
					cx.scene.glyphs(
						&cache.buckets[slot as usize],
						&gfx::Paint::Solid(cache.inks.ink[slot as usize]),
					);
				}
			}
			// Paint the syntax-highlighted header text, clipped to the text
			// region.
			let row_clip = gfx::Rect::new(clip.x, y, clip.w, m.h);
			cx.scene.push_clip(row_clip, gfx::Radii::ZERO);
			for bucket in &mut cache.buckets {
				bucket.clear();
			}
			let pen = Pen {
				style,
				para: &cache.para,
				masks: &cache.inks.masks,
				snap: snapping,
				scale,
				origin: (origin_floor, origin_dev - origin_floor),
				cell: m.w,
				base,
			};
			let (mut col, mut span) = (0u32, 0usize);
			for (at, cluster) in Clusters::from(&srow.text, 0) {
				let w = advance(cluster, col, tab);
				if !is_blank(cluster) {
					let ink = ink_in(&srow.spans, at as u32, &mut span);
					stamp(&pen, &mut cache.clusters, &mut cache.buckets, cx.fonts, cluster, ink, col);
				}
				col += w;
			}
			for (bi, bucket) in cache.buckets.iter().enumerate() {
				if !bucket.is_empty() {
					cx.scene
						.glyphs(bucket, &gfx::Paint::Solid(cache.inks.ink[bi]));
				}
			}
			cx.scene.pop_clip();
		}
		// Crisp 1-device-pixel hairline beneath the sticky scroll headers.
		let t = 1.0 / scale.max(1.0);
		cx.scene.fill(
			gfx::Rect::new(content.x, snap(content.y + total_h) - t, content.w, t),
			gfx::Radii::ZERO,
			&hairline_paint,
		);
	}
}

/// Where and how [`stamp`] draws on a row.
struct Pen<'a> {
	/// The base text style.
	style:  &'a TextStyle,
	/// A paragraph to call `glyph_key` on.
	para:   &'a Paragraph,
	/// Glyph masks by ink slot.
	masks:  &'a [GlyphMask; ink::COUNT],
	/// Pen snapping.
	snap:   TextSnap,
	/// Device scale.
	scale:  f32,
	/// The row origin in device px: its integer part and its fraction.
	origin: (f32, f32),
	/// Cell width (px).
	cell:   f32,
	/// The row's baseline (px, snapped).
	base:   f32,
}

/// Queues `cluster`'s glyphs in ink `ink` at display column `col` of
/// `pen`'s row: what the row's placed glyphs don't hold (selected blanks'
/// marks, a fold's closer).
fn stamp(
	pen: &Pen<'_>,
	clusters: &mut ClusterCache,
	buckets: &mut [Vec<gfx::GlyphInstance>; ink::COUNT],
	fonts: &mut text::FontSystem,
	cluster: &str,
	ink: u8,
	col: u32,
) {
	let idx = clusters.get(fonts, pen.style, cluster);
	for run in &clusters.arena[idx] {
		let run_glyphs =
			pen.para
				.run_glyphs(fonts, run, pen.masks[ink as usize], pen.snap, pen.scale);
		for g in &run.glyphs {
			let dx = (col as f32).mul_add(pen.cell, g.x) * pen.scale;
			let (key, x) = run_glyphs.key(g, pen.origin.1 + dx);
			buckets[ink as usize].push(gfx::GlyphInstance {
				key: gfx::GlyphKey(key.0),
				x:   (pen.origin.0 + x) / pen.scale,
				y:   ((pen.base + g.y) * pen.scale).round() / pen.scale,
			});
		}
	}
}

/// Places `row`'s glyphs on its cells (see the module docs).
///
/// When `ligatures` is enabled and the row contains a candidate operator run
/// ([`has_ligature_candidate`]), consecutive same-ink ASCII operator sequences
/// (`->`, `=>`, `!=`, `===`, `<=`, `>=`, `::`, `&&`, `||`, `..=`, …) are
/// shaped as a run through `stencil_text` (`HarfRust`) while preserving exact
/// cell-grid alignment. Rows without candidates stay on the O(1) per-cluster
/// fast path.
#[expect(
	clippy::too_many_arguments,
	reason = "row glyph placement takes the frame's paint context without allocating a temporary \
	          struct"
)]
fn place(
	row: &mut Row,
	m: Metrics,
	tab: u32,
	scale: f32,
	frac: f32,
	style: &TextStyle,
	clusters: &mut ClusterCache,
	masks: &[GlyphMask; ink::COUNT],
	snap: TextSnap,
	ligatures: bool,
	para: &Paragraph,
	fonts: &mut text::FontSystem,
) {
	let mut glyphs = std::mem::take(&mut row.glyphs);
	glyphs.clear();
	let mut col = row.col0;
	let mut span = 0;
	let mut picture = [0u8; char::MAX_LEN_UTF8];
	let use_ligatures = ligatures && row.ghost.is_none() && has_ligature_candidate(&row.text);
	let mut hints = row.inlays.iter().peekable();
	let mut shift = row.inlay_prefix;
	let mut source = Clusters::from(&row.text, 0).peekable();
	while let Some((at, cluster)) = source.next() {
		let logical = col - row.col0 + row.x0;
		while let Some(hint) = hints.next_if(|h| h.col <= logical) {
			shift += hint.width;
		}
		let dcol = logical + shift;
		col += advance(cluster, col, tab);
		if is_blank(cluster) {
			continue;
		}
		let first = cluster.chars().next().unwrap_or(' ');
		let (mut draw, ink) = match control_picture(first) {
			Some(p) => (&*p.encode_utf8(&mut picture), ink::DIM),
			None if row.ghost.is_some() => {
				let slot = if row.phantom_kind == PHANTOM_AI_ADD {
					ink::FG
				} else {
					ink::GHOST
				};
				(cluster, slot)
			},
			None
				if row
					.ghost_inline
					.is_some_and(|(a, b)| (at as u32) >= a && (at as u32) < b) =>
			{
				(cluster, ink::GHOST)
			},
			None => (cluster, ink_in(&row.spans, at as u32, &mut span)),
		};
		if use_ligatures && cluster.len() == 1 && is_ligature_byte(cluster.as_bytes()[0]) {
			// A hint is a hard shaping boundary. Keep tab stops in source
			// columns while both single clusters and runs use the shifted pen.
			let room = hints.peek().map_or(6, |h| (h.col - logical).min(6)) as usize;
			let splice = row.preedit.or(row.ghost_inline);
			let inside = |i: usize| splice.is_some_and(|(a, b)| (a..b).contains(&(i as u32)));
			let mut end = at + 1;
			while end - at < room
				&& let Some(&(next, c)) = source.peek()
				&& c.len() == 1
				&& is_ligature_byte(c.as_bytes()[0])
				&& inside(next) == inside(at)
				&& (ink == ink::GHOST || ink_in(&row.spans, next as u32, &mut span) == ink)
			{
				let _ = source.next();
				end += 1;
			}
			draw = &row.text[at..end];
			col += (end - at - 1) as u32;
		}
		let idx = clusters.get(fonts, style, draw);
		for run in &clusters.arena[idx] {
			let run_glyphs = para.run_glyphs(fonts, run, masks[ink as usize], snap, scale);
			for g in &run.glyphs {
				let dev = frac + (dcol as f32).mul_add(m.w, g.x) * scale;
				let (key, pen) = run_glyphs.key(g, dev);
				glyphs.push(Placed { key: key.0, pen, y: g.y, ink });
			}
		}
	}
	row.glyphs = glyphs;
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn inlay_gaps_interrupt_ligatures_and_shift_later_operator_runs() {
		let mut fonts = text::FontSystem::new();
		stencil_theme_geist::GEIST
			.register_fonts(&mut fonts)
			.unwrap();
		let style = TextStyle {
			families: vec![text::Family::from_name("Ioskeley Mono Term")],
			size: 16.0,
			..TextStyle::default()
		};
		let metrics = Metrics { font: style.size, w: 8.0, h: 20.0 };
		let mut cache = Cache::default();
		let mut pens = |row: &mut Row, ligatures| {
			place(
				row,
				metrics,
				4,
				1.0,
				0.0,
				&style,
				&mut cache.clusters,
				&cache.inks.masks,
				TextSnap::Pixel,
				ligatures,
				&cache.para,
				&mut fonts,
			);
			row.glyphs
				.iter()
				.map(|g| (g.key, g.pen))
				.collect::<Vec<_>>()
		};
		let mut hinted = Row { text: "a=>b->c".into(), ..Row::default() };
		for (index, (col, label)) in [(1, "x:"), (1, "abc"), (5, "num:")].into_iter().enumerate() {
			hinted.inlays.push(RowInlay {
				index,
				col,
				width: label.len() as u32,
				text: label.into(),
				kind: 0,
			});
		}
		// The first operator follows both labels, the second is split.
		// Real blank cells provide an independent reference for glyphs and pens.
		let mut spaced = Row { text: "a     =>b-    >c".into(), ..Row::default() };
		for ligatures in [true, false] {
			let expected = pens(&mut spaced, ligatures);
			assert_eq!(expected.last().map(|&(_, x)| x), Some(15.0 * metrics.w));
			assert_eq!(pens(&mut hinted, ligatures), expected);
		}
	}

	#[test]
	fn gutter_grows_only_past_the_minimum_digits() {
		let fixed = GUTTER_LEAD + GUTTER_PAD;
		assert_eq!(gutter_cols(0), fixed + GUTTER_MIN_DIGITS);
		assert_eq!(gutter_cols(9), fixed + 3);
		assert_eq!(gutter_cols(999), fixed + 3);
		assert_eq!(gutter_cols(1000), fixed + 4);
		assert_eq!(gutter_cols(99_999), fixed + 5);
		assert_eq!(gutter_cols(100_000), fixed + 6);
	}
}
