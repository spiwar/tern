//! Tern as a `stencil-window` [`Doc`]: its window options and hooks.
//!
//! The traffic lights sit in the tab bar, re-centered for each layout's bar
//! as the font size zooms it ([`tabbar::titlebar_height`]); the theme
//! follows the system appearance (unless pinned); terminal output wakes the
//! window, which parses it on the UI thread ([`Tern::poll`]).
//!
//! Launch stays off the shells' clock: the window's wake is held
//! ([`Launch`]) until the first frame is drawn, and only then does the
//! session get it and start its panes' programs (spawning a shell per
//! pane of a restored session would otherwise delay the first frame). The
//! first frame never waits for a shell's output or its scrollback.

use std::collections::VecDeque;

use stencil_canvas::{
	doc::Doc as CanvasDoc,
	export,
	model::{Ids, Snapshot},
	tldraw,
	view::Measurer,
};
use stencil_filetype::clipboard::{PictureAs, PictureBytes, chat_picture_keys, sniff_picture};
use stencil_kit::Theme;
#[cfg(native)]
use stencil_math::DSize;
use stencil_math::DVec2;
use stencil_platform::{
	AccelMods, Accelerator, Action, Backdrop, Chrome, EditCommand, Event, Host, Key, Material, Menu,
	Role, Size, Submenu, SubmenuKind, WindowOptions,
};
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use stencil_platform::{Display, Rect};
use stencil_termview::Keyboard;
use stencil_thread::Wake;
use stencil_ui::{
	Document, InputEvent, Modifiers, Preferences, css::Length, input::EditMenu,
	picture::Picture as CanvasPicture,
};
use stencil_webview::{WebCalls, WebReport};
use stencil_window::{
	ClipboardData, Doc, GpuPolicy, Menus, RenderOptions,
	system::{Call, HasSystem, System, SystemEvent},
};

use super::{
	Tern, commands::Command, menus, palette, peek, services::Capability, stage, tabbar,
	windows::Quit,
};
use crate::{
	session::{attach::MIN_WINDOW, hosts},
	settings,
};

/// The menu bar's Settings… item.
const SETTINGS_ITEM: &str = "settings";
/// The app menu's Check for Updates… / Restart to Update item.
const UPDATE_ITEM: &str = "update";
/// The app menu's Secure Keyboard Entry checkbox.
const SECURE_ITEM: &str = "secure-keyboard-entry";
/// The View menu's Hide/Show Sidebar item (⌘B).
const SIDEBAR_ITEM: &str = "view.sidebar";
/// The View menu's Hide/Show Widget Bar item (⌘J).
const WIDGET_BAR_ITEM: &str = "view.widget-bar";
/// The View menu's Files item (⌃⌘E).
const FILES_ITEM: &str = "view.files";
/// The View menu's Reveal Active File item.
const REVEAL_ITEM: &str = "view.reveal-active-file";
/// The File menu's New Note item (⌥⌘N).
const NEW_NOTE_ITEM: &str = "file.new-note";
/// The File menu's New Window item (⌘N).
const NEW_WINDOW_ITEM: &str = "file.new-window";
/// The File menu's Reopen Closed Tab item (⌥⇧⌘T).
const REOPEN_TAB_ITEM: &str = "file.reopen-closed-tab";
/// The View menu's Ask Carly… item (⌘ tapped twice).
const CARLY_ITEM: &str = "view.carly";
/// The Help menu's Tern Help item (the documentation site).
const HELP_ITEM: &str = "help.docs";
/// The Help menu's Open Tern manual item (the book built in).
const MANUAL_ITEM: &str = "open_manual";

/// The window's wake, held until the first frame is up.
pub struct Launch {
	/// The wake the session gets after the first frame.
	wake:             Wake,
	/// Frames begun since the wake arrived, or two once it was handed over.
	frames:           u8,
	/// The UI clock's 30-second health timer has been armed in this window.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	health_timer:     bool,
	/// Last `system_title_bar` value reflected in the Windows menu bar.
	#[cfg(windows)]
	system_title_bar: Option<bool>,
}

impl Default for Launch {
	fn default() -> Self {
		Self {
			wake: Wake::Noop,
			frames: 2,
			#[cfg(any(target_os = "macos", target_os = "linux", windows))]
			health_timer: false,
			#[cfg(windows)]
			system_title_bar: None,
		}
	}
}

/// The window: a tab bar holding the traffic lights, over HUD
/// vibrancy that the translucent page and panel (`html.glass`) blur the
/// desktop through.
///
/// The Clear material swaps the vibrancy for a plain blur, Solid for an
/// opaque window ([`backdrop`]).
pub fn options() -> WindowOptions {
	WindowOptions {
		title: String::from("Tern"),
		size: Size::new(1280.0, 800.0),
		min_size: Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32),
		background: stencil_color::Rgba::TRANSPARENT,
		titlebar_height: 56.0,
		traffic_lights_x: 18.0,
		// An iOS window has no desktop behind it. Elsewhere the material is
		// macOS's vibrancy, Windows' Acrylic, or on Linux a translucent
		// surface the compositor blurs where it can.
		material: (!cfg!(not(hosts))).then_some(Material::Hud),
		// The tab bar is the title bar everywhere: Linux and Windows get
		// Tern's own window controls unless the settings pick the system's
		// title bar ([`super::csd`]).
		chrome: Chrome::Client,
		// Set Wayland's opening size and state before its first commit.
		#[cfg(target_os = "linux")]
		visible: false,
		// Avoid the macOS input-source popup implicated in keyboard freezes.
		#[cfg(target_os = "macos")]
		text_accessories: false,
		..WindowOptions::default()
	}
}

/// How far below its top edge a window is dragged by (points): past the
/// invisible resize border a maximized Windows window hangs above its
/// screen, inside any title bar.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
const GRIP_DEPTH: f64 = 16.0;
/// How much of the line it is dragged by a display must show for a window
/// to reopen where it was (points).
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
const GRIP_WIDTH: f64 = 64.0;

/// Whether a window at `frame` (screen points) can be dragged on one of
/// `displays`: a work area holds [`GRIP_WIDTH`] points of the line
/// [`GRIP_DEPTH`] below its top edge. False once the display it was on is
/// gone, or moved away from under it.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn draggable(frame: Rect, displays: &[Display]) -> bool {
	let (x, w) = (f64::from(frame.x), f64::from(frame.w));
	let y = f64::from(frame.y) + GRIP_DEPTH;
	displays.iter().map(|d| d.work_area).any(|area| {
		let (ax, ay) = (f64::from(area.x), f64::from(area.y));
		let (aw, ah) = (f64::from(area.w), f64::from(area.h));
		let wide = (x + w).min(ax + aw) - x.max(ax);
		(ay..ay + ah).contains(&y) && wide >= GRIP_WIDTH
	})
}

/// Whether the window server has already been asked to show the window.
#[cfg(native)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reopen {
	BeforeShow,
	Shown,
}

/// Sizes and places window `app` as the saved structure kept it, once
/// ([`Session::take_open_place`](crate::session::Session::take_open_place)):
/// a restart or relaunch reopens it on the display it was on, where that
/// display still shows it ([`draggable`]), maximized again when it was;
/// else it stays where the system opened it.
#[cfg(native)]
fn reopen(app: &mut Tern, host: &mut Host, when: Reopen) {
	let place = app.session.take_open_place();
	#[cfg(target_os = "linux")]
	let positioned = host.can_position_window();
	#[cfg(not(target_os = "linux"))]
	let positioned = true;
	// Wayland cannot reposition a floating toplevel. If the welcome came
	// after opening, keep the size the compositor placed rather than
	// growing it past the screen at that origin.
	if (positioned || when == Reopen::BeforeShow)
		&& let Some(size) = place.size
	{
		host.set_content_size(size.as_size());
	}
	#[cfg(target_os = "linux")]
	if !positioned {
		if place.zoomed {
			host.maximize();
		}
		return;
	}
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	if let Some(at) = place.at {
		let window = host.window();
		// The content size set above applies with the window's commands: the
		// frame reads the old size until then.
		let size = place
			.size
			.map_or_else(|| window.frame().size(), |size| size.as_size());
		let frame = Rect::from_origin_size(at.as_vec2(), size);
		if draggable(frame, &host.displays()) {
			window.set_position(frame.origin());
			if place.zoomed {
				host.maximize();
			}
		}
	}
}

/// Keeps where window `app` is for the structure as it quits or closes, so
/// the next launch reopens it there: a maximized window where it restores
/// to, and that it was maximized. Read then rather than every turn: the
/// window's frame is a server round trip on X11.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn keep_place(app: &mut Tern, host: &Host) {
	let restored = host.restored_place();
	let size = restored.map_or_else(|| host.size(), |(size, _)| size);
	#[cfg(target_os = "linux")]
	let positioned = host.can_position_window();
	#[cfg(not(target_os = "linux"))]
	let positioned = true;
	let at = positioned.then(|| {
		restored
			.map_or_else(|| host.window().frame().origin(), |(_, at)| at)
			.as_dvec2()
	});
	if app
		.session
		.set_window_place(DSize::from(size), at, Some(restored.is_some()))
	{
		app.session.publish();
	}
}

/// What the window shows behind its content for the settings: the
/// vibrancy, for [`settings::Material::Clear`] the desktop blurred by
/// [`Settings::blur`](settings::Settings::blur), and nothing for
/// [`settings::Material::Solid`], whose opaque page covers the window: an
/// opaque window spares the window server blending it over the desktop
/// every refresh.
fn backdrop(s: &settings::Settings) -> Backdrop {
	match s.material {
		settings::Material::Glass => Backdrop::Material,
		settings::Material::Clear => Backdrop::Blur(u32::from(s.blur)),
		settings::Material::Solid => Backdrop::Opaque,
	}
}

/// Tells the page how far the home indicator reaches up into the window.
///
/// In points (0 while the keyboard is up, or with no indicator), as
/// `--tn-home` on `<html>`: what reaches the window's bottom edge runs under
/// it, its content kept clear of the pill (`layouts.css`); the phone shell's
/// panes keep out of it and a chat's folded composer floats over it
/// (`phone.css`). The iOS app reports its host's `home_indicator` each
/// frame; `home-indicator` stands in for it.
pub fn set_home_indicator(app: &mut Tern, points: f64) {
	if app.home_indicator == points {
		return;
	}
	app.home_indicator = points;
	let html = app.ui.root();
	app.ui
		.style(html)
		.var("--tn-home", Length::Px(points as f32));
}

/// Tells the page how far the status bar reaches down into the window.
///
/// In points (0 with none, and outside the phone shell, whose window alone
/// runs up to the screen's top edge), as `--tn-top` on `<html>`: under the
/// status bar the page paints that strip (it moves and shrinks with what
/// holds it, as the phone drawer's card does) and keeps its content below
/// it (`phone.css`). The iOS app reports its host's `status_bar` each
/// frame; `status-bar` stands in for it.
pub fn set_status_bar(app: &mut Tern, points: f64) {
	if app.status_bar == points {
		return;
	}
	app.status_bar = points;
	let html = app.ui.root();
	app.ui
		.style(html)
		.var("--tn-top", Length::Px(points as f32));
}

/// Tells the page how far the surface runs on past the window's right edge.
///
/// In points (0 with none), as `--tn-over` on `<html>`, which is `.tn-over`
/// with some: the strip under the right safe-area inset (iPhone Duo's side
/// bar), where the window is not laid out and only what overflows its right
/// edge shows. The phone shell's card, its bar and the surfaces that cover
/// the screen run on into it (`phone.css`). The iOS app reports its host's
/// `overscan` each frame.
#[cfg(target_os = "ios")]
pub fn set_overscan(app: &mut Tern, points: f64) {
	if app.overscan == points {
		return;
	}
	app.overscan = points;
	let html = app.ui.root();
	app.ui.toggle_class(html, "tn-over", points > 0.0);
	app.ui
		.style(html)
		.var("--tn-over", Length::Px(points as f32));
}

/// Whether this platform attaches a desktop menu bar to `app`:
///
/// - **macOS**: full native menu bar always shown.
/// - **Linux**: installs desktop menu accelerators without altering CSD.
/// - **Windows**: attached only while `system_title_bar` is on (and not in the
///   quick terminal), because `SetMenu` removes the custom client frame.
/// - **Mobile / web**: none.
const fn has_menu_bar(app: &Tern) -> bool {
	cfg!(target_os = "macos")
		|| cfg!(target_os = "linux")
		|| (cfg!(windows) && app.session.settings.system_title_bar && !app.is_quick())
}

/// The desktop menu bar (macOS always; Linux for menu accelerators; Windows
/// when `system_title_bar` is on so custom client-side decorations stay
/// intact otherwise; mobile and web none).
///
/// Built declaratively from [`Command`] descriptors while preserving every
/// existing macOS item id (`SETTINGS_ITEM`, `NEW_WINDOW_ITEM`,
/// `NEW_NOTE_ITEM`, `REOPEN_TAB_ITEM`, `SIDEBAR_ITEM`, `WIDGET_BAR_ITEM`,
/// `FILES_ITEM`, `REVEAL_ITEM`, `CARLY_ITEM`, `HELP_ITEM`, `SECURE_ITEM`,
/// `UPDATE_ITEM`) plus `MANUAL_ITEM` and the SQLite and notebook submenus.
/// Items show their command's chord in the keymap.
pub fn menu_bar(app: &Tern) -> Option<Menu> {
	has_menu_bar(app).then(|| build_menu_bar(app, cfg!(target_os = "macos")))
}

/// Builds the desktop menu bar for `app`; `mac` selects the macOS app menu
/// layout versus the Windows/Linux File + Help layout.
fn build_menu_bar(app: &Tern, mac: bool) -> Menu {
	let files = super::files::is_open(app);
	let sidebar = super::sidebar::hidden(app);
	let widget_bar = super::widgets::hidden(app);
	let mut bar = Menu::new();

	if mac {
		let settings =
			named_cmd_item(SETTINGS_ITEM, Command::Preferences.label(), Command::Preferences);
		let app_menu = update_item(app).map_or_else(Menu::new, |update| Menu::new().item(update));
		let secure = Action::new(SECURE_ITEM, stencil_i18n::tr!("core.window.secure_keyboard_entry"))
			.checked(app.session.settings.secure_keyboard_entry);
		bar = bar.item(Submenu::app_menu(app_menu.item(settings).separator().item(secure)));
	}

	let mut file_menu = notebook_items(
		app,
		database_items(
			app,
			Menu::new()
				.item(cmd_item(Command::NewTab))
				.item(
					named_cmd_item(
						NEW_WINDOW_ITEM,
						stencil_i18n::tr!("core.window.new_window"),
						Command::NewWindow,
					)
					.enabled(super::windows::can_open(app)),
				)
				.item(named_cmd_item(
					NEW_NOTE_ITEM,
					stencil_i18n::tr!("core.window.new_note"),
					Command::NewNote,
				))
				.item(named_cmd_item(
					REOPEN_TAB_ITEM,
					stencil_i18n::tr!("core.window.reopen_closed_tab"),
					Command::ReopenClosedTab,
				))
				.separator(),
		),
	)
	.item(cmd_item(Command::ClosePane));
	if !mac {
		file_menu = file_menu.separator().item(named_cmd_item(
			SETTINGS_ITEM,
			Command::Preferences.label(),
			Command::Preferences,
		));
	}
	file_menu = file_menu.role(Role::Close);

	let shell_menu = Menu::new()
		.item(cmd_item(Command::SplitRight))
		.item(cmd_item(Command::SplitDown))
		.item(cmd_item(Command::Zoom))
		.separator()
		.item(cmd_item(Command::NextTab))
		.item(cmd_item(Command::PrevTab))
		.separator()
		.item(cmd_item(Command::Find));

	let view_menu = Menu::new()
		.item(cmd_item(Command::ShowCommands))
		.separator()
		.item(
			named_cmd_item(
				SIDEBAR_ITEM,
				if sidebar == Some(true) {
					stencil_i18n::tr!("core.window.show_sidebar")
				} else {
					stencil_i18n::tr!("core.window.hide_sidebar")
				},
				Command::Sidebar,
			)
			.enabled(sidebar.is_some()),
		)
		.item(
			named_cmd_item(
				WIDGET_BAR_ITEM,
				if widget_bar == Some(true) {
					stencil_i18n::tr!("core.window.show_widget_bar")
				} else {
					stencil_i18n::tr!("core.window.hide_widget_bar")
				},
				Command::WidgetBar,
			)
			.enabled(widget_bar.is_some()),
		)
		.item(
			named_cmd_item(FILES_ITEM, super::files::toggle_label(files), Command::Files)
				.checked(files),
		)
		.item(named_cmd_item(
			REVEAL_ITEM,
			stencil_i18n::tr!("core.window.reveal_active_file"),
			Command::RevealActiveFile,
		))
		.separator()
		.item(named_cmd_item(CARLY_ITEM, Command::Carly.label(), Command::Carly))
		.separator()
		.role(Role::ToggleFullScreen);

	let mut help_menu = Menu::new().item(named_cmd_item(
		HELP_ITEM,
		stencil_i18n::tr!("core.window.tern_help"),
		Command::Help,
	));
	if cfg!(desktop) {
		help_menu = help_menu.item(named_cmd_item(
			MANUAL_ITEM,
			Command::OpenManual.label(),
			Command::OpenManual,
		));
	}
	if !mac && let Some(update) = update_item(app) {
		help_menu = help_menu.separator().item(update);
	}

	bar.submenu(stencil_i18n::tr!("core.window.file"), file_menu)
		.item(Submenu::edit_menu())
		.submenu(stencil_i18n::tr!("core.window.shell"), shell_menu)
		.submenu(stencil_i18n::tr!("core.window.view"), view_menu)
		.item(Submenu::window_menu())
		.item(Submenu::new(stencil_i18n::tr!("core.window.help"), help_menu).kind(SubmenuKind::Help))
}

/// `menu` with the File menu's database items after it (New Database…,
/// Open Database…, Open Recent Database ▸, …).
fn database_items(app: &Tern, menu: Menu) -> Menu {
	super::sqlite::file_menu(app, menu).separator()
}

/// `menu` with the File menu's notebook items after it (New Notebook,
/// Open Notebook…, and the focused notebook's Save, Export, …).
fn notebook_items(app: &Tern, menu: Menu) -> Menu {
	super::notebook::file_menu(app, menu).separator()
}

/// The app menu's Check for Updates… item, reading Restart to Update while
/// a build is pending; none where the window doesn't update.
#[cfg(desktop)]
fn update_item(app: &Tern) -> Option<Action> {
	let label = if super::update::pending(app).is_some() {
		stencil_i18n::tr!("core.window.restart_to_update")
	} else {
		stencil_i18n::tr!("core.window.check_for_updates")
	};
	super::update::applies(app).then(|| Action::new(UPDATE_ITEM, label))
}

/// The web client and iOS don't update themselves.
#[cfg(not(desktop))]
const fn update_item(_app: &Tern) -> Option<Action> {
	None
}

/// A menu item driven directly by `command`'s id, label, and bound keys.
fn cmd_item(command: Command) -> Action {
	with_keys(Action::new(command.id(), command.label()), command)
}

/// A menu item for `command` with a stable item `id` and custom `label`.
fn named_cmd_item(id: &str, label: impl Into<String>, command: Command) -> Action {
	with_keys(Action::new(id, label), command)
}

/// Menu item `item` with `command`'s first keys in the keymap a menu can
/// show: a single chord, or a modifier tapped twice (`⌘⌘`; menus show no
/// other sequences).
fn with_keys(item: Action, command: Command) -> Action {
	let keymap = super::keymap::current();
	let accelerator =
		keymap
			.keys(&super::keymap::Action::Run(command))
			.find_map(|keys| match keys {
				[chord] => chord_accelerator(chord),
				[tap, again] if tap == again => tap.tapped().and_then(double_tap),
				_ => None,
			});
	match accelerator {
		Some(accelerator) => item.accelerator(accelerator),
		None => item,
	}
}

/// Single-chord menu accelerator for `chord` on this host; `None` when a
/// menu cannot represent it or (on macOS) when AppKit would intercept a
/// bare Control+letter chord meant for terminal programs.
fn chord_accelerator(chord: &stencil_ui::Shortcut) -> Option<Accelerator> {
	let mut accel: Accelerator = chord.to_string().parse().ok()?;
	let pc = Keyboard::HOST.is_pc();
	let m = chord.mods;
	accel.mods = AccelMods {
		shortcut: m.primary,
		ctrl:     m.secondary && !pc,
		alt:      m.alt,
		shift:    m.shift,
		meta:     m.secondary && pc,
	};
	if cfg!(target_os = "macos")
		&& matches!(accel.key, Key::Char(c) if c.is_alphabetic())
		&& accel.mods.ctrl
		&& !accel.mods.shortcut
		&& !accel.mods.meta
	{
		return None;
	}
	Some(accel)
}

/// The menu accelerator of modifier `flag`, as this host reports it, tapped
/// twice: the shortcut key's for `primary` (⌘, a PC's Ctrl), and for
/// `secondary` the Control key on Apple keyboards, the Windows or Super key on
/// PCs.
const fn double_tap(flag: Modifiers) -> Option<Accelerator> {
	let pc = Keyboard::HOST.is_pc();
	Accelerator::double_tap(AccelMods {
		shortcut: flag.primary,
		ctrl:     flag.secondary && !pc,
		alt:      flag.alt,
		shift:    flag.shift,
		meta:     flag.secondary && pc,
	})
}

/// Window `app`'s side of quitting or closing ([`super::windows::close`]):
/// closed notes go, open files, the Files pane's state and queued settings
/// saves are kept; `last` (the app quits after it) also installs a
/// downloaded build (Update automatically on) and relaunches when asked.
pub(super) fn quit(app: &mut Tern, last: bool) {
	super::file::quit(app);
	super::canvas::quit(app);
	crate::filetree::save_state(&mut app.session);
	// The pet goes with the last window (its window would keep the app
	// running): its socket goes and its workers stop.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	if last {
		super::clawdi::quit();
	}
	#[cfg(native)]
	crate::settings::flush();
	if !app.session.files.headless {
		app.session.files.store.flush_due(true);
		crate::reviews::finish();
		#[cfg(desktop)]
		if last {
			super::update::quitting(app);
		}
	}
	#[cfg(not(desktop))]
	let _ = last;
}

/// Pastes the clipboard where `to` says: the focused view's text, or the
/// focused block (a screen's host, a SQLite or notebook block, else the
/// pane, [`paste_pane`]). A focused grid takes either kind, every paste key
/// and menu alike.
fn paste(app: &mut Tern, to: super::Paste, clipboard: &dyn stencil_window::Clipboard) {
	// A focused text field (an omp popup's) takes a menu's or the palette's
	// paste too.
	let field = app
		.ui
		.focused()
		.is_some_and(|n| super::keys::is_field(app, n) || app.ui.edit_context(n).is_some());
	let to = if field { super::Paste::Text } else { to };
	if let (super::Paste::Text, Some(pane)) = (to, super::composer::focused_grid(app)) {
		if let Some(reader) = clipboard.detach() {
			read_paste(app, reader, Landing::Pane(pane));
			return;
		}
		paste_pane(app, pane, pane_data(clipboard));
		app.render();
		return;
	}
	if matches!(to, super::Paste::Text) && paste_draft(app, clipboard) {
		app.render();
		return;
	}
	// The system clipboard waits on the app that copied: read it off the UI
	// thread, a terminal pane's paste for that pane, else for this paste to
	// carry out once read.
	if let Some(reader) = clipboard.detach() {
		let landing = match to {
			super::Paste::Pane
				if !super::screen::focused(app)
					&& super::sqlite::focused(app).is_none()
					&& super::notebook::focused(app).is_none() =>
			{
				app.session.focus_id().map(Landing::Pane)
			},
			_ => Some(Landing::Paste(to)),
		};
		if let Some(landing) = landing {
			read_paste(app, reader, landing);
		}
		return;
	}
	let text = clipboard.text().filter(|t| !t.is_empty());
	match to {
		super::Paste::Text => {
			// Rendered Markdown pastes copied Markdown with its formatting.
			let markdown = text
				.is_some()
				.then(|| super::file::pasted_markdown(app, clipboard));
			if let Some(text) = markdown.flatten().or(text) {
				app.ui.handle_input(InputEvent::Paste(text));
			} else if let Some(image) = clipboard.data().image {
				// Rendered Markdown saves a pasted image beside its document.
				super::file::paste_markdown_image(app, image);
			}
		},
		super::Paste::Pane => {
			// Without text a screen's host pastes what its own clipboard holds.
			if super::screen::paste(app, text.as_deref().unwrap_or_default()) {
				app.render();
				return;
			}
			if let Some(text) = &text
				&& super::sqlite::paste(app, text)
			{
				app.render();
				return;
			}
			if let Some(text) = &text
				&& super::notebook::paste(app, text)
			{
				app.render();
				return;
			}
			if let Some(pane) = app.session.focus_id() {
				paste_pane(app, pane, pane_data(clipboard));
			}
		},
	}
	app.render();
}

/// A paste into the focused draft editor: its program takes files and
/// pictures; text is the editor's own.
fn paste_draft(app: &mut Tern, clipboard: &dyn stencil_window::Clipboard) -> bool {
	if super::draft::focused(app).is_none() || super::draft::value_focused(app) {
		return false;
	}
	if let Some(reader) = clipboard.detach() {
		read_paste(app, reader, Landing::Draft);
		return true;
	}
	finish_draft_paste(app, pane_data(clipboard))
}

/// Applies clipboard `data` to the focused draft editor. Returns `true` when
/// the draft took it (files, picture, or tldraw envelope); otherwise returns
/// `false` so plain text can fall through to the text editor.
fn finish_draft_paste(app: &mut Tern, mut data: stencil_window::ClipboardData) -> bool {
	let had_text = data.text.is_some();
	let canvas = canvas_clip(app, &mut data);
	let consumed = had_text && data.text.is_none();
	super::draft::paste(app, data, canvas) || consumed
}

/// Takes the tldraw clipboard envelope out of the flavors offered to a
/// program and prepares a picture of the entire selection.
fn canvas_clip(app: &mut Tern, data: &mut ClipboardData) -> Option<CanvasPicture> {
	if !data.files.is_empty() {
		return None;
	}
	let take = |field: &mut Option<String>| field.take_if(|text| tldraw::carries_copy(text));
	let html = take(&mut data.html);
	let text = take(&mut data.text);
	let mut import = [html, text]
		.into_iter()
		.flatten()
		.find_map(|markup| tldraw::import(&markup, &mut Ids::new(1)))?;
	let snapshot = Snapshot::default();
	import.fit_text(snapshot.meta.look, &mut Measurer(&mut app.ui.fonts));
	let doc = CanvasDoc::new(Snapshot { shapes: import.shapes, assets: import.assets, ..snapshot });
	export::picture(
		&doc,
		None,
		app.theme == Theme::Dark,
		&export::Options::default(),
		&mut app.ui.fonts,
		export::SCALE,
	)
	.inspect_err(|error| tracing::debug!(%error, "paste: tldraw preview could not be prepared"))
	.ok()
}

/// Offers a rendered canvas to the program as a PNG, not clipboard markup.
pub(super) fn paste_canvas(app: &mut Tern, pane: u64, picture: CanvasPicture) {
	hand_on(app, pane, "", Vec::new(), Picture::Work(Job::Draw(picture)));
}

/// The clipboard's standard flavors, with pictures and omp's `RichText` as
/// `custom`: what a pane's paste hands on ([`paste_pane`]). Read undecoded
/// ([`stencil_window::Clipboard::data_undecoded`]): the image is decoded
/// ([`stencil_window::Clipboard::data`]) only when no copied flavor is one
/// programs read, so a paste that hands the copied picture on never pays
/// for the decode.
fn pane_data(clipboard: &dyn stencil_window::Clipboard) -> stencil_window::ClipboardData {
	let mut data = clipboard.data_undecoded();
	// A copied file's icon is not a pasted image.
	if data.files.is_empty() {
		let types = clipboard.types();
		let mut keys = chat_picture_keys(types.iter().map(String::as_str));
		keys.push(tern_surface::OMP_RICHTEXT_FLAVOR);
		data.custom = clipboard.flavors(&keys);
		if !data
			.custom
			.iter()
			.any(|(_, bytes)| sniff_picture(bytes).is_some())
		{
			data.image = clipboard.data().image;
		}
	}
	data
}

/// Pastes `files` (on this machine) into terminal pane `pane` as a drop
/// hands them over ([`paste_pane`]): what a file picker answers with
/// ([`super::attach`]).
#[cfg(native)]
pub(super) fn paste_files(app: &mut Tern, pane: u64, files: Vec<std::path::PathBuf>) {
	let data = stencil_window::ClipboardData { files, ..Default::default() };
	paste_pane(app, pane, data);
	app.render();
}

/// Pastes clipboard `data` into terminal pane `pane`: its files as a drop
/// hands them over ([`super::files::drag::paths_text`]: attachments to
/// omp), else its text, over the composer's selection when there is one. A
/// program that reads pastes itself (mode 5522) is also offered the
/// clipboard's image, HTML, `RichText` and files ([`flavors`]). It handles the
/// paste even over the composer's selection, which goes first: omp can
/// recognize protected content before it goes into the draft. It gets the
/// picture as it was copied where that is a type
/// programs read, not decoded and written out again ([`paste_picture`]);
/// the rare encode happens off the UI thread ([`hand_on`]). Without
/// text or files, a program here that reads no pastes gets an empty paste
/// it can answer by reading the clipboard; another machine's can't read
/// this clipboard, so its host gets the image as a PNG to save there and
/// pastes its path instead
/// ([`Request::Paste`](crate::daemon::wire::Request::Paste)). Files pasted
/// into another machine's pane are copied there first and pasted as their
/// copies' paths ([`super::upload`]).
pub(super) fn paste_pane(app: &mut Tern, pane: u64, mut data: stencil_window::ClipboardData) {
	#[cfg(native)]
	if !data.files.is_empty() && !hosts::on_this_machine(hosts::host_of(pane)) {
		let target = super::upload::Target::Pane { pane, paste: true };
		super::upload::start(app, hosts::host_of(pane), data.files, target);
		return;
	}
	let screen = app
		.session
		.pane(pane)
		.and_then(|p| p.term.as_ref())
		.map(|t| t.screen());
	let reads = screen.is_some_and(|s| s.paste_events());
	let surface = screen.is_some_and(|s| s.surfaces().live().is_some());
	if (reads || surface)
		&& let Some(picture) = canvas_clip(app, &mut data)
	{
		if super::composer::focused_grid(app) == Some(pane) {
			super::composer::insert(app, "");
		}
		paste_canvas(app, pane, picture);
		return;
	}
	let text = if data.files.is_empty() {
		data.text.take().filter(|t| !t.is_empty())
	} else {
		super::files::drag::paths_text(app, pane, &data.files)
	};
	if data.files.is_empty() && super::composer::focused_grid(app) == Some(pane) {
		let sleeping = app.session.pane(pane).is_some_and(|p| p.hibernated);
		let plain = data.html.is_none() && data.image.is_none() && data.custom.is_empty();
		if sleeping && plain {
			if let Some(text) = &text
				&& super::composer::insert(app, text)
			{
				return;
			}
		} else if reads {
			if text.is_some() || !plain {
				super::composer::insert(app, "");
			}
		} else if let Some(text) = &text
			&& super::composer::insert(app, text)
		{
			return;
		}
	}
	let elsewhere = !hosts::on_this_machine(hosts::host_of(pane));
	let picture = if reads {
		Some(PictureAs::Copied)
	} else if elsewhere && text.is_none() {
		Some(PictureAs::Png)
	} else {
		None
	};
	let (rest, picture) = match picture {
		Some(picture) => flavors(data, picture),
		None => (Vec::new(), Picture::None),
	};
	hand_on(app, pane, text.as_deref().unwrap_or_default(), rest, picture);
}

/// A paste's picture, as it is handed on: ready, or a job for a worker
/// ([`hand_on`]).
enum Picture {
	/// No picture beside the text.
	None,
	/// Ready as it was copied (MIME type, bytes).
	Ready(String, Vec<u8>),
	/// Needs drawing or encoding before it can be offered.
	Work(Job),
	/// Its job is running; the answer replaces it ([`finish_paste`]).
	Running,
}

/// Work at the head of a pane's paste queue.
enum Job {
	/// Rasterize the canvas selection on the window renderer.
	Draw(CanvasPicture),
	/// Encode a PNG on a worker.
	Encode(Encode),
}

/// A picture a worker makes for a queued pane paste: the UI thread must not
/// spend hundreds of milliseconds encoding a screenshot
/// ([`Encode::Pixels`]) or decoding a photo ([`Encode::Decode`]).
enum Encode {
	/// Decoded clipboard pixels encoded as a PNG at their original density.
	Pixels(stencil_window::Image),
	/// The bytes of a copied picture in a type programs read (JPEG, GIF,
	/// WebP), decoded with [`stencil_image`] and written out as a PNG.
	Decode(Vec<u8>),
	/// Rendered pixels for a canvas clipboard preview.
	Canvas(stencil_image::PremulBitmap),
}

/// A pane paste queued for its picture's worker, or behind one, in order
/// ([`hand_on`]).
struct Pending {
	/// The text pasted beside the flavors.
	text:    String,
	/// The flavors that need no worker: HTML, `RichText`, the file list.
	rest:    Vec<(String, Vec<u8>)>,
	/// Where its picture is.
	picture: Picture,
}

/// A worker's answer: the pane, and the picture it made (MIME type, bytes),
/// `None` when it did not encode ([`finish_paste`]).
type Encoded = (u64, Option<(String, Vec<u8>)>);

/// Where a paste that read the system clipboard off the UI thread lands
/// ([`read_paste`]), fixed when the paste was asked.
enum Landing {
	/// Terminal pane `pane` ([`paste_pane`]), wherever focus went; a pane
	/// that closed meanwhile discards it.
	Pane(u64),
	/// The focused draft editor: its program's attachment, else its text
	/// ([`finish_draft_paste`]).
	Draft,
	/// Edit ▸ Paste through the document ([`Tern::paste`]'s routes), else
	/// the text into the focused field, as the window would have.
	Doc,
	/// A paste to carry out as `to` says ([`paste`]).
	Paste(super::Paste),
	/// What one of Tern's controls asked for ([`paste_asked`]).
	Asked(Asked),
	/// Carly's field: files, an image or a long text become her attachments.
	Carly,
}

/// What a paste one of Tern's controls asked for was waiting on
/// ([`paste_asked`]), taken while its clipboard read is in flight.
#[derive(Default)]
struct Asked {
	/// A file browser's paste ([`super::files::ops::paste_clipboard`]).
	files:  bool,
	/// Where the paste goes ([`Tern::paste`]).
	to:     Option<super::Paste>,
	/// The canvas and where it pastes ([`super::canvas::ask_paste`]).
	canvas: Option<(u64, Option<DVec2>, bool)>,
}

impl Asked {
	/// The asked paste's state, taken from `app`.
	fn take(app: &mut Tern) -> Self {
		Self {
			files:  std::mem::take(&mut app.tree.ops.paste_pending),
			to:     app.input.paste.take(),
			canvas: app.canvases.paste_at.take(),
		}
	}

	/// Puts the state back into `app`.
	fn restore(self, app: &mut Tern) {
		app.tree.ops.paste_pending = self.files;
		app.input.paste = self.to;
		app.canvases.paste_at = self.canvas;
	}

	/// Whether nothing was asked.
	const fn is_empty(&self) -> bool {
		!self.files && self.to.is_none() && self.canvas.is_none()
	}
}

/// Reads the system clipboard `reader` off the UI thread
/// ([`stencil_window::read_clipboard`]: a slow or hung app that copied
/// never stalls the window) and lands the paste as `landing` says once
/// read, after the pastes asked before it.
fn read_paste(app: &mut Tern, reader: Box<dyn stencil_window::Clipboard + Send>, landing: Landing) {
	let root = app.ui.root();
	// The block the paste was asked in: its landing must find it focused
	// still ([`land_paste`]).
	let block = app.session.focus_id();
	// A pane's or a draft's paste reads what it hands on; the others read
	// everything any route reads, to run in memory.
	let whole = !matches!(landing, Landing::Pane(_) | Landing::Draft);
	stencil_window::read_clipboard(
		&mut app.ui,
		root,
		reader,
		move |clipboard| {
			if whole {
				read_ahead(clipboard)
			} else {
				pane_data(clipboard)
			}
		},
		move |doc, data| super::defer(doc, move |app| land_paste(app, landing, block, data)),
	);
}

/// Everything a paste may read from `clipboard`, read at once (off the UI
/// thread, [`read_paste`]) for its routes to read in memory: the standard
/// flavors, the image decoded, and the raw flavors a pane ([`pane_data`]),
/// a rendered Markdown view ([`super::file::pasted_markdown`]) and a canvas
/// ([`stencil_canvas::view::reads`]) read.
fn read_ahead(clipboard: &dyn stencil_window::Clipboard) -> ClipboardData {
	let types = clipboard.types();
	let mut keys = chat_picture_keys(types.iter().map(String::as_str));
	keys.extend([tern_surface::OMP_RICHTEXT_FLAVOR, stencil_ui::MARKDOWN_FLAVOR]);
	for kind in types.iter().map(String::as_str) {
		if stencil_canvas::view::reads(kind) && !keys.contains(&kind) {
			keys.push(kind);
		}
	}
	let custom = clipboard.flavors(&keys);
	ClipboardData { custom, ..clipboard.data() }
}

/// Lands a paste [`read_paste`] read: `data` where `landing` says, while
/// the block focused when the paste was asked (`block`) still is; dropped
/// (logged) otherwise, as a pane's paste is when its pane closed.
fn land_paste(app: &mut Tern, landing: Landing, block: Option<u64>, data: ClipboardData) {
	if let Landing::Pane(pane) = landing {
		if app.session.pane(pane).is_none() {
			tracing::info!(pane, "the pane closed before the clipboard was read: paste discarded");
			return;
		}
		paste_pane(app, pane, data);
		app.render();
		return;
	}
	if app.session.focus_id() != block {
		tracing::info!("focus moved before the clipboard was read: paste discarded");
		return;
	}
	match landing {
		Landing::Pane(_) => {},
		Landing::Draft
			if super::draft::focused(app).is_none() || super::draft::value_focused(app) =>
		{
			tracing::info!(
				"the draft editor lost focus before the clipboard was read: paste discarded"
			);
		},
		Landing::Draft => {
			let text = data.text.clone().filter(|t| !t.is_empty());
			if !finish_draft_paste(app, data)
				&& let Some(text) = text
			{
				app.ui.handle_input(InputEvent::Paste(text));
			}
		},
		Landing::Doc => {
			if !paste_doc(app, &data)
				&& let Some(text) = data.text
			{
				app.ui.handle_input(InputEvent::Paste(text));
			}
		},
		Landing::Paste(to) => paste(app, to, &data),
		Landing::Asked(asked) => {
			// Pastes asked since wait their own turn.
			let later = Asked::take(app);
			asked.restore(app);
			paste_asked(app, &data);
			later.restore(app);
		},
		Landing::Carly => super::carly::attach::paste(app, data),
	}
	app.render();
}

/// The panes' pastes waiting for their pictures to encode, off the UI
/// thread ([`paste_pane`]): the workers' channel and each pane's queue, in
/// order. Kept on [`Tern`] like the draft editor's picture decoders.
#[derive(Default)]
pub struct Pastes {
	/// The workers' channel, made at the first encode.
	workers: Option<(flume::Sender<Encoded>, Wake)>,
	/// Queued pastes by pane, oldest first.
	queue:   stencil_hash::HashMap<u64, VecDeque<Pending>>,
}

/// The flavors of clipboard `data` beside its picture a paste event offers
/// (MIME type, bytes): its picture handed on as `picture` says (`custom`
/// holds it as it was copied, [`pane_data`]), its HTML and `RichText`, or its
/// files as `text/uri-list`. The picture comes apart because it may need a
/// worker ([`Picture`]); the rest is ready now.
fn flavors(
	mut data: stencil_window::ClipboardData,
	picture: PictureAs,
) -> (Vec<(String, Vec<u8>)>, Picture) {
	let mut rest = Vec::new();
	if let Some(html) = data.html.filter(|_| data.files.is_empty()) {
		rest.push((String::from(stencil_filetype::mime::TEXT_HTML), html.into_bytes()));
	}
	if picture == PictureAs::Copied
		&& data.files.is_empty()
		&& let Some(i) = data
			.custom
			.iter()
			.position(|(kind, _)| kind == tern_surface::OMP_RICHTEXT_FLAVOR)
	{
		let (_, bytes) = data.custom.remove(i);
		rest.push((String::from(tern_surface::OMP_RICHTEXT_MIME), bytes));
	}
	// A copied file's icon is not a pasted image.
	let picture = if data.files.is_empty() {
		paste_picture(data.custom, data.image, picture)
	} else {
		Picture::None
	};
	if !data.files.is_empty() {
		let mut list = String::new();
		for url in data
			.files
			.iter()
			.filter_map(|path| stencil_os::path::file_url(path))
		{
			list.push_str(&url);
			list.push_str("\r\n");
		}
		rest.push((String::from(stencil_filetype::mime::TEXT_URI_LIST), list.into_bytes()));
	}
	(rest, picture)
}

/// A program reading pastes gets the first recognized picture as copied,
/// except that a PNG wins over a JPEG. A remote host saving a file always
/// needs PNG: the copied PNG, else decoded pixels, else a worker decoding
/// the first recognized picture.
fn paste_picture(
	copied: Vec<(String, Vec<u8>)>,
	decoded: Option<stencil_window::Image>,
	target: PictureAs,
) -> Picture {
	match (target.select(copied.into_iter().map(|(_, bytes)| bytes)), decoded) {
		(Some(PictureBytes::Ready(kind, bytes)), _) => Picture::Ready(kind.mime().to_owned(), bytes),
		(_, Some(image)) => Picture::Work(Job::Encode(Encode::Pixels(image))),
		(Some(PictureBytes::Decode(bytes)), None) => {
			Picture::Work(Job::Encode(Encode::Decode(bytes)))
		},
		(None, None) => Picture::None,
	}
}

/// A pasted or annotated picture encoded losslessly, at its original
/// pixels per point when known. `None`, logged, when it does not encode.
pub(super) fn encoded(
	width: u32,
	height: u32,
	pixels: &[stencil_color::Rgba8],
	scale: Option<f64>,
) -> Option<(String, Vec<u8>)> {
	let mut png = Vec::new();
	let result = match scale {
		Some(scale) => stencil_image::encode_png_at_scale(width, height, pixels, scale, &mut png),
		None => stencil_image::encode_png(width, height, pixels, &mut png),
	};
	if let Err(error) = result {
		tracing::warn!(%error, "the picture did not encode");
		return None;
	}
	Some((String::from(stencil_filetype::mime::IMAGE_PNG), png))
}

/// The largest picture a pasted one decodes at ([`Encode::Decode`]).
const LIMITS: stencil_image::Limits =
	stencil_image::Limits { side: 16_384, pixels: 64 * 1024 * 1024 };

/// Runs `job` ([`Encode`]): the picture it makes (MIME type, bytes), `None`
/// when it does not encode.
fn encode(job: Encode) -> Option<(String, Vec<u8>)> {
	match job {
		Encode::Pixels(image) => encoded(image.width, image.height, &image.pixels, Some(image.scale)),
		Encode::Canvas(pixels) => {
			let size = [pixels.width, pixels.height];
			let bytes = export::png(size, Some(pixels))
				.inspect_err(|error| tracing::debug!(%error, "paste: tldraw preview did not encode"))
				.ok()?;
			Some((stencil_filetype::mime::IMAGE_PNG.to_owned(), bytes))
		},
		Encode::Decode(bytes) => {
			let format = stencil_image::Format::sniff(&bytes)?;
			let bitmap = stencil_image::decode(format, &bytes, LIMITS)
				.inspect_err(|error| tracing::debug!(%error, "paste: picture not decoded"))
				.ok()?;
			encoded(bitmap.width, bitmap.height, &bitmap.pixels, None)
		},
	}
}

/// The flavors a paste offers: its `picture` first where there is one, then
/// `rest` (HTML, the file list).
fn offered(picture: Picture, mut rest: Vec<(String, Vec<u8>)>) -> Vec<(String, Vec<u8>)> {
	if let Picture::Ready(mime, bytes) = picture {
		rest.insert(0, (mime, bytes));
	}
	rest
}

/// Hands a paste into `pane` on ([`super::ask::paste`]), encoding its
/// picture off the UI thread when `picture` needs it ([`Encode`]). A paste
/// behind another for the same pane waits its turn, so a pane's pastes hand
/// on in order ([`finish_paste`]).
fn hand_on(app: &mut Tern, pane: u64, text: &str, rest: Vec<(String, Vec<u8>)>, picture: Picture) {
	let waiting = app
		.pastes
		.queue
		.get(&pane)
		.is_some_and(|queue| !queue.is_empty());
	if !waiting && !matches!(picture, Picture::Work(_)) {
		super::ask::paste(app, pane, text, offered(picture, rest));
		return;
	}
	app.pastes
		.queue
		.entry(pane)
		.or_default()
		.push_back(Pending { text: text.to_owned(), rest, picture });
	if !waiting {
		advance(app, pane);
	}
}

/// Hands on the pastes queued for `pane` in order, starting the encode of
/// the one at the front where it needs one ([`hand_on`], [`finish_paste`]).
fn advance(app: &mut Tern, pane: u64) {
	let mut ready = Vec::new();
	let mut job = None;
	if let Some(queue) = app.pastes.queue.get_mut(&pane) {
		while let Some(head) = queue.front_mut() {
			match std::mem::replace(&mut head.picture, Picture::Running) {
				Picture::Running => break,
				Picture::Work(work) => {
					job = Some(work);
					break;
				},
				picture => {
					if let Some(Pending { text, rest, .. }) = queue.pop_front() {
						ready.push((text, offered(picture, rest)));
					}
				},
			}
		}
		if queue.is_empty() {
			app.pastes.queue.remove(&pane);
		}
	}
	match job {
		Some(Job::Draw(picture)) => {
			app.ui
				.picture_for(app.stage.root(), picture, move |doc, pixels| {
					super::defer(doc, move |app| match pixels {
						Some(pixels) => spawn_encode(app, pane, Encode::Canvas(pixels)),
						None => finish_paste(app, (pane, None)),
					});
				});
		},
		Some(Job::Encode(job)) => spawn_encode(app, pane, job),
		None => {},
	}
	for (text, flavors) in ready {
		super::ask::paste(app, pane, &text, flavors);
	}
}

/// Starts `job`'s worker for pane `pane` ([`advance`]): on a short-job pool
/// thread, or inline on the web where there are none, waking the window
/// when it answers.
fn spawn_encode(app: &mut Tern, pane: u64, job: Encode) {
	let stage = app.stage.root();
	let (tx, wake) = app.pastes.workers.get_or_insert_with(|| {
		let (tx, rx) = flume::unbounded();
		let wake = app.ui.receive(stage, rx, move |doc, answer| {
			super::defer(doc, move |app| {
				if app.ui.contains(stage) {
					finish_paste(app, answer);
				}
			});
		});
		(tx, wake)
	});
	let (tx, wake) = (tx.clone(), wake.clone());
	let run = move || {
		let _span = tracing::debug_span!("paste_encode").entered();
		if tx.send((pane, encode(job))).is_ok() {
			wake.wake();
		}
	};
	#[cfg(native)]
	stencil_thread::pool(stencil_thread::Qos::User).spawn(run);
	// No threads on the web: encode now, deliver through the same receiver.
	#[cfg(not(native))]
	run();
}

/// Completes the front paste and starts the next for this pane.
fn finish_paste(app: &mut Tern, (pane, picture): Encoded) {
	let Some(head) = app
		.pastes
		.queue
		.get_mut(&pane)
		.and_then(VecDeque::front_mut)
	else {
		return;
	};
	head.picture = match picture {
		Some((mime, bytes)) => Picture::Ready(mime, bytes),
		None => Picture::None,
	};
	advance(app, pane);
}

/// Carries out the pastes Tern's own controls asked for ([`Tern::paste`]
/// and the Files pane's), reading `clipboard`: into Carly's field or a
/// canvas while one takes pastes, else where the paste says ([`paste`]).
/// The system clipboard is read off the UI thread first, the asked paste
/// waiting for it ([`Landing::Asked`]).
fn paste_asked(app: &mut Tern, clipboard: &dyn stencil_window::Clipboard) {
	if let Some(reader) = clipboard.detach() {
		let asked = Asked::take(app);
		if !asked.is_empty() {
			read_paste(app, reader, Landing::Asked(asked));
		}
		return;
	}
	if std::mem::take(&mut app.tree.ops.paste_pending) {
		super::files::ops::paste_clipboard(app, clipboard.data());
	}
	// Carly's field reads every flavor: files, an image or a long text
	// become her attachments.
	if app.input.paste.is_some() && super::carly::attach::takes_paste(app) {
		app.input.paste = None;
		super::carly::attach::paste(app, clipboard.data());
		app.render();
	}
	// A canvas reads every flavor: its own shapes, Freeform's, tldraw's, an
	// image, text.
	if app.input.paste.is_some() && super::canvas::takes_paste(app) {
		app.input.paste = None;
		super::canvas::paste(app, clipboard);
	}
	let Some(to) = app.input.paste.take() else {
		return;
	};
	#[cfg(native)]
	let image = matches!(to, super::Paste::Pane)
		&& (super::sqlite::wants_image(app) || super::notebook::wants_image(app));
	#[cfg(wasm)]
	let image = false;
	match image.then(|| clipboard.data()) {
		#[cfg(native)]
		Some(data) if data.text.is_none() && data.image.is_some() => {
			// A notebook's markdown cell takes it as an attachment, else a
			// SQLite cell does.
			if super::notebook::wants_image(app) {
				super::notebook::paste_data(app, data);
			} else {
				super::sqlite::paste_data(app, data);
			}
			app.render();
		},
		Some(data) => paste(app, to, &data),
		None => paste(app, to, clipboard),
	}
}

/// Asks the host for its own Paste, where the clipboard is the host's to
/// hand over ([`stencil_ui::HostCaps::guarded_clipboard`]): its edit menu,
/// with Paste alone, where the last press landed (the row or tile that
/// asked, [`Tern::pressed_at`]), else amid the window. What the paste was
/// asked for waits ([`Tern::paste_held`]) for that Paste ([`paste_held`]).
fn ask_paste(app: &mut Tern) {
	app.input.paste_held = Some(super::HeldPaste {
		to:    app.input.paste.take(),
		files: std::mem::take(&mut app.tree.ops.paste_pending),
	});
	let view = app.ui.viewport;
	let at = app
		.input
		.pressed_at
		.unwrap_or_else(|| stencil_ui::gfx::Vec2::from(view) / 2.0);
	app.ui.show_edit_menu(EditMenu {
		rect: stencil_ui::gfx::Rect::from_origin_size(at, stencil_ui::gfx::Size::ZERO),
		paste: true,
		..EditMenu::default()
	});
}

/// Edit ▸ Paste's routes ([`Tern::paste`]): a canvas holding the keys, the
/// draft editor ([`paste_draft`]), a rendered Markdown view's copied
/// Markdown, a grid ([`paste`]). Whether one took it; else the window
/// pastes the text into the focused field.
fn paste_doc(app: &mut Tern, clipboard: &dyn stencil_window::Clipboard) -> bool {
	if super::canvas::takes_paste(app) && super::canvas::paste(app, clipboard) {
		return true;
	}
	if paste_draft(app, clipboard) {
		app.render();
		return true;
	}
	// Rendered Markdown pastes copied Markdown with its formatting.
	if let Some(markdown) = super::file::pasted_markdown(app, clipboard) {
		app.ui.handle_input(InputEvent::Paste(markdown));
		app.render();
		return true;
	}
	if super::composer::focused_grid(app).is_none() {
		return false;
	}
	paste(app, super::Paste::Text, clipboard);
	true
}

/// The host's own Paste was chosen: carries out the pastes that waited for
/// it ([`ask_paste`]), reading `clipboard`. Whether any did.
fn paste_held(app: &mut Tern, clipboard: &dyn stencil_window::Clipboard) -> bool {
	let Some(held) = app.input.paste_held.take() else {
		return false;
	};
	app.input.paste = held.to;
	app.tree.ops.paste_pending = held.files;
	paste_asked(app, clipboard);
	true
}

impl Doc for Tern {
	const SERVICES: &'static [stencil_window::Service] =
		&[stencil_webview::service::<Self>(), stencil_window::system::service::<Self>()];

	fn ui(&mut self) -> &mut Document {
		self.stage.lend_terms(&mut self.session);
		&mut self.ui
	}

	#[cfg(wasm)]
	fn browser_languages_changed(&mut self) {
		// A fixed interface language still keeps the browser's regional
		// conventions.
		stencil_i18n::apply_preference(&self.session.settings.language);
		self
			.session
			.set_surface_hour12(stencil_platform::hour12().unwrap_or(false));
	}

	fn locale_changed(&mut self) {
		self.stage.reclaim_terms(&mut self.session);
		self.drain_deferred();
		let revision = stencil_i18n::revision();
		if self.locale_rev == revision {
			return;
		}
		self.locale_rev = revision;
		self.ui.sync_locale();
		self.bar.set_bar(menu_bar(self));

		let next = stencil_i18n::active_locale();
		let prev = std::mem::take(&mut self.last_locale);
		if prev != next {
			self.session.set_plugin_locale(&next);
		}
		crate::plugins::locale_changed(self, &prev, &next);
		self.last_locale = next;
		let body = self.ui.body();
		stencil_markdown_view::refresh_locale(&mut self.ui, body);
		super::palette::locale_changed(self);
		super::picker::locale_changed(self);
		super::prefs::refresh(self);
		self.render();
	}

	fn menus(&mut self) -> Option<&mut Menus> {
		Some(&mut self.bar)
	}

	fn gpu(&mut self) -> Option<&mut dyn GpuPolicy> {
		Some(self)
	}

	fn menu_action(&mut self, id: &str) {
		self.stage.reclaim_terms(&mut self.session);
		// The sign-in card keeps the window's commands out of reach.
		if super::account::is_shown(self) {
			return;
		}
		// Commands edit the app outside a drain: the next one presents it.
		self.edited();
		match id {
			SETTINGS_ITEM => Command::Preferences.run(self),
			UPDATE_ITEM => {
				if Command::RestartToUpdate.available(self) {
					Command::RestartToUpdate.run(self);
				} else {
					Command::CheckForUpdates.run(self);
				}
			},
			SECURE_ITEM => {
				self.session.toggle_secure_keyboard_entry();
				self.render();
			},
			SIDEBAR_ITEM => Command::Sidebar.run(self),
			WIDGET_BAR_ITEM => Command::WidgetBar.run(self),
			FILES_ITEM => Command::Files.run(self),
			REVEAL_ITEM => Command::RevealActiveFile.run(self),
			NEW_NOTE_ITEM => Command::NewNote.run(self),
			NEW_WINDOW_ITEM => Command::NewWindow.run(self),
			REOPEN_TAB_ITEM => Command::ReopenClosedTab.run(self),
			CARLY_ITEM => Command::Carly.run(self),
			HELP_ITEM => Command::Help.run(self),
			MANUAL_ITEM => Command::OpenManual.run(self),
			_ if id.starts_with("sqlite.") => {
				super::sqlite::menu_action(self, id);
			},
			_ if id.starts_with("notebook.") => {
				super::notebook::menu_action(self, id);
			},
			_ => {
				if let Some(command) = Command::from_id(id) {
					command.run(self);
				}
			},
		}
	}

	// Before the first configure (Linux) and before the window shows (macOS,
	// Windows): it opens with the window controls the settings pick. A
	// window runs the control lines `tern ctl` in its panes sends, and
	// starts again for `tern restart`; headless sessions never attach.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn attached(&mut self, host: &mut Host) {
		if self.is_quick() {
			// No controls at all: the app's chrome, which draws none here.
			stencil_kit::chrome::controls::WindowControls::request(host, false);
			// The press that opened it shows it now: a hidden window may wait
			// long for its next turn.
			super::quick::sync(self, host);
		} else {
			super::csd::request(self, host);
			#[cfg(target_os = "linux")]
			if !host.can_position_window() && self.session.poll_attach() {
				self.render();
			}
			reopen(self, host, Reopen::BeforeShow);
			#[cfg(target_os = "linux")]
			host.window().show(false);
		}
		if let Some(lines) = self.session.enable_control_routes() {
			stencil_harness::control::add_source(crate::daemon::ctl::PANE.name, lines);
		}
		self.session.enable_relaunch();
		#[cfg(target_os = "macos")]
		crate::limits::refresh_helper();
		crate::background_profile::start(self.session.settings.background_profiling);
	}

	fn waker(&mut self, wake: Wake) {
		let bus = self.wakes.bus.clone();
		bus.set_wake(wake);
		// Workers keep this bus across driver changes. Do not start a second
		// watcher or register a second window when only the proxy changed.
		if std::mem::replace(&mut self.wakes.connected, true) {
			bus.resync();
			return;
		}
		// The passive producers (files, boards, SQLite, notebooks, runs,
		// canvases, profiles, plugins) and the process views got their wakes
		// in `services::install`.
		#[cfg(desktop)]
		{
			super::windows::carry(self);
			super::cloud::attach(self, bus.waker(Capability::Cloud));
		}
		super::carly::set_wake(self, bus.waker(Capability::Carly));
		let windows = bus.clone();
		super::windows::attach(self, Wake::new(move || windows.wake_window()));
		#[cfg(wasm)]
		crate::web::fonts::set_wake(self, bus.waker(Capability::Fonts));
		#[cfg(wasm)]
		crate::web::embed::set_wake(
			self,
			bus.waker(Capability::Embed),
			bus.waker(Capability::Session),
		);
		self.launch = Launch {
			wake: bus.waker(Capability::Session),
			frames: 0,
			#[cfg(any(target_os = "macos", target_os = "linux", windows))]
			health_timer: false,
			#[cfg(windows)]
			system_title_bar: None,
		};
		bus.resync();
	}

	/// Tern's theme and motion settings pick over the system's. Only the
	/// system appearance and motion feed the views, so only their changes
	/// re-render; the others reach the document's media queries alone. The
	/// color scheme stays the document's: the render applies the shown
	/// look's with its tokens, in one pass behind its cross-fade
	/// (`Tern::apply_theme`).
	fn preferences(&mut self, system: Preferences) -> Preferences {
		if (self.dark, self.system_motion) != (system.dark, system.reduce_motion) {
			self.dark = system.dark;
			self.system_motion = system.reduce_motion;
			self.render();
		}
		Preferences {
			dark: self.ui.preferences().dark,
			reduce_motion: self
				.session
				.settings
				.reduce_motion
				.applies(system.reduce_motion),
			..system
		}
	}

	/// Apply receiver effects even while occluded. Screens draw once at tick.
	fn refresh(&mut self) {
		self.deliver_services();
	}

	fn host_event(&mut self, host: &mut Host, event: &Event) -> bool {
		self.stage.reclaim_terms(&mut self.session);
		self.drain_deferred();
		// The window the user works in sizes the programs it shows, though
		// another one (a phone, a browser) took them meanwhile.
		if matches!(
			event,
			Event::Key { down: true, repeat: false, .. } | Event::PointerDown { .. } | Event::Text(_)
		) {
			self.session.acted();
			// The host's Paste was not what the user did next: nothing waits
			// for it any longer.
			self.input.paste_held = None;
		}
		// A screen block's grabbed pointer: its motion, presses and scrolls
		// are the host's.
		#[cfg(any(target_os = "macos", target_os = "linux", windows))]
		if super::screen::locked_event(self, event) {
			return true;
		}
		if let Event::PointerDown { pos, .. } = event {
			self.input.pressed_at = Some(*pos);
		}
		// An editing command (a dictation app's ⌘V) is for what had the keys
		// before a right-click's menu took them: the menu goes, and the
		// command goes on there.
		if matches!(event, Event::Command(_)) {
			menus::pressed_input(self);
		}
		// Typing on puts away a menu that left the keys in the field (the
		// composer's +); Escape does only that.
		if matches!(event, Event::Key { down: true, .. } | Event::Text(_))
			&& menus::typed(self)
			&& matches!(event, Event::Key { key: Key::Escape, .. })
		{
			return true;
		}
		// The host's own Paste, which a paste one of Tern's controls asked
		// for waited on ([`ask_paste`]).
		if matches!(event, Event::Command(EditCommand::Paste)) && paste_held(self, &*host) {
			return true;
		}
		if matches!(event, Event::Back) {
			return super::keys::back(self);
		}
		// Edit › Paste into Carly's field: files, an image or a long text
		// become her attachments.
		if matches!(event, Event::Command(EditCommand::Paste))
			&& super::carly::attach::takes_paste(self)
		{
			if let Some(reader) = stencil_window::Clipboard::detach(&*host) {
				read_paste(self, reader, Landing::Carly);
			} else {
				super::carly::attach::paste(self, host.clipboard());
				self.render();
			}
			return true;
		}
		// Edit › Copy and Cut while a canvas holds the keys: its selection.
		if let Event::Command(command @ (EditCommand::Copy | EditCommand::Cut)) = event
			&& super::canvas::edit_command(self, *command == EditCommand::Cut)
		{
			return true;
		}
		// Edit › Select All (⌘A) while a terminal grid holds the keys: the
		// composer's text, else the scrollback and screen. Its hidden input
		// field would otherwise take it, selecting nothing that shows.
		if matches!(event, Event::Command(EditCommand::SelectAll))
			&& super::commands::select_all(self)
		{
			self.render();
			return true;
		}
		// The edit menu (iOS) or floating toolbar (Android) over the composer
		// the host's text system reads: its selection. Paste comes through
		// the window's paste ([`Self::paste`]), over the selection too.
		if let Event::Command(
			command @ (EditCommand::Copy | EditCommand::Cut | EditCommand::SelectAll),
		) = event
			&& self
				.session
				.focus_id()
				.is_some_and(|id| super::composer::published(self, id))
			&& super::composer::run(self, *command)
		{
			return true;
		}
		if matches!(event, Event::CloseRequested) {
			return super::guard::window_requested(self);
		}
		false
	}

	fn window_focus(&mut self, focused: bool) {
		self.stage.reclaim_terms(&mut self.session);
		self.drain_deferred();
		self.session.set_window_focused(focused);
		// An inactive window recedes: its glass frosts, its glows rest
		// (`html.inactive` in the sheets).
		let html = self.ui.root();
		self.ui.toggle_class(html, "inactive", !focused);
		// Time out of the window's focus doesn't count towards reading
		// the pane in sight; coming back starts the wait over.
		super::inbox::sync_sight(self);
		super::windows::focus(self, focused);
		// The banners' clocks run while the window is in front.
		super::banners::rearm(self);
		if focused {
			crate::filetree::refresh_status(&self.session);
			super::git::window_focus(self, true);
			#[cfg(target_os = "macos")]
			{
				crate::limits::refresh_helper();
				super::permissions::window_focus(self);
			}
			self.render();
		} else {
			super::git::window_focus(self, false);
			// Keys and buttons held on screens' hosts let go.
			super::screen::window_blurred(self);
			// ⌥'s release goes to whichever window has focus now, as does
			// a tap's.
			tabbar::hold_numbers(self, false);
			self.input.taps = super::keys::Taps::default();
			super::termlinks::modifiers(self, Modifiers::default());
			super::file::window_blurred(self);
			super::carly::dictate::window_blurred(self);
			super::surface::hold::window_blurred(self);
			// The lock badge goes with the window's focus, as do the
			// traffic lights' colors.
			super::secure::sync(self);
			super::csd::sync(self);
			#[cfg(any(target_os = "macos", target_os = "linux", windows))]
			super::quick::blurred(self);
		}
	}

	/// Edit › Paste while a canvas holds the keys: its own shapes, Apple
	/// Freeform's, tldraw's, an image or text land on it. While the draft editor
	/// has them, its program attaches files and a picture ([`paste_draft`]).
	/// While a grid has them, the pane's paste ([`paste_pane`]): files,
	/// text over the composer's selection, an image to a program that reads
	/// pastes; a middle click on the grid pastes the primary selection the
	/// same way.
	fn paste(&mut self, clipboard: &dyn stencil_window::Clipboard) -> bool {
		self.stage.reclaim_terms(&mut self.session);
		self.drain_deferred();
		// The system clipboard waits on the app that copied: what reads more
		// than the text reads it off the UI thread ([`read_paste`]); a grid's
		// and a draft's paste take their own routes there.
		if (super::canvas::takes_paste(self) || super::file::takes_markdown(self))
			&& let Some(reader) = clipboard.detach()
		{
			read_paste(self, reader, Landing::Doc);
			return true;
		}
		paste_doc(self, clipboard)
	}

	fn tick(&mut self, now_ms: f64) -> bool {
		let _span = tracing::trace_span!("view_tick").entered();
		#[cfg(any(target_os = "macos", target_os = "linux", windows))]
		let waiting_for_interactive = if self.launch.health_timer || !crate::launch_guard::pending() {
			false
		} else if stencil_window::perf::interactive() {
			self.launch.health_timer = true;
			self
				.ui
				.after_for(self.stage.root(), crate::launch_guard::HEALTHY_MS, |_| {
					crate::launch_guard::healthy();
				});
			false
		} else {
			true
		};
		#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
		let waiting_for_interactive = false;
		self.stage.reclaim_terms(&mut self.session);
		self.drain_deferred();
		// Frames without a host turn (headless sessions) publish here.
		super::keys::refresh(self);
		self.stage.begin_tick();
		if self.replica_feel.take() {
			super::touch::haptic(self, super::touch::Haptic::Light);
		}
		let launching = self.launch.frames < 2;
		if launching {
			// The first frame is this one's predecessor: start the shells.
			self.launch.frames += 1;
			if self.launch.frames == 2 {
				self.session.set_wake(std::mem::take(&mut self.launch.wake));
				self.render();
			}
		}
		// The daemon settling and pane exits arrive by session wake. They
		// release launch work and the permissions guide below.
		#[cfg(native)]
		if self.whats_new.is_some()
			&& self.session.local_settled()
			&& let Some(text) = self.whats_new.take()
		{
			self.whats_new = super::file::seeded_note(self, text).err();
		}
		#[cfg(target_os = "macos")]
		super::permissions::tick(self);
		#[cfg(native)]
		if !self.plugins.settled() && self.session.local_settled() {
			crate::plugins::window_start(self);
		}
		// Output past the last poll's parse budget: parse the next share now,
		// draw it this frame, and ask for another.
		let backlogged = self.session.backlogged();
		if backlogged {
			self.resume_session();
		}
		self.render_stale_screens();
		// Releasing a press catches up a stale palette. Viewport changes
		// select the phone shell. Input and queued focus handlers recheck
		// the keyboard and the inbox even when no render took place.
		palette::tick(self);
		super::phone::follow(self);
		super::sidebar::sync_width(self);
		super::inbox::sync_sight(self);
		super::canvas::tick(self);
		super::annotate::follow(self);
		#[cfg(desktop)]
		super::background::tick(self);
		// An occlusion change is an app-frame cause even if no DOM changed.
		super::procs::tick(self);
		#[cfg(native)]
		crate::plugins::cx::cap::visibility(self);
		super::widgets::tick(self);
		let stage = stage::tick(self);
		let plane = super::workplane::tick(self);
		let pip = super::pip::tick(self);
		let peek = peek::tick(self);
		let park = super::park::tick(self);
		let git = super::git::tick(self, now_ms);
		#[cfg(any(target_os = "macos", target_os = "linux", windows))]
		let quick = super::quick::tick(self, now_ms);
		#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
		let quick = false;
		stage
			|| plane
			|| pip
			|| peek
			|| park
			|| git
			|| quick
			|| launching
			|| backlogged
			|| waiting_for_interactive
	}

	fn frame_clock(&mut self, now_ms: f64) {
		// A headless session's plugin workers follow app time on every frame,
		// even while document time is frozen; real-time clocks ignore it.
		#[cfg(desktop)]
		self.tick_plugin_clock(now_ms);
		#[cfg(not(desktop))]
		let _ = now_ms;
		// Native devtools serve also ticks it; the meter counts each
		// document timestamp only once.
		#[cfg(feature = "devtools")]
		stencil_devtools::fps::tick(&mut self.ui);
	}

	fn app_frame_pending(&self) -> bool {
		#[cfg(any(target_os = "macos", target_os = "linux", windows))]
		if super::quick::follows_frame(self) {
			return true;
		}
		stage::frame_pending(self)
	}

	/// The host halves' timers a headless session's clock made due, until
	/// they ran and what they sent is in the panes.
	#[cfg(desktop)]
	fn clock_work(&mut self) -> bool {
		self.session.plugin_clock_work()
	}

	/// The post-layout work of every frame: the stage's size and grids,
	/// surfaces, the overview's and the parked panes' captures, and queued
	/// face fits.
	fn fit(&mut self, _now_ms: f64) -> bool {
		let _span = tracing::trace_span!("view_fit").entered();
		self.stage.reclaim_terms(&mut self.session);
		self.drain_deferred();
		stage::fit_floor(self);
		stage::fit(self);
		// Below the banners, which placed themselves in the stage's fit.
		super::needs::place(self);
		super::pip::fit(self);
		tabbar::follow(self);
		// The lead's width is current: the Files views see whether the band
		// over the pane has room for them.
		super::files::band::fit(self);
		// The cards over the tabs and the widgets, beside what they tell
		// about as it ends up laid out (the strip followed its scroll).
		super::tabcard::fit(self);
		super::dock::fit(self);
		// The find bar and tab fades follow measured geometry and scroll,
		// including when only the document moved.
		super::find::follow(self);
		// The phone marks links in the rows the grids now show.
		super::termlinks::fit(self);
		// A page that crashed drawing gets the phone's crash bar.
		let crashed = super::term_run::follow_crash(self);
		let fitting_screen = super::screen::fit(self);
		// The grids followed their scroll: one at the top of what its pane
		// holds asks for older scrollback.
		self.session.want_scrolled_history();
		peek::fit(self);
		super::park::fit(self);
		super::deck::fit_faces(self);
		// Last: whether this frame draws anyway is known once the fits wrote.
		super::thumbs::retire(self);
		crashed || fitting_screen
	}

	fn sync(&mut self, host: &mut Host) {
		#[cfg(target_os = "macos")]
		{
			self.desktop.report.refresh_hz = Some(host.refresh_hz());
		}
		self.turn(host);
		// The turn is over, whatever it last looked at: panes parsing in the
		// background parse on.
		self.session.release_screens();
	}

	fn backdrop(&self) -> Backdrop {
		backdrop(&self.session.settings)
	}

	fn document_frame_done(&mut self) {
		self.stage.reclaim_terms(&mut self.session);
		self.session.release_screens();
	}
}

impl HasSystem for Tern {
	fn system(&mut self) -> &mut System {
		&mut self.system
	}

	fn system_event(&mut self, event: &SystemEvent) {
		self.stage.reclaim_terms(&mut self.session);
		self.edited();
		match event {
			SystemEvent::OpenFiles(paths) => {
				super::file::open_files(self, paths);
				return;
			},
			#[cfg(native)]
			SystemEvent::Received(paths) => {
				super::received::received(self, paths);
				return;
			},
			// A browser tab never gets one: each page is its own instance.
			#[cfg(native)]
			SystemEvent::SecondInstance { args, cwd } => {
				super::world::second_launch(self, args, cwd);
				return;
			},
			// A heartbeat alert's notification: Carly shows what she found.
			SystemEvent::NotificationClicked { id, .. } if id == super::carly::NOTIFICATION => {
				super::carly::open(self);
				return;
			},
			// A plugin's notification (`cx:notify`): Tern comes forward on
			// the block it named and the plugin hears the click.
			#[cfg(native)]
			SystemEvent::NotificationClicked { id, .. }
				if super::notices::plugin_clicked(self, id) =>
			{
				return;
			},
			// An agent's notification: Tern comes forward on its pane.
			SystemEvent::NotificationClicked { id, action }
				if super::notices::clicked(self, id, action.as_deref()) =>
			{
				return;
			},
			// A host's pushed notification, or a tap on its live surface
			// (`<grant>.activity`): its session opens on the pane, whatever
			// button the click names (only what this window posted answers
			// an approval).
			#[cfg(native)]
			SystemEvent::NotificationClicked { id, .. } if super::push::clicked(self, id) => {
				return;
			},
			// The system's push token, or why a phone has none.
			#[cfg(native)]
			SystemEvent::PushToken(token) => {
				super::push::token(self, token);
				return;
			},
			// A live activity's push token, or that it is gone.
			#[cfg(native)]
			SystemEvent::LiveActivityToken { id, token } => {
				super::push::live_token(self, id.as_deref(), token.as_deref());
				return;
			},
			// Allow or Deny on a host's live activity: the host hears
			// through the push gateway, connected or not.
			#[cfg(native)]
			SystemEvent::LiveActivityAnswer { id, ask, answer } => {
				super::push::answered(self, id, ask, answer);
				return;
			},
			// The system is short of memory: what is out of sight lets go of
			// its views and pictures, and comes back as it shows.
			SystemEvent::Power(stencil_platform::PowerEvent::LowMemory) => {
				super::stage::shed(self);
				return;
			},
			// A phone's app came to the front or left it: what posts follows.
			SystemEvent::AppPhase(phase) => {
				super::notices::phase(self, *phase);
				return;
			},
			SystemEvent::GlobalShortcut(accelerator)
				if super::windows::hotkey_pressed(self, *accelerator) =>
			{
				return;
			},
			// A registered link: a "Connect from mobile" code pairs, a link to
			// an omp session comes back to it, one to a host's window
			// (`tern remote attach`) shows it; any other opens as a link in
			// the focused pane would.
			SystemEvent::OpenUrl(url) => {
				#[cfg(native)]
				if super::received::open_url(url) || super::pair::open_url(self, url) {
					return;
				}
				#[cfg(desktop)]
				if super::session_link::open_url(self, url) || super::hosts::open_url(self, url) {
					return;
				}
				let focus = self.session.focus_id().unwrap_or_default();
				super::open_url(self, focus, url, stencil_ui::Modifiers::default());
				return;
			},
			_ => {},
		}
		let SystemEvent::Failed { call, error } = event else {
			return;
		};
		let title = match call {
			// A blocked background notification shouldn't become an in-app alert,
			// nor a sound on a computer without audio output.
			Call::Notify(_) | Call::PlaySound(_) => return,
			Call::OpenPath(_) => stencil_i18n::tr!("core.window.could_not_open_the_file"),
			Call::OpenUrl(_) => stencil_i18n::tr!("core.window.could_not_open_the_link"),
			Call::RegisterShortcut(_) => {
				stencil_i18n::tr!("core.window.could_not_set_the_global_hotkey")
			},
			_ => stencil_i18n::tr!("core.window.the_system_refused"),
		};
		stencil_kit::toast_level(
			&mut self.ui,
			stencil_kit::ToastLevel::Error,
			&title,
			&error.to_string(),
		);
	}
}

impl GpuPolicy for Tern {
	fn opened(&mut self, info: &stencil_ui::gfx::GpuInfo) {
		#[cfg(native)]
		super::hangs::attach(self);
		#[cfg(desktop)]
		crate::crash::gpu(info);
		// Record the actual adapter, not the renderer setting that requested it.
		#[cfg(any(target_os = "macos", target_os = "linux", windows))]
		crate::launch_guard::opened(info);
		super::prefs::set_gpu(self, info);
	}

	fn surface_opaque(&mut self) {
		super::picker::set_opaque_surface(self);
	}

	#[cfg(native)]
	fn hung(&mut self, info: &stencil_ui::gfx::GpuInfo, hangs: u64) {
		super::hangs::stopped(self, info, hangs);
	}

	#[cfg(native)]
	fn lost(&mut self, info: &stencil_ui::gfx::GpuInfo, reason: Option<&str>) {
		super::hangs::lost(self, info, reason);
	}

	// The refused window dropped its daemon connection without closing for
	// good, so the daemon keeps its sessions and the next launch reopens it.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn refused(&mut self, _info: &stencil_ui::gfx::GpuInfo, refusal: stencil_window::Refusal) {
		let why = match refusal {
			stencil_window::Refusal::OutOfMemory => {
				stencil_i18n::tr!("core.window.the_gpu_ran_out_of_memory")
			},
			stencil_window::Refusal::Failed => {
				stencil_i18n::tr!("core.window.the_gpu_couldn_t_set_it_up")
			},
		};
		stencil_kit::toast_level(
			&mut self.ui,
			stencil_kit::ToastLevel::Error,
			&stencil_i18n::tr!("core.window.a_window_couldn_t_open"),
			&stencil_i18n::tr!(
				"core.window.why_its_sessions_keep_running_and_reopen_at_the",
				why = why.as_ref()
			),
		);
	}

	fn render_options(&mut self) -> RenderOptions {
		self.session.settings.render_options()
	}
}

impl stencil_webview::HasWebViews for Tern {
	fn web_calls(&mut self) -> Option<&mut WebCalls> {
		Some(self.automation.web_calls())
	}

	fn web_report(&mut self, node: stencil_ui::NodeId, report: WebReport) {
		self.stage.reclaim_terms(&mut self.session);
		if super::find::page_answered(self, &report) {
			return;
		}
		super::automation::report(self, node, report);
	}
}

impl Tern {
	/// One window turn of [`Doc::sync`], before the session releases its
	/// screens.
	fn turn(&mut self, host: &mut Host) {
		let _span = tracing::trace_span!("view_sync").entered();
		self.stage.reclaim_terms(&mut self.session);
		self.drain_deferred();
		// What the next input's handlers claim for the keymap, as the app
		// now stands.
		super::keys::refresh(self);
		{
			#[cfg(any(target_os = "macos", target_os = "linux", windows))]
			if std::mem::take(&mut self.close_window) {
				keep_place(self, host);
				host.close();
				return;
			}
			// The window runs to the screen's foot, under the home indicator,
			// its content keeping out of its reach; the phone shell's runs up
			// to its top edge too, under the status bar, so the strip there is
			// the window card's (it shrinks with the card as the drawer opens).
			#[cfg(not(hosts))]
			{
				host.set_under_home_indicator(true);
				set_home_indicator(self, host.home_indicator());
				host.set_under_status_bar(super::phone::on(self));
				set_status_bar(self, host.status_bar());
				#[cfg(target_os = "ios")]
				set_overscan(self, host.overscan());
			}
			let lights =
				tabbar::titlebar_height(super::shell::chrome(self), super::zoom::factor(self));
			if self.lights != Some(lights) {
				self.lights = Some(lights);
				host.set_titlebar_height(lights);
			}
			// Apply a late welcome where the server can place the window.
			// Keep its size for the next launch and its full place as it
			// quits ([`keep_place`]). The quick terminal places itself.
			#[cfg(native)]
			if !self.is_quick() {
				reopen(self, host, Reopen::Shown);
				let size = host.size();
				if self.session.set_window_place(DSize::from(size), None, None) {
					self.session.publish();
				}
			}
			// A paste one of Tern's own controls asked for (a menu's row, the
			// palette, a tile): read now, or where the clipboard is the host's
			// to hand over, once its own Paste is chosen.
			if self.input.paste.is_some() || self.tree.ops.paste_pending {
				if self.ui.host_config().caps.guarded_clipboard {
					ask_paste(self);
				} else {
					paste_asked(self, &*host);
				}
			}
			super::git::host_sync(self);
			#[cfg(native)]
			super::daemon::ask(self);
			// Before the window brings the web views in step.
			super::browser::sync(self);
			super::automation::sync(self, host);
			super::windows::sync(self, host);
			// The pointer lock of a grab, the full screen of a screen block.
			#[cfg(any(target_os = "macos", target_os = "linux", windows))]
			super::screen::host_sync(self, host);
			// A click on an agent's notification brings this window, the one
			// holding its pane, in front of Tern's others.
			let raise = super::notices::take_raise(self);
			#[cfg(any(target_os = "macos", target_os = "linux", windows))]
			if raise && self.is_quick() {
				super::quick::reveal(self);
			} else if raise {
				host.window().show(true);
			}
			#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
			let _ = raise;
			#[cfg(any(target_os = "macos", target_os = "linux", windows))]
			super::clawdi::sync(self, host);
			#[cfg(any(target_os = "macos", target_os = "linux", windows))]
			if super::quick::sync(self, host) {
				return;
			}
			#[cfg(any(target_os = "macos", target_os = "linux", windows))]
			if !self.is_quick() && super::csd::apply(self, host) {
				return;
			}
			#[cfg(windows)]
			if !self.is_quick() {
				let want = self.session.settings.system_title_bar;
				if self.launch.system_title_bar != Some(want) {
					self.launch.system_title_bar = Some(want);
					self.bar.set_bar(menu_bar(self));
				}
			}
			// Each window quits once: the host may still deliver events (each
			// syncing again) while its window goes away, and a second pass would
			// relaunch twice. The window that asked quits last, the update's
			// install or relaunch with it.
			let asked = std::mem::take(&mut self.quit);
			match super::windows::quitting(self, asked) {
				Quit::No => {},
				Quit::Own => {
					#[cfg(any(target_os = "macos", target_os = "linux", windows))]
					keep_place(self, host);
					quit(self, false);
					// Its key free at once, not as the process exits.
					#[cfg(desktop)]
					super::windows::leave_daemon(self);
				},
				Quit::Last => {
					// Before an update's relaunch starts the Tern that reads it.
					#[cfg(any(target_os = "macos", target_os = "linux", windows))]
					keep_place(self, host);
					quit(self, true);
					#[cfg(desktop)]
					super::windows::leave_daemon(self);
					host.quit();
				},
				Quit::App => host.quit(),
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use std::{
		thread,
		time::{Duration, Instant},
	};

	use stencil_ui::HostRequest;
	use stencil_window::ClipboardData;

	use super::*;
	use crate::{session::Session, settings::Settings};

	/// Polls `app` until the focused pane's terminal passes `done`.
	fn until(app: &mut Tern, what: &str, done: impl Fn(&stencil_term::Terminal) -> bool) {
		let deadline = Instant::now() + Duration::from_secs(10);
		loop {
			let _ = app.session.poll();
			if app
				.session
				.focused()
				.and_then(|p| p.term.as_ref())
				.is_some_and(&done)
			{
				return;
			}
			assert!(Instant::now() < deadline, "never: {what}");
			thread::sleep(Duration::from_millis(20));
		}
	}

	/// The menu bar, under every keymap preset (tmux's with its prefix on
	/// ⌃A too) and with Ctrl and ⌘ swapped or not, has no item AppKit would
	/// match on a Control chord of a letter: ⌃A, ⌃E, ⌃K, ⌃U, ⌃W stay the
	/// program's.
	#[cfg(target_os = "macos")]
	#[test]
	fn no_menu_item_takes_a_control_letter() {
		use stencil_platform::menu::{Entry, Target, resolve};

		/// The labels of `entries`' items whose key equivalent is a bare
		/// Control chord (⇧ or ⌥ besides it, no ⌘) on a letter.
		fn control_letters(entries: &[Entry], out: &mut Vec<String>) {
			for entry in entries {
				match entry {
					Entry::Item(item) => {
						let Some(accel) = item.accelerator else {
							continue;
						};
						let m = accel.mods;
						let letter =
							matches!(accel.key, stencil_platform::Key::Char(c) if c.is_alphabetic());
						if letter && m.ctrl && !m.shortcut && !m.meta {
							out.push(format!("{} ({accel})", item.label));
						}
					},
					Entry::Branch(branch) => control_letters(&branch.entries, out),
					_ => {},
				}
			}
		}

		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		for preset in crate::settings::KeymapPreset::ALL {
			for (swap, prefix) in [(false, "ctrl+b"), (true, "ctrl+b"), (false, "ctrl+a")] {
				let s = &mut app.session.settings;
				(s.keymap, s.swap_ctrl_cmd, s.keymap_prefix) = (preset, swap, prefix.to_owned());
				super::super::keys::apply(&mut app);
				let bar = menu_bar(&app).expect("macOS has a menu bar");
				let mut taken = Vec::new();
				control_letters(&resolve(&bar, Target::Mac, "Tern"), &mut taken);
				assert!(taken.is_empty(), "{preset:?} swap={swap} prefix={prefix}: {taken:?}");
			}
		}
	}

	/// Control chords on letters typed into a focused pane are consumed (so
	/// no menu key equivalent sees them) and reach the program as their
	/// control bytes: ⌃A (tmux's prefix) as 0x01, ⌃E, ⌃K, ⌃U, ⌃W, ⌃B.
	#[test]
	fn control_letters_reach_the_program() {
		use stencil_ui::{Key, Physical};

		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		super::super::keys::apply(&mut app);
		until(&mut app, "the shell started", |_| true);
		let pane = app.session.focus_id().expect("the first tab's pane");
		let term = app.session.pane_mut(pane).and_then(|p| p.term.as_mut());
		term
			.expect("the shell's terminal")
			.write(b"stty raw -echo; echo re''ady; exec cat -v\r");
		until(&mut app, "cat running", |t| t.screen().scrollback_text().contains("ready"));
		app.render();
		super::super::stage::focus_grid(&mut app);
		assert_eq!(super::super::composer::focused_grid(&app), Some(pane), "the grid has focus");
		// The Control key as this host reports it (a PC's is `primary`).
		let ctrl = stencil_ui::Held { ctrl: true, ..Default::default() }
			.modifiers(app.session.settings.keyboard().keymap());
		for c in ['a', 'e', 'k', 'u', 'w', 'b'] {
			let (code, unshifted) = Key::Char(c).us_physical();
			let down = InputEvent::KeyDown {
				key:      Key::Char(c),
				mods:     ctrl,
				repeat:   false,
				physical: Physical { code, unshifted },
			};
			assert!(Doc::ui(&mut app).handle_input(down), "⌃{c} consumed");
		}
		app.stage.reclaim_terms(&mut app.session);
		until(&mut app, "the control bytes", |t| {
			t.screen().scrollback_text().contains("^A^E^K^U^W^B")
		});
	}

	#[test]
	fn copied_files_are_offered_as_a_uri_list() {
		let data = ClipboardData {
			text: Some(String::from("a b.txt")),
			files: vec![std::path::PathBuf::from("/tmp/a b.txt"), std::path::PathBuf::from("/x")],
			..ClipboardData::default()
		};
		let list = b"file:///tmp/a%20b.txt\r\nfile:///x\r\n".to_vec();
		let (urls, picture) = flavors(data, PictureAs::Copied);
		assert_eq!(urls, [(String::from("text/uri-list"), list)]);
		assert!(matches!(picture, Picture::None), "a copied file's icon is no picture");
		let (none, picture) = flavors(ClipboardData::default(), PictureAs::Copied);
		assert!(none.is_empty(), "text alone needs no flavor");
		assert!(matches!(picture, Picture::None));
	}

	/// omp turns pasted HTML into Markdown and attachments, so it is offered.
	#[test]
	fn styled_text_is_offered_as_html() {
		let data = ClipboardData {
			text: Some(String::from("a b")),
			html: Some(String::from("<b>a</b> b")),
			..ClipboardData::default()
		};
		let (html, picture) = flavors(data, PictureAs::Copied);
		assert_eq!(html, [(String::from("text/html"), b"<b>a</b> b".to_vec())]);
		assert!(matches!(picture, Picture::None));
	}

	#[test]
	fn pane_paste_forwards_richtext_with_or_without_html() {
		let rich = br#"{"v":1,"parts":[{"type":"secret","id":"named"}]}"#;
		for with_html in [false, true] {
			let html = "<span>@s:named</span>";
			let data = pane_data(&ClipboardData {
				html: with_html.then(|| html.to_owned()),
				custom: vec![(String::from(tern_surface::OMP_RICHTEXT_FLAVOR), rich.to_vec())],
				..ClipboardData::default()
			});
			let (rest, picture) = flavors(data, PictureAs::Copied);
			let expected: Vec<_> = with_html
				.then_some(("text/html", html.as_bytes()))
				.into_iter()
				.chain([(tern_surface::OMP_RICHTEXT_MIME, rich.as_slice())])
				.collect();
			let actual: Vec<_> = rest
				.iter()
				.map(|(kind, bytes)| (kind.as_str(), bytes.as_slice()))
				.collect();
			assert_eq!(actual, expected);
			assert!(matches!(picture, Picture::None));
		}
	}

	/// A copied file's icon is not offered as a pasted image.
	#[test]
	fn copied_files_are_not_offered_as_their_icon() {
		let icon = stencil_window::Image {
			width:    1,
			height:   1,
			scale:    1.0,
			pixels:   std::sync::Arc::from([stencil_color::Rgba8([0, 0, 0, 255])]),
			template: false,
		};
		let kinds = |data: ClipboardData, picture: PictureAs| -> Vec<String> {
			flavors(data, picture)
				.0
				.into_iter()
				.map(|(kind, _)| kind)
				.collect()
		};
		let copied = ClipboardData {
			image: Some(icon.clone()),
			files: vec![std::path::PathBuf::from("/tmp/a.csv")],
			custom: vec![(String::from("public.png"), png(1, 1))],
			..ClipboardData::default()
		};
		assert_eq!(kinds(copied.clone(), PictureAs::Copied), ["text/uri-list"]);
		assert_eq!(kinds(copied, PictureAs::Png), ["text/uri-list"]);
		// An image alone is still offered: as a PNG to the host that saves it
		// for a program reading no pastes, encoded off the UI thread.
		let image = ClipboardData { image: Some(icon), ..ClipboardData::default() };
		assert!(kinds(image.clone(), PictureAs::Png).is_empty(), "the picture comes apart");
		assert!(matches!(
			flavors(image, PictureAs::Png).1,
			Picture::Work(Job::Encode(Encode::Pixels(_)))
		));
	}

	/// The picture a paste hands on, encoding a job as its worker would.
	fn resolved(picture: Picture) -> Option<(String, Vec<u8>)> {
		match picture {
			Picture::None => None,
			Picture::Ready(mime, bytes) => Some((mime, bytes)),
			Picture::Work(Job::Encode(job)) => encode(job),
			Picture::Work(Job::Draw(_)) | Picture::Running => {
				unreachable!("no render job is running here")
			},
		}
	}

	/// A `width × height` PNG of opaque pixels.
	fn png(width: u32, height: u32) -> Vec<u8> {
		let pixels = vec![stencil_color::Rgba8([9, 8, 7, 255]); (width * height) as usize];
		let mut png = Vec::new();
		stencil_image::encode_png(width, height, &pixels, &mut png).expect("a PNG");
		png
	}

	/// An image of `pixels`, `width` to a row.
	fn image(width: u32, pixels: &[stencil_color::Rgba8]) -> stencil_window::Image {
		stencil_window::Image {
			width,
			height: pixels.len() as u32 / width,
			scale: 1.0,
			pixels: std::sync::Arc::from(pixels),
			template: false,
		}
	}

	/// A program that reads pastes gets the picture's own bytes, by what
	/// they are, not by what the clipboard calls them.
	#[test]
	fn a_copied_picture_is_pasted_as_it_was_copied() {
		let paste = |copied, decoded| resolved(paste_picture(copied, decoded, PictureAs::Copied));
		let jpeg = &[0xff, 0xd8, 0xff, 0xe0, 0, 0x10, b'J', b'F', b'I', b'F'][..];
		let decoded = image(1, &[stencil_color::Rgba8([1, 2, 3, 255])]);
		// The contents count, not the name. A JPEG alone is not re-encoded.
		let copied = vec![(String::from("image/png"), jpeg.to_vec())];
		assert_eq!(
			paste(copied, Some(decoded.clone())),
			Some((String::from("image/jpeg"), jpeg.to_vec()))
		);
		// A browser may put a PNG preview after the original GIF or WebP.
		for (original, mime) in
			[(&b"GIF89a\x01\0\x01\0"[..], "image/gif"), (&b"RIFF\x04\0\0\0WEBPVP8 "[..], "image/webp")]
		{
			let copied =
				vec![(mime.to_owned(), original.to_vec()), (String::from("public.png"), png(1, 1))];
			assert_eq!(paste(copied, None), Some((mime.to_owned(), original.to_vec())));
		}
		let copied = vec![(String::from("public.png"), b"not a picture".to_vec())];
		assert_eq!(paste(copied, Some(decoded)).expect("decoded fallback").0, "image/png");
		assert_eq!(paste(Vec::new(), None), None);
	}

	/// A program that reads no pastes gets a PNG its host saves: a copied PNG
	/// goes as it is, else a copied picture in another type is decoded and
	/// written out, else the decoded image is encoded.
	#[test]
	fn a_png_is_handed_on_for_a_program_that_reads_no_pastes() {
		let paste = |copied, decoded| resolved(paste_picture(copied, decoded, PictureAs::Png));
		let original = png(2, 2);
		let mut jpeg = Vec::new();
		stencil_image::encode_jpeg(2, 2, &[stencil_color::Rgba8([9, 8, 7, 255]); 4], 90, &mut jpeg)
			.expect("a JPEG");
		let copied = vec![
			(String::from("public.jpeg"), jpeg.clone()),
			(String::from("public.png"), original.clone()),
		];
		assert_eq!(paste(copied, None), Some((String::from("image/png"), original)));
		let back = stencil_image::decode(stencil_image::Format::Jpeg, &jpeg, LIMITS).expect("a JPEG");
		let copied = vec![(String::from("public.jpeg"), jpeg)];
		let (mime, bytes) = paste(copied, None).expect("it encodes");
		assert_eq!(mime, "image/png");
		assert_eq!(
			stencil_image::decode(stencil_image::Format::Png, &bytes, LIMITS).expect("a PNG"),
			back
		);
	}

	/// Lossless PNG wins over JPEG in either order, even for a big picture.
	#[test]
	fn a_png_is_preferred_over_jpeg_in_either_clipboard_order() {
		let mut big = png(1, 1);
		big.resize((4 << 20) + 1, 0);
		for original in [png(1, 1), big] {
			for jpeg_first in [true, false] {
				let mut copied = vec![
					(String::from("public.png"), original.clone()),
					(String::from("public.jpeg"), vec![0xff, 0xd8, 0xff, 0xe0, 0, 0x10]),
				];
				if jpeg_first {
					copied.swap(0, 1);
				}
				let (mime, bytes) =
					resolved(paste_picture(copied, None, PictureAs::Copied)).expect("a picture");
				assert_eq!(mime, "image/png");
				assert_eq!(bytes, original);
			}
		}
	}

	/// Bitmap-only clipboards preserve every pixel and the logical size,
	/// including transparency and high-detail opaque pictures.
	#[test]
	fn a_decoded_picture_keeps_every_pixel_and_its_density() {
		let round_trip = |width, pixels: &[stencil_color::Rgba8]| {
			let mut image = image(width, pixels);
			image.scale = 2.0;
			let height = image.height;
			let (mime, bytes) = resolved(paste_picture(Vec::new(), Some(image), PictureAs::Copied))
				.expect("it encodes");
			assert_eq!(mime, "image/png");
			let info = stencil_image::info(&bytes).expect("metadata");
			assert_eq!(info.density.map(f32::round), Some(144.0));
			let back =
				stencil_image::decode(stencil_image::Format::Png, &bytes, LIMITS).expect("it decodes");
			assert_eq!((back.width, back.height), (width, height));
			assert_eq!(back.pixels, pixels);
		};
		round_trip(2, &[
			stencil_color::Rgba8([200, 10, 10, 123]),
			stencil_color::Rgba8([0, 0, 0, 0]),
		]);
		let mut seed = 0x2545_f491_u32;
		let noise: Vec<_> = (0..1400 * 1400)
			.map(|_| {
				seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
				let [r, g, b, _] = seed.to_be_bytes();
				stencil_color::Rgba8([r, g, b, 255])
			})
			.collect();
		round_trip(1400, &noise);
	}

	/// An app whose pane shows all it is sent (`cat -v`) and takes pastes
	/// bracketed.
	fn showing_pastes() -> Tern {
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(Wake::Noop);
		until(&mut app, "the shell started", |_| true);
		let script = "stty raw -echo; printf '\\033[?2004h'; exec cat -v\r";
		let pane = app.session.focus_id().expect("the first tab's pane");
		let term = app.session.pane_mut(pane).and_then(|p| p.term.as_mut());
		term.expect("the shell's terminal").write(script.as_bytes());
		until(&mut app, "bracketed paste on", |t| t.screen().bracketed_paste());
		app
	}

	/// Where the clipboard is the host's to hand over (iOS), a paste one of
	/// Tern's own controls asks for reads nothing: it asks the host for its
	/// Paste, where the control was pressed, and waits. That Paste carries
	/// it out where it was asked for, once.
	#[test]
	fn a_paste_waits_for_the_hosts_own_where_the_clipboard_is_guarded() {
		let mut app = showing_pastes();
		app.input.pressed_at = Some(stencil_ui::gfx::Vec2::new(77.0, 390.0));
		app.input.paste = Some(super::super::Paste::Pane);
		ask_paste(&mut app);
		assert_eq!(app.input.paste, None, "nothing is read yet");
		let mut asked = Vec::new();
		app.ui.drain_host_requests(&mut asked);
		let paste_alone = EditMenu {
			rect: stencil_ui::gfx::Rect::new(77.0, 390.0, 0.0, 0.0),
			paste: true,
			..EditMenu::default()
		};
		assert!(
			asked
				.iter()
				.any(|request| matches!(request, HostRequest::EditMenu(menu) if *menu == paste_alone)),
			"the host's edit menu, Paste alone, at the press: {asked:?}"
		);
		let hi = ClipboardData { text: Some(String::from("hi")), ..ClipboardData::default() };
		assert!(paste_held(&mut app, &hi));
		until(&mut app, "the text pasted", |t| {
			t.screen().scrollback_text().contains("^[[200~hi^[[201~")
		});
		assert!(!paste_held(&mut app, &hi), "one Paste, one paste");
	}

	#[test]
	fn a_clipboard_without_text_still_pastes_into_the_pane() {
		let mut app = showing_pastes();
		// An image-only clipboard (no text) is an empty bracketed paste the
		// program can answer by reading the image itself.
		paste(&mut app, super::super::Paste::Pane, &ClipboardData::default());
		until(&mut app, "an empty bracketed paste", |t| {
			t.screen().scrollback_text().contains("^[[200~^[[201~")
		});
		let hi = ClipboardData { text: Some(String::from("hi")), ..ClipboardData::default() };
		paste(&mut app, super::super::Paste::Pane, &hi);
		until(&mut app, "the text pasted", |t| {
			t.screen().scrollback_text().contains("^[[200~hi^[[201~")
		});
	}

	/// A system clipboard holding `text` whose reads wait for `gate` to
	/// close (a few seconds at most): an app that copied and stopped
	/// answering.
	#[derive(Clone)]
	struct Stalled {
		gate: flume::Receiver<()>,
		text: &'static str,
	}

	impl Stalled {
		fn wait(&self) {
			let _ = self.gate.recv_timeout(Duration::from_secs(3));
		}
	}

	impl stencil_window::Clipboard for Stalled {
		fn text(&self) -> Option<String> {
			self.wait();
			Some(self.text.to_owned())
		}

		fn data(&self) -> ClipboardData {
			self.wait();
			ClipboardData { text: Some(self.text.to_owned()), ..ClipboardData::default() }
		}

		fn types(&self) -> Vec<String> {
			Vec::new()
		}

		fn flavors(&self, _types: &[&str]) -> Vec<(String, Vec<u8>)> {
			Vec::new()
		}

		fn detach(&self) -> Option<Box<dyn stencil_window::Clipboard + Send>> {
			Some(Box::new(self.clone()))
		}
	}

	/// Pastes from an app that stopped answering return to the UI at once
	/// and land in the pane, in order, once the clipboard answers.
	#[test]
	fn a_stalled_clipboard_pastes_once_it_answers() {
		let mut app = showing_pastes();
		let (answer, gate) = flume::bounded::<()>(0);
		let started = Instant::now();
		for text in ["one", "two"] {
			paste(&mut app, super::super::Paste::Pane, &Stalled { gate: gate.clone(), text });
		}
		assert!(started.elapsed() < Duration::from_secs(1), "the pastes waited on the clipboard");
		let shown = |app: &mut Tern| {
			app.ui.drain_work();
			app.drain_deferred();
			let _ = app.session.poll();
			app.session
				.focused()
				.and_then(|p| p.term.as_ref())
				.map_or_default(|t| t.screen().scrollback_text())
		};
		thread::sleep(Duration::from_millis(200));
		assert!(!shown(&mut app).contains("^[[200~"), "nothing lands before the clipboard answers");
		drop(answer);
		let deadline = Instant::now() + Duration::from_secs(10);
		loop {
			let text = shown(&mut app);
			if text.contains("^[[200~one^[[201~^[[200~two^[[201~") {
				break;
			}
			assert!(Instant::now() < deadline, "never pasted in order: {text}");
			thread::sleep(Duration::from_millis(20));
		}
	}

	/// A window reopens where it was while a display still shows enough of
	/// its top to drag it by, else where the system opens it.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	#[test]
	fn a_window_reopens_where_a_display_still_shows_its_top() {
		let display = |x: f32, w: f32, h: f32| Display {
			frame:     Rect::new(x, 0.0, w, h),
			work_area: Rect::new(x, 25.0, w, h - 25.0),
			scale:     2.0,
			primary:   x == 0.0,
		};
		let main = display(0.0, 1920.0, 1080.0);
		let both = [main, display(1920.0, 2560.0, 1440.0)];
		let at = |x: f32, y: f32| Rect::new(x, y, 1280.0, 800.0);
		assert!(draggable(at(2200.0, 100.0), &both), "on the second display");
		assert!(!draggable(at(2200.0, 100.0), &[main]), "its display is gone");
		// A maximized window's resize border hangs above the work area.
		assert!(draggable(at(-8.0, 17.0), &[main]));
		assert!(draggable(at(-1280.0 + 64.0, 300.0), &[main]), "off the left edge");
		assert!(!draggable(at(-1280.0 + 63.0, 300.0), &[main]));
		assert!(!draggable(at(400.0, 1080.0 - 16.0), &[main]), "its top below the screen");
		assert!(!draggable(at(400.0, 25.0 - 17.0), &[main]), "its top above the screen");
	}

	#[test]
	fn desktop_menu_bar_preserves_legacy_ids_and_routes_commands() {
		use stencil_platform::menu::{Command as MenuCommand, Entry, Target, resolve};

		fn collect_ids(entries: &[Entry], out: &mut Vec<String>) {
			for entry in entries {
				match entry {
					Entry::Item(item) => {
						if let MenuCommand::Id(id) = &item.command {
							out.push(id.clone());
						}
					},
					Entry::Branch(branch) => collect_ids(&branch.entries, out),
					_ => {},
				}
			}
		}

		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		super::super::keys::apply(&mut app);

		let legacy_common = [
			SETTINGS_ITEM,
			NEW_WINDOW_ITEM,
			NEW_NOTE_ITEM,
			REOPEN_TAB_ITEM,
			SIDEBAR_ITEM,
			WIDGET_BAR_ITEM,
			FILES_ITEM,
			REVEAL_ITEM,
			CARLY_ITEM,
			HELP_ITEM,
		];
		let command_ids = [
			Command::NewTab.id(),
			Command::SplitRight.id(),
			Command::SplitDown.id(),
			Command::ClosePane.id(),
			Command::Find.id(),
			Command::ShowCommands.id(),
			Command::Zoom.id(),
			Command::NextTab.id(),
			Command::PrevTab.id(),
		];

		for (mac, target) in [(true, Target::Mac), (false, Target::Windows), (false, Target::Linux)] {
			let bar = build_menu_bar(&app, mac);
			let mut ids = Vec::new();
			collect_ids(&resolve(&bar, target, "Tern"), &mut ids);
			for expected in legacy_common {
				assert!(ids.iter().any(|id| id == expected), "{target:?} missing {expected}");
			}
			if mac {
				assert!(ids.iter().any(|id| id == SECURE_ITEM), "macOS missing {SECURE_ITEM}");
			}
			for expected in command_ids {
				assert!(ids.iter().any(|id| id == expected), "{target:?} missing {expected}");
			}
			for id in &ids {
				let is_known_special = legacy_common.contains(&id.as_str())
					|| id == SECURE_ITEM
					|| id == UPDATE_ITEM
					|| id.starts_with("sqlite.")
					|| id.starts_with("notebook.");
				if !is_known_special {
					assert!(
						Command::from_id(id).is_some(),
						"{target:?}: menu item `{id}` must resolve via Command::from_id"
					);
				}
			}
		}

		#[cfg(windows)]
		{
			app.session.settings.system_title_bar = false;
			assert!(menu_bar(&app).is_none(), "Windows CSD keeps HMENU detached");
			app.session.settings.system_title_bar = true;
			assert!(menu_bar(&app).is_some(), "Windows system title bar attaches menu");
		}
	}
}
