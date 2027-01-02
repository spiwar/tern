//! Plugins on this machine (`docs`): where their packages
//! live, which of them load, and the window half of the runtime.
//!
//! A plugin's host half (blocks, lenses, pane hooks) runs in
//! [`tern_plugins::host::Runtime`], owned by the session daemon (or by a
//! window without one); its window half runs on the window's UI thread
//! ([`Window`], `Tern.plugins`): commands, key binds, overrides, routes,
//! chrome formatters, CSS and window hooks. The web client runs no Lua: its
//! [`Window`] has no plugins and every call says no plugin acted.
//!
//! The widget bar shows both halves' widgets ([`widgets`], [`widget`]): a
//! window half's render here, a host half's on its host, whose last render
//! each host's daemon hands every window attached to it.

#[cfg(native)]
pub mod cli;
pub(crate) mod css;
#[cfg(native)]
pub(crate) mod cx;
#[cfg(native)]
pub mod messages;
pub mod notes;
pub mod ops;
#[cfg(native)]
pub(crate) mod pending;
#[cfg(native)]
mod window;

#[cfg(native)]
use std::path::PathBuf;

#[cfg(native)]
use parking_lot::Mutex;
#[cfg(native)]
use tern_plugins::manifest::{Paths, Switches};

#[cfg(native)]
use crate::settings::Settings;
#[cfg(wasm)]
use crate::view::Tern;
use crate::{
	attention::AttentionState,
	session::{
		Pane, Session, Space, Tab,
		file::Where,
		hosts::{HostId, LOCAL},
	},
};

/// The directories [`use_dir`] or [`use_paths`] put in place of the user's,
/// for goldens and tests (world commands `plugins fixtures` and `plugins
/// load`).
#[cfg(native)]
static OVERRIDE: Mutex<Option<Override>> = Mutex::new(None);

/// What [`OVERRIDE`] holds.
#[cfg(native)]
#[derive(Clone)]
struct Override {
	/// The plugins directory.
	plugins: PathBuf,
	/// The root of the plugins' data directories (`None`: the user's).
	data:    Option<PathBuf>,
}

/// Makes [`dir`] answer `dir` in this process from now on (world command
/// `plugins fixtures`, tests); the runtimes see it at their next load.
#[cfg(native)]
pub fn use_dir(dir: PathBuf) {
	*OVERRIDE.lock() = Some(Override { plugins: dir, data: None });
}

/// Makes [`paths`] answer `paths` in this process from now on (world
/// command `plugins load`).
///
/// With the root of the data directories replaced too, the plugins never
/// read or write the user's data. The runtimes see both at their next load.
#[cfg(native)]
pub fn use_paths(paths: Paths) {
	*OVERRIDE.lock() = Some(Override { plugins: paths.plugins, data: Some(paths.data) });
}

#[cfg(test)]
thread_local! {
	/// Test paths, isolated to the test's own thread.
	static OVERRIDE_HERE: std::cell::RefCell<Option<Override>> =
		const { std::cell::RefCell::new(None) };
}

/// [`use_dir`] for the calling thread only, as unit tests run on one thread
/// each in a shared process.
#[cfg(test)]
pub(crate) fn use_dir_here(dir: PathBuf) {
	OVERRIDE_HERE.with_borrow_mut(|here| *here = Some(Override { plugins: dir, data: None }));
}

/// [`use_paths`] for the calling test thread only.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn use_paths_here(paths: Paths) {
	OVERRIDE_HERE.with_borrow_mut(|here| {
		*here = Some(Override { plugins: paths.plugins, data: Some(paths.data) });
	});
}

/// The plugin paths overridden on this thread.
#[cfg(test)]
fn paths_here() -> Option<Override> {
	OVERRIDE_HERE.with_borrow(Clone::clone)
}

/// A bare window-plugin VM with id `id`, for unit tests in `plugins::*`.
#[cfg(all(test, native))]
pub(crate) fn test_vm(id: &str) -> tern_plugins::vm::Vm {
	use tern_plugins::{
		clock::Clock,
		vm::{Context, Owner, Profile, Setup, Vm},
	};
	Vm::new(Setup {
		context: Context::Window,
		owner:   Owner {
			id: id.into(),
			name: id.into(),
			dir: std::env::temp_dir(),
			..Owner::default()
		},
		data:    std::env::temp_dir(),
		clock:   Clock::default(),
		wake:    stencil_thread::Wake::Noop,
		profile: Profile::Plugin,
	})
	.unwrap()
}

/// Whether [`use_dir`] or [`use_paths`] put a directory in place of the
/// user's.
#[cfg(native)]
pub(crate) fn overridden() -> bool {
	#[cfg(test)]
	if paths_here().is_some() {
		return true;
	}
	OVERRIDE.lock().is_some()
}

/// Where this machine's plugin packages live; `None` without a config
/// directory.
///
/// `<config>/plugins`, on iOS and Android `<home>/Documents/Plugins` (on iOS
/// the Files app's "On My iPhone/iPad › Tern › Plugins").
#[cfg(native)]
pub fn dir() -> Option<PathBuf> {
	#[cfg(test)]
	if let Some(here) = paths_here() {
		return Some(here.plugins);
	}
	let overridden = OVERRIDE.lock().clone();
	if let Some(Override { plugins, .. }) = overridden {
		return Some(plugins);
	}
	if cfg!(not(hosts)) {
		return stencil_os::user::home().map(|home| home.join("Documents").join("Plugins"));
	}
	crate::settings::config_dir().map(|dir| dir.join("plugins"))
}

/// The plugins directory and the root of their data directories
/// (`<state>/plugin-data`, each plugin's `TERN_PLUGIN_DATA` beneath it), or
/// the ones [`use_paths`] put in their place.
#[cfg(native)]
pub fn paths() -> Option<Paths> {
	#[cfg(test)]
	if let Some(Override { plugins, data: Some(data) }) = paths_here() {
		return Some(Paths { plugins, data });
	}
	let data = OVERRIDE.lock().as_ref().and_then(|over| over.data.clone());
	let data = match data {
		Some(data) => data,
		None => crate::daemon::state_dir()?.join("plugin-data"),
	};
	Some(Paths { plugins: dir()?, data })
}

/// Which plugins `settings` lets load.
#[cfg(native)]
pub fn switches(settings: &Settings) -> Switches {
	Switches { enabled: settings.plugins, disabled: settings.plugins_disabled.clone() }
}

/// Which plugins load in `session`'s window and in its host runtime here.
///
/// The saved settings', as the daemon reads them at every load (a hand
/// edit applies at the next reload, as it does there); a headless
/// session's own, which never reads `settings.json`.
#[cfg(native)]
pub fn switches_for(session: &Session) -> Switches {
	if session.ephemeral() {
		return switches(&session.settings);
	}
	switches(&Settings::load())
}

/// What lens block `surface` keeps for re-running its lens elsewhere.
///
/// Its command, directory, raw output, width and (once done) exit status,
/// for a worker that never saw its capture; `None` for a surface that is
/// no lens block.
#[cfg(desktop)]
pub fn lens_seed(surface: &stencil_term::surface::Surface) -> Option<tern_plugins::host::LensSeed> {
	use serde_json::Value;
	let raw = surface.block_raw()?;
	let b = surface.doc().get("b")?;
	let text = |key: &str| b.prop(key).and_then(Value::as_str).map(str::to_owned);
	let typed = text("cmd").unwrap_or_default();
	let done = b.prop("state").and_then(Value::as_str) == Some("done");
	Some(tern_plugins::host::LensSeed {
		line: text("line").unwrap_or_else(|| typed.clone()),
		typed,
		cwd: text("cwd"),
		raw: raw.to_owned(),
		cols: b
			.prop("cols")
			.and_then(Value::as_u64)
			.and_then(|cols| u16::try_from(cols).ok())
			.unwrap_or(80),
		exit: done.then(|| {
			b.prop("exit")
				.and_then(Value::as_i64)
				.and_then(|status| i32::try_from(status).ok())
				.unwrap_or(0)
		}),
	})
}

#[cfg(native)]
pub(crate) use window::carly::install_tasks as install_carly_tasks;
#[cfg(desktop)]
pub use window::run_builtin;
#[cfg(native)]
pub use window::{
	MenuEntry, Window, editor_hover, files_button, focused_block, git_entry, load, locale_changed,
	notification_action, override_command, palette_commands, poll, reload, reload_one,
	reviews_rendered, route_link, route_open, run_action, set_wake, settings_rendered, window_start,
};
#[cfg(all(test, native))]
pub(crate) use window::{load_entry, plugin_strings, watches_reviews};

/// Cancels pending exports from one cancelled Carly Lua tool.
#[cfg(native)]
pub(crate) fn cancel_exports(app: &crate::view::Tern, lua: &mlua::Lua, scope: u64) {
	window::carly::cancel(app, lua, Some(scope));
}

/// Bounded request data from locally installed plugins the user enabled for
/// Carly.
#[cfg(native)]
pub fn carly_context(app: &mut crate::view::Tern) -> String {
	window::carly::context(app)
}

/// The web client loads no plugins: nothing to add to Carly's requests.
#[cfg(wasm)]
pub const fn carly_context(_: &mut Tern) -> String {
	String::new()
}

/// Delivers a canvas surface's `event`: a click to its owner in this
/// window, or its durable fallback; a split let go of to the canvas, which
/// keeps its shares, and to its owner (`canvas_resized`).
#[cfg(native)]
pub fn canvas_event(app: &mut crate::view::Tern, pane: u64, event: serde_json::Value) {
	let ev = event.get("ev").and_then(serde_json::Value::as_str);
	if ev != Some("action") && ev != Some("change") {
		return;
	}
	// The canvas as its latest update left it, updates still queued here
	// included.
	let Some(canvas) = cx::canvas::get(&app.session, pane) else {
		return;
	};
	if ev == Some("action") {
		deliver_canvas_action(app, pane, &canvas, &event);
	} else {
		canvas_resized(app, pane, &canvas, &event);
	}
}

/// The user let go of a split they dragged (or reset) in canvas `pane`, a
/// surface `change` event naming it: its shares become the split's `sizes`
/// in the canvas, so it draws them again when it is drawn anew and
/// `cx.canvas:get` reads them, then the owner's `canvas_resized` handlers
/// hear of it in this window (Carly keeps the sizes and hears nothing). A
/// `change` of another node does nothing.
#[cfg(native)]
fn canvas_resized(
	app: &mut crate::view::Tern,
	pane: u64,
	canvas: &tern_plugins::block::canvas::Canvas,
	event: &serde_json::Value,
) {
	use serde_json::{Value, json};

	let Some(node) = event.get("id").and_then(Value::as_str) else {
		return;
	};
	let Some(sizes) = event.get("value") else {
		return;
	};
	let Some(update) = canvas.resize(node, sizes) else {
		return;
	};
	if let Err(error) = canvas.clone().apply(update.clone()) {
		tracing::warn!(pane, node, %error, "cannot keep a canvas split's sizes");
		return;
	}
	tracing::debug!(pane, node, "canvas split resized");
	app.session
		.write_canvas(pane, tern_plugins::block::canvas::envelope(&update));
	if canvas.owner != "carly" {
		let payload = json!({"pane": pane, "owner": canvas.owner, "node": node, "sizes": sizes});
		window::canvas_resized(app, &canvas.owner, &payload);
	}
}

/// Delivers action `event` on pane `pane`'s `canvas` (the node's text read
/// from it) to the canvas's owner in this window, or its durable fallback.
#[cfg(native)]
fn deliver_canvas_action(
	app: &mut crate::view::Tern,
	pane: u64,
	canvas: &tern_plugins::block::canvas::Canvas,
	event: &serde_json::Value,
) {
	use serde_json::{Value, json};

	let Some(act) = event.get("act").and_then(Value::as_str) else {
		return;
	};
	let node = event.get("id").and_then(Value::as_str).unwrap_or_default();
	let text = canvas.node_text(node).unwrap_or_default();
	let payload = json!({
		"pane": pane, "owner": canvas.owner, "act": act, "node": node,
		"item": event.get("item"), "value": event.get("value"), "mods": event.get("mods"),
		"text": text, "title": canvas.title, "about": canvas.about,
	});
	if canvas.owner == "carly" {
		if !crate::view::carly::lua::canvas_action(app, &payload) {
			crate::view::carly::act(app, pane, &payload.to_string());
		}
		return;
	} else if window::canvas_action(app, &canvas.owner, &payload) {
		return;
	}
	app.session.out.toast(crate::session::Toast {
		level: stencil_kit::ToastLevel::Info,
		text:  stencil_i18n::tr!(
			"cli.plugins_mod.nothing_handles_here",
			act = stencil_i18n::Arg::display(&act),
		),
		sub:   String::new(),
		pane:  Some(pane),
	});
	app.render();
}

/// Delivers a click on a Carly-owned canvas to Carly
/// ([`crate::view::carly::act`]); the web client runs no window Lua, so other
/// owners' clicks toast, and a split let go of keeps its shares only in this
/// view.
#[cfg(wasm)]
pub fn canvas_event(app: &mut Tern, pane: u64, event: serde_json::Value) {
	use serde_json::{Value, json};

	if event.get("ev").and_then(Value::as_str) != Some("action") {
		return;
	}
	let Some(act) = event.get("act").and_then(Value::as_str) else {
		return;
	};
	let node = event.get("id").and_then(Value::as_str).unwrap_or_default();
	let Some((meta, text)) = app
		.session
		.pane(pane)
		.filter(|p| {
			p.plugin
				.as_ref()
				.is_some_and(|plugin| plugin.kind == tern_plugins::catalog::CANVAS)
		})
		.and_then(|p| p.term.as_ref())
		.and_then(|term| {
			let surfaces = term.screen().surfaces();
			let sf = surfaces
				.iter()
				.find(|sf| sf.role() == Some("plugin.tern.canvas"))?;
			let doc = sf.doc();
			let main = doc.get("main")?;
			let meta = doc.get(main.children().first()?.as_ref())?;
			let meta: Value = serde_json::from_str(meta.text()).ok()?;
			let text = doc
				.get(node)
				.and_then(|n| {
					n.props()
						.get("text")
						.and_then(Value::as_str)
						.map(str::to_owned)
				})
				.unwrap_or_default();
			Some((meta, text))
		})
	else {
		return;
	};
	let field = |key: &str| meta.get(key).and_then(Value::as_str).unwrap_or_default();
	if field("owner") != "carly" {
		app.session.out.toast(crate::session::Toast {
			level: stencil_kit::ToastLevel::Info,
			text:  stencil_i18n::tr!(
				"cli.plugins_mod.nothing_handles_here",
				act = stencil_i18n::Arg::display(&act),
			),
			sub:   String::new(),
			pane:  Some(pane),
		});
		app.render();
		return;
	}
	let payload = json!({
		"pane": pane, "owner": "carly", "act": act, "node": node,
		"item": event.get("item"), "value": event.get("value"), "mods": event.get("mods"),
		"text": text, "title": field("title"), "about": field("about"),
	});
	crate::view::carly::act(app, pane, &payload.to_string());
}

/// A canvas payload with its pane id made exact for Lua.
#[cfg(native)]
pub(crate) fn canvas_table(
	lua: &mlua::Lua,
	event: &serde_json::Value,
) -> mlua::Result<mlua::Table> {
	use mlua::LuaSerdeExt;

	let mlua::Value::Table(table) = lua.to_value_with(
		event,
		mlua::serde::SerializeOptions::new()
			.serialize_none_to_null(false)
			.serialize_unit_to_null(false),
	)?
	else {
		return Err(mlua::Error::runtime(
			stencil_i18n::tr!("cli.plugins_mod.canvas_action_must_be_an_object").into_owned(),
		));
	};
	if let Some(pane) = event.get("pane").and_then(serde_json::Value::as_u64) {
		table.set("pane", ops::lua_id(pane))?;
	}
	Ok(table)
}

/// Something the window's plugins hear about through `tern.on`, pushed by
/// the session where it happens and handed to them after the render
/// ([`poll`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
	/// The focused pane changed (`focus`).
	Focus {
		/// The pane.
		pane: u64,
		/// Its tab.
		tab:  u64,
	},
	/// A pane was added (`pane_created`).
	PaneCreated {
		/// The pane.
		pane: u64,
	},
	/// A pane went away (`pane_closed`).
	PaneClosed {
		/// The pane.
		pane: u64,
	},
	/// A pane's program exited (`pane_exited`), whether or not the pane closes.
	PaneExited {
		/// The pane.
		pane:   u64,
		/// The program's exit status.
		status: i32,
	},
	/// A pane gained or lost its unread mark (`pane_alert_changed`).
	PaneAlertChanged {
		/// The pane.
		pane:  u64,
		/// Whether it has an unread alert.
		alert: bool,
	},
	/// A tab was opened (`tab_created`).
	TabCreated {
		/// The tab.
		tab: u64,
	},
	/// A tab went away (`tab_closed`).
	TabClosed {
		/// The tab.
		tab: u64,
	},
	/// A shell began a command line (`command_started`).
	CommandStarted {
		/// The pane.
		pane: u64,
		/// The command line.
		line: String,
		/// Directory at the start marker, for the standalone host hook.
		cwd:  Option<String>,
	},
	/// The command line ended (`command_finished`).
	CommandFinished {
		/// The pane.
		pane:    u64,
		/// The command line.
		line:    String,
		/// Its exit status.
		status:  i32,
		/// How long it ran.
		took_ms: u64,
	},
	/// A pane's working directory changed (`cwd`).
	Cwd {
		/// The pane.
		pane: u64,
		/// The new directory.
		path: String,
	},
	/// A pane's program set its title (`title`).
	Title {
		/// The pane.
		pane:  u64,
		/// The title.
		title: String,
	},
	/// An agent's turn ended, or the agent did (`agent_finished`).
	AgentFinished {
		/// The agent's pane.
		pane: u64,
		/// How it ended.
		end:  TurnEnd,
	},
	/// An agent's state, as `cx.agents:list()` gives it, changed
	/// (`agent_state`).
	AgentState {
		/// The agent's pane.
		pane: u64,
		/// The state before (`None`: an agent new since the last look).
		old:  Option<&'static str>,
		/// The state now.
		new:  &'static str,
	},
	/// The state of a pane's most urgent program status record (OSC 7501, or
	/// the progress standing in for it) changed (`status_changed`).
	StatusChanged {
		/// The pane.
		pane:  u64,
		/// The state now.
		state: AttentionState,
	},
	/// What a git review shows changed (`review_changed`).
	ReviewChanged {
		/// The review's pane.
		pane: u64,
	},
	/// A repository's refs, working tree or running operation changed
	/// (`git_changed`).
	GitChanged {
		/// Its worktree root.
		repo: String,
	},
	/// What `cx.settings` reads changed in this window (`settings_changed`).
	SettingsChanged,
	/// A drag (or throw) let a floating block go (`float_moved`).
	FloatMoved {
		/// The block.
		pane:    u64,
		/// Its tab.
		tab:     u64,
		/// The block it floats over, or docked beside.
		over:    u64,
		/// The corner of `over` it snapped to (`None`: docked).
		corner:  Option<crate::layout::Corner>,
		/// The edge of `over` it slid off, leaving an edge tab.
		stashed: Option<crate::layout::Side>,
		/// Docked into the tree on this side of `over` (no longer floating).
		docked:  Option<crate::layout::Dir>,
	},
	/// The user let go of a tab divider they dragged, or double-clicked it
	/// back to even (`split_resized`); plugin moves never send it.
	SplitResized {
		/// The tab.
		tab:   u64,
		/// The split's id, as `cx.session:layout` gives it.
		split: u64,
		/// Its first side's share now.
		ratio: f32,
	},
	/// A tab's focused block began or stopped filling it (`zoom_changed`).
	ZoomChanged {
		/// The tab.
		tab:    u64,
		/// Zoomed now.
		zoomed: bool,
	},
	/// A session went away: closed here or by another window or `tern`
	/// command, or ended by a block that succeeded (`session_ended`).
	SessionEnded {
		/// The session.
		session: u64,
		/// Its name.
		name:    String,
		/// This window showed it: the window went back to the session it
		/// showed before.
		shown:   bool,
	},
}

/// How an agent's turn ended ([`Event::AgentFinished`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnEnd {
	/// It said it finished (OSC 7501 `done`).
	Done,
	/// It said it failed (OSC 7501 `error`).
	Failed,
	/// Its program exited.
	Exited,
	/// Its block was closed while the program ran.
	Closed,
}

impl TurnEnd {
	/// The payload's `result` value.
	pub const fn name(self) -> &'static str {
		match self {
			Self::Done => "done",
			Self::Failed => "failed",
			Self::Exited => "exited",
			Self::Closed => "closed",
		}
	}
}

impl Event {
	/// The `tern.on` name handlers subscribe to.
	pub const fn name(&self) -> &'static str {
		match self {
			Self::Focus { .. } => "focus",
			Self::PaneCreated { .. } => "pane_created",
			Self::PaneClosed { .. } => "pane_closed",
			Self::PaneExited { .. } => "pane_exited",
			Self::PaneAlertChanged { .. } => "pane_alert_changed",
			Self::TabCreated { .. } => "tab_created",
			Self::TabClosed { .. } => "tab_closed",
			Self::CommandStarted { .. } => "command_started",
			Self::CommandFinished { .. } => "command_finished",
			Self::Cwd { .. } => "cwd",
			Self::Title { .. } => "title",
			Self::AgentFinished { .. } => "agent_finished",
			Self::AgentState { .. } => "agent_state",
			Self::StatusChanged { .. } => "status_changed",
			Self::ReviewChanged { .. } => "review_changed",
			Self::GitChanged { .. } => "git_changed",
			Self::SettingsChanged => "settings_changed",
			Self::FloatMoved { .. } => "float_moved",
			Self::SplitResized { .. } => "split_resized",
			Self::ZoomChanged { .. } => "zoom_changed",
			Self::SessionEnded { .. } => "session_ended",
		}
	}
}

/// What a `tern.route.open` or `tern.route.link` handler decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
	/// Open a plugin block of `kind` (`plugin.block`) with `args` instead.
	Block {
		/// The block kind.
		kind: String,
		/// Its launch arguments.
		args: Vec<String>,
	},
	/// Open this URL instead.
	Url(String),
	/// Open this path with the built-in open instead.
	Path {
		/// The rewritten path.
		path: String,
		/// Where it opens
		/// (`default|beside|below|split|tab|replace|over|preview`).
		how:  Option<String>,
	},
	/// The plugin handled it: nothing else runs.
	Handled,
}

/// What asked Tern to open a file (`req.origin`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
	/// The ⌘K palette.
	Palette,
	/// The Files pane.
	Files,
	/// A drop onto the window.
	Drop,
	/// A link in a pane.
	Link,
	/// The system (Finder's Open With, a dock drop).
	System,
	/// `tern open` in a pane.
	Cli,
	/// Carly's window context.
	Carly,
}

impl Origin {
	/// Its `origin` string.
	pub const fn name(self) -> &'static str {
		match self {
			Self::Palette => "palette",
			Self::Files => "files",
			Self::Drop => "drop",
			Self::Link => "link",
			Self::System => "system",
			Self::Cli => "cli",
			Self::Carly => "carly",
		}
	}
}

/// A file open `tern.route.open` handlers may claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenRequest {
	/// The path.
	pub path:   String,
	/// The line to reveal (1-based).
	pub line:   Option<u32>,
	/// The column on it (1-based).
	pub col:    Option<u32>,
	/// The host the file lives on (its name).
	pub host:   String,
	/// Where it opens (`default|beside|below|split|tab|replace|over|preview`).
	pub how:    String,
	/// What asked for it.
	pub origin: Origin,
}

/// The modifiers held over a clicked link.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
	/// ⌘ (Super on PCs).
	pub cmd:   bool,
	/// ⌥ / Alt.
	pub alt:   bool,
	/// ⇧.
	pub shift: bool,
	/// ⌃.
	pub ctrl:  bool,
}

/// A link click `tern.route.link` handlers may claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkRequest {
	/// The URL.
	pub url:  String,
	/// The pane it is in.
	pub pane: Option<u64>,
	/// The modifiers held.
	pub mods: Mods,
}

/// Plugin contributions to the window keymap.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginKeys {
	/// The keymap's plugin layer: chord, action name.
	pub binds:   Vec<(String, String)>,
	/// Actions registered by loaded commands and bindings.
	pub actions: stencil_hash::HashSet<String>,
	/// Block-scoped actions: action name to `<plugin>.<block>`.
	pub scopes:  stencil_hash::HashMap<String, String>,
}

/// A palette row a plugin registered (`tern.command`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
	/// Its action name, `plugin.<plugin>.<id>`.
	pub action:             String,
	/// The block kind this command requires, if any.
	pub block:              Option<String>,
	/// Listing this command as available requires calling a Lua predicate.
	pub(crate) conditional: bool,
	/// The row's label.
	pub title:              String,
	/// The command's hint in Settings › Keyboard.
	pub description:        Option<String>,
	/// Its icon's name (`tern_surface::icons::resolve`).
	pub icon:               String,
	/// The group it lists under (default: the plugin's name).
	pub group:              String,
}

/// A segment a plugin's `tern.chrome.status` formatter added; the `status`
/// widget shows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
	/// The plugin's id (`data-plugin` on the segment).
	pub plugin:  String,
	/// Its text.
	pub text:    String,
	/// Its icon's name.
	pub icon:    Option<String>,
	/// Its tone (`data-tone`: `accent`, `muted`, `error`, …).
	pub tone:    Option<String>,
	/// The action name a click runs (`new_tab`, `plugin.<plugin>.<id>`).
	pub command: Option<String>,
}

/// A plugin with a `tern.chrome.status` formatter, as the `status`
/// widget's card names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusSource {
	/// The plugin's id ([`Segment::plugin`]).
	pub id:     String,
	/// Its manifest name.
	pub name:   String,
	/// Its manifest icon's name, if it has one.
	pub icon:   Option<String>,
	/// Whether its formatter is paused for running over its budget.
	pub paused: bool,
}

/// A widget a plugin offers the widget bar (`tern.chrome.widget`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WidgetDecl {
	/// The plugin's id.
	pub plugin:      String,
	/// The plugin's manifest name (the gallery's subtitle).
	pub plugin_name: String,
	/// The widget's id within the plugin.
	pub id:          String,
	/// Its name in the gallery.
	pub name:        String,
	/// What it shows, for the gallery; empty when none.
	pub description: String,
	/// Its icon's name (`tern_surface::icons::resolve`).
	pub icon:        Option<String>,
	/// The styles it offers: never empty, the first its default.
	pub styles:      Vec<crate::widgets::Style>,
}

/// The bar's styles of a widget's style words
/// ([`tern_plugins::widget::STYLES`]), in order.
fn styles(words: &[impl AsRef<str>]) -> Vec<crate::widgets::Style> {
	words
		.iter()
		.filter_map(|word| crate::widgets::Style::from_word(word.as_ref()))
		.collect()
}

/// Every widget the plugins offer the widget bar: the window halves', then
/// each host's host halves' (this machine first) that no window half or
/// earlier host offers under the same name.
pub fn widgets(app: &crate::view::Tern) -> Vec<WidgetDecl> {
	let mut decls = app.plugins.widgets();
	for host in app.session.hosts() {
		for w in &host.plugins.widgets {
			if decls.iter().any(|d| d.plugin == w.plugin && d.id == w.id) {
				continue;
			}
			let plugin_name = host
				.plugins
				.catalog
				.plugins
				.iter()
				.find(|e| e.id == w.plugin)
				.map_or_else(|| w.plugin.clone(), |e| e.localized_name().to_owned());
			let mut styles = styles(&w.styles);
			if styles.is_empty() {
				styles.push(crate::widgets::Style::Text);
			}
			decls.push(WidgetDecl {
				plugin: w.plugin.clone(),
				plugin_name,
				id: w.id.clone(),
				name: w.name.clone(),
				description: w.description.clone(),
				icon: w.icon.clone(),
				styles,
			});
		}
	}
	decls
}

/// A widget's view and the scoped stylesheet of the renderer that supplied it.
pub struct WidgetRender {
	/// The latest result of the widget's render hook.
	pub view:         tern_plugins::widget::WidgetView,
	/// Host slot and sheet revision, absent without widget styles.
	pub style_source: Option<(HostId, u64)>,
}

/// Plugin `plugin`'s widget `widget` with `pane` focused.
///
/// The window half's render for it when the window half offers the widget,
/// else the host half's last render on the focused pane's host, else on the
/// first host offering it; `None` when none offers it or it shows nothing.
pub fn widget(
	app: &crate::view::Tern,
	plugin: &str,
	widget: &str,
	pane: Option<&PaneInput>,
) -> Option<WidgetRender> {
	if app.plugins.offers(plugin, widget) {
		let view = app.plugins.widget(plugin, widget, pane)?;
		let style_source = app
			.plugins
			.widget_style_revision(plugin)
			.map(|revision| (LOCAL, revision));
		return Some(WidgetRender { view, style_source });
	}
	let host = widget_host(app, plugin, widget, pane)?;
	let widget = host
		.plugins
		.widgets
		.iter()
		.find(|w| w.plugin == plugin && w.id == widget)?;
	let view = widget.view.clone()?;
	let style_source = widget.style_revision.map(|revision| (host.id, revision));
	Some(WidgetRender { view, style_source })
}

/// The host whose host half shows plugin `plugin`'s widget `widget` with
/// `pane` focused ([`widget`]): the focused pane's host when it offers the
/// widget, else the first host offering it.
fn widget_host<'a>(
	app: &'a crate::view::Tern,
	plugin: &str,
	widget: &str,
	pane: Option<&PaneInput>,
) -> Option<&'a crate::session::hosts::Host> {
	let hosts = app.session.hosts();
	let focused = pane.map(|p| crate::session::hosts::host_of(p.pane));
	let offers = |host: &&crate::session::hosts::Host| {
		host
			.plugins
			.widgets
			.iter()
			.any(|w| w.plugin == plugin && w.id == widget)
	};
	hosts
		.iter()
		.filter(|h| Some(h.id) == focused)
		.find(offers)
		.or_else(|| hosts.iter().find(offers))
}

/// Whether clicks on the buttons of plugin `plugin`'s widget `widget`'s
/// card reach the plugin with `pane` focused.
///
/// They do when its window half offers the widget, or the host whose host
/// half shows it hears them
/// ([`crate::session::Session::runs_widget_actions`]: an older daemon does
/// not).
pub fn widget_acts(
	app: &crate::view::Tern,
	plugin: &str,
	widget: &str,
	pane: Option<&PaneInput>,
) -> bool {
	if app.plugins.offers(plugin, widget) {
		return true;
	}
	widget_host(app, plugin, widget, pane)
		.is_some_and(|host| app.session.runs_widget_actions(host.id))
}

/// Whether the value plugin `plugin`'s widget `widget`'s card sliders are
/// let go at reaches the plugin with `pane` focused, as [`widget_acts`]
/// for buttons ([`crate::session::Session::runs_widget_sliders`]: a daemon
/// older than the sliders does not hear it).
pub fn widget_slides(
	app: &crate::view::Tern,
	plugin: &str,
	widget: &str,
	pane: Option<&PaneInput>,
) -> bool {
	if app.plugins.offers(plugin, widget) {
		return true;
	}
	widget_host(app, plugin, widget, pane)
		.is_some_and(|host| app.session.runs_widget_sliders(host.id))
}

/// A click on a button of plugin `plugin`'s widget card, or the value its
/// slider was let go at (`action`), with `pane` focused.
///
/// It goes to the plugin's window half when that offers the widget (its
/// `widget_action` handlers, the first truthy result taking it; none
/// toasts), else to the host half showing the widget ([`widget`]).
pub fn widget_action(
	app: &mut crate::view::Tern,
	plugin: &str,
	action: tern_plugins::widget::WidgetAction,
	pane: Option<&PaneInput>,
) {
	if app.plugins.offers(plugin, &action.widget) {
		#[cfg(native)]
		if !window::widget_action(app, plugin, &action) {
			app.session.out.toast(crate::session::Toast {
				level: stencil_kit::ToastLevel::Info,
				text:  stencil_i18n::tr!(
					"cli.plugins_mod.nothing_handles_here_2",
					value_1 = stencil_i18n::Arg::display(&action.act),
				),
				sub:   String::new(),
				pane:  None,
			});
			app.render();
		}
		return;
	}
	let Some(host) = widget_host(app, plugin, &action.widget, pane).map(|h| h.id) else {
		return;
	};
	app.session.widget_action(host, plugin, action);
}

/// A button or menu item a plugin added to a built-in pane's own: the Files
/// pane's header (`tern.files.button`) or the git blocks ([`GitSpot`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneButton {
	/// The plugin's id (`data-plugin` on the button).
	pub plugin: String,
	/// Its id within the plugin (`data-id`).
	pub id:     String,
	/// Its tooltip and accessible name, or the menu item's label.
	pub title:  String,
	/// Its icon's name (`tern_surface::icons::named`).
	pub icon:   String,
}

/// Where git blocks take plugins' buttons and menu items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitSpot {
	/// The toolbar (`tern.git.button`).
	Toolbar,
	/// A changed file's context menu (`tern.git.file_item`).
	File,
	/// The context menu of picked diff lines (`tern.git.line_item`).
	Lines,
}

impl GitSpot {
	/// Every spot.
	pub const ALL: [Self; 3] = [Self::Toolbar, Self::File, Self::Lines];

	/// The `tern.git` function adding to it.
	pub const fn name(self) -> &'static str {
		match self {
			Self::Toolbar => "button",
			Self::File => "file_item",
			Self::Lines => "line_item",
		}
	}
}

/// Where `editor_hover` handlers' replies wait for the file editor: the
/// round still open and the first reply to it. A round closes when the
/// pointer leaves its word, the text changes or a reply arrives.
#[derive(Clone, Default)]
pub struct HoverSink {
	/// The open round (0: none).
	live:  std::rc::Rc<std::cell::Cell<u64>>,
	/// The reply the editor has not shown yet: its round and Markdown.
	reply: std::rc::Rc<std::cell::RefCell<Option<(u64, String)>>>,
}

impl HoverSink {
	/// Round `seq` starts: replies to it count until [`close`](Self::close).
	pub fn open(&self, seq: u64) {
		self.live.set(seq);
	}

	/// No round is open any more.
	pub fn close(&self) {
		self.live.set(0);
	}

	/// Whether round `seq` still takes a reply.
	pub fn waits(&self, seq: u64) -> bool {
		seq != 0 && self.live.get() == seq
	}

	/// Takes `markdown` as round `seq`'s answer and closes the round; false
	/// when the round is closed or `markdown` is blank.
	pub fn answer(&self, seq: u64, markdown: String) -> bool {
		if !self.waits(seq) || markdown.trim().is_empty() {
			return false;
		}
		self.live.set(0);
		*self.reply.borrow_mut() = Some((seq, markdown));
		true
	}

	/// The reply waiting for the editor, once.
	pub fn take(&self) -> Option<(u64, String)> {
		self.reply.borrow_mut().take()
	}
}

/// A word in a native file editor the pointer rests on, as `editor_hover`
/// handlers see it. Positions count lines and UTF-16 units from zero, as
/// language servers do.
pub struct EditorHover {
	/// The file pane.
	pub pane:     u64,
	/// The file's host (its name).
	pub host:     String,
	/// The file's path, absolute on its host.
	pub path:     String,
	/// Its `file://` URI.
	pub uri:      String,
	/// Its language server language ID, including configured IDs.
	pub language: Option<String>,
	/// The text version the position belongs to.
	pub revision: u64,
	/// The byte offset under the pointer.
	pub byte:     usize,
	/// The position under the pointer.
	pub position: (u32, u32),
	/// The word's start and end.
	pub range:    ((u32, u32), (u32, u32)),
	/// The word.
	pub word:     String,
	/// The editor's text, unsaved changes included (`ev:read()`).
	pub text:     std::rc::Rc<std::cell::RefCell<stencil_code::Document>>,
	/// The round this hover opened in `sink`.
	pub seq:      u64,
	/// Where `ev:reply(markdown)` puts its answer.
	pub sink:     HoverSink,
}

/// The Files pane as a header button's handler sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilesInput {
	/// The folder it shows, absolute on its host (none: no folder).
	pub root:      Option<String>,
	/// That folder's host (its name; empty without a folder).
	pub host:      String,
	/// The selected rows' paths (folders stand for their selected
	/// descendants), else the cursor row's; may be empty.
	pub selection: Vec<String>,
	/// The tab shown: `files`, `changes` or `refs`.
	pub tab:       &'static str,
}

/// What a git block's button or menu item is about, as its handler sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitInput {
	/// The git block (none: the Files pane's Changes tab).
	pub pane:  Option<u64>,
	/// The repository's root, absolute on its host.
	pub root:  String,
	/// That host (its name).
	pub host:  String,
	/// The file, relative to the root ([`GitSpot::File`] and
	/// [`GitSpot::Lines`]).
	pub path:  Option<String>,
	/// The file's lines ([`GitSpot::Lines`]).
	pub lines: Option<crate::reviews::Lines>,
}

/// Which chrome formatters the plugins registered, so the chrome builds
/// their inputs only when one will read them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Formatters {
	/// `tern.chrome.tab_title`.
	pub tab:    bool,
	/// `tern.chrome.window_title`.
	pub window: bool,
	/// `tern.chrome.status`.
	pub status: bool,
}

/// A tab as `tern.chrome.tab_title` sees it (the formatter's cache key).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TabInput {
	/// The tab.
	pub id:       u64,
	/// Its session id.
	pub session:  u64,
	/// Its color label.
	pub color:    Option<&'static str>,
	/// Its one-based position within its session.
	pub position: usize,
	/// Its focused block.
	pub pane:     u64,
	/// The name the user gave it.
	pub name:     Option<String>,
	/// Its focused pane's directory.
	pub cwd:      String,
	/// Its focused pane's program.
	pub program:  String,
	/// Its focused pane's title.
	pub title:    String,
	/// How many panes it has.
	pub panes:    usize,
	/// Whether one of them is busy.
	pub busy:     bool,
}

impl TabInput {
	/// What `s` says about tab `tab`.
	pub fn of(s: &Session, tab: &Tab) -> Self {
		Self::at(tab, s.tab_number(tab.id).unwrap_or_default(), |id| s.pane(id))
	}

	/// What `s` says about each of its tabs, in order (`cx.session:tabs()`):
	/// the panes indexed and the positions counted once for all of them,
	/// where [`Self::of`] searches both for each tab.
	pub fn all(s: &Session) -> Vec<Self> {
		let mut panes = stencil_hash::HashMap::<u64, &Pane>::with_capacity_and_hasher(
			s.panes.len(),
			Default::default(),
		);
		for pane in &s.panes {
			panes.entry(pane.id).or_insert(pane);
		}
		let mut positions = stencil_hash::HashMap::<u64, usize>::default();
		s.tabs
			.iter()
			.map(|tab| {
				let position = positions.entry(tab.space).or_default();
				*position += 1;
				Self::at(tab, *position, |id| panes.get(&id).copied())
			})
			.collect()
	}

	/// Tab `tab` at one-based `position` in its session, its panes found by
	/// `pane`.
	fn at<'s>(tab: &Tab, position: usize, pane: impl Fn(u64) -> Option<&'s Pane>) -> Self {
		let focus = pane(tab.focus);
		// As `Session::tab_busy` reads it.
		let busy = tab
			.blocks()
			.iter()
			.any(|&id| pane(id).is_some_and(Pane::busy));
		Self {
			id: tab.id,
			session: tab.space,
			color: tab.color.map(|c| c.key()),
			position,
			pane: tab.focus,
			name: tab.name.clone(),
			cwd: focus.map_or_default(|p| p.dir.path.to_string_lossy().into_owned()),
			program: focus.map_or_default(Pane::program_name),
			title: focus.map_or_default(Pane::label),
			panes: tab.root.leaves().len(),
			busy,
		}
	}
}

/// A session as `cx.session:sessions()` and `tern.chrome.session_item` see it.
pub struct SessionInput {
	/// The session.
	pub id:      u64,
	/// What the user calls it.
	pub name:    String,
	/// Its color label.
	pub color:   Option<&'static str>,
	/// Whether the window shows it.
	pub current: bool,
	/// Whether it is locked against closing.
	pub locked:  bool,
	/// Its tabs, in order.
	pub tabs:    Vec<u64>,
}

impl SessionInput {
	/// What `s` says about session `space`.
	pub fn of(s: &Session, space: &Space) -> Self {
		Self {
			id:      space.id,
			name:    space.name.clone(),
			color:   space.color.map(|c| c.key()),
			current: space.id == s.space,
			locked:  space.locked,
			tabs:    s
				.tabs
				.iter()
				.filter(|t| t.space == space.id)
				.map(|t| t.id)
				.collect(),
		}
	}
}

/// The window as `tern.chrome.window_title` sees it (the formatter's cache
/// key).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WinInput {
	/// The current session's name.
	pub space: String,
	/// The active tab's title.
	pub tab:   Option<String>,
	/// The focused pane.
	pub pane:  Option<u64>,
	/// Its directory.
	pub cwd:   Option<String>,
	/// How many tabs the current session has.
	pub tabs:  usize,
}

impl WinInput {
	/// What `s` says about the window.
	pub fn of(s: &Session) -> Self {
		let focus = s.focused();
		Self {
			space: s
				.spaces
				.iter()
				.find(|x| x.id == s.space)
				.map_or_default(|x| x.name.clone()),
			tab:   s.tab().map(|t| s.tab_title(t)),
			pane:  focus.map(|p| p.id),
			cwd:   focus.map(|p| p.dir.path.to_string_lossy().into_owned()),
			tabs:  s.space_tabs(s.space).len(),
		}
	}
}

/// A pane as `tern.chrome.status` and `cx.session:panes()` see it (the
/// formatter's cache key).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PaneInput {
	/// The pane.
	pub pane:      u64,
	/// Its directory.
	pub cwd:       String,
	/// Its program.
	pub program:   String,
	/// The program in front of its terminal
	/// ([`Session::foreground_program`]).
	pub front:     Option<String>,
	/// Its title.
	pub title:     String,
	/// Whether the block reports work in progress.
	pub busy:      bool,
	/// The native block kind.
	pub kind:      &'static str,
	/// The tab holding it.
	pub tab:       Option<u64>,
	/// Whether it has window focus.
	pub focused:   bool,
	/// Whether it floats over another pane.
	pub floating:  bool,
	/// Whether it is parked, out of every tab ([`crate::session::park`]).
	pub parked:    bool,
	/// Whether the terminal is listening or showing a prompt.
	pub at_prompt: bool,
	/// The current command and its start time.
	pub running:   Option<(String, web_time::Instant)>,
	/// The last command, status and duration in milliseconds.
	pub last:      Option<(String, i32, u128)>,
	/// The exited program's status.
	pub exited:    Option<i32>,
	/// Why its program failed to start.
	pub error:     Option<String>,
	/// Whether it has an unseen alert.
	pub alert:     bool,
	/// What its program reports it is doing, as `status_changed` last told
	/// it; `None` for a native block, which runs none.
	pub status:    Option<AttentionState>,
	/// The browser address.
	pub url:       Option<String>,
	/// The native block's path.
	pub path:      Option<String>,
	/// The plugin-qualified block kind.
	pub block:     Option<String>,
}

impl PaneInput {
	/// What `session` knows about `pane`, without mounting or focusing it.
	pub fn of(session: &Session, pane: &Pane) -> Self {
		Self::at(session, pane, session.tab_of(pane.id), session.parked(pane.id))
	}

	/// What `session` knows about each pane a tab or a session's deck holds,
	/// in pane order (`cx.session:panes()`): the tabs' blocks indexed once,
	/// where [`Self::of`] searches every tab for each pane.
	pub fn all(session: &Session) -> Vec<Self> {
		let mut tab_at = stencil_hash::HashMap::<u64, usize>::with_capacity_and_hasher(
			session.panes.len(),
			Default::default(),
		);
		for (at, tab) in session.tabs.iter().enumerate() {
			for id in tab.blocks() {
				tab_at.entry(id).or_insert(at);
			}
		}
		session
			.panes
			.iter()
			.filter_map(|pane| {
				// What `blocks` leaves out (a glimpse) the tabs still hold.
				let tab = tab_at
					.get(&pane.id)
					.copied()
					.or_else(|| session.tab_of(pane.id));
				let parked = session.parked(pane.id);
				(tab.is_some() || parked).then(|| Self::at(session, pane, tab, parked))
			})
			.collect()
	}

	/// `pane`, in the tab at index `tab` of `session`'s, and `parked` or not.
	fn at(session: &Session, pane: &Pane, tab: Option<usize>, parked: bool) -> Self {
		let path = match &pane.body {
			crate::session::Body::File(block) => Some(block.file.path.as_path()),
			crate::session::Body::Git(block) => Some(block.root.as_path()),
			crate::session::Body::Sqlite(block) => block.target.path(),
			crate::session::Body::Notebook(block) => Some(block.path.as_path()),
			crate::session::Body::Board(block) => Some(block.path.as_path()),
			crate::session::Body::Profile(block) => Some(block.path.as_path()),
			crate::session::Body::Disasm(block) => Some(block.path.as_path()),
			_ => None,
		};
		let tab = tab.map(|at| &session.tabs[at]);
		Self {
			pane: pane.id,
			cwd: pane.dir.path.to_string_lossy().into_owned(),
			program: pane.program_name(),
			front: session.foreground_program(pane),
			title: pane.label(),
			busy: pane.busy(),
			kind: crate::view::read::kind(pane),
			tab: tab.map(|tab| tab.id),
			focused: session.focus_id() == Some(pane.id),
			floating: tab.is_some_and(|tab| tab.pips.iter().any(|pip| pip.pane == pane.id)),
			parked,
			at_prompt: pane.at_prompt(),
			running: pane
				.commands
				.running
				.as_ref()
				.map(|run| (run.line.clone(), run.started)),
			last: pane
				.commands
				.last
				.as_ref()
				.map(|last| (last.line.clone(), last.status, last.took.as_millis())),
			exited: pane.exited,
			error: pane.error.clone(),
			alert: pane.signals.alert.is_some(),
			status: pane.body.is_program().then_some(pane.signals.status),
			url: pane.page().map(|page| page.url.clone()),
			path: path.map(|path| path.to_string_lossy().into_owned()),
			block: pane.plugin.as_ref().map(|plugin| plugin.kind.clone()),
		}
	}

	/// The existing status formatter payload with native ids.
	pub fn value(&self) -> serde_json::Value {
		serde_json::json!({
			"pane": self.pane, "cwd": self.cwd, "program": self.program,
			"foreground_program": self.front, "title": self.title,
			"kind": self.kind, "tab": self.tab, "focused": self.focused, "floating": self.floating,
			"parked": self.parked, "busy": self.busy, "at_prompt": self.at_prompt,
			"running": self.running.as_ref().map(|(line, started)| serde_json::json!({
				"line": line, "ms": stencil_time::clock::since(*started).as_millis() })),
			"last": self.last.as_ref().map(|(line, status, ms)| serde_json::json!({
				"line": line, "status": status, "took_ms": ms })),
			"exited": self.exited, "error": self.error, "alert": self.alert,
			"status": self.status.map(|status| serde_json::json!({
				"state": status.agent_state(), "outcome": status.outcome() })),
			"url": self.url, "path": self.path, "block": self.block,
		})
	}

	/// Pane information without shell state on native or plugin blocks.
	pub fn info(&self) -> serde_json::Value {
		let mut value = self.value();
		if !matches!(self.kind, "terminal" | "agent")
			&& let Some(fields) = value.as_object_mut()
		{
			for key in
				["program", "foreground_program", "at_prompt", "running", "last", "busy", "exited"]
			{
				fields.remove(key);
			}
		}
		value
	}
}

/// Where a `how` name
/// (`default|beside|below|split|tab|replace|over|preview|glimpse`) opens a
/// file, `focus` being the focused pane (`replace`, `over`); `None` for an
/// unknown name.
pub fn how(name: &str, focus: Option<u64>) -> Option<Where> {
	Some(match name {
		"default" => Where::Default,
		"beside" | "split" => Where::Beside,
		"below" => Where::Below,
		"tab" => Where::Tab,
		"replace" => focus.map_or(Where::Default, Where::Replace),
		"over" => focus.map_or(Where::Default, Where::Over),
		"preview" => Where::Preview,
		"glimpse" => Where::Glimpse,
		_ => return None,
	})
}

/// The web client's window half: no Lua, so no plugins, and every call says
/// no plugin acted.
#[cfg(wasm)]
#[derive(Debug, Default)]
pub struct Window {
	keys: PluginKeys,
}

#[cfg(wasm)]
impl Window {
	/// Bumps on every (re)load; always 0 here.
	pub const fn version(&self) -> u64 {
		0
	}

	/// The keymap's plugin layer: none.
	pub const fn keys(&self) -> &PluginKeys {
		&self.keys
	}

	/// No scoped commands here.
	pub const fn scope(&self, _: &str) -> Option<&str> {
		None
	}

	/// The plugins' palette rows: none.
	pub const fn commands(&self) -> &[Command] {
		&[]
	}

	/// Whether a plugin listens to `editor_hover`: none here.
	pub const fn editor_hover(&self) -> bool {
		false
	}

	/// This window's plugins: none.
	pub const fn loaded(&self) -> Vec<tern_plugins::catalog::Entry> {
		Vec::new()
	}

	/// The chrome formatters registered: none.
	pub const fn formatters(&self) -> Formatters {
		Formatters { tab: false, window: false, status: false }
	}

	/// Whether `window_start` ran: nothing to run here.
	pub const fn settled(&self) -> bool {
		true
	}

	/// No formatter retitles a tab.
	pub const fn tab_title(&self, _: &TabInput) -> Option<String> {
		None
	}

	/// No formatter retitles the window.
	pub const fn window_title(&self, _: &WinInput) -> Option<String> {
		None
	}

	/// No formatter adds status segments.
	pub const fn status(&self, _: &PaneInput) -> Vec<Segment> {
		Vec::new()
	}

	/// No plugin has a status formatter.
	pub const fn status_sources(&self) -> Vec<StatusSource> {
		Vec::new()
	}

	/// The plugins' widgets: none.
	pub const fn widgets(&self) -> Vec<WidgetDecl> {
		Vec::new()
	}

	/// No window half offers a widget here.
	pub const fn offers(&self, _: &str, _: &str) -> bool {
		false
	}

	/// No plugin widget renders here.
	pub const fn widget(
		&self,
		_: &str,
		_: &str,
		_: Option<&PaneInput>,
	) -> Option<tern_plugins::widget::WidgetView> {
		None
	}

	/// No window renderer loads widget styles here.
	const fn widget_style_revision(&self, _: &str) -> Option<u64> {
		None
	}

	/// The Files pane's plugin buttons: none.
	pub const fn files_buttons(&self) -> &[PaneButton] {
		&[]
	}

	/// The git blocks' plugin buttons and menu items: none.
	pub const fn git_entries(&self, _: GitSpot) -> &[PaneButton] {
		&[]
	}
}

/// Loads nothing: the web client runs no Lua.
#[cfg(wasm)]
pub const fn load(_: &mut Tern) {}

/// Reloads nothing.
#[cfg(wasm)]
pub const fn reload(_: &mut Tern) {}

/// Reloads nothing.
#[cfg(wasm)]
pub const fn reload_one(_: &mut Tern, _: &str) {}

/// No plugin action runs here.
#[cfg(wasm)]
pub const fn run_action(_: &mut Tern, _: &str) -> bool {
	false
}

/// No Files pane button runs here.
#[cfg(wasm)]
pub const fn files_button(_: &mut Tern, _: &str, _: &str, _: &FilesInput) -> bool {
	false
}

/// No git block button or menu item runs here.
#[cfg(wasm)]
pub const fn git_entry(_: &mut Tern, _: GitSpot, _: &str, _: &str, _: &GitInput) -> bool {
	false
}

/// No plugin hears a hover here.
#[cfg(wasm)]
pub const fn editor_hover(_: &mut Tern, _: &EditorHover) {}

/// No override runs here.
#[cfg(wasm)]
pub const fn override_command(_: &mut Tern, _: &str) -> bool {
	false
}

/// No route runs here.
#[cfg(wasm)]
pub const fn route_open(_: &mut Tern, _: &OpenRequest) -> Option<Decision> {
	None
}

/// No route runs here.
#[cfg(wasm)]
pub const fn route_link(_: &mut Tern, _: &LinkRequest) -> Option<Decision> {
	None
}

/// No plugin block here.
#[cfg(wasm)]
pub const fn focused_block(_: &Tern) -> Option<&str> {
	None
}

/// No plugin rows here.
#[cfg(wasm)]
pub const fn palette_commands(_: &mut Tern, _: Option<&str>) -> Vec<Command> {
	Vec::new()
}

/// No window hook runs here.
#[cfg(wasm)]
pub const fn window_start(_: &mut Tern) {}

/// The web client runs no window plugin callbacks.
#[cfg(wasm)]
pub const fn locale_changed(_: &mut Tern, _: &stencil_i18n::Locale, _: &stencil_i18n::Locale) {}

/// No plugin wakes the window here.
#[cfg(wasm)]
pub fn set_wake(_: &mut Tern, _: stencil_thread::Wake) {}

/// Drops the session's events (no handler hears them here); no timer runs.
#[cfg(wasm)]
pub fn poll(app: &mut Tern) -> Option<web_time::Instant> {
	app.session.plugin.events.clear();
	None
}
