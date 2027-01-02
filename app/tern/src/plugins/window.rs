//! The window half of plugins: one Luau VM per plugin with a `window` entry,
//! on the UI thread ([`Window`], `Tern.plugins`).
//!
//! Loading runs each entry, whose `tern.command`, `tern.bind`,
//! `tern.override`, `tern.route`, `tern.chrome`, `tern.css`, `tern.on` and
//! `tern.carly` calls fill the plugin's handler tables. Every call that hands a
//! handler a `cx` goes through [`with`], which takes the runtime out of the
//! window for the call's duration: a handler that reaches a hook path again (an
//! override running the built-in command through `cx:command`) finds no
//! plugins there and runs Tern's own behavior, which is what keeps
//! overrides and routes from recursing.
//!
//! Budgets: chrome formatters (widgets' `render` and menu items' computed
//! titles among them) and `available` 4 ms, everything else 50 ms
//! ([`tern_plugins::vm::Vm::call`]); a failure becomes an error toast
//! "Plugin <name>: <hook> failed" with the error's first line.

use std::{
	borrow::Cow,
	cell::RefCell,
	collections::{BTreeMap, HashMap, VecDeque},
	hash::Hash,
	rc::{Rc, Weak},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	time::{Duration, Instant},
};

use mlua::{FromLua, Function, Lua, MultiValue, Table, Value};
use stencil_git::{
	model::{Operation, Working},
	repo::RepoSession,
	repos::Place,
};
use stencil_i18n::{Locale, with_locale};
use stencil_kit::ToastLevel;
use stencil_ui::Document;
use tern_plugins::{
	catalog::{Entry, Problem, Status},
	clock::Clock,
	manifest::{Installed, Package, Paths},
	sources::Sources,
	vm::{self, Children, Context, Failure, Setup, Vm},
	watch::Watcher,
	widget::{self, WidgetView},
};

use super::{
	Command, Decision, EditorHover, Event, FilesInput, Formatters, GitInput, GitSpot, LinkRequest,
	OpenRequest, PaneButton, PaneInput, PluginKeys, Segment, SessionInput, StatusSource, TabInput,
	WidgetDecl, WinInput, cx, ops::lua_id,
};
use crate::{
	reviews,
	session::{Session, Toast, hosts},
	settings::Settings,
	view::{
		Tern,
		git::review::{self, Watched},
		services::Capability,
	},
};

pub mod carly;
mod mounts;
mod reads;
mod secrets;
mod sheets;
mod tools;

use reads::{Asked, Found, Half, Job, Reading};
use sheets::Lookups;

/// The budget of a chrome formatter or an `available` check.
const FORMATTER: Duration = Duration::from_millis(4);
/// The budget of every other window call.
const CALL: Duration = Context::Window.budget();
/// Most inputs a formatter's cache keeps before it starts over.
const CACHE_MAX: usize = 256;
/// The `tern.on` names the window context knows.
const EVENTS: [&str; 32] = [
	"window_start",
	"locale",
	"canvas_action",
	"canvas_resized",
	"widget_action",
	"annotation",
	"notification_action",
	"editor_hover",
	"budget",
	"agent_state",
	"status_changed",
	"review_changed",
	"git_changed",
	"settings_changed",
	"focus",
	"pane_created",
	"pane_closed",
	"pane_exited",
	"pane_alert_changed",
	"tab_created",
	"tab_closed",
	"command_started",
	"command_finished",
	"cwd",
	"title",
	"agent_finished",
	"float_moved",
	"split_resized",
	"zoom_changed",
	"session_ended",
	"process_exit",
	"unload",
];

/// The window half of this machine's plugins (`Tern.plugins`). The default
/// has none; it is also what stands in while a call has the runtime out
/// ([`with`]).
#[derive(Default)]
pub struct Window {
	/// The plugins loaded and the lifecycle around them.
	registry: Registry,
	/// What the plugins registered, read back on every [`Window::rebuild`].
	contrib:  Contributions,
	/// The chrome formatters' results, dropped on a reload, locale change,
	/// registration or `tern.chrome.refresh`, and pending failures.
	chrome:   ChromeCache,
	/// The `agent_state` polling.
	agents:   AgentWatch,
	/// What reviews last showed, while a plugin listens to
	/// `review_changed`.
	reviews:  Option<BTreeMap<u64, Watched>>,
	/// What the open repositories last held, while a plugin listens to
	/// `git_changed`.
	repos:    Option<HashMap<Place, RepoSeen>>,
	/// The preferences at the last render, while a plugin listens to
	/// `settings_changed`.
	settings: Option<Box<Settings>>,
	/// What reaches outside the VMs: the wake, the watcher, Carly's queued
	/// questions and the processes that outlive a reload.
	host:     Host,
	/// The `tern.ui` mounts in the window.
	mounts:   mounts::Live,
	/// Session events a poll took but had no turn left to hand out, oldest
	/// first ([`deliver_events`]).
	unheard:  VecDeque<Delivery>,
}

/// The loaded plugins and their (re)load lifecycle.
#[derive(Default)]
struct Registry {
	/// The plugins with a window entry that loaded, by id.
	plugins:      Vec<WindowPlugin>,
	/// After a burst, give the next plugin the first turn.
	next_ready:   usize,
	/// Every local plugin with its status here.
	entries:      Vec<Entry>,
	/// Directory entries that are not usable plugins.
	problems:     Vec<Problem>,
	/// The window entries that failed to load (id, error): a reload with
	/// the same failures does not toast them again.
	failed:       Vec<(String, String)>,
	/// The style sheets installed (`plugin:local:<id>:<name>`).
	sheets:       Vec<String>,
	/// Bumped on every (re)load, registration or locale change.
	version:      u64,
	/// Loaded (the placeholder of [`with`] is not).
	live:         bool,
	/// The window settled and `window_start` ran.
	settled:      bool,
	/// The plugins whose `window_start` handlers ran (a reload doesn't run
	/// them again; a plugin new since does).
	started:      Vec<String>,
	/// A reload was asked while the runtime was out: [`with`] or [`poll`]
	/// runs it.
	reload_asked: bool,
}

impl Registry {
	/// The manifest metadata for this window plugin.
	fn entry(&self, plugin: &WindowPlugin) -> Option<&Entry> {
		self.entries.iter().find(|e| e.id == plugin.vm.id())
	}

	/// The localized manifest name, or the VM's name for an in-memory plugin.
	fn plugin_name<'a>(&'a self, plugin: &'a WindowPlugin) -> &'a str {
		self
			.entry(plugin)
			.map_or_else(|| plugin.vm.name(), Entry::localized_name)
	}
}

/// What every plugin registered, gathered in plugin order.
#[derive(Default)]
struct Contributions {
	/// Shortcuts and command scopes (shared with [`with`]'s placeholder).
	keys:          Rc<PluginKeys>,
	/// The plugins' palette rows (shared with [`with`]'s placeholder).
	commands:      Rc<[Command]>,
	/// The plugins' buttons and menu items on built-in panes (shared with
	/// [`with`]'s placeholder).
	buttons:       Rc<Buttons>,
	/// Which chrome formatters exist.
	formatters:    Formatters,
	/// `tern.chrome.program_icon` choices, the first plugin's for a key
	/// (plugin id order); the session wears them ([`settle`]).
	program_icons: Vec<(String, tern_icons::Icon)>,
	/// The plugins' `tern.chrome.widget` widgets, by plugin id then
	/// registration order.
	widgets:       Vec<WidgetDecl>,
	/// A plugin listens to `editor_hover`: file editors track the pointer.
	editor_hover:  bool,
}

/// The plugins' buttons and menu items on built-in panes, in plugin order.
#[derive(Default, PartialEq, Eq)]
struct Buttons {
	/// The Files pane's header.
	files: Vec<PaneButton>,
	/// The git blocks', by [`GitSpot`].
	git:   [Vec<PaneButton>; GitSpot::ALL.len()],
}

/// The chrome formatters' cached results, by input.
#[derive(Default)]
struct ChromeCache {
	/// `tern.chrome.tab_title` results by input.
	tab_titles:   RefCell<HashMap<TabInput, Option<String>>>,
	/// `tern.chrome.window_title` results by input.
	win_titles:   RefCell<HashMap<WinInput, Option<String>>>,
	/// `tern.chrome.status` results by input.
	statuses:     RefCell<HashMap<PaneInput, Vec<Segment>>>,
	/// The widgets' renders by input.
	widget_views: RefCell<WidgetViews>,
	/// Formatter failures waiting to be toasted ([`poll`]).
	failures:     RefCell<Vec<Toast>>,
	/// A plugin called `tern.chrome.refresh`: the caches are dropped and the
	/// chrome redraws once a call that may render returns ([`with`]).
	redraw:       bool,
}

/// The agents' states, looked at while a plugin listens to `agent_state`
/// ([`agent_states`]).
#[derive(Default)]
struct AgentWatch {
	/// Each agent's state at the last look.
	states: Option<HashMap<u64, &'static str>>,
	/// When agents' states were last looked at.
	at:     Option<Instant>,
	/// A look put off to then (the last was too recent).
	due:    Option<Instant>,
}

/// What `git_changed` compares of a repository.
struct RepoSeen {
	/// The session's version then: an equal one means nothing to compare.
	version:   u64,
	/// Its [`Snapshot::refs_sig`](stencil_git::model::Snapshot::refs_sig).
	refs_sig:  u64,
	/// Its index and worktree status.
	working:   Working,
	/// The operation git was in the middle of.
	operation: Option<Operation>,
}

impl RepoSeen {
	fn of(repo: &RepoSession) -> Self {
		Self {
			version:   repo.version,
			refs_sig:  repo.snap.refs_sig,
			working:   repo.snap.working.clone(),
			operation: repo.snap.operation.clone(),
		}
	}

	/// Takes what `repo` holds now; `true` when it is something else.
	fn update(&mut self, repo: &RepoSession) -> bool {
		if self.version == repo.version {
			return false;
		}
		let snap = &repo.snap;
		if self.refs_sig == snap.refs_sig
			&& self.working == snap.working
			&& self.operation == snap.operation
		{
			self.version = repo.version;
			return false;
		}
		*self = Self::of(repo);
		true
	}
}

/// The window's links outside the plugin VMs, kept across reloads.
#[derive(Default)]
struct Host {
	/// User questions queued while a plugin handler has the runtime out.
	carly_asks: Vec<String>,
	/// This is the stand-in a plugin handler leaves while it has the
	/// runtime out ([`with`]).
	out:        bool,
	/// Plugin actions (`cx:action("plugin.…")`) a handler ran while it had
	/// the runtime out; they run once it is back.
	actions:    Vec<String>,
	/// Watches the plugins directory (none for ephemeral sessions).
	watcher:    Option<Watcher>,
	/// Set when the packages changed before `watcher` saw them
	/// ([`reads::recheck`]).
	stale:      Arc<AtomicBool>,
	/// The packages a reload asked for, while a worker reads them.
	reading:    Option<Reading>,
	/// The window's wake, once it exists: timers, processes and the
	/// watcher call it from other threads.
	wake:       stencil_thread::Later,
	/// Each plugin's `tern.process.run` children, kept across reloads: one
	/// that ends after its VM is gone reaches the new VM's `process_exit`
	/// handlers.
	children:   HashMap<String, Children>,
}

/// One loaded plugin's window half.
struct WindowPlugin {
	/// An unfinished batch, in VM order. Drop its Lua handles before the VM.
	pending:        std::vec::IntoIter<vm::Ready>,
	/// Events still in the session when this VM replaced another. Other
	/// plugins and non-Lua observers still need that prefix.
	skip:           usize,
	/// Its VM.
	vm:             Vm,
	/// Its `tern.css` sheets waiting for the files they name.
	lookups:        Lookups,
	/// The revision of its widget sheet, carried by its rendered widgets.
	style_revision: Option<u64>,
	/// What its entry registered.
	handlers:       Rc<RefCell<Handlers>>,
	/// Its `[ui.<name>]` entries, which `tern.ui.mount` mounts by name.
	ui:             Vec<Rc<tern_plugins::catalog::UiBundle>>,
	/// Its package's own icons, which its commands and widgets name.
	/// Held for its drop, which lets them go.
	_icons:         tern_surface::icons::PackageIcons,
}

/// What a plugin's window entry registered.
#[derive(Default)]
struct Handlers {
	/// `tern.command` rows.
	commands:      Vec<Def>,
	/// `tern.bind` and `keys`, in registration order.
	binds:         Vec<Binding>,
	/// Function binds, `plugin.<id>.bind.<n>` naming the `n`th.
	funcs:         Vec<Function>,
	/// `tern.override`: command id, handler.
	overrides:     Vec<(String, Function)>,
	/// `tern.route.open` handlers.
	open:          Vec<Function>,
	/// `tern.route.link` handlers.
	link:          Vec<Function>,
	/// `tern.chrome.tab_title`.
	tab_title:     Option<Function>,
	/// `tern.chrome` context menu items, by [`MenuSpot`], in registration
	/// order.
	menus:         [Vec<Rc<MenuItemDef>>; MenuSpot::ALL.len()],
	/// `tern.chrome.window_title`.
	window_title:  Option<Function>,
	/// `tern.chrome.status`.
	status:        Option<Function>,
	/// `tern.chrome.widget` widgets, in registration order.
	widgets:       Vec<widget::Spec>,
	/// `tern.chrome.program_icon`: program key or command name
	/// (lowercase), icon.
	program_icons: Vec<(String, tern_icons::Icon)>,
	/// `tern.files.button` buttons.
	files:         Vec<ButtonDef>,
	/// `tern.git` buttons and menu items, by [`GitSpot`].
	git:           [Vec<ButtonDef>; GitSpot::ALL.len()],
	/// `tern.on`: event name, handler.
	events:        Vec<(String, Function)>,
	/// Carly's documented exports.
	carly_exports: Vec<carly::Export>,
	/// Carly's request context provider.
	carly_context: Option<Function>,
	/// Cross-VM exports awaiting a callback.
	carly_pending: Vec<carly::Pending>,
	/// `tern.css` sheets not installed yet: name, source.
	sheets:        Vec<(String, String)>,
	/// `tern.ui.mount` mounts it wants shown.
	mounts:        mounts::Requests,
	/// Rows, binds, formatters or widgets changed since the window last read
	/// them.
	changed:       bool,
	/// `tern.chrome.refresh` was called since the window last read it.
	refresh:       bool,
	/// One of this plugin's formatters runs now (`tern.chrome.refresh`
	/// refuses: it would run the formatter again on every frame).
	formatting:    bool,
}

/// A `tern.command` row.
struct Def {
	/// Its id within the plugin.
	id:          String,
	/// The block kind this command requires, if any.
	block:       Option<String>,
	/// Its label.
	title:       String,
	/// The hint in Settings › Keyboard.
	description: Option<String>,
	/// Its icon's name.
	icon:        String,
	/// Its palette group, or the plugin's localized name when omitted.
	group:       Option<String>,
	/// Whether it shows now.
	available:   Option<Function>,
	/// What it does.
	run:         Function,
}

/// A binding from `tern.bind` or a `tern.command` row's `keys`.
struct Binding {
	/// The chord.
	chord:   String,
	/// The action's name.
	action:  String,
	/// Whether re-registering the command replaces this binding.
	command: bool,
}

/// Plugin widgets' renders, each widget named by its index in
/// [`Window::widgets`]: with no pane focused, and by focused pane.
#[derive(Default)]
struct WidgetViews {
	/// With no pane focused.
	idle:  HashMap<usize, Option<WidgetView>>,
	/// By the focused pane.
	panes: HashMap<PaneInput, HashMap<usize, Option<WidgetView>>>,
}

/// A plugin button or menu item on a built-in pane.
struct ButtonDef {
	/// Its id within the plugin.
	id:    String,
	/// Its tooltip or label.
	title: String,
	/// Its icon's name.
	icon:  String,
	/// What a click runs.
	run:   Function,
}

impl Window {
	/// Bumps on every (re)load, registration or locale change: the keymap,
	/// palette, CSS and chrome caches compare it.
	pub const fn version(&self) -> u64 {
		self.registry.version
	}

	/// Shortcuts and command scopes for the keymap.
	pub fn keys(&self) -> &PluginKeys {
		&self.contrib.keys
	}

	/// The block kind `action` requires, if any.
	pub fn scope(&self, action: &str) -> Option<&str> {
		self.keys().scopes.get(action).map(String::as_str)
	}

	/// The plugins' palette rows (before their `available` checks).
	pub fn commands(&self) -> &[Command] {
		&self.contrib.commands
	}

	/// The plugins' Files pane header buttons, in plugin order.
	pub fn files_buttons(&self) -> &[PaneButton] {
		&self.contrib.buttons.files
	}

	/// The plugins' buttons or menu items at `spot` of the git blocks, in
	/// plugin order.
	pub fn git_entries(&self, spot: GitSpot) -> &[PaneButton] {
		&self.contrib.buttons.git[spot as usize]
	}

	/// Whether a plugin listens to `editor_hover` (file editors then report
	/// where the pointer rests).
	pub fn editor_hover(&self) -> bool {
		self.contrib.editor_hover
	}

	/// Plugin `plugin`'s live window mount `id`, for granting it native
	/// leaves (`view::replica::providers`).
	pub(crate) fn mount_mut(
		&mut self,
		plugin: &str,
		id: &str,
	) -> Option<&mut crate::view::replica::mount::Mount> {
		self.mounts.get_mut(plugin, id)
	}

	/// This window's local plugins with their status and the window hooks
	/// paused now (Preferences › Plugins).
	pub fn loaded(&self) -> Vec<Entry> {
		let mut entries = self.registry.entries.clone();
		for entry in &mut entries {
			if let Some(p) = self.registry.plugins.iter().find(|p| p.vm.id() == entry.id) {
				entry.paused = p.vm.paused();
			}
		}
		entries
	}

	/// Plugins directory entries that are not usable plugins, and why.
	pub fn problems(&self) -> &[Problem] {
		&self.registry.problems
	}

	/// Which chrome formatters the plugins registered.
	pub const fn formatters(&self) -> Formatters {
		self.contrib.formatters
	}

	/// Whether a reload still waits for its packages to be read, or a
	/// `tern.css` sheet for the files it names.
	pub fn reading(&self) -> bool {
		self.host.reading.is_some() || self.registry.plugins.iter().any(|p| !p.lookups.is_empty())
	}

	/// Whether the window settled and `window_start` ran.
	pub const fn settled(&self) -> bool {
		self.registry.settled
	}

	/// Tab `tab`'s title from the first plugin whose `tern.chrome.tab_title`
	/// gives one; computed once per distinct input until a reload,
	/// registration, locale change or `tern.chrome.refresh`.
	pub fn tab_title(&self, tab: &TabInput) -> Option<String> {
		if !self.contrib.formatters.tab {
			return None;
		}
		cached(&self.chrome.tab_titles, tab, || {
			self.registry.plugins.iter().find_map(|p| {
				let func = p.handlers.borrow().tab_title.clone()?;
				self
					.format(p, "tab_title", &func, |lua| tab_table(lua, tab), title)
					.flatten()
			})
		})
	}

	/// The window's title from the first plugin whose
	/// `tern.chrome.window_title` gives one; cached as [`Self::tab_title`]
	/// is.
	pub fn window_title(&self, win: &WinInput) -> Option<String> {
		if !self.contrib.formatters.window {
			return None;
		}
		cached(&self.chrome.win_titles, win, || {
			self.registry.plugins.iter().find_map(|p| {
				let func = p.handlers.borrow().window_title.clone()?;
				self
					.format(p, "window_title", &func, |lua| win_table(lua, win), title)
					.flatten()
			})
		})
	}

	/// Every plugin's status segments (the `status` widget's) for the
	/// focused pane `pane`, in plugin order; cached as [`Self::tab_title`]
	/// is.
	pub fn status(&self, pane: &PaneInput) -> Vec<Segment> {
		if !self.contrib.formatters.status {
			return Vec::new();
		}
		cached(&self.chrome.statuses, pane, || {
			self
				.registry
				.plugins
				.iter()
				.flat_map(|p| {
					let Some(func) = p.handlers.borrow().status.clone() else {
						return Vec::new();
					};
					self
						.format(
							p,
							"status",
							&func,
							|lua| pane_value(lua, pane, &pane.value()),
							|_, v| segments(p.vm.id(), v),
						)
						.unwrap_or_default()
				})
				.collect()
		})
	}

	/// The plugins with a `tern.chrome.status` formatter, in plugin order
	/// (the order of [`Self::status`]'s segments).
	pub fn status_sources(&self) -> Vec<StatusSource> {
		self
			.registry
			.plugins
			.iter()
			.filter(|p| p.handlers.borrow().status.is_some())
			.map(|p| {
				let id = p.vm.id();
				let entry = self.registry.entry(p);
				StatusSource {
					id:     id.to_owned(),
					name:   entry.map_or_else(|| id.to_owned(), |e| e.localized_name().to_owned()),
					icon:   entry
						.map(|e| e.icon.clone())
						.filter(|icon| !icon.is_empty()),
					paused: p.vm.paused().iter().any(|hook| hook == "status"),
				}
			})
			.collect()
	}

	/// Every widget the plugins offer, by plugin id then registration order.
	pub fn widgets(&self) -> Vec<WidgetDecl> {
		self.contrib.widgets.clone()
	}

	/// Whether plugin `plugin`'s window half offers widget `widget`.
	pub fn offers(&self, plugin: &str, widget: &str) -> bool {
		self
			.contrib
			.widgets
			.iter()
			.any(|w| w.plugin == plugin && w.id == widget)
	}

	/// Plugin `plugin`'s widget `widget` rendered for `pane` (None: no pane
	/// focused); None when it is not registered or its render returns nil
	/// or fails. Cached as [`Self::tab_title`] is.
	pub fn widget(
		&self,
		plugin: &str,
		widget: &str,
		pane: Option<&PaneInput>,
	) -> Option<WidgetView> {
		let at = self
			.contrib
			.widgets
			.iter()
			.position(|w| w.plugin == plugin && w.id == widget)?;
		{
			let views = self.chrome.widget_views.borrow();
			let seen = match pane {
				None => views.idle.get(&at),
				Some(pane) => views.panes.get(pane).and_then(|by| by.get(&at)),
			};
			if let Some(view) = seen {
				return view.clone();
			}
		}
		let view = self.render(plugin, widget, pane);
		let mut views = self.chrome.widget_views.borrow_mut();
		let by = match pane {
			None => &mut views.idle,
			Some(pane) => {
				if !views.panes.contains_key(pane) && views.panes.len() >= CACHE_MAX {
					views.panes.clear();
				}
				views.panes.entry(pane.clone()).or_default()
			},
		};
		by.insert(at, view.clone());
		view
	}

	/// The widget sheet revision loaded by the current window renderer.
	pub(super) fn widget_style_revision(&self, plugin: &str) -> Option<u64> {
		self
			.registry
			.plugins
			.iter()
			.find(|p| p.vm.id() == plugin)?
			.style_revision
	}

	/// Runs plugin `plugin`'s widget `widget`'s `render` for `pane`.
	fn render(&self, plugin: &str, widget: &str, pane: Option<&PaneInput>) -> Option<WidgetView> {
		let p = self.registry.plugins.iter().find(|p| p.vm.id() == plugin)?;
		let func = p
			.handlers
			.borrow()
			.widgets
			.iter()
			.find(|w| w.id == widget)
			.map(|w| w.render.clone())?;
		let input = |lua: &Lua| {
			pane
				.map(|pane| pane_value(lua, pane, &pane.value()))
				.transpose()
		};
		self
			.format(
				p,
				&stencil_i18n::tr!(
					"cli.plugins_window.widget",
					widget = stencil_i18n::Arg::display(&widget),
				),
				&func,
				input,
				|_, v| widget::view(v),
			)
			.flatten()
	}

	/// Runs plugin `plugin`'s pure formatter `func` on the arguments `input`
	/// builds, under the formatter budget; a failure is toasted at the next
	/// [`poll`].
	fn format<A: mlua::IntoLuaMulti, R>(
		&self,
		plugin: &WindowPlugin,
		hook: &str,
		func: &Function,
		input: impl FnOnce(&Lua) -> mlua::Result<A>,
		convert: impl FnOnce(&Lua, Value) -> mlua::Result<R>,
	) -> Option<R> {
		plugin.handlers.borrow_mut().formatting = true;
		let result = plugin.vm.call(hook, FORMATTER, |lua| {
			let value = func.call::<Value>(input(lua)?)?;
			convert(lua, value)
		});
		plugin.handlers.borrow_mut().formatting = false;
		match result {
			Ok(out) => Some(out),
			Err(failure) => {
				if let Some(toast) = toast(plugin, &failure) {
					self.chrome.failures.borrow_mut().push(toast);
				}
				None
			},
		}
	}

	/// Reads the binds, rows and formatters every plugin registered and
	/// drops the formatters' caches.
	fn rebuild(&mut self) {
		self.contrib = Contributions::default();
		let (mut keys, mut commands) = (PluginKeys::default(), Vec::new());
		let mut buttons = Buttons::default();
		for p in &self.registry.plugins {
			let mut h = p.handlers.borrow_mut();
			h.changed = false;
			let name = self.registry.plugin_name(p);
			let id = p.vm.id();
			for bind in &h.binds {
				keys.actions.insert(bind.action.clone());
				keys.binds.push((bind.chord.clone(), bind.action.clone()));
			}
			for def in &h.commands {
				let command = def.command(id, name);
				keys.actions.insert(command.action.clone());
				if let Some(block) = &command.block {
					keys.scopes.insert(command.action.clone(), block.clone());
				}
				commands.push(command);
			}
			let button = |b: &ButtonDef| PaneButton {
				plugin: id.to_owned(),
				id:     b.id.clone(),
				title:  b.title.clone(),
				icon:   b.icon.clone(),
			};
			buttons.files.extend(h.files.iter().map(button));
			for (all, own) in buttons.git.iter_mut().zip(&h.git) {
				all.extend(own.iter().map(button));
			}
			self.contrib.editor_hover |= h.events.iter().any(|(e, _)| e == "editor_hover");
			self.contrib.formatters.tab |= h.tab_title.is_some();
			self.contrib.formatters.window |= h.window_title.is_some();
			self.contrib.formatters.status |= h.status.is_some();
			self
				.contrib
				.widgets
				.extend(h.widgets.iter().map(|w| WidgetDecl {
					plugin:      p.vm.id().to_owned(),
					plugin_name: name.to_owned(),
					id:          w.id.clone(),
					name:        w.name.clone(),
					description: w.description.clone(),
					icon:        w.icon.clone(),
					styles:      super::styles(&w.styles),
				}));
			for (key, icon) in &h.program_icons {
				if !self.contrib.program_icons.iter().any(|(k, _)| k == key) {
					self.contrib.program_icons.push((key.clone(), *icon));
				}
			}
		}
		self.contrib.keys = Rc::new(keys);
		self.contrib.commands = commands.into();
		self.contrib.buttons = Rc::new(buttons);
		self.registry.version += 1;
		self.chrome.forget();
	}
}

impl ChromeCache {
	/// Drops the formatters' caches: the next chrome sync calls them again.
	fn forget(&self) {
		self.tab_titles.borrow_mut().clear();
		self.win_titles.borrow_mut().clear();
		self.statuses.borrow_mut().clear();
		*self.widget_views.borrow_mut() = WidgetViews::default();
	}
}

impl Def {
	/// Its palette row, for plugin `plugin` and its display name `name`.
	fn command(&self, plugin: &str, name: &str) -> Command {
		Command {
			action:      format!("plugin.{plugin}.{}", self.id),
			block:       self.block.clone(),
			conditional: self.available.is_some(),
			title:       self.title.clone(),
			description: self.description.clone(),
			icon:        self.icon.clone(),
			group:       self
				.group
				.as_deref()
				.filter(|g| !g.is_empty())
				.unwrap_or(name)
				.to_owned(),
		}
	}
}

impl WindowPlugin {
	/// Runs `package`'s window entry, read into `sources`, in a fresh VM of
	/// the window with key `key` (`TERN_WINDOW_KEY` for its processes; each call
	/// with a `cx` sets it again, [`cx::scoped`]), its processes joining
	/// `children`.
	fn start(
		package: &Package,
		sources: Sources,
		paths: &Paths,
		key: &str,
		wake: stencil_thread::Wake,
		clock: Clock,
		children: &Children,
	) -> Result<Self, String> {
		let entry = sources.entry().to_owned();
		let vm = Vm::new(Setup {
			context: Context::Window,
			owner: vm::Owner { sources: Some(sources), ..vm::Owner::from(package) },
			profile: vm::Profile::Plugin,
			data: package.data_dir(paths),
			wake: wake.clone(),
			// Real time in a window; a headless session's virtual time, so
			// its `wait` fires them ([`poll`] and [`schedule_poll`] turn
			// their deadlines into delays for `Tern::wake_for_plugins`).
			clock,
		})?;
		vm.join(children);
		vm.lua()
			.set_app_data(cx::cap::Grants(package.manifest.capabilities.clone()));
		Vm::set_process_env(vm.lua(), crate::daemon::identity::WINDOW_KEY_ENV, key);
		// No pane runs them: a pane this window's process was started from
		// must not take `tern` commands to that pane's window
		// (`crate::daemon::script::pane_here`).
		Vm::set_process_env(vm.lua(), crate::daemon::identity::PANE_ENV, "");
		Vm::set_process_env(vm.lua(), crate::daemon::identity::PANE_SOCKET_ENV, "");
		let handlers = Rc::new(RefCell::new(Handlers::default()));
		let entries: Rc<[String]> = package.ui.iter().map(|b| b.name.clone()).collect();
		mounts::install(&vm, &handlers, wake.clone(), entries).map_err(|e| e.to_string())?;
		install(&vm, &handlers, wake.clone()).map_err(|e| e.to_string())?;
		let mut icons = tern_surface::icons::PackageIcons::default();
		icons.set(
			package
				.icons
				.iter()
				.map(|(name, svg)| (package.id(), name.as_str(), svg.as_str())),
		);
		vm.run(&entry)?;
		Ok(Self {
			pending: Default::default(),
			skip: 0,
			vm,
			lookups: Lookups::new(package.id(), package.dir.clone(), wake),
			style_revision: widget::style_revision(&package.widget_css),
			handlers,
			ui: package.ui.iter().cloned().map(Rc::new).collect(),
			_icons: icons,
		})
	}
}

/// Adds the window context's members to `vm`'s `tern` table, registering
/// into `handlers`; `wake` wakes the window (`tern.chrome.refresh`).
fn install(
	vm: &Vm,
	handlers: &Rc<RefCell<Handlers>>,
	wake: stencil_thread::Wake,
) -> mlua::Result<()> {
	carly::install(vm, handlers)?;
	secrets::install(vm)?;
	tools::install(vm)?;
	let lua = vm.lua();
	let tern = vm.api();
	let plugin = vm.id().to_owned();
	let h = Rc::clone(handlers);
	let id = plugin.clone();
	tern.set(
		"command",
		lua.create_function(move |lua, def: Table| {
			let cmd: String = def.get("id")?;
			if !valid_name(&cmd) || cmd == "bind" {
				return Err(mlua::Error::runtime(stencil_i18n::tr!(
					"cli.plugins_window.tern_command_bad_id_letters_digits_and",
					cmd = stencil_i18n::Arg::display(&cmd),
				)));
			}
			let icon = def
				.get::<Option<String>>("icon")?
				.and_then(|i| tern_plugins::vm::Vm::icon(lua, &i))
				.unwrap_or_else(|| "puzzle".to_owned());
			let block = def.get::<Option<String>>("block")?;
			if let Some(b) = &block
				&& !crate::view::keymap::native_scope(b)
				&& !b
					.strip_prefix(&format!("{id}."))
					.is_some_and(tern_plugins::catalog::valid_id)
			{
				return Err(mlua::Error::runtime(stencil_i18n::tr!(
					"cli.plugins_window.command_block",
					plugin = id.as_str(),
					value = b.as_str(),
				)));
			}
			let keys = def.get::<Option<Vec<String>>>("keys")?.unwrap_or_default();
			let row = Def {
				block,
				title: def.get("title")?,
				description: def.get("description")?,
				icon,
				group: def.get("group")?,
				available: def.get("available")?,
				run: def.get("run")?,
				id: cmd,
			};
			let action = format!("plugin.{id}.{}", row.id);
			let mut h = h.borrow_mut();
			let changed_scope = if let Some(old) = h.commands.iter_mut().find(|d| d.id == row.id) {
				let changed = old.block != row.block;
				*old = row;
				changed
			} else {
				h.commands.push(row);
				false
			};
			let owned = |b: &Binding| b.command && b.action == action;
			if changed_scope
				|| !h
					.binds
					.iter()
					.filter(|b| owned(b))
					.map(|b| &b.chord)
					.eq(&keys)
			{
				h.binds.retain(|b| !owned(b));
				h.binds.extend(keys.into_iter().map(|chord| Binding {
					chord,
					action: action.clone(),
					command: true,
				}));
			}
			h.changed = true;
			Ok(())
		})?,
	)?;

	let h = Rc::clone(handlers);
	let id = plugin;
	tern.set(
		"bind",
		lua.create_function(move |_, (chord, action): (String, Value)| {
			let mut h = h.borrow_mut();
			let name = match action {
				Value::String(s) => s.to_str()?.to_owned(),
				Value::Function(f) => {
					h.funcs.push(f);
					format!("plugin.{id}.bind.{}", h.funcs.len() - 1)
				},
				_ => {
					return Err(mlua::Error::runtime(
						stencil_i18n::tr!("cli.plugins_window.tern_bind_the_action_is_a_name")
							.into_owned(),
					));
				},
			};
			h.binds
				.push(Binding { chord, action: name, command: false });
			h.changed = true;
			Ok(())
		})?,
	)?;

	let h = Rc::clone(handlers);
	tern.set(
		"override",
		lua.create_function(move |_, (command, func): (String, Function)| {
			if crate::view::commands::Command::from_id(&command).is_none() {
				return Err(mlua::Error::runtime(stencil_i18n::tr!(
					"cli.plugins_window.tern_override_unknown_command",
					command = stencil_i18n::Arg::display(&command),
				)));
			}
			h.borrow_mut().overrides.push((command, func));
			Ok(())
		})?,
	)?;

	let route = lua.create_table()?;
	let h = Rc::clone(handlers);
	route.set(
		"open",
		lua.create_function(move |_, func: Function| {
			h.borrow_mut().open.push(func);
			Ok(())
		})?,
	)?;
	let h = Rc::clone(handlers);
	route.set(
		"link",
		lua.create_function(move |_, func: Function| {
			h.borrow_mut().link.push(func);
			Ok(())
		})?,
	)?;
	tern.set("route", route)?;

	let chrome = lua.create_table()?;
	for spot in MenuSpot::ALL {
		let h = Rc::clone(handlers);
		let api = format!("tern.chrome.{}", spot.name());
		chrome.set(
			spot.name(),
			lua.create_function(move |lua, def: Table| {
				let item = Rc::new(MenuItemDef::read(lua, &api, &def)?);
				let mut h = h.borrow_mut();
				let items = &mut h.menus[spot as usize];
				match items.iter_mut().find(|old| old.id == item.id) {
					Some(old) => *old = item,
					None => items.push(item),
				}
				h.changed = true;
				Ok(())
			})?,
		)?;
	}
	type Slot = fn(&mut Handlers) -> &mut Option<Function>;
	let slots: [(&str, Slot); 3] = [
		("tab_title", |h| &mut h.tab_title),
		("window_title", |h| &mut h.window_title),
		("status", |h| &mut h.status),
	];
	for (key, slot) in slots {
		let h = Rc::clone(handlers);
		chrome.set(
			key,
			lua.create_function(move |_, func: Function| {
				let mut h = h.borrow_mut();
				*slot(&mut h) = Some(func);
				h.changed = true;
				Ok(())
			})?,
		)?;
	}
	let h = Rc::clone(handlers);
	chrome.set(
		"widget",
		lua.create_function(move |lua, (id, spec): (String, Option<Table>)| {
			widget::check_id(&id)?;
			let def = spec.map(|spec| widget::spec(lua, &id, &spec)).transpose()?;
			let mut h = h.borrow_mut();
			match def {
				None => h.widgets.retain(|w| w.id != id),
				Some(def) => match h.widgets.iter_mut().find(|w| w.id == def.id) {
					Some(old) => *old = def,
					None => h.widgets.push(def),
				},
			}
			h.changed = true;
			Ok(())
		})?,
	)?;
	let h = Rc::clone(handlers);
	chrome.set(
		"program_icon",
		lua.create_function(move |_, (program, icon): (String, Option<String>)| {
			let key = program.trim().to_lowercase();
			if key.is_empty() {
				return Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_window.tern_chrome_program_icon_empty_program")
						.into_owned(),
				));
			}
			let icon = icon
				.map(|name| {
					tern_surface::icons::named(name.trim()).ok_or_else(|| {
						mlua::Error::runtime(stencil_i18n::tr!(
							"cli.plugins_window.tern_chrome_program_icon_unknown_icon",
							name = stencil_i18n::Arg::display(&name),
						))
					})
				})
				.transpose()?;
			let mut h = h.borrow_mut();
			h.program_icons.retain(|(k, _)| *k != key);
			if let Some(icon) = icon {
				h.program_icons.push((key, icon));
			}
			h.changed = true;
			Ok(())
		})?,
	)?;
	let h = Rc::clone(handlers);
	chrome.set(
		"refresh",
		lua.create_function(move |_, ()| {
			let mut h = h.borrow_mut();
			if h.formatting {
				return Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_window.tern_chrome_refresh_not_from_a_formatter")
						.into_owned(),
				));
			}
			h.refresh = true;
			drop(h);
			wake.wake();
			Ok(())
		})?,
	)?;
	tern.set("chrome", chrome)?;

	let files = lua.create_table()?;
	files.set("button", button_fn(lua, handlers, "tern.files.button", |h| &mut h.files)?)?;
	tern.set("files", files)?;

	let git = lua.create_table()?;
	for spot in GitSpot::ALL {
		let api = format!("tern.git.{}", spot.name());
		git.set(spot.name(), button_fn(lua, handlers, api, move |h| &mut h.git[spot as usize])?)?;
	}
	tern.set("git", git)?;

	let h = Rc::clone(handlers);
	tern.set(
		"css",
		lua.create_function(move |_, (sheet, source): (String, String)| {
			if !valid_name(&sheet) || sheet == "styles" {
				return Err(mlua::Error::runtime(stencil_i18n::tr!(
					"cli.plugins_window.tern_css_bad_name_letters_digits_and",
					sheet = stencil_i18n::Arg::display(&sheet),
				)));
			}
			h.borrow_mut().sheets.push((sheet, source));
			Ok(())
		})?,
	)?;

	let h = Rc::clone(handlers);
	tern.set(
		"on",
		lua.create_function(move |_, (event, func): (String, Function)| {
			if !EVENTS.contains(&event.as_str()) {
				return Err(mlua::Error::runtime(stencil_i18n::tr!(
					"cli.plugins_window.tern_on_unknown_window_event",
					event = stencil_i18n::Arg::display(&event),
				)));
			}
			let mut h = h.borrow_mut();
			// File editors start reporting the pointer ([`settle`]).
			h.changed |= event == "editor_hover";
			h.events.push((event, func));
			Ok(())
		})?,
	)?;
	Ok(())
}

/// The function `api` (its name in errors), which adds a button to the
/// handlers' `list` or replaces the one of its id.
fn button_fn(
	lua: &Lua,
	handlers: &Rc<RefCell<Handlers>>,
	api: impl Into<String>,
	list: impl Fn(&mut Handlers) -> &mut Vec<ButtonDef> + 'static,
) -> mlua::Result<Function> {
	let (h, api) = (Rc::clone(handlers), api.into());
	lua.create_function(move |_, def: Table| {
		let button = button_def(&api, &def)?;
		let mut h = h.borrow_mut();
		let buttons = list(&mut h);
		match buttons.iter_mut().find(|b| b.id == button.id) {
			Some(old) => *old = button,
			None => buttons.push(button),
		}
		h.changed = true;
		Ok(())
	})
}

/// Reads the fields shared by buttons and menu items before changing any
/// registration.
fn button_def(api: &str, def: &Table) -> mlua::Result<ButtonDef> {
	Ok(ButtonDef {
		id:    entry_id(api, def)?,
		title: def.get("title")?,
		icon:  entry_icon(def)?.name().to_owned(),
		run:   def.get("run")?,
	})
}

/// The `id` of `def`, passed to `api`.
fn entry_id(api: &str, def: &Table) -> mlua::Result<String> {
	let id: String = def.get("id")?;
	if !valid_name(&id) {
		return Err(mlua::Error::runtime(stencil_i18n::tr!(
			"cli.plugins_window.button_bad_id_letters_digits",
			api = api,
			id = stencil_i18n::Arg::display(&id),
		)));
	}
	Ok(id)
}

/// The `icon` of `def`: `puzzle` when absent or unknown.
fn entry_icon(def: &Table) -> mlua::Result<tern_icons::Icon> {
	Ok(def
		.get::<Option<String>>("icon")?
		.and_then(|i| tern_surface::icons::named(&i))
		.unwrap_or(tern_icons::Icon::Puzzle))
}

/// Whether `name` is a command id or sheet name: ASCII letters, digits,
/// `_` and `-`, not empty.
fn valid_name(name: &str) -> bool {
	!name.is_empty()
		&& name
			.bytes()
			.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `cache[key]`, computed by `compute` the first time.
fn cached<K: Hash + Eq + Clone, V: Clone>(
	cache: &RefCell<HashMap<K, V>>,
	key: &K,
	compute: impl FnOnce() -> V,
) -> V {
	if let Some(value) = cache.borrow().get(key) {
		return value.clone();
	}
	let value = compute();
	let mut cache = cache.borrow_mut();
	if cache.len() >= CACHE_MAX {
		cache.clear();
	}
	cache.insert(key.clone(), value.clone());
	value
}

/// The toast for `failure` in `plugin` (none for a hook already disabled:
/// its trip was toasted).
fn toast(plugin: &WindowPlugin, failure: &Failure) -> Option<Toast> {
	if failure.disabled {
		tracing::debug!(plugin = plugin.vm.id(), hook = failure.hook, "paused plugin hook skipped");
		return None;
	}
	tracing::warn!(plugin = plugin.vm.id(), hook = failure.hook, error = %failure.message, "plugin handler failed");
	let (text, sub) = failure.toast(plugin.vm.name());
	Some(Toast { level: ToastLevel::Error, text, sub, pane: None })
}

/// A formatter's string result (nil: none).
fn title(_: &Lua, value: Value) -> mlua::Result<Option<String>> {
	match value {
		Value::Nil => Ok(None),
		Value::String(s) => Ok(Some(s.to_str()?.to_owned()).filter(|t| !t.is_empty())),
		_ => Err(mlua::Error::runtime(
			stencil_i18n::tr!("cli.plugins_window.a_title_formatter_returns_a_string_or").into_owned(),
		)),
	}
}

/// A status formatter's segments (nil: none), as plugin `plugin`'s.
fn segments(plugin: &str, value: Value) -> mlua::Result<Vec<Segment>> {
	let Value::Table(list) = value else {
		return match value {
			Value::Nil => Ok(Vec::new()),
			_ => Err(mlua::Error::runtime(
				stencil_i18n::tr!("cli.plugins_window.a_status_formatter_returns_a_list_of")
					.into_owned(),
			)),
		};
	};
	list
		.sequence_values::<Table>()
		.map(|segment| {
			let segment = segment?;
			Ok(Segment {
				plugin:  plugin.to_owned(),
				text:    segment.get("text")?,
				icon:    segment.get("icon")?,
				tone:    segment.get("tone")?,
				command: segment.get("command")?,
			})
		})
		.collect()
}

/// Whether a Lua value counts as true.
const fn truthy(value: &Value) -> bool {
	!matches!(value, Value::Nil | Value::Boolean(false))
}

/// A route's decision (nil: none).
fn decision(value: Value) -> mlua::Result<Option<Decision>> {
	let table = match value {
		Value::Nil => return Ok(None),
		Value::Table(table) => table,
		_ => {
			return Err(mlua::Error::runtime(
				stencil_i18n::tr!("cli.plugins_window.a_route_returns_a_decision_table_or")
					.into_owned(),
			));
		},
	};
	if let Some(kind) = table.get::<Option<String>>("block")? {
		let args: Option<Vec<String>> = table.get("args")?;
		return Ok(Some(Decision::Block { kind, args: args.unwrap_or_default() }));
	}
	if let Some(url) = table.get::<Option<String>>("url")? {
		return Ok(Some(Decision::Url(url)));
	}
	if let Some(path) = table.get::<Option<String>>("path")? {
		let how: Option<String> = table.get("how")?;
		if let Some(how) = how.as_deref()
			&& super::how(how, None).is_none()
		{
			return Err(mlua::Error::runtime(stencil_i18n::tr!(
				"cli.plugins_window.a_route_decision_has_an_unknown_how",
				how = stencil_i18n::Arg::display(&how),
			)));
		}
		return Ok(Some(Decision::Path { path, how }));
	}
	if table.get::<Option<bool>>("handled")? == Some(true) {
		return Ok(Some(Decision::Handled));
	}
	Err(mlua::Error::runtime(
		stencil_i18n::tr!("cli.plugins_window.a_route_decision_sets_block_url_path").into_owned(),
	))
}

/// Tab `tab` as `tern.chrome.tab_title` and `cx.session:tabs()` see it.
pub(super) fn tab_table(lua: &Lua, tab: &TabInput) -> mlua::Result<Table> {
	let t = lua.create_table()?;
	t.set("id", lua_id(tab.id))?;
	t.set("session", lua_id(tab.session))?;
	t.set("color", tab.color)?;
	t.set("position", tab.position)?;
	t.set("pane", lua_id(tab.pane))?;
	t.set("name", tab.name.as_deref())?;
	t.set("cwd", tab.cwd.as_str())?;
	t.set("program", tab.program.as_str())?;
	t.set("title", tab.title.as_str())?;
	t.set("panes", tab.panes)?;
	t.set("busy", tab.busy)?;
	Ok(t)
}

/// A session as `cx.session:sessions()` and `tern.chrome.session_item` see it.
pub(super) fn session_table(lua: &Lua, session: &SessionInput) -> mlua::Result<Table> {
	let t = lua.create_table()?;
	t.set("id", lua_id(session.id))?;
	t.set("name", session.name.as_str())?;
	t.set("color", session.color)?;
	t.set("current", session.current)?;
	t.set("locked", session.locked)?;
	t.set("tabs", lua.create_sequence_from(session.tabs.iter().copied().map(lua_id))?)?;
	Ok(t)
}

/// The window as `tern.chrome.window_title` sees it.
fn win_table(lua: &Lua, win: &WinInput) -> mlua::Result<Table> {
	let t = lua.create_table()?;
	t.set("space", win.space.as_str())?;
	t.set("tab", win.tab.as_deref())?;
	t.set("pane", win.pane.map(lua_id))?;
	t.set("cwd", win.cwd.as_deref())?;
	t.set("tabs", win.tabs)?;
	Ok(t)
}

/// Pane `pane` as the window's session inspection sees it.
pub(super) fn pane_table(lua: &Lua, pane: &PaneInput) -> mlua::Result<Table> {
	pane_value(lua, pane, &pane.info())
}

/// Converts a pane projection while keeping Lua ids exact.
fn pane_value(lua: &Lua, pane: &PaneInput, value: &serde_json::Value) -> mlua::Result<Table> {
	let Value::Table(t) = tern_plugins::api::json::from_json(lua, value)? else {
		return Err(mlua::Error::runtime(
			stencil_i18n::tr!("cli.plugins_window.pane_information_is_not_a_table").into_owned(),
		));
	};
	t.set("pane", lua_id(pane.pane))?;
	t.set("tab", pane.tab.map(lua_id))?;
	Ok(t)
}

/// `event`'s payload.
fn event_table(lua: &Lua, event: &Event) -> mlua::Result<Table> {
	let t = lua.create_table()?;
	match event {
		Event::Focus { pane, tab } => {
			t.set("pane", lua_id(*pane))?;
			t.set("tab", lua_id(*tab))?;
		},
		Event::PaneCreated { pane } | Event::PaneClosed { pane } | Event::ReviewChanged { pane } => {
			t.set("pane", lua_id(*pane))?;
		},
		Event::PaneExited { pane, status } => {
			t.set("pane", lua_id(*pane))?;
			t.set("status", *status)?;
		},
		Event::PaneAlertChanged { pane, alert } => {
			t.set("pane", lua_id(*pane))?;
			t.set("alert", *alert)?;
		},
		Event::TabCreated { tab } | Event::TabClosed { tab } => t.set("tab", lua_id(*tab))?,
		Event::CommandStarted { pane, line, .. } => {
			t.set("pane", lua_id(*pane))?;
			t.set("line", line.as_str())?;
		},
		Event::CommandFinished { pane, line, status, took_ms } => {
			t.set("pane", lua_id(*pane))?;
			t.set("line", line.as_str())?;
			t.set("status", *status)?;
			t.set("took_ms", *took_ms)?;
		},
		Event::Cwd { pane, path } => {
			t.set("pane", lua_id(*pane))?;
			t.set("path", path.as_str())?;
		},
		Event::Title { pane, title } => {
			t.set("pane", lua_id(*pane))?;
			t.set("title", title.as_str())?;
		},
		Event::AgentFinished { pane, end } => {
			t.set("pane", lua_id(*pane))?;
			t.set("result", end.name())?;
		},
		Event::AgentState { pane, old, new } => {
			t.set("pane", lua_id(*pane))?;
			t.set("old", *old)?;
			t.set("new", *new)?;
		},
		Event::StatusChanged { pane, state } => {
			t.set("pane", lua_id(*pane))?;
			t.set("state", state.agent_state())?;
			t.set("outcome", state.outcome())?;
		},
		Event::GitChanged { repo } => t.set("repo", repo.as_str())?,
		Event::SettingsChanged => {},
		Event::FloatMoved { pane, tab, over, corner, stashed, docked } => {
			t.set("pane", lua_id(*pane))?;
			t.set("tab", lua_id(*tab))?;
			t.set("over", lua_id(*over))?;
			t.set("corner", corner.map(super::ops::layout::corner_name))?;
			t.set("stashed", stashed.map(super::ops::layout::side_name))?;
			t.set("docked", docked.map(super::ops::layout::dir_name))?;
		},
		Event::SplitResized { tab, split, ratio } => {
			t.set("tab", lua_id(*tab))?;
			t.set("split", lua_id(*split))?;
			t.set("ratio", f64::from(*ratio))?;
		},
		Event::ZoomChanged { tab, zoomed } => {
			t.set("tab", lua_id(*tab))?;
			t.set("zoomed", *zoomed)?;
		},
		Event::SessionEnded { session, name, shown } => {
			t.set("session", lua_id(*session))?;
			t.set("name", name.as_str())?;
			t.set("shown", *shown)?;
		},
	}
	Ok(t)
}

/// A `budget` event's payload: a hook paused (with its budget and the
/// pause, in ms) or resumed.
fn budget_table(lua: &Lua, notice: &vm::Notice) -> mlua::Result<Table> {
	let t = lua.create_table()?;
	let ms = |d: u128| u64::try_from(d).unwrap_or(u64::MAX);
	match notice {
		vm::Notice::Paused { hook, ms: budget, paused_for } => {
			t.set("hook", hook.as_str())?;
			t.set("state", "paused")?;
			t.set("ms", ms(*budget))?;
			t.set("paused_ms", ms(paused_for.as_millis()))?;
		},
		vm::Notice::Resumed { hook } => {
			t.set("hook", hook.as_str())?;
			t.set("state", "resumed")?;
		},
	}
	Ok(t)
}

/// Hands plugin `p`'s `tern.on("budget")` handlers its hooks that paused
/// or resumed since the last look (the VM logged each).
fn budget_events(p: &WindowPlugin, app: &mut Tern) {
	let notices = p.vm.notices();
	if notices.is_empty() {
		return;
	}
	let funcs: Vec<Function> = p
		.handlers
		.borrow()
		.events
		.iter()
		.filter(|(e, _)| e == "budget")
		.map(|(_, f)| f.clone())
		.collect();
	for notice in &notices {
		for func in &funcs {
			let args = |lua: &Lua| -> mlua::Result<MultiValue> {
				Ok(MultiValue::from_vec(vec![Value::Table(budget_table(lua, notice)?)]))
			};
			invoke(p, app, "budget", CALL, func, args, |_| Ok(()));
		}
	}
}

/// Plugin `p`'s `tern.on(name)` handlers.
fn handlers(p: &WindowPlugin, name: &str) -> Vec<Function> {
	p.handlers
		.borrow()
		.events
		.iter()
		.filter(|(e, _)| e == name)
		.map(|(_, f)| f.clone())
		.collect()
}

/// Runs plugin `p`'s `unload` handlers: a reload replaces it, or it was
/// turned off.
fn unload(p: &WindowPlugin, app: &mut Tern) {
	for func in &handlers(p, "unload") {
		invoke(p, app, "unload", CALL, func, |_| Ok(MultiValue::new()), |_| Ok(()));
	}
	// Its capability subscriptions, exports it awaits and held tool waits go
	// with it, so none keeps its VM alive.
	super::pending::cancel(app, p.vm.lua());
	super::notes::forget(app, p.vm.id());
}

/// Hands plugin `p`'s `process_exit` handlers the ends of children an
/// earlier VM of it started.
fn process_exits(p: &WindowPlugin, app: &mut Tern) {
	let exits = p.vm.exits();
	if exits.is_empty() {
		return;
	}
	let funcs = handlers(p, "process_exit");
	for exit in &exits {
		for func in &funcs {
			let args = |lua: &Lua| -> mlua::Result<MultiValue> {
				Ok(MultiValue::from_vec(vec![Value::Table(exit.table(lua)?)]))
			};
			invoke(p, app, "process_exit", CALL, func, args, |_| Ok(()));
		}
	}
}

/// Whether a plugin has a `tern.on(name)` handler.
fn listens(w: &Window, name: &str) -> bool {
	w.registry
		.plugins
		.iter()
		.any(|p| p.handlers.borrow().events.iter().any(|(e, _)| e == name))
}

/// How often agents' states are compared at most ([`agent_states`]).
const AGENT_LOOK: Duration = Duration::from_millis(250);

/// Adds an `agent_state` event to `events` for every agent whose state
/// (`cx.agents:list()`'s) changed since the last look, while a plugin
/// listens; looks at most every [`AGENT_LOOK`].
fn agent_states(app: &mut Tern, events: &mut Vec<Event>) {
	let w = &mut app.plugins;
	if !listens(w, "agent_state") {
		w.agents.states = None;
		w.agents.due = None;
		return;
	}
	let now = Instant::now();
	if w.agents.at.is_some_and(|at| now < at + AGENT_LOOK) {
		w.agents.due = w.agents.at.map(|at| at + AGENT_LOOK);
		return;
	}
	w.agents.at = Some(now);
	w.agents.due = None;
	let states: HashMap<u64, &'static str> =
		super::ops::agents::agents(&app.session, super::ops::agents::AgentScope {
			all_sessions: true,
		})
		.map(|pane| (pane.id, cx::agents::state(pane)))
		.collect();
	// The first look only learns the states.
	if let Some(before) = &app.plugins.agents.states {
		let mut changed: Vec<Event> = states
			.iter()
			.filter(|&(pane, new)| before.get(pane) != Some(new))
			.map(|(&pane, &new)| Event::AgentState { pane, old: before.get(&pane).copied(), new })
			.collect();
		changed.sort_by_key(|e| match e {
			Event::AgentState { pane, .. } => *pane,
			_ => 0,
		});
		events.extend(changed);
	}
	app.plugins.agents.states = Some(states);
}

/// Starts or stops comparing what reviews show, as plugins listen to
/// `review_changed`; what they show at the start is no change. Runs as
/// every call into the plugins ends ([`settle`]), so a new listener misses
/// nothing after it.
fn learn_reviews(app: &mut Tern) {
	if !listens(&app.plugins, "review_changed") {
		app.plugins.reviews = None;
	} else if app.plugins.reviews.is_none() {
		app.plugins.reviews = Some(review::watch(app, &BTreeMap::new()));
	}
}

/// Queues a `review_changed` event for every review that shows something
/// else than at the last render, while a plugin listens (`view::git`, once
/// the reviews are synced).
pub fn reviews_rendered(app: &mut Tern) {
	let Some(before) = app.plugins.reviews.take() else {
		return;
	};
	let now = review::watch(app, &before);
	let mut news = false;
	for (&pane, now) in &now {
		if before
			.get(&pane)
			.is_some_and(|before| before.shown == now.shown)
		{
			continue;
		}
		news = true;
		let event = Event::ReviewChanged { pane };
		let events = &mut app.session.plugin.events;
		if !events.contains(&event) {
			events.push(event);
		}
	}
	app.plugins.reviews = Some(now);
	// A mark alone renders without waking the plugins.
	if news {
		app.service_wake(Capability::Plugins).wake();
	}
}

/// Takes what the loaded repositories of this machine hold now; the roots
/// of those that held something else before. One new since is only learned.
fn see_repos(app: &mut Tern) -> Vec<String> {
	let repos = &app.session.repos;
	let mut seen = app.plugins.repos.take().unwrap_or_default();
	seen.retain(|root, _| repos.get(root).is_some_and(|r| r.ready));
	let mut changed = Vec::new();
	for root in repos.roots().filter(|r| r.host == hosts::LOCAL) {
		let Some(repo) = repos.get(root).filter(|r| r.ready) else {
			continue;
		};
		match seen.get_mut(root) {
			Some(before) => {
				if before.update(repo) {
					changed.push(repo.snap.path.to_string_lossy().into_owned());
				}
			},
			None => {
				seen.insert(root.clone(), RepoSeen::of(repo));
			},
		}
	}
	app.plugins.repos = Some(seen);
	changed
}

/// Adds a `git_changed` event to `events` for every repository that changed
/// since the last look, while a plugin listens.
fn git_changes(app: &mut Tern, events: &mut Vec<Event>) {
	if app.plugins.repos.is_some() {
		events.extend(
			see_repos(app)
				.into_iter()
				.map(|repo| Event::GitChanged { repo }),
		);
	}
}

/// Starts or stops comparing repositories, as plugins listen to
/// `git_changed`; what they hold at the start is no change.
fn learn_repos(app: &mut Tern) {
	if !listens(&app.plugins, "git_changed") {
		app.plugins.repos = None;
	} else if app.plugins.repos.is_none() {
		see_repos(app);
	}
}

/// Starts or stops comparing preferences, as plugins listen to
/// `settings_changed`; what they are at the start is no change.
fn learn_settings(app: &mut Tern) {
	if !listens(&app.plugins, "settings_changed") {
		app.plugins.settings = None;
	} else if app.plugins.settings.is_none() {
		app.plugins.settings = Some(Box::new(app.session.settings.clone()));
	}
}

/// Queues a `settings_changed` event when the window's preferences differ
/// from those at the last render, while a plugin listens.
pub fn settings_rendered(app: &mut Tern) {
	let now = &app.session.settings;
	let Some(before) = app.plugins.settings.as_deref_mut().filter(|s| *s != now) else {
		return;
	};
	before.clone_from(now);
	let events = &mut app.session.plugin.events;
	if !events.contains(&Event::SettingsChanged) {
		events.push(Event::SettingsChanged);
	}
	// Saving a preference renders without waking the plugins.
	app.service_wake(Capability::Plugins).wake();
}

/// Runs `f` with the runtime out of `app` (re-entered hook paths find no
/// plugins), then puts it back: installs the sheets and reads the
/// registrations the call made, runs a reload asked meanwhile, and (with
/// `render`) re-renders when the call changed the session or queued
/// toasts. Code run outside [`poll`] has none after it, so schedule one
/// for any events it queued or timers it armed.
fn with<R>(app: &mut Tern, render: bool, f: impl FnOnce(&mut Window, &mut Tern) -> R) -> R {
	let out = with_inner(app, render, f);
	schedule_poll(app);
	out
}

/// [`with`] without scheduling the next poll: [`poll`] checks for more
/// work itself at its end, so its own entry skips the second scan.
fn with_inner<R>(app: &mut Tern, render: bool, f: impl FnOnce(&mut Window, &mut Tern) -> R) -> R {
	let mut window = std::mem::take(&mut app.plugins);
	app.plugins.host.out = true;
	// What they registered stays readable (`actions` lists and resolves
	// them); running one waits for the call to return ([`run_action`]).
	app.plugins.contrib.keys = Rc::clone(&window.contrib.keys);
	app.plugins.contrib.commands = Rc::clone(&window.contrib.commands);
	app.plugins.contrib.buttons = Rc::clone(&window.contrib.buttons);
	let (version, toasts) = (app.session.version, app.session.out.toasts_queued());
	let out = f(&mut window, app);
	let inner = std::mem::replace(&mut app.plugins, window);
	app.plugins.registry.reload_asked |= inner.registry.reload_asked;
	settle(app);
	// The call may have answered a file editor's hover (`ev:reply`).
	crate::view::file::plugin_hover_replies(app);
	for text in inner.host.carly_asks {
		crate::view::carly::ask(app, &text);
	}
	for name in inner.host.actions {
		run_action(app, &name);
	}
	if render && app.plugins.registry.live && std::mem::take(&mut app.plugins.registry.reload_asked)
	{
		reload(app);
	}
	if render && (app.session.version != version || app.session.out.toasts_queued() != toasts) {
		app.plugins.chrome.redraw = false;
		app.render();
	} else if render && std::mem::take(&mut app.plugins.chrome.redraw) {
		crate::view::tabbar::sync(app);
	}
	out
}

/// When to poll next, as a real instant: at once for queued events, else when
/// the plugins' earliest timer or budget notice is due. A callback can queue
/// events after the poll took its batch, or outside a poll altogether.
fn poll_deadline(app: &Tern, real: Instant) -> Option<Instant> {
	if !app.session.plugin.events.is_empty() {
		return Some(real);
	}
	// A manual clock (headless) is virtual, so the wait is as many real
	// milliseconds as it has left.
	app.plugins
		.registry
		.plugins
		.iter()
		.flat_map(|p| {
			let timer = p.vm.next_deadline().map(|at| {
				let clock = p.vm.clock();
				if clock.is_manual() {
					real + at.saturating_duration_since(clock.now())
				} else {
					at
				}
			});
			timer.into_iter().chain(p.vm.notice_deadline())
		})
		.min()
}

/// Schedules a poll for work left by code that ran outside [`poll`].
/// An earlier scheduled poll stays the only one ([`Tern::wake_for_plugins`]).
fn schedule_poll(app: &mut Tern) {
	if let Some(due) = poll_deadline(app, Instant::now()) {
		app.wake_for_plugins(due);
	}
}

/// Installs the sheets plugins added with `tern.css` (one that names files
/// once a worker found them, [`Lookups`]) and, when they registered rows, binds
/// or formatters, reads them (and the keymap follows); a registration or
/// `tern.chrome.refresh` drops the formatters' caches and asks for a chrome
/// redraw.
fn settle(app: &mut Tern) {
	carly::poll(&app.plugins);
	let Registry { plugins, sheets, .. } = &mut app.plugins.registry;
	let (mut changed, mut refresh) = (false, false);
	for p in plugins.iter_mut() {
		let id = p.vm.id();
		let full = |name: &str| format!("plugin:local:{id}:{name}");
		// Before the sheets added since, which replace them.
		for (name, source) in p.lookups.landed() {
			install_sheet(&mut app.ui, sheets, &full(&name), &source);
		}
		let mut h = p.handlers.borrow_mut();
		changed |= h.changed;
		refresh |= std::mem::take(&mut h.refresh);
		for (name, source) in h.sheets.drain(..) {
			let sheet = full(&name);
			match super::css::without_files(&source) {
				Cow::Borrowed(source) => {
					p.lookups.cancel(&name);
					install_sheet(&mut app.ui, sheets, &sheet, source);
				},
				Cow::Owned(bare) => {
					// A new one takes its place in the cascade now; one in place
					// stays until its successor is ready.
					if !sheets.contains(&sheet) {
						install_sheet(&mut app.ui, sheets, &sheet, &bare);
					}
					p.lookups.start(name, source);
				},
			}
		}
	}
	if refresh {
		app.plugins.chrome.forget();
		app.plugins.chrome.redraw = true;
	}
	if changed {
		let hover = app.plugins.contrib.editor_hover;
		let buttons = Rc::clone(&app.plugins.contrib.buttons);
		app.plugins.rebuild();
		app.plugins.chrome.redraw = true;
		crate::view::keys::apply(app);
		// The file editors start or stop reporting the pointer; the panes
		// show the buttons.
		if app.plugins.contrib.editor_hover != hover || app.plugins.contrib.buttons != buttons {
			app.render();
		}
	}
	// The stand-in of a call in progress ([`with`]) has none to give.
	if app.plugins.registry.live && app.session.plugin.icons != app.plugins.contrib.program_icons {
		app.session
			.set_plugin_icons(app.plugins.contrib.program_icons.clone());
	}
	mounts::sync(app);
	learn_reviews(app);
	learn_settings(app);
}

/// Puts sheet `name` (`src`) in place, last in the cascade the first time,
/// and remembers it in `names`.
fn install_sheet(ui: &mut Document, names: &mut Vec<String>, name: &str, src: &str) {
	let errors = ui.replace_sheet(name, src);
	if !errors.is_empty() {
		tracing::warn!(sheet = name, errors = ?errors, "plugin style sheet has errors");
	}
	if !names.iter().any(|n| n == name) {
		names.push(name.to_owned());
	}
}

/// Calls plugin `plugin`'s handler `func` (hook `hook`, under `budget`)
/// with `args` and a fresh `cx` after them; `convert` reads its result.
/// A failure becomes a toast and `None`.
fn invoke<R>(
	plugin: &WindowPlugin,
	app: &mut Tern,
	hook: &str,
	budget: Duration,
	func: &Function,
	args: impl FnOnce(&Lua) -> mlua::Result<MultiValue>,
	convert: impl FnOnce(Value) -> mlua::Result<R>,
) -> Option<R> {
	let result = plugin.vm.call(hook, budget, |lua| {
		let mut args = args(lua)?;
		cx::scoped(lua, app, &super::ops::Caller::Plugin(plugin.vm.id().to_owned()), |cx| {
			args.push_back(Value::UserData(cx));
			convert(func.call::<Value>(args)?)
		})
	});
	match result {
		Ok(out) => Some(out),
		Err(failure) => {
			if let Some(toast) = toast(plugin, &failure) {
				app.session.out.toast(toast);
			}
			None
		},
	}
}

/// Loads this machine's plugins into the window (`Tern::new`, after the
/// sheets, before the keymap is first applied): their styles, window
/// entries and the watch on their directory. Failures become toasts.
///
/// Reads them here: the window has no frame to hold up yet, and its first
/// one needs their keys and routes. `installed`: what the directory holds,
/// when the launch read it already ([`crate::syntaxes::install`]).
pub fn load(app: &mut Tern, installed: Option<Installed>) {
	let wake = app.plugins.host.wake.clone();
	let version = app.plugins.registry.version;
	// Headless runs stay deterministic: their windows start without
	// plugins, and load them only when asked (world command `plugins
	// fixtures`).
	let read_before = installed.is_some();
	let mut found = if app.session.ephemeral() {
		None
	} else {
		// The window's settings were read for it: they are the saved ones.
		let switches = Some(super::switches(&app.session.settings));
		job(app, Asked::All).map(|job| Job { switches, installed, ..job }.read())
	};
	app.plugins = start(app, found.as_mut(), wake, version, &[], HashMap::new());
	if read_before && let Some(Found { installed, paths, .. }) = found {
		let host = &app.plugins.host;
		let wake = stencil_thread::Wake::Later(host.wake.clone());
		reads::recheck(installed, paths.plugins, Arc::clone(&host.stale), wake);
	}
	settle(app);
}

/// Drops and recreates every plugin's VM, sheets and keymap layer, once a
/// worker has read the packages ([`reads`]).
///
/// The watcher, Reload plugins and Preferences ask for it; every plugin's
/// `unload` handlers run first, and `window_start` runs only for plugins
/// whose handlers never ran in this window. Asked during a plugin call, it
/// is read once the call returns.
pub fn reload(app: &mut Tern) {
	ask(app, Asked::All);
}

/// Reloads plugin `id` alone.
///
/// Drops and recreates plugin `id`'s VM, sheets and registrations only
/// (`tern plugin reload <id>`), once a worker has read its package; the
/// other plugins keep running as they are. Its `window_start` handlers
/// don't run again, as with [`reload`]; asked during a plugin call, every
/// plugin reloads once the call returns.
pub fn reload_one(app: &mut Tern, id: &str) {
	ask(app, Asked::Only(vec![id.to_owned()]));
}

/// Starts reading the plugins `asked`, or has it follow the reading under
/// way; [`land`] then replaces them.
fn ask(app: &mut Tern, asked: Asked) {
	if !app.plugins.registry.live {
		app.plugins.registry.reload_asked = true;
		return;
	}
	if let Some(reading) = &mut app.plugins.host.reading {
		reading.then(asked);
		return;
	}
	let wanted = !app.session.ephemeral() || super::overridden();
	let Some(job) = wanted.then(|| job(app, asked.clone())).flatten() else {
		land(app, asked, None);
		return;
	};
	let wake = stencil_thread::Wake::Later(app.plugins.host.wake.clone());
	match Reading::start(job, wake) {
		Ok(reading) => app.plugins.host.reading = Some(reading),
		Err(error) => {
			tracing::error!(%error, "cannot start reading the plugins; they stay as they are");
		},
	}
}

/// What loading the plugins `asked` reads; `None` without a config
/// directory.
fn job(app: &Tern, asked: Asked) -> Option<Job> {
	let paths = super::paths()?;
	let ephemeral = app.session.ephemeral();
	Some(Job {
		paths,
		switches: ephemeral.then(|| super::switches(&app.session.settings)),
		watch: (!ephemeral && asked == Asked::All)
			.then(|| stencil_thread::Wake::Later(app.plugins.host.wake.clone())),
		asked,
		installed: None,
	})
}

/// Puts a finished reading's plugins in place, and starts the next one asked
/// for meanwhile.
fn land_read(app: &mut Tern) {
	if !app.plugins.registry.live {
		return;
	}
	let Some(landed) = Reading::landed(&mut app.plugins.host.reading) else {
		return;
	};
	if landed.found.is_some() {
		land(app, landed.asked, landed.found);
	} else {
		tracing::error!("reading the plugins failed; they stay as they are");
	}
	if let Some(next) = landed.next {
		ask(app, next);
	}
}

/// Replaces the plugins `asked` with those `found` (`None`: no plugins).
fn land(app: &mut Tern, asked: Asked, found: Option<Found>) {
	let all = asked == Asked::All;
	match asked {
		Asked::All => land_all(app, found),
		Asked::Only(ids) => land_only(app, &ids, found),
	}
	crate::view::keys::apply(app);
	if all && app.plugins.registry.settled {
		window_start(app);
	}
	schedule_poll(app);
	app.render();
}

/// Replaces every plugin with those `found`.
fn land_all(app: &mut Tern, mut found: Option<Found>) {
	let mut old = std::mem::take(&mut app.plugins);
	for p in &old.registry.plugins {
		unload(p, app);
	}
	old.mounts.retire_all(app);
	carly::reload(&old);
	for name in &old.registry.sheets {
		app.ui.remove_sheet(name);
	}
	let wake = old.host.wake.clone();
	let (settled, started, version) =
		(old.registry.settled, std::mem::take(&mut old.registry.started), old.registry.version);
	let failed = std::mem::take(&mut old.registry.failed);
	let children = std::mem::take(&mut old.host.children);
	if let Some(watcher) = old.host.watcher.take() {
		// Its drop waits for its threads, which may be waiting for the disk. A
		// refused thread drops it here.
		let _ = stencil_thread::blocking::run(stencil_thread::Qos::Background, move || drop(watcher));
	}
	drop(old);
	app.plugins = start(app, found.as_mut(), wake, version, &failed, children);
	app.plugins.registry.settled = settled;
	app.plugins.registry.started = started;
	app.plugins
		.after_reload(None, app.session.plugin.events.len());
	settle(app);
}

/// A runtime of the plugins `found` (`None`: none of them): every allowed
/// package's styles, every window entry run, the plugins' processes joining
/// their `children`. Load failures are toasted unless they are exactly
/// `prior`'s.
fn start(
	app: &mut Tern,
	found: Option<&mut Found>,
	wake: stencil_thread::Later,
	version: u64,
	prior: &[(String, String)],
	children: HashMap<String, Children>,
) -> Window {
	let _span = tracing::debug_span!("plugins_window_load").entered();
	let mut window = Window {
		registry: Registry { live: true, version, ..Registry::default() },
		host: Host { wake, children, ..Host::default() },
		..Window::default()
	};
	let Some(found) = found else {
		window.rebuild();
		return window;
	};
	for problem in &found.installed.problems {
		tracing::warn!(dir = problem.dir, error = problem.error, "not a usable plugin");
	}
	let mut toasts = Vec::new();
	for package in &found.installed.packages {
		let half = found.halves.remove(package.id());
		start_package(app, &mut window, package, half, &found.paths, &mut toasts);
	}
	crate::syntaxes::plugins(crate::syntaxes::enabled(&found.installed, &found.switches));
	if window.registry.failed != prior {
		app.session.out.toast_all(toasts);
	}
	tracing::debug!(count = window.registry.plugins.len(), "plugin window halves loaded");
	window
		.registry
		.problems
		.clone_from(&found.installed.problems);
	window.host.watcher = found.watcher.take();
	window.rebuild();
	window
}

/// Loads `package` into `window` from what was read of it: its styles and
/// its window entry, run in a fresh VM. Without a `half` the settings turn it
/// off. A failure to load is logged, kept in `window.registry.failed` and
/// queued in `toasts`.
fn start_package(
	app: &mut Tern,
	window: &mut Window,
	package: &Package,
	half: Option<Half>,
	paths: &Paths,
	toasts: &mut Vec<Toast>,
) {
	let id = package.id();
	let Some(half) = half else {
		window
			.registry
			.entries
			.push(package.entry(Status::Disabled));
		return;
	};
	if !half.styles.is_empty() {
		install_sheet(
			&mut app.ui,
			&mut window.registry.sheets,
			&format!("plugin:local:{id}:styles"),
			&half.styles,
		);
	}
	if let Some(sheet) = &half.widget_styles {
		install_sheet(
			&mut app.ui,
			&mut window.registry.sheets,
			&format!("plugin:local:{id}:widget:styles"),
			sheet,
		);
	}
	let mut catalog = package.entry(Status::Ready);
	if let Some(sources) = half.sources {
		let wake = stencil_thread::Wake::Later(window.host.wake.clone());
		let children = window.host.children.entry(id.to_owned()).or_default();
		let key = app.session.window_key();
		let clock = app.session.plugin_time();
		let started = sources.and_then(|sources| {
			WindowPlugin::start(package, sources, paths, key, wake, clock, children)
		});
		match started {
			Ok(plugin) => window.registry.plugins.push(plugin),
			Err(error) => {
				tracing::warn!(plugin = id, %error, "plugin window entry failed to load");
				let sub = error.lines().next().unwrap_or_default().to_owned();
				toasts.push(Toast {
					level: ToastLevel::Error,
					text: stencil_i18n::tr!(
						"cli.plugins_window.plugin_failed_to_load",
						value_1 = stencil_i18n::Arg::display(&(catalog.localized_name())),
					),
					sub,
					pane: None,
				});
				window.registry.failed.push((id.to_owned(), error.clone()));
				catalog.status = Status::Failed(error);
			},
		}
	}
	window.registry.entries.push(catalog);
}

/// Replaces the plugins `ids` with those `found`, leaving the others as they
/// are.
fn land_only(app: &mut Tern, ids: &[String], mut found: Option<Found>) {
	let _span = tracing::debug_span!("plugins_window_reload_only", plugins = ?ids).entered();
	let mut window = std::mem::take(&mut app.plugins);
	for id in ids {
		replace(app, &mut window, id, found.as_mut());
	}
	if let Some(found) = &found {
		crate::syntaxes::plugins(crate::syntaxes::enabled(&found.installed, &found.switches));
	}
	window.registry.entries.sort_by(|a, b| a.id.cmp(&b.id));
	window
		.registry
		.plugins
		.sort_by(|a, b| a.vm.id().cmp(b.vm.id()));
	for id in ids {
		window.after_reload(Some(id), app.session.plugin.events.len());
	}
	window.rebuild();
	app.plugins = window;
	settle(app);
}

/// Takes plugin `id` out of `window` and starts it again as `found`.
fn replace(app: &mut Tern, window: &mut Window, id: &str, found: Option<&mut Found>) {
	window.mounts.retire_plugin(app, id);
	if let Some(at) = window.registry.plugins.iter().position(|p| p.vm.id() == id) {
		let old = window.registry.plugins.remove(at);
		unload(&old, app);
		// Its unanswered Carly exports fail before its VM goes.
		carly::reload(&Window {
			registry: Registry { plugins: vec![old], ..Registry::default() },
			..Window::default()
		});
	}
	let prefix = format!("plugin:local:{id}:");
	for name in window
		.registry
		.sheets
		.iter()
		.filter(|s| s.starts_with(&prefix))
	{
		app.ui.remove_sheet(name);
	}
	window.registry.sheets.retain(|s| !s.starts_with(&prefix));
	window.registry.entries.retain(|e| e.id != id);
	let failed_before = window
		.registry
		.failed
		.iter()
		.find(|(f, _)| f == id)
		.cloned();
	window.registry.failed.retain(|(f, _)| f != id);
	let mut toasts = Vec::new();
	if let Some(Found { paths, installed, halves, .. }) = found
		&& let Some(package) = installed.packages.iter().find(|p| p.id() == id)
	{
		start_package(app, window, package, halves.remove(id), paths, &mut toasts);
	}
	// The same failure as before is not toasted again.
	if window.registry.failed.iter().find(|(f, _)| f == id) != failed_before.as_ref() {
		app.session.out.toast_all(toasts);
	}
}

/// Gives the plugins the window's wake (timers, processes and the
/// directory watch wake it from other threads).
pub fn set_wake(app: &mut Tern, wake: stencil_thread::Wake) {
	app.plugins.host.wake.set(wake);
}

/// Queues a user question until the runtime and its context providers are back
/// in the window.
pub fn ask_carly(app: &mut Tern, text: String) {
	app.plugins.host.carly_asks.push(text);
}

/// The focused block a command can be scoped to, a plugin's or a built-in
/// one ([`native_scope`](crate::view::keymap::native_scope)), unless a text
/// field in it owns the keys. A touch client's plugin block has them without
/// keyboard focus ([`unfocused_block`](crate::view::softkeys::unfocused_block)).
pub fn focused_block(app: &Tern) -> Option<&str> {
	let pane = app.session.focused()?;
	let kind = match &pane.plugin {
		Some(block) => block.kind.as_str(),
		None => Some(crate::view::read::kind(pane))
			.filter(|kind| crate::view::keymap::native_scope(kind))?,
	};
	let root = app.stage.pane_root(pane.id)?;
	let keyed = match app.ui.focused() {
		Some(focus) => {
			app.ui.closest(focus, ".tn-pane") == Some(root) && !crate::view::keys::is_field(app, focus)
		},
		None => crate::view::softkeys::unfocused_block(app) == Some(pane.id),
	};
	if !keyed
		|| crate::view::files::has_focus(app)
		|| app
			.stage
			.grid_handle(pane.id)
			.and_then(|h| h.get(&app.ui))
			.is_some_and(|g| g.at_surface_field())
	{
		return None;
	}
	Some(kind)
}

/// Runs a plugin command or function bind. False when missing or out of scope.
///
/// Inside a plugin handler, checks scope before queuing the action and
/// again when the queue drains.
pub fn run_action(app: &mut Tern, name: &str) -> bool {
	if app.plugins.host.out {
		if name.starts_with("plugin.") {
			if let Some(block) = app
				.plugins
				.commands()
				.iter()
				.find(|c| c.action == name)
				.and_then(|c| c.block.as_deref())
				&& focused_block(app) != Some(block)
			{
				return false;
			}
			app.plugins.host.actions.push(name.to_owned());
			return true;
		}
		return false;
	}
	let Some((plugin, what)) = name
		.strip_prefix("plugin.")
		.and_then(|rest| rest.split_once('.'))
	else {
		return false;
	};
	if let Some(block) = app.plugins.scope(name)
		&& focused_block(app) != Some(block)
	{
		return false;
	}
	with(app, true, |w, app| {
		let Some(p) = w.registry.plugins.iter().find(|p| p.vm.id() == plugin) else {
			return false;
		};
		let (hook, func) = {
			let h = p.handlers.borrow();
			match what.strip_prefix("bind.") {
				Some(n) => (
					stencil_i18n::tr!("cli.plugins_window.bind", n = stencil_i18n::Arg::display(&n)),
					n.parse::<usize>()
						.ok()
						.and_then(|n| h.funcs.get(n).cloned()),
				),
				None => (
					stencil_i18n::tr!(
						"cli.plugins_window.command",
						what = stencil_i18n::Arg::display(&what)
					),
					h.commands
						.iter()
						.find(|d| d.id == what)
						.map(|d| d.run.clone()),
				),
			}
		};
		let Some(func) = func else {
			return false;
		};
		invoke(p, app, &hook, CALL, &func, |_| Ok(MultiValue::new()), |_| Ok(()));
		true
	})
}

/// A built-in context menu that `tern.chrome` items join.
#[derive(Clone, Copy)]
enum MenuSpot {
	/// A tab's (`tern.chrome.tab_item`).
	Tab,
	/// A session's (`tern.chrome.session_item`).
	Session,
}

impl MenuSpot {
	/// Every spot.
	const ALL: [Self; 2] = [Self::Tab, Self::Session];

	/// The `tern.chrome` function adding to it.
	const fn name(self) -> &'static str {
		match self {
			Self::Tab => "tab_item",
			Self::Session => "session_item",
		}
	}
}

/// A context menu item's label.
enum ItemTitle {
	Fixed(String),
	/// Asked each time the menu opens, with what it opened over.
	Computed(Function),
}

/// A [`MenuSpot`] registration. An open menu holds only a weak reference:
/// replacing the item or unloading its VM retires the old row.
struct MenuItemDef {
	id:        String,
	title:     ItemTitle,
	icon:      tern_icons::Icon,
	available: Option<Function>,
	run:       Function,
}

impl MenuItemDef {
	/// Reads `def`, passed to `api`.
	fn read(lua: &Lua, api: &str, def: &Table) -> mlua::Result<Self> {
		Ok(Self {
			id:        entry_id(api, def)?,
			title:     match def.get("title")? {
				Value::Function(func) => ItemTitle::Computed(func),
				value => ItemTitle::Fixed(String::from_lua(value, lua)?),
			},
			icon:      entry_icon(def)?,
			available: def.get("available")?,
			run:       def.get("run")?,
		})
	}
}

/// The tabs the menu opened over, in session order. The pressed tab is
/// always one of them, even without a multi-selection.
struct TabMenu {
	host:      String,
	selection: Vec<TabInput>,
	target:    usize,
}

impl TabMenu {
	fn new(s: &Session, id: u64, picked: &[u64]) -> Option<Self> {
		let tab = s.tab_by_id(id)?;
		let host = s.host(hosts::host_of(id))?.name.clone();
		let selection = if picked.contains(&id) {
			s.tabs
				.iter()
				.filter(|t| t.space == tab.space)
				.enumerate()
				.filter(|(_, t)| picked.contains(&t.id))
				.map(|(i, t)| TabInput::at(t, i + 1, |pane| s.pane(pane)))
				.collect()
		} else {
			vec![TabInput::of(s, tab)]
		};
		let target = selection.iter().position(|t| t.id == id)?;
		Some(Self { host, selection, target })
	}

	/// Whether every tab is still where the menu found it.
	fn stands(&self, s: &Session) -> bool {
		self.selection.iter().all(|t| {
			s.tab_by_id(t.id)
				.is_some_and(|tab| tab.space == t.session && tab.focus == t.pane)
				&& s.pane(t.pane).is_some()
		})
	}

	fn table(&self, lua: &Lua) -> mlua::Result<Table> {
		let info = lua.create_table()?;
		info.set("host", self.host.as_str())?;
		let selection = lua.create_table_with_capacity(self.selection.len(), 0)?;
		for (i, tab) in self.selection.iter().enumerate() {
			let row = tab_table(lua, tab)?;
			if i == self.target {
				info.set("tab", &row)?;
			}
			selection.raw_set(i + 1, row)?;
		}
		info.set("selection", selection)?;
		Ok(info)
	}
}

/// What a context menu opened over, as its items' handlers get it.
enum Pressed {
	Tabs(TabMenu),
	Session { host: String, session: SessionInput },
}

impl Pressed {
	/// Session `id`, unless it is gone.
	fn session(s: &Session, id: u64) -> Option<Self> {
		Some(Self::Session {
			host:    s.host(hosts::host_of(id))?.name.clone(),
			session: SessionInput::of(s, s.space_of(id)?),
		})
	}

	const fn spot(&self) -> MenuSpot {
		match self {
			Self::Tabs(_) => MenuSpot::Tab,
			Self::Session { .. } => MenuSpot::Session,
		}
	}

	/// Whether a click may still act on it.
	fn stands(&self, s: &Session) -> bool {
		match self {
			Self::Tabs(tabs) => tabs.stands(s),
			Self::Session { session, .. } => s.space_of(session.id).is_some(),
		}
	}

	fn table(&self, lua: &Lua) -> mlua::Result<Table> {
		match self {
			Self::Tabs(tabs) => tabs.table(lua),
			Self::Session { host, session } => {
				let info = lua.create_table()?;
				info.set("host", host.as_str())?;
				info.set("session", session_table(lua, session)?)?;
				Ok(info)
			},
		}
	}
}

/// A plugin's item in a context menu being opened.
pub struct MenuEntry {
	/// Its label.
	pub title:  String,
	/// Its icon.
	pub icon:   tern_icons::Icon,
	/// What choosing it does.
	pub action: MenuAction,
}

/// What choosing a plugin's context menu item does.
#[derive(Clone)]
pub struct MenuAction {
	def:     Weak<MenuItemDef>,
	pressed: Rc<Pressed>,
}

impl Window {
	/// The plugins' items for the menu of tab `id`, `picked` being the tabs
	/// selected together.
	pub(crate) fn tab_items(&self, s: &Session, id: u64, picked: &[u64]) -> Vec<MenuEntry> {
		self.menu_items(MenuSpot::Tab, || TabMenu::new(s, id, picked).map(Pressed::Tabs))
	}

	/// The plugins' items for the menu of session `id`.
	pub(crate) fn session_items(&self, s: &Session, id: u64) -> Vec<MenuEntry> {
		self.menu_items(MenuSpot::Session, || Pressed::session(s, id))
	}

	/// Asks `available` and a computed title without a `cx`: opening a menu
	/// must not move focus. Don't borrow the handlers across a call back into
	/// Luau.
	fn menu_items(
		&self,
		spot: MenuSpot,
		pressed: impl FnOnce() -> Option<Pressed>,
	) -> Vec<MenuEntry> {
		let mut items = Vec::new();
		let mut plugins = self
			.registry
			.plugins
			.iter()
			.filter(|p| !p.handlers.borrow().menus[spot as usize].is_empty())
			.peekable();
		if plugins.peek().is_none() {
			return items;
		}
		let Some(pressed) = pressed().map(Rc::new) else {
			return items;
		};
		let input = |lua: &Lua| pressed.table(lua);
		for p in plugins {
			let defs = p.handlers.borrow().menus[spot as usize].clone();
			for def in defs {
				if let Some(check) = &def.available {
					let hook = format!("available chrome.{} {}", spot.name(), def.id);
					if self.format(p, &hook, check, input, |_, v| Ok(truthy(&v))) != Some(true) {
						continue;
					}
				}
				let title = match &def.title {
					ItemTitle::Fixed(title) => title.clone(),
					ItemTitle::Computed(func) => {
						let hook = format!("title chrome.{} {}", spot.name(), def.id);
						let title = self.format(p, &hook, func, input, title).flatten();
						let Some(title) = title else {
							continue;
						};
						title
					},
				};
				items.push(MenuEntry {
					title,
					icon: def.icon,
					action: MenuAction { def: Rc::downgrade(&def), pressed: Rc::clone(&pressed) },
				});
			}
		}
		// A menu can open in an otherwise idle window. Deliver failures and
		// budget events without waiting for unrelated session activity.
		if !self.chrome.failures.borrow().is_empty() {
			stencil_thread::Wake::Later(self.host.wake.clone()).wake();
		}
		items
	}
}

impl MenuAction {
	/// Never retarget a stale click to the current tab, or silently run on
	/// only the surviving part of a selection.
	pub(crate) fn run(&self, app: &mut Tern) {
		let Some(def) = self.def.upgrade() else {
			return;
		};
		if !self.pressed.stands(&app.session) {
			return;
		}
		let spot = self.pressed.spot();
		with(app, true, |w, app| {
			let Some(p) = w.registry.plugins.iter().find(|p| {
				p.handlers.borrow().menus[spot as usize]
					.iter()
					.any(|item| Rc::ptr_eq(item, &def))
			}) else {
				return;
			};
			let hook = format!("chrome.{} {}", spot.name(), def.id);
			let args =
				|lua: &Lua| Ok(MultiValue::from_vec(vec![Value::Table(self.pressed.table(lua)?)]));
			invoke(p, app, &hook, CALL, &def.run, args, |_| Ok(()));
		});
	}
}

/// Runs plugin `plugin`'s Files pane button `id` (`tern.files.button`)
/// with the pane as `files` and a fresh `cx`. False when no loaded plugin
/// has it.
pub fn files_button(app: &mut Tern, plugin: &str, id: &str, files: &FilesInput) -> bool {
	let hook =
		stencil_i18n::tr!("cli.plugins_window.files_button", id = stencil_i18n::Arg::display(&id));
	press(app, plugin, id, &hook, |h| &h.files, |lua| files_table(lua, files))
}

/// Runs plugin `plugin`'s button or menu item `id` at `spot` of the git
/// blocks (`tern.git`) with what it is about as `git` and a fresh `cx`.
/// False when no loaded plugin has it.
pub fn git_entry(app: &mut Tern, spot: GitSpot, plugin: &str, id: &str, git: &GitInput) -> bool {
	let hook = format!("git.{} {id}", spot.name());
	press(app, plugin, id, &hook, |h| &h.git[spot as usize], |lua| git_table(lua, git))
}

/// Runs button `id` of plugin `plugin`'s `list` as `hook`, with the table
/// `input` builds and a fresh `cx`. False when no loaded plugin has it.
fn press(
	app: &mut Tern,
	plugin: &str,
	id: &str,
	hook: &str,
	list: impl Fn(&Handlers) -> &Vec<ButtonDef>,
	input: impl Fn(&Lua) -> mlua::Result<Table>,
) -> bool {
	with(app, true, |w, app| {
		let Some(p) = w.registry.plugins.iter().find(|p| p.vm.id() == plugin) else {
			return false;
		};
		let func = list(&p.handlers.borrow())
			.iter()
			.find(|b| b.id == id)
			.map(|b| b.run.clone());
		let Some(func) = func else {
			return false;
		};
		let args = |lua: &Lua| Ok(MultiValue::from_vec(vec![Value::Table(input(lua)?)]));
		invoke(p, app, hook, CALL, &func, args, |_| Ok(()));
		true
	})
}

/// The Files pane as a `tern.files.button` handler sees it.
fn files_table(lua: &Lua, files: &FilesInput) -> mlua::Result<Table> {
	let t = lua.create_table()?;
	t.set("root", files.root.as_deref())?;
	t.set("host", files.host.as_str())?;
	t.set("selection", lua.create_sequence_from(files.selection.iter().map(String::as_str))?)?;
	t.set("tab", files.tab)?;
	Ok(t)
}

/// What a git block's button or menu item is about, as its handler sees it.
fn git_table(lua: &Lua, git: &GitInput) -> mlua::Result<Table> {
	let t = lua.create_table()?;
	t.set("pane", git.pane.map(lua_id))?;
	t.set("root", git.root.as_str())?;
	t.set("host", git.host.as_str())?;
	t.set("path", git.path.as_deref())?;
	if let Some(lines) = &git.lines {
		let side = match lines.side {
			reviews::Side::Old => "old",
			reviews::Side::New => "new",
		};
		t.set("side", side)?;
		t.set("from", lines.start)?;
		t.set("to", lines.end)?;
	}
	Ok(t)
}

/// Runs built-in `command` as a handler's `cx:command` does: past the
/// plugins' overrides of it.
#[cfg(desktop)]
pub fn run_builtin(app: &mut Tern, command: crate::view::commands::Command) {
	with(app, true, |_, app| command.run(app));
}

/// Runs the plugins' overrides of built-in command `id` (top of
/// `Command::run`), in plugin order until one returns true: then the
/// built-in is skipped (true).
pub fn override_command(app: &mut Tern, id: &str) -> bool {
	let overridden = app
		.plugins
		.registry
		.plugins
		.iter()
		.any(|p| p.handlers.borrow().overrides.iter().any(|(c, _)| c == id));
	if !overridden {
		return false;
	}
	with(app, true, |w, app| {
		let hook =
			stencil_i18n::tr!("cli.plugins_window.override", id = stencil_i18n::Arg::display(&id),);
		w.registry.plugins.iter().any(|p| {
			let funcs: Vec<Function> = p
				.handlers
				.borrow()
				.overrides
				.iter()
				.filter(|(c, _)| c == id)
				.map(|(_, f)| f.clone())
				.collect();
			funcs.iter().any(|func| {
				invoke(p, app, &hook, CALL, func, |_| Ok(MultiValue::new()), |v| Ok(truthy(&v)))
					.unwrap_or(false)
			})
		})
	})
}

/// Runs only `owner`'s canvas handlers, stopping at the first truthy result.
pub(super) fn canvas_action(app: &mut Tern, owner: &str, event: &serde_json::Value) -> bool {
	with(app, true, |w, app| {
		let Some(p) = w.registry.plugins.iter().find(|p| p.vm.id() == owner) else {
			return false;
		};
		let funcs: Vec<Function> = p
			.handlers
			.borrow()
			.events
			.iter()
			.filter(|(name, _)| name == "canvas_action")
			.map(|(_, func)| func.clone())
			.collect();
		funcs.iter().any(|func| {
			invoke(
				p,
				app,
				"canvas_action",
				CALL,
				func,
				|lua| Ok(MultiValue::from_vec(vec![Value::Table(super::canvas_table(lua, event)?)])),
				|value| Ok(truthy(&value)),
			)
			.unwrap_or(false)
		})
	})
}

/// Runs every one of `owner`'s `canvas_resized` handlers on `event`: the
/// user let go of a split they dragged in one of its canvases.
pub(super) fn canvas_resized(app: &mut Tern, owner: &str, event: &serde_json::Value) {
	with(app, true, |w, app| {
		let Some(p) = w.registry.plugins.iter().find(|p| p.vm.id() == owner) else {
			return;
		};
		let funcs: Vec<Function> = p
			.handlers
			.borrow()
			.events
			.iter()
			.filter(|(name, _)| name == "canvas_resized")
			.map(|(_, func)| func.clone())
			.collect();
		for func in &funcs {
			invoke(
				p,
				app,
				"canvas_resized",
				CALL,
				func,
				|lua| Ok(MultiValue::from_vec(vec![Value::Table(super::canvas_table(lua, event)?)])),
				|_| Ok(()),
			);
		}
	});
}

/// Runs only `plugin`'s `widget_action` handlers on `action`, a click on a
/// button of one of its widget cards, stopping at the first truthy result.
pub(super) fn widget_action(app: &mut Tern, plugin: &str, action: &widget::WidgetAction) -> bool {
	with(app, true, |w, app| {
		let Some(p) = w.registry.plugins.iter().find(|p| p.vm.id() == plugin) else {
			return false;
		};
		let funcs: Vec<Function> = p
			.handlers
			.borrow()
			.events
			.iter()
			.filter(|(name, _)| name == "widget_action")
			.map(|(_, func)| func.clone())
			.collect();
		funcs.iter().any(|func| {
			invoke(
				p,
				app,
				"widget_action",
				CALL,
				func,
				|lua| {
					let ev = lua.create_table()?;
					ev.set("widget", action.widget.as_str())?;
					ev.set("row", action.row.as_str())?;
					ev.set("act", action.act.as_str())?;
					ev.set("value", action.value)?;
					Ok(MultiValue::from_vec(vec![Value::Table(ev)]))
				},
				|value| Ok(truthy(&value)),
			)
			.unwrap_or(false)
		})
	})
}

/// Runs only `plugin`'s `annotation` handlers on what the reader did to its
/// note `id` on pane `pane` (with a path for Git notes), stopping at the
/// first truthy result.
pub(super) fn annotation(
	app: &mut Tern,
	plugin: &str,
	pane: u64,
	id: &str,
	act: tern_surface::notes::NoteAct,
	path: Option<&str>,
) {
	with(app, true, |w, app| {
		let Some(p) = w.registry.plugins.iter().find(|p| p.vm.id() == plugin) else {
			return;
		};
		for func in &handlers(p, "annotation") {
			let taken = invoke(
				p,
				app,
				"annotation",
				CALL,
				func,
				|lua| {
					let ev = lua.create_table()?;
					ev.set("pane", lua_id(pane))?;
					ev.set("id", id)?;
					ev.set("act", act.name())?;
					if let Some(path) = path {
						ev.set("path", path)?;
					}
					Ok(MultiValue::from_vec(vec![Value::Table(ev)]))
				},
				|value| Ok(truthy(&value)),
			);
			if taken == Some(true) {
				break;
			}
		}
	});
}

/// Runs every one of `plugin`'s `notification_action` handlers: the user
/// clicked its notification `id` (`cx:notify`), and Tern came forward on
/// `pane` when the notification named one still open.
pub fn notification_action(app: &mut Tern, plugin: &str, id: &str, pane: Option<u64>) {
	with(app, true, |w, app| {
		let Some(p) = w.registry.plugins.iter().find(|p| p.vm.id() == plugin) else {
			return;
		};
		let funcs: Vec<Function> = p
			.handlers
			.borrow()
			.events
			.iter()
			.filter(|(name, _)| name == "notification_action")
			.map(|(_, func)| func.clone())
			.collect();
		for func in &funcs {
			invoke(
				p,
				app,
				"notification_action",
				CALL,
				func,
				|lua| {
					let ev = lua.create_table()?;
					ev.set("id", id)?;
					if let Some(pane) = pane {
						ev.set("pane", lua_id(pane))?;
					}
					Ok(MultiValue::from_vec(vec![Value::Table(ev)]))
				},
				|_| Ok(()),
			);
		}
	});
}

/// Hands `hover`, the word a file editor's pointer rests on, to every
/// plugin's `editor_hover` handlers, in plugin then registration order.
/// The first `ev:reply` answers it; the editor shows it once the call
/// returns ([`with`]).
pub fn editor_hover(app: &mut Tern, hover: &EditorHover) {
	with(app, true, |w, app| {
		for p in &w.registry.plugins {
			let funcs: Vec<Function> = p
				.handlers
				.borrow()
				.events
				.iter()
				.filter(|(name, _)| name == "editor_hover")
				.map(|(_, func)| func.clone())
				.collect();
			for func in &funcs {
				invoke(
					p,
					app,
					"editor_hover",
					CALL,
					func,
					|lua| Ok(MultiValue::from_vec(vec![Value::Table(hover_table(lua, hover)?)])),
					|_| Ok(()),
				);
			}
		}
	});
}

/// `hover` as an `editor_hover` handler sees it (`EditorHover` in
/// `tern.d.luau`).
fn hover_table(lua: &Lua, hover: &EditorHover) -> mlua::Result<Table> {
	let position = |(line, character): (u32, u32)| -> mlua::Result<Table> {
		let t = lua.create_table()?;
		t.set("line", line)?;
		t.set("character", character)?;
		Ok(t)
	};
	let t = lua.create_table()?;
	t.set("pane", lua_id(hover.pane))?;
	t.set("host", hover.host.as_str())?;
	t.set("path", hover.path.as_str())?;
	t.set("uri", hover.uri.as_str())?;
	t.set("language", hover.language.as_deref())?;
	t.set("revision", hover.revision)?;
	t.set("byte", hover.byte)?;
	t.set("word", hover.word.as_str())?;
	t.set("position", position(hover.position)?)?;
	let range = lua.create_table()?;
	range.set("start", position(hover.range.0)?)?;
	range.set("end", position(hover.range.1)?)?;
	t.set("range", range)?;
	let (text, revision, seq) = (Rc::clone(&hover.text), hover.revision, hover.seq);
	let sink = hover.sink.clone();
	let current = Rc::clone(&text);
	t.set(
		"reply",
		lua.create_function(move |_, (_, markdown): (Value, String)| {
			Ok(current.borrow().version == revision && sink.answer(seq, markdown))
		})?,
	)?;
	t.set(
		"read",
		lua.create_function(move |_, _: Value| {
			let text = text.borrow();
			Ok((text.version == revision).then(|| text.text.to_string()))
		})?,
	)?;
	Ok(t)
}

/// The first plugin decision on file open `req` (`tern.route.open`);
/// `None`: the built-in open runs.
pub fn route_open(app: &mut Tern, req: &OpenRequest) -> Option<Decision> {
	route(
		app,
		"route.open",
		|h| &h.open,
		|lua| {
			let t = lua.create_table()?;
			t.set("path", req.path.as_str())?;
			t.set("line", req.line)?;
			t.set("col", req.col)?;
			t.set("host", req.host.as_str())?;
			t.set("how", req.how.as_str())?;
			t.set("origin", req.origin.name())?;
			Ok(t)
		},
	)
}

/// The first plugin decision on link click `link` (`tern.route.link`);
/// `None`: the built-in handling runs.
pub fn route_link(app: &mut Tern, link: &LinkRequest) -> Option<Decision> {
	route(
		app,
		"route.link",
		|h| &h.link,
		|lua| {
			let t = lua.create_table()?;
			t.set("url", link.url.as_str())?;
			t.set("pane", link.pane.map(lua_id))?;
			let mods = lua.create_table()?;
			mods.set("cmd", link.mods.cmd)?;
			mods.set("alt", link.mods.alt)?;
			mods.set("shift", link.mods.shift)?;
			mods.set("ctrl", link.mods.ctrl)?;
			t.set("mods", mods)?;
			Ok(t)
		},
	)
}

/// Asks the route handlers `pick` chooses, in plugin order, with the
/// request `req` builds, until one decides.
fn route(
	app: &mut Tern,
	hook: &str,
	pick: impl Fn(&Handlers) -> &Vec<Function>,
	req: impl Fn(&Lua) -> mlua::Result<Table>,
) -> Option<Decision> {
	if app
		.plugins
		.registry
		.plugins
		.iter()
		.all(|p| pick(&p.handlers.borrow()).is_empty())
	{
		return None;
	}
	with(app, true, |w, app| {
		w.registry.plugins.iter().find_map(|p| {
			let funcs = pick(&p.handlers.borrow()).clone();
			funcs.iter().find_map(|func| {
				let args = |lua: &Lua| -> mlua::Result<MultiValue> {
					Ok(MultiValue::from_vec(vec![Value::Table(req(lua)?)]))
				};
				invoke(p, app, hook, CALL, func, args, decision).flatten()
			})
		})
	})
}

/// The plugins' palette rows whose `available` check passes now (4 ms
/// each; a failing check hides its row).
pub fn palette_commands(app: &mut Tern, block: Option<&str>) -> Vec<Command> {
	if app.plugins.contrib.commands.is_empty() {
		return Vec::new();
	}
	if app.plugins.host.out {
		// An available hook can itself ask for the action list.
		return app
			.plugins
			.commands()
			.iter()
			.filter(|c| !c.conditional && c.block.as_deref().is_none_or(|b| Some(b) == block))
			.cloned()
			.collect();
	}
	with(app, false, |w, app| {
		let mut rows = Vec::new();
		for p in &w.registry.plugins {
			let name = w.registry.plugin_name(p);
			let defs: Vec<(Command, Option<Function>)> = p
				.handlers
				.borrow()
				.commands
				.iter()
				.filter(|d| d.block.as_deref().is_none_or(|b| Some(b) == block))
				.map(|d| (d.command(p.vm.id(), name), d.available.clone()))
				.collect();
			for (row, available) in defs {
				let shown = available.is_none_or(|func| {
					let hook = stencil_i18n::tr!(
						"cli.plugins_window.available",
						value_1 = stencil_i18n::Arg::display(&row.action),
					);
					invoke(
						p,
						app,
						&hook,
						FORMATTER,
						&func,
						|_| Ok(MultiValue::new()),
						|v| Ok(truthy(&v)),
					)
					.unwrap_or(false)
				});
				if shown {
					rows.push(row);
				}
			}
		}
		rows
	})
}

/// Notifies every window plugin of the new locale and invalidates its chrome.
pub fn locale_changed(app: &mut Tern, prev: &Locale, next: &Locale) {
	if prev == next {
		return;
	}
	with_locale(next.clone(), || {
		let version = app.plugins.version();
		with(app, false, |w, app| {
			for p in &w.registry.plugins {
				p.vm.set_locale(next.clone());
				for func in &handlers(p, "locale") {
					let args = |lua: &Lua| -> mlua::Result<MultiValue> {
						let event = lua.create_table()?;
						event.set("locale", next.tag())?;
						event.set("prev", prev.tag())?;
						event.set("dir", next.direction().as_attr())?;
						Ok(MultiValue::from_vec(vec![Value::Table(event)]))
					};
					invoke(p, app, "locale", CALL, func, args, |_| Ok(()));
				}
			}
		});
		// `settle` already rebuilt the localized contributions and dropped
		// the caches if a callback changed its registrations.
		if app.plugins.version() == version {
			app.plugins.rebuild();
		}
		app.plugins.chrome.redraw = true;
	});
}

/// Runs the plugins' `window_start` handlers once the session settled
/// (`Doc::tick`), each plugin's once per window.
pub fn window_start(app: &mut Tern) {
	if !app.plugins.registry.live {
		return;
	}
	app.plugins.registry.settled = true;
	let fresh: Vec<String> = app
		.plugins
		.registry
		.plugins
		.iter()
		.map(|p| p.vm.id().to_owned())
		.filter(|id| !app.plugins.registry.started.contains(id))
		.collect();
	if fresh.is_empty() {
		return;
	}
	app.plugins.registry.started.extend(fresh.iter().cloned());
	with(app, true, |w, app| {
		for p in w
			.registry
			.plugins
			.iter()
			.filter(|p| fresh.iter().any(|id| id == p.vm.id()))
		{
			let funcs: Vec<Function> = p
				.handlers
				.borrow()
				.events
				.iter()
				.filter(|(e, _)| e == "window_start")
				.map(|(_, f)| f.clone())
				.collect();
			for func in &funcs {
				invoke(p, app, "window_start", CALL, func, |_| Ok(MultiValue::new()), |_| Ok(()));
			}
		}
	});
}

/// A single child's output can queue a callback per line, and busy panes an
/// event per title or command. Yield between calls, never in one, and leave
/// the rest (due callbacks in the VM, with their producer backpressure;
/// events in [`Window::unheard`]) to the next poll. A manual clock uses only
/// the count limit so headless delivery is deterministic.
const READY_BATCH: usize = 64;
const READY_SLICE: Duration = Duration::from_millis(4);

/// One poll's share of the UI thread for one kind of plugin work: at most
/// [`READY_BATCH`] steps and, on a real clock, [`READY_SLICE`]. The step that
/// crosses either still finishes.
struct Turn {
	/// Steps left.
	left:  usize,
	/// When it ends (`None`: a manual clock, counted steps only).
	until: Option<Instant>,
}

impl Turn {
	fn new(registry: &Registry) -> Self {
		let manual = registry.plugins.iter().any(|p| p.vm.clock().is_manual());
		Self { left: READY_BATCH, until: (!manual).then(|| Instant::now() + READY_SLICE) }
	}

	/// Counts a step done; whether the turn is over.
	fn spent(&mut self) -> bool {
		self.left = self.left.saturating_sub(1);
		self.left == 0 || self.until.is_some_and(|until| Instant::now() >= until)
	}
}

/// Up to eight full turns, lossless until a burst exceeds that. Even while
/// ingesting a single large session batch we hold at most twice this many.
const EVENT_LIMIT: usize = 8 * READY_BATCH;

/// `tern.on` registrations are append-only for the life of a VM. Its handler
/// table identifies it across partial reloads without retaining any Lua
/// handles.
struct Listener {
	table: Weak<RefCell<Handlers>>,
	slot:  usize,
	index: usize,
}

impl Listener {
	fn owner<'a>(&self, registry: &'a Registry) -> Option<&'a WindowPlugin> {
		let owns = |p: &&WindowPlugin| self.table.as_ptr() == Rc::as_ptr(&p.handlers);
		// Only a partial reload can move or remove the original owner.
		registry
			.plugins
			.get(self.slot)
			.filter(owns)
			.or_else(|| registry.plugins.iter().find(owns))
	}
}

/// All occurrences of one event name in a batch share their listeners.
struct Delivery {
	event:     Event,
	listeners: Rc<[Listener]>,
}

impl Window {
	/// A new VM must not hear its predecessor's events, even those still in
	/// the session. Remove orphaned deliveries so they cannot spend a turn;
	/// shared events still go to the original listeners, even if they moved.
	fn after_reload(&mut self, id: Option<&str>, pending: usize) {
		for p in &mut self.registry.plugins {
			if id.is_none_or(|id| id == p.vm.id()) {
				p.skip = pending;
			}
		}
		self.unheard.retain(|delivery| {
			delivery
				.listeners
				.iter()
				.any(|listener| listener.owner(&self.registry).is_some())
		});
	}
}

/// Snapshots before any handler runs: new registrations cannot hear old
/// events, and a pause expiring before a later turn cannot revive them.
fn listeners(registry: &Registry, name: &str, at: Instant, index: usize) -> Option<Rc<[Listener]>> {
	let mut listeners = Vec::new();
	for (slot, p) in registry.plugins.iter().enumerate() {
		if index < p.skip || p.vm.paused_at(name, at) {
			continue;
		}
		for (index, (event, _)) in p.handlers.borrow().events.iter().enumerate() {
			if event == name {
				listeners.push(Listener { table: Rc::downgrade(&p.handlers), slot, index });
			}
		}
	}
	(!listeners.is_empty()).then(|| Rc::from(listeners))
}

/// At capacity, protect lifecycle and focus ahead of shell commands, then
/// fit the latest title, directory and status per pane. Retain in place so even
/// interleaved survivors stay in event order. Returns non-coalescible losses.
fn trim_events(queue: &mut VecDeque<Delivery>) -> usize {
	let update = |event: &Event| match event {
		Event::Title { pane, .. } | Event::Cwd { pane, .. } | Event::StatusChanged { pane, .. } => {
			Some((event.name(), *pane))
		},
		_ => None,
	};
	let command =
		|event: &Event| matches!(event, Event::CommandStarted { .. } | Event::CommandFinished { .. });
	let mut lifecycle = 0_usize;
	let mut commands = 0_usize;
	for delivery in queue.iter() {
		if command(&delivery.event) {
			commands += 1;
		} else if update(&delivery.event).is_none() {
			lifecycle += 1;
		}
	}
	let excess = (lifecycle + commands).saturating_sub(EVENT_LIMIT);
	let slots = EVENT_LIMIT.saturating_sub(lifecycle + commands);
	let mut latest = HashMap::new();
	for (index, delivery) in queue.iter().enumerate().rev() {
		if latest.len() == slots {
			break;
		}
		if let Some(key) = update(&delivery.event) {
			latest.entry(key).or_insert(index);
		}
	}
	let mut index = 0;
	let mut commands = EVENT_LIMIT.saturating_sub(lifecycle);
	let mut lifecycle = EVENT_LIMIT;
	queue.retain(|delivery| {
		let at = index;
		index += 1;
		if let Some(key) = update(&delivery.event) {
			return latest.get(&key) == Some(&at);
		}
		let left = if command(&delivery.event) {
			&mut commands
		} else {
			&mut lifecycle
		};
		if *left == 0 {
			return false;
		}
		*left -= 1;
		true
	});
	excess
}

/// Discard events with no eligible recipient before spending any turn or
/// backlog space. Amortize compaction over a full queue's worth of arrivals.
fn queue_events(w: &mut Window, events: Vec<Event>, at: Instant) {
	let mut by_name = HashMap::new();
	let mut next = 0;
	let mut dropped = 0;
	let mut pressure = false;
	for (index, event) in events.into_iter().enumerate() {
		if index == next {
			// A reload can split a still-pending session batch.
			by_name.clear();
			next = w
				.registry
				.plugins
				.iter()
				.map(|p| p.skip)
				.filter(|&n| n > index)
				.min()
				.unwrap_or(usize::MAX);
		}
		let name = event.name();
		let Some(listeners) = by_name
			.entry(name)
			.or_insert_with(|| listeners(&w.registry, name, at, index))
		else {
			continue;
		};
		w.unheard
			.push_back(Delivery { event, listeners: Rc::clone(listeners) });
		if w.unheard.len() == 2 * EVENT_LIMIT {
			dropped += trim_events(&mut w.unheard);
			pressure = true;
		}
	}
	for p in &mut w.registry.plugins {
		p.skip = 0;
	}
	if pressure || w.unheard.len() > EVENT_LIMIT {
		dropped += trim_events(&mut w.unheard);
	}
	if dropped > 0 {
		tracing::warn!(dropped, limit = EVENT_LIMIT, "window plugin event backlog full; events lost");
	}
}

/// Hands the session events waiting in [`Window::unheard`] to the plugins'
/// `tern.on` handlers, oldest first and each to all its handlers, for one
/// [`Turn`]. `true` when some wait for the next poll.
fn deliver_events(w: &mut Window, app: &mut Tern) -> bool {
	let mut turn = Turn::new(&w.registry);
	while let Some(Delivery { event, listeners }) = w.unheard.pop_front() {
		let name = event.name();
		for listener in listeners.iter() {
			let Some(p) = listener.owner(&w.registry) else {
				continue;
			};
			let func = p.handlers.borrow().events[listener.index].1.clone();
			let args = |lua: &Lua| -> mlua::Result<MultiValue> {
				Ok(MultiValue::from_vec(vec![Value::Table(event_table(lua, &event)?)]))
			};
			invoke(p, app, name, CALL, &func, args, |_| Ok(()));
		}
		if turn.spent() {
			break;
		}
	}
	!w.unheard.is_empty()
}

/// Runs one turn of due callbacks. `true` requests another poll: in particular
/// a wake for fresh results may have arrived while we drained an older batch.
fn run_ready(registry: &mut Registry, app: &mut Tern) -> bool {
	let count = registry.plugins.len();
	let mut turn = Turn::new(registry);
	let mut more = false;
	for offset in 0..count {
		let index = (registry.next_ready + offset) % count;
		let p = &mut registry.plugins[index];
		let mut batch = std::mem::take(&mut p.pending);
		if batch.len() == 0 {
			batch = p.vm.ready().into_iter();
		} else {
			more = true;
		}
		while let Some(ready) = batch.next() {
			if let Some(vm::Ready { hook, func, args, .. }) = p.vm.unpaused(ready) {
				invoke(p, app, hook, CALL, &func, |_| Ok(MultiValue::from_vec(args)), |_| Ok(()));
			}
			if turn.spent() {
				if batch.len() != 0 {
					p.pending = batch;
					more = true;
				}
				registry.next_ready = index + 1;
				return more || offset + 1 < count;
			}
		}
	}
	registry.next_ready = 0;
	more
}

/// Runs what waited for the render (`Tern::poll`); returns when the next
/// timer is due.
///
/// Reloads after a change on disk or a reload asked meanwhile, toasts
/// formatter failures, hands the session's events to `tern.on` handlers
/// and runs due timers and ended processes and requests (each with a fresh
/// `cx`), events and due callbacks a [`Turn`] each: what is left asks for
/// the next poll at once.
pub fn poll(app: &mut Tern) -> Option<Instant> {
	let _span = tracing::trace_span!("plugins_poll").entered();
	let dirty = app
		.plugins
		.host
		.watcher
		.as_ref()
		.is_some_and(Watcher::dirty)
		| app.plugins.host.stale.swap(false, Ordering::AcqRel);
	if app.plugins.registry.live && (std::mem::take(&mut app.plugins.registry.reload_asked) || dirty)
	{
		reload(app);
	}
	land_read(app);
	mounts::deliver(app);
	mounts::refresh(app);
	let failures = app.plugins.chrome.failures.take();
	let mut events = std::mem::take(&mut app.session.plugin.events);
	agent_states(app, &mut events);
	git_changes(app, &mut events);
	let received =
		(!events.is_empty() && !app.plugins.registry.plugins.is_empty()).then(Instant::now);
	crate::view::carly::tasks::events(app, &events);
	crate::view::term_history::events(app, &events);
	if let Some(at) = received {
		queue_events(&mut app.plugins, events, at);
	}
	let more = !app.plugins.registry.plugins.is_empty()
		&& with_inner(app, true, |w, app| {
			let unheard = deliver_events(w, app);
			let more = run_ready(&mut w.registry, app);
			for p in &w.registry.plugins {
				process_exits(p, app);
				budget_events(p, app);
			}
			unheard || more
		});
	learn_repos(app);
	for (pane, event, canvas) in app.session.take_canvas_actions() {
		super::deliver_canvas_action(app, pane, &canvas, &event);
	}
	if !failures.is_empty() {
		app.session.out.toast_all(failures);
		app.render();
	}
	// Timers are due on the VMs' clock (virtual in a headless session); the
	// wake is on real time, as many milliseconds away.
	let real = Instant::now();
	if more {
		return Some(real);
	}
	let deadline = poll_deadline(app, real)
		.into_iter()
		.chain(app.plugins.agents.due)
		.min();
	#[cfg(hosts)]
	let deadline = deadline
		.into_iter()
		.chain(carly::deadline(&app.plugins))
		.min();
	deadline
}

/// Makes plugin `id`, whose window entry `entry` is written into `dir`,
/// `app`'s only window plugin (tests elsewhere in the crate).
#[cfg(test)]
pub fn load_entry(app: &mut Tern, dir: &std::path::Path, id: &str, entry: &str) {
	use tern_plugins::manifest;

	std::fs::write(dir.join("window.luau"), entry).expect("entry");
	let package = Package {
		dir: dir.to_path_buf(),
		manifest: manifest::Manifest {
			schema: 1,
			id: id.to_owned(),
			name: id.to_owned(),
			version: String::from("0.1.0"),
			window: Some(String::from("window.luau")),
			..manifest::Manifest::default()
		},
		..Package::default()
	};
	let paths = Paths { plugins: dir.to_path_buf(), data: dir.join("data") };
	let plugin = WindowPlugin::start(
		&package,
		Sources::read(&package, "window.luau", &paths).expect("the entry reads"),
		&paths,
		"test",
		stencil_thread::Wake::Noop,
		Clock::default(),
		&Children::default(),
	)
	.expect("the entry loads");
	app.plugins = Window {
		registry: Registry { plugins: vec![plugin], live: true, ..Registry::default() },
		..Window::default()
	};
	app.plugins.rebuild();
}

/// The strings in global table `name` of `app`'s only window plugin.
#[cfg(test)]
pub fn plugin_strings(app: &Tern, name: &str) -> Vec<String> {
	app.plugins.registry.plugins[0]
		.vm
		.lua()
		.globals()
		.get(name)
		.expect("a table of strings")
}

/// Whether what reviews show is being compared.
#[cfg(test)]
pub const fn watches_reviews(app: &Tern) -> bool {
	app.plugins.reviews.is_some()
}

#[cfg(test)]
mod tests;
