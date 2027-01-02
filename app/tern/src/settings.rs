//! Persisted preferences: theme, layout, font size, the shell, the
//! keybinds and the rest, all editable on the preferences page
//! (`view::prefs`).
//!
//! Stored as pretty JSON in `settings.json` under [`config_dir`], with
//! device-local UI state in `state.json`, written off the window's thread
//! (`writer`); a browser tab keeps the same JSON in the page's local storage.
//! The file keeps only the values off their defaults (`Settings::changes`), so
//! a default a later version changes reaches everyone who never picked that
//! setting. A missing, unreadable or unparsable file yields the defaults;
//! headless sessions never read or write it.

use std::{
	cell::RefCell,
	collections::BTreeMap,
	io,
	path::{Path, PathBuf},
};

pub use files::{
	EditorConfigOverrides, GitChangesSetting, IndentSetting, LanguageSettings, LineNumberSetting,
	ResolvedFileSettings, WhitespaceSetting, WrapIndentSetting, format_rulers, parse_rulers,
};
pub use keybinds::{Binding, DEFAULT_PREFIX, KeymapPreset, OptionKey, QuickStyle};
pub use layout::{
	Gaps, Layout, PaneHeaders, PileScope, ProgramSettings, TabGrouping, TabOrientation, TabSorting,
	WelcomeIntro, random_intro,
};
pub use proxy::BrowserProxy;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
pub use shell::{
	ACP_ENV, AgentPlacement, BlockKind, COMPLETE_ENV, ENV_CAPTURE_ENV, EXE_ENV, FocusEdge,
	LENSES_ENV, LENSES_OFF_ENV, MiddlePaste, NewBlocks, PasteSettings, Permission, PointerShape,
	RightClick, Scrollbar, SplitDir, TabDir, TerminalBidi, acp_var, localized_prompt_style_label,
	pane_vars, prompt_segment_names, prompt_style_label, start_folder_in,
};
use stencil_i18n::LanguagePref;
use stencil_kit::cell::CellAdjust;
use stencil_math::Size;
use stencil_os::user::Env;
use stencil_settings::settings;
use stencil_term::{PromptStyle, prompt_bar::design::Parts};
use stencil_termview::{FONT_RANGE, Keyboard};
use stencil_window::{RenderOptions, grammar::Grammar};
use tern_surface::{Chat, ChatWidth, MessageTimes, view::TAB_WIDTH};
pub(crate) use theme::Adjustment;
pub use theme::{
	AppIconStyle, BackgroundSettings, BackgroundSource, ColorAdjustments, ComposerText,
	CursorSettings, Density, DiffLayout, Headings, MarkdownColors, Material, ReduceMotion, Ripples,
	ThemePref,
};

use crate::{layout::Dir, loopback};

/// The settings file name inside [`config_dir`].
const FILE: &str = "settings.json";

/// Environment variable that relocates the config directory.
pub const CONFIG_DIR_ENV: &str = "TERN_CONFIG_DIR";

/// [`Settings::terminal_ime`]'s default: on, except on Android.
///
/// Android keyboards (Samsung's, Gboard's predictions) hold a word back as
/// a composition until it is finished, which a terminal reading keys never
/// sees; off, they type each key at once.
pub const TERMINAL_IME: bool = !cfg!(target_os = "android");

/// The default grid font size (px).
pub const DEFAULT_FONT: u16 = 13;

/// The default grid text weight.
pub const DEFAULT_WEIGHT: u16 = 400;

/// The grid text weights the Font weight setting offers.
pub const WEIGHT_RANGE: (u16, u16) = (100, 900);

/// What agent blocks run by default.
pub const DEFAULT_AGENT: &str = "omp";

/// Smallest and largest slideshow intervals in seconds.
pub const BACKGROUND_INTERVAL_RANGE: (u32, u32) = (1, 86_400);

/// Smallest and largest slideshow crossfade durations in milliseconds.
pub const BACKGROUND_FADE_MS_RANGE: (u32, u32) = (100, 10_000);

/// The default background opacity (%): the baked profile's
/// `background-opacity = 0.6` ([`crate::profile`]).
pub const DEFAULT_OPACITY: u8 = 60;

/// The default blur radius (pt) of [`Material::Clear`], a touch under the
/// baked profile's `background-blur = 64`.
pub const DEFAULT_BLUR: u8 = 56;

/// The default [`Settings::glass_frost`] (%): the glass material's regular
/// frost.
pub const DEFAULT_GLASS_FROST: u8 = 50;

/// Largest [`Settings::blur`] (pt).
pub const MAX_BLUR: u8 = 100;

/// The default [`Settings::unfocused_dim`] (%): the baked profile's
/// `unfocused-split-opacity = 0.8` ([`crate::profile`]).
pub const DEFAULT_DIM: u8 = 20;

/// Largest [`Settings::unfocused_dim`] (%): any stronger, the dark wash
/// would take a card past the page it sits on (`stage.css`).
pub const MAX_DIM: u8 = 40;

/// The default grid padding (px, across and down): the baked
/// profile's `window-padding-x/y = 10` ([`crate::profile`]).
pub const DEFAULT_PADDING: u8 = 10;

/// Largest [`Settings::padding_x`] and [`Settings::padding_y`] (px).
pub const MAX_PADDING: u8 = 40;

/// Largest [`Settings::pane_gap`] and [`Settings::edge_gap`] (px at the
/// interface's zoom).
pub const MAX_GAP: u8 = 20;

/// Smallest and largest [`Settings::scroll_speed`] (%).
pub const SCROLL_SPEED_RANGE: (u16, u16) = (25, 500);
/// Smallest and largest [`Settings::surface_tab_width`] (columns).
pub const TAB_WIDTH_RANGE: (u8, u8) = (1, 16);
/// Smallest and largest [`Settings::surface_thought_lines`] (lines).
pub const THOUGHT_LINES_RANGE: (u8, u8) = (1, 5);

/// Whether the platform's backdrop blur has one fixed radius (Windows' DWM
/// acrylic), so Blur is on/off.
pub const FIXED_BLUR: bool = cfg!(windows);

/// A program's settings sheet's default width (px).
pub const DEFAULT_PREFS_WIDTH: u16 = 440;

/// The narrowest a program's settings sheet docks (px).
pub const MIN_PREFS_WIDTH: u16 = 360;

/// The Agent Inspector's default width (px; [`Settings::inspector_width`]).
pub const DEFAULT_INSPECTOR_WIDTH: u16 = 300;

/// The narrowest and widest Agent Inspector (px; the view also keeps the
/// chat beside it at least [`MIN_INSPECTOR_CHAT`] wide, else folds it).
pub const INSPECTOR_WIDTH_RANGE: (u16, u16) = (272, 520);

/// The narrowest the omp chat beside the Agent Inspector gets (px): a
/// narrower one folds the inspector away until the chat has room again.
pub const MIN_INSPECTOR_CHAT: u16 = 460;

/// Smallest and largest [`Settings::park_pile_size`] (times its own size).
pub const PARK_PILE_SIZE_RANGE: (f32, f32) = (0.5, 2.0);

/// Most frames [`Settings::frames_queued`] lets the GPU queue.
pub const MAX_FRAMES_QUEUED: u8 = 3;

/// Largest [`Settings::relayout_on_close`] threshold (panes).
pub const MAX_RELAYOUT_ON_CLOSE: u8 = 12;

/// Largest [`Settings::quick_drop_offset`] (points).
pub const MAX_QUICK_DROP_OFFSET: u16 = 200;

/// Longest [`CursorSettings::glide`] (ms).
pub const MAX_CURSOR_GLIDE: u16 = 240;

/// [`Settings::prompt_parts`]: anything that isn't parts loads the preset as
/// it comes (each part already reads leniently on its own).
fn prompt_parts_lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Parts, D::Error> {
	let value = serde_json::Value::deserialize(d)?;
	Ok(Parts::deserialize(value).unwrap_or_default())
}

/// [`Settings::prompt_style`] stored by [`PromptStyle::name`]; an unknown
/// name loads the default.
mod prompt_style_serde {
	use serde::{Deserialize, Deserializer, Serializer};
	use stencil_term::PromptStyle;

	#[allow(clippy::trivially_copy_pass_by_ref, reason = "serde's `with` passes a reference")]
	pub fn serialize<S: Serializer>(style: &PromptStyle, s: S) -> Result<S::Ok, S::Error> {
		s.serialize_str(style.name())
	}

	pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<PromptStyle, D::Error> {
		let value = serde_json::Value::deserialize(d)?;
		Ok(value
			.as_str()
			.and_then(PromptStyle::parse)
			.unwrap_or_default())
	}
}

/// [`Settings::adjust_cell_width`] and [`Settings::adjust_cell_height`]: a
/// value [`CellAdjust`] cannot read loads no adjustment rather than failing
/// the whole settings file.
fn cell_adjust_lenient<'de, D: Deserializer<'de>>(d: D) -> Result<CellAdjust, D::Error> {
	let value = serde_json::Value::deserialize(d)?;
	Ok(CellAdjust::deserialize(value).unwrap_or_default())
}

/// Multisample anti-aliasing ([`Settings::msaa`]); stored as `"off"`,
/// `"2x"`, `"4x"` or `"8x"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Msaa {
	/// One sample per pixel: shape edges are anti-aliased analytically alone.
	#[default]
	#[serde(rename = "off")]
	Off,
	/// Two samples per pixel.
	#[serde(rename = "2x")]
	X2,
	/// Four samples per pixel.
	#[serde(rename = "4x")]
	X4,
	/// Eight samples per pixel.
	#[serde(rename = "8x")]
	X8,
}

impl Msaa {
	/// Every level, in the picker's order.
	pub const ALL: [Self; 4] = [Self::Off, Self::X2, Self::X4, Self::X8];

	/// Label for the picker.
	pub const fn label(self) -> &'static str {
		match self {
			Self::Off => "Off",
			Self::X2 => "2×",
			Self::X4 => "4×",
			Self::X8 => "8×",
		}
	}

	/// The display text in the active locale.
	pub fn localized_label(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Off => stencil_i18n::tr!("core.settings_msaa_label.off"),
			Self::X2 => stencil_i18n::tr!("core.settings_msaa_label.2"),
			Self::X4 => stencil_i18n::tr!("core.settings_msaa_label.4"),
			Self::X8 => stencil_i18n::tr!("core.settings_msaa_label.8"),
		}
	}

	/// Samples per pixel.
	pub const fn samples(self) -> u32 {
		match self {
			Self::Off => 1,
			Self::X2 => 2,
			Self::X4 => 4,
			Self::X8 => 8,
		}
	}
}

/// Most frames a second Tern's windows draw ([`Settings::frame_rate`]);
/// stored as `"display"`, `"120"`, `"60"` or `"30"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameRate {
	/// Every refresh of the display.
	#[default]
	#[serde(rename = "display")]
	Display,
	/// At most 120 frames a second.
	#[serde(rename = "120")]
	Fps120,
	/// At most 60 frames a second.
	#[serde(rename = "60")]
	Fps60,
	/// At most 30 frames a second.
	#[serde(rename = "30")]
	Fps30,
}

impl FrameRate {
	/// The choices, starting with the display's refresh rate.
	pub const ALL: [Self; 4] = [Self::Display, Self::Fps120, Self::Fps60, Self::Fps30];

	/// The label shown in Rendering settings.
	pub const fn label(self) -> &'static str {
		match self {
			Self::Display => "Display",
			Self::Fps120 => "120",
			Self::Fps60 => "60",
			Self::Fps30 => "30",
		}
	}

	/// The display text in the active locale.
	pub fn localized_label(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Display => stencil_i18n::tr!("core.settings_frame_rate_label.display"),
			Self::Fps120 => stencil_i18n::tr!("core.settings_frame_rate_label.120"),
			Self::Fps60 => stencil_i18n::tr!("core.settings_frame_rate_label.60"),
			Self::Fps30 => stencil_i18n::tr!("core.settings_frame_rate_label.30"),
		}
	}

	/// The cap; `None` follows the display's rate.
	pub const fn max_fps(self) -> Option<u32> {
		match self {
			Self::Display => None,
			Self::Fps120 => Some(120),
			Self::Fps60 => Some(60),
			Self::Fps30 => Some(30),
		}
	}
}

/// What draws Tern's windows ([`Settings::renderer`]); read once per start
/// (`crate::gpu::options`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Renderer {
	/// The system's GPU, moving off one that stopped responding while Tern
	/// drew (to the integrated GPU, else the CPU off macOS).
	#[default]
	Auto,
	/// The high-performance GPU, even one that stopped responding before.
	Gpu,
	/// The low-power (integrated) GPU, also one that drives no display.
	Integrated,
	/// The CPU: slower, but independent of the GPU and its driver. Windows
	/// and Linux only; macOS draws as on `Auto`.
	Cpu,
}

/// The settings the window's device opens for ([`Settings::saved_gpu`]).
#[cfg(native)]
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SavedGpu {
	/// [`Settings::renderer`].
	pub renderer: Renderer,
	/// [`Settings::opengl`].
	pub opengl:   bool,
}

/// Which click opens a link (a URL or a file path in terminal output, a link
/// on a program surface). ⌘-click always does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkClick {
	/// A click on its own: a drag still selects, ⇧-click extends a
	/// selection, and programs tracking the mouse (vim, tmux) keep plain
	/// clicks.
	#[default]
	Click,
	/// ⌘-click only (Ctrl-click on PCs).
	Command,
}

/// Where a web link opens; ⌥ with the click opens it in the other.
/// `file://` links always open in Tern (a file block, ⌥: beside).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkTarget {
	/// A browser block beside the pane.
	#[default]
	Tern,
	/// A browser block for this machine's `localhost` (or the pane's host's:
	/// [`loopback::is_url`]), the default browser for any other site.
	Localhost,
	/// The default browser.
	Browser,
}

impl LinkTarget {
	/// Whether web link `url` opens in a browser block rather than the
	/// default browser.
	pub fn in_tern(self, url: &str) -> bool {
		match self {
			Self::Tern => true,
			Self::Localhost => loopback::is_url(url),
			Self::Browser => false,
		}
	}
}

/// Where the Open scrollback in editor command opens its text snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollbackTarget {
	/// An editor block on this machine.
	#[default]
	Tern,
	/// The configured external editor or the system default.
	External,
}

/// Which website data store (cookies, storage, caches) a new browser block
/// starts in ([`Settings::browser_data`], and for scripts' pages
/// [`Settings::browser_agent_data`]); its profile chip switches it after
/// (`session::webdata`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserData {
	/// The store every block shares unless it picked another.
	#[default]
	Shared,
	/// Its repository's: the nearest folder above the block's directory
	/// holding `.git`, else that directory.
	Repository,
	/// Its session's, kept after the session closes.
	Session,
	/// A profile the user made ([`Settings::browser_profiles`]), by name.
	Profile(String),
}

/// Which machine a remote host's browser blocks and inline pages reach at
/// `localhost`, `127.0.0.1` and `[::1]` ([`Settings::remote_localhost`];
/// `crate::daemon::remote`'s `origin` and `pages`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteLocalhost {
	/// The host's, where the pane's programs run (where its access policy
	/// forwards connections).
	#[default]
	Host,
	/// This machine's, where the window runs.
	ThisMachine,
}

/// When closing a block, tab, session or window asks first (`view::guard`);
/// scenarios spell it by its word (`confirm-close running`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Grammar)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmClose {
	/// Never: closing is immediate.
	#[op("never")]
	Never,
	/// When a program is busy (a command running, an agent mid-turn, an
	/// editor). Idle shells and agents between turns close at once.
	#[default]
	#[op("running")]
	RunningPrograms,
	/// Every time.
	#[op("always")]
	Always,
}

/// What a press on another session's tab does.
///
/// It applies in the vertical tab list and Mission Control. Deliberate
/// choices always switch: a double click, ⏎ in Mission Control, ↵ in the
/// list's filter, the session switcher (⌃⌘K) and inbox jumps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Grammar)]
#[serde(rename_all = "snake_case")]
pub enum CrossSessionClick {
	/// The press switches to that session and its tab.
	#[default]
	#[op("switch")]
	Switch,
	/// The current session stays: the press only points at the tab (the
	/// list's row flashes; Mission Control selects the block).
	#[op("stay")]
	Stay,
}

/// Where the key row above a touch keyboard shows
/// ([`Settings::show_key_row`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShowKeyRow {
	/// Over every pane being typed in, chats too.
	#[default]
	Always,
	/// In terminals: over a chat's composer the row takes room from the
	/// conversation, and + has New line and Escape.
	Terminals,
	/// Nowhere.
	Never,
}

/// Built-in keys above a touch keyboard. Their identities don't change
/// when their places do (including the arrows' swipe and hold actions).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowKey {
	/// Escape.
	Esc,
	/// Tab.
	Tab,
	/// Latch or lock Control.
	Ctrl,
	/// Latch Alt.
	Alt,
	/// Left, or Home on a swipe.
	Left,
	/// Down, or Page Down on a swipe.
	Down,
	/// Up, or Page Up on a swipe.
	Up,
	/// Right, or End on a swipe.
	Right,
	/// Paste from the device clipboard.
	Paste,
	/// Press Return.
	Enter,
	/// Dismiss the software keyboard.
	HideKeyboard,
}

impl RowKey {
	/// The default order, also the inventory offered in Settings.
	pub const ALL: [Self; 11] = [
		Self::Esc,
		Self::Tab,
		Self::Ctrl,
		Self::Alt,
		Self::Left,
		Self::Down,
		Self::Up,
		Self::Right,
		Self::Paste,
		Self::Enter,
		Self::HideKeyboard,
	];
}

/// Keep the first occurrence of each known key; a row without a single
/// usable key gets the defaults rather than hiding the controls.
fn key_row_lenient<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<RowKey>, D::Error> {
	let mut keys = Vec::new();
	if let Value::Array(values) = Value::deserialize(d)? {
		for value in values {
			if let Ok(key) = RowKey::deserialize(value)
				&& !keys.contains(&key)
			{
				keys.push(key);
			}
		}
	}
	if keys.is_empty() {
		keys.extend(RowKey::ALL);
	}
	Ok(keys)
}

/// Everything Tern remembers between launches; each field's `#[side]` says
/// which machine it applies on in a remote tab ([`side`]: the window's
/// unless marked).
#[settings]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
	/// The interface language (Settings › General › Language).
	#[serde(default)]
	pub language:                LanguagePref = LanguagePref::Auto,
	/// Appearance: follow the system, or always light or dark; it picks
	/// [`Settings::theme_dark`] or [`Settings::theme_light`].
	pub theme:                   ThemePref,
	/// The theme ([`crate::themes::Theme::id`]) whose dark look the dark
	/// appearance wears; `None` follows omp's own `theme.dark`.
	pub theme_dark:              Option<String>,
	/// The theme whose light look the light appearance wears; `None`
	/// follows omp's `theme.light`.
	pub theme_light:             Option<String>,
	/// The app icon shown in the Dock, taskbar, and mobile Home Screen
	/// (Settings › Appearance › App icon).
	pub app_icon:                AppIconStyle,
	/// Color adjustments applied to the window after drawing its contents.
	#[section]
	pub color_adjustments:       ColorAdjustments,
	/// An image, GIF, video or slideshow behind terminal text on desktop.
	#[section]
	pub background:              BackgroundSettings,
	/// Finishing a selection copies it.
	pub copy_on_select:          bool,
	/// Whether a middle click pastes the primary selection (Linux).
	pub middle_paste:            MiddlePaste = MiddlePaste::Desktop,
	/// What a plain right-click in a terminal does (Windows).
	pub right_click:             RightClick = RightClick::Paste,
	/// Eased mouse-wheel steps in terminals, editors and lists; off,
	/// scrolling is immediate and terminals use whole rows.
	pub smooth_scroll:           bool = true,
	/// Scrolling rubber-bands past the ends (terminal grids, file blocks,
	/// editors, lists); off, it stops dead there.
	pub overscroll:              bool = true,
	/// Two fingers swiping left or right hide or show side tabs.
	pub sidebar_swipes:          bool = true,
	/// Three fingers swiping on the trackpad open the tab peek and Mission
	/// Control, switch tabs and dismiss banners; off, Tern ignores them.
	pub three_finger_swipes:     bool = true,
	/// A pinch (trackpad or touch screen) outside a browser page or viewer
	/// changes the font size; off, Tern ignores it and ⌘+ ⌘− ⌘0 still work.
	pub pinch_zoom:              bool = true,
	/// Mouse-wheel and trackpad scroll speed, in percent of the system's
	/// ([`SCROLL_SPEED_RANGE`]): terminals and native views scroll this much
	/// for the travel the system reports.
	pub scroll_speed:            u16 = 100,
	/// The text cursor: its shape, blink, glide and effects, and where they
	/// apply.
	#[section]
	pub cursor:                  CursorSettings,
	/// The mouse pointer over terminals: the I-beam or the arrow.
	pub pointer_shape:           PointerShape,
	/// When terminals show their scrollbar: while scrolling, always or never.
	pub scrollbar:               Scrollbar,
	/// When terminals show right-to-left text in reading order.
	pub terminal_bidi:           TerminalBidi,
	/// Whether motion is reduced: following the system, always, or never.
	pub reduce_motion:           ReduceMotion = ReduceMotion::System,
	/// How hard terminals ripple when files are dropped onto them or a
	/// bell rings.
	pub ripples:                 Ripples,
	/// Closing the window's session switches it off like a CRT (off: a
	/// short fade).
	pub crt_power_off:           bool,
	/// Which click opens a link.
	pub link_click:              LinkClick,
	/// Where web links open.
	pub link_target:             LinkTarget,
	/// Whether github.com pull requests, issues and Actions runs open in a
	/// GitHub block rather than as web pages (Settings › General › Links).
	pub github_links:            bool = true,
	/// Whether a click on a link to a remote pane's `localhost` forwards its
	/// port and opens it in the default browser, wherever other web links
	/// open (Settings › Hosts › Port forwarding). The link's menu offers it either
	/// way.
	pub forward_localhost_links: bool,
	/// Which website data store new browser blocks start in (macOS and
	/// Linux; other builds keep every page in the shared one).
	pub browser_data:            BrowserData,
	/// Which website data store the pages agents and scripts open (`tern
	/// browser`'s `open` naming no `profile`) keep their data in; `None`:
	/// the agents' own store, `agent` (Settings › General › Browser).
	pub browser_agent_data:      Option<BrowserData>,
	/// The website data profiles the user made, by name (Settings › General
	/// › Browser, a browser block's profile menu): trimmed, never blank,
	/// without `:`.
	pub browser_profiles:        Vec<String>,
	/// Whether a browser block's Open in default browser also closes it
	/// (its shown tab, when it has more), Settings › General › Browser.
	pub browser_close_on_open:   bool,
	/// The proxy this machine's web pages load through
	/// (`http://user:password@host:port`, or `socks5://`), Settings ›
	/// General › Browser; `None`: as the system does. A remote host's pages
	/// load through the host whatever it says.
	pub browser_proxy:           Option<BrowserProxy>,
	/// Trackpad pinches over a browser block's page go to the page itself
	/// instead of stepping its page zoom (macOS), Settings › General ›
	/// Browser.
	pub browser_pinch_to_page:   bool,
	/// Which machine browser blocks and inline pages of a remote host's
	/// panes reach at `localhost` (Settings › Hosts › Browser blocks).
	pub remote_localhost:        RemoteLocalhost,
	/// The STUN servers that tell this machine's public address, for direct
	/// connections to and from remote hosts (Settings › Hosts › Direct
	/// connections), each `name[:port]` or an IPv4 address: `None` for the
	/// built-in ones, nobody when empty. An entry that names no server is
	/// left out, never replaced by a built-in one
	/// (`crate::daemon::remote::use_stun_servers`).
	pub stun_servers:            Option<Vec<String>>,
	/// Programs writing the clipboard and the primary selection (OSC 52,
	/// OSC 5522), kitty's `clipboard_control` `write-clipboard
	/// write-primary`. Programs never read them.
	pub clipboard_write:         Permission,
	/// Programs' OSC 8 hyperlinks, kitty's `allow_hyperlinks`: denied, the
	/// escape codes are ignored; asked, opening one confirms its URL.
	pub hyperlinks:              Permission,
	/// Programs' desktop notifications (OSC 9, 99, 777) show as toasts and
	/// inbox entries.
	pub notifications:           bool = true,
	/// The notification filter rules
	/// ([`stencil_term::NotificationFilter`]): a notification any rule
	/// matches is dropped; `all` drops every one.
	pub notification_filters:    Vec<String>,
	/// What happens to pasted text.
	#[section]
	pub paste:                   PasteSettings,
	/// When closing asks first.
	pub confirm_close:           ConfirmClose,
	/// Apply `confirm_close` to desktop Quit and closing the last window
	/// when the daemon keeps programs running (Settings › Sessions › Closing).
	pub confirm_quit:            bool = true,
	/// A session closes once it has no tabs or parked blocks left (Settings
	/// › Sessions › Closing; [`crate::session::Session::close_empty_spaces`]).
	pub close_empty_sessions:    bool = true,
	/// Window chrome.
	pub layout:                  Layout,
	/// Tiles' tab switches slide on a carousel (`view/stage.rs` `Slide`);
	/// off, tabs swap at once.
	pub tab_slide:               bool = true,
	/// The terminal's font size (px, within [`FONT_RANGE`]; Settings ›
	/// Appearance › Font): the grid, and the text drawn in its face beside
	/// it (editors, diffs, notebooks, programs' native views).
	pub font_size:               u16 = DEFAULT_FONT,
	/// The interface's font size (px, within [`FONT_RANGE`]; Settings ›
	/// Appearance › UI font): what the window's frame, blocks, sheets and
	/// popups zoom by ([`Settings::ui_size`]). `None` follows
	/// [`Settings::font_size`] until a size is set apart from it.
	pub ui_font_size:            Option<u16>,
	/// The grid's font families as typed (Settings › Appearance › Font):
	/// one name or a comma list, quotes optional; empty uses the built-in
	/// faces, which always follow as the fallback
	/// ([`crate::profile::font_family`]). A name may pick a face of a
	/// family, its style words after it (`JetBrainsMono Nerd Font Mono
	/// Light`): the grid draws in that face, its bold and italic text in the
	/// family's faces from that weight on (Bold, Light Italic).
	pub font_family:             String,
	/// The families bold text draws in, typed like
	/// [`Settings::font_family`] (Settings › Appearance › Bold font), with
	/// that setting's families and the built-in faces after them; empty
	/// draws the Font families at bold weight. Matched at bold weight:
	/// a family's nearest face draws as it is (a family whose one face is
	/// semibold or bold never gets heavier: bold is never synthesized).
	pub font_family_bold:        String,
	/// The families italic text draws in, typed like
	/// [`Settings::font_family`] (Settings › Appearance › Italic font);
	/// empty draws the Font families' italic. A family without an italic
	/// face draws its upright one as it is, not slanted.
	pub font_family_italic:      String,
	/// The families bold italic text draws in, typed like
	/// [`Settings::font_family`] (Settings › Appearance › Bold italic
	/// font), matched as [`Settings::font_family_bold`] and
	/// [`Settings::font_family_italic`] are; empty draws the Font
	/// families' bold italic (not the bold or italic font's).
	pub font_family_bold_italic: String,
	/// Whether bold text draws bold (Settings › Appearance › Bold font's
	/// switch); off, it draws as regular text, in its own color still. Each
	/// style is on its own: bold italic text has
	/// [`Settings::font_style_bold_italic`].
	pub font_style_bold:         bool = true,
	/// Whether italic text draws italic (Settings › Appearance › Italic
	/// font's switch); off, it draws as regular text.
	pub font_style_italic:       bool = true,
	/// Whether bold italic text draws bold italic (Settings › Appearance ›
	/// Bold italic font's switch); off, it draws as regular text.
	pub font_style_bold_italic:  bool = true,
	/// Whether the grid slants italic text whose font has no italic
	/// (Settings › Appearance › Synthetic italics); off, it stays upright.
	/// Bold is never synthesized.
	pub font_synthetic_style:    bool = true,
	/// The grid's text weight (within [`WEIGHT_RANGE`]); bold draws
	/// heavier ([`stencil_termview`] derives it).
	pub font_weight:             u16 = DEFAULT_WEIGHT,
	/// Added to the grid's cell width (Settings › Appearance › Cell width):
	/// whole px (`1`, `-1`) or a percentage (`"-7%"`) of the face's
	/// advance. Letters keep their size, centered in their cells. Command
	/// lenses and agent chats also use this for machine text (`--sf-ls`).
	#[serde(deserialize_with = "cell_adjust_lenient")]
	pub adjust_cell_width:       CellAdjust = CellAdjust::NONE,
	/// Added to the grid's row height (Settings › Appearance › Line height):
	/// whole px (`2`, `-1`) or a percentage (`"20%"`) of the face's own line
	/// height ([`crate::profile::GRID`]). Text stays centered in the row.
	#[serde(deserialize_with = "cell_adjust_lenient")]
	pub adjust_cell_height:      CellAdjust = CellAdjust::NONE,
	/// macOS: the grid's text thickens by
	/// [`Settings::font_thicken_strength`] (Settings › Appearance › Thicken
	/// text): CoreText's font smoothing, without a heavier face
	/// (`--tv-thicken`, set by `view::stage`). This also applies to
	/// command output, diffs and fenced code. File editors have their own
	/// [`FileSettings::font_thicken`].
	pub font_thicken:            bool,
	/// How much [`Settings::font_thicken`] thickens: 0, the lightest, to
	/// 255.
	pub font_thicken_strength:   u8 = u8::MAX,
	/// Room between the grid's text and its pane's sides (px,
	/// 0–[`MAX_PADDING`]; Settings › Appearance › Padding).
	pub padding_x:               u8 = DEFAULT_PADDING,
	/// Room between the grid's text and its pane's top and bottom (px,
	/// 0–[`MAX_PADDING`]).
	pub padding_y:               u8 = DEFAULT_PADDING,
	/// The interface's font families as typed (Settings › Appearance › UI
	/// font, `--sans`); empty uses the built-in face.
	pub ui_font:                 String,
	/// The monospace text outside the grid (code in blocks: `--mono`;
	/// editors: `--code-font`) as typed (Settings › Appearance › Code
	/// font); empty uses the built-in faces.
	pub code_font:               String,
	/// What an agent block runs, through the login shell (`omp`).
	pub agent_command:           String = String::from(DEFAULT_AGENT),
	/// The microphone this window hosts an omp's `/live` voice with, for an
	/// omp on another machine (Settings › Agents › Live voice ›
	/// Microphone): a device id (`crate::live_audio`); empty uses the
	/// system default.
	pub live_input:              String,
	/// The speaker of that voice (Settings › Agents › Live voice ›
	/// Speaker); empty uses the system default.
	pub live_output:             String,
	/// That microphone takes out what the speaker plays (Settings › Agents
	/// › Live voice › Echo cancellation).
	pub live_echo_cancellation:  bool = true,
	/// That microphone takes out steady background noise (Settings ›
	/// Agents › Live voice › Noise suppression).
	pub live_noise_suppression:  bool = true,
	/// That microphone's volume is evened out (Settings › Agents › Live
	/// voice › Auto gain).
	pub live_auto_gain:          bool = true,
	/// omp's folder as typed (Settings › Advanced › omp folder): where
	/// Tern reads omp's `config.yml` theme choice and `themes/` (`~` is the
	/// home directory); empty uses the one omp's environment selects
	/// ([`crate::themes::Source::find`]).
	pub omp_dir:                 String,
	/// Where the tab list sits.
	pub tabs:                    TabOrientation,
	/// What the side tabs are grouped by (Settings › Appearance › Group side
	/// tabs by): `view::vtabs`.
	pub tab_grouping:            TabGrouping,
	/// What each group's tabs are sorted by (Settings › Appearance › Sort side
	/// tabs): `view::vtabs`.
	pub tab_sorting:             TabSorting,
	/// The status groups folded in the side tabs
	/// ([`TabStatus::key`](crate::session::grouping::TabStatus::key)).
	pub tab_statuses_folded:     Vec<String>,
	/// Whether new windows start with their side tabs hidden until needed.
	/// Each window keeps its own visibility in [`WindowChrome`].
	pub tabs_autohide:           bool,
	/// The side tab column can be resized by dragging its right edge
	/// (Settings › Appearance › Resizable side tabs): `view::sidebar`.
	pub tabs_resizable:          bool,
	/// Custom width of the side tab column (vertical tabs or the Rail
	/// layout's left column, CSS px at the frame's zoom,
	/// [`MIN_TABS_WIDTH`]–[`MAX_TABS_WIDTH`]). `None` uses the layout's
	/// default (`236` for vertical tabs, `212` for Rail). Seeds new windows.
	pub tabs_width:              Option<u16>,
	/// A wheel or trackpad scroll over the side tabs selects the next or
	/// previous tab instead of scrolling them (Settings › Appearance ›
	/// Scroll over side tabs to switch tabs): `view::vtabs`.
	pub wheel_tabs:              bool,
	/// The side tabs count as one list: tab numbers and their shortcuts
	/// (⌘1–9) run through every session's tabs in the list's order instead
	/// of the current session's (Settings › Appearance › Number side tabs
	/// across sessions). Tabs along the top keep the current session's
	/// numbers: [`Session::numbered_tabs`](crate::session::Session).
	pub global_tab_numbers:      bool,
	/// A tab says, under its name, what its agent does: the program status
	/// message (OSC 7501 `msg`) of its most pressing pane, the step over its
	/// chat's composer while it works without one, else that state in words,
	/// while it works, waits on you, failed or finished unseen (Settings ›
	/// Appearance › Show agent activity in tabs). Side tabs and the Rail
	/// layout's tabs show it: `view::tabrow::Line`.
	pub tab_activity:            bool,
	/// What moving focus further towards the tab's edge does (Settings ›
	/// General › At the edge of a tab): stay, go on to the previous or next
	/// tab (← and → between tabs along the top, ↑ and ↓ between side tabs;
	/// the first and last tab stop it), or wrap to the opposite edge
	/// (`view::commands::focus_dir`).
	pub focus_edge:              FocusEdge,
	/// The Files pane is a neighbor of the stage's edge on its side
	/// ([`FileTreeSettings::side`]) for the focus keys: moving focus towards
	/// it from a block along that edge focuses it while it shows (Settings ›
	/// Files & Editor › Move focus into Files). Off, the focus keys stay on
	/// the blocks; moving back still leaves a focused Files pane
	/// (`view::commands::focus_dir`).
	pub focus_enters_files:      bool = true,
	/// Moving the mouse over a pane focuses the pane, without a click
	/// (Settings › General › Focus follows mouse). Implemented in
	/// `view::focus_follow`.
	pub focus_follows_mouse:     bool,
	/// Icons worn in place of programs' own on tabs, the palette's pane rows
	/// and parked cards (Settings › Appearance › Program icons), by the
	/// program's key (`codex`, `vim`: its icons' `data-program`) or its
	/// command's name (`nvim`): an icon name as plugins give one
	/// (`provider-openai`, `provider:openai`, `sparkle`). A command's name
	/// wins over a key; a plugin's `tern.chrome.program_icon` wins over both,
	/// and a session's own icon (omp's) over all
	/// ([`crate::program::chosen_icon`]).
	pub program_icons:           BTreeMap<String, String>,
	/// Linux and Windows: the system draws the title bar and window
	/// controls above the tab bar (the compositor's server-side decorations
	/// where it offers them, Windows' caption); off, the default, the tab
	/// bar is the title bar with Tern's own controls (`view::csd`).
	pub system_title_bar:        bool,
	/// macOS: the system's traffic lights sit in the tab bar, the default;
	/// off, Tern draws its own in their place (`view::csd`).
	pub system_traffic_lights:   bool = true,
	/// When panes wear their headers.
	pub pane_headers:            PaneHeaders,
	/// Which tabs show a parked pane's card (Settings › Appearance › Show
	/// parked panes).
	pub park_pile_scope:         PileScope,
	/// How far panes without focus recede under a wash (`.tn-pane.dim`,
	/// `stage.css`) while a split or a focused picture-in-picture shares the
	/// window, 0–[`MAX_DIM`] %: the share of contrast their text gives up;
	/// 0 keeps every pane at full contrast.
	pub unfocused_dim:           u8 = DEFAULT_DIM,
	/// The widget bar along the window's foot, in order ([`crate::widgets`]);
	/// none by default, and the bar shows while it holds any. While it holds
	/// the Directory widget, the pane headers drop the directory and branch.
	#[serde(deserialize_with = "crate::widgets::lenient")]
	pub widgets:                 Vec<crate::widgets::Placed>,
	/// How the widget bar sets its widgets apart: plain by default, pills,
	/// outlined or divided.
	#[serde(deserialize_with = "crate::widgets::look_lenient")]
	pub widget_look:             crate::widgets::Look,
	/// Whether new windows start with their widget bar hidden.
	pub widgets_hidden:          bool,
	/// tmux running in a pane has its status line drawn as Tern's own, in
	/// the pane headers' look (`view::tmux`).
	pub tmux_status:             bool = true,
	/// A tab's splits even out whenever a block opens in it or closes, as
	/// Even out splits does (`view::stage`); off by default, so dividers
	/// stay where they were dragged.
	pub balance_splits:          bool,
	/// Glass, clear or solid surfaces.
	pub material:                Material,
	/// How much of the terminal's background covers the desktop through
	/// glass, 0–100 %: the dark panel's alpha, the light panel's halfway
	/// to opaque, the page's in step (`view::picker::glass_alpha`) but
	/// never so clear that a desktop hides the text on it
	/// ([`crate::themes::Variant::glass_floor`]).
	pub opacity:                 u8 = DEFAULT_OPACITY,
	/// How much each pane's background covers what lies behind it through
	/// glass, 0–100 %, apart from the window's [`Self::opacity`] (the pane
	/// cards' `--tn-pane-a`, `view::picker::sync_style`); `None` follows
	/// [`Self::opacity`].
	pub pane_opacity:            Option<u8>,
	/// The blur radius behind [`Material::Clear`] (pt, 0–[`MAX_BLUR`], 0:
	/// sharp).
	pub blur:                    u8 = DEFAULT_BLUR,
	/// How much floating glass (menus, popovers, the palette, dialogs)
	/// frosts what lies behind it, 0–100 %: 0 clear, 50 regular, 100
	/// frosted; larger glass frosts up to twice as much, past frosted
	/// turning toward opaque (`--glass-frost`, `styles/themes.css`).
	pub glass_frost:             u8 = DEFAULT_GLASS_FROST,
	/// Pane cards or flush panes.
	pub density:                 Density,
	/// How far apart pane cards stand (the Tiles layout, the Islands
	/// density), px at the interface's zoom, 0–[`MAX_GAP`] (Change gaps…);
	/// `None` keeps the look's own ([`Self::gaps`]).
	pub pane_gap:                Option<u8>,
	/// How far pane cards sit inside the window's sides and foot, px at the
	/// interface's zoom, 0–[`MAX_GAP`] (Change gaps…); `None` keeps the
	/// layout's own ([`Self::gaps`]).
	pub edge_gap:                Option<u8>,
	/// Programs that speak the Tern Surface Protocol (omp) draw native
	/// surfaces; off, Tern never answers their `hello` and they paint cells.
	/// Plugin blocks and canvases, which have no cells to fall back to, keep
	/// theirs.
	pub native_surfaces:         bool = true,
	/// Recognized commands (git, ls, cargo, docker…) show their output as
	/// native blocks, the raw output one toggle away; off, they print cells.
	pub command_lenses:          bool = true,
	/// Built-in lens ids (`git.log`, `tern_lens::FAMILIES`) that stay off
	/// while [`Self::command_lenses`] is on: their commands print cells.
	pub lenses_disabled:         Vec<String>,
	/// Every shell command and its output reads as one block: a line divides
	/// it from the next, and under the pointer it shows how it ended and
	/// copies or folds. Lens blocks keep their own toolbar. Off by default.
	pub command_blocks:          bool,
	/// A finished shell command's output longer than this many lines folds
	/// to its first and last lines, and one command keeps this many lines
	/// or an eighth of the scrollback, whichever is more (default
	/// [`crate::profile::FOLD_OUTPUT_LINES`]); 0 never folds and keeps every
	/// line as printed (folds made before stay). Applies to running panes.
	pub fold_output_lines:       u32 = crate::profile::FOLD_OUTPUT_LINES,
	/// Plugins under `<config>/plugins` (`docs`) load on
	/// this machine; off, none does.
	#[side(host | viewer)]
	pub plugins:                 bool = true,
	/// Plugin ids that stay unloaded while [`Self::plugins`] is on.
	#[side(host | viewer)]
	pub plugins_disabled:        Vec<String>,
	/// The capabilities the user let each plugin UI entry reach, by
	/// `<plugin>/<entry>` (`window` for a window entry): only the names its
	/// manifest declares and this list approves are granted.
	#[side(host | viewer)]
	pub plugin_grants:           std::collections::BTreeMap<String, Vec<String>>,
	/// The shell's Tab completions show in a native popover at the cursor
	/// (the shell still decides what completes); off, the shell lists them.
	pub native_completion:       bool = true,
	/// Program composers (omp's) edit like text fields: ⇧ with the arrows
	/// or a drag selects, ⌘A/⌘C/⌘X, typing replaces the selection
	/// (`view::composer`); off, and while the program edits in Vim mode,
	/// every key is the program's.
	pub native_editing:          bool = true,
	/// The text system corrects words and suggests the next one as you type
	/// in chat composers (omp's and agent chats'), as in a messaging app; off,
	/// their field turns `spellcheck` off and keyboards type what you tap.
	/// On by default.
	pub chat_autocorrect:        bool = true,
	/// Markdown headings on surfaces: annotated at body size, or sized;
	/// `None` follows the chat style ([`Headings::of`]).
	pub surface_headings:        Option<Headings>,
	/// Whose colors Markdown headings, inline code and list bullets in chat
	/// transcripts on surfaces take: the text color or the theme's; `None`
	/// follows the chat style ([`MarkdownColors::of`]).
	pub surface_md_colors:       Option<MarkdownColors>,
	/// Edits on surfaces: inline or split (a program's explicit diff `mode`
	/// wins).
	pub surface_diffs:           DiffLayout,
	/// Columns per tab stop in code, diffs and command output on surfaces
	/// ([`TAB_WIDTH_RANGE`]).
	pub surface_tab_width:       u8 = TAB_WIDTH,
	/// Agent work (tool calls and thoughts) in chat transcripts on surfaces
	/// groups under a "Worked for …" head, one line per step, in every chat
	/// style; off, each call reads on its own. On by default.
	pub surface_fold_work:       bool = true,
	/// With [`Self::surface_fold_work`], a finished run of agent work reads
	/// as its head and its tools' icons, its steps listed on a click; off,
	/// it shows the lines of its last few steps. Off by default.
	pub surface_fold_finished:   bool,
	/// A thought in chat transcripts on surfaces reads as a "Thought for 5s"
	/// row that opens into its steps; off, its steps show in full. Off by
	/// default.
	pub surface_fold_thinking:   bool,
	/// Lines a folded thinking step shows before it is cut off
	/// ([`THOUGHT_LINES_RANGE`]). 1 by default.
	pub surface_thought_lines:   u8 = 1,
	/// Long lines of code in chat transcripts on surfaces (code blocks,
	/// Markdown fences) wrap at the block's width instead of scrolling
	/// sideways; a program's own `wrap` on a block wins. On by default.
	pub surface_wrap:            bool = true,
	/// omp's context line along the composer's top edge shows (a click
	/// opens the context panel); off, the composer draws none.
	pub context_bar:             bool = true,
	/// omp's running subagents and background jobs show as the tray's cards
	/// over the composer (the `tray` surface feature); off, Tern leaves the
	/// feature out and omp shows them as before the tray, as counts over
	/// the composer. Running sessions follow at once. On by default.
	pub agents_tray:             bool = true,
	/// The Agent Inspector: a column at the stage's right edge beside omp's
	/// chat showing its subagents and their state (`view::inspector`),
	/// while the focused pane is an omp chat with the tray and the window
	/// has room (Settings › Appearance › Programs › Agent Inspector, the
	/// palette's Show Agent Inspector). Seeds new windows; off by default.
	pub agent_inspector:         bool,
	/// omp's composer stays open while its pane is not the one being typed
	/// in; off (the default), it folds to one row.
	pub keep_composer_open:      bool,
	/// How omp's composer shows its draft: plain text or rendered Markdown.
	pub composer_text:           ComposerText,
	/// How chat transcripts on surfaces (omp's) read: Reader, Spine or
	/// Console.
	pub surface_chat:            Chat,
	/// How wide a chat's column runs: Standard, Wide
	/// or the pane's full width (Settings › Appearance › Programs › Chat width).
	pub chat_width:              ChatWidth,
	/// Which chat messages show their time without a hover or a tap: none,
	/// the last exchange's or all (Settings › Agents › Chat › Message times).
	pub message_times:           MessageTimes,
	/// How an empty Reader chat opens: an intro picked per launch, or the
	/// one named (Settings › Appearance › Programs › Welcome intro).
	pub welcome_intro:           WelcomeIntro,
	/// How omp's settings (`/settings`) open over its chat: a window, or a
	/// sheet beside it.
	pub program_settings:        ProgramSettings,
	/// The shell local blocks run as a login shell (`fish`,
	/// `/opt/homebrew/bin/nu`, `~/.local/bin/nu`), with the flags it takes
	/// ([`crate::profile::login_args`]); empty: the baked one
	/// ([`crate::profile::shell`]). A remote host's shells are its own
	/// setting's.
	#[side(host)]
	pub shell:                   String,
	/// Lines of scrollback each terminal pane keeps (default
	/// [`crate::profile::SCROLLBACK_LINES`]); older lines are dropped as new
	/// ones arrive. Changing it applies to running panes too: lowering it
	/// drops their oldest lines at once and frees them.
	///
	/// Retention: the session daemon and every window showing a pane each
	/// keep its scrollback in memory, the last few hundred lines as they
	/// are and the rest as compressed pages of 128 lines, nothing on disk
	/// but the daemon's state file, which keeps each pane's newest 2 MiB of
	/// compressed scrollback (64 MiB in all, the biggest trimmed first) to
	/// restore after a crash. Clear (⇧⌘K) and a program's `ESC [3J` drop the
	/// scrollback and its pages in the daemon and every window.
	pub scrollback_lines:        usize = crate::profile::SCROLLBACK_LINES,
	/// Where Open scrollback in editor opens a snapshot of the terminal text.
	pub scrollback_target:       ScrollbackTarget,
	/// Shells draw their prompt as a native bar in [`Self::prompt_style`]
	/// (zsh, bash, fish, nushell and PowerShell; `Imported` only where zsh runs
	/// powerlevel10k); applies to shells started afterwards.
	pub native_prompt:           bool = true,
	/// The native prompt's preset (what [`Self::prompt_parts`] start from),
	/// or the user's p10k config.
	#[serde(with = "prompt_style_serde")]
	pub prompt_style:            PromptStyle,
	/// The native prompt's parts the user picked over the preset: colors,
	/// fill, shape, frame and its line ends, gap, prompt character,
	/// separators, git, directory and clock formats, icons, a blank line
	/// before each prompt, the segments (p10k element names for the left and
	/// right sides) and whether past prompts collapse to their prompt
	/// character. Each part left out (`null`) takes the preset's; picking a
	/// preset clears them. Don't apply to "Your p10k config"; apply at once
	/// to every pane and every bar on screen.
	#[serde(deserialize_with = "prompt_parts_lenient")]
	#[section]
	pub prompt_parts:            Parts,
	/// Where new tabs start.
	pub new_tabs:                TabDir,
	/// The folder on this machine where windows, sessions and tabs start
	/// when they have no directory to inherit (`~` for home; empty: home).
	/// One that is missing or no folder starts at home.
	#[side(host)]
	pub start_folder:            String,
	/// What new tabs and splits open (⌘T, ⌘D, ⇧⌘D…): a shell, the agent
	/// command, or a chooser asking which block.
	pub new_blocks:              NewBlocks,
	/// Where blocks opened beside the focused one go (Settings › General ›
	/// Place new blocks): where the tab has room, or always right of or
	/// below it (`Session::placement`).
	pub new_splits:              SplitDir,
	/// Re-arranges a tab's remaining blocks into an even layout
	/// ([`crate::layout::Node::relayout`]) when closing, parking or moving a
	/// block out leaves fewer than this many (0: never; Settings › General ›
	/// Relayout on close).
	pub relayout_on_close:       u8,
	/// Where New agent block opens the agent.
	pub agent_placement:         AgentPlacement,
	/// What a press on another session's tab does.
	pub cross_session_click:     CrossSessionClick,
	/// This user's sessions may be served to other machines and browsers:
	/// off, `tern remote serve --user` and `tern web serve` refuse to start
	/// (one already serving keeps serving until it stops). Connecting to
	/// other machines' sessions does not read it, nor does the system
	/// service (`tern remote serve` as root, `/etc/tern/access.toml`).
	#[side(host)]
	pub share_sessions:          bool = true,
	/// Prevent automatic system sleep while a remote client is active on this host.
	#[section]
	pub remote_sleep:            RemoteSleepSettings,
	/// This machine may use Stencil's relay, to serve this user's sessions
	/// and to reach other hosts. Off, its Tern contacts neither the relay
	/// nor public STUN servers and asks the router for no port, so devices
	/// connect only over a network both are on; `tern remote serve --user`
	/// refuses a `--relay` URL, and nothing that needs the relay (a cloud
	/// machine) is made. A running service starts again to follow a change,
	/// and a running app drops its relay link. It is this machine's alone,
	/// changed only here: no other machine reads or sets it, and `tern
	/// remote serve` as root does not read it. A file that cannot be read
	/// turns it off (`crate::daemon::remote` decides).
	pub relay:                   bool = true,
	/// The session daemon shows its icon in the menu bar (macOS) or the
	/// system tray (Windows, Linux desktops with one) for as long as it
	/// runs: what its panes do, and Tern's actions without a window
	/// (`tern tray`, `crate::tray`). The daemon starts and ends that helper
	/// as this changes.
	#[side(host)]
	pub tray_icon:               bool = true,
	/// Reconnect to the saved remote hosts, disconnected ones too, when Tern
	/// starts. They stay saved either way (`daemon::remote::hosts`): off,
	/// Settings › Hosts lists them to connect by hand.
	pub reconnect_hosts:         bool = true,
	/// A remote host that cannot be reached, or whose connection drops,
	/// says so in a notice; off, only its status in the host lists does. A
	/// connection the user just asked for still says why it failed.
	pub host_notices:            bool = true,
	/// Remote hosts (`user@host:port`, as `daemon::remote::HostSpec`
	/// prints them) whose notices stay quiet while [`Self::host_notices`]
	/// is on, as for that setting off.
	pub quiet_hosts:             Vec<String>,
	/// Saved hosts (`user@host:port`) this machine keeps to itself: the
	/// rest of its saved hosts show to the devices that connect to its
	/// sessions, for them to connect to as well
	/// (`daemon::wire::Request::SharedHosts`).
	#[side(host)]
	pub private_hosts:           Vec<String>,
	/// Tern checks for new builds on its own, downloads them in the
	/// background and installs a downloaded one when it quits
	/// (`crate::update`); off, only Check for Updates asks and only Restart
	/// to Update installs. Each machine keeps its own: a remote host's
	/// updates it when a window reaches it running an older Tern
	/// (`view::hosts::update::auto`).
	#[side(host | viewer)]
	pub auto_update:             bool = true,
	/// The tools Tern manages (omp, ovnfs, ABKit: `crate::managed`) move to
	/// their newest build on their own, checked at the updater's cadence;
	/// off, Tern still manages them but only their Check for updates
	/// (Preferences › General, the palette) installs a newer one. Each
	/// machine keeps its own.
	#[side(host | viewer)]
	pub update_tools:            bool = true,
	/// The first window after an update opens What's new, the release notes
	/// since the version launched before (`crate::changelog`); off, it
	/// doesn't, and the palette's What's new still shows them.
	pub whats_new:               bool = true,
	/// A shipped Tern sends crash and freeze reports from the logs
	/// folder to build.stencil.so (`crate::crash`; Settings › Advanced ›
	/// Send crash reports); off, they stay on disk unsent.
	/// `TERN_CRASH_REPORTS=0|1` overrides it.
	#[side(host | viewer)]
	pub crash_reports:           bool = true,
	/// Tern profiles itself in short random windows while the user is
	/// active and keeps the aggregates in `perf.db` in the logs folder
	/// (`crate::background_profile`; Settings › Advanced › Background
	/// profiling), for `tern perf` to report. Off by default.
	/// `TERN_BACKGROUND_PROFILING=0|1` overrides it.
	#[side(host | viewer)]
	pub background_profiling:    bool,
	/// While background profiling is on, a digest of its report goes to this
	/// `http(s)` URL every 12 hours (`crate::background_profile::digest`;
	/// Settings › Advanced › Digest endpoint), with the token saved in the
	/// secret store. Empty, or without a token: nothing is sent.
	#[side(host | viewer)]
	pub profile_digest_url:      String,
	/// macOS: a Tern started from a disk image, App Translocation or
	/// Downloads offers to move itself to Applications (`view::relocate`);
	/// its "Don't ask again" turns this off.
	pub ask_to_move:             bool = true,
	/// macOS and Linux: at each launch Tern brings its integration with the
	/// system up to date (`crate::firstrun::integrate`): on macOS any
	/// bundle its `tern` link on the login shell's `PATH`; a packaged Tern (a
	/// baked commit) on Linux its desktop entries, icons and URL handlers and
	/// the `~/.local/bin/tern` link. Off, launches write none of them;
	/// switching it off in Settings › General › System takes them back
	/// (`tern register` and `tern unregister` still do their part). A Tern
	/// run from a package manager's store (`/nix/store`, `/gnu/store`) never
	/// writes them: its package installs its own. Windows doesn't read it:
	/// Tern registers there only when asked, and that switch shows and
	/// changes the registration itself.
	pub desktop_integration:     bool = true,
	/// How wide a program's settings sheet (omp's `/settings`) docks in
	/// its pane (px, at least [`MIN_PREFS_WIDTH`]; the pane also keeps it
	/// within its own width).
	pub prefs_width:             u16 = DEFAULT_PREFS_WIDTH,
	/// Initial Agent Inspector width in new windows (px, [`INSPECTOR_WIDTH_RANGE`]).
	pub inspector_width:         u16 = DEFAULT_INSPECTOR_WIDTH,
	/// Initial horizontal position of the parked panes' pile in new windows,
	/// as a share of the stage's width (0.5 is the middle).
	pub park_pile:               f32 = 0.5,
	/// Initial size multiplier of the parked panes' pile in new windows
	/// ([`PARK_PILE_SIZE_RANGE`]), relative to the stage's default pile size.
	pub park_pile_size:          f32 = 1.0,
	/// Shape edges are anti-aliased; off draws them hard (MSAA still
	/// smooths them).
	pub antialias:               bool = true,
	/// Every glyph lands on a whole device pixel, as in most terminals
	/// (`-stencil-text-snap: pixel` on the root, set by
	/// `view::Tern::render`); off, glyphs keep quarter-pixel positions.
	pub snap_text:               bool,
	/// Multisample anti-aliasing: shapes shaded per sample.
	pub msaa:                    Msaa,
	/// Most frames a second a window draws, rounded down to a whole share of
	/// its display's refresh (60 draws 55 on a 165 Hz display); `Display`
	/// (the default) draws on every refresh.
	pub frame_rate:              FrameRate = FrameRate::Display,
	/// Frames present on the display's refresh (vsync), the default; off
	/// presents each at once (may tear). It doesn't change how many frames
	/// are drawn ([`Settings::frame_rate`]).
	pub sync_to_display:         bool = true,
	/// Frames the GPU may queue ahead of the display (1–
	/// [`MAX_FRAMES_QUEUED`]).
	pub frames_queued:           u8 = MAX_FRAMES_QUEUED,
	/// What draws the windows, from the next start (`crate::gpu::options`).
	pub renderer:                Renderer,
	/// The windows draw with OpenGL (ES) rather than Vulkan from the next
	/// start, where both run (Settings › Advanced › Rendering on Android, for
	/// a Vulkan driver that draws wrong); Vulkan still draws when GL cannot.
	pub opengl:                  bool,
	/// File blocks: how Markdown opens, wrapping, line numbers, tabs,
	/// auto-save.
	#[section]
	pub files:                   FileSettings,
	/// Language servers (LSP): inlay hints, hover,
	/// completion, diagnostics, and custom server commands.
	#[section]
	pub lsp:                     lsp::LspSettings,
	/// The Files pane (the file tree): shown, width, what it lists.
	#[section]
	pub file_tree:               FileTreeSettings,
	/// Git blocks: identity, signing, fetching, the AI, the graph and diff
	/// views (Settings › Git).
	#[section]
	pub git:                     stencil_git::settings::GitSettings,
	/// Send to cloud's preferences (Settings › Hosts › Cloud).
	#[cfg(desktop)]
	#[section]
	pub cloud:                   cloud::CloudSettings,
	/// SQLite blocks: their preferences and the recent databases
	/// (Settings › Databases).
	#[section]
	pub sqlite:                  sqlite::SqliteSettings,
	/// Disassembler blocks: binary analysis backends, store, and view defaults
	/// (Settings › Disassembler).
	#[section]
	pub disasm:                  disasm::DisasmSettings,
	/// Notebook blocks: the kernel, running, editing, outputs and saving
	/// (Settings › Notebooks).
	#[section]
	pub notebook:                notebook::NotebookSettings,
	/// Carly, the assistant: her model, voice and heartbeat (Settings ›
	/// Carly).
	#[section]
	pub carly:                   carly::CarlySettings,
	/// Pane hibernation: when idle panes' processes stop to free memory and
	/// how they wake (Settings › Agents).
	#[section]
	pub hibernate:               HibernateSettings,
	/// ACP agents: typed agent commands opening as ACP chats and your own
	/// agents (Settings › Agents).
	#[section]
	pub agents:                  agents::AgentSettings,
	/// A phone: the push gateway it registers with, so the hosts it is
	/// connected to can notify it while Tern is closed (`crate::push`).
	/// `None`: Tern's own, `https://push.stencil.so`; set for a gateway you
	/// host yourself, `https://`, or `http://` for one on `127.0.0.1` or
	/// `localhost` (a test's). The phone's own: it hands the gateway to
	/// each host with its grant.
	pub push_gateway:            Option<String>,
	/// Keys bound over the defaults, by shortcut (`ctrl+a`): each replaces
	/// every default binding of its keys (`view::keymap` names the
	/// actions). Edited in `settings.json` or on the Keyboard page.
	pub keybinds:                BTreeMap<String, Binding>,
	/// The preset the defaults come from, under [`Settings::keybinds`].
	pub keymap:                  KeymapPreset,
	/// The key [`KeymapPreset::Tmux`]'s bindings follow, spelled like a
	/// `keybinds` key (`ctrl+a`), as tmux's `prefix` option.
	pub keymap_prefix:           String = String::from(DEFAULT_PREFIX),
	/// macOS: Ctrl and ⌘ are swapped system-wide (Karabiner, Modifier
	/// Keys), so Tern reads them back as on PCs ([`Keyboard::Swapped`]):
	/// Ctrl chords reach programs, Ctrl+Shift chords are Tern's, `keybinds`
	/// name the physical keys and text fields and editors take Windows' and
	/// Linux's editing keys (Ctrl+← a word left, Home to the line's start).
	/// Shortcuts still show in macOS's glyphs, the Ctrl key as ⌘, as macOS
	/// reports and draws it. Off by default.
	pub swap_ctrl_cmd:           bool,
	/// Which Option keys send Alt on macOS.
	pub option_as_alt:           OptionKey,
	/// macOS: the right Option key acts as Control, overriding
	/// [`Settings::option_as_alt`] for that key. The left Option is unchanged.
	/// Off by default.
	pub right_option_as_ctrl:    bool,
	/// Input methods (IME: Japanese, Chinese, Korean…) compose in terminal
	/// panes, programs' composers included; off, keys there type what the
	/// keyboard layout has on them (on macOS the last Roman layout, such as
	/// ABC, takes over while a pane has focus). On Android, off makes the
	/// software keyboard type each key at once, as terminals read keys,
	/// instead of holding a word back until it is finished. On by default,
	/// except on Android ([`TERMINAL_IME`]).
	pub terminal_ime:            bool = TERMINAL_IME,
	/// Android's keyboard suggests, corrects and swipes words where a coding
	/// agent (Claude Code, Codex…) runs in a terminal pane, where some hold a
	/// word back until it is finished, whatever [`Self::terminal_ime`] says.
	/// Shells, editors, other programs and password prompts keep typing each
	/// key at once ([`crate::program::Program::prompts_in_prose`]). Off by
	/// default.
	pub agent_suggestions:       bool,
	/// The same for file blocks' editors (code, text and Markdown).
	pub editor_ime:              bool = true,
	/// Where the key row above this device's software keyboard shows, keys of
	/// your own ([`Settings::extra_keys`]) included.
	pub show_key_row:            ShowKeyRow,
	/// Built-in keys above this device's software keyboard, left to right.
	#[serde(deserialize_with = "key_row_lenient")]
	pub key_row:                 Vec<RowKey> = RowKey::ALL.to_vec(),
	/// Keys of your own on the phone's key row, a cap each, spelled like a
	/// `keybinds` key: a chord (`ctrl+alt+delete`) or a sequence pressed in
	/// turn (`ctrl+b>%`). Empty (the default): the row's own keys alone.
	pub extra_keys:              Vec<String>,
	/// A system-wide key that brings Tern to the front from any app, or
	/// hides it when it is in front (`alt+space`), spelled like a
	/// `keybinds` key; empty (the default) for none. macOS and Windows
	/// (`view::windows`).
	pub global_hotkey:           String,
	/// A system-wide key that shows the quick terminal, a Tern window of its
	/// own over whatever app is in front, or hides it while it has focus
	/// (`ctrl+grave`), spelled like a `keybinds` key; empty (the default) for
	/// none. macOS and Windows; anywhere, `tern quick` does the same
	/// (`view::quick`).
	pub quick_hotkey:            String,
	/// How the quick terminal looks ([`QuickStyle`]).
	pub quick_style:             QuickStyle,
	/// How much lower than its place under the menu bar the quick terminal
	/// opens as Drop (points, at most [`MAX_QUICK_DROP_OFFSET`]), clear of a
	/// bar of your own there. 0 by default.
	pub quick_drop_offset:       u16,
	/// The width Summon's card was dragged to (points); `None` (the default):
	/// a share of the screen's (`view::quick`).
	pub quick_summon_width:      Option<u16>,
	/// The height Summon's card was dragged to (points); `None` (the
	/// default): it is as tall as what it shows (`view::quick`).
	pub quick_summon_height:     Option<u16>,
	/// The quick terminal hides when another app or window takes the focus
	/// from it. On by default.
	pub quick_autohide:          bool = true,
	/// macOS: Secure Keyboard Entry turns on while the focused pane waits
	/// for a password (its program reads a line without echoing it), so
	/// other apps can't read the keys typed into it. On by default.
	pub auto_secure_input:       bool = true,
	/// macOS: Secure Keyboard Entry stays on whenever a Tern window is
	/// focused, as Terminal.app's menu item of that name. Off by default.
	pub secure_keyboard_entry:   bool,
	/// A lock badge on the focused pane shows while Secure Keyboard Entry
	/// is on.
	pub secure_input_indication: bool = true,
	/// Clawdi, the desktop pet that reacts to typing and keeps track of
	/// Claude Code and omp sessions, sits on the desktop while Tern runs
	/// (`view::clawdi`; the palette's Desktop pet). Off by default.
	pub clawdi:                  bool,
}

/// The vertical tab column's default width (CSS px at the frame's zoom;
/// `--vt-w` in `tabs.css`).
pub const DEFAULT_TABS_WIDTH: u16 = 236;

/// The narrowest side tab column (CSS px at the frame's zoom): fits
/// Studio's and Rail's column headers with an account avatar and Rail's
/// default two-line tab column without clipping.
pub const MIN_TABS_WIDTH: u16 = 212;

/// The widest side tab column (CSS px at the frame's zoom; the view also
/// keeps it within 45% of the window).
pub const MAX_TABS_WIDTH: u16 = 560;

/// The Files pane's default width (px).
pub const DEFAULT_TREE_WIDTH: u16 = 256;

/// The narrowest Files pane (px).
pub const MIN_TREE_WIDTH: u16 = 180;

/// The widest Files pane (px; the view also keeps it within 45% of the
/// window).
pub const MAX_TREE_WIDTH: u16 = 560;

/// Bounds a saved Files width independently of the current window size.
pub(crate) fn clamp_files_width(width: u16) -> u16 {
	width.clamp(MIN_TREE_WIDTH, MAX_TREE_WIDTH)
}

/// What the Files pane sorts each folder's entries by
/// ([`FileTreeSettings::sort`]); folders always come first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilesSort {
	/// Names, naturally (`file2` before `file10`).
	#[default]
	Name,
	/// When each entry last changed.
	Modified,
	/// When each entry was made (where the file system records it).
	Created,
	/// The order the user dragged them into, kept per folder
	/// (`filetree::persist`); entries never placed follow by name.
	Manual,
}

impl FilesSort {
	/// The tree model's key.
	pub const fn by(self) -> stencil_files::sort::By {
		use stencil_files::sort::By;
		match self {
			Self::Name => By::Name,
			Self::Modified => By::Modified,
			Self::Created => By::Created,
			Self::Manual => By::Manual,
		}
	}
}

/// The side of the panes the Files pane stands on ([`FileTreeSettings::side`]).
///
/// Scenarios spell it by its word (`files side right`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Grammar)]
#[serde(rename_all = "snake_case")]
pub enum FilesSide {
	/// Left of the panes, right of side tabs.
	#[default]
	#[op("left")]
	Left,
	/// At the window's right edge, beyond the Agent Inspector.
	#[op("right")]
	Right,
}

impl FilesSide {
	/// The direction the pane lies in from the panes.
	pub const fn dir(self) -> Dir {
		match self {
			Self::Left => Dir::Left,
			Self::Right => Dir::Right,
		}
	}
}

/// How a window lays out its Files pane, kept in its [`WindowChrome`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilesLayout {
	/// The pane shows.
	pub open:       bool,
	/// Default for unresized tabs (px, [`MIN_TREE_WIDTH`]–[`MAX_TREE_WIDTH`]).
	pub width:      u16,
	/// What each folder's entries sort by.
	pub sort:       FilesSort,
	/// Z, newest or last first (no effect on [`FilesSort::Manual`]).
	pub descending: bool,
}

impl Default for FilesLayout {
	fn default() -> Self {
		FileTreeSettings::default().layout()
	}
}

/// Per-window chrome kept in the window's saved structure.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowChrome {
	/// Visibility, width and sorting of the Files pane.
	pub files:           FilesLayout,
	/// Selected Files pane tab, if the window picked one.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub files_tab:       Option<crate::filetree::FilesTab>,
	/// Folded sections in the refs sidebar.
	pub refs_folded:     Vec<String>,
	/// Side tabs hide until needed.
	pub sidebar_hidden:  bool,
	/// Custom side tab column width, in CSS pixels.
	pub tabs_width:      Option<u16>,
	/// The widget bar is hidden.
	pub widgets_hidden:  bool,
	/// The Agent Inspector shows when there is room.
	pub agent_inspector: bool,
	/// Agent Inspector width in CSS pixels.
	pub inspector_width: u16,
	/// Horizontal position of the parked panes' pile as a share of stage width.
	pub park_pile:       f32,
	/// Size multiplier of the parked panes' pile.
	pub park_pile_size:  f32,
}

impl Default for WindowChrome {
	fn default() -> Self {
		Self {
			files:           FilesLayout::default(),
			files_tab:       None,
			refs_folded:     Vec::new(),
			sidebar_hidden:  false,
			tabs_width:      None,
			widgets_hidden:  false,
			agent_inspector: false,
			inspector_width: DEFAULT_INSPECTOR_WIDTH,
			park_pile:       0.5,
			park_pile_size:  1.0,
		}
	}
}

impl WindowChrome {
	/// Keeps dimensions and pile placement within their supported ranges.
	pub fn clamp(&mut self) {
		clamp_chrome(
			&mut self.files.width,
			&mut self.tabs_width,
			&mut self.inspector_width,
			&mut self.park_pile,
			&mut self.park_pile_size,
		);
	}

	/// Copies only the fields changed from `old` to `new`, and reports a change.
	pub fn apply_diff(&mut self, old: &Self, new: &Self) -> bool {
		let mut changed = false;
		macro_rules! apply {
			($($field:ident $(.$leaf:ident)?),+ $(,)?) => {
				$(
					if old.$field $(.$leaf)? != new.$field $(.$leaf)?
						&& self.$field $(.$leaf)? != new.$field $(.$leaf)?
					{
						self.$field $(.$leaf)?.clone_from(&new.$field $(.$leaf)?);
						changed = true;
					}
				)+
			};
		}
		apply!(
			files.open,
			files.width,
			files.sort,
			files.descending,
			files_tab,
			refs_folded,
			sidebar_hidden,
			tabs_width,
			widgets_hidden,
			agent_inspector,
			inspector_width,
			park_pile,
			park_pile_size,
		);
		changed
	}
}

fn clamp_chrome(
	files_width: &mut u16,
	tabs_width: &mut Option<u16>,
	inspector_width: &mut u16,
	park_pile: &mut f32,
	park_pile_size: &mut f32,
) {
	*files_width = clamp_files_width(*files_width);
	*tabs_width = tabs_width.map(|px| px.clamp(MIN_TABS_WIDTH, MAX_TABS_WIDTH));
	*inspector_width = (*inspector_width).clamp(INSPECTOR_WIDTH_RANGE.0, INSPECTOR_WIDTH_RANGE.1);
	*park_pile = if park_pile.is_finite() {
		(*park_pile).clamp(0.0, 1.0)
	} else {
		0.5
	};
	*park_pile_size = if park_pile_size.is_finite() {
		(*park_pile_size).clamp(PARK_PILE_SIZE_RANGE.0, PARK_PILE_SIZE_RANGE.1)
	} else {
		1.0
	};
}

impl FileTreeSettings {
	/// What a new window's Files pane starts with.
	pub const fn layout(&self) -> FilesLayout {
		let Self { open, width, sort, descending, .. } = *self;
		FilesLayout { open, width, sort, descending }
	}

	/// New windows' Files panes start as `layout`.
	pub const fn set_layout(&mut self, layout: FilesLayout) {
		let FilesLayout { open, width, sort, descending } = layout;
		self.open = open;
		self.width = width;
		self.sort = sort;
		self.descending = descending;
	}
}

/// The Files pane (`view::files`): its side, what it lists, and the
/// [`FilesLayout`] a new window starts with, that of the window whose own
/// changed last.
#[settings]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileTreeSettings {
	/// A new window shows the pane.
	pub open:           bool,
	/// Its width in a new window (px, [`MIN_TREE_WIDTH`]–[`MAX_TREE_WIDTH`]).
	pub width:          u16 = DEFAULT_TREE_WIDTH,
	/// The side of the panes it stands on.
	pub side:           FilesSide = FilesSide::Left,
	/// Dotfiles show (⇧⌘.).
	pub hidden:         bool = true,
	/// Git-ignored entries show, dimmed.
	pub ignored:        bool = true,
	/// Names or root-relative globs to hide from the Files pane.
	pub exclude:        Vec<String>,
	/// The filter searches inside ignored folders.
	pub search_ignored: bool,
	/// Chains of single-folder folders show as one row.
	pub compact:        bool = true,
	/// What each folder's entries sort by in a new window.
	pub sort:           FilesSort = FilesSort::Name,
	/// A new window sorts Z, newest or last first (no effect on
	/// [`FilesSort::Manual`]).
	pub descending:     bool,
	/// The tree reveals the active editor block's file.
	pub reveal:         bool = true,
	/// A single click glimpses a file (`session::glimpse`); off, it only
	/// selects it, and a double click or Space glimpses it.
	pub preview_click:  bool = true,
	/// In a git checkout the views (Files, Changes, Branches & tags) show as
	/// one-click tabs in the title bar over the pane, or with Side tabs or
	/// the pane on the right in the pane's header, where there is room
	/// (`view::files::band`); without room, or off, they drop out of the
	/// header's title.
	pub view_tabs:      bool = true,
}

/// Code line height range, in percent of the font size.
pub const CODE_LINE_HEIGHT: (u16, u16) = (110, 200);

/// How file blocks open and show text (the Files preferences page).
#[settings]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileSettings {
	/// Starting view for new Files blocks; existing blocks keep their view.
	pub default_block_view:       crate::session::explorer::ViewMode,
	/// Text size in file editors and previews (px), independent of the terminal.
	pub font_size:                u16 = DEFAULT_FONT,
	/// Code line height as a percentage of the editor font size.
	pub line_height:              u16 = 150,
	/// macOS font smoothing strength for file editors (0 disables thickening).
	pub font_thicken:             u8 = 105,
	/// Markdown opens as an editorial document (else as highlighted source).
	pub markdown_rendered:        bool = true,
	/// Allow edits in rendered Markdown files. Notes, drafts and Source are unaffected.
	pub markdown_editing:         bool = true,
	/// Auto-convert math delimiters while typing in the Markdown editor.
	pub math_input:               bool = true,
	/// Typing a closing `$…$` converts it to inline math.
	pub math_single_dollar:       bool,
	/// Typing a closing `$$…$$` converts it to math.
	pub math_double_dollar:       bool = true,
	/// Typing a closing `\(…\)` converts it to inline math.
	pub math_backslash_parens:    bool,
	/// Typing a closing `\[…\]` converts it to math.
	pub math_backslash_brackets:  bool,
	/// A standalone `$$…$$` or `\[…\]` typed as a block becomes display math.
	pub math_standalone_display:  bool,
	/// Code wraps long lines.
	// A phone reads code wrapped, and saves on its own: it has no
	// ⌘S (the phone's file page).
	pub wrap_code:                bool = PHONE,
	/// Prose (Markdown, plain text) wraps long lines.
	pub wrap_prose:               bool = true,
	/// Display inset for soft-wrapped rows (`none`, `same`, `indent`).
	pub wrap_indent:              WrapIndentSetting = WrapIndentSetting::Indent,
	/// The code view shows line numbers (legacy toggle; synced with
	/// [`Self::line_number_mode`]).
	pub line_numbers:             bool = true,
	/// Line number display mode (`off`, `absolute`, `relative`, `hybrid`).
	pub line_number_mode:         LineNumberSetting = LineNumberSetting::Absolute,
	/// The code view pins enclosing AST scope headers at the top while
	/// scrolling.
	pub sticky_scroll:            bool = true,
	/// Cells per tab stop, unless `.editorconfig` or per-language settings
	/// say otherwise.
	pub tab_width:                u8 = 4,
	/// Programming font ligatures (`->`, `=>`, `!=`, `===`, …) when the font
	/// supports them.
	pub font_ligatures:           bool = true,
	/// GPU-painted code minimap beside the scrollbar rail.
	pub minimap:                  bool,
	/// Vertical column rulers / wrap guides (e.g. `[80]` or `[100]`).
	pub rulers:                   Vec<u32>,
	/// Whitespace rendering mode (`none`, `selection`, `boundary`, `trailing`,
	/// `all`).
	pub render_whitespace:        WhitespaceSetting = WhitespaceSetting::Selection,
	/// How file editors show git changes: `full` in the text with the old
	/// lines, `gutter` as gutter markers alone, `off` not at all. Git views
	/// always show the full diff.
	pub git_changes:              GitChangesSetting = GitChangesSetting::Full,
	/// Toggling Git changes in the editor turns them off rather than to
	/// gutter only: the quieter of the two last used.
	pub git_changes_toggle_off:   bool,
	/// Show inline git blame at the end of the primary caret's line.
	pub git_blame_inline:         bool,
	/// Show the age-tinted git blame lane in the gutter.
	pub git_blame_gutter:         bool,
	/// Per-language setting overrides keyed by language name or file extension.
	pub languages:                BTreeMap<String, LanguageSettings>,
	/// Saving without ⌘S.
	pub auto_save:                AutoSave = if PHONE {
		AutoSave::AfterDelay(1000)
	} else {
		AutoSave::Off
	},
	/// Where images pasted into Markdown are saved, relative to the
	/// document (empty: beside it).
	pub attachments:              String,
	/// Data files (JSON, TOML, YAML, manifests, lockfiles, justfiles, ignore
	/// and attributes files) open in their structured views; off, as plain
	/// text. Binary data keeps its outline either way.
	pub structured:               bool = true,
	/// Data files look up package versions (npm, crates.io) and JSON
	/// Schemas (declared ones, the `SchemaStore` catalog) online.
	pub online:                   bool = true,
	/// Run the language formatter before saving a file block (`⌘S`).
	pub format_on_save:           bool,
	/// Per-language formatter command overrides (language id or file extension
	/// mapped to a command line; `{path}` expands to the file path).
	pub formatters:               std::collections::BTreeMap<String, String>,
	/// Ghost-text AI edit predictions after a typing pause in code views.
	pub edit_predictions:         bool,
	/// Custom FIM / OpenAI-compatible / Ollama endpoint URL for edit
	/// predictions and inline AI (empty: auto-resolve via omp / API keys).
	pub edit_prediction_endpoint: String,
	/// Optional model name override for edit predictions (empty: provider
	/// default / Carly's `@smol`).
	pub edit_prediction_model:    String,
	/// Vim modal editing in file code views.
	pub vim_mode:                 bool,
	/// Import supported mappings and options from a local file in Vim mode.
	pub use_vimrc:                bool,
	/// Absolute or home-relative path; empty uses `~/.vimrc` (`~/_vimrc` on Windows).
	pub vimrc_path:               String,
}

/// Whether this build is the phone client (iOS, Android): its file
/// defaults read and save as a phone wants.
const PHONE: bool = cfg!(not(hosts));

/// The auto-save delay choosing "After a delay" starts with (ms).
pub const AUTO_SAVE_MS: u32 = 1_000;

/// When file blocks save on their own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoSave {
	/// Only ⌘S (hot exit keeps unsaved work across quits).
	#[default]
	Off,
	/// This many ms after typing stops.
	AfterDelay(u32),
	/// When the block loses focus.
	OnFocusChange,
}

impl Settings {
	/// Seeds the chrome for a new window.
	pub fn window_chrome(&self) -> WindowChrome {
		let mut chrome = WindowChrome {
			files:           self.file_tree.layout(),
			files_tab:       None,
			refs_folded:     self.git.sidebar_folded.clone(),
			sidebar_hidden:  self.tabs_autohide,
			tabs_width:      self.tabs_width,
			widgets_hidden:  self.widgets_hidden,
			agent_inspector: self.agent_inspector,
			inspector_width: self.inspector_width,
			park_pile:       self.park_pile,
			park_pile_size:  self.park_pile_size,
		};
		chrome.clamp();
		chrome
	}

	/// Updates new-window defaults from `chrome`, without saving its selected
	/// tab.
	pub fn set_window_chrome(&mut self, chrome: &WindowChrome) -> bool {
		let mut files = chrome.files;
		let mut tabs_width = chrome.tabs_width;
		let mut inspector_width = chrome.inspector_width;
		let mut park_pile = chrome.park_pile;
		let mut park_pile_size = chrome.park_pile_size;
		clamp_chrome(
			&mut files.width,
			&mut tabs_width,
			&mut inspector_width,
			&mut park_pile,
			&mut park_pile_size,
		);

		let changed = self.file_tree.layout() != files
			|| self.git.sidebar_folded != chrome.refs_folded
			|| self.tabs_autohide != chrome.sidebar_hidden
			|| self.tabs_width != tabs_width
			|| self.widgets_hidden != chrome.widgets_hidden
			|| self.agent_inspector != chrome.agent_inspector
			|| self.inspector_width != inspector_width
			|| self.park_pile != park_pile
			|| self.park_pile_size != park_pile_size;
		if changed {
			self.file_tree.set_layout(files);
			if self.git.sidebar_folded != chrome.refs_folded {
				self.git.sidebar_folded.clone_from(&chrome.refs_folded);
			}
			self.tabs_autohide = chrome.sidebar_hidden;
			self.tabs_width = tabs_width;
			self.widgets_hidden = chrome.widgets_hidden;
			self.agent_inspector = chrome.agent_inspector;
			self.inspector_width = inspector_width;
			self.park_pile = park_pile;
			self.park_pile_size = park_pile_size;
		}
		changed
	}

	/// Whose conventions keys are read by: this host's, or
	/// [`Keyboard::Swapped`] with [`Settings::swap_ctrl_cmd`] on macOS.
	pub const fn keyboard(&self) -> Keyboard {
		Keyboard::HOST.swapped(self.swap_ctrl_cmd)
	}

	/// The grid's padding across and down (px): [`Settings::padding_x`] and
	/// [`Settings::padding_y`].
	pub fn padding(&self) -> Size {
		Size::new(f32::from(self.padding_x), f32::from(self.padding_y))
	}

	/// The pane cards' gaps under `layout` (`None`: the phone shell's):
	/// [`Settings::pane_gap`] and [`Settings::edge_gap`], else the look's own.
	/// Tiles' compact cards stand 6 px apart, islands 8; Tiles' cards sit on
	/// the window's 1 px edge, islands one pane gap inside it.
	pub fn gaps(&self, layout: Option<Layout>) -> Gaps {
		let pane = self.pane_gap.unwrap_or(match self.density {
			Density::Compact => 6,
			Density::Islands => 8,
		});
		let edge = self.edge_gap.unwrap_or(if layout == Some(Layout::Tiles) {
			1
		} else {
			pane
		});
		Gaps { pane, edge }
	}

	/// The interface's font size (px): [`Settings::ui_font_size`], else the
	/// terminal's.
	pub fn ui_size(&self) -> u16 {
		self.ui_font_size.unwrap_or(self.font_size)
	}

	/// Sets the terminal's font size alone (Settings › Appearance › Font),
	/// clamped: an interface that followed it keeps the size it had.
	pub fn set_font_size(&mut self, px: u16) {
		self.ui_font_size.get_or_insert(self.font_size);
		self.font_size = px.clamp(FONT_RANGE.0, FONT_RANGE.1);
	}

	/// Zooms the text to terminal size `px` (⌘+ ⌘−, pinches), moving the
	/// interface's size by as much. The move stops where either size meets
	/// [`FONT_RANGE`], so the gap set between them holds.
	pub fn zoom_font(&mut self, px: u16) {
		let (min, max) = (i32::from(FONT_RANGE.0), i32::from(FONT_RANGE.1));
		let (font, ui) = (i32::from(self.font_size), i32::from(self.ui_size()));
		let by = (i32::from(px) - font)
			.min(max - font.max(ui))
			.max(min - font.min(ui));
		let by = i16::try_from(by).unwrap_or(0);
		self.font_size = self.font_size.saturating_add_signed(by);
		self.ui_font_size = self.ui_font_size.map(|ui| ui.saturating_add_signed(by));
	}

	/// Both font sizes back to [`DEFAULT_FONT`], the interface following the
	/// terminal's again (⌘0).
	pub const fn reset_font(&mut self) {
		self.font_size = DEFAULT_FONT;
		self.ui_font_size = None;
	}

	/// The heading style in effect: the user's pick, else the chat style's.
	pub fn headings(&self) -> Headings {
		self
			.surface_headings
			.unwrap_or_else(|| Headings::of(self.surface_chat))
	}

	/// The Markdown colors in effect: the user's pick, else the chat style's.
	pub fn md_colors(&self) -> MarkdownColors {
		self
			.surface_md_colors
			.unwrap_or_else(|| MarkdownColors::of(self.surface_chat))
	}

	/// How the window draws and presents (the Rendering settings).
	pub fn render_options(&self) -> RenderOptions {
		RenderOptions {
			antialias: self.antialias,
			msaa: self.msaa.samples(),
			max_fps: self.frame_rate.max_fps(),
			vsync: self.sync_to_display,
			frame_latency: u32::from(self.frames_queued),
			..RenderOptions::default()
		}
	}

	/// The saved settings, or the defaults; waits for this process's queued
	/// saves first.
	#[cfg(native)]
	pub fn load() -> Self {
		flush();
		config_dir().map_or_default(|dir| Self::load_from(&dir))
	}

	/// The saved interface language, or system default, for native CLI startup.
	#[cfg(native)]
	pub fn saved_language() -> LanguagePref {
		#[derive(Default, Deserialize)]
		#[serde(default)]
		struct Saved {
			language: LanguagePref,
		}
		saved::<Saved>().language
	}

	/// The saved settings the window's device opens for, or their defaults:
	/// read while the app boots, before its device opens, without building
	/// every setting.
	#[cfg(native)]
	pub fn saved_gpu() -> SavedGpu {
		saved()
	}

	/// The saved [`Settings::crash_reports`] alone, or the default: what a
	/// crash report sender reads (`tern crash-report send` has no window),
	/// without building every setting.
	#[cfg(native)]
	pub fn saved_crash_reports() -> bool {
		/// The one field read of `settings.json`.
		#[derive(Deserialize)]
		#[serde(default)]
		struct Saved {
			/// [`Settings::crash_reports`].
			crash_reports: bool,
		}
		impl Default for Saved {
			/// On, as in [`Settings::default`].
			fn default() -> Self {
				Self { crash_reports: true }
			}
		}
		saved::<Saved>().crash_reports
	}

	/// The saved [`Settings::background_profiling`] alone, or the default:
	/// what `tern perf` reads to explain an empty report.
	#[cfg(native)]
	pub fn saved_background_profiling() -> bool {
		/// The one field read of `settings.json`.
		#[derive(Deserialize, Default)]
		#[serde(default)]
		struct Saved {
			/// [`Settings::background_profiling`].
			background_profiling: bool,
		}
		saved::<Saved>().background_profiling
	}

	/// Tray and host sleep policies, re-read by the desktop daemon when the file
	/// changes.
	#[cfg(desktop)]
	pub(crate) fn saved_host_policies() -> (bool, RemoteSleepSettings) {
		let mut fields = saved::<Map<String, Value>>();
		let tray = fields
			.get("tray_icon")
			.and_then(Value::as_bool)
			.unwrap_or(true);
		let sleep = fields
			.remove("remote_sleep")
			.and_then(|value| serde_json::from_value(value).ok())
			.unwrap_or_default();
		(tray, sleep)
	}

	/// Reads a pane's first-run answers without waiting for queued window
	/// saves.
	#[cfg(desktop)]
	pub(crate) fn saved_acp_answers() -> AcpAnswers {
		#[derive(Default, Deserialize)]
		#[serde(default)]
		struct Saved {
			agents: AcpAnswers,
		}

		saved::<Saved>().agents
	}

	/// The saved [`Settings::share_sessions`] alone, or the default: what
	/// the tray's Share Sessions row checks each time the file changes,
	/// without building every setting.
	#[cfg(native)]
	pub fn saved_share_sessions() -> bool {
		/// The one field read of `settings.json`.
		#[derive(Deserialize)]
		#[serde(default)]
		struct Saved {
			/// [`Settings::share_sessions`].
			share_sessions: bool,
		}
		impl Default for Saved {
			/// On, as in [`Settings::default`].
			fn default() -> Self {
				Self { share_sessions: true }
			}
		}
		saved::<Saved>().share_sessions
	}

	/// The [`Settings::relay`] the settings in `dir` give, as
	/// [`Self::load_from`] loads it: what every dial and the running service
	/// ask again and again, without building every setting.
	#[cfg(native)]
	pub fn saved_relay_in(dir: &Path) -> bool {
		let path = dir.join(FILE);
		relay_in(&path, &std::fs::read(&path))
	}

	/// The settings the page's local storage keeps, or the defaults.
	#[cfg(wasm)]
	pub fn load() -> Self {
		let text = local_storage().and_then(|storage| storage.get_item(FILE).ok().flatten());
		Self::parse(text.unwrap_or_default().as_bytes())
	}

	/// The settings saved in `dir`, or the defaults; out-of-range values are
	/// clamped.
	pub fn load_from(dir: &Path) -> Self {
		let _span = tracing::debug_span!("settings_load", path = %dir.display()).entered();
		let path = dir.join(FILE);
		let read = std::fs::read(&path);
		let relay = relay_in(&path, &read);
		let text = read.unwrap_or_else(|error| {
			if error.kind() != io::ErrorKind::NotFound {
				tracing::warn!(path = %path.display(), error = %error, "cannot read settings");
			}
			Vec::new()
		});
		#[cfg(native)]
		let settings = {
			let mut values = Self::values(&text);
			if let Err(error) = ui_state::restore(dir, &mut values) {
				tracing::warn!(path = %path.display(), %error, "cannot restore or migrate UI state");
			}
			Self::from_values(values)
		};
		#[cfg(wasm)]
		let settings = Self::parse(&text);
		let settings = Self { relay, ..settings };
		tracing::info!(path = %path.display(), "settings loaded");
		settings
	}

	#[cfg(any(test, wasm))]
	fn parse(text: &[u8]) -> Self {
		Self::from_values(Self::values(text))
	}

	fn values(text: &[u8]) -> Map<String, Value> {
		if text.is_empty() {
			return Map::new();
		}
		serde_json::from_slice(text).unwrap_or_else(|error| {
			tracing::warn!(%error, "cannot parse settings; using defaults");
			Map::new()
		})
	}

	/// Apply migrations and bounds to restored state and preferences together.
	fn from_values(values: Map<String, Value>) -> Self {
		let json = Value::Object(values);
		let values = json.as_object().expect("settings object");
		let mut settings = Self::deserialize(&json).unwrap_or_else(|_| {
			// One unreadable value (a misspelled enum word) leaves just
			// that setting at its default, not the whole file.
			serde_json::from_value(Value::Object(Self::readable(values.clone(), &[]))).unwrap_or_else(
				|error| {
					tracing::warn!(%error, "cannot read settings; using defaults");
					Self::default()
				},
			)
		});
		settings.migrate(values);
		settings.clamp();
		settings
	}

	/// Carries retired settings over to their successors in a file without
	/// them: `"status_bar": true` loads the widgets the status line showed,
	/// `"dim_unfocused": false` an [`Self::unfocused_dim`] of 0,
	/// `"bell_ripple": true` [`Ripples::Full`]; the omp look names
	/// [`Self::theme_dark`] and [`Self::theme_light`] kept (`dark-nord`) as
	/// the ids of their themes (`nord`, [`crate::themes::id_of`]).
	fn migrate(&mut self, values: &Map<String, Value>) {
		for slot in [&mut self.theme_dark, &mut self.theme_light] {
			if let Some(name) = slot.as_mut() {
				let id = crate::themes::id_of(name);
				if id != name.as_str() {
					*name = id.to_owned();
				}
			}
		}
		if !values.contains_key("widgets") && values.get("status_bar") == Some(&Value::Bool(true)) {
			self.widgets = crate::widgets::classic();
		}
		if !values.contains_key("unfocused_dim")
			&& values.get("dim_unfocused") == Some(&Value::Bool(false))
		{
			self.unfocused_dim = 0;
		}
		if !values.contains_key("surface_fold_work")
			&& let Some(&Value::Bool(fold)) = values.get("surface_fold")
		{
			self.surface_fold_work = fold;
		}
		if !values.contains_key("surface_fold_thinking")
			&& values.get("expand_thoughts") == Some(&Value::Bool(false))
		{
			self.surface_fold_thinking = true;
		}
		if !values.contains_key("ripples") && values.get("bell_ripple") == Some(&Value::Bool(true)) {
			self.ripples = Ripples::Full;
		}
	}

	/// The entries of `values`, at `path` inside the settings, that read:
	/// an object's unreadable entries are left out one by one, any other
	/// unreadable value whole, with a warning naming it.
	fn readable(values: Map<String, Value>, path: &[&str]) -> Map<String, Value> {
		values
			.into_iter()
			.filter_map(|(key, value)| {
				let Err(error) = serde_json::from_value::<Self>(nest(path, &key, value.clone())) else {
					return Some((key, value));
				};
				if let Value::Object(entries) = value {
					let read = {
						let mut inner = path.to_vec();
						inner.push(key.as_str());
						Self::readable(entries, &inner)
					};
					let read = Value::Object(read);
					if serde_json::from_value::<Self>(nest(path, &key, read.clone())).is_ok() {
						return Some((key, read));
					}
				}
				tracing::warn!(
					key = %dotted(path, &key),
					%error,
					"cannot read a setting; using its default"
				);
				None
			})
			.collect()
	}

	/// Keeps preferences within the same bounds used when loading settings.
	pub fn clamp(&mut self) {
		let settings = self;
		settings.font_size = settings.font_size.clamp(FONT_RANGE.0, FONT_RANGE.1);
		let (min, max) = stencil_code::FONT_RANGE;
		settings.files.font_size = settings.files.font_size.clamp(min, max);
		settings.files.line_height = settings
			.files
			.line_height
			.clamp(CODE_LINE_HEIGHT.0, CODE_LINE_HEIGHT.1);
		settings.ui_font_size = settings
			.ui_font_size
			.map(|px| px.clamp(FONT_RANGE.0, FONT_RANGE.1));
		settings.font_weight = settings.font_weight.clamp(WEIGHT_RANGE.0, WEIGHT_RANGE.1);
		settings.cursor.glide = settings.cursor.glide.min(MAX_CURSOR_GLIDE);
		for adjustment in Adjustment::ALL {
			let (min, max) = adjustment.bounds();
			let value = adjustment.field(&mut settings.color_adjustments);
			*value = (*value).clamp(min, max);
		}
		settings.background.opacity = settings.background.opacity.min(100);
		settings.background.interval = settings
			.background
			.interval
			.clamp(BACKGROUND_INTERVAL_RANGE.0, BACKGROUND_INTERVAL_RANGE.1);
		settings.background.fade_ms = settings
			.background
			.fade_ms
			.clamp(BACKGROUND_FADE_MS_RANGE.0, BACKGROUND_FADE_MS_RANGE.1);
		settings.opacity = settings.opacity.min(100);
		settings.pane_opacity = settings.pane_opacity.map(|o| o.min(100));
		settings.blur = settings.blur.min(MAX_BLUR);
		settings.glass_frost = settings.glass_frost.min(100);
		settings.unfocused_dim = settings.unfocused_dim.min(MAX_DIM);
		settings.pane_gap = settings.pane_gap.map(|px| px.min(MAX_GAP));
		settings.edge_gap = settings.edge_gap.map(|px| px.min(MAX_GAP));
		settings.padding_x = settings.padding_x.min(MAX_PADDING);
		settings.padding_y = settings.padding_y.min(MAX_PADDING);
		settings.prefs_width = settings.prefs_width.max(MIN_PREFS_WIDTH);
		clamp_chrome(
			&mut settings.file_tree.width,
			&mut settings.tabs_width,
			&mut settings.inspector_width,
			&mut settings.park_pile,
			&mut settings.park_pile_size,
		);
		settings.frames_queued = settings.frames_queued.clamp(1, MAX_FRAMES_QUEUED);
		settings.relayout_on_close = settings.relayout_on_close.min(MAX_RELAYOUT_ON_CLOSE);
		settings.quick_drop_offset = settings.quick_drop_offset.min(MAX_QUICK_DROP_OFFSET);
		settings.scroll_speed = settings
			.scroll_speed
			.clamp(SCROLL_SPEED_RANGE.0, SCROLL_SPEED_RANGE.1);
		settings.surface_tab_width = settings
			.surface_tab_width
			.clamp(TAB_WIDTH_RANGE.0, TAB_WIDTH_RANGE.1);
		settings.surface_thought_lines = settings
			.surface_thought_lines
			.clamp(THOUGHT_LINES_RANGE.0, THOUGHT_LINES_RANGE.1);
		settings.sqlite.clamp();
		settings.notebook.clamp();
		settings.carly.clamp();
		settings.hibernate.clamp();
		settings.agents.clamp();
		settings.lsp.clamp();
		settings.push_gateway = settings
			.push_gateway
			.take()
			.map(|url| url.trim().trim_end_matches('/').to_owned())
			.filter(|url| !url.is_empty());
	}

	/// The JSON `settings.json` keeps: the values off [`Settings::default`]'s.
	/// A section ([`schema::is_section`]: `cursor`, `sqlite.drop`) keeps only
	/// its own changed fields; a map, list or enum stays whole once it
	/// differs. Loading fills in the rest from the defaults of the version
	/// reading it.
	///
	/// # Errors
	/// The settings do not serialize.
	fn changes(&self) -> serde_json::Result<Value> {
		let mut value = serde_json::to_value(self)?;
		if let (Value::Object(values), Value::Object(defaults)) =
			(&mut value, serde_json::to_value(Self::default())?)
		{
			prune(values, &defaults, "");
		}
		Ok(value)
	}

	/// What wheel and trackpad travel is multiplied by
	/// ([`Settings::scroll_speed`] as a factor).
	pub fn wheel_scale(&self) -> f32 {
		f32::from(self.scroll_speed) / 100.0
	}

	/// Queues only edits since `previous` for the background writer and
	/// advances the window's baseline. A failed save is reported, not
	/// replayed over a later reload or another writer's correction.
	///
	/// # Errors
	/// No configuration directory, or the settings do not serialize. A failed
	/// write comes later from [`save_failure`], waking `wake`.
	#[cfg(native)]
	pub fn save(&self, previous: &mut Preferences, wake: stencil_thread::Wake) -> io::Result<()> {
		let dir = config_dir().ok_or_else(|| {
			io::Error::new(
				io::ErrorKind::NotFound,
				stencil_i18n::tr!("core.settings_io.no_config_directory").into_owned(),
			)
		})?;
		let edits = previous.update(self.changes().map_err(io::Error::other)?);
		if !edits.is_empty() {
			writer::queue(writer::Save { dir, edits, wake });
		}
		Ok(())
	}

	/// Writes edits since `previous` to [`config_dir`] now, after any
	/// queued save: a session daemon saving the host preferences a window
	/// edited for its machine ([`side::apply_host`]).
	///
	/// # Errors
	/// No configuration directory, or the settings do not serialize or
	/// write.
	#[cfg(native)]
	pub fn save_now(&self, mut previous: Preferences) -> io::Result<()> {
		let dir = config_dir().ok_or_else(|| {
			io::Error::new(
				io::ErrorKind::NotFound,
				stencil_i18n::tr!("core.settings_io.no_config_directory").into_owned(),
			)
		})?;
		flush();
		ui_state::save(&dir, previous.update(self.changes().map_err(io::Error::other)?))
	}

	/// Writes the settings to the page's local storage (`wake` is unused: the
	/// write is done on return).
	///
	/// # Errors
	/// No local storage, or the browser refused the write.
	#[cfg(wasm)]
	pub fn save(&self, wake: stencil_thread::Wake) -> io::Result<()> {
		let _ = wake;
		let storage = local_storage().ok_or_else(|| {
			io::Error::new(
				io::ErrorKind::NotFound,
				stencil_i18n::tr!("core.settings_io.no_local_storage").into_owned(),
			)
		})?;
		let old = storage.get_item(FILE).ok().flatten();
		let changes = self.changes().map_err(io::Error::other)?;
		let text = serde_json::to_string(&with_unread(changes, old.as_deref().map(str::as_bytes)))
			.map_err(io::Error::other)?;
		storage.set_item(FILE, &text).map_err(|_| {
			io::Error::other(stencil_i18n::tr!("core.settings_io.browser_refused").into_owned())
		})
	}
}

/// What reading `settings.json` at `path` says of [`Settings::relay`], which
/// fails closed: on when there is no file or it has no `relay`; off when it
/// cannot be read (a symlink to nothing among these), is not a JSON object,
/// or `relay` is no boolean. Always on for a phone or a browser tab, which
/// has no switch to turn it on again.
fn relay_in(path: &Path, read: &io::Result<Vec<u8>>) -> bool {
	if !cfg!(desktop) {
		return true;
	}
	match read {
		Ok(text) => serde_json::from_slice::<Map<String, Value>>(text).is_ok_and(|values| {
			values
				.get("relay")
				.is_none_or(|relay| relay.as_bool() == Some(true))
		}),
		Err(error) => error.kind() == io::ErrorKind::NotFound && path.symlink_metadata().is_err(),
	}
}

/// `value` as the settings JSON holding it at `path` then `key`
/// (`{"cursor": {"glide": 120}}`).
fn nest(path: &[&str], key: &str, value: Value) -> Value {
	let mut nested = Value::Object(Map::from_iter([(key.to_owned(), value)]));
	for section in path.iter().rev() {
		nested = Value::Object(Map::from_iter([((*section).to_owned(), nested)]));
	}
	nested
}

/// `key` at `path`, dotted (`cursor.glide`).
fn dotted(path: &[&str], key: &str) -> String {
	path
		.iter()
		.copied()
		.chain([key])
		.collect::<Vec<_>>()
		.join(".")
}

/// Adds to `changes` (at `path`; what [`Settings::changes`] keeps) the
/// entries of the file's previous `old` ones that the settings did not take
/// in, so a save keeps them: names this version does not know (a newer
/// Tern's, a misspelling) and values it cannot read, both loaded as the
/// defaults. An entry that read as a setting is the settings' to keep or
/// leave out; a section is merged field by field.
fn keep_unread(
	changes: &mut Map<String, Value>,
	old: Map<String, Value>,
	path: &[&str],
	base: &Settings,
) {
	for (key, value) in old {
		if path.is_empty() && RETIRED.contains(&key.as_str()) {
			continue;
		}
		let inner: Vec<&str> = path.iter().copied().chain([key.as_str()]).collect();
		match value {
			Value::Object(old) if schema::is_section(&inner.join(".")) => {
				match changes.get_mut(&key) {
					Some(Value::Object(fields)) => keep_unread(fields, old, &inner, base),
					Some(_) => {},
					None => {
						let mut fields = Map::new();
						keep_unread(&mut fields, old, &inner, base);
						if !fields.is_empty() {
							changes.insert(key.clone(), Value::Object(fields));
						}
					},
				}
			},
			value => {
				if changes.contains_key(&key) {
					continue;
				}
				let read = serde_json::from_value::<Settings>(nest(path, &key, value.clone()));
				// A once-answered question ([`ANSWERED_ELSEWHERE`]) keeps
				// the file's answer even where these settings read it as
				// theirs.
				if !matches!(read, Ok(read) if read != *base)
					|| ANSWERED_ELSEWHERE.contains(&dotted(path, &key).as_str())
				{
					changes.insert(key.clone(), value);
				}
			},
		}
	}
}

/// Root keys earlier releases wrote that [`Settings::migrate`] carried over:
/// a save drops them, so a successor the user changed since (an emptied
/// widget bar) is not migrated again. `chat_work` and `chat_thinking` never
/// shipped; a save drops them all the same.
const RETIRED: &[&str] = &[
	"status_bar",
	"dim_unfocused",
	"surface_fold",
	"surface_fold_reasoning",
	"expand_thoughts",
	"chat_work",
	"chat_thinking",
	"bell_ripple",
];

/// Preferences a process answers once and every other keeps: a save that has
/// not answered the first-run agent-CLI question leaves the file's answer
/// alone, whichever window or pane wrote it (`agents.auto_acp`, and
/// `agents.feedback_mcp`, which the same alert offers).
const ANSWERED_ELSEWHERE: &[&str] = &["agents.auto_acp", "agents.feedback_mcp"];

/// `changes` ([`Settings::changes`]) with what the file's previous `old`
/// text holds that the settings did not read ([`keep_unread`]).
#[cfg(wasm)]
fn with_unread(changes: Value, old: Option<&[u8]>) -> Value {
	let Value::Object(mut changes) = changes else {
		return changes;
	};
	let old = old.and_then(|text| serde_json::from_slice::<Value>(text).ok());
	if let Some(Value::Object(old)) = old
		&& let Ok(base) = serde_json::from_value::<Settings>(Value::Object(Map::new()))
	{
		keep_unread(&mut changes, old, &[], &base);
	}
	Value::Object(changes)
}

/// Drops the fields of `values` (at the dotted `path`, empty at the root)
/// equal to `defaults`', and those of each section under it.
fn prune(values: &mut Map<String, Value>, defaults: &Map<String, Value>, path: &str) {
	values.retain(|key, value| {
		let Some(default) = defaults.get(key) else {
			return true;
		};
		if value == default {
			return false;
		}
		let dotted = if path.is_empty() {
			key.clone()
		} else {
			format!("{path}.{key}")
		};
		if let (Value::Object(section), Value::Object(section_defaults)) = (value, default)
			&& schema::is_section(&dotted)
		{
			prune(section, section_defaults, &dotted);
		}
		true
	});
}

/// The window's own settings a plugin UI's `settings` capability reads
/// ([`tern_plugins::replica::cap::SETTINGS`]), as their JSON values.
pub fn viewer_projection(settings: &Settings) -> serde_json::Value {
	let all = serde_json::to_value(settings).unwrap_or_default();
	let mut out = serde_json::Map::new();
	for key in tern_plugins::replica::cap::SETTINGS {
		if let Some(value) = all.get(*key) {
			out.insert((*key).to_owned(), value.clone());
		}
	}
	serde_json::Value::Object(out)
}

/// Why the last queued save failed to write, once (a window shows it).
#[cfg(native)]
pub fn save_failure() -> Option<String> {
	writer::take_failure()
}

/// How many saves turned the relay switch, `None` while one is not written
/// yet: what a read of the file is checked against.
#[cfg(native)]
pub(crate) fn relay_turns() -> Option<u64> {
	writer::relay_turns()
}

/// Waits until this process's queued saves are on disk: before reading
/// the file back, and as the app quits.
#[cfg(native)]
pub fn flush() {
	writer::flush();
}

thread_local! {
	/// The settings a window saved last, and how many window saves came
	/// before and with it ([`publish`]). The windows all run on this thread.
	static SAVED: RefCell<(u64, Option<Settings>)> = const { RefCell::new((0, None)) };
}

/// Keeps `settings`, which a window just saved, for this process's other
/// windows to take on ([`saved_since`]), so a later save of theirs keeps
/// them. Returns the number of window saves so far.
pub fn publish(settings: &Settings) -> u64 {
	SAVED.with_borrow_mut(|saved| {
		saved.0 += 1;
		saved.1 = Some(settings.clone());
		saved.0
	})
}

/// The number of window saves so far ([`publish`]).
pub fn saves() -> u64 {
	SAVED.with_borrow(|saved| saved.0)
}

/// The settings a window saved last, with the number of saves so far, when
/// it saved after save number `seen`.
pub fn saved_since(seen: u64) -> Option<(u64, Settings)> {
	SAVED.with_borrow(|saved| {
		let (saves, settings) = saved;
		settings
			.as_ref()
			.filter(|_| *saves > seen)
			.map(|settings| (*saves, settings.clone()))
	})
}

/// The longest idle wait before a pane hibernates (minutes): a week.
pub const MAX_HIBERNATE_IDLE_MINUTES: u32 = 7 * 24 * 60;

/// The largest process-tree RSS threshold for idle hibernation (MiB): 1 TiB.
pub const MAX_HIBERNATE_RSS_MB: u32 = 1024 * 1024;

/// When idle panes hibernate (stop their processes, keeping their screen)
/// and how they wake. The quick terminal's panes never do.
#[settings]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HibernateSettings {
	/// Off, no pane goes to sleep, by idling, on a daemon restart or when
	/// asked; sleeping panes still wake.
	#[side(host)]
	pub enabled:              bool = true,
	/// Minutes a hidden pane idles before it hibernates (0: never).
	#[side(host)]
	pub idle_minutes:         u32 = 60,
	/// Minutes a visible, unfocused pane idles before it hibernates (0:
	/// never).
	#[side(host)]
	pub visible_idle_minutes: u32 = 60,
	/// The process-tree resident memory (MiB) a pane must use before idling
	/// hibernates it.
	#[side(host)]
	pub min_rss_mb:           u32 = 100,
	/// The first keystroke in a hibernated chat's composer starts waking its
	/// agent; off, it waits for submit or an action.
	pub wake_on_type:         bool = true,
	/// Staying on a hibernated pane for a moment wakes it; off, focus alone
	/// never does.
	pub wake_on_focus:        bool = false,
	/// A daemon restart starts resumable panes of inactive tabs hibernated.
	#[side(host)]
	pub lazy_restore:         bool = true,
}

impl HibernateSettings {
	/// Whether the host can verify the foreground job before and after sleep.
	pub(crate) fn supported_on(os: &str) -> bool {
		matches!(os, "macos" | "linux")
	}

	/// Keeps values in range: nonzero idle waits last at least a minute and at
	/// most [`MAX_HIBERNATE_IDLE_MINUTES`].
	pub fn clamp(&mut self) {
		self.idle_minutes = self.idle_minutes.min(MAX_HIBERNATE_IDLE_MINUTES);
		self.visible_idle_minutes = self.visible_idle_minutes.min(MAX_HIBERNATE_IDLE_MINUTES);
		self.min_rss_mb = self.min_rss_mb.min(MAX_HIBERNATE_RSS_MB);
	}
}

/// Allow a desktop host to inhibit automatic system sleep during active remote
/// use.
#[settings]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteSleepSettings {
	/// Off unless the host opts in.
	#[side(host)]
	pub enabled:      bool = false,
	/// Minutes since a connection's last input, at least one.
	#[side(host)]
	pub idle_minutes: u32 = 45,
}

pub mod agents;
pub mod carly;
#[cfg(desktop)]
pub mod cloud;
pub mod disasm;
pub mod files;
mod keybinds;
mod layout;
pub mod lsp;
pub mod notebook;
pub mod prompt;
mod proxy;
pub(crate) mod schema;
#[cfg(desktop)]
pub mod secret;
mod shell;
pub mod side;
pub mod sqlite;
mod theme;
#[cfg(native)]
mod ui_state;
#[cfg(native)]
pub use ui_state::Preferences;
#[cfg(native)]
mod writer;

/// The page's local storage, when the browser allows it.
#[cfg(wasm)]
fn local_storage() -> Option<web_sys::Storage> {
	web_sys::window()?.local_storage().ok().flatten()
}

/// A pane's first-run answers as saved ([`Settings::saved_acp_answers`]):
/// the settings sheet shows them while its window has not answered itself.
#[cfg(desktop)]
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(default)]
pub(crate) struct AcpAnswers {
	/// [`AgentSettings::auto_acp`](agents::AgentSettings::auto_acp).
	pub auto_acp:     Option<bool>,
	/// [`AgentSettings::feedback_mcp`](agents::AgentSettings::feedback_mcp).
	pub feedback_mcp: Option<bool>,
}

/// The fields `T` reads of the saved `settings.json`, or `T`'s defaults
/// when it is missing or unreadable.
#[cfg(native)]
fn saved<T: serde::de::DeserializeOwned + Default>() -> T {
	let Some(path) = config_dir().map(|dir| dir.join(FILE)) else {
		return T::default();
	};
	std::fs::read(&path)
		.ok()
		.and_then(|text| serde_json::from_slice::<T>(&text).ok())
		.unwrap_or_default()
}

/// The file the settings are saved in (`settings.json` in [`config_dir`]),
/// whether or not it exists yet: what a process that follows another's
/// saves watches (`crate::tray`).
#[cfg(native)]
pub fn file() -> Option<PathBuf> {
	config_dir().map(|dir| dir.join(FILE))
}

/// Where settings live: `$TERN_CONFIG_DIR`, else the platform's
/// configuration directory for Tern ([`Env::config_dir`]).
pub fn config_dir() -> Option<PathBuf> {
	config_dir_in(Env::current())
}

/// [`config_dir`] for `env` (another user's login environment, when the
/// network service looks for their daemon).
pub fn config_dir_in(env: Env<'_>) -> Option<PathBuf> {
	env.path(CONFIG_DIR_ENV).or_else(|| env.config_dir("Tern"))
}

#[cfg(test)]
mod tests;
