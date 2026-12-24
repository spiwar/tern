//! The document tree and its DOM-shaped mutation API.

use std::{
	any::{Any, TypeId},
	borrow::Cow,
	cell::{Cell, RefCell},
	collections::{VecDeque, hash_map::Entry},
	ops::{Index, IndexMut},
	rc::Rc,
};

use slotmap::SlotMap;
use smallvec::SmallVec;
use stencil_hash::{HashMap, HashSet};
use stencil_svg::eval::Element as SvgElement;
use stencil_thread::Later;

use crate::{
	Atom, Event, EventKind, InlineStyle, a11y, anim, css, gfx, input, layout, paint, style, text,
};

/// Most nodes whose storage one frame drops of what [`Document::discard`] took
/// out of the document: a few hundred microseconds of destructors at most.
const REAP_NODES: usize = 1024;
/// Document ms between the frames dropping them (a 120 Hz frame): never the
/// frame that discarded them.
const REAP_MS: f64 = 8.0;

#[derive(Clone, Copy)]
enum Disposal {
	Immediate,
	Deferred,
}

/// One frame's discarded storage. Transfer ownership from the slots without
/// copying node bodies or allocating a second set of them during a discard.
type ReapBatch = Vec<Box<Node>>;

slotmap::new_key_type! {
	/// Handle to a node in a [`Document`]. Stays valid until the node is removed; a removed
	/// node's id never aliases a later node (slotmap versioning). A removed id is still safe to
	/// use: it reads as an empty, detached text node (no parent, children, classes, attributes
	/// or text; [`Document::contains`] is false), changes through it are dropped and a node
	/// appended under it is removed too, so ids held across handlers, timers and re-renders
	/// never panic.
	pub struct NodeId;
}

/// HTML elements and native SVG content. `ui!` resolves tags by name.
///
/// [`Tag::Svg`] starts a native SVG viewport; its descendants use
/// [`Tag::SvgElement`] for SVG-specific elements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[expect(missing_docs, reason = "variants are the HTML tag names")]
pub enum Tag {
	Html,
	Body,
	Div,
	Span,
	A,
	Hr,
	Blockquote,
	Section,
	Header,
	Footer,
	Nav,
	Aside,
	Main,
	Article,
	Figure,
	Label,
	Button,
	I,
	B,
	Strong,
	Em,
	Del,
	Mark,
	P,
	Ul,
	Ol,
	Li,
	H1,
	H2,
	H3,
	H4,
	Pre,
	Code,
	Kbd,
	Table,
	Thead,
	Tbody,
	Tr,
	Th,
	Td,
	Dl,
	Dt,
	Dd,
	Input,
	Textarea,
	Img,
	Svg,
	/// An SVG-specific element inside an `svg` viewport.
	SvgElement(SvgElement),
}

impl Tag {
	/// The tag's HTML or SVG spelling.
	pub const fn name(self) -> &'static str {
		match self {
			Self::Html => "html",
			Self::Body => "body",
			Self::Div => "div",
			Self::Span => "span",
			Self::Section => "section",
			Self::Header => "header",
			Self::Footer => "footer",
			Self::Nav => "nav",
			Self::Aside => "aside",
			Self::Main => "main",
			Self::Article => "article",
			Self::Figure => "figure",
			Self::Label => "label",
			Self::Button => "button",
			Self::I => "i",
			Self::B => "b",
			Self::Strong => "strong",
			Self::Em => "em",
			Self::Del => "del",
			Self::Mark => "mark",
			Self::P => "p",
			Self::Ul => "ul",
			Self::Ol => "ol",
			Self::Li => "li",
			Self::H1 => "h1",
			Self::H2 => "h2",
			Self::H3 => "h3",
			Self::H4 => "h4",
			Self::Pre => "pre",
			Self::Code => "code",
			Self::Kbd => "kbd",
			Self::Table => "table",
			Self::Thead => "thead",
			Self::Tbody => "tbody",
			Self::Tr => "tr",
			Self::Th => "th",
			Self::Td => "td",
			Self::Dl => "dl",
			Self::Dt => "dt",
			Self::Dd => "dd",
			Self::Input => "input",
			Self::Textarea => "textarea",
			Self::Img => "img",
			Self::Svg => "svg",
			Self::A => "a",
			Self::Hr => "hr",
			Self::Blockquote => "blockquote",
			Self::SvgElement(element) => element.name(),
		}
	}

	/// The tag named `name` (the inverse of [`Tag::name`], also accepting
	/// case-folded SVG names for CSS), `None` for names the document
	/// has no element for. Type selectors and TSP `el` nodes resolve names here.
	pub const fn from_name(name: &str) -> Option<Self> {
		Some(match name.as_bytes() {
			b"html" => Self::Html,
			b"body" => Self::Body,
			b"div" => Self::Div,
			b"span" => Self::Span,
			b"a" => Self::A,
			b"hr" => Self::Hr,
			b"blockquote" => Self::Blockquote,
			b"section" => Self::Section,
			b"header" => Self::Header,
			b"footer" => Self::Footer,
			b"nav" => Self::Nav,
			b"aside" => Self::Aside,
			b"main" => Self::Main,
			b"article" => Self::Article,
			b"figure" => Self::Figure,
			b"label" => Self::Label,
			b"button" => Self::Button,
			b"i" => Self::I,
			b"b" => Self::B,
			b"strong" => Self::Strong,
			b"em" => Self::Em,
			b"del" => Self::Del,
			b"mark" => Self::Mark,
			b"p" => Self::P,
			b"ul" => Self::Ul,
			b"ol" => Self::Ol,
			b"li" => Self::Li,
			b"h1" => Self::H1,
			b"h2" => Self::H2,
			b"h3" => Self::H3,
			b"h4" => Self::H4,
			b"pre" => Self::Pre,
			b"code" => Self::Code,
			b"kbd" => Self::Kbd,
			b"table" => Self::Table,
			b"thead" => Self::Thead,
			b"tbody" => Self::Tbody,
			b"tr" => Self::Tr,
			b"th" => Self::Th,
			b"td" => Self::Td,
			b"dl" => Self::Dl,
			b"dt" => Self::Dt,
			b"dd" => Self::Dd,
			b"input" => Self::Input,
			b"textarea" => Self::Textarea,
			b"img" => Self::Img,
			b"svg" => Self::Svg,
			_ => {
				return match SvgElement::from_css_name(name) {
					Some(element) => Self::from_svg_element(element),
					None => None,
				};
			},
		})
	}

	/// Whether this is a text field (`input`, `textarea`): an editable value
	/// with caret, selection, IME composition and undo, laid out as the
	/// element's text.
	pub const fn is_text_field(self) -> bool {
		matches!(self, Self::Input | Self::Textarea)
	}

	/// Whether this is an SVG element below `svg`: styled by the cascade, never
	/// laid out, painted by the enclosing `svg`'s content painter. Layout,
	/// style invalidation and paint use it to keep SVG subtrees off the CSS box
	/// pipeline.
	pub const fn is_svg_content(self) -> bool {
		matches!(self, Self::SvgElement(_))
	}

	/// The DOM tag for a named SVG element. `svg` and `a` use the shared
	/// viewport and link tags; generic evaluator node kinds have no DOM tag.
	pub const fn from_svg_element(element: SvgElement) -> Option<Self> {
		match element {
			SvgElement::Svg => Some(Self::Svg),
			SvgElement::A => Some(Self::A),
			_ if element.name().is_empty() => None,
			_ => Some(Self::SvgElement(element)),
		}
	}

	/// The evaluator's element identity for this tag in an SVG subtree.
	pub const fn svg_element(self) -> Option<SvgElement> {
		match self {
			Self::Svg => Some(SvgElement::Svg),
			Self::A => Some(SvgElement::A),
			Self::SvgElement(element) => Some(element),
			_ => None,
		}
	}
}

/// What a node is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeKind {
	/// An element with a tag.
	Element(Tag),
	/// A text node (styled by its parent element).
	Text(String),
}

/// An attribute value. `Bool(false)` means the attribute is absent.
#[derive(Clone, Debug, PartialEq)]
pub enum AttrValue {
	/// Text value.
	Str(Cow<'static, str>),
	/// Presence flag (`hidden`, `checked`); `true` matches `[attr]` with value
	/// `""`.
	Bool(bool),
	/// Numeric value; matches attribute selectors by its shortest decimal text.
	Num(f64),
}

impl AttrValue {
	/// The value as attribute-selector text (`None` when absent).
	pub fn text(&self) -> Option<Cow<'_, str>> {
		match self {
			Self::Str(s) => Some(Cow::Borrowed(s)),
			Self::Bool(true) => Some(Cow::Borrowed("")),
			Self::Bool(false) => None,
			Self::Num(n) => Some(Cow::Owned(n.to_string())),
		}
	}
}

impl From<&'static str> for AttrValue {
	fn from(s: &'static str) -> Self {
		Self::Str(Cow::Borrowed(s))
	}
}
impl From<String> for AttrValue {
	fn from(s: String) -> Self {
		Self::Str(Cow::Owned(s))
	}
}
impl From<Cow<'static, str>> for AttrValue {
	fn from(s: Cow<'static, str>) -> Self {
		Self::Str(s)
	}
}
impl From<bool> for AttrValue {
	fn from(b: bool) -> Self {
		Self::Bool(b)
	}
}
impl From<f64> for AttrValue {
	fn from(n: f64) -> Self {
		Self::Num(n)
	}
}
impl From<f32> for AttrValue {
	fn from(n: f32) -> Self {
		Self::Num(f64::from(n))
	}
}
impl From<i32> for AttrValue {
	fn from(n: i32) -> Self {
		Self::Num(f64::from(n))
	}
}
impl From<u32> for AttrValue {
	fn from(n: u32) -> Self {
		Self::Num(f64::from(n))
	}
}
impl From<usize> for AttrValue {
	fn from(n: usize) -> Self {
		Self::Num(n as f64)
	}
}

/// State flags that `:hover`, `:active`, `:focus`, `:focus-visible` and
/// `:focus-within` match against, maintained by [`crate::input`], and
/// `:-stencil-backdrop-dark` / `-light` / `-busy`, maintained by
/// [`crate::sense`].
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ElementState(u8);

impl ElementState {
	/// Primary button is pressed on the element or a descendant.
	pub const ACTIVE: Self = Self(1 << 1);
	/// The element senses its backdrop and finds it busy (text or detail).
	pub const BACKDROP_BUSY: Self = Self(1 << 6);
	/// The element senses its backdrop and finds it dark.
	pub const BACKDROP_DARK: Self = Self(1 << 5);
	/// The element senses its backdrop and finds it light.
	pub const BACKDROP_LIGHT: Self = Self(1 << 7);
	/// The element has keyboard focus.
	pub const FOCUS: Self = Self(1 << 2);
	/// Focus should show a ring (keyboard-initiated focus, or any focused text
	/// input).
	pub const FOCUS_VISIBLE: Self = Self(1 << 3);
	/// The element or a descendant has focus.
	pub const FOCUS_WITHIN: Self = Self(1 << 4);
	/// Pointer is over the element or a descendant.
	pub const HOVER: Self = Self(1);

	/// Whether every flag in `flags` is set.
	pub const fn contains(self, flags: Self) -> bool {
		self.0 & flags.0 == flags.0
	}

	/// The flags set in both `self` and `other`.
	pub(crate) const fn intersection(self, other: Self) -> Self {
		Self(self.0 & other.0)
	}

	/// Sets or clears `flags`.
	pub const fn set(&mut self, flags: Self, on: bool) {
		if on {
			self.0 |= flags.0;
		} else {
			self.0 &= !flags.0;
		}
	}
}

/// Pending work for a node, consumed by the pipeline stages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Dirty(u16);

impl Dirty {
	/// Animated values changed: re-apply the animation overlay onto the base
	/// style.
	pub const ANIMATED: Self = Self(1 << 2);
	/// Re-run the cascade with the cached selector matches (no re-match):
	/// SVG presentation attributes or the viewport its values read changed
	/// ([`Document::mark_cascade`]).
	pub const CASCADE: Self = Self(1 << 5);
	/// Painted content or geometry changed; consumed by paint, independently
	/// of layout and composite-only invalidation.
	pub const CONTENT: Self = Self(1 << 6);
	/// Some descendant has `STYLE` or `ANIMATED` set (lets restyle skip clean
	/// subtrees).
	pub const DESCENDANT: Self = Self(1 << 1);
	/// Box geometry must be recomputed.
	pub const LAYOUT: Self = Self(1 << 3);
	/// Some descendant has `LAYOUT` set (lets layout find dirty nodes without
	/// visiting clean subtrees).
	pub const LAYOUT_DESCENDANT: Self = Self(1 << 7);
	/// The node's output changed, including composite-only changes.
	pub const PAINT: Self = Self(1 << 4);
	/// The node and its subtree need the cascade re-run (classes, attributes,
	/// state or inline style changed; selectors may depend on ancestors).
	pub const STYLE: Self = Self(1);
	/// Text changed; try replacing its shaped paragraph before laying out.
	pub(crate) const TEXT: Self = Self(1 << 8);

	/// Whether every flag in `flags` is set.
	pub const fn contains(self, flags: Self) -> bool {
		self.0 & flags.0 == flags.0
	}

	/// Whether any flag in `flags` is set.
	pub const fn intersects(self, flags: Self) -> bool {
		self.0 & flags.0 != 0
	}

	/// Sets `flags`.
	pub const fn insert(&mut self, flags: Self) {
		self.0 |= flags.0;
	}

	/// Clears `flags`.
	pub const fn remove(&mut self, flags: Self) {
		self.0 &= !flags.0;
	}
}

impl std::ops::BitOr for Dirty {
	type Output = Self;

	fn bitor(self, rhs: Self) -> Self {
		Self(self.0 | rhs.0)
	}
}

/// Handle to an image registered with [`Document::add_image_for`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ImageKey(u64);

/// Images still live when their node leaves. Early eviction unlinks just
/// the evicted key, even when the owner is a cache holding many images.
struct OwnedImages(SmallVec<[ImageKey; 2]>);

/// A registered image: pixel data until uploaded, then the renderer's id.
#[derive(Debug)]
pub struct ImageEntry {
	/// Pixels awaiting upload (taken by [`Document::prepare_images`]).
	pub pending:          Option<gfx::ImageData>,
	/// Renderer handle once uploaded.
	pub uploaded:         Option<gfx::ImageId>,
	/// Pixel size.
	pub size:             [u32; 2],
	/// Pixel layout.
	pub format:           gfx::ImageFormat,
	pub(crate) mipmapped: bool,
	/// Regions [`Document::update_image`] rewrote since the last
	/// [`Document::prepare_images`].
	pub(crate) patches:   Patches,
	/// An engine's buffer awaiting import (taken by
	/// [`Document::prepare_images`]); dropping it hands the buffer back.
	#[cfg(target_os = "macos")]
	pub(crate) external:  Option<gfx::ExternalImage>,
	/// Reverse link for cache eviction. Imported buffers have no pixel owner.
	owner:                Option<NodeId>,
}

/// Rewritten regions of an uploaded image awaiting
/// [`Document::prepare_images`]: each region's rows packed into one arena
/// that is reused frame after frame.
#[derive(Default)]
pub struct Patches {
	/// The packed rows of every region, back to back.
	bytes:   Vec<u8>,
	/// Each region (clipped to the image) with the offset of its rows in
	/// `bytes`, oldest first.
	regions: Vec<(gfx::ImageRegion, usize)>,
}

impl std::fmt::Debug for Patches {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Patches")
			.field("regions", &self.regions.len())
			.field("bytes", &self.bytes.len())
			.finish()
	}
}

impl Patches {
	/// Queues `region` (clipped, non-empty) of `bpp`-byte pixels whose rows
	/// start `stride` bytes apart in `pixels`. Earlier regions it covers are
	/// dropped and the arena compacted once dropped bytes outweigh the live
	/// ones, so updates arriving while no frame takes them (a hidden window)
	/// stay bounded by what is still to write.
	fn push(&mut self, region: gfx::ImageRegion, bpp: usize, pixels: &[u8], stride: usize) {
		let len = |r: &gfx::ImageRegion| r.width as usize * r.height as usize * bpp;
		self.regions.retain(|(old, _)| !covers(&region, old));
		let live: usize = self.regions.iter().map(|(r, _)| len(r)).sum();
		if self.bytes.len() > 2 * live {
			let mut to = 0;
			for (r, at) in &mut self.regions {
				let n = len(r);
				self.bytes.copy_within(*at..*at + n, to);
				*at = to;
				to += n;
			}
			self.bytes.truncate(to);
		}
		let at = self.bytes.len();
		let row = region.width as usize * bpp;
		self.bytes.reserve(len(&region));
		for src in pixels.chunks(stride).take(region.height as usize) {
			self.bytes.extend_from_slice(&src[..row]);
		}
		self.regions.push((region, at));
	}

	/// Writes the queued regions of `bpp`-byte pixels into renderer image
	/// `id` and empties the queue, keeping its memory for the next ones.
	pub(crate) fn apply(
		&mut self,
		renderer: &mut gfx::Renderer,
		gpu: &gfx::Gpu,
		id: gfx::ImageId,
		bpp: usize,
	) {
		for &(region, at) in &self.regions {
			let row = region.width as usize * bpp;
			let rows = &self.bytes[at..at + row * region.height as usize];
			renderer.update_image(gpu, id, region, rows, row);
		}
		self.regions.clear();
		self.bytes.clear();
	}
}

/// Whether region `a` holds every pixel of region `b`.
const fn covers(a: &gfx::ImageRegion, b: &gfx::ImageRegion) -> bool {
	a.x <= b.x && a.y <= b.y && a.x + a.width >= b.x + b.width && a.y + a.height >= b.y + b.height
}

/// Writes `region` (clipped to the image, non-empty) of rows `stride` bytes
/// apart in `pixels` into `data`, which the image uploads later. Pixels the
/// upload would zero-pad are zeroed first.
fn patch_pending(
	data: &mut gfx::ImageData,
	region: gfx::ImageRegion,
	pixels: &[u8],
	stride: usize,
) {
	let bpp = data.format.bytes_per_pixel();
	let width = data.width as usize * bpp;
	let len = width * data.height as usize;
	if data.bytes.len() < len {
		data.bytes.resize(len, 0);
	}
	let row = region.width as usize * bpp;
	let lines = pixels.chunks(stride).take(region.height as usize);
	for (y, src) in lines.enumerate() {
		let at = (region.y as usize + y) * width + region.x as usize * bpp;
		data.bytes[at..at + row].copy_from_slice(&src[..row]);
	}
}

/// One node of the document.
pub struct Node {
	/// Element or text.
	pub kind:                 NodeKind,
	/// Parent node (`None` for the root and detached subtrees).
	pub parent:               Option<NodeId>,
	/// Children in document order, including generated pseudo-element nodes
	/// (`::before` first, `::marker` before it, `::after` last).
	pub children:             Vec<NodeId>,
	/// Set on nodes the style stage generates for `::before`, `::after` and
	/// `::marker`. They are styled from the pseudo-element rules, laid out and
	/// painted like elements, skipped by DOM text/child APIs, and
	/// created/removed only by [`crate::style`].
	pub pseudo:               Option<css::PseudoElement>,
	/// Class list in insertion order, without duplicates.
	pub classes:              SmallVec<[Atom; 4]>,
	/// Attributes in insertion order.
	pub attrs:                SmallVec<[(Atom, AttrValue); 2]>,
	/// Inline style (highest-priority normal declarations); `None` when empty.
	pub inline:               Option<Box<InlineStyle>>,
	/// Interaction state for pseudo-classes.
	pub element_state:        ElementState,
	/// Pending pipeline work.
	pub(crate) dirty:         Dirty,
	/// SVG `<style>` elements in this subtree, including a detached subtree.
	svg_styles:               u32,
	/// This is an SVG `<style>` or a descendant whose text belongs to it.
	in_svg_style:             bool,
	/// Scroll offset in CSS px (scroll containers only).
	pub scroll:               gfx::Vec2,
	/// Natural size of replaced content (`svg`, `img`, painted content), used
	/// when CSS leaves the size `auto`.
	pub intrinsic:            Option<gfx::Size>,
	/// App-drawn content (icons, diagrams, a terminal grid), drawn in the
	/// content box above the background and borders and below children
	/// ([`Document::set_painted`]).
	pub(crate) painted:       Option<Rc<crate::painted::Slot>>,
	/// Membership in the paint-root and anchored-box lists. Hot paint and
	/// layout walks test these bits rather than searching the open layers.
	pub(crate) layer_flags:   u8,
	/// Cascade output.
	pub(crate) style:         style::NodeStyle,
	/// Running transitions and animations.
	pub(crate) anim:          anim::NodeAnim,
	/// Box geometry.
	pub(crate) layout:        layout::NodeLayout,
	/// Paint caches and layer bookkeeping.
	pub(crate) paint:         paint::NodePaint,
	/// Text-field and pointer bookkeeping.
	pub(crate) input:         crate::lazy::Lazy<input::NodeInput>,
	/// The text revision captured by UTF-8 boundary points.
	pub(crate) text_revision: u64,
	/// `content-visibility: auto` relevance ([`crate::visibility`]).
	pub(crate) visibility:    crate::visibility::Visibility,
	/// The element extensions tracking it, by
	/// [`crate::extension::ExtensionId::bit`] ([`crate::extension::Interest`]).
	pub(crate) tracked:       u64,
}

impl Node {
	#[inline]
	fn new(kind: NodeKind) -> Self {
		let in_svg_style = matches!(kind, NodeKind::Element(Tag::SvgElement(SvgElement::Style)));
		let mut dirty = Dirty::STYLE | Dirty::PAINT | Dirty::CONTENT;
		// SVG content is painted by its owner but is never laid out.
		if !matches!(kind, NodeKind::Element(tag) if tag.is_svg_content()) {
			dirty.insert(Dirty::LAYOUT);
		}
		Self {
			kind,
			parent: None,
			children: Vec::new(),
			pseudo: None,
			classes: SmallVec::new(),
			attrs: SmallVec::new(),
			inline: None,
			element_state: ElementState::default(),
			dirty,
			svg_styles: u32::from(in_svg_style),
			in_svg_style,
			scroll: gfx::Vec2::ZERO,
			intrinsic: None,
			painted: None,
			layer_flags: 0,
			style: style::NodeStyle::default(),
			anim: anim::NodeAnim::default(),
			layout: layout::NodeLayout::default(),
			paint: paint::NodePaint::default(),
			input: crate::lazy::Lazy::default(),
			text_revision: 0,
			visibility: crate::visibility::Visibility::default(),
			tracked: 0,
		}
	}

	/// What a removed id reads as ([`Nodes`]): an empty, detached text node
	/// with no pending work.
	fn vacant() -> Self {
		Self { dirty: Dirty::default(), ..Self::new(NodeKind::Text(String::new())) }
	}

	/// The element tag (`None` for text nodes).
	pub const fn tag(&self) -> Option<Tag> {
		match self.kind {
			NodeKind::Element(tag) => Some(tag),
			NodeKind::Text(_) => None,
		}
	}

	/// Whether it has [`crate::Painted`] content (inspectors and tests;
	/// [`Document::painted`] reaches it typed).
	pub const fn has_painted(&self) -> bool {
		self.painted.is_some()
	}

	/// Whether this is a text node.
	pub const fn is_text(&self) -> bool {
		matches!(self.kind, NodeKind::Text(_))
	}

	/// The offset paint shifts a scroll container's content by: the scroll
	/// offset plus the rubber-band overscroll of a touch pan
	/// ([`input::NodeInput::overscroll`]), which may lie outside the
	/// scrollable range. It rounds to whole device pixels (`scale` per CSS
	/// px), the grid box edges snap to, so a slow pan moves every child on
	/// the same frame instead of each crossing its own rounding threshold
	/// (`scroll` stays fractional).
	pub fn painted_scroll(&self, scale: f32) -> gfx::Vec2 {
		let over = self.input.overscroll;
		gfx::Vec2::new(
			crate::paint::geometry::snap(self.scroll.x + over.x, scale),
			crate::paint::geometry::snap(self.scroll.y + over.y, scale),
		)
	}

	/// Whether the class list contains `class`.
	pub fn has_class(&self, class: Atom) -> bool {
		self.classes.contains(&class)
	}

	/// The attribute value, if present.
	pub fn attr(&self, name: Atom) -> Option<&AttrValue> {
		self
			.attrs
			.iter()
			.find(|(n, _)| *n == name)
			.map(|(_, v)| v)
			.filter(|v| **v != AttrValue::Bool(false))
	}
}

/// A document's nodes by [`NodeId`], attached or not. Indexing never panics:
/// a removed id reads as a vacant node, and writes through one land in a
/// scratch node reset on every use, so they are dropped.
pub struct Nodes {
	/// Keep only handles in vacant slots after a large subtree goes away.
	/// Growing the slot map moves pointers, not the live nodes' storage.
	map:     SlotMap<NodeId, Box<Node>>,
	/// What a removed id reads as.
	vacant:  Node,
	/// Where writes through a removed id go.
	scratch: Node,
}

impl Default for Nodes {
	fn default() -> Self {
		Self { map: SlotMap::with_key(), vacant: Node::vacant(), scratch: Node::vacant() }
	}
}

impl Nodes {
	/// The node for `id` while it is live.
	pub fn get(&self, id: NodeId) -> Option<&Node> {
		self.map.get(id).map(Box::as_ref)
	}

	/// The node for `id` while it is live, mutably.
	pub(crate) fn get_mut(&mut self, id: NodeId) -> Option<&mut Node> {
		self.map.get_mut(id).map(Box::as_mut)
	}

	/// Whether `id` is live.
	pub fn contains_key(&self, id: NodeId) -> bool {
		self.map.contains_key(id)
	}

	/// How many nodes are live.
	#[expect(clippy::len_without_is_empty, reason = "a document always holds its root and body")]
	pub fn len(&self) -> usize {
		self.map.len()
	}

	/// The live ids.
	pub fn keys(&self) -> impl Iterator<Item = NodeId> + '_ {
		self.map.keys()
	}

	/// The live nodes with their ids.
	pub fn iter(&self) -> impl Iterator<Item = (NodeId, &Node)> + '_ {
		self.map.iter().map(|(id, node)| (id, node.as_ref()))
	}

	/// The live nodes with their ids, mutably.
	pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = (NodeId, &mut Node)> + '_ {
		self.map.iter_mut().map(|(id, node)| (id, node.as_mut()))
	}

	/// Allocate first so the constructor can write directly into the box.
	fn insert(&mut self, kind: NodeKind) -> NodeId {
		self
			.map
			.insert(Box::write(Box::new_uninit(), Node::new(kind)))
	}

	/// Takes `id`'s node out: the id is dead from here on.
	fn take(&mut self, id: NodeId) -> Option<Box<Node>> {
		self.map.remove(id)
	}
}

impl Index<NodeId> for Nodes {
	type Output = Node;

	fn index(&self, id: NodeId) -> &Node {
		self.get(id).unwrap_or(&self.vacant)
	}
}

impl IndexMut<NodeId> for Nodes {
	#[inline]
	fn index_mut(&mut self, id: NodeId) -> &mut Node {
		// Split so the live-node lookup inlines into hot loops; building a
		// vacant node is large and rare.
		match self.map.get_mut(id) {
			Some(node) => node,
			None => Self::reset_scratch(&mut self.scratch),
		}
	}
}

impl Nodes {
	/// Resets and returns the scratch node writes through a removed id land in.
	#[cold]
	#[inline(never)]
	fn reset_scratch(scratch: &mut Node) -> &mut Node {
		*scratch = Node::vacant();
		scratch
	}
}

/// Elements with the same `id` or `<label for>` value, including detached
/// subtrees. Membership changes invalidate just this bucket; moving an
/// ancestor invalidates the winner through the document's topology counter.
#[derive(Default)]
struct IdBucket {
	nodes: SmallVec<[NodeId; 1]>,
	first: Cell<Option<(u64, Option<NodeId>)>>,
}

#[derive(Default)]
struct IdIndex(HashMap<Cow<'static, str>, IdBucket>);

impl IdIndex {
	fn is_empty(&self) -> bool {
		self.0.is_empty()
	}

	fn insert(&mut self, node: NodeId, value: &AttrValue) {
		let Some(id) = value.text().filter(|id| !id.is_empty()) else {
			return;
		};
		let bucket = if let Some(bucket) = self.0.get_mut(id.as_ref()) {
			bucket.first.set(None);
			bucket
		} else {
			let key = match value {
				AttrValue::Str(value) => value.clone(),
				_ => Cow::Owned(id.into_owned()),
			};
			self.0.entry(key).or_default()
		};
		bucket.nodes.push(node);
	}

	fn remove(&mut self, node: NodeId, value: &AttrValue) {
		let Some(id) = value.text() else {
			return;
		};
		if let Some(bucket) = self.0.get_mut(id.as_ref()) {
			bucket.nodes.retain(|other| *other != node);
			if bucket.nodes.is_empty() {
				self.0.remove(id.as_ref());
			} else {
				bucket.first.set(None);
			}
		}
	}

	fn first(&self, doc: &Document, id: &str) -> Option<NodeId> {
		let bucket = self.0.get(id)?;
		if let Some((generation, first)) = bucket.first.get()
			&& generation == doc.topology_gen
		{
			return first;
		}
		let first = match bucket.nodes.as_slice() {
			[only] => doc.is_attached(*only).then_some(*only),
			nodes => nodes
				.iter()
				.copied()
				.filter(|&node| doc.is_attached(node))
				.min_by(|&a, &b| doc.compare_tree_order(a, b)),
		};
		bucket.first.set(Some((doc.topology_gen, first)));
		first
	}
}

/// A retained document: `html > body > …`, styled by registered stylesheets.
pub struct Document {
	/// All nodes, attached or not.
	pub nodes: Nodes,
	root: NodeId,
	body: NodeId,
	ids: IdIndex,
	label_fors: IdIndex,
	/// Changes only when elements join or leave a child list.
	topology_gen: u64,
	fragments: RefCell<FragmentUsers>,
	resource_urls: RefCell<FragmentUsers>,
	/// Viewport size in CSS px.
	pub viewport: gfx::Size,
	/// Device pixels per CSS px.
	pub scale: f32,
	/// `prefers-reduced-motion: reduce`.
	pub reduced_motion: bool,
	/// `prefers-reduced-transparency: reduce`; custom painters use opaque
	/// materials; requires `reduce-transparency`.
	#[cfg(feature = "reduce-transparency")]
	pub reduced_transparency: bool,
	/// `prefers-contrast: more`; controls should retain clear boundaries.
	pub increased_contrast: bool,
	/// State must remain distinguishable without semantic color alone.
	pub differentiate_without_color: bool,
	/// `prefers-color-scheme`: the appearance the document follows.
	pub color_scheme: css::Scheme,
	/// The host's settings and capabilities ([`Document::set_host_config`]).
	pub(crate) host: crate::HostConfig,
	/// Document timeline time in ms (set by [`Document::set_time`] and
	/// [`Document::update`]).
	pub now: f64,
	/// Refresh timestamp when the driver has a clock independent of `now`.
	pub(crate) refresh_time: Option<f64>,
	/// Linear display-frame sequence, including an outstanding app phase.
	pub(crate) frames: crate::frame::FrameSequence,
	/// Backdrop sensing: where sensing layers' statistics arrive
	/// ([`crate::sense`]).
	pub(crate) senses: crate::sense::Senses,
	/// The driver's wake for worker results; it may attach after work starts.
	pub(crate) work_wake: Later,
	/// The earliest frame explicitly requested, by the app or the engine.
	pub(crate) wake: Option<f64>,
	/// Those requests that may need app work, each until its time comes: an
	/// app tick that is skipped ([`Document::wake_at`]) does not ask again.
	pub(crate) app_wakes: SmallVec<[f64; 4]>,
	/// Out of sight ([`Document::set_occluded`]): animation steps, timed
	/// painters and the caret blink ask for no frames.
	pub(crate) occluded: bool,
	/// Fonts for shaping and glyph rasterization.
	pub fonts: text::FontSystem,
	/// Registered images.
	pub images: HashMap<ImageKey, ImageEntry>,
	/// Optional seek hooks for time-driven custom painters.
	pub(crate) painter_timelines: HashMap<NodeId, crate::PainterTimeline>,
	/// Element extensions' instances and the built-ins' state
	/// ([`crate::extension`]).
	pub(crate) extensions: crate::extension::Extensions,
	next_image: u64,
	/// Stylesheets and cascade state.
	pub(crate) styles: style::Styles,
	/// Animation timeline state.
	pub(crate) anim: anim::AnimState,
	/// Layout state.
	pub(crate) layout: layout::LayoutState,
	/// Display list and layer caches.
	pub(crate) paint: paint::PaintState,
	/// Fragment work of the paints since the last take
	/// ([`Document::take_paint_counts`]), read by the window's perf sampler.
	pub(crate) paint_counts: paint::PaintCounts,
	/// Pointer, focus and scroll state.
	pub(crate) input: input::InputState,
	pub(crate) layers: crate::top_layer::Layers,
	/// Accessibility tree bookkeeping.
	pub(crate) a11y: a11y::A11yState,
	/// Style and layout time accumulated since [`Document::take_flush_times`]
	/// (frame profiling).
	pub(crate) flush_times: crate::FlushTimes,
	/// Inputs to the last completed geometry flush, before its extension hooks.
	pub(crate) flush_stamp: Option<crate::frame::FlushStamp>,
	/// The elements behind `flush_times`, recorded while set (a driver's
	/// diagnostic; takes them with `flush_times`).
	#[cfg(feature = "inspect")]
	pub(crate) work_trace: Option<crate::WorkTrace>,
	/// Retained subtree captures ([`crate::snapshot`]).
	pub(crate) snapshots: crate::snapshot::SnapshotState,
	/// Screenshots ([`crate::screenshot`]).
	#[cfg(feature = "capture")]
	pub(crate) screenshot: crate::screenshot::ScreenshotState,
	/// One-off SVG renders waiting for a paint ([`crate::picture`]).
	#[cfg(native)]
	pub(crate) pictures: crate::picture::PictureState,
	/// Native view slots and holes ([`crate::native_view`]).
	pub(crate) native_views: crate::native_view::NativeViews,
	/// `content-visibility` relevance ([`crate::visibility`]).
	pub(crate) visibility: crate::visibility::VisibilityState,
	/// Engine virtual containers by container element ([`crate::items`]).
	pub(crate) virtuals: HashMap<NodeId, crate::items::Virtual>,
	/// Projection prefixes by owning block, including ordinary reply containers.
	pub(crate) item_prefixes: HashMap<NodeId, SmallVec<[NodeId; 4]>>,
	/// Reverse ownership so a fold decoration transferred to another item
	/// cannot be detached later by its former owner.
	pub(crate) item_prefix_owner: HashMap<NodeId, NodeId>,
	/// Layout-pass motion and exits, keyed only by opted-in nodes.
	pub(crate) layout_motion: crate::layout_motion::State,
	/// Closure-driven virtuals awaiting another refresh to bind their next band.
	pub(crate) banded_items: SmallVec<[NodeId; 1]>,
	/// Nested host layout batches defer persistent item measurements.
	pub(crate) layout_batch: u32,
	/// Containers laid out, or whose windows were held, while a batch was
	/// open: its commit measures and checks them again.
	pub(crate) item_measurements: HashSet<NodeId>,
	/// Scroll anchors by scroll container ([`crate::anchor`]).
	pub(crate) anchors: HashMap<NodeId, crate::anchor::Anchor>,
	/// What virtualized items' elements left behind ([`crate::memo`]).
	pub(crate) memos: crate::memo::Memos,
	/// Components' typed per-node state ([`crate::state`]).
	pub(crate) states: crate::state::NodeStates,
	/// Timers and animation-finish callbacks ([`crate::callbacks`]).
	pub(crate) callbacks: crate::callbacks::Callbacks,
	/// Dead node storage across all subtrees, with one root timer for the head.
	discarded: VecDeque<ReapBatch>,
	reap_at: f64,
	/// One-shot callbacks waiting for retained subtree captures.
	pub(crate) snapshot_callbacks: crate::snapshot::SnapshotCallbacks,
	/// Drivers' and extensions' typed per-document state, one value per type
	/// ([`Document::ext`]).
	exts: HashMap<TypeId, Box<dyn Any>>,
	/// Elements moved since the last layout whose old boxes cannot serve
	/// as scroll anchors ([`crate::anchor`]).
	pub(crate) unplaced: HashSet<NodeId>,
	/// Change counter (see [`Document::generation`]).
	generation: u64,
	/// See [`Document::structure_generation`].
	structure: u64,
	/// Changes to scroll offsets and overscroll (see
	/// [`Document::placement_epoch`]).
	pub(crate) scroll_epoch: u64,
}

#[derive(Default)]
struct FragmentUsers {
	by_id:   HashMap<Rc<str>, HashSet<NodeId>>,
	by_node: HashMap<NodeId, HashMap<Rc<str>, u8>>,
}

impl FragmentUsers {
	fn remove(&mut self, node: NodeId) {
		if let Some(keys) = self.by_node.remove(&node) {
			for key in keys.keys() {
				Self::unlink(&mut self.by_id, key, node);
			}
		}
	}

	fn unlink(index: &mut HashMap<Rc<str>, HashSet<NodeId>>, key: &str, node: NodeId) {
		if let Some(users) = index.get_mut(key) {
			users.remove(&node);
			if users.is_empty() {
				index.remove(key);
			}
		}
	}

	fn replace(&mut self, node: NodeId, scope: FragmentUse, reads: SmallVec<[Rc<str>; 4]>) {
		if reads.is_empty() && !self.by_node.contains_key(&node) {
			return;
		}
		let bit = 1 << (scope as u8);
		let current = self.by_node.entry(node).or_default();
		for flags in current.values_mut() {
			*flags &= !bit;
		}
		for key in reads {
			if let Some(flags) = current.get_mut(&key) {
				*flags |= bit;
			} else {
				self.by_id.entry(Rc::clone(&key)).or_default().insert(node);
				current.insert(key, bit);
			}
		}
		current.retain(|key, flags| {
			if *flags != 0 {
				return true;
			}
			Self::unlink(&mut self.by_id, key, node);
			false
		});
		if current.is_empty() {
			self.by_node.remove(&node);
		}
	}
}

/// One independently recorded part of a native consumer. Retaining one
/// part must not drop references belonging to any of the others.
#[derive(Clone, Copy)]
pub enum FragmentUse {
	Content,
	Clip,
	Mask,
	Filter,
	Backdrop,
	Background,
}

/// References reached by one evaluation, including missing targets. Query
/// evaluations don't publish a dependency set in place of painted content.
#[derive(Default)]
pub struct FragmentReads {
	ids:  RefCell<SmallVec<[Rc<str>; 4]>>,
	urls: RefCell<SmallVec<[Rc<str>; 4]>>,
}

impl FragmentReads {
	pub(crate) fn id(&self, doc: &Document, id: &str) {
		Self::note(&self.ids, &doc.fragments, id);
	}

	pub(crate) fn url(&self, doc: &Document, url: &str) {
		Self::note(&self.urls, &doc.resource_urls, url.trim());
	}

	fn note(reads: &RefCell<SmallVec<[Rc<str>; 4]>>, index: &RefCell<FragmentUsers>, key: &str) {
		let mut reads = reads.borrow_mut();
		if reads.iter().rev().take(4).any(|seen| seen.as_ref() == key) {
			return;
		}
		let key = index
			.borrow()
			.by_id
			.get_key_value(key)
			.map_or_else(|| Rc::from(key), |(key, _)| Rc::clone(key));
		reads.push(key);
	}
}

impl Default for Document {
	fn default() -> Self {
		Self::new()
	}
}

impl Document {
	/// An empty `html > body` document with a 800×600 viewport at scale 1.
	pub fn new() -> Self {
		let mut nodes = Nodes::default();
		let root = nodes.insert(NodeKind::Element(Tag::Html));
		let body = nodes.insert(NodeKind::Element(Tag::Body));
		nodes[body].parent = Some(root);
		nodes[root].children.push(body);
		let mut paint = paint::PaintState::default();
		paint.created(root);
		paint.created(body);
		let mut doc = Self {
			nodes,
			root,
			body,
			ids: IdIndex::default(),
			label_fors: IdIndex::default(),
			topology_gen: 0,
			fragments: RefCell::default(),
			resource_urls: RefCell::default(),
			viewport: gfx::Size::new(800.0, 600.0),
			scale: 1.0,
			reduced_motion: false,
			#[cfg(feature = "reduce-transparency")]
			reduced_transparency: false,
			increased_contrast: false,
			differentiate_without_color: false,
			color_scheme: css::Scheme::Light,
			host: crate::HostConfig::default(),
			now: 0.0,
			refresh_time: None,
			frames: crate::frame::FrameSequence::Advanced(0),
			senses: crate::sense::Senses::default(),
			work_wake: Later::default(),
			wake: None,
			app_wakes: SmallVec::new(),
			occluded: false,
			fonts: text::FontSystem::new(),
			images: HashMap::default(),
			painter_timelines: HashMap::default(),
			extensions: crate::extension::Extensions::new(),
			next_image: 0,
			styles: style::Styles::default(),
			anim: anim::AnimState::default(),
			layout: layout::LayoutState::default(),
			paint,
			paint_counts: paint::PaintCounts::default(),
			input: input::InputState::default(),
			layers: crate::top_layer::Layers::default(),
			a11y: a11y::A11yState::default(),
			flush_times: crate::FlushTimes::default(),
			flush_stamp: None,
			#[cfg(feature = "inspect")]
			work_trace: None,
			snapshots: crate::snapshot::SnapshotState::default(),
			#[cfg(feature = "capture")]
			screenshot: crate::screenshot::ScreenshotState::default(),
			#[cfg(native)]
			pictures: crate::picture::PictureState::default(),
			native_views: crate::native_view::NativeViews::default(),
			visibility: crate::visibility::VisibilityState::default(),
			virtuals: HashMap::default(),
			item_prefixes: HashMap::default(),
			item_prefix_owner: HashMap::default(),
			layout_motion: crate::layout_motion::State::default(),
			banded_items: SmallVec::new(),
			layout_batch: 0,
			item_measurements: HashSet::default(),
			anchors: HashMap::default(),
			memos: crate::memo::Memos::default(),
			states: crate::state::NodeStates::default(),
			callbacks: crate::callbacks::Callbacks::default(),
			discarded: VecDeque::new(),
			reap_at: 0.0,
			snapshot_callbacks: crate::snapshot::SnapshotCallbacks::default(),
			exts: HashMap::default(),
			unplaced: HashSet::default(),
			generation: 0,
			structure: 0,
			scroll_epoch: 0,
		};
		doc.sync_locale();
		doc
	}

	/// Applies the active locale's language tag and reading direction to
	/// the root element. Returns whether either attribute changed.
	pub fn sync_locale(&mut self) -> bool {
		let locale = stencil_i18n::active_locale();
		let root = self.root();
		let lang = locale.tag();
		let dir = locale.direction().as_attr();
		let lang_changed =
			!matches!(self.attr(root, "lang"), Some(AttrValue::Str(value)) if value == lang);
		let dir_changed =
			!matches!(self.attr(root, "dir"), Some(AttrValue::Str(value)) if value == dir);
		if lang_changed {
			self.set_attr(root, "lang", lang.to_owned());
		}
		if dir_changed {
			self.set_attr(root, "dir", dir);
		}
		lang_changed || dir_changed
	}

	/// The document's value of type `T`, made with `T::default` on first use:
	/// where drivers and extensions (native views, hosts) keep their state for
	/// this document, one value per type. Per-node state is
	/// [`Document::set_state`]'s instead.
	pub fn ext<T: Default + 'static>(&mut self) -> &mut T {
		self.flush_stamp = None;
		self
			.exts
			.entry(TypeId::of::<T>())
			.or_insert_with(|| Box::new(T::default()))
			.downcast_mut()
			.expect("the value under T's type id is a T")
	}

	/// The document's value of type `T` ([`Document::ext`]), for readers
	/// that must not create it; `None` until something made it.
	pub fn ext_ref<T: 'static>(&self) -> Option<&T> {
		self
			.exts
			.get(&TypeId::of::<T>())
			.and_then(|v| v.downcast_ref())
	}

	/// A counter every change that can alter the accessibility tree bumps:
	/// DOM, attribute, text, style, layout, focus, scroll, selection and
	/// field edits (everything that marks a node dirty) and handler
	/// subscriptions. Equal values mean nothing changed in between.
	pub const fn generation(&self) -> u64 {
		self.generation
	}

	/// Whether a running CSS transform on this box or a layout ancestor can
	/// change its viewport mapping without bumping [`Self::generation`].
	pub fn placement_animating(&self, id: NodeId) -> bool {
		use css::Property as P;

		let mut at = Some(id);
		while let Some(id) = at {
			let anim = &self.nodes[id].anim;
			if !anim.is_empty()
				&& [P::Transform, P::Translate, P::Rotate, P::Scale]
					.iter()
					.any(|&p| anim.running_source(p).is_some())
			{
				return true;
			}
			at = crate::layout::layout_parent(self, id);
		}
		false
	}

	/// [`Document::generation`] as of the last change other than to a scroll
	/// offset or overscroll: equal values mean nothing changed in between
	/// but where scroll containers are scrolled to.
	pub const fn structure_generation(&self) -> u64 {
		self.structure
	}

	/// Notes `child` joining (`joined`) or leaving `parent`'s child list
	/// when it is an element: for the paint order, which walks the change
	/// again, and for hover, which hit-tests again where `parent`'s
	/// descendants paint.
	fn element_moved(&mut self, parent: NodeId, child: NodeId, joined: bool) {
		if self.nodes[child].is_text() {
			return;
		}
		self.fragment_subtree_moved(parent, child, joined);
		if self.anim.has_scroll_linked() {
			self.anim.invalidate_scroll_resolution();
		}
		if joined {
			self.paint.joined(parent, child);
		} else {
			self.paint.left(parent, child);
		}
		self.input.moved_inside(parent);
	}

	/// Bumps [`Document::generation`] for a change the accessibility tree
	/// does not show (or records elsewhere).
	pub(crate) const fn bump(&mut self) {
		// Demand resolution realizes an earlier mutation, not a new DOM change.
		if !self.styles.demand_resolution {
			self.generation = self.generation.wrapping_add(1);
			self.structure = self.generation;
		}
	}

	/// Bumps [`Document::generation`] for a change to `id` (its content,
	/// attributes, state, style or children) and records it for the next
	/// incremental accessibility update.
	pub(crate) fn changed(&mut self, id: NodeId) {
		self.bump();
		let nodes = self.nodes.len();
		self.a11y.record(id, a11y::Change::Node, nodes);
	}

	/// Bumps [`Document::generation`] for a change of `id`'s geometry only
	/// (its box moved or resized, its inline content reflowed, it scrolled
	/// or its transform changed): the accessibility tree refreshes bounds,
	/// not names or roles.
	pub(crate) fn moved(&mut self, id: NodeId) {
		self.bump();
		let nodes = self.nodes.len();
		self.a11y.record(id, a11y::Change::Geometry, nodes);
	}

	/// The `html` element (`:root`).
	pub const fn root(&self) -> NodeId {
		self.root
	}

	/// The `body` element, where apps mount their UI.
	pub const fn body(&self) -> NodeId {
		self.body
	}

	/// The node for `id` (a vacant one once removed: see [`NodeId`]).
	pub fn node(&self, id: NodeId) -> &Node {
		&self.nodes[id]
	}

	/// Mutable node access (writes through a removed id are dropped).
	/// Callers that change styling inputs must mark the node dirty.
	pub fn node_mut(&mut self, id: NodeId) -> &mut Node {
		&mut self.nodes[id]
	}

	/// Whether `id` refers to a live node.
	pub fn contains(&self, id: NodeId) -> bool {
		self.nodes.contains_key(id)
	}

	/// Whether `id` is connected to the document root.
	pub fn is_attached(&self, id: NodeId) -> bool {
		self.inclusive_ancestors(id).any(|n| n == self.root)
	}

	/// The first connected element with `id` in document tree order.
	pub fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
		self.ids.first(self, id)
	}

	/// First connected `<label for="id">` in document tree order.
	pub(crate) fn label_for(&self, id: &str) -> Option<NodeId> {
		self.label_fors.first(self, id)
	}

	/// Compares two nodes in document preorder without building a global index.
	/// Connected nodes sort before disconnected nodes; disconnected nodes
	/// compare equal.
	pub(crate) fn compare_tree_order(&self, a: NodeId, b: NodeId) -> std::cmp::Ordering {
		use std::cmp::Ordering;
		if a == b {
			return Ordering::Equal;
		}
		let mut pa = SmallVec::<[NodeId; 16]>::new();
		for n in self.inclusive_ancestors(a) {
			pa.push(n);
		}
		let mut pb = SmallVec::<[NodeId; 16]>::new();
		for n in self.inclusive_ancestors(b) {
			pb.push(n);
		}
		let a_ok = pa.last() == Some(&self.root);
		let b_ok = pb.last() == Some(&self.root);
		match (a_ok, b_ok) {
			(false, false) => return Ordering::Equal,
			(true, false) => return Ordering::Less,
			(false, true) => return Ordering::Greater,
			(true, true) => {},
		}
		let mut ia = pa.len();
		let mut ib = pb.len();
		while ia > 0 && ib > 0 && pa[ia - 1] == pb[ib - 1] {
			ia -= 1;
			ib -= 1;
		}
		if ia == 0 {
			return Ordering::Less;
		}
		if ib == 0 {
			return Ordering::Greater;
		}
		let lca = pa[ia];
		let ca = pa[ia - 1];
		let cb = pb[ib - 1];
		for &child in self.children(lca) {
			if child == ca {
				return Ordering::Less;
			}
			if child == cb {
				return Ordering::Greater;
			}
		}
		Ordering::Equal
	}

	fn subtree(&self, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
		let mut parents = SmallVec::<[_; 16]>::new();
		parents.push(self.children(node).iter());
		Some(node).into_iter().chain(std::iter::from_fn(move || {
			while let Some(children) = parents.last_mut() {
				if let Some(&node) = children.next() {
					let children = self.children(node);
					if !children.is_empty() {
						parents.push(children.iter());
					}
					return Some(node);
				}
				parents.pop();
			}
			None
		}))
	}

	/// Replaces the references of a newly evaluated recording, keeping the
	/// other channels of that consumer and every untouched recording.
	pub(crate) fn record_fragment_reads(
		&self,
		node: NodeId,
		scope: FragmentUse,
		reads: FragmentReads,
	) {
		self
			.fragments
			.borrow_mut()
			.replace(node, scope, reads.ids.into_inner());
		self
			.resource_urls
			.borrow_mut()
			.replace(node, scope, reads.urls.into_inner());
	}

	pub(crate) fn restyle_fragments(
		&mut self,
		node: NodeId,
		old: &crate::ComputedStyle,
		new: &crate::ComputedStyle,
	) {
		let ids = self.fragments.get_mut();
		let urls = self.resource_urls.get_mut();
		if !ids.by_node.contains_key(&node) && !urls.by_node.contains_key(&node) {
			return;
		}
		use css::Property as P;

		for (property, scope) in [
			(P::ClipPath, FragmentUse::Clip),
			(P::MaskImage, FragmentUse::Mask),
			(P::Filter, FragmentUse::Filter),
			(P::BackdropFilter, FragmentUse::Backdrop),
		] {
			if old.get(property) != new.get(property) {
				ids.replace(node, scope, SmallVec::new());
				urls.replace(node, scope, SmallVec::new());
			}
		}
		if old.get(P::BackgroundImage) != new.get(P::BackgroundImage)
			|| old.get(P::BackgroundClip) != new.get(P::BackgroundClip)
		{
			urls.replace(node, FragmentUse::Background, SmallVec::new());
		}
		// A root SVG's local clip and mask are part of its content
		// recording, not its native box's compositor.
		if self.nodes[node].tag() == Some(Tag::Svg)
			&& (old.get(P::ClipPath) != new.get(P::ClipPath)
				|| old.get(P::MaskImage) != new.get(P::MaskImage))
		{
			ids.replace(node, FragmentUse::Content, SmallVec::new());
			urls.replace(node, FragmentUse::Content, SmallVec::new());
			self.mark_repaint(node);
		}
	}

	fn fragment_subtree_moved(&mut self, parent: NodeId, node: NodeId, joined: bool) {
		let ids = !self.ids.is_empty() && !self.fragments.get_mut().by_id.is_empty();
		let prune = !joined
			&& (!self.fragments.get_mut().by_node.is_empty()
				|| !self.resource_urls.get_mut().by_node.is_empty());
		if (!ids && !prune) || !self.is_attached(parent) {
			return;
		}
		let mut users = SmallVec::<[NodeId; 8]>::new();
		let mut detached = SmallVec::<[NodeId; 8]>::new();
		let refs = self.fragments.borrow();
		let urls = self.resource_urls.borrow();
		for child in self.subtree(node) {
			if ids && let Some(id) = self.node_id_text(child) {
				if let Some(dependents) = refs.by_id.get(id.as_ref()) {
					users.extend(dependents.iter().copied());
				}
			}
			if prune && (refs.by_node.contains_key(&child) || urls.by_node.contains_key(&child)) {
				detached.push(child);
			}
		}
		drop(refs);
		drop(urls);
		for child in detached {
			self.fragments.get_mut().remove(child);
			self.resource_urls.get_mut().remove(child);
			// A detached subtree can be reinserted with its recordings intact.
			// Do not reuse pixels whose sources were unobserved while parked.
			self.stale_recordings(child);
			self.stale_fragment_composite(child);
		}
		self.repaint_fragment_users(users);
	}

	fn fragment_changed(&mut self, node: NodeId) {
		if self.fragments.get_mut().by_id.is_empty() {
			return;
		}
		let mut users = SmallVec::<[NodeId; 8]>::new();
		let mut attached = false;
		let refs = self.fragments.borrow();
		for ancestor in self.inclusive_ancestors(node) {
			if ancestor == self.root {
				attached = true;
			}
			if !self.nodes[ancestor].attrs.is_empty()
				&& let Some(id) = self.node_id_text(ancestor)
				&& let Some(dependents) = refs.by_id.get(id.as_ref())
			{
				users.extend(dependents.iter().copied());
			}
		}
		drop(refs);
		if attached && !users.is_empty() {
			self.repaint_fragment_users(users);
		}
	}

	fn fragment_id_changed(&mut self, node: NodeId) {
		if self.fragments.get_mut().by_id.is_empty() || !self.is_attached(node) {
			return;
		}
		let Some(id) = self.node_id_text(node) else {
			return;
		};
		let users = self.fragment_users(&id);
		self.repaint_fragment_users(users);
	}

	fn fragment_users(&self, id: &str) -> SmallVec<[NodeId; 8]> {
		self
			.fragments
			.borrow()
			.by_id
			.get(id)
			.into_iter()
			.flatten()
			.copied()
			.collect()
	}

	fn repaint_fragment_users(&mut self, mut users: SmallVec<[NodeId; 8]>) {
		if users.len() > 1 {
			users.sort_unstable();
			users.dedup();
		}
		for user in users {
			if !self.is_attached(user) {
				continue;
			}
			self.flag_paint(user, Dirty::PAINT | Dirty::CONTENT);
			self.input.moved_inside(user);
			self.stale_fragment_composite(user);
		}
	}

	// A box's filter/clip/mask is drawn outside its own fragment.
	fn stale_fragment_composite(&self, node: NodeId) {
		if self.paint.is_fragment(node)
			&& let Some(parent) = self.parent(node)
		{
			self.stale_recordings(parent);
		}
	}

	pub(crate) fn has_resource_url_users(&self, url: &str) -> bool {
		self.resource_urls.borrow().by_id.contains_key(url)
	}

	pub(crate) fn repaint_resource_url(&mut self, url: &str) {
		let users = self
			.resource_urls
			.get_mut()
			.by_id
			.get(url)
			.into_iter()
			.flatten()
			.copied()
			.collect();
		self.repaint_fragment_users(users);
	}

	fn node_id_text(&self, node: NodeId) -> Option<Cow<'_, str>> {
		self.nodes[node].tag()?;
		self.nodes[node]
			.attr(Atom::ID)?
			.text()
			.filter(|text| !text.is_empty())
	}

	fn unindex_id(&mut self, node: NodeId) {
		if !self.ids.is_empty()
			&& let Some(value) = self.nodes[node].attr(Atom::ID)
		{
			self.ids.remove(node, value);
		}
	}

	fn unindex_label(&mut self, node: NodeId) {
		if !self.label_fors.is_empty()
			&& let Some(value @ AttrValue::Str(_)) = self.nodes[node].attr(Atom::new("for"))
		{
			self.label_fors.remove(node, value);
		}
	}

	/// Change attachment before any extension can query the new tree.
	/// Recompute inherited motion only for a lasting parent change, not
	/// for an intermediate unlink or a subtree about to be freed.
	fn set_parent(&mut self, child: NodeId, parent: Option<NodeId>, repace: bool) {
		let n = &mut self.nodes[child];
		n.parent = parent;
		if !n.is_text() || !n.children.is_empty() {
			self.topology_gen = self.topology_gen.wrapping_add(1);
		}
		if repace {
			anim::motion_reparented(self, child, parent);
		}
	}

	/// Parent of `id`.
	pub fn parent(&self, id: NodeId) -> Option<NodeId> {
		self.nodes[id].parent
	}

	/// Children of `id` in order.
	pub fn children(&self, id: NodeId) -> &[NodeId] {
		&self.nodes[id].children
	}

	/// Ancestors of `id`, nearest first (excluding `id`).
	pub fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
		std::iter::successors(self.parent(id), |&n| self.parent(n))
	}

	/// `id`, then its ancestors nearest first (DOM inclusive ancestors); none
	/// once `id` is removed.
	pub fn inclusive_ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
		std::iter::successors(self.contains(id).then_some(id), |&n| self.parent(n))
	}

	/// Creates a detached element.
	pub fn create(&mut self, tag: Tag) -> NodeId {
		let id = self.nodes.insert(NodeKind::Element(tag));
		self.paint.created(id);
		id
	}

	/// Whether `id` is painted by an enclosing `svg` rather than laid out:
	/// an SVG content tag, a nested `svg`, or text inside one of them.
	pub fn is_svg_content(&self, id: NodeId) -> bool {
		let n = &self.nodes[id];
		match n.tag() {
			Some(Tag::Svg | Tag::A) => n.parent.is_some_and(|p| match self.nodes[p].tag() {
				Some(Tag::Svg) => true,
				Some(Tag::A) => self.is_svg_content(p),
				Some(tag) => tag.is_svg_content(),
				None => false,
			}),
			Some(tag) => tag.is_svg_content(),
			None => n.parent.is_some_and(|p| self.is_svg_content(p)),
		}
	}

	/// Invalidation for a change to `parent`'s child list or text: relayout for
	/// CSS boxes, repaint for `svg` elements and SVG content (whose children are
	/// painted, not laid out).
	fn children_dirty(&mut self, parent: NodeId) {
		crate::visibility::restructured(self, parent);
		let svg_content = self.is_svg_content(parent);
		if svg_content {
			self.svg_metadata_changed(parent);
		}
		if self.nodes[parent].tag() == Some(Tag::Svg) || svg_content {
			self.mark_paint(parent);
		} else {
			self.mark_layout(parent);
		}
	}

	/// SVG descriptive nodes don't enter the accessibility tree themselves.
	/// Dirty their owner when the descriptive text changes.
	fn svg_metadata_changed(&mut self, node: NodeId) {
		let metadata = self
			.inclusive_ancestors(node)
			.take_while(|&id| self.nodes[id].tag() != Some(Tag::Svg))
			.find(|&id| {
				matches!(
					self.nodes[id].tag(),
					Some(Tag::SvgElement(SvgElement::Title | SvgElement::Desc))
				)
			});
		if let Some(root) = metadata.and_then(|id| self.parent(id))
			&& self.nodes[root].tag() == Some(Tag::Svg)
		{
			self.changed(root);
		}
	}

	/// Updates subtree counts and inherited style-text membership after
	/// linking or unlinking a child. Returns whether live sheets may change.
	fn link_svg_styles(&mut self, parent: NodeId, child: NodeId, joining: bool) -> bool {
		let count = self.nodes[child].svg_styles;
		if count == 0 && !self.nodes[parent].in_svg_style {
			return false;
		}
		self.propagate_svg_styles(parent, child, joining, count)
	}

	/// Only subtrees containing a sheet or inside one need a walk.
	fn propagate_svg_styles(
		&mut self,
		parent: NodeId,
		child: NodeId,
		joining: bool,
		count: u32,
	) -> bool {
		if self.nodes[parent].in_svg_style && self.nodes[child].in_svg_style != joining {
			let mut stack = SmallVec::<[NodeId; 8]>::from_slice(&[child]);
			while let Some(id) = stack.pop() {
				let n = &mut self.nodes[id];
				if n.pseudo.is_none() && n.tag() != Some(Tag::SvgElement(SvgElement::Style)) {
					n.in_svg_style = joining;
					stack.extend_from_slice(&n.children);
				}
			}
		}
		if count == 0 {
			return self.is_attached(parent);
		}
		let mut at = parent;
		loop {
			let n = &mut self.nodes[at];
			if joining {
				n.svg_styles += count;
			} else {
				n.svg_styles -= count;
			}
			match n.parent {
				Some(parent) => at = parent,
				None => return at == self.root,
			}
		}
	}

	fn refresh_svg_styles(&mut self) {
		let mut sources = SmallVec::<[_; 1]>::new();
		let mut branches = SmallVec::<[_; 16]>::new();
		branches.push(std::slice::from_ref(&self.root).iter());
		while let Some(siblings) = branches.last_mut() {
			let Some(&id) = siblings.next() else {
				branches.pop();
				continue;
			};
			let n = &self.nodes[id];
			if n.svg_styles == 0 {
				continue;
			}
			if n.tag() == Some(Tag::SvgElement(SvgElement::Style))
				&& n
					.attr(Atom::new("type"))
					.and_then(AttrValue::text)
					.is_none_or(|kind| {
						let kind = kind.trim();
						kind.is_empty() || kind.eq_ignore_ascii_case(stencil_filetype::mime::TEXT_CSS)
					}) {
				let source = self.text_content(id);
				if !source.is_empty() {
					sources.push((id, source));
				}
			}
			if !n.children.is_empty() {
				branches.push(n.children.iter());
			}
		}
		drop(branches);
		self.set_svg_sheets(sources);
	}

	/// Creates a detached text node.
	pub fn create_text(&mut self, text: &str) -> NodeId {
		let id = self.nodes.insert(NodeKind::Text(text.to_owned()));
		self.paint.created(id);
		id
	}

	/// Appends `child` as the last child of `parent`, detaching it from any
	/// previous parent (DOM `appendChild`, including re-parenting a live
	/// subtree).
	pub fn append(&mut self, parent: NodeId, child: NodeId) {
		self.insert_before(parent, child, None);
	}

	/// Inserts `child` into `parent` before `before` (or last when `None`),
	/// detaching it first. A removed `child` inserts nothing; under a removed
	/// `parent`, `child` is removed with it (a removed tree takes nothing
	/// back, so rendering into one leaves nothing behind).
	///
	/// `before` addresses its whole projected group
	/// ([`Self::set_projected_item_prefix`]): a sibling inserted before a
	/// block, or before one of its decorations, lands before the block's
	/// first decoration, so no insertion ever splits a block from its
	/// prefix. Only the prefix reconciler places inside a group.
	pub fn insert_before(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) {
		let anchor = before
			.map(|b| self.group_start(parent, b))
			.filter(|&b| b != child)
			.or(before);
		self.insert_child(parent, child, anchor);
	}

	/// Where an insertion before `node` in `parent` lands: before the
	/// projected group `node` belongs to, as its owner or one of its
	/// decorations ([`Self::projected_owner`]); `node` itself outside any.
	fn group_start(&self, parent: NodeId, node: NodeId) -> NodeId {
		if self.item_prefixes.is_empty() {
			return node;
		}
		let owner = self.item_prefix_owner.get(&node).copied().unwrap_or(node);
		self
			.item_prefixes
			.get(&owner)
			.and_then(|prefix| prefix.first().copied())
			.filter(|&first| self.parent(first) == Some(parent))
			.unwrap_or(owner)
	}

	/// [`Self::insert_before`] exactly before `before`, inside a projected
	/// group too: the prefix reconciler's placement
	/// ([`Self::set_projected_item_prefix`]).
	pub(crate) fn insert_child(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) {
		debug_assert!(parent != child, "a node cannot contain itself");
		if !self.contains(child) {
			return;
		}
		if !self.contains(parent) {
			self.remove(child);
			return;
		}
		if before == Some(child) && self.parent(child) == Some(parent) {
			return;
		}
		// Sibling reorders keep a projected prefix attached to its owner.
		let prefix = if !self.item_prefixes.is_empty() && self.parent(child) == Some(parent) {
			self.item_prefixes.remove(&child)
		} else {
			None
		};
		// Insertion is an atomic move for inherited context: observers must
		// never see the intermediate detached ancestry.
		self.detach_inner(child, false);
		let children = &self.nodes[parent].children;
		let index = before
			.and_then(|b| children.iter().position(|&c| c == b))
			.unwrap_or_else(|| {
				// Appending lands before a generated `::after`, which always stays
				// last.
				match children.last() {
					Some(&last) if self.nodes[last].pseudo == Some(css::PseudoElement::After) => {
						children.len() - 1
					},
					_ => children.len(),
				}
			});
		// Content landing in an empty parent flips its `:empty`.
		let filled = self.styles.tests_empty(self, parent)
			&& style::has_content(self, child)
			&& style::is_empty(self, parent);
		let children = &mut self.nodes[parent].children;
		if index == children.len() {
			children.push(child);
		} else {
			children.insert(index, child);
		}
		self.set_parent(child, Some(parent), true);
		let svg_styles = self.link_svg_styles(parent, child, true);
		anim::inserted(self, child);
		// Anchor selection already skips elements without a box. Only a
		// previous layout can supply stale geometry before the next one.
		let node = &self.nodes[child];
		if node.layout.has_box && !node.is_text() {
			self.unplaced.insert(child);
		}
		crate::extension::linked(self, child, parent);
		self.element_moved(parent, child, true);
		self.a11y.reparented(child);
		self.mark_inserted(parent, child, index);
		if filled {
			self.mark_style(parent);
		}
		self.children_dirty(parent);
		if svg_styles {
			self.refresh_svg_styles();
		}
		crate::input::relinked(self, child);
		self.refresh_context(child, None);
		if let Some(prefix) = prefix {
			self.set_projected_item_prefix(parent, child, &prefix);
		}
	}

	/// Keeps a hover local to the subtree that owns an interaction.
	pub fn hovered_within(&self, root: NodeId) -> Option<NodeId> {
		self.input.hovered().filter(|&node| {
			self
				.inclusive_ancestors(node)
				.any(|ancestor| ancestor == root)
		})
	}

	/// Returns the focused element when it lies within `root`'s subtree.
	pub fn focused_within(&self, root: NodeId) -> Option<NodeId> {
		self.focused().filter(|&node| {
			self
				.inclusive_ancestors(node)
				.any(|ancestor| ancestor == root)
		})
	}

	/// Appends a new text node to `parent` and returns it.
	pub fn append_text(&mut self, parent: NodeId, text: &str) -> NodeId {
		let node = self.create_text(text);
		self.append(parent, node);
		node
	}

	/// Detaches `id` from its parent, keeping the subtree alive for
	/// re-insertion.
	pub fn detach(&mut self, id: NodeId) {
		self.detach_inner(id, true);
		crate::input::relinked(self, id);
		self.refresh_context(id, None);
	}

	fn detach_inner(&mut self, id: NodeId, repace: bool) {
		style::moving(self, id);
		if let Some(parent) = self.unlink(id, repace) {
			crate::extension::unlinked(self, id, parent, true);
			anim::disconnected(self, id);
		}
	}

	/// Detaches `id` as the first half of a move (DOM `moveBefore`):
	/// re-inserted ([`Self::insert_before`]) by the next [`Self::update`], its
	/// subtree keeps its CSS transitions and animations where they were,
	/// where a re-inserted one ([`Self::detach`]) restarts them; still
	/// detached then, it is disconnected as by `detach`.
	pub fn lift(&mut self, id: NodeId) {
		style::moving(self, id);
		if let Some(parent) = self.unlink(id, true) {
			crate::extension::unlinked(self, id, parent, true);
			anim::lifted(self, id);
		}
	}

	/// Takes `id` out of its parent's child list: the parent it left, none
	/// when it had none.
	fn unlink(&mut self, id: NodeId, repace: bool) -> Option<NodeId> {
		let parent = self.nodes[id].parent?;
		self.unlink_child(parent, id, repace);
		Some(parent)
	}

	fn unlink_child(&mut self, parent: NodeId, id: NodeId, repace: bool) {
		self.release_item_prefix(id, parent);
		let siblings = &self.nodes[parent].children;
		// Children leave from the end most often (`set_text`, list tails).
		let index = if siblings.last() == Some(&id) {
			Some(siblings.len() - 1)
		} else {
			siblings.iter().position(|&c| c == id)
		};
		// While it still stands where the `:has()` it leaves are anchored.
		style::leaving(self, id, index);
		self.set_parent(id, None, repace);
		if let Some(index) = index {
			self.nodes[parent].children.remove(index);
		}
		self.element_moved(parent, id, false);
		self.a11y.reparented(id);
		self.children_dirty(parent);
		if self.link_svg_styles(parent, id, false) {
			self.refresh_svg_styles();
		}
		// A child leaving a virtual container moves no item's box, yet the
		// item after it loses the room it counted (a decoration's,
		// [`crate::items`]): only a check measures that again.
		if self.virtuals.contains_key(&parent) {
			self.visibility.touch(parent);
		}
		style::children_changed(self, parent, index.unwrap_or(0));
		// The last content leaving flips the parent's `:empty`.
		if self.styles.tests_empty(self, parent)
			&& style::has_content(self, id)
			&& style::is_empty(self, parent)
		{
			self.mark_style(parent);
		}
	}

	/// Removes `id` and its whole subtree from the document and frees them.
	/// Unlike [`Self::detach`], it leaves the subtree's animations alone: they
	/// are freed with it.
	pub fn remove(&mut self, id: NodeId) {
		self.free(id, Disposal::Immediate);
	}

	/// [`Self::remove`], the one place nodes stop existing: every node of
	/// the subtree leaves the document's tables and its id is dead at once
	/// ([`Self::contains`] is false). Only the nodes' storage (styles,
	/// layout and paint records) may wait for a later frame to drop.
	/// Returns early for an id that is no longer live, so touching a removed
	/// subtree's storage is a no-op.
	fn free(&mut self, id: NodeId, disposal: Disposal) {
		if !self.contains(id) {
			return;
		}
		crate::memo::leaving(self, id);
		if let Some(parent) = self.unlink(id, false) {
			crate::extension::unlinked(self, id, parent, false);
		}
		self.free_unlinked(id, disposal);
	}

	/// The original item paths are captured and the root is detached.
	fn free_unlinked(&mut self, id: NodeId, disposal: Disposal) {
		let mut containers = SmallVec::<[NodeId; 8]>::new();
		let mut stack = SmallVec::<[NodeId; 32]>::new();
		stack.push(id);
		while let Some(node) = stack.pop() {
			self.unindex_id(node);
			if self.nodes[node].tag() == Some(Tag::Label) {
				self.unindex_label(node);
			}
			self.fragments.get_mut().remove(node);
			self.resource_urls.get_mut().remove(node);
			self.item_prefixes.remove(&node);
			self.item_prefix_owner.remove(&node);
			self.layout_motion.freed(node);
			let Some(n) = self.nodes.get_mut(node) else {
				continue;
			};
			if !self.virtuals.is_empty() && self.virtuals.contains_key(&node) {
				containers.push(node);
			}
			stack.extend_from_slice(&n.children);
			n.children.clear();
			let tracked = n.tracked;
			self.layout.freed(&n.layout);
			anim::freed(&mut self.anim, node, &n.anim);
			crate::visibility::freed(&mut self.visibility, node, &n.visibility);
			style::freed(&mut self.styles, node);
			if tracked != 0 {
				crate::extension::removed(self, node, tracked);
			}
			self.layer_freed(node);
			self.paint.forget(node);
			if !self.painter_timelines.is_empty() {
				self.painter_timelines.remove(&node);
			}
			self.input.cancel_wheel(node);
			self.input.forget_hover_move(node);
			if !self.unplaced.is_empty() {
				self.unplaced.remove(&node);
			}
			if !self.item_measurements.is_empty() {
				self.item_measurements.remove(&node);
			}
			if !self.anchors.is_empty() {
				self.anchors.remove(&node);
			}
			self.a11y.freed(node);
			self.free_node_scope(node);
			if let Some(freed) = self.nodes.take(node)
				&& matches!(disposal, Disposal::Deferred)
			{
				self.keep_discarded(freed);
			}
		}
		// Transfer inner models to their still-registered owners first. The
		// transfer reads the original sites captured by memo::leaving, not
		// DOM ancestry, so finding these containers costs no extra tree walk.
		for container in containers.into_iter().rev() {
			self.banded_items.retain(|c| *c != container);
			if let Some(model) = self
				.virtuals
				.remove(&container)
				.and_then(crate::items::Virtual::into_extents)
			{
				crate::memo::unmounted(self, container, model);
			} else {
				crate::memo::dropped(&mut self.memos, container);
			}
		}
		self.prune_native_views();
	}

	/// Replaces the content of `id` with `text` (DOM `textContent = …`). On a
	/// text node, sets its text.
	pub fn set_text(&mut self, id: NodeId, text: &str) {
		self.replace_text(id, text, false);
	}

	/// Like [`Self::set_text`] for live labels whose text effects can wait
	/// for the next cascade. The DOM changes at once; extensions need not
	/// resolve pending styles between writes.
	pub fn set_frame_text(&mut self, id: NodeId, text: &str) {
		self.replace_text(id, text, true);
	}

	fn replace_text(&mut self, id: NodeId, text: &str, frame: bool) {
		// Writing the text it holds (a label set every sync) changes nothing,
		// and asks no extension to replace it.
		if self.holds_text(id, text) {
			return;
		}
		if !crate::extension::replace_text(self, id, text, frame) {
			self.commit_text(id, text);
		}
	}

	/// Whether `id` is a text node of `text`, or an element whose content is
	/// exactly that (one such text node, or nothing for empty text).
	fn holds_text(&self, id: NodeId, text: &str) -> bool {
		let n = &self.nodes[id];
		match &n.kind {
			NodeKind::Text(current) => current == text,
			NodeKind::Element(_) => {
				let mut content = n
					.children
					.iter()
					.filter(|&&c| self.nodes[c].pseudo.is_none());
				match (content.next(), content.next()) {
					(None, _) => text.is_empty(),
					(Some(&only), None) => {
						matches!(&self.nodes[only].kind, NodeKind::Text(t) if t == text)
					},
					_ => false,
				}
			},
		}
	}

	/// [`Self::set_text`] without asking extensions to replace the text
	/// ([`crate::ElementExtension::replace_text`]) or resolving styles: for
	/// generated content during the cascade and for the replacements
	/// themselves, after they captured what the old text painted.
	pub fn commit_text(&mut self, id: NodeId, text: &str) {
		if let NodeKind::Text(current) = &mut self.nodes[id].kind {
			if current != text {
				// Text filling or emptying may flip the parent's `:empty`.
				let flips = current.is_empty() != text.is_empty();
				text.clone_into(current);
				self.nodes[id].text_revision = self.nodes[id].text_revision.wrapping_add(1);
				if self
					.input
					.selection()
					.is_some_and(|s| s.anchor.node == id || s.focus.node == id)
				{
					self.clear_selection();
				}
				crate::extension::text_changed(self, id);
				if flips
					&& let Some(parent) = self.nodes[id].parent
					&& self.styles.tests_empty(self, parent)
					&& self.nodes[parent]
						.children
						.iter()
						.all(|&c| c == id || !style::has_content(self, c))
				{
					self.mark_style(parent);
				}
				self.changed_text(id);
				if self.nodes[id].in_svg_style && self.is_attached(id) {
					self.refresh_svg_styles();
				}
				if self.is_svg_content(id) {
					self.svg_metadata_changed(id);
					self.mark_paint(id);
				} else {
					self.relayout_text(id);
				}
			}
			return;
		}
		if let [only] = self.nodes[id].children[..]
			&& self.nodes[only].is_text()
		{
			self.commit_text(only, text);
			return;
		}
		crate::extension::text_changed(self, id);
		// Replacing element text preserves generated content. Record the old
		// item paths and :has() anchors while the children are still in place.
		crate::memo::clearing(self, id);
		for index in 0..self.nodes[id].children.len() {
			let child = self.nodes[id].children[index];
			style::leaving(self, child, Some(index));
		}
		style::children_cleared(&mut self.nodes, id);
		let children = std::mem::take(&mut self.nodes[id].children);
		let mut removed = false;
		let mut emptied = false;
		let mut svg_styles = false;
		for child in children {
			if self.nodes[child].pseudo.is_some() {
				self.nodes[id].children.push(child);
			} else {
				emptied |= style::has_content(self, child);
				self.set_parent(child, None, false);
				svg_styles |= self.link_svg_styles(id, child, false);
				self.element_moved(id, child, false);
				self.a11y.reparented(child);
				self.free_unlinked(child, Disposal::Immediate);
				removed = true;
			}
		}
		if emptied && self.styles.tests_empty(self, id) {
			self.mark_style(id);
		}
		if removed {
			self.children_dirty(id);
			if svg_styles {
				self.refresh_svg_styles();
			}
		}
		if !text.is_empty() {
			self.append_text(id, text);
		}
	}

	/// Concatenated text of `id`'s subtree (DOM `textContent`).
	pub fn text_content(&self, id: NodeId) -> String {
		let mut out = String::new();
		let mut stack = vec![id];
		while let Some(node) = stack.pop() {
			let n = &self.nodes[node];
			if n.pseudo.is_some() {
				continue;
			}
			match &n.kind {
				NodeKind::Text(text) => out.push_str(text),
				NodeKind::Element(_) => stack.extend(n.children.iter().rev()),
			}
		}
		out
	}

	/// Adds the whitespace-delimited tokens of a markup `class` value.
	pub fn add_classes(&mut self, id: NodeId, classes: &str) {
		// A single printable ASCII token needs no Unicode whitespace scan.
		if !classes.is_empty() && classes.as_bytes().iter().all(u8::is_ascii_graphic) {
			self.toggle_class_atom(id, Atom::new(classes), true);
			return;
		}
		for class in classes.split_whitespace() {
			self.toggle_class_atom(id, Atom::new(class), true);
		}
	}

	/// Adds `class` (no-op when present).
	pub fn add_class(&mut self, id: NodeId, class: &str) {
		self.toggle_class(id, class, true);
	}

	/// Removes `class` (no-op when absent).
	pub fn remove_class(&mut self, id: NodeId, class: &str) {
		self.toggle_class(id, class, false);
	}

	/// Adds or removes `class` (DOM `classList.toggle(class, on)`).
	pub fn toggle_class(&mut self, id: NodeId, class: &str, on: bool) {
		if class.is_empty() || class.contains(char::is_whitespace) {
			debug_assert!(false, "expected one nonempty class token; use add_classes for markup");
			return;
		}
		self.toggle_class_atom(id, Atom::new(class), on);
	}

	pub(crate) fn toggle_class_atom(&mut self, id: NodeId, atom: Atom, on: bool) {
		let node = &mut self.nodes[id];
		let classes = &mut node.classes;
		let present = classes.contains(&atom);
		if present == on {
			return;
		}
		if on {
			classes.push(atom);
		} else {
			classes.retain(|c| *c != atom);
		}
		if self.styles.needs_class_mark(node, atom) {
			self.mark_style(id);
		} else {
			if on {
				// Sheets added later can use the class for descendant invalidation.
				style::include_classes(&mut self.nodes, id, atom.bit());
			}
			self.changed(id);
		}
	}

	/// Whether `id` has `class`.
	pub fn has_class(&self, id: NodeId, class: &str) -> bool {
		self.nodes[id].has_class(Atom::new(class))
	}

	/// Sets an attribute (`Bool(false)` removes it).
	pub fn set_attr(&mut self, id: NodeId, name: &str, value: impl Into<AttrValue>) {
		if !self.contains(id) {
			return;
		}
		let name = Atom::new(name);
		// Literal values stay borrowed and owned values move in without a copy.
		let value = value.into();
		if matches!(value, AttrValue::Num(n) if !n.is_finite()) {
			return;
		}
		let at = self.nodes[id].attrs.iter().position(|(n, _)| *n == name);
		if let Some(at) = at {
			let current = &self.nodes[id].attrs[at].1;
			let same = match (current, &value) {
				(AttrValue::Str(a), AttrValue::Str(b)) => std::ptr::eq::<str>(&**a, &**b) || a == b,
				(a, b) => a == b,
			};
			if same {
				return;
			}
		}
		if name == Atom::ID {
			self.fragment_id_changed(id);
			self.unindex_id(id);
			if self.nodes[id].tag().is_some() {
				self.ids.insert(id, &value);
			}
		} else if self.nodes[id].tag() == Some(Tag::Label) && name.is("for") {
			self.unindex_label(id);
			if matches!(value, AttrValue::Str(_)) {
				self.label_fors.insert(id, &value);
			}
		}
		let attrs = &mut self.nodes[id].attrs;
		if let Some(at) = at {
			attrs[at].1 = value;
		} else {
			attrs.push((name, value));
		}
		if name == Atom::ID {
			self.fragment_id_changed(id);
		}
		style::attr_changed(self, id, name);
		self.fragment_changed(id);
		if self.nodes[id].tag() == Some(Tag::SvgElement(SvgElement::Style))
			&& name.is("type")
			&& self.is_attached(id)
		{
			self.refresh_svg_styles();
		}
	}

	/// Removes an attribute.
	pub fn remove_attr(&mut self, id: NodeId, name: &str) {
		let name = Atom::new(name);
		let Some(at) = self.nodes[id].attrs.iter().position(|(n, _)| *n == name) else {
			return;
		};
		if name == Atom::ID {
			self.fragment_id_changed(id);
			self.unindex_id(id);
		} else if self.nodes[id].tag() == Some(Tag::Label) && name.is("for") {
			self.unindex_label(id);
		}
		self.nodes[id].attrs.remove(at);
		style::attr_changed(self, id, name);
		self.fragment_changed(id);
		if self.nodes[id].tag() == Some(Tag::SvgElement(SvgElement::Style))
			&& name.is("type")
			&& self.is_attached(id)
		{
			self.refresh_svg_styles();
		}
	}

	/// The attribute value, if present.
	pub fn attr(&self, id: NodeId, name: &str) -> Option<&AttrValue> {
		self.nodes[id].attr(Atom::new(name))
	}

	/// Replaces all inline declarations (DOM `el.style.cssText = …`); edit one
	/// declaration with [`Document::style`].
	pub fn set_style(&mut self, id: NodeId, style: impl Into<InlineStyle>) {
		let new = style.into();
		self.styles.declare_inline(&new);
		let new = (!new.is_empty()).then(|| Box::new(new));
		if self.nodes[id].inline != new {
			self.nodes[id].inline = new;
			self.mark_cascade(id);
		}
	}

	/// Sets the natural size of replaced content.
	pub fn set_intrinsic(&mut self, id: NodeId, size: Option<gfx::Size>) {
		if size.is_some_and(|s| !s.w.is_finite() || !s.h.is_finite()) {
			return;
		}
		if self.nodes[id].intrinsic != size {
			self.nodes[id].intrinsic = size;
			self.mark_layout(id);
		}
	}

	/// Sets the scroll offset of a scroll container, canceling its pending
	/// mouse-wheel glide even if the offset is unchanged (clamping happens in
	/// layout-aware callers).
	pub fn set_scroll(&mut self, id: NodeId, left: f32, top: f32) {
		self.input.cancel_wheel(id);
		let old = self.nodes[id].scroll;
		self.set_scroll_offset(id, left, top);
		if self.nodes[id].scroll != old {
			self.note_scroll_intent(id);
		}
	}

	/// Explicit scroll revision, independent of layout clamping. A caret
	/// reveal records this after its write; a later writer owns the offset.
	pub fn scroll_revision(&self, id: NodeId) -> u64 {
		self.nodes[id].input.scroll_revision
	}

	pub(crate) fn note_scroll_intent(&mut self, id: NodeId) {
		let stamp = &mut self.nodes[id].input.scroll_revision;
		*stamp = stamp.wrapping_add(1);
		self.input.scrolled_field(id);
	}

	/// Writes an animation's offset without canceling the motion producing it.
	/// A non-finite axis (a caller's `0.0 / 0.0`) keeps its offset: every
	/// box inside would otherwise sit at NaN.
	pub(crate) fn set_scroll_offset(&mut self, id: NodeId, left: f32, top: f32) {
		let old = self.nodes[id].scroll;
		if !left.is_finite() || !top.is_finite() {
			tracing::warn!(?id, left, top, "non-finite scroll offset ignored");
		}
		let new = gfx::Vec2::new(
			if left.is_finite() { left } else { old.x },
			if top.is_finite() { top } else { old.y },
		);
		if old != new {
			self.nodes[id].scroll = new;
			self.mark_scrolled(id);
		}
	}

	/// Registers pixels for upload on the next [`Self::prepare_images`].
	/// Each image lasts until replaced, released early or `node` is removed.
	/// A removed node gets an inert key and retains no pixels.
	pub fn add_image_for(&mut self, node: NodeId, data: gfx::ImageData) -> ImageKey {
		self.register_image_for(node, data, false, None)
	}

	/// A static image owned by `node` for high-quality minification. Replace
	/// the whole image rather than patching it with [`Self::update_image`].
	pub fn add_mipmapped_image_for(&mut self, node: NodeId, data: gfx::ImageData) -> ImageKey {
		self.register_image_for(node, data, true, None)
	}

	/// Replaces just `old` in this node's images. A key belonging to another
	/// node is left alone and `data` joins the images as in
	/// [`Self::add_image_for`].
	pub fn replace_image_for(
		&mut self,
		node: NodeId,
		old: ImageKey,
		data: gfx::ImageData,
	) -> ImageKey {
		self.register_image_for(node, data, false, Some(old))
	}

	fn register_image_for(
		&mut self,
		node: NodeId,
		data: gfx::ImageData,
		mipmapped: bool,
		replace: Option<ImageKey>,
	) -> ImageKey {
		let key = ImageKey(self.next_image);
		self.next_image += 1;
		if !self.contains(node) {
			return key;
		}
		if let Some(images) = self.state_mut::<OwnedImages>(node) {
			if let Some(old) = replace
				&& let Some(slot) = images.0.iter_mut().find(|k| **k == old)
			{
				*slot = key;
				self.retire_image(old);
			} else {
				images.0.push(key);
			}
		} else {
			self.set_state(node, OwnedImages(smallvec::smallvec![key]));
		}
		let (size, format) = ([data.width, data.height], data.format);
		self.images.insert(key, ImageEntry {
			pending: Some(data),
			uploaded: None,
			size,
			format,
			mipmapped,
			patches: Patches::default(),
			#[cfg(target_os = "macos")]
			external: None,
			owner: Some(node),
		});
		key
	}

	/// Imports an engine's buffer at the next scene, drawn through
	/// `PaintCx::image`. The producer retires it with [`Self::remove_image`].
	#[cfg(target_os = "macos")]
	pub fn add_external_image(&mut self, image: gfx::ExternalImage) -> ImageKey {
		let key = ImageKey(self.next_image);
		self.next_image += 1;
		self.images.insert(key, ImageEntry {
			pending:   None,
			uploaded:  None,
			size:      image.size(),
			format:    gfx::ImageFormat::Rgba8Premul,
			mipmapped: false,
			patches:   Patches::default(),
			external:  Some(image),
			owner:     None,
		});
		key
	}

	/// Rewrites `region` of image `key` in place from `pixels`: rows of
	/// `region.width` pixels in the image's format (4 bytes of premultiplied
	/// RGBA, or 1 of A8 coverage), `stride` bytes apart. The rows are copied
	/// now: into the pixels awaiting upload while the image has none on the
	/// GPU yet, else for the next [`Document::prepare_images`] to write into
	/// its texture. The next frame paints, without restyle or layout, and
	/// redraws wherever the image shows.
	///
	/// The region is clipped to the image and to the rows `pixels` holds in
	/// full ([`gfx::ImageRegion::clip_to`]); what falls outside is dropped.
	/// Nothing happens for a removed image, an engine's buffer
	/// (`add_external_image`, macOS), a mipmapped image, an empty region or a
	/// `stride` shorter than a row.
	pub fn update_image(
		&mut self,
		key: ImageKey,
		region: gfx::ImageRegion,
		pixels: &[u8],
		stride: usize,
	) {
		let Some(entry) = self.images.get_mut(&key) else {
			return;
		};
		if entry.owner.is_none() || entry.mipmapped {
			return;
		}
		let bpp = entry.format.bytes_per_pixel();
		let region = region.clip_to(entry.size, bpp, pixels.len(), stride);
		if region.is_empty() {
			return;
		}
		if let Some(data) = &mut entry.pending {
			patch_pending(data, region, pixels, stride);
		} else if entry.uploaded.is_some() {
			entry.patches.push(region, bpp, pixels, stride);
		} else {
			return;
		}
		self.paint.dirty = true;
	}

	/// Releases `key` early only if `node` owns it.
	pub fn release_image_for(&mut self, node: NodeId, key: ImageKey) -> bool {
		if !self
			.images
			.get(&key)
			.is_some_and(|entry| entry.owner == Some(node))
		{
			return false;
		}
		self.remove_image(key);
		true
	}

	/// Forgets an image the renderer never took now, not at the next scene: a
	/// page can replace its frame any number of times before the document
	/// paints again. An uploaded image may be sampled anywhere, not just under
	/// its owner: the next scene releases it and the renderer's image epoch
	/// invalidates exactly the recordings that sampled it.
	fn retire_image(&mut self, key: ImageKey) -> Option<NodeId> {
		let Entry::Occupied(mut entry) = self.images.entry(key) else {
			return None;
		};
		if entry.get().uploaded.is_none() {
			return entry.remove().owner;
		}
		self.paint.dirty = true;
		let entry = entry.get_mut();
		entry.size = [0, 0];
		entry.owner.take()
	}

	/// Retires a frame that may be an imported buffer or owned pixels.
	/// Unlink owned pixels now so node removal never releases them again.
	pub fn remove_image(&mut self, key: ImageKey) {
		if let Some(node) = self.retire_image(key) {
			let images = self.state_mut::<OwnedImages>(node).expect("image owner");
			let at = images
				.0
				.iter()
				.position(|&k| k == key)
				.expect("owned image");
			images.0.swap_remove(at);
			if images.0.is_empty() {
				self.take_state::<OwnedImages>(node);
			}
		}
	}

	pub(crate) fn release_node_images(&mut self, node: NodeId) {
		if let Some(images) = self.take_state::<OwnedImages>(node) {
			for key in images.0 {
				self.retire_image(key);
			}
		}
	}

	/// Marks `id` for re-matching and a cascade re-run (and its ancestors as
	/// having dirty descendants), with the elements whose `:has()` its change
	/// may flip.
	pub fn mark_style(&mut self, id: NodeId) {
		self.mark_own_style(id);
		style::mark_has_anchors(self, id);
	}

	/// [`Self::mark_style`] for `id` alone: a `:has()` it anchors may match
	/// differently, while its own features, which other elements' `:has()`
	/// test, are as they were.
	pub(crate) fn mark_own_style(&mut self, id: NodeId) {
		self.changed(id);
		self.nodes[id].dirty.insert(Dirty::STYLE);
		style::child_marked(&mut self.nodes, id);
		let parent = self.nodes[id].parent;
		self.mark_descendant(parent);
	}

	/// Has the style walk come by `id`, which the walk itself found to
	/// re-match ([`style::reach_subjects`]).
	pub(crate) fn mark_below(&mut self, id: NodeId) {
		if let Some(parent) = self.nodes[id].parent {
			style::child_dirty(&mut self.nodes, parent, id);
			self.mark_descendant(Some(parent));
		}
	}

	/// [`Self::mark_style`] for `child` just inserted at `index` of
	/// `parent`'s children: the style walk and the `:has()`s above take the
	/// index as it is, so neither looks for the child among its siblings.
	fn mark_inserted(&mut self, parent: NodeId, child: NodeId, index: usize) {
		self.changed(child);
		self.nodes[child].dirty.insert(Dirty::STYLE);
		style::child_inserted(&mut self.nodes, parent, child, index);
		self.mark_descendant(Some(parent));
		style::entered(self, child, index);
	}

	/// Marks `id` for a cascade re-run with its cached selector matches (its
	/// inline style, SVG presentation attributes or the viewport its values
	/// read changed). Selectors never test inline style (`[style]` sees only
	/// attributes), so writing it cannot change what matches.
	pub fn mark_cascade(&mut self, id: NodeId) {
		self.changed(id);
		self.nodes[id].dirty.insert(Dirty::CASCADE);
		self.nodes[id].style.forget_inline_patch();
		self.mark_ancestors(id);
	}

	/// Marks `id` as having changed animated values (the restyle records what
	/// changed for the accessibility tree).
	pub fn mark_animated(&mut self, id: NodeId) {
		if !style::paint_only_animation(self, id) {
			self.bump();
		}
		self.nodes[id].dirty.insert(Dirty::ANIMATED);
		self.mark_ancestors(id);
	}

	/// Marks `id` for relayout (and its ancestors as having a dirty
	/// descendant).
	///
	/// Inside a `display: none` ancestor, or one whose contents
	/// `content-visibility` skips, the flags stop at that ancestor: the
	/// subtree lays out nothing while hidden, and showing it (its own
	/// `display` change or relevance marks it) finds the flagged descendants
	/// again. `id`'s own style is not consulted (it may be mid-update in
	/// `style::finalize`).
	pub fn mark_layout(&mut self, id: NodeId) {
		self.changed(id);
		self.relayout(id);
	}

	/// [`Document::mark_layout`] without bumping [`Document::generation`]
	/// (for callers that record the change themselves).
	pub(crate) fn relayout(&mut self, id: NodeId) {
		self.flag_paint(id, Dirty::LAYOUT | Dirty::PAINT | Dirty::CONTENT);
		let mut at = self.nodes[id].parent;
		while let Some(node) = at {
			let n = &mut self.nodes[node];
			let flagged = n.dirty.contains(Dirty::LAYOUT_DESCENDANT);
			// There is no new work to propagate or layout pass to request.
			if flagged && self.layout.dirty {
				return;
			}
			n.dirty.insert(Dirty::LAYOUT_DESCENDANT);
			if n
				.style
				.computed
				.is(css::Property::Display, css::Keyword::None)
				|| crate::visibility::skips(n)
			{
				return;
			}
			if flagged {
				break;
			}
			at = n.parent;
		}
		self.layout.dirty = true;
	}

	/// Marks `id` for repaint.
	pub fn mark_paint(&mut self, id: NodeId) {
		self.changed(id);
		self.mark_repaint(id);
	}

	/// Marks `id` for repaint after its geometry changed (see
	/// [`Document::moved`]).
	pub(crate) fn mark_moved(&mut self, id: NodeId) {
		self.mark_moved_within(id, None);
	}

	/// [`Self::mark_moved`] with the known viewport bounds of all hits that
	/// moved, covering the old and new layout.
	pub(crate) fn mark_moved_within(&mut self, id: NodeId, bounds: Option<gfx::Rect>) {
		self.moved(id);
		self.input.moved_within(id, bounds);
		self.mark_repaint(id);
		self.visibility_moved(id);
	}

	/// What lies inside box `id` may have moved relative to its clip
	/// viewport: the next visibility check looks there
	/// ([`crate::visibility::VisibilityState::moved`]).
	fn visibility_moved(&mut self, id: NodeId) {
		if !self.visibility.auto.is_empty() || !self.virtuals.is_empty() {
			self.visibility.moved(id, &mut self.nodes[id].visibility);
		}
	}

	/// Marks scroll container `id` for repaint after its scroll offset or
	/// overscroll changed: bumps [`Document::generation`] but not
	/// [`Document::structure_generation`], and the accessibility tree
	/// refreshes bounds as for [`Document::moved`].
	pub(crate) fn mark_scrolled(&mut self, id: NodeId) {
		self.generation = self.generation.wrapping_add(1);
		self.scroll_epoch = self.scroll_epoch.wrapping_add(1);
		self.paint.invalidate_promotion();
		self.visibility_moved(id);
		crate::anchor::scrolled(self, id);
		crate::anim::scroll_timeline::scrolled(self);
		self.input.moved_inside(id);
		let nodes = self.nodes.len();
		self.a11y.record(id, a11y::Change::Geometry, nodes);
		self.flag_scroll_paint(id);
	}

	/// Marks `id` for a repaint that changes nothing the accessibility tree
	/// shows (caret blink, overlay scrollbar fade): leaves
	/// [`Document::generation`] alone.
	pub fn mark_repaint(&mut self, id: NodeId) {
		self.flag_paint(id, Dirty::PAINT | Dirty::CONTENT);
		self.fragment_changed(id);
	}

	/// Re-composites unchanged content without invalidating its ink bounds
	/// (without bumping [`Document::generation`]: the caller records the
	/// change).
	pub(crate) fn recomposite(&mut self, id: NodeId) {
		self.flag_paint(id, Dirty::PAINT);
		self.fragment_changed(id);
	}

	/// Flags `id`'s ancestors as having a dirty descendant, after a style
	/// flag was set on `id`.
	fn mark_ancestors(&mut self, id: NodeId) {
		let parent = self.nodes[id].parent;
		if let Some(parent) = parent {
			style::child_dirty(&mut self.nodes, parent, id);
		}
		self.mark_descendant(parent);
	}

	/// Flags `at` and its ancestors as having a dirty descendant, up to the
	/// first one already flagged (whose ancestors are too). Each newly
	/// flagged node is recorded in its parent as a marked child
	/// ([`style::child_dirty`]); the caller records the node it flagged
	/// below `at`.
	fn mark_descendant(&mut self, mut at: Option<NodeId>) {
		while let Some(node) = at {
			let n = &mut self.nodes[node];
			if n.dirty.contains(Dirty::DESCENDANT) {
				break;
			}
			n.dirty.insert(Dirty::DESCENDANT);
			at = n.parent;
			if let Some(parent) = at {
				style::child_dirty(&mut self.nodes, parent, node);
			}
		}
		self.styles.dirty = true;
	}
}

/// An event handler: receives the document mutably plus the event.
pub type Handler = crate::state::DocumentHandler;

/// Handlers registered on one node, by event kind.
type NodeHandlers = SmallVec<[(EventKind, u64, Handler); 2]>;

impl Document {
	/// Subscribes `handler` to `kind` events targeting `id` or bubbling through
	/// it.
	pub fn on(
		&mut self,
		id: NodeId,
		kind: EventKind,
		handler: impl Fn(&mut Document, &mut Event) + 'static,
	) {
		// A removed node never gets another event.
		if !self.contains(id) {
			return;
		}
		let order = self.listener_order();
		self
			.states
			.events
			.entry(id)
			.or_default()
			.push((kind, order, Rc::new(handler)));
		if self.a11y.add_listener(id, kind) {
			self.changed(id);
		}
		self.anim.motion.listen(kind);
	}

	/// Subscribes `handler` to `kind` events targeting `id` or a descendant,
	/// in the capture phase (DOM `addEventListener(…, { capture: true })`):
	/// before every [`Document::on`] handler on the path, outermost node first.
	/// A handler below that stops the event cannot keep it from `id`; stopping
	/// it here keeps it from everything below.
	///
	/// For policy a container applies to whatever happens inside it (a pane
	/// taking focus from any press in it); assistive technology does not
	/// count it as making `id` interactive.
	pub fn on_capture(
		&mut self,
		id: NodeId,
		kind: EventKind,
		handler: impl Fn(&mut Document, &mut Event) + 'static,
	) {
		if !self.contains(id) {
			return;
		}
		let order = self.listener_order();
		self
			.states
			.captures
			.entry(id)
			.or_default()
			.push((kind, order, Rc::new(handler)));
		*self.states.capturing.entry(kind).or_default() += 1;
		self.anim.motion.listen(kind);
	}

	/// Removes every handler of `kind` on `id`, capture-phase ones too.
	pub fn off(&mut self, id: NodeId, kind: EventKind) {
		if let Some(list) = self.states.events.get_mut(&id) {
			let before = list.len();
			list.retain(|(k, ..)| *k != kind);
			let gone = before - list.len();
			self.anim.motion.unlisten(kind, gone);
			let kinds = a11y::Listeners::of(self.event_kinds(id));
			if self.a11y.set_listeners(id, kinds) {
				self.changed(id);
			}
		}
		if let Some(list) = self.states.captures.get_mut(&id) {
			let before = list.len();
			list.retain(|(k, ..)| *k != kind);
			let gone = before - list.len();
			self.uncount_capture(kind, gone);
		}
	}

	/// Takes `n` capture-phase handlers of `kind` off the counts.
	fn uncount_capture(&mut self, kind: EventKind, n: usize) {
		self.anim.motion.unlisten(kind, n);
		if let Some(count) = self.states.capturing.get_mut(&kind) {
			*count -= n;
			if *count == 0 {
				self.states.capturing.remove(&kind);
			}
		}
	}

	/// Handlers of `kind` on `id`, cloned so dispatch can run them with `&mut
	/// Document`.
	pub fn handlers(&self, id: NodeId, kind: EventKind) -> SmallVec<[Handler; 2]> {
		of_kind(self.states.events.get(&id), kind)
	}

	/// Capture-phase handlers of `kind` on `id` ([`Document::on_capture`]),
	/// cloned as [`Document::handlers`] are.
	pub(crate) fn capture_handlers(&self, id: NodeId, kind: EventKind) -> SmallVec<[Handler; 2]> {
		of_kind(self.states.captures.get(&id), kind)
	}

	/// Whether any node has a capture-phase handler of `kind`.
	pub(crate) fn captures(&self, kind: EventKind) -> bool {
		self.states.capturing.contains_key(&kind)
	}

	/// Every handler on `id` in registration order: its event kind and
	/// whether it runs in the capture phase ([`Document::on_capture`]),
	/// bubbling ones first. Devtools' Event Listeners pane lists them.
	pub fn listeners(&self, id: NodeId) -> Vec<(EventKind, bool)> {
		self
			.event_kinds(id)
			.map(|kind| (kind, false))
			.chain(
				self
					.states
					.captures
					.get(&id)
					.into_iter()
					.flatten()
					.map(|(kind, ..)| (*kind, true)),
			)
			.collect()
	}

	/// Whether `id` has any bubbling handler of `kind`.
	pub fn has_handler(&self, id: NodeId, kind: EventKind) -> bool {
		self.event_kinds(id).any(|k| k == kind)
	}

	/// [`Document::remove`] for a subtree whose replacement is built in the same
	/// frame (a virtual window's items leaving as others mount): the subtree
	/// leaves the document just the same, its ids dead at once, but the
	/// nodes' own storage is dropped on the following frames, at most
	/// [`REAP_NODES`] nodes each, instead of on this one.
	pub fn discard(&mut self, id: NodeId) {
		self.free(id, Disposal::Deferred);
	}

	fn keep_discarded(&mut self, node: Box<Node>) {
		// A due head can run later in this very turn. Pack new nodes into
		// the tail only if they will survive until a future frame.
		let due = self.discarded.len() == 1 && self.now >= self.reap_at;
		if self.discarded.is_empty() {
			self.schedule_reap();
		}
		let batch =
			if !due && let Some(tail) = self.discarded.back_mut().filter(|b| b.len() < REAP_NODES) {
				tail
			} else {
				self.discarded.push_back_mut(ReapBatch::new())
			};
		batch.push(node);
	}

	fn schedule_reap(&mut self) {
		// Arm only the next batch. A late frame runs every due timer.
		self.reap_at = self.now + REAP_MS;
		self.after_for(self.root, REAP_MS, |doc| {
			doc.discarded.pop_front();
			if !doc.discarded.is_empty() {
				doc.schedule_reap();
			}
		});
	}
}

/// The handlers of `kind` in one node's `list`, cloned.
fn of_kind(list: Option<&NodeHandlers>, kind: EventKind) -> SmallVec<[Handler; 2]> {
	list.map_or_default(|list| {
		list
			.iter()
			.filter(|(k, ..)| *k == kind)
			.map(|(_, _, h)| Rc::clone(h))
			.collect()
	})
}

#[cfg(test)]
mod tests {
	use super::{Document, REAP_MS, REAP_NODES, Tag};
	use crate::{EventKind, css::Property};

	/// What a discard took out is gone for the document at once, handlers
	/// and all; only the nodes' storage waits, a batch a frame.
	#[test]
	fn a_discarded_subtree_is_dead_at_once_and_its_storage_goes_over_later_frames() {
		let mut doc = Document::new();
		let body = doc.body();
		let list = doc.create(Tag::Ul);
		doc.append(body, list);
		let rows: Vec<_> = (0..=REAP_NODES)
			.map(|_| {
				let row = doc.create(Tag::Li);
				doc.append(list, row);
				row
			})
			.collect();
		doc.on(rows[0], EventKind::Click, |_: &mut Document, _| {});
		let live = doc.nodes.len();
		doc.discard(list);
		assert!(!doc.contains(list) && rows.iter().all(|&row| !doc.contains(row)));
		assert!(doc.children(body).is_empty() && doc.children(list).is_empty());
		assert!(!doc.has_handler(rows[0], EventKind::Click));
		assert_eq!(doc.nodes.len(), live - rows.len() - 1);
		assert!(doc.has_callbacks(), "the storage is still to drop");
		doc.set_time(REAP_MS);
		assert!(doc.run_callbacks(), "the second batch waits for its own frame");
		doc.set_time(2.0 * REAP_MS);
		assert!(!doc.run_callbacks(), "nothing is kept past the last batch");
		// A dead or unknown id discards nothing.
		doc.discard(list);
		assert!(!doc.has_callbacks());
	}

	#[test]
	fn simultaneous_discards_share_one_budget_even_after_a_missed_frame() {
		let mut doc = Document::new();
		for _ in 0..4 {
			let root = doc.create(Tag::Div);
			doc.append(doc.body(), root);
			for _ in 1..REAP_NODES / 2 {
				let child = doc.create(Tag::Span);
				doc.append(root, child);
			}
			doc.discard(root);
			assert!(!doc.contains(root));
		}
		doc.set_time(100.0);
		assert!(doc.run_callbacks(), "the second half waits even after a long stall");
		doc.set_time(100.0 + REAP_MS);
		assert!(!doc.run_callbacks(), "small subtrees share the same batch");
	}

	#[test]
	fn a_new_discard_never_joins_a_batch_due_this_turn() {
		let mut doc = Document::new();
		let first = doc.create(Tag::Span);
		doc.discard(first);
		doc.set_time(REAP_MS);
		let second = doc.create(Tag::Span);
		doc.discard(second);
		assert!(doc.run_callbacks());
		doc.set_time(2.0 * REAP_MS);
		assert!(!doc.run_callbacks());
	}
	/// Telling a virtual container the items it already holds changes
	/// nothing; the same elements under another window are bound anew.
	#[test]
	fn mounting_the_items_already_mounted_leaves_the_document_as_it_was() {
		let mut doc = Document::new();
		let list = doc.create(Tag::Div);
		doc.append(doc.body(), list);
		doc.sync_items(list, crate::ItemSelection::Mount, (0..4).map(|key| (key, 0)), |_, _| 10.0);
		let rows: Vec<_> = (0..2)
			.map(|_| {
				let row = doc.create(Tag::Div);
				doc.append(list, row);
				row
			})
			.collect();
		doc.set_mounted_items(list, 0, &rows);
		doc.update(doc.now);
		let generation = doc.generation();
		doc.set_mounted_items(list, 0, &rows);
		assert_eq!(doc.generation(), generation, "nothing is marked for layout again");
		doc.set_mounted_items(list, 1, &rows);
		assert_eq!(doc.mounted_items(list), 1..3);
		assert_ne!(doc.generation(), generation, "another window lays out again");
	}

	#[test]
	fn fragment_ids_follow_connected_duplicate_order_and_attribute_changes() {
		let mut doc = Document::new();
		let body = doc.body();
		let group = doc.create(Tag::Div);
		let a = doc.create(Tag::Div);
		let b = doc.create(Tag::Div);
		for node in [a, b] {
			doc.set_attr(node, "id", "shared");
		}
		doc.append(group, a);
		doc.append(body, b);
		assert_eq!(doc.get_element_by_id("shared"), Some(b));
		doc.insert_before(body, group, Some(b));
		assert_eq!(doc.get_element_by_id("shared"), Some(a));
		doc.append(body, group);
		assert_eq!(doc.get_element_by_id("shared"), Some(b));
		doc.remove_attr(b, "id");
		assert_eq!(doc.get_element_by_id("shared"), Some(a));
		doc.set_attr(a, "id", "changed");
		assert_eq!(doc.get_element_by_id("shared"), None);
		doc.detach(group);
		assert_eq!(doc.get_element_by_id("changed"), None);
		doc.append(body, group);
		assert_eq!(doc.get_element_by_id("changed"), Some(a));
		doc.remove(a);
		assert_eq!(doc.get_element_by_id("changed"), None);
	}

	#[test]
	fn duplicate_ids_follow_subtree_moves_and_bucket_membership() {
		let mut doc = Document::new();
		let body = doc.body();
		let group = doc.create(Tag::Div);
		let front = doc.create(Tag::Span);
		doc.append(group, front);
		doc.set_attr(front, "id", "clip");
		let copies = [(); 40].map(|()| {
			let node = doc.create(Tag::Div);
			doc.set_attr(node, "id", "clip");
			doc.append(body, node);
			node
		});
		let check = |doc: &Document, expected| {
			for _ in 0..2 {
				assert_eq!(doc.get_element_by_id("clip"), Some(expected));
			}
		};
		check(&doc, copies[0]);
		doc.insert_before(body, group, Some(copies[0]));
		check(&doc, front);
		doc.insert_before(body, group, Some(group));
		check(&doc, front);
		doc.detach(group);
		check(&doc, copies[0]);
		doc.insert_before(body, group, Some(copies[0]));
		check(&doc, front);
		doc.set_attr(front, "id", "other");
		check(&doc, copies[0]);
		doc.set_attr(front, "id", "clip");
		check(&doc, front);
		doc.remove(group);
		check(&doc, copies[0]);
		doc.remove_attr(copies[0], "id");
		check(&doc, copies[1]);
	}

	/// Ids held past their node's removal (an event target an earlier handler
	/// re-rendered, a timer's element) read as an empty, detached node.
	#[test]
	fn a_removed_subtree_reads_as_empty_detached_nodes() {
		let mut doc = Document::new();
		let list = doc.create(Tag::Ul);
		doc.append(doc.body(), list);
		doc.add_class(list, "rows");
		doc.set_attr(list, "data-k", "1");
		let item = doc.create(Tag::Li);
		doc.append(list, item);
		let text = doc.append_text(item, "row");
		assert_eq!(doc.inclusive_ancestors(text).collect::<Vec<_>>(), [
			text,
			item,
			list,
			doc.body(),
			doc.root()
		]);
		doc.remove(list);
		for gone in [list, item, text] {
			assert!(!doc.contains(gone) && !doc.is_attached(gone));
			assert_eq!(doc.parent(gone), None);
			assert!(doc.children(gone).is_empty());
			assert_eq!(doc.inclusive_ancestors(gone).count(), 0);
			assert_eq!(doc.closest(gone, "*"), None);
			assert!(!doc.has_class(gone, "rows") && !doc.matches(gone, "ul"));
			assert_eq!(doc.attr(gone, "data-k"), None);
			assert_eq!(doc.text_content(gone), "");
			assert_eq!(doc.node(gone).tag(), None);
		}
	}

	/// Changes through a removed id change nothing: no live node moves or
	/// changes, and nothing removed comes back.
	#[test]
	fn changes_through_a_removed_id_change_nothing() {
		let mut doc = Document::new();
		let body = doc.body();
		let gone = doc.create(Tag::Div);
		doc.append(body, gone);
		doc.remove(gone);
		let kept = doc.create(Tag::P);
		doc.append(body, kept);

		doc.add_class(gone, "x");
		doc.set_attr(gone, "title", "t");
		doc.set_text(gone, "text");
		doc.style(gone).text(Property::Color, "red");
		doc.node_mut(gone).scroll = stencil_math::Vec2::new(1.0, 2.0);
		doc.detach(gone);
		doc.remove(gone);
		doc.append(body, gone);
		assert!(!doc.contains(gone));
		assert!(!doc.has_class(gone, "x") && doc.attr(gone, "title").is_none());
		assert_eq!(doc.text_content(gone), "");
		assert_eq!(doc.node(gone).scroll, stencil_math::Vec2::ZERO);
		assert_eq!(doc.children(body), [kept]);

		// Under a removed parent, what is appended goes with it.
		doc.append(gone, kept);
		assert!(!doc.contains(kept));
		assert!(doc.children(body).is_empty());
		let late = doc.append_text(gone, "late");
		assert!(!doc.contains(late));
	}
}
