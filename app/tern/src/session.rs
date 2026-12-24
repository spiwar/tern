//! Tern's state: tabs of split panes.
//!
//! Each pane is a program on a
//! pseudoterminal, a web page (a browser block, [`Page`]), a file (a file
//! block, [`FileBlock`]), the machine's processes (a task-manager block,
//! [`ProcsBlock`]), a repository (a git block, [`GitBlock`]), a database (a
//! SQLite block, [`SqliteBlock`]), a Jupyter notebook (a notebook block,
//! [`NotebookBlock`]), a Markdown task file (a board block,
//! [`BoardBlock`]), a canvas of shapes and ink on its host (a canvas block,
//! [`CanvasBlock`]), its host's display (a screen block, [`ScreenBlock`]),
//! a process's sampled call stacks (a profile block, [`ProfileBlock`]),
//! the window's conversation with Carly (a Carly block, [`carly`]), a
//! plane of agents (a Workplane, [`workplane`]) or a plugin's Lua block,
//! which its host runs like a program ([`PluginPane`], [`plugin`]). A block
//! of some kinds has its tab to itself ([`fullscreen`]).
//!
//! The session owns every [`Pane`] (its [`Terminal`], what shell integration
//! reported — working directory, running and last command — and unseen
//! alerts) and every [`Tab`] (a split tree over pane ids, the focused pane,
//! zoom). Views never mutate it from background results: terminals queue
//! output on their reader threads and wake the window; [`Session::poll`]
//! parses it on the UI thread, answers the program's requests and turns its
//! events into state, alerts and toasts.
//!
//! Panes created before the window's wake exists (the first tab at boot)
//! start once [`Session::set_wake`] provides it.
//!
//! Tabs belong to named sessions ([`Space`], "session" in the UI); the tab
//! bar and next/previous tab only see the current one, and so does ⌘1–9
//! unless the side tabs number every session's
//! ([`Session::numbered_tabs`]); panes parked
//! out of every tab, their programs still running, wait in their session's
//! deck ([`park`]); a program pane moves to another window of this process
//! as a [`Handoff`] (`handoff`). Each pane is
//! a block: the login shell, or an agent command through it. In a window
//! the programs run in the session daemon ([`crate::daemon`]; `attach`
//! adopts what it kept and publishes changes), so they outlive the window;
//! headless sessions and a window without a daemon run them here.

#[cfg(native)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
	cell::RefCell,
	collections::{HashMap, VecDeque},
	num::NonZeroU32,
	path::{Path, PathBuf},
	sync::Arc,
	time::Duration,
};

use serde::{Deserialize, Serialize};
use stencil_kit::{
	ToastLevel,
	browser::{Page, Tabs},
};
use stencil_term::{
	ClipboardTarget, Event, PermissionAnswer, ProgressState, PromptBar, PromptStyle, Sight,
	SurfaceClock, Terminal,
	status::{Record, Records, State, Update},
};
#[cfg(native)]
use stencil_term::{ShellIntegration, SpawnOptions};
use stencil_thread::Wake;
#[cfg(desktop)]
use tern_plugins::clock::Clock;
use tern_surface::Chat;
use web_time::{Instant, SystemTime, UNIX_EPOCH};

use crate::{
	attention::{self, AttentionState},
	daemon::looks::Looks,
	layout::{self, Axis, Dir, Floor, Node, Place, Placement},
	limits::{Limits, Room, TabLimits},
	plugins::TurnEnd,
	profile, program,
	settings::{
		AgentPlacement, BlockKind, CrossSessionClick, DEFAULT_FONT, Headings, Layout, MarkdownColors,
		PaneHeaders, Permission, Settings, SplitDir, TabDir, TabOrientation, ThemePref,
	},
	view::services::{Capability, CapabilityBus},
};

/// The room for tab resource limits a headless session offers on any
/// machine ([`Session::limits_room`]).
const HEADLESS_ROOM: Room = Room { cpus: 8, memory_mib: 32 * 1024 };

/// A command running at least this long is announced when it finishes
/// while its pane is out of sight.
const LONG_COMMAND: Duration = Duration::from_secs(5);
/// How soon a window polls again while a pane's output waits
/// ([`Session::backlogged`]), drawing or not: a window drawing polls each
/// frame meanwhile, so this paces the panes it gets no frames for (a
/// window out of sight), whose jobs wake it only as their output starts
/// and ends.
#[cfg(native)]
const BACKLOG_POLL: Duration = Duration::from_millis(250);
/// How far one keyboard resize step moves a divider (fraction of the
/// split's area).
pub const RESIZE_STEP: f32 = 0.05;
/// The least room automatic placement leaves a pane ([`Node::placement`]),
/// in px at the default font: 800px wide, about an omp chat's Reader
/// column and its padding (`--rd-measure`, omp-chat-reader.css), and
/// 300px tall.
const ROOM: stencil_math::Size = stencil_math::Size::new(800.0, 300.0);

/// How far to move a pane's view through its scrollback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scroll {
	/// Lines (positive: back into history).
	Lines(i32),
	/// Pages of the screen's height less a line (positive: back).
	Pages(i32),
	/// The oldest line.
	Top,
	/// The live screen.
	Bottom,
}

/// Where a new block that would open beside the focused pane, or a new tab,
/// lands ([`Session::landing`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Landing {
	/// Beside the focused pane, as its command says.
	#[default]
	Beside,
	/// In a tab of its own, after the last tab (as the tab bar's + adds them).
	Tab,
	/// On this side of the focused pane, half and half.
	Edge(Dir),
	/// Over the focused pane: a picture in picture, or, a block on a
	/// Workplane having focus, a tile off its sheet ([`Session::open_pip`]).
	Over,
}

/// What a pane the window's plugins open runs (`cx.layout`'s `launch`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Launch {
	/// Where it starts (`None`: where a new tab or split would).
	pub cwd:     Option<PathBuf>,
	/// The command line its login shell runs (`None`: the shell).
	pub command: Option<String>,
	/// The plugin block it runs instead (`command` then goes unused).
	pub block:   Option<PluginBlock>,
}

/// Everything Tern shows.
pub struct Session {
	/// Named sessions, in the order the switcher lists them (never empty).
	pub spaces:            Vec<Space>,
	/// The current space's id.
	pub space:             u64,
	/// Open tabs of every space (may be empty: the panel shows the empty
	/// state).
	pub tabs:              Vec<Tab>,
	/// Where the window is and where it was.
	pub nav:               Nav,
	/// Every pane of every tab.
	pub panes:             Vec<Pane>,
	/// Last measured tab area in logical pixels, for automatic placement;
	/// square until the view first lays out.
	pub(crate) stage_size: stencil_math::Size,
	/// Preferences.
	pub settings:          Settings,
	/// omp's themes and its choice among them ([`Self::theme`]).
	pub themes:            crate::themes::Themes,
	/// What the session queued for the view ([`Outbox`]).
	pub out:               Outbox,
	/// [`Settings::notification_filters`], parsed.
	filters:               NotificationFilters,
	/// This machine's daemon as the window knows it ([`LocalDaemon`]).
	#[cfg(native)]
	pub daemon:            LocalDaemon,
	/// The window has key focus.
	pub window_focused:    bool,
	/// The window shows on screen: not minimized, covered by other windows,
	/// on another Space or hidden with its app ([`Self::set_window_shown`]).
	/// Out of sight it draws and shows no pane.
	window_shown:          bool,
	/// The window draws a split tab one pane at a time, the focused one, as
	/// a zoom would (the phone shell; `view::stage::sync` says so): what
	/// [`Self::drawn`] counts as in sight.
	pub solo:              bool,
	/// How every screen looks and behaves, as told to the daemons ([`Looks`]).
	looks:                 Looks,
	/// The built-in lenses every screen here runs, with the ones turned off
	/// as told to the daemons ([`Settings::lenses_disabled`], applied by
	/// [`Self::apply_lenses`]).
	lenses:                tern_lens::Registry,
	/// The prompt engine of the panes whose programs run in this process.
	prompts:               prompt::Prompts,
	/// Bumped on every change views render.
	pub version:           u64,
	/// Settings stay in memory (headless sessions).
	ephemeral:             bool,
	/// The window saves of this process ([`crate::settings::publish`]) its
	/// settings include: those up to its own last save or the last it took
	/// on ([`Self::follow_saved`]).
	saves_seen:            u64,
	/// The private home an ephemeral session's programs run in, removed
	/// with the session ([`stencil_login::home`], [`home_dir`],
	/// [`scratch_dir`]).
	#[cfg(unix)]
	private_home:          Option<Arc<stencil_login::home::Home>>,
	/// The window key this window attaches to its hosts' daemons as
	/// (empty: the first window; [`Self::set_window_key`]).
	window_key:            String,
	/// The live audio calls this window hosts for programs on other
	/// machines ([`crate::live_audio`]).
	#[cfg(desktop)]
	live:                  crate::live_audio::LiveAudio,
	/// The machines the spaces run on, this one first ([`hosts`]): each
	/// with its daemon client and id block.
	hosts:                 Vec<hosts::Host>,
	/// How background work wakes the window ([`Wakes`]).
	wakes:                 Wakes,
	/// Where this window started: where tabs start when no pane has a
	/// directory to inherit and no start folder is set ([`Self::local_home`]).
	home:                  PathBuf,
	/// The pane of the tab [`Self::new`] opened, until this machine's daemon
	/// replaces it ([`Self::launch_in`]).
	fresh:                 Option<u64>,
	/// What the launch asked to show ([`Self::launch_in`]): directories and
	/// the commands to run there (`None`: a new tab's block), for this
	/// machine's daemon to give tabs when it replaces the fresh one.
	launch:                Vec<(PathBuf, Option<String>)>,
	/// State of the random space-name generator (fixed for ephemeral
	/// sessions, so headless runs name spaces alike).
	names:                 u64,
	/// Redialling this machine's lost daemon, the window size the structure
	/// keeps, who else is attached to each host ([`attach`]).
	attached:              attach::Attached,
	/// What panes did out of sight, newest first ([`crate::inbox`]).
	pub inbox:             crate::inbox::Inbox,
	/// Panes waiting on you drawn over the active tab, front first
	/// ([`summon`]): this window's alone, never saved.
	summoned:              Vec<u64>,
	/// The next render plays the power-off over the window's last frame
	/// ([`crate::view::power_off`]): the current session closed, or the
	/// daemon went away.
	pub power_off:         bool,
	/// Origin of the surface clock; `None` (ephemeral sessions) keeps it
	/// at 0 so headless runs stay deterministic.
	clock_origin:          Option<Instant>,
	/// The branch and changes of the visible panes' directories
	/// ([`crate::gitinfo`]).
	pub git:               crate::gitinfo::GitInfo,
	/// File watches of the repositories git views show on this machine
	/// ([`crate::gitwatch`]).
	#[cfg(native)]
	pub gitwatch:          crate::gitwatch::Watches,
	/// Local command completions waiting to refresh open repositories.
	#[cfg(native)]
	command_refresh:       git::CommandRefresh,
	/// Keeping checkouts' default branches fast-forwarded
	/// ([`fastforward`]).
	#[cfg(desktop)]
	fast_forward:          fastforward::FastForward,
	/// The pull requests of the branches the visible omp chats work on
	/// ([`crate::pulls`]).
	pub pulls:             crate::pulls::Pulls,
	/// The Files pane's roots, engines and history ([`crate::filetree`]).
	pub files:             crate::filetree::Files,
	/// Reviews' comments and reviewed files per repository
	/// ([`crate::reviews`]).
	pub reviews:           crate::reviews::Reviews,
	/// The repositories git blocks and the Files pane's git tabs show
	/// ([`git`]).
	pub repos:             stencil_git::repos::Repos,
	/// The ACP agents this machine can open chats with ([`crate::agents`]).
	#[cfg(desktop)]
	pub agents:            crate::agents::Agents,
	/// Bumped when Tern itself may have made or removed a checkout (a
	/// local command finished, a clone or init completed), so answers
	/// cached per directory ([`crate::view::git::focused_root`]) are dropped.
	checkout_epoch:        u64,
	/// The window's plugins as the session feeds them ([`PluginState`]).
	pub plugin:            PluginState,
	/// This machine's home directory ([`home_dir`]) as the environment
	/// named it when the session started: [`Self::place`] names every
	/// shown pane's directory against it each frame, and reading the
	/// environment takes its lock. Nothing changes it under a running
	/// session (what sets `HOME` does so before one starts).
	user_home:             PathBuf,
}

/// What pane `id`'s omp chat shows in its composer bar beside its directory
/// ([`tern_surface::Tags`], [`Session::chat_tags`]).
#[derive(Clone, Debug, Default)]
pub struct ChatTags {
	/// The named omp profile the program runs under
	/// ([`Session::omp_profile`]); empty for the default one.
	pub profile: String,
	/// The branch's pull request ([`Session::pull_of`]).
	pub pull:    Option<crate::pulls::Pull>,
	/// The pane's checkout ([`Session::shows_checkout`]).
	pub git:     Option<tern_surface::Checkout>,
}

/// Where the window is and where it was: the active tab, what each space
/// and the user showed last, closed tabs to reopen, and where blocks land.
pub struct Nav {
	/// The active tab's index; [`Self::tab`] is `None` when it is out of
	/// range or belongs to another space.
	pub active:   usize,
	/// The tab each space showed last (space id → tab id).
	recent:       HashMap<u64, u64>,
	/// The last terminal directory in each space, kept when its tabs close.
	last_dirs:    HashMap<u64, PathBuf>,
	/// The spaces this window showed, least recently first, each once: the
	/// window goes back to the last of them when the space it shows ends
	/// ([`Self::came_from`]).
	visited:      Vec<u64>,
	/// The tab shown at the last change (tab id), for
	/// [`Self::show_previous_tab`].
	shown_tab:    Option<u64>,
	/// Typing in the shown tab's focused terminal goes to its other shown
	/// terminals too ([`Session::toggle_broadcast`]); showing another tab
	/// ends it.
	broadcast:    bool,
	/// The tab shown before it (tab id).
	previous_tab: Option<u64>,
	/// The panes focused, least recently first (the focused one last):
	/// [`Self::focus_dir`] goes back to the one focus came from.
	focused:      Vec<u64>,
	/// The tabs the user closed, oldest first, to reopen ([`closed`]).
	closed:       Vec<ClosedTab>,
	/// Blocks opened over a pane ([`file::Where::Over`]), each with the
	/// parked pane that goes back into its slot when it closes
	/// ([`Self::open_over`]).
	covers:       Vec<(u64, u64)>,
	/// The glimpse a tab showed at the last [`Self::touch`], to end it
	/// should its tab go without it ([`Self::settle_glimpse`]).
	glimpsed:     Option<u64>,
	/// Where a new block that would split the focused pane, or a new tab,
	/// lands instead: the New tab button and its block strip run a command
	/// with it set (`view::addstrip::open_block`), for a tab of its own after
	/// the last, a pane's side the block was dropped on or the sheet of a
	/// Workplane it was dropped on. Blocks that open later (after a dialog
	/// or a host's answer) still open beside.
	pub landing:  Landing,
	/// The chooser block whose choice is opening: the next block placed
	/// while it has focus takes its place ([`Self::take_choice`]).
	choosing:     Option<u64>,
}

/// This machine's daemon as the window knows it: starting, silent, stale,
/// deferred or stopped, its build and level, and the routes the window runs
/// for it.
#[cfg(native)]
pub struct LocalDaemon {
	/// The owning view consumes relayed opens ([`Self::enable_open_routes`]).
	open_routes:    bool,
	/// Where control lines this machine's daemon relayed go, for the window
	/// to run (the control source [`Self::enable_control_routes`] made);
	/// `None` until the owning view runs them.
	control_calls:  Option<flume::Sender<stencil_harness::control::Request>>,
	/// The owning view starts Tern again when a restart asks
	/// ([`Self::enable_relaunch`]).
	relaunches:     bool,
	/// This machine's daemon said it stops for its user: it is not
	/// redialled when it goes, until the window attaches to one again.
	stopped:        bool,
	/// Connection workers report here.
	attempts:       hosts::Attempts,
	/// Remote hosts to reconnect to once the wake exists (a relaunch).
	restore:        Option<hosts::Restore>,
	/// Boot's handshake may finish before the first window has a wake.
	starting:       Option<stencil_thread::Later>,
	/// This machine's daemon is an older build the user has not yet chosen
	/// to replace or keep ([`Session::replace_daemon`],
	/// [`Session::keep_stale_daemon`]); this machine's panes wait for the
	/// answer.
	pub stale:      Option<crate::daemon::client::Stale>,
	/// The build of this machine's attached daemon, as its welcome said
	/// (`None`: a development build; [`Session::daemon_outdated`]).
	build:          Option<String>,
	/// The protocol level of this machine's attached daemon, from its
	/// welcome (0 until attached; [`Session::daemon_outdated`]).
	version:        u32,
	/// This machine's attached daemon process holds another code identity
	/// than this window, as it was when it attached
	/// ([`Session::daemon_other_identity`]).
	#[cfg(target_os = "macos")]
	stale_identity: bool,
	/// This machine's daemon is not asked for until
	/// [`Session::resume_daemon`] ([`Session::defer_daemon`]); this machine's
	/// panes wait for it.
	deferred:       bool,
	/// Where `tern open` in the panes this process runs reaches the window
	/// (started with the first of them).
	opens:          Option<crate::daemon::open::Listener>,
}

#[cfg(native)]
impl LocalDaemon {
	/// Whether this machine's panes wait on it: an older build awaits the
	/// user's answer ([`Session::replace_daemon`]), or it is not asked for
	/// yet ([`Session::defer_daemon`]).
	const fn holds_panes(&self) -> bool {
		self.stale.is_some() || self.deferred
	}

	/// Takes in what its welcome through `client` said: its build and
	/// protocol level, and (macOS) whether its process holds another code
	/// identity than this window. Attached, it is redialled again once it
	/// goes, whatever it said before.
	fn attached(
		&mut self,
		build: Option<String>,
		version: u32,
		client: &crate::daemon::client::Client,
	) {
		self.build = build;
		self.version = version;
		#[cfg(target_os = "macos")]
		{
			self.stale_identity = crate::commit().is_some() && client.runs_other_identity();
		}
		#[cfg(not(target_os = "macos"))]
		let _ = client;
		self.stopped = false;
	}

	/// Whether it speaks an older protocol level than this window, or is
	/// another packaged build than this packaged window's.
	fn older(&self) -> bool {
		use crate::daemon::wire;
		match self.version.cmp(&wire::VERSION) {
			std::cmp::Ordering::Less => true,
			std::cmp::Ordering::Equal => {
				crate::commit().is_some_and(|own| self.build.as_deref() != Some(own))
			},
			std::cmp::Ordering::Greater => false,
		}
	}

	/// Whether it speaks no newer protocol level than this window:
	/// restarting a newer one would downgrade it.
	const fn not_newer(&self) -> bool {
		self.version <= crate::daemon::wire::VERSION
	}

	/// Whether restarting it makes it this build in place, its programs
	/// running on
	/// ([`client::upgrades_in_place`](crate::daemon::client::upgrades_in_place)).
	const fn upgrades_in_place(&self) -> bool {
		crate::daemon::client::upgrades_in_place(self.version)
	}

	/// Whether restarting it passes its programs to a new daemon process of
	/// this build, running on
	/// ([`client::hands_on`](crate::daemon::client::hands_on)).
	#[cfg(target_os = "macos")]
	const fn hands_on(&self) -> bool {
		crate::daemon::client::hands_on(self.version)
	}

	/// Whether it tells its panes' processes and clients
	/// ([`crate::daemon::wire::PROCS_LEVEL`]).
	const fn lists_procs(&self) -> bool {
		self.version >= crate::daemon::wire::PROCS_LEVEL
	}

	/// The saved structure showed `shown` last: a restore of the remote
	/// hosts, when one is asked for, shows it again.
	fn restore_shown(&mut self, shown: Option<hosts::Shown>) {
		self.restore = self.restore.take().map(|_| hosts::Restore { shown });
	}

	/// Has the owning view take the opens it relays; false when it does
	/// already.
	const fn enable_open_routes(&mut self) -> bool {
		if self.open_routes {
			return false;
		}
		self.open_routes = true;
		true
	}

	/// Makes the window's control source for the control lines it relays:
	/// the lines arrive on the receiver returned. `None` when they flow
	/// already.
	#[cfg(desktop)]
	fn enable_control_routes(
		&mut self,
	) -> Option<flume::Receiver<stencil_harness::control::Request>> {
		if self.control_calls.is_some() {
			return None;
		}
		let (calls, lines) = flume::unbounded();
		self.control_calls = Some(calls);
		Some(lines)
	}

	/// Has the window start Tern again when a restart it relays asks;
	/// false when it does already.
	#[cfg(desktop)]
	const fn enable_relaunch(&mut self) -> bool {
		if self.relaunches {
			return false;
		}
		self.relaunches = true;
		true
	}

	/// The `tern open` requests the panes this process runs made since the
	/// last call.
	fn take_opens(&self) -> Vec<crate::daemon::open::Incoming> {
		self
			.opens
			.as_ref()
			.map_or_default(crate::daemon::open::Listener::take)
	}
}

/// Most answers to plugin messages kept for calls that no longer wait for
/// them (timed out, [`PluginState::message_answers`]); the oldest go first.
pub const MESSAGE_ANSWERS_MAX: usize = 64;

/// Keeps `answer` to plugin message `ticket` on host `host` in `answers`
/// until its call takes it, dropping the oldest beyond
/// [`MESSAGE_ANSWERS_MAX`].
pub fn keep_answer(
	answers: &mut Vec<(hosts::HostId, u64, Result<String, String>)>,
	host: hosts::HostId,
	ticket: u64,
	answer: Result<String, String>,
) {
	answers.push((host, ticket, answer));
	let over = answers.len().saturating_sub(MESSAGE_ANSWERS_MAX);
	answers.drain(..over);
}

/// The window's plugins as the session feeds them: events they have yet to
/// hear, their icons and catalog version, what waits for its block, and the
/// host halves run here.
pub struct PluginState {
	/// Current direct UI models and their accumulated browser images, keyed by
	/// tagged pane.
	ui_models:           std::collections::HashMap<u64, plugin::Replica>,
	/// Answers to directory capabilities asked of the daemon that owns the
	/// pane ([`crate::daemon::client::Client::cap_call`]): host, ticket,
	/// result; drained by `caps::window::poll`.
	pub cap_answers:     Vec<(hosts::HostId, u64, Result<String, String>)>,
	/// Answers of plugins' host halves to their window halves' messages
	/// (`cx.hosts:send`, [`crate::plugins::messages`]): host, ticket, what
	/// a `message` hook answered (JSON) or why none did; each taken by the
	/// call awaiting it.
	pub message_answers: Vec<(hosts::HostId, u64, Result<String, String>)>,
	/// What happened since the window's plugins last heard, oldest first
	/// ([`crate::plugins::poll`] drains it after the render).
	pub events:          Vec<crate::plugins::Event>,
	/// The focused pane the last [`crate::plugins::Event::Focus`] named.
	focus:               Option<u64>,
	/// The tabs zoomed as the last [`crate::plugins::Event::ZoomChanged`]s
	/// told.
	zoomed:              Vec<u64>,
	/// Bumped whenever a host's plugin catalog changes (the palette's block
	/// rows and the plugins' style sheets follow).
	pub version:         u64,
	/// The icons this window's plugins chose for programs
	/// (`tern.chrome.program_icon`: program key or command name, icon),
	/// first registered first; [`Self::set_plugin_icons`] keeps it.
	pub icons:           Vec<(String, tern_icons::Icon)>,
	/// Lens views that arrived before their block ([`plugin`]), retried
	/// on every poll for a while.
	pending_views:       Vec<plugin::PendingView>,
	/// Canvas envelopes waiting for their pane's terminal transport.
	pending_canvas:      Vec<(u64, Vec<u8>)>,
	/// The window's resolved locale, also for hosts that attach later.
	locale:              stencil_i18n::Locale,
	/// The host halves of this machine's plugins, run here while no daemon
	/// runs this machine's panes (started with the first pane that runs
	/// here).
	#[cfg(desktop)]
	local:               Option<plugin::Local>,
	/// What the timers of those host halves read: real time, or in an
	/// ephemeral (headless) session its virtual time, which its frames move
	/// ([`Self::tick_plugin_clock`]).
	#[cfg(desktop)]
	clock:               Clock,
}

/// How background work wakes the window.
struct Wakes {
	/// Session delivery for terminal output, or a standalone caller's wake.
	wake:         Wake,
	/// The window has installed its wake and may start programs.
	ready:        bool,
	/// Window consumers receive their own results; standalone sessions poll
	/// directly.
	bus:          Option<CapabilityBus>,
	/// A wake to poll after [`BACKLOG_POLL`] is on its way
	/// ([`Session::poll_backlog_later`]).
	#[cfg(native)]
	backlog_poll: Arc<AtomicBool>,
}

impl Wakes {
	/// Routes a new connection, including any results received before attach.
	fn connect(&self, client: &crate::daemon::client::Client) {
		if let Some(bus) = &self.bus {
			client.set_bus(bus.clone());
		} else {
			client.set_wake(self.wake.clone());
		}
	}

	/// A session update handed work to another consumer.
	#[cfg(native)]
	fn publish(&self, capability: Capability) {
		if let Some(bus) = &self.bus {
			bus.publish(capability);
		} else {
			self.wake.wake();
		}
	}
}

impl Session {
	/// A session with one tab starting in `dir` (its shell starts with
	/// [`Self::set_wake`]). `ephemeral`: never save settings.
	pub fn new(settings: Settings, dir: PathBuf, ephemeral: bool) -> Self {
		let _span = tracing::debug_span!("session_create", ephemeral).entered();
		tracing::info!(ephemeral, "session started");
		// Current before anything asks for the home or builds the
		// environment programs start from.
		#[cfg(unix)]
		let home = if ephemeral {
			match stencil_login::home::Home::new() {
				Ok(home) => {
					let home = Arc::new(home);
					stencil_login::home::enter(&home);
					Some(home)
				},
				Err(error) => {
					tracing::warn!(%error, "cannot make the private home");
					None
				},
			}
		} else {
			None
		};
		let native_surfaces = settings.native_surfaces;
		let command_lenses = settings.command_lenses;
		let native_completion = settings.native_completion;
		let no_tray = !settings.agents_tray;
		let keep_commands = settings.command_blocks;
		let fold_lines = NonZeroU32::new(settings.fold_output_lines);
		let scrollback = settings.scrollback_lines;
		let native_prompt = settings.native_prompt;
		let lenses = tern_lens::Registry::new(&settings.lenses_disabled);
		let prompt_config = settings.prompt_config();
		let names = if ephemeral {
			NAME_SEED
		} else {
			SystemTime::now()
				.duration_since(UNIX_EPOCH)
				.map_or(NAME_SEED, |d| d.as_nanos().try_into().unwrap_or(NAME_SEED))
		};
		let repos = git::repos(&settings.git, ephemeral);
		let themes = if ephemeral {
			crate::themes::Themes::builtin()
		} else {
			crate::themes::Themes::load(&settings.omp_dir)
		};
		let mut session = Self {
			spaces: vec![Space {
				id:        1,
				name:      String::from(DEFAULT_SPACE),
				key:       webdata::space_key(),
				locked:    false,
				protected: Vec::new(),
				folded:    false,
				note:      None,
				park:      Park::default(),
			}],
			space: 1,
			tabs: Vec::new(),
			nav: Nav {
				active:       0,
				recent:       HashMap::new(),
				last_dirs:    HashMap::new(),
				visited:      Vec::new(),
				shown_tab:    None,
				broadcast:    false,
				previous_tab: None,
				focused:      Vec::new(),
				closed:       Vec::new(),
				covers:       Vec::new(),
				glimpsed:     None,
				landing:      Landing::Beside,
				choosing:     None,
			},
			panes: Vec::new(),
			stage_size: stencil_math::Size::new(1.0, 1.0),
			settings,
			themes,
			out: Outbox {
				toasts: Vec::new(),
				commit_toasts: Vec::new(),
				clipboard: None,
				primary: None,
				copy_asks: Vec::new(),
				completions: Vec::new(),
				browser_calls: Vec::new(),
				#[cfg(native)]
				relayed_opens: Vec::new(),
				#[cfg(native)]
				relaunch: false,
				#[cfg(native)]
				quit: false,
				#[cfg(native)]
				shows: Vec::new(),
				auto_updates: Vec::new(),
				#[cfg(native)]
				canvas_actions: Vec::new(),
				plugin_effects: Vec::new(),
				window_reload: None,
				named_media: Vec::new(),
				reattached: Vec::new(),
			},
			filters: NotificationFilters::default(),
			#[cfg(native)]
			daemon: LocalDaemon {
				open_routes: false,
				control_calls: None,
				relaunches: false,
				stopped: false,
				attempts: hosts::Attempts::default(),
				restore: None,
				starting: None,
				stale: None,
				build: None,
				version: 0,
				#[cfg(target_os = "macos")]
				stale_identity: false,
				deferred: false,
				opens: None,
			},
			window_focused: true,
			window_shown: true,
			solo: false,
			looks: Looks {
				theme: stencil_term::Theme::default(),
				scrollback,
				native_prompt,
				prompt: prompt_config,
				preview: None,
				surfaces: stencil_term::SurfaceEnv {
					enabled: native_surfaces,
					dark: true,
					reduce_motion: false,
					// The system's clock, read once; headless runs keep 24-hour so
					// they stay deterministic.
					hour12: !ephemeral && stencil_platform::hour12().unwrap_or(false),
					lenses: command_lenses,
					complete: native_completion,
					fold_lines,
					no_tray,
					keep_commands,
				},
			},
			lenses: lenses.clone(),
			prompts: prompt::Prompts::default(),
			version: 0,
			ephemeral,
			saves_seen: crate::settings::saves(),
			#[cfg(unix)]
			private_home: home,
			window_key: String::new(),
			#[cfg(desktop)]
			live: crate::live_audio::LiveAudio::default(),
			hosts: vec![hosts::Host::local(2, lenses)],
			wakes: Wakes {
				wake: Wake::Noop,
				ready: false,
				bus: None,
				#[cfg(native)]
				backlog_poll: Arc::default(),
			},
			home: dir,
			fresh: None,
			launch: Vec::new(),
			names,
			attached: attach::Attached::default(),
			inbox: crate::inbox::Inbox::new(!ephemeral),
			summoned: Vec::new(),
			power_off: false,
			clock_origin: (!ephemeral).then(Instant::now),
			git: crate::gitinfo::GitInfo::default(),
			#[cfg(native)]
			gitwatch: crate::gitwatch::Watches::default(),
			#[cfg(native)]
			command_refresh: git::CommandRefresh::default(),
			#[cfg(desktop)]
			fast_forward: fastforward::FastForward::default(),
			pulls: crate::pulls::Pulls::default(),
			files: crate::filetree::Files::new(ephemeral),
			reviews: crate::reviews::Reviews::new(if ephemeral {
				None
			} else {
				crate::settings::config_dir().map(|dir| dir.join("reviews"))
			}),
			repos,
			#[cfg(desktop)]
			agents: crate::agents::Agents::default(),
			checkout_epoch: 0,
			plugin: PluginState {
				ui_models:             Default::default(),
				cap_answers:           Vec::new(),
				message_answers:       Vec::new(),
				events:                Vec::new(),
				focus:                 None,
				zoomed:                Vec::new(),
				version:               0,
				icons:                 Vec::new(),
				pending_views:         Vec::new(),
				pending_canvas:        Vec::new(),
				locale:                stencil_i18n::active_locale(),
				#[cfg(desktop)]
				local:                 None,
				#[cfg(desktop)]
				clock:                 if ephemeral {
					Clock::manual()
				} else {
					Clock::default()
				},
			},
			user_home: home_dir(),
		};
		session.new_tab();
		session.fresh = session.focus_id();
		session
	}

	/// An ephemeral session whose single program is driven by its embedder.
	#[cfg(wasm)]
	pub fn embedded(
		mut settings: Settings,
		screen: stencil_term::Screen,
		link: impl stencil_term::Link + 'static,
		inbox: &stencil_term::Inbox,
	) -> Self {
		settings.native_surfaces = true;
		settings.new_blocks = Default::default();
		let mut session = Self::new(settings, home_dir(), true);
		session.fresh = None;
		session.replace_embedded_screen(screen, link, inbox);
		session
	}

	/// Replaces the embedded program and its screen without changing the layout.
	#[cfg(wasm)]
	pub fn replace_embedded_screen(
		&mut self,
		mut screen: stencil_term::Screen,
		link: impl stencil_term::Link + 'static,
		inbox: &stencil_term::Inbox,
	) {
		screen.set_theme(self.looks.theme);
		screen.set_surface_env(self.looks.surfaces);
		let id = self.focus_id().expect("the embedded program's pane");
		let cwd = self.home.clone();
		let pane = self.pane_mut(id).expect("the embedded program's pane");
		*pane =
			Pane { term: Some(Terminal::remote(screen, link, inbox)), ..Pane::new(id, cwd, None) };
		self.touch();
	}

	/// Shows what the launch asked for: a tab in `cwd` running `command`
	/// (`None`: what [`Settings::new_blocks`] says) — a path argument, the
	/// folder a file manager started Tern in, `-e COMMAND`, a folder the
	/// system opened with Tern.
	///
	/// While the window launches, the fresh tab [`Self::new`] opened takes
	/// the first of them, so the launch shows one tab, not that and another
	/// (later ones open tabs beside it); should this machine's daemon
	/// replace it with the sessions it kept, their tabs open among them.
	/// Afterwards it opens a tab.
	pub fn launch_in(&mut self, cwd: PathBuf, command: Option<String>) {
		let fresh = self.fresh.and_then(|id| {
			self
				.panes
				.iter_mut()
				.find(|p| p.id == id && p.term.is_none() && p.exited.is_none() && p.error.is_none())
		});
		let mut chooser = None;
		match fresh {
			Some(pane) if self.launch.is_empty() => {
				pane.dir.path.clone_from(&cwd);
				if command.is_some() {
					if pane.is_chooser() {
						chooser = Some(pane.id);
					} else {
						pane.agent.command.clone_from(&command);
					}
				}
			},
			Some(_) => {
				self.switch_host(hosts::LOCAL);
				self.open_launch(self.space, cwd.clone(), command.clone());
			},
			None => {
				// The folder is this machine's: a remote host shown takes no tab of
				// it.
				self.switch_host(hosts::LOCAL);
				return self.open_launch(self.space, cwd, command);
			},
		}
		// A command names its block: the chooser the fresh tab opened (new
		// tabs ask) gives its place to it, the fresh tab's now.
		if let Some(old) = chooser {
			let new = self.add_block(cwd.clone(), command.clone(), None);
			self.swap_pane(old, new);
			self.fresh = Some(new);
		}
		self.launch.push((cwd, command));
		// Asked for here, the fresh tab waits for no remote session.
		#[cfg(native)]
		self.settle_launch_wait();
	}

	/// Whether the window has installed its wake.
	#[cfg(native)]
	pub(crate) const fn wake_ready(&self) -> bool {
		self.wakes.ready
	}

	/// Connects the session and existing clients before the window starts panes.
	pub(crate) fn set_bus(&mut self, bus: CapabilityBus) {
		self.wakes.wake = bus.waker(Capability::Session);
		self.repos.set_wake(bus.waker(Capability::Git));
		self.wakes.bus = Some(bus);
		for client in self.clients() {
			self.wakes.connect(client);
		}
	}

	/// Starts every waiting pane. Without a window bus, all results wake
	/// the standalone session's caller through `wake`.
	pub fn set_wake(&mut self, wake: Wake) {
		if self.wakes.bus.is_none() {
			self.wakes.wake = wake;
			for client in self.clients() {
				self.wakes.connect(client);
			}
			self.repos.set_wake(self.wakes.wake.clone());
		}
		#[cfg(native)]
		{
			if let Some(starting) = self.daemon.starting.take() {
				starting.set(self.waker());
			}
			let git_wake = self.waker_for(Capability::Git);
			self.git.start(git_wake.clone());
			// Headless sessions ask GitHub nothing, so their output does not
			// depend on this machine's `gh`.
			#[cfg(desktop)]
			if !self.ephemeral {
				self.pulls.start(git_wake);
			}
		}
		self.themes.watch(self.wakes.wake.clone());
		// Headless sessions list no agents, so their output does not depend
		// on this machine.
		#[cfg(desktop)]
		if !self.ephemeral {
			self
				.agents
				.start(self.wakes.wake.clone(), &self.settings.agents);
		}
		self.wakes.ready = true;
		#[cfg(native)]
		self.settle_daemon();
		#[cfg(wasm)]
		self.start_waiting();
	}

	/// Starts every program pane that has not started yet. One whose daemon
	/// runs it, its screen still to come, is no such pane: starting it would
	/// end its program there. It waits for its screen
	/// ([`Session::restore_screens`]), or starts here should the daemon
	/// say it runs it no more ([`Session::start_gone`]). So does one whose
	/// daemon went away and is being redialled ([`Session::redialling`]): it
	/// may run there still. It shows the loss meanwhile, and ↵ starts it here.
	fn start_waiting(&mut self) {
		let waiting: Vec<u64> = self
			.panes
			.iter()
			.filter(|p| p.term.is_none() && p.body.is_program() && p.alive())
			.map(|p| p.id)
			.collect();
		for id in waiting {
			if self.screen_due(id) {
				self.attached.deferred.insert(id);
			} else if self.redialling(id) {
				self.attached.deferred.insert(id);
				if let Some(pane) = self.pane_mut(id) {
					pane.error = Some(
						stencil_i18n::tr!("cli.session_attach.the_session_daemon_stopped").into_owned(),
					);
				}
			} else {
				self.start(id);
			}
		}
	}

	/// iOS, where no daemon runs on the device: the remote hosts the last
	/// launch used reconnect once the wake exists ([`Self::set_wake`]), the
	/// first of them shown.
	#[cfg(not(hosts))]
	pub fn remote_only(&mut self) {
		self.daemon.restore.get_or_insert_default();
	}

	/// A fresh id on the current space's host.
	fn id(&mut self) -> u64 {
		self.id_on(self.current_host())
	}

	/// Takes `icons` as the window plugins' program icons
	/// ([`Self::plugin_icons`]); a change redraws the views that show
	/// programs' icons.
	pub fn set_plugin_icons(&mut self, icons: Vec<(String, tern_icons::Icon)>) {
		if self.plugin.icons != icons {
			self.plugin.icons = icons;
			self.touch();
		}
	}

	/// The icon a plugin (`tern.chrome.program_icon`) or the
	/// `program_icons` setting chose for pane `pane`'s program `program`
	/// over its own ([`crate::program::chosen_icon`]).
	pub fn program_icon(
		&self,
		pane: &Pane,
		program: crate::program::Program,
	) -> Option<tern_icons::Icon> {
		if self.plugin.icons.is_empty() && self.settings.program_icons.is_empty() {
			return None;
		}
		crate::program::chosen_icon(
			&self.plugin.icons,
			&self.settings.program_icons,
			program,
			pane.command_word(),
		)
	}

	/// Marks a change for the views and notes a newly shown tab (and the
	/// space its host shows).
	fn touch(&mut self) {
		self.settle_glimpse();
		self.settle_summons();
		#[cfg(debug_assertions)]
		{
			self.check_pips();
			self.check_fullscreen();
			self.check_workplanes();
		}
		self.version += 1;
		self.note_host_space();
		// Capture the directory before updating focus and space history.
		if self.plugin.focus != self.tab().map(|tab| tab.focus) {
			self.remember_terminal();
		}
		let panes = &self.panes;
		self
			.inbox
			.retain_panes(|id| panes.iter().any(|p| p.id == id));
		for space in &mut self.spaces {
			space.park.retain(|id| panes.iter().any(|p| p.id == id));
		}
		self
			.nav
			.focused
			.retain(|&id| panes.iter().any(|p| p.id == id));
		if let Some(focus) = self.tab().map(|t| t.focus)
			&& self.nav.focused.last() != Some(&focus)
		{
			self.nav.focused.retain(|&id| id != focus);
			self.nav.focused.push(focus);
		}
		let shown = self.tab().map(|t| t.id);
		if shown != self.nav.shown_tab {
			self.nav.broadcast = false;
			if self.nav.shown_tab.is_some() {
				self.nav.previous_tab = self.nav.shown_tab;
			}
			self.nav.shown_tab = shown;
		}
		let spaces = &self.spaces;
		self
			.nav
			.last_dirs
			.retain(|id, _| spaces.iter().any(|s| s.id == *id));
		self
			.nav
			.visited
			.retain(|id| spaces.iter().any(|s| s.id == *id));
		if self.nav.visited.last() != Some(&self.space) {
			let space = self.space;
			self.nav.visited.retain(|&id| id != space);
			self.nav.visited.push(space);
		}
		let focus = self.tab().map(|t| (t.focus, t.id));
		if focus.map(|(pane, _)| pane) != self.plugin.focus {
			self.plugin.focus = focus.map(|(pane, _)| pane);
			if let Some((pane, tab)) = focus {
				self
					.plugin
					.events
					.push(crate::plugins::Event::Focus { pane, tab });
			}
		}
		self.note_zoom();
	}

	/// Tells the plugins of every tab whose zoom turned on or off since they
	/// last heard; a tab that closed zoomed sends nothing (`tab_closed` does).
	fn note_zoom(&mut self) {
		let Self { tabs, plugin, wakes, .. } = self;
		let PluginState { zoomed, events, .. } = plugin;
		let heard = events.len();
		zoomed.retain(|&id| {
			let Some(tab) = tabs.iter().find(|t| t.id == id) else {
				return false;
			};
			if !tab.zoomed {
				events.push(crate::plugins::Event::ZoomChanged { tab: id, zoomed: false });
			}
			tab.zoomed
		});
		for tab in tabs.iter().filter(|t| t.zoomed) {
			if !zoomed.contains(&tab.id) {
				zoomed.push(tab.id);
				events.push(crate::plugins::Event::ZoomChanged { tab: tab.id, zoomed: true });
			}
		}
		// The plugins hear it in the delivery the session's wake runs.
		if events.len() > heard {
			wakes.wake.wake();
		}
	}

	// ------------------------------------------------------------- lookups

	/// The active tab (`None` when the current space has none).
	pub fn tab(&self) -> Option<&Tab> {
		self
			.tabs
			.get(self.nav.active)
			.filter(|t| t.space == self.space)
	}

	/// Whether the window draws pane `id`: the front summoned pane, or a
	/// block of the active tab ([`Tab::visible`]); where the window shows a
	/// split one pane at a time ([`Self::solo`]), only the focused leaf, the
	/// `PiPs` over it, what lies on its plane and the glimpse.
	fn drawn(&self, id: u64) -> bool {
		self.summoned.first() == Some(&id)
			|| self.tab().is_some_and(|tab| {
				let leaf = tab.leaf_of(id);
				tab.visible().contains(&id)
					&& (!self.solo
						|| leaf == tab.focused_leaf()
						|| tab.glimpse.is_some_and(|g| g.pane == id))
			})
	}

	/// The active tab, mutably.
	fn tab_mut(&mut self) -> Option<&mut Tab> {
		let space = self.space;
		self
			.tabs
			.get_mut(self.nav.active)
			.filter(|t| t.space == space)
	}

	/// Pane `id`.
	pub fn pane(&self, id: u64) -> Option<&Pane> {
		self.panes.iter().find(|p| p.id == id)
	}

	/// Pane `id`, mutably.
	pub fn pane_mut(&mut self, id: u64) -> Option<&mut Pane> {
		self.panes.iter_mut().find(|p| p.id == id)
	}

	/// The focused pane ([`Self::focus_id`]).
	pub fn focused(&self) -> Option<&Pane> {
		self.focus_id().and_then(|id| self.pane(id))
	}

	/// The focused pane id: the front summoned pane while one is up
	/// ([`summon`]), else the active tab's focused pane.
	pub fn focus_id(&self) -> Option<u64> {
		self
			.summoned
			.first()
			.copied()
			.or_else(|| self.tab().map(|t| t.focus))
	}

	/// The blocks the window draws: the active tab's ([`Tab::visible`]) and
	/// the front summoned pane over them.
	pub fn visible(&self) -> Vec<u64> {
		let mut out = self.tab().map_or_default(Tab::visible);
		out.extend(self.summoned.first());
		out
	}

	/// The git summary of pane `id`'s directory, when it is known and a
	/// git checkout this window reads.
	pub fn git_of(&self, id: u64) -> Option<&crate::gitinfo::Summary> {
		let pane = self.pane(id)?;
		let host = hosts::host_of(id);
		if hosts::on_this_machine(host) {
			return self.checkout(pane).map(|c| &c.summary);
		}
		self
			.host(host)?
			.git
			.as_ref()?
			.summary(Self::pane_dir(pane)?)
	}

	/// Whether pane `pane`'s directory is one this window reads git in: on
	/// this machine (a directory a program reports over ssh names another
	/// machine's), and not a Carly block's, which names no directory.
	fn reads_here(pane: &Pane) -> bool {
		hosts::on_this_machine(hosts::host_of(pane.id)) && Self::pane_dir(pane).is_some()
	}

	/// A directory on the pane's own machine, not a nested ssh session's.
	fn pane_dir(pane: &Pane) -> Option<&std::path::Path> {
		(pane.dir.host.is_none() && !pane.is_carly()).then_some(&pane.dir.path)
	}

	/// What pane `pane`'s directory shows as a git checkout, when it is
	/// known and [`Self::reads_here`].
	fn checkout(&self, pane: &Pane) -> Option<&crate::gitinfo::Checkout> {
		Self::reads_here(pane)
			.then(|| self.git.get(&pane.dir.path))
			.flatten()
	}

	/// Whether the window reads pane `id`'s checkout and its branch's pull
	/// request itself, to show them in the pane's composer bar: an omp chat
	/// on this machine, in a build and session that run the readers (a
	/// headless one asks `gh` nothing).
	pub fn shows_checkout(&self, id: u64) -> bool {
		if !cfg!(desktop) || self.ephemeral {
			return false;
		}
		self
			.pane(id)
			.is_some_and(|p| p.shows_omp() && Self::reads_here(p))
	}

	/// How the window names pane `pane`'s directory ([`place::Place`]): by
	/// its linked worktree's project once its checkout is read. A Carly
	/// block is nowhere: she works across the window.
	pub fn place(&self, pane: &Pane) -> place::Place {
		if pane.is_carly() {
			return place::Place::default();
		}
		place::Cached::get(
			&mut pane.place.borrow_mut(),
			&pane.dir.path,
			&self.user_home,
			self.checkout(pane),
		)
	}

	/// Tells the pull request reader ([`crate::pulls`]) which branches the
	/// omp chats on screen work on: those of the active tab's visible panes
	/// on this machine showing an omp surface in a known checkout; and the
	/// branch a visible review's repository on this machine is on (its
	/// root), which it can review as that pull request.
	pub fn watch_pulls(&mut self) {
		let keys = self
			.visible()
			.into_iter()
			.filter_map(|id| {
				let pane = self.pane(id)?;
				if let Some(block) = pane.git().filter(|g| g.review) {
					if hosts::host_of(id) != hosts::LOCAL {
						return None;
					}
					let root = stencil_git::repos::Place::local(block.root.clone());
					let branch = self.repos.get(&root)?.snap.head.branch()?.to_owned();
					return Some((block.root.clone(), branch));
				}
				if !pane.shows_omp() {
					return None;
				}
				let branch = self.checkout(pane)?.summary.branch.clone()?;
				Some((pane.dir.path.clone(), branch))
			})
			.collect();
		self.pulls.watch(keys);
	}

	/// Tells the git reader which directories are on screen: those of the
	/// active tab's visible panes on this machine; and what the Files
	/// pane's engine and the git views on screen read of the checkouts they
	/// keep reading, which they read for them ([`crate::filetree::covers`],
	/// [`crate::filetree::lend::git_covers`]).
	pub fn watch_git(&mut self) {
		let visible = self.visible();
		let mut dirs = Vec::new();
		let mut remote = std::collections::BTreeMap::<_, Vec<_>>::new();
		for id in visible {
			let Some(dir) = self.pane(id).and_then(Self::pane_dir) else {
				continue;
			};
			let host = hosts::host_of(id);
			if hosts::on_this_machine(host) {
				dirs.push(dir.to_path_buf());
			} else {
				remote.entry(host).or_default().push(dir.to_path_buf());
			}
		}
		for host in &mut self.hosts {
			if let Some(link) = &mut host.git {
				link.watch(remote.remove(&host.id).unwrap_or_default());
			}
		}
		#[cfg(native)]
		{
			let mut covers = crate::filetree::covers(&self.files);
			covers.extend(crate::filetree::lend::git_covers(self));
			self.git.cover(covers);
		}
		self.git.watch(dirs);
	}

	/// The index of the tab holding pane `id`.
	pub fn tab_of(&self, id: u64) -> Option<usize> {
		self.tabs.iter().position(|t| t.holds(id))
	}

	/// The space of the tab holding pane `id`, or of the deck it is parked
	/// in.
	pub fn pane_space(&self, id: u64) -> Option<u64> {
		self
			.tab_of(id)
			.map(|at| self.tabs[at].space)
			.or_else(|| self.parked_in(id))
	}

	/// Whether space `id` is locked against closing ([`Space::locked`]).
	pub fn is_locked(&self, id: u64) -> bool {
		self.spaces.iter().any(|s| s.id == id && s.locked)
	}

	/// Folds (or unfolds) space `id`'s group in the vertical tab list.
	pub fn set_folded(&mut self, id: u64, folded: bool) {
		if let Some(space) = self
			.spaces
			.iter_mut()
			.find(|s| s.id == id && s.folded != folded)
		{
			space.folded = folded;
			self.touch();
		}
	}

	/// Folds (or unfolds) every space's group in the vertical tab list.
	pub fn set_all_folded(&mut self, folded: bool) {
		let mut changed = false;
		for space in &mut self.spaces {
			changed |= space.folded != folded;
			space.folded = folded;
		}
		if changed {
			self.touch();
		}
	}

	/// Take a snapshot rather than an ID cutoff: each connected window
	/// allocates from a separate block of IDs.
	fn lock_targets(tabs: &[Tab], space: &Space) -> Vec<u64> {
		let mut targets: Vec<_> = space.park.cards().collect();
		for tab in tabs.iter().filter(|t| t.space == space.id) {
			targets.push(tab.id);
			targets.extend(tab.blocks());
			targets.extend(tab.glimpse.map(|g| g.pane));
		}
		targets
	}

	/// Locks (or unlocks) space `id` against closing.
	pub fn set_locked(&mut self, id: u64, locked: bool) {
		if let Some(space) = self
			.spaces
			.iter_mut()
			.find(|s| s.id == id && s.locked != locked)
		{
			space.locked = locked;
			space.protected = if locked {
				Self::lock_targets(&self.tabs, space)
			} else {
				Vec::new()
			};
			self.touch();
		}
	}

	/// What to call tab `tab`: its name, else its [focused
	/// leaf](Tab::focused_leaf)'s label (a focused `PiP` never names it). An
	/// unnamed tab whose focused pane's checkout the window shows carries its
	/// branch's pull request (`name · #123`), since its program no longer
	/// names it ([`Self::shows_checkout`]).
	pub fn tab_title(&self, tab: &Tab) -> String {
		match &tab.name {
			Some(name) => name.clone(),
			None => self.auto_title(tab),
		}
	}

	/// What `tab` is called without a name: its focused leaf's
	/// [`Pane::label`], with the pull request its checkout is on. The rename
	/// field shows it as what a blank name gives.
	pub fn auto_title(&self, tab: &Tab) -> String {
		let leaf = tab.focused_leaf();
		let Some(label) = self.pane(leaf).map(Pane::label) else {
			return String::new();
		};
		match self.pull_of(leaf).filter(|_| self.shows_checkout(leaf)) {
			Some(pull) => format!("{label} · #{}", pull.number),
			None => label,
		}
	}

	/// [`Self::tab_title`] as a window title puts it: its name, else its
	/// focused leaf's [`Pane::caption`] (the studio layout).
	pub fn tab_caption(&self, tab: &Tab) -> String {
		tab.name
			.clone()
			.or_else(|| {
				self
					.pane(tab.focused_leaf())
					.map(|p| p.caption(&self.place(p).label))
			})
			.unwrap_or_default()
	}

	/// The labels of tab `tab`'s blocks, in reading order ([`Tab::blocks`]):
	/// its tooltip lists them, each with its session icon.
	pub fn tab_labels(&self, tab: &Tab) -> Vec<String> {
		tab.blocks()
			.into_iter()
			.filter_map(|id| self.pane(id))
			.map(Pane::label)
			.collect()
	}

	/// The first unseen alert among tab `tab`'s panes.
	pub fn tab_alert(&self, tab: &Tab) -> Option<Alert> {
		tab.blocks()
			.iter()
			.filter_map(|&id| self.pane(id))
			.find_map(|p| p.signals.alert)
	}

	/// Whether any of tab `tab`'s panes is [busy](Pane::busy).
	pub fn tab_busy(&self, tab: &Tab) -> bool {
		tab.blocks()
			.iter()
			.any(|&id| self.pane(id).is_some_and(Pane::busy))
	}

	/// The user's home for an explicit `~` path (remote `~` is daemon-expanded).
	#[cfg(native)]
	pub(crate) fn shell_home(host: hosts::HostId) -> PathBuf {
		if hosts::on_this_machine(host) {
			home_dir()
		} else {
			hosts::remote_home()
		}
	}

	/// Where a new pane starts: the focused pane's directory, else
	/// [`Self::local_home`] (the remote user's home on a remote host).
	pub(crate) fn start_dir(&self) -> PathBuf {
		match self.focused() {
			Some(pane) => self.inherited_dir(pane),
			None if self.current_host() == hosts::LOCAL => self.local_home(),
			None => hosts::remote_home(),
		}
	}

	/// Where a block opened from pane `pane` starts: its directory, unless
	/// another machine reported it (an ssh inside the pane), which names
	/// nothing on the pane's host: then that host's home.
	fn inherited_dir(&self, pane: &Pane) -> PathBuf {
		if pane.dir.host.is_none() {
			pane.dir.path.clone()
		} else if hosts::host_of(pane.id) == hosts::LOCAL {
			self.local_home()
		} else {
			hosts::remote_home()
		}
	}

	/// Where a pane on this machine starts with no directory to inherit:
	/// the start folder ([`Settings::start_folder`]) once one is set, else
	/// where this window started (home, unless a launch named a folder).
	fn local_home(&self) -> PathBuf {
		if self.settings.start_folder.trim().is_empty() {
			self.home.clone()
		} else {
			self.settings.start_folder_dir()
		}
	}

	// ------------------------------------------------------------- panes

	/// What a `kind` block runs through the login shell: `None` for a shell
	/// (and for an agent while [`Settings::agent_command`] is blank).
	fn command(&self, kind: BlockKind) -> Option<String> {
		match kind {
			BlockKind::Shell => None,
			BlockKind::Agent => Some(self.settings.agent_command.trim())
				.filter(|c| !c.is_empty())
				.map(str::to_owned),
		}
	}

	/// Adds a block in `cwd` running `command` (`None`: the shell), bound
	/// for tab `into` ([`Self::add_pane_on`]), and starts it (once the wake
	/// exists).
	fn add_block(&mut self, cwd: PathBuf, command: Option<String>, into: Option<usize>) -> u64 {
		self.add_block_on(self.current_host(), cwd, command, into)
	}

	/// Adds what a new tab or split opens by [`Settings::new_blocks`] on host
	/// `host` in `cwd`, bound for tab `into` ([`Self::add_pane_on`]): a
	/// shell or agent block, or a chooser asking which block to open
	/// ([`chooser`]).
	fn add_new_block(&mut self, host: hosts::HostId, cwd: PathBuf, into: Option<usize>) -> u64 {
		match self.settings.new_blocks.kind() {
			Some(kind) => {
				let command = self.command(kind);
				self.add_block_on(host, cwd, command, into)
			},
			None => self.add_chooser(host, cwd),
		}
	}

	/// [`Self::add_block`] on host `host`.
	fn add_block_on(
		&mut self,
		host: hosts::HostId,
		cwd: PathBuf,
		command: Option<String>,
		into: Option<usize>,
	) -> u64 {
		self.add_pane_on(host, cwd, command, None, into)
	}

	/// Adds a block on host `host` in `cwd` running `command` (`None`: the
	/// shell), or plugin block `plugin` when given, and starts it (once the
	/// wake exists) under the resource ceilings of tab `into` (an index),
	/// where the caller puts it next; `None`: a tab of its own, which has
	/// none.
	fn add_pane_on(
		&mut self,
		host: hosts::HostId,
		cwd: PathBuf,
		command: Option<String>,
		plugin: Option<PluginPane>,
		into: Option<usize>,
	) -> u64 {
		let id = self.id_on(host);
		tracing::debug!(id, host, path = %cwd.display(), "pane created");
		self.push_pane(Pane { plugin, ..Pane::new(id, cwd, command) });
		if self.wakes.ready {
			let limits = into.and_then(|at| self.tab_limits(at));
			self.start_in(id, limits, false);
		}
		id
	}

	/// Adds new block `pane` (not yet in a tab; the caller puts it there
	/// next) and tells plugins ([`Self::created`]).
	fn push_pane(&mut self, pane: Pane) {
		self.created(pane.id);
		self.panes.push(pane);
	}

	/// Tells plugins new block `id` exists (`pane_created`), whatever its
	/// kind: every block that ends with `pane_closed` starts with this.
	fn created(&mut self, id: u64) {
		self
			.plugin
			.events
			.push(crate::plugins::Event::PaneCreated { pane: id });
	}

	/// The resource ceilings tab `at`'s panes start under, as its host
	/// knows the tab; `None` when it has none.
	fn tab_limits(&self, at: usize) -> Option<TabLimits> {
		let tab = self.tabs.get(at)?;
		tab.limits.of_tab(hosts::native(tab.id))
	}

	/// Starts pane `id`'s program as [`Self::start_in`] does, under the
	/// resource ceilings of the tab holding it.
	fn start(&mut self, id: u64) {
		let limits = self.tab_of(id).and_then(|at| self.tab_limits(at));
		self.start_in(id, limits, false);
	}

	/// Starts pane `id`'s program in its directory: in its host's daemon
	/// when attached, else here (a remote host's pane waits for its host;
	/// a browser tab runs nothing of its own); in the sandbox `limits`
	/// names, when it names one. A daemon that would start it unconfined
	/// (one before [`crate::daemon::wire::LIMITS_LEVEL`]) starts nothing:
	/// the pane says why.
	fn start_in(&mut self, id: u64, limits: Option<TabLimits>, replace: bool) {
		if !self.wakes.ready {
			return;
		}
		let colors = self.looks.theme;
		let scrollback = self.looks.scrollback;
		let surfaces = self.looks.surfaces;
		let prompt = self.settings.prompt();
		let host = hosts::host_of(id);
		let here = hosts::on_this_machine(host);
		// Where this machine's panes run waits on the stale daemon's answer,
		// on a deferred daemon and on a silent one.
		#[cfg(native)]
		if here && (self.opening_daemon() || self.restarting_daemon()) {
			return;
		}
		// The launch's temporary tab waits with the window for the remote
		// session it showed last (`Session::wait_for_remote`).
		#[cfg(native)]
		if here
			&& self
				.attached
				.remote_first
				.as_ref()
				.is_some_and(|wait| wait.launch.contains(&id))
		{
			return;
		}
		let daemon = self
			.hosts
			.iter()
			.find(|h| h.id == host)
			.and_then(|h| h.link.client());
		let lenses = self.host_lenses(host);
		let unreachable = !here && daemon.is_none();
		let name = self.host(host).map_or_default(|h| h.name.clone());
		// The shell setting names a program on this machine.
		let program = self.settings.shell_program();
		let expected = self
			.pane(id)
			.and_then(|p| self.expected_shell_bar(prompt, host, &p.dir.path));
		let (cols, rows) = self.start_size(id);
		let Some(pane) = self.panes.iter_mut().find(|p| p.id == id) else {
			return;
		};
		// iOS runs no programs of its own: this device's panes wait for a host.
		#[cfg(not(hosts))]
		if host == hosts::LOCAL {
			let keys = crate::view::keymap::shown_label(&crate::view::keymap::Action::Run(
				crate::view::commands::Command::AddRemoteHost,
			));
			let base = "Shells run on your hosts: add a machine running `tern remote serve`";
			pane.error = Some(if keys.is_empty() {
				base.to_owned()
			} else {
				format!("{base} ({keys})")
			});
			return;
		}
		if unreachable {
			pane.error = Some(stencil_i18n::tr!(
				"cli.session.not_connected_to",
				name = stencil_i18n::Arg::display(&name),
			));
			return;
		}
		// A block runs no program to confine.
		let limits = limits.filter(|_| pane.plugin.is_none());
		if limits.is_some()
			&& let Some(daemon) = daemon
			&& !daemon.runs_limits()
		{
			pane.error = Some(if here {
				stencil_i18n::tr!("cli.session.this_tab_s_resource_limits_need_a").into_owned()
			} else {
				let old = crate::view::hosts::too_old(&name, "run this tab under its resource limits");
				format!("{}. {}", old.title, old.detail)
			});
			return;
		}
		// The daemon (local or remote) already validates the directory and
		// falls back to its home, for plugin blocks as well as programs.
		let cwd = if daemon.is_some() || !here || pane.dir.path.is_dir() {
			pane.dir.path.clone()
		} else {
			home_dir()
		};
		// A remote shell is the host's (its Shell setting, else the remote
		// account's login shell): an empty program, which that host's
		// daemon resolves and starts with its login flags.
		let program = if here { program } else { String::new() };
		pane.shell.clone_from(&program);
		let args = pane.args(&program);
		// A shell block's first prompt shows at once and takes what is typed
		// before the shell is up.
		let shell = pane.agent.command.is_none() && pane.plugin.is_none();
		let reopens = pane.reopens.take();
		if let Some(daemon) = daemon {
			let spawn = crate::daemon::wire::Spawn {
				pane: hosts::native(id),
				cwd: stencil_files::proto::path_string(&cwd),
				program,
				args,
				cols,
				rows,
				theme: Some(Box::new(colors)),
				keep_open: false,
				prompt,
				plugin: pane
					.plugin
					.as_ref()
					.map(|p| crate::daemon::wire::PluginLaunch {
						kind:  p.kind.clone(),
						args:  p.args.clone(),
						state: None,
					}),
				limits,
				reopens,
			};
			daemon.surfaces(surfaces);
			let config = profile::config(colors, scrollback, lenses);
			let mut term = if replace {
				match daemon.restart_pane(spawn, config) {
					crate::daemon::client::RestartOutcome::Atomic(restart_id) => {
						pane.restart_id = Some(restart_id);
						pane.begin_restart();
						return;
					},
					crate::daemon::client::RestartOutcome::Legacy(term) => term,
				}
			} else {
				daemon.spawn(spawn, config)
			};
			if shell {
				if let Some(bar) = expected {
					term.screen_mut().expect_shell_bar(bar);
				}
				term.expect_prompt();
			}
			pane.term = Some(term);
			pane.ended = None;
			pane.error = None;
			// A browser tab has nothing after: it spawns through the daemon only.
			#[cfg(native)]
			return;
		}
		#[cfg(native)]
		self.spawn_here(id, &program, &args, &cwd, limits);
	}

	/// The bar a shell starting in `cwd` on host `host` is expected to bring
	/// with its first prompt, when its prompt is native in `prompt`: in
	/// [`PromptStyle::Imported`] (the shell's own powerlevel10k bar), the
	/// one a prompt of another of the host's panes showed there in a fresh
	/// shell's state ([`stencil_term::Screen::fresh_prompt_bar`]), which the
	/// new pane shows at once instead of waiting for the shell's startup
	/// files.
	fn expected_shell_bar(
		&self,
		prompt: Option<PromptStyle>,
		host: hosts::HostId,
		cwd: &Path,
	) -> Option<Arc<PromptBar>> {
		if prompt != Some(PromptStyle::Imported) {
			return None;
		}
		self
			.panes
			.iter()
			.filter(|p| hosts::host_of(p.id) == host)
			.filter_map(|p| p.term.as_ref()?.screen().fresh_prompt_bar())
			.find(|(dir, _)| Path::new(dir) == cwd)
			.map(|(_, bar)| Arc::clone(bar))
	}

	/// The size pane `id`'s program starts at until its view tells it the
	/// pane's own: half the focused pane's each way (no more than a split of
	/// it or a tab gets), else 80×24. Never wider than the pane: a shell that
	/// draws its first prompt before it hears of the pane pads zsh's
	/// `PROMPT_SP` mark to the width it knows, and a wider one wraps it onto
	/// a line of its own.
	fn start_size(&self, id: u64) -> (u16, u16) {
		self
			.focused()
			.filter(|p| p.id != id)
			.and_then(|p| p.term.as_ref())
			.map_or((80, 24), |term| {
				let screen = term.screen();
				((screen.cols() / 2).max(1), (screen.rows() / 2).max(1))
			})
	}

	/// Starts pane `id`'s `program` with `args` in `cwd` on a pseudoterminal
	/// of this process (no daemon: headless sessions, a window whose daemon
	/// is unavailable), in its tab's sandbox when `limits` names one.
	#[cfg(native)]
	fn spawn_here(
		&mut self,
		id: u64,
		program: &str,
		args: &[String],
		cwd: &Path,
		limits: Option<TabLimits>,
	) {
		let _span = tracing::debug_span!("pane_spawn", id, program, path = %cwd.display()).entered();
		let wake = self.wakes.wake.clone();
		let (cols, rows) = self.start_size(id);
		#[cfg(desktop)]
		if let Some(plugin) = self.pane(id).and_then(|p| p.plugin.clone()) {
			self.start_block_here(id, &plugin, cwd);
			return;
		}
		let surfaces = self.looks.surfaces;
		let mut env = self.open_env(id);
		env.push(profile::blob_dir_var());
		env.extend(crate::settings::pane_vars(
			self.settings.command_lenses,
			&self.settings.lenses_disabled,
			self.settings.native_completion,
		));
		env.push(crate::settings::acp_var(&self.settings.agents));
		let native = self.settings.prompt();
		let expected = self.expected_shell_bar(native, hosts::host_of(id), cwd);
		// A native prompt's bar is computed here, in the style shown now:
		// its shell reports what the engine's segments read and follows
		// its control file.
		let shown = native.map(|_| self.shown_prompt().clone());
		if let Some(config) = &shown {
			env.extend(self.prompts.prepare(id, config));
		}
		let (mut program, mut args, mut cwd) = (program.to_owned(), args.to_vec(), cwd.to_path_buf());
		// This process's panes share each tab's sandbox.
		let scope = format!("window-{}", std::process::id());
		let sandbox = match crate::limits::confine(limits.as_ref(), &scope) {
			Ok(sandbox) => sandbox,
			Err(error) => {
				let pane = self.panes.iter_mut().find(|p| p.id == id);
				if let Some(pane) = pane {
					pane.error = Some(error);
				}
				return;
			},
		};
		self.filter_spawn_here(&mut program, &mut args, &mut cwd, &mut env);
		let lenses = self.lenses_here(id);
		let (program, cwd) = (program.as_str(), cwd.as_path());
		let run = crate::daemon::own_acp(program, &args);
		#[cfg(desktop)]
		let run = run.or_else(|| crate::daemon::omp_note(program, &args));
		let args: Vec<&str> = run
			.as_ref()
			.unwrap_or(&args)
			.iter()
			.map(String::as_str)
			.collect();
		let base_env = stencil_login::env::pane(program, &args);
		// Tern's omp, once installed, is the `omp` every pane runs.
		#[cfg(hosts)]
		crate::managed::pane_path(&mut env, base_env.as_deref());
		let launcher: Vec<&str> = sandbox.iter().map(String::as_str).collect();
		let options = SpawnOptions {
			program,
			args: &args,
			launcher: &launcher,
			cwd,
			cols,
			rows,
			config: profile::config(self.looks.theme, self.looks.scrollback, lenses),
			shell_integration: native
				.map_or(ShellIntegration::Enabled, ShellIntegration::NativePrompt),
			base_env: base_env.as_deref(),
			env: &env,
			resume: false,
		};
		let engine_wake = wake.clone();
		let spawned = Terminal::spawn_with(options, wake);
		let Some(pane) = self.panes.iter_mut().find(|p| p.id == id) else {
			return;
		};
		match spawned {
			Ok(mut term) => {
				term.screen_mut().set_surface_env(surfaces);
				if let Some(config) = &shown {
					term.screen_mut().set_prompt_config(config.clone());
					self.prompts.open(engine_wake, id, config, cwd);
				}
				// A shell block's first prompt shows at once and takes what is
				// typed before the shell is up.
				if pane.agent.command.is_none() {
					if let Some(bar) = expected {
						term.screen_mut().expect_shell_bar(bar);
					}
					term.expect_prompt();
				}
				pane.term = Some(term);
				pane.ended = None;
				pane.error = None;
				self.sync_panes_here();
			},
			Err(error) => {
				tracing::error!(id, program, error = %error, "cannot start pane program");
				self.prompts.close(id);
				let text = error.to_string();
				pane.error = Some(text.clone());
				self.out.toasts.push(Toast {
					level: ToastLevel::Error,
					text:  stencil_i18n::tr!("cli.session.could_not_start_the_shell").into_owned(),
					sub:   text,
					pane:  Some(id),
				});
			},
		}
	}

	/// Opens a tab with one pane where [`Settings::new_tabs`] says: the
	/// focused pane's directory, or home.
	pub fn new_tab(&mut self) {
		let cwd = self.tab_dir();
		self.new_tab_in(cwd);
	}

	/// Where a new tab starts: the focused pane's directory (the last
	/// terminal's in an empty session), or the configured start folder.
	fn tab_dir(&self) -> PathBuf {
		match self.settings.new_tabs {
			TabDir::Focused => {
				let cwd = if self.tab().is_none()
					&& let Some(dir) = self.nav.last_dirs.get(&self.space)
				{
					dir.clone()
				} else {
					self.start_dir()
				};
				// omp's session worktrees go when their session ends: start at
				// the main checkout, where the next omp makes its own.
				#[cfg(desktop)]
				if self.current_host() == hosts::LOCAL {
					return crate::omp::worktree::new_tab_dir(cwd, &self.git);
				}
				cwd
			},
			TabDir::Home if self.current_host() == hosts::LOCAL => self.local_home(),
			TabDir::Home => hosts::remote_home(),
		}
	}

	/// Opens a tab in the current space with one pane running `launch` (in
	/// [`Self::new_tab`]'s directory unless it names one), and makes it
	/// active; returns the pane. `None` when `launch` names a block type its
	/// host lacks.
	pub fn new_tab_with(&mut self, launch: Launch) -> Option<u64> {
		let host = hosts::host_of(self.space);
		let plugin = match launch.block {
			Some(b) => Some(self.plugin_pane(host, &b.kind, b.args)?),
			None => None,
		};
		let cwd = launch.cwd.unwrap_or_else(|| self.tab_dir());
		let pane = self.add_pane_on(host, cwd, launch.command, plugin, None);
		self.open_split(None, pane, None);
		Some(pane)
	}

	/// Splits pane `target` (a `PiP`: the leaf it floats over) with a new
	/// pane on its `dir` side running `launch` (in `target`'s directory
	/// unless it names one), on `target`'s host; the new pane takes its
	/// tab's focus. Beside a block on a Workplane a program lies as a sheet
	/// of its own ([`Self::dispatch`]). A block that has its tab to itself
	/// ([`Self::indivisible`]) splits with none and none splits to become
	/// one: the new pane gets a tab of its own in that tab's session, shown
	/// when that tab is. `None` when `target` is in no tab, or `launch`
	/// names a block type its host lacks.
	pub fn split_at(&mut self, target: u64, dir: Dir, launch: Launch) -> Option<u64> {
		let plane = self.workplane_of(target).filter(|&plane| plane != target);
		let target = match plane {
			Some(_) => target,
			None => self.pip(target).map_or(target, |p| p.owner),
		};
		let cwd = match launch.cwd {
			Some(cwd) => cwd,
			None => self.inherited_dir(self.pane(target)?),
		};
		if let Some(plane) = plane.filter(|_| launch.block.is_none()) {
			let beside = self.tabs.iter().find_map(|t| t.sheet_of(target));
			let at = beside.map(layout::sheet::beside);
			return self.dispatch(plane, at, cwd, launch.command);
		}
		// A plugin block is no sheet: beside one it splits its Workplane.
		let target = plane.unwrap_or(target);
		let at = self.tab_of(target)?;
		let host = hosts::host_of(target);
		let plugin = match launch.block {
			Some(b) => Some(self.plugin_pane(host, &b.kind, b.args)?),
			None => None,
		};
		if self.indivisible(target) || plugin.as_ref().is_some_and(|p| p.fullscreen) {
			let pane = self.add_pane_on(host, cwd, launch.command, plugin, None);
			let (id, space) = (self.id_on(host), self.tabs[at].space);
			if self.nav.active == at && self.tab().is_some() {
				self.add_tab(id, space, pane);
			} else {
				self.push_tab(Tab::alone(id, space, pane));
			}
			self.touch();
			return Some(pane);
		}
		let pane = self.add_pane_on(host, cwd, launch.command, plugin, Some(at));
		let split = self.id_on(host);
		let tab = &mut self.tabs[at];
		tab.root.insert(target, pane, split, dir);
		tab.focus = pane;
		tab.zoomed = false;
		self.touch();
		Some(pane)
	}

	/// Places a newly added, untiled block in a `PiP` over the focused leaf,
	/// or, a block on a Workplane having focus, as a tile off its sheet
	/// ([`Tab::float_owner`]). Nothing floats over a block that has its tab to
	/// itself, and no such block floats ([`Self::indivisible`]): there it
	/// gets a tab of its own. Returns `None` without changing layout when
	/// there is no owner.
	pub(super) fn open_pip(&mut self, id: u64) -> Option<u64> {
		let owner = self.tab()?.float_owner();
		if hosts::host_of(owner) != hosts::host_of(id) {
			return None;
		}
		if self.indivisible(owner) || self.indivisible(id) {
			self.open_beside(None, id);
			return Some(id);
		}
		let at = self.panes.iter().position(|pane| pane.id == id)?;
		let pane = self.panes.remove(at);
		let id = self.new_pip(pane, owner, None)?;
		self.focus(id);
		Some(id)
	}

	/// Moves pane `pane`'s nearest divider toward `dir` by `step` (a
	/// fraction of its split's area), every pane keeping `floor`; false
	/// when no split on its path runs that way.
	pub fn resize_pane(&mut self, pane: u64, dir: Dir, step: f32, floor: Floor) -> bool {
		let Some(at) = self.tab_of(pane) else {
			return false;
		};
		let moved = self.tabs[at].root.resize(pane, dir, step, floor);
		if moved {
			self.touch();
		}
		moved
	}

	/// Gives pane `pane` `share` (0 to 1) of the split it is a direct child
	/// of, every pane keeping `floor`; false when no split holds it directly.
	pub fn set_share(&mut self, pane: u64, share: f32, floor: Floor) -> bool {
		let Some(at) = self.tab_of(pane) else {
			return false;
		};
		let set = self.tabs[at].root.set_share(pane, share, floor);
		if set {
			self.touch();
		}
		set
	}

	/// The pane `spec` names, as `tern` scripts name blocks: an id,
	/// `@focused`, an exact title, a title in any case, then a program
	/// name, parked panes included; among several, one in the active tab
	/// first, then one in any tab before a parked one.
	pub fn resolve(&self, spec: &str) -> Option<u64> {
		let spec = spec.trim();
		if spec == "@focused" {
			return self.focus_id();
		}
		let placed = |id: u64| self.tab_of(id).is_some() || self.parked(id);
		if let Ok(id) = spec.parse::<u64>()
			&& placed(id)
		{
			return Some(id);
		}
		let lower = spec.to_lowercase();
		let near = self.tab().map_or_default(Tab::blocks);
		let tiers: [&dyn Fn(&Pane) -> bool; 3] = [
			&|p: &Pane| p.label() == spec,
			&|p: &Pane| p.label().to_lowercase() == lower,
			&|p: &Pane| p.program_name().to_lowercase() == lower,
		];
		for tier in tiers {
			let found: Vec<u64> = self
				.panes
				.iter()
				.filter(|p| placed(p.id) && tier(p))
				.map(|p| p.id)
				.collect();
			if let Some(&first) = found.first() {
				return Some(
					found
						.iter()
						.copied()
						.find(|id| near.contains(id))
						.or_else(|| found.iter().copied().find(|&id| !self.parked(id)))
						.unwrap_or(first),
				);
			}
		}
		None
	}

	/// Opens a tab with one pane starting in `cwd`.
	pub fn new_tab_in(&mut self, cwd: PathBuf) {
		self.open_tab(self.space, cwd);
	}

	/// Opens a tab in space `space` (on its host) with what
	/// [`Settings::new_blocks`] says new tabs open starting in `cwd`
	/// ([`Self::add_new_block`]), and makes it active.
	fn open_tab(&mut self, space: u64, cwd: PathBuf) {
		let host = hosts::host_of(space);
		let pane = self.add_new_block(host, cwd, None);
		self.place_tab(space, pane);
	}

	/// Opens the tab a launch asked for ([`Self::launch_in`]) in space
	/// `space`: in `cwd` running `command`, else [`Self::open_tab`]'s block.
	fn open_launch(&mut self, space: u64, cwd: PathBuf, command: Option<String>) {
		match command {
			Some(command) => self.open_tab_running(space, cwd, Some(command)),
			None => self.open_tab(space, cwd),
		}
	}

	/// [`Self::open_tab`] with a block running `command` (`None`: the shell).
	fn open_tab_running(&mut self, space: u64, cwd: PathBuf, command: Option<String>) {
		let host = hosts::host_of(space);
		let pane = self.add_block_on(host, cwd, command, None);
		self.place_tab(space, pane);
	}

	/// Puts new pane `pane` (of space `space`'s host) alone in a new tab of
	/// `space` ([`Self::add_tab`]).
	fn place_tab(&mut self, space: u64, pane: u64) {
		let id = self.id_on(hosts::host_of(space));
		self.add_tab(id, space, pane);
		self.touch();
	}

	/// Adds tab `id` to space `space` with pane `pane` alone in it, right
	/// after the active tab when that one is in `space` (else, or when
	/// [`Self::landing`] is [`Landing::Tab`], after every tab), and makes it
	/// active.
	fn add_tab(&mut self, id: u64, space: u64, pane: u64) {
		tracing::debug!(id, space, pane, "tab created");
		self
			.plugin
			.events
			.push(crate::plugins::Event::TabCreated { tab: id });
		let at = self
			.tab()
			.filter(|t| t.space == space && self.nav.landing != Landing::Tab)
			.map_or(self.tabs.len(), |_| self.nav.active + 1);
		self.tabs.insert(at, Tab::alone(id, space, pane));
		self.nav.active = at;
	}

	/// Adds `tab` after every tab; the tab shown stays shown.
	fn push_tab(&mut self, tab: Tab) {
		tracing::debug!(id = tab.id, space = tab.space, "tab created");
		self
			.plugin
			.events
			.push(crate::plugins::Event::TabCreated { tab: tab.id });
		self.tabs.push(tab);
	}

	/// Splits the focused pane along `axis`; the new block (what
	/// [`Settings::new_blocks`] says, in the same directory) takes focus.
	pub fn split(&mut self, axis: Axis) {
		self.split_in(axis, self.start_dir());
	}

	/// Splits the focused pane along `axis` with what
	/// [`Settings::new_blocks`] says splits open starting in `cwd`
	/// ([`Self::add_new_block`]), which takes focus (no tab open, or the
	/// focused block has its tab to itself, [`Self::indivisible`]: opens a
	/// tab there).
	pub fn split_in(&mut self, axis: Axis, cwd: PathBuf) {
		// A focused PiP splits the leaf it floats over (PiPs are no splits).
		let focus = self
			.tab()
			.map(Tab::focused_leaf)
			.filter(|&leaf| !self.indivisible(leaf));
		let Some(focus) = focus else {
			self.new_tab_in(cwd);
			return;
		};
		let pane = self.add_new_block(self.current_host(), cwd, Some(self.nav.active));
		let split = self.id();
		if let Some(tab) = self.tab_mut() {
			tab.root.split(focus, pane, split, axis);
			tab.focus = pane;
			tab.zoomed = false;
		}
		self.touch();
	}

	/// Closes pane `id` (its program ends): the previous pane in reading
	/// order takes focus (a closed `PiP` gives it to its owner); its `PiPs`
	/// follow the pane taking its area over. The last pane closes its tab,
	/// unless a `PiP` floats over it: then that lands as the tab's pane. A
	/// sheet leaves its plane, what hung off it kept in a tab of its own
	/// but for what its agent wrote ([`Self::part`]); a Workplane closes its
	/// tab, and its sheets with
	/// it. A parked pane just ends, its card gone from its deck. A block
	/// opened over a pane ([`file::Where::Over`]) gives its slot back to
	/// that pane instead ([`Self::uncover`]).
	pub fn close_pane(&mut self, id: u64) {
		if self.uncover(id) {
			tracing::debug!(id, "pane closed, the pane it covered back");
			self.end(&[id]);
			self.touch();
			return;
		}
		let Some(at) = self.tab_of(id) else {
			if self.parked(id) {
				tracing::debug!(id, "parked pane closed");
				self.end(&[id]);
				self.touch();
			}
			return;
		};
		tracing::debug!(id, "pane closed");
		if self.take_glimpse(at, id).is_some() {
			self.end(&[id]);
			self.touch();
			return;
		}
		if let Some(tiles) = self.lift(at, id) {
			self.part(at, id, tiles, pip::OVER_CLOSED);
			self.end(&[id]);
			self.touch();
			return;
		}
		let tab = &mut self.tabs[at];
		if let Some(owner) = tab.pip(id).map(|p| p.owner) {
			tab.pips.retain(|p| p.pane != id);
			if tab.focus == id {
				tab.focus = owner;
			}
			self.end(&[id]);
			self.touch();
			return;
		}
		if tab.root == Node::Leaf(id) {
			if self.hand_over_pips(at, id, pip::OVER_CLOSED) {
				self.end(&[id]);
				self.touch();
			} else {
				self.close_tab(at);
			}
			return;
		}
		self.hand_over_pips(at, id, pip::OVER_CLOSED);
		let tab = &mut self.tabs[at];
		let previous = tab.root.cycle(id, -1);
		tab.root.remove(id);
		if tab.focus == id {
			tab.focus = previous.unwrap_or(id);
			tab.zoomed = false;
		}
		self.end(&[id]);
		self.touch();
	}

	/// Puts new block `new` (added, placed nowhere yet) where pane `old`
	/// is — its slot in a tab's split tree, its `PiPs` following, its `PiP`
	/// or its place on a plane — and ends `old`: a CSV file's table and
	/// text taking each
	/// other's place. `new` takes focus, and gives back the pane `old` was
	/// opened over when it closes ([`Self::uncover`]). A pane in no tab
	/// (parked, closed) just closes, `new` going beside the focused pane.
	pub(super) fn swap_pane(&mut self, old: u64, new: u64) {
		let Some(at) = self.tab_of(old) else {
			self.close_pane(old);
			let focus = self.focus_id();
			self.open_beside(focus, new);
			return;
		};
		tracing::debug!(old, new, "block swapped in place");
		let tab = &mut self.tabs[at];
		if let Some(pip) = tab.pip_mut(old) {
			pip.pane = new;
		} else if let Some(glimpse) = tab.glimpse.as_mut().filter(|g| g.pane == old) {
			glimpse.pane = new;
			self.nav.glimpsed = Some(new);
		} else if !tab.swap_on_plane(old, new) {
			tab.root.replace(old, new);
		}
		layout::rebind(&mut tab.pips, old, new);
		if tab.focus == old {
			tab.focus = new;
		}
		for (block, _) in &mut self.nav.covers {
			if *block == old {
				*block = new;
			}
		}
		self.end(&[old]);
		self.focus(new);
	}

	/// Notes whether the window has focus; the daemon hands the programs'
	/// sizes to the focused window. On iOS and Android, where focus comes
	/// back as the app returns to the front (after the device may have
	/// slept), the remote links make sure their connections still answer
	/// ([`crate::daemon::client::Client::check_link`]).
	pub fn set_window_focused(&mut self, focused: bool) {
		let back = focused && !self.window_focused;
		self.window_focused = focused;
		for client in self.clients() {
			client.focus(focused);
			if back && cfg!(not(hosts)) {
				client.check_link();
			}
		}
	}

	/// Notes whether the window shows on screen. Out of sight it shows none
	/// of its panes: their screens acknowledge frames as they apply them
	/// ([`Self::poll`]), the panes of its tab that it alone shows
	/// ([`Sight::Window`]) tell their programs they are hidden (TSP
	/// `visible`), and shown again once it is back. Its daemons hear it
	/// shows nothing (`Request::Shown`) and tell their panes' programs
	/// themselves, once no other window shows them either.
	pub fn set_window_shown(&mut self, shown: bool) {
		if self.window_shown == shown {
			return;
		}
		self.window_shown = shown;
		let visible = self.visible();
		for pane in self.panes.iter_mut().filter(|p| visible.contains(&p.id)) {
			let Some(term) = pane.term.as_mut().filter(|t| t.sight() == Sight::Window) else {
				continue;
			};
			let Some(sf) = term.screen().surfaces().live().map(|s| s.id().to_owned()) else {
				continue;
			};
			let event = serde_json::json!({"ev": "visible", "sf": sf, "visible": shown});
			term.respond(|s| s.surface_event(&event));
		}
	}

	/// The user typed or pressed in this window: the programs it shows
	/// take its sizes again on every host, where another window (a phone,
	/// a browser) may have taken them while this one kept its focus
	/// ([`crate::daemon::client::Client::acted`]).
	pub fn acted(&self) {
		for client in self.clients() {
			client.acted();
		}
	}

	/// Opens a `kind` block beside the focused pane, in its directory (no
	/// tab open: a tab of its own), whatever [`Settings::new_blocks`] says;
	/// an agent block goes where agent blocks go ([`Self::open_agent`]).
	/// The new block takes focus.
	pub fn new_block(&mut self, kind: BlockKind) {
		let command = self.command(kind);
		let cwd = self.start_dir();
		match kind {
			BlockKind::Shell => self.open_block(cwd, command, AgentPlacement::Split),
			BlockKind::Agent => self.open_agent(cwd, command, None),
		};
	}

	/// Opens an agent with explicit launch data where `placement` says
	/// (`None`: where agent blocks go, [`Self::open_agent`]).
	pub fn new_agent(
		&mut self,
		cwd: PathBuf,
		command: String,
		placement: Option<AgentPlacement>,
	) -> u64 {
		self.open_agent(cwd, Some(command), placement)
	}

	/// Opens an agent block running `command` (`tern acp <id>`) in the
	/// focused pane's directory, where agent blocks go.
	pub fn new_agent_block(&mut self, command: String) -> u64 {
		self.open_agent(self.start_dir(), Some(command), None)
	}

	/// Opens an agent block where agent blocks go: on the plane, as a sheet
	/// beside the focused one, while a Workplane or a block on it has focus
	/// ([`Self::dispatch`]); else where `placement` says (`None`:
	/// [`Settings::agent_placement`]). A caller asking for a tab of its own
	/// gets one, plane or not.
	fn open_agent(
		&mut self,
		cwd: PathBuf,
		command: Option<String>,
		placement: Option<AgentPlacement>,
	) -> u64 {
		let plane = self
			.focus_id()
			.filter(|_| !matches!(placement, Some(AgentPlacement::NewTab)))
			.and_then(|focus| self.workplane_of(focus));
		match plane {
			Some(plane) => self
				.dispatch(plane, None, cwd, command)
				.expect("the focused Workplane is in a tab"),
			None => self.open_block(cwd, command, placement.unwrap_or(self.settings.agent_placement)),
		}
	}

	/// Opens a program using the same placement as New agent block; a
	/// focused block that has its tab to itself ([`Self::indivisible`])
	/// counts as no focus: a tab of its own.
	fn open_block(
		&mut self,
		cwd: PathBuf,
		command: Option<String>,
		placement: AgentPlacement,
	) -> u64 {
		let focus = self
			.focus_id()
			.filter(|&f| !self.indivisible(self.leaf_under(f)));
		// The block joins the active tab unless it opens a tab of its own.
		let into = focus
			.filter(|_| {
				!matches!(placement, AgentPlacement::NewTab) && self.nav.landing != Landing::Tab
			})
			.map(|_| self.nav.active);
		let pane = self.add_block(cwd, command, into);
		match placement {
			AgentPlacement::NewTab if focus.is_some() => {
				self.open_beside(None, pane);
			},
			AgentPlacement::ReplaceIfAlone if let Some(alone) = self.idle_lone_shell() => {
				if let Some(tab) = self.tab_mut() {
					tab.root = Node::Leaf(pane);
					tab.focus = pane;
					tab.zoomed = false;
					for pip in &mut tab.pips {
						if pip.owner == alone {
							pip.owner = pane;
						}
					}
				}
				self.end(&[alone]);
				self.touch();
			},
			_ => self.open_beside(focus, pane),
		}
		pane
	}

	/// The active tab's only pane when it is a shell (no command) whose
	/// program is alive, runs nothing and waits at a prompt shell
	/// integration marked: safe to replace. A shell without integration
	/// never reports its commands, so it never counts as idle.
	fn idle_lone_shell(&self) -> Option<u64> {
		let Node::Leaf(id) = self.tab()?.root else {
			return None;
		};
		self
			.pane(id)
			.filter(|p| {
				p.body.is_program()
					&& p.agent.command.is_none()
					&& p.alive()
					&& p.commands.running.is_none()
					&& p.term.as_ref().is_some_and(|t| t.screen().at_prompt())
			})
			.map(|p| p.id)
	}

	/// Places new pane `pane` in pane `focus`'s tab where automatic
	/// placement says ([`Self::placement`]), `None`: in a tab of its own,
	/// and focuses it.
	fn open_beside(&mut self, focus: Option<u64>, pane: u64) {
		self.open_split(focus, pane, None);
	}

	/// Where automatic placement puts a new pane in leaf `focus`'s tab,
	/// focused on `focus`: joining `focus`'s row or column when
	/// [`Settings::new_splits`] picks a side, else [`Node::placement`] with
	/// [`ROOM`] at the interface's zoom (right of `focus` until the view
	/// first measures the stage).
	fn placement(&self, focus: u64) -> Placement {
		let tab = self.tab_of(focus).map(|at| &self.tabs[at]);
		match (self.settings.new_splits, tab) {
			(SplitDir::Right, _) => Placement::Join(focus, Axis::Row),
			(SplitDir::Below, _) => Placement::Join(focus, Axis::Column),
			(SplitDir::Auto, Some(tab)) if self.stage_size.w > 1.0 => {
				let zoom = f32::from(self.settings.ui_size()) / f32::from(DEFAULT_FONT);
				tab.root.placement(self.stage_size, ROOM * zoom, focus)
			},
			(SplitDir::Auto, _) => Placement::Split(focus, Axis::Row),
		}
	}

	/// Places new pane `pane` after pane `focus` along `axis` (`Row`: on
	/// its right; `Column`: below it; `None`: by [`Self::placement`];
	/// `focus` `None`, or either a block that has its tab to itself,
	/// [`Self::indivisible`]: in a tab of its own), or where
	/// [`Self::landing`] says, and focuses it. The block a focused
	/// chooser's choice opens takes the chooser's place instead
	/// ([`Self::take_choice`]).
	fn open_split(&mut self, focus: Option<u64>, pane: u64, axis: Option<Axis>) {
		if self.take_choice(pane) {
			return;
		}
		let landing = self.nav.landing;
		// Where a block can float, `open_pip` places it and nothing else.
		if landing == Landing::Over
			&& !self.indivisible(pane)
			&& self
				.tab()
				.is_some_and(|t| !self.indivisible(t.float_owner()))
			&& self.open_pip(pane).is_some()
		{
			return;
		}
		let id = self.id();
		// Beside a PiP or the glimpse means beside the leaf under it.
		let focus = focus
			.filter(|_| landing != Landing::Tab && !self.indivisible(pane))
			.map(|f| self.leaf_under(f))
			.filter(|&leaf| !self.indivisible(leaf));
		if let Some(focus) = focus {
			let at = axis.map_or_else(|| self.placement(focus), |axis| Placement::Split(focus, axis));
			if let Some(tab) = self.tab_mut() {
				match landing {
					Landing::Edge(dir) => tab.root.insert(focus, pane, id, dir),
					Landing::Beside | Landing::Tab | Landing::Over => tab.root.place(at, pane, id),
				};
				tab.focus = pane;
				tab.zoomed = false;
			}
		} else {
			self.add_tab(id, self.space, pane);
		}
		self.touch();
	}

	/// Drops panes `ids`, ending their programs (in the daemon too), and
	/// their cards from the decks.
	fn end(&mut self, ids: &[u64]) {
		tracing::debug!(count = ids.len(), "panes closed");
		// A closing terminal is gone by the time `touch` sees the new focus.
		if self.plugin.focus.is_some_and(|id| ids.contains(&id)) {
			self.remember_terminal();
		}
		if self.nav.choosing.is_some_and(|c| ids.contains(&c)) {
			self.nav.choosing = None;
		}
		for &id in ids {
			if self
				.pane(id)
				.is_some_and(|p| p.term.is_some() && p.is_agent())
			{
				self
					.plugin
					.events
					.push(crate::plugins::Event::AgentFinished { pane: id, end: TurnEnd::Closed });
			}
			if self.pane(id).is_some_and(|p| p.body.is_program()) {
				self.kill(id);
			}
			self
				.plugin
				.events
				.push(crate::plugins::Event::PaneClosed { pane: id });
		}
		self.panes.retain(|p| !ids.contains(&p.id));
		self.plugin.ui_models.retain(|k, _| !ids.contains(k));
		for space in &mut self.spaces {
			space.park.retain(|id| !ids.contains(&id));
		}
		self
			.nav
			.covers
			.retain(|(block, under)| !ids.contains(block) && !ids.contains(under));
	}

	/// Pane `id`'s program exited with `status`: a success of a pane that
	/// ends its session on success ([`Pane::end_on_success`]) ends that
	/// session ([`Self::close_space`]: the window goes back to the session
	/// it showed before), kept open or not, unless the session is locked.
	/// True when it did; otherwise the exit goes on as any other.
	fn end_session_on_success(&mut self, id: u64, status: i32) -> bool {
		if status != 0 || !self.pane(id).is_some_and(|p| p.end_on_success) {
			return false;
		}
		let Some(space) = self.pane_space(id).filter(|&s| !self.is_locked(s)) else {
			return false;
		};
		tracing::debug!(id, space, "block succeeded: its session ends");
		self.close_space(space);
		true
	}

	/// Whether pane `id`'s daemon keeps it after its program exits.
	fn keeps_open(&self, id: u64) -> bool {
		self
			.host(hosts::host_of(id))
			.and_then(|h| h.link.client())
			.is_some_and(|client| client.keeps_open(hosts::native(id)))
	}

	/// Ends pane `id`'s program in its host's daemon (a local program ends
	/// with its terminal).
	fn kill(&self, id: u64) {
		if let Some(client) = self.host(hosts::host_of(id)).and_then(|h| h.link.client()) {
			client.kill(hosts::native(id));
		}
	}

	/// Closes the focused pane.
	pub fn close_focused(&mut self) {
		if let Some(id) = self.focus_id() {
			self.close_pane(id);
		}
	}

	/// Closes tab `index` and ends its programs; Reopen closed tab brings
	/// it back ([`Self::reopen_closed_tab`]). Blocks opened over its panes
	/// close first, each giving its slot back to the pane it covered
	/// ([`Self::uncover_tab`]): the tab closes, and reopens, as it was under
	/// them.
	pub fn close_tab(&mut self, index: usize) {
		let covering = self.uncover_tab(index);
		self.end(&covering);
		self.keep_closed(index);
		self.drop_tab(index);
	}

	/// Closes tab `index` and ends its programs, for good: it went to
	/// another machine, or its session closed. The panes blocks opened over
	/// its panes had parked end with it ([`Self::uncover_tab`]).
	pub fn drop_tab(&mut self, index: usize) {
		if index >= self.tabs.len() {
			return;
		}
		let mut ended = self.uncover_tab(index);
		let tab = self.remove_tab(index);
		ended.extend(tab.blocks());
		self.end(&ended);
		self.touch();
	}

	/// Remember the terminal we are leaving, not a background tab that
	/// happened to close later, or a file opened after the terminal.
	fn remember_terminal(&mut self) {
		if let Some(&space) = self.nav.visited.last()
			&& let Some(pane) = self.plugin.focus.and_then(|id| self.pane(id))
			&& pane.body.is_program()
		{
			if pane.dir.host.is_some() {
				// A path reported by ssh belongs to another machine.
				self.nav.last_dirs.remove(&space);
			} else if self.nav.last_dirs.get(&space) != Some(&pane.dir.path) {
				self.nav.last_dirs.insert(space, pane.dir.path.clone());
			}
		}
	}

	/// Takes tab `index` out without ending its panes; when it was active,
	/// the next tab of its space (else the previous) takes its place.
	fn remove_tab(&mut self, index: usize) -> Tab {
		let tab = self.tabs.remove(index);
		tracing::debug!(id = tab.id, "tab closed");
		self
			.plugin
			.events
			.push(crate::plugins::Event::TabClosed { tab: tab.id });
		if self.nav.active > index {
			self.nav.active -= 1;
		} else if self.nav.active == index {
			// The next tab of the same space takes its place, else the
			// previous one.
			let next = self.tabs[index..]
				.iter()
				.position(|t| t.space == tab.space)
				.map(|i| i + index);
			let previous = self.tabs[..index]
				.iter()
				.rposition(|t| t.space == tab.space);
			self.nav.active = next.or(previous).unwrap_or(0);
		}
		tab
	}

	/// Restarts pane `id`'s program in its directory.
	pub fn restart(&mut self, id: u64) {
		tracing::debug!(id, "pane restart requested");
		let atomic = self.client_of(id).is_some_and(|client| client.hibernates());
		let Some(pane) = self.pane_mut(id).filter(|p| p.body.is_program()) else {
			return;
		};
		// An atomic replacement can fail without disturbing the old job.
		// Keep the mirror and its unsent drafts until the new screen arrives.
		if !atomic {
			pane.reset_for_restart();
		}
		// Only the daemon knows whether an in-flight wake has committed.
		let limits = self.tab_of(id).and_then(|at| self.tab_limits(at));
		self.start_in(id, limits, true);
		self.touch();
	}

	/// Retries pane `id` as its card's Retry (and ↵) asks: a remote pane
	/// whose host this window has no connection to connects that host again
	/// ([`Self::retry_host`], as the host's own Retry does), whose daemon
	/// then hands the pane its program back; any other pane restarts its
	/// program ([`Self::restart`]), which there would only say again that
	/// the host is not connected.
	pub fn retry(&mut self, id: u64) {
		// The web client has no other hosts to reconnect to.
		#[cfg(native)]
		{
			let host = hosts::host_of(id);
			if host != hosts::LOCAL && self.host(host).is_some_and(|h| !h.link.attached()) {
				tracing::debug!(id, host, "pane retry reconnects its host");
				self.retry_host(host);
				return;
			}
		}
		self.restart(id);
	}

	/// Pastes `text` into the focused pane (bracketed when its program asked).
	pub fn paste(&mut self, text: &str) {
		if let Some(id) = self.focus_id() {
			self.paste_into(id, text, Vec::new());
		}
	}

	/// Pastes `text` into pane `id` (bracketed when its program asked), the
	/// clipboard's other `flavors` offered beside it to a program that reads
	/// pastes itself ([`stencil_term::Terminal::paste`]).
	pub fn paste_into(&mut self, id: u64, text: &str, flavors: Vec<(String, Vec<u8>)>) {
		let Some(pane) = self.pane(id) else {
			return;
		};
		if pane.hibernated
			&& let Some(queue) = pane.wake_input.as_ref().filter(|q| q.pending())
		{
			queue.push(WakeInput::Paste(text.to_owned(), flavors));
			self.wake_pane(id);
		} else if pane.hibernated {
			// A selection sent from another tab must not need to mount the agent.
			if let Some(client) = self.client_of(id) {
				client.paste(hosts::native(id), text, flavors);
			}
		} else if let Some(term) = self.pane_mut(id).and_then(|p| p.term.as_mut()) {
			term.paste(text, flavors);
		} else {
			return;
		}
		self.touch();
	}

	/// Clears pane `id`'s screen and scrollback and has the shell redraw its
	/// prompt (^L); a daemon's pane is cleared there, for every window.
	pub fn clear(&mut self, id: u64) {
		if let Some(term) = self.pane_mut(id).and_then(|p| p.term.as_mut()) {
			// A native view (omp's chat, a plugin) has no screen to clear, and
			// the ^L that has a shell redraw is its program's own key: omp
			// starts a live voice call on it.
			if term.screen().surfaces().live().is_some() {
				return;
			}
			term.clear();
			term.pump();
			self.touch();
		}
	}

	// ------------------------------------------------------------- focus

	/// Focuses pane `id` (switching to its tab and space). Its alert stays
	/// until the view sees the pane stay in sight ([`Self::seen`]). A parked
	/// pane is dealt into the current tab first ([`Self::deal`]); a
	/// summoned one comes to the front of the stack instead, where it lives
	/// and the tab shown left as they are.
	pub fn focus(&mut self, id: u64) {
		if self.raise_summoned(id) {
			return;
		}
		let Some(at) = self.tab_of(id) else {
			self.deal(id);
			return;
		};
		self.activate(at);
		// A sheet used comes to the front of its plane.
		self.raise_sheet(id);
		let tab = &mut self.tabs[at];
		let target = tab.focused_leaf();
		tab.focus = id;
		// Zoom holds while its pane (or a PiP over it) has focus.
		if tab.focused_leaf() != target {
			tab.zoomed = false;
		}
		// A stashed PiP comes back to be used.
		if let Some(pip) = tab.pip_mut(id) {
			pip.stashed = None;
		}
		self.touch();
	}

	/// Clears the focused pane's alert and inbox entries: it has been in
	/// sight long enough to count as read (the view's dwell,
	/// [`crate::view::inbox`]), so hopping through tabs on the way elsewhere
	/// leaves them be.
	pub fn seen(&mut self) {
		if let Some(id) = self.focus_id() {
			self.mark_read(id);
		}
	}

	/// Acknowledges pane `id`'s failure and clears its alert and inbox entries:
	/// it stayed in sight ([`Self::seen`]) or was answered where summoned.
	pub fn mark_read(&mut self, id: u64) {
		if let Some(pane) = self.pane_mut(id) {
			pane.signals.failure_seen = true;
			pane.signals.alert = None;
			self.inbox.clear_pane(id);
		}
	}

	/// Moves focus to the pane in direction `dir` (`PiPs` float, so they are
	/// passed over; from a focused `PiP`: its owner's neighbor, else its
	/// owner); false when there is none. Of several panes on that side the
	/// one focused last wins ([`crate::layout::Node::neighbor_by`]), so going
	/// one way and back returns to where focus came from. On a Workplane
	/// focus goes by where the sheets lie ([`Self::plane_neighbor`]).
	pub fn focus_dir(&mut self, dir: Dir) -> bool {
		if self.tab().is_some_and(|t| t.on_plane(t.focus)) {
			let next = self.plane_neighbor(dir);
			return next.inspect(|&id| self.focus(id)).is_some();
		}
		let recency = |id: u64| self.focus_recency(id);
		let next = self.tab().and_then(|t| match t.pip(t.focus) {
			Some(p) => t.root.neighbor_by(p.owner, dir, recency).or(Some(p.owner)),
			None => t.root.neighbor_by(t.focus, dir, recency),
		});
		next.inspect(|&id| self.focus(id)).is_some()
	}

	/// Wraps focus to the pane on the opposite edge of the active tab that
	/// lies nearest the caret
	/// ([`Node::wrap_neighbor`](crate::layout::Node::wrap_neighbor): `along` is
	/// the caret's place across the focused pane, 0–1). False when no other pane
	/// lies along that edge.
	pub fn focus_wrap(&mut self, dir: Dir, along: f32) -> bool {
		let next = self
			.tab()
			.and_then(|t| t.root.wrap_neighbor(t.focused_leaf(), dir, along));
		next.inspect(|&id| self.focus(id)).is_some()
	}

	/// Focuses the active tab's block along its `side` edge, coming into the
	/// tab from there (the Files pane is left of every tab): the focused
	/// block when it is along that edge or zoomed, else the one along it
	/// focused last. False when no tab shows.
	pub fn focus_edge(&mut self, side: Dir) -> bool {
		let next = self.tab().and_then(|t| {
			let leaf = t.focused_leaf();
			let here = t.root.edge(side, |id| usize::from(id == leaf));
			if t.zoomed || here == Some(leaf) {
				return Some(t.focus);
			}
			t.root.edge(side, |id| self.focus_recency(id))
		});
		next.inspect(|&id| self.focus(id)).is_some()
	}

	/// Selects the current space's tab before the active one (`dir` left or
	/// up) or after it (right or down), and focuses its block along
	/// the edge focus comes in from ([`Self::focus_edge`]): the focus keys
	/// going on past a tab's edge ([`FocusEdge::Tab`]). False
	/// when there is no tab in that direction.
	pub fn cross_tab(&mut self, dir: Dir) -> bool {
		let (tabs, Some(at)) = self.space_position() else {
			return false;
		};
		let next = if dir.forward() {
			at.checked_add(1)
		} else {
			at.checked_sub(1)
		};
		let Some(index) = next.and_then(|i| tabs.get(i)).copied() else {
			return false;
		};
		self.select_tab(index);
		self.focus_edge(dir.opposite());
		true
	}

	/// How recently pane `id` had focus: higher is more recent, 0 when it
	/// never had it.
	pub fn focus_recency(&self, id: u64) -> usize {
		self
			.nav
			.focused
			.iter()
			.rposition(|&f| f == id)
			.map_or(0, |at| at + 1)
	}

	/// Moves focus `step` blocks along in reading order, each owner's `PiPs`
	/// right after it, wrapping.
	pub fn focus_cycle(&mut self, step: isize) {
		let next = self.tab().and_then(|t| {
			let blocks = t.blocks();
			let at = blocks.iter().position(|&id| id == t.focus)?;
			let n = blocks.len().cast_signed();
			Some(blocks[(at.cast_signed() + step).rem_euclid(n).cast_unsigned()])
		});
		if let Some(id) = next {
			self.focus(id);
		}
	}

	/// Moves the focused pane's nearest divider in direction `dir` (a
	/// focused `PiP`'s size is the view's to change: it knows the frame),
	/// every pane keeping `floor`.
	pub fn resize(&mut self, dir: Dir, floor: Floor) {
		if let Some(tab) = self.tab_mut() {
			let focus = tab.focus;
			tab.root.resize(focus, dir, RESIZE_STEP, floor);
		}
		self.touch();
	}

	/// Grows the focused pane by [`RESIZE_STEP`] of the split holding it, or
	/// shrinks it, every pane keeping `floor`.
	pub fn grow_focused(&mut self, grow: bool, floor: Floor) {
		if let Some(tab) = self.tab_mut() {
			let step = if grow { RESIZE_STEP } else { -RESIZE_STEP };
			tab.root.grow(tab.focus, step, floor);
		}
		self.touch();
	}

	/// Gives the focused pane `share` of the split holding it, every pane
	/// keeping `floor`.
	pub fn size_focused(&mut self, share: crate::layout::Share, floor: Floor) {
		if let Some(tab) = self.tab_mut() {
			tab.root.set_share(tab.focus, share.fraction(), floor);
		}
		self.touch();
	}

	/// Whether the focused pane shares a split with another, for
	/// [`Self::grow_focused`] and [`Self::size_focused`].
	pub fn focused_in_split(&self) -> bool {
		self.tab().is_some_and(|t| t.root.share(t.focus).is_some())
	}

	/// Sets split `split`'s ratio in tab `id`, every pane keeping `floor`
	/// as when the divider is dragged; false when the tab has no such split.
	pub fn set_tab_ratio(&mut self, id: u64, split: u64, ratio: f32, floor: Floor) -> bool {
		let set = self
			.tab_by_id_mut(id)
			.is_some_and(|tab| tab.root.set_ratio(split, ratio, floor));
		if set {
			self.touch();
		}
		set
	}

	/// Gives tab `id`'s panes equal shares, as far as `floor` lets them.
	pub fn equalize(&mut self, id: u64, floor: Floor) {
		if let Some(tab) = self.tab_by_id_mut(id) {
			tab.root.equalize(floor);
		}
		self.touch();
	}

	/// Tab `id`'s splits and their ratios, taken before the user moves its
	/// dividers ([`Self::tell_resized`]).
	pub fn split_ratios(&self, id: u64) -> Vec<(u64, f32)> {
		self
			.tab_by_id(id)
			.map_or_else(Vec::new, |tab| tab.root.ratios())
	}

	/// Tells the plugins of every split of tab `id` the user's own gesture
	/// moved off its ratio in `before` (`split_resized`), one event each;
	/// false when none moved.
	pub fn tell_resized(&mut self, id: u64, before: &[(u64, f32)]) -> bool {
		let mut moved = false;
		for (split, ratio) in self.split_ratios(id) {
			if before
				.iter()
				.any(|&(was, old)| was == split && old != ratio)
			{
				moved = true;
				self
					.plugin
					.events
					.push(crate::plugins::Event::SplitResized { tab: id, split, ratio });
			}
		}
		if moved {
			self.wakes.wake.wake();
		}
		moved
	}

	/// Runs `gesture`, the user moving the active tab's dividers (a resize
	/// chord, Even, a divider double-click), and tells the plugins each
	/// split it moved; false when none moved.
	pub fn by_hand(&mut self, gesture: impl FnOnce(&mut Self)) -> bool {
		let Some(id) = self.tab().map(|t| t.id) else {
			gesture(self);
			return false;
		};
		let before = self.split_ratios(id);
		gesture(self);
		self.tell_resized(id, &before)
	}

	/// Zooms the focused pane to fill its tab, or back (a focused `PiP`
	/// expands in its window instead: view state).
	/// Moves the active tab's dividers so every pane keeps `floor` (the
	/// window shrank, the font grew, panes were added); true when any
	/// moved.
	pub fn fit(&mut self, floor: Floor) -> bool {
		let moved = self.tab_mut().is_some_and(|tab| tab.root.fit(floor));
		if moved {
			self.touch();
		}
		moved
	}

	/// Whether typing in the focused terminal goes to the shown tab's other
	/// terminals too (`view::broadcast`).
	pub const fn broadcasting(&self) -> bool {
		self.nav.broadcast
	}

	/// Starts broadcasting input in the shown tab, or stops it.
	pub fn toggle_broadcast(&mut self) {
		self.nav.broadcast = !self.nav.broadcast;
		self.touch();
	}

	/// Zooms the focused pane to fill its tab, or back (a focused `PiP`
	/// expands in its window instead: view state).
	pub fn toggle_zoom(&mut self) {
		if let Some(tab) = self.tab_mut()
			&& tab.pip(tab.focus).is_none()
		{
			tab.zoomed = !tab.zoomed && tab.root.leaves().len() > 1;
		}
		self.touch();
	}

	// -------------------------------------------------------------- tabs

	/// Makes tab `index` active, switching to its space.
	fn activate(&mut self, index: usize) {
		let Some(space) = self.tabs.get(index).map(|t| t.space) else {
			return;
		};
		if space != self.space {
			self.remember();
			self.space = space;
		}
		self.nav.active = index;
	}

	/// Activates tab `index` (an index into [`Self::tabs`]; a tab of another
	/// space switches to that space).
	pub fn select_tab(&mut self, index: usize) {
		if index < self.tabs.len() {
			self.activate(index);
			self.touch();
		}
	}

	/// Whether a single press on tab `index` leaves the current space be:
	/// the tab is another space's and [`Settings::cross_session_click`] is
	/// [`CrossSessionClick::Stay`]. Callers then only point at the tab; a
	/// deliberate choice (a double click, ⏎) still [`Self::select_tab`]s.
	pub fn holds_press(&self, index: usize) -> bool {
		self.settings.cross_session_click == CrossSessionClick::Stay
			&& self.tabs.get(index).is_some_and(|t| t.space != self.space)
	}

	/// Whether tab numbers run through every session's tabs:
	/// [`Settings::global_tab_numbers`], while the tabs are down the side
	/// (the only place every session's tabs show).
	pub fn numbers_globally(&self) -> bool {
		self.settings.global_tab_numbers && self.settings.tabs == TabOrientation::Vertical
	}

	/// Indices into [`Self::tabs`] of the tabs the tab numbers count, in
	/// number order (tab 1 first): the current space's, or every space's in
	/// the vertical tab list's order ([`Self::listed_spaces`]) while
	/// [`Self::numbers_globally`]. Folding a session or filtering the list
	/// renumbers nothing.
	pub fn numbered_tabs(&self) -> Vec<usize> {
		if !self.numbers_globally() {
			return self.space_tabs(self.space);
		}
		self
			.listed_spaces()
			.into_iter()
			.flat_map(|sp| {
				let tabs = self.tabs.iter().enumerate();
				tabs.filter(move |(_, t)| t.space == sp.id).map(|(i, _)| i)
			})
			.collect()
	}

	/// Activates the `nth` numbered tab ([`Self::numbered_tabs`]; ⌘1–9).
	pub fn select_numbered_tab(&mut self, nth: usize) {
		if let Some(&index) = self.numbered_tabs().get(nth) {
			self.select_tab(index);
		}
	}

	/// Activates the last numbered tab ([`Self::numbered_tabs`]; cmux's
	/// ⌘9).
	pub fn select_last_numbered_tab(&mut self) {
		if let Some(&index) = self.numbered_tabs().last() {
			self.select_tab(index);
		}
	}

	/// Where the active tab sits among the current space's tabs, with them.
	fn space_position(&self) -> (Vec<usize>, Option<usize>) {
		let tabs = self.space_tabs(self.space);
		let at = tabs.iter().position(|&i| i == self.nav.active);
		(tabs, at)
	}

	/// The index of the current space's tab `step` places along from the
	/// active one, wrapping: what [`Self::cycle_tab`] activates (the tab swipe
	/// names it before it does).
	pub fn cycled_tab(&self, step: isize) -> Option<usize> {
		let (tabs, at) = self.space_position();
		let n = isize::try_from(tabs.len()).ok().filter(|&n| n > 0)?;
		let from = at.and_then(|a| isize::try_from(a).ok()).unwrap_or(0);
		let to = usize::try_from((from + step).rem_euclid(n)).unwrap_or(0);
		tabs.get(to).copied()
	}

	/// Activates the current space's tab `step` places along, wrapping.
	pub fn cycle_tab(&mut self, step: isize) {
		if let Some(index) = self.cycled_tab(step) {
			self.select_tab(index);
		}
	}

	/// The index of the tab `step` places along from the active one across
	/// every space's tabs: in vertical tab mode, in the vertical list's
	/// host-grouped order ([`Self::listed_spaces`]); otherwise in switcher
	/// order. Past a space's last tab comes the next space's first, wrapping
	/// after the last space.
	pub fn cycled_tab_across(&self, step: isize) -> Option<usize> {
		let spaces = if self.settings.tabs == TabOrientation::Vertical {
			self.listed_spaces()
		} else {
			self.spaces.iter().collect()
		};
		let tabs: Vec<usize> = spaces
			.into_iter()
			.flat_map(|space| self.space_tabs(space.id))
			.collect();
		let n = isize::try_from(tabs.len()).ok().filter(|&n| n > 0)?;
		let at = tabs.iter().position(|&i| i == self.nav.active);
		let from = at.and_then(|a| isize::try_from(a).ok()).unwrap_or(0);
		let to = usize::try_from((from + step).rem_euclid(n)).unwrap_or(0);
		tabs.get(to).copied()
	}

	/// Activates the tab `step` places along across sessions, wrapping
	/// ([`Self::cycled_tab_across`]): switches session at either end of one.
	pub fn cycle_tab_across(&mut self, step: isize) {
		if let Some(index) = self.cycled_tab_across(step) {
			self.select_tab(index);
		}
	}

	/// Moves the active tab `step` places along its space's tabs, wrapping.
	pub fn move_tab(&mut self, step: isize) {
		let (slots, Some(at)) = self.space_position() else {
			return;
		};
		let Some(n) = isize::try_from(slots.len()).ok().filter(|&n| n > 1) else {
			return;
		};
		let from = isize::try_from(at).unwrap_or(0);
		let to = usize::try_from((from + step).rem_euclid(n)).unwrap_or(0);
		let id = self.tabs[self.nav.active].id;
		self.move_tab_to(id, to);
	}

	/// Moves tab `id` to place `nth` (clamped to the last) among its
	/// space's tabs, the others keeping their order and the active tab
	/// staying active (a tab dragged in a tab list).
	pub fn move_tab_to(&mut self, id: u64, nth: usize) {
		let Some(space) = self.tab_by_id(id).map(|t| t.space) else {
			return;
		};
		let slots = self.space_tabs(space);
		let Some(from) = slots.iter().position(|&i| self.tabs[i].id == id) else {
			return;
		};
		let to = nth.min(slots.len() - 1);
		if from == to {
			return;
		}
		let active = self.tabs.get(self.nav.active).map(|t| t.id);
		// The space's tabs may sit between other spaces' in `tabs`: the
		// moved one steps along its own slots only.
		if from < to {
			for k in from..to {
				self.tabs.swap(slots[k], slots[k + 1]);
			}
		} else {
			for k in (to..from).rev() {
				self.tabs.swap(slots[k], slots[k + 1]);
			}
		}
		if let Some(at) = active.and_then(|a| self.tab_index(a)) {
			self.nav.active = at;
		}
		self.touch();
	}

	/// Moves the whole tab to the end of `space`, keeping the current
	/// session and other active tab. Moving its active tab selects a
	/// neighbor in the source session, or leaves it empty. A tab moved into
	/// the current session while that is empty becomes its active one.
	///
	/// Returns false for a missing tab or space, the same space, or
	/// another host (programs cannot move machines).
	pub fn move_tab_to_space(&mut self, id: u64, space: u64) -> bool {
		let Some(at) = self.tab_index(id) else {
			return false;
		};
		let from = self.tabs[at].space;
		if from == space || self.space_of(space).is_none() || self.off_host(id, space) {
			return false;
		}
		let active = if self.tab().is_some_and(|t| t.id == id) {
			self.tabs[at + 1..]
				.iter()
				.find(|t| t.space == from)
				.or_else(|| self.tabs[..at].iter().rfind(|t| t.space == from))
				.map(|t| t.id)
		} else {
			self
				.tab()
				.map(|t| t.id)
				.or_else(|| (space == self.space).then_some(id))
		};
		let mut tab = self.tabs.remove(at);
		tab.space = space;
		self.tabs.push(tab);
		self.nav.active = active.and_then(|id| self.tab_index(id)).unwrap_or(0);
		if self.nav.recent.get(&from) == Some(&id) {
			self.nav.recent.remove(&from);
		}
		self.touch();
		true
	}

	// ------------------------------------------------------------ spaces

	/// The current space.
	pub fn current_space(&self) -> &Space {
		self
			.spaces
			.iter()
			.find(|s| s.id == self.space)
			.unwrap_or(&self.spaces[0])
	}

	/// Space `id`.
	pub fn space_of(&self, id: u64) -> Option<&Space> {
		self.spaces.iter().find(|s| s.id == id)
	}

	/// The spaces in the vertical tab list's order: by host (in host
	/// order), then in switcher order.
	pub fn listed_spaces(&self) -> Vec<&Space> {
		let rank = |host: hosts::HostId| {
			self
				.hosts()
				.iter()
				.position(|h| h.id == host)
				.unwrap_or(usize::MAX)
		};
		let mut spaces: Vec<&Space> = self.spaces.iter().collect();
		spaces.sort_by_key(|sp| rank(hosts::host_of(sp.id)));
		spaces
	}

	/// Indices into [`Self::tabs`] of space `space`'s tabs, in tab order.
	pub fn space_tabs(&self, space: u64) -> Vec<usize> {
		self
			.tabs
			.iter()
			.enumerate()
			.filter(|(_, t)| t.space == space)
			.map(|(i, _)| i)
			.collect()
	}

	/// Notes which tab the current space shows, for switching back.
	fn remember(&mut self) {
		if let Some(id) = self.tab().map(|t| t.id) {
			self.nav.recent.insert(self.space, id);
		}
	}

	/// Switches to space `id`, back to the tab it showed last.
	pub fn switch_space(&mut self, id: u64) {
		if self.space_of(id).is_none() {
			return;
		}
		if id != self.space {
			self.remember();
			self.space = id;
		}
		let recent = self
			.nav
			.recent
			.get(&id)
			.and_then(|&tab| self.tab_index(tab));
		if let Some(index) = recent.or_else(|| self.space_tabs(id).first().copied()) {
			self.nav.active = index;
		}
		self.touch();
	}

	/// Creates a space named `name` (`None` or blank: a random two-word
	/// name), switches to it and opens its first tab; returns its id.
	pub fn new_space(&mut self, name: Option<String>) -> u64 {
		self.new_space_in(name, None)
	}

	/// Creates and shows a session whose first tab starts in `cwd` (default:
	/// new-tab directory).
	pub fn new_space_in(&mut self, name: Option<String>, cwd: Option<PathBuf>) -> u64 {
		let name = name
			.map(|n| n.trim().to_owned())
			.filter(|n| !n.is_empty())
			.unwrap_or_else(|| self.random_name());
		let id = self.id();
		self.spaces.push(Space {
			id,
			name,
			key: webdata::space_key(),
			locked: false,
			protected: Vec::new(),
			folded: false,
			note: None,
			park: Park::default(),
		});
		self.switch_space(id);
		let cwd = cwd.unwrap_or_else(|| self.tab_dir());
		self.new_tab_in(cwd);
		id
	}

	/// Renames space `id` (blank names are ignored).
	pub fn rename_space(&mut self, id: u64, name: String) {
		let name = name.trim();
		if name.is_empty() {
			return;
		}
		if let Some(space) = self.spaces.iter_mut().find(|s| s.id == id) {
			name.clone_into(&mut space.name);
			self.touch();
		}
	}

	/// Moves space `id` to place `nth` (clamped to the last) among its
	/// host's spaces, the others keeping their order (a session dragged in
	/// the vertical tab list): the switcher order, which the saved
	/// structure keeps.
	pub fn move_space_to(&mut self, id: u64, nth: usize) {
		let host = hosts::host_of(id);
		let slots: Vec<usize> = self
			.spaces
			.iter()
			.enumerate()
			.filter(|(_, s)| hosts::host_of(s.id) == host)
			.map(|(i, _)| i)
			.collect();
		let Some(from) = slots.iter().position(|&i| self.spaces[i].id == id) else {
			return;
		};
		let to = nth.min(slots.len() - 1);
		if from == to {
			return;
		}
		// Other hosts' spaces may sit between this host's in `spaces`: the
		// moved one steps along its own host's slots only.
		if from < to {
			for k in from..to {
				self.spaces.swap(slots[k], slots[k + 1]);
			}
		} else {
			for k in (to..from).rev() {
				self.spaces.swap(slots[k], slots[k + 1]);
			}
		}
		self.touch();
	}

	/// Moves space `space` `step` places along its host's spaces, wrapping.
	pub fn move_space(&mut self, space: u64, step: isize) {
		let ids: Vec<u64> = self
			.host_spaces(hosts::host_of(space))
			.iter()
			.map(|s| s.id)
			.collect();
		let Some(at) = ids.iter().position(|&s| s == space) else {
			return;
		};
		let Some(n) = isize::try_from(ids.len()).ok().filter(|&n| n > 1) else {
			return;
		};
		let from = isize::try_from(at).unwrap_or(0);
		let to = usize::try_from((from + step).rem_euclid(n)).unwrap_or(0);
		self.move_space_to(space, to);
	}

	/// Closes space `id` and ends its tabs' and parked panes' programs.
	/// Closing the current space powers the window off ([`Self::power_off`])
	/// and goes back to the space the window showed before it
	/// ([`Self::came_from`]), else to the next one in the list (else the
	/// previous); closing the only space leaves it open and empty. Another space
	/// goes without a power-off: the window shows the same. A space that goes
	/// tells the window's plugins (`session_ended`).
	pub fn close_space(&mut self, id: u64) {
		let Some(at) = self.spaces.iter().position(|s| s.id == id) else {
			return;
		};
		self.power_off |= self.space == id;
		while let Some(&index) = self.space_tabs(id).last() {
			self.drop_tab(index);
		}
		let parked: Vec<u64> = self.spaces[at].park.cards().collect();
		self.end(&parked);
		self.nav.recent.remove(&id);
		self.nav.last_dirs.remove(&id);
		if self.spaces.len() == 1 {
			self.touch();
			return;
		}
		let gone = self.spaces.remove(at);
		let shown = self.space == id;
		if shown {
			let next = self
				.came_from(id)
				.unwrap_or_else(|| self.spaces[at.min(self.spaces.len() - 1)].id);
			self.space = next;
			self.switch_space(next);
		}
		self
			.plugin
			.events
			.push(crate::plugins::Event::SessionEnded { session: id, name: gone.name, shown });
		self.touch();
	}

	/// Closes every space left without tabs and parked panes
	/// ([`Self::close_space`]) while [`Settings::close_empty_sessions`] asks
	/// for it, locked ones and the last one aside. The current space goes
	/// last, so of spaces all empty it is the one that stays.
	pub fn close_empty_spaces(&mut self) {
		if !self.settings.close_empty_sessions {
			return;
		}
		let tabs = &self.tabs;
		let mut empty: Vec<u64> = self
			.spaces
			.iter()
			.filter(|s| !s.locked && s.park.is_empty() && !tabs.iter().any(|t| t.space == s.id))
			.map(|s| s.id)
			.collect();
		empty.sort_by_key(|&id| id == self.space);
		for id in empty {
			if self.spaces.len() > 1 {
				tracing::debug!(id, "empty session closed");
				self.close_space(id);
			}
		}
	}

	/// The space to show once space `gone` ends: the one this window showed
	/// most recently before it that is still there.
	fn came_from(&self, gone: u64) -> Option<u64> {
		self
			.nav
			.visited
			.iter()
			.rev()
			.copied()
			.find(|&id| id != gone && self.space_of(id).is_some())
	}

	/// Where space `id` goes in a switcher list (lower first): the space
	/// shown before the current one, then the current one (so the first
	/// pick switches back), then the rest most recently shown first; spaces
	/// never shown last.
	pub fn switcher_rank(&self, id: u64) -> usize {
		let Some(age) = self.nav.visited.iter().rev().position(|&v| v == id) else {
			return usize::MAX;
		};
		let current = self.nav.visited.iter().rev().position(|&v| v == self.space);
		match current {
			Some(0) if age <= 1 => 1 - age,
			_ => age,
		}
	}

	/// A fresh two-word name no space has yet ("drifting cedar").
	fn random_name(&mut self) -> String {
		loop {
			let pick = |state: &mut u64, words: &'static [&'static str]| -> &'static str {
				let n = u64::try_from(words.len()).unwrap_or(1);
				words[usize::try_from(splitmix(state) % n).unwrap_or(0)]
			};
			let name =
				format!("{} {}", pick(&mut self.names, ADJECTIVES), pick(&mut self.names, NOUNS));
			if !self.spaces.iter().any(|s| s.name == name) {
				return name;
			}
		}
	}

	/// Names the active tab (`None` or blank: back to its pane's label).
	pub fn rename_tab(&mut self, name: Option<&str>) {
		if let Some(id) = self.tab().map(|t| t.id) {
			self.name_tab(id, name);
		}
	}

	/// Names tab `id`, active or not (`None` or blank: back to its pane's
	/// label).
	pub fn name_tab(&mut self, id: u64, name: Option<&str>) {
		let name = name
			.map(str::trim)
			.filter(|n| !n.is_empty())
			.map(str::to_owned);
		if let Some(tab) = self.tab_by_id_mut(id) {
			tab.name = name;
		}
		self.touch();
	}

	/// Labels tab `id` with `color` (`None`: back to none).
	pub fn color_tab(&mut self, id: u64, color: Option<TabColor>) {
		if let Some(tab) = self.tab_by_id_mut(id) {
			tab.color = color;
		}
		self.touch();
	}

	/// Holds tab `id` to `limits` (none: lifts them): its programs restart,
	/// each in the tab's sandbox with the new ceilings, or outside any, and
	/// go on with the chats they ran. Asks nothing; `view::guard::limit`
	/// confirms first. On a Mac, a tab of this machine given limits registers
	/// Tern's limits helper ([`crate::limits::register_helper`]).
	pub fn limit_tab(&mut self, id: u64, limits: Limits) {
		let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
			return;
		};
		if tab.limits == limits {
			return;
		}
		tracing::debug!(id, ?limits, "tab limits changed");
		if !limits.is_none() && !self.ephemeral && hosts::on_this_machine(hosts::host_of(id)) {
			crate::limits::register_helper();
		}
		tab.limits = limits;
		let blocks = tab.blocks();
		for id in blocks {
			if let Some(pane) = self.pane_mut(id) {
				pane.reopens = Some(hosts::native(id));
			}
			self.restart(id);
			// One that reached no daemon leaves its next restart a fresh start.
			if let Some(pane) = self.pane_mut(id) {
				pane.reopens = None;
			}
		}
		self.touch();
	}

	/// The most tab `id`'s resource ceilings can be on its host, or why they
	/// cannot be set there (phrased for the tab menu): a host not connected,
	/// or whose Tern predates them.
	pub fn limits_room(&self, id: u64) -> Result<Room, String> {
		let host = hosts::host_of(id);
		let name = self.host(host).map_or_default(|h| h.name.clone());
		match self.host(host).and_then(|h| h.link.client()) {
			Some(client) if client.runs_limits() => client.room().ok_or_else(|| {
				stencil_i18n::tr!(
					"cli.session.runs_no_programs",
					name = stencil_i18n::Arg::display(&name),
				)
			}),
			Some(_) if hosts::on_this_machine(host) => Err(
				stencil_i18n::tr!("cli.session.needs_a_newer_session_daemon_run_restart").into_owned(),
			),
			Some(_) => {
				let old = crate::view::hosts::too_old(&name, "limit its tabs");
				Err(format!("{}. {}", old.title, old.detail))
			},
			// Headless sessions offer every machine the same, so their output
			// does not depend on this one.
			None if hosts::on_this_machine(host) && self.ephemeral => Ok(HEADLESS_ROOM),
			None if hosts::on_this_machine(host) => crate::limits::this_room().ok_or_else(|| {
				stencil_i18n::tr!("cli.session.tern_runs_no_programs_here").into_owned()
			}),
			None => Err(stencil_i18n::tr!(
				"cli.session.not_connected_to",
				name = stencil_i18n::Arg::display(&name),
			)),
		}
	}

	/// Names the active tab after its panes (Tidy tab title,
	/// [`Self::tidy_name`]). Returns the name and the title it replaced;
	/// renaming undoes it.
	pub fn tidy_tab_title(&mut self) -> Option<(String, String)> {
		let tab = self.tab()?;
		let before = self.tab_title(tab);
		let name = self.tidy_name(tab.id)?;
		self.rename_tab(Some(&name));
		Some((name, before))
	}

	/// What Tidy tab title names tab `id`: the focused pane's
	/// [`program::tidy`] label, then another pane's when it differs (`nvim
	/// notes.md · btop`); `None` when that is its title already, so tidying
	/// would change nothing. The rename field offers it too (`view::menus`).
	pub fn tidy_name(&self, id: u64) -> Option<String> {
		let tab = self.tab_by_id(id)?;
		let mut labels: Vec<String> = Vec::new();
		let order = std::iter::once(tab.focus).chain(tab.root.leaves());
		for label in order.filter_map(|id| self.pane(id)).map(program::tidy) {
			if !labels.contains(&label) {
				labels.push(label);
			}
		}
		labels.truncate(2);
		let name = labels.join(" · ");
		(!name.is_empty() && name != self.tab_title(tab)).then_some(name)
	}

	/// Wakes the session to consume its updates.
	pub fn waker(&self) -> Wake {
		self.wakes.wake.clone()
	}

	/// Delivers directly to a window consumer, or wakes the standalone caller.
	pub(crate) fn waker_for(&self, capability: Capability) -> Wake {
		self
			.wakes
			.bus
			.as_ref()
			.map_or_else(|| self.waker(), |bus| bus.waker(capability))
	}

	/// The tab shown before the current one (Show previous tab), while it
	/// is open.
	pub fn previous_tab(&self) -> Option<usize> {
		let id = self.nav.previous_tab?;
		self.tab_index(id)
	}

	/// Shows the tab shown before the current one (switching sessions when
	/// it belongs to another); pressed again, comes back. False without one.
	pub fn show_previous_tab(&mut self) -> bool {
		let Some(index) = self.previous_tab() else {
			return false;
		};
		self.select_tab(index);
		true
	}

	// ------------------------------------------------------- moving panes

	/// Takes pane `pane` out of its tab without ending it: its split
	/// collapses, or its tab goes when it was the only pane (a `PiP` just
	/// leaves its owner, a sheet or tile its plane). Returns the `PiPs` it
	/// owned, which travel with it: what floated over it, or hung off it on
	/// a plane ([`Self::lift`]).
	fn detach(&mut self, pane: u64) -> Vec<crate::layout::Pip> {
		let Some(at) = self.tab_of(pane) else {
			return Vec::new();
		};
		if self.take_glimpse(at, pane).is_some() {
			return Vec::new();
		}
		if let Some(tiles) = self.lift(at, pane) {
			return tiles;
		}
		let tab = &mut self.tabs[at];
		if let Some(owner) = tab.pip(pane).map(|p| p.owner) {
			tab.pips.retain(|p| p.pane != pane);
			if tab.focus == pane {
				tab.focus = owner;
			}
			return Vec::new();
		}
		let carried: Vec<crate::layout::Pip> = tab.pips.extract_if(.., |p| p.owner == pane).collect();
		// Focus on the pane or on a PiP traveling with it leaves the tab.
		let focus_leaves = tab.focus == pane || carried.iter().any(|p| p.pane == tab.focus);
		if tab.root == Node::Leaf(pane) {
			let gone = self.tabs.remove(at);
			self
				.plugin
				.events
				.push(crate::plugins::Event::TabClosed { tab: gone.id });
			if self.nav.active > at {
				self.nav.active -= 1;
			}
			return carried;
		}
		let previous = tab.root.cycle(pane, -1);
		tab.root.remove(pane);
		tab.zoomed = false;
		if focus_leaves {
			tab.focus = previous.unwrap_or(pane);
		}
		carried
	}

	/// Moves pane `pane` to `place` beside or onto pane `target`, in its own
	/// tab or another (a tab left empty closes); it takes the destination tab's
	/// focus, its `PiPs` travel with it. `Place::Float` floats it over `target`
	/// instead (see [`Self::float`]); a `PiP` moved beside a pane docks there.
	/// False, nothing changed, for a drop onto itself or onto a `PiP`, unknown
	/// panes, a pane on another host (its program cannot move machines) or a
	/// block that has its tab to itself, moved or dropped onto
	/// ([`Self::indivisible`]). Onto a Workplane or a block on one, a pane
	/// lies there as a sheet ([`Self::lay`]), or, floated onto a sheet,
	/// hangs off it ([`Self::hang`]); a block on a plane takes no other's
	/// place ([`Place::Swap`]).
	/// A parked pane is dealt there ([`Self::deal_onto`]); the glimpse lands
	/// as a block opened there would ([`Self::land_glimpse`]).
	pub fn move_pane(&mut self, pane: u64, target: u64, place: Place) -> bool {
		if let Some(plane) = self.workplane_of(target) {
			return match place {
				Place::Float(_) if target != plane => self.hang(pane, target),
				_ => self.lay(pane, plane, None),
			};
		}
		if self.indivisible(pane)
			|| self.indivisible(target)
			|| (matches!(place, Place::Swap) && self.on_plane(pane))
		{
			return false;
		}
		if self.parked(pane) {
			return self.deal_onto(pane, target, place);
		}
		if self.is_glimpse(pane) {
			return self.land_glimpse(target, place);
		}
		let (Some(from), Some(to)) = (self.tab_of(pane), self.tab_of(target)) else {
			return false;
		};
		if pane == target
			|| hosts::host_of(pane) != hosts::host_of(target)
			|| self.tabs[to].pip(target).is_some()
		{
			return false;
		}
		if let Place::Float(corner) = place {
			return self.float_onto(pane, target, corner);
		}
		let split = self.id_on(hosts::host_of(pane));
		if self.tabs[from].pip(pane).is_some() {
			let Place::Edge(dir) = place else {
				return false;
			};
			if from == to {
				return self.dock_pip(pane, Some(target), Some(dir), None);
			}
			self.detach(pane);
			let Some(to) = self.tab_of(target) else {
				return false;
			};
			self.tabs[to].root.insert(target, pane, split, dir);
			self.tabs[to].zoomed = false;
		} else if from == to {
			if !self.tabs[to].root.move_pane(pane, target, place, split) {
				return false;
			}
			self.tabs[to].zoomed = false;
		} else if let Place::Edge(dir) = place {
			let carried = self.detach(pane);
			let Some(to) = self.tab_of(target) else {
				return false;
			};
			self.tabs[to].root.insert(target, pane, split, dir);
			self.tabs[to].pips.extend(carried);
			self.tabs[to].zoomed = false;
		} else {
			self.tabs[from].root.replace(pane, target);
			self.tabs[to].root.replace(target, pane);
			// Each carries its PiPs into the other's tab.
			let (mine, stay) = std::mem::take(&mut self.tabs[from].pips)
				.into_iter()
				.partition::<Vec<_>, _>(|p| p.owner == pane);
			self.tabs[from].pips = stay;
			let (theirs, stay) = std::mem::take(&mut self.tabs[to].pips)
				.into_iter()
				.partition::<Vec<_>, _>(|p| p.owner == target);
			self.tabs[to].pips = stay;
			self.tabs[from].pips.extend(theirs);
			self.tabs[to].pips.extend(mine);
			for (at, gone, came) in [(from, pane, target), (to, target, pane)] {
				let tab = &mut self.tabs[at];
				tab.zoomed = false;
				if tab.focus == gone {
					tab.focus = came;
				}
			}
		}
		if let Some(at) = self.tab_of(pane) {
			self.tabs[at].focus = pane;
		}
		self.touch();
		true
	}

	/// Floats pane `pane` (a leaf or a `PiP`, of any tab on its host) over
	/// leaf `target` in `corner`; its tab's focus goes to `target`, without
	/// revealing it.
	fn float_onto(&mut self, pane: u64, target: u64, corner: crate::layout::Corner) -> bool {
		let (Some(from), Some(to)) = (self.tab_of(pane), self.tab_of(target)) else {
			return false;
		};
		if from == to {
			return if self.tabs[from].pip(pane).is_some() {
				self.place_pip(pane, target, corner) && {
					self.tabs[from].focus = target;
					self.touch();
					true
				}
			} else {
				self.float(pane, Some(target), Some(corner))
			};
		}
		let size = self
			.pip(pane)
			.map(|p| p.size)
			.or_else(|| self.pane(pane).map(pip::default_size));
		let mut carried = self.detach(pane);
		let raised = self.id_on(hosts::host_of(pane));
		let Some(to) = self.tab_of(target) else {
			return false;
		};
		// A PiP never owns PiPs: the moved pane's follow the target.
		crate::layout::rebind(&mut carried, pane, target);
		let tab = &mut self.tabs[to];
		tab.pips.extend(carried);
		tab.pips.push(crate::layout::Pip {
			pane,
			owner: target,
			corner,
			size: size.unwrap_or(pip::TERMINAL_SIZE),
			focus_size: None,
			stashed: None,
			raised,
			home: None,
			natural: None,
		});
		tab.zoomed = false;
		tab.focus = target;
		self.touch();
		true
	}

	/// Moves pane `pane` (a block or a parked pane) into tab `index` (of any
	/// session), where automatic placement puts a block opened beside that
	/// tab's focused pane ([`Self::placement`]). False when it is already
	/// there, or the tab is on another host (which toasts why).
	pub fn move_pane_to_tab(&mut self, pane: u64, index: usize) -> bool {
		let Some((target, space)) = self
			.tabs
			.get(index)
			.filter(|t| !t.holds(pane))
			.map(|t| (t.focused_leaf(), t.space))
		else {
			return false;
		};
		if (self.tab_of(pane).is_none() && !self.parked(pane))
			|| self.off_host(pane, space)
			|| !self.move_pane(pane, target, Place::Edge(Dir::Right))
		{
			return false;
		}
		// Split off `target` (not laid on a plane): placed again by the rules.
		if let Some(at) = self
			.tab_of(pane)
			.filter(|&at| self.tabs[at].root.contains(pane))
		{
			self.tabs[at].root.remove(pane);
			let place = self.placement(target);
			let split = self.id_on(hosts::host_of(pane));
			self.tabs[at].root.place(place, pane, split);
		}
		true
	}

	/// Moves pane `pane` out into a tab of its own in its session (with its
	/// `PiPs`; a parked pane, in its deck's session). False when it already
	/// is its tab's only pane.
	pub fn move_pane_to_new_tab(&mut self, pane: u64) -> bool {
		let Some(space) = self.pane_space(pane) else {
			return false;
		};
		self.move_pane_to_space(pane, space)
	}

	/// Moves pane `pane` (with its `PiPs`; or a parked pane) into a new last
	/// tab of space `space` without revealing it; a pane alone in its tab
	/// takes the tab along (its name and color), as a parked pane gets back
	/// the name and color of the tab it was alone in ([`park::Park::labels`]).
	/// False, nothing changed, for unknown panes or spaces, a tab's only pane
	/// into its own space, or a space on another host (which toasts why: its
	/// program cannot move machines).
	pub fn move_pane_to_space(&mut self, pane: u64, space: u64) -> bool {
		let at = self.tab_of(pane);
		if (at.is_none() && !self.parked(pane))
			|| self.space_of(space).is_none()
			|| self.off_host(pane, space)
		{
			return false;
		}
		let (pips, label) = match at {
			Some(at) if self.tabs[at].root == Node::Leaf(pane) => {
				return self.move_tab_to_space(self.tabs[at].id, space);
			},
			Some(_) => (self.detach(pane), None),
			None => (Vec::new(), self.take_parked(pane)),
		};
		let id = self.id_on(hosts::host_of(pane));
		let mut tab = Tab { pips, ..Tab::alone(id, space, pane) };
		if let Some(label) = label {
			tab.name = label.name;
			tab.color = label.color;
		}
		self.push_tab(tab);
		self.touch();
		true
	}

	/// Whether pane `pane` runs on another host than space `space`; then it
	/// toasts that the pane cannot go there (its program cannot move
	/// machines).
	fn off_host(&mut self, pane: u64, space: u64) -> bool {
		let (from, to) = (hosts::host_of(pane), hosts::host_of(space));
		if from == to {
			return false;
		}
		let name = |host| {
			self
				.host(host)
				.map_or_else(|| String::from("?"), |h| h.name.clone())
		};
		let sub = format!("{} → {}", name(from), name(to));
		self.out.toasts.push(Toast {
			level: ToastLevel::Info,
			text: stencil_i18n::tr!("cli.session.panes_can_t_move_to_another_host").into_owned(),
			sub,
			pane: None,
		});
		true
	}

	/// Moves the focused pane past its neighbor in direction `dir` (⌃⌥
	/// arrows), or with none there to that edge of the tab. False when it
	/// cannot go further.
	pub fn move_focused(&mut self, dir: Dir) -> bool {
		let Some(tab) = self.tab() else {
			return false;
		};
		if tab.pip(tab.focus).is_some() {
			return self.move_focused_pip(dir);
		}
		let focus = tab.focus;
		if let Some(next) = tab.root.neighbor(focus, dir) {
			let moved = self.move_pane(focus, next, Place::Edge(dir));
			if moved {
				self.focus(focus);
			}
			return moved;
		}
		let split = self.id();
		let docked = self.tab_mut().is_some_and(|t| {
			t.zoomed = false;
			t.root.dock(focus, dir, split)
		});
		if docked {
			self.touch();
		}
		docked
	}

	/// A sample of the surface clock (TSP chunk timeouts, `elapsed` ages):
	/// since the window started with its measurement instant, fixed at 0
	/// in ephemeral sessions.
	pub fn surface_clock(&self) -> SurfaceClock {
		self
			.clock_origin
			.map_or(SurfaceClock::Fixed(0), SurfaceClock::realtime_since)
	}

	/// Turns native program surfaces on or off and saves it; off, programs
	/// asking from now on paint cells.
	pub fn toggle_native_surfaces(&mut self) {
		self.settings.native_surfaces = !self.settings.native_surfaces;
		self.save_settings();
		let stencil_term::SurfaceEnv { dark, reduce_motion, .. } = self.looks.surfaces;
		self.set_surface_view(dark, reduce_motion);
	}

	/// Sets surface Markdown headings (`None`: the chat style's) and saves it.
	pub fn set_surface_headings(&mut self, headings: Option<Headings>) {
		self.settings.surface_headings = headings;
		self.save_settings();
	}

	/// Sets surface Markdown colors (`None`: the chat style's) and saves it.
	pub fn set_surface_md_colors(&mut self, colors: Option<MarkdownColors>) {
		self.settings.surface_md_colors = colors;
		self.save_settings();
	}

	/// Switches surface edits between inline and split and saves it.
	pub fn toggle_surface_diffs(&mut self) {
		self.settings.surface_diffs = self.settings.surface_diffs.next();
		self.save_settings();
	}

	/// Turns folding agent work in chat transcripts on or off and saves it
	/// (the palette's "Fold work" and Settings call it).
	pub fn toggle_surface_fold_work(&mut self) {
		self.settings.surface_fold_work = !self.settings.surface_fold_work;
		self.save_settings();
	}

	/// Turns folding thoughts in chat transcripts on or off and saves it (the
	/// palette's "Fold thinking" and Settings call it).
	pub fn toggle_surface_fold_thinking(&mut self) {
		self.settings.surface_fold_thinking = !self.settings.surface_fold_thinking;
		self.save_settings();
	}

	/// Switches omp's composer between plain text and Markdown and saves it.
	pub fn toggle_composer_text(&mut self) {
		self.settings.composer_text = self.settings.composer_text.next();
		self.save_settings();
	}

	/// Draws chat transcripts on surfaces in `chat` and saves it.
	pub fn set_surface_chat(&mut self, chat: Chat) {
		self.settings.surface_chat = chat;
		self.save_settings();
	}

	/// Turns the native prompt on or off for shells started from now on and
	/// saves it.
	pub fn toggle_native_prompt(&mut self) {
		self.settings.native_prompt = !self.settings.native_prompt;
		self.save_settings();
	}

	/// Starts the native prompt from preset `style` (or the user's p10k
	/// config): every part goes back to the preset's but whether past
	/// prompts collapse. Saves it; every terminal follows.
	pub fn set_prompt_style(&mut self, style: stencil_term::PromptStyle) {
		self.settings.prompt_style = style;
		let collapse = self.settings.prompt_parts.collapse;
		self.settings.prompt_parts =
			stencil_term::prompt_bar::design::Parts { collapse, ..Default::default() };
		self.save_settings();
	}

	/// Uses `parts` over the native prompt's preset and saves them; every
	/// terminal draws them at once.
	pub fn set_prompt_parts(&mut self, parts: stencil_term::prompt_bar::design::Parts) {
		self.settings.prompt_parts = parts;
		self.save_settings();
	}

	// ---------------------------------------------------------- settings

	/// Sets the terminal font size (clamped) and saves it; an interface
	/// following it ([`Settings::ui_font_size`] unset) follows.
	pub fn set_font(&mut self, px: u16) {
		let (min, max) = stencil_termview::FONT_RANGE;
		self.settings.font_size = px.clamp(min, max);
		self.save_settings();
	}

	/// Zooms file editors and previews without resizing the terminal or
	/// interface.
	pub fn set_editor_font(&mut self, px: u16) {
		let (min, max) = stencil_code::FONT_RANGE;
		self.settings.files.font_size = px.clamp(min, max);
		self.save_settings();
	}

	/// Zooms the text to terminal size `px`, the interface by as much
	/// ([`Settings::zoom_font`]), and saves it.
	pub fn zoom_font(&mut self, px: u16) {
		self.settings.zoom_font(px);
		self.save_settings();
	}

	/// Puts both font sizes back to the default ([`Settings::reset_font`])
	/// and saves them.
	pub fn reset_font(&mut self) {
		self.settings.reset_font();
		self.save_settings();
	}

	/// The theme the omp profile of pane `id` shows for appearance `dark`:
	/// the profile its running command, else its agent command, runs omp
	/// with ([`crate::themes::profile_of`]), resolved as omp would from
	/// Tern's environment ([`crate::themes::Source::named`]). `None` for a
	/// pane without one, or whose profile is the one Tern itself reads,
	/// which wear the window's theme.
	pub fn pane_theme(&mut self, id: u64, dark: bool) -> Option<crate::themes::Variant> {
		let source = crate::themes::Source::named(&self.omp_profile(id)?)?;
		self.themes.shown_by(source, dark).map(|t| t.variant)
	}

	/// The named omp profile pane `id` runs omp with: the profile its
	/// running command, else its agent command, names
	/// ([`crate::themes::profile_of`]); `None` for the default profile or a
	/// pane running no omp.
	pub fn omp_profile(&self, id: u64) -> Option<String> {
		let pane = self.pane(id)?;
		let line = pane
			.commands
			.running
			.as_ref()
			.map(|r| r.line.as_str())
			.filter(|l| !l.is_empty())
			.or(pane.agent.command.as_deref())?;
		crate::themes::profile_of(line)
	}

	/// The pull request of the branch pane `id` works on, while it shows an
	/// omp chat on this machine ([`crate::pulls`]).
	pub fn pull_of(&self, id: u64) -> Option<&crate::pulls::Pull> {
		let pane = self.pane(id)?;
		let branch = self.checkout(pane)?.summary.branch.as_deref()?;
		self.pulls.get(&pane.dir.path, branch)
	}

	/// What pane `id`'s omp chat shows in its composer bar beside its
	/// directory ([`tern_surface::Tags`]): its omp profile (empty for
	/// the default one), its checkout and its branch's pull request;
	/// nothing for a pane showing no omp chat.
	pub fn chat_tags(&self, id: u64) -> ChatTags {
		if !self.pane(id).is_some_and(Pane::shows_omp) {
			return ChatTags::default();
		}
		ChatTags {
			profile: self.omp_profile(id).unwrap_or_default(),
			pull:    self.pull_of(id).cloned(),
			git:     self
				.shows_checkout(id)
				.then(|| self.git_of(id).map(crate::gitinfo::chip))
				.flatten(),
		}
	}

	/// Sets the appearance (system, light, dark) and saves it.
	pub fn set_appearance(&mut self, appearance: ThemePref) {
		self.settings.theme = appearance;
		self.save_settings();
	}

	/// The catalog index of the look appearance `dark` wears: of Tern's own
	/// choice, else of omp's ([`crate::themes::Themes::chosen`]).
	pub fn theme(&self, dark: bool) -> usize {
		let pinned = if dark {
			&self.settings.theme_dark
		} else {
			&self.settings.theme_light
		};
		self.themes.chosen(dark, pinned.as_deref())
	}

	/// Keeps look `index`'s theme for the look's own appearance (Tern stops
	/// following omp's choice for it) and saves it.
	pub fn set_theme(&mut self, index: usize) {
		let Some((id, dark)) = self.themes.get(index).map(|t| (t.id.clone(), t.dark)) else {
			return;
		};
		let slot = if dark {
			&mut self.settings.theme_dark
		} else {
			&mut self.settings.theme_light
		};
		*slot = Some(id);
		self.save_settings();
	}

	/// Follows omp's theme choice again for both appearances and saves it.
	pub fn follow_omp_themes(&mut self) {
		self.settings.theme_dark = None;
		self.settings.theme_light = None;
		self.save_settings();
	}

	/// Turns copy-on-select on or off and saves it.
	pub fn toggle_copy_on_select(&mut self) {
		self.settings.copy_on_select = !self.settings.copy_on_select;
		self.save_settings();
	}

	/// Switches the window chrome and saves it.
	pub fn set_layout(&mut self, layout: Layout) {
		self.settings.layout = layout;
		self.save_settings();
	}

	/// Marks settings changed in memory without saving them (a live
	/// preview), so views re-render.
	pub fn settings_changed(&mut self) {
		self.touch();
	}

	/// Puts the tab list along the top or down the side, and saves it.
	pub fn set_tab_orientation(&mut self, tabs: TabOrientation) {
		self.settings.tabs = tabs;
		self.save_settings();
	}

	/// Sets when panes wear their headers, and saves it.
	pub fn set_pane_headers(&mut self, heads: PaneHeaders) {
		self.settings.pane_headers = heads;
		self.save_settings();
	}

	/// Sets how the widget bar sets its widgets apart, and saves it.
	pub fn set_widget_look(&mut self, look: crate::widgets::Look) {
		self.settings.widget_look = look;
		self.save_settings();
	}

	/// Puts the widget bar away, or shows it again, and saves it.
	pub fn set_widgets_hidden(&mut self, hidden: bool) {
		self.settings.widgets_hidden = hidden;
		self.save_settings();
	}

	/// Puts `widgets` in the widget bar, in order, and saves it.
	pub fn set_widgets(&mut self, widgets: Vec<crate::widgets::Placed>) {
		self.settings.widgets = widgets;
		self.save_settings();
	}

	/// Keeps Secure Keyboard Entry on whenever the window is focused, or
	/// only at password prompts again, and saves it.
	pub fn toggle_secure_keyboard_entry(&mut self) {
		self.settings.secure_keyboard_entry = !self.settings.secure_keyboard_entry;
		self.save_settings();
	}

	/// Shows or hides the desktop pet from now on, and saves it.
	pub fn set_clawdi(&mut self, on: bool) {
		if self.settings.clawdi != on {
			self.settings.clawdi = on;
			self.save_settings();
		}
	}

	/// Re-reads the saved settings (a hand-edited `settings.json`).
	pub fn reload_settings(&mut self) {
		if !self.ephemeral {
			self.settings = Settings::load();
		}
		self.apply_reloaded();
	}

	/// Takes on the settings another window of this process saved since
	/// this one last saved or took them on, so a save of its own keeps
	/// them. Returns the settings it had, when it took any on.
	pub fn follow_saved(&mut self) -> Option<Settings> {
		let (saves, settings) = crate::settings::saved_since(self.saves_seen)?;
		self.saves_seen = saves;
		let old = std::mem::replace(&mut self.settings, settings);
		self.apply_reloaded();
		Some(old)
	}

	/// Puts settings just read or taken on in effect.
	fn apply_reloaded(&mut self) {
		self.repos.configure(&self.settings.git);
		#[cfg(desktop)]
		self.agents.configure(&self.settings.agents);
		self.apply_scrollback();
		self.apply_native_prompt();
		self.apply_lenses();
		self.apply_prompt_config();
		self.apply_omp_dir();
		self.apply_background_profiling();
		self.touch();
	}

	/// Lets the background profiler follow
	/// [`crate::settings::Settings::background_profiling`] (a headless
	/// session's settings never reach it).
	fn apply_background_profiling(&self) {
		#[cfg(desktop)]
		if !self.ephemeral {
			crate::background_profile::apply(self.settings.background_profiling);
		}
	}

	/// Applies a changed [`Settings::omp_dir`]: omp's themes and theme
	/// choice come from the folder it names now (ephemeral sessions keep
	/// the built-in themes alone).
	fn apply_omp_dir(&mut self) {
		if self.ephemeral {
			return;
		}
		let source = crate::themes::Source::find(&self.settings.omp_dir);
		let wake = self.wakes.ready.then(|| self.wakes.wake.clone());
		self.themes.set_source(source, wake);
	}

	/// Whether the session leaves no files behind (headless ones): settings
	/// and screenshots are never written.
	pub const fn ephemeral(&self) -> bool {
		self.ephemeral
	}

	/// Clamps and applies a validated preference tree through the normal save
	/// pipeline.
	pub fn apply_settings(&mut self, mut settings: Settings) {
		settings.clamp();
		self.settings = settings;
		self.save_settings();
		let stencil_term::SurfaceEnv { dark, reduce_motion, .. } = self.looks.surfaces;
		self.set_surface_view(dark, reduce_motion);
	}

	/// Saves the settings (never for ephemeral sessions; written off this
	/// thread); a failure becomes an error toast, at once or from
	/// [`Self::poll`] once the write fails.
	pub fn save_settings(&mut self) {
		self.touch();
		self.repos.configure(&self.settings.git);
		#[cfg(desktop)]
		self.agents.configure(&self.settings.agents);
		self.apply_scrollback();
		self.apply_native_prompt();
		self.apply_lenses();
		self.apply_prompt_config();
		self.apply_omp_dir();
		self.apply_background_profiling();
		self.tell_viewer_settings();
		if self.ephemeral {
			return;
		}
		if let Err(error) = self.settings.save(self.wakes.wake.clone()) {
			tracing::error!(error = %error, "cannot save session settings");
			self.out.toasts.push(unsaved_toast(error.to_string()));
		}
		self.saves_seen = crate::settings::publish(&self.settings);
	}

	// ------------------------------------------------------------ output

	/// When the first held synchronized update among the panes times out
	/// ([`Terminal::sync_deadline`]); None when no pane holds one. Panes of
	/// held-back hosts are left out: [`Self::poll`] does not pump them.
	pub fn sync_deadline(&self) -> Option<Instant> {
		let held = self.held_hosts();
		let panes = self
			.panes
			.iter()
			.filter(|p| !held.contains(&hosts::host_of(p.id)))
			.filter_map(|p| p.term.as_ref()?.sync_deadline())
			.min();
		panes
			.into_iter()
			.chain(self.mirrors_sync_deadline(&held))
			.min()
	}

	/// What wakes the window when output of a pane was parsed in the
	/// background ([`Terminal::parse_in_background`]): every program pane's
	/// terminal does once a driver can wake for the result. A session with
	/// routes but no driver still parses synchronously in its explicit polls.
	#[cfg(native)]
	fn parse_wake(&self) -> Option<Wake> {
		self
			.wakes
			.bus
			.as_ref()
			.filter(|bus| bus.has_driver())
			.map(|_| self.waker())
	}

	/// Ends the window's turn with its terminals' screens
	/// ([`Terminal::release`]): those parsing in the background parse on
	/// until the window looks again. Each poll ends with it, as does each
	/// event, wake and frame of a window. A held-back host's screens stay
	/// the window's ([`Self::hold_host`]): what its programs print waits
	/// unparsed until it is let through.
	pub fn release_screens(&mut self) {
		let held = self.held_hosts();
		for pane in &mut self.panes {
			if held.contains(&hosts::host_of(pane.id)) {
				continue;
			}
			let mirrors = pane.tmux.iter_mut().flat_map(|t| &mut t.mirrors);
			let terms = pane.term.iter_mut().chain(pane.ended.iter_mut());
			for term in terms.chain(mirrors.filter_map(|m| m.term.as_mut())) {
				term.release();
			}
		}
	}

	/// Whether a pane's output waits past the last poll's parse budget, is
	/// being parsed in the background or was parsed there since the last
	/// poll ([`Terminal::backlogged`]): the window polls again each frame
	/// until it has caught up, and without frames every `BACKLOG_POLL`. So
	/// do screens and scrollback the last poll left for the next
	/// (`Session::restore_screens`).
	pub fn backlogged(&self) -> bool {
		self
			.panes
			.iter()
			.any(|p| p.term.as_ref().is_some_and(Terminal::backlogged))
			|| self.mirrors_backlogged()
			|| self.attached.restoring
	}

	/// Wakes the window to poll again after [`BACKLOG_POLL`] while a pane's
	/// output waits, so what its program raised (a status, a bell, a
	/// notice) reaches the inbox and the pet then, not when something else
	/// wakes the window. Nothing in a session without routes (headless,
	/// whose terminals parse in its polls), nor while such a wake is on its
	/// way.
	#[cfg(native)]
	fn poll_backlog_later(&self) {
		if self.wakes.bus.is_none()
			|| !self.backlogged()
			|| self.wakes.backlog_poll.swap(true, Ordering::AcqRel)
		{
			return;
		}
		let armed = Arc::clone(&self.wakes.backlog_poll);
		let wake = self.waker();
		stencil_os::io(stencil_thread::Qos::User).spawn(async move {
			tokio::time::sleep(BACKLOG_POLL).await;
			armed.store(false, Ordering::Release);
			wake.wake();
		});
	}
}

/// [`Settings::notification_filters`] parsed, kept until the rules change.
#[derive(Default)]
struct NotificationFilters {
	/// The rules parsed.
	rules:  Vec<String>,
	/// Those of them that parsed.
	parsed: Vec<stencil_term::NotificationFilter>,
}

impl NotificationFilters {
	/// Whether one of `rules` drops `n`. Rules are parsed again when they
	/// changed; one that does not parse is ignored, as in kitty, and says
	/// so in an error toast pushed to `toasts`.
	fn drops(
		&mut self,
		rules: &[String],
		n: &stencil_term::Notification,
		toasts: &mut Vec<Toast>,
	) -> bool {
		if self.rules != rules {
			self.rules = rules.to_vec();
			self.parsed.clear();
			for rule in rules {
				match stencil_term::NotificationFilter::parse(rule) {
					Ok(filter) => self.parsed.push(filter),
					Err(error) => toasts.push(Toast {
						level: ToastLevel::Error,
						text:  stencil_i18n::tr!(
							"cli.session.ignoring_notification_filter",
							rule_formatted = format!("{:?}", rule),
						),
						sub:   error.to_string(),
						pane:  None,
					}),
				}
			}
		}
		self.parsed.iter().any(|f| f.matches(n))
	}
}

mod arrangement;
mod bundled;
#[cfg(desktop)]
mod fastforward;
mod looks;
mod outbox;
mod pane;
mod poll;
mod tab;
#[cfg(native)]
pub use arrangement::Shown;
pub use arrangement::{
	Arrange, Arranged, Arrangement, Float, Grouping, Rest, TabArrangement, TabGroup, TabLayout,
	TabSpec, TabTree,
};
pub use outbox::{Clip, Completing, Outbox, Toast};
use pane::SurfaceFacts;
pub use pane::{Alert, Body, Finished, HibernatedMeta, Pane, PaneNotes, RAN, Ran, Running};
pub(crate) use pane::{ColdSearch, WakeInput, WakeQueue};
pub use poll::Polled;
pub use tab::{Space, Tab, TabColor};
pub(crate) mod attach;
pub mod board;
pub mod canvas;
pub mod carly;
pub mod chooser;
mod closed;
#[cfg(native)]
mod control;
pub mod disasm;
pub mod explorer;
pub mod file;
pub mod fullscreen;
pub mod git;
pub mod github;
pub mod glimpse;
mod handoff;
pub mod host_prefs;
pub mod hosts;
mod layout_sync;
pub mod mark;
pub mod notebook;
pub mod park;
pub mod pip;
pub mod place;
pub mod plugin;
pub mod procs;
pub mod profiler;
pub(crate) mod prompt;
mod record;
#[cfg(native)]
mod relaunch;
pub mod screen;
pub mod shell_events;
pub mod sqlite;
mod summon;
pub mod tmux;
mod tmux_cc;
mod web;
pub mod webdata;
pub mod workplane;

pub use board::BoardBlock;
pub use canvas::CanvasBlock;
pub use closed::ClosedTab;
pub use disasm::DisasmBlock;
pub use explorer::ExplorerBlock;
pub use file::FileBlock;
pub use git::GitBlock;
pub use github::GitHubBlock;
pub use glimpse::Glimpse;
pub use handoff::Handoff;
pub use notebook::NotebookBlock;
pub use park::Park;
pub use plugin::{PluginBlock, PluginPane};
pub use procs::ProcsBlock;
pub use profiler::ProfileBlock;
pub use screen::{ScreenBlock, ScreenCodec, ScreenKeys, ScreenQuality};
pub use sqlite::SqliteBlock;
pub use web::{BrowserCall, Caller, DRIVES_PAGES, Dock};
pub use workplane::WorkplaneBlock;

/// What the first space is called.
pub const DEFAULT_SPACE: &str = "Default";
/// The name generator's seed for ephemeral (headless) sessions.
const NAME_SEED: u64 = 0x5eed_7e24;
/// First words of random space names.
const ADJECTIVES: &[&str] = &[
	"amber",
	"bright",
	"calm",
	"drifting",
	"early",
	"falling",
	"gentle",
	"hidden",
	"idle",
	"jade",
	"keen",
	"lucid",
	"misty",
	"nimble",
	"open",
	"patient",
	"quiet",
	"rising",
	"silver",
	"tidal",
	"upper",
	"velvet",
	"wandering",
	"young",
];
/// Second words of random space names.
const NOUNS: &[&str] = &[
	"alder", "brook", "cedar", "delta", "ember", "fjord", "grove", "harbor", "island", "juniper",
	"kestrel", "lagoon", "meadow", "nebula", "orchard", "pine", "quarry", "ridge", "summit",
	"thicket", "upland", "valley", "willow", "yarrow",
];

/// The next value of a `SplitMix64` sequence in `state`.
const fn splitmix(state: &mut u64) -> u64 {
	*state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
	let mut z = *state;
	z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
	z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
	z ^ (z >> 31)
}

/// The toast for settings that could not be saved, saying why.
fn unsaved_toast(error: String) -> Toast {
	Toast {
		level: ToastLevel::Error,
		text:  stencil_i18n::tr!("cli.session.could_not_save_settings").into_owned(),
		sub:   error,
		pane:  None,
	}
}

/// The toast for a long command that finished out of sight in pane `id`.
fn finished_toast(id: u64, line: &str, status: i32, took: Duration) -> Toast {
	let name = if line.is_empty() {
		stencil_i18n::tr!("cli.session.command").into_owned()
	} else {
		format!("“{line}”")
	};
	let (level, text) = if status == 0 {
		(ToastLevel::Success, format!("{name} finished"))
	} else {
		(ToastLevel::Error, format!("{name} failed"))
	};
	Toast {
		level,
		text,
		sub: stencil_i18n::tr!(
			"cli.session.exit",
			status = stencil_i18n::Arg::display(&status),
			value_2 = stencil_i18n::Arg::display(&(duration(took))),
		),
		pane: Some(id),
	}
}

/// A short duration: `850ms`, `12.3s`, `4m 05s`, `1h 02m`.
pub fn duration(d: Duration) -> String {
	let ms = d.as_millis();
	match ms {
		0..1_000 => format!("{ms}ms"),
		1_000..60_000 => format!("{:.1}s", d.as_secs_f64()),
		60_000..3_600_000 => format!("{}m {:02}s", ms / 60_000, ms / 1_000 % 60),
		_ => format!("{}h {:02}m", ms / 3_600_000, ms / 60_000 % 60),
	}
}

/// The user's home directory (the filesystem root without one).
///
/// In a headless session its private home, where its programs run
/// ([`stencil_login::home::current`]: the session this thread made, else
/// the one the process made last); in a browser tab, which has none, `~`
/// for the daemon's machine to expand.
pub fn home_dir() -> PathBuf {
	if cfg!(wasm) {
		return hosts::remote_home();
	}
	#[cfg(unix)]
	if let Some(home) = stencil_login::home::current() {
		return home.path().to_owned();
	}
	stencil_os::user::home().unwrap_or_else(|| PathBuf::from("/"))
}

/// Where world commands stage fixtures (`scratch_dir().join(name)`, no
/// process id: nothing else uses it).
///
/// In a headless session its private home's `tmp`, its programs' `TMPDIR`,
/// empty when the session starts and removed with it, found as
/// [`home_dir`] finds the home; in a window the system's temporary
/// directory.
pub fn scratch_dir() -> PathBuf {
	#[cfg(unix)]
	if let Some(home) = stencil_login::home::current() {
		return home.tmp();
	}
	std::env::temp_dir()
}

#[cfg(unix)]
impl Session {
	/// The private home an ephemeral session's programs run in: whoever
	/// owns programs that outlive the session's own fields (the app, whose
	/// views start a notebook's kernel) holds it until they ended, so none
	/// writes into a home already removed.
	pub(crate) fn private_home(&self) -> Option<Arc<stencil_login::home::Home>> {
		self.private_home.clone()
	}
}

/// `path` with the home directory abbreviated to `~`.
pub fn display_path(path: &Path) -> String {
	tilde(path, &home_dir())
}

/// The word naming the program command line `line` runs, past leading
/// `NAME=value` assignments and an `env` (with its own assignments), as
/// [`crate::program::Program::of_line`] reads it: `FOO=1 agy` runs `agy`.
fn command_word_of(line: &str) -> Option<&str> {
	let assignment = |word: &str| {
		word.split_once('=').is_some_and(|(name, _)| {
			name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
				&& name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
		})
	};
	crate::program::display_command(
		line
			.split_whitespace()
			.skip_while(|word| assignment(word) || word_base(word) == "env"),
	)
}

/// Command word `word` without directories or the `-` that marks a login
/// shell ([`Pane::program_name`]).
fn word_base(word: &str) -> &str {
	word
		.rsplit('/')
		.next()
		.unwrap_or(word)
		.trim_start_matches('-')
}

/// `path` with `home` abbreviated to `~`.
fn tilde(path: &Path, home: &Path) -> String {
	match path.strip_prefix(home) {
		Ok(rest) if rest.is_empty() => String::from("~"),
		Ok(rest) => format!("~/{}", rest.display()),
		Err(_) => path.display().to_string(),
	}
}

/// Whether a window title only names `dir`: its path (absolute or
/// `~`-abbreviated) or last component, optionally after a shell's
/// `user@host:` prefix whose host is where `dir` is (`names_dir_host`):
/// another machine's `~` (an `ssh` with no shell integration, which reports
/// no directory) is another directory.
fn echoes_dir(title: &str, dir: &Path, names_dir_host: impl Fn(&str) -> bool) -> bool {
	let (host, rest) = match title.split_once(':') {
		Some((prefix, rest)) if prefix.contains('@') && !prefix.contains(char::is_whitespace) => {
			(prefix.rsplit_once('@').map(|(_, host)| host), rest.trim())
		},
		_ => (None, title),
	};
	(rest == display_path(dir) || rest == dir.display().to_string() || rest == dir_name(dir))
		&& host.is_none_or(names_dir_host)
}

/// The last component of `path` (`~` for home, `/` for the root).
pub fn dir_name(path: &Path) -> String {
	if path == home_dir() {
		return String::from("~");
	}
	path
		.file_name()
		.map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
pub(crate) mod tests;
