//! Planning state: replay records, surfaces, spans, clips and backdrop batches.

use super::*;

pub(super) const STROKE_TILE: f32 = 48.0;
/// Smallest stroke tile edge a crowded tile is halved to, device px.
pub(super) const STROKE_MIN_TILE: f32 = 4.0;
/// Guard band around each backdrop atlas slot, in texels of the blur's
/// deepest downsampling level: a region's blur taps reach at most two such
/// texels past its margin, so neighbors never bleed in.
pub(super) const SLOT_GUARD: u32 = 3;
/// Most draws (commands and nested layers) of a layer always planned without
/// a raster of its own (`Canvas::folded`): a larger group keeps its cached
/// raster, which moves and fades without planning its content again, unless
/// its content changes plan after plan (`Canvas::plan_layer`).
pub(super) const FOLD_UNITS: usize = 8;
/// Steps per texel a cached layer raster's phases are told apart by: a
/// raster drawn for one is reused within a step of it, a sixteenth of a
/// texel off at most.
pub(super) const PHASES: f32 = 16.0;
/// Largest total slot area (texels) of one backdrop atlas.
pub(super) const ATLAS_BUDGET: u64 = 4096 * 4096;

/// Plan-wide inputs.
pub(super) struct Cx<'a> {
	pub(super) device: &'a gpu::Device,
	pub(super) scene:  &'a Scene,
	/// The frame's device scale.
	pub(super) scale:  f32,
	/// Canvases of the fragments the scene references (planned already).
	pub(super) frags:  &'a FragViews,
	/// The fragment this canvas draws (references to it draw nothing).
	pub(super) me:     Option<FragmentId>,
}

/// A run of a surface's work: instanced draws, or operations that must run
/// between two of its passes (backdrop filters).
#[derive(Debug)]
pub(super) enum Seg {
	Draws(Vec<Draw>),
	Ops(Vec<Op>),
}

/// Appends draw `range` to `draws`, extending the last draw when compatible;
/// `bounds` (its instances' extent) widens the draw's. Unknown bounds
/// ([`measured`]) stay so: a union would drop their NaNs.
pub(super) fn append_draw(
	draws: &mut Vec<Draw>,
	pipe: Pipe,
	tex: Tex,
	range: Range<u32>,
	bounds: Rect,
) {
	if let Some(last) = draws.last_mut()
		&& last.pipe == pipe
		&& last.range.end == range.start
		&& cfg_select! {
			windows => pipe != Pipe::TextLcd || !last.bounds.intersects(&bounds),
			_ => true,
		}
		&& (last.tex == tex || tex == Tex::Dummy || last.tex == Tex::Dummy)
	{
		last.range.end = range.end;
		if measured(&last.bounds) {
			last.bounds = if measured(&bounds) {
				last.bounds.union(&bounds)
			} else {
				bounds
			};
		}
		if last.tex == Tex::Dummy {
			last.tex = tex;
		}
		return;
	}
	draws.push(Draw { pipe, tex, range, bounds });
}

/// What a plan for `view` depends on of it: equal keys plan the same view.
pub(super) fn view_key(view: &View) -> u64 {
	let mut h = stencil_hash::hasher();
	for v in view.px {
		h.write_u32(v);
	}
	h.write_u32(view.scale.to_bits());
	h.write_u32(view.device.to_bits());
	h.write_u64(hash_of(&view.clear));
	h.write_u64(hash_of(&view.clip));
	if let Some(w) = view.window {
		for v in w.at.into_iter().chain(w.cap) {
			h.write_u32(v);
		}
		#[cfg(windows)]
		h.write_u8(u8::from(w.lcd));
	}
	h.write_u8(u8::from(view.window.is_some()) | (u8::from(view.drawable.is_some()) << 1));
	h.finish()
}

/// The epoch of renderer-wide GPU state a plan's frame data names besides
/// its own arrays, the atlas and the canvases' targets: a replayed plan
/// ([`Replay`]) whose epoch moved is planned again, as its bind groups may
/// name what was replaced: the renderer-wide path store's buffer
/// ([`crate::path::PathStore::epoch`]), which a full store swaps.
pub(super) const fn bind_epoch(sh: &Shared) -> u64 {
	sh.path_store.epoch()
}

/// How `layer` composites besides its raster and where it lands: what of a
/// layer's composite its items' hashes take on.
pub(super) fn composite_look(
	layer: &Layer,
	images: &HashMap<u64, crate::renderer::ImageEntry>,
) -> u64 {
	mix(composite_params(layer, images), filters_hash(&layer.filters, images))
}

/// A layer's opacity as planning reads it (non-finite: none).
pub(super) const fn opacity_of(layer: &Layer) -> f32 {
	if layer.opacity.is_finite() {
		layer.opacity.clamp(0.0, 1.0)
	} else {
		0.0
	}
}

/// What replaying a fragment canvas's last plan takes
/// ([`Canvas::replay_plan`]). A plan that only drew into its persistent
/// frame (from its own draws, rasters already cached and canvases it
/// composites 1:1 at the top level) keeps it; while the recording and the
/// view stay, a frame where only what those canvases show changed, or only
/// the opacity of slotted layers composited at the top level, patches the
/// items and composites the plan recorded for them instead of planning
/// again: all a new plan would change.
#[derive(Debug, Default)]
pub struct Replay {
	/// The last plan can be replayed.
	pub(super) ok:          bool,
	/// [`view_key`] of the view it planned for.
	pub(super) view:        u64,
	/// The atlas epoch its glyph instances were read under.
	pub(super) epoch:       u64,
	/// [`bind_epoch`] when it planned.
	pub(super) binds:       u64,
	/// MSAA samples it planned for.
	pub(super) samples:     u32,
	/// Fragment references composited 1:1 at the top level.
	pub(super) uses:        Vec<FragUse>,
	/// Per item of `uses`: the damage tile of the canvas it stands for.
	pub(super) tiles:       Vec<u32>,
	/// Slotted layers composited at the top level from cached rasters.
	pub(super) sites:       Vec<SlotSite>,
	/// Per item of `sites` but a key item: its hash inside the layer.
	pub(super) hashes:      Vec<u64>,
	/// Unique slots of the recording that drive at least one layer outside
	/// `sites`, with the hash of their value when planned: any change
	/// invalidates replay.
	pub(super) slots:       Vec<(SlotId, u64)>,
	/// Scratch per-slot layer minus site counts used when populating `slots`.
	pub(super) slot_counts: HashMap<SlotId, i32>,
	/// What a replay patched: root items' hashes and composites' opacities
	/// before, restored when it gives up.
	pub(super) undo:        Vec<(usize, u64)>,
	pub(super) undo_comps:  Vec<(usize, f32)>,
	/// The last replay changed composites: its frame data changed.
	pub(crate) patched:     bool,
}

impl Replay {
	/// Starts recording a plan.
	pub(super) fn reset(&mut self) {
		self.ok = true;
		self.uses.clear();
		self.tiles.clear();
		self.sites.clear();
		self.hashes.clear();
		self.slots.clear();
		self.slot_counts.clear();
		self.patched = false;
	}

	/// Records the unique slots from `own_slots` that drive at least one layer
	/// outside [`Self::sites`], with their current value hashes.
	pub(super) fn record_slots(&mut self, own_slots: impl Iterator<Item = SlotId>, slots: &Slots) {
		self.slot_counts.clear();
		for slot in own_slots {
			*self.slot_counts.entry(slot).or_default() += 1;
		}
		if self.slot_counts.is_empty() {
			return;
		}
		for site in &self.sites {
			if let Some(count) = self.slot_counts.get_mut(&site.slot) {
				*count -= 1;
			}
		}
		for (&slot, &diff) in &self.slot_counts {
			if diff != 0 {
				self.slots.push((slot, slots.hash(slot)));
			}
		}
		self.slot_counts.clear();
	}

	/// The last plan cannot be replayed (its frame data is gone, or it drew
	/// more than its frame).
	pub(crate) const fn forget(&mut self) {
		self.ok = false;
	}
}

/// A fragment reference composited 1:1 at the top level ([`Replay`]).
#[derive(Debug)]
pub(super) struct FragUse {
	pub(super) id:    FragmentId,
	/// Its items in the root surface's.
	pub(super) items: Range<usize>,
	/// Their canvas tiles, in [`Replay::tiles`].
	pub(super) tiles: Range<usize>,
	/// What its items' hashes mix in besides the tiles'.
	pub(super) how:   u64,
	/// What it read of the canvas.
	pub(super) seen:  Composited,
}

/// What a reference read of the canvas it composites.
#[derive(Debug, PartialEq)]
pub(super) struct Composited {
	pub(super) generation: u64,
	pub(super) size:       Size,
	pub(super) scale:      f32,
	pub(super) at:         [u32; 2],
	pub(super) px:         [u32; 2],
	pub(super) dims:       [u32; 2],
}

impl Composited {
	pub(super) const fn of(p: &Published) -> Self {
		Self {
			generation: p.generation,
			size:       p.size,
			scale:      p.scale,
			at:         p.at,
			px:         p.px,
			dims:       p.dims,
		}
	}

	/// Whether `other` composites the same way: only its pixels may differ.
	pub(super) fn placed_alike(&self, other: &Self) -> bool {
		self.size == other.size
			&& self.scale == other.scale
			&& self.at == other.at
			&& self.px == other.px
			&& self.dims == other.dims
	}
}

/// A slotted layer composited at the top level from a cached raster
/// ([`Replay`]).
#[derive(Debug)]
pub(super) struct SlotSite {
	pub(super) slot:      SlotId,
	/// Its `PushLayer` command.
	pub(super) cmd:       usize,
	/// Its composite.
	pub(super) comp:      usize,
	/// Its transform as planned (a replay keeps it).
	pub(super) transform: Mat4,
	/// Its opacity as planned or last replayed.
	pub(super) opacity:   f32,
	/// What its items' hashes mix in besides [`composite_look`].
	pub(super) placed:    u64,
	/// The clip chain's hash around it.
	pub(super) clip:      u64,
	/// The raster key its first item hashes, when it tracks its whole output.
	pub(super) key:       Option<u64>,
	/// Its items in the root surface's.
	pub(super) items:     Range<usize>,
	/// Their hashes inside the layer, in [`Replay::hashes`].
	pub(super) hashes:    Range<usize>,
}

/// A fragment canvas's top-level leaf commands (drawing on its root surface
/// outside any layer) as its last plan drew them, by key: the command's
/// content hash (absolute at the top level) mixed with its clip chain's. A
/// plan for the same view that meets a known key meets a command drawing
/// the same pixels with the same item, so it defers it
/// ([`Canvas::defer`]): the item stands for it in the damage, and it is
/// planned, among the others in paint order, only when the damage reaches
/// it ([`Canvas::plan_deferred`]).
#[derive(Debug, Default)]
pub struct Leaves {
	/// The last plan's leaves with their items (`None`: drew nothing).
	pub(super) prev:        HashMap<u64, Option<(Rect, u64)>>,
	/// This plan's.
	pub(super) cur:         HashMap<u64, Option<(Rect, u64)>>,
	/// [`view_key`] of the view `cur` was planned for.
	pub(super) view:        Option<u64>,
	/// This plan records its leaves: a fragment canvas planning into its
	/// persistent frame.
	pub(super) track:       bool,
	/// This plan defers the leaves `prev` holds.
	pub(super) on:          bool,
	/// The leaves deferred so far, in paint order.
	pub(super) deferred:    Vec<Deferred>,
	/// Clip stacks deferred leaves draw under; this plan's are the first
	/// `clips_used`.
	pub(super) clips:       Vec<Vec<ClipEntry>>,
	pub(super) clips_used:  usize,
	/// The empty draw segment pushed after the last deferral, which draws
	/// planned since go to: a deferral meeting it still empty shares the
	/// last one's segment.
	pub(super) fresh:       Option<usize>,
	/// Segments and draws a deferred leaf plans into.
	pub(super) segs:        Vec<Seg>,
	pub(super) draws:       Vec<Draw>,
	/// Bounds of the deferred leaves this plan left out: a replay of it
	/// whose damage reaches one plans instead ([`Canvas::replay_plan`]).
	pub(super) kept_bounds: Vec<Rect>,
	/// Top-level leaves this plan planned while walking.
	pub(crate) walked:      u32,
	/// Deferred leaves planned because the damage reaches them.
	pub(crate) redrawn:     u32,
	/// Deferred leaves left out: the damage reaches none of their pixels.
	pub(crate) kept:        u32,
	/// Plans every leaf while walking (tests compare both ways).
	#[cfg(test)]
	pub(crate) whole:       bool,
}

impl Leaves {
	/// Whether this plan left leaves undrawn that the frame still shows.
	pub(crate) const fn keeps(&self) -> bool {
		!self.kept_bounds.is_empty()
	}

	/// Starts a plan, recording leaves when `track`.
	pub(super) fn begin(&mut self, track: bool) {
		std::mem::swap(&mut self.prev, &mut self.cur);
		self.cur.clear();
		if !track {
			self.prev.clear();
			self.view = None;
		}
		self.track = track;
		self.on = false;
		self.deferred.clear();
		self.kept_bounds.clear();
		self.clips_used = 0;
		self.fresh = None;
		self.walked = 0;
		self.redrawn = 0;
		self.kept = 0;
	}
}

/// A deferred leaf ([`Leaves`]).
#[derive(Debug)]
pub(super) struct Deferred {
	/// Its command.
	pub(super) at:         usize,
	/// Its key.
	pub(super) key:        u64,
	/// Its item's bounds.
	pub(super) bounds:     Rect,
	/// The root surface's draw segment its draws join, in order.
	pub(super) seg:        usize,
	/// Its clip stack, in [`Leaves::clips`].
	pub(super) clips:      usize,
	/// Opaque coverage before this leaf in paint order.
	#[cfg(windows)]
	pub(super) lcd_opaque: Option<Rect>,
}

/// Runs in planning order. A changed command, position or atlas epoch is
/// a miss, never a reason to search the command stream or rebuild a map.
#[derive(Debug, Default)]
pub struct GlyphRuns {
	pub(super) entries:    Vec<Option<GlyphRun>>,
	pub(super) cursor:     usize,
	/// Exact per-level elision inputs and GPU indices for runs crossing a
	/// clip edge. Adjacent runs under the same stack share its snapshot.
	pub(super) clips:      Vec<(u32, Option<Span>)>,
	pub(super) prev_clips: Vec<(u32, Option<Span>)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GlyphRunKey {
	pub(super) content:   u64,
	pub(super) placement: [u32; 7],
	/// The opaque backing within which its glyphs took subpixel variants.
	#[cfg(windows)]
	pub(super) subpixel:  Option<[u32; 4]>,
}

#[derive(Debug)]
pub(super) enum GlyphWrites {
	Uniform { clip: u32, paint: u32 },
	Mixed { stack: Range<usize>, paint: u32 },
}

/// A planned glyph run's instances, kept for reuse by the next plan's
/// identical run (`Canvas::glyph_run`).
#[derive(Debug)]
pub(super) struct GlyphRun {
	pub(super) key:     GlyphRunKey,
	/// Its dense instance range in the plan buffer.
	pub(super) prims:   Range<u32>,
	/// Bounds of the emitted glyphs.
	pub(super) bounds:  Option<Rect>,
	/// Atlas epoch its slots were read under.
	pub(super) epoch:   u64,
	/// Extent of the emitted glyphs' quads (`None` without any).
	pub(super) span:    Option<Span>,
	/// Which GPU data indices its instances already hold.
	pub(super) wrote:   GlyphWrites,
	/// Visible rect this entry was planned for when clipped or culled.
	pub(super) vis:     Rect,
	/// Whether any glyph in the run was culled by `vis` (so `prims` only
	/// holds the visible subset).
	pub(super) clipped: bool,
	/// Unclipped span of all valid glyphs in the run, retained when culled
	/// offscreen so subsequent offscreen frames stay O(1).
	pub(super) full:    Option<Span>,
	/// Whether it holds subpixel (`ClearType`) glyphs, which component-alpha
	/// text draws (`Canvas::draw_glyphs`).
	pub(super) lcd:     bool,
}

/// The extent of some quads as a clip's interior test reads it: their least
/// left and top, and the greatest right and bottom (each quad's `x + w` and
/// `y + h`, as `f32` adds them). Every one of the quads lies inside an
/// interior exactly when the span does, so one test answers for a whole
/// glyph run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Span {
	pub(super) lo: Vec2,
	pub(super) hi: Vec2,
}

impl Span {
	/// The span of one quad.
	pub(super) fn of(quad: &Rect) -> Self {
		Self { lo: quad.origin(), hi: quad.max() }
	}

	/// This span grown to hold `quad` too.
	pub(super) fn with(self, quad: &Rect) -> Self {
		let quad = Self::of(quad);
		Self { lo: self.lo.min(quad.lo), hi: self.hi.max(quad.hi) }
	}

	/// Whether every quad in this span lies within non-empty `vis`.
	pub(super) fn inside(self, vis: &Rect) -> bool {
		!vis.is_empty() && self.lo.cmpge(vis.origin()).all() && self.hi.cmple(vis.max()).all()
	}

	/// Whether every quad in this span is disjoint from non-empty `vis`.
	pub(super) fn disjoint(self, vis: &Rect) -> bool {
		!vis.is_empty() && (self.hi.cmple(vis.origin()).any() || self.lo.cmpge(vis.max()).any())
	}
}

/// A backdrop filter result to recompute, waiting in its surface's batch.
pub(super) struct BackdropJob {
	/// Result key in `Canvas::backdrops`.
	pub(super) key:          u64,
	/// Region read, device px of the parent target: `[x, y, w, h]`.
	pub(super) region:       [u32; 4],
	/// Mirrored margin around the region, texels.
	pub(super) margin:       u32,
	/// Filtered extent (region plus margins).
	pub(super) ext:          [u32; 2],
	/// Parent device px of the result's texel 0.
	pub(super) tex_origin:   Vec2,
	/// The punch and the composite sampling the result (`Canvas::comps`),
	/// pointed at its atlas slot once packed.
	pub(super) comps:        Range<usize>,
	/// Glass seeding its raster with the result: the raster's draw of it,
	/// pointed at the slot like `comps`.
	pub(super) seed:         Option<(usize, SeedSpace)>,
	/// In a see-through parent, the draws composing what lies under the
	/// region (parent logical px); `None` reads the parent's target.
	pub(super) draws:        Option<Vec<Draw>>,
	/// Lens placement (displacement filters).
	pub(super) space:        DispSpace,
	/// The region's geometry when its filters hold glass.
	pub(super) glass:        Option<GlassShape>,
	/// How far past `region` (texels per axis) the result is sampled;
	/// `None`: anywhere in its slot.
	pub(super) reach:        Option<[u32; 2]>,
	/// The layer's backdrop sense request, reduced where the batch runs.
	pub(super) sense:        Option<Ticket>,
	/// Unfiltered sense request in parent texels `[x0, y0, x1, y1]`.
	pub(super) sense_region: [u32; 4],
	/// Vibrant ink reading the result: the `fmode::VIBRANT` pass and the
	/// index of its parameters in `bufs.fparams`, whose backdrop placement
	/// (`v2`, `v3`) is filled in once the batch is packed; the pass runs
	/// right after the batch's.
	pub(super) vibrant:      Option<(usize, Op)>,
}

/// Where seeded glass's local px lie in its parent: local px `p` lands at
/// parent device px `p·scale + shift`.
#[derive(Clone, Copy, Debug)]
pub(super) struct SeedSpace {
	pub(super) scale: Vec2,
	pub(super) shift: Vec2,
}

impl SeedSpace {
	/// `rect` (parent device px) in the glass's local px.
	pub(super) fn local(self, rect: Rect) -> Rect {
		let origin = (rect.origin() - self.shift) / self.scale;
		Rect::new(origin.x, origin.y, rect.w / self.scale.x, rect.h / self.scale.y)
	}
}

impl BackdropJob {
	/// The texels of its filtered extent that are sampled, `[x, y, w, h]`:
	/// the region and `reach` around it. All of it where the extent was cut
	/// to fit a texture and holds none of those.
	pub(super) fn sampled(&self) -> [u32; 4] {
		let whole = [0, 0, self.ext[0], self.ext[1]];
		let Some(reach) = self.reach else {
			return whole;
		};
		let [(x, w), (y, h)] = [0, 1].map(|i| {
			let lo = self.margin.saturating_sub(reach[i]).min(self.ext[i]);
			let hi = (self.margin + self.region[i + 2])
				.saturating_add(reach[i])
				.min(self.ext[i]);
			(lo, hi - lo)
		});
		if w == 0 || h == 0 {
			whole
		} else {
			[x, y, w, h]
		}
	}
}

/// Backdrop jobs sharing one filter chain, filtered together in one atlas.
pub(super) struct BackdropGroup {
	/// Hash of the filter chain; `None` for a job that shares with no other
	/// (a displacement is placed per layer, a huge region fills an atlas).
	pub(super) sig:     Option<u64>,
	pub(super) filters: Vec<Filter>,
	/// Id of the atlas the results land in (`Tex::Backdrop`).
	pub(super) atlas:   u64,
	/// The results are read as they are (vibrant ink): with no filter the
	/// regions are still extracted into the atlas, not only sensed.
	pub(super) keep:    bool,
	/// Slot alignment and guard band, texels ([`slot_spacing`]).
	pub(super) align:   u32,
	pub(super) guard:   u32,
	/// Total slot area so far.
	pub(super) area:    u64,
	pub(super) jobs:    Vec<BackdropJob>,
}

/// A surface's backdrop recomputation deferred so several layers share
/// passes. Its work runs at segment `seg` (where the first job was met): a
/// job may join while nothing drawn since then can show through its region.
pub(super) struct BackdropBatch {
	/// Placeholder `Seg::Ops` receiving the batch's passes.
	pub(super) seg:    usize,
	/// Surface items recorded before the batch (a parent that reads its own
	/// target conflicts with anything drawn after).
	pub(super) mark:   usize,
	/// In a see-through parent, footprints (parent logical px) of draws
	/// whose textures are produced after `seg`: the batch's own composites
	/// and see-through children.
	pub(super) late:   Vec<Rect>,
	pub(super) groups: Vec<BackdropGroup>,
}

/// A surface on the planning stack, for backdrops that see through
/// transform-only layers (CSS backdrop roots: only opacity, filters, masks,
/// blend modes and backdrop filters isolate a layer's backdrop).
#[derive(Clone, Copy, Debug)]
pub struct ChainSurf {
	/// Render target.
	pub(super) target:      Tex,
	/// Logical origin.
	pub(super) origin:      Vec2,
	/// Extent in device px.
	pub(super) extent:      [u32; 2],
	/// Texels per logical px.
	pub(super) scale:       f32,
	/// Local px to the parent surface's px.
	pub(super) to_parent:   Mat4,
	/// Whether backdrops inside see the parent's content too.
	pub(super) see_through: bool,
	/// Origin its items' hashes are relative to ([`crate::damage::anchor`]).
	pub(super) anchor:      Vec2,
}

/// Whether `layer` leaves its backdrop root to an ancestor (it only moves
/// or clips content).
pub(super) fn see_through(layer: &Layer) -> bool {
	match layer.backdrop_scope {
		crate::BackdropScope::Inherit => true,
		crate::BackdropScope::Isolate => false,
		crate::BackdropScope::Auto => {
			layer.opacity >= 1.0
				&& layer.filters.is_empty()
				&& layer.backdrop.is_empty()
				&& layer.mask.is_none()
				&& layer.blend == BlendMode::Normal
				&& layer.vibrancy.is_none()
		},
	}
}

/// One level of a surface's clip stack: the rounded rect covering the chain
/// so far (see [`intersect_rounded`]), its data index and the chain's hash.
/// A level's record links to the one below it, so the stack is the chain
/// the shader's clip walk follows from its top.
#[derive(Clone, Debug)]
pub(super) struct ClipEntry {
	pub(super) rect:     Rect,
	pub(super) radii:    Radii,
	pub(super) data:     u32,
	pub(super) hash:     u64,
	/// A rounded rect's fully covered interior as edges (empty when they
	/// cross): its rect inset by its largest corner radius and the
	/// antialiasing reach of its surface (`Canvas::clip_pad`), computed once
	/// as the level is pushed. `None` for a path or `ShapeSet` clip.
	pub(super) inner:    Option<Span>,
	/// This level and every one below it are rounded rects.
	pub(super) pathless: bool,
}

impl ClipEntry {
	/// A rounded-rect level whose record holds the rows `rect`, `r0`, `r1`
	/// at `data`; `pad` is the antialiasing reach on its surface and
	/// `pathless` whether the levels below are rounded rects too.
	pub(super) fn rounded(
		(rect, radii): (Rect, Radii),
		data: u32,
		hash: u64,
		pad: f32,
		pathless: bool,
	) -> Self {
		let radius = [radii.tl, radii.tr, radii.br, radii.bl]
			.into_iter()
			.fold(0.0_f32, |m, c| m.max(c.max_element()));
		let inset = radius + pad;
		let inner = Span { lo: rect.origin() + inset, hi: rect.max() - inset };
		Self { rect, radii, data, hash, inner: Some(inner), pathless }
	}

	/// A path or `ShapeSet` level over `rect`, which every draw keeps.
	pub(super) const fn curved(rect: Rect, data: u32, hash: u64) -> Self {
		Self { rect, radii: Radii::ZERO, data, hash, inner: None, pathless: false }
	}
}

/// How many levels of the clip stack `clips` a draw spanning `span` keeps,
/// and whether every quad within `span` keeps as many. From the top, a
/// level is dropped only when its fully covered interior contains the whole
/// span, keeping the antialiased edge and rounded corners out of that
/// interior; paths and `ShapeSet`s stay on the ordinary clip walk. Not
/// settled where the span crosses the edge of the top level kept: a quad
/// within it may still drop that level (asked of those levels alone).
pub(super) fn kept_clips(clips: &[ClipEntry], span: &Span) -> (usize, bool) {
	for (below, clip) in clips.iter().enumerate().rev() {
		let Some(inner) = clip.inner else {
			return (below + 1, true);
		};
		if !(span.lo.cmpge(inner.lo).all() && span.hi.cmple(inner.hi).all()) {
			return (below + 1, false);
		}
	}
	(0, true)
}

/// Data index of the top of the first `kept` levels of `clips` (`NONE`
/// without any): the clip a draw keeping them carries.
pub(super) fn clip_index(clips: &[ClipEntry], kept: usize) -> u32 {
	kept.checked_sub(1).map_or(NONE, |top| clips[top].data)
}

/// A `u32` link in the mixed-type GPU row stream, never a numeric float.
pub(super) const fn row_bits(row: u32) -> f32 {
	f32::from_bits(row)
}

/// Whether the first `kept` levels of `clips` are all rounded rects: they
/// need neither retained-path coverage nor `ShapeSet`s.
pub(super) fn clips_pathless(clips: &[ClipEntry], kept: usize) -> bool {
	kept.checked_sub(1).is_none_or(|top| clips[top].pathless)
}

/// A render target being planned (the root or a layer).
pub(super) struct Surf {
	pub(super) target:        Tex,
	pub(super) origin:        Vec2,
	pub(super) extent:        [u32; 2],
	/// Texels per logical px of the render target.
	pub(super) scale:         f32,
	/// Exact quads can replace analytic coverage on this pixel grid.
	pub(super) single_sample: bool,
	/// Density at which the producer's glyph keys and bearings were baked.
	pub(super) glyph_scale:   f32,
	pub(super) bounds:        Rect,
	pub(super) globals:       u32,
	pub(super) clear:         PremulRgba,
	/// Whether this surface reaches the display without resampling.
	#[cfg(windows)]
	pub(super) lcd:           bool,
	/// One region already known to be opaque, for component-alpha text.
	#[cfg(windows)]
	pub(super) lcd_opaque:    Option<Rect>,
	/// Clip stack; each entry is the intersection of the whole chain.
	pub(super) clips:         Vec<ClipEntry>,
	pub(super) segs:          Vec<Seg>,
	/// Index into `Canvas::items` (the chain depth), `usize::MAX` for
	/// scratch surfaces that record no items.
	pub(super) depth:         usize,
	/// Bounds of what the current command drew so far.
	pub(super) pending:       Option<Rect>,
	/// Origin the scene's command hashes are relative to here
	/// ([`crate::damage::anchor`]; the root's is zero), in this surface's px.
	pub(super) anchor:        Vec2,
	/// What moves the scene's local px into this surface's px: minus the
	/// [`rebase`] of a layer's raster origin, zero elsewhere.
	pub(super) offset:        Vec2,
	/// Phase of a layer's raster grid ([`super::geom::LayerGeom::phase`]),
	/// zero elsewhere: a layer inside without a grid of its own snaps onto
	/// these texels from the same phase.
	pub(super) phase:         Vec2,
	/// A see-through layer's surface (its backdrop work can run up front).
	pub(super) through:       bool,
	/// A destination-reading blend has written this surface. A backdrop
	/// filter must read its pixels, not just replay its instanced draws.
	pub(super) blended:       bool,
	/// Cleared to an opaque color, and nothing drawn since can have lowered a
	/// pixel's alpha.
	pub(super) opaque_pixels: bool,
	/// Backdrop recomputation waiting to be flushed.
	pub(super) batch:         Option<BackdropBatch>,
	/// The current command left glyphs out for want of atlas room.
	pub(super) missing:       bool,
	/// Opacity of the layers folded into this surface around the current
	/// command (`Canvas::plan_folded`), which what it draws takes on: 1
	/// outside any.
	pub(super) alpha:         f32,
}

impl Surf {
	/// Both ends of each axis fall exactly on the target's device pixel grid.
	pub(super) fn pixel_aligned(&self, rect: Rect) -> bool {
		let lo = (rect.origin() - self.origin) * self.scale;
		let hi = (rect.max() - self.origin) * self.scale;
		lo.fract() == Vec2::ZERO && hi.fract() == Vec2::ZERO
	}

	/// [`Self::pixel_aligned`] within 2e-3 device px: `n / scale * scale`
	/// misses `n` by a rounding at scales like 3. Bilinear reads that far off
	/// their texel centers change by less than half of an 8-bit step.
	pub(super) fn near_pixel_aligned(&self, rect: Rect) -> bool {
		let lo = (rect.origin() - self.origin) * self.scale;
		let hi = (rect.max() - self.origin) * self.scale;
		(lo - lo.round()).abs().cmple(Vec2::splat(2e-3)).all()
			&& (hi - hi.round()).abs().cmple(Vec2::splat(2e-3)).all()
	}

	/// An identity-filter raster can disappear only if its resolved pixels land
	/// 1:1 and its parent's clip doesn't apply partial coverage to the group.
	/// Clipping each overlapping child separately would darken that edge.
	pub(super) fn can_inline_filtered(&self, rect: Rect, scale: f32) -> bool {
		if !self.single_sample || self.scale != scale || !self.pixel_aligned(rect) {
			return false;
		}
		let (kept, _) = kept_clips(&self.clips, &Span::of(&rect));
		self.clips[..kept]
			.iter()
			.all(|clip| clip.pathless && clip.radii.is_zero() && self.pixel_aligned(clip.rect))
	}

	/// Logical rect that can still receive pixels (bounds ∩ clip).
	pub(super) fn visible(&self) -> Rect {
		self
			.clips
			.last()
			.map_or(self.bounds, |c| c.rect.intersect(&self.bounds))
	}

	pub(super) fn clip_idx(&self) -> u32 {
		self.clips.last().map_or(NONE, |c| c.data)
	}

	pub(super) fn clip_hash(&self) -> u64 {
		self.clips.last().map_or_default(|c| c.hash)
	}

	/// Grows the current command's drawn bounds.
	pub(super) fn touch(&mut self, r: Rect) {
		self.pending = Some(self.pending.map_or(r, |p| p.union(&r)));
	}

	pub(super) fn packed_clip(&self) -> f32 {
		row_bits(self.clip_idx())
	}

	/// Appends instances, extending the last draw when compatible.
	pub(super) fn add_draw(&mut self, pipe: Pipe, tex: Tex, range: Range<u32>, bounds: Rect) {
		if !matches!(self.segs.last(), Some(Seg::Draws(_))) {
			self.segs.push(Seg::Draws(Vec::new()));
		}
		if let Some(Seg::Draws(draws)) = self.segs.last_mut() {
			append_draw(draws, pipe, tex, range, bounds);
		}
	}
}

/// Where a displacement pass lives relative to the map's local space.
#[derive(Clone, Copy)]
pub(super) struct DispSpace {
	/// Parent logical -> local linear part (columns).
	pub(super) inv:        Mat2,
	/// Parent logical -> local translation.
	pub(super) t:          Vec2,
	/// Local -> parent logical linear part (columns).
	pub(super) fwd:        Mat2,
	/// Exact z=0-plane homographies for analytic spatial filters.
	pub(super) project:    Mat3,
	pub(super) unproject:  Mat3,
	/// Rect the map is stretched over (local).
	pub(super) map:        Rect,
	/// Logical origin of the surface the filtered texture belongs to.
	pub(super) origin:     Vec2,
	/// Device px of the filtered texture's texel 0 in that surface.
	pub(super) tex_origin: Vec2,
	/// Texel of the filter input's texture that holds the filtered
	/// texture's texel 0: nonzero only when a spatial filter with an area
	/// ([`crate::Spatial::area`]) reads a crop of a larger texture (a
	/// fragment canvas) in place.
	pub(super) src_at:     Vec2,
}

impl DispSpace {
	/// Space for a layer's own filters: local px are the surface's logical px.
	pub(super) const fn identity(map: Rect, origin: Vec2) -> Self {
		Self {
			inv: Mat2::IDENTITY,
			t: Vec2::ZERO,
			fwd: Mat2::IDENTITY,
			project: Mat3::IDENTITY,
			unproject: Mat3::IDENTITY,
			map,
			origin,
			tex_origin: Vec2::ZERO,
			src_at: Vec2::splat(0.0),
		}
	}

	/// Space for a backdrop under `m`. Legacy map displacement uses the
	/// affine part; analytic spatial effects use the exact plane homography.
	pub(super) fn from_transform(m: &Mat4, map: Rect, origin: Vec2, tex_origin: Vec2) -> Self {
		let fwd = Mat2::from_cols(m.x_axis.truncate().truncate(), m.y_axis.truncate().truncate());
		let inv = if fwd.determinant().abs() > 1e-8 {
			fwd.inverse()
		} else {
			Mat2::IDENTITY
		};
		let t = -(inv * m.w_axis.truncate().truncate());
		let project = Mat3::from_cols(
			Vec3::new(m.x_axis.x, m.x_axis.y, m.x_axis.w),
			Vec3::new(m.y_axis.x, m.y_axis.y, m.y_axis.w),
			Vec3::new(m.w_axis.x, m.w_axis.y, m.w_axis.w),
		);
		let unproject = if project.determinant().abs() > 1e-8 {
			project.inverse()
		} else {
			Mat3::IDENTITY
		};
		Self { inv, t, fwd, project, unproject, map, origin, tex_origin, src_at: Vec2::splat(0.0) }
	}

	/// Writes the plane mapping a spatial pass reads (`filter_spatial.wgsl`)
	/// into `p`, for a target of extent `ext` at `scale` device px per
	/// logical px: `v0..v3`, `v5`, `v6` and `v8..v13` (`v1.zw` zero).
	pub(super) fn write(&self, p: &mut FParams, scale: f32, ext: [u32; 2]) {
		p.v[0] = self.inv.to_cols_array();
		p.v[1] = [self.t.x, self.t.y, 0.0, 0.0];
		p.v[2] = self.fwd.to_cols_array();
		p.v[3] = self.map.to_array();
		p.v[5] = [self.tex_origin[0], self.tex_origin[1], scale, 0.0];
		p.v[6] = [self.origin[0], self.origin[1], ext[0] as f32, ext[1] as f32];
		for (row, column) in p.v[8..11].iter_mut().zip(self.unproject.to_cols_array_2d()) {
			*row = [column[0], column[1], column[2], 0.0];
		}
		for (row, column) in p.v[11..14].iter_mut().zip(self.project.to_cols_array_2d()) {
			*row = [column[0], column[1], column[2], 0.0];
		}
	}
}

/// A registered filter's passes as planned ([`Canvas::custom_filter`]).
pub(super) struct CustomPass<'a> {
	pub(super) kind:   FilterKind,
	pub(super) params: &'a [[f32; 4]],
	/// Data row of the filter's shape ([`NONE`] without one).
	pub(super) row:    u32,
	/// `FParams::flags`: bit 0 clamps to the used extent, bit 1 marks an
	/// A8 `aux`.
	pub(super) flags:  u32,
	/// A spatial kind's plane mapping, and whether its first pass reads the
	/// filter input (so a crop of it in place, from `src_at`).
	pub(super) space:  Option<(&'a DispSpace, bool)>,
}

/// Bounding box of non-empty damage rects `[x, y, w, h]`.
pub(super) fn rects_union(rects: &[[u32; 4]]) -> Option<[u32; 4]> {
	let &[x0, y0, w0, h0] = rects.first()?;
	let (mut x, mut y, mut r, mut b) = (x0, y0, x0 + w0, y0 + h0);
	for &[rx, ry, rw, rh] in &rects[1..] {
		x = x.min(rx);
		y = y.min(ry);
		r = r.max(rx + rw);
		b = b.max(ry + rh);
	}
	Some([x, y, r - x, b - y])
}

/// Appends the passes of a surface drawing `segs` into `target`: one pass
/// per draw segment, the work of op segments between them. An op segment
/// that neither touches the target nor overwrites a texture the pass
/// before it draws runs before that pass instead, and the draws after it
/// join the pass (the same commands in the same order per damage rect,
/// which are disjoint, without ending the pass). The target's clear rides
/// on its first drawing pass, and gets a pass of its own only before an op
/// that touches the target or, with nothing drawn, at the end (a recycled
/// target holds stale pixels). A pass that neither clears nor draws is not
/// emitted.
pub(super) fn emit_segs(
	out: &mut Vec<Op>,
	target: Tex,
	extent: [u32; 2],
	globals: u32,
	clear: PremulRgba,
	segs: Vec<Seg>,
) {
	let mut cleared = false;
	// The last drawing pass, held off `out` so hoistable op segments append
	// directly before it without shifting elements.
	let mut open: Option<Op> = None;
	for seg in segs {
		match seg {
			Seg::Draws(draws) => {
				if draws.is_empty() {
					continue;
				}
				if let Some(Op::Pass { draws: drawn, .. }) = open.as_mut() {
					drawn.extend(draws);
					continue;
				}
				open = Some(Op::Pass {
					target,
					extent,
					globals,
					clear: (!cleared).then_some(clear),
					draws,
				});
				cleared = true;
			},
			Seg::Ops(ops) => {
				if let Some(Op::Pass { draws: drawn, .. }) = open.as_ref()
					&& !ops
						.iter()
						.any(|op| op_touches(op, target) || overwrites(op, drawn))
				{
					// Appended directly before the held open pass, which stays last.
					out.extend(ops);
					continue;
				}
				if let Some(pass) = open.take() {
					out.push(pass);
				}
				if !cleared && ops.iter().any(|op| op_touches(op, target)) {
					out.push(Op::Pass {
						target,
						extent,
						globals,
						clear: Some(clear),
						draws: Vec::new(),
					});
					cleared = true;
				}
				out.extend(ops);
			},
		}
	}
	if let Some(pass) = open.take() {
		out.push(pass);
	}
	if !cleared {
		out.push(Op::Pass { target, extent, globals, clear: Some(clear), draws: Vec::new() });
	}
}

/// Whether `op` writes a texture one of `draws` reads.
pub(super) fn overwrites(op: &Op, draws: &[Draw]) -> bool {
	let written = match op {
		Op::Pass { target, .. }
		| Op::Blend { target, .. }
		| Op::Filter { target, .. }
		| Op::Graph { target, .. }
		| Op::Compose { target, .. }
		| Op::Extract { target, .. }
		| Op::Glass { target, .. } => *target,
		Op::Copy { dst, .. } => *dst,
	};
	draws.iter().any(|d| d.tex == written)
}

/// Whether `op` reads or writes `t`.
pub(super) fn op_touches(op: &Op, t: Tex) -> bool {
	let drawn = |draws: &[Draw]| draws.iter().any(|d| d.tex == t);
	match op {
		Op::Pass { target, draws, .. } => *target == t || drawn(draws),
		Op::Blend { target, scratch, source, .. } => [*target, *scratch, *source].contains(&t),
		Op::Filter { target, src, aux, .. }
		| Op::Graph { target, src, aux, .. }
		| Op::Glass { target, src, aux, .. } => [*target, *src, *aux].contains(&t),
		Op::Copy { src, dst, .. } => *src == t || *dst == t,
		Op::Compose { target, slots, .. } => *target == t || slots.iter().any(|s| drawn(&s.draws)),
		Op::Extract { target, src, .. } => *target == t || *src == t,
	}
}
