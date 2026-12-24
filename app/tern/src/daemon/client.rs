//! A window's side of the daemon (see the [module docs](super)), and a
//! script's.
//!
//! The connection, the handshake, pulling each pane's screen and scrollback
//! in the order the window shows them ([`Client::prioritize`], `pull`) from
//! a daemon that lets it ([`wire::PULL_LEVEL`]; older ones send every
//! screen at the handshake), a reader feeding output into the panes'
//! [`Inbox`]es, and the [`Link`] each remote [`Terminal`] writes through.
//! The same client asks the daemon questions
//! ([`Client::inspect`], [`Client::process`], [`Client::capture`],
//! [`Client::wait`]), types into panes ([`Client::key`], [`Client::mouse`],
//! [`Client::paste`]) and follows its events ([`Client::subscribe`]); a
//! script connects as [`ClientKind::Cli`] ([`Client::connect_as`]) and gets
//! no screens or output.
//!
//! One [`Client`] type serves both kinds of daemon: the user's own over its
//! Unix socket or named pipe ([`Client::connect_to`]) and one on another
//! machine through
//! `tern remote serve` ([`super::remote::connect`]), whose link reconnects
//! by itself and reports how it is doing as [`Update::Link`].

use std::{
	collections::VecDeque,
	io,
	path::Path,
	sync::{
		Arc, Weak,
		atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering},
	},
	time::Duration,
};
#[cfg(native)]
use std::{thread, time::Instant};

use bytes::Bytes;
use flume::{Receiver, RecvTimeoutError, Sender};
use parking_lot::Mutex;
use stencil_files::proto as fs;
#[cfg(target_os = "macos")]
use stencil_os::user::Env;
#[cfg(target_os = "macos")]
use stencil_platform::AgentError;
use stencil_screen::{Mirror, proto as screen};
use stencil_term::{
	CaptureFormat, Config, Inbox, Link, Mods, MouseAction, MouseButton, PromptConfig, RelayedBlob,
	RelayedImage, Screen, Sight, Terminal,
};

#[cfg(unix)]
use super::identity::PANE_SOCKET_ENV;
#[cfg(native)]
use super::transport::{self, Stream};
pub use super::wire::Depth;
#[cfg(native)]
use super::wire::Handover;
#[cfg(native)]
use super::wire::{ClientKind, DecodeError};
use super::{
	identity::Identity,
	looks::Looks,
	omp::OmpFailure,
	wire::{
		self, Event, Events, Inspect, ProcessInfo, PushGrant, Reply, Request, Spawn, Summary, Until,
	},
};
#[cfg(native)]
use crate::settings::RemoteLocalhost;
use crate::{
	browse::Entry,
	limits::Room,
	view::services::{Capability, CapabilityBus},
};

mod fs_session;
mod git_link;
#[cfg(native)]
mod launch;
mod listing;
mod notebook_session;
mod omp_session;
mod procs_session;
mod profile_session;
mod pull;
mod screen_session;
mod shared;
mod socket;
mod sqlite_session;

pub use fs_session::FsSession;
use fs_session::Tree;
use git_link::GitLine;
pub use git_link::{GitLink, GitSession};
#[cfg(native)]
pub(super) use launch::*;
use listing::Listed;
pub use listing::Listing;
use notebook_session::NotebookTrack;
pub use notebook_session::{HostKernel, NotebookSession};
use omp_session::OmpInbox;
pub use omp_session::OmpSession;
use procs_session::Sampled;
pub use procs_session::{LoadSession, ProcsSession, VitalsSession};
use profile_session::Followed;
pub use profile_session::ProfileSession;
pub use screen_session::ScreenSession;
use screen_session::Shown;
pub(super) use shared::Shared;
use shared::{Delivery, Offer, PaneLink, Pending};
pub(super) use socket::*;
pub use sqlite_session::SqliteSession;
use sqlite_session::SqliteTrack;

/// How long the handshake may take before the window gives up on the
/// daemon.
#[cfg(native)]
const HANDSHAKE: Duration = Duration::from_secs(2);
/// As with the pull scheduler, leave room for the focused pane to come
/// in while another restores, without queuing a whole session on the pool.
#[cfg(native)]
const RESTORE_JOBS: usize = 2;

/// How long a freshly started daemon gets to open its socket: well past
/// what it takes, as a computer under full load holds it back for seconds.
#[cfg(native)]
const STARTUP: Duration = Duration::from_secs(5);
/// How long a daemon being replaced gets to stop: after SIGTERM, and again
/// after SIGKILL, or after `TerminateProcess` ([`Client::replace`]), or
/// after [`Request::Stop`] ([`Client::restart_local`]). A daemon stopping
/// saves its state whole first (every pane's screen and newest scrollback,
/// tens of MB written and synced to disk) and lets go of its socket's lock
/// only then; on Windows it also closes each pane's pseudoconsole, which
/// waits for its console host and the programs in it to end.
#[cfg(native)]
const STOP: Duration = Duration::from_secs(10);
/// How long a daemon upgrading in place gets to hand everything over and
/// its new image to take it ([`Client::restart_local`]): every scrollback
/// goes through a file both ways.
#[cfg(native)]
const UPGRADE: Duration = Duration::from_secs(10);
/// How long a daemon handing itself on gets to start its successor, which
/// launchd may hold back, and pass it everything
/// ([`Handover::Successor`]; the daemon's own waits add up to less).
#[cfg(native)]
const HAND_ON: Duration = Duration::from_secs(30);
/// How long the daemon gets to answer a question ([`Client::inspect`],
/// [`Client::process`], [`Client::capture`]).
const QUERY: Duration = Duration::from_secs(10);
/// How long a daemon may take to save a pane ([`Client::pane_save`]): its
/// whole scrollback, over a network link too.
const SAVE_WAIT: Duration = Duration::from_mins(1);

/// A pane as its daemon keeps it ([`Client::pane_save`]).
#[derive(Debug)]
pub struct SavedPane {
	/// Its grid.
	pub cols:      u16,
	/// Its rows.
	pub rows:      u16,
	/// Its program's exit status, if it exited.
	pub exited:    Option<i32>,
	/// It stays after its program exits.
	pub keep_open: bool,
	/// Its screen (`stencil_term::Screen::save`).
	pub screen:    Bytes,
	/// Its whole scrollback (`stencil_term::Screen::save_history`).
	pub history:   Bytes,
}

/// A pane's recording as the window last heard of it
/// ([`Client::recording`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recording {
	/// Where it is.
	pub phase:   wire::RecordPhase,
	/// Its length now, paused time left out: it grows while
	/// [`wire::RecordPhase::Recording`], without the daemon saying so again.
	pub elapsed: Duration,
}

/// A recording that ended ([`Client::take_recorded`]): stopped by this
/// window, or started by it and ended by its pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded {
	/// The pane.
	pub pane: u64,
	/// The clip (gzipped `.ompcast` v2 JSON lines, as live.omp.sh takes
	/// it), or why there is none.
	pub cast: Result<Bytes, String>,
}

/// How long a restarting daemon gets to see the windows it told leave
/// ([`wire::RESTART_WAIT`] at most) and hand itself over, on macOS to a
/// new process first ([`Client::restart`]).
#[cfg(native)]
const RESTART: Duration =
	Duration::from_secs(wire::RESTART_WAIT.as_secs() + HAND_ON.as_secs() + UPGRADE.as_secs());
/// How long the daemon gets to write one [`Client::put`] chunk (a slow
/// disk, a crowded relay).
const PUT_WAIT: Duration = Duration::from_secs(60);

/// Whether a daemon of protocol level `version` on this machine becomes
/// another build in place, keeping every program running
/// ([`Request::Upgrade`]; Unix only: Windows has no `exec`).
#[cfg(native)]
pub const fn upgrades_in_place(version: u32) -> bool {
	cfg!(unix) && version >= wire::HANDOFF
}

/// Whether a daemon of protocol level `version` on this machine hands every
/// program to a new daemon process of another build.
///
/// That is [`Handover::Successor`]; Unix only: a Windows daemon cannot pass
/// its pseudoconsoles on.
#[cfg(native)]
pub const fn hands_on(version: u32) -> bool {
	cfg!(unix) && version >= wire::SUCCESSOR
}

/// Reads `source` into `buf` until it is full or the source ends; how much
/// was read.
fn fill(source: &mut impl io::Read, buf: &mut [u8]) -> io::Result<usize> {
	let mut filled = 0;
	while filled < buf.len() {
		match source.read(&mut buf[filled..]) {
			Ok(0) => break,
			Ok(n) => filled += n,
			Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
			Err(error) => return Err(error),
		}
	}
	Ok(filled)
}

/// How [`Client::restart_local`] restarted the daemon.
#[cfg(native)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restart {
	/// It became this build, in place or in a new process: every program
	/// runs on.
	HandedOver,
	/// It stopped and this build's daemon restored what it saved: the
	/// programs started again (agent panes resuming their omp sessions,
	/// agents and editors running again, the rest as shells).
	Restored,
}

/// What [`Client::restart_local`] may do to the programs the daemon runs:
/// the consent its caller has from its user.
#[cfg(native)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Programs {
	/// Keep them running: the daemon becomes this build keeping them
	/// (`Client::keep_programs`), or else runs on unchanged
	/// ([`RestartError::Kept`]). What a restart whose user was told
	/// everything keeps running, or was told nothing, does.
	Keep,
	/// End them if it must: kept where they can be, else the daemon stops
	/// and this build's restores what it saved. Its user was told they end,
	/// or nothing would be lost.
	MayEnd,
	/// End them: the daemon stops and this build's restores what it saved,
	/// a new process (macOS: renewing the code identity privacy holds
	/// against its programs, which keep that of the process that started
	/// them however it is handed on).
	End,
}

/// Why [`Client::restart_local`] did not restart the daemon.
#[cfg(native)]
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RestartError {
	/// It could not become this build keeping its programs, which was all
	/// [`Programs::Keep`] allowed: it runs on unchanged, its programs with
	/// it. Why.
	#[error("{0}")]
	Kept(String),
	/// The restart failed: why.
	#[error("{0}")]
	Failed(String),
}

/// What [`Client::restart`] (`tern restart`) did.
#[cfg(native)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restarted {
	/// How many windows told to start again left to do so (from a daemon
	/// before [`wire::RELAUNCHED_LEVEL`]: were told).
	pub windows: u32,
	/// How many windows told to start again hung, their processes ended
	/// (always 0 from a daemon before [`wire::RELAUNCHED_LEVEL`]).
	pub failed:  u32,
	/// Why the daemon kept running its build; `None`: it became the build
	/// installed in place, every program running on.
	pub kept:    Option<String>,
}

/// What the handshake says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Welcome {
	/// The first id of the window's block (ids from here on are its own).
	pub ids:      u64,
	/// The structure the last window of this window's key published
	/// (JSON), if any.
	pub layout:   Option<String>,
	/// Who the daemon takes this window for (`tern whoami` in its panes).
	pub identity: Identity,
	/// This connection's id at the daemon ([`Client::conn_id`]).
	pub conn:     u64,
	/// The commit the daemon's build was made from (`None`: a development
	/// build).
	pub build:    Option<String>,
	/// The daemon's protocol level ([`wire::VERSION`] of its build).
	pub version:  u32,
	/// The daemon's plugin catalog (JSON); `None` before protocol 14.
	pub plugins:  Option<String>,
	/// The window key the daemon attached this window as ([`Attach::Fresh`]
	/// may get another than it asked for);
	/// `None` before protocol 16.
	pub window:   Option<String>,
}

/// How a window takes its window key at the daemon
/// ([`Client::connect_running`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attach {
	/// Opening afresh (a launch, New Window): when another of the daemon's
	/// machine's windows already shows the key asked for, the daemon gives
	/// this one a key of its own ([`Welcome::window`]), a launch's first
	/// window the sessions of a window of this machine that left without
	/// closing for good if there are any; another machine's window showing
	/// it is mirrored.
	Fresh,
	/// Taking the key asked for as it is: a window reconnecting, or
	/// reopening the sessions the daemon kept for it.
	Restore,
}

/// An older build's daemon holds the socket: it hung up on the hello
/// without a word (every daemon before protocol 12 reads one as malformed).
#[cfg(native)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stale {
	/// Its process: the socket's peer credentials, the pipe's server on
	/// Windows; `None` where the platform does not say.
	pub pid:    Option<u32>,
	/// What happened, for the user.
	pub reason: String,
}

#[cfg(native)]
impl std::fmt::Display for Stale {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(&self.reason)
	}
}

#[cfg(native)]
impl std::error::Error for Stale {}

/// Why attaching to this machine's daemon failed.
#[cfg(native)]
#[derive(Debug)]
pub enum ConnectError {
	/// An older build's daemon holds the socket and hung up on the hello
	/// ([`Client::replace`]).
	Stale(Stale),
	/// A daemon holds the socket but did not answer the hello in time
	/// ([`HANDSHAKE`]): it is busy, or becoming another build in place. It
	/// answers later; another daemon started now would only wait for it.
	/// One stuck becoming another build never does (`super::rescue`).
	Silent,
	/// Nothing listens there, or the handshake broke.
	Failed(String),
}

#[cfg(native)]
impl std::fmt::Display for ConnectError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::Stale(stale) => f.write_str(&stale.reason),
			Self::Silent => f.write_str("the session daemon did not answer in time"),
			Self::Failed(reason) => f.write_str(reason),
		}
	}
}

#[cfg(native)]
impl From<io::Error> for ConnectError {
	/// Recovers the [`Stale`] [`Client::connect_as`] wraps in its error,
	/// and tells a hello nobody answered ([`ConnectError::Silent`]).
	fn from(error: io::Error) -> Self {
		let inner = error.get_ref();
		if let Some(stale) = inner.and_then(|inner| inner.downcast_ref::<Stale>()) {
			Self::Stale(stale.clone())
		} else if unanswered(&error) {
			Self::Silent
		} else {
			Self::Failed(error.to_string())
		}
	}
}

/// Whether `error` is the hello's wait running out ([`Client::handshake`]'s
/// read timeout): `WouldBlock` (`EAGAIN`) on Unix sockets, `TimedOut` on
/// Windows pipes.
#[cfg(native)]
fn unanswered(error: &io::Error) -> bool {
	matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

/// A timeout on the socket or pipe alone applies separately to every
/// read. A partial length or payload must not renew the hello's budget.
#[cfg(native)]
struct HelloReader<'a> {
	stream:   &'a mut Stream,
	deadline: Instant,
}

#[cfg(native)]
impl io::Read for HelloReader<'_> {
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		let left = self.deadline.saturating_duration_since(Instant::now());
		if left.is_zero() {
			return Err(io::ErrorKind::TimedOut.into());
		}
		timeout(self.stream.set_read_timeout(Some(left)))?;
		io::Read::read(self.stream, buf)
	}
}

/// A socket timeout set for the hello. macOS refuses socket options with
/// EINVAL once the far end has hung up, as a daemon handing itself over
/// does with the hello it read: the timeout is skipped, since the read or
/// write after it returns what is buffered, the end or the hang-up at once,
/// so that the hello is asked again instead of failing on "Invalid
/// argument".
#[cfg(native)]
fn timeout(set: io::Result<()>) -> io::Result<()> {
	match set {
		Err(error) if error.raw_os_error() == Some(libc::EINVAL) => {
			tracing::debug!(error = %error, "socket timeout refused; the daemon hung up");
			Ok(())
		},
		set => set,
	}
}

/// What the daemon's prompt engine sent for a pane ([`Update::Prompt`]):
/// the latest of each kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptNews {
	/// The values its bar shows now.
	pub values: Option<Arc<stencil_term::Values>>,
	/// How its bar looks now.
	pub config: Option<PromptConfig>,
}

impl PromptNews {
	/// Applies it to the pane's screen (its bars re-render).
	pub fn apply(self, screen: &mut Screen) {
		if let Some(config) = self.config {
			screen.set_prompt_config(config);
		}
		if let Some(values) = self.values {
			screen.set_prompt_values(values);
		}
	}
}

/// Result of [`Client::restart_pane`].
pub enum RestartOutcome {
	/// Atomic restart sent to a level-81+ daemon; replies carry this id.
	Atomic(u64),
	/// Legacy daemon: killed and spawned a fresh blank terminal immediately.
	Legacy(Terminal),
}

/// A pane's restored terminal together with its snapshot metadata.
pub struct TakenTerminal {
	/// The restored terminal.
	pub term:       Terminal,
	/// Monotonic per-pane lifecycle instance from [`wire::Reply::Snapshot`].
	pub instance:   u64,
	/// Correlation id from [`wire::Reply::Snapshot`] (0 if not a restart).
	pub restart_id: u64,
}

/// News from the daemon the session applies on the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
	/// A pane's scrollback arrived ([`Screen::restore_history`]).
	History {
		/// The pane.
		pane:     u64,
		/// The scrollback snapshot.
		bytes:    Bytes,
		/// The lifecycle instance of the pane's latest screen when the page
		/// arrived ([`wire::Reply::Snapshot::instance`], 0 before
		/// [`wire::HIBERNATE_LEVEL`]).
		instance: u64,
	},
	/// Another client changed the structure.
	Layout {
		/// The structure (JSON).
		json:     String,
		/// Its revision ([`wire::Reply::Layout`]): the `base` of the next
		/// [`Client::publish_over`]. 0 from a daemon before
		/// [`wire::SWAP_LEVEL`], or with a reconnected link's welcome (the
		/// daemon then knows the window holds it).
		revision: u64,
	},
	/// The daemon's answer to the window's structure `id`
	/// ([`Client::publish_over`]): whether it kept it, and the revision of
	/// the structure it keeps now.
	LayoutSwapped {
		/// The structure's id ([`Client::publish_over`]).
		id:       u64,
		/// The daemon kept it; false: another client's came in first, which
		/// the window hears before this answer.
		swapped:  bool,
		/// The revision of the structure the daemon keeps.
		revision: u64,
	},
	/// A pane's program could not start.
	Failed {
		/// The pane.
		pane:       u64,
		/// Why.
		error:      String,
		/// The previous pane no longer exists after this failure.
		terminal:   bool,
		/// Correlates an atomic [`Client::restart_pane`] (0 otherwise).
		restart_id: u64,
	},
	/// A reconnected link re-sent pane `pane`'s screen: replace its terminal
	/// with [`Client::take_terminal`] (its scrollback follows as
	/// [`Update::History`]).
	Resync {
		/// The pane.
		pane: u64,
	},
	/// A network link's state changed.
	Link(LinkState),
	/// A script's browser automation op for this window
	/// ([`wire::Reply::BrowserCall`]): answer it with
	/// [`Client::answer_browser`] under `call` while [`Client::conn_id`] is
	/// still `conn` (a reconnected link's daemon knows no such call).
	BrowserCall {
		/// The daemon's call id.
		call: u64,
		/// The op (JSON).
		json: String,
		/// The connection it came over ([`Client::conn_id`]).
		conn: u64,
	},
	/// A CLI's control line for this window ([`wire::Reply::ControlCall`]):
	/// answer it with [`Client::answer_control`] under `call` while
	/// [`Client::conn_id`] is still `conn`.
	ControlCall {
		/// The daemon's call id.
		call: u64,
		/// The command line.
		line: String,
		/// The connection it came over ([`Client::conn_id`]).
		conn: u64,
	},
	/// Tern restarts ([`wire::Reply::Relaunch`]; for a window that said it
	/// starts again when asked, [`Client::offer_relaunch`]).
	Relaunch,
	/// The restart a [`Update::Relaunch`] announced failed, with why
	/// ([`wire::Reply::RestartFailed`]): the window stays.
	RestartFailed(String),
	/// Pane `pane`'s program asks this window, which hosts its live audio
	/// call `call` ([`Client::offer_live_audio`]), to act on the call's
	/// media ([`wire::Reply::LiveCall`]): answer with
	/// [`Client::answer_live`] while [`Client::conn_id`] is still `conn`.
	LiveCall {
		/// The pane.
		pane: u64,
		/// The program's token for the call.
		call: String,
		/// What it asks.
		ask:  wire::LiveAsk,
		/// The connection it came over ([`Client::conn_id`]).
		conn: u64,
	},
	/// The daemon stops for its user ([`wire::Reply::Quit`]): the window
	/// quits, every window of its process, keeping its sessions, and
	/// starts neither Tern nor a daemon again.
	Quit,
	/// The tray asks this window to show something
	/// ([`wire::Reply::Show`]).
	Show(wire::Show),
	/// The daemon's machine's host preferences (JSON, `settings.json`'s
	/// shape) after a [`Client::host_settings`], with why its patch was
	/// refused (empty: it saved, or there was none).
	HostSettings {
		/// The host preferences.
		settings: String,
		/// Why the patch did not apply.
		error:    String,
	},
	/// The hosts the daemon's machine saved and shares, after a
	/// [`Client::shared_hosts`].
	SharedHosts(Vec<wire::SharedHost>),
	/// The daemon's plugin catalog (JSON) after a reload of `plugin` (empty:
	/// all of them).
	Plugins {
		/// The catalog.
		catalog: String,
		/// The one plugin reloaded (empty: all).
		plugin:  String,
	},
	/// The answer to a [`Client::cap_call`].
	CapAnswer {
		/// The call.
		ticket: u64,
		/// The JSON result, or why it failed.
		result: Result<String, String>,
	},
	/// The answer to a [`Client::plugin_message`].
	PluginAnswer {
		/// The call.
		ticket: u64,
		/// What a `message` hook answered (JSON), or why none did.
		result: Result<String, String>,
	},
	/// A frame of a bundled view this window opened ([`Client::bundled_view`]).
	BundledFrame {
		/// The window's id for the view.
		view:   u64,
		/// Encoded `tern_plugins::replica::ViewFrame`.
		packet: bytes::Bytes,
	},
	/// Restricted pane UI update for both the native and browser replica.
	UiFrame {
		/// Pane receiving the new model or operations.
		pane:   u64,
		/// Encoded replica checkpoint or delta.
		packet: bytes::Bytes,
	},
	/// A lens block's native view after a block event
	/// ([`Client::block_event`]).
	LensView {
		/// The pane.
		pane:  u64,
		/// The block's surface id.
		block: u32,
		/// The view (JSON); `None`: none.
		view:  Option<String>,
	},
	/// Effects a plugin asks of this window (JSON list).
	Effects(String),
	/// The widgets the daemon's plugins' host halves offer the widget bar,
	/// with what each shows now (JSON list of
	/// `tern_plugins::widget::HostWidget`).
	Widgets(String),
	/// The daemon's prompt engine computed pane `pane`'s bar afresh, or its
	/// prompt config changed: apply [`Client::take_prompt`] to its screen.
	Prompt {
		/// The pane.
		pane: u64,
	},
	/// What the tmux client running in pane `pane` shows changed
	/// ([`wire::Reply::Tmux`]); `None`: no tmux client runs there any more.
	Tmux {
		/// The pane the tmux client runs in.
		pane: u64,
		/// What it shows.
		view: Option<wire::TmuxView>,
	},
	/// The session the `tmux -CC` client in pane `pane` controls changed
	/// ([`wire::Reply::TmuxCc`]); `None`: control mode ended.
	TmuxCc {
		/// The pane the `tmux -CC` client runs in.
		pane: u64,
		/// The session.
		view: Option<wire::TmuxCcView>,
	},
	/// An open for this window to run ([`Client::take_opens`]): answer it
	/// with [`Client::answer_open`] under `call`.
	OpenCall {
		/// The daemon's call id.
		call:    u64,
		/// The request (`open::Request` JSON).
		request: String,
	},
	/// Pane `pane` sleeps ([`wire::Reply::Hibernated`]): its program
	/// stopped and its surface lives on the daemon's disk; the window shows
	/// it from `header` and `tail_screen`, and pulls older chunks with
	/// [`Client::surface_chunk`].
	Hibernated {
		/// The pane.
		pane:             u64,
		/// This hibernation's identity, for chunk and search requests.
		snapshot:         u64,
		/// The title its program last set.
		title:            String,
		/// Its working directory.
		cwd:              String,
		/// Columns.
		cols:             u16,
		/// Rows.
		rows:             u16,
		/// The session file the omp it ran reported, which waking resumes.
		omp_session_file: Option<String>,
		/// It is pinned awake.
		keep_awake:       bool,
		/// The surface snapshot's header.
		header:           Bytes,
		/// Its last visible screen.
		tail_screen:      Bytes,
		/// How many cold chunks the snapshot holds.
		tail_chunks:      u32,
		/// Chunk indices already loaded.
		loaded_chunks:    Vec<u32>,
		/// Why the last wake failed, if it did.
		wake_error:       Option<String>,
		/// Monotonic per-pane lifecycle instance.
		instance:         u64,
		/// Scrollback history lines available on disk.
		history_lines:    u64,
	},
	/// Sleeping pane `pane` started waking ([`wire::Reply::Waking`]); its
	/// live screen follows once its program is back.
	Waking {
		/// The pane.
		pane:     u64,
		/// Monotonic per-pane lifecycle instance.
		instance: u64,
	},
	/// Cold chunk `chunk` of sleeping pane `pane`'s surface came
	/// ([`Client::surface_chunk`]).
	SurfaceChunk {
		/// The pane.
		pane:     u64,
		/// The requested snapshot.
		snapshot: u64,
		/// The chunk's index in its snapshot.
		chunk:    u32,
		/// The chunk, empty if the snapshot is no longer available.
		bytes:    Bytes,
	},
	/// A search of a sleeping pane finished ([`Client::surface_search`]).
	SurfaceSearch {
		/// The window's search id.
		id:       u64,
		/// The pane.
		pane:     u64,
		/// The requested snapshot.
		snapshot: u64,
		/// The matching chunks, excluding those searched locally.
		hits:     Vec<wire::SurfaceSearchHit>,
	},
	/// The result of a hibernate, wake or keep-awake command, or an input
	/// rejection while sleeping (`input == true`).
	SleepAnswer {
		/// The pane.
		pane:  u64,
		/// Why the daemon refused, or `None` if it accepted the command.
		error: Option<String>,
		/// True when this reports an input/paste wake rejection rather than a
		/// sleep command answer.
		input: bool,
	},
	/// A pane's sleep eligibility and pin, on sync and changes.
	SleepState {
		/// The pane.
		pane:       u64,
		/// The daemon can stop and resume its program.
		can_sleep:  bool,
		/// It is pinned awake.
		keep_awake: bool,
	},
	/// The connection is gone for good: the local daemon died, or a remote
	/// link gave up (after [`LinkState::Failed`]).
	Lost,
}

/// How a network link is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkState {
	/// Connected and in sync: after [`Self::Reconnecting`] on a new
	/// connection ([`Update::Resync`] came first), after [`Self::Stalled`]
	/// on the same one (nothing was missed).
	Connected,
	/// The connection still stands but the host has not been heard for a
	/// few seconds (a network change, a dead Wi-Fi); requests queue and go
	/// out when it answers again, or the link reconnects once the
	/// connection times out or the user asks ([`Client::reconnect`]).
	Stalled,
	/// The connection dropped; trying again (requests queue meanwhile).
	Reconnecting {
		/// Attempts so far, from 1 (from 1 again once the user asks to
		/// retry).
		attempt: u32,
		/// Why the last one failed.
		error:   String,
	},
	/// It cannot come back without the user (the host key changed, access
	/// was revoked); [`Update::Lost`] follows.
	Failed(String),
}

/// A window's connection to a daemon; clones share it.
#[derive(Clone)]
pub struct Client {
	/// State shared with the reader and the links.
	shared: Arc<Shared>,
}

impl std::fmt::Debug for Client {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Client").finish_non_exhaustive()
	}
}

impl Client {
	/// A client over `shared` (the network link builds its own).
	pub(super) const fn from_shared(shared: Arc<Shared>) -> Self {
		Self { shared }
	}

	/// The window's client nonce, keying state the daemon parks for it:
	/// one random value per process (per tab session in a browser).
	pub fn nonce(&self) -> u128 {
		client_nonce()
	}

	/// Connects window key `window` to the user's daemon
	/// ([`super::socket_path`]) if one runs, taking the key as `attach`
	/// says. A daemon stuck in its upgrade is rescued (`super::rescue`)
	/// and this attaches to the one started in its place.
	///
	/// # Errors
	/// [`ConnectError::Stale`] when an older build's daemon hangs up on
	/// the hello (one from before protocol 12 reads it as malformed);
	/// [`ConnectError::Silent`] when one leaves it unanswered;
	/// [`ConnectError::Failed`] when none answers or the handshake breaks.
	#[cfg(native)]
	pub fn connect_running(window: &str, attach: Attach) -> Result<(Self, Welcome), ConnectError> {
		let path = super::socket_path()
			.ok_or_else(|| ConnectError::Failed("no directory for the daemon's socket".into()))?;
		match Self::connect_window(&path, window, attach).map_err(ConnectError::from) {
			#[cfg(unix)]
			Err(ConnectError::Silent) if super::rescue::rescue(&path) => {
				Self::connect_launched(window, attach)
			},
			attached => attached,
		}
	}

	/// Connects a window of key `window` to the daemon on `socket`, taking
	/// the key as `attach` says.
	///
	/// A daemon becoming another build in place (`tern restart` after an
	/// install, an upgrade) drops the connections its old image took but
	/// had not welcomed, as an older build's daemon hangs up on a hello
	/// ([`Stale`]). The windows a restart relaunches attach just then, so a
	/// hang-up is asked again until [`UPGRADE`] passed, each time waiting
	/// for the new image to answer: only a daemon that keeps hanging up is
	/// an older one.
	///
	/// # Errors
	/// As [`Client::connect_as`].
	#[cfg(native)]
	pub fn connect_window(
		socket: &Path,
		window: &str,
		attach: Attach,
	) -> io::Result<(Self, Welcome)> {
		Self::connect_window_within(socket, window, attach, HANDSHAKE)
	}

	/// [`Client::connect_window`], giving each hello at least `handshake`
	/// to be welcomed.
	#[cfg(native)]
	fn connect_window_within(
		socket: &Path,
		window: &str,
		attach: Attach,
		handshake: Duration,
	) -> io::Result<(Self, Welcome)> {
		let _span =
			tracing::debug_span!("daemon_connect", path = %socket.display(), ?attach).entered();
		let deadline = Instant::now() + UPGRADE;
		let mut wait = handshake;
		loop {
			let stream = transport::connect(socket)?;
			match Self::handshake(stream, ClientKind::Window, window, attach, wait) {
				Err(error)
					if error.get_ref().is_some_and(|e| e.is::<Stale>()) && Instant::now() < deadline =>
				{
					tracing::debug!(error = %error, "session daemon hung up on the hello; asking again");
					thread::sleep(Duration::from_millis(50));
					wait = deadline
						.saturating_duration_since(Instant::now())
						.max(handshake);
				},
				attached => return attached,
			}
		}
	}

	/// Starts the user's daemon so that it outlives this window
	/// ([`start_daemon`]); connect with [`Client::connect_launched`].
	///
	/// # Errors
	/// When the executable or the socket's directory is unknown, or the
	/// process cannot start.
	#[cfg(native)]
	pub fn launch() -> Result<(), String> {
		let path = super::socket_path().ok_or("no directory for the daemon's socket")?;
		let exe = std::env::current_exe().map_err(|e| e.to_string())?;
		start_daemon(&exe, &path)
			.map_err(|e| stencil_i18n::tr!("daemon.client.start", e = stencil_i18n::Arg::display(&e),))
	}

	/// Connects window key `window` to a daemon [`Client::launch`] started,
	/// giving it a moment to open its socket, taking the key as `attach`
	/// says: two launches that each started one while none ran share it,
	/// and a fresh one ([`Attach::Fresh`]) gets a key of its own when the
	/// other shows `window` already.
	///
	/// # Errors
	/// As [`Client::await_daemon`], and when the socket's directory is
	/// unknown.
	#[cfg(native)]
	pub fn connect_launched(window: &str, attach: Attach) -> Result<(Self, Welcome), ConnectError> {
		let path = super::socket_path()
			.ok_or_else(|| ConnectError::Failed("no directory for the daemon's socket".into()))?;
		Self::await_daemon(&path, window, STARTUP, attach)
	}

	/// Stops the stale daemon `stale` names and starts `exe`'s daemon on
	/// `socket` in its place ([`start_daemon`]), then attaches as a window of
	/// key `window`, taking it as `attach` says. The old daemon's programs
	/// end; the new one restores what it saved: agent panes resume their omp
	/// sessions, agents and editors start again, the rest come back as
	/// shells under their scrollback. On
	/// Unix the old daemon saves once more
	/// as SIGTERM stops it; on Windows `TerminateProcess` leaves its last
	/// periodic save.
	///
	/// # Errors
	/// When `stale` has no pid, it still accepts connections after being
	/// stopped (SIGTERM, then SIGKILL, or `TerminateProcess`, each given
	/// [`STOP`]), the new daemon cannot start, or it never answers.
	#[cfg(native)]
	pub fn replace(
		exe: &Path,
		socket: &Path,
		stale: &Stale,
		window: &str,
		attach: Attach,
	) -> Result<(Self, Welcome), String> {
		let pid = stale
			.pid
			.ok_or("the old session daemon's process is unknown")?;
		stop(pid, socket)?;
		Self::succeed(exe, socket, window, attach)
	}

	/// Restarts this machine's daemon, the one this client is attached to
	/// (its protocol level `version`, from the welcome), as this build's,
	/// and attaches to it as a window of key `window`.
	///
	/// Unless `programs` is [`Programs::End`], the daemon becomes this
	/// executable keeping every program running ([`Restart::HandedOver`],
	/// `Client::keep_programs`). Where it cannot, or that fails,
	/// [`Programs::Keep`] leaves it running unchanged, this client still
	/// attached ([`RestartError::Kept`]);
	/// otherwise it is asked to stop ([`Request::Stop`]: its programs end and
	/// it saves its state), and once its socket closed this executable's
	/// daemon starts ([`start_daemon`]: the launch agent's where it can) and
	/// restores what it saved ([`Restart::Restored`]). The window keeps its
	/// key ([`Attach::Restore`]).
	///
	/// # Errors
	/// [`RestartError::Kept`] as above; [`RestartError::Failed`] when the
	/// executable or the socket's directory is unknown, the old daemon
	/// still accepts connections after [`STOP`], the new daemon cannot
	/// start, or it never answers.
	#[cfg(native)]
	pub fn restart_local(
		&self,
		window: &str,
		version: u32,
		programs: Programs,
	) -> Result<(Self, Welcome, Restart), RestartError> {
		let Some(path) = super::socket_path() else {
			return Err(RestartError::Failed(String::from("no directory for the daemon's socket")));
		};
		let how = self.restart_unattached(version, programs)?;
		let within = match how {
			Restart::HandedOver => UPGRADE,
			Restart::Restored => STARTUP,
		};
		let (client, welcome) = Self::await_daemon(&path, window, within, Attach::Restore)
			.map_err(|e| RestartError::Failed(e.to_string()))?;
		Ok((client, welcome, how))
	}

	/// [`Client::restart_local`] without attaching to the daemon that
	/// comes: what the tray does, which the new daemon replaces with a
	/// helper of its own. Done once the daemon handed itself over
	/// ([`Restart::HandedOver`]: this connection closed), or stopped and
	/// this executable's started in its place ([`Restart::Restored`]).
	///
	/// # Errors
	/// [`RestartError::Kept`]: it could not become this build keeping its
	/// programs, all [`Programs::Keep`] allowed, and runs on unchanged.
	/// [`RestartError::Failed`]: the daemon stops for its user (it told this
	/// client to quit: a successor would undo that stop), the executable or
	/// the socket's directory is unknown, the old daemon still accepts
	/// connections after [`STOP`], or the new daemon cannot start.
	#[cfg(native)]
	pub fn restart_unattached(
		&self,
		version: u32,
		programs: Programs,
	) -> Result<Restart, RestartError> {
		let stopped = || RestartError::Failed(String::from("the sessions were stopped"));
		if self.quit_requested() {
			return Err(stopped());
		}
		let exe = std::env::current_exe().map_err(|e| RestartError::Failed(e.to_string()))?;
		if programs != Programs::End {
			let why = match self.keep_programs(&exe, version) {
				Ok(()) => return Ok(Restart::HandedOver),
				Err(why) => why,
			};
			if programs != Programs::MayEnd {
				return Err(RestartError::Kept(why));
			}
		}
		let Some(path) = super::socket_path() else {
			return Err(RestartError::Failed(String::from("no directory for the daemon's socket")));
		};
		// It refuses to become another build while it stops for its user:
		// nor is one started in its place.
		if self.quit_requested() || super::held_on(&path) {
			return Err(stopped());
		}
		#[cfg(unix)]
		outlive_pane(&path);
		self.shared.send(&Request::Stop);
		if !gone_within(&path, STOP) {
			return Err(RestartError::Failed(String::from("the session daemon did not stop")));
		}
		start_daemon(&exe, &path).map_err(|e| {
			RestartError::Failed(stencil_i18n::tr!(
				"daemon.client.start",
				e = stencil_i18n::Arg::display(&e),
			))
		})?;
		Ok(Restart::Restored)
	}

	/// Has the daemon (protocol level `version`) become `exe`'s build
	/// keeping every program, for [`Client::restart_unattached`]: done, or
	/// why not, in its user's words.
	///
	/// On macOS a daemon that [`hands_on`] passes them to a new daemon
	/// process ([`Handover::Successor`]): only a new process holds the
	/// build's code identity, which macOS privacy holds against the programs
	/// it starts from then on, and runs as Tern's launch agent where the
	/// daemon was spawned (`Client::moves_to_agent`). When that fails, or
	/// elsewhere, a daemon that [`upgrades_in_place`] becomes the build in
	/// place ([`Handover::InPlace`]), unless it moves under the launch agent.
	#[cfg(native)]
	fn keep_programs(&self, exe: &Path, version: u32) -> Result<(), String> {
		#[cfg(target_os = "macos")]
		if hands_on(version) {
			let error = match self.upgrade(exe, Handover::Successor) {
				Ok(()) => return Ok(()),
				Err(error) => error.to_string(),
			};
			tracing::warn!(error = %error, "session daemon did not hand itself on");
			if self.moves_to_agent() {
				return Err(error);
			}
		}
		#[cfg(target_os = "macos")]
		if self.moves_to_agent() {
			tracing::info!("moving the session daemon under its launch agent");
			return Err(String::from("it moves under Tern's launch agent, which starts it afresh"));
		}
		if !upgrades_in_place(version) {
			return Err(String::from(if cfg!(unix) {
				"it runs a Tern too old to hand itself over"
			} else {
				"on Windows a running daemon cannot hand itself over"
			}));
		}
		self.upgrade(exe, Handover::InPlace).map_err(|error| {
			tracing::warn!(error = %error, "session daemon did not upgrade in place");
			error.to_string()
		})
	}

	/// Whether [`Client::restart_local`] moves this client's daemon, on this
	/// machine's socket, under Tern's launch agent: a Tern spawned it
	/// itself (an older build, or the agent was off then), and now the agent
	/// serves that socket as this executable ([`agent_serves`]) and may run.
	/// An upgrade in place would keep that process, which makes the app
	/// that started it, and the programs it started, stay "Running in
	/// Background" in the Dock after the app quits; it stops instead, and
	/// the agent's daemon restores what it saved. False when the daemon's
	/// process is unknown.
	///
	/// Blocks briefly: it asks launchd ([`stencil_platform::agent_process`]).
	#[cfg(target_os = "macos")]
	pub fn moves_to_agent(&self) -> bool {
		let Some(&pid) = self.shared.daemon_pid.get() else {
			return false;
		};
		let (Some(socket), Ok(exe)) = (super::socket_path(), std::env::current_exe()) else {
			return false;
		};
		// An old daemon reaping its programs as the agent's process keeps
		// launchd from starting another, unless that reaper supports spawning
		// the replacement daemon on SIGUSR1.
		let target = daemon_program(&exe);
		agent_serves(&exe, &socket)
			&& stencil_platform::agent_process(&super::AGENT).is_ok_and(|running| {
				running != Some(pid)
					&& running.is_none_or(|agent| {
						!super::server::reaping(&socket, agent)
							|| super::server::reaper_can_spawn(&socket, agent, &target)
					})
			})
	}

	/// Whether this client's daemon process holds another code identity than
	/// this executable's daemon program ([`daemon_program`]), which macOS
	/// privacy (TCC) holds against every program it starts (Documents and
	/// other folders refuse them): it runs another executable file (one an
	/// update set aside, another copy of Tern), or it started before that
	/// one was installed (becoming this build in place keeps the launch-time
	/// identity). Only programs a new daemon process starts get this one,
	/// so only a restart that ends them gives it to them ([`Programs::End`]).
	/// False when the daemon's process or this executable is unknown.
	#[cfg(target_os = "macos")]
	pub fn runs_other_identity(&self) -> bool {
		let Some(&pid) = self.shared.daemon_pid.get() else {
			return false;
		};
		std::env::current_exe()
			.is_ok_and(|exe| super::process::runs_other_identity(pid, &daemon_program(&exe)))
	}

	/// Has the daemon become `exe`'s daemon program ([`daemon_program`]) as
	/// `handover` says ([`Request::Upgrade`]; this client must be a window
	/// on its machine): done once it closes this connection without
	/// answering. A restart's step ([`Client::restart_unattached`]), and
	/// the remote login helper's.
	///
	/// # Errors
	/// When it answers why it cannot, or does not close within [`UPGRADE`]
	/// (in place) or [`HAND_ON`] (to a new process).
	#[cfg(native)]
	pub fn upgrade(&self, exe: &Path, handover: Handover) -> io::Result<()> {
		let exe = daemon_program(exe).to_string_lossy().into_owned();
		let within = match handover {
			Handover::InPlace => UPGRADE,
			Handover::Successor => HAND_ON,
		};
		match self.ask(|id| Request::Upgrade { id, exe, handover }, Some(within)) {
			Err(error) if error.kind() == io::ErrorKind::ConnectionAborted => Ok(()),
			Err(error) => Err(error),
			Ok(_) => Err(io::Error::other(
				stencil_i18n::tr!("daemon.client.session_answered_upgrade",).into_owned(),
			)),
		}
	}

	/// Starts `exe`'s daemon on `socket`, whose old daemon is gone, and
	/// attaches to it as a window of key `window`, taking it as `attach`
	/// says.
	///
	/// # Errors
	/// When the daemon cannot start or never answers.
	#[cfg(native)]
	fn succeed(
		exe: &Path,
		socket: &Path,
		window: &str,
		attach: Attach,
	) -> Result<(Self, Welcome), String> {
		start_daemon(exe, socket).map_err(|e| {
			stencil_i18n::tr!("daemon.client.start", e = stencil_i18n::Arg::display(&e),)
		})?;
		Self::await_daemon(socket, window, STARTUP, attach).map_err(|e| e.to_string())
	}

	/// [`Client::replace`] with this executable and this machine's socket
	/// ([`super::socket_path`]), as [`Client::launch`] resolves them.
	///
	/// # Errors
	/// As [`Client::replace`], and when the executable or the socket's
	/// directory is unknown.
	#[cfg(native)]
	pub fn replace_local(
		stale: &Stale,
		window: &str,
		attach: Attach,
	) -> Result<(Self, Welcome), String> {
		let path = super::socket_path().ok_or("no directory for the daemon's socket")?;
		let exe = std::env::current_exe().map_err(|e| e.to_string())?;
		Self::replace(&exe, &path, stale, window, attach)
	}

	/// Connects window key `window` to a daemon just started on `socket`,
	/// giving it `within` to answer, taking the key as `attach` says.
	///
	/// # Errors
	/// When it never answers: no socket (the daemon never started), a
	/// hello it left unanswered ([`ConnectError::Silent`]) or the last
	/// attempt's error.
	#[cfg(native)]
	fn await_daemon(
		socket: &Path,
		window: &str,
		within: Duration,
		attach: Attach,
	) -> Result<(Self, Welcome), ConnectError> {
		let deadline = Instant::now() + within;
		loop {
			match Self::connect_window(socket, window, attach) {
				Ok(attached) => return Ok(attached),
				Err(error) if Instant::now() >= deadline => {
					return Err(match error.kind() {
						io::ErrorKind::NotFound => {
							ConnectError::Failed("the session daemon did not start".into())
						},
						_ if unanswered(&error) => ConnectError::Silent,
						_ => ConnectError::Failed(stencil_i18n::tr!(
							"daemon.client.session_did_answer",
							error = stencil_i18n::Arg::display(&error),
						)),
					});
				},
				Err(_) => thread::sleep(Duration::from_millis(5)),
			}
		}
	}

	/// Connects the first window (window key empty) to the daemon on
	/// `socket` and shakes hands: the welcome and every pane's screen
	/// arrive before this returns; scrollback and output follow on the
	/// reader thread.
	///
	/// # Errors
	/// When nothing listens there, the daemon refuses this window or the
	/// handshake breaks.
	#[cfg(native)]
	pub fn connect_to(socket: &Path) -> io::Result<(Self, Welcome)> {
		Self::connect_as(socket, ClientKind::Window, "")
	}

	/// Connects to the daemon on `socket` as its tray
	/// ([`ClientKind::Tray`]): it gets answers and the summaries it follows
	/// ([`Client::attend`]), no screens or output, and is listed among no
	/// clients. Never starts a daemon.
	///
	/// # Errors
	/// As [`Client::connect_as`]; a daemon before [`wire::TRAY_LEVEL`]
	/// never answers a tray's hello, so the handshake times out.
	#[cfg(native)]
	pub fn connect_tray(socket: &Path) -> Result<(Self, Welcome), ConnectError> {
		Self::connect_as(socket, ClientKind::Tray, "").map_err(ConnectError::from)
	}

	/// Connects to the daemon on `socket` as `kind` for window key `window`
	/// (empty: the first window): a window as [`Client::connect_to`] does,
	/// a script ([`ClientKind::Cli`]) without screens or output, for
	/// questions, input and events about that window's structure.
	///
	/// # Errors
	/// When nothing listens there (or, on Windows, another user serves the
	/// pipe), an older daemon hangs up ([`Stale`]) or the handshake breaks.
	#[cfg(native)]
	pub fn connect_as(socket: &Path, kind: ClientKind, window: &str) -> io::Result<(Self, Welcome)> {
		let _span = tracing::debug_span!(
			"daemon_connect",
			path = %socket.display(),
			kind = ?kind
		)
		.entered();
		Self::over(transport::connect(socket)?, kind, window)
	}

	/// [`Client::connect_as`] over `stream`, already connected to the
	/// daemon (the network service's login helper checks whose daemon it is
	/// first).
	///
	/// # Errors
	/// As [`Client::connect_as`], once connected.
	#[cfg(native)]
	pub(in crate::daemon) fn over(
		stream: Stream,
		kind: ClientKind,
		window: &str,
	) -> io::Result<(Self, Welcome)> {
		Self::handshake(stream, kind, window, Attach::Restore, HANDSHAKE)
	}

	/// [`Client::over`], taking the key as `attach` says and giving the
	/// daemon `wait` to welcome it.
	#[cfg(native)]
	fn handshake(
		mut stream: Stream,
		kind: ClientKind,
		window: &str,
		attach: Attach,
		wait: Duration,
	) -> io::Result<(Self, Welcome)> {
		// Asked now: macOS no longer says once a refusing daemon hangs up.
		let peer = transport::peer_pid(&stream).ok();
		timeout(stream.set_write_timeout(Some(wait)))?;
		wire::write_frame(
			&mut stream,
			&Request::Hello {
				version: wire::VERSION,
				identity: None,
				kind,
				window: window.to_owned(),
				fresh: attach == Attach::Fresh,
				every: false,
			}
			.frame()?,
		)?;
		timeout(stream.set_write_timeout(None))?;
		let malformed = |e: DecodeError| io::Error::new(io::ErrorKind::InvalidData, e);
		let mut hello = HelloReader { stream: &mut stream, deadline: Instant::now() + wait };
		let first = match wire::read_frame(&mut hello) {
			Ok(first) => first,
			// A daemon from before protocol 12 reads a protobuf hello as
			// malformed and hangs up without a word.
			Err(error)
				if matches!(
					error.kind(),
					io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
				) =>
			{
				return Err(io::Error::new(error.kind(), Stale {
					pid:    peer,
					reason: "the session daemon hung up on the hello: it is an older Tern's".into(),
				}));
			},
			Err(error) => return Err(error),
		};
		let first = Reply::decode(Bytes::from(first)).map_err(malformed)?;
		let Reply::Welcome {
			ids,
			layout,
			panes,
			identity,
			conn,
			build,
			version,
			plugins,
			window,
			room,
		} = first
		else {
			return Err(io::Error::new(
				io::ErrorKind::InvalidData,
				stencil_i18n::tr!("daemon.client.did_say_hello",).into_owned(),
			));
		};
		let shared = Arc::new(Shared::new(Socket::open(stream.try_clone()?, SEND_BUDGET)?));
		shared.welcomed(conn, version, room);
		#[cfg(target_os = "macos")]
		if let Some(pid) = peer {
			let _ = shared.daemon_pid.set(pid);
		}
		tracing::debug!(id = conn, kind = ?kind, "daemon connection welcomed");
		// Older daemons push every pane before switching to live traffic.
		// Give each a full idle timeout, not the remainder of the hello.
		if panes != 0 {
			timeout(stream.set_read_timeout(Some(wait)))?;
		}
		for _ in 0..panes {
			let reply =
				Reply::decode(Bytes::from(wire::read_frame(&mut stream)?)).map_err(malformed)?;
			shared.apply(reply);
		}
		timeout(stream.set_read_timeout(None))?;
		let reader = Arc::clone(&shared);
		stencil_thread::Builder::new("tern-daemon-client", stencil_thread::Qos::User).spawn(
			move || {
				// Every pane's output crosses this thread on its way to the
				// window.
				loop {
					match wire::read_frame(&mut stream).map(|p| Reply::decode(Bytes::from(p))) {
						Ok(Ok(reply)) => reader.apply(reply),
						Ok(Err(DecodeError::Unknown)) => {
							tracing::debug!("reply of a newer protocol ignored");
							continue;
						},
						Ok(Err(error @ DecodeError::Malformed)) => {
							tracing::warn!(error = %error, "malformed daemon reply");
							continue;
						},
						Err(error) => {
							tracing::debug!(error = %error, "daemon connection closed");
							reader.meta.quit.store(true, Ordering::Relaxed);
							reader.end_pending("the session daemon stopped");
							reader.end_feed();
							reader.push(Update::Lost);
							reader.wake();
							return;
						},
					}
					reader.wake();
				}
			},
		)?;
		let welcome = Welcome { ids, layout, identity, conn, build, version, plugins, window };
		Ok((Self { shared }, welcome))
	}

	/// This connection's id at the daemon: the `conn` of its entry in
	/// [`Client::inspect`] and of client [`Event`]s about it (after a
	/// network link reconnects, the new connection's).
	pub fn conn_id(&self) -> u64 {
		self.shared.meta.conn.load(Ordering::Relaxed)
	}

	/// The number its messages carry in a `tern record` recording
	/// ([`crate::record`]).
	pub fn recording_number(&self) -> u64 {
		self.shared.recording
	}

	/// The daemon's protocol level, as its last welcome said.
	pub fn level(&self) -> u32 {
		self.shared.level()
	}

	/// A client of no daemon, of protocol level `level`, whose replies are
	/// what [`Client::replay`] gives it: a `tern record` recording played
	/// back (`session-replay`). What it sends goes nowhere.
	pub fn replaying(level: u32) -> Self {
		let shared = Arc::new(Shared::new(Silent));
		shared.welcomed(1, level, None);
		Self { shared }
	}

	/// Takes `reply` as though the daemon sent it ([`Client::replaying`]).
	pub fn replay(&self, reply: Reply) {
		self.shared.apply(reply);
		self.shared.wake();
	}

	/// Pane `pane`'s screen and whole scrollback as the daemon keeps them
	/// ([`Request::PaneSave`], a daemon from [`wire::SAVE_LEVEL`] on).
	///
	/// # Errors
	/// When there is no such pane, the daemon does not answer within
	/// [`SAVE_WAIT`] or the connection drops.
	pub fn pane_save(&self, pane: u64) -> io::Result<SavedPane> {
		match self.ask(|id| Request::PaneSave { id, pane }, Some(SAVE_WAIT))? {
			Reply::PaneSaved { cols, rows, exited, keep_open, screen, history, .. } => {
				Ok(SavedPane { cols, rows, exited, keep_open, screen, history })
			},
			_ => Err(unexpected()),
		}
	}

	/// Starts, pauses, resumes, stops or discards pane `pane`'s recording
	/// ([`Request::Record`], fire-and-forget): [`Client::recording`] follows
	/// where it is, and a stopped one's clip comes to
	/// [`Client::take_recorded`] (as does why a start failed).
	///
	/// # Errors
	/// When the daemon is older than [`wire::RECORD_LEVEL`].
	pub fn record(&self, pane: u64, action: wire::RecordAction) -> io::Result<()> {
		if self.shared.level() < wire::RECORD_LEVEL {
			return Err(io::Error::new(
				io::ErrorKind::Unsupported,
				stencil_i18n::tr!("daemon.client.session_too_old_record_panes_restart",).into_owned(),
			));
		}
		self.shared.send(&Request::Record { pane, action });
		Ok(())
	}

	/// The local daemon's last confirmation of this pane's live PTY child.
	#[cfg(native)]
	pub(crate) fn local_child_pid(&self, pane: u64) -> Option<u32> {
		if self.quit_requested() {
			return None;
		}
		self.shared.panes.lock().map.get(&pane)?.child_pid
	}

	/// Pane `pane`'s recording as the daemon last said; `None` while it is
	/// not recorded.
	pub fn recording(&self, pane: u64) -> Option<Recording> {
		let (state, heard) = self.shared.panes.lock().map.get(&pane)?.record?;
		let mut elapsed = Duration::from_millis(state.elapsed_ms);
		if state.phase == wire::RecordPhase::Recording {
			elapsed += heard.elapsed();
		}
		Some(Recording { phase: state.phase, elapsed })
	}

	/// The recordings that ended for this window since the last call, oldest
	/// first ([`Client::record`]).
	pub fn take_recorded(&self) -> Vec<Recorded> {
		std::mem::take(&mut self.shared.session.lock().recorded)
	}

	/// Routes wakes to a consumer that drains every queue.
	pub fn set_wake(&self, wake: stencil_thread::Wake) {
		*self.shared.delivery.lock() = Delivery::Headless(wake.clone());
		wake.wake();
	}

	/// Picks up replies that arrived before the window attached.
	pub(crate) fn set_bus(&self, bus: CapabilityBus) {
		*self.shared.delivery.lock() = Delivery::Window(bus.clone());
		bus.resync();
	}

	/// Starts `spawn`'s program in the daemon; its terminal draws at once
	/// (blank until output arrives), with the screen settings the window
	/// last gave ([`Client::surfaces`]).
	pub fn spawn(&self, spawn: Spawn, config: Config) -> Terminal {
		self.spawn_terminal(spawn, config, false)
	}

	/// Requests an atomic replacement, returning [`RestartOutcome::Legacy`]
	/// only for daemons predating hibernation. Otherwise keep displaying the
	/// old mirror until the correlated snapshot or failure arrives.
	pub fn restart_pane(&self, spawn: Spawn, config: Config) -> RestartOutcome {
		let pane = spawn.pane;
		if !self.hibernates() {
			self.shared.send(&Request::Kill { pane });
			return RestartOutcome::Legacy(self.spawn_terminal(spawn, config, true));
		}
		let restart_id = self.shared.subsystems().answers.next_id();
		let generation = {
			let mut panes = self.shared.panes.lock();
			let generation = panes.pull.generation();
			panes.pull.invalidate(pane);
			// A pending screen has no parser to repay its receipts. Release
			// its credit before the daemon tries to sync a replacement (or
			// the original if restart fails). Keep an installed mirror live.
			let state = panes.map.entry(pane).or_default();
			state.exit = None;
			state.pending_restart = Some(restart_id);
			if state.pending.is_some() {
				state.resync = true;
				self.shared.discard_inbox(&mut panes, pane);
			}
			panes.checkpoint.take_if(|(of, ..)| *of == pane);
			generation
		};
		self
			.shared
			.send_gen(&Request::RestartPane { id: restart_id, spawn }, generation);
		RestartOutcome::Atomic(restart_id)
	}

	/// Opens the mirror before sending the start or restart request.
	fn spawn_terminal(&self, spawn: Spawn, config: Config, restart: bool) -> Terminal {
		let pane = spawn.pane;
		let inbox = {
			let mut panes = self.shared.panes.lock();
			self.shared.discard_inbox(&mut panes, pane);
			if restart {
				panes.map.remove(&pane);
				panes.checkpoint.take_if(|(of, ..)| *of == pane);
			}
			let inbox = self.shared.pane_inbox(&mut panes, pane);
			let state = panes.map.entry(pane).or_default();
			state.pending = None;
			state.child_pid = None;
			state.inbox = Some(inbox.clone());
			state.cold_inbox = None;
			state.told = Some((spawn.cols, spawn.rows));
			state.strayed = false;
			panes.pull.spawned(pane);
			inbox
		};
		// The daemon's screen takes the config shown now; its values follow.
		let (surfaces, prompt) = {
			let looks = &self.shared.session.lock().looks;
			let shown = spawn
				.prompt
				.is_some()
				.then(|| looks.preview.as_ref().unwrap_or(&looks.prompt).clone());
			(looks.surfaces, shown)
		};
		let mut screen = Screen::with_config(spawn.cols, spawn.rows, config);
		screen.set_surface_env(surfaces);
		// A plugin block draws only surfaces, with program surfaces off too.
		screen.set_block_surfaces(spawn.plugin.is_some());
		if let Some(prompt) = prompt {
			screen.set_prompt_config(prompt);
		}
		self.shared.send(&Request::Spawn(spawn));
		Terminal::remote(screen, PaneLink { pane, shared: Arc::clone(&self.shared) }, &inbox)
	}

	/// Pane `pane`'s terminal, from the screen the daemon sent (at the
	/// handshake, when another window started it, or after a reconnect);
	/// `None` until it came. A snapshot carries no screen settings: the
	/// screen gets the ones the window last gave ([`Client::surfaces`]), as
	/// a pane this window started has them. In a driven window the first
	/// call starts restoring the screen and returns `None`; completion
	/// wakes the session. Until then its inbox and prompt keep accumulating
	/// on that exact snapshot, and [`Self::screen_due`] stays true.
	pub fn take_terminal(&self, pane: u64, config: Config) -> Option<Terminal> {
		self.take_terminal_meta(pane, config).map(|t| t.term)
	}

	/// Pane `pane`'s terminal together with its snapshot metadata
	/// (`instance`, `restart_id`); `None` until a snapshot came.
	pub fn take_terminal_meta(&self, pane: u64, config: Config) -> Option<TakenTerminal> {
		#[cfg(native)]
		let background =
			matches!(&*self.shared.delivery.lock(), Delivery::Window(bus) if bus.has_driver());
		let (pending, news) = {
			let mut panes = self.shared.panes.lock();
			#[cfg(native)]
			let room = panes.restoring < RESTORE_JOBS;
			let state = panes.map.get_mut(&pane)?;
			#[cfg(native)]
			{
				let pending = state.pending.as_mut()?;
				if let Some(rx) = &pending.restoring {
					if rx.is_empty() {
						return None;
					}
				} else if background {
					if !room {
						return None;
					}
					let (tx, rx) = flume::bounded(1);
					pending.restoring = Some(rx);
					let snapshot = std::mem::take(&mut pending.screen);
					let size = pending.size;
					panes.restoring += 1;
					drop(panes);
					self.restore_later(pane, snapshot, size, config, tx);
					return None;
				}
			}
			(state.pending.take()?, state.prompt.take())
		};
		let Pending {
			screen,
			size,
			inbox,
			instance,
			restart_id,
			#[cfg(native)]
			restoring,
		} = pending;
		#[cfg(native)]
		let restored =
			restoring.map(|rx| *rx.try_recv().expect("the sole consumer saw a ready screen"));
		#[cfg(wasm)]
		let restored: Option<Screen> = None;
		let mut screen = match restored {
			Some(mut screen) => {
				// The window may have changed its settings while the job ran.
				if screen.palette().theme() != &config.theme {
					screen.set_theme(config.theme);
				}
				screen.set_scrollback_lines(config.scrollback_lines);
				screen
			},
			None => Screen::restore(&screen, config.clone())
				.unwrap_or_else(|_| Screen::with_config(size.0, size.1, config)),
		};
		let surfaces = self.shared.session.lock().looks.surfaces;
		screen.set_surface_env(surfaces);
		if let Some(news) = news {
			news.apply(&mut screen);
		}
		let term =
			Terminal::remote(screen, PaneLink { pane, shared: Arc::clone(&self.shared) }, &inbox);
		Some(TakenTerminal { term, instance, restart_id })
	}

	/// Replaying a checkpoint can rebuild a large surface tree and read
	/// referenced blobs from disk. Neither belongs on the window thread
	/// or inside the pane lock.
	#[cfg(native)]
	fn restore_later(
		&self,
		pane: u64,
		bytes: Bytes,
		size: (u16, u16),
		config: Config,
		tx: Sender<Box<Screen>>,
	) {
		let shared = Arc::downgrade(&self.shared);
		stencil_thread::pool(stencil_thread::Qos::User).spawn(move || {
			if !tx.is_disconnected() {
				let screen = crate::unwind::isolate(
					"snapshot",
					pane,
					std::panic::AssertUnwindSafe(|| Screen::restore(&bytes, config.clone()).ok()),
				)
				.flatten()
				.unwrap_or_else(|| Screen::with_config(size.0, size.1, config));
				let _ = tx.send(Box::new(screen));
			}
			if let Some(shared) = shared.upgrade() {
				shared.panes.lock().restoring -= 1;
				// Even a superseded snapshot freed a slot for another pane.
				shared.notify(Capability::Session);
				shared.wake();
			}
		});
	}

	/// The panes in the order the window wants their screens, the first
	/// `shown` on screen now (the focused one first): a daemon of the pull
	/// level ([`wire::PULL_LEVEL`]) sends their screens in this order, and
	/// the network service sends the shown ones' output ahead of the rest.
	/// Only listed panes are pulled, except that an empty order explicitly
	/// requests all screens in the daemon's order. Mirrors already held
	/// sync again after reconnecting even without a call here.
	pub fn prioritize(&self, order: &[u64], shown: usize) {
		self.shared.schedule(|panes, out| {
			panes.pull.prioritize(order, shown, order.is_empty(), out);
		});
	}

	/// [`Self::prioritize`] for a window's layout: only the panes it names
	/// (every pane it can show) are pulled, so an empty layout pulls none,
	/// not every pane in the daemon's order.
	pub(crate) fn prioritize_layout(&self, order: &[u64], shown: usize) {
		self.shared.schedule(|panes, out| {
			panes.pull.prioritize(order, shown, false, out);
		});
	}

	/// The view scrolled to the top of pane `pane`'s scrollback: its next
	/// older page comes as an [`Update::History`], if the daemon has one
	/// (pull level).
	pub fn want_history(&self, pane: u64) {
		self
			.shared
			.schedule(|panes, out| panes.pull.want(pane, out));
	}

	/// Whether pane `pane`'s mirror is current: its screen came on this
	/// connection (from a daemon of the pull level, it was synced) and no
	/// reconnect left it behind since.
	pub fn in_sync(&self, pane: u64) -> bool {
		self.shared.panes.lock().pull.in_sync(pane)
	}

	/// Whether pane `pane`'s screen came and waits for
	/// [`Client::take_terminal`].
	pub fn screen_waits(&self, pane: u64) -> bool {
		self.shared.panes.lock().waits(pane)
	}

	/// Whether taking this pending screen can make progress. In particular
	/// don't sort a session's entire queue and clone a config for every
	/// pane on every frame while all decoder slots are busy.
	pub(crate) fn screen_ready(&self, pane: u64) -> bool {
		let panes = self.shared.panes.lock();
		#[cfg(native)]
		{
			let Some(pending) = panes
				.map
				.get(&pane)
				.and_then(|state| state.pending.as_ref())
			else {
				return false;
			};
			match &pending.restoring {
				Some(rx) => !rx.is_empty(),
				None => panes.restoring < RESTORE_JOBS,
			}
		}
		#[cfg(wasm)]
		panes.waits(pane)
	}

	/// Whether the daemon runs pane `pane` and its screen is still to come
	/// or waits for [`Client::take_terminal`]: the window must not start
	/// that pane, whose program runs there (a `Request::Spawn` of its id
	/// would end it). A daemon of the pull level ([`wire::PULL_LEVEL`])
	/// sends a screen only once the window asks, and until it listed the
	/// panes it runs every pane counts.
	pub fn screen_due(&self, pane: u64) -> bool {
		let panes = self.shared.panes.lock();
		panes.waits(pane) || panes.pull.runs(pane)
	}

	/// Takes `reply` as if the daemon sent it (window tests).
	#[cfg(all(test, desktop))]
	pub(crate) fn hear(&self, reply: Reply) {
		self.shared.apply(reply);
	}

	/// Closes this window for good, not as the app quits: unless another
	/// window holds its key ([`Client::viewers`]), the daemon ends that
	/// key's programs and forgets its structure, so no launch reopens it.
	pub fn close_window(&self) {
		self.shared.send(&Request::CloseWindow);
	}

	/// Has the daemon tell this window who else views its sessions
	/// ([`Client::viewers`]).
	pub fn follow_viewers(&self) {
		self.shared.offer(Offer::Viewers);
	}

	/// Who else views the window's sessions, as the daemon last said
	/// ([`Client::follow_viewers`]); nobody from a daemon older than
	/// [`wire::VIEWERS_LEVEL`].
	pub fn viewers(&self) -> wire::Viewers {
		self.shared.session.lock().viewers.clone()
	}

	/// The window's user asked for the sessions it shows here, or has them
	/// on screen ([`Request::Viewed`]): from now on another window of the
	/// key closing for good ends none of them.
	pub fn viewed(&self) {
		let bit = Offer::Viewed as u8;
		if self.shared.meta.offers.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
			self.shared.send(&Request::Viewed);
		}
	}

	/// Ends pane `pane`'s program.
	pub fn kill(&self, pane: u64) {
		self.forget(pane);
		self.shared.send(&Request::Kill { pane });
	}

	/// Forgets pane `pane` without ending it (another window closed it).
	pub fn forget(&self, pane: u64) {
		let mut panes = self.shared.panes.lock();
		self.shared.discard_inbox(&mut panes, pane);
		panes.forget(pane);
	}

	/// What the daemon's prompt engine sent for pane `pane` since the last
	/// call ([`Update::Prompt`]) or since its screen came; `None` when
	/// nothing did.
	pub fn take_prompt(&self, pane: u64) -> Option<PromptNews> {
		// While a replacement is restoring, the screen still on display
		// belongs to the previous snapshot, not to this prompt.
		self
			.shared
			.panes
			.lock()
			.map
			.get_mut(&pane)
			.filter(|state| state.pending.is_none())?
			.prompt
			.take()
	}

	/// Gives every native prompt of the daemon `config`, and those started
	/// from now on, ending any preview ([`Client::prompt_preview`]).
	pub fn prompt_config(&self, config: PromptConfig) {
		{
			let looks = &mut self.shared.session.lock().looks;
			looks.prompt.clone_from(&config);
			looks.preview = None;
		}
		self.shared.send(&Request::PromptConfig(config));
	}

	/// Shows every native prompt of the daemon (and those started
	/// meanwhile) as `preview` says, without it being the config
	/// ([`Client::prompt_config`]); `None` ends the preview.
	pub fn prompt_preview(&self, preview: Option<PromptConfig>) {
		self
			.shared
			.session
			.lock()
			.looks
			.preview
			.clone_from(&preview);
		self.shared.send(&Request::PromptPreview(preview));
	}

	/// Starts `spawn`'s program in the daemon without a terminal here (a
	/// script's pane: windows show it, [`Client::capture`] reads it); a
	/// failure arrives as [`Update::Failed`].
	pub fn start(&self, spawn: Spawn) {
		self.shared.send(&Request::Spawn(spawn));
	}

	/// Writes `bytes` to pane `pane`'s program as they are.
	pub fn input(&self, pane: u64, bytes: &[u8]) {
		self
			.shared
			.send(&Request::Input { pane, bytes: Bytes::copy_from_slice(bytes) });
	}

	/// Resizes pane `pane` to `cols`×`rows` over a `width`×`height` pixel
	/// grid (0: unknown); the daemon ignores it while another client's
	/// sizes apply (it has focus).
	pub fn resize(&self, pane: u64, cols: u16, rows: u16, width: u16, height: u16) {
		self
			.shared
			.send(&Request::Resize { pane, cols, rows, width, height });
	}

	/// Keeps pane `pane` after its program exits (its screen and status stay
	/// until it is killed), or lets it go as usual.
	pub fn set_keep_open(&self, pane: u64, on: bool) {
		self.shared.send(&Request::SetKeepOpen { pane, on });
	}

	/// Whether the negotiated protocol supports pane hibernation. Replays
	/// also deliver the asynchronous replies recorded at this level.
	pub fn hibernates(&self) -> bool {
		self.shared.level() >= wire::HIBERNATE_LEVEL
	}

	/// Sends a hibernation request bound to the current connection generation,
	/// only to a daemon that understands it.
	fn send_sleep(&self, request: impl FnOnce() -> Request) -> bool {
		if !self.hibernates() {
			return false;
		}
		let generation = self.shared.meta.pull_gen.load(Ordering::Relaxed);
		self.shared.send_gen(&request(), generation);
		true
	}

	/// Asks the daemon to stop `pane` and page its surface to disk. Returns
	/// whether the request went out; [`Update::SleepAnswer`] gives the result.
	pub fn hibernate(&self, pane: u64) -> bool {
		let id = self.shared.subsystems().answers.next_id();
		self.send_sleep(|| Request::Hibernate { id, pane })
	}

	/// Asks the daemon to wake `pane`. Returns whether the request went out;
	/// [`Update::SleepAnswer`] gives the result.
	pub fn wake(&self, pane: u64) -> bool {
		let id = self.shared.subsystems().answers.next_id();
		self.send_sleep(|| Request::Wake { id, pane })
	}

	/// Asks to pin `pane` awake (`on`) or release it. Returns whether the
	/// request went out; [`Update::SleepAnswer`] gives the result.
	pub fn set_keep_awake(&self, pane: u64, on: bool) -> bool {
		let id = self.shared.subsystems().answers.next_id();
		self.send_sleep(|| Request::SetKeepAwake { id, pane, on })
	}

	/// Waits for a script's hibernation command, correlated by request `id`,
	/// without consuming window updates.
	#[cfg(native)]
	pub(super) fn sleep_command(&self, request: impl FnOnce(u64) -> Request) -> io::Result<()> {
		let (tx, rx) = flume::bounded(1);
		let id = {
			let mut subsystems = self.shared.subsystems();
			let id = subsystems.answers.next_id();
			subsystems.sleep.insert(id, tx);
			id
		};
		if !self.send_sleep(|| request(id)) {
			self.shared.subsystems().sleep.remove(&id);
			return Err(io::Error::new(
				io::ErrorKind::Unsupported,
				"the session daemon predates hibernation: restart it (Restart session daemon) first",
			));
		}
		match rx.recv_timeout(QUERY) {
			Ok(None) => Ok(()),
			Ok(Some(error)) => Err(io::Error::other(error)),
			Err(RecvTimeoutError::Timeout) => {
				self.shared.subsystems().sleep.remove(&id);
				Err(io::Error::new(
					io::ErrorKind::TimedOut,
					stencil_i18n::tr!("daemon.client.session_did_answer_2",).into_owned(),
				))
			},
			Err(RecvTimeoutError::Disconnected) => Err(io::Error::new(
				io::ErrorKind::ConnectionAborted,
				stencil_i18n::tr!("daemon.client.session_went_away",).into_owned(),
			)),
		}
	}

	/// Sends input to a sleeping pane (waking it on the daemon), or holds it
	/// while input is held across a disconnect.
	pub fn asleep_input(&self, pane: u64, bytes: &[u8]) {
		{
			let mut session = self.shared.session.lock();
			if session.held.on {
				session.held.keep(pane, bytes);
				return;
			}
		}
		self
			.shared
			.send(&Request::Input { pane, bytes: Bytes::copy_from_slice(bytes) });
	}

	/// Sends a paste to a sleeping pane (waking it on the daemon), or holds
	/// its text bytes while input is held across a disconnect.
	pub fn asleep_paste(&self, pane: u64, text: &str, flavors: Vec<(String, Vec<u8>)>) {
		{
			let mut session = self.shared.session.lock();
			if session.held.on {
				if !text.is_empty() {
					session.held.keep(pane, text.as_bytes());
				}
				return;
			}
		}
		self.shared.paste(pane, text, flavors);
	}

	/// Whether pane input is currently held across a disconnect.
	pub fn holds_input(&self) -> bool {
		self.shared.session.lock().held.on
	}

	/// Asks the daemon for image blobs `ids` for pane `pane` (e.g. a frozen
	/// mirror), if the daemon supports [`wire::BLOBS_LEVEL`].
	pub fn want_blobs(&self, pane: u64, ids: Vec<String>) {
		if self.shared.level() >= wire::BLOBS_LEVEL {
			self.shared.send(&Request::Blobs { pane, ids });
		}
	}

	/// Registers `inbox` to receive [`wire::Reply::Blob`]s for sleeping pane
	/// `pane` without reinstating a live output inbox.
	pub fn register_cold_inbox(&self, pane: u64, inbox: &Inbox) {
		self
			.shared
			.panes
			.lock()
			.map
			.entry(pane)
			.or_default()
			.cold_inbox = Some(inbox.clone());
	}

	/// Unregisters sleeping pane `pane`'s cold blob inbox.
	pub fn unregister_cold_inbox(&self, pane: u64) {
		if let Some(state) = self.shared.panes.lock().map.get_mut(&pane) {
			state.cold_inbox = None;
		}
	}

	/// Requests cold chunk `chunk` of `snapshot` as an [`Update::SurfaceChunk`].
	/// Returns whether the request went out.
	pub fn surface_chunk(&self, pane: u64, snapshot: u64, chunk: u32) -> bool {
		self.send_sleep(|| Request::SurfaceChunk { pane, snapshot, chunk })
	}

	/// Syncs an evicted sleeping mirror afresh once the window shows it
	/// again ([`Client::prioritize`]). A newer live screen stays intact.
	pub fn drop_hibernated_mirror(&self, pane: u64) {
		self.shared.panes.lock().pull.evict_hibernated(pane);
	}

	/// Shows window `@window` of the tmux session the tmux client in pane
	/// `pane` shows (a click on its native status line); a daemon before
	/// [`wire::TMUX_LEVEL`] never told the window about it.
	pub fn tmux_window(&self, pane: u64, window: u32) {
		if self.shared.level() >= wire::TMUX_LEVEL {
			self.shared.send(&Request::TmuxWindow { pane, window });
		}
	}

	/// Makes the tmux pane daemon pane `pane` mirrors the active pane of its
	/// window (a click into its overlay), so typing reaches its program.
	pub fn tmux_pane(&self, pane: u64) {
		if self.shared.level() >= wire::TMUX_LEVEL {
			self.shared.send(&Request::TmuxPane { pane });
		}
	}

	/// Whether pane `pane` stays after its program exits: a window keeps
	/// showing it rather than closing it.
	pub fn keeps_open(&self, pane: u64) -> bool {
		self
			.shared
			.panes
			.lock()
			.map
			.get(&pane)
			.is_some_and(|state| state.kept)
	}

	/// Presses the key `combo` names in pane `pane` (`Up`, `Ctrl+c`, `A`;
	/// see [`wire::parse_combo`]), encoded in its program's keyboard modes.
	///
	/// # Errors
	/// When `combo` names no key.
	pub fn key(&self, pane: u64, combo: &str) -> Result<(), String> {
		let (key, mods) = wire::parse_combo(combo).ok_or_else(|| {
			stencil_i18n::tr!("daemon.client.unknown_key", combo = stencil_i18n::Arg::display(&combo),)
		})?;
		self.shared.send(&Request::Key { pane, key, mods });
		Ok(())
	}

	/// A pointer event in pane `pane` at cell `col`,`row`, reported when
	/// its program tracks the mouse.
	pub fn mouse(
		&self,
		pane: u64,
		action: MouseAction,
		button: Option<MouseButton>,
		col: u16,
		row: u16,
		mods: Mods,
	) {
		self
			.shared
			.send(&Request::Mouse { pane, action, button, col, row, mods });
	}

	/// Pastes `text` and its clipboard flavors into `pane`, as a live terminal
	/// does.
	pub fn paste(&self, pane: u64, text: &str, flavors: Vec<(String, Vec<u8>)>) {
		self.shared.paste(pane, text, flavors);
	}

	/// Waits for the daemon to deliver or reject a script's input. Unlike a
	/// regular inspection this can span program shutdown and a full wake.
	#[cfg(native)]
	pub(super) fn input_fence(&self, pane: u64) -> io::Result<()> {
		self.inspect_within(Duration::from_secs(60))?;
		self.input_result(pane)
	}

	/// Takes the first rejection of a script's input batch, retiring all of
	/// its errors together so a later send cannot inherit one.
	#[cfg(native)]
	fn input_result(&self, pane: u64) -> io::Result<()> {
		let mut refused = None;
		self.shared.session.lock().updates.retain_mut(|update| {
			if let Update::SleepAnswer { pane: of, error, input: true } = update
				&& *of == pane
				&& error.is_some()
			{
				if refused.is_none() {
					refused = error.take();
				}
				return false;
			}
			true
		});
		refused.map_or(Ok(()), |error| Err(io::Error::other(error)))
	}

	/// What runs in the daemon: the structure, every pane and every client.
	///
	/// # Errors
	/// When the daemon does not answer in time or the connection drops.
	pub fn inspect(&self) -> io::Result<Inspect> {
		self.inspect_within(QUERY)
	}

	/// Asks for the current state with the deadline of the calling operation.
	fn inspect_within(&self, timeout: Duration) -> io::Result<Inspect> {
		match self.ask(|id| Request::Inspect { id }, Some(timeout))? {
			Reply::Inspect { inspect, .. } => Ok(inspect),
			_ => Err(unexpected()),
		}
	}

	/// Pane `pane`'s program and the job in front of its terminal.
	///
	/// # Errors
	/// When there is no such pane, the daemon does not answer in time or the
	/// connection drops.
	pub fn process(&self, pane: u64) -> io::Result<ProcessInfo> {
		match self.ask(|id| Request::Process { id, pane }, Some(QUERY))? {
			Reply::Process { process, .. } => Ok(process),
			_ => Err(unexpected()),
		}
	}

	/// Writes `bytes` at `offset` of `path` on the daemon's host (offset 0
	/// starts the file afresh; `done` puts it in place, of Unix permission
	/// bits `mode` from [`wire::TRANSFER_LEVEL`], else as the user's alone,
	/// mode 0600). `path` is absolute, or `~`/`~/…`/relative to the daemon
	/// user's home. Daemons before [`wire::PUT`] do not answer.
	///
	/// # Errors
	/// When the daemon cannot write it (a chunk out of order, no such
	/// directory), does not answer in time or the connection drops.
	pub fn put(
		&self,
		path: &str,
		offset: u64,
		bytes: Bytes,
		done: bool,
		mode: Option<u32>,
	) -> io::Result<()> {
		let path = path.to_owned();
		let put = |id| Request::Put { id, path, offset, bytes, done, mode };
		match self.ask(put, Some(PUT_WAIT))? {
			Reply::Put { .. } => Ok(()),
			_ => Err(unexpected()),
		}
	}

	/// Copies `source` to `path` on the daemon's host in [`wire::PUT_CHUNK`]
	/// pieces ([`Client::put`]; `mode`: the file's permission bits, `None`
	/// the user's alone), telling `progress` the bytes sent so far after
	/// each; an empty source still makes the file. Returns the bytes sent.
	///
	/// # Errors
	/// When `source` cannot be read or a put fails.
	pub fn upload(
		&self,
		path: &str,
		mode: Option<u32>,
		source: &mut impl io::Read,
		progress: &mut dyn FnMut(u64),
	) -> io::Result<u64> {
		let mut sent = 0u64;
		let mut chunk = vec![0; wire::PUT_CHUNK];
		let mut filled = fill(source, &mut chunk)?;
		loop {
			// The source's end is known before the chunk goes, so the last
			// chunk says `done` and an empty source still makes the file.
			let bytes = Bytes::copy_from_slice(&chunk[..filled]);
			let next = if filled == wire::PUT_CHUNK {
				fill(source, &mut chunk)?
			} else {
				0
			};
			let done = next == 0;
			self.put(path, sent, bytes, done, mode)?;
			sent += filled as u64;
			progress(sent);
			if done {
				return Ok(sent);
			}
			filled = next;
		}
	}

	/// Pane `pane`'s screen as `format`, with the extras selected by `what`.
	///
	/// # Errors
	/// When there is no such pane, the daemon does not answer in time or the
	/// connection drops.
	pub fn capture(
		&self,
		pane: u64,
		format: CaptureFormat,
		what: stencil_term::Capture,
	) -> io::Result<String> {
		match self.ask(
			|id| Request::Capture {
				id,
				pane,
				format,
				scrollback: what.scrollback,
				surfaces: what.surfaces,
			},
			Some(QUERY),
		)? {
			Reply::Capture { text, .. } => Ok(text),
			_ => Err(unexpected()),
		}
	}

	/// Requests a search of `snapshot` without waking `pane`, excluding
	/// `loaded` chunks. Returns whether sent; [`Update::SurfaceSearch`]
	/// carries the answer with the window's query generation `id`.
	pub fn surface_search(
		&self,
		id: u64,
		pane: u64,
		snapshot: u64,
		query: &str,
		case_sensitive: bool,
		loaded: Vec<u32>,
	) -> bool {
		self.send_sleep(|| Request::SurfaceSearch {
			id,
			pane,
			snapshot,
			query: query.to_owned(),
			case_sensitive,
			loaded,
		})
	}

	/// Waits until pane `pane` meets `until`, at most `timeout` (`None`: as
	/// long as it takes); the program's exit status for [`Until::Exit`].
	///
	/// # Errors
	/// When there is no such pane, it is killed or can no longer meet the
	/// condition, the time runs out or the connection drops.
	pub fn wait(
		&self,
		pane: u64,
		until: Until,
		timeout: Option<Duration>,
	) -> io::Result<Option<i32>> {
		// The daemon answers a wait once the condition is met, so running
		// out of time is the condition still unmet, not a silent daemon.
		match self.ask_within(|id| Request::Wait { id, pane, until }, timeout)? {
			Some(Reply::Waited { status, .. }) => Ok(status),
			Some(_) => Err(unexpected()),
			None => Err(wait_timed_out(pane, until, timeout.unwrap_or_default())),
		}
	}

	/// Runs the browser automation op `json` (see the
	/// [module docs](super#browser-automation)) in a window, waiting at most
	/// `timeout` (`None`: as long as it takes); the answer's JSON, `{"ok": …}`
	/// or `{"error": …}`.
	///
	/// # Errors
	/// When the time runs out or the connection drops.
	pub fn browser(&self, json: &str, timeout: Option<Duration>) -> io::Result<String> {
		match self.ask(|id| Request::Browser { id, json: json.to_owned() }, timeout)? {
			Reply::Browser { json, .. } => Ok(json),
			_ => Err(unexpected()),
		}
	}

	/// Answers the browser op the daemon relayed as call `call`
	/// ([`Update::BrowserCall`]) with `json`.
	pub fn answer_browser(&self, call: u64, json: String) {
		self.shared.send(&Request::BrowserAnswer { call, json });
	}

	/// Tells the daemon this window runs browser ops ([`Request::Browsers`]):
	/// only then does it get [`Update::BrowserCall`]s.
	pub fn offer_browsers(&self) {
		self.shared.offer(Offer::Browsers);
	}

	/// Requires a daemon new enough for the requested control relay feature.
	///
	/// # Errors
	/// When the daemon predates `level` and needs to restart.
	pub(super) fn require_control_level(&self, level: u32) -> io::Result<()> {
		if self.level() >= level {
			return Ok(());
		}
		Err(io::Error::new(
			io::ErrorKind::Unsupported,
			stencil_i18n::tr!("daemon.cli.session_predates_control_relay").into_owned(),
		))
	}

	/// Runs the control-protocol command line `line` in the window showing
	/// this client's window key (see the [module docs](super#control-relay)),
	/// waiting at most `timeout` (`None`: as long as it takes); the reply line.
	///
	/// # Errors
	/// When the daemon predates control lines, refuses this one, does not
	/// answer in time, or the connection drops.
	pub fn control(&self, line: &str, timeout: Option<Duration>) -> io::Result<String> {
		self.require_control_level(wire::CONTROL_LEVEL)?;
		match self.ask(|id| Request::Control { id, line: line.to_owned() }, timeout)? {
			Reply::Control { reply, .. } => Ok(reply),
			_ => Err(unexpected()),
		}
	}

	/// Answers the control line the daemon relayed as call `call`
	/// ([`Update::ControlCall`]) with the reply line `reply`.
	pub fn answer_control(&self, call: u64, reply: String) {
		self.shared.send(&Request::ControlAnswer { call, reply });
	}

	/// Tells the daemon this window runs relayed control lines
	/// ([`Request::Controls`]): only then does it get
	/// [`Update::ControlCall`]s.
	pub fn take_controls(&self) {
		self.shared.offer(Offer::Controls);
	}

	/// Tells the daemon this window starts Tern again when a restart asks
	/// ([`Request::Relaunches`]): only then does it get
	/// [`Update::Relaunch`].
	pub fn offer_relaunch(&self) {
		self.shared.offer(Offer::Relaunches);
	}

	/// Tells the daemon this window hosts the live audio of the panes it
	/// shows ([`Request::LiveAudio`]): a desktop Tern on another machine
	/// then gets [`Update::LiveCall`]s.
	pub fn offer_live_audio(&self) {
		self.shared.offer(Offer::LiveAudio);
	}

	/// Answers query `op` of pane `pane`'s live audio call `call`
	/// ([`Update::LiveCall`]): with the SDP offer, or why it failed.
	pub fn answer_live(
		&self,
		pane: u64,
		call: String,
		op: wire::LiveOp,
		sdp: Option<String>,
		error: Option<String>,
	) {
		self
			.shared
			.send(&Request::LiveReply { pane, call, op, sdp, error });
	}

	/// Tells pane `pane`'s program what its live audio call `call` does
	/// ([`Request::LiveEvent`]).
	pub fn tell_live(&self, pane: u64, call: String, event: wire::LiveEvent) {
		self.shared.send(&Request::LiveEvent { pane, call, event });
	}

	/// Restarts Tern on this machine as it is installed now
	/// ([`Request::Restart`], `tern restart`): the daemon's windows start
	/// again (those that hang are ended), and the daemon becomes the build
	/// installed where it started from when that changed. Returns once the
	/// daemon answered, after the windows left or [`wire::RESTART_WAIT`]
	/// passed, and, when it hands itself over, once it did (this connection
	/// then closed).
	///
	/// # Errors
	/// When the daemon refuses, cannot hand itself over (saying why), does
	/// not answer or hand over in time, or the connection drops before it
	/// answered.
	#[cfg(native)]
	pub fn restart(&self) -> io::Result<Restarted> {
		let (tx, rx) = flume::unbounded();
		let id = self.shared.subsystems().answers.insert(tx);
		self.shared.send(&Request::Restart { id });
		let outcome = match rx.recv_timeout(wire::RESTART_WAIT + QUERY) {
			Ok(Reply::Restart { windows, failed, kept: Some(why), .. }) => {
				Ok(Restarted { windows, failed, kept: Some(why) })
			},
			// The handover closes the connection; one that failed says why.
			Ok(Reply::Restart { windows, failed, kept: None, .. }) => match rx.recv_timeout(RESTART) {
				Err(RecvTimeoutError::Disconnected) => Ok(Restarted { windows, failed, kept: None }),
				Ok(Reply::Error { error, .. }) => Err(io::Error::other(error)),
				Ok(_) => Err(unexpected()),
				Err(RecvTimeoutError::Timeout) => Err(io::Error::new(
					io::ErrorKind::TimedOut,
					stencil_i18n::tr!("daemon.client.session_did_restart",).into_owned(),
				)),
			},
			Ok(Reply::Error { error, .. }) => Err(io::Error::other(error)),
			Ok(_) => Err(unexpected()),
			Err(RecvTimeoutError::Timeout) => Err(io::Error::new(
				io::ErrorKind::TimedOut,
				stencil_i18n::tr!("daemon.client.session_did_answer_2",).into_owned(),
			)),
			Err(RecvTimeoutError::Disconnected) => Err(io::Error::new(
				io::ErrorKind::ConnectionAborted,
				stencil_i18n::tr!("daemon.client.session_went_away",).into_owned(),
			)),
		};
		self.shared.subsystems().answers.remove(id);
		outcome
	}

	/// Asks the daemon to stop for its user, keeping its sessions
	/// ([`Request::Shutdown`]); `confirmed`: the user said yes to a
	/// question that named the programs it ends. What the daemon made of
	/// it ([`wire::Stop`]): it stops (this connection then hears
	/// [`Reply::Quit`] and ends), wants the user asked first, or will not
	/// and says why.
	///
	/// # Errors
	/// When the daemon is older than [`wire::TRAY_LEVEL`], this client is
	/// on another machine, the daemon does not answer, or the connection
	/// drops first.
	pub fn shutdown(&self, confirmed: bool) -> Result<wire::Stop, String> {
		self.serves_tray()?;
		match self.ask(|id| Request::Shutdown { id, confirmed }, Some(QUERY)) {
			Ok(Reply::Shutdown { outcome, .. }) => Ok(outcome),
			Ok(_) => Err(unexpected().to_string()),
			Err(error) => Err(error.to_string()),
		}
	}

	/// Waits for the daemon serving `socket`, which said it stops
	/// ([`Client::shutdown`]), to be gone (`tern daemon stop`): first for
	/// this connection to end, which it does once the windows the daemon
	/// told to quit left or [`wire::RESTART_WAIT`] passed, then for its
	/// socket and lock ([`gone_within`]).
	///
	/// # Errors
	/// When the daemon is still there after that wait and [`STOP`].
	#[cfg(native)]
	pub(in crate::daemon) fn await_stop(&self, socket: &Path) -> Result<(), String> {
		let deadline = Instant::now() + wire::RESTART_WAIT + STOP;
		while !self.quit_requested() && Instant::now() < deadline {
			thread::sleep(Duration::from_millis(10));
		}
		if gone_within(socket, STOP) {
			Ok(())
		} else {
			Err(String::from("the session daemon did not stop"))
		}
	}

	/// Asks the daemon to have a window on its machine show `what`
	/// ([`Request::Show`]): the focused one, else the first, or for a pane
	/// one that holds it. `Ok(false)` when no window is attached there.
	///
	/// # Errors
	/// When the daemon is older than [`wire::TRAY_LEVEL`], refuses (only
	/// its tray and command lines on its machine may ask), does not answer,
	/// or the connection drops first.
	pub fn show(&self, what: wire::Show) -> Result<bool, String> {
		self.serves_tray()?;
		match self.ask(|id| Request::Show { id, what }, Some(QUERY)) {
			Ok(Reply::Shown { window, .. }) => Ok(window),
			Ok(_) => Err(unexpected().to_string()),
			Err(error) => Err(error.to_string()),
		}
	}

	/// Stops the daemon as a stop signal would ([`Request::Stop`]: its
	/// programs end, its state stays for the next one) and waits up to
	/// `within` for it to let go of `socket`, the one it serves. Whether it
	/// did. A daemon heeds only a local window's.
	#[cfg(native)]
	pub fn stop(&self, socket: &Path, within: Duration) -> bool {
		self.shared.send(&Request::Stop);
		gone_within(socket, within)
	}

	/// Whether the daemon told this client to quit ([`Reply::Quit`]) or a
	/// local connection to it ended: a tray exits on either. The wake
	/// ([`Client::set_wake`]) fires as it turns true, and a summary feed
	/// ([`Client::attend`]) ends.
	pub fn quit_requested(&self) -> bool {
		self.shared.meta.quit.load(Ordering::Relaxed)
	}

	/// Whether the daemon is of [`wire::TRAY_LEVEL`]: an older one would
	/// never answer a tray's questions.
	fn serves_tray(&self) -> Result<(), String> {
		if self.shared.level() < wire::TRAY_LEVEL {
			return Err(String::from(
				"the session daemon is an older Tern's: restart it (Restart session daemon) first",
			));
		}
		Ok(())
	}

	/// Send a keyed event to the pane's host service.
	pub fn plugin_ui_input(&self, pane: u64, input: tern_plugins::replica::UiInput) {
		self.shared.send(&Request::PluginUiInput { pane, input });
	}

	/// Tells the daemon this window's own settings a plugin UI may read
	/// (JSON), for the VMs it runs here; nothing to a daemon older than
	/// [`wire::NAMED_UI_LEVEL`].
	pub fn viewer_settings(&self, settings: String) {
		if self.shared.level() >= wire::NAMED_UI_LEVEL {
			self.shared.send(&Request::ViewerSettings(settings));
		}
	}

	/// Asks the daemon that owns pane `pane` (its own id) for a directory
	/// capability of plugin `plugin`'s UI entry `entry`; the daemon checks
	/// its own approvals and answers [`Update::CapAnswer`]. False (nothing
	/// sent) when the daemon is older than [`wire::NAMED_UI_LEVEL`].
	pub fn cap_call(
		&self,
		ticket: u64,
		plugin: &str,
		entry: &str,
		pane: u64,
		query: String,
	) -> bool {
		let answers = self.shared.level() >= wire::NAMED_UI_LEVEL;
		if answers {
			self.shared.send(&Request::CapCall {
				ticket,
				plugin: plugin.to_owned(),
				entry: entry.to_owned(),
				pane,
				query,
			});
		}
		answers
	}

	/// Hands `data` (JSON), a message from plugin `plugin`'s window half
	/// (`cx.hosts:send`), to its host half at the daemon, which answers
	/// [`Update::PluginAnswer`] with `ticket`. False (nothing sent) when the
	/// daemon is older than [`wire::PLUGIN_MESSAGE_LEVEL`].
	pub fn plugin_message(&self, ticket: u64, plugin: &str, data: String) -> bool {
		let answers = self.shared.level() >= wire::PLUGIN_MESSAGE_LEVEL;
		if answers {
			self
				.shared
				.send(&Request::PluginMessage { ticket, plugin: plugin.to_owned(), data });
		}
		answers
	}

	/// Send one step of this window's private bundled view `view` to the
	/// daemon that owns its data.
	pub fn bundled_view(&self, view: u64, op: &tern_plugins::replica::ViewOp) {
		match op.encode() {
			Ok(packet) => self
				.shared
				.send(&Request::BundledView { view, packet: packet.into() }),
			Err(error) => tracing::warn!(view, %error, "bundled view step dropped"),
		}
	}

	/// Request a complete model or browser image after attaching or missing
	/// updates.
	pub fn plugin_ui_sync(&self, pane: u64, headless: bool) {
		self.shared.send(&Request::PluginUiSync { pane, headless });
	}

	/// Sends pane `pane`'s lens block `block` the event `event` (JSON) from
	/// its native surface; the new view arrives as [`Update::LensView`].
	pub fn block_event(&self, pane: u64, block: u32, event: String) {
		self
			.shared
			.send(&Request::BlockEvent { pane, block, event });
	}

	/// Whether the daemon (as its last welcome said) hands a click on a
	/// widget card's button to its plugins ([`wire::WIDGET_ACTION_LEVEL`]).
	pub fn runs_widget_actions(&self) -> bool {
		self.shared.level() >= wire::WIDGET_ACTION_LEVEL
	}

	/// Whether the daemon (as its last welcome said) hands the value a widget
	/// card's slider was let go at to its plugins
	/// ([`wire::WIDGET_SLIDER_LEVEL`]).
	pub fn runs_widget_sliders(&self) -> bool {
		self.shared.level() >= wire::WIDGET_SLIDER_LEVEL
	}

	/// Hands `action`, a click on a button of plugin `plugin`'s widget card
	/// or the value its slider was let go at, to the plugin's host half
	/// ([`Request::WidgetAction`]); nothing to a daemon that predates it
	/// ([`Self::runs_widget_actions`], [`Self::runs_widget_sliders`]).
	pub fn widget_action(&self, plugin: &str, action: tern_plugins::widget::WidgetAction) {
		let runs = if action.value.is_some() {
			self.runs_widget_sliders()
		} else {
			self.runs_widget_actions()
		};
		if !runs {
			return;
		}
		self.shared.send(&Request::WidgetAction {
			plugin: plugin.to_owned(),
			widget: action.widget,
			row:    action.row,
			act:    action.act,
			value:  action.value,
		});
	}

	/// Gives this window's resolved locale to the daemon's host plugins, if
	/// the daemon understands [`Request::PluginLocale`].
	#[cfg(native)]
	pub(crate) fn set_plugin_locale(&self, locale: &stencil_i18n::Locale) {
		if self.level() >= wire::PLUGIN_LOCALE_LEVEL {
			self.shared.send(&Request::PluginLocale(locale.clone()));
		}
	}

	/// Asks the daemon to reload every plugin ([`Request::PluginReload`]);
	/// the new catalog arrives as [`Update::Plugins`].
	pub fn reload_plugins(&self) {
		let id = self.shared.subsystems().answers.next_id();
		self
			.shared
			.send(&Request::PluginReload { id, plugin: String::new() });
	}

	/// Asks the daemon to reload plugin `plugin`, or every plugin when it is
	/// empty ([`Request::PluginReload`]), and waits at most `timeout` for
	/// the new catalog (JSON).
	///
	/// # Errors
	/// When the time runs out or the connection drops.
	pub fn reload_plugins_and_wait(&self, plugin: &str, timeout: Duration) -> io::Result<String> {
		let plugin = plugin.to_owned();
		match self.ask(|id| Request::PluginReload { id, plugin }, Some(timeout))? {
			Reply::Plugins { catalog, .. } => Ok(catalog),
			_ => Err(unexpected()),
		}
	}

	/// Tells the daemon this window takes relayed opens ([`Request::Opens`]):
	/// only then does it get [`Update::OpenCall`]s.
	pub fn take_opens(&self) {
		self.shared.offer(Offer::Opens);
	}

	/// Answers the open the daemon relayed as call `call`
	/// ([`Update::OpenCall`]) with `reply` (`open::Reply` JSON).
	pub fn answer_open(&self, call: u64, reply: String) {
		self.shared.send(&Request::OpenAnswer { call, reply });
	}

	/// Has the daemon relay the open `request` (`open::Request` JSON) to a
	/// window that takes opens ([`Request::Open`]); its answers arrive on
	/// the returned [`RelayedOpen`].
	pub fn relay_open(&self, request: String) -> RelayedOpen {
		let (tx, rx) = flume::unbounded();
		let id = self.shared.subsystems().answers.insert(tx);
		self.shared.send(&Request::Open { id, request });
		RelayedOpen { id, rx, shared: Arc::clone(&self.shared) }
	}

	/// Whether `other` is this very connection (clones share it).
	pub fn same(&self, other: &Self) -> bool {
		Arc::ptr_eq(&self.shared, &other.shared)
	}

	/// Subscribes to `events` (replacing an earlier subscription); they
	/// arrive on the feed ([`Request::Subscribe`]), which ends the
	/// subscription when dropped.
	pub fn subscribe(&self, events: Events) -> EventFeed {
		let (tx, rx) = flume::unbounded();
		self.shared.session.lock().feed = Some((events, tx));
		self.shared.send(&Request::Subscribe { events });
		EventFeed(rx)
	}

	/// Follows what the daemon's panes ask of their user
	/// ([`Request::Attention`]): how they stand now, then each change,
	/// arrive on the feed (replacing an earlier one), which ends the
	/// subscription when dropped. `None` (nothing sent) from a daemon older
	/// than [`wire::ATTENTION_LEVEL`], which would never answer.
	pub fn attend(&self) -> Option<AttentionFeed> {
		if self.shared.level() < wire::ATTENTION_LEVEL {
			return None;
		}
		let (tx, rx) = flume::unbounded();
		self.shared.session.lock().attention = Some(tx);
		self.shared.send(&Request::Attention { on: true });
		Some(AttentionFeed(rx))
	}

	/// Whether the daemon (as its last welcome said) takes a phone's push
	/// grant and heeds its presence ([`Client::push_grant`],
	/// [`Client::presence`]).
	pub fn pushes(&self) -> bool {
		self.shared.level() >= wire::PUSH_LEVEL
	}

	/// Whether the daemon (as its last welcome said) posts its host's
	/// activity for a grant that asks for it ([`wire::PushGrant::activity`]):
	/// an older one would keep the grant and never post.
	pub fn activities(&self) -> bool {
		self.shared.level() >= wire::ACTIVITY_LEVEL
	}

	/// Whether the daemon (as its last welcome said) lists a pane to the
	/// windows of the key whose structure takes it from another key, and
	/// no more to the other's ([`wire::HANDOFF_LEVEL`]): only then may a
	/// window of this process hand a pane to another
	/// (`session::Session::release_pane`), whose screen would never come
	/// from an older one.
	pub fn hands_off(&self) -> bool {
		self.shared.level() >= wire::HANDOFF_LEVEL
	}

	/// Hands the host `grant` ([`Request::PushGrant`]), with which its
	/// daemon pushes what its panes ask of their user to this phone while
	/// nobody looks, replacing an earlier grant of the same id. Waits for
	/// the daemon's answer (ten seconds at most), so never call it on a UI
	/// thread.
	///
	/// # Errors
	/// Why the host does not keep it: its daemon is older than
	/// [`wire::PUSH_LEVEL`] (nothing is sent), refuses the grant (this
	/// connection is not a remote one, the grant is malformed, the host
	/// cannot store it), does not answer in time, or the connection drops.
	pub fn push_grant(&self, grant: PushGrant) -> Result<(), String> {
		if !self.pushes() {
			return Err(String::from("this host's Tern is too old to send notifications"));
		}
		match self.ask(|id| Request::PushGrant { id, grant }, Some(QUERY)) {
			Ok(Reply::PushGrant { error: None, .. }) => Ok(()),
			Ok(Reply::PushGrant { error: Some(error), .. }) => Err(error),
			Ok(_) => Err(unexpected().to_string()),
			Err(error) => Err(error.to_string()),
		}
	}

	/// Tells the host to forget grant `grant` (its id at the gateway) and
	/// push with it no more ([`Request::PushRevoke`]). Nothing is sent to a
	/// daemon older than [`wire::PUSH_LEVEL`], which holds none.
	pub fn push_revoke(&self, grant: &str) {
		if self.pushes() {
			self
				.shared
				.send(&Request::PushRevoke { grant: grant.to_owned() });
		}
	}

	/// Tells the host whether this phone's app is in front
	/// ([`Request::Presence`]): one that left looks at nothing, so the host
	/// pushes what its panes ask instead of waiting for it to answer.
	/// A link that reconnects says it again by itself. Nothing is sent to a
	/// daemon older than [`wire::PUSH_LEVEL`].
	pub fn presence(&self, active: bool) {
		#[cfg(native)]
		self.shared.meta.away.store(!active, Ordering::Relaxed);
		if self.pushes() {
			self.shared.send(&Request::Presence { active });
		}
	}

	/// Asks the daemon the question `request` builds for a fresh id and
	/// waits at most `timeout` for its answer.
	///
	/// # Errors
	/// When the daemon answers with an error, the time runs out or the
	/// connection drops.
	fn ask(
		&self,
		request: impl FnOnce(u64) -> Request,
		timeout: Option<Duration>,
	) -> io::Result<Reply> {
		self.ask_within(request, timeout)?.ok_or_else(|| {
			tracing::warn!("daemon request timed out");
			io::Error::new(
				io::ErrorKind::TimedOut,
				stencil_i18n::tr!("daemon.client.session_did_answer_2",).into_owned(),
			)
		})
	}

	/// [`Self::ask`], `None` when the time runs out.
	///
	/// # Errors
	/// When the daemon answers with an error or the connection drops.
	fn ask_within(
		&self,
		request: impl FnOnce(u64) -> Request,
		timeout: Option<Duration>,
	) -> io::Result<Option<Reply>> {
		let _span = tracing::debug_span!("daemon_round_trip").entered();
		if !self.shared.transport.answers() {
			return Err(io::Error::new(
				io::ErrorKind::Unsupported,
				stencil_i18n::tr!("daemon.client.replayed_recording_answers_nothing",).into_owned(),
			));
		}
		let (tx, rx) = flume::unbounded();
		let id = self.shared.subsystems().answers.insert(tx);
		self.shared.send(&request(id));
		let answer = match timeout {
			Some(timeout) => rx.recv_timeout(timeout),
			None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
		};
		self.shared.subsystems().answers.remove(id);
		match answer {
			Ok(Reply::Error { error, .. }) => Err(io::Error::other(error)),
			Ok(reply) => Ok(Some(reply)),
			Err(RecvTimeoutError::Timeout) => Ok(None),
			Err(_) => Err(io::Error::new(
				io::ErrorKind::ConnectionAborted,
				stencil_i18n::tr!("daemon.client.session_went_away",).into_owned(),
			)),
		}
	}

	/// Publishes the structure (JSON) for the daemon to keep and relay.
	pub fn publish(&self, json: String) {
		self.shared.send(&Request::Layout(json));
	}

	/// Whether the daemon shows this window every window's sessions of its
	/// host at once: its hello asked ([`Request::Hello`]'s `every`, as a
	/// phone's does) and the daemon's last welcome came at
	/// [`wire::EVERY_LEVEL`] or later. Then there is no other window of the
	/// host to switch to.
	pub fn shows_every(&self) -> bool {
		self.shared.every && self.shared.level() >= wire::EVERY_LEVEL
	}

	/// Whether the daemon (as its last welcome said) takes a structure only
	/// over the one it was edited from ([`Client::swap_layout`],
	/// [`wire::SWAP_LEVEL`]); a replayed recording, which answers nothing,
	/// never does.
	pub fn swaps_layouts(&self) -> bool {
		self.shared.transport.answers() && self.shared.level() >= wire::SWAP_LEVEL
	}

	/// Publishes structure `json`, edited from the one the daemon had at
	/// revision `base` ([`Inspect::revision`]), as [`Client::publish`]
	/// does, only while the daemon still has that one
	/// ([`Request::SwapLayout`]): its revision now, `None` when another
	/// client's came in since and nothing changed.
	///
	/// # Errors
	/// When the daemon does not answer in time or the connection drops.
	pub fn swap_layout(&self, base: u64, json: String) -> io::Result<Option<u64>> {
		match self.ask(|id| Request::SwapLayout { id, base, json }, Some(QUERY))? {
			Reply::LayoutSwapped { swapped: true, revision, .. } => Ok(Some(revision)),
			Reply::LayoutSwapped { swapped: false, .. } => Ok(None),
			_ => Err(unexpected()),
		}
	}

	/// A window's [`Client::swap_layout`] that does not wait: publishes
	/// structure `json`, edited from the one of revision `base`, and
	/// returns its id; the answer comes among the updates
	/// ([`Update::LayoutSwapped`]).
	pub fn publish_over(&self, base: u64, json: String) -> u64 {
		let id = self.shared.subsystems().answers.next_id();
		self.shared.send(&Request::SwapLayout { id, base, json });
		id
	}

	/// Gives every program these colors.
	pub fn theme(&self, theme: stencil_term::Theme) {
		self.shared.session.lock().looks.theme = theme;
		self.shared.send(&Request::Theme(Box::new(theme)));
	}

	/// Tells the daemon's screens what to answer a surface `hello` with,
	/// and whether to divert commands into lens blocks; the screens this
	/// connection hands out from now on ([`Client::spawn`],
	/// [`Client::take_terminal`]) follow the same settings.
	pub fn surfaces(&self, env: stencil_term::SurfaceEnv) {
		self.shared.session.lock().looks.surfaces = env;
		let stencil_term::SurfaceEnv {
			enabled,
			dark,
			reduce_motion,
			hour12,
			lenses,
			complete,
			fold_lines,
			no_tray,
			keep_commands,
		} = env;
		self.shared.send(&Request::Surfaces {
			enabled,
			dark,
			reduce_motion,
			lenses,
			complete,
			hour12,
			fold_lines,
			no_tray,
			keep_commands,
		});
	}

	/// Has every pane of the daemon leave the built-in lenses `off` names
	/// off, its running ones included.
	pub fn lenses(&self, off: Vec<String>) {
		self.shared.send(&Request::Lenses { off });
	}

	/// Says whether shells draw native prompt bars (the window's setting):
	/// off, the daemon forks a shell without its prompt.
	pub fn native_prompt(&self, on: bool) {
		self.shared.session.lock().looks.native_prompt = on;
		self.shared.send(&Request::NativePrompt(on));
	}

	/// Asks for the daemon's machine's host preferences
	/// ([`crate::settings::side`]), after applying `patch` (JSON,
	/// `settings.json`'s shape) when given; they arrive as
	/// [`Update::HostSettings`]. False (nothing sent) when the daemon is
	/// older than [`wire::HOST_SETTINGS_LEVEL`].
	pub fn host_settings(&self, patch: Option<String>) -> bool {
		let runs = self.shared.level() >= wire::HOST_SETTINGS_LEVEL;
		if runs {
			self.shared.send(&Request::HostSettings { patch });
		}
		runs
	}

	/// Asks for the hosts the daemon's machine saved and shares; they
	/// arrive as [`Update::SharedHosts`]. False (nothing sent) when the
	/// daemon is older than [`wire::SHARED_HOSTS_LEVEL`].
	pub fn shared_hosts(&self) -> bool {
		let runs = self.shared.level() >= wire::SHARED_HOSTS_LEVEL;
		if runs {
			self.shared.send(&Request::SharedHosts);
		}
		runs
	}

	/// Has every pane of the daemon keep at most `lines` lines of
	/// scrollback, those started later too.
	pub fn scrollback(&self, lines: usize) {
		self.shared.session.lock().looks.scrollback = lines;
		let lines = u64::try_from(lines).unwrap_or(u64::MAX);
		self.shared.send(&Request::Scrollback { lines });
	}

	/// The window gained or lost focus; gaining it makes its sizes apply.
	pub fn focus(&self, focused: bool) {
		let was = self.shared.meta.focused.swap(focused, Ordering::Relaxed);
		if focused && !was {
			self.shared.claim_sizes();
		}
	}

	/// The user typed or pressed in this focused window: its sizes apply
	/// again, which the daemon gives the programs from the sizes it last
	/// sent (another window, or a phone, may have taken them while this
	/// one kept its focus). Nothing for a window without focus, whose next
	/// [`Self::focus`] claims them.
	pub fn acted(&self) {
		if self.shared.focused() {
			self.shared.send(&Request::Focus);
		}
	}

	/// Takes what arrived for the UI thread.
	pub fn updates(&self) -> Vec<Update> {
		std::mem::take(&mut self.shared.session.lock().updates)
	}

	/// The remote host as its new key names it, when connecting moved the
	/// host there: its old key vouched for the new one, and every store of
	/// this device now names the new one (`remote::rekey`). `None`
	/// otherwise, and for a daemon on this machine.
	#[cfg(native)]
	pub fn moved_to(&self) -> Option<crate::daemon::remote::HostSpec> {
		self.shared.session.lock().moved.clone()
	}

	/// What the remote host's Tern service said it is when the link last
	/// logged in (a service too old to say reads as
	/// [`Service::default`](crate::daemon::remote::Service)); `None` for a
	/// daemon on this machine.
	pub fn service(&self) -> Option<crate::daemon::remote::Service> {
		self.shared.session.lock().service.clone()
	}

	/// Whether the remote host's service forwards connections for this
	/// login (its [`Service::forward`](crate::daemon::remote::Service));
	/// `false` for a daemon on this machine. Cheap enough to ask per frame.
	pub fn forwards(&self) -> bool {
		self
			.shared
			.session
			.lock()
			.service
			.as_ref()
			.is_some_and(|service| service.forward)
	}

	/// The proxy on this machine through which pages load from this
	/// client's remote host (started the first time; it lives as long as
	/// the link, through reconnects), from now on connecting loopback names
	/// and addresses on the machine `localhost` says: `None` for a daemon on
	/// this machine, or while the host's service does not forward
	/// connections for this login (its access policy, or a Tern before
	/// forwarding).
	#[cfg(native)]
	pub fn page_proxy(
		&self,
		localhost: RemoteLocalhost,
	) -> Option<crate::daemon::remote::PageProxy> {
		if !self.forwards() {
			return None;
		}
		self.shared.transport.page_proxy(localhost)
	}

	/// The route through which this window's web views load the remote
	/// host's `file:` addresses, and its `localhost` when `localhost` names
	/// the host and the host's service forwards connections for this login
	/// (`crate::daemon::remote::origin`); `None` for a daemon on this
	/// machine. The same route every time for the same forwarding.
	#[cfg(native)]
	pub fn page_addresses(
		&self,
		localhost: RemoteLocalhost,
	) -> Option<stencil_webview::WebAddresses> {
		let forward = localhost == RemoteLocalhost::Host && self.forwards();
		let shared = Arc::downgrade(&self.shared);
		self.shared.transport.page_addresses(forward, &move || {
			let shared = shared.clone();
			stencil_thread::Wake::new(move || {
				if let Some(shared) = shared.upgrade() {
					shared.notify(Capability::Files);
					shared.wake();
				}
			})
		})
	}

	/// The files the remote host's pages asked for since the last call: the
	/// window reads each through the host's file hub and hands it back.
	#[cfg(native)]
	pub fn page_asks(&self) -> Vec<crate::daemon::remote::FileAsk> {
		self.shared.transport.page_asks()
	}

	/// The smoothed round-trip time to a daemon on another machine (for
	/// predictive echo); `None` for the local one.
	pub fn rtt(&self) -> Option<Duration> {
		self.shared.transport.rtt()
	}

	/// Has a network link that is [`LinkState::Stalled`] or
	/// [`LinkState::Reconnecting`] connect afresh now: a stalled connection
	/// is dropped, and a reconnect's wait between attempts ends, its count
	/// starting over. Nothing for a connected link or a local daemon.
	pub fn reconnect(&self) {
		self.shared.transport.reconnect();
	}

	/// Holds what is typed into this connection's panes (`on`) while its
	/// link is lost, instead of queueing it unseen: [`Self::held_keys`]
	/// counts it and [`Self::drop_held`] forgets it. Holding no longer, the
	/// link is back: what was held goes out in the order it was typed.
	pub fn hold_input(&self, on: bool) {
		let out = {
			let mut session = self.shared.session.lock();
			session.held.on = on;
			if on {
				return;
			}
			std::mem::take(&mut session.held.panes)
		};
		for (pane, bytes, _) in out {
			self
				.shared
				.send(&Request::Input { pane, bytes: Bytes::from(bytes) });
		}
	}

	/// How many keys (writes) are held for pane `pane`'s program.
	pub fn held_keys(&self, pane: u64) -> u32 {
		self
			.shared
			.session
			.lock()
			.held
			.panes
			.iter()
			.find(|(p, ..)| *p == pane)
			.map_or(0, |(.., keys)| *keys)
	}

	/// Forgets what was held for pane `pane`'s program: it never goes out.
	pub fn drop_held(&self, pane: u64) {
		self
			.shared
			.session
			.lock()
			.held
			.panes
			.retain(|(p, ..)| *p != pane);
	}

	/// Has a network link whose app just came back to the front (an
	/// iPhone's or iPad's, which slept meanwhile, its clocks with it) make
	/// sure its connection still answers: one the host hung up on reconnects
	/// within seconds instead of after its idle timeout, and a reconnect's
	/// wait between attempts ends. The loopback servers its pages load
	/// through listen again, as iOS may have reclaimed their sockets.
	/// Nothing for a local daemon.
	pub fn check_link(&self) {
		self.shared.transport.check();
	}

	/// Whether the daemon (as its last welcome said) samples its machine's
	/// processes for a window ([`Client::procs_session`]).
	pub fn runs_procs(&self) -> bool {
		self.shared.level() >= wire::PROCS_LEVEL
	}

	/// Whether the daemon (as its last welcome said) samples its machine's
	/// vital signs for a window ([`Client::vitals_session`]).
	pub fn runs_vitals(&self) -> bool {
		self.shared.level() >= wire::VITALS_LEVEL
	}

	/// Whether the daemon (as its last welcome said) measures what its panes'
	/// processes use for a window ([`Client::load_session`]).
	pub fn runs_load(&self) -> bool {
		self.shared.level() >= wire::LOAD_LEVEL
	}

	/// Whether the daemon (as its last welcome said) writes files a window
	/// sends ([`Client::put`], [`Client::upload`]).
	pub fn takes_put(&self) -> bool {
		self.shared.level() >= wire::PUT
	}

	/// Whether the daemon (as its last welcome said) records profiles for a
	/// window ([`Client::profile_session`]).
	pub fn runs_profiles(&self) -> bool {
		self.shared.level() >= wire::PROFILE_LEVEL
	}

	/// Whether the daemon (as its last welcome said) runs omp sessions'
	/// gateway posts ([`Client::omp_session`]).
	pub fn runs_omp(&self) -> bool {
		self.shared.level() >= wire::OMP_LEVEL
	}

	/// Whether the daemon (as its last welcome said) runs `omp usage --json`
	/// for a window ([`Client::usage_session`]).
	pub fn runs_omp_usage(&self) -> bool {
		self.shared.level() >= wire::OMP_USAGE_LEVEL
	}

	/// Whether the daemon (as its last welcome said) hosts Carly for a
	/// window ([`OmpSession::agent`]).
	pub fn runs_carly(&self) -> bool {
		self.shared.level() >= wire::CARLY_LEVEL
	}

	/// Whether the daemon (as its last welcome said) runs notebook kernels
	/// for a window ([`Client::notebook_session`]).
	pub fn runs_notebooks(&self) -> bool {
		self.shared.level() >= wire::NOTEBOOK_LEVEL
	}

	/// Makes the daemon look as old as `level` says (tests of what a window
	/// shows for an older host).
	#[cfg(test)]
	pub(crate) fn pretend_level(&self, level: u32) {
		self.shared.meta.level.store(level, Ordering::Relaxed);
	}

	/// Whether the daemon (as its last welcome said) runs SQLite sessions
	/// ([`Client::sqlite_session`]).
	pub fn runs_sqlite(&self) -> bool {
		self.shared.level() >= wire::SQLITE_LEVEL
	}

	/// Whether the daemon starts panes under their tab's resource ceilings
	/// ([`wire::LIMITS_LEVEL`]): an older one would start them unconfined.
	pub fn runs_limits(&self) -> bool {
		self.shared.level() >= wire::LIMITS_LEVEL
	}

	/// The daemon's machine as its welcome said: the most a tab's resource
	/// ceilings can be there; `None` from a daemon before
	/// [`wire::LIMITS_LEVEL`].
	pub fn room(&self) -> Option<Room> {
		self.shared.session.lock().room
	}

	/// Whether the daemon (as its last welcome said) runs git sessions
	/// ([`Client::git_link`]).
	pub fn runs_git(&self) -> bool {
		self.shared.runs_git()
	}

	/// Whether the daemon (as its last welcome said) creates repositories,
	/// fetches avatars and reads AI staging units for git sessions.
	pub fn runs_git_host(&self) -> bool {
		self.shared.runs_git_host()
	}

	/// Routes the daemon's file hub replies, and news of the link dropping,
	/// coming back or going for good, to `sink` (`None`: nobody listens).
	pub fn set_files(&self, sink: Option<crate::files::client::LinkSink>) {
		self.shared.session.lock().files = sink;
	}

	/// Sends the daemon's file hub `request`.
	pub fn file(&self, request: crate::files::wire::Request) {
		self.shared.send(&Request::File(request));
	}

	/// Whether the daemon's file hub (as its last welcome said) searches
	/// projects ([`wire::SEARCH_LEVEL`]).
	pub fn runs_search(&self) -> bool {
		self.shared.level() >= wire::SEARCH_LEVEL
	}

	/// Whether the daemon (as its last welcome said) keeps canvases
	/// ([`Client::canvas`]).
	pub fn runs_canvases(&self) -> bool {
		self.shared.level() >= wire::CANVAS_LEVEL
	}

	/// Routes the daemon's canvas hub replies, and news of the link
	/// dropping, coming back or going for good, to `sink` (`None`: nobody
	/// listens).
	pub fn set_canvases(&self, sink: Option<crate::canvas::client::LinkSink>) {
		self.shared.session.lock().canvases = sink;
	}

	/// Sends the daemon's canvas hub `request`.
	pub fn canvas(&self, request: crate::canvas::wire::Request) {
		self.shared.send(&Request::Canvas(request));
	}

	/// Disconnects; the daemon keeps every program running (a window's
	/// connections also end as its process exits). Over this machine's
	/// socket, dropping every clone does not disconnect: its reader thread
	/// holds the connection open.
	pub fn detach(self) {
		self.shared.transport.close();
	}
}

/// A wait for block `pane` to meet `until` that ran out of `after`
/// ([`io::ErrorKind::TimedOut`]): the condition still unmet, which the
/// daemon only answers once it is met.
pub fn wait_timed_out(pane: u64, until: Until, after: Duration) -> io::Error {
	let what = match until {
		Until::Exit => String::from("exit"),
		Until::Prompt => String::from("show its prompt"),
		Until::Idle(ms) => format!("go {ms} ms without output"),
	};
	io::Error::new(
		io::ErrorKind::TimedOut,
		format!("timed out after {after:?} waiting for block {pane} to {what}"),
	)
}

/// An answer of another kind than the question's.
fn unexpected() -> io::Error {
	io::Error::new(
		io::ErrorKind::InvalidData,
		stencil_i18n::tr!("daemon.client.session_answered_another_question",).into_owned(),
	)
}

/// The answers to a [`Client::relay_open`], as the window sends them;
/// dropping it stops listening.
pub struct RelayedOpen {
	/// The request's id.
	id:     u64,
	/// Where its answers arrive.
	rx:     Receiver<Reply>,
	/// The connection, to forget the call on drop.
	shared: Arc<Shared>,
}

impl RelayedOpen {
	/// The next answer (`open::Reply` JSON, or `{"unrouted":true}` when no
	/// window takes opens), waiting as long as it takes; `None` once the
	/// connection is gone or the daemon refused the request.
	pub fn recv(&self) -> Option<String> {
		match self.rx.recv().ok()? {
			Reply::Open { reply, .. } => Some(reply),
			Reply::Error { error, .. } => {
				tracing::warn!(error = %error, "the daemon refused a relayed open");
				None
			},
			_ => None,
		}
	}
}

impl Drop for RelayedOpen {
	fn drop(&mut self) {
		self.shared.subsystems().answers.remove(self.id);
	}
}

/// The events a [`Client::subscribe`] asked for, as they arrive; dropping
/// it ends the subscription.
#[derive(Debug)]
pub struct EventFeed(Receiver<Event>);

impl EventFeed {
	/// The next event, waiting at most `timeout`; `None` when none came in
	/// time or the connection is gone.
	pub fn recv_timeout(&self, timeout: Duration) -> Option<Event> {
		self.0.recv_timeout(timeout).ok()
	}

	/// The next event, waiting as long as it takes; `None` once the
	/// connection is gone.
	pub fn recv(&self) -> Option<Event> {
		self.0.recv().ok()
	}

	/// The next event without blocking the caller's runtime thread.
	pub async fn recv_async(&self) -> Option<Event> {
		self.0.recv_async().await.ok()
	}

	/// The events that arrived, without waiting.
	pub fn drain(&self) -> Vec<Event> {
		// Bound a turn to the batch already here. A producer which keeps
		// up with the consumer must not keep the window in this call.
		self.0.try_iter().take(self.0.len()).collect()
	}
}

/// What the daemon's panes ask of their user, as a [`Client::attend`]
/// follows it: the daemon's summaries as they arrive; dropping it ends the
/// subscription.
#[derive(Debug)]
pub struct AttentionFeed(Receiver<Summary>);

impl AttentionFeed {
	/// The next summary, waiting at most `timeout`; `None` when none came
	/// in time or the connection is gone.
	pub fn recv_timeout(&self, timeout: Duration) -> Option<Summary> {
		self.0.recv_timeout(timeout).ok()
	}

	/// The next summary, waiting as long as it takes; `None` once the
	/// connection is gone.
	pub fn recv(&self) -> Option<Summary> {
		self.0.recv().ok()
	}

	/// The next summary without blocking the caller's runtime thread.
	pub async fn recv_async(&self) -> Option<Summary> {
		self.0.recv_async().await.ok()
	}

	/// The newest summary that arrived, without waiting: each says how
	/// every pane stands, so the ones before it are spent.
	pub fn latest(&self) -> Option<Summary> {
		self.0.try_iter().last()
	}
}

/// The window's client nonce ([`Client::nonce`]).
fn client_nonce() -> u128 {
	#[cfg(wasm)]
	{
		super::websocket::nonce()
	}
	#[cfg(native)]
	{
		static NONCE: std::sync::LazyLock<u128> = std::sync::LazyLock::new(|| {
			let mut bytes = [0u8; 16];
			if let Err(error) = getrandom::fill(&mut bytes) {
				tracing::warn!(%error, "no randomness for the client nonce");
			}
			u128::from_le_bytes(bytes)
		});
		*NONCE
	}
}

/// Keeps what a client would send (tests).
#[cfg(all(test, desktop))]
struct Recorder(Arc<Mutex<Vec<Request>>>);

#[cfg(all(test, desktop))]
impl Transport for Recorder {
	fn send(&self, request: &Request) {
		self.0.lock().push(request.clone());
	}

	fn close(&self) {}

	fn rtt(&self) -> Option<Duration> {
		None
	}
}

/// A client of a daemon at protocol `level` on a machine with `room`, which
/// records what it would send instead (window tests).
#[cfg(all(test, desktop))]
pub(crate) fn recording(level: u32, room: Option<Room>) -> (Client, Arc<Mutex<Vec<Request>>>) {
	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	shared.welcomed(0, level, room);
	(Client::from_shared(shared), sent)
}

#[cfg(all(test, desktop))]
mod tests;
