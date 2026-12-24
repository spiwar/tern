//! Shared GPU resources (pipelines, glyph atlas, images, deferred rasters,
//! render nodes) and the public [`Renderer`] entry points. Per-target state and
//! command encoding live in `canvas.rs`, scene traversal in `plan.rs`.
//!
//! Threading: the shared state sits in a [`SharedRef`] (an `Arc`; an `Rc` on
//! wasm32, which plans on one thread) that the frame's planning
//! threads read while fragment canvases plan (see `canvas.rs`); every write
//! (images, deferred rasters, render nodes, the glyph atlas, options) happens
//! on the caller's thread between those phases, when it holds the only handle.
//! A frame records the fragment canvases rendered on the caller's thread,
//! then the root canvas and its drawable pass (a side render: its scratch
//! canvas) into one recorder, submitted once; only fragment canvases
//! rendered on planning threads add recorders of their own, submitted
//! before it (after the one holding the levels below them). Each canvas's
//! per-frame arrays go straight into its streams, so no frame records a
//! copy for them. The GPU frame timer's start timestamp is a stamp-only pass
//! submitted before every pass of the frame (fragment canvases' worker
//! recorders included); the final drawable pass takes its end.

#[cfg(wasm)]
use std::rc::Rc;
use std::{
	borrow::Cow,
	collections::VecDeque,
	hash::Hash,
	ops::Range,
	sync::{Arc, OnceLock, Weak},
};

use parking_lot::Mutex;
use stencil_color::{PremulRgba, Rgba};
#[cfg(native)]
use stencil_color::{PremulRgba8, Rgba8};
use stencil_hash::HashMap;
use stencil_math::{Rect, Vec2};

use crate::{
	DeferredRaster, Gpu, Presented, RenderOptions, Surface,
	atlas::{Atlas, AtlasGeometry, GlyphPass},
	canvas::{
		Access, Canvas, Compose, Encoding, Env, FragViews, Fragments, Piece, Published, Recorded,
		Recycler, Rendered, View,
	},
	custom::{FilterDesc, FilterKind, PaintDesc, PaintKind},
	damage::mix,
	gpu::{
		self, Bind, Blend, Caps, Entry, EntryKind, Factor, Format, LayoutDesc, Load, PassDesc,
		SamplerDesc, Stages, Store, TextureCopy, TextureDesc, TextureWrite, Topology, Uses,
	},
	gpu_types::{FParams, Globals, fmode},
	image::{ImageData, ImageFormat, ImageRegion},
	limits,
	scene::{BlendMode, FragmentId, GlyphSource, ImageId, ImageLease, ImageRetirement, Scene},
	surface::Acquired,
};

/// Internal render target format; drawables may use BGRA instead.
pub const TARGET_FORMAT: Format = Format::Rgba8;
/// Most texel bytes of freed images [`Renderer::remove_image`] keeps for
/// [`Renderer::upload_image`] to write into again.
const FREE_IMAGE_BYTES: u64 = 16 << 20;
/// Stride of one dynamic-offset uniform slot.
pub const SLOT: u64 = 256;
/// Most scratch canvases side renders keep (one per pixel size, least
/// recently used dropped first).
const SCRATCH: usize = 4;
/// Window frames a scratch canvas outlives its last side render.
const SCRATCH_FRAMES: u64 = 600;
/// Whether window frames are shown ahead ([`Renderer::present`]): handed
/// whole to the courier thread, which submits and presents them.
///
/// Android: its buffer queue holds whoever presents a frame until the GPU
/// finished the one before, and finishing and submitting a frame's passes
/// takes as long again, on a display that asks for a frame every 8 ms.
///
/// macOS: replaying a frame's passes into Metal and committing its command
/// buffer is most of a frame's present, which the frame's thread would
/// otherwise wait out. Not a frame presented inside its Core Animation
/// transaction (`CAMetalLayer.presentsWithTransaction`: native views moving
/// with it, a live resize), which presents on the thread committing that
/// transaction.
///
/// Windows: replaying passes onto the Direct3D 11 immediate context,
/// signaling its fence (`ID3D11DeviceContext4::Signal`), flushing, and
/// calling `IDXGISwapChain::Present` can stall for seconds during GPU/DWM
/// contention or driver flushes. Linux Vulkan: `vkQueuePresentKHR` can block
/// inside the WSI or driver for seconds (on llvmpipe it waits for CPU
/// rasterization; a compositor can hold buffers). Handing the submission to
/// the courier keeps the UI thread responsive, and [`Surface::buffer_free`]
/// defers the next frame while it is in flight. Linux OpenGL already
/// presents on its own GL worker thread. The other hosts present without
/// waiting.
#[cfg(native)]
const SHOW_AHEAD: bool = cfg!(any(
	target_os = "android",
	target_os = "macos",
	target_os = "windows",
	target_os = "linux"
));
/// The primitive shader's source up to its `paint_main`, which follows: the
/// built-in paints' (`prim_paint.wgsl`) or a registered paint kind's.
const PRIM_SOURCE: &str = concat!(
	include_str!("shaders/shape_math.wgsl"),
	"\n",
	include_str!("shaders/shape_data.wgsl"),
	"\n",
	include_str!("shaders/common.wgsl"),
	"\n",
	include_str!("shaders/prim.wgsl"),
	"\n",
);
/// A registered filter pass's source up to its `filter_main`.
const FILTER_SOURCE: &str = include_str!("shaders/filter_common.wgsl");
/// A spatial registered filter pass's source up to its `filter_main`: the
/// shape SDF and the plane mapping helpers too.
const SPATIAL_FILTER_SOURCE: &str = concat!(
	include_str!("shaders/shape_math.wgsl"),
	"\n",
	include_str!("shaders/shape_data.wgsl"),
	"\n",
	include_str!("shaders/filter_common.wgsl"),
	"\n",
	include_str!("shaders/filter_spatial.wgsl"),
);

/// A texture referenced by planned draws and filter passes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Tex {
	/// 1x1 transparent placeholder.
	Dummy,
	/// Index into the target pool.
	Pool(usize),
	/// A cached layer raster, by content key.
	Cache(u64),
	/// A backdrop-filter result atlas (one or more layers' results), by id.
	Backdrop(u64),
	/// The planning canvas's persistent frame (its root surface), redrawn
	/// only where damaged.
	Frame,
	/// An uploaded image, by id.
	Image(u64),
	/// The persistent frame of a fragment's canvas (planned before the
	/// canvases that composite it).
	Fragment(FragmentId),
	/// The planning canvas's sense row: backdrop statistics read back after
	/// the frame ([`crate::sense`]).
	Sense,
}

/// Which pipeline a draw uses.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Pipe {
	/// The primitive uber-shader.
	Prim,
	/// The primitive uber-shader specialized for draws without retained paths
	/// or `ShapeSet` clips, so most UI fragments skip that coverage machinery.
	PrimPathless,
	/// Solid, untransformed atlas text without the other primitives' shading
	/// occupying shader registers.
	Text,
	/// [`Pipe::Text`] with `ClearType` glyphs among it: two passes per draw
	/// ([`Raster::passes`]), the first darkening each channel of the
	/// target by its own coverage, the second adding the ink.
	#[cfg(windows)]
	TextLcd,
	/// Solid rounded boxes and borders.
	Rect,
	/// Solid rounded fills, without border-pattern machinery.
	Fill,
	/// Pixel-aligned solid rectangle with no edge or clip coverage.
	Solid,
	/// Pixel-aligned RGBA image with linear sampling and opacity only.
	Image,
	/// Analytic box shadows without the other primitives' shading.
	Shadow,
	/// A box shadow too sharp to blur (under a tenth of a device px of sigma),
	/// its instance read once per vertex.
	ShadowSharp,
	/// An unclipped blurred outer box shadow, its instance read once per
	/// vertex.
	ShadowSimple,
	/// Layer/backdrop composite with a blend mode.
	Comp(BlendMode),
	/// Fixed-function blend with rounded clip chains, including local backdrop
	/// shapes.
	CompactComp(BlendMode),
	/// Borderless fill with a built-in or registered paint under rounded clips.
	PaintedFill(Option<PaintKind>),
	/// Solid fill whose clips include shape sets but no retained paths.
	ShapeFill,
	/// Solid retained path with only rounded clips.
	SolidPath,
	/// Painted retained path with only rounded clips.
	PaintedPath,
	/// Normal-blend composite whose shape and clips are rounded rects (no
	/// `ShapeSet` or retained path), reading its instance once per vertex.
	CompPathless,
	/// Pixel-aligned composites wholly inside their clips: a plain texture
	/// copy with opacity.
	CompBlit,
	/// Upright unmasked composite inside its square clips, antialiased along
	/// its source's edges alone.
	CompEdgeBlit,
	/// [`Pipe::CompBlit`] through a linear mask.
	CompLinearMask,
	/// Upright unmasked composite within one rounded rect: its own shape or
	/// its parent's clip.
	CompRRect,
	/// Upright unmasked backdrop result within one rounded rect.
	CompBackdrop,
	/// The destination-out punch under a [`Pipe::CompBackdrop`].
	CompBackdropPunch,
	/// The primitive uber-shader with a registered paint kind's paint.
	Paint(PaintKind),
}

impl Pipe {
	/// Whether its instances are composites (`Canvas::comps`).
	pub(crate) const fn composites(self) -> bool {
		matches!(
			self,
			Self::Comp(_)
				| Self::CompactComp(_)
				| Self::CompPathless
				| Self::CompBlit
				| Self::CompEdgeBlit
				| Self::CompLinearMask
				| Self::CompRRect
				| Self::CompBackdrop
				| Self::CompBackdropPunch
		)
	}

	/// Whether it can leave a pixel of an opaque target less than opaque.
	pub(crate) const fn lowers_alpha(self) -> bool {
		match self {
			Self::Comp(mode) | Self::CompactComp(mode) => {
				!matches!(mode, BlendMode::Normal | BlendMode::Plus | BlendMode::Screen)
			},
			Self::CompBackdropPunch => true,
			_ => false,
		}
	}
}

/// An instanced draw: `range` indexes `prims` or `comps` depending on `pipe`.
#[derive(Clone, Debug)]
pub struct Draw {
	pub pipe:   Pipe,
	pub tex:    Tex,
	pub range:  Range<u32>,
	/// Where its instances can write pixels, in the logical px of the surface
	/// it draws into: [`Canvas::encode`] skips it for damage rects it misses.
	pub bounds: crate::Rect,
}

/// A GPU operation in execution order.
#[derive(Clone, Debug)]
pub enum Op {
	/// Render pass drawing instances into a target.
	Pass {
		target:  Tex,
		extent:  [u32; 2],
		globals: u32,
		clear:   Option<PremulRgba>,
		draws:   Vec<Draw>,
	},
	/// A destination-reading composite. Copies just the affected texels
	/// to `scratch` before drawing back into `target`.
	Blend {
		target:  Tex,
		extent:  [u32; 2],
		globals: u32,
		scratch: Tex,
		rect:    [u32; 4],
		source:  Tex,
		mode:    BlendMode,
		comp:    u32,
	},
	/// Full-target filter pass: the built-in filter shader, or a registered
	/// filter's (`kind`).
	Filter {
		target: Tex,
		extent: [u32; 2],
		params: u32,
		src:    Tex,
		aux:    Tex,
		kind:   Option<FilterKind>,
	},
	/// One graph primitive over a cleared pooled image.
	Graph {
		target:  Tex,
		extent:  [u32; 2],
		scissor: [u32; 4],
		params:  u32,
		src:     Tex,
		aux:     Tex,
	},
	/// Texel copy of `src`'s top-left `extent` into `dst`.
	Copy { src: Tex, dst: Tex, extent: [u32; 2] },
	/// One render pass drawing several scissored slots into a cleared target,
	/// each with its own pass globals (backdrop sources packed in an atlas).
	Compose { target: Tex, extent: [u32; 2], slots: Vec<Slot> },
	/// Backdrop extraction of several regions of `src` into a cleared atlas:
	/// one scissored filter draw per `(params, rect)`.
	Extract { target: Tex, extent: [u32; 2], src: Tex, slots: Vec<(u32, [u32; 4])> },
	/// Liquid glass over the regions of a backdrop atlas `src`, whose wide
	/// blur is `aux`, into a cleared atlas: one scissored glass draw per
	/// `(params, rect)` ([`crate::Glass`]).
	Glass { target: Tex, extent: [u32; 2], src: Tex, aux: Tex, slots: Vec<(u32, [u32; 4])> },
}

/// One scissored slot of an [`Op::Compose`].
#[derive(Clone, Debug)]
pub struct Slot {
	/// Pass globals mapping the slot's logical px into the target.
	pub globals: u32,
	/// Scissor rect `[x, y, w, h]`, device px.
	pub rect:    [u32; 4],
	pub draws:   Vec<Draw>,
}

/// A render target texture with the bindings that sample it.
#[derive(Debug)]
pub struct Target {
	pub texture:  gpu::Texture,
	pub bind:     gpu::Bindings,
	pub w:        u32,
	pub h:        u32,
	/// A pool slot handed out to an operation planned this frame and not
	/// released yet.
	pub busy:     bool,
	/// Last frame a previous user released this slot. Its queued passes
	/// still name the slot until the frame ends, even after reacquisition.
	pub released: u64,
	/// Last frame it was handed out or returned free: a free target's idle
	/// time runs from it (a cache raster held for long and given back
	/// starts a fresh idle time).
	pub used:     u64,
}

impl Target {
	/// Texel bytes of its texture.
	pub(crate) fn bytes(&self) -> u64 {
		u64::from(self.w) * u64::from(self.h) * u64::from(TARGET_FORMAT.texel_bytes())
	}
}

/// A cached layer raster (after the layer's filters and minification).
#[derive(Debug)]
pub struct CacheEntry {
	pub target:   Target,
	/// Texel rect `[x0, y0, w, h]` of the raster (before minification),
	/// relative to the texel the layer's anchor falls in.
	pub rect:     [i64; 4],
	pub scale:    f32,
	pub offset:   Vec2,
	/// Minification factor applied after filters.
	pub factor:   f32,
	/// Used extent of `target`.
	pub ext:      [u32; 2],
	/// Frame that rendered it.
	pub created:  u64,
	/// Last frame that sampled it.
	pub used:     u64,
	/// Its passes run in planning order (it was planned outside every
	/// see-through surface), so later layers of the frame it was rendered
	/// in may sample it too.
	pub ordered:  bool,
	/// Every glyph drawn into it found atlas room; a raster missing glyphs
	/// is drawn again next frame instead of reused.
	pub complete: bool,
	/// What was drawn into it: `(bounds, hash)` per item, in its local px
	/// relative to the texel its anchor falls in.
	pub items:    Vec<(crate::Rect, u64)>,
	/// Cache entries of the layers nested in it: kept while it is reused.
	pub nested:   Vec<u64>,
	/// For a fragment layer's blurred band, the canvas tiles it was
	/// filtered from (hashed): the band is filtered again into the same
	/// target when they change. 0 for any other raster.
	pub content:  u64,
}

/// A cached backdrop-filter result: a slot of a backdrop atlas.
#[derive(Debug)]
pub struct BackdropEntry {
	/// Atlas holding the result (`Canvas::backdrop_atlases`).
	pub atlas:    u64,
	/// Texel origin of the result (region plus margins) in the atlas.
	pub origin:   [u32; 2],
	/// Frame that rendered it.
	pub created:  u64,
	/// Last frame that sampled it.
	pub used:     u64,
	/// Every filter in this backdrop's chain had its pipeline compiled;
	/// `false` when a deferred pipeline was skipped while warming in the
	/// background so a later frame re-renders the backdrop once it lands.
	pub complete: bool,
}

/// A texture of backdrop-filter results, filtered in one batch.
#[derive(Debug)]
pub struct BackdropAtlas {
	pub target: Target,
	/// Extent the slots are placed in, before `factor`.
	pub ext:    [u32; 2],
	/// How much smaller `target` holds it: a chain ending in a blur keeps the
	/// blur's own resolution, and composites interpolate it.
	pub factor: f32,
	/// Last frame that rendered or sampled one of its results.
	pub used:   u64,
}

/// Renderer-local pixels for an immutable deferred source.
#[derive(Debug)]
pub struct DeferredRasterCache {
	/// Tracks the source's lifetime without keeping it alive.
	pub source:  Weak<dyn DeferredRaster>,
	/// Uploaded tiles available for reuse at matching scales.
	pub entries: Vec<DeferredRasterEntry>,
}

/// One uploaded tile and the region it can satisfy on later draws.
#[derive(Debug)]
pub struct DeferredRasterEntry {
	/// Requested pixel-grid rectangle in source-local coordinates.
	pub rect:   [i64; 4],
	/// Device pixels per source-local unit.
	pub scale:  f32,
	/// Actual placement returned by the source.
	pub bounds: crate::Rect,
	/// The tile's renderer-owned image.
	pub image:  crate::ImageId,
	/// Most recent frame to reference the tile.
	pub used:   u64,
}

/// An uploaded image.
#[derive(Debug)]
pub struct ImageEntry {
	pub texture: gpu::Texture,
	pub bind:    gpu::Bindings,
	pub a8:      bool,
	/// Texel size.
	pub size:    [u32; 2],
	pub format:  Format,
	mips:        u32,
	/// Bumped by [`Renderer::update_image`] each time it rewrites texels:
	/// content hashes name an image by id and version
	/// ([`crate::damage::image_hash`]).
	pub version: u64,
}

/// Premultiplied GPU pixels and their sampling binding, not yet registered with
/// a renderer.
///
/// Move this between renderers on the same logical device
/// after the producing queue completes; [`Renderer::adopt_image`] needs no
/// GPU upload, copy, or binding creation.
#[derive(Debug)]
pub struct PreparedImage {
	// The fault log is unique to an open device, shared by all its queues.
	// Keep it (not the worker queue) to reject foreign or failed captures.
	device: Arc<gpu::Faults>,
	mark:   u64,
	entry:  ImageEntry,
}

impl ImageEntry {
	/// A sampled render result and its already-created binding.
	const fn rendered(texture: gpu::Texture, bind: gpu::Bindings) -> Self {
		let size = texture.size();
		Self { texture, bind, a8: false, size, format: TARGET_FORMAT, mips: 1, version: 0 }
	}

	/// Texel bytes.
	fn bytes(&self) -> u64 {
		let [mut w, mut h] = self.size;
		let bpp = u64::from(self.format.texel_bytes());
		let mut bytes = u64::from(w) * u64::from(h) * bpp;
		for _ in 1..self.mips {
			w = (w / 2).max(1);
			h = (h / 2).max(1);
			bytes += u64::from(w) * u64::from(h) * bpp;
		}
		bytes
	}
}

/// Freed images whose textures and bindings
/// [`Renderer::upload_image`] reuses for an image of the same size and
/// format (a raster replaced every frame then only writes texels), oldest
/// first, at most [`FREE_IMAGE_BYTES`] of them.
#[derive(Debug, Default)]
struct FreeImages {
	entries: VecDeque<ImageEntry>,
	bytes:   u64,
}

impl FreeImages {
	/// Keeps `entry` for reuse, dropping the oldest beyond the byte budget.
	fn put(&mut self, entry: ImageEntry) {
		let bytes = entry.bytes();
		if bytes > FREE_IMAGE_BYTES {
			return;
		}
		self.bytes += bytes;
		self.entries.push_back(entry);
		while self.bytes > FREE_IMAGE_BYTES {
			let Some(old) = self.entries.pop_front() else {
				break;
			};
			self.bytes -= old.bytes();
		}
	}

	/// Drops every image kept for reuse.
	fn clear(&mut self) {
		self.entries.clear();
		self.bytes = 0;
	}

	/// Takes the most recently freed image of `size` and `format`.
	fn take(&mut self, size: [u32; 2], format: Format, mips: u32) -> Option<ImageEntry> {
		let i = self
			.entries
			.iter()
			.rposition(|e| e.size == size && e.format == format && e.mips == mips)?;
		let entry = self.entries.remove(i)?;
		self.bytes -= entry.bytes();
		Some(entry)
	}
}

/// The primitive, composite and filter pipelines drawing into targets of one
/// sample count.
#[derive(Clone, Debug)]
pub struct Raster {
	format:             Format,
	pub(crate) samples: u32,
	prim:               gpu::Pipeline,
	prim_pathless:      gpu::Pipeline,
	compact:            Option<Box<CompactRaster>>,
	comp_pathless:      gpu::Pipeline,
	/// `None` with MSAA, which draws none of them.
	narrow:             Option<Box<NarrowRaster>>,
	text:               gpu::Pipeline,
	/// [`Pipe::TextLcd`]'s two passes, in order.
	#[cfg(windows)]
	text_lcd:           [gpu::Pipeline; 2],
	rect:               gpu::Pipeline,
	fill:               gpu::Pipeline,
	solid:              gpu::Pipeline,
	image:              gpu::Pipeline,
	shadow:             gpu::Pipeline,
	shadow_sharp:       gpu::Pipeline,
	shadow_simple:      gpu::Pipeline,
	comp_normal:        gpu::Pipeline,
	comp_blend:         gpu::Pipeline,
	comp_source_out:    gpu::Pipeline,
	comp_screen:        gpu::Pipeline,
	comp_exclusion:     gpu::Pipeline,
	comp_xor:           gpu::Pipeline,
	comp_knockout:      gpu::Pipeline,
	comp_mask:          gpu::Pipeline,
	comp_plus:          gpu::Pipeline,
	pub(crate) filter:  gpu::Pipeline,
	/// The primitive pipelines of the registered paint kinds, by
	/// [`PaintKind::slot`]. Each slot is `None` only while Direct3D 11
	/// phase-2 background warming is still compiling it (the pipeline lives
	/// in [`Warm::paints`]).
	paints:             Vec<Option<gpu::Pipeline>>,
}

/// Pipelines, layouts and fixed resources. Cloning shares the handles: every
/// renderer on a device starts from the one [`crate::Gpu::warm`] built.
#[derive(Clone, Debug)]
pub struct Pipelines {
	/// The bindings of the primitive and composite pipelines: the pass
	/// globals, the per-frame arrays, the glyph atlases, the sampler and,
	/// where the device binds them, the kept paths' rows ([`MAIN_GROUP`],
	/// [`main_entries`]), then the texture a draw samples
	/// ([`TEXTURE_GROUP`]).
	pub(crate) main_layout:   gpu::Layout,
	/// The main layout plus a bounded destination texture for shader blends.
	blend_layout:             gpu::Layout,
	/// The bindings of the filter pipelines: the pass's parameters, the
	/// sampler and the data rows ([`FILTER_GROUP`]), then its source and
	/// auxiliary textures (a [`TEXTURE_GROUP`] each).
	pub(crate) filter_layout: gpu::Layout,
	filter_module:            gpu::Shader,
	/// Single-sample pipelines: every pass without MSAA.
	pub(crate) base:          Raster,
	/// [`Raster::filter`] of `base` narrowed to 1:1 backdrop extraction.
	pub(crate) extract_1x:    gpu::Pipeline,
	/// Multisampled pipelines for [`Op::Pass`]es while MSAA is on.
	msaa:                     Option<Raster>,
	/// Pipelines drawing a window frame's root canvas straight into a
	/// drawable of a format besides [`TARGET_FORMAT`] ([`Self::drawable`]).
	drawables:                Vec<Raster>,
	blit:                     HashMap<Format, gpu::Pipeline>,
	/// [`Self::blit`]'s copy blended over what the final pass holds, for the
	/// fragment canvases it draws itself, by drawable format and samples.
	blit_over:                HashMap<(Format, u32), gpu::Pipeline>,
	/// The registered filter passes this renderer has synced
	/// ([`Self::sync_custom`]), by [`FilterKind::slot`]: the slots in
	/// [`Warm::filters`], shared by every renderer on the device.
	filters:                  Vec<Arc<CustomFilter>>,
	pub(crate) sampler:       gpu::Sampler,
	/// Where [`Self::blit`], [`Self::blit_over`] and
	/// [`Self::prepare_drawable`] find what they build: shared by every
	/// renderer on the device and filled ahead by [`Self::warm`].
	warm:                     Arc<Warm>,
}

/// A pipeline, or the pipelines of a [`Raster`], built once by whichever
/// needs it first: the warm-up ([`Pipelines::warm`]) or a frame. A frame
/// that finds the warm-up building it waits for that build rather than
/// compiling it again.
type Built<V> = Arc<OnceLock<V>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EffectState {
	Ready,
	Pending,
	Disabled,
}

impl EffectState {
	const fn pipeline(pipeline: &gpu::Pipeline) -> Self {
		if pipeline.is_void() {
			Self::Disabled
		} else {
			Self::Ready
		}
	}
}

/// What window frames build for their drawable's format as they first draw
/// into it ([`Pipelines::blit`], [`Pipelines::blit_over`],
/// [`Pipelines::prepare_drawable`]).
#[derive(Default)]
struct Warm {
	graph:       OnceLock<gpu::Pipeline>,
	glass:       OnceLock<gpu::Pipeline>,
	noise:       OnceLock<crate::turbulence_render::TurbulencePipe>,
	#[cfg(all(windows, feature = "custom-gpu"))]
	nodes:       OnceLock<crate::node::NodePipelines>,
	/// Copies of the filter shader ([`copy_pipeline`]), by format, sample
	/// count and whether they blend over.
	copies:      Mutex<HashMap<(Format, u32, bool), Built<gpu::Pipeline>>>,
	/// Pipelines drawing straight into a drawable, by format and sample
	/// count.
	rasters:     Mutex<HashMap<(Format, u32), Built<Raster>>>,
	/// Every registered filter pass with a slot, by [`FilterKind::slot`]:
	/// [`Pipelines::sync_custom`] appends the ones registered since and
	/// starts building them.
	filters:     Mutex<Vec<Arc<CustomFilter>>>,
	/// Single-sample (`center`) Direct3D 11 pipelines of registered paint
	/// kinds, built lazily in phase 2 ([`Pipelines::warm_rest`]) so their full
	/// uber-shader FXC compiles do not delay frame 1.
	#[cfg(windows)]
	paints:      Mutex<Vec<Arc<CustomPaint>>>,
	/// True while the phase-2 background warm-up ([`Pipelines::warm_rest`])
	/// is compiling non-essential pipelines (glass, filter graph, turbulence,
	/// custom filters; on Direct3D 11 also custom paints, models and MSAA
	/// rasters) after the first frame: Direct3D 11 compiles them with FXC
	/// and Metal cold (after an update) for seconds on Intel Macs. Frames
	/// drawing a not-yet-compiled effect while this is true skip that effect
	/// instead of stalling the UI thread on its compile and redraw as each
	/// pipeline lands.
	#[cfg(native)]
	warming:     std::sync::atomic::AtomicBool,
	/// Bumped whenever a deferred pipeline finishes compiling in the
	/// background, so windows that skipped it wake and redraw.
	#[cfg(native)]
	ready_epoch: std::sync::atomic::AtomicU64,
	/// Wakes registered by windows on this device to redraw as phase-2
	/// pipelines land.
	#[cfg(native)]
	wakes:       Mutex<Vec<Box<dyn Fn() + Send + Sync>>>,
}

impl std::fmt::Debug for Warm {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		let mut s = f.debug_struct("Warm");
		s.field("graph", &self.graph.get().is_some())
			.field("glass", &self.glass.get().is_some())
			.field("noise", &self.noise.get().is_some());
		#[cfg(native)]
		s.field("warming", &self.warming.load(std::sync::atomic::Ordering::Relaxed))
			.field("ready_epoch", &self.ready_epoch.load(std::sync::atomic::Ordering::Relaxed));
		s.finish_non_exhaustive()
	}
}

#[cfg(native)]
impl Warm {
	/// Whether phase 2 is under way ([`Pipelines::warming`]).
	fn warming(&self) -> bool {
		self.warming.load(std::sync::atomic::Ordering::Acquire)
	}

	fn notify_ready(&self) {
		self
			.ready_epoch
			.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
		let wakes = self.wakes.lock();
		for wake in wakes.iter() {
			wake();
		}
	}
}

/// A registered filter pass and its pipeline, built once by whichever needs
/// it first: the background build [`Pipelines::sync_custom`] starts, or a
/// frame drawing the pass ([`Pipelines::filter`]), which waits for a build
/// in flight rather than compiling it again.
#[derive(Debug)]
struct CustomFilter {
	label:    &'static str,
	wgsl:     Cow<'static, str>,
	spatial:  bool,
	pipeline: OnceLock<gpu::Pipeline>,
}

/// A registered paint kind's Direct3D 11 single-sample pipeline, compiled in
/// phase 2 so its full uber-shader FXC compile does not hold back frame 1.
#[cfg(windows)]
#[derive(Debug)]
struct CustomPaint {
	label:    &'static str,
	wgsl:     Cow<'static, str>,
	pipeline: OnceLock<gpu::Pipeline>,
}

#[cfg(windows)]
impl CustomPaint {
	fn ready(&self) -> Option<&gpu::Pipeline> {
		self.pipeline.get()
	}

	fn pipeline(&self, device: &gpu::Device, main_layout: &gpu::Layout) -> &gpu::Pipeline {
		self.pipeline.get_or_init(|| {
			let module =
				sampled_shader(device, self.label, &format!("{PRIM_SOURCE}{}", self.wgsl), 1, true);
			let spec = Spec::paint(self.label, main_layout, &module, TARGET_FORMAT, 1);
			device.effect_pipeline(&spec.desc())
		})
	}
}

impl CustomFilter {
	/// The pass's pipeline, drawing with `layout` ([`Pipelines`]'s filter
	/// layout): built now unless it is or is being built.
	fn pipeline(&self, device: &gpu::Device, layout: &gpu::Layout) -> &gpu::Pipeline {
		self.pipeline.get_or_init(|| {
			let label = self.label;
			let _span = tracing::debug_span!("custom_filter", label).entered();
			let head = if self.spatial {
				SPATIAL_FILTER_SOURCE
			} else {
				FILTER_SOURCE
			};
			let module = effect_shader(
				device,
				label,
				&format!("{head}\n{}\n{}", self.wgsl, include_str!("shaders/filter_custom.wgsl")),
			);
			let spec = Spec {
				label,
				layout,
				module: &module,
				vs: "vs_full",
				fs: "fs_custom",
				format: TARGET_FORMAT,
				blend: None,
				topology: Topology::Triangles,
				samples: 1,
				pathless: false,
			};
			device.effect_pipeline(&spec.desc())
		})
	}
}

/// The slot of `key`, empty when new.
fn slot<K: Eq + Hash, V>(slots: &Mutex<HashMap<K, Built<V>>>, key: K) -> Built<V> {
	Arc::clone(slots.lock().entry(key).or_default())
}

/// The slot of `key` when it is new: nothing built it or is building it.
#[cfg(native)]
fn claim<K: Eq + Hash, V>(slots: &Mutex<HashMap<K, Built<V>>>, key: K) -> Option<Built<V>> {
	match slots.lock().entry(key) {
		std::collections::hash_map::Entry::Occupied(_) => None,
		std::collections::hash_map::Entry::Vacant(vacant) => {
			Some(Arc::clone(vacant.insert(Arc::default())))
		},
	}
}

/// The copy of the filter shader (`module`, `layout`) into a
/// `samples`-sample `format` target, replacing what it holds or (`over`)
/// blended over it.
fn copy_pipeline(
	device: &gpu::Device,
	layout: &gpu::Layout,
	module: &gpu::Shader,
	format: Format,
	over: bool,
	samples: u32,
) -> gpu::Pipeline {
	let spec = Spec {
		label: if over {
			"stencil blit over"
		} else {
			"stencil blit"
		},
		layout,
		module,
		vs: "vs_full",
		fs: "fs_copy",
		format,
		blend: over.then_some(Blend::OVER),
		topology: Topology::Triangles,
		samples,
		pathless: false,
	};
	device.pipeline(&spec.desc())
}

/// Handle to [`Shared`]: `Arc` where planning threads share it, `Rc` on
/// wasm32 (one thread; WebGPU handles are `!Send` there).
#[cfg(native)]
pub type SharedRef = Arc<Shared>;
#[cfg(wasm)]
pub type SharedRef = Rc<Shared>;

/// State every canvas plans and encodes against: pipelines, the glyph atlas,
/// images, deferred rasters, render nodes, the frame counter and
/// options-derived edges.
#[derive(Debug)]
pub struct Shared {
	pub(crate) pipes:            Pipelines,
	pub(crate) atlas:            Atlas,
	/// 1x1 transparent placeholder target.
	pub(crate) dummy:            Target,
	pub(crate) images:           HashMap<u64, ImageEntry>,
	/// Changes to externally addressable image contents.
	pub(crate) image_epoch:      u64,
	pub(crate) path_store:       crate::path::PathStore,
	/// Values of the layers' animated slots ([`Renderer::set_slot`]).
	pub(crate) slots:            crate::slots::Slots,
	free_images:                 FreeImages,
	/// Imported images ([`Renderer::import_image`]) and those let go of
	/// until they go back.
	#[cfg(target_os = "macos")]
	pub(crate) externals:        crate::external::Externals,
	retired_images:              Arc<Mutex<Vec<ImageId>>>,
	image_leases:                HashMap<u64, Weak<ImageRetirement>>,
	next_image:                  u64,
	pub(crate) deferred_rasters: HashMap<u64, DeferredRasterCache>,
	/// External render nodes' renders, by [`crate::node::NodeRef::key`].
	#[cfg(feature = "custom-gpu")]
	pub(crate) nodes:            HashMap<usize, crate::node::NodeGpu>,
	/// What each kind of render node keeps per renderer
	/// ([`crate::NodeUpload::state`]).
	#[cfg(feature = "custom-gpu")]
	pub(crate) node_states:      crate::node::NodeStates,
	/// Scratch of [`crate::node::Shared::retire_nodes`]: surviving render
	/// image -> last frame drawn, kept for its capacity.
	#[cfg(feature = "custom-gpu")]
	pub(crate) drawn:            HashMap<u64, u64>,
	/// Counter of planned frames (window frames and side renders).
	pub(crate) frame:            u64,
	pub(crate) max_dim:          u32,
	/// Keep OpenGL's llvmpipe sampler specialization stable across target
	/// resizes.
	pub(crate) avoid_pot:        bool,
	/// Edge coverage slope of [`Op::Pass`] draws ([`Globals::edge`]): MSAA
	/// narrows it to the sample spacing, anti-aliasing off makes it a step.
	pub(crate) edge:             f32,
	/// Edge coverage slope of single-sample [`Op::Compose`] draws.
	pub(crate) pixel_edge:       f32,
	/// Canvases keep their per-frame arrays in a stream per binding
	/// ([`splits_frame_data`]).
	pub(crate) split:            bool,
	/// Free render targets any canvas takes on a miss of its own pool.
	pub(crate) recycler:         Recycler,
	/// The frame's background, opaque (over black): the scene's
	/// [`Scene::ground`] over the clear color. What a sensing layer's
	/// statistics take to lie behind where its backdrop root (an isolating
	/// layer, a fragment canvas) left the backdrop transparent
	/// ([`crate::sense`]).
	pub(crate) sense_under:      [f32; 3],
	/// Window samples can yield to interaction; offscreen ones must settle.
	pub(crate) window_senses:    bool,
}

/// A side render's canvas, reused by later side renders of its size.
#[derive(Debug)]
pub struct Scratch {
	/// Size of its frame target, device px.
	px:                [u32; 2],
	/// Last frame that rendered with it.
	used:              u64,
	pub(crate) canvas: Canvas,
}

/// A window frame's recorded passes, not yet submitted: the fragment canvases'
/// work and the open recorder holding the root canvas's passes.
#[derive(Debug)]
struct Work {
	rendered: Rendered,
	commands: gpu::Commands,
}

/// Work this renderer handed its courier thread with no present
/// ([`Renderer::submitting`]), and what ends once the courier submitted it
/// ([`Renderer::finish_shown`]).
#[cfg(any(windows, target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Held {
	/// The passes of a window frame that showed nothing
	/// ([`Renderer::present`]): every canvas ends its frame.
	Window,
	/// A side render into the scratch canvas of this size
	/// ([`Renderer::render_to_texture`]): it and the fragment canvases it
	/// planned end theirs.
	Side([u32; 2]),
}

/// The drawable a window frame is drawn for: the document's place in it
/// (device px), its format and how the surface composites it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Placement {
	size:   [u32; 2],
	origin: Option<[u32; 2]>,
	format: Format,
	/// Whether the surface is opaque rather than composited with its alpha;
	/// `None` for an offscreen target, which no screen shows.
	opaque: Option<bool>,
}

impl Placement {
	/// The configured, nonempty content of the surface.
	fn of(surface: &Surface) -> Option<Self> {
		let [left, top, w, h] = surface.content_rect();
		(surface.configured && w != 0 && h != 0).then_some(Self {
			size:   [w, h],
			origin: surface.content.map(|_| [left, top]),
			format: surface.format(),
			opaque: Some(surface.config.opaque),
		})
	}

	/// How a frame drawn and presented together composes: straight into the
	/// drawable when its format resolves `samples` and one clear serves the
	/// whole surface, system bars included.
	fn immediate(self, gpu: &Gpu, samples: u32, clear: Rgba) -> Compose {
		if (self.origin.is_none() || clear == clear.clamp()) && resolves(gpu, samples) {
			Compose::Drawable { origin: self.origin.unwrap_or_default() }
		} else {
			Compose::Present
		}
	}
}

/// What a presented window frame put on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Screen {
	version:    u64,
	placement:  Placement,
	background: PremulRgba,
}

/// A window frame recorded up to its final pass into the drawable.
#[derive(Debug)]
struct Drawn {
	/// Earlier passes until submitted ([`Renderer::submit_drawn`]).
	work:           Option<Work>,
	/// Rows written by this frame. Keep them here even when its passes
	/// submit ahead: only its final presentation should release them to the
	/// reader.
	senses:         Vec<crate::sense::SenseBatch>,
	/// [`Renderer::frame_version`] once drawn.
	version:        u64,
	placement:      Placement,
	/// What the final pass clears the drawable to (premultiplied): the root
	/// canvas's clear, or around a copied root canvas what surrounds it.
	background:     PremulRgba,
	root:           Root,
	/// The fragment canvases the final pass draws over the root canvas, in
	/// paint order, which the root canvas left out ([`Rendered::pieces`]);
	/// `None` when the root canvas composited every fragment.
	pieces:         Option<Vec<Placed>>,
	/// [`Fragments::epoch`] once drawn: while it holds, the pieces' canvases
	/// are as drawn.
	epoch:          u64,
	/// The screen showed this frame when it was drawn, so the root canvas
	/// uploaded nothing: its final pass cannot draw.
	shown:          bool,
	/// Top-left surface-pixel regions `[x, y, w, h]` that changed relative to
	/// the previous frame drawn into the same retained root canvas (`None`:
	/// full or unknown).
	present_damage: Option<Vec<[u32; 4]>>,
}

/// How a window frame's root canvas reaches the drawable.
#[derive(Debug)]
enum Root {
	/// Its final pass draws straight into it, compositing these fragment
	/// canvases.
	Direct(FragViews),
	/// Copied from its retained frame with the filter params at this offset;
	/// `None` when it drew nothing under the pieces, which the clear paints.
	Blit(Option<u32>),
}

/// The multisampled attachment a window frame's root canvas draws into under
/// MSAA, resolved into the drawable in the same pass and never stored.
#[derive(Debug)]
struct Multisampled {
	texture: gpu::Texture,
	size:    [u32; 2],
	format:  Format,
	samples: u32,
	/// Bytes it holds: none where the GPU keeps it in tile memory.
	bytes:   u64,
}

/// A fragment canvas the final pass into the drawable draws 1:1
/// ([`Piece`]), as its canvas published it when the frame was drawn.
#[derive(Debug)]
struct Placed {
	id:        FragmentId,
	/// The canvas's target and its generation.
	published: Arc<Published>,
	/// Drawable px where the target's first texel lands.
	origin:    [i32; 2],
	/// Dynamic offset of its copy's filter parameters in the root canvas's.
	params:    u32,
	/// Drawable px it shows in (`[x, y, w, h]`).
	scissor:   [u32; 4],
}

/// Replays [`Scene`]s on the GPU: instanced primitives, layers, filters,
/// backdrop effects and readback.
#[derive(Debug)]
pub struct Renderer {
	/// Shared with planning threads only while a frame's fragment canvases
	/// plan; the caller's thread has it to itself otherwise (`shared_mut`).
	pub(crate) sh:            SharedRef,
	/// The window's canvas ([`Self::draw`], [`Self::render_offscreen`]).
	pub(crate) root:          Canvas,
	/// Canvases of [`Self::render_to_texture`] and [`Self::render_to_image`].
	pub(crate) scratch:       Vec<Scratch>,
	/// Canvases of the fragments frames draw.
	pub(crate) fragments:     Fragments,
	/// GPU frame timer ([`Renderer::set_gpu_timing`]).
	gpu_timer:                Option<crate::timing::GpuTimer>,
	/// Target of [`Renderer::render_offscreen`].
	offscreen:                Option<gpu::Texture>,
	/// The window frame [`Self::present`] has yet to put on screen.
	drawn:                    Option<Drawn>,
	/// The multisampled stand-in of the drawable under MSAA.
	multisampled:             Option<Multisampled>,
	/// Bumped by every window frame whose root canvas encoded anything, or
	/// whose final pass draws other fragment canvases, or other pixels of
	/// them, than the frame before (`composed`): what the window shows
	/// changed, or may have.
	pub(crate) frame_version: u64,
	/// What the last window frame's final pass drew besides the root canvas:
	/// a hash of its pieces' canvases, generations and places (`None`: none).
	composed:                 Option<u64>,
	/// What the drawable last presented shows, while nothing may have left the
	/// screen behind it ([`Self::forget_screen`]).
	screen:                   Option<Screen>,
	/// Whether the frame last presented had no hoisted pieces
	/// (`pieces.is_none()`) and was drawn through the retained root canvas
	/// (`Root::Blit`), so a follow-up retained-root frame without pieces can
	/// trust its root redraw rects as exact presentation damage relative to the
	/// last presented frame. Reset whenever `screen` is invalidated or a frame
	/// is skipped/not presented.
	present_damage_base:      Option<(Placement, PremulRgba)>,
	/// Side renders since the last window frame.
	side_renders:             u32,
	/// Render targets those side renders created.
	side_created:             u32,
	/// Phases and counters of the last render (window frame or side render).
	timings:                  crate::FrameTimings,
	/// The window frame presented last is the courier's to submit and
	/// present ([`Self::show_frame`]) and has not ended: it does, and its
	/// canvases with it, once that is done ([`Self::finish_shown`]).
	pub(crate) ending:        bool,
	/// Passes handed to the courier with no present, not yet landed: their
	/// canvases end their frame once they are ([`Self::finish_shown`]).
	#[cfg(any(windows, target_os = "linux"))]
	pub(crate) held:          Option<Held>,
	/// Time (ms) this thread waited for such frames since the last present.
	waited_ms:                f64,
	/// The last command buffer committed as the latest window frame began
	/// drawing: every earlier window frame's work is at or below it
	/// ([`Self::gpu_behind`]).
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	frames_before:            u64,
	/// `Warm::ready_epoch` observed when the last window frame skipped an
	/// effect still compiling in phase 2; `Some(_)` causes
	/// [`Self::pipelines_landed`] to report once a background shader lands.
	#[cfg(native)]
	pending_pipeline_epoch:   Option<u64>,
}

/// Lands the frame with the courier before the shared state drops: its
/// imported images ([`crate::external::Externals`]) go back once the GPU
/// ran every frame that may read them, which must be committed by then.
#[cfg(target_os = "macos")]
impl Drop for Renderer {
	fn drop(&mut self) {
		self.fragments.land();
	}
}

/// The shared state, for writing: no planning thread holds it between the
/// phases of a frame (workers drop their handles before reporting).
pub fn shared_mut(sh: &mut SharedRef) -> &mut Shared {
	SharedRef::get_mut(sh).expect("planning threads hold the shared state only while planning")
}

/// Edge ramp slope per device px that reads as a hard edge.
pub const HARD_EDGE: f32 = 1.0e4;

/// Milliseconds since `start`.
fn ms_since(start: web_time::Instant) -> f64 {
	start.elapsed().as_secs_f64() * 1000.0
}

/// Group 0 of the primitive and composite pipelines (`common.wgsl`): the
/// pass globals at a dynamic offset, the primitive, composite and data
/// arrays, the glyph atlases, the sampler and the rows of the paths kept
/// across frames ([`crate::path::PathStore`]), which a device that does not
/// bind them leaves out ([`main_entries`]).
const MAIN_GROUP: [Entry; 8] = [
	Entry {
		binding: 0,
		stages:  Stages::Both,
		kind:    EntryKind::Uniform { size: size_of::<Globals>() as u64, dynamic: true },
	},
	storage(1),
	storage(2),
	storage(3),
	texture(4, true),
	texture(5, true),
	Entry { binding: 6, stages: Stages::Fragment, kind: EntryKind::Sampler },
	Entry { stages: Stages::Fragment, ..storage(7) },
];

/// How many entries of [`MAIN_GROUP`] the group has on `device`: all, or
/// all but the last where its fragment stages read no storage array beside
/// the three per-frame ones ([`crate::path::PathStore::supported`]).
pub fn main_entries(device: &gpu::Device) -> usize {
	MAIN_GROUP.len() - usize::from(!crate::path::PathStore::supported(device))
}

/// A group of one sampled texture: what a draw samples, a filter pass's
/// source or its auxiliary texture. Every target, image and fragment canvas
/// has one set of bindings for it, whichever pipeline samples it.
const TEXTURE_GROUP: [Entry; 1] = [texture(0, false)];

/// Group 0 of the filter pipelines (`filter_common.wgsl`): the pass's
/// parameters at a dynamic offset, the sampler and the data rows.
const FILTER_GROUP: [Entry; 3] = [
	Entry {
		binding: 0,
		stages:  Stages::Fragment,
		kind:    EntryKind::Uniform { size: SLOT, dynamic: true },
	},
	Entry { binding: 1, stages: Stages::Fragment, kind: EntryKind::Sampler },
	storage(5),
];

const fn storage(binding: u32) -> Entry {
	Entry { binding, stages: Stages::Both, kind: EntryKind::Storage }
}

const fn texture(binding: u32, array: bool) -> Entry {
	Entry { binding, stages: Stages::Fragment, kind: EntryKind::Texture { array, filterable: true } }
}

/// PCI vendor id of `VMware`'s virtual `SVGA 3D` display adapter.
const VMWARE: u32 = 0x15ad;

/// Whether the per-frame arrays need a stream per binding (`FrameBuf`):
/// `VMware`'s SVGA 3D driver misreads uniform and storage bindings at nonzero
/// offsets into one shared buffer, so primitives decode from the wrong bytes
/// (oversized or missing text, stray gradient blocks).
/// [`GpuOptions::split_frame_data`](crate::GpuOptions::split_frame_data)
/// forces the split layout on other adapters or turns it off.
pub fn splits_frame_data(gpu: &Gpu) -> bool {
	split_policy(gpu.device.info().vendor, gpu.split_frame_data)
}

/// The split layout `forced`, else on `VMware`'s adapter (`vendor`) only.
fn split_policy(vendor: u32, forced: Option<bool>) -> bool {
	forced.unwrap_or(vendor == VMWARE)
}

/// A 2D shader module: the loop caps it reads ([`limits::wgsl`]), then `src`.
pub fn shader(device: &gpu::Device, label: &str, src: &str) -> gpu::Shader {
	build_shader(device, label, src, false)
}

pub(crate) fn effect_shader(device: &gpu::Device, label: &str, src: &str) -> gpu::Shader {
	build_shader(device, label, src, true)
}

fn build_shader(device: &gpu::Device, label: &str, src: &str, optional: bool) -> gpu::Shader {
	let src = limits::wgsl() + src;
	let src = if let Cow::Owned(patched) = crate::patch_wgsl(&src) {
		patched
	} else {
		src
	};
	let _span = tracing::debug_span!("shader", label, bytes = src.len()).entered();
	if optional {
		device.effect_shader(label, &src)
	} else {
		device.shader(label, &src)
	}
}

/// A `common.wgsl`-based module for targets of `samples` samples: its
/// `SAMPLING` interpolation is per sample under MSAA. `src` is followed by
/// the `path_row` of `device`: the one reading the rows of the paths kept
/// across frames where the main group binds them ([`main_entries`]), else
/// the one reading every path from the frame's data.
fn sampled_shader(
	device: &gpu::Device,
	label: &str,
	src: &str,
	samples: u32,
	optional: bool,
) -> gpu::Shader {
	let sampling = if samples > 1 { "sample" } else { "center" };
	let mut src = src.replace("SAMPLING", sampling);
	src.push('\n');
	src.push_str(if crate::path::PathStore::supported(device) {
		include_str!("shaders/path_stored.wgsl")
	} else {
		include_str!("shaders/path_inline.wgsl")
	});
	build_shader(device, label, &src, optional)
}

/// A pipeline of the 2D renderer: vertices from their index alone, no
/// culling, no depth.
struct Spec<'a> {
	label:    &'a str,
	layout:   &'a gpu::Layout,
	module:   &'a gpu::Shader,
	vs:       &'a str,
	fs:       &'a str,
	format:   Format,
	blend:    Option<Blend>,
	topology: Topology,
	samples:  u32,
	/// Specializes retained-path and `ShapeSet` coverage out of the fragment
	/// shader (`RETAINED_PATHS`/`SHAPE_CLIPS` false) for rounded-rect draws.
	/// Only for a fragment entry point that reads both: Safari before WebKit
	/// 315653@main (iPadOS 26) fails a pipeline given a constant its stage
	/// doesn't use ("Fragment library could not be created"), which left the
	/// web client black (`specialized_fragment_stages_read_both_overrides`).
	pathless: bool,
}

impl<'a> Spec<'a> {
	const fn paint(
		label: &'a str,
		layout: &'a gpu::Layout,
		module: &'a gpu::Shader,
		format: Format,
		samples: u32,
	) -> Self {
		Self {
			label,
			layout,
			module,
			vs: "vs_prim",
			fs: "fs_prim",
			format,
			blend: Some(Blend::OVER),
			topology: Topology::TriangleStrip,
			samples,
			pathless: false,
		}
	}

	/// The pipeline to create.
	const fn desc(&self) -> gpu::PipelineDesc<'_> {
		gpu::PipelineDesc {
			label:             self.label,
			layout:            self.layout,
			shader:            self.module,
			vertex:            self.vs,
			fragment:          self.fs,
			constants:         if self.pathless {
				&[("RETAINED_PATHS", 0.0), ("SHAPE_CLIPS", 0.0)]
			} else {
				&[]
			},
			buffers:           &[],
			topology:          self.topology,
			cull:              gpu::Cull::None,
			format:            self.format,
			blend:             self.blend,
			depth:             None,
			samples:           self.samples,
			alpha_to_coverage: false,
		}
	}
}

impl Pipelines {
	/// The built-in pipelines; the registered filters and paints come with
	/// [`Self::sync_custom`].
	pub(crate) fn new(device: &gpu::Device) -> Self {
		let _span = tracing::debug_span!("pipelines").entered();
		if !crate::path::PathStore::supported(device) {
			tracing::info!(
				fragment_storage = device.caps().fragment_storage,
				"fragment shaders read too few storage buffers to keep paths on the gpu; encoding \
				 them with each frame"
			);
		}
		let main_layout = device.layout(&LayoutDesc {
			label:  "stencil main",
			groups: &[&MAIN_GROUP[..main_entries(device)], &TEXTURE_GROUP],
		});
		let blend_layout = device.layout(&LayoutDesc {
			label:  "stencil blend",
			groups: &[&MAIN_GROUP[..main_entries(device)], &TEXTURE_GROUP, &TEXTURE_GROUP],
		});
		let filter_layout = device.layout(&LayoutDesc {
			label:  "stencil filter",
			groups: &[&FILTER_GROUP, &TEXTURE_GROUP, &TEXTURE_GROUP],
		});
		let filter_module = shader(
			device,
			"stencil filter",
			concat!(
				include_str!("shaders/filter_common.wgsl"),
				"\n",
				include_str!("shaders/filter.wgsl")
			),
		);
		let sampler = device.sampler(&SamplerDesc {
			label: "stencil trilinear",
			filter: gpu::Filter::Linear,
			mips: gpu::Filter::Linear,
			..Default::default()
		});
		// On Direct3D 11, defer registered custom paints out of phase 1:
		// each custom paint embeds the full primitive uber-shader (~1700 lines)
		// and compiles in phase 2 (`warm_rest`) alongside custom filters.
		let build_paints = !cfg!(windows) || device.info().api != gpu::Api::Direct3D11;
		let base = Raster::new_inner(
			device,
			&main_layout,
			&blend_layout,
			&filter_layout,
			&filter_module,
			TARGET_FORMAT,
			1,
			build_paints,
		);
		let extract_1x = device.pipeline(
			&Spec {
				label:    "stencil extract 1x",
				layout:   &filter_layout,
				module:   &filter_module,
				vs:       "vs_full",
				fs:       "fs_extract_1x",
				format:   TARGET_FORMAT,
				blend:    None,
				topology: Topology::Triangles,
				samples:  1,
				pathless: false,
			}
			.desc(),
		);
		#[cfg_attr(not(target_os = "ios"), expect(unused_mut, reason = "iOS adds its drawables"))]
		let mut pipes = Self {
			main_layout,
			blend_layout,
			filter_layout,
			filter_module,
			base,
			extract_1x,
			msaa: None,
			drawables: Vec::new(),
			blit: HashMap::default(),
			blit_over: HashMap::default(),
			filters: Vec::new(),
			sampler,
			warm: Arc::default(),
		};
		// An iOS layer takes BGRA only, and its window frames draw straight
		// into it: built here, beside the boot (`Gpu::warm`), not by the
		// first frame on the main thread.
		#[cfg(target_os = "ios")]
		pipes.prepare_drawable(device, Format::Bgra8, 1);
		pipes
	}

	/// The bindings that sample `texture`, for a draw of the primitive and
	/// composite pipelines and for a filter pass's source or auxiliary
	/// texture ([`TEXTURE_GROUP`]).
	pub(crate) fn texture_bind(
		&self,
		device: &gpu::Device,
		texture: &gpu::Texture,
	) -> gpu::Bindings {
		device.bindings(&self.main_layout, 1, &[Bind::Texture(texture)])
	}

	/// Takes up the filter passes and paint kinds registered (by any
	/// renderer) since the last call: builds the paints' pipelines now, and
	/// gives each new filter a slot shared by every renderer on the device
	/// ([`Warm::filters`]) and starts building its pipeline in the
	/// background (`build_filters`), so only a frame drawing the filter
	/// waits for it ([`Self::filter`]).
	pub(crate) fn sync_custom(&mut self, device: &gpu::Device) {
		self.sync_custom_inner(device, true);
	}

	/// Registers slots for any custom filters and paints registered so far.
	/// With `eager`, new filter pipelines start building on the user pool
	/// immediately and custom paints build synchronously (or adopt ready
	/// Direct3D 11 phase-2 paints without blocking while phase 2 runs); with
	/// `!eager` (Direct3D 11 phase 1), only slots are recorded so phase 2
	/// compiles custom filters and paints after frame 1.
	pub(crate) fn sync_custom_inner(&mut self, device: &gpu::Device, eager: bool) {
		#[cfg(not(native))]
		let _ = eager;
		{
			let mut shared = self.warm.filters.lock();
			let from = shared.len();
			shared.extend(crate::custom::filters_from(from).into_iter().map(
				|(label, wgsl, spatial)| {
					Arc::new(CustomFilter { label, wgsl, spatial, pipeline: OnceLock::new() })
				},
			));
			self
				.filters
				.extend_from_slice(&shared[self.filters.len()..]);
			#[cfg(native)]
			if eager {
				self.build_filters(device, &shared[from..]);
			}
		}
		#[cfg(windows)]
		if device.info().api == gpu::Api::Direct3D11 {
			let shared = {
				let mut shared = self.warm.paints.lock();
				let from = shared.len();
				shared.extend(
					crate::custom::paints_from(from)
						.into_iter()
						.map(|(label, wgsl)| {
							Arc::new(CustomPaint { label, wgsl, pipeline: OnceLock::new() })
						}),
				);
				shared.clone()
			};
			let defer = !eager || self.warming();
			if defer {
				self.base.sync_d3d11_paints_ready(&shared);
				for raster in self.drawables.iter_mut().filter(|r| r.samples == 1) {
					raster.sync_d3d11_paints_ready(&shared);
				}
				if let Some(msaa) = &mut self.msaa {
					msaa.sync_paints(device, &self.main_layout);
				}
				for raster in self.drawables.iter_mut().filter(|r| r.samples > 1) {
					raster.sync_paints(device, &self.main_layout);
				}
				return;
			}
			// Phase 2 done (or offscreen/test caller): build any missing
			// single-sample custom paints into the shared slots so every
			// format reuses them via `d3d11_target`.
			let unbuilt: Vec<_> = shared
				.iter()
				.filter(|paint| paint.ready().is_none())
				.cloned()
				.collect();
			if unbuilt.len() > 1 {
				stencil_thread::fan_out(stencil_thread::Qos::Interactive, unbuilt, |paint| {
					paint.pipeline(device, &self.main_layout);
				});
			} else if let Some(paint) = unbuilt.into_iter().next() {
				paint.pipeline(device, &self.main_layout);
			}
			self.base.sync_d3d11_paints_ready(&shared);
			for raster in self.drawables.iter_mut().filter(|r| r.samples == 1) {
				raster.sync_d3d11_paints_ready(&shared);
			}
			if let Some(msaa) = &mut self.msaa {
				msaa.sync_paints(device, &self.main_layout);
			}
			for raster in self.drawables.iter_mut().filter(|r| r.samples > 1) {
				raster.sync_paints(device, &self.main_layout);
			}
			return;
		}
		self.base.sync_paints(device, &self.main_layout);
		for raster in self.msaa.iter_mut().chain(&mut self.drawables) {
			raster.sync_paints(device, &self.main_layout);
		}
	}

	/// Starts building the pipelines of `filters`, all at once, each on a
	/// thread of the user pool, and returns: a frame drawing one waits for
	/// its build alone ([`Self::filter`]). Not where the API builds one
	/// pipeline at a time ([`Caps::parallel_pipelines`]): the background
	/// builds would hold up the frames' own pipelines there, so the first
	/// frame drawing a filter builds it, as it does on wasm32 (no threads).
	#[cfg(native)]
	fn build_filters(&self, device: &gpu::Device, filters: &[Arc<CustomFilter>]) {
		if filters.is_empty() || !device.caps().parallel_pipelines {
			return;
		}
		let pool = stencil_thread::pool(stencil_thread::Qos::User);
		for filter in filters {
			let (filter, device, layout) =
				(Arc::clone(filter), device.clone(), self.filter_layout.clone());
			let warm = Arc::clone(&self.warm);
			pool.spawn(move || {
				filter.pipeline(&device, &layout);
				// A frame skipped it only while phase 2 runs.
				if warm.warming() {
					warm.notify_ready();
				}
			});
		}
	}

	/// The pipeline of a filter pass: the built-in filter shader, or a
	/// registered filter's (`kind`), waiting for its build in flight or
	/// building it now unless built. A kind registered after this renderer
	/// last synced ([`Self::sync_custom`], as its frame began) draws with
	/// the built-in shader.
	pub(crate) fn filter(&self, device: &gpu::Device, kind: Option<FilterKind>) -> &gpu::Pipeline {
		kind
			.and_then(|k| self.filters.get(k.slot()))
			.map_or(&self.base.filter, |filter| filter.pipeline(device, &self.filter_layout))
	}

	/// The liquid glass pass ([`Op::Glass`], `shaders/glass.wgsl`), built
	/// on first use.
	pub(crate) fn glass(&self, device: &gpu::Device) -> &gpu::Pipeline {
		self.warm.glass.get_or_init(|| {
			let label = "stencil glass";
			let module = effect_shader(
				device,
				label,
				&format!(
					"{SPATIAL_FILTER_SOURCE}\n{}\n{}",
					include_str!("shaders/glass.wgsl"),
					include_str!("shaders/filter_custom.wgsl"),
				),
			);
			device.effect_pipeline(
				&Spec {
					label,
					layout: &self.filter_layout,
					module: &module,
					vs: "vs_full",
					fs: "fs_custom",
					format: TARGET_FORMAT,
					blend: None,
					topology: Topology::Triangles,
					samples: 1,
					pathless: false,
				}
				.desc(),
			)
		})
	}

	pub(crate) fn graph_filter(&self, device: &gpu::Device) -> &gpu::Pipeline {
		self.warm.graph.get_or_init(|| {
			let label = "stencil filter graph";
			let module = effect_shader(
				device,
				label,
				concat!(
					include_str!("shaders/filter_common.wgsl"),
					"\n",
					include_str!("shaders/blend.wgsl"),
					"\n",
					include_str!("shaders/turbulence_common.wgsl"),
					"\n",
					include_str!("shaders/filter_graph.wgsl"),
					"\n",
					include_str!("shaders/filter_graph_spatial.wgsl"),
				),
			);
			device.effect_pipeline(
				&Spec {
					label,
					layout: &self.filter_layout,
					module: &module,
					vs: "vs_full",
					fs: "fs_graph",
					format: TARGET_FORMAT,
					blend: None,
					topology: Topology::Triangles,
					samples: 1,
					pathless: false,
				}
				.desc(),
			)
		})
	}

	/// Shared by the warm-up and every canvas that draws noise.
	pub(crate) fn turbulence(
		&self,
		device: &gpu::Device,
	) -> &crate::turbulence_render::TurbulencePipe {
		self
			.warm
			.noise
			.get_or_init(|| crate::turbulence_render::TurbulencePipe::new(device))
	}

	pub(crate) fn turbulence_pipe(&self) -> Option<&crate::turbulence_render::TurbulencePipe> {
		self.warm.noise.get()
	}

	/// Whether a frame drawing a non-essential effect should skip it rather
	/// than stall the UI thread on a cold compile while phase-2 background
	/// warming ([`Self::warm_rest`]) is still compiling it. Offscreen / test
	/// paths (which never enter background warming) return `false` and
	/// compile synchronously on first use.
	#[cfg_attr(not(native), expect(clippy::unused_self, clippy::missing_const_for_fn))]
	pub(crate) fn warming(&self) -> bool {
		#[cfg(native)]
		return self.warm.warming();
		#[cfg(not(native))]
		false
	}

	/// Phase 1 left effects to phase 2 ([`Self::warm_rest`]): until it
	/// finishes, frames skip those not built yet ([`Self::warming`]).
	#[cfg(native)]
	pub(crate) fn begin_warming(&self) {
		self
			.warm
			.warming
			.store(true, std::sync::atomic::Ordering::Release);
	}

	/// A cached effect, or a synchronous build on backends and offscreen
	/// paths that are not warming it in the background.
	fn effect<'a, T>(&self, slot: &'a OnceLock<T>, build: impl FnOnce() -> &'a T) -> Option<&'a T> {
		slot.get().or_else(|| (!self.warming()).then(build))
	}

	pub(crate) fn filter_state(&self, device: &gpu::Device, kind: FilterKind) -> EffectState {
		let Some(filter) = self.filters.get(kind.slot()) else {
			return EffectState::Disabled;
		};
		self
			.effect(&filter.pipeline, || filter.pipeline(device, &self.filter_layout))
			.map_or(EffectState::Pending, EffectState::pipeline)
	}

	pub(crate) fn glass_state(&self, device: &gpu::Device) -> EffectState {
		self
			.effect(&self.warm.glass, || self.glass(device))
			.map_or(EffectState::Pending, EffectState::pipeline)
	}

	pub(crate) fn graph_state(&self, device: &gpu::Device) -> EffectState {
		self
			.effect(&self.warm.graph, || self.graph_filter(device))
			.map_or(EffectState::Pending, EffectState::pipeline)
	}

	pub(crate) fn turbulence_state(&self, device: &gpu::Device) -> EffectState {
		self
			.effect(&self.warm.noise, || self.turbulence(device))
			.map_or(EffectState::Pending, |pipe| EffectState::pipeline(&pipe.pipeline))
	}

	/// The frame may draw custom paints on the base, MSAA or drawable
	/// raster. Don't record a draw for a paint that one of them refused.
	pub(crate) fn paint_state(&self, kind: PaintKind) -> EffectState {
		for raster in std::iter::once(&self.base)
			.chain(&self.msaa)
			.chain(&self.drawables)
		{
			let state = |paints: &[Option<gpu::Pipeline>]| {
				paints
					.get(kind.slot())
					.and_then(Option::as_ref)
					.map_or(EffectState::Pending, EffectState::pipeline)
			};
			let full = state(&raster.paints);
			if full != EffectState::Ready {
				return full;
			}
			if let Some(compact) = &raster.compact {
				let compact = state(&compact.paints);
				if compact != EffectState::Ready {
					return compact;
				}
			}
		}
		EffectState::Ready
	}

	/// Epoch bumped whenever a phase-2 pipeline finishes compiling in the
	/// background.
	#[cfg(native)]
	pub(crate) fn ready_epoch(&self) -> u64 {
		self
			.warm
			.ready_epoch
			.load(std::sync::atomic::Ordering::Acquire)
	}

	/// Registers `wake` to be called as each phase-2 pipeline finishes
	/// compiling so windows that skipped it redraw promptly.
	#[cfg(native)]
	pub(crate) fn on_pipeline_ready(&self, wake: impl Fn() + Send + Sync + 'static) {
		self.warm.wakes.lock().push(Box::new(wake));
	}

	#[cfg(all(windows, feature = "custom-gpu"))]
	pub(crate) fn node_pipelines(&self) -> Option<&crate::node::NodePipelines> {
		self.warm.nodes.get()
	}

	/// Builds OpenGL's on-demand pipelines (glass, filter graph, turbulence,
	/// registered custom filters, and blit/blit-over copies) during
	/// [`crate::Gpu::warm`] on the background GPU-open worker instead of the
	/// UI thread's first frame using them. GL owns a single context thread
	/// (`Caps::parallel_pipelines == false`), so `build_filters` and
	/// [`Self::warm`] avoid racing with live frames. Hardware drivers can
	/// overlap native compiles here; llvmpipe translates here and links just
	/// the programs that reach the device thread in a draw.
	#[cfg(native)]
	pub(crate) fn warm_gl(&self, device: &gpu::Device) {
		let _span = tracing::debug_span!("warm_gl").entered();
		let glass_module = effect_shader(
			device,
			"stencil glass",
			&format!(
				"{SPATIAL_FILTER_SOURCE}\n{}\n{}",
				include_str!("shaders/glass.wgsl"),
				include_str!("shaders/filter_custom.wgsl"),
			),
		);
		let graph_module = effect_shader(
			device,
			"stencil filter graph",
			concat!(
				include_str!("shaders/filter_common.wgsl"),
				"\n",
				include_str!("shaders/blend.wgsl"),
				"\n",
				include_str!("shaders/turbulence_common.wgsl"),
				"\n",
				include_str!("shaders/filter_graph.wgsl"),
				"\n",
				include_str!("shaders/filter_graph_spatial.wgsl"),
			),
		);
		let custom_modules: Vec<_> = self
			.filters
			.iter()
			.filter(|filter| filter.pipeline.get().is_none())
			.map(|filter| {
				let head = if filter.spatial {
					SPATIAL_FILTER_SOURCE
				} else {
					FILTER_SOURCE
				};
				let module = effect_shader(
					device,
					filter.label,
					&format!("{head}\n{}\n{}", filter.wgsl, include_str!("shaders/filter_custom.wgsl")),
				);
				(filter, module)
			})
			.collect();
		// Prefetch every program onto the GL worker before querying link status
		// so drivers with KHR_parallel_shader_compile compile them concurrently.
		let mut specs = Vec::with_capacity(4 + custom_modules.len());
		if self.warm.glass.get().is_none() {
			specs.push(Spec {
				label:    "stencil glass",
				layout:   &self.filter_layout,
				module:   &glass_module,
				vs:       "vs_full",
				fs:       "fs_custom",
				format:   TARGET_FORMAT,
				blend:    None,
				topology: Topology::Triangles,
				samples:  1,
				pathless: false,
			});
		}
		if self.warm.graph.get().is_none() {
			specs.push(Spec {
				label:    "stencil filter graph",
				layout:   &self.filter_layout,
				module:   &graph_module,
				vs:       "vs_full",
				fs:       "fs_graph",
				format:   TARGET_FORMAT,
				blend:    None,
				topology: Topology::Triangles,
				samples:  1,
				pathless: false,
			});
		}
		let copy_missing = |over| {
			self
				.warm
				.copies
				.lock()
				.get(&(TARGET_FORMAT, 1, over))
				.and_then(|slot| slot.get())
				.is_none()
		};
		for over in [false, true] {
			if copy_missing(over) {
				specs.push(Spec {
					label:    if over {
						"stencil blit over"
					} else {
						"stencil blit"
					},
					layout:   &self.filter_layout,
					module:   &self.filter_module,
					vs:       "vs_full",
					fs:       "fs_copy",
					format:   TARGET_FORMAT,
					blend:    over.then_some(Blend::OVER),
					topology: Topology::Triangles,
					samples:  1,
					pathless: false,
				});
			}
		}
		for (filter, module) in &custom_modules {
			specs.push(Spec {
				label: filter.label,
				layout: &self.filter_layout,
				module,
				vs: "vs_full",
				fs: "fs_custom",
				format: TARGET_FORMAT,
				blend: None,
				topology: Topology::Triangles,
				samples: 1,
				pathless: false,
			});
		}
		for spec in &specs {
			device.prefetch_pipeline(&spec.desc());
		}
		self.warm.glass.get_or_init(|| {
			device.effect_pipeline(
				&Spec {
					label:    "stencil glass",
					layout:   &self.filter_layout,
					module:   &glass_module,
					vs:       "vs_full",
					fs:       "fs_custom",
					format:   TARGET_FORMAT,
					blend:    None,
					topology: Topology::Triangles,
					samples:  1,
					pathless: false,
				}
				.desc(),
			)
		});
		self.warm.graph.get_or_init(|| {
			device.effect_pipeline(
				&Spec {
					label:    "stencil filter graph",
					layout:   &self.filter_layout,
					module:   &graph_module,
					vs:       "vs_full",
					fs:       "fs_graph",
					format:   TARGET_FORMAT,
					blend:    None,
					topology: Topology::Triangles,
					samples:  1,
					pathless: false,
				}
				.desc(),
			)
		});
		for over in [false, true] {
			self.copy(device, TARGET_FORMAT, over, 1);
		}
		for (filter, module) in &custom_modules {
			filter.pipeline.get_or_init(|| {
				device.effect_pipeline(
					&Spec {
						label: filter.label,
						layout: &self.filter_layout,
						module,
						vs: "vs_full",
						fs: "fs_custom",
						format: TARGET_FORMAT,
						blend: None,
						topology: Topology::Triangles,
						samples: 1,
						pathless: false,
					}
					.desc(),
				)
			});
		}
		self.turbulence(device);
	}

	/// Phase 1 of Direct3D 11 warm-up (before the window shows its first
	/// frame): only the single-sample swapchain blit / blit-over copies and
	/// 1× drawable raster targets derived from `self.base` (already compiled
	/// by `Pipelines::new` + `sync_custom_inner`). None of the MSAA rasters,
	/// custom filters, glass, filter graph, turbulence, or 3D model shaders
	/// block startup.
	#[cfg(windows)]
	pub(crate) fn warm_d3d11_core(&self, device: &gpu::Device) {
		let _span = tracing::debug_span!("warm_d3d11_core").entered();
		let formats = [Format::Rgba8, Format::Bgra8];
		let blit = self.copy(device, TARGET_FORMAT, false, 1);
		let over = self.copy(device, TARGET_FORMAT, true, 1);
		for format in formats {
			slot(&self.warm.copies, (format, 1, false)).get_or_init(|| blit.d3d11_target(format, 1));
			slot(&self.warm.copies, (format, 1, true)).get_or_init(|| over.d3d11_target(format, 1));
			if format != TARGET_FORMAT {
				slot(&self.warm.rasters, (format, 1)).get_or_init(|| self.base.d3d11_target(format, 1));
			}
		}
		self.begin_warming();
	}

	/// Phase 2 of the warm-up (runs in the background after the device is
	/// published and the window shows its first frame, once phase 1 left it
	/// effects: [`Self::begin_warming`]): compiles glass, registered custom
	/// filters, SVG filter graph and turbulence, and on Direct3D 11 (the
	/// only Windows backend that defers) also custom paints, render-node
	/// (3D model) pipelines and MSAA (`sample`-interpolated) raster
	/// variants, without delaying startup. Notifies windows as each effect
	/// lands so any frame that skipped an effect redraws at once.
	#[cfg(native)]
	pub(crate) fn warm_rest(&self, device: &gpu::Device) {
		let _span = tracing::debug_span!("warm_rest").entered();
		let pipes = self;
		#[cfg(windows)]
		let build_msaa = || {
			let formats = [Format::Rgba8, Format::Bgra8];
			let counts = device.caps().samples;
			let max = Caps::samples_up_to(counts, u32::MAX);
			let Some(multi) = (max > 1).then(|| pipes.multisampled(device, max)) else {
				return;
			};
			let over = pipes.copy(device, TARGET_FORMAT, true, multi.samples);
			for samples in Caps::sample_counts(counts) {
				if samples == 1 {
					continue;
				}
				for format in formats {
					slot(&pipes.warm.copies, (format, samples, true))
						.get_or_init(|| over.d3d11_target(format, samples));
					slot(&pipes.warm.rasters, (format, samples))
						.get_or_init(|| multi.d3d11_target(format, samples));
				}
			}
		};
		// Run each deferred shader group via `fan_out` rather than
		// `pool(Interactive).in_place_scope`: every task calls back into
		// `fan_out(Interactive, ..)` for its stage compiles, and on a pool
		// with few threads `in_place_scope` would occupy the pool waiting for
		// nested work (or park if another thread saturated the pool).
		// Prioritize glass and registered custom filters ahead of MSAA,
		// filter-graph, turbulence, and 3D models so on-screen effects pop in
		// first.
		enum Task {
			Glass,
			#[cfg(windows)]
			Paint(Arc<CustomPaint>),
			Filter(Arc<CustomFilter>),
			Graph,
			Turbulence,
			#[cfg(all(windows, feature = "custom-gpu"))]
			Nodes,
			#[cfg(windows)]
			Msaa,
		}
		let filters = pipes.warm.filters.lock().clone();
		let mut tasks = Vec::with_capacity(5 + filters.len());
		tasks.push(Task::Glass);
		#[cfg(windows)]
		tasks.extend(pipes.warm.paints.lock().iter().cloned().map(Task::Paint));
		tasks.extend(filters.into_iter().map(Task::Filter));
		tasks.push(Task::Graph);
		tasks.push(Task::Turbulence);
		#[cfg(all(windows, feature = "custom-gpu"))]
		tasks.push(Task::Nodes);
		#[cfg(windows)]
		tasks.push(Task::Msaa);
		stencil_thread::fan_out(stencil_thread::Qos::User, tasks, |task| match task {
			Task::Glass => {
				pipes.glass(device);
				pipes.warm.notify_ready();
			},
			#[cfg(windows)]
			Task::Paint(paint) => {
				paint.pipeline(device, &pipes.main_layout);
				pipes.warm.notify_ready();
			},
			Task::Filter(filter) => {
				filter.pipeline(device, &pipes.filter_layout);
				pipes.warm.notify_ready();
			},
			Task::Graph => {
				pipes.graph_filter(device);
				pipes.warm.notify_ready();
			},
			Task::Turbulence => {
				pipes.turbulence(device);
				pipes.warm.notify_ready();
			},
			#[cfg(all(windows, feature = "custom-gpu"))]
			Task::Nodes => {
				pipes.warm.nodes.get_or_init(|| crate::node::warm(device));
				pipes.warm.notify_ready();
			},
			#[cfg(windows)]
			Task::Msaa => {
				build_msaa();
			},
		});
		// Clear the warming flag before the final notify so a waking window
		// sees every deferred pipeline as ready.
		pipes
			.warm
			.warming
			.store(false, std::sync::atomic::Ordering::Release);
		pipes.warm.notify_ready();
	}

	/// The multisampled pass pipelines. Direct3D prepares the same slots
	/// a frame takes here, without enabling MSAA on the renderer by default.
	fn multisampled(&self, device: &gpu::Device, samples: u32) -> Raster {
		let build = || {
			Raster::new(
				device,
				&self.main_layout,
				&self.blend_layout,
				&self.filter_layout,
				&self.filter_module,
				TARGET_FORMAT,
				samples,
			)
		};
		#[cfg(windows)]
		if device.info().api == gpu::Api::Direct3D11 {
			let mut raster = slot(&self.warm.rasters, (TARGET_FORMAT, samples))
				.get_or_init(build)
				.clone();
			raster.sync_paints(device, &self.main_layout);
			return raster;
		}
		build()
	}

	/// The pipelines of [`Op::Pass`]es: the multisampled ones while MSAA is
	/// on.
	pub(crate) fn passes(&self) -> &Raster {
		self.msaa.as_ref().unwrap_or(&self.base)
	}

	/// The pipelines drawing into `samples`-sample targets of `format`, once
	/// built.
	fn raster(&self, format: Format, samples: u32) -> Option<&Raster> {
		std::iter::once(&self.base)
			.chain(&self.msaa)
			.chain(&self.drawables)
			.find(|r| r.format == format && r.samples == samples)
	}

	/// Builds the pipelines a root canvas draws a drawable of `format` with,
	/// at `samples` samples ([`Self::drawable`]), unless they are.
	fn prepare_drawable(&mut self, device: &gpu::Device, format: Format, samples: u32) {
		if self.raster(format, samples).is_none() {
			let mut raster = slot(&self.warm.rasters, (format, samples))
				.get_or_init(|| {
					Raster::new(
						device,
						&self.main_layout,
						&self.blend_layout,
						&self.filter_layout,
						&self.filter_module,
						format,
						samples,
					)
				})
				.clone();
			// Paint kinds registered since the warm-up built it.
			#[cfg(windows)]
			if device.info().api == gpu::Api::Direct3D11 && samples == 1 {
				let shared =
					{
						let mut shared = self.warm.paints.lock();
						let from = shared.len();
						shared.extend(crate::custom::paints_from(from).into_iter().map(
							|(label, wgsl)| {
								Arc::new(CustomPaint { label, wgsl, pipeline: OnceLock::new() })
							},
						));
						shared.clone()
					};
				if self.warming() {
					raster.sync_d3d11_paints_ready(&shared);
				} else {
					for paint in &shared {
						paint.pipeline(device, &self.main_layout);
					}
					raster.sync_d3d11_paints_ready(&shared);
				}
				self.drawables.push(raster);
				return;
			}
			raster.sync_paints(device, &self.main_layout);
			self.drawables.push(raster);
		}
	}

	/// Builds what window frames build as they first draw into a drawable
	/// of one of `formats`, on a pool thread, unless something built it or
	/// is building it: the copies into it ([`Self::blit`],
	/// [`Self::blit_over`]) and, with `rasters`, the pipelines drawing
	/// straight into it ([`Self::prepare_drawable`]), single-sampled. Not
	/// where the API builds one pipeline at a time
	/// ([`Caps::parallel_pipelines`]): the warm-up would hold up the frame's
	/// own work there instead of overlapping it.
	#[cfg_attr(
		wasm,
		expect(
			clippy::missing_const_for_fn,
			reason = "native builds the pipelines on a pool thread"
		)
	)]
	pub(crate) fn warm(&self, device: &gpu::Device, formats: &[Format], rasters: bool) {
		#[cfg(native)]
		{
			if !device.caps().parallel_pipelines {
				return;
			}
			let copies: Vec<_> = formats
				.iter()
				.flat_map(|&format| [(format, false), (format, true)])
				.filter_map(|(format, over)| {
					claim(&self.warm.copies, (format, 1, over)).map(|slot| (slot, format, over))
				})
				.collect();
			// A drawable of the passes' format draws with their pipelines.
			let drawables: Vec<_> = formats
				.iter()
				.filter(|&&format| rasters && format != TARGET_FORMAT)
				.filter_map(|&format| claim(&self.warm.rasters, (format, 1)).map(|slot| (slot, format)))
				.collect();
			if copies.is_empty() && drawables.is_empty() {
				return;
			}
			let device = device.clone();
			let (main, blend, filter) =
				(self.main_layout.clone(), self.blend_layout.clone(), self.filter_layout.clone());
			let module = self.filter_module.clone();
			stencil_thread::pool(stencil_thread::Qos::Utility).spawn(move || {
				let _span = tracing::debug_span!(
					"warm_pipelines",
					copies = copies.len(),
					rasters = drawables.len()
				)
				.entered();
				for (slot, format, over) in copies {
					slot.get_or_init(|| copy_pipeline(&device, &filter, &module, format, over, 1));
				}
				for (slot, format) in drawables {
					slot
						.get_or_init(|| Raster::new(&device, &main, &blend, &filter, &module, format, 1));
				}
			});
		}
		#[cfg(not(native))]
		let _ = (self, device, formats, rasters);
	}

	/// The pipelines [`Self::prepare_drawable`] built for a drawable of
	/// `format` at `samples` samples (the passes' own for [`TARGET_FORMAT`]).
	pub(crate) fn drawable(&self, format: Format, samples: u32) -> &Raster {
		self
			.raster(format, samples)
			.expect("a drawable's pipelines are prepared with its frame")
	}

	/// The copy of the filter shader into a `samples`-sample `format`
	/// target, replacing what it holds or (`over`) blended over it: the
	/// warm-up's ([`Self::warm`]), else built now.
	fn copy(&self, device: &gpu::Device, format: Format, over: bool, samples: u32) -> gpu::Pipeline {
		let (layout, module) = (&self.filter_layout, &self.filter_module);
		slot(&self.warm.copies, (format, samples, over))
			.get_or_init(|| copy_pipeline(device, layout, module, format, over, samples))
			.clone()
	}

	/// Builds the pipeline copying a fragment canvas (premultiplied) 1:1
	/// over the final pass's `samples`-sample target of `format`, on first
	/// use.
	fn blit_over(&mut self, device: &gpu::Device, format: Format, samples: u32) {
		if !self.blit_over.contains_key(&(format, samples)) {
			let pipeline = self.copy(device, format, true, samples);
			self.blit_over.insert((format, samples), pipeline);
		}
	}

	/// Builds the pipeline copying a canvas into the present pass's target
	/// of `format`, on first use.
	fn blit(&mut self, device: &gpu::Device, format: Format) {
		if !self.blit.contains_key(&format) {
			let pipeline = self.copy(device, format, false, 1);
			self.blit.insert(format, pipeline);
		}
	}
}

/// llvmpipe JITs native code on the first draw, separately for each blend
/// state. Neither linking GL programs nor creating Vulkan pipelines avoids
/// that cost. Keep common first-frame draws on smaller stages.
#[derive(Clone, Debug)]
struct CompactRaster {
	fill:         gpu::Pipeline,
	shape:        gpu::Pipeline,
	path:         gpu::Pipeline,
	painted_path: gpu::Pipeline,
	paints:       Vec<Option<gpu::Pipeline>>,
	composites:   [(BlendMode, gpu::Pipeline); 7],
}

impl CompactRaster {
	fn new(
		device: &gpu::Device,
		fill: &Spec<'_>,
		painted: &Spec<'_>,
		flat: &Spec<'_>,
		blends: [(BlendMode, &Spec<'_>); 7],
	) -> Self {
		let mut shape = fill.desc();
		shape.label = "stencil shape fill";
		shape.constants = &[("RETAINED_PATHS", 0.0)];
		let mut path = painted.desc();
		path.label = "stencil solid path";
		path.fragment = "fs_solid_path";
		let mut painted_path = painted.desc();
		painted_path.label = "stencil painted path";
		painted_path.fragment = "fs_painted_path";
		let [fill, shape, path, painted_path] =
			device.pipelines([painted.desc(), shape, path, painted_path]);
		let descs = blends.map(|(mode, spec)| {
			let mut desc = flat.desc();
			desc.label = spec.label;
			desc.blend = spec.blend;
			if matches!(mode, BlendMode::Normal | BlendMode::DestinationOut) {
				desc.constants =
					&[("RETAINED_PATHS", 0.0), ("SHAPE_CLIPS", 0.0), ("LOCAL_SHAPES", 1.0)];
			}
			desc
		});
		let mut built = device.pipelines(descs).into_iter();
		let composites =
			blends.map(|(mode, _)| (mode, built.next().expect("one pipeline per blend")));
		Self { fill, shape, path, painted_path, composites, paints: Vec::new() }
	}

	fn composite(&self, mode: BlendMode) -> &gpu::Pipeline {
		let (_, pipeline) = self
			.composites
			.iter()
			.find(|(m, _)| *m == mode)
			.expect("fixed-function blend");
		pipeline
	}
}

/// The composites the planner narrows (`Canvas::narrow_comp`) where a pixel
/// inside an edge is covered in full: on single-sample surfaces only.
#[derive(Clone, Debug)]
struct NarrowRaster {
	blit:           gpu::Pipeline,
	edge_blit:      gpu::Pipeline,
	linear_mask:    gpu::Pipeline,
	rrect:          gpu::Pipeline,
	backdrop:       gpu::Pipeline,
	backdrop_punch: gpu::Pipeline,
}

impl Raster {
	/// Reuse the compiled shader objects and fixed-function state, including
	/// any void pipelines, without translating or compiling on a frame.
	#[cfg(windows)]
	fn d3d11_target(&self, format: Format, samples: u32) -> Self {
		let target = |p: &gpu::Pipeline| p.d3d11_target(format, samples);
		Self {
			format,
			samples,
			prim: target(&self.prim),
			prim_pathless: target(&self.prim_pathless),
			compact: None,
			comp_pathless: target(&self.comp_pathless),
			narrow: self.narrow.as_ref().map(|narrow| {
				Box::new(NarrowRaster {
					blit:           target(&narrow.blit),
					edge_blit:      target(&narrow.edge_blit),
					linear_mask:    target(&narrow.linear_mask),
					rrect:          target(&narrow.rrect),
					backdrop:       target(&narrow.backdrop),
					backdrop_punch: target(&narrow.backdrop_punch),
				})
			}),
			text: target(&self.text),
			text_lcd: self.text_lcd.each_ref().map(target),
			rect: target(&self.rect),
			fill: target(&self.fill),
			solid: target(&self.solid),
			image: target(&self.image),
			shadow: target(&self.shadow),
			shadow_sharp: target(&self.shadow_sharp),
			shadow_simple: target(&self.shadow_simple),
			comp_normal: target(&self.comp_normal),
			comp_blend: target(&self.comp_blend),
			comp_source_out: target(&self.comp_source_out),
			comp_screen: target(&self.comp_screen),
			comp_exclusion: target(&self.comp_exclusion),
			comp_xor: target(&self.comp_xor),
			comp_knockout: target(&self.comp_knockout),
			comp_mask: target(&self.comp_mask),
			comp_plus: target(&self.comp_plus),
			filter: target(&self.filter),
			paints: self.paints.iter().map(|p| p.as_ref().map(target)).collect(),
		}
	}

	/// Builds the pipelines drawing into targets of one format and sample count.
	fn new(
		device: &gpu::Device,
		main_layout: &gpu::Layout,
		blend_layout: &gpu::Layout,
		filter_layout: &gpu::Layout,
		filter_module: &gpu::Shader,
		format: Format,
		samples: u32,
	) -> Self {
		Self::new_inner(
			device,
			main_layout,
			blend_layout,
			filter_layout,
			filter_module,
			format,
			samples,
			true,
		)
	}

	fn new_inner(
		device: &gpu::Device,
		main_layout: &gpu::Layout,
		blend_layout: &gpu::Layout,
		filter_layout: &gpu::Layout,
		filter_module: &gpu::Shader,
		format: Format,
		samples: u32,
		build_paints: bool,
	) -> Self {
		let _span = tracing::debug_span!("raster_pipelines", ?format, samples).entered();
		let prim_module = sampled_shader(
			device,
			"stencil prim",
			&format!("{PRIM_SOURCE}{}", include_str!("shaders/prim_paint.wgsl")),
			samples,
			false,
		);
		let comp_module = sampled_shader(
			device,
			"stencil composite",
			concat!(
				include_str!("shaders/shape_math.wgsl"),
				"\n",
				include_str!("shaders/shape_data.wgsl"),
				"\n",
				include_str!("shaders/common.wgsl"),
				"\n",
				include_str!("shaders/blend.wgsl"),
				"\n",
				include_str!("shaders/composite.wgsl")
			),
			samples,
			false,
		);
		let strip = Topology::TriangleStrip;
		let over = Blend::OVER;
		let comp = |label, color: [Factor; 2], pathless: bool| Spec {
			label,
			layout: main_layout,
			module: &comp_module,
			vs: if pathless { "vs_comp_flat" } else { "vs_comp" },
			fs: if pathless { "fs_comp_flat" } else { "fs_comp" },
			format,
			blend: Some(Blend { color, alpha: over.alpha }),
			topology: strip,
			samples,
			pathless,
		};
		let comp_normal = comp("stencil comp normal", over.color, false);
		let comp_pathless = comp("stencil comp pathless", over.color, true);
		let comp_blit = Spec {
			label: "stencil comp blit",
			layout: main_layout,
			module: &comp_module,
			vs: "vs_comp_blit",
			fs: "fs_comp_blit",
			format,
			blend: Some(over),
			topology: strip,
			samples,
			// `fs_comp_blit` reads neither override, so it takes no values.
			pathless: false,
		};
		let comp_edge_blit = Spec {
			label: "stencil comp edge blit",
			layout: main_layout,
			module: &comp_module,
			vs: "vs_comp_edge_blit",
			fs: "fs_comp_edge_blit",
			format,
			blend: Some(over),
			topology: strip,
			samples,
			pathless: false,
		};
		let comp_linear_mask = Spec {
			label: "stencil comp linear mask",
			layout: main_layout,
			module: &comp_module,
			vs: "vs_comp_linear_mask",
			fs: "fs_comp_linear_mask",
			format,
			blend: Some(over),
			topology: strip,
			samples,
			// `fs_comp_linear_mask` reads neither override, so it takes no values.
			pathless: false,
		};
		let comp_rrect = Spec {
			label: "stencil comp rrect",
			layout: main_layout,
			module: &comp_module,
			vs: "vs_comp_rrect",
			fs: "fs_comp_rrect",
			format,
			blend: Some(over),
			topology: strip,
			samples,
			// `fs_comp_rrect` reads neither override, so it takes no values.
			pathless: false,
		};
		let comp_backdrop = Spec {
			label: "stencil comp backdrop",
			layout: main_layout,
			module: &comp_module,
			vs: "vs_comp_backdrop",
			fs: "fs_comp_backdrop",
			format,
			blend: Some(over),
			topology: strip,
			samples,
			pathless: false,
		};
		let comp_backdrop_punch = Spec {
			label: "stencil comp backdrop punch",
			layout: main_layout,
			module: &comp_module,
			vs: "vs_comp_backdrop",
			fs: "fs_comp_backdrop_punch",
			format,
			blend: Some(Blend::both([Factor::Zero, Factor::OneMinusSrcAlpha])),
			topology: strip,
			samples,
			pathless: false,
		};
		let comp_blend = Spec {
			label: "stencil comp css blend",
			layout: blend_layout,
			fs: "fs_comp_blend",
			..comp_normal
		};
		let comp_source_out = Spec {
			label: "stencil comp source-out",
			fs: "fs_comp_source_out",
			blend: None,
			..comp_blend
		};
		// Screen: Cs + Cd - Cs*Cd, exact on premultiplied values.
		let comp_screen = comp("stencil comp screen", [Factor::OneMinusDst, Factor::One], false);
		// Exclusion: Cs + Cd - 2*Cs*Cd, also exact on premultiplied values.
		let comp_exclusion =
			comp("stencil comp exclusion", [Factor::OneMinusDst, Factor::OneMinusSrc], false);
		// Destination-out and plus act on alpha like on color.
		let comp_both = |label, both: [Factor; 2]| Spec {
			label,
			layout: main_layout,
			module: &comp_module,
			vs: "vs_comp",
			fs: "fs_comp",
			format,
			blend: Some(Blend::both(both)),
			topology: strip,
			samples,
			pathless: false,
		};
		// Destination-out: Cd*(1-as).
		let comp_knockout =
			comp_both("stencil comp destination-out", [Factor::Zero, Factor::OneMinusSrcAlpha]);
		// Destination-in: Cd*as, including the alpha channel.
		let comp_mask = comp_both("stencil comp destination-in", [Factor::Zero, Factor::SrcAlpha]);
		// Plus: Cs + Cd (the unorm target clamps).
		let comp_plus = comp_both("stencil comp plus", [Factor::One, Factor::One]);
		let comp_xor =
			comp_both("stencil comp xor", [Factor::OneMinusDstAlpha, Factor::OneMinusSrcAlpha]);
		let prim = |pathless| Spec {
			label: if pathless {
				"stencil prim pathless"
			} else {
				"stencil prim"
			},
			layout: main_layout,
			module: &prim_module,
			vs: "vs_prim",
			fs: "fs_prim",
			format,
			blend: Some(over),
			topology: strip,
			samples,
			pathless,
		};
		let prim_pathless = prim(true);
		let prim = prim(false);
		let simple = |label, vs, fs| Spec {
			label,
			layout: main_layout,
			module: &prim_module,
			vs,
			fs,
			format,
			blend: Some(over),
			topology: strip,
			samples,
			pathless: true,
		};
		let text = simple("stencil text", "vs_prim", "fs_text");
		// Component alpha with one source a pass (no dual-source blending):
		// the first pass multiplies each channel of the target by one minus
		// its coverage, the second adds the ink, so each channel blends over
		// by its own subpixel's coverage.
		#[cfg(windows)]
		let text_lcd = [
			Spec {
				blend: Some(Blend {
					color: [Factor::Zero, Factor::OneMinusSrc],
					alpha: [Factor::Zero, Factor::One],
				}),
				..simple("stencil text lcd darken", "vs_prim", "fs_text_lcd_darken")
			},
			Spec {
				blend: Some(Blend {
					color: [Factor::One, Factor::One],
					alpha: [Factor::Zero, Factor::One],
				}),
				..simple("stencil text lcd ink", "vs_prim", "fs_text_lcd_ink")
			},
		];
		let rect = simple("stencil rect", "vs_prim", "fs_rect");
		let fill = simple("stencil fill", "vs_fill", "fs_fill");
		// These fragments read no clip overrides.
		let solid = Spec { pathless: false, ..simple("stencil solid", "vs_solid", "fs_solid") };
		let image = Spec { pathless: false, ..simple("stencil image", "vs_image", "fs_image") };
		let shadow = simple("stencil shadow", "vs_prim", "fs_shadow");
		let shadow_sharp = simple("stencil shadow sharp", "vs_shadow_sharp", "fs_shadow_sharp");
		let shadow_simple = Spec {
			pathless: false,
			..simple("stencil shadow simple", "vs_shadow_simple", "fs_shadow_simple")
		};
		let filter = Spec {
			label: "stencil filter",
			layout: filter_layout,
			module: filter_module,
			vs: "vs_full",
			fs: "fs_filter",
			format,
			blend: None,
			topology: Topology::Triangles,
			samples,
			pathless: false,
		};
		let compact = device.info().uses_compact_pipelines().then(|| {
			Box::new(CompactRaster::new(
				device,
				&fill,
				&simple("stencil painted fill", "vs_prim", "fs_painted_fill"),
				&comp_pathless,
				[
					(BlendMode::Normal, &comp_normal),
					(BlendMode::Screen, &comp_screen),
					(BlendMode::Exclusion, &comp_exclusion),
					(BlendMode::Xor, &comp_xor),
					(BlendMode::DestinationOut, &comp_knockout),
					(BlendMode::DestinationIn, &comp_mask),
					(BlendMode::Plus, &comp_plus),
				],
			))
		});
		// Built at once where the API compiles them on the CPU: Direct3D
		// takes seconds for these large shaders, and one after another on the
		// main thread they held back a window's first frame by their sum.
		const SHARED: usize = 21;
		const NARROW: usize = 6;
		let shared: [Spec<'_>; SHARED] = [
			prim,
			prim_pathless,
			comp_pathless,
			text,
			rect,
			fill,
			solid,
			image,
			shadow,
			shadow_sharp,
			shadow_simple,
			comp_normal,
			comp_blend,
			comp_source_out,
			comp_screen,
			comp_exclusion,
			comp_xor,
			comp_knockout,
			comp_mask,
			comp_plus,
			filter,
		];
		let (built, narrow) = if samples == 1 {
			let narrow: [Spec<'_>; NARROW] = [
				comp_blit,
				comp_edge_blit,
				comp_linear_mask,
				comp_rrect,
				comp_backdrop,
				comp_backdrop_punch,
			];
			let specs: [&Spec<'_>; SHARED + NARROW] = std::array::from_fn(|i| {
				if i < SHARED {
					&shared[i]
				} else {
					&narrow[i - SHARED]
				}
			});
			let mut built = device.pipelines(specs.map(Spec::desc)).into_iter();
			let mut next = |_| built.next().expect("one pipeline per spec");
			let shared: [_; SHARED] = std::array::from_fn(&mut next);
			let [blit, edge_blit, linear_mask, rrect, backdrop, backdrop_punch] =
				std::array::from_fn(&mut next);
			let narrow =
				NarrowRaster { blit, edge_blit, linear_mask, rrect, backdrop, backdrop_punch };
			(shared, Some(Box::new(narrow)))
		} else {
			(device.pipelines(shared.each_ref().map(Spec::desc)), None)
		};
		let [
			prim,
			prim_pathless,
			comp_pathless,
			text,
			rect,
			fill,
			solid,
			image,
			shadow,
			shadow_sharp,
			shadow_simple,
			comp_normal,
			comp_blend,
			comp_source_out,
			comp_screen,
			comp_exclusion,
			comp_xor,
			comp_knockout,
			comp_mask,
			comp_plus,
			filter,
		] = built;
		let mut raster = Self {
			format,
			samples,
			compact,
			prim,
			prim_pathless,
			comp_pathless,
			narrow,
			text,
			#[cfg(windows)]
			text_lcd: device.pipelines(text_lcd.each_ref().map(Spec::desc)),
			rect,
			fill,
			solid,
			image,
			shadow,
			shadow_sharp,
			shadow_simple,
			comp_normal,
			comp_blend,
			comp_source_out,
			comp_screen,
			comp_exclusion,
			comp_xor,
			comp_knockout,
			comp_mask,
			comp_plus,
			filter,
			paints: Vec::new(),
		};
		if build_paints {
			raster.sync_paints(device, main_layout);
		}
		raster
	}

	/// Adopts whichever Direct3D 11 single-sample custom paints have finished
	/// compiling in `shared`, without blocking on those still compiling in
	/// phase 2.
	#[cfg(windows)]
	fn sync_d3d11_paints_ready(&mut self, shared: &[Arc<CustomPaint>]) {
		debug_assert_eq!(self.samples, 1);
		if self.paints.len() < shared.len() {
			self.paints.resize(shared.len(), None);
		}
		for (slot, paint) in self.paints.iter_mut().zip(shared) {
			if slot.is_none()
				&& let Some(ready) = paint.ready()
			{
				*slot = Some(ready.d3d11_target(self.format, 1));
			}
		}
	}

	/// Builds each newly registered `paint_main` for general primitives
	/// and, on llvmpipe, for rounded fills without paths or shape clips.
	fn sync_paints(&mut self, device: &gpu::Device, main_layout: &gpu::Layout) {
		let built_from = self
			.paints
			.iter()
			.position(Option::is_none)
			.unwrap_or(self.paints.len());
		let paints = crate::custom::paints_from(built_from);
		if paints.is_empty() {
			return;
		}
		let samples = self.samples;
		let format = self.format;
		let end = built_from + paints.len();
		self.paints.resize(end, None);
		let mut fills = self.compact.as_mut().map_or_default(|compact| {
			compact.paints.resize(end, None);
			compact.paints[built_from..].iter_mut()
		});
		// Pair each registration with both of its slots before dispatching.
		// On Vulkan building even a few paints serially can dominate startup.
		let jobs = self.paints[built_from..]
			.iter_mut()
			.zip(paints)
			.map(|(slot, (label, wgsl))| {
				let fill = fills.next();
				move || {
					let module =
						sampled_shader(device, label, &format!("{PRIM_SOURCE}{wgsl}"), samples, true);
					let spec = Spec::paint(label, main_layout, &module, format, samples);
					*slot = Some(if let Some(fill) = fill {
						let compact = Spec { fs: "fs_painted_fill", pathless: true, ..spec };
						let full = device.effect_pipeline(&spec.desc());
						let small = device.effect_pipeline(&compact.desc());
						*fill = Some(small);
						full
					} else {
						device.effect_pipeline(&spec.desc())
					});
				}
			});
		#[cfg(native)]
		if jobs.len() > 1 && device.caps().parallel_pipelines {
			stencil_thread::fan_out(stencil_thread::Qos::Interactive, jobs, |build| build());
			return;
		}
		for build in jobs {
			build();
		}
	}

	/// The pipelines a draw with `p` takes, one pass each: its first
	/// ([`Self::pipeline`]), then the passes after it, which only
	/// component-alpha text has.
	pub(crate) fn passes(&self, p: Pipe) -> (&gpu::Pipeline, &[gpu::Pipeline]) {
		let rest: &[gpu::Pipeline] = cfg_select! {
			windows => {
				if p == Pipe::TextLcd {
					&self.text_lcd[1..]
				} else {
					&[]
				}
			},
			_ => &[],
		};
		(self.pipeline(p), rest)
	}

	fn narrow(&self) -> &NarrowRaster {
		self
			.narrow
			.as_ref()
			.expect("only single-sample surfaces plan narrow composites")
	}

	/// First (usually only) pipeline of a draw with `p`.
	pub(crate) fn pipeline(&self, p: Pipe) -> &gpu::Pipeline {
		match p {
			Pipe::Prim => &self.prim,
			Pipe::PrimPathless => &self.prim_pathless,
			Pipe::ShapeFill => &self.compact.as_ref().unwrap().shape,
			Pipe::SolidPath => &self.compact.as_ref().unwrap().path,
			Pipe::PaintedPath => &self.compact.as_ref().unwrap().painted_path,
			Pipe::PaintedFill(None) => &self.compact.as_ref().unwrap().fill,
			Pipe::PaintedFill(Some(kind)) => self.compact.as_ref().unwrap().paints[kind.slot()]
				.as_ref()
				.expect("registered compact paint"),
			Pipe::CompactComp(mode) => self.compact.as_ref().unwrap().composite(mode),
			Pipe::CompPathless => &self.comp_pathless,
			Pipe::CompBlit => &self.narrow().blit,
			Pipe::CompEdgeBlit => &self.narrow().edge_blit,
			Pipe::CompLinearMask => &self.narrow().linear_mask,
			Pipe::CompRRect => &self.narrow().rrect,
			Pipe::CompBackdrop => &self.narrow().backdrop,
			Pipe::CompBackdropPunch => &self.narrow().backdrop_punch,
			Pipe::Text => &self.text,
			#[cfg(windows)]
			Pipe::TextLcd => &self.text_lcd[0],
			Pipe::Rect => &self.rect,
			Pipe::Fill => &self.fill,
			Pipe::Solid => &self.solid,
			Pipe::Image => &self.image,
			Pipe::Shadow => &self.shadow,
			Pipe::ShadowSharp => &self.shadow_sharp,
			Pipe::ShadowSimple => &self.shadow_simple,
			Pipe::Comp(BlendMode::Normal) => &self.comp_normal,
			Pipe::Comp(BlendMode::SourceOut) => &self.comp_source_out,
			Pipe::Comp(BlendMode::Screen) => &self.comp_screen,
			Pipe::Comp(BlendMode::Exclusion) => &self.comp_exclusion,
			Pipe::Comp(BlendMode::Xor) => &self.comp_xor,
			Pipe::Comp(BlendMode::DestinationOut) => &self.comp_knockout,
			Pipe::Comp(BlendMode::DestinationIn) => &self.comp_mask,
			Pipe::Comp(BlendMode::Plus) => &self.comp_plus,
			Pipe::Comp(_) => &self.comp_blend,
			Pipe::Paint(kind) => self
				.paints
				.get(kind.slot())
				.and_then(Option::as_ref)
				.unwrap_or(&self.prim),
		}
	}
}

/// Whether a `samples`-sample color attachment resolves on `gpu` (always,
/// single-sampled): what [`Caps::samples`] says holds for every color
/// format a frame draws into, a drawable's included.
fn resolves(gpu: &Gpu, samples: u32) -> bool {
	samples == 1 || gpu.device.caps().samples & (1 << samples) != 0
}

/// The largest MSAA sample count up to `wanted` that [`TARGET_FORMAT`]
/// targets support on `gpu`, with per-sample shading (1 without it).
fn supported_samples(gpu: &Gpu, wanted: u32) -> u32 {
	Caps::samples_up_to(gpu.device.caps().samples, wanted)
}

/// A `w x h` render target with the bindings that sample it.
pub fn create_target(device: &gpu::Device, pipes: &Pipelines, w: u32, h: u32) -> Target {
	let texture = device.texture(&TextureDesc::new(
		"stencil target",
		TARGET_FORMAT,
		[w, h],
		Uses::TARGET | Uses::SAMPLED | Uses::COPY_SRC | Uses::COPY_DST,
	));
	let bind = pipes.texture_bind(device, &texture);
	Target { texture, bind, w, h, busy: false, released: 0, used: 0 }
}

/// A `w x 1` readback-only render target for backdrop sensing (`Tex::Sense`):
/// never sampled as a texture or uploaded to, so unified-memory GPUs can keep
/// it in shared storage and read it directly without a GPU blit command buffer.
pub fn create_sense_target(device: &gpu::Device, dummy: &Target, w: u32) -> Target {
	let texture = device.texture(&TextureDesc::new(
		"stencil sense",
		TARGET_FORMAT,
		[w, 1],
		Uses::TARGET | Uses::COPY_SRC,
	));
	Target { texture, bind: dummy.bind.clone(), w, h: 1, busy: false, released: 0, used: 0 }
}

/// `scale` when it is a usable device scale, else 1.
fn sane_scale(scale: f32) -> f32 {
	if scale.is_finite() && scale > 0.0 {
		scale
	} else {
		1.0
	}
}

/// Where [`Renderer::draw_into`] draws a frame.
struct Offscreen<'a> {
	/// The texture drawn into, at least `size`.
	target: &'a gpu::Texture,
	/// The frame's size, device px, drawn into the target's top-left.
	size:   [u32; 2],
	/// A copy out of the target recorded after the frame, in its submission.
	then:   Option<&'a TextureCopy<'a>>,
}

/// What a frame plans into a canvas ([`plan_into`]).
struct Frame<'a, 'g> {
	scene:    &'a Scene,
	glyphs:   &'a mut (dyn GlyphSource + 'g),
	/// Size of the canvas target, device px.
	px:       [u32; 2],
	/// Device px per logical px.
	scale:    f32,
	clear:    Rgba,
	/// This is a frame for a live surface rather than an offscreen render.
	window:   bool,
	/// Who composites the fragments the scene references at its top level.
	compose:  Compose,
	/// Where the serial render work is encoded.
	encoding: Encoding,
}

/// Opaque background color behind transparent backdrop-root pixels:
/// `ground` composited over `clear`, unpremultiplied when translucent (a glass
/// window over an unknown desktop) so a light translucent page is not pulled
/// toward black.
fn sense_under(ground: Rgba, clear: Rgba) -> [f32; 3] {
	let [r, g, b, a] = ground.clamp().premultiply().0;
	let [cr, cg, cb, ca] = clear.clamp().premultiply().0;
	let out =
		PremulRgba([r + cr * (1.0 - a), g + cg * (1.0 - a), b + cb * (1.0 - a), a + ca * (1.0 - a)])
			.unpremultiply()
			.clamp();
	[out.0[0], out.0[1], out.0[2]]
}

/// Starts a frame and plans `frame.scene` into `canvas`: the serial prepass
/// on this thread ([`Shared::begin_frame`], then glyph and path placement),
/// the fragment canvases by dependency level (hashed, planned, uploaded and
/// recorded, on the interactive pool when worthwhile), and `canvas` on the
/// caller, overlapping independent work with that pool. Adds the fragments'
/// counters to the root's, and records the fragment phase's wall time.
/// Returns the fragment canvases' work (finished command buffers and the
/// open encoder `canvas` records into next, [`Rendered::take_encoder`],
/// unless the courier is finishing it, [`Fragments::finish_early`]) and
/// what they published, which `canvas` encodes against.
fn plan_into(
	sh: &mut SharedRef,
	fragments: &mut Fragments,
	canvas: &mut Canvas,
	gpu: &Gpu,
	frame: Frame<'_, '_>,
) -> (Rendered, FragViews) {
	let Frame { scene, glyphs, px, scale, clear, window, compose, encoding } = frame;
	let realized = fragments.realize_drawings(scene);
	let scene = realized.as_deref().unwrap_or(scene);
	let shared = shared_mut(sh);
	shared.begin_frame();
	shared.path_store.begin_frame(&gpu.device);
	shared.sense_under = sense_under(Rgba::from(scene.ground()), clear);
	shared.window_senses = window;
	// Kinds another renderer registered since this one's last frame.
	shared.pipes.sync_custom(&gpu.device);
	let scale = sane_scale(scale);
	let span = tracing::trace_span!("prepass").entered();
	let bounds = crate::Rect::new(0.0, 0.0, px[0] as f32 / scale, px[1] as f32 / scale);
	let schedule = fragments.schedule(sh, &gpu.device, scene, bounds, scale, compose);
	let shared = shared_mut(sh);
	// Defer raster collection to the first atlas miss: until one occurs
	// there is nothing to rasterize, so collection costs nothing; when one
	// does, the whole scene's rasters are queued at once.
	let mut collect = |atlas: &mut Atlas| {
		schedule.queue_rasters(atlas);
		atlas.queue_scene(scene);
	};
	let mut glyphs = GlyphPass::new(glyphs, &mut collect);
	// Placement still uses the original serial page-touch order, so the
	// parallel rasterization only changes when the glyphs are drawn, not the
	// layout they end up in.
	let writers = fragments.prepare(shared, gpu, &mut glyphs, &schedule);
	canvas.prepare_paths(shared, gpu, scene, scale);
	let root_writes = canvas.prepare(shared, gpu, scene, &mut glyphs);
	if writers {
		canvas.prepare_hashes(shared, scene, None);
	}
	shared.atlas.clear_rasters();
	drop(span);
	let view = View {
		px,
		scale,
		device: scale,
		clear,
		clip: None,
		window: None,
		drawable: match compose {
			Compose::Drawable { origin } => Some(origin),
			_ => None,
		},
	};
	let none = FragViews::default();
	// Hashes read no fragment targets. When the present pass draws every
	// reference, the root plan itself reads none either. Overlap this work
	// with a level of readers, but never move it across a shared-state write.
	let independent = !writers && !root_writes && schedule.pieces().is_some();
	let mut root = |sh: &Shared| {
		canvas.prepare_hashes(sh, scene, None);
		if independent {
			canvas.plan(&mut Access::Read(sh), &gpu.device, &none, None, scene, view);
		}
	};
	let mut caller = (!writers).then_some((
		scene.command_count(),
		independent,
		&mut root as &mut dyn FnMut(&Shared),
	));
	let start = web_time::Instant::now();
	let mut rendered = fragments.render(sh, gpu, &schedule, encoding, &mut caller);
	let fragments_ms = ms_since(start);
	fragments.finish_root(sh, &mut caller);
	rendered.pieces = schedule.pieces().map(<[Piece]>::to_vec);
	fragments.recycle(schedule);
	let views = rendered.take_views().unwrap_or_else(|| fragments.views());
	if !independent {
		let composited = if rendered.pieces.is_some() {
			&none
		} else {
			&views
		};
		let mut access = Access::Write(shared_mut(sh), gpu);
		canvas.plan(&mut access, &gpu.device, composited, None, scene, view);
	}
	let t = &mut canvas.timings;
	t.created += rendered.created;
	t.backdrops += rendered.backdrops;
	t.canvases = rendered.planned.len() as u32;
	t.replayed = rendered.replayed;
	t.fragments_ms = fragments_ms;
	(rendered, views)
}

impl Shared {
	/// Starts a frame: frees retired images, superseded deferred rasters and
	/// idle node renders, then advances the frame counter and the glyph atlas.
	pub(crate) fn begin_frame(&mut self) {
		self.drain_retired_images();
		self.retire_deferred_rasters();
		#[cfg(feature = "custom-gpu")]
		self.retire_nodes();
		self.frame += 1;
		self.atlas.begin_frame(self.frame);
	}

	/// [`Renderer::upload_image`].
	pub(crate) fn upload_image(
		&mut self,
		gpu: &Gpu,
		image: &ImageData,
		mipmaps: crate::image::Mipmaps,
	) -> ImageId {
		self.upload_pixels(gpu, [image.width, image.height], image.format, &image.bytes, mipmaps)
	}

	pub(crate) fn upload_pixels(
		&mut self,
		gpu: &Gpu,
		[width, height]: [u32; 2],
		image_format: ImageFormat,
		pixels: &[u8],
		mipmaps: crate::image::Mipmaps,
	) -> ImageId {
		self.drain_retired_images();
		let _span = tracing::trace_span!("upload_image", width, height).entered();
		let bpp = image_format.bytes_per_pixel();
		let format = match image_format {
			ImageFormat::Rgba8Premul => Format::Rgba8,
			ImageFormat::A8 => Format::R8,
		};
		let w = width.clamp(1, self.max_dim);
		let h = height.clamp(1, self.max_dim);
		let size = [w, h];
		let mips = if mipmaps == crate::image::Mipmaps::None {
			1
		} else {
			stencil_color::sampling::mip_count(size)
		};
		let mut entry = self
			.free_images
			.take(size, format, mips)
			.unwrap_or_else(|| {
				let texture = gpu.device.texture(&TextureDesc {
					mips,
					..TextureDesc::new("stencil image", format, size, Uses::SAMPLED | Uses::COPY_DST)
				});
				let bind = self.pipes.texture_bind(&gpu.device, &texture);
				ImageEntry { texture, bind, a8: false, size, format, mips, version: 0 }
			});
		entry.a8 = image_format == ImageFormat::A8;
		let row = w as usize * bpp;
		let len = row * h as usize;
		// Texels as given when they fit; else cropped to the size limit and
		// zero-padded where short.
		let bytes = if width == w && pixels.len() >= len {
			Cow::Borrowed(&pixels[..len])
		} else {
			let src_row = width as usize * bpp;
			let mut bytes = vec![0u8; len];
			for y in 0..h as usize {
				let from = y * src_row;
				let n = row.min(pixels.len().saturating_sub(from));
				if n == 0 {
					break;
				}
				bytes[y * row..y * row + n].copy_from_slice(&pixels[from..from + n]);
			}
			Cow::Owned(bytes)
		};
		gpu.device.write_texture(
			&entry.texture,
			&TextureWrite { at: [0, 0], size, layer: 0, mip: 0, stride: row as u32 },
			&bytes,
		);
		if mips > 1 {
			crate::image::upload_mips(&gpu.device, &entry.texture, size, image_format, &bytes);
		}
		self.image_epoch = self.image_epoch.wrapping_add(1);
		self.insert_image(entry)
	}

	/// [`Renderer::update_image`].
	fn update_image(
		&mut self,
		gpu: &Gpu,
		id: ImageId,
		region: ImageRegion,
		pixels: &[u8],
		stride: usize,
	) {
		#[cfg(target_os = "macos")]
		if self.externals.owns(id.0) {
			return;
		}
		let Some(entry) = self.images.get_mut(&id.0) else {
			return;
		};
		if entry.mips > 1 {
			return;
		}
		let bpp = entry.format.texel_bytes() as usize;
		let r = region.clip_to(entry.size, bpp, pixels.len(), stride);
		let Ok(bytes_per_row) = u32::try_from(stride) else {
			return;
		};
		if r.is_empty() {
			return;
		}
		let _span =
			tracing::trace_span!("update_image", width = r.width, height = r.height).entered();
		let len = (r.height as usize - 1) * stride + r.width as usize * bpp;
		gpu.device.write_texture(
			&entry.texture,
			&TextureWrite {
				at:     [r.x, r.y],
				size:   [r.width, r.height],
				layer:  0,
				mip:    0,
				stride: bytes_per_row,
			},
			&pixels[..len],
		);
		entry.version += 1;
		self.image_epoch = self.image_epoch.wrapping_add(1);
	}

	/// Assigns the bound image its id in this renderer's namespace.
	fn insert_image(&mut self, entry: ImageEntry) -> ImageId {
		let id = self.next_image;
		self.next_image += 1;
		self.images.insert(id, entry);
		self.image_epoch = self.image_epoch.wrapping_add(1);
		ImageId(id)
	}

	/// Inserts a `size` image that a GPU render draws into (a render node's
	/// or a noise source: render target and sampled like an upload); returns its
	/// id.
	pub(crate) fn insert_render_image(&mut self, device: &gpu::Device, [w, h]: [u32; 2]) -> u64 {
		// Copy destination too: like any image, it may be handed to
		// `upload_image` for reuse.
		let texture = device.texture(&TextureDesc::new(
			"stencil render image",
			TARGET_FORMAT,
			[w, h],
			Uses::TARGET | Uses::SAMPLED | Uses::COPY_DST,
		));
		let bind = self.pipes.texture_bind(device, &texture);
		self.insert_image(ImageEntry::rendered(texture, bind)).0
	}

	/// Releases dead sources and superseded scale/viewport variants. The
	/// latest variants stay cached while their retained source remains alive,
	/// even when an enclosing layer reuses its own raster without traversal.
	pub(crate) fn retire_deferred_rasters(&mut self) {
		let frame = self.frame;
		let images = &mut self.images;
		let mut removed = false;
		self.deferred_rasters.retain(|_, cache| {
			let alive = cache.source.strong_count() > 0;
			let refreshed = cache.entries.iter().any(|entry| entry.used == frame);
			cache.entries.retain(|entry| {
				let keep = alive && (!refreshed || entry.used == frame);
				if !keep {
					removed |= images.remove(&entry.image.0).is_some();
				}
				keep
			});
			alive
		});
		if removed {
			self.image_epoch = self.image_epoch.wrapping_add(1);
		}
	}

	pub(crate) fn drain_retired_images(&mut self) {
		let mut queue = self.retired_images.lock();
		for id in queue.drain(..) {
			if self
				.image_leases
				.get(&id.0)
				.and_then(Weak::upgrade)
				.is_some()
			{
				continue;
			}
			self.image_leases.remove(&id.0);
			if let Some(entry) = self.images.remove(&id.0) {
				self.image_epoch = self.image_epoch.wrapping_add(1);
				#[cfg(target_os = "macos")]
				let Some(entry) = self.externals.retire(id.0, entry) else {
					continue;
				};
				self.free_images.put(entry);
			}
		}
		#[cfg(target_os = "macos")]
		self.externals.poll();
	}

	/// [`Renderer::retire_image_on_drop`].
	fn retire_image_on_drop(&mut self, image: ImageId) -> ImageLease {
		if let Some(lease) = self.image_leases.get(&image.0).and_then(Weak::upgrade) {
			return ImageLease(lease);
		}
		let lease = Arc::new(ImageRetirement { image, queue: Arc::downgrade(&self.retired_images) });
		self.image_leases.insert(image.0, Arc::downgrade(&lease));
		ImageLease(lease)
	}

	/// [`Renderer::remove_image`].
	fn remove_image(&mut self, id: ImageId) {
		self.image_leases.remove(&id.0);
		if let Some(entry) = self.images.remove(&id.0) {
			self.image_epoch = self.image_epoch.wrapping_add(1);
			#[cfg(target_os = "macos")]
			let Some(entry) = self.externals.retire(id.0, entry) else {
				return;
			};
			self.free_images.put(entry);
		}
	}

	/// [`Renderer::import_image`].
	#[cfg(target_os = "macos")]
	fn import_image(&mut self, gpu: &Gpu, image: crate::ExternalImage) -> ImageId {
		let (surface, size, release) = image.into_parts();
		let _span = tracing::trace_span!("import_image", width = size[0], height = size[1]).entered();
		let texture = gpu
			.device
			.iosurface_texture("stencil external image", surface.get(), size);
		let bind = self.pipes.texture_bind(&gpu.device, &texture);
		let id = self.insert_image(ImageEntry {
			texture,
			bind,
			a8: false,
			size,
			format: Format::Bgra8,
			mips: 1,
			version: 0,
		});
		self.externals.import(id.0, surface, release);
		self.image_epoch = self.image_epoch.wrapping_add(1);
		id
	}
}

impl Renderer {
	/// Builds pipelines, empty glyph atlases and buffers on `gpu`'s device.
	/// Monochrome and color glyphs allocate their first pages independently.
	pub fn new(gpu: &Gpu) -> Self {
		Self::with_atlas_geometry(gpu, AtlasGeometry::default())
	}

	/// [`Self::new`] with a custom glyph atlas page size and page limits.
	pub fn with_atlas_geometry(gpu: &Gpu, geometry: AtlasGeometry) -> Self {
		let device = &gpu.device;
		let pipes = gpu.pipelines();
		let atlas = Atlas::new(device, geometry);
		let dummy = create_target(device, &pipes, 1, 1);
		// What lacks a texture samples it: a new texture holds anything. A
		// pass clears it, not a write: a target is private, which only a copy
		// writes, and a launch that copies nothing keeps the GPU's copy work
		// (and the driver memory it holds) idle.
		let mut clear = device.commands();
		drop(clear.pass(&PassDesc::new(
			"stencil dummy clear",
			&dummy.texture,
			Load::Clear(PremulRgba([0.0; 4])),
		)));
		device.submit([clear], None);
		let split = splits_frame_data(gpu);
		if split {
			tracing::info!("splitting per-frame data into a stream per binding for this adapter");
		}
		let sh = Shared {
			recycler: Recycler::default(),
			sense_under: [0.0; 3],
			window_senses: false,
			pipes,
			atlas,
			dummy,
			images: HashMap::default(),
			image_epoch: 0,
			path_store: crate::path::PathStore::new(device),
			slots: crate::slots::Slots::default(),
			free_images: FreeImages::default(),
			#[cfg(target_os = "macos")]
			externals: crate::external::Externals::new(device),
			retired_images: Arc::new(Mutex::new(Vec::new())),
			image_leases: HashMap::default(),
			next_image: 1,
			deferred_rasters: HashMap::default(),
			#[cfg(feature = "custom-gpu")]
			nodes: HashMap::default(),
			#[cfg(feature = "custom-gpu")]
			node_states: HashMap::default(),
			#[cfg(feature = "custom-gpu")]
			drawn: HashMap::default(),
			frame: 0,
			max_dim: device.caps().max_texture_size,
			avoid_pot: gpu.api().is_gl() && device.info().is_llvmpipe(),
			edge: 1.0,
			pixel_edge: 1.0,
			split,
		};
		let root = Canvas::new(device);
		Self {
			sh: SharedRef::new(sh),
			root,
			scratch: Vec::new(),
			fragments: Fragments::default(),
			gpu_timer: None,
			offscreen: None,
			drawn: None,
			multisampled: None,
			frame_version: 0,
			composed: None,
			screen: None,
			present_damage_base: None,
			side_renders: 0,
			side_created: 0,
			timings: crate::FrameTimings::default(),
			ending: false,
			#[cfg(any(windows, target_os = "linux"))]
			held: None,
			waited_ms: 0.0,
			#[cfg(any(target_os = "macos", target_os = "ios"))]
			frames_before: 0,
			#[cfg(native)]
			pending_pipeline_epoch: None,
		}
	}

	/// CPU phases and counters of the last render: a window frame
	/// ([`Self::present`], [`Self::render_offscreen`]) or a side render
	/// ([`Self::render_to_texture`], [`Self::render_to_image`], whose
	/// counters are its scratch canvas's and the fragments it planned).
	pub const fn frame_timings(&self) -> crate::FrameTimings {
		self.timings
	}

	/// Turns GPU frame timing of window frames on or off; returns whether
	/// it is on (the device needs timestamp queries).
	pub fn set_gpu_timing(&mut self, gpu: &Gpu, on: bool) -> bool {
		// The frame shown ahead maps its slot of the timer it was drawn with.
		self.finish_shown();
		self.gpu_timer = if on {
			crate::timing::GpuTimer::new(gpu)
		} else {
			None
		};
		self.gpu_timer.is_some()
	}

	/// Every canvas: the root, the scratch canvases and the fragments'.
	fn canvases_mut(&mut self) -> impl Iterator<Item = &mut Canvas> {
		std::iter::once(&mut self.root)
			.chain(self.scratch.iter_mut().map(|s| &mut s.canvas))
			.chain(self.fragments.canvases_mut())
	}

	/// Applies `options`' rasterization settings: anti-aliased or hard edges
	/// and the MSAA sample count ([`RenderOptions::msaa`], lowered to what
	/// the GPU supports: [`Self::samples`]). A change rebuilds the pipelines
	/// when the sample count changed and redraws everything the next frame
	/// (cached layer rasters hold the old edges); an unchanged call is free,
	/// so drivers call it every frame. It also takes the fragment canvas
	/// cache policy ([`RenderOptions::fragment_retain_bytes`],
	/// [`RenderOptions::fragment_retain_age`],
	/// [`RenderOptions::planner_lanes`]).
	pub fn set_options(&mut self, gpu: &Gpu, options: &RenderOptions) {
		self.fragments.set_options(options);
		let samples = supported_samples(gpu, options.msaa);
		let (edge, pixel_edge) = if options.antialias {
			// Per-sample ramps as wide as the sample spacing.
			((samples as f32).sqrt(), 1.0)
		} else {
			(HARD_EDGE, HARD_EDGE)
		};
		if samples == self.samples() && edge == self.sh.edge && pixel_edge == self.sh.pixel_edge {
			return;
		}
		// Every canvas changes: the frame shown ahead ends first.
		self.finish_shown();
		tracing::debug!(
			samples,
			previous_samples = self.samples(),
			antialias = options.antialias,
			"render options changed"
		);
		if samples != self.samples() {
			self.multisampled = None;
			let sh = shared_mut(&mut self.sh);
			sh.pipes.drawables.retain(|r| r.samples == 1);
			sh.pipes.blit_over.retain(|&(_, n), _| n == 1);
			let p = &sh.pipes;
			sh.pipes.msaa = (samples > 1).then(|| p.multisampled(&gpu.device, samples));
			for canvas in self.canvases_mut() {
				canvas.drop_shadows();
			}
		}
		let sh = shared_mut(&mut self.sh);
		sh.edge = edge;
		sh.pixel_edge = pixel_edge;
		let frame = sh.frame;
		for canvas in self.canvases_mut() {
			canvas.drop_rasters(frame);
		}
	}

	/// Registers a filter pass for [`Filter::Custom`](crate::Filter::Custom)
	/// and starts building its pipeline in the background, shared by every
	/// renderer on the device (the first frame drawing it waits for it).
	/// Kinds are process-wide: a label registered before returns its kind.
	/// Apps call it at startup for their layer effects.
	pub fn register_filter(&mut self, gpu: &Gpu, desc: FilterDesc) -> FilterKind {
		let kind = crate::custom::register_filter(desc);
		shared_mut(&mut self.sh).pipes.sync_custom(&gpu.device);
		kind
	}

	/// Registers a paint kind for [`Paint::Custom`](crate::Paint::Custom) and
	/// builds its primitive pipelines here (other renderers build them at
	/// their next frame). Kinds are process-wide: a label registered before
	/// returns its kind. Apps call it at startup for their analytic paints.
	pub fn register_paint(&mut self, gpu: &Gpu, desc: PaintDesc) -> PaintKind {
		let kind = crate::custom::register_paint(desc);
		shared_mut(&mut self.sh).pipes.sync_custom(&gpu.device);
		kind
	}

	/// MSAA samples per pixel of drawing passes (1 without MSAA).
	pub fn samples(&self) -> u32 {
		self.sh.pipes.passes().samples
	}

	/// Settings to reproduce this renderer's shape edges on an offscreen
	/// worker. Presentation and cache policies stay at their defaults.
	#[must_use]
	pub fn raster_options(&self) -> RenderOptions {
		RenderOptions {
			antialias: self.sh.pixel_edge != HARD_EDGE,
			msaa: self.samples(),
			..RenderOptions::default()
		}
	}

	/// Collects GPU times of frames that finished since the last frame (after
	/// waiting on the GPU, to have the latest frame's).
	pub fn poll_gpu_timing(&mut self) {
		if let Some(timer) = &mut self.gpu_timer {
			timer.collect();
		}
	}

	/// GPU times (ms) of presented frames that completed since the last call,
	/// oldest first (they trail the CPU by a frame or two).
	pub fn take_gpu_times(&mut self) -> Vec<f64> {
		self
			.gpu_timer
			.as_mut()
			.map_or_default(crate::timing::GpuTimer::take)
	}

	/// Uploads an image for [`Scene::image`] / [`Scene::mask`] and
	/// [`Filter::Displacement`](crate::Filter::Displacement) maps. This
	/// uploads only level zero so later region updates write just that region.
	/// A freed image of the same layout can lend its texture.
	pub fn upload_image(&mut self, gpu: &Gpu, image: &ImageData) -> ImageId {
		// Writes and side renders follow the drawn frame's passes, as they would
		// once submitted.
		self.settle(gpu);
		shared_mut(&mut self.sh).upload_image(gpu, image, crate::image::Mipmaps::None)
	}

	/// Uploads static pixels and a complete mip chain for
	/// [`crate::Sampling::HighQuality`]. Replace the image rather than using
	/// [`Self::update_image`] to change its pixels.
	pub fn upload_mipmapped_image(&mut self, gpu: &Gpu, image: &ImageData) -> ImageId {
		self.settle(gpu);
		shared_mut(&mut self.sh).upload_image(gpu, image, crate::image::Mipmaps::Immutable)
	}

	/// Rewrites `region` of uploaded image `id` in place from `pixels`: rows
	/// of `region.width` texels in the image's format (4 bytes of
	/// premultiplied RGBA, or 1 of A8 coverage), `stride` bytes apart. A
	/// raster that changes a little at a time (a shared screen) then costs
	/// only its changed texels instead of a new upload. The next frame
	/// redraws wherever the image shows and re-rasters the cached layers
	/// that draw it.
	///
	/// The region is clipped to the image's texture (an upload beyond the
	/// GPU's size limit was cropped) and to the rows `pixels` holds in full
	/// ([`ImageRegion::clip_to`]). Nothing happens when `id` was removed or
	/// imported (`import_image`, macOS), has mip levels, nothing of the region
	/// is left, or `stride` is shorter than a row.
	pub fn update_image(
		&mut self,
		gpu: &Gpu,
		id: ImageId,
		region: ImageRegion,
		pixels: &[u8],
		stride: usize,
	) {
		// Writes and side renders follow the drawn frame's passes, as they would
		// once submitted.
		self.settle(gpu);
		shared_mut(&mut self.sh).update_image(gpu, id, region, pixels, stride);
	}

	/// Sets the values slot `id` gives the layers naming it (`Layer::slot`): the
	/// next frame composites them with these, replanning only the canvases
	/// that hold such a layer.
	pub fn set_slot(&mut self, id: crate::SlotId, value: crate::SlotValue) {
		shared_mut(&mut self.sh).slots.set(id, value);
	}

	/// Forgets slot `id`: its layers composite with their own values again.
	pub fn remove_slot(&mut self, id: crate::SlotId) {
		shared_mut(&mut self.sh).slots.remove(id);
	}

	/// Whether the last frame left glyphs out for want of atlas room. The next
	/// frame makes room and draws them: render one even when the scene is
	/// unchanged.
	pub fn missing_glyphs(&self) -> bool {
		self.sh.atlas.overflowed(self.sh.frame)
	}

	/// Whether the last frame kept a fragment canvas at a raster scale its
	/// references no longer want: one held through their zoom, which spares
	/// a raster every frame of the motion ([`crate::raster_scale`]), drawn
	/// at the exact scale by the next frame. Render one even when the scene
	/// is unchanged, or the canvas stays coarse (blurred, magnified) until
	/// something else draws.
	pub const fn settling(&self) -> bool {
		self.fragments.settling()
	}

	/// Whether the last frame skipped an effect whose shader was still
	/// compiling in phase-2 background warming, and at least one deferred
	/// shader has finished compiling since (or background warming
	/// completed) so a redraw now will draw it.
	#[cfg(native)]
	pub fn pipelines_landed(&self) -> bool {
		self
			.pending_pipeline_epoch
			.is_some_and(|seen| self.sh.pipes.ready_epoch() != seen || !self.sh.pipes.warming())
	}

	/// Registers `wake` to fire when background-compiled pipelines finish so
	/// a window that skipped an effect redraws promptly.
	#[cfg(native)]
	pub fn on_pipeline_ready(&self, wake: impl Fn() + Send + Sync + 'static) {
		self.sh.pipes.on_pipeline_ready(wake);
	}

	/// Drops every glyph in the atlas and every cached layer raster.
	///
	/// Glyph keys and layer cache keys are only meaningful to the producer
	/// that minted them (a font system, a document's node ids). Call this when
	/// that producer is replaced, e.g. a fresh document with its own
	/// `FontSystem`, so reused keys cannot pick up the old glyphs or rasters,
	/// and after GPU work failed ([`crate::Gpu::failures`]): the atlas and
	/// every canvas would go on showing the glyphs and pixels it never wrote.
	pub fn reset_caches(&mut self) {
		self.finish_shown();
		tracing::debug!(
			layers = self.root.caches.cache.len(),
			images = self.sh.images.len(),
			"resetting the caches"
		);
		let sh = shared_mut(&mut self.sh);
		sh.atlas.clear();
		for (_, cache) in sh.deferred_rasters.drain() {
			for entry in cache.entries {
				if sh.images.remove(&entry.image.0).is_some() {
					sh.image_epoch = sh.image_epoch.wrapping_add(1);
				}
			}
		}
		#[cfg(feature = "custom-gpu")]
		sh.drop_nodes();
		let frame = sh.frame;
		for canvas in self.canvases_mut() {
			canvas.drop_rasters(frame);
		}
	}

	/// Current content revision, or `None` after the image was removed.
	/// Only successful pixel updates advance this stamp.
	pub fn image_version(&self, image: ImageId) -> Option<u64> {
		self.sh.images.get(&image.0).map(|entry| entry.version)
	}

	/// Monotonic epoch advanced whenever any image is added, updated, or
	/// removed.
	pub fn image_epoch(&self) -> u64 {
		self.sh.image_epoch
	}

	/// Whether `lease` still names a live texture in this renderer. A painter
	/// may be replayed by another renderer whose numeric image IDs overlap.
	pub fn owns_image(&self, lease: &ImageLease) -> bool {
		self
			.sh
			.image_leases
			.get(&lease.id().0)
			.is_some_and(|weak| weak.as_ptr() == Arc::as_ptr(&lease.0))
	}

	/// Arranges retirement when the last lease (including scene references)
	/// drops. Repeated registration of a live image shares the same lifetime.
	pub fn retire_image_on_drop(&mut self, image: ImageId) -> ImageLease {
		shared_mut(&mut self.sh).retire_image_on_drop(image)
	}

	/// Frees an uploaded image; later references to it draw nothing. Its
	/// texture stays for a while for [`Self::upload_image`] to reuse; an
	/// imported image's (`import_image`, macOS) goes back to its owner
	/// instead, once no GPU work may read it.
	pub fn remove_image(&mut self, id: ImageId) {
		shared_mut(&mut self.sh).remove_image(id);
		#[cfg(target_os = "macos")]
		self.hand_back();
	}

	/// Registers `image` as an image scenes can draw (`Scene::image`), sampled
	/// as premultiplied RGBA like an upload, without copying its texels.
	#[cfg(target_os = "macos")]
	pub fn import_image(&mut self, gpu: &Gpu, image: crate::ExternalImage) -> ImageId {
		shared_mut(&mut self.sh).import_image(gpu, image)
	}

	/// Hands back the imported images let go of that no GPU work reads any
	/// more ([`crate::external::Externals`]), stamping those let go of since
	/// when every frame recorded so far is committed: none is drawn and
	/// unsubmitted, or with the courier.
	#[cfg(target_os = "macos")]
	fn hand_back(&mut self) {
		let idle = self.drawn.is_none() && !self.ending;
		let externals = &mut shared_mut(&mut self.sh).externals;
		if idle {
			externals.stamp();
		}
		externals.poll();
	}

	/// Drops fragment `id`'s canvas now (its source is gone for good) rather
	/// than keeping it hidden until the retention budget or age drops it; its
	/// textures go to the free targets other canvases reuse. A later frame
	/// drawing `id` starts its canvas over. Between frames.
	pub fn remove_fragment(&mut self, id: FragmentId) {
		self.fragments.remove(&self.sh, id);
	}

	/// Draws `fragment` wherever a scene references an older version of its
	/// id, until a newer one is published or [`Self::remove_fragment`]: a
	/// recording kept while a fragment it references recorded alone shows
	/// that fragment's newest recording. Between frames.
	pub fn publish_fragment(&mut self, fragment: &Arc<crate::Fragment>) {
		self.fragments.publish(fragment);
	}

	/// Drops the canvases of fragments no window frame drew for longer than
	/// they are kept (wall time: idle windows age them too); returns how long
	/// until the next one would go, to run this again then (`None`: none is
	/// left). Window frames do it themselves. Between frames.
	pub fn trim_fragments(&mut self) -> Option<std::time::Duration> {
		// Trimming waits for the courier: a window waiting for it draws
		// nothing this turn, and trims on the turn that draws.
		if self.submitting() {
			return None;
		}
		self.finish_shown();
		#[cfg(target_os = "macos")]
		self.hand_back();
		self.fragments.trim(&self.sh, web_time::Instant::now())
	}

	/// Under memory pressure, releases the canvases of fragments out of sight
	/// regardless of retention, targets and image textures kept for reuse,
	/// side renders' canvases and all glyph atlas pages. Later frames rebuild
	/// what they need. A frame waiting for a drawable can still present.
	pub fn release_unseen(&mut self, gpu: &Gpu) {
		self.settle(gpu);
		#[cfg(target_os = "macos")]
		self.hand_back();
		self
			.fragments
			.release_hidden(&self.sh, web_time::Instant::now());
		self.release_side_canvases();
		// Visible canvases keep their pixels, not the uploads binding the
		// old pages. The atlas epoch prevents replaying stale glyph slots.
		for canvas in self.fragments.canvases_mut() {
			canvas.shrink_frame_data();
		}
		let sh = shared_mut(&mut self.sh);
		sh.recycler.clear();
		sh.free_images.clear();
		sh.atlas.shrink(gpu);
		if self.drawn.is_some() {
			// Only draw() leaves a pending frame. Its final pass copies
			// the retained root; it no longer samples the glyphs.
			self.root.rebind_atlas(sh);
		} else {
			self.root.shrink_frame_data();
		}
		tracing::info!(memory = ?self.memory(0), "released what no frame draws");
	}

	/// The GPU memory this renderer holds, by what holds it, with the
	/// `largest` fragment canvases holding the most.
	#[must_use]
	pub fn memory(&self, largest: usize) -> crate::Memory {
		let mut scratch = crate::CanvasMemory::default();
		for s in &self.scratch {
			scratch.add(&s.canvas.memory());
		}
		let (shown, hidden, mut each) = self.fragments.memory();
		each.truncate(largest);
		let mut root = self.root.memory();
		root.msaa += self.multisampled.as_ref().map_or(0, |m| m.bytes);
		crate::Memory {
			root,
			scratch,
			shown,
			hidden,
			recycler: self.sh.recycler.bytes(),
			glyphs: self.sh.atlas.bytes(),
			images: self.sh.images.values().map(ImageEntry::bytes).sum(),
			free_images: self.sh.free_images.bytes,
			largest: each,
		}
	}

	/// Draws `scene` at `scale` device px per logical px for `surface`:
	/// plans and encodes every pass of the window frame; [`Self::present`]
	/// submits them with its last, the copy into a drawable, in one
	/// submission ([`Self::submit_drawn`] submits them ahead for a frame that
	/// waits for a drawable). Needs no drawable, so a host whose surface holds
	/// them all draws at the refresh and presents once one comes back, the wait
	/// costing the frame none of its time. A frame drawn before and never
	/// presented is submitted without its copy and dropped; one the screen
	/// shows already uploads nothing for its root canvas (on macOS, encoding is
	/// deferred to the courier thread after setup unless `surface` presents
	/// inside a Core Animation transaction, as [`Self::render_surface`] does).
	/// False when the surface has nothing to draw, or while the courier
	/// still submits passes handed to it with no present
	/// ([`Self::submitting`]): drawing would wait for them on this thread.
	pub fn draw(
		&mut self,
		gpu: &Gpu,
		surface: &Surface,
		scene: &Scene,
		glyphs: &mut dyn GlyphSource,
		scale: f32,
		clear: Rgba,
	) -> bool {
		if self.submitting() {
			return false;
		}
		self.begin_window_frame(gpu);
		let Some(placement) = Placement::of(surface) else {
			return false;
		};
		let encoding = self.frame_encoding(gpu, surface);
		self.draw_frame(gpu, placement, scene, glyphs, scale, clear, Compose::Present, encoding);
		self.drawn.is_some()
	}

	/// Draws and presents together when the host expects a drawable to be
	/// available: the frame's passes and its final pass into the drawable go
	/// out in one submission, with no part finished ahead (on Metal, one
	/// command buffer that also presents the drawable). On mobile, unless
	/// something reads the root canvas's frame (a backdrop filter), its final
	/// pass draws straight into the drawable, under MSAA into a multisampled
	/// attachment it resolves there. macOS keeps the retained root, whose
	/// present pass composites the fragments the scene hoists. Use
	/// [`Self::draw`] if presentation must wait.
	pub fn render_surface(
		&mut self,
		gpu: &Gpu,
		surface: &mut Surface,
		scene: &Scene,
		glyphs: &mut dyn GlyphSource,
		scale: f32,
		clear: Rgba,
	) -> Presented {
		self.begin_window_frame(gpu);
		let Some(placement) = Placement::of(surface) else {
			return Presented::Hidden;
		};
		let compose = if cfg!(target_os = "macos") {
			Compose::Present
		} else {
			placement.immediate(gpu, self.samples(), clear)
		};
		let encoding = self.frame_encoding(gpu, surface);
		self.draw_frame(gpu, placement, scene, glyphs, scale, clear, compose, encoding);
		self.present(gpu, surface)
	}

	/// Acquires a drawable for the frame just drawn, encodes its final pass
	/// and presents it ([`Presented::Shown`]).
	///
	/// A frame that changed no pixel of the window's canvas since the frame last
	/// shown, at the same size, place, format, alpha mode and clear color, needs
	/// no drawable: it is [`Presented::Shown`] without acquiring, copying or
	/// presenting, unless [`Self::forget_screen`] came since. Such a frame
	/// drawn when the screen showed it already uploaded nothing for its root
	/// canvas; [`Self::forget_screen`] between its draw and present makes it
	/// [`Presented::Late`].
	///
	/// Skips the frame, also dropping it, as [`Presented::Hidden`] while the
	/// surface has nothing to show it in (unconfigured, empty or occluded)
	/// and as [`Presented::Late`] when no drawable came in time, nothing was
	/// drawn since the last present, an upload failed, or the surface
	/// changed size or format since the draw. While the courier still
	/// submits passes handed to it with no present ([`Self::submitting`]) it
	/// returns as skipped without waiting, keeping a frame drawn before for a
	/// later present or the next draw. A frame that shows nothing has its
	/// passes submitted on the courier too where frames are shown ahead.
	///
	/// On Android, macOS, Windows and Linux (Vulkan) the frame is shown ahead
	/// ([`SHOW_AHEAD`]), unless it presents inside its Core Animation
	/// transaction: its passes go to the renderer's courier thread, which
	/// submits them and presents the drawable with them, while this returns
	/// [`Presented::Shown`] at once. The frame ends (its canvases' targets go
	/// back to their pools) when whatever this renderer does next that plans,
	/// submits or writes waits for that: the next [`Self::draw`] or
	/// present, an upload, a side render. So does the surface before it
	/// hands out another drawable, reconfigures or drops. Until then the
	/// caller's thread is free: the next frame's style, layout and paint
	/// run beside the present, and only a GPU more than a frame behind
	/// holds them up. A window's first frames, drawn under its setup's
	/// error scopes, are presented here.
	pub fn present(&mut self, gpu: &Gpu, surface: &mut Surface) -> Presented {
		self.present_with(gpu, surface, || {})
	}

	/// Runs `before_present` once a drawable has been acquired, immediately
	/// before handing it off. A skipped or unchanged frame commits no native
	/// child geometry: the platform can carry it on its next parent commit.
	pub fn present_with(
		&mut self,
		gpu: &Gpu,
		surface: &mut Surface,
		before_present: impl FnOnce(),
	) -> Presented {
		let placement = Placement::of(surface);
		let skip = if placement.is_some() {
			Presented::Late
		} else {
			Presented::Hidden
		};
		// Passes the courier still submits with no present would hold this
		// thread here: a frame drawn before them waits, to go out or be
		// dropped by the next draw ([`Self::submitting`]).
		if self.submitting() {
			return skip;
		}
		// The final pass follows the work submitted ahead and the previous frame.
		self.finish_shown();
		let Some(mut drawn) = self.drawn.take() else {
			return skip;
		};
		// A side render since the draw may have changed the retained pieces.
		if placement != Some(drawn.placement) || !self.pieces_hold(&drawn) {
			self.present_damage_base = None;
			self.submit_unshown(gpu, surface, &mut drawn);
			return skip;
		}
		let screen = Screen {
			version:    drawn.version,
			placement:  drawn.placement,
			background: drawn.background,
		};
		if self.screen == Some(screen) {
			// The drawable on screen already shows this frame; what the fragment
			// canvases drew off screen still goes to the GPU.
			let t = &mut self.root.timings;
			t.acquire_ms = 0.0;
			t.present_ms = 0.0;
			t.unchanged = true;
			// Nothing the user sees changed. Don't ask offscreen fragments
			// to keep repainting just to retry their unshown statistics.
			drawn.senses.clear();
			self.submit_unshown(gpu, surface, &mut drawn);
			return Presented::Shown;
		}
		if drawn.shown {
			self.present_damage_base = None;
			self.submit_unshown(gpu, surface, &mut drawn);
			return Presented::Late;
		}
		// Presentation damage is trustworthy only when the last presented frame
		// is still what the screen shows (not forgotten/skipped/resized/etc.),
		// had the same placement and background, and both frames are retained
		// root blits without hoisted pieces.
		let base = (drawn.placement, drawn.background);
		let damage = (self.screen.is_some() && self.present_damage_base == Some(base))
			.then(|| drawn.present_damage.take())
			.flatten();
		let next_base =
			(matches!(drawn.root, Root::Blit(_)) && drawn.pieces.is_none()).then_some(base);
		// Until this present shows, the screen may hold anything.
		self.screen = None;
		self.present_damage_base = None;
		let start = web_time::Instant::now();
		let span = tracing::trace_span!("acquire").entered();
		let acquired = surface.acquire(gpu);
		drop(span);
		self.root.timings.acquire_ms = ms_since(start);
		let mut drawable = match acquired {
			Acquired::Drawable(drawable) => drawable,
			Acquired::Skip(skip) => {
				self.submit_unshown(gpu, surface, &mut drawn);
				return skip;
			},
		};
		drawable.set_damage(damage);
		before_present();
		#[cfg(native)]
		if self.shows_ahead(gpu, surface) {
			self.show_frame(gpu, surface, drawable, drawn);
			self.screen = Some(screen);
			self.present_damage_base = next_base;
			return Presented::Shown;
		}
		let target = drawable.texture().clone();
		self.submit_frame(gpu, &target, drawn, Some(drawable), None);
		self.screen = Some(screen);
		self.present_damage_base = next_base;
		self.end_window_frame();
		Presented::Shown
	}

	/// Makes the next [`Self::present`] show its frame even when it changed
	/// nothing: the screen may not show the last frame presented (the window was
	/// hidden, exposed or resized), or the present must go out with the frame
	/// (native view geometry in its transaction).
	pub const fn forget_screen(&mut self) {
		self.screen = None;
		self.present_damage_base = None;
	}

	/// Whether the fragment canvases `drawn`'s copy draws are still as they
	/// were when it was drawn: no frame rendered canvases since, or each
	/// still publishes the target the copy holds.
	fn pieces_hold(&self, drawn: &Drawn) -> bool {
		drawn.pieces.as_ref().is_none_or(|pieces| {
			drawn.epoch == self.fragments.epoch()
				|| pieces.iter().all(|piece| {
					self
						.fragments
						.published(piece.id)
						.is_some_and(|now| Arc::ptr_eq(now, &piece.published))
				})
		})
	}

	/// Submits the passes `drawn` still holds, without drawing into a
	/// drawable. A frame whose canvases recorded nothing submits nothing: a
	/// recorder holding no command reaches no GPU.
	fn submit_work(gpu: &Gpu, drawn: &mut Drawn) {
		crate::sense::discard(&mut drawn.senses);
		if let Some(Work { mut rendered, commands }) = drawn.work.take() {
			rendered.lead = None;
			rendered.submit(&gpu.device, commands, None);
		}
	}

	/// [`Self::submit_work`] for a frame that ends without a present, then
	/// ends it.
	fn submit_and_end(&mut self, gpu: &Gpu, drawn: &mut Drawn) {
		Self::submit_work(gpu, drawn);
		self.end_window_frame();
	}

	/// [`Self::submit_and_end`] for a drawn window frame [`Self::present`]
	/// shows nothing of (unchanged on screen, late, misplaced, or no
	/// drawable came). Where frames are shown ahead (Linux Vulkan, Windows),
	/// its passes go to the courier like a shown frame's, since a submission
	/// can block there for seconds (Direct3D 11 replay and flush, a
	/// `vkQueueSubmit` the kernel holds), and its canvases end their frame
	/// once they landed ([`Self::finish_shown`]); until then the window
	/// draws nothing ([`Self::submitting`]). The frame ends with no GPU timer
	/// lap: it stamped no end, as on this thread.
	fn submit_unshown(&mut self, gpu: &Gpu, surface: &Surface, drawn: &mut Drawn) {
		#[cfg(any(windows, target_os = "linux"))]
		if self.shows_ahead(gpu, surface) {
			crate::sense::discard(&mut drawn.senses);
			if let Some(Work { mut rendered, commands }) = drawn.work.take() {
				rendered.lead = None;
				self.fragments.submit_ahead(&gpu.device, rendered, commands);
			}
			self.timings = self.root.timings;
			if self.fragments.handed_off() {
				self.held = Some(Held::Window);
			} else {
				self.end_canvases();
			}
			return;
		}
		#[cfg(not(any(windows, target_os = "linux")))]
		let _ = surface;
		self.submit_and_end(gpu, drawn);
	}

	/// Whether the courier thread still submits passes this renderer handed
	/// it with no present: a side render ([`Self::render_to_texture`]) or a
	/// window frame [`Self::present`] showed nothing of. Never blocks. A
	/// submission can sit in the driver for seconds (Linux Vulkan: a
	/// `vkQueueSubmit` the kernel holds; Direct3D 11: replay and flush), and
	/// whatever this renderer plans, submits or
	/// writes next waits for it; meanwhile [`Self::draw`], [`Self::present`]
	/// and [`Self::trim_fragments`] do nothing, so a window leaves its frame
	/// to a later turn as it does while [`Surface::buffer_free`] is false.
	/// Always false where nothing is handed over that way.
	#[cfg_attr(
		not(any(windows, target_os = "linux")),
		expect(clippy::missing_const_for_fn, reason = "Linux and Windows ask the courier")
	)]
	pub fn submitting(&self) -> bool {
		#[cfg(any(windows, target_os = "linux"))]
		{
			self.held.is_some() && self.fragments.in_flight()
		}
		#[cfg(not(any(windows, target_os = "linux")))]
		false
	}

	/// Submits the passes of the frame [`Self::draw`] drew now, for a frame that
	/// waits for a drawable: the GPU renders it meanwhile, and its copy goes in
	/// a recorder of its own at [`Self::present`]. The renderer's courier
	/// thread submits them beside the caller, so this returns at once;
	/// whatever this renderer submits or writes next waits for them first
	/// and so still follows them. A frame presented as it is drawn
	/// ([`Self::render_surface`], or [`Self::present`] right after
	/// [`Self::draw`]) skips it: its passes and the copy go out in one
	/// submission.
	pub fn submit_drawn(&mut self, gpu: &Gpu) {
		if let Some(drawn) = &mut self.drawn
			&& let Some(Work { rendered, mut commands }) = drawn.work.take()
		{
			// The present pass follows in a later submission: the frame's GPU
			// time leaves out the wait between them.
			if let Some(timer) = &mut self.gpu_timer {
				timer.split(&mut commands);
			}
			self.fragments.submit_ahead(&gpu.device, rendered, commands);
		}
	}

	/// Whether the GPU still runs a window frame older than the last one
	/// drawn ([`Self::draw`], [`Self::render_surface`]). Another frame drawn
	/// now would queue behind both: with frames heavier on the GPU than a
	/// refresh, a window drawing every refresh grows a backlog that delays
	/// every present and readback more and more, so it draws none while
	/// this holds and the frame rate settles at what the GPU sustains.
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	pub fn gpu_behind(&self, gpu: &Gpu) -> bool {
		gpu.device.completed() < self.frames_before
	}

	/// Whether the next window frame is shown ahead ([`SHOW_AHEAD`]): not a
	/// window's first frames, which are submitted and presented on the
	/// caller's thread, inside its setup's error scopes
	/// ([`Fragments::end_setup`]), nor one `surface` presents inside its Core
	/// Animation transaction. On Linux only Vulkan needs the courier (OpenGL
	/// submits and swaps on its own worker thread).
	#[cfg(native)]
	#[cfg_attr(
		not(any(target_os = "macos", target_os = "ios", target_os = "linux")),
		expect(
			clippy::missing_const_for_fn,
			reason = "macOS/iOS read layer state and Linux reads gpu.api()"
		)
	)]
	fn shows_ahead(&self, gpu: &Gpu, surface: &Surface) -> bool {
		SHOW_AHEAD
			&& self.fragments.past_setup()
			&& !surface.presents_with_transaction()
			&& (!cfg!(target_os = "linux") || gpu.api() == gpu::Api::Vulkan)
	}

	/// How a window frame's serial passes encode for `surface`.
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	fn frame_encoding(&self, gpu: &Gpu, surface: &Surface) -> Encoding {
		if cfg!(target_os = "macos") && self.shows_ahead(gpu, surface) {
			Encoding::Ahead
		} else {
			Encoding::Here
		}
	}

	/// How a window frame's serial passes encode for `surface`.
	#[cfg(not(any(target_os = "macos", target_os = "ios")))]
	#[expect(clippy::unused_self, reason = "macOS reads setup and layer transaction state")]
	const fn frame_encoding(&self, _gpu: &Gpu, _surface: &Surface) -> Encoding {
		Encoding::Here
	}

	/// Returns once the window frame the courier is showing
	/// ([`Self::show_frame`]) is presented (as [`Fragments::land`], which
	/// it calls, for the passes submitted ahead) and ends that frame: its
	/// GPU timer lap runs and its canvases end theirs, as after a present
	/// on this thread. Every entry that plans, submits or writes calls it
	/// first, so a frame still ends before the next one is planned; what
	/// only keeps the renderer's books between frames (slots, published and
	/// removed fragments, removed images) need not wait for it.
	fn finish_shown(&mut self) {
		if !self.ending {
			self.fragments.land();
			// Handed over only once the frame shown before ended.
			#[cfg(any(windows, target_os = "linux"))]
			self.end_held();
			return;
		}
		self.ending = false;
		let start = web_time::Instant::now();
		self.fragments.land();
		self.waited_ms += ms_since(start);
		if let Some(timer) = &mut self.gpu_timer {
			timer.map();
		}
		self.end_canvases();
	}

	/// Has the drawn frame's passes submitted before returning: those still
	/// held are submitted here and those the courier has
	/// ([`Self::submit_drawn`]) awaited. Queue writes and side renders that
	/// must follow them in submission call it first.
	fn settle(&mut self, gpu: &Gpu) {
		self.finish_shown();
		if let Some(drawn) = &mut self.drawn
			&& let Some(Work { rendered, commands }) = drawn.work.take()
		{
			rendered.submit(&gpu.device, commands, None);
		}
	}

	/// Ends the window frame drawn before, if any ([`Self::drop_drawn`]),
	/// and notes the work committed up to here for [`Self::gpu_behind`].
	fn begin_window_frame(&mut self, gpu: &Gpu) {
		self.drop_drawn(gpu);
		#[cfg(any(target_os = "macos", target_os = "ios"))]
		{
			self.frames_before = gpu.device.committed();
		}
	}

	/// Ends the window frame [`Self::draw`] drew, if any, without presenting
	/// it: its passes are submitted without the copy and its canvases go back
	/// as after a present.
	fn drop_drawn(&mut self, gpu: &Gpu) {
		// The end of the frame follows the passes submitted ahead, and a new
		// frame the one shown ahead.
		self.finish_shown();
		if let Some(mut drawn) = self.drawn.take() {
			// A dropped frame still mutated the retained root canvas on the GPU,
			// so the next presented frame's root redraw is no longer a diff
			// against the last presented frame.
			self.present_damage_base = None;
			self.submit_and_end(gpu, &mut drawn);
		}
		#[cfg(target_os = "macos")]
		self.hand_back();
	}

	/// Renders `scene` like a deferred window frame (retained root with a
	/// final blit) into an offscreen `width_px x height_px` target in the
	/// window's swapchain format, without presenting or reading back: a
	/// headless driver's frame, for timing ([`Self::frame_timings`], GPU
	/// timing). It draws the root canvas like a window frame.
	pub fn render_offscreen(
		&mut self,
		gpu: &Gpu,
		scene: &Scene,
		glyphs: &mut dyn GlyphSource,
		width_px: u32,
		height_px: u32,
		scale: f32,
		clear: Rgba,
	) {
		let (w, h) = (width_px.clamp(1, self.sh.max_dim), height_px.clamp(1, self.sh.max_dim));
		let _span = tracing::trace_span!("render_offscreen", width = w, height = h).entered();
		let target = self.offscreen_target(&gpu.device, [w, h], Format::Bgra8);
		self.draw_into(
			gpu,
			scene,
			glyphs,
			Offscreen { target: &target, size: [w, h], then: None },
			scale,
			clear,
		);
	}

	/// Draws `scene` (device px at scale 1, over transparency) into the
	/// top-left `copy.size` of `copy.src`, then records `copy`, into a glyph
	/// atlas page, in the same submission ([`crate::GlyphScene`]); the
	/// scene's own glyph runs draw nothing.
	pub(crate) fn paint_glyph(&mut self, gpu: &Gpu, scene: &Scene, copy: &TextureCopy<'_>) {
		/// A glyph scene's glyph runs: none have ink.
		struct Inkless;
		impl GlyphSource for Inkless {
			fn rasterize(&mut self, _: crate::GlyphKey) -> Option<crate::GlyphImage> {
				None
			}
		}
		let out = Offscreen { target: copy.src, size: copy.size, then: Some(copy) };
		self.draw_into(gpu, scene, &mut Inkless, out, 1.0, Rgba::TRANSPARENT);
	}

	/// Draws and submits a window frame of `scene` into `out.target`, the
	/// final pass copying the root canvas ([`Self::render_offscreen`],
	/// [`Self::paint_glyph`]).
	fn draw_into(
		&mut self,
		gpu: &Gpu,
		scene: &Scene,
		glyphs: &mut dyn GlyphSource,
		out: Offscreen<'_>,
		scale: f32,
		clear: Rgba,
	) {
		let format = out.target.format();
		self.drop_drawn(gpu);
		// Offscreen renders mutate `self.root` without presenting to a window.
		self.present_damage_base = None;
		self.root.timings.acquire_ms = 0.0;
		let placement = Placement { size: out.size, origin: None, format, opaque: None };
		self.draw_frame(
			gpu,
			placement,
			scene,
			glyphs,
			scale,
			clear,
			Compose::Present,
			Encoding::Here,
		);
		if let Some(drawn) = self.drawn.take() {
			self.submit_frame(gpu, out.target, drawn, None, out.then);
			self.root.timings.present_ms = 0.0;
			self.end_window_frame();
		}
	}

	/// A renderable stand-in for the swapchain, with readback for tests.
	fn offscreen_target(
		&mut self,
		device: &gpu::Device,
		[w, h]: [u32; 2],
		format: Format,
	) -> gpu::Texture {
		self
			.offscreen
			.take_if(|t| t.size() != [w, h] || t.format() != format);
		self
			.offscreen
			.get_or_insert_with(|| {
				device.texture(&TextureDesc::new(
					"stencil offscreen frame",
					format,
					[w, h],
					Uses::TARGET | Uses::COPY_SRC,
				))
			})
			.clone()
	}

	/// The texels the last [`Self::render_offscreen`] frame left in its
	/// target, row by row in the target's format: what a window frame
	/// shows, for tests of its last pass.
	#[cfg(test)]
	pub(crate) fn offscreen_texels(&self, gpu: &Gpu) -> Vec<u8> {
		let Some(texture) = &self.offscreen else {
			return Vec::new();
		};
		let [w, h] = texture.size();
		gpu.device.read_texture(texture, [0, 0, w, h])
	}

	/// Plans a retained window frame for tests that inspect its passes.
	#[cfg(test)]
	pub(crate) fn plan_frame(
		&mut self,
		gpu: &Gpu,
		scene: &Scene,
		glyphs: &mut dyn GlyphSource,
		w: u32,
		h: u32,
		scale: f32,
		clear: Rgba,
	) -> (Rendered, FragViews) {
		self.plan_window(gpu, Frame {
			scene,
			glyphs,
			px: [w, h],
			scale,
			clear,
			window: false,
			compose: Compose::Present,
			encoding: Encoding::Here,
		})
	}

	/// Plans the root and fragment canvases and fills their window frame
	/// counters.
	fn plan_window(&mut self, gpu: &Gpu, frame: Frame<'_, '_>) -> (Rendered, FragViews) {
		let out = plan_into(&mut self.sh, &mut self.fragments, &mut self.root, gpu, frame);
		let t = &mut self.root.timings;
		t.side_renders = std::mem::take(&mut self.side_renders);
		t.side_created = std::mem::take(&mut self.side_created);
		out
	}

	/// Plans the window frame and records every pass not needing the drawable.
	fn draw_frame(
		&mut self,
		gpu: &Gpu,
		placement: Placement,
		scene: &Scene,
		glyphs: &mut dyn GlyphSource,
		scale: f32,
		clear: Rgba,
		compose: Compose,
		encoding: Encoding,
	) {
		let Placement { size: [w, h], origin, format, .. } = placement;
		let ms = ms_since;
		let start = web_time::Instant::now();
		let span = tracing::trace_span!("plan").entered();
		if let Some(timer) = &mut self.gpu_timer {
			timer.select();
		}
		#[cfg(native)]
		let ready_epoch = self.sh.pipes.ready_epoch();
		let (mut rendered, views) = self.plan_window(gpu, Frame {
			scene,
			glyphs,
			px: placement.size,
			scale,
			clear,
			window: placement.opaque.is_some(),
			compose,
			encoding,
		});
		if let Some(timer) = &self.gpu_timer {
			rendered.start_timing(timer, &gpu.device);
		}
		#[cfg(native)]
		{
			let skipped = self.root.bufs.skipped_pipelines || rendered.skipped_pipelines;
			self.pending_pipeline_epoch = skipped.then_some(ready_epoch);
		}
		let direct = self.root.frame.drawable.is_some();
		let blit_params = (!direct).then(|| {
			let mut blit = FParams::new(fmode::COPY);
			if let Some([left, top]) = origin {
				blit.mode = fmode::COPY_OFFSET;
				blit.v[0][..2].copy_from_slice(&[left as f32, top as f32]);
			}
			self.root.push_fparams(blit)
		});
		// The fragment canvases the final pass draws over the root canvas:
		// where the texels of each land in the drawable and what shows of them.
		let pieces = rendered.pieces.take().map(|pieces| {
			let [left, top] = origin.map_or([0; 2], |o| o.map(|v| v as i32));
			let raster = sane_scale(scale);
			let mut placed = Vec::with_capacity(pieces.len());
			for piece in pieces {
				// One without a target shows nothing.
				let Some(published) = views.shared(piece.id) else {
					continue;
				};
				if published.scale != raster {
					tracing::error!(id = ?piece.id, "a piece is not at the frame's scale");
					continue;
				}
				let x = piece.at[0] + published.at[0] as i32;
				let y = piece.at[1] + published.at[1] as i32;
				let x0 = piece.clip[0].max(x).max(0);
				let y0 = piece.clip[1].max(y).max(0);
				let x1 = piece.clip[2].min(x + published.px[0] as i32).min(w as i32);
				let y1 = piece.clip[3].min(y + published.px[1] as i32).min(h as i32);
				if x1 <= x0 || y1 <= y0 {
					continue;
				}
				let origin = [left + x, top + y];
				let mut copy = FParams::new(fmode::COPY_OFFSET);
				copy.v[0][..2].copy_from_slice(&origin.map(|v| v as f32));
				placed.push(Placed {
					id: piece.id,
					published: Arc::clone(published),
					origin,
					params: self.root.push_fparams(copy),
					scissor: [left + x0, top + y0, x1 - x0, y1 - y0].map(|v| v as u32),
				});
			}
			placed
		});
		let composed = pieces.as_ref().map(|placed| {
			placed.iter().fold(0, |key, p| {
				let place = [p.origin[0], p.origin[1]].map(|v| u64::from(v as u32));
				let shows = p.scissor.map(u64::from);
				let key = mix(mix(key, p.id.get()), p.published.generation);
				let key = mix(key, (place[0] << 32) | place[1]);
				mix(mix(key, (shows[0] << 32) | shows[1]), (shows[2] << 32) | shows[3])
			})
		});
		let version =
			self.frame_version + u64::from(!self.root.encodes_nothing() || composed != self.composed);
		let color = |c: Rgba| c.premultiply();
		// Only under pieces: a pass that draws nothing takes no timestamp on
		// Apple GPUs.
		let blank = pieces.as_ref().is_some_and(|p| !p.is_empty()) && self.root.blank();
		let background = if direct || blank {
			// As the canvas clears its frame.
			color(clear.clamp())
		} else if origin.is_some() {
			color(clear)
		} else {
			PremulRgba([0.0, 0.0, 0.0, 1.0])
		};
		// A frame the screen shows already presents nothing: its root canvas
		// records nothing either (the version stood), so it needs no upload.
		let screen = Screen { version, placement, background };
		let shown = placement.opaque.is_some() && self.screen == Some(screen);
		// After the fragment canvases rendered on this thread: in their
		// recorder while it is open, else in one of its own, submitted right
		// after theirs.
		let mut commands = rendered.take_commands(&gpu.device);
		if rendered.upload_failed || (!shown && !self.root.upload(&self.sh)) {
			self.present_damage_base = None;
			crate::sense::discard(&mut rendered.senses);
			self.root.abandon_plan(self.sh.frame);
			rendered.lead = None;
			rendered.submit(&gpu.device, commands, None);
			self.end_window_frame();
			return;
		}
		self.frame_version = version;
		self.composed = composed;
		drop(span);
		// The fragment canvases' share is `fragments_ms` (`plan_into`).
		let t = &mut self.root.timings;
		t.plan_ms = (ms(start) - t.fragments_ms).max(0.0);
		let start = web_time::Instant::now();
		let span = tracing::trace_span!("encode").entered();
		let own = if shown {
			Recorded::default()
		} else {
			let samples = if direct { self.samples() } else { 1 };
			let pipes = &mut shared_mut(&mut self.sh).pipes;
			if direct {
				pipes.prepare_drawable(&gpu.device, format, samples);
			} else {
				pipes.blit(&gpu.device, format);
			}
			if pieces.is_some() {
				pipes.blit_over(&gpu.device, format, samples);
			}
			let env = Env { sh: &self.sh, frags: &views };
			let own = self.root.encode(env, &mut commands);
			rendered.senses.extend(self.root.take_senses());
			own
		};
		// Trustworthy presentation damage: only when the final pass copies the
		// retained root canvas alone (no direct-to-drawable pass and no hoisted
		// pieces that can change outside root damage) and the root canvas's own
		// redraw rects are known (not a full redraw). Translate into drawable
		// coordinates when `origin` places the content inside a larger surface.
		let present_damage = (!direct && pieces.is_none())
			.then(|| {
				let [left, top] = origin.unwrap_or([0, 0]);
				self.root.damage.redraw.as_ref().map(|rects| {
					rects
						.iter()
						.map(|&[x, y, rw, rh]| [left + x, top + y, rw, rh])
						.collect()
				})
			})
			.flatten();
		let passes = rendered.passes + own.passes;
		let filter_passes = rendered.filter_passes + own.filter_passes;
		let backdrop_passes = rendered.backdrop_passes + own.backdrop_passes;
		let draws = rendered.draws + own.draws;
		self.drawn = Some(Drawn {
			senses: std::mem::take(&mut rendered.senses),
			work: Some(Work { rendered, commands }),
			version: self.frame_version,
			placement,
			background,
			root: match blit_params {
				Some(params) => Root::Blit((!blank).then_some(params)),
				None => Root::Direct(views),
			},
			pieces,
			epoch: self.fragments.epoch(),
			shown,
			present_damage,
		});
		self.root.timings.passes = passes;
		self.root.timings.filter_passes = filter_passes;
		self.root.timings.backdrop_passes = backdrop_passes;
		self.root.timings.draws = draws;
		self.root.timings.unchanged = false;
		drop(span);
		self.root.timings.encode_ms = ms(start);
	}

	/// Records the frame's final pass into `target` (then `then`, a copy out
	/// of it) and submits any pending work with it, ending the frame's GPU
	/// timing, then presents `present`, the drawable `target` is of, with
	/// that submission.
	fn submit_frame(
		&mut self,
		gpu: &Gpu,
		target: &gpu::Texture,
		drawn: Drawn,
		present: Option<gpu::Drawable>,
		then: Option<&TextureCopy<'_>>,
	) {
		let start = web_time::Instant::now();
		let span = tracing::trace_span!("encode_present").entered();
		let (mut commands, rendered) = self.record_present(gpu, target, drawn, Encoding::Here);
		if let Some(copy) = then {
			commands.copy(copy);
		}
		drop(span);
		self.root.timings.encode_ms += ms_since(start);
		let start = web_time::Instant::now();
		let span = tracing::trace_span!("present").entered();
		// The frame's remaining passes go out in one submission, which also
		// presents the drawable.
		rendered.submit(&gpu.device, commands, present);
		drop(span);
		self.root.timings.present_ms = ms_since(start);
		// A frame went out whole from this thread: no setup's error scopes
		// cover the ones that follow.
		self.fragments.end_setup();
		if let Some(timer) = &mut self.gpu_timer {
			timer.submitted();
		}
	}

	/// [`Self::submit_frame`] on the courier thread
	/// ([`Fragments::show_ahead`]). This thread records the final pass; the
	/// courier encodes deferred passes, submits the frame and presents
	/// `drawable`. The frame ends at [`Self::finish_shown`]; `surface`
	/// waits for it too. [`FrameTimings::present_ms`](crate::FrameTimings) is
	/// the handing over and what this thread waited for the frame before.
	#[cfg(native)]
	fn show_frame(&mut self, gpu: &Gpu, surface: &Surface, drawable: gpu::Drawable, drawn: Drawn) {
		let start = web_time::Instant::now();
		let span = tracing::trace_span!("encode_present").entered();
		// The frames that finished since the last one.
		if let Some(timer) = &mut self.gpu_timer {
			timer.collect();
		}
		let target = drawable.texture().clone();
		let encoding = self.frame_encoding(gpu, surface);
		let (commands, rendered) = self.record_present(gpu, &target, drawn, encoding);
		drop(span);
		self.root.timings.encode_ms += ms_since(start);
		let start = web_time::Instant::now();
		let shown = self
			.fragments
			.show_ahead(&gpu.device, rendered, commands, drawable);
		self.root.timings.present_ms = ms_since(start) + std::mem::take(&mut self.waited_ms);
		if let Some(shown) = shown {
			surface.showing(shown);
			// What [`Self::frame_timings`] reports of it; it ends later.
			self.timings = self.root.timings;
			self.ending = true;
		} else {
			// The courier could not start: it went out here.
			if let Some(timer) = &mut self.gpu_timer {
				timer.submitted();
			}
			self.end_window_frame();
		}
	}

	/// Appends the final pass into `target` and the end of the frame's GPU
	/// timing to the frame's recorder, returned with the fragment canvases'
	/// still to submit, or starts one if its passes already went to the GPU.
	fn record_present(
		&mut self,
		gpu: &Gpu,
		target: &gpu::Texture,
		drawn: Drawn,
		encoding: Encoding,
	) -> (gpu::Commands, Rendered) {
		let (mut commands, mut rendered) = match drawn.work {
			Some(Work { rendered, commands }) => (commands, rendered),
			None => (encoding.commands(&gpu.device), Rendered::default()),
		};
		rendered.senses = drawn.senses;
		let Placement { size: [w, h], origin, format, .. } = drawn.placement;
		let samples = match drawn.root {
			Root::Direct(_) => self.samples(),
			Root::Blit(_) => 1,
		};
		if samples > 1 {
			self.multisample(gpu, target, samples);
		}
		let msaa = self
			.multisampled
			.as_ref()
			.filter(|_| samples > 1)
			.map(|m| &m.texture);
		let stamp = self.gpu_timer.as_ref().and_then(|t| t.last_pass());
		let mut pass = commands.pass(&PassDesc {
			resolve: msaa.map(|_| target),
			// Under MSAA only the resolved drawable is kept.
			store: if msaa.is_some() {
				Store::Discard
			} else {
				Store::Store
			},
			stamp,
			..PassDesc::new("stencil present", msaa.unwrap_or(target), Load::Clear(drawn.background))
		});
		let mut own = 0;
		let filter_bind = self.root.filter_bind();
		match &drawn.root {
			Root::Direct(frags) => {
				let env = Env { sh: &self.sh, frags };
				let raster = self.sh.pipes.drawable(format, samples);
				own = self.root.draw_final(env, &mut pass, raster);
			},
			Root::Blit(params) => {
				if let Some([left, top]) = origin {
					pass.viewport(Rect::new(left as f32, top as f32, w as f32, h as f32));
					pass.scissor([left, top, w, h]);
				}
				// A root canvas that drew was uploaded and has a blit pipeline.
				if let (Some(params), Some(bind), Some(blit)) =
					(params, filter_bind, self.sh.pipes.blit.get(&format))
				{
					let root = self
						.root
						.frame
						.frame_target
						.as_ref()
						.unwrap_or(&self.sh.dummy);
					pass.pipeline(blit);
					pass.bind(0, bind, &[*params]);
					pass.bind(1, &root.bind, &[]);
					pass.bind(2, &self.sh.dummy.bind, &[]);
					pass.draw(0..3, 0..1);
				}
			},
		}
		// The fragment canvases the root canvas left out, over it in paint
		// order: texel for texel where the root canvas would have composited
		// them.
		if let (Some(pieces), Some(bind), Some(over)) =
			(&drawn.pieces, filter_bind, self.sh.pipes.blit_over.get(&(format, samples)))
		{
			pass.pipeline(over);
			pass.bind(2, &self.sh.dummy.bind, &[]);
			for piece in pieces {
				pass.scissor(piece.scissor);
				pass.bind(0, bind, &[piece.params]);
				pass.bind(1, &piece.published.bind, &[]);
				pass.draw(0..3, 0..1);
			}
		}
		drop(pass);
		let t = &mut self.root.timings;
		t.draws += own;
		t.full_redraw |= matches!(drawn.root, Root::Direct(_));
		t.passes += 1;
		(commands, rendered)
	}

	/// Keeps [`Self::multisampled`] a `samples`-sample stand-in of
	/// `drawable`, made anew when its size or format changed.
	fn multisample(&mut self, gpu: &Gpu, drawable: &gpu::Texture, samples: u32) {
		let (size, format) = (drawable.size(), drawable.format());
		let current = self.multisampled.as_ref();
		if current.is_some_and(|m| m.size == size && m.format == format && m.samples == samples) {
			return;
		}
		// Cleared, drawn and resolved within one pass: tile-based GPUs need
		// no memory for it.
		let texture = gpu.device.texture(&TextureDesc {
			samples,
			..TextureDesc::new("stencil msaa drawable", format, size, Uses::TARGET | Uses::TRANSIENT)
		});
		let bytes = if gpu.device.caps().transient_free {
			0
		} else {
			texture.bytes()
		};
		self.multisampled = Some(Multisampled { texture, size, format, samples, bytes });
	}

	/// Ends a window frame: returns the targets of every canvas it planned
	/// to their pools, keeps the canvases of fragments it did not draw within
	/// their budget ([`Fragments::end_frame`]) and drops scratch canvases
	/// long unused. Targets leaving a canvas go to the renderer-wide
	/// recycler.
	fn end_window_frame(&mut self) {
		self.timings = self.root.timings;
		self.end_canvases();
	}

	/// [`Self::end_window_frame`] but for the timings it reports: for a
	/// frame that ended being shown after they were ([`Self::finish_shown`]).
	fn end_canvases(&mut self) {
		let frame = self.sh.frame;
		let recycler = &self.sh.recycler;
		recycler.age(frame);
		self.root.end_frame(&self.sh, frame);
		self.fragments.end_frame(&self.sh, frame, true);
		self.scratch.retain_mut(|s| {
			let keep = frame.saturating_sub(s.used) < SCRATCH_FRAMES;
			if !keep {
				s.canvas.recycle_into(recycler);
			}
			keep
		});
	}

	/// Index of the scratch canvas of `px` device px, made (dropping the
	/// least recently used beyond [`SCRATCH`]) when there is none.
	fn scratch_for(&mut self, device: &gpu::Device, px: [u32; 2]) -> usize {
		let frame = self.sh.frame;
		let i = if let Some(i) = self.scratch.iter().position(|s| s.px == px) {
			i
		} else {
			if self.scratch.len() >= SCRATCH
				&& let Some(oldest) = self
					.scratch
					.iter()
					.enumerate()
					.min_by_key(|(_, s)| s.used)
					.map(|(i, _)| i)
			{
				let mut old = self.scratch.swap_remove(oldest);
				old.canvas.recycle_into(&self.sh.recycler);
			}
			tracing::debug!(width = px[0], height = px[1], "scratch canvas created");
			self
				.scratch
				.push(Scratch { px, used: frame, canvas: Canvas::new(device) });
			self.scratch.len() - 1
		};
		self.scratch[i].used = frame;
		i
	}

	/// Starts a side render of `scene` (`px` device px at `scale`) and plans
	/// it ([`plan_into`]) into the scratch canvas of its size; records that
	/// canvas's passes after the fragment canvases' in their open recorder
	/// (else a new one). If uploads fail, submits any completed fragment
	/// work but leaves the scratch canvas undrawn.
	fn side_render(
		&mut self,
		gpu: &Gpu,
		scene: &Scene,
		glyphs: &mut dyn GlyphSource,
		px: [u32; 2],
		scale: f32,
		clear: Rgba,
	) -> Option<(gpu::Commands, usize, Rendered)> {
		// Writes and side renders follow the drawn frame's passes, as they would
		// once submitted.
		self.settle(gpu);
		let i = self.scratch_for(&gpu.device, px);
		let (mut rendered, views) =
			plan_into(&mut self.sh, &mut self.fragments, &mut self.scratch[i].canvas, gpu, Frame {
				scene,
				glyphs,
				px,
				scale,
				clear,
				window: false,
				compose: Compose::Canvas,
				encoding: Encoding::Here,
			});
		let mut commands = rendered.take_commands(&gpu.device);
		let canvas = &mut self.scratch[i].canvas;
		if rendered.upload_failed || !canvas.upload(&self.sh) {
			canvas.abandon_plan(self.sh.frame);
			self.submit_side_render(gpu, commands, i, rendered);
			return None;
		}
		let env = Env { sh: &self.sh, frags: &views };
		let own = canvas.encode(env, &mut commands);
		rendered.senses.extend(canvas.take_senses());
		canvas.timings.passes = rendered.passes + own.passes;
		canvas.timings.filter_passes = rendered.filter_passes + own.filter_passes;
		canvas.timings.backdrop_passes = rendered.backdrop_passes + own.backdrop_passes;
		canvas.timings.draws = rendered.draws + own.draws;
		Some((commands, i, rendered))
	}

	/// Submits a side render's `commands` after the fragment canvases' and
	/// ends its frame for the scratch canvas `i` and the fragments it
	/// planned.
	fn submit_side_render(
		&mut self,
		gpu: &Gpu,
		commands: gpu::Commands,
		i: usize,
		rendered: Rendered,
	) {
		rendered.submit(&gpu.device, commands, None);
		self.count_side_render(i);
		self.end_side_render(Some(i));
	}

	/// [`Self::submit_side_render`] for a side render whose pixels stay on
	/// the GPU for this renderer to draw ([`Self::render_to_texture`]).
	/// Where window frames are shown ahead (Linux Vulkan, Windows), a
	/// window's renderer hands the submission to its courier thread, as it
	/// does those frames: the `vkQueueSubmit` of a capture's fresh scratch
	/// targets has sat in the driver for seconds (Mesa on Intel, short of
	/// memory).
	/// The canvases end their frame once it landed ([`Self::finish_shown`]),
	/// and everything this renderer submits after follows it, so whatever
	/// draws the image runs after it is rendered.
	fn hand_off_side_render(
		&mut self,
		gpu: &Gpu,
		commands: gpu::Commands,
		i: usize,
		rendered: Rendered,
	) {
		#[cfg(any(windows, target_os = "linux"))]
		if !cfg!(target_os = "linux") || gpu.api() == gpu::Api::Vulkan {
			self.fragments.submit_ahead(&gpu.device, rendered, commands);
			self.count_side_render(i);
			if self.fragments.handed_off() {
				self.held = Some(Held::Side(self.scratch[i].px));
			} else {
				// Submitted here: a window setting up, or no courier thread.
				self.end_side_render(Some(i));
			}
			return;
		}
		self.submit_side_render(gpu, commands, i, rendered);
	}

	/// Counts a side render into the scratch canvas `i` in the timings.
	fn count_side_render(&mut self, i: usize) {
		let scratch = &mut self.scratch[i];
		scratch.used = self.sh.frame;
		let t = scratch.canvas.timings;
		self.timings = t;
		self.side_renders += 1;
		self.side_created += t.created;
	}

	/// Ends a submitted side render's frame for the scratch canvas `i`
	/// (`None`: let go of since, [`Self::release_side_canvases`]) and the
	/// fragment canvases it planned.
	fn end_side_render(&mut self, i: Option<usize>) {
		let frame = self.sh.frame;
		self.sh.recycler.age(frame);
		if let Some(i) = i {
			self.scratch[i].canvas.end_frame(&self.sh, frame);
		}
		self.fragments.end_frame(&self.sh, frame, false);
	}

	/// Ends the frame of the passes handed to the courier with no present
	/// ([`Held`]), once they landed.
	#[cfg(any(windows, target_os = "linux"))]
	fn end_held(&mut self) {
		match self.held.take() {
			None => {},
			Some(Held::Window) => self.end_canvases(),
			Some(Held::Side(px)) => {
				let i = self.scratch.iter().position(|s| s.px == px);
				self.end_side_render(i);
			},
		}
	}

	/// Renders `scene` like [`Self::render_to_image`] but keeps the pixels on
	/// the GPU: a new uploaded image (premultiplied, `width_px x height_px`)
	/// for [`Scene::image`], freed with [`Self::remove_image`]. Screen
	/// transitions capture the frame they play over with it. Like every side
	/// render it draws a scratch canvas of its size, never the window's.
	/// A failed upload returns a missing image rather than stale pixels.
	///
	/// On Linux (Vulkan) and Windows a window's renderer leaves the
	/// submission to its courier thread ([`Self::submitting`]) rather than
	/// wait in the driver for it; a submission that fails there raises its
	/// device fault later, which resets the renderer as after a failed
	/// window frame.
	#[expect(clippy::too_many_arguments, reason = "one frame's full inputs")]
	pub fn render_to_texture(
		&mut self,
		gpu: &Gpu,
		scene: &Scene,
		glyphs: &mut dyn GlyphSource,
		width_px: u32,
		height_px: u32,
		scale: f32,
		clear: Rgba,
	) -> ImageId {
		let size = [width_px, height_px].map(|side| side.clamp(1, self.sh.max_dim));
		self
			.capture(gpu, scene, glyphs, size, scale, clear, true)
			.map_or(ImageId(0), |image| shared_mut(&mut self.sh).insert_image(image.entry))
	}

	/// Renders `scene` into a transferable, premultiplied GPU image of exactly
	/// `size` device pixels. Returns `None` for an unsupported size, a failed
	/// capture, or a device other than the one this renderer was built on.
	///
	/// Submission does not wait. Before passing the image to a renderer on
	/// another queue, finish the submitted work on the worker (asynchronously
	/// on the web). On GPU failure discard the image and reset the producing
	/// renderer's caches, as after a failed window frame.
	pub fn prepare_image(
		&mut self,
		gpu: &Gpu,
		scene: &Scene,
		glyphs: &mut dyn GlyphSource,
		size: [u32; 2],
		scale: f32,
		clear: Rgba,
	) -> Option<PreparedImage> {
		self.capture(gpu, scene, glyphs, size, scale, clear, false)
	}

	/// [`Self::prepare_image`]; with `ahead`, for this renderer alone to draw
	/// ([`Self::render_to_texture`]): its submission may go to the courier
	/// ([`Self::hand_off_side_render`]), which another renderer or queue
	/// would not wait for.
	fn capture(
		&mut self,
		gpu: &Gpu,
		scene: &Scene,
		glyphs: &mut dyn GlyphSource,
		size: [u32; 2],
		scale: f32,
		clear: Rgba,
		ahead: bool,
	) -> Option<PreparedImage> {
		if !self.root.device.same_device(&gpu.device)
			|| !size
				.into_iter()
				.all(|side| (1..=self.sh.max_dim).contains(&side))
			|| gpu.lost()
		{
			return None;
		}
		let [w, h] = size;
		let _span = tracing::trace_span!("render_to_texture", width = w, height = h).entered();
		let faults = gpu.device.faults();
		let mark = faults.mark();
		let (mut commands, i, rendered) = self.side_render(gpu, scene, glyphs, size, scale, clear)?;
		let entry = self.scratch[i]
			.canvas
			.frame_texture()
			.filter(|frame| !frame.is_void())
			.and_then(|frame| {
				let texture = gpu.device.texture(&TextureDesc::new(
					"stencil captured frame",
					TARGET_FORMAT,
					size,
					Uses::SAMPLED | Uses::COPY_DST,
				));
				let bind = self.sh.pipes.texture_bind(&gpu.device, &texture);
				if bind.is_void() {
					return None;
				}
				commands.copy(&TextureCopy {
					src: frame,
					src_at: [0, 0],
					dst: &texture,
					dst_at: [0, 0],
					size,
					layers: 1,
					dst_layer: 0,
				});
				Some(ImageEntry::rendered(texture, bind))
			});
		if ahead {
			self.hand_off_side_render(gpu, commands, i, rendered);
		} else {
			self.submit_side_render(gpu, commands, i, rendered);
		}
		let entry = entry?;
		(faults.mark() == mark && !gpu.lost()).then(|| PreparedImage {
			device: Arc::clone(faults),
			mark,
			entry,
		})
	}

	/// Registers a completed [`PreparedImage`] in this renderer and returns
	/// its lifetime lease. Does not submit, wait for, copy, or bind GPU work.
	/// Images of another logical device, or captures whose device reported a
	/// fault before adoption, are rejected rather than showing stale pixels.
	pub fn adopt_image(&mut self, gpu: &Gpu, image: PreparedImage) -> Option<ImageLease> {
		if !self.root.device.same_device(&gpu.device)
			|| !Arc::ptr_eq(&image.device, gpu.device.faults())
			|| image.device.mark() != image.mark
			|| gpu.lost()
		{
			return None;
		}
		let sh = shared_mut(&mut self.sh);
		let id = sh.insert_image(image.entry);
		Some(sh.retire_image_on_drop(id))
	}

	/// Renders `scene` into a `width_px x height_px` offscreen image and reads
	/// it back (straight alpha). Native only: the readback blocks on the GPU,
	/// which the browser cannot do. Like every side render it draws a scratch
	/// canvas of its size, never the window's.
	#[cfg(native)]
	pub fn render_to_image(
		&mut self,
		gpu: &Gpu,
		scene: &Scene,
		glyphs: &mut dyn GlyphSource,
		width_px: u32,
		height_px: u32,
		scale: f32,
		clear: Rgba,
	) -> crate::Image {
		let w = width_px.clamp(1, self.sh.max_dim);
		let h = height_px.clamp(1, self.sh.max_dim);
		let pixels = match self.read_scene_rgba(gpu, scene, glyphs, [w, h], scale, clear) {
			Some(texels) => {
				let mut pixels = Rgba8::vec_from_bytes(texels);
				for pixel in &mut pixels {
					*pixel = PremulRgba8(pixel.0).unpremultiply();
				}
				pixels
			},
			None => vec![Rgba8::TRANSPARENT; (w * h) as usize],
		};
		crate::Image { width: w, height: h, pixels }
	}

	/// Hands the offscreen canvases side renders keep for reuse to the
	/// recycler, which keeps only a few small ones: after one-off exports
	/// (`stencil_ui::picture`) whose sizes no later frame reuses, so their
	/// targets do not stay allocated while the window idles.
	pub fn release_side_canvases(&mut self) {
		let recycler = &self.sh.recycler;
		for mut scratch in self.scratch.drain(..) {
			scratch.canvas.recycle_into(recycler);
		}
	}

	/// Reads a side render's exact premultiplied RGBA pixels, in row order.
	/// Returns `None` if the size is unsupported or the GPU could not render
	/// or read the frame. Unlike [`Self::render_to_image`], never clamps the
	/// dimensions or substitutes transparent pixels for a failed frame.
	#[cfg(native)]
	pub fn render_to_premul_rgba(
		&mut self,
		gpu: &Gpu,
		scene: &Scene,
		glyphs: &mut dyn GlyphSource,
		size: [u32; 2],
		scale: f32,
		clear: Rgba,
	) -> Option<Vec<PremulRgba8>> {
		if !size
			.into_iter()
			.all(|side| (1..=self.sh.max_dim).contains(&side))
			|| gpu.lost()
		{
			return None;
		}
		let mark = gpu.device.faults().mark();
		let failures = gpu.failures();
		let texels = self.read_scene_rgba(gpu, scene, glyphs, size, scale, clear)?;
		(gpu.device.faults().mark() == mark && gpu.failures() == failures && !gpu.lost())
			.then(|| PremulRgba8::vec_from_bytes(texels))
	}

	#[cfg(native)]
	fn read_scene_rgba(
		&mut self,
		gpu: &Gpu,
		scene: &Scene,
		glyphs: &mut dyn GlyphSource,
		[w, h]: [u32; 2],
		scale: f32,
		clear: Rgba,
	) -> Option<Vec<u8>> {
		let _span = tracing::trace_span!("render_to_image", width = w, height = h).entered();
		let (commands, i, rendered) = self.side_render(gpu, scene, glyphs, [w, h], scale, clear)?;
		self.submit_side_render(gpu, commands, i, rendered);
		let frame = self.scratch[i].canvas.frame_texture()?;
		let _span = tracing::trace_span!("readback").entered();
		gpu.device.try_read_texture(frame, [0, 0, w, h])
	}
}

#[cfg(all(test, windows))]
mod benchmark;

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{Fragment, GlyphImage, GlyphKey, Paint, Radii, Rect};

	struct NoGlyphs;

	impl GlyphSource for NoGlyphs {
		fn rasterize(&mut self, _: GlyphKey) -> Option<GlyphImage> {
			None
		}
	}

	#[cfg(native)]
	#[test]
	fn every_renderer_pipeline_builds_on_the_active_backend() {
		let gpu = crate::test_gpu::device().expect("GPU device");
		#[cfg(windows)]
		if gpu.info.cpu {
			// Printed by nextest in the Windows gate, even when the test succeeds.
			println!("D3D11 software adapter (WARP): {}", gpu.info.name);
		}

		let paint = crate::register_paint(PaintDesc {
			label:  "pipeline test paint",
			wgsl:   "fn paint_main(pr: Prim, p: vec2f, fp: vec2f) -> vec4f { return vec4f(1.0); }"
				.into(),
			encode: None,
		});
		let filter = crate::register_filter(FilterDesc {
			label:   "pipeline test filter",
			wgsl:    "fn filter_main(q: vec2i, p: vec4f) -> vec4f { return p; }".into(),
			margin:  |_| 0.0,
			passes:  1,
			spatial: None,
		});
		let spatial = crate::register_filter(FilterDesc {
			label:   "pipeline test spatial filter",
			wgsl:    "fn filter_main(q: vec2i, p: vec4f) -> vec4f { return p; }".into(),
			margin:  |_| 0.0,
			passes:  1,
			spatial: Some(crate::Spatial::default()),
		});
		let scope = gpu.error_scope();
		gpu.warm();
		gpu.warm_background();
		let device = &gpu.device;
		let mut pipes = gpu.pipelines();
		for (label, pipe) in [
			("glass", pipes.glass(device)),
			("filter graph", pipes.graph_filter(device)),
			("turbulence", &pipes.turbulence(device).pipeline),
			("custom filter", pipes.filter(device, Some(filter))),
			("spatial filter", pipes.filter(device, Some(spatial))),
		] {
			assert!(!pipe.is_void(), "{label} pipeline refused on {}", gpu.info);
		}
		for format in [Format::Rgba8, Format::Bgra8] {
			assert!(!pipes.copy(device, format, false, 1).is_void(), "{format:?} blit");
			for samples in Caps::sample_counts(device.caps().samples) {
				pipes.prepare_drawable(device, format, samples);
				assert!(
					!pipes.copy(device, format, true, samples).is_void(),
					"{format:?} {samples}× blended blit"
				);
				let raster = pipes.drawable(format, samples);
				assert!(
					raster.paints[paint.slot()]
						.as_ref()
						.is_some_and(|p| !p.is_void()),
					"{format:?} {samples}× custom paint"
				);
				if let Some(compact) = &raster.compact {
					assert!(
						compact.paints[paint.slot()]
							.as_ref()
							.is_some_and(|p| !p.is_void()),
						"{format:?} {samples}× compact custom paint"
					);
				}
			}
		}
		scope.end().expect("built-in raster pipelines");
	}

	#[cfg(native)]
	#[test]
	fn a_timed_frame_submits_its_start_pass_before_closed_fragment_recorders() {
		use stencil_math::Size;
		let gpu = Gpu::new().unwrap();
		let mut renderer = Renderer::new(&gpu);
		if !renderer.set_gpu_timing(&gpu, true) {
			return;
		}
		let size = Size::new(40.0, 30.0);
		let at = |i: usize| {
			Rect::from_origin_size(
				Vec2::new(4.0 + 46.0 * (i % 2) as f32, 4.0 + 34.0 * (i / 2) as f32),
				size,
			)
		};
		let mut root = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		for i in 0..4 {
			let mut content = Scene::new(stencil_color::Rgba8::TRANSPARENT);
			for n in 0..1024 {
				let color = if i == 0 {
					Rgba::TRANSPARENT
				} else {
					Rgba::new((n % 40) as f32 / 40.0, ((n / 40) % 30) as f32 / 30.0, 0.5, 0.8)
				};
				let (x, y) = ((n % 40) as f32, ((n / 40) % 30) as f32);
				content.fill(
					Rect::from_origin_size(Vec2::new(x, y), Size::new(1.0, 1.0)),
					Radii::ZERO,
					&Paint::Solid(color),
				);
			}
			let frag = Arc::new(Fragment {
				id: FragmentId::next(),
				version: 1,
				size,
				origin: Vec2::ZERO,
				scene: content,
			});
			root.fragment(at(i), &frag);
		}
		renderer.draw_frame(
			&gpu,
			Placement { size: [96, 72], origin: None, format: Format::Rgba8, opaque: None },
			&root,
			&mut NoGlyphs,
			1.0,
			Rgba::BLACK,
			Compose::Present,
			Encoding::Here,
		);
		let mut drawn = renderer.drawn.take().expect("the frame was drawn");
		let Work { rendered, .. } = drawn.work.as_mut().expect("the frame kept its work");
		// Close the drawing lap at the first worker recorder. A missing or
		// later start loses the lap, so no frame time can be collected.
		let first = rendered
			.closed
			.first_mut()
			.expect("offloaded fragment passes");
		renderer.gpu_timer.as_mut().unwrap().split(first);
		let target = renderer.offscreen_target(&gpu.device, [96, 72], Format::Rgba8);
		renderer.submit_frame(&gpu, &target, drawn, None, None);
		renderer.end_window_frame();
		gpu.device.wait();
		renderer.poll_gpu_timing();
		assert_eq!(renderer.take_gpu_times().len(), 1);
	}

	#[test]
	fn a_broken_filter_preserves_its_layer_and_other_effects() {
		let broken = crate::register_filter(FilterDesc {
			label:   "uncompilable effect",
			wgsl:    "fn filter_main( broken".into(),
			margin:  |_| 0.0,
			passes:  1,
			spatial: None,
		});
		let gpu = crate::test_gpu::device().expect("GPU device");
		let scope = gpu.error_scope();
		let mut renderer = Renderer::new(&gpu);
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		let rect = Rect::new(0.0, 0.0, 8.0, 8.0);
		let mut layer = crate::Layer::new(rect);
		layer.filters = vec![
			crate::Filter::Custom {
				kind:   broken,
				params: Vec::new().into(),
				aux:    None,
				shape:  None,
			},
			crate::Filter::ColorMatrix([
				[0.0, 0.0, 0.0, 0.0, 0.0],
				[1.0, 0.0, 0.0, 0.0, 0.0],
				[0.0, 0.0, 0.0, 0.0, 0.0],
				[0.0, 0.0, 0.0, 1.0, 0.0],
			]),
		];
		scene.push_layer(layer);
		scene.fill(rect, Radii::ZERO, &Paint::Solid(Rgba::new(1.0, 0.0, 0.0, 1.0)));
		scene.pop_layer();
		let pixels = renderer
			.render_to_premul_rgba(&gpu, &scene, &mut NoGlyphs, [8, 8], 1.0, Rgba::TRANSPARENT)
			.expect("RGBA readback");
		assert_eq!(pixels[4 * 8 + 4].0, [0, 255, 0, 255]);
		scope
			.end()
			.expect("a disabled effect must not refuse window setup");
	}

	#[cfg(windows)]
	#[test]
	fn d3d11_frames_reuse_the_workers_pipelines_at_every_sample_count() {
		let gpu = crate::test_gpu::device().expect("GPU device");
		if gpu.api() != gpu::Api::Direct3D11 {
			return;
		}
		let kind = crate::register_paint(PaintDesc {
			label:  "warm white",
			wgsl:   "fn paint_main(pr: Prim, p: vec2f, fp: vec2f) -> vec4f { return vec4f(1.0); }"
				.into(),
			encode: None,
		});
		let filter = crate::register_filter(FilterDesc {
			label:   "warm filter",
			wgsl:    "fn filter_main(q: vec2i, p: vec4f) -> vec4f { return p; }".into(),
			margin:  |_| 0.0,
			passes:  1,
			spatial: None,
		});
		gpu.warm();
		gpu.warm_background();
		let first_frame = gpu::PIPELINE_SERIAL.load(std::sync::atomic::Ordering::Relaxed);
		let warmed = |p: &gpu::Pipeline| {
			assert!(!p.is_void());
			assert!(p.serial < first_frame, "a frame built its own pipeline");
		};
		let mut renderer = Renderer::new(&gpu);
		let device = &gpu.device;
		let pipes = &renderer.sh.pipes;
		warmed(pipes.graph_filter(device));
		warmed(pipes.glass(device));
		warmed(pipes.filter(device, Some(filter)));
		warmed(&pipes.turbulence(device).pipeline);
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		let paint = Paint::Custom { kind, data: [1.0; 4].into(), tile: None, offset: Vec2::ZERO };
		scene.fill(Rect::new(0.0, 0.0, 8.0, 8.0), Radii::ZERO, &paint);
		for msaa in [1, 2, 4, 8, 1] {
			renderer.set_options(&gpu, &RenderOptions { msaa, ..RenderOptions::default() });
			let samples = renderer.samples();
			let pipes = &mut shared_mut(&mut renderer.sh).pipes;
			for format in [Format::Rgba8, Format::Bgra8] {
				pipes.prepare_drawable(device, format, samples);
				let raster = pipes.drawable(format, samples);
				warmed(&raster.prim);
				warmed(raster.paints[kind.slot()].as_ref().expect("paint warmed"));
				warmed(&pipes.copy(device, format, false, 1));
				warmed(&pipes.copy(device, format, true, samples));
			}
			let pixels = renderer
				.render_to_premul_rgba(&gpu, &scene, &mut NoGlyphs, [8, 8], 1.0, Rgba::TRANSPARENT)
				.unwrap();
			assert_eq!(pixels[4 * 8 + 4].0, [255; 4]);
		}
	}

	#[cfg(windows)]
	#[test]
	fn d3d11_warm_finishes_while_every_interactive_thread_is_blocked() {
		use std::time::Duration;

		let gpu = crate::test_gpu::device().expect("GPU device");
		if gpu.api() != gpu::Api::Direct3D11 {
			return;
		}
		let pool = stencil_thread::pool(stencil_thread::Qos::Interactive);
		let threads = pool.current_num_threads();
		let (started, starts) = flume::bounded(threads);
		let (release, held) = flume::bounded::<()>(0);
		for _ in 0..threads {
			let (started, held) = (started.clone(), held.clone());
			pool.spawn(move || {
				let _ = started.send(());
				let _ = held.recv();
			});
		}
		for _ in 0..threads {
			starts
				.recv_timeout(Duration::from_secs(30))
				.expect("an interactive pool thread took its job");
		}
		let (done, finished) = flume::bounded(1);
		std::thread::scope(|scope| {
			let _caller = stencil_thread::Builder::new("warm-caller", stencil_thread::Qos::User)
				.spawn_scoped(scope, || {
					gpu.warm();
					gpu.warm_background();
					let _ = done.send(());
				})
				.unwrap();
			let finished = finished.recv_timeout(Duration::from_secs(60));
			drop(release);
			assert!(finished.is_ok(), "d3d11 warm waited for a blocked interactive pool thread");
		});
	}

	#[cfg(windows)]
	#[test]
	fn d3d11_warm_finishes_with_more_filters_than_interactive_threads() {
		let gpu = crate::test_gpu::device().expect("GPU device");
		if gpu.api() != gpu::Api::Direct3D11 {
			return;
		}
		let threads = stencil_thread::pool(stencil_thread::Qos::Interactive).current_num_threads();
		let filters: Vec<_> = (0..threads * 3)
			.map(|at| {
				crate::register_filter(FilterDesc {
					label:   format!("warm filter {at}").leak(),
					wgsl:    format!(
						"fn filter_main(q: vec2i, p: vec4f) -> vec4f {{ return p * {}.0; }}",
						at + 2
					)
					.into(),
					margin:  |_| 0.0,
					passes:  1,
					spatial: None,
				})
			})
			.collect();
		gpu.warm();
		gpu.warm_background();
		let first_frame = gpu::PIPELINE_SERIAL.load(std::sync::atomic::Ordering::Relaxed);
		let renderer = Renderer::new(&gpu);
		for filter in filters {
			let pipeline = renderer.sh.pipes.filter(&gpu.device, Some(filter));
			assert!(!pipeline.is_void());
			assert!(pipeline.serial < first_frame, "a frame built a registered filter");
		}
	}

	#[cfg(windows)]
	#[test]
	fn d3d11_phase1_leaves_deferred_shaders_for_background_and_skips_them_without_stalling() {
		let gpu = crate::test_gpu::device().expect("GPU device");
		if gpu.api() != gpu::Api::Direct3D11 {
			return;
		}
		let paint = crate::register_paint(PaintDesc {
			label:  "d3d11 phase2 deferred paint",
			wgsl:   "fn paint_main(pr: Prim, p: vec2f, fp: vec2f) -> vec4f { return vec4f(0.0, 0.0, \
			         1.0, 1.0); }"
				.into(),
			encode: None,
		});
		let filter = crate::register_filter(FilterDesc {
			label:   "d3d11 phase2 deferred filter",
			wgsl:    "fn filter_main(q: vec2i, p: vec4f) -> vec4f { return vec4f(0.0, 1.0, 0.0, \
			          1.0); }"
				.into(),
			margin:  |_| 0.0,
			passes:  1,
			spatial: None,
		});
		// Phase 1 warms core raster + swapchain copies, leaving custom paints,
		// custom filters, glass, graph, and turbulence for phase 2.
		gpu.warm();
		let mut renderer = Renderer::new(&gpu);
		assert!(renderer.sh.pipes.warming());
		assert_eq!(renderer.sh.pipes.glass_state(&gpu.device), EffectState::Pending);
		assert_eq!(renderer.sh.pipes.graph_state(&gpu.device), EffectState::Pending);
		assert_eq!(renderer.sh.pipes.turbulence_state(&gpu.device), EffectState::Pending);
		assert_eq!(renderer.sh.pipes.paint_state(paint), EffectState::Pending);
		assert_eq!(renderer.sh.pipes.filter_state(&gpu.device, filter), EffectState::Pending);

		// A frame referencing the not-yet-compiled filter and custom paint
		// draws without compiling or waiting on FXC, omits those effects, and
		// marks the frame for redraw once phase 2 finishes.
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		let mut layer = crate::Layer::new(Rect::new(0.0, 0.0, 8.0, 8.0));
		layer.filters.push(crate::Filter::Custom {
			kind:   filter,
			params: Vec::new().into(),
			aux:    None,
			shape:  None,
		});
		scene.push_layer(layer);
		let red = Paint::Solid(Rgba::new(1.0, 0.0, 0.0, 1.0));
		scene.fill(Rect::new(0.0, 0.0, 8.0, 8.0), Radii::ZERO, &red);
		scene.pop_layer();
		let custom_paint =
			Paint::Custom { kind: paint, data: [1.0; 4].into(), tile: None, offset: Vec2::ZERO };
		scene.fill(Rect::new(0.0, 0.0, 4.0, 4.0), Radii::ZERO, &custom_paint);

		let before = gpu::PIPELINE_SERIAL.load(std::sync::atomic::Ordering::Relaxed);
		let mut target = renderer.offscreen_target(&gpu.device, [8, 8], Format::Bgra8);
		let placement =
			Placement { size: [8, 8], origin: None, format: Format::Bgra8, opaque: None };
		renderer.draw_frame(
			&gpu,
			placement,
			&scene,
			&mut NoGlyphs,
			1.0,
			Rgba::TRANSPARENT,
			Compose::Present,
			Encoding::Here,
		);
		let drawn = renderer.drawn.take().unwrap();
		renderer.submit_frame(&gpu, &target, drawn, None, None);
		renderer.end_window_frame();
		let after = gpu::PIPELINE_SERIAL.load(std::sync::atomic::Ordering::Relaxed);
		assert_eq!(after, before, "frame 1 must not compile deferred shaders synchronously");
		assert_eq!(renderer.sh.pipes.paint_state(paint), EffectState::Pending);
		assert_eq!(renderer.sh.pipes.filter_state(&gpu.device, filter), EffectState::Pending);
		assert!(!renderer.pipelines_landed());
		// Layer still drew its unfiltered red content rather than vanishing,
		// and the skipped custom paint did not cover the top-left corner yet.
		assert_eq!(
			gpu.device.read_texture(&target, [6, 6, 1, 1]),
			[0, 0, 255, 255],
			"BGRA red content shows while filter compiles"
		);
		assert_eq!(
			gpu.device.read_texture(&target, [2, 2, 1, 1]),
			[0, 0, 255, 255],
			"BGRA red shows through while custom paint compiles"
		);

		// Phase 2 compiles the deferred paint and filter in the background and
		// signals the renderer to redraw; the next frame draws both effects.
		gpu.warm_background();
		assert!(!renderer.sh.pipes.warming());
		assert_eq!(renderer.sh.pipes.filter_state(&gpu.device, filter), EffectState::Ready);
		assert!(renderer.pipelines_landed());
		target = renderer.offscreen_target(&gpu.device, [8, 8], Format::Bgra8);
		renderer.draw_frame(
			&gpu,
			placement,
			&scene,
			&mut NoGlyphs,
			1.0,
			Rgba::TRANSPARENT,
			Compose::Present,
			Encoding::Here,
		);
		let drawn = renderer.drawn.take().unwrap();
		renderer.submit_frame(&gpu, &target, drawn, None, None);
		renderer.end_window_frame();
		assert_eq!(
			gpu.device.read_texture(&target, [6, 6, 1, 1]),
			[0, 255, 0, 255],
			"BGRA green filter output shows once phase 2 finishes"
		);
		assert_eq!(
			gpu.device.read_texture(&target, [2, 2, 1, 1]),
			[255, 0, 0, 255],
			"BGRA blue custom paint output shows once phase 2 finishes"
		);
	}

	/// Metal's warm-up leaves liquid glass, the filter graph and noise to
	/// phase 2 ([`Gpu::warm_background`]): compiled cold (after an update)
	/// they take seconds on Intel Macs, which the window frame first drawing
	/// glass spent on the UI thread. Until phase 2 lands, a frame skips them
	/// without building them, and the window redraws once they land.
	#[cfg(target_os = "macos")]
	#[test]
	fn metal_frames_skip_glass_until_phase_2_builds_it_and_then_redraw() {
		let gpu = Gpu::new().unwrap();
		gpu.warm();
		let mut renderer = Renderer::new(&gpu);
		assert!(renderer.sh.pipes.warming());
		assert_eq!(renderer.sh.pipes.glass_state(&gpu.device), EffectState::Pending);
		assert_eq!(renderer.sh.pipes.graph_state(&gpu.device), EffectState::Pending);
		assert_eq!(renderer.sh.pipes.turbulence_state(&gpu.device), EffectState::Pending);

		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fill(Rect::new(0.0, 0.0, 16.0, 16.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
		let rect = Rect::new(4.0, 4.0, 8.0, 8.0);
		let mut layer = crate::Layer::new(rect);
		layer.shape = Some(crate::ShapeSet::new(
			vec![crate::Shape { rect, radii: Radii::all(4.0), exponent: 2.0 }],
			0.0,
		));
		layer.backdrop = vec![crate::Filter::Glass(crate::Glass::new(0.5, false))];
		scene.push_layer(layer);
		scene.pop_layer();
		let placement =
			Placement { size: [16, 16], origin: None, format: Format::Bgra8, opaque: None };
		let draw = |renderer: &mut Renderer| {
			let target = renderer.offscreen_target(&gpu.device, [16, 16], Format::Bgra8);
			renderer.draw_frame(
				&gpu,
				placement,
				&scene,
				&mut NoGlyphs,
				1.0,
				Rgba::TRANSPARENT,
				Compose::Present,
				Encoding::Here,
			);
			let drawn = renderer.drawn.take().expect("the frame drew");
			renderer.submit_frame(&gpu, &target, drawn, None, None);
			renderer.end_window_frame();
		};

		draw(&mut renderer);
		assert!(renderer.sh.pipes.warm.glass.get().is_none(), "the frame compiled glass");
		assert!(renderer.pending_pipeline_epoch.is_some(), "the frame did not skip glass");

		gpu.warm_background();
		assert!(!renderer.sh.pipes.warming());
		assert!(renderer.sh.pipes.warm.glass.get().is_some());
		assert!(renderer.pipelines_landed(), "the window would not redraw with glass");
		draw(&mut renderer);
		assert!(!renderer.pipelines_landed(), "the redraw skipped glass again");
	}

	#[cfg(target_os = "macos")]
	#[test]
	fn a_failed_frame_upload_skips_the_frame_and_retries_the_same_scene() {
		let gpu = Gpu::new().unwrap();
		let mut renderer = Renderer::new(&gpu);
		let size = [16, 16];
		let placement = Placement { size, origin: None, format: Format::Bgra8, opaque: None };
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fill(Rect::new(2.0, 2.0, 10.0, 10.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));

		crate::gpu::metal::fail_next_stream_allocation();
		renderer.draw_frame(
			&gpu,
			placement,
			&scene,
			&mut NoGlyphs,
			1.0,
			Rgba::BLACK,
			Compose::Present,
			Encoding::Ahead,
		);
		assert!(renderer.drawn.is_none(), "an incomplete frame must not be presented");

		renderer.render_offscreen(&gpu, &scene, &mut NoGlyphs, size[0], size[1], 1.0, Rgba::BLACK);
		let offset = (4 * size[0] as usize + 4) * 4;
		assert_eq!(&renderer.offscreen_texels(&gpu)[offset..offset + 4], &[255; 4]);
	}

	/// Glyphs a source draws as scenes land in their atlas slots texel for
	/// texel, on a page past the first too, and an A8 one keeps the scene's
	/// alpha as coverage in the paint's color.
	#[test]
	fn glyph_scenes_fill_their_atlas_slots_on_every_page() {
		use crate::{AtlasGeometry, GlyphInstance, GlyphScene};

		const COLORS: [[u8; 3]; 6] =
			[[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0], [0, 255, 255], [255, 0, 255]];
		/// Keys 0..6 are 30 px color squares of `COLORS`; 6 and 7
		/// half-transparent squares for the A8 atlas.
		struct Squares;
		impl GlyphSource for Squares {
			fn rasterize(&mut self, _: GlyphKey) -> Option<GlyphImage> {
				None
			}

			fn scene(&mut self, key: GlyphKey) -> Option<GlyphScene> {
				let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
				let color = COLORS
					.get(key.0 as usize)
					.map_or(Rgba::new(1.0, 0.0, 0.0, 0.5), |c| {
						Rgba::new(
							f32::from(c[0]) / 255.0,
							f32::from(c[1]) / 255.0,
							f32::from(c[2]) / 255.0,
							1.0,
						)
					});
				scene.fill(Rect::new(0.0, 0.0, 30.0, 30.0), Radii::ZERO, &Paint::Solid(color));
				let color = (key.0 as usize) < COLORS.len();
				Some(GlyphScene { width: 30, height: 30, left: 0, top: 30, scene, color })
			}
		}

		let gpu = Gpu::new().unwrap();
		// Four squares to a page: the color ones need a second.
		let geometry = AtlasGeometry { page: 64, mono_pages: 1, color_pages: 2 };
		let mut renderer = Renderer::with_atlas_geometry(&gpu, geometry);
		let glyphs: Vec<_> = (0..8)
			.map(|key| GlyphInstance { key: GlyphKey(key), x: 40.0 * key as f32, y: 30.0 })
			.collect();
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.glyphs(&glyphs, &Paint::Solid(Rgba::WHITE));
		let pixels = renderer
			.render_to_premul_rgba(&gpu, &scene, &mut Squares, [320, 30], 1.0, Rgba::TRANSPARENT)
			.unwrap();
		for key in 0..8 {
			let expected = match COLORS.get(key) {
				Some(&[r, g, b]) => [r, g, b, 255],
				None => [128; 4],
			};
			for (x, y) in [(0, 0), (29, 29), (15, 15)] {
				let pixel = pixels[y * 320 + 40 * key + x].0;
				assert!(
					pixel.iter().zip(expected).all(|(&a, b)| a.abs_diff(b) <= 1),
					"glyph {key} at {x},{y}: {pixel:?}"
				);
			}
			assert_eq!(pixels[15 * 320 + 40 * key + 30].0, [0; 4], "glyph {key} ends at its slot");
		}
		assert_eq!(gpu.failures(), 0);
	}

	#[cfg(target_os = "macos")]
	#[test]
	fn deferred_frames_show_uploaded_glyphs_and_preserve_retained_pixels() {
		use crate::GlyphInstance;

		struct Blocks;
		impl GlyphSource for Blocks {
			fn rasterize(&mut self, key: GlyphKey) -> Option<GlyphImage> {
				Some(GlyphImage {
					width:  3,
					height: 3,
					left:   0,
					top:    3,
					data:   vec![if key.0 == 1 { 255 } else { 128 }; 9],
					format: crate::GlyphFormat::Mask,
				})
			}
		}

		let gpu = Gpu::new().unwrap();
		let size = [32, 24];
		let placement = Placement { size, origin: None, format: Format::Bgra8, opaque: None };
		let mut renderer = Renderer::new(&gpu);
		let mut reference = Renderer::new(&gpu);
		let target = renderer.offscreen_target(&gpu.device, size, placement.format);
		for key in [1, 2] {
			let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
			scene.fill(Rect::new(2.0, 2.0, 5.0, 5.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
			scene.glyphs(
				&[GlyphInstance { key: GlyphKey(key), x: 12.0 + key as f32, y: 12.0 }],
				&Paint::Solid(Rgba::WHITE),
			);
			renderer.draw_frame(
				&gpu,
				placement,
				&scene,
				&mut Blocks,
				1.0,
				Rgba::BLACK,
				Compose::Present,
				Encoding::Ahead,
			);
			if key == 2 {
				// The copy to the drawable is still pending when pressure
				// releases the textures the earlier passes sampled.
				renderer.release_unseen(&gpu);
			}
			let drawn = renderer.drawn.take().unwrap();
			renderer.submit_frame(&gpu, &target, drawn, None, None);
			renderer.end_window_frame();
			reference.render_offscreen(&gpu, &scene, &mut Blocks, size[0], size[1], 1.0, Rgba::BLACK);
			let pixels = renderer.offscreen_texels(&gpu);
			assert_eq!(pixels, reference.offscreen_texels(&gpu));
			let glyph = (9 * size[0] as usize + 12 + key as usize) * 4;
			assert_eq!(
				pixels[glyph..glyph + 4],
				if key == 1 {
					[255; 4]
				} else {
					[128, 128, 128, 255]
				}
			);
		}
		assert_eq!(gpu.failures(), 0);
	}

	#[test]
	fn vmware_splits_frame_data_unless_overridden() {
		const NVIDIA: u32 = 0x10de;
		assert!(split_policy(VMWARE, None));
		assert!(!split_policy(NVIDIA, None));
		assert!(split_policy(NVIDIA, Some(true)));
		assert!(!split_policy(VMWARE, Some(false)));
	}

	#[test]
	fn present_damage_tracks_retained_root_and_falls_back_for_pieces_or_direct() {
		let gpu = Gpu::new().unwrap();
		let mut renderer = Renderer::new(&gpu);
		let size = [512, 256];
		let placement =
			Placement { size, origin: Some([8, 12]), format: Format::Rgba8, opaque: Some(true) };

		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fill(Rect::new(16.0, 16.0, 32.0, 32.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));

		// First frame: full root redraw -> None (never empty).
		renderer.draw_frame(
			&gpu,
			placement,
			&scene,
			&mut NoGlyphs,
			1.0,
			Rgba::BLACK,
			Compose::Present,
			Encoding::Here,
		);
		let first = renderer.drawn.take().unwrap();
		assert_eq!(first.present_damage, None);
		renderer.submit_and_end(&gpu, &mut { first });

		// Second frame with a small local change: partial root damage translated
		// by origin.
		scene.fill(
			Rect::new(20.0, 20.0, 12.0, 12.0),
			Radii::ZERO,
			&Paint::Solid(Rgba::new(1.0, 0.0, 0.0, 1.0)),
		);
		renderer.draw_frame(
			&gpu,
			placement,
			&scene,
			&mut NoGlyphs,
			1.0,
			Rgba::BLACK,
			Compose::Present,
			Encoding::Here,
		);
		let second = renderer.drawn.take().unwrap();
		assert_eq!(second.present_damage, Some(vec![[8, 12, 128, 128]]));
		renderer.submit_and_end(&gpu, &mut { second });

		// Hoisted piece in final pass: conservatively falls back to full (None).
		let mut frag_scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		frag_scene.fill(
			Rect::new(0.0, 0.0, 32.0, 32.0),
			Radii::ZERO,
			&Paint::Solid(Rgba::new(0.0, 1.0, 0.0, 1.0)),
		);
		let frag = Arc::new(Fragment {
			id:      FragmentId::next(),
			version: 1,
			size:    crate::Size::new(32.0, 32.0),
			origin:  crate::Vec2::ZERO,
			scene:   frag_scene,
		});
		let mut with_piece = scene.clone();
		with_piece.fragment(Rect::new(200.0, 16.0, 32.0, 32.0), &frag);
		renderer.draw_frame(
			&gpu,
			placement,
			&with_piece,
			&mut NoGlyphs,
			1.0,
			Rgba::BLACK,
			Compose::Present,
			Encoding::Here,
		);
		let third = renderer.drawn.take().unwrap();
		assert!(third.pieces.is_some());
		assert_eq!(third.present_damage, None);
		renderer.submit_and_end(&gpu, &mut { third });
	}

	#[test]
	fn sense_under_unpremultiplies_translucent_windows_without_pulling_to_black() {
		let approx = |got: [f32; 3], want: [f32; 3], label: &str| {
			for (g, w) in got.into_iter().zip(want) {
				assert!((g - w).abs() < 1e-4, "{label}: got {got:?}, want {want:?}");
			}
		};

		// Opaque clear + transparent ground.
		approx(sense_under(Rgba::TRANSPARENT, Rgba::WHITE), [1.0, 1.0, 1.0], "opaque white clear");
		approx(sense_under(Rgba::TRANSPARENT, Rgba::BLACK), [0.0, 0.0, 0.0], "opaque black clear");

		// Opaque ground + transparent clear (e.g. Linux opaque rounded window).
		let paper = Rgba::new(0.95, 0.95, 0.94, 1.0);
		approx(sense_under(paper, Rgba::TRANSPARENT), [0.95, 0.95, 0.94], "opaque paper ground");

		// Translucent light glass clear + transparent ground preserves the light
		// page hue.
		approx(
			sense_under(Rgba::TRANSPARENT, Rgba::new(0.945, 0.949, 0.949, 0.62)),
			[0.945, 0.949, 0.949],
			"translucent light glass clear 62%",
		);
		approx(
			sense_under(Rgba::TRANSPARENT, Rgba::new(0.92, 0.94, 0.96, 0.05)),
			[0.92, 0.94, 0.96],
			"translucent light glass clear 5%",
		);

		// Translucent light glass ground + transparent clear (e.g. Linux glass
		// rounded window).
		approx(
			sense_under(Rgba::new(0.945, 0.949, 0.949, 0.62), Rgba::TRANSPARENT),
			[0.945, 0.949, 0.949],
			"translucent light glass ground",
		);

		// Translucent dark glass clear + transparent ground remains dark.
		approx(
			sense_under(Rgba::TRANSPARENT, Rgba::new(0.047, 0.047, 0.055, 0.38)),
			[0.047, 0.047, 0.055],
			"translucent dark glass clear",
		);

		// Translucent ground over opaque clear keeps exact source-over
		// composition.
		approx(
			sense_under(Rgba::new(1.0, 0.0, 0.0, 0.25), Rgba::new(0.0, 0.0, 1.0, 1.0)),
			[0.25, 0.0, 0.75],
			"translucent ground over opaque clear",
		);

		// Fully transparent clear and ground fall back to black without NaN.
		assert_eq!(sense_under(Rgba::TRANSPARENT, Rgba::TRANSPARENT), [0.0, 0.0, 0.0]);
	}
}
