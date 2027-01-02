//! The controller (← Hermes `app.ts`): one inline Tern surface (role
//! `omp.session`, so Tern's chat styles apply) over one ACP agent. It
//! installs the agent's adapter when needed, spawns the agent, runs
//! `initialize` and opens a session, folds `session/update`s into the
//! transcript, sends keys to the top overlay, the completion list or the
//! composer, and renders the whole view once per batch of input; the SDK
//! diffs it into frame ops.
//!
//! Unless another render is due, the loop blocks in [`Session::next`]:
//! the agent's threads and the install thread wake it through the session's
//! [`Waker`], and Tern animates spinners and timers itself.
//!
//! A closing pane (SIGHUP; SIGTERM too, and the console's close event on
//! Windows) wakes the loop the same way and quits it as the user would
//! ([`stencil_os::hangup`]): `session/close`, then the agent stopped.

use std::{
	path::PathBuf,
	time::{Duration, Instant},
};

use flume::Receiver;
use serde::Serialize;
use serde_json::Value;
use stencil_acp::{
	Client, RpcError, acp,
	catalog::Source,
	ext::{self, legacy},
	launch, traffic,
};
use stencil_os::hangup;
use stencil_thread::{Later, Wake};
use tern_sdk::{Options, Session, Surface, SurfaceOptions, wire::feature};

use crate::{
	Exit, Launch,
	composer::Composer,
	files::Files,
	history::History,
	model::Entry,
	msg::Msg,
	osc,
	overlay::{self, Stack},
	overlays::{
		auth::{self, Method},
		completion::Completion,
	},
	paste::Paste,
	sessions::Index,
	transcript::{Limits, Transcript},
	view::{self, Main, dock::Queued},
};

mod agent;
mod answers;
mod btw;
mod commands;
mod events;
mod input;
mod news;
mod prompts;
mod quota;
mod render;
mod requests;
mod rewind;
mod session;
mod sign_in;

use agent::Installing;
use news::News;
use prompts::Steer;
use requests::{Request, Requests};
use session::Place;

/// The composer's `editor` node id (dock → the composer's column → the
/// composer → line → input).
const INPUT_ID: &str = "dock.composer.editor.line.input";
/// The dialog over the composer holding a docked question (dock → the
/// composer's column → dialog).
const DIALOG_ID: &str = "dock.composer.dialog";
/// The surface id.
const SURFACE: &str = "acp";
/// How long leaving waits for `session/close`'s answer before the agent
/// is stopped.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// How long a closing Windows console waits for the chat to quit: the
/// close, the agent's grace, and a second to spare.
const QUIT_WAIT: Duration = CLOSE_WAIT
	.saturating_add(stencil_acp::rpc::GRACE)
	.saturating_add(Duration::from_secs(1));
/// The agent id whose sign-out and session deletion reach beyond the chat.
const CLAUDE: &str = "claude";

/// Opens the chat for `launch.agent` and runs it until the user quits,
/// switches agents or asks for the agent's own interface.
pub fn run(launch: Launch) -> Exit {
	let exit = chat(launch);
	hangup::finished();
	exit
}

/// [`run`]'s chat, up to the agent stopped.
fn chat(launch: Launch) -> Exit {
	let version = launch
		.agent
		.version
		.clone()
		.unwrap_or_else(|| launch.tern_version.clone());
	let options = Options::new()
		.app(launch.agent.id.as_str())
		.version(version)
		.feature(feature::EDIT)
		.feature(feature::UNDO)
		.feature(feature::SEND);
	let surface = chat_surface(&launch.agent.name);
	// Before connecting too, so ours are what tern-sdk puts back on close.
	hangup::arm(QUIT_WAIT);
	let mut ui = match Ui::connect(options.clone(), surface) {
		Ok(Some(ui)) => ui,
		Ok(None) => return Exit::NoTsp,
		Err(err) => {
			tracing::warn!(%err, "connecting to Tern failed");
			return Exit::NoTsp;
		},
	};
	let mut app = App::new(launch, options, &mut ui);
	let wake = app.wake();
	hangup::watch(move || wake.wake());
	app.begin(&mut ui);
	loop {
		// Inputs that arrived while the last frame rendered are applied
		// together and drawn once: a long transcript makes a render cost more
		// than the gap between keys, and drawing after every key left typing
		// further and further behind.
		// Poll between picture batches. Waking ourselves instead would make
		// `next` return before reading any keys waiting at the terminal.
		let timeout = app.screen.dirty.then_some(Duration::ZERO);
		if read(&mut app, &mut ui, timeout) {
			while app.leave.exit.is_none()
				&& app.sign_in.login.is_none()
				&& read(&mut app, &mut ui, Some(Duration::ZERO))
			{}
		}
		if let Some(code) = hangup::exit_code() {
			tracing::info!(code, "hung up; leaving");
			app.sign_in.login = None;
			app.leave.hung_up = true;
			app.leave.exit = Some(Exit::Quit(code));
		}
		app.drain_install();
		app.drain_news();
		app.poll(&mut ui);
		if let Some(method) = app.sign_in.login.take() {
			let Some(next) = app.sign_in_here(ui, method) else {
				app.stop_agent();
				return Exit::Quit(1);
			};
			ui = next;
		}
		if let Some(exit) = app.leave.exit.take() {
			return app.quit(ui, exit);
		}
		if !ui.tern.is_open(ui.sf) {
			// TSP dropped the view, not the live conversation. Open a new
			// anchor and send the full view with its focus from local state.
			match ui.tern.open(chat_surface(&app.launch.agent.name)) {
				Ok(sf) => ui.sf = sf,
				Err(err) => {
					tracing::warn!(%err, "reopening the chat surface failed");
					app.leave.hung_up = true;
					return app.quit(ui, Exit::Quit(1));
				},
			}
			ui.focus = None;
			app.screen.dirty = true;
		}
		if app.screen.dirty {
			app.render(&mut ui);
		}
	}
}

/// The chat's inline surface, whether opened fresh or adopted after sign-in.
fn chat_surface(title: &str) -> SurfaceOptions {
	SurfaceOptions::inline()
		.id(SURFACE)
		.role("omp.session")
		.title(title)
}

/// Waits up to `timeout` (`None`: until something arrives) for the next
/// input and applies it to `app`; whether one came. The end of input, or a
/// failed read, quits.
fn read(app: &mut App, ui: &mut Ui, timeout: Option<Duration>) -> bool {
	match ui.tern.next(timeout) {
		Ok(Some(input)) => {
			app.input(ui, input);
			app.screen.dirty = true;
			true
		},
		Ok(None) => false,
		Err(tern_sdk::Error::InputClosed) => {
			app.leave.hung_up = true;
			app.leave.exit = Some(Exit::Quit(0));
			false
		},
		Err(err) => {
			tracing::warn!(%err, "reading the terminal failed");
			app.leave.hung_up = true;
			app.leave.exit = Some(Exit::Quit(0));
			false
		},
	}
}

/// The TSP side: the session, the surface and the caret's field.
struct Ui {
	/// The TSP session.
	tern:  Session<Msg>,
	/// The chat's surface.
	sf:    Surface,
	/// The field holding Tern's caret, as last sent.
	focus: Option<String>,
}

impl Ui {
	/// Connects and opens the surface; `Ok(None)` without TSP.
	fn connect(options: Options, surface: SurfaceOptions) -> Result<Option<Self>, tern_sdk::Error> {
		let Some(mut tern) = Session::connect(options)? else {
			return Ok(None);
		};
		// Over the handlers tern-sdk's raw mode just installed.
		hangup::arm(QUIT_WAIT);
		let sf = tern.open(surface)?;
		Ok(Some(Self { tern, sf, focus: None }))
	}

	/// Wakes the loop over TSP (nobody when the session has no waker).
	fn tsp_wake(&self) -> Wake {
		self
			.tern
			.waker()
			.map_or(Wake::Noop, |waker| Wake::new(move || waker.wake()))
	}

	/// Uploads an image of type `mime`; its blob id.
	fn blob(&mut self, bytes: Vec<u8>, mime: &str) -> Option<String> {
		self
			.tern
			.blob(bytes, Some(mime))
			.map_err(|err| tracing::warn!(%err, "an image didn't upload"))
			.ok()
	}

	/// Writes escape sequences outside TSP.
	fn raw(&mut self, bytes: &[u8]) {
		if let Err(err) = self.tern.write_raw(bytes) {
			tracing::warn!(%err, "writing to the terminal failed");
		}
	}
}

/// The chat's state.
struct App {
	/// How the chat was launched.
	launch:       Launch,
	/// The user's home folder, where Antigravity keeps its settings.
	home:         Option<PathBuf>,
	/// The TSP connection's settings and waker.
	tsp:          Tsp,
	/// The agent: its install, its process and what it said about itself.
	agent:        Agent,
	/// Signing in: the ways to, what waits on it and who is signed in.
	sign_in:      SignIn,
	/// The open session, the one opening, and its modes and models.
	session:      SessionState,
	/// Our requests in flight and the agent's requests waiting on the user.
	requests:     Requests,
	/// The running turn, the prompts waiting for it and the steer out.
	prompts:      Prompts,
	/// The side questions asked (`/btw`).
	asides:       Vec<btw::Run>,
	/// The program status (OSC 7501).
	status:       Status,
	/// Per-terminal OSC 7577 token captured at launch (`None` when unsupported).
	resume_token: Option<String>,
	/// The transcript.
	transcript:   Transcript,
	/// Open overlays.
	overlays:     Stack,
	/// The prompt being written and what feeds it.
	draft:        Draft,
	/// What the view keeps between renders.
	screen:       Screen,
	/// The agent's release notes being read.
	news:         News,
	/// Leaving the chat.
	leave:        Leave,
}

/// The TSP side the chat keeps across a terminal sign-in's reconnect.
struct Tsp {
	/// The TSP options, for reconnecting after a terminal sign-in.
	options: Options,
	/// Wakes the loop from other threads; replaced when TSP reconnects.
	waker:   Later,
}

/// The agent: its adapter install, the running process and what
/// `initialize` said, and the traffic `/log` shows.
#[derive(Default)]
struct Agent {
	/// The agent, once spawned and until it exits.
	client:   Option<Client>,
	/// `initialize`'s answer.
	init:     Option<acp::InitializeResponse>,
	/// How the agent was launched (terminal sign-ins rerun it).
	spec:     Option<launch::Spec>,
	/// The agent's version, as `initialize` reported it.
	version:  String,
	/// What images the agent takes per prompt.
	images:   ext::ImageLimits,
	/// The connection's quota capability and latest snapshot.
	quota:    Quota,
	/// The install thread's reports.
	install:  Option<Receiver<Installing>>,
	/// The setup card's entry.
	setup:    Option<usize>,
	/// The traffic and stderr tail of the agent that exited, for `/log`.
	last_run: Option<LastRun>,
	/// The running agent's traffic the open log viewer was last fed up to.
	log_view: Option<LogView>,
}

/// The connection's quota capability and the limits from its latest snapshot.
#[derive(Default)]
struct Quota {
	/// Whether `initialize` advertised `agentCapabilities.quota`.
	supported: bool,
	/// The limits from the latest `quota/status` or `quota/status_update`.
	/// While present, they replace the transcript's legacy `_claude/rateLimit`
	/// limits in the dock. They belong to the connection, so replaying or
	/// restoring a session's transcript never changes them.
	limits:    Option<Limits>,
	/// Bound to the identity at receipt, not at render.
	snapshot:  Option<crate::quota::Snapshot>,
	agy:       crate::agy::quota::Reader,
}

/// Signing in: the ways the agent offers, what a sign-in would send again,
/// and who the agent says is signed in.
#[derive(Default)]
struct SignIn {
	/// The auth methods `initialize` and refusals (`error.data.authMethods`)
	/// listed, one per id.
	methods:    Vec<acp::AuthMethod>,
	/// The ways to sign in, from `methods`.
	auth:       Vec<auth::Entry>,
	/// A request refused for want of a sign-in.
	retry:      Option<Request>,
	/// The turn's own prompt refused for want of a sign-in.
	resend:     Option<String>,
	/// A steer was refused for want of a sign-in: queued prompts wait until
	/// signed in, or until a prompt sent later goes through.
	owed:       bool,
	/// That refusal, which the sign-in sheet opens with once the turn
	/// settles.
	offer:      Option<RpcError>,
	/// The user dismissed the sign-in sheet.
	signed_out: bool,
	/// A terminal sign-in to run with the pane.
	login:      Option<Method>,
	/// Who the agent says it is signed in as (`_auth/status_update`).
	account:    Option<ext::AuthStatus>,
}

/// The session: the open one, the one being opened, its modes and legacy
/// models, and how the sessions picker lists the others.
struct SessionState {
	/// The open session.
	id:       Option<acp::SessionId>,
	/// Local Antigravity work belongs to one parent, even during session/load.
	observer: Option<(acp::SessionId, crate::agy::Observer)>,
	/// The times and tokens of the Antigravity session a load replayed, on
	/// their way from agy's own store.
	past:     Option<(acp::SessionId, flume::Receiver<Vec<crate::agy::history::Record>>)>,
	/// The session a load or resume is opening.
	opening:  Option<acp::SessionId>,
	/// The folder and directories the chat moves to once the session being
	/// loaded opens.
	moving:   Option<(acp::SessionId, Place)>,
	/// The chat a `session/load` set aside, back should the load fail.
	kept:     Option<Transcript>,
	/// Which sessions the sessions picker lists.
	scope:    overlay::Scope,
	/// Tern's session index, for an agent that loads sessions but can't list
	/// them.
	index:    Option<Index>,
	/// The session's modes (the current one is the transcript's).
	modes:    Option<acp::SessionModeState>,
	/// The legacy `models` state (Gemini, Qwen, `OpenCode`; Grok's
	/// `initialize._meta.modelState`), used when no model option exists.
	legacy:   Option<legacy::Models>,
	/// The once-per-chat notices about launch options the agent can't take.
	noticed:  Noticed,
	/// The first session's `--model`/`--mode`/`--prompt` are applied.
	started:  bool,
}

/// The user's turns: the running one, the prompts waiting for it and the
/// steer sent into it.
#[derive(Default)]
struct Prompts {
	/// The running turn.
	turn:     Option<Turn>,
	/// Prompts waiting for the turn to end, the session to exist or the
	/// steer to be answered, each with its own images; the follow-ups last
	/// ([`prompts::enqueue`]).
	queue:    Vec<Queued>,
	/// The `_session/steering` sent into the running turn, not answered yet.
	/// One at a time: while it is out everything else queues behind it.
	steering: Option<Steer>,
	/// Claude Code's cycles, for the turns it starts itself.
	claude:   ClaudeCycle,
}

/// What Claude Code said about its cycles
/// ([`stencil_acp::ext::ClaudeMessage`]).
#[derive(Default)]
struct ClaudeCycle {
	/// A cycle started with no turn running and showed no output yet. Its first
	/// output opens a turn: many cycles end without any.
	begun:      bool,
	/// The cycle opened a background turn. Its final cost still belongs to
	/// it if Stop lets the next prompt go before the result arrives.
	background: bool,
	/// Each result can have a trailing idle, even past the next output.
	owed_idles: usize,
}

/// The program status (OSC 7501): what was last reported and what it
/// falls back to between turns.
#[derive(Default)]
struct Status {
	/// How the last turn settled, for the program status; `None` reports
	/// nothing until something happens.
	settled:  Option<(osc::State, Option<String>)>,
	/// The program status report last written.
	reported: Option<Vec<u8>>,
}

/// The prompt being written: the editor and what feeds it.
struct Draft {
	/// The prompt editor.
	composer:   Composer,
	/// The composer's completion list.
	completion: Completion,
	/// The working directory's files, for `@` completion.
	files:      Files,
	/// The OSC 5522 paste state machine.
	paste:      Paste,
	/// When an Esc armed the draft's clearing (a second Esc clears it).
	escaped:    Option<Instant>,
}

/// What the view keeps between renders.
struct Screen {
	/// The `main` region's node cache.
	main:  Main,
	/// Launch call and a separate node cache while reading its transcript.
	child: Option<(String, Main)>,
	/// The welcome logo's bytes and blob id.
	logo:  Option<(Vec<u8>, String)>,
	/// Something changed since the last render.
	dirty: bool,
}

/// Leaving the chat: the armed Ctrl+C and the decided exit.
#[derive(Default)]
struct Leave {
	/// When a Ctrl+C armed the exit.
	armed:   Option<Instant>,
	/// How to leave, once decided.
	exit:    Option<Exit>,
	/// Left because of SIGHUP/SIGTERM or terminal loss (must not clear OSC
	/// 7577).
	hung_up: bool,
}

/// The running turn, for the working row.
struct Turn {
	/// When it started.
	started:   Instant,
	/// The age the working row's timer was first sent with.
	age:       Option<i64>,
	/// Esc or a prompt that interrupts cancelled the turn.
	stopping:  bool,
	/// A prompt interrupted the turn to go next: it ends without an abort
	/// error.
	preempted: bool,
	/// The agent started it on its own (`_qwencode/start_turn`, or Claude's
	/// [`ClaudeCycle`]): no prompt answer ends it.
	agent:     bool,
}

/// Which launch-option notices were shown (each once per chat).
#[derive(Clone, Copy, Debug, Default)]
struct Noticed {
	/// MCP servers left out for want of their transport.
	mcp:  bool,
	/// `--add-dir` directories left out.
	dirs: bool,
}

/// The open log viewer's hold on the running agent's traffic.
struct LogView {
	/// The newest message sequence number it was fed.
	after:  u64,
	/// Wakes the chat when a message is recorded, so host-served traffic
	/// shows without an event.
	_watch: traffic::Watch,
}

/// What an agent that exited left for `/log`.
struct LastRun {
	/// Its recorded traffic.
	traffic: Vec<traffic::Message>,
	/// The last lines of its stderr.
	stderr:  Vec<String>,
}

/// The JSON of a request's params.
fn params(value: &impl Serialize) -> Value {
	serde_json::to_value(value).unwrap_or_else(|err| {
		tracing::warn!(%err, "request params didn't serialize");
		Value::Null
	})
}

impl App {
	/// The chat for `launch`, its welcome card on screen.
	fn new(launch: Launch, options: Options, ui: &mut Ui) -> Self {
		let history = History::open(&launch.state_dir);
		let logo = view::welcome::logo_svg(&launch.agent.icon).and_then(|bytes| {
			let id = ui
				.tern
				.blob(bytes.clone(), Some(stencil_filetype::mime::IMAGE_SVG_XML))
				.ok()?;
			Some((bytes, id))
		});
		let mut transcript = Transcript::new();
		transcript.push(Entry::Welcome);
		Self {
			tsp: Tsp {
				options,
				waker: {
					let waker = Later::default();
					waker.set(ui.tsp_wake());
					waker
				},
			},
			agent: Agent::default(),
			sign_in: SignIn::default(),
			session: SessionState {
				id:       None,
				observer: None,
				past:     None,
				opening:  None,
				moving:   None,
				kept:     None,
				scope:    overlay::Scope::Here,
				index:    None,
				modes:    None,
				legacy:   None,
				noticed:  Noticed::default(),
				started:  false,
			},
			requests: Requests::default(),
			prompts: Prompts::default(),
			asides: Vec::new(),
			status: Status::default(),
			// An elevated daemon takes no reports.
			resume_token: std::env::var(osc::RESUME_TOKEN_ENV)
				.ok()
				.filter(|t| (22..=64).contains(&t.len()) && !stencil_os::user::is_elevated()),
			transcript,
			overlays: Stack::default(),
			draft: Draft {
				composer:   Composer::new(history),
				completion: Completion::default(),
				files:      Files::default(),
				paste:      Paste::new(),
				escaped:    None,
			},
			screen: Screen { main: Main::new(), child: None, logo, dirty: true },
			news: News::new(&launch.tern_version),
			leave: Leave::default(),
			home: std::env::home_dir().filter(|home| home.is_absolute()),
			launch,
		}
	}

	/// The agent's name.
	fn name(&self) -> &str {
		&self.launch.agent.name
	}

	/// Whether the agent is Tern's own Antigravity entry.
	fn agy(&self) -> bool {
		self.launch.agent.id == "agy" && self.launch.agent.source == Source::BuiltIn
	}

	/// Whether the agent is Tern's own Pi entry.
	fn pi(&self) -> bool {
		self.launch.agent.id == "pi" && self.launch.agent.source == Source::BuiltIn
	}

	/// Whether the agent is Antigravity: Tern's own entry, or another that
	/// says so.
	fn antigravity(&self) -> bool {
		let server = self.agent.init.as_ref().and_then(|i| i.agent_info.as_ref());
		self.agy() || server.is_some_and(|info| info.name == ext::ANTIGRAVITY)
	}

	/// The limits the dock shows: the connection's quota snapshot, else the
	/// transcript's legacy `_claude/rateLimit` limits.
	pub(super) fn limits(&self) -> &Limits {
		self
			.agent
			.quota
			.limits
			.as_ref()
			.unwrap_or(&self.transcript.session.limits)
	}

	/// What wakes the loop from another thread.
	fn wake(&self) -> Wake {
		Wake::Later(self.tsp.waker.clone())
	}
}

#[cfg(test)]
mod tests;
