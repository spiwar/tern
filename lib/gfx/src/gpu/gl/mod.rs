//! OpenGL and OpenGL ES, through EGL or WGL.
//!
//! EGL on Linux and Android (`egl`), WGL on Windows (`wgl`): desktop
//! OpenGL 4.3 core where the system offers it, else OpenGL ES 3.1
//! (`STENCIL_GL=es` asks for ES even where desktop OpenGL is offered, to
//! test that path). The two system layers offer the same few calls
//! (`platform`): a display opened once per adapter, the context current on
//! the device's thread, and window surfaces.
//!
//! A context runs the renderer when vertex and fragment shaders each read
//! three storage blocks; OpenGL ES 3.1 leaves the vertex stage's to the
//! driver. Where fragment shaders read no fourth, as on some OpenGL ES 3.1
//! phones ([`Caps::fragment_storage`](super::Caps::fragment_storage)), the
//! renderer encodes every path with the frame that draws it instead of
//! keeping its rows in a buffer of their own.
//!
//! # Shape
//!
//! A GL context is current on one thread at a time, and the renderer
//! creates, writes and records on many. So the device owns a thread of its
//! own ([`worker`]) on which its context is always current: creations,
//! writes, submissions and presents reach it as messages in the order they
//! were made, so no thread ever takes the context, nothing waits with a
//! deadline, and the context never moves between threads. A handle is made
//! at once and its GL name filled in as the thread makes the object, before
//! any later work could name it. A recorder ([`commands`]) is a compact
//! list of commands, replayed by that thread at submission ([`replay`]).
//! Only calls whose answer the GL makes wait for the thread: pipelines
//! (except on llvmpipe, which links on first bind), readback, waits and a
//! surface's first setup (later ones wait about a refresh: [`surface`]).
//! Each drawable reserves a slot until the worker finishes swapping,
//! so at most `latency + 1` frames are outstanding ([`surface`]).
//! This does not bound the GPU's or compositor's own queues.
//!
//! Replay tracks GL bindings across passes and gives adjacent compatible
//! desktop draws to multi-draw indirect. Native base-instance draws don't
//! require shader draw parameters: where the shader can't see the base
//! instance itself, the worker still supplies its uniform.
//!
//! # Conventions
//!
//! GL's window origin is bottom-left and its clip depth -1..1; the
//! renderer's are top-left and 0..1. The shaders flip clip space and
//! stretch its depth (naga's `ADJUST_COORDINATE_SPACE`), so row 0 of every
//! texture is its top row as the renderer sees it: texel writes, viewports,
//! scissors, `@builtin(position)` and readback all take the renderer's
//! coordinates as they are, front faces wind clockwise in GL's terms, and
//! only presenting flips: the frame is blitted into the window upside down
//! ([`surface`]). EGL can blit and repair only the changed areas when the
//! renderer supplies reliable damage and EGL reports the back buffer's age.
//!
//! With tracing enabled, `gl_replay` and `gl_swap` report CPU time separately.
//! `gl_gpu_replay` and `gl_gpu_present` report asynchronous GPU timestamps
//! where available. The present timestamps bracket the repair blit, not swap
//! or compositor time.
//!
//! # Programs
//!
//! Where the app names a shader cache folder and the driver lists a
//! program binary format, each pipeline's linked program is kept as the
//! driver's binary and read back on later launches instead of compiling
//! and linking its GLSL again ([`program`]). A separate cache keeps the
//! translated GLSL and its binding reflection, including on drivers with
//! no program binaries. WGSL is still parsed and validated when a shader
//! is created. On a binary miss the worker reuses the last compiled
//! vertex shader across fragment variants.
//!
//! # Streams
//!
//! A stream write orphans the storage submitted work still reads and
//! hands the new bytes directly to the driver. A bounded pool recycles
//! completed CPU allocations while earlier writes are still queued.

mod commands;
mod conv;
mod device;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod egl;
mod info;
mod program;
mod replay;
mod resources;
mod surface;
mod translate;
mod watch;
#[cfg(windows)]
mod wgl;
mod worker;

use std::sync::Arc;

/// The system's layer under GL: EGL, or WGL on Windows.
#[cfg(any(target_os = "linux", target_os = "android"))]
use self::egl as platform;
#[cfg(target_os = "android")]
pub use self::egl::Offscreen;
#[cfg(target_os = "linux")]
pub(crate) use self::info::names_vendor;
pub use self::resources::{
	GlBindings, GlBuffer, GlLayout, GlPipeline, GlSampler, GlShader, GlStopwatch, GlStream,
	GlTexture,
};
/// The system's layer under GL: EGL, or WGL on Windows.
#[cfg(windows)]
use self::wgl as platform;
use self::{
	commands::GlCommands,
	device::GlDevice,
	info::Version,
	platform::Display,
	surface::{GlDrawable, GlSurface},
};
use super::{
	backend::{Adapter, Backend, Wait},
	faults::Faults,
	types::{AdapterInfo, Error, Handles, InstanceDesc},
};

/// OpenGL and OpenGL ES through EGL or WGL.
#[derive(Clone, Copy, Debug)]
pub struct Gl;

impl Handles for Gl {
	type Buffer = GlBuffer;
	type Layout = GlLayout;
	type Sampler = GlSampler;
	type Shader = GlShader;
	type Stopwatch = GlStopwatch;
	type Stream = GlStream;
	type Texture = GlTexture;
}

impl Backend for Gl {
	type Adapter = GlAdapter;
	type Bindings = GlBindings;
	type Commands = GlCommands;
	type Device = GlDevice;
	type Drawable = GlDrawable;
	type Pipeline = GlPipeline;
	type Surface = GlSurface;

	/// The display of `desc`'s window system, when it offers a context the
	/// renderer runs on.
	fn adapters(desc: InstanceDesc) -> Wait<'static, Vec<GlAdapter>> {
		Box::pin(async move { GlAdapter::probe(&desc).into_iter().collect() })
	}
}

/// A display with a context the renderer runs on.
#[derive(Debug)]
pub struct GlAdapter {
	info:    AdapterInfo,
	display: Arc<Display>,
}

impl GlAdapter {
	/// The adapter of `desc`'s display; `None` (logged) where EGL (WGL) or
	/// a context the renderer runs on is missing.
	fn probe(desc: &InstanceDesc) -> Option<Self> {
		let es = std::env::var("STENCIL_GL").is_ok_and(|api| api.eq_ignore_ascii_case("es"));
		let (display, current) = Display::open(*desc, es)
			.inspect_err(|e| tracing::debug!(error = %e, "no OpenGL adapter"))
			.ok()?;
		// glow queries these as it starts, and its stand-in for a missing
		// entry point panics.
		if let Some(missing) = [c"glGetString", c"glGetStringi", c"glGetIntegerv"]
			.into_iter()
			.find(|name| display.proc_address(name).is_null())
		{
			tracing::debug!(?missing, "no OpenGL adapter: the GL library lacks an entry point");
			return None;
		}
		// SAFETY: `current` is current on this thread, and EGL (WGL) hands
		// out its GL entry points by name.
		let info = unsafe {
			use glow::HasContext as _;
			let gl = glow::Context::from_loader_function_cstr(|name| display.proc_address(name));
			let vendor = gl.get_parameter_string(glow::VENDOR);
			let renderer = gl.get_parameter_string(glow::RENDERER);
			let version = gl.get_parameter_string(glow::VERSION);
			let parsed = Version::parse(&version).filter(|v| v.runs_renderer());
			// Storage arrays: the main pipelines read three in each stage,
			// the same three in a program (OpenGL ES 3.1 guarantees the
			// vertex stage none). Their fragment stage reads a fourth only
			// where the device has it (`Caps::fragment_storage`).
			let storage = [
				gl.get_parameter_i32(glow::MAX_VERTEX_SHADER_STORAGE_BLOCKS),
				gl.get_parameter_i32(glow::MAX_FRAGMENT_SHADER_STORAGE_BLOCKS),
				gl.get_parameter_i32(glow::MAX_COMBINED_SHADER_STORAGE_BLOCKS),
				gl.get_parameter_i32(glow::MAX_SHADER_STORAGE_BUFFER_BINDINGS),
			]
			.into_iter()
			.min()
			.unwrap_or(0);
			match parsed {
				Some(parsed) if storage >= 3 => {
					Some(info::adapter(&vendor, &renderer, &version, parsed.es))
				},
				_ => {
					tracing::debug!(%renderer, %version, storage, "the OpenGL context cannot run the renderer");
					None
				},
			}
		};
		drop(current);
		Some(Self { info: info?, display })
	}
}

impl Adapter<Gl> for GlAdapter {
	fn info(&self) -> &AdapterInfo {
		&self.info
	}

	fn open(&self, faults: Arc<Faults>) -> Wait<'_, Result<GlDevice, Error>> {
		let display = Arc::clone(&self.display);
		Box::pin(async move {
			let (tx, rx) = flume::unbounded();
			let (ready, answer) = flume::bounded(1);
			let thread_display = Arc::clone(&display);
			let thread = stencil_thread::Builder::new("gl device", stencil_thread::Qos::Interactive)
				.spawn(move || worker::run(thread_display, rx, faults, ready))
				.map_err(|e| {
					Error::Device(stencil_i18n::tr!(
						"error.no_thread_for_the_opengl_device",
						e = e.to_string()
					))
				})?;
			match answer.recv() {
				Ok(Ok(shared)) => Ok(GlDevice {
					tx,
					shared,
					display,
					thread: Some(thread),
					defer_links: self.info.is_llvmpipe(),
				}),
				Ok(Err(e)) => {
					let _ = thread.join();
					Err(e)
				},
				Err(_) => {
					let _ = thread.join();
					Err(Error::Device(
						stencil_i18n::tr!("error.the_opengl_device_s_thread_stopped").into_owned(),
					))
				},
			}
		})
	}
}
