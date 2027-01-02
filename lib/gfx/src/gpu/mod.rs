//! gfx's own GPU layer: what the renderer needs of a graphics API and
//! nothing else, on the system's own libraries.
//!
//! [`Device`] makes resources and takes submissions; [`Commands`] records
//! passes and copies for it; [`Surface`] hands out the [`Drawable`]s frames
//! are presented in. Each target draws through one API, [`Native`]: Metal
//! on Apple systems, Direct3D 11, Vulkan or OpenGL on Windows, Vulkan or
//! OpenGL on Linux and Android (picked per adapter, [`Either`]) and WebGPU
//! in the browser. Each implements [`backend::Backend`], whose module
//! states the conventions all of them share. Shaders are WGSL everywhere,
//! translated by naga off the web ([`shader`]).
//!
//! A backend lists the adapters with what every pipeline of the renderer
//! needs: among it, three read-only storage arrays in the vertex and in
//! the fragment stage. What a device offers beyond that is in its
//! [`Caps`], such as a fourth storage array in the fragment stage
//! ([`Caps::fragment_storage`]), which the renderer does without where
//! there is none.
//!
//! # Shape
//!
//! The layer follows the renderer's frame rather than any one API:
//!
//! - **Recording is the encoding.** A [`Commands`] writes the API's own command
//!   buffer as it records, on whichever thread plans the canvas, so nothing is
//!   replayed at submission. (OpenGL and Direct3D 11, whose contexts belong to
//!   one thread, replay a list of their own.)
//! - **Per-frame data goes through a [`Stream`]**: a buffer rewritten whole
//!   each frame into memory the GPU reads in place. No staging buffer, copy
//!   command or map callback sits between a canvas's arrays and its passes.
//! - **Bindings are made once.** A [`Bindings`] holds a group's resources as
//!   the API binds them (a descriptor set, a bind group, a list of slots) and
//!   serves every layout with an equal group, so a target has one for all the
//!   pipelines that sample it. A [`Pass`] tells the backend of a group only
//!   when a draw needs it.
//! - **A pass says everything a tile-based GPU needs**: what it loads, whether
//!   it keeps its samples or only resolves them, the only area it touches
//!   ([`PassDesc::area`]), and which attachments never need memory
//!   ([`Uses::TRANSIENT`]).
//! - **Presenting is part of submitting** ([`Device::submit`]), so a backend
//!   schedules the present with the commands that drew the frame.
//! - **Pipelines build in batches** ([`Device::pipelines`]), in parallel where
//!   the API compiles them on the CPU.
//! - **Timing asks no questions of the API's readback**: a [`Stopwatch`] lap is
//!   polled for its milliseconds.
//!
//! # Failures
//!
//! Nothing here returns an error mid-frame or panics on one. A resource the
//! GPU could not make (out of memory, a shader its compiler rejects) is
//! *void*: it logs once ([`Faults`]), and every pass that would render into
//! it, every draw that would read it and every write to it is skipped. The
//! frame goes on without it. [`crate::ErrorScope`] collects the faults of a
//! stretch of work (a window's setup) for a caller that would rather give
//! that work up.
//!
//! The checks a backend relies on live here too: scissors are limited to
//! their pass's area and empty ones draw nothing, draws lacking a pipeline,
//! a binding or a vertex buffer are dropped, and debug builds assert what
//! would be a bug in the renderer rather than a failure of the machine.

pub mod backend;
#[cfg(any(
	target_os = "linux",
	target_os = "android",
	windows,
	target_os = "macos",
	target_os = "ios"
))]
pub mod cache;
#[cfg(any(target_os = "linux", target_os = "android", windows, test))]
mod either;
mod faults;
#[cfg(any(
	target_os = "linux",
	target_os = "android",
	windows,
	target_os = "macos",
	target_os = "ios"
))]
mod kept;
#[cfg(any(target_os = "linux", test))]
mod present_watch;
#[cfg(target_os = "linux")]
pub(crate) use present_watch::presenting;
#[cfg(target_os = "linux")]
pub use present_watch::watch_presents;
#[cfg(native)]
pub mod shader;
#[cfg(test)]
mod trace;
mod types;

#[cfg(windows)]
pub mod d3d11;
#[cfg(any(target_os = "linux", target_os = "android", windows))]
pub mod gl;
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub mod metal;
#[cfg(any(target_os = "linux", target_os = "android", windows))]
pub mod vulkan;
#[cfg(wasm)]
pub mod webgpu;

use std::{
	fmt,
	marker::PhantomData,
	ops::Range,
	sync::{
		Arc,
		atomic::{AtomicU32, Ordering},
	},
};

use backend::{
	Adapter as _, Backend, Commands as _, Device as _, Drawable as _, Stopwatch as _, Stream as _,
	Surface as _,
};
use parking_lot::Mutex;
use stencil_hash::HashMap;
use stencil_math::Rect;

#[cfg(any(target_os = "linux", target_os = "android", windows, test))]
pub use self::either::{Draws, Either, Pairable};
#[cfg(target_os = "linux")]
pub use self::types::NativeDisplay;
pub use self::{
	backend::{Sendable, Threaded},
	faults::Faults,
	types::{
		Acquired, AdapterInfo, AdapterKind, Address, Api, Attribute, Blend, BufferDesc, BufferUses,
		Caps, Compare, Cull, DepthState, Entry, EntryKind, Error, Factor, Filter, Format, Handles,
		InstanceDesc, Lap, LayoutDesc, Load, MAX_DYNAMIC, MAX_GROUPS, MAX_VERTEX_BUFFERS, Pacing,
		PciAddress, SamplerDesc, Stages, Step, Store, SurfaceCaps, SurfaceConfig, SurfaceTarget,
		TextureDesc, TextureWrite, Topology, UNIFORM_ALIGN, Uses, VertexFormat, VertexLayout,
	},
};

/// The backend of this target: Metal.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub type Native = metal::Metal;
/// The backends of this target: Direct3D 11, then Vulkan, then OpenGL, each
/// listed only where those before list no adapter that runs the renderer,
/// unless `STENCIL_GPU_API` names the ones to list.
#[cfg(windows)]
pub type Native = Either<d3d11::Direct3D11, Either<vulkan::Vulkan, gl::Gl>>;
/// The backends of this target: Vulkan, and OpenGL where an adapter draws
/// better with it or has no Vulkan driver.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub type Native = Either<vulkan::Vulkan, gl::Gl>;
/// The backend of this target: the browser's WebGPU.
#[cfg(wasm)]
pub type Native = webgpu::WebGpu;

/// The handles gfx holds, as descriptors name them ([`Handles`]).
#[derive(Clone, Copy, Debug)]
pub struct Front<B: Backend = Native>(PhantomData<B>);

impl<B: Backend> Handles for Front<B> {
	type Buffer = Buffer<B>;
	type Layout = Layout<B>;
	type Sampler = Sampler<B>;
	type Shader = Shader<B>;
	type Stopwatch = Stopwatch<B>;
	type Stream = Stream<B>;
	type Texture = Texture<B>;
}

/// A render pipeline to create ([`Device::pipeline`]).
pub type PipelineDesc<'a, B = Native> = types::PipelineDesc<'a, Front<B>>;
/// A render pass to begin ([`Commands::pass`]).
pub type PassDesc<'a, B = Native> = types::PassDesc<'a, Front<B>>;
/// One resource of a group ([`Device::bindings`]).
pub type Bind<'a, B = Native> = types::Bind<'a, Front<B>>;
/// Timestamps a pass writes into a [`Stopwatch`].
pub type Stamp<'a, B = Native> = types::Stamp<'a, Front<B>>;
/// A texel copy between textures ([`Commands::copy`]).
pub type TextureCopy<'a, B = Native> = types::TextureCopy<'a, Front<B>>;

/// A device a backend can open ([`Adapter::list`]).
#[derive(Debug)]
pub struct Adapter<B: Backend = Native>(B::Adapter);

impl<B: Backend> Adapter<B> {
	/// The adapters that run the renderer, the system's preferred one
	/// first.
	#[cfg_attr(
		wasm,
		expect(clippy::future_not_send, reason = "WebGPU objects belong to the page's thread")
	)]
	pub async fn list(desc: InstanceDesc) -> Vec<Self> {
		B::adapters(desc).await.into_iter().map(Self).collect()
	}

	/// What it is.
	#[must_use]
	pub fn info(&self) -> &AdapterInfo {
		self.0.info()
	}

	/// Opens it.
	///
	/// # Errors
	/// [`Error::Device`] when the driver refuses a device.
	#[cfg_attr(
		wasm,
		expect(clippy::future_not_send, reason = "WebGPU objects belong to the page's thread")
	)]
	pub async fn open(&self) -> Result<Device<B>, Error> {
		let faults = Arc::<Faults>::default();
		let raw = self.0.open(Arc::clone(&faults)).await?;
		let caps = raw.caps();
		let core = Arc::new(Core {
			raw,
			caps,
			info: self.info().clone(),
			faults,
			layouts: Arc::new(Layouts { next: AtomicU32::new(1), shapes: Mutex::default() }),
		});
		Ok(Device(core))
	}
}

#[cfg(all(test, target_os = "linux"))]
impl Device {
	/// [`vulkan::Device::stall_frees`]; `None` on OpenGL.
	pub(crate) fn stall_frees(&self) -> Option<flume::Sender<()>> {
		match self.0.raw.either() {
			Either::A(device) => Some(device.stall_frees()),
			Either::B(_) => None,
		}
	}

	/// [`vulkan::Device::stall`]; whether the device is a Vulkan one.
	pub(crate) fn stall(&self, stalled: bool) -> bool {
		match self.0.raw.either() {
			Either::A(device) => {
				device.stall(stalled);
				true
			},
			Either::B(_) => false,
		}
	}
}

#[cfg(target_os = "linux")]
impl Adapter {
	/// The Vulkan adapters [`Self::list`] lists first.
	pub(crate) async fn list_vulkan(desc: InstanceDesc) -> Vec<Self> {
		<vulkan::Vulkan as Backend>::adapters(desc)
			.await
			.into_iter()
			.map(|adapter| Self(Either::A(adapter)))
			.collect()
	}

	/// The OpenGL adapters [`Self::list`] lists after the Vulkan ones.
	pub(crate) async fn list_gl(desc: InstanceDesc) -> Vec<Self> {
		<gl::Gl as Backend>::adapters(desc)
			.await
			.into_iter()
			.map(|adapter| Self(Either::B(adapter)))
			.collect()
	}
}

/// What every handle of a device shares.
#[derive(Debug)]
struct Core<B: Backend> {
	raw:     B::Device,
	caps:    Caps,
	info:    AdapterInfo,
	faults:  Arc<Faults>,
	layouts: Arc<Layouts>,
}

/// Layout and binding compatibility numbers belong to the logical device,
/// not the queue through which a layout happened to be created.
#[derive(Debug)]
struct Layouts {
	/// The next [`Layout::id`].
	next:   AtomicU32,
	/// Every distinct group of the layouts so far, with its number (from
	/// 1): groups of equal entries share one, and their bindings.
	shapes: Mutex<HashMap<Arc<[Entry]>, u32>>,
}

/// An open device. Cloning shares it.
#[derive(Debug)]
pub struct Device<B: Backend = Native>(Arc<Core<B>>);

impl<B: Backend> Clone for Device<B> {
	fn clone(&self) -> Self {
		Self(Arc::clone(&self.0))
	}
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
impl Device<Native> {
	/// Records an owned window command list without calling Metal encoders.
	pub(crate) fn recorded_commands(&self) -> Commands<Native> {
		Commands { raw: Some(self.0.raw.recorded_commands()), faults: Arc::clone(&self.0.faults) }
	}

	/// A sampled [`Format::Bgra8`] texture of `size` texels over `surface`'s,
	/// which it reads in place and never writes; void when the device cannot
	/// make it (raised as a fault).
	#[cfg(target_os = "macos")]
	pub(crate) fn iosurface_texture(
		&self,
		label: &str,
		surface: &objc2_io_surface::IOSurfaceRef,
		size: [u32; 2],
	) -> Texture<Native> {
		let [width, height] = size;
		let max = self.0.caps.max_texture_size;
		let raw = if (1..=max).contains(&width) && (1..=max).contains(&height) {
			self.made(self.0.raw.iosurface_texture(label, surface, size))
		} else {
			self.0.faults.raise(Error::Gpu(stencil_i18n::tr!(
				"error.texture_x_is_outside_the_device_s_limits",
				label = label.to_string(),
				width = width.to_string(),
				height = height.to_string()
			)));
			None
		};
		Texture { raw, format: Format::Bgra8, size, layers: None, samples: 1, uses: Uses::SAMPLED }
	}
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
impl Texture {
	/// Lets the system take its memory whenever it runs short (`volatile`),
	/// or keeps it from then on; no GPU work uses it meanwhile. Whether its
	/// texels are still there.
	pub(crate) fn set_volatile(&self, volatile: bool) -> bool {
		self
			.raw
			.as_ref()
			.is_none_or(|raw| metal::Device::set_volatile(raw, volatile))
	}

	/// Takes its memory as the system does from a volatile one.
	#[cfg(test)]
	pub(crate) fn purge(&self) {
		if let Some(raw) = &self.raw {
			metal::Device::purge(raw);
		}
	}
}

#[cfg(native)]
const fn readback_len<B: Backend>(texture: &Texture<B>, rect: [u32; 4]) -> usize {
	rect[2] as usize * rect[3] as usize * texture.format.texel_bytes() as usize
}
#[cfg(windows)]
impl Device<Native> {
	/// Wakes an idle window when Direct3D reports device removal. `wake`
	/// must only post to the host. Dropping it unsubscribes the window.
	pub fn on_d3d11_loss(&self, wake: &Arc<dyn Fn() + Send + Sync>) {
		if let Some(device) = self.0.raw.a() {
			device.on_loss(wake);
		}
	}

	/// Whether Direct3D stopped accepting work, without calling the driver.
	/// Its removal report is complete only once [`Self::lost_reason`] is set.
	#[must_use]
	pub fn d3d11_stopped(&self) -> bool {
		self.0.raw.a().is_some_and(d3d11::Device::gone)
	}
}

impl<B: Backend> Device<B> {
	/// The serial of the last submission, counting from 1 in the order they
	/// were made (0: none yet, or the backend counts none because no write
	/// waits for the GPU).
	pub(crate) fn committed(&self) -> u64 {
		self.0.raw.committed()
	}

	/// The highest serial ([`Self::committed`]) up to which every submission
	/// completed: the GPU runs nothing submitted by then any more. Never
	/// blocks.
	pub(crate) fn completed(&self) -> u64 {
		self.0.raw.completed()
	}

	/// Whether these handles share resources, even on different queues.
	pub(crate) fn same_device(&self, other: &Self) -> bool {
		Arc::ptr_eq(self.faults(), other.faults())
	}

	/// Projects the same logical device onto its worker queue where the
	/// backend has one.
	pub(crate) fn background(&self) -> Self {
		#[cfg(native)]
		if let Some(raw) = self.0.raw.background() {
			return Self(Arc::new(Core {
				raw,
				caps: self.0.caps,
				info: self.0.info.clone(),
				faults: Arc::clone(&self.0.faults),
				layouts: Arc::clone(&self.0.layouts),
			}));
		}
		self.clone()
	}

	/// What the device can do.
	#[must_use]
	pub fn caps(&self) -> &Caps {
		&self.0.caps
	}

	/// The adapter it was opened on.
	#[must_use]
	pub fn info(&self) -> &AdapterInfo {
		&self.0.info
	}

	/// What went wrong on it so far.
	#[must_use]
	pub fn faults(&self) -> &Arc<Faults> {
		&self.0.faults
	}

	/// `made`, or `None` with its error raised as a fault.
	fn made<T>(&self, made: Result<T, Error>) -> Option<T> {
		made.map_err(|error| self.0.faults.raise(error)).ok()
	}

	/// A texture of undefined contents; void when the GPU has no room for it
	/// or `desc` asks for more than the device makes.
	#[must_use]
	pub fn texture(&self, desc: &TextureDesc<'_>) -> Texture<B> {
		let [width, height] = desc.size;
		let max = self.0.caps.max_texture_size;
		let layers = desc.layers.unwrap_or(1);
		let sound = admit(
			&self.0.faults,
			desc.mips >= 1
				&& desc.samples >= 1
				&& (!desc.uses.contains(Uses::TRANSIENT)
					|| desc.uses == Uses::TARGET | Uses::TRANSIENT),
			format_args!(
				"texture {}: no mips or samples, or transient yet more than a target",
				desc.label
			),
		);
		let fits = (1..=max).contains(&width)
			&& (1..=max).contains(&height)
			&& (1..=self.0.caps.max_layers).contains(&layers);
		let raw = if !sound {
			None
		} else if fits {
			self.made(self.0.raw.texture(desc))
		} else {
			self.0.faults.raise(Error::Gpu(stencil_i18n::tr!(
				"error.texture_xx_is_outside_the_device_s_limits",
				detail = desc.label.to_string(),
				width = width.to_string(),
				height = height.to_string(),
				layers = layers.to_string()
			)));
			None
		};
		Texture {
			raw,
			format: desc.format,
			size: desc.size,
			layers: desc.layers,
			samples: desc.samples,
			uses: desc.uses,
		}
	}

	/// A sampler.
	#[must_use]
	pub fn sampler(&self, desc: &SamplerDesc<'_>) -> Sampler<B> {
		let anisotropy = desc.anisotropy.clamp(1, self.0.caps.max_anisotropy.max(1));
		Sampler { raw: self.made(self.0.raw.sampler(&SamplerDesc { anisotropy, ..*desc })) }
	}

	/// A buffer holding `contents` (as long as the buffer), else zeros.
	#[must_use]
	pub fn buffer(&self, desc: &BufferDesc<'_>, contents: Option<&[u8]>) -> Buffer<B> {
		let sound = admit(
			&self.0.faults,
			desc.size > 0
				&& contents.is_none_or(|c| c.len() as u64 == desc.size)
				&& (!desc.uses.contains(BufferUses::UNIFORM) || desc.uses == BufferUses::UNIFORM),
			format_args!(
				"buffer {}: empty, contents of another size, or uniform yet more",
				desc.label
			),
		);
		Buffer {
			raw:  sound
				.then(|| self.made(self.0.raw.buffer(desc, contents)))
				.flatten(),
			size: desc.size,
			uses: desc.uses,
		}
	}

	/// A stream of `size` bytes of per-frame data bound as `uses`: uniform
	/// blocks ([`BufferUses::UNIFORM`]) or storage arrays
	/// ([`BufferUses::STORAGE`]).
	#[must_use]
	pub fn stream(&self, label: &str, size: u64, uses: BufferUses) -> Stream<B> {
		let sound = admit(
			&self.0.faults,
			size > 0 && (uses == BufferUses::UNIFORM || uses == BufferUses::STORAGE),
			format_args!("stream {label}: empty, or neither uniform blocks nor storage arrays"),
		);
		Stream {
			raw: sound
				.then(|| self.made(self.0.raw.stream(label, size, uses)))
				.flatten(),
			size,
			uses,
			faults: Arc::clone(&self.0.faults),
		}
	}

	/// A module from WGSL source; void (and logged with the compiler's
	/// message) when it does not compile.
	#[must_use]
	pub fn shader(&self, label: &str, wgsl: &str) -> Shader<B> {
		Shader { raw: self.made(self.0.raw.shader(label, wgsl)) }
	}

	/// A shader for an effect the renderer can omit, without poisoning window
	/// setup.
	pub(crate) fn effect_shader(&self, label: &str, wgsl: &str) -> Shader<B> {
		Shader { raw: self.effect_made(label, self.0.raw.shader(label, wgsl)) }
	}

	fn effect_made<T>(&self, label: &str, made: Result<T, Error>) -> Option<T> {
		made
			.map_err(|error| {
				if matches!(error, Error::Gpu(_)) {
					tracing::error!(%label, %error, "disabled GPU effect");
				} else {
					self.0.faults.raise(error);
				}
			})
			.ok()
	}

	/// The number of the group of `entries`: the same for equal entries.
	fn shape(&self, entries: &[Entry]) -> (u32, Arc<[Entry]>) {
		let mut shapes = self.0.layouts.shapes.lock();
		if let Some((known, &id)) = shapes.get_key_value(entries) {
			return (id, Arc::clone(known));
		}
		let id = shapes.len() as u32 + 1;
		let entries: Arc<[Entry]> = entries.into();
		shapes.insert(Arc::clone(&entries), id);
		(id, entries)
	}

	/// A binding layout.
	#[must_use]
	pub fn layout(&self, desc: &LayoutDesc<'_>) -> Layout<B> {
		debug_assert!(desc.groups.len() <= MAX_GROUPS, "{}: too many groups", desc.label);
		let groups = desc
			.groups
			.iter()
			.map(|entries| {
				let (shape, entries) = self.shape(entries);
				debug_assert!(
					dynamic(&entries) <= MAX_DYNAMIC,
					"{}: too many dynamic entries",
					desc.label
				);
				Group { shape, entries }
			})
			.collect();
		Layout {
			raw: self.made(self.0.raw.layout(desc)),
			id: self.0.layouts.next.fetch_add(1, Ordering::Relaxed),
			groups,
		}
	}

	/// The raw descriptor of `desc`, unless something it names is void.
	fn raw_pipeline<'a>(desc: &PipelineDesc<'a, B>) -> Option<types::PipelineDesc<'a, B>> {
		Some(types::PipelineDesc {
			label:             desc.label,
			layout:            desc.layout.raw.as_ref()?,
			shader:            desc.shader.raw.as_ref()?,
			vertex:            desc.vertex,
			fragment:          desc.fragment,
			constants:         desc.constants,
			buffers:           desc.buffers,
			topology:          desc.topology,
			cull:              desc.cull,
			format:            desc.format,
			blend:             desc.blend,
			depth:             desc.depth,
			samples:           desc.samples,
			alpha_to_coverage: desc.alpha_to_coverage,
		})
	}

	/// Starts compiling `desc` on backends that support ahead-of-time prefetch
	/// without waiting for it to finish.
	#[cfg(native)]
	pub fn prefetch_pipeline(&self, desc: &PipelineDesc<'_, B>) {
		if <B::Device as backend::Device<B>>::PREFETCHES
			&& desc.buffers.len() <= MAX_VERTEX_BUFFERS
			&& let Some(raw) = Self::raw_pipeline(desc)
		{
			self.0.raw.prefetch_pipeline(&raw);
		}
	}

	/// A render pipeline, compiled before this returns; void when its
	/// module or layout is, or the driver rejects it.
	#[must_use]
	pub fn pipeline(&self, desc: &PipelineDesc<'_, B>) -> Pipeline<B> {
		self.build_pipeline(desc, false)
	}

	/// A pipeline for an effect the renderer can omit.
	pub(crate) fn effect_pipeline(&self, desc: &PipelineDesc<'_, B>) -> Pipeline<B> {
		self.build_pipeline(desc, true)
	}

	fn build_pipeline(&self, desc: &PipelineDesc<'_, B>, optional: bool) -> Pipeline<B> {
		let _span =
			tracing::debug_span!("pipeline", label = desc.label, samples = desc.samples).entered();
		let sound = admit(
			&self.0.faults,
			desc.buffers.len() <= MAX_VERTEX_BUFFERS,
			format_args!("pipeline {}: too many vertex buffers", desc.label),
		);
		let raw = Self::raw_pipeline(desc).filter(|_| sound).and_then(|raw| {
			if optional {
				self.effect_made(desc.label, self.0.raw.effect_pipeline(&raw))
			} else {
				self.made(self.0.raw.pipeline(&raw))
			}
		});
		let mut shapes = [0; MAX_GROUPS];
		for (shape, group) in shapes.iter_mut().zip(&*desc.layout.groups) {
			*shape = group.shape;
		}
		Pipeline {
			raw,
			#[cfg(all(test, windows))]
			serial: PIPELINE_SERIAL.fetch_add(1, Ordering::Relaxed),
			layout: desc.layout.id,
			shapes,
			buffers: mask(desc.buffers.len()),
			format: desc.format,
			samples: desc.samples,
			depth: desc.depth.is_some(),
		}
	}

	/// The pipelines `descs` describe. Where the backend starts compiles
	/// ahead ([`backend::Device::PREFETCHES`]), every compile the batch needs
	/// is under way before any pipeline is built, so the API's compiler
	/// rather than the build order bounds how many run. Then built at once
	/// where the API compiles them on the CPU (Direct3D compiles HLSL for
	/// seconds; one after another they held back a window's first frame by
	/// their sum): the caller builds alongside the interactive pool. In turn
	/// where building at once would only make them wait for each other.
	#[must_use]
	pub fn pipelines<const N: usize>(&self, descs: [PipelineDesc<'_, B>; N]) -> [Pipeline<B>; N] {
		let mut built = [const { None }; N];
		self.pipelines_into(&descs, &mut built);
		built.map(|built| built.expect("a pipeline per description"))
	}

	/// [`Self::pipelines`] of a number known only at run time, each into its
	/// slot of `built`.
	pub fn pipelines_into(&self, descs: &[PipelineDesc<'_, B>], built: &mut [Option<Pipeline<B>>]) {
		debug_assert_eq!(descs.len(), built.len());
		#[cfg(native)]
		{
			use stencil_thread::Qos;

			let parallel = self.0.caps.parallel_pipelines && descs.len() > 1;
			if <B::Device as backend::Device<B>>::PREFETCHES && descs.len() > 1 {
				let prefetch = |desc: &PipelineDesc<'_, B>| {
					if desc.buffers.len() <= MAX_VERTEX_BUFFERS
						&& let Some(raw) = Self::raw_pipeline(desc)
					{
						self.0.raw.prefetch_pipeline(&raw);
					}
				};
				if parallel {
					stencil_thread::fan_out(Qos::Interactive, descs, prefetch);
				} else {
					descs.iter().for_each(prefetch);
				}
			}
			if parallel {
				stencil_thread::fan_out(
					Qos::Interactive,
					built.iter_mut().zip(descs),
					|(slot, desc)| {
						*slot = Some(self.pipeline(desc));
					},
				);
				return;
			}
		}
		for (slot, desc) in built.iter_mut().zip(descs) {
			*slot = Some(self.pipeline(desc));
		}
	}

	/// The resources of `layout`'s group `group`: one of `binds` per entry,
	/// in the entries' order. They bind to any group, of any layout, whose
	/// entries equal that group's. Void when any resource is.
	#[must_use]
	pub fn bindings(&self, layout: &Layout<B>, group: u32, binds: &[Bind<'_, B>]) -> Bindings<B> {
		let void = Bindings { raw: None, shape: 0, dynamic: 0, room: [0; MAX_DYNAMIC] };
		let Some(shape) = layout.groups.get(group as usize) else {
			admit(&self.0.faults, false, format_args!("bindings: the layout has no group {group}"));
			return void;
		};
		let sound = admit(
			&self.0.faults,
			shape.entries.len() == binds.len()
				&& shape
					.entries
					.iter()
					.zip(binds)
					.all(|(entry, bind)| fits(entry, bind)),
			format_args!("bindings: the binds of group {group} do not fit its entries"),
		);
		if !sound {
			return void;
		}
		let raw = layout.raw.as_ref().and_then(|raw_layout| {
			let raw_binds: Option<Vec<types::Bind<'_, B>>> = binds.iter().map(raw_bind).collect();
			self.made(self.0.raw.bindings(raw_layout, group, &raw_binds?))
		});
		// How far each dynamic entry's block can move within its buffer.
		let mut room = [0; MAX_DYNAMIC];
		let dynamics = shape.entries.iter().zip(binds).filter_map(|(entry, bind)| {
			let (
				EntryKind::Uniform { size: block, dynamic: true },
				types::Bind::Buffer { source, offset, .. },
			) = (entry.kind, bind)
			else {
				return None;
			};
			let end = offset + block.next_multiple_of(UNIFORM_ALIGN);
			Some(u32::try_from(source_of(source).0.saturating_sub(end)).unwrap_or(u32::MAX))
		});
		for (slot, most) in room.iter_mut().zip(dynamics) {
			*slot = most;
		}
		Bindings { raw, shape: shape.shape, dynamic: dynamic(&shape.entries) as u8, room }
	}

	/// Writes `texels` into `to` of `texture`: work submitted before sees the
	/// old texels, work submitted after the new ones.
	pub fn write_texture(&self, texture: &Texture<B>, to: &TextureWrite, texels: &[u8]) {
		let Some(raw) = &texture.raw else {
			return;
		};
		let [width, height] = to.size;
		if width == 0 || height == 0 {
			return;
		}
		let row = u64::from(width) * u64::from(texture.format.texel_bytes());
		let mip = |side: u32| side.checked_shr(to.mip).unwrap_or(0).max(1);
		let sound = admit(
			&self.0.faults,
			texture.uses.contains(Uses::COPY_DST)
				&& u64::from(to.stride) >= row
				&& texels.len() as u64 >= u64::from(height - 1) * u64::from(to.stride) + row
				&& to.at[0]
					.checked_add(width)
					.is_some_and(|end| end <= mip(texture.size[0]))
				&& to.at[1]
					.checked_add(height)
					.is_some_and(|end| end <= mip(texture.size[1]))
				&& to.layer < texture.layers.unwrap_or(1),
			format_args!("texture write: not made for it, too few texels, or outside the texture"),
		);
		if sound {
			self.made(self.0.raw.write_texture(raw, to, texels));
		}
	}

	/// Writes `bytes` into `buffer` from `offset`, both multiples of 4: work
	/// submitted before sees the old bytes, work submitted after the new
	/// ones.
	pub fn write_buffer(&self, buffer: &Buffer<B>, offset: u64, bytes: &[u8]) {
		let Some(raw) = &buffer.raw else {
			return;
		};
		if bytes.is_empty() {
			return;
		}
		let sound = admit(
			&self.0.faults,
			offset
				.checked_add(bytes.len() as u64)
				.is_some_and(|end| end <= buffer.size)
				&& offset.is_multiple_of(4)
				&& bytes.len().is_multiple_of(4),
			format_args!("buffer write: past the buffer, or not whole 4-byte words"),
		);
		if sound {
			self.made(self.0.raw.write_buffer(raw, offset, bytes));
		}
	}

	/// A recorder.
	#[must_use]
	pub fn commands(&self) -> Commands<B> {
		Commands { raw: self.made(self.0.raw.commands()), faults: Arc::clone(&self.0.faults) }
	}

	/// Hands the GPU `commands` to run in order, after everything submitted
	/// and written before, then presents `present`, which they rendered
	/// into. Returns without waiting for the GPU; a present may wait for
	/// the display where the surface's pacing says so.
	pub fn submit(
		&self,
		commands: impl IntoIterator<Item = Commands<B>>,
		present: Option<Drawable<B>>,
	) {
		let commands = commands.into_iter().filter_map(|c| c.raw);
		self.made(self.0.raw.submit(commands, present.map(|d| d.raw)));
	}

	/// The texels of `rect` (`[x, y, width, height]`) of `texture`, row after
	/// row without padding, once the GPU ran everything submitted: blocks
	/// until then. Zeros for a void texture or when the read fails.
	#[cfg(native)]
	#[must_use]
	pub fn read_texture(&self, texture: &Texture<B>, rect: [u32; 4]) -> Vec<u8> {
		self
			.try_read_texture(texture, rect)
			.unwrap_or_else(|| vec![0; readback_len(texture, rect)])
	}

	#[cfg(native)]
	pub(crate) fn try_read_texture(&self, texture: &Texture<B>, rect: [u32; 4]) -> Option<Vec<u8>> {
		let sound = admit(
			&self.0.faults,
			texture.uses.contains(Uses::COPY_SRC)
				&& rect[0]
					.checked_add(rect[2])
					.is_some_and(|end| end <= texture.size[0])
				&& rect[1]
					.checked_add(rect[3])
					.is_some_and(|end| end <= texture.size[1]),
			format_args!("texture read: not made for it, or outside the texture"),
		);
		texture
			.raw
			.as_ref()
			.filter(|_| sound)
			.and_then(|raw| self.made(self.0.raw.read_texture(raw, rect)))
			.filter(|texels| texels.len() == readback_len(texture, rect))
	}

	/// A stopwatch of `laps` laps; `None` where passes cannot write
	/// timestamps.
	#[must_use]
	pub fn stopwatch(&self, laps: u32) -> Option<Stopwatch<B>> {
		self.0.raw.stopwatch(laps).map(Stopwatch)
	}

	/// Releases completed submissions' resources without waiting for the GPU.
	#[cfg(native)]
	pub(crate) fn retire_completed(&self) {
		self.0.raw.retire_completed();
	}

	/// Blocks until the GPU ran everything submitted; the stopwatch laps
	/// that work stamped are read by then.
	#[cfg(native)]
	pub fn wait(&self) {
		self.0.raw.wait();
	}

	/// Once no pipeline was built for a moment (blocking the caller until
	/// then), keeps the compiled pipelines for the next launch where the
	/// backend would otherwise wait for a run of frames: a launch that shows
	/// a frame and idles keeps them too.
	#[cfg(native)]
	pub fn keep_pipelines(&self) {
		self.0.raw.keep_pipelines();
	}

	/// Blocks the background worker through its submitted work, without
	/// holding up foreground submissions. Does not wait for later frames.
	#[cfg(native)]
	pub fn finish_background(&self) {
		self.0.raw.finish_background();
	}

	/// Whether the device is known to be gone: its driver removed or reset it
	/// (a hang past the system's watchdog, a driver update or crash, the GPU
	/// going away). Nothing draws on it any more. Never waits for the driver.
	#[must_use]
	pub fn lost(&self) -> bool {
		self.0.raw.lost()
	}

	/// Why the system removed the device, where the API says.
	#[must_use]
	pub fn lost_reason(&self) -> Option<String> {
		self.0.raw.lost_reason()
	}

	/// Submissions that hung the GPU so far, where the API tells.
	#[must_use]
	pub fn hangs(&self) -> u64 {
		self.0.raw.hangs()
	}

	/// Submissions the GPU did not run so far, hangs included, where the
	/// API tells.
	#[must_use]
	pub fn failures(&self) -> u64 {
		self.0.raw.failures()
	}

	/// Bytes of GPU memory the device holds for this process, where the API
	/// tells.
	#[must_use]
	pub fn allocated(&self) -> Option<u64> {
		self.0.raw.allocated()
	}

	/// A surface presenting to `target`.
	///
	/// # Safety
	/// `target` names a live native object that outlives the surface.
	///
	/// # Errors
	/// [`Error::CreateSurface`] when the object cannot back one.
	pub unsafe fn surface(&self, target: SurfaceTarget) -> Result<Surface<B>, Error> {
		// SAFETY: the caller's contract is this function's.
		let raw = unsafe { self.0.raw.surface(target) }?;
		Ok(Surface { raw, config: None })
	}
}

/// A bit per item of `count` items.
const fn mask(count: usize) -> u8 {
	if count >= 8 {
		u8::MAX
	} else {
		(1 << count) - 1
	}
}

/// How many of `entries` are bound with a dynamic offset.
fn dynamic(entries: &[Entry]) -> usize {
	entries
		.iter()
		.filter(|entry| matches!(entry.kind, EntryKind::Uniform { dynamic: true, .. }))
		.count()
}

/// Whether a call's arguments keep the contract (`ok`). Backends index
/// memory and call drivers on the strength of these checks, so they hold in
/// every build: a broken promise fails loudly in debug builds and is
/// refused, raised as a fault, in release builds.
fn admit(faults: &Faults, ok: bool, what: fmt::Arguments<'_>) -> bool {
	if !ok {
		debug_assert!(false, "{what}");
		faults.raise(Error::Gpu(what.to_string()));
	}
	ok
}

/// Whether `bind` is what `entry` binds, within its buffer.
fn fits<B: Backend>(entry: &Entry, bind: &Bind<'_, B>) -> bool {
	match (entry.kind, bind) {
		(EntryKind::Uniform { size: block, .. }, types::Bind::Buffer { source, offset, size }) => {
			let (len, uses) = source_of(source);
			offset.is_multiple_of(UNIFORM_ALIGN)
				&& *size >= block
				&& uses == BufferUses::UNIFORM
				&& offset
					.checked_add(block.next_multiple_of(UNIFORM_ALIGN))
					.is_some_and(|end| end <= len)
		},
		(EntryKind::Storage, types::Bind::Buffer { source, offset, size }) => {
			let (len, uses) = source_of(source);
			offset.is_multiple_of(UNIFORM_ALIGN)
				&& uses.contains(BufferUses::STORAGE)
				&& offset.checked_add(*size).is_some_and(|end| end <= len)
		},
		(EntryKind::Texture { array, .. }, types::Bind::Texture(texture)) => {
			texture.layers.is_some() == array && texture.uses.contains(Uses::SAMPLED)
		},
		(EntryKind::Sampler, types::Bind::Sampler(_)) => true,
		_ => false,
	}
}

/// The size and uses of a buffer binding's source.
const fn source_of<B: Backend>(source: &types::Source<'_, Front<B>>) -> (u64, BufferUses) {
	match source {
		types::Source::Buffer(buffer) => (buffer.size, buffer.uses),
		types::Source::Stream(stream) => (stream.size, stream.uses),
	}
}

/// The backend's resource of `bind`; `None` when it is void.
fn raw_bind<'a, B: Backend>(bind: &Bind<'a, B>) -> Option<types::Bind<'a, B>> {
	Some(match bind {
		types::Bind::Buffer { source, offset, size } => types::Bind::Buffer {
			source: match source {
				types::Source::Buffer(buffer) => types::Source::Buffer(buffer.raw.as_ref()?),
				types::Source::Stream(stream) => types::Source::Stream(stream.raw.as_ref()?),
			},
			offset: *offset,
			size:   *size,
		},
		types::Bind::Texture(texture) => types::Bind::Texture(texture.raw.as_ref()?),
		types::Bind::Sampler(sampler) => types::Bind::Sampler(sampler.raw.as_ref()?),
	})
}

/// A texture, which is also its own view: all of it, as an array when it
/// is one. Cloning shares it.
#[derive(Clone, Debug)]
pub struct Texture<B: Backend = Native> {
	raw:     Option<B::Texture>,
	format:  Format,
	size:    [u32; 2],
	layers:  Option<u32>,
	samples: u32,
	uses:    Uses,
}

impl<B: Backend> Texture<B> {
	/// Width and height in texels.
	#[must_use]
	pub const fn size(&self) -> [u32; 2] {
		self.size
	}

	/// Its texel format.
	#[must_use]
	pub const fn format(&self) -> Format {
		self.format
	}

	/// Bytes of its texels: every layer and sample of mip 0.
	#[must_use]
	pub fn bytes(&self) -> u64 {
		u64::from(self.size[0])
			* u64::from(self.size[1])
			* u64::from(self.layers.unwrap_or(1))
			* u64::from(self.samples)
			* u64::from(self.format.texel_bytes())
	}

	/// Whether the GPU could not make it: nothing renders into it or reads
	/// it.
	#[must_use]
	pub const fn is_void(&self) -> bool {
		self.raw.is_none()
	}
}

/// A sampler. Cloning shares it.
#[derive(Clone, Debug)]
pub struct Sampler<B: Backend = Native> {
	raw: Option<B::Sampler>,
}

/// A buffer whose contents stay until written ([`Device::write_buffer`]):
/// vertices, indices, uniform blocks and storage arrays that outlive a
/// frame. Cloning shares it.
#[derive(Clone, Debug)]
pub struct Buffer<B: Backend = Native> {
	raw:  Option<B::Buffer>,
	size: u64,
	uses: BufferUses,
}

impl<B: Backend> Buffer<B> {
	/// Its size in bytes.
	#[must_use]
	pub const fn size(&self) -> u64 {
		self.size
	}

	/// Whether the GPU could not make it: nothing is written into it or
	/// reads it.
	#[must_use]
	pub const fn is_void(&self) -> bool {
		self.raw.is_none()
	}
}

/// A buffer rewritten whole before the frames that read it: a canvas's
/// instances, uniforms and lookup rows.
///
/// A write lands in memory the GPU reads in place where the API has such
/// memory, never waits for the GPU and never disturbs submitted work.
#[derive(Debug)]
pub struct Stream<B: Backend = Native> {
	raw:    Option<B::Stream>,
	size:   u64,
	uses:   BufferUses,
	/// Where a failed write raises its error.
	faults: Arc<Faults>,
}

impl<B: Backend> Stream<B> {
	/// Its size in bytes.
	#[must_use]
	pub const fn size(&self) -> u64 {
		self.size
	}

	/// Whether the device could not make this stream.
	pub(crate) const fn is_void(&self) -> bool {
		self.raw.is_none()
	}

	/// Replaces its contents: `fill` writes the first `len` bytes, into
	/// memory it must not read back, and the rest is undefined. Passes that
	/// [bind](Pass::bind) it afterwards read the new contents; every
	/// recorder that bound it before must have been
	/// [submitted](Device::submit) or dropped. Returns `false` when the
	/// stream is void or the backend could not complete the write.
	pub fn write(&mut self, len: u64, fill: impl FnOnce(&mut [u8])) -> bool {
		debug_assert!(len <= self.size, "writing past the stream");
		let Some(raw) = &mut self.raw else {
			return false;
		};
		if let Err(error) = raw.write(len.min(self.size), fill) {
			self.faults.raise(error);
			return false;
		}
		true
	}
}

/// A WGSL module. Cloning shares it.
#[derive(Clone, Debug)]
pub struct Shader<B: Backend = Native> {
	raw: Option<B::Shader>,
}

/// One group of a layout.
#[derive(Clone, Debug)]
struct Group {
	/// The number of its entries among the device's groups (from 1).
	shape:   u32,
	entries: Arc<[Entry]>,
}

/// The bindings of a pipeline. Cloning shares it.
#[derive(Clone, Debug)]
pub struct Layout<B: Backend = Native> {
	raw:    Option<B::Layout>,
	/// Tells the layouts of a device apart.
	id:     u32,
	groups: Arc<[Group]>,
}

/// Tests distinguish a pipeline built before a frame from one the frame
/// built itself, even when other devices are compiling concurrently.
#[cfg(all(test, windows))]
pub(crate) static PIPELINE_SERIAL: AtomicU32 = AtomicU32::new(0);

/// A render pipeline. Cloning shares it.
#[derive(Clone, Debug)]
pub struct Pipeline<B: Backend = Native> {
	raw:               Option<B::Pipeline>,
	#[cfg(all(test, windows))]
	pub(crate) serial: u32,
	/// [`Layout::id`] of its layout.
	layout:            u32,
	/// [`Group::shape`] of each group it reads (0: no such group).
	shapes:            [u32; MAX_GROUPS],
	/// A bit per vertex buffer slot.
	buffers:           u8,
	format:            Format,
	samples:           u32,
	depth:             bool,
}

#[cfg(windows)]
impl Pipeline {
	/// The Direct3D 11 pipeline for another 8-bit target. The RTV supplies
	/// the format and the sample count; only the rasterizer's MSAA *bit*
	/// is baked into the state. Keep the pass's exact attachment checks.
	pub(crate) fn d3d11_target(&self, format: Format, samples: u32) -> Self {
		debug_assert!(matches!(self.raw, Some(Either::A(_)) | None));
		debug_assert!(matches!(self.format, Format::Bgra8 | Format::Rgba8));
		debug_assert!(matches!(format, Format::Bgra8 | Format::Rgba8));
		debug_assert_eq!(self.samples > 1, samples > 1);
		Self { format, samples, ..self.clone() }
	}
}

impl<B: Backend> Pipeline<B> {
	/// Whether the GPU could not make it: its draws are skipped.
	#[must_use]
	pub const fn is_void(&self) -> bool {
		self.raw.is_none()
	}
}

/// The resources of one group of a layout, bound together
/// ([`Pass::bind`]). Cloning shares it.
#[derive(Clone, Debug)]
pub struct Bindings<B: Backend = Native> {
	raw:     Option<B::Bindings>,
	/// [`Group::shape`] of the group it was made for.
	shape:   u32,
	/// Dynamic offsets a bind takes.
	dynamic: u8,
	/// The largest offset each takes: what keeps its block inside the
	/// buffer.
	room:    [u32; MAX_DYNAMIC],
}

impl<B: Backend> Bindings<B> {
	/// Whether the GPU could not make this binding.
	pub(crate) const fn is_void(&self) -> bool {
		self.raw.is_none()
	}
}

/// GPU timestamps of pass boundaries, a pair per lap ([`Stamp`]): the
/// renderer's frame timer. Cloning shares it.
#[derive(Clone, Debug)]
pub struct Stopwatch<B: Backend = Native>(B::Stopwatch);

impl<B: Backend> Stopwatch<B> {
	/// How long `lap` took: from the last begin stamp the GPU ran to the
	/// last end stamp it ran. [`Lap::Running`] while a submitted stamp of it
	/// has not run. Never blocks.
	#[must_use]
	pub fn lap(&self, lap: u32) -> Lap {
		self.0.lap(lap)
	}
}

/// A recorder of commands, run by the GPU once [submitted](Device::submit):
/// on Metal, Vulkan and WebGPU it writes the API's own command buffer as it
/// records. Dropped unsubmitted, it does nothing.
#[derive(Debug)]
pub struct Commands<B: Backend = Native> {
	raw:    Option<B::Commands>,
	/// Where calls that break the contract are raised.
	faults: Arc<Faults>,
}

impl<B: Backend> Commands<B> {
	/// The raw descriptor of `desc` over `area`, unless that is empty or an
	/// attachment is void.
	fn raw_pass<'a>(
		desc: &PassDesc<'a, B>,
		area: Option<[u32; 4]>,
	) -> Option<types::PassDesc<'a, B>> {
		if area.is_some_and(|area| area[2] == 0 || area[3] == 0) {
			return None;
		}
		Some(types::PassDesc {
			label: desc.label,
			color: desc.color.raw.as_ref()?,
			resolve: match desc.resolve {
				Some(resolve) => Some(resolve.raw.as_ref()?),
				None => None,
			},
			depth: match desc.depth {
				Some(depth) => Some(depth.raw.as_ref()?),
				None => None,
			},
			load: desc.load,
			store: desc.store,
			area,
			stamp: desc.stamp.map(|stamp| types::Stamp {
				watch: &stamp.watch.0,
				lap:   stamp.lap,
				begin: stamp.begin,
				end:   stamp.end,
			}),
		})
	}

	/// Begins a pass, which ends when the returned [`Pass`] drops. A pass
	/// whose color, resolve or depth attachment is void, or whose area is
	/// empty, records nothing.
	pub fn pass<'a>(&'a mut self, desc: &PassDesc<'_, B>) -> Pass<'a, B> {
		let color = desc.color;
		let whole = [0, 0, color.size[0], color.size[1]];
		debug_assert!(
			desc.area.is_none() || desc.load == Load::Load,
			"{}: only a pass that loads its target has an area",
			desc.label
		);
		let resolves = desc.resolve.is_none_or(|r| {
			color.samples > 1
				&& r.samples == 1
				&& r.size == color.size
				&& r.format == color.format
				&& r.uses.contains(Uses::TARGET)
		});
		let depth_fits = desc.depth.is_none_or(|d| {
			d.format.is_depth()
				&& d.size == color.size
				&& d.samples == color.samples
				&& d.uses.contains(Uses::TARGET)
		});
		let sound = admit(
			&self.faults,
			color.uses.contains(Uses::TARGET) && !color.format.is_depth() && resolves && depth_fits,
			format_args!("pass {}: its attachments do not fit each other", desc.label),
		);
		// A cleared target is cleared whole.
		let area = desc
			.area
			.filter(|_| desc.load == Load::Load)
			.map(|area| clip(area, whole));
		let raw = match (self.raw.as_mut().filter(|_| sound), Self::raw_pass(desc, area)) {
			(Some(commands), Some(raw_desc)) => {
				commands.begin_pass(&raw_desc);
				Some(commands)
			},
			_ => None,
		};
		Pass {
			raw,
			faults: &self.faults,
			area: area.unwrap_or(whole),
			format: color.format,
			samples: color.samples,
			depth: desc.depth.is_some(),
			layout: 0,
			piped: false,
			live: false,
			clipped: false,
			viewport: [0, 0, (whole[2] as f32).to_bits(), (whole[3] as f32).to_bits()],
			scissor: area.unwrap_or(whole),
			shapes: [0; MAX_GROUPS],
			groups: [const { Slot::EMPTY }; MAX_GROUPS],
			groups_ready: false,
			slots: 0,
			fed: 0,
			indices: 0,
			refused: false,
		}
	}

	/// Copies texels between textures; skipped when either is void or the
	/// size is empty.
	pub fn copy(&mut self, copy: &TextureCopy<'_, B>) {
		let [width, height] = copy.size;
		let within =
			|at: u32, extent: u32, side: u32| at.checked_add(extent).is_some_and(|end| end <= side);
		let made_for_it =
			copy.src.uses.contains(Uses::COPY_SRC) && copy.dst.uses.contains(Uses::COPY_DST);
		let sound = admit(
			&self.faults,
			made_for_it
				&& copy.src.format == copy.dst.format
				&& copy.src.samples == copy.dst.samples
				&& within(copy.src_at[0], width, copy.src.size[0])
				&& within(copy.src_at[1], height, copy.src.size[1])
				&& within(copy.dst_at[0], width, copy.dst.size[0])
				&& within(copy.dst_at[1], height, copy.dst.size[1])
				&& copy.layers <= copy.src.layers.unwrap_or(1)
				&& within(copy.dst_layer, copy.layers, copy.dst.layers.unwrap_or(1)),
			format_args!("texture copy: not made for it, or outside a texture"),
		);
		let (Some(commands), Some(src), Some(dst)) = (&mut self.raw, &copy.src.raw, &copy.dst.raw)
		else {
			return;
		};
		if !sound {
			return;
		}
		if width == 0 || height == 0 || copy.layers == 0 {
			return;
		}
		commands.copy(&types::TextureCopy {
			src,
			src_at: copy.src_at,
			dst,
			dst_at: copy.dst_at,
			size: copy.size,
			layers: copy.layers,
			dst_layer: copy.dst_layer,
		});
	}
}

/// Disjoint scissors for a retained drawable, bounded to the inline capacity.
#[cfg(target_os = "macos")]
pub(crate) type Repair = smallvec::SmallVec<[[u32; 4]; 8]>;

/// The part of `rect` inside `bounds` (both `[x, y, width, height]`); zero
/// width or height when none is.
pub(crate) fn clip(rect: [u32; 4], bounds: [u32; 4]) -> [u32; 4] {
	let x0 = rect[0].max(bounds[0]);
	let y0 = rect[1].max(bounds[1]);
	let x1 = rect[0].saturating_add(rect[2]).min(bounds[0] + bounds[2]);
	let y1 = rect[1].saturating_add(rect[3]).min(bounds[1] + bounds[3]);
	[x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
}

/// What a pass has bound at one group index.
#[derive(Debug)]
struct Slot<B: Backend> {
	/// The bindings; `None`: nothing yet, or void ones.
	raw:     Option<B::Bindings>,
	/// [`Group::shape`] they were made for (0: nothing bound).
	shape:   u32,
	offsets: [u32; MAX_DYNAMIC],
	/// How many of `offsets` they take.
	dynamic: u8,
	/// The backend has yet to be told, for the current pipeline's layout.
	dirty:   bool,
}

impl<B: Backend> Slot<B> {
	const EMPTY: Self =
		Self { raw: None, shape: 0, offsets: [0; MAX_DYNAMIC], dynamic: 0, dirty: false };
}

/// A pass being recorded; it ends when dropped. Draw state starts empty: no
/// pipeline, bindings or buffers, the viewport over the whole attachment
/// and the scissor over the pass's area.
///
/// What is bound stays bound for the pass: a draw reads, for each group of
/// its pipeline's layout, the bindings last bound at that index, which must
/// have been made for a group of equal entries (of any layout).
#[derive(Debug)]
pub struct Pass<'a, B: Backend = Native> {
	/// `None`: nothing is recorded (a void attachment or recorder).
	raw:          Option<&'a mut B::Commands>,
	/// Where calls that break the contract are raised.
	faults:       &'a Faults,
	/// Texels the pass touches.
	area:         [u32; 4],
	format:       Format,
	samples:      u32,
	depth:        bool,
	/// [`Layout::id`] of the pipeline set last (0: none yet).
	layout:       u32,
	/// A pipeline was set, live or void.
	piped:        bool,
	/// The pipeline set last is live.
	live:         bool,
	/// The scissor is empty: draws show nothing.
	clipped:      bool,
	/// Bits of the valid viewport the backend already has.
	viewport:     [u32; 4],
	/// The scissor set on the backend; empty scissors only set `clipped`.
	scissor:      [u32; 4],
	/// [`Pipeline::shapes`] of the pipeline set last.
	shapes:       [u32; MAX_GROUPS],
	/// What is bound at each group index.
	groups:       [Slot<B>; MAX_GROUPS],
	/// Every group the current layout reads is valid and sent to the backend.
	groups_ready: bool,
	/// Vertex buffer slots the pipeline reads.
	slots:        u8,
	/// Slots a live buffer feeds.
	fed:          u8,
	/// How many 32-bit indices the live index buffer holds from where it
	/// was set (0: none is set).
	indices:      u32,
	/// A pipeline the GPU refused was set: reported once per pass.
	refused:      bool,
}

impl<B: Backend> Pass<'_, B> {
	/// Maps clip space onto `rect` (`[x, y, width, height]`, device px).
	pub fn viewport(&mut self, rect: Rect) {
		let values = rect.to_array();
		let bits = values.map(f32::to_bits);
		if self.viewport == bits {
			return;
		}
		let sound = admit(
			self.faults,
			values.iter().all(|v| v.is_finite()) && rect.w >= 0.0 && rect.h >= 0.0,
			format_args!("viewport: not a rectangle"),
		);
		if sound && let Some(raw) = &mut self.raw {
			raw.viewport(rect);
			self.viewport = bits;
		}
	}

	/// Limits draws to the part of `rect` (`[x, y, width, height]`) inside
	/// the pass's area; draws show nothing while there is none.
	pub fn scissor(&mut self, rect: [u32; 4]) {
		let rect = if rect == self.scissor {
			rect
		} else {
			clip(rect, self.area)
		};
		self.clipped = rect[2] == 0 || rect[3] == 0;
		if !self.clipped
			&& self.scissor != rect
			&& let Some(raw) = &mut self.raw
		{
			raw.scissor(rect);
			self.scissor = rect;
		}
	}

	/// Draws with `pipeline` from here on.
	pub fn pipeline(&mut self, pipeline: &Pipeline<B>) {
		let fits = admit(
			self.faults,
			pipeline.format == self.format
				&& pipeline.samples == self.samples
				&& pipeline.depth == self.depth,
			format_args!("the pipeline does not fit the pass's attachments"),
		);
		// What the GPU refused draws nothing: said here, where the work that
		// needed it (a window's first frame) can hear of it.
		if pipeline.raw.is_none() && self.raw.is_some() && !std::mem::replace(&mut self.refused, true)
		{
			self.faults.raise(Error::Gpu(
				stencil_i18n::tr!("error.a_pass_draws_with_a_pipeline_the_gpu").into_owned(),
			));
		}
		// The backend binds groups for the layout of its current pipeline.
		if self.layout != pipeline.layout {
			self.layout = pipeline.layout;
			for slot in &mut self.groups {
				slot.dirty = true;
			}
			self.groups_ready = false;
		}
		self.groups_ready &= self.shapes == pipeline.shapes;
		self.piped = true;
		self.shapes = pipeline.shapes;
		self.slots = pipeline.buffers;
		self.live = fits && pipeline.raw.is_some();
		if let (Some(raw), Some(pipeline), true) = (&mut self.raw, &pipeline.raw, fits) {
			raw.pipeline(pipeline);
		}
	}

	/// Binds group `group`; `offsets` has one byte offset per dynamic entry
	/// of the group, in the entries' order, each a multiple of
	/// [`UNIFORM_ALIGN`]. A stream binding reads what the stream holds now.
	pub fn bind(&mut self, group: u32, bindings: &Bindings<B>, offsets: &[u32]) {
		let sound = admit(
			self.faults,
			(group as usize) < MAX_GROUPS
				&& offsets.len() == bindings.dynamic as usize
				&& offsets.iter().zip(&bindings.room).all(|(offset, room)| {
					u64::from(*offset).is_multiple_of(UNIFORM_ALIGN) && offset <= room
				}),
			format_args!("group {group}: no such group, or dynamic offsets outside its buffers"),
		);
		let Some(slot) = self.groups.get_mut(group as usize) else {
			return;
		};
		if self.raw.is_none() {
			return;
		}
		// Bindings bound wrongly are as good as void ones: their draws skip.
		slot.raw = bindings.raw.clone().filter(|_| sound);
		slot.shape = bindings.shape;
		slot.dynamic = offsets.len().min(MAX_DYNAMIC) as u8;
		slot.offsets[..slot.dynamic as usize].copy_from_slice(&offsets[..slot.dynamic as usize]);
		slot.dirty = true;
		self.groups_ready = false;
	}

	/// Reads vertex slot `slot` from `buffer`, `offset` bytes in, for the
	/// rest of the pass.
	pub fn vertices(&mut self, slot: u32, buffer: &Buffer<B>, offset: u64) {
		let sound = admit(
			self.faults,
			(slot as usize) < MAX_VERTEX_BUFFERS
				&& buffer.uses.contains(BufferUses::VERTEX)
				&& offset <= buffer.size,
			format_args!("vertex slot {slot}: no such slot, not a vertex buffer, or past its end"),
		);
		if (slot as usize) >= MAX_VERTEX_BUFFERS {
			return;
		}
		let bit = 1 << slot;
		match (&mut self.raw, &buffer.raw) {
			(Some(raw), Some(buffer)) if sound => {
				self.fed |= bit;
				raw.vertices(slot, buffer, offset);
			},
			_ => self.fed &= !bit,
		}
	}

	/// Reads 32-bit indices from `buffer`, `offset` bytes in, for the rest
	/// of the pass.
	pub fn indices(&mut self, buffer: &Buffer<B>, offset: u64) {
		let sound = admit(
			self.faults,
			buffer.uses.contains(BufferUses::INDEX)
				&& offset <= buffer.size
				&& offset.is_multiple_of(4),
			format_args!("indices: not an index buffer, or past its end"),
		);
		self.indices = 0;
		if let (Some(raw), Some(raw_buffer), true) = (&mut self.raw, &buffer.raw, sound) {
			self.indices = u32::try_from((buffer.size - offset) / 4).unwrap_or(u32::MAX);
			raw.indices(raw_buffer, offset);
		}
	}

	/// The recorder, once it knows all a draw reads: `None` skips the draw
	/// (nothing is recorded, the scissor is empty, or the pipeline, a group
	/// or a vertex buffer is void or missing).
	fn ready(&mut self) -> Option<&mut B::Commands> {
		let raw = self.raw.as_deref_mut()?;
		debug_assert!(self.piped, "drawing without a pipeline");
		if !self.live || self.clipped || self.fed & self.slots != self.slots {
			return None;
		}
		if self.groups_ready {
			return Some(raw);
		}
		for (group, (shape, slot)) in self.shapes.iter().zip(&self.groups).enumerate() {
			if *shape == 0 {
				continue;
			}
			debug_assert!(
				slot.shape == *shape,
				"group {group} is not bound with the entries the pipeline's layout has there"
			);
			if slot.shape != *shape || slot.raw.is_none() {
				return None;
			}
		}
		for (group, (shape, slot)) in self.shapes.iter().zip(&mut self.groups).enumerate() {
			if *shape != 0
				&& std::mem::take(&mut slot.dirty)
				&& let Some(bindings) = &slot.raw
			{
				raw.bind(group as u32, bindings, &slot.offsets[..slot.dynamic as usize]);
			}
		}
		self.groups_ready = true;
		Some(raw)
	}

	/// Draws `vertices` once per instance of `instances`.
	pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
		if vertices.is_empty() || instances.is_empty() {
			return;
		}
		if let Some(raw) = self.ready() {
			raw.draw(vertices, instances);
		}
	}

	/// Draws the vertices `indices` name, each plus `base_vertex`, once per
	/// instance of `instances`.
	pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
		if indices.is_empty() || instances.is_empty() || self.indices == 0 {
			return;
		}
		// Indices past the buffer would be read from whatever follows it.
		if !admit(
			self.faults,
			indices.end <= self.indices,
			format_args!("indexed draw: reads past the index buffer"),
		) {
			return;
		}
		if let Some(raw) = self.ready() {
			raw.draw_indexed(indices, base_vertex, instances);
		}
	}
}

impl<B: Backend> Drop for Pass<'_, B> {
	fn drop(&mut self) {
		if let Some(raw) = &mut self.raw {
			raw.end_pass();
		}
	}
}

/// A window's presentation target ([`Device::surface`]).
#[derive(Debug)]
pub struct Surface<B: Backend = Native> {
	raw:    B::Surface,
	/// How it is set up, once it is.
	config: Option<SurfaceConfig>,
}

impl<B: Backend> Surface<B> {
	/// What it offers.
	#[must_use]
	pub fn caps(&self) -> SurfaceCaps {
		self.raw.caps()
	}

	/// Sets it up, replacing an earlier setup: no drawable of it is out.
	///
	/// # Errors
	/// [`Error::OutOfMemory`] or [`Error::Gpu`]: it is left unconfigured.
	pub fn configure(&mut self, config: &SurfaceConfig) -> Result<(), Error> {
		debug_assert!(config.size[0] > 0 && config.size[1] > 0, "configuring an empty surface");
		let config = SurfaceConfig { latency: config.latency.clamp(1, 3), ..*config };
		self.config = None;
		self.raw.configure(&config)?;
		self.config = Some(config);
		Ok(())
	}

	/// Whether the window can start painting without a known full queue.
	pub(crate) fn buffer_free(&self) -> bool {
		self.raw.buffer_free()
	}

	/// The next drawable; [`Acquired::Outdated`] while unconfigured.
	pub fn acquire(&mut self) -> Acquired<Drawable<B>> {
		let Some(config) = self.config else {
			return Acquired::Outdated;
		};
		self.raw.acquire().map(|raw| {
			let texture = Texture {
				raw:     Some(raw.texture()),
				format:  config.format,
				size:    config.size,
				layers:  None,
				samples: 1,
				uses:    Uses::TARGET,
			};
			Drawable { raw, texture }
		})
	}
}

/// One frame of a surface: rendered into, then shown by
/// [`Device::submit`].
#[derive(Debug)]
pub struct Drawable<B: Backend = Native> {
	raw:     B::Drawable,
	texture: Texture<B>,
}

impl<B: Backend> Drawable<B> {
	/// What to render into, in the surface's format and size.
	#[must_use]
	pub const fn texture(&self) -> &Texture<B> {
		&self.texture
	}

	/// Records the top-left surface-pixel regions `[x, y, w, h]` that may
	/// differ from the last presented frame (`None`: unknown or full surface).
	pub fn set_damage(&mut self, damage: Option<Vec<[u32; 4]>>) {
		self.raw.set_damage(damage);
	}
}

#[cfg(test)]
mod tests {
	use super::{
		Bind, Blend, Cull, Device, Entry, EntryKind, Error, Format, Layout, LayoutDesc, Load,
		PassDesc, Pipeline, PipelineDesc, SamplerDesc, Stages, Texture, TextureDesc, Topology, Uses,
		trace::{Call, Trace},
	};

	const TEXTURE: Entry = Entry {
		binding: 0,
		stages:  Stages::Fragment,
		kind:    EntryKind::Texture { array: false, filterable: true },
	};
	const SAMPLER: Entry =
		Entry { binding: 0, stages: Stages::Fragment, kind: EntryKind::Sampler };

	fn target(device: &Device<Trace>, size: [u32; 2]) -> Texture<Trace> {
		device.texture(&TextureDesc::new("target", Format::Rgba8, size, Uses::TARGET | Uses::SAMPLED))
	}

	/// A pipeline over `layout`.
	fn pipeline(device: &Device<Trace>, layout: &Layout<Trace>) -> Pipeline<Trace> {
		let shader = device.shader("shader", "");
		device.pipeline(&PipelineDesc {
			label: "pipeline",
			layout,
			shader: &shader,
			vertex: "vs",
			fragment: "fs",
			constants: &[],
			buffers: &[],
			topology: Topology::TriangleStrip,
			cull: Cull::None,
			format: Format::Rgba8,
			blend: Some(Blend::OVER),
			depth: None,
			samples: 1,
			alpha_to_coverage: false,
		})
	}

	/// The binds and draws among the calls that reached `device`.
	fn binds_and_draws(device: &Device<Trace>) -> Vec<Call> {
		Trace::calls(device)
			.into_iter()
			.filter(|call| matches!(call, Call::Bind(_) | Call::Draw(_)))
			.collect()
	}

	#[test]
	fn a_void_texture_takes_its_pass_and_its_draws_with_it() {
		let device = Trace::open();
		let layout = device.layout(&LayoutDesc { label: "layout", groups: &[&[TEXTURE]] });
		let pipeline = pipeline(&device, &layout);
		let live = target(&device, [8, 8]);
		Trace::fail_next(&device, Error::OutOfMemory("no room".into()));
		let void = target(&device, [8, 8]);
		assert!(void.is_void() && !live.is_void());
		let sampled = device.bindings(&layout, 0, &[Bind::Texture(&live)]);
		let unsampled = device.bindings(&layout, 0, &[Bind::Texture(&void)]);
		let mut commands = device.commands();
		{
			// Rendering into the void texture records nothing at all.
			let mut pass = commands.pass(&PassDesc::new("void", &void, Load::Load));
			pass.pipeline(&pipeline);
			pass.bind(0, &sampled, &[]);
			pass.draw(0..4, 0..1);
		}
		{
			// Reading it drops the draw, not the pass or its other draws.
			let mut pass = commands.pass(&PassDesc::new("live", &live, Load::Load));
			pass.pipeline(&pipeline);
			pass.bind(0, &unsampled, &[]);
			pass.draw(0..4, 0..1);
			pass.bind(0, &sampled, &[]);
			pass.draw(0..4, 2..3);
		}
		device.submit([commands], None);
		assert_eq!(Trace::calls(&device), [
			Call::BeginPass,
			Call::Pipeline,
			Call::Bind(0),
			Call::Draw(2..3),
			Call::EndPass,
			Call::Submit(1),
		]);
	}

	#[test]
	fn scissors_stay_inside_the_area_and_empty_ones_draw_nothing() {
		let device = Trace::open();
		let layout = device.layout(&LayoutDesc { label: "layout", groups: &[&[TEXTURE]] });
		let pipeline = pipeline(&device, &layout);
		let color = target(&device, [100, 100]);
		let sampled = target(&device, [8, 8]);
		let bindings = device.bindings(&layout, 0, &[Bind::Texture(&sampled)]);
		let mut commands = device.commands();
		{
			let desc =
				PassDesc { area: Some([10, 10, 20, 20]), ..PassDesc::new("p", &color, Load::Load) };
			let mut pass = commands.pass(&desc);
			pass.pipeline(&pipeline);
			pass.bind(0, &bindings, &[]);
			pass.scissor([0, 0, 15, 100]);
			pass.draw(0..4, 0..1);
			pass.scissor([50, 50, 10, 10]);
			pass.draw(0..4, 1..2);
			pass.scissor([10, 10, 5, 20]);
			pass.draw(0..4, 2..3);
		}
		assert_eq!(Trace::calls(&device), [
			Call::BeginPass,
			Call::Pipeline,
			Call::Scissor([10, 10, 5, 20]),
			Call::Bind(0),
			Call::Draw(0..1),
			Call::Draw(2..3),
			Call::EndPass,
		]);
	}

	#[test]
	fn a_group_is_bound_once_for_the_pipelines_of_its_layout() {
		let device = Trace::open();
		let layout = device.layout(&LayoutDesc { label: "layout", groups: &[&[TEXTURE]] });
		let (first, second) = (pipeline(&device, &layout), pipeline(&device, &layout));
		let color = target(&device, [8, 8]);
		let sampled = target(&device, [8, 8]);
		let bindings = device.bindings(&layout, 0, &[Bind::Texture(&sampled)]);
		let mut commands = device.commands();
		{
			let mut pass = commands.pass(&PassDesc::new("p", &color, Load::Load));
			// Before any pipeline: the backend hears of it at the draw.
			pass.bind(0, &bindings, &[]);
			pass.pipeline(&first);
			pass.draw(0..4, 0..1);
			pass.pipeline(&second);
			pass.draw(0..4, 1..2);
		}
		assert_eq!(binds_and_draws(&device), [Call::Bind(0), Call::Draw(0..1), Call::Draw(1..2)]);
	}

	#[test]
	fn bindings_serve_equal_groups_of_other_layouts_and_are_bound_again_there() {
		let device = Trace::open();
		let one = device.layout(&LayoutDesc { label: "one", groups: &[&[TEXTURE]] });
		let two = device.layout(&LayoutDesc { label: "two", groups: &[&[SAMPLER], &[TEXTURE]] });
		let (first, second) = (pipeline(&device, &one), pipeline(&device, &two));
		let color = target(&device, [8, 8]);
		let sampled = target(&device, [8, 8]);
		// Made for the first layout's group 0, bound as the second's group 1.
		let texture = device.bindings(&one, 0, &[Bind::Texture(&sampled)]);
		let sampler = device.sampler(&SamplerDesc::default());
		let sampler = device.bindings(&two, 0, &[Bind::Sampler(&sampler)]);
		let mut commands = device.commands();
		{
			let mut pass = commands.pass(&PassDesc::new("p", &color, Load::Load));
			pass.pipeline(&first);
			pass.bind(0, &texture, &[]);
			pass.draw(0..4, 0..1);
			pass.pipeline(&second);
			pass.bind(0, &sampler, &[]);
			pass.bind(1, &texture, &[]);
			pass.draw(0..4, 1..2);
			// Back on the first layout its group is the backend's to hear of
			// again, and what was bound there last is the sampler: no draw.
			pass.pipeline(&first);
			if !cfg!(debug_assertions) {
				pass.draw(0..4, 2..3);
			}
			pass.bind(0, &texture, &[]);
			pass.draw(0..4, 3..4);
		}
		assert_eq!(binds_and_draws(&device), [
			Call::Bind(0),
			Call::Draw(0..1),
			Call::Bind(0),
			Call::Bind(1),
			Call::Draw(1..2),
			Call::Bind(0),
			Call::Draw(3..4),
		]);
	}

	#[test]
	fn what_the_gpu_cannot_make_is_a_fault_and_what_it_is_never_asked_for_too() {
		let device = Trace::open();
		let mark = device.faults().mark();
		Trace::fail_next(&device, Error::OutOfMemory("no room".into()));
		assert!(target(&device, [4, 4]).is_void());
		assert_eq!(device.faults().take_since(mark), Some(Error::OutOfMemory("no room".into())));
		// A texture past the device's limits never reaches the driver.
		assert!(target(&device, [1 << 20, 4]).is_void());
		assert!(matches!(device.faults().take_since(mark), Some(Error::Gpu(_))));
		assert_eq!(Trace::calls(&device), []);
	}
}
