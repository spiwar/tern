//! Window presentation target: a `CAMetalLayer` on macOS and iOS, a Win32
//! window (a DXGI flip-model swapchain on a `DirectComposition` visual over
//! its client area, below its child windows) on Windows, a Wayland surface
//! or an X window on Linux, an `ANativeWindow` on Android, an HTML canvas on
//! wasm32.

#[cfg(windows)]
use std::num::NonZeroIsize;
#[cfg(target_os = "linux")]
use std::num::NonZeroU32;
#[cfg(any(windows, target_os = "linux", target_os = "android"))]
use std::time::Duration;
#[cfg(any(
	target_os = "macos",
	target_os = "ios",
	target_os = "linux",
	target_os = "android"
))]
use std::{ffi::c_void, ptr::NonNull};

#[cfg(native)]
use crate::canvas::Showing;
use crate::{
	Error, Gpu, RenderOptions,
	gpu::{self, Format, Pacing, SurfaceConfig, SurfaceTarget},
};

/// What became of a frame [`Renderer::present`](crate::Renderer::present)
/// was asked to present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presented {
	/// It is on its way to the screen, or already there: a window frame that
	/// changed nothing since the last one shown presents nothing
	/// ([`Renderer::present`](crate::Renderer::present)).
	Shown,
	/// Skipped: the surface is unconfigured (zero size) or occluded. A
	/// resize or the window showing again brings the next frame.
	Hidden,
	/// Skipped: no drawable came in time, or the surface stayed outdated.
	/// Nothing else asks for the next frame, so the caller should.
	Late,
}

/// Owner of drawable presentation on an Apple window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentationMode {
	/// Metal may schedule a present off the window thread.
	AsyncCourier,
	/// Present on the thread committing the Core Animation transaction.
	SyncTransaction,
}

impl PresentationMode {
	/// Live resizing presents inside the window's transaction.
	pub const fn for_resize(live: bool) -> Self {
		if live {
			Self::SyncTransaction
		} else {
			Self::AsyncCourier
		}
	}

	#[cfg(any(test, target_os = "macos", target_os = "ios"))]
	pub(crate) fn transition(
		self,
		next: Self,
		drain: impl FnOnce(),
		switch: impl FnOnce(Self),
	) -> Self {
		if self != next {
			drain();
			switch(next);
		}
		next
	}
}

#[cfg(test)]
#[test]
fn presentation_mode_drains_before_switching_and_never_for_the_same_mode() {
	use std::cell::Cell;
	let step = Cell::new(0);
	let switched = PresentationMode::AsyncCourier.transition(
		PresentationMode::SyncTransaction,
		|| assert_eq!(step.replace(1), 0),
		|next| {
			assert_eq!(next, PresentationMode::SyncTransaction);
			assert_eq!(step.replace(2), 1);
		},
	);
	assert_eq!((step.get(), switched), (2, PresentationMode::SyncTransaction));
	switched.transition(switched, || panic!("already synchronous"), |_| panic!("unexpected toggle"));
}

/// What [`Surface::acquire`] got.
pub enum Acquired {
	/// A drawable to draw and present.
	Drawable(gpu::Drawable),
	/// Nothing this refresh ([`Presented::Hidden`] or [`Presented::Late`]).
	Skip(Presented),
}

/// How long a new configuration waits for a present under way (the
/// courier's, or one on the OpenGL device's thread) before it is left to a
/// later frame: about a refresh, so a resize still draws its matching frame
/// at once behind an ordinary present.
#[cfg(any(windows, target_os = "linux", target_os = "android"))]
pub const PRESENT_GRACE: Duration = Duration::from_millis(16);

/// The renderer's courier thread presenting into a surface
/// ([`Renderer::present`](crate::Renderer::present), where it shows frames
/// ahead), and the configuration that waits for it.
#[cfg(native)]
#[derive(Debug, Default)]
struct Handoff {
	/// The frame last handed to the courier: the drawable it holds is out
	/// until it was presented, so nothing reconfigures or drops the surface
	/// before.
	frame: parking_lot::Mutex<Option<Showing>>,
	/// The surface's configuration changed while the courier was presenting:
	/// the next acquire applies it first.
	owed:  bool,
}

#[cfg(native)]
impl Handoff {
	/// Whether the courier is not done presenting (never blocks).
	#[cfg(any(windows, target_os = "linux"))]
	fn busy(&self) -> bool {
		self.frame.lock().as_ref().is_some_and(Showing::busy)
	}

	/// Waits until the courier has handed the frame to the graphics API.
	fn settle(&self) {
		let frame = self.frame.lock().take();
		if let Some(frame) = frame {
			frame.wait();
		}
	}

	/// Whether the surface may be reconfigured now; when not, the
	/// configuration is owed ([`Self::take_owed`]). One slow present is given
	/// [`PRESENT_GRACE`] once, however many configurations come meanwhile.
	/// Hosts whose frames don't wait for [`Self::busy`] wait here instead.
	fn free(&mut self) -> bool {
		#[cfg(any(windows, target_os = "linux"))]
		{
			let patience = if self.owed {
				Duration::ZERO
			} else {
				PRESENT_GRACE
			};
			let frame = self.frame.get_mut().as_ref();
			if frame.is_some_and(|frame| !frame.presented_within(patience)) {
				self.owed = true;
				return false;
			}
		}
		self.settle();
		self.owed = false;
		true
	}

	/// Whether a configuration was owed, which the caller now applies.
	const fn take_owed(&mut self) -> bool {
		std::mem::replace(&mut self.owed, false)
	}
}

/// A presentable swapchain on a `CAMetalLayer`, a Win32 window, a Wayland
/// surface, an X window, an `ANativeWindow` or an HTML canvas.
#[derive(Debug)]
pub struct Surface {
	inner:                 gpu::Surface,
	/// How it is, or is to be, set up; its size is the last one asked for.
	pub(crate) config:     SurfaceConfig,
	pub(crate) configured: bool,
	/// Optional content placement inside a larger native surface, device
	/// pixels `[left, top, width, height]`; other hosts use the full surface.
	pub(crate) content:    Option<[u32; 4]>,
	/// It can composite premultiplied content with what lies behind it.
	translucent:           bool,
	/// The pacings it offers.
	pacings:               Vec<Pacing>,
	/// What the renderer's courier thread presents into the surface.
	#[cfg(native)]
	handoff:               Handoff,
}

impl Surface {
	/// Wraps a `CAMetalLayer` (e.g. an `NSView`'s or `UIView`'s backing
	/// layer).
	///
	/// # Safety
	///
	/// `layer` must point to a live `CAMetalLayer` that outlives the returned
	/// surface.
	///
	/// # Errors
	/// [`Error::CreateSurface`] or [`Error::NoSurfaceFormat`].
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	pub unsafe fn from_metal_layer(gpu: &Gpu, layer: NonNull<c_void>) -> Result<Self, Error> {
		// SAFETY: the caller guarantees `layer` is a live CAMetalLayer that
		// outlives the surface.
		let inner = unsafe { gpu.device.surface(SurfaceTarget::Layer(layer)) }?;
		Self::new(inner)
	}

	/// Wraps the client area of the Win32 window `hwnd`: a `DirectComposition`
	/// visual over it, below its child windows (web views), holding the
	/// swapchain, which composites with alpha once [`Self::set_opaque`] makes
	/// it translucent. Pixels it leaves transparent show the window's
	/// redirection surface, or, for a window without one
	/// (`WS_EX_NOREDIRECTIONBITMAP`), its DWM backdrop and the desktop.
	///
	/// # Safety
	///
	/// `hwnd` must be a live window that outlives the returned surface.
	///
	/// # Errors
	/// [`Error::CreateSurface`] or [`Error::NoSurfaceFormat`].
	#[cfg(windows)]
	pub unsafe fn from_hwnd(gpu: &Gpu, hwnd: NonZeroIsize) -> Result<Self, Error> {
		// SAFETY: the caller guarantees `hwnd` is a live window that outlives
		// the surface.
		let inner = unsafe { gpu.device.surface(SurfaceTarget::Hwnd(hwnd)) }?;
		Self::new(inner)
	}

	/// Wraps the Wayland surface `surface` (a `wl_surface`) of the
	/// connection `display` (its `wl_display`, the one the device was opened
	/// on: [`Gpu::new_on_wayland`]).
	///
	/// # Safety
	///
	/// `display` and `surface` must be live. `commits` must keep them alive
	/// through its last reference and coordinate all host commits to this
	/// `wl_surface`, suspending presentation before unmapping it.
	///
	/// # Errors
	/// [`Error::CreateSurface`] or [`Error::NoSurfaceFormat`].
	#[cfg(target_os = "linux")]
	pub unsafe fn from_wayland(
		gpu: &Gpu,
		display: NonNull<c_void>,
		surface: NonNull<c_void>,
		commits: std::sync::Arc<stencil_thread::CommitGate>,
	) -> Result<Self, Error> {
		// SAFETY: the caller guarantees both objects live as long as the
		// gate, retained by every native presentation target.
		let inner = unsafe {
			gpu.device
				.surface(SurfaceTarget::Wayland { display, surface, commits })
		}?;
		Self::new(inner)
	}

	/// Wraps the X window `window` on `screen` of the connection
	/// `connection` (its `xcb_connection_t`, the one the device was opened
	/// on: [`Gpu::new_on_xcb`]). A window of a 32-bit visual gets a
	/// translucent swapchain where the driver offers premultiplied alpha.
	///
	/// # Safety
	///
	/// `connection` and `window` must be live and outlive the returned
	/// surface.
	///
	/// # Errors
	/// [`Error::CreateSurface`] or [`Error::NoSurfaceFormat`].
	#[cfg(target_os = "linux")]
	pub unsafe fn from_xcb(
		gpu: &Gpu,
		connection: NonNull<c_void>,
		screen: i32,
		window: NonZeroU32,
	) -> Result<Self, Error> {
		// SAFETY: the caller guarantees both are live and outlive the surface.
		let inner = unsafe {
			gpu.device
				.surface(SurfaceTarget::Xcb { connection, screen, window })
		}?;
		Self::new(inner)
	}

	/// Wraps the Android window `window` (an `ANativeWindow`).
	///
	/// # Safety
	///
	/// `window` must be live and outlive the returned surface.
	///
	/// # Errors
	/// [`Error::CreateSurface`] or [`Error::NoSurfaceFormat`].
	#[cfg(target_os = "android")]
	pub unsafe fn from_android_window(gpu: &Gpu, window: NonNull<c_void>) -> Result<Self, Error> {
		// SAFETY: the caller guarantees the window is live and outlives the
		// surface.
		let inner = unsafe { gpu.device.surface(SurfaceTarget::Window(window)) }?;
		Self::new(inner)
	}

	/// Presents into `canvas` through the browser's WebGPU canvas context.
	/// [`Self::configure`] also sets the canvas's backing size.
	///
	/// # Errors
	/// [`Error::CreateSurface`] or [`Error::NoSurfaceFormat`].
	#[cfg(wasm)]
	pub fn from_canvas(gpu: &Gpu, canvas: web_sys::HtmlCanvasElement) -> Result<Self, Error> {
		// SAFETY: the canvas is owned by the target, so it lives as long as
		// the surface.
		let inner = unsafe { gpu.device.surface(SurfaceTarget::Canvas(canvas)) }?;
		Self::new(inner)
	}

	/// An unconfigured (zero-size) surface over `inner` (every platform
	/// constructor ends here): the first 8-bit format it offers, the default
	/// [`RenderOptions`]' presentation, opaque.
	fn new(inner: gpu::Surface) -> Result<Self, Error> {
		let caps = inner.caps();
		// Prefer the internal format on Android so a direct pass can share
		// its pipelines.
		let formats = if cfg!(target_os = "android") {
			[Format::Rgba8, Format::Bgra8]
		} else {
			[Format::Bgra8, Format::Rgba8]
		};
		let format = formats
			.into_iter()
			.find(|format| caps.formats.contains(format))
			.ok_or_else(|| {
				tracing::warn!(formats = ?caps.formats, "the surface offers no 8-bit format");
				Error::NoSurfaceFormat
			})?;
		let defaults = RenderOptions::default();
		let config = SurfaceConfig {
			format,
			size: [0, 0],
			pacing: pacing(&caps.pacings, defaults.vsync),
			opaque: true,
			latency: defaults.frame_latency,
		};
		tracing::info!(
			?format,
			pacing = ?config.pacing,
			formats = ?caps.formats,
			pacings = ?caps.pacings,
			translucent = caps.translucent,
			"surface created"
		);
		Ok(Self {
			inner,
			config,
			configured: false,
			content: None,
			translucent: caps.translucent,
			pacings: caps.pacings,
			#[cfg(native)]
			handoff: Handoff::default(),
		})
	}

	/// The swapchain pixel format.
	pub const fn format(&self) -> Format {
		self.config.format
	}

	/// Current size in device px.
	pub const fn size(&self) -> (u32, u32) {
		(self.config.size[0], self.config.size[1])
	}

	/// Places the document inside a native surface that also contains
	/// system decorations. Rendering retains the document's pixel density,
	/// clears the surrounding pixels, and clips the final blit to this
	/// rectangle. A zero extent skips presentation.
	pub const fn set_content_rect(&mut self, rect: [u32; 4]) {
		self.content = Some(rect);
	}

	/// The document's actual drawable rectangle, bounded by the swapchain.
	pub(crate) fn content_rect(&self) -> [u32; 4] {
		content_rect(self.config.size, self.content)
	}

	/// Makes the swapchain opaque (the default: alpha is ignored) or
	/// composited with its alpha, so a transparent clear color and
	/// translucent content show what lies behind (e.g. a macOS vibrancy
	/// material behind a non-opaque `CAMetalLayer`, a Windows DWM backdrop
	/// behind a composition swapchain). The renderer's output is
	/// premultiplied. Returns whether the surface now composites with alpha
	/// as requested (`false` when it cannot and stays opaque). Reconfigures
	/// right away when configured, else applies with the next
	/// [`Self::configure`].
	pub fn set_opaque(&mut self, gpu: &Gpu, opaque: bool) -> bool {
		if !opaque && !self.translucent {
			return false;
		}
		if self.config.opaque != opaque {
			self.config.opaque = opaque;
			if self.configured {
				self.reconfigure(gpu);
			}
		}
		true
	}

	/// Applies `options`' presentation settings: vsync picks the pacing
	/// (FIFO, or Mailbox on Linux and Windows; without vsync Immediate, else
	/// Mailbox, where offered: [`pacing`]) and `frame_latency` (clamped to
	/// 1–3) the swapchain depth. Reconfigures right away when configured and
	/// changed, else applies with the next [`Self::configure`].
	pub fn set_options(&mut self, gpu: &Gpu, options: &RenderOptions) {
		let pacing = pacing(&self.pacings, options.vsync);
		let latency = options.frame_latency.clamp(1, 3);
		if self.config.pacing == pacing && self.config.latency == latency {
			return;
		}
		self.config.pacing = pacing;
		self.config.latency = latency;
		if self.configured {
			self.reconfigure(gpu);
		}
	}

	/// Resizes the swapchain; a zero dimension leaves it unconfigured (frames
	/// are skipped until a real size arrives). The pipelines frames draw into
	/// its format with start building off this thread ([`Gpu::warm`]).
	pub fn configure(&mut self, gpu: &Gpu, width_px: u32, height_px: u32) {
		if let Err(error) = self.try_configure(gpu, width_px, height_px) {
			gpu.device.faults().raise(error);
		}
	}

	/// [`Self::configure`], answering its failure instead of raising it as
	/// a fault of the device: for a caller that asks whether the device
	/// presents to the surface while other threads use the device (an
	/// [`crate::ErrorScope`] would collect their faults too). Behind a frame
	/// the courier is slow to present, or other work holding the Direct3D 11
	/// context, a later frame configures the surface and raises its failure
	/// instead.
	///
	/// # Errors
	/// The backend's, when it cannot make the swapchain.
	pub fn try_configure(&mut self, gpu: &Gpu, width_px: u32, height_px: u32) -> Result<(), Error> {
		gpu.warm_drawable(self.config.format);
		let max = gpu.device.caps().max_texture_size;
		self.config.size = [width_px.min(max), height_px.min(max)];
		if self.config.size.contains(&0) {
			self.configured = false;
			return Ok(());
		}
		self.apply()
	}

	/// Applies the configuration. A failure is a fault of the device (a
	/// window's setup then refuses it, [`crate::ErrorScope`]) and leaves the
	/// surface outdated, not hidden: it has a size to show in, so each frame
	/// tries again ([`Self::acquire`]) and is late until one takes.
	fn reconfigure(&mut self, gpu: &Gpu) {
		if let Err(error) = self.apply() {
			gpu.device.faults().raise(error);
		}
	}

	/// Applies the configuration, answering the backend's failure, or leaves
	/// it to the next acquire while the courier is slow to present (a present
	/// can sit in the driver for seconds, and this is the UI thread).
	fn apply(&mut self) -> Result<(), Error> {
		self.configured = true;
		#[cfg(native)]
		if !self.handoff.free() {
			tracing::debug!(config = ?self.config, "configuring the surface once it presented");
			return Ok(());
		}
		tracing::debug!(config = ?self.config, "configuring the surface");
		self.inner.configure(&self.config)
	}

	/// Toggles `CAMetalLayer.presentsWithTransaction` (synchronous presentation
	/// during live resize): each drawable inherits the mode it was acquired in.
	/// A change first settles the courier. Before turning transactions on,
	/// it also waits out the presents already handed to Metal: they read
	/// the flag when their scheduled handlers call `present`, not at submit.
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	pub fn set_presentation_mode(&mut self, mode: PresentationMode) {
		let handoff = &self.handoff;
		self.inner.set_presentation_mode(mode, || handoff.settle());
	}

	/// Present local changes in tiles and reuse untouched drawable pixels.
	/// Both opaque and translucent Metal surfaces can retain their contents.
	#[cfg(target_os = "macos")]
	pub fn set_tiled(&mut self, tiled: bool) {
		self.inner.set_tiled(tiled);
	}

	/// Only tiled Metal and the GL backends consume presentation damage.
	pub(crate) fn tracks_damage(&self) -> bool {
		#[cfg(target_os = "macos")]
		return self.inner.tiled();
		#[cfg(not(target_os = "macos"))]
		return cfg!(any(target_os = "linux", target_os = "android", windows));
	}

	/// Retire the previous display's buffers before reconfiguring the window.
	/// Publish the first replacement inside the backing change's transaction.
	#[cfg(target_os = "macos")]
	pub fn reset_backing(&mut self) {
		self.set_presentation_mode(PresentationMode::SyncTransaction);
		self.inner.reset_backing();
	}

	/// Whether to start drawing a frame now. A full drawable pool or swap
	/// queue costs a refresh rather than uploads and passes for an unshown
	/// frame.
	pub fn buffer_free(&self) -> bool {
		// Submitting and presenting run on the courier thread there and can
		// block for seconds (D3D11 Signal/Present under DWM or driver
		// contention, Vulkan vkQueuePresentKHR on llvmpipe or with a
		// compositor holding buffers): defer the next frame until that one
		// lands instead of blocking the UI thread in `Handoff::settle`.
		#[cfg(any(windows, target_os = "linux"))]
		if self.handoff.busy() {
			return false;
		}
		// The queue is replaced before the next frame: how full the old one
		// is says nothing.
		#[cfg(any(windows, target_os = "linux"))]
		if self.handoff.owed {
			return true;
		}
		self.inner.buffer_free()
	}

	/// Lets go of the buffers not on screen, for a window whose renderer is
	/// [at rest](crate::Renderer::at_rest): a moving one uses up to five,
	/// each as large as the window. Later frames make them again.
	#[cfg(target_os = "macos")]
	pub fn release_spares(&self) {
		self.inner.release_spares();
	}

	/// What the display did with this window's frames (macOS: estimated
	/// from the surfaces the window server released).
	#[cfg(target_os = "macos")]
	pub fn display_monitor(&self) -> crate::presentation::DisplayMonitor {
		self.inner.display_monitor()
	}

	/// Accounts for the frames the window server showed since the last call,
	/// with the refresh that began at `vsync` (`CACurrentMediaTime`
	/// seconds): the window calls it once per refresh (macOS).
	#[cfg(target_os = "macos")]
	pub fn observe_presentation(&self, vsync: f64) {
		self.inner.observe_presentation(vsync);
	}

	/// Whether the next frame presents inside the Core Animation transaction
	/// ([`Self::set_presentation_mode`]): on the thread committing it,
	/// never on the renderer's courier thread.
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	pub(crate) const fn presents_with_transaction(&self) -> bool {
		matches!(self.inner.presentation_mode(), PresentationMode::SyncTransaction)
	}

	/// Whether the next frame presents inside a Core Animation transaction:
	/// never off Apple's hosts.
	#[cfg(not(any(target_os = "macos", target_os = "ios", wasm)))]
	#[expect(
		clippy::unused_self,
		reason = "same signature as the Apple variant, which reads the layer"
	)]
	pub(crate) const fn presents_with_transaction(&self) -> bool {
		false
	}

	/// Acquires the next drawable, applying a configuration a present held up
	/// and reconfiguring once when outdated. Skips the frame while
	/// unconfigured or occluded ([`Presented::Hidden`]) and when no drawable
	/// came in time or the surface stayed outdated ([`Presented::Late`]).
	pub(crate) fn acquire(&mut self, gpu: &Gpu) -> Acquired {
		// One drawable is out to the courier at a time. Once submitted,
		// its scheduled Metal present can overlap acquiring the next one.
		#[cfg(native)]
		{
			self.handoff.settle();
			if self.handoff.take_owed() && self.configured {
				self.reconfigure(gpu);
			}
		}
		for attempt in 0..2 {
			if !self.configured {
				return Acquired::Skip(Presented::Hidden);
			}
			match self.inner.acquire() {
				gpu::Acquired::Ready(drawable) => return Acquired::Drawable(drawable),
				gpu::Acquired::Occluded => return Acquired::Skip(Presented::Hidden),
				gpu::Acquired::Timeout => {
					tracing::debug!("no drawable in time");
					return Acquired::Skip(Presented::Late);
				},
				gpu::Acquired::Outdated => {
					tracing::debug!(attempt, "surface outdated");
					if attempt == 0 {
						self.reconfigure(gpu);
					}
				},
				gpu::Acquired::Lost => {
					tracing::warn!(attempt, "surface lost");
					if attempt == 0 {
						self.reconfigure(gpu);
					}
				},
			}
		}
		Acquired::Skip(Presented::Late)
	}

	/// `frame` is on its way to the surface from another thread
	/// ([`Self::settle`] waits for it).
	#[cfg(native)]
	pub(crate) fn showing(&self, frame: Showing) {
		*self.handoff.frame.lock() = Some(frame);
	}

	/// Returns once no frame is on its way to the surface from another
	/// thread: the swapchain is the caller's to acquire from, reconfigure
	/// or drop. On Metal this includes the presents already submitted to
	/// its scheduling thread, but does not wait for display scanout.
	#[cfg(native)]
	pub fn settle(&self) {
		self.handoff.settle();
		#[cfg(any(target_os = "macos", target_os = "ios"))]
		self.inner.wait_for_presents();
	}
}

#[cfg(native)]
impl Drop for Surface {
	fn drop(&mut self) {
		// Metal drains scheduled presents when the inner surface drops.
		self.handoff.settle();
	}
}

/// Bounds placement without rescaling or allowing a GPU viewport outside
/// the target, including during a native resize.
fn content_rect([width, height]: [u32; 2], requested: Option<[u32; 4]>) -> [u32; 4] {
	let [left, top, w, h] = requested.unwrap_or([0, 0, width, height]);
	let left = left.min(width);
	let top = top.min(height);
	[left, top, w.min(width - left), h.min(height - top)]
}

/// The pacing for `vsync` among the surface's `offered`.
///
/// With vsync: FIFO, or Mailbox on display-paced desktop hosts where
/// offered. Their hosts already pace frames on the display (Wayland's frame
/// callbacks, the X11 host's refresh-rate timer, `DwmFlush`). FIFO can block
/// the presenting UI thread for a refresh once frames queue (or indefinitely
/// while a Mesa window is hidden), holding back input and the next display
/// callback. Mailbox still never tears: the compositor shows the newest whole
/// frame at each refresh. Android keeps FIFO: its frames start on the
/// Choreographer's callback, and Mailbox (swap interval 0) queues none
/// ahead there, so one that misses `SurfaceFlinger`'s deadline repeats the
/// last and the next one replaces it: motion stutters, where FIFO shows each
/// a refresh later.
/// Without: Immediate (may tear), else Mailbox, else FIFO (always offered).
fn pacing(offered: &[Pacing], vsync: bool) -> Pacing {
	use Pacing::{Fifo, Immediate, Mailbox};
	let paced = cfg!(any(target_os = "linux", target_os = "windows"));
	let wanted: &[Pacing] = match (vsync, paced) {
		(true, true) => &[Mailbox],
		(true, false) => &[],
		(false, _) => &[Immediate, Mailbox],
	};
	wanted
		.iter()
		.copied()
		.find(|pacing| offered.contains(pacing))
		.unwrap_or(Fifo)
}

#[cfg(test)]
mod tests {
	use super::content_rect;

	/// A present can sit in the driver for seconds: resizes meanwhile return,
	/// and the next frame applies the size they left.
	#[cfg(any(windows, target_os = "linux"))]
	#[test]
	fn a_resize_behind_a_slow_present_is_owed_not_awaited() {
		use std::time::Duration;

		use stencil_thread::{Builder, Qos};

		use super::{Handoff, Showing};

		let mut handoff = Handoff::default();
		let (frame, land) = Showing::flying();
		*handoff.frame.lock() = Some(frame);
		// Ends by itself, so that awaiting it fails the test, not hangs it.
		let (present, presented) = flume::bounded::<()>(1);
		let courier = Builder::new("slow-present", Qos::Interactive)
			.spawn(move || {
				let _ = presented.recv_timeout(Duration::from_secs(5));
				land();
			})
			.unwrap();
		assert!(!handoff.free(), "the resize waited for the present");
		assert!(!handoff.free(), "so did the one after it");
		assert!(handoff.busy(), "the frame stays the courier's");
		present.send(()).unwrap();
		courier.join().unwrap();
		handoff.settle();
		assert!(handoff.take_owed(), "the next acquire applies the last size");
		assert!(handoff.free());
		assert!(!handoff.take_owed(), "once");
	}

	/// A resize after the present landed applies at once, also when an
	/// earlier one was owed: the next acquire must not configure again.
	#[cfg(any(windows, target_os = "linux"))]
	#[test]
	fn a_resize_after_the_present_settles_what_was_owed() {
		use super::{Handoff, Showing};

		let mut handoff = Handoff::default();
		let (frame, land) = Showing::flying();
		*handoff.frame.lock() = Some(frame);
		handoff.owed = true;
		land();
		assert!(handoff.free());
		assert!(!handoff.take_owed());
	}

	#[test]
	fn stale_or_empty_content_cannot_escape_the_surface() {
		assert_eq!(content_rect([1080, 1200], Some([0, 113, 1080, 2368])), [0, 113, 1080, 1087]);
		assert_eq!(content_rect([1080, 1200], Some([2000, 1300, 10, 10])), [1080, 1200, 0, 0]);
		assert_eq!(content_rect([0, 0], Some([0, 113, 1080, 2368])), [0, 0, 0, 0]);
		assert_eq!(content_rect([1080, 2520], Some([0, 0, 0, 0])), [0, 0, 0, 0]);
	}
}
