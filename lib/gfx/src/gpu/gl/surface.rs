//! Window surfaces: an EGL window surface per window and a texture frames
//! render into, blitted into the window's back buffer upside down (GL's
//! window origin is bottom-left, the renderer's top-left) as the frame is
//! submitted, then swapped.
//!
//! # Frames ahead
//!
//! At most `latency + 1` drawables are outstanding, including the frame
//! being swapped. The window checks capacity before painting so it queues
//! neither uploads nor offscreen passes behind a stalled swap. Acquire
//! reserves the slot; submit never waits for the worker. Dropping the
//! drawable returns the slot, whether after a swap, a failed submission
//! or a frame abandoned before submission.
//!
//! # Setups behind a stalled swap
//!
//! The worker sets a surface up after the swaps queued before it, and a
//! swap can sit in the driver for as long as the window system likes. Only
//! a surface's first setup is waited for: the answer tells whether the
//! device presents to the window at all. A later one gets
//! [`PRESENT_GRACE`], then the surface has no frame to give until the setup
//! lands. Setups asked for meanwhile are not queued: the one that lands is
//! outdated, and the next acquire asks for the last one.
//!
//! Wayland still needs interval 0 ([`interval`]): an interval 1 swap can
//! wait for a compositor callback a hidden window never gets.

use std::{
	collections::VecDeque,
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicU32, Ordering},
	},
};

use parking_lot::Mutex;

use super::{
	Gl,
	conv::Kind,
	device::gone,
	platform::{Platform, Window, WindowConfig, WindowSurface},
	resources::{GlTexture, Name, TextureInner, Tx},
	worker::Msg,
};
use crate::{
	gpu::{
		backend::{Drawable, Surface},
		types::{Acquired, Error, Format, Pacing, SurfaceCaps, SurfaceConfig},
	},
	surface::PRESENT_GRACE,
};

/// What a surface and the device's thread share.
#[derive(Debug)]
pub struct SurfaceState {
	/// The native window.
	pub window:  Window,
	/// The Wayland proxy's lifetime and commit handoff, shared with the UI.
	#[cfg(target_os = "linux")]
	pub commits: Option<Arc<stencil_thread::CommitGate>>,
	/// How its EGL surfaces are made.
	pub config:  WindowConfig,
	/// A present or making it current failed: configure it again.
	pub lost:    AtomicBool,
	/// What the device's thread sets up and presents through.
	pub swap:    Mutex<Swap>,
	frames:      Frames,
}

impl SurfaceState {
	/// A surface of `window` made with `config`, unconfigured.
	pub fn new(
		window: Window,
		config: WindowConfig,
		#[cfg(target_os = "linux")] commits: Option<Arc<stencil_thread::CommitGate>>,
	) -> Self {
		Self {
			window,
			config,
			#[cfg(target_os = "linux")]
			commits,
			lost: AtomicBool::new(false),
			swap: Mutex::new(Swap::default()),
			frames: Frames::default(),
		}
	}
}

/// One producer (`&mut GlSurface`); drawables can return on any thread.
#[derive(Debug, Default)]
struct Frames(AtomicU32);

impl Frames {
	fn available(&self, latency: u32) -> bool {
		self.0.load(Ordering::Relaxed) <= latency
	}

	fn acquire(&self, latency: u32) -> bool {
		if !self.available(latency) {
			return false;
		}
		// Only returns can race this reservation.
		self.0.fetch_add(1, Ordering::Relaxed);
		true
	}

	fn release(&self) {
		self.0.fetch_sub(1, Ordering::Relaxed);
	}
}

/// Maximum number of recent frames' damage retained per surface for
/// `EGL_EXT_buffer_age` repair (covers up to quad-buffered swapchains).
const MAX_HISTORY: usize = 4;

/// A single presented frame's top-left pixel damage, used for buffer-age
/// repair.
#[derive(Clone, Debug, PartialEq, Eq)]
enum FrameDamage {
	/// The entire surface may have changed (or damage was unknown).
	Full,
	/// Only these normalized, bounded top-left `[x, y, w, h]` rects changed.
	Partial(Vec<[u32; 4]>),
}

/// Per-surface bounded history of presented top-left frame damage, newest
/// first. Used to compute what regions of an acquired swapchain back buffer
/// must be repaired for a given `EGL_EXT_buffer_age` and what damage to hint
/// to `eglSwapBuffersWithDamage`.
#[derive(Debug, Default)]
pub struct DamageHistory {
	/// Most recent presented frames' damage, newest at index 0.
	frames: VecDeque<FrameDamage>,
}

/// What `Worker::present` should copy/repair in the back buffer and hint to
/// the compositor on swap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresentPlan {
	/// Top-left `[x, y, w, h]` regions to blit (and alpha-repair when opaque)
	/// from the frame texture into the back buffer; `None` means the whole
	/// frame.
	pub repair:      Option<Vec<[u32; 4]>>,
	/// Bottom-left `[x, y, w, h]` surface-pixel rects to pass to
	/// `eglSwapBuffersWithDamage`; `None` means a full swap.
	pub swap_damage: Option<Vec<[i32; 4]>>,
	/// What to record into [`DamageHistory`] once the swap succeeds.
	record:          Option<FrameDamage>,
}

impl DamageHistory {
	/// Clears all retained history (on reconfigure, resize, surface loss, or
	/// observed surface-size mismatch).
	pub fn clear(&mut self) {
		self.frames.clear();
	}

	/// Computes the back-buffer repair regions and compositor swap-damage
	/// hints for a frame of `size` (`[width, height]` in pixels), given:
	///
	/// - `damage`: the renderer's top-left `[x, y, w, h]` damage for this frame
	///   relative to the last presented frame (`None`: full/unknown),
	/// - `buffer_age`: `EGL_BUFFER_AGE_EXT` (`None` when unsupported or query
	///   failed; `0` means newly allocated/undefined back buffer),
	/// - `surface_size`: the native surface's current back-buffer dimensions
	///   (`None` if not queryable, e.g. WGL).
	///
	/// A surface-size mismatch clears history and falls back to a full update
	/// so coordinates and flipped blits never drift from the actual window.
	pub fn plan(
		&mut self,
		size: [u32; 2],
		damage: Option<&[[u32; 4]]>,
		buffer_age: Option<u32>,
		surface_size: Option<[u32; 2]>,
	) -> PresentPlan {
		let [width, height] = size;
		if width == 0 || height == 0 || surface_size != Some(size) {
			self.clear();
			return PresentPlan { repair: None, swap_damage: None, record: None };
		}

		let current = if self.frames.is_empty() {
			// Until a matching buffer was swapped, there is no sound age-1 base.
			FrameDamage::Full
		} else {
			sanitize_damage(damage, size)
		};
		let swap_damage = match &current {
			FrameDamage::Full => None,
			FrameDamage::Partial(rects) => {
				// Compositor swap damage reflects what changed relative to the
				// previously presented frame (age 1). An empty slice is valid
				// when nothing changed relative to the last presented frame.
				to_bottom_left(rects, height)
			},
		};

		let repair = match buffer_age {
			Some(age) if age >= 1 => {
				let past = (age - 1) as usize;
				if past > self.frames.len() {
					None
				} else {
					self.union_repair(&current, past, size)
				}
			},
			// `None` (unsupported/WGL) or `Some(0)` (undefined back buffer).
			_ => None,
		};

		PresentPlan { repair, swap_damage, record: Some(current) }
	}

	/// Records a successfully swapped frame's damage in the bounded history.
	pub fn commit(&mut self, plan: PresentPlan) {
		if let Some(record) = plan.record {
			if self.frames.len() >= MAX_HISTORY {
				self.frames.pop_back();
			}
			self.frames.push_front(record);
		}
	}

	/// Unions `current` with the `past` most recent history entries (`age - 1`),
	/// returning `None` if any contributing frame is `Full` or the union covers
	/// the whole surface.
	fn union_repair(
		&self,
		current: &FrameDamage,
		past: usize,
		size: [u32; 2],
	) -> Option<Vec<[u32; 4]>> {
		let FrameDamage::Partial(cur) = current else {
			return None;
		};
		let mut rects = cur.clone();
		for entry in self.frames.iter().take(past) {
			match entry {
				FrameDamage::Full => return None,
				FrameDamage::Partial(prev) => rects.extend_from_slice(prev),
			}
		}
		if rects.is_empty() {
			return Some(rects);
		}
		crate::damage::normalize(&mut rects);
		crate::damage::whole_if_most(&mut rects, size);
		if is_full(&rects, size) {
			None
		} else {
			Some(rects)
		}
	}
}

/// Clamps and normalizes top-left `[x, y, w, h]` damage to `size`. `None`
/// stays [`FrameDamage::Full`] and is never mistaken for empty damage.
fn sanitize_damage(damage: Option<&[[u32; 4]]>, size: [u32; 2]) -> FrameDamage {
	let Some(damage) = damage else {
		return FrameDamage::Full;
	};
	let [width, height] = size;
	let mut rects = Vec::with_capacity(damage.len());
	for &[x, y, w, h] in damage {
		let x0 = x.min(width);
		let y0 = y.min(height);
		let x1 = x.saturating_add(w).min(width);
		let y1 = y.saturating_add(h).min(height);
		if x1 > x0 && y1 > y0 {
			rects.push([x0, y0, x1 - x0, y1 - y0]);
		}
	}
	if rects.is_empty() {
		return FrameDamage::Partial(rects);
	}
	crate::damage::normalize(&mut rects);
	crate::damage::whole_if_most(&mut rects, size);
	if is_full(&rects, size) {
		FrameDamage::Full
	} else {
		FrameDamage::Partial(rects)
	}
}

/// Whether `rects` covers the whole `[width, height]` surface.
fn is_full(rects: &[[u32; 4]], [width, height]: [u32; 2]) -> bool {
	rects == [[0, 0, width, height]]
}

/// Converts top-left `[x, y, w, h]` surface rects to EGL/GL bottom-left
/// `[x, y_bl, w, h]` `i32` rects. Returns `None` if coordinates cannot be
/// represented as `i32`.
fn to_bottom_left(rects: &[[u32; 4]], height: u32) -> Option<Vec<[i32; 4]>> {
	let mut out = Vec::with_capacity(rects.len());
	for &[x, y, w, h] in rects {
		let y_bl = height.checked_sub(y.checked_add(h)?)?;
		out.push([
			i32::try_from(x).ok()?,
			i32::try_from(y_bl).ok()?,
			i32::try_from(w).ok()?,
			i32::try_from(h).ok()?,
		]);
	}
	Some(out)
}

/// A configured surface, as the device's thread keeps it.
#[derive(Debug, Default)]
pub struct Swap {
	/// The EGL window surface.
	pub surface:  Option<WindowSurface>,
	/// The texture frames render into.
	pub texture:  Option<Arc<TextureInner>>,
	/// The swap interval its pacing asks for.
	pub interval: i32,
	/// The interval (and on desktop GL the back buffer as the draw buffer)
	/// was not set on the window surface yet.
	pub pending:  bool,
	/// Alpha is ignored: the window's alpha is kept at 1.
	pub opaque:   bool,
	/// Bounded recent frame damage for `EGL_EXT_buffer_age` repair.
	pub history:  DamageHistory,
}

/// The pacings a window offers: FIFO always, and with a swap interval of 0
/// the one it means there: Wayland's compositor, Android's `SurfaceFlinger`
/// and Windows' DWM show the newest whole frame (mailbox), X11 shows it at
/// once (immediate, tearing without a compositor).
#[must_use]
pub fn pacings(platform: Platform, intervals: (i32, i32)) -> Vec<Pacing> {
	#[cfg(target_os = "linux")]
	let tears = platform == Platform::Xcb;
	#[cfg(not(target_os = "linux"))]
	let tears = {
		let _ = platform;
		false
	};
	let mut pacings = vec![Pacing::Fifo];
	if intervals.0 == 0 {
		pacings.push(if tears {
			Pacing::Immediate
		} else {
			Pacing::Mailbox
		});
	}
	pacings
}

/// The swap interval of `pacing` within `intervals` on `platform`.
///
/// Wayland swaps at interval 0 whatever the pacing: its compositor never
/// tears and shows each frame at a refresh, the host paces frames on the
/// frame callbacks, and a swap at interval 1 waits for a callback a hidden
/// window never gets (Mesa), holding the device's thread for good.
#[must_use]
pub fn interval(pacing: Pacing, intervals: (i32, i32), platform: Platform) -> i32 {
	let wanted = match pacing {
		#[cfg(target_os = "linux")]
		_ if platform == Platform::Wayland => 0,
		Pacing::Fifo => 1,
		Pacing::Mailbox | Pacing::Immediate => 0,
	};
	#[cfg(not(target_os = "linux"))]
	let _ = platform;
	wanted.clamp(intervals.0, intervals.1.max(intervals.0))
}

/// A setup the device's thread did not answer within [`PRESENT_GRACE`].
#[derive(Debug)]
pub(super) struct Pending {
	/// The texture frames render into once it lands.
	texture:  Arc<TextureInner>,
	answer:   flume::Receiver<Result<(), Error>>,
	/// Another setup was asked for since.
	outdated: bool,
}

impl Pending {
	/// Whether the device's thread has yet to answer (never blocks).
	fn waiting(&self) -> bool {
		self.answer.is_empty() && !self.answer.is_disconnected()
	}
}

/// A window's presentation target.
#[derive(Debug)]
pub struct GlSurface {
	pub(super) state:    Arc<SurfaceState>,
	pub(super) tx:       Tx,
	pub(super) platform: Platform,
	pub(super) latency:  u32,
	/// The texture of the current setup.
	pub(super) texture:  Option<GlTexture>,
	/// The setup a stalled swap holds up.
	pub(super) pending:  Option<Pending>,
	/// A setup succeeded before: later ones are not waited for.
	pub(super) set_up:   bool,
}

impl Surface<Gl> for GlSurface {
	fn caps(&self) -> SurfaceCaps {
		SurfaceCaps {
			// Frames render into a texture of the device's own, so the
			// window's format does not show.
			formats:     vec![Format::Rgba8],
			pacings:     pacings(self.platform, self.state.config.intervals),
			translucent: self.state.config.translucent,
		}
	}

	fn configure(&mut self, config: &SurfaceConfig) -> Result<(), Error> {
		self.latency = config.latency.clamp(1, 3);
		if let Some(pending) = &mut self.pending
			&& pending.waiting()
		{
			pending.outdated = true;
			return Ok(());
		}
		self.pending = None;
		self.texture = None;
		let [width, height] = config.size;
		let texture = Arc::new(TextureInner {
			name:    Name::default(),
			kind:    Kind::Renderbuffer,
			format:  config.format,
			size:    [width, height],
			layers:  1,
			mips:    1,
			samples: 1,
			tx:      self.tx.clone(),
		});
		let label = cfg!(debug_assertions).then(|| "surface frame".to_owned());
		self
			.tx
			.send(Msg::Texture(Arc::clone(&texture), label))
			.map_err(|_| gone())?;
		let (reply, answer) = flume::bounded(1);
		self
			.tx
			.send(Msg::Configure {
				surface: Arc::clone(&self.state),
				texture: Arc::clone(&texture),
				config: *config,
				reply,
			})
			.map_err(|_| gone())?;
		let landed = if self.set_up {
			match answer.recv_timeout(PRESENT_GRACE) {
				Err(flume::RecvTimeoutError::Timeout) => {
					tracing::debug!(?config, "the surface is set up once the swap before it returns");
					self.pending = Some(Pending { texture, answer, outdated: false });
					return Ok(());
				},
				landed => landed.ok(),
			}
		} else {
			answer.recv().ok()
		};
		landed.ok_or_else(gone)??;
		self.set_up = true;
		self.texture = Some(GlTexture(texture));
		Ok(())
	}

	fn buffer_free(&self) -> bool {
		!self.pending.as_ref().is_some_and(Pending::waiting)
			&& self.state.frames.available(self.latency)
	}

	fn acquire(&mut self) -> Acquired<GlDrawable> {
		if self.pending.as_ref().is_some_and(Pending::waiting) {
			return Acquired::Timeout;
		}
		if let Some(pending) = self.pending.take() {
			match pending.answer.try_recv() {
				Ok(Ok(())) if !pending.outdated => {
					self.texture = Some(GlTexture(pending.texture));
				},
				// Without a texture the surface is outdated: it is set up
				// again, and a failure that lasts answers that.
				Ok(Err(error)) => tracing::warn!(%error, "setting the surface up failed late"),
				_ => {},
			}
		}
		if self.state.lost.load(Ordering::Acquire) {
			return Acquired::Lost;
		}
		let Some(texture) = &self.texture else {
			return Acquired::Outdated;
		};
		#[cfg(target_os = "linux")]
		let generation = if let Some(commits) = &self.state.commits {
			let Some(generation) = commits.acquire() else {
				return Acquired::Occluded;
			};
			generation
		} else {
			0
		};
		if !self.state.frames.acquire(self.latency) {
			return Acquired::Timeout;
		}
		Acquired::Ready(GlDrawable {
			surface: Arc::clone(&self.state),
			texture: texture.clone(),
			damage: None,
			#[cfg(target_os = "linux")]
			generation,
		})
	}
}

impl Drop for GlSurface {
	fn drop(&mut self) {
		// A FIFO barrier: even a lost worker releases the window before
		// answering. If the device already quit (or EGL couldn't unbind),
		// the Wayland native owner still pins the proxy through EGL teardown.
		let (reply, answer) = flume::bounded(1);
		if self
			.tx
			.send(Msg::DropSurface { surface: Arc::clone(&self.state), reply })
			.is_ok()
		{
			let _ = answer.recv();
		}
	}
}

/// One frame of a surface.
#[derive(Debug)]
pub struct GlDrawable {
	pub(super) surface:    Arc<SurfaceState>,
	pub(super) texture:    GlTexture,
	/// The mapping at acquisition, not at the eventual worker swap.
	#[cfg(target_os = "linux")]
	pub(super) generation: u64,
	/// Top-left surface-pixel regions `[x, y, w, h]` that may differ from the
	/// last presented frame (`None`: full or unknown).
	pub(super) damage:     Option<Vec<[u32; 4]>>,
}

impl Drop for GlDrawable {
	fn drop(&mut self) {
		self.surface.frames.release();
	}
}

impl Drawable<Gl> for GlDrawable {
	fn texture(&self) -> GlTexture {
		self.texture.clone()
	}

	fn set_damage(&mut self, damage: Option<Vec<[u32; 4]>>) {
		self.damage = damage;
	}
}

#[cfg(test)]
mod tests {
	use super::{DamageHistory, Frames, Pacing, Platform, interval, pacings};

	/// A surface whose device's thread is a stand-in that sets it up like
	/// the real one until it stalls in a swap.
	#[cfg(target_os = "linux")]
	mod stalled {
		use std::{sync::Arc, thread::JoinHandle, time::Duration};

		use stencil_thread::{Builder, Qos};

		use super::super::{
			Acquired, Error, Format, GlSurface, Msg, Pacing, Platform, Surface as _, SurfaceConfig,
			SurfaceState, Window, WindowConfig,
		};

		/// Ends a stall by itself, so that waiting for it fails a test, not
		/// hangs it.
		const STALL: Duration = Duration::from_secs(5);

		struct Stalled {
			surface: GlSurface,
			/// Ends the stall the second setup runs into, with its outcome.
			resume:  flume::Sender<Result<(), Error>>,
			/// The sizes set up, and whether the stall had to end by itself.
			thread:  JoinHandle<(Vec<[u32; 2]>, bool)>,
		}

		fn config(width: u32) -> SurfaceConfig {
			SurfaceConfig {
				format:  Format::Rgba8,
				size:    [width, 100],
				pacing:  Pacing::Fifo,
				opaque:  true,
				latency: 1,
			}
		}

		impl Stalled {
			fn new() -> Self {
				let (tx, rx) = flume::unbounded();
				let (resume, resumed) = flume::bounded::<Result<(), Error>>(1);
				let thread = Builder::new("stalled-gl", Qos::Interactive)
					.spawn(move || {
						let (mut sizes, mut waited_out) = (Vec::new(), false);
						for msg in rx {
							match msg {
								Msg::Configure { config, reply, .. } => {
									sizes.push(config.size);
									let outcome = if sizes.len() == 2 {
										resumed.recv_timeout(STALL).unwrap_or_else(|_| {
											waited_out = true;
											Ok(())
										})
									} else {
										Ok(())
									};
									let _ = reply.send(outcome);
								},
								Msg::Wait(reply) => {
									let _ = reply.send(());
								},
								Msg::DropSurface { reply, .. } => {
									let _ = reply.send(());
									break;
								},
								_ => {},
							}
						}
						(sizes, waited_out)
					})
					.unwrap();
				let window = Window::Xcb { connection: std::ptr::null_mut(), window: 1 };
				let state = SurfaceState::new(window, WindowConfig::stub(), None);
				let surface = GlSurface {
					state: Arc::new(state),
					tx,
					platform: Platform::Xcb,
					latency: 1,
					texture: None,
					pending: None,
					set_up: false,
				};
				Self { surface, resume, thread }
			}

			/// Ends the stall and returns once the setup was answered.
			fn resume(&self, outcome: Result<(), Error>) {
				let _ = self.resume.send(outcome);
				let (reply, answer) = flume::bounded(1);
				self.surface.tx.send(Msg::Wait(reply)).unwrap();
				answer.recv().unwrap();
			}

			/// The size of the next drawable.
			fn drawable(&mut self) -> [u32; 2] {
				match self.surface.acquire() {
					Acquired::Ready(drawable) => drawable.texture.0.size,
					other => panic!("no drawable: {other:?}"),
				}
			}

			/// Drops the surface; the sizes set up.
			fn finish(self) -> Vec<[u32; 2]> {
				drop(self.surface);
				let (sizes, waited_out) = self.thread.join().unwrap();
				assert!(!waited_out, "a resize waited for the stalled swap");
				sizes
			}
		}

		#[test]
		fn resizes_behind_a_stalled_swap_return_and_the_last_one_shows() {
			let mut stalled = Stalled::new();
			stalled.surface.configure(&config(100)).unwrap();
			assert_eq!(stalled.drawable(), [100, 100]);

			for width in [200, 300, 400] {
				stalled.surface.configure(&config(width)).unwrap();
			}
			assert!(!stalled.surface.buffer_free(), "nothing to paint into yet");
			assert!(matches!(stalled.surface.acquire(), Acquired::Timeout));

			stalled.resume(Ok(()));
			assert!(stalled.surface.buffer_free());
			assert!(
				matches!(stalled.surface.acquire(), Acquired::Outdated),
				"the setup that landed is not the size last asked for"
			);
			stalled.surface.configure(&config(400)).unwrap();
			stalled.resume(Ok(()));
			assert_eq!(stalled.drawable(), [400, 100]);
			assert_eq!(stalled.finish(), [[100, 100], [200, 100], [400, 100]]);
		}

		#[test]
		fn a_setup_that_lands_late_shows_without_another() {
			let mut stalled = Stalled::new();
			stalled.surface.configure(&config(100)).unwrap();
			stalled.surface.configure(&config(200)).unwrap();
			stalled.resume(Ok(()));
			assert_eq!(stalled.drawable(), [200, 100]);
			assert_eq!(stalled.finish(), [[100, 100], [200, 100]]);
		}

		#[test]
		fn a_setup_that_fails_late_is_asked_for_again() {
			let mut stalled = Stalled::new();
			stalled.surface.configure(&config(100)).unwrap();
			stalled.surface.configure(&config(200)).unwrap();
			stalled.resume(Err(Error::Gpu("refused".to_owned())));
			assert!(stalled.surface.buffer_free(), "the next frame sets it up again");
			assert!(matches!(stalled.surface.acquire(), Acquired::Outdated));
			stalled.surface.configure(&config(200)).unwrap();
			stalled.resume(Ok(()));
			assert_eq!(stalled.drawable(), [200, 100]);
			assert_eq!(stalled.finish(), [[100, 100], [200, 100], [200, 100]]);
		}
	}

	#[test]
	fn stalled_swap_bounds_frames_and_a_missed_acquire_costs_no_slot() {
		let frames = Frames::default();
		assert!(frames.acquire(1), "frame being swapped");
		assert!(frames.acquire(1), "one frame ahead");
		assert!(!frames.available(1));
		assert!(!frames.acquire(1));
		frames.release();
		assert!(frames.available(1));
		assert!(frames.acquire(1));
		assert!(!frames.acquire(1));
	}

	/// A platform whose interval 0 is a mailbox and which paces as asked.
	#[cfg(not(windows))]
	const PLAIN: Platform = Platform::Offscreen;
	/// A platform whose interval 0 is a mailbox and which paces as asked.
	#[cfg(windows)]
	const PLAIN: Platform = Platform::Win32;

	#[test]
	fn pacings_follow_the_swap_intervals() {
		assert_eq!(pacings(PLAIN, (1, 1)), [Pacing::Fifo]);
		assert_eq!(pacings(PLAIN, (0, 1)), [Pacing::Fifo, Pacing::Mailbox]);
		#[cfg(target_os = "linux")]
		assert_eq!(pacings(Platform::Xcb, (0, 10)), [Pacing::Fifo, Pacing::Immediate]);
		assert_eq!(interval(Pacing::Fifo, (0, 10), PLAIN), 1);
		assert_eq!(interval(Pacing::Mailbox, (0, 10), PLAIN), 0);
		assert_eq!(interval(Pacing::Immediate, (1, 1), PLAIN), 1);
		#[cfg(target_os = "linux")]
		assert_eq!(interval(Pacing::Fifo, (0, 10), Platform::Wayland), 0);
	}

	#[test]
	fn damage_history_handles_unknown_zero_and_old_ages() {
		let size = [512, 256];
		let mut history = DamageHistory::default();

		// Without a prior successful swap the first blit and swap are both full.
		let p0 = history.plan(size, Some(&[[10, 20, 40, 30]]), None, Some(size));
		assert_eq!(p0.repair, None);
		assert_eq!(p0.swap_damage, None);
		history.commit(p0);

		let p1 = history.plan(size, Some(&[[100, 10, 20, 20]]), Some(0), Some(size));
		assert_eq!(p1.repair, None);
		assert_eq!(p1.swap_damage, Some(vec![[100, 256 - 30, 20, 20]]));
		history.commit(p1);

		// Age 1 only needs this frame's damage.
		let p2 = history.plan(size, Some(&[[200, 40, 30, 20]]), Some(1), Some(size));
		assert_eq!(p2.repair, Some(vec![[200, 40, 30, 20]]));
		assert_eq!(p2.swap_damage, Some(vec![[200, 256 - 60, 30, 20]]));
		history.commit(p2);

		// Age 2 unions this frame + last frame (p2).
		let p3 = history.plan(size, Some(&[[10, 10, 20, 20]]), Some(2), Some(size));
		let mut repair = p3.repair.clone().unwrap();
		repair.sort_unstable();
		assert_eq!(repair, vec![[10, 10, 20, 20], [200, 40, 30, 20]]);
		assert_eq!(p3.swap_damage, Some(vec![[10, 256 - 30, 20, 20]]));
		history.commit(p3);

		// Age older than retained history falls back to full repair.
		let old = history.plan(size, Some(&[[0, 0, 16, 16]]), Some(10), Some(size));
		assert_eq!(old.repair, None);
		assert_eq!(old.swap_damage, Some(vec![[0, 256 - 16, 16, 16]]));
	}

	#[test]
	fn damage_history_never_confuses_full_with_empty_and_resets_on_mismatch() {
		let size = [400, 300];
		let mut history = DamageHistory::default();

		// Full/unknown damage (None) must stay full repair and full swap.
		let full = history.plan(size, None, Some(1), Some(size));
		assert_eq!(full.repair, None);
		assert_eq!(full.swap_damage, None);
		history.commit(full);

		// Age 2 spans across the full frame, so repair must fall back to full,
		// while swap damage still reflects this frame's partial change.
		let after_full = history.plan(size, Some(&[[16, 32, 48, 24]]), Some(2), Some(size));
		assert_eq!(after_full.repair, None);
		assert_eq!(after_full.swap_damage, Some(vec![[16, 300 - 56, 48, 24]]));
		history.commit(after_full);

		// Age 1 only needs this frame's damage; empty damage repairs nothing.
		let empty = history.plan(size, Some(&[]), Some(1), Some(size));
		assert_eq!(empty.repair, Some(Vec::new()));
		assert_eq!(empty.swap_damage, Some(Vec::new()));
		history.commit(empty);

		// Age 2 includes only the immediately preceding empty frame.
		let age2 = history.plan(size, Some(&[]), Some(2), Some(size));
		assert_eq!(age2.repair, Some(Vec::new()));
		// Age 3 also includes the partial frame before it.
		let after_empty = history.plan(size, Some(&[]), Some(3), Some(size));
		assert_eq!(after_empty.repair, Some(vec![[16, 32, 48, 24]]));
		assert_eq!(after_empty.swap_damage, Some(Vec::new()));
		history.commit(after_empty);

		// Surface-size mismatch clears history and falls back to full.
		let mismatch = history.plan(size, Some(&[[0, 0, 32, 32]]), Some(1), Some([401, 300]));
		assert_eq!(mismatch.repair, None);
		assert_eq!(mismatch.swap_damage, None);

		history.commit(mismatch);
		// A wrong-size swap is not a trustworthy predecessor, even for age 1.
		let post_mismatch = history.plan(size, Some(&[[0, 0, 32, 32]]), Some(1), Some(size));
		assert_eq!(post_mismatch.repair, None);
		assert_eq!(post_mismatch.swap_damage, None);
	}

	#[test]
	fn damage_history_clamps_and_respects_clear_and_history_bound() {
		let size = [200, 100];
		let mut history = DamageHistory::default();

		for i in 0..6u32 {
			let p = history.plan(size, Some(&[[i * 10, 0, 8, 8]]), Some(1), Some(size));
			history.commit(p);
		}
		// Bounded at MAX_HISTORY = 4, so age 5 (past = 4) is still valid, age 6
		// is not.
		let age5 = history.plan(size, Some(&[[150, 50, 10, 10]]), Some(5), Some(size));
		assert!(age5.repair.is_some());
		let age6 = history.plan(size, Some(&[[150, 50, 10, 10]]), Some(6), Some(size));
		assert_eq!(age6.repair, None);

		// Out-of-bounds rects are clamped safely to surface bounds.
		let clamped = history.plan(size, Some(&[[190, 90, 50, 50]]), Some(1), Some(size));
		assert_eq!(clamped.repair, Some(vec![[190, 90, 10, 10]]));
		assert_eq!(clamped.swap_damage, Some(vec![[190, 0, 10, 10]]));

		// Explicit clear (resize/reconfigure/loss) forces age > 1 to full repair.
		history.clear();
		let after_clear = history.plan(size, Some(&[[0, 0, 10, 10]]), Some(2), Some(size));
		assert_eq!(after_clear.repair, None);
	}
}
