//! The layout tree over the document arena: per-node state, box
//! classification, dirty processing, algorithm dispatch, out-of-flow boxes,
//! replaced/input leaves, markers and writing [`NodeLayout`] output.
//!
//! Published text uses either the block's own inline context or anonymous
//! paragraphs, never both. Reused paragraphs must still name the current DOM
//! spans; identical glyphs alone do not establish node identity.

use std::{cell::Cell, collections::BinaryHeap, rc::Rc};

use slotmap::{Key, KeyData};
use smallvec::SmallVec;
use stencil_layout::{
	self as engine, AbsoluteAxis, AlignItems, AvailableSpace, Bfc, BoxKind, BoxSizing, Cache,
	CollapsibleMarginSet, Dimension, Display, Float, Layout, LayoutInput, LayoutOutput, LayoutTree,
	LengthAuto, Line, MarkerLine, Overflow, Point, Rect, RequestedAxis, ResolveOrZero, RunMode,
	Size, SizingMode, Style, leaf,
};

use super::{
	AnonBox, AnonKey, InlineLayout, MarkerSymbol, SymbolShape, computed,
	convert::{self, BORDER, BoxFlags, MARGIN, PADDING, edges},
	inline, table,
};
use crate::{
	Atom, ComputedStyle, Dirty, Document, NodeId, NodeKind, Tag,
	css::{Calc, Keyword as K, Length, Property as P, PseudoElement, Value},
	gfx,
	lazy::{Lazy, vacant},
	style, text,
};

/// What kind of box a node generates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Kind {
	/// `display: none` (or not yet styled).
	#[default]
	Hidden,
	/// Block container (block, list-item, flow-root, inline-block, table cell).
	Block,
	/// Flex container.
	Flex,
	/// Grid container.
	Grid,
	/// Table wrapper (own table algorithm).
	Table,
	/// Table row group.
	Group,
	/// Table row.
	Row,
	/// Replaced or custom-painted leaf (`svg`, `img`).
	Leaf,
	/// Text field (`input`, `textarea`).
	Input,
	/// Inline element (no box of its own).
	Inline,
	/// Text node.
	Text,
	/// `display: contents`.
	Contents,
	/// Outside `::marker`.
	Marker,
	/// An element whose contents `content-visibility` skips: a leaf sized by
	/// `contain-intrinsic-size` or its remembered size.
	Skipped,
}

/// Inline text is laid out by its holder. It needs classification and
/// visibility, but no converted styles, child lists or engine caches.
/// A node never laid out or reset by [`shed`] reads as unstyled and hidden.
#[derive(Clone, Debug, Default)]
pub(super) struct Slot {
	boxed:       Option<Box<BoxData>>,
	pub kind:    Kind,
	pub visible: bool,
	/// `order`, by which a flex or grid container sorts its items.
	pub order:   i32,
}

/// What a [`Slot`] without state reads as.
struct Empty(BoxData);

// SAFETY: the one `Empty` is the immutable `EMPTY` below, built from
// `BoxData::EMPTY`, which holds no `Rc`, calc pointer or interior mutability:
// sharing it between threads shares nothing thread-bound.
unsafe impl Sync for Empty {}

/// The state every node without its own reads.
static EMPTY: Empty = Empty(BoxData::EMPTY);

/// What a [`SharedStyle`] without a style of its own reads as.
static DEFAULT_STYLE: Style = Style::DEFAULT;

/// A box's converted layout style, shared with the other boxes whose styles
/// convert alike ([`StyleShare`]): the rows of a list, the cells of a grid
/// hold one style between them instead of a copy each. Without one (text,
/// inline and never converted boxes) it reads as [`Style::DEFAULT`].
#[derive(Clone, Debug, Default)]
pub(super) struct SharedStyle(Option<Rc<Style>>);

impl std::ops::Deref for SharedStyle {
	type Target = Style;

	fn deref(&self) -> &Style {
		self.0.as_deref().unwrap_or(&DEFAULT_STYLE)
	}
}

impl PartialEq for SharedStyle {
	fn eq(&self, other: &Self) -> bool {
		match (&self.0, &other.0) {
			(Some(a), Some(b)) if Rc::ptr_eq(a, b) => true,
			_ => **self == **other,
		}
	}
}

impl SharedStyle {
	/// A style of its own, shared with no other box.
	fn own(style: Style) -> Self {
		Self(Some(Rc::new(style)))
	}
}

/// The styles the most recently converted boxes took, which a box converting
/// to an equal style shares ([`StyleShare::share`]): siblings and cousins
/// styled by the same rules (list rows and their parts) convert alike one
/// after another. Holds the styles while they are recent, at most
/// [`StyleShare::RECENT`] of them, even after their boxes are gone.
#[derive(Default)]
pub(super) struct StyleShare {
	recent: Vec<Rc<Style>>,
	/// The slot the next new style takes once `recent` is full.
	next:   usize,
}

impl StyleShare {
	/// Styles kept for sharing.
	const RECENT: usize = 16;

	/// `style` as a box whose style was `old` holds it: `old` again when it
	/// is equal, else a recent equal style, else `style` itself, kept for
	/// the boxes converting next.
	fn share(&mut self, style: Style, old: &SharedStyle) -> SharedStyle {
		if **old == style {
			return old.clone();
		}
		if style == DEFAULT_STYLE {
			return SharedStyle::default();
		}
		if let Some(found) = self.recent.iter().rev().find(|s| ***s == style) {
			return SharedStyle(Some(Rc::clone(found)));
		}
		let style = Rc::new(style);
		if self.recent.len() < Self::RECENT {
			self.recent.push(Rc::clone(&style));
		} else {
			self.recent[self.next] = Rc::clone(&style);
			self.next = (self.next + 1) % Self::RECENT;
		}
		SharedStyle(Some(style))
	}
}

impl std::ops::Deref for Slot {
	type Target = BoxData;

	fn deref(&self) -> &BoxData {
		self.boxed.as_deref().unwrap_or(&EMPTY.0)
	}
}

impl std::ops::DerefMut for Slot {
	fn deref_mut(&mut self) -> &mut BoxData {
		self.boxed.get_or_insert_default()
	}
}

impl Slot {
	/// Whether the node holds state of its own.
	const fn held(&self) -> bool {
		self.boxed.is_some() || matches!(self.kind, Kind::Text)
	}

	/// Only an unconverted slot and a converted `display: none` box
	/// classify as hidden. The latter has a conversion stamp.
	fn unstyled(&self) -> bool {
		self.kind == Kind::Hidden && self.styled == 0
	}
}

impl BoxData {
	/// The state of a node never laid out.
	const EMPTY: Self = Self {
		style:       SharedStyle(None),
		calcs:       Lazy::new(),
		atomic:      false,
		absolute:    false,
		fixed:       false,
		definite:    false,
		children:    Vec::new(),
		anons:       Vec::new(),
		out_of_flow: Lazy::new(),
		lists:       0,
		listed:      None,
		engine:      EngineSlot(None),
		unrounded:   Layout::ZERO,
		baseline:    None,
		stamp:       0,
		performed:   0,
		measured:    false,
		styled:      0,
		built:       0,
		inner:       0,
		written:     0,
		escapes:     false,
		placed:      false,
	};
}

/// Internal per-node layout state.
#[derive(Clone, Debug, Default)]
pub(super) struct BoxData {
	/// Converted layout style.
	pub style:       SharedStyle,
	/// The handles of the `calc()` expressions in `style`, which this box
	/// owns ([`convert::Calcs`]).
	pub calcs:       Lazy<Vec<engine::Calc>>,
	/// Inline-level atomic box (inline-block/flex/grid, inline replaced).
	pub atomic:      bool,
	/// `position: absolute` or `fixed`.
	pub absolute:    bool,
	/// `position: fixed`.
	pub fixed:       bool,
	/// Absolutely positioned with a border-box size that does not depend on
	/// its content (definite `width`/`height`, or both insets of an axis).
	pub definite:    bool,
	/// Layout children (element boxes and anonymous boxes).
	pub children:    Vec<engine::NodeId>,
	/// Anonymous boxes among `children`.
	pub anons:       Vec<AnonKey>,
	/// Boxes laid out after the flow: fixed descendants and outside markers.
	pub out_of_flow: Lazy<Vec<NodeId>>,
	/// The build that last wrote `children` and `out_of_flow`
	/// ([`build_children`]), unique in the document; 0 before any.
	pub lists:       u64,
	/// The lists of the last build that took this box in ([`listed`]).
	pub listed:      Option<Listed>,
	/// What only a box the layout engine lays out holds.
	pub engine:      EngineSlot,
	/// Unrounded layout written by the algorithms.
	pub unrounded:   Layout,
	/// First baseline of the last full layout, from the border box's top:
	/// where an outside marker sits ([`Tree::place_marker`]).
	pub baseline:    Option<f32>,
	/// Pass that last invalidated this node's caches.
	pub stamp:       u64,
	/// Pass of the last `PerformLayout` request recorded in `last`, or that
	/// ended it, since this box's caches were last cleared.
	pub performed:   u64,
	/// Whether, since the chain of a change last ran through this box
	/// ([`Self::forget`]), a request sized it by its content or it was laid
	/// out for more than one request: its ancestors' cached layouts then
	/// hold more of its content than `last`'s output, and it is no relayout
	/// boundary in the flow ([`imposed`]).
	pub measured:    bool,
	/// Pass that last re-converted this node's style.
	pub styled:      u64,
	/// Pass that last rebuilt this node's structure ([`build_children`]).
	pub built:       u64,
	/// Pass that last invalidated this node's caches for a change inside it
	/// or wrote the layout of a box inside it: its subtree's output is
	/// written again that pass,
	/// else it stands ([`Tree::emit_box`]).
	pub inner:       u64,
	/// Pass that last wrote a different unrounded layout for this box (or
	/// wrote it outside the engine): while it is not this pass and nothing
	/// inside changed, its output stands and its parent skips it
	/// ([`Tree::emit_box`]).
	pub written:     u64,
	/// Whether the subtree holds out-of-flow boxes other than markers: they
	/// are placed against a containing block that may lie outside it, so
	/// the subtree is always emitted.
	pub escapes:     bool,
	/// Whether an atomic inline box was placed on a line.
	pub placed:      bool,
}

// Every box holds one: past 256 bytes the allocator rounds it up to 320.
const _: () = assert!(size_of::<BoxData>() <= 256);

vacant!(Vec<engine::Calc>, Vec::new());
vacant!(Vec<NodeId>, Vec::new());

/// Where a build put a box: in the `children` (`flow`) or `out_of_flow` of
/// box `owner` as build `lists` wrote them ([`BoxData::lists`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Listed {
	owner: NodeId,
	lists: u64,
	flow:  bool,
}

/// Whether the last build to list `n` was `owner`'s current `children`
/// (`flow`) or `out_of_flow`. A scan of the lists would cost each box of a
/// wide container its width, so a pass flagging all its items the square of it.
fn listed(doc: &Document, n: NodeId, owner: NodeId, flow: bool) -> bool {
	let Some(stamp) = doc.nodes[n].layout.data.listed else {
		return false;
	};
	let data = &doc.nodes[owner].layout.data;
	// A detached owner can still list a box another owner has since laid
	// out. Even if it moved back, its last request belongs to the newer list.
	if stamp.lists > data.lists {
		return false;
	}
	let listed = stamp == Listed { owner, lists: data.lists, flow };
	debug_assert_eq!(
		listed,
		if flow {
			data.children.contains(&tid(n))
		} else {
			data.out_of_flow.contains(&n)
		},
		"{n:?} listed by {owner:?} (flow: {flow})"
	);
	listed
}

/// The state of a box the layout engine lays out (a block, flex, grid, table
/// or replaced box, a text field): text and inline content, laid out by the
/// anonymous box of its formatting context, holds none.
#[derive(Clone, Debug, Default)]
pub(super) struct Engine {
	/// Layout cache.
	pub cache: Cache,
	/// The last `PerformLayout` request for this box and its output, which
	/// a relayout boundary repeats ([`Tree::relayout_boundaries`]): of an
	/// absolutely positioned box, any; of another, the one request that
	/// fixed both its dimensions and is all it was asked since `measured`
	/// was last reset ([`Tree::asked`]).
	pub last:  Option<(LayoutInput, LayoutOutput)>,
	/// Text-field content, shaped.
	pub input: Option<Box<FieldText>>,
}

// As for `BoxData`: every box the engine lays out holds one.
const _: () = assert!(size_of::<Engine>() <= 256);

impl Engine {
	/// The state of a box never laid out.
	const EMPTY: Self = Self { cache: Cache::new(), last: None, input: None };
}

/// A box's [`Engine`] state, allocated with its first write; until then it
/// reads as [`Engine::EMPTY`].
#[derive(Clone, Debug, Default)]
pub(super) struct EngineSlot(Option<Box<Engine>>);

/// What an [`EngineSlot`] without state reads as.
struct EmptyEngine(Engine);

// SAFETY: the one `EmptyEngine` is the immutable `EMPTY_ENGINE` below, built
// from `Engine::EMPTY`, which holds no `Rc` (no field text) and no interior
// mutability: sharing it between threads shares nothing thread-bound.
unsafe impl Sync for EmptyEngine {}

/// The state every box without its own reads.
static EMPTY_ENGINE: EmptyEngine = EmptyEngine(Engine::EMPTY);

impl std::ops::Deref for EngineSlot {
	type Target = Engine;

	fn deref(&self) -> &Engine {
		self.0.as_deref().unwrap_or(&EMPTY_ENGINE.0)
	}
}

impl std::ops::DerefMut for EngineSlot {
	fn deref_mut(&mut self) -> &mut Engine {
		self.0.get_or_insert_default()
	}
}

impl EngineSlot {
	/// Drops the cached results, allocating nothing where there are none.
	fn clear_cache(&mut self) {
		if let Some(engine) = &mut self.0 {
			engine.cache.clear();
		}
	}

	/// Forgets the last request, allocating nothing where there is none.
	fn forget_last(&mut self) {
		if let Some(engine) = &mut self.0 {
			engine.last = None;
		}
	}

	/// Drops the field text, allocating nothing where there is none.
	fn clear_input(&mut self) {
		if let Some(engine) = &mut self.0 {
			engine.input = None;
		}
	}
}

impl BoxData {
	/// Forgets what this box was asked: the chain of a change runs through
	/// it to its parent, which lays out again and asks anew. An absolutely
	/// positioned box keeps its last request (its style says whether it is
	/// a boundary).
	fn forget(&mut self) {
		if !self.absolute {
			self.measured = false;
			self.engine.forget_last();
		}
	}
}

/// The inline formatting contexts a box's layout output rewrites in place:
/// its own ([`super::NodeLayout::inline`], kept in its box) or those of its
/// anonymous boxes ([`super::NodeLayout::anonymous`]).
enum Ifcs {
	/// The box is the root of one formatting context.
	Own(Option<Box<InlineLayout>>),
	/// The formatting contexts of the box's anonymous boxes, in order.
	Anonymous(Vec<InlineLayout>),
}

impl Ifcs {
	/// The formatting context at `index`, as last laid out.
	fn get(&self, index: usize) -> Option<&InlineLayout> {
		match self {
			Self::Own(inline) => inline.as_deref().filter(|_| index == 0),
			Self::Anonymous(anonymous) => anonymous.get(index),
		}
	}

	/// The formatting context at `index`, as last laid out, to update.
	fn get_mut(&mut self, index: usize) -> Option<&mut InlineLayout> {
		match self {
			Self::Own(inline) => inline.as_deref_mut().filter(|_| index == 0),
			Self::Anonymous(anonymous) => anonymous.get_mut(index),
		}
	}

	/// How many formatting contexts there are.
	fn len(&self) -> usize {
		match self {
			Self::Own(inline) => usize::from(inline.is_some()),
			Self::Anonymous(anonymous) => anonymous.len(),
		}
	}

	/// Replaces the context at `index`, or appends it at the end, reusing
	/// an own context's box.
	fn set(&mut self, index: usize, ifc: InlineLayout) {
		match self {
			Self::Own(Some(inline)) if index == 0 => **inline = ifc,
			Self::Own(inline) => {
				debug_assert_eq!(index, 0, "an IFC root holds one formatting context");
				*inline = Some(Box::new(ifc));
			},
			Self::Anonymous(anonymous) if index < anonymous.len() => anonymous[index] = ifc,
			Self::Anonymous(anonymous) => anonymous.push(ifc),
		}
	}

	/// Drops the contexts from `len` on.
	fn truncate(&mut self, len: usize) {
		match self {
			Self::Own(inline) => {
				if len == 0 {
					*inline = None;
				}
			},
			Self::Anonymous(anonymous) => anonymous.truncate(len),
		}
	}
}

/// A text field's shaped content.
#[derive(Clone, Debug)]
pub(super) struct FieldText {
	/// The value (preedit spliced in at the caret) or the placeholder.
	pub paragraph: Rc<text::Paragraph>,
	/// Content height (an input's single line; the empty paragraph's caret
	/// height when there is no text).
	pub line:      f32,
	/// Width the paragraph wraps at (`None`: unwrapped, an `<input>` or a
	/// textarea whose `white-space` keeps lines whole).
	pub wrap:      Option<f32>,
	/// Width an `<input>`'s line was cut to with an ellipsis
	/// ([`Tree::field_cut`]); `None` when it may scroll.
	pub cut:       Option<f32>,
	/// The content's width uncut (what `field-sizing: content` fits).
	pub natural:   f32,
}

/// Tag bit for anonymous box ids (slotmap versions never reach it).
const ANON_BIT: u64 = 1 << 63;

/// Layout id of a document node.
pub(super) fn tid(node: NodeId) -> engine::NodeId {
	engine::NodeId::from(node.data().as_ffi())
}

/// Layout id of an anonymous box.
fn aid(key: AnonKey) -> engine::NodeId {
	engine::NodeId::from(key.data().as_ffi() | ANON_BIT)
}

/// A decoded layout id.
#[derive(Clone, Copy)]
pub(super) enum Ref {
	/// Document node.
	Node(NodeId),
	/// Anonymous box.
	Anon(AnonKey),
}

/// Decodes a layout id.
pub(super) fn decode(id: engine::NodeId) -> Ref {
	let raw: u64 = id.into();
	if raw & ANON_BIT == 0 {
		Ref::Node(KeyData::from_ffi(raw).into())
	} else {
		Ref::Anon(KeyData::from_ffi(raw & !ANON_BIT).into())
	}
}

/// Rounds CSS px `v` to `LayoutUnit` precision at `scale` device px per CSS
/// px: 1/64 of a device px, as Blink lays out in device px under
/// zoom-for-DSF (1/64 CSS px at 1x).
fn quantize(v: f32, scale: f32) -> f32 {
	(v * scale * 64.0).round() / (64.0 * scale)
}

/// A layout request.
pub(super) const fn request(
	run_mode: RunMode,
	known: Size<Option<f32>>,
	parent: Size<Option<f32>>,
	available: Size<AvailableSpace>,
) -> LayoutInput {
	LayoutInput {
		run_mode,
		sizing_mode: SizingMode::InherentSize,
		axis: RequestedAxis::Both,
		known_dimensions: known,
		known_dimensions_are_definite: Size { width: true, height: true },
		parent_size: parent,
		available_space: available,
		percentage_axis: AbsoluteAxis::Horizontal,
		vertical_margins_are_collapsible: Line::FALSE,
	}
}

/// The document seen as a layout tree.
pub(super) struct Tree<'a> {
	/// The document.
	pub doc:     &'a mut Document,
	/// While emitting: whether the subtree being written holds out-of-flow
	/// boxes ([`BoxData::escapes`]).
	pub escapes: bool,
	/// Block whose direct children land at uniform slot offsets, and its content
	/// top.
	rows:        Option<(NodeId, f32)>,
}

impl<'a> Tree<'a> {
	fn new(doc: &'a mut Document) -> Self {
		Self { doc, escapes: false, rows: None }
	}

	/// Unrounded layout of `id`.
	pub(super) fn layout_mut(&mut self, id: engine::NodeId) -> &mut Layout {
		match decode(id) {
			Ref::Node(n) => &mut self.doc.nodes[n].layout.data.unrounded,
			Ref::Anon(k) => &mut self.doc.layout.anon[k].layout,
		}
	}

	/// Layout cache of `id`.
	fn cache_mut(&mut self, id: engine::NodeId) -> &mut Cache {
		match decode(id) {
			Ref::Node(n) => &mut self.doc.nodes[n].layout.data.engine.cache,
			Ref::Anon(k) => &mut self.doc.layout.anon[k].cache,
		}
	}

	/// Records that `id`'s unrounded layout was written this pass: the
	/// subtrees holding it are emitted again ([`BoxData::inner`]), the box
	/// itself included ([`BoxData::written`]). Every write of a layout goes
	/// through here or, when it wrote the value it replaced,
	/// [`Tree::rewrote`].
	pub(super) fn wrote(&mut self, id: engine::NodeId) {
		if let Ref::Node(n) = decode(id) {
			self.doc.nodes[n].layout.data.written = self.doc.layout.pass;
		}
		self.rewrote(id);
	}

	/// Records that `id`'s unrounded layout was written this pass with the
	/// value it had: the subtrees holding it are emitted again
	/// ([`BoxData::inner`]), but the box's own output stands.
	fn rewrote(&mut self, id: engine::NodeId) {
		let pass = self.doc.layout.pass;
		let mut at = match decode(id) {
			Ref::Node(n) => self.doc.nodes[n].parent,
			Ref::Anon(k) => Some(self.doc.layout.anon[k].holder),
		};
		while let Some(n) = at {
			let node = &mut self.doc.nodes[n];
			if node.layout.data.inner == pass {
				break;
			}
			node.layout.data.inner = pass;
			at = node.parent;
		}
	}

	/// Measures only the inline axis, without laying out descendants to find a
	/// block size.
	pub(super) fn intrinsic_width(
		&mut self,
		node: NodeId,
		space: AvailableSpace,
		parent: Size<Option<f32>>,
	) -> f32 {
		self.measure_child_size(
			tid(node),
			Size::NONE,
			parent,
			Size { width: space, height: AvailableSpace::MaxContent },
			SizingMode::InherentSize,
			AbsoluteAxis::Horizontal,
			Line::FALSE,
		)
	}

	/// A shrink-to-fit border box only needs its minimum when its maximum
	/// doesn't fit.
	pub(super) fn shrink_to_fit(
		&mut self,
		node: NodeId,
		available: Option<f32>,
		parent: Size<Option<f32>>,
	) -> f32 {
		let max = self.intrinsic_width(node, AvailableSpace::MaxContent, parent);
		if let Some(room) = available
			&& room < max
		{
			max.min(room.max(self.intrinsic_width(node, AvailableSpace::MinContent, parent)))
		} else {
			max
		}
	}

	/// Border-box size of `node` for a width constraint (`ComputeSize`).
	pub(super) fn size_of(
		&mut self,
		node: NodeId,
		known_width: Option<f32>,
		available_width: AvailableSpace,
		parent: Size<Option<f32>>,
	) -> LayoutOutput {
		self.layout_child(
			tid(node),
			request(RunMode::ComputeSize, Size { width: known_width, height: None }, parent, Size {
				width:  available_width,
				height: AvailableSpace::MaxContent,
			}),
			Bfc::Own,
		)
	}

	/// Algorithm dispatch, behind the box's cache; `bfc` is
	/// [`Bfc::Parent`] for an in-flow block child of a block container. A
	/// layout that read or placed its parent's floats answers that context
	/// alone: it is not cached, and a request the floats reach is not
	/// answered from the cache ([`LayoutTree::layout_child`]).
	fn dispatch(&mut self, id: engine::NodeId, inputs: LayoutInput, bfc: Bfc<'_>) -> LayoutOutput {
		if inputs.run_mode == RunMode::PerformHiddenLayout {
			return engine::hidden(self, id);
		}
		let asked = inputs;
		let mut inputs = inputs;
		if inputs.sizing_mode == SizingMode::InherentSize {
			let style = self.style(id);
			if inputs.known_dimensions.width.is_none()
				&& let Some(space) = style.size.width.sizing_keyword()
			{
				inputs.available_space.width = space;
			}
			if inputs.known_dimensions.height.is_none()
				&& let Some(space) = style.size.height.sizing_keyword()
			{
				inputs.available_space.height = space;
			}
		}
		// With the inline size fixed, min- and max-content give the same
		// block size. Normalize that axis rather than always physical y.
		let block_space = if self.flow_axes(id).is_vertical() {
			&mut inputs.available_space.width
		} else {
			&mut inputs.available_space.height
		};
		if *block_space == AvailableSpace::MinContent {
			*block_space = AvailableSpace::MaxContent;
		}
		// Ignore an unused basis; it must still be kept if the containing
		// block uses it as the basis for percentage margins and padding.
		if inputs.parent_size.height.is_some()
			&& inputs.percentage_axis == AbsoluteAxis::Horizontal
			&& !self.reads_basis_height(id)
		{
			inputs.parent_size.height = None;
		}
		// A box is never smaller than its padding and border (content boxes floor
		// at 0). The engine floors style sizes but passes imposed sizes (flex
		// stretch, grid tracks) straight into container algorithms.
		if let Ref::Node(_) = decode(id)
			&& (inputs.known_dimensions.width.is_some() || inputs.known_dimensions.height.is_some())
		{
			let style = self.style(id);
			let basis = inputs.percentage_basis();
			let calc = |c, b| self.calc(c, b);
			let pb = (style.padding.resolve_or_zero(basis, calc)
				+ style.border.resolve_or_zero(basis, calc))
			.sum_axes();
			inputs.known_dimensions = Size {
				width:  inputs.known_dimensions.width.map(|w| w.max(pb.width)),
				height: inputs.known_dimensions.height.map(|h| h.max(pb.height)),
			};
		}
		if let Ref::Node(n) = decode(id) {
			inputs = self.size_contained(n, inputs);
		}
		let mut bfc = bfc;
		let floats_reach = matches!(&bfc, Bfc::Parent(floats) if floats.reaches_below(0.0));
		let cached = if floats_reach {
			None
		} else {
			self.cache_mut(id).get(&inputs)
		};
		let output = if let Some(output) = cached {
			output
		} else {
			let mark = match &mut bfc {
				Bfc::Parent(floats) => Some(floats.mark()),
				Bfc::Own => None,
			};
			let output = self.uncached(id, inputs, bfc.reborrow());
			let used = match (&mut bfc, mark) {
				(Bfc::Parent(floats), Some(mark)) => {
					let used = floats.used_since(mark);
					floats.finish(mark);
					used
				},
				_ => false,
			};
			if !used {
				self.store(id, &inputs, output);
			}
			output
		};
		if let Ref::Node(n) = decode(id) {
			if inputs.run_mode == RunMode::PerformLayout {
				self.doc.nodes[n].layout.data.baseline = output.baselines.first;
			}
			self.asked(n, &asked, output);
		}
		output
	}

	/// `inputs` for box `n` under size containment (`contain: size` or
	/// `inline-size`): in a contained axis its content-based size is that of
	/// an empty box (its `contain-intrinsic-*` size, padding and border,
	/// under its sizing properties), imposed as a known size so its contents
	/// lay out inside it. The inline axis is contained where it would be
	/// sized from content alone (a min-/max-content request); the block axis
	/// whenever it is not imposed.
	fn size_contained(&self, n: NodeId, mut inputs: LayoutInput) -> LayoutInput {
		let node = &self.doc.nodes[n];
		if node.layout.data.kind == Kind::Skipped {
			return inputs;
		}
		let cs = &node.style.computed;
		let block = cs.contains(K::Size);
		let inline = block || cs.contains(K::InlineSize);
		let axes = node.layout.data.style.flow;
		let mut logical_known = axes.size(inputs.known_dimensions);
		let inline = inline
			&& logical_known.width.is_none()
			&& !matches!(axes.size(inputs.available_space).width, AvailableSpace::Definite(_));
		let block = block && logical_known.height.is_none();
		if !inline && !block {
			return inputs;
		}
		let natural = intrinsic_size(self.doc, n);
		let style = node.layout.data.style.clone();
		let viewport = self.doc.viewport;
		let calcs = &self.doc.layout.calcs;
		let empty = engine::leaf::layout(
			LayoutInput { run_mode: RunMode::ComputeSize, ..inputs },
			&style,
			|c, basis| convert::resolve_calc(calcs.get(c), basis, viewport),
			|known, _| Size {
				width:  known.width.unwrap_or(natural.w),
				height: known.height.unwrap_or(natural.h),
			},
		);
		let empty = axes.size(empty.size);
		if inline {
			logical_known.width = Some(empty.width);
		}
		if block {
			logical_known.height = Some(empty.height);
		}
		inputs.known_dimensions = axes.size(logical_known);
		inputs
	}

	/// Whether `id`'s layout may read the height of its percentage basis
	/// (`LayoutInput::parent_size`): a container or anonymous box does through
	/// a percentage or `calc()` in its `height`, `min-height` or `max-height`
	/// only (its children resolve theirs against its own height, its padding
	/// and margins against the width); tables and replaced, text-field and
	/// skipped boxes size themselves from their computed style and count as
	/// reading it.
	fn reads_basis_height(&self, id: engine::NodeId) -> bool {
		let Ref::Node(n) = decode(id) else {
			return false;
		};
		let data = &self.doc.nodes[n].layout.data;
		!matches!(data.kind, Kind::Block | Kind::Flex | Kind::Grid)
			|| data.style.size.height.uses_percentage()
			|| data.style.min_size.height.uses_percentage()
			|| data.style.max_size.height.uses_percentage()
	}

	/// Records that box `n` answered `request` with `output`, for the
	/// relayout boundaries ([`boundary`]). An absolutely positioned box
	/// keeps its last full layout. Any other keeps one only while every
	/// request since its chain was last invalidated ([`BoxData::forget`])
	/// either fixed both its dimensions for a size (which then is that
	/// size, whatever its content) or was that same full layout at a fixed
	/// size: its parent's and ancestors' cached results then hold nothing
	/// of its content but that layout's output.
	fn asked(&mut self, n: NodeId, request: &LayoutInput, output: LayoutOutput) {
		let pass = self.doc.layout.pass;
		let fixed =
			request.known_dimensions.width.is_some() && request.known_dimensions.height.is_some();
		let data = &self.doc.nodes[n].layout.data;
		match request.run_mode {
			RunMode::PerformLayout => {
				let same = data.engine.last.is_none_or(|(last, _)| last == *request);
				let keeps = data.absolute || (!data.measured && fixed && same);
				if keeps {
					let data = &mut self.doc.nodes[n].layout.data;
					data.performed = pass;
					data.engine.last = Some((*request, output));
				} else if !data.measured || data.engine.last.is_some() {
					// No boundary any more; were it waiting to repeat its last
					// request this pass, this layout stands for that.
					let data = &mut self.doc.nodes[n].layout.data;
					data.performed = pass;
					data.measured = true;
					data.engine.last = None;
				}
			},
			RunMode::ComputeSize => {
				if !fixed && !data.measured && !data.absolute {
					self.doc.nodes[n].layout.data.measured = true;
				}
			},
			RunMode::PerformHiddenLayout => {},
		}
	}

	/// Caches `output` as `id`'s result for `input`. A flex or grid container
	/// never collapses its items' margins, and the cache keeps a size that
	/// carries collapse metadata for its very request alone: without it, an
	/// item's sizes are plain measurements, which answer more requests.
	fn store(&mut self, id: engine::NodeId, input: &LayoutInput, output: LayoutOutput) {
		let mut output = output;
		if let Ref::Node(n) = decode(id)
			&& flex_or_grid_item(self.doc, n)
		{
			output.top_margin = CollapsibleMarginSet::ZERO;
			output.bottom_margin = CollapsibleMarginSet::ZERO;
			output.margins_can_collapse_through = false;
		}
		self.cache_mut(id).store(input, output);
	}

	/// Runs the layout algorithm of `id`'s box kind.
	fn uncached(&mut self, id: engine::NodeId, inputs: LayoutInput, bfc: Bfc<'_>) -> LayoutOutput {
		self.doc.flush_times.laid_out += 1;
		let n = match decode(id) {
			Ref::Anon(k) => return inline::measure(self, k, inputs, bfc),
			Ref::Node(n) => n,
		};
		#[cfg(feature = "inspect")]
		if let Some(trace) = &mut self.doc.work_trace {
			trace.laid_out.push(n);
		}
		let data = &self.doc.nodes[n].layout.data;
		let kind = data.kind;
		if matches!(kind, Kind::Block | Kind::Flex | Kind::Grid) && self.doc.virtuals.contains_key(&n)
		{
			return self.virtual_layout(n, inputs);
		}
		self.container_layout(n, kind, inputs, bfc)
	}

	/// Dispatches a normal formatting context, including the natural content
	/// pass of a virtual container.
	fn container_layout(
		&mut self,
		n: NodeId,
		kind: Kind,
		inputs: LayoutInput,
		bfc: Bfc<'_>,
	) -> LayoutOutput {
		let id = tid(n);
		let data = &self.doc.nodes[n].layout.data;
		let has_children = !data.children.is_empty();
		match kind {
			Kind::Hidden => engine::hidden(self, id),
			// An empty list item still holds its marker's line.
			Kind::Block | Kind::Group | Kind::Row if has_children || self.marker(n).is_some() => {
				engine::layout_flow(self, id, inputs, bfc)
			},
			Kind::Flex | Kind::Grid if has_children => engine::layout_flow(self, id, inputs, Bfc::Own),
			Kind::Table => table::compute(self, n, inputs),
			kind => self.leaf(n, kind, inputs),
		}
	}

	/// Measures mounted content in its ordinary formatting context, but uses
	/// only the persistent item model for the container's main-axis geometry.
	/// Natural item sizes remain intact for the model's later measurement
	/// commit; a provisional size cannot displace another canonical slot.
	/// The exception is a flex container whose items all fit ([`Self::fills`]):
	/// it lays them out as CSS does, so growing items take the free room.
	#[inline(never)]
	fn virtual_layout(&mut self, n: NodeId, inputs: LayoutInput) -> LayoutOutput {
		let virtuals = &self.doc.virtuals[&n];
		let axis = virtuals.axis();
		let extent = virtuals.extent();
		let vertical = axis == 1;
		let kind = self.doc.nodes[n].layout.data.kind;
		// An imposed viewport size must not shrink mounted flex items, stretch
		// grid rows or distribute main-axis free space. The cross axis is left
		// untouched, so wrapping uses the real in-flow content width.
		let saved = self.doc.nodes[n].layout.data.style.clone();
		let mut style = Style::clone(&saved);
		if vertical {
			style.size.height = Dimension::Auto;
			style.min_size.height = LengthAuto::Auto;
			style.max_size.height = LengthAuto::Auto;
		} else {
			style.size.width = Dimension::Auto;
			style.min_size.width = LengthAuto::Auto;
			style.max_size.width = LengthAuto::Auto;
		}
		self.doc.nodes[n].layout.data.style = SharedStyle::own(style);
		let mut natural_inputs = inputs;
		if vertical {
			natural_inputs.known_dimensions.height = None;
			natural_inputs.available_space.height = AvailableSpace::MaxContent;
		} else {
			natural_inputs.known_dimensions.width = None;
			natural_inputs.available_space.width = AvailableSpace::MaxContent;
		}
		let calc = |c, basis| self.calc(c, basis);
		let padding = saved
			.padding
			.resolve_or_zero(inputs.percentage_basis(), calc);
		let border = saved
			.border
			.resolve_or_zero(inputs.percentage_basis(), calc);
		let pb = (padding + border).sum_axes();
		// Block flow already commits each row once. Give it the final slot
		// origin at that write: a stationary row must not appear to move to
		// the start of the mounted band and then back on every scroll.
		let direct = kind == Kind::Block
			&& vertical
			&& inputs.run_mode == RunMode::PerformLayout
			&& self.doc.virtuals[&n].direct_rows(self.doc.children(n));
		let outer = self.rows;
		if direct {
			self.rows = Some((n, border.top + padding.top));
		}
		let natural = self.container_layout(n, kind, natural_inputs, Bfc::Own);
		self.rows = outer;
		self.doc.nodes[n].layout.data.style = saved;
		let calc = |c, basis| self.calc(c, basis);
		let style = &self.doc.nodes[n].layout.data.style;
		let mut own_inputs = inputs;
		let intrinsic = if vertical {
			own_inputs.known_dimensions.width = Some(natural.size.width);
			Size { width: (natural.size.width - pb.width).max(0.0), height: extent }
		} else {
			own_inputs.known_dimensions.height = Some(natural.size.height);
			Size { width: extent, height: (natural.size.height - pb.height).max(0.0) }
		};
		let mut output = leaf::layout(own_inputs, style, calc, |_, _| intrinsic);
		// Keep cross-axis overflow, but never let provisional mounted content
		// enlarge the model-owned axis, even when it visibly exceeds its slot.
		if vertical {
			output.scrollable_overflow.left = natural.scrollable_overflow.left;
			output.scrollable_overflow.right = natural.scrollable_overflow.right;
			output.scrollable_overflow.top = 0.0;
			output.scrollable_overflow.bottom = padding.top + extent + padding.bottom;
		} else {
			output.scrollable_overflow.top = natural.scrollable_overflow.top;
			output.scrollable_overflow.bottom = natural.scrollable_overflow.bottom;
			output.scrollable_overflow.left = 0.0;
			output.scrollable_overflow.right = padding.left + extent + padding.right;
		}
		output.top_margin = CollapsibleMarginSet::ZERO;
		output.bottom_margin = CollapsibleMarginSet::ZERO;
		output.margins_can_collapse_through = false;

		if inputs.run_mode == RunMode::PerformLayout {
			// Model coordinates and reveal/anchor APIs share the padding that
			// was actually laid out. Style conversion cannot resolve percentage
			// padding yet, because it has no containing-block width.
			let css = [padding.top, padding.right, padding.bottom, padding.left].into();
			self
				.doc
				.virtuals
				.get_mut(&n)
				.expect("virtual container")
				.configure_axis(!vertical, css);
			if direct {
				return output;
			}
			if self.fills(n, kind, vertical, &inputs, natural.size, output.size) {
				// Every item is mounted and placed by the flex algorithm, so
				// the model's offsets have nothing to correct.
				self.container_layout(n, kind, inputs, Bfc::Own);
				return output;
			}
			let groups = self.doc.virtuals[&n].groups(&self.doc.nodes[n].children);
			let origin = if vertical {
				border.top + padding.top
			} else {
				border.left + padding.left
			};
			for group in groups {
				let mut before = f32::INFINITY;
				for index in group.nodes.clone() {
					let c = self.doc.nodes[n].children[index];
					let node = &self.doc.nodes[c];
					let data = &node.layout.data;
					if data.absolute
						|| matches!(data.kind, Kind::Hidden | Kind::Text | Kind::Inline | Kind::Contents)
						|| (c != group.item && node.pseudo.is_some())
					{
						continue;
					}
					let layout = data.unrounded;
					let edge = if vertical {
						layout.location.y - layout.margin.top
					} else {
						layout.location.x - layout.margin.left
					};
					before = before.min(edge);
				}
				if !before.is_finite() {
					continue;
				}
				let delta = origin + group.start - before;
				for index in group.nodes {
					let c = self.doc.nodes[n].children[index];
					let data = &mut self.doc.nodes[c].layout.data;
					if data.absolute
						|| matches!(data.kind, Kind::Hidden | Kind::Text | Kind::Inline | Kind::Contents)
					{
						continue;
					}
					if vertical {
						data.unrounded.location.y += delta;
					} else {
						data.unrounded.location.x += delta;
					}
					if delta != 0.0 {
						self.wrote(tid(c));
					}
				}
			}
		}
		output
	}

	/// Whether virtual flex container `n` lays its items out as the plain flex
	/// container it is rather than at their natural extents: every item is
	/// mounted, one grows, and the container's definite border-box `size`
	/// along its axis has room past the items' `natural` layout. The growing
	/// items then take that room, as a full-screen app fills a screen
	/// surface's `main`; nothing shrinks, as everything fits.
	fn fills(
		&self,
		n: NodeId,
		kind: Kind,
		vertical: bool,
		inputs: &LayoutInput,
		natural: Size<f32>,
		size: Size<f32>,
	) -> bool {
		if kind != Kind::Flex || !self.doc.virtuals[&n].whole() {
			return false;
		}
		let style = &self.doc.nodes[n].layout.data.style;
		let (known, styled, room) = if vertical {
			(inputs.known_dimensions.height, style.size.height, size.height - natural.height)
		} else {
			(inputs.known_dimensions.width, style.size.width, size.width - natural.width)
		};
		(known.is_some() || !styled.is_auto())
			&& room > 0.0
			&& self.doc.nodes[n]
				.children
				.iter()
				.any(|&c| self.doc.nodes[c].layout.data.style.flex_grow > 0.0)
	}

	/// Leaf layout: replaced content, text fields and empty containers.
	///
	/// Out of line, like [`table::compute`] and [`inline::measure`]: inlined
	/// into [`Self::dispatch`], their locals would sit in its frame on every
	/// level of the layout recursion.
	#[inline(never)]
	fn leaf(&mut self, n: NodeId, kind: Kind, inputs: LayoutInput) -> LayoutOutput {
		if !matches!(kind, Kind::Input | Kind::Skipped)
			&& let Some(output) = self.painted(n, inputs)
		{
			return output;
		}
		if kind == Kind::Leaf
			&& let Some(output) = self.replaced(n, inputs)
		{
			return output;
		}
		let style = self.doc.nodes[n].layout.data.style.clone();
		let viewport = self.doc.viewport;
		let zoom = self.doc.nodes[n].style.computed.zoom();
		// The measure shapes a field's text through the document: the
		// `calc()` table is moved out for the call (nothing there reads it).
		let calcs = std::mem::take(&mut self.doc.layout.calcs);
		let output = leaf::layout(
			inputs,
			&style,
			|c, basis| convert::resolve_calc(calcs.get(c), basis, viewport),
			|known, available| {
				let natural = match kind {
					Kind::Input => {
						let vertical =
							style::text_writing_mode(&self.doc.nodes[n].style.computed).is_vertical();
						self.field_size(
							n,
							if vertical {
								available.height
							} else {
								available.width
							},
							zoom,
						)
					},
					Kind::Leaf => {
						let node = &self.doc.nodes[n];
						let fallback = if node.tag() == Some(Tag::Img) {
							gfx::Size::new(300.0, 150.0)
						} else {
							gfx::Size::ZERO
						};
						node.intrinsic.map_or(fallback, |v| v * zoom)
					},
					Kind::Skipped => intrinsic_size(self.doc, n),
					_ => gfx::Size::ZERO,
				};
				Size {
					width:  known.width.unwrap_or(natural.w),
					height: known.height.unwrap_or(natural.h),
				}
			},
		);
		self.doc.layout.calcs = calcs;
		output
	}

	/// Leaf layout of a box its [`crate::Painted`] content sizes; `None` when
	/// it has none, or it leaves the size to CSS (its measure answered `None`
	/// or was not needed).
	fn painted(&self, n: NodeId, inputs: LayoutInput) -> Option<LayoutOutput> {
		let doc = &*self.doc;
		let slot = doc.nodes[n].painted.as_deref()?;
		let painted = slot.value.try_borrow().ok()?;
		let answered = Cell::new(None);
		let output = leaf::layout(
			inputs,
			&doc.nodes[n].layout.data.style,
			|c, basis| self.calc(c, basis),
			|known, available| {
				let size = painted
					.measure(doc, n, [known.width, known.height], [available.width, available.height]);
				answered.set(Some(size.is_some()));
				let size = size.unwrap_or_default();
				Size { width: size.w, height: size.h }
			},
		);
		let answered = answered.get()?;
		slot.measures.set(answered);
		answered.then_some(output)
	}

	/// Sizes a replaced element with a natural aspect ratio (CSS 2.1 §10.3.2,
	/// §10.4, §10.6.2): an auto axis follows the other through the ratio and
	/// min/max constraints are resolved together. A percentage `width` or
	/// `max-width` against an indefinite containing block is cyclic, which
	/// makes the box compressible (CSS Sizing 3 §5.2.1): its min-content width
	/// resolves the percentage against zero, its max-content width ignores it,
	/// and in definite room it measures as fit-content between the two, so a
	/// shrink-to-fit box holding a `max-width: 100%` image squeezes it instead
	/// of overflowing ([`leaf::layout`] does the same for boxes without a
	/// ratio). `None` without a ratio.
	fn replaced(&self, n: NodeId, inputs: LayoutInput) -> Option<LayoutOutput> {
		let node = &self.doc.nodes[n];
		let cs = &*node.style.computed;
		let natural = node
			.intrinsic
			.or_else(|| (node.tag() == Some(Tag::Img)).then_some(gfx::Size::new(300.0, 150.0)))?;
		let natural = natural * cs.zoom();
		if natural.w <= 0.0 || natural.h <= 0.0 {
			return None;
		}
		let ratio = natural.w / natural.h;
		let parent = inputs.parent_size;
		let basis = inputs.percentage_basis().unwrap_or(0.0);
		let b = edges(cs, BORDER, basis);
		let p = edges(cs, PADDING, basis);
		let pb = gfx::Vec2::new(b.horizontal() + p.horizontal(), b.vertical() + p.vertical());
		let border_box = cs.is(P::BoxSizing, K::BorderBox);
		let inherent = inputs.sizing_mode == SizingMode::InherentSize;
		// A content-box length of `prop`, `None` for keywords and unresolvable
		// percentages.
		let resolve = |prop: P, base: Option<f32>, axis: usize| -> Option<f32> {
			if !inherent {
				return None;
			}
			let v = match cs.get(prop) {
				Value::Length(l) => {
					if base.is_none() && matches!(l, Length::Percent(_) | Length::Calc(_)) {
						return None;
					}
					l.resolve(&cs.length_context(base.unwrap_or(0.0)))
				},
				Value::Number(v) => *v,
				_ => return None,
			};
			Some(if border_box {
				(v - pb[axis]).max(0.0)
			} else {
				v
			})
		};
		let known_w = inputs.known_dimensions.width.map(|w| (w - pb[0]).max(0.0));
		let known_h = inputs.known_dimensions.height.map(|h| (h - pb[1]).max(0.0));
		let min_h = resolve(P::MinHeight, parent.height, 1).unwrap_or(0.0);
		let max_h = resolve(P::MaxHeight, parent.height, 1)
			.unwrap_or(f32::INFINITY)
			.max(min_h);
		let style_h = resolve(P::Height, parent.height, 1).map(|h| h.clamp(min_h, max_h));
		let height = known_h.or(style_h);
		// The content size with width percentages against `basis`, at content
		// width `width` when given.
		let fit = |basis: Option<f32>, width: Option<f32>| {
			let min_w = resolve(P::MinWidth, basis, 0).unwrap_or(0.0);
			let max_w = resolve(P::MaxWidth, basis, 0)
				.unwrap_or(f32::INFINITY)
				.max(min_w);
			let width = width.or_else(|| resolve(P::Width, basis, 0).map(|w| w.clamp(min_w, max_w)));
			match (width, height) {
				(Some(w), Some(h)) => gfx::Size::new(w, h),
				(Some(w), None) => gfx::Size::new(w, (w / ratio).clamp(min_h, max_h)),
				(None, Some(h)) => gfx::Size::new((h * ratio).clamp(min_w, max_w), h),
				(None, None) => constrain(natural, [min_w, max_w], [min_h, max_h]),
			}
		};
		let style = &node.layout.data.style;
		let cyclic = inherent
			&& known_w.is_none()
			&& parent.width.is_none()
			&& style.is_replaced()
			&& (style.size.width.uses_percentage() || style.max_size.width.uses_percentage());
		let natural = match inputs.available_space.width {
			AvailableSpace::MinContent if cyclic => fit(Some(0.0), None),
			AvailableSpace::Definite(room) if cyclic => {
				let min = fit(Some(0.0), None).w;
				let max = fit(None, None).w;
				fit(None, Some(max.min(min.max(room - pb.x))))
			},
			_ => fit(parent.width, known_w),
		};
		let size = Size { width: natural.w + pb.x, height: natural.h + pb.y };
		Some(LayoutOutput::from_sizes(size, Rect {
			left:   0.0,
			right:  size.width - b.right - b.left,
			top:    0.0,
			bottom: size.height - b.top - b.bottom,
		}))
	}

	/// Natural content-box size of text field `n` (`<input>`, `<textarea>`)
	/// whose content box has `available` width, at zoom `zoom`.
	///
	/// `field-sizing: fixed` (initial): an input is [`DEFAULT_INPUT_WIDTH`]
	/// wide and fits its one line; a textarea is `TEXTAREA_ROWS` lines tall
	/// whatever its content (which scrolls).
	///
	/// `field-sizing: content`: the field fits its text (its placeholder
	/// while empty) plus the caret. An input is as wide as its line; a
	/// textarea wraps at the available width (unless its `white-space` keeps
	/// lines whole) and is as tall as its lines, as wide as the widest. CSS
	/// `width`/`height` still win, and `min-*`/`max-*` clamp what this
	/// gives: a composer grows a line at a time between its min and max
	/// heights, then scrolls. The lines are counted here, at the width layout
	/// gives the field, so a preset value is never counted at a width the
	/// field does not have yet.
	fn field_size(&mut self, n: NodeId, available: AvailableSpace, zoom: f32) -> gfx::Size {
		let node = &self.doc.nodes[n];
		let textarea = node.tag() == Some(Tag::Textarea);
		let content = node.style.computed.is(P::FieldSizing, K::Content);
		let fixed_width = node.intrinsic.map_or(DEFAULT_INPUT_WIDTH, |s| s.w) * zoom;
		let vertical = style::text_writing_mode(&node.style.computed).is_vertical();
		let physical = |inline, block| {
			if vertical {
				gfx::Size::new(block, inline)
			} else {
				gfx::Size::new(inline, block)
			}
		};
		if !content {
			let height = if textarea {
				self.line_height(n) * TEXTAREA_ROWS
			} else {
				self.input_paragraph(n, None)
			};
			return physical(fixed_width, height);
		}
		let wraps = textarea
			&& matches!(
				style::white_space(&node.style.computed),
				text::WhiteSpace::Normal | text::WhiteSpace::PreWrap
			);
		let wrap = match available {
			_ if !wraps => None,
			AvailableSpace::Definite(width) => Some(width.max(0.0)),
			AvailableSpace::MinContent => Some(0.0),
			AvailableSpace::MaxContent => None,
		};
		let height = self.input_paragraph(n, wrap);
		let width = self.doc.nodes[n]
			.layout
			.data
			.engine
			.input
			.as_ref()
			.map_or(0.0, |field| field.natural);
		physical(quantize(width + FIELD_CARET_ROOM * zoom, self.doc.scale), height)
	}

	/// Height of one line of `n`'s font (resolved `line-height`, at
	/// `LayoutUnit` precision like the paragraph strut).
	pub(super) fn line_height(&mut self, n: NodeId) -> f32 {
		let ts = style::text_style(&self.doc.nodes[n].style.computed);
		let metrics = self.doc.fonts.metrics(&ts);
		quantize(metrics.line_height(ts.line_height, ts.size), self.doc.scale)
	}

	/// Shapes a text field's content (value with preedit, or placeholder),
	/// wrapping at `wrap` (a textarea's content width; `None` for an input
	/// and a textarea whose `white-space` keeps lines whole); returns its
	/// height. A secret field ([`crate::Document::is_secret`]) shapes a mask
	/// per character of its content, its paragraph answering in the
	/// content's offsets. Reuses the shaped content while the field is clean
	/// and the wrap width unchanged.
	fn input_paragraph(&mut self, n: NodeId, wrap: Option<f32>) -> f32 {
		if let Some(field) = &self.doc.nodes[n].layout.data.engine.input
			&& field.wrap == wrap
		{
			return field.line;
		}
		self.lay_field(n, wrap, None)
	}

	/// The width an `<input>`'s line is cut to with an ellipsis: its content
	/// width while `text-overflow: ellipsis` applies and the field is not
	/// focused (a focused field scrolls to its caret instead); `None`
	/// otherwise.
	fn field_cut(&self, n: NodeId) -> Option<f32> {
		let node = &self.doc.nodes[n];
		if node.tag() == Some(Tag::Textarea)
			|| !node.style.computed.is(P::TextOverflow, K::Ellipsis)
			|| self.doc.focused() == Some(n)
		{
			return None;
		}
		let nl = &node.layout;
		let size = if style::text_writing_mode(&node.style.computed).is_vertical() {
			nl.height - nl.border.vertical() - nl.padding.vertical()
		} else {
			nl.width - nl.border.horizontal() - nl.padding.horizontal()
		};
		Some(size.max(0.0))
	}

	/// Lays out text field `n`'s content ([`Self::input_paragraph`]) wrapping
	/// at `wrap`; with `cut`, a line wider than `cut` ends in an ellipsis
	/// there (`text-overflow: ellipsis`, placed by `-stencil-ellipsis-at`).
	/// Stores the result and returns its height.
	fn lay_field(&mut self, n: NodeId, wrap: Option<f32>, cut: Option<f32>) -> f32 {
		let node = &self.doc.nodes[n];
		let field = node.input.field();
		let mut masked = None;
		let (content, style) = if field.value.is_empty() && field.preedit.is_none() {
			let placeholder = node
				.attr(Atom::new("placeholder"))
				.and_then(|v| v.text().map(|t| t.into_owned()))
				.unwrap_or_default();
			let style = node
				.style
				.pseudo
				.placeholder
				.clone()
				.unwrap_or_else(|| Rc::clone(&node.style.computed));
			(placeholder, style)
		} else {
			let mut content = field.value.clone();
			if let Some(preedit) = &field.preedit {
				let at = content.floor_char_boundary(field.caret);
				content.insert_str(at, &preedit.text);
			}
			if self.doc.is_secret(n) {
				let (mask, offsets) = crate::a11y::text::mask(&content);
				content = mask;
				masked = Some(offsets);
			}
			// A trailing line break opens an empty last line for the caret; a
			// space gives it a caret stop (offsets past the value are clamped).
			// Only a textarea's value holds line breaks.
			if content.ends_with('\n') {
				content.push(' ');
			}
			(content, Rc::clone(&node.style.computed))
		};
		let mut para = style::paragraph_style(&node.style.computed);
		// Fields always preserve their value's spaces and break lines at a
		// textarea's `\n`; only a wrapping textarea soft-wraps.
		para.white_space = if wrap.is_some() {
			text::WhiteSpace::PreWrap
		} else {
			text::WhiteSpace::Pre
		};
		para.ellipsis = false;
		// `dir`: right-to-left and mixed values lay out bidirectionally, and
		// `text-align: start` follows the direction.
		let direction = style::direction(self.doc, n);
		style::set_direction(&mut para, &node.style.computed, direction, &content);
		para.span_style.raise = style::text_baseline_shift(&node.style.computed, &mut self.doc.fonts);
		let items =
			[text::InlineItem::Text { text: content, style: style::text_style(&style), span: 0 }];
		let shaped = text::shape(&mut self.doc.fonts, &items, &para);
		let mut paragraph = text::layout_shaped(&mut self.doc.fonts, &shaped, &items, wrap, &para);
		let natural = paragraph.width;
		if let Some(limit) = cut
			&& natural > limit + 1.0 / 64.0
		{
			// Only an overflowing line is laid out at the field's width: an
			// input's line otherwise ignores `text-align` as before.
			para.ellipsis = true;
			paragraph = text::layout_shaped(&mut self.doc.fonts, &shaped, &items, Some(limit), &para);
		}
		if let Some(offsets) = masked {
			let (unit, last) = (crate::a11y::text::MASK.len_utf8(), offsets.len() - 1);
			paragraph.map_offsets(0, |at| offsets[(at / unit).min(last)]);
		}
		let line = if paragraph.lines.is_empty() {
			paragraph.caret(0, 0).2
		} else {
			paragraph.height
		};
		self.doc.nodes[n].layout.data.engine.input =
			Some(Box::new(FieldText { paragraph: Rc::new(paragraph), line, wrap, cut, natural }));
		line
	}

	/// Lays out an absolutely positioned box against a containing block of
	/// padding-box size `cb` (viewport for `position: fixed`); sets its
	/// unrounded layout relative to the containing block's padding-box origin.
	fn place_absolute(&mut self, c: NodeId, cb: gfx::Size, axes: engine::FlowAxes) {
		if axes != engine::FlowAxes::DEFAULT || self.flow_axes(tid(c)).is_vertical() {
			engine::absolute_in_flow(self, tid(c), Size { width: cb.w, height: cb.h }, axes);
			return;
		}
		let cs = computed(self.doc, c);
		let m = edges(&cs, MARGIN, cb.w);
		let b = edges(&cs, BORDER, cb.w);
		let p = edges(&cs, PADDING, cb.w);
		let pb = gfx::Vec2::new(b.horizontal() + p.horizontal(), b.vertical() + p.vertical());
		let border_box = cs.is(P::BoxSizing, K::BorderBox);
		let adjust =
			|v: Option<f32>, axis: usize| v.map(|v| if border_box { v } else { v + pb[axis] });
		let left = cs.px_opt(P::Left, cb.w);
		let right = cs.px_opt(P::Right, cb.w);
		let top = cs.px_opt(P::Top, cb.h);
		let bottom = cs.px_opt(P::Bottom, cb.h);
		let parent = Size { width: Some(cb.w), height: Some(cb.h) };

		let min_w = adjust(cs.px_opt(P::MinWidth, cb.w), 0).unwrap_or(0.0);
		let max_w = adjust(cs.px_opt(P::MaxWidth, cb.w), 0).unwrap_or(f32::INFINITY);
		// `width: max-content`/`min-content` size the box to its content
		// whatever its insets leave: a `left: 50%` box centered by a transform
		// would otherwise shrink to fit half the containing block.
		let intrinsic = if cs.is(P::Width, K::MaxContent) {
			Some(AvailableSpace::MaxContent)
		} else if cs.is(P::Width, K::MinContent) {
			Some(AvailableSpace::MinContent)
		} else {
			None
		};
		let width = intrinsic
			.map(|space| self.intrinsic_width(c, space, parent))
			.or_else(|| adjust(cs.px_opt(P::Width, cb.w), 0))
			.or_else(|| Some(cb.w - left? - right? - m.right - m.left))
			.unwrap_or_else(|| {
				let available = cb.w - left.unwrap_or(0.0) - right.unwrap_or(0.0) - m.right - m.left;
				self.shrink_to_fit(c, Some(available), parent)
			})
			.min(max_w)
			.max(min_w)
			.max(pb[0]);
		let min_h = adjust(cs.px_opt(P::MinHeight, cb.h), 1).unwrap_or(0.0);
		let max_h = adjust(cs.px_opt(P::MaxHeight, cb.h), 1).unwrap_or(f32::INFINITY);
		let height = adjust(cs.px_opt(P::Height, cb.h), 1)
			.or_else(|| Some(cb.h - top? - bottom? - m.top - m.bottom))
			.unwrap_or_else(|| {
				self
					.size_of(c, Some(width), AvailableSpace::Definite(width), parent)
					.size
					.height
			})
			.min(max_h)
			.max(min_h)
			.max(pb[1]);
		let out = self.layout_child(
			tid(c),
			request(
				RunMode::PerformLayout,
				Size { width: Some(width), height: Some(height) },
				parent,
				Size { width: AvailableSpace::Definite(cb.w), height: AvailableSpace::Definite(cb.h) },
			),
			Bfc::Own,
		);
		let x = left
			.map(|l| l + m.left)
			.or_else(|| right.map(|r| cb.w - r - m.right - width))
			.unwrap_or(m.left);
		let y = top
			.map(|t| t + m.top)
			.or_else(|| bottom.map(|bt| cb.h - bt - m.bottom - height))
			.unwrap_or(m.top);
		self.doc.nodes[c].layout.data.unrounded = Layout {
			location:            Point { x, y },
			size:                Size { width, height },
			scrollable_overflow: out.scrollable_overflow,
			border:              Rect {
				top:    b.top,
				right:  b.right,
				bottom: b.bottom,
				left:   b.left,
			},
			padding:             Rect {
				top:    p.top,
				right:  p.right,
				bottom: p.bottom,
				left:   p.left,
			},
			margin:              Rect {
				top:    m.top,
				right:  m.right,
				bottom: m.bottom,
				left:   m.left,
			},
		};
		self.wrote(tid(c));
	}

	/// Writes output for box `n` and its subtree. The subtree is skipped
	/// when its output from an earlier pass stands: `n` had a box, nothing
	/// inside it was invalidated or laid out this pass ([`BoxData::inner`]) and
	/// it holds no out-of-flow boxes ([`BoxData::escapes`]).
	fn emit_box(&mut self, n: NodeId, parent: Option<NodeId>, offset: gfx::Vec2) {
		let data = &self.doc.nodes[n].layout.data;
		let l = data.unrounded;
		let kind = data.kind;
		let x = quantize(l.location.x + offset.x, self.doc.scale);
		let y = quantize(l.location.y + offset.y, self.doc.scale);
		let width = quantize(l.size.width, self.doc.scale);
		let height = quantize(l.size.height, self.doc.scale);
		let border = gfx::Insets::new(l.border.top, l.border.right, l.border.bottom, l.border.left);
		let padding = self.doc.virtuals.get(&n).map_or_else(
			|| gfx::Insets::new(l.padding.top, l.padding.right, l.padding.bottom, l.padding.left),
			|v| v.css_padding(),
		);
		let margin = gfx::Insets::new(l.margin.top, l.margin.right, l.margin.bottom, l.margin.left);
		let client = [width - border.horizontal(), height - border.vertical()];
		let overflow = l.scrollable_overflow;
		let (scroll_width, mut scroll_height) =
			(overflow.right.max(client[0]), overflow.bottom.max(client[1]));
		let clips = &data.style.overflow;
		if matches!(kind, Kind::Block | Kind::Flex | Kind::Grid)
			&& (clips.x.is_scroll_container() || clips.y.is_scroll_container())
			&& self.doc.virtuals.get(&n).is_none_or(|v| v.axis() != 1)
		{
			scroll_height = scroll_height.max(self.flow_end(n) - border.top + padding.bottom);
		}
		let scroll_width = quantize(scroll_width, self.doc.scale);
		let scroll_height = quantize(scroll_height, self.doc.scale);
		let nl = &self.doc.nodes[n].layout;
		let had_box = nl.has_box;
		let old_scroll_extent = [nl.scroll_width, nl.scroll_height];
		let from_right = nl
			.inline
			.as_ref()
			.filter(|inline| inline.paragraph.writing_mode == text::WritingMode::VerticalRl)
			.map_or(0.0, |_| {
				(nl.scroll_width - (nl.width - nl.border.horizontal()) - self.doc.nodes[n].scroll.x)
					.max(0.0)
			});
		let changed = !had_box
			|| nl.x != x
			|| nl.y != y
			|| nl.width != width
			|| nl.height != height
			|| nl.parent != parent
			|| nl.border != border
			|| nl.padding != padding
			|| nl.margin != margin;
		let hover = if changed && had_box && self.doc.input.tracks_hover() {
			crate::paint::hover_bounds(self.doc, n)
		} else {
			None
		};
		let nl = &mut self.doc.nodes[n].layout;
		nl.x = x;
		nl.y = y;
		nl.width = width;
		nl.height = height;
		nl.border = border;
		nl.padding = padding;
		nl.margin = margin;
		nl.scroll_width = scroll_width;
		nl.scroll_height = scroll_height;
		let was_boxed = nl.has_box;
		nl.has_box = true;
		nl.parent = parent;
		nl.data.visible = true;
		if !was_boxed && self.doc.anim.has_scroll_linked() {
			self.doc.anim.invalidate_scroll_resolution();
		}
		if changed {
			let bounds = hover.and_then(|before| {
				crate::paint::hover_bounds(self.doc, n).map(|after| before.union(&after))
			});
			self.doc.mark_moved_within(n, bounds);
		}
		let node = &mut self.doc.nodes[n];
		if kind != Kind::Skipped && remembers(&node.style.computed) {
			let remembered = gfx::Vec2::from(client) - gfx::Vec2::from(padding.size());
			node.visibility.remembered = Some(gfx::Size::from(remembered));
		}

		if kind == Kind::Input {
			self.emit_input(n, from_right);
		}
		// Textareas replace the generic overflow with their paragraph extent.
		// Compare the final value: scrollbar presence can change while the
		// port's position and size stay identical. Replay its geometry, but
		// invalidate hover inside its clip, not as if the port itself moved.
		let nl = &self.doc.nodes[n].layout;
		let overflow_changed = old_scroll_extent != [nl.scroll_width, nl.scroll_height];
		if changed || overflow_changed {
			self.doc.changed_layout(n);
		}
		if !changed && overflow_changed {
			self.doc.moved(n);
			self.doc.input.moved_inside(n);
			self.doc.mark_repaint(n);
		}
		// An anchored container's offset is the anchor's to move, then
		// clamp ([`crate::anchor::adjust`]): clamping first would move it
		// twice for one change, and stop its glide. An unscrolled box has
		// nothing to clamp.
		if self.doc.nodes[n].scroll != gfx::Vec2::ZERO
			&& !self
				.doc
				.anchors
				.get(&n)
				.is_some_and(crate::anchor::Anchor::holds)
		{
			self.doc.clamp_scroll_offset(n);
		}
		self.doc.flush_times.emitted += 1;
		#[cfg(feature = "inspect")]
		if let Some(trace) = &mut self.doc.work_trace {
			trace.emitted.push(n);
		}
		let data = &self.doc.nodes[n].layout.data;
		if had_box && data.inner != self.doc.layout.pass && !data.escapes {
			return;
		}
		let outer = std::mem::take(&mut self.escapes);

		// The node is an IFC root when its only in-flow content is one anonymous
		// box.
		let own_ifc = kind == Kind::Block
			&& data.anons.len() == 1
			&& data.children.iter().all(|&c| match decode(c) {
				Ref::Anon(_) => true,
				Ref::Node(c) => self.doc.nodes[c].layout.data.absolute,
			});
		let mut ifcs = if own_ifc {
			Ifcs::Own(self.doc.nodes[n].layout.inline.take())
		} else {
			Ifcs::Anonymous(std::mem::take(&mut self.doc.nodes[n].layout.anonymous))
		};
		if kind != Kind::Input && !own_ifc && self.doc.nodes[n].layout.inline.take().is_some() {
			self.doc.nodes[n].layout.inline_changed();
			self.doc.changed_layout(n);
		}
		let button = self.doc.nodes[n].tag() == Some(Tag::Button);
		let shift = if kind == Kind::Block && button {
			self.button_shift(n)
		} else {
			0.0
		};
		// Nothing inside `n` was restyled, rebuilt or marked for layout this
		// pass, and it had a box: its inline content stands as last emitted.
		let settled = {
			let pass = self.doc.layout.pass;
			let data = &self.doc.nodes[n].layout.data;
			had_box && data.built != pass && data.stamp != pass
		};
		let mut ifc_index = 0;
		let count = self.doc.nodes[n].layout.data.children.len();
		for i in 0..count {
			let c = self.doc.nodes[n].layout.data.children[i];
			match decode(c) {
				Ref::Node(c) => {
					if !button && self.stands(c, n) {
						continue;
					}
					let dy = if self.doc.nodes[c].layout.data.absolute {
						0.0
					} else {
						shift
					};
					self.emit_box(c, Some(n), gfx::Vec2::new(0.0, dy));
				},
				Ref::Anon(k) => {
					self.emit_anon(n, k, &mut ifcs, ifc_index, shift, settled);
					ifc_index += 1;
				},
			}
		}
		if ifcs.len() > ifc_index {
			self.doc.nodes[n].layout.inline_changed();
			self.doc.changed_layout(n);
		}
		ifcs.truncate(ifc_index);
		match ifcs {
			Ifcs::Own(inline) => {
				let layout = &mut self.doc.nodes[n].layout;
				layout.inline = inline;
				if !layout.anonymous.is_empty() {
					layout.anonymous.clear();
					layout.inline_changed();
				}
			},
			Ifcs::Anonymous(anonymous) => self.doc.nodes[n].layout.anonymous = anonymous,
		}

		let root = self.doc.root();
		let count = self.doc.nodes[n].layout.data.out_of_flow.len();
		for i in 0..count {
			let c = self.doc.nodes[n].layout.data.out_of_flow[i];
			if self.doc.nodes[c].layout.data.kind == Kind::Marker {
				self.place_marker(n, c);
			} else if self.doc.has_layer_anchor(c) {
				// Final anchor placement waits until every reference box is
				// current.
				self.escapes = true;
			} else {
				let (cb, size, origin) = self.containing_block(c, root);
				self.place_absolute(c, size, self.flow_axes(tid(cb)));
				self.emit_box(c, Some(cb), origin);
				self.escapes = true;
			}
		}
		// The children without boxes change only with `n`'s rebuild (a child
		// list change, or a child or one past `display: contents`
		// re-converted): else they stand as `n`'s last emission marked them.
		if !had_box || self.doc.nodes[n].layout.data.built == self.doc.layout.pass {
			self.hide_unboxed(n, n);
		}
		let escapes = std::mem::replace(&mut self.escapes, outer);
		self.doc.nodes[n].layout.data.escapes = escapes;
		self.escapes |= escapes;
	}

	/// Whether the output of in-flow or contained box `c` of `parent` (not
	/// a button, which shifts its content) stands as the last pass emitted
	/// it: it had a box there, its unrounded layout was not changed
	/// ([`BoxData::written`]) nor anything inside it ([`BoxData::inner`])
	/// this pass, and it holds no out-of-flow boxes, text field or virtual
	/// items, whose output reads more than that. Its parent then skips it,
	/// so moving one child of a box does not emit every sibling again.
	fn stands(&self, c: NodeId, parent: NodeId) -> bool {
		let pass = self.doc.layout.pass;
		let l = &self.doc.nodes[c].layout;
		let d = &l.data;
		l.has_box
			&& l.parent == Some(parent)
			&& d.written != pass
			&& d.inner != pass
			&& d.stamp != pass
			&& !d.escapes
			&& d.kind != Kind::Input
			&& !self.doc.virtuals.contains_key(&c)
	}

	/// The containing block of out-of-flow box `c`: the box its layout is
	/// relative to, its padding-box size and that padding box's origin in the
	/// box's border box. The viewport (at `root`) for `position: fixed` and
	/// for absolute boxes without a positioned ancestor, else the nearest
	/// positioned or transformed ancestor, however deep.
	fn containing_block(&self, c: NodeId, root: NodeId) -> (NodeId, gfx::Size, gfx::Vec2) {
		let viewport = (root, self.doc.viewport, gfx::Vec2::ZERO);
		if self.doc.nodes[c].layout.data.fixed {
			return viewport;
		}
		let Some(a) = self
			.doc
			.ancestors(c)
			.find(|&a| establishes_containing_block(self.doc, a))
		else {
			return viewport;
		};
		let l = &self.doc.nodes[a].layout.data.unrounded;
		let size = gfx::Size::new(
			l.size.width - l.border.left - l.border.right,
			l.size.height - l.border.top - l.border.bottom,
		);
		(a, size, gfx::Vec2::new(l.border.left, l.border.top))
	}

	/// Block-end of block container `n`'s in-flow content from its border-box
	/// top, including every child's block-end margin and empty boxes (Chrome's
	/// scrollable overflow; the engine drops zero-size boxes and end margins).
	fn flow_end(&self, n: NodeId) -> f32 {
		let data = &self.doc.nodes[n].layout.data;
		if let Some(virtuals) = self.doc.virtuals.get(&n)
			&& virtuals.axis() == 1
		{
			return data.unrounded.border.top + data.unrounded.padding.top + virtuals.extent();
		}
		let mut end = 0.0f32;
		for &c in &data.children {
			let l = match decode(c) {
				Ref::Node(c) => {
					let d = &self.doc.nodes[c].layout.data;
					if d.absolute {
						continue;
					}
					let l = &d.unrounded;
					// A last child's end margin collapsing through its parent's end.
					let open_end = d.kind == Kind::Block
						&& l.padding.bottom + l.border.bottom == 0.0
						&& !d.style.overflow.x.is_scroll_container()
						&& !d.style.overflow.y.is_scroll_container();
					if open_end {
						end = end.max(l.location.y + self.flow_end(c));
					}
					l
				},
				Ref::Anon(k) => &self.doc.layout.anon[k].layout,
			};
			end = end.max(l.location.y + l.size.height + l.margin.bottom);
		}
		end
	}

	/// Chrome lays out a block-level `<button>`'s content in an anonymous block
	/// centered on the block axis: the downward shift of its in-flow content.
	fn button_shift(&self, n: NodeId) -> f32 {
		let data = &self.doc.nodes[n].layout.data;
		let l = &data.unrounded;
		let top = l.border.top + l.padding.top;
		let content_box = l.size.height - top - l.border.bottom - l.padding.bottom;
		let mut bottom = top;
		for &c in &data.children {
			let child = match decode(c) {
				Ref::Node(c) if self.doc.nodes[c].layout.data.absolute => continue,
				Ref::Node(c) => &self.doc.nodes[c].layout.data.unrounded,
				Ref::Anon(k) => &self.doc.layout.anon[k].layout,
			};
			bottom = bottom.max(child.location.y + child.size.height + child.margin.bottom);
		}
		((content_box - (bottom - top)) * 0.5).max(0.0)
	}

	/// Output for one anonymous box of `owner`; `ifcs[index]` is the previous
	/// layout at this position, kept only when it laid out this box's spans (a
	/// removed sibling run shifts indices; rebuilt nodes shape the same
	/// paragraph under new ids). With `owner`'s content `settled` (nothing in
	/// it changed this pass), a kept layout leaves its nodes as the last pass
	/// emitted them, unless atomic boxes or floats among them, whose own
	/// output may have changed, need emitting.
	fn emit_anon(
		&mut self,
		owner: NodeId,
		k: AnonKey,
		ifcs: &mut Ifcs,
		index: usize,
		shift: f32,
		settled: bool,
	) {
		let a = &mut self.doc.layout.anon[k];
		let origin = gfx::Vec2::new(
			quantize(a.layout.location.x, self.doc.scale),
			quantize(a.layout.location.y + shift, self.doc.scale),
		);
		let old = ifcs.get(index);
		let paragraph = a.paragraph.get_or_insert_default();
		let same_spans = old.is_some_and(|old| old.spans == a.spans);
		let text_changed = !same_spans || old.is_none_or(|old| !old.has_paragraph(paragraph));
		let same_nodes = same_spans && old.is_some_and(|old| old.elements == a.elements);
		let same_content = !text_changed && same_nodes;
		let moved = same_content && old.is_some_and(|old| old.origin != origin);
		let mut changed = false;
		if moved {
			// The same lines elsewhere: their fragments stand, at the new origin.
			if let Some(ifc) = ifcs.get_mut(index) {
				ifc.origin = origin;
			}
			changed = true;
			self.doc.nodes[owner].layout.inline_changed();
			self.doc.mark_moved(owner);
			self.doc.changed_layout(owner);
		} else if !same_content {
			if same_nodes && let Some(ifc) = ifcs.get_mut(index) {
				changed = ifc.reflow(Rc::clone(paragraph), origin);
			} else {
				let ifc =
					InlineLayout::new(Rc::clone(paragraph), a.spans.clone(), origin, a.elements.clone());
				ifcs.set(index, ifc);
				changed = true;
			}
			self.doc.nodes[owner].layout.inline_changed();
			if changed {
				self.doc.mark_moved(owner);
				self.doc.changed_layout(owner);
			} else {
				self.doc.mark_repaint(owner);
			}
		}
		if settled && same_content && !moved && !self.doc.layout.anon[k].holds_boxes() {
			return;
		}
		let text_revision = text_changed.then(|| self.doc.changed_text(owner));
		let index = u32::try_from(index).expect("IFC count fits u32");
		let count = self.doc.layout.anon[k].children.len();
		for i in 0..count {
			let c = self.doc.layout.anon[k].children[i];
			self.emit_inline(c, owner, index, origin, changed, text_revision);
		}
	}

	/// Output for inline-level content of the IFC owned by `owner` at `index`
	/// among its formatting contexts ([`super::NodeLayout`]'s `ifc`).
	fn emit_inline(
		&mut self,
		c: NodeId,
		owner: NodeId,
		index: u32,
		origin: gfx::Vec2,
		changed: bool,
		text_revision: Option<u64>,
	) {
		self.doc.nodes[c].layout.ifc = index;
		let data = &self.doc.nodes[c].layout.data;
		let (kind, absolute, placed) = (data.kind, data.absolute, data.placed);
		match kind {
			Kind::Text | Kind::Inline | Kind::Contents => {
				if let Some(revision) = text_revision {
					self.doc.stamp_text(c, revision);
				}
				let nl = &mut self.doc.nodes[c].layout;
				if changed || !nl.data.visible || nl.has_box || nl.parent != Some(owner) {
					let was_boxed = nl.has_box;
					nl.has_box = false;
					nl.parent = Some(owner);
					if was_boxed && self.doc.anim.has_scroll_linked() {
						self.doc.anim.invalidate_scroll_resolution();
					}
					self.doc.mark_moved(c);
					self.doc.changed_layout(c);
				}
				let nl = &mut self.doc.nodes[c].layout;
				nl.x = 0.0;
				nl.y = 0.0;
				nl.width = 0.0;
				nl.height = 0.0;
				nl.data.visible = true;
				let count = self.doc.nodes[c].children.len();
				for i in 0..count {
					let child = self.doc.nodes[c].children[i];
					self.emit_inline(child, owner, index, origin, changed, text_revision);
				}
			},
			Kind::Hidden | Kind::Marker => self.hide(c),
			_ if absolute => {},
			_ if placed => self.emit_box(c, Some(owner), origin),
			_ => self.hide(c),
		}
	}

	/// Publishes a text field's paragraph: an input's line centered vertically
	/// in its content box, a textarea's text from the content-box top, wrapped
	/// at its content width unless `white-space: pre` or `nowrap` keeps its
	/// lines whole, which then scroll sideways (see [`Tree::emit_textarea`]).
	fn emit_input(&mut self, n: NodeId, from_right: f32) {
		let textarea = self.doc.nodes[n].tag() == Some(Tag::Textarea);
		if textarea {
			let node = &self.doc.nodes[n];
			let wraps = matches!(
				style::white_space(&node.style.computed),
				text::WhiteSpace::Normal | text::WhiteSpace::PreWrap
			);
			let nl = &node.layout;
			let inline = if style::text_writing_mode(&node.style.computed).is_vertical() {
				nl.height - nl.border.vertical() - nl.padding.vertical()
			} else {
				nl.width - nl.border.horizontal() - nl.padding.horizontal()
			};
			self.input_paragraph(n, wraps.then_some(inline.max(0.0)));
		} else {
			// An unfocused input under `text-overflow: ellipsis` shows its
			// line cut at its width; a focused one scrolls it whole.
			let cut = self.field_cut(n);
			let current = self.doc.nodes[n]
				.layout
				.data
				.engine
				.input
				.as_ref()
				.map(|field| field.cut);
			if current != Some(cut) {
				self.lay_field(n, None, cut);
			}
		}
		let nl = &self.doc.nodes[n].layout;
		let Some(field) = &nl.data.engine.input else {
			return;
		};
		let paragraph = &field.paragraph;
		let content_width = nl.width - nl.border.horizontal() - nl.padding.horizontal();
		let content_height = nl.height - nl.border.vertical() - nl.padding.vertical();
		let mut origin =
			gfx::Vec2::new(nl.border.left + nl.padding.left, nl.border.top + nl.padding.top);
		match paragraph.writing_mode {
			text::WritingMode::HorizontalTb if !textarea => {
				origin.y += ((content_height - field.line) * 0.5).max(0.0);
			},
			text::WritingMode::VerticalRl if textarea => {
				origin.x += (content_width - field.line).max(0.0);
			},
			mode if mode.is_vertical() && !textarea => {
				origin.x += ((content_width - field.line) * 0.5).max(0.0);
			},
			_ => {},
		}
		let same = nl
			.inline
			.as_ref()
			.is_some_and(|old| old.origin == origin && old.has_paragraph(paragraph));
		if !same {
			let ifc = InlineLayout::new(Rc::clone(paragraph), vec![n], origin, Vec::new());
			let layout = &mut self.doc.nodes[n].layout;
			layout.inline = Some(Box::new(ifc));
			layout.inline_changed();
			self.doc.mark_moved(n);
			self.doc.changed_layout(n);
		}
		if textarea {
			self.emit_textarea(n, from_right);
		}
	}

	/// Sets a textarea's scrollable extent to its text plus padding (content
	/// overflowing the box scrolls, like `overflow: auto`); [`Self::emit_box`]
	/// clamps its scroll offset into it.
	fn emit_textarea(&mut self, n: NodeId, from_right: f32) {
		let nl = &mut self.doc.nodes[n].layout;
		let Some(field) = &nl.data.engine.input else {
			return;
		};
		let p = &field.paragraph;
		let text = if p.writing_mode.is_vertical() {
			[p.height, p.width]
		} else {
			[p.width, p.height]
		};
		let client = [nl.width - nl.border.horizontal(), nl.height - nl.border.vertical()];
		nl.scroll_width =
			quantize((nl.padding.left + text[0] + nl.padding.right).max(client[0]), self.doc.scale);
		nl.scroll_height =
			quantize((nl.padding.top + text[1] + nl.padding.bottom).max(client[1]), self.doc.scale);
		if p.writing_mode == text::WritingMode::VerticalRl {
			// A newly laid-out field shows its first column, at the right;
			// reflow keeps the same distance from that block-start edge.
			let x = (nl.scroll_width - client[0] - from_right).max(0.0);
			let y = self.doc.nodes[n].scroll.y;
			self.doc.set_scroll_offset(n, x, y);
		}
	}

	/// Marks DOM children of `n` (through `display: contents`) that generate no
	/// box.
	fn hide_unboxed(&mut self, n: NodeId, owner: NodeId) {
		let count = self.doc.nodes[n].children.len();
		for i in 0..count {
			let c = self.doc.nodes[n].children[i];
			match self.doc.nodes[c].layout.data.kind {
				Kind::Hidden => self.hide(c),
				Kind::Contents => {
					let nl = &mut self.doc.nodes[c].layout;
					let was_boxed = nl.has_box;
					let changed = was_boxed || nl.parent != Some(owner) || !nl.data.visible;
					nl.has_box = false;
					nl.parent = Some(owner);
					nl.data.visible = true;
					if was_boxed && self.doc.anim.has_scroll_linked() {
						self.doc.anim.invalidate_scroll_resolution();
					}
					if changed {
						self.doc.changed_layout(c);
					}
					self.hide_unboxed(c, owner);
				},
				_ => {},
			}
		}
	}

	/// Marks `n`'s subtree as not rendered.
	fn hide(&mut self, n: NodeId) {
		let nl = &mut self.doc.nodes[n].layout;
		if !nl.data.visible && !nl.has_box {
			return;
		}
		let was_boxed = nl.has_box;
		nl.data.visible = false;
		nl.has_box = false;
		if nl.inline.take().is_some() || !nl.anonymous.is_empty() {
			nl.anonymous.clear();
			nl.inline_changed();
		}
		if was_boxed && self.doc.anim.has_scroll_linked() {
			self.doc.anim.invalidate_scroll_resolution();
		}
		self.doc.mark_moved(n);
		self.doc.changed_layout(n);
		let count = self.doc.nodes[n].children.len();
		for i in 0..count {
			let c = self.doc.nodes[n].children[i];
			self.hide(c);
		}
	}

	/// `item`'s outside `::marker`, placed after its flow.
	fn marker(&self, item: NodeId) -> Option<NodeId> {
		let nodes = &self.doc.nodes;
		let out_of_flow = &nodes[item].layout.data.out_of_flow;
		out_of_flow
			.iter()
			.copied()
			.find(|&c| nodes[c].layout.data.kind == Kind::Marker)
	}

	/// `marker`'s text on one line in its style, and the text node holding
	/// it: what [`Self::place_marker`] draws and block layout makes room for
	/// ([`LayoutTree::marker_line`]).
	fn marker_text(&mut self, marker: NodeId) -> (text::Paragraph, NodeId) {
		let mut content = String::new();
		let mut span = marker;
		for &c in &self.doc.nodes[marker].children {
			if let NodeKind::Text(t) = &self.doc.nodes[c].kind {
				if content.is_empty() {
					span = c;
				}
				content.push_str(t);
			}
		}
		let cs = computed(self.doc, marker);
		let mut para = style::paragraph_style(&cs);
		para.white_space = text::WhiteSpace::Pre;
		para.ellipsis = false;
		para.align = text::Align::Left;
		para.span_style.raise = style::text_baseline_shift(&cs, &mut self.doc.fonts);
		let items =
			[text::InlineItem::Text { text: content, style: style::text_style(&cs), span: 0 }];
		(text::layout(&mut self.doc.fonts, &items, None, &para), span)
	}

	/// Where `item`'s outside marker sits: its first baseline, else the
	/// marker line's baseline at the top of its content box (block layout
	/// made room for either), given that line's baseline `own`.
	fn marker_baseline(&self, item: NodeId, own: f32) -> f32 {
		let il = &self.doc.nodes[item].layout;
		il.data.baseline.unwrap_or_else(|| {
			let mode = style::text_writing_mode(&self.doc.nodes[item].style.computed);
			own + match mode {
				text::WritingMode::HorizontalTb => il.border.top + il.padding.top,
				text::WritingMode::VerticalRl => il.border.right + il.padding.right,
				text::WritingMode::VerticalLr => il.border.left + il.padding.left,
			}
		})
	}

	/// Positions an outside `::marker` to the left of the list item's content
	/// box, on the item's first baseline.
	fn place_marker(&mut self, item: NodeId, marker: NodeId) {
		let cs = computed(self.doc, marker);
		let shape = match cs.keyword(P::ListStyleType) {
			Some(K::Disc) => Some(SymbolShape::Disc),
			Some(K::Circle) => Some(SymbolShape::Circle),
			Some(K::Square) => Some(SymbolShape::Square),
			_ => None,
		};
		let (paragraph, span) = self.marker_text(marker);
		let own_baseline = paragraph.lines.first().map_or_default(|l| l.baseline);
		if let Some(shape) = shape {
			self.place_symbol_marker(item, marker, &cs, shape, own_baseline);
			return;
		}
		let il = &self.doc.nodes[item].layout;
		let mode = paragraph.writing_mode;
		let baseline = self.marker_baseline(item, own_baseline);
		let before = if mode.is_vertical() {
			if paragraph.is_rtl() {
				il.height - il.border.bottom - il.padding.bottom
			} else {
				il.border.top + il.padding.top - paragraph.width
			}
		} else {
			il.border.left + il.padding.left - paragraph.width
		};
		let r = mode.physical_rect(
			gfx::Rect::new(before, baseline - own_baseline, paragraph.width, paragraph.height),
			il.width,
		);
		let rect = [r.x, r.y, r.w, r.h].map(|v| quantize(v, self.doc.scale));
		let ml = &mut self.doc.nodes[marker].layout;
		let text_changed = ml
			.inline
			.as_ref()
			.is_none_or(|old| old.spans != [span] || *old.paragraph != paragraph);
		let changed = !ml.has_box
			|| ml.parent != Some(item)
			|| [ml.x, ml.y, ml.width, ml.height] != rect
			|| ml.symbol.is_some()
			|| text_changed;
		[ml.x, ml.y, ml.width, ml.height] = rect;
		ml.border = gfx::Insets::ZERO;
		ml.padding = gfx::Insets::ZERO;
		ml.has_box = true;
		ml.parent = Some(item);
		ml.data.visible = true;
		if text_changed {
			ml.inline = Some(Box::new(InlineLayout::new(
				Rc::new(paragraph),
				vec![span],
				gfx::Vec2::ZERO,
				Vec::new(),
			)));
			ml.inline_changed();
		}
		ml.symbol = None;
		if changed {
			self.doc.changed_layout(marker);
		}
		self.doc.mark_paint(marker);
		self.mark_marker_text(marker);
	}

	/// Places a `disc`/`circle`/`square` outside marker like Blink's symbol
	/// markers (`list_marker.cc`): sized from the ascent of the marker's
	/// primary font in whole device px, its box `offset + 7 + 1` px left of the
	/// padding box (`kCMarkerPaddingPx`), its top at the first line's text top;
	/// `own` is the baseline of the marker's line ([`Self::marker_baseline`]).
	fn place_symbol_marker(
		&mut self,
		item: NodeId,
		marker: NodeId,
		cs: &ComputedStyle,
		shape: SymbolShape,
		own: f32,
	) {
		let metrics = self.doc.fonts.metrics(&style::text_style(cs));
		// Blink sizes the symbol in whole layout px: device px under
		// zoom-for-DSF.
		let scale = self.doc.scale;
		let px = |v: i32| v as f32 / scale;
		let ascent = (metrics.ascent * scale).round() as i32;
		let offset = ascent * 2 / 3;
		let bullet = (offset + 1) / 2;
		let width = px(bullet) + 2.0;
		let il = &self.doc.nodes[item].layout;
		// Measured against Chrome: the marker hangs off the padding box, not the
		// content box.
		let mode = style::text_writing_mode(cs);
		let hanging = px(offset) + (MARKER_PADDING + 1) as f32;
		let before = if mode.is_vertical() {
			if cs.writing_axes().1 == K::Rtl {
				il.height - il.border.bottom + hanging - width
			} else {
				il.border.top - hanging
			}
		} else {
			il.border.left - hanging
		};
		let baseline = self.marker_baseline(item, own);
		let height = metrics.ascent + metrics.descent;
		let over = if mode.is_vertical() {
			height * 0.5
		} else {
			metrics.ascent
		};
		let r = mode.physical_rect(gfx::Rect::new(before, baseline - over, width, height), il.width);
		let rect = [quantize(r.x, scale), quantize(r.y, scale), r.w, r.h];
		let symbol = MarkerSymbol {
			shape,
			rect: mode.physical_rect(
				gfx::Rect::new(1.0, px(3 * (ascent - offset) / 2), px(bullet), px(bullet)),
				height,
			),
		};
		let ml = &mut self.doc.nodes[marker].layout;
		let changed = !ml.has_box
			|| ml.parent != Some(item)
			|| [ml.x, ml.y, ml.width, ml.height] != rect
			|| ml.symbol != Some(symbol);
		[ml.x, ml.y, ml.width, ml.height] = rect;
		ml.border = gfx::Insets::ZERO;
		ml.padding = gfx::Insets::ZERO;
		ml.has_box = true;
		ml.parent = Some(item);
		ml.data.visible = true;
		if ml.inline.take().is_some() {
			ml.inline_changed();
		}
		ml.symbol = Some(symbol);
		if changed {
			self.doc.changed_layout(marker);
		}
		self.doc.mark_paint(marker);
		self.mark_marker_text(marker);
	}

	/// Marks a marker's text children as box-less content of the marker.
	fn mark_marker_text(&mut self, marker: NodeId) {
		let count = self.doc.nodes[marker].children.len();
		for i in 0..count {
			let c = self.doc.nodes[marker].children[i];
			let cl = &mut self.doc.nodes[c].layout;
			let changed = cl.has_box || cl.parent != Some(marker) || !cl.data.visible;
			cl.has_box = false;
			cl.parent = Some(marker);
			cl.ifc = 0;
			cl.data.visible = true;
			if changed {
				self.doc.changed_layout(c);
			}
		}
	}
}

/// CSS 2.1 §10.4's constraint table for a replaced element whose width and
/// height are both auto: natural size under `[min, max]` limits per axis,
/// keeping the ratio where the table does.
fn constrain(natural: gfx::Size, wl: [f32; 2], hl: [f32; 2]) -> gfx::Size {
	let (w, h) = (natural.w, natural.h);
	let ([min_w, max_w], [min_h, max_h]) = (wl, hl);
	let over_w = w > max_w;
	let under_w = w < min_w;
	let over_h = h > max_h;
	let under_h = h < min_h;
	match (over_w, under_w, over_h, under_h) {
		(true, _, true, _) => {
			if max_w / w <= max_h / h {
				gfx::Size::new(max_w, (max_w * h / w).max(min_h))
			} else {
				gfx::Size::new((max_h * w / h).max(min_w), max_h)
			}
		},
		(_, true, _, true) => {
			if min_w / w <= min_h / h {
				gfx::Size::new((min_h * w / h).min(max_w), min_h)
			} else {
				gfx::Size::new(min_w, (min_w * h / w).min(max_h))
			}
		},
		(_, true, true, _) => gfx::Size::new(min_w, max_h),
		(true, _, _, true) => gfx::Size::new(max_w, min_h),
		(true, ..) => gfx::Size::new(max_w, (max_w * h / w).max(min_h)),
		(_, true, ..) => gfx::Size::new(min_w, (min_w * h / w).min(max_h)),
		(_, _, true, _) => gfx::Size::new((max_h * w / h).max(min_w), max_h),
		(_, _, _, true) => gfx::Size::new((min_h * w / h).min(max_w), min_h),
		_ => natural,
	}
}

/// Blink's `kCMarkerPaddingPx`: gap between an outside symbol marker and the
/// content box.
const MARKER_PADDING: i32 = 7;

/// Default content width of a text field without CSS width (Chrome's
/// `size=20` at the UA font is about this wide).
const DEFAULT_INPUT_WIDTH: f32 = 150.0;

/// Lines of text a textarea without CSS height shows (Chrome's `rows=2`).
const TEXTAREA_ROWS: f32 = 2.0;

/// Room a content-sized field (`field-sizing: content`) keeps past its
/// text for the caret at its end, in CSS px (the caret's width).
const FIELD_CARET_ROOM: f32 = 1.0;

impl LayoutTree for Tree<'_> {
	fn children(&self, id: engine::NodeId) -> &[engine::NodeId] {
		match decode(id) {
			Ref::Node(n) => &self.doc.nodes[n].layout.data.children,
			Ref::Anon(_) => &[],
		}
	}

	fn style(&self, id: engine::NodeId) -> &Style {
		match decode(id) {
			Ref::Node(n) => &self.doc.nodes[n].layout.data.style,
			// Initial values, `display: block`.
			Ref::Anon(_) => &EMPTY.0.style,
		}
	}

	fn flow_axes(&self, id: engine::NodeId) -> engine::FlowAxes {
		let n = match decode(id) {
			Ref::Node(n) => n,
			Ref::Anon(k) => self.doc.layout.anon[k].holder,
		};
		self.doc.nodes[n].layout.data.style.flow
	}

	fn viewport_size(&self) -> Size<Option<f32>> {
		let viewport = self.doc.viewport;
		Size { width: Some(viewport.w), height: Some(viewport.h) }
	}

	fn calc(&self, calc: engine::Calc, basis: f32) -> f32 {
		convert::resolve_calc(self.doc.layout.calcs.get(calc), basis, self.doc.viewport)
	}

	fn set_layout(&mut self, id: engine::NodeId, layout: &Layout) {
		let mut next = *layout;
		if let Some((parent, top)) = self.rows
			&& let Ref::Node(c) = decode(id)
			&& self.doc.nodes[c].parent == Some(parent)
			&& !self.doc.nodes[c].layout.data.absolute
			&& !matches!(
				self.doc.nodes[c].layout.data.kind,
				Kind::Hidden | Kind::Inline | Kind::Text | Kind::Contents
			) {
			next.location.y = top + self.doc.virtuals[&parent].row_top(c) + next.margin.top;
		}
		let slot = self.layout_mut(id);
		let same = *slot == next;
		*slot = next;
		if same {
			self.rewrote(id);
		} else {
			self.wrote(id);
		}
	}

	fn layout_child(
		&mut self,
		id: engine::NodeId,
		input: LayoutInput,
		bfc: Bfc<'_>,
	) -> LayoutOutput {
		if self.flow_axes(id) == engine::FlowAxes::DEFAULT {
			self.dispatch(id, input, bfc)
		} else {
			engine::child_in_flow(self, id, input, bfc, engine::FlowAxes::DEFAULT)
		}
	}

	fn layout_physical(
		&mut self,
		id: engine::NodeId,
		input: LayoutInput,
		bfc: Bfc<'_>,
	) -> LayoutOutput {
		self.dispatch(id, input, bfc)
	}

	fn clear_cache(&mut self, id: engine::NodeId) {
		self.cache_mut(id).clear();
	}

	fn marker_line(&mut self, id: engine::NodeId) -> Option<MarkerLine> {
		let Ref::Node(n) = decode(id) else {
			return None;
		};
		let marker = self.marker(n)?;
		let (paragraph, _) = self.marker_text(marker);
		let baseline = paragraph.lines.first().map_or_default(|l| l.baseline);
		Some(MarkerLine { height: paragraph.height, baseline })
	}
}

// ---------------------------------------------------------------------------
// Dirty processing and structure

/// Classifies a node: (kind, atomic inline-level, absolute, fixed).
/// `-webkit-box` is a block container (its vertical, line-clamped form).
fn classify(doc: &Document, n: NodeId) -> (Kind, bool, bool, bool) {
	let node = &doc.nodes[n];
	if node.is_text() {
		return (Kind::Text, false, false, false);
	}
	let cs = &node.style.computed;
	let display = cs.keyword(P::Display).unwrap_or(K::Inline);
	if display == K::None {
		return (Kind::Hidden, false, false, false);
	}
	let fixed = cs.is(P::Position, K::Fixed) || doc.has_layer_anchor(n);
	let absolute = fixed || cs.is(P::Position, K::Absolute);
	if node.pseudo == Some(PseudoElement::Marker) && !cs.is(P::ListStylePosition, K::Inside) {
		return (Kind::Marker, false, false, false);
	}
	let inline_level = !absolute
		&& matches!(
			display,
			K::Inline | K::InlineBlock | K::InlineFlex | K::InlineGrid | K::WebkitInlineBox
		);
	let kind = match node.tag() {
		Some(Tag::Input | Tag::Textarea) => Kind::Input,
		Some(Tag::Img | Tag::Svg) => Kind::Leaf,
		_ => match display {
			K::Contents => Kind::Contents,
			K::Inline if !absolute => Kind::Inline,
			K::InlineFlex | K::Flex => Kind::Flex,
			K::InlineGrid | K::Grid => Kind::Grid,
			K::Table => Kind::Table,
			K::TableRowGroup | K::TableHeaderGroup => Kind::Group,
			K::TableRow => Kind::Row,
			_ => Kind::Block,
		},
	};
	// Containment applies to boxes that lay out content of their own, not
	// to inline elements, `display: contents` or table parts.
	let kind = if matches!(kind, Kind::Block | Kind::Flex | Kind::Grid | Kind::Table)
		&& crate::visibility::skips(node)
	{
		Kind::Skipped
	} else {
		kind
	};
	(kind, inline_level && kind != Kind::Inline && kind != Kind::Contents, absolute, fixed)
}

/// Re-converts `n`'s style and classification.
fn convert_node(doc: &mut Document, n: NodeId, pass: u64) {
	let (kind, atomic, absolute, fixed) = classify(doc, n);
	let data = &mut doc.nodes[n].layout.data;
	if kind == Kind::Text && data.boxed.is_none() {
		// The anonymous run, not an individual span, is the flex/grid item.
		data.kind = kind;
		return;
	}
	let cs = computed(doc, n);
	let display = match kind {
		Kind::Hidden => Display::None,
		Kind::Flex => Display::Flex,
		Kind::Grid => Display::Grid,
		_ if cs.is(P::Display, K::FlowRoot) => Display::FlowRoot,
		_ => Display::Block,
	};
	let kind_of_box = match doc.nodes[n].tag() {
		Some(Tag::Img | Tag::Svg) => BoxKind::Replaced,
		Some(Tag::Input | Tag::Textarea) => BoxKind::Control,
		_ if kind == Kind::Table => BoxKind::Table,
		_ => BoxKind::Plain,
	};
	let flags = BoxFlags { display, absolute, kind: kind_of_box };
	let old = doc.nodes[n].layout.data.calcs.take();
	let (style, calcs) = if matches!(kind, Kind::Text | Kind::Inline | Kind::Contents | Kind::Marker)
	{
		doc.layout.calcs.release(&old);
		(SharedStyle::default(), Vec::new())
	} else {
		let (style, calcs) = convert::style(&cs, flags, doc.viewport, &mut doc.layout.calcs, &old);
		(
			doc.layout
				.shared
				.share(style, &doc.nodes[n].layout.data.style),
			calcs,
		)
	};
	if matches!(kind, Kind::Block | Kind::Flex | Kind::Grid)
		&& let Some(v) = doc.virtuals.get_mut(&n)
	{
		// The model follows the formatting context's axis; CSS padding remains
		// CSS padding and never stands in for unmounted content.
		let inline = kind == Kind::Flex && style.flex_direction.is_row();
		v.configure_axis(inline, v.css_padding());
	}
	// The engine sizes such a box from its style and the containing block
	// alone, never measuring its content: a definite size, or both insets of
	// an axis whose self-alignment stretches it (`normal` stretches all but
	// replaced boxes and tables).
	let stretches = |align: Option<AlignItems>| match align {
		None | Some(AlignItems::Normal) => !style.is_replaced() && !style.is_table(),
		Some(AlignItems::Stretch) => true,
		Some(_) => false,
	};
	// Self-alignment follows the containing block's axes, which may change
	// independently of this node's conversion. Treat an auto axis as fixed
	// only when it would stretch in either orientation.
	let stretch_both = stretches(style.justify_self) && stretches(style.align_self);
	let fixed_axis = |size: Dimension, start: LengthAuto, end: LengthAuto| {
		(!size.is_auto() && !size.is_sizing_keyword())
			|| (stretch_both && !start.is_auto() && !end.is_auto())
	};
	let definite = absolute
		&& fixed_axis(style.size.width, style.inset.left, style.inset.right)
		&& fixed_axis(style.size.height, style.inset.top, style.inset.bottom);
	let was_skipped = doc.nodes[n].layout.skipped();
	if was_skipped != (kind == Kind::Skipped) {
		doc.changed_layout(n);
	}
	let data = &mut doc.nodes[n].layout.data;
	data.style = style;
	data.calcs.put(calcs);
	data.kind = kind;
	data.atomic = atomic;
	data.absolute = absolute;
	data.fixed = fixed;
	data.definite = definite;
	data.order = match cs.get(P::Order) {
		Value::Integer(order) => *order,
		_ => 0,
	};
	data.styled = pass;
	data.engine.clear_input();
}

/// Visits `n`'s children, flattening `display: contents`.
fn flatten(doc: &Document, n: NodeId, visit: &mut impl FnMut(NodeId)) {
	for &c in &doc.nodes[n].children {
		if doc.nodes[c].layout.data.kind == Kind::Contents {
			flatten(doc, c, visit);
		} else {
			visit(c);
		}
	}
}

/// Collects positioned descendants of inline element `n` (they are laid out
/// by the IFC owner).
fn positioned_in_inline(
	doc: &Document,
	n: NodeId,
	absolute: &mut Vec<NodeId>,
	fixed: &mut Vec<NodeId>,
) {
	for &c in &doc.nodes[n].children {
		let d = &doc.nodes[c].layout.data;
		if d.fixed {
			fixed.push(c);
		} else if d.absolute {
			absolute.push(c);
		} else if matches!(d.kind, Kind::Inline | Kind::Contents) {
			positioned_in_inline(doc, c, absolute, fixed);
		}
	}
}

/// Whether `n` is the containing block of its absolutely positioned
/// descendants: positioned, transformed, or under `contain: layout` or
/// `paint`.
fn establishes_containing_block(doc: &Document, n: NodeId) -> bool {
	let cs = &doc.nodes[n].style.computed;
	!cs.is(P::Position, K::Static)
		|| matches!(cs.get(P::Transform), Value::Transforms(list) if !list.is_empty())
		|| cs.contains(K::Layout)
		|| cs.contains(K::Paint)
}

/// Whether a run consists only of collapsible white space.
fn whitespace_only(doc: &Document, run: &[NodeId]) -> bool {
	run.iter().all(|&c| match &doc.nodes[c].kind {
		NodeKind::Text(t) => t
			.chars()
			.all(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{c}')),
		NodeKind::Element(_) => false,
	})
}

/// Whether the box of `data` floats: a block container's child or one in
/// its inline content (a flex or grid container's items ignore `float`).
pub(super) fn is_float(data: &Slot) -> bool {
	data.style.float != Float::None && data.kind != Kind::Hidden
}

/// Whether a run of inline-level content holds floats and nothing else but
/// collapsible white space.
fn floats_only(doc: &Document, run: &[NodeId]) -> bool {
	let mut any = false;
	for &c in run {
		if is_float(&doc.nodes[c].layout.data) {
			any = true;
		} else if !whitespace_only(doc, &[c]) {
			return false;
		}
	}
	any
}

/// One entry of a flow container's child list.
enum Entry {
	/// An element box.
	Box(NodeId),
	/// A run of inline-level content.
	Run(Vec<NodeId>),
	/// Floats with only collapsed white space around them: boxes of their own.
	Floats(Vec<NodeId>),
}

impl Entry {
	/// Classifies a completed run for the container's white-space policy.
	fn run(doc: &Document, nodes: Vec<NodeId>, preserve: bool) -> Self {
		if !preserve && floats_only(doc, &nodes) {
			Self::Floats(nodes)
		} else {
			Self::Run(nodes)
		}
	}
}

/// Rebuilds `n`'s layout children, anonymous boxes and out-of-flow list.
fn build_children(doc: &mut Document, n: NodeId, pass: u64) {
	let kind = doc.nodes[n].layout.data.kind;
	// `old_anons[..kept]` are the old boxes a run took over; the rest go.
	let mut old_anons = std::mem::take(&mut doc.nodes[n].layout.data.anons);
	let mut kept = 0;
	let mut children = std::mem::take(&mut doc.nodes[n].layout.data.children);
	let mut out_of_flow = doc.nodes[n].layout.data.out_of_flow.take();
	let old_count = children.len() + out_of_flow.len();
	children.clear();
	out_of_flow.clear();
	let mut anons = Vec::new();
	match kind {
		Kind::Skipped => {
			let count = doc.nodes[n].children.len();
			for i in 0..count {
				let c = doc.nodes[n].children[i];
				shed(doc, c);
			}
		},
		Kind::Table | Kind::Group | Kind::Row => {
			flatten(doc, n, &mut |c| {
				if !matches!(doc.nodes[c].layout.data.kind, Kind::Hidden | Kind::Text | Kind::Marker) {
					children.push(tid(c));
				}
			});
		},
		Kind::Block | Kind::Flex | Kind::Grid => {
			let flex_like = kind != Kind::Block;
			let preserve = matches!(
				doc.nodes[n].style.computed.keyword(P::WhiteSpace),
				Some(K::Pre | K::PreWrap | K::BreakSpaces)
			);
			let mut entries = Vec::new();
			let mut absolute = Vec::new();
			let mut run = Vec::new();
			let mut order_changed = false;
			flatten(doc, n, &mut |c| {
				let d = &doc.nodes[c].layout.data;
				match d.kind {
					Kind::Hidden => {},
					Kind::Marker => out_of_flow.push(c),
					_ if d.fixed => out_of_flow.push(c),
					_ if d.absolute => absolute.push(c),
					Kind::Text | Kind::Inline => {
						if d.kind == Kind::Inline {
							positioned_in_inline(doc, c, &mut absolute, &mut out_of_flow);
						}
						run.push(c);
					},
					// A float goes with the inline content around it, placed among
					// its lines; one beside block boxes alone is a box of its own.
					_ if (d.atomic || is_float(d)) && !flex_like => run.push(c),
					_ => {
						order_changed |= flex_like && d.order != 0;
						if run.is_empty() && entries.is_empty() {
							// A prefix of boxes needs no staging: only inline
							// runs need to know what surrounds them.
							children.push(tid(c));
						} else {
							if !run.is_empty() {
								entries.push(Entry::run(doc, std::mem::take(&mut run), preserve));
							}
							entries.push(Entry::Box(c));
						}
					},
				}
			});
			let trailing_run = (!run.is_empty()).then(|| Entry::run(doc, run, preserve));
			if !establishes_containing_block(doc, n) || doc.virtuals.contains_key(&n) {
				// A positioned ancestor further up (or the initial containing
				// block) is resolved after flow. Virtual containers also defer:
				// their natural content pass does not have the final canonical
				// main size, so percentages and end insets must use the emitted
				// containing block ([`Tree::containing_block`]).
				out_of_flow.append(&mut absolute);
			}
			let has_boxes = flex_like
				|| !children.is_empty()
				|| entries
					.iter()
					.chain(&trailing_run)
					.any(|entry| matches!(entry, Entry::Box(_) | Entry::Floats(_)));
			for entry in entries.into_iter().chain(trailing_run) {
				match entry {
					Entry::Box(c) => children.push(tid(c)),
					Entry::Floats(run) => {
						for c in run {
							let data = &doc.nodes[c].layout.data;
							if is_float(data) {
								order_changed |= flex_like && data.order != 0;
								children.push(tid(c));
							}
						}
					},
					Entry::Run(run) => {
						if has_boxes && !preserve && whitespace_only(doc, &run) {
							continue;
						}
						// A node is in one run, so one old box at most holds
						// this run; runs keep their order, so mostly the next.
						let reused = (kept..old_anons.len())
							.find(|&i| doc.layout.anon[old_anons[i]].children == run)
							.map(|i| {
								old_anons.swap(kept, i);
								kept += 1;
								old_anons[kept - 1]
							});
						let key = if let Some(k) = reused {
							// Its text is styled after the holder's computed style
							// (a child list change relays the holder out without
							// restyling it) and its content's.
							let holder = &doc.nodes[n].style.computed;
							let a = &mut doc.layout.anon[k];
							if !a.built_from(holder) || a.flex_item != flex_like {
								a.stale();
							} else if run.iter().any(|&c| {
								let node = &doc.nodes[c];
								node.dirty.contains(Dirty::LAYOUT) || node.layout.data.stamp == pass
							}) {
								a.refresh_content(&doc.nodes);
							}
							a.flex_item = flex_like;
							k
						} else {
							doc.layout
								.anon
								.insert(Box::new(AnonBox::new(n, run, flex_like)))
						};
						anons.push(key);
						children.push(aid(key));
					},
				}
			}
			// A block container's first and last formatted lines are its first
			// and last in-flow children's when those are runs (`text-box-trim`);
			// a flex or grid container's runs have none.
			let in_flow = |&id: &engine::NodeId| match decode(id) {
				Ref::Anon(_) => true,
				Ref::Node(c) => !is_float(&doc.nodes[c].layout.data),
			};
			let first = children.iter().position(in_flow).filter(|_| !flex_like);
			let last = children.iter().rposition(in_flow).filter(|_| !flex_like);
			for (i, &id) in children.iter().enumerate() {
				if let Ref::Anon(k) = decode(id) {
					doc.layout.anon[k].set_formatted_lines(first == Some(i), last == Some(i));
				}
			}
			if order_changed {
				children.sort_by_key(|&id| match decode(id) {
					Ref::Node(c) => doc.nodes[c].layout.data.order,
					Ref::Anon(_) => 0,
				});
			}
			children.extend(absolute.into_iter().map(tid));
		},
		_ => {},
	}
	for &k in &old_anons[kept..] {
		doc.layout.anon.remove(k);
	}
	if old_count != children.len() + out_of_flow.len() {
		doc.changed_layout(n);
	}
	// A new build number voids what the boxes the old lists held recorded.
	doc.layout.lists += 1;
	let lists = doc.layout.lists;
	for &id in &children {
		if let Ref::Node(c) = decode(id) {
			doc.nodes[c].layout.data.listed = Some(Listed { owner: n, lists, flow: true });
		}
	}
	for &c in &out_of_flow {
		doc.nodes[c].layout.data.listed = Some(Listed { owner: n, lists, flow: false });
	}
	let data = &mut doc.nodes[n].layout.data;
	data.children = children;
	data.anons = anons;
	data.out_of_flow.put(out_of_flow);
	data.lists = lists;
	data.built = pass;
}

/// Drops the layout state of `n`'s subtree, the contents of an element
/// `content-visibility` skips: its boxes, anonymous boxes, shaped text and
/// paint caches go, so a skipped subtree holds no memory beyond its DOM.
/// Revealed, the subtree reads as never laid out and is built afresh.
fn shed(doc: &mut Document, n: NodeId) {
	let node = &doc.nodes[n];
	let was_boxed = node.layout.has_box;
	if !node.layout.data.held() && !was_boxed {
		return;
	}
	if was_boxed && doc.anim.has_scroll_linked() {
		doc.anim.invalidate_scroll_resolution();
	}
	doc.layout.freed(&doc.nodes[n].layout);
	let node = &mut doc.nodes[n];
	let nl = &mut node.layout;
	nl.data = Slot::default();
	nl.has_box = false;
	nl.inline = None;
	nl.anonymous = Vec::new();
	nl.inline_changed();
	nl.symbol = None;
	node.paint.shed();
	doc.mark_moved(n);
	doc.changed_layout(n);
	let count = doc.nodes[n].children.len();
	for i in 0..count {
		let c = doc.nodes[n].children[i];
		shed(doc, c);
	}
}

/// Content-box size of a skipped box: `contain-intrinsic-width`/`-height`
/// per axis (0 for `none`), `auto` taking the size last laid out.
fn intrinsic_size(doc: &Document, n: NodeId) -> gfx::Size {
	let node = &doc.nodes[n];
	let cs = &node.style.computed;
	let resolve = |l: &Length| l.resolve(&cs.length_context(0.0)).max(0.0);
	let axis = |p: P, i: usize| match cs.get(p) {
		Value::Length(l) => resolve(l),
		Value::Remembered(l) => node
			.visibility
			.remembered
			.map(|r| if i == 0 { r.w } else { r.h })
			.or_else(|| l.as_ref().map(resolve))
			.unwrap_or(0.0),
		_ => 0.0,
	};
	gfx::Size::new(axis(P::ContainIntrinsicWidth, 0), axis(P::ContainIntrinsicHeight, 1))
}

/// Whether `cs` remembers its laid-out size for when it is skipped
/// (`contain-intrinsic-*: auto` on an axis).
fn remembers(cs: &ComputedStyle) -> bool {
	[P::ContainIntrinsicWidth, P::ContainIntrinsicHeight]
		.into_iter()
		.any(|p| matches!(cs.get(p), Value::Remembered(_)))
}

/// How far a change inside a box reaches its ancestors' layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Boundary {
	/// Its size and content feed its ancestors' layout.
	No,
	/// No ancestor's layout reads it: `display: none`, or placed after the
	/// flow ([`BoxData::out_of_flow`]), which output lays out again
	/// ([`Tree::place_absolute`]).
	Unread,
	/// An absolutely positioned child of a flow container sized from its
	/// style alone ([`BoxData::definite`]), or a flex or grid item its
	/// container sizes without its content ([`imposed`]): its parent reads
	/// only its size, its scrollable overflow and, in the flow, its
	/// baselines, so repeating its last layout request ([`BoxData::last`])
	/// updates its subtree ([`Tree::relayout_boundaries`]).
	Rerun,
}

/// How far an absolutely positioned box moved when its restyle changed
/// nothing its parent reads but the start insets (`left`, `top`) of axes
/// whose end inset stays `auto`, both px lengths: its parent then places
/// it `delta` px off its former location, with the same size request
/// `last`. Padding and borders may change too inside a `border-box` that
/// holds them before and after (they size its content, not its box).
/// `None` when anything else changed. Each style comes with its `calc()`
/// handles and their expressions.
fn moved(
	(old, old_calcs): (&Style, &[(engine::Calc, Calc)]),
	(new, new_calcs): (&Style, &[(engine::Calc, Calc)]),
	last: &LayoutInput,
	viewport: gfx::Size,
) -> Option<Point<f32>> {
	let axis = |start: [LengthAuto; 2], end: [LengthAuto; 2]| {
		if start[0] == start[1] && end[0] == end[1] {
			return Some(0.0);
		}
		if end[0] != end[1] || !end[0].is_auto() {
			return None;
		}
		match start {
			[LengthAuto::Px(a), LengthAuto::Px(b)] => Some(b - a),
			_ => None,
		}
	};
	let x = axis([old.inset.left, new.inset.left], [old.inset.right, new.inset.right])?;
	let y = axis([old.inset.top, new.inset.top], [old.inset.bottom, new.inset.bottom])?;
	let rest = Style { inset: old.inset, padding: old.padding, border: old.border, ..new.clone() };
	if rest != *old || old_calcs != new_calcs {
		return None;
	}
	if new.padding != old.padding || new.border != old.border {
		let (Some(width), Some(height)) = (last.known_dimensions.width, last.known_dimensions.height)
		else {
			return None;
		};
		let basis = last.percentage_basis();
		let fits = |s: &Style, calcs: &[(engine::Calc, Calc)]| {
			let calc = |c: engine::Calc, basis| {
				let (_, calc) = calcs
					.iter()
					.find(|(h, _)| *h == c)
					.expect("the style's handle");
				convert::resolve_calc(calc, basis, viewport)
			};
			let pb = (s.padding.resolve_or_zero(basis, calc) + s.border.resolve_or_zero(basis, calc))
				.sum_axes();
			pb.width <= width && pb.height <= height
		};
		if new.box_sizing != BoxSizing::BorderBox || !fits(old, old_calcs) || !fits(new, new_calcs) {
			return None;
		}
	}
	Some(Point { x, y })
}

/// `n`'s `calc()` handles with the expressions behind them now.
fn calc_pairs(doc: &Document, n: NodeId) -> Vec<(engine::Calc, Calc)> {
	let handles = &doc.nodes[n].layout.data.calcs;
	handles
		.iter()
		.map(|&h| (h, doc.layout.calcs.get(h).clone()))
		.collect()
}
/// Whether boundary `n` can move by `delta` in place: its parent (a block
/// or flex container) offsets it by its start insets alone.
fn movable(doc: &Document, n: NodeId, delta: Point<f32>) -> bool {
	(delta.x == 0.0 && delta.y == 0.0)
		|| doc.nodes[n]
			.parent
			.is_some_and(|p| matches!(doc.nodes[p].layout.data.kind, Kind::Block | Kind::Flex))
}

/// Whether `n` is laid out by a flex or grid container (its DOM parent, or
/// the nearest one past `display: contents`).
fn flex_or_grid_item(doc: &Document, n: NodeId) -> bool {
	let mut at = doc.nodes[n].parent;
	while let Some(p) = at {
		match doc.nodes[p].layout.data.kind {
			Kind::Contents => at = doc.nodes[p].parent,
			Kind::Flex | Kind::Grid => return true,
			_ => return false,
		}
	}
	false
}

/// Whether box `n` (not restyled this pass) is a relayout boundary. The
/// parent's structure is the one its last layout used.
fn boundary(doc: &Document, n: NodeId) -> Boundary {
	let node = &doc.nodes[n];
	let data = &node.layout.data;
	if data.kind == Kind::Hidden {
		return Boundary::Unread;
	}
	if !node.layout.has_box {
		return Boundary::No;
	}
	let Some(parent) = node.parent else {
		return Boundary::No;
	};
	if !data.absolute {
		return if imposed(doc, n, parent) {
			Boundary::Rerun
		} else {
			Boundary::No
		};
	}
	// The box that lays it out: positioned boxes inside inline content belong
	// to the formatting context's owner.
	let mut holder = parent;
	while matches!(doc.nodes[holder].layout.data.kind, Kind::Inline | Kind::Contents) {
		match doc.nodes[holder].parent {
			Some(p) => holder = p,
			None => return Boundary::No,
		}
	}
	let h = &doc.nodes[holder].layout.data;
	if listed(doc, n, holder, false) {
		Boundary::Unread
	} else if holder == parent
		&& matches!(h.kind, Kind::Block | Kind::Flex | Kind::Grid)
		&& data.definite
		&& data.engine.last.is_some()
		&& listed(doc, n, holder, true)
	{
		Boundary::Rerun
	} else {
		Boundary::No
	}
}

/// Whether in-flow box `n` of `parent` (not restyled this pass) is a
/// relayout boundary: an item a flex or grid container sizes without its
/// content. Since a change last ran through it, every request fixed both
/// its dimensions and it was laid out for one request alone
/// ([`Tree::asked`]), so the caches above it hold nothing of its content
/// but that layout's baselines and scrollable overflow (its size is the
/// request's), which [`Tree::relayout_boundaries`] compares. An inline-level
/// box takes its baseline from the lines inside it past any request
/// ([`Tree::last_baseline`], which skips absolutely positioned boxes), so
/// nothing in the flow of one is a boundary.
fn imposed(doc: &Document, n: NodeId, parent: NodeId) -> bool {
	let data = &doc.nodes[n].layout.data;
	let h = &doc.nodes[parent].layout.data;
	!data.measured
		&& data.engine.last.is_some()
		&& !data.atomic
		&& matches!(data.kind, Kind::Block | Kind::Flex | Kind::Grid)
		&& matches!(h.kind, Kind::Flex | Kind::Grid)
		&& listed(doc, n, parent, true)
		&& !doc
			.ancestors(n)
			.take_while(|&a| !doc.nodes[a].layout.data.absolute)
			.any(|a| doc.nodes[a].layout.data.atomic)
}

/// Processes dirty nodes: re-converts styles, invalidates caches along the
/// ancestor chains and rebuilds container structure. Dirty nodes are found
/// by following [`Dirty::LAYOUT_DESCENDANT`] down from the root, so clean
/// subtrees are never visited. A chain stops at a relayout boundary that
/// was not restyled ([`boundary`]), or whose restyle only moved it
/// ([`moved`]: it is shifted in place), or that was flagged with nothing
/// its parent reads changed (an item in the flow whose children or content
/// did: same class, `order`, style and `calc()`s); returns the boundaries
/// whose last layout request must be repeated, with the moved ones' former
/// location. An ancestor's structure is rebuilt only where the chain comes
/// through a child whose place in it may have changed.
fn prepare(doc: &mut Document) -> Vec<(NodeId, Option<Point<f32>>)> {
	let pass = doc.layout.pass;
	let mut dirty = std::mem::take(&mut doc.layout.dirty_nodes);
	dirty.clear();
	let mut stack = vec![doc.root()];
	while let Some(n) = stack.pop() {
		let node = &mut doc.nodes[n];
		node.dirty.remove(Dirty::LAYOUT_DESCENDANT);
		let own = node.dirty.contains(Dirty::LAYOUT) || node.layout.data.unstyled();
		if own {
			dirty.push(n);
		}
		// `svg` content is painted, not laid out: it gets no CSS boxes; nor
		// does what `content-visibility` skips (its flags wait for the
		// reveal).
		let skipped = crate::visibility::skips(node) && classify(doc, n).0 == Kind::Skipped;
		let node = &doc.nodes[n];
		if node.tag() != Some(Tag::Svg) && !skipped {
			// A child without layout state is new (its parent's child list
			// changed, flagging the parent) or shed with its parent's
			// contents (re-converted together on reveal): only a dirty node
			// has such children, so clean ones skip reading their state.
			let nodes = &doc.nodes;
			for &c in &nodes[n].children {
				let child = &nodes[c];
				if child
					.dirty
					.intersects(Dirty::LAYOUT | Dirty::LAYOUT_DESCENDANT)
					|| (own && child.layout.data.unstyled())
				{
					stack.push(c);
				}
			}
		}
	}
	// Looked up for every node on every chain below: a list would make a
	// pass that flags most of the document (a font or zoom change) cost the
	// square of its size.
	let mut moves = stencil_hash::HashMap::<NodeId, Point<f32>>::default();
	for &n in &dirty {
		let data = &doc.nodes[n].layout.data;
		// A laid out boundary: its restyle may only have moved it (when
		// absolutely positioned), or changed nothing its parent reads (in the
		// flow: flagged for its content, not its style).
		let stands = data.definite
			|| (!(data.absolute || data.measured)
				&& doc.nodes[n]
					.parent
					.is_some_and(|p| matches!(doc.nodes[p].layout.data.kind, Kind::Flex | Kind::Grid)));
		let before = (data.styled != 0 && stands && data.engine.last.is_some()).then(|| {
			let class = (data.kind, data.atomic, data.absolute, data.fixed);
			(data.style.clone(), calc_pairs(doc, n), class, data.order)
		});
		convert_node(doc, n, pass);
		let data = &doc.nodes[n].layout.data;
		if let Some((style, calcs, class, order)) = before
			&& class == (data.kind, data.atomic, data.absolute, data.fixed)
			&& let Some((last, _)) = &data.engine.last
		{
			let now = calc_pairs(doc, n);
			let delta = if !data.absolute {
				(order == data.order && style == data.style && calcs == now).then_some(Point::ZERO)
			} else if data.definite {
				moved((&style, &calcs), (&data.style, &now), last, doc.viewport)
			} else {
				None
			};
			if let Some(delta) = delta {
				moves.insert(n, delta);
			}
		}
	}
	let mut rebuild = Vec::new();
	let mut pending = Vec::new();
	for &n in &dirty {
		// A dirty node's structure is rebuilt. An ancestor's stands unless the
		// chain reaches it through a child whose place in it may have changed:
		// one re-converted, or none of its boxes (inline content, `display:
		// contents`).
		let mut structural = true;
		let node = &mut doc.nodes[n];
		// A text leaf has no caches to invalidate. Keep its layout flag
		// in place of a stamp until the holder refreshes its anonymous run.
		let mut at = if node.layout.data.kind == Kind::Text && node.layout.data.boxed.is_none() {
			node.dirty.insert(Dirty::LAYOUT);
			node.parent
		} else {
			Some(n)
		};
		while let Some(node) = at {
			let data = &mut doc.nodes[node].layout.data;
			if structural && data.built != pass {
				data.built = pass;
				rebuild.push(node);
			}
			if data.stamp == pass {
				break;
			}
			data.stamp = pass;
			data.inner = pass;
			data.engine.clear_cache();
			let shift = moves.get(&node).copied();
			let converted = data.styled == pass;
			let restyled = converted && shift.is_none();
			if !restyled {
				match boundary(doc, node) {
					Boundary::No => {},
					Boundary::Unread => break,
					Boundary::Rerun if shift.is_some_and(|d| !movable(doc, node, d)) => {},
					Boundary::Rerun => {
						let data = &mut doc.nodes[node].layout.data;
						let from = data.unrounded.location;
						let shifted = shift.filter(|d| d.x != 0.0 || d.y != 0.0).map(|d| {
							data.unrounded.location = Point { x: from.x + d.x, y: from.y + d.y };
							data.written = pass;
							from
						});
						pending.push((node, shifted));
						break;
					},
				}
			}
			doc.nodes[node].layout.data.forget();
			let parent = doc.nodes[node].parent;
			structural = parent.is_some_and(|p| converted || !listed(doc, node, p, true));
			at = parent;
		}
	}
	for n in rebuild {
		build_children(doc, n, pass);
	}
	for &n in &dirty {
		doc.nodes[n].dirty.remove(Dirty::LAYOUT);
	}
	doc.layout.dirty_nodes = dirty;
	pending
}

/// Clears the caches from `b`'s parent up to the next relayout boundary
/// (whose content changed with `b`'s geometry) and rebuilds their
/// structure; returns that boundary, `None` at the root.
fn invalidate_above(doc: &mut Document, b: NodeId) -> Option<(NodeId, Boundary)> {
	let pass = doc.layout.pass;
	let mut at = doc.nodes[b].parent;
	while let Some(n) = at {
		let data = &mut doc.nodes[n].layout.data;
		data.stamp = pass;
		data.inner = pass;
		data.performed = 0;
		data.engine.clear_cache();
		let restyled = data.styled == pass;
		build_children(doc, n, pass);
		if !restyled {
			let kind = boundary(doc, n);
			if kind != Boundary::No {
				return Some((n, kind));
			}
		}
		doc.nodes[n].layout.data.forget();
		at = doc.nodes[n].parent;
	}
	None
}

/// The extent (as corners, relative to its border box) that a box of `size`
/// with scrollable overflow `rect` adds to its parent's scrollable overflow:
/// the engine's scrollable overflow contribution, conservatively ignoring
/// containment.
fn reach(style: &Style, size: Size<f32>, rect: Rect<f32>) -> gfx::Rect {
	let scroll = style.overflow.x.is_scroll_container() || style.overflow.y.is_scroll_container();
	let x = !scroll && style.overflow.x == Overflow::Visible;
	let y = !scroll && style.overflow.y == Overflow::Visible;
	let lo = gfx::Vec2::new(
		if x { rect.left.min(0.0) } else { 0.0 },
		if y { rect.top.min(0.0) } else { 0.0 },
	);
	let hi = gfx::Vec2::new(
		if x {
			rect.right.max(size.width)
		} else {
			size.width
		},
		if y {
			rect.bottom.max(size.height)
		} else {
			size.height
		},
	);
	gfx::Rect::from_corners(lo, hi)
}

impl Tree<'_> {
	/// Lays out the root against the viewport (answered from the caches
	/// along clean chains).
	fn layout_root(&mut self) {
		let root = self.doc.root();
		let viewport = self.doc.viewport;
		engine::root(self, tid(root), Size {
			width:  AvailableSpace::Definite(viewport.w),
			height: AvailableSpace::Definite(viewport.h),
		});
	}

	/// Repeats the last layout request of each relayout boundary in `pending`
	/// that its parent did not lay out again this pass, deepest first. A
	/// boundary whose size, or whose scrollable overflow as its parent sees
	/// it, changed clears the chain above it ([`invalidate_above`]) up to the
	/// next boundary, repeated in turn. Returns whether a chain reached the
	/// root, which must then be laid out again. A boundary moved in place
	/// (with its former location) counts as changed unless it stays inside
	/// its parent's padding box.
	fn relayout_boundaries(&mut self, pending: Vec<(NodeId, Option<Point<f32>>)>) -> bool {
		let pass = self.doc.layout.pass;
		// Deepest first, by depth and index into `boundaries`: sorting the
		// whole queue again for every boundary taken would cost the square of
		// their number when a pass reruns many (every item of a long list).
		let mut queue: BinaryHeap<(usize, usize)> = pending
			.iter()
			.enumerate()
			.map(|(i, &(b, _))| (self.doc.ancestors(b).count(), i))
			.collect();
		let mut boundaries = pending;
		let mut root = false;
		while let Some((_, i)) = queue.pop() {
			let (b, from) = boundaries[i];
			let data = &self.doc.nodes[b].layout.data;
			if data.performed == pass {
				continue;
			}
			if let Some((request, before)) = data.engine.last {
				// An item in the flow also gives its container its baselines, and
				// its overflow as in-flow content does.
				let in_flow = !data.absolute;
				let after = self.dispatch(tid(b), request, Bfc::Own);
				self.wrote(tid(b));
				if !in_flow && self.doc.nodes[b].layout.data.styled == pass {
					// Restyled in place ([`moved`]): the padding and borders its
					// parent resolved into its layout.
					let basis = request.percentage_basis();
					let style = &self.doc.nodes[b].layout.data.style;
					let calc = |c, basis| self.calc(c, basis);
					let padding = style.padding.resolve_or_zero(basis, calc);
					let border = style.border.resolve_or_zero(basis, calc);
					let unrounded = &mut self.doc.nodes[b].layout.data.unrounded;
					unrounded.padding = padding;
					unrounded.border = border;
				}
				if after.size == before.size && (!in_flow || after.baselines == before.baselines) {
					if from.is_none() && after.scrollable_overflow == before.scrollable_overflow {
						continue;
					}
					let data = &mut self.doc.nodes[b].layout.data;
					let old = reach(&data.style, after.size, before.scrollable_overflow);
					let new = reach(&data.style, after.size, after.scrollable_overflow);
					// The parent copied the overflow into the box's layout.
					data.unrounded.scrollable_overflow = after.scrollable_overflow;
					let at = data.unrounded.location;
					if (from.is_none() && old == new)
						|| (!in_flow && self.inside_parent(b, (from.unwrap_or(at), old), (at, new)))
					{
						continue;
					}
				}
			}
			match invalidate_above(self.doc, b) {
				Some((next, Boundary::Rerun)) => {
					queue.push((self.doc.ancestors(next).count(), boundaries.len()));
					boundaries.push((next, None));
				},
				Some(_) => {},
				None => root = true,
			}
		}
		root
	}

	/// Whether boundary `b`'s overflow contributions `old` and `new`
	/// ([`reach`], each at its location) both lie inside its parent's
	/// padding box. The parent's
	/// scrollable overflow extents and its own contribution upward are then
	/// the same either way (abspos contributions are unioned without the
	/// padding added to in-flow content), so its layout stands; its cached
	/// overflow rectangle differs only inside that box.
	fn inside_parent(
		&self,
		b: NodeId,
		old: (Point<f32>, gfx::Rect),
		new: (Point<f32>, gfx::Rect),
	) -> bool {
		let Some(parent) = self.doc.nodes[b].parent else {
			return false;
		};
		let p = &self.doc.nodes[parent].layout;
		let u = &p.data.unrounded;
		// The parent's published box and its unrounded one, whichever is smaller.
		let client = gfx::Vec2::new(
			p.width.min(u.size.width) - p.border.horizontal(),
			p.height.min(u.size.height) - p.border.vertical(),
		);
		let fits = |(at, r): (Point<f32>, gfx::Rect)| {
			let origin = gfx::Vec2::new(at.x - p.border.left, at.y - p.border.top);
			let max = r.max();
			origin.x + r.x >= 0.0
				&& origin.y + r.y >= 0.0
				&& origin.x + max.x <= client.x
				&& origin.y + max.y <= client.y
		};
		fits(old) && fits(new)
	}
}

/// Whether box geometry needs processing, independently of queued text.
fn geometry_pending(doc: &Document, viewport: gfx::Size) -> bool {
	let root = &doc.nodes[doc.root()];
	doc.layout.viewport != viewport
		|| root.layout.data.styled == 0
		|| root
			.dirty
			.intersects(Dirty::LAYOUT | Dirty::LAYOUT_DESCENDANT)
}

/// Tries to publish new text in its existing formatting context. The
/// owner's anonymous boxes and published IFCs are in the same order.
fn swap_text(doc: &mut Document, node: NodeId) -> Option<NodeId> {
	let owner = doc.nodes[node].layout.parent?;
	let layout = &doc.nodes.get(owner)?.layout;
	if !layout.has_box || !doc.is_attached(node) || whitespace_only(doc, &[node]) {
		return None;
	}
	let (index, (&key, before)) = layout
		.data
		.anons
		.iter()
		.zip(
			layout
				.inline
				.as_deref()
				.into_iter()
				.chain(&layout.anonymous),
		)
		.enumerate()
		.find(|(_, (_, ifc))| ifc.spans == [owner, node])?;
	let NodeKind::Text(value) = &doc.nodes[node].kind else {
		return None;
	};
	let paragraph =
		doc.layout
			.anon
			.get_mut(key)?
			.replace_text(&mut doc.fonts, before, node, value)?;
	let layout = &mut doc.nodes[owner].layout;
	let ifc = layout
		.inline
		.as_deref_mut()
		.unwrap_or_else(|| &mut layout.anonymous[index]);
	ifc.paragraph = paragraph;
	layout.inline_changed();
	Some(owner)
}

/// Resolves pending text after restyle. Only labels reflowed at their
/// previous width need output without a trip through the layout engine.
fn prepare_text(doc: &mut Document, geometry_pending: bool) -> SmallVec<[AnonKey; 8]> {
	let mut reflowed = SmallVec::new();
	let mut dirty = std::mem::take(&mut doc.layout.text_dirty);
	#[expect(
		clippy::iter_with_drain,
		reason = "the drained buffer is put back afterwards to keep its capacity"
	)]
	for node in dirty.drain(..) {
		let Some(n) = doc.nodes.get_mut(node) else {
			continue;
		};
		n.dirty.remove(Dirty::TEXT);
		if !geometry_pending && let Some(owner) = swap_text(doc, node) {
			doc.mark_repaint(owner);
		} else if let Some(owner) = doc.nodes[node].parent
			&& doc.nodes[node].layout.parent == Some(owner)
			&& doc.nodes[owner].layout.inline.is_some()
			&& doc.nodes[owner].layout.data.style.flow == engine::FlowAxes::DEFAULT
			&& let [key] = doc.nodes[owner].layout.data.anons.as_slice()
			&& !whitespace_only(doc, &[node])
			&& doc.is_attached(node)
			&& doc.layout.anon[*key].reflow(&doc.nodes, &mut doc.fonts, node)
		{
			reflowed.push(*key);
		} else {
			doc.relayout(node);
		}
	}
	doc.layout.text_dirty = dirty;
	reflowed
}

/// A relayout pass: text-only swaps, dirty chains from the root, then the
/// boundaries they stopped at and output.
pub(super) fn run(doc: &mut Document) {
	let viewport = doc.viewport;
	let reflowed = if doc.layout.text_dirty.is_empty() {
		SmallVec::new()
	} else {
		prepare_text(doc, geometry_pending(doc, viewport))
	};
	doc.layout.dirty = false;
	let geometry = geometry_pending(doc, viewport);
	if !geometry && reflowed.is_empty() {
		return;
	}
	doc.layout.pass += 1;
	let root = doc.root();
	let mut tree = Tree::new(doc);
	// Publish new fragments through ordinary emission. Mark their owners
	// before preparation can replace the anonymous boxes.
	for key in &reflowed {
		tree.wrote(aid(*key));
	}
	if geometry {
		let pending = prepare(tree.doc);
		if tree.doc.layout.dirty_nodes.is_empty()
			&& tree.doc.layout.viewport == viewport
			&& reflowed.is_empty()
		{
			return;
		}
		tree.doc.layout.viewport = viewport;
		tree.layout_root();
		if tree.relayout_boundaries(pending) {
			tree.layout_root();
		}
	}
	tree.emit_box(root, None, gfx::Vec2::ZERO);
}

/// Position only the registered boxes, after their anchors (including other
/// fixed descendants) have final geometry. No cascade write or recursive flush.
pub(crate) fn place_layer_anchors(doc: &mut Document) {
	use crate::{
		placement::{Overflow, Side, place, place_fixed},
		top_layer::{Anchor, AnchorGeometry, AnchorSizing, Observer},
	};
	let mut notices = smallvec::SmallVec::<
		[(NodeId, AnchorGeometry, fn(&mut Document, NodeId, AnchorGeometry)); 4],
	>::new();
	if doc.layers.anchors.is_empty() {
		return;
	}
	doc.prepare_layer_anchors();
	let viewport = doc.viewport;
	let root = doc.root();
	let bounds = gfx::Rect::from_origin_size(gfx::Vec2::ZERO, viewport);
	let mut tree = Tree::new(doc);
	for i in 0..tree.doc.layers.anchors.len() {
		let (node, spec, sizing) = tree.doc.layers.anchors[i];
		if !tree.doc.is_attached(node)
			|| tree.doc.inclusive_ancestors(node).any(|p| {
				let n = &tree.doc.nodes[p];
				n.style.computed.is(P::Display, K::None) || (p != node && crate::visibility::skips(n))
			}) {
			continue;
		}
		let anchor: crate::PxRect<crate::WindowPx> = match spec.anchor {
			// An anchor its own transform shrinks to nothing (a hover-revealed
			// button scaled away after its fade) shows no box: the overlay keeps
			// to where the anchor is laid out instead of following that point.
			Anchor::Node(n) if tree.doc.contains(n) && tree.doc.is_attached(n) => {
				let shown = tree.doc.rect_now(n);
				if shown.raw().is_empty() {
					crate::PxRect::new(crate::paint::layout_client_rect(tree.doc, n))
				} else {
					shown
				}
			},
			Anchor::Node(_) => continue,
			Anchor::Point(p) => crate::PxRect::new(gfx::Rect::from_origin_size(p, gfx::Size::ZERO)),
			Anchor::Rect(r) => r,
			Anchor::Local { node: n, rect, offset }
				if tree.doc.contains(n) && tree.doc.is_attached(n) =>
			{
				let shift = offset * tree.doc.nodes[node].style.computed.zoom();
				tree.doc.map_box_rect(n, rect).translate(shift)
			},
			Anchor::Local { .. } => continue,
			Anchor::Viewport(p) => {
				crate::PxRect::new(gfx::Rect::new(p.x * viewport.w, p.y * viewport.h, 0.0, 0.0))
			},
		};
		let owner = if let AnchorSizing::Within(owner) = sizing
			&& tree
				.doc
				.inclusive_ancestors(node)
				.find(|&p| tree.doc.layer_root(p))
				.and_then(|p| tree.doc.layer_owner(p))
				== Some(owner)
		{
			Some(owner)
		} else {
			None
		};
		let parent_box = owner.unwrap_or(root);
		let cb = owner.map_or(viewport, |p| tree.doc.box_size(p));
		// The placement boundary: fitting is plain rectangle math in the
		// positioned box's containing space, the window or a scoping owner's
		// local box.
		let anchor = if let Some(owner) = owner {
			let m = crate::paint::geometry::to_viewport(tree.doc, owner);
			let inverse = m.inverse();
			crate::paint::geometry::map_rect(&inverse, &anchor.raw())
		} else {
			anchor.raw()
		};
		let axes = tree.flow_axes(tid(parent_box));
		tree.place_absolute(node, cb, axes);
		let l = tree.doc.nodes[node].layout.data.unrounded;
		let seam = match sizing {
			AnchorSizing::Joined { edge, control, ceiling, stretch, min_room }
				if tree.doc.contains(edge) && tree.doc.rendered(edge) =>
			{
				let at = tree.doc.rect_now(edge).raw();
				let edge_box = gfx::Rect::from_center_size(at.center(), tree.doc.box_size(edge));
				let ceiling = ceiling
					.filter(|&n| tree.doc.contains(n))
					.map_or(0.0, |n| tree.doc.rect_now(n).raw().bottom());
				let room = (edge_box.y - ceiling - spec.margin).max(0.0);
				let reference = control
					.filter(|&n| tree.doc.contains(n))
					.map_or(anchor, |n| tree.doc.rect_now(n).raw());
				(!edge_box.is_empty() && room >= min_room && (stretch || l.size.height <= room))
					.then_some((edge_box, reference, room, stretch))
			},
			_ => None,
		};
		let width = match (seam, sizing) {
			(Some((edge, _, _, true)), _) => edge.w,
			(_, AnchorSizing::Menu { .. }) => l.size.width.max(anchor.w),
			_ => l.size.width,
		};
		let parent = Size { width: Some(cb.w), height: Some(cb.h) };
		let natural = if width != l.size.width
			&& computed(tree.doc, node)
				.px_opt(P::Height, viewport.h)
				.is_none()
		{
			tree
				.size_of(node, Some(width), AvailableSpace::Definite(width), parent)
				.size
				.height
		} else {
			l.size.height
		};
		let size = gfx::Size { w: width, h: natural };
		let aligned = if matches!(sizing, AnchorSizing::Centered(_) | AnchorSizing::CenterFit) {
			gfx::Rect::new(anchor.center().x - width / 2.0, anchor.y, 0.0, anchor.h)
		} else {
			anchor
		};
		let area = if owner.is_some() {
			gfx::Rect::from_origin_size(gfx::Vec2::ZERO, cb)
		} else if let AnchorSizing::Within(n) = sizing
			&& tree.doc.contains(n)
		{
			let pane = tree.doc.rect_now(n).raw();
			let x = pane.x.max(bounds.x);
			let y = pane.y.max(bounds.y);
			gfx::Rect::new(
				x,
				y,
				(pane.right().min(bounds.right()) - x).max(0.0),
				(pane.bottom().min(bounds.bottom()) - y).max(0.0),
			)
		} else {
			bounds
		};
		let fit = matches!(
			sizing,
			AnchorSizing::Fit
				| AnchorSizing::CenterFit
				| AnchorSizing::Within(_)
				| AnchorSizing::Menu { .. }
		)
		.then(|| place(aligned, size, area, spec.gap, spec.margin, spec.prefer));
		let fixed = match sizing {
			AnchorSizing::Fit
			| AnchorSizing::CenterFit
			| AnchorSizing::Within(_)
			| AnchorSizing::EndAt(_) => None,
			AnchorSizing::Joined { .. } => Some(Overflow::Flip),
			AnchorSizing::Fixed(overflow) | AnchorSizing::Centered(overflow) => Some(overflow),
			AnchorSizing::Menu { min_room } if fit.is_some_and(|p| p.max_h < min_room) => {
				Some(Overflow::Prefer)
			},
			AnchorSizing::Menu { .. } => None,
		};
		let mut joined = seam.is_some();
		let (placed, height, constrained) = if let AnchorSizing::EndAt(edge) = sizing
			&& tree.doc.contains(edge)
		{
			let at = tree.doc.rect_now(edge).raw();
			joined = l.location.x < at.right() && l.location.x + width > at.x;
			let height = (at.y - l.location.y).max(0.0);
			(
				crate::placement::Placement {
					x:     l.location.x,
					y:     l.location.y,
					max_h: height,
					side:  Side::Above,
				},
				height,
				height < natural,
			)
		} else if let Some((edge, control, room, stretch)) = seam {
			let height = if stretch { natural.min(room) } else { natural };
			let last = edge.right() - width;
			let x = if stretch {
				edge.x
			} else if last < edge.x {
				f32::midpoint(last, edge.x)
			} else if control.x < edge.x + edge.h {
				edge.x
			} else if control.x > last - edge.h {
				last
			} else {
				control.x
			};
			(
				crate::placement::Placement { x, y: edge.y - height, max_h: room, side: Side::Above },
				height,
				height < natural,
			)
		} else if let Some(overflow) = fixed {
			(
				place_fixed(aligned, size, bounds, spec.gap, spec.margin, spec.prefer, overflow),
				natural,
				false,
			)
		} else {
			let fit = fit.expect("a fit policy computed its space");
			(fit, natural.min(fit.max_h), natural > fit.max_h)
		};
		if width != l.size.width || height != l.size.height {
			let out = tree.layout_child(
				tid(node),
				request(
					RunMode::PerformLayout,
					Size { width: Some(width), height: Some(height) },
					parent,
					Size {
						width:  AvailableSpace::Definite(cb.w),
						height: AvailableSpace::Definite(cb.h),
					},
				),
				Bfc::Own,
			);
			let actual = &mut tree.doc.nodes[node].layout.data.unrounded;
			actual.size = Size { width, height };
			actual.scrollable_overflow = out.scrollable_overflow;
		}
		tree.doc.nodes[node].layout.data.unrounded.location = Point { x: placed.x, y: placed.y };
		tree.emit_box(node, Some(parent_box), gfx::Vec2::ZERO);
		let zoom = tree.doc.nodes[node].style.computed.zoom();
		if let Some(obs) = tree.doc.state_mut::<Observer>(node) {
			let reference = seam.map_or(anchor, |(_, control, ..)| control);
			let value = AnchorGeometry {
				bounds: gfx::Rect::new(placed.x, placed.y, width, height),
				reference,
				side: placed.side,
				joined,
				constrained,
				zoom,
			};
			if obs.last != Some(value) {
				obs.last = Some(value);
				notices.push((node, value, obs.callback));
			}
		}
	}
	for (node, value, notify) in notices {
		if tree.doc.contains(node) {
			notify(tree.doc, node, value);
		}
	}
}

/// Sizes and positions laid-out box `node` at `rect` in its layout parent
/// `parent`'s border box, after the final layout: what
/// [`crate::Document::glide_to`] does to an indicator covering its target.
/// Its subtree is laid out again only when the size changes.
pub(crate) fn place_over(doc: &mut Document, node: NodeId, parent: NodeId, rect: gfx::Rect) {
	let mut tree = Tree::new(doc);
	let l = tree.doc.nodes[node].layout.data.unrounded;
	if l.size.width != rect.w || l.size.height != rect.h {
		let cb = tree.doc.box_size(parent);
		let out = tree.layout_child(
			tid(node),
			request(
				RunMode::PerformLayout,
				Size { width: Some(rect.w), height: Some(rect.h) },
				Size { width: Some(cb.w), height: Some(cb.h) },
				Size { width: AvailableSpace::Definite(cb.w), height: AvailableSpace::Definite(cb.h) },
			),
			Bfc::Own,
		);
		let placed = &mut tree.doc.nodes[node].layout.data.unrounded;
		placed.size = Size { width: rect.w, height: rect.h };
		placed.scrollable_overflow = out.scrollable_overflow;
	}
	tree.doc.nodes[node].layout.data.unrounded.location = Point { x: rect.x, y: rect.y };
	tree.emit_box(node, Some(parent), gfx::Vec2::ZERO);
}

/// Undo [`place_over`] on the next layout. Even with unchanged CSS, the
/// box's last request and location may be the indicator's, not its parent's.
/// Drop the relayout boundary so [`prepare`] invalidates up to the parent
/// that sizes and positions the box.
pub(crate) fn release_placement(doc: &mut Document, node: NodeId) {
	if let Some(data) = &mut doc.nodes[node].layout.data.boxed {
		data.engine.forget_last();
	}
	doc.mark_layout(node);
}

#[cfg(test)]
#[allow(clippy::literal_string_with_formatting_args, reason = "test CSS contains braces")]
mod tests {
	use stencil_layout::flex;

	use super::{RunMode, Size, Tree, request, tid};
	use crate::{Document, NodeId, Tag};

	/// A chat pane: a column of a log (it takes the height the dock leaves
	/// and scrolls its messages) over a dock sized by its text. A message is
	/// a paragraph, a quote (its paragraph's margins collapse through it) and
	/// blocks whose padding keeps their margins their own.
	const CHAT: &str = concat!(
		".pane{display:flex;flex-direction:column;width:400px;height:300px;",
		"font:14px/20px sans-serif}.pane.narrow{width:180px}",
		".log{flex:1;min-height:0;overflow-y:auto;display:flex;flex-direction:column;gap:6px}",
		".log.pad{padding:10px 20px}.log.last{order:1}",
		".msg{flex:none}.msg.wide{padding:0 0 30px 60px}.msg.first{order:-1}",
		".p{margin:8px 0}.quote{margin:4px 0}",
		".pre{margin:8px 0;padding:6px;border:1px solid}.pre.in{padding-left:30px}",
		".pre.big{font-size:20px;line-height:28px}",
		".dock{flex:none;padding:8px}.loud{font-weight:700;letter-spacing:2px}",
	);

	/// Text that wraps in the pane.
	const LONG: &str = "a block grown long enough to wrap onto several more lines of this pane";

	/// The nodes of [`chat`] the tests change.
	struct Chat {
		pane:    NodeId,
		log:     NodeId,
		dock:    NodeId,
		/// The last message.
		message: NodeId,
		/// Its last block.
		block:   NodeId,
		/// That block's text.
		text:    NodeId,
		/// The dock's leading `span`.
		who:     NodeId,
		/// The dock's text after it.
		typed:   NodeId,
	}

	/// A document with `css` registered, `html,body` margin-free.
	fn doc(css: &str) -> Document {
		let mut doc = Document::new();
		let errors = doc.add_sheet("base.css", "html,body{margin:0} *{box-sizing:border-box}");
		assert!(errors.is_empty(), "{errors:?}");
		let errors = doc.add_sheet("test.css", css);
		assert!(errors.is_empty(), "{errors:?}");
		doc
	}

	/// Appends a `tag` with `class` to `parent`.
	fn el(doc: &mut Document, parent: NodeId, tag: Tag, class: &str) -> NodeId {
		let node = doc.create(tag);
		doc.add_class(node, class);
		doc.append(parent, node);
		node
	}

	fn rect(d: &Document, n: NodeId) -> [f32; 4] {
		let l = &d.node(n).layout;
		[l.x, l.y, l.width, l.height]
	}

	#[test]
	fn horizontal_direction_change_shares_floats_at_the_same_physical_edge() {
		let mut d = doc(
			".outer{width:120px}.float{float:left;width:20px;height:30px}
			 .rtl{direction:rtl}.inner{display:flow-root;width:70px;height:5px}",
		);
		let body = d.body();
		let outer = el(&mut d, body, Tag::Div, "outer");
		let float = el(&mut d, outer, Tag::Div, "float");
		let rtl = el(&mut d, outer, Tag::Div, "rtl");
		let inner = el(&mut d, rtl, Tag::Div, "inner");
		d.flush();
		assert_eq!(rect(&d, float), [0.0, 0.0, 20.0, 30.0]);
		assert_eq!(rect(&d, inner), [50.0, 0.0, 70.0, 5.0]);
	}

	#[test]
	fn vertical_blocks_place_boxes_along_block_progression() {
		let mut d = doc(
			".columns{writing-mode:vertical-rl;width:120px;height:160px;
			 border-inline-start:4px solid;border-block-start:6px solid;
			 padding-inline-start:8px;padding-block-start:10px}
			 .item{inline-size:30px;block-size:20px}
			 .lead{margin-block:3px 5px}
			 .left{writing-mode:vertical-lr}",
		);
		let body = d.body();
		let columns = el(&mut d, body, Tag::Div, "columns");
		let a = el(&mut d, columns, Tag::Div, "item");
		d.add_class(a, "lead");
		let b = el(&mut d, columns, Tag::Div, "item");
		d.flush();
		assert_eq!(rect(&d, a), [81.0, 12.0, 20.0, 30.0]);
		assert_eq!(rect(&d, b), [56.0, 12.0, 20.0, 30.0]);

		d.add_class(columns, "left");
		d.flush();
		assert_eq!(rect(&d, a), [19.0, 12.0, 20.0, 30.0]);
		assert_eq!(rect(&d, b), [44.0, 12.0, 20.0, 30.0]);
	}

	#[test]
	fn vertical_rtl_flex_and_absolute_children_use_the_same_axes() {
		let mut d = doc(
			".flex{display:flex;position:relative;writing-mode:vertical-rl;direction:rtl;
			 width:100px;height:140px;padding-block-start:5px;gap:7px;align-items:start}
			 .item{inline-size:20px;block-size:10px}
			 .second{inline-size:30px;block-size:15px}
			 .abs{position:absolute;inset-inline-start:11px;inset-block-end:13px;
			 inline-size:23px;block-size:17px}",
		);
		let body = d.body();
		let flex = el(&mut d, body, Tag::Div, "flex");
		let a = el(&mut d, flex, Tag::Div, "item");
		let b = el(&mut d, flex, Tag::Div, "item");
		d.add_class(b, "second");
		let absolute = el(&mut d, flex, Tag::Div, "abs");
		d.flush();
		assert_eq!(rect(&d, a), [85.0, 120.0, 10.0, 20.0]);
		assert_eq!(rect(&d, b), [80.0, 83.0, 15.0, 30.0]);
		assert_eq!(rect(&d, absolute), [13.0, 106.0, 17.0, 23.0]);
	}

	#[test]
	fn vertical_grid_tracks_and_gaps_follow_direction() {
		let mut d = doc(
			".grid{display:grid;writing-mode:vertical-lr;direction:rtl;width:90px;height:130px;
			 grid-template-columns:30px 40px;grid-template-rows:20px 25px;gap:5px 7px}
			 .target{grid-column:2;grid-row:2}.ltr{direction:ltr}",
		);
		let body = d.body();
		let grid = el(&mut d, body, Tag::Div, "grid");
		let item = el(&mut d, grid, Tag::Div, "target");
		d.flush();
		assert_eq!(rect(&d, item), [25.0, 53.0, 25.0, 40.0]);
		d.add_class(grid, "ltr");
		d.flush();
		assert_eq!(rect(&d, item), [25.0, 37.0, 25.0, 40.0]);
	}

	#[test]
	fn orthogonal_blocks_measure_intrinsic_axes_and_use_the_parent_inline_basis() {
		let mut d = doc(
			".outer{width:200px;height:160px}
			 .vertical{writing-mode:vertical-lr;inline-size:100px}
			 .horizontal{writing-mode:horizontal-tb;width:45px;height:24px;padding-top:10%}
			 .intrinsic{inline-size:min-content}
			 .after{height:20px}",
		);
		let body = d.body();
		let outer = el(&mut d, body, Tag::Div, "outer");
		let vertical = el(&mut d, outer, Tag::Div, "vertical");
		let horizontal = el(&mut d, vertical, Tag::Div, "horizontal");
		let after = el(&mut d, outer, Tag::Div, "after");
		d.flush();
		assert_eq!(rect(&d, vertical), [0.0, 0.0, 45.0, 100.0]);
		assert_eq!(rect(&d, horizontal), [0.0, 0.0, 45.0, 24.0]);
		assert_eq!(d.node(horizontal).layout.padding.top, 10.0);
		assert_eq!(rect(&d, after), [0.0, 100.0, 200.0, 20.0]);

		d.add_class(vertical, "intrinsic");
		d.flush();
		assert_eq!(rect(&d, vertical), [0.0, 0.0, 45.0, 24.0]);
		assert_eq!(rect(&d, after), [0.0, 24.0, 200.0, 20.0]);
	}

	/// Builds the [`CHAT`] pane with `messages` messages of `blocks` blocks.
	fn chat(d: &mut Document, messages: usize, blocks: usize) -> Chat {
		let body = d.body();
		let pane = el(d, body, Tag::Div, "pane");
		let log = el(d, pane, Tag::Div, "log");
		let (mut message, mut block, mut text) = (log, log, log);
		for i in 0..messages {
			message = el(d, log, Tag::Div, "msg");
			let p = el(d, message, Tag::Div, "p");
			d.append_text(p, &format!("message {i} opens with a paragraph that wraps in this pane"));
			let quote = el(d, message, Tag::Div, "quote");
			let quoted = el(d, quote, Tag::Div, "p");
			d.append_text(quoted, "a quoted paragraph");
			for b in 0..blocks {
				block = el(d, message, Tag::Div, "pre");
				text = d.append_text(block, &format!("block {b}"));
			}
		}
		let dock = el(d, pane, Tag::Div, "dock");
		let who = el(d, dock, Tag::Span, "who");
		d.append_text(who, "you");
		let typed = d.append_text(dock, " typed");
		Chat { pane, log, dock, message, block, text, who, typed }
	}

	/// Every node's published geometry in tree order.
	fn geometry(d: &Document) -> Vec<String> {
		let mut out = Vec::new();
		let mut stack = vec![d.root()];
		while let Some(n) = stack.pop() {
			let l = &d.node(n).layout;
			let ifcs: Vec<_> = l
				.inline
				.as_deref()
				.into_iter()
				.chain(&l.anonymous)
				.map(|i| format!("{:?} {:?} {:?}", i.origin, i.spans, i.paragraph))
				.collect();
			out.push(format!(
				"{n:?} {:?} {:?} {:?} {:?} {ifcs:?}",
				[l.x, l.y, l.width, l.height],
				[l.scroll_width, l.scroll_height],
				(l.border, l.padding),
				(l.has_box, super::super::layout_parent(d, n)),
			));
			stack.extend(d.children(n).iter().rev());
		}
		out
	}

	/// Flushes `d`, then lays it out from scratch (every node flagged, no
	/// shaped text kept): the geometry must be what the flush left.
	fn assert_current(d: &mut Document, what: &str) {
		d.flush();
		let incremental = geometry(d);
		let nodes: Vec<NodeId> = d.nodes.keys().collect();
		for n in nodes {
			d.mark_layout(n);
		}
		for anon in d.layout.anon.values_mut() {
			anon.invalidate();
		}
		d.flush();
		assert_eq!(incremental, geometry(d), "{what}: not what a full layout gives");
	}

	#[test]
	fn inherited_ligatures_reshape_tracked_text_and_font_resets_them() {
		const GEIST: &[u8] = include_bytes!("../../../theme-geist/fonts/GeistVariable.ttf");

		let mut d = doc(
			".sample{font:16px 'Ligature fixture';letter-spacing:.1px} \
			 .sample.on{font-variant:common-ligatures} .reset{font:16px 'Ligature fixture'}",
		);
		d.fonts
			.add_face_data("Ligature fixture", GEIST, (100.0, 900.0), false)
			.unwrap();
		let body = d.body();
		let sample = el(&mut d, body, Tag::Div, "sample");
		let child = d.create(Tag::Span);
		d.append(sample, child);
		let text = d.append_text(child, "->");
		let glyph_count = |d: &Document| {
			let (_, layout) = super::super::inline_layout(d, text).unwrap();
			layout.paragraph.lines[0]
				.runs
				.iter()
				.map(|run| run.glyphs.len())
				.sum::<usize>()
		};
		d.flush();
		assert_eq!(glyph_count(&d), 2, "normal suppresses tracked ligatures");

		d.add_class(sample, "on");
		d.flush();
		assert_eq!(glyph_count(&d), 1, "an inherited explicit setting overrides tracking");

		d.add_class(child, "reset");
		d.flush();
		assert_eq!(glyph_count(&d), 2, "font resets the inherited ligature setting");
	}

	#[test]
	fn a_tabular_clock_tick_replaces_glyphs_without_layout() {
		let mut d = doc(concat!(
			".dock{display:flex}.clock{flex:none;white-space:nowrap;",
			"font:14px/20px monospace;font-variant-numeric:tabular-nums}",
		));
		let body = d.body();
		let dock = el(&mut d, body, Tag::Div, "dock");
		let clock = el(&mut d, dock, Tag::Span, "clock");
		let node = d.append_text(clock, "12.3s");
		d.flush();
		d.take_flush_times();
		let boxes = d.layout_revision(dock);
		let text = d.text_revision(dock);
		let old = super::super::inline_layout(&d, node)
			.unwrap()
			.1
			.paragraph
			.clone();

		d.set_text(clock, "12.4s");
		assert!(d.needs_flush());
		d.flush();
		let work = d.take_flush_times();
		assert_eq!((work.laid_out, work.emitted), (0, 0));
		assert_eq!(d.layout_revision(dock), boxes);
		assert!(d.text_revision(dock) > text);
		assert_ne!(super::super::inline_layout(&d, node).unwrap().1.paragraph, old);
		assert_current(&mut d, "a clock tick swapped its paragraph");

		d.set_text(clock, "9.9s");
		d.flush();
		d.take_flush_times();
		let boxes = d.layout_revision(dock);
		let size = d.box_size(clock);
		d.set_text(clock, "10.0s");
		d.flush();
		let work = d.take_flush_times();
		assert!(work.laid_out > 0 && work.emitted > 0);
		assert!(d.layout_revision(dock) > boxes);
		assert!(d.box_size(clock).w > size.w);
		assert_current(&mut d, "a clock tick changed width");
	}

	#[test]
	fn a_glyph_change_during_layout_does_not_change_the_geometry_revision() {
		let mut d = doc(".line{font:14px/20px monospace}");
		let body = d.body();
		let line = el(&mut d, body, Tag::Div, "line");
		let node = d.append_text(line, "12.3s");
		d.flush();
		d.take_flush_times();
		let boxes = d.layout_revision(line);
		let text = d.text_revision(line);

		d.set_text(node, "12.4s");
		d.flush();
		assert_eq!(d.layout_revision(line), boxes);
		assert!(d.text_revision(line) > text);
	}

	#[test]
	fn reflowing_a_label_republishes_fragments_and_respects_new_constraints() {
		let mut d = doc(
			".row{display:flex;width:240px}.label{flex:1;min-width:0;white-space:nowrap;overflow:\
			 hidden;text-overflow:ellipsis;font:14px/20px \
			 sans-serif}.side{width:24px;flex:none}.side.wide{width:180px}",
		);
		let body = d.body();
		let row = el(&mut d, body, Tag::Div, "row");
		let label = el(&mut d, row, Tag::Div, "label");
		let text = d.append_text(label, "a");
		let side = el(&mut d, row, Tag::Div, "side");
		d.flush();
		let width = |doc: &Document| {
			doc.node(label)
				.layout
				.inline
				.as_ref()
				.unwrap()
				.span_rects(text)
				.next()
				.unwrap()
				.w
		};
		let old = width(&d);
		let rev = d.layout_revision(row);
		d.take_flush_times();
		d.set_text(text, "a longer title");
		d.flush();
		assert!(width(&d) > old && d.layout_revision(row) > rev);
		assert_eq!(d.take_flush_times().laid_out, 0, "the imposed line still fits");
		// An unrelated dirty box must not mask fragment publication in this pass.
		d.set_text(text, "next");
		d.mark_layout(side);
		assert_current(&mut d, "the sibling changed in the same frame");
		d.set_text(text, LONG);
		d.add_class(side, "wide");
		d.flush();
		assert!(width(&d) <= 60.0);
		assert_current(&mut d, "the new width cuts the replacement label");
		d.remove_class(side, "wide");
		d.set_text(text, "short");
		assert_current(&mut d, "the label fits again");
	}

	#[test]
	fn flattened_text_refreshes_reused_runs_and_survives_shedding() {
		let mut d = doc(
			".flow{width:120px;font:14px/20px sans-serif}.contents{display:contents} \
			 .hide{content-visibility:hidden}",
		);
		let body = d.body();
		let flow = el(&mut d, body, Tag::Div, "flow");
		let contents = el(&mut d, flow, Tag::Span, "contents");
		let first = d.append_text(contents, "one");
		let gap = el(&mut d, flow, Tag::Div, "gap");
		let last = d.append_text(flow, "two");
		d.flush();
		let before = rect(&d, gap)[1];

		d.set_text(first, LONG);
		d.set_text(last, " ");
		d.flush();
		assert!(rect(&d, gap)[1] > before);
		assert_current(&mut d, "flattened text wrapped and the trailing run collapsed");

		d.add_class(flow, "hide");
		d.flush();
		assert!(!d.visible(first));
		d.set_text(first, "short");
		d.set_text(last, LONG);
		d.flush();
		d.remove_class(flow, "hide");
		d.flush();
		assert_eq!(rect(&d, gap)[1], before);
		assert!(d.visible(first) && d.visible(last));
		assert_current(&mut d, "the revealed runs use both replacements");
	}

	#[test]
	fn a_label_losing_its_fit_reaches_the_parent_overflow_and_height() {
		let mut d = doc(".label{width:100px;font:14px/20px sans-serif}.one{white-space:nowrap}");
		let body = d.body();
		let label = el(&mut d, body, Tag::Div, "label");
		d.add_class(label, "one");
		let text = d.append_text(label, "short");
		d.flush();
		d.set_text(text, LONG);
		d.flush();
		assert!(d.node(label).layout.scroll_width > 100.0);
		d.remove_class(label, "one");
		d.set_text(text, "x");
		d.flush();
		d.set_text(text, LONG);
		d.flush();
		assert!(d.box_size(label).h > 20.0);
		assert_current(&mut d, "a replacement that wraps must resize its block");
	}

	#[test]
	fn a_text_change_computes_its_chain_whatever_its_siblings() {
		let work = |messages: usize, blocks: usize| {
			let mut d = doc(CHAT);
			let c = chat(&mut d, messages, blocks);
			d.flush();
			let _ = std::mem::take(&mut d.flush_times);
			d.set_text(c.text, LONG);
			d.flush();
			let laid_out = d.flush_times.laid_out;
			assert_current(&mut d, "a block's text grew");
			laid_out
		};
		let few = work(2, 2);
		assert!(few > 0);
		assert_eq!(work(40, 2), few, "the work grew with the transcript");
		// The blocks' margins are part of their measurements: cached with them.
		assert_eq!(work(2, 30), few, "the work grew with the message's blocks");
	}

	#[test]
	fn text_changes_keep_the_layout_a_full_one_gives() {
		let mut d = doc(CHAT);
		let c = chat(&mut d, 3, 2);
		assert_current(&mut d, "built");
		d.set_text(c.text, &LONG.repeat(3));
		assert_current(&mut d, "a block's text grew in the log");
		d.set_text(c.typed, &LONG.repeat(2));
		assert_current(&mut d, "the dock grew, the log gives up the height");
		d.set_text(c.text, "short");
		assert_current(&mut d, "the block's text shrank");
		let message = el(&mut d, c.log, Tag::Div, "msg");
		let p = el(&mut d, message, Tag::Div, "p");
		let appended = d.append_text(p, "a message appended to the log");
		assert_current(&mut d, "a message was appended");
		d.set_text(appended, LONG);
		d.set_text(c.text, LONG);
		assert_current(&mut d, "two texts grew after the append");
		d.remove(c.message);
		assert_current(&mut d, "a message was removed");
	}

	#[test]
	fn measuring_a_flex_row_with_a_known_cross_size_does_not_measure_child_baselines() {
		let mut d = doc(concat!(
			".row{display:flex;align-items:baseline;gap:10px;max-height:40px}",
			".item{width:50px;min-width:0;font:14px/20px sans-serif}",
		));
		let body = d.body();
		let row = el(&mut d, body, Tag::Div, "row");
		for text in ["one", "two"] {
			let item = el(&mut d, row, Tag::Div, "item");
			d.append_text(item, text);
		}
		d.flush();
		d.take_flush_times();

		let input = request(
			RunMode::ComputeSize,
			Size { width: None, height: Some(60.0) },
			Size::NONE,
			Size::MAX_CONTENT,
		);
		let layout = |doc: &mut Document, run_mode| {
			flex::layout(&mut Tree::new(doc), tid(row), super::LayoutInput { run_mode, ..input })
		};
		let measured = layout(&mut d, RunMode::ComputeSize);
		assert_eq!(measured.size, Size { width: 110.0, height: 40.0 });
		assert_eq!(d.take_flush_times().laid_out, 0);
		let placed = layout(&mut d, RunMode::PerformLayout);
		assert_eq!(placed.size, measured.size);
		assert!(placed.baselines.first.is_some());
	}

	#[test]
	fn a_width_change_wraps_cached_paragraphs_again() {
		let mut d = doc(CHAT);
		let c = chat(&mut d, 3, 2);
		d.flush();
		let wide = d.box_size(c.message).h;
		d.add_class(c.pane, "narrow");
		assert_current(&mut d, "the pane narrowed");
		assert!(d.box_size(c.message).h > wide, "the message wraps onto more lines");
		// Paragraphs shaped once wrap at each width they are asked for.
		d.set_text(c.text, LONG);
		assert_current(&mut d, "a text grew in the narrow pane");
		d.remove_class(c.pane, "narrow");
		d.set_text(c.text, "block 1");
		assert_current(&mut d, "the pane widened back");
		assert_eq!(d.box_size(c.message).h, wide);
		d.set_viewport(300.0, 200.0, 1.0);
		assert_current(&mut d, "the viewport shrank");
	}

	#[test]
	fn a_style_change_lays_a_cached_flex_item_out_again() {
		let mut d = doc(CHAT);
		let c = chat(&mut d, 3, 2);
		assert_current(&mut d, "built");
		// The log's last layout answers for it only while its style stands.
		d.add_class(c.log, "pad");
		assert_current(&mut d, "the log's padding grew");
		assert_eq!(d.node(c.log).layout.padding, crate::gfx::Insets::new(10.0, 20.0, 10.0, 20.0));
		d.set_text(c.text, LONG);
		assert_current(&mut d, "a text grew in the padded log");
		// A message's cached sizes go with its style.
		let before = d.box_size(c.message).h;
		d.add_class(c.message, "wide");
		assert_current(&mut d, "a message's padding grew");
		assert!(d.box_size(c.message).h >= before + 30.0);
		// `order` is no part of an item's own layout, but of its place.
		let first = d.children(c.log)[0];
		d.add_class(c.message, "first");
		assert_current(&mut d, "the last message moved first");
		assert!(d.node(c.message).layout.y < d.node(first).layout.y);
		d.add_class(c.log, "last");
		assert_current(&mut d, "the log moved under the dock");
		assert!(d.node(c.log).layout.y > d.node(c.dock).layout.y);
	}

	#[test]
	fn a_pass_with_nothing_flagged_lays_nothing_out() {
		let mut d = doc(CHAT);
		chat(&mut d, 3, 2);
		d.flush();
		let before = geometry(&d);
		let _ = std::mem::take(&mut d.flush_times);
		// Layout was asked for, and what asked is gone.
		d.layout.dirty = true;
		d.flush();
		assert_eq!((d.flush_times.laid_out, d.flush_times.emitted), (0, 0));
		assert_eq!(geometry(&d), before);
		// The viewport alone is a change.
		d.set_viewport(500.0, 400.0, 1.0);
		d.flush();
		assert!(d.flush_times.emitted > 0);
	}

	#[test]
	fn content_outgrowing_an_imposed_item_reaches_the_overflow_above_it() {
		// `.fill` takes the column's height whatever it holds and lets its
		// content overflow: the column scrolls as far as the text reaches.
		let mut d = doc(concat!(
			".col{display:flex;flex-direction:column;width:200px;height:100px;overflow:auto;",
			"font:14px/20px sans-serif}.fill{flex:1;min-height:0}",
		));
		let body = d.body();
		let col = el(&mut d, body, Tag::Div, "col");
		let fill = el(&mut d, col, Tag::Div, "fill");
		let text = d.append_text(fill, "one line");
		assert_current(&mut d, "built");
		let fits = d.scroll_size(col).h;
		d.set_text(text, &LONG.repeat(4));
		assert_current(&mut d, "the text outgrew its item");
		assert!(d.scroll_size(col).h > fits, "{:?}", d.scroll_size(col));
		d.set_text(text, "one line");
		assert_current(&mut d, "the text fits again");
		assert_eq!(d.scroll_size(col).h, fits);
	}

	#[test]
	fn a_baseline_moving_in_an_imposed_item_realigns_the_row_above_it() {
		// The row aligns `.side` with the first line inside `.fill`, an item
		// sized by its column alone; that line changes with the text.
		let mut d = doc(concat!(
			".row{display:flex;align-items:baseline;font:14px/20px sans-serif}",
			".col{display:flex;flex-direction:column;width:200px;height:120px}",
			".fill{flex:1;min-height:0}.tall{line-height:40px}",
		));
		let body = d.body();
		let row = el(&mut d, body, Tag::Div, "row");
		let side = el(&mut d, row, Tag::Div, "side");
		d.append_text(side, "side");
		let col = el(&mut d, row, Tag::Div, "col");
		let fill = el(&mut d, col, Tag::Div, "fill");
		let tall = el(&mut d, fill, Tag::Div, "tall");
		let above = d.append_text(tall, "");
		let below = el(&mut d, fill, Tag::Div, "below");
		d.append_text(below, "below");
		assert_current(&mut d, "built");
		d.set_text(above, "above");
		assert_current(&mut d, "a taller first line appeared");
		d.set_text(above, "");
		assert_current(&mut d, "the first line went again");
	}

	#[test]
	fn a_paragraph_answers_another_width_only_where_the_width_places_nothing() {
		// Each label is measured at its narrowest for its item's minimum, then
		// laid out in the 150px the item grows to: the same lines at both
		// widths, but the centered ones lie elsewhere.
		let mut d = doc(concat!(
			".row{display:flex;width:300px;font:14px/20px sans-serif;white-space:nowrap}",
			".i{flex:1}.c{text-align:center}",
		));
		let body = d.body();
		let row = el(&mut d, body, Tag::Div, "row");
		let left = el(&mut d, row, Tag::Div, "i");
		let left_text = d.append_text(left, "left");
		let centered = el(&mut d, row, Tag::Div, "i");
		d.add_class(centered, "c");
		let centered_text = d.append_text(centered, "mid");
		assert_current(&mut d, "built");
		let fragment = |item: NodeId, text: NodeId| {
			let ifc = d
				.node(item)
				.layout
				.inline
				.as_ref()
				.expect("the item's lines");
			ifc.span_rects(text).next().expect("the text's fragment")
		};
		assert_eq!(fragment(left, left_text).x, 0.0);
		let r = fragment(centered, centered_text);
		assert!((r.center().x - 75.0).abs() < 1.0, "centered in its item: {r:?}");
	}

	#[test]
	fn shaped_text_follows_what_it_was_shaped_from() {
		let mut d = doc(CHAT);
		let c = chat(&mut d, 2, 1);
		d.set_text(c.text, LONG);
		assert_current(&mut d, "built");
		// The holder restyled for its box alone: the same text in the same
		// faces, wrapped at another width.
		d.add_class(c.block, "in");
		assert_current(&mut d, "the block's padding grew");
		// Then for its font.
		let small = d.box_size(c.block).h;
		d.add_class(c.block, "big");
		assert_current(&mut d, "the block's font grew");
		assert!(d.box_size(c.block).h > small);
		// An inline element's style is its text's.
		d.add_class(c.who, "loud");
		assert_current(&mut d, "the span's weight and spacing changed");
		d.remove_class(c.who, "loud");
		d.remove_class(c.block, "big");
		assert_current(&mut d, "both went back");
		assert_eq!(d.box_size(c.block).h, small);
	}
}
