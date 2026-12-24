//! Inline formatting: white-space processing, per-character font matching,
//! shaping, UAX #14 line breaking, Blink line boxes, alignment, ellipsis
//! at the end, in the middle or between path segments ([`EllipsisAt`]),
//! `text-wrap: balance` (long tokens too under `overflow-wrap: anywhere`),
//! intrinsic sizes, UAX #9 bidirectional reordering,
//! hit testing, carets and selections.
//!
//! Lines break in logical order. A paragraph with bidi content
//! ([`crate::bidi::base_level`]) gives each cluster its embedding level,
//! shapes right-to-left runs right to left, places each line's clusters in
//! visual order (rules L1 and L2) and keeps its caret stops in visual order,
//! each knowing its direction; every other paragraph keeps the plain
//! left-to-right path.

use std::{
	borrow::Cow,
	ops::{Deref, Range},
	sync::Arc,
};

use smallvec::SmallVec;
use stencil_math::{Rect, Vec2};
use unicode_bidi::{BidiInfo, Level};

use crate::{
	bidi::{self, Direction, Reset},
	breaks::{self, Break},
	fonts::{FontMetrics, FontSystem, LineHeight, Resolved, TextStyle},
	raster::{GlyphKey, GlyphMask, TextSnap},
	shape::{ShapedGlyph, Shaping, upright_cluster},
};

/// Tolerance for "fits in the available width" comparisons, in CSS px.
const EPSILON: f32 = 1.0 / 128.0;
/// Most lines `text-wrap: balance` rebalances (Blink's `kMaxLinesForBalance`).
const MAX_BALANCED_LINES: usize = 6;
/// Glyphs the buffer paragraphs are placed in may keep room for.
const MAX_KEPT_GLYPHS: usize = 1 << 14;
/// The ellipsis character appended by `text-overflow: ellipsis`.
const ELLIPSIS: &str = "\u{2026}";

/// CSS `overflow-wrap` (`word-break: break-word | break-all` read as
/// `anywhere`): whether lines break inside words, and whether min-content
/// counts those breaks (CSS Text 3 §5.5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OverflowWrap {
	/// Lines break between words only; a longer word overflows.
	#[default]
	Normal,
	/// A word too long for a line of its own breaks inside; min-content
	/// keeps words whole, so a table column still fits its longest word
	/// when it can.
	BreakWord,
	/// As [`Self::BreakWord`], and min-content shrinks to one grapheme.
	Anywhere,
}

impl OverflowWrap {
	/// Whether lines may break inside words.
	#[must_use]
	pub const fn breaks_words(self) -> bool {
		!matches!(self, Self::Normal)
	}
}

/// CSS `white-space`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WhiteSpace {
	/// Collapse spaces, wrap.
	#[default]
	Normal,
	/// Collapse spaces, never soft-wrap.
	NoWrap,
	/// Preserve spaces and newlines, never soft-wrap.
	Pre,
	/// Preserve spaces and newlines, wrap; trailing spaces hang.
	PreWrap,
}

/// CSS `text-wrap`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Wrap {
	/// Greedy line filling.
	#[default]
	Normal,
	/// `balance`: narrowest width with the same line count (≤ 10 lines).
	Balance,
}

/// Where `text-overflow: ellipsis` cuts an overflowing line
/// (`-stencil-ellipsis-at`), measured with the shaped glyphs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EllipsisAt {
	/// `end`: the line keeps its start, the ellipsis ends it.
	#[default]
	End,
	/// `middle`: the line keeps both ends, about half the room each, the
	/// ellipsis between them (file names, commands).
	Middle,
	/// `path`: cuts whole segments between `/` or `\` separators out of the
	/// middle, keeping the leaf (the last segment) whole when it fits beside
	/// the ellipsis, then the segments nearest either end alternately; a
	/// leaf too wide, or text without separators, cuts as `middle`.
	Path,
}

/// CSS `text-align`, physical (callers map `start` / `end` by direction).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Align {
	/// Start of the line.
	#[default]
	Left,
	/// Centered in the available width.
	Center,
	/// End of the line.
	Right,
}

/// Line-relative `vertical-align` of an atomic inline box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BoxAlign {
	/// On the parent baseline, by the box's own baseline.
	#[default]
	Baseline,
	/// `top`: the box's top at the line box top.
	Top,
	/// `bottom`: the box's bottom at the line box bottom.
	Bottom,
}

/// Direction in which the lines of a paragraph stack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WritingMode {
	/// Horizontal lines, stacked downwards.
	#[default]
	HorizontalTb,
	/// Vertical columns, stacked from right to left.
	VerticalRl,
	/// Vertical columns, stacked from left to right.
	VerticalLr,
}

impl WritingMode {
	/// Whether the inline axis is vertical.
	pub const fn is_vertical(self) -> bool {
		!matches!(self, Self::HorizontalTb)
	}

	/// Maps an inline/block rectangle to physical coordinates in a box
	/// whose block size is `block_size`.
	pub fn physical_rect(self, rect: Rect, block_size: f32) -> Rect {
		match self {
			Self::HorizontalTb => rect,
			Self::VerticalRl => Rect::new(block_size - rect.bottom(), rect.x, rect.h, rect.w),
			Self::VerticalLr => Rect::new(rect.y, rect.x, rect.h, rect.w),
		}
	}
}

/// Orientation of glyphs in a vertical line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextOrientation {
	/// Unicode vertical orientation determines which graphemes stay upright.
	#[default]
	Mixed,
	/// Shape all glyphs upright using vertical font metrics.
	Upright,
	/// Shape all glyphs horizontally and turn them clockwise.
	Sideways,
}

impl TextOrientation {
	fn upright(self, mode: WritingMode, grapheme: &str, before: &str) -> bool {
		mode.is_vertical()
			&& match self {
				Self::Mixed => upright_cluster(grapheme, before),
				Self::Upright => true,
				Self::Sideways => false,
			}
	}
}

/// Baseline to align in a font's em box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DominantBaseline {
	/// Alphabetic in horizontal lines, central in vertical lines.
	#[default]
	Auto,
	/// The alphabetic baseline.
	Alphabetic,
	/// The ideographic baseline.
	Ideographic,
	/// Half the x-height above the alphabetic baseline.
	Middle,
	/// Halfway between the typographic ascent and descent.
	Central,
	/// The mathematical baseline.
	Mathematical,
	/// The hanging baseline.
	Hanging,
	/// The text over edge.
	TextTop,
	/// The text under edge.
	TextBottom,
}

impl DominantBaseline {
	fn offset(self, mode: WritingMode, metrics: &FontMetrics) -> f32 {
		match self {
			Self::Auto if mode.is_vertical() => Self::Central.offset(mode, metrics),
			Self::Auto | Self::Alphabetic => 0.0,
			Self::Ideographic | Self::TextBottom => metrics.descent,
			Self::Middle => -metrics.x_height * 0.5,
			Self::Central => (metrics.descent - metrics.ascent) * 0.5,
			Self::Mathematical => -metrics.ascent * 0.5,
			Self::Hanging => -metrics.ascent * 0.8,
			Self::TextTop => -metrics.ascent,
		}
	}
}

/// Span-level line geometry, after resolving inherited CSS and baseline shifts.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SpanStyle {
	/// Used orientation in a vertical line.
	pub orientation: TextOrientation,
	/// The baseline the span contributes to its line.
	pub baseline:    DominantBaseline,
	/// Distance to raise the span toward block-start, in CSS px.
	pub raise:       f32,
}

impl SpanStyle {
	fn shift(self, mode: WritingMode, metrics: &FontMetrics) -> f32 {
		self.baseline.offset(mode, metrics) + self.raise
	}
}

/// Converts a `HarfRust` glyph offset to the paragraph's inline/block axes.
fn glyph_offsets(glyph: &ShapedGlyph, mode: WritingMode, upright: bool) -> (f32, f32) {
	match mode {
		WritingMode::HorizontalTb | WritingMode::VerticalRl if !upright => {
			(glyph.x_offset, glyph.y_offset)
		},
		WritingMode::VerticalRl => (glyph.y_offset, -glyph.x_offset),
		WritingMode::VerticalLr if upright => (glyph.y_offset, glyph.x_offset),
		WritingMode::VerticalLr => (glyph.x_offset, -glyph.y_offset),
		WritingMode::HorizontalTb => unreachable!("horizontal glyphs are not vertically shaped"),
	}
}

fn glyph_baseline(
	style: SpanStyle,
	mode: WritingMode,
	upright: bool,
	metrics: &FontMetrics,
) -> f32 {
	let shift = style.shift(mode, metrics);
	// A vertical origin already sits on the central baseline. Sideways glyphs
	// use the alphabetic origin of the clockwise-turned horizontal font.
	if !mode.is_vertical() {
		return -shift;
	}
	let center = DominantBaseline::Central.offset(mode, metrics);
	if upright {
		center - shift
	} else if mode == WritingMode::VerticalLr {
		2.0 * center - shift
	} else {
		-shift
	}
}

/// Block-level properties of an inline formatting context.
#[derive(Clone, Debug, PartialEq)]
pub struct ParagraphStyle {
	/// `white-space`.
	pub white_space:   WhiteSpace,
	/// `text-wrap`.
	pub wrap:          Wrap,
	/// `overflow-wrap`.
	pub overflow_wrap: OverflowWrap,
	/// `text-overflow: ellipsis`: truncate overflowing lines with "…".
	pub ellipsis:      bool,
	/// `-stencil-ellipsis-at`: where [`Self::ellipsis`] cuts a line. Lines
	/// with bidi content and `line-clamp`'s last line always cut at the end.
	pub ellipsis_at:   EllipsisAt,
	/// `line-clamp`: keep at most this many lines, the last ending in "…"
	/// when lines were cut.
	pub line_clamp:    Option<u32>,
	/// `text-align`.
	pub align:         Align,
	/// `tab-size` in multiples of the space advance.
	pub tab_size:      f32,
	/// Base direction (CSS `direction`, HTML `dir`).
	pub direction:     Direction,
	/// Which physical axes hold lines and columns.
	pub writing_mode:  WritingMode,
	/// Default line geometry of a span.
	pub span_style:    SpanStyle,
	/// Span style overrides in ascending span order.
	pub span_styles:   Vec<(u32, SpanStyle)>,
	/// `text-fit`: scaling each line's text to fill its line box (`None`
	/// is `none`).
	pub fit:           Option<Fit>,
	/// `text-box-trim` of the box whose first and last lines these are.
	pub trim:          TextBoxTrim,
}

/// The over edge `text-box-trim` trims a first line box to: the first value
/// of `text-box-edge` (css-inline-3 §6.3), a metric of the root inline box's
/// primary font measured up from the line's baseline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OverEdge {
	/// `text`: the ascent.
	Text,
	/// `cap`: the cap height.
	Cap,
	/// `ex`: the x-height.
	Ex,
}

/// The under edge `text-box-trim` trims a last line box to: the second value
/// of `text-box-edge`, measured down from the line's baseline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnderEdge {
	/// `text`: the descent.
	Text,
	/// `alphabetic`: the baseline itself.
	Alphabetic,
}

/// `text-box-trim` (css-inline-3 §6.2) as a paragraph takes it.
///
/// It names the sides of the paragraph that are the trimming block
/// container's first and last formatted lines', and the edges they are
/// trimmed to.
///
/// The paragraph's top moves down to the first line's edge, every line
/// moving up as much, and its bottom up to the last line's edge: its height
/// shrinks by both trims. Line boxes keep their whole height (carets,
/// selection highlights and hit testing span it), so the first line starts
/// above the paragraph's top and the last ends below its bottom, as glyphs
/// and boxes reaching past the edges do. An edge outside its line box (a
/// `line-height` smaller than the content area) grows the paragraph
/// instead. Lines laid out around floats ([`layout_around`]) are broken
/// beside them where they were before the trim.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextBoxTrim {
	/// Trims the first line box's top to this edge.
	pub start: Option<OverEdge>,
	/// Trims the last line box's bottom to this edge.
	pub end:   Option<UnderEdge>,
}

/// `text-fit` (CSS Text 5): after wrapping, each line's text scales so the
/// line exactly fills the line box's inline size.
///
/// A line's scaling factor is the one its scalable parts (text, spaces
/// between words) take to make the line fill the available width; boxes,
/// inline edges, tabs and trailing white space keep their size. It scales
/// glyphs, advances and line heights alike, as if the text were set at that
/// font size; line breaks stay where they fell. Intrinsic sizes ignore it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
	/// Which way lines scale.
	pub mode:  FitMode,
	/// Which lines scale, and whether by one factor.
	pub lines: FitLines,
	/// How far a factor goes: its maximum growing, its minimum shrinking.
	pub limit: Option<f32>,
}

/// Which way [`Fit`] scales lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FitMode {
	/// Lines short of the line box scale up; longer ones keep their size.
	Grow,
	/// Lines overflowing the line box scale down; shorter ones keep their
	/// size.
	Shrink,
}

/// Which lines [`Fit`] scales.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FitLines {
	/// Every line, by the smallest line scaling factor.
	Consistent,
	/// Each line by its own, but for the last line and lines ending in a
	/// forced break.
	PerLine,
	/// Each line by its own.
	PerLineAll,
}

/// The smallest factor [`Fit`] scales a line by: text never vanishes.
const MIN_FIT: f32 = 0.01;

impl Fit {
	/// `factor`, the scale that makes a line fill its box, as this fit takes
	/// it: only in its direction, within its limit.
	fn clamp(self, factor: f32) -> f32 {
		match self.mode {
			FitMode::Grow => factor.max(1.0).min(self.limit.unwrap_or(f32::INFINITY)),
			FitMode::Shrink => factor.min(1.0).max(self.limit.unwrap_or(0.0)).max(MIN_FIT),
		}
	}
}

impl Default for ParagraphStyle {
	fn default() -> Self {
		Self {
			white_space:   WhiteSpace::Normal,
			wrap:          Wrap::Normal,
			overflow_wrap: OverflowWrap::Normal,
			ellipsis:      false,
			ellipsis_at:   EllipsisAt::End,
			line_clamp:    None,
			align:         Align::Left,
			tab_size:      8.0,
			direction:     Direction::Ltr,
			writing_mode:  WritingMode::HorizontalTb,
			span_style:    SpanStyle::default(),
			span_styles:   Vec::new(),
			fit:           None,
			trim:          TextBoxTrim::default(),
		}
	}
}

/// One piece of inline content.
#[derive(Clone, Debug, PartialEq)]
pub enum InlineItem {
	/// Styled text of span `span`.
	Text {
		/// Source text (before white-space processing).
		text:  String,
		/// Computed style.
		style: TextStyle,
		/// Caller's span id, echoed in runs, boxes and hit tests.
		span:  u32,
	},
	/// Atomic inline box (inline-block, image, icon) placed by `align`.
	Box {
		/// Width in CSS px.
		width:    f32,
		/// Height in CSS px.
		height:   f32,
		/// Baseline offset from the box top.
		baseline: f32,
		/// Where the box sits in the line box.
		align:    BoxAlign,
		/// Caller's span id.
		span:     u32,
	},
	/// Horizontal margin + border + padding at the start or end of an inline
	/// element. Edges take width but never create break opportunities: a start
	/// edge stays with the content after it, an end edge with the content
	/// before it (Blink's open/close tags).
	Edge {
		/// Width in CSS px.
		width: f32,
		/// Start edge (else end edge).
		start: bool,
		/// Caller's span id.
		span:  u32,
	},
	/// A float among the content (CSS 2.1 §9.5): it takes no room on its
	/// line; the [`Exclusions`] a paragraph is laid out around
	/// ([`layout_around`]) place it when line breaking reaches it, and
	/// shorten the lines beside it. Its margin-box `width` counts in the
	/// paragraph's intrinsic widths, as an unbreakable piece of its own.
	Float {
		/// Margin-box width in CSS px.
		width: f32,
		/// Caller's span id, which [`Exclusions::place`] names.
		span:  u32,
	},
}

/// A laid-out inline formatting context.
///
/// Equality compares the cheap fields first (sizes, the stops per line),
/// where paragraphs that differ nearly always do, and the glyphs last.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Paragraph {
	/// Writing mode used for this paragraph.
	pub writing_mode: WritingMode,
	/// Block extent of the line stack.
	pub height:       f32,
	/// Largest inline extent (excluding hanging spaces); laid out around
	/// floats ([`layout_around`]), the furthest a line's content reaches.
	pub width:        f32,
	/// Widest unbreakable segment, ceiled to 1/64 px.
	pub min_content:  f32,
	/// Width without soft wrapping, ceiled to 1/64 px.
	pub max_content:  f32,
	/// Where [`layout_shaped`] broke the lines and what that tested of the
	/// width, when it read the width nowhere else: [`relayout_shaped`] keeps
	/// the lines whose tests answer the same at another width.
	breaks:           BreakRecord,
	/// Range of `stops` per line.
	line_stops:       Vec<Range<u32>>,
	/// Line boxes in block progression order. Their coordinates, glyph
	/// positions and the paragraph's metrics are in inline/block axes.
	pub lines:        Vec<Line>,
	/// Caret stops of every line (flattened).
	stops:            Vec<Stop>,
	/// Vertical bounds shared by consecutive stops. One band for a label.
	stop_bands:       SmallVec<[StopBand; 1]>,
	/// Caret geometry when there is no line: (x, height).
	empty_caret:      (f32, f32),
	/// Bidi layout: stops in visual order with their own direction.
	bidi:             bool,
	/// Right-to-left base direction.
	rtl:              bool,
	/// The block edge at which a right-to-left stack of columns begins.
	block_size:       f32,
}

/// One line box.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
	/// Block-start edge from the paragraph's block origin.
	pub y:        f32,
	/// Line box's block extent.
	pub height:   f32,
	/// Baseline from the paragraph's block origin.
	pub baseline: f32,
	/// Content width (excluding hanging spaces).
	pub width:    f32,
	/// Glyph runs in visual order.
	pub runs:     Vec<GlyphRun>,
	/// Atomic inline boxes on this line.
	pub boxes:    Vec<PlacedBox>,
}

/// Consecutive glyphs of one span in one font instance.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GlyphRun {
	/// Whether this run uses vertical glyph origins, not sideways glyphs.
	pub upright:        bool,
	/// Block offset of the run's glyph origin from the line baseline.
	pub baseline_shift: f32,
	/// Span id of the source item.
	pub span:           u32,
	/// Font instance id (face, variations, synthetic italic; no size).
	pub font:           u32,
	/// Font size in CSS px.
	pub size:           f32,
	/// Glyphs with positions.
	pub glyphs:         Glyphs,
	/// Inline coordinate of the run's first edge, after alignment.
	pub x:              f32,
	/// Inline extent of the run.
	pub width:          f32,
	/// Byte range in the span's source text.
	pub text_range:     Range<usize>,
}

/// A run's glyphs: a slice of the one buffer its paragraph's runs share.
#[derive(Clone, Default)]
pub struct Glyphs {
	/// `None` while the paragraph is being built, and for no glyphs.
	buffer: Option<Arc<[PlacedGlyph]>>,
	start:  u32,
	len:    u32,
}

impl Glyphs {
	/// `range` of a buffer still being filled ([`Self::seal`]).
	const fn pending(range: Range<usize>) -> Self {
		Self { buffer: None, start: range.start as u32, len: (range.end - range.start) as u32 }
	}

	const fn range(&self) -> Range<usize> {
		self.start as usize..(self.start + self.len) as usize
	}

	fn seal(&mut self, buffer: &Arc<[PlacedGlyph]>) {
		if self.buffer.is_none() && self.len > 0 {
			self.buffer = Some(Arc::clone(buffer));
		}
	}
}

impl From<Vec<PlacedGlyph>> for Glyphs {
	fn from(glyphs: Vec<PlacedGlyph>) -> Self {
		let len = glyphs.len() as u32;
		Self { buffer: (len > 0).then(|| glyphs.into()), start: 0, len }
	}
}

impl Deref for Glyphs {
	type Target = [PlacedGlyph];

	fn deref(&self) -> &[PlacedGlyph] {
		match &self.buffer {
			Some(buffer) => &buffer[self.range()],
			None => &[],
		}
	}
}

impl<'a> IntoIterator for &'a Glyphs {
	type IntoIter = std::slice::Iter<'a, PlacedGlyph>;
	type Item = &'a PlacedGlyph;

	fn into_iter(self) -> Self::IntoIter {
		self.iter()
	}
}

impl std::fmt::Debug for Glyphs {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_list().entries(&**self).finish()
	}
}

impl PartialEq for Glyphs {
	fn eq(&self, other: &Self) -> bool {
		**self == **other
	}
}

/// Places a cluster's glyphs in visual order after a run's glyphs
/// `flat[start..]` and completes each preceding pen's advance.
fn push_cluster_glyphs(
	flat: &mut Vec<PlacedGlyph>,
	start: usize,
	glyphs: &[Glyph],
	at: f32,
	scale: f32,
	cluster: u32,
	pen: &mut f32,
) {
	for glyph in glyphs {
		let next = at + glyph.pen * scale;
		if let Some(previous) = flat[start..].last_mut() {
			previous.advance = next - *pen;
		}
		*pen = next;
		flat.push(PlacedGlyph {
			glyph: glyph.id,
			x: at + glyph.x * scale,
			y: glyph.y * scale,
			cluster,
			advance: 0.0,
		});
	}
}

impl GlyphRun {
	/// Completes the final advance of the run's glyphs `flat[start..]` to the
	/// run's end, then discards invisible glyphs.
	fn finish_glyphs(&mut self, flat: &mut Vec<PlacedGlyph>, start: usize, pen: f32) {
		if let Some(last) = flat[start..].last_mut() {
			last.advance = self.x + self.width - pen;
		}
		if self.invisible() {
			flat.truncate(start);
		}
		self.glyphs = Glyphs::pending(start..flat.len());
	}

	/// Whether the run's font size is 0 (`font-size: 0`): it
	/// keeps its text range and caret stops but paints nothing. Rasterizers
	/// read size 0 as the font's own size (CoreText's 12pt), so a 0px run
	/// must reach none of them.
	fn invisible(&self) -> bool {
		self.size.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater)
	}
}

/// A positioned glyph.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlacedGlyph {
	/// Glyph id in the run's font.
	pub glyph:   u16,
	/// Inline coordinate from the paragraph's inline origin (alignment applied).
	pub x:       f32,
	/// Block offset from the run's origin.
	pub y:       f32,
	/// Byte offset of the glyph's grapheme cluster in the span's source text.
	pub cluster: u32,
	/// Distance to the next pen in visual order, including spacing but not glyph
	/// positioning offsets.
	pub advance: f32,
}

/// A positioned atomic inline box.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlacedBox {
	/// Span id of the box item.
	pub span: u32,
	/// Left edge from the paragraph's left edge.
	pub x:    f32,
	/// Top edge from the paragraph top.
	pub y:    f32,
}

/// Per-run glyph key parameters, uniform across the run's glyphs: the interned
/// sized font, the effective coverage mask and the pen snapping.
#[derive(Clone, Copy, Debug)]
pub struct RunGlyphs {
	/// Interned sized font id.
	sized: u32,
	/// Font instance id and device-pixel size `sized` was interned at, so the
	/// run can be interned smaller for one glyph ([`Self::rescaled`]).
	font:  u32,
	/// Device-pixel font size.
	px:    f32,
	/// Effective coverage mask (color faces override to antialiased).
	mask:  GlyphMask,
	/// Where pens land.
	snap:  TextSnap,
}

impl RunGlyphs {
	/// The same run rasterized at `factor` of its size (never larger), for a
	/// glyph whose ink is wider than the cells it covers: a Nerd Fonts icon
	/// whose face draws it at twice its advance. Pens and shaped positions
	/// stay, so the glyph shrinks inside its cell instead of over its
	/// neighbours.
	pub fn rescaled(&self, fonts: &mut FontSystem, factor: f32) -> Self {
		Self { sized: fonts.sized_font(self.font, self.px * factor), ..*self }
	}

	/// Atlas key and integer device-pixel pen origin for drawing `glyph` at
	/// device x `device_x`. The fractional part selects one of four x bins
	/// (`round(frac * 4)`), or with [`TextSnap::Pixel`] rounds the pen to
	/// the nearest pixel (bin 0); the bitmap's `left` is relative to the
	/// returned origin.
	pub fn key(&self, glyph: &PlacedGlyph, device_x: f32) -> (GlyphKey, f32) {
		self.key_for(glyph.glyph, device_x)
	}

	/// Atlas key and device pen for an already positioned glyph ID.
	pub fn key_for(&self, glyph: u16, device_x: f32) -> (GlyphKey, f32) {
		if self.snap == TextSnap::Pixel {
			return (GlyphKey::new(self.sized, glyph, 0, self.mask), device_x.round());
		}
		let mut origin = device_x.floor();
		let mut bin = ((device_x - origin) * 4.0).round() as u8;
		if bin >= 4 {
			bin = 0;
			origin += 1.0;
		}
		(GlyphKey::new(self.sized, glyph, bin, self.mask), origin)
	}
}

/// A caret stop: one grapheme cluster or box on a line.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Stop {
	/// Span id.
	span:    u32,
	/// Source byte range.
	start:   u32,
	/// Source byte end.
	end:     u32,
	/// Left edge.
	x0:      f32,
	/// Right edge.
	x1:      f32,
	/// Forced line break.
	newline: bool,
	/// Right-to-left text: the caret before it is at `x1`.
	rtl:     bool,
}

/// A run of caret stops sharing the same inline box content height and
/// position. Its end is the next band's start or the end of the paragraph.
#[derive(Clone, Copy, Debug, PartialEq)]
struct StopBand {
	start:  u32,
	top:    f32,
	bottom: f32,
}

impl Paragraph {
	/// Called before appending a non-empty run of stops.
	fn start_band(&mut self, top: f32, bottom: f32) {
		if self
			.stop_bands
			.last()
			.is_none_or(|b| b.top != top || b.bottom != bottom)
		{
			self
				.stop_bands
				.push(StopBand { start: self.stops.len() as u32, top, bottom });
		}
	}

	/// A line's stops paired with their original, unrounded vertical bounds.
	fn bounded_stops(&self, range: Range<u32>) -> impl Iterator<Item = (&Stop, &StopBand)> {
		let first = self
			.stop_bands
			.partition_point(|b| b.start <= range.start)
			.saturating_sub(1);
		let mut bands = &self.stop_bands[first..];
		let stops = &self.stops[range.start as usize..range.end as usize];
		range.zip(stops).map(move |(i, stop)| {
			if bands.get(1).is_some_and(|b| b.start == i) {
				bands = &bands[1..];
			}
			(stop, &bands[0])
		})
	}
}

impl Stop {
	/// X of the caret before this stop's text.
	const fn leading(&self) -> f32 {
		if self.rtl { self.x1 } else { self.x0 }
	}

	/// X of the caret after this stop's text.
	const fn trailing(&self) -> f32 {
		if self.rtl { self.x0 } else { self.x1 }
	}

	/// Source offset of the caret at the left edge.
	const fn left_offset(&self) -> u32 {
		if self.rtl { self.end } else { self.start }
	}

	/// Source offset of the caret at the right edge.
	const fn right_offset(&self) -> u32 {
		if self.rtl { self.start } else { self.end }
	}
}

/// What a grapheme cluster is for breaking and positioning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
	/// Visible text.
	Text,
	/// U+0020 space.
	Space,
	/// Preserved tab.
	Tab,
	/// Preserved newline (forced break).
	Newline,
	/// Atomic inline box.
	Box,
	/// Start edge of an inline element (glued to what follows).
	EdgeStart,
	/// End edge of an inline element (glued to what precedes).
	EdgeEnd,
	/// A float: no room on its line, placed by the [`Exclusions`].
	Float,
}

/// A grapheme cluster (or box) of the processed paragraph text.
#[derive(Clone, Copy, Debug)]
struct Cluster {
	/// Item index.
	item:   u32,
	/// Source byte range in the item's text.
	orig:   (u32, u32),
	/// Advance including letter-spacing (tabs resolve at placement).
	width:  f32,
	/// Range into `Prepared::glyphs`, or (glyph id, y offset bits) when
	/// this cluster's run stores one glyph at each pen ([`Run::at_pen`]).
	glyphs: (u32, u32),
	/// Shaping run, `u32::MAX` when unshaped.
	run:    u32,
	/// Classification.
	kind:   Kind,
	/// Break opportunity after this cluster.
	brk:    Break,
	/// Bidi embedding level (0 without bidi content).
	level:  u8,
	/// White space or isolate formatting for bidi rule L1.
	white:  bool,
}

/// A positioned glyph relative to its cluster's pen position.
#[derive(Clone, Copy, Debug)]
struct Glyph {
	/// Glyph id.
	id:  u16,
	/// X from the cluster start, including the shaper's positioning offset.
	x:   f32,
	/// Y offset from the baseline.
	y:   f32,
	/// Pen x from the cluster start before the positioning offset.
	pen: f32,
}

/// A shaping run: consecutive clusters of one item in one font instance.
#[derive(Clone, Copy, Debug)]
struct Run {
	/// First cluster after the run in logical order.
	end:            usize,
	/// One glyph per cluster, at the pen, in a unidirectional paragraph.
	/// Its id and vertical offset fit in the cluster's two range words.
	at_pen:         bool,
	/// Font instance id.
	font:           u32,
	/// Line-box extent above the baseline (with half-leading).
	above:          f32,
	/// Line-box extent below the baseline (with half-leading).
	below:          f32,
	/// Whether the run uses vertical glyph origins.
	upright:        bool,
	/// Block offset of the glyph origin from the line baseline.
	baseline_shift: f32,
}

/// Per-item data.
#[derive(Clone, Copy, Debug, Default)]
struct ItemInfo {
	/// Span id.
	span:        u32,
	/// Primary font instance, also used to shape fully covered runs.
	primary:     u32,
	/// Strut above the baseline (primary font + half-leading).
	above:       f32,
	/// Strut below the baseline.
	below:       f32,
	/// Content area ascent (primary font).
	ascent:      f32,
	/// Content area descent.
	descent:     f32,
	/// Cap height of the primary font (text items).
	cap_height:  f32,
	/// X-height of the primary font (text items).
	x_height:    f32,
	/// Tab stop interval.
	tab:         f32,
	/// Space advance (for the half-space tab rule).
	space:       f32,
	/// Whether this is a text item.
	text:        bool,
	/// Font size (text items).
	size:        f32,
	/// `line-height` (text items), for struts scaled by [`Fit`].
	line_height: LineHeight,
	/// Line-relative alignment (boxes).
	align:       BoxAlign,
	/// The text's own `white-space` never soft-wraps ([`TextStyle::nowrap`]).
	nowrap:      bool,
	/// Typographic baseline and orientation for this span.
	axes:        SpanStyle,
}

impl ItemInfo {
	/// Strut `(above, below)` of this item's text (or a run of it) scaled
	/// `scale` times: a fixed `line-height` keeps its height around the
	/// scaled content area, any other scales with the font. The half-leading
	/// floors to whole device px at `device` px per CSS px ([`strut`]).
	fn scaled(&self, (above, below): (f32, f32), scale: f32, device: f32) -> (f32, f32) {
		if scale == 1.0 || !self.text {
			return (above, below);
		}
		match self.line_height {
			LineHeight::Px(height) => {
				let (ascent, descent) = (self.ascent * scale, self.descent * scale);
				let above = ascent + ((height - ascent - descent) * device * 0.5).floor() / device;
				(above, height - above)
			},
			_ => (above * scale, below * scale),
		}
	}
}

/// A span's paragraph bytes and, only when rewritten, its source map offset.
struct SpanRange {
	bytes:   Range<usize>,
	offsets: Option<usize>,
}

/// Logical levels and the visual-to-logical map, reused across lines.
#[derive(Default)]
struct BidiLine {
	levels: Vec<u8>,
	order:  Vec<u32>,
}

/// Shaped, segmented paragraph content ready for line breaking.
struct Prepared {
	/// Clusters in logical order.
	clusters:     Vec<Cluster>,
	/// Positioned glyphs referenced by clusters.
	glyphs:       Vec<Glyph>,
	/// Total, including glyphs stored directly in their clusters.
	glyph_count:  usize,
	/// Shaping runs.
	runs:         Vec<Run>,
	/// Per-item data.
	items:        Vec<ItemInfo>,
	/// White-space mode.
	white_space:  WhiteSpace,
	/// Only text and spaces, with no tabs, inline objects or forced breaks.
	plain:        bool,
	/// First text item (paragraph strut and ellipsis style).
	first_text:   Option<usize>,
	/// Paragraph embedding level when the text has bidi content.
	level:        Option<u8>,
	/// Writing axes the text was shaped in.
	writing_mode: WritingMode,
	/// Device px per CSS px the text was shaped for
	/// ([`FontSystem::device_scale`]).
	device:       f32,
}

/// A paragraph's content shaped and segmented ([`shape`]).
///
/// [`layout_shaped`] lays it out at any width: re-wrapping the same content
/// at another width (a box resized) skips white-space processing, font
/// matching and shaping.
pub struct Shaped {
	prepared: Prepared,
	/// Min- and max-content widths, independent of the width the lines wrap at.
	widths:   (f32, f32),
	/// Whether min-content may break between graphemes.
	anywhere: bool,
}

impl std::fmt::Debug for Shaped {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Shaped")
			.field("clusters", &self.prepared.clusters.len())
			.field("glyphs", &self.prepared.glyph_count)
			.finish_non_exhaustive()
	}
}

impl Shaped {
	/// Min- and max-content widths without laying out lines or placing glyphs.
	pub const fn intrinsic_widths(&self) -> (f32, f32) {
		self.widths
	}

	/// Takes the sizes of the atomic boxes and floats in `items`, the items
	/// this was shaped from but for those sizes: what shaping `items` again
	/// gives, without shaping their text (a box's size feeds only its own
	/// cluster and line-box extents).
	pub fn resize_boxes(&mut self, items: &[InlineItem]) {
		let prepared = &mut self.prepared;
		for cluster in &mut prepared.clusters {
			match (cluster.kind, &items[cluster.item as usize]) {
				(Kind::Box, InlineItem::Box { width, .. })
				| (Kind::Float, InlineItem::Float { width, .. }) => cluster.width = *width,
				_ => {},
			}
		}
		for (info, item) in prepared.items.iter_mut().zip(items) {
			if let &InlineItem::Box { height, baseline, .. } = item {
				info.above = baseline;
				info.below = height - baseline;
				info.ascent = baseline;
				info.descent = height - baseline;
			}
		}
		self.widths = prepared.intrinsic(self.anywhere);
	}
}

/// Shapes `items` for [`layout_shaped`], which must get the same `items`
/// and `para`.
pub fn shape(fonts: &mut FontSystem, items: &[InlineItem], para: &ParagraphStyle) -> Shaped {
	let prepared = Prepared::new(fonts, items, para);
	let anywhere = para.overflow_wrap == OverflowWrap::Anywhere;
	let widths = prepared.intrinsic(anywhere);
	Shaped { prepared, widths, anywhere }
}

/// Lays out `items` into lines no wider than `max_width` (unbounded when
/// `None`).
pub fn layout(
	fonts: &mut FontSystem,
	items: &[InlineItem],
	max_width: Option<f32>,
	para: &ParagraphStyle,
) -> Paragraph {
	let shaped = shape(fonts, items, para);
	// Shaped for this layout alone: nothing lays it out again.
	lay_out(fonts, &shaped, items, max_width, para, Reuse::Never).unwrap_or_default()
}

/// [`layout`] of content [`shape`] shaped from the same `items` and `para`.
pub fn layout_shaped(
	fonts: &mut FontSystem,
	shaped: &Shaped,
	items: &[InlineItem],
	max_width: Option<f32>,
	para: &ParagraphStyle,
) -> Paragraph {
	lay_out(fonts, shaped, items, max_width, para, Reuse::Later).unwrap_or_default()
}

/// [`layout_shaped`] at `max_width` of the content `previous` is a
/// [`layout_shaped`] of (the same `shaped`, `items` and `para`) at another
/// width: `None` when the layout equals `previous`.
///
/// Left-aligned lines that no ellipsis cuts, no text fit scales and no
/// balancing, `line-clamp` or box trim moves read the width only to break:
/// a line whose fit tests (does the content up to here fit?) answer as they
/// did breaks where it did, from where the line before it did. A box
/// resized by a few pixels keeps most of its paragraphs, neither breaking
/// nor building their lines again, and the leading lines of the rest, which
/// it copies.
pub fn relayout_shaped(
	fonts: &mut FontSystem,
	shaped: &Shaped,
	items: &[InlineItem],
	max_width: Option<f32>,
	para: &ParagraphStyle,
	previous: &Paragraph,
) -> Option<Paragraph> {
	lay_out(fonts, shaped, items, max_width, para, Reuse::From(previous))
}

/// What a layout reuses of an earlier one, or keeps for a later one
/// ([`lay_out`]).
#[derive(Clone, Copy)]
enum Reuse<'a> {
	/// Neither: the content is shaped for this layout alone.
	Never,
	/// Nothing yet; a later [`relayout_shaped`] may reuse this layout.
	Later,
	/// What still stands of `previous` ([`relayout_shaped`]).
	From(&'a Paragraph),
}

/// [`layout_shaped`], or [`relayout_shaped`] of a previous layout: `None`
/// only when that stands whole.
fn lay_out(
	fonts: &mut FontSystem,
	shaped: &Shaped,
	items: &[InlineItem],
	max_width: Option<f32>,
	para: &ParagraphStyle,
	reuse: Reuse<'_>,
) -> Option<Paragraph> {
	let prepared = &shaped.prepared;
	let available = room(max_width, para);
	let break_anywhere = para.overflow_wrap.breaks_words();
	// Left-aligned lines that no ellipsis cuts, no text fit scales and no
	// balancing, clamp or box trim moves read the width only to break.
	let width_free = para.align == Align::Left
		&& !para.ellipsis
		&& para.fit.is_none()
		&& para.wrap != Wrap::Balance
		&& para.line_clamp.is_none()
		&& para.trim.start.is_none()
		&& para.trim.end.is_none();
	if !width_free || matches!(reuse, Reuse::Never) {
		let mut lines: LineRanges = prepared.line_ranges(available, break_anywhere).collect();
		if para.wrap == Wrap::Balance
			&& let Some(width) = available
		{
			prepared.balance(width, break_anywhere, &mut lines);
		}
		let kept = para
			.line_clamp
			.map_or(lines.len(), |n| lines.len().min(n as usize));
		let clamped = kept < lines.len();
		lines.truncate(kept);
		return Some(prepared.build(
			fonts,
			items,
			&lines,
			max_width,
			para,
			clamped,
			shaped.widths,
			None,
			None,
		));
	}
	let previous = match reuse {
		Reuse::From(previous) => previous.breaks.0.as_ref().map(|breaks| (previous, breaks)),
		Reuse::Never | Reuse::Later => None,
	};
	let standing = previous.map_or(0, |(_, breaks)| breaks.standing(available));
	if previous.is_some_and(|(_, breaks)| standing == breaks.lines.len()) {
		return None;
	}
	let mut ends: Vec<LineBreak> =
		previous.map_or_else(Vec::new, |(_, breaks)| breaks.lines[..standing].to_vec());
	let mut start = ends.last().map_or(0, |line| line.end as usize);
	while start < prepared.clusters.len() {
		let mut reach = Reach::new();
		let end = prepared.break_line(
			start,
			available.unwrap_or(f32::INFINITY),
			available.is_some(),
			break_anywhere,
			|_, _| None,
			&mut reach,
		);
		ends.push(LineBreak { end: end as u32, reach });
		start = end;
	}
	let lines: LineRanges = ends
		.iter()
		.scan(0, |start, line| {
			let range = *start..line.end as usize;
			*start = range.end;
			Some(range)
		})
		.collect();
	let copied = previous
		.filter(|_| standing > 0)
		.map(|(previous, _)| (previous, standing));
	let mut paragraph =
		prepared.build(fonts, items, &lines, max_width, para, false, shaped.widths, None, copied);
	paragraph.breaks =
		BreakRecord(Some(Breaks { room: available.is_some(), lines: ends.into_boxed_slice() }));
	Some(paragraph)
}

/// The width lines break in at `max_width`: `None` when they break only
/// where forced.
fn room(max_width: Option<f32>, para: &ParagraphStyle) -> Option<f32> {
	let wraps = matches!(para.white_space, WhiteSpace::Normal | WhiteSpace::PreWrap);
	max_width.filter(|w| wraps && w.is_finite())
}

/// A paragraph's [`Breaks`], when [`layout_shaped`] read the width only to
/// break its lines. A record for [`relayout_shaped`], no part of the layout:
/// paragraphs compare equal whatever theirs hold.
#[derive(Clone, Debug, Default)]
struct BreakRecord(Option<Breaks>);

impl PartialEq for BreakRecord {
	fn eq(&self, _: &Self) -> bool {
		true
	}
}

/// Where [`layout_shaped`] broke a paragraph's lines, and what that tested
/// of the width.
#[derive(Clone, Debug)]
struct Breaks {
	/// Whether the lines broke in a width (else only where forced).
	room:  bool,
	/// Each line's end and fit tests.
	lines: Box<[LineBreak]>,
}

impl Breaks {
	/// How many leading lines break as they did when breaking in `room`
	/// (`None`: only where forced).
	fn standing(&self, room: Option<f32>) -> usize {
		match (self.room, room) {
			(false, None) => self.lines.len(),
			(true, Some(available)) => self
				.lines
				.iter()
				.take_while(|line| line.reach.holds(available))
				.count(),
			_ => 0,
		}
	}
}

/// Where a line ended and what its breaking tested ([`Breaks`]).
#[derive(Clone, Copy, Debug)]
struct LineBreak {
	/// The cluster after the line.
	end:   u32,
	/// The fit tests that ended it there.
	reach: Reach,
}

/// What greedy breaking of a line ([`Prepared::break_line`]) learned of the
/// room it had: the widest content whose fit steered where the line ended
/// and the narrowest content that ended it by overflowing. A room those
/// tests answer the same in ends the line at the same cluster.
#[derive(Clone, Copy, Debug)]
struct Reach {
	/// The widest content that had to fit.
	fit:      f32,
	/// The narrowest content that had to overflow.
	overflow: f32,
}

impl Reach {
	/// Nothing tested yet.
	const fn new() -> Self {
		Self { fit: f32::NEG_INFINITY, overflow: f32::INFINITY }
	}

	/// Content `x` wide fit the line, which a narrower room overflowing it
	/// would end elsewhere.
	const fn fits(&mut self, x: f32) {
		self.fit = self.fit.max(x);
	}

	/// Content `x` wide overflowed the line, which a wider room fitting it
	/// would end elsewhere.
	const fn overflows(&mut self, x: f32) {
		self.overflow = self.overflow.min(x);
	}

	/// The line broke inside a word (`overflow-wrap`), measuring the room
	/// past the fit tests: no other room is known to end it the same.
	const fn measured(&mut self) {
		self.fit = f32::INFINITY;
	}

	/// Whether every test answers as it did in room `available` (the tests
	/// compare as [`Prepared::break_line`] does; `fit` is never NaN).
	fn holds(self, available: f32) -> bool {
		self.fit <= available + EPSILON && self.overflow > available + EPSILON
	}
}

/// The floats beside a paragraph, as [`layout_around`] asks for them.
///
/// The room its lines get beside the floats of the block formatting context
/// it is laid out in, and the placement of the floats among its content
/// (CSS 2.1 §9.5). Every length is in CSS px from the paragraph's top-left
/// corner.
pub trait Exclusions {
	/// The free inline extent `(left, width)` for a line box whose top is
	/// at `y` and that is `height` tall: the paragraph's width but what the
	/// floats beside the line take.
	fn band(&mut self, y: f32, height: f32) -> (f32, f32);

	/// The nearest bottom edge below `y` of the floats beside the band
	/// `[y, y + height)`; `None` when no float is beside it. A line whose
	/// content does not fit beside them moves down there.
	fn below(&mut self, y: f32, height: f32) -> Option<f32>;

	/// Places the float of [`InlineItem::Float`] `span`, which line breaking
	/// met on the line whose top is at `y`. `room` is what the line has
	/// left beside its content: the float goes on the line only when it
	/// fits there. `None` places it at `y` whatever room the line has (the
	/// line holds nothing yet, or the float waited for the line to end).
	/// Returns whether it placed the float; one it did not place is placed
	/// below the line once the line is broken.
	fn place(&mut self, span: u32, y: f32, room: Option<f32>) -> bool;
}

/// [`layout_shaped`] of a paragraph `width` wide whose lines go beside the
/// floats of `exclusions`.
///
/// Each line box is shortened to the band the floats leave it (a line no
/// content fits beside them moves below them),
/// and the [`InlineItem::Float`]s among the content are placed as line
/// breaking reaches them. Lines align in their bands; empty lines (floats
/// and collapsible spaces alone) give no line box. Lines are not balanced
/// (`text-wrap: balance` breaks greedily) and `text-fit` scales them to
/// `width`.
pub fn layout_around(
	fonts: &mut FontSystem,
	shaped: &Shaped,
	items: &[InlineItem],
	width: f32,
	para: &ParagraphStyle,
	exclusions: &mut dyn Exclusions,
) -> Paragraph {
	let _span = tracing::trace_span!("text_layout_around", count = items.len()).entered();
	let prepared = &shaped.prepared;
	let wraps = matches!(para.white_space, WhiteSpace::Normal | WhiteSpace::PreWrap);
	let mut lines = Vec::new();
	let mut bands = Vec::new();
	let break_anywhere = para.overflow_wrap.breaks_words();
	prepared.break_around(wraps, break_anywhere, exclusions, &mut lines, &mut bands);
	let intrinsic = shaped.widths;
	let kept = para
		.line_clamp
		.map_or(lines.len(), |n| lines.len().min(n as usize));
	let clamped = kept < lines.len();
	lines.truncate(kept);
	bands.truncate(kept);
	prepared.build(fonts, items, &lines, Some(width), para, clamped, intrinsic, Some(&bands), None)
}

/// Most labels and short paragraphs never spill their line ranges to the heap.
type LineRanges = SmallVec<[Range<usize>; 4]>;

/// Scratch pen positions; short labels need no backing allocation.
type Positions = SmallVec<[f32; 32]>;

/// Where a line laid out around floats goes ([`Prepared::break_around`]).
#[derive(Clone, Copy, Debug)]
struct Band {
	/// Top edge from the paragraph top.
	y:     f32,
	/// Left edge of the room the floats leave.
	left:  f32,
	/// Width of that room.
	width: f32,
	/// The line holds only floats and collapsible spaces: no line box.
	empty: bool,
}

/// Most times a line beside floats is broken again at one height because
/// its line box came out taller than the band it was broken in.
const MAX_BAND_TRIES: u32 = 4;

/// Splits the half-leading of `line_height` above/below like `LayoutNG`
/// (`CalculateLeadingSpace`: the ascent side gets the floored half), in
/// layout units of `device` px per CSS px as Blink lays out under
/// zoom-for-DSF: the height quantized to 1/64 device px, the half floored
/// to a whole device px.
fn strut(metrics: &FontMetrics, line_height: LineHeight, size: f32, device: f32) -> (f32, f32) {
	let height = (metrics.line_height(line_height, size) * device * 64.0).round() / 64.0;
	let leading = height - (metrics.ascent + metrics.descent) * device;
	let above = (leading * 0.5).floor();
	(metrics.ascent + above / device, metrics.descent + (leading - above) / device)
}

/// Advance of a tab at line position `x`.
fn tab_advance(tab: f32, space: f32, x: f32) -> f32 {
	if tab <= 0.0 {
		return 0.0;
	}
	let mut next = ((x / tab).floor() + 1.0) * tab;
	if next - x < space * 0.5 {
		next += tab;
	}
	next - x
}

/// Ceils to `LayoutUnit` precision (1/64 px) like Blink's intrinsic sizes.
fn ceil_layout_unit(value: f32) -> f32 {
	(value * 64.0).ceil() / 64.0
}

impl Prepared {
	/// White-space processing, segmentation, font matching and shaping.
	fn new(fonts: &mut FontSystem, items: &[InlineItem], para: &ParagraphStyle) -> Self {
		let mut text = Cow::Borrowed("");
		let mut map = Vec::new();
		let mut ranges = SmallVec::<[SpanRange; 4]>::with_capacity(items.len());
		let mut has_tabs = false;
		let mut prev_space = true;
		for item in items {
			let start = text.len();
			let offsets = match item {
				InlineItem::Text { text: source, style, .. } => breaks::process(
					source,
					para.white_space,
					style.transform,
					&mut text,
					&mut map,
					&mut prev_space,
				),
				InlineItem::Box { .. } => {
					text.to_mut().push('\u{fffc}');
					prev_space = false;
					None
				},
				// Edges and floats leave adjacent text together for break analysis.
				InlineItem::Edge { .. } | InlineItem::Float { .. } => None,
			};
			ranges.push(SpanRange { bytes: start..text.len(), offsets });
		}

		let mut infos = Vec::with_capacity(items.len());
		let mut first_text = None;
		let mut text_items = 0;
		let mut text_chars = 0;
		for (index, item) in items.iter().enumerate() {
			infos.push(match item {
				InlineItem::Text { style, span, .. } => {
					text_items += 1;
					// At most four bytes per scalar. Do not scan a long
					// span just to cap the initial reservation.
					if text_chars < 1024 {
						let bytes = &ranges[index].bytes;
						text_chars += if bytes.len() >= 4096 {
							1024
						} else {
							text[bytes.clone()].chars().count()
						};
					}
					if first_text.is_none() {
						first_text = Some(index);
					}
					let primary = fonts.primary_font(style);
					let metrics = fonts.font_metrics(primary, style.size);
					let axes = para
						.span_styles
						.binary_search_by_key(span, |(span, _)| *span)
						.ok()
						.map_or(para.span_style, |i| para.span_styles[i].1);
					let shift = axes.shift(para.writing_mode, &metrics);
					let (above, below) =
						strut(&metrics, style.line_height, style.size, fonts.device_scale());
					let mut info = ItemInfo {
						primary,
						span: *span,
						above: above + shift,
						below: below - shift,
						ascent: metrics.ascent + shift,
						descent: metrics.descent - shift,
						cap_height: metrics.cap_height + shift,
						x_height: metrics.x_height + shift,
						axes,
						text: true,
						size: style.size,
						line_height: style.line_height,
						nowrap: style.nowrap,
						..ItemInfo::default()
					};
					if text[ranges[index].bytes.clone()].contains('\t') {
						has_tabs = true;
						let mut shaped = Vec::new();
						let upright = axes.orientation.upright(para.writing_mode, " ", "");
						let mode = Shaping::new(style).for_run(style.kerning, upright, false);
						if upright {
							fonts.shape_upright(primary, style.size, mode, " ", &mut shaped);
						} else {
							fonts.shape(primary, style.size, mode, " ", &mut shaped);
						}
						info.space = shaped.iter().map(|g| g.advance).sum::<f32>()
							+ style.letter_spacing
							+ style.word_spacing;
						info.tab = info.space * para.tab_size;
					}
					info
				},
				&InlineItem::Box { height, baseline, align, span, .. } => ItemInfo {
					span,
					above: baseline,
					below: height - baseline,
					ascent: baseline,
					descent: height - baseline,
					align,
					..ItemInfo::default()
				},
				&(InlineItem::Edge { span, .. } | InlineItem::Float { span, .. }) => {
					ItemInfo { span, ..ItemInfo::default() }
				},
			});
		}

		// One cluster per scalar in ordinary prose, not per UTF-8 byte.
		// Each non-text item contributes exactly one cluster.
		let non_text = items.len() - text_items;
		let estimate = text_chars.min(1024) + non_text;
		let mut clusters = Vec::with_capacity(estimate);
		// The clusters partition the processed text. Edges and floats span
		// no bytes, so consecutive boundaries can coincide. Only shaping and
		// break analysis need these offsets; rewraps use the source ranges.
		let mut starts = std::mem::take(&mut fonts.shaping.starts);
		starts.reserve(estimate + 1);
		let mut item_clusters = SmallVec::<[Range<usize>; 4]>::with_capacity(items.len());
		for (index, item) in items.iter().enumerate() {
			let SpanRange { bytes: range, offsets } = &ranges[index];
			let first = clusters.len();
			if !matches!(item, InlineItem::Text { .. }) {
				starts.push(range.start as u32);
			}
			match item {
				InlineItem::Box { width, .. } => clusters.push(Cluster {
					item:   index as u32,
					orig:   (0, 1),
					width:  *width,
					glyphs: (0, 0),
					run:    u32::MAX,
					kind:   Kind::Box,
					brk:    Break::None,
					level:  0,
					white:  false,
				}),
				&InlineItem::Float { width, .. } => clusters.push(Cluster {
					item: index as u32,
					orig: (0, 1),
					width,
					glyphs: (0, 0),
					run: u32::MAX,
					kind: Kind::Float,
					brk: Break::None,
					level: 0,
					white: false,
				}),
				&InlineItem::Edge { width, start, .. } => clusters.push(Cluster {
					item: index as u32,
					orig: (0, 1),
					width,
					glyphs: (0, 0),
					run: u32::MAX,
					kind: if start {
						Kind::EdgeStart
					} else {
						Kind::EdgeEnd
					},
					brk: Break::None,
					level: 0,
					white: false,
				}),
				InlineItem::Text { text: source, .. } => {
					for (offset, grapheme) in xutf::grapheme_indices_str(&text[range.clone()]) {
						let start = range.start + offset;
						let end = start + grapheme.len();
						let orig = if let Some(at) = offsets {
							let next = if end < range.end {
								map[at + offset + grapheme.len()]
							} else {
								source.len() as u32
							};
							(map[at + offset], next)
						} else {
							(offset as u32, (offset + grapheme.len()) as u32)
						};
						starts.push(start as u32);
						clusters.push(Cluster {
							item: index as u32,
							orig,
							width: 0.0,
							glyphs: (0, 0),
							run: u32::MAX,
							kind: match grapheme {
								"\n" => Kind::Newline,
								"\t" => Kind::Tab,
								" " => Kind::Space,
								_ => Kind::Text,
							},
							brk: Break::None,
							level: 0,
							white: false,
						});
					}
				},
			}
			item_clusters.push(first..clusters.len());
		}
		starts.push(text.len() as u32);

		// Text that never wraps breaks only where it is forced (UAX #14's BK,
		// CR, LF and NL classes): without those characters it needs no break
		// analysis, the bulk of preparing a terminal row, which repaints
		// every frame while a program streams output.
		let wraps = matches!(para.white_space, WhiteSpace::Normal | WhiteSpace::PreWrap);
		let forced = text.contains(breaks::FORCED);
		if wraps || forced {
			let mut cursor = 0;
			breaks::opportunities(&text, |at, brk| {
				while cursor < clusters.len() && (starts[cursor + 1] as usize) < at {
					cursor += 1;
				}
				if cursor < clusters.len() && starts[cursor + 1] as usize == at {
					// The break goes after end edges sitting at `at` and before
					// start edges (which follow them in logical order).
					let mut target = cursor;
					while target + 1 < clusters.len()
						&& clusters[target + 1].kind == Kind::EdgeEnd
						&& starts[target + 2] as usize == at
					{
						target += 1;
					}
					clusters[target].brk = brk;
				}
			});
		}

		let upright =
			|info: &ItemInfo| info.text && info.axes.orientation == TextOrientation::Upright;
		let vertical = para.writing_mode.is_vertical();
		let direction = if vertical && para.span_style.orientation == TextOrientation::Upright {
			Direction::Ltr
		} else {
			para.direction
		};
		let base = bidi::base_level(&text, direction);
		let bidi_text = if base.is_some() && vertical && infos.iter().any(upright) {
			// Upright text participates in bidi as strong LTR. Keep the
			// original offsets and the actual content used by shaping.
			let mut bidi_text = text.as_ref().to_owned();
			for (span, info) in ranges.iter().zip(&infos) {
				let range = &span.bytes;
				if upright(info) {
					for (at, ch) in text[range.clone()].char_indices() {
						if !ch.is_whitespace() {
							let at = range.start + at;
							let len = ch.len_utf8();
							bidi_text.replace_range(at..at + len, ["A", "À", "一", "𠀀"][len - 1]);
						}
					}
				}
			}
			Some(bidi_text)
		} else {
			None
		};
		let level = bidi_text
			.as_deref()
			.map_or(base, |text| bidi::base_level(text, direction));
		if let Some(base) = level {
			assign_levels(&mut clusters, &starts, bidi_text.as_deref().unwrap_or(&text), base);
		}
		let text_clusters = clusters.len() - non_text;
		let mut prepared = Self {
			clusters,
			// Bidi always uses positioned glyphs. Other paragraphs may not
			// need this buffer at all.
			glyphs: Vec::with_capacity(if level.is_some() {
				text_clusters.min(1024)
			} else {
				0
			}),
			glyph_count: 0,
			runs: Vec::with_capacity(text_items.min(text_clusters)),
			items: infos,
			white_space: para.white_space,
			plain: non_text == 0 && !has_tabs && !forced,
			first_text,
			level: level.map(|base| base.number()),
			writing_mode: para.writing_mode,
			device: fonts.device_scale(),
		};
		prepared.keep_nowrap_whole();
		prepared.shape_items(fonts, items, &text, &item_clusters, &starts);
		if starts.capacity() <= 4096 {
			starts.clear();
			fonts.shaping.starts = starts;
		}
		prepared
	}

	/// Whether the boundary before cluster `at` lies inside text that keeps
	/// to one line ([`TextStyle::nowrap`]): the visible clusters either side
	/// of it (inline edges skipped) are both such text.
	fn inside_nowrap(&self, at: usize) -> bool {
		let nowrap = |cluster: &Cluster| {
			matches!(cluster.kind, Kind::Text | Kind::Space | Kind::Tab)
				&& self.items[cluster.item as usize].nowrap
		};
		let edge = |cluster: &&Cluster| matches!(cluster.kind, Kind::EdgeStart | Kind::EdgeEnd);
		let before = self.clusters[..at.min(self.clusters.len())]
			.iter()
			.rev()
			.find(|c| !edge(c));
		let after = self
			.clusters
			.get(at..)
			.and_then(|rest| rest.iter().find(|c| !edge(c)));
		before.is_some_and(nowrap) && after.is_some_and(nowrap)
	}

	/// Takes away the soft wrap opportunities inside text that keeps to one
	/// line ([`Self::inside_nowrap`]); forced breaks stay.
	fn keep_nowrap_whole(&mut self) {
		if !self.items.iter().any(|item| item.nowrap) {
			return;
		}
		for index in 0..self.clusters.len() {
			if self.clusters[index].brk == Break::Allowed && self.inside_nowrap(index + 1) {
				self.clusters[index].brk = Break::None;
			}
		}
	}

	/// Font matching per grapheme and shaping of each same-font run.
	fn shape_items(
		&mut self,
		fonts: &mut FontSystem,
		items: &[InlineItem],
		text: &str,
		item_clusters: &[Range<usize>],
		starts: &[u32],
	) {
		let mut chain: Vec<Resolved> = std::mem::take(&mut fonts.shaping.chain);
		let mut segments = SmallVec::<[(Range<usize>, u32, bool); 4]>::new();
		let mut shaped = std::mem::take(&mut fonts.shaping.scratch);
		let mut items = items.iter().enumerate().peekable();
		while let Some((index, item)) = items.next() {
			let InlineItem::Text { style, .. } = item else {
				continue;
			};
			// A text-node boundary (such as an editor's caret) does not interrupt
			// kerning or ligatures. Boxes, inline edges and style changes do.
			let info = self.items[index];
			let mut range = item_clusters[index].clone();
			while let Some((next, _)) = items.next_if(|&(next, item)| {
				matches!(item, InlineItem::Text { style: other, .. } if other == style)
					&& self.items[next].axes == info.axes
			}) {
				range.end = item_clusters[next].end;
			}
			if range.is_empty() {
				continue;
			}
			let mode = self.writing_mode;
			let before = starts[range.start] as usize;
			let after = starts[range.end] as usize;
			segments.clear();
			if !mode.is_vertical()
				&& self.level.is_none()
				&& fonts.covers_latin(info.primary, &text[before..after])
			{
				segments.push((range, info.primary, false));
			} else {
				fonts.resolve_chain(style, &mut chain);
				let mut face = chain[0];
				let mut font = info.primary;
				for index in range {
					let cluster = &self.clusters[index];
					let start = starts[index] as usize;
					let grapheme = &text[start..starts[index + 1] as usize];
					let found = fonts.face_for_cluster(&chain, grapheme, style, false);
					if matches!(cluster.kind, Kind::Newline | Kind::Tab) {
						continue;
					}
					if found != face {
						face = found;
						font = fonts.instance(found, style);
					}
					let upright = mode.is_vertical()
						&& info
							.axes
							.orientation
							.upright(mode, grapheme, &text[before..start]);
					if let Some((previous, previous_font, orientation)) = segments.last_mut()
						&& previous.end == index
						&& *previous_font == font
						&& *orientation == upright
						&& self.clusters[previous.start].level == cluster.level
					{
						previous.end += 1;
					} else {
						segments.push((index..index + 1, font, upright));
					}
				}
			}
			let shaping = Shaping::new(style);
			for &(Range { start: k, end }, font, upright) in &segments {
				let level = self.clusters[k].level;
				let rtl = level % 2 == 1;
				let shaping = shaping.for_run(style.kerning, upright, rtl);
				let metrics = (style.line_height == LineHeight::Normal
					|| mode.is_vertical()
					|| info.axes.baseline != DominantBaseline::Auto)
					.then(|| fonts.font_metrics(font, style.size));
				let (above, below) = if style.line_height == LineHeight::Normal {
					let metrics = metrics.as_ref().unwrap();
					let (above, below) = strut(metrics, LineHeight::Normal, style.size, self.device);
					let shift = info.axes.shift(mode, metrics);
					(above + shift, below - shift)
				} else {
					(info.above, info.below)
				};
				let baseline_shift = metrics.as_ref().map_or(-info.axes.raise, |metrics| {
					glyph_baseline(info.axes, mode, upright, metrics)
				});
				let source = &text[starts[k] as usize..starts[end] as usize];
				let mut at_pen = false;
				let mut distribute = |glyphs: &[ShapedGlyph]| {
					self.glyph_count += glyphs.len();
					if rtl {
						self.glyphs.reserve(glyphs.len());
						self.distribute_rtl(glyphs, k..end, starts);
					} else {
						at_pen = self.distribute(glyphs, k..end, starts);
					}
				};
				if mode.is_vertical() {
					shaped.clear();
					shaped.reserve((end - k).min(1024));
					if upright {
						fonts.shape_upright(font, style.size, shaping, source, &mut shaped);
					} else {
						fonts.shape(font, style.size, shaping, source, &mut shaped);
					}
					for glyph in &mut shaped {
						(glyph.x_offset, glyph.y_offset) = glyph_offsets(glyph, mode, upright);
					}
					distribute(&shaped);
				} else {
					fonts.with_horizontal_glyphs(
						font,
						style.size,
						shaping,
						source,
						&mut shaped,
						distribute,
					);
				}
				// Paint and hit testing still address each item's own span and
				// bytes.
				let mut start = k;
				while start < end {
					let stop = item_clusters[self.clusters[start].item as usize]
						.end
						.min(end);
					let run = self.runs.len() as u32;
					self.runs.push(Run {
						end: stop,
						font,
						above,
						below,
						upright,
						baseline_shift,
						at_pen,
					});
					for (cluster, &at) in self.clusters[start..stop]
						.iter_mut()
						.zip(&starts[start..stop])
					{
						cluster.run = run;
						cluster.width += style.letter_spacing;
						if style.word_spacing != 0.0
							&& text[at as usize..]
								.chars()
								.next()
								.is_some_and(word_separator)
						{
							cluster.width += style.word_spacing;
						}
					}
					start = stop;
				}
			}
		}
		// Don't pin an exceptional paragraph's buffers for the font system's
		// lifetime.
		if shaped.capacity() <= 4096 {
			shaped.clear();
			fonts.shaping.scratch = shaped;
		}
		if chain.capacity() <= 64 {
			chain.clear();
			fonts.shaping.chain = chain;
		}
	}

	/// Attaches shaped glyph groups to grapheme clusters, splitting ligature
	/// advances evenly over the graphemes they cover. Returns whether
	/// this run stores its glyphs in the clusters themselves.
	fn distribute(&mut self, shaped: &[ShapedGlyph], range: Range<usize>, starts: &[u32]) -> bool {
		let base = starts[range.start];
		let run_end = starts[range.end];
		// A one-to-one mapping needs neither group lookahead nor ligature
		// sharing. Equal counts alone don't prove alignment (e.g. marks).
		let clusters = &mut self.clusters[range.clone()];
		if shaped.len() == clusters.len()
			&& shaped
				.iter()
				.zip(&starts[range.clone()])
				.all(|(g, &at)| base + g.cluster == at)
		{
			// Bidi placement needs ranges even for the LTR runs it reorders.
			if self.level.is_none() && shaped.iter().all(|g| g.x_offset.to_bits() == 0) {
				for (glyph, cluster) in shaped.iter().zip(clusters) {
					cluster.glyphs = (u32::from(glyph.glyph), glyph.y_offset.to_bits());
					cluster.width += glyph.advance;
				}
				return true;
			}
			self.glyphs.reserve(shaped.len());
			for (glyph, cluster) in shaped.iter().zip(clusters) {
				let at = self.glyphs.len() as u32;
				cluster.glyphs = (at, at + 1);
				cluster.width += glyph.advance;
				self.glyphs.push(Glyph {
					id:  glyph.glyph,
					x:   glyph.x_offset,
					y:   glyph.y_offset,
					pen: 0.0,
				});
			}
			return false;
		}
		self.glyphs.reserve(shaped.len());
		let mut owner = range.start;
		let mut groups = shaped.chunk_by(|a, b| a.cluster == b.cluster).peekable();
		while let Some(group) = groups.next() {
			let cluster = group[0].cluster;
			let total = group.iter().fold(0.0, |total, glyph| total + glyph.advance);
			let at = base + cluster;
			let next_at = groups.peek().map_or(run_end, |next| base + next[0].cluster);
			while owner + 1 < range.end && starts[owner + 1] <= at {
				owner += 1;
			}
			let mut covered = owner + 1;
			while covered < range.end && starts[covered] < next_at {
				covered += 1;
			}
			let target = &mut self.clusters[owner];
			if target.glyphs.0 == target.glyphs.1 {
				target.glyphs.0 = self.glyphs.len() as u32;
			}
			let mut pen = target.width;
			for glyph in group {
				self.glyphs.push(Glyph {
					id: glyph.glyph,
					x: pen + glyph.x_offset,
					y: glyph.y_offset,
					pen,
				});
				pen += glyph.advance;
			}
			target.glyphs.1 = self.glyphs.len() as u32;
			let share = total / (covered - owner) as f32;
			for cluster in &mut self.clusters[owner..covered] {
				cluster.width += share;
			}
		}
		false
	}

	/// [`Self::distribute`] for a right-to-left run, whose glyphs come in
	/// visual order with descending clusters: a group's logical end is the
	/// cluster of the group to its left. Clusters lie right to left in logical
	/// order, so glyph x is made relative to its cluster's left edge once all
	/// widths are known.
	fn distribute_rtl(&mut self, shaped: &[ShapedGlyph], range: Range<usize>, starts: &[u32]) {
		let base = starts[range.start];
		let mut owner = range.end - 1;
		let mut upper = starts[range.end];
		// Pen from the run's left edge.
		let mut pen = 0.0f32;
		for group in shaped.chunk_by(|a, b| a.cluster == b.cluster) {
			let cluster = group[0].cluster;
			let total = group.iter().fold(0.0, |total, glyph| total + glyph.advance);
			let at = base + cluster;
			while owner > range.start && starts[owner] > at {
				owner -= 1;
			}
			let mut covered = owner + 1;
			while covered < range.end && starts[covered] < upper {
				covered += 1;
			}
			let target = &mut self.clusters[owner];
			if target.glyphs.0 == target.glyphs.1 {
				target.glyphs.0 = self.glyphs.len() as u32;
			}
			for glyph in group {
				self.glyphs.push(Glyph {
					id: glyph.glyph,
					x: pen + glyph.x_offset,
					y: glyph.y_offset,
					pen,
				});
				pen += glyph.advance;
			}
			target.glyphs.1 = self.glyphs.len() as u32;
			let share = total / (covered - owner) as f32;
			for cluster in &mut self.clusters[owner..covered] {
				cluster.width += share;
			}
			upper = at;
		}
		let mut left = 0.0f32;
		for index in range.rev() {
			let cluster = &self.clusters[index];
			let (first, last) = (cluster.glyphs.0 as usize, cluster.glyphs.1 as usize);
			for glyph in &mut self.glyphs[first..last] {
				glyph.x -= left;
				glyph.pen -= left;
			}
			left += cluster.width;
		}
	}

	/// Whether `cluster` hangs at a line end instead of overflowing.
	const fn hangs(&self, cluster: &Cluster) -> bool {
		matches!(cluster.kind, Kind::Space | Kind::Tab)
			&& !matches!(self.white_space, WhiteSpace::Pre)
	}

	/// Whether `cluster` is a scalable part of a line under [`Fit`]: text
	/// and the spaces between it, not boxes, edges, tabs or breaks.
	const fn scalable(cluster: &Cluster) -> bool {
		matches!(cluster.kind, Kind::Text | Kind::Space)
	}

	/// Advance of `cluster` at line position `x` (a float takes none: its
	/// width is for intrinsic sizes).
	fn advance(&self, cluster: &Cluster, x: f32) -> f32 {
		match cluster.kind {
			Kind::Tab => {
				let info = &self.items[cluster.item as usize];
				tab_advance(info.tab, info.space, x)
			},
			Kind::Float => 0.0,
			_ => cluster.width,
		}
	}

	/// Whether spaces collapse (and so vanish at line ends).
	const fn collapses(&self) -> bool {
		matches!(self.white_space, WhiteSpace::Normal | WhiteSpace::NoWrap)
	}

	/// Moves a forced mid-word break at `index` so it never separates an edge
	/// from the content it is glued to; falls back to `index` when the whole
	/// line is one glued unit.
	fn glued_break(&self, start: usize, index: usize) -> usize {
		let mut at = index;
		while at > start
			&& (self.clusters[at].kind == Kind::EdgeEnd
				|| self.clusters[at - 1].kind == Kind::EdgeStart)
		{
			at -= 1;
		}
		if at > start { at } else { index }
	}

	/// Where `overflow-wrap` breaks a word overflowing at `index` on the line
	/// from `start`. CSS leaves the point arbitrary: the last inline element
	/// boundary before `index` (between `a`/`b` code spans, after a chip)
	/// when the rest of the word then fits a line of `available` width,
	/// keeping both sides whole; else the overflow point
	/// ([`Self::glued_break`]).
	fn overflow_break(&self, start: usize, index: usize, available: f32) -> usize {
		let boundary = (start + 1..=index).rev().find(|&at| {
			let (before, after) = (&self.clusters[at - 1], &self.clusters[at]);
			before.item != after.item
				&& !matches!(before.kind, Kind::EdgeStart | Kind::Float)
				&& !matches!(after.kind, Kind::EdgeEnd | Kind::Float)
		});
		match boundary {
			Some(at) if self.word_width(at) <= available + EPSILON => at,
			_ => self.glued_break(start, index),
		}
	}

	/// Width from cluster `at` to the end of its word (its next break
	/// opportunity), without the spaces that hang there.
	fn word_width(&self, at: usize) -> f32 {
		let mut width = 0.0;
		for cluster in &self.clusters[at..] {
			if self.hangs(cluster) {
				break;
			}
			width += self.advance(cluster, width);
			if cluster.brk != Break::None {
				break;
			}
		}
		width
	}

	/// Greedy line breaking at `width` (`None` = only forced breaks).
	fn line_ranges(
		&self,
		width: Option<f32>,
		break_anywhere: bool,
	) -> impl Iterator<Item = Range<usize>> {
		let mut start = 0;
		std::iter::from_fn(move || {
			if start >= self.clusters.len() {
				return None;
			}
			let end = self.break_line(
				start,
				width.unwrap_or(f32::INFINITY),
				width.is_some(),
				break_anywhere,
				|_, _| None,
				&mut Reach::new(),
			);
			let range = start..end;
			start = end;
			Some(range)
		})
	}

	/// Greedy breaking of the line starting at cluster `start` in
	/// `available` width (soft wraps only when `wraps`); returns where the
	/// next line starts. A float met on the way goes to `float` with the
	/// width the line's content takes so far: the line's width once the
	/// float is beside it, when it changed. `reach` learns what the fit
	/// tests found.
	fn break_line(
		&self,
		start: usize,
		available: f32,
		wraps: bool,
		break_anywhere: bool,
		mut float: impl FnMut(usize, f32) -> Option<f32>,
		reach: &mut Reach,
	) -> usize {
		let count = self.clusters.len();
		if !wraps && self.plain {
			return count;
		}
		let collapse = self.collapses();
		let mut available = available;
		let mut x = 0.0;
		// Advance of collapsible spaces since the last visible cluster: they
		// vanish if the line ends after the end edges that follow them.
		let mut pending = 0.0;
		let mut last_break = None;
		// The widest content the fit tests found fitting up to the last break
		// opportunity, and since: past it, a test overflowing at a narrower
		// width ends the line at the same opportunity.
		let (mut fit_before, mut fit_after) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
		let mut index = start;
		loop {
			if index >= count {
				reach.fits(fit_before.max(fit_after));
				return count;
			}
			let cluster = &self.clusters[index];
			if cluster.kind == Kind::Newline {
				reach.fits(fit_before.max(fit_after));
				return index + 1;
			}
			if cluster.kind == Kind::Float {
				if let Some(width) = float(index, x - pending) {
					available = width;
				}
				index += 1;
				continue;
			}
			let advance = self.advance(cluster, x);
			let fit_x = if collapse && cluster.kind == Kind::EdgeEnd {
				x - pending
			} else {
				x
			};
			if wraps && index > start && !self.hangs(cluster) {
				let end = fit_x + advance;
				if end > available + EPSILON {
					if let Some(at) = last_break {
						reach.fits(fit_before);
						reach.overflows(self.reach_to_break(start, index, x, pending));
						return at;
					}
					// `overflow-wrap` breaks only text allowed to wrap.
					if break_anywhere && !self.inside_nowrap(index) {
						reach.measured();
						return self.overflow_break(start, index, available);
					}
					// Else the content overflows the line at any narrower
					// width and the test steers nothing at a wider one.
				} else {
					fit_after = fit_after.max(end);
				}
			}
			x += advance;
			if self.hangs(cluster) {
				pending += advance;
			} else if cluster.kind != Kind::EdgeEnd {
				pending = 0.0;
			}
			if cluster.brk == Break::Mandatory && cluster.kind != Kind::Box {
				reach.fits(fit_before.max(fit_after));
				return index + 1;
			}
			if wraps && cluster.brk == Break::Allowed {
				last_break = Some(index + 1);
				fit_before = fit_before.max(fit_after);
				fit_after = f32::NEG_INFINITY;
			}
			index += 1;
		}
	}

	/// The widest content [`Self::break_line`] tests on the line from
	/// cluster `start` while it goes on from cluster `index`, where the line
	/// is `x` wide with `pending` collapsible space, to its next break
	/// opportunity: a room fitting that much breaks the line past it.
	fn reach_to_break(&self, start: usize, mut index: usize, mut x: f32, mut pending: f32) -> f32 {
		let collapse = self.collapses();
		let mut widest = f32::NEG_INFINITY;
		while let Some(cluster) = self.clusters.get(index) {
			match cluster.kind {
				Kind::Newline => break,
				Kind::Float => {
					index += 1;
					continue;
				},
				_ => {},
			}
			let advance = self.advance(cluster, x);
			let fit_x = if collapse && cluster.kind == Kind::EdgeEnd {
				x - pending
			} else {
				x
			};
			if index > start && !self.hangs(cluster) {
				widest = widest.max(fit_x + advance);
			}
			x += advance;
			if self.hangs(cluster) {
				pending += advance;
			} else if cluster.kind != Kind::EdgeEnd {
				pending = 0.0;
			}
			if cluster.brk == Break::Allowed
				|| (cluster.brk == Break::Mandatory && cluster.kind != Kind::Box)
			{
				break;
			}
			index += 1;
		}
		widest
	}

	/// Greedy line breaking around the floats of `exclusions` into `out`,
	/// each line's band into `bands` (soft wraps only when `wraps`). A line
	/// is broken in the band at its top, again in the band over its line
	/// box's height when that is narrower, and moves below the floats when
	/// its content fits nowhere beside them. Floats are placed as line
	/// breaking reaches them: beside the line when they fit there, else
	/// below it.
	fn break_around(
		&self,
		wraps: bool,
		break_anywhere: bool,
		exclusions: &mut dyn Exclusions,
		out: &mut Vec<Range<usize>>,
		bands: &mut Vec<Band>,
	) {
		let count = self.clusters.len();
		let strut = self
			.first_text
			.map_or(0.0, |index| self.items[index].above + self.items[index].below);
		let collapse = self.collapses();
		let available = |width: f32| if wraps { width } else { f32::INFINITY };
		// The floats placed, and those met on the line being broken that wait
		// for its end.
		let mut placed: Vec<usize> = Vec::new();
		let mut waiting: Vec<usize> = Vec::new();
		let mut y = 0.0f32;
		let mut start = 0;
		while start < count {
			let mut height = strut;
			let mut tries = 0;
			loop {
				waiting.clear();
				let (mut left, mut width) = exclusions.band(y, height);
				let end = self.break_line(
					start,
					available(width),
					wraps,
					break_anywhere,
					|index, used| {
						if placed.contains(&index) {
							return None;
						}
						let span = self.items[self.clusters[index].item as usize].span;
						let room = (used > EPSILON).then_some(width - used);
						if exclusions.place(span, y, room) {
							placed.push(index);
							(left, width) = exclusions.band(y, height);
							Some(available(width))
						} else {
							waiting.push(index);
							None
						}
					},
					&mut Reach::new(),
				);
				let range = start..end;
				let (content_end, drawn_end, newline) = self.line_ends(&range);
				let empty = !newline
					&& self.clusters[range.clone()].iter().all(|cluster| {
						cluster.kind == Kind::Float || (collapse && cluster.kind == Kind::Space)
					});
				let (above, below) = if empty {
					(0.0, 0.0)
				} else {
					self.extent(range.start..drawn_end, newline.then_some(content_end), 1.0, None)
				};
				let line_height = above + below;
				// Content too wide for the room beside the floats moves below them.
				if !empty
					&& wraps
					&& self.place(range.start, drawn_end, 1.0, |_| {}) > width + EPSILON
					&& let Some(next) = exclusions.below(y, height.max(line_height))
				{
					y = next;
					height = strut;
					tries = 0;
					continue;
				}
				// A line box taller than the band it was broken in may meet floats
				// lower down: break it again in the band over its height.
				if !empty && tries < MAX_BAND_TRIES && line_height > height + EPSILON {
					let (taller_left, taller_width) = exclusions.band(y, line_height);
					if taller_left > left + EPSILON || taller_width < width - EPSILON {
						height = line_height;
						tries += 1;
						continue;
					}
				}
				out.push(range);
				bands.push(Band { y, left, width, empty });
				y += line_height;
				for &index in &waiting {
					if index < end {
						let span = self.items[self.clusters[index].item as usize].span;
						exclusions.place(span, y, None);
						placed.push(index);
					}
				}
				start = end;
				break;
			}
		}
	}

	/// The line-box extent `(above, below)` the baseline of a line drawing
	/// clusters `range`, its forced break at cluster `newline` and an
	/// ellipsis in item `ellipsis`'s style: the paragraph's strut, glyph
	/// runs and boxes, text scaled `scale` times by [`Fit`].
	fn extent(
		&self,
		range: Range<usize>,
		newline: Option<usize>,
		scale: f32,
		ellipsis: Option<usize>,
	) -> (f32, f32) {
		let (mut above, mut below) = self.first_text.map_or_default(|index| {
			let info = &self.items[index];
			info.scaled((info.above, info.below), scale, self.device)
		});
		let mut include = |info: (f32, f32)| {
			above = above.max(info.0);
			below = below.max(info.1);
		};
		let mut edge_boxes = false;
		let mut index = range.start;
		while index < range.end {
			let cluster = &self.clusters[index];
			let info = &self.items[cluster.item as usize];
			if cluster.run == u32::MAX {
				if info.align == BoxAlign::Baseline {
					include((info.above, info.below));
				} else {
					edge_boxes = true;
				}
				index += 1;
			} else {
				let run = &self.runs[cluster.run as usize];
				include(info.scaled((run.above, run.below), scale, self.device));
				index = run.end;
			}
		}
		if let Some(at) = newline {
			let info = &self.items[self.clusters[at].item as usize];
			include(info.scaled((info.above, info.below), scale, self.device));
		}
		if let Some(item) = ellipsis {
			let info = &self.items[item];
			include((info.above, info.below));
		}
		if !edge_boxes {
			return (above, below);
		}
		// A `top`/`bottom` box taller than the line grows it away from the
		// edge it hangs on (Blink's `NGLineBoxFragmentBuilder`).
		for cluster in &self.clusters[range] {
			let info = &self.items[cluster.item as usize];
			let extra = info.above + info.below - (above + below);
			if cluster.kind != Kind::Box || extra <= 0.0 {
				continue;
			}
			match info.align {
				BoxAlign::Baseline => {},
				BoxAlign::Top => below += extra,
				BoxAlign::Bottom => above += extra,
			}
		}
		(above, below)
	}

	/// Emits pen positions for clusters `start..end` (one entry more than
	/// clusters) and returns the content width excluding hanging spaces, the
	/// [scalable](Self::scalable) clusters' advances `scale` times theirs.
	/// When spaces collapse, spaces followed only by end edges take no room
	/// (Blink removes trailing collapsible spaces inside inline boxes).
	fn place(&self, start: usize, end: usize, scale: f32, mut position: impl FnMut(f32)) -> f32 {
		// With no hanging suffix every advance contributes to the width.
		if self.plain && end > start && self.clusters[end - 1].kind != Kind::Space {
			let mut x = 0.0;
			for cluster in &self.clusters[start..end] {
				position(x);
				x += cluster.width * scale;
			}
			position(x);
			return x;
		}
		let mut tail = end;
		if self.collapses() {
			while tail > start
				&& matches!(self.clusters[tail - 1].kind, Kind::Space | Kind::EdgeEnd | Kind::Float)
			{
				tail -= 1;
			}
		}
		let (mut x, mut width) = (0.0f32, 0.0f32);
		for (index, cluster) in self.clusters[start..end].iter().enumerate() {
			position(x);
			if start + index >= tail && cluster.kind == Kind::Space {
				continue;
			}
			let advance = self.advance(cluster, x);
			x += if Self::scalable(cluster) {
				advance * scale
			} else {
				advance
			};
			if !self.hangs(cluster) && cluster.kind != Kind::Newline {
				width = x;
			}
		}
		position(x);
		width
	}

	/// Records one pen position per cluster plus the line's end. Grow the
	/// initialized prefix only for a longer line, not on every pen write.
	fn positions<'a>(
		&self,
		start: usize,
		end: usize,
		scale: f32,
		scratch: &'a mut Positions,
	) -> (f32, &'a [f32]) {
		let count = end - start + 1;
		if scratch.len() < count {
			scratch.resize(count, 0.0);
		}
		let mut slots = scratch.iter_mut();
		let width = self.place(start, end, scale, |x| *slots.next().unwrap() = x);
		(width, &scratch[..count])
	}

	/// Margin-box width of the floats among clusters `range`.
	fn floats_width(&self, range: Range<usize>) -> f32 {
		self.clusters[range]
			.iter()
			.filter(|cluster| cluster.kind == Kind::Float)
			.map(|cluster| cluster.width)
			.sum()
	}

	/// Width of line `range` laid out from x = 0, excluding trailing hanging
	/// spaces.
	fn measure(&self, range: Range<usize>) -> f32 {
		let mut end = range.end;
		if end > range.start && self.clusters[end - 1].kind == Kind::Newline {
			end -= 1;
		}
		self.place(range.start, end, 1.0, |_| {})
	}

	/// Where line `range`'s content ends: before its forced break (whether
	/// it ends in one), and before trailing spaces that collapse (the end
	/// of what is drawn).
	fn line_ends(&self, range: &Range<usize>) -> (usize, usize, bool) {
		let mut content_end = range.end;
		let newline =
			content_end > range.start && self.clusters[content_end - 1].kind == Kind::Newline;
		if newline {
			content_end -= 1;
		}
		let mut drawn_end = content_end;
		if self.collapses() {
			// Floats draw nothing: spaces before one at the end collapse too.
			while drawn_end > range.start
				&& matches!(self.clusters[drawn_end - 1].kind, Kind::Space | Kind::Float)
			{
				drawn_end -= 1;
			}
		}
		(content_end, drawn_end, newline)
	}

	/// Each of `lines`' scale under `fit` in a line box `width` wide: its line
	/// scaling factor (what its scalable parts take for the line to fill the
	/// box exactly; 1 without any), as `fit` clamps it, every line the
	/// smallest when consistent. Empty when nothing scales: no fit, or no
	/// definite width (intrinsic sizing).
	fn fit_scales(
		&self,
		lines: &[Range<usize>],
		width: Option<f32>,
		fit: Option<Fit>,
		scratch: &mut Positions,
	) -> Vec<f32> {
		let (Some(fit), Some(width)) = (fit, width.filter(|w| w.is_finite())) else {
			return Vec::new();
		};
		let last = lines.len().saturating_sub(1);
		let mut scales: Vec<f32> = lines
			.iter()
			.enumerate()
			.map(|(number, range)| {
				let (_, drawn_end, newline) = self.line_ends(range);
				if fit.lines == FitLines::PerLine && (number == last || newline) {
					return 1.0;
				}
				let (used, xs) = self.positions(range.start, drawn_end, 1.0, scratch);
				// What scales: text up to the content's end, not the white
				// space hanging past it.
				let scalable: f32 = (range.start..drawn_end)
					.filter(|&i| {
						let at = i - range.start;
						Self::scalable(&self.clusters[i]) && xs[at + 1] <= used + EPSILON
					})
					.map(|i| xs[i - range.start + 1] - xs[i - range.start])
					.sum();
				if scalable <= 0.0 {
					return 1.0;
				}
				fit.clamp((scalable + width - used) / scalable)
			})
			.collect();
		if fit.lines == FitLines::Consistent {
			let smallest = scales.iter().copied().fold(f32::INFINITY, f32::min);
			scales.fill(smallest);
		}
		scales
	}

	/// (min-content, max-content) widths; `break_anywhere` lets min-content
	/// break between any two graphemes ([`OverflowWrap::Anywhere`]).
	fn intrinsic(&self, break_anywhere: bool) -> (f32, f32) {
		// Floats on a line sit beside its content. Width alone doesn't need
		// either a stored list of lines or their per-cluster pen positions.
		let max = if self.plain {
			self.measure(0..self.clusters.len()).max(0.0)
		} else {
			self
				.line_ranges(None, false)
				.map(|line| self.measure(line.clone()) + self.floats_width(line))
				.fold(0.0, f32::max)
		};
		if !matches!(self.white_space, WhiteSpace::Normal | WhiteSpace::PreWrap) {
			let max = ceil_layout_unit(max);
			return (max, max);
		}
		let collapse = self.collapses();
		let mut min = 0.0f32;
		let (mut segment, mut pending) = (0.0f32, 0.0f32);
		// `break_anywhere`: the current grapheme with its glued edges, and the
		// start edges waiting for the next grapheme.
		let (mut unit, mut lead) = (0.0f32, 0.0f32);
		for (index, cluster) in self.clusters.iter().enumerate() {
			if cluster.kind == Kind::Newline {
				min = min.max(segment).max(unit).max(lead);
				(segment, pending, unit, lead) = (0.0, 0.0, 0.0, 0.0);
				continue;
			}
			// A float is a piece of its own, beside whatever it interrupts.
			if cluster.kind == Kind::Float {
				min = min.max(cluster.width);
				continue;
			}
			let advance = if cluster.kind == Kind::Tab {
				self.items[cluster.item as usize].tab
			} else {
				cluster.width
			};
			if break_anywhere {
				match cluster.kind {
					Kind::EdgeStart => lead += advance,
					Kind::EdgeEnd => unit += advance,
					_ if self.hangs(cluster) => {},
					// Text that keeps to one line is one unbreakable piece.
					_ if self.inside_nowrap(index) => {
						unit += lead + advance;
						lead = 0.0;
					},
					_ => {
						min = min.max(unit);
						unit = lead + advance;
						lead = 0.0;
					},
				}
			} else if self.hangs(cluster) {
				pending += advance;
			} else if collapse && cluster.kind == Kind::EdgeEnd {
				segment += advance;
			} else {
				segment += pending + advance;
				pending = 0.0;
			}
			if cluster.brk != Break::None {
				min = min.max(segment);
				segment = 0.0;
				pending = 0.0;
			}
		}
		min = min.max(segment).max(unit).max(lead);
		let (min, max) = (ceil_layout_unit(min), ceil_layout_unit(max));
		// Pieces are summed outside the lines that hold them (a tab's whole
		// advance, an edge glued to a grapheme, a float beside it), so one
		// may come out a little wider than the line measured with it:
		// max-content stays at least min-content, which every consumer (a
		// table column, `fit-content`, the unwrapped fast path) assumes.
		(min, max.max(min))
	}

	/// `text-wrap: balance` like Blink: `ScoreLineBreaker::BalanceBreakPoints`
	/// on the first paragraph (up to the first forced break), falling back to
	/// `ParagraphLineBreaker::AttemptParagraphBalancing` (bisecting the
	/// available width) when scoring is not applicable. Paragraphs of more than
	/// six greedy lines, or with overflowing lines, stay greedy.
	///
	/// Under `break_anywhere` (`overflow-wrap: anywhere | break-word`,
	/// `word-break: break-all`) a greedy line that ended inside a word (a
	/// long unbreakable token: a key fingerprint, a hash) makes breaks
	/// inside words acceptable, so the token balances too. Scoring only
	/// weighs the text's own break opportunities, so such a paragraph goes
	/// straight to bisection, which re-breaks it anywhere. Prose whose greedy
	/// lines all end at opportunities balances as without `break_anywhere`.
	fn balance(&self, width: f32, break_anywhere: bool, lines: &mut LineRanges) {
		let forced = self.clusters.iter().any(|c| c.kind == Kind::Newline);
		let count = lines
			.iter()
			.position(|line| self.clusters[line.end - 1].kind == Kind::Newline)
			.map_or(lines.len(), |i| i + 1);
		if !(2..=MAX_BALANCED_LINES).contains(&count) {
			return;
		}
		// Whether greedy breaking split a word: then breaks inside words are
		// what balancing may move; else it keeps to the text's opportunities.
		let inside_words = break_anywhere && !self.clean(&lines[..count], width, false);
		if !self.clean(&lines[..count], width, inside_words) {
			return;
		}
		let segment = 0..lines[count - 1].end;
		let tabs = self.clusters[segment.clone()]
			.iter()
			.any(|c| c.kind == Kind::Tab);
		if !tabs
			&& !inside_words
			&& let Some(balanced) = self.score_balance(segment, count, width)
		{
			lines[..count].clone_from_slice(&balanced);
			return;
		}
		// Blink disables bisection for paragraphs with forced breaks.
		if forced {
			return;
		}
		if let Some(width) = self.bisect_balance(width, break_anywhere, inside_words, lines) {
			lines.clear();
			lines.extend(self.line_ranges(Some(width), break_anywhere));
		}
	}

	/// Whether greedy `lines` neither overflow `width` nor break outside a break
	/// opportunity (Blink disables balancing for both); `break_anywhere` makes
	/// every grapheme boundary an opportunity.
	fn clean(&self, lines: &[Range<usize>], width: f32, break_anywhere: bool) -> bool {
		let last = lines.len() - 1;
		lines.iter().enumerate().all(|(index, line)| {
			let end = &self.clusters[line.end - 1];
			let at_opportunity = break_anywhere
				|| index == last
				|| line.end == self.clusters.len()
				|| end.brk != Break::None
				|| end.kind == Kind::Newline;
			at_opportunity && self.measure(line.clone()) <= width + EPSILON
		})
	}

	/// Blink's `ScoreLineBreaker` in balance mode over clusters `segment` that
	/// greedily take `count` lines: minimizes the sum of squared slack of every
	/// line (the last included) plus a per-line penalty and an orphan penalty
	/// on the last break. `None` when there are fewer than three break
	/// opportunities or the result has a different line count.
	fn score_balance(
		&self,
		segment: Range<usize>,
		count: usize,
		width: f32,
	) -> Option<Vec<Range<usize>>> {
		/// A break opportunity: cluster index the next line starts at, pen
		/// position if the line continues, and line end if it breaks here.
		struct Candidate {
			index:    usize,
			no_break: f32,
			if_break: f32,
			penalty:  f32,
		}
		const INFINITY: f32 = f32::MAX;
		const OVERFULL: f32 = 1e12;
		const ORPHANS_PENALTY: f32 = 10_000.0;

		let collapse = self.collapses();
		let content_end = if self.clusters[segment.end - 1].kind == Kind::Newline {
			segment.end - 1
		} else {
			segment.end
		};
		let mut candidates =
			vec![Candidate { index: segment.start, no_break: 0.0, if_break: 0.0, penalty: 0.0 }];
		let (mut x, mut visible) = (0.0f32, 0.0f32);
		for index in segment.start..content_end {
			let cluster = &self.clusters[index];
			x += self.advance(cluster, x);
			if collapse && cluster.kind == Kind::EdgeEnd {
				visible += cluster.width;
			} else if !self.hangs(cluster) {
				visible = x;
			}
			if cluster.brk == Break::Allowed && index + 1 < content_end {
				candidates.push(Candidate {
					index:    index + 1,
					no_break: x,
					if_break: visible,
					penalty:  0.0,
				});
			}
		}
		candidates.push(Candidate {
			index:    segment.end,
			no_break: x,
			if_break: visible,
			penalty:  0.0,
		});
		// The two sentinels plus at least three break opportunities.
		if candidates.len() < 5 {
			return None;
		}
		let orphan = candidates.len() - 2;
		candidates[orphan].penalty += ORPHANS_PENALTY;

		let font_size = self.first_text.map_or(16.0, |index| self.items[index].size);
		// Minikin's heuristics as Blink uses them: hyphen penalty `2·W·size`,
		// line penalty twice that.
		let line_penalty = width * font_size * 4.0;
		let available = width + 1.0 / 64.0;
		// (score, previous candidate, line count)
		let mut scores: Vec<(f32, usize, usize)> = Vec::with_capacity(candidates.len());
		scores.push((0.0, 0, 0));
		let mut active = 0;
		for end in 1..candidates.len() {
			let start_edge = candidates[end].if_break - available;
			let (mut best, mut best_prev, mut best_hope) = (INFINITY, 0, 0.0f32);
			// Later ends start from the first candidate that still fits.
			let first = active;
			for start in first..end {
				let start_score = scores[start].0;
				if start_score + best_hope >= best {
					continue;
				}
				let delta = candidates[start].no_break - start_edge;
				let width_score = if delta < 0.0 { OVERFULL } else { delta * delta };
				if delta < 0.0 {
					active = start + 1;
				} else {
					best_hope = width_score;
				}
				let score = start_score + width_score;
				if score <= best {
					best = score;
					best_prev = start;
				}
			}
			scores.push((
				best + candidates[end].penalty + line_penalty,
				best_prev,
				scores[best_prev].2 + 1,
			));
		}

		let mut ends = Vec::with_capacity(count);
		let mut at = candidates.len() - 1;
		while at > 0 {
			ends.push(candidates[at].index);
			at = scores[at].1;
		}
		if ends.len() != count {
			return None;
		}
		ends.reverse();
		let mut start = segment.start;
		Some(
			ends
				.into_iter()
				.map(|end| {
					let line = start..end;
					start = end;
					line
				})
				.collect(),
		)
	}

	/// Blink's bisection fallback: the narrowest available width (in 1/64 px
	/// layout units, down to 1 px precision) at which greedy breaking still
	/// fits in the greedy line count without overflow, starting from 80% of
	/// the average greedy line width.
	fn bisect_balance(
		&self,
		width: f32,
		break_anywhere: bool,
		inside_words: bool,
		lines: &[Range<usize>],
	) -> Option<f32> {
		let count = lines.len();
		let sum: f32 = lines.iter().map(|line| self.measure(line.clone())).sum();
		let mut lower = (sum / count as f32 * 0.8 * 64.0).round() as i64;
		let mut upper = (width * 64.0).floor() as i64;
		let original = upper;
		let mut trial = LineRanges::new();
		while lower + 64 < upper {
			let middle = i64::midpoint(upper, lower);
			let at = middle as f32 / 64.0;
			trial.clear();
			trial.extend(self.line_ranges(Some(at), break_anywhere));
			if trial.len() <= count && self.clean(&trial, at, inside_words) {
				upper = middle;
			} else {
				lower = middle;
			}
		}
		(upper < original).then_some(upper as f32 / 64.0)
	}

	/// Shapes U+2026 in `style`: (font instance, glyphs, width).
	fn ellipsis(
		fonts: &mut FontSystem,
		style: &TextStyle,
		upright: bool,
	) -> (u32, Vec<ShapedGlyph>, f32) {
		let mut chain = Vec::new();
		fonts.resolve_chain(style, &mut chain);
		let found = fonts.face_for_cluster(&chain, "\u{2026}", style, false);
		let font = fonts.instance(found, style);
		let mut glyphs = Vec::new();
		let mode = Shaping::new(style).for_run(style.kerning, upright, false);
		if upright {
			fonts.shape_upright(font, style.size, mode, ELLIPSIS, &mut glyphs);
		} else {
			fonts.shape(font, style.size, mode, ELLIPSIS, &mut glyphs);
		}
		let width = glyphs.iter().map(|g| g.advance).sum();
		(font, glyphs, width)
	}

	/// Truncates a line of clusters `range` (positions `xs`) to fit `limit`
	/// with an ellipsis, its glyphs added to `flat`; returns the new drawn end
	/// and the ellipsis.
	fn truncate(
		&self,
		fonts: &mut FontSystem,
		flat: &mut Vec<PlacedGlyph>,
		items: &[InlineItem],
		range: &Range<usize>,
		drawn_end: usize,
		xs: &[f32],
		limit: f32,
	) -> Option<(usize, Ellipsis)> {
		let mark = self.mark(fonts, items, range)?;
		let mut cut = range.start;
		while cut < drawn_end && xs[cut - range.start + 1] <= limit - mark.width + EPSILON {
			cut += 1;
		}
		let x = xs[cut - range.start];
		let cluster = self.clusters.get(cut).map_or_default(|c| c.orig.0);
		Some((cut, mark.place(flat, x, cluster)))
	}

	/// The ellipsis a line of clusters `range` ends or is cut with: U+2026
	/// shaped in the style of the line's first text, else the paragraph's.
	fn mark(
		&self,
		fonts: &mut FontSystem,
		items: &[InlineItem],
		range: &Range<usize>,
	) -> Option<Mark> {
		let item = self
			.clusters
			.get(range.start)
			.map(|c| c.item as usize)
			.filter(|&i| self.items[i].text)
			.or(self.first_text)?;
		let InlineItem::Text { style, span, .. } = &items[item] else {
			return None;
		};
		let mode = self.writing_mode;
		let axes = self.items[item].axes;
		let upright = axes.orientation.upright(mode, ELLIPSIS, "");
		let (font, mut glyphs, width) = Self::ellipsis(fonts, style, upright);
		let baseline_shift = if mode.is_vertical() || axes.baseline != DominantBaseline::Auto {
			glyph_baseline(axes, mode, upright, &fonts.font_metrics(font, style.size))
		} else {
			-axes.raise
		};
		if mode.is_vertical() {
			for glyph in &mut glyphs {
				(glyph.x_offset, glyph.y_offset) = glyph_offsets(glyph, mode, upright);
			}
		}
		Some(Mark {
			item,
			span: *span,
			font,
			size: style.size,
			glyphs,
			width,
			upright,
			baseline_shift,
		})
	}

	/// Cuts the middle out of a line of clusters `range` (drawn up to
	/// `drawn_end`, positions `xs`) so it fits `limit` with an ellipsis in the
	/// gap ([`EllipsisAt::Middle`] and [`EllipsisAt::Path`]). Returns the end
	/// of the kept head, the start of the kept tail and the ellipsis placed
	/// after the head, its glyphs added to `flat`; the tail moves left to
	/// follow it. `None` when not even the ellipsis fits, nothing is cut, or
	/// the line has no text to take its style from.
	fn cut_middle(
		&self,
		fonts: &mut FontSystem,
		flat: &mut Vec<PlacedGlyph>,
		items: &[InlineItem],
		range: &Range<usize>,
		drawn_end: usize,
		xs: &[f32],
		limit: f32,
		at: EllipsisAt,
	) -> Option<(usize, usize, Ellipsis)> {
		let mark = self.mark(fonts, items, range)?;
		let room = limit - mark.width + EPSILON;
		if room < 0.0 {
			return None;
		}
		let lo = range.start;
		let hi = drawn_end;
		// Width of clusters `a..b` of the line.
		let w = |a: usize, b: usize| xs[b - lo] - xs[a - lo];
		let (head, tail) = (at == EllipsisAt::Path)
			.then(|| self.cut_path(items, lo, hi, room, &w))
			.flatten()
			.unwrap_or_else(|| {
				// About half the room each; what the head leaves, the tail
				// takes, and what the tail leaves goes back to the head.
				let mut head = lo;
				while head < hi && w(lo, head + 1) <= room * 0.5 {
					head += 1;
				}
				let mut tail = hi;
				while tail > head && w(lo, head) + w(tail - 1, hi) <= room {
					tail -= 1;
				}
				while head < tail && w(lo, head + 1) + w(tail, hi) <= room {
					head += 1;
				}
				(head, tail)
			});
		if head >= tail {
			return None;
		}
		let x = xs[head - lo];
		let cluster = self.clusters.get(head).map_or_default(|c| c.orig.0);
		Some((head, tail, mark.place(flat, x, cluster)))
	}

	/// [`EllipsisAt::Path`]'s cut of clusters `lo..hi` into `room` (widths
	/// `w`): the head ends after a separator, the tail starts at one, the
	/// leaf stays whole and segments are kept from either end alternately.
	/// `None` when there is no separator or the leaf does not fit.
	fn cut_path(
		&self,
		items: &[InlineItem],
		lo: usize,
		hi: usize,
		room: f32,
		w: &impl Fn(usize, usize) -> f32,
	) -> Option<(usize, usize)> {
		let separators: Vec<usize> = (lo..hi)
			.filter(|&index| {
				let cluster = &self.clusters[index];
				cluster.kind == Kind::Text
					&& matches!(
						&items[cluster.item as usize],
						InlineItem::Text { text, .. }
							if matches!(
								text.get(cluster.orig.0 as usize..cluster.orig.1 as usize),
								Some("/" | "\\")
							)
					)
			})
			.collect();
		let &last = separators.last()?;
		// The leaf with its separator ("…/leaf"), else bare ("…leaf").
		let mut tail = [last, last + 1]
			.into_iter()
			.find(|&start| w(start, hi) <= room)?;
		let mut head = lo;
		// Head ends (just past a separator) and tail starts (a separator)
		// still to try, nearest the ends first.
		let leaf = tail;
		let mut ends = separators.iter().map(|&s| s + 1);
		let mut starts = separators.iter().rev().copied().filter(move |&s| s < leaf);
		let (mut head_done, mut tail_done) = (false, false);
		let mut head_turn = true;
		while !(head_done && tail_done) {
			if head_turn && !head_done {
				match ends.next() {
					Some(end) if end <= tail && w(lo, end) + w(tail, hi) <= room => head = end,
					_ => head_done = true,
				}
			} else if !head_turn && !tail_done {
				match starts.next() {
					Some(start) if start >= head && w(lo, head) + w(start, hi) <= room => {
						tail = start;
					},
					_ => tail_done = true,
				}
			}
			head_turn = !head_turn;
		}
		Some((head, tail))
	}

	/// Positions lines into a [`Paragraph`] of `intrinsic` (min-content,
	/// max-content) widths; `clamped`: `line-clamp` cut lines after the last
	/// of `lines`, which then ends in an ellipsis. Laid out around floats,
	/// each line goes in its band of `bands` (and an empty one gives no
	/// line box); else lines stack from the top, `max_width` wide. With
	/// `copied` (`previous`, `n`), the first `n` lines are those of
	/// `previous`, a paragraph this content built over the same first `n`
	/// lines, stacked from the top, unaligned, untrimmed and uncut: they are
	/// copied from it rather than built.
	fn build(
		&self,
		fonts: &mut FontSystem,
		items: &[InlineItem],
		lines: &[Range<usize>],
		max_width: Option<f32>,
		para: &ParagraphStyle,
		clamped: bool,
		intrinsic: (f32, f32),
		bands: Option<&[Band]>,
		copied: Option<(&Paragraph, usize)>,
	) -> Paragraph {
		let (min_content, max_content) = intrinsic;
		let first_strut = self
			.first_text
			.map(|index| (index, (self.items[index].above, self.items[index].below)));
		let longest = lines.iter().map(Range::len).max().unwrap_or(0);
		let mut scratch = Positions::with_capacity(longest + 1);
		let scales = self.fit_scales(lines, max_width, para.fit, &mut scratch);
		// An ellipsized or float-only line may discard nearly all its stops;
		// size those lines after truncation instead of retaining the estimate.
		let reserve_per_line = para.ellipsis || clamped || bands.is_some();
		let stop_count = if reserve_per_line {
			0
		} else {
			lines.last().map_or(0, |last| last.end)
		};
		let mut paragraph = Paragraph {
			lines: Vec::with_capacity(lines.len()),
			stops: Vec::with_capacity(stop_count),
			stop_bands: SmallVec::with_capacity(lines.len()),
			line_stops: Vec::with_capacity(lines.len()),
			min_content,
			max_content,
			bidi: self.level.is_some(),
			rtl: self.level.is_some_and(|level| level % 2 == 1),
			writing_mode: self.writing_mode,
			..Paragraph::default()
		};
		// Every run's glyphs, one after another.
		let mut flat = std::mem::take(&mut fonts.placed);
		flat.clear();
		let mut y = 0.0f32;
		// Each line box's band `(left, width)` when laid out around floats.
		let mut line_bands = Vec::with_capacity(bands.map_or(0, <[Band]>::len));
		let mut bidi_line = BidiLine::default();
		// The text-fit scales of the first and last lines.
		let mut edge_scales = (1.0f32, 1.0f32);
		let first = copied.map_or(0, |(previous, count)| {
			let kept = &previous.lines[..count];
			paragraph.lines.extend_from_slice(kept);
			// Copied, not shared: a kept line must not hold the buffer of a
			// paragraph that is otherwise gone.
			for run in paragraph.lines.iter_mut().flat_map(|line| &mut line.runs) {
				let start = flat.len();
				flat.extend_from_slice(&run.glyphs);
				run.glyphs = Glyphs::pending(start..flat.len());
			}
			for line in kept {
				paragraph.width = paragraph.width.max(line.width);
			}
			let stops = &previous.line_stops[..count];
			paragraph.line_stops.extend_from_slice(stops);
			let end = stops.last().map_or(0, |range| range.end as usize);
			paragraph.stops.extend_from_slice(&previous.stops[..end]);
			let bands = previous
				.stop_bands
				.partition_point(|b| (b.start as usize) < end);
			paragraph
				.stop_bands
				.extend_from_slice(&previous.stop_bands[..bands]);
			if let Some(last) = kept.last() {
				y = last.y + last.height;
			}
			count
		});
		for (number, range) in lines.iter().enumerate().skip(first) {
			let band = bands.map(|bands| bands[number]);
			if band.is_some_and(|band| band.empty) {
				continue;
			}
			if let Some(band) = band {
				y = band.y;
				line_bands.push((band.left, band.width));
			}
			let limit = band.map_or(max_width, |band| Some(band.width));
			let (content_end, mut drawn_end, newline) = self.line_ends(range);
			let scale = scales.get(number).copied().unwrap_or(1.0);
			let (mut width, xs) = self.positions(range.start, drawn_end, scale, &mut scratch);

			let overflows = para.ellipsis && limit.is_some_and(|limit| width > limit + EPSILON);
			let clamp_end = clamped && number + 1 == lines.len();
			if clamp_end {
				// The clamp ellipsis follows the last visible cluster.
				while drawn_end > range.start && self.hangs(&self.clusters[drawn_end - 1]) {
					drawn_end -= 1;
				}
			}
			// Clusters `head..tail` cut out of the line's middle, and how far
			// the tail moves left to follow the ellipsis.
			let mut gap: Option<(usize, usize, f32)> = None;
			let ellipsis = if overflows
				&& !clamp_end
				&& para.ellipsis_at != EllipsisAt::End
				&& self.level.is_none()
				&& let Some((head, tail, found)) = self.cut_middle(
					fonts,
					&mut flat,
					items,
					range,
					drawn_end,
					xs,
					limit.unwrap_or(f32::INFINITY),
					para.ellipsis_at,
				) {
				let shift = found.run.x + found.run.width - xs[tail - range.start];
				width = xs[drawn_end - range.start] + shift;
				gap = Some((head, tail, shift));
				Some(found)
			} else if (overflows || clamp_end)
				&& let Some((cut, found)) = self.truncate(
					fonts,
					&mut flat,
					items,
					range,
					drawn_end,
					xs,
					limit.unwrap_or(f32::INFINITY),
				) {
				drawn_end = cut;
				width = found.run.x + found.run.width;
				Some(found)
			} else {
				None
			};
			// How far cluster `index` of the line moves, `None` when cut.
			let moved = |index: usize| match gap {
				Some((head, tail, _)) if (head..tail).contains(&index) => None,
				Some((_, tail, shift)) if index >= tail => Some(shift),
				_ => Some(0.0),
			};

			let (above, below) = self.extent(
				range.start..drawn_end,
				newline.then_some(content_end),
				scale,
				ellipsis.as_ref().map(|found| found.item),
			);
			let baseline = y + above;
			let height = above + below;
			// Shaping run ids are consecutive in logical order. Ignore unshaped
			// edges at either end, and count only runs that survive a middle cut.
			let run_count = |lo: usize, hi: usize| {
				let mut runs = self.clusters[lo..hi]
					.iter()
					.map(|cluster| cluster.run)
					.filter(|&run| run != u32::MAX);
				runs
					.next()
					.map_or(0, |first| (runs.next_back().unwrap_or(first) - first) as usize + 1)
			};
			let runs = if self.runs.is_empty() {
				0
			} else if let Some((head, tail, _)) = gap {
				run_count(range.start, head) + run_count(tail, drawn_end)
			} else {
				run_count(range.start, drawn_end)
			};
			let mut line = Line {
				y,
				height,
				baseline,
				width,
				runs: Vec::with_capacity(runs + usize::from(ellipsis.is_some())),
				..Line::default()
			};
			if reserve_per_line {
				let skipped = gap.map_or(0, |(head, tail, _)| tail - head);
				paragraph
					.stops
					.reserve(drawn_end - range.start - skipped + usize::from(newline));
			}
			// Top edge of a box on this line.
			let box_top = |info: &ItemInfo| match info.align {
				BoxAlign::Baseline => baseline - info.above,
				BoxAlign::Top => y,
				BoxAlign::Bottom => y + height - info.above - info.below,
			};

			let stops_start = paragraph.stops.len() as u32;
			if let Some(level) = self.level {
				self.line_bidi(
					&mut bidi_line,
					level,
					range.start..drawn_end,
					xs,
					scale,
					ellipsis.map(|found| found.run),
					newline.then_some(content_end),
					&mut line,
					&mut paragraph,
					&mut flat,
				);
				paragraph
					.line_stops
					.push(stops_start..paragraph.stops.len() as u32);
				y += line.height;
				paragraph.width = paragraph.width.max(line.width);
				if paragraph.lines.is_empty() {
					edge_scales.0 = scale;
				}
				edge_scales.1 = scale;
				paragraph.lines.push(line);
				continue;
			}
			let mut index = range.start;
			while index < drawn_end {
				let Some(shift) = moved(index) else {
					// Cut out: the line goes on after the gap.
					index = gap.map_or(index + 1, |(_, tail, _)| tail);
					continue;
				};
				// A run stops where the middle is cut.
				let stop = gap
					.filter(|&(head, ..)| index < head)
					.map_or(drawn_end, |(head, ..)| head);
				let cluster = &self.clusters[index];
				let info = &self.items[cluster.item as usize];
				let x0 = xs[index - range.start] + shift;
				if cluster.kind == Kind::Float {
					index += 1;
					continue;
				}
				// Runs stop at item boundaries, so all their caret stops share
				// one span and the same vertical bounds.
				let (top, bottom) = if cluster.kind == Kind::Box {
					let top = box_top(info);
					line
						.boxes
						.push(PlacedBox { span: info.span, x: x0, y: top });
					(top, top + info.above + info.below)
				} else {
					(baseline - info.ascent * scale, baseline + info.descent * scale)
				};
				paragraph.start_band(top, bottom);
				if cluster.run == u32::MAX {
					paragraph.stops.push(Stop {
						span: info.span,
						start: cluster.orig.0,
						end: cluster.orig.1,
						x0,
						x1: xs[index - range.start + 1] + shift,
						newline: false,
						rtl: false,
					});
					index += 1;
					continue;
				}
				let shaped = &self.runs[cluster.run as usize];
				let end = stop.min(shaped.end);
				let last = &self.clusters[end - 1];
				let mut run = GlyphRun {
					span:           info.span,
					font:           shaped.font,
					upright:        shaped.upright,
					baseline_shift: shaped.baseline_shift * scale,
					glyphs:         Glyphs::default(),
					size:           info.size * scale,
					x:              x0,
					text_range:     cluster.orig.0 as usize..last.orig.1 as usize,
					width:          xs[end - range.start] + shift - x0,
				};
				let start = flat.len();
				let mut pen = x0;
				let clusters = &self.clusters[index..end];
				let lefts = &xs[index - range.start..end - range.start];
				let rights = &xs[index - range.start + 1..=end - range.start];
				// Slices of known length extend a list without a capacity check
				// per character, unlike pushes.
				let positions = clusters.iter().zip(lefts.iter().zip(rights));
				paragraph
					.stops
					.extend(positions.clone().map(|(current, (left, right))| Stop {
						span:    info.span,
						start:   current.orig.0,
						end:     current.orig.1,
						x0:      left + shift,
						x1:      right + shift,
						newline: false,
						rtl:     false,
					}));
				if shaped.at_pen {
					// Each following caret is the next pen. As with positioned
					// glyphs, finish the last advance at the run's exact end.
					pen = lefts[lefts.len() - 1] + shift;
					flat.extend(positions.map(|(current, (left, right))| {
						let at = left + shift;
						PlacedGlyph {
							glyph:   current.glyphs.0 as u16,
							x:       at,
							y:       f32::from_bits(current.glyphs.1) * scale,
							cluster: current.orig.0,
							advance: right + shift - at,
						}
					}));
				} else {
					for (current, left) in clusters.iter().zip(lefts) {
						let at = left + shift;
						let (first, last) = (current.glyphs.0 as usize, current.glyphs.1 as usize);
						push_cluster_glyphs(
							&mut flat,
							start,
							&self.glyphs[first..last],
							at,
							scale,
							current.orig.0,
							&mut pen,
						);
					}
				}
				index = end;
				run.finish_glyphs(&mut flat, start, pen);
				line.runs.push(run);
			}
			if newline {
				let cluster = &self.clusters[content_end];
				let info = &self.items[cluster.item as usize];
				let at = xs[drawn_end - range.start] + moved(drawn_end).unwrap_or(0.0);
				paragraph.start_band(baseline - info.ascent * scale, baseline + info.descent * scale);
				paragraph.stops.push(Stop {
					span:    info.span,
					start:   cluster.orig.0,
					end:     cluster.orig.1,
					x0:      at,
					x1:      at,
					newline: true,
					rtl:     false,
				});
			}
			paragraph
				.line_stops
				.push(stops_start..paragraph.stops.len() as u32);

			if let Some(found) = ellipsis {
				// Runs stay in visual order: a middle ellipsis goes between the
				// head's runs and the tail's.
				let at = line
					.runs
					.iter()
					.position(|run| run.x >= found.run.x + found.run.width - EPSILON)
					.filter(|_| gap.is_some())
					.unwrap_or(line.runs.len());
				line.runs.insert(at, found.run);
			}
			y += line.height;
			paragraph.width = paragraph.width.max(line.width);
			if paragraph.lines.is_empty() {
				edge_scales.0 = scale;
			}
			edge_scales.1 = scale;
			paragraph.lines.push(line);
		}
		paragraph.height = y;

		let container = max_width
			.filter(|w| w.is_finite())
			.unwrap_or(paragraph.width);
		// Where a line `width` wide starts in a line box `room` wide.
		let offset_for = |room: f32, width: f32| match para.align {
			Align::Left => 0.0,
			Align::Center => ((room - width) * 0.5).max(0.0),
			Align::Right => (room - width).max(0.0),
		};
		for (number, (line, stops)) in paragraph
			.lines
			.iter_mut()
			.zip(&paragraph.line_stops)
			.enumerate()
		{
			// A line beside floats starts at its band's left edge and aligns in
			// the band; its content's right edge is the paragraph's width.
			let offset = match line_bands.get(number) {
				Some(&(left, room)) => {
					let offset = left + offset_for(room, line.width);
					paragraph.width = paragraph.width.max(offset + line.width);
					offset
				},
				None => offset_for(container, line.width),
			};
			if offset == 0.0 {
				continue;
			}
			for run in &mut line.runs {
				run.x += offset;
				for glyph in &mut flat[run.glyphs.range()] {
					glyph.x += offset;
				}
			}
			for placed in &mut line.boxes {
				placed.x += offset;
			}
			for stop in &mut paragraph.stops[stops.start as usize..stops.end as usize] {
				stop.x0 += offset;
				stop.x1 += offset;
			}
		}
		if !flat.is_empty() {
			let glyphs = Arc::from(flat.as_slice());
			for run in paragraph.lines.iter_mut().flat_map(|line| &mut line.runs) {
				run.glyphs.seal(&glyphs);
			}
		}
		if flat.capacity() <= MAX_KEPT_GLYPHS {
			fonts.placed = flat;
		}
		let caret_x = line_bands
			.first()
			.map_or_else(|| offset_for(container, 0.0), |&(left, room)| left + offset_for(room, 0.0));
		paragraph.empty_caret = (caret_x, first_strut.map_or_default(|(_, (a, b))| a + b));
		self.trim_box(&mut paragraph, para.trim, edge_scales);
		paragraph.block_size = if paragraph.lines.is_empty() {
			paragraph.empty_caret.1
		} else {
			paragraph.height
		};
		paragraph
	}

	/// Applies `trim` ([`TextBoxTrim`]) to the built `paragraph`: the
	/// paragraph's top goes to the first line's over edge of the root inline
	/// box's primary font (the first text item's), every line moving up as
	/// much, and its bottom to the last line's under edge. `scales` are the
	/// text-fit scales of the first and last lines.
	fn trim_box(&self, paragraph: &mut Paragraph, trim: TextBoxTrim, scales: (f32, f32)) {
		let Some(root) = self.first_text.map(|index| &self.items[index]) else {
			return;
		};
		let (Some(first), Some(last)) = (paragraph.lines.first(), paragraph.lines.last()) else {
			return;
		};
		let start = trim.start.map_or(0.0, |edge| {
			let over = match edge {
				OverEdge::Text => root.ascent,
				OverEdge::Cap => root.cap_height,
				OverEdge::Ex => root.x_height,
			};
			first.baseline - over * scales.0 - first.y
		});
		let end = trim.end.map_or(0.0, |edge| {
			let under = match edge {
				UnderEdge::Text => root.descent,
				UnderEdge::Alphabetic => 0.0,
			};
			last.y + last.height - (last.baseline + under * scales.1)
		});
		if start == 0.0 && end == 0.0 {
			return;
		}
		for line in &mut paragraph.lines {
			line.y -= start;
			line.baseline -= start;
			for placed in &mut line.boxes {
				placed.y -= start;
			}
		}
		for band in &mut paragraph.stop_bands {
			band.top -= start;
			band.bottom -= start;
		}
		paragraph.height -= start + end;
	}

	/// Places line `clusters` (logical pen positions `xs` from their start,
	/// `line.width` of content, text scaled `scale` times by [`Fit`]) of a
	/// bidi paragraph at level `para` in visual order (rules L1 and L2):
	/// their caret stops in visual order, the line break `newline` on the
	/// line's logical-end side, boxes, glyph runs and `ellipsis` at the
	/// logical end. A right-to-left paragraph's hanging spaces hang off the
	/// left edge.
	fn line_bidi(
		&self,
		scratch: &mut BidiLine,
		para: u8,
		clusters: Range<usize>,
		xs: &[f32],
		scale: f32,
		ellipsis: Option<GlyphRun>,
		newline: Option<usize>,
		line: &mut Line,
		paragraph: &mut Paragraph,
		flat: &mut Vec<PlacedGlyph>,
	) {
		let rtl = para % 2 == 1;
		let clusters = &self.clusters[clusters];
		let count = clusters.len();
		let BidiLine { levels, order } = scratch;
		levels.clear();
		levels.extend(clusters.iter().map(|c| c.level));
		bidi::reset(
			levels,
			|index| match clusters[index].kind {
				Kind::Tab | Kind::Newline => Reset::Separator,
				Kind::Space | Kind::EdgeStart | Kind::EdgeEnd => Reset::White,
				_ if clusters[index].white => Reset::White,
				_ => Reset::Keep,
			},
			para,
		);
		bidi::visual_order(levels, order);
		let advance = |index: usize| xs[index + 1] - xs[index];
		// Logical width (hanging spaces and all) against the content width (or
		// content plus ellipsis): the difference sits left of 0 when the
		// logical end is on the left.
		let total = xs[count];
		let first = if rtl { line.width - total } else { 0.0 };
		let mut pen = first;
		let push_newline = |paragraph: &mut Paragraph, at: f32| {
			let Some(index) = newline else { return };
			let cluster = &self.clusters[index];
			let info = &self.items[cluster.item as usize];
			paragraph
				.start_band(line.baseline - info.ascent * scale, line.baseline + info.descent * scale);
			paragraph.stops.push(Stop {
				span: info.span,
				start: cluster.orig.0,
				end: cluster.orig.1,
				x0: at,
				x1: at,
				newline: true,
				rtl,
			});
		};
		if rtl {
			push_newline(paragraph, first);
		}
		let mut visual = 0;
		while visual < count {
			let first = visual;
			let index = order[first] as usize;
			let cluster = &clusters[index];
			let start = paragraph.stops.len();
			let x = pen;
			let info = &self.items[cluster.item as usize];
			// A shaping run stays within one item. Unshaped clusters (tabs,
			// boxes, edges and floats) have no such common metrics.
			if cluster.run != u32::MAX {
				paragraph.start_band(
					line.baseline - info.ascent * scale,
					line.baseline + info.descent * scale,
				);
			}
			while visual < count && clusters[order[visual] as usize].run == cluster.run {
				let at = order[visual] as usize;
				let current = &clusters[at];
				visual += 1;
				let left = pen;
				pen += advance(at);
				let span = if cluster.run == u32::MAX {
					if current.kind == Kind::Float {
						continue;
					}
					let info = &self.items[current.item as usize];
					let (top, bottom) = if current.kind == Kind::Box {
						let top = box_top(info, line);
						line
							.boxes
							.push(PlacedBox { span: info.span, x: left, y: top });
						(top, top + info.above + info.below)
					} else {
						(line.baseline - info.ascent * scale, line.baseline + info.descent * scale)
					};
					paragraph.start_band(top, bottom);
					info.span
				} else {
					info.span
				};
				paragraph.stops.push(Stop {
					span,
					start: current.orig.0,
					end: current.orig.1,
					x0: left,
					x1: pen,
					newline: false,
					rtl: levels[at] % 2 == 1,
				});
			}
			if cluster.run == u32::MAX {
				continue;
			}
			let shaped = &self.runs[cluster.run as usize];
			let mut run = GlyphRun {
				span: info.span,
				font: shaped.font,
				upright: shaped.upright,
				baseline_shift: shaped.baseline_shift * scale,
				glyphs: Glyphs::default(),
				size: info.size * scale,
				x,
				width: pen - x,
				text_range: cluster.orig.0 as usize..cluster.orig.1 as usize,
			};
			// Every cluster in this shaped run emitted one stop in visual
			// order. Its left edge already is the glyph's origin.
			let from_glyph = flat.len();
			let mut pen = run.x;
			for (&index, stop) in order[first..visual].iter().zip(&paragraph.stops[start..]) {
				let current = &clusters[index as usize];
				let (from, to) = (current.glyphs.0 as usize, current.glyphs.1 as usize);
				push_cluster_glyphs(
					flat,
					from_glyph,
					&self.glyphs[from..to],
					stop.x0,
					scale,
					current.orig.0,
					&mut pen,
				);
				run.text_range.start = run.text_range.start.min(current.orig.0 as usize);
				run.text_range.end = run.text_range.end.max(current.orig.1 as usize);
			}
			run.finish_glyphs(flat, from_glyph, pen);
			line.runs.push(run);
		}
		if !rtl {
			push_newline(paragraph, pen);
		}
		if let Some(mut run) = ellipsis {
			let x = if rtl { first - run.width } else { pen };
			let shift = x - run.x;
			run.x = x;
			for glyph in &mut flat[run.glyphs.range()] {
				glyph.x += shift;
			}
			line.runs.push(run);
		}
	}
}

/// Top edge of a box of item `info` on `line`.
fn box_top(info: &ItemInfo, line: &Line) -> f32 {
	match info.align {
		BoxAlign::Baseline => line.baseline - info.above,
		BoxAlign::Top => line.y,
		BoxAlign::Bottom => line.y + line.height - info.above - info.below,
	}
}

/// Gives every cluster its embedding level in a paragraph of level `base`
/// over the processed `text`, and marks white space for rule L1. Edges take
/// the level of the content they are glued to.
fn assign_levels(clusters: &mut [Cluster], starts: &[u32], text: &str, base: Level) {
	let _span = tracing::trace_span!("bidi_levels", bytes = text.len()).entered();
	let info = BidiInfo::new(text, Some(base));
	for (cluster, &[start, end]) in clusters.iter_mut().zip(starts.array_windows()) {
		let at = start as usize;
		if end > start && at < info.levels.len() {
			cluster.level = info.levels[at].number();
			cluster.white = bidi::is_white(info.original_classes[at]);
		} else {
			cluster.level = base.number();
		}
	}
	for index in 1..clusters.len() {
		if clusters[index].kind == Kind::EdgeEnd {
			clusters[index].level = clusters[index - 1].level;
		}
	}
	for index in (0..clusters.len().saturating_sub(1)).rev() {
		if clusters[index].kind == Kind::EdgeStart {
			clusters[index].level = clusters[index + 1].level;
		}
	}
}

/// U+2026 shaped for a line's truncation, not placed yet.
struct Mark {
	/// Item whose style it uses.
	item:           usize,
	/// That item's span.
	span:           u32,
	/// Font instance.
	font:           u32,
	/// Font size.
	size:           f32,
	/// Shaped glyphs.
	glyphs:         Vec<ShapedGlyph>,
	/// Advance width.
	width:          f32,
	upright:        bool,
	baseline_shift: f32,
}

impl Mark {
	/// The ellipsis run placed at `x`, standing at source offset `cluster`,
	/// its glyphs added to `flat`.
	fn place(self, flat: &mut Vec<PlacedGlyph>, x: f32, cluster: u32) -> Ellipsis {
		let mut run = GlyphRun {
			span: self.span,
			font: self.font,
			size: self.size,
			glyphs: Glyphs::default(),
			x,
			width: self.width,
			upright: self.upright,
			baseline_shift: self.baseline_shift,
			text_range: cluster as usize..cluster as usize,
		};
		if !run.invisible() {
			let start = flat.len();
			let mut pen = x;
			flat.extend(self.glyphs.iter().map(|g| {
				let placed = PlacedGlyph {
					glyph: g.glyph,
					x: pen + g.x_offset,
					y: g.y_offset,
					cluster,
					advance: g.advance,
				};
				pen += g.advance;
				placed
			}));
			run.glyphs = Glyphs::pending(start..flat.len());
		}
		Ellipsis { run, item: self.item }
	}
}

/// A truncation ellipsis placed on a line.
struct Ellipsis {
	/// The ellipsis glyph run.
	run:  GlyphRun,
	/// Item whose style it uses.
	item: usize,
}

/// CSS word-separator characters (css-text-3 `word-spacing`).
const fn word_separator(c: char) -> bool {
	matches!(
		c,
		'\u{20}' | '\u{A0}' | '\u{1361}' | '\u{10100}' | '\u{10101}' | '\u{1039F}' | '\u{1091F}'
	)
}

impl FontSystem {
	/// Prepares atlas keys for one font instance from the shaper at a
	/// device-pixel size.
	pub fn run_glyphs(&mut self, font: u32, px: f32, mask: GlyphMask, snap: TextSnap) -> RunGlyphs {
		let sized = self.sized_font(font, px);
		let face = self.fonts[font as usize].face;
		let mask = if self.faces[face as usize].color {
			GlyphMask::Antialiased
		} else {
			mask
		};
		RunGlyphs { sized, font, px, mask, snap }
	}
}

impl Paragraph {
	/// Sets the block size of the containing line box stack. In vertical-rl
	/// the first column starts at its right edge, even if the stack is narrower.
	pub const fn set_block_size(&mut self, size: f32) {
		self.block_size = size;
	}

	/// Maps inline/block coordinates to a physical point relative to the box.
	pub fn physical_point(&self, inline: f32, block: f32) -> Vec2 {
		match self.writing_mode {
			WritingMode::HorizontalTb => Vec2::new(inline, block),
			WritingMode::VerticalRl => Vec2::new(self.block_size - block, inline),
			WritingMode::VerticalLr => Vec2::new(block, inline),
		}
	}

	/// Maps a physical point relative to the box to inline/block coordinates.
	pub fn logical_point(&self, point: Vec2) -> Vec2 {
		match self.writing_mode {
			WritingMode::HorizontalTb => point,
			WritingMode::VerticalRl => Vec2::new(point.y, self.block_size - point.x),
			WritingMode::VerticalLr => Vec2::new(point.y, point.x),
		}
	}

	/// Maps an inline/block rectangle to physical coordinates.
	pub fn physical_rect(&self, rect: Rect) -> Rect {
		self.writing_mode.physical_rect(rect, self.block_size)
	}

	/// The physical position of a glyph's origin. Glyphs in a vertical
	/// paragraph turn clockwise only if their run is not upright.
	pub fn glyph_position(&self, line: &Line, run: &GlyphRun, glyph: &PlacedGlyph) -> Vec2 {
		self.physical_point(glyph.x, line.baseline + run.baseline_shift + glyph.y)
	}

	/// [`RunGlyphs`] for `run` with coverage `mask` and pens placed per `snap`
	/// at `scale` device px per CSS px: interns the run's sized font and
	/// resolves the effective mask once for the whole run. Color faces ignore
	/// `mask` (Skia draws them as color bitmaps).
	#[allow(clippy::unused_self, reason = "keeps glyph lookup on the paragraph that owns the runs")]
	pub fn run_glyphs(
		&self,
		fonts: &mut FontSystem,
		run: &GlyphRun,
		mask: GlyphMask,
		snap: TextSnap,
		scale: f32,
	) -> RunGlyphs {
		fonts.run_glyphs(run.font, run.size * scale, mask, snap)
	}

	/// Takes span `span`'s source byte offsets (caret stops, glyph clusters,
	/// run ranges) through `map`, which must keep their order: the paragraph
	/// then answers in the offsets of a text the laid-out one stands for (a
	/// password field lays out a mask per character of its value and
	/// measures the value).
	pub fn map_offsets(&mut self, span: u32, map: impl Fn(usize) -> usize) {
		let map32 = |at: u32| map(at as usize) as u32;
		for stop in self.stops.iter_mut().filter(|stop| stop.span == span) {
			stop.start = map32(stop.start);
			stop.end = map32(stop.end);
		}
		// A layout's runs share one buffer: taken from all of them, it changes
		// in place. Runs given glyphs of their own keep those.
		let mut runs = self.lines.iter().flat_map(|line| &line.runs);
		let mut shared = runs.find_map(|run| run.glyphs.buffer.clone());
		if let Some(shared) = &shared {
			for run in self.lines.iter_mut().flat_map(|line| &mut line.runs) {
				run.glyphs.buffer.take_if(|own| Arc::ptr_eq(own, shared));
			}
		}
		let flat: &mut [PlacedGlyph] = shared.as_mut().map_or(&mut [], Arc::make_mut);
		for run in self
			.lines
			.iter_mut()
			.flat_map(|line| &mut line.runs)
			.filter(|run| run.span == span)
		{
			run.text_range = map(run.text_range.start)..map(run.text_range.end);
			let range = run.glyphs.range();
			let glyphs = match &mut run.glyphs.buffer {
				Some(own) => &mut Arc::make_mut(own)[range],
				None => &mut flat[range],
			};
			for glyph in glyphs {
				glyph.cluster = map32(glyph.cluster);
			}
		}
		if let Some(shared) = &shared {
			for run in self.lines.iter_mut().flat_map(|line| &mut line.runs) {
				run.glyphs.seal(shared);
			}
		}
	}

	/// Per-line rectangles `(x, y, width, height)` covering span `span`'s
	/// inline content area (for backgrounds, chips and underlines).
	pub fn span_rects(&self, span: u32) -> Vec<Rect> {
		let mut rects = Vec::new();
		for stops in &self.line_stops {
			let mut bounds: Option<(Vec2, Vec2)> = None;
			for (stop, band) in self.bounded_stops(stops.clone()) {
				if stop.span != span || stop.newline {
					continue;
				}
				let (lo, hi) = (Vec2::new(stop.x0, band.top), Vec2::new(stop.x1, band.bottom));
				bounds = Some(bounds.map_or((lo, hi), |(lo0, hi0)| (lo0.min(lo), hi0.max(hi))));
			}
			if let Some((lo, hi)) = bounds {
				rects.push(self.physical_rect(Rect::from_origin_size(lo, (hi - lo).into())));
			}
		}
		rects
	}

	/// Content-area boxes `(span, rect)` of line `line`'s caret stops,
	/// forced breaks left out, in visual order: what [`Self::span_rects`]
	/// unites per span and line.
	pub fn stop_boxes(&self, line: usize) -> impl Iterator<Item = (u32, Rect)> + '_ {
		self
			.logical_stop_boxes(line)
			.map(|(span, rect)| (span, self.physical_rect(rect)))
	}

	/// Content boxes of caret stops in inline/block coordinates.
	pub fn logical_stop_boxes(&self, line: usize) -> impl Iterator<Item = (u32, Rect)> + '_ {
		self
			.bounded_stops(self.line_stops.get(line).cloned().unwrap_or(0..0))
			.filter(|(stop, _)| !stop.newline)
			.map(|(stop, band)| {
				(stop.span, Rect::new(stop.x0, band.top, stop.x1 - stop.x0, band.bottom - band.top))
			})
	}

	/// The union of each run of consecutive [`Self::logical_stop_boxes`] of
	/// one span on line `line`, without making every box: only the edges
	/// along the line differ among the stops of a run in one band.
	pub fn logical_span_boxes(&self, line: usize) -> impl Iterator<Item = (u32, Rect)> + '_ {
		let range = self.line_stops.get(line).cloned().unwrap_or(0..0);
		let first = self
			.stop_bands
			.partition_point(|b| b.start <= range.start)
			.saturating_sub(1);
		let mut bands = &self.stop_bands[first..];
		let (start, end) = (range.start as usize, range.end as usize);
		let mut at = start;
		std::iter::from_fn(move || {
			let mut united: Option<(u32, Rect)> = None;
			while at < end {
				let Stop { span, x0: mut left, x1: mut right, newline, .. } = self.stops[at];
				if newline {
					at += 1;
					continue;
				}
				if united.is_some_and(|(other, _)| other != span) {
					break;
				}
				while bands.get(1).is_some_and(|b| b.start as usize <= at) {
					bands = &bands[1..];
				}
				let until = bands.get(1).map_or(end, |b| end.min(b.start as usize));
				at += 1;
				for stop in &self.stops[at..until] {
					if stop.span != span || stop.newline {
						break;
					}
					left = left.min(stop.x0);
					right = right.max(stop.x1);
					at += 1;
				}
				let band = &bands[0];
				let rect = Rect::new(left, band.top, right - left, band.bottom - band.top);
				united = Some((span, united.map_or(rect, |(_, r)| r.union(&rect))));
			}
			united
		})
	}

	/// Line `line`'s caret stops in visual order as `(span, source byte
	/// range, inline-start and inline-end edges)`, a forced break with no width
	/// where the line ends: every character's place in one pass, where
	/// [`Self::selection_rects`] per character scans the paragraph each time.
	pub fn stop_ranges(
		&self,
		line: usize,
	) -> impl Iterator<Item = (u32, Range<usize>, f32, f32)> + '_ {
		self.stops_of(line).iter().map(|stop| {
			let (a, b) = if stop.rtl {
				(stop.x1, stop.x0)
			} else {
				(stop.x0, stop.x1)
			};
			(stop.span, stop.start as usize..stop.end as usize, a, b)
		})
	}

	/// Line `line`'s caret stops (none past the last line).
	fn stops_of(&self, line: usize) -> &[Stop] {
		let range = self.line_stops.get(line).cloned().unwrap_or(0..0);
		&self.stops[range.start as usize..range.end as usize]
	}

	/// Span and source byte offset of the caret position nearest to `(x, y)`.
	pub fn hit(&self, x: f32, y: f32) -> (u32, usize) {
		let point = self.logical_point(Vec2::new(x, y));
		self.hit_logical(point.x, point.y)
	}

	/// Like [`Self::hit`], with a point in the paragraph's inline/block axes.
	pub fn hit_logical(&self, x: f32, y: f32) -> (u32, usize) {
		let Some(last) = self.lines.len().checked_sub(1) else {
			return (0, 0);
		};
		let line = self
			.lines
			.iter()
			.position(|line| y < line.y + line.height)
			.unwrap_or(last);
		let range = &self.line_stops[line];
		let stops = &self.stops[range.start as usize..range.end as usize];
		let Some(final_stop) = stops.last() else {
			return (0, 0);
		};
		if self.bidi {
			return hit_bidi(stops, x);
		}
		for stop in stops {
			if stop.newline || x < f32::midpoint(stop.x0, stop.x1) {
				return (stop.span, stop.start as usize);
			}
		}
		(final_stop.span, final_stop.end as usize)
	}

	/// Line index and x of the caret at `offset` in span `span`. Right after
	/// a hard break with no stop of the span there, the start of the next
	/// line (another span's content, such as an inline caret box); the
	/// break's own position when no line follows. An offset no stop covers
	/// (in spaces a line dropped at its soft wrap, or collapsed ones, even a
	/// whole span of them) sits after the content before it in source order,
	/// else at the first line's start; `None` only without stops.
	fn locate(&self, span: u32, offset: usize) -> Option<(usize, f32)> {
		if self.bidi {
			return self.locate_bidi(span, offset);
		}
		let at = (span, offset as u32);
		let mut trailing = None;
		let mut before: Option<((u32, u32), (usize, f32))> = None;
		for (line, range) in self.line_stops.iter().enumerate() {
			for stop in &self.stops[range.start as usize..range.end as usize] {
				let end = (stop.span, stop.end);
				let after = || {
					if stop.newline {
						self.line_head(line + 1).unwrap_or((line, stop.x0))
					} else {
						(line, stop.x1)
					}
				};
				if end <= at && before.is_none_or(|(last, _)| end > last) {
					before = Some((end, after()));
				}
				if stop.span != span {
					continue;
				}
				if stop.start == at.1 || (stop.start < at.1 && at.1 < stop.end) {
					return Some((line, stop.x0));
				}
				if stop.end == at.1 {
					trailing = Some(after());
				}
			}
		}
		trailing
			.or_else(|| before.map(|(_, caret)| caret))
			.or_else(|| self.line_head(0))
	}

	/// [`Self::locate`] with stops in visual order, each with its direction:
	/// the caret goes to the leading edge of the text after the offset, else
	/// to the trailing edge of the text before it on its line, else to the
	/// line break.
	fn locate_bidi(&self, span: u32, offset: usize) -> Option<(usize, f32)> {
		let at = (span, offset as u32);
		let (mut trailing, mut newline) = (None, None);
		let mut before: Option<((u32, u32), (usize, f32))> = None;
		for (line, range) in self.line_stops.iter().enumerate() {
			for stop in &self.stops[range.start as usize..range.end as usize] {
				let end = (stop.span, stop.end);
				let after = || {
					if stop.newline {
						self.line_head(line + 1).unwrap_or((line, stop.x0))
					} else {
						(line, stop.trailing())
					}
				};
				if end <= at && before.is_none_or(|(last, _)| end > last) {
					before = Some((end, after()));
				}
				if stop.span != span {
					continue;
				}
				if stop.newline {
					if stop.start == at.1 {
						newline = Some((line, stop.x0));
					}
				} else if stop.start == at.1 || (stop.start < at.1 && at.1 < stop.end) {
					return Some((line, stop.leading()));
				}
				if stop.end == at.1 {
					trailing = Some(after());
				}
			}
		}
		trailing
			.or(newline)
			.or_else(|| before.map(|(_, caret)| caret))
			.or_else(|| self.line_head(0))
	}

	/// Line `line`'s index and the x of the caret at its logical start (its
	/// first stop's left edge without bidi), when it exists.
	fn line_head(&self, line: usize) -> Option<(usize, f32)> {
		let range = self.line_stops.get(line)?;
		let stops = self.stops.get(range.start as usize..range.end as usize)?;
		let x = if self.bidi {
			stops.iter().min_by_key(|s| (s.span, s.start))?.leading()
		} else {
			stops.first()?.x0
		};
		Some((line, x))
	}

	/// Whether this paragraph laid out bidirectionally (right-to-left base
	/// direction or right-to-left content): its carets then move visually
	/// with [`Self::visual_step`].
	pub const fn is_bidi(&self) -> bool {
		self.bidi
	}

	/// Whether the base direction is right to left.
	pub const fn is_rtl(&self) -> bool {
		self.rtl
	}

	/// Span and source offset of the carets at the logical start and end of
	/// line `line` (the end before its line break): what hit testing the
	/// line's left and right ends gives without bidi. `None` past the last
	/// line or on a line without stops.
	pub fn line_bounds(&self, line: usize) -> Option<((u32, usize), (u32, usize))> {
		let range = self.line_stops.get(line)?;
		let stops = &self.stops[range.start as usize..range.end as usize];
		let first = stops.iter().min_by_key(|s| (s.span, s.start))?;
		let end = match stops.iter().find(|s| s.newline) {
			Some(newline) => (newline.span, newline.start),
			None => stops
				.iter()
				.map(|s| (s.span, s.end))
				.max()
				.unwrap_or((first.span, first.end)),
		};
		Some(((first.span, first.start as usize), (end.0, end.1 as usize)))
	}

	/// The caret position visually next to the caret at `offset` of span
	/// `span`: to its right (`right`) or left on its line; past the line's
	/// visual end, the nearest one on the next line in logical order going
	/// forward in the base direction, the previous line going backward.
	/// `None` at the paragraph's ends (or without stops).
	pub fn visual_step(&self, span: u32, offset: usize, right: bool) -> Option<(u32, usize)> {
		let (line, x) = self.locate(span, offset)?;
		let here = (span, offset as u32);
		let mut carets = Vec::new();
		self.carets(line, &mut carets);
		let distance = |caret: &(f32, u32, u32)| (caret.0 - x).abs();
		let index = carets
			.iter()
			.enumerate()
			.filter(|(_, caret)| (caret.1, caret.2) == here)
			.min_by(|a, b| distance(a.1).total_cmp(&distance(b.1)))
			.or_else(|| {
				carets
					.iter()
					.enumerate()
					.min_by(|a, b| distance(a.1).total_cmp(&distance(b.1)))
			})
			.map(|(index, _)| index)?;
		// Positions at the caret's own x (the other side of a direction
		// boundary) are passed over: every step moves the caret.
		let from = carets[index].0;
		let moved = |caret: &&(f32, u32, u32)| (caret.0 - from).abs() > EPSILON;
		let next = if right {
			carets[index + 1..].iter().find(moved)
		} else {
			carets[..index].iter().rev().find(moved)
		};
		if let Some(caret) = next {
			return Some((caret.1, caret.2 as usize));
		}
		let forward = right != self.rtl;
		let target = if forward {
			Some(line + 1).filter(|&next| next < self.lines.len())
		} else {
			line.checked_sub(1)
		}?;
		carets.clear();
		self.carets(target, &mut carets);
		// The target line's caret nearest this line in logical order: its
		// start going forward, its end going backward; else the visual side
		// the base direction puts it on.
		let (start, end) = self.line_bounds(target)?;
		let (span, at) = if forward { start } else { end };
		let want = (span, at as u32);
		let other = |caret: &&(f32, u32, u32)| (caret.1, caret.2) != here;
		let found = carets
			.iter()
			.find(|caret| (caret.1, caret.2) == want && want != here)
			.or_else(|| {
				if forward == self.rtl {
					carets.iter().rev().find(other)
				} else {
					carets.iter().find(other)
				}
			});
		found.map(|caret| (caret.1, caret.2 as usize))
	}

	/// The distinct caret positions `(x, span, offset)` of line `line` in
	/// visual order: each stop edge whose offset [`Self::locate`] shows
	/// there (the leading edge of the text after an offset wins over the
	/// trailing edge of the text before it, which wins over the line break).
	fn carets(&self, line: usize, out: &mut Vec<(f32, u32, u32)>) {
		let Some(range) = self.line_stops.get(line) else {
			return;
		};
		let stops = &self.stops[range.start as usize..range.end as usize];
		// An offset ending this line may start the next one.
		let next = self
			.line_stops
			.get(line + 1)
			.map_or_default(|r| &self.stops[r.start as usize..r.end as usize]);
		let starts = |span: u32, at: u32| {
			stops
				.iter()
				.chain(next)
				.any(|s| !s.newline && s.span == span && s.start == at)
		};
		let ends = |span: u32, at: u32| {
			stops
				.iter()
				.any(|s| !s.newline && s.span == span && s.end == at)
		};
		let mut push = |x: f32, span: u32, at: u32| {
			if out
				.last()
				.is_none_or(|last: &(f32, u32, u32)| (last.1, last.2) != (span, at))
			{
				out.push((x, span, at));
			}
		};
		for stop in stops {
			if stop.newline {
				if !ends(stop.span, stop.start) {
					push(stop.x0, stop.span, stop.start);
				}
				continue;
			}
			// The left edge leads left-to-right text and trails right-to-left
			// text; the right edge the other way round.
			let (left, right) = (stop.left_offset(), stop.right_offset());
			if !stop.rtl || !starts(stop.span, left) {
				push(stop.x0, stop.span, left);
			}
			if stop.rtl || !starts(stop.span, right) {
				push(stop.x1, stop.span, right);
			}
		}
	}

	/// Caret `(inline, block, block extent)` before byte `offset` of `span`.
	pub fn caret(&self, span: u32, offset: usize) -> (f32, f32, f32) {
		if let Some((line, x)) = self.locate(span, offset) {
			let line = &self.lines[line];
			return (x, line.y, line.height);
		}
		match self.lines.first() {
			Some(line) => {
				let x = self.stops.first().map_or_default(|stop| stop.x0);
				(x, line.y, line.height)
			},
			None => (self.empty_caret.0, 0.0, self.empty_caret.1),
		}
	}

	/// Physical caret rectangle before byte `offset` of `span`, with the
	/// given thickness along the inline axis.
	pub fn caret_rect(&self, span: u32, offset: usize, thickness: f32) -> Rect {
		let (inline, block, extent) = self.caret(span, offset);
		self.physical_rect(Rect::new(inline, block, thickness, extent))
	}

	/// Physical rectangles highlighting the selection between two caret
	/// positions.
	pub fn selection_rects(&self, from: (u32, usize), to: (u32, usize)) -> Vec<Rect> {
		let mut rects = self.logical_selection_rects(from, to);
		if self.writing_mode.is_vertical() {
			for rect in &mut rects {
				*rect = self.physical_rect(*rect);
			}
		}
		rects
	}

	/// Selection rectangles in inline/block axes, for line-relative decorations.
	pub fn logical_selection_rects(&self, from: (u32, usize), to: (u32, usize)) -> Vec<Rect> {
		if self.bidi {
			return self.selection_rects_bidi(from, to);
		}
		let (Some(a), Some(b)) = (self.locate(from.0, from.1), self.locate(to.0, to.1)) else {
			return Vec::new();
		};
		let (start, end) = if (a.0, a.1) <= (b.0, b.1) {
			(a, b)
		} else {
			(b, a)
		};
		let mut rects = Vec::new();
		for line_index in start.0..=end.0 {
			let line = &self.lines[line_index];
			let range = &self.line_stops[line_index];
			let stops = &self.stops[range.start as usize..range.end as usize];
			let left = stops.first().map_or_default(|s| s.x0);
			let right = stops.iter().map(|s| s.x1).fold(left, f32::max);
			let x0 = if line_index == start.0 { start.1 } else { left };
			let x1 = if line_index == end.0 { end.1 } else { right };
			if x1 > x0 {
				rects.push(Rect::new(x0, line.y, x1 - x0, line.height));
			}
		}
		rects
	}

	/// [`Self::selection_rects`] of a bidi paragraph: the selected text may be
	/// visually discontinuous, so each line gets one rectangle per visually
	/// contiguous piece of the stops inside the range.
	fn selection_rects_bidi(&self, from: (u32, usize), to: (u32, usize)) -> Vec<Rect> {
		let (from, to) = ((from.0, from.1 as u32), (to.0, to.1 as u32));
		let (low, high) = if from <= to { (from, to) } else { (to, from) };
		let mut rects: Vec<Rect> = Vec::new();
		if low == high {
			return rects;
		}
		for (line, range) in self.lines.iter().zip(&self.line_stops) {
			let first = rects.len();
			for stop in &self.stops[range.start as usize..range.end as usize] {
				if stop.newline
					|| stop.x1 <= stop.x0
					|| (stop.span, stop.start) < low
					|| (stop.span, stop.end) > high
				{
					continue;
				}
				if rects.len() > first
					&& let Some(last) = rects.last_mut()
					&& (last.x + last.w - stop.x0).abs() < EPSILON
				{
					last.w = stop.x1 - last.x;
					continue;
				}
				rects.push(Rect::new(stop.x0, line.y, stop.x1 - stop.x0, line.height));
			}
		}
		rects
	}
}

/// [`Paragraph::hit`] on a bidi line's `stops` (visual order) at `x`: the
/// caret at the nearer edge of the text under `x` (the logical start of
/// left-to-right text's left half, the logical end of right-to-left text's),
/// the line break only on a line without text.
fn hit_bidi(stops: &[Stop], x: f32) -> (u32, usize) {
	let mut text = stops.iter().filter(|stop| !stop.newline).peekable();
	let Some(&first) = text.peek() else {
		return stops
			.first()
			.map_or_default(|stop| (stop.span, stop.start as usize));
	};
	let mut last = first;
	for stop in text {
		if x < f32::midpoint(stop.x0, stop.x1) {
			return (stop.span, stop.left_offset() as usize);
		}
		last = stop;
	}
	(last.span, last.right_offset() as usize)
}
