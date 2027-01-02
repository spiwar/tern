//! What a graphics API implements to draw for gfx: [`Backend`] and the
//! traits of its device, command recorder, stream, surface and stopwatch.
//!
//! A backend is the thinnest correct mapping of these calls onto its API.
//! It validates nothing: the front ([`crate::gpu`]) hands it only live
//! resources, complete draw state and rectangles inside their targets, and
//! turns every `Err` it returns into a logged fault and a resource whose
//! uses are skipped. It never panics on what a driver answers. What it
//! learns of only later (an error flag read at submission, a command buffer
//! the GPU did not run, a device removed) it raises on the device's
//! [`Faults`].
//!
//! # Conventions
//!
//! Every backend shows the same pixels for the same calls, in WebGPU's
//! conventions:
//!
//! - Texel (0, 0) is a texture's top-left; so are viewport, scissor and
//!   `@builtin(position)` origins, with pixel centers at half-integers.
//! - Clip space is y-up with depth 0 (near) to 1; front faces wind
//!   counterclockwise.
//! - `@builtin(vertex_index)` and `@builtin(instance_index)` count from the
//!   draw's first vertex and first instance, not from 0.
//! - Shaders are WGSL. A pipeline's layout names every resource its entry
//!   points declare: `@group(g) @binding(b)` is the entry of `groups[g]` whose
//!   [`Entry::binding`](super::Entry::binding) is `b`. Buffer bindings hold
//!   what the Rust side wrote, byte for byte, in WGSL's layout.
//! - An array, vector or matrix index out of range never faults: it reads the
//!   last element (naga's `Restrict` policy), as it did under wgpu. Loops are
//!   bounded the same way (`force_loop_bounding`).
//! - Labels are for GPU debuggers: release builds drop them rather than make a
//!   native string per object and pass.
//!
//! # Threads
//!
//! Off wasm32 a device and every resource are [`Send`] and [`Sync`]:
//! resources are created, written and dropped from any thread, several at
//! once. A recorder, a stream and a drawable are [`Send`]: one thread at a
//! time owns each, and hands it on. The frame's planning threads each record
//! into a recorder of their own while another thread submits an earlier
//! frame. On wasm32 everything stays on the page's thread.
//!
//! # Lifetimes
//!
//! Handles are reference-counted: dropping the last one frees the resource
//! once no submitted work reads it. Recorded commands keep what they name
//! alive until they ran.

use std::{fmt::Debug, future::Future, ops::Range, pin::Pin, sync::Arc};

use stencil_math::Rect;

use super::{
	faults::Faults,
	types::{
		Acquired, AdapterInfo, Bind, BufferDesc, BufferUses, Caps, Error, Handles, InstanceDesc, Lap,
		LayoutDesc, PassDesc, PipelineDesc, SamplerDesc, SurfaceCaps, SurfaceConfig, SurfaceTarget,
		TextureCopy, TextureDesc, TextureWrite,
	},
};

/// [`Send`] and [`Sync`] wherever threads share the GPU: everywhere but
/// wasm32, whose WebGPU objects belong to the page's thread.
#[cfg(native)]
pub trait Threaded: Send + Sync {}
#[cfg(native)]
impl<T: Send + Sync + ?Sized> Threaded for T {}

/// [`Send`] and [`Sync`] wherever threads share the GPU: everywhere but
/// wasm32, whose WebGPU objects belong to the page's thread.
#[cfg(wasm)]
pub trait Threaded {}
#[cfg(wasm)]
impl<T: ?Sized> Threaded for T {}

/// [`Send`] wherever threads share the GPU: what one thread at a time owns
/// and hands to another (a recorder, a stream, a drawable).
#[cfg(native)]
pub trait Sendable: Send {}
#[cfg(native)]
impl<T: Send + ?Sized> Sendable for T {}

/// [`Send`] wherever threads share the GPU: what one thread at a time owns
/// and hands to another (a recorder, a stream, a drawable).
#[cfg(wasm)]
pub trait Sendable {}
#[cfg(wasm)]
impl<T: ?Sized> Sendable for T {}

/// The answer to a request the browser resolves later; ready at once off
/// wasm32, where it is [`Send`].
#[cfg(native)]
pub type Wait<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
/// The answer to a request the browser resolves later; ready at once off
/// wasm32.
#[cfg(wasm)]
pub type Wait<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// A reference-counted GPU resource: cloning shares it.
pub trait Resource: Clone + Threaded + Debug + 'static {}
impl<T: Clone + Threaded + Debug + 'static> Resource for T {}

/// A graphics API gfx draws through: a marker type naming it.
pub trait Backend:
	Handles<
		Texture: Resource,
		Sampler: Resource,
		Buffer: Resource,
		Stream: Stream,
		Shader: Resource,
		Layout: Resource,
		Stopwatch: Stopwatch,
	> + Copy
	+ Debug
	+ 'static
{
	/// A device it can open.
	type Adapter: Adapter<Self>;
	/// An open device.
	type Device: Device<Self>;
	/// A render pipeline.
	type Pipeline: Resource;
	/// The resources of one group of a layout, bound together.
	type Bindings: Resource;
	/// A recorder of commands.
	type Commands: Commands<Self>;
	/// A window's presentation target.
	type Surface: Surface<Self>;
	/// One frame of a surface, to render into and present.
	type Drawable: Drawable<Self>;

	/// The adapters that run the renderer, the system's preferred one
	/// first, CPU rasterizers (WARP, lavapipe, llvmpipe) included: those
	/// offering every capability the contract uses (read-only storage
	/// buffers in the vertex and fragment stages, three per pipeline in
	/// each; [`Caps::fragment_storage`] is how many the fragment stage
	/// reads). None when the API is missing from the machine.
	fn adapters(desc: InstanceDesc) -> Wait<'static, Vec<Self::Adapter>>;
}

/// A device a backend can open.
pub trait Adapter<B: Backend>: Threaded + Debug + 'static {
	/// What it is.
	fn info(&self) -> &AdapterInfo;

	/// Opens it; the device raises on `faults` what it learns of outside a
	/// call that can return it.
	///
	/// # Errors
	/// [`Error::Device`] when the driver refuses: the caller tries the next
	/// adapter.
	fn open(&self, faults: Arc<Faults>) -> Wait<'_, Result<B::Device, Error>>;
}

/// An open device: creates resources, takes writes and submissions.
///
/// Creation fails with [`Error::OutOfMemory`] when the GPU has no room and
/// [`Error::Gpu`] for anything else the driver refuses.
pub trait Device<B: Backend>: Threaded + Debug + 'static {
	/// What the device can do.
	fn caps(&self) -> Caps;

	/// A texture of undefined contents.
	fn texture(&self, desc: &TextureDesc<'_>) -> Result<B::Texture, Error>;

	/// A sampler.
	fn sampler(&self, desc: &SamplerDesc<'_>) -> Result<B::Sampler, Error>;

	/// A buffer holding `contents` (as long as the buffer), else zeros.
	fn buffer(&self, desc: &BufferDesc<'_>, contents: Option<&[u8]>) -> Result<B::Buffer, Error>;

	/// A stream of `size` bytes bound as `uses`:
	/// [`BufferUses::UNIFORM`] or [`BufferUses::STORAGE`].
	fn stream(&self, label: &str, size: u64, uses: BufferUses) -> Result<B::Stream, Error>;

	/// A module from WGSL source. Translation may wait for the pipelines
	/// that use it; an error then comes from [`Self::pipeline`].
	fn shader(&self, label: &str, wgsl: &str) -> Result<B::Shader, Error>;

	/// A binding layout.
	fn layout(&self, desc: &LayoutDesc<'_>) -> Result<B::Layout, Error>;

	/// [`Self::prefetch_pipeline`] starts compiles ahead: batches call it
	/// only where it does, sparing the others a pass for nothing.
	const PREFETCHES: bool = false;

	/// Starts compiling what [`Self::pipeline`] of `desc` needs, so a
	/// batch's compiles run at once and its builds find them done or in
	/// flight. Where [`Self::PREFETCHES`], a batch calls it for every
	/// pipeline before building any: from several threads at once where
	/// [`Caps::parallel_pipelines`], else in turn on the caller, so there it
	/// must not wait for the compiles it starts. Does nothing where compiles
	/// cannot start ahead.
	fn prefetch_pipeline(&self, desc: &PipelineDesc<'_, B>) {
		let _ = desc;
	}

	/// A render pipeline, compiled before it returns. Called from several
	/// threads at once where [`Caps::parallel_pipelines`].
	fn pipeline(&self, desc: &PipelineDesc<'_, B>) -> Result<B::Pipeline, Error>;

	/// Builds an optional effect before planning a pass that would discard
	/// its input. Backends that defer shader linking must finish it here.
	fn effect_pipeline(&self, desc: &PipelineDesc<'_, B>) -> Result<B::Pipeline, Error> {
		self.pipeline(desc)
	}

	/// The resources of `layout`'s group `group`: one of `binds` per entry,
	/// in the entries' order. They bind to any group, of any layout, whose
	/// entries equal that group's.
	fn bindings(
		&self,
		layout: &B::Layout,
		group: u32,
		binds: &[Bind<'_, B>],
	) -> Result<B::Bindings, Error>;

	/// Writes `texels` into `to` of `texture`
	/// ([`Uses::COPY_DST`](super::Uses::COPY_DST)). Work submitted before
	/// sees the old texels, work submitted after the new ones.
	fn write_texture(
		&self,
		texture: &B::Texture,
		to: &TextureWrite,
		texels: &[u8],
	) -> Result<(), Error>;

	/// Writes `bytes` into `buffer` from `offset`, both multiples of 4 (the
	/// rule of WebGPU's `writeBuffer` and of Metal's buffer copies). Work
	/// submitted before sees the old bytes, work submitted after the new
	/// ones.
	fn write_buffer(&self, buffer: &B::Buffer, offset: u64, bytes: &[u8]) -> Result<(), Error>;

	/// A recorder.
	fn commands(&self) -> Result<B::Commands, Error>;

	/// Hands the GPU `commands` (possibly none) to run in order, after
	/// everything submitted and written before, then presents `present`,
	/// which they rendered into. Returns without waiting for the GPU; a
	/// present may wait for the display where the surface's pacing says so.
	fn submit(
		&self,
		commands: impl IntoIterator<Item = B::Commands>,
		present: Option<B::Drawable>,
	) -> Result<(), Error>;

	/// The texels of `rect` (`[x, y, width, height]`) of mip 0 of `texture`
	/// ([`Uses::COPY_SRC`](super::Uses::COPY_SRC), single-sample, not an
	/// array), row after row without padding, once the GPU ran everything
	/// submitted: blocks until then.
	#[cfg(native)]
	fn read_texture(&self, texture: &B::Texture, rect: [u32; 4]) -> Result<Vec<u8>, Error>;

	/// A stopwatch of `laps` laps; `None` where passes cannot write
	/// timestamps ([`Caps::timestamps`]).
	fn stopwatch(&self, laps: u32) -> Option<B::Stopwatch>;

	/// A queue handle for a background worker, on the same logical device.
	/// Its resources and bindings are interchangeable with the original's.
	/// Called on the worker; `None` uses the caller's existing queue.
	#[cfg(native)]
	fn background(&self) -> Option<Self>
	where
		Self: Sized,
	{
		None
	}

	/// Waits for the worker's submissions through this point. A shared
	/// queue must let foreground threads submit while the GPU runs.
	#[cfg(native)]
	fn finish_background(&self) {
		self.wait();
	}

	/// Releases resources held by completed submissions without waiting for
	/// the GPU. Only needed where completion is polled rather than automatic.
	#[cfg(native)]
	fn retire_completed(&self) {}

	/// The serial of the last submission, counting from 1 in the order they
	/// were made (0: none yet, or the backend counts none because no write
	/// waits for the GPU).
	fn committed(&self) -> u64 {
		0
	}

	/// The highest serial ([`Self::committed`]) up to which the GPU ran every
	/// submission. Never blocks.
	fn completed(&self) -> u64 {
		0
	}

	/// Blocks until the GPU ran everything submitted; every stopwatch lap
	/// that work stamped answers [`Lap::Done`] or [`Lap::Lost`] from then
	/// on.
	#[cfg(native)]
	fn wait(&self);

	/// Blocks the caller until no pipeline was built for a moment, then
	/// keeps what the driver compiled for the next launch, where the backend
	/// keeps it itself rather than as each pipeline compiles.
	#[cfg(native)]
	fn keep_pipelines(&self) {}

	/// Whether the device is known to be gone: its driver removed or reset
	/// it. Every call still returns, doing nothing. The UI thread asks every
	/// frame: never waits for the driver.
	fn lost(&self) -> bool;

	/// Why the system removed the device, where the API says.
	fn lost_reason(&self) -> Option<String> {
		None
	}

	/// Submissions that hung the GPU so far, where the API tells.
	fn hangs(&self) -> u64 {
		0
	}

	/// Submissions the GPU did not run so far, hangs included, where the
	/// API tells: what they were to write is missing.
	fn failures(&self) -> u64 {
		0
	}

	/// Bytes of GPU memory the device holds for this process, where the
	/// API tells.
	fn allocated(&self) -> Option<u64> {
		None
	}

	/// A surface presenting to `target`.
	///
	/// # Safety
	/// `target` names a live native object that outlives the surface.
	///
	/// # Errors
	/// [`Error::CreateSurface`].
	unsafe fn surface(&self, target: SurfaceTarget) -> Result<B::Surface, Error>;
}

/// A recorder of commands, run by the GPU once
/// [submitted](Device::submit). Recording touches no state another thread
/// sees. Dropped unsubmitted, it does nothing.
///
/// Draw state lasts for one pass: each begins with no pipeline, bindings or
/// buffers, a viewport over the whole attachment and a scissor over its
/// [`PassDesc::area`]. Within a pass the front sets a pipeline before it
/// binds groups or draws, binds every group the pipeline reads before a
/// draw, and binds them all again after a pipeline of another layout.
/// Vertex and index buffers stay set across pipelines.
pub trait Commands<B: Backend>: Sendable + Debug + 'static {
	/// Begins a pass; nothing but pass state and draws follows until
	/// [`Self::end_pass`].
	fn begin_pass(&mut self, desc: &PassDesc<'_, B>);

	/// Ends the pass: resolves, stores or discards as it was begun.
	fn end_pass(&mut self);

	/// Maps clip space onto `rect` (`[x, y, width, height]`, device px).
	fn viewport(&mut self, rect: Rect);

	/// Limits draws to `rect` (`[x, y, width, height]`): never empty, inside
	/// the attachment and the pass's area.
	fn scissor(&mut self, rect: [u32; 4]);

	/// Draws with `pipeline` from here on.
	fn pipeline(&mut self, pipeline: &B::Pipeline);

	/// Binds group `group` of the current pipeline's layout, whose entries
	/// equal those `bindings` were made for; `offsets` has one byte offset
	/// per [dynamic](super::EntryKind::Uniform) entry, in the entries'
	/// order, each a multiple of [`UNIFORM_ALIGN`](super::UNIFORM_ALIGN). A
	/// stream binding reads what the stream holds now.
	fn bind(&mut self, group: u32, bindings: &B::Bindings, offsets: &[u32]);

	/// Reads vertex slot `slot` from `buffer`, `offset` bytes in.
	fn vertices(&mut self, slot: u32, buffer: &B::Buffer, offset: u64);

	/// Reads 32-bit indices from `buffer`, `offset` bytes in.
	fn indices(&mut self, buffer: &B::Buffer, offset: u64);

	/// Draws `vertices` once per instance of `instances`; neither is empty.
	fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>);

	/// Draws the vertices `indices` name, each plus `base_vertex`, once per
	/// instance of `instances`; neither range is empty.
	fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>);

	/// Copies texels between textures; outside passes.
	fn copy(&mut self, copy: &TextureCopy<'_, B>);
}

/// A buffer rewritten whole before the frames that read it: per-frame
/// instance, uniform and lookup data.
///
/// The memory a write fills is the fastest the API offers for data written
/// once and read by the GPU the same frame (memory the GPU reads in place,
/// a renamed buffer, the queue's own staging). Writes normally proceed
/// without waiting for the GPU and never disturb submitted work.
pub trait Stream: Sendable + Debug + 'static {
	/// Replaces its contents: `fill` writes the first `len` bytes into
	/// memory that may not be read back, and the rest is undefined. Passes
	/// that [bind](Commands::bind) it afterwards read the new contents, in
	/// this frame and in later ones until the next write (a canvas that
	/// replays its last plan binds its streams again without writing them).
	/// Every recorder that bound it before was [submitted](Device::submit)
	/// or dropped by now, and what was submitted still reads the contents
	/// it bound. A synchronous failure is returned, even if `fill` has
	/// already run; errors discovered later are raised on the device's faults.
	fn write(&mut self, len: u64, fill: impl FnOnce(&mut [u8])) -> Result<(), Error>;
}

/// GPU timestamps of pass boundaries, a pair per lap
/// ([`Stamp`](super::Stamp)).
pub trait Stopwatch: Clone + Threaded + Debug + 'static {
	/// How long `lap` took: from the last begin stamp the GPU ran to the
	/// last end stamp it ran, which may come from different submissions.
	/// [`Lap::Running`] while a submitted stamp of it has not run. Never
	/// blocks.
	fn lap(&self, lap: u32) -> Lap;
}

/// A window's presentation target.
pub trait Surface<B: Backend>: Debug + 'static {
	/// What it offers.
	fn caps(&self) -> SurfaceCaps;

	/// Sets it up, replacing an earlier setup once no drawable of it is
	/// out. Asking for a drawable never waits longer than a second
	/// afterwards. A backend whose device another thread keeps busy, or whose
	/// earlier present stalls, may answer before the setup is done: until then
	/// [`Self::buffer_free`] is false and [`Self::acquire`] times out, and if
	/// the setup fails the surface is outdated.
	///
	/// # Errors
	/// [`Error::OutOfMemory`] or [`Error::Gpu`]: it stays unconfigured.
	fn configure(&mut self, config: &SurfaceConfig) -> Result<(), Error>;

	/// Whether to start painting a window frame. A backend that knows all
	/// its slots are occupied can defer work before any uploads are queued.
	fn buffer_free(&self) -> bool {
		true
	}

	/// The next drawable of the configured surface.
	fn acquire(&mut self) -> Acquired<B::Drawable>;
}

/// One frame of a surface: a texture ([`Uses::TARGET`](super::Uses::TARGET))
/// to render into, shown by [`Device::submit`]. Dropped unpresented, it goes
/// back to its surface where the API allows.
pub trait Drawable<B: Backend>: Sendable + Debug + 'static {
	/// What to render into, in the surface's format and size.
	fn texture(&self) -> B::Texture;

	/// Records the top-left surface-pixel regions `[x, y, w, h]` that may
	/// differ from the last presented frame (`None`: unknown or full surface).
	/// Backends that do not use presentation damage ignore it.
	fn set_damage(&mut self, _damage: Option<Vec<[u32; 4]>>) {}
}
