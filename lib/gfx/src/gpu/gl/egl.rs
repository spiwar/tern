//! EGL: the library, the display bound to the window system, the context
//! the device's thread makes current, and window surfaces.

use std::{
	ffi::{CStr, c_void},
	ptr,
	sync::Arc,
};

use khronos_egl as egl;
use parking_lot::Mutex;

#[cfg(target_os = "linux")]
use super::super::types::NativeDisplay;
use super::super::types::{Error, InstanceDesc};

/// libEGL, loaded as the backend starts so machines without it still run.
type Instance = egl::DynamicInstance<egl::EGL1_4>;

/// `EGL_PLATFORM_WAYLAND_KHR`.
#[cfg(target_os = "linux")]
const PLATFORM_WAYLAND: egl::Enum = 0x31d8;
/// `EGL_PLATFORM_XCB_EXT`.
#[cfg(target_os = "linux")]
const PLATFORM_XCB: egl::Enum = 0x31dc;
/// `EGL_PLATFORM_XCB_SCREEN_EXT`.
#[cfg(target_os = "linux")]
const PLATFORM_XCB_SCREEN: egl::Attrib = 0x31de;
/// `EGL_PLATFORM_SURFACELESS_MESA`.
#[cfg(target_os = "linux")]
const PLATFORM_SURFACELESS: egl::Enum = 0x31dd;
/// `EGL_CONTEXT_FLAGS_KHR`.
const CONTEXT_FLAGS_KHR: egl::Int = 0x30fc;
/// `EGL_CONTEXT_OPENGL_DEBUG_BIT_KHR`.
const CONTEXT_DEBUG_BIT_KHR: egl::Int = 0x1;
/// `EGL_CONTEXT_OPENGL_ROBUST_ACCESS_BIT_KHR`.
const CONTEXT_ROBUST_BIT_KHR: egl::Int = 0x4;
/// `EGL_CONTEXT_OPENGL_ROBUST_ACCESS_EXT`.
const ROBUST_ACCESS_EXT: egl::Int = 0x30bf;
/// `EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY_EXT`.
const RESET_STRATEGY_EXT: egl::Int = 0x3138;
/// `EGL_CONTEXT_OPENGL_PROFILE_MASK`.
const PROFILE_MASK: egl::Int = 0x30fd;
/// `EGL_BUFFER_AGE_EXT` (`EGL_EXT_buffer_age`) / `EGL_BUFFER_AGE_KHR`
/// (`EGL_KHR_partial_update`).
const BUFFER_AGE: egl::Int = 0x313d;

/// `eglSwapBuffersWithDamageKHR` / `eglSwapBuffersWithDamageEXT`.
type SwapBuffersWithDamage = unsafe extern "system" fn(
	egl::EGLDisplay,
	egl::EGLSurface,
	*const egl::Int,
	egl::Int,
) -> egl::Boolean;

struct DisplayEntry {
	key:     usize,
	users:   u32,
	version: (i32, i32),
}

/// Initializations of each display, by its pointer: `eglTerminate` ends
/// every user's display at once, so only the last one terminates it.
static DISPLAYS: Mutex<Vec<DisplayEntry>> = Mutex::new(Vec::new());

/// The window system a display presents to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
	/// Offscreen only (Mesa's surfaceless platform or the default display
	/// without windows).
	Offscreen,
	/// A Wayland connection.
	#[cfg(target_os = "linux")]
	Wayland,
	/// An X connection through XCB.
	#[cfg(target_os = "linux")]
	Xcb,
	/// Android's windows.
	#[cfg(target_os = "android")]
	Android,
}

/// Which robustness attributes a context is made with: buffer reads stay in
/// their buffers, and a GPU reset loses the context, which tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Robustness {
	/// EGL 1.5's attributes.
	Core,
	/// `EGL_EXT_create_context_robustness`'s (OpenGL ES).
	Ext,
	/// `EGL_KHR_create_context`'s flag (desktop OpenGL before EGL 1.5).
	Khr,
	/// None offered.
	None,
}

/// An EGL display and how to make contexts and surfaces on it.
pub struct Display {
	lib:          Instance,
	handle:       egl::Display,
	/// EGL's version.
	version:      (i32, i32),
	/// The display's extensions.
	extensions:   String,
	/// The window system the display presents to.
	pub platform: Platform,
	/// The config of contexts (and of every surface without
	/// `EGL_KHR_no_config_context`).
	config:       egl::Config,
	/// Contexts take no config: each surface has its own.
	no_config:    bool,
	/// Contexts are made current without a surface.
	surfaceless:  bool,
	/// Desktop OpenGL rather than OpenGL ES.
	pub desktop:  bool,
	robustness:   Robustness,
	/// Contexts report through `KHR_debug`.
	pub debug:    bool,
	/// `EGL_EXT_buffer_age` or `EGL_KHR_partial_update` is advertised.
	buffer_age:   bool,
	/// `eglSwapBuffersWithDamage{KHR,EXT}`, when advertised and loaded.
	swap_damage:  Option<SwapBuffersWithDamage>,
	/// The chosen API's GL library, for the core entry points
	/// `eglGetProcAddress` need not hand out (before EGL 1.5 without
	/// `EGL_KHR_get_all_proc_addresses`).
	client:       Option<libloading::Library>,
	#[cfg(target_os = "linux")]
	wayland:      Option<Wayland>,
	#[cfg(target_os = "linux")]
	xcb:          Option<Xcb>,
}

// SAFETY: EGL's entry points are thread-safe (EGL 1.4 §3.11), and the
// display and config are process-wide handles.
unsafe impl Send for Display {}
// SAFETY: as for `Send`.
unsafe impl Sync for Display {}

/// The GL library of desktop OpenGL (`desktop`) or OpenGL ES, already
/// loaded by the driver behind EGL where it has one.
fn client_library(desktop: bool) -> Option<libloading::Library> {
	let names: &[&str] = match (desktop, cfg!(target_os = "android")) {
		(_, true) => &["libGLESv2.so"],
		(true, false) => &["libOpenGL.so.0", "libGL.so.1"],
		(false, false) => &["libGLESv2.so.2"],
	};
	names.iter().find_map(|name| {
		// SAFETY: a GL library's initializers have no preconditions, and EGL
		// has loaded it already wherever its driver draws through it.
		unsafe { libloading::Library::new(name) }
			.inspect_err(|e| tracing::debug!(name, error = %e, "no GL library"))
			.ok()
	})
}

impl std::fmt::Debug for Display {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Display")
			.field("version", &self.version)
			.field("platform", &self.platform)
			.field("desktop", &self.desktop)
			.field("robustness", &self.robustness)
			.finish_non_exhaustive()
	}
}

/// A context made current on the calling thread, released (and destroyed)
/// as it drops.
pub struct Current {
	egl:     Arc<Display>,
	/// The context.
	raw:     egl::Context,
	/// The 1×1 surface it is current on without `surfaceless` support.
	pbuffer: Option<egl::Surface>,
	/// The window surface it draws to; `None`: none.
	window:  Option<egl::Surface>,
	/// EGL retains a current surface even after a failed unbind. Pin both
	/// native Wayland objects until a successful switch or context teardown.
	#[cfg(target_os = "linux")]
	wayland: Option<Arc<WaylandWindow>>,
}

impl Display {
	/// The display of `desc`'s window system with what the renderer needs:
	/// desktop OpenGL 4.3 core where offered (unless `es`), else OpenGL ES
	/// 3.1; with a context made current on the calling thread to read what
	/// it runs on.
	pub fn open(desc: InstanceDesc, es: bool) -> Result<(Arc<Self>, Current), String> {
		// SAFETY: loading libEGL runs its initializers, which have no
		// preconditions.
		let lib = unsafe { Instance::load_required() }.map_err(|e| format!("no libEGL: {e}"))?;
		let client = lib
			.query_string(None, egl::EXTENSIONS)
			.map_or_else(|_| String::new(), |ext| ext.to_string_lossy().into_owned());
		let (display, platform) = display(&lib, desc, &client)?;
		let version = initialize(&lib, display)?;
		let mut egl = Self::on(lib, display, version, platform, desc.validate);
		// Dropped on failure, `egl` terminates the display.
		let current = egl.choose(es)?;
		let egl = Arc::new(egl);
		let current = current(Arc::clone(&egl))?;
		Ok((egl, current))
	}

	/// An EGL of `display`, its contexts not chosen yet.
	fn on(
		lib: Instance,
		display: egl::Display,
		version: (i32, i32),
		platform: Platform,
		debug: bool,
	) -> Self {
		let extensions = lib
			.query_string(Some(display), egl::EXTENSIONS)
			.map_or_else(|_| String::new(), |ext| ext.to_string_lossy().into_owned());
		let has = |name: &str| extensions.split_whitespace().any(|ext| ext == name);
		let no_config = has("EGL_KHR_no_config_context") || has("EGL_MESA_configless_context");
		let surfaceless = version >= (1, 5) || has("EGL_KHR_surfaceless_context");
		let buffer_age = has("EGL_EXT_buffer_age") || has("EGL_KHR_partial_update");
		let swap_damage = swap_buffers_with_damage(&lib, &has);
		Self {
			lib,
			handle: display,
			version,
			extensions,
			platform,
			// SAFETY: a null config, replaced by `choose` before use.
			config: unsafe { egl::Config::from_ptr(ptr::null_mut()) },
			no_config,
			surfaceless,
			desktop: false,
			robustness: Robustness::None,
			debug,
			buffer_age,
			swap_damage,
			client: None,
			#[cfg(target_os = "linux")]
			wayland: (platform == Platform::Wayland)
				.then(Wayland::load)
				.flatten(),
			#[cfg(target_os = "linux")]
			xcb: (platform == Platform::Xcb).then(Xcb::load).flatten(),
		}
	}

	/// Whether the display lists extension `name`.
	fn has(&self, name: &str) -> bool {
		self.extensions.split_whitespace().any(|ext| ext == name)
	}

	/// Picks the config and the API, making a first context: a closure that
	/// makes it current once `self` is shared.
	fn choose(
		&mut self,
		es: bool,
	) -> Result<impl FnOnce(Arc<Self>) -> Result<Current, String> + use<>, String> {
		let windows = self.platform != Platform::Offscreen;
		let apis = self
			.lib
			.query_string(Some(self.handle), egl::CLIENT_APIS)
			.map_or_else(|_| String::new(), |apis| apis.to_string_lossy().into_owned());
		let desktop_offered = !es && apis.split_whitespace().any(|api| api == "OpenGL");
		let mut tried = Vec::new();
		for desktop in [true, false] {
			if desktop && !desktop_offered {
				continue;
			}
			let Some(config) = self.config_for(desktop, windows) else {
				tried.push(format!("{}: no RGBA8 config", api_name(desktop)));
				continue;
			};
			self.config = config;
			self.desktop = desktop;
			for robustness in self.robustness_offered() {
				self.robustness = robustness;
				match self.create_context() {
					Ok(context) => {
						self.client = client_library(desktop);
						return Ok(move |egl: Arc<Self>| Current::new(egl, context));
					},
					Err(e) => tried.push(format!("{} {robustness:?}: {e}", api_name(desktop))),
				}
			}
		}
		Err(format!("no OpenGL 4.3 or OpenGL ES 3.1 context ({})", tried.join("; ")))
	}

	/// The robustness attributes to try, best first.
	fn robustness_offered(&self) -> Vec<Robustness> {
		let mut offered = Vec::with_capacity(3);
		if self.desktop {
			if self.version >= (1, 5) {
				offered.push(Robustness::Core);
			}
			if self.has("EGL_KHR_create_context") {
				offered.push(Robustness::Khr);
			}
		} else {
			if self.has("EGL_EXT_create_context_robustness") {
				offered.push(Robustness::Ext);
			}
			if self.version >= (1, 5) {
				offered.push(Robustness::Core);
			}
		}
		offered.push(Robustness::None);
		offered
	}

	/// Selects from every match, reading only the attributes needed to rank it.
	fn choose_config(
		&self,
		attributes: &[egl::Int],
		usage: ConfigUse,
	) -> Result<Option<egl::Config>, egl::Error> {
		let count = self.lib.matching_config_count(self.handle, attributes)?;
		select_config(
			count,
			|configs| self.lib.choose_config(self.handle, attributes, configs),
			usage,
			|config, name| {
				self
					.lib
					.get_config_attrib(self.handle, config, name)
					.unwrap_or(-1)
			},
		)
	}

	/// An RGBA8 config of the API, window-capable where windows present,
	/// with alpha where one has it.
	fn config_for(&self, desktop: bool, windows: bool) -> Option<egl::Config> {
		let renderable = if desktop {
			egl::OPENGL_BIT
		} else {
			egl::OPENGL_ES3_BIT
		};
		let mut surfaces = if windows { egl::WINDOW_BIT } else { 0 };
		if !self.surfaceless {
			surfaces |= egl::PBUFFER_BIT;
		}
		[8, 0].into_iter().find_map(|alpha| {
			let attributes = [
				egl::RED_SIZE,
				8,
				egl::GREEN_SIZE,
				8,
				egl::BLUE_SIZE,
				8,
				egl::ALPHA_SIZE,
				alpha,
				egl::RENDERABLE_TYPE,
				renderable,
				egl::SURFACE_TYPE,
				surfaces,
				egl::NONE,
			];
			// Only a fixed window config also has to receive the frame blit.
			// Keep EGL's alpha-first fallback if there is no exact fit.
			if windows
				&& !self.no_config
				&& alpha == 8
				&& let Ok(config) = self.choose_config(&attributes, ConfigUse::Fixed)
			{
				return config;
			}
			self
				.lib
				.choose_first_config(self.handle, &attributes)
				.ok()
				.flatten()
		})
	}

	/// A context of the chosen API, config and robustness.
	fn create_context(&self) -> Result<egl::Context, egl::Error> {
		self.lib.bind_api(if self.desktop {
			egl::OPENGL_API
		} else {
			egl::OPENGL_ES_API
		})?;
		let mut attributes = if self.desktop {
			vec![
				egl::CONTEXT_MAJOR_VERSION,
				4,
				egl::CONTEXT_MINOR_VERSION,
				3,
				PROFILE_MASK,
				egl::CONTEXT_OPENGL_CORE_PROFILE_BIT,
			]
		} else {
			vec![egl::CONTEXT_MAJOR_VERSION, 3, egl::CONTEXT_MINOR_VERSION, 1]
		};
		let mut flags = 0;
		match self.robustness {
			Robustness::Core => attributes.extend([
				egl::CONTEXT_OPENGL_ROBUST_ACCESS,
				egl::TRUE as egl::Int,
				egl::CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY,
				egl::LOSE_CONTEXT_ON_RESET,
			]),
			Robustness::Ext => attributes.extend([
				ROBUST_ACCESS_EXT,
				egl::TRUE as egl::Int,
				RESET_STRATEGY_EXT,
				egl::LOSE_CONTEXT_ON_RESET,
			]),
			Robustness::Khr => {
				flags |= CONTEXT_ROBUST_BIT_KHR;
				attributes.extend([
					egl::CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY,
					egl::LOSE_CONTEXT_ON_RESET,
				]);
			},
			Robustness::None => {},
		}
		if self.debug {
			if self.version >= (1, 5) {
				attributes.extend([egl::CONTEXT_OPENGL_DEBUG, egl::TRUE as egl::Int]);
			} else if self.has("EGL_KHR_create_context") {
				flags |= CONTEXT_DEBUG_BIT_KHR;
			}
		}
		if flags != 0 {
			attributes.extend([CONTEXT_FLAGS_KHR, flags]);
		}
		attributes.push(egl::NONE);
		let config = if self.no_config {
			// SAFETY: `EGL_NO_CONFIG_KHR` is the null config.
			unsafe { egl::Config::from_ptr(ptr::null_mut()) }
		} else {
			self.config
		};
		self
			.lib
			.create_context(self.handle, config, None, &attributes)
	}

	/// The address of GL or EGL function `name`, from EGL else the API's GL
	/// library; null where there is none.
	pub fn proc_address(&self, name: &CStr) -> *const c_void {
		if let Some(f) = name
			.to_str()
			.ok()
			.and_then(|name| self.lib.get_proc_address(name))
		{
			return f as *const c_void;
		}
		self
			.client
			.as_ref()
			// SAFETY: the symbol is read as an address, never called here.
			.and_then(|lib| unsafe { lib.get::<*const c_void>(name.to_bytes_with_nul()) }.ok())
			.map_or(ptr::null(), |symbol| *symbol)
	}

	/// Makes `context` current on the calling thread, drawing to `surface`
	/// (`None`: no window, the context's offscreen `pbuffer`).
	fn make_current(
		&self,
		context: egl::Context,
		surface: Option<egl::Surface>,
	) -> Result<(), egl::Error> {
		self
			.lib
			.make_current(self.handle, surface, surface, Some(context))
	}

	/// Shows what was drawn into `surface`'s back buffer.
	fn swap(&self, surface: egl::Surface) -> Result<(), egl::Error> {
		self.lib.swap_buffers(self.handle, surface)
	}

	/// Shows what was drawn into `surface`'s back buffer, hinting to the
	/// compositor that only `rects` (bottom-left `[x, y, w, h]` in surface
	/// pixels) changed when `EGL_{KHR,EXT}_swap_buffers_with_damage` is
	/// available; falls back to a full swap otherwise or when `rects` is
	/// `None`.
	fn swap_with_damage(
		&self,
		surface: egl::Surface,
		rects: Option<&[[i32; 4]]>,
	) -> Result<(), egl::Error> {
		if let (Some(swap), Some(rects)) = (self.swap_damage, rects)
			&& let Ok(count) = egl::Int::try_from(rects.len())
		{
			let ptr = if rects.is_empty() {
				ptr::null()
			} else {
				rects.as_ptr().cast::<egl::Int>()
			};
			// SAFETY: `self.handle` and `surface` are valid EGL handles,
			// `swap` was resolved for an advertised swap-with-damage
			// extension, and `ptr` points to `4 * count` valid `EGLint`s
			// (or is null when `count == 0`).
			let ok = unsafe { swap(self.handle.as_ptr(), surface.as_ptr(), ptr, count) };
			if ok == egl::TRUE {
				return Ok(());
			}
			return Err(self.lib.get_error().unwrap_or(egl::Error::BadAccess));
		}
		self.swap(surface)
	}

	/// The surface's current back-buffer dimensions, in pixels, if EGL
	/// reports positive dimensions.
	fn surface_size(&self, surface: egl::Surface) -> Option<[u32; 2]> {
		let w = self
			.lib
			.query_surface(self.handle, surface, egl::WIDTH)
			.ok()?;
		let h = self
			.lib
			.query_surface(self.handle, surface, egl::HEIGHT)
			.ok()?;
		Some([u32::try_from(w).ok()?, u32::try_from(h).ok()?])
	}

	/// The surface's current back-buffer age (`EGL_EXT_buffer_age`), or
	/// `None` when buffer age is unsupported or the query fails.
	fn buffer_age(
		&self,
		surface: egl::Surface,
		#[cfg(target_os = "linux")] before_wayland_query: impl FnOnce(),
	) -> Option<u32> {
		if !self.buffer_age {
			return None;
		}
		// Mesa runs GL commands on a thread of its own (glthread), which
		// may still be allocating the window's back buffer for those sent
		// so far. Asking for the buffer's age allocates it too, without
		// waiting for that thread as a swap does: both then free the same
		// `wl_buffer`, and the process crashes.
		#[cfg(target_os = "linux")]
		if self.platform == Platform::Wayland {
			before_wayland_query();
		}
		let age = self
			.lib
			.query_surface(self.handle, surface, BUFFER_AGE)
			.ok()?;
		u32::try_from(age).ok()
	}

	/// Sets the swap interval of the surface current on the calling thread.
	fn swap_interval(&self, interval: i32) -> Result<(), egl::Error> {
		self.lib.swap_interval(self.handle, interval)
	}

	/// The config window surfaces of `window` take, whether it composites
	/// alpha, and the swap intervals it allows.
	///
	/// # Errors
	/// [`Error::CreateSurface`] for a window of another window system than
	/// the display's, or without a config that draws to it.
	///
	/// # Safety
	/// `window` names a live native window of the display's window system.
	pub unsafe fn window_config(&self, window: Window) -> Result<WindowConfig, Error> {
		let fits = match (self.platform, window) {
			#[cfg(target_os = "linux")]
			(Platform::Wayland, Window::Wayland { .. }) | (Platform::Xcb, Window::Xcb { .. }) => true,
			#[cfg(target_os = "android")]
			(Platform::Android, Window::Android { .. }) => true,
			_ => false,
		};
		if !fits {
			return Err(Error::CreateSurface(stencil_i18n::tr!(
				"error.the_opengl_device_was_opened_for_windows",
				detail = format!("{:?}", self.platform)
			)));
		}
		let config = if self.no_config {
			self.window_config_of(window)?
		} else {
			self.config
		};
		let attribute = |name| {
			self
				.lib
				.get_config_attrib(self.handle, config, name)
				.unwrap_or(0)
		};
		let alpha = attribute(egl::ALPHA_SIZE) == 8;
		tracing::info!(
			id = attribute(egl::CONFIG_ID),
			red = attribute(egl::RED_SIZE),
			green = attribute(egl::GREEN_SIZE),
			blue = attribute(egl::BLUE_SIZE),
			alpha = attribute(egl::ALPHA_SIZE),
			samples = attribute(egl::SAMPLES),
			"gl window config"
		);
		Ok(WindowConfig {
			config,
			translucent: alpha && !cfg!(target_os = "android"),
			alpha,
			intervals: (attribute(egl::MIN_SWAP_INTERVAL), attribute(egl::MAX_SWAP_INTERVAL).max(1)),
		})
	}

	/// The best config of the API for `window`: single-sampled, matching an
	/// X window's visual, with alpha where one has it.
	fn window_config_of(&self, window: Window) -> Result<egl::Config, Error> {
		let renderable = if self.desktop {
			egl::OPENGL_BIT
		} else {
			egl::OPENGL_ES3_BIT
		};
		let base = [
			egl::RED_SIZE,
			8,
			egl::GREEN_SIZE,
			8,
			egl::BLUE_SIZE,
			8,
			egl::RENDERABLE_TYPE,
			renderable,
			egl::SURFACE_TYPE,
			egl::WINDOW_BIT,
			egl::NONE,
		];
		let visual: Option<u32> = match window {
			#[cfg(target_os = "linux")]
			Window::Xcb { connection, window } => self
				.xcb
				.as_ref()
				.and_then(|xcb| xcb.visual(connection, window)),
			_ => None,
		};
		self
			.choose_config(&base, ConfigUse::Window(visual))
			.map_err(|e| Error::CreateSurface(format!("eglChooseConfig: {e}")))?
			.ok_or_else(|| {
				Error::CreateSurface(
					stencil_i18n::tr!("error.no_egl_config_draws_to_the_window").into_owned(),
				)
			})
	}

	/// A window surface of `window` (`size` px for Wayland's window).
	///
	/// # Safety
	/// `window` names a live native window of the display's window system.
	pub unsafe fn window_surface(
		self: &Arc<Self>,
		window: Window,
		config: &WindowConfig,
		size: [u32; 2],
		#[cfg(target_os = "linux")] commits: Option<&Arc<stencil_thread::CommitGate>>,
	) -> Result<WindowSurface, Error> {
		let failed = |e: egl::Error| Error::CreateSurface(format!("eglCreateWindowSurface: {e}"));
		#[cfg(target_os = "linux")]
		let attributes =
			[egl::RENDER_BUFFER as egl::Attrib, egl::BACK_BUFFER as egl::Attrib, egl::ATTRIB_NONE];
		match window {
			#[cfg(target_os = "linux")]
			Window::Wayland { surface } => {
				let commits = commits.expect("a Wayland target always supplies its commit gate");
				let wayland = self.wayland.as_ref().ok_or_else(|| {
					Error::CreateSurface(stencil_i18n::tr!("error.no_libwayland_egl").into_owned())
				})?;
				// SAFETY: `surface` is a live `wl_surface` (the caller's
				// contract).
				let native = unsafe { wayland.create(surface, size) };
				if native.is_null() {
					return Err(Error::CreateSurface(
						stencil_i18n::tr!("error.wl_egl_window_create_failed").into_owned(),
					));
				}
				// SAFETY: `native` is the `wl_egl_window` just made, of the
				// display's Wayland connection.
				let raw = unsafe { self.platform_surface(config.config, native, &attributes) };
				match raw {
					Ok(raw) => Ok(WindowSurface {
						raw,
						wayland: Some(Arc::new(WaylandWindow {
							display: Arc::clone(self),
							raw,
							native,
							_commits: Arc::clone(commits),
						})),
					}),
					Err(e) => {
						// SAFETY: made above, used by nothing.
						unsafe { wayland.destroy(native) };
						Err(failed(e))
					},
				}
			},
			#[cfg(target_os = "linux")]
			Window::Xcb { window, .. } => {
				let mut id = window;
				// SAFETY: EGL_EXT_platform_xcb takes a pointer to the
				// `xcb_window_t`, read during the call.
				let raw = unsafe {
					self.platform_surface(config.config, ptr::from_mut(&mut id).cast(), &attributes)
				};
				Ok(WindowSurface { raw: raw.map_err(failed)?, wayland: None })
			},
			#[cfg(target_os = "android")]
			Window::Android { window } => {
				// Android sizes the surface to its window.
				let _ = size;
				let format = self
					.lib
					.get_config_attrib(self.handle, config.config, egl::NATIVE_VISUAL_ID)
					.unwrap_or(0);
				// SAFETY: `window` is a live `ANativeWindow` (the caller's
				// contract); 0×0 keeps its size.
				unsafe { ANativeWindow_setBuffersGeometry(window, 0, 0, format) };
				// SAFETY: as above.
				let raw = unsafe {
					self.lib.create_window_surface(
						self.handle,
						config.config,
						window.cast(),
						Some(&[egl::RENDER_BUFFER, egl::BACK_BUFFER, egl::NONE]),
					)
				};
				Ok(WindowSurface { raw: raw.map_err(failed)? })
			},
			Window::None(never) => match never {},
		}
	}

	/// `eglCreatePlatformWindowSurface` of EGL 1.5.
	///
	/// # Safety
	/// `native` is what the display's platform takes as a window.
	#[cfg(target_os = "linux")]
	unsafe fn platform_surface(
		&self,
		config: egl::Config,
		native: *mut c_void,
		attributes: &[egl::Attrib],
	) -> Result<egl::Surface, egl::Error> {
		let lib = self
			.lib
			.upcast::<egl::EGL1_5>()
			.ok_or(egl::Error::BadDisplay)?;
		// SAFETY: the caller's contract.
		unsafe { lib.create_platform_window_surface(self.handle, config, native, attributes) }
	}

	/// Resizes a Wayland window surface's window to `size` px; other
	/// windows size their surfaces themselves.
	#[cfg_attr(
		not(target_os = "linux"),
		expect(
			clippy::unused_self,
			clippy::missing_const_for_fn,
			reason = "only Wayland windows are resized"
		)
	)]
	pub fn resize(&self, surface: &WindowSurface, size: [u32; 2]) {
		#[cfg(target_os = "linux")]
		if let (Some(wayland), Some(window)) = (&self.wayland, &surface.wayland) {
			// SAFETY: the `wl_egl_window` lives as long as the surface.
			unsafe { wayland.resize(window.native, size) };
		}
		#[cfg(not(target_os = "linux"))]
		let _ = (surface, size);
	}

	/// Releases the worker's window. On Wayland `Current` may still hold it.
	pub fn destroy_surface(&self, surface: WindowSurface) {
		#[cfg(target_os = "linux")]
		if let Some(window) = surface.wayland {
			drop(window);
			return;
		}
		self.destroy_raw(surface.raw);
	}

	fn destroy_raw(&self, raw: egl::Surface) {
		if let Err(e) = self.lib.destroy_surface(self.handle, raw) {
			tracing::warn!(error = %e, "eglDestroySurface failed");
		}
	}
}

impl Drop for Display {
	fn drop(&mut self) {
		terminate(&self.lib, self.handle);
	}
}

/// Loads `eglSwapBuffersWithDamageKHR` or `eglSwapBuffersWithDamageEXT`
/// only when the matching EGL display extension is advertised.
fn swap_buffers_with_damage(
	lib: &Instance,
	has: &dyn Fn(&str) -> bool,
) -> Option<SwapBuffersWithDamage> {
	let load = |ext: &str, symbol: &str| {
		has(ext)
			.then(|| lib.get_proc_address(symbol))
			.flatten()
			.map(|f| {
				// SAFETY: `eglGetProcAddress` returned the entry point for
				// `eglSwapBuffersWithDamage{KHR,EXT}`, whose C signature is
				// `EGLBoolean (EGLDisplay, EGLSurface, const EGLint*, EGLint)`.
				unsafe { std::mem::transmute::<extern "system" fn(), SwapBuffersWithDamage>(f) }
			})
	};
	load("EGL_KHR_swap_buffers_with_damage", "eglSwapBuffersWithDamageKHR")
		.or_else(|| load("EGL_EXT_swap_buffers_with_damage", "eglSwapBuffersWithDamageEXT"))
}

/// A context restricted to a single config, or a separately chosen window
/// surface (with its X11 visual when known).
#[derive(Clone, Copy)]
enum ConfigUse {
	Fixed,
	Window(Option<u32>),
}

/// EGL writes at most the vector's capacity. Keep its order on ties and
/// stop querying the driver as soon as a single-sampled RGBA8 config fits.
fn select_config<C: Copy>(
	count: usize,
	choose: impl FnOnce(&mut Vec<C>) -> Result<(), egl::Error>,
	usage: ConfigUse,
	attribute: impl Fn(C, egl::Int) -> egl::Int,
) -> Result<Option<C>, egl::Error> {
	let mut configs = Vec::with_capacity(count);
	choose(&mut configs)?;
	let mut best = None;
	for &config in &configs {
		let get = |name| attribute(config, name);
		// Blitting a frame to a multisampled window fails, leaving it black.
		if get(egl::SAMPLE_BUFFERS) != 0
			|| matches!(usage, ConfigUse::Window(Some(v)) if get(egl::NATIVE_VISUAL_ID) != v as i32)
		{
			continue;
		}
		let alpha = get(egl::ALPHA_SIZE) == 8;
		let rgb = get(egl::RED_SIZE) == 8 && get(egl::GREEN_SIZE) == 8 && get(egl::BLUE_SIZE) == 8;
		if alpha && rgb {
			return Ok(Some(config));
		}
		let rank = (alpha, rgb);
		if best.is_none_or(|(previous, _)| rank > previous) {
			best = Some((rank, config));
		}
	}
	Ok(match usage {
		ConfigUse::Fixed => configs.first().copied(),
		ConfigUse::Window(_) => best.map(|(_, config)| config),
	})
}

/// The name of an API in messages.
const fn api_name(desktop: bool) -> &'static str {
	if desktop {
		"OpenGL 4.3"
	} else {
		"OpenGL ES 3.1"
	}
}

/// The display `desc` asks for.
#[cfg(target_os = "linux")]
fn display(
	lib: &Instance,
	desc: InstanceDesc,
	client: &str,
) -> Result<(egl::Display, Platform), String> {
	let has = |name: &str| client.split_whitespace().any(|ext| ext == name);
	let lib15 = lib.upcast::<egl::EGL1_5>().ok_or("EGL 1.5 is missing")?;
	let (platform, native, attributes, kind) = match desc.display {
		Some(NativeDisplay::Wayland(display)) => {
			if !has("EGL_EXT_platform_wayland") && !has("EGL_KHR_platform_wayland") {
				return Err("EGL cannot present to Wayland".to_owned());
			}
			(PLATFORM_WAYLAND, display.as_ptr(), vec![egl::ATTRIB_NONE], Platform::Wayland)
		},
		Some(NativeDisplay::Xcb(connection, screen)) => {
			if !has("EGL_EXT_platform_xcb") {
				return Err("EGL cannot present to XCB".to_owned());
			}
			let attributes = vec![PLATFORM_XCB_SCREEN, screen as egl::Attrib, egl::ATTRIB_NONE];
			(PLATFORM_XCB, connection.as_ptr(), attributes, Platform::Xcb)
		},
		None if has("EGL_MESA_platform_surfaceless") => {
			(PLATFORM_SURFACELESS, egl::DEFAULT_DISPLAY, vec![egl::ATTRIB_NONE], Platform::Offscreen)
		},
		None => {
			// SAFETY: the default display needs no native one.
			let display =
				unsafe { lib.get_display(egl::DEFAULT_DISPLAY) }.ok_or("no default EGL display")?;
			return Ok((display, Platform::Offscreen));
		},
	};
	// SAFETY: `native` is the live connection of `platform` the caller passed
	// (its contract), or the default display.
	let display = unsafe { lib15.get_platform_display(platform, native, &attributes) }
		.map_err(|e| format!("eglGetPlatformDisplay: {e}"))?;
	Ok((display, kind))
}

/// The display `desc` asks for: Android has one.
#[cfg(target_os = "android")]
fn display(lib: &Instance, _: InstanceDesc, _: &str) -> Result<(egl::Display, Platform), String> {
	// SAFETY: the default display needs no native one.
	let display =
		unsafe { lib.get_display(egl::DEFAULT_DISPLAY) }.ok_or("no default EGL display")?;
	Ok((display, Platform::Android))
}

/// Initializes `display`, counting its users.
fn initialize(lib: &Instance, display: egl::Display) -> Result<(i32, i32), String> {
	let key = display.as_ptr() as usize;
	let mut displays = DISPLAYS.lock();
	if let Some(entry) = displays.iter_mut().find(|entry| entry.key == key) {
		entry.users += 1;
		return Ok(entry.version);
	}
	let version = lib
		.initialize(display)
		.map_err(|e| format!("eglInitialize: {e}"))?;
	displays.push(DisplayEntry { key, users: 1, version });
	Ok(version)
}

/// Terminates `display` once its last user goes.
fn terminate(lib: &Instance, display: egl::Display) {
	let key = display.as_ptr() as usize;
	let mut displays = DISPLAYS.lock();
	let Some(at) = displays.iter().position(|entry| entry.key == key) else {
		return;
	};
	displays[at].users -= 1;
	if displays[at].users == 0 {
		displays.swap_remove(at);
		if let Err(e) = lib.terminate(display) {
			tracing::warn!(error = %e, "eglTerminate failed");
		}
	}
}

impl Current {
	/// A context of `display`'s API, config and robustness, made current
	/// on the calling thread.
	pub fn create(display: Arc<Display>) -> Result<Self, String> {
		let raw = display
			.create_context()
			.map_err(|e| format!("eglCreateContext: {e}"))?;
		Self::new(display, raw)
	}

	/// Makes `raw` current on the calling thread.
	fn new(egl: Arc<Display>, raw: egl::Context) -> Result<Self, String> {
		let pbuffer = if egl.surfaceless {
			None
		} else {
			let attributes = [egl::WIDTH, 1, egl::HEIGHT, 1, egl::NONE];
			match egl
				.lib
				.create_pbuffer_surface(egl.handle, egl.config, &attributes)
			{
				Ok(pbuffer) => Some(pbuffer),
				Err(e) => {
					let _ = egl.lib.destroy_context(egl.handle, raw);
					return Err(format!("eglCreatePbufferSurface: {e}"));
				},
			}
		};
		let current = Self {
			egl,
			raw,
			pbuffer,
			window: None,
			#[cfg(target_os = "linux")]
			wayland: None,
		};
		current
			.egl
			.make_current(raw, current.pbuffer)
			.map_err(|e| format!("eglMakeCurrent: {e}"))?;
		Ok(current)
	}

	/// The display it is current on.
	pub const fn display(&self) -> &Arc<Display> {
		&self.egl
	}

	/// Makes it current with no window to draw to.
	pub fn offscreen(&mut self) -> Result<(), String> {
		self
			.egl
			.make_current(self.raw, self.pbuffer)
			.map_err(|e| format!("eglMakeCurrent: {e}"))?;
		self.window = None;
		#[cfg(target_os = "linux")]
		drop(self.wayland.take());
		Ok(())
	}

	/// Whether it draws to `surface`.
	pub fn drawing_to(&self, surface: &WindowSurface) -> bool {
		self.window == Some(surface.raw)
	}

	/// Makes it draw to `surface`, unless it does. A failure (Mesa's Intel
	/// driver under Wayland sets no error: the vendored khronos-egl says
	/// `BadAccess`) attempts to leave it current without a window. A
	/// failed switch keeps the last successful binding alive.
	pub fn draw_to(&mut self, surface: &WindowSurface) -> Result<(), String> {
		if self.drawing_to(surface) {
			return Ok(());
		}
		match self.egl.make_current(self.raw, Some(surface.raw)) {
			Ok(()) => {
				self.window = Some(surface.raw);
				#[cfg(target_os = "linux")]
				self.wayland.clone_from(&surface.wayland);
				Ok(())
			},
			Err(e) => {
				let _ = self.offscreen();
				Err(format!("eglMakeCurrent: {e}"))
			},
		}
	}

	/// Sets the swap interval of the window it draws to.
	pub fn swap_interval(&self, interval: i32) -> Result<(), String> {
		self
			.egl
			.swap_interval(interval)
			.map_err(|e| format!("eglSwapInterval: {e}"))
	}

	/// The current window surface's actual back-buffer size, in pixels.
	pub fn surface_size(&self, surface: &WindowSurface) -> Option<[u32; 2]> {
		self.egl.surface_size(surface.raw)
	}

	/// The current back buffer's age (`EGL_EXT_buffer_age`), or `None` when
	/// unsupported or unavailable. Must be called while `surface` is current
	/// and before drawing to its default framebuffer.
	pub fn buffer_age(
		&self,
		surface: &WindowSurface,
		#[cfg(target_os = "linux")] before_wayland_query: impl FnOnce(),
	) -> Option<u32> {
		self.egl.buffer_age(
			surface.raw,
			#[cfg(target_os = "linux")]
			before_wayland_query,
		)
	}

	/// Shows what was drawn into `surface`'s back buffer, passing bottom-left
	/// compositor damage rects when supported and given.
	pub fn swap(&self, surface: &WindowSurface, damage: Option<&[[i32; 4]]>) -> Result<(), String> {
		self
			.egl
			.swap_with_damage(surface.raw, damage)
			.map_err(|e| format!("eglSwapBuffers: {e}"))
	}
}

impl Drop for Current {
	fn drop(&mut self) {
		#[cfg(target_os = "linux")]
		let _presenting = crate::gpu::presenting();
		let egl = &self.egl;
		let _ = egl.lib.make_current(egl.handle, None, None, None);
		let _ = egl.lib.destroy_context(egl.handle, self.raw);
		if let Some(pbuffer) = self.pbuffer {
			let _ = egl.lib.destroy_surface(egl.handle, pbuffer);
		}
		let _ = egl.lib.release_thread();
	}
}

#[cfg(target_os = "android")]
impl Display {
	fn create_offscreen_context(&mut self) -> Result<egl::Context, String> {
		self
			.lib
			.bind_api(egl::OPENGL_ES_API)
			.map_err(|e| format!("eglBindAPI: {e}"))?;
		let attributes = [
			egl::RENDERABLE_TYPE,
			egl::OPENGL_ES3_BIT,
			egl::SURFACE_TYPE,
			egl::PBUFFER_BIT,
			egl::NONE,
		];
		let config = self
			.lib
			.choose_first_config(self.handle, &attributes)
			.map_err(|e| format!("eglChooseConfig: {e}"))?
			.ok_or("no GLES 3 pbuffer configuration")?;
		self.config = config;
		self.surfaceless = false;
		let context = self
			.lib
			.create_context(self.handle, config, None, &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE])
			.map_err(|e| format!("eglCreateContext: {e}"))?;
		self.client = client_library(false);
		Ok(context)
	}
}

/// An offscreen OpenGL ES 3 context on Android's shared default display, bound
/// to the calling thread, for hardware-buffer import outside the renderer.
#[cfg(target_os = "android")]
pub struct Offscreen {
	current: Current,
}

#[cfg(target_os = "android")]
impl Offscreen {
	/// Makes an ES3 context current on the calling thread over the shared
	/// display; errors on a prior current context, a missing ES3 pbuffer config,
	/// or missing EGL image extensions.
	pub fn open() -> Result<Self, String> {
		// SAFETY: loading libEGL runs its initializers, which have no
		// preconditions.
		let lib = unsafe { Instance::load_required() }.map_err(|e| format!("no libEGL: {e}"))?;
		if lib.get_current_context().is_some() {
			return Err("an EGL context is already current on this thread".to_owned());
		}
		// SAFETY: the default display needs no native one.
		let display =
			unsafe { lib.get_display(egl::DEFAULT_DISPLAY) }.ok_or("no default EGL display")?;
		let version = initialize(&lib, display)?;
		let mut egl = Display::on(lib, display, version, Platform::Android, false);
		for required in ["EGL_KHR_image_base", "EGL_ANDROID_image_native_buffer"] {
			if !egl.has(required) {
				return Err(format!("missing {required}"));
			}
		}
		let context = egl.create_offscreen_context()?;
		let current = Current::new(Arc::new(egl), context)?;
		Ok(Self { current })
	}

	/// The address of GL or EGL function `name` (null where none); callable only
	/// with this context current on this thread.
	pub fn proc_address(&self, name: &CStr) -> *const c_void {
		self.current.display().proc_address(name)
	}

	/// The display's raw handle for EGL calls via [`Self::proc_address`] entry
	/// points; valid while this lives on its thread.
	pub fn display(&self) -> egl::EGLDisplay {
		self.current.display().handle.as_ptr()
	}

	/// The error of the last EGL call on the calling thread, for diagnostics.
	pub fn last_error(&self) -> Option<egl::Error> {
		self.current.display().lib.get_error()
	}
}

/// A native window a surface presents to.
#[derive(Clone, Copy, Debug)]
pub enum Window {
	/// A `wl_surface`.
	#[cfg(target_os = "linux")]
	Wayland {
		/// The `wl_surface`.
		surface: *mut c_void,
	},
	/// An X window.
	#[cfg(target_os = "linux")]
	Xcb {
		/// Its `xcb_connection_t`.
		connection: *mut c_void,
		/// The `xcb_window_t`.
		window:     u32,
	},
	/// An `ANativeWindow`.
	#[cfg(target_os = "android")]
	Android {
		/// The `ANativeWindow`.
		window: *mut c_void,
	},
	/// Never made: keeps the match exhaustive on every system.
	#[expect(dead_code, reason = "uninhabited")]
	None(std::convert::Infallible),
}

// SAFETY: the window system objects are thread-safe (libwayland, libxcb)
// or used from one thread at a time (an `ANativeWindow` by EGL), and the
// caller keeps them alive.
unsafe impl Send for Window {}
// SAFETY: as for `Send`.
unsafe impl Sync for Window {}

/// How a window's surfaces are made.
#[derive(Clone, Copy, Debug)]
pub struct WindowConfig {
	config:          egl::Config,
	/// The window system composites its alpha.
	pub translucent: bool,
	/// It has alpha, which an opaque surface must keep at 1.
	pub alpha:       bool,
	/// The least and most swap intervals it allows.
	pub intervals:   (i32, i32),
}

#[cfg(all(test, target_os = "linux"))]
impl WindowConfig {
	/// The config of a surface no display ever makes, for tests without EGL.
	pub fn stub() -> Self {
		Self {
			// SAFETY: no EGL call gets it.
			config:      unsafe { egl::Config::from_ptr(std::ptr::null_mut()) },
			translucent: false,
			alpha:       false,
			intervals:   (0, 1),
		}
	}
}

// SAFETY: a config is a process-wide handle of the display.
unsafe impl Send for WindowConfig {}
// SAFETY: as for `Send`.
unsafe impl Sync for WindowConfig {}

/// An EGL window surface.
#[derive(Debug)]
pub struct WindowSurface {
	/// The surface.
	raw:     egl::Surface,
	/// Owns both the EGL surface and its native window on Wayland.
	#[cfg(target_os = "linux")]
	wayland: Option<Arc<WaylandWindow>>,
}

// SAFETY: EGL surfaces are process-wide handles, and the `wl_egl_window`
// is only touched by the device's thread, one call at a time.
unsafe impl Send for WindowSurface {}

/// Shared only by the configured surface and its current binding. The last
/// owner can be `Current` (unbind failed) or a late `SurfaceState` (worker
/// already quit). Either way the display and proxy must outlive both.
#[cfg(target_os = "linux")]
#[derive(Debug)]
struct WaylandWindow {
	display:  Arc<Display>,
	raw:      egl::Surface,
	native:   *mut c_void,
	_commits: Arc<stencil_thread::CommitGate>,
}

#[cfg(target_os = "linux")]
// SAFETY: only the GL worker binds or resizes the window. It holds a strong
// reference while current. EGL allows destruction from another thread once
// unbound, and the last owner has exclusive access to the native window.
unsafe impl Send for WaylandWindow {}
#[cfg(target_os = "linux")]
// SAFETY: as for `Send`; the shared references only pin the handles.
unsafe impl Sync for WaylandWindow {}

#[cfg(target_os = "linux")]
impl Drop for WaylandWindow {
	fn drop(&mut self) {
		let _presenting = crate::gpu::presenting();
		self.display.destroy_raw(self.raw);
		if let Some(wayland) = &self.display.wayland {
			// SAFETY: EGL is finished with the window. `_commits` still
			// holds the underlying wl_surface until this returns.
			unsafe { wayland.destroy(self.native) };
		}
	}
}

#[cfg(target_os = "android")]
#[link(name = "android")]
unsafe extern "C" {
	fn ANativeWindow_setBuffersGeometry(
		window: *mut c_void,
		width: i32,
		height: i32,
		format: i32,
	) -> i32;
}

/// libwayland-egl, loaded where windows are Wayland's.
#[cfg(target_os = "linux")]
struct Wayland {
	create:  unsafe extern "C" fn(*mut c_void, i32, i32) -> *mut c_void,
	resize:  unsafe extern "C" fn(*mut c_void, i32, i32, i32, i32),
	destroy: unsafe extern "C" fn(*mut c_void),
	_lib:    libloading::Library,
}

#[cfg(target_os = "linux")]
impl Wayland {
	/// The library, if installed.
	fn load() -> Option<Self> {
		// SAFETY: libwayland-egl's initializers have no preconditions, and
		// the symbols have the C signatures declared here.
		unsafe {
			let lib = libloading::Library::new("libwayland-egl.so.1")
				.inspect_err(|e| tracing::warn!(error = %e, "no libwayland-egl"))
				.ok()?;
			Some(Self {
				create:  *lib.get(b"wl_egl_window_create\0").ok()?,
				resize:  *lib.get(b"wl_egl_window_resize\0").ok()?,
				destroy: *lib.get(b"wl_egl_window_destroy\0").ok()?,
				_lib:    lib,
			})
		}
	}

	/// A `wl_egl_window` of `size` over `surface`.
	///
	/// # Safety
	/// `surface` is a live `wl_surface`.
	unsafe fn create(&self, surface: *mut c_void, size: [u32; 2]) -> *mut c_void {
		// SAFETY: the caller's contract.
		unsafe { (self.create)(surface, size[0] as i32, size[1] as i32) }
	}

	/// Resizes `window`.
	///
	/// # Safety
	/// `window` is a live `wl_egl_window`.
	unsafe fn resize(&self, window: *mut c_void, size: [u32; 2]) {
		// SAFETY: the caller's contract.
		unsafe { (self.resize)(window, size[0] as i32, size[1] as i32, 0, 0) }
	}

	/// Destroys `window`.
	///
	/// # Safety
	/// `window` is a live `wl_egl_window` no surface uses.
	unsafe fn destroy(&self, window: *mut c_void) {
		// SAFETY: the caller's contract.
		unsafe { (self.destroy)(window) }
	}
}

/// The part of libxcb that tells a window's visual.
#[cfg(target_os = "linux")]
struct Xcb {
	attributes: unsafe extern "C" fn(*mut c_void, u32) -> u32,
	reply:      unsafe extern "C" fn(*mut c_void, u32, *mut *mut c_void) -> *mut AttributesReply,
	_lib:       libloading::Library,
}

/// The head of `xcb_get_window_attributes_reply_t`.
#[cfg(target_os = "linux")]
#[repr(C)]
struct AttributesReply {
	response_type: u8,
	backing_store: u8,
	sequence:      u16,
	length:        u32,
	visual:        u32,
}

#[cfg(target_os = "linux")]
impl Xcb {
	/// The library (already loaded by whoever made the connection).
	fn load() -> Option<Self> {
		// SAFETY: libxcb's initializers have no preconditions, and the
		// symbols have the C signatures declared here (a cookie is a struct
		// of one `unsigned int`).
		unsafe {
			let lib = libloading::Library::new("libxcb.so.1")
				.inspect_err(|e| tracing::warn!(error = %e, "no libxcb"))
				.ok()?;
			Some(Self {
				attributes: *lib.get(b"xcb_get_window_attributes\0").ok()?,
				reply:      *lib.get(b"xcb_get_window_attributes_reply\0").ok()?,
				_lib:       lib,
			})
		}
	}

	/// The visual of `window`, unless the server says nothing.
	fn visual(&self, connection: *mut c_void, window: u32) -> Option<u32> {
		// SAFETY: `connection` is the live connection of the window (the
		// surface's contract); the reply is malloc'ed, freed here.
		unsafe {
			let cookie = (self.attributes)(connection, window);
			let mut error = ptr::null_mut();
			let reply = (self.reply)(connection, cookie, &raw mut error);
			if !error.is_null() {
				libc::free(error);
			}
			if reply.is_null() {
				return None;
			}
			let visual = (*reply).visual;
			libc::free(reply.cast());
			Some(visual)
		}
	}
}

#[cfg(test)]
mod tests {
	use super::{ConfigUse, egl, select_config};

	#[derive(Clone, Copy)]
	struct ConfigAttrs {
		red:              i32,
		green:            i32,
		blue:             i32,
		alpha:            i32,
		sample_buffers:   i32,
		native_visual_id: i32,
	}

	/// Like eglChooseConfig, expose matching handles only up to the
	/// capacity the caller supplied. A handle here indexes the driver's list.
	fn select(configs: &[ConfigAttrs], usage: ConfigUse) -> Option<usize> {
		select_config(
			configs.len(),
			|out| {
				out.extend(0..configs.len().min(out.capacity()));
				Ok(())
			},
			usage,
			|i, name| {
				let c = configs[i];
				match name {
					egl::RED_SIZE => c.red,
					egl::GREEN_SIZE => c.green,
					egl::BLUE_SIZE => c.blue,
					egl::ALPHA_SIZE => c.alpha,
					egl::SAMPLE_BUFFERS => c.sample_buffers,
					egl::NATIVE_VISUAL_ID => c.native_visual_id,
					_ => unreachable!(),
				}
			},
		)
		.unwrap()
	}

	fn pick_config(configs: &[ConfigAttrs], visual: Option<u32>) -> Option<usize> {
		select(configs, ConfigUse::Window(visual))
	}

	const fn cfg(red: i32, green: i32, blue: i32, alpha: i32) -> ConfigAttrs {
		ConfigAttrs { red, green, blue, alpha, sample_buffers: 0, native_visual_id: 0 }
	}

	#[test]
	fn picks_rgba8_past_64_configs() {
		// Mirror Mesa 26.2.4's EGL 1.5 sort order: wider R+G+B formats come
		// before 8-8-8-8, pushing all RGBA8 configs past index 64.
		let mut configs = Vec::with_capacity(120);
		configs.extend(std::iter::repeat_n(cfg(16, 16, 16, 0), 20));
		configs.extend(std::iter::repeat_n(cfg(16, 16, 16, 16), 20));
		configs.extend(std::iter::repeat_n(cfg(10, 10, 10, 0), 20));
		configs.extend(std::iter::repeat_n(cfg(10, 10, 10, 2), 20));
		configs.extend(std::iter::repeat_n(cfg(8, 8, 8, 0), 20));
		configs.extend(std::iter::repeat_n(cfg(8, 8, 8, 8), 20));

		assert_eq!(pick_config(&configs, None), Some(100));
	}

	#[test]
	fn fixed_context_keeps_egls_first_alpha_match_unless_rgba8_fits() {
		let wide = [cfg(16, 16, 16, 16), cfg(10, 10, 10, 8)];
		assert_eq!(select(&wide, ConfigUse::Fixed), Some(0));
		let exact = [wide[0], wide[1], cfg(8, 8, 8, 8)];
		assert_eq!(select(&exact, ConfigUse::Fixed), Some(2));
	}

	#[test]
	fn skips_multisampled_rgba8() {
		let multisampled = ConfigAttrs { sample_buffers: 1, ..cfg(8, 8, 8, 8) };
		let single = cfg(8, 8, 8, 8);

		assert_eq!(pick_config(&[multisampled, single], None), Some(1));
		assert_eq!(pick_config(&[multisampled], None), None);
	}

	#[test]
	fn filters_strictly_by_x11_visual() {
		let configs = [
			ConfigAttrs { native_visual_id: 0x21, ..cfg(8, 8, 8, 0) },
			ConfigAttrs { sample_buffers: 1, native_visual_id: 0x42, ..cfg(8, 8, 8, 8) },
			ConfigAttrs { native_visual_id: 0x42, ..cfg(8, 8, 8, 8) },
		];

		assert_eq!(pick_config(&configs, Some(0x21)), Some(0));
		assert_eq!(pick_config(&configs, Some(0x42)), Some(2));
		assert_eq!(pick_config(&configs, Some(0x99)), None);
	}

	#[test]
	fn falls_back_to_rgb8_then_wider_without_alpha8() {
		let rgb8 = [cfg(16, 16, 16, 0), cfg(10, 10, 10, 2), cfg(8, 8, 8, 0)];
		assert_eq!(pick_config(&rgb8, None), Some(2));

		let wide_only = [cfg(10, 10, 10, 0), cfg(16, 16, 16, 0)];
		assert_eq!(pick_config(&wide_only, None), Some(0));

		let non_rgb8_alpha8 = [cfg(8, 8, 8, 0), cfg(10, 10, 10, 8)];
		assert_eq!(pick_config(&non_rgb8_alpha8, None), Some(1));

		let rgba8_over_wide_alpha8 = [cfg(10, 10, 10, 8), cfg(8, 8, 8, 8)];
		assert_eq!(pick_config(&rgba8_over_wide_alpha8, None), Some(1));
	}

	#[test]
	fn preserves_egl_order_on_ties() {
		let configs = [cfg(10, 10, 10, 0), cfg(8, 8, 8, 8), cfg(8, 8, 8, 8), cfg(8, 8, 8, 8)];
		assert_eq!(pick_config(&configs, None), Some(1));
	}
}
