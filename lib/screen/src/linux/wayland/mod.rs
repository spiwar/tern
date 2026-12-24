//! Wayland hosting: the desktop portal's `ScreenCast` and `RemoteDesktop`
//! sessions, frames over `PipeWire`.
//!
//! A Wayland compositor shares its screen only through the desktop portal
//! (`org.freedesktop.portal.Desktop` on the session bus): [`open`] creates a
//! `RemoteDesktop` session (keyboard and pointer), selects its [`Target`] for
//! its `ScreenCast` stream, asks for the `Clipboard` and starts it, which shows
//! the host's sharing dialog unless an earlier answer was remembered (a restore
//! token kept in `$XDG_STATE_HOME/stencil-screen/portal-restore-token`). The
//! stream's frames then arrive over `PipeWire` ([`pipewire`], loaded at run
//! time) on its own thread, and input goes back as the `RemoteDesktop`
//! session's `Notify*` calls. A portal without `RemoteDesktop` (wlroots
//! compositors), or whose `RemoteDesktop` cannot create a session (GNOME's
//! backend under niri), gives a view-only `ScreenCast` session; one without
//! `ScreenCast` cannot share.
//!
//! Where the portal can (GNOME, KDE), a session may instead share a virtual
//! display ([`Display::VIRTUAL_ID`]): the compositor adds a monitor to the
//! desktop for it, no physical one needed, and takes it away when the session
//! closes.

mod chores;
mod pipewire;
mod pod;
mod portal;
mod restore;

use std::{
	collections::HashMap,
	os::unix::net::UnixStream,
	path::Path,
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicU64, Ordering},
	},
	thread::JoinHandle,
};

use parking_lot::Mutex;
use stencil_thread::{Builder, Qos};
use zbus::{OwnedObjectPath, Variant};

pub use self::restore::hold_restores;
use crate::{
	Button, Display, Failure, FailureKind,
	keys::Code,
	proto::SessionEnv,
	source::{Sink, Source},
};

/// `RemoteDesktop` device types: a keyboard.
const DEVICE_KEYBOARD: u32 = 1;
/// `RemoteDesktop` device types: a pointer.
const DEVICE_POINTER: u32 = 2;

/// `NotifyPointerAxisDiscrete` axes: vertical.
const AXIS_VERTICAL: u32 = 0;
/// `NotifyPointerAxisDiscrete` axes: horizontal.
const AXIS_HORIZONTAL: u32 = 1;

/// What a portal session shares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
	/// The monitor the host picks in the portal's dialog.
	Monitor,
	/// A display the compositor makes for the session and removes with it.
	Virtual,
}

impl Target {
	/// What display `id` names: the monitor picked on the host for any id but
	/// the virtual display's.
	fn of(id: &str) -> Self {
		if id == Display::VIRTUAL_ID {
			Self::Virtual
		} else {
			Self::Monitor
		}
	}

	/// The frame size of its last session's stream, `width << 32 | height`
	/// (0: none yet), for [`displays`] to report before the next one starts.
	fn last_size(self) -> &'static AtomicU64 {
		static MONITOR: AtomicU64 = AtomicU64::new(0);
		static VIRTUAL: AtomicU64 = AtomicU64::new(0);
		match self {
			Self::Monitor => &MONITOR,
			Self::Virtual => &VIRTUAL,
		}
	}

	/// How the host lists it, sized as its last session's stream was (0 × 0
	/// before any: the real size comes with the first frame).
	fn display(self) -> Display {
		let size = self.last_size().load(Ordering::Relaxed);
		let (id, name) = match self {
			Self::Monitor => (Display::PORTAL_ID, stencil_i18n::tr!("portal.display_name")),
			Self::Virtual => (Display::VIRTUAL_ID, stencil_i18n::tr!("virtual.display_name")),
		};
		Display {
			id:      id.to_owned(),
			name:    name.into_owned(),
			width:   (size >> 32) as u32,
			height:  size as u32,
			scale:   1.0,
			primary: self == Self::Monitor,
		}
	}
}

/// Whether the graphical session `env` names is a Wayland one:
/// `WAYLAND_DISPLAY` or `XDG_SESSION_TYPE=wayland` say so; an environment
/// from outside the graphical session (a daemon launched over SSH, by
/// systemd, or at login before the compositor) finds a compositor's socket
/// in the runtime directory instead ([`compositor_listens`]), unless the
/// session type says X11.
pub fn detect(env: &SessionEnv) -> bool {
	let kind = env.get("XDG_SESSION_TYPE");
	env.get("WAYLAND_DISPLAY").is_some()
		|| kind == Some("wayland")
		|| (kind != Some("x11") && compositor_listens(&super::runtime_dir(env)))
}

/// Whether a Wayland compositor listens in runtime directory `dir`: any
/// `wayland-*` socket there that takes a connection. A compositor takes the
/// first free name, so not always `wayland-0` (Hyprland is often
/// `wayland-1`); the `wayland-N.lock` beside each is a plain file, and a
/// socket whose compositor is gone refuses.
fn compositor_listens(dir: &Path) -> bool {
	let Ok(entries) = std::fs::read_dir(dir) else {
		return false;
	};
	entries.flatten().any(|entry| {
		entry
			.file_name()
			.to_str()
			.is_some_and(|name| name.starts_with("wayland-"))
			&& UnixStream::connect(entry.path()).is_ok()
	})
}

/// What portal sessions of the graphical session `env` names can share: the
/// monitor the host picks in the portal's dialog and, where the compositor
/// makes them, a virtual display.
#[expect(
	clippy::unnecessary_wraps,
	reason = "every backend's `displays`, as the dispatcher calls it"
)]
pub fn displays(env: &SessionEnv) -> Result<Vec<Display>, Failure> {
	let mut displays = vec![Target::Monitor.display()];
	if portal::offers_virtual(env) {
		displays.push(Target::Virtual.display());
	}
	Ok(displays)
}

/// Starts a portal session of the graphical session `env` names, sharing
/// into `sink`.
///
/// What the host's portal offers is checked here; the session itself starts
/// on a thread of its own, since the host's sharing dialog may stay up for
/// minutes ([`portal::ANSWER_TIMEOUT`]): frames follow once the host
/// accepts, and a declined dialog fails the sink
/// ([`FailureKind::CapturePermission`]). Input before then is dropped (the
/// viewer has nothing to aim at yet).
///
/// # Errors
///
/// [`FailureKind::Unsupported`] without libpipewire, the session bus or the
/// portal's `ScreenCast`; [`FailureKind::Other`] when a thread cannot start.
pub fn open(display: &Display, env: &SessionEnv, sink: Sink) -> Result<Box<dyn Source>, Failure> {
	let _span = tracing::debug_span!("portal_open").entered();
	let target = Target::of(&display.id);
	let lib = pipewire::Lib::get()?;
	let status = Arc::new(Status::new(sink, target));
	let (chores_tx, chores_rx) = flume::unbounded();
	let portal = Arc::new(portal::Portal::connect(env, status.clone(), chores_tx.clone())?);
	let plan = portal.plan(target)?;
	let clipboard = plan
		.clipboard
		.then(|| Arc::new(chores::Clipboard::default()));
	let live = Arc::new(Mutex::new(None));
	let handshake = Handshake {
		lib,
		portal: portal.clone(),
		plan,
		status: status.clone(),
		live: live.clone(),
		clipboard: clipboard.clone(),
		chores: (chores_tx, chores_rx),
	};
	let handshake = Builder::new("stencil-screen-portal-start", Qos::User)
		.spawn(move || handshake.run())
		.map_err(|e| {
			Failure::new(
				FailureKind::Other,
				stencil_i18n::tr!("capture.thread_start", error = stencil_i18n::Arg::display(&e)),
			)
		})?;
	Ok(Box::new(Wayland {
		portal,
		status,
		live,
		handshake: Some(handshake),
		remote: plan.remote(),
		clipboard,
		lines: Lines::default(),
	}))
}

/// Starts the portal session on its own thread: the dialog, the stream,
/// the chores.
struct Handshake {
	/// libpipewire.
	lib:       &'static pipewire::Lib,
	/// The portal.
	portal:    Arc<portal::Portal>,
	/// What it offers.
	plan:      portal::Plan,
	/// Shared with the source.
	status:    Arc<Status>,
	/// Where the started session goes.
	live:      Arc<Mutex<Option<Live>>>,
	/// The clipboard, when the portal shares it.
	clipboard: Option<Arc<chores::Clipboard>>,
	/// The chores thread's queue (the signal thread feeds it too).
	chores:    (flume::Sender<chores::Chore>, flume::Receiver<chores::Chore>),
}

impl Handshake {
	/// Starts the session and hands it to the source, or fails the sink.
	fn run(self) {
		let _span = tracing::debug_span!("portal_start").entered();
		let started = self.start();
		let mut live = self.live.lock();
		match started {
			Ok(started) if self.status.closing.load(Ordering::Acquire) => {
				// The source went meanwhile; the session goes with the
				// connection.
				drop(live);
				drop(started);
			},
			Ok(started) if !self.status.went_live() => {
				drop(live);
				drop(started);
				self
					.status
					.fail(Failure::new(FailureKind::DisplayGone, stencil_i18n::tr!("portal.ended")));
			},
			Ok(started) => {
				if started.clipboard
					&& self
						.clipboard
						.as_ref()
						.is_some_and(|clipboard| clipboard.offered())
					&& let Err(failure) = self.portal.set_selection(&started.session)
				{
					tracing::debug!(error = %failure, "cannot offer the viewer's clipboard");
				}
				*live = Some(started);
			},
			Err(failure) => {
				drop(live);
				self.status.fail(failure);
			},
		}
	}

	/// The dialog, then the stream and the chores thread.
	fn start(&self) -> Result<Live, Failure> {
		let session = self.portal.start(&self.plan)?;
		let node = session.stream.node;
		if !self.plan.cursor_metadata() {
			// Frames carry the pointer.
			self.status.sink.cursor(None);
		}
		let fd = self.portal.pipewire_remote(&session.path)?;
		let preferred = session.stream.size.unwrap_or((1920, 1080));
		let capture = pipewire::Capture::start(self.lib, fd, node, preferred, self.status.clone())?;
		let clipboard = self.clipboard.clone().filter(|_| session.clipboard);
		let (tx, rx) = self.chores.clone();
		let chores =
			chores::Chores::start(self.portal.connection(), session.path.clone(), clipboard, tx, rx)
				.map_err(|e| {
				Failure::new(
					FailureKind::Other,
					stencil_i18n::tr!("capture.thread_start", error = stencil_i18n::Arg::display(&e)),
				)
			})?;
		tracing::debug!(
			node,
			devices = ?session.devices,
			clipboard = session.clipboard,
			"portal session started"
		);
		Ok(Live {
			capture,
			chores,
			session: session.path,
			node,
			devices: session.devices,
			logical: session.stream.size,
			clipboard: session.clipboard,
		})
	}
}

/// A started portal session.
struct Live {
	/// The `PipeWire` stream.
	capture:   pipewire::Capture,
	/// The thread answering clipboard requests and ending scrolls.
	chores:    chores::Chores,
	/// The portal session's handle.
	session:   OwnedObjectPath,
	/// The stream's `PipeWire` node (input names it).
	node:      u32,
	/// `RemoteDesktop` devices the host granted; `None` for a view-only
	/// `ScreenCast` session.
	devices:   Option<u32>,
	/// The stream's size in the compositor's logical coordinates.
	logical:   Option<(u32, u32)>,
	/// The portal shares the host's clipboard with the session.
	clipboard: bool,
}

/// What the capture thread, the portal's signal thread and the session's
/// source share.
struct Status {
	/// Where frames, the pointer and failures go.
	sink:    Sink,
	/// What the session shares.
	target:  Target,
	/// The source is being dropped: its own teardown is no failure.
	closing: AtomicBool,
	/// [`Status::fail`] ran.
	failed:  AtomicBool,
	/// The session started and went to the source.
	live:    AtomicBool,
	/// The portal closed the session.
	closed:  AtomicBool,
	/// The stream's frame size, `width << 32 | height` (0: not negotiated).
	frame:   AtomicU64,
}

impl Status {
	/// The status of a session sharing `target`, reporting to `sink`.
	const fn new(sink: Sink, target: Target) -> Self {
		Self {
			sink,
			target,
			closing: AtomicBool::new(false),
			failed: AtomicBool::new(false),
			live: AtomicBool::new(false),
			closed: AtomicBool::new(false),
			frame: AtomicU64::new(0),
		}
	}

	/// Reports `failure` once, unless the source is being dropped.
	fn fail(&self, failure: Failure) {
		if !self.closing.load(Ordering::Acquire) && !self.failed.swap(true, Ordering::AcqRel) {
			tracing::debug!(kind = ?failure.kind, message = %failure.message, "portal session failed");
			self.sink.fail(failure);
		}
	}

	/// The portal closed the session: sharing ends if it had started (one
	/// still starting fails with the host's answer instead).
	fn session_closed(&self) {
		self.closed.store(true, Ordering::SeqCst);
		if self.live.load(Ordering::SeqCst) {
			self.fail(Failure::new(FailureKind::DisplayGone, stencil_i18n::tr!("portal.ended")));
		}
	}

	/// The session goes to the source; `false` when the portal closed it
	/// meanwhile.
	fn went_live(&self) -> bool {
		self.live.store(true, Ordering::SeqCst);
		!self.closed.load(Ordering::SeqCst)
	}

	/// The stream's frames are `width` × `height` from now on; the host's
	/// display list follows when that is news.
	fn set_frame(&self, width: u32, height: u32) {
		let size = (u64::from(width) << 32) | u64::from(height);
		self.frame.store(size, Ordering::Relaxed);
		if self.target.last_size().swap(size, Ordering::Relaxed) != size {
			self.sink.displays_changed();
		}
	}

	/// The stream's frame size, if negotiated.
	fn frame(&self) -> Option<(u32, u32)> {
		let size = self.frame.load(Ordering::Relaxed);
		(size != 0).then_some(((size >> 32) as u32, size as u32))
	}
}

/// A portal session being shared.
struct Wayland {
	/// The portal connection and its signal thread.
	portal:    Arc<portal::Portal>,
	/// Shared with the capture, signal and handshake threads.
	status:    Arc<Status>,
	/// The session, once the host accepted.
	live:      Arc<Mutex<Option<Live>>>,
	/// The thread starting the session.
	handshake: Option<JoinHandle<()>>,
	/// The portal offers `RemoteDesktop` (input at all).
	remote:    bool,
	/// Text crossing the host's clipboard, when the portal shares it.
	clipboard: Option<Arc<chores::Clipboard>>,
	/// Fractions of wheel lines not sent yet.
	lines:     Lines,
}

impl Wayland {
	/// Runs `inject` with the started session when the host granted
	/// `device`; drops the input before the session started.
	fn inject(
		&self,
		device: u32,
		inject: impl FnOnce(&Live) -> Result<(), Failure>,
	) -> Result<(), Failure> {
		let view_only =
			|| Failure::new(FailureKind::InputPermission, stencil_i18n::tr!("portal.view_only"));
		if !self.remote {
			return Err(view_only());
		}
		let live = self.live.lock();
		let Some(live) = live.as_ref() else {
			return Ok(());
		};
		let Some(devices) = live.devices else {
			return Err(view_only());
		};
		if devices & device == 0 {
			let message = if device == DEVICE_POINTER {
				stencil_i18n::tr!("portal.pointer_denied")
			} else {
				stencil_i18n::tr!("portal.keyboard_denied")
			};
			return Err(Failure::new(FailureKind::InputPermission, message));
		}
		inject(live)
	}

	/// The logical size of one display px (the stream's scale inverted).
	fn px(&self, live: &Live) -> f64 {
		match (self.status.frame(), live.logical) {
			(Some((width, _)), Some((logical, _))) if width != 0 && logical != 0 => {
				f64::from(logical) / f64::from(width)
			},
			_ => 1.0,
		}
	}
}

impl Source for Wayland {
	fn motion(&mut self, x: f32, y: f32) -> Result<(), Failure> {
		self.inject(DEVICE_POINTER, |live| {
			let at = to_stream(x, y, self.status.frame(), live.logical);
			let body = (&live.session, options(), live.node, at.x, at.y);
			self.portal.notify("NotifyPointerMotionAbsolute", &body)
		})
	}

	fn button(&mut self, button: Button, down: bool) -> Result<(), Failure> {
		self.inject(DEVICE_POINTER, |live| {
			let body = (&live.session, options(), evdev_button(button), u32::from(down));
			self.portal.notify("NotifyPointerButton", &body)
		})
	}

	fn wheel(&mut self, dx: f32, dy: f32, lines: bool) -> Result<(), Failure> {
		let steps: Vec<_> = if lines {
			self.lines.steps(dx, dy).collect()
		} else {
			Vec::new()
		};
		self.inject(DEVICE_POINTER, |live| {
			if lines {
				for (axis, steps) in steps {
					let body = (&live.session, options(), axis, steps);
					self.portal.notify("NotifyPointerAxisDiscrete", &body)?;
				}
				return Ok(());
			}
			let px = self.px(live);
			let finish = HashMap::from([("finish", Variant::from(false))]);
			let body = (&live.session, finish, f64::from(dx) * px, f64::from(dy) * px);
			self.portal.notify("NotifyPointerAxis", &body)?;
			live.chores.scrolled();
			Ok(())
		})
	}

	fn key(&mut self, code: Code, down: bool) -> Result<(), Failure> {
		self.inject(DEVICE_KEYBOARD, |live| {
			let Some(key) = code.evdev() else {
				return Ok(());
			};
			let body = (&live.session, options(), i32::from(key), u32::from(down));
			self.portal.notify("NotifyKeyboardKeycode", &body)
		})
	}

	fn text(&mut self, text: &str) -> Result<(), Failure> {
		self.inject(DEVICE_KEYBOARD, |live| {
			for keysym in text.chars().filter_map(keysym) {
				for state in [1_u32, 0] {
					let body = (&live.session, options(), keysym, state);
					self.portal.notify("NotifyKeyboardKeysym", &body)?;
				}
			}
			Ok(())
		})
	}

	fn clipboard(&mut self) -> Option<String> {
		self.clipboard.as_ref()?.take_incoming()
	}

	fn set_clipboard(&mut self, text: &str) -> Result<(), Failure> {
		let unsupported =
			|| Failure::new(FailureKind::Unsupported, stencil_i18n::tr!("portal.no_clipboard"));
		let clipboard = self.clipboard.as_ref().ok_or_else(unsupported)?;
		let live = self.live.lock();
		match live.as_ref() {
			// Offered once the session starts.
			None => {
				clipboard.offer(text);
				Ok(())
			},
			Some(live) if live.clipboard => {
				clipboard.offer(text);
				self.portal.set_selection(&live.session)
			},
			Some(_) => Err(unsupported()),
		}
	}
}

impl Drop for Wayland {
	fn drop(&mut self) {
		let _span = tracing::debug_span!("portal_close").entered();
		self.status.closing.store(true, Ordering::Release);
		let live = self.live.lock().take();
		let chores = live.map(|live| {
			// No frames during teardown.
			drop(live.capture);
			live.chores
		});
		// Closes the session (and a dialog still up): the handshake's calls
		// fail and its thread ends.
		self.portal.shutdown();
		drop(chores);
		if let Some(handshake) = self.handshake.take() {
			let _ = handshake.join();
		}
	}
}

/// No options (`a{sv}`).
fn options() -> HashMap<&'static str, Variant<'static>> {
	HashMap::new()
}

/// The evdev code of `button` (`BTN_*`), as `NotifyPointerButton` takes it.
const fn evdev_button(button: Button) -> i32 {
	match button {
		Button::Left => 0x110,
		Button::Right => 0x111,
		Button::Middle => 0x112,
		Button::Back => 0x113,
		Button::Forward => 0x114,
	}
}

/// The X keysym typing `ch` (Latin-1 as is, the rest Unicode keysyms;
/// line breaks and tabs as Return and Tab); `None` for other control
/// characters.
fn keysym(ch: char) -> Option<i32> {
	match ch {
		'\n' | '\r' => Some(0xff0d),
		'\t' => Some(0xff09),
		ch if ch.is_control() => None,
		ch if u32::from(ch) <= 0xff => Some(u32::from(ch) as i32),
		ch => Some(0x0100_0000 + u32::from(ch) as i32),
	}
}

/// Display px (`x`, `y`) in the stream's coordinates: scaled from the
/// frame's size to the stream's logical size when both are known, kept on
/// the stream.
fn to_stream(
	x: f32,
	y: f32,
	frame: Option<(u32, u32)>,
	logical: Option<(u32, u32)>,
) -> stencil_math::DVec2 {
	let (x, y) = (f64::from(x), f64::from(y));
	let (sx, sy, bounds) = match (frame, logical) {
		(Some((fw, fh)), Some((lw, lh))) if fw != 0 && fh != 0 && lw != 0 && lh != 0 => {
			(f64::from(lw) / f64::from(fw), f64::from(lh) / f64::from(fh), Some((lw, lh)))
		},
		_ => (1.0, 1.0, frame.or(logical)),
	};
	let (x, y) = (x * sx, y * sy);
	match bounds {
		Some((w, h)) if w != 0 && h != 0 => {
			stencil_math::DVec2::new(x.clamp(0.0, f64::from(w - 1)), y.clamp(0.0, f64::from(h - 1)))
		},
		_ => stencil_math::DVec2::new(x.max(0.0), y.max(0.0)),
	}
}

/// Wheel lines owed: notched scrolls go as whole discrete steps, fractions
/// add up until they make one.
#[derive(Default)]
struct Lines {
	/// Horizontal lines not sent.
	x: f32,
	/// Vertical lines not sent.
	y: f32,
}

impl Lines {
	/// The discrete steps (axis, steps) scrolling `dx`, `dy` more lines
	/// makes, vertical first; positive scrolls down and right, as both the
	/// protocol's wheel and the portal's axes do.
	fn steps(&mut self, dx: f32, dy: f32) -> impl Iterator<Item = (u32, i32)> {
		self.y += dy;
		self.x += dx;
		let (y, x) = (self.y.trunc(), self.x.trunc());
		self.y -= y;
		self.x -= x;
		[(AXIS_VERTICAL, y as i32), (AXIS_HORIZONTAL, x as i32)]
			.into_iter()
			.filter(|&(_, steps)| steps != 0)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_session_is_wayland_by_its_own_variables_or_any_compositor_socket() {
		let dir = std::env::temp_dir().join(format!("stencil-screen-detect-{}", std::process::id()));
		std::fs::create_dir_all(&dir).expect("runtime directory");
		let runtime = dir.to_str().expect("a UTF-8 temporary directory");
		// A session with `vars` and that runtime directory: whatever this
		// process's environment says, only the session's own decides.
		let env = |vars: &[(&str, &str)]| {
			vars
				.iter()
				.copied()
				.chain([("XDG_RUNTIME_DIR", runtime)])
				.collect::<SessionEnv>()
		};
		assert!(!detect(&env(&[])), "no variable and no compositor");
		assert!(detect(&env(&[("WAYLAND_DISPLAY", "wayland-1")])));
		assert!(detect(&env(&[("XDG_SESSION_TYPE", "wayland")])));
		// A compositor under another name than `wayland-0`.
		std::fs::write(dir.join("wayland-1.lock"), "").expect("lock file");
		assert!(!detect(&env(&[])), "a lock file is no compositor");
		let compositor =
			std::os::unix::net::UnixListener::bind(dir.join("wayland-1")).expect("socket");
		assert!(detect(&env(&[])));
		assert!(!detect(&env(&[("XDG_SESSION_TYPE", "x11")])), "an X11 session, whatever listens");
		drop(compositor);
		assert!(!detect(&env(&[])), "a socket nobody listens on");
		std::fs::remove_dir_all(&dir).expect("removing the runtime directory");
	}

	#[test]
	fn buttons_are_evdev_codes() {
		assert_eq!(evdev_button(Button::Left), 0x110); // BTN_LEFT
		assert_eq!(evdev_button(Button::Right), 0x111); // BTN_RIGHT
		assert_eq!(evdev_button(Button::Middle), 0x112); // BTN_MIDDLE
		assert_eq!(evdev_button(Button::Back), 0x113); // BTN_SIDE
		assert_eq!(evdev_button(Button::Forward), 0x114); // BTN_EXTRA
	}

	#[test]
	fn text_goes_as_keysyms() {
		assert_eq!(keysym('a'), Some(0x61));
		assert_eq!(keysym('é'), Some(0xe9)); // Latin-1 keysyms are the code point
		assert_eq!(keysym('€'), Some(0x0100_20ac)); // the rest: 0x1000000 + code point
		assert_eq!(keysym('😀'), Some(0x0101_f600));
		assert_eq!(keysym('\n'), Some(0xff0d)); // Return
		assert_eq!(keysym('\t'), Some(0xff09)); // Tab
		assert_eq!(keysym('\u{7}'), None);
		assert_eq!(keysym('\u{85}'), None);
	}

	#[test]
	fn pointer_maps_display_px_to_the_stream() {
		// A 2× monitor: 2560×1600 frames, a 1280×800 logical stream.
		let hidpi = (Some((2560, 1600)), Some((1280, 800)));
		assert_eq!(
			to_stream(1000.0, 500.0, hidpi.0, hidpi.1),
			stencil_math::DVec2::new(500.0, 250.0)
		);
		// Kept on the stream.
		assert_eq!(to_stream(-5.0, 5000.0, hidpi.0, hidpi.1), stencil_math::DVec2::new(0.0, 799.0));
		// Same size, or no logical size known: as is.
		assert_eq!(
			to_stream(10.5, 20.0, Some((1920, 1080)), Some((1920, 1080))),
			stencil_math::DVec2::new(10.5, 20.0)
		);
		assert_eq!(
			to_stream(10.5, 20.0, Some((1920, 1080)), None),
			stencil_math::DVec2::new(10.5, 20.0)
		);
		assert_eq!(
			to_stream(4000.0, 20.0, Some((1920, 1080)), None),
			stencil_math::DVec2::new(1919.0, 20.0)
		);
		// Before the first frame: nothing to scale by.
		assert_eq!(
			to_stream(10.0, 20.0, None, Some((1280, 800))),
			stencil_math::DVec2::new(10.0, 20.0)
		);
		assert_eq!(to_stream(10.0, 20.0, None, None), stencil_math::DVec2::new(10.0, 20.0));
	}

	#[test]
	fn wheel_lines_keep_their_signs_and_fractions() {
		let mut lines = Lines::default();
		// Down 3 lines, left 1: positive vertical is down, negative
		// horizontal is left, vertical first.
		assert_eq!(lines.steps(-1.0, 3.0).collect::<Vec<_>>(), [
			(AXIS_VERTICAL, 3),
			(AXIS_HORIZONTAL, -1)
		]);
		assert_eq!(lines.steps(0.0, -1.0).collect::<Vec<_>>(), [(AXIS_VERTICAL, -1)]);
		// Halves add up to a step; nothing is sent before.
		assert_eq!(lines.steps(0.0, 0.5).count(), 0);
		assert_eq!(lines.steps(0.0, 0.5).collect::<Vec<_>>(), [(AXIS_VERTICAL, 1)]);
		assert_eq!(lines.steps(-0.75, 0.0).count(), 0);
		assert_eq!(lines.steps(-0.25, 0.0).collect::<Vec<_>>(), [(AXIS_HORIZONTAL, -1)]);
	}
}
