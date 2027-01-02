//! The Direct3D 11 backend of Windows: [`Direct3D11`].
//!
//! It drives Direct3D 11, DXGI and `DirectComposition` directly, and runs
//! wherever the renderer can (feature level `11_0`: storage arrays in the
//! vertex and fragment stages), virtual machines' GPUs and WARP included,
//! with no other API behind it.
//!
//! # Mapping
//!
//! - **Commands are a list of this backend's own**, recorded on any thread and
//!   replayed on the immediate context as they are submitted, under the one
//!   lock everything touching the context takes ([`Immediate`]). Deferred
//!   contexts would record the same calls twice on drivers that do not run
//!   command lists natively (most but NVIDIA's emulate them in the runtime),
//!   reset all state at every `FinishCommandList`, and could not pick registers
//!   by the pipeline bound at replay; a frame's few hundred calls replay in
//!   microseconds. Recorders return empty storage to the device for reuse.
//!   Direct3D 11 keeps what submitted work reads.
//! - **Streams and ordinary writes avoid the context lock**: its holder can
//!   wait in the driver for the GPU for seconds (a fence signal or a flush
//!   behind a busy GPU), and the caller is often the UI thread. A stream write
//!   fills reusable CPU memory of the stream's own, which the first replay
//!   binding the stream afterwards uploads: with `Map(WRITE_DISCARD)` for
//!   uniforms where constant buffers can be offset (and on WARP for storage, if
//!   it can create, view and map a dynamic raw buffer), else
//!   `UpdateSubresource` into a default buffer. A failed map skips dependent
//!   draws and leaves the bytes for the next bind. Texture and buffer writes
//!   stage in a bounded queue drained in order before submission, wait or
//!   readback. Pressure schedules a drain even without a frame; only when
//!   staging is exhausted does the writer take the context itself.
//! - **Bindings** keep their group's resources in the entries' order with their
//!   register relative to the group's base registers; binding them adds the
//!   bases the current pipeline's layout gives the group ([`hlsl::Registers`]).
//!   Adjacent slots of each stage and register file are bound together; gaps
//!   leave existing bindings alone. Uniform blocks bind 256-byte windows of a
//!   constant buffer with `*SetConstantBuffers1`; where the driver lacks
//!   constant buffer offsetting, uniform buffers and streams live in memory and
//!   each bind copies its window into a renamed scratch constant buffer of its
//!   register. Storage arrays are raw views of a buffer. Small writes to larger
//!   GPU-backed uniform buffers upload only the affected constants where the
//!   driver supports partial updates.
//! - **`vertex_index` and `instance_index`** come from a buffer of 0, 1, 2, …
//!   bound at two vertex slots of its own (see [`hlsl`]), grown during replay
//!   before a draw that reads past it: as far as its last vertex or instance,
//!   or for an indexed draw past the largest index its index buffer was ever
//!   given (tracked as it is written). Free per draw.
//! - **Passes** set their attachments, clear, and at their end resolve
//!   (`ResolveSubresource`), discard (`DiscardView`) what is not kept, and
//!   unbind the views they bound, so the next pass can render into what this
//!   one sampled. Shaders, constant buffers and fixed-function state stay bound
//!   across passes until they change or the context is cleared.
//! - **Shaders** go through naga's HLSL writer and FXC ([`fxc`]), compiled once
//!   per process and kept on disk ([`crate::set_shader_cache`]); pipelines are
//!   built on several threads at once.
//! - **Surfaces** are flip-model swapchains made for composition on a
//!   `DirectComposition` visual over the window's client area, below its child
//!   windows, with premultiplied alpha. Presenting is part of submitting.
//!   Pacing and frame-latency changes reuse the back buffers when possible. A
//!   configuration waits about a refresh for the context lock, whose holder can
//!   sit in the driver for seconds, and is otherwise left to a later frame.
//! - **Waiting** signals a fence under the context lock, then waits without it.
//!   Drivers without fences use an event query, flushed once before polling.
//!   Completed timestamps are read after either wait. Every submission signals
//!   the fence (or ends an event query) too, and one that finds 16 submissions
//!   still in flight waits for the oldest first: presents are paced by the
//!   swapchain, but nothing else would bound the work submitted without one.
//! - **Readback** on WARP reuses one bounded staging texture for reads of the
//!   same format and size.
//! - **Device removal**, from whatever call reports it, marks the device lost
//!   with the reason the system gives and raises it once as a fault; every
//!   later call returns doing nothing. Asking whether the device is lost never
//!   waits for the driver, which can hold the answer back for seconds while it
//!   resets: it reads what is known and has a pool thread ask the system, at
//!   most once a second.
//!
//! [`Immediate`]: context::Immediate

mod adapter;
mod cache;
mod commands;
mod context;
mod device;
mod fxc;
mod hlsl;
mod pipeline;
mod resources;
mod seal;
mod stopwatch;
mod stream;
mod surface;

use std::sync::{
	OnceLock,
	atomic::{AtomicBool, Ordering},
};

pub(crate) use self::adapter::display_owner_models;
pub use self::{
	adapter::Adapter,
	commands::Commands,
	device::Device,
	pipeline::{Layout, Pipeline, Shader},
	resources::{Bindings, Buffer, Sampler, Texture},
	stopwatch::Stopwatch,
	stream::Stream,
	surface::{Drawable, Surface},
};
use super::{
	backend::{Backend, Wait},
	types::{Api, Handles, InstanceDesc},
};

/// The Direct3D 11 backend: Windows' [`Native`](super::Native).
#[derive(Clone, Copy, Debug)]
pub struct Direct3D11;

/// Runs the system FXC compiler on HLSL using the backend's flags and profile.
///
/// # Errors
/// Returns the compiler's diagnostics if it rejects the shader.
#[doc(hidden)]
pub fn compile_hlsl(source: &str, entry: &str, stage: naga::ShaderStage) -> Result<(), String> {
	fxc::compile(source, entry, hlsl::profile(stage)).map(|_| ())
}

impl Handles for Direct3D11 {
	type Buffer = Buffer;
	type Layout = Layout;
	type Sampler = Sampler;
	type Shader = Shader;
	type Stopwatch = Stopwatch;
	type Stream = Stream;
	type Texture = Texture;
}

impl Backend for Direct3D11 {
	type Adapter = Adapter;
	type Bindings = Bindings;
	type Commands = Commands;
	type Device = Device;
	type Drawable = Drawable;
	type Pipeline = Pipeline;
	type Surface = Surface;

	/// Every DXGI adapter at feature level `11_0` or above, the system's
	/// high-performance preference first and WARP last. `desc.validate`
	/// turns on the Direct3D debug layer where the Graphics Tools are
	/// installed; its messages are logged at each submission.
	fn adapters(desc: InstanceDesc) -> Wait<'static, Vec<Adapter>> {
		Box::pin(std::future::ready(adapters(desc.validate)))
	}
}

/// The process's first adapter listing and the validation it was made
/// with, made by whoever asks first: [`translucent_windows`] for a host's
/// first window, or the first device opening, which overlap at launch.
static LISTED: OnceLock<(bool, Vec<Adapter>)> = OnceLock::new();

/// The first device opening took [`LISTED`]: later ones list again (a GPU
/// may have come or gone since).
static TAKEN: AtomicBool = AtomicBool::new(false);

/// The first listing, made now unless it was.
fn listed(validate: bool) -> &'static (bool, Vec<Adapter>) {
	LISTED.get_or_init(|| (validate, adapter::adapters(validate)))
}

/// The adapters for a device opening: the first listing for the first
/// opening (so a launch lists them once), a new one afterwards.
fn adapters(validate: bool) -> Vec<Adapter> {
	if !TAKEN.swap(true, Ordering::AcqRel) {
		let (listed_with, adapters) = listed(validate);
		if *listed_with == validate {
			return adapters.clone();
		}
	}
	adapter::adapters(validate)
}

/// Whether this process will draw with Direct3D 11 and so can show
/// translucent windows.
///
/// Its swapchains present through `DirectComposition`; the Vulkan and
/// OpenGL fallbacks present only through a window's redirection surface
/// (composited opaque; Windows' Vulkan drivers offer no premultiplied
/// swapchain). True when Direct3D 11 lists an adapter (with `validate`, as
/// the device opening will) and `STENCIL_GPU_API` names neither Vulkan nor
/// OpenGL. Naming one beside Direct3D 11 answers no too,
/// since its hardware adapter then beats Direct3D 11's WARP. Answered
/// before any device exists; the listing is the first device opening's.
pub fn translucent_windows(validate: bool) -> bool {
	let fallback_named = crate::named_apis()
		.is_some_and(|named| named.contains(Api::Vulkan) || named.contains(Api::OpenGl));
	!fallback_named && !listed(validate).1.is_empty()
}
