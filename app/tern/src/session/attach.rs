//! The session attached to its hosts' daemons ([`crate::daemon`]): adopting
//! the structure and screens each kept, publishing changes to each, and
//! applying what they send later (scrollback, other windows' changes, a
//! link going down and coming back, a lost connection).
//!
//! The structure travels as JSON ([`Structure`]), one per host and window
//! key ([`Session::set_window_key`]: each window of a process keeps
//! sessions of its own), in that
//! daemon's own ids ([`super::hosts`]): the host's sessions, tabs with their
//! split trees, panes with their directory and agent command, and the
//! session and tab this window showed there, so the next launch (or another
//! window, on this machine or another one attached to the same host)
//! reopens there. The local structure also names the remote session the
//! window showed, if any, so a relaunch shows it again once its host
//! reconnects. The local structure keeps the window's content size, which
//! the next launch opens at.
//!
//! A pane the daemon restored after it crashed comes marked `restored`: it
//! runs a login shell now, so the window drops the agent command the
//! structure still names. An agent pane the daemon relaunched (resuming its
//! omp session) comes unmarked and keeps its command. When this machine's
//! daemon goes away the window
//! redials it (starting it again once: it restores its saved state) with a
//! backoff from [`REDIAL_FIRST`] to [`REDIAL_MOST`], and re-attaches to the
//! one that answers without a restart of the app. One that holds its socket
//! but leaves the window's hello unanswered (busy, or becoming another build
//! in place) is waited for the same way, up to [`AWAIT`], this machine's
//! panes waiting with it; only then does the window run them itself.
//!
//! Presence: the window subscribes to each host's client events and keeps
//! who else is attached there ([`Session::peers`]); tabs another client
//! changed are counted ([`Session::peer_changes`]) for the tab bar to flash.

use std::{
	collections::{HashMap, HashSet, VecDeque},
	panic::AssertUnwindSafe,
};
#[cfg(native)]
use std::{sync::Arc, thread, time::Duration};

use bytes::Bytes;
use flume::Receiver;
#[cfg(native)]
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use stencil_kit::{
	ToastLevel,
	browser::{Page, Tabs},
};
use stencil_math::DSize;
use stencil_platform::WindowAnchor;
#[cfg(native)]
use stencil_thread::Wake;
use stencil_webview::WebProfile;
use web_time::Instant;

use super::{
	DEFAULT_SPACE, HibernatedMeta, Node, Pane, Park, PathBuf, Session, Space, Tab, TabColor, Toast,
	hosts::{self, HostId, LOCAL, Show, Shown, host_of, native, tagged},
	layout_sync, profile,
};
// A browser tab redials the address it came from (it cannot start a daemon).
#[cfg(wasm)]
use crate::daemon::websocket::redial;
#[cfg(native)]
use crate::daemon::{
	client::{Attach, ConnectError, Programs, Restart, RestartError},
	wire,
};
use crate::{
	daemon::{
		client::{Client, EventFeed, Update, Welcome},
		wire::{ClientInfo, Event, Events, Inspect},
	},
	limits::Limits,
};

/// The smallest content size (points) the structure keeps for the window to
/// open at, and the window's own minimum (`view::window::options`). A
/// minimized window measures 0×0, and Windows applies a size set in code
/// whatever the minimum says, so a size below it that reached the saved
/// structure would open a window with nothing to see on every launch after,
/// as long as the daemon keeps the structure.
pub const MIN_WINDOW: (u32, u32) = (720, 440);

/// The first wait before redialling this machine's lost daemon.
#[cfg(native)]
const REDIAL_FIRST: Duration = Duration::from_millis(250);
/// The longest wait between two redials.
#[cfg(native)]
const REDIAL_MOST: Duration = Duration::from_secs(2);
/// How long a window waits for this machine's daemon that holds its socket
/// but leaves the hello unanswered ([`Session::wait_for_daemon`]) before it
/// runs its programs itself: one becoming another build in place on a
/// machine busy building has taken two minutes.
#[cfg(native)]
const AWAIT: Duration = Duration::from_secs(180);

/// Screens of panes out of sight a poll restores at most
/// ([`Session::restore_screens`]): a large one takes milliseconds, and the
/// window keeps drawing meanwhile. Those on screen come at once.
const RESTORES: usize = 2;
/// How long a poll goes on restoring screens of panes out of sight once it
/// restored one.
const RESTORE_BUDGET: std::time::Duration = std::time::Duration::from_millis(4);

/// At most this many windows (including the first) open without a user action.
const MAX_STARTUP_WINDOWS: usize = 8;

/// Only the launch window plans a restore, once, after the daemon assigns its
/// key.
#[derive(Default)]
enum StartupWindows {
	#[default]
	Inactive,
	/// Keys passed by the predecessor, to combine with the first welcome.
	#[cfg_attr(wasm, expect(dead_code, reason = "only a native launch has a predecessor"))]
	Awaiting(Vec<String>),
	Ready(Vec<String>),
	/// The rest stay in the daemon for explicit reopening.
	Deferred,
}

impl StartupWindows {
	/// Merges both sources, ignoring the window already open. Returns true
	/// when the launch is too large and only that window should open.
	fn welcome(&mut self, own: &str, kept: Vec<String>) -> bool {
		let Self::Awaiting(previous) = self else {
			return false;
		};
		let mut next = Vec::new();
		for key in std::mem::take(previous).into_iter().chain(kept) {
			if key == own || next.contains(&key) {
				continue;
			}
			if next.len() == MAX_STARTUP_WINDOWS - 1 {
				*self = Self::Deferred;
				return true;
			}
			next.push(key);
		}
		*self = Self::Ready(next);
		false
	}

	fn take(&mut self) -> Vec<String> {
		match self {
			Self::Ready(keys) => std::mem::take(keys),
			_ => Vec::new(),
		}
	}

	/// An unattended daemon restart must not end programs in unseen windows.
	#[cfg(native)]
	const fn has_others(&self) -> bool {
		match self {
			Self::Awaiting(keys) | Self::Ready(keys) => !keys.is_empty(),
			Self::Deferred => true,
			Self::Inactive => false,
		}
	}
}

/// The window's size and place: as it is, as it opened, and its floor.
#[derive(Default)]
struct WindowGeometry {
	/// The window's content size in points, as the structure keeps it.
	size:        Option<(u32, u32)>,
	/// The window's anchor, as the structure keeps it.
	at:          Option<WindowAnchor>,
	/// Whether the window is maximized (zoomed), as the structure keeps
	/// it.
	zoomed:      bool,
	/// Whether the window is in full screen, as the structure keeps it.
	full:        bool,
	/// The size the saved structure opens the window at, until the view
	/// applies it.
	open_size:   Option<(u32, u32)>,
	/// Where the saved structure opens the window (its frame's top-left
	/// corner), until the view applies it.
	open_at:     Option<WindowAnchor>,
	/// Whether the saved structure opens the window maximized, until the
	/// view applies it.
	open_zoomed: bool,
	/// Whether the saved structure opens the window in full screen, until
	/// the view applies it.
	open_full:   bool,
	/// The smallest size the structure keeps and reopens the window at
	/// ([`Session::set_min_window`]); `None`: [`MIN_WINDOW`].
	min_size:    Option<(u32, u32)>,
}

impl WindowGeometry {
	/// Whether `size` (points) can be the window's content size: at least
	/// its smallest ([`Self::min_size`], else [`MIN_WINDOW`]) either way.
	const fn fits(&self, (width, height): (u32, u32)) -> bool {
		let (least_w, least_h) = match self.min_size {
			Some(min) => min,
			None => MIN_WINDOW,
		};
		width >= least_w && height >= least_h
	}

	/// The saved structure opens the window at content size `size`, its
	/// frame's top-left corner at `at`, maximized when `zoomed` and in full
	/// screen when `full`, once the view applies it ([`Self::take_open`]).
	const fn opens_at(
		&mut self,
		size: Option<(u32, u32)>,
		at: Option<WindowAnchor>,
		zoomed: bool,
		full: bool,
	) {
		self.open_size = size;
		self.open_at = at;
		self.open_zoomed = zoomed;
		self.open_full = full;
	}

	/// Whether the view has yet to apply where the saved structure opens
	/// the window.
	const fn opening(&self) -> bool {
		self.open_size.is_some() || self.open_at.is_some() || self.open_zoomed || self.open_full
	}

	/// Remembers the window at content size `size`, its frame's top-left
	/// corner at `at` (`None`: compositor-managed) and maximized as `zoomed`
	/// (`None`: size update only); true when that changed what the structure
	/// keeps. A size below the smallest, or one before the view applied the
	/// opening geometry, is not kept.
	fn remember(
		&mut self,
		size: (u32, u32),
		at: Option<WindowAnchor>,
		zoomed: Option<bool>,
	) -> bool {
		if !self.fits(size) || self.opening() {
			return false;
		}
		let at = if zoomed.is_some() { at } else { at.or(self.at) };
		let zoomed = zoomed.unwrap_or(self.zoomed);
		if self.size == Some(size) && self.at == at && self.zoomed == zoomed {
			return false;
		}
		self.size = Some(size);
		self.at = at;
		self.zoomed = zoomed;
		true
	}

	/// Where the saved structure opens the window, once, as
	/// [`Session::take_open_place`] says; what it applies is remembered.
	fn take_open(&mut self) -> Place {
		let size = self.open_size.take().filter(|&size| self.fits(size));
		let at = self.open_at.take();
		let zoomed = std::mem::take(&mut self.open_zoomed);
		let full = std::mem::take(&mut self.open_full);
		if size.is_some() {
			self.size = size;
		}
		if at.is_some() {
			self.at = at;
		}
		if zoomed {
			self.zoomed = true;
		}
		if full {
			self.full = true;
		}
		Place { size: size.map(|(w, h)| DSize::new(f64::from(w), f64::from(h))), at, zoomed, full }
	}

	/// The content size the structure keeps: the opening one until the
	/// view applies it, else the window's.
	const fn kept_size(&self) -> Option<(u32, u32)> {
		match self.open_size {
			Some(size) => Some(size),
			None => self.size,
		}
	}

	/// The frame's top-left corner the structure keeps: the opening one
	/// until the view applies it, else the window's.
	const fn kept_at(&self) -> Option<WindowAnchor> {
		match self.open_at {
			Some(at) => Some(at),
			None => self.at,
		}
	}

	/// Whether the structure keeps the window maximized: it opens or is so.
	const fn kept_zoomed(&self) -> bool {
		self.open_zoomed || self.zoomed
	}

	/// Whether the structure keeps the window in full screen: it opens or is
	/// so.
	const fn kept_full(&self) -> bool {
		self.open_full || self.full
	}
}

/// The window's side of its daemons beyond the structure: redialling this
/// machine's, the window's size and place, who else is attached.
#[derive(Default)]
pub(super) struct Attached {
	/// A worker redialling this machine's daemon, which went away or has
	/// not answered yet ([`Redial::awaited`]).
	redial:                  Option<Redial>,
	/// Initial attach or replacement of a daemon too old to talk to.
	#[cfg(native)]
	connecting:              Option<Dial>,
	/// Owns the successor's hello, even when the old link goes away first.
	#[cfg(native)]
	restart:                 Option<Dial<Restart, RestartError>>,
	/// A handover failed; the view may ask permission to stop the programs.
	#[cfg(native)]
	kept:                    Option<String>,
	/// The window's size and place ([`WindowGeometry`]).
	geometry:                WindowGeometry,
	/// Who else is attached to each host.
	presence:                HashMap<HostId, Presence>,
	/// How often another client changed each tab (tagged id).
	changed:                 HashMap<u64, u32>,
	/// The keys of the other windows this machine's daemon keeps sessions
	/// for that no window shows, for the view to open (the first window,
	/// as it attaches at launch).
	reopen:                  StartupWindows,
	/// Panes (tagged ids) whose whole screens a phone's view uses, in the
	/// current tab or not ([`Session::keep_whole`]); `None` off a phone.
	kept_whole:              Option<Vec<u64>>,
	/// Scrollback pages that came, by pane (tagged id), oldest first: a poll
	/// puts one on its pane's screen once that has a terminal
	/// ([`Session::restore_history`]).
	histories:               VecDeque<(u64, u64, Bytes)>,
	/// Panes (tagged ids) whose screen came again after a reconnect: their
	/// terminal is replaced as [`Session::restore_screens`] gets to them.
	resyncs:                 HashSet<u64>,
	/// Program panes (tagged ids) [`Session::start_waiting`] left to their
	/// daemon, which runs them or is being redialled, until their screen
	/// comes: one the daemon says it runs no more starts as `start_waiting`
	/// would have started it ([`Session::start_gone`]).
	pub(super) deferred:     HashSet<u64>,
	/// Screens or scrollback wait for a later poll
	/// ([`Session::backlogged`]).
	pub(super) restoring:    bool,
	/// The window closed for good ([`Session::close_window`]), or left this
	/// machine's daemon quitting with the app ([`Session::leave_daemon`]):
	/// it publishes nothing more.
	closed:                  bool,
	/// The window takes its key as it is at launch ([`Attach::Restore`]):
	/// a restart's replacement showing its predecessor's window
	/// ([`Session::restore_windows`]), not a launch opening afresh.
	#[cfg(native)]
	restore:                 bool,
	/// The address of the remote host whose session the window last showed,
	/// as remembered for the next launch
	/// ([`crate::daemon::remote::set_last_shown`]): a
	/// phone keeps no local structure naming it.
	#[cfg(not(hosts))]
	pub(super) last_shown:   String,
	/// This machine's daemon kept no session for the window, which showed a
	/// remote host's last: this machine's default session waits for that
	/// host to come back ([`Session::wait_for_remote`]).
	#[cfg(native)]
	pub(super) remote_first: Option<RemoteFirst>,
}

/// The remote session a window waits for before this machine gets a
/// default session ([`Session::wait_for_remote`]).
#[cfg(native)]
pub(super) struct RemoteFirst {
	/// The address of the host whose session the window showed last.
	pub(super) address: String,
	/// This machine's panes the launch made (its temporary tab): they
	/// neither start nor are published while the window waits, and go once
	/// that host's session shows.
	pub(super) launch:  Vec<u64>,
}

/// The screens of panes out of sight one poll restored
/// ([`Session::restore_screens`]).
#[derive(Default)]
struct Restored {
	/// How many.
	count: usize,
	/// When the poll first looked to restore one.
	since: Option<Instant>,
}

impl Restored {
	/// Whether the poll may restore one more: the first always, then up to
	/// [`RESTORES`] within [`RESTORE_BUDGET`].
	fn room(&mut self) -> bool {
		let since = *self.since.get_or_insert_with(Instant::now);
		self.count == 0 || (self.count < RESTORES && since.elapsed() < RESTORE_BUDGET)
	}

	/// The poll restored one.
	const fn one(&mut self) {
		self.count += 1;
	}
}

/// A worker redialling this machine's daemon, which went away or has not
/// answered yet ([`Redial::awaited`]), and the window's side of it.
pub(super) struct Redial {
	/// The connection it reached and the welcome, once it did.
	rx:      Receiver<(Client, Welcome)>,
	/// Set as the window closes for good meanwhile
	/// ([`Session::close_window`]): the worker then closes it at the daemon
	/// it reaches instead of handing the connection over. The worker holds
	/// it while it hands one over, so a connection it reached is either on
	/// `rx` before the window looks or closed by the worker.
	#[cfg(native)]
	closed:  Arc<Mutex<bool>>,
	/// The window waits for this daemon to open its sessions: it held its
	/// socket but left the hello unanswered ([`Session::wait_for_daemon`]).
	/// Else it went away after the window attached.
	#[cfg(native)]
	awaited: bool,
}

#[cfg(native)]
impl Redial {
	/// The window closed for good: the daemon this reaches, or reached
	/// already, ends its sessions.
	fn close(self) {
		*self.closed.lock() = true;
		if let Ok((client, _)) = self.rx.try_recv() {
			client.close_window();
			client.detach();
		}
	}
}

/// One local handshake, including any launch or restart leading up to it.
/// The worker and window only hold the lock to exchange ownership. In
/// particular, closing a window never waits for the handshake.
#[cfg(native)]
pub struct Dial<T = (), E = ConnectError> {
	state:   Arc<Mutex<Delivery<DialResult<T, E>>>>,
	/// Ends the window's sessions at whichever daemon answers next, should
	/// the dial fail after the window closed for good ([`Dial::leave`]).
	closing: Option<Closing>,
}

#[cfg(native)]
type DialResult<T, E> = Result<(Client, Welcome, T), E>;

#[cfg(native)]
type Closing = Box<dyn FnOnce() + Send>;

#[cfg(native)]
enum Delivery<R> {
	Waiting,
	Ready(R),
	/// The window left before delivery. Only a *permanent* close of a
	/// window whose sessions were already visible forgets those sessions:
	/// the daemon that answered, else `closing`'s.
	Left {
		close:   bool,
		closing: Option<Closing>,
	},
}

#[cfg(native)]
impl<T: Send + 'static, E: Send + 'static> Dial<T, E> {
	fn start(
		wake: Wake,
		dial: impl FnOnce() -> DialResult<T, E> + Send + 'static,
	) -> std::io::Result<Self> {
		let state = Arc::new(Mutex::new(Delivery::Waiting));
		let window = Arc::clone(&state);
		stencil_thread::Builder::new("tern-daemon-attach", stencil_thread::Qos::User).spawn(
			move || {
				let result = dial();
				let mut slot = window.lock();
				if let Delivery::Left { close, closing } = &mut *slot {
					let (close, closing) = (*close, closing.take());
					drop(slot);
					discard(result, close, closing);
				} else {
					*slot = Delivery::Ready(result);
					drop(slot);
					wake.wake();
				}
			},
		)?;
		Ok(Self { state, closing: None })
	}

	pub(crate) fn take(&self) -> Option<DialResult<T, E>> {
		let mut slot = self.state.lock();
		match std::mem::replace(&mut *slot, Delivery::Waiting) {
			Delivery::Ready(result) => Some(result),
			_ => None,
		}
	}
}

#[cfg(native)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialMode {
	/// Launch a missing daemon.
	Launch,
	/// Also replace an incompatible one with the user's consent.
	Replace,
	/// A secondary window only joins a running daemon.
	Join,
}

#[cfg(native)]
impl Dial {
	pub(crate) fn connect(
		wake: Wake,
		window: String,
		attach: Attach,
		mode: DialMode,
	) -> Result<Self, ConnectError> {
		Self::start(wake, move || {
			let _span = tracing::debug_span!("daemon_handshake", ?mode).entered();
			let (client, welcome) = match Client::connect_running(&window, attach) {
				Err(ConnectError::Stale(stale)) if mode == DialMode::Replace => {
					Client::replace_local(&stale, &window, attach).map_err(ConnectError::Failed)
				},
				Err(ConnectError::Failed(_)) if mode != DialMode::Join => Client::launch()
					.map_err(ConnectError::Failed)
					.and_then(|()| Client::connect_launched(&window, attach)),
				result => result,
			}?;
			Ok((client, welcome, ()))
		})
		.map_err(|error| ConnectError::Failed(error.to_string()))
	}
}

#[cfg(native)]
impl<T, E> Dial<T, E> {
	fn leave(&mut self, close: bool) {
		let closing = self.closing.take().filter(|_| close);
		let mut slot = self.state.lock();
		match std::mem::replace(&mut *slot, Delivery::Left { close, closing: None }) {
			Delivery::Waiting => *slot = Delivery::Left { close, closing },
			Delivery::Ready(result) => {
				drop(slot);
				discard(result, close, closing);
			},
			left @ Delivery::Left { .. } => *slot = left,
		}
	}
}

#[cfg(native)]
impl<T, E> Drop for Dial<T, E> {
	fn drop(&mut self) {
		self.leave(false);
	}
}

/// The socket reader owns a clone, so dropping the client alone would
/// leave the abandoned window listed at the daemon. A failed restart may
/// leave the window's sessions with a daemon no link reaches now: once
/// one answers, `closing` ends them there.
#[cfg(native)]
fn discard<T, E>(result: Result<(Client, Welcome, T), E>, close: bool, closing: Option<Closing>) {
	match result {
		Ok((client, ..)) => {
			if close {
				client.close_window();
			}
			client.detach();
		},
		Err(_) => {
			if let Some(closing) = closing {
				closing();
			}
		},
	}
}

/// Who else is attached to one host's daemon.
#[derive(Default)]
struct Presence {
	/// Its client events (`None`: staged peers only).
	feed:          Option<EventFeed>,
	/// What the daemon held when this window came (the clients attached,
	/// where its panes are), from a worker.
	listed:        Option<Receiver<Inspect>>,
	/// The daemon asked again after its link came back, for where its
	/// panes are (moves it announced meanwhile were lost).
	relisted:      Option<Receiver<Inspect>>,
	/// Connections the feed announced (came or left) before the list.
	seen:          Vec<u64>,
	/// Panes the feed told moved ([`Event::CwdChanged`]) after the latest
	/// inspection on its way was asked: the feed knows better than its
	/// answer.
	moved:         Vec<u64>,
	/// Native pane ids whose pin or eligibility changed after Inspect was sent.
	sleep_changed: HashSet<u64>,
	/// The daemon was asked again ([`Session::relist`]) since `listed`
	/// was: that first answer's directories are older than the second's.
	stale:         bool,
	/// The others attached, in the order they came.
	peers:         Vec<ClientInfo>,
	/// The connection that last changed the structure.
	editor:        Option<u64>,
	/// This window's connection there (its welcome's `conn`).
	me:            u64,
}

/// What a daemon keeps for the next window, in its own ids (scripts edit
/// it too: [`crate::daemon::script`]). What it lacks reads as empty: the
/// first window's welcome may carry only `windows` (it was closed for good
/// while others stayed open).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Structure {
	/// Sessions in switcher order.
	pub(crate) spaces:        Vec<SavedSpace>,
	/// The session shown.
	pub(crate) space:         u64,
	/// Tabs of every session, in tab order.
	pub(crate) tabs:          Vec<SavedTab>,
	/// The tab shown (id).
	pub(crate) active:        Option<u64>,
	/// Every pane.
	pub(crate) panes:         Vec<SavedPane>,
	/// The tab each session showed last (session id, tab id).
	pub(crate) recent:        Vec<(u64, u64)>,
	/// Blocks opened over a pane, each with the pane it parked until it
	/// closes (block, pane: [`Session::open_over`]): whoever closes the
	/// block (a window, `tern close`) puts that pane back in its slot.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub(crate) covers:        Vec<(u64, u64)>,
	/// The remote session the window showed (local structure only).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	shown:                    Option<Shown>,
	/// A pane every window adopting this structure shows at once (`tern
	/// focus`); windows never publish it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) reveal:        Option<u64>,
	/// The window's content size in points (local structure only): the
	/// next launch opens at it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) window:        Option<(u32, u32)>,
	/// The window frame's top-left corner in screen points (local structure
	/// only): the next launch opens there while a display shows it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) window_at:     Option<(i32, i32)>,
	/// The Windows outer frame in virtual-screen pixels (local only).
	#[serde(skip_serializing_if = "Option::is_none")]
	window_frame_px:          Option<[i32; 4]>,
	/// The window was maximized (zoomed; local structure only): the next
	/// launch opens it at its normal bounds, then maximizes it.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub(crate) window_zoomed: bool,
	/// The window was in full screen (local structure only): the next launch
	/// opens it at its normal bounds, where it leaves full screen to, then
	/// enters full screen.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub(crate) window_full:   bool,
	/// Saved window chrome (local only); absent chrome uses settings defaults.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) chrome:        Option<crate::settings::WindowChrome>,
	/// The keys of the other windows whose sessions the daemon keeps but no
	/// window shows (the first window's welcome only; windows never
	/// publish it): the first window opens them.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	windows:                  Vec<String>,
}

/// A saved [`Space`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedSpace {
	/// Id.
	pub(crate) id:           u64,
	/// Name.
	pub(crate) name:         String,
	/// Its color label (`Space::color`; older structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) color:        Option<TabColor>,
	/// The first tab that inherits the name, absent for independent names.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) shared_tab:   Option<u64>,
	/// Its website data key ([`Space::key`]; older structures have none,
	/// and get one as a window adopts them).
	#[serde(default, skip_serializing_if = "String::is_empty")]
	pub(crate) key:          String,
	/// The session's raw Start folder expression ([`Space::start_folder`]).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) start_folder: Option<String>,
	/// Locked against closing ([`Space::locked`]).
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub(crate) locked:       bool,
	/// Native IDs in the lock snapshot. Absent for pre-snapshot locks.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) protected:    Option<Vec<u64>>,
	/// Folded in the vertical tab list ([`Space::folded`]).
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub(crate) folded:       bool,
	/// Its note (`note:<id>`; older structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) note:         Option<String>,
	/// Its parked panes ([`Space::park`]; older structures have none).
	#[serde(default, skip_serializing_if = "Park::is_empty")]
	pub(crate) park:         Park,
}

/// A saved [`Tab`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedTab {
	/// Id.
	pub(crate) id:               u64,
	/// Its session.
	pub(crate) space:            u64,
	/// The name the user gave it.
	pub(crate) name:             Option<String>,
	/// Its color label.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) color:            Option<TabColor>,
	/// Its resource ceilings ([`Tab::limits`]; older structures have none).
	#[serde(default, skip_serializing_if = "Limits::is_none")]
	pub(crate) limits:           Limits,
	/// The split tree.
	pub(crate) root:             Node,
	/// The focused pane.
	pub(crate) focus:            u64,
	/// Zoomed on the focused pane.
	pub(crate) zoomed:           bool,
	/// Its pictures in picture.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub(crate) pips:             Vec<crate::layout::Pip>,
	/// What lies on its Workplane's plane ([`Tab::sheets`]; older
	/// structures have none, and a window from before them finds those
	/// blocks in no tab and floats them).
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub(crate) sheets:           Vec<crate::layout::Sheet>,
	/// The tab's shell, restored hidden as a terminal Glimpse.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) terminal_glimpse: Option<u64>,

	/// The Files root pinned to it (a folder on its host).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) files:       Option<PathBuf>,
	/// This tab's Files width; older tabs use the window's width.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) files_width: Option<u16>,
}

/// A saved [`Pane`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedPane {
	/// Id.
	pub(crate) id:             u64,
	/// Working directory.
	pub(crate) cwd:            PathBuf,
	/// The pane's launch command.
	pub(crate) command:        Option<String>,
	/// Older windows treat every command as an agent.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub(crate) no_agent:       bool,
	/// A browser block's address (`None`: a terminal; older structures
	/// have no browser blocks).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) browser:        Option<String>,
	/// A browser block's website data store by name (`None`: the shared
	/// one, or a private one with [`SavedPane::private`]; older structures
	/// name none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) profile:        Option<String>,
	/// A browser block keeps its website data in memory only
	/// ([`WebProfile::Private`]; a field of its own so older versions still
	/// read the structure).
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub(crate) private:        bool,
	/// A browser block's page zoom over the font size's (`None`: 1; older
	/// structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) zoom:           Option<f32>,
	/// How many times a browser block was sent somewhere
	/// ([`Page::sent`]): a window follows another's block only once this
	/// grows (0 for older structures, whose windows are never followed).
	#[serde(default, skip_serializing_if = "is_zero")]
	pub(crate) sent:           u64,
	/// A browser block's tabs, once it has more than one (`browser`, `zoom`
	/// and `sent` stay the shown tab's, which older versions read; `None`:
	/// one tab, keyed 0, and older structures).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) tabs:           Option<SavedWebTabs>,
	/// A file block's file and view (`None`: not a file block; older
	/// structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) file:           Option<super::file::SavedFile>,
	/// A task-manager block's arrangement (`None`: not a task-manager block;
	/// older structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) procs:          Option<super::ProcsBlock>,
	/// A git block's repository (`None`: not a git block; older structures
	/// have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) git:            Option<super::GitBlock>,
	/// A SQLite block's database and arrangement (`None`: not a SQLite
	/// block; older structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) sqlite:         Option<super::SqliteBlock>,
	/// A notebook block's file and arrangement (`None`: not a notebook
	/// block; older structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) notebook:       Option<super::NotebookBlock>,
	/// A board block's file and view (`None`: not a board block; older
	/// structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) board:          Option<super::BoardBlock>,
	/// A canvas block's canvas and camera (`None`: not a canvas block;
	/// older structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) canvas:         Option<super::CanvasBlock>,
	/// A screen block's display and modes (`None`: not a screen block;
	/// older structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) screen:         Option<super::ScreenBlock>,
	/// A profile block's process, file and recording (`None`: not a
	/// profile block; older structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) profiler:       Option<super::ProfileBlock>,
	/// A disassembler block's binary and workspace state (`None`: not a
	/// disassembler block; older structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) disasm:         Option<super::DisasmBlock>,
	/// A Files (Explorer) block's directory and view state (`None`: not a
	/// Files block; older structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) explorer:       Option<super::ExplorerBlock>,
	/// A GitHub block's page and history (`None`: not a GitHub block;
	/// older structures have none, and a window from before them shows a
	/// shell there).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) github:         Option<super::GitHubBlock>,
	/// It is a Carly block (older structures have none).
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub(crate) carly:          bool,
	/// It is a chooser block (older structures have none; a window from
	/// before them shows a shell there).
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub(crate) chooser:        bool,
	/// Host-local session supplying the directory of a pending launch.
	#[serde(default, rename = "chooser_session_folder", skip_serializing_if = "Option::is_none")]
	pub(crate) folder_of:      Option<u64>,
	/// A Workplane's view (`None`: not a Workplane; older structures have
	/// none, and a window from before them shows a shell there).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) workplane:      Option<super::WorkplaneBlock>,
	/// The daemon restored it after a crash: it runs a login shell, not
	/// `command` (only the daemon sets it; windows publish it unset).
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub(crate) restored:       bool,
	/// The note attached to it (`note:<id>`; older structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) note:           Option<String>,
	/// The plugin block it runs (`None`: not a plugin block; older
	/// structures have none).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) plugin:         Option<super::PluginPane>,
	/// Its program exiting with status 0 ends its session
	/// ([`super::Pane::end_on_success`]; older structures have none).
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub(crate) end_on_success: bool,
}

/// A browser block's tabs ([`Tabs`]) as saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedWebTabs {
	/// The key of the tab shown.
	pub(crate) shown: u64,
	/// Each tab, in order.
	pub(crate) list:  Vec<SavedWebTab>,
}

/// One tab of a browser block, as saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedWebTab {
	/// Its key ([`Tabs`]), the same in every window.
	pub(crate) key:  u64,
	/// Its address.
	pub(crate) url:  String,
	/// Its page zoom over the font size's (`None`: 1).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) zoom: Option<f32>,
	/// How many times it was sent somewhere ([`Page::sent`]).
	#[serde(default, skip_serializing_if = "is_zero")]
	pub(crate) sent: u64,
}

impl SavedWebTabs {
	/// What `tabs` keep: `None` for the one tab keyed 0 every block starts
	/// with, which the shown tab's fields say all of.
	fn of(tabs: &Tabs) -> Option<Self> {
		(tabs.len() > 1 || tabs.shown_key() != 0).then(|| Self {
			shown: tabs.shown_key(),
			list:  tabs
				.iter()
				.map(|(key, page)| SavedWebTab {
					key,
					url: page.url.clone(),
					zoom: Some(page.zoom).filter(|&zoom| zoom != 1.0),
					sent: page.sent,
				})
				.collect(),
		})
	}
}

/// Whether a count is zero (serde skips writing it).
#[cfg_attr(native, expect(clippy::trivially_copy_pass_by_ref, reason = "serde passes a reference"))]
const fn is_zero(n: &u64) -> bool {
	*n == 0
}

impl SavedPane {
	/// What pane `p` keeps, saved under id `id`.
	pub(crate) fn of(p: &Pane, id: u64) -> Self {
		Self {
			id,
			cwd: p.dir.path.clone(),
			command: p.agent.command.clone(),
			no_agent: p.agent.no_agent,
			browser: p.page().map(|w| w.url.clone()),
			profile: p.page().and_then(|w| match &w.profile {
				WebProfile::Named(name) => Some(name.clone()),
				WebProfile::Default | WebProfile::Private => None,
			}),
			private: p.page().is_some_and(|w| w.profile == WebProfile::Private),
			zoom: p.page().map(|w| w.zoom).filter(|&zoom| zoom != 1.0),
			sent: p.page().map_or_default(|w| w.sent),
			tabs: p.tabs().and_then(SavedWebTabs::of),
			file: p.file().map(super::file::FileBlock::saved),
			procs: p.procs().copied(),
			git: p.git().cloned(),
			sqlite: p.sqlite().cloned(),
			notebook: p.notebook().cloned(),
			board: p.board().cloned(),
			canvas: p.canvas().cloned(),
			screen: p.screen().cloned(),
			profiler: p.profile().cloned(),
			disasm: p.disasm().cloned(),
			explorer: p.explorer().cloned(),
			github: p.github().cloned(),
			carly: p.is_carly(),
			chooser: p.is_chooser(),
			folder_of: p.folder_of,
			workplane: p.workplane().copied(),
			restored: false,
			note: p.note.clone(),
			plugin: p.plugin.clone(),
			end_on_success: p.end_on_success,
		}
	}

	/// A new pane `id` of host `host` showing what was saved, its program
	/// (if it runs one) not started: a browser block on its address, a
	/// file block on its file, …, else a shell or agent block in its
	/// directory. Its note, plugin block and end on success come along.
	pub(crate) fn pane(&self, host: HostId, id: u64) -> Pane {
		let cwd = self.cwd.clone();
		let mut pane = if let Some(url) = &self.browser {
			Pane::browser(id, cwd, self.web_tabs(url))
		} else if let Some(file) = &self.file {
			Pane::file_block(id, super::file::FileBlock::restore(host, file))
		} else if let Some(procs) = self.procs {
			Pane::procs_block(id, cwd, procs)
		} else if let Some(git) = &self.git {
			Pane::git_block(id, git.clone())
		} else if let Some(sqlite) = &self.sqlite {
			Pane::sqlite_block(id, cwd, sqlite.clone())
		} else if let Some(notebook) = &self.notebook {
			Pane::notebook_block(id, cwd, notebook.clone())
		} else if let Some(board) = &self.board {
			Pane::board_block(id, cwd, board.clone())
		} else if let Some(screen) = &self.screen {
			Pane::screen_block(id, cwd, screen.clone())
		} else if let Some(profiler) = &self.profiler {
			Pane::profile_block(id, cwd, profiler.clone())
		} else if let Some(disasm) = &self.disasm {
			Pane::disasm_block(id, cwd, disasm.clone())
		} else if let Some(explorer) = &self.explorer {
			Pane::explorer_block(id, cwd, explorer.clone())
		} else if let Some(github) = &self.github {
			Pane::github_block(id, cwd, github.clone())
		} else if let Some(canvas) = &self.canvas {
			Pane::canvas_block(id, cwd, canvas.clone())
		} else if self.carly {
			Pane::carly_block(id, cwd)
		} else if self.chooser {
			Pane { body: super::Body::Chooser, ..Pane::new(id, cwd, None) }
		} else if let Some(workplane) = self.workplane {
			Pane::workplane_block(id, cwd, workplane)
		} else {
			Pane::new(id, cwd, self.command.clone())
		};
		pane.agent.no_agent = self.no_agent;
		pane.folder_of = self.folder_of;
		pane.note.clone_from(&self.note);
		pane.end_on_success = self.end_on_success;
		if self.plugin.is_some() {
			pane.plugin.clone_from(&self.plugin);
		}
		pane
	}

	/// Whether it is a block running a program in a terminal (a shell or
	/// an agent): what lies on a Workplane as a sheet, as
	/// [`Session::can_lie`] says of a window's pane.
	#[cfg(native)]
	pub(crate) const fn is_terminal(&self) -> bool {
		self.browser.is_none()
			&& self.file.is_none()
			&& self.procs.is_none()
			&& self.git.is_none()
			&& self.sqlite.is_none()
			&& self.notebook.is_none()
			&& self.board.is_none()
			&& self.canvas.is_none()
			&& self.screen.is_none()
			&& self.profiler.is_none()
			&& self.disasm.is_none()
			&& self.explorer.is_none()
			&& self.github.is_none()
			&& self.workplane.is_none()
			&& self.plugin.is_none()
			&& !self.carly
			&& !self.chooser
	}

	/// A browser block's tabs as saved, `url` the shown tab's address (its
	/// only tab's, for structures saving no tabs).
	fn web_tabs(&self, url: &str) -> Tabs {
		let profile = self.web_profile();
		let page = |url: &str, zoom: Option<f32>, sent: u64| Page {
			profile: profile.clone(),
			zoom: zoom.unwrap_or(1.0),
			sent,
			..Page::new(url.to_owned())
		};
		self
			.tabs
			.as_ref()
			.and_then(|tabs| {
				let list = tabs
					.list
					.iter()
					.map(|tab| (tab.key, page(&tab.url, tab.zoom, tab.sent)))
					.collect();
				Tabs::from_list(list, tabs.shown)
			})
			.unwrap_or_else(|| Tabs::new(page(url, self.zoom, self.sent)))
	}

	/// The website data store a browser block keeps its page in.
	pub(crate) fn web_profile(&self) -> WebProfile {
		match &self.profile {
			_ if self.private => WebProfile::Private,
			Some(name) => WebProfile::Named(name.clone()),
			None => WebProfile::Default,
		}
	}
}

/// How [`Session::adopt`] treats what the window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Adopt {
	/// A host attached and shows: take its recent tabs and show `Show`.
	Show(Show),
	/// A host attached in the background: take its recent tabs, keep the
	/// current session.
	Join,
	/// Another window changed the host's structure: keep the current
	/// session and tab when they still exist.
	Update,
}

impl Session {
	/// Start connecting in parallel with constructing the window. Its
	/// programs wait for the welcome, not its first frame.
	#[cfg(native)]
	pub fn attach_daemon(&mut self) {
		let intent = if self.attached.restore {
			hosts::RestoreIntent::Restore
		} else {
			hosts::RestoreIntent::Launch
		};
		self
			.daemon
			.restore
			.get_or_insert(hosts::Restore { intent, shown: None, only: None });
		self.connect_daemon(DialMode::Launch);
	}

	/// A secondary window opens only once its worker has joined the daemon.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	pub(crate) fn join_daemon(
		&mut self,
		client: Client,
		welcome: Welcome,
		intent: hosts::RestoreIntent,
	) {
		if intent != hosts::RestoreIntent::Fresh {
			self
				.daemon
				.restore
				.get_or_insert(hosts::Restore { intent, shown: None, only: None });
		}
		self.attach(client, welcome);
	}

	/// Whether this machine's side of the window has settled: past the first
	/// frame ([`Session::set_wake`]), with no move to Applications, stale
	/// daemon question or silent daemon pending, so the structure blocks
	/// open into stays.
	#[cfg(native)]
	pub const fn local_settled(&self) -> bool {
		self.wakes.ready && !self.opening_daemon()
	}

	/// Whether remote host `host` has yet to show this window what it
	/// holds: on its way with no daemon attached (connecting, resuming, or
	/// waiting for the user to verify its key), or attached with the first
	/// list of its panes (where they are, the omp sessions they run) still
	/// to come.
	#[cfg(native)]
	pub fn host_arriving(&self, host: HostId) -> bool {
		self.host(host).is_some_and(|h| {
			!h.link.attached()
				&& matches!(
					h.link.state,
					hosts::HostState::Connecting
						| hosts::HostState::Resuming
						| hosts::HostState::Verify(_)
				)
		}) || self
			.attached
			.presence
			.get(&host)
			.is_some_and(|p| p.listed.is_some())
	}

	/// The launch's temporary tabs might still be replaced by a welcome.
	#[cfg(native)]
	pub(crate) const fn opening_daemon(&self) -> bool {
		self.daemon.holds_panes() || self.awaiting_daemon()
	}

	/// Whether the window waits for this machine's daemon to open its
	/// sessions ([`Session::wait_for_daemon`]); this machine's panes wait
	/// with it.
	#[cfg(native)]
	pub(super) const fn awaiting_daemon(&self) -> bool {
		self.attached.connecting.is_some()
			|| matches!(self.attached.redial, Some(Redial { awaited: true, .. }))
	}

	/// Waits on a worker, up to [`AWAIT`], for this machine's daemon, which
	/// holds its socket but left this window's hello unanswered (busy, or
	/// becoming another build in place), rather than running this window's
	/// programs here: this machine's panes wait with it
	/// ([`Session::awaiting_daemon`]) and its sessions open once it answers
	/// ([`Session::poll_awaited`]).
	#[cfg(native)]
	fn wait_for_daemon(&mut self) {
		tracing::info!(within = ?AWAIT, "session daemon silent; waiting for it");
		let (window, attach) = (self.window_key.clone(), self.boot_attach());
		self.attached.redial = Some(Redial {
			awaited: true,
			..redial_with(
				self.wakes.wake.clone(),
				move || Client::connect_running(&window, attach),
				|| relaunch(crate::daemon::held(), Client::launch),
				Some(Instant::now() + AWAIT),
			)
		});
		self.out.toasts.push(Toast {
			level: ToastLevel::Info,
			text:  stencil_i18n::tr!("cli.session_attach.waiting_for_the_session_daemon").into_owned(),
			sub:   stencil_i18n::tr!("cli.session_attach.it_is_busy_this_window_s_sessions")
				.into_owned(),
			pane:  None,
		});
	}

	/// Whether this machine's files belong to the window's in-process hub:
	/// [`Session::local_settled`] without a daemon attached or being
	/// redialled. Until then this machine's file blocks wait for a hub, so
	/// a daemon attaching after the first frame (one boot started, a stale
	/// one replaced, a lost one redialled) serves its own notes and unsaved
	/// buffers instead of an empty in-process hub. A window closed for good
	/// ([`Session::close_window`]), its daemon link gone with it, takes none.
	#[cfg(native)]
	pub fn files_in_process(&self) -> bool {
		!self.attached.closed
			&& self.local_settled()
			&& !self.restarting_daemon()
			&& self.attached.redial.is_none()
			&& self.host(LOCAL).is_none_or(|h| !h.link.attached())
	}

	/// Holds back the local daemon and its session restore until the user
	/// leaves recovery mode or answers the offer to move Tern to Applications.
	/// This machine's panes wait meanwhile.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	pub const fn defer_daemon(&mut self) {
		self.daemon.deferred = true;
	}

	/// Attaches to this machine's daemon after [`Session::defer_daemon`].
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	pub fn resume_daemon(&mut self) {
		if std::mem::take(&mut self.daemon.deferred) {
			self.attach_daemon();
		}
	}

	/// Ask again before replacing: another window may already have done it.
	#[cfg(native)]
	pub fn replace_daemon(&mut self) {
		if self.daemon.stale.take().is_some() {
			self.connect_daemon(DialMode::Replace);
		}
	}

	#[cfg(native)]
	fn connect_daemon(&mut self, mode: DialMode) {
		let wake = if self.wakes.ready {
			self.waker()
		} else {
			Wake::Later(self.daemon.starting.get_or_insert_default().clone())
		};
		match Dial::connect(wake, self.window_key.clone(), self.boot_attach(), mode) {
			Ok(worker) => self.attached.connecting = Some(worker),
			Err(error) => {
				self.no_daemon(&error.to_string());
				self.settle_daemon();
			},
		}
	}

	/// Takes a ready welcome without waiting, so the view can restore the
	/// window's place before showing it. Programs still wait for
	/// [`Session::set_wake`].
	#[cfg(native)]
	pub(crate) fn poll_attach(&mut self) -> bool {
		let Some(result) = self.attached.connecting.as_ref().and_then(Dial::take) else {
			return false;
		};
		self.attached.connecting = None;
		match result {
			Ok((client, welcome, ())) => self.attach(client, welcome),
			Err(ConnectError::Stale(stale)) if stale.pid.is_some() => self.daemon.stale = Some(stale),
			Err(ConnectError::Silent) => self.wait_for_daemon(),
			Err(error) => self.no_daemon(&error.to_string()),
		}
		self.settle_daemon();
		stencil_window::perf::launch_mark("daemon");
		self.touch();
		true
	}

	/// The saved structure names the remote host to show. Don't restore
	/// hosts or start programs against the temporary launch structure.
	#[cfg(native)]
	pub(super) fn settle_daemon(&mut self) {
		if !self.local_settled() {
			return;
		}
		if let Some(restore) = self.daemon.restore.take()
			&& self.settings.reconnect_hosts
		{
			self.restore_hosts(restore);
		}
		self.start_waiting();
		self.settle_remote_first();
	}

	/// Whether this machine's attached daemon speaks an older protocol
	/// level than this window, or is another packaged build than this
	/// packaged window's: it serves the window, but runs that build's code
	/// until [`Session::restart_daemon`]. A newer daemon is never offered a
	/// restart: it would downgrade.
	#[cfg(native)]
	pub fn daemon_outdated(&self) -> bool {
		self.daemon.older() && self.daemon_restartable()
	}

	/// Whether [`Session::restart_daemon`] may run: this window is attached
	/// to this machine's daemon and it speaks no newer protocol level than
	/// this window (restarting a newer one would downgrade it). Development
	/// builds carry no commit, so [`Session::daemon_outdated`] cannot tell
	/// two of them apart; the palette's Restart session daemon stays
	/// available for them.
	#[cfg(native)]
	pub fn daemon_restartable(&self) -> bool {
		self.daemon.not_newer() && self.attached() && !self.restarting_daemon()
	}

	/// Whether this machine's attached daemon process holds another code
	/// identity than this window, as it did when it attached
	/// ([`Client::runs_other_identity`]: one an update replaced since it
	/// started, even after it became this build in place), so macOS privacy
	/// refuses its programs Documents and other folders until a restart
	/// starts them again in a new process ([`Session::restart_daemon`] with
	/// [`Programs::End`]). False when it may not be restarted
	/// ([`Session::daemon_restartable`]).
	#[cfg(target_os = "macos")]
	pub fn daemon_other_identity(&self) -> bool {
		self.daemon.stale_identity && self.daemon_restartable()
	}

	/// A worker checks launchd and, only if needed, asks about every
	/// program. The answer belongs to this incarnation of the link only.
	#[cfg(native)]
	pub(crate) fn restart_probe(
		&self,
	) -> impl FnOnce(bool, bool) -> (bool, bool) + Send + 'static + use<> {
		let client = self.host(LOCAL).and_then(|h| h.link.client().cloned());
		let inspect = !self.attached.reopen.has_others() && self.daemon.lists_procs();
		let in_place = self.daemon.upgrades_in_place();
		#[cfg(target_os = "macos")]
		let hands_on = self.daemon.hands_on();
		move |check_idle, force_end| {
			let Some(client) = client else {
				return (false, false);
			};
			#[cfg(target_os = "macos")]
			let in_place = hands_on || (in_place && !client.moves_to_agent());
			let keeps = !force_end && in_place;
			(keeps, !keeps && check_idle && inspect && Self::loses_nothing(&client))
		}
	}

	#[cfg(native)]
	fn loses_nothing(client: &Client) -> bool {
		let Ok(inspect) = client.inspect() else {
			return false;
		};
		let conn = client.conn_id();
		let alone = inspect
			.clients
			.iter()
			.all(|c| c.conn == conn || c.kind == wire::ClientKind::Cli);
		alone
			&& inspect.panes.iter().all(|pane| {
				pane.exited.is_some() || rests(pane, client.process(pane.pane).ok().as_ref())
			})
	}

	/// Restarts this machine's attached daemon as this build's
	/// ([`Client::restart_local`]) and takes its panes' screens afresh, doing
	/// to its programs only what `programs` allows: one that can become this
	/// build keeping them (in a new process, or in place), unless they must
	/// end ([`Programs::End`]), keeps every program running; else, where they
	/// may end, they do: agent panes resume their omp sessions, agents and
	/// editors start again and the rest come back as shells under their
	/// scrollback. Other windows reconnect by themselves. Toasts say how it
	/// went.
	///
	/// The old link stays usable until it actually goes away. Only this
	/// worker may take our key on the new daemon; other windows redial.
	#[cfg(native)]
	pub fn restart_daemon(&mut self, programs: Programs) {
		let Some(client) = self.host(LOCAL).and_then(|h| h.link.client().cloned()) else {
			return;
		};
		let (window, version) = (self.window_key.clone(), self.daemon.version);
		let key = window.clone();
		self.restart_with(
			move || {
				let _span = tracing::debug_span!("daemon_restart", ?programs).entered();
				client.restart_local(&window, version, programs)
			},
			move || redial(Wake::Noop, key),
		);
	}

	/// `closing` redials for a window closed for good meanwhile, should the
	/// restart fail: the lost link's redial is the restart's to start.
	#[cfg(native)]
	fn restart_with(
		&mut self,
		restart: impl FnOnce() -> Result<(Client, Welcome, Restart), RestartError> + Send + 'static,
		closing: impl FnOnce() -> Redial + Send + 'static,
	) {
		if !self.daemon_restartable() {
			return;
		}
		match Dial::start(self.waker(), restart) {
			Ok(mut worker) => {
				worker.closing = Some(Box::new(move || closing().close()));
				self.attached.restart = Some(worker);
			},
			Err(error) => self.finish_restart(Err(RestartError::Failed(error.to_string()))),
		}
		self.touch();
	}

	#[cfg(native)]
	pub(crate) const fn restarting_daemon(&self) -> bool {
		self.attached.restart.is_some()
	}

	#[cfg(native)]
	pub(crate) const fn take_kept(&mut self) -> Option<String> {
		self.attached.kept.take()
	}

	#[cfg(native)]
	fn poll_restart(&mut self) -> bool {
		let Some(result) = self.attached.restart.as_ref().and_then(Dial::take) else {
			return false;
		};
		self.attached.restart = None;
		self.finish_restart(result);
		self.touch();
		true
	}

	#[cfg(native)]
	fn finish_restart(&mut self, result: Result<(Client, Welcome, Restart), RestartError>) {
		match result {
			Ok((client, welcome, restart)) => {
				// What the window did since its daemon last kept its
				// structure (a tab opened once the old link went) goes over
				// the successor's.
				let edits = self.edits(LOCAL);
				self.drop_terminals(LOCAL, "The session daemon restarted");
				self.join_host(LOCAL, client, welcome, true, edits);
				let sub = match restart {
					Restart::HandedOver => "every program kept running",
					Restart::Restored => {
						"agents and editors started again · other panes restarted as shells"
					},
				};
				self.out.toasts.push(Toast {
					level: ToastLevel::Success,
					text:  stencil_i18n::tr!("cli.session_attach.restarted_the_session_daemon")
						.into_owned(),
					sub:   String::from(sub),
					pane:  None,
				});
			},
			Err(RestartError::Kept(why)) => {
				tracing::warn!(why = %why, "session daemon kept running its build");
				self.out.toasts.push(Toast {
					level: ToastLevel::Error,
					text:  stencil_i18n::tr!("cli.session_attach.the_session_daemon_couldn_t_switch_to")
						.into_owned(),
					sub:   stencil_i18n::tr!(
						"cli.session_attach.every_program_kept_running",
						why = stencil_i18n::Arg::display(&why),
					),
					pane:  None,
				});
				if self.attached() {
					self.attached.kept = Some(why);
				}
			},
			Err(RestartError::Failed(error)) => {
				tracing::warn!(error = %error, "cannot restart session daemon");
				self.out.toasts.push(Toast {
					level: ToastLevel::Error,
					text:  stencil_i18n::tr!("cli.session_attach.couldn_t_restart_the_session_daemon")
						.into_owned(),
					sub:   error,
					pane:  None,
				});
			},
		}
		// If Lost came first we suppressed ordinary recovery. If it's
		// still queued, lose_host will start recovery when it arrives.
		if !self.attached() && !self.daemon_stopped() {
			self.attached.redial = Some(redial(self.waker(), self.window_key.clone()));
		} else if self.attached() {
			self.start_waiting();
		}
	}

	/// Keeps the older daemon [`Session::stale_daemon`] names: this window's
	/// programs run in the window.
	#[cfg(native)]
	pub fn keep_stale_daemon(&mut self) {
		if let Some(stale) = self.daemon.stale.take() {
			self.no_daemon(&stale.reason);
		}
		self.settle_daemon();
	}

	/// Says programs run in this window because the daemon is unavailable.
	#[cfg(native)]
	fn no_daemon(&mut self, error: &str) {
		tracing::warn!(error, "session daemon unavailable; running programs in window");
		self.out.toasts.push(Toast {
			level: ToastLevel::Info,
			text:  stencil_i18n::tr!("cli.session_attach.ephemeral").into_owned(),
			sub:   error.to_owned(),
			pane:  None,
		});
	}

	/// Adopts an attached local daemon: ids from its block, and its saved
	/// structure (else a fresh default session, which waits for the remote
	/// session the window showed last: `Session::wait_for_remote`).
	pub fn attach(&mut self, client: Client, welcome: Welcome) {
		self.attach_host(LOCAL, client, welcome);
	}

	/// Adopts host `host`'s attached daemon: ids from its block, the
	/// identity it reported, and its saved structure (else a fresh default
	/// session there).
	pub(super) fn attach_host(&mut self, host: HostId, client: Client, welcome: Welcome) {
		self.join_host(host, client, welcome, false, None);
	}

	/// Tells host `host`'s daemon, reached through `client` at protocol
	/// `level`, what this window does for it: runs its scripts' browser
	/// ops, hosts its panes' live audio, takes its opens, control lines and
	/// restarts, and hears who else views its sessions, for the question
	/// closing it asks. Said on joining; the client says it again to each new
	/// connection a reconnected link reaches (`Shared::reconnected`), whose
	/// daemon heard none of it, so scripts there would get `no_window`.
	fn offer(&self, host: HostId, client: &Client, level: u32) {
		super::web::offer_browsers(host, client, level);
		// A desktop window hosts the live audio of another machine's panes
		// ([`crate::live_audio`]); its own machine's share its devices.
		#[cfg(desktop)]
		if host != LOCAL && level >= crate::daemon::wire::LIVE_AUDIO_LEVEL {
			client.offer_live_audio();
		}
		#[cfg(desktop)]
		if level >= crate::daemon::wire::VIEWERS_LEVEL {
			client.follow_viewers();
		}
		// Only a view that consumes opens takes them away from the daemon's
		// structure-edit path; a session alone cannot answer relayed calls.
		#[cfg(native)]
		if self.daemon.open_routes {
			client.take_opens();
		}
		#[cfg(native)]
		self.offer_controls(host, client);
		#[cfg(native)]
		self.offer_relaunch(host, client);
	}

	/// [`Session::attach_host`]; `rejoin`: this machine's daemon came back
	/// after it went away (keep what the window shows, as for another
	/// window's change). `edits` ([`Session::edits`]) are made again over
	/// the structure it kept and published.
	fn join_host(
		&mut self,
		host: HostId,
		client: Client,
		welcome: Welcome,
		rejoin: bool,
		edits: Option<(Structure, Structure)>,
	) {
		self.wakes.connect(&client);
		// Panes its scripts start from now on get this window's colors and
		// settings, and every pane its scrollback cap. A browser tab is a
		// guest of the machine serving it, whose own settings its daemon
		// has: its page's would turn that machine's prompts and panes to the
		// defaults.
		if !cfg!(wasm) {
			self.tell_looks(&client);
		}
		#[cfg(native)]
		client.set_plugin_locale(&self.plugin.locale);
		self.offer(host, &client, welcome.version);
		// What its machine saved and shares, for this window to offer
		// (automation's in-process daemons would share this machine's own).
		#[cfg(native)]
		if host != LOCAL && !self.ephemeral {
			client.shared_hosts();
		}
		#[cfg(native)]
		if host == LOCAL {
			self
				.daemon
				.attached(welcome.build, welcome.version, &client);
		}
		// The key this machine's daemon took the window for: a fresh window
		// whose key another window shows gets one of its own. A remote host
		// may give it sessions it kept under another key, which the window
		// asks for again (reconnecting) and closes for good.
		#[cfg(native)]
		let given = if host == LOCAL {
			None
		} else {
			welcome.window.clone()
		};
		#[cfg(native)]
		let asked_key = if host == LOCAL {
			self.window_key.clone()
		} else {
			String::new()
		};
		if host == LOCAL
			&& let Some(key) = welcome.window
		{
			self.window_key = key;
		}
		let reattach = rejoin || self.host(host).is_some_and(|h| h.link.attached());
		let Some(h) = self.host_mut(host) else {
			client.detach();
			return;
		};
		h.ids.continue_at(welcome.ids);
		h.link.attach(client, welcome.identity);
		self.out.reattached.push(host);
		let Some(h) = self.host_mut(host) else { return };
		#[cfg(native)]
		if let Some(given) = &given {
			h.key = Some(given.clone());
		}
		let show = h.show.take();
		#[cfg(native)]
		if let Some(given) = &given {
			self.picked_gone(host, given);
		}
		// Its user chose this window of the host, on screen or not.
		#[cfg(native)]
		if let Some(h) = self.host(host)
			&& h.picked.is_some()
			&& let Some(client) = h.link.client()
		{
			client.viewed();
		}
		// Its repositories run there, through this connection, when its
		// daemon runs git sessions (sessions kept from a connection before
		// move to this one).
		self.link_git(host);
		// A remote host's own settings: what the Settings screen shows for
		// its tabs, and whether it updates itself through this window. A
		// new connection may reach another build: asked again.
		if let Some(h) = self.host_mut(host) {
			h.prefs = None;
		}
		self.ask_host_prefs(host);
		// Before the screens restore: they open the lenses its plugins claim.
		self.hear_catalog(host, welcome.plugins.as_deref());
		// Its host halves' widgets follow the welcome when it has some.
		self.set_host_widgets(host, Vec::new());
		if reattach {
			tracing::info!(host, "daemon reattached");
		} else {
			tracing::info!(host, "daemon attached");
		}
		let mut saved = welcome.layout.as_deref().and_then(|json| {
			serde_json::from_str::<Structure>(json)
				.inspect_err(|error| {
					tracing::warn!(host, error = %error, "cannot restore daemon layout");
				})
				.ok()
		});
		// The other windows to open again come with the first window's
		// structure, or alone when it kept none, beside those a restart's
		// replacement restores ([`Session::restore_windows`]).
		if host == LOCAL && !rejoin {
			let kept = saved
				.as_mut()
				.map_or_else(Vec::new, |s| std::mem::take(&mut s.windows));
			if self.attached.reopen.welcome(&self.window_key, kept) {
				self.out.toasts.push(Toast {
					level: ToastLevel::Info,
					text:  stencil_i18n::tr!("cli.session_attach.only_one_saved_window_was_opened")
						.into_owned(),
					sub:   stencil_i18n::tr!("cli.session_attach.your_other_sessions_are_kept_use_tern")
						.into_owned(),
					pane:  None,
				});
			}
		}
		// Only a native window reconnects the remote hosts it showed,
		// one whose sessions were all on a remote host (it kept none
		// here) included.
		#[cfg(desktop)]
		let has_workspace = saved
			.as_ref()
			.is_some_and(|s| !s.spaces.is_empty() || s.shown.is_some());
		#[cfg(native)]
		let shown_remote = if host == LOCAL
			&& !rejoin
			&& let Some(structure) = &mut saved
		{
			let shown = structure.shown.take();
			let address = shown.as_ref().map(|shown| shown.host.clone());
			self.daemon.restore_shown(shown);
			address
		} else {
			None
		};
		// Fresh desktop windows, first-use/local-only Quick Terminals, and
		// primary launches given a freshly minted numbered key start
		// local-only instead of reconnecting every saved remote host.
		#[cfg(desktop)]
		if host == LOCAL && !rejoin {
			let keep = match self.daemon.restore.as_mut() {
				None => false,
				Some(restore) => match restore.intent {
					hosts::RestoreIntent::Fresh => false,
					hosts::RestoreIntent::Restore => true,
					hosts::RestoreIntent::Launch => {
						has_workspace || !asked_key.is_empty() || self.window_key.is_empty()
					},
					hosts::RestoreIntent::Quick => {
						if let Some(shown) = &restore.shown {
							restore.only = Some(shown.host.clone());
							true
						} else {
							false
						}
					},
				},
			};
			if !keep {
				self.daemon.restore = None;
			}
		}
		let saved = saved.filter(|s| !s.spaces.is_empty());
		let rebased = edits.is_some() && saved.is_some();
		let saved = match (saved, edits) {
			(Some(theirs), Some((kept, mine))) => Some(layout_sync::rebase(&kept, &mine, theirs)),
			(saved, _) => saved,
		};
		#[cfg(native)]
		if host != LOCAL
			&& let Some(h) = self.host_mut(host)
		{
			h.new_session = saved.is_none();
		}
		let mode = match show {
			_ if rejoin => Adopt::Update,
			_ if host == LOCAL => Adopt::Show(Show::Saved),
			Some(show) => Adopt::Show(show),
			None if reattach => Adopt::Update,
			None => Adopt::Join,
		};
		if let Some(mut structure) = saved {
			if host == LOCAL && !rejoin {
				self.attached.geometry.opens_at(
					structure.window,
					structure.window_anchor(),
					structure.window_zoomed,
					structure.window_full,
				);
				if let Some(chrome) = structure.chrome.take() {
					self.land_window_chrome(chrome);
				}
			}
			self.adopt(host, structure, mode);
			// Edits made again are no way of showing the welcome's: the
			// next publish sends them.
			let own = if rebased {
				String::new()
			} else {
				serde_json::to_string(&self.structure(host)).unwrap_or_default()
			};
			if let Some(h) = self.host_mut(host) {
				h.ids.welcomed(welcome.layout.unwrap_or_default(), own);
			}
			// The kept sessions replaced the fresh tab: what the launch
			// asked for opens among them.
			if host == LOCAL && !rejoin {
				self.fresh = None;
				for (cwd, command) in std::mem::take(&mut self.launch) {
					self.open_launch(self.space, cwd, command);
				}
			}
		} else {
			if let Some(h) = self.host_mut(host) {
				h.ids.sync.welcomed(String::new(), String::new());
			}
			// A window whose sessions were all on a remote host gets none
			// here while that host reconnects.
			#[cfg(native)]
			let waits = host == LOCAL && {
				let reconnects = !self.ephemeral && self.settings.reconnect_hosts;
				let only = self
					.daemon
					.restore
					.as_ref()
					.and_then(|restore| restore.only.clone());
				self.wait_for_remote(shown_remote, |address| {
					reconnects
						&& only.as_deref().is_none_or(|only| only == address)
						&& crate::daemon::remote::hosts()
							.iter()
							.any(|saved| saved.spec.to_string() == address)
				})
			};
			#[cfg(not(native))]
			let waits = false;
			if !waits {
				self.fresh_host(host, mode);
			}
		}
		self.watch(host);
	}

	/// Whether this machine's default session ([`Session::fresh_host`])
	/// waits for the remote session the window showed last, on host
	/// `shown` ([`RemoteFirst`]): this machine's daemon kept no session for
	/// the window, the remote hosts reconnect once this machine's side
	/// settles ([`Session::settle_daemon`]) and `shown` is one of them
	/// (`saved`), and the launch asked for nothing here. Otherwise a relaunch
	/// would give the window a new session here every time, beside the
	/// remote ones it showed. A window already waiting (its daemon came
	/// back meanwhile) waits on.
	#[cfg(native)]
	pub(super) fn wait_for_remote(
		&mut self,
		shown: Option<String>,
		saved: impl FnOnce(&str) -> bool,
	) -> bool {
		if self.attached.remote_first.is_some() {
			return true;
		}
		let Some(address) = shown else {
			return false;
		};
		if self.daemon.restore.is_none() || !self.launch.is_empty() || !saved(&address) {
			return false;
		}
		let launch = self
			.panes
			.iter()
			.filter(|p| host_of(p.id) == LOCAL)
			.map(|p| p.id)
			.collect();
		tracing::info!(host = %address, "this machine's sessions wait for the remote one shown last");
		self.attached.remote_first = Some(RemoteFirst { address, launch });
		true
	}

	/// Ends the wait for the remote session the window showed last
	/// ([`Session::wait_for_remote`]) once its host attached, failed,
	/// asks for its key to be confirmed or went; nothing while it is on its
	/// way, or the remote hosts have yet to reconnect.
	#[cfg(native)]
	pub(super) fn settle_remote_first(&mut self) {
		let Some(wait) = &self.attached.remote_first else {
			return;
		};
		if self.daemon.restore.is_some() {
			return;
		}
		let state = self
			.hosts
			.iter()
			.find(|h| h.address() == wait.address)
			.map(|h| &h.link.state);
		let shown = match state {
			Some(hosts::HostState::Connected | hosts::HostState::Stalled) => true,
			Some(
				hosts::HostState::Connecting
				| hosts::HostState::Resuming
				| hosts::HostState::Reconnecting { .. },
			) => return,
			Some(hosts::HostState::Verify(_) | hosts::HostState::Failed(_)) | None => false,
		};
		self.end_remote_wait(shown);
	}

	/// A launch asked for a tab here while the window waited for the remote
	/// session it showed last: the wait ends, and this machine's panes start.
	#[cfg(native)]
	pub(super) fn settle_launch_wait(&mut self) {
		if self.attached.remote_first.is_some() {
			self.end_remote_wait(false);
		}
	}

	/// Ends the wait for the remote session the window showed last: once
	/// it `shown`, the launch's temporary tab goes as a kept structure
	/// would replace it, leaving no session here; else this machine gets
	/// its default session after all ([`Session::fresh_host`]). What was
	/// opened here meanwhile stays, the temporary tab with it. Either way
	/// this machine's panes start and its structure is published again.
	#[cfg(native)]
	fn end_remote_wait(&mut self, shown: bool) {
		let Some(wait) = self.attached.remote_first.take() else {
			return;
		};
		let local = |id: u64| host_of(id) == LOCAL;
		let untouched = self.launch.is_empty()
			&& self
				.panes
				.iter()
				.filter(|p| local(p.id))
				.all(|p| wait.launch.contains(&p.id));
		let remote = self.spaces.iter().any(|s| !local(s.id));
		if untouched && shown && remote {
			let active = self.tab().map(|t| t.id);
			self.panes.retain(|p| !local(p.id));
			self.tabs.retain(|t| !local(t.id));
			self.nav.recent.retain(|s, _| !local(*s));
			self.spaces.retain(|s| !local(s.id));
			self.fresh = None;
			if self.space_of(self.space).is_some() {
				self.nav.active = active.and_then(|t| self.tab_index(t)).unwrap_or(0);
			} else if let Some(first) = self.spaces.first().map(|s| s.id) {
				self.switch_space(first);
			}
		} else if untouched {
			self.fresh_host(LOCAL, Adopt::Show(Show::Saved));
		}
		self.start_waiting();
		self.touch();
	}

	/// Gives host `host`, whose daemon kept nothing, one default session
	/// with a tab (this machine: in place of the window's fresh tab, which
	/// never started, where the launch asked for); a remote host asked to
	/// open at a project ([`Session::open_fresh_at`]) gets that session, at
	/// its folder, or with the tab sent there ([`hosts::StartTab`]).
	fn fresh_host(&mut self, host: HostId, mode: Adopt) {
		let mut launch = Vec::new();
		if host == LOCAL {
			let local = |id: &u64| host_of(*id) == LOCAL;
			self.panes.retain(|p| !local(&p.id));
			self.tabs.retain(|t| !local(&t.id));
			self.nav.recent.retain(|s, _| !local(s));
			self.spaces.retain(|s| !local(&s.id));
			self.fresh = None;
			launch = std::mem::take(&mut self.launch);
		} else if !self.host_spaces(host).is_empty() {
			return;
		}
		let id = self.id_on(host);
		let start = self.host_mut(host).and_then(|h| h.start.take());
		let (name, home, sent) = match (host == LOCAL, start) {
			(true, _) => (String::from(DEFAULT_SPACE), self.local_home(), None),
			(false, Some(start)) => (start.name, start.cwd, start.tab),
			(false, None) => (String::from(DEFAULT_SPACE), hosts::remote_home(), None),
		};
		self.spaces.push(Space {
			id,
			name,
			color: None,
			shared_tab: None,
			key: super::webdata::space_key(),
			start_folder: None,
			locked: false,
			protected: Vec::new(),
			folded: false,
			note: None,
			park: Park::default(),
		});
		let shown = self.tab().map(|t| t.id);
		let current = self.space;
		match sent {
			Some(sent) => self.open_sent(id, home, &sent),
			None if launch.is_empty() => self.open_tab(id, home),
			None => {},
		}
		for (cwd, command) in launch {
			self.open_launch(id, cwd, command);
		}
		self.share_first_tab_name(id);
		if matches!(mode, Adopt::Show(_)) || self.space_of(current).is_none() {
			self.switch_space(id);
		} else {
			self.space = current;
			self.nav.active = shown.and_then(|t| self.tab_index(t)).unwrap_or(0);
			self.touch();
		}
	}

	/// Opens `sent` in space `space`: its splits built from its spec, each
	/// pane typed its line, its focus and color set; one pane at `home` when
	/// the spec builds nothing.
	pub(crate) fn open_sent(&mut self, space: u64, home: PathBuf, sent: &hosts::StartTab) {
		let (tab, missing) = self.build_tab(space, &sent.spec);
		if !missing.is_empty() {
			tracing::warn!(?missing, "sent tab panes missing");
		}
		let Some(tab) = tab else {
			self.open_tab(space, home);
			return;
		};
		let leaves = self.tab_by_id(tab).map_or_default(|t| t.root.leaves());
		for (&pane, typed) in leaves.iter().zip(&sent.typed) {
			if let Some(line) = typed
				&& let Some(term) = self.pane_mut(pane).and_then(|p| p.term.as_mut())
			{
				// A new shell takes what is typed before its first prompt.
				term.write(format!("{line}\r").as_bytes());
			}
		}
		if let Some(&focus) = leaves.get(sent.focus)
			&& let Some(at) = self.tab_index(tab)
		{
			self.tabs[at].focus = focus;
		}
		self.color_tab(tab, sent.color);
	}

	/// Makes this the window of key `key` (empty: the first window), before
	/// [`Session::attach_daemon`] or [`Session::join_daemon`]: its hosts'
	/// daemons keep its sessions apart from every other window's, and show
	/// it only its own panes.
	pub fn set_window_key(&mut self, key: String) {
		self.window_key = key;
	}

	/// The window key this window attaches as ([`Session::set_window_key`]).
	pub fn window_key(&self) -> &str {
		&self.window_key
	}

	/// Lets this launch's first window reopen its siblings after attaching.
	/// On restart it takes its predecessor's first key as-is. The other
	/// keys and the daemon's detached windows share one startup limit.
	#[cfg(native)]
	pub fn restore_windows(&mut self, mut keys: Vec<String>) {
		// The first window's key first: that window carries the account and
		// the updater.
		if let Some(at) = keys.iter().position(String::is_empty) {
			keys[..=at].rotate_right(1);
		}
		let mut keys = keys.into_iter();
		if let Some(first) = keys.next() {
			self.window_key = first;
			self.attached.restore = true;
		}
		self.attached.reopen = StartupWindows::Awaiting(keys.collect());
	}

	/// How this window takes its key as it attaches at launch: as it is for
	/// a restart's replacement ([`Session::restore_windows`]), else afresh
	/// (another window may show it).
	#[cfg(native)]
	const fn boot_attach(&self) -> Attach {
		if self.attached.restore {
			Attach::Restore
		} else {
			Attach::Fresh
		}
	}

	/// The keys of the other windows whose sessions this machine's daemon
	/// keeps but no window shows, as the first window learned them at
	/// launch, and those of the windows a restart restores
	/// ([`Session::restore_windows`]): once, for the view to open each.
	pub fn take_reopen(&mut self) -> Vec<String> {
		self.attached.reopen.take()
	}

	/// Closes this window for good, not as the app quits: each host's
	/// daemon ends its sessions there (unless another window holds them:
	/// [`Session::close_fate`]) and forgets them, so no launch reopens them.
	/// This machine's daemon hears it, then the window's connection there
	/// ends (its reader would hold it open until the process exits, the
	/// window still listed as attached); a remote host, which may be out of
	/// reach now, through a worker that outlives the window
	/// ([`Session::close_remote`]). While this machine's daemon is being
	/// redialled, the redial's worker says it there once it reaches one
	/// ([`Redial::closed`]). The window publishes nothing more.
	pub fn close_window(&mut self) {
		#[cfg(native)]
		{
			self.attached.connecting = None;
			if let Some(mut restart) = self.attached.restart.take() {
				restart.leave(true);
			}
		}
		#[cfg(native)]
		let key = self.window_key.clone();
		#[cfg(native)]
		if let Some(redial) = self.attached.redial.take() {
			// A window still waiting for its daemon showed none of the
			// sessions there: they stay.
			if !redial.awaited {
				redial.close();
			} else if let Ok((client, _)) = redial.rx.try_recv() {
				client.detach();
			}
		}
		#[cfg(wasm)]
		{
			self.attached.redial = None;
		}
		for host in &mut self.hosts {
			// A window of the host the user picked to show here is another
			// window's: it stays.
			#[cfg(native)]
			if host.picked.is_some() {
				if let Some(client) = host.link.client.take() {
					client.detach();
				}
				continue;
			}
			#[cfg(native)]
			if let Some(spec) = host.spec.clone() {
				let key = host.key.clone().unwrap_or_else(|| key.clone());
				Self::close_remote(spec, key, host.link.client.take());
				continue;
			}
			if let Some(client) = host.link.client.take() {
				client.close_window();
				client.detach();
			}
		}
		self.attached.closed = true;
	}

	/// Leaves this machine's daemon as the window quits with the app, its
	/// sessions kept for the next launch: its structure goes there once
	/// more, then its connection ends now, after everything it sent, rather
	/// than when the process exits (its reader holds it open until then).
	/// A Tern still tearing down would otherwise go on showing its windows'
	/// keys, and a launch meanwhile would get a key of its own and leave
	/// their sessions running unseen. The daemon keeps them as for any
	/// window that left without closing for good. A connection a redial
	/// reached goes too; remote hosts' end with the process. The window
	/// publishes nothing more.
	#[cfg(native)]
	pub fn leave_daemon(&mut self) {
		self.publish();
		self.attached.connecting = None;
		self.attached.restart = None;
		if let Some(redial) = self.attached.redial.take()
			&& let Ok((client, _)) = redial.rx.try_recv()
		{
			client.detach();
		}
		if let Some(client) = self.host_mut(LOCAL).and_then(|h| h.link.client.take()) {
			client.detach();
		}
		self.attached.closed = true;
	}

	/// Whether this machine's programs run in its daemon.
	pub fn attached(&self) -> bool {
		self.host(LOCAL).is_some_and(|h| h.link.attached())
	}

	/// Host `host`'s structure in its daemon's ids.
	pub(super) fn structure(&self, host: HostId) -> Structure {
		let on = |id: u64| host_of(id) == host;
		let mut recent: Vec<(u64, u64)> = self
			.nav
			.recent
			.iter()
			.filter(|(s, _)| on(**s))
			.map(|(&s, &t)| (native(s), native(t)))
			.collect();
		recent.sort_unstable();
		let here = on(self.space);
		let space = if here {
			Some(self.space)
		} else {
			self
				.host(host)
				.and_then(|h| h.space)
				.or_else(|| self.host_spaces(host).first().map(|s| s.id))
		};
		let active = if here {
			self.tab().map(|t| t.id)
		} else {
			space.and_then(|s| self.nav.recent.get(&s).copied())
		};
		let shown = (host == LOCAL && !here)
			.then(|| {
				let address = self.host(host_of(self.space))?.address().to_owned();
				Some(Shown {
					host:  address,
					space: native(self.space),
					tab:   self.tab().map(|t| native(t.id)),
				})
			})
			.flatten();
		let (window_at, window_frame_px) = match (host == LOCAL)
			.then(|| self.attached.geometry.kept_at())
			.flatten()
		{
			Some(WindowAnchor::ScreenPoints(at)) => (Some(at), None),
			Some(WindowAnchor::WindowsPixels(frame)) => (None, Some(frame)),
			None => (None, None),
		};
		Structure {
			spaces: self
				.spaces
				.iter()
				.filter(|s| on(s.id))
				.map(|s| SavedSpace {
					id:           native(s.id),
					name:         s.name.clone(),
					color:        s.color,
					shared_tab:   s.shared_tab.map(native),
					key:          s.key.clone(),
					start_folder: s.start_folder.clone(),
					locked:       s.locked,
					protected:    s
						.locked
						.then(|| s.protected.iter().copied().map(native).collect()),
					folded:       s.folded,
					note:         s.note.clone(),
					park:         s.park.filter_map(|id| on(id).then_some(native(id))),
				})
				.collect(),
			space: space.map_or_default(native),
			tabs: self
				.tabs
				.iter()
				.filter(|t| on(t.id))
				.map(|t| {
					let mut root = t.root.clone();
					root.map_ids(native);
					let mut pips = t.pips.clone();
					pips.extend(self.saved_glimpse(t));
					for pip in &mut pips {
						pip.map_ids(native);
					}
					let mut sheets = t.sheets.clone();
					for sheet in &mut sheets {
						sheet.map_ids(native);
					}
					SavedTab {
						id: native(t.id),
						space: native(t.space),
						name: t.name.clone(),
						color: t.color,
						limits: t.limits,
						root,
						focus: native(self.saved_focus(t)),
						zoomed: t.zoomed,
						pips,
						sheets,
						terminal_glimpse: t.terminal_glimpse.map(native),
						files: self
							.files
							.pins
							.get(&t.id)
							.filter(|k| k.host == host_of(t.id))
							.map(|k| k.path.clone()),
						files_width: t.files_width,
					}
				})
				.collect(),
			active: active.map(native),
			panes: self
				.panes
				.iter()
				.filter(|p| on(p.id) && !self.forgets(p.id))
				.map(|p| SavedPane::of(p, native(p.id)))
				.collect(),
			recent,
			covers: self
				.nav
				.covers
				.iter()
				.filter(|&&(block, under)| on(block) && on(under))
				.map(|&(block, under)| (native(block), native(under)))
				.collect(),
			shown,
			reveal: None,
			window: (host == LOCAL)
				.then(|| self.attached.geometry.kept_size())
				.flatten(),
			window_at,
			window_frame_px,
			window_zoomed: host == LOCAL && self.attached.geometry.kept_zoomed(),
			window_full: host == LOCAL && self.attached.geometry.kept_full(),
			chrome: (host == LOCAL).then(|| self.window_chrome.clone()),
			windows: Vec::new(),
		}
	}

	/// Sends each attached host its structure when it changed since last
	/// time.
	pub fn publish(&mut self) {
		let _span = tracing::trace_span!("session_publish").entered();
		if self.attached.closed {
			return;
		}
		// While the window waits for the remote session it showed last
		// ([`Session::wait_for_remote`]), this machine's daemon keeps the
		// structure it had: the launch's temporary tab is nobody's to keep.
		#[cfg(native)]
		let waits = self.attached.remote_first.is_some();
		#[cfg(not(native))]
		let waits = false;
		let ids: Vec<HostId> = self
			.hosts
			.iter()
			.filter(|h| h.link.attached() && !(waits && h.id == LOCAL))
			.map(|h| h.id)
			.collect();
		for id in ids {
			let json = match serde_json::to_string(&self.structure(id)) {
				Ok(json) => json,
				Err(error) => {
					tracing::warn!(host = id, error = %error, "cannot publish session layout");
					continue;
				},
			};
			let Some(host) = self.host_mut(id) else {
				continue;
			};
			if let Some(client) = host.link.client() {
				host.ids.publish(client, json);
			}
		}
		// A tab or focus change re-orders the screens to come at once.
		let (order, shown) = self.sync_order();
		self.prioritize(&order, shown);
		#[cfg(not(hosts))]
		self.remember_shown_host();
	}

	/// This window's edits host `host`'s daemon has not kept, when it takes
	/// edits only over the structure they were made from
	/// ([`Client::swaps_layouts`]): the structure the daemon last kept for
	/// this window, and this window's now. `None` unless edits the window
	/// sent wait for their answer (a structure of another client's coming
	/// in now means the daemon refuses them) or it has edits it did not
	/// publish yet.
	fn unkept(&self, host: HostId) -> Option<(Structure, Structure)> {
		let h = self.host(host)?;
		if !h.link.client().is_some_and(Client::swaps_layouts) {
			return None;
		}
		self.edits(host)
	}

	/// The structure host `host`'s daemon last kept for this window and
	/// this window's now, unless the daemon holds the window's already.
	fn edits(&self, host: HostId) -> Option<(Structure, Structure)> {
		let h = self.host(host)?;
		let mine = self.structure(host);
		if !h.ids.sync.waiting() {
			let json = serde_json::to_string(&mine).ok()?;
			if h.ids.holds(&json) {
				return None;
			}
		}
		Some((h.ids.sync.kept(), mine))
	}

	/// Remembers the remote host whose session the window shows, so the next
	/// launch shows it again ([`Session::restore_hosts`]).
	#[cfg(not(hosts))]
	fn remember_shown_host(&mut self) {
		if self.ephemeral {
			return;
		}
		let Some(address) = self
			.host(host_of(self.space))
			.filter(|h| h.link.attached())
			.map(|h| h.address())
			.filter(|a| !a.is_empty() && *a != self.attached.last_shown)
			.map(str::to_owned)
		else {
			return;
		};
		if let Err(error) = crate::daemon::remote::set_last_shown(&address) {
			tracing::warn!(error = %error, "cannot remember the host shown");
		}
		self.attached.last_shown = address;
	}

	/// Replaces host `host`'s sessions, tabs and panes with `s` (in its
	/// daemon's ids). Panes this window already shows keep their terminal;
	/// new ones take the screen the daemon sent. Other hosts' stay as they
	/// are.
	fn adopt(&mut self, host: HostId, s: Structure, mode: Adopt) {
		let _span =
			tracing::trace_span!("session_restore", host, tabs = s.tabs.len(), panes = s.panes.len())
				.entered();
		tracing::debug!(host, tabs = s.tabs.len(), panes = s.panes.len(), "session layout adopted");
		let Some(daemon) = self.host(host).and_then(|h| h.link.client().cloned()) else {
			return;
		};
		let tag = |id: u64| tagged(host, id);
		let shown = self.tab().map(|t| t.id);
		let terminal = self
			.glimpse()
			.filter(|g| {
				mode == Adopt::Update && host_of(g.pane) == host && self.is_terminal_glimpse(g.pane)
			})
			.map(|g| g.pane);
		let config = profile::config(self.looks.theme, self.looks.scrollback, self.host_lenses(host));
		// This machine's daemon started its shells in the Shell setting's;
		// a remote host's daemon picks its own.
		let shell = if hosts::on_this_machine(host) {
			self.settings.shell_program()
		} else {
			String::new()
		};
		let mut old: Vec<Pane> = self
			.panes
			.extract_if(.., |p| host_of(p.id) == host)
			.collect();
		// A safe start: a pane whose restore panics is skipped, the others
		// restore (#113).
		let mut skipped = Vec::new();
		for saved in s.panes {
			let (id, label) = (saved.id, saved_label(&saved));
			// AssertUnwindSafe: the restore shares `old` alone (the client
			// and config are only read); a panic loses at most the pane it
			// took out of `old`, the one skipped, and leaves the list whole.
			let restored = crate::unwind::isolate(
				"adopt",
				tag(id),
				AssertUnwindSafe(|| restore_pane(host, saved, &mut old, &daemon, &config)),
			);
			if let Some(mut pane) = restored {
				if pane.shell.is_empty() {
					pane.shell.clone_from(&shell);
				}
				self.panes.push(pane);
			} else {
				// Its program goes on in the daemon, out of this window.
				daemon.forget(id);
				skipped.push(label);
			}
		}
		for gone in old.iter().filter(|p| p.body.is_program()) {
			daemon.forget(native(gone.id));
		}
		let at = self
			.spaces
			.iter()
			.position(|x| host_of(x.id) == host)
			.unwrap_or(self.spaces.len());
		// An older structure's sessions have no website data key: each keeps
		// the one this window gave it, else gets one, published with the
		// rest.
		let mut keys: HashMap<u64, String> = self
			.spaces
			.iter()
			.filter(|x| host_of(x.id) == host && !x.key.is_empty())
			.map(|x| (x.id, x.key.clone()))
			.collect();
		// Another window or a script ending sessions: this window's plugins
		// hear of each (`session_ended`).
		let before: Vec<(u64, String)> = self
			.spaces
			.extract_if(.., |x| host_of(x.id) == host)
			.filter(|_| mode == Adopt::Update)
			.map(|x| (x.id, x.name))
			.collect();
		let at = at.min(self.spaces.len());
		let legacy_locks: Vec<_> = s
			.spaces
			.iter()
			.filter(|x| x.locked && x.protected.is_none())
			.map(|x| tag(x.id))
			.collect();
		let spaces: Vec<Space> = s
			.spaces
			.into_iter()
			.map(|x| Space {
				id:           tag(x.id),
				name:         x.name,
				color:        x.color,
				shared_tab:   x.shared_tab.map(tag),
				key:          if x.key.is_empty() {
					keys
						.remove(&tag(x.id))
						.unwrap_or_else(super::webdata::space_key)
				} else {
					x.key
				},
				start_folder: x.start_folder,
				locked:       x.locked,
				protected:    x
					.protected
					.unwrap_or_default()
					.into_iter()
					.map(tag)
					.collect(),
				folded:       x.folded,
				note:         x.note,
				park:         x.park.filter_map(|id| Some(tag(id))),
			})
			.collect();
		self.spaces.splice(at..at, spaces);
		let glimpsed: Vec<u64> = self
			.tabs
			.iter()
			.filter(|t| host_of(t.id) == host)
			.filter_map(|t| t.glimpse.map(|g| g.pane))
			.collect();
		let mut return_focus = HashMap::new();
		self.tabs.retain(|t| {
			if host_of(t.id) != host {
				return true;
			}
			if let Some(pane) = t.return_focus {
				return_focus.insert(t.id, pane);
			}
			false
		});
		self.files.pins.retain(|&id, _| host_of(id) != host);
		for t in &s.tabs {
			if let Some(path) = &t.files {
				let key = crate::filetree::RootKey { host, path: path.clone() };
				self.files.pins.insert(tag(t.id), key);
			}
		}
		self.tabs.extend(s.tabs.into_iter().map(|t| {
			let mut root = t.root;
			root.map_ids(tag);
			let mut pips = t.pips;
			for pip in &mut pips {
				pip.map_ids(tag);
			}
			let mut sheets = t.sheets;
			for sheet in &mut sheets {
				sheet.map_ids(tag);
			}
			let id = tag(t.id);
			Tab {
				id,
				space: tag(t.space),
				name: t.name,
				color: t.color,
				limits: t.limits,
				root,
				focus: tag(t.focus),
				zoomed: t.zoomed,
				pips,
				sheets,
				glimpse: None,
				terminal_glimpse: t.terminal_glimpse.map(tag),
				files_width: t.files_width.map(crate::settings::clamp_files_width),
				return_focus: return_focus.remove(&id),
			}
		}));
		// One holding work came back as a lasting block.
		for id in glimpsed {
			self.leave_private(id);
		}
		let closed = self.drop_missing_leaves(host);
		self.settle_parks(host);
		self.rescue_orphans(host, s.active.map(tag));
		self.settle_fullscreen(host);
		self.settle_workplanes(host);
		self.refill_spaces(&closed);
		self.note_skipped(&skipped);
		for id in legacy_locks {
			if let Some(space) = self.spaces.iter_mut().find(|space| space.id == id) {
				space.protected = Self::lock_targets(&self.tabs, space);
			}
		}
		// The covers come with the structure: a block another window or a
		// script closed gave its pane back there.
		let known: HashSet<u64> = self.panes.iter().map(|p| p.id).collect();
		self.nav.covers.retain(|&(block, _)| host_of(block) != host);
		self.nav.covers.extend(
			s.covers
				.into_iter()
				.map(|(block, under)| (tag(block), tag(under)))
				.filter(|(block, under)| known.contains(block) && known.contains(under)),
		);
		if mode != Adopt::Update {
			self.nav.recent.retain(|&x, _| host_of(x) != host);
			self
				.nav
				.recent
				.extend(s.recent.into_iter().map(|(x, t)| (tag(x), tag(t))));
		}
		let (space, active) = match mode {
			Adopt::Show(Show::Saved) => (tag(s.space), s.active.map(tag)),
			Adopt::Show(Show::At(space, tab)) => (tag(space), tab.map(tag)),
			Adopt::Join | Adopt::Update => (self.space, shown),
		};
		let was = self.space;
		// The session this window showed ended elsewhere: back to the one it
		// showed before, as when it ends here.
		let back = (mode == Adopt::Update && self.space_of(space).is_none())
			.then(|| self.came_from(space))
			.flatten();
		let space = if self.space_of(space).is_some() {
			space
		} else if let Some(back) = back {
			back
		} else {
			let first = (host_of(self.space) == host)
				.then(|| self.host_spaces(host).first().map(|x| x.id))
				.flatten();
			match first.or_else(|| self.spaces.first().map(|x| x.id)) {
				Some(id) => id,
				// No session left anywhere: a fresh one.
				None => self.new_space(None),
			}
		};
		self.space = space;
		match active.and_then(|id| {
			self
				.tabs
				.iter()
				.position(|t| t.id == id && t.space == space)
		}) {
			Some(index) => self.nav.active = index,
			None => self.switch_space(space),
		}
		for (id, name) in before {
			if self.space_of(id).is_none() {
				self
					.plugin
					.events
					.push(crate::plugins::Event::SessionEnded { session: id, name, shown: id == was });
			}
		}
		if let Some(terminal) = terminal
			&& self
				.tab()
				.is_some_and(|t| t.terminal_glimpse == Some(terminal))
		{
			self.open_glimpse(terminal);
		} else {
			self.touch();
		}
	}

	/// Takes the leaves naming panes this window doesn't have (skipped as
	/// their restore failed, or named by a structure that lacks them) out of
	/// host `host`'s split trees; a tab of such leaves alone closes. Returns
	/// the tabs closed, each with its session.
	fn drop_missing_leaves(&mut self, host: HostId) -> Vec<(u64, u64)> {
		let known: std::collections::HashSet<u64> = self.panes.iter().map(|p| p.id).collect();
		let mut closed = Vec::new();
		self.tabs.retain_mut(|tab| {
			if host_of(tab.id) != host {
				return true;
			}
			let missing: Vec<u64> = tab
				.root
				.leaves()
				.into_iter()
				.filter(|id| !known.contains(id))
				.collect();
			for pane in missing {
				// `remove` keeps only the root: the tab's last leaf.
				if !tab.root.remove(pane) {
					tracing::warn!(tab = tab.id, pane, "tab of a missing pane closed");
					closed.push((tab.id, tab.space));
					return false;
				}
				tracing::warn!(tab = tab.id, pane, "missing pane taken out of its tab");
			}
			true
		});
		closed
	}

	/// Opens a fresh tab in each session whose tabs in `closed` (tab,
	/// session: [`Self::drop_missing_leaves`]) were all it had, so no
	/// session is left, or published, without a tab.
	fn refill_spaces(&mut self, closed: &[(u64, u64)]) {
		let mut spaces: Vec<u64> = closed.iter().map(|&(_, space)| space).collect();
		spaces.sort_unstable();
		spaces.dedup();
		for space in spaces {
			if self.space_of(space).is_none() || self.tabs.iter().any(|t| t.space == space) {
				continue;
			}
			tracing::warn!(space, "session of missing panes alone given a fresh tab");
			self.open_tab(space, None);
		}
	}

	/// Tells the user which blocks a restore skipped ([`crate::unwind`]),
	/// by `labels`.
	fn note_skipped(&mut self, labels: &[String]) {
		if labels.is_empty() {
			return;
		}
		let text = stencil_i18n::tr!("cli.session_attach.restore_skipped", count = labels.len());
		self.out.toasts.push(Toast {
			level: ToastLevel::Error,
			text,
			sub: labels.join("; "),
			pane: None,
		});
	}

	/// Leaves out pane `id`, whose view panicked as it opened
	/// ([`crate::unwind`]), as a restore skips a pane: its program goes on
	/// in its daemon, out of this window; a block opened over a pane gives
	/// that pane its slot back; a tab of it alone closes.
	pub(crate) fn skip_pane(&mut self, id: u64) {
		let Some(at) = self.panes.iter().position(|p| p.id == id) else {
			return;
		};
		let label = self.panes.remove(at).label();
		let host = host_of(id);
		if let Some(client) = self.host(host).and_then(|h| h.link.client()) {
			client.forget(native(id));
		}
		self.uncover(id);
		self
			.nav
			.covers
			.retain(|&(block, under)| block != id && under != id);
		let shown = self.tab().map(|t| t.id);
		let closed = self.drop_missing_leaves(host);
		for &(tab, _) in &closed {
			self
				.plugin
				.events
				.push(crate::plugins::Event::TabClosed { tab });
		}
		self.settle_parks(host);
		self.rescue_orphans(host, shown);
		self.refill_spaces(&closed);
		match shown.and_then(|t| self.tab_index(t)) {
			Some(index) => self.nav.active = index,
			None => self.switch_space(self.space),
		}
		self
			.plugin
			.events
			.push(crate::plugins::Event::PaneClosed { pane: id });
		self.note_skipped(&[label]);
		self.touch();
	}

	/// Lets pane `id` (tagged) go to another window of this process, its
	/// program running on ([`Session::release_pane`]): its daemon
	/// connection keeps no mirror of it any more, and no screen, scrollback
	/// page or start waits for it here.
	pub(super) fn let_go(&mut self, id: u64) {
		if let Some(client) = self.host(host_of(id)).and_then(|h| h.link.client()) {
			client.unregister_cold_inbox(native(id));
			client.forget(native(id));
		}
		self.attached.histories.retain(|(pane, ..)| *pane != id);
		self.plugin.ui_models.remove(&id);
		self.attached.resyncs.remove(&id);
		self.attached.deferred.remove(&id);
	}

	/// Applies what every host's daemon sent since the last call; true when
	/// anything changed.
	pub(super) fn apply_daemon(&mut self) -> bool {
		#[cfg(native)]
		let mut changed =
			(self.wakes.ready && self.poll_attach()) | self.poll_restart() | self.poll_redial();
		#[cfg(wasm)]
		let mut changed = self.poll_redial();
		let ids: Vec<HostId> = self
			.hosts
			.iter()
			.filter(|h| h.link.attached())
			.map(|h| h.id)
			.collect();
		self.attached.restoring = false;
		if ids.is_empty() {
			return changed | self.restore_history();
		}
		let (order, shown, ranks) = self.ranked_order();
		self.prioritize(&order, shown);
		let mut restored = Restored::default();
		for id in ids {
			changed |= self.apply_host(id, &ranks, shown, &mut restored);
		}
		changed | self.restore_history()
	}

	/// The panes (tagged ids) in the order the window wants their screens,
	/// and how many lead it on screen: the focused pane, the rest of its
	/// tab's and the front summoned pane, the current space's parked panes
	/// (their cards show them:
	/// [`Park::newest`]), those of its other tabs (the nearest first), then
	/// the other spaces' tabs' and parked panes. The stage warms the tabs'
	/// panes up in this order too (`view::stage`).
	pub(crate) fn sync_order(&self) -> (Vec<u64>, usize) {
		let (order, shown, _) = self.ranked_order();
		(order, shown)
	}

	/// Keep first-seen positions for both deduplication (the focused
	/// pane and active tab recur) and prioritizing pending restores.
	/// Neither needs to scan all earlier panes again for every pane.
	fn ranked_order(&self) -> (Vec<u64>, usize, HashMap<u64, usize>) {
		let mut ranks = HashMap::with_capacity(self.panes.len());
		let mut unseen = |pane: &u64| {
			let at = ranks.len();
			if let std::collections::hash_map::Entry::Vacant(slot) = ranks.entry(*pane) {
				slot.insert(at);
				true
			} else {
				false
			}
		};
		let tab_panes = |tab: &Tab| std::iter::once(tab.focus).chain(tab.visible());
		let mut order: Vec<u64> = Vec::with_capacity(self.panes.len());
		if let Some(tab) = self.tab() {
			order.extend(tab_panes(tab).filter(&mut unseen));
		}
		order.extend(self.summoned().first().copied().filter(&mut unseen));
		let shown = order.len();
		order.extend(self.park().newest().filter(&mut unseen));
		let mut near = self.space_tabs(self.space);
		near.sort_by_key(|&i| i.abs_diff(self.nav.active));
		for i in near {
			order.extend(tab_panes(&self.tabs[i]).filter(&mut unseen));
		}
		for space in self.spaces.iter().filter(|s| s.id != self.space) {
			for tab in self.tabs.iter().filter(|t| t.space == space.id) {
				order.extend(tab_panes(tab).filter(&mut unseen));
			}
			order.extend(space.park.newest().filter(&mut unseen));
		}
		// Include covered and stashed panes and the tmux mirrors behind
		// them. A daemon can also list programs outside this session.
		for pane in &self.panes {
			if unseen(&pane.id) {
				order.push(pane.id);
			}
			if let Some(tmux) = &pane.tmux {
				order.extend(tmux.mirrors.iter().map(|m| m.id).filter(&mut unseen));
			}
		}
		(order, shown, ranks)
	}

	/// Tells each host's daemon the order of its panes `order` (tagged ids,
	/// the first `shown` on screen) ([`Client::prioritize`]).
	fn prioritize(&self, order: &[u64], shown: usize) {
		let front = &order[..shown];
		// A window out of sight shows none of them.
		let shown = if self.window_shown { shown } else { 0 };
		for host in &self.hosts {
			let Some(client) = host.link.client() else {
				continue;
			};
			let of_host = |ids: &[u64]| -> Vec<u64> {
				ids.iter()
					.filter(|&&id| host_of(id) == host.id)
					.map(|&id| native(id))
					.collect()
			};
			let shown = of_host(&order[..shown]).len();
			let whole = self
				.outlines(client)
				.then(|| self.whole_panes(host.id, front));
			client.prioritize_layout(&of_host(order), shown, whole.as_deref());
			if shown > 0 {
				client.viewed();
			}
		}
	}

	/// Whether the panes of `client`'s daemon that nothing shows are kept as
	/// outlines: on a phone ([`Self::keep_whole`]), of a host whose every
	/// session it lists and whose screens can be asked for again at any time
	/// ([`Client::sends_chunks`]).
	fn outlines(&self, client: &Client) -> bool {
		self.attached.kept_whole.is_some() && client.shows_every() && client.sends_chunks()
	}

	/// The panes of host `host` (its daemon's ids) a phone keeps whole, with
	/// the tmux panes they mirror: those of `front`, the current tab, and
	/// those something reads the screen of ([`Self::needs_whole`]).
	fn whole_panes(&self, host: HostId, front: &[u64]) -> Vec<u64> {
		self
			.panes
			.iter()
			.filter(|p| host_of(p.id) == host && (front.contains(&p.id) || self.needs_whole(p)))
			.flat_map(|p| {
				let mirrors = p.tmux.iter().flat_map(|t| t.mirrors.iter().map(|m| m.id));
				std::iter::once(p.id).chain(mirrors).map(native)
			})
			.collect()
	}

	/// Whether something reads what pane `pane`'s program draws while the
	/// pane is out of the current tab: the view ([`Self::keep_whole`]), an
	/// answer to what it asks, input or a prompt waiting for its composer,
	/// Carly for its reply, or a plugin's block, which is nothing but its
	/// surfaces.
	fn needs_whole(&self, pane: &Pane) -> bool {
		self
			.attached
			.kept_whole
			.as_ref()
			.is_none_or(|kept| kept.contains(&pane.id))
			|| pane.state() == Some(stencil_term::status::State::Blocked)
			|| pane.waking
			|| pane.restarting
			|| pane.handing_over()
			|| pane.agent.prompt.is_some()
			|| pane.agent.carly_turn
			|| pane.plugin.is_some()
	}

	/// A phone's view uses the whole screens of `panes` (tagged ids), in the
	/// current tab or not. From the first call on, every other pane's comes
	/// as its outline, or is cut down to it as the view lets go of it
	/// ([`Self::outline_pane`]).
	pub(crate) fn keep_whole(&mut self, panes: Vec<u64>) {
		if self.attached.kept_whole.as_ref() != Some(&panes) {
			self.attached.kept_whole = Some(panes);
			let (order, shown) = self.sync_order();
			self.prioritize(&order, shown);
		}
	}

	/// Whether pane `id`, out of sight on a phone, holds a screen it can
	/// load again when it shows, and no input for its program that waits.
	pub(crate) fn can_outline(&self, id: u64) -> bool {
		self
			.client_of(id)
			.filter(|client| self.outlines(client))
			.zip(self.pane(id))
			.is_some_and(|(client, pane)| {
				let whole = |id: u64, term: &Option<stencil_term::Terminal>| {
					term
						.as_ref()
						.is_some_and(|term| !term.deferring_input() && !term.input_held())
						&& client.can_outline(native(id))
				};
				whole(id, &pane.term)
					|| pane
						.tmux
						.iter()
						.flat_map(|t| &t.mirrors)
						.any(|m| whole(m.id, &m.term))
			})
	}

	/// Cuts pane `id`'s screen, and those of the tmux panes it mirrors, down
	/// to outlines ([`Client::outline`]) where it can
	/// ([`Self::can_outline`]): its status, title and end still arrive, and
	/// its screen loads again as it shows.
	pub(crate) fn outline_pane(&mut self, id: u64) {
		if !self.can_outline(id) {
			return;
		}
		let Some(client) = self.client_of(id).cloned() else {
			return;
		};
		let Some(pane) = self.panes.iter_mut().find(|p| p.id == id) else {
			return;
		};
		let mirrors = pane.tmux.iter_mut().flat_map(|t| &mut t.mirrors);
		let terms = std::iter::once((id, &mut pane.term)).chain(mirrors.map(|m| (m.id, &mut m.term)));
		for (id, term) in terms {
			if let Some(term) = term
				&& client.outline(native(id), term)
			{
				self.attached.histories.retain(|(of, ..)| *of != id);
			}
		}
	}

	/// Asks for the next older scrollback page of each pane on screen whose
	/// view was scrolled to the top of what it holds
	/// ([`Client::want_history`]), as far as the scrollback keeps lines.
	pub fn want_scrolled_history(&self) {
		for id in self.visible() {
			let Some(screen) = self
				.pane(id)
				.and_then(|p| p.term.as_ref())
				.map(|t| t.screen())
			else {
				continue;
			};
			let held = screen.history_len();
			let top = screen.display_offset() > 0 && screen.display_offset() == held;
			if top
				&& held < self.looks.scrollback
				&& let Some(client) = self.host(host_of(id)).and_then(|h| h.link.client())
			{
				client.want_history(native(id));
			}
		}
	}

	/// Puts the oldest scrollback page whose pane has a terminal on its
	/// screen (one a poll: a page can take milliseconds); true when one
	/// was.
	fn restore_history(&mut self) -> bool {
		if self.attached.histories.is_empty() {
			return false;
		}
		// Pages of panes since closed or from retired instances go; those of
		// panes whose snapshot for `inst` is still decoding keep for a later
		// poll and wait until that instance is installed.
		let mut pages = std::mem::take(&mut self.attached.histories);
		pages.retain(|(id, inst, _)| {
			self.pane(*id).is_some_and(|p| *inst >= p.instance) || self.mirror_host(*id).is_some()
		});
		let is_ready = |id: u64, inst: u64| {
			self.has_terminal(id) && self.pane(id).is_none_or(|p| p.instance == inst)
		};
		let ready = pages.iter().position(|&(id, inst, _)| is_ready(id, inst));
		let page = ready.and_then(|at| pages.remove(at));
		self.attached.restoring |= pages.iter().any(|&(id, inst, _)| is_ready(id, inst));
		self.attached.histories = pages;
		let Some((id, _, bytes)) = page else {
			return false;
		};
		if let Some(term) = self.term_or_mirror_mut(id)
			&& let Err(error) = term.screen_mut().restore_history(&bytes)
		{
			tracing::warn!(id, error = %error, "cannot restore pane history");
		}
		true
	}

	/// Whether pane or tmux pane mirror `id` has a terminal.
	fn has_terminal(&self, id: u64) -> bool {
		// A resync's pages belong to the incoming snapshot, not to the
		// old screen the pane can still draw while it decodes.
		if self.attached.resyncs.contains(&id) {
			return false;
		}
		match self.pane(id) {
			Some(pane) => pane.term.is_some(),
			None => self.mirror_term(id).is_some(),
		}
	}

	/// Whether pane `id`'s daemon runs it and its screen is still to come
	/// ([`Client::screen_due`]).
	pub(super) fn screen_due(&self, id: u64) -> bool {
		self
			.host(host_of(id))
			.and_then(|h| h.link.client())
			.is_some_and(|client| client.screen_due(native(id)))
	}

	/// Whether pane `id`'s daemon is this machine's, which went away and is
	/// being redialled: whether it runs the pane is known once it is back.
	pub(super) fn redialling(&self, id: u64) -> bool {
		host_of(id) == LOCAL && self.attached.redial.is_some()
	}

	/// Starts the panes of host `host` that [`Session::start_waiting`] left
	/// to `daemon` once it says it runs them no more (it listed the panes
	/// it runs without them, or found one gone as the window asked for its
	/// screen), as `start_waiting` would have; forgets those that took their
	/// screen, ended or closed meanwhile. True when one started.
	fn start_gone(&mut self, host: HostId, daemon: &Client) -> bool {
		if self.attached.deferred.is_empty() {
			return false;
		}
		let ids: Vec<u64> = self
			.attached
			.deferred
			.iter()
			.copied()
			.filter(|&id| host_of(id) == host)
			.collect();
		let mut started = false;
		for id in ids {
			// A sleeping pane runs there still: it never starts here. One
			// that waited for a redial shows its daemon's loss as its error.
			let waits = self.pane(id).is_some_and(|p| {
				p.term.is_none() && p.body.is_program() && p.exited.is_none() && !p.hibernated
			});
			if !waits {
				self.attached.deferred.remove(&id);
			} else if !daemon.screen_due(native(id)) {
				tracing::info!(id, "daemon runs no such pane; starting it");
				self.attached.deferred.remove(&id);
				self.start(id);
				started = true;
			}
		}
		started
	}

	/// Gives host `host`'s panes that wait for a terminal the screens that
	/// came for them (those marked lost with their host's last connection
	/// included, and those a reconnect re-sent, [`Update::Resync`]), in the
	/// order the window wants them (`ranks`, tagged ids:
	/// [`Session::sync_order`]): the first `shown`, on screen, all; the
	/// others a few a poll ([`RESTORES`], [`RESTORE_BUDGET`]); true when one
	/// was.
	fn restore_screens(
		&mut self,
		host: HostId,
		daemon: &Client,
		config: &stencil_term::Config,
		ranks: &HashMap<u64, usize>,
		shown: usize,
		restored: &mut Restored,
	) -> bool {
		// Each with its place in the order: past it, as the session lists them.
		let place = |id: u64| ranks.get(&id).copied().unwrap_or(ranks.len());
		let mut waiting: Vec<(usize, usize)> = self
			.panes
			.iter()
			.enumerate()
			.filter(|(_, p)| {
				// A sleeping pane's screen that came is its live one: it woke.
				host_of(p.id) == host
					&& (self.attached.resyncs.contains(&p.id)
						|| p.restarting
						|| p.hibernated
						|| p.waking
						|| (p.term.is_none() && p.body.is_program()))
					&& daemon.screen_ready(native(p.id))
			})
			.map(|(i, p)| (place(p.id), i))
			.collect();
		waiting.sort_unstable();
		let mut changed = false;
		for (at, i) in waiting {
			let pane = &mut self.panes[i];
			let on_screen = at < shown;
			if !on_screen && !restored.room() {
				self.attached.restoring = true;
				break;
			}
			if let Some(taken) = daemon.take_terminal_meta(native(pane.id), config.clone()) {
				install_taken_terminal(pane, taken, daemon, Some(&mut self.attached.histories));
				self.attached.resyncs.remove(&pane.id);
				changed = true;
				if !on_screen {
					restored.one();
				}
			}
		}
		changed
	}

	/// Applies what host `host`'s daemon sent since the last call; `ranks`:
	/// the panes as the window wants their screens (tagged ids), the first
	/// `shown` on screen ([`Session::sync_order`]).
	fn apply_host(
		&mut self,
		host: HostId,
		ranks: &HashMap<u64, usize>,
		shown: usize,
		restored: &mut Restored,
	) -> bool {
		let _span = tracing::trace_span!("daemon_updates", host).entered();
		let Some(machine) = self.hosts.iter_mut().find(|h| h.id == host) else {
			return false;
		};
		let Some(daemon) = machine.link.client().cloned() else {
			return false;
		};
		let tag = |id: u64| tagged(host, id);
		let updates = daemon.updates();
		let mut changed = !updates.is_empty();
		let config = machine.mirror_config(&self.looks.theme, self.looks.scrollback);
		// tmux pane mirrors whose screen arrived after the view named them.
		for mirror in self
			.panes
			.iter_mut()
			.filter(|p| host_of(p.id) == host)
			.filter_map(|p| p.tmux.as_mut())
			.flat_map(|t| &mut t.mirrors)
			.filter(|m| m.term.is_none() && daemon.screen_ready(native(m.id)))
		{
			if let Some(term) = daemon.take_terminal(native(mirror.id), (*config).clone()) {
				mirror.term = Some(term);
				changed = true;
			}
		}
		for update in updates {
			tracing::trace!(
				host,
				kind = match &update {
					Update::History { .. } => "history",
					Update::Layout { .. } => "layout",
					Update::LayoutSwapped { .. } => "layout_swapped",
					Update::Failed { .. } => "failed",
					Update::Resync { .. } => "resync",
					Update::Gone { .. } => "gone",
					Update::Link(_) => "link",
					Update::Lost => "lost",
					Update::BrowserCall { .. } => "browser_call",
					Update::LiveCall { .. } => "live_call",
					Update::ControlCall { .. } => "control_call",
					Update::Relaunch => "relaunch",
					Update::RestartFailed(_) => "restart_failed",
					Update::Quit => "quit",
					Update::Show(_) => "show",
					Update::Plugins { .. } => "plugins",
					Update::HostSettings { .. } => "host_settings",
					Update::SharedHosts(_) => "shared_hosts",
					Update::InputLost => "input_lost",
					Update::UiFrame { .. } => "plugin_ui",
					Update::BundledFrame { .. } => "bundled_view",
					Update::CapAnswer { .. } => "cap_answer",
					Update::PluginAnswer { .. } => "plugin_answer",
					Update::LensView { .. } => "lens_view",
					Update::Effects(_) => "effects",
					Update::Widgets(_) => "widgets",
					Update::Prompt { .. } => "prompt",
					Update::OpenCall { .. } => "open_call",
					Update::Tmux { .. } => "tmux",
					Update::TmuxCc { .. } => "tmux_cc",
					Update::Hibernated { .. } => "hibernated",
					Update::Waking { .. } => "waking",
					Update::SurfaceChunk { .. } => "surface_chunk",
					Update::SurfaceSearch { .. } => "surface_search",
					Update::SleepState { .. } => "sleep_state",
					Update::SleepAnswer { .. } => "sleep_answer",
				},
				"daemon message received"
			);
			match update {
				Update::History { pane, bytes, instance } => {
					let id = tag(pane);
					self.attached.histories.push_back((id, instance, bytes));
				},
				Update::Layout { json, revision } => {
					if let Ok(structure) =
						serde_json::from_str::<Structure>(&json).inspect_err(|error| {
							tracing::warn!(host, error = %error, "cannot decode daemon layout");
						})
						// Take a host's empty layout if another host still
						// has a session the window can show.
						&& (!structure.spaces.is_empty()
							|| self.spaces.iter().any(|space| host_of(space.id) != host))
					{
						let reveal = structure.reveal;
						self.note_changed_tabs(host, &structure);
						// This window's edits the daemon has not kept (sent
						// and refused, this one having come in first, or not
						// sent yet) go again over it, and out once more.
						let unkept = self.unkept(host);
						let rebased = unkept.is_some();
						let structure = match unkept {
							Some((kept, mine)) => {
								tracing::debug!(host, revision, "window edits made again over another's");
								layout_sync::rebase(&kept, &mine, structure)
							},
							None => structure,
						};
						self.adopt(host, structure, Adopt::Update);
						if let Some(pane) = reveal {
							self.focus(tag(pane));
						}
						// What this window would publish now, not what it
						// adopted: its own session, tab and size differ from
						// the sender's, and publishing that difference back
						// would have the two clients re-adopt each other's
						// structure on every frame.
						let own = serde_json::to_string(&self.structure(host)).inspect_err(|error| {
							tracing::warn!(host, error = %error, "cannot serialize adopted layout");
						});
						if let Some(h) = self.host_mut(host) {
							match own {
								Ok(own) if !rebased => h.ids.took(revision, own),
								// Its edits made again go out with the next
								// publish.
								_ => h.ids.rebased(revision, json),
							}
						}
					} else if let Some(h) = self.host_mut(host) {
						// Keep the revision for the window's next edit.
						h.ids.sync.took(revision, json);
					}
				},
				Update::LayoutSwapped { id, swapped, revision } => {
					if !swapped {
						tracing::debug!(host, id, revision, "daemon kept another client's layout");
					}
					if let Some(h) = self.host_mut(host) {
						h.ids.sync.answered(id, swapped, revision);
					}
				},
				Update::Failed { pane, error, terminal, restart_id } => {
					tracing::warn!(host, id = pane, error = %error, "daemon could not start pane");
					if terminal && let Some(run) = daemon.run() {
						self.exits.forget(run, pane);
					}
					if let Some(p) = self.pane_mut(tag(pane)) {
						// A plugin is keyed by pane id; launching its replacement
						// already retired the old block, even if startup failed.
						let matches_restart = restart_id == 0 || p.restart_id == Some(restart_id);
						let survived = matches_restart
							&& p.cancel_restart()
							&& p.plugin.is_none()
							&& (p.term.is_some() || p.hibernated);
						if !survived {
							p.term = None;
							// Nothing replaced the text of a program that is gone.
							if !p.keeps_text() {
								p.ended = None;
							}
							p.fail_start(error.clone());
						}
					}
					self.tell_not_started(tag(pane), error);
				},
				Update::Resync { pane } => {
					// The link came back: the daemon re-sent the screen, and
					// the scrollback that waits went with the old one.
					self.attached.histories.retain(|(id, ..)| *id != tag(pane));
					if self.mirror_host(tag(pane)).is_some() {
						if !daemon.screen_waits(pane) {
							continue;
						}
						let term = daemon.take_terminal(pane, (*config).clone());
						let mirror = self
							.panes
							.iter_mut()
							.filter_map(|p| p.tmux.as_mut())
							.find_map(|t| t.mirror_mut(tag(pane)));
						if let Some(mirror) = mirror {
							mirror.term = term;
						}
					} else if self.pane(tag(pane)).is_some() && daemon.screen_waits(pane) {
						self.attached.resyncs.insert(tag(pane));
					}
				},
				// This computer's panes stay as they are.
				Update::Gone { .. } if host == LOCAL => {},
				Update::Gone { pane, restart } => {
					let id = tag(pane);
					let clock = self.surface_clock();
					let gone = stencil_i18n::tr!("stage.session_link.the_session_is_gone");
					// Also in a pane that has nothing to end: one gone before, or
					// started again since, whose new program says later what it can.
					if let Some(p) = self.pane_mut(id) {
						p.can_sleep = false;
						if restart.is_some() && p.restart_id == restart && p.cancel_restart() {
							self.tell_not_started(id, gone.clone().into_owned());
						}
					}
					let ended = daemon.take_gone(pane);
					if ended && let Some(run) = daemon.run() {
						self.exits.forget(run, pane);
					}
					if ended
						&& let Some(p) = self.pane_mut(id)
						&& (p.hibernated || p.term.is_some() || p.alive())
					{
						tracing::info!(host, id = pane, "daemon runs no such pane; ending it");
						// Its terminal or its sleep can be the only sign of one.
						let agent = p.is_agent();
						p.drop_terminal(&gone, clock);
						p.program_ended();
						// One whose screen still waited had no terminal to end.
						p.lose_program(gone.into_owned());
						self.attached.histories.retain(|(of, ..)| *of != id);
						self.attached.resyncs.remove(&id);
						// It ran there: a new program is the user's to start.
						self.attached.deferred.remove(&id);
						self.resolve_wait(id, crate::inbox::Kind::StatusWait);
						if agent {
							self
								.plugin
								.events
								.push(crate::plugins::Event::AgentFinished {
									pane: id,
									end:  crate::plugins::TurnEnd::Exited,
								});
						}
					}
				},
				Update::Link(link) => {
					// A new connection's daemon knows none of the calls the
					// last one's hosted.
					#[cfg(desktop)]
					self.live.reconnected(host, Some(daemon.conn_id()));
					if self.link_changed(host, link) {
						// The connection reached may be a daemon that started or
						// took over meanwhile, back on its host's settings: it
						// draws this window's look again, as on joining.
						if !cfg!(wasm) {
							self.tell_looks(&daemon);
						}
						#[cfg(native)]
						daemon.set_plugin_locale(&self.plugin.locale);
						// Auto-reconnect keeps the host entry, including
						// settings read from the previous daemon connection.
						if host != LOCAL {
							let _ = self.request_host_prefs(host, None);
						}
						self.relist(host);
					}
				},
				Update::Lost => {
					#[cfg(desktop)]
					self.live.reconnected(host, None);
					self.lose_host(host);
				},
				#[cfg(desktop)]
				Update::LiveCall { pane, call, ask, conn } => {
					let media = crate::live_audio::Media::of(&self.settings);
					self
						.live
						.call(host, &daemon, (pane, call, conn), ask, &media);
				},
				// Never offered ([`crate::live_audio`] is desktop only).
				#[cfg(not(desktop))]
				Update::LiveCall { .. } => {},
				Update::BrowserCall { call, json, conn } => {
					self.queue_browser_call(host, &daemon, (call, conn), json);
				},
				#[cfg(native)]
				Update::ControlCall { call, line, conn } => {
					self.hear_control_call(host, &daemon, (call, conn), line);
				},
				#[cfg(wasm)]
				Update::ControlCall { .. } => {},
				#[cfg(native)]
				Update::Relaunch => self.hear_relaunch(host),
				#[cfg(wasm)]
				Update::Relaunch => {},
				// A restart this window would have left failed: it stays, on
				// the daemon as it was, and says so.
				Update::RestartFailed(error) => {
					if host == LOCAL {
						#[cfg(native)]
						{
							self.out.relaunch = false;
						}
						self.out.toasts.push(Toast {
							level: ToastLevel::Error,
							text:  stencil_i18n::tr!("cli.session_attach.couldn_t_restart_tern")
								.into_owned(),
							sub:   error,
							pane:  None,
						});
					}
				},
				#[cfg(native)]
				Update::Quit => self.hear_quit(host),
				#[cfg(native)]
				Update::Show(what) => self.hear_show(host, what),
				#[cfg(wasm)]
				Update::Quit | Update::Show(_) => {},
				Update::Plugins { catalog, plugin } => self.hear_reload(host, &catalog, &plugin),
				Update::HostSettings { settings, error } => {
					self.hear_host_prefs(host, &settings, error);
				},
				Update::SharedHosts(hosts) => self.hear_shared_hosts(host, hosts),
				Update::BundledFrame { view, packet } => self.hear_bundled_frame(host, view, &packet),
				Update::CapAnswer { ticket, result } => {
					self.plugin.cap_answers.push((host, ticket, result));
					#[cfg(native)]
					self.wakes.publish(super::Capability::Caps);
				},
				Update::PluginAnswer { ticket, result } => {
					super::keep_answer(&mut self.plugin.message_answers, host, ticket, result);
				},
				Update::InputLost => self.out.toasts.push(Toast {
					level: ToastLevel::Error,
					text:  stencil_i18n::tr!("cli.session_attach.input_lost").into_owned(),
					sub:   String::new(),
					pane:  None,
				}),
				Update::UiFrame { pane, packet } => {
					match tern_plugins::replica::Frame::decode(&packet) {
						Ok(frame) => {
							self.apply_ui_frame(tag(pane), frame);
						},
						Err(error) => tracing::warn!(pane,%error,"invalid plugin UI packet"),
					}
				},
				Update::LensView { pane, block, view } => {
					self.hear_lens_view(tag(pane), block, view);
				},
				Update::Effects(json) => self.hear_effects(&json),
				Update::Widgets(json) => self.hear_widgets(host, &json),
				// A pane whose screen has not come yet takes it with its
				// screen.
				Update::Prompt { pane } => {
					if let Some(term) = self.pane_mut(tag(pane)).and_then(|p| p.term.as_mut())
						&& let Some(news) = daemon.take_prompt(pane)
					{
						news.apply(term.screen_mut());
					}
				},
				#[cfg(native)]
				Update::OpenCall { call, request } => {
					self.hear_open_call(host, &daemon, call, &request);
				},
				#[cfg(wasm)]
				Update::OpenCall { .. } => {},
				Update::Tmux { pane, view } => {
					let view = view.map(|v| super::tmux::tagged(host, v));
					self.hear_tmux(&daemon, tag(pane), view, &config);
				},
				// A window showing every window's sessions (a phone) takes
				// the tabs from the window whose session it is.
				Update::TmuxCc { pane, view } if !daemon.shows_every() => {
					changed |= self.hear_tmux_cc(host, tag(pane), view.as_ref());
				},
				Update::TmuxCc { .. } => {},
				Update::SleepState { pane, can_sleep, keep_awake } => {
					self.hear_sleep_state(host, pane, can_sleep, keep_awake);
				},
				// Only the daemon's SleepState changes the checkmark, including
				// when another window or a script was the requester.
				Update::SleepAnswer { pane, error, input } => {
					if let Some(error) = error {
						if !input && let Some(p) = self.pane_mut(tag(pane)).filter(|p| p.waking) {
							p.wake_failed(error);
						} else {
							self.out.toast(Toast {
								level: stencil_kit::ToastLevel::Error,
								text:  error,
								sub:   String::new(),
								pane:  Some(tag(pane)),
							});
						}
					}
				},
				Update::Hibernated {
					pane,
					snapshot,
					title,
					cwd,
					cols,
					rows,
					omp_session_file,
					keep_awake,
					header,
					tail_screen,
					tail_chunks: _,
					mut loaded_chunks,
					wake_error,
					instance,
					history_lines: _,
				} => {
					let id = tag(pane);
					let on_screen = ranks.get(&id).is_some_and(|&at| at < shown);
					self.hear_sleep_state(host, pane, false, keep_awake);
					self.attached.histories.retain(|(pid, ..)| *pid != id);
					let surfaces = self.looks.surfaces;
					let Some(p) = self.pane_mut(id) else {
						continue;
					};
					let mirror_gen = p
						.hibernate_meta
						.as_ref()
						.map_or(1, |m| m.mirror_gen.saturating_add(1));
					loaded_chunks.sort_unstable();
					let meta = HibernatedMeta {
						snapshot,
						mirror_gen,
						title,
						cwd,
						cols,
						rows,
						omp_session_file,
						header,
						tail_screen,
						loaded: loaded_chunks,
						rebuilt: false,
					};
					// Coming into sight rebuilt the terminal before this answer
					// to its sync came. Showing the same, it stays, with its
					// views and their elements.
					let current = p.term.is_some()
						&& p
							.hibernate_meta
							.as_ref()
							.is_some_and(|held| held.rebuilt && held.shows_as(&meta));
					p.instance = instance;
					p.cold_search = None;
					p.hibernated = true;
					p.waking = false;
					p.exited = None;
					p.error = None;
					p.wake_error = None;
					if let Some(error) = wake_error {
						p.wake_failed(error);
					}
					p.pending_chunks.clear();
					if !meta.cwd.is_empty() {
						p.dir.path = PathBuf::from(&meta.cwd);
					}
					if let Some(file) = &meta.omp_session_file {
						p.agent.listed_omp_session = Some(file.clone());
					}
					meta.title.clone_into(&mut p.title);
					p.ended = None;
					p.hibernate_meta = Some(meta);
					if on_screen && current {
						daemon.keep_hibernated_mirror(pane);
						seed(p);
					} else if on_screen {
						let queue = p.wake_queue().clone();
						let meta = p.hibernate_meta.as_ref().expect("set above");
						p.term = Some(hibernated_terminal(
							pane,
							meta,
							&daemon,
							(*config).clone(),
							surfaces,
							&queue,
						));
						seed(p);
					} else {
						p.term = None;
						daemon.unregister_cold_inbox(pane);
						daemon.drop_hibernated_mirror(pane);
					}
				},
				Update::Waking { pane, instance } => {
					if let Some(p) = self.pane_mut(tag(pane)) {
						p.instance = instance;
						p.waking = true;
						p.wake_error = None;
					}
				},
				Update::SurfaceSearch { id, pane, snapshot, hits } => {
					if let Some(p) = self.pane_mut(tag(pane))
						&& p
							.hibernate_meta
							.as_ref()
							.is_some_and(|m| m.snapshot == snapshot)
						&& let Some(search) = &mut p.cold_search
						&& search.generation == id
					{
						search.hits = Some(hits);
					}
				},
				Update::SurfaceChunk { pane, snapshot, chunk, bytes } => {
					let Some(p) = self.pane_mut(tag(pane)) else {
						continue;
					};
					if p
						.hibernate_meta
						.as_ref()
						.is_none_or(|m| m.snapshot != snapshot)
						|| !p.pending_chunks.remove(&chunk)
					{
						continue;
					}
					// Empty: the daemon has no such chunk.
					if bytes.is_empty() {
						continue;
					}
					let Some(decoded) = stencil_term::DecodedChunk::decode(chunk, &bytes) else {
						tracing::warn!(
							host,
							pane,
							chunk,
							"cannot decode a sleeping pane's surface chunk"
						);
						continue;
					};
					if let Some(term) = p.term.as_mut()
						&& let Some(key) = term
							.screen()
							.surfaces()
							.hibernated()
							.map(stencil_term::Surface::key)
					{
						term.screen_mut().splice_surface_chunk(key, decoded);
					}
				},
			}
		}
		// After the updates: a lost host has no screens to give.
		if self.host(host).is_some_and(|h| h.link.attached()) {
			changed |= self.restore_screens(host, &daemon, &config, ranks, shown, restored);
			changed |= self.start_gone(host, &daemon);
		}
		changed | self.hear_host(host)
	}

	/// Host `host`'s daemon went away. This machine's: its panes end here
	/// (↵ restarts one in this process) and new ones run locally. A remote
	/// host's: its panes stay, marked, until a retry reattaches them.
	fn lose_host(&mut self, host: HostId) {
		tracing::info!(host, "daemon detached");
		#[cfg(native)]
		let restarting = host == LOCAL && self.restarting_daemon();
		let Some(h) = self.host_mut(host) else {
			return;
		};
		let local = host == LOCAL;
		h.link.lose(!local);
		#[cfg(native)]
		if restarting {
			h.link.state = hosts::HostState::Reconnecting { attempt: 1, error: String::new() };
		}
		// Asked again from the next daemon (perhaps another build).
		h.prefs = None;
		let name = h.name.clone();
		let address = h.address().to_owned();
		self.attached.presence.remove(&host);
		if local {
			#[cfg(native)]
			if restarting {
				self.drop_terminals(host, "Reconnecting…");
				self.touch();
				return;
			}
			self.power_off = true;
			// A browser tab always attaches as the first window.
			#[cfg(wasm)]
			let redial = Some(Redial { rx: redial(self.wakes.wake.clone()) });
			// One its user stopped stays stopped.
			#[cfg(native)]
			let redial = (!self.daemon_stopped())
				.then(|| redial(self.wakes.wake.clone(), self.window_key.clone()));
			self.attached.redial = redial;
		}
		let error = if local {
			stencil_i18n::tr!("cli.session_attach.the_session_daemon_stopped").into_owned()
		} else {
			stencil_i18n::tr!(
				"cli.session_attach.lost_the_connection_to",
				name = stencil_i18n::Arg::display(&name),
			)
		};
		self.drop_terminals(host, &error);
		// A remote host whose notices are off shows the loss only in its
		// status.
		if !local && !self.host_notices(&address) {
			self.touch();
			return;
		}
		let (text, sub) = if local {
			(
				stencil_i18n::tr!("cli.session_attach.lost_the_session_daemon").into_owned(),
				// A browser tab has no programs of its own to restart.
				if cfg!(wasm) {
					String::from("Reconnecting…")
				} else {
					format!(
						"Reconnecting… · press {} in a pane to restart it here",
						crate::view::keymap::chord_label("enter")
					)
				},
			)
		} else {
			(
				stencil_i18n::tr!("cli.session_attach.lost", name = stencil_i18n::Arg::display(&name)),
				stencil_i18n::tr!("cli.session_attach.its_programs_keep_running_there_retry_from")
					.into_owned(),
			)
		};
		self
			.out
			.toasts
			.push(Toast { level: ToastLevel::Error, text, sub, pane: None });
		self.touch();
	}

	/// Ends the terminals host `host`'s daemon fed, which is gone: `error`
	/// shows in their panes until a daemon sends their screens again
	/// ([`Session::adopt`] takes them for panes without one). A remote host's
	/// stay to be read meanwhile ([`Pane::keep_text`]), but not a plugin
	/// block's: the block goes on showing its last view. Nor does a chat's a
	/// phone had not loaded ([`Pane::unloaded`]): its text was not here. Input
	/// waiting for a remote pane's wake ends too: its text becomes an unsent
	/// draft ([`Pane::keep_lost_draft`]).
	fn drop_terminals(&mut self, host: HostId, error: &str) {
		// Their scrollback and fresh screens went with them.
		self
			.attached
			.histories
			.retain(|(id, ..)| host_of(*id) != host);
		self.attached.resyncs.retain(|id| host_of(*id) != host);
		let clock = self.surface_clock();
		for pane in self.panes.iter_mut().filter(|p| host_of(p.id) == host) {
			pane.drop_terminal(error, clock);
		}
	}

	/// Re-attaches to this machine's daemon once the redial reached one:
	/// its structure and screens (restored ones after a crash) replace what
	/// the lost daemon ran, in place; true when it did.
	fn poll_redial(&mut self) -> bool {
		let Some(redial) = &self.attached.redial else {
			return false;
		};
		#[cfg(native)]
		if redial.awaited {
			return self.poll_awaited();
		}
		let Ok((client, welcome)) = redial.rx.try_recv() else {
			return false;
		};
		self.attached.redial = None;
		self.join_host(LOCAL, client, welcome, true, None);
		self.out.toasts.push(Toast {
			level: ToastLevel::Success,
			text:  stencil_i18n::tr!("cli.session_attach.reconnected").into_owned(),
			sub:   stencil_i18n::tr!("cli.session_attach.the_session_daemon_is_back").into_owned(),
			pane:  None,
		});
		self.touch();
		true
	}

	/// Opens this machine's daemon's sessions once the wait for it reached
	/// it ([`Session::wait_for_daemon`]), or runs this machine's panes in
	/// the window once the wait ran out; true when either happened.
	#[cfg(native)]
	fn poll_awaited(&mut self) -> bool {
		let Some(redial) = &self.attached.redial else {
			return false;
		};
		let reached = match redial.rx.try_recv() {
			Ok(reached) => Some(reached),
			Err(flume::TryRecvError::Disconnected) => None,
			Err(flume::TryRecvError::Empty) => return false,
		};
		self.attached.redial = None;
		match reached {
			Some((client, welcome)) => {
				tracing::info!("session daemon answered");
				self.attach(client, welcome);
				self.out.toasts.push(Toast {
					level: ToastLevel::Success,
					text:  stencil_i18n::tr!("cli.session_attach.the_session_daemon_answered")
						.into_owned(),
					sub:   stencil_i18n::tr!("cli.session_attach.this_window_s_sessions_are_open")
						.into_owned(),
					pane:  None,
				});
			},
			None => self.no_daemon(&stencil_i18n::tr!(
				"cli.session_attach.the_session_daemon_did_not_answer_within",
				value_1 = stencil_i18n::Arg::display(&(AWAIT.as_secs())),
			)),
		}
		self.settle_daemon();
		self.touch();
		true
	}

	/// Starts following who else is attached to host `host`: its client
	/// events, and (from a worker) the clients already there; and where its
	/// panes are (from the same worker: the structure may name where they
	/// were) and their programs move to ([`Session::hear_moved`]).
	fn watch(&mut self, host: HostId) {
		let Some(client) = self.host(host).and_then(|h| h.link.client().cloned()) else {
			return;
		};
		let feed = client.subscribe(
			Events::CLIENT_CONNECTED
				.with(Events::CLIENT_LEFT)
				.with(Events::LAYOUT_CHANGED)
				.with(Events::CWD_CHANGED),
		);
		let me = client.conn_id();
		let listed = self.inspect_later(host, client);
		self.attached.presence.insert(host, Presence {
			feed: Some(feed),
			listed,
			me,
			..Presence::default()
		});
	}

	/// Asks host `host`'s daemon (`client`) what it holds, on a worker:
	/// the answer arrives on the receiver, which closes when there is none.
	fn inspect_later(&self, host: HostId, client: Client) -> Option<Receiver<Inspect>> {
		let (tx, rx) = flume::unbounded();
		let wake = self.wakes.wake.clone();
		let spawned = stencil_thread::Builder::new("tern-presence", stencil_thread::Qos::User).spawn(
			move || {
				if let Ok(inspect) = client.inspect().inspect_err(|error| {
					tracing::warn!(host, error = %error, "cannot inspect daemon");
				}) && tx.send(inspect).is_ok()
				{
					wake.wake();
				}
			},
		);
		if let Err(error) = &spawned {
			tracing::warn!(host, error = %error, "cannot start daemon presence worker");
		}
		spawned.is_ok().then_some(rx)
	}

	/// Asks host `host`'s daemon again where its panes are: its link came
	/// back, and the moves it announced meanwhile were lost.
	fn relist(&mut self, host: HostId) {
		let Some(client) = self.host(host).and_then(|h| h.link.client().cloned()) else {
			return;
		};
		let Some(p) = self.attached.presence.get(&host) else {
			return;
		};
		let sent = p.feed.as_ref().map_or_default(EventFeed::drain);
		self.ask_again(host, sent, |s| s.inspect_later(host, client));
	}

	/// Applies `sent`, the events host `host`'s feed held before its daemon
	/// is asked again where its panes are, then asks (`ask`). The feed
	/// delivers in the daemon's order, and what it held arrived before the
	/// question left, so the answer is newer than all of it (a move buffered
	/// before the link dropped must not outweigh where the pane went
	/// meanwhile); only what the feed tells from now on is newer than the
	/// answer.
	fn ask_again(
		&mut self,
		host: HostId,
		sent: Vec<Event>,
		ask: impl FnOnce(&Self) -> Option<Receiver<Inspect>>,
	) {
		self.hear_events(host, sent);
		let relisted = ask(self);
		if let Some(p) = self.attached.presence.get_mut(&host) {
			p.moved.clear();
			p.sleep_changed.clear();
			p.stale = true;
			p.relisted = relisted;
		}
	}

	/// Says in a toast that the program of pane `id` did not start, and why.
	fn tell_not_started(&mut self, id: u64, why: String) {
		let block = self.pane(id).is_some_and(|p| p.plugin.is_some());
		let what = if block { "block" } else { "shell" };
		self.out.toasts.push(Toast {
			level: ToastLevel::Error,
			text:  stencil_i18n::tr!(
				"cli.session_attach.could_not_start_the",
				what = stencil_i18n::Arg::display(&what),
			),
			sub:   why,
			pane:  Some(id),
		});
	}

	/// A streamed sleep update outranks the inspection already on its way.
	fn hear_sleep_state(&mut self, host: HostId, pane: u64, can_sleep: bool, keep_awake: bool) {
		if let Some(p) = self.attached.presence.get_mut(&host)
			&& (p.listed.is_some() || p.relisted.is_some())
		{
			p.sleep_changed.insert(pane);
		}
		if let Some(p) = self.pane_mut(tagged(host, pane)) {
			p.can_sleep = can_sleep;
			p.keep_awake = keep_awake;
		}
	}

	/// Applies host `host`'s client events, the list of clients once it
	/// arrived, the chat sessions its panes run
	/// ([`Pane::listed_omp_session`](crate::session::Pane::listed_omp_session),
	/// [`Pane::listed_acp_session`](crate::session::Pane::listed_acp_session))
	/// and the directories its panes moved to; true when who is attached or
	/// a pane's directory changed.
	fn hear_host(&mut self, host: HostId) -> bool {
		let Some(p) = self.attached.presence.get(&host) else {
			return false;
		};
		let events = p.feed.as_ref().map_or_default(EventFeed::drain);
		let mut changed = self.hear_events(host, events);
		let Some(p) = self.attached.presence.get_mut(&host) else {
			return changed;
		};
		let listed = answer(&mut p.listed).map(|inspect| {
			let before: Vec<ClientInfo> = std::mem::take(&mut p.peers);
			p.peers = inspect
				.clients
				.into_iter()
				.filter(|c| c.conn != p.me && !p.seen.contains(&c.conn))
				.chain(before)
				.collect();
			p.seen.clear();
			changed = true;
			inspect.panes
		});
		let listed = listed.filter(|_| !p.stale);
		// A re-inspection after the link came back is the newer answer.
		let relisted = answer(&mut p.relisted).map(|inspect| inspect.panes);
		let mut dirs = relisted.or(listed).unwrap_or_default();
		let chats: Vec<_> = dirs
			.iter_mut()
			.map(|d| {
				let sleep = (!p.sleep_changed.contains(&d.pane)).then_some((d.keep_awake, d.can_sleep));
				(tagged(host, d.pane), d.omp_session_file.take(), d.acp_session.take(), sleep)
			})
			.collect();
		// A pane the feed told moved since the question was asked is where
		// the feed said: the daemon only tells moves, in order, so its last
		// one is at least as new as the answer.
		dirs.retain(|d| !p.moved.contains(&d.pane));
		if p.listed.is_none() && p.relisted.is_none() {
			p.moved.clear();
			p.sleep_changed.clear();
		}
		let dirs: Vec<_> = dirs
			.into_iter()
			.map(|d| (tagged(host, d.pane), d.cwd, d.followed))
			.collect();
		for (id, omp, acp, sleep) in chats {
			if let Some(pane) = self.pane_mut(id) {
				pane.agent.listed_omp_session = omp;
				pane.agent.listed_acp_session = acp;
				if let Some((keep_awake, can_sleep)) = sleep {
					changed |= (pane.keep_awake, pane.can_sleep) != (keep_awake, can_sleep);
					pane.keep_awake = keep_awake;
					pane.can_sleep = can_sleep;
				}
			}
		}
		for (pane, cwd, followed) in dirs {
			changed |= self.hear_moved(pane, cwd, followed);
		}
		changed
	}

	/// Applies `events` from host `host`'s feed: who came and left, who
	/// last changed the structure and where panes moved (noted in
	/// [`Presence::moved`] while an inspection is on its way); true when
	/// who is attached or a pane's directory changed.
	fn hear_events(&mut self, host: HostId, events: Vec<Event>) -> bool {
		let Some(p) = self.attached.presence.get_mut(&host) else {
			return false;
		};
		let mut changed = false;
		let mut moved = Vec::new();
		let asking = p.listed.is_some() || p.relisted.is_some();
		for event in events {
			match event {
				Event::CwdChanged { pane, cwd, followed } => {
					if asking {
						p.moved.push(pane);
					}
					moved.push((tagged(host, pane), cwd, followed));
				},
				Event::ClientConnected(info) => {
					p.seen.push(info.conn);
					p.peers.push(info);
					changed = true;
				},
				Event::ClientLeft(info) => {
					p.seen.push(info.conn);
					p.peers.retain(|c| c.conn != info.conn);
					if p.editor == Some(info.conn) {
						p.editor = None;
					}
					changed = true;
				},
				Event::LayoutChanged { by } => {
					changed |= p.editor != Some(by);
					p.editor = Some(by);
				},
				_ => {},
			}
		}
		for (pane, cwd, followed) in moved {
			changed |= self.hear_moved(pane, cwd, followed);
		}
		changed
	}

	/// Pane `id`'s directory as its daemon tells it ([`Event::CwdChanged`],
	/// or an inspection's [`crate::daemon::wire::PaneInfo`] on attaching and
	/// after the link came back): how a pane whose shell reports none (an
	/// agent) follows where its program works, e.g. an omp that resumed a
	/// session in another project, and a pane running tmux where the tmux
	/// pane it shows works (`followed`: tmux keeps its shells' reports to
	/// itself). Otherwise a pane whose shell reported its own (OSC 7, read
	/// here with its host) keeps that, coming back to it from a tmux
	/// directory once the daemon says the pane is there again; true when the
	/// directory changed.
	fn hear_moved(&mut self, id: u64, cwd: String, followed: bool) -> bool {
		if cwd.is_empty() {
			return false;
		}
		let path = PathBuf::from(&cwd);
		let Some(pane) = self.pane(id) else {
			return false;
		};
		let own = pane.term.as_ref().map(stencil_term::Terminal::screen);
		let own_host = own
			.filter(|s| s.cwd() == Some(path.as_path()))
			.and_then(|s| s.cwd_host())
			.filter(|h| !hosts::names_machine_of(&self.hosts, hosts::host_of(id), h))
			.map(str::to_owned);
		let back_to_own = own.and_then(|s| s.cwd()) == Some(path.as_path());
		if pane.dir.path == path || (pane.dir.reported && !followed && !back_to_own) {
			return false;
		}
		let Some(pane) = self.pane_mut(id) else {
			return false;
		};
		tracing::debug!(id, path = %cwd, followed, "pane directory followed its program");
		pane.dir.path = path;
		pane.dir.host = own_host;
		self
			.plugin
			.events
			.push(crate::plugins::Event::Cwd { pane: id, path: cwd });
		true
	}

	/// Counts the tabs of host `host` that another client's structure `s`
	/// adds or changes, for the tab bar to flash.
	fn note_changed_tabs(&mut self, host: HostId, s: &Structure) {
		if s.tabs.is_empty() {
			return;
		}
		let mine = self.structure(host);
		for tab in &s.tabs {
			let same = mine.tabs.iter().find(|t| t.id == tab.id).is_some_and(|t| {
				t.name == tab.name
					&& t.color == tab.color
					&& t.root == tab.root
					&& t.zoomed == tab.zoomed
			});
			if !same {
				*self
					.attached
					.changed
					.entry(tagged(host, tab.id))
					.or_default() += 1;
			}
		}
	}

	/// The others attached to host `host`'s daemon (windows, scripts,
	/// remote clients), in the order they came.
	pub fn peers(&self, host: HostId) -> &[ClientInfo] {
		self
			.attached
			.presence
			.get(&host)
			.map_or_default(|p| p.peers.as_slice())
	}

	/// The peer on host `host` that last changed the structure there.
	pub fn peer_editor(&self, host: HostId) -> Option<u64> {
		self.attached.presence.get(&host).and_then(|p| p.editor)
	}

	/// How often another client changed tab `tab` while this window showed
	/// it (the tab bar flashes it at each change).
	pub fn peer_changes(&self, tab: u64) -> u32 {
		self.attached.changed.get(&tab).copied().unwrap_or(0)
	}

	/// Shows `peer` attached to host `host` (automation: goldens stage
	/// others in the session).
	pub fn stage_peer(&mut self, host: HostId, peer: ClientInfo) {
		let p = self.attached.presence.entry(host).or_default();
		p.peers.retain(|c| c.conn != peer.conn);
		p.peers.push(peer);
		self.touch();
	}

	/// Drops the peers on host `host` that came from `from` (automation);
	/// false when none did.
	pub fn drop_peer(&mut self, host: HostId, from: &str) -> bool {
		let Some(p) = self.attached.presence.get_mut(&host) else {
			return false;
		};
		let before = p.peers.len();
		p.peers
			.retain(|c| c.identity.hops.first().is_none_or(|hop| hop.from != from));
		let dropped = p.peers.len() != before;
		if dropped {
			self.touch();
		}
		dropped
	}

	/// Keeps the window's content `size` (points), its `at` anchor and its
	/// `zoomed` state for the next launch. A maximized window gives the
	/// size and anchor it restores to. True when any changed. A size below the
	/// window's smallest ([`MIN_WINDOW`] unless [`Session::set_min_window`]
	/// says otherwise) is no window's and keeps neither: a minimized window
	/// measures 0×0 (on Windows it also sits far off screen). Nothing is kept
	/// before the view applied the saved structure's
	/// ([`Session::take_open_place`]).
	pub fn set_window_place(
		&mut self,
		size: DSize,
		at: Option<WindowAnchor>,
		zoomed: Option<bool>,
	) -> bool {
		#[expect(
			clippy::cast_possible_truncation,
			clippy::cast_sign_loss,
			reason = "whole points; the window never exceeds `u32`"
		)]
		let size = (size.w.max(0.0).round() as u32, size.h.max(0.0).round() as u32);
		self.attached.geometry.remember(size, at, zoomed)
	}

	/// Keeps whether the window is in full screen for the structure: the next
	/// launch enters it again, from the place [`Session::set_window_place`]
	/// kept. True when that changed; nothing is kept before the view applied
	/// the saved structure's ([`Session::take_open_place`]).
	pub const fn set_window_fullscreen(&mut self, on: bool) -> bool {
		let geometry = &mut self.attached.geometry;
		if geometry.opening() || geometry.full == on {
			return false;
		}
		geometry.full = on;
		true
	}

	/// Where the saved structure opens the window, once: its content size
	/// (points) and its anchor, to apply before the window settles on its
	/// own. No size when the structure kept none or one below
	/// [`MIN_WINDOW`] (an older build saved
	/// one for a window that was minimized): the window opens at its default
	/// size and keeps its own from then on. No corner when the structure kept
	/// none (an older build's): the window opens where the system puts it.
	/// Zoomed when the window was maximized: the view maximizes it there.
	/// Full screen when it was: the view enters it from there.
	pub fn take_open_place(&mut self) -> Place {
		self.attached.geometry.take_open()
	}

	/// Keeps and reopens window sizes down to `min` (points) instead of
	/// [`MIN_WINDOW`]: the quick terminal's card may be smaller than any
	/// window (`view::quick`).
	pub const fn set_min_window(&mut self, min: (u32, u32)) {
		self.attached.geometry.min_size = Some(min);
	}
}

impl Structure {
	/// The native anchor, falling back to screen points for older saves.
	fn window_anchor(&self) -> Option<WindowAnchor> {
		self
			.window_frame_px
			.map(WindowAnchor::WindowsPixels)
			.or_else(|| self.window_at.map(WindowAnchor::ScreenPoints))
	}
}

/// Where the saved structure opens the window
/// ([`Session::take_open_place`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Place {
	/// Its content size in points.
	pub size:   Option<DSize>,
	/// The saved window's anchor.
	pub at:     Option<WindowAnchor>,
	/// It was maximized (zoomed): `size` and `at` are where it restores to.
	pub zoomed: bool,
	/// It was in full screen: `size` and `at` are where it leaves it to.
	pub full:   bool,
}

/// Whether stopping its daemon loses nothing of pane `pane`, whose processes
/// the daemon reported as `process` (`None`: it could not say). It does
/// when the program ended, or nothing runs in front of it: a shell started
/// for its prompt (no command of its own) alone, or an agent between turns
/// whose session the next daemon resumes. An agent's turn counts only from
/// daemons that say whether it works (they report how long it was quiet).
#[cfg(native)]
fn rests(pane: &wire::PaneInfo, process: Option<&wire::ProcessInfo>) -> bool {
	use crate::program::Program;
	if pane.exited.is_some() {
		return true;
	}
	let Some(process) = process else {
		return false;
	};
	let Some(child) = &process.child else {
		return true;
	};
	let Some(front) = &process.foreground else {
		return false;
	};
	if front.pid == child.pid {
		let name = profile::shell_name(&child.name);
		let shell = Program::named(&name) == Program::Shell;
		let command = profile::command_flag(&pane.program);
		return shell && !pane.args.iter().any(|arg| arg == command);
	}
	let agent = Program::of_process(&profile::shell_name(&front.name), &front.argv) == Program::Omp;
	agent && pane.omp_session_file.is_some() && pane.quiet_ms > 0 && !pane.working
}

/// What the inspection on its way on `rx` answered, if it has; `rx` is
/// done (`None`) once it answered or its worker gave up.
fn answer(rx: &mut Option<Receiver<Inspect>>) -> Option<Inspect> {
	let answered = rx.as_ref()?.try_recv();
	match answered {
		Err(flume::TryRecvError::Empty) => None,
		Ok(inspect) => {
			*rx = None;
			Some(inspect)
		},
		Err(flume::TryRecvError::Disconnected) => {
			*rx = None;
			None
		},
	}
}

/// Brings browser block tabs `mine` to `theirs`, what another window saved:
/// the tabs it opened, closed or moved and the one it shows, each tab's
/// zoom, and a tab's address and store only where that window sent it
/// somewhere since (an address, another website data store). Where that
/// window's page went on its own (redirects, form posts, links clicked in
/// it) stays that window's: each window's web view keeps its own cookies,
/// and loading the other's address here would fight it (a consent page one
/// window keeps landing on, a POST endpoint fetched again).
fn follow_tabs(mine: &mut Tabs, theirs: &Tabs) {
	let list = theirs
		.iter()
		.map(|(key, their)| {
			let page = match mine.get(key) {
				Some(page) if their.sent <= page.sent => Page { zoom: their.zoom, ..page.clone() },
				_ => their.clone(),
			};
			(key, page)
		})
		.collect();
	if let Some(followed) = Tabs::from_list(list, theirs.shown_key()) {
		*mine = followed;
	}
}

/// Pane `saved` of host `host` as this window shows it after an adopt:
/// the pane it showed already (taken out of `old`) brought up to date,
/// else a new one from what was saved, with the screen `daemon` sent for
/// its program (`config` its settings).
fn restore_pane(
	host: HostId,
	saved: SavedPane,
	old: &mut Vec<Pane>,
	daemon: &Client,
	config: &stencil_term::Config,
) -> Pane {
	let id = tagged(host, saved.id);
	let found = old.iter().position(|p| p.id == id);
	let mut pane = match found {
		None => saved.pane(host, id),
		// It turned from a file block into the file's viewer or page (never
		// over text typed here since), or from the page back into its source;
		// a viewer never turns back under its block's id.
		Some(at)
			if match (old[at].file(), &saved.file) {
				(Some(block), None) => !block.dirty,
				(None, Some(_)) => old[at].page().is_some(),
				_ => false,
			} =>
		{
			old.swap_remove(at);
			saved.pane(host, id)
		},
		Some(at) => {
			let mut pane = old.swap_remove(at);
			// Another window opened, closed, moved or showed its browser
			// block's tabs: this one follows.
			if let Some(url) = &saved.browser
				&& let Some(tabs) = pane.tabs_mut()
			{
				follow_tabs(tabs, &saved.web_tabs(url));
			}
			// Another window's file block now shows another file.
			if let (Some(block), Some(file)) = (pane.file_mut(), saved.file) {
				block.follow(host, &file);
			}
			// Another window sorted it differently.
			if let (Some(block), Some(procs)) = (pane.procs_mut(), saved.procs) {
				*block = procs;
			}
			// Another window's git block went to another repository.
			if let (Some(block), Some(git)) = (pane.git_mut(), saved.git) {
				*block = git;
			}
			// Another window switched areas or reopened it; how this
			// window started it stays.
			if let (Some(block), Some(sqlite)) = (pane.sqlite_mut(), saved.sqlite) {
				let start = block.start;
				*block = sqlite;
				block.start = start;
			}
			// Another window saved it under another name or chose
			// another interpreter or sheet.
			if let (Some(block), Some(notebook)) = (pane.notebook_mut(), saved.notebook) {
				*block = notebook;
			}
			// Another window switched its view, hid done cards or
			// pointed it at another file.
			if let (Some(block), Some(board)) = (pane.board_mut(), saved.board) {
				*block = board;
			}
			// Another window chose another display or mode.
			if let (Some(block), Some(screen)) = (pane.screen_mut(), saved.screen) {
				*block = screen;
			}
			// Another window finished recording, recorded again or
			// inverted it.
			if let (Some(block), Some(profiler)) = (pane.profile_mut(), saved.profiler) {
				*block = profiler;
			}
			// Another window moved its disassembler view or toggled panels.
			if let (Some(block), Some(disasm)) = (pane.disasm_mut(), saved.disasm) {
				*block = disasm;
			}
			// Another window navigated its Files block or changed its view.
			if let Some(explorer) = saved.explorer
				&& pane.is_explorer()
			{
				let dir = explorer.dir.clone();
				if let Some(block) = pane.explorer_mut() {
					*block = explorer;
				}
				pane.dir.path = dir;
			}
			// Another window went to another page of its GitHub block.
			if let (Some(block), Some(github)) = (pane.github_mut(), saved.github) {
				*block = github;
			}
			// Another window looked elsewhere: where this one's view
			// looks stays its own until it moves.
			if let (Some(block), Some(canvas)) = (pane.canvas_mut(), saved.canvas) {
				block.canvas = canvas.canvas;
			}
			pane
		},
	};
	if saved.restored {
		// Restored after the daemon crashed: a login shell runs
		// there now, and ↵ after it exits restarts that.
		pane.agent.command = None;
		pane.agent.no_agent = false;
	}
	pane.note = saved.note;
	pane.end_on_success = saved.end_on_success;
	if saved.plugin.is_some() {
		pane.plugin = saved.plugin;
	}
	if pane.term.is_none() && pane.body.is_program() {
		// New here, or back after its host was lost.
		if let Some(taken) = daemon.take_terminal_meta(saved.id, config.clone()) {
			install_taken_terminal(&mut pane, taken, daemon, None);
		}
	}
	pane
}

/// What pane `saved` is, for the note that its restore was skipped: its
/// kind with its address, file, repository or directory.
fn saved_label(saved: &SavedPane) -> String {
	if let Some(url) = &saved.browser {
		return stencil_i18n::tr!(
			"cli.session_attach.browser_block",
			url = stencil_i18n::Arg::display(&url),
		);
	}
	if let Some(file) = &saved.file {
		return stencil_i18n::tr!(
			"cli.session_attach.file_block",
			value_1 = stencil_i18n::Arg::display(&file.path),
		);
	}
	if let Some(git) = &saved.git {
		return stencil_i18n::tr!(
			"cli.session_attach.git_block",
			value_1 = stencil_i18n::Arg::display(&(git.root.display())),
		);
	}
	let kind = if saved.plugin.is_some() {
		"Plugin block"
	} else if saved.procs.is_some() {
		"Task manager block"
	} else if saved.sqlite.is_some() {
		"SQLite block"
	} else if saved.notebook.is_some() {
		"Notebook block"
	} else if saved.board.is_some() {
		"Board block"
	} else if saved.canvas.is_some() {
		"Canvas block"
	} else if saved.screen.is_some() {
		"Screen block"
	} else if saved.profiler.is_some() {
		"Profile block"
	} else if saved.disasm.is_some() {
		"Disassembler block"
	} else if saved.explorer.is_some() {
		"Files block"
	} else if saved.github.is_some() {
		"GitHub block"
	} else if saved.carly {
		"Carly block"
	} else if saved.chooser {
		"Block chooser"
	} else if saved.no_agent {
		"Terminal block"
	} else if saved.command.is_some() {
		"Agent block"
	} else {
		"Shell block"
	};
	stencil_i18n::tr!(
		"cli.session_attach.in",
		kind = stencil_i18n::Arg::display(&kind),
		value_2 = stencil_i18n::Arg::display(&(saved.cwd.display())),
	)
}

impl Session {
	/// Host `id`'s daemon client, for pane `id` (tagged).
	pub(super) fn client_of(&self, id: u64) -> Option<&Client> {
		self.host(host_of(id)).and_then(|h| h.link.client())
	}

	/// Whether pane `id`'s program waits for a password; `None` while that is
	/// unknown: the link to its daemon dropped, which has yet to say so again.
	#[cfg(native)]
	pub(super) fn password_input(&self, id: u64) -> Option<bool> {
		let Some(pane) = self.pane(id).filter(|p| p.exited.is_none()) else {
			return Some(false);
		};
		let said = self.client_of(id).map(|c| c.password_input(native(id)));
		match (&pane.term, said) {
			(Some(term), Some(said)) if term.is_remote() => said,
			(Some(term), _) => Some(term.password_input()),
			// Its screen is still to come.
			(None, Some(said)) => said.filter(|on| !on),
			// Its program runs on where the link led.
			(None, None) => {
				let runs = host_of(id) != LOCAL || self.redialling(id) || self.restarting_daemon();
				(!runs).then_some(false)
			},
		}
	}

	/// The live local PTY child for `pane`, not its foreground command.
	/// A window's daemon confirms it in the pane stream; inspection never
	/// asks the daemon or looks up an OS process.
	#[cfg(native)]
	pub(crate) fn local_child_pid(&self, pane: &Pane) -> Option<u32> {
		if !super::hosts::on_this_machine(host_of(pane.id))
			|| !pane.body.is_program()
			|| pane.plugin.is_some()
			|| pane.exited.is_some()
			|| pane.hibernated
		{
			return None;
		}
		pane
			.term
			.as_ref()
			.and_then(|term| term.child_pid())
			.or_else(|| self.client_of(pane.id)?.local_child_pid(native(pane.id)))
	}

	/// A browser window has no local PTY.
	#[cfg(wasm)]
	pub(crate) const fn local_child_pid(&self, _pane: &Pane) -> Option<u32> {
		None
	}

	/// The program in front of `pane`'s terminal, looked up past a shell
	/// waiting on it: as its daemon last said, or read here for a pane this
	/// window runs itself. `None` when it cannot be told, for a block
	/// without a program, and once its program exited.
	pub(crate) fn foreground_program(&self, pane: &Pane) -> Option<String> {
		if !pane.body.is_program() || pane.plugin.is_some() || pane.exited.is_some() {
			return None;
		}
		if let Some(client) = self.client_of(pane.id) {
			return client.foreground(native(pane.id));
		}
		#[cfg(native)]
		return pane
			.term
			.as_ref()
			.and_then(crate::daemon::process::foreground);
		#[cfg(wasm)]
		None
	}

	/// Whether this window can offer the pane's daemon-backed sleep commands.
	pub fn sleep_commands(&self, pane: &Pane) -> bool {
		(pane.can_sleep || pane.hibernated)
			&& pane.body.is_program()
			&& pane.plugin.is_none()
			&& pane.exited.is_none()
			&& self.client_of(pane.id).is_some_and(Client::hibernates)
	}

	/// Puts pane `id` to sleep ([`Client::hibernate`]): its daemon stops its
	/// program and answers [`Update::Hibernated`]. Nothing for a pane no
	/// daemon runs or one that sleeps already.
	pub fn hibernate_pane(&mut self, id: u64) {
		if self
			.pane(id)
			.is_none_or(|p| p.hibernated || !self.sleep_commands(p))
		{
			return;
		}
		if let Some(client) = self.client_of(id) {
			client.hibernate(native(id));
		}
	}

	/// Wakes sleeping pane `id` ([`Client::wake`]); its live screen follows.
	/// Nothing while it already wakes.
	pub fn wake_pane(&mut self, id: u64) {
		let Some(client) = self.client_of(id).cloned() else {
			return;
		};
		let Some(pane) = self
			.pane_mut(id)
			.filter(|p| p.hibernated && !p.waking && !p.restarting)
		else {
			return;
		};
		if client.wake(native(id)) {
			pane.waking = true;
			pane.wake_error = None;
		}
	}

	/// Queues `input` for pane `id` and wakes it when sleeping; returns `false`
	/// when the pane no longer exists.
	pub(crate) fn wake_with(&mut self, id: u64, input: super::WakeInput) -> bool {
		let Some(pane) = self.pane_mut(id) else {
			return false;
		};
		pane.wake_queue().push(input);
		self.wake_pane(id);
		true
	}

	/// Pins pane `id` awake (`on`) or lets its daemon put it to sleep again
	/// ([`Client::set_keep_awake`]).
	pub fn set_keep_awake(&mut self, id: u64, on: bool) {
		let Some(client) = self.client_of(id).cloned() else {
			return;
		};
		if self
			.pane(id)
			.is_some_and(|p| p.can_sleep && self.sleep_commands(p))
		{
			client.set_keep_awake(native(id), on);
		}
	}

	/// Asks for cold chunk `chunk` of sleeping pane `id`'s surface
	/// ([`Client::surface_chunk`]), once until it came
	/// ([`Update::SurfaceChunk`]).
	pub fn request_surface_chunk(&mut self, id: u64, chunk: u32) {
		let Some(client) = self.client_of(id).cloned() else {
			return;
		};
		if let Some(p) = self.pane_mut(id)
			&& let Some(meta) = &p.hibernate_meta
			&& !p.pending_chunks.contains(&chunk)
			&& client.surface_chunk(native(id), meta.snapshot, chunk)
		{
			p.pending_chunks.insert(chunk);
		}
	}

	/// Drops sleeping pane `id`'s terminal, out of sight now, and its
	/// mirror ([`Client::drop_hibernated_mirror`]); what its daemon showed of
	/// it stays to rebuild it ([`Self::hydrate_hibernated_pane`]).
	pub fn evict_hibernated_pane(&mut self, id: u64) {
		let Some(client) = self.client_of(id).cloned() else {
			return;
		};
		let Some(pane) = self.pane_mut(id).filter(|p| p.hibernated) else {
			return;
		};
		pane.term = None;
		pane.ended = None;
		pane.pending_chunks.clear();
		self.attached.histories.retain(|(pid, ..)| *pid != id);
		client.unregister_cold_inbox(native(id));
		client.drop_hibernated_mirror(native(id));
	}

	/// Rebuilds sleeping pane `id`'s terminal, back in sight, from what its
	/// daemon showed of it. Without that, the pane being on screen has the
	/// window sync it again ([`Client::prioritize`]), which brings it.
	pub fn hydrate_hibernated_pane(&mut self, id: u64) {
		let Some(client) = self.client_of(id).cloned() else {
			return;
		};
		let surfaces = self.looks.surfaces;
		let Some(config) = self
			.hosts
			.iter_mut()
			.find(|h| h.id == host_of(id))
			.map(|h| h.mirror_config(&self.looks.theme, self.looks.scrollback))
		else {
			return;
		};
		let Some(pane) = self
			.pane_mut(id)
			.filter(|p| p.hibernated && p.term.is_none())
		else {
			return;
		};
		if pane
			.hibernate_meta
			.as_ref()
			.is_none_or(|m| m.tail_screen.is_empty() && m.header.is_empty())
		{
			return;
		}
		let queue = pane.wake_queue().clone();
		let meta = pane.hibernate_meta.as_mut().expect("checked above");
		meta.rebuilt = true;
		pane.term =
			Some(hibernated_terminal(native(id), meta, &client, (*config).clone(), surfaces, &queue));
		seed(pane);
	}

	/// Tells sleeping pane `id`'s daemon the size the window gives it
	/// ([`Client::resize`]), without waking it.
	pub fn resize_hibernated(&self, id: u64, cols: u16, rows: u16, width: u16, height: u16) {
		if let Some(client) = self.client_of(id) {
			client.resize(native(id), cols, rows, width, height);
		}
	}

	/// Starts a Find pass over just the sleeping pane's unloaded chunks.
	pub fn search_hibernated_surface(&mut self, id: u64, generation: u64, query: &str) {
		if self.pane(id).is_none_or(|p| !p.hibernated) {
			return;
		}
		let Some(client) = self.client_of(id).cloned() else {
			return;
		};
		let Some(pane) = self.pane_mut(id) else {
			return;
		};
		pane.cold_search = None;
		if !query.is_empty()
			&& let Some(meta) = &pane.hibernate_meta
			&& let Some(paged) = pane
				.term
				.as_ref()
				.and_then(|t| t.screen().surfaces().hibernated()?.paged())
			&& paged.loaded.len() < paged.chunks.len()
			&& client.surface_search(
				generation,
				native(id),
				meta.snapshot,
				query,
				false,
				paged.loaded.iter().copied().collect(),
			) {
			pane.cold_search = Some(super::ColdSearch { generation, hits: None });
		}
	}
}

/// The link of a sleeping pane's terminal ([`hibernated_terminal`]): what is
/// typed or pasted goes to its daemon, which wakes the pane with it and
/// hands it to the program once awake; a size reflows it there without
/// waking it. No program runs behind it to exit.
struct Asleep {
	/// Keys following local edits must follow them on the wire as well.
	input:  super::WakeQueue,
	/// The pane (the daemon's id).
	pane:   u64,
	/// Its daemon.
	client: Client,
}

impl stencil_term::Link for Asleep {
	fn write(&mut self, bytes: &[u8]) {
		if self.input.pending() {
			let request = !self.input.restarting() && !self.input.forwarding();
			self.input.push(super::WakeInput::Bytes(bytes.to_vec()));
			if request {
				self.client.wake(self.pane);
			}
		} else {
			self.client.asleep_input(self.pane, bytes);
		}
	}

	fn resize(&mut self, cols: u16, rows: u16, width: u16, height: u16) {
		self.client.resize(self.pane, cols, rows, width, height);
	}

	fn paste(&mut self, text: &str, flavors: Vec<(String, Vec<u8>)>) {
		if self.input.pending() {
			self
				.input
				.push(super::WakeInput::Paste(text.to_owned(), flavors));
			if !self.input.restarting() {
				self.client.wake(self.pane);
			}
		} else {
			self.client.asleep_paste(self.pane, text, flavors);
		}
	}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	/// Clearing asks a program; asleep, none runs: the pane wakes, so the
	/// next Clear reaches it.
	fn clear(&mut self) {
		self.client.wake(self.pane);
	}

	fn holds_input(&self) -> bool {
		self.client.holds_input()
	}

	fn want_blobs(&mut self, ids: Vec<String>) {
		self.client.want_blobs(self.pane, ids);
	}
}

/// Installs a live mirror taken from a daemon onto `pane`, clearing any
/// hibernated/waking state and resolving an atomic restart only when its
/// request id matches.
fn install_taken_terminal(
	pane: &mut Pane,
	mut taken: crate::daemon::client::TakenTerminal,
	daemon: &Client,
	histories: Option<&mut VecDeque<(u64, u64, Bytes)>>,
) {
	let was_restarting =
		pane.restarting && (pane.restart_id.is_none() || pane.restart_id == Some(taken.restart_id));
	if was_restarting {
		pane.reset_for_restart();
	} else {
		pane.wake_error = None;
	}
	pane.instance = taken.instance;
	if taken.term.exit_status().is_none() {
		// Restarted elsewhere: it runs.
		pane.exited = None;
		pane.ended = None;
	}
	if let Some(histories) = histories {
		histories.retain(|(id, inst, _)| *id != pane.id || *inst == taken.instance);
	}
	daemon.unregister_cold_inbox(native(pane.id));
	pane.install_mirror(taken.term);
	pane.error = None;
	// Awake again; what was typed or clicked asleep stays for its
	// live surface to replay.
	pane.hibernated = false;
	pane.waking = false;
	pane.pending_chunks.clear();
	pane.hibernate_meta = None;
	pane.cold_search = None;
	seed(pane);
}

/// Sleeping pane `pane`'s (the daemon's id) terminal, from what its daemon
/// showed of it: its frozen screen (a blank one of its size when that does
/// not read), with its frozen surface and the chunks that came with it. This
/// runs as the pane comes into sight, so the images it and chunks spliced in
/// later name are read from the cache by its parser, not here.
fn hibernated_terminal(
	pane: u64,
	meta: &HibernatedMeta,
	client: &Client,
	config: stencil_term::Config,
	surfaces: stencil_term::SurfaceEnv,
	input: &super::WakeQueue,
) -> stencil_term::Terminal {
	let config = stencil_term::Config { defer_blobs: true, ..config };
	let mut screen = stencil_term::Screen::restore(&meta.tail_screen, config.clone())
		.unwrap_or_else(|_| stencil_term::Screen::with_config(meta.cols, meta.rows, config));
	screen.set_surface_env(surfaces);
	if !meta.header.is_empty() {
		if let Some(header) = stencil_term::FrozenSurfaceHeader::decode(&meta.header) {
			screen.index_hibernated_surface(&header, &meta.loaded);
			input.restore(&mut screen);
		} else {
			tracing::warn!(pane, "cannot decode a sleeping pane's surface header");
		}
	}
	let inbox = stencil_term::Inbox::new();
	client.register_cold_inbox(pane, &inbox);
	let mut term = stencil_term::Terminal::remote(
		screen,
		Asleep { pane, client: client.clone(), input: input.clone() },
		&inbox,
	);
	term.set_local_navigation(true);
	term
}

/// Seeds pane `pane`'s caption, directory and progress from the screen it
/// took from its daemon: a restored screen keeps its program's last title and
/// the progress and status it reported, which omp sends only as a turn starts
/// or ends, so an agent this window attaches to mid-turn reads as it said.
/// A plugin block's screen keeps its surfaces with program surfaces off: it
/// draws nothing else.
fn seed(pane: &mut Pane) {
	if pane.plugin.is_some()
		&& let Some(term) = pane.term.as_mut()
	{
		term.screen_mut().set_block_surfaces(true);
	}
	if let Some(screen) = pane.term.as_ref().map(stencil_term::Terminal::screen) {
		screen.title().clone_into(&mut pane.title);
		// A TUI can replace its title with the conversation topic. Restore
		// the command without replaying start hooks or restarting its clock.
		if let Some(line) = screen.command_line() {
			if pane
				.commands
				.running
				.as_ref()
				.is_none_or(|run| run.line != line)
			{
				pane.commands.running = Some(super::Running {
					line:    line.to_owned(),
					started: stencil_time::clock::instant(),
				});
			}
		} else if !screen.command_running() {
			pane.commands.running = None;
		}
		if let Some(cwd) = screen.cwd() {
			pane.dir.path = cwd.to_path_buf();
		}
		pane.signals.progress = screen.progress();
		pane.commands.reports |= pane.signals.progress.is_some() || !screen.status().is_empty();
	}
}

/// Redials this machine's daemon on a worker, from [`REDIAL_FIRST`] apart
/// doubling to [`REDIAL_MOST`], until one answers; after the first miss it
/// starts one (which restores the state the lost one saved). The client
/// (window key `window`, taken as it is) and welcome arrive on the
/// receiver, with `wake`.
#[cfg(native)]
fn redial(wake: Wake, window: String) -> Redial {
	redial_with(
		wake,
		move || Client::connect_running(&window, Attach::Restore),
		|| relaunch(crate::daemon::held(), Client::launch),
		None,
	)
}

/// Starts this machine's daemon again with `launch` after a redial missed
/// it, unless its sessions are `held` ([`crate::daemon::held`]): its user
/// stopped them, and only opening Tern brings them back.
#[cfg(native)]
fn relaunch(held: bool, launch: impl FnOnce() -> Result<(), String>) {
	if held {
		tracing::info!("sessions are held: not relaunching the session daemon");
		return;
	}
	if let Err(error) = launch() {
		tracing::warn!(error = %error, "cannot relaunch session daemon");
	}
}

/// [`redial`] through `dial`, starting the daemon with `launch` after the
/// first miss that no daemon held the socket for (one that left the hello
/// unanswered will answer: another would only wait for it), giving up once
/// `until` passed: the receiver then closes. A window closed for good
/// meanwhile ([`Redial::closed`]) says so at the daemon reached and leaves
/// it, and the worker ends.
#[cfg(native)]
fn redial_with(
	wake: Wake,
	mut dial: impl FnMut() -> Result<(Client, Welcome), ConnectError> + Send + 'static,
	launch: impl FnOnce() + Send + 'static,
	until: Option<Instant>,
) -> Redial {
	let (tx, rx) = flume::unbounded();
	let closed = Arc::new(Mutex::new(false));
	let closing = Arc::clone(&closed);
	let spawned = stencil_thread::Builder::new("tern-daemon-redial", stencil_thread::Qos::User)
		.spawn(move || {
			let mut delay = REDIAL_FIRST;
			let mut launch = Some(launch);
			loop {
				thread::sleep(delay);
				let span = tracing::debug_span!("daemon_redial_handshake").entered();
				let result = dial();
				drop(span);
				match result {
					Ok((client, welcome)) => {
						let window_closed = closing.lock();
						if *window_closed {
							tracing::info!("window closed for good while its daemon was away");
							client.close_window();
							client.detach();
							return;
						}
						match tx.send((client, welcome)) {
							Ok(()) => {
								drop(window_closed);
								wake.wake();
							},
							// The window is gone (it quit, keeping its
							// sessions).
							Err(flume::SendError((client, _))) => client.detach(),
						}
						return;
					},
					Err(ConnectError::Silent) => {},
					Err(_) => {
						if let Some(launch) = launch.take() {
							launch();
						}
					},
				}
				if until.is_some_and(|until| Instant::now() >= until) {
					tracing::warn!("session daemon did not answer; no longer waiting for it");
					drop(tx);
					wake.wake();
					return;
				}
				tracing::debug!(elapsed = ?delay, "daemon reconnect retry scheduled");
				delay = (delay * 2).min(REDIAL_MOST);
			}
		});
	if let Err(error) = spawned {
		tracing::warn!(error = %error, "cannot start daemon reconnect worker");
	}
	Redial { rx, closed, awaited: false }
}

#[cfg(test)]
pub(super) mod tests;
