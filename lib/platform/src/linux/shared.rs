//! What every window of the process shares, whichever display server it
//! is on: the server's connection ([`Server`]), the seat's input state, the
//! waker other threads use, the desktop's settings, and the loop's
//! services both servers' event loops run each turn.

use std::{
	cell::{Cell, RefCell},
	io,
	os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
	rc::Rc,
	sync::Arc,
};

use parking_lot::Mutex;
use stencil_input::Held;

#[cfg(not(feature = "webview"))]
use super::web::WebViewId;
use super::{
	keyboard::Keyboard,
	now,
	payload::Selection,
	wayland,
	window::{Native, Win},
	x11,
};
#[cfg(feature = "global-input")]
use crate::GlobalInput;
#[cfg(feature = "webview")]
use crate::WebViewId;
#[cfg(feature = "tray")]
use crate::menu::Command;
#[cfg(feature = "webview")]
use crate::webengine::glib::Glib;
use crate::{App, ClipboardData, DVec2, DragData, DragOps, DropOp, Event, Image, WindowOptions};

/// Client-side key repeat of the key held last.
#[derive(Clone, Copy, Debug)]
pub struct Repeat {
	/// Its evdev code.
	pub code:     u32,
	/// The window it repeats in.
	pub window:   u64,
	/// When the next repeat is due (host clock).
	pub due:      f64,
	/// Seconds between repeats.
	pub interval: f64,
}

impl Repeat {
	/// The repeat after this one, fired at `now`: on its cadence, or an
	/// interval from `now` when the loop fell behind. Repeats missed while
	/// the app was busy are dropped, not typed in a burst once it catches
	/// up.
	fn after(self, now: f64) -> Self {
		let next = self.due + self.interval;
		Self {
			due: if next > now {
				next
			} else {
				now + self.interval
			},
			..self
		}
	}
}

/// Scroll deltas of one pointer frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct Axes {
	/// Horizontal travel (surface px, or wheel notches when `wheel`).
	pub dx:      f64,
	/// Vertical travel.
	pub dy:      f64,
	/// High-resolution wheel steps (120 per notch) arrived.
	pub steps:   (i32, i32),
	/// The source is a wheel (not a finger or knob).
	pub wheel:   bool,
	/// The source is a finger on a touchpad.
	pub finger:  bool,
	/// The fingers lifted (Wayland's `axis_stop`, a pause on X11).
	pub stopped: bool,
	/// Anything arrived this frame.
	pub any:     bool,
	/// The server's timestamp (ms) of its latest axis event.
	pub time:    Option<u32>,
}

/// A touch point down on a window.
#[derive(Clone, Copy, Debug)]
pub struct Touch {
	/// The server's id.
	pub id:      i32,
	/// The window it landed on.
	pub window:  u64,
	/// Last position.
	pub pos:     DVec2,
	/// The first finger down.
	pub primary: bool,
	/// The web view and strip it landed on (positions are the strip's on
	/// Wayland, the window's on X11).
	pub web:     Option<(WebViewId, usize)>,
}

/// The seat's input state, as both servers report it.
#[derive(Default)]
pub struct Seat {
	/// The keymap and its state.
	pub xkb:            RefCell<Option<Keyboard>>,
	/// Modifiers held.
	pub held:           Cell<Held>,
	/// The window under the pointer.
	pub pointer_focus:  Cell<Option<u64>>,
	/// The window with keyboard focus.
	pub keyboard_focus: Cell<Option<u64>>,
	/// The window the input method is enabled on.
	pub text_focus:     Cell<Option<u64>>,
	/// Pointer position over its window.
	pub pointer_pos:    Cell<DVec2>,
	/// Mouse buttons held (bit per [`crate::PointerButton`]).
	pub buttons:        Cell<u8>,
	/// A touchpad scroll gesture is in progress (its next step continues it).
	pub scrolling:      Cell<bool>,
	/// Host time of the pointer frame being dispatched, when the server
	/// stamped it ([`crate::Host::event_time`]).
	pub event_time:     Cell<Option<f64>>,
	/// Characters per second and delay (ms) of client-side key repeat (0
	/// rate: the server repeats keys itself, as X does).
	pub repeat_info:    Cell<(i32, i32)>,
	/// The repeating key.
	pub repeat:         Cell<Option<Repeat>>,
	/// Touch points down.
	pub touches:        RefCell<Vec<Touch>>,
	/// The pinch's cumulative scale so far.
	pub pinch_scale:    Cell<f64>,
	/// The pinch's cumulative rotation so far (degrees).
	pub pinch_rotation: Cell<f64>,
	/// Fingers of the swipe in progress (only three-finger swipes are
	/// reported).
	pub swipe_fingers:  Cell<u32>,
}

/// The desktop's settings, read from the settings portal.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DesktopSettings {
	/// Dark color scheme preferred.
	pub dark:              bool,
	/// Animations disabled.
	pub reduce_motion:     bool,
	/// Higher contrast preferred by the settings portal.
	pub increase_contrast: bool,
	/// Accent color.
	pub accent:            Option<stencil_color::Rgba>,
	/// Middle-click paste turned off (GNOME's `gtk-enable-primary-paste`).
	pub middle_paste_off:  bool,
}

/// Work other threads hand to the event loop.
#[derive(Debug)]
pub enum Message {
	/// [`Proxy::wake`](crate::Proxy::wake) of window `id`.
	Wake(u64),
	/// An event for window `id` (dialog answers, notification clicks).
	Event(u64, Event),
	/// The desktop's settings changed.
	Settings(DesktopSettings),
	/// The notification service handed over the activation token of the
	/// user's action on a notification, just before telling which one.
	ActivationToken(String),
	/// A second launch forwarded its command line.
	SecondInstance,
	/// The user chose a row of window `id`'s tray menu.
	#[cfg(feature = "tray")]
	Menu(u64, Command),
}

/// Wakes the event loop from any thread with [`Message`]s.
#[derive(Debug)]
pub struct Waker {
	/// An `eventfd` the loop polls.
	fd:      OwnedFd,
	/// Messages not yet delivered.
	pending: Mutex<Vec<Message>>,
}

impl Waker {
	/// A fresh `eventfd`.
	fn new() -> io::Result<Self> {
		// SAFETY: plain syscall; the result is checked.
		let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
		if fd < 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: `fd` is a new descriptor owned by nobody else.
		Ok(Self { fd: unsafe { OwnedFd::from_raw_fd(fd) }, pending: Mutex::new(Vec::new()) })
	}

	/// Queues `message` and wakes the loop. A window's wake already queued
	/// covers a new one: the app drains all of its pending work per wake, so
	/// a worker waking per item costs one wake per loop turn, not a backlog.
	pub fn send(&self, message: Message) {
		let mut pending = self.pending.lock();
		if let Message::Wake(id) = message
			&& pending
				.iter()
				.any(|queued| matches!(queued, Message::Wake(other) if *other == id))
		{
			return;
		}
		pending.push(message);
		drop(pending);
		let one = 1u64;
		// SAFETY: writes 8 bytes from `one` to the eventfd; a full counter
		// (never reached) would fail harmlessly.
		unsafe { libc::write(self.fd.as_raw_fd(), (&raw const one).cast(), 8) };
	}

	/// The descriptor the loop polls.
	pub fn fd(&self) -> BorrowedFd<'_> {
		self.fd.as_fd()
	}

	/// Resets the eventfd and takes the queued messages.
	fn take(&self) -> Vec<Message> {
		let mut count = 0u64;
		// SAFETY: reads 8 bytes into `count`; non-blocking.
		unsafe { libc::read(self.fd.as_raw_fd(), (&raw mut count).cast(), 8) };
		std::mem::take(&mut *self.pending.lock())
	}
}

/// The app's answer to the drag event being handled
/// ([`Host::set_drop_operation`](crate::Host::set_drop_operation)), which
/// the server's drag protocol then reports to the drag's source.
#[derive(Default)]
pub struct DropAnswer {
	/// A drag event is being handled: its answer is being collected.
	answering: Cell<bool>,
	/// The answer given while handling it.
	answer:    Cell<Option<DropOp>>,
}

impl DropAnswer {
	/// `event` is about to be handled: a drag event's answer starts as a
	/// rejection. Returns whether it is one.
	pub fn begin(&self, event: &Event) -> bool {
		let drag = matches!(event, Event::DragEnter { .. } | Event::DragOver { .. });
		if drag {
			self.answering.set(true);
			self.answer.set(None);
		}
		drag
	}

	/// Records the app's answer; no-op outside a drag event.
	pub fn set(&self, op: Option<DropOp>) {
		if self.answering.get() {
			self.answer.set(op);
		}
	}

	/// The drag event was handled: its answer.
	pub fn end(&self) -> Option<DropOp> {
		self.answering.set(false);
		self.answer.take()
	}
}

/// The display server the windows are on, with its process-wide state.
pub enum Server {
	/// A Wayland compositor.
	Wayland(Rc<wayland::Conn>),
	/// An X server.
	X11(Rc<x11::Conn>),
}

impl Server {
	/// Opens a window with `options` driven by `app` (see
	/// [`window::open`](super::window::open)).
	pub fn open(&self, shared: &Rc<Shared>, options: &WindowOptions, app: Box<dyn App>) -> Rc<Win> {
		let id = shared.next_id();
		let native = match self {
			Self::Wayland(wl) => Native::Wayland(wayland::Toplevel::new(wl, id, options)),
			Self::X11(x) => Native::X11(x11::Toplevel::new(x, id, options)),
		};
		super::window::open(shared, id, native, options, app)
	}

	/// The clipboard as a read finds it, readable on any thread.
	pub fn clipboard(&self) -> Selection {
		match self {
			Self::Wayland(wl) => wl.data.clipboard(wl),
			Self::X11(x) => x.data.clipboard(x),
		}
	}

	/// Replaces the clipboard with `data` (empty data clears it).
	pub fn set_clipboard(&self, shared: &Shared, data: &ClipboardData) {
		match self {
			Self::Wayland(wl) => wl.data.set_clipboard(wl, data),
			Self::X11(x) => x.data.set_clipboard(x, shared, data),
		}
	}

	/// The primary selection as a read finds it, readable on any thread.
	pub fn primary(&self) -> Selection {
		match self {
			Self::Wayland(wl) => wl.data.primary(wl),
			Self::X11(x) => x.data.primary(x),
		}
	}

	/// Makes `text` the primary selection.
	pub fn set_primary(&self, text: String) {
		match self {
			Self::Wayland(wl) => wl.data.set_primary(wl, text),
			Self::X11(x) => x.data.set_primary(x, text),
		}
	}

	/// Tells the drag over `win` what a drop would do (`None`: rejected).
	pub fn drop_answered(&self, win: &Win, op: Option<DropOp>) {
		match self {
			Self::Wayland(wl) => wl.data.answered(win, op),
			Self::X11(x) => x.data.answered(x, win, op),
		}
	}

	/// Records a drag out of `win` to start after the event being handled
	/// (see [`Host::start_drag`](crate::Host::start_drag)).
	pub fn request_drag(
		&self,
		win: &Win,
		data: &DragData,
		image: Option<(&Image, DVec2)>,
		allowed: DragOps,
	) {
		match self {
			Self::Wayland(wl) => wl.data.request_drag(wl, win, data, image, allowed),
			Self::X11(x) => x.data.request_drag(x, win, data, image, allowed),
		}
	}

	/// Starts the drag `win` asked for during the event it just handled.
	pub fn start_pending_drag(&self, win: &Win) {
		match self {
			Self::Wayland(wl) => wl.data.start_pending_drag(wl, win),
			Self::X11(x) => x.data.start_pending_drag(x, win),
		}
	}

	/// The connected monitors.
	pub fn displays(&self) -> Vec<crate::Display> {
		match self {
			Self::Wayland(wl) => wl.displays(),
			Self::X11(x) => x.displays(),
		}
	}

	/// The pointer's position on the screen in points, where the server
	/// tells: always on X11; on Wayland only while it is over (or a press
	/// holds it on) one of the windows whose place is known, layer surfaces.
	pub fn cursor_position(&self, shared: &Shared) -> Option<DVec2> {
		match self {
			Self::Wayland(_) => {
				let seat = &shared.seat;
				let win = seat.pointer_focus.get().and_then(|id| shared.window(id))?;
				let origin = win.wayland()?.screen_origin()?;
				let pos = seat.pointer_pos.get();
				Some(origin + pos)
			},
			Self::X11(x) => x.cursor_position(),
		}
	}

	/// Starts (`on`) or stops listening for input anywhere on the display:
	/// X11's raw `XInput` 2 events on the root window; Wayland gives
	/// clients no such thing.
	#[cfg(feature = "global-input")]
	fn monitor_input(&self, on: bool) {
		match self {
			Self::Wayland(_) => {
				if on {
					tracing::debug!("no global input on Wayland: the monitor stays silent");
				}
			},
			Self::X11(x) => x.monitor_input(on),
		}
	}

	/// Seconds since the user's last input, where the server tells.
	pub fn idle_seconds(&self) -> Option<f64> {
		match self {
			Self::Wayland(_) => None,
			Self::X11(x) => x.idle_seconds(),
		}
	}
}

/// What [`Shared::poll`] found ready.
pub struct Polled {
	/// The server's connection is readable.
	pub conn: bool,
	/// Messages arrived.
	messages: bool,
	/// The web engine's main context, when it was polled.
	#[cfg(feature = "webview")]
	glib:     Option<&'static Glib>,
}

/// Everything the windows share.
pub struct Shared {
	/// The display server.
	pub server:           Server,
	/// Open windows, oldest first.
	pub windows:          RefCell<Vec<Rc<Win>>>,
	/// Input state.
	pub seat:             Seat,
	/// Cross-thread wakes and messages.
	pub waker:            Arc<Waker>,
	/// The desktop's settings, notifications and file manager on the
	/// session bus, served by a thread that ends once this is dropped; `None`
	/// when it cannot start.
	pub desktop:          Option<super::desktop::Desktop>,
	/// The desktop's settings.
	pub settings:         Cell<DesktopSettings>,
	/// The activation token another program handed over (the user's last
	/// action on a notification, or the launcher of a `tern open`), until a
	/// window activates with it: a compositor moves focus only for a token
	/// of a recent input event, and the window's own last one went with the
	/// focus.
	pub activation_token: RefCell<Option<String>>,
	/// The app's answer to the drag event being handled.
	pub drop:             DropAnswer,
	/// Id of the next window.
	next_window:          Cell<u64>,
	/// The app asked to quit.
	pub quitting:         Cell<bool>,
	/// The web engine's GLib main context, driven by the loop once a web
	/// view loaded an engine.
	#[cfg(feature = "webview")]
	pub glib:             Cell<Option<&'static Glib>>,
	/// The descriptors the loop polls: the server's connection, the waker,
	/// then the web engine's (kept between turns).
	fds:                  RefCell<Vec<libc::pollfd>>,
	/// Windows that turned the global input monitor on, in that order.
	#[cfg(feature = "global-input")]
	monitoring:           RefCell<Vec<u64>>,
}

impl Shared {
	/// The state of a process on `server`.
	///
	/// # Errors
	/// The loop's waker (an `eventfd`) cannot be made.
	pub fn new(server: Server) -> Result<Self, String> {
		let waker = Arc::new(
			Waker::new().map_err(|err| format!("cannot create the event loop's waker: {err}"))?,
		);
		Ok(Self {
			server,
			windows: RefCell::new(Vec::new()),
			seat: Seat::default(),
			desktop: super::desktop::Desktop::start(&waker),
			waker,
			settings: Cell::new(DesktopSettings::default()),
			activation_token: RefCell::new(None),
			drop: DropAnswer::default(),
			next_window: Cell::new(1),
			quitting: Cell::new(false),
			#[cfg(feature = "webview")]
			glib: Cell::new(None),
			fds: RefCell::new(Vec::new()),
			#[cfg(feature = "global-input")]
			monitoring: RefCell::new(Vec::new()),
		})
	}

	/// Turns the global input monitor on or off for window `id`; the server
	/// listens while any window wants it.
	#[cfg(feature = "global-input")]
	pub fn set_input_monitor(&self, id: u64, on: bool) {
		let mut monitoring = self.monitoring.borrow_mut();
		let was = !monitoring.is_empty();
		match (on, monitoring.iter().position(|&other| other == id)) {
			(true, None) => monitoring.push(id),
			(false, Some(at)) => {
				monitoring.remove(at);
			},
			_ => return,
		}
		let now = !monitoring.is_empty();
		drop(monitoring);
		if was != now {
			self.server.monitor_input(now);
		}
	}

	/// Delivers `input` to every window that wanted it when it arrived and
	/// still does at its turn: a window handling it may turn its monitor off
	/// or close, which must neither make another window miss it nor reach
	/// one that left.
	#[cfg(feature = "global-input")]
	pub fn global_input(&self, input: GlobalInput) {
		let owners = self.monitoring.borrow().clone();
		for id in owners {
			let wanted = self.monitoring.borrow().contains(&id);
			if wanted && let Some(win) = self.window(id) {
				win.dispatch(Event::GlobalInput(input));
			}
		}
	}

	/// A fresh window id.
	fn next_id(&self) -> u64 {
		let id = self.next_window.get();
		self.next_window.set(id + 1);
		id
	}

	/// Window `id`, if open.
	pub fn window(&self, id: u64) -> Option<Rc<Win>> {
		self.windows.borrow().iter().find(|w| w.id == id).cloned()
	}

	/// The open windows (a snapshot: callbacks may open or close windows).
	pub fn all_windows(&self) -> Vec<Rc<Win>> {
		self.windows.borrow().clone()
	}

	/// The window with keyboard focus, else the first one.
	pub fn key_window(&self) -> Option<Rc<Win>> {
		self
			.seat
			.keyboard_focus
			.get()
			.and_then(|id| self.window(id))
			.or_else(|| self.windows.borrow().first().cloned())
	}

	/// Whether the loop is done: the last window closed or the app quit.
	pub fn finished(&self) -> bool {
		self.windows.borrow().is_empty() || self.quitting.get()
	}

	/// Delivers the messages other threads sent.
	pub fn deliver(&self) {
		for message in self.waker.take() {
			match message {
				Message::Wake(id) => {
					if let Some(win) = self.window(id) {
						win.wake();
					}
				},
				Message::Event(id, event) => {
					if let Some(win) = self.window(id) {
						win.dispatch(event);
					}
				},
				Message::Settings(settings) => self.set_settings(settings),
				Message::ActivationToken(token) => {
					self.activation_token.replace(Some(token));
				},
				#[cfg(feature = "tray")]
				Message::Menu(id, command) => {
					if let Some(win) = self.window(id) {
						win.run_command(command);
					}
				},
				// With no window left to show it, or the app quitting, a
				// launch is turned down: its own process opens a window.
				Message::SecondInstance => {
					for pending in crate::instance::take() {
						if !self.quitting.get()
							&& let Some(win) = self.key_window()
							&& let Some(launch) = pending.accept()
						{
							win.dispatch(Event::SecondInstance { args: launch.args, cwd: launch.cwd });
						}
					}
				},
			}
		}
	}

	/// Records the desktop's new settings and tells every window what
	/// changed in its appearance (middle-click paste is read when a middle
	/// click asks for it).
	fn set_settings(&self, settings: DesktopSettings) {
		let old = self.settings.replace(settings);
		let mut events = Vec::new();
		if old.dark != settings.dark {
			events.push(Event::Appearance { dark: settings.dark });
		}
		if old.reduce_motion != settings.reduce_motion {
			events.push(Event::ReduceMotion(settings.reduce_motion));
		}
		if old.increase_contrast != settings.increase_contrast {
			events.push(Event::IncreaseContrast(settings.increase_contrast));
		}
		if old.accent != settings.accent
			&& let Some(accent) = settings.accent
		{
			events.push(Event::AccentColor(accent));
		}
		for win in self.all_windows() {
			#[cfg(feature = "tray")]
			win.tray_scheme(settings.dark);
			for event in &events {
				win.dispatch(event.clone());
			}
		}
	}

	/// Whether the held key's next client-side repeat is due: the loop
	/// reads the server first, so a release that arrived while the app was
	/// busy cancels it.
	pub fn repeat_due(&self) -> bool {
		self.seat.repeat.get().is_some_and(|r| r.due <= now())
	}

	/// Runs due timers, frames and at most one key repeat ([`Repeat::after`]).
	pub fn service(&self) {
		let now = now();
		for win in self.all_windows() {
			win.service(now);
		}
		if let Some(repeat) = self.seat.repeat.get().filter(|r| r.due <= now) {
			self.seat.repeat.set(Some(repeat.after(now)));
			match self.window(repeat.window) {
				Some(win) => win.key(repeat.code, true, true),
				None => self.seat.repeat.set(None),
			}
		}
	}

	/// Milliseconds the loop may sleep (`-1`: until something arrives).
	pub fn timeout(&self) -> i32 {
		let now = now();
		let mut due = self.seat.repeat.get().map(|r| r.due);
		for win in self.windows.borrow().iter() {
			if let Some(at) = win.due() {
				due = Some(due.map_or(at, |d: f64| d.min(at)));
			}
		}
		due.map_or(-1, |at| ((at - now) * 1000.0).ceil().clamp(0.0, f64::from(i32::MAX)) as i32)
	}

	/// Sleeps until the server's connection `conn` is readable, a message
	/// arrives, the web engine has work or the next timer is due. The loop
	/// reads the connection if [`Polled::conn`], then hands the result to
	/// [`after_poll`](Self::after_poll).
	pub fn poll(&self, conn: BorrowedFd<'_>) -> Polled {
		let mut fds = self.fds.borrow_mut();
		fds.clear();
		fds.extend_from_slice(&[
			libc::pollfd { fd: conn.as_raw_fd(), events: libc::POLLIN, revents: 0 },
			libc::pollfd { fd: self.waker.fd().as_raw_fd(), events: libc::POLLIN, revents: 0 },
		]);
		#[cfg_attr(
			not(feature = "webview"),
			expect(unused_mut, reason = "only the web engine shortens the wait")
		)]
		let mut timeout = self.timeout();
		#[cfg(feature = "webview")]
		let glib = self.glib.get();
		#[cfg(feature = "webview")]
		if let Some(glib) = glib {
			let wait = glib.prepare(&mut fds);
			if wait >= 0 && (timeout < 0 || wait < timeout) {
				timeout = wait;
			}
		}
		// SAFETY: `fds` holds `fds.len()` initialized entries.
		let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
		Polled {
			conn: ready > 0 && fds[0].revents != 0,
			messages: ready > 0 && fds[1].revents != 0,
			#[cfg(feature = "webview")]
			glib,
		}
	}

	/// Delivers the messages a [`poll`](Self::poll) found, then runs the web
	/// engine's main context.
	pub fn after_poll(&self, polled: Polled) {
		if polled.messages {
			self.deliver();
		}
		#[cfg(feature = "webview")]
		if let Some(glib) = polled.glib {
			let fds = self.fds.take();
			glib.dispatch(&fds[2..]);
			self.fds.replace(fds);
		}
	}

	/// Closes every window once the loop ended.
	pub fn close_all(&self) {
		tracing::info!(quitting = self.quitting.get(), "event loop ended");
		for win in self.all_windows() {
			win.destroy();
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const fn repeat(due: f64) -> Repeat {
		Repeat { code: 30, window: 1, due, interval: 0.025 }
	}

	#[test]
	fn repeat_keeps_its_cadence_when_the_loop_is_on_time() {
		let next = repeat(1.0).after(1.004);
		assert!((next.due - 1.025).abs() < 1e-9, "no drift from a late wake: {}", next.due);
	}

	#[test]
	fn repeats_missed_during_a_stall_are_dropped() {
		// Half a second busy (as a slow Settings search was): one repeat
		// fires, and the next is an interval away instead of already due.
		let next = repeat(1.0).after(1.5);
		assert!(next.due > 1.5, "the next repeat would fire at once: {}", next.due);
		assert!((next.due - 1.525).abs() < 1e-9);
	}
}
