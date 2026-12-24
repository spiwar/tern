//! The daemon's side (see the [module docs](super)): one loop over the
//! notes other threads and tasks send, a connection task per attached
//! window, and each pane's terminal reading its pseudoterminal (on Unix a
//! thread only while output flows, `stencil_term`'s poller otherwise),
//! which queues the output and sends a note ([`Note::Pane`]) for the loop
//! to parse it. On Unix the loop polls a wake socket the other threads
//! (and a stop signal's handler) poke after each note; on Windows it waits
//! on the note channel itself, which each pane's exit thread feeds too.
//!
//! Only the daemon's own user (and on Unix root: the network service's
//! proxy) may talk to it ([`transport`](super::transport) sees to it). A
//! connection must say hello before anything but `Whoami`, or it is
//! dropped. Its first frame also picks its protocol: protobuf
//! ([`wire`]), or JSON for a script that drives browser blocks or forks
//! the omp it is into a block of its own ([`json`], [`fork`]).
//!
//! The loop also captures what a restarted daemon needs ([`super::state`]):
//! right after a structure arrives and, while panes write, every few
//! seconds, and as `tern daemon` stops on a signal ([`serve_process`]); a
//! crashed or stopped daemon's state is restored before the first window.
//!
//! Each window key ([`Request::Hello`]'s `window`) has a structure of its
//! own, and each pane belongs to one key: the key of the client that
//! started it, else of the structure that names it. A pane's screens,
//! output and exits reach only its key's windows (one that pulls its
//! screens only once it synced the pane, [`Daemon::sync`]), a structure
//! only its key's other windows, and among a key's windows sizes follow the one
//! focused last. A window opening afresh (`fresh`) whose key another window
//! of the daemon's own user shows gets a key of its own ([`Daemon::claim`]),
//! unless it is a launch's first window and a window of this machine left
//! sessions without closing for good: then it takes that window's key
//! ([`Daemon::dropped_for_launch`]). A window quitting with its app leaves
//! at once rather than as its process exits
//! (`Session::leave_daemon`), so a launch while that Tern tears down finds
//! the first key free. One whose key only another machine's window shows
//! mirrors that window. A window showing every window (`every`: a phone)
//! sees every window key's panes and their structures together
//! ([`every`]).
//! A window closed for good ends its key's panes unless another window
//! holds the key ([`Request::CloseWindow`], [`Client::holds`]);
//! a launch's first window, its key's structure gone so, takes a kept
//! window's key instead ([`Daemon::kept_for_first`]). The first window of a
//! launch or of a restart's replacement hears the keys whose structure no
//! window shows, the empty one's included, and opens their windows
//! ([`Daemon::opens_kept`]): a restart never leaves a window's sessions
//! running unseen, whichever keys its windows showed.
//!
//! The daemon hosts this machine's plugins' host halves ([`plugins`]):
//! their lenses read its panes' commands, their blocks run as panes, and
//! their hooks hear its shells. A CLI's `tern open` goes through a window
//! that takes opens ([`Relay`]), so its routes see it.

use std::{
	cell::OnceCell,
	collections::{BTreeMap, HashMap, VecDeque},
	io,
	num::NonZeroU32,
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	time::{Duration, Instant, SystemTime},
};
#[cfg(unix)]
use std::{
	io::{Read as _, Write as _},
	os::{
		fd::{AsRawFd as _, RawFd},
		unix::net::UnixStream,
	},
};

use bytes::Bytes;
#[cfg(windows)]
use flume::RecvTimeoutError;
use flume::{Receiver, Sender};
use stencil_files::{proto as fs, worker::Worker};
use stencil_screen::{Failure, FailureKind, proto as screen};
use stencil_term::{
	CellSize, Inbox, MouseEvent, PromptStyle, RelayedBlob, RelayedImage, ShellIntegration,
	ShellState, SpawnOptions, SurfaceBlind, SurfaceClock, SurfaceEnv, SurfaceId, Tee, Terminal,
};
use tern_lens::Registry;

use super::{
	QUICK_WINDOW,
	identity::{IDENTITY_ENV, Identity, PANE_ENV, PANE_SOCKET_ENV, WINDOW_KEY_ENV},
	json,
	looks::Looks,
	outbox::{Budget, Outbox, SharedFrame},
	process,
	relay::Relay,
	state::{self, Handle, Opening, Reopen, StateDelta, StateUpdate, Store},
	tmux,
	transport::{self, Claim, Listener},
	wire::{
		self, ClientInfo, ClientKind, DecodeError, Depth, Event, Events, Handover, Inspect, PaneInfo,
		PaneState, PluginLaunch, ProcessInfo, Reply, Request, ResumeRecord, Route, Spawn, State,
		Until,
	},
};
use crate::{
	browse::{self, Batch, Walk},
	canvas,
	files::{
		self,
		hub::{Access, Hub, Sink, expand_home},
	},
	limits::TabLimits,
	profile,
	session::shell_events::{self, HandleTracker, ShellEvent},
	settings::{HibernateSettings, Settings},
};

/// What panes learn before a window says ([`Request::Surfaces`]):
/// `settings`' native surfaces, command lenses, native completion, output
/// folding and command blocks, in the dark, on a 24-hour clock.
const fn surfaces_of(settings: &Settings) -> SurfaceEnv {
	SurfaceEnv {
		enabled:       settings.native_surfaces,
		dark:          true,
		reduce_motion: false,
		hour12:        false,
		lenses:        settings.command_lenses,
		complete:      settings.native_completion,
		fold_lines:    NonZeroU32::new(settings.fold_output_lines),
		no_tray:       !settings.agents_tray,
		keep_commands: settings.command_blocks,
	}
}

mod attention;
mod bundled;
mod carly;
mod cast;
mod cc;
mod client;
mod every;
mod fork;
#[cfg(unix)]
mod handoff;
mod hibernate;
mod host_settings;
mod live;
mod notebooks;
mod pane;
#[cfg_attr(not(hosts), allow(dead_code, reason = "hosted sessions park only where they run"))]
mod park;
mod paste;
mod persist;
mod plugins;
mod prompt;
#[cfg(hosts)]
mod push;
mod put;
mod recordings;
mod reopen;
mod replay;
mod restart;
mod sessions;
mod shared_hosts;
mod sqlite;
mod stencil;
#[cfg(unix)]
mod successor;
#[cfg(target_os = "macos")]
pub(super) use successor::{ask_reaper_to_spawn, reaper_can_spawn, reaping};
mod tray;
mod watch;
mod windows;

use attention::{Attention, Feed};
#[cfg(hosts)]
use carly::*;
use client::*;
use hibernate::*;
use pane::*;
use persist::Saves;
use plugins::Hook;
use put::PutJob;
use replay::Replay;
use sessions::*;
use windows::*;

/// How long the daemon lingers with no window and nothing running.
const IDLE_EXIT: Duration = Duration::from_secs(10);
/// How long a daemon no client has reached yet lingers instead of
/// [`IDLE_EXIT`]: the window that started it connects only after its first
/// frame, which a cold start can take well past [`IDLE_EXIT`] to present
/// (Direct3D setup, shader compilation and font loading on Windows).
const FIRST_CLIENT: Duration = Duration::from_secs(60);
/// How often the daemon checks that its socket is still its own.
const CLAIM_CHECK: Duration = Duration::from_secs(1);
/// How often panes running a command read where their programs work, and
/// panes with a tmux client in front ask its server where its pane works
/// ([`Daemon::follow_dirs`]).
const FOLLOW_EVERY: Duration = Duration::from_secs(2);
/// How often, while a window is attached, the panes are checked for a
/// program waiting for a password ([`Daemon::check_passwords`]): nothing
/// signals a terminal turning its echo off.
#[cfg(unix)]
const PASSWORD_EVERY: Duration = Duration::from_millis(200);
/// The id block each window gets (see [`Reply::Welcome`]).
const ID_BLOCK: u64 = 1 << 32;
/// The snapshot size past which an older network window gets the screen
/// bare first ([`wire::LATE_SNAPSHOTS`]); a grid alone stays well below.
const BARE_OVER: usize = 64 << 10;
/// The replay size a window resuming a pane's mirror ([`Daemon::sync`])
/// takes without weighing it against the screen: no larger than many
/// screens, and a replay keeps the scrollback the window has, which a
/// snapshot makes it page in again, so only a longer one is worth saving
/// the screen to compare.
const CHEAP_REPLAY: usize = 64 << 10;

/// Largest request decoded inline without monopolizing the shared IO driver.
const INLINE_DECODE: usize = 64 << 10;
/// What the other threads tell the loop.
enum Note {
	/// The machine keeper asks whether current omp panes wrote recently.
	#[cfg(hosts)]
	Keepalive(Sender<super::keepalive::Decision>),
	/// A window connected; frames for it go to this sender. Its process,
	/// where the system says.
	Joined(u64, Outbox, Option<u32>),
	/// A window sent a request.
	Request(u64, Request),
	/// A worker searched a frozen archive for this window.
	SurfaceSearch {
		from:     u64,
		id:       u64,
		pane:     u64,
		snapshot: u64,
		hits:     Vec<wire::SurfaceSearchHit>,
	},
	/// A window's directory capability answered ([`Daemon::cap_call`]).
	Cap {
		/// The window.
		conn:   u64,
		/// Its call.
		ticket: u64,
		/// The JSON result, or why it failed.
		result: Result<String, String>,
	},
	/// A bundled view's frame for the window that opened it.
	Bundled {
		/// The window.
		conn:   u64,
		/// Its view.
		view:   u64,
		/// Encoded `ViewFrame`.
		packet: bytes::Bytes,
	},
	/// A JSON script ([`json`]) said hello.
	JsonHello(u64),
	/// The push sender says what became of a message
	/// ([`Daemon::push_outcome`]).
	#[cfg(hosts)]
	Push(super::push::Outcome),
	/// A poll of a push gateway brought the answers given on a phone's
	/// live surface ([`Daemon::push_answers`]).
	#[cfg(hosts)]
	Answers(super::push::Polled),
	/// A JSON script asked for a fork ([`json::Fork`]).
	Fork {
		/// The script.
		client: u64,
		/// Its id for the answer.
		id:     u64,
		/// The op, or what is wrong with it.
		op:     Result<json::Fork, String>,
	},
	/// A JSON script asked for an access token ([`Daemon::stencil`]).
	Stencil {
		/// The script.
		client: u64,
		/// Its id for the answer.
		id:     u64,
	},
	/// A window disconnected.
	Gone(u64),
	/// A client's Files tree session has events ready.
	Fs {
		/// The client.
		client: u64,
		/// The session.
		id:     u64,
	},
	/// A client's git session has events ready.
	#[cfg_attr(
		not(hosts),
		expect(dead_code, reason = "nothing sends it in a build that hosts none")
	)]
	Git {
		/// The client.
		client: u64,
		/// The session.
		id:     u64,
	},
	/// A client's avatar fetcher resolved pictures.
	#[cfg(hosts)]
	GitAvatars {
		/// The client.
		client: u64,
	},
	/// A client's screen sharing session has events ready.
	Screen {
		/// The client.
		client: u64,
		/// The session.
		id:     u64,
	},
	/// A recording has news ([`recordings::Recordings::events`]).
	Profile(super::profile::Key),
	/// Pane `pane`'s recording `id` reached the clip's limits at `ms`
	/// recorded ([`Daemon::cast_full`]).
	CastFull {
		/// The pane.
		pane: u64,
		/// The recording.
		id:   u64,
		/// Its length.
		ms:   u64,
	},
	/// A client's process session sampled.
	#[cfg_attr(
		not(hosts),
		expect(dead_code, reason = "nothing sends it in a build that hosts none")
	)]
	Procs {
		/// The client.
		client: u64,
		/// The session.
		id:     u64,
	},
	/// A pane's program wrote (its terminal queued the output), its
	/// pseudoterminal closed or (Windows) it exited.
	Pane(u64),
	/// The plugins have outputs waiting, or their directory changed.
	#[cfg_attr(
		not(hosts),
		expect(dead_code, reason = "nothing sends it in a build that hosts none")
	)]
	Plugins,
	/// The prompt engine has fresh values for panes' bars
	/// ([`Daemon::prompt_values`]).
	Prompt,
	/// `settings.json` changed: whether its user wants the tray icon now
	/// (read off the loop, [`tray::Tray::of`]).
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	TrayIcon(bool),
	/// A hosted Carly queued replies ([`Daemon::carly_events`]).
	#[cfg(hosts)]
	Carly(CarlyKey),
	/// A kernel ([`notebooks::Kernels`]) queued events, or its start
	/// answered ([`Daemon::notebook_events`]).
	#[cfg(hosts)]
	Notebook {
		/// The kernel.
		kernel: u64,
	},
	/// A SQLite engine ([`sqlite::Feeds`]) queued events
	/// ([`Daemon::sqlite_events`]).
	Sqlite {
		/// Its feed.
		feed: u64,
	},
	/// The server of the tmux client in front of a pane said where the tmux
	/// pane it shows works and which session it shows (`None`: it did not
	/// answer).
	Tmux {
		/// The pane.
		pane:   u64,
		/// The client.
		client: tmux::Client,
		/// What its server said.
		answer: Option<tmux::Answer>,
	},
	/// A watched tmux session's control client heard something
	/// ([`Daemon::tmux_control`]).
	TmuxControl {
		/// The helper.
		helper: u64,
		/// What it heard, in order.
		events: Vec<tmux::control::Event>,
	},
	/// A window typed into or sized a pane showing a tmux pane of a
	/// `tmux -CC` client's session ([`Daemon::cc_asked`]).
	TmuxCc {
		/// The pane the client runs in.
		gateway: u64,
		/// The tmux pane (`%N`'s number).
		pane:    u32,
		/// What the window asked.
		ask:     cc::Ask,
	},
}

/// How other threads reach the loop: the note channel, and on Unix the
/// wake socket its poll watches, poked after each note (on Windows the loop
/// waits on the channel itself).
struct Notes {
	/// The channel.
	tx:   Sender<Note>,
	/// The wake socket's write end.
	#[cfg(unix)]
	poke: UnixStream,
}

impl Notes {
	/// Sends `note` and wakes the loop; false once the loop is gone.
	fn send(&self, note: Note) -> bool {
		let sent = self.tx.send(note).is_ok();
		#[cfg(unix)]
		if sent {
			let _ = (&self.poke).write_all(&[1]);
		}
		sent
	}
}

/// What the loop sleeps on besides its timeout: the note channel, and on
/// Unix the wake socket's read end, which it polls.
struct Wakeup {
	/// The note channel.
	rx:   Receiver<Note>,
	/// The wake socket's read end (non-blocking).
	#[cfg(unix)]
	poke: UnixStream,
}

/// The loop's side of the note channel and the other threads'.
#[cfg_attr(windows, allow(clippy::unnecessary_wraps, reason = "the Unix wake socket may not open"))]
fn channel() -> io::Result<(Wakeup, Notes)> {
	let (tx, rx) = flume::unbounded();
	#[cfg(unix)]
	{
		let (poke, wake) = UnixStream::pair()?;
		poke.set_nonblocking(true)?;
		// A full wake socket already has a pending wake for the queued notes.
		wake.set_nonblocking(true)?;
		Ok((Wakeup { rx, poke }, Notes { tx, poke: wake }))
	}
	#[cfg(windows)]
	{
		Ok((Wakeup { rx }, Notes { tx }))
	}
}

/// A [`Request::Wait`] not answered yet.
struct Waiter {
	/// The connection waiting.
	client: u64,
	/// Its request id.
	id:     u64,
	/// The pane.
	pane:   u64,
	/// The condition.
	until:  Until,
	/// When the wait began.
	since:  Instant,
}

/// The daemon's state.
struct Daemon {
	/// Panes by id.
	panes:        BTreeMap<u64, Pane>,
	/// Panes windows closed while their programs ran, oldest first, for a
	/// [`Spawn::reopens`] to start again ([`Daemon::keep_closed`]).
	closed:       VecDeque<PaneState>,
	/// Last advertised hibernation capabilities and pin states.
	sleep_states: HashMap<u64, (bool, bool)>,
	/// Connections by id.
	clients:      HashMap<u64, Client>,
	/// Waits not answered yet, oldest first.
	waits:        Vec<Waiter>,
	/// Window keys, their structures and whose sizes apply.
	windows:      Windows,
	/// What every pane's screen gets until a window says otherwise.
	defaults:     ScreenDefaults,
	/// The socket the daemon listens on (panes learn it to ask back).
	socket:       PathBuf,
	/// The daemon's own user at this machine (local windows' identity).
	local:        Identity,
	/// The surface clock's origin (TSP chunk timeouts, `elapsed` ages).
	started:      Instant,
	/// The state file and when the state last went into it.
	saves:        Saves,
	/// When the daemon idles out, stops, restarts or becomes another build.
	life:         Lifecycle,
	/// The helper process that shows it in the menu bar or system tray.
	tray:         tray::Tray,
	/// The note channel, for Files tree engines' wakes (and on Windows
	/// panes' reader and exit threads).
	notes:        Arc<Notes>,
	/// The file and canvas hubs, relays, the put writer and the plugins.
	hubs:         Hubs,
	/// The prompt engine and the panes it computes bars for.
	prompts:      crate::session::prompt::Prompts,
	/// The user's omp gateway and the hosted Carlys.
	#[cfg(hosts)]
	agents:       Agents,
	/// The kernels notebook sessions run, live, starting and parked.
	#[cfg(hosts)]
	kernels:      notebooks::Kernels,
	/// The engines SQLite sessions run, live and parked.
	sqlites:      sqlite::Feeds,
	/// The profiles this daemon records for windows, which outlive them.
	recordings:   recordings::Recordings,
	/// The panes recorded as clips ([`Request::Record`]).
	casts:        cast::Casts,
	/// The tmux sessions panes' tmux clients show, and their mirrors.
	watch:        watch::Watch,
	/// This run's random name ([`Reply::Panes`]): output counts go on only
	/// within one, so a mirror resumes only from one it kept of this run.
	epoch:        u64,
	/// What the clients following the panes' attention were told
	/// ([`Daemon::attention_due`]).
	feed:         Feed,
	/// The panes' remote live audio: their typists, endpoints and calls
	/// ([`live`]).
	live:         live::Lives,
	/// The grants phones gave this host and what they were pushed
	/// ([`Daemon::push_due`]).
	#[cfg(hosts)]
	push:         push::Pushes,
}

/// What every pane's screen gets: the user's settings until a window says
/// otherwise.
struct ScreenDefaults {
	/// How every pane's screen looks and behaves ([`Looks`]).
	looks:     Looks,
	/// A window said [`Self::surfaces`] (or the state file kept what one
	/// said): saved with the state, overriding the settings next start.
	told:      bool,
	/// The built-in lenses every pane's screen runs, with the ones turned off:
	/// the user's `lenses_disabled` setting, then what a window says
	/// ([`Request::Lenses`]).
	lenses:    Registry,
	/// When idle panes go to sleep ([`hibernate`]): the user's settings,
	/// read again at each idle scan.
	hibernate: HibernateSettings,
}

/// When the daemon idles out, stops, restarts or becomes another build.
struct Lifecycle {
	/// Since when no client but the tray is attached and no program runs
	/// (`None` while one is or does): [`Daemon::idled_out`].
	idle_since: Option<Instant>,
	/// A client other than the tray has connected since the daemon started,
	/// so it idles out after [`IDLE_EXIT`] rather than [`FIRST_CLIENT`].
	joined:     bool,
	/// A local window asked it to stop ([`Request::Stop`]): the loop ends
	/// as on a stop signal.
	stopping:   bool,
	/// A local window asked it to become another build
	/// ([`Request::Upgrade`]).
	upgrade:    Option<Upgrading>,
	/// The lock file and listening socket a `tern daemon` process keeps
	/// open across the `exec` of an upgrade, or passes to its successor
	/// (`None` in process: tests and stand-ins never hand over).
	#[cfg(unix)]
	held:       Option<(RawFd, RawFd)>,
	/// The executable a `tern daemon` process started from, which a
	/// restart has it become again once it changed on disk; in process,
	/// why it never does.
	#[cfg(unix)]
	exe:        Result<restart::Exe, String>,
	/// A restart or a stop waiting for the windows it told to leave
	/// ([`Request::Restart`], [`Request::Shutdown`]).
	restarting: Option<restart::Restarting>,
	/// Whether a build was installed over the one it started from, as it
	/// last looked ([`Daemon::outdated`]).
	outdated:   restart::Outdated,
}

/// A local window's [`Request::Upgrade`], which the loop carries out once
/// it is done with the requests before it.
struct Upgrading {
	/// The client that asked.
	from:     u64,
	/// Its question's id.
	id:       u64,
	/// The executable to become.
	exe:      String,
	/// In place, or through a new process.
	handover: Handover,
}

/// The hubs and relays the daemon runs beside its panes.
struct Hubs {
	/// The file hub: open files' buffers, saves, watching, journals
	/// (`None` when its threads could not start).
	files:         Option<Hub>,
	/// The canvas hub: open canvases' records, autosaves (`None` when its
	/// threads could not start).
	canvases:      Option<canvas::hub::Hub>,
	/// The hubs were told which notes and canvases the structure names
	/// (once: orphaned ones are looked for then).
	notes_told:    bool,
	/// Scripts' browser ops in flight to windows, and which window each
	/// automated browser block lives in; CLIs' opens in flight.
	relay:         Relay,
	/// The host halves of this machine's plugins (`None`: none load here).
	#[cfg(hosts)]
	plugins:       Option<tern_plugins::host::Runtime>,
	/// The last locale accepted from a window, also used if plugins load later.
	#[cfg(hosts)]
	plugin_locale: Option<stencil_i18n::Locale>,
	/// Each window connection's board blocks, from its window structure:
	/// what a browser plugin UI's `board` lease may bind
	/// ([`Daemon::refresh_board_targets`]).
	#[cfg(hosts)]
	boards:        crate::caps::daemon::BoardTargets,
	/// Each window connection's own settings a plugin UI reads
	/// ([`Request::ViewerSettings`]).
	#[cfg(hosts)]
	viewers:       crate::caps::daemon::ViewerSettings,
	/// The writer thread's queue for [`Request::Put`] chunks (`None` until
	/// the first).
	puts:          Option<Sender<PutJob>>,
	/// The thread running windows' private bundled views (`None` until the
	/// first).
	views:         Option<bundled::Views>,
	/// The account worker answering scripts' stencil ops (`None` until the
	/// first).
	#[cfg(desktop)]
	account:       Option<crate::account::Worker>,
}

/// Why the loop ended.
#[derive(Clone, Copy)]
enum End {
	/// No window and nothing running. Its programs may have been killed
	/// rather than quit (a host shutting down), so the next daemon restores
	/// what it saved.
	Idle,
	/// Polling failed.
	Failed,
	/// Its socket was removed or taken over: no window can reach it any
	/// more, so what it runs ends with it and its state is left as last
	/// saved.
	Orphaned,
	/// Told to stop: `tern daemon` by this signal (Unix), or by a local
	/// window's [`Request::Stop`] (`None`).
	Stopped(Option<i32>),
}

/// Serves on `socket` until idle; returns at once when another daemon holds
/// it.
///
/// # Errors
/// When the socket or its lock cannot be set up.
pub fn serve(socket: &Path) -> io::Result<()> {
	serve_with(socket, Host::InProcess).map(drop)
}

/// Serves on `socket` as the `tern daemon` process: [`serve`], and on Unix
/// SIGTERM, SIGHUP and SIGINT, like a window's [`Request::Stop`], write the
/// state one last time (kept for the next daemon) and end it early; the
/// signal that did is returned. A local window may have it become another
/// build ([`Request::Upgrade`]): in place, the image that build starts is
/// given the handoff file `handoff` names; through a new process, that
/// process finds the daemon handing itself on beside the socket
/// (`successor`). Either takes the socket and every pane over.
///
/// # Errors
/// When the socket, its lock or the signal handlers cannot be set up.
pub(super) fn serve_process(socket: &Path, handoff: Option<&Path>) -> io::Result<Option<i32>> {
	serve_with(socket, Host::Process(handoff))
}

/// The omp and folders hosted Carlys get on the daemons tests serve, by
/// socket ([`carly_for_tests`]).
#[cfg(all(test, unix, hosts))]
static CARLY_FOR_TESTS: parking_lot::Mutex<
	std::collections::BTreeMap<PathBuf, (tern_carly::Launcher, CarlyDirs)>,
> = parking_lot::Mutex::new(std::collections::BTreeMap::new());

/// Has the daemon a test is about to serve on `socket` run hosted Carlys
/// with `launcher`, keeping their memory in `workspace` and their state in
/// `cache`.
#[cfg(all(test, unix, hosts))]
pub fn carly_for_tests(
	socket: &Path,
	launcher: tern_carly::Launcher,
	workspace: PathBuf,
	cache: PathBuf,
) {
	CARLY_FOR_TESTS
		.lock()
		.insert(socket.to_owned(), (launcher, CarlyDirs { workspace, cache }));
}

/// Where a daemon runs.
#[derive(Clone, Copy)]
enum Host<'a> {
	/// Inside another program (tests, stand-ins): no stop signals, never an
	/// `exec`, never a handover.
	InProcess,
	/// As `tern daemon`, with the handoff file an upgrade in place left it,
	/// if any (none: a daemon handing itself on may wait for it).
	Process(
		#[cfg_attr(windows, expect(dead_code, reason = "only a Unix daemon is handed over"))]
		Option<&'a Path>,
	),
}

/// Whether this daemon has macOS ask for Local Network access as it starts:
/// it runs from Tern's bundle on the socket Tern's launch agent serves
/// ([`super::client::agent_serves`]). macOS keeps the answer for a signed
/// bundle across updates, but for an ad hoc signed development build only
/// until its next rebuild: the daemons tests, benchmarks and `cargo run`
/// start would ask again after every build.
#[cfg(target_os = "macos")]
fn asks_local_network(socket: &Path) -> bool {
	std::env::current_exe().is_ok_and(|exe| {
		crate::firstrun::bundle_of(&exe).is_some() && super::client::agent_serves(&exe, socket)
	})
}

/// [`serve`] as `host` says; the signal that stopped it, if one did.
fn serve_with(socket: &Path, host: Host<'_>) -> io::Result<Option<i32>> {
	let process = matches!(host, Host::Process(_));
	let taken: Option<wire::Handoff> = match host {
		#[cfg(unix)]
		Host::Process(Some(path)) => handoff::take(path),
		#[cfg(unix)]
		Host::Process(None) => successor::receive(socket),
		_ => None,
	};
	let (claimed, handoff) = match taken {
		#[cfg(unix)]
		Some(taken) => match transport::adopt(socket, taken.lock, taken.listener) {
			Ok(claimed) => (Some(claimed), Some(taken)),
			Err(error) => {
				tracing::error!(error = %error, "cannot take over the daemon's socket");
				handoff::release(&taken);
				(transport::bind(socket)?, None)
			},
		},
		none => (transport::bind(socket)?, none),
	};
	let Some((claim, listener)) = claimed else {
		return Ok(None);
	};
	tracing::info!(path = %socket.display(), handed = handoff.is_some(), "daemon started");
	// The unit a desktop launched the window in is the window's: the daemon
	// leaves it before it starts any program (tern-sdk#657).
	#[cfg(target_os = "linux")]
	if process {
		super::scope::leave_launcher();
	}
	#[cfg(unix)]
	if process {
		stencil_login::env::warm();
	}
	// Its panes' programs reach the local network as this process (Tern.app,
	// from its launch agent), but end before macOS could ask about it, so it
	// never would: Tern.app's daemon has it ask once ([`asks_local_network`]).
	#[cfg(target_os = "macos")]
	if process
		&& asks_local_network(socket)
		&& let Err(error) =
			stencil_thread::Builder::new("tern-local-network", stencil_thread::Qos::Utility).spawn(
				|| stencil_platform::request_permission(stencil_platform::Permission::LocalNetwork),
			) {
		tracing::warn!(error = %error, "cannot ask for local network access");
	}
	// Builds from October to November 2026 wrote Start at login's autostart
	// entry malformed; each daemon repairs it in place. A failure is logged
	// where it happens, and without a config directory there is none.
	#[cfg(target_os = "linux")]
	if process {
		let _ = stencil_platform::repair_login_agent(&crate::daemon::LOGIN);
	}
	#[cfg(unix)]
	let held = process.then(|| transport::descriptors(&claim, &listener));
	let (wakeup, notes) = channel()?;
	if process {
		#[cfg(unix)]
		stencil_os::signal::catch(&STOP_SIGNALS)?;
	}
	if let Some(dir) = profile::blob_cache() {
		stencil_thread::Builder::new("tern-daemon-prune", stencil_thread::Qos::Background)
			.spawn(move || {
				if let Err(error) = stencil_term::prune_blob_cache(&dir, profile::BLOB_CACHE_BYTES) {
					tracing::warn!(path = %dir.display(), error = %error, "cannot prune the blob cache");
				}
			})
			.expect("cannot start daemon blob cache pruning");
	}
	let mut daemon = Daemon::new(socket, Store::new(state::path(socket)), notes);
	// Its machine has a user, who is told there while they are at it.
	#[cfg(hosts)]
	daemon.push.idle_from(stencil_platform::user_idle);
	// Whoever started this daemon, its user is back: phones and windows may
	// start it again from now on.
	if let Some(marker) = daemon.saves.store.marker() {
		state::release(&marker);
	}
	#[cfg(unix)]
	{
		daemon.life.held = held;
		if process {
			daemon.life.exe = restart::Exe::current();
		}
	}
	#[cfg(all(test, unix, hosts))]
	{
		let hosted = CARLY_FOR_TESTS.lock().remove(socket);
		if let Some((launcher, dirs)) = hosted {
			daemon.agents.carly_launcher = launcher;
			daemon.agents.carly_dirs = Some(dirs);
		}
	}
	// SQLite sessions stage their windows' files in the cache, where an
	// earlier daemon's leftovers go now.
	if process {
		daemon.sqlites.stage_in_cache();
	}
	// Panes started before any window says (restored ones, scripts') follow
	// the settings.
	let settings = Settings::load();
	daemon.defaults.looks.surfaces = surfaces_of(&settings);
	daemon.defaults.looks.scrollback = settings.scrollback_lines;
	daemon.defaults.lenses.set_off(&settings.lenses_disabled);
	daemon.defaults.hibernate = settings.hibernate.clone();
	daemon.defaults.looks.prompt = settings.prompt_config();
	// Control files of panes an earlier daemon ran: those handed over or
	// restored below get theirs again.
	daemon.prompts.clear_files();
	daemon.load_plugins(&settings);
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	if process {
		daemon.tray = tray::Tray::of(socket, settings.tray_icon, &daemon.notes);
	}
	accept(listener, Arc::clone(&daemon.notes))?;
	let mut gc_ok = true;
	match handoff {
		#[cfg(unix)]
		Some(handoff) => daemon.take_over(handoff),
		// Holding the socket, a state file left is an earlier daemon's, and
		// so is a handoff no image took over (one that died or hung in its
		// `exec`), which nothing reads any more.
		_ => {
			#[cfg(unix)]
			if let Some(path) = daemon.saves.store.handoff() {
				let _ = std::fs::remove_file(path);
			}
			match daemon.saves.store.load() {
				Ok(Some(saved)) => daemon.restore(saved),
				Ok(None) => {},
				Err(_) => gc_ok = false,
			}
		},
	}
	if gc_ok {
		daemon.gc_snapshots();
	}
	#[cfg(hosts)]
	{
		let keeper_notes = Arc::clone(&daemon.notes);
		super::keepalive::start(move || {
			let (tx, rx) = flume::bounded(1);
			if !keeper_notes.send(Note::Keepalive(tx)) {
				return None;
			}
			rx.recv().ok()
		});
	}
	let end = daemon.run(wakeup, &claim);
	daemon.stop_plugins();
	daemon.tmux_stop();
	// What the programs showed last is saved for the next daemon to restore:
	// stopped, they die with this one; idle, they ended while no window
	// watched. An orphaned daemon's socket, and so its state file, may be
	// another daemon's by now.
	if matches!(end, End::Stopped(_) | End::Idle)
		&& let Some(saved) = daemon.state()
	{
		let retire = std::mem::take(&mut daemon.saves.retire_snapshots);
		daemon.saves.store.save(StateUpdate::full(saved, retire));
	}
	let signal = match end {
		End::Stopped(signal) => signal,
		End::Idle | End::Failed | End::Orphaned => None,
	};
	// A stop takes down the old daemons still reaping the programs they
	// handed on, too.
	#[cfg(target_os = "macos")]
	if process && matches!(end, End::Stopped(_)) {
		successor::end_reapers(socket);
	}
	tracing::info!(
		kind = match end {
			End::Idle => "idle",
			End::Failed => "failed",
			End::Orphaned => "orphaned",
			End::Stopped(_) => "stopped",
		},
		"daemon stopped"
	);
	daemon.saves.store.close();
	drop(claim);
	Ok(signal)
}

/// Starts the accept task: each window gets a connection task.
fn accept(listener: Listener, notes: Arc<Notes>) -> io::Result<()> {
	let mut listener = listener.into_async()?;
	stencil_os::io(stencil_thread::Qos::User).spawn(async move {
		for id in 1u64.. {
			let stream = match listener.accept().await {
				Ok(Some(stream)) => stream,
				Ok(None) => break,
				Err(error) => {
					tracing::warn!(error = %error, "cannot accept daemon client");
					continue;
				},
			};
			let pid = transport::client_pid(&stream).ok();
			tokio::spawn(connection(id, stream, pid, Arc::clone(&notes), Budget::default()));
		}
	});
	Ok(())
}

/// Relays requests and replies for one window. A read EOF still lets its
/// queued replies finish, and a failed write (the window stopped reading)
/// still lets the requests it sent before it hung up be read. Overflow, in
/// contrast, drops even a blocked write: the receiver can't continue from
/// the missing frame.
async fn connection(
	id: u64,
	stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
	pid: Option<u32>,
	notes: Arc<Notes>,
	budget: Budget,
) {
	use tokio::io::AsyncWriteExt as _;

	let (frames, queue) = budget.channel();
	// While saving, keep answering and immediately hanging up until the
	// claim goes, so clients do not take this daemon for gone early.
	if !notes.send(Note::Joined(id, frames, pid)) {
		return;
	}
	let (reader, mut writer) = tokio::io::split(stream);
	let drain = async {
		while let Ok(frame) = queue.recv_async().await {
			if let Err(error) = frame.bytes.write_to(&mut writer).await {
				tracing::debug!(id, error = %error, "daemon client writer ended");
				break;
			}
		}
		let _ = writer.shutdown().await;
	};
	let outbound = async {
		tokio::select! {
			biased;
			() = budget.overflowed() => {
				tracing::warn!(id, "daemon client reply budget exceeded");
				true
			},
			() = drain => false,
		}
	};
	tokio::pin!(outbound);
	let requests = read_requests(id, reader, &notes);
	tokio::pin!(requests);
	let read_ended = tokio::select! {
		overflowed = &mut outbound => {
			// A window closing for good says so, then shuts its socket both
			// ways, which on Linux fails a write here before the read takes
			// what it said.
			if !overflowed {
				requests.await;
			}
			false
		},
		() = &mut requests => true,
	};
	notes.send(Note::Gone(id));
	if read_ended {
		// Once the loop has processed Gone, its last queued reply (e.g. a
		// script's answer) can still be on its way to the socket.
		outbound.await;
	}
}

/// Reads a window's requests in order until it leaves; the first picks
/// the connection's protocol.
async fn read_requests(id: u64, mut reader: impl tokio::io::AsyncRead + Unpin, notes: &Notes) {
	let mut is_json = None;
	loop {
		let payload = match wire::read_frame_async(&mut reader).await {
			Ok(payload) => payload,
			Err(error) => {
				if !matches!(
					error.kind(),
					io::ErrorKind::UnexpectedEof
						| io::ErrorKind::ConnectionReset
						| io::ErrorKind::BrokenPipe
				) {
					tracing::warn!(id, error = %error, "cannot read daemon request");
				}
				return;
			},
		};
		let is_json = *is_json.get_or_insert_with(|| json::opens(&payload));
		let decoded = if payload.len() <= INLINE_DECODE {
			decode_request(id, payload, is_json)
		} else {
			let (done, result) = flume::bounded(1);
			stencil_thread::pool(stencil_thread::Qos::User).spawn(move || {
				let _ = done.send(decode_request(id, payload, is_json));
			});
			match result.recv_async().await {
				Ok(decoded) => decoded,
				Err(error) => {
					tracing::error!(id, %error, "daemon request decoder ended");
					return;
				},
			}
		};
		match decoded {
			Ok(note) => {
				if !notes.send(note) {
					return;
				}
			},
			Err(DecodeError::Unknown) => {
				tracing::debug!(id, "request of a newer protocol ignored");
			},
			Err(error @ DecodeError::Malformed) => {
				tracing::warn!(id, error = %error, "malformed daemon request");
				return;
			},
		}
	}
}

/// Decodes one request on the IO driver for small frames, or the CPU pool for
/// large ones.
fn decode_request(id: u64, payload: Vec<u8>, is_json: bool) -> Result<Note, DecodeError> {
	let _span = tracing::trace_span!(
		"daemon_decode",
		id,
		kind = payload.first().copied(),
		bytes = payload.len()
	)
	.entered();
	if is_json {
		json::decode(&payload).map(|message| match message {
			json::Message::Hello => Note::JsonHello(id),
			json::Message::Browser { id: op, json } => {
				Note::Request(id, Request::Browser { id: op, json })
			},
			json::Message::Fork { id: op_id, op } => Note::Fork { client: id, id: op_id, op },
			json::Message::Stencil { id: op_id } => Note::Stencil { client: id, id: op_id },
		})
	} else {
		Request::decode(Bytes::from(payload)).map(|request| Note::Request(id, request))
	}
}

impl Daemon {
	/// A daemon without panes or clients, listening on `socket`, saving to
	/// `store`; Files tree engines (and on Windows panes) report through
	/// `notes`.
	fn new(socket: &Path, store: Store, notes: Notes) -> Self {
		let files = Hub::start(store.journals())
			.inspect_err(|error| {
				tracing::error!(error = %error, "cannot start daemon file hub");
			})
			.ok();
		let canvases = canvas::hub::Hub::start(store.journals())
			.inspect_err(|error| {
				tracing::error!(error = %error, "cannot start daemon canvas hub");
			})
			.ok();
		let notes = Arc::new(notes);
		#[cfg(hosts)]
		let push = push::Pushes::new(store.push_grants(), &notes);
		Self {
			panes: BTreeMap::new(),
			closed: VecDeque::new(),
			sleep_states: HashMap::new(),
			clients: HashMap::new(),
			waits: Vec::new(),
			windows: Windows {
				layouts:    BTreeMap::new(),
				revisions:  HashMap::new(),
				revision:   0,
				dropped:    stencil_hash::HashSet::default(),
				next_block: 1,
				focused:    None,
				sizing:     HashMap::new(),
				unseen:     stencil_hash::HashMap::default(),
				checkouts:  stencil_hash::HashMap::default(),
				every:      0,
				order:      Vec::new(),
				showing:    stencil_hash::HashMap::default(),
			},
			defaults: ScreenDefaults {
				looks:     Looks { surfaces: surfaces_of(&Settings::default()), ..Looks::default() },
				told:      false,
				lenses:    Registry::default(),
				hibernate: HibernateSettings::default(),
			},
			socket: socket.to_path_buf(),
			local: Identity::local(),
			started: Instant::now(),
			saves: Saves {
				store,
				dirty: false,
				resume_dirty: false,
				relaid: false,
				stored: false,
				saved_at: None,
				relaid_at: None,
				retire_snapshots: Vec::new(),
				retained_snapshots: std::collections::HashSet::new(),
				awaiting: HashMap::new(),
			},
			life: Lifecycle {
				idle_since:        None,
				joined:            false,
				stopping:          false,
				upgrade:           None,
				#[cfg(unix)]
				held:              None,
				#[cfg(unix)]
				exe:               Err(String::from("this daemon runs inside another program")),
				restarting:        None,
				outdated:          restart::Outdated::default(),
			},
			tray: tray::Tray::none(),
			notes,
			hubs: Hubs {
				files,
				canvases,
				notes_told: false,
				relay: Relay::default(),
				#[cfg(hosts)]
				plugins: None,
				#[cfg(hosts)]
				plugin_locale: None,
				#[cfg(hosts)]
				boards: Default::default(),
				#[cfg(hosts)]
				viewers: Default::default(),
				puts: None,
				views: None,
				#[cfg(desktop)]
				account: None,
			},
			prompts: crate::session::prompt::Prompts::in_dir(prompt::control_dir(socket)),
			#[cfg(hosts)]
			agents: Agents {
				#[cfg(hosts)]
				omp:                          None,
				#[cfg(hosts)]
				omp_launcher:                 crate::omp::command,
				#[cfg(hosts)]
				carlys:                       HashMap::new(),
				#[cfg(hosts)]
				parked_carlys:                park::Parked::new(CARLY_PARK, CARLY_PARKED),
				#[cfg(hosts)]
				carly_launcher:               Arc::new(crate::omp::hosted_carly_command),
				#[cfg(hosts)]
				carly_dirs:                   crate::settings::config_dir()
					.zip(stencil_os::user::Env::current().cache_dir("Tern"))
					.map(|(config, cache)| CarlyDirs {
						workspace: config.join("carly"),
						cache:     cache.join("carly"),
					}),
			},
			#[cfg(hosts)]
			kernels: notebooks::Kernels::default(),
			sqlites: sqlite::Feeds::default(),
			recordings: recordings::Recordings::default(),
			casts: cast::Casts::default(),
			watch: watch::Watch::default(),
			epoch: epoch(),
			feed: Feed::default(),
			live: live::Lives::default(),
			#[cfg(hosts)]
			push,
		}
	}

	/// A daemon on Windows cannot become another build in place (no
	/// `exec`): why, for [`Request::Upgrade`].
	#[cfg(windows)]
	#[expect(
		clippy::unused_self,
		clippy::needless_pass_by_ref_mut,
		reason = "the Unix `hand_over`'s signature, which takes the held socket"
	)]
	fn hand_over(&mut self, _exe: &str) -> String {
		String::from("a daemon on Windows cannot upgrade in place")
	}

	/// A daemon on Windows cannot pass its programs' pseudoconsoles to
	/// another process: why, for [`Request::Upgrade`].
	#[cfg(windows)]
	#[expect(
		clippy::unused_self,
		clippy::needless_pass_by_ref_mut,
		reason = "the Unix `hand_on`'s signature, which takes the held socket"
	)]
	fn hand_on(&mut self, _exe: &str) -> String {
		String::from("a daemon on Windows cannot hand its programs to another process")
	}

	/// Hands the file hub the notes and the canvas hub the canvases the
	/// structure names, the first time there is one (restored or
	/// published): note files and canvases nothing names are orphans
	/// ([`Hub::reconcile_notes`], [`canvas::hub::Hub::reconcile`]).
	fn tell_notes(&mut self) {
		if self.hubs.notes_told || self.windows.layouts.is_empty() {
			return;
		}
		if let Some(hub) = &self.hubs.files {
			let named = self
				.windows
				.layouts
				.values()
				.flat_map(|layout| files::hub::note_ids_in(layout))
				.collect();
			hub.reconcile_notes(named);
		}
		if let Some(hub) = &self.hubs.canvases {
			let named = self
				.windows
				.layouts
				.values()
				.flat_map(|layout| canvas::canvas_ids_in(layout))
				.collect();
			hub.reconcile(named);
		}
		self.hubs.notes_told = true;
	}

	/// Sends `reply` to every welcomed window (not scripts) that sees window
	/// key `window` ([`KeyState::sees`]) except `skip`, and of those only to
	/// the windows whose protocol level `level` admits, for a reply older
	/// windows get in another form.
	fn broadcast_at(
		&mut self,
		reply: &Reply,
		skip: Option<u64>,
		window: &str,
		level: impl Fn(u32) -> bool,
	) {
		let pane_seq = match reply.route() {
			Some(Route::Pane(pane)) => self.panes.get(&pane).map_or(0, |p| p.seq),
			_ => 0,
		};
		Self::broadcast_frame(
			&mut self.clients,
			reply,
			&OnceCell::new(),
			skip,
			window,
			pane_seq,
			level,
		);
	}

	/// [`Daemon::broadcast_at`] of `reply` as `frame`, framed when it is
	/// still empty. A pane's reply reaches a window that pulls its screens
	/// only once that pane is in sync there ([`Client::hears`]).
	///
	/// For [`wire::CREDIT_LEVEL`] windows, pane-stream replies are bounded by
	/// per-pane/aggregate parsed-byte credit and outbox headroom: when a
	/// viewer lags behind on a pane, only that pane pauses (recording its last
	/// delivered `seq`) instead of terminating the connection, and catches up
	/// cleanly once credit returns.
	fn broadcast_frame(
		clients: &mut HashMap<u64, Client>,
		reply: &Reply,
		frame: &OnceCell<Option<SharedFrame>>,
		skip: Option<u64>,
		window: &str,
		pane_seq: u64,
		level: impl Fn(u32) -> bool,
	) {
		let pane = match reply.route() {
			Some(Route::Pane(pane)) => Some(pane),
			_ => None,
		};
		let metered_stream = matches!(
			reply,
			Reply::Output { .. }
				| Reply::Blob { .. }
				| Reply::Image { .. }
				| Reply::PasswordInput { .. }
				| Reply::Tmux { .. }
				| Reply::KeepOpen { .. }
				| Reply::PromptValues { .. }
				| Reply::PromptConfig { .. }
				| Reply::UiFrame { .. }
				| Reply::LensView { .. }
				| Reply::Exited { .. }
		);
		let receipts = LiveReceipts::default();
		for (&id, client) in clients {
			if !(client.conn.ready
				&& client.conn.kind.is_window()
				&& client.key.sees(window)
				&& Some(id) != skip
				&& level(client.conn.version)
				&& pane.is_none_or(|pane| client.hears(pane)))
			{
				continue;
			}
			if let Some(pane) = pane
				&& client.metered()
				&& metered_stream
			{
				if client.pane_paused(pane) {
					continue;
				}
				let Some(frame) =
					frame.get_or_init(|| shared_frame(reply, wire::MAX_FRAME + size_of::<u32>()))
				else {
					client.view.pause(pane, u64::MAX);
					continue;
				};
				let charge = pane_charge(frame);
				let sent = receipts.send(client, pane, reply, std::iter::empty(), frame, charge);
				let flow = client.view.flow_mut(pane);
				if sent {
					flow.prefix_sent = !matches!(reply, Reply::Output { .. });
				} else {
					// Replay is safe only when the window didn't already take
					// any of the frames after the last Output marker.
					let last = match reply {
						Reply::Output { seq, .. } => seq.saturating_sub(1),
						_ => pane_seq,
					};
					flow.paused_at = Some(if flow.prefix_sent { u64::MAX } else { last });
					tracing::debug!(id, pane, "pane output paused for a slow mirror");
				}
				continue;
			}
			if let Some(frame) = frame.get_or_init(|| shared_frame(reply, usize::MAX)) {
				let _ = client.conn.tx.send_frame(frame.clone());
			}
		}
	}

	/// Resizes pane `pane` to `(cols, rows, width, height)` as the window
	/// whose sizes apply asked (a tmux mirror takes only the pixels: tmux
	/// sizes its panes). Its program hears it (`SIGWINCH`), and so does its
	/// live surface (TSP `resize`, which windows of
	/// [`wire::SURFACE_SIZE_LEVEL`] leave to the daemon) when its columns or
	/// cell size changed, so it hears one width however many windows show it.
	fn resize_pane(&mut self, pane: u64, (cols, rows, width, height): (u16, u16, u16, u16)) {
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		// A sleeping pane keeps the size for its wake.
		if p.resize_asleep(cols, rows, width, height) {
			self.saves.dirty = true;
			return;
		}
		let (cols, rows) = if p.shadow.is_some() {
			(p.term.screen().cols(), p.term.screen().rows())
		} else {
			(cols, rows)
		};
		self.saves.dirty = true;
		p.state_dirty = true;
		let before = (p.term.screen().cols(), p.term.screen().cell_size());
		let resized = p.resize(cols, rows, width, height);
		// A rewrap renumbers the scrollback: no replay spans it.
		p.sent.numbered(p.seq, p.term.screen().history_generation());
		let screen = p.term.screen();
		let (cols, rows, cell) = (screen.cols(), screen.rows(), screen.cell_size());
		let live = screen.surfaces().live().map(|s| s.id().to_owned());
		if (cols, cell) != before
			&& let Some(sf) = live
		{
			let event = serde_json::json!({
				"ev": "resize",
				"sf": sf,
				"cols": cols,
				"cell": {"w": cell.width, "h": cell.height},
				"visible": !self.windows.unseen.contains_key(&pane),
			});
			p.term.respond(|s| s.surface_event(&event));
		}
		if resized {
			self.cast_resized(pane);
			self.emit(&Event::PaneResized { pane, cols, rows });
		}
	}

	/// Pane `pane`'s pane-scoped `reply` to its window key's windows.
	fn tell_pane(&mut self, pane: u64, reply: &Reply) {
		self.tell_pane_at(pane, reply, |_| true);
	}

	/// [`Daemon::tell_pane`] to only the windows whose protocol level
	/// `level` admits ([`Daemon::broadcast_at`]). A reply on the pane's
	/// stream that windows pulling their screens get in this form is kept
	/// for one resuming ([`Pane::sent`]), whether one listens now or not.
	fn tell_pane_at(&mut self, pane: u64, reply: &Reply, level: impl Fn(u32) -> bool) {
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		let log = level(wire::PULL_LEVEL) && reply.route() == Some(Route::Pane(pane));
		let frame = OnceCell::new();
		Self::broadcast_frame(&mut self.clients, reply, &frame, None, &p.window, p.seq, level);
		if log {
			let output = matches!(reply, Reply::Output { .. });
			// Reuse the live frame. Without a listener, don't build one
			// larger than the entire replay log just to evict it.
			let bytes = frame
				.into_inner()
				.unwrap_or_else(|| shared_frame(reply, replay::REPLAY_CAP));
			if let Some(bytes) = bytes {
				p.sent.log(p.seq, output, bytes);
			} else {
				p.sent.gap(p.seq, output);
			}
		}
	}

	/// Tells pane `id`'s windows whether its program waits for a password
	/// ([`Reply::PasswordInput`]) when that changed since they were last
	/// told, so they protect the keystrokes typed into it.
	fn check_password(&mut self, id: u64) {
		let Some(pane) = self.panes.get_mut(&id).filter(|p| p.shadow.is_none()) else {
			return;
		};
		let on = pane.password_input();
		if pane.password == Some(on) {
			return;
		}
		pane.password = Some(on);
		self.tell_pane(id, &Reply::PasswordInput { pane: id, on });
		self.update_sleep_state(id);
	}

	/// [`Daemon::check_password`] for every pane whose windows' news is old.
	#[cfg(unix)]
	fn check_passwords(&mut self) {
		let changed: Vec<u64> = self
			.panes
			.iter()
			.filter(|(_, p)| p.shadow.is_none() && p.password != Some(p.password_input()))
			.map(|(&id, _)| id)
			.collect();
		for id in changed {
			self.check_password(id);
		}
	}

	/// A window is attached: someone hears about the panes.
	#[cfg(unix)]
	fn watched(&self) -> bool {
		self
			.clients
			.values()
			.any(|c| c.conn.ready && c.conn.kind.is_window())
	}

	/// The loop: waits for the notes, applies requests, parses and tees
	/// output, notices exits, saves the state, until it idles out, polling
	/// fails, a stop signal arrives or `claim` is lost.
	fn run(&mut self, wakeup: Wakeup, claim: &Claim) -> End {
		stencil_thread::set(stencil_thread::Qos::User);
		let mut checked = Instant::now();
		let mut followed = Instant::now();
		let mut scanned = Instant::now();
		let mut capabilities = Instant::now();
		#[cfg(unix)]
		let mut asked = Instant::now();
		loop {
			// Closed pseudoterminals whose program has not been reaped yet
			// are checked again shortly, as is a structure waiting to be
			// saved.
			// So are panes going to sleep or waking.
			let reaping = self
				.panes
				.values()
				.any(|p| p.sleep.is_awake() && !p.open && p.exited.is_none())
				|| self.sleep_changing();
			// Idle waits wake it when they may hold.
			let paused = self.clients.values().any(|c| c.view.any_paused());
			let timeout = if reaping || self.saves.relaid || paused {
				50
			} else {
				self.idle_wait().map_or(1000, |ms| ms.min(1000))
			};
			// A held synchronized update or a predicted prompt times out
			// on the screen itself, without output to wake the loop.
			let timeout = self.sync_wait().map_or(timeout, |ms| timeout.min(ms));
			// What changed too soon after the followers' last summary is
			// told once it may be.
			let timeout = self
				.attention_wait(Instant::now())
				.map_or(timeout, |ms| timeout.min(ms));
			// A push held back while somebody looked goes when its time
			// comes.
			#[cfg(hosts)]
			let timeout = self
				.push_wait(Instant::now())
				.map_or(timeout, |ms| timeout.min(ms));
			// A daemon nobody watches does not poll the panes' terminals.
			#[cfg(unix)]
			let timeout = if self.watched() {
				let left = PASSWORD_EVERY.saturating_sub(asked.elapsed()).as_millis();
				timeout.min(i32::try_from(left).unwrap_or(i32::MAX))
			} else {
				timeout
			};
			if !self.wait(&wakeup, timeout) {
				return End::Failed;
			}
			#[cfg(unix)]
			if let Some(signal) = stencil_os::signal::take().first(&STOP_SIGNALS) {
				return End::Stopped(Some(signal));
			}
			// Before the stop it may ask for.
			self.restart_due(Instant::now());
			if self.life.stopping {
				return End::Stopped(None);
			}
			if !self.sleep_changing()
				&& let Some(Upgrading { from, id, exe, handover }) = self.life.upgrade.take()
			{
				// Back only when it failed.
				let error = match handover {
					Handover::InPlace => self.hand_over(&exe),
					Handover::Successor => self.hand_on(&exe),
				};
				tracing::warn!(error = %error, ?handover, "cannot hand the daemon over");
				self.send(from, &Reply::Error { id, error });
			}
			self.tray_due(Instant::now());
			if checked.elapsed() >= CLAIM_CHECK {
				if !claim.held() {
					return End::Orphaned;
				}
				checked = Instant::now();
			}
			self.pump_due();
			self.resume_deliveries();
			self.reap();
			self.poll_sleepers();
			if capabilities.elapsed() >= Duration::from_secs(10) {
				if self
					.clients
					.values()
					.any(|c| c.conn.ready && c.conn.kind.is_window())
				{
					self.refresh_sleep_states();
				}
				capabilities = Instant::now();
			}
			if scanned.elapsed() >= SCAN_EVERY {
				self.scan_idle();
				scanned = Instant::now();
			}
			if followed.elapsed() >= FOLLOW_EVERY {
				self.follow_dirs();
				followed = Instant::now();
			}
			#[cfg(hosts)]
			self.sweep_carlys();
			#[cfg(hosts)]
			self.sweep_notebooks();
			self.sweep_sqlites(Instant::now());
			#[cfg(unix)]
			if asked.elapsed() >= PASSWORD_EVERY && self.watched() {
				self.check_passwords();
				asked = Instant::now();
			}
			self.answer_waits();
			self.attention_due(Instant::now());
			#[cfg(hosts)]
			self.push_due(Instant::now());
			self.autosave();
			if self.idled_out(Instant::now()) {
				return End::Idle;
			}
		}
	}

	/// Whether, at `now`, no client has been attached and no program has
	/// run (a pane kept open outlives its program until it is killed) for
	/// [`IDLE_EXIT`], or [`FIRST_CLIENT`] while no client has connected yet;
	/// the idle stretch starts at the first call that finds it so. The
	/// tray is no client here: the daemon's own helper neither holds it
	/// nor is the first window it waits for.
	fn idled_out(&mut self, now: Instant) -> bool {
		let idle = self
			.clients
			.values()
			.all(|c| c.conn.kind == ClientKind::Tray)
			&& self
				.panes
				.values()
				.all(|p| p.shadow.is_some() || (p.exited.is_some() && !p.keep_open));
		self.life.idle(idle, now)
	}

	/// Milliseconds until the first pane's screen times out a held
	/// synchronized update or a predicted prompt
	/// ([`Terminal::sync_deadline`]); `None` when none holds one.
	fn sync_wait(&self) -> Option<i32> {
		let first = self
			.panes
			.values()
			.filter_map(|p| p.term.sync_deadline())
			.min()?;
		let left = first.saturating_duration_since(Instant::now()).as_millis();
		Some(i32::try_from(left).unwrap_or(i32::MAX))
	}

	/// Pumps the panes whose screens are past their
	/// [`Terminal::sync_deadline`], so a timed-out prediction or update is
	/// undone on the authoritative screen (and in the snapshots new windows
	/// get) though the program wrote nothing; windows' mirrors time out on
	/// their own.
	fn pump_due(&mut self) {
		let now = Instant::now();
		let due: Vec<u64> = self
			.panes
			.iter()
			.filter(|(_, p)| p.term.sync_deadline().is_some_and(|at| at <= now))
			.map(|(&id, _)| id)
			.collect();
		for id in due {
			if let Some(p) = self.panes.get_mut(&id) {
				p.state_dirty = true;
			}
			self.saves.dirty = true;
			self.output(id);
		}
	}

	/// Sleeps until the wake socket is poked (at most `timeout`
	/// milliseconds), then applies every note waiting; false when polling
	/// fails.
	#[cfg(unix)]
	fn wait(&mut self, wakeup: &Wakeup, timeout: i32) -> bool {
		// The stop signals' socket too ([`STOP_SIGNALS`]; -1, skipped, in a
		// daemon that does not catch them): the loop takes them after.
		let signals = stencil_os::signal::fd().map_or(-1, |fd| fd.as_raw_fd());
		let mut fds = [
			libc::pollfd { fd: wakeup.poke.as_raw_fd(), events: libc::POLLIN, revents: 0 },
			libc::pollfd { fd: signals, events: libc::POLLIN, revents: 0 },
		];
		// SAFETY: two valid pollfds that outlive the call.
		let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
		if ready < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
			tracing::error!(error = %io::Error::last_os_error(), "daemon polling failed");
			return false;
		}
		if fds[0].revents != 0 {
			drain(&wakeup.poke);
			while let Ok(note) = wakeup.rx.try_recv() {
				self.note(note);
			}
		}
		true
	}

	/// Sleeps until a note arrives (at most `timeout` milliseconds), then
	/// applies it and every other waiting. False when no thread can send
	/// any more.
	#[cfg(windows)]
	fn wait(&mut self, wakeup: &Wakeup, timeout: i32) -> bool {
		let timeout = Duration::from_millis(u64::try_from(timeout).unwrap_or(0));
		match wakeup.rx.recv_timeout(timeout) {
			Ok(note) => self.note(note),
			Err(RecvTimeoutError::Timeout) => return true,
			Err(_) => return false,
		}
		while let Ok(note) = wakeup.rx.try_recv() {
			self.note(note);
		}
		true
	}

	/// Milliseconds until the first idle wait may hold (the loop wakes for
	/// it), `None` without idle waits.
	fn idle_wait(&self) -> Option<i32> {
		self
			.waits
			.iter()
			.filter_map(|w| {
				let Until::Idle(ms) = w.until else {
					return None;
				};
				let pane = self.panes.get(&w.pane)?;
				let quiet = pane.wrote_at.max(w.since).elapsed();
				let left = Duration::from_millis(u64::from(ms)).saturating_sub(quiet);
				Some(i32::try_from(left.as_millis()).unwrap_or(i32::MAX).max(1))
			})
			.min()
	}

	/// Answers the waits whose condition holds, and those that can no
	/// longer be met.
	fn answer_waits(&mut self) {
		if self.waits.is_empty() {
			return;
		}
		let mut answers = Vec::new();
		let mut unblocked = Vec::new();
		self.waits.retain(|w| {
			let outcome = match self.panes.get(&w.pane) {
				Some(pane) => pane.meets(w.until, w.since),
				None => Some(Err("the pane was closed")),
			};
			let Some(outcome) = outcome else {
				return true;
			};
			unblocked.push(w.pane);
			answers.push((w.client, match outcome {
				Ok(status) => Reply::Waited { id: w.id, status },
				Err(error) => Reply::Error { id: w.id, error: error.to_owned() },
			}));
			false
		});
		for (client, reply) in answers {
			self.send(client, &reply);
		}
		for pane in unblocked {
			self.update_sleep_state(pane);
		}
	}

	/// Pane `id`'s reader queued output or reached the end of it: parses
	/// what it queued ([`Daemon::output`]) and notes a closed
	/// pseudoterminal, whose program the loop then reaps.
	fn pane_wrote(&mut self, id: u64) {
		self.output(id);
		if let Some(pane) = self.panes.get_mut(&id)
			&& pane.open
			&& pane.term.output_closed()
		{
			tracing::debug!(id, "pane pty output ended");
			pane.open = false;
		}
	}

	/// The surface clock sample (ms since [`Self::started`], with the
	/// instant used to measure them).
	fn clock(&self) -> SurfaceClock {
		SurfaceClock::realtime_since(self.started)
	}

	/// Parses what pane `id`'s program wrote (queued in its terminal), tees
	/// it to the windows and tells subscribers what it changed.
	///
	/// Windows at [`wire::BLOB_LEVEL`] or later get the surface images the
	/// screen took in as [`Reply::Blob`]s, then the output without the TSP
	/// `b` messages that carried them, so they neither receive the images
	/// base64-encoded nor decode and hash them again; windows at
	/// [`wire::IMAGE_LEVEL`] also get the kitty graphics images the screen
	/// decoded from direct uploads as [`Reply::Image`]s, and the output with
	/// a reference in place of each upload, so they neither receive nor
	/// decode those either; older windows get the output raw. Only the forms
	/// some window takes are made.
	fn output(&mut self, id: u64) {
		let _span = tracing::trace_span!("daemon_output", id).entered();
		// A pane asleep, going to sleep or waking tees nothing.
		if self.panes.get(&id).is_some_and(|p| !p.sleep.is_awake()) {
			self.sleeper_output(id);
			return;
		}
		let clock = self.clock();
		let recorded = self.cast_takes(id);
		let Some(pane) = self.panes.get_mut(&id) else {
			return;
		};
		// A tmux pane's mirror reaches only the windows that know them.
		let shadow = pane.shadow.is_some();
		let floor = if shadow { wire::TMUX_LEVEL } else { 0 };
		let mut tee = output_tee(&self.clients, &pane.window, floor);
		// A recording takes the output as the program wrote it.
		let raw_wanted = tee.raw.is_some();
		if recorded {
			tee.raw.get_or_insert_default();
		}
		// The form windows pulling their screens get, attached or not: one
		// resuming takes what it missed from it ([`Pane::sent`]).
		tee.imageless.get_or_insert_default();
		pane.term.set_surface_clock(clock);
		pane.term.pump_tee(&mut tee);
		let blobs = pane.term.screen_mut().take_relayed_blobs();
		let images = pane.term.screen_mut().take_relayed_images();
		// A `tmux -CC` client's control mode ([`cc`]).
		let control = pane.term.screen_mut().take_tmux_control();
		if tee.parsed == 0 && blobs.is_empty() && images.is_empty() {
			return;
		}
		self.saves.dirty = true;
		pane.state_dirty = true;
		pane.wrote_at = Instant::now();
		let (events, hooks, observed, resume_changed, sleep_changed) = answer(id, pane);
		// Nobody hears of a mirror: its program is the tmux pane's.
		let (events, hooks, observed) = if shadow {
			(Vec::new(), Vec::new(), None)
		} else {
			if resume_changed {
				self.saves.resume_dirty = true;
			}
			(events, hooks, observed)
		};
		if let Some((state, new_prompt)) = observed {
			self.prompt_observe(id, state, new_prompt);
		}
		let Some(pane) = self.panes.get_mut(&id) else {
			return;
		};
		if pane.typed.as_ref().is_some_and(|t| t.line.is_some())
			&& state::at_prompt(pane.term.screen())
			&& let Some(line) = pane.typed.as_mut().and_then(|t| t.line.take())
		{
			tracing::debug!(id, "shell reopening the program it ran");
			pane.term.write(format!("{line}\r").as_bytes());
		}
		let blobbed = |level: u32| level >= floor && level >= wire::BLOB_LEVEL;
		let imaged = |level: u32| level >= floor && level >= wire::IMAGE_LEVEL;
		pane.seq += 1;
		let seq = pane.seq;
		// Output that folds or unscrolls renumbers the scrollback.
		let numbering = pane.term.screen().history_generation();
		pane.sent.numbered(seq, numbering);
		let output = |bytes: Option<Vec<u8>>| {
			let bytes = Bytes::from(bytes.filter(|bytes| !bytes.is_empty())?);
			Some(Reply::Output { pane: id, bytes, seq, credit: 0 })
		};
		// Each output reaches a window that pulls, if only as its count, so
		// the last one it applied says exactly where it is.
		let bytes = Bytes::from(tee.imageless.unwrap_or_default());
		if blobs.is_empty() && images.is_empty() {
			let empty = bytes.is_empty();
			let imageless = Reply::Output { pane: id, bytes, seq, credit: 0 };
			self.tell_pane_at(id, &imageless, |level| {
				imaged(level) && (level >= wire::PULL_LEVEL || !empty)
			});
		} else {
			self.tell_asset_output(id, floor, blobs, images, bytes);
		}
		if let Some(blobless) = output(tee.blobless) {
			self.tell_pane_at(id, &blobless, |level| blobbed(level) && !imaged(level));
		}
		let mut raw = tee.raw;
		if recorded && let Some(bytes) = raw.as_mut().filter(|bytes| !bytes.is_empty()) {
			let bytes = if raw_wanted {
				bytes.clone()
			} else {
				std::mem::take(bytes)
			};
			self.cast_output(id, bytes);
		}
		if let Some(raw) = output(raw.filter(|_| raw_wanted)) {
			self.tell_pane_at(id, &raw, |level| level >= floor && !blobbed(level));
		}
		if !shadow {
			self.live_output(id);
		}
		if !control.is_empty() {
			self.cc_heard(id, control);
		}
		for event in events {
			self.emit(&event);
		}
		let relist = hooks
			.iter()
			.any(|hook| matches!(hook, Hook::Cwd(_) | Hook::Title(_)));
		// An agent retitles itself as it moves to another project.
		let titled = hooks.iter().any(|hook| matches!(hook, Hook::Title(_)));
		for hook in hooks {
			self.hook(id, hook);
		}
		if titled {
			self.follow_dir(id);
		}
		if relist {
			self.sync_panes();
		}
		// A surface opened or closed since its program last heard of its
		// checkout (omp started again): the program hears it again.
		if !shadow
			&& let Some(&(told, _)) = self.windows.checkouts.get(&id)
			&& self
				.panes
				.get(&id)
				.is_some_and(|p| p.term.screen().surfaces().live().map(|s| s.key()) != told)
		{
			self.tell_checkout(id);
		}
		// A surface opened or closed on an unseen pane (e.g. omp started in a
		// hidden tab): tell a new live surface it is hidden too (`p.term`
		// already acknowledges its frames while hidden).
		if !shadow
			&& let Some(&told) = self.windows.unseen.get(&id)
			&& let Some(p) = self.panes.get_mut(&id)
		{
			let live = p
				.term
				.screen()
				.surfaces()
				.live()
				.map(|s| (s.key(), s.id().to_owned()));
			let key = live.as_ref().map(|(key, _)| *key);
			if key != told {
				self.windows.unseen.insert(id, key);
				if let Some((_, sf)) = live {
					let event = serde_json::json!({"ev": "visible", "sf": sf, "visible": false});
					p.term.respond(|s| s.surface_event(&event));
				}
			}
		}
		// A prompt printed right after the echo went off. It is the last
		// thing the program prints before it waits, so while more output is
		// on its way (whose batch asks again) the terminal isn't asked: a
		// stream costs no `tcgetattr` per batch.
		if !shadow && sleep_changed {
			self.update_sleep_state(id);
		}
		if self
			.panes
			.get(&id)
			.is_some_and(|p| !p.term.output_pending())
		{
			self.check_password(id);
		}
	}

	/// Deliver a pump's extracted assets before their output marker. A
	/// metered mirror takes all of them under one reservation, or none:
	/// pausing between pixels and reference would leave no replay cursor.
	fn tell_asset_output(
		&mut self,
		id: u64,
		floor: u32,
		blobs: Vec<RelayedBlob>,
		images: Vec<RelayedImage>,
		bytes: Bytes,
	) {
		let pane = self.panes.get_mut(&id).expect("output's pane");
		let seq = pane.seq;
		let mut viewers = self
			.clients
			.iter_mut()
			.filter(|(_, c)| {
				c.conn.ready
					&& c.conn.kind.is_window()
					&& c.key.sees(&pane.window)
					&& c.conn.version >= floor.max(wire::BLOB_LEVEL)
					&& c.hears(id)
					&& !c.pane_paused(id)
			})
			.peekable();
		// When nobody is listening, don't frame anything larger than the
		// replay log. Either way large pixel/blob allocations stay shared.
		let limit = if viewers.peek().is_some() {
			wire::MAX_FRAME + size_of::<u32>()
		} else {
			replay::REPLAY_CAP
		};
		let blob_count = blobs.len();
		let assets: Vec<_> = blobs
			.into_iter()
			.map(|RelayedBlob { id: blob, mime, bytes }| Reply::Blob {
				pane: id,
				id: blob,
				mime,
				bytes: Bytes::from_owner(bytes),
			})
			.chain(images.into_iter().map(
				|RelayedImage { serial, command, width, height, opaque, pixels }| Reply::Image {
					pane: id,
					serial,
					command: command.into(),
					width,
					height,
					opaque,
					pixels: Bytes::from_owner(Pixels(pixels)),
				},
			))
			.map(|reply| shared_frame(&reply, limit))
			.collect();
		let empty = bytes.is_empty();
		let output = Reply::Output { pane: id, bytes, seq, credit: 0 };
		let plain = shared_frame(&output, limit);
		// A live group may use one oversized delivery, not a frame-sized
		// bulk allowance per image. Larger groups recover via a checkpoint.
		let charge = plain
			.as_ref()
			.and_then(|frame| {
				assets.iter().try_fold(pane_charge(frame), |sum, asset| {
					sum.checked_add(pane_charge(asset.as_ref()?))
				})
			})
			.filter(|&charge| charge <= wire::MAX_FRAME as u64);
		let receipts = LiveReceipts::default();
		for (&from, client) in viewers {
			if !client.metered() {
				let imaged = client.conn.version >= wire::IMAGE_LEVEL;
				let n = if imaged { assets.len() } else { blob_count };
				let marker = (imaged && (!empty || client.pulls())).then_some(&plain);
				send_unmetered_assets(&client.conn.tx, &assets[..n], marker);
				continue;
			}
			if let Some((credit, plain)) = charge.zip(plain.as_ref())
				&& receipts.send(client, id, &output, assets.iter().flatten(), plain, credit)
			{
				client.view.flow_mut(id).prefix_sent = false;
				continue;
			}
			let flow = client.view.flow_mut(id);
			flow.paused_at = Some(if flow.prefix_sent { u64::MAX } else { seq - 1 });
			tracing::debug!(from, pane = id, "pane asset group paused for a slow mirror");
		}
		// Assets precede seq, so resuming from seq - 1 includes them, while
		// resuming from seq skips them. Only the uncredited form is replayed.
		for asset in assets {
			if let Some(frame) = asset {
				pane.sent.log(seq - 1, false, frame);
			} else {
				pane.sent.gap(seq - 1, false);
			}
		}
		if let Some(frame) = plain {
			pane.sent.log(seq, true, frame);
		} else {
			pane.sent.gap(seq, true);
		}
	}

	/// Follows tmux clients in front of the panes' shells
	/// ([`Daemon::follow_tmux`]), and where the programs of the panes
	/// running a command work ([`Daemon::follow_dir`]); the tmux sessions
	/// watched are queried again ([`Daemon::tmux_sweep`]). Where neither can
	/// be read ([`process::FOLLOWS`]: Windows) no pane is looked into: the
	/// process in front would cost a snapshot of the whole system per pane,
	/// on the loop that carries keys to the panes.
	fn follow_dirs(&mut self) {
		let ids: Vec<u64> = self
			.panes
			.iter()
			.filter(|_| process::FOLLOWS)
			.filter(|(_, p)| p.plugin.is_none() && p.shadow.is_none() && p.exited.is_none())
			.map(|(&id, _)| id)
			.collect();
		for id in ids {
			if !self.follow_tmux(id) {
				self.follow_dir(id);
			}
		}
		self.check_resumes();
		self.resume_awaiting();
		self.tmux_sweep();
	}

	/// Monitors OSC 7577 owning processes on every pane: records the timestamp
	/// when an owner first exits (or its pid is reused) and removes the record
	/// once [`state::RESUME_EXIT_GRACE_MS`] has elapsed so shutdown-race exits
	/// still resume while user exits clear automatically.
	fn check_resumes(&mut self) {
		let now = state::unix_now_ms();
		let mut pruned_any = false;
		let mut updated = Vec::new();
		for (&id, pane) in &mut self.panes {
			// A sleeping pane's records are its snapshot's to keep.
			if pane.shadow.is_some() || pane.resume.is_empty() || !pane.sleep.is_awake() {
				continue;
			}
			let mut changed = false;
			let mut exited_now = false;
			for record in &mut pane.resume {
				if record.exited_at_ms.is_none() && !process::same_alive(record.pid, record.started) {
					record.exited_at_ms = Some(now);
					pane.state_dirty = true;
					self.saves.dirty = true;
					exited_now = true;
				}
			}
			let before = pane.resume.len();
			pane.resume.retain(|record| {
				record
					.exited_at_ms
					.is_none_or(|at| now.saturating_sub(at) < state::RESUME_EXIT_GRACE_MS)
			});
			if pane.resume.len() != before {
				changed = true;
			}
			if changed {
				pane.state_dirty = true;
				pruned_any = true;
			}
			if changed || exited_now {
				updated.push(id);
			}
		}
		if pruned_any {
			self.saves.resume_dirty = true;
		}
		for id in updated {
			self.update_sleep_state(id);
		}
	}

	/// Follows a tmux client in front of pane `id`'s shell into the
	/// directory of the tmux pane it shows, asking its server on a thread of
	/// its own ([`Note::Tmux`], [`Daemon::tmux_answered`]); once it left,
	/// tells the shell's own directory again and stops watching for it
	/// ([`Daemon::tmux_unhost`]). True while one is in front.
	fn follow_tmux(&mut self, id: u64) -> bool {
		// A `tmux -CC` client's session shows as tabs, not over its pane.
		if self.is_gateway(id) {
			return true;
		}
		let Some(pane) = self.panes.get_mut(&id) else {
			return false;
		};
		let client = pane
			.term
			.foreground_pgid()
			.and_then(|g| u32::try_from(g).ok())
			.and_then(process::worker)
			.and_then(tmux::client);
		let Some(client) = client else {
			if pane.tmux.dir.take().is_some() {
				let dir = pane.dir().to_string_lossy().into_owned();
				tracing::debug!(id, dir = %dir, "tmux left the pane; back to its shell's directory");
				self.moved(id, dir, true);
			}
			self.tmux_unhost(id);
			return false;
		};
		if !pane.tmux.asking {
			pane.tmux.asking = true;
			let notes = Arc::clone(&self.notes);
			let asked = stencil_thread::Builder::new("tern-daemon-tmux", stencil_thread::Qos::User)
				.spawn(move || {
					let answer = tmux::ask(&client);
					notes.send(Note::Tmux { pane: id, client, answer });
				});
			if let Err(error) = asked {
				tracing::warn!(id, error = %error, "cannot ask tmux where its pane works");
				pane.tmux.asking = false;
			}
		}
		true
	}

	/// Pane `id`'s tmux server said where the tmux pane its client
	/// (`client`) shows works and which session it shows: the session is
	/// watched ([`Daemon::tmux_host`]), and when the directory moved,
	/// subscribers hear ([`Event::CwdChanged`], `followed`), as do the
	/// plugins' hooks and their pane list.
	fn tmux_answered(&mut self, id: u64, client: &tmux::Client, answer: Option<tmux::Answer>) {
		let Some(pane) = self.panes.get_mut(&id) else {
			return;
		};
		pane.tmux.asking = false;
		let Some(answer) = answer else {
			return;
		};
		if pane.exited.is_none() {
			self.tmux_host(id, client, answer.session);
		}
		let Some(dir) = answer.dir else {
			return;
		};
		let Some(pane) = self.panes.get_mut(&id) else {
			return;
		};
		if pane.tmux.dir.as_deref() == Some(Path::new(&dir)) {
			return;
		}
		pane.tmux.dir = Some(PathBuf::from(&dir));
		tracing::debug!(id, dir = %dir, "pane followed tmux into another directory");
		self.moved(id, dir, true);
	}

	/// Tells subscribers ([`Event::CwdChanged`]), the plugins' hooks and
	/// their pane list that pane `id` works in `dir` now; `followed` when
	/// windows take it over what its shell reported.
	fn moved(&mut self, id: u64, dir: String, followed: bool) {
		if let Some(pane) = self.panes.get_mut(&id) {
			pane.state_dirty = true;
		}
		self.saves.dirty = true;
		self.emit(&Event::CwdChanged { pane: id, cwd: dir.clone(), followed });
		self.hook(id, Hook::Cwd(dir));
		self.sync_panes();
	}

	/// Reads where pane `id`'s program works when the pane follows it
	/// ([`Pane::follows_dir`]: no shell reports its directory) and, when it
	/// moved, tells subscribers ([`Event::CwdChanged`]), the plugins' hooks
	/// and their pane list. The first read only counts as a move when it
	/// is not where the pane started.
	fn follow_dir(&mut self, id: u64) {
		let Some(pane) = self.panes.get_mut(&id).filter(|p| p.follows_dir()) else {
			return;
		};
		// The job in front (the program itself, unless it handed the
		// terminal to another), or the command a shell leading it waits on.
		let pid = pane
			.term
			.foreground_pgid()
			.and_then(|g| u32::try_from(g).ok())
			.or_else(|| pane.term.child_pid());
		let Some(dir) = pid.and_then(process::worker).and_then(process::cwd) else {
			return;
		};
		if pane.moved_to.as_deref() == Some(Path::new(&dir)) {
			return;
		}
		let first = pane.moved_to.replace(PathBuf::from(&dir)).is_none();
		let started_here = || {
			pane.cwd == Path::new(&dir)
				|| std::fs::canonicalize(&pane.cwd).is_ok_and(|start| start == Path::new(&dir))
		};
		if first && started_here() {
			return;
		}
		tracing::debug!(id, dir = %dir, "pane program changed directory");
		self.moved(id, dir, false);
	}

	/// Notices programs that exited and tells every window.
	fn reap(&mut self) {
		let mut exits = Vec::new();
		let mut mirrors = Vec::new();
		for (&id, pane) in &mut self.panes {
			if pane.shadow.is_some() {
				if let Some(status) = pane.term.exit_status() {
					mirrors.push((id, status));
				}
				continue;
			}
			// A pane going to sleep ends its program on purpose
			// ([`Daemon::poll_hibernating`]); a sleeping one has none.
			if !pane.sleep.is_awake() {
				continue;
			}
			if pane.exited.is_none()
				&& let Some(status) = pane.term.exit_status()
			{
				tracing::debug!(
					id,
					program = %pane.program,
					pid = pane.term.child_pid(),
					status,
					"pane process exited"
				);
				pane.exited = Some(status);
				pane.state_dirty = true;
				pane.open = false;
				pane.attention.ended();
				exits.push((id, status));
			}
		}
		for (pane, status) in mirrors {
			self.tmux_shadow_ended(pane, status);
		}
		if exits.is_empty() {
			return;
		}
		// A `tmux -CC` client that ended left control mode with it.
		for &(pane, _) in &exits {
			self.cc_end(pane);
		}
		self.check_resumes();
		self.saves.dirty = true;
		for (pane, status) in exits {
			self.prompts.close(pane);
			// A recording ends with its program, what that wrote last in it.
			if self.casts.records(pane) {
				self.output(pane);
				self.cast_ended(pane);
			}
			self.tell_pane(pane, &Reply::Exited { pane, status });
			self.emit(&Event::PaneExited { pane, status });
			self.hook(pane, Hook::Exited(status));
			self.update_sleep_state(pane);
		}
		self.sync_panes();
	}

	/// Applies one note from another thread.
	fn note(&mut self, note: Note) {
		match note {
			Note::Joined(id, tx, pid) => {
				self
					.clients
					.insert(id, Client::new(tx, pid, self.local.clone()));
			},
			Note::Gone(id) => {
				if let Some(hub) = &self.hubs.files {
					hub.leave(id);
				}
				if let Some(views) = &self.hubs.views {
					views.leave(id);
				}
				if let Some(hub) = &self.hubs.canvases {
					hub.leave(id);
				}
				let mut window_left = false;
				let mut legacy_left = false;
				if let Some(mut client) = self.clients.remove(&id) {
					window_left = client.conn.ready && client.conn.kind.is_window();
					legacy_left = window_left && client.conn.version < wire::HIBERNATE_LEVEL;
					#[cfg(hosts)]
					if let Some(rt) = &self.hubs.plugins {
						rt.ui_disconnect(id);
					}
					#[cfg(hosts)]
					self.refresh_board_targets();
					#[cfg(hosts)]
					self.hubs.viewers.write().remove(&id);
					tracing::info!(id, kind = ?client.conn.kind, "daemon client detached");
					// The last window of its key, one of this machine's,
					// leaving without closing for good leaves its sessions
					// for a launch beside another window to take.
					if client.conn.ready
						&& client.conn.kind == ClientKind::Window
						&& !client.key.closed
						&& !client.key.every
						&& window_key(&client.key.window)
						&& !self.shows(&client.key.window)
					{
						self.windows.dropped.insert(client.key.window.clone());
					}
					if !client.key.every {
						self.retire_revision(&client.key.window);
					}
					// One that left without a hello came all the same.
					self.life.joined |= !client.conn.ready;
					// A script that used none of the ids its welcome gave it
					// (`tern ls`) hands the block back while it is the last
					// one out, so scripts polling the daemon don't push the
					// next window's ids up, past what a double holds exactly.
					if client.conn.ready && !client.conn.kind.is_window() && !client.key.spent {
						self.windows.give_back(client.key.next_id);
					}
					// Its engines, errands, posts and listings on this
					// machine end.
					client.sessions.end();
					// Its recordings go on, followed by others or none.
					self.recordings.leave(id);
					// Its hosted Carly parks, or ends with a window closed
					// for good.
					#[cfg(hosts)]
					self.carly_release(|holder| holder.0 == id, !client.key.closed);
					// Its kernels park, or end with a window closed for good.
					#[cfg(hosts)]
					self.notebooks_gone(id, client.key.closed);
					// Its databases park, or close with a window closed for
					// good.
					self.sqlites_gone(id, client.key.closed);
					if client.conn.ready && client.conn.kind != ClientKind::Tray {
						self.emit(&Event::ClientLeft(client.info(id)));
					}
				}
				let mut unblocked = Vec::new();
				self.waits.retain(|w| {
					if w.client == id {
						unblocked.push(w.pane);
						false
					} else {
						true
					}
				});
				if self.windows.focused == Some(id) {
					self.windows.focused = None;
				}
				self.live_left(id);
				self.sizes_left(id);
				if window_left {
					self.refresh_terminal_themes();
					self.tell_viewers();
				}
				for (to, reply) in self.hubs.relay.left(id) {
					self.send(to, &reply);
				}
				// A window too old for the agents tray or the job lines may have
				// been the last.
				self.apply_screen_env();
				// What it showed may be shown nowhere now.
				self.tell_sight();
				if legacy_left {
					self.refresh_sleep_states();
				} else {
					for pane in unblocked {
						self.update_sleep_state(pane);
					}
				}
			},
			Note::Request(id, request) => self.request(id, request),
			Note::SurfaceSearch { from, id, pane, snapshot, hits } => {
				self.send(from, &Reply::SurfaceSearch { id, pane, snapshot, hits });
			},
			Note::Fork { client, id, op } => self.fork(client, id, op),
			Note::Stencil { client, id } => self.stencil(client, id),
			#[cfg(hosts)]
			Note::Push(outcome) => self.push_outcome(&outcome),
			#[cfg(hosts)]
			Note::Answers(polled) => self.push_answers(&polled),
			Note::JsonHello(id) => {
				if let Some(client) = self.clients.get_mut(&id) {
					client.conn.json = true;
				}
				self.hubs.relay.session(id);
				let hello = Request::Hello {
					version:  wire::VERSION,
					identity: None,
					kind:     ClientKind::Cli,
					window:   String::new(),
					fresh:    false,
					every:    false,
				};
				self.request(id, hello);
			},
			Note::Fs { client, id } => self.fs_events(client, id),
			Note::Git { client, id } => self.git_events(client, id),
			#[cfg(hosts)]
			Note::GitAvatars { client } => self.git_avatars(client),
			Note::Screen { client, id } => self.screen_events(client, id),
			Note::Procs { client, id } => self.procs_events(client, id),
			Note::Profile(key) => {
				let sends = self.recordings.events(key);
				self.send_profiles(sends);
			},
			Note::CastFull { pane, id, ms } => self.cast_full(pane, id, ms),
			#[cfg(hosts)]
			Note::Keepalive(reply) => {
				let output = self
					.panes
					.values()
					.filter(|pane| matches!(pane.handles.handle, Some(Handle::Omp(_))))
					.map(|pane| pane.wrote_at);
				let decision = super::keepalive::decide(Instant::now(), output, None);
				let _ = reply.send(decision);
			},
			Note::Pane(id) => self.pane_wrote(id),
			Note::Bundled { conn, view, packet } => {
				self.send(conn, &Reply::BundledFrame { view, packet });
			},
			Note::Cap { conn, ticket, result } => {
				let (ok, value) = match result {
					Ok(value) => (true, value),
					Err(error) => (false, error),
				};
				self.send(conn, &Reply::CapAnswer { ticket, ok, value });
			},
			Note::Plugins => self.plugins_ready(),
			Note::Tmux { pane, client, answer } => self.tmux_answered(pane, &client, answer),
			Note::TmuxControl { helper, events } => self.tmux_control(helper, events),
			Note::TmuxCc { gateway, pane, ask } => self.cc_asked(gateway, pane, ask),
			Note::Prompt => self.prompt_values(),
			#[cfg(any(target_os = "macos", target_os = "linux", windows))]
			Note::TrayIcon(on) => self.tray.want(on),
			#[cfg(hosts)]
			Note::Carly(key) => self.carly_events(&key),
			#[cfg(hosts)]
			Note::Notebook { kernel } => self.notebook_events(kernel),
			Note::Sqlite { feed } => self.sqlite_events(feed),
		}
	}

	/// Applies client `from`'s request.
	fn request(&mut self, from: u64, request: Request) {
		let _span = tracing::trace_span!(
			"daemon_request",
			id = from,
			kind = request_kind(&request),
			bytes = match &request {
				Request::Input { bytes, .. } => bytes.len(),
				Request::Layout(json)
				| Request::SwapLayout { json, .. }
				| Request::Browser { json, .. }
				| Request::BrowserAnswer { json, .. }
				| Request::BlockEvent { event: json, .. }
				| Request::Open { request: json, .. }
				| Request::OpenAnswer { reply: json, .. }
				| Request::Control { line: json, .. }
				| Request::ControlAnswer { reply: json, .. } => json.len(),
				Request::Paste { text, flavors, .. } => {
					text.len() + flavors.iter().map(|(_, data)| data.len()).sum::<usize>()
				},
				_ => 0,
			}
		)
		.entered();
		// Nothing but a hello (or `tern whoami`'s question) before the
		// hello: a connection that skips it is dropped.
		let greeted = self.clients.get(&from).is_some_and(|c| c.conn.ready);
		if !greeted && !matches!(request, Request::Hello { .. } | Request::Whoami { .. }) {
			tracing::warn!(id = from, "daemon request before hello");
			self.note(Note::Gone(from));
			return;
		}
		// What the user types into a pane answers the notice it waited
		// with.
		let typed = match &request {
			Request::Input { pane, .. } | Request::Key { pane, .. } | Request::Paste { pane, .. } => {
				Some(*pane)
			},
			_ => None,
		};
		if let Some(p) = typed.and_then(|pane| self.panes.get_mut(&pane)) {
			p.attention.answered();
		}
		if let Some(p) = attention::acted_in(&request).and_then(|pane| self.panes.get_mut(&pane)) {
			p.attention.acted(Instant::now());
		}
		// Its user, not its view (TSP events, reports), is the pane's last
		// typist, whose viewer hosts the program's live audio by default.
		match &request {
			Request::Input { pane, bytes } if live::typed(bytes) => self.live_typed(from, *pane),
			Request::Key { pane, .. } | Request::Paste { pane, .. } => self.live_typed(from, *pane),
			_ => {},
		}
		// A phone that speaks may have handed the gateway the token its
		// live surface's state waits for.
		#[cfg(hosts)]
		self.push_heard(from, Instant::now());
		match request {
			Request::Hello { version, identity, kind, window, fresh, every } => {
				// Only a window shows every window, its own key where what it
				// starts begins (a window's: its panes show there).
				let every = every && kind.is_window();
				let window = match every {
					true if window_key(&window) => window,
					true => String::new(),
					false => self.claim(window, fresh, identity.is_some(), kind),
				};
				let asked = KeyState { window, every, ..KeyState::default() };
				self.hello(from, version, identity, kind, asked, fresh);
				#[cfg(hosts)]
				self.refresh_board_targets();
				// A window too old for the agents tray or the job lines takes them
				// away.
				self.apply_screen_env();
				// One too old to say what it shows shows every pane.
				if kind.is_window() {
					self.tell_sight();
					self.tell_viewers();
				}
			},
			Request::Spawn(spawn) => {
				self.spend(from);
				self.spawn(from, &spawn, false, 0);
			},
			Request::RestartPane { id, spawn } => {
				self.spend(from);
				self.spawn(from, &spawn, true, id);
			},
			Request::Input { pane, .. }
			| Request::Key { pane, .. }
			| Request::Mouse { pane, .. }
			| Request::Paste { pane, .. } => self.pane_input(from, pane, request),
			Request::Resize { pane, cols, rows, width, height } => {
				let size = (cols, rows, width, height);
				let Some(client) = self.clients.get_mut(&from) else {
					return;
				};
				// Kept for when its sizes come to apply.
				client.view.ask(pane, size);
				// Whose sizes apply goes by the pane's key: a window showing
				// every window sizes the panes of many.
				let window = match self.panes.get(&pane) {
					Some(p) if client.key.every => p.window.clone(),
					_ => client.key.window.clone(),
				};
				let script = !client.conn.kind.is_window();
				// The first window to size its key's panes holds the sizes
				// until another takes them (focus, typing, it leaving), so
				// two windows' sizes never mix.
				let holder = match self.windows.sizing.get(&window).copied() {
					Some(holder) => holder,
					None if !script => {
						self.windows.sizing.insert(window.clone(), from);
						self.tell_checkouts(&window);
						from
					},
					None => from,
				};
				if holder == from {
					self.resize_pane(pane, size);
				}
			},
			Request::Clear { pane } => {
				if let Some(p) = self.panes.get_mut(&pane).filter(|p| p.sleep.is_awake()) {
					p.term.clear();
					p.state_dirty = true;
					self.saves.dirty = true;
					self.output(pane);
				}
			},
			// A mirror ends with its tmux pane.
			Request::Kill { pane } if self.is_shadow(pane) => {},
			Request::Kill { pane } => {
				self.cc_closed(pane);
				if let Some(closed) = self.drop_pane(pane) {
					self.keep_closed(pane, &closed);
					self.saves.dirty = true;
					self.emit(&Event::PaneClosed { pane, by: from });
					self.sync_panes();
				}
			},
			Request::Layout(json) => {
				self.spend(from);
				if self.clients.get(&from).is_some_and(|c| c.key.every) {
					self.relay_every(from, &json);
				} else {
					let window = self.window_of(from);
					self.relay_layout(from, window, json);
				}
			},
			Request::SwapLayout { id, base, json } => {
				self.spend(from);
				self.swap_layout(from, id, base, json);
			},
			// A phone or another computer showing this machine's panes
			// leaves them looking as this machine's own windows say.
			Request::Scrollback { .. }
			| Request::Lenses { .. }
			| Request::NativePrompt(_)
			| Request::Surfaces { .. }
			| Request::PromptConfig(_)
			| Request::PromptPreview(_)
				if !self.sets_looks(from) =>
			{
				tracing::debug!(client = from, "network window's look ignored");
			},
			Request::Theme(theme) => {
				let owns_defaults = self.sets_looks(from);
				if let Some(client) = self.clients.get_mut(&from)
					&& client.conn.kind.is_window()
					&& !client.key.closed
				{
					if owns_defaults && self.defaults.looks.theme != *theme {
						self.defaults.looks.theme = *theme;
						self.saves.dirty = true;
					}
					// A window whose own colors changed dropped its screens' program
					// overrides (`Session::set_colors`); one attaching did not.
					let recolored = client.theme.as_ref().is_some_and(|old| *old != theme);
					client.theme = Some(theme);
					if recolored {
						self.apply_terminal_themes(stencil_term::Screen::set_theme);
					} else {
						self.refresh_terminal_themes();
					}
				}
			},
			Request::Scrollback { lines } => {
				self.defaults.looks.scrollback = usize::try_from(lines).unwrap_or(usize::MAX);
				for pane in self.panes.values_mut() {
					pane
						.term
						.screen_mut()
						.set_scrollback_lines(self.defaults.looks.scrollback);
				}
			},
			Request::Lenses { off } => {
				self.defaults.lenses.set_off(&off);
			},
			Request::NativePrompt(on) => self.defaults.looks.native_prompt = on,
			Request::HostSettings { patch } => {
				self.host_settings(from, patch.as_deref());
				if patch.is_some() {
					self.reload_hibernate();
				}
			},
			Request::SharedHosts => self.shared_hosts(from),
			Request::WidgetAction { plugin, widget, row, act, value } => {
				let action = tern_plugins::widget::WidgetAction { widget, row, act, value };
				self.widget_action(from, &plugin, action);
			},
			Request::PluginMessage { ticket, plugin, data } => {
				self.plugin_message(from, ticket, &plugin, data);
			},
			Request::Surfaces {
				enabled,
				dark,
				reduce_motion,
				lenses,
				complete,
				hour12,
				fold_lines,
				no_tray,
				keep_commands,
			} => {
				let surfaces = SurfaceEnv {
					enabled,
					dark,
					reduce_motion,
					hour12,
					lenses,
					complete,
					fold_lines,
					no_tray,
					keep_commands,
				};
				self.saves.dirty |= !self.defaults.told || surfaces != self.defaults.looks.surfaces;
				self.defaults.looks.surfaces = surfaces;
				self.defaults.told = true;
				self.apply_screen_env();
			},
			Request::CloseWindow => self.close_window(from),
			Request::FollowViewers => {
				if let Some(client) = self.clients.get_mut(&from) {
					client.key.viewers.get_or_insert_default();
				}
				self.tell_viewers();
			},
			Request::Viewed => {
				if let Some(client) = self.clients.get_mut(&from) {
					client.key.viewed = true;
				}
				self.tell_viewers();
			},
			Request::Focus => {
				let changed = self.windows.focused.replace(from) != Some(from);
				let Some(client) = self.clients.get(&from) else {
					return;
				};
				let window = client.conn.kind.is_window();
				// One showing every window may not hold every key it sized.
				if client.key.every || self.windows.sizing.get(&client.key.window) != Some(&from) {
					self.take_sizes(from);
				}
				if changed && window {
					self.refresh_terminal_themes();
				}
			},
			Request::Stop => {
				self.life.stopping |= self
					.clients
					.get(&from)
					.is_some_and(|c| matches!(c.conn.kind, ClientKind::Window | ClientKind::Tray));
			},
			// The build it became would serve again what its user stopped.
			Request::Upgrade { id, .. } if self.stopping_for_user() => {
				let error = String::from("the session daemon is stopping");
				self.send(from, &Reply::Error { id, error });
			},
			Request::Upgrade { id, exe, handover } => {
				if self
					.clients
					.get(&from)
					.is_some_and(|c| matches!(c.conn.kind, ClientKind::Window | ClientKind::Tray))
				{
					self.life.upgrade = Some(Upgrading { from, id, exe, handover });
				} else {
					let error =
						String::from("only a window or the tray on this machine may upgrade the daemon");
					self.send(from, &Reply::Error { id, error });
				}
			},
			Request::PluginReload { id, plugin } => self.reload_plugins(from, id, &plugin),
			Request::PluginLocale(locale) => self.set_plugin_locale(from, locale),
			Request::PluginUiInput { pane, input } => self.ui_input(from, pane, input),
			Request::PluginUiSync { pane, headless } => self.ui_sync(from, pane, headless),
			Request::BundledView { view, packet } => self.bundled_view(from, view, &packet),
			Request::CapCall { ticket, plugin, entry, pane, query } => {
				self.cap_call(from, ticket, &plugin, &entry, pane, &query);
			},
			Request::ViewerSettings(settings) => self.viewer_settings(from, &settings),
			Request::BlockEvent { pane, block, event } => {
				self.block_event(from, pane, block, event);
			},
			Request::Open { id, request } => {
				let window = self.open_key(from, &request);
				let to = open_window(&self.clients, &window, self.windows.focused);
				let (to, reply) = self.hubs.relay.open(from, id, request, to);
				self.send(to, &reply);
			},
			Request::OpenAnswer { call, reply } => {
				if let Some((to, reply)) = self.hubs.relay.open_answer(from, call, reply) {
					self.send(to, &reply);
				}
			},
			Request::Blobs { pane, ids } => self.send_blobs(from, pane, ids),
			// The network service orders its streams by it; here it says
			// which panes somebody looks at.
			Request::Shown { panes } => {
				let mut wake = Vec::new();
				let mut every = false;
				if let Some(client) = self.clients.get_mut(&from) {
					every = client.key.every;
					client.view.shown = panes;
					client.view.said = true;
					for &pane in &client.view.shown {
						if let Some(p) = self.panes.get_mut(&pane)
							&& client.key.sees(&p.window)
							&& let Sleep::Hibernated(h) = &mut p.sleep
							&& h.wake_on_show
						{
							h.wake_on_show = false;
							wake.push(pane);
						}
					}
				}
				self.refresh_terminal_themes();
				self.tell_sight();
				if every {
					self.tell_viewers();
				}
				self.live_shown();
				for pane in wake {
					let _ = self.wake(pane);
				}
			},
			Request::LiveAudio => self.live_offered(from),
			Request::LiveReply { pane, call, op, sdp, error } => {
				self.live_answered(from, pane, &call, op, sdp, error);
			},
			Request::LiveEvent { pane, call, event } => self.live_heard(from, pane, &call, event),
			Request::Checkout { pane, shown } => {
				if !self.panes.contains_key(&pane) {
					return;
				}
				if let Some(client) = self.clients.get_mut(&from) {
					client.view.say_checkout(pane, shown);
				}
				self.tell_checkout(pane);
			},
			Request::Attention { on } => self.follow_attention(from, on, Instant::now()),
			#[cfg(hosts)]
			Request::PushGrant { id, grant } => self.push_grant(from, id, grant),
			#[cfg(hosts)]
			Request::PushRevoke { grant } => self.push_revoke(from, &grant),
			#[cfg(hosts)]
			Request::Presence { active } => self.presence(from, active),
			// A phone's daemon serves no phones: it keeps no grant and
			// pushes to nobody.
			#[cfg(not(hosts))]
			Request::PushGrant { id, .. } => {
				let error = Some(String::from("this host is a phone: it sends no notifications"));
				self.send(from, &Reply::PushGrant { id, error });
			},
			#[cfg(not(hosts))]
			Request::PushRevoke { .. } | Request::Presence { .. } => {},
			Request::Sync { pane, epoch, have } => self.sync(from, pane, epoch, have),
			Request::PaneCredit { pane, bytes } => self.pane_credit(from, pane, bytes),
			Request::Record { pane, action } => self.record(from, pane, action),
			Request::HistoryPage { pane, before, max, generation, request } => {
				self.history_page(from, pane, before, max, generation, request);
			},
			Request::Opens => {
				if let Some(client) = self.clients.get_mut(&from)
					&& client.conn.kind.is_window()
				{
					client.offers.opens = true;
				}
			},
			Request::ListDir { id, path, depth, dirs_only } => {
				self.list(from, id, &path, depth, dirs_only);
			},
			Request::CancelList { id } => {
				if let Some(client) = self.clients.get_mut(&from) {
					client.sessions.cancel_listing(id);
				}
			},
			Request::Whoami { pane } => {
				let Some(client) = self.clients.get(&from) else {
					return;
				};
				let reply = match self.panes.get(&pane) {
					Some(p) => Reply::Identity(p.identity.clone()),
					None => Reply::Failed {
						pane,
						error: String::from(NO_PANE),
						terminal: false,
						restart_id: 0,
					},
				};
				queue(&client.conn.tx, &reply);
			},
			Request::SetKeepOpen { pane, on } => {
				let Some(p) = self.panes.get_mut(&pane) else {
					return;
				};
				p.keep_open = on;
				if let Sleep::Hibernating(h) = &mut p.sleep {
					h.cold.meta.keep_open = on;
				} else if let Some(h) = p.frozen_mut() {
					h.meta.keep_open = on;
				}
				p.state_dirty = true;
				self.saves.dirty = true;
				self.tell_pane(pane, &Reply::KeepOpen { pane, on });
			},
			Request::Inspect { id } => self.inspect(from, id),
			Request::Process { id, pane } => {
				let reply = match self.panes.get(&pane) {
					Some(p) => Reply::Process { id, process: process_info(pane, p) },
					None => Reply::Error { id, error: String::from(NO_PANE) },
				};
				self.send(from, &reply);
			},
			Request::Put { id, path, offset, bytes, done, mode } => {
				self.put(from, id, &path, put::Chunk { offset, bytes, done, mode });
			},
			Request::Capture { id, pane, format, scrollback, surfaces } => {
				let what = stencil_term::Capture { scrollback, surfaces };
				let reply = match self.panes.get(&pane) {
					// A sleeping pane is read from its snapshot, asleep still.
					Some(p) if p.frozen().is_some() => {
						match self.cold_screen(pane, scrollback, surfaces) {
							Ok(screen) => Reply::Capture { id, text: screen.capture(format, what) },
							Err(error) => Reply::Error { id, error: error.to_string() },
						}
					},
					Some(p) => Reply::Capture { id, text: p.term.screen().capture(format, what) },
					None => Reply::Error { id, error: String::from(NO_PANE) },
				};
				self.send(from, &reply);
			},
			Request::PaneSave { id, pane } => {
				let reply = match self.panes.get(&pane) {
					Some(p) if p.frozen().is_some() => match self.cold_screen(pane, true, true) {
						Ok(screen) => Reply::PaneSaved {
							id,
							cols: screen.cols(),
							rows: screen.rows(),
							exited: None,
							keep_open: p.keep_open,
							screen: Bytes::from(screen.save()),
							history: Bytes::from(screen.save_history()),
						},
						Err(error) => Reply::Error { id, error: error.to_string() },
					},
					Some(p) => {
						let screen = p.term.screen();
						Reply::PaneSaved {
							id,
							cols: screen.cols(),
							rows: screen.rows(),
							exited: p.exited,
							keep_open: p.keep_open,
							screen: Bytes::from(screen.save()),
							history: Bytes::from(screen.save_history()),
						}
					},
					None => Reply::Error { id, error: String::from(NO_PANE) },
				};
				self.send(from, &reply);
			},
			Request::Subscribe { events } => {
				if let Some(client) = self.clients.get_mut(&from) {
					client.events = events;
				}
				// How the panes stand goes first, so no change falls between
				// asking for it and subscribing.
				if events.contains(Events::STATUS_CHANGED) {
					for (&pane, p) in &self.panes {
						if p.exited.is_none() && p.shadow.is_none() {
							let state = p.attention.status();
							self.send(from, &Reply::Event(Event::StatusChanged { pane, state }));
						}
					}
				}
			},
			Request::Wait { id, pane, until } => {
				if self.panes.contains_key(&pane) {
					self
						.waits
						.push(Waiter { client: from, id, pane, until, since: Instant::now() });
					self.update_sleep_state(pane);
				} else {
					self.send(from, &Reply::Error { id, error: String::from(NO_PANE) });
				}
			},
			Request::Fs { id, request } => self.fs_request(from, id, request),
			Request::Git { id, json } => self.git_request(from, id, &json),
			Request::Procs { id, json } => self.procs_request(from, id, &json),
			Request::Profile { id, json } => self.profile_request(from, id, &json),
			Request::Omp { id, json } => self.omp_request(from, id, &json),
			Request::Notebook { id, json } => self.notebook_request(from, id, &json),
			Request::Sqlite { id, json } => self.sqlite_request(from, id, &json),
			Request::PromptConfig(config) => self.set_prompt_config(config),
			Request::PromptPreview(preview) => self.set_prompt_preview(preview),
			Request::Screen { id, request } => self.screen_request(from, id, request),
			Request::File(request) => self.file(from, request),
			Request::Canvas(request) => self.canvas(from, request),
			// Scripts drive browsers; windows and remote clients do not.
			Request::Browser { id, json } => {
				if self
					.clients
					.get(&from)
					.is_some_and(|c| c.conn.kind == ClientKind::Cli)
				{
					let window = self.window_of(from);
					let Self {
						hubs: Hubs { relay, .. },
						clients,
						windows: Windows { focused, .. },
						panes,
						..
					} = self;
					let (to, reply) = relay.ask(from, id, json, |pinned, owner| {
						// The pane an op's `owner` names (an `open`'s)
						// picks the session it shows in; else the
						// script's own key does.
						let owner = owner.and_then(|o| Some((o, panes.get(&o)?.window.as_str())));
						browser_window(clients, &window, *focused, pinned, owner)
					});
					self.send(to, &reply);
				}
			},
			Request::Browsers => {
				if let Some(client) = self.clients.get_mut(&from)
					&& (client.conn.kind == ClientKind::Window
						|| (client.conn.kind == ClientKind::Remote
							&& client.conn.version >= wire::REMOTE_BROWSERS_LEVEL))
				{
					client.offers.browsers = true;
				}
			},
			Request::BrowserAnswer { call, json } => {
				if let Some((to, reply)) = self.hubs.relay.answer(from, call, json) {
					self.send(to, &reply);
				}
			},
			// CLIs in panes drive windows' controls; nothing else does.
			Request::Control { id, line } => {
				if self
					.clients
					.get(&from)
					.is_some_and(|c| c.conn.kind == ClientKind::Cli)
				{
					let window = self.window_of(from);
					let to = control_window(&self.clients, &window, self.windows.focused);
					let (to, reply) = self.hubs.relay.control(from, id, line, to);
					self.send(to, &reply);
				}
			},
			Request::ControlAnswer { call, reply } => {
				if let Some((to, reply)) = self.hubs.relay.control_answer(from, call, reply) {
					self.send(to, &reply);
				}
			},
			Request::Controls => {
				if let Some(client) = self.clients.get_mut(&from)
					&& client.conn.kind == ClientKind::Window
				{
					client.offers.controls = true;
				}
			},
			Request::Restart { id } => self.restart(from, id),
			Request::Shutdown { id, confirmed } => self.shutdown(from, id, confirmed),
			Request::Show { id, what } => self.show(from, id, what),
			Request::Relaunches => {
				if let Some(client) = self.clients.get_mut(&from)
					&& client.conn.kind == ClientKind::Window
				{
					client.offers.relaunches = true;
				}
			},
			Request::TmuxWindow { pane, window } => self.tmux_select_window(pane, window),
			Request::TmuxPane { pane } => self.tmux_select_pane(pane),
			Request::Hibernate { id, pane }
			| Request::Wake { id, pane }
			| Request::SetKeepAwake { id, pane, .. } => {
				let result = if self
					.panes
					.get(&pane)
					.is_some_and(|p| self.sees(from, &p.window))
				{
					match request {
						Request::Hibernate { .. } => self.begin_hibernate(pane),
						Request::Wake { .. } => self.wake(pane),
						Request::SetKeepAwake { on, .. } => {
							self.set_keep_awake(pane, on);
							Ok(())
						},
						_ => unreachable!("sleep command"),
					}
				} else {
					Err("no such pane".into())
				};
				self.send(from, &Reply::SleepAnswer { id, pane, error: result.err(), input: false });
			},
			Request::SurfaceChunk { pane, snapshot, chunk } => {
				self.surface_chunk(from, pane, snapshot, chunk);
			},
			Request::SurfaceSearch { id, pane, snapshot, query, case_sensitive, loaded } => {
				self.surface_search(from, id, pane, snapshot, query, case_sensitive, loaded);
			},
		}
	}

	/// Delivers previously accepted input, including after its sender left.
	fn deliver_input(&mut self, from: u64, request: Request) {
		match request {
			Request::Input { pane, bytes } => self.input(from, pane, &bytes),
			Request::Key { pane, .. } | Request::Mouse { pane, .. } | Request::Paste { pane, .. }
				if self.is_gateway(pane) => {},
			Request::Key { pane, key, mods } => {
				if let (Some(p), Some(key)) = (self.panes.get_mut(&pane), wire::key_named(&key)) {
					p.last_input_at = Instant::now();
					let _ = p.term.press(key, mods);
				}
			},
			Request::Mouse { pane, action, button, col, row, mods } => {
				if let Some(p) = self.panes.get_mut(&pane) {
					p.last_input_at = Instant::now();
					let cell = p.term.screen().cell_size();
					let _ = p.term.mouse(&MouseEvent {
						action,
						button,
						mods,
						col,
						row,
						x: u32::from(col) * cell.width,
						y: u32::from(row) * cell.height,
					});
				}
			},
			Request::Paste { pane, text, flavors } => self.paste(pane, &text, flavors),
			_ => unreachable!("only pane input is delivered"),
		}
	}

	/// Reports the current state. A script uses Inspect as an input fence;
	/// windows' periodic host inspections must never wait on another pane.
	fn inspect(&mut self, from: u64, id: u64) {
		let Some(client) = self.clients.get(&from) else {
			return;
		};
		if client.conn.kind == ClientKind::Cli
			&& let Some(input) = self.panes.values_mut().find_map(|p| p.sleep.held_by(from))
		{
			input.defer_inspect(from, id);
			return;
		}
		let key = &client.key;
		let (layout, revision) = if key.every {
			(self.every_layout(Some(&client.conn.identity.actor())), self.windows.every)
		} else {
			(self.windows.layouts.get(&key.window).cloned(), self.revision_of(&key.window))
		};
		let inspect = Inspect {
			layout,
			panes: self
				.panes
				.iter()
				.filter(|(_, p)| key.sees(&p.window) && p.shadow.is_none())
				.map(|(&pane, p)| p.info(pane, self.can_sleep(pane)))
				.collect(),
			clients: self
				.clients
				.iter()
				.filter(|(_, c)| c.conn.ready && c.conn.kind != ClientKind::Tray)
				.map(|(&conn, c)| c.info(conn))
				.collect(),
			revision,
		};
		self.send(from, &Reply::Inspect { id, inspect });
	}

	/// Whether client `from` sees window key `window`'s panes.
	fn sees(&self, from: u64, window: &str) -> bool {
		self.clients.get(&from).is_some_and(|c| c.key.sees(window))
	}

	/// Hands client `from`'s file request to the hub, whose workers answer
	/// on the client's writer; without a hub, questions fail at once.
	fn file(&self, from: u64, request: files::wire::Request) {
		if let Some(hub) = &self.hubs.files {
			hub.request(from, request);
			return;
		}
		let (files::wire::Request::Open { id, .. }
		| files::wire::Request::Resume { id, .. }
		| files::wire::Request::Bytes { id, .. }
		| files::wire::Request::Thumbnail { id, .. }
		| files::wire::Request::Stat { id, .. }
		| files::wire::Request::Search { id, .. }
		| files::wire::Request::Replace { id, .. }
		| files::wire::Request::Format { id, .. }
		| files::wire::Request::WorkspaceSymbols { id, .. }) = request
		else {
			return;
		};
		let error = files::wire::Error::Io(String::from("the file hub is not running"));
		self.send(from, &Reply::File(files::wire::Reply::Failed { id, error }));
	}

	/// Hands client `from`'s canvas request to the canvas hub; without
	/// one, opens fail at once.
	fn canvas(&self, from: u64, request: canvas::wire::Request) {
		if let Some(hub) = &self.hubs.canvases {
			hub.request(from, request);
			return;
		}
		if let canvas::wire::Request::Open { id, canvas: name, .. } = request {
			let error = canvas::wire::Error::Io(String::from("the canvas hub is not running"));
			let reply = canvas::wire::Reply::Failed { id, canvas: name, error };
			self.send(from, &Reply::Canvas(reply));
		}
	}

	/// Answers client `from`'s [`Request::Blobs`]: sends it alone each of
	/// blobs `ids` that pane `pane` has ([`requested_blob`]) as a
	/// [`Reply::Blob`]. A metered window gets them as the pane's credit
	/// allows ([`Self::send_wanted_blobs`]).
	fn send_blobs(&mut self, from: u64, pane: u64, ids: Vec<String>) {
		let Some(client) = self.clients.get_mut(&from) else {
			return;
		};
		if client.metered() {
			client.view.want_blobs(pane, ids);
			self.send_wanted_blobs(from);
			return;
		}
		let asked = ids.len();
		let mut found = 0;
		for id in ids {
			if let Some(reply) = requested_blob(&self.panes, pane, &id) {
				found += 1;
				client.send(&reply);
			}
		}
		tracing::debug!(pane, asked, found, "sent a window blobs it lacked");
	}

	/// Sends `reply` to client `to`.
	fn send(&self, to: u64, reply: &Reply) {
		if let Some(client) = self.clients.get(&to) {
			client.send(reply);
		}
	}

	/// Tells every client subscribed to its kind about `event`.
	fn emit(&self, event: &Event) {
		let kind = event.kind();
		let mut frame: Option<Option<Bytes>> = None;
		for client in self.clients.values() {
			if client.conn.ready
				&& client.events.contains(kind)
				&& let Some(frame) = frame.get_or_insert_with(|| framed(&Reply::Event(event.clone())))
			{
				let _ = client.conn.tx.send(frame.clone());
			}
		}
	}

	/// What the screens tell programs in the surface `hello`: what the
	/// windows asked ([`Self::surfaces`]), without the agents tray while a
	/// window too old to draw it is attached ([`Self::tray_blind`]).
	fn screen_env(&self) -> SurfaceEnv {
		SurfaceEnv {
			no_tray: self.defaults.looks.surfaces.no_tray || self.tray_blind(),
			..self.defaults.looks.surfaces
		}
	}

	/// Whether a window below [`wire::AGENTS_TRAY_LEVEL`] is attached (a
	/// phone not yet updated, say): it would draw omp's tray as a plain
	/// column of every card, finished ones included, over the transcript.
	fn tray_blind(&self) -> bool {
		self.clients.values().any(|c| {
			c.conn.ready && c.conn.kind.is_window() && c.conn.version < wire::AGENTS_TRAY_LEVEL
		})
	}

	/// What the oldest window attached cannot draw or report: below
	/// [`wire::JOB_LINES_LEVEL`], omp's job lines (as unstyled rows at the
	/// dock's edge); below [`wire::INLINE_SCREEN_LEVEL`], a screen surface in
	/// place of the inline one (as a page over the pane); below
	/// [`wire::HOLD_LEVEL`], a held key (as its auto-repeat); below
	/// [`wire::LINKS_LEVEL`], an `md`'s claimed links (as their text);
	/// below [`wire::PICKER_TAP_LEVEL`], a select-only phone tap.
	fn blind(&self) -> SurfaceBlind {
		self
			.clients
			.values()
			.filter(|c| c.conn.ready && c.conn.kind.is_window())
			.map(|c| c.conn.version)
			.min()
			.map_or_default(|level| SurfaceBlind {
				jobs:       level < wire::JOB_LINES_LEVEL,
				inline:     level < wire::INLINE_SCREEN_LEVEL,
				hold:       level < wire::HOLD_LEVEL,
				links:      level < wire::LINKS_LEVEL,
				picker_tap: level < wire::PICKER_TAP_LEVEL,
			})
	}

	/// Tells `screen` what programs hear in the surface `hello`:
	/// [`Self::screen_env`], without what a window attached cannot draw
	/// ([`Self::blind`]).
	fn dress(&self, screen: &mut stencil_term::Screen) {
		screen.set_surface_env(self.screen_env());
		screen.set_surface_blind(self.blind());
		// Its program's live audio goes to a viewer ([`live`]).
		screen.set_live_audio(true);
	}

	/// Gives every pane's screen [`Self::screen_env`] and [`Self::blind`],
	/// and sends listening programs a `features` event when the available
	/// features change (as a window tells an older daemon's,
	/// [`wire::FEATURES_LEVEL`]).
	fn apply_screen_env(&mut self) {
		let env = self.screen_env();
		let blind = self.blind();
		for p in self.panes.values_mut() {
			let was = p.term.screen().surface_env();
			let had = p.term.screen().surface_blind();
			if was == env && had == blind {
				continue;
			}
			let screen = p.term.screen_mut();
			screen.set_surface_env(env);
			screen.set_surface_blind(blind);
			if was.no_tray != env.no_tray || had != blind {
				p.term.respond(|s| {
					let features = s.surface_features();
					s.surface_event(&serde_json::json!({"ev": "features", "features": features}));
				});
			}
		}
	}

	/// Welcomes client `id` as `key` says (its window key, and whether it
	/// shows every window): its id block and the structure of its window key
	/// (a launch's first window may take a kept one,
	/// [`Daemon::kept_for_first`]; `fresh`: it asked afresh), or every window
	/// key's together for one showing every window
	/// ([`Daemon::every_layout`]), then for a window every screen and every
	/// scrollback of the panes it sees, or for one that pulls them
	/// ([`Client::pulls`]) the panes it may sync.
	fn hello(
		&mut self,
		id: u64,
		version: u32,
		identity: Option<Identity>,
		kind: ClientKind,
		mut key: KeyState,
		fresh: bool,
	) {
		// Only the network service says who connects; a local connection
		// cannot pass for a remote one.
		let kind = match (identity.is_some(), kind) {
			(true, _) => ClientKind::Remote,
			(false, ClientKind::Remote) => ClientKind::Window,
			(false, kind) => kind,
		};
		if kind == ClientKind::Tray {
			self.replace_tray(id);
		} else {
			self.life.joined = true;
		}
		let layout = if key.every {
			key.known = self.windows.every;
			self.every_layout(Some(&identity.as_ref().unwrap_or(&self.local).actor()))
		} else {
			let first = self.opens_kept(id, &key.window, fresh);
			if let Some(kept) = self.kept_for_first(&key.window, fresh, kind) {
				// What the empty key still held was bare: no window reopens it.
				self.forget_window("", id);
				key.window = kept;
			}
			key.known = self.revision_of(&key.window);
			self.welcome_layout(&key.window, first, kind)
		};
		// A window older than named UI entries or the larger entry limit
		// hears those plugins failed, with the reason, rather than without
		// their UI or with one it refuses.
		let catalog = self
			.catalog_json()
			.map(|c| self::plugins::catalog_for(c, version));
		// What the plugins' host halves show in the widget bar, for a window.
		let widgets =
			(kind.is_window() && !self.host_widgets().is_empty()).then(|| self.widgets_reply());
		// Mirrors of tmux panes and tmux views go only to windows that know
		// them (and no script).
		let tmux = watch::takes_tmux(version);
		let mut tmux_views = if tmux {
			self.tmux_views_of(&key)
		} else {
			Vec::new()
		};
		if version >= wire::TMUX_CC_LEVEL {
			tmux_views.extend(self.cc_views_of(&key));
		}
		let clock = self.clock();
		let Some(client) = self.clients.get_mut(&id) else {
			return;
		};
		client.conn.kind = kind;
		if let Some(identity) = identity {
			client.conn.identity = identity;
		}
		// Served all the same: unknown messages and fields are skipped on
		// both sides.
		if version != wire::VERSION {
			tracing::info!(id, version, daemon = wire::VERSION, "client protocol level differs");
		}
		client.conn.ready = true;
		client.conn.version = version;
		tracing::info!(id, kind = ?kind, every = key.every, "daemon client attached");
		client.key.window = key.window;
		client.key.every = key.every;
		client.key.known = key.known;
		client.key.viewed = version < wire::VIEWERS_LEVEL;
		// Shown again, its sessions are no launch's to take.
		if client.conn.kind.is_window() && !client.key.every {
			self.windows.dropped.remove(&client.key.window);
		}
		// A JSON script asks for no files or canvases.
		if !client.conn.json {
			// Scripts only look; windows edit as the daemon's user could.
			let access = if client.conn.kind.is_window() {
				Access::Edit
			} else {
				Access::View
			};
			if let Some(hub) = &self.hubs.files {
				hub.join(id, access, Sink::Frames(client.conn.tx.clone()));
			}
			if let Some(hub) = &self.hubs.canvases {
				hub.join(id, access, canvas::hub::Sink::Frames(client.conn.tx.clone()));
			}
		}
		client.conn.since = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.map_or_default(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
		let ids = self.windows.block();
		client.key.next_id = ids;
		// A script gets no screens: it asks for what it needs. A window that
		// pulls them asks for each in turn ([`Daemon::sync`]).
		let screens = client.conn.kind.is_window();
		let pulls = client.pulls();
		// Ages go out as they are now, not as of a quiet program's last
		// output, so its timers go on where they are.
		if screens && !pulls {
			for p in self
				.panes
				.values_mut()
				.filter(|p| client.key.sees(&p.window))
			{
				p.term.set_surface_clock(clock);
			}
		}
		let shown: Vec<(u64, &Pane)> = self
			.panes
			.iter()
			.filter(|(_, p)| screens && client.key.sees(&p.window) && (tmux || p.shadow.is_none()))
			.map(|(&pane, p)| (pane, p))
			.collect();
		let count = if pulls {
			0
		} else {
			u32::try_from(shown.len()).unwrap_or(u32::MAX)
		};
		if !client.send(&Reply::Welcome {
			ids,
			layout,
			panes: count,
			identity: client.conn.identity.clone(),
			conn: id,
			build: crate::commit().map(str::to_owned),
			version: wire::VERSION,
			plugins: catalog,
			window: Some(client.key.window.clone()),
			room: crate::limits::this_room(),
		}) {
			return;
		}
		if pulls {
			let panes = shown.iter().map(|&(pane, _)| pane).collect();
			if !client.send(&Reply::Panes { epoch: self.epoch, panes }) {
				return;
			}
		} else if screens {
			// An older network window waits for every screen before it
			// connects: a large one goes bare first, whole after the rest.
			let bare_first = kind == ClientKind::Remote && version < wire::LATE_SNAPSHOTS;
			let snapshot = |pane, p: &Pane, bytes: Vec<u8>| Reply::Snapshot {
				pane,
				cols: p.term.screen().cols(),
				rows: p.term.screen().rows(),
				exited: p.exited,
				keep_open: p.keep_open,
				screen: Bytes::from(bytes),
				instance: p.instance,
				restart_id: 0,
			};
			let mut whole = Vec::new();
			for &(pane, p) in &shown {
				// A sleeping pane shows the screen it went to sleep with.
				if let Some(frozen) = p.frozen_snapshot(pane) {
					if !client.send(&frozen) {
						return;
					}
					continue;
				}
				let screen = p.term.screen();
				let saved = screen.save();
				let bytes = if bare_first && saved.len() > BARE_OVER {
					// Remember the pane, not a full screen per pane outside
					// the connection's budget.
					whole.push((pane, p));
					screen.save_bare()
				} else {
					saved
				};
				if !client.send(&snapshot(pane, p, bytes)) {
					return;
				}
			}
			for (pane, p) in whole {
				if !client.send(&snapshot(pane, p, p.term.screen().save())) {
					return;
				}
			}
			for &(pane, p) in &shown {
				let screen = p.term.screen();
				if !client.send(&Reply::History {
					pane,
					cols: screen.cols(),
					bytes: Bytes::from(screen.save_history()),
					top: 0,
					more: false,
					generation: 0,
					request: 0,
				}) {
					return;
				}
			}
			// After every history: the handshake reads only the snapshots.
			for &(pane, p) in &shown {
				if !client.send(&Reply::PasswordInput { pane, on: p.password_input() }) {
					return;
				}
			}
			// After the mirrors' snapshots: what the key's tmux clients show.
			for view in tmux_views {
				if !client.send(&view) {
					return;
				}
			}
		}
		// Where the key's recordings are.
		if screens && version >= wire::RECORD_LEVEL {
			for reply in cast::states(&self.casts, &self.panes, &client.key) {
				if !client.send(&reply) {
					return;
				}
			}
		}
		// After the handshake's snapshots: what the plugins' host halves show
		// in the widget bar.
		if let Some(widgets) = widgets
			&& !client.send(&widgets)
		{
			return;
		}
		let shown: Vec<u64> = shown.into_iter().map(|(pane, _)| pane).collect();
		// No list names the tray: a build from before it would not read
		// its kind.
		if kind != ClientKind::Tray {
			let joined = client.info(id);
			self.emit(&Event::ClientConnected(joined));
		}
		// The key's other windows learn what this one just did.
		let legacy_window = kind.is_window() && version < wire::HIBERNATE_LEVEL;
		for pane in shown {
			if legacy_window {
				let _ = self.wake(pane);
			}
			self.check_password(pane);
		}
		if legacy_window {
			self.refresh_sleep_states();
		}
		self.joined_while_stopping(id, kind);
	}

	/// Starts client `from`'s new pane in its window key; that key's other
	/// windows get its blank screen so its output has somewhere to go.
	///
	/// A pane of that id still running (its program, block or tmux mirror)
	/// stays as it is, and the client hears [`Reply::Failed`]: new panes
	/// take ids from their window's own block, so only a window that took a
	/// running pane for an unstarted one asks this, and replacing the pane
	/// would hang its program up. One whose program exited starts again
	/// under its id, as does one [`Request::Kill`] removed.
	/// Only an explicit restart can replace a running or sleeping pane,
	/// regardless of whether a concurrent wake has already committed.
	fn spawn(&mut self, from: u64, spawn: &Spawn, restart: bool, restart_id: u64) {
		let current = self.panes.get(&spawn.pane);
		if current.is_some_and(|p| p.shadow.is_some() || !self.sees(from, &p.window)) {
			self.send(from, &Reply::Failed {
				pane: spawn.pane,
				error: NO_PANE.into(),
				terminal: false,
				restart_id,
			});
			return;
		}
		if !restart && current.is_some_and(|p| p.exited.is_none()) {
			tracing::warn!(client = from, id = spawn.pane, "spawn of a running pane refused");
			if let Some(client) = self.clients.get(&from) {
				let error = String::from("it is running already");
				queue(&client.conn.tx, &Reply::Failed {
					pane: spawn.pane,
					error,
					terminal: false,
					restart_id,
				});
			}
			return;
		}
		let identity = self
			.clients
			.get(&from)
			.map_or_else(|| self.local.clone(), |c| c.conn.identity.clone());
		let skip = (!restart).then_some(from);
		let window = current.map_or_else(|| self.window_of(from), |p| p.window.clone());
		let replacing_block =
			(restart && current.is_some() && spawn.plugin.is_some()).then(|| window.clone());
		match self.start_reopened(spawn, identity, window) {
			Ok(()) => self.started(spawn.pane, from, skip, restart_id),
			Err(error) => {
				tracing::error!(id = spawn.pane, error = %error, "cannot spawn pane process");
				let failed = Reply::Failed {
					pane: spawn.pane,
					error,
					terminal: replacing_block.is_some(),
					restart_id,
				};
				self.send(from, &failed);
				if let Some(window) = replacing_block {
					// The plugin host recycles the old instance before starting
					// a new one. Failed is terminal for a block, in every mirror.
					// Its pane flow has already been forgotten by drop_pane.
					let broadcast_failed = Reply::Failed {
						pane:       spawn.pane,
						error:      match &failed {
							Reply::Failed { error, .. } => error.clone(),
							_ => unreachable!(),
						},
						terminal:   true,
						restart_id: 0,
					};
					for (&id, client) in &self.clients {
						if id != from
							&& client.conn.ready
							&& client.conn.kind.is_window()
							&& client.key.sees(&window)
						{
							client.send(&broadcast_failed);
						}
					}
					self.saves.dirty = true;
					self.sync_panes();
				}
				// The requester may have already discarded its old mirror.
				// Force a complete checkpoint through normal viewer credit.
				if restart && self.panes.contains_key(&spawn.pane) {
					self.sync(from, spawn.pane, self.epoch, None);
				}
			},
		}
	}

	/// Tells pane `pane`'s windows (but `skip`, which has it already) about
	/// it, just started for client `by`: its blank screen, so its output
	/// has somewhere to go, and subscribers that it started.
	fn started(&mut self, pane: u64, by: u64, skip: Option<u64>, restart_id: u64) {
		self.saves.dirty = true;
		if !self.panes.contains_key(&pane) {
			return;
		}
		self.tell_sight();
		self.announce_with(pane, skip, |_| true, restart_id);
		self.emit(&Event::PaneSpawned { pane, by });
	}

	/// Tells pane `pane`'s windows whose protocol level `level` admits
	/// about it, just started: its blank screen, and to windows that pull
	/// their screens, that it is in sync ([`Reply::Synced`]), so its output
	/// reaches them from the first on. `skip` has it already: one that pulls
	/// is in sync with the blank mirror it made.
	fn announce(&mut self, pane: u64, skip: Option<u64>, level: impl Fn(u32) -> bool) {
		self.announce_with(pane, skip, level, 0);
	}

	/// Like [`Self::announce`], carrying `restart_id` on the
	/// [`Reply::Snapshot`].
	fn announce_with(
		&mut self,
		pane: u64,
		skip: Option<u64>,
		level: impl Fn(u32) -> bool,
		restart_id: u64,
	) {
		let Some(p) = self.panes.get(&pane) else {
			return;
		};
		let window = p.window.clone();
		for client in self.clients.values_mut() {
			if client.conn.ready
				&& client.pulls()
				&& client.key.sees(&window)
				&& level(client.conn.version)
			{
				let metered = client.metered();
				client.view.start(pane, metered);
			}
		}
		let screen = p.term.screen();
		let blank = Reply::Snapshot {
			pane,
			cols: screen.cols(),
			rows: screen.rows(),
			exited: None,
			keep_open: p.keep_open,
			screen: Bytes::from(screen.save()),
			instance: p.instance,
			restart_id,
		};
		let child_pid = p.live_child_pid();
		let seq = p.seq;
		let lines = scrollback_end(screen);
		let generation = screen.history_generation();
		self.broadcast_at(&blank, skip, &window, &level);
		let with_pid = OnceCell::new();
		let without_pid = OnceCell::new();
		for (&id, client) in &self.clients {
			if !(client.conn.ready
				&& client.pulls()
				&& client.key.sees(&window)
				&& level(client.conn.version)
				&& client.hears(pane))
			{
				continue;
			}
			let pid = if client.takes_child_pid() {
				child_pid
			} else {
				None
			};
			// The spawner already drew its blank mirror, but could not know its
			// PID.
			if Some(id) == skip && pid.is_none() {
				continue;
			}
			let cached = if pid.is_some() {
				&with_pid
			} else {
				&without_pid
			};
			if let Some(frame) = cached.get_or_init(|| {
				shared_frame(
					&Reply::Synced {
						pane,
						seq,
						lines,
						replayed: false,
						gone: false,
						generation,
						child_pid: pid,
					},
					usize::MAX,
				)
			}) {
				let _ = client.conn.tx.send_frame(frame.clone());
			}
		}
	}

	/// Brings pane `pane`'s mirror in client `from` into sync
	/// ([`Request::Sync`]): replays the frames it missed since output `have`
	/// of run `epoch` when that is this run, the pane's log holds them all
	/// and they cost less than its screen, else sends the screen as a
	/// window's welcome did (but its scrollback, which goes by the page);
	/// then [`Reply::Synced`]. From then on the pane's replies reach it, the
	/// first right after these. A pane it may not show is gone.
	///
	/// A replay leaves the mirror's scrollback paging where it was, so none
	/// spans a renumbering of the pane's scrollback ([`Replay::since`]); a
	/// snapshot starts the paging over in the pane's numbering now (the
	/// `Synced`'s `generation`).
	fn sync(&mut self, from: u64, pane: u64, epoch: u64, have: Option<u64>) {
		self.sync_pane(from, pane, epoch, have, false);
	}

	/// Sends one complete replay or checkpoint to a mirror.
	fn sync_pane(&mut self, from: u64, pane: u64, epoch: u64, have: Option<u64>, resuming: bool) {
		// Only broadcasts advance the shared state. A single mirror's sync
		// must not mask changes from windows which are already watching.
		if !resuming {
			self.update_sleep_state(pane);
		}
		let clock = self.clock();
		let current = self.epoch;
		let Some(client) = self.clients.get(&from) else {
			return;
		};
		let tmux = watch::takes_tmux(client.conn.version);
		let shows = self
			.panes
			.get(&pane)
			.is_some_and(|p| client.key.sees(&p.window) && (tmux || p.shadow.is_none()));
		if !shows {
			let gone = Reply::Synced {
				pane,
				seq: 0,
				lines: 0,
				replayed: false,
				gone: true,
				generation: 0,
				child_pid: None,
			};
			self.send(from, &gone);
			return;
		}
		// A fresh inbox cannot replace one still holding paid-for frames.
		if client.metered() && client.view.in_flight(pane) != 0 {
			if let Some(client) = self.clients.get_mut(&from) {
				client.view.pause(pane, u64::MAX);
			}
			return;
		}
		if self.panes.get(&pane).is_some_and(|p| p.frozen().is_some()) {
			if client.conn.version < wire::HIBERNATE_LEVEL && client.conn.kind.is_window() {
				let _ = self.wake(pane);
			}
			self.sync_asleep(from, pane, resuming);
			return;
		}
		let sleep_state = self
			.sleep_states
			.get(&pane)
			.copied()
			.filter(|_| client.conn.version >= wire::HIBERNATE_LEVEL);
		let view = self.tmux_view_of(pane).filter(|_| tmux);
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		let have = have.filter(|_| !client.conn.json && epoch == current);
		p.term.set_surface_clock(clock);
		let numbering = p.term.screen().history_generation();
		p.sent.numbered(p.seq, numbering);
		let live_checkpoint = client.conn.version >= wire::CREDIT_LEVEL;
		let save_screen = |screen: &stencil_term::Screen| {
			if live_checkpoint {
				screen.save_live()
			} else {
				screen.save()
			}
		};
		let mut saved = None;
		let replay = p
			.sent
			.since_for(current, p.seq, epoch, have)
			.filter(|frames| {
				let size: usize = frames.clone().map(SharedFrame::len).sum();
				size <= CHEAP_REPLAY || {
					if live_checkpoint && !p.term.screen().can_save_live() {
						return true;
					}
					let screen = save_screen(p.term.screen());
					let cheaper = size < screen.len();
					saved = Some(screen);
					cheaper
				}
			});
		let mut frames = Vec::new();
		let replayed = replay.is_some();
		let screen = p.term.screen();
		let (lines, generation) = if let Some(replay) = replay {
			frames.extend(replay.cloned());
			(0, 0)
		} else {
			if live_checkpoint && !screen.can_save_live() {
				if let Some(client) = self.clients.get_mut(&from) {
					client.view.pause(pane, u64::MAX);
				}
				return;
			}
			let screen_bytes = Bytes::from(saved.unwrap_or_else(|| save_screen(screen)));
			let screen_bytes = if client.metered() {
				let Some(body) = checkpoint_body(
					&mut frames,
					pane,
					screen_bytes,
					wire::MAX_FRAME,
					wire::MAX_CHECKPOINT,
				) else {
					tracing::warn!(from, pane, "terminal checkpoint exceeds its size limit");
					client.conn.tx.disconnect();
					return;
				};
				body
			} else {
				screen_bytes
			};
			let snapshot = Reply::Snapshot {
				pane,
				cols: screen.cols(),
				rows: screen.rows(),
				exited: p.exited,
				keep_open: p.keep_open,
				screen: screen_bytes,
				instance: p.instance,
				restart_id: 0,
			};
			let Some(frame) = shared_frame(&snapshot, wire::MAX_FRAME + size_of::<u32>()) else {
				tracing::warn!(from, pane, "terminal checkpoint exceeds the daemon frame limit");
				client.conn.tx.disconnect();
				return;
			};
			frames.push(frame);
			let password = Reply::PasswordInput { pane, on: p.password_input() };
			frames.extend(framed(&password).map(SharedFrame::from));
			frames.extend(view.as_ref().and_then(framed).map(SharedFrame::from));
			(scrollback_end(screen), numbering)
		};
		#[cfg(hosts)]
		if client.conn.version >= wire::PLUGIN_UI_LEVEL
			&& let Some(frame) = self
				.hubs
				.plugins
				.as_ref()
				.and_then(|rt| rt.ui_checkpoint(pane))
		{
			match frame.encode() {
				Ok(packet) => frames.extend(
					framed(&Reply::UiFrame { pane, packet: packet.into() }).map(SharedFrame::from),
				),
				Err(error) => tracing::warn!(pane,%error,"plugin UI checkpoint cannot be sent"),
			}
		}
		if let Some((can_sleep, keep_awake)) = sleep_state {
			frames.extend(
				framed(&Reply::SleepState { pane, can_sleep, keep_awake }).map(SharedFrame::from),
			);
		}
		let synced = Reply::Synced {
			pane,
			seq: p.seq,
			lines,
			replayed,
			gone: false,
			generation,
			child_pid: if client.takes_child_pid() {
				p.live_child_pid()
			} else {
				None
			},
		};
		let Some(done) = framed(&synced) else {
			return;
		};
		frames.push(done.into());
		let client = self.clients.get_mut(&from).expect("syncing viewer");
		Self::send_sync(client, pane, frames, resuming, have);
		tracing::debug!(id = from, pane, replayed, "pane sync attempted");
	}

	/// Uses the same metering and retry path for live and frozen checkpoints.
	fn send_sync(
		client: &mut Client,
		pane: u64,
		mut frames: Vec<SharedFrame>,
		resuming: bool,
		have: Option<u64>,
	) {
		let sent = if client.metered() {
			let charge = frames.iter().map(pane_charge).sum();
			pane_receipt(pane, charge).is_some_and(|receipt| {
				frames.push(receipt);
				client.send_pane_batch(pane, charge, frames.iter())
			})
		} else {
			frames
				.into_iter()
				.all(|frame| client.conn.tx.send_frame(frame).is_ok())
		};
		if sent {
			client.view.resumed(pane);
		} else if !resuming && client.metered() {
			client.view.pause(pane, have.unwrap_or(u64::MAX));
		}
	}

	/// Answers client `from`'s [`Request::HistoryPage`]: pane `pane`'s
	/// scrollback lines before absolute line `before`, the newest that fit
	/// in `max` bytes; none (empty bytes) for a pane it may not show. When
	/// the pane's scrollback was renumbered under those lines since
	/// numbering `generation`, which `before` counts in (a resize rewrapped
	/// them, output folded), `before` names other lines now: the mirror is
	/// brought into sync afresh instead (a snapshot, then [`Reply::Synced`]
	/// with where paging starts now). The page names `request` back.
	fn history_page(
		&mut self,
		from: u64,
		pane: u64,
		before: u64,
		max: u32,
		generation: u64,
		request: u64,
	) {
		let Some(client) = self.clients.get(&from) else {
			return;
		};
		let visible = self.panes.get(&pane).filter(|p| client.key.sees(&p.window));
		if let Some(p) = visible
			&& let Some(h) = p.frozen()
		{
			if generation != h.meta.snapshot {
				tracing::debug!(
					id = from,
					pane,
					before,
					"cold scrollback generation mismatch; pane synced afresh"
				);
				self.sync(from, pane, self.epoch, None);
				return;
			}
			let snapshot = h.meta.snapshot;
			let max = usize::try_from(max).unwrap_or(usize::MAX);
			let (cols, bytes, top, more, hist_gen) = match self.cold_screen(pane, true, false) {
				Ok(screen) => {
					let (bytes, top, more) = screen.save_history_page(before, max);
					(screen.cols(), Bytes::from(bytes), top, more, snapshot)
				},
				Err(error) => {
					tracing::warn!(id = from, pane, %error, "cannot read cold scrollback page");
					(0, Bytes::new(), before, false, generation)
				},
			};
			self.send(from, &Reply::History {
				pane,
				cols,
				bytes,
				top,
				more,
				generation: hist_gen,
				request,
			});
			return;
		}
		let stale =
			visible.is_some_and(|p| !p.term.screen().history_numbered_below(generation, before));
		if stale {
			tracing::debug!(id = from, pane, before, "scrollback renumbered; pane synced afresh");
			self.sync(from, pane, self.epoch, None);
			return;
		}
		let page = visible.map(|p| p.term.screen()).map(|screen| {
			let max = usize::try_from(max).unwrap_or(usize::MAX);
			let (bytes, top, more) = screen.save_history_page(before, max);
			(screen.cols(), Bytes::from(bytes), top, more, screen.history_generation())
		});
		let (cols, bytes, top, more, generation) =
			page.unwrap_or((0, Bytes::new(), before, false, generation));
		self.send(from, &Reply::History { pane, cols, bytes, top, more, generation, request });
	}

	/// Lists again to each window of keys `keys` that pulls its screens the
	/// panes it may sync, as its welcome did ([`Reply::Panes`]): panes
	/// `moved` changed keys, so the windows they came to sync them
	/// ([`Request::Sync`]) and those they left stop counting them as their
	/// own (they hear them no more: their replies go to their key's
	/// windows alone). None of these windows hears a moved pane until it
	/// syncs it again: output counted on a mirror without its screen would
	/// have a later sync skip that screen. A window showing every window
	/// that sees each of `keys` hears the panes on as it did.
	fn relist(&mut self, moved: &[u64], keys: &[String]) {
		for client in self.clients.values_mut() {
			let sees = |key: &String| client.key.sees(key);
			if !client.conn.ready
				|| !client.pulls()
				|| !keys.iter().any(sees)
				|| (client.key.every && keys.iter().all(sees))
			{
				continue;
			}
			for &pane in moved {
				client.view.unsync(pane);
			}
			let tmux = watch::takes_tmux(client.conn.version);
			let panes = self
				.panes
				.iter()
				.filter(|(_, p)| client.key.sees(&p.window) && (tmux || p.shadow.is_none()))
				.map(|(&pane, _)| pane)
				.collect();
			client.send(&Reply::Panes { epoch: self.epoch, panes });
		}
	}

	/// Starts `spawn`'s program as pane `spawn.pane` of window key
	/// `window`, on behalf of `identity`: its plugin block when it names
	/// one, else its program (no program means this machine's shell) as the
	/// plugins' `spawn` filters leave it. This machine's host preferences
	/// apply ([`crate::settings::side`]): its shell, its start folder and
	/// whether typed agent CLIs open as chats.
	///
	/// # Errors
	/// When the block type is unknown here, or the pseudoterminal or the
	/// program cannot start.
	fn start(&mut self, spawn: &Spawn, identity: Identity, window: String) -> Result<(), String> {
		self.start_with(spawn, identity, window, None)
	}

	/// Like [`Self::start`], optionally passing a private one-time
	/// `TERN_RESUME_FILE` for a restored shell pane to execute at its first
	/// prompt.
	fn start_with(
		&mut self,
		spawn: &Spawn,
		identity: Identity,
		window: String,
		resume_file: Option<&Path>,
	) -> Result<(), String> {
		let _span = tracing::debug_span!("pane_spawn", id = spawn.pane).entered();
		let instance = self.panes.get(&spawn.pane).map_or(1, |p| p.instance + 1);
		if let Some(launch) = &spawn.plugin {
			// The plugin host keys its running blocks by pane id.
			if self.panes.contains_key(&spawn.pane) {
				self.drop_pane(spawn.pane);
			}
			return self.start_block(spawn, launch, identity, window, instance);
		}
		let Spawned { term, program, args, cwd } =
			self.spawn_term(spawn, &identity, &window, resume_file, &[])?;
		tracing::debug!(
			id = spawn.pane,
			program = %program,
			pid = term.child_pid(),
			"pane process spawned"
		);
		// Do not tear down a terminal, a staging process or a checkpoint
		// until the replacement started. No requests interleave this swap.
		if self.panes.contains_key(&spawn.pane) {
			self.drop_pane(spawn.pane);
		}
		let now = Instant::now();
		self.panes.insert(spawn.pane, Pane {
			term,
			open: true,
			exited: None,
			identity,
			cwd,
			program,
			pixels: (0, 0),
			args,
			keep_open: spawn.keep_open,
			prompt: spawn.prompt,
			wrote_at: now,
			last_input_at: now,
			window,
			handles: HandleTracker::new(),
			resume: Vec::new(),
			resume_file: None,
			typed: None,
			plugin: None,
			inbox: None,
			running: None,
			cut_off: None,
			moved_to: None,
			tmux: FollowedTmux::default(),
			password: None,
			shadow: None,
			cc: None,
			limits: spawn.limits,
			seq: 0,
			sent: Replay::default(),
			attention: Attention::new(),
			state_dirty: true,
			persisted: false,
			sleep: Sleep::Awake,
			keep_awake: false,
			instance,
			last_cpu: None,
		});
		self.prompt_open(spawn.pane);
		self.sync_panes();
		Ok(())
	}

	/// Starts `spawn`'s program (not a plugin block) for `identity` in
	/// window key `window` on a terminal of its own, its output waking the
	/// loop for its pane: with the one-time `resume_file` and `extra_env`
	/// set. The program, arguments and directory it started with come back
	/// with it.
	fn spawn_term(
		&mut self,
		spawn: &Spawn,
		identity: &Identity,
		window: &str,
		resume_file: Option<&Path>,
		extra_env: &[(String, String)],
	) -> Result<Spawned, String> {
		let settings = Settings::load();
		let (mut program, mut args) = if spawn.program.is_empty() {
			login_shell(&settings, &spawn.args)
		} else {
			(spawn.program.clone(), spawn.args.clone())
		};
		let sandbox = crate::limits::confine(spawn.limits.as_ref(), &self.socket.to_string_lossy())?;
		// A window cannot know a remote home: a bare `~` (a window's
		// "nothing to inherit" on another machine) is this machine's start
		// folder, `~/…` expands here, and a directory that is gone starts
		// the program at home.
		let asked = if spawn.cwd == "~" {
			settings.start_folder_dir()
		} else {
			expand_home(&spawn.cwd)
		};
		let mut cwd = Some(asked)
			.filter(|dir| dir.is_dir())
			.unwrap_or_else(crate::session::home_dir);
		let mut env = vec![
			(String::from(IDENTITY_ENV), identity.to_env()),
			(String::from(PANE_ENV), spawn.pane.to_string()),
			(String::from(PANE_SOCKET_ENV), self.socket.to_string_lossy().into_owned()),
			// Scripts run in the pane edit its window's structure.
			(String::from(WINDOW_KEY_ENV), window.to_owned()),
			// `tern open` here goes to this daemon, never to a window the
			// daemon's own environment came from.
			(String::from(super::open::WINDOW_SOCKET_ENV), String::new()),
			// Images the program leaves in this machine's blob cache reach
			// the windows as `Reply::Blob`s.
			profile::blob_dir_var(),
		];
		env.extend(crate::settings::pane_vars(
			self.defaults.looks.surfaces.lenses,
			&self.defaults.lenses.off(),
			self.defaults.looks.surfaces.complete,
		));
		// A host preference: this machine's own switch.
		env.push(crate::settings::acp_var(&settings.agents));
		// A native prompt's shell reports the variables the engine's segments
		// read and follows its control file.
		if spawn.prompt.is_some() {
			let shown = self.shown_prompt().clone();
			env.extend(self.prompts.prepare(spawn.pane, &shown));
		}
		if let Some(path) = resume_file {
			env.push((
				String::from(stencil_term::resume::RESUME_FILE_ENV),
				path.to_string_lossy().into_owned(),
			));
		}
		env.extend_from_slice(extra_env);
		self.filter_spawn(&mut program, &mut args, &mut cwd, &mut env);
		// The pane keeps `args` as written: a restore reads them back.
		let run = state::own_acp(&program, &args);
		#[cfg(desktop)]
		let run = run.or_else(|| state::omp_note(&program, &args));
		let argv: Vec<&str> = run
			.as_ref()
			.unwrap_or(&args)
			.iter()
			.map(String::as_str)
			.collect();
		let base_env = stencil_login::env::pane(&program, &argv);
		// Opened from another machine, `pbcopy` copies to that machine's
		// clipboard.
		#[cfg(all(unix, hosts))]
		super::copy::remote_pbcopy(&mut env, base_env.as_deref(), identity);
		// Tern's omp, once installed, is the `omp` every pane runs.
		#[cfg(desktop)]
		crate::managed::pane_path(&mut env, base_env.as_deref());
		let launcher: Vec<&str> = sandbox.iter().map(String::as_str).collect();
		let options = SpawnOptions {
			program:           &program,
			args:              &argv,
			launcher:          &launcher,
			cwd:               &cwd,
			cols:              spawn.cols,
			rows:              spawn.rows,
			config:            profile::daemon_config(
				self
					.terminal_theme(spawn.pane, window)
					.or(spawn.theme.as_deref())
					.copied()
					.unwrap_or(self.defaults.looks.theme),
				self.defaults.looks.scrollback,
				self.lenses_for(spawn.pane),
			),
			shell_integration: spawn
				.prompt
				.map_or(ShellIntegration::Enabled, ShellIntegration::NativePrompt),
			base_env:          base_env.as_deref(),
			env:               &env,
			resume:            !stencil_os::user::is_elevated(),
		};
		let (notes, pane) = (self.notes.clone(), spawn.pane);
		let spawned = Terminal::spawn_with(
			options,
			stencil_thread::Wake::new(move || {
				let _ = notes.send(Note::Pane(pane));
			}),
		);
		let mut term = match spawned {
			Ok(term) => term,
			Err(error) => {
				self.prompts.close(pane);
				return Err(error.to_string());
			},
		};
		self.dress(term.screen_mut());
		term.screen_mut().set_tmux_control(true);
		Ok(Spawned { term, program, args, cwd })
	}
}

/// A program [`Daemon::spawn_term`] started: its terminal, and the program,
/// arguments and directory it started with.
struct Spawned {
	/// The terminal.
	term:    Terminal,
	/// The program.
	program: String,
	/// Its arguments.
	args:    Vec<String>,
	/// Its directory.
	cwd:     PathBuf,
}

/// A request's kind, never its input or other payload.
const fn request_kind(request: &Request) -> &'static str {
	match request {
		Request::Hello { .. } => "hello",
		Request::Spawn(_) => "spawn",
		Request::RestartPane { .. } => "restart_pane",
		Request::Input { .. } => "input",
		Request::Resize { .. } => "resize",
		Request::Kill { .. } => "kill",
		Request::Clear { .. } => "clear",
		Request::Layout(_) => "layout",
		Request::SwapLayout { .. } => "swap_layout",
		Request::Theme(_) => "theme",
		Request::Focus => "focus",
		Request::CloseWindow => "close_window",
		Request::FollowViewers => "follow_viewers",
		Request::Viewed => "viewed",
		Request::ListDir { .. } => "list_dir",
		Request::CancelList { .. } => "cancel_list",
		Request::Whoami { .. } => "whoami",
		Request::Surfaces { .. } => "surfaces",
		Request::Scrollback { .. } => "scrollback",
		Request::Lenses { .. } => "lenses",
		Request::NativePrompt(_) => "native_prompt",
		Request::HostSettings { .. } => "host_settings",
		Request::SharedHosts => "shared_hosts",
		Request::WidgetAction { .. } => "widget_action",
		Request::PluginMessage { .. } => "plugin_message",
		Request::SetKeepOpen { .. } => "set_keep_open",
		Request::Inspect { .. } => "inspect",
		Request::Process { .. } => "process",
		Request::Put { .. } => "put",
		Request::Capture { .. } => "capture",
		Request::PaneSave { .. } => "pane_save",
		Request::PaneCredit { .. } => "pane_credit",
		Request::Record { .. } => "record",
		Request::LiveAudio => "live_audio",
		Request::LiveReply { .. } => "live_reply",
		Request::LiveEvent { .. } => "live_event",
		Request::Key { .. } => "key",
		Request::Mouse { .. } => "mouse",
		Request::Paste { .. } => "paste",
		Request::Subscribe { .. } => "subscribe",
		Request::Wait { .. } => "wait",
		Request::Fs { .. } => "fs",
		Request::Git { .. } => "git",
		Request::Procs { .. } => "procs",
		Request::Profile { .. } => "profile",
		Request::Omp { .. } => "omp",
		Request::Notebook { .. } => "notebook",
		Request::Sqlite { .. } => "sqlite",
		Request::PromptConfig(_) => "prompt_config",
		Request::PromptPreview(_) => "prompt_preview",
		Request::Screen { .. } => "screen",
		Request::File(_) => "file",
		Request::Canvas(_) => "canvas",
		Request::Browser { .. } => "browser",
		Request::BrowserAnswer { .. } => "browser_answer",
		Request::Browsers => "browsers",
		Request::Stop => "stop",
		Request::Upgrade { .. } => "upgrade",
		Request::PluginReload { .. } => "plugin_reload",
		Request::PluginLocale(_) => "plugin_locale",
		Request::PluginUiInput { .. } => "plugin_ui_input",
		Request::PluginUiSync { .. } => "plugin_ui_sync",
		Request::BundledView { .. } => "bundled_view",
		Request::CapCall { .. } => "cap_call",
		Request::ViewerSettings(_) => "viewer_settings",
		Request::BlockEvent { .. } => "block_event",
		Request::Open { .. } => "open",
		Request::OpenAnswer { .. } => "open_answer",
		Request::Opens => "opens",
		Request::Control { .. } => "control",
		Request::ControlAnswer { .. } => "control_answer",
		Request::Controls => "controls",
		Request::Restart { .. } => "restart",
		Request::Relaunches => "relaunches",
		Request::Blobs { .. } => "blobs",
		Request::Sync { .. } => "sync",
		Request::HistoryPage { .. } => "history_page",
		Request::Shown { .. } => "shown",
		Request::Checkout { .. } => "checkout",
		Request::Attention { .. } => "attention",
		Request::Shutdown { .. } => "shutdown",
		Request::Show { .. } => "show",
		Request::PushGrant { .. } => "push_grant",
		Request::PushRevoke { .. } => "push_revoke",
		Request::Presence { .. } => "presence",
		Request::TmuxWindow { .. } => "tmux_window",
		Request::TmuxPane { .. } => "tmux_pane",
		Request::Hibernate { .. } => "hibernate",
		Request::Wake { .. } => "wake",
		Request::SetKeepAwake { .. } => "set_keep_awake",
		Request::SurfaceChunk { .. } => "surface_chunk",
		Request::SurfaceSearch { .. } => "surface_search",
	}
}

/// The forms of a pane's output the windows of window key `window` among
/// `clients` take (those [`Daemon::broadcast_at`] reaches): raw below
/// [`wire::BLOB_LEVEL`], blobless below [`wire::IMAGE_LEVEL`], imageless
/// from there; none without windows. Windows below protocol level `floor`
/// get none.
fn output_tee(clients: &HashMap<u64, Client>, window: &str, floor: u32) -> Tee {
	let mut tee = Tee::default();
	for client in clients.values() {
		if client.conn.ready
			&& client.conn.kind.is_window()
			&& client.key.sees(window)
			&& client.conn.version >= floor
		{
			let form = if client.conn.version >= wire::IMAGE_LEVEL {
				&mut tee.imageless
			} else if client.conn.version >= wire::BLOB_LEVEL {
				&mut tee.blobless
			} else {
				&mut tee.raw
			};
			form.get_or_insert_default();
		}
	}
	tee
}

/// A relayed image's pixels owning the [`Bytes`] that send them, so they
/// are not copied.
struct Pixels(Arc<Vec<u8>>);

impl AsRef<[u8]> for Pixels {
	fn as_ref(&self) -> &[u8] {
		&self.0
	}
}

/// Pane `pane`'s processes for [`Request::Process`]: the program it
/// started and the leader of its terminal's foreground process group.
fn process_info(pane: u64, p: &Pane) -> ProcessInfo {
	let alive = p.exited.is_none();
	let group = p
		.term
		.foreground_pgid()
		.filter(|_| alive)
		.and_then(|g| u32::try_from(g).ok());
	ProcessInfo {
		pane,
		child: p
			.term
			.child_pid()
			.filter(|_| alive)
			.and_then(process::describe),
		group,
		foreground: group.and_then(process::describe),
	}
}

/// This machine's shell running `args`: the Shell setting of `settings`
/// (this machine's, a host preference: [`Settings::shell_program`]), else
/// the daemon user's login shell, with its login flags
/// ([`profile::login_args`]) in front unless `args` has them.
fn login_shell(settings: &Settings, args: &[String]) -> (String, Vec<String>) {
	let program = settings.shell_program();
	let mut all = profile::login_args(&program);
	all.retain(|flag| !args.contains(flag));
	all.extend_from_slice(args);
	(program, all)
}

/// Answers what pane `id`'s program asked of the terminal itself
/// (clipboard reads, permissions and file transfers are refused, as windows
/// do), follows the omp it runs ([`Pane::omp`]) and the command its shell
/// runs ([`Pane::running`]), and returns what subscribers hear of the rest
/// (title, directory, bell, status), what the plugins' hooks hear (commands,
/// title, directory) and what the prompt engine observes: when the
/// directory changed or the shell reported its state, the last state
/// reported and whether a new prompt came ([`Observed`]). What the program
/// asks of its user goes to the pane's [`Attention`].
fn answer(id: u64, pane: &mut Pane) -> (Vec<Event>, Vec<Hook>, Observed, bool, bool) {
	let events = pane.term.events();
	let mut heard = Vec::new();
	let mut hooks = Vec::new();
	let mut observed: Observed = None;
	// Its state or a surface changed: the approval it waits on is read
	// again once the events are through.
	let mut asked = false;
	let mut resume_changed = false;
	let mut sleep_changed = false;
	for event in events {
		match shell_events::classify_event(event) {
			ShellEvent::HandleVar(var) => {
				let had = pane.handles.handle.clone();
				pane.handles.apply_var(var);
				if pane.handles.handle != had {
					sleep_changed = true;
				}
			},
			ShellEvent::Resume(report) => {
				if apply_resume_report(pane, report) {
					resume_changed = true;
					sleep_changed = true;
				}
			},
			ShellEvent::CommandStarted { cmdline } => {
				if pane.handles.handle.is_some() {
					sleep_changed = true;
				}
				pane.handles.command_started();
				pane.cut_off = None;
				// The chat it typed runs: the keys typed meanwhile are its.
				if let Some(typed) = pane.typed.take()
					&& !typed.held.is_empty()
				{
					pane.term.write(&typed.held);
				}
				let cwd = pane
					.term
					.screen()
					.cwd()
					.map(|dir| dir.to_string_lossy().into_owned());
				hooks.push(Hook::Started { line: cmdline.clone(), cwd });
				pane.running = Some((cmdline, Instant::now()));
			},
			ShellEvent::CommandFinished { exit_status, quit } => {
				let handle = pane.handles.command_finished();
				if handle.is_some() {
					sleep_changed = true;
				}
				pane.attention.answered();
				asked = true;
				if let Some((line, began)) = pane.running.take() {
					let took_ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
					pane.cut_off = (!quit).then(|| (line.clone(), handle));
					hooks.push(Hook::Finished { line, status: exit_status, took_ms });
				}
				// Check whether any OSC 7577 owner exited with this command
				// (entering the grace window rather than clearing immediately).
				let now = state::unix_now_ms();
				for record in &mut pane.resume {
					if record.exited_at_ms.is_none() && !process::same_alive(record.pid, record.started)
					{
						record.exited_at_ms = Some(now);
						sleep_changed = true;
					}
				}
			},
			ShellEvent::ClipboardRead(request) => {
				pane.term.respond(|s| s.clipboard_read_denied(&request));
			},
			ShellEvent::ClipboardPermission(request) => {
				pane.term.respond(|s| {
					s.resolve_clipboard_permission(&request, stencil_term::PermissionAnswer::Deny);
				});
			},
			ShellEvent::TransferRequest(request) => {
				pane.term.respond(|s| s.permit_transfer(&request.id, false));
			},
			ShellEvent::TitleChanged { title } => {
				hooks.push(Hook::Title(title.clone()));
				heard.push(Event::TitleChanged { pane: id, title });
			},
			ShellEvent::CwdChanged { path, .. } => {
				let cwd = path.map_or_default(|p| p.to_string_lossy().into_owned());
				if !cwd.is_empty() {
					hooks.push(Hook::Cwd(cwd.clone()));
				}
				heard.push(Event::CwdChanged { pane: id, cwd, followed: false });
				observed.get_or_insert((None, false));
			},
			ShellEvent::PromptState { state, new_prompt } => {
				let seen = observed.get_or_insert((None, false));
				*seen = (Some(state), seen.1 || new_prompt);
			},
			ShellEvent::Bell => heard.push(Event::Bell { pane: id }),
			ShellEvent::Status(update) => {
				if let Some(state) = pane.attention.reported(update) {
					heard.push(Event::StatusChanged { pane: id, state });
				}
				asked = true;
			},
			ShellEvent::Notification(notification) => {
				pane.attention.notified(notification, pane.term.screen());
				asked = true;
			},
			ShellEvent::CloseNotification(_) => {
				pane.attention.answered();
				asked = true;
			},
			ShellEvent::SurfaceChanged(_) => asked = true,
			ShellEvent::Other(_) => {},
		}
	}
	if asked {
		pane.attention.settle(pane.term.screen());
	}
	(heard, hooks, observed, resume_changed, sleep_changed)
}

/// Applies an authenticated OSC 7577 report to `pane`'s resume records.
/// Returns `true` if `pane.resume` changed and should be saved immediately.
fn apply_resume_report(pane: &mut Pane, report: stencil_term::resume::Report) -> bool {
	if pane.shadow.is_some() || stencil_os::user::is_elevated() {
		return false;
	}
	match report {
		stencil_term::resume::Report::Set { pid, argv, cwd, .. } => {
			let Some(user) = stencil_os::user::current_id() else {
				return false;
			};
			let Some(owner) = process::validate_resume_owner(pid, pane.term.child_pid()) else {
				// Authenticated report whose pid fails validation is rejected:
				// remove any existing records for that pid.
				let before = pane.resume.len();
				pane.resume.retain(|r| r.pid != pid);
				tracing::debug!(pid, "rejected OSC 7577 report after pid validation");
				return pane.resume.len() != before;
			};
			let record = ResumeRecord {
				pid,
				argv,
				cwd,
				process_cwd: owner.cwd,
				first_process: owner.first_process,
				ancestors: owner.ancestors,
				user,
				started: owner.started,
				exited_at_ms: None,
			};
			if let Some(at) = pane.resume.iter().position(|r| r.pid == pid) {
				if pane.resume[at] == record {
					return false;
				}
				pane.resume.remove(at);
			} else if pane.resume.len() >= state::MAX_RESUME_RECORDS {
				pane.resume.remove(0);
			}
			pane.resume.push(record);
			true
		},
		stencil_term::resume::Report::Clear { pid, .. } => {
			let before = pane.resume.len();
			pane.resume.retain(|r| r.pid != pid);
			pane.resume.len() != before
		},
		stencil_term::resume::Report::Reject { pid: Some(pid) } => {
			let before = pane.resume.len();
			pane.resume.retain(|r| r.pid != pid);
			pane.resume.len() != before
		},
		stencil_term::resume::Report::Reject { pid: None } => false,
	}
}

/// What the prompt engine observes of a pane's output ([`answer`]): when
/// its directory changed or its shell reported its state, the last state
/// reported (if any) and whether a new prompt came.
type Observed = Option<(Option<ShellState>, bool)>;

/// Why a request about a pane that does not exist fails.
const NO_PANE: &str = "no such pane in this session daemon";

/// `reply` as one frame for any number of clients (`None`, logged, when it
/// cannot be framed).
fn framed(reply: &Reply) -> Option<Bytes> {
	reply
		.frame()
		.map_err(|error| tracing::warn!(%error, "cannot frame a daemon reply"))
		.ok()
}

/// Part a large checkpoint as slices of its one encoded screen. The bulk
/// limit covers the entire screen, regardless of how large an individual
/// image was on the live stream. Only the subsequent snapshot seals it.
fn checkpoint_body(
	frames: &mut Vec<SharedFrame>,
	pane: u64,
	screen: Bytes,
	frame_limit: usize,
	checkpoint_limit: usize,
) -> Option<Bytes> {
	if screen.len() > checkpoint_limit {
		return None;
	}
	if screen.len() <= frame_limit / 2 {
		return Some(screen);
	}
	let part = (frame_limit / 2).min(32 << 20);
	for start in (0..screen.len()).step_by(part) {
		let bytes = screen.slice(start..(start + part).min(screen.len()));
		frames.push(shared_frame(&Reply::CheckpointPart { pane, bytes }, frame_limit)?);
	}
	Some(Bytes::new())
}

/// A pre-credit window has no lossless live checkpoint. If even one frame
/// it needs can't be encoded or queued, disconnect the viewer before any
/// part of the group (including an otherwise valid reference) is sent.
fn send_unmetered_assets(
	tx: &Outbox,
	assets: &[Option<SharedFrame>],
	output: Option<&Option<SharedFrame>>,
) {
	let group = assets.iter().chain(output);
	if group.clone().any(Option::is_none) || tx.try_send_pane_batch(group.flatten(), 0).is_err() {
		tx.disconnect();
	}
}

/// The two encodings of one live delivery's receipt, shared across viewers.
/// Replay always retains the original frames, without per-viewer credit.
#[derive(Default)]
struct LiveReceipts {
	inline: OnceCell<Option<SharedFrame>>,
	after:  OnceCell<Option<SharedFrame>>,
}

impl LiveReceipts {
	/// Reserves the whole group before publishing its first frame. `prefix`
	/// holds any assets `reply` references; neither form splits their credit.
	fn send<'a>(
		&'a self,
		client: &mut Client,
		pane: u64,
		reply: &Reply,
		prefix: impl Iterator<Item = &'a SharedFrame> + Clone,
		plain: &'a SharedFrame,
		credit: u64,
	) -> bool {
		let (last, after) = if client.conn.version >= wire::OUTPUT_CREDIT_LEVEL
			&& matches!(reply, Reply::Output { .. })
		{
			let encoded = self.inline.get_or_init(|| {
				shared_frame(&reply.with_output_credit(credit)?, wire::MAX_FRAME + size_of::<u32>())
			});
			let Some(output) = encoded else { return false };
			(output, None)
		} else {
			let Some(receipt) = self.after.get_or_init(|| pane_receipt(pane, credit)) else {
				return false;
			};
			(plain, Some(receipt))
		};
		client.send_pane_batch(pane, credit, prefix.chain([last]).chain(after))
	}
}

/// Blob `id` that pane `pane`'s screen holds or this machine's blob cache
/// keeps, else another pane's screen holds (its cache copy may still be on
/// its way to disk); none for a pane that is gone.
fn requested_blob(panes: &BTreeMap<u64, Pane>, pane: u64, id: &str) -> Option<Reply> {
	let RelayedBlob { id, mime, bytes } =
		panes.get(&pane)?.term.screen().find_blob(id).or_else(|| {
			panes.values().find_map(|other| {
				let blob = other.term.screen().surfaces().blob(id)?;
				Some(RelayedBlob {
					id:    id.to_owned(),
					mime:  blob.mime().to_owned(),
					bytes: blob.shared(),
				})
			})
		})?;
	Some(Reply::Blob { pane, id, mime, bytes: Bytes::from_owner(bytes) })
}

/// Accounts for both payload ownership and small frame descriptors.
fn pane_charge(frame: &SharedFrame) -> u64 {
	(frame.len().max(256) + 256) as u64
}

/// The ordered boundary after which the mirror can return its reservation.
fn pane_receipt(pane: u64, bytes: u64) -> Option<SharedFrame> {
	framed(&Reply::PaneReceipt { pane, bytes }).map(SharedFrame::from)
}

/// The frame shared among a pane's listeners and replay, if it fits `limit`.
fn shared_frame(reply: &Reply, limit: usize) -> Option<SharedFrame> {
	reply
		.shared_frame(limit)
		.map_err(|error| tracing::warn!(%error, "cannot frame a daemon reply"))
		.ok()
		.flatten()
}

/// Where paging a screen's scrollback starts ([`Reply::Synced`]'s
/// `lines`): just past its newest line, or 0 with none.
fn scrollback_end(screen: &stencil_term::Screen) -> u64 {
	if screen.history_len() == 0 {
		0
	} else {
		screen.lines_pushed()
	}
}

/// A random name for a daemon's run ([`Reply::Panes`]'s `epoch`), else
/// one from the clock and the process.
fn epoch() -> u64 {
	let mut bytes = [0; 8];
	if let Err(error) = getrandom::fill(&mut bytes) {
		tracing::warn!(%error, "no random daemon epoch; taking the clock's");
		let now = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.unwrap_or_default();
		return (now.as_secs() << 30) ^ u64::from(now.subsec_nanos()) ^ u64::from(std::process::id());
	}
	u64::from_le_bytes(bytes)
}

/// Queues `reply` on a client's writer; false if it left or fell behind.
fn queue(tx: &Outbox, reply: &Reply) -> bool {
	framed(reply).is_none_or(|frame| tx.send(frame).is_ok())
}

/// The signals that stop `tern daemon` ([`serve_process`]): the loop polls
/// their socket ([`stencil_os::signal`]) beside its wake socket, so it
/// notices at once and writes the state off the handler.
#[cfg(unix)]
const STOP_SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGHUP, libc::SIGINT];

/// Empties the wake socket.
#[cfg(unix)]
fn drain(mut poke: &UnixStream) {
	let mut buf = [0; 256];
	while matches!(poke.read(&mut buf), Ok(n) if n > 0) {}
}

#[cfg(test)]
mod tests;
