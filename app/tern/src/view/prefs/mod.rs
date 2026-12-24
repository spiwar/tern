//! Preferences (Settings…, ⌘,): the kit's sheet as a window centered over
//! the stage.
//!
//! The kit's preferences in their sheet form ([`stencil_kit::prefs`],
//! [`Form::Sheet`]), placed by `prefs.css` as a card on the modals' glass
//! over a dim (`.tn-pf-scrim`; a press on it closes). With room
//! ([`roomy`]) the sheet is wide: its pages a labeled column beside the
//! document; in a small window it keeps the icon strip. The card and its
//! content follow the font size (`--tn-zoom`, [`zoom`]), keeping the
//! scroll position when the size changes under it. Under the phone shell
//! ([`super::phone`]) the sheet covers the window as the kit's stack: the
//! pages as a list, each pushed with a back arrow.
//!
//! The panes stay live behind the window, so what a setting changes shows
//! on the real terminals. While the gallery tries a theme on, the dim
//! lifts (`html.tn-pf-try`) and the panes around the window wear its true
//! colors. Holding the eye in the window's header, or a mouse press on a
//! theme's tile, makes the window see-through until let go ([`peek`],
//! `html.tn-pf-peek`): the whole window shows as it is, or in that theme.
//!
//! Pages: General (shell, what new tabs and splits open,
//! where new tabs start and the start folder, copy on select, the Files
//! pane, auto-save,
//! updates), Agents (the default agent and where it opens; desktop: native
//! chats and custom ACP agents; [`agents`]), Appearance (the theme
//! gallery with live preview, appearance, fonts, font size, line height,
//! snapping text to pixels, reduce motion, interface style;
//! [`appearance`]), Terminal (native program surfaces, the native prompt,
//! its style and shape pickers with rendered samples ([`prompt`]) and its
//! segment designer ([`segments`]), the built-in profile), Lenses (a
//! switch per built-in command lens; [`lenses`]),
//! Databases (the SQLite block's preferences;
//! [`databases`]), Notebooks (notebook blocks' kernel, running,
//! editing, outputs and saving; [`notebooks`]), Carly (the assistant's
//! model, memory, voice and heartbeat; `carly`),
//! Keyboard (every command's shortcuts, to unbind, record or reset;
//! [`keyboard`]), Git (git blocks' fetching, history, diffs, identities,
//! SSH, signing, AI, and the focused repository's LFS and sparse
//! checkout; [`git`]), Sessions
//! (the daemon, what reconnects at launch), Hosts (remote hosts and pinned
//! host keys; [`hosts`]) and Advanced (`settings.json`, the config
//! directory, omp's folder). The nav's search finds settings
//! across every page.
//!
//! Every control writes [`Settings`] and saves through
//! [`Session::save_settings`](crate::session::Session::save_settings)
//! (headless sessions never write), so changes apply live. A setting changed
//! elsewhere while the page shows (⌘+, the palette, a reload) rebuilds it.
//!
//! Opening focuses the search field. Keys while focus is in the window: the
//! kit page's (`stencil_kit::prefs`: Tab stays in it, ↑↓ rows or, on the
//! column of pages, pages, ←→ pages, ⏎ acts, letters search, Esc one layer
//! back), ⌘F search, ⌘W closes; on the eye Space or ⏎ held peeks.
//! The Close block and Close tab keys close the window wherever focus is
//! (`keys::pressed`), so they never end a block behind it.
//! The theme gallery, the prompt style and shape lists and each of the
//! segment designer's lists are one Tab stop each whose arrows move inside
//! them and on to the rows around them at their ends.
//! With focus in a pane (a tab switched to behind the window) every other
//! key is the terminal's, and commands leave the window open; closing gives
//! the focused pane its keys back.

mod agents;
mod appearance;
mod carly;
mod databases;
pub mod disasm;
mod files;
pub(super) mod git;
pub(crate) mod host;
mod hosts;
mod keyboard;
mod keywords;
mod lenses;
mod notebooks;
mod pages;
mod phone;
mod plugins;
mod prompt;
mod remote;
mod segments;
#[cfg(any(target_os = "android", test))]
mod user_fonts;

#[cfg(native)]
use std::path::PathBuf;
use std::{borrow::Cow, cell::RefCell, rc::Rc};

pub use remote::At;
use serde_json::{Value, json};
#[cfg(native)]
use stencil_harness::{CommandError, Settle};
use stencil_i18n::tr;
use stencil_kit::prefs::{self as kit, Form, Group, PrefsAction, PrefsModel, PrefsPolicy};
use stencil_ui::{
	Document, Event, EventKind, Key, Modifiers, NodeId, PointerButton, ScrollBehavior, ScrollBlock,
	Sheet, Tag, sheet, ui,
};
use stencil_window::grammar::Grammar;
use tern_carly::schedule::TaskId;
use tern_icons::Icon;

use super::{
	Tern, defer, defer_tracked,
	fixture::Fixture,
	menus, palette,
	reactive::{self, Change, Phase, Reaction},
	stage, zoom,
};
use crate::settings::Settings;

const PREFS: Sheet = sheet!("tern-prefs.css", "../../../styles/prefs.css");
const PHONE_SETTINGS: Sheet = sheet!("../../../styles/phone-settings.css");
pub(in crate::view) const PHONE_SETTINGS_APPEARANCE: Sheet =
	sheet!("../../../styles/phone-settings-appearance.css");
const PHONE_SETTINGS_CARDS: Sheet = sheet!("../../../styles/phone-settings-cards.css");
pub(in crate::view) const PHONE_SETTINGS_HOSTS: Sheet =
	sheet!("../../../styles/phone-settings-hosts.css");
pub(in crate::view) const PHONE_SETTINGS_PAIR: Sheet =
	sheet!("../../../styles/phone-settings-pair.css");

/// The window's width at the default font size (px; `--tn-pf-w` in
/// `prefs.css`).
const WINDOW_W: f32 = 980.0;

/// The least room the window keeps to each edge of the stage (px;
/// `prefs.css`).
const MARGIN: f32 = 24.0;

/// The narrowest window, at the default font size, whose pages are a
/// labeled column (px): the column and a document of 500.
const WIDE_W: f32 = 712.0;

/// How long a mouse press rests on a theme's tile before it peeks (ms).
const HOLD_MS: f64 = 350.0;

/// Whether this build is the iOS or Android app, whose Keyboard page leads
/// with the key row over the software keyboard ([`keyboard`]).
const MOBILE: bool = cfg!(not(hosts));

/// What holds the window see-through ([`peek`]).
#[derive(Default)]
struct Peek {
	/// Whether it is held.
	on:   bool,
	/// Bumped by each press and release on a theme's tile: a pending hold
	/// whose count is stale is dropped.
	seq:  u64,
	/// A press held on a theme's tile peeked: the click its release makes
	/// keeps nothing.
	held: bool,
}

/// A preferences page, spelled by its slug (`prefs appearance`, the
/// `state` JSON's `page`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub enum Page {
	/// Shell, tabs, selection.
	#[op("general")]
	General,
	/// The default agent, agent notifications, ACP chats, ACP agents.
	#[op("agents")]
	Agents,
	/// Themes, appearance, interface style.
	#[op("appearance")]
	Appearance,
	/// The Files pane, file blocks' reading and saving, the external editor.
	#[op("files")]
	Files,
	/// Program surfaces and the built-in profile.
	#[op("terminal")]
	Terminal,
	/// The built-in command lenses, each with a switch.
	#[op("lenses")]
	Lenses,
	/// The SQLite block's preferences.
	#[op("databases")]
	Databases,
	/// Binary analysis and disassembler workspace preferences.
	#[op("disassembler")]
	Disassembler,
	/// Notebook blocks: the kernel, running, editing, outputs, saving.
	#[op("notebooks")]
	Notebooks,
	/// Carly: her model, memory, voice and heartbeat.
	#[op("carly")]
	Carly,
	/// Every shortcut; on touch clients, the key row's keys first.
	#[op("keyboard")]
	Keyboard,
	/// Git blocks and the focused repository.
	#[op("git")]
	Git,
	/// Plugins: which load, reload, install.
	#[op("plugins")]
	Plugins,
	/// The session daemon and launch.
	#[op("sessions")]
	Sessions,
	/// Remote hosts and their keys.
	#[op("hosts")]
	Hosts,
	/// Files and one-time offers.
	#[op("advanced")]
	Advanced,
}

impl Page {
	/// Every page in nav order.
	pub const ALL: [Self; 16] = [
		Self::General,
		Self::Agents,
		Self::Appearance,
		Self::Files,
		Self::Terminal,
		Self::Lenses,
		Self::Databases,
		Self::Disassembler,
		Self::Notebooks,
		Self::Carly,
		Self::Keyboard,
		Self::Git,
		Self::Plugins,
		Self::Sessions,
		Self::Hosts,
		Self::Advanced,
	];
}

impl kit::Page for Page {
	type Icon = Icon;

	fn title(self) -> Cow<'static, str> {
		match self {
			Self::General => stencil_i18n::tr!("prefs.pages.general_title"),
			Self::Agents => stencil_i18n::tr!("prefs.pages.agents_title"),
			Self::Appearance => stencil_i18n::tr!("prefs.pages.appearance_title"),
			Self::Files => stencil_i18n::tr!("prefs.files.title"),
			Self::Terminal => stencil_i18n::tr!("prefs.pages.terminal_title"),
			Self::Lenses => stencil_i18n::tr!("prefs.pages.lenses_title"),
			Self::Databases => stencil_i18n::tr!("prefs.pages.databases_title"),
			Self::Disassembler => tr!("prefs.disasm.title"),
			Self::Notebooks => stencil_i18n::tr!("prefs.pages.notebooks_title"),
			Self::Carly => stencil_i18n::tr!("prefs.pages.carly_title"),
			Self::Keyboard => stencil_i18n::tr!("prefs.pages.keyboard_title"),
			Self::Git => stencil_i18n::tr!("prefs.pages.git_title"),
			Self::Plugins => stencil_i18n::tr!("prefs.pages.plugins_title"),
			Self::Sessions => stencil_i18n::tr!("prefs.pages.sessions_title"),
			Self::Hosts => stencil_i18n::tr!("prefs.pages.hosts_title"),
			Self::Advanced => stencil_i18n::tr!("prefs.pages.advanced_title"),
		}
	}

	fn icon(self) -> Icon {
		match self {
			Self::General => Icon::Sliders,
			Self::Agents => Icon::User,
			Self::Appearance => Icon::Sun,
			Self::Files => Icon::File,
			Self::Terminal => Icon::Terminal,
			Self::Lenses => Icon::Eye,
			Self::Databases => Icon::Database,
			Self::Disassembler => Icon::Cpu,
			Self::Notebooks => Icon::AppPython,
			Self::Carly => Icon::Sparkle,
			Self::Keyboard => Icon::Keyboard,
			Self::Git => Icon::Branch,
			Self::Plugins => Icon::Puzzle,
			Self::Sessions => Icon::Layers,
			Self::Hosts => Icon::Server,
			Self::Advanced => Icon::Gauge,
		}
	}

	fn headline(self) -> Cow<'static, str> {
		match self {
			Self::General => stencil_i18n::tr!("prefs.pages.general_headline"),
			Self::Agents => stencil_i18n::tr!("prefs.pages.agents_headline"),
			Self::Appearance => stencil_i18n::tr!("prefs.pages.appearance_headline"),
			Self::Files => stencil_i18n::tr!("prefs.files.headline"),
			Self::Terminal => stencil_i18n::tr!("prefs.pages.terminal_headline"),
			Self::Lenses => stencil_i18n::tr!("prefs.pages.lenses_headline"),
			Self::Databases => stencil_i18n::tr!("prefs.pages.databases_headline"),
			Self::Disassembler => tr!("prefs.disasm.title"),
			Self::Notebooks => stencil_i18n::tr!("prefs.pages.notebooks_headline"),
			Self::Carly => stencil_i18n::tr!("prefs.pages.carly_headline"),
			Self::Keyboard if MOBILE => stencil_i18n::tr!("prefs.pages.keyboard_mobile_headline"),
			Self::Keyboard => stencil_i18n::tr!("prefs.pages.keyboard_headline"),
			Self::Git => stencil_i18n::tr!("prefs.pages.git_headline"),
			Self::Plugins => stencil_i18n::tr!("prefs.pages.plugins_headline"),
			Self::Sessions => stencil_i18n::tr!("prefs.pages.sessions_headline"),
			Self::Hosts => stencil_i18n::tr!("prefs.pages.hosts_headline"),
			Self::Advanced => stencil_i18n::tr!("prefs.pages.advanced_headline"),
		}
	}

	fn lead(self) -> Cow<'static, str> {
		match self {
			Self::General => stencil_i18n::tr!("prefs.pages.general_lead"),
			Self::Agents => {
				stencil_i18n::tr!("prefs.pages.agents_lead")
			},
			Self::Appearance => {
				stencil_i18n::tr!("prefs.pages.appearance_lead")
			},
			Self::Files => stencil_i18n::tr!("prefs.files.lead"),
			Self::Terminal => {
				stencil_i18n::tr!("prefs.pages.terminal_lead")
			},
			Self::Lenses => {
				stencil_i18n::tr!("prefs.pages.lenses_lead")
			},
			Self::Databases => stencil_i18n::tr!("prefs.pages.databases_lead"),
			Self::Disassembler => tr!("prefs.disasm.lead"),
			Self::Notebooks => {
				stencil_i18n::tr!("prefs.pages.notebooks_lead")
			},
			Self::Carly => stencil_i18n::tr!(
				"prefs.pages.carly_lead",
				key = crate::view::keymap::chord_label("cmd")
			)
			.into(),
			Self::Keyboard if MOBILE => {
				stencil_i18n::tr!("prefs.pages.keyboard_mobile_lead")
			},
			Self::Keyboard => stencil_i18n::tr!(
				"prefs.pages.keyboard_lead",
				key = crate::view::keymap::chord_label("cmd")
			)
			.into(),
			Self::Git => {
				stencil_i18n::tr!("prefs.pages.git_lead")
			},
			Self::Plugins => {
				stencil_i18n::tr!("prefs.pages.plugins_lead")
			},
			Self::Sessions => {
				stencil_i18n::tr!("prefs.pages.sessions_lead")
			},
			Self::Hosts => {
				stencil_i18n::tr!("prefs.pages.hosts_lead")
			},
			Self::Advanced => {
				stencil_i18n::tr!("prefs.pages.advanced_lead")
			},
		}
	}
}

/// What the pages' structure depends on besides the page: every host's
/// id and connection, whether the daemon is attached, the appearance
/// whose theme the gallery chooses, and, while the Git page is built
/// (shown, or under a search, which builds every page), its repository
/// and profiles ([`git::Key`]; other pages stay put as focus moves between
/// checkouts), the agents found and their installs, the focused tab's
/// remote host with its settings ([`remote::key`]), and what the Agents
/// page says about notifications reaching a phone ([`agents::push_line`])
/// and whether it offers Live Activity.
#[derive(PartialEq)]
pub struct Shape {
	hosts:     Rc<[HostSnapshot]>,
	attached:  bool,
	dark_slot: bool,
	widgets:   bool,
	git:       Option<git::Key>,
	plugins:   (u64, u64),
	tasks:     u64,
	agents:    u64,
	remote:    Option<remote::RowsKey>,
	host:      Option<crate::session::hosts::HostId>,
	push:      (Option<String>, bool),
	samples:   Option<(u32, prompt::Look)>,
}

/// Snapshot of a host entry stored in [`TernPrefsModel`].
#[derive(PartialEq)]
pub(super) struct HostSnapshot {
	pub(super) id:             crate::session::hosts::HostId,
	pub(super) name:           String,
	pub(super) address:        String,
	pub(super) state:          crate::session::hosts::HostState,
	pub(super) retry_at:       Option<web_time::Instant>,
	pub(super) identity:       Option<String>,
	pub(super) local:          bool,
	pub(super) shared:         Vec<crate::daemon::wire::SharedHost>,
	pub(super) changed:        Option<String>,
	pub(super) quiet:          bool,
	pub(super) can_move_up:    bool,
	pub(super) can_move_down:  bool,
	pub(super) attached_here:  Vec<(String, String, String)>,
	pub(super) service:        Option<crate::daemon::remote::Service>,
	#[cfg(desktop)]
	pub(super) update_status:  Option<crate::view::hosts::update::Status>,
	#[cfg(desktop)]
	pub(super) update_offered: Option<crate::daemon::remote::Upgrade>,
}

/// Snapshot of a theme catalog look stored in [`TernPrefsModel`].
#[derive(Clone)]
pub(super) struct ThemeSnapshot {
	/// The theme's id, shared by its dark and light looks.
	pub(super) id:       String,
	/// The theme's display name.
	pub(super) title:    String,
	pub(super) variant:  crate::themes::Variant,
	pub(super) dark:     bool,
	pub(super) has_path: bool,
}

/// Shared handle to [`TernPrefsModel`] stored on `kit.root`.
#[derive(Clone)]
struct ModelRef(Rc<RefCell<TernPrefsModel>>);

/// Pure-Document model backing [`stencil_kit::prefs::Prefs`].
#[derive(Default)]
pub struct TernPrefsModel {
	/// The kit page that owns this model's controls.
	kit: kit::Prefs,
	/// Client settings mirrored from `app.session.settings`.
	pub(super) settings: Settings,
	/// The rows' machines while the focused tab runs on a remote host.
	remote: remote::Remote,
	/// Focused remote host id, if any.
	pub(super) remote_host: Option<crate::session::hosts::HostId>,
	/// Focused remote host's `(rev, settings)` snapshot.
	pub(super) host_prefs: Option<(u64, Option<Settings>)>,
	/// Whether remote host settings have already been requested.
	pub(super) host_prefs_asked: bool,
	/// Host whose subpage shows over Hosts on the phone.
	pub(super) host: Option<crate::session::hosts::HostId>,
	/// Snapshotted session hosts.
	pub(super) hosts: Rc<[HostSnapshot]>,
	/// Host alias suggestions from `~/.ssh/config`.
	pub(super) ssh_suggestions: Vec<String>,
	/// Hosts offered by connected peers.
	#[cfg(native)]
	pub(super) shared_hosts: Vec<crate::session::hosts::Offered>,
	/// Optional override for pinned `known_hosts` (automation fixture).
	#[cfg(native)]
	pub(super) known: Option<PathBuf>,
	/// Whether this session is ephemeral (headless).
	pub(super) ephemeral: bool,
	/// Whether this window is attached to the session daemon.
	pub(super) attached: bool,
	/// Window `(sessions, tabs, blocks)` counts.
	pub(super) session_counts: (usize, usize, usize),
	/// Whether the phone layout is active.
	pub(super) phone: bool,
	/// Whether this client is a phone/mobile build.
	pub(super) phone_client: bool,
	/// Where focus was outside the sheet as it opened.
	pub(super) scope: Option<NodeId>,
	/// Whether the active slot is in dark appearance.
	pub(super) dark_slot: bool,
	/// Whether the window has a widget bar.
	pub(super) has_widget_bar: bool,
	/// Active GPU adapter info, once reported.
	pub(super) gpu: Option<stencil_ui::gfx::GpuInfo>,
	/// Whether renderer changed since startup.
	#[cfg(desktop)]
	pub(super) restart_pending: bool,
	/// GPUs recorded as hung.
	#[cfg(desktop)]
	pub(super) hung_gpus: Vec<String>,
	/// Windows file/app registration status.
	#[cfg(windows)]
	pub(super) windows_registered: bool,
	/// Merged local plugins catalog.
	pub(super) local_plugins: Vec<tern_plugins::catalog::Entry>,
	/// Remote hosts' plugin catalogs.
	pub(super) remote_plugins: Vec<(String, Vec<tern_plugins::catalog::Entry>)>,
	/// Version of session plugin state for rebuild key.
	pub(super) plugin_catalog_version: u64,
	/// Version of window plugin state for rebuild key.
	pub(super) plugin_window_version: u64,
	/// Whether a plugin install is currently running.
	#[cfg(desktop)]
	pub(super) install_busy: bool,
	/// Current plugin Install… source string.
	#[cfg(desktop)]
	pub(super) install_source: String,
	/// Whether an Appearance › Import theme is running.
	#[cfg(desktop)]
	pub(super) theme_import_busy: bool,
	/// The Appearance › Import theme field's source.
	#[cfg(desktop)]
	pub(super) theme_import_source: String,
	/// Plugin shortcuts and command scopes.
	pub(super) plugin_keys: crate::plugins::PluginKeys,
	/// Registered commands, including those unavailable in the current pane.
	pub(super) plugin_commands: keyboard::PluginCommands,
	/// Whether Live Activity push is offered.
	pub(super) push_live_offered: bool,
	/// Push status line for phone Agents page.
	pub(super) push_line: Option<String>,
	/// Whether omp is installed.
	#[cfg(desktop)]
	pub(super) agents_omp: bool,
	/// Discovered ACP agents.
	#[cfg(desktop)]
	pub(super) agents_list: Vec<stencil_acp::catalog::Agent>,
	/// Active/failed agent install/remove jobs.
	#[cfg(desktop)]
	pub(super) agents_jobs: Vec<crate::agents::Job>,
	/// Agent discovery revision for rebuild key.
	#[cfg(desktop)]
	pub(super) agents_rev: u64,
	/// Whether the E2B API key is saved in keychain.
	#[cfg(cloud)]
	pub(super) api_key_saved: Option<bool>,
	/// Whether an E2B API key keychain operation is running.
	#[cfg(cloud)]
	pub(super) api_key_busy: bool,
	/// Scheduled task disclosures and inline editor state.
	carly: carly::TaskPrefs,
	/// Whether Carly thinks on this machine.
	pub(super) carly_thinks_here: bool,
	/// Scheduled task rows snapshot.
	pub(super) carly_rows: Vec<crate::view::carly::tasks::TaskRow>,
	/// Scheduled task digest for rebuild key.
	pub(super) carly_digest: u64,
	/// Theme catalog snapshots.
	pub(super) themes: Vec<ThemeSnapshot>,
	/// Saved dark theme catalog index.
	pub(super) saved_theme_dark: usize,
	/// Saved light theme catalog index.
	pub(super) saved_theme_light: usize,
	/// omp default dark theme catalog index.
	pub(super) omp_theme_dark: usize,
	/// omp default light theme catalog index.
	pub(super) omp_theme_light: usize,
	/// Whether omp config configures any theme.
	pub(super) omp_has_themes: bool,
	/// Source `(dir, profile)` of omp themes.
	pub(super) theme_source: Option<(String, Option<String>)>,
	/// The phone's Appearance page: Recent themes and the peek.
	pub(super) look: appearance::Look,
	/// The window held see-through.
	peek: Peek,
	/// The theme the gallery previews (catalog index).
	pub(super) preview: Option<usize>,
	/// The appearance whose looks the gallery and the phone's list show and
	/// keep (`true`: dark; `None`: the wanted one, [`Self::dark_slot`]).
	pub(super) theme_slot: Option<bool>,
	/// The background colors the prompt samples draw on.
	prompt_look: prompt::Look,
	/// Current interface font zoom.
	pub(super) zoom: f32,
	/// The Terminal page's prompt segment designer.
	pub(super) segments: segments::Designer,
	/// Focused git repository state for the Git page.
	pub(super) git_repo: Option<(String, Option<stencil_git::model::RepoPrefs>)>,
	/// Git page rebuild key.
	pub(super) git_key: git::Key,
}

impl TernPrefsModel {
	/// Mounted kit handle.
	pub(super) const fn prefs(&self) -> kit::Prefs {
		self.kit
	}

	/// Whether notices from `addr` are quieted.
	pub(super) fn host_quiet(&self, addr: &str) -> bool {
		self.settings.quiet_hosts.iter().any(|q| q == addr)
	}

	/// Marks notices from `addr` quiet or audible in the local settings copy.
	pub(super) fn set_host_quiet(&mut self, addr: &str, quiet: bool) {
		if quiet {
			if !self.settings.quiet_hosts.iter().any(|q| q == addr) {
				self.settings.quiet_hosts.push(addr.to_owned());
			}
		} else {
			self.settings.quiet_hosts.retain(|q| q != addr);
		}
	}

	/// Whether `addr` stays private to this machine.
	pub(super) fn host_private(&self, addr: &str) -> bool {
		self.settings.private_hosts.iter().any(|p| p == addr)
	}

	/// Keeps `addr` private to this machine or shares it in the local settings
	/// copy.
	pub(super) fn set_host_private(&mut self, addr: &str, private: bool) {
		if private {
			if !self.settings.private_hosts.iter().any(|p| p == addr) {
				self.settings.private_hosts.push(addr.to_owned());
			}
		} else {
			self.settings.private_hosts.retain(|p| p != addr);
		}
	}

	/// Saved catalog theme index for `dark`.
	pub(super) const fn saved_theme(&self, dark: bool) -> usize {
		if dark {
			self.saved_theme_dark
		} else {
			self.saved_theme_light
		}
	}

	/// omp's catalog theme index for `dark`.
	pub(super) const fn omp_theme(&self, dark: bool) -> usize {
		if dark {
			self.omp_theme_dark
		} else {
			self.omp_theme_light
		}
	}

	/// The appearance whose looks the gallery and the phone's list show and
	/// keep: the one chosen there, else the wanted one.
	pub(super) const fn slot(&self) -> bool {
		match self.theme_slot {
			Some(dark) => dark,
			None => self.dark_slot,
		}
	}

	/// Keeps look `index` for its own appearance in the local settings copy
	/// for immediate UI sync.
	pub(super) fn set_theme_local(&mut self, index: usize) {
		let Some(look) = self.themes.get(index) else {
			return;
		};
		let (id, dark) = (Some(look.id.clone()), look.dark);
		if dark {
			self.settings.theme_dark = id;
			self.saved_theme_dark = index;
		} else {
			self.settings.theme_light = id;
			self.saved_theme_light = index;
		}
	}

	/// Clears pinned themes in the local settings copy to follow omp.
	pub(super) fn follow_omp_local(&mut self) {
		self.settings.theme_dark = None;
		self.settings.theme_light = None;
		self.saved_theme_dark = self.omp_theme_dark;
		self.saved_theme_light = self.omp_theme_light;
	}
}

fn model_cell(doc: &Document, prefs: kit::Prefs) -> &Rc<RefCell<TernPrefsModel>> {
	&doc
		.state::<ModelRef>(prefs.root())
		.expect("mounted preferences")
		.0
}

/// Runs `f` with a mutable borrow of [`TernPrefsModel`] mounted on
/// `prefs.root`.
pub(super) fn with_model<R>(
	doc: &Document,
	prefs: kit::Prefs,
	f: impl FnOnce(&mut TernPrefsModel) -> R,
) -> R {
	f(&mut model_cell(doc, prefs).borrow_mut())
}

/// The mounted preferences.
#[derive(Default)]
pub struct Prefs {
	/// The kit page.
	pub(super) kit:   kit::Prefs,
	/// Pure-Document model shared with `kit`.
	pub(super) model: Rc<RefCell<TernPrefsModel>>,
	/// Where the Hosts page reads pinned keys instead of Tern's
	/// `known_hosts` (automation: a fixture).
	#[cfg(native)]
	known:            Option<PathBuf>,
	/// The adapter the window renders with, once the driver said
	/// ([`set_gpu`]).
	gpu:              Option<stencil_ui::gfx::GpuInfo>,
	/// The Git page's path pickers and AI key field.
	pub(crate) git:   git::GitPrefs,
	/// The Plugins page's Install… field and running install.
	#[cfg(desktop)]
	install:          plugins::Install,
	/// The Appearance page's running Import theme.
	#[cfg(desktop)]
	theme_import:     appearance::ThemeImport,
	/// Whether the Hosts › Cloud section's self-hosted API key is saved.
	#[cfg(desktop)]
	api_key:          hosts::ApiKey,
	/// Stable suggest callback for [`PrefsPolicy`].
	suggest:          Option<Rc<dyn Fn(&str, &str) -> Vec<String>>>,
}

/// Reports a finished Plugins › Install… and applies a finished Hosts ›
/// Cloud API key read, store or clear (`Tern::poll`).
#[cfg(desktop)]
pub fn poll(app: &mut Tern) {
	plugins::poll(app);
	hosts::poll(app);
	appearance::poll(app);
}

/// `settings` without what changes without restructuring the page: the
/// text fields as they are typed, a program's settings sheet width, the
/// parked panes' pile as it is dragged along the stage's edge or sized.
fn discrete(settings: &Settings) -> Settings {
	Settings {
		shell: String::new(),
		agent_command: String::new(),
		start_folder: String::new(),
		omp_dir: String::new(),
		font_family: String::new(),
		font_family_bold: String::new(),
		font_family_italic: String::new(),
		font_family_bold_italic: String::new(),
		code_font: String::new(),
		ui_font: String::new(),
		program_icons: std::collections::BTreeMap::new(),
		adjust_cell_width: stencil_kit::cell::CellAdjust::NONE,
		adjust_cell_height: stencil_kit::cell::CellAdjust::NONE,
		prefs_width: 0,
		inspector_width: 0,
		park_pile: 0.0,
		park_pile_size: 0.0,
		git: git::discrete(&settings.git),
		lsp: files::discrete_lsp(&settings.lsp),
		sqlite: databases::discrete(&settings.sqlite),
		disasm: disasm::discrete(&settings.disasm),
		notebook: notebooks::discrete(&settings.notebook),
		carly: carly::discrete(&settings.carly),
		agents: agents::discrete(&settings.agents),
		#[cfg(desktop)]
		cloud: hosts::discrete(&settings.cloud),
		..settings.clone()
	}
}

/// A whole number field within `min..=max`: saved as typed while it
/// holds one, marked while it doesn't, put back on blur.
fn number(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &TernPrefsModel,
	sec: NodeId,
	label: &str,
	hint: &str,
	get: kit::Get<Settings, u32>,
	set: kit::Set<Settings, u32>,
	min: u32,
	max: u32,
) {
	let v = get(&model.settings);
	let ctl = kit::row(doc, prefs, sec, label, hint);
	let input = doc.create(Tag::Input);
	doc.append(ctl, input);
	ui!(patch doc, input =>
		<input class="pf-in pf-db-num" autocomplete="off" spellcheck="false"
			aria-label={label.to_owned()} title={format!("{min}–{max}")}
			on:input={move |doc: &mut Document, ev: &mut Event| {
				let typed = doc.input_value(ev.current).trim().replace([' ', '_', ','], "");
				let n = typed.parse::<u32>().ok().filter(|n| (min..=max).contains(n));
				doc.toggle_class(ev.current, "pf-db-bad", n.is_none());
				if let Some(n) = n {
					with_model(doc, prefs, |m| set(&mut m.settings, n));
					kit::save_soon::<TernPrefsModel>(doc, prefs, At::Client);
				}
			}}
			on:blur={move |doc: &mut Document, ev: &mut Event| {
				let n = with_model(doc, prefs, |m| get(&m.settings));
				doc.set_input_value(ev.current, &n.to_string());
				doc.remove_class(ev.current, "pf-db-bad");
			}}/>
	);
	doc.set_input_value(input, &v.to_string());
}

/// A switch in row slot `ctl`, named `label`, that is on while the id list
/// `off` picks out of the settings (`plugins_disabled`, `lenses_disabled`)
/// leaves `id` out: a click takes `id` out of the list or puts it in, and
/// saves.
fn off_switch(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &mut TernPrefsModel,
	ctl: NodeId,
	label: &str,
	id: String,
	off: fn(&mut Settings) -> &mut Vec<String>,
) {
	let at = remote::place(doc, prefs, model, ctl, &|s| {
		flip(off(s), &id);
	});
	let on = !off(remote::settings(model, at)).contains(&id);
	let sw = doc.mount_component::<stencil_kit::Switch>(
		ctl,
		stencil_kit::Switch::default()
			.checked(on)
			.aria_label(label.to_owned()),
	);
	doc.on_action(sw, move |doc, act: &stencil_kit::SwitchAction| {
		let stencil_kit::SwitchAction::Changed(_) = act;
		with_model(doc, prefs, |m| {
			flip(off(remote::settings(m, at)), &id);
		});
		kit::save_with::<TernPrefsModel>(doc, prefs, at);
		true
	});
}

/// A switch in row slot `ctl` that approves capability `cap` for plugin UI
/// entry `key` (`<plugin>/<entry>`, `plugin_grants`): the only way a
/// declared capability is granted. A click approves or withdraws it and
/// saves; withdrawing revokes every live lease of it.
fn grant_switch(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &mut TernPrefsModel,
	ctl: NodeId,
	label: &str,
	key: String,
	cap: String,
) {
	let approve = |s: &mut Settings, key: &str, cap: &str| {
		let list = s.plugin_grants.entry(key.to_owned()).or_default();
		let on = !flip(list, cap);
		if list.is_empty() {
			s.plugin_grants.remove(key);
		}
		on
	};
	let at = remote::place(doc, prefs, model, ctl, &|s| {
		approve(s, &key, &cap);
	});
	let on = remote::settings(model, at)
		.plugin_grants
		.get(&key)
		.is_some_and(|l| l.contains(&cap));
	let sw = doc.mount_component::<stencil_kit::Switch>(
		ctl,
		stencil_kit::Switch::default()
			.checked(on)
			.aria_label(label.to_owned()),
	);
	doc.on_action(sw, move |doc, act: &stencil_kit::SwitchAction| {
		let stencil_kit::SwitchAction::Changed(_) = act;
		with_model(doc, prefs, |m| {
			approve(remote::settings(m, at), &key, &cap);
		});
		kit::save_with::<TernPrefsModel>(doc, prefs, at);
		true
	});
}

/// Takes `id` out of the id list `list` or puts it in; true when it took it
/// out (what [`off_switch`] turns on).
fn flip(list: &mut Vec<String>, id: &str) -> bool {
	if let Some(at) = list.iter().position(|d| d == id) {
		list.remove(at);
		true
	} else {
		list.push(id.to_owned());
		false
	}
}

impl PrefsModel for TernPrefsModel {
	type Key = Shape;
	type Page = Page;
	type Place = At;
	type Settings = Settings;

	const OWN: At = At::Client;

	fn title(&self) -> Option<Cow<'static, str>> {
		Some(stencil_i18n::tr!("prefs.mod.settings"))
	}

	fn settings(&mut self, at: At) -> &mut Settings {
		remote::settings(self, at)
	}

	fn place(&mut self, doc: &mut Document, ctl: NodeId, probe: &dyn Fn(&mut Settings)) -> At {
		remote::place(doc, self.prefs(), self, ctl, probe)
	}

	fn save_settings(&mut self, doc: &mut Document, at: At) {
		if at == At::Host
			&& let Some(host) = self.remote_host
		{
			let host_settings = self.host_prefs.as_ref().and_then(|(_, s)| s.clone());
			defer(doc, move |app| {
				if let Some(s) = host_settings
					&& let Some(dst) = app.session.host_prefs_mut(host)
				{
					*dst = s;
					app.session.save_host_prefs(host);
				}
				app.render();
			});
			return;
		}
		let next = self.settings.clone();
		defer(doc, move |app| {
			let old = &app.session.settings;
			let keys = old.keymap != next.keymap
				|| old.keymap_prefix != next.keymap_prefix
				|| old.swap_ctrl_cmd != next.swap_ctrl_cmd
				|| old.keybinds != next.keybinds;
			let plugins = old.plugins != next.plugins
				|| old.plugins_disabled != next.plugins_disabled
				|| old.plugin_grants != next.plugin_grants;
			let delay =
				|s: &Settings| matches!(s.files.auto_save, crate::settings::AutoSave::AfterDelay(_));
			#[cfg(desktop)]
			let cloud = old.cloud.provider != next.cloud.provider
				|| old.cloud.self_hosted.insecure() != next.cloud.self_hosted.insecure();
			#[cfg(not(desktop))]
			let cloud = false;
			let rebuild = keys
				|| plugins
				|| cloud
				|| delay(old) != delay(&next)
				|| old.background.crossfade != next.background.crossfade
				|| old.lsp.enabled != next.lsp.enabled
				|| old.files.math_input != next.files.math_input
				|| old.hibernate.enabled != next.hibernate.enabled
				|| old.renderer != next.renderer;
			app.session.settings = next;
			app.session.save_settings();
			if keys {
				super::keys::apply(app);
			}
			if plugins {
				app.session.reload_plugins();
				crate::plugins::reload(app);
			}
			// Keyboard rows read the live keymap, not just the edited preset.
			if rebuild {
				kit::refresh(&mut app.ui, app.prefs.kit);
			}
			app.render();
		});
	}

	fn key(&self, doc: &Document, prefs: kit::Prefs) -> Shape {
		let search = !prefs.query(doc).is_empty();
		let page = prefs.page::<Page>(doc);
		let git = (page == Some(Page::Git) || search).then(|| self.git_key.clone());
		let plugins = (self.plugin_catalog_version, self.plugin_window_version);
		let tasks = self.carly_digest;
		#[cfg(desktop)]
		let agents = self.agents_rev;
		#[cfg(not(desktop))]
		let agents = 0;
		let remote = remote::key(self);
		let push = (self.push_line.clone(), self.push_live_offered);
		let host = self.host;
		Shape {
			hosts: Rc::clone(&self.hosts),
			attached: self.attached,
			dark_slot: self.dark_slot,
			widgets: self.has_widget_bar,
			git,
			plugins,
			tasks,
			agents,
			remote,
			host,
			push,
			samples: (page == Some(Page::Terminal) || search)
				.then_some((self.zoom.to_bits(), self.prompt_look)),
		}
	}

	fn groups(&self) -> Vec<Group<Page>> {
		if self.phone {
			return phone::groups();
		}
		const SYSTEM: [Page; 3] = [Page::Sessions, Page::Hosts, Page::Advanced];
		let app = Page::ALL
			.into_iter()
			.filter(|p| !SYSTEM.contains(p))
			.collect();
		vec![
			Group::new(stencil_i18n::tr!("prefs.mod.app"), app),
			Group::new(stencil_i18n::tr!("prefs.mod.system"), SYSTEM.to_vec()),
		]
	}

	fn build(&mut self, doc: &mut Document, prefs: kit::Prefs, page: Page) {
		match page {
			Page::General => pages::general(doc, prefs, self),
			Page::Agents => agents::build(doc, prefs, self),
			Page::Appearance => appearance::build(doc, prefs, self),
			Page::Files => files::build(doc, prefs, self),
			Page::Terminal => pages::terminal(doc, prefs, self),
			Page::Lenses => lenses::build(doc, prefs, self),
			Page::Databases => databases::build(doc, prefs, self),
			Page::Disassembler => disasm::build(doc, prefs, self),
			Page::Notebooks => notebooks::build(doc, prefs, self),
			Page::Carly => carly::build(doc, prefs, self),
			Page::Keyboard => keyboard::build(doc, prefs, self),
			Page::Git => git::build(doc, prefs, self),
			Page::Plugins => plugins::build(doc, prefs, self),
			Page::Sessions => pages::sessions(doc, prefs, self),
			Page::Hosts if self.phone => host::build(doc, prefs, self),
			Page::Hosts => hosts::build(doc, prefs, self),
			Page::Advanced => pages::advanced(doc, prefs, self),
		}
		// The phone's host list and pages hold machines, not settings.
		if !(page == Page::Hosts && self.phone) {
			remote::mark_rest(doc, prefs, self);
		}
		keywords::tag(doc, prefs);
	}

	fn showing(&mut self, doc: &mut Document, page: Page) {
		self.host = None;
		if page == Page::Appearance {
			// Each visit starts on the wanted appearance's looks.
			self.theme_slot = None;
		}
		if page == Page::Git {
			defer(doc, git::showing);
		}
	}

	fn clearing(&mut self, doc: &mut Document) {
		prompt::clearing(doc, self.kit);
		remote::clearing(self);
		defer(doc, git::clearing);
	}

	fn subpage(&self) -> Option<String> {
		let id = self.host?;
		self
			.hosts
			.iter()
			.find(|h| h.id == id)
			.map(|h| h.name.clone())
	}

	fn leave_subpage(&mut self, _doc: &mut Document) {
		self.host = None;
	}

	fn nav_row(&mut self, doc: &mut Document, page: Page, row: NodeId) {
		phone::nav_row(doc, self, page, row);
	}

	fn nav_group(&mut self, doc: &mut Document, label: &str, items: NodeId) {
		phone::nav_group(doc, label, items);
	}

	fn suggest(&mut self, label: &str, value: &str) -> Vec<String> {
		phone::suggest(label, value)
	}

	fn feel(&mut self, doc: &mut Document, feel: kit::Feel) {
		phone::feel(doc, feel);
	}

	fn closed(&mut self, doc: &mut Document) {
		self.peek = Peek::default();
		sync_look_values(doc, self.prefs(), self.phone, false, false);
		self.host = None;
		let was_preview = self.preview.take().is_some();
		defer(doc, move |app| {
			prompt::end_preview(app);
			if was_preview {
				Tern::render(app);
			}
			stage::focus_grid(app);
		});
	}
}

/// Populates [`TernPrefsModel`] from live `app` state before `kit::sync` or
/// page builds.
fn sync_from_app(app: &mut Tern, force_git: bool) {
	let kit = app.prefs.kit;
	let stacked = super::phone::on(app);
	let git_needed =
		force_git || kit.page::<Page>(&app.ui) == Some(Page::Git) || !kit.query(&app.ui).is_empty();
	let git_repo = git_needed.then(|| git::repo_state(app)).flatten();
	let git_key = if git_needed {
		git::key(app)
	} else {
		git::Key::default()
	};
	let remote_host = remote::host(app);
	let hosts: Rc<[HostSnapshot]> = app
		.session
		.hosts()
		.iter()
		.map(|h| HostSnapshot {
			id: h.id,
			name: h.name.clone(),
			address: h.address().to_owned(),
			state: h.link.state.clone(),
			retry_at: h.link.retry_at,
			identity: h.link.identity.as_ref().map(ToString::to_string),
			local: h.is_local(),
			shared: h.shared().to_vec(),
			changed: h.changed_key.clone(),
			quiet: app.session.host_quiet(h.address()),
			can_move_up: app.session.can_move_host(h.id, true),
			can_move_down: app.session.can_move_host(h.id, false),
			attached_here: crate::view::hosts::attached_here(app, h.id),
			service: h.service(),
			#[cfg(desktop)]
			update_status: super::hosts::update::status(app, h.id),
			#[cfg(desktop)]
			update_offered: super::hosts::update::offered(app, h.id),
		})
		.collect();
	let ssh_suggestions = if stacked {
		crate::view::hosts::ssh_suggestions(app)
	} else {
		Vec::new()
	};
	#[cfg(native)]
	let shared_hosts = app.session.shared_hosts();
	#[cfg(native)]
	let known = app.prefs.known.clone();
	let local_host_plugins = app
		.session
		.hosts()
		.iter()
		.find(|h| h.is_local())
		.map(|h| h.plugins.catalog.plugins.as_slice())
		.unwrap_or(&[]);
	let local_plugins = plugins::merge(local_host_plugins, &app.plugins.loaded());
	let remote_plugins = app
		.session
		.hosts()
		.iter()
		.filter(|h| !h.is_local() && !h.plugins.catalog.plugins.is_empty())
		.map(|h| (h.name.clone(), h.plugins.catalog.plugins.clone()))
		.collect();
	#[cfg(desktop)]
	let agents_list = app.session.agents.list().to_vec();
	#[cfg(desktop)]
	let agents_jobs = agents_list
		.iter()
		.filter_map(|a| app.session.agents.job(&a.id).cloned())
		.collect();
	let carly_rows = crate::view::carly::tasks::rows(app);
	let themes: Vec<ThemeSnapshot> = app
		.session
		.themes
		.iter()
		.map(|t| ThemeSnapshot {
			id:       t.id.clone(),
			title:    t.title.clone(),
			variant:  t.variant,
			dark:     t.dark,
			has_path: t.path.is_some(),
		})
		.collect();
	let omp_choice = app.session.themes.omp();
	let theme_source = app
		.session
		.themes
		.source()
		.map(|s| (s.dir.display().to_string(), s.profile.clone()));
	let switched = app.prefs.model.borrow().remote_host != remote_host;
	if switched {
		// A pending text save reads its destination from the model. Capture
		// the edit before replacing that host and its settings snapshot.
		kit::flush(&mut app.ui, kit);
	}
	let mut m = app.prefs.model.borrow_mut();
	let host_prefs = remote_host.and_then(|id| app.session.host(id)?.prefs.as_ref());
	m.host_prefs_asked = host_prefs.is_some() || (!switched && m.host_prefs_asked);
	if switched || m.host_prefs.as_ref().map(|(rev, _)| *rev) != host_prefs.map(|p| p.rev) {
		m.host_prefs = host_prefs.map(|p| (p.rev, p.settings.clone()));
	}
	m.remote_host = remote_host;
	m.hosts = hosts;
	m.ssh_suggestions = ssh_suggestions;
	#[cfg(native)]
	{
		m.shared_hosts = shared_hosts;
		m.known = known;
	}
	m.ephemeral = app.session.ephemeral();
	m.attached = app.session.attached();
	m.session_counts = (app.session.spaces.len(), app.session.tabs.len(), app.session.panes.len());
	m.phone = stacked;
	m.phone_client = super::phone::client(app);
	m.dark_slot = app.dark_slot();
	m.has_widget_bar = super::widgets::has_bar(app);
	m.gpu = app.prefs.gpu.clone();
	#[cfg(desktop)]
	{
		m.restart_pending = super::hangs::restart_pending(app);
		super::hangs::hung(app).clone_into(&mut m.hung_gpus);
	}
	#[cfg(windows)]
	{
		m.windows_registered = crate::firstrun::registered();
	}
	m.local_plugins = local_plugins;
	m.remote_plugins = remote_plugins;
	m.plugin_catalog_version = app.session.plugin.version;
	if m.plugin_window_version != app.plugins.version() {
		m.plugin_window_version = app.plugins.version();
		m.plugin_commands = app
			.plugins
			.commands()
			.iter()
			.map(|cmd| (Rc::from(cmd.action.as_str()), cmd.clone()))
			.collect();
		m.plugin_keys = app.plugins.keys().clone();
	}
	#[cfg(desktop)]
	{
		m.install_busy = app.prefs.install.busy();
		m.theme_import_busy = app.prefs.theme_import.busy();
	}
	#[cfg(native)]
	{
		m.push_live_offered = crate::view::push::live_offered(app);
		m.push_line = agents::push_line(app);
	}
	#[cfg(not(native))]
	{
		m.push_live_offered = false;
		m.push_line = None;
	}
	#[cfg(desktop)]
	{
		m.agents_omp = app.session.agents.omp();
		m.agents_list = agents_list;
		m.agents_jobs = agents_jobs;
		m.agents_rev = app.session.agents.rev();
	}
	#[cfg(cloud)]
	{
		let (saved, busy) = app.prefs.api_key.status();
		m.api_key_saved = saved;
		m.api_key_busy = busy;
	}
	m.carly_thinks_here = super::carly::thinks_here(app);
	m.carly_rows = carly_rows;
	m.carly_digest = super::carly::tasks::digest(app);
	m.themes = themes;
	m.saved_theme_dark = app.session.theme(true);
	m.saved_theme_light = app.session.theme(false);
	m.omp_theme_dark = app.session.themes.chosen(true, None);
	m.omp_theme_light = app.session.themes.chosen(false, None);
	m.omp_has_themes = omp_choice.dark.is_some() || omp_choice.light.is_some();
	m.theme_source = theme_source;
	m.zoom = zoom::factor(app);
	m.prompt_look = prompt::look(app);
	m.git_repo = git_repo;
	m.git_key = git_key;
	drop(m);
	// A render unrelated to settings must not overwrite edits waiting for
	// the kit's text-field debounce. Publish only a new upstream value.
	if app
		.ui
		.context::<ClientSettings>(kit.root())
		.is_none_or(|s| s.0 != app.session.settings)
	{
		app.ui
			.provide(kit.root(), ClientSettings(app.session.settings.clone()));
	}
}

#[derive(PartialEq)]
struct ClientSettings(Settings);

fn settings_changed(doc: &mut Document, root: NodeId) {
	let Some(ClientSettings(next)) = doc.context::<ClientSettings>(root) else {
		return;
	};
	let kit = kit::Prefs::from_root(root);
	let external = with_model(doc, kit, |model| {
		if model.settings == *next {
			return false;
		}
		let rebuild = kit.is_open(doc) && discrete(&model.settings) != discrete(next);
		model.settings.clone_from(next);
		rebuild
	});
	if external {
		kit::refresh(doc, kit);
	}
}

/// Whether the sheet shows.
pub fn is_open(app: &Tern) -> bool {
	app.prefs.kit.is_open(&app.ui)
}

/// Whether keyboard focus is in the sheet (else its keys are the
/// terminal's).
pub fn has_focus(app: &Tern) -> bool {
	app.prefs.kit.has_focus(&app.ui)
}

/// Opens the sheet at `page` (the open page, else General).
///
/// It focuses the search field; already open, it switches page and takes
/// focus. Under the phone shell the stack opens at `page`, else at its list,
/// and the search field waits for a tap (focusing it would raise the software
/// keyboard).
pub fn open(app: &mut Tern, page: Option<Page>) {
	menus::close(app);
	palette::close(app);
	let kit = app.prefs.kit;
	let sheet = kit.root();
	let scope = app
		.ui
		.focused()
		.filter(|&focus| !app.ui.inclusive_ancestors(focus).any(|a| a == sheet));
	if let Some(focus) = scope {
		app.prefs.model.borrow_mut().scope = Some(focus);
	}
	if page == Some(Page::Git) {
		git::showing(app);
	}
	let stacked = super::phone::on(app);
	let exit = if stacked {
		super::tabbar::active_title(app).unwrap_or_else(|| app.session.current_space().name.clone())
	} else {
		String::new()
	};
	sync_from_app(app, page == Some(Page::Git));
	let suggest = app.prefs.suggest.clone();
	let wide = if !stacked {
		roomy(app, zoom::factor(app))
	} else {
		false
	};
	app.ui.provide(sheet, PrefsPolicy {
		title: Some(stencil_i18n::tr!("prefs.mod.settings")),
		exit_label: exit.clone(),
		stacked,
		wide,
		suggest,
		host_syncs_query: true,
	});
	if stacked {
		app.ui.blur();
		kit::set_stacked(&mut app.ui, kit, true);
		kit::set_exit(&mut app.ui, kit, &exit);
		match page {
			Some(page) => kit::show(&mut app.ui, kit, page),
			None => kit::list(&mut app.ui, kit),
		}
		kit::focus(&mut app.ui, kit);
		return;
	}
	let page = page
		.or_else(|| kit.page::<Page>(&app.ui))
		.unwrap_or(Page::General);
	app.ui.blur();
	kit::show(&mut app.ui, kit, page);
	kit::focus_search(&mut app.ui, kit);
}

/// Opens host `id`'s page.
///
/// On the phone Settings › Computers and hosts ›
/// the host (its connection, the failure, Retry now, who you are there and
/// who else is, its actions), elsewhere Settings › Hosts. A connection
/// banner's Details opens it.
pub fn open_host(app: &mut Tern, id: crate::session::hosts::HostId) {
	open(app, Some(Page::Hosts));
	if super::phone::on(app) && app.session.host(id).is_some() {
		app.prefs.model.borrow_mut().host = Some(id);
		app.render();
	}
}

/// Shows host `id`'s page over Hosts (the phone's host rows push it).
pub(super) fn push_host(doc: &mut Document, prefs: kit::Prefs, id: crate::session::hosts::HostId) {
	with_model(doc, prefs, |m| m.host = Some(id));
	defer(doc, |app| app.render());
}

/// Clears the phone host subpage selection.
pub(super) fn clear_host(app: &mut Tern) {
	app.prefs.model.borrow_mut().host = None;
}

/// Settings' shortcut (⌘, / Ctrl+,): open with focus, it closes the sheet;
/// open without focus, it focuses the sheet; closed, it opens it.
pub fn toggle(app: &mut Tern) {
	if is_open(app) && has_focus(app) {
		close(app);
	} else {
		open(app, None);
	}
}

/// Opens Carly's scheduled task management and reveals its section, or
/// `task` there with its run history shown (the Notification Center's
/// Scheduled rows).
pub fn open_carly_tasks(app: &mut Tern, task: Option<TaskId>) {
	if let Some(id) = task {
		app.prefs.model.borrow_mut().carly.expand(id);
		kit::refresh(&mut app.ui, app.prefs.kit);
	}
	open(app, Some(Page::Carly));
	kit::sync(&mut app.ui, app.prefs.kit);
	let node = task
		.and_then(|id| {
			let target = format!("#carly-scheduled [data-task=\"{}\"]", id.0);
			app.ui.query_all(&target).ok()?.first().copied()
		})
		.or_else(|| app.ui.get_element_by_id("carly-scheduled"));
	if let Some(node) = node {
		app.ui.scroll_into_view(node, ScrollBlock::Start);
	}
}

/// Opens the Terminal page at the prompt segment designer and focuses its
/// Left list.
pub fn open_prompt_segments(app: &mut Tern) {
	open(app, Some(Page::Terminal));
	kit::sync(&mut app.ui, app.prefs.kit);
	segments::focus_designer(app);
}

/// Closes the sheet (saving pending edits) and gives the terminal focus
/// back; no-op while closed.
pub fn close(app: &mut Tern) {
	kit::close(&mut app.ui, app.prefs.kit);
	app.drain_deferred();
}

/// `.pf`, the sheet's root (the phone shell lays it over the whole window).
pub const fn root(app: &Tern) -> NodeId {
	app.prefs.kit.root()
}

/// Esc: clears the search, else closes the page; `false` while closed.
pub fn escape(app: &mut Tern) -> bool {
	let handled = kit::escape(&mut app.ui, app.prefs.kit);
	app.drain_deferred();
	handled
}

/// The sheet's chords while focus is in it: ⌘W closes it, ⌘F searches.
pub fn key(app: &mut Tern, key: &Key, m: Modifiers) -> bool {
	if !has_focus(app) || !m.primary || m.secondary || m.alt || m.shift {
		return false;
	}
	match key {
		Key::Char('w' | 'W') => {
			close(app);
			true
		},
		Key::Char('f' | 'F') => kit::focus_search(&mut app.ui, app.prefs.kit),
		_ => false,
	}
}

/// Handles actions emitted by the mounted [`kit::Prefs`] root.
fn on_prefs_action(doc: &mut Document, stage: NodeId, prefs: kit::Prefs, action: &PrefsAction) {
	match action {
		// The kit can open or close locally without a new window presentation.
		// Showing precedes the kit setting its page, so is_open is not yet true.
		PrefsAction::Showing(_) => {
			let window = !with_model(doc, prefs, |m| m.phone);
			dim(doc, stage, window);
		},
		// The kit leaves a new query's results to `present`
		// (`host_syncs_query`), which first refreshes the model the pages
		// read (the focused repository), so they build once and right.
		PrefsAction::Query(_) => defer_tracked(doc, present),
		PrefsAction::Save => prompt::relayout(doc, prefs),
		PrefsAction::Closed => {
			dim(doc, stage, false);
			sync_look(doc, prefs);
		},
		_ => {},
	}
}

/// Mounts the window, closed, over the stage on its dim.
///
/// `prefs.css` centers it there, so it keeps clear of every layout's tab
/// bar and status line. The eye that holds it see-through goes beside its
/// close button.
pub fn mount(app: &mut Tern) {
	let stage = app.stage.root();
	let scrim = dim(&mut app.ui, stage, false);
	app.ui
		.attach_component_sheets(scrim, "tn-pf-scrim", [&PREFS]);
	let suggest: Rc<dyn Fn(&str, &str) -> Vec<String>> = Rc::new(phone::suggest);
	app.prefs.suggest = Some(Rc::clone(&suggest));
	let model_rc = Rc::clone(&app.prefs.model);
	let kit = kit::Prefs::mount_model(
		&mut app.ui,
		stage,
		kit::Options {
			title:  stencil_i18n::tr!("prefs.mod.settings"),
			search: true,
			form:   Form::Sheet,
		},
		Rc::clone(&model_rc),
	);
	app.prefs.kit = kit;
	let root = kit.root();
	model_rc.borrow_mut().kit = kit;
	app.ui.set_state(root, ModelRef(model_rc));
	app.ui
		.watch_context::<ClientSettings>(root, settings_changed);
	app.ui
		.provide(root, ClientSettings(app.session.settings.clone()));
	app.ui.provide(root, PrefsPolicy {
		title:            Some(stencil_i18n::tr!("prefs.mod.settings")),
		exit_label:       String::new(),
		stacked:          false,
		wide:             false,
		suggest:          Some(suggest),
		host_syncs_query: true,
	});
	app.ui
		.on_event(scrim, EventKind::Click, move |doc, _| kit::close(doc, kit));
	app.ui.on_action(root, move |doc, act: &PrefsAction| {
		on_prefs_action(doc, stage, kit, act);
		true
	});
	phone::mount(&mut app.ui, kit);
	let Some(close_btn) = appearance::find(&app.ui, root, "pf-close") else {
		return;
	};
	let Some(brand) = app.ui.parent(close_btn) else {
		return;
	};
	let doc = &mut app.ui;
	let eye = doc.create(Tag::Button);
	doc.append(brand, eye);
	ui!(patch doc, eye =>
		<button class="icon-btn tn-pf-eye" title={stencil_i18n::tr!("prefs.mod.hold_to_see_behind_settings")}
			aria-label={stencil_i18n::tr!("prefs.mod.see_behind_settings")}
			on:pointerdown={move |doc: &mut Document, ev: &mut Event| {
				if ev.button == PointerButton::Primary {
					doc.set_pointer_capture(ev.current);
					peek(doc, kit, true);
				}
			}}
			on:pointerup={move |doc: &mut Document, _| peek(doc, kit, false)}
			on:pointercancel={move |doc: &mut Document, _| peek(doc, kit, false)}
			on:focusout={move |doc: &mut Document, _| peek(doc, kit, false)}
			on:keydown={move |doc: &mut Document, ev: &mut Event| eye_key(doc, kit, ev, true)}><i:eye/></button>
	);
	doc.on_event(eye, EventKind::KeyUp, move |doc, ev| eye_key(doc, kit, ev, false));
	doc.insert_before(brand, eye, Some(close_btn));
	// The column of pages' foot (wide only, `prefs.css`): this build, and
	// the file every setting here lives in.
	let Some(nav) = doc.parent(brand) else {
		return;
	};
	let foot = doc.create(Tag::Div);
	doc.append(nav, foot);
	ui!(patch doc, foot =>
		<div class="tn-pf-foot">
			<span class="v" title={format!("Tern {}", crate::VERSION)}>{format!("v{}", crate::VERSION)}</span>
			<button class="btn tn-pf-json" title={super::commands::Command::OpenConfig.title()}
				on:click={move |doc: &mut Document, _| {
					kit::close(doc, kit);
					defer(doc, |app| super::commands::Command::OpenConfig.run(app));
				}}><i:braces/>"settings.json"</button>
		</div>
	);
}

/// Space or ⏎ on the eye: down holds the window see-through, up shows it
/// again.
fn eye_key(doc: &mut Document, prefs: kit::Prefs, ev: &mut Event, down: bool) {
	if !matches!(ev.key, Some(Key::Space | Key::Enter)) {
		return;
	}
	ev.prevent();
	ev.stop();
	peek(doc, prefs, down);
}

/// Holds the window see-through (the panes behind it show whole, in the
/// theme the gallery tries on if any), or shows it again.
pub(super) fn peek(doc: &mut Document, prefs: kit::Prefs, on: bool) {
	let changed = with_model(doc, prefs, |m| {
		if m.peek.on != on {
			m.peek.on = on;
			true
		} else {
			false
		}
	});
	if changed {
		sync_look(doc, prefs);
	}
}

/// Marks `<html>` while the window is held see-through (`tn-pf-peek`) and
/// while that, or a theme tried on, lifts its dim (`tn-pf-try`).
pub(super) fn sync_look(doc: &mut Document, prefs: kit::Prefs) {
	let (phone, peek_on, has_preview) =
		with_model(doc, prefs, |m| (m.phone, m.peek.on, m.preview.is_some()));
	sync_look_values(doc, prefs, phone, peek_on, has_preview);
}

fn sync_look_values(
	doc: &mut Document,
	prefs: kit::Prefs,
	phone: bool,
	peek_on: bool,
	has_preview: bool,
) {
	let window = prefs.is_open(doc) && !phone;
	let peek = window && peek_on;
	let trying = peek || (window && has_preview);
	let html = doc.root();
	doc.toggle_class(html, "tn-pf-peek", peek);
	doc.toggle_class(html, "tn-pf-try", trying);
}

/// Whether the stage has room for the window with its pages as a labeled
/// column, at font zoom `zoom`.
fn roomy(app: &Tern, zoom: f32) -> bool {
	let stage = app.session.stage_size.w;
	// Before the first layout (the session's unit square): the window's
	// width.
	let stage = if stage > 1.0 {
		stage
	} else {
		app.ui.viewport.w
	};
	(WINDOW_W * zoom).min(stage - 2.0 * MARGIN) >= WIDE_W * zoom
}

/// The stage resized (its size observer, `stage::resized`): the open window
/// takes its column of pages, or gives it up for the strip.
pub fn stage_resized(app: &mut Tern) {
	if !is_open(app) || super::phone::on(app) {
		return;
	}
	let wide = roomy(app, zoom::factor(app));
	let kit = app.prefs.kit;
	if kit.wide(&app.ui) != wide {
		kit::set_wide(&mut app.ui, kit, wide);
		let exit_label = String::new();
		let suggest = app.prefs.suggest.clone();
		app.ui.provide(kit.root(), PrefsPolicy {
			title: Some(stencil_i18n::tr!("prefs.mod.settings")),
			exit_label,
			stacked: false,
			wide,
			suggest,
			host_syncs_query: true,
		});
		app.render();
	}
}

#[cfg(native)]
fn path_row(doc: &mut Document, prefs: kit::Prefs, sec: NodeId, label: &str, hint: &str) -> NodeId {
	let ctl = kit::row(doc, prefs, sec, label, hint);
	if !prefs.wide(doc) {
		kit::stack(doc, ctl);
	}
	doc.add_class(ctl, "wide");
	ctl
}

#[cfg(native)]
fn mount_path(app: &mut Tern, ctl: NodeId, opts: &super::git::pathpick::Opts<'_>) -> NodeId {
	let picker = super::git::pathpick::mount(app, ctl, opts);
	app.prefs.git.pickers.push(picker);
	picker.input
}

/// Rebuilds the mounted settings with the latest translations.
pub(super) fn refresh(app: &mut Tern) {
	if is_open(app) {
		sync_from_app(app, false);
	}
	kit::refresh(&mut app.ui, app.prefs.kit);
}

fn dim(doc: &mut Document, stage: NodeId, on: bool) -> NodeId {
	ui!(retain doc, stage =>
		<div class="tn-pf-scrim" class:on={on} aria-hidden="true"/>
	)
}

pub(in crate::view) fn install(app: &mut Tern) {
	let owner = app.prefs.kit.root();
	reactive::install::<Prefs>(&mut app.ui, owner, ());
	// The long-press theme preview opens a kit menu outside the sheet.
	let _ = app
		.ui
		.add_component_sheet(stencil_kit::MENU_HOST, &PHONE_SETTINGS_APPEARANCE);
}

impl Reaction for Prefs {
	type Props = ();

	const PHASE: Phase = Phase::Details;
	// Extend the kit's identity: standalone and embedded pages use the same
	// host.
	const SHEET: Option<(&'static str, &'static Sheet)> = Some((kit::PREFS_HOST, &PREFS));
	const SKINS: &'static [Sheet] = &[
		super::phone_sheet::SHEET,
		PHONE_SETTINGS,
		PHONE_SETTINGS_APPEARANCE,
		PHONE_SETTINGS_CARDS,
		PHONE_SETTINGS_HOSTS,
		PHONE_SETTINGS_PAIR,
		super::hosts::HOSTS,
		super::disasm::DISASM,
		super::git::PREFS,
		super::git::DIALOG,
	];

	fn react(app: &mut Tern, _: NodeId, (): &(), _: Change) {
		let _span = tracing::trace_span!("prefs_sync").entered();
		present(app);
	}
}

fn present(app: &mut Tern) {
	let stacked = super::phone::on(app);
	let kit = app.prefs.kit;
	kit::set_stacked(&mut app.ui, kit, stacked);
	let open = is_open(app);
	let window = open && !stacked;
	dim(&mut app.ui, app.stage.root(), window);
	let zoom = zoom::factor(app);
	let wide = if window {
		let wide = roomy(app, zoom);
		kit::set_wide(&mut app.ui, kit, wide);
		wide
	} else {
		false
	};
	// The font size changed: the document's scroll offset (window px)
	// scales with its content, so the same rows stay in view.
	let old_zoom = app.prefs.model.borrow().zoom;
	let rescroll = (open && old_zoom > 0.0 && (old_zoom - zoom).abs() > f32::EPSILON)
		.then(|| scroller(&app.ui, kit).map(|s| (s, app.ui.node(s).scroll[1] * zoom / old_zoom)))
		.flatten();
	if open {
		sync_from_app(app, false);
	}
	let exit_label = if stacked {
		super::tabbar::active_title(app).unwrap_or_else(|| app.session.current_space().name.clone())
	} else {
		String::new()
	};
	let suggest = app.prefs.suggest.clone();
	app.ui.provide(kit.root(), PrefsPolicy {
		title: Some(stencil_i18n::tr!("prefs.mod.settings")),
		exit_label,
		stacked,
		wide,
		suggest,
		host_syncs_query: true,
	});
	sync_look(&mut app.ui, kit);
	kit::sync(&mut app.ui, kit);
	if let Some((scroll, top)) = rescroll {
		app.ui.scroll_to(scroll, 0.0, top, ScrollBehavior::Instant);
		let focused = app
			.ui
			.focused()
			.filter(|&f| app.ui.ancestors(f).any(|a| a == scroll));
		if let Some(focused) = focused {
			app.ui.scroll_into_view(focused, ScrollBlock::Nearest);
		}
	}
}

/// The sheet's scrolling document (`.pf-scroll`).
pub(super) fn scroller(doc: &Document, prefs: kit::Prefs) -> Option<NodeId> {
	let root = prefs.root();
	doc.children(root)
		.iter()
		.copied()
		.find(|&n| doc.has_class(n, "pf-scroll"))
}

/// omp's themes changed ([`super::theme_picker::catalog`]): the
/// gallery's tiles and preview name catalog indices, so the preview goes
/// and the page rebuilds (the Appearance page also says what omp chooses).
pub fn catalog_changed(app: &mut Tern) {
	app.prefs.model.borrow_mut().preview = None;
	refresh(app);
}

/// The window renders with `info` ([`stencil_window::Doc::gpu`]): the
/// Rendering section names it, and warns when it draws on the CPU.
pub fn set_gpu(app: &mut Tern, info: &stencil_ui::gfx::GpuInfo) {
	app.prefs.gpu = Some(info.clone());
	app.prefs.model.borrow_mut().gpu = Some(info.clone());
	kit::refresh(&mut app.ui, app.prefs.kit);
}

/// The adapter the window renders with, once the driver said.
pub const fn gpu(app: &Tern) -> Option<&stencil_ui::gfx::GpuInfo> {
	app.prefs.gpu.as_ref()
}

/// The theme the gallery previews, if any ([`super::theme_picker::shown`]).
pub fn preview(app: &Tern) -> Option<usize> {
	app.prefs.model.borrow().preview
}

/// What the page shows (automation state).
pub fn state(app: &Tern) -> Value {
	let p = &app.prefs;
	let kit = p.kit;
	match kit.page::<Page>(&app.ui) {
		None => Value::Null,
		Some(page) => {
			let m = p.model.borrow();
			json!({
				"page": page.to_string(),
				"listing": kit.listing(&app.ui),
				"wide": kit.wide(&app.ui),
				"query": kit.query(&app.ui),
				"preview": m.preview.and_then(|i| app.session.themes.get(i)).map(|t| t.id.clone()),
				"peek": m.peek.on,
				"prompt_preview": prompt::state(app),
				"look": appearance::state(app),
			})
		},
	}
}

/// A preferences world command (see `world`).
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Script {
	/// Types the query into the preferences search field, opening the page
	/// first.
	#[op("prefs search {query...}")]
	Search(String),
	/// Previews the look a name names in the preferences gallery as if
	/// hovered ([`crate::themes::Themes::look`], the appearance the gallery
	/// shows first), the gallery turning to its appearance.
	#[op("prefs preview {theme}")]
	Preview(String),
	/// Makes the Hosts page read pinned host keys from a copy of the file
	/// instead of Tern's `known_hosts` (forgetting a key leaves the file
	/// as it is).
	#[op("prefs known-hosts {file}")]
	KnownHosts(Fixture),
	/// Closes the preferences page.
	#[op("prefs close")]
	Close,
	/// Opens the preferences page (default: the open one, else General).
	///
	/// Last, so `prefs close` and the others are never read as a page.
	#[op("prefs [{page}]")]
	Open(Option<Page>),
}

impl Script {
	/// Runs it and settles.
	///
	/// # Errors
	/// A theme the catalog doesn't have.
	#[cfg(native)]
	pub fn run(&self, app: &mut Tern) -> Result<Settle<Tern>, CommandError> {
		match self {
			Self::Open(page) => open(app, *page),
			Self::Search(query) => {
				if !is_open(app) {
					open(app, None);
				}
				kit::set_query(&mut app.ui, app.prefs.kit, query);
			},
			Self::Preview(name) => {
				let slot = app.prefs.model.borrow().slot();
				let themes = &app.session.themes;
				let (index, dark) = themes
					.look(name, slot)
					.and_then(|i| Some((i, themes.get(i)?.dark)))
					.ok_or_else(|| CommandError::Failed(format!("no theme called {name:?}")))?;
				if dark != slot {
					app.prefs.model.borrow_mut().theme_slot = Some(dark);
					kit::refresh(&mut app.ui, app.prefs.kit);
					app.render();
				}
				appearance::preview(app, Some(index));
			},
			Self::KnownHosts(file) => {
				// One copy per command: windows in one process keep theirs.
				static COPIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
				let n = COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
				let copy = crate::session::scratch_dir().join(format!("tern-known-hosts-{n}"));
				std::fs::copy(file.path(), &copy).map_err(|e| {
					CommandError::Failed(format!("cannot copy {}: {e}", file.path().display()))
				})?;
				app.prefs.known = Some(copy.clone());
				app.prefs.model.borrow_mut().known = Some(copy);
				kit::refresh(&mut app.ui, app.prefs.kit);
				app.render();
			},
			Self::Close => close(app),
		}
		Ok(Settle::After(450.0))
	}
}
