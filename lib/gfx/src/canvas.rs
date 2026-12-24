//! Per-target render state. A [`Canvas`] owns a persistent frame target with
//! its damage tiles, the per-frame arrays planning fills (instances, data,
//! uniforms, ops), its target pool, layer cache and backdrop results, and
//! encodes what it planned. The window draws the root canvas, every side
//! render a scratch canvas of its size, and every [`Fragment`] a canvas of its
//! own ([`Fragments`]), planned only when the fragment changed and kept warm
//! while no frame draws it, within a byte budget and an age
//! ([`Fragments::end_frame`]).
//! Scene traversal (`Canvas::plan`) lives in `plan.rs`.
//!
//! Threading. A frame starts with a serial prepass on the caller's thread
//! ([`Shared::begin_frame`], then [`Canvas::prepare`] for every canvas that
//! plans: place glyphs in the atlas through the `GlyphSource`, reusing the
//! placement for unchanged recordings). Read-only frames compute content
//! hashes on the planning threads; frames with shared-state writers freeze
//! hashes before the first writer. Planning reads the shared state only
//! ([`Access::Read`]), except in canvases drawing deferred rasters or render
//! nodes, which upload while planning and so plan on the caller's thread with
//! [`Access::Write`]. Fragment canvases plan by dependency level, every
//! canvas after the canvases it draws ([`Schedule`]; one scheduled only
//! because those plan is dropped when they show nothing new,
//! [`Fragments::settle`]); each plans, uploads (into its own streams,
//! [`gpu::Stream`]) and records. When its read-only canvases have enough
//! estimated work to share, contiguous batches go to dedicated interactive
//! planning threads ([`Planners`], parked between jobs) while the caller
//! renders the last batch. Recorders go out in level order regardless of
//! completion order. Otherwise, and always on wasm32 and without
//! [`gpu::Caps::parallel_recording`],
//! canvases render in turn on the caller's thread. Canvases rendered on the
//! caller's thread record into one shared recorder, which the root (or
//! scratch) canvas then continues ([`Rendered::open`]), so a frame without
//! workers submits one recorder of passes; it is set aside early only
//! before a level's worker recorders, which must follow the levels below in
//! submission ([`Rendered::cut`]). Recording writes the API's own commands
//! where the API allows, so nothing is replayed when a frame is submitted.
//! The renderer's courier thread ([`Courier`]) submits the passes of a
//! window frame whose final pass waits for a drawable
//! ([`Fragments::submit_ahead`]) and, on Android and macOS, the whole
//! window frame including its final pass, presenting its drawable with it
//! ([`Fragments::show_ahead`]); nothing that must follow them in
//! submission happens before [`Fragments::land`]. A plan writes its arrays
//! straight into its canvas's streams, which the GPU reads in place where
//! it can: frames record no copies for them, and a canvas whose plan
//! encodes nothing writes nothing. Planning jobs own
//! what they touch: the canvas (moved in and back), the recording (`Arc`), the
//! shared state and the published fragment targets (`Arc`s they drop
//! before reporting, so the caller then has the shared state to itself
//! again). The caller can plan the root during a parallel level when it
//! reads no fragment targets and no canvas writes shared state; otherwise
//! it plans the root last. The frame submits every recorder in children-first
//! order, the shared one last (which a window frame's final pass into its
//! drawable joins, [`crate::Renderer::present`]). Canvases share nothing
//! mutable while planning but the [`Recycler`] (below), whose targets every use
//! clears, so the output does not depend on which thread planned what.
//!
//! Targets. Each canvas plans with its own pool of [`Shared::bucket`]-sized
//! targets (`Tex::Pool` slots, layer cache rasters, backdrop atlases and
//! its frame target, whose bucket holds the used extent so a small resize
//! allocates nothing). A pool miss takes from the renderer-wide
//! [`Recycler`] before creating a texture; the recycler is fed only between
//! frames, after the frame's work was submitted: pool targets idle for
//! [`POOL_FRAMES`], frame targets a canvas outgrew and every target of a
//! dropped canvas. So free textures move between canvases, and none is
//! handed to another canvas while an operation of its frame may name it.
//!
//! Hoisting. A window frame need not composite its top-level fragments at
//! all: where its scene, from its first reference on, only clips and
//! references, the frame's final pass into its drawable (copying the
//! frame's canvas, or drawing it there) draws their canvases over the
//! frame's own ([`Hoisting`], [`Piece`]), or over its clear when that canvas
//! drew nothing ([`Canvas::blank`]), and fragments that only place other
//! fragments need no canvas.
//!
//! Windows. A fragment canvas rasters only the part of its recording that
//! shows ([`window_of`]), never its full extent: the frame target holds a
//! window of the full raster, on whole damage tiles from its top-left and
//! [`WINDOW_MARGIN`] past what the frame's references show of it (their
//! clips' bounds, mapped into the fragment, [`crate::plan::fragment_refs`]),
//! and the canvas plans its recording with the window's top-left as its
//! root surface's origin, so everything outside is culled. The window stays
//! while it holds what shows and is not far larger, so a reference scrolled
//! by less than the margin plans nothing; a window that moves (or shrinks)
//! at the same raster scale keeps what it still holds (scroll reuse,
//! [`Canvas::ensure_frame`]): it clears the other target of a retained pair,
//! copies the shared texels over and carries their tile hashes along
//! ([`moved_tiles`]). Only the newly shown tiles redraw; when those are
//! most of the window it redraws whole instead and copies nothing
//! ([`crate::damage::whole_if_most`]). The targets are sized for the window
//! the references' clips allow ([`Window::cap`]), so a moving window
//! allocates nothing once the pair is ready. Parents composite the window
//! where it lies ([`Published::at`]). Side renders (captures, thumbnails)
//! share the canvases and plan them for what they show: a reference wholly
//! inside a capture gets the whole fragment.

use std::{
	collections::VecDeque,
	ops::Range,
	sync::{Arc, Weak},
	time::Duration,
};

use parking_lot::Mutex;
#[cfg(native)]
use parking_lot::{Condvar, MutexGuard};
use smallvec::SmallVec;
use stencil_color::Rgba;
use stencil_hash::{HashMap, HashSet};
#[cfg(native)]
use stencil_thread::Qos;
use web_time::Instant;

#[cfg(windows)]
use crate::damage::mix;
use crate::{
	Gpu, Rect, RenderOptions,
	atlas::{Atlas, GlyphPass, PageSet},
	gpu::{self, Bind, BufferUses, Load, PassDesc, TextureCopy, TextureDesc, Uses},
	gpu_types::{Comp, FParams, Globals, Prim, fmode},
	memory::{CanvasMemory, FragmentMemory},
	renderer::{
		BackdropAtlas, BackdropEntry, CacheEntry, Draw, Op, Pipe, Raster, SLOT, Shared, SharedRef,
		TARGET_FORMAT, Target, Tex, create_sense_target, create_target, shared_mut,
	},
	scene::{Cmd, Fragment, FragmentId, ImageId, Scene},
};

mod encode;
mod fragments;
mod targets;
#[cfg(test)]
mod tests;

#[cfg(native)]
pub use fragments::Showing;
use fragments::*;
pub use fragments::{Encoding, Fragments, Recorded, Rendered, bounds_reach, measured};

/// Most fragment levels below a scene that are planned (deeper references
/// draw nothing).
const MAX_DEPTH: usize = 16;
/// Estimated render cost (ms) per scene command when the last measured
/// render may not be representative (new recording or full redraw).
#[cfg(native)]
const CMD_MS: f64 = 0.0002;
/// Floor on the estimated wake and handoff latency (ms) of a parked
/// planner under load. Dispatch requires a margin above this; a late
/// claim or a slow join raises the estimate for subsequent frames.
#[cfg(native)]
const HANDOFF_MS: f64 = 0.025;

/// How planning reaches the shared state.
pub enum Access<'a> {
	/// Read-only: any thread.
	Read(&'a Shared),
	/// With write access, on the caller's thread: deferred rasters and render
	/// nodes upload while planning.
	Write(&'a mut Shared, &'a Gpu),
}

impl std::ops::Deref for Access<'_> {
	type Target = Shared;

	fn deref(&self) -> &Shared {
		match self {
			Self::Read(sh) => sh,
			Self::Write(sh, _) => sh,
		}
	}
}

impl Access<'_> {
	/// The shared state to write and the GPU to upload with, when granted.
	pub(crate) const fn write(&mut self) -> Option<(&mut Shared, &Gpu)> {
		match self {
			Self::Read(_) => None,
			Self::Write(sh, gpu) => Some((&mut **sh, *gpu)),
		}
	}
}

/// What a parent canvas reads of a fragment canvas: how its last plan
/// rastered and the target to composite.
#[derive(Debug)]
pub struct Published {
	/// Logical size of the recording.
	pub(crate) size:       crate::Size,
	/// Texels per local px of the target.
	pub(crate) scale:      f32,
	/// Texel of the recording's full raster (at `scale`) at the target's
	/// top-left: the target holds the window `px` texels from it
	/// ([`window_of`]), so local px `at / scale` is its texel 0.
	pub(crate) at:         [u32; 2],
	/// Used extent of the target (what the plan drew), device px.
	pub(crate) px:         [u32; 2],
	/// Texture size of the target (its capacity, at least `px`): sampling
	/// it in normalized coordinates scales by `px / dims`. Texels past `px`
	/// are transparent.
	pub(crate) dims:       [u32; 2],
	/// Bumped by every plan that changed its pixels.
	pub(crate) generation: u64,
	/// Per damage tile of the target: hash of what it shows.
	pub(crate) tiles:      Vec<u64>,
	/// The bindings sampling the target.
	pub(crate) bind:       gpu::Bindings,
	/// The canvas's plan drew nothing ([`Canvas::blank`]): the target is
	/// transparent throughout, so compositing it changes no pixel.
	pub(crate) blank:      bool,
}

/// The fragment canvases a plan may composite, as published so far this
/// frame.
#[derive(Clone, Debug, Default)]
pub struct FragViews(Option<Arc<HashMap<FragmentId, Arc<Published>>>>);

impl FragViews {
	/// What fragment `id`'s canvas published, if it has a target.
	pub(crate) fn get(&self, id: FragmentId) -> Option<&Published> {
		self.0.as_ref()?.get(&id).map(|p| &**p)
	}

	/// [`Self::get`] as the canvas shares it: the present pass keeps it to
	/// composite the canvas itself ([`Piece`]).
	pub(crate) fn shared(&self, id: FragmentId) -> Option<&Arc<Published>> {
		self.0.as_ref()?.get(&id)
	}

	/// Inserts or replaces `id`'s published view in place when uniquely owned,
	/// copy-on-writing when another snapshot shares the backing map.
	fn insert(&mut self, id: FragmentId, published: Arc<Published>) {
		if let Some(arc) = &self.0
			&& arc.get(&id).is_some_and(|cur| Arc::ptr_eq(cur, &published))
		{
			return;
		}
		Arc::make_mut(self.0.get_or_insert_with(Arc::default)).insert(id, published);
	}

	/// Removes `id`'s published view if present, mutating in place when
	/// uniquely owned or copy-on-writing when shared.
	fn remove(&mut self, id: FragmentId) {
		if let Some(arc) = &mut self.0
			&& arc.contains_key(&id)
		{
			Arc::make_mut(arc).remove(&id);
		}
	}

	/// Number of published fragment views held.
	#[cfg(test)]
	fn len(&self) -> usize {
		self.0.as_ref().map_or(0, |map| map.len())
	}

	/// Whether `self` and `other` share the exact same backing map allocation.
	#[cfg(test)]
	fn same_backing(&self, other: &Self) -> bool {
		match (&self.0, &other.0) {
			(Some(a), Some(b)) => Arc::ptr_eq(a, b),
			(None, None) => true,
			_ => false,
		}
	}
}

/// Who composites the fragments a frame's scene references at its top level.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Compose {
	/// The frame's own canvas, always: a side render's, whose target is the
	/// result.
	Canvas,
	/// The pass that copies the frame's canvas into its drawable, when the
	/// scene allows ([`Schedule::pieces`]): a window frame's.
	Present,
	/// As [`Self::Present`], the frame's canvas drawing its final pass
	/// straight into the drawable at device px `origin` when nothing reads
	/// its frame.
	Drawable { origin: [u32; 2] },
}

impl Compose {
	/// Whether the window frame's final pass may draw the scene's top-level
	/// fragments itself ([`Fragments::schedule`]).
	const fn hoists(self) -> bool {
		!matches!(self, Self::Canvas)
	}
}

/// A fragment canvas the present pass draws 1:1 over the frame's own canvas
/// instead of that canvas compositing it ([`Fragments::schedule`] with
/// [`Compose::hoists`]), in device px of the frame.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Piece {
	/// The fragment whose canvas is drawn.
	pub(crate) id:   FragmentId,
	/// Where the fragment's local origin lands.
	pub(crate) at:   [i32; 2],
	/// What it is clipped to (`[x0, y0, x1, y1]`): the clips around its
	/// references and the boxes of the fragments it was hoisted out of,
	/// within the frame.
	pub(crate) clip: [i32; 4],
}

/// Regions of a [`FrameBuf`]: the uniform slots, then the arrays every
/// frame rewrites, the largest (primitives) last.
#[derive(Copy, Clone, Debug)]
enum Region {
	/// Pass globals, one [`SLOT`] each (dynamic uniform offsets).
	Globals,
	/// Filter params, one [`SLOT`] each (dynamic uniform offsets).
	FParams,
	/// Layer and backdrop composites.
	Comps,
	/// Clip, paint and mask rows.
	Data,
	/// Primitive instances.
	Prims,
}

impl Region {
	const ALL: [Self; 5] = [Self::Globals, Self::FParams, Self::Comps, Self::Data, Self::Prims];
	/// The storage arrays.
	const ARRAYS: [Self; 3] = [Self::Comps, Self::Data, Self::Prims];
	/// The uniform slots.
	const UNIFORMS: [Self; 2] = [Self::Globals, Self::FParams];

	/// Whether it holds uniform slots (else a storage array).
	const fn uniform(self) -> bool {
		matches!(self, Self::Globals | Self::FParams)
	}
}

/// Region capacities of a canvas's first frame streams, by [`Region`].
const FIRST_CAPS: [u64; 5] = [
	16 * SLOT,
	32 * SLOT,
	(64 * size_of::<Comp>() as u64).next_power_of_two(),
	4096 * 16,
	(1024 * size_of::<Prim>() as u64).next_power_of_two(),
];

/// The streams holding a frame's per-frame arrays in fixed regions
/// ([`Region`]): one of the uniform slots and one of the storage arrays,
/// each rewritten whole by a plan's upload ([`Canvas::upload`]). Each
/// region's capacity is a power of two of at least [`SLOT`] bytes (keeping
/// every region offset aligned for uniform and storage bindings); a region
/// outgrowing it replaces the streams.
///
/// On adapters whose drivers misread bindings at nonzero offsets into a
/// shared buffer ([`crate::renderer::splits_frame_data`]) every region is a
/// stream of its own, bound at offset 0.
#[derive(Debug)]
struct FrameBuf {
	/// The uniform stream and the array stream, or a stream per region
	/// when split.
	raws:  Vec<gpu::Stream>,
	/// Byte capacity per region, indexed by [`Region`].
	caps:  [u64; 5],
	split: bool,
}

impl FrameBuf {
	/// Streams of `caps` for `sh`'s layout.
	fn new(device: &gpu::Device, sh: &Shared, caps: [u64; 5]) -> Self {
		let cap = |regions: &[Region]| regions.iter().map(|r| caps[*r as usize]).sum();
		let raws = if sh.split {
			Region::ALL
				.iter()
				.map(|&region| {
					let uses = if region.uniform() {
						BufferUses::UNIFORM
					} else {
						BufferUses::STORAGE
					};
					device.stream("stencil frame data", cap(&[region]), uses)
				})
				.collect()
		} else {
			vec![
				device.stream("stencil frame uniforms", cap(&Region::UNIFORMS), BufferUses::UNIFORM),
				device.stream("stencil frame arrays", cap(&Region::ARRAYS), BufferUses::STORAGE),
			]
		};
		Self { raws, caps, split: sh.split }
	}

	/// Whether every region holds `sizes` bytes.
	fn holds(&self, sizes: [u64; 5]) -> bool {
		sizes.iter().zip(&self.caps).all(|(s, c)| s <= c)
	}

	/// Region capacities holding `sizes` bytes, at least `caps`.
	fn grown(caps: [u64; 5], sizes: [u64; 5]) -> [u64; 5] {
		std::array::from_fn(|i| caps[i].max(sizes[i].next_power_of_two()))
	}

	/// Bytes of its streams.
	fn bytes(&self) -> u64 {
		self.raws.iter().map(gpu::Stream::size).sum()
	}

	/// Index in `raws` of the stream holding `region`.
	const fn stream(&self, region: Region) -> usize {
		if self.split {
			region as usize
		} else if region.uniform() {
			0
		} else {
			1
		}
	}

	/// Byte offset of `region` in its stream.
	fn offset(&self, region: Region) -> u64 {
		if self.split {
			return 0;
		}
		let first = if region.uniform() {
			Region::Globals
		} else {
			Region::Comps
		};
		self.caps[first as usize..region as usize].iter().sum()
	}

	/// `size` bytes of `region` (its whole capacity when `None`).
	fn binding(&self, region: Region, size: Option<u64>) -> Bind<'_> {
		Bind::stream(
			&self.raws[self.stream(region)],
			self.offset(region),
			size.unwrap_or(self.caps[region as usize]),
		)
	}
}

fn make_main_bind(device: &gpu::Device, sh: &Shared, buf: &FrameBuf) -> gpu::Bindings {
	let binds = [
		buf.binding(Region::Globals, Some(size_of::<Globals>() as u64)),
		buf.binding(Region::Prims, None),
		buf.binding(Region::Comps, None),
		buf.binding(Region::Data, None),
		Bind::Texture(sh.atlas.mono()),
		Bind::Texture(sh.atlas.color()),
		Bind::Sampler(&sh.pipes.sampler),
		// On a device whose group ends before the path store's rows, a
		// bind that is left out.
		sh.path_store
			.binding()
			.unwrap_or_else(|| buf.binding(Region::Data, None)),
	];
	let entries = crate::renderer::main_entries(device);
	device.bindings(&sh.pipes.main_layout, 0, &binds[..entries])
}

fn make_filter_bind(device: &gpu::Device, sh: &Shared, buf: &FrameBuf) -> gpu::Bindings {
	device.bindings(&sh.pipes.filter_layout, 0, &[
		buf.binding(Region::FParams, Some(SLOT)),
		Bind::Sampler(&sh.pipes.sampler),
		buf.binding(Region::Data, None),
	])
}

/// A [`FrameBuf`] with the bindings reading it.
#[derive(Debug)]
struct FrameData {
	buf:    FrameBuf,
	main:   gpu::Bindings,
	filter: gpu::Bindings,
	/// The atlas texture count ([`crate::atlas::Atlas::textures`]) the
	/// glyph textures of `main` are of.
	atlas:  u64,
	/// The path store generation ([`crate::path::PathStore::epoch`]) whose
	/// rows `main` binds.
	paths:  u64,
}

impl FrameData {
	fn new(device: &gpu::Device, sh: &Shared, caps: [u64; 5]) -> Self {
		let buf = FrameBuf::new(device, sh, caps);
		Self {
			main: make_main_bind(device, sh, &buf),
			filter: make_filter_bind(device, sh, &buf),
			atlas: sh.atlas.textures(),
			paths: sh.path_store.epoch(),
			buf,
		}
	}

	/// Points an upload or a replay at the current atlas and path store.
	fn follow_atlas(&mut self, device: &gpu::Device, sh: &Shared) {
		if self.atlas != sh.atlas.textures() || self.paths != sh.path_store.epoch() {
			self.main = make_main_bind(device, sh, &self.buf);
			self.atlas = sh.atlas.textures();
			self.paths = sh.path_store.epoch();
		}
	}
}

/// A multisampled stand-in for a render target during MSAA passes: drawn
/// into, then resolved into the target.
#[derive(Debug)]
struct Shadow {
	texture: gpu::Texture,
	size:    [u32; 2],
	/// Texel bytes of its samples.
	bytes:   u64,
	/// The target whose pixels its samples hold (the last pass into it
	/// resolved them there), if they still match it.
	holds:   Option<Tex>,
	/// Last frame that drew into it.
	used:    u64,
}

/// State [`Canvas::draw_list`] set in a render pass so far: it persists for
/// the whole pass, so draws repeating it skip the call.
#[derive(Debug, Default)]
struct Bound {
	pipe:    Option<Pipe>,
	tex:     Option<Tex>,
	scissor: Option<[u32; 4]>,
	/// Where content-local scissors land in the attachment.
	origin:  [u32; 2],
}

/// How [`Canvas::encode`] runs an [`Op::Pass`] under MSAA.
#[derive(Copy, Clone, Debug)]
struct Msaa {
	/// Index into `Canvas::shadows`.
	shadow:    usize,
	/// Copy the target into the shadow first: the pass loads the target's
	/// pixels and the shadow does not hold them.
	unresolve: bool,
}

/// What a canvas is planned for.
#[derive(Copy, Clone, Debug)]
pub struct View {
	/// Size of the persistent frame target, device px.
	pub px:       [u32; 2],
	/// Texels per logical px of the frame target.
	pub scale:    f32,
	/// The frame's device scale (layer densities never fall far below it).
	pub device:   f32,
	/// Color the frame target is cleared to.
	pub clear:    Rgba,
	/// Logical rect the recording is clipped to (a fragment's `[0, 0, size]`).
	pub clip:     Option<Rect>,
	/// The window of its recording's full raster a fragment canvas's frame
	/// target holds (`px` texels of it); `None` for a frame whose target
	/// starts at logical `(0, 0)` (the window's, a side render's).
	pub window:   Option<Window>,
	/// Where this plan can draw directly to a fresh drawable, in device px.
	pub drawable: Option<[u32; 2]>,
}

impl View {
	/// The size class of the plan's frame texture, even before it is allocated.
	pub(crate) fn frame_dims(self, sh: &Shared) -> [u32; 2] {
		let [w, h] = self.px;
		let [cw, ch] = self.window.map_or(self.px, |v| v.cap);
		sh.frame_bucket([w.max(cw), h.max(ch)])
	}
}

/// Where a fragment canvas's frame target lies in its recording's full
/// raster ([`window_of`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Window {
	/// Texel of the full raster at the target's top-left: whole damage
	/// tiles ([`crate::damage::TILE`]) from the raster's, so windows of one
	/// raster share their tile grid.
	pub at:  [u32; 2],
	/// Least texture size of the target, with room for the overscan
	/// the references' clips allow. A modest drop in the space needed
	/// keeps the capacity, even if the raster briefly grows smaller.
	pub cap: [u32; 2],
	/// Every visible reference places this raster on the display pixel grid.
	#[cfg(windows)]
	pub lcd: bool,
}

/// Shared state a canvas reads while encoding: images, the dummy target and
/// the fragment canvases it composites.
#[derive(Copy, Clone, Debug)]
pub struct Env<'a> {
	pub sh:    &'a Shared,
	pub frags: &'a FragViews,
}

/// One render target's planning and encoding state ([`crate::Renderer`]
/// holds the shared rest).
#[derive(Debug)]
pub struct Canvas {
	/// The persistent frame target and where it sits: what damage tracking and
	/// window moves compare against.
	pub(crate) frame:    FrameState,
	/// Damage tracking of the persistent frame: tile hashes, scratch and this
	/// plan's redraw.
	pub(crate) damage:   DamageState,
	/// The surfaces being planned and what each draws, for backdrop see-through
	/// and nested damage.
	pub(crate) surfaces: SurfaceChain,
	/// The plan's instance, composite, uniform and op streams, with the previous
	/// plan's for reuse.
	pub(crate) bufs:     PlanBuffers,
	/// Render targets owned by this canvas: the pool, frame targets awaiting
	/// recycling and MSAA shadows.
	pub(crate) targets:  TargetPool,
	/// Caches that outlive a plan: rasters, backdrop results, path tiles and
	/// prepass glyph placements.
	pub(crate) caches:   LayerCaches,
	/// The uploaded frame streams and whether the last upload is still held
	/// whole.
	stream:              UploadState,
	pub(crate) device:   gpu::Device,
	/// Plan the small first-use shaders available on llvmpipe.
	pub(crate) compact:  bool,
	/// Counters of the last plan (and, for the root, the frame's phases).
	pub(crate) timings:  crate::FrameTimings,
	/// What replaying the last plan takes ([`Self::replay_plan`]).
	pub(crate) replay:   crate::plan::Replay,
	/// The top-level leaves the last plan drew, which a partial plan of the
	/// same view defers ([`crate::plan::Leaves`]).
	pub(crate) leaves:   crate::plan::Leaves,
}

/// The persistent frame target and where it sits: what damage tracking and
/// window moves compare against.
#[derive(Debug)]
pub struct FrameState {
	/// The persistent frame, unless this plan draws directly to the drawable.
	pub(crate) frame_target: Option<Target>,
	/// Extent, scale and clear color of the last plan, for damage tracking.
	frame_key:               [u32; 4],
	/// Size class of the frame target; available to planning before it is
	/// allocated.
	pub(crate) frame_dims:   [u32; 2],
	/// Where this plan's final pass lands in the drawable it draws straight
	/// into (device px); `None` while the frame is a retained target.
	pub(crate) drawable:     Option<[u32; 2]>,
	/// Texel of the full raster at the frame target's top-left ([`Window`];
	/// `[0, 0]` without one).
	frame_at:                [u32; 2],
	/// This plan's copy of what a moved window still holds
	/// ([`Canvas::ensure_frame`]), encoded before its passes.
	shift:                   Option<Shift>,
}

/// Damage tracking of the persistent frame: tile hashes, scratch and this
/// plan's redraw.
#[derive(Debug)]
pub struct DamageState {
	/// Per damage tile of the persistent frame: hash of what it shows.
	pub(crate) tiles:          Vec<u64>,
	pub(crate) tile_scratch:   Vec<u64>,
	/// A full root redraw needs no diff. Its unmodified items remain the
	/// baseline until the next plan needs tile hashes; fragment canvases
	/// publish their hashes to parents immediately.
	pub(crate) pending_tiles:  Option<(stencil_math::Vec2, f32, [u32; 2])>,
	pub(crate) damage_scratch: crate::damage::DamageScratch,
	pub(crate) rect_scratch:   Vec<[u32; 4]>,
	/// Destination bounds of fragment tiles, kept while their placement holds.
	pub(crate) fragment_tiles: crate::plan::FragmentTiles,
	/// The next plan must redraw the frame in full (caches reset, resize, ...).
	pub(crate) full_redraw:    bool,
	/// This plan's redraw: `None` for the whole frame, else the damaged
	/// device rects of the persistent frame (possibly none).
	pub(crate) redraw:         Option<Vec<[u32; 4]>>,
	/// Root-space rects that backdrop filters recomputed this plan read.
	pub(crate) root_reads:     Vec<Rect>,
	/// Content hashes of the scene being planned.
	pub(crate) hashes:         crate::damage::SceneHashes,
}

/// The surfaces being planned and what each draws, for backdrop see-through and
/// nested damage.
#[derive(Debug)]
pub struct SurfaceChain {
	/// Drawn items per surface of `chain`: `(logical bounds, hash)`.
	pub(crate) items:         Vec<Vec<(Rect, u64)>>,
	/// Per surface of `chain`: cache entries its nested layers composite.
	pub(crate) nested:        Vec<Vec<u64>>,
	/// Surfaces being planned, root first (backdrop see-through chain).
	pub(crate) chain:         Vec<crate::plan::ChainSurf>,
	/// Per surface of `chain`: whether a backdrop composite reads its target
	/// before it is finished (its passes must then stay in drawing order).
	pub(crate) read_mid:      Vec<bool>,
	/// Scratch for successive destination-reading blends, whose copy and
	/// draw are one operation. Keeps its pool slot exclusively for this plan.
	pub(crate) blend_scratch: Option<Tex>,
	/// While > 0, `release` keeps targets busy: planned ops are being placed
	/// out of planning order (inside a surface that backdrop filters see
	/// through), so an early release could hand a target to an op that runs
	/// before its last reader.
	pub(crate) hold:          u32,
}

/// A layer looked up in the raster cache (`Canvas::plan_layer`).
#[derive(Clone, Copy, Debug)]
pub struct LayerLookup {
	/// Its content, wherever it lies.
	pub(crate) content: u64,
	/// The raster looked up: that content on its texel grid.
	pub(crate) key:     u64,
	/// Whether no such raster was there.
	pub(crate) missed:  bool,
}

/// The plan's instance, composite, uniform and op streams, with the previous
/// plan's for reuse.
#[derive(Debug)]
pub struct PlanBuffers {
	pub(crate) prims:             Vec<Prim>,
	/// During planning, only this prefix is committed. The untouched tail
	/// still contains the last plan's instances for ordered glyph hits.
	pub(crate) prim_count:        usize,
	pub(crate) runs:              crate::plan::GlyphRuns,
	/// The layers this plan looked up in the raster cache, by the index of
	/// their command (`Canvas::plan_layer`).
	pub(crate) layers:            HashMap<usize, LayerLookup>,
	/// The previous plan's `layers`: one that found no raster then and holds
	/// other content now draws without a raster.
	pub(crate) prev_layers:       HashMap<usize, LayerLookup>,
	pub(crate) comps:             Vec<Comp>,
	pub(crate) data:              Vec<[f32; 4]>,
	pub(crate) globals:           Vec<Globals>,
	pub(crate) fparams:           Vec<FParams>,
	pub(crate) ops:               Vec<Op>,
	/// Filter params of the plan's damage clear (the clear color).
	pub(crate) clear_params:      u32,
	/// Noise tile renders recorded by this plan, encoded before `ops`.
	pub(crate) turbulence_passes: Vec<crate::turbulence_render::TurbulencePass>,
	/// External render node renders planned this plan, encoded before `ops`.
	#[cfg(feature = "custom-gpu")]
	pub(crate) node_passes:       Vec<crate::node::NodePass>,
	/// Glyph lookups of this plan that found no atlas room.
	pub(crate) missing:           u64,
	/// At least one non-essential effect in this plan was skipped because
	/// its shader was still compiling in phase-2 background warming.
	#[cfg(native)]
	pub(crate) skipped_pipelines: bool,
	/// Backdrop sense requests of this plan, in the order of their texels in
	/// its sense row (`Tex::Sense`).
	pub(crate) senses:            Vec<crate::sense::Ticket>,
}

impl PlanBuffers {
	/// Keep the untouched suffix readable until this plan claims it.
	#[inline]
	pub(crate) fn push_instance(&mut self, prim: Prim) {
		if let Some(slot) = self.prims.get_mut(self.prim_count) {
			*slot = prim;
		} else {
			self.prims.push(prim);
		}
		self.prim_count += 1;
	}
}

/// Render targets owned by this canvas: the pool, frame targets awaiting
/// recycling and MSAA shadows.
#[derive(Debug)]
pub struct TargetPool {
	/// Frame targets switched out this frame: the shift or a parent may
	/// still read one, so only the end of the frame releases them.
	retired:          Vec<Target>,
	/// Second target of a scrolling window, ready to write into once
	/// the frame that retired it was submitted ([`Canvas::age_pool`]).
	frame_spare:      Option<Target>,
	/// Targets by `Tex::Pool` index (`None`: taken out this frame). Free
	/// ones idle for [`POOL_FRAMES`] move to the [`Recycler`].
	pub(crate) pool:  Vec<Option<Target>>,
	/// Multisampled stand-ins of pass targets (MSAA on).
	shadows:          Vec<Shadow>,
	/// Indices into `shadows`, grouped by `[w, h]` in ascending index order.
	shadow_index:     HashMap<[u32; 2], SmallVec<[usize; 2]>>,
	/// Per op of `ops`: how an MSAA pass runs (`None` single-sample).
	msaa_ops:         Vec<Option<Msaa>>,
	/// Filter params copying a target into its shadow.
	copy_params:      u32,
	/// This plan's sense row (`Tex::Sense`), assigned at upload and handed
	/// to the reader with its requests after encoding ([`Canvas::take_senses`]).
	pub(crate) sense: Option<crate::sense::SenseTarget>,
}

/// Caches that outlive a plan: rasters, backdrop results, path tiles and
/// prepass glyph placements.
#[derive(Debug)]
pub struct LayerCaches {
	/// Path tile bins of recent plans, reused by paths drawn again, and the
	/// scratch preparing new ones.
	pub(crate) path_tiles:       crate::path::TileCache,
	/// Two-row headers for the path placements prepared in the shared store.
	pub(crate) path_memo:        crate::path::PathMemo,
	pub(crate) cache:            HashMap<u64, CacheEntry>,
	/// Cached backdrop-filter results by input key.
	pub(crate) backdrops:        HashMap<u64, BackdropEntry>,
	/// Textures holding backdrop-filter results, by id (`Tex::Backdrop`).
	pub(crate) backdrop_atlases: HashMap<u64, BackdropAtlas>,
	/// Next backdrop atlas id.
	pub(crate) next_atlas:       u64,
	/// Glyph commands (by content hash) the last prepass placed in full:
	/// the atlas epoch then and their pages.
	glyph_cmds:                  HashMap<u64, (u64, PageSet)>,
	/// The map `glyph_cmds` was before the last prepass, emptied: kept for
	/// its allocation.
	glyph_scratch:               HashMap<u64, (u64, PageSet)>,
	/// What the last prepass derived from a fragment recording, reused
	/// while the same recording plans again ([`Canvas::prepare_recording`]).
	prepared:                    Option<Prepared>,
}

/// The uploaded frame streams and whether the last upload is still held whole.
#[derive(Debug, Default)]
struct UploadState {
	/// Frame of the last upload.
	uploaded:   u64,
	/// One-row upload targets; a pending readback keeps its row shared.
	sense_rows: [Option<crate::sense::SenseTarget>; 3],
	/// The streams of the plans' instances, data and uniforms with the
	/// bindings reading them: none before the first upload, and grown ones
	/// are let go [`POOL_FRAMES`] after the last.
	frame_data: Option<FrameData>,
	/// The frame streams hold the last upload whole: nothing else writes
	/// them until the next.
	held:       bool,
}

/// What a fragment canvas's moved window keeps of the one before
/// ([`Canvas::ensure_frame`]): the texels both hold, `extent` of them,
/// copied from `src` in the retired target (`TargetPool::retired[from]`)
/// to `dst` in the active one, which is first cleared to transparent.
#[derive(Copy, Clone, Debug)]
struct Shift {
	from:   usize,
	src:    [u32; 2],
	dst:    [u32; 2],
	extent: [u32; 2],
}

/// What a prepass derived from a fragment recording, which the next
/// prepass of the same recording reuses instead of walking it again: an
/// `Arc<Fragment>` never changes (the nested recordings it references
/// included), so its content hashes hold while what they read besides it
/// (the images' contents, `key`) holds, and its glyphs stay placed while
/// the atlas epoch holds.
#[derive(Debug)]
struct Prepared {
	/// The recording, compared by address (holding the [`Weak`] keeps the
	/// address from being reused).
	recording: Weak<Fragment>,
	/// What the content hashes read besides this recording; `None` until it
	/// plans.
	key:       Option<u64>,
	/// The recording draws deferred rasters or render nodes.
	uploads:   bool,
	/// The atlas epoch under which every glyph command of the recording was
	/// placed in full, and the pages they use; `None` when one was not (a
	/// later prepass looks its glyphs up again).
	glyphs:    Option<(u64, PageSet)>,
}

/// Whether `weak` is a handle to `arc`'s allocation.
fn same_recording(weak: &Weak<Fragment>, arc: &Arc<Fragment>) -> bool {
	std::ptr::eq(weak.as_ptr(), Arc::as_ptr(arc))
}

/// Places every glyph `scene` draws in the atlas (rasterizing misses
/// through `glyphs`), so planning only reads it. The placement keys name
/// only glyph identities. A run in `prev` under the current atlas epoch
/// only marks its pages used. Records in `out` (not cleared) every glyph
/// run placed in full: the epoch then and its
/// pages. Returns whether the scene draws deferred rasters or render nodes,
/// and, when every glyph command was placed in full under one atlas
/// epoch, that epoch and the pages they use.
fn place_glyphs(
	sh: &mut Shared,
	gpu: &Gpu,
	scene: &Scene,
	prev: &HashMap<u64, (u64, PageSet)>,
	out: &mut HashMap<u64, (u64, PageSet)>,
	glyphs: &mut GlyphPass<'_>,
) -> (bool, Option<(u64, PageSet)>) {
	let frame = sh.frame;
	let start = sh.atlas.epoch();
	let mut whole: Option<PageSet> = Some(0);
	for run in scene.glyph_runs() {
		let hash = run.hash;
		// Subpixel variants are for the run's ink, so its record is too.
		#[cfg(windows)]
		let hash = run.ink.map_or(hash, |ink| {
			let [r, g, b] = ink.0;
			mix(hash, u64::from(u32::from_le_bytes([r, g, b, 1])))
		});
		let epoch = sh.atlas.epoch();
		let valid = |entry: &&(u64, PageSet)| entry.0 == epoch;
		if let Some(&(_, pages)) = out
			.get(&hash)
			.filter(valid)
			.or_else(|| prev.get(&hash).filter(valid))
		{
			sh.atlas.touch(pages, frame);
			out.insert(hash, (epoch, pages));
			whole = whole.map(|w| w | pages);
			continue;
		}
		let unplaced = sh.atlas.unplaced();
		let mut pages = Some(0);
		for g in run.glyphs {
			if let Some(slot) = sh.atlas.get(gpu, glyphs, g.key, frame) {
				pages = pages.zip(slot.page_set()).map(|(a, b)| a | b);
				// Planning picks the variant or the glyph once it knows where
				// each lands (`Canvas::glyph_run`), so both are placed.
				#[cfg(windows)]
				if let Some(ink) = run.ink
					&& !slot.format.rgba()
					&& let Some(variant) = sh.atlas.get_subpixel(gpu, glyphs, g.key, ink, frame)
				{
					pages = pages.zip(variant.page_set()).map(|(a, b)| a | b);
				}
			}
		}
		// A glyph without room is looked up again next frame.
		if let Some(pages) = pages
			&& sh.atlas.unplaced() == unplaced
		{
			out.insert(hash, (sh.atlas.epoch(), pages));
			whole = whole.map(|w| w | pages);
		} else {
			whole = None;
		}
	}
	// A new epoch mid-walk may have moved glyphs placed before it.
	let whole = whole
		.filter(|_| sh.atlas.epoch() == start)
		.map(|pages| (start, pages));
	(scene.needs_gpu_writes(), whole)
}

impl Shared {
	/// Pooled texture size for a logical extent: 64 px steps up to 512 px,
	/// then deterministic 1/8-octave steps, at most the device limit.
	fn bucket(&self, extent: [u32; 2]) -> [u32; 2] {
		self.size_class(extent, 8)
	}

	/// [`Self::bucket`] of a persistent frame target, in 1/4-octave steps
	/// past 256 px. A resize replaces the frame at every step it crosses, and
	/// the [`Recycler`] keeps the old ones for a while: finer steps would hold
	/// more memory meanwhile than they save. Each is a `bucket` size too, so
	/// a frame let go still serves other targets.
	fn frame_bucket(&self, extent: [u32; 2]) -> [u32; 2] {
		self.size_class(extent, 4)
	}

	/// `extent` rounded up to `1/steps` of its next power of two, at least
	/// 64 px.
	fn size_class(&self, extent: [u32; 2], steps: u32) -> [u32; 2] {
		extent.map(|v| {
			let v = v.max(1);
			let step = (v.next_power_of_two() / steps).max(64);
			let size = v.next_multiple_of(step);
			// llvmpipe bakes pot_width and pot_height into native sampling
			// code (lp_static_texture_state). Crossing either boundary can
			// JIT the whole fragment shader again on the first draw.
			let pad = u32::from(self.avoid_pot && size.is_power_of_two());
			(size + pad).min(self.max_dim)
		})
	}
}

/// Window or side-render frames a free pool target stays with its canvas
/// after its last use (or after a cache, atlas or frame gave it back)
/// before moving to the [`Recycler`]; also how long an unused multisampled
/// shadow is kept.
const POOL_FRAMES: u64 = 30;
/// Idle frames before releasing a canvas's idle frame streams (~2.5s at
/// 120Hz).
const STREAM_IDLE_FRAMES: u64 = 300;
/// Most texel bytes of free targets the [`Recycler`] keeps (the oldest
/// arrivals are dropped beyond it).
const RECYCLE_BYTES: u64 = 64 << 20;
/// Frames a target stays in the [`Recycler`] at most.
const RECYCLE_FRAMES: u64 = 300;

/// Whether target `t` can serve a `bw x bh` bucket: it is of that size
/// class, the texture a miss would create. Pixels sampled from a target
/// depend on its extent (normalized coordinates round by it), so serving
/// a larger one would make what a canvas draws depend on which targets its
/// pool, or another canvas's through the [`Recycler`], happened to hold;
/// content of a new size within its bucket still reuses its target.
const fn fits(t: &Target, bw: u32, bh: u32) -> bool {
	t.w == bw && t.h == bh
}

/// Free render targets any canvas of a renderer can take
/// ([`Shared::recycler`]) when its own pool has none that fits: the targets
/// a pool let go after [`POOL_FRAMES`] idle frames, the frame targets a
/// canvas outgrew and every target of a dropped canvas. Targets arrive
/// only between frames ([`Canvas::end_frame`], [`Canvas::age_pool`],
/// [`Canvas::recycle_into`]), after their frame's work was submitted, so no
/// operation planned later can still name them in their old canvas; they
/// leave on a canvas's pool miss (planning threads included, hence the
/// lock, which nothing else takes while canvases plan), each to one canvas.
/// Every target is a [`TARGET_FORMAT`] texture of a [`Shared::bucket`] size, so
/// a size class is its extent and a take hands out one that [`fits`].
/// At most [`RECYCLE_BYTES`] stay, each at most [`RECYCLE_FRAMES`].
#[derive(Debug, Default)]
pub struct Recycler(Mutex<Recycled>);

/// The [`Recycler`]'s targets.
#[derive(Debug, Default)]
struct Recycled {
	/// Free targets with the frame each arrived in, oldest first.
	free:  VecDeque<(Target, u64)>,
	/// Texel bytes of `free`.
	bytes: u64,
	/// The frame [`Recycler::age`] last advanced to: arrivals carry it.
	now:   u64,
}

impl Recycler {
	/// Takes the latest arrival that [`fits`] a `bw x bh` bucket.
	fn take(&self, bw: u32, bh: u32) -> Option<Target> {
		let mut r = self.0.lock();
		let i = r.free.iter().rposition(|(t, _)| fits(t, bw, bh))?;
		let (t, _) = r.free.remove(i)?;
		r.bytes -= t.bytes();
		drop(r);
		Some(t)
	}

	/// Keeps `targets` for any canvas to take, dropping the oldest arrivals
	/// beyond [`RECYCLE_BYTES`]. Only between frames: nothing planned may
	/// still name them.
	fn put(&self, targets: impl IntoIterator<Item = Target>) {
		let mut targets = targets.into_iter().peekable();
		if targets.peek().is_none() {
			return;
		}
		let mut r = self.0.lock();
		let now = r.now;
		for mut t in targets {
			t.busy = false;
			r.bytes += t.bytes();
			r.free.push_back((t, now));
		}
		while r.bytes > RECYCLE_BYTES {
			let Some((old, _)) = r.free.pop_front() else {
				break;
			};
			r.bytes -= old.bytes();
		}
	}

	/// Advances to `frame` (once per frame, between frames), dropping the
	/// targets kept [`RECYCLE_FRAMES`] or more.
	pub(crate) fn age(&self, frame: u64) {
		let mut r = self.0.lock();
		r.now = frame;
		while let Some((old, _)) = r
			.free
			.pop_front_if(|(_, since)| frame.saturating_sub(*since) >= RECYCLE_FRAMES)
		{
			r.bytes -= old.bytes();
		}
	}

	/// Texel bytes of the free targets kept.
	pub(crate) fn bytes(&self) -> u64 {
		self.0.lock().bytes
	}

	/// Drops every free target kept (the system is short of memory). Only
	/// between frames, as [`Self::age`].
	pub(crate) fn clear(&self) {
		let mut r = self.0.lock();
		r.free.clear();
		r.bytes = 0;
	}

	/// Free targets kept.
	#[cfg(test)]
	fn len(&self) -> usize {
		self.0.lock().free.len()
	}
}

impl Canvas {
	/// A canvas with nothing drawn and no frame streams yet.
	pub(crate) fn new(device: &gpu::Device) -> Self {
		Self {
			compact:  device.info().uses_compact_pipelines(),
			frame:    FrameState {
				frame_target: None,
				frame_key:    [0; 4],
				frame_dims:   [0; 2],
				drawable:     None,
				frame_at:     [0; 2],
				shift:        None,
			},
			damage:   DamageState {
				tiles:          Vec::new(),
				tile_scratch:   Vec::new(),
				pending_tiles:  None,
				damage_scratch: crate::damage::DamageScratch::default(),
				rect_scratch:   Vec::new(),
				fragment_tiles: crate::plan::FragmentTiles::default(),
				full_redraw:    true,
				redraw:         None,
				root_reads:     Vec::new(),
				hashes:         crate::damage::SceneHashes::default(),
			},
			surfaces: SurfaceChain {
				items:         Vec::new(),
				nested:        Vec::new(),
				chain:         Vec::new(),
				read_mid:      Vec::new(),
				blend_scratch: None,
				hold:          0,
			},
			bufs:     PlanBuffers {
				prims: Vec::new(),
				prim_count: 0,
				runs: crate::plan::GlyphRuns::default(),
				layers: HashMap::default(),
				prev_layers: HashMap::default(),
				comps: Vec::new(),
				data: Vec::new(),
				globals: Vec::new(),
				fparams: Vec::new(),
				ops: Vec::new(),
				clear_params: 0,
				turbulence_passes: Vec::new(),
				#[cfg(feature = "custom-gpu")]
				node_passes: Vec::new(),
				missing: 0,
				#[cfg(native)]
				skipped_pipelines: false,
				senses: Vec::new(),
			},
			targets:  TargetPool {
				retired:      Vec::new(),
				frame_spare:  None,
				pool:         Vec::new(),
				shadows:      Vec::new(),
				shadow_index: HashMap::default(),
				msaa_ops:     Vec::new(),
				copy_params:  0,
				sense:        None,
			},
			caches:   LayerCaches {
				path_tiles:       crate::path::TileCache::default(),
				path_memo:        crate::path::PathMemo::default(),
				cache:            HashMap::default(),
				backdrops:        HashMap::default(),
				backdrop_atlases: HashMap::default(),
				next_atlas:       0,
				glyph_cmds:       HashMap::default(),
				glyph_scratch:    HashMap::default(),
				prepared:         None,
			},
			stream:   UploadState::default(),
			device:   device.clone(),
			timings:  crate::FrameTimings::default(),
			replay:   crate::plan::Replay::default(),
			leaves:   crate::plan::Leaves::default(),
		}
	}

	/// The serial prepass of a canvas about to plan `scene`, a scene without
	/// an identity to reuse a prepass by (the window's or a side render's):
	/// places every glyph it draws in the atlas ([`Self::place_glyphs`]),
	/// so planning only reads the atlas. Returns whether the scene draws
	/// deferred rasters or render nodes,
	/// which upload while planning (the canvas then plans on the
	/// caller's thread).
	pub(crate) fn prepare(
		&mut self,
		sh: &mut Shared,
		gpu: &Gpu,
		scene: &Scene,
		glyphs: &mut GlyphPass<'_>,
	) -> bool {
		let _span = tracing::trace_span!("prepare", commands = scene.command_count()).entered();
		self.caches.prepared = None;
		self.place_glyphs(sh, gpu, scene, glyphs).0
	}

	/// Resolves `scene`'s paths in the shared store, promoting exact inline
	/// grids from earlier plans. Planning bins a cold path only where drawn.
	pub(crate) fn prepare_paths(&mut self, sh: &mut Shared, gpu: &Gpu, scene: &Scene, scale: f32) {
		self.caches.path_memo.prepare(
			&mut sh.path_store,
			&gpu.device,
			&mut self.caches.path_tiles,
			scene,
			scale,
		);
	}

	/// Places the glyphs of `recording` in serial atlas order. When the same
	/// recording's glyphs were placed in full under this atlas epoch, only
	/// mark their pages used. Content hashing needs no atlas or write access
	/// and is postponed until the canvas plans ([`Self::prepare_hashes`]).
	pub(crate) fn prepare_recording(
		&mut self,
		sh: &mut Shared,
		gpu: &Gpu,
		recording: &Arc<Fragment>,
		glyphs: &mut GlyphPass<'_>,
	) -> bool {
		let scene = &recording.scene;
		let same = self
			.caches
			.prepared
			.as_ref()
			.filter(|p| same_recording(&p.recording, recording));
		let _span =
			tracing::trace_span!("prepare", commands = scene.command_count(), reused = same.is_some())
				.entered();
		if let Some(p) = same
			&& let Some((epoch, pages)) = p.glyphs
			&& epoch == sh.atlas.epoch()
		{
			sh.atlas.touch(pages, sh.frame);
			return p.uploads;
		}
		let (uploads, placed) = self.place_glyphs(sh, gpu, scene, glyphs);
		if let Some(p) = &mut self.caches.prepared
			&& same_recording(&p.recording, recording)
		{
			p.glyphs = placed;
		} else {
			self.caches.prepared = Some(Prepared {
				recording: Arc::downgrade(recording),
				key: None,
				uploads,
				glyphs: placed,
			});
		}
		uploads
	}

	/// Computes the plan's hashes unless the prepared recording and the image
	/// and slot contents it reads (`key`) still match. A root has no key.
	pub(crate) fn prepare_hashes(&mut self, sh: &Shared, scene: &Scene, key: Option<u64>) {
		if let Some(p) = &mut self.caches.prepared {
			if p.key.is_some() && p.key == key {
				return;
			}
			p.key = key;
		}
		self.damage.hashes.compute(scene, &sh.images, &sh.slots);
	}

	/// [`place_glyphs`] of `scene`, using the runs placed by the last prepass
	/// ([`Self::glyph_cmds`], refilled).
	fn place_glyphs(
		&mut self,
		sh: &mut Shared,
		gpu: &Gpu,
		scene: &Scene,
		glyphs: &mut GlyphPass<'_>,
	) -> (bool, Option<(u64, PageSet)>) {
		let mut prev = std::mem::take(&mut self.caches.glyph_scratch);
		std::mem::swap(&mut prev, &mut self.caches.glyph_cmds);
		self.caches.glyph_cmds.clear();
		let out = place_glyphs(sh, gpu, scene, &prev, &mut self.caches.glyph_cmds, glyphs);
		prev.clear();
		self.caches.glyph_scratch = prev;
		out
	}

	/// Appends filter parameters; returns the dynamic offset.
	pub(crate) fn push_fparams(&mut self, p: FParams) -> u32 {
		self.bufs.fparams.push(p);
		((self.bufs.fparams.len() - 1) as u64 * SLOT) as u32
	}

	/// Appends pass globals; returns the dynamic offset.
	pub(crate) fn push_globals(&mut self, g: Globals) -> u32 {
		self.bufs.globals.push(g);
		((self.bufs.globals.len() - 1) as u64 * SLOT) as u32
	}

	/// Makes the persistent frame hold a `size` frame and marks it for a
	/// full redraw when its size, scale or clear color changed. The frame
	/// target is the size's bucket ([`bucket`]): it stays while the size
	/// stays in its bucket ([`fits`]), so a small resize allocates nothing;
	/// else a fitting target comes from the pool or the recycler
	/// ([`Self::take_target`]) and the old one is retired until the frame
	/// ends. Everything reading the frame keeps to the used `size` (damage
	/// tiles, passes, the present blit, captures; [`Published::dims`] for
	/// parents).
	///
	/// A fragment canvas's frame holds a `window` of its full raster: its
	/// texture is sized for at least [`Window::cap`], and a window that
	/// moves or resizes at the same scale and clear color, with the last
	/// plan's tiles intact, keeps the pixels it still holds. Grown in place
	/// (same origin and texture), texels past the old extent are transparent
	/// already. When the shared texels must move ([`Shift`]), overlapping
	/// copies within one texture aren't portable; the two targets alternate
	/// in the same bucket. A full redraw needs only the active target.
	/// Tile hashes carry over wherever the old window held the whole tile
	/// ([`moved_tiles`]).
	pub(crate) fn ensure_frame(&mut self, sh: &Shared, device: &gpu::Device, view: View) {
		self.frame.shift = None;
		self.frame.drawable = view.drawable;
		let View { px: [w, h], scale, clear, window, .. } = view;
		let key = [w, h, scale.to_bits(), crate::damage::hash_of(&clear) as u32];
		let prev = std::mem::replace(&mut self.frame.frame_key, key);
		if view.drawable.is_some() {
			self.targets.retired.extend(self.frame.frame_target.take());
			self.forget(Tex::Frame);
			self.damage.full_redraw |= prev != key;
			return;
		}
		let at = window.map_or_default(|v| v.at);
		let [bw, bh] = self.frame.frame_dims;
		let fit = self
			.frame
			.frame_target
			.as_ref()
			.is_some_and(|t| fits(t, bw, bh));
		let old_at = std::mem::replace(&mut self.frame.frame_at, at);
		if fit && at == old_at && prev == key {
			return;
		}
		// The window the frame holds, when the new one can keep its pixels.
		let from = (window.is_some()
			&& self.frame.frame_target.is_some()
			&& !self.damage.full_redraw
			&& prev[2..] == key[2..])
			.then_some([old_at[0], old_at[1], prev[0], prev[1]]);
		let to = [at[0], at[1], w, h];
		let remap = |damage: &mut DamageState, from| {
			if !moved_tiles(&damage.tiles, from, to, &mut damage.tile_scratch) {
				return false;
			}
			std::mem::swap(&mut damage.tiles, &mut damage.tile_scratch);
			true
		};
		if fit && at == old_at {
			let grown = from.filter(|f| w >= f[2] && h >= f[3]);
			if !grown.is_some_and(|f| remap(&mut self.damage, f)) {
				self.damage.full_redraw = true;
			}
			return;
		}
		let kept = from.and_then(|f| {
			let shared = overlap(f, to)?;
			remap(&mut self.damage, f).then_some(shared)
		});
		if kept.is_none() {
			self.damage.full_redraw = true;
			if fit {
				return;
			}
		}
		let t = self
			.targets
			.frame_spare
			.take_if(|t| fits(t, bw, bh))
			.unwrap_or_else(|| self.take_bucket(sh, device, [bw, bh]));
		if !fit {
			tracing::debug!(width = w, height = h, texture = ?[t.w, t.h], ?at, "frame target replaced");
		}
		if let Some((src, dst, extent)) = kept {
			self.frame.shift = Some(Shift { from: self.targets.retired.len(), src, dst, extent });
			// A multisampled shadow still holds the old window's pixels.
			self.forget(Tex::Frame);
		}
		self
			.targets
			.retired
			.extend(self.frame.frame_target.replace(t));
	}

	/// The persistent frame's texture, once planned.
	pub(crate) fn frame_texture(&self) -> Option<&gpu::Texture> {
		self.frame.frame_target.as_ref().map(|f| &f.texture)
	}

	/// Releases the old atlas without discarding the filter parameters a
	/// pending window copy still needs. Its glyph passes already submitted.
	pub(crate) fn rebind_atlas(&mut self, sh: &Shared) {
		if let Some(data) = &mut self.stream.frame_data {
			data.follow_atlas(&self.device, sh);
		}
	}

	/// Drops every cached layer raster and backdrop result (their targets
	/// back to the pool, free from `frame`) and redraws the next plan in
	/// full. Between frames.
	pub(crate) fn drop_rasters(&mut self, frame: u64) {
		tracing::debug!(
			layers = self.caches.cache.len(),
			backdrops = self.caches.backdrops.len(),
			"dropping the layer rasters"
		);
		for (_, e) in self.caches.cache.drain() {
			Self::give_back_to(&mut self.targets.pool, e.target, frame);
		}
		self.caches.backdrops.clear();
		for (_, a) in self.caches.backdrop_atlases.drain() {
			Self::give_back_to(&mut self.targets.pool, a.target, frame);
		}
		self.damage.full_redraw = true;
	}

	/// Ends a plan made in `frame`, once its work was submitted: returns
	/// targets to the pool, evicts stale cache entries and textures, and
	/// hands long idle pool targets and replaced frame targets to the
	/// recycler ([`Self::age_pool`]).
	pub(crate) fn end_frame(&mut self, sh: &Shared, frame: u64) {
		for (_, e) in self.caches.cache.extract_if(|_, e| e.used < frame) {
			Self::give_back_to(&mut self.targets.pool, e.target, frame);
		}
		self.caches.backdrops.retain(|_, e| e.used >= frame);
		// Every surviving result was sampled this frame, which marked its
		// atlas used.
		for (_, a) in self
			.caches
			.backdrop_atlases
			.extract_if(|_, a| a.used < frame)
		{
			Self::give_back_to(&mut self.targets.pool, a.target, frame);
		}
		for t in self.targets.pool.iter_mut().flatten() {
			t.busy = false;
		}
		self.age_pool(sh, frame);
		let before = self.targets.shadows.len();
		self
			.targets
			.shadows
			.retain(|s| frame.saturating_sub(s.used) < POOL_FRAMES);
		if self.targets.shadows.len() != before {
			self.rebuild_shadow_index();
		}
	}

	/// Between frames (for a canvas that did not plan in `frame`, or from
	/// [`Self::end_frame`]): hands the free pool targets idle for
	/// [`POOL_FRAMES`] or more and frame targets outside the active pair
	/// to the recycler, where any canvas can take them, and once
	/// [`POOL_FRAMES`] passed without an upload lets go of the frame streams
	/// past the first size. Caches and the frame target stay.
	pub(crate) fn age_pool(&mut self, sh: &Shared, frame: u64) {
		if frame.saturating_sub(self.stream.uploaded) >= STREAM_IDLE_FRAMES {
			self.shrink_frame_data();
		}
		let recycler = &sh.recycler;
		let idle = |t: &Target| !t.busy && frame.saturating_sub(t.used) >= POOL_FRAMES;
		if !self.targets.pool.is_empty() {
			recycler.put(
				self
					.targets
					.pool
					.extract_if(.., |slot| slot.as_ref().is_none_or(idle))
					.flatten(),
			);
		}
		let active = self.frame.frame_target.as_ref();
		let in_bucket = |t: &Target| active.is_some_and(|a| fits(t, a.w, a.h));
		if let Some(spare) = self.targets.frame_spare.take_if(|t| !in_bucket(t)) {
			recycler.put(std::iter::once(spare));
		}
		if let Some(shift) = self.frame.shift.take()
			&& self.targets.frame_spare.is_none()
			&& in_bucket(&self.targets.retired[shift.from])
		{
			// The copy and anything that could still read its source are
			// already queued. It can be the next shift's destination.
			self.targets.frame_spare = Some(self.targets.retired.swap_remove(shift.from));
		}
		if !self.targets.retired.is_empty() {
			recycler.put(self.targets.retired.drain(..));
		}
	}

	/// Hands every target of this canvas (frame, pool, layer cache,
	/// backdrop atlases) to `recycler`, leaving it as new (the next plan
	/// redraws in full). For a canvas about to be dropped, between frames.
	pub(crate) fn recycle_into(&mut self, recycler: &Recycler) {
		let frame = self.frame.frame_target.take();
		recycler.put(
			frame
				.into_iter()
				.chain(self.targets.frame_spare.take())
				.chain(self.targets.retired.drain(..))
				.chain(self.targets.pool.drain(..).flatten())
				.chain(self.caches.cache.drain().map(|(_, e)| e.target))
				.chain(self.caches.backdrop_atlases.drain().map(|(_, a)| a.target)),
		);
		self.caches.backdrops.clear();
		self.targets.shadows.clear();
		self.targets.shadow_index.clear();
		self.damage.tiles.clear();
		self.frame.shift = None;
		self.damage.full_redraw = true;
	}

	/// GPU bytes this canvas holds: its frame, pool, layer cache, backdrop
	/// atlases, multisampled shadows and per-frame streams.
	pub(crate) fn resident_bytes(&self) -> u64 {
		self.memory().total()
	}

	/// The GPU memory it holds, by role ([`crate::Renderer::memory`]).
	pub(crate) fn memory(&self) -> CanvasMemory {
		fn sum<'a>(targets: impl Iterator<Item = &'a Target>) -> u64 {
			targets.map(Target::bytes).sum()
		}
		CanvasMemory {
			count:      1,
			frames:     sum(
				self
					.frame
					.frame_target
					.iter()
					.chain(&self.targets.frame_spare)
					.chain(&self.targets.retired),
			),
			pool:       sum(self.targets.pool.iter().flatten()),
			cache:      sum(self.caches.cache.values().map(|e| &e.target)),
			backdrops:  sum(self.caches.backdrop_atlases.values().map(|a| &a.target)),
			msaa:       self.targets.shadows.iter().map(|s| s.bytes).sum(),
			frame_data: self.stream.frame_data.as_ref().map_or(0, |d| d.buf.bytes()),
		}
	}
}
