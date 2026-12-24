//! Plain data of the GPU contract ([`crate::gpu`]): formats, descriptors,
//! pass operations and capabilities, shared by the front gfx records with
//! and the backends that execute it.
//!
//! Descriptors that name resources are generic over [`Handles`]: the front's
//! handles ([`crate::gpu::Front`]) where gfx builds them, a backend's own
//! where it receives them.

#[cfg(any(
	target_os = "macos",
	target_os = "ios",
	target_os = "linux",
	target_os = "android"
))]
use std::{ffi::c_void, ptr::NonNull};

use stencil_color::PremulRgba;

/// The resource types a descriptor refers to.
pub trait Handles {
	/// A texture, also its own view: all of it, as an array when it is one.
	type Texture;
	/// A sampler.
	type Sampler;
	/// A buffer whose contents stay until written.
	type Buffer;
	/// A buffer rewritten whole before the frames that read it.
	type Stream;
	/// A WGSL module.
	type Shader;
	/// The binding layout of a pipeline.
	type Layout;
	/// GPU timestamps of pass boundaries.
	type Stopwatch;
}

/// Declares a set of uses as bit flags.
macro_rules! uses {
	($(#[$doc:meta])* $name:ident { $($(#[$flag_doc:meta])* $flag:ident = $bit:expr;)* }) => {
		$(#[$doc])*
		#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
		pub struct $name(u8);

		impl $name {
			$($(#[$flag_doc])* pub const $flag: Self = Self(1 << $bit);)*

			/// Whether every use of `other` is among these.
			#[must_use]
			pub const fn contains(self, other: Self) -> bool {
				self.0 & other.0 == other.0
			}
		}

		impl std::ops::BitOr for $name {
			type Output = Self;

			fn bitor(self, other: Self) -> Self {
				Self(self.0 | other.0)
			}
		}
	};
}

uses! {
	/// What a texture is used for; a backend allocates for exactly these.
	Uses {
		/// The color, resolve or depth attachment of passes.
		TARGET = 0;
		/// Sampled or loaded by shaders.
		SAMPLED = 1;
		/// The source of texture copies and of readback.
		COPY_SRC = 2;
		/// Written by texture writes and texture copies.
		COPY_DST = 3;
		/// A `TARGET` whose contents no pass reads back: every pass using
		/// it clears it and discards it (a multisampled color that only
		/// resolves, a depth buffer). Tile-based GPUs give it no memory.
		TRANSIENT = 4;
	}
}

uses! {
	/// What a [`Handles::Buffer`] or [`Handles::Stream`] is bound as.
	BufferUses {
		/// Vertex data ([`VertexLayout`]); buffers only.
		VERTEX = 0;
		/// 32-bit indices; buffers only.
		INDEX = 1;
		/// Uniform blocks. Alone: a buffer of uniform blocks is nothing
		/// else (Direct3D's constant buffers are not).
		UNIFORM = 2;
		/// Read-only storage arrays.
		STORAGE = 3;
	}
}

/// A texel format. Colors are never sRGB-encoded by the GPU: gfx blends
/// encoded, premultiplied values, as browsers do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
	/// 8-bit RGBA: every render target and image.
	Rgba8,
	/// 8-bit BGRA: swapchains that prefer it.
	Bgra8,
	/// 8-bit single channel: coverage glyphs and masks.
	R8,
	/// 32-bit float RGBA: data textures, loaded and never filtered.
	Rgba32F,
	/// 32-bit float depth.
	Depth32F,
}

impl Format {
	/// Bytes of one texel.
	#[must_use]
	pub const fn texel_bytes(self) -> u32 {
		match self {
			Self::R8 => 1,
			Self::Rgba8 | Self::Bgra8 | Self::Depth32F => 4,
			Self::Rgba32F => 16,
		}
	}

	/// Whether it is a depth format.
	#[must_use]
	pub const fn is_depth(self) -> bool {
		matches!(self, Self::Depth32F)
	}
}

/// A texture to create.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureDesc<'a> {
	/// Debug name.
	pub label:   &'a str,
	/// Texel format.
	pub format:  Format,
	/// Width and height in texels, each at least 1 and at most
	/// [`Caps::max_texture_size`].
	pub size:    [u32; 2],
	/// `Some(n)`: an array of `n` layers, sampled as `texture_2d_array`
	/// even when `n` is 1. `None`: a plain 2D texture.
	pub layers:  Option<u32>,
	/// Mip levels, at least 1.
	pub mips:    u32,
	/// Samples per texel: 1, or a count [`Caps::samples`] offers.
	pub samples: u32,
	/// Everything it will be used for.
	pub uses:    Uses,
}

impl<'a> TextureDesc<'a> {
	/// A single-sample 2D texture without mips.
	#[must_use]
	pub const fn new(label: &'a str, format: Format, size: [u32; 2], uses: Uses) -> Self {
		Self { label, format, size, layers: None, mips: 1, samples: 1, uses }
	}
}

/// How a sampler reads outside 0..=1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Address {
	/// The edge texel.
	#[default]
	Clamp,
	/// The texture again.
	Repeat,
	/// The texture again, mirrored every other time.
	Mirror,
}

/// How a sampler reads between texels or mip levels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Filter {
	/// The nearest one.
	#[default]
	Nearest,
	/// A linear blend of the neighbors.
	Linear,
}

/// A sampler to create.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SamplerDesc<'a> {
	/// Debug name.
	pub label:      &'a str,
	/// Addressing along u and v.
	pub address:    [Address; 2],
	/// Filtering between texels, magnified and minified alike.
	pub filter:     Filter,
	/// Filtering between mip levels.
	pub mips:       Filter,
	/// Most anisotropic taps (1: none), lowered to what the device offers.
	pub anisotropy: u16,
}

/// A buffer to create.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferDesc<'a> {
	/// Debug name.
	pub label: &'a str,
	/// Bytes, at least 1.
	pub size:  u64,
	/// Everything it will be bound as.
	pub uses:  BufferUses,
}

/// The shader stages that read a binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stages {
	/// The vertex stage only.
	Vertex,
	/// The fragment stage only.
	Fragment,
	/// Both.
	Both,
}

impl Stages {
	/// Whether the vertex stage reads it.
	#[must_use]
	pub const fn vertex(self) -> bool {
		matches!(self, Self::Vertex | Self::Both)
	}

	/// Whether the fragment stage reads it.
	#[must_use]
	pub const fn fragment(self) -> bool {
		matches!(self, Self::Fragment | Self::Both)
	}
}

/// What a layout entry binds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntryKind {
	/// A uniform block of `size` bytes (`var<uniform>`). `dynamic`: each
	/// [bind](crate::gpu::Pass::bind) adds an offset of its own, a multiple
	/// of [`UNIFORM_ALIGN`].
	Uniform {
		/// Bytes the shader reads.
		size:    u64,
		/// Bound with a per-bind offset.
		dynamic: bool,
	},
	/// A read-only storage array (`var<storage, read>`).
	Storage,
	/// A float texture (`texture_2d<f32>`; `array`: `texture_2d_array<f32>`).
	/// `filterable` textures are sampled; the others only loaded.
	Texture {
		/// A `texture_2d_array`.
		array:      bool,
		/// Sampled with a filtering sampler.
		filterable: bool,
	},
	/// A filtering sampler.
	Sampler,
}

/// One binding of a group: WGSL's `@binding(binding)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Entry {
	/// The WGSL binding number.
	pub binding: u32,
	/// The stages reading it.
	pub stages:  Stages,
	/// What it binds.
	pub kind:    EntryKind,
}

/// What every buffer binding's offset is a multiple of.
///
/// A uniform binding's buffer also holds the block's size rounded up to a
/// multiple of it from the binding's offset on, fixed or dynamic (Direct3D
/// binds constants 256 bytes at a time).
pub const UNIFORM_ALIGN: u64 = 256;

/// Most groups of a layout.
pub const MAX_GROUPS: usize = 4;

/// Most dynamic entries of a group.
pub const MAX_DYNAMIC: usize = 4;

/// Most vertex buffer slots of a pipeline.
pub const MAX_VERTEX_BUFFERS: usize = 8;

/// The bindings of a pipeline: WGSL's `@group(g)` is `groups[g]`, of which
/// there are at most [`MAX_GROUPS`], each with at most [`MAX_DYNAMIC`]
/// dynamic entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutDesc<'a> {
	/// Debug name.
	pub label:  &'a str,
	/// The entries of each group.
	pub groups: &'a [&'a [Entry]],
}

/// The type of a vertex attribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VertexFormat {
	/// `f32` from one float.
	F32,
	/// `vec2f` from two floats.
	F32x2,
	/// `vec3f` from three floats.
	F32x3,
	/// `vec4f` from four floats.
	F32x4,
	/// `vec4f` from four bytes, each mapped to 0..=1.
	Unorm8x4,
	/// `u32`.
	U32,
	/// `vec2i` from two 32-bit signed integers.
	I32x2,
}

/// One attribute of a vertex buffer: WGSL's `@location(location)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Attribute {
	/// The WGSL location.
	pub location: u32,
	/// Byte offset in the vertex.
	pub offset:   u32,
	/// Its type.
	pub format:   VertexFormat,
}

/// When a vertex buffer advances.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Step {
	/// Every vertex.
	Vertex,
	/// Every instance.
	Instance,
}

/// The layout of one vertex buffer slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VertexLayout<'a> {
	/// Bytes from one vertex to the next.
	pub stride:     u32,
	/// When it advances.
	pub step:       Step,
	/// Its attributes.
	pub attributes: &'a [Attribute],
}

/// What a draw's vertices assemble into.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Topology {
	/// A triangle per three vertices.
	#[default]
	Triangles,
	/// A strip: a triangle per vertex after the first two.
	TriangleStrip,
	/// A line per two vertices.
	Lines,
}

/// Which triangles are dropped. Front faces wind counterclockwise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Cull {
	/// None.
	#[default]
	None,
	/// Front faces.
	Front,
	/// Back faces.
	Back,
}

/// A blend factor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Factor {
	/// 0.
	Zero,
	/// 1.
	One,
	/// The source alpha.
	SrcAlpha,
	/// One minus the source alpha.
	OneMinusSrcAlpha,
	/// One minus the source, channel by channel.
	OneMinusSrc,
	/// The destination, channel by channel.
	Dst,
	/// One minus the destination, channel by channel.
	OneMinusDst,
	/// One minus the destination alpha.
	OneMinusDstAlpha,
}

/// How a fragment meets the target: `src * factors[0] + dst * factors[1]`,
/// for color and for alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Blend {
	/// Source and destination factors of the color channels.
	pub color: [Factor; 2],
	/// Source and destination factors of alpha.
	pub alpha: [Factor; 2],
}

impl Blend {
	/// Premultiplied source over destination.
	pub const OVER: Self = Self::both([Factor::One, Factor::OneMinusSrcAlpha]);

	/// The same factors for color and alpha.
	#[must_use]
	pub const fn both(factors: [Factor; 2]) -> Self {
		Self { color: factors, alpha: factors }
	}
}

/// The depth test.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Compare {
	/// Passes nearer fragments.
	Less,
	/// Passes every fragment.
	Always,
}

/// The depth state of a pipeline drawing into passes with a
/// [`Format::Depth32F`] attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DepthState {
	/// The test.
	pub compare: Compare,
	/// Whether passing fragments write their depth.
	pub write:   bool,
}

/// A render pipeline to create: two entry points of a module with the state
/// its draws render under. The color write mask is every channel; depth is
/// 0 (near) to 1.
pub struct PipelineDesc<'a, H: Handles> {
	/// Debug name.
	pub label:             &'a str,
	/// Its bindings.
	pub layout:            &'a H::Layout,
	/// The module of both entry points.
	pub shader:            &'a H::Shader,
	/// The `@vertex` entry point.
	pub vertex:            &'a str,
	/// The `@fragment` entry point.
	pub fragment:          &'a str,
	/// Values for `override` declarations the fragment entry point reads,
	/// by name. The vertex stage and unnamed overrides take the module's
	/// defaults.
	pub constants:         &'a [(&'a str, f64)],
	/// The vertex buffer slots, slot 0 first (none: vertices come from
	/// `vertex_index` alone).
	pub buffers:           &'a [VertexLayout<'a>],
	/// What vertices assemble into.
	pub topology:          Topology,
	/// The faces dropped.
	pub cull:              Cull,
	/// Format of the color attachment.
	pub format:            Format,
	/// Blending; `None` replaces the destination.
	pub blend:             Option<Blend>,
	/// Depth state; `None` for passes without a depth attachment.
	pub depth:             Option<DepthState>,
	/// Samples of the color (and depth) attachment.
	pub samples:           u32,
	/// The fragment's alpha masks its samples.
	pub alpha_to_coverage: bool,
}

/// Where a buffer binding reads from.
pub enum Source<'a, H: Handles> {
	/// A buffer.
	Buffer(&'a H::Buffer),
	/// A stream: passes read what it held when they bound it.
	Stream(&'a H::Stream),
}

/// One resource of a group, for the layout entry at the same position.
pub enum Bind<'a, H: Handles> {
	/// `size` bytes from `offset` for a [`EntryKind::Uniform`] entry (at
	/// least the block's size) or a [`EntryKind::Storage`] entry (the
	/// array's bytes); `offset` is a multiple of [`UNIFORM_ALIGN`].
	Buffer {
		/// The buffer or stream.
		source: Source<'a, H>,
		/// Byte offset of the binding.
		offset: u64,
		/// Bytes bound.
		size:   u64,
	},
	/// A texture.
	Texture(&'a H::Texture),
	/// A sampler.
	Sampler(&'a H::Sampler),
}

impl<'a, H: Handles> Bind<'a, H> {
	/// `size` bytes of `buffer` from `offset`.
	#[must_use]
	pub const fn buffer(buffer: &'a H::Buffer, offset: u64, size: u64) -> Self {
		Self::Buffer { source: Source::Buffer(buffer), offset, size }
	}

	/// `size` bytes of `stream` from `offset`.
	#[must_use]
	pub const fn stream(stream: &'a H::Stream, offset: u64, size: u64) -> Self {
		Self::Buffer { source: Source::Stream(stream), offset, size }
	}
}

/// What a pass does with its color attachment as it begins.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Load {
	/// Every texel becomes this premultiplied color.
	Clear(PremulRgba),
	/// It keeps its texels.
	Load,
}

/// What a pass does with its color attachment's own texels as it ends. A
/// resolve happens either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Store {
	/// Keeps them.
	#[default]
	Store,
	/// Drops them: only the resolve was wanted.
	Discard,
}

/// Timestamps a pass writes into a stopwatch.
pub struct Stamp<'a, H: Handles> {
	/// The stopwatch.
	pub watch: &'a H::Stopwatch,
	/// Which of its laps.
	pub lap:   u32,
	/// The pass's beginning starts the lap.
	pub begin: bool,
	/// The pass's end ends the lap.
	pub end:   bool,
}

impl<H: Handles> Clone for Stamp<'_, H> {
	fn clone(&self) -> Self {
		*self
	}
}

impl<H: Handles> Copy for Stamp<'_, H> {}

/// A render pass: one color attachment its draws go to.
pub struct PassDesc<'a, H: Handles> {
	/// Debug name.
	pub label:   &'a str,
	/// The color attachment.
	pub color:   &'a H::Texture,
	/// The single-sample texture a multisampled `color` resolves into as
	/// the pass ends: same size and format.
	pub resolve: Option<&'a H::Texture>,
	/// A [`Format::Depth32F`] attachment of `color`'s size and samples,
	/// cleared to 1 as the pass begins and not kept after it.
	pub depth:   Option<&'a H::Texture>,
	/// What `color` holds as the pass begins.
	pub load:    Load,
	/// What becomes of `color`'s own texels as it ends.
	pub store:   Store,
	/// The only texels (`[x, y, width, height]`) a [`Load::Load`] pass
	/// changes: every draw is scissored inside, so a tile-based GPU loads
	/// and stores only the tiles under it. `None`: the whole attachment,
	/// as for every [`Load::Clear`] pass.
	pub area:    Option<[u32; 4]>,
	/// Timestamps of its boundaries.
	pub stamp:   Option<Stamp<'a, H>>,
}

impl<'a, H: Handles> PassDesc<'a, H> {
	/// A pass over all of `color`, kept, with nothing else attached.
	#[must_use]
	pub const fn new(label: &'a str, color: &'a H::Texture, load: Load) -> Self {
		Self {
			label,
			color,
			resolve: None,
			depth: None,
			load,
			store: Store::Store,
			area: None,
			stamp: None,
		}
	}
}

/// A texel copy between two textures of one format, outside passes: mip 0
/// of `src`'s first `layers` layers into `dst`'s layers from `dst_layer`.
pub struct TextureCopy<'a, H: Handles> {
	/// Where the texels come from ([`Uses::COPY_SRC`]).
	pub src:       &'a H::Texture,
	/// Top-left texel read.
	pub src_at:    [u32; 2],
	/// Where they go ([`Uses::COPY_DST`]); never `src`.
	pub dst:       &'a H::Texture,
	/// Top-left texel written.
	pub dst_at:    [u32; 2],
	/// Width and height copied, inside both textures.
	pub size:      [u32; 2],
	/// Array layers copied, from layer 0 (1 for plain textures).
	pub layers:    u32,
	/// The layer of `dst` that `src`'s layer 0 lands in (0 for plain
	/// textures). The glyph atlas fills one page of its array this way.
	pub dst_layer: u32,
}

/// Where texels written from memory land in a texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureWrite {
	/// Top-left texel written.
	pub at:     [u32; 2],
	/// Width and height written.
	pub size:   [u32; 2],
	/// Array layer (0 for plain textures).
	pub layer:  u32,
	/// Mip level.
	pub mip:    u32,
	/// Bytes from one row to the next in the source; the last row may end
	/// at its last texel.
	pub stride: u32,
}

/// How a surface paces its frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pacing {
	/// Every frame shows for a refresh, in order; presenting may wait.
	Fifo,
	/// The newest frame shows at each refresh; presenting never waits.
	Mailbox,
	/// Frames show at once and may tear.
	Immediate,
}

/// What a surface offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceCaps {
	/// The 8-bit formats it presents, of [`Format::Bgra8`] and
	/// [`Format::Rgba8`].
	pub formats:     Vec<Format>,
	/// The pacings it offers; [`Pacing::Fifo`] always.
	pub pacings:     Vec<Pacing>,
	/// It can composite premultiplied content over what lies behind the
	/// window.
	pub translucent: bool,
}

/// How a surface is set up for presenting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceConfig {
	/// Format of its drawables, one of [`SurfaceCaps::formats`].
	pub format:  Format,
	/// Width and height in device px, neither 0.
	pub size:    [u32; 2],
	/// One of [`SurfaceCaps::pacings`].
	pub pacing:  Pacing,
	/// Alpha is ignored. Else (only where [`SurfaceCaps::translucent`])
	/// the system composites the drawable's premultiplied content.
	pub opaque:  bool,
	/// Frames that may wait to be shown, 1 to 3.
	pub latency: u32,
}

/// What asking a surface for its next drawable gave.
#[derive(Debug)]
pub enum Acquired<D> {
	/// A drawable to render into and present.
	Ready(D),
	/// Nothing: the window shows nowhere.
	Occluded,
	/// Nothing in time (within about a refresh, a second on Android): every
	/// drawable is still on its way to the screen.
	Timeout,
	/// Nothing: the surface no longer matches its window. Configure it
	/// again.
	Outdated,
	/// Nothing: the system took the surface away. Configure it again.
	Lost,
}

impl<D> Acquired<D> {
	/// The same answer about another drawable type.
	pub fn map<E>(self, wrap: impl FnOnce(D) -> E) -> Acquired<E> {
		match self {
			Self::Ready(drawable) => Acquired::Ready(wrap(drawable)),
			Self::Occluded => Acquired::Occluded,
			Self::Timeout => Acquired::Timeout,
			Self::Outdated => Acquired::Outdated,
			Self::Lost => Acquired::Lost,
		}
	}
}

/// The native object a surface presents to. The caller keeps it alive for
/// as long as the surface.
#[derive(Debug)]
pub enum SurfaceTarget {
	/// A `CAMetalLayer`.
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	Layer(NonNull<c_void>),
	/// The client area of a Win32 window (its `HWND`).
	#[cfg(windows)]
	Hwnd(std::num::NonZeroIsize),
	/// A `wl_surface` of a `wl_display`.
	#[cfg(target_os = "linux")]
	Wayland {
		/// The `wl_display` the device was opened on.
		display: NonNull<c_void>,
		/// The `wl_surface`.
		surface: NonNull<c_void>,
		/// Pins the surface and owns its UI/driver commit handoff.
		commits: std::sync::Arc<stencil_thread::CommitGate>,
	},
	/// An X window of an `xcb_connection_t`.
	#[cfg(target_os = "linux")]
	Xcb {
		/// The `xcb_connection_t` the device was opened on.
		connection: NonNull<c_void>,
		/// Its screen.
		screen:     i32,
		/// The window.
		window:     std::num::NonZeroU32,
	},
	/// An `ANativeWindow`.
	#[cfg(target_os = "android")]
	Window(NonNull<c_void>),
	/// An HTML canvas.
	#[cfg(wasm)]
	Canvas(web_sys::HtmlCanvasElement),
}

/// A display server connection a device opens on, which its surfaces then
/// present to.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug)]
pub enum NativeDisplay {
	/// A `wl_display`.
	Wayland(NonNull<c_void>),
	/// An `xcb_connection_t` and its screen.
	Xcb(NonNull<c_void>, i32),
}

// SAFETY: a `wl_display` and an `xcb_connection_t` are thread-safe
// (libwayland and libxcb lock them), and whoever passes one keeps it alive
// for the device.
#[cfg(target_os = "linux")]
unsafe impl Send for NativeDisplay {}
// SAFETY: as for `Send`.
#[cfg(target_os = "linux")]
unsafe impl Sync for NativeDisplay {}

/// How a backend looks for adapters.
#[derive(Clone, Copy, Debug, Default)]
pub struct InstanceDesc {
	/// Turns on the graphics API's own validation where it is installed
	/// (Vulkan's validation layers, Direct3D's debug layer). Metal reads its
	/// own from the environment at launch (`MTL_DEBUG_LAYER`), so it has no
	/// effect there.
	pub validate: bool,
	/// The display server connection windows will present to. OpenGL binds
	/// to it as it starts; `None` renders offscreen only.
	#[cfg(target_os = "linux")]
	pub display:  Option<NativeDisplay>,
}

/// The graphics API a backend drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Api {
	/// Metal.
	Metal,
	/// Direct3D 11.
	Direct3D11,
	/// Vulkan.
	Vulkan,
	/// Desktop OpenGL.
	OpenGl,
	/// OpenGL ES.
	OpenGlEs,
	/// The browser's WebGPU.
	WebGpu,
}

impl Api {
	/// Its name as settings pages and logs show it.
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Metal => "Metal",
			Self::Direct3D11 => "Direct3D 11",
			Self::Vulkan => "Vulkan",
			Self::OpenGl => "OpenGL",
			Self::OpenGlEs => "OpenGL ES",
			Self::WebGpu => "WebGPU",
		}
	}

	/// Whether it is OpenGL or OpenGL ES.
	#[must_use]
	pub const fn is_gl(self) -> bool {
		matches!(self, Self::OpenGl | Self::OpenGlEs)
	}
}

/// What kind of device an adapter is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AdapterKind {
	/// A GPU of its own.
	Discrete,
	/// A GPU sharing the CPU's memory.
	Integrated,
	/// A virtual machine's GPU.
	Virtual,
	/// A CPU rasterizer (WARP, llvmpipe, lavapipe).
	Cpu,
	/// The API does not say.
	Other,
}

/// A GPU's PCI function address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PciAddress {
	/// PCI domain (`0000`…).
	pub domain:   u32,
	/// PCI bus (`00`…).
	pub bus:      u32,
	/// PCI device (`00`…).
	pub device:   u32,
	/// PCI function (`0`…).
	pub function: u32,
}

impl PciAddress {
	/// Parses a PCI address as sysfs and kernel logs write it
	/// (`0000:02:00.0`).
	#[must_use]
	pub fn parse(text: &str) -> Option<Self> {
		let text = text.trim();
		let (domain, rest) = text.split_once(':')?;
		let (bus, rest) = rest.split_once(':')?;
		let (device, function) = rest.split_once('.')?;
		Some(Self {
			domain:   u32::from_str_radix(domain, 16).ok()?,
			bus:      u32::from_str_radix(bus, 16).ok()?,
			device:   u32::from_str_radix(device, 16).ok()?,
			function: u32::from_str_radix(function, 16).ok()?,
		})
	}
}

/// What an adapter says of itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterInfo {
	/// Its name ("Apple M3 Max", "llvmpipe (LLVM 17.0.6, 256 bits)").
	pub name:        String,
	/// PCI vendor id, 0 when unknown.
	pub vendor:      u32,
	/// PCI device id, `None` when the API does not report one.
	pub device_id:   Option<u32>,
	/// PCI address, when the API reports one (`VK_EXT_pci_bus_info`).
	pub pci_address: Option<PciAddress>,
	/// What kind of device it is.
	pub kind:        AdapterKind,
	/// The API it is driven through.
	pub api:         Api,
	/// The driver's name and version, empty when the API does not say.
	pub driver:      String,
	/// A low-power GPU beside a high-performance one (an Intel Mac's
	/// integrated GPU); false where the API does not say.
	pub low_power:   bool,
	/// It drives no display (Metal's `isHeadless`; a DXGI adapter that owns
	/// no attached output); false elsewhere.
	pub headless:    bool,
}

impl AdapterInfo {
	/// Mesa's LLVM rasterizer. Its Vulkan frontend (lavapipe) normally
	/// reports the same device name as OpenGL: `llvmpipe (LLVM …)`.
	pub(crate) fn is_llvmpipe(&self) -> bool {
		match self.api {
			Api::OpenGl | Api::OpenGlEs => self.name.contains("llvmpipe"),
			Api::Vulkan => {
				self.kind == AdapterKind::Cpu
					&& (self.name.contains("llvmpipe") || self.name.contains("lavapipe"))
			},
			_ => false,
		}
	}

	/// GPUs where smaller specialized pipelines pay off over uber-shaders:
	/// llvmpipe (per-draw JIT cost) and Qualcomm Adreno (tight GPR budget).
	pub(crate) fn uses_compact_pipelines(&self) -> bool {
		self.is_llvmpipe()
			|| (matches!(self.api, Api::Vulkan | Api::OpenGl | Api::OpenGlEs)
				&& (self.vendor == 0x5143 || self.name.contains("Adreno")))
	}
}

/// What a device can do, read once as it opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
	/// Largest texture width and height.
	pub max_texture_size:   u32,
	/// Most layers of an array texture.
	pub max_layers:         u32,
	/// The sample counts color targets ([`Format::Rgba8`] and
	/// [`Format::Bgra8`], a drawable's texture as the resolve target
	/// included) render with, shaded per sample, and resolve from: bit `n`
	/// set for a count of `n` (bit 1 always).
	pub samples:            u32,
	/// The sample counts a pass with a color and a [`Format::Depth32F`]
	/// attachment rasterizes with and resolves from: per-sample shading is
	/// not implied (the model viewer shades per pixel).
	pub depth_samples:      u32,
	/// [`Uses::TRANSIENT`] textures take no memory: the GPU keeps them in
	/// tile memory (memoryless or lazily allocated attachments).
	pub transient_free:     bool,
	/// Most anisotropic taps of a sampler (1: none).
	pub max_anisotropy:     u16,
	/// Most read-only storage arrays ([`EntryKind::Storage`]) the fragment
	/// stage of one pipeline reads: at least the three every adapter that
	/// runs the renderer offers, in both stages. The renderer binds a
	/// fourth, the rows of the paths it keeps across frames, only where
	/// there are four.
	pub fragment_storage:   u32,
	/// Passes can write timestamps ([`Handles::Stopwatch`]).
	pub timestamps:         bool,
	/// Pipelines build faster in parallel than one after another.
	pub parallel_pipelines: bool,
	/// Recorders filled on several threads can be in flight together. False
	/// where the driver faults on them: canvases then record on the caller,
	/// and a [background](crate::Gpu::background) handle's submissions never
	/// overlap the foreground's.
	pub parallel_recording: bool,
}

impl Caps {
	/// The largest sample count up to `wanted` among `counts`
	/// ([`Self::samples`] or [`Self::depth_samples`]); 1 without one.
	#[must_use]
	pub fn samples_up_to(counts: u32, wanted: u32) -> u32 {
		Self::sample_counts(counts)
			.find(|&n| n <= wanted)
			.unwrap_or(1)
	}

	/// All sample counts the renderer can select, highest first.
	pub(crate) fn sample_counts(counts: u32) -> impl Iterator<Item = u32> {
		[8, 4, 2, 1]
			.into_iter()
			.filter(move |&n| n == 1 || counts & (1 << n) != 0)
	}
}

/// How long a stopwatch lap took.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lap {
	/// A submitted pass that stamps it has not run on the GPU yet.
	Running,
	/// Milliseconds from the last begin stamp the GPU ran to the last end
	/// stamp it ran.
	Done(f64),
	/// Unknown: it was never stamped at both ends, or its end did not come
	/// after its begin.
	Lost,
}

/// Errors of device, surface and frame setup, and of GPU work.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
	/// No adapter runs the renderer.
	#[error("{}", stencil_i18n::tr!("error.no_gpu_adapter", detail = .0.as_str()))]
	Adapter(String),
	/// The adapter refused a device.
	#[error("{}", stencil_i18n::tr!("error.device_request_failed", detail = .0.as_str()))]
	Device(String),
	/// The `CAMetalLayer`, window or canvas could not back a surface.
	#[error("{}", stencil_i18n::tr!("error.surface_creation_failed", detail = .0.as_str()))]
	CreateSurface(String),
	/// The surface offers neither [`Format::Bgra8`] nor [`Format::Rgba8`].
	#[error("{}", stencil_i18n::tr!("error.surface_supports_no_8_bit_non_srgb_format"))]
	NoSurfaceFormat,
	/// The GPU ran out of memory.
	#[error("{}", stencil_i18n::tr!("error.out_of_gpu_memory", detail = .0.as_str()))]
	OutOfMemory(String),
	/// The GPU or its driver refused the work: a shader that does not
	/// compile, a resource it cannot make, a lost device.
	#[error("{}", stencil_i18n::tr!("error.gpu_error", detail = .0.as_str()))]
	Gpu(String),
}

#[cfg(test)]
mod tests {
	use super::{AdapterInfo, AdapterKind, Api, Caps};

	#[test]
	fn sample_counts_stop_at_what_is_wanted_and_offered() {
		let counts = (1 << 1) | (1 << 2) | (1 << 4);
		assert_eq!(Caps::samples_up_to(counts, 8), 4);
		assert_eq!(Caps::samples_up_to(counts, 3), 2);
		assert_eq!(Caps::samples_up_to(counts, 1), 1);
		assert_eq!(Caps::samples_up_to(1 << 1, 8), 1);
	}

	#[test]
	fn adreno_compact_pipelines_exclude_direct3d11() {
		let info = |api| AdapterInfo {
			name: "Qualcomm(R) Adreno(TM) GPU".into(),
			vendor: 0x5143,
			device_id: None,
			pci_address: None,
			kind: AdapterKind::Integrated,
			api,
			driver: String::new(),
			low_power: false,
			headless: false,
		};
		assert!(!info(Api::Direct3D11).uses_compact_pipelines());
		assert!(info(Api::Vulkan).uses_compact_pipelines());
		assert!(info(Api::OpenGlEs).uses_compact_pipelines());
	}
}
