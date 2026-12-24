//! Replays a [`Plan`] into a [`gfx::Scene`]: clip stack management, layers
//! (transforms, opacity, filters, backdrop filters, masks, blend modes and
//! raster caching), box decorations, painted content and scrollbars.
//!
//! Boxes, inline decoration fragments and glyph runs lying wholly outside
//! the clips pushed inside the current layer are skipped (culled): they
//! would paint no pixel. Only those clips count, never the layer's outer
//! ones, so a layer's content never depends on where the layer lands
//! (filters spill, transforms move and cached rasters get reused outside
//! them); within a layer everything moves with its clips, since every build
//! emits the whole plan at its current geometry. Culling tests conservative
//! ink bounds against the clips' bounding rect in the same space, grown by
//! [`CULL_SLACK`].
//!
//! A fragment root ([`crate::retention::Recording::Fragment`]) paints its
//! border-box content and descendants into its own [`gfx::Fragment`], in
//! border-box local coordinates, recorded again only when something inside
//! changed
//! (a repaint in its subtree, its size, the device scale or an image it
//! samples) and otherwise referenced as last recorded. Its own layer
//! (opacity, transform, filters) and what it paints outside its border box
//! (outer shadows, outline) stay in the parent. Inside a recording culling
//! stops at the fragment's own box, never the clips around it. A root
//! nested in a recording and drawn there at a translation (plainly, or in a
//! layer of its own for its opacity, mask, filters or clip path, but one no
//! value slot drives) is a
//! barrier: a change inside it (a repaint, a box a scroll or its
//! surroundings placed anew, an image it samples) records it alone, after
//! the build painted, while the recording around it is kept (as long as the
//! root is drawn there alike) and shows its newest recording, which the
//! renderer is handed. What changes where or how the root itself is drawn
//! (it moved, its size, its layer or what it paints outside its border box
//! changed, it left the order or paints inline) records the recording
//! around it, up to the next barrier. Painting promotes elements whose endless
//! animations would re-record a large recording around them to barriers of
//! their own while they run ([`super::promote`]). Under a layer rastered at
//! another scale than the device's, a nested root paints inline. A windowed
//! root ([`crate::retention::Recording::Windowed`]) records only a window of
//! its ink around what the clips around it show, so a tall one moved by layout
//! (a terminal block scrolling by) keeps its recording while the window still
//! covers what shows, and is merely referenced at its new place.

use std::{
	cell::{Cell, OnceCell},
	ops::Range,
	rc::Rc,
	sync::Arc,
};

use stencil_color::Rgba;
use stencil_hash::HashMap;
use stencil_math::{Mat4, Size, Vec2};

use super::{
	Caches, PaintCx, TimedPaint, background, convert,
	geometry::{self, BoxGeom},
	look::Look,
	order::{Item, NO_CLIP, Plan},
	scrollbar, text,
	url_image::UrlCache,
};
use crate::{
	ComputedStyle, Document, Node, NodeId,
	css::{Keyword, Property, PseudoElement, Value},
	gfx, text as txt,
};

/// Margin around the clip bounds culling tests against, CSS px, plus as
/// many texels of the current layer's raster: covers pixel snapping (box
/// edges move up to half a CSS px), anti-aliased edges of shapes and clips
/// and the renderer's texel of shadow outset.
const CULL_SLACK: f32 = 2.0;

/// Room a windowed fragment's window keeps past what shows of it along each
/// axis (at most as much again as shows), CSS px: moving that far on
/// re-places its recording before it records again. Bounded so the window
/// (what shows of a pane-tall root and as much again either way) stays
/// within a texture's size at device scale 2.
const WINDOW_MARGIN: f32 = 768.0;
/// Plain runs must cover at least this many descendants to pay for a lookup.
const MIN_LIST_RUN: u32 = 3;
/// A command is kept in at most this many nested lists, besides the recording.
const MAX_LIST_DEPTH: usize = 2;

/// Reused buffers for lists that turn out not to be cacheable.
pub(super) struct ListScratch([gfx::Scene; MAX_LIST_DEPTH]);

impl Default for ListScratch {
	/// Lists record over no ground of their own.
	fn default() -> Self {
		Self(std::array::from_fn(|_| gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT)))
	}
}

/// A canvas-less slice of a fragment recording.
pub(super) struct Listed {
	/// None for a stable candidate that must run directly (e.g. a nested
	/// fragment).
	scene:             Option<Arc<gfx::Scene>>,
	key:               ListKey,
	/// The input view when a draw was skipped or a painter may have read it.
	culled:            Option<ListView>,
	/// Offset of the last visited box or scrollbar in a plain run: its clip
	/// chain stays pushed for whatever follows. A whole layer leaves its
	/// entry chain pushed as it was.
	tail:              Option<usize>,
	/// The subtree changed through one of the recording invalidation walks.
	pub(super) stale:  bool,
	/// Own samples (nested painter recordings track their own).
	pub(super) images: Vec<(gfx::ImageId, Option<u64>)>,
	/// Last use or recording, to release idle copies.
	pub(super) used:   u64,
}

#[derive(PartialEq, Eq)]
struct ListKey {
	origin: [u32; 2],
	env:    super::PaintEnvKey,
	clips:  [u32; 2],
	len:    usize,
	depth:  usize,
	// A plain run paints Part::Whole. A whole layer also depends on the
	// transforms its nested rasters settle through, even without a box move.
	layer:  Option<ListLayer>,
}

#[derive(PartialEq, Eq)]
struct ListLayer {
	outer:     [u32; 16],
	local:     Option<[u32; 16]>,
	transform: Option<[u32; 16]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ListView {
	clip:     Option<([u32; 4], bool)>,
	bound:    Option<([u32; 4], bool)>,
	at_bound: bool,
}

/// Side conditions collected while recording one list. Nested list hits
/// report their view dependence as well, so an outer list never loses it.
#[derive(Default)]
struct Listing {
	depth:    usize,
	/// A plain run may push and pop its own clips, not the clips it started
	/// with. A layer may not sync to a chain that escapes its base at all.
	clip_min: usize,
	culled:   bool,
	blocked:  bool,
}

/// Scene writer for one build.
pub struct Emitter<'a> {
	/// The document (read-only while painting).
	pub doc:                &'a Document,
	/// Output display list.
	pub scene:              &'a mut gfx::Scene,
	/// Fonts (taken out of the document for the build).
	pub fonts:              &'a mut txt::FontSystem,
	/// GPU for uploads.
	pub gpu:                &'a gfx::Gpu,
	/// Renderer for uploads.
	pub renderer:           &'a mut gfx::Renderer,
	/// Retained URL images.
	pub urls:               &'a mut UrlCache,
	/// Vector mask cache for painters.
	pub masks:              &'a mut super::MaskCache,
	/// Painters' retained sub-scenes ([`super::PaintCx::retained`]).
	pub retained:           &'a mut super::retained::Cache,
	/// SVG shaping retained for paint and queries.
	pub(super) texts:       &'a mut super::svg::TextCache,
	/// User-space SVG outlines retained across scene rebuilds.
	pub(super) svg_paths:   &'a super::svg::Paths,
	/// Reusable arena of the inline SVG evaluator's live drawing commands.
	pub(super) svg_scratch: &'a mut super::svg::Scratch,
	/// Reused glyph buffer.
	pub glyphs:             &'a mut Vec<gfx::GlyphInstance>,
	/// Raster scales of layer roots at the last build: `(ideal, used)`.
	raster:                 &'a mut HashMap<NodeId, super::Raster>,
	raster_revision:        &'a mut u64,
	/// Texels per CSS px of the current layer's raster (the device scale at
	/// the root): glyph sizes and pixel snapping follow it.
	pub scale:              f32,
	/// Raster translation of the current layer (texel fractions): local `x`
	/// lands on texel `x·scale + offset`; see [`gfx::Layer::raster_offset`].
	pub offset:             Vec2,
	/// Device scale.
	device:                 f32,
	/// Document time.
	pub now:                f64,
	/// Build counter.
	pub frame:              u64,
	/// Nodes whose painting depends on time (repaint next build).
	pub(super) timed:       &'a mut TimedPaint,
	/// Whether something asked for another frame.
	pub animating:          bool,
	/// Whether a layer moved this build ([`Self::raster`]): it settles at
	/// its exact raster scale and position in a later build.
	pub settling:           bool,
	/// Whether a recording holds a layer that moved ([`Self::record`]): it
	/// records again in a later build, which settles the layer.
	pub resettling:         bool,
	/// Painters' later repaint times ([`super::PaintCx::request_frame_at`]):
	/// the last build's, each replaced by its painter's request when it runs.
	pub wakes:              Vec<(NodeId, f64)>,
	/// Snapping origin of the item being painted ([`super::order::Geo::snap`]).
	pub snap:               Vec2,
	/// The element whose background paints the canvas
	/// ([`super::canvas_source`]).
	canvas:                 NodeId,
	/// Clip bookkeeping, reused across builds.
	clips:                  &'a mut Clips,
	/// Where the current layer's clips start in [`Clips::active`].
	start:                  usize,
	/// Clip chain at the current layer's boundary.
	base:                   u32,
	/// The clip chain the current layer's pushed clips were last synced to
	/// ([`Self::sync`]), when still known.
	synced:                 Option<u32>,
	/// Whether boxes outside the clips are culled (tests turn it off).
	cull:                   bool,
	/// The document's selection bounds when a selection is active, computed
	/// once per build so paragraph painting does not rebuild endpoint ancestor
	/// chains per paragraph.
	pub selection:          Option<crate::input::Bounds>,
	/// Restricts boxes and inline runs/decorations during capture.
	pub(super) capture:     Option<Capture<'a>>,
	/// Local mirror sources omit ancestor effects/clips (the destination
	/// applies them). Their bounds in viewport axes.
	capture_viewport:       Option<gfx::Rect>,
	/// Ancestor clip-chain entries omitted while producing a local source.
	capture_omit_clips:     Vec<u32>,
	/// Bounds of the clips pushed in the current layer with the space they
	/// are in ([`clip_bounds`]); `None` when it pushed none.
	view:                   Option<(gfx::Rect, u32)>,
	/// The fragment being recorded: its border box grown by the culling
	/// slack, the space it is in and the [`Clips::layers`] depth of its top
	/// level, where culling goes no further than it.
	bound:                  Option<(gfx::Rect, u32, usize)>,
	/// Viewport to the local space of the fragment being recorded: layers
	/// inside settle their rasters on its texel grid, wherever it shows.
	local:                  Option<Mat4>,
	/// While the element being painted draws its text and icons in vibrant
	/// ink ([`super::vibrancy`]), the layer its color glyphs paint through
	/// ([`super::vibrancy::duotone`]).
	duotone:                Option<(gfx::Vibrancy, gfx::Layer)>,
	/// Side conditions of the current list (if any).
	listing:                Listing,
	list_scratch:           &'a mut ListScratch,
	/// Fragment and chunk work so far.
	pub counts:             super::PaintCounts,
}

/// A film is the live surface at one instant; a reusable snapshot omits
/// transient native field adornments.
#[derive(Clone, Copy)]
pub(super) struct Subject {
	pub node:           NodeId,
	pub field_overlays: bool,
}

/// A capture never records or reuses a fragment: the selection can cut
/// through any recording, and must not enter the window's caches.
#[derive(Clone, Copy)]
pub(super) enum Capture<'a> {
	/// Just this subtree, with its ancestor effects and clips.
	Only(Subject),
	/// The window without any of these subtrees.
	#[cfg_attr(wasm, allow(dead_code, reason = "film readback is native only"))]
	Except(&'a [NodeId]),
}

impl Capture<'_> {
	pub(super) fn root(self) -> Option<NodeId> {
		match self {
			Self::Only(subject) => Some(subject.node),
			Self::Except(_) => None,
		}
	}

	pub(super) fn excludes(self, doc: &Document, node: NodeId) -> bool {
		let mut ancestors = doc.inclusive_ancestors(node);
		match self {
			Self::Only(subject) => !ancestors.any(|id| id == subject.node),
			Self::Except(roots) => ancestors.any(|id| roots.contains(&id)),
		}
	}
}

/// What the layer of a stacking context holds, for its bounds
/// ([`Emitter::layer`]).
enum Holds<'a> {
	/// The context's subtree, painted inline.
	Subtree,
	/// A fragment root's recording over its border box and the ink its
	/// subtree paints past it ([`overflow_window`]), and what the root paints
	/// around it itself ([`own_ink`]).
	Recording(&'a OnceCell<gfx::Rect>),
}

/// Post-filter clip and mask coverage, drawn in the element's local space.
struct Coverage {
	node:   NodeId,
	box_:   BoxGeom,
	source: gfx::Rect,
	bounds: gfx::Rect,
	clip:   Option<Arc<gfx::Scene>>,
	mask:   bool,
}

/// An element's compositing layer and any coverage drawn into its surface.
struct Compositing {
	layer:    gfx::Layer,
	coverage: Option<Coverage>,
}

/// What of a box [`Emitter::paint_box`] paints.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
	/// All of it.
	Whole,
	/// What lies inside its border box: all but its outer shadows and
	/// outline (a fragment root's recording; the parent paints the rest).
	Inside,
}

/// Clip bookkeeping of an [`Emitter`], kept in [`Caches`] so a build
/// allocates nothing once the buffers have grown.
#[derive(Default)]
pub struct Clips {
	/// Clips pushed in every open layer, outermost first; the current
	/// layer's are `active[start..]`.
	active: Vec<u32>,
	/// The layers around the current one, outermost first.
	layers: Vec<Enclosing>,
	/// Scratch chain for clip syncing.
	chain:  Vec<u32>,
}

/// What a layer goes on with once the one opened inside it closes
/// ([`Emitter::suspend`], [`Emitter::resume`]).
struct Enclosing {
	/// Clip chain at its boundary ([`Emitter::base`]).
	base:     u32,
	/// Where its clips start in [`Clips::active`].
	start:    usize,
	/// Its raster scale and translation.
	scale:    f32,
	offset:   Vec2,
	/// The clip chain its pushed clips are synced to and their bounds
	/// ([`Emitter::synced`], [`Emitter::view`]): they stay pushed, under the
	/// layer inside, until it goes on.
	synced:   Option<u32>,
	coverage: Option<(Coverage, bool)>,
	view:     Option<(gfx::Rect, u32)>,
}

impl<'a> Emitter<'a> {
	pub(super) fn env(&self, density: f32, offset: Vec2, snap: Vec2) -> super::PaintEnvKey {
		super::PaintEnvKey::new(
			self.doc,
			density,
			offset,
			snap,
			self.fonts.cascade_generation(),
			self.duotone.as_ref().map(|(ink, _)| *ink),
		)
	}

	/// A writer over `scene` for `doc`.
	pub(super) fn new(
		doc: &'a Document,
		scene: &'a mut gfx::Scene,
		fonts: &'a mut txt::FontSystem,
		gpu: &'a gfx::Gpu,
		renderer: &'a mut gfx::Renderer,
		caches: &'a mut Caches,
		frame: u64,
		timed: &'a mut TimedPaint,
	) -> Self {
		let Caches {
			masks,
			urls,
			texts,
			svg_paths,
			svg_scratch,
			raster,
			raster_revision,
			glyphs,
			clips,
			retained,
			list_scratch,
		} = caches;
		#[cfg(test)]
		let cull = !doc.paint.unculled;
		#[cfg(not(test))]
		let cull = true;
		Self {
			doc,
			scene,
			fonts,
			gpu,
			renderer,
			urls,
			masks,
			retained,
			texts,
			svg_paths,
			svg_scratch,
			glyphs,
			raster,
			raster_revision,
			scale: doc.scale,
			offset: Vec2::ZERO,
			device: doc.scale,
			now: doc.now,
			frame,
			timed,
			animating: false,
			settling: false,
			resettling: false,
			wakes: Vec::new(),
			snap: Vec2::ZERO,
			canvas: super::canvas_source(doc),
			clips,
			start: 0,
			base: NO_CLIP,
			synced: None,
			cull,
			selection: crate::input::Bounds::new(doc),
			capture: None,
			capture_viewport: None,
			capture_omit_clips: Vec::new(),
			view: None,
			bound: None,
			local: None,
			duotone: None,
			listing: Listing::default(),
			list_scratch,
			counts: super::PaintCounts::default(),
		}
	}

	/// Paints every item of `plan`, then records the barrier roots inside
	/// recordings it kept ([`Self::record_barriers`]).
	pub fn run(&mut self, plan: &Plan) {
		self.check_barriers(plan);
		self.run_selected(plan);
		self.record_barriers(plan);
	}

	/// Replays the selection; a destination-local capture omits ancestor
	/// effects and clips which the destination will reapply.
	pub(super) fn replay(&mut self, plan: &Plan, capture: Capture<'a>, local: Option<gfx::Rect>) {
		self.capture = Some(capture);
		self.capture_viewport = local;
		if capture.excludes(self.doc, self.canvas)
			|| capture.root().is_some_and(|root| root != self.doc.root())
		{
			// Do not propagate an omitted body's background onto the root.
			// An isolated body paints its own background instead.
			self.canvas = self.doc.root();
		}
		self.run_selected(plan);
	}

	fn run_selected(&mut self, plan: &Plan) {
		let _span = tracing::trace_span!("emit").entered();
		let root = self.capture.and_then(Capture::root);
		let inline_owner = root.and_then(|node| super::capture_inline_owner(self.doc, node));
		if self.capture_viewport.is_some()
			&& let Some(root) = root
		{
			let outer = plan
				.items
				.iter()
				.find_map(|item| match *item {
					Item::Push { node, geo, .. } | Item::Box { node, geo, .. } if node == root => {
						Some(plan.geos[geo as usize].clip)
					},
					_ => None,
				})
				.unwrap_or(NO_CLIP);
			let mut at = outer;
			while at != NO_CLIP {
				self.capture_omit_clips.push(at);
				at = plan.clips[at as usize].parent;
			}
		}
		self.clips.active.clear();
		self.clips.layers.clear();
		self.item_range(plan, 0..plan.items.len(), inline_owner, None);
		self.sync(plan, self.base);
	}

	/// Paints the items of `plan` in `range` (whole layers), returning the
	/// last item visited. For an inline-only capture `inline_owner` is its
	/// paragraph's box. `direct` begins the list being recorded and must not
	/// recursively record itself.
	fn item_range(
		&mut self,
		plan: &Plan,
		range: Range<usize>,
		inline_owner: Option<NodeId>,
		direct: Option<usize>,
	) -> usize {
		let mut at = range.start;
		let mut tail = at;
		let list = self.can_list();
		let capture = self.capture;
		// Recorded windows and barriers are rare: while none exists no push can
		// be a fragment root, so the per-push map borrow can be skipped entirely.
		let any_fragments = !self.doc.paint.fragments.borrow().is_empty();
		while at < range.end {
			let index = at;
			let item = plan.items[index];
			at += 1;
			tail = index;
			if let Some(capture) = capture {
				match item {
					Item::Push { node, .. }
						if capture.excludes(self.doc, node)
							&& !capture.root().is_some_and(|root| {
								self.doc.inclusive_ancestors(root).any(|n| n == node)
							}) =>
					{
						// Entire unrelated stacking context, including nested layers.
						let mut depth = 1;
						while depth > 0 {
							match plan.items[at] {
								Item::Push { .. } => depth += 1,
								Item::Pop => depth -= 1,
								_ => {},
							}
							at += 1;
						}
						continue;
					},
					Item::Box { node, .. }
						if Some(node) != inline_owner && capture.excludes(self.doc, node) =>
					{
						continue;
					},
					Item::Over { node, .. } if capture.excludes(self.doc, node) => continue,
					_ => {},
				}
			}
			match item {
				Item::Push { node, geo, space } => {
					let fragment =
						capture.is_none() && any_fragments && self.doc.paint.is_fragment(node);
					if fragment {
						// A window or barrier can be re-recorded independently,
						// and its placement must still be checked on each emit.
						self.listing.blocked = true;
						// Inside a recording, a layer rastered at another scale
						// than the device's would resample a nested recording made
						// at the device scale: the root paints inline there, as
						// rastered.
						let resampled = self.bound.is_some() && self.scale != self.device;
						if !resampled && let Some(end) = self.fragment_end(plan, at - 1) {
							self.fragment_root(plan, at - 1, end);
							at = end + 1;
							continue;
						}
						// A fragment root painting inline is no barrier: a
						// change inside it changes the recording around it.
						if let Some(state) = self.doc.paint.fragments.borrow_mut().get_mut(&node) {
							state.barrier = None;
							state.attempted = self.frame;
						}
					}
					let geo = plan.geos[geo as usize];
					self.sync(plan, geo.clip);
					if !fragment
						&& list
						&& direct != Some(index)
						&& let Some(end) = plan.span(node).map(|len| index + len as usize)
						&& end > at
						&& end <= range.end
						&& self.list(plan, index..end).is_some()
					{
						at = end;
						continue;
					}
					if self.listing.depth != 0 && self.doc.anim.value_slots.forces_space(node) {
						self.listing.blocked = true;
					}
					let transform = space.map(|s| plan.spaces[s as usize].transform);
					self.snap = if transform.is_some() {
						Vec2::ZERO
					} else {
						geo.snap
					};
					let shape = own_clip(plan, node, index, geo.clip);
					let layer = self.layer(node, plan.layer_box(node), transform, Holds::Subtree, shape);
					let to_screen = self.screen(plan, node, space);
					self.open(node, layer, to_screen, geo.clip);
				},
				Item::Pop => self.close(plan),
				Item::Box { node, geo, run, fold } => {
					if plan.is_held(geo) {
						// Wholly outside its clip: neither it nor its run shows.
						self.mark_culled();
						at += run as usize;
						continue;
					}
					let geo = plan.geos[geo as usize];
					self.sync(plan, geo.clip);
					self.snap = geo.snap;
					let view = self
						.view
						.and_then(|(rect, space)| (space == geo.space).then_some(rect));
					if let Some(v) = view
						&& capture.is_none()
						&& !reaches(self.doc.node(node), geo.origin[1], &v)
						&& !crate::extension::affects_subtree(self.doc, node)
						&& flow_extent(self.doc, plan, node).is_some_and(|[top, bottom]| {
							geo.origin[1] + bottom < v.y || v.bottom() < geo.origin[1] + top
						}) {
						// Neither the box nor its run paints inside the clips.
						self.mark_culled();
						at += run as usize;
						continue;
					}
					let end = at + run as usize;
					if list
						&& run >= MIN_LIST_RUN
						&& direct != Some(index)
						&& end <= range.end
						&& let Some(last) = self.list(plan, index..end)
					{
						at = end;
						tail = last;
						continue;
					}
					if fold {
						self.paint_folded(node, geo.border);
					} else {
						self.paint_box(node, geo, view, Part::Whole);
					}
					// A scroller's run held back but for what shows: only
					// that is visited, in order, as the run would be.
					if end <= range.end
						&& let Some(shown) = plan.shown_run(self.doc, index)
					{
						for [from, len] in shown {
							let (from, len) = (from as usize, len as usize);
							tail = self.item_range(plan, from..from + len, inline_owner, direct);
						}
						at = end;
					}
				},
				Item::Over { node, geo } => {
					if plan.is_held(geo) {
						continue;
					}
					let geo = plan.geos[geo as usize];
					self.sync(plan, geo.clip);
					self.snap = geo.snap;
					self.over(node, geo.border);
				},
			}
		}
		tail
	}

	/// Chunks use the fragment's invalidation contract; an ordinary window
	/// emit or capture must still run painters it would otherwise visit.
	const fn can_list(&self) -> bool {
		#[cfg(test)]
		if self.doc.paint.uncached {
			return false;
		}
		self.bound.is_some()
			&& self.capture.is_none()
			&& self.cull
			&& self.listing.depth < MAX_LIST_DEPTH
	}

	/// A selection can affect a list only if it reaches the subtree being
	/// painted: lists hold highlight runs, while box culling holds the line
	/// boxes the highlights lie in.
	pub(super) fn selects_subtree(&self, node: NodeId) -> bool {
		self
			.selection
			.as_ref()
			.is_some_and(|b| !b.excludes_subtree(self.doc, node))
	}

	/// Reports a draw (or a run) skipped against the current view.
	pub(super) const fn mark_culled(&mut self) {
		self.listing.culled = true;
	}

	/// The current list contains paint that must be run even when unchanged.
	pub(super) const fn block_list(&mut self) {
		self.listing.blocked = true;
	}

	/// Appends a current subsequence, or emits it into a scratch scene and
	/// keeps its commands. The entry clip sync already happened in the
	/// destination; a run's exit chain is restored without emitting a second
	/// copy of the clip commands. A rejected recording still paints once.
	fn list(&mut self, plan: &Plan, range: Range<usize>) -> Option<usize> {
		let (node, geo, layer) = match plan.items[range.start] {
			Item::Box { node, geo, .. } => (node, geo, None),
			Item::Push { node, geo, space } => {
				debug_assert!(matches!(plan.items[range.end - 1], Item::Pop));
				(node, geo, Some(space))
			},
			_ => unreachable!("only boxes and layers start a list"),
		};
		let doc = self.doc;
		if node == doc.root()
			|| node == doc.body()
			|| crate::extension::affects_subtree(doc, node)
			|| self.selects_subtree(node)
		{
			return None;
		}
		let geo = plan.geos[geo as usize];
		let mut clip = geo.clip;
		while clip != self.base {
			if clip == NO_CLIP {
				return None;
			}
			clip = plan.clips[clip as usize].parent;
		}
		let matrix = |m: Mat4| m.to_cols_array().map(f32::to_bits);
		let key = ListKey {
			origin: geo.origin.to_array().map(f32::to_bits),
			env:    self.env(self.scale, self.offset, geo.snap),
			clips:  [self.base, geo.clip],
			len:    range.len(),
			depth:  self.listing.depth,
			layer:  layer.map(|space| ListLayer {
				outer:     matrix(plan.spaces[geo.space as usize].to_viewport),
				local:     self.local.map(matrix),
				transform: space.map(|s| matrix(plan.spaces[s as usize].transform)),
			}),
		};
		let bits = |rect: gfx::Rect, space| {
			([rect.x, rect.y, rect.w, rect.h].map(f32::to_bits), space == geo.space)
		};
		let view = ListView {
			clip:     self.view.map(|(rect, space)| bits(rect, space)),
			bound:    self.bound.map(|(rect, space, _)| bits(rect, space)),
			at_bound: self
				.bound
				.is_some_and(|(_, _, depth)| depth == self.clips.layers.len()),
		};
		let mut lists = doc.paint.lists.borrow_mut();
		if let Some(list) = lists.get_mut(&node)
			&& !list.stale
			&& list.key == key
			&& list.culled.is_none_or(|was| was == view)
		{
			list.used = self.frame;
			let Some(scene) = &list.scene else {
				self.listing.blocked = true;
				return None;
			};
			let tail = list.tail;
			self.listing.culled |= list.culled.is_some();
			self.scene.append_cached(scene);
			drop(lists);
			self.counts.chunks_reused += 1;
			if let Some(index) = tail.map(|offset| range.start + offset) {
				let (Item::Box { geo, .. } | Item::Over { geo, .. }) = plan.items[index] else {
					unreachable!("a plain run's tail is a box or scrollbar");
				};
				self.sync_clips(plan, plan.geos[geo as usize].clip, false);
				return Some(index);
			}
			return Some(range.start);
		}
		let depth = self.listing.depth;
		let previous = lists.remove(&node);
		drop(lists);
		let (recording, mut images) = previous.map_or_else(Default::default, |l| (l.scene, l.images));
		let mut scene = recording.and_then(Arc::into_inner).unwrap_or_else(|| {
			std::mem::replace(
				&mut self.list_scratch.0[depth],
				gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT),
			)
		});
		scene.clear(stencil_color::Rgba8::TRANSPARENT);
		std::mem::swap(self.scene, &mut scene);
		let listing =
			Listing { depth: depth + 1, clip_min: self.clips.active.len(), ..Listing::default() };
		let parent = std::mem::replace(&mut self.listing, listing);
		let settling = std::mem::take(&mut self.settling);
		let timed = self.timed.0.len();
		let start = range.start;
		let tail = self.item_range(plan, range, None, Some(start));
		let current = std::mem::replace(&mut self.listing, parent);
		self.listing.culled |= current.culled;
		self.listing.blocked |= current.blocked;
		let keep = !current.blocked && !self.settling && timed == self.timed.0.len();
		self.settling |= settling;
		std::mem::swap(self.scene, &mut scene);
		images.clear();
		let scene = if keep {
			for image in scene.own_image_dependencies() {
				if !images.iter().any(|&(known, _)| known == image) {
					images.push((image, self.renderer.image_version(image)));
				}
			}
			let scene = Arc::new(scene);
			self.scene.append_cached(&scene);
			Some(scene)
		} else {
			self.scene.append(&mut scene);
			self.list_scratch.0[depth] = scene;
			if !current.blocked {
				return Some(tail);
			}
			None
		};
		doc.paint.lists.borrow_mut().insert(node, Listed {
			scene,
			key,
			culled: current.culled.then_some(view),
			tail: layer.is_none().then_some(tail - start),
			stale: false,
			images,
			used: self.frame,
		});
		self.counts.chunks_recorded += u32::from(keep);
		Some(tail)
	}

	/// The local → viewport transform a layer of `node` in `space` settles its
	/// raster through ([`Self::raster`]). A value slot animating the layer's
	/// transform ([`crate::anim::slots`]) shares its parent's texel grid, so
	/// the cached raster serves every value the slot takes.
	fn screen(&self, plan: &Plan, node: NodeId, space: Option<u32>) -> Option<Mat4> {
		space
			.filter(|_| !self.doc.anim.value_slots.forces_space(node))
			.map(|s| plan.spaces[s as usize].to_viewport)
	}

	/// Pushes `layer` of stacking context `node` (raster settled through
	/// `to_screen`, its local → viewport transform, see [`Self::raster`]),
	/// whose outer clip is `clip`.
	fn open(&mut self, node: NodeId, effect: Compositing, to_screen: Option<Mat4>, clip: u32) {
		let Compositing { mut layer, coverage } = effect;
		let to_screen = to_screen.map(|m| self.local.map_or(m, |local| local * m));
		let (scale, offset, snap) = self.raster(node, &layer, to_screen);
		if let Some(d) = snap {
			layer.transform = Mat4::from_translation(d.extend(0.0)) * layer.transform;
		}
		let raster = |layer: &mut gfx::Layer| {
			layer.set_raster_grid(scale, offset);
		};
		raster(&mut layer);
		self.suspend();
		if let Some(coverage) = coverage {
			let backdrop = !layer.backdrop.is_empty();
			let foreground = backdrop || !layer.filters.is_empty();
			let input = foreground.then(|| {
				let mut input = gfx::Layer::new(coverage.source);
				input.filters = std::mem::take(&mut layer.filters);
				input.clip = layer.clip;
				input.shape = layer.shape.clone();
				input.backdrop_scope = gfx::BackdropScope::Isolate;
				raster(&mut input);
				input
			});
			let backdrop = backdrop.then(|| {
				let mut behind = gfx::Layer::new(coverage.bounds);
				behind.backdrop = std::mem::take(&mut layer.backdrop);
				behind.backdrop_shape = layer.backdrop_shape;
				behind.clip = layer.clip;
				behind.shape = layer.shape.clone();
				raster(&mut behind);
				behind
			});
			// Its own backdrop filter reads outside this group; descendant
			// filters read inside the separately isolated foreground.
			layer.backdrop_scope = if backdrop.is_some() {
				gfx::BackdropScope::Inherit
			} else {
				gfx::BackdropScope::Isolate
			};
			self.scene.push_layer(layer);
			if let Some(behind) = backdrop {
				self.scene.push_layer(behind);
				self.scene.pop_layer();
			}
			if let Some(input) = input {
				self.scene.push_layer(input);
			}
			self
				.clips
				.layers
				.last_mut()
				.expect("suspended layer")
				.coverage = Some((coverage, foreground));
		} else {
			self.scene.push_layer(layer);
		}
		self.start = self.clips.active.len();
		self.scale = scale;
		self.offset = offset;
		self.base = clip;
		// No clips pushed in the new layer yet: its boundary chain.
		self.synced = Some(clip);
		self.view = None;
	}

	/// Pops the layer [`Self::open`] pushed last.
	fn close(&mut self, plan: &Plan) {
		// Pops the layer's own clips: `active` ends at `start`.
		self.sync(plan, self.base);
		if let Some((coverage, foreground)) = self
			.clips
			.layers
			.last_mut()
			.and_then(|enclosing| enclosing.coverage.take())
		{
			if foreground {
				self.scene.pop_layer();
			}
			if let Some(clip) = coverage.clip {
				self
					.scene
					.push_mask(coverage.bounds, gfx::BlendMode::DestinationIn, false);
				self.scene.append_cached(&clip);
				self.scene.pop_layer();
			}
			if coverage.mask {
				background::apply_mask(self, coverage.node, &coverage.box_, coverage.bounds);
			}
		}
		self.scene.pop_layer();
		self.resume();
	}

	/// Sets the current layer aside while one opens inside it.
	fn suspend(&mut self) {
		let enclosing = Enclosing {
			base:     self.base,
			start:    self.start,
			scale:    self.scale,
			offset:   self.offset,
			synced:   self.synced,
			view:     self.view,
			coverage: None,
		};
		self.clips.layers.push(enclosing);
	}

	/// Goes on with the layer [`Self::suspend`] set aside last, the one
	/// inside it closed with none of its clips left in [`Clips::active`]:
	/// the clips this one had pushed are the pushed ones again, so what it
	/// was synced to and their bounds hold without another [`Self::sync`].
	fn resume(&mut self) {
		let Some(enclosing) = self.clips.layers.pop() else {
			self.synced = None;
			return;
		};
		self.base = enclosing.base;
		self.start = enclosing.start;
		self.scale = enclosing.scale;
		self.offset = enclosing.offset;
		self.synced = enclosing.synced;
		self.view = enclosing.view;
	}

	/// The index of the [`Item::Pop`] closing the [`Item::Push`] at `push`
	/// when it opens a fragment root
	/// ([`crate::retention::Recording::Fragment`]) that paints through a
	/// recording: its own space with its box at the local origin and a border
	/// box of some size. `None` paints it inline.
	fn fragment_end(&self, plan: &Plan, push: usize) -> Option<usize> {
		let Item::Push { node, space: Some(_), .. } = plan.items[push] else {
			return None;
		};
		if !plan.records_subtree(self.doc, node) {
			return None;
		}
		let l = &self.doc.node(node).layout;
		if !(l.width > 0.0 && l.height > 0.0 && l.width.is_finite() && l.height.is_finite()) {
			return None;
		}
		let end = push + (plan.span(node)? as usize).checked_sub(1)?;
		let framed = matches!(plan.items.get(push + 1), Some(&Item::Box { node: b, .. }) if b == node)
			&& matches!(plan.items.get(end), Some(Item::Pop));
		debug_assert!(framed, "a fragment root's part of the order is its layer");
		framed.then_some(end)
	}

	/// Paints fragment root context `plan.items[push..=end]` (see
	/// [`Self::fragment_end`]): its layer when it has effects or more than a
	/// translation (else the fragment lands at the translation in the current
	/// layer), its outer shadows, its recording ([`Self::record`]) over its
	/// border box and its outline.
	///
	/// Drawn at a translation the root is a barrier
	/// ([`super::Fragmented::barrier`]), also in a layer of its own: all the
	/// recording around it holds of it then is that layer, its outer shadows
	/// and outline and the reference, none of which a change inside the root
	/// moves, and the renderer rasters a layer around a reference again when
	/// the fragment under it shows other pixels. Not while a value slot moves
	/// or fades the layer (the plan decides that with the slot), nor while
	/// the layer's raster has yet to settle, which takes another record.
	fn fragment_root(&mut self, plan: &Plan, push: usize, end: usize) {
		let (Item::Push { node, geo, space }, Item::Box { geo: inner, .. }) =
			(plan.items[push], plan.items[push + 1])
		else {
			unreachable!("fragment_end checked the items");
		};
		let outer = plan.geos[geo as usize];
		let inner = plan.geos[inner as usize];
		self.sync(plan, outer.clip);
		let overflow = OnceCell::new();
		let effect = self.root_layer(plan, push, &overflow);
		let layer = &effect.layer;
		let plain = effect.coverage.is_none()
			&& inner.clip == outer.clip
			&& layer.slot.is_none()
			&& layer.opacity >= 1.0
			&& layer.filters.is_empty()
			&& layer.backdrop.is_empty()
			&& layer.shape.is_none()
			&& layer.clip.is_none()
			&& layer.output_clip.is_none()
			&& layer.mask.is_none()
			&& layer.blend == gfx::BlendMode::Normal;
		let translation = plain
			.then(|| geometry::as_translation(&layer.transform))
			.flatten();
		let mut barrier = self
			.placement(plan, push, &overflow)
			.filter(|_| layer.slot.is_none() && effect.coverage.is_none());
		let (origin, space) = if let Some(t) = translation {
			// Nothing to composite: the fragment lands at the translation,
			// its box snapping from there as from a layer's local origin.
			if self.raster.remove(&node).is_some() {
				*self.raster_revision += 1;
			}
			self.snap = t;
			(t + inner.origin, outer.space)
		} else {
			if let Some(placed) = &mut barrier {
				placed.layer = Some(layer.clone());
			}
			let to_screen = self.screen(plan, node, space);
			let settling = std::mem::replace(&mut self.settling, false);
			self.open(node, effect, to_screen, outer.clip);
			if self.settling {
				barrier = None;
			}
			self.settling |= settling;
			self.sync(plan, inner.clip);
			self.snap = inner.snap;
			(inner.origin, inner.space)
		};
		// Recorded at the device scale, unless the raster it lands in is finer
		// (a tilted card's supersample, a magnified layer): recorded at that
		// one, its glyphs land 1:1 there instead of magnified. Only one at the
		// device scale is a barrier, which records again on its own (`top`).
		let density = self.scale.max(self.device);
		if density != self.device {
			barrier = None;
		}
		let view = self.view.and_then(|(rect, s)| (s == space).then_some(rect));
		let border = inner.border.translated(origin - inner.origin);
		self.outer_ink(node, border, view, false);
		let seen = view.map(|v| v - origin);
		let windowed_barrier = {
			let mut fragments = self.doc.paint.fragments.borrow_mut();
			let state = fragments
				.get_mut(&node)
				.expect("fragment roots keep their state");
			state.attempted = self.frame;
			state.seen = seen.filter(|_| state.windowed);
			state.barrier = barrier.map(|mut placement| {
				placement.windowed = state.windowed;
				placement.window = state.window.filter(|_| state.windowed);
				placement
			});
			state.windowed && state.barrier.is_some()
		};
		let (fragment, at) = self.record(plan, push, end, seen, overflow.into_inner(), density);
		if windowed_barrier {
			let mut fragments = self.doc.paint.fragments.borrow_mut();
			let state = fragments
				.get_mut(&node)
				.expect("fragment roots keep their state");
			if let Some(placement) = &mut state.barrier {
				placement.window = state.window;
			}
		}
		self
			.scene
			.fragment(gfx::Rect::from_origin_size(origin + at, fragment.size), &fragment);
		self.outer_ink(node, border, view, true);
		if translation.is_none() {
			self.close(plan);
		}
	}

	/// The layer fragment root context `plan.items[push..]` composites its
	/// recording in, as derived from the document before [`Self::open`]
	/// settles its raster: what [`super::Placement::layer`] keeps and
	/// [`Self::check_barriers`] derives again to compare. Its bounds hold the
	/// recording and the root's own ink ([`Holds::Recording`]) unless the
	/// root is windowed (its window may reach past its border box).
	fn root_layer(
		&mut self,
		plan: &Plan,
		push: usize,
		overflow: &OnceCell<gfx::Rect>,
	) -> Compositing {
		let Item::Push { node, geo, space } = plan.items[push] else {
			unreachable!("a fragment root's context starts with its layer");
		};
		let transform = space.map(|s| plan.spaces[s as usize].transform);
		self.snap = Vec2::ZERO;
		let holds = if self.doc.paint.windowed(node) {
			Holds::Subtree
		} else {
			Holds::Recording(overflow)
		};
		let geo = plan.geos[geo as usize];
		self.layer(node, plan.layer_box(node), transform, holds, own_clip(plan, node, push, geo.clip))
	}

	/// Where fragment root context `plan.items[push..]` is drawn when it
	/// paints through its recording at a translation, as far as the paint
	/// order tells ([`super::Placement`]; its style tells the rest, and
	/// [`Self::root_layer`] a layer of its own). `None` when it paints
	/// inline, or composites under a clip of its own, by more than a
	/// translation or in a layer a value slot forces.
	fn placement(
		&self,
		plan: &Plan,
		push: usize,
		overflow: &OnceCell<gfx::Rect>,
	) -> Option<super::Placement> {
		self.fragment_end(plan, push)?;
		let (Item::Push { node, geo, space: Some(space) }, Item::Box { geo: inner, .. }) =
			(plan.items[push], plan.items[push + 1])
		else {
			return None;
		};
		if self.doc.anim.value_slots.forces_layer(node) {
			return None;
		}
		let plain = plan.geos[geo as usize].clip == plan.geos[inner as usize].clip;
		let at = plain
			.then(|| geometry::as_translation(&plan.spaces[space as usize].transform))
			.flatten()?;
		let n = self.doc.node(node);
		// A referenced clip can appear or change without this style
		// changing. Such coverage lives outside the recording.
		if matches!(n.style.computed.get(Property::ClipPath), crate::css::Value::Url(_)) {
			return None;
		}
		let phase = plan.geos[inner as usize].origin;
		Some(super::Placement {
			at:       at + phase,
			size:     gfx::Size::new(n.layout.width, n.layout.height),
			windowed: false,
			window:   None,
			full:     self.fragment_overflow(node, phase, overflow),
			style:    Rc::clone(&n.style.computed),
			layer:    None,
		})
	}

	/// Measures the root's recording bounds once for its layer and placement.
	fn fragment_overflow(
		&self,
		node: NodeId,
		phase: Vec2,
		overflow: &OnceCell<gfx::Rect>,
	) -> gfx::Rect {
		*overflow.get_or_init(|| overflow_window(self.doc, node, self.device, phase))
	}

	/// Before painting: the barrier roots that repainted themselves
	/// ([`super::PaintState::barriers`]) and are no longer drawn as the
	/// recordings around them drew them (moved, resized, restyled outside
	/// their border boxes, painting inline or gone from the order) make
	/// those recordings stale, up to the first barrier, as a change inside
	/// them would. A root drawn in a layer of its own is drawn alike while
	/// the layer derived now equals the one drawn (every field: none may
	/// change under the recording around it). A stale windowed barrier must
	/// also still cover what its enclosing recording shows: descendant ink
	/// can grow past the window even without a repaint of the root itself.
	fn check_barriers(&mut self, plan: &Plan) {
		let doc = self.doc;
		let checks = &doc.paint.barriers;
		let fragments = &doc.paint.fragments;
		let mut found: smallvec::SmallVec<[(usize, NodeId); 4]> = {
			let fragments = fragments.borrow();
			let windowed = |s: &super::Fragmented| s.windowed && s.barrier.is_some();
			if checks.is_empty() && !fragments.values().any(|s| windowed(s) && s.stale) {
				return;
			}
			checks
				.iter()
				.copied()
				.chain(
					fragments
						.iter()
						.filter(|(_, s)| windowed(s))
						.map(|(&node, _)| node),
				)
				.filter_map(|node| Some((plan.push(node)?, node)))
				.collect()
		};
		found.sort_unstable();
		found.dedup();
		let invalidate = |node: NodeId| {
			let mut fragments = fragments.borrow_mut();
			if let Some(state) = fragments.get_mut(&node) {
				state.barrier = None;
			}
			super::stale_up(&mut fragments, &mut doc.paint.lists.borrow_mut(), doc.ancestors(node));
		};
		for &node in checks {
			if !found.iter().any(|&(_, n)| n == node) {
				invalidate(node);
			}
		}
		// A failed check can make the next barrier up stale. Check children
		// first so a windowed ancestor sees that change too.
		for (at, node) in found.into_iter().rev() {
			let (windowed, window, seen, env, layered) = {
				let fragments = fragments.borrow();
				let Some(state) = fragments.get(&node) else {
					continue;
				};
				let Some(was) = &state.barrier else {
					continue;
				};
				if !checks.contains(&node) && !state.stale {
					continue;
				}
				(state.windowed, state.window, state.seen, state.env, was.layer.is_some())
			};
			let overflow = OnceCell::new();
			let mut now = self.placement(plan, at, &overflow);
			if let Some(now) = &mut now {
				now.windowed = windowed;
				now.window = window;
				if layered {
					let effect = self.root_layer(plan, at, &overflow);
					if effect.coverage.is_some() {
						invalidate(node);
						continue;
					}
					now.layer = Some(effect.layer);
				}
			}
			let kept = fragments
				.borrow()
				.get(&node)
				.and_then(|state| state.barrier.as_ref())
				.zip(now.as_ref())
				.is_some_and(|(was, now)| was.same(now));
			let holds_env = || {
				let g = plan.layer_box(node);
				env == Some(self.env(self.device, g.origin * self.device, g.snap))
			};
			let covers = || {
				window.is_none_or(|window| {
					seen.is_some_and(|seen| {
						if within(&seen, &window) {
							return true;
						}
						let want = seen.intersect(&source_ink(doc, node));
						want.is_empty() || within(&want, &window)
					})
				})
			};
			if !kept || !holds_env() || !covers() {
				invalidate(node);
			}
		}
	}

	/// After painting: records afresh the barrier roots
	/// ([`super::Fragmented::barrier`]) still stale, those inside recordings
	/// the build kept (outermost first: a new recording can also record
	/// barriers inside it).
	/// Each draws through the reference the kept recording holds, its newest
	/// recording published to the renderer ([`Self::record`]).
	fn record_barriers(&mut self, plan: &Plan) {
		let doc = self.doc;
		let fragments = &doc.paint.fragments;
		let mut roots: smallvec::SmallVec<[(usize, NodeId); 4]> = {
			let fragments = fragments.borrow();
			if !fragments.values().any(|s| s.stale && s.barrier.is_some()) {
				return;
			}
			// Recording an outer root can refresh a descendant or reuse an
			// intermediate recording without visiting it. Check each barrier
			// at its turn rather than skipping the outer root's subtree.
			fragments
				.iter()
				.filter(|(_, state)| state.barrier.is_some())
				.filter_map(|(&node, _)| Some((plan.push(node)?, node)))
				.collect()
		};
		roots.sort_unstable_by_key(|&(at, _)| at);
		// What a pending root's enclosing recording shows of it.
		let pending = |node: NodeId| {
			fragments
				.borrow()
				.get(&node)
				.filter(|s| s.stale && s.barrier.is_some())
				.map(|s| s.seen)
		};
		for (at, node) in roots {
			if let Some(seen) = pending(node)
				&& let Some(end) = self.fragment_end(plan, at)
			{
				self.top();
				self.record(plan, at, end, seen, None, self.device);
			}
		}
	}

	/// Returns to the top of the window scene, outside every layer and clip,
	/// to record a fragment on its own.
	fn top(&mut self) {
		self.capture = None;
		self.capture_viewport = None;
		self.clips.active.clear();
		self.clips.layers.clear();
		self.start = 0;
		self.base = NO_CLIP;
		self.synced = None;
		self.view = None;
		self.scale = self.device;
		self.offset = Vec2::ZERO;
	}

	/// The recording of fragment root context `plan.items[push..=end]` (see
	/// [`Self::fragment_end`]): the last one while it holds, else its
	/// border-box content and descendants recorded afresh at `density` (device
	/// px per CSS px its glyphs and snapping are baked at; a recording at
	/// another one records again) into a new version. Clips around the root
	/// are left to where the fragment is referenced; culling inside stops at
	/// its border box.
	///
	/// A windowed root ([`crate::retention::Recording::Windowed`]) whose
	/// shown part `seen` (border-box local, the clips' bounds around it) is
	/// known records only its window: what of its ink shows, grown by
	/// [`WINDOW_MARGIN`] when only the shown part moved past the last window
	/// (the content as recorded), so moving it on re-places the recording.
	/// Returns the recording with its window's origin in border-box space.
	fn record(
		&mut self,
		plan: &Plan,
		push: usize,
		end: usize,
		seen: Option<gfx::Rect>,
		overflow: Option<gfx::Rect>,
		density: f32,
	) -> (Arc<gfx::Fragment>, Vec2) {
		let (Item::Push { node, geo, .. }, Item::Box { geo: inner, .. }) =
			(plan.items[push], plan.items[push + 1])
		else {
			unreachable!("fragment_end checked the items");
		};
		let n = self.doc.node(node);
		let whole = gfx::Rect::new(0.0, 0.0, n.layout.width, n.layout.height);
		let inner = plan.geos[inner as usize];
		let phase = inner.origin;
		// What a recording of the whole subtree covers: the border box and
		// the ink its subtree paints past it, so a fragment draws what the
		// subtree painted inline would.
		let overflow = overflow
			.filter(|_| density == self.device)
			.unwrap_or_else(|| overflow_window(self.doc, node, density, phase));
		let env = self.env(density, phase * density, inner.snap);
		let (seen, covered) = {
			let fragments = self.doc.paint.fragments.borrow();
			let state = &fragments[&node];
			// A requested recording inside a kept recording shows the same
			// part the enclosing recording references.
			let seen = state.windowed.then(|| seen.or(state.seen)).flatten();
			let covered = state.env == Some(env)
				&& seen
					.zip(state.window)
					.is_some_and(|(view, window)| within(&view, &window));
			(seen, covered)
		};
		// When the current window already covers everything shown, it also
		// covers the wanted ink. Only a window that might move needs its bounds.
		let ink = if seen.is_some() && !covered {
			source_ink(self.doc, node)
		} else {
			whole
		};
		let want = seen.map(|v| if covered { v } else { v.intersect(&ink) });
		let full = if want.is_none() { overflow } else { whole };
		let held = {
			let mut fragments = self.doc.paint.fragments.borrow_mut();
			let state = fragments
				.get_mut(&node)
				.expect("fragment roots keep their state");
			state.used = self.frame;
			let same_scale = state.env == Some(env);
			let current = !state.stale && same_scale;
			// The window the last recording holds, while it covers what must
			// show; a recording of the whole subtree covers it there, while
			// its ink overflows the border box as it did then.
			let held_window = state.window.filter(|window| {
				same_scale && want.is_some_and(|w| w.is_empty() || within(&w, window))
			});
			let whole_box = state.window.is_none()
				&& state.full == full
				&& want.is_none_or(|w| w.is_empty() || within(&w, &whole));
			match state.last.take() {
				Some(last)
					if current && (held_window.is_some() || (whole_box && last.size == full.size())) =>
				{
					state.last = Some(Arc::clone(&last));
					// Keep spare warm across short idle gaps so oscillating
					// panes reuse buffers instead of reallocating every other build.
					if state.spare.is_some() {
						state.spare_idle = state.spare_idle.saturating_add(1);
						if state.spare_idle >= 60 {
							state.spare = None;
							state.spare_idle = 0;
						}
					}
					let at = held_window.map_or_else(|| full.origin(), |window| window.origin());
					Ok((last, at))
				},
				last => {
					let images = std::mem::take(&mut state.images);
					let spare = state.spare.take();
					Err((state.id, state.version + 1, last, current, held_window, images, spare))
				},
			}
		};
		let (id, version, last, current, held_window, mut images, spare) = match held {
			Ok(last) => {
				self.counts.reused += 1;
				return last;
			},
			Err(stale) => stale,
		};
		// A content repaint can keep the same canvas and reference even
		// when it had extra room around what currently shows.
		let recorded_window = held_window.or_else(|| {
			want.map(|w| {
				if w.is_empty() {
					gfx::Rect::default()
				} else if current {
					// Only the shown part moved: room to move on.
					let m = Vec2::new(w.w.min(WINDOW_MARGIN), w.h.min(WINDOW_MARGIN));
					let grown =
						gfx::Rect::from_origin_size(w.origin() - m, w.size() + Size::from(m) * 2.0);
					on_grid(grown.intersect(&ink), density, phase)
				} else {
					on_grid(w, density, phase)
				}
			})
		});
		let window = recorded_window.unwrap_or(full);
		let size = window.size();
		// The last recording's buffers, unless something still holds it (the
		// renderer, until it draws the next); then the spare's, the one before
		// it, which the renderer let go, and the last becomes the spare.
		let (mut recording, spare) = match last.map(Arc::try_unwrap) {
			Some(Ok(last)) => {
				drop(spare);
				(last.scene, None)
			},
			held => {
				let held = held.and_then(Result::err);
				let scene = spare.and_then(Arc::into_inner).map_or_else(
					|| {
						held.as_ref().map_or_else(
							|| gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT),
							|last| last.scene.empty_like(),
						)
					},
					|spare| spare.scene,
				);
				(scene, held)
			},
		};
		recording.clear(stencil_color::Rgba8::TRANSPARENT);
		std::mem::swap(self.scene, &mut recording);
		let outer = plan.geos[geo as usize];
		let saved = (self.snap, self.bound, self.local);
		self.local =
			Some(plan.spaces[inner.space as usize].to_viewport.inverse()).filter(Mat4::is_finite);
		let omitted = self.capture_omit_clips.len();
		// The clips around the root apply where the fragment is referenced
		// (positioned descendants placed past the root never reach them).
		let mut at = outer.clip;
		while at != NO_CLIP {
			self.capture_omit_clips.push(at);
			at = plan.clips[at as usize].parent;
		}
		self.suspend();
		self.start = self.clips.active.len();
		self.base = outer.clip;
		self.synced = Some(outer.clip);
		self.scale = density;
		self.offset = Vec2::ZERO;
		// The cached window is border-box relative; the scene paints in
		// the local pixel grid, with the box at `phase` in that grid.
		let raster = window + phase;
		let bound = raster.outset(self.slack());
		self.bound = Some((bound, inner.space, self.clips.layers.len()));
		self.view = self.cull.then_some((bound, inner.space));
		let layered = raster.x != 0.0 || raster.y != 0.0 || density != self.device;
		if layered {
			self.scene.push_layer(super::canvas_layer(raster, density));
		}
		self.sync(plan, inner.clip);
		self.snap = inner.snap;
		let view = self
			.view
			.and_then(|(rect, s)| (s == inner.space).then_some(rect));
		// A layer inside still to settle records it again in the next build.
		let settling = std::mem::take(&mut self.settling);
		self.paint_box(node, inner, view, Part::Inside);
		self.item_range(plan, push + 2..end, None, None);
		// The recording settles it, not one around it.
		let unsettled = std::mem::replace(&mut self.settling, settling);
		self.resettling |= unsettled;
		// Pops the recording's clips, as the end of a layer.
		self.sync(plan, self.base);
		if layered {
			self.scene.pop_layer();
		}
		self.resume();
		(self.snap, self.bound, self.local) = saved;
		self.capture_omit_clips.truncate(omitted);
		std::mem::swap(self.scene, &mut recording);
		// Only the recording's own images: a fragment it references tracks
		// its own, and one changing records it again with the recordings
		// around it up to the first barrier (`refresh_fragments`).
		images.clear();
		for image in recording.own_image_dependencies() {
			if !images.iter().any(|&(known, _)| known == image) {
				images.push((image, self.renderer.image_version(image)));
			}
		}
		let fragment =
			Arc::new(gfx::Fragment { id, version, size, origin: window.origin(), scene: recording });
		if let Some(state) = self.doc.paint.fragments.borrow_mut().get_mut(&node) {
			state.last = Some(Arc::clone(&fragment));
			state.spare = spare;
			state.spare_idle = 0;
			state.version = version;
			state.env = Some(env);
			state.recorded_box = whole + phase;
			state.stale = false;
			state.unsettled = unsettled;
			state.images = images;
			state.window = recorded_window;
			state.full = full;
			// A kept recording can draw the new version through its older
			// reference, but only if its canvas still lands in the same box.
			if state.barrier.as_ref().is_some_and(|p| {
				p.windowed == state.windowed
					&& p.window == recorded_window
					&& p.size == whole.size()
					&& p.full == overflow
			}) {
				self.renderer.publish_fragment(&fragment);
			}
		}
		self.counts.recorded += 1;
		(fragment, window.origin())
	}

	/// The recording of fragment root `node` for
	/// [`Document::record_fragment_then`]: the one this build referenced,
	/// else recorded (or reused) on its own, wherever it shows.
	pub fn fragment_of(
		&mut self,
		plan: &Plan,
		node: NodeId,
	) -> Result<Arc<gfx::Fragment>, crate::snapshot::SnapshotError> {
		use crate::snapshot::SnapshotError;
		if !self.doc.contains(node) {
			return Err(SnapshotError::SourceRemoved);
		}
		let referenced = self
			.doc
			.paint
			.fragments
			.borrow()
			.get(&node)
			.filter(|state| state.used == self.frame)
			.and_then(|state| state.last.clone());
		if let Some(fragment) = referenced {
			return Ok(fragment);
		}
		let push = plan
			.items
			.iter()
			.position(|item| matches!(*item, Item::Push { node: n, .. } if n == node))
			.ok_or(SnapshotError::NoPaintBox)?;
		let end = self.fragment_end(plan, push).ok_or_else(|| {
			if self.doc.paint.is_fragment(node) {
				SnapshotError::InvalidBounds
			} else {
				SnapshotError::NoPaintBox
			}
		})?;
		self.top();
		Ok(self.record(plan, push, end, None, None, self.device).0)
	}

	/// Paints what of fragment root `node` (box at `origin`) lies outside its
	/// border box, in the parent: its outer shadows (under the fragment) or,
	/// `after` it, its outline. Culled like the box ([`Self::paint_box`]).
	fn outer_ink(
		&mut self,
		node: NodeId,
		snapped: geometry::SnappedBox,
		view: Option<gfx::Rect>,
		after: bool,
	) {
		let doc = self.doc;
		let n = doc.node(node);
		let look = Look::of_node(n);
		if look.hidden()
			|| !(if after {
				look.outline()
			} else {
				look.shadows()
			}) {
			return;
		}
		let cull = self.cull && cullable(doc, node, n);
		if let Some(v) = view.filter(|_| cull) {
			if outside(&snapped.local().raw().outset(look.spill as f32), &v) {
				self.mark_culled();
				return;
			}
		}
		let style = &*n.style.computed;
		let g = snapped.geometry(doc, node);
		if after {
			paint_outline(self, style, &g);
		} else {
			paint_outer_shadows(self, style, &g);
		}
	}

	/// Makes the pushed clips of the current layer equal the chain of `target`
	/// below the layer boundary, and [`Self::view`] their bounds.
	fn sync(&mut self, plan: &Plan, target: u32) {
		self.sync_clips(plan, target, true);
	}

	/// On list reuse the copied commands already performed this transition:
	/// move just the emitter's bookkeeping to the recorded exit chain.
	fn sync_clips(&mut self, plan: &Plan, target: u32, emit: bool) {
		if self.synced == Some(target) {
			return;
		}
		self.synced = Some(target);
		let slack = self.slack();
		let Clips { active, chain, .. } = &mut *self.clips;
		chain.clear();
		let mut at = target;
		while at != self.base && at != NO_CLIP {
			if !self.capture_omit_clips.contains(&at) {
				chain.push(at);
			}
			at = plan.clips[at as usize].parent;
		}
		chain.reverse();
		let common = active[self.start..]
			.iter()
			.zip(&*chain)
			.take_while(|(a, b)| a == b)
			.count();
		let kept = self.start + common;
		self.listing.blocked |= at != self.base || kept < self.listing.clip_min;
		if emit {
			// A basic shape without an owning layer clips inline. When a
			// layer exists, apply the shape there, not to its filter input.
			for &c in &active[kept..] {
				if !plan.clips[c as usize].on_layer {
					self.scene.pop_clip();
				}
			}
			for &c in &chain[common..] {
				let clip = &plan.clips[c as usize];
				if !clip.on_layer {
					match &clip.shape {
						geometry::ResolvedClip::Rounded(rect, radii) => {
							self.scene.push_clip(*rect, *radii);
						},
						geometry::ResolvedClip::Path(path, rule) => {
							self
								.scene
								.push_path_clip(path, *rule, stencil_math::Affine2::IDENTITY);
						},
					}
				}
			}
		}
		active.truncate(kept);
		active.extend_from_slice(&chain[common..]);
		self.view = if self.cull {
			let view = clip_bounds(plan, chain, slack);
			match self.bound {
				// A recording's top level culls at its border box too.
				Some((bound, space, depth)) if depth == self.clips.layers.len() => match view {
					Some((rect, s)) if s == space => Some((rect.intersect(&bound), s)),
					Some(view) => Some(view),
					None => Some((bound, space)),
				},
				_ => view,
			}
		} else {
			None
		};
	}

	/// The margin culling keeps around clip bounds in the current layer
	/// ([`CULL_SLACK`]).
	fn slack(&self) -> f32 {
		CULL_SLACK + CULL_SLACK / self.scale
	}

	/// The layer for stacking context `node`, bounded in its own space by
	/// what it `holds` (or, masked, by its border box).
	fn layer(
		&mut self,
		node: NodeId,
		geo: &super::order::Geo,
		transform: Option<Mat4>,
		holds: Holds<'_>,
		clip: Option<&geometry::ResolvedClip>,
	) -> Compositing {
		let doc = self.doc;
		let n = doc.node(node);
		let style = &*n.style.computed;
		let (w, h) = (n.layout.width, n.layout.height);
		let local = geo.origin;
		let snapped = geo.border;
		if let Some(bounds) = self.capture_viewport
			&& self.capture.and_then(Capture::root).is_some_and(|root| {
				root != node
					&& doc
						.inclusive_ancestors(root)
						.any(|ancestor| ancestor == node)
			}) {
			let inverse = geometry::to_viewport(doc, node).inverse();
			let mut layer =
				gfx::Layer::new(geometry::map_rect(&inverse, &bounds).translate(local[0], local[1]));
			if let Some(transform) = transform {
				layer.transform = transform;
			}
			return Compositing { layer, coverage: None };
		}
		let border = snapped.local().raw();
		let svg = n.tag() == Some(crate::Tag::Svg);
		let masked = super::look::has_mask(style)
			&& !(svg && background::svg_content_mask(style))
			&& background::ring_width(doc, node, Look::of_node(n)).is_none();
		let clip_id = match style.get(Property::ClipPath) {
			crate::css::Value::Url(url) if !svg => stencil_svg::units::parse_href_id(url),
			_ => None,
		};
		let box_ = (masked || clip_id.is_some()).then(|| snapped.geometry(doc, node));
		let filter = convert::has_filters(style, Property::Filter);
		let svg_clip = clip_id.and_then(|id| super::svg::fragment_clip(self, node, id, border));
		let bounded = masked && background::mask_clips_to_box(style);
		let source = if bounded && !filter {
			border
		} else {
			let ink = match holds {
				Holds::Subtree => source_ink(doc, node),
				Holds::Recording(overflow) => {
					own_ink(n).union(&self.fragment_overflow(node, local, overflow))
				},
			};
			// Nothing paints past the box: what it holds ends where the box is
			// drawn, on the texel grid. The unsnapped box is a fraction of a
			// pixel off that, which would pass for spill below and give the
			// mask a raster of the whole box.
			if bounded && ink == gfx::Rect::new(0.0, 0.0, w, h) {
				border
			} else {
				ink.translate(local[0], local[1])
			}
		};
		let mut layer = gfx::Layer::new(source);
		if let Some(m) = transform {
			layer.transform = m;
		}
		layer.opacity = convert::opacity(style);
		layer.slot = doc.anim.value_slots.get(node).map(|s| s.id);
		layer.shape = super::filters::layer_shape(self.doc, node, style, w, h);
		let (allocation, output) = super::svg::fragment_filter(
			self,
			node,
			Property::Filter,
			border,
			source,
			&mut layer.filters,
		);
		// A hidden element or ancestor of an isolated capture paints no
		// backdrop. Descendants still take its filters, opacity and mask.
		if !convert::hidden(style) && !self.outside_capture(node) {
			let backdrop_bounds = layer.shape.as_ref().map_or(border, gfx::ShapeSet::bounds);
			super::svg::fragment_filter(
				self,
				node,
				Property::BackdropFilter,
				border,
				backdrop_bounds,
				&mut layer.backdrop,
			);
		}
		// The composite can apply a full-box gradient after a filter when
		// both share an origin and its output clip is free for the mask.
		let direct = !filter
			|| (allocation == border
				&& output.is_none()
				&& layer.backdrop.is_empty()
				&& clip.is_none()
				&& svg_clip.is_none());
		let mask = box_
			.as_ref()
			.filter(|_| masked && direct)
			.and_then(|g| background::layer_mask(style, g));
		let general = masked && mask.is_none();
		let coverage = (general || svg_clip.is_some()).then(|| {
			let mut bounds = if bounded {
				border
			} else if filter {
				super::filters::filter_bounds(style, w, h, source)
			} else {
				source
			};
			if !bounded && let Some(output) = output {
				bounds = bounds.union(&output);
			}
			Coverage {
				node,
				box_: box_.expect("coverage has box geometry"),
				source: allocation,
				bounds,
				clip: svg_clip,
				mask: general,
			}
		});
		layer.bounds = coverage.as_ref().map_or(allocation, |c| c.bounds);
		// A sensing element reads where its backdrop filter would (or its
		// border box), hidden or not: what lies behind it is still there.
		if self.capture.is_none() {
			layer.sense = crate::sense::request(doc, node, style);
		}
		if !layer.backdrop.is_empty() || layer.sense.is_some() {
			layer.backdrop_shape = Some((border, convert::radii(style, w, h)));
		}
		// `clip-path` clips the whole element: content (also clipped through the
		// clip chain, which hit testing uses) and the filtered backdrop.
		if clip.is_some() {
			layer.backdrop_scope = gfx::BackdropScope::Isolate;
		}
		match clip {
			Some(geometry::ResolvedClip::Rounded(rect, radii)) => {
				if filter {
					layer.output_clip = Some(gfx::LayerOutputClip::Rounded(*rect, *radii));
				} else {
					layer.clip = Some((*rect, *radii));
				}
			},
			Some(geometry::ResolvedClip::Path(path, rule)) => {
				layer.output_clip = Some(gfx::LayerOutputClip::Path(path.clone(), *rule));
			},
			None => {},
		}
		if mask.is_some()
			&& let Some(g) = box_
		{
			if filter {
				// Clip the spill, not the filter's input. Confined effects
				// don't need an extra clip on a straight-edged fragment.
				let confined = layer
					.filters
					.iter()
					.all(|f| f.area().is_some_and(|area| border.contains_rect(&area)));
				if !confined || !g.radii.is_zero() {
					layer.output_clip = Some(gfx::LayerOutputClip::Rounded(g.border, g.radii));
				}
			} else if !g.radii.is_zero() {
				layer.clip = Some((g.border, g.radii));
			}
		}
		layer.mask = mask;
		layer.blend = convert::blend(style);
		Compositing { layer, coverage }
	}

	/// Raster scale and translation for `layer` (rooted at `node`) inside the
	/// current layer. The scale is the current scale times the layer
	/// transform's screen scale, exact once it stops changing and quantized
	/// while it moves (see [`gfx::raster_scale`]); a moving layer asks for one
	/// more build ([`Self::settling`]) so it settles at the exact scale.
	///
	/// The raster translation (see [`grid_offset`]) follows the same rule:
	/// while the layer's screen translation moves, the previous one is kept
	/// (the cached raster stays valid and composites at the exact position);
	/// once it rests, texels are aligned with device pixels again. A box
	/// promising motion ([`super::look::Look::moves`]) that moves by
	/// translation alone at unit scale, its layer drawn straight onto the
	/// root surface (in no other layer, recording or capture), instead moves
	/// snapped: its translation rounded to device pixels (the third value,
	/// CSS px to add) over a raster at whole local px, so its text stays as
	/// sharp as at rest, within half a pixel of its exact position until it
	/// settles there.
	/// `to_screen` is the layer's local → viewport transform (`None` for
	/// effect-only layers, which share the current layer's texel grid).
	fn raster(
		&mut self,
		node: NodeId,
		layer: &gfx::Layer,
		to_screen: Option<Mat4>,
	) -> (f32, Vec2, Option<Vec2>) {
		let Some(to_screen) = to_screen else {
			if self.raster.remove(&node).is_some() {
				*self.raster_revision += 1;
			}
			return (self.scale, self.offset, None);
		};
		let prev = self.raster.get(&node).copied();
		let super::order::Sampling { density: scale, ideal, moving, translation } =
			super::order::Sampling::of(
				self.scale,
				self.device,
				&layer.transform,
				&layer.bounds,
				to_screen,
				prev.as_ref(),
			);
		self.settling |= moving;
		// Only a move: a new density alone takes the exact grid at once.
		let moved = prev.is_some_and(|r| {
			moving
				&& r.device == self.device
				&& r.scale == scale
				&& (r.translation - translation).abs().max_element() > 1e-3
		});
		let snap = if moved {
			self.snap(node, layer, &to_screen, scale)
		} else {
			None
		};
		let offset = match prev {
			// Snapped onto device pixels: texels already are.
			_ if snap.is_some() => Vec2::ZERO,
			// Moving: keep the raster translation; it composites at the exact
			// position.
			Some(r) if moving && r.scale == scale => r.offset,
			Some(r) if r.scale == scale => {
				// At rest: align texels with device pixels (once).
				let exact = grid_offset(&to_screen, scale, self.device);
				let near = |a: f32, b: f32| {
					let d = (a - b).abs();
					d.min(1.0 - d) <= 1e-3
				};
				if near(exact[0], r.offset[0]) && near(exact[1], r.offset[1]) {
					r.offset
				} else {
					exact
				}
			},
			_ => grid_offset(&to_screen, scale, self.device),
		};
		let raster = super::Raster {
			ideal,
			scale,
			offset,
			translation,
			moving,
			device: self.device,
			screen: self.local.is_none().then_some(to_screen),
		};
		if prev != Some(raster) {
			self.raster.insert(node, raster);
			*self.raster_revision += 1;
		}
		(scale, offset, snap)
	}

	/// The CSS px that put moving `layer` of `node` (local → viewport
	/// `to_screen`, raster `scale`) on whole device pixels when it moves
	/// snapped ([`Self::raster`]): its parent is the root surface, so its
	/// transform is `to_screen` and the translation it adds is the one that
	/// shows and that the scene's damage and cache hashes see.
	fn snap(&self, node: NodeId, layer: &gfx::Layer, to_screen: &Mat4, scale: f32) -> Option<Vec2> {
		let top = self.clips.layers.is_empty()
			&& self.local.is_none()
			&& self.bound.is_none()
			&& self.capture.is_none()
			&& self.scale == self.device
			&& self.offset == Vec2::ZERO
			&& scale == self.device;
		if !top
			|| !Look::of_node(self.doc.node(node)).moves()
			|| self.doc.paint.is_fragment(node)
			|| !layer.transform.abs_diff_eq(*to_screen, 1e-4)
		{
			return None;
		}
		let (sx, sy, tx, ty) = gfx::axis_aligned(to_screen)?;
		if sx != 1.0 || sy != 1.0 {
			return None;
		}
		let at = Vec2::new(tx, ty) * self.device;
		Some((at.round() - at) / self.device)
	}

	/// Snaps a horizontal CSS px coordinate of the current layer to its
	/// raster's texel grid (device pixels when composited 1:1).
	pub fn snap_x(&self, v: f32) -> f32 {
		snap_raster(v, self.scale, self.offset.x)
	}

	/// Vertical counterpart of [`Self::snap_x`].
	pub fn snap_y(&self, v: f32) -> f32 {
		snap_raster(v, self.scale, self.offset.y)
	}

	/// Paints one box: outer shadows, backgrounds (or the gradient rim),
	/// inset shadows, borders, painted and inline content, of which
	/// `part`. What of it lies wholly outside `view` (clip bounds in its
	/// space) is culled when the box [`cullable`].
	fn paint_box(
		&mut self,
		node: NodeId,
		geo: super::order::Geo,
		view: Option<gfx::Rect>,
		part: Part,
	) {
		let origin = geo.origin;
		let doc = self.doc;
		let n = doc.node(node);
		let look = Look::of_node(n);
		if look.hidden() {
			return;
		}
		if self.outside_capture(node) {
			// An inline-only capture uses its ancestor's paragraph item,
			// never that ancestor's background, painter or other runs.
			let g = geo.border.geometry(doc, node);
			let axes = look.clip();
			let clipped = axes[0] || axes[1] || n.tag().is_some_and(crate::Tag::is_text_field);
			if clipped {
				let (rect, radii) = if axes[0] || axes[1] {
					g.overflow_clip(axes)
				} else {
					(g.padding_box(), g.padding_radii())
				};
				self.scene.push_clip(rect, radii);
			}
			text::paint_inline(self, node, origin, &g, None);
			if clipped {
				self.scene.pop_clip();
			}
			return;
		}
		let source = self.canvas;
		let propagated = source != doc.root();
		let paints_canvas = node == doc.root() && propagated;
		let svg = n.tag() == Some(crate::Tag::Svg) && !n.children.is_empty();
		// Element extensions painting this style ([`crate::extension`]).
		let extended = look.extensions;
		let painted = n.painted.as_deref();
		let mut has_inline = n.layout.inline.is_some() || !n.layout.anonymous.is_empty();
		let mut affected: Option<bool> = None;
		if !has_inline && crate::extension::affects_subtree(doc, node) {
			affected = Some(true);
			has_inline = crate::extension::anchors_inline(doc, node);
		} else if !has_inline {
			affected = Some(false);
		}
		let content = painted.is_some() || has_inline || svg || extended != 0;
		if !(paints_canvas
			|| look.decorated()
			|| look.outline()
			|| content
			|| n.layout.symbol.is_some())
		{
			// Nothing of its own to paint.
			return;
		}
		let mut cull = self.cull
			&& extended == 0
			&& cullable(doc, node, n)
			&& !affected.unwrap_or_else(|| crate::extension::affects_subtree(doc, node));
		let border =
			gfx::Rect::from_origin_size(origin, gfx::Size::new(n.layout.width, n.layout.height));
		// Painted content's ink, asked only while culling applies: `None`
		// draws anywhere and keeps the box from being culled.
		let ink = match painted {
			Some(p) if cull => {
				let ink = p
					.value
					.try_borrow()
					.ok()
					.and_then(|v| v.ink(super::geometry::PxRect::new(border)))
					.map(super::geometry::PxRect::raw);
				cull = ink.is_some();
				ink
			},
			_ => None,
		};
		let clips = view;
		let view = view.filter(|_| cull);
		// Whether the box's decorations and outline may show.
		let own = view.is_none_or(|v| !outside(&border.outset(look.spill as f32), &v));
		// Whether its painted content may show.
		let draws = painted.is_some() && view.zip(ink).is_none_or(|(v, ink)| !outside(&ink, &v));
		self.listing.culled |=
			(!own && (look.decorated() || look.outline())) || (painted.is_some() && !draws);
		if let Some(v) = view
			&& !own
			&& !draws
			&& !(has_inline && text::may_paint(self, node, origin, v))
		{
			self.mark_culled();
			return;
		}
		let style = &*n.style.computed;
		let g = geo.border.geometry(doc, node);
		if paints_canvas {
			let canvas = BoxGeom {
				border:  gfx::Rect::from_origin_size(gfx::Vec2::ZERO, doc.viewport),
				radii:   gfx::Radii::ZERO,
				widths:  gfx::Insets::ZERO,
				padding: gfx::Insets::ZERO,
				lines:   None,
			};
			background::paint_background(self, source, &doc.node(source).style.computed, &canvas);
		}
		if own && look.decorated() {
			if part == Part::Whole && look.shadows() {
				paint_outer_shadows(self, style, &g);
			}
			paint_inner_decorations(self, node, n, look, style, &g, !(propagated && node == source));
		}
		if let Some(symbol) = n.layout.symbol {
			self.marker_symbol(style, &g, symbol);
		}
		let outline = own && look.outline() && part == Part::Whole;
		if !content {
			if outline {
				paint_outline(self, style, &g);
			}
			return;
		}
		let axes = look.clip();
		let field = n.tag().is_some_and(crate::Tag::is_text_field);
		// Field overlays can change with input state independently of the
		// paragraph's paint; never reuse them as part of a list.
		self.listing.blocked |= field;
		let clipped = axes[0] || axes[1] || field;
		// The box's own clip bounds its content too.
		let mut inner = view;
		if clipped {
			let (r, radii) = if axes[0] || axes[1] {
				g.overflow_clip(axes)
			} else {
				(g.padding_box(), g.padding_radii())
			};
			self.scene.push_clip(r, radii);
			if cull {
				let r = r.outset(self.slack());
				inner = Some(view.map_or(r, |v| v.intersect(&r)));
			}
		}
		if extended != 0 || draws {
			let animate = Cell::new(false);
			let wake = Cell::new(None);
			let list = super::ListPaint::default();
			let mut cx = PaintCx {
				scene: &mut *self.scene,
				node,
				origin,
				content: super::geometry::PxRect::new(g.content_box()),
				geometry: &g,
				style,
				scale: self.scale,
				raster_offset: self.offset,
				now: self.now,
				doc,
				fonts: &mut *self.fonts,
				gpu: self.gpu,
				renderer: &mut *self.renderer,
				masks: &mut *self.masks,
				retained: &mut *self.retained,
				frame: self.frame,
				animate: &animate,
				wake: &wake,
				view: clips,
				list: (self.listing.depth != 0).then_some(&list),
				snap: self.snap,
			};
			if extended != 0 {
				crate::extension::paint(&mut cx, extended);
			}
			if draws {
				if let Some(mut p) = painted.and_then(|p| p.value.try_borrow_mut().ok()) {
					p.paint(&mut cx);
				} else {
					self.listing.blocked = true;
				}
				// The keys this paint did not ask for go.
				self.retained.painted(node, self.frame);
				doc.paint.rasters.painted(node, self.frame);
			}
			self.listing.culled |= list.view.get();
			self.listing.blocked |= list.image.get();
			let wake = wake.get();
			self.wakes.retain(|&(n, _)| n != node);
			if animate.get() || wake.is_some_and(|at| at <= self.now) {
				self.timed.push(node);
				self.animating = true;
			} else if let Some(at) = wake {
				self.wakes.push((node, at));
			}
		}
		// Vibrant ink: the text and icons as one layer reading the glass
		// under them ([`super::vibrancy`]).
		let vibrant = if (svg || has_inline) && look.vibrant() {
			super::vibrancy::of(doc, node, style)
		} else {
			None
		};
		if let Some(vibrancy) = vibrant {
			let mut layer = gfx::Layer::new(self.vibrant_bounds(node, origin, svg));
			if vibrancy.is_black() {
				layer.filters = vec![gfx::Filter::BLACK_INK];
			} else {
				layer.vibrancy = Some(vibrancy);
			}
			// On the texel grid of the layer around it, so glyphs land as
			// they would without it.
			layer.set_raster_grid(self.scale, self.offset);
			self.duotone = Some((vibrancy, super::vibrancy::duotone(&layer)));
			self.scene.push_layer(layer);
		}
		if svg {
			super::svg::paint(self, node, &g);
		}
		if has_inline {
			text::paint_inline(self, node, origin, &g, inner);
		}
		if vibrant.is_some() {
			self.scene.pop_layer();
			self.duotone = None;
		}
		if clipped {
			self.scene.pop_clip();
		}
		if outline {
			paint_outline(self, style, &g);
		}
	}

	/// Where `node`'s text and icons (with its box at `origin`) may draw: its
	/// border box, its paragraphs and, for an `<svg>`, its shapes, grown by
	/// the culling margin for glyph overhang. Bounds its vibrant ink layer.
	fn vibrant_bounds(&self, node: NodeId, origin: Vec2, svg: bool) -> gfx::Rect {
		let n = self.doc.node(node);
		let l = &n.layout;
		let mut r = gfx::Rect::new(0.0, 0.0, l.width, l.height);
		for inline in l.inline.as_deref().into_iter().chain(&l.anonymous) {
			let p = &inline.paragraph;
			let w = p
				.lines
				.iter()
				.map(|line| line.width)
				.fold(p.width, f32::max);
			r = r.union(&gfx::Rect::from_origin_size(inline.origin, gfx::Size::new(w, p.height)));
		}
		if let Some(ink) = text::effect_extent(self.doc, node) {
			r = r.union(&ink);
		}
		if svg
			&& let Some(ink) = super::svg::ink_cached(
				self.doc,
				node,
				self.svg_paths,
				self.texts,
				self.urls,
				self.fonts,
			) {
			r = r.union(&ink);
		}
		r.outset(self.slack()).translate(origin[0], origin[1])
	}

	/// Opens the duotone layer ([`super::vibrancy::duotone`]) for a glyph
	/// run in `font` when vibrant ink is open and the face paints its glyphs
	/// in color (emoji): plain, the ink would keep only their alpha, a
	/// silhouette. Returns whether it opened it; the caller pops it after
	/// the run.
	pub(super) fn open_duotone(&mut self, font: u32) -> bool {
		let Some((_, layer)) = &self.duotone else {
			return false;
		};
		let color = self.fonts.vector_face_has_color(font);
		if color {
			self.scene.push_layer(layer.clone());
		}
		color
	}

	/// Paints box `node` whose opacity folds into its paint
	/// ([`super::order::folds`]): its background color faded by that opacity,
	/// the one primitive its layer would composite.
	fn paint_folded(&mut self, node: NodeId, snapped: geometry::SnappedBox) {
		let doc = self.doc;
		let n = doc.node(node);
		// Outside a subtree capture only inline content paints, which a
		// folded box has none of.
		if Look::of_node(n).hidden() || self.outside_capture(node) {
			return;
		}
		let style = &*n.style.computed;
		let g = snapped.geometry(doc, node);
		background::paint_color(self, style, &g, convert::opacity(style));
	}

	/// Whether a capture is running and `node` is outside its selection.
	pub(super) fn outside_capture(&self, node: NodeId) -> bool {
		self
			.capture
			.is_some_and(|capture| capture.excludes(self.doc, node))
	}

	/// Paints a `disc`/`circle`/`square` list marker symbol in the marker's
	/// `color`.
	fn marker_symbol(
		&mut self,
		style: &ComputedStyle,
		g: &BoxGeom,
		symbol: crate::layout::MarkerSymbol,
	) {
		let rect =
			gfx::Rect::from_origin_size(g.border.origin() + symbol.rect.origin(), symbol.rect.size());
		let color = style.color(Property::Color);
		let round = gfx::Radii::all(symbol.rect.w.min(symbol.rect.h) * 0.5);
		match symbol.shape {
			crate::layout::SymbolShape::Disc => {
				self.scene.fill(rect, round, &gfx::Paint::Solid(color));
			},
			crate::layout::SymbolShape::Square => {
				self
					.scene
					.fill(rect, gfx::Radii::ZERO, &gfx::Paint::Solid(color));
			},
			crate::layout::SymbolShape::Circle => {
				self.scene.border(
					rect,
					round,
					gfx::Insets::splat(1.0),
					[color; 4],
					[gfx::LineStyle::Solid; 4],
				);
			},
		}
	}

	/// Paints what goes over box `node`'s descendants ([`Item::Over`]): its
	/// rim, its overlay scrollbar, then its resizer.
	fn over(&mut self, node: NodeId, snapped: geometry::SnappedBox) {
		let n = self.doc.node(node);
		let look = Look::of_node(n);
		if look.rim() && !look.hidden() && !self.outside_capture(node) {
			let g = snapped.geometry(self.doc, node);
			paint_rim(self, &n.style.computed, &g);
		}
		if super::order::scrollable(n, &look) && super::order::wants_scrollbar(n, &look) {
			self.scrollbar(node, snapped);
		}
		if look.resizer() && !look.hidden() {
			self.resizer(node, snapped);
		}
	}

	/// Paints the resizer grip of box `node`: two short diagonal strokes
	/// across its bottom-right corner, in its text color.
	fn resizer(&mut self, node: NodeId, snapped: geometry::SnappedBox) {
		let doc = self.doc;
		let g = snapped.geometry(doc, node);
		let Some(r) = scrollbar::resizer(doc, node, &g) else {
			return;
		};
		let color = doc
			.node(node)
			.style
			.computed
			.color(Property::Color)
			.fade(0.45);
		let paint = gfx::Paint::Solid(color);
		let side = r.grip.w;
		let corner = Vec2::new(r.grip.right(), r.grip.bottom()) - Vec2::splat(side / 6.0);
		for len in [side * 0.35, side * 0.7] {
			let line = [corner - Vec2::new(len, 0.0), corner - Vec2::new(0.0, len)];
			self.scene.stroke(&line, 1.0, &paint, None, true);
		}
	}

	/// Paints the overlay scrollbar thumbs of a scroll container: fully while
	/// the pointer holds its scrollbar ([`crate::input::InputState::bar`]),
	/// else for a while after its last scroll, fading out.
	fn scrollbar(&mut self, node: NodeId, snapped: geometry::SnappedBox) {
		let doc = self.doc;
		let n = doc.node(node);
		let policy = doc.host.scrollbars;
		let alpha = if doc.input.bar() == Some(node) {
			1.0
		} else {
			let last = n.input.last_scroll;
			if last <= 0.0 {
				return;
			}
			let age = self.now - last;
			let (hold, fade) = (policy.hold_ms, policy.fade_ms);
			let alpha = if age < hold {
				1.0
			} else if age < hold + fade {
				1.0 - ((age - hold) / fade) as f32
			} else {
				return;
			};
			self.timed.scrollbar(node);
			self.animating = true;
			alpha
		};
		let color = match n.style.computed.get(Property::ScrollbarColor) {
			Value::Colors(c) if !c.is_empty() => c[0],
			_ => Rgba::new(0.0, 0.0, 0.0, 0.42),
		}
		.fade(alpha);
		let paint = gfx::Paint::Solid(color);
		let radii = gfx::Radii::all(policy.thumb * 0.5);
		let g = snapped.geometry(doc, node);
		for bar in scrollbar::bars(doc, node, &g).into_iter().flatten() {
			self.scene.fill(bar.thumb, radii, &paint);
		}
	}
}

/// Whether box `node` (`n`) may be culled: not the root (it paints the
/// canvas; painted content may be, by its ink, which the caller asks), `svg`
/// content (its text is measured while painting), a text field (caret,
/// spelling marks) or a list marker.
fn cullable(doc: &Document, node: NodeId, n: &Node) -> bool {
	node != doc.root()
		&& n.layout.symbol.is_none()
		&& n.pseudo != Some(PseudoElement::Marker)
		&& !n
			.tag()
			.is_some_and(|t| t == crate::Tag::Svg || t.is_text_field())
}

/// Vertical extent `[top, bottom]` that box `node` and the items of its run
/// ([`Item::Box`]) may paint over, relative to its border-box top in its
/// coordinate space: its own box with outer shadows and outline, its inline
/// content and `svg` content, and its in-flow descendants, those under its
/// overflow clip bounded by it. Its inline content's bounds hold every line
/// box, and so the selection highlights inside them. Empty when nothing
/// paints, infinite while unbounded; `None` when the run must paint wherever
/// it lies (painted content without ink bounds draws anywhere, the root
/// paints the canvas). Cached per content generation, which every change in
/// the subtree bumps (scrolling included).
pub(super) fn flow_extent(doc: &Document, plan: &Plan, node: NodeId) -> Option<[f32; 2]> {
	let n = doc.node(node);
	let generation = n.paint.generation;
	if let Some((cached, extent)) = n.paint.flow.get()
		&& cached == generation
	{
		return extent;
	}
	let extent = measure_flow(doc, plan, node, n);
	n.paint.flow.set(Some((generation, extent)));
	extent
}

/// Whether box `n`'s own border box grown by its spill, its top at `y`,
/// reaches vertically into `view`: then so does its [`flow_extent`], which
/// holds that span (or is unbounded), and its run is not culled whatever
/// the rest of the extent is.
fn reaches(n: &Node, y: f32, view: &gfx::Rect) -> bool {
	let spill = Look::of_node(n).spill as f32;
	!(y + (n.layout.height + spill) < view.y || view.bottom() < y + -spill)
}

/// Computes [`flow_extent`].
fn measure_flow(doc: &Document, plan: &Plan, node: NodeId, n: &Node) -> Option<[f32; 2]> {
	let look = Look::of_node(n);
	if node == doc.root() || look.extensions != 0 {
		return None;
	}
	let l = &n.layout;
	// Painted content reaches as far as its ink, anywhere without one.
	let ink = match n.painted.as_deref() {
		Some(p) => {
			let border = gfx::Rect::new(0.0, 0.0, l.width, l.height);
			Some(
				p.value
					.try_borrow()
					.ok()
					.and_then(|v| v.ink(super::geometry::PxRect::new(border)))?
					.raw(),
			)
		},
		None => None,
	};
	let mut out = if look.spill == u32::MAX {
		[f32::NEG_INFINITY, f32::INFINITY]
	} else {
		let spill = look.spill as f32;
		[-spill, l.height + spill]
	};
	if let Some(symbol) = l.symbol {
		out = unite(out, [symbol.rect.y, symbol.rect.bottom()]);
	}
	if let Some(ink) = ink {
		out = unite(out, [ink.y, ink.bottom()]);
	}
	// Neither scroll nor the content clip applies to the box's own ink.
	if n.children.is_empty() && l.inline.is_none() && l.anonymous.is_empty() {
		return Some(if out[0].is_nan() || out[1].is_nan() {
			[f32::NEG_INFINITY, f32::INFINITY]
		} else {
			out
		});
	}
	// What paints under the box's own overflow clip: inline and `svg`
	// content and in-flow descendants.
	let scroll = n.painted_scroll(doc.scale)[1];
	let mut content = if l.inline.is_some() || !l.anonymous.is_empty() {
		let [top, bottom] = text::extent(doc, node);
		[top - scroll, bottom - scroll]
	} else {
		[f32::INFINITY, f32::NEG_INFINITY]
	};
	let svg = n.tag() == Some(crate::Tag::Svg);
	if svg && !n.children.is_empty() {
		// Its content's ink (text measured while painting included) is not
		// known here: only its clip bounds it.
		content = [f32::NEG_INFINITY, f32::INFINITY];
	}
	if !svg && !members(doc, plan, node, &n.children, scroll, &mut content) {
		return None;
	}
	let field = n.tag().is_some_and(crate::Tag::is_text_field);
	if look.clip()[1] || field {
		let g = BoxGeom::of(doc, node, Vec2::ZERO, Vec2::ZERO, doc.scale);
		let clip = if look.clip()[1] {
			g.overflow_clip(look.clip()).0
		} else {
			g.padding_box()
		};
		content = [content[0].max(clip.y), content[1].min(clip.bottom())];
	} else if svg && !n.children.is_empty() {
		// Unclipped `svg` content paints wherever its shapes are.
		return None;
	}
	if [out, content].iter().flatten().any(|v| v.is_nan()) {
		return Some([f32::NEG_INFINITY, f32::INFINITY]);
	}
	if content[0] <= content[1] {
		out = unite(out, content);
	}
	Some(out)
}

/// Unites into `content` the [`flow_extent`]s of the boxes among `children`
/// (of box `node`, or of an inline-level descendant the paint order walks
/// through) that paint in `node`'s run, at their layout position less
/// `node`'s vertical `scroll` offset. `false` when one must paint wherever
/// it lies, or is placed against another box than `node`.
fn members(
	doc: &Document,
	plan: &Plan,
	node: NodeId,
	children: &[NodeId],
	scroll: f32,
	content: &mut [f32; 2],
) -> bool {
	for &c in children {
		let cn = doc.node(c);
		if cn.is_text() {
			continue;
		}
		let look = Look::of_node(cn);
		if look.none() {
			continue;
		}
		if !cn.layout.has_box {
			if !members(doc, plan, node, doc.children(c), scroll, content) {
				return false;
			}
			continue;
		}
		// Positioned boxes and stacking contexts paint outside the run.
		if look.positioned() || plan.is_stacking_context(doc, c, &look) {
			continue;
		}
		if crate::layout::layout_parent(doc, c) != Some(node) {
			return false;
		}
		let Some([top, bottom]) = flow_extent(doc, plan, c) else {
			return false;
		};
		let y = cn.layout.y - scroll;
		*content = unite(*content, [y + top, y + bottom]);
	}
	true
}

/// The union of vertical extents `a` and `b` (empty ones have `top > bottom`).
const fn unite(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
	[a[0].min(b[0]), a[1].max(b[1])]
}

/// The basic clip at the head of the new layer's local chain, if any.
fn own_clip(plan: &Plan, node: NodeId, push: usize, outer: u32) -> Option<&geometry::ResolvedClip> {
	let Item::Box { node: root, geo, .. } = *plan.items.get(push + 1)? else {
		return None;
	};
	let inner = plan.geos[geo as usize].clip;
	if root != node || inner == outer {
		return None;
	}
	let clip = plan.clips.get(inner as usize)?;
	(clip.on_layer && clip.parent == outer).then_some(&clip.shape)
}

/// The bounding rect of painted clips in the innermost space, with slack.
fn clip_bounds(plan: &Plan, chain: &[u32], slack: f32) -> Option<(gfx::Rect, u32)> {
	let space = plan.clips[*chain.last()? as usize].space;
	let mut bounds: Option<gfx::Rect> = None;
	for &c in chain {
		let clip = &plan.clips[c as usize];
		if clip.on_layer {
			continue;
		}
		let r = clip.shape.bounds();
		let sound = [r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite()) && r.w >= 0.0 && r.h >= 0.0;
		if clip.space == space && sound {
			bounds = Some(bounds.map_or(r, |b| b.intersect(&r)));
		}
	}
	Some((bounds?.outset(slack), space))
}

/// Snaps a coordinate to the specified raster grid.
pub(super) fn snap_raster(v: f32, scale: f32, offset: f32) -> f32 {
	((v * scale + offset).round() - offset) / scale
}

/// Whether `ink` lies wholly outside `view` (never for NaN edges).
pub(super) fn outside(ink: &gfx::Rect, view: &gfx::Rect) -> bool {
	ink.right() < view.x || view.right() < ink.x || ink.bottom() < view.y || view.bottom() < ink.y
}

/// The part of fragment root `node`'s border-box space a recording of its
/// whole subtree covers: its border box, grown by the ink its subtree paints
/// past it ([`inner_ink`]: overflowing children and generated content, their
/// shadows, outlines and filters, cut where the root's `overflow` clips; not
/// the root's own outer shadows and outline, which the recording around it
/// paints), on the device grid at `scale`. A retained fragment is an
/// optimization: it must show what painting the subtree inline would. The
/// overflow is bounded to a viewport's size past each edge, so ink placed
/// far away (an offscreen menu) never allocates a huge canvas.
fn overflow_window(doc: &Document, node: NodeId, scale: f32, phase: Vec2) -> gfx::Rect {
	let n = doc.node(node);
	let whole = gfx::Rect::new(0.0, 0.0, n.layout.width, n.layout.height);
	let ink = inner_ink(doc, node);
	if phase == Vec2::ZERO && within(&ink, &whole) {
		return whole;
	}
	let reach = doc.viewport.w.max(doc.viewport.h);
	on_grid(ink.intersect(&whole.outset(reach)).union(&whole), scale, phase)
}

/// Whether `r` lies within `outer`.
fn within(r: &gfx::Rect, outer: &gfx::Rect) -> bool {
	r.x >= outer.x && r.y >= outer.y && r.right() <= outer.right() && r.bottom() <= outer.bottom()
}

/// `r` grown out onto whole device pixels at `scale`: a windowed or
/// overflowing fragment's canvas starts on a device pixel, so its window's
/// layer copies its texels 1:1 and its glyphs snap as they would in place.
/// Where a small whole number of CSS px is whole device px (one at integer
/// scales, four at 1.25), it grows onto that grid, whole CSS px as well, as
/// what the canvas records snaps in it. Where none is, or rounding makes one
/// only almost whole (1.35, 1.34375, a transformed layer's 1.2502), it
/// rounds in device space instead, so the edges land on device pixels at any
/// density. An edge already on the grid (to float error) stays put, so
/// growing a window that `on_grid` made never creeps it outward.
fn on_grid(r: gfx::Rect, scale: f32, phase: Vec2) -> gfx::Rect {
	const SLACK: f32 = 1e-3;
	let r = r + phase;
	let on = |v: f32| {
		let px = v * scale;
		(px - px.round()).abs() < SLACK
	};
	let edges = |out: &dyn Fn(f32) -> f32, up: &dyn Fn(f32) -> f32| {
		let (x, y) = (out(r.x), out(r.y));
		gfx::Rect::new(x, y, up(r.right()) - x, up(r.bottom()) - y)
	};
	let css = (1..=8u8)
		.map(f32::from)
		.find(|&k| on(k))
		.map(|step| edges(&|v| (v / step).floor() * step, &|v| (v / step).ceil() * step));
	let grid = css
		.filter(|g| [g.x, g.y, g.right(), g.bottom()].into_iter().all(on))
		.unwrap_or_else(|| {
			edges(&|v| (v * scale + SLACK).floor() / scale, &|v| (v * scale - SLACK).ceil() / scale)
		});
	grid - phase
}

/// Paints box decorations of `node` (styled `style`) over `g`: outer
/// shadows, background (or the analytic mask rim), inset shadows and borders.
/// `background` is false for the body when its background was propagated to
/// the canvas.
pub fn paint_decorations(
	e: &mut Emitter<'_>,
	node: NodeId,
	style: &ComputedStyle,
	g: &BoxGeom,
	background: bool,
) {
	let n = e.doc.node(node);
	let look = Look::of_node(n);
	if look.shadows() {
		paint_outer_shadows(e, style, g);
	}
	paint_inner_decorations(e, node, n, look, style, g, background);
}

/// Paints the outer box shadows of `style` around `g`.
fn paint_outer_shadows(e: &mut Emitter<'_>, style: &ComputedStyle, g: &BoxGeom) {
	for s in convert::shadows(style).iter().rev().filter(|s| !s.inset) {
		let s = convert::shadow(style, s);
		if s.color.a() > 0.0 {
			e.scene.shadow(g.border, g.radii, &s);
		}
	}
}

/// Paints the decorations of `style` over `g` inside its border box:
/// background (unless `background` is false, see [`paint_decorations`]),
/// inset shadows and borders. A layer shape whose band lies outside its
/// contour ([`gfx::ShapeSet::outset`]) paints the background over the
/// shape's whole extent, past the border box, so the band shows there.
fn paint_inner_decorations(
	e: &mut Emitter<'_>,
	node: NodeId,
	n: &Node,
	look: Look,
	style: &ComputedStyle,
	g: &BoxGeom,
	background: bool,
) {
	if background && look.background() {
		if look.gradient_ring()
			&& let Some(width) = background::ring_width(e.doc, node, look)
		{
			background::paint_gradient_ring(e, node, style, g, width);
			return;
		}
		let bled = if look.shape.is_some() {
			let l = &n.layout;
			super::filters::layer_shape(e.doc, node, style, l.width, l.height)
				.filter(|shape| shape.outset() > 0.0)
				.map(|shape| BoxGeom {
					border: g.border.union(&(shape.bounds() + g.border.origin())),
					radii: gfx::Radii::ZERO,
					..*g
				})
		} else {
			None
		};
		background::paint_background(e, node, style, bled.as_ref().unwrap_or(g));
	}
	if look.shadows() {
		let shadows = convert::shadows(style);
		if shadows.iter().any(|s| s.inset) {
			let pb = g.padding_box();
			let pr = g.padding_radii();
			for s in shadows.iter().rev().filter(|s| s.inset) {
				let s = convert::shadow(style, s);
				if s.color.a() > 0.0 {
					e.scene.shadow(pb, pr, &s);
				}
			}
		}
	}
	if look.border() {
		paint_border(e, style, g);
	}
}

/// Paints the border of `g` (non-`none` sides with width).
fn paint_border(e: &mut Emitter<'_>, style: &ComputedStyle, g: &BoxGeom) {
	const SIDES: [(Property, Property); 4] = [
		(Property::BorderTopStyle, Property::BorderTopColor),
		(Property::BorderRightStyle, Property::BorderRightColor),
		(Property::BorderBottomStyle, Property::BorderBottomColor),
		(Property::BorderLeftStyle, Property::BorderLeftColor),
	];
	let mut widths = g.widths;
	if widths == gfx::Insets::ZERO {
		return;
	}
	let mut colors = [Rgba::TRANSPARENT; 4];
	let mut styles = [gfx::LineStyle::Solid; 4];
	let mut any = false;
	for (i, &(sp, cp)) in SIDES.iter().enumerate() {
		let w = match i {
			0 => &mut widths.top,
			1 => &mut widths.right,
			2 => &mut widths.bottom,
			_ => &mut widths.left,
		};
		if *w <= 0.0 {
			continue;
		}
		let kw = style.keyword(sp);
		if matches!(kw, Some(Keyword::None | Keyword::Hidden) | None) {
			*w = 0.0;
			continue;
		}
		let color = style.color(cp);
		colors[i] = color;
		styles[i] = line_style(kw);
		any |= color.a() > 0.0;
	}
	if any {
		e.scene.border(g.border, g.radii, widths, colors, styles);
	}
}

/// The stroke pattern of a `border-style` / `outline-style` keyword; styles
/// without a pattern of their own (`double`, `groove`, ...) paint solid.
const fn line_style(k: Option<Keyword>) -> gfx::LineStyle {
	match k {
		Some(Keyword::Dashed) => gfx::LineStyle::Dashed,
		Some(Keyword::Dotted) => gfx::LineStyle::Dotted,
		_ => gfx::LineStyle::Solid,
	}
}

/// Paints the `-stencil-rim` of `style` in the band just inside `g`'s border
/// edge (see [`convert`]'s module docs): the image laid out over the border
/// box, the band's inner edge the border edge inset by the rim width.
fn paint_rim(e: &mut Emitter<'_>, style: &ComputedStyle, g: &BoxGeom) {
	let Some(image) = convert::rim_image(style) else {
		return;
	};
	let width = convert::rim_width(style, e.scale);
	if width <= 0.0 || g.border.w <= 0.0 || g.border.h <= 0.0 {
		return;
	}
	let Some(paint) = background::gradient_paint(image, g.border.w, g.border.h, style) else {
		return;
	};
	e.scene.ring(g.border, g.radii, width, &paint);
}

/// The outline's outer edge distance from the border box (`outline-offset`
/// plus `outline-width`) and its width and color; `None` when no outline
/// paints (`outline-width` computes to 0 for `none` / `hidden`).
pub(super) fn outline(style: &ComputedStyle) -> Option<(f32, f32, Rgba)> {
	let width = style.px(Property::OutlineWidth, 0.0);
	let color = style.color(Property::OutlineColor);
	let visible = !matches!(
		style.keyword(Property::OutlineStyle),
		Some(Keyword::None | Keyword::Hidden) | None
	);
	(visible && width > 0.0 && color.a() > 0.0)
		.then(|| (style.px(Property::OutlineOffset, 0.0) + width, width, color))
}

/// Paints the outline of `g` (CSS UI 4 §5.4): an `outline-width` rim whose
/// outer edge lies `outline-offset + outline-width` outside the border box
/// (inside for negative offsets), following the border radii like Chrome.
/// Painted after the box's content, outside its own overflow clip.
fn paint_outline(e: &mut Emitter<'_>, style: &ComputedStyle, g: &BoxGeom) {
	let Some((outset, width, color)) = outline(style) else {
		return;
	};
	let rect = g.border.outset(outset);
	if rect.w <= 0.0 || rect.h <= 0.0 {
		return;
	}
	// Superellipse corners move by the outset times their apex scale, so the
	// outline keeps its distance around the curve (`gfx::Radii::spread`).
	let grow_by = outset * g.radii.apex_scale();
	let grow = |r: gfx::Vec2| {
		if r.x > 0.0 && r.y > 0.0 {
			(r + grow_by).max(gfx::Vec2::ZERO)
		} else {
			gfx::Vec2::ZERO
		}
	};
	let radii = gfx::Radii {
		tl: grow(g.radii.tl),
		tr: grow(g.radii.tr),
		br: grow(g.radii.br),
		bl: grow(g.radii.bl),
		..g.radii
	}
	.clamped(&rect);
	let line = line_style(style.keyword(Property::OutlineStyle));
	e.scene
		.border(rect, radii, gfx::Insets::splat(width), [color; 4], [line; 4]);
}

/// Paint extent of `node`'s subtree after its filters, in border-box space.
pub fn ink(doc: &Document, node: NodeId) -> gfx::Rect {
	let n = doc.node(node);
	let bounds = source_ink(doc, node);
	if !Look::of_node(n).filter() {
		return bounds;
	}
	super::svg::fragment_filter_bounds(doc, node, bounds).unwrap_or_else(|| {
		super::filters::filter_bounds(&n.style.computed, n.layout.width, n.layout.height, bounds)
	})
}

/// Source raster extent before this node's filters, in border-box space.
/// Child filter output is included; the renderer grows this node's output
/// during filter planning. Cached per content generation, which every change
/// in the subtree bumps (scrolling included) and composite-only changes of
/// the node keep; recomputed while changes wait for a build to bump it and
/// where a reaching element extension affects it (its ink moves with time).
fn source_ink(doc: &Document, node: NodeId) -> gfx::Rect {
	let n = doc.node(node);
	let generation = n.paint.generation;
	let current = doc.paint.flagged.is_empty() && !crate::extension::affects_subtree(doc, node);
	if current
		&& let Some((cached, ink)) = n.paint.ink.get()
		&& cached == generation
	{
		return ink;
	}
	let ink = measure_ink(doc, node, n);
	if current {
		n.paint.ink.set(Some((generation, ink)));
	}
	ink
}

/// Computes [`source_ink`].
fn measure_ink(doc: &Document, node: NodeId, n: &Node) -> gfx::Rect {
	content_ink(doc, node, n, decorated_extent(n))
}

/// What box `n`'s box shadows and outline reach, in its border-box space.
fn decorated_extent(n: &Node) -> gfx::Rect {
	let l = &n.layout;
	let look = Look::of_node(n);
	let style = &*n.style.computed;
	let mut r = if look.shadows() {
		convert::shadow_extent(style, l.width, l.height)
	} else {
		gfx::Rect::new(0.0, 0.0, l.width, l.height)
	};
	if look.outline()
		&& let Some((outset, ..)) = outline(style).filter(|(outset, ..)| *outset > 0.0)
	{
		r = r.union(&gfx::Rect::new(0.0, 0.0, l.width, l.height).outset(outset));
	}
	r
}

/// What box `n` paints of its own in and around its border box, in
/// border-box space: the box, its outer shadows and outline and its layer
/// shape. With [`overflow_window`] it bounds the layer around a fragment
/// root's recording ([`Holds::Recording`]).
fn own_ink(n: &Node) -> gfx::Rect {
	let l = &n.layout;
	let own = decorated_extent(n).union(&gfx::Rect::new(0.0, 0.0, l.width, l.height));
	super::filters::source_bounds(n, l.width, l.height).map_or(own, |shape| own.union(&shape))
}

/// Paint extent of `node`'s subtree in its border-box space, without what
/// the node paints outside its border box itself (outer shadows, outline):
/// what a fragment recording of it holds. Not cached.
pub fn inner_ink(doc: &Document, node: NodeId) -> gfx::Rect {
	let n = doc.node(node);
	let border = gfx::Rect::new(0.0, 0.0, n.layout.width, n.layout.height);
	content_ink(doc, node, n, border)
}

/// `r` grown by what `node` paints inside and through its content: element
/// extensions, filter shapes, text, SVG and the children's ink.
fn content_ink(doc: &Document, node: NodeId, n: &Node, mut r: gfx::Rect) -> gfx::Rect {
	let style = &*n.style.computed;
	let l = &n.layout;
	let look = Look::of_node(n);
	let extended = look.extensions;
	if extended != 0 {
		let content = BoxGeom::of(doc, node, Vec2::ZERO, Vec2::ZERO, doc.scale).content_box();
		if let Some(ink) = crate::extension::ink(doc, node, style, content, extended) {
			r = r.union(&ink);
		}
	}
	if let Some(shape) = super::filters::source_bounds(n, l.width, l.height) {
		r = r.union(&shape);
	}
	for inline in l.inline.as_deref().into_iter().chain(&l.anonymous) {
		r = r.union(&inline.paint_bounds());
	}
	let axes = look.clip();
	if (l.inline.is_some() || !l.anonymous.is_empty())
		&& let Some(mut ink) = text::effect_extent(doc, node)
	{
		let field = n.tag().is_some_and(crate::Tag::is_text_field);
		if axes[0] || axes[1] || field {
			let g = BoxGeom::of(doc, node, Vec2::ZERO, Vec2::ZERO, doc.scale);
			let clip = if axes[0] || axes[1] {
				g.overflow_clip(axes).0
			} else {
				g.padding_box()
			};
			ink = ink.intersect(&clip);
		}
		r = r.union(&ink);
	}
	if axes[0] && axes[1] {
		return crate::extension::ink_reach(doc, node, r);
	}
	if n.tag() == Some(crate::Tag::Svg) {
		let r = super::svg::ink(doc, node).map_or(r, |content| r.union(&content));
		return crate::extension::ink_reach(doc, node, r);
	}
	if n.children.is_empty() {
		// A leaf box grows no ink from children.
		return crate::extension::ink_reach(doc, node, r);
	}
	// Children with a box paint directly and are visited in place; a
	// `display: contents` child (rare) defers its own children onto the
	// stack, so the common case copies and reverses no child list.
	let mut stack: smallvec::SmallVec<[NodeId; 16]> = smallvec::SmallVec::new();
	let children = &n.children[..];
	let mut i = 0;
	loop {
		let c = if i < children.len() {
			let c = children[i];
			i += 1;
			c
		} else {
			match stack.pop() {
				Some(c) => c,
				None => break,
			}
		};
		let cn = doc.node(c);
		if cn.is_text() || Look::of_node(cn).none() {
			continue;
		}
		if !cn.layout.has_box {
			stack.extend(cn.children.iter().copied());
			continue;
		}
		let (placer, m) = geometry::to_parent(doc, c);
		// A box an ancestor places (absolutely positioned, its containing
		// block above `node`) lays out in that ancestor's space: map it
		// into this node's, or its ink lands offset by the way between.
		let m = match placer.filter(|&p| p != node) {
			Some(p) => {
				let here = geometry::to_viewport(doc, node);
				if here.determinant().abs() > f32::EPSILON {
					here.inverse() * geometry::to_viewport(doc, p) * m
				} else {
					m
				}
			},
			None => m,
		};
		let child = if doc.anim.value_slots.forces_space(c) {
			slot_envelope(doc, c, &cn.style.computed, &m)
		} else {
			geometry::map_rect(&m, &ink(doc, c))
		};
		r = r.union(&child);
	}
	crate::extension::ink_reach(doc, node, r)
}

/// Where `c`, whose transform a value slot animates ([`crate::anim::slots`]),
/// may draw in its parent while it turns or shrinks about its origin: the
/// disc around the current image of its transform origin that reaches the
/// farthest corner of its ink. `to_parent` is its current local → parent
/// transform. Ticks of the slot then stay inside what the parent measured.
fn slot_envelope(doc: &Document, c: NodeId, style: &ComputedStyle, to_parent: &Mat4) -> gfx::Rect {
	let n = doc.node(c);
	let o = geometry::box_transform_origin(n, style);
	let centre = to_parent.transform_point3(o.extend(0.0)).truncate();
	let extent = ink(doc, c);
	let radius = extent
		.corners()
		.into_iter()
		.map(|c| c.distance(o))
		.fold(0.0, f32::max);
	gfx::Rect::from_center_size(centre, gfx::Size::new(2.0 * radius, 2.0 * radius))
}

/// What `node`'s transform slot may draw within without a full emit: the
/// source ink of the nearest ancestor with a box, which measures it (the
/// ancestors above it hold what it holds). Where an ancestor's window does
/// not cover the entire view, also stay inside the slot's measured envelope
/// so the moving ink cannot require a larger window.
pub fn slot_allowance(doc: &Document, node: NodeId) -> Option<gfx::Rect> {
	let mut ancestors = doc.ancestors(node);
	let parent = ancestors.find(|&a| doc.node(a).layout.has_box)?;
	let mut allowance = source_ink(doc, parent);
	let fragments = doc.paint.fragments.borrow();
	let clipped = std::iter::once(parent).chain(ancestors).any(|ancestor| {
		fragments.get(&ancestor).is_some_and(|state| {
			state.windowed
				&& state
					.window
					.zip(state.seen)
					.is_some_and(|(window, seen)| !within(&seen, &window))
		})
	});
	if clipped {
		let (layout_parent, transform) = geometry::to_parent(doc, node);
		if layout_parent != Some(parent) {
			return None;
		}
		let style = &doc.node(node).style.computed;
		allowance = allowance.intersect(&slot_envelope(doc, node, style, &transform));
	}
	Some(allowance)
}

/// Whether `node`'s ink, as its transform is now, lies within its slot's
/// allowance ([`slot_allowance`], taken at the last full emit). Only what
/// shows counts: a parent clipping it on both axes (its containing block,
/// see [`parent_clip`]) hides the rest, whose ink nothing measured, so a
/// comet sliding out of its track stays contained.
pub fn slot_contained(doc: &Document, node: NodeId) -> bool {
	let Some(allowance) = doc.anim.value_slots.get(node).and_then(|s| s.allowance) else {
		return false;
	};
	let (placer, m) = geometry::to_parent(doc, node);
	let mut shown = geometry::map_rect(&m, &ink(doc, node));
	if let Some(clip) = placer.and_then(|p| parent_clip(doc, node, p)) {
		shown = shown.intersect(&clip);
		if shown.is_empty() {
			return true;
		}
	}
	within(&shown, &allowance)
}

/// The overflow clip of `parent`, the nearest box above `node` and the box
/// that places it, when it clips on both axes: the padding box in its
/// border-box space, which its measured ink holds ([`content_ink`] counts no
/// child of such a box), and all of `node` that shows. `None` when `node`
/// can escape the clip: fixed, anchored to or itself a top layer.
fn parent_clip(doc: &Document, node: NodeId, parent: NodeId) -> Option<gfx::Rect> {
	let p = doc.node(parent);
	if !Look::of_node(p).clips_both()
		|| doc.ancestors(node).find(|&a| doc.node(a).layout.has_box) != Some(parent)
		|| doc.layer_root(node)
		|| doc.has_layer_anchor(node)
		|| doc
			.node(node)
			.style
			.computed
			.is(Property::Position, Keyword::Fixed)
	{
		return None;
	}
	let g = BoxGeom::of(doc, parent, Vec2::ZERO, Vec2::ZERO, doc.scale);
	Some(g.overflow_clip([true, true]).0)
}

/// Snaps a CSS px coordinate to the device pixel grid.
pub fn snap(v: f32, scale: f32) -> f32 {
	(v * scale).round() / scale
}

/// Texel-grid offset for a layer composited through `to_screen` (local →
/// viewport CSS px) at raster `scale`: the fractional device px of its
/// screen translation when the layer is axis-aligned and resampled 1:1, so
/// its texels land on device pixels; zero otherwise.
fn grid_offset(to_screen: &Mat4, scale: f32, device: f32) -> Vec2 {
	let Some((sx, sy, tx, ty)) = gfx::axis_aligned(to_screen) else {
		return Vec2::ZERO;
	};
	let one = |k: f32| (k * device / scale - 1.0).abs() < 1e-3;
	if !one(sx) || !one(sy) {
		return Vec2::ZERO;
	}
	(Vec2::new(tx, ty) * device).rem_euclid(Vec2::splat(1.0))
}

#[cfg(test)]
mod tests {
	use stencil_color::{Rgba, Rgba8};
	use stencil_math::Vec2;

	use crate::{
		Document, InlineStyle, InputEvent, Modifiers, NodeId, Pointer, PointerButton, Retention, Tag,
		css::{Length, Property as P},
		gfx,
		input::{Selection, TextPos},
	};

	/// Whatever the density, `on_grid` grows a rect out onto whole device
	/// pixels: every scale a Wayland compositor can hand out (n/120), the
	/// n/32 steps `XWayland` and X11 use, and the arbitrary densities of
	/// transformed layers, including ones a hair off a "nice" scale (1.2502,
	/// where 4 CSS px is almost 5 device px). A canvas off the device grid is
	/// composited shifted and soft (stencil-hq/tern-sdk#481). Applied to its
	/// own result it changes nothing, so a regrown window never creeps.
	#[test]
	fn on_grid_lands_on_device_pixels_at_any_density() {
		let scales = (120..=360u16)
			.map(|n| f32::from(n) / 120.0)
			.chain((32..=96u16).map(|n| f32::from(n) / 32.0))
			.chain([1.2502, 1.0003, 0.731, 1.9999, 2.6667, 2.9731]);
		let rects = [
			gfx::Rect::new(-11.5, -11.5, 623.0, 403.0),
			gfx::Rect::new(0.3, 17.75, 98.16, 26.937),
			gfx::Rect::new(1127.04, 89.53, 30.151, 17.75),
			gfx::Rect::new(1001.0, 1001.0, 40.0, 20.0),
		];
		let phases = [Vec2::ZERO, Vec2::new(0.25, 0.6), Vec2::new(13.0, 7.4)];
		for scale in scales {
			// Within float error of an edge counts as covering it.
			let eps = 2e-3 / scale;
			for r in rects {
				for phase in phases {
					let g = super::on_grid(r, scale, phase);
					assert!(
						g.x <= r.x + eps
							&& g.y <= r.y + eps
							&& g.right() >= r.right() - eps
							&& g.bottom() >= r.bottom() - eps,
						"at {scale}x, {g:?} does not cover {r:?}"
					);
					for edge in [g.x + phase.x, g.y + phase.y, g.right() + phase.x, g.bottom() + phase.y]
					{
						let px = edge * scale;
						assert!(
							(px - px.round()).abs() < 1e-2,
							"at {scale}x (phase {phase:?}), edge {edge} is {px} device px"
						);
					}
					let again = super::on_grid(g, scale, phase);
					for (a, b) in [
						(again.x, g.x),
						(again.y, g.y),
						(again.right(), g.right()),
						(again.bottom(), g.bottom()),
					] {
						assert!(
							((a - b) * scale).abs() < 1e-2,
							"at {scale}x (phase {phase:?}), regrowing {g:?} moved it to {again:?}"
						);
					}
				}
			}
		}
	}

	/// A box its grandparent places (absolutely positioned in it, out over
	/// its top edge, from inside a row) counts where it draws: the row's ink
	/// and the grandparent's reach up to it, so a layer sized by that ink
	/// never cuts it off.
	#[test]
	fn a_box_placed_by_an_ancestor_counts_in_ink_where_it_draws() {
		let mut doc = Document::new();
		let _ = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.col{position:absolute;left:0;top:100px;width:300px;padding:11px 14px}
			.col{display:flex;flex-direction:column}
			.row{display:flex}.ed{flex:1;height:20px}
			.bud{position:absolute;left:14px;bottom:100%;width:40px;height:22px}",
		);
		let body = doc.body();
		let col = doc.create(Tag::Div);
		doc.add_class(col, "col");
		doc.append(body, col);
		let row = doc.create(Tag::Div);
		doc.add_class(row, "row");
		doc.append(col, row);
		let bud = doc.create(Tag::Div);
		doc.add_class(bud, "bud");
		doc.append(row, bud);
		let ed = doc.create(Tag::Div);
		doc.add_class(ed, "ed");
		doc.append(row, ed);
		doc.update(0.0);
		assert_eq!(super::ink(&doc, row).y, -33.0, "the row's ink reaches the bud over the column");
		assert_eq!(super::inner_ink(&doc, col).y, -22.0, "the column's ink reaches the bud");
	}

	/// `contain: paint` clips descendants like `overflow: clip`: a child
	/// overflowing it neither widens its recording window nor takes hits
	/// past its padding box.
	#[test]
	fn paint_containment_clips_overflowing_children() {
		let mut doc = Document::new();
		let _ = doc.add_sheet(
			"t.css",
			"body{margin:0}.c{position:absolute;left:0;top:0;width:100px;height:100px}
			.p{contain:paint}.big{width:300px;height:300px}",
		);
		let body = doc.body();
		let c = doc.create(Tag::Div);
		doc.add_class(c, "c");
		doc.append(body, c);
		let big = doc.create(Tag::Div);
		doc.add_class(big, "big");
		doc.append(c, big);
		doc.update(0.0);
		assert_eq!(super::super::hit::hit_test(&doc, 200.0, 50.0), Some(big), "visible overflow");
		assert!(super::overflow_window(&doc, c, 1.0, gfx::Vec2::ZERO).w > 100.0);
		doc.add_class(c, "p");
		doc.update(0.0);
		assert_ne!(super::super::hit::hit_test(&doc, 200.0, 50.0), Some(big), "clipped");
		assert_eq!(super::super::hit::hit_test(&doc, 50.0, 50.0), Some(big));
		assert_eq!(
			super::overflow_window(&doc, c, 1.0, gfx::Vec2::ZERO),
			gfx::Rect::new(0.0, 0.0, 100.0, 100.0)
		);
	}

	#[test]
	fn selecting_text_does_not_reemit_lists_elsewhere() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let body = doc.body();
		let lead = doc.create(Tag::Div);
		let pane = doc.create(Tag::Div);
		let live = doc.create(Tag::Div);
		let stable = doc.create(Tag::Div);
		assert!(
			doc.add_sheet("selection-lists.css", "body{margin:0;font:14px/20px sans-serif}")
				.is_empty()
		);
		doc.set_viewport(200.0, 200.0, 1.0);
		doc.append(body, lead);
		doc.append_text(lead, "select this");
		doc.append(body, pane);
		doc.set_retention(pane, Retention::FRAGMENT);
		doc.append(pane, live);
		doc.append_text(live, "stream");
		doc.append(pane, stable);
		for word in ["a", "b", "c"] {
			let row = doc.create(Tag::Div);
			doc.append_text(row, word);
			doc.append(stable, row);
		}
		doc.update(0.0);
		doc.scene(&gpu, &mut renderer);
		assert_eq!(doc.take_paint_counts().chunks_recorded, 1);

		let pointer = Pointer::MOUSE;
		let (x, y, button, mods) = (10.0, 10.0, PointerButton::Primary, Modifiers::default());
		doc.handle_input(InputEvent::PointerDown { x, y, button, clicks: 2, pointer, mods });
		doc.handle_input(InputEvent::PointerUp { x, y, button, pointer, mods });
		assert_eq!(crate::input::selection_text(&doc), "select");
		doc.set_text(live, "streaming");
		doc.update(16.0);
		doc.scene(&gpu, &mut renderer);
		let counts = doc.take_paint_counts();
		assert_eq!((counts.recorded, counts.chunks_recorded, counts.chunks_reused), (1, 0, 1));
	}

	/// A bordered scroll pane of long rows under a sticky header: rows with
	/// blurred shadows, outlines, decorated inline spans, glyphs overflowing
	/// their line box, an opacity layer and a rotated one. Below it a
	/// scroller holding one long paragraph of its own.
	const SCROLL_CSS: &str = "body{margin:0;font:14px/18px sans-serif;color:#222;background:#fff}
		.pane{position:absolute;left:20px;top:24px;width:280px;height:170px;overflow:auto;
			scrollbar-width:none;background:#f3f3f3;border:2px solid #999}
		.prose{position:absolute;left:20px;top:214px;width:300px;height:120px;overflow:auto;
			scrollbar-width:none;background:#eef}
		.head{position:sticky;top:0;height:18px;background:#cde;box-shadow:0 2px 6px #0006}
		.row{height:18px;white-space:nowrap}
		.glow{box-shadow:0 0 10px 4px #e22a}
		.ring{outline:2px solid #22e;outline-offset:5px}
		.mark{background:#fe8;padding:3px;box-shadow:0 0 0 6px #2c28}
		.big{font-size:44px;line-height:6px}
		.fade{opacity:.6}
		.turn{transform:rotate(2deg)}";

	/// Builds the [`SCROLL_CSS`] page into `doc`; returns the pane and the
	/// prose scroller.
	fn scroll_page(doc: &mut Document) -> [NodeId; 2] {
		let errors = doc.add_sheet("t.css", SCROLL_CSS);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(360.0, 360.0, 2.0);
		let body = doc.body();
		let pane = doc.create(Tag::Div);
		doc.add_class(pane, "pane");
		doc.append(body, pane);
		let head = doc.create(Tag::Div);
		doc.add_class(head, "head");
		doc.append_text(head, "header");
		doc.append(pane, head);
		let classes = [(7, "glow"), (11, "ring"), (13, "big"), (17, "fade"), (19, "turn")];
		for i in 0..80 {
			let row = doc.create(Tag::Div);
			doc.add_class(row, "row");
			for (every, class) in classes {
				if i % every == 3 {
					doc.add_class(row, class);
				}
			}
			doc.append(pane, row);
			doc.append_text(row, &format!("row {i}: "));
			if i % 5 == 0 {
				let mark = doc.create(Tag::Span);
				doc.add_class(mark, "mark");
				doc.append_text(mark, "marked");
				doc.append(row, mark);
			}
			doc.append_text(row, " fn item(x: u32) -> Option<String> { None } // past the right edge");
		}
		let prose = doc.create(Tag::Div);
		doc.add_class(prose, "prose");
		doc.append(body, prose);
		for i in 0..40 {
			doc.append_text(prose, &format!("Sentence {i} of a paragraph that wraps over lines. "));
			if i % 9 == 4 {
				let mark = doc.create(Tag::Span);
				doc.add_class(mark, "mark");
				doc.append_text(mark, "a marked phrase");
				doc.append(prose, mark);
			}
		}
		[pane, prose]
	}

	/// Renders the scene `doc` built last.
	fn render(doc: &mut Document, gpu: &gfx::Gpu, renderer: &mut gfx::Renderer) -> gfx::Image {
		let crate::gfx::Size { w, h } = doc.viewport;
		let scale = doc.scale;
		let (scene, glyphs) = doc.last_frame();
		let (w, h) = ((w * scale) as u32, (h * scale) as u32);
		renderer.render_to_image(gpu, scene, glyphs, w, h, scale, Rgba::WHITE)
	}

	/// Glyph runs in the scene `doc` built last.
	fn runs(doc: &Document) -> usize {
		format!("{:?}", doc.paint.scene).matches("Glyphs {").count()
	}

	/// Asserts `a` and `b` hold the same pixels.
	fn same(a: &gfx::Image, b: &gfx::Image, what: &str) {
		assert_eq!((a.width, a.height), (b.width, b.height), "{what}");
		let differ = |(p, q): &(&Rgba8, &Rgba8)| p != q;
		let count = a.pixels.iter().zip(&b.pixels).filter(differ).count();
		if let Some(i) = a.pixels.iter().zip(&b.pixels).position(|pq| differ(&pq)) {
			let (x, y) = (i as u32 % a.width, i as u32 / a.width);
			panic!("{what}: {count} pixels differ, the first at device ({x}, {y})");
		}
	}

	/// Builds `css` and `page` into a 240×160 document at scroll `top` of
	/// the node `page` returns, after `then`, and paints it.
	fn scrolled_page(
		gpu: &gfx::Gpu,
		css: &str,
		page: &dyn Fn(&mut Document) -> NodeId,
		top: f32,
		then: &dyn Fn(&mut Document),
	) -> (Document, NodeId) {
		let mut doc = Document::new();
		let errors = doc.add_sheet("t.css", css);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(240.0, 160.0, 1.0);
		let list = page(&mut doc);
		doc.update(0.0);
		then(&mut doc);
		doc.set_scroll(list, 0.0, top);
		doc.update(1.0);
		let mut renderer = gfx::Renderer::new(gpu);
		doc.scene(gpu, &mut renderer);
		(doc, list)
	}

	/// Asserts `doc` (painted with `renderer`) and `fresh` render and hit
	/// test alike.
	fn same_as_fresh(
		gpu: &gfx::Gpu,
		doc: &mut Document,
		renderer: &mut gfx::Renderer,
		fresh: &mut Document,
		what: &str,
	) {
		let mut fresh_renderer = gfx::Renderer::new(gpu);
		fresh.scene(gpu, &mut fresh_renderer);
		same(&render(doc, gpu, renderer), &render(fresh, gpu, &mut fresh_renderer), what);
		for y in (2..160).step_by(9) {
			for x in (2..240).step_by(11) {
				let (x, y) = (x as f32, y as f32);
				assert_eq!(doc.hit_test(x, y), fresh.hit_test(x, y), "{what}: hit at ({x}, {y})");
			}
		}
	}

	/// The first `n` rows of a `.list` in the body, each 20px tall.
	fn rows_page(doc: &mut Document, n: usize) -> (NodeId, Vec<NodeId>) {
		let list = doc.create(Tag::Div);
		doc.add_class(list, "list");
		doc.append(doc.body(), list);
		let rows = (0..n)
			.map(|i| {
				let row = doc.create(Tag::Div);
				doc.add_class(row, "row");
				doc.append_text(row, &format!("row {i}"));
				doc.append(list, row);
				row
			})
			.collect();
		(list, rows)
	}

	const ROWS_CSS: &str = "body{margin:0;font:14px/18px sans-serif;color:#222}
		.list{position:absolute;left:10px;top:10px;width:200px;height:60px;overflow:auto;
			scrollbar-width:none;background:#eee;overflow-anchor:none}
		.list.taller{height:140px}
		.row{height:20px;white-space:nowrap}
		.long{height:600px;background:#ccf}
		.far{margin-top:100px;height:20px;background:#2c2}
		.shadow{filter:drop-shadow(0 80px 0 #e22)}
		.grow{height:300px;background:#c2c}
		.pop{position:absolute;left:4px;top:4px;width:30px;height:30px;background:#22e}
		.pin{position:absolute;left:120px;top:0;width:40px;height:20px;background:#2c2}
		.rel{position:relative}";

	/// A part of a row lying below the list's clip shows once the list
	/// grows, its row unmoved.
	#[test]
	fn a_part_of_a_row_below_the_clip_shows_when_the_list_grows() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let page = |doc: &mut Document| {
			let (list, rows) = rows_page(doc, 3);
			doc.add_class(rows[1], "long");
			let far = doc.create(Tag::Div);
			doc.add_class(far, "far");
			doc.append(rows[1], far);
			list
		};
		let (mut doc, list) = scrolled_page(&gpu, ROWS_CSS, &page, 0.0, &|_| {});
		let mut renderer = gfx::Renderer::new(&gpu);
		for top in [10.0, 15.0] {
			doc.set_scroll(list, 0.0, top);
			doc.update(2.0);
			doc.scene(&gpu, &mut renderer);
		}
		doc.add_class(list, "taller");
		doc.update(3.0);
		doc.scene(&gpu, &mut renderer);
		let taller = |doc: &mut Document| {
			let list = doc.children(doc.body())[0];
			doc.add_class(list, "taller");
		};
		let (mut fresh, _) = scrolled_page(&gpu, ROWS_CSS, &page, 15.0, &taller);
		same_as_fresh(&gpu, &mut doc, &mut renderer, &mut fresh, "list grown");
	}

	/// A row scrolled above the list still casts the drop shadow of a
	/// filtered wrapper into it.
	#[test]
	fn a_filtered_wrapper_keeps_the_shadow_of_a_row_scrolled_out() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let page = |doc: &mut Document| {
			let list = doc.create(Tag::Div);
			doc.add_class(list, "list");
			doc.append(doc.body(), list);
			let wrap = doc.create(Tag::Div);
			doc.add_class(wrap, "shadow");
			doc.append(list, wrap);
			for i in 0..20 {
				let row = doc.create(Tag::Div);
				doc.add_class(row, "row");
				doc.append_text(row, &format!("row {i}"));
				doc.append(wrap, row);
			}
			// Placed against the list, painted in the filtered wrapper.
			let pin = doc.create(Tag::Div);
			doc.add_class(pin, "pin");
			doc.append(wrap, pin);
			list
		};
		let (mut doc, list) = scrolled_page(&gpu, ROWS_CSS, &page, 0.0, &|_| {});
		let mut renderer = gfx::Renderer::new(&gpu);
		for top in [30.0, 70.0] {
			doc.set_scroll(list, 0.0, top);
			doc.update(2.0);
			doc.scene(&gpu, &mut renderer);
		}
		let (mut fresh, _) = scrolled_page(&gpu, ROWS_CSS, &page, 70.0, &|_| {});
		same_as_fresh(&gpu, &mut doc, &mut renderer, &mut fresh, "shadow");
	}

	/// A scoped layer placed from a row the list scrolls away stays where
	/// its row is.
	#[test]
	fn a_layer_placed_from_a_scrolled_out_row_moves_with_it() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let page = |doc: &mut Document| {
			let (list, rows) = rows_page(doc, 20);
			doc.add_class(rows[1], "rel");
			let pop = doc.create(Tag::Div);
			doc.add_class(pop, "pop");
			doc.append(rows[1], pop);
			doc.show_scoped_layer(pop, list, crate::top_layer::LayerTier::Popover);
			list
		};
		let (mut doc, list) = scrolled_page(&gpu, ROWS_CSS, &page, 0.0, &|_| {});
		let mut renderer = gfx::Renderer::new(&gpu);
		for top in [80.0, 200.0] {
			doc.set_scroll(list, 0.0, top);
			doc.update(2.0);
			doc.scene(&gpu, &mut renderer);
		}
		let (mut fresh, _) = scrolled_page(&gpu, ROWS_CSS, &page, 200.0, &|_| {});
		same_as_fresh(&gpu, &mut doc, &mut renderer, &mut fresh, "scoped layer");
	}

	/// A row whose content grows into view between a hit test and the
	/// next paint is placed, though hit tests read the order before.
	#[test]
	fn a_row_growing_before_two_hit_tests_shows_after_a_scroll() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let page = |doc: &mut Document| rows_page(doc, 40).0;
		let (mut doc, list) = scrolled_page(&gpu, ROWS_CSS, &page, 0.0, &|_| {});
		let mut renderer = gfx::Renderer::new(&gpu);
		doc.set_scroll(list, 0.0, 400.0);
		doc.update(2.0);
		doc.scene(&gpu, &mut renderer);
		let grow = |doc: &mut Document| {
			let list = doc.children(doc.body())[0];
			let row = doc.children(list)[2];
			let tall = doc.create(Tag::Div);
			doc.add_class(tall, "grow");
			doc.append(row, tall);
		};
		grow(&mut doc);
		doc.update(3.0);
		let _ = doc.hit_test(100.0, 30.0);
		doc.set_scroll(list, 0.0, 250.0);
		doc.update(4.0);
		let _ = doc.hit_test(100.0, 30.0);
		doc.scene(&gpu, &mut renderer);
		let (mut fresh, _) = scrolled_page(&gpu, ROWS_CSS, &page, 250.0, &grow);
		same_as_fresh(&gpu, &mut doc, &mut renderer, &mut fresh, "grown row");
	}

	/// Rows scrolled out of a list are held back unplaced
	/// ([`super::super::order::Plan::is_held`]): jumping back and forth, a
	/// held row changing so that it reaches into view, and the list growing
	/// while a row above the rows it shows grows paint and hit test as a
	/// document built afresh in each state does.
	#[test]
	fn rows_held_outside_a_scrolled_list_paint_as_built_afresh() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let build = |top: f32, stage: u32| {
			let mut doc = Document::new();
			let errors = doc.add_sheet(
				"t.css",
				"body{margin:0;font:14px/18px sans-serif;color:#222}
				.list{position:absolute;left:10px;top:10px;width:200px;height:120px;overflow:auto;
					scrollbar-width:none;background:#eee;overflow-anchor:none}
				.row{height:20px;white-space:nowrap}
				.glow{box-shadow:0 0 12px 6px #e22a}
				.tall{width:40px;height:1300px;background:#2c2}
				.list.taller{height:140px}
				.row.grow{height:61px}",
			);
			assert!(errors.is_empty(), "{errors:?}");
			doc.set_viewport(240.0, 160.0, 1.0);
			let list = doc.create(Tag::Div);
			doc.add_class(list, "list");
			doc.append(doc.body(), list);
			let rows: Vec<NodeId> = (0..100)
				.map(|i| {
					let row = doc.create(Tag::Div);
					doc.add_class(row, "row");
					if i % 7 == 3 {
						doc.add_class(row, "glow");
					}
					doc.append_text(row, &format!("row {i}"));
					doc.append(list, row);
					row
				})
				.collect();
			let fill = doc.create(Tag::Div);
			doc.append(rows[5], fill);
			if stage >= 1 {
				doc.add_class(fill, "tall");
			}
			if stage >= 2 {
				doc.add_class(list, "taller");
				doc.add_class(rows[2], "grow");
			}
			doc.update(0.0);
			doc.set_scroll(list, 0.0, top);
			doc.update(1.0);
			(doc, list, fill, rows[2])
		};
		let shot = |doc: &mut Document| {
			let mut renderer = gfx::Renderer::new(&gpu);
			doc.scene(&gpu, &mut renderer);
			render(doc, &gpu, &mut renderer)
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let (mut doc, list, fill, row) = build(0.0, 0);
		let mut stage = 0;
		let tops = [0.0, 600.0, 40.0, 1200.0, 1200.0, 1210.5, 0.0, 1500.0, 1500.0, 700.0];
		for (step, top) in tops.into_iter().enumerate() {
			if step == 4 {
				// Row 5, held far above, grows into view without a scroll.
				doc.add_class(fill, "tall");
				stage = 1;
			}
			if step == 8 {
				// The list shows more, and the rows past row 2 move down.
				doc.add_class(list, "taller");
				doc.add_class(row, "grow");
				stage = 2;
			}
			doc.set_scroll(list, 0.0, top);
			doc.update(2.0 + step as f64);
			// A hit test brings the order up to date before the repaint.
			let _ = doc.hit_test(100.0, 125.0);
			doc.scene(&gpu, &mut renderer);
			if step == 1 {
				assert!(doc.paint.order.plan.borrow().holds(), "rows out of view are held");
			}
			let (mut fresh, ..) = build(top, stage);
			let what = format!("scrolled to {top}");
			same(&render(&mut doc, &gpu, &mut renderer), &shot(&mut fresh), &what);
			for (x, y) in [(20.0, 15.0), (30.0, 70.0), (100.0, 125.0)] {
				assert_eq!(doc.hit_test(x, y), fresh.hit_test(x, y), "{what}: hit at ({x}, {y})");
			}
		}
	}

	/// Paints `doc`, then again without culling and with it (the scene it
	/// keeps; both at rest after the first, as transformed layers settle
	/// their rasters): both render alike, and culling skipped glyph runs.
	/// Returns the render.
	fn paint(
		doc: &mut Document,
		gpu: &gfx::Gpu,
		renderer: &mut gfx::Renderer,
		what: &str,
	) -> gfx::Image {
		doc.scene(gpu, renderer);
		doc.paint.unculled = true;
		doc.scene(gpu, renderer);
		let full = render(doc, gpu, renderer);
		let all = runs(doc);
		doc.paint.unculled = false;
		doc.scene(gpu, renderer);
		let culled = render(doc, gpu, renderer);
		assert!(runs(doc) < all, "{what}: culling skips runs ({} of {all} left)", runs(doc));
		same(&culled, &full, what);
		culled
	}

	/// A painter's `request_frame_at` wakes the document then and repaints
	/// it only then; scrolled out of view, the painter asks for nothing.
	#[test]
	fn timed_painters_repaint_when_due_and_rest_out_of_view() {
		/// Counts its paints and asks for the next 100 ms tick while in
		/// view.
		struct Ticker(u32);
		impl crate::Painted for Ticker {
			fn paint(&mut self, cx: &mut super::super::PaintCx<'_>) {
				self.0 += 1;
				if cx.in_view(cx.content) {
					cx.request_frame_at((cx.now / 100.0).floor() * 100.0 + 100.0);
				}
			}

			/// Draws anywhere: never culled, so its paint sees it leave the
			/// view.
			fn ink(&self, _: crate::PxRect<crate::LocalPx>) -> Option<crate::PxRect<crate::LocalPx>> {
				None
			}
		}
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			".pane{position:absolute;width:100px;height:100px;overflow:auto;scrollbar-width:none}
			.sprite{height:20px}.tall{height:1000px}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(200.0, 200.0, 1.0);
		let pane = doc.create(Tag::Div);
		doc.add_class(pane, "pane");
		let body = doc.body();
		doc.append(body, pane);
		let [sprite, tall] = [doc.create(Tag::Div), doc.create(Tag::Div)];
		doc.add_class(sprite, "sprite");
		doc.add_class(tall, "tall");
		doc.append(pane, sprite);
		doc.append(pane, tall);
		doc.set_painted(sprite, Ticker(0));
		let paints = |doc: &Document| doc.painted::<Ticker>(sprite).map_or(0, |t| t.0);
		doc.update(0.0);
		doc.scene(&gpu, &mut renderer);
		assert_eq!((paints(&doc), doc.wake), (1, Some(100.0)));
		doc.update(50.0);
		assert!(!doc.paint.dirty, "nothing is due before 100 ms");
		doc.update(100.0);
		assert!(doc.paint.dirty, "the painter is due");
		doc.scene(&gpu, &mut renderer);
		assert_eq!((paints(&doc), doc.wake), (2, Some(200.0)));

		doc.set_scroll(pane, 0.0, 500.0);
		doc.update(150.0);
		doc.scene(&gpu, &mut renderer);
		assert_eq!(paints(&doc), 3);
		doc.update(200.0);
		assert_eq!(doc.wake, None, "out of view, no wake-up is left");
		assert!(!doc.paint.dirty);
	}

	/// Painter wakes of a paced document move up to the motion grid, and a
	/// time already reached asks for the next tick, not a frame per refresh.
	#[test]
	fn paced_documents_round_painter_wakes_to_the_motion_grid() {
		/// Asks for 25 ms after the first paint, then for the time it ran at.
		struct Asker;
		impl crate::Painted for Asker {
			fn paint(&mut self, cx: &mut super::super::PaintCx<'_>) {
				cx.request_frame_at(if cx.now == 0.0 { cx.now + 25.0 } else { cx.now });
			}
		}
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		for (max_hz, hz) in [(None, 60.0), (Some(30), 30.0)] {
			let mut doc = Document::new();
			let errors = doc.add_sheet("t.css", ".sprite{width:20px;height:20px}");
			assert!(errors.is_empty(), "{errors:?}");
			doc.set_viewport(200.0, 200.0, 1.0);
			doc.set_frame_policy(crate::anim::FramePolicy {
				pace: crate::anim::Pace::Ambient,
				max_hz,
				..crate::anim::FramePolicy::default()
			});
			let sprite = doc.create(Tag::Div);
			doc.add_class(sprite, "sprite");
			let body = doc.body();
			doc.append(body, sprite);
			doc.set_painted(sprite, Asker);
			doc.update(0.0);
			doc.scene(&gpu, &mut renderer);
			assert_eq!(doc.wake, Some(2000.0 / 60.0), "25 ms waits for the next grid tick");
			doc.update(2000.0 / 60.0);
			doc.scene(&gpu, &mut renderer);
			assert!(!doc.paint.animating, "a time already reached is no frame per refresh");
			assert_eq!(doc.wake, Some(2000.0 / 60.0 + 1000.0 / hz));
		}
	}

	/// A layer that moved settles at its exact raster at the next frame
	/// unpaced, at the next motion tick paced.
	#[test]
	fn paced_documents_settle_moved_layers_on_the_next_tick() {
		use crate::anim::{FramePolicy, Pace};
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		for (pace, every_frame) in [(Pace::Full, true), (Pace::Ambient, false)] {
			let mut doc = Document::new();
			let errors = doc.add_sheet(
				"t.css",
				".l{width:40px;height:40px;background:red;will-change:transform;
				transform:scale(1.01)}.l.on{transform:scale(1.2)}",
			);
			assert!(errors.is_empty(), "{errors:?}");
			doc.set_viewport(200.0, 200.0, 1.0);
			doc.set_frame_policy(FramePolicy { pace, ..FramePolicy::default() });
			let layer = doc.create(Tag::Div);
			doc.add_class(layer, "l");
			let body = doc.body();
			doc.append(body, layer);
			doc.update(0.0);
			doc.scene(&gpu, &mut renderer);
			doc.add_class(layer, "on");
			doc.update(10.0);
			doc.scene(&gpu, &mut renderer);
			assert_eq!(doc.paint.animating, every_frame, "{pace:?}");
			assert!(doc.paint.dirty, "{pace:?}: the settle paints");
			if !every_frame {
				assert_eq!(doc.wake, Some(1000.0 / 60.0), "{pace:?}: the next motion tick");
			}
		}
	}

	/// A timed painter recorded in a fragment of its own keeps its wake-up
	/// through frames that repaint around it and reuse its recording.
	#[test]
	fn timed_fragment_painters_keep_their_wake_through_other_repaints() {
		/// Counts its paints and asks for the next 100 ms tick.
		struct Ticker(u32);
		impl crate::Painted for Ticker {
			fn paint(&mut self, cx: &mut super::super::PaintCx<'_>) {
				self.0 += 1;
				cx.request_frame_at((cx.now / 100.0).floor() * 100.0 + 100.0);
			}
		}
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			".sprite{width:20px;height:20px}.other{height:20px}.lit{background:red}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(200.0, 200.0, 1.0);
		let [sprite, other] = [doc.create(Tag::Div), doc.create(Tag::Div)];
		doc.add_class(sprite, "sprite");
		doc.add_class(other, "other");
		let body = doc.body();
		doc.append(body, sprite);
		doc.append(body, other);
		doc.set_retention(sprite, Retention::FRAGMENT);
		doc.set_painted(sprite, Ticker(0));
		let paints = |doc: &Document| doc.painted::<Ticker>(sprite).map_or(0, |t| t.0);
		doc.update(0.0);
		doc.scene(&gpu, &mut renderer);
		assert_eq!((paints(&doc), doc.wake), (1, Some(100.0)));
		doc.add_class(other, "lit");
		doc.update(50.0);
		doc.scene(&gpu, &mut renderer);
		assert_eq!((paints(&doc), doc.wake), (1, Some(100.0)), "its recording was reused");
		doc.update(100.0);
		assert!(doc.paint.dirty, "the painter is still due");
		doc.scene(&gpu, &mut renderer);
		assert_eq!((paints(&doc), doc.wake), (2, Some(200.0)));
	}

	/// Pixel snapping never bends a replaced image's ratio: as a wide image
	/// moves by fractions of a px (a smooth scroll), `object-fit: contain`
	/// keeps it its box's full width, the snapped height off by under a px.
	#[test]
	fn object_rect_keeps_the_ratio_at_fractional_positions() {
		/// The image rects its paints placed.
		struct Placed(Vec<gfx::Rect>, gfx::Size);
		impl crate::Painted for Placed {
			fn paint(&mut self, cx: &mut super::super::PaintCx<'_>) {
				self.0.push(cx.object_rect(self.1).raw());
			}
		}
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			".block{position:absolute;left:0;width:800px}
			.block img{display:block;max-width:100%;object-fit:contain}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(1000.0, 600.0, 2.0);
		let block = doc.create(Tag::Div);
		doc.add_class(block, "block");
		let body = doc.body();
		doc.append(body, block);
		let img = doc.create(Tag::Img);
		doc.append(block, img);
		let natural = gfx::Size::new(1568.0, 90.0);
		doc.set_intrinsic(img, Some(natural));
		doc.set_painted(img, Placed(Vec::new(), natural));
		for step in 0..16_u8 {
			let top = 100.0 + f32::from(step) / 16.0;
			doc.set_style(block, InlineStyle::new().with(P::Top, top));
			doc.update(f64::from(step));
			doc.scene(&gpu, &mut renderer);
		}
		let placed = doc.painted::<Placed>(img).expect("painted");
		let rects = &placed.0;
		assert_eq!(rects.len(), 16, "every move repaints");
		let height = 800.0 * natural.h / natural.w;
		for r in rects {
			assert_eq!((r.x, r.w), (0.0, 800.0), "{r:?}");
			assert!((r.h - height).abs() < 1.0, "{r:?}");
		}
	}

	/// A painter's retained sub-scene records once per version and draws
	/// where it would inline: builds repainting the node reuse it, a new
	/// version records it again.
	#[test]
	fn retained_sub_scenes_record_again_only_for_a_new_version() {
		/// Fills its content box red through a recording of `version`.
		struct Tile {
			version: u64,
			paints:  u32,
			records: u32,
		}
		impl crate::Painted for Tile {
			fn paint(&mut self, cx: &mut super::super::PaintCx<'_>) {
				self.paints += 1;
				let records = &mut self.records;
				cx.retained(0, self.version, cx.content, |cx| {
					*records += 1;
					let red = gfx::Paint::Solid(Rgba::new(1.0, 0.0, 0.0, 1.0));
					cx.scene.fill(cx.content.raw(), gfx::Radii::ZERO, &red);
				});
			}
		}
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let errors =
			doc.add_sheet("t.css", "body{margin:0}.tile{margin:10px 0 0 20px;width:40px;height:20px}");
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(100.0, 50.0, 1.0);
		let tile = doc.create(Tag::Div);
		doc.add_class(tile, "tile");
		let body = doc.body();
		doc.append(body, tile);
		doc.set_painted(tile, Tile { version: 1, paints: 0, records: 0 });
		let counts = |doc: &Document| doc.painted::<Tile>(tile).map(|t| (t.paints, t.records));
		doc.update(0.0);
		let scene = doc.scene(&gpu, &mut renderer).clone();
		assert_eq!(counts(&doc), Some((1, 1)));
		let image = renderer.render_to_image(&gpu, &scene, &mut doc.fonts, 100, 50, 1.0, Rgba::WHITE);
		assert_eq!(image.pixel(20, 10), Rgba8([255, 0, 0, 255]), "the recording's top left");
		assert_eq!(image.pixel(59, 29), Rgba8([255, 0, 0, 255]), "its bottom right");
		assert_eq!(image.pixel(60, 10), Rgba8([255, 255, 255, 255]), "nothing past it");
		doc.mark_paint(tile);
		doc.update(16.0);
		doc.scene(&gpu, &mut renderer);
		assert_eq!(counts(&doc), Some((2, 1)), "the same version reuses the recording");
		doc.update_painted::<Tile, _>(tile, |t| t.version = 2);
		doc.update(32.0);
		doc.scene(&gpu, &mut renderer);
		assert_eq!(counts(&doc), Some((3, 2)), "a new version records again");
	}

	/// A selection over the pane's rows paints the same culled as unculled.
	#[test]
	fn culled_painting_keeps_selection_highlights() {
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);

		let mut doc = Document::new();
		let [pane, _] = scroll_page(&mut doc);
		doc.update(0.0);
		let mut texts = Vec::new();
		let mut stack: Vec<NodeId> = doc.children(pane).iter().rev().copied().collect();
		while let Some(n) = stack.pop() {
			if doc.node(n).is_text() {
				texts.push(n);
			} else {
				stack.extend(doc.children(n).iter().rev().copied());
			}
		}
		let anchor = TextPos::new(&doc, texts[0], 0);
		let last = texts.len() - 1;
		let mut focus = TextPos::new(&doc, texts[last], 0);
		crate::input::set_selection(&mut doc, Some(Selection { anchor, focus }));
		doc.update(0.0);
		doc.scene(&gpu, &mut renderer);

		doc.set_scroll(pane, 0.0, 1000.0);
		doc.update(16.0);
		paint(&mut doc, &gpu, &mut renderer, "scrolled into the selected rows");

		focus = TextPos::new(&doc, texts[last / 2], 0);
		crate::input::set_selection(&mut doc, Some(Selection { anchor, focus }));
		doc.update(32.0);
		paint(&mut doc, &gpu, &mut renderer, "selection moved to another row");
	}

	/// A long paragraph of nested decorated spans for retained-geometry tests.
	fn rich_page(doc: &mut Document) -> (NodeId, Vec<NodeId>) {
		let [_, prose] = scroll_page(doc);
		let mut marks = Vec::new();
		for i in 0..64 {
			let mark = doc.create(Tag::Span);
			doc.add_class(mark, "mark");
			doc.append(prose, mark);
			let inner = doc.create(Tag::Span);
			doc.append(mark, inner);
			doc.append_text(inner, &format!("Rich phrase {i} with several wrapping words. "));
			marks.push(mark);
		}
		(prose, marks)
	}

	/// Changes wrapping, glyph metrics and overflowing decoration fragments.
	fn reflow_rich_page(doc: &mut Document, prose: NodeId, marks: &[NodeId]) {
		doc.style(prose).set(P::Width, 190.0).set(P::FontSize, 22.0);
		for &mark in marks.iter().step_by(17) {
			doc.style(mark)
				.set(P::FontSize, 48.0)
				.set(P::LineHeight, Length::Px(2.0))
				.text(P::BoxShadow, "0 -180px 0 0 #0c0");
		}
	}

	/// A partially visible rich paragraph uses a glyph-only line slice:
	/// scroll, reflow, inherited font changes and distant inline shadows
	/// must all produce the same pixels as painting every line.
	#[test]
	fn long_rich_paragraph_culling_tracks_scroll_and_ink_changes() {
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let (prose, marks) = rich_page(&mut doc);
		doc.update(0.0);
		paint(&mut doc, &gpu, &mut renderer, "rich paragraph at rest");
		doc.set_scroll(prose, 0.0, 399.75);
		doc.update(1.0);
		paint(&mut doc, &gpu, &mut renderer, "rich paragraph scrolled");
		reflow_rich_page(&mut doc, prose, &marks);
		doc.update(10.0);
		let offset = 600.25;
		doc.set_scroll(prose, 0.0, offset);
		doc.update(11.0);
		let changed =
			paint(&mut doc, &gpu, &mut renderer, "rich paragraph reflowed with spilling ink");
		// The culled and unculled paths share retained fragments; a fresh
		// document independently checks that reflow replaced those fragments.
		let mut fresh = Document::new();
		let (fresh_prose, fresh_marks) = rich_page(&mut fresh);
		reflow_rich_page(&mut fresh, fresh_prose, &fresh_marks);
		fresh.update(10.0);
		fresh.set_scroll(fresh_prose, 0.0, offset);
		fresh.update(11.0);
		let mut fresh_renderer = gfx::Renderer::new(&gpu);
		fresh.scene(&gpu, &mut fresh_renderer);
		same(
			&changed,
			&render(&mut fresh, &gpu, &mut fresh_renderer),
			"retained rich paragraph matches freshly laid-out fragments",
		);
	}

	/// A box clipping one axis (`overflow-x: auto`) more than a million px
	/// down a terminal block pulled up into view, as a figure deep in a long
	/// chat transcript.
	const FAR_CSS: &str = "body{margin:0;background:#fff}
		.view{position:absolute;left:0;top:0;width:300px;height:200px;overflow:hidden}
		.block{position:absolute;left:0;right:0;top:-1200000px}
		.spacer{height:1200000px}
		.strip{overflow-x:auto;scrollbar-width:none}
		.ink{position:relative;width:100px;height:40px;background:#00c}";

	/// A box that clips only one axis paints its content however far from
	/// the origin of its coordinate space it sits (here a windowed fragment
	/// root's own space): the unclipped axis spans around the box, not
	/// around that origin.
	#[test]
	fn one_axis_clips_far_from_the_origin_paint_their_content() {
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let errors = doc.add_sheet("t.css", FAR_CSS);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(320.0, 240.0, 2.0);
		let body = doc.body();
		let el = |doc: &mut Document, parent: NodeId, class: &str| {
			let n = doc.create(Tag::Div);
			doc.add_class(n, class);
			doc.append(parent, n);
			n
		};
		let view = el(&mut doc, body, "view");
		let block = el(&mut doc, view, "block");
		doc.set_retention(block, Retention::WINDOWED);
		el(&mut doc, block, "spacer");
		let strip = el(&mut doc, block, "strip");
		el(&mut doc, strip, "ink");
		doc.update(0.0);
		doc.scene(&gpu, &mut renderer);
		let image = render(&mut doc, &gpu, &mut renderer);
		let r = doc.rect(strip).raw();
		assert!(r.y < 200.0, "the strip is in view: {r:?}");
		let at = image.pixel(((r.x + 50.0) * 2.0) as u32, ((r.y + 20.0) * 2.0) as u32);
		assert_eq!(at, Rgba8([0, 0, 204, 255]), "the strip's content paints");
	}

	/// A pane (a fragment root) of a text row and a bordered box running
	/// `animation` (`@keyframes p`), in a document that runs value slots or
	/// not (`slots`).
	fn slot_page(keyframes: &str, slots: bool) -> (Document, NodeId, NodeId) {
		let mut doc = Document::new();
		doc.anim.value_slots.off = !slots;
		let errors = doc.add_sheet(
			"t.css",
			&format!(
				"body{{margin:0;font:14px/20px sans-serif}}
				.pane{{position:absolute;left:0;top:0;width:100px;height:100px;background:#eee}}
				.box{{position:absolute;left:30px;top:30px;width:40px;height:40px;
					border:2px solid #013;background:#03f;animation:p 1000ms linear infinite}}
				{keyframes}"
			),
		);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(120.0, 120.0, 1.0);
		let pane = doc.create(Tag::Div);
		doc.add_class(pane, "pane");
		let body = doc.body();
		doc.append(body, pane);
		let row = doc.create(Tag::Div);
		doc.append_text(row, "a row of text");
		doc.append(pane, row);
		let spinner = doc.create(Tag::Div);
		doc.add_class(spinner, "box");
		doc.append(pane, spinner);
		doc.set_retention(pane, Retention::FRAGMENT);
		(doc, pane, spinner)
	}

	/// Frames of a slot-driven animation inside a fragment root skip restyle,
	/// layout and recording, and render like full paints of the same moment.
	#[test]
	fn opacity_slot_frames_render_like_full_paints() {
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let keyframes = "@keyframes p{from{opacity:.2}to{opacity:.9}}";
		let (mut slot, pane, _) = slot_page(keyframes, true);
		let (mut reference, ..) = slot_page(keyframes, false);
		let (mut slot_renderer, mut reference_renderer) =
			(gfx::Renderer::new(&gpu), gfx::Renderer::new(&gpu));
		for t in [0.0, 16.0] {
			for (doc, renderer) in
				[(&mut slot, &mut slot_renderer), (&mut reference, &mut reference_renderer)]
			{
				doc.update(t);
				doc.scene(&gpu, renderer);
			}
		}
		let mut before = slot.fragment(pane).expect("the pane is recorded");
		slot.paint_counts = Default::default();
		for t in [48.0, 160.0, 700.0] {
			slot.take_flush_times();
			slot.update(t);
			assert_eq!(slot.take_flush_times().flushes, 0, "t={t}");
			slot.scene(&gpu, &mut slot_renderer);
			let counts = std::mem::take(&mut slot.paint_counts);
			assert_eq!((counts.recorded, counts.reused), (0, 0), "t={t}: nothing is emitted");
			let now = slot.fragment(pane).expect("still recorded");
			assert!(std::sync::Arc::ptr_eq(&before, &now), "t={t}: the recording is kept");
			before = now;
			reference.update(t);
			reference.scene(&gpu, &mut reference_renderer);
			let a = render(&mut slot, &gpu, &mut slot_renderer);
			let b = render(&mut reference, &gpu, &mut reference_renderer);
			same(&a, &b, &format!("t={t}"));
		}
	}

	/// A spinner turning in a slot renders like the full paint of the same
	/// moment, and its ticks stay within what its parent measured, so they
	/// flag no repaint.
	#[test]
	fn transform_slot_frames_render_like_full_paints() {
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let keyframes = "@keyframes p{to{transform:rotate(360deg)}}";
		let (mut doc, pane, spinner) = slot_page(keyframes, true);
		let (mut reference, ..) = slot_page(keyframes, false);
		let (mut renderer, mut reference_renderer) =
			(gfx::Renderer::new(&gpu), gfx::Renderer::new(&gpu));
		for t in [0.0, 16.0] {
			for (doc, renderer) in
				[(&mut doc, &mut renderer), (&mut reference, &mut reference_renderer)]
			{
				doc.update(t);
				doc.scene(&gpu, renderer);
			}
		}
		assert!(doc.anim.value_slots.forces_space(spinner), "the spinner turns in a slot");
		let t = 100.0;
		doc.update(t);
		assert!(doc.paint.flagged.is_empty(), "t={t}: the turn stays within its parent's ink");
		doc.scene(&gpu, &mut renderer);
		let slots = &doc.paint.order.replay_slots;
		assert!(slots.get(), "t={t}: compositing leaves geometry replay pending");
		drop(super::super::plan(&doc));
		assert!(!slots.get(), "t={t}: geometry reads consume the deferred replay");
		let a = render(&mut doc, &gpu, &mut renderer);
		// The same moment, painted in full with the slot.
		doc.mark_paint(spinner);
		doc.scene(&gpu, &mut renderer);
		let b = render(&mut doc, &gpu, &mut renderer);
		same(&a, &b, "t=100");
		reference.update(t);
		reference.scene(&gpu, &mut reference_renderer);
		let c = render(&mut reference, &gpu, &mut reference_renderer);
		// Sub-texel raster grids differ by design: a few edge pixels may.
		let off = a
			.pixels
			.iter()
			.zip(&c.pixels)
			.filter(|(p, q)| p.0.iter().zip(q.0).any(|(&x, y)| x.abs_diff(y) > 16))
			.count();
		assert!(off * 100 <= a.pixels.len(), "t={t}: {off} pixels differ from the full paint");
		assert!(doc.fragment(pane).is_some());
	}

	/// A comet sliding through its clipping track in a slot, partly or
	/// wholly past the track's edges, records nothing (what shows of it stays
	/// within what the track measured) and renders like a full paint of the
	/// same moment.
	#[test]
	fn a_slot_sliding_out_of_its_clipping_parent_records_nothing() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0;font:14px/20px sans-serif}
			.pane{position:absolute;left:0;top:0;width:160px;height:100px;background:#eee}
			.track{position:absolute;left:20px;top:40px;width:100px;height:6px;overflow:hidden;
				background:#ccd}
			.comet{position:absolute;left:0;top:0;width:24px;height:6px;z-index:2;background:#c00;
				animation:c 1000ms linear infinite}
			@keyframes c{from{transform:translateX(-100%)}to{transform:translateX(420%)}}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(160.0, 100.0, 2.0);
		let body = doc.body();
		let pane = div(&mut doc, body, "pane");
		doc.append_text(pane, "a row of text");
		let track = div(&mut doc, pane, "track");
		let comet = div(&mut doc, track, "comet");
		doc.set_retention(pane, Retention::FRAGMENT);
		for t in [0.0, 16.0] {
			build(&mut doc, t, &gpu, &mut renderer);
		}
		assert!(doc.anim.value_slots.forces_space(comet), "the comet slides in a slot");
		let mut kept = doc.fragment(pane).expect("the pane is recorded");
		// Past the left edge, inside, past the right edge, wholly past it.
		for t in [1100.0, 1500.0, 1900.0, 1990.0] {
			doc.update(t);
			assert!(doc.paint.flagged.is_empty(), "t={t}: nothing to repaint");
			assert_eq!(painted(&mut doc, &gpu, &mut renderer), (0, 0), "t={t}: nothing is emitted");
			let now = doc.fragment(pane).expect("still recorded");
			assert!(std::sync::Arc::ptr_eq(&kept, &now), "t={t}: the pane's recording is kept");
			let slotted = render(&mut doc, &gpu, &mut renderer);
			doc.mark_paint(comet);
			doc.scene(&gpu, &mut renderer);
			doc.paint_counts = Default::default();
			let full = render(&mut doc, &gpu, &mut renderer);
			same(&slotted, &full, &format!("t={t}"));
			kept = doc.fragment(pane).expect("recorded again");
		}
	}

	/// Appends a `div` of `class` to `parent`.
	fn div(doc: &mut Document, parent: NodeId, class: &str) -> NodeId {
		let node = doc.create(Tag::Div);
		doc.add_class(node, class);
		doc.append(parent, node);
		node
	}

	/// Paints `doc` as it is; returns how many fragment roots the build
	/// recorded and reused.
	fn painted(doc: &mut Document, gpu: &gfx::Gpu, renderer: &mut gfx::Renderer) -> (u32, u32) {
		doc.scene(gpu, renderer);
		let counts = std::mem::take(&mut doc.paint_counts);
		(counts.recorded, counts.reused)
	}

	/// Updates `doc` to `t`, then [`painted`].
	fn build(
		doc: &mut Document,
		t: f64,
		gpu: &gfx::Gpu,
		renderer: &mut gfx::Renderer,
	) -> (u32, u32) {
		doc.update(t);
		painted(doc, gpu, renderer)
	}

	/// Fragment roots three deep: `.outer` holds `.mid`, whose scroll port
	/// holds `.inner` (of a fixed size) above a tall filler; in `.inner` a
	/// bar lies over a row whose label is a box of its own, so a taller bar
	/// moves the row by layout and the label by placement alone.
	const NESTED_CSS: &str = "body{margin:0;font:14px/20px sans-serif;color:#222;background:#fff}
		.outer{position:absolute;left:10px;top:10px;width:300px;height:220px;background:#eee}
		.mid{position:absolute;left:10px;top:10px;width:220px;height:180px;background:#dde}
		.port{height:120px;overflow:auto;scrollbar-width:none}
		.inner{width:160px;height:100px;background:#cdc}
		.bar{height:20px;background:#abc}
		.fill{height:400px}";

	/// Builds the [`NESTED_CSS`] page into `doc`; returns the outer, middle
	/// and inner roots, the scroll port and the bar.
	fn nested_page(doc: &mut Document) -> [NodeId; 5] {
		let errors = doc.add_sheet("t.css", NESTED_CSS);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(360.0, 260.0, 2.0);
		let body = doc.body();
		let outer = div(doc, body, "outer");
		let mid = div(doc, outer, "mid");
		let port = div(doc, mid, "port");
		let inner = div(doc, port, "inner");
		let bar = div(doc, inner, "bar");
		let row = div(doc, inner, "row");
		let label = div(doc, row, "label");
		doc.append_text(label, "label");
		div(doc, port, "fill");
		for root in [outer, mid, inner] {
			doc.set_retention(root, Retention::FRAGMENT);
		}
		[outer, mid, port, inner, bar]
	}

	/// A nested root a scroll moves as a whole is placed anew by the root
	/// drawing it, which records again; its own recording and the one
	/// further out are kept, and the page paints like a fresh one scrolled
	/// alike.
	#[test]
	fn a_scrolled_nested_root_is_placed_anew_by_the_root_around_it() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let [outer, mid, port, inner, _] = nested_page(&mut doc);
		assert_eq!(build(&mut doc, 0.0, &gpu, &mut renderer), (3, 0));
		let kept = [outer, inner].map(|root| doc.fragment(root).expect("recorded"));
		let before = doc.fragment(mid).expect("recorded");
		doc.set_scroll(port, 0.0, 30.0);
		assert_eq!(painted(&mut doc, &gpu, &mut renderer), (1, 2), "the middle root alone records");
		for (root, kept) in [outer, inner].into_iter().zip(&kept) {
			let now = doc.fragment(root).expect("still recorded");
			assert!(std::sync::Arc::ptr_eq(kept, &now), "the moved root and the outer one are kept");
		}
		let now = doc.fragment(mid).expect("recorded again");
		assert_eq!((now.id, now.version), (before.id, before.version + 1));
		let ours = render(&mut doc, &gpu, &mut renderer);
		let mut fresh = Document::new();
		let [_, _, fresh_port, ..] = nested_page(&mut fresh);
		let mut fresh_renderer = gfx::Renderer::new(&gpu);
		fresh.update(0.0);
		fresh.set_scroll(fresh_port, 0.0, 30.0);
		fresh.scene(&gpu, &mut fresh_renderer);
		let theirs = render(&mut fresh, &gpu, &mut fresh_renderer);
		same(&ours, &theirs, "the moved root shows where a fresh page draws it");
	}

	/// A windowed transcript narrower than its clipped pane. Its row sits
	/// below the initial view, and can paint past the transcript's edge.
	fn windowed_page(doc: &mut Document) -> [NodeId; 3] {
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0;font:14px/20px sans-serif}
			.pane{position:absolute;width:180px;height:140px;overflow:auto;scrollbar-width:none}
			.block{position:relative;width:120px;height:1600px;background:#eee}
			.row{position:absolute;left:10px;top:440px;width:65px;height:20px;background:#ccc}
			.row.spin{left:100px;top:40px;width:20px;background:#c00;
				animation:p 1000ms linear infinite}
			@keyframes p{
				from{transform:translateX(0px) rotate(0deg)}
				50%{transform:translateX(0px) rotate(360deg)}
				to{transform:translateX(60px) rotate(360deg)}
			}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(200.0, 160.0, 1.0);
		let body = doc.body();
		let pane = div(doc, body, "pane");
		let block = div(doc, pane, "block");
		let row = div(doc, block, "row");
		doc.set_retention(pane, Retention::FRAGMENT);
		doc.set_retention(block, Retention::WINDOWED);
		[pane, block, row]
	}

	#[test]
	fn streaming_in_a_window_keeps_the_pane_until_the_window_changes() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let [pane, block, row] = windowed_page(&mut doc);
		doc.append_text(row, "before");
		build(&mut doc, 0.0, &gpu, &mut renderer);
		doc.set_scroll(pane, 0.0, 400.0);
		painted(&mut doc, &gpu, &mut renderer);
		let pane_before = doc.fragment(pane).expect("recorded");
		let block_before = doc.fragment(block).expect("recorded");
		let window = doc.paint.fragments.borrow()[&block]
			.window
			.expect("clipped");
		assert!(window.y > 0.0 && window.h > 140.0, "scrolling left room: {window:?}");
		let image_before = render(&mut doc, &gpu, &mut renderer);

		doc.set_text(row, "streamed");
		assert_eq!(build(&mut doc, 32.0, &gpu, &mut renderer), (1, 1));
		assert!(std::sync::Arc::ptr_eq(&pane_before, &doc.fragment(pane).expect("kept")));
		assert_eq!(doc.paint.fragments.borrow()[&block].window, Some(window));
		let block_after = doc.fragment(block).expect("recorded");
		assert_eq!(
			(block_after.id, block_after.version),
			(block_before.id, block_before.version + 1)
		);
		let image = render(&mut doc, &gpu, &mut renderer);
		assert_ne!(image_before.pixels, image.pixels, "the kept pane draws the streamed text");

		doc.style(row).set(P::Left, 130.0);
		assert_eq!(build(&mut doc, 48.0, &gpu, &mut renderer), (2, 0));
		let image = render(&mut doc, &gpu, &mut renderer);
		// Below the text's baseline, in the row's background.
		assert_eq!(image.pixel(178, 58), Rgba8([204, 204, 204, 255]), "the overflow shows");
	}

	#[test]
	fn transform_slots_skip_window_recording_until_their_ink_escapes() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let [pane, block, row] = windowed_page(&mut doc);
		doc.add_class(row, "spin");
		for t in [0.0, 16.0] {
			build(&mut doc, t, &gpu, &mut renderer);
		}
		assert!(doc.anim.value_slots.forces_space(row));
		let window = doc.paint.fragments.borrow()[&block]
			.window
			.expect("clipped");
		assert_eq!(build(&mut doc, 100.0, &gpu, &mut renderer).0, 0, "the turn records nothing");
		let slotted = render(&mut doc, &gpu, &mut renderer);
		doc.mark_repaint(row);
		assert_eq!(painted(&mut doc, &gpu, &mut renderer), (1, 1));
		let repainted = render(&mut doc, &gpu, &mut renderer);
		same(&slotted, &repainted, "the turning slot matches a fresh recording");

		let pane_before = doc.fragment(pane).expect("recorded");
		assert_eq!(build(&mut doc, 750.0, &gpu, &mut renderer), (2, 0));
		assert!(!std::sync::Arc::ptr_eq(&pane_before, &doc.fragment(pane).expect("recorded")));
		let grown = doc.paint.fragments.borrow()[&block]
			.window
			.expect("clipped");
		assert!(grown.right() > window.right(), "the translating slot grew the window");
		let image = render(&mut doc, &gpu, &mut renderer);
		assert_eq!(image.pixel(140, 50), Rgba8([204, 0, 0, 255]), "the moved box shows");
	}

	/// A full-width box with a gradient background whose middle stop lies
	/// at a fixed length, in a viewport `width` wide; returns the box.
	fn gradient_page(doc: &mut Document, width: f32) -> NodeId {
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0;background:#fff}
			.g{height:60px;background-image:linear-gradient(90deg,#f00,#00f 40px,#0f0)}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(width, 120.0, 2.0);
		let body = doc.body();
		div(doc, body, "g")
	}

	/// A gradient layer's retained paint is built again for another tile
	/// size and for another style: resized, then restyled, its box paints
	/// like a fresh page.
	#[test]
	fn retained_gradient_paints_follow_the_size_and_the_style() {
		const RESTYLED: &str = "linear-gradient(90deg,#000,#fff 30px,#f0f)";
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let fresh = |image: Option<&str>| {
			let mut renderer = gfx::Renderer::new(&gpu);
			let mut doc = Document::new();
			let g = gradient_page(&mut doc, 180.0);
			if let Some(image) = image {
				doc.style(g).text(P::BackgroundImage, image);
			}
			build(&mut doc, 0.0, &gpu, &mut renderer);
			render(&mut doc, &gpu, &mut renderer)
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let g = gradient_page(&mut doc, 240.0);
		build(&mut doc, 0.0, &gpu, &mut renderer);
		doc.set_viewport(180.0, 120.0, 2.0);
		build(&mut doc, 16.0, &gpu, &mut renderer);
		same(&render(&mut doc, &gpu, &mut renderer), &fresh(None), "resized");
		doc.style(g).text(P::BackgroundImage, RESTYLED);
		build(&mut doc, 32.0, &gpu, &mut renderer);
		same(&render(&mut doc, &gpu, &mut renderer), &fresh(Some(RESTYLED)), "restyled");
	}

	/// A scroll pane of short wrapped paragraphs with underlined and struck
	/// spans, every other one on lines a fraction of a px apart (they snap
	/// one by one, so only whole moves shift them alike); returns the pane.
	fn prose_page(doc: &mut Document) -> NodeId {
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0;font:14px/20px sans-serif;color:#222;background:#fff}
			.pane{position:absolute;left:10px;top:10px;width:240px;height:150px;overflow:auto;
				scrollbar-width:none}
			.p{margin:0 0 6px}
			.odd{line-height:19.5px}
			.u{text-decoration:underline}
			.s{text-decoration:line-through}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(280.0, 180.0, 2.0);
		let body = doc.body();
		let pane = div(doc, body, "pane");
		for i in 0..12 {
			let p = div(doc, pane, "p");
			if i % 2 == 1 {
				doc.add_class(p, "odd");
			}
			doc.append_text(p, &format!("Paragraph {i} wraps over a couple of lines, with an "));
			for (class, text) in [("u", "underlined"), ("s", "struck")] {
				let span = doc.create(Tag::Span);
				doc.add_class(span, class);
				doc.append_text(span, text);
				doc.append(p, span);
				doc.append_text(p, " word and more text after it. ");
			}
		}
		pane
	}

	/// Paragraphs a scroll moved paint like a fresh page scrolled alike,
	/// whether they are emitted again as painted (a move by whole px) or
	/// walked anew (a fraction of a px, or back where lines snap apart).
	#[test]
	fn moved_paragraphs_paint_like_fresh_ones() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let pane = prose_page(&mut doc);
		build(&mut doc, 0.0, &gpu, &mut renderer);
		let mut fresh_renderer = gfx::Renderer::new(&gpu);
		for top in [20.0, 13.25, 0.0] {
			doc.set_scroll(pane, 0.0, top);
			painted(&mut doc, &gpu, &mut renderer);
			let ours = render(&mut doc, &gpu, &mut renderer);
			let mut fresh = Document::new();
			let fresh_pane = prose_page(&mut fresh);
			fresh.update(0.0);
			fresh.set_scroll(fresh_pane, 0.0, top);
			fresh.scene(&gpu, &mut fresh_renderer);
			let theirs = render(&mut fresh, &gpu, &mut fresh_renderer);
			same(&ours, &theirs, &format!("scrolled to {top}"));
		}
	}

	#[test]
	fn mask_sources_composite_in_css_layer_order() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0;background:#fff}.row{height:16px;background:#000;
				mask-image:linear-gradient(90deg,#000 50%,transparent 50%),
					linear-gradient(90deg,transparent 25%,#000 25% 75%,transparent 75%)}
			.subtract{mask-composite:subtract}.intersect{mask-composite:intersect}
			.exclude{mask-composite:exclude}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = doc.body();
		for op in ["add", "subtract", "intersect", "exclude"] {
			let row = div(&mut doc, body, "row");
			doc.add_class(row, op);
		}
		doc.set_viewport(64.0, 64.0, 1.0);
		build(&mut doc, 0.0, &gpu, &mut renderer);
		let output = render(&mut doc, &gpu, &mut renderer);
		let black = Rgba8([0, 0, 0, 255]);
		let white = Rgba8([255, 255, 255, 255]);
		for (y, expected) in [
			(8, [black, black, black, white]),
			(24, [black, white, white, white]),
			(40, [white, black, white, white]),
			(56, [black, white, black, white]),
		] {
			assert_eq!([8, 24, 40, 56].map(|x| output.pixel(x, y)), expected, "row {y}");
		}
	}

	#[test]
	fn unclipped_masks_keep_the_whole_snapped_edge_at_fractional_bounds() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0;background:#fff}
			.ring{position:absolute;left:2.25px;top:2.25px;width:13.5px;height:13.5px;
				box-sizing:border-box;padding:1px;background:#000;
				mask-image:linear-gradient(#000 0 0),linear-gradient(#000 0 0);
				mask-repeat:no-repeat;mask-clip:no-clip,content-box;mask-composite:subtract}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = doc.body();
		div(&mut doc, body, "ring");
		doc.set_viewport(20.0, 20.0, 1.0);
		build(&mut doc, 0.0, &gpu, &mut renderer);
		let output = render(&mut doc, &gpu, &mut renderer);
		let black = Rgba8([0, 0, 0, 255]);
		let white = Rgba8([255, 255, 255, 255]);
		for (x, y) in [(2, 8), (15, 8), (8, 2), (8, 15)] {
			assert_eq!(output.pixel(x, y), black, "edge at {x},{y}");
		}
		assert_eq!(output.pixel(8, 8), white);
		assert_eq!(output.pixel(16, 8), white);
	}

	/// A gradient mask over a filtered box is applied by the layer's own
	/// composite wherever the box lies on the texel grid; only ink past the
	/// box needs the mask drawn as a group. A fragment root, whose ink comes
	/// from its recording, follows the same rule.
	#[test]
	fn a_filtered_box_off_the_texel_grid_keeps_its_mask_on_the_layer() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let on_layer = |retention: Retention, size: &str, extra: &str, scale: f32| {
			let mut renderer = gfx::Renderer::new(&gpu);
			let mut doc = Document::new();
			let errors = doc.add_sheet(
				"t.css",
				&format!(
					"body{{margin:0}}.veil{{{size};overflow:hidden;background:#000;filter:blur(1px);
						mask-image:linear-gradient(#000 50%,transparent);{extra}}}"
				),
			);
			assert!(errors.is_empty(), "{errors:?}");
			let body = doc.body();
			let veil = div(&mut doc, body, "veil");
			doc.set_retention(veil, retention);
			doc.set_viewport(120.0, 120.0, scale);
			doc.update(0.0);
			let scene = doc.scene(&gpu, &mut renderer);
			scene
				.layers()
				.any(|(_, layer)| !layer.filters.is_empty() && layer.mask.is_some())
		};
		for retention in [Retention::NONE, Retention::FRAGMENT] {
			for (size, scale) in [
				("width:80px;height:60px", 1.0),
				("width:80px;height:60.4px", 2.0),
				("width:80px;height:61px", 2.625),
			] {
				let case = format!("{size} at {scale}x, {retention:?}");
				assert!(on_layer(retention, size, "", scale), "{case}");
				let spill = "box-shadow:0 0 0 8px #f00";
				assert!(!on_layer(retention, size, spill, scale), "{case} with a shadow past it");
			}
		}
	}

	#[test]
	fn svg_image_mask_modes_respect_tile_position_and_repeat() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			r#"body{margin:0;background:#fff}.row{height:16px;background:#000;
				mask-image:url("data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'><path fill='black' d='M0 0h4v8H0z'/><path fill='white' d='M4 0h4v8H4z'/></svg>");
				mask-position:4px 0;mask-size:8px 8px;mask-repeat:repeat-x}
				.luma{mask-mode:luminance}"#,
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = doc.body();
		let luma = div(&mut doc, body, "row");
		doc.add_class(luma, "luma");
		div(&mut doc, body, "row");
		doc.set_viewport(32.0, 32.0, 1.0);
		build(&mut doc, 0.0, &gpu, &mut renderer);
		let output = render(&mut doc, &gpu, &mut renderer);
		let black = Rgba8([0, 0, 0, 255]);
		let white = Rgba8([255, 255, 255, 255]);
		assert_eq!([6, 10, 14, 18].map(|x| output.pixel(x, 4)), [white, black, white, black]);
		assert_eq!([6, 10].map(|x| output.pixel(x, 20)), [black, black]);
		assert_eq!(output.pixel(10, 12), white, "repeat-x leaves the rest of the row transparent");
	}

	#[test]
	fn a_retained_background_stays_loaded_when_its_pane_repaints() {
		use std::{cell::Cell, rc::Rc};

		use crate::{ImageLimits, UrlLoader, UrlResource};

		const URL: &str = "/wallpaper.jpg";
		#[derive(Default)]
		struct Loader {
			ready: Cell<bool>,
			loads: Cell<u32>,
		}
		impl UrlLoader for Loader {
			fn load(
				&self,
				_url: &str,
				_limits: ImageLimits,
				_fonts: &stencil_media::SvgFonts,
			) -> UrlResource {
				if !self.ready.replace(false) {
					self.loads.update(|n| n + 1);
					return UrlResource::Pending;
				}
				UrlResource::Bitmap(gfx::ImageData {
					width:  1,
					height: 1,
					format: gfx::ImageFormat::Rgba8Premul,
					bytes:  vec![0, 0, 255, 255],
				})
			}

			fn poll(&self, loaded: &mut dyn FnMut(&str)) {
				if self.ready.get() {
					loaded(URL);
				}
			}
		}

		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let loader = Rc::new(Loader::default());
		doc.set_url_loader(loader.clone());
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0;background:#fff}.wallpaper{position:fixed;inset:0;
				background-image:url('/wallpaper.jpg')}.pane{position:relative;
				width:16px;height:16px;background:#000}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = doc.body();
		let wallpaper = div(&mut doc, body, "wallpaper");
		let pane = div(&mut doc, body, "pane");
		doc.set_retention(body, Retention::FRAGMENT);
		doc.set_retention(pane, Retention::FRAGMENT);
		doc.set_viewport(32.0, 32.0, 1.0);
		let blue = Rgba8([0, 0, 255, 255]);
		build(&mut doc, 0.0, &gpu, &mut renderer);
		loader.ready.set(true);
		build(&mut doc, 16.0, &gpu, &mut renderer);
		assert_eq!(render(&mut doc, &gpu, &mut renderer).pixel(24, 24), blue);

		for frame in 2..604 {
			doc.mark_repaint(pane);
			build(&mut doc, f64::from(frame) * 16.0, &gpu, &mut renderer);
		}
		assert_eq!(render(&mut doc, &gpu, &mut renderer).pixel(24, 24), blue);
		doc.mark_repaint(wallpaper);
		build(&mut doc, 604.0 * 16.0, &gpu, &mut renderer);
		assert_eq!(
			render(&mut doc, &gpu, &mut renderer).pixel(24, 24),
			blue,
			"rerecording the wallpaper started {} loads",
			loader.loads.get()
		);
		assert_eq!(loader.loads.get(), 1);

		doc.style(wallpaper).text(P::BackgroundImage, "none");
		build(&mut doc, 605.0 * 16.0, &gpu, &mut renderer);
		for frame in 606..1207 {
			doc.mark_repaint(pane);
			build(&mut doc, f64::from(frame) * 16.0, &gpu, &mut renderer);
		}
		doc.style(wallpaper)
			.text(P::BackgroundImage, "url('/wallpaper.jpg')");
		build(&mut doc, 1207.0 * 16.0, &gpu, &mut renderer);
		assert_eq!(
			render(&mut doc, &gpu, &mut renderer).pixel(24, 24),
			Rgba8([255, 255, 255, 255]),
			"an unused wallpaper should load again after eviction"
		);
		assert_eq!(loader.loads.get(), 2);
		loader.ready.set(true);
		build(&mut doc, 1208.0 * 16.0, &gpu, &mut renderer);
		assert_eq!(render(&mut doc, &gpu, &mut renderer).pixel(24, 24), blue);
	}

	#[test]
	fn raster_mask_updates_after_load_and_source_change_in_a_fragment() {
		use std::{cell::Cell, rc::Rc};

		use crate::paint::url_image::{ImageLimits, UrlLoader, UrlResource};

		const URL: &str = "/coverage.png";
		#[derive(Default)]
		struct Loader {
			// 0: pending, 1: opaque, 2: transparent.
			state:   Cell<u8>,
			pending: Cell<bool>,
		}
		impl UrlLoader for Loader {
			fn load(
				&self,
				_url: &str,
				_limits: ImageLimits,
				_fonts: &stencil_media::SvgFonts,
			) -> UrlResource {
				match self.state.get() {
					0 => UrlResource::Pending,
					state => UrlResource::Bitmap(gfx::ImageData {
						width:  1,
						height: 1,
						format: gfx::ImageFormat::Rgba8Premul,
						bytes:  vec![if state == 1 { 255 } else { 0 }; 4],
					}),
				}
			}

			fn poll(&self, loaded: &mut dyn FnMut(&str)) {
				if self.pending.replace(false) {
					loaded(URL);
				}
			}
		}

		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let loader = Rc::new(Loader::default());
		doc.set_url_loader(loader.clone());
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0;background:#fff}.row{height:24px;background:#000;
				mask-image:url('/coverage.png');mask-size:100% 100%;mask-repeat:no-repeat}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = doc.body();
		let root = div(&mut doc, body, "root");
		let row = div(&mut doc, root, "row");
		doc.set_retention(root, Retention::FRAGMENT);
		doc.set_viewport(32.0, 32.0, 1.0);
		let black = Rgba8([0, 0, 0, 255]);
		let white = Rgba8([255, 255, 255, 255]);
		build(&mut doc, 0.0, &gpu, &mut renderer);
		assert_eq!(render(&mut doc, &gpu, &mut renderer).pixel(12, 12), white);
		loader.state.set(1);
		loader.pending.set(true);
		build(&mut doc, 16.0, &gpu, &mut renderer);
		assert_eq!(render(&mut doc, &gpu, &mut renderer).pixel(12, 12), black);
		loader.state.set(2);
		doc.paint.caches.urls.evict(100_000, |_| false);
		doc.url_loaded(URL);
		build(&mut doc, 32.0, &gpu, &mut renderer);
		assert_eq!(render(&mut doc, &gpu, &mut renderer).pixel(12, 12), white);

		doc.detach(root);
		assert!(!doc.has_resource_url_users(URL));
		loader.state.set(1);
		doc.url_loaded(URL);
		doc.append(body, root);
		build(&mut doc, 48.0, &gpu, &mut renderer);
		assert_eq!(render(&mut doc, &gpu, &mut renderer).pixel(12, 12), black);

		doc.style(row).text(P::MaskImage, "none");
		doc.flush();
		assert!(!doc.has_resource_url_users(URL));
	}

	#[test]
	fn isolation_reacts_to_blends_inside_a_retained_subtree() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0;background:#00f}.red{width:24px;height:24px;background:#f00}
			.isolated{isolation:isolate}.blending{mix-blend-mode:multiply}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = doc.body();
		let scope = div(&mut doc, body, "isolated");
		let holder = div(&mut doc, scope, "holder");
		let red = div(&mut doc, holder, "red");
		doc.set_retention(holder, Retention::FRAGMENT);
		doc.set_viewport(32.0, 32.0, 1.0);
		let red_pixel = Rgba8([255, 0, 0, 255]);
		let black = Rgba8([0, 0, 0, 255]);
		build(&mut doc, 0.0, &gpu, &mut renderer);
		assert_eq!(render(&mut doc, &gpu, &mut renderer).pixel(12, 12), red_pixel);
		doc.add_class(red, "blending");
		build(&mut doc, 16.0, &gpu, &mut renderer);
		assert_eq!(render(&mut doc, &gpu, &mut renderer).pixel(12, 12), red_pixel);
		doc.remove_class(scope, "isolated");
		build(&mut doc, 32.0, &gpu, &mut renderer);
		assert_eq!(render(&mut doc, &gpu, &mut renderer).pixel(12, 12), black);
		doc.remove_class(red, "blending");
		build(&mut doc, 48.0, &gpu, &mut renderer);
		assert_eq!(render(&mut doc, &gpu, &mut renderer).pixel(12, 12), red_pixel);
	}

	/// A fragment root with a mask and a blur of its own (`.veil`, holding a
	/// row of text) inside another; returns the outer root, the veiled one
	/// and the row.
	fn veiled_page(doc: &mut Document) -> [NodeId; 3] {
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0;font:14px/20px sans-serif;color:#222;background:#fff}
			.outer{position:absolute;left:10px;top:10px;width:300px;height:200px;background:#eee}
			.veil{width:240px;height:120px;background:#cde;filter:blur(1px);
				mask-image:linear-gradient(180deg,#000 50%,transparent)}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(340.0, 230.0, 2.0);
		let body = doc.body();
		let outer = div(doc, body, "outer");
		let veil = div(doc, outer, "veil");
		let row = div(doc, veil, "row");
		doc.append_text(row, "veiled");
		for root in [outer, veil] {
			doc.set_retention(root, Retention::FRAGMENT);
		}
		[outer, veil, row]
	}

	/// A layered root restyled where its layer reads (its mask, its opacity,
	/// its filter) is drawn anew by the recording around it, which then
	/// paints like a fresh page.
	#[test]
	fn restyling_a_layered_root_records_the_recording_around_it() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		type Edit = fn(&mut Document, NodeId);
		let edits: [(&str, Edit); 3] = [
			("mask", |doc, veil| {
				doc.style(veil)
					.text(P::MaskImage, "linear-gradient(180deg,#000 20%,transparent)");
			}),
			("opacity", |doc, veil| {
				doc.style(veil).set(P::Opacity, 0.5);
			}),
			("filter", |doc, veil| {
				doc.style(veil).text(P::Filter, "blur(3px)");
			}),
		];
		for (what, edit) in edits {
			let mut renderer = gfx::Renderer::new(&gpu);
			let mut doc = Document::new();
			let [outer, veil, _] = veiled_page(&mut doc);
			build(&mut doc, 0.0, &gpu, &mut renderer);
			build(&mut doc, 16.0, &gpu, &mut renderer);
			let before = doc.fragment(outer).expect("recorded");
			edit(&mut doc, veil);
			build(&mut doc, 32.0, &gpu, &mut renderer);
			let now = doc.fragment(outer).expect("recorded again");
			assert!(!std::sync::Arc::ptr_eq(&before, &now), "{what}: the outer root records again");
			let ours = render(&mut doc, &gpu, &mut renderer);
			let mut fresh = Document::new();
			let [_, fresh_veil, _] = veiled_page(&mut fresh);
			edit(&mut fresh, fresh_veil);
			let mut fresh_renderer = gfx::Renderer::new(&gpu);
			build(&mut fresh, 0.0, &gpu, &mut fresh_renderer);
			let theirs = render(&mut fresh, &gpu, &mut fresh_renderer);
			same(&ours, &theirs, what);
		}
	}

	/// A `-stencil-rim` paints over the element's children: its band shows
	/// over a child's opaque background, which shows inside it, and the
	/// band follows the rounded corner.
	#[test]
	fn rims_paint_above_children() {
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			"body{margin:0}
			.card{position:absolute;left:10px;top:10px;width:60px;height:40px;border-radius:12px;
				overflow:hidden;-stencil-rim:linear-gradient(#ff0000, #ff0000);-stencil-rim-width:3px}
			.child{height:40px;background:#0000ff}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(100.0, 100.0, 1.0);
		let card = doc.create(Tag::Div);
		doc.add_class(card, "card");
		let body = doc.body();
		doc.append(body, card);
		let child = doc.create(Tag::Div);
		doc.add_class(child, "child");
		doc.append(card, child);
		doc.update(0.0);
		doc.scene(&gpu, &mut renderer);
		let image = render(&mut doc, &gpu, &mut renderer);
		// Gradients dither by under a level.
		let is = |x: u32, y: u32, [r, g, b]: [u8; 3], what: &str| {
			let Rgba8(p) = image.pixels[(y * image.width + x) as usize];
			let near = p[..3]
				.iter()
				.zip([r, g, b])
				.all(|(&p, q)| p.abs_diff(q) <= 2);
			assert!(near, "{what}: {p:?} at ({x}, {y})");
		};
		let (red, blue) = ([255, 0, 0], [0, 0, 255]);
		is(11, 30, red, "the left band, over the child");
		is(40, 11, red, "the top band, over the child");
		is(40, 48, red, "the bottom band, over the child");
		is(40, 30, blue, "the child inside the band");
		// Past the band's inner edge at the rounded corner, still inside the
		// box: the corner's band is curved, not the square one.
		is(17, 17, blue, "the band follows the corner");
		is(10, 10, [255, 255, 255], "outside the corner");
	}

	/// A fragment root draws what its subtree painted inline would: a
	/// generated band hanging below it (`top: 100%`), a child's shadow
	/// spilling past its edges and its own outer shadow, at a device scale
	/// that isn't whole. Its overflow follows the band as it grows. Where the
	/// root clips (`overflow: hidden`), the recording clips too.
	#[test]
	fn a_fragment_root_draws_its_overflow_as_painted_inline() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		const CSS: &str = "html,body{margin:0;background:#fff}
			.bar{position:absolute;left:20px;top:10px;width:120px;height:40px;background:#00f;
				box-shadow:0 2px 8px #0008}
			.bar::after{content:'';position:absolute;left:0;right:0;top:100%;height:16px;
				background:linear-gradient(#f00,#f000)}
			.bar.tall::after{height:30px}
			.bar.clip{overflow:hidden}
			.chip{position:absolute;left:-10px;top:-6px;width:30px;height:20px;background:#0c0;
				box-shadow:0 0 6px 3px #e0e}";
		// A canvas composites blurs and gradients a rounding step apart from
		// painting them in place; overflow left out would differ wholly.
		let alike = |a: &gfx::Image, b: &gfx::Image, what: &str| {
			assert_eq!((a.width, a.height), (b.width, b.height), "{what}");
			let off = a
				.pixels
				.iter()
				.zip(&b.pixels)
				.filter(|(p, q)| p.0.iter().zip(q.0).any(|(&x, y)| x.abs_diff(y) > 1))
				.count();
			assert_eq!(off, 0, "{what}: {off} pixels differ by more than a rounding step");
		};
		let page = |retained: bool, classes: &[&str]| {
			let mut renderer = gfx::Renderer::new(&gpu);
			let mut doc = Document::new();
			assert!(doc.add_sheet("t.css", CSS).is_empty());
			doc.set_viewport(200.0, 120.0, 1.5);
			let body = doc.body();
			let bar = doc.create(Tag::Div);
			doc.add_class(bar, "bar");
			doc.append(body, bar);
			let chip = doc.create(Tag::Div);
			doc.add_class(chip, "chip");
			doc.append(bar, chip);
			if retained {
				doc.set_retention(bar, Retention::FRAGMENT);
			}
			doc.update(0.0);
			doc.scene(&gpu, &mut renderer);
			for class in classes {
				doc.add_class(bar, class);
			}
			doc.update(16.0);
			doc.scene(&gpu, &mut renderer);
			let image = render(&mut doc, &gpu, &mut renderer);
			(image, doc, bar)
		};
		let (inline, ..) = page(false, &[]);
		let (retained, doc, bar) = page(true, &[]);
		alike(&inline, &retained, "band, child shadow and own shadow");
		let full = doc.paint.fragments.borrow()[&bar].full;
		assert!(full.x < 0.0 && full.y < 0.0, "the chip's shadow spills up and left: {full:?}");
		assert!(full.bottom() >= 56.0, "the band hangs 16px below the 40px box: {full:?}");
		// Band pixels below the box (device px at 1.5x): red, not the page.
		let at = |image: &gfx::Image, x: f32, y: f32| {
			let (x, y) = ((x * 1.5) as u32, (y * 1.5) as u32);
			format!("{:?}", image.pixels[(y * image.width + x) as usize])
		};
		assert_ne!(at(&retained, 80.0, 52.0), at(&retained, 80.0, 100.0), "the band shows");

		let (inline, ..) = page(false, &["tall"]);
		let (retained, ..) = page(true, &["tall"]);
		alike(&inline, &retained, "the overflow follows the band as it grows");

		let (inline, ..) = page(false, &["clip"]);
		let (retained, doc, bar) = page(true, &["clip"]);
		alike(&inline, &retained, "clipped where the root clips");
		let n = doc.node(bar);
		let whole = gfx::Rect::new(0.0, 0.0, n.layout.width, n.layout.height);
		assert_eq!(doc.paint.fragments.borrow()[&bar].full, whole, "no overflow past a clip");
	}

	/// A retained strip inside a retained page, its pill animating back
	/// from below the strip: frozen mid-way the strip's recording covers
	/// the pill hanging past its box; once the motion ends there is no
	/// overflow, so the page's kept recording, which drew the strip's larger
	/// canvas, records again. The last frame shows the pill where it rests,
	/// as a page painted afresh does.
	#[test]
	fn a_retained_child_whose_overflow_ends_repaints_the_recording_around_it() {
		let Ok(gpu) = gfx::Gpu::new() else {
			return;
		};
		const CSS: &str = "html,body{margin:0;background:#fff}
			.page{position:absolute;inset:0}
			.strip{position:absolute;left:10px;top:10px;width:120px;height:30px;background:#ddd}
			.pill{position:absolute;left:10px;top:5px;width:40px;height:20px;background:#00f;
				transition:transform 200ms linear,opacity 200ms linear}
			.pill.fly{transform:translateY(40px);opacity:.5}";
		let page = |fly_then_land: bool| {
			let mut renderer = gfx::Renderer::new(&gpu);
			let mut doc = Document::new();
			assert!(doc.add_sheet("t.css", CSS).is_empty());
			doc.set_viewport(160.0, 100.0, 2.0);
			let body = doc.body();
			let outer = doc.create(Tag::Div);
			doc.add_class(outer, "page");
			doc.append(body, outer);
			let strip = doc.create(Tag::Div);
			doc.add_class(strip, "strip");
			doc.append(outer, strip);
			let pill = doc.create(Tag::Div);
			doc.add_class(pill, "pill");
			doc.append(strip, pill);
			doc.set_retention(outer, Retention::FRAGMENT);
			doc.set_retention(strip, Retention::FRAGMENT);
			if fly_then_land {
				doc.add_class(pill, "fly");
			}
			doc.update(0.0);
			doc.scene(&gpu, &mut renderer);
			doc.update(16.0);
			doc.scene(&gpu, &mut renderer);
			if fly_then_land {
				// Lands, the timeline stopped just after: still below.
				doc.remove_class(pill, "fly");
				for _ in 0..3 {
					doc.update(32.0);
					doc.scene(&gpu, &mut renderer);
				}
				// The timeline runs on past the motion's end.
				for t in [100.0, 400.0, 416.0] {
					doc.update(t);
					doc.scene(&gpu, &mut renderer);
				}
			}
			render(&mut doc, &gpu, &mut renderer)
		};
		same(&page(false), &page(true), "the pill rests in the strip");
	}
}
