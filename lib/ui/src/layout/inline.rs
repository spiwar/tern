//! Inline formatting contexts: anonymous boxes holding runs of inline-level
//! content, item building (text runs, inline-element edge spacers, atomic
//! boxes), measurement as layout leaves, atomic placement and fragment rects.

use std::{ops::Range, rc::Rc};

use smallvec::SmallVec;
use stencil_layout::{
	AbsoluteAxis, AvailableSpace, Baselines, Bfc, Cache, Clear, Float, FloatContext, Floats, Layout,
	LayoutInput, LayoutOutput, LayoutTree, Point, Rect, RequestedAxis, RunMode, Size,
};

use super::{
	AnonKey, InlineLayout, computed,
	convert::{BORDER, MARGIN, PADDING, edges},
	same_line_geometry,
	tree::{Kind, Ref, Tree, decode, is_float, request, tid},
};
use crate::{
	ComputedStyle, NodeId, NodeKind, Nodes, Tag,
	css::{Keyword as K, Property as P},
	gfx, style, text,
};

/// Most paragraph layouts cached per anonymous box (one per width constraint).
const MAX_RESULTS: usize = 4;

/// Whether a paragraph cache key (`f32::to_bits` of the width, `None`
/// unbounded) lays out at an intrinsic size: max-content or min-content
/// (zero wide), not a definite width.
fn intrinsic(key: Option<u32>) -> bool {
	key.is_none_or(|bits| f32::from_bits(bits) == 0.0)
}

/// An inline element's span range and box edges inside an IFC.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct InlineElement {
	/// The element.
	pub node:         NodeId,
	/// Spans produced by the element and its descendants.
	pub spans:        Range<u32>,
	/// Whether a start edge spacer was emitted.
	pub start_spacer: bool,
	/// Whether an end edge spacer was emitted.
	pub end_spacer:   bool,
	/// Inline-start and inline-end margins (`x`, `y`).
	pub margin:       gfx::Vec2,
	/// Block-start border + padding.
	pub top:          f32,
	/// Block-end border + padding.
	pub bottom:       f32,
}

/// An atomic inline box inside an IFC.
#[derive(Clone, Copy, Debug)]
struct Atomic {
	/// Index of its `InlineItem::Box`.
	item:   usize,
	/// The box.
	node:   NodeId,
	/// Border-box size.
	size:   gfx::Size,
	/// Margins (top, right, bottom, left).
	margin: gfx::Insets,
}

/// A float among the content of an IFC, placed by its block formatting
/// context's floats as line breaking reaches it.
#[derive(Clone, Copy, Debug)]
struct FloatBox {
	/// Index of its `InlineItem::Float`.
	item:   usize,
	/// The box.
	node:   NodeId,
	/// Its span.
	span:   u32,
	/// The side it floats to.
	side:   Float,
	/// `clear`.
	clear:  Clear,
	/// Border-box size.
	size:   gfx::Size,
	/// Margins (top, right, bottom, left).
	margin: gfx::Insets,
}

/// A box among an IFC's content (an atomic inline or a float) and where its
/// margin box goes.
struct Placed {
	node:   NodeId,
	/// Border-box size.
	size:   gfx::Size,
	/// Margins (top, right, bottom, left).
	margin: gfx::Insets,
	/// Where it goes.
	at:     Point<f32>,
}

impl FloatBox {
	/// Margin-box size in the paragraph's inline/block axes.
	fn outer(&self, mode: text::WritingMode) -> Size<f32> {
		let m = &self.margin;
		axes(mode, Size {
			width:  (self.size.w + m.left + m.right).max(0.0),
			height: (self.size.h + m.top + m.bottom).max(0.0),
		})
	}
}

fn axes<T>(mode: text::WritingMode, size: Size<T>) -> Size<T> {
	if mode.is_vertical() {
		Size { width: size.height, height: size.width }
	} else {
		size
	}
}

/// Physical insets, recast as block-start, inline-end, block-end, inline-start.
const fn logical_edges(mode: text::WritingMode, e: gfx::Insets) -> gfx::Insets {
	match mode {
		text::WritingMode::HorizontalTb => e,
		text::WritingMode::VerticalRl => gfx::Insets::new(e.right, e.bottom, e.left, e.top),
		text::WritingMode::VerticalLr => gfx::Insets::new(e.left, e.bottom, e.right, e.top),
	}
}

/// An anonymous box: a run of inline-level children of `holder` laid out as
/// one inline formatting context.
#[derive(Debug, Default)]
pub(super) struct AnonBox {
	/// The containing element.
	pub holder:    NodeId,
	/// Top-level DOM nodes of the run.
	pub children:  Vec<NodeId>,
	/// Whether this is an anonymous flex/grid item (else an anonymous block).
	pub flex_item: bool,
	/// Whether its lines open the holder's in-flow content (the first in-flow
	/// child of a block container), so its first line is the holder's first
	/// formatted line, which `text-box-trim: trim-start` trims.
	first_lines:   bool,
	/// Whether its lines close it: its last line is the holder's last
	/// formatted line (`trim-end`).
	last_lines:    bool,
	/// Width imposed by all measurements of this content. Intrinsic,
	/// mixed-width or float-dependent requests preclude an in-place reflow.
	demand:        WidthDemand,
	/// Layout cache.
	pub cache:     Cache,
	/// Unrounded layout (location relative to the holder's border box).
	pub layout:    Layout,
	/// Inline items (rebuilt when `built` is false).
	items:         Vec<text::InlineItem>,
	/// Span id → node.
	pub spans:     Vec<NodeId>,
	/// Inline elements.
	pub elements:  Vec<InlineElement>,
	/// Atomic inline boxes.
	atomics:       Vec<Atomic>,
	/// Floats among the content.
	floats:        Vec<FloatBox>,
	/// Whether `items` are current.
	built:         bool,
	/// Paragraph settings from the holder.
	para:          text::ParagraphStyle,
	/// The holder's computed style `items` and `para` were built from.
	holder_style:  Option<Rc<ComputedStyle>>,
	/// `items` shaped: a width no paragraph in `results` has lays out from
	/// it without shaping again (a pane resized re-wraps its text). What
	/// shaping reads is `items`, `para` and the fonts: it stands while a
	/// rebuild ([`Self::build`]) yields the same two, whatever made the box
	/// stale, and goes when fonts change which faces text takes
	/// ([`Self::invalidate`]).
	shaped:        Option<text::Shaped>,
	/// Paragraphs per width constraint (`f32::to_bits`, `None` = unbounded).
	/// A single imposed width needs no separately allocated result table.
	results:       SmallVec<[(Option<u32>, Rc<text::Paragraph>); 1]>,
	/// The last full layout, shared with the width cache and the published
	/// inline layout.
	pub paragraph: Option<Rc<text::Paragraph>>,
	/// The last full layout flowed around internal or external floats.
	excluded:      bool,
}

/// The widths an anonymous box's content was measured at since it was
/// last built ([`AnonBox::reflow`] needs one fixed width).
#[derive(Debug, Default)]
enum WidthDemand {
	/// Not measured yet.
	#[default]
	Unseen,
	/// Every measurement imposed this width.
	Fixed(f32),
	/// Measured at several widths, intrinsically or beside floats.
	Variable,
}

impl AnonBox {
	/// A new anonymous box over `children` of `holder`.
	pub(super) fn new(holder: NodeId, children: Vec<NodeId>, flex_item: bool) -> Self {
		Self { holder, children, flex_item, ..Self::default() }
	}

	/// Whether the items were built from `holder`, the holder's computed
	/// style: else they style its text after an older one.
	pub(super) fn built_from(&self, holder: &Rc<ComputedStyle>) -> bool {
		self
			.holder_style
			.as_ref()
			.is_some_and(|s| Rc::ptr_eq(s, holder))
	}

	/// Whether atomic inline boxes or floats are among the content.
	pub(super) const fn holds_boxes(&self) -> bool {
		!self.atomics.is_empty() || !self.floats.is_empty()
	}

	/// Drops built items, shaped text and cached layouts: the fonts shape
	/// the same text differently.
	pub(super) fn invalidate(&mut self) {
		self.stale();
		self.shaped = None;
		self.results.clear();
	}

	/// Records whether the box holds its holder's first and last formatted
	/// lines ([`Self::first_lines`], [`Self::last_lines`]); a change makes it
	/// stale, as its paragraph's trim follows them.
	pub(super) fn set_formatted_lines(&mut self, first: bool, last: bool) {
		if self.first_lines != first || self.last_lines != last {
			self.first_lines = first;
			self.last_lines = last;
			self.stale();
		}
	}

	/// Marks the items out of date (the content, its styles or the holder's
	/// may have changed) and drops the cached sizes. The next measure builds
	/// them again and keeps the shaped text when they came out the same.
	pub(super) fn stale(&mut self) {
		self.built = false;
		self.demand = WidthDemand::Unseen;
		self.cache.clear();
	}

	/// Reflows a label in its imposed width. Its parent sees the same size,
	/// baselines and scrollable overflow, but its inline fragments may change.
	pub(super) fn reflow(
		&mut self,
		nodes: &Nodes,
		fonts: &mut text::FontSystem,
		node: NodeId,
	) -> bool {
		let WidthDemand::Fixed(width) = self.demand else {
			return false;
		};
		let Some(before) = &self.paragraph else {
			return false;
		};
		if self.flex_item
			|| self.excluded
			|| self.para.writing_mode.is_vertical()
			|| self.children != [node]
			|| self.layout.size.width != width
			|| !self.built_from(&nodes[self.holder].style.computed)
			|| before.lines.len() != 1
			|| before.width > width
		{
			return false;
		}
		let (height, baseline) = (before.height, before.lines[0].baseline);
		self.refresh_content(nodes);
		if !self.built {
			return false;
		}
		let index = self.paragraph_at(fonts, Some(width));
		let paragraph = &self.results[index].1;
		if paragraph.lines.len() != 1
			|| paragraph.height != height
			|| paragraph.lines[0].baseline != baseline
			|| paragraph.width > width
		{
			return false;
		}
		self.layout.scrollable_overflow.right = paragraph.width;
		self.paragraph = Some(Rc::clone(paragraph));
		true
	}

	/// The holder and child list still match. A direct text child's only
	/// input besides its bytes is the holder style; keep the resolved span,
	/// strut and paragraph settings when the label changes in place.
	pub(super) fn refresh_content(&mut self, nodes: &Nodes) {
		if self.built
			&& !self.para.writing_mode.is_vertical()
			&& let [child] = self.children.as_slice()
			&& nodes[*child].parent == Some(self.holder)
			&& let NodeKind::Text(value) = &nodes[*child].kind
			&& let Some(text) = label_text(&mut self.items)
		{
			self.cache.clear();
			if text != value {
				text.clone_from(value);
				self.shaped = None;
				self.results.clear();
			}
		} else {
			self.stale();
		}
	}

	/// Rebuilds the inline items from the DOM. The shaped text and the
	/// paragraphs laid out from it stand when the items and the paragraph
	/// settings are what they were shaped from (but for the sizes of atomic
	/// boxes, which every measure takes afresh); else they are dropped.
	fn build(&mut self, nodes: &Nodes, fonts: &mut text::FontSystem, direction: text::Direction) {
		let holder = &nodes[self.holder].style.computed;
		let raise = style::text_baseline_shift(holder, fonts);
		// The first text item supplies the root strut. A direct label uses
		// the holder's style and can supply it itself unless its baseline
		// shifts. Keep span 0 reserved for the holder in either case.
		let label = raise == 0.0
			&& matches!(self.children.as_slice(), [child]
				if nodes[*child].parent == Some(self.holder) && nodes[*child].layout.data.kind == Kind::Text);
		let items = std::mem::replace(&mut self.items, Vec::with_capacity(if label { 1 } else { 2 }));
		let shaped_from = (items, std::mem::take(&mut self.para));
		self.spans.clear();
		self.spans.reserve_exact(2);
		self.elements.clear();
		self.atomics.clear();
		self.floats.clear();
		self.holder_style = Some(Rc::clone(holder));
		if !label {
			self.items.push(text::InlineItem::Text {
				text:  String::new(),
				style: style::text_style(holder),
				span:  0,
			});
		}
		self.spans.push(self.holder);
		let mut para = style::paragraph_style(holder);
		para.ellipsis = para.ellipsis
			&& !self.flex_item
			&& clips(holder)
			&& matches!(para.white_space, text::WhiteSpace::NoWrap | text::WhiteSpace::Pre);
		// `line-clamp` applies to block containers, whose lines these are.
		para.line_clamp = para.line_clamp.filter(|_| !self.flex_item);
		// So does `text-box-trim`, to the holder's first and last lines.
		para.trim = style::text_box_trim(holder, self.first_lines, self.last_lines);
		self.para = para;
		let children = std::mem::take(&mut self.children);
		for &c in &children {
			self.walk(nodes, fonts, c, raise);
		}
		self.children = children;
		let mut content = String::new();
		if direction == text::Direction::Auto {
			for item in &self.items {
				if let text::InlineItem::Text { text, .. } = item {
					content.push_str(text);
				}
			}
		}
		style::set_direction(&mut self.para, holder, direction, &content);
		self.built = true;
		let (items, para) = shaped_from;
		if self.shaped.is_some() && para == self.para && same_but_boxes(&items, &self.items) {
			// The items the text was shaped from, with the box sizes it and
			// `results` hold.
			self.items = items;
		} else {
			self.items.shrink_to_fit();
			self.shaped = None;
			self.results.clear();
		}
	}

	/// Appends the items of inline-level node `c`.
	fn walk(&mut self, nodes: &Nodes, fonts: &mut text::FontSystem, c: NodeId, raise: f32) {
		let node = &nodes[c];
		let data = &node.layout.data;
		let span = self.spans.len() as u32;
		match data.kind {
			Kind::Text => {
				if let NodeKind::Text(t) = &node.kind {
					let cs = &nodes[node.parent.unwrap_or(self.holder)].style.computed;
					let mut axes = style::text_span_style(cs);
					axes.raise = raise;
					if axes != self.para.span_style {
						self.para.span_styles.push((span, axes));
					}
					self.items.push(text::InlineItem::Text {
						text: t.clone(),
						style: style::text_style(cs),
						span,
					});
					self.spans.push(c);
				}
			},
			Kind::Contents => {
				let raise = raise + style::text_baseline_shift(&node.style.computed, fonts);
				for &child in &node.children {
					self.walk(nodes, fonts, child, raise);
				}
			},
			Kind::Inline => {
				let cs = &node.style.computed;
				let mode = self.para.writing_mode;
				let m = logical_edges(mode, edges(cs, MARGIN, 0.0));
				let b = logical_edges(mode, edges(cs, BORDER, 0.0));
				let p = logical_edges(mode, edges(cs, PADDING, 0.0));
				let first = self.spans.len() as u32;
				let start = m.left + b.left + p.left;
				let start_spacer = start != 0.0;
				if start_spacer {
					self.push_spacer(start, true, c);
				}
				let raise = raise + style::text_baseline_shift(cs, fonts);
				for &child in &node.children {
					self.walk(nodes, fonts, child, raise);
				}
				let end = m.right + b.right + p.right;
				let end_spacer = end != 0.0;
				if end_spacer {
					self.push_spacer(end, false, c);
				}
				self.elements.push(InlineElement {
					node: c,
					spans: first..self.spans.len() as u32,
					start_spacer,
					end_spacer,
					margin: gfx::Vec2::new(m.left, m.right),
					top: b.top + p.top,
					bottom: b.bottom + p.bottom,
				});
			},
			Kind::Hidden | Kind::Marker => {},
			_ if data.absolute => {},
			_ if is_float(data) => {
				self.floats.push(FloatBox {
					item: self.items.len(),
					node: c,
					span,
					side: data.style.float,
					clear: data.style.clear,
					size: gfx::Size::ZERO,
					margin: gfx::Insets::ZERO,
				});
				self
					.items
					.push(text::InlineItem::Float { width: 0.0, span });
				self.spans.push(c);
			},
			_ => {
				self.atomics.push(Atomic {
					item:   self.items.len(),
					node:   c,
					size:   gfx::Size::ZERO,
					margin: gfx::Insets::ZERO,
				});
				let align = match node.style.computed.keyword(P::VerticalAlign) {
					Some(K::Top) => text::BoxAlign::Top,
					Some(K::Bottom) => text::BoxAlign::Bottom,
					_ => text::BoxAlign::Baseline,
				};
				self.items.push(text::InlineItem::Box {
					width: 0.0,
					height: 0.0,
					baseline: 0.0,
					align,
					span,
				});
				self.spans.push(c);
			},
		}
	}

	/// Shapes a lone text span in a width-independent, one-line paragraph.
	/// Only identical intrinsic sizes, baselines and fragment geometry let
	/// both this box's layout cache and all ancestor layout caches stand.
	pub(super) fn replace_text(
		&mut self,
		fonts: &mut text::FontSystem,
		old: &InlineLayout,
		node: NodeId,
		value: &str,
	) -> Option<Rc<text::Paragraph>> {
		let para = &self.para;
		if !self.built
			|| self.excluded
			|| para.writing_mode.is_vertical()
			|| self.spans != [self.holder, node]
			|| old.paragraph.lines.len() != 1
			|| para.white_space != text::WhiteSpace::NoWrap
			|| para.align != text::Align::Left
			|| para.ellipsis
			|| para.line_clamp.is_some()
			|| para.fit.is_some()
		{
			return None;
		}
		value.clone_into(label_text(&mut self.items)?);
		let shaped = text::shape(fonts, &self.items, para);
		let paragraph = Rc::new(text::layout_shaped(fonts, &shaped, &self.items, None, para));
		self.shaped = Some(shaped);
		self.results.clear();
		self.results.push((None, Rc::clone(&paragraph)));
		let before = &old.paragraph;
		if before.min_content != paragraph.min_content
			|| before.max_content != paragraph.max_content
			|| !same_line_geometry(before, &paragraph)
			|| !old
				.segments
				.iter()
				.copied()
				.eq(line_segments(&paragraph, 0))
		{
			return None;
		}
		self.paragraph = Some(Rc::clone(&paragraph));
		Some(paragraph)
	}

	/// Index into `results` of the paragraph laid out at width `limit`,
	/// laying it out on a cache miss. A paragraph laid out at another width
	/// answers when that is the same paragraph ([`Self::same_at`]): a label
	/// measured unbounded, then placed in a box it fits.
	fn paragraph_at(&mut self, fonts: &mut text::FontSystem, limit: Option<f32>) -> usize {
		let key = limit.map(f32::to_bits);
		if let Some(i) = self
			.results
			.iter()
			.position(|(k, p)| *k == key || self.same_at(limit, k.map(f32::from_bits), p))
		{
			return i;
		}
		let shaped = self
			.shaped
			.get_or_insert_with(|| text::shape(fonts, &self.items, &self.para));
		// A box resized keeps the lines of most of its paragraphs: the
		// definite width's layout stands where they break as they did.
		let previous = self.results.iter().rev().find(|&&(k, _)| !intrinsic(k));
		let paragraph = match previous {
			Some((_, previous)) => {
				text::relayout_shaped(fonts, shaped, &self.items, limit, &self.para, previous)
					.map_or_else(|| Rc::clone(previous), Rc::new)
			},
			None => Rc::new(text::layout_shaped(fonts, shaped, &self.items, limit, &self.para)),
		};
		// The intrinsic layouts (max- and min-content) answer every pass that
		// measures the box; a definite width's goes stale with the next one,
		// as a box is resized: keep the newest of those alone.
		if !intrinsic(key) {
			self.results.retain(|(k, _)| intrinsic(*k));
		}
		if self.results.len() >= MAX_RESULTS {
			self.results.remove(0);
		}
		self.results.push((key, paragraph));
		self.results.len() - 1
	}

	/// Whether laying the content out at width `limit` gives `paragraph`,
	/// laid out at width `other`. The text layout reads the width to break
	/// lines, balance them, cut them (ellipsis, `line-clamp`), fit their text
	/// and align them: left-aligned lines that are not balanced, clamped or
	/// fitted are the same wherever no line wraps (both widths hold the
	/// max-content width) and, for text that never wraps and is not cut, at
	/// any width.
	fn same_at(&self, limit: Option<f32>, other: Option<f32>, paragraph: &text::Paragraph) -> bool {
		let para = &self.para;
		if para.align != text::Align::Left
			|| para.wrap != text::Wrap::Normal
			|| para.fit.is_some()
			|| para.line_clamp.is_some()
		{
			return false;
		}
		let wraps = matches!(para.white_space, text::WhiteSpace::Normal | text::WhiteSpace::PreWrap);
		let unwrapped = |width: Option<f32>| width.is_none_or(|w| w >= paragraph.max_content);
		(unwrapped(limit) && unwrapped(other)) || !(wraps || para.ellipsis)
	}

	/// Appends the start or end edge spacer of inline element `node`; the text
	/// layout glues it to the adjacent content for line breaking.
	fn push_spacer(&mut self, width: f32, start: bool, node: NodeId) {
		let span = self.spans.len() as u32;
		self
			.items
			.push(text::InlineItem::Edge { width, start, span });
		self.spans.push(node);
	}
}

/// A label's only text span, with or without a separate root strut.
const fn label_text(items: &mut [text::InlineItem]) -> Option<&mut String> {
	match items {
		[text::InlineItem::Text { span: 1, text, .. }]
		| [text::InlineItem::Text { span: 0, .. }, text::InlineItem::Text { span: 1, text, .. }] => {
			Some(text)
		},
		_ => None,
	}
}

/// Whether `a` and `b` shape to the same content but for the sizes of their
/// atomic boxes and floats, which shaped content takes without shaping again
/// ([`text::Shaped::resize_boxes`]).
fn same_but_boxes(a: &[text::InlineItem], b: &[text::InlineItem]) -> bool {
	a.len() == b.len()
		&& a.iter().zip(b).all(|pair| match pair {
			(
				text::InlineItem::Box { align, span, .. },
				text::InlineItem::Box { align: other_align, span: other_span, .. },
			) => align == other_align && span == other_span,
			(
				text::InlineItem::Float { span, .. },
				text::InlineItem::Float { span: other_span, .. },
			) => span == other_span,
			(old, new) => old == new,
		})
}

/// Whether `overflow-x` clips (so `text-overflow` applies).
fn clips(cs: &ComputedStyle) -> bool {
	matches!(cs.keyword(P::OverflowX), Some(K::Hidden | K::Clip | K::Scroll | K::Auto))
}

impl Tree<'_> {
	/// The width box `node` of an IFC resolves percentages against, in lines
	/// `limit` wide of a containing block `cb` wide (`None` while measuring
	/// intrinsic sizes). Replaced boxes and fields take the lines' width, so
	/// a percentage `width` or `max-width` lets them shrink to nothing in
	/// min-content lines (CSS Sizing 3 §5.2.2); any other box leaves such a
	/// percentage out of its contribution (§5.2.1): a `max-width: 100%`
	/// inline-block adds its own min-content width, as wide as its longest
	/// word.
	fn basis(&self, node: NodeId, limit: Option<f32>, cb: Option<f32>) -> Option<f32> {
		match self.doc.nodes[node].layout.data.kind {
			Kind::Leaf | Kind::Input => limit,
			_ => cb,
		}
	}

	/// Sizes atomic inline box `node` for line width `limit`, its percentages
	/// resolving against `basis` ([`Self::basis`]): margin-box size,
	/// baseline from the margin-box top (shifted by a `vertical-align` length;
	/// the margin-box bottom for line-relative `top`/`bottom`, which the text
	/// layout places by edges), border-box size and margins.
	fn atomic_box(
		&mut self,
		node: NodeId,
		limit: Option<f32>,
		basis: Option<f32>,
	) -> (gfx::Size, f32, gfx::Size, gfx::Insets) {
		let cs = computed(self.doc, node);
		let m = edges(&cs, MARGIN, basis.unwrap_or(0.0));
		let parent = Size { width: basis, height: None };
		let width = self.fit_width(node, limit, basis, m);
		let out = self.size_of(node, Some(width), AvailableSpace::Definite(width), parent);
		let height = out.size.height;
		let align = cs.keyword(P::VerticalAlign);
		let inner_baseline = if align == Some(K::Middle) {
			let parent = self.doc.nodes[node].parent.unwrap_or(node);
			let metrics = self
				.doc
				.fonts
				.metrics(&style::text_style(&self.doc.nodes[parent].style.computed));
			height * 0.5 + metrics.x_height * 0.5
		} else if matches!(align, Some(K::Top | K::Bottom)) {
			// Line-relative: the text layout places the box by its edges.
			height + m.bottom
		} else {
			// Size-only passes carry no baselines (flex layout returns early), so
			// lay the box out at its final size; placement reuses this from the
			// cache.
			let full = self.layout_child(
				tid(node),
				request(
					RunMode::PerformLayout,
					Size { width: Some(width), height: Some(height) },
					parent,
					Size {
						width:  AvailableSpace::Definite(width),
						height: AvailableSpace::Definite(height),
					},
				),
				Bfc::Own,
			);
			self
				.atomic_baseline(node, &cs, full.baselines.first, height, basis.unwrap_or(0.0))
				.unwrap_or(height + m.bottom)
		};
		// `vertical-align: <length>` raises the box that far above the parent
		// baseline (CSS 2.1 §10.8.1), so the parent baseline meets the box that
		// far below its own; percentages refer to the box's line-height.
		let raise = cs
			.length(P::VerticalAlign)
			.map_or_default(|l| l.resolve(&cs.length_context(self.line_height(node))));
		(
			gfx::Size::new(width + m.horizontal(), height + m.vertical()),
			m.top + inner_baseline + raise,
			gfx::Size::new(width, height),
			m,
		)
	}
}

impl Tree<'_> {
	/// The border-box width of atomic inline or floated box `node` with
	/// margins `m` (top, right, bottom, left) in a line `limit` wide, its
	/// percentages resolving against `basis`: shrink-to-fit (CSS 2.1
	/// §10.3.9, §10.3.5), its max-content width when the line is unbounded.
	fn fit_width(
		&mut self,
		node: NodeId,
		limit: Option<f32>,
		basis: Option<f32>,
		m: gfx::Insets,
	) -> f32 {
		let available = limit.map(|w| (w - m.horizontal()).max(0.0));
		self.shrink_to_fit(node, available, Size { width: basis, height: None })
	}

	/// Sizes float `node` among the inline content of a line `limit` wide,
	/// its percentages resolving against `basis` ([`Self::basis`]): its
	/// border-box size and margins (top, right, bottom, left).
	fn float_box(
		&mut self,
		node: NodeId,
		limit: Option<f32>,
		basis: Option<f32>,
	) -> (gfx::Size, gfx::Insets) {
		let cs = computed(self.doc, node);
		let m = edges(&cs, MARGIN, basis.unwrap_or(0.0));
		let width = self.fit_width(node, limit, basis, m);
		let parent = Size { width: basis, height: None };
		let out = self.size_of(node, Some(width), AvailableSpace::Definite(width), parent);
		(gfx::Size::new(width, out.size.height), m)
	}

	/// Sizes an atomic box against the height of a vertical line.
	fn vertical_inline_size(
		&mut self,
		node: NodeId,
		limit: Option<f32>,
		basis: Option<f32>,
		block_basis: Option<f32>,
	) -> (gfx::Size, gfx::Insets) {
		let cs = computed(self.doc, node);
		let m = edges(&cs, MARGIN, basis.unwrap_or_default());
		let available = Size {
			width:  AvailableSpace::MaxContent,
			height: limit.map_or(AvailableSpace::MaxContent, |room| {
				AvailableSpace::Definite((room - m.vertical()).max(0.0))
			}),
		};
		let parent = Size { width: block_basis, height: basis };
		let out = self.layout_child(
			tid(node),
			LayoutInput {
				percentage_axis: AbsoluteAxis::Vertical,
				..request(RunMode::ComputeSize, Size::NONE, parent, available)
			},
			Bfc::Own,
		);
		(gfx::Size::new(out.size.width, out.size.height), m)
	}

	fn vertical_atomic_box(
		&mut self,
		node: NodeId,
		limit: Option<f32>,
		basis: Option<f32>,
		block_basis: Option<f32>,
		mode: text::WritingMode,
	) -> (gfx::Size, f32, gfx::Size, gfx::Insets) {
		let (size, margin) = self.vertical_inline_size(node, limit, basis, block_basis);
		let cs = computed(self.doc, node);
		let m = logical_edges(mode, margin);
		let align = cs.keyword(P::VerticalAlign);
		let baseline = if !matches!(align, Some(K::Middle | K::Top | K::Bottom))
			&& style::text_writing_mode(&cs) == mode
		{
			let size = Size { width: size.w, height: size.h };
			let out = self.layout_child(
				tid(node),
				LayoutInput {
					percentage_axis: AbsoluteAxis::Vertical,
					..request(
						RunMode::PerformLayout,
						size.map(Some),
						Size { width: block_basis, height: basis },
						size.map(AvailableSpace::Definite),
					)
				},
				Bfc::Own,
			);
			out.baselines.last
		} else {
			None
		};
		let raise = cs
			.length(P::VerticalAlign)
			.map_or_default(|length| length.resolve(&cs.length_context(self.line_height(node))));
		let outer = gfx::Size::new(size.h + m.horizontal(), size.w + m.vertical());
		(outer, m.top + baseline.unwrap_or(size.w * 0.5) + raise, size, margin)
	}

	/// Lays out box `node` of an IFC (an atomic inline box or a float) at
	/// border-box `size` with margins `m`, its percentages resolving against
	/// `basis` ([`Self::basis`]), its margin box's top-left corner at `at`
	/// from the content origin.
	fn place_in_ifc(
		&mut self,
		node: NodeId,
		size: gfx::Size,
		m: gfx::Insets,
		at: Point<f32>,
		parent: Size<Option<f32>>,
		percentage_axis: AbsoluteAxis,
	) {
		let (w, h) = (size.w, size.h);
		let input = LayoutInput {
			percentage_axis,
			..request(RunMode::PerformLayout, Size { width: Some(w), height: Some(h) }, parent, Size {
				width:  AvailableSpace::Definite(w),
				height: AvailableSpace::Definite(h),
			})
		};
		let out = self.layout_child(tid(node), input, Bfc::Own);
		let cs = computed(self.doc, node);
		let basis = input.percentage_basis().unwrap_or_default();
		let b = edges(&cs, BORDER, basis);
		let pd = edges(&cs, PADDING, basis);
		let data = &mut self.doc.nodes[node].layout.data;
		data.placed = true;
		data.unrounded = Layout {
			location:            Point { x: at.x + m.left, y: at.y + m.top },
			size:                Size { width: w, height: h },
			scrollable_overflow: out.scrollable_overflow,
			border:              Rect {
				top:    b.top,
				right:  b.right,
				bottom: b.bottom,
				left:   b.left,
			},
			padding:             Rect {
				top:    pd.top,
				right:  pd.right,
				bottom: pd.bottom,
				left:   pd.left,
			},
			margin:              Rect {
				top:    m.top,
				right:  m.right,
				bottom: m.bottom,
				left:   m.left,
			},
		};
		self.wrote(tid(node));
	}

	/// Baseline of laid-out atomic inline box `node` from its border-box top
	/// (`None` = bottom margin edge): inline-flex/grid use their first baseline
	/// (Flexbox §8.5, Grid §9.3); inline-block the baseline of its last line box
	/// unless `overflow` is not `visible` (CSS 2.1 §10.8.1); inputs their text
	/// baseline, textareas (scroll containers) none.
	fn atomic_baseline(
		&self,
		node: NodeId,
		cs: &ComputedStyle,
		first: Option<f32>,
		height: f32,
		basis: f32,
	) -> Option<f32> {
		if style::text_writing_mode(cs).is_vertical() {
			return None;
		}
		let data = &self.doc.nodes[node].layout.data;
		match data.kind {
			Kind::Flex | Kind::Grid | Kind::Table => first,
			Kind::Block => {
				let visible = cs.is(P::OverflowX, K::Visible) && cs.is(P::OverflowY, K::Visible);
				if visible {
					self.last_baseline(node)
				} else {
					None
				}
			},
			Kind::Input if self.doc.nodes[node].tag() == Some(Tag::Textarea) => None,
			Kind::Input => {
				let field = data.engine.input.as_ref()?;
				let b = edges(cs, BORDER, basis);
				let p = edges(cs, PADDING, basis);
				let content = height - b.vertical() - p.vertical();
				let top = b.top + p.top + ((content - field.line) * 0.5).max(0.0);
				field.paragraph.lines.first().map(|l| top + l.baseline)
			},
			_ => None,
		}
	}

	/// Baseline of the last in-flow line box inside block container `n`, from
	/// its border-box top.
	fn last_baseline(&self, n: NodeId) -> Option<f32> {
		for &c in self.doc.nodes[n].layout.data.children.iter().rev() {
			match decode(c) {
				Ref::Anon(k) => {
					let a = &self.doc.layout.anon[k];
					if let Some(line) = a.paragraph.as_ref().and_then(|p| p.lines.last()) {
						return Some(a.layout.location.y + line.baseline);
					}
				},
				Ref::Node(c) => {
					let d = &self.doc.nodes[c].layout.data;
					if d.absolute
						|| d.kind == Kind::Hidden
						|| is_float(d)
						|| style::text_writing_mode(&self.doc.nodes[c].style.computed).is_vertical()
					{
						continue;
					}
					let own = match d.kind {
						Kind::Block | Kind::Flex | Kind::Grid => self.last_baseline(c),
						_ => None,
					};
					if let Some(b) = own {
						return Some(d.unrounded.location.y + b);
					}
				},
			}
		}
		None
	}
}

/// The floats an inline formatting context is laid out around, as the text
/// layout asks for them ([`text::Exclusions`]): its block formatting
/// context's floats seen from the anonymous box, whose content origin the
/// paragraph's is, and the floats among its content.
struct Around<'f, 'a> {
	/// The block formatting context's floats.
	floats: &'f mut Floats<'a>,
	/// The paragraph's inline size.
	width:  f32,
	/// Writing axes for the float boxes.
	mode:   text::WritingMode,
	/// The floats among the content.
	boxes:  &'f [FloatBox],
	/// Each float placed: its index in `boxes` and margin box's top-left.
	placed: Vec<(usize, Point<f32>)>,
}

impl text::Exclusions for Around<'_, '_> {
	fn band(&mut self, y: f32, height: f32) -> (f32, f32) {
		let (left, right) = self.floats.band(y, height, 0.0, self.width);
		(left, (right - left).max(0.0))
	}

	fn below(&mut self, y: f32, height: f32) -> Option<f32> {
		self.floats.next_edge(y, height)
	}

	fn place(&mut self, span: u32, y: f32, room: Option<f32>) -> bool {
		let Some(index) = self.boxes.iter().position(|f| f.span == span) else {
			return true;
		};
		let float = &self.boxes[index];
		let size = float.outer(self.mode);
		if room.is_some_and(|room| size.width > room + 1.0 / 128.0) {
			return false;
		}
		let at = self
			.floats
			.place(float.side, size, y, 0.0, self.width, float.clear);
		self.placed.push((index, at));
		true
	}
}

/// Measures (and on full layout, places) anonymous box `k` (out of line:
/// see `Tree::leaf`). In its parent's block formatting context (`bfc`) its
/// lines go beside the context's floats and the floats among its content
/// are placed in it; as a formatting context of its own (an anonymous flex
/// or grid item) it contains them.
#[inline(never)]
pub(super) fn measure(
	tree: &mut Tree<'_>,
	k: AnonKey,
	inputs: LayoutInput,
	bfc: Bfc<'_>,
) -> LayoutOutput {
	let mode = style::text_writing_mode(
		&tree.doc.nodes[tree.doc.layout.anon[k].holder]
			.style
			.computed,
	);
	let inline_axis = if mode.is_vertical() {
		RequestedAxis::Vertical
	} else {
		RequestedAxis::Horizontal
	};
	let width_only = inputs.run_mode == RunMode::ComputeSize
		&& inputs.axis == inline_axis
		&& matches!(bfc, Bfc::Own);
	let known = axes(mode, inputs.known_dimensions);
	let available = axes(mode, inputs.available_space);
	if width_only && let Some(width) = known.width {
		return LayoutOutput::from_outer_size(axes(mode, Size { width, height: 0.0 }));
	}
	{
		let doc = &mut *tree.doc;
		if !doc.layout.anon[k].built {
			let direction = if mode.is_vertical() {
				style::direction(doc, doc.layout.anon[k].holder)
			} else {
				text::Direction::Ltr
			};
			doc.layout.anon[k].build(&doc.nodes, &mut doc.fonts, direction);
		}
	}
	let a = &mut tree.doc.layout.anon[k];
	let beside = matches!(&bfc, Bfc::Parent(floats) if floats.reaches_below(0.0));
	a.demand = match (&a.demand, known.width) {
		(WidthDemand::Unseen, Some(w)) if !beside => WidthDemand::Fixed(w),
		(WidthDemand::Fixed(w), Some(at)) if !beside && at == *w => WidthDemand::Fixed(at),
		_ => WidthDemand::Variable,
	};
	let limit = known.width.or(match available.width {
		AvailableSpace::Definite(w) => Some(w),
		AvailableSpace::MinContent => Some(0.0),
		AvailableSpace::MaxContent => None,
	});
	// The containing block's width: min-content lines are zero wide, but
	// that is no width the boxes on them can resolve percentages against.
	let cb = if known.width.is_none() && available.width == AvailableSpace::MinContent {
		None
	} else {
		limit
	};
	let cb = if mode.is_vertical() {
		inputs.percentage_basis().or(cb)
	} else {
		cb
	};
	let mut changed = false;
	for i in 0..tree.doc.layout.anon[k].atomics.len() {
		let atomic = tree.doc.layout.anon[k].atomics[i];
		let basis = tree.basis(atomic.node, limit, cb);
		let (outer, baseline, size, margin) = if mode.is_vertical() {
			tree.vertical_atomic_box(atomic.node, limit, basis, inputs.parent_size.width, mode)
		} else {
			tree.atomic_box(atomic.node, limit, basis)
		};
		let a = &mut tree.doc.layout.anon[k];
		if let text::InlineItem::Box { width, height, baseline: b, .. } = &mut a.items[atomic.item]
			&& (*width != outer.w || *height != outer.h || *b != baseline)
		{
			*width = outer.w;
			*height = outer.h;
			*b = baseline;
			changed = true;
		}
		a.atomics[i].size = size;
		a.atomics[i].margin = margin;
	}
	for i in 0..tree.doc.layout.anon[k].floats.len() {
		let float = tree.doc.layout.anon[k].floats[i];
		let basis = tree.basis(float.node, limit, cb);
		let (size, margin) = if mode.is_vertical() {
			tree.vertical_inline_size(float.node, limit, basis, inputs.parent_size.width)
		} else {
			tree.float_box(float.node, limit, basis)
		};
		let a = &mut tree.doc.layout.anon[k];
		a.floats[i].size = size;
		a.floats[i].margin = margin;
		let outer = a.floats[i].outer(mode).width;
		if let text::InlineItem::Float { width, .. } = &mut a.items[float.item]
			&& *width != outer
		{
			*width = outer;
			changed = true;
		}
	}
	let doc = &mut *tree.doc;
	let a = &mut doc.layout.anon[k];
	if changed {
		// The boxes' sizes are part of the shaped content (updated in place,
		// the text stays shaped) and of every paragraph laid out from it.
		if let Some(shaped) = &mut a.shaped {
			shaped.resize_boxes(&a.items);
		}
		a.results.clear();
	}
	let width_for = |(min, max): (f32, f32)| match available.width {
		AvailableSpace::Definite(w) => max.min(min.max(w)),
		AvailableSpace::MinContent => min,
		AvailableSpace::MaxContent => max,
	};
	// A width probe in its own formatting context places no floats or lines.
	if width_only {
		let shaped = a
			.shaped
			.get_or_insert_with(|| text::shape(&mut doc.fonts, &a.items, &a.para));
		let width = width_for(shaped.intrinsic_widths());
		return LayoutOutput::from_outer_size(axes(mode, Size { width, height: 0.0 }));
	}
	let mut index = a.paragraph_at(&mut doc.fonts, limit);
	let p = &a.results[index].1;
	let width = known
		.width
		.unwrap_or_else(|| width_for((p.min_content, p.max_content)));
	// A shrink-to-fit box (e.g. an anonymous grid item under `justify-items:
	// center`) lays its lines out in its own width, so `text-align` offsets
	// are relative to the box rather than to the available space.
	if known.width.is_none() && matches!(available.width, AvailableSpace::Definite(w) if w != width)
	{
		index = a.paragraph_at(&mut doc.fonts, Some(width));
	}
	// Content holding floats, or beside its formatting context's floats, is
	// laid out around them, for this context alone (no cached paragraph).
	let own = matches!(bfc, Bfc::Own);
	let rtl = a.results[index].1.is_rtl();
	let around = if a.floats.is_empty() && !beside {
		None
	} else {
		let mut context = FloatContext::new();
		let mut floats = match bfc {
			Bfc::Parent(floats) if rtl => floats.reverse_inline(width),
			Bfc::Parent(floats) => floats,
			Bfc::Own => context.view(),
		};
		let shaped = a
			.shaped
			.get_or_insert_with(|| text::shape(&mut doc.fonts, &a.items, &a.para));
		let mut exclusions =
			Around { floats: &mut floats, width, mode, boxes: &a.floats, placed: Vec::new() };
		let paragraph =
			text::layout_around(&mut doc.fonts, shaped, &a.items, width, &a.para, &mut exclusions);
		let placed = exclusions.placed;
		// A formatting context root contains its floats (CSS 2.1 §10.6.7).
		let bottom = if own { floats.bottom() } else { None };
		Some((paragraph, placed, bottom))
	};
	let p = around
		.as_ref()
		.map_or(a.results[index].1.as_ref(), |(paragraph, ..)| paragraph);
	let mut overflow = Rect { left: 0.0, right: p.width, top: 0.0, bottom: p.height };
	let floats_bottom = if let Some((_, placed, bottom)) = &around {
		for &(i, at) in placed {
			let f = &a.floats[i];
			let m = logical_edges(mode, f.margin);
			let size = axes(mode, Size { width: f.size.w, height: f.size.h });
			overflow.right = overflow.right.max(at.x + m.left + size.width);
			overflow.bottom = overflow.bottom.max(at.y + m.top + size.height);
		}
		bottom.unwrap_or(0.0)
	} else {
		0.0
	};
	let height = known.height.unwrap_or_else(|| p.height.max(floats_bottom));
	let overflow =
		mode.physical_rect(gfx::Rect::new(0.0, 0.0, overflow.right, overflow.bottom), height);
	let output = LayoutOutput {
		margins_can_collapse_through: p.lines.is_empty() && height == 0.0,
		..LayoutOutput::from_sizes_and_baselines(
			axes(mode, Size { width, height }),
			Rect {
				left:   overflow.x,
				right:  overflow.right(),
				top:    overflow.y,
				bottom: overflow.bottom(),
			},
			Baselines {
				first: p.lines.first().map(|l| l.baseline),
				last:  p.lines.last().map(|l| l.baseline),
			},
		)
	};
	if inputs.run_mode == RunMode::PerformLayout {
		a.excluded = around.is_some();
		let (mut paragraph, floated) = match around {
			Some((paragraph, placed, _)) => (Rc::new(paragraph), placed),
			None => (Rc::clone(&a.results[index].1), Vec::new()),
		};
		if mode == text::WritingMode::VerticalRl
			&& (height != paragraph.height || paragraph.lines.is_empty())
		{
			Rc::make_mut(&mut paragraph).set_block_size(height);
		}
		let paragraph = a.paragraph.insert(paragraph);
		let at_physical = |x, y, size: gfx::Size, margin: gfx::Insets| {
			let outer = axes(mode, Size {
				width:  size.w + margin.horizontal(),
				height: size.h + margin.vertical(),
			});
			let rect = mode.physical_rect(gfx::Rect::new(x, y, outer.width, outer.height), height);
			Point { x: rect.x, y: rect.y }
		};
		// The boxes on the lines, each where its line put it, and the floats
		// where they went. They are laid out once the paragraph is let go of:
		// their layout takes the tree.
		let mut placements: Vec<Placed> = Vec::new();
		for atomic in &a.atomics {
			doc.nodes[atomic.node].layout.data.placed = false;
		}
		for float in &a.floats {
			doc.nodes[float.node].layout.data.placed = false;
		}
		if !a.atomics.is_empty() {
			for line in &paragraph.lines {
				for placed in &line.boxes {
					let node = a.spans[placed.span as usize];
					if let Some(atomic) = a.atomics.iter().find(|at| at.node == node) {
						placements.push(Placed {
							node,
							size: atomic.size,
							margin: atomic.margin,
							at: at_physical(placed.x, placed.y, atomic.size, atomic.margin),
						});
					}
				}
			}
		}
		for (i, at) in floated {
			let float = &a.floats[i];
			let at = at_physical(at.x, at.y, float.size, float.margin);
			placements.push(Placed { node: float.node, size: float.size, margin: float.margin, at });
		}
		for p in placements {
			let basis = tree.basis(p.node, limit, cb);
			let (parent, axis) = if mode.is_vertical() {
				(Size { width: inputs.parent_size.width, height: basis }, AbsoluteAxis::Vertical)
			} else {
				(Size { width: basis, height: None }, AbsoluteAxis::Horizontal)
			};
			tree.place_in_ifc(p.node, p.size, p.margin, p.at, parent, axis);
		}
	}
	output
}

/// [`Placement::element`] of a node that is no inline element.
const NO_ELEMENT: u32 = u32::MAX;

/// [`Placement::lines`] before any line is found (empty, and the identity
/// of uniting ranges).
const NO_LINES: Range<u32> = Range { start: u32::MAX, end: 0 };

/// Where the fragments of one node of an inline formatting context are: an
/// inline element, or a node producing spans of its own (a text node, an
/// atomic box, the holder's strut).
#[derive(Clone, Debug)]
pub(super) struct Placement {
	/// The node.
	pub(super) node: NodeId,
	/// Spans it covers (an element's descendants' too).
	spans:           Range<u32>,
	/// Lines holding stops of those spans (empty when none does).
	lines:           Range<u32>,
	/// Index of its [`InlineElement`], or [`NO_ELEMENT`].
	element:         u32,
}

/// The union of a run of consecutive caret stops of one span on one line:
/// what [`span_rects`] unites per node and line, without visiting every
/// stop again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Segment {
	/// The span.
	span:            u32,
	/// Its box relative to the content origin, in inline/block coordinates.
	pub(super) rect: gfx::Rect,
}

impl InlineLayout {
	/// Publishes a new paragraph over the same spans and inline elements.
	/// Changed glyphs alone don't move boxes, but can move individual stops.
	pub(super) fn reflow(&mut self, paragraph: Rc<text::Paragraph>, origin: gfx::Vec2) -> bool {
		let same = self.origin == origin
			&& same_line_geometry(&self.paragraph, &paragraph)
			&& self
				.lines
				.array_windows()
				.enumerate()
				.all(|(line, &[start, end])| {
					self.segments[start as usize..end as usize]
						.iter()
						.copied()
						.eq(line_segments(&paragraph, line))
				});
		self.paragraph = paragraph;
		self.origin = origin;
		self.stop_bounds.set(None);
		if !same {
			index_fragments(self);
		}
		!same
	}
}

/// The geometry of each run of one span on `line`, ignoring its individual
/// glyph and caret positions.
fn line_segments(paragraph: &text::Paragraph, line: usize) -> impl Iterator<Item = Segment> + '_ {
	paragraph
		.logical_span_boxes(line)
		.map(|(span, rect)| Segment { span, rect })
}

/// A segment index as stored.
fn index(i: usize) -> u32 {
	u32::try_from(i).expect("segment count fits u32")
}

/// Rebuilds the fragment index in its existing buffers. Until sorted, the
/// first placements double as the span → line table for inline elements.
pub(super) fn index_fragments(ifc: &mut InlineLayout) {
	let InlineLayout { paragraph, spans, elements, segments, lines, placements: out, .. } = ifc;
	out.clear();
	for (i, &node) in spans.iter().enumerate() {
		let i = i as u32;
		out.push(Placement { node, spans: i..i + 1, lines: NO_LINES, element: NO_ELEMENT });
	}
	segments.clear();
	lines.clear();
	for line in 0..paragraph.lines.len() {
		lines.push(index(segments.len()));
		for segment in line_segments(paragraph, line) {
			if let Some(p) = out.get_mut(segment.span as usize) {
				p.lines.start = p.lines.start.min(index(line));
				p.lines.end = index(line + 1);
			}
			segments.push(segment);
		}
	}
	lines.push(index(segments.len()));
	let unite = |a: &Range<u32>, b: &Range<u32>| a.start.min(b.start)..a.end.max(b.end);
	for (i, e) in elements.iter().enumerate() {
		let lines = out[..spans.len()]
			.get(e.spans.start as usize..e.spans.end as usize)
			.unwrap_or_default()
			.iter()
			.fold(NO_LINES, |a, b| unite(&a, &b.lines));
		out.push(Placement { node: e.node, spans: e.spans.clone(), lines, element: i as u32 });
	}
	// An element's entry goes before the spans of its own edges, and wins.
	out.sort_by_key(|p| (p.node, p.element == NO_ELEMENT));
	out.dedup_by(|p, kept| {
		if p.node != kept.node {
			return false;
		}
		if kept.element == NO_ELEMENT {
			kept.spans = unite(&kept.spans, &p.spans);
			kept.lines = unite(&kept.lines, &p.lines);
		}
		true
	});
}

/// Implements [`InlineLayout::span_rects`].
pub(super) fn span_rects(ifc: &InlineLayout, node: NodeId) -> Fragments<'_> {
	let place = ifc
		.placements
		.binary_search_by_key(&node, |p| p.node)
		.ok()
		.map(|i| &ifc.placements[i]);
	Fragments { ifc, line: place.map_or_default(|p| p.lines.start), place }
}

/// The per-line fragments of one node of an inline formatting context
/// ([`InlineLayout::span_rects`]).
#[derive(Clone, Debug)]
pub struct Fragments<'a> {
	ifc:   &'a InlineLayout,
	place: Option<&'a Placement>,
	/// The next line to look at.
	line:  u32,
}

impl Iterator for Fragments<'_> {
	type Item = gfx::Rect;

	fn next(&mut self) -> Option<Self::Item> {
		let place = self.place?;
		let ifc = self.ifc;
		let element = ifc.elements.get(place.element as usize);
		while self.line < place.lines.end {
			let line = self.line;
			self.line += 1;
			let mut bounds: Option<gfx::Rect> = None;
			let range = ifc.lines[line as usize] as usize..ifc.lines[line as usize + 1] as usize;
			for s in &ifc.segments[range] {
				// A node that is no element covers the spans it produced; an
				// element every span in its range.
				if !place.spans.contains(&s.span)
					|| (element.is_none() && ifc.spans.get(s.span as usize) != Some(&place.node))
				{
					continue;
				}
				bounds = Some(bounds.map_or(s.rect, |b| b.union(&s.rect)));
			}
			let Some(mut r) = bounds else {
				continue;
			};
			let Some(e) = element else {
				return Some(ifc.paragraph.physical_rect(r) + ifc.origin);
			};
			// The first and last lines hold the edges (`lines` spans exactly
			// the lines with stops).
			if line == place.lines.start && e.start_spacer {
				r.x += e.margin.x;
				r.w -= e.margin.x;
			}
			if line + 1 == place.lines.end && e.end_spacer {
				r.w -= e.margin.y;
			}
			let rect = gfx::Rect::new(r.x, r.y - e.top, r.w.max(0.0), r.h + e.top + e.bottom);
			return Some(ifc.paragraph.physical_rect(rect) + ifc.origin);
		}
		None
	}
}

#[cfg(test)]
mod tests {
	use super::same_but_boxes;
	use crate::text::{BoxAlign, InlineItem, TextStyle};

	/// A text item of span `span` in the default style.
	fn text(text: &str, span: u32) -> InlineItem {
		InlineItem::Text { text: text.to_owned(), style: TextStyle::default(), span }
	}

	/// A `width` px wide atomic box of span `span`.
	fn boxed(width: f32, align: BoxAlign, span: u32) -> InlineItem {
		InlineItem::Box { width, height: 10.0, baseline: 8.0, align, span }
	}

	#[test]
	fn shaped_text_stands_for_the_same_items_whatever_their_box_sizes() {
		let shaped = [text("one ", 1), boxed(24.0, BoxAlign::Baseline, 2), text("two", 3)];
		// Built again, a box is unsized until the next measure.
		let rebuilt = [text("one ", 1), boxed(0.0, BoxAlign::Baseline, 2), text("two", 3)];
		assert!(same_but_boxes(&shaped, &rebuilt));

		let differs = |index: usize, item: InlineItem| {
			let mut other = rebuilt.clone();
			other[index] = item;
			!same_but_boxes(&shaped, &other)
		};
		assert!(differs(2, text("two!", 3)), "another text");
		assert!(differs(2, text("two", 4)), "another span");
		let mut bold = text("two", 3);
		if let InlineItem::Text { style, .. } = &mut bold {
			style.weight = 700.0;
		}
		assert!(differs(2, bold), "another style");
		assert!(differs(1, boxed(24.0, BoxAlign::Top, 2)), "a box placed another way");
		assert!(differs(1, text("", 2)), "text where a box was");
		assert!(!same_but_boxes(&shaped, &rebuilt[..2]), "an item less");
	}
}
