//! Context menus as kit popovers (pane, field and tab menus) and the rename
//! field.
//!
//! One is open at a time; input outside it ([`dismissible`]), Esc, or a
//! second click on the control that opened it ([`toggle_at`]) closes it.
//!
//! The tab menus' vCPU and RAM sliders ([`limit_rows`]) edit a draft of the
//! tab's resource limits; the draft applies when the menu closes, through
//! [`guard::limit`]. Under them, Send to cloud's size tiles ([`send_row`])
//! send the tab at the size picked, the one the draft's limits call for
//! ringed.

use std::{
	borrow::Cow,
	num::{NonZeroU16, NonZeroU32},
	rc::Rc,
	sync::Arc,
};

use stencil_kit::{
	InlineEdit, InlineEditAction, InlineEditDirection, Kbds, Menu, MenuChild, MenuHandle, MenuItem,
	Slider, SliderAction, place_at,
};
use stencil_math::Vec2;
use stencil_term::PromptBar;
use stencil_termview::GridMenu;
use stencil_ui::{
	Document, Event, EventKind, Key, Modifiers, NodeId,
	input::EditMenu,
	placement::{Overflow, Side},
	top_layer::{Anchor, AnchorPlacement, AnchorSizing},
	ui,
};
use tern_icons::Icon;
use tern_surface::Misspelling;

use super::{Tern, ask, browser, commands::Command, disasm::FolderEdit, file, guard, keys, tabbar};
#[cfg(cloud)]
use crate::settings::cloud::MachineSize;
use crate::{
	limits::{Limits, Room},
	session::{
		Pane, TabColor,
		hosts::{LOCAL, host_of},
	},
	settings::LinkTarget,
};

pub(super) mod session_folder;
use session_folder::Editor as SessionFolder;

/// Most spelling guesses the pane menu offers (as text fields do).
const MAX_GUESSES: usize = 5;

/// The RAM slider's steps after Off, in GiB (those the host has room for).
const RAM_GIB: [u32; 16] = [1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 256];

/// The open menu or anchored editor.
#[derive(Clone, Debug, Default)]
pub struct Menus {
	/// The open menu.
	open:    Option<MenuHandle>,
	/// Markdown under the pane menu when Copy acts on a whole block.
	preview: Option<NodeId>,
	/// The control the open menu was opened from ([`toggle_at`]).
	invoker: Option<NodeId>,
	/// The open menu is a secondary press's ([`at_pointer`]): it stands
	/// over what had the keys.
	pressed: bool,
	/// The editor layer, which owns its target and input.
	editor:  Option<NodeId>,
	/// Where focus was when the popover opened (outside any popover): the
	/// editor returns focus there ([`super::stage::return_focus`]).
	opener:  Option<NodeId>,
	/// The open tab menu's limit sliders' values.
	draft:   Option<Draft>,
	/// [`Menus::pressed_command`].
	command: Option<(u64, Arc<PromptBar>)>,
}

/// What a tab menu's limit sliders ([`limit_rows`]) moved to, applied when
/// the menu closes ([`settle`]).
#[derive(Clone, Copy, Debug)]
struct Draft {
	/// The menu.
	menu: MenuHandle,
	/// The tab.
	tab:  u64,
	/// Its limits when the menu opened.
	was:  Limits,
	/// The sliders' values.
	now:  Limits,
}

/// Copies SVG figure `source` as an image (Copy Image on a figure): drawn
/// in the figure's `palette` at the device scale (at least 2×) over the
/// page background.
fn copy_figure(app: &mut Tern, source: &str, palette: &stencil_diagram_view::figure::Palette) {
	let page = app
		.ui
		.node(app.ui.body())
		.style()
		.computed
		.var_color("--bg-2")
		.map_or(stencil_ui::color::Rgba8([0, 0, 0, 255]), |c| c.to_rgba8());
	let Some(picture) =
		stencil_diagram_view::figure::picture(source, palette, app.ui.scale.max(2.0), page)
	else {
		return;
	};
	let [width, height] = picture.size;
	let data = stencil_ui::ClipboardData::default();
	stencil_ui::picture::copy(
		&mut app.ui,
		app.stage.root(),
		picture,
		1.0,
		data,
		move |doc, data| {
			super::defer(doc, move |app| {
				let Some(data) = data else {
					stencil_kit::toast_level(
						&mut app.ui,
						stencil_kit::ToastLevel::Error,
						&stencil_i18n::tr!("blocks.notebook.couldn_t_copy_the_image"),
						&stencil_i18n::tr!("blocks.notebook.w_h_px", w = width, h = height),
					);
					return;
				};
				app.system.set_clipboard(data);
				stencil_kit::toast(
					&mut app.ui,
					&stencil_i18n::tr!("core.menus.copied_image"),
					&format!("{width} × {height}"),
				);
			});
		},
	);
}

/// The focused node when it is outside every popover, for
/// [`Menus::opener`]; the last opener when focus is in one (a menu item
/// opening an editor).
fn opener(app: &Tern) -> Option<NodeId> {
	match app.ui.focused() {
		Some(f) if app.ui.closest(f, ".pop").is_none() => Some(f),
		_ => app.menus.opener,
	}
}

/// What the rename field names.
enum Renaming {
	/// The tab with this stable id.
	Tab(u64),
	/// Session (space) `id`.
	Session(u64),
	/// A new website data profile for browser block `id`
	/// ([`super::webdata::new_profile`]).
	Profile(u64),
	/// A remote host in the window.
	#[cfg(native)]
	Host(crate::session::hosts::HostId),
	/// A host in the hosts file, not in the window.
	#[cfg(native)]
	Saved(crate::daemon::remote::HostSpec),
	/// A pull request's (`true`) or issue's title on GitHub.
	GitHub(crate::github::Repo, u64, bool),
	/// A function folder of disassembler block `id`, new or renamed.
	FunctionFolder(u64, FolderEdit),
}

impl Menus {
	/// The open popover's root (menu or editor).
	pub fn root(&self) -> Option<NodeId> {
		self.open.map(|m| m.root).or(self.editor)
	}

	/// The pane and command [`Command::CopyCommandAndOutput`] copies instead
	/// of the one in view, while a pane menu's row runs it
	/// ([`copy_pressed`]).
	pub(super) fn pressed_command(&self) -> Option<(u64, Arc<PromptBar>)> {
		self.command.clone()
	}
}

/// Runs [`Command::CopyCommandAndOutput`] on pane `id`'s `command`, the one
/// its menu was opened on, also where a plugin's override runs the built-in
/// itself.
fn copy_pressed(app: &mut Tern, id: u64, command: Arc<PromptBar>) {
	app.menus.command = Some((id, command));
	Command::CopyCommandAndOutput.run(app);
	app.menus.command = None;
}

/// Opens `items` as a context menu with the top-left corner at viewport
/// (`x`, `y`), kept on screen ([`place_at`]); replaces any open popover (a
/// shortcut's, or the menu whose item opens this one).
pub fn open_at(app: &mut Tern, x: f32, y: f32, items: Vec<MenuItem>) -> MenuHandle {
	open(app, x, y, None, items)
}

/// Opens `items` rising out of `from`'s top edge, as one body with it.
///
/// It stands
/// where a finger held it at viewport (`x`, `y`) (the phone's composer:
/// [`super::phone_rise::seat`]); where it can't stand there (off the phone,
/// or taller than the room above), as [`open_at`] does.
///
/// The keys stay where
/// they are ([`Menu::keep_focus`]): a composer being typed in keeps its
/// keyboard, and stays open under the menu.
pub fn rise(app: &mut Tern, from: NodeId, x: f32, y: f32, items: Vec<MenuItem>) -> MenuHandle {
	super::softkeys::held(app);
	let menu = show(app, x, y, None, Menu::default().items(items).keep_focus());
	super::phone_rise::seat(app, menu.root, from, x);
	menu
}

/// Opens `items` at viewport (`x`, `y`) as [`open_at`] does, from toggle
/// control `invoker` (the button whose click opens it).
///
/// A press on `invoker` leaves the menu open; its click closes it
/// (returning `None`) instead of opening it again.
pub fn toggle_at(
	app: &mut Tern,
	invoker: NodeId,
	x: f32,
	y: f32,
	items: Vec<MenuItem>,
) -> Option<MenuHandle> {
	if untoggle(app, invoker) {
		return None;
	}
	Some(open(app, x, y, Some(invoker), items))
}

/// Closes the open menu when toggle control `invoker` opened it (its
/// second click); whether it did. For toggles whose menu opens later
/// ([`toggle_at`] once its items are known).
pub fn untoggle(app: &mut Tern, invoker: NodeId) -> bool {
	let open =
		app.menus.invoker == Some(invoker) && app.menus.open.is_some_and(|m| m.is_open(&app.ui));
	if open {
		close(app);
	}
	open
}

/// [`toggle_at`] under toggle control `anchor`, left-aligned with it.
pub fn toggle_below(app: &mut Tern, anchor: NodeId, items: Vec<MenuItem>) -> Option<MenuHandle> {
	let r = app.ui.rect_now(anchor).raw();
	let handle = toggle_at(app, anchor, r.x, r.bottom() + 4.0, items)?;
	if super::shell::layout(app) != Some(crate::settings::Layout::Dock)
		|| app.ui.closest(anchor, "#tabbar").is_none()
	{
		app.ui.set_layer_anchor_sizing(
			handle.root,
			Some(AnchorPlacement {
				anchor: Anchor::Node(anchor),
				prefer: Side::Below,
				gap:    4.0,
				margin: 6.0,
			}),
			AnchorSizing::Fixed(Overflow::Flip),
		);
	}
	Some(handle)
}

/// Opens `menu` over toggle control `anchor` as [`toggle_at`] does,
/// left-aligned with it and growing from it (`.pop.up`): for a control at
/// the window's foot (the phone composer's +).
///
/// Under it where the window has more room there, and scrolling where neither
/// side has room for all of it (a phone on its side over its keyboard), so
/// `menu` has no submenus, which hang outside its box. With `foot`, a menu
/// scrolling over the control opens at its last rows, else at its first. The
/// keys stay where they are ([`Menu::keep_focus`]): in the field the control
/// stands by, so its keyboard, and the control on top of it, stay put under
/// the menu.
pub fn toggle_above(app: &mut Tern, anchor: NodeId, menu: Menu, foot: bool) -> Option<MenuHandle> {
	/// On a menu that opens at its foot.
	struct FromFoot;
	/// Between the control and its menu, and the menu and the window's
	/// edges (px).
	const GAP: f32 = 6.0;

	if untoggle(app, anchor) {
		return None;
	}
	let r = app.ui.rect_now(anchor).raw();
	let menu = show(app, r.x, r.y, Some(anchor), menu.keep_focus());
	if foot {
		app.ui.set_state(menu.root, FromFoot);
	}
	app.ui.observe_layer_anchor(menu.root, |doc, node, at| {
		let up = at.side == Side::Above;
		let from_foot = doc.state::<FromFoot>(node).is_some();
		if from_foot && up && at.constrained && !doc.has_class(node, "scroll") {
			doc.after_layout(node, move |doc| {
				let foot = doc.max_scroll(node).y;
				doc.set_scroll(node, 0.0, foot);
			});
		}
		doc.toggle_class(node, "up", up);
		doc.toggle_class(node, "scroll", at.constrained);
	});
	app.ui.set_layer_anchor_sizing(
		menu.root,
		Some(AnchorPlacement {
			anchor: Anchor::Node(anchor),
			prefer: Side::Above,
			gap:    GAP,
			margin: GAP,
		}),
		AnchorSizing::Fit,
	);
	Some(menu)
}

/// Opens `items` at viewport (`x`, `y`), from toggle control `invoker`
/// when one opened it; replaces any open popover.
fn open(
	app: &mut Tern,
	x: f32,
	y: f32,
	invoker: Option<NodeId>,
	items: Vec<MenuItem>,
) -> MenuHandle {
	show(app, x, y, invoker, Menu::default().items(items))
}

/// [`open`] for a menu already made.
///
/// The control that opened it reads as pressed for as long as it shows
/// (`aria-expanded`, the kit's pressed state), so a control the pointer
/// reveals stays while its menu hangs from it; one that keeps its own
/// `aria-expanded` keeps it.
fn show(app: &mut Tern, x: f32, y: f32, invoker: Option<NodeId>, mut menu: Menu) -> MenuHandle {
	close(app);
	app.menus.opener = opener(app);
	if let Some(invoker) = invoker {
		menu = menu.invoker(invoker);
	}
	let marked = invoker.filter(|&n| app.ui.attr(n, "aria-expanded").is_none());
	if let Some(n) = marked {
		app.ui.set_attr(n, "aria-expanded", "true");
	}
	let handle = menu
		// An item may have opened the next menu (a submenu) before this
		// one closed: that one stays tracked.
		.on_close(move |doc: &mut Document| {
			if let Some(n) = marked.filter(|&n| doc.contains(n)) {
				doc.remove_attr(n, "aria-expanded");
			}
			super::defer(doc, |app| {
				app.menus.open = app.menus.open.filter(|m| m.is_open(&app.ui));
				if app.menus.open.is_none() {
					app.menus.invoker = None;
				}
				settle(app);
			});
		})
		.open_at(&mut app.ui, x, y);
	app.menus.open = Some(handle);
	app.menus.invoker = invoker;
	app.ui.set_layer_light_dismiss(handle.root, invoker);
	super::dock::seat(app, handle.root, invoker, x, y);
	handle
}

/// Marks `menu` as a secondary press's when no control (`invoker`) opened
/// it: it is there at once, without the growth a button's menu makes from
/// its control (`.pop.ctx`, overlays.css).
fn at_pointer(app: &mut Tern, menu: MenuHandle, invoker: Option<NodeId>) {
	if invoker.is_none() {
		app.ui.add_class(menu.root, "ctx");
		app.menus.pressed = true;
	}
}

/// Ends a widget's style preview, and applies the limit sliders' draft once
/// its menu is closed (removed, or fading after a choice in it), when they
/// moved ([`guard::limit`]).
fn settle(app: &mut Tern) {
	if app.menus.open.is_none() {
		if let Some(root) = app.menus.preview.take()
			&& app.ui.contains(root)
		{
			app.ui.remove_class(root, "copy-target");
		}
		super::widgets::menu_closed(app);
		// Not at once: this may be making way for another menu.
		super::defer(&mut app.ui, super::vtabs::let_go);
	}
	let Some(draft) = app.menus.draft.filter(|d| !d.menu.is_open(&app.ui)) else {
		return;
	};
	app.menus.draft = None;
	if draft.now != draft.was {
		guard::limit(app, draft.tab, draft.now);
	}
}

/// Closes the open menu or editor; returns whether one was open.
pub fn close(app: &mut Tern) -> bool {
	let mut closed = false;
	app.menus.invoker = None;
	app.menus.pressed = false;
	if let Some(menu) = app.menus.open.take() {
		closed = menu.is_open(&app.ui);
		menu.close(&mut app.ui);
	}
	if let Some(root) = app.menus.editor.take() {
		if app.ui.contains(root) {
			app.ui.take_state::<Renaming>(root);
			if let Some(folder) = app.ui.take_state::<SessionFolder>(root) {
				super::git::pathpick::detach(&mut app.ui, folder.picker);
			}
			app.ui.retire_top_layer(root);
			stencil_kit::motion::leave(&mut app.ui, root, move |ui| {
				if ui.contains(root) {
					ui.remove(root);
				}
			});
		}
		closed = true;
	}
	settle(app);
	closed
}

/// A key went down or text came in.
///
/// A menu that left the keys where they
/// were ([`toggle_above`]) is not what they are for: it closes, as it does
/// on a press outside it, instead of standing over the text being typed.
/// Whether one did.
pub fn typed(app: &mut Tern) -> bool {
	let Some(menu) = app.menus.open.filter(|menu| menu.is_open(&app.ui)) else {
		return false;
	};
	let keys = app.ui.focused().is_none_or(|focused| {
		app.ui
			.inclusive_ancestors(focused)
			.any(|node| node == menu.root)
	});
	!keys && close(app)
}

/// An editing command came in (Edit › Paste: what a dictation app sends
/// with ⌘V; Cut, Copy, Select All, Undo) while a secondary press's menu
/// ([`at_pointer`]) holds the keys, which it has no use for. It is for what
/// had them before the press (the composer a stray right-click landed on or
/// beside): the menu closes, which gives them back there, to take it.
/// Typed letters stay the menu's (they pick its rows). Whether one closed.
pub fn pressed_input(app: &mut Tern) -> bool {
	app.menus.pressed && app.menus.open.is_some_and(|menu| menu.is_open(&app.ui)) && close(app)
}

/// Whether a menu or editor is open.
pub const fn is_open(app: &Tern) -> bool {
	app.menus.open.is_some() || app.menus.editor.is_some()
}

/// Whether an editor is open (it holds keyboard focus).
pub const fn editing(app: &Tern) -> bool {
	app.menus.editor.is_some()
}

/// A menu item running `command`, with its icon and shortcut.
pub(super) fn item(command: Command) -> MenuItem {
	MenuItem::new(command.label())
		.lead(command.icon())
		.sub(keycaps(command))
		.on_click(move |doc: &mut Document| super::defer(doc, move |app| command.run(app)))
}

/// `command`'s chord for a menu row's trailing slot: the palette's keycaps
/// at menu scale (`.mi > .sub .kbd`, the kit's base.css); nothing when no
/// key runs it.
pub(super) fn keycaps(command: Command) -> MenuChild {
	chord_fragment(command.keys())
}

/// A view action's effective binding, with the same presentation as commands.
pub(super) fn action(action: &super::keymap::Action) -> MenuChild {
	chord_fragment(super::keymap::shown_caps(action))
}

/// Keycaps `caps` (a chord's, `["⌘", "C"]`; [`super::keymap::caps`]) for a
/// menu row's trailing slot, drawn as [`keycaps`] draws a command's; nothing
/// when empty.
pub(super) fn chord<S: AsRef<str>>(caps: &[S]) -> MenuChild {
	chord_fragment(
		caps
			.iter()
			.map(|cap| Cow::Owned(cap.as_ref().to_owned()))
			.collect(),
	)
}

/// Paints already-owned or static keycaps in a menu row.
pub(super) fn chord_fragment(caps: Vec<Cow<'static, str>>) -> MenuChild {
	MenuChild::new(move |doc: &mut Document, slot: NodeId| {
		if !caps.is_empty() {
			doc.mount_component::<Kbds>(slot, Kbds::default().keys(&caps).plain(true));
		}
	})
}

/// A view's own fixed chord `spelled` as keybinds spell it (`cmd+shift+.`)
/// as the keycaps ([`chord`]) of the keyboard in effect; the spelling itself
/// where it does not parse ([`super::keymap::chord_label`]).
pub(super) fn spelled(spelled: &str) -> MenuChild {
	if let Ok(shortcut) = spelled.parse::<stencil_ui::Shortcut>() {
		chord_fragment(super::keymap::caps(&[shortcut]))
	} else {
		let text = spelled.to_owned();
		MenuChild::new(move |doc: &mut Document, slot: NodeId| {
			doc.append_text(slot, &text);
		})
	}
}

/// The pane menu.
///
/// It offers spelling guesses for a misspelled word under the press (in a
/// program's composer), the link under it, copy (a rendered table as TSV with
/// its HTML, a formula's TeX), a reply quoting the selection into a program's
/// docked composer ([`super::composer::reply_quote`]) and paste.
///
/// Also a link back to the omp chat it shows (`session_link`),
/// splits, zoom, moving and parking the pane, find, clear, restart and
/// close. It acts on pane `id`, which the press focused.
///
/// A browser or task-manager block gets only the splits, zoom and close (a
/// browser block also Inspect page, a task-manager block its filter, a
/// screen block its modes first).
pub fn pane_menu(app: &mut Tern, id: u64, menu: GridMenu) {
	let (x, y) = (menu.x, menu.y);
	// The phone previews the link a long press lands on instead.
	if super::phone::on(app)
		&& let Some(url) = &menu.link
	{
		super::path_preview::link(app, id, url.clone(), menu.hyperlink, x, y);
		return;
	}
	open_pane_menu(app, id, Some(menu), None, x, y);
}

/// The text menu of pane `id`'s focused field at viewport (`x`, `y`).
///
/// The field is a block's `editor` or `input` a finger held still in
/// ([`tern_surface::Output::FieldMenu`]). It stands in place of the pane
/// menu: the guesses for a word misspelled there ([`spelling_items`]), then Cut
/// and Copy over a selection, Paste, and Select All, each where native editing
/// takes it ([`super::composer::applies`]; Paste always, through the pane).
/// Nothing once the pane's grid lost the keys. A row gives the keys back to the
/// field ([`retype`]); Select All shows the menu again over the selection,
/// to cut or copy it.
///
/// A host with an edit menu of its own (iOS, Android) shows that one
/// instead, with the same items: its Paste is the one the system lets read
/// the clipboard (iOS asks the user about any other read of what another
/// app copied, and refuses it once the copy is no longer fresh).
pub fn field_menu(app: &mut Tern, id: u64, x: f32, y: f32) {
	use stencil_ui::EditCommand as E;
	// A lost host's text has no field: the press gets the text's own menu.
	if app.session.pane(id).is_some_and(Pane::keeps_text) {
		pane_menu(app, id, GridMenu { x, y, ..GridMenu::default() });
		return;
	}
	if super::composer::focused_grid(app) != Some(id) {
		return;
	}
	if app.ui.host_config().caps.edit_menus {
		let applies = |command| super::composer::applies(app, command);
		let menu = EditMenu {
			rect:       stencil_ui::gfx::Rect::new(x, y, 0.0, 0.0),
			copy:       applies(E::Copy),
			cut:        applies(E::Cut),
			paste:      true,
			select_all: applies(E::SelectAll),
		};
		app.ui.show_edit_menu(menu);
		return;
	}
	let row = |label: &str, icon: Icon, keys: &str, command: E| {
		MenuItem::new(label)
			.lead(icon)
			.sub(spelled(keys))
			.on_click(move |doc: &mut Document| {
				super::defer(doc, move |app| {
					close(app);
					if command == E::Paste {
						Command::Paste.run(app);
					} else {
						super::composer::run(app, command);
					}
					if command == E::SelectAll {
						field_menu(app, id, x, y);
					} else {
						retype(app);
					}
				});
			})
	};
	let applies = |command| super::composer::applies(app, command);
	let mut items = spelling_items(app, id, x, y, true);
	if applies(E::Cut) {
		items.push(row(&stencil_i18n::tr!("core.menus.cut"), Icon::Scissors, "cmd+x", E::Cut));
	}
	if applies(E::Copy) {
		items.push(row(
			&stencil_i18n::tr!("core.menus.copy"),
			Command::Copy.icon(),
			"cmd+c",
			E::Copy,
		));
	}
	items.push(row(
		&stencil_i18n::tr!("core.menus.paste"),
		Command::Paste.icon(),
		"cmd+v",
		E::Paste,
	));
	if applies(E::SelectAll) {
		items.push(row(
			&stencil_i18n::tr!("core.menus.select_all"),
			Icon::Selection,
			"cmd+a",
			E::SelectAll,
		));
	}
	let menu = open(app, x, y, None, items);
	at_pointer(app, menu, None);
}

/// Gives the keys back to the focused pane's field after what took them: a
/// row of its text menu ([`field_menu`]), or a system picker its + opened
/// ([`super::attach`]). Typing engaged again, the grid focused, and a touch
/// client's keyboard brought back up.
pub(super) fn retype(app: &mut Tern) {
	super::softkeys::resume(app, true);
	super::stage::focus_grid(app);
	app.ui.raise_keyboard();
}

/// Pane `id`'s menu from a click on its grip (`grip`, the `.tn-grip`
/// handle), under the grip: the pane's own items, none about content. The
/// grip toggles it.
pub fn grip_menu(app: &mut Tern, id: u64, grip: NodeId) {
	if untoggle(app, grip) {
		return;
	}
	let r = app.ui.rect(grip).raw();
	open_pane_menu(app, id, None, Some(grip), r.x, r.y + r.h + 4.0);
}

/// Capture the clicked picture now: the transcript can change while the
/// menu is open. Decode it only if the user chooses Copy Image.
pub(super) fn copy_image_item(app: &Tern, id: u64, hit: NodeId) -> Option<MenuItem> {
	use super::notebook::output;

	let bytes = output::images::image_at(&app.ui, hit).or_else(|| {
		let pane = app.session.pane(id)?;
		let term = pane.term.as_ref().or(pane.ended.as_ref())?;
		app.stage.surfaces(id)?.image_at(&app.ui, term, hit)
	})?;
	Some(
		MenuItem::new(stencil_i18n::tr!("core.menus.copy_image"))
			.lead(Icon::Image)
			.on_click(move |doc: &mut Document| {
				let bytes = bytes.clone();
				super::defer(doc, move |app| output::copy_image(app, bytes));
			}),
	)
}

/// Opens pane `id`'s menu at viewport (`x`, `y`), from toggle control
/// `invoker` when one opened it; `press`, the press on the pane's content,
/// adds the items about what lies under it.
fn open_pane_menu(
	app: &mut Tern,
	id: u64,
	press: Option<GridMenu>,
	invoker: Option<NodeId>,
	x: f32,
	y: f32,
) {
	// A picture in picture has its own menu (return to split, dock, corners).
	if app.session.is_pip(id) {
		super::pip::pip_menu(app, id, invoker, x, y);
		return;
	}
	if app.session.focus_id() != Some(id) {
		app.session.focus(id);
		app.render();
	}
	if app.session.pane(id).and_then(|p| p.file()).is_some() {
		super::file::menu(app, id, x, y, &stencil_code::MenuContext::Block);
		return;
	}
	// A press in a text field gets the text field's menu (guesses, Cut, Copy,
	// Paste, Select All), never the pane's: a native input or textarea the
	// system way, a program's editor or composer through its own. In a lost
	// host's text an editor is text like the rest.
	let kept = app.session.pane(id).is_some_and(Pane::keeps_text);
	let hit = press.as_ref().and_then(|p| app.ui.hit_test(p.x, p.y));
	if let (Some(p), Some(hit)) = (&press, hit) {
		let native = app.ui.inclusive_ancestors(hit).find(|&n| {
			app.ui
				.node(n)
				.tag()
				.is_some_and(stencil_ui::Tag::is_text_field)
		});
		if let Some(field) = native
			&& stencil_spelling::text_field_menu(app, field, p.x, p.y)
		{
			return;
		}
		let editor = !kept
			&& app
				.ui
				.inclusive_ancestors(hit)
				.any(|n| app.ui.has_class(n, "sf-ed-scroll"));
		// The right-click focuses the field first, as AppKit's does, so its rows
		// act there; should the grid still not hold the keys, the pane menu
		// shows.
		if editor {
			super::stage::focus_grid(app);
			if super::composer::focused_grid(app) == Some(id) {
				field_menu(app, id, p.x, p.y);
				return;
			}
		}
	}
	// On the phone a press on a shell's content opens the Terminal Actions
	// sheet instead (a link's preview aside).
	if press.as_ref().is_some_and(|p| p.link.is_none()) && super::term_actions::routes(app, id) {
		super::term_actions::open(app, id);
		return;
	}
	let pane = app.session.pane(id);
	let running = pane.is_some_and(|p| p.term.is_some());
	let shell = running || pane.is_some_and(|p| p.ended.is_some());
	// A chat (omp's, an agent's) stands over the terminal: its grid,
	// scrollback and shell are out of sight, and so out of its menu.
	let chat = pane.is_some_and(Pane::shows_chat);
	let procs = pane.is_some_and(|p| p.procs().is_some());
	let page = pane.is_some_and(|p| p.page().is_some());
	let target = app.session.settings.link_target;
	let mut items = press
		.as_ref()
		.map_or_default(|p| spelling_items(app, id, p.x, p.y, false));
	// A SQLite block: write, revert and undo while they apply, then its
	// Database submenu.
	items.extend(super::sqlite::pane_items(app, id));
	// A notebook block: its cell, run and kernel actions first.
	items.extend(super::notebook::pane_items(app, id));
	// A board block: the selected card's actions and the views first.
	items.extend(super::board::pane_items(app, id));
	// A canvas block: its exports.
	items.extend(super::canvas::pane_items(app, id));
	// A screen block: fit or actual size, control or view only, reconnect.
	items.extend(super::screen::pane_items(app, id));
	// A browser block: its page's Web Inspector.
	if page {
		items.push(item(Command::InspectPage));
		items.push(MenuItem::separator());
	}
	if let Some(copy) = hit.and_then(|hit| copy_image_item(app, id, hit)) {
		items.push(copy);
	}
	let block = press.as_ref().and_then(|p| {
		app.stage
			.surfaces(id)
			.and_then(|views| views.markdown_at(&app.ui, Vec2::new(p.x, p.y)))
	});
	let GridMenu { selected, link, hyperlink, selection_url, command, .. } =
		press.unwrap_or_default();
	let copy_target = block.as_ref().filter(|_| !selected).map(|block| block.root);
	// The link under the press, else the one the selection is.
	let link = link
		.map(|url| (url, hyperlink))
		.or_else(|| selection_url.map(|url| (url, false)));
	if let Some((url, hyperlink)) = link {
		items.extend(link_items(app, id, url, hyperlink, target));
	}
	if selected {
		items.push(item(Command::Copy));
		// Copy gives the text as drawn; a selection in Markdown can copy
		// its source instead.
		let source = stencil_ui::input::selection_source(&app.ui);
		if source != stencil_ui::input::selection_text(&app.ui) {
			items.push(copy_item(&stencil_i18n::tr!("core.menus.copy_as_markdown"), source));
		}
	}
	if let Some(command) = command.filter(|_| shell && !chat) {
		items.push(
			MenuItem::new(Command::CopyCommandAndOutput.label())
				.lead(Command::CopyCommandAndOutput.icon())
				.on_click(move |doc: &mut Document| {
					let command = command.clone();
					super::defer(doc, move |app| copy_pressed(app, id, command));
				}),
		);
	}
	// A program's docked composer (omp's, an ACP chat's) takes the selection
	// as a quote to reply under.
	if selected && let Some(quoted) = super::composer::reply_quote(app, id) {
		let command = Command::ReplyWithSelection;
		items.push(
			MenuItem::new(command.label())
				.lead(command.icon())
				.sub(keycaps(command))
				.on_click(move |doc: &mut Document| {
					let quoted = quoted.clone();
					super::defer(doc, move |app| super::composer::reply(app, id, &quoted));
				}),
		);
	}
	if let Some(block) = block {
		if !selected {
			items.push(copy_item(&stencil_i18n::tr!("core.menus.copy"), block.markdown));
		}
		if let Some(table) = block.table {
			items.push(
				MenuItem::new(stencil_i18n::tr!("core.menus.copy_table"))
					.lead(Icon::Copy)
					.on_click(move |doc: &mut Document| {
						let table = table.clone();
						super::defer(doc, move |app| {
							app.system.set_clipboard(stencil_window::ClipboardData {
								text: Some(table.text),
								html: Some(table.html),
								..stencil_window::ClipboardData::default()
							});
						});
					}),
			);
		}
		if let Some(tex) = block.tex {
			items.push(copy_item(&stencil_i18n::tr!("core.menus.copy_tex"), tex));
		}
		if let Some(diagram) = block.diagram {
			let source = diagram.clone();
			items.push(
				MenuItem::new(stencil_i18n::tr!("core.menus.copy_image"))
					.lead(Icon::Image)
					.on_click(move |doc: &mut Document| {
						let source = source.clone();
						super::defer(doc, move |app| {
							let owner = app.stage.pane_root(id).unwrap_or_else(|| app.ui.body());
							stencil_editor::media::copy_diagram(&mut app.ui, owner, &source);
						});
					}),
			);
			items.push(copy_item(&stencil_i18n::tr!("core.menus.copy_mermaid_source"), diagram));
		}
		if let Some((source, palette)) = block.figure {
			let image = source.clone();
			items.push(
				MenuItem::new(stencil_i18n::tr!("core.menus.copy_image"))
					.lead(Icon::Image)
					.on_click(move |doc: &mut Document| {
						let image = image.clone();
						let palette = palette.clone();
						super::defer(doc, move |app| copy_figure(app, &image, &palette));
					}),
			);
			items.push(copy_item(&stencil_i18n::tr!("core.menus.copy_svg_source"), source));
		}
	}
	if shell {
		if !kept {
			#[cfg(native)]
			if let Some(share) = super::received::manual(app, id) {
				items.push(
					MenuItem::new(stencil_i18n::tr!("stage.received.paste_shared_item"))
						.lead(Icon::Clipboard)
						.on_click(move |doc| {
							super::defer(doc, move |app| super::received::paste_shared(app, share))
						}),
				);
			}
			items.push(item(Command::Paste));
		}
		if !chat {
			items.push(item(Command::SelectAll));
		}
		// An omp chat: a link back to it (the press focused the pane).
		#[cfg(desktop)]
		if super::session_link::shows(app, id) {
			items.push(item(Command::CopySessionLink));
		}
		// Its id for `tern capture`/`process`/`wait` (the press focused the
		// pane).
		if running {
			items.push(item(Command::CopyPaneId));
		}
		if Command::CopyWorkingDirectory.available(app) {
			items.push(item(Command::CopyWorkingDirectory));
		}
		items.push(MenuItem::separator());
	}
	items.extend(layout_items(app));
	items.push(MenuItem::separator());
	let mut tools = Vec::new();
	if shell {
		if !chat {
			tools.extend([Command::Find, Command::OpenScrollback].map(item));
		}
		if !chat && !kept {
			tools.push(item(Command::Clear));
		}
		if super::record::offered(app, id) {
			let (label, icon) = if super::record::recording(&app.session, id).is_some() {
				(stencil_i18n::tr!("core.menus.stop_recording"), Icon::Stop)
			} else {
				(stencil_i18n::tr!("core.menus.record"), Command::RecordPane.icon())
			};
			tools.push(
				MenuItem::new(label)
					.lead(icon)
					.sub(keycaps(Command::RecordPane))
					.on_click(move |doc: &mut Document| {
						super::defer(doc, move |app| {
							close(app);
							super::record::toggle(app, id);
						});
					}),
			);
		}
		tools.extend(hibernate_items(app, id));
		if !chat && app.session.restartable(id) {
			tools.push(item(Command::Restart));
		}
	} else if procs {
		// Find in a task-manager block focuses its filter.
		tools.push(
			MenuItem::new(stencil_i18n::tr!("core.menus.filter_processes"))
				.lead(Icon::Search)
				.sub(keycaps(Command::Find))
				.on_click(|doc: &mut Document| super::defer(doc, |app| Command::Find.run(app))),
		);
	}
	if !tools.is_empty() {
		items.extend(tools);
		items.push(MenuItem::separator());
	}
	items.push(close_item());
	let menu = open(app, x, y, invoker, items);
	at_pointer(app, menu, invoker);
	if let Some(root) = copy_target {
		app.ui.add_class(root, "copy-target");
		app.menus.preview = Some(root);
	}
}

/// The focused block's place in its tab, for its menus (the pane menu, a
/// file block's): Split right and down on one row ([`split_row`]), Picture
/// in picture and Zoom in a split, then Move (to another tab, session or
/// window) and Park. Rows name no noun: the menu is the block's own.
pub(super) fn layout_items(app: &Tern) -> Vec<MenuItem> {
	let tab = app.session.tab();
	let multi = tab.is_some_and(|t| t.root.leaves().len() > 1);
	let mut items = vec![split_row()];
	if multi {
		items.push(item(Command::Pip));
		let zoom = if tab.is_some_and(|t| t.zoomed) {
			short(Command::Zoom, stencil_i18n::tr!("core.menus.restore")).lead(Icon::Shrink)
		} else {
			short(Command::Zoom, stencil_i18n::tr!("core.menus.zoom"))
		};
		items.push(zoom);
	}
	let moves: Vec<MenuItem> = [
		(Command::MovePaneToTab, stencil_i18n::tr!("core.menus.to_tab")),
		(Command::MovePaneToSession, stencil_i18n::tr!("core.menus.to_session")),
		(Command::MovePaneToWindow, stencil_i18n::tr!("core.menus.to_window")),
	]
	.into_iter()
	.filter(|(command, _)| command.available(app))
	.map(|(command, label)| short(command, label))
	.collect();
	if !moves.is_empty() {
		items.push(move_submenu(moves));
	}
	if Command::ParkPane.available(app) {
		let park = short(Command::ParkPane, stencil_i18n::tr!("core.menus.park"));
		// Notebooks and SQL editors keep its chord: no hint there.
		items.push(if keys::runs(app, Command::ParkPane) {
			park
		} else {
			park.sub(String::new())
		});
	}
	items
}

/// A block menu's Close: closes the focused block.
pub(super) fn close_item() -> MenuItem {
	short(Command::ClosePane, stencil_i18n::tr!("core.menus.close"))
}

/// [`item`] under the menu's own `label`, for a menu whose target names
/// itself: a block's Zoom, not the palette's Zoom block.
pub(super) fn short(command: Command, label: Cow<'static, str>) -> MenuItem {
	let mut row = item(command);
	row.label = label.into_owned();
	row
}

/// A menu's Move submenu of `moves`, the places its target can go.
pub(super) fn move_submenu(moves: Vec<MenuItem>) -> MenuItem {
	MenuItem::submenu(stencil_i18n::tr!("core.menus.move"), moves).lead(Icon::ArrowRight)
}

/// A block's Split row: Split right and Split down on one line.
fn split_row() -> MenuItem {
	icon_row(stencil_i18n::tr!("core.menus.split"), Icon::Columns, vec![
		RowButton::command(Command::SplitRight),
		RowButton::command(Command::SplitDown),
	])
}

/// How long a press on an icon action with a [`IconAction::hold`] lasts
/// before releasing it runs the held action instead (ms).
const HOLD_MS: f64 = 600.0;

/// One button of a menu's icon-only action group ([`icon_actions_row`],
/// [`icon_row`]).
pub(super) struct IconAction {
	/// Its glyph.
	icon:   Icon,
	/// Its tooltip and accessible name.
	title:  String,
	/// The current choice (a neutral plate, `.on`).
	on:     bool,
	/// Destructive styling and highlight.
	danger: bool,
	/// What a click does (the menu closes).
	run:    Rc<dyn Fn(&mut Tern)>,
	/// A held press's glyph and action: past [`HOLD_MS`] the button shows
	/// that glyph, and releasing runs it instead of `run`.
	hold:   Option<(Icon, Rc<dyn Fn(&mut Tern)>)>,
}

impl IconAction {
	/// An action.
	pub fn new(icon: Icon, title: impl Into<String>, run: impl Fn(&mut Tern) + 'static) -> Self {
		Self { icon, title: title.into(), on: false, danger: false, run: Rc::new(run), hold: None }
	}

	/// Makes this action destructive.
	pub const fn danger(mut self) -> Self {
		self.danger = true;
		self
	}

	/// Runs `run` instead when the press is held past [`HOLD_MS`], the
	/// button showing `icon` from then on.
	pub fn hold(mut self, icon: Icon, run: impl Fn(&mut Tern) + 'static) -> Self {
		self.hold = Some((icon, Rc::new(run)));
		self
	}
}

/// One button of an [`icon_row`].
pub(super) struct RowButton {
	/// Its glyph.
	pub icon:  Icon,
	/// Its tooltip and accessible name: what it does, with its chord.
	pub title: String,
	/// Whether it is the current choice (a neutral plate, `.on`).
	pub on:    bool,
	/// What a click does (the menu closes).
	pub run:   Rc<dyn Fn(&mut Tern)>,
}

impl RowButton {
	/// A button running `command`, with its icon and [`Command::title`].
	pub fn command(command: Command) -> Self {
		Self {
			icon:  command.icon(),
			title: command.title(),
			on:    false,
			run:   Rc::new(move |app| command.run(app)),
		}
	}
}

/// A menu row of sibling choices as icon buttons on one line, after its
/// `lead` icon and `label` (Split: right, down; a picture in picture's Dock
/// and Corner): one row where a row each would repeat the label. Tooltips
/// name the buttons; the current choice wears the neutral plate.
pub(super) fn icon_row(label: impl Into<String>, lead: Icon, buttons: Vec<RowButton>) -> MenuItem {
	let buttons = buttons
		.into_iter()
		.map(|RowButton { icon, title, on, run }| IconAction {
			on,
			run,
			..IconAction::new(icon, title, |_| {})
		})
		.collect();
	MenuItem::row(label, icon_buttons(buttons)).lead(lead)
}

/// An unlabeled menu row of icon-only actions, side by side. `label` names
/// the group for assistive tech; each button's title names it.
pub(super) fn icon_actions_row(label: impl Into<String>, actions: Vec<IconAction>) -> MenuItem {
	MenuItem::bare_row(label, icon_buttons(actions))
}

/// The buttons of a menu's icon-only action group. A button with a hold
/// action turns `.held` (its second glyph showing) once pressed for
/// [`HOLD_MS`]; leaving it or lifting early keeps the plain action.
fn icon_buttons(buttons: Vec<IconAction>) -> MenuChild {
	MenuChild::new(move |ui, slot| {
		let row = ui.create(stencil_ui::Tag::Span);
		ui.add_class(row, "tn-mi-btns");
		ui.append(slot, row);
		for IconAction { icon, title, on, danger, run, hold } in buttons {
			let btn = ui.create(stencil_ui::Tag::Button);
			ui.add_class(btn, "tn-mi-btn");
			ui.toggle_class(btn, "on", on);
			ui.toggle_class(btn, "danger", danger);
			ui.set_attr(btn, "role", "menuitem");
			ui.set_attr(btn, "title", title.clone());
			ui.set_attr(btn, "aria-label", title);
			ui.append(row, btn);
			let glyph = stencil_icons::IconHandle::mount(icon, ui, btn);
			let held = hold.map(|(held_icon, held_run)| {
				// Held past HOLD_MS: the glyph turns into the held action's.
				let timer = Rc::new(std::cell::Cell::new(None::<stencil_ui::TimerId>));
				let t = Rc::clone(&timer);
				ui.on_event(btn, EventKind::PointerDown, move |doc: &mut Document, _: &mut Event| {
					let id = doc.after_for(btn, HOLD_MS, move |doc| {
						doc.add_class(btn, "held");
						glyph.show(doc, held_icon);
					});
					t.set(Some(id));
				});
				let t = Rc::clone(&timer);
				ui.on_event(btn, EventKind::PointerLeave, move |doc: &mut Document, _: &mut Event| {
					if let Some(id) = t.take() {
						doc.cancel_timer_for(btn, id);
					}
					if doc.has_class(btn, "held") {
						doc.remove_class(btn, "held");
						glyph.show(doc, icon);
					}
				});
				(timer, held_run)
			});
			ui.on_event(btn, EventKind::Click, move |doc: &mut Document, _: &mut Event| {
				let run = match &held {
					Some((timer, held_run)) => {
						if let Some(id) = timer.take() {
							doc.cancel_timer_for(btn, id);
						}
						if doc.has_class(btn, "held") {
							Rc::clone(held_run)
						} else {
							Rc::clone(&run)
						}
					},
					None => Rc::clone(&run),
				};
				super::defer(doc, move |app| run(app));
			});
		}
	})
}

/// The pane menu's sleep rows for program pane `id`: Wake pane on a
/// hibernated one, Hibernate pane and Keep pane awake (checked while it
/// is kept) on a live resumable program.
fn hibernate_items(app: &Tern, id: u64) -> Vec<MenuItem> {
	let Some(pane) = app
		.session
		.pane(id)
		.filter(|p| app.session.sleep_commands(p))
	else {
		return Vec::new();
	};
	let (command, wake) = if pane.hibernated {
		(Command::WakePane, true)
	} else {
		(Command::HibernatePane, false)
	};
	let keep_awake = pane.keep_awake;
	let mut items = vec![
		MenuItem::new(command.label())
			.lead(command.icon())
			.sub(keycaps(command))
			.on_click(move |doc: &mut Document| {
				super::defer(doc, move |app| {
					close(app);
					if wake {
						app.session.wake_pane(id);
					} else {
						app.session.hibernate_pane(id);
					}
				});
			}),
	];
	if pane.can_sleep {
		items.push(
			MenuItem::new(Command::ToggleKeepAwake.label())
				.lead(Command::ToggleKeepAwake.icon())
				.sub(keycaps(Command::ToggleKeepAwake))
				.checked(keep_awake)
				.on_click(move |doc: &mut Document| {
					super::defer(doc, move |app| {
						close(app);
						app.session.set_keep_awake(id, !keep_awake);
					});
				}),
		);
	}
	items
}

/// The pane menu's guesses for the word misspelled under (`x`, `y`) in
/// pane `id`'s composer, then a separator; none off a misspelled word or
/// without guesses. A guess replaces the word through the program; in the
/// field's menu (`field`, [`field_menu`]) the field then takes the keys
/// back ([`retype`]).
fn spelling_items(app: &Tern, id: u64, x: f32, y: f32, field: bool) -> Vec<MenuItem> {
	let typo = app
		.session
		.pane(id)
		.and_then(|p| p.term.as_ref())
		.and_then(|term| app.stage.surfaces(id)?.live(term))
		.and_then(|view| view.misspelling_at(&app.ui, Vec2::new(x, y)));
	let Some(typo) = typo.filter(|t| !t.guesses.is_empty()) else {
		return Vec::new();
	};
	let mut items: Vec<MenuItem> = typo
		.guesses
		.iter()
		.take(MAX_GUESSES)
		.map(|guess| {
			let (typo, guess) = (typo.clone(), guess.clone());
			MenuItem::new(guess.clone()).on_click(move |doc: &mut Document| {
				let (typo, guess) = (typo.clone(), guess.clone());
				super::defer(doc, move |app| {
					if field {
						close(app);
					}
					correct(app, id, &typo, &guess);
					if field {
						retype(app);
					}
				});
			})
		})
		.collect();
	items.push(MenuItem::separator());
	items
}

/// Replaces `typo` in pane `id`'s composer with `guess`: the program gets
/// the `edit` event at once, in order with keys typed around it.
fn correct(app: &mut Tern, id: u64, typo: &Misspelling, guess: &str) {
	let Tern { session, stage, .. } = app;
	let Some(term) = session.pane_mut(id).and_then(|p| p.term.as_mut()) else {
		return;
	};
	let event = stage
		.surfaces(id)
		.and_then(|views| views.live(term))
		.and_then(|view| view.replace(typo, guess));
	if let Some(event) = event {
		term.respond(|s| s.surface_event(&event));
		app.render();
	}
}

/// The pane menu's items for `url`, the link under the press in pane `id`,
/// then a separator: a web link opens in a Tern browser block or the
/// default browser (where `target` sends it first; one to a remote host's
/// `localhost` also through a forwarded port, [`browser::open_forwarded`]), a
/// `file://` link in a file block (as a click does; so is a link that is a
/// path), anything else in its default app; the link (a file's path) copies.
/// A file on this machine also opens in its default app and shows in Finder /
/// Explorer. A `hyperlink` (OSC 8) opens through [`ask::hyperlink`].
pub(super) fn link_items(
	app: &Tern,
	id: u64,
	url: String,
	hyperlink: bool,
	target: LinkTarget,
) -> Vec<MenuItem> {
	let mut items = Vec::new();
	let host = host_of(id);
	// The path as written (copied) and as a click resolves it (opened).
	let path = match file::file_url(&url, host, file::pane_dir(app, id)) {
		Some((path, ..)) => Some((path.display().to_string(), path)),
		None => crate::pathlink::linked(&url)
			.zip(file::link_path(app, id, &url))
			.map(|((written, ..), (path, ..))| (written, path)),
	};
	let copy = if let Some((written, path)) = path {
		items.push(open_item(
			stencil_i18n::tr!("core.menus.open_file"),
			Icon::File,
			&url,
			hyperlink,
			move |app, url| {
				super::open_url(app, id, &url, Modifiers::default());
			},
		));
		if crate::session::hosts::on_this_machine(host) {
			let shown = path.clone();
			items.push(open_item(
				stencil_i18n::tr!("core.menus.open_in_default_app"),
				Icon::Open,
				&url,
				hyperlink,
				move |app, _| {
					app.system.open_path(path.clone());
				},
			));
			items.push(
				MenuItem::new(stencil_platform::reveal_label())
					.lead(Icon::FolderGo)
					.on_click(move |doc: &mut Document| {
						let shown = shown.clone();
						super::defer(doc, move |app| app.system.reveal_path(shown));
					}),
			);
		}
		copy_item(&stencil_i18n::tr!("core.menus.copy_path"), written)
	} else if browser::is_web(&url) {
		let outside = open_item(
			stencil_i18n::tr!("core.menus.open_link_in_browser"),
			Icon::Open,
			&url,
			hyperlink,
			move |app, url| {
				if !super::routed_link(app, id, &url, Modifiers::default(), super::LinkOrigin::InApp) {
					app.system.open_url(url);
				}
			},
		);
		let inside = open_item(
			stencil_i18n::tr!("core.menus.open_link_in_tern"),
			Icon::Globe,
			&url,
			hyperlink,
			|app, url| {
				browser::open(app, &url);
			},
		);
		items.extend(if target.in_tern(&url) {
			[inside, outside]
		} else {
			[outside, inside]
		});
		// The default browser cannot reach the host's `localhost` by itself.
		#[cfg(desktop)]
		if app.session.forwards_page(host, &url) {
			let forwarded = open_item(
				stencil_i18n::tr!("core.menus.forward_port_and_open"),
				Icon::Forward,
				&url,
				hyperlink,
				move |app, url| browser::open_forwarded(app, host, &url),
			);
			// First when a click does it, as `target`'s is.
			let at = if app.session.settings.forward_localhost_links {
				0
			} else {
				items.len()
			};
			items.insert(at, forwarded);
		}
		copy_item(&stencil_i18n::tr!("core.menus.copy_link"), url)
	} else {
		items.push(open_item(
			stencil_i18n::tr!("core.menus.open_link"),
			Icon::Open,
			&url,
			hyperlink,
			move |app, url| {
				super::open_url(app, id, &url, Modifiers::default());
			},
		));
		copy_item(&stencil_i18n::tr!("core.menus.copy_link"), url)
	};
	items.push(copy);
	items.push(MenuItem::separator());
	items
}

/// A menu item labeled `label` opening `url` with `open`; a `hyperlink`
/// (OSC 8) goes through [`ask::hyperlink`].
fn open_item(
	label: impl Into<String>,
	icon: Icon,
	url: &str,
	hyperlink: bool,
	open: impl Fn(&mut Tern, String) + Clone + 'static,
) -> MenuItem {
	let url = url.to_owned();
	MenuItem::new(label)
		.lead(icon)
		.on_click(move |doc: &mut Document| {
			let (open, target, url) = (open.clone(), url.clone(), url.clone());
			super::defer(doc, move |app| {
				if hyperlink {
					ask::hyperlink(app, &url, move |app| open(app, target));
				} else {
					open(app, target);
				}
			});
		})
}

/// A menu item labeled `label` putting `text` on the clipboard.
fn copy_item(label: &str, text: String) -> MenuItem {
	MenuItem::new(label)
		.lead(Icon::Copy)
		.on_click(move |doc: &mut Document| doc.copy(text.clone()))
}

/// The menu of tab `tab` (the active tab when `None`). A secondary press
/// on another tab opens its menu without switching to it: choosing a row
/// that runs a command on the active tab selects the tab first.
///
/// Rename (which offers the tidy title), Copy link to chat for a tab running
/// an omp chat, Copy tab ID, color label, resource limits and Send to cloud,
/// then new, Move ([`tab_moves`]), session lock and close. Toggle control
/// `invoker` (the phone's title) opens and closes it.
pub fn tab_menu(app: &mut Tern, invoker: Option<NodeId>, tab: Option<u64>, x: f32, y: f32) {
	if invoker.is_some_and(|i| untoggle(app, i)) {
		return;
	}
	let s = &app.session;
	let target = match tab {
		Some(id) => s.tab_by_id(id),
		None => s.tab(),
	};
	let Some((id, space, color, limits, leaves)) =
		target.map(|t| (t.id, t.space, t.color, t.limits, t.root.leaves().len()))
	else {
		open(app, x, y, invoker, vec![item(Command::NewTab)]);
		return;
	};
	let inactive = s.tab().is_none_or(|t| t.id != id);
	// The phone shows one block of a split tab at a time, headerless: its
	// Close block lives here, beside Close tab, which would end them all.
	let split = super::phone::on(app) && leaves > 1;
	let swatches = swatches(id, color);
	let mut items = vec![short(Command::Rename, rename_tab_label(s, space, id))];
	// A tab running an omp chat: a link back to it, as its block's menu
	// offers (in another tab's menu the row opens the tab first).
	#[cfg(desktop)]
	if super::session_link::tab_shows(app, id) {
		items.push(item(Command::CopySessionLink));
	}
	let id_at = items.len();
	items.push(MenuItem::row(stencil_i18n::tr!("core.menus.color"), swatches).lead(Icon::Palette));
	let alerts_at = items.len();
	items.push(MenuItem::separator());
	items.extend(limit_rows(app, id));
	#[cfg(cloud)]
	let send = send_row(app, limits);
	#[cfg(not(cloud))]
	let _ = limits;
	#[cfg(cloud)]
	{
		// Unlabeled, the tiles stand apart from the limits above them.
		items.extend([MenuItem::separator(), send]);
		if super::cloud::back_machine(app).is_some() {
			let row = item(Command::BringBackFromCloud);
			items.push(match super::cloud::back_unavailable(app) {
				Some(why) => row.disabled(true).title(why),
				None => row,
			});
		}
	}
	items.extend([MenuItem::separator(), item(Command::NewTab)]);
	if super::vtabs::vertical(app) {
		items.push(item(Command::NewSession));
	}
	items.extend(tab_moves(app, id, inactive));
	let lock_at = items.len();
	items.push(MenuItem::separator());
	if split {
		items.push(item(Command::ClosePane));
	}
	// Close tab closes the tabs picked together ([`super::tabbar::picked`]).
	let mut close = item(Command::CloseTab);
	let picked = tabbar::picked(app);
	if !picked.is_empty() {
		close.label = stencil_i18n::tr!("core.menus.close_tabs", count = picked.len());
	}
	items.push(close);
	if inactive {
		items = items.into_iter().map(|row| opening(row, id)).collect();
	}
	// In a horizontal strip (especially with one session, where the session
	// button hides and empty bar chrome is a window drag region), a tab's
	// menu is the non-drag control for its session's rename, color and lock
	// without switching tabs.
	if !super::vtabs::vertical(app)
		&& !super::phone::on(app)
		&& let Some(space_color) = app.session.space_of(space).map(|s| s.color)
	{
		#[cfg_attr(not(native), expect(unused_mut, reason = "only native windows run plugins"))]
		let mut session_items = vec![
			MenuItem::new(Command::RenameSession.label_in(app))
				.lead(Command::RenameSession.icon())
				.sub(keycaps(Command::RenameSession))
				.on_click(move |doc: &mut Document| {
					super::defer(doc, move |app| {
						let anchor = super::sessions::anchor(app);
						rename_session(app, space, anchor);
					});
				}),
			MenuItem::row(stencil_i18n::tr!("core.menus.color"), space_swatches(space, space_color))
				.lead(Icon::Palette),
			MenuItem::separator(),
			session_lock(app, space),
		];
		#[cfg(native)]
		push_plugin_items(&mut session_items, app.plugins.session_items(&app.session, space));
		items.insert(
			lock_at,
			MenuItem::submenu(stencil_i18n::tr!("phone.switch.session"), session_items)
				.lead(Icon::Stack),
		);
	} else {
		items.insert(lock_at, session_lock(app, space));
	}
	// Turning this tab's alerts on or off does not open it.
	items.insert(alerts_at, alerts(app, id));
	// Copying this tab's id needs no switch either.
	let mut copy = item(Command::CopyTabId);
	copy.on_click = Some(Rc::new(move |doc: &mut Document| {
		super::defer(doc, move |app| super::commands::copy_tab_id(app, id));
	}));
	items.insert(id_at, copy);
	// Outside `opening`: plugins get the pressed tab, not a focus change.
	#[cfg(native)]
	push_plugin_items(&mut items, app.plugins.tab_items(&app.session, id, &picked));
	let menu = open(app, x, y, invoker, items);
	at_pointer(app, menu, invoker);
	draft(app, menu, id);
}

/// Tab `id`'s Move submenu: a step left and right (up and down in a
/// column, [`super::vtabs::column`]) among its session's tabs, then every
/// other session on its host, then another window; nothing with nowhere to
/// go. No steps in side tabs that aren't in the sessions' order
/// ([`super::vtabs::ordered`]). The steps and the window act on the open tab:
/// in another tab's menu (`inactive`) they open it first ([`opening`]).
fn tab_moves(app: &Tern, id: u64, inactive: bool) -> Option<MenuItem> {
	let space = app.session.tab_by_id(id)?.space;
	let on_tab = |row: MenuItem| if inactive { opening(row, id) } else { row };
	let mut moves = Vec::new();
	if app.session.space_tabs(space).len() > 1 && super::vtabs::ordered(app) {
		let (back, ahead) = if super::vtabs::column(app) {
			(stencil_i18n::tr!("core.menus.up"), stencil_i18n::tr!("core.menus.down"))
		} else {
			(stencil_i18n::tr!("core.menus.left"), stencil_i18n::tr!("core.menus.right"))
		};
		moves.extend([
			on_tab(short(Command::MoveTabLeft, back)),
			on_tab(short(Command::MoveTabRight, ahead)),
		]);
	}
	let sessions = session_destinations(app, id);
	if !sessions.is_empty() {
		if !moves.is_empty() {
			moves.push(MenuItem::separator());
		}
		moves.push(MenuItem::section(stencil_i18n::tr!("core.menus.sessions")));
		moves.extend(sessions);
	}
	if Command::MoveTabToWindow.available(app) {
		if !moves.is_empty() {
			moves.push(MenuItem::separator());
		}
		moves
			.push(on_tab(short(Command::MoveTabToWindow, stencil_i18n::tr!("core.menus.to_window"))));
	}
	(!moves.is_empty()).then(|| move_submenu(moves))
}

/// `row` choosing on tab `id`: its command acts on the open tab, so a click
/// opens tab `id` first.
fn opening(mut row: MenuItem, id: u64) -> MenuItem {
	if let Some(run) = row.on_click.take() {
		row.on_click = Some(Rc::new(move |doc: &mut Document| {
			super::defer(doc, move |app| {
				if let Some(index) = app.session.tab_index(id) {
					tabbar::select(app, index);
				}
			});
			run(doc);
		}));
	}
	row
}

/// Ends a menu with the plugins' items for it, under their own separator.
#[cfg(native)]
fn push_plugin_items(items: &mut Vec<MenuItem>, extra: Vec<crate::plugins::MenuEntry>) {
	if extra.is_empty() {
		return;
	}
	items.push(MenuItem::separator());
	items.extend(extra.into_iter().map(|entry| {
		MenuItem::new(entry.title)
			.lead(entry.icon)
			.on_click(move |doc: &mut Document| {
				let action = entry.action.clone();
				super::defer(doc, move |app| action.run(app));
			})
	}));
}

fn session_lock(app: &Tern, space: u64) -> MenuItem {
	let label = if app.session.is_locked(space) {
		stencil_i18n::tr!("core.menus.unlock_session")
	} else {
		stencil_i18n::tr!("core.menus.lock_session")
	};
	MenuItem::new(label)
		.lead(Icon::Lock)
		.on_click(move |doc: &mut Document| {
			super::defer(doc, move |app| {
				let locked = app.session.is_locked(space);
				app.session.set_locked(space, !locked);
				app.render();
			});
		})
}

/// The tab menus' row muting tab `id` or letting its alerts through again. It
/// says what it does, as [`session_lock`] does: a check would indent every
/// other row of the menu.
fn alerts(app: &Tern, id: u64) -> MenuItem {
	let muted = app.session.inbox.muted(id);
	let (label, icon) = if muted {
		(stencil_i18n::tr!("core.menus.unmute_tab"), Icon::Bell)
	} else {
		(stencil_i18n::tr!("phone.attention.mute_tab"), Icon::BellOff)
	};
	MenuItem::new(label)
		.lead(icon)
		.on_click(move |doc: &mut Document| {
			super::defer(doc, move |app| super::attention::set_alerts(app, id, muted));
		})
}

/// The menu of session `space` (its vertical list head `head`, or the tab
/// bar's session button): rename, color label, start folder, a new tab in it,
/// a new session on its host, lock and close, then the plugins' items.
pub fn session_menu(app: &mut Tern, space: u64, head: NodeId, x: f32, y: f32) {
	let Some(color) = app.session.space_of(space).map(|s| s.color) else {
		return;
	};
	let row = |command: Command| {
		MenuItem::new(command.label_in(app))
			.lead(command.icon())
			.sub(keycaps(command))
	};
	let create = |command: Command| {
		row(command).on_click(move |doc: &mut Document| {
			super::defer(doc, move |app| {
				if space != app.session.space {
					app.session.switch_space(space);
				}
				if space == app.session.space {
					command.run(app);
				}
			});
		})
	};
	#[cfg_attr(not(native), expect(unused_mut, reason = "only native windows run plugins"))]
	let mut items = vec![
		row(Command::RenameSession).on_click(move |doc: &mut Document| {
			super::defer(doc, move |app| rename_session(app, space, head));
		}),
		MenuItem::row(stencil_i18n::tr!("core.menus.color"), space_swatches(space, color))
			.lead(Icon::Palette),
		row(Command::SetSessionStartFolder).on_click(move |doc: &mut Document| {
			super::defer(doc, move |app| edit_session_start_folder(app, space, head));
		}),
		MenuItem::separator(),
		create(Command::NewTab),
		create(Command::NewSession),
		MenuItem::separator(),
		session_lock(app, space),
		row(Command::CloseSession).on_click(move |doc: &mut Document| {
			super::defer(doc, move |app| {
				guard::close(app, guard::Target::Space(space));
			});
		}),
	];
	#[cfg(native)]
	push_plugin_items(&mut items, app.plugins.session_items(&app.session, space));
	open_at(app, x, y, items);
}

/// The Move to Session rows for tab `id`: every other session on its host.
fn session_destinations(app: &Tern, id: u64) -> Vec<MenuItem> {
	let Some(from) = app.session.tab_by_id(id).map(|t| t.space) else {
		return Vec::new();
	};
	app.session
		.spaces
		.iter()
		.filter(|s| s.id != from && host_of(s.id) == host_of(from))
		.map(|space| {
			let to = space.id;
			MenuItem::new(space.name.clone()).on_click(move |doc: &mut Document| {
				super::defer(doc, move |app| {
					app.session.move_tab_to_space(id, to);
					app.render();
				});
			})
		})
		.collect()
}

/// The tab menus' resource limit rows for tab `id`: a vCPU slider (Off,
/// then 1 up to the host's logical CPUs) and a RAM slider (Off, then
/// [`RAM_GIB`] up to its memory), both disabled with the reason as their
/// tooltip where the tab's host cannot limit it. The sliders move the menu's
/// draft ([`draft`]). On this Mac, while Tern's limits helper waits to be
/// allowed, a row under them opens Login Items for it
/// ([`crate::limits::allow_helper`]).
fn limit_rows(app: &Tern, id: u64) -> Vec<MenuItem> {
	let s = &app.session;
	let Some(tab) = s.tab_by_id(id) else {
		return Vec::new();
	};
	let (limits, local) = (tab.limits, host_of(tab.space) == LOCAL);
	let room = s.limits_room(id);
	let (cpus, ram) = match room {
		Ok(room) => (cpu_steps(room), ram_steps(room)),
		// Only what it is now, which cannot change.
		Err(_) => (vec![limits.cpus], vec![limits.memory_mib]),
	};
	let why = room.err();
	let cpu = limit_slider("vCPU", cpus, limits.cpus, why.as_deref(), cpu_text, |l, v| l.cpus = v);
	let ram = limit_slider("RAM", ram, limits.memory_mib, why.as_deref(), ram_text, |l, v| {
		l.memory_mib = v;
	});
	let mut rows = vec![
		limit_row("vCPU", Icon::Cpu, cpu, why.as_deref()),
		limit_row("RAM", Icon::Ram, ram, why.as_deref()),
	];
	if local && why.is_none() && crate::limits::helper_held_back() {
		rows.push(
			MenuItem::new(stencil_i18n::tr!("core.menus.allow_the_limits_helper_in_login_items"))
				.detail(stencil_i18n::tr!(
					"core.menus.the_kernel_then_holds_limits_without_it_tern_pauses"
				))
				.on_click(|_| crate::limits::allow_helper()),
		);
	}
	rows
}

/// The tab menu's Send to cloud (the active tab): an unlabeled row of three
/// tiles (`.tn-szs`), Small, Default and Large, each a rack of server units
/// (one, two, four) over its vCPUs and memory; the size's name and the
/// action are in its tooltip. A click (⏎ / Space on the focused one, ←/→
/// between them) sends the tab at that size; the size Send would pick for
/// tab `limits` ([`super::cloud::recommended`]) is ringed (`.rec`). Without
/// a send possible, the row and its tiles are disabled with why as their
/// tooltip.
#[cfg(cloud)]
fn send_row(app: &Tern, limits: Limits) -> MenuItem {
	let why = super::cloud::unavailable(app);
	let initial = super::cloud::recommended(app, limits);
	let hint = why.clone();
	let tiles = MenuChild::new(move |ui, slot| {
		let host = ui!(retain ui, slot => <span class="tn-szs"/>);
		tab_menu_skin(ui, host);
		ui.watch_context::<Recommended>(host, move |ui, host| {
			let rec = ui.context::<Recommended>(host).map_or(initial, |r| r.0);
			ui!(patch ui, host =>
				<span class="tn-szs">
					for size in MachineSize::ALL, key = size.wire() {
						<button class="tn-sz" class:rec={size == rec} data-size={size.wire()} role="menuitem"
							disabled={hint.is_some()} aria-label={size_label(size, size == rec)}
							title={hint.clone().unwrap_or_else(|| stencil_i18n::tr!("core.menus.send_to_cloud_on_a_value1_machine", value1 = stencil_i18n::Arg::display(&(size_name(size)))))}
							on:click={move |doc: &mut Document, _| super::defer(doc, move |app| send_at(app, size))}
							on:keydown={move |doc: &mut Document, ev: &mut Event| {
								if matches!(ev.key, Some(Key::Enter | Key::Space)) {
									ev.prevent();
									ev.stop();
									super::defer(doc, move |app| send_at(app, size));
								}
							}}>
							<span class="tn-sz-g" aria-hidden="true"><span/><span/><span/><span/></span>
							<span class="tn-sz-c">{stencil_i18n::tr!("core.menus.value1_vcpu", value1 = stencil_i18n::Arg::display(&(size.vcpus())))}</span>
							<span class="tn-sz-m">{tabbar::memory_text(size.memory_mib())}</span>
						</button>
					}
				</span>
			);
		});
		stencil_kit::focus::roving_manual(ui, host, stencil_kit::focus::Axis::Row);
	});
	let row = MenuItem::bare_row(stencil_i18n::tr!("core.menus.send_to_cloud"), tiles);
	match why {
		Some(why) => row.disabled(true).title(why),
		None => row,
	}
}

#[cfg(cloud)]
#[derive(PartialEq)]
struct Recommended(MachineSize);

/// Size `size`'s name, as the tab menu's tile tooltips say it.
#[cfg(cloud)]
fn size_name(size: MachineSize) -> std::borrow::Cow<'static, str> {
	match size {
		MachineSize::Small => {
			stencil_i18n::tr!("core.menus.small")
		},
		MachineSize::Default => {
			stencil_i18n::tr!("core.menus.default")
		},
		MachineSize::Large => {
			stencil_i18n::tr!("core.menus.large")
		},
	}
}

/// Names the tile and its recommendation for assistive tech.
#[cfg(cloud)]
fn size_label(size: MachineSize, rec: bool) -> String {
	let cue = if rec {
		stencil_i18n::tr!("core.menus.recommended")
	} else {
		"".into()
	};
	stencil_i18n::tr!(
		"core.menus.send_to_cloud_on_a_value1_machine_value2_cue",
		value1 = stencil_i18n::Arg::display(&(size_name(size))),
		value2 = stencil_i18n::Arg::from(size.localized_label()),
		cue = cue.as_ref()
	)
}

/// Moves the tab menu's recommended size tile to the size the sliders'
/// draft calls for.
#[cfg(cloud)]
fn recommend(app: &mut Tern) {
	let Some(Draft { menu, now, .. }) = app.menus.draft else {
		return;
	};
	let rec = super::cloud::recommended(app, now);
	app.ui.provide(menu.root, Recommended(rec));
}

/// A size tile chosen: the menu closes (its limits draft applying) and the
/// active tab goes to the cloud on a `size` machine.
#[cfg(cloud)]
fn send_at(app: &mut Tern, size: MachineSize) {
	close(app);
	super::cloud::start_sized(app, Some(size));
}

/// A limit slider's row, disabled with `why` as its tooltip.
fn limit_row(label: &str, icon: Icon, slider: MenuChild, why: Option<&str>) -> MenuItem {
	let row = MenuItem::row(label, slider).lead(icon);
	match why {
		Some(why) => row.disabled(true).title(why),
		None => row,
	}
}

/// A slider named `label` over `steps` (`None`: Off), on the last one not
/// over `now`, labeling each with `text`; it writes the step into the
/// draft with `set`. `why`: why it is disabled.
fn limit_slider<T: Copy + Ord + 'static>(
	label: &str,
	steps: Vec<Option<T>>,
	now: Option<T>,
	why: Option<&str>,
	text: fn(T) -> String,
	set: fn(&mut Limits, Option<T>),
) -> MenuChild {
	let value = steps.iter().rposition(|&s| s <= now).unwrap_or(0);
	let texts = steps
		.iter()
		.map(|s| s.map_or_else(|| String::from(stencil_i18n::tr!("core.menus.off")), text))
		.collect();
	let slider = Slider::new(label, texts)
		.value(value)
		.disabled(why.is_some());
	MenuChild::new(move |doc: &mut Document, slot: NodeId| {
		let root = doc.mount_component::<Slider>(slot, slider);
		doc.add_class(root, "tn-limit-slider");
		#[cfg(desktop)]
		doc.attach_component_sheets(root, "slider", &[super::cloud::CLOUD]);
		doc.on_action::<SliderAction>(root, move |doc, act| {
			if let SliderAction::Input(i) = *act
				&& let Some(&v) = steps.get(i)
			{
				super::defer(doc, move |app| {
					let Some(d) = app.menus.draft.as_mut() else {
						return;
					};
					if !app.ui.inclusive_ancestors(root).any(|n| n == d.menu.root) {
						return;
					}
					set(&mut d.now, v);
					#[cfg(cloud)]
					recommend(app);
				});
			}
			true
		});
	})
}

/// The vCPU slider's steps: Off, then 1 up to the host's logical CPUs.
pub(super) fn cpu_steps(room: Room) -> Vec<Option<NonZeroU16>> {
	std::iter::once(None)
		.chain((1..=room.cpus).filter_map(NonZeroU16::new).map(Some))
		.collect()
}

/// The RAM slider's steps: Off, then each of [`RAM_GIB`] the host's
/// memory holds, in MiB.
pub(super) fn ram_steps(room: Room) -> Vec<Option<NonZeroU32>> {
	std::iter::once(None)
		.chain(
			RAM_GIB
				.iter()
				.map(|gib| gib * 1024)
				.take_while(|&mib| mib <= room.memory_mib)
				.filter_map(NonZeroU32::new)
				.map(Some),
		)
		.collect()
}

/// A vCPU step's text: the count.
fn cpu_text(cpus: NonZeroU16) -> String {
	cpus.to_string()
}

/// A RAM step's text: `8 GB`.
fn ram_text(mib: NonZeroU32) -> String {
	tabbar::memory_text(mib.get())
}

/// Starts the limit sliders' draft for tab `id` in open menu `menu`.
fn draft(app: &mut Tern, menu: MenuHandle, id: u64) {
	let Some(was) = app.session.tab_by_id(id).map(|t| t.limits) else {
		return;
	};
	app.menus.draft = Some(Draft { menu, tab: id, was, now: was });
}

/// Opens an overview card's menu without activating its tab or session.
pub fn overview_tab(app: &mut Tern, id: u64, anchor: NodeId, x: f32, y: f32) {
	let Some(tab) = app.session.tab_by_id(id) else {
		return;
	};
	let space = tab.space;
	let sessions = session_destinations(app, id);
	let mut items = vec![
		MenuItem::new(rename_tab_label(&app.session, space, id))
			.lead(Icon::Pen)
			.on_click(move |doc: &mut Document| {
				super::defer(doc, move |app| rename_tab(app, id, anchor));
			}),
		alerts(app, id),
	];
	if !sessions.is_empty() {
		let mut moves = vec![MenuItem::section(stencil_i18n::tr!("core.menus.sessions"))];
		moves.extend(sessions);
		items.push(move_submenu(moves));
	}
	items.push(MenuItem::separator());
	items.extend(limit_rows(app, id));
	items.extend([
		MenuItem::separator(),
		MenuItem::new(stencil_i18n::tr!("core.menus.close_tab"))
			.lead(Command::CloseTab.icon())
			.on_click(move |doc: &mut Document| {
				super::defer(doc, move |app| {
					super::guard::close(app, super::guard::Target::Tab(id));
				});
			}),
	]);
	let menu = open_at(app, x, y, items);
	draft(app, menu, id);
}

fn tab_menu_skin(ui: &mut Document, host: NodeId) {
	ui.attach_component_sheets(host, "tn-tab-menu", &[
		tabbar::TABS,
		#[cfg(desktop)]
		super::cloud::CLOUD,
	]);
}

fn swatch_label(color: TabColor) -> Cow<'static, str> {
	match color {
		TabColor::Red => stencil_i18n::tr!("core.menus.swatch_red"),
		TabColor::Orange => stencil_i18n::tr!("core.menus.swatch_orange"),
		TabColor::Yellow => stencil_i18n::tr!("core.menus.swatch_yellow"),
		TabColor::Green => stencil_i18n::tr!("core.menus.swatch_green"),
		TabColor::Teal => stencil_i18n::tr!("core.menus.swatch_teal"),
		TabColor::Blue => stencil_i18n::tr!("core.menus.swatch_blue"),
		TabColor::Purple => stencil_i18n::tr!("core.menus.swatch_purple"),
		TabColor::Pink => stencil_i18n::tr!("core.menus.swatch_pink"),
	}
}

/// Color swatches for a tab or session menu: every [`TabColor`], `current`
/// checked. A click labels the target; on the checked one it takes the color
/// off (as Finder's tag colors do), its × showing under the pointer.
fn color_swatches(
	current: Option<TabColor>,
	apply: impl Fn(&mut Tern, Option<TabColor>) + Copy + 'static,
) -> MenuChild {
	MenuChild::new(move |ui, slot| {
		let remove = stencil_i18n::tr!("core.menus.remove_color");
		let host = ui!(retain ui, slot =>
			<span class="tn-tc-sws">
				for color in TabColor::ALL, key = color.key() {
					<button class="tn-tc-sw" class:on={Some(color) == current}
						data-tc={color.key()} role="menuitemcheckbox"
						aria-checked={(Some(color) == current).to_string()} aria-label={swatch_label(color)}
						title={if Some(color) == current { remove.clone() } else { swatch_label(color) }}
						on:click={move |doc: &mut Document, _| {
							let pick = (Some(color) != current).then_some(color);
							super::defer(doc, move |app| {
								apply(app, pick);
								app.render();
							});
						}}><i:x/></button>
				}
			</span>
		);
		tab_menu_skin(ui, host);
	})
}

/// The tab menu's color swatches.
fn swatches(id: u64, current: Option<TabColor>) -> MenuChild {
	color_swatches(current, move |app, pick| app.session.color_tab(id, pick))
}

/// The session menu's color swatches.
fn space_swatches(space: u64, current: Option<TabColor>) -> MenuChild {
	color_swatches(current, move |app, pick| app.session.color_space(space, pick))
}

/// Opens the active tab's rename field, shared with the session when linked.
pub fn rename(app: &mut Tern) {
	if let Some(id) = app.session.tab().map(|t| t.id) {
		rename_tab(app, id, tabbar::anchor(app));
	}
}

fn rename_tab_label(s: &crate::session::Session, space: u64, tab: u64) -> Cow<'static, str> {
	if s.shared_name_tab(space) == Some(tab) {
		Command::RenameSession.label()
	} else {
		Command::Rename.label()
	}
}

/// Opens the shared rename field for a tab, active or not, at its card,
/// offering the name Tidy tab title would give it
/// ([`crate::session::Session::tidy_name`]) when that is another.
fn rename_tab(app: &mut Tern, id: u64, anchor: NodeId) {
	close(app);
	let Some(tab) = app.session.tab_by_id(id) else {
		return;
	};
	let current = app.session.tab_title(tab);
	let blank = app.session.auto_title(tab);
	let tidy = app.session.tidy_name(id);
	let shared = app.session.shared_name_tab(tab.space) == Some(id);
	let title = if shared {
		stencil_i18n::tr!("core.menus.rename_session")
	} else {
		stencil_i18n::tr!("core.menus.rename_tab_2")
	};
	let space_color = shared.then(|| {
		let color = app.session.space_of(tab.space).and_then(|s| s.color);
		(tab.space, color)
	});
	open_rename(app, &title, &current, &blank, anchor, Renaming::Tab(id), tidy, space_color);
}

/// Opens the rename field under `anchor` for session `id`, holding its name
/// and a swatch row to tint its top bar: under the session button for Rename
/// session…, under its row in the session switcher ([`super::palette`]).
pub fn rename_session(app: &mut Tern, id: u64, anchor: NodeId) {
	if let Some(tab) = app.session.shared_name_tab(id) {
		return rename_tab(app, tab, anchor);
	}
	close(app);
	let Some((current, color)) = app.session.space_of(id).map(|s| (s.name.clone(), s.color)) else {
		return;
	};
	open_rename(
		app,
		&stencil_i18n::tr!("core.menus.rename_session"),
		&current,
		&current,
		anchor,
		Renaming::Session(id),
		None,
		Some((id, color)),
	);
}

/// Edit the captured Session without switching to it. `anchor` is the
/// control or switcher row that opened the editor.
pub fn edit_session_start_folder(app: &mut Tern, id: u64, anchor: NodeId) {
	use super::git::pathpick;

	close(app);
	if super::phone::on(app) {
		super::phone_start_folder::open(app, id);
		return;
	}
	let (name, value, source) = match session_folder::draft(app, id) {
		Ok(draft) => draft,
		Err(error) => return error.show(app),
	};
	let title = Command::SetSessionStartFolder.label_in(app);
	let label = stencil_i18n::tr!("prefs.pages.start_folder");
	app.menus.opener = opener(app);
	let (origin, body) = editor_mount(app, anchor);
	let ui = &mut app.ui;
	let pop = ui!(retain ui, body =>
		<div class="pop tn-rename tn-session-start-folder" role="dialog" aria-label={title.as_ref()}/>
	);
	ui.attach_component_sheets(pop, stencil_kit::POPUP_HOST, &[super::git::DIALOG]);
	let picker = pathpick::mount_expression(app, pop, &name, &value, &label, source);
	let input = picker.input;
	app.ui.set_attr(input, "aria-label", label.into_owned());
	SessionFolder::bind(app, id, pop, picker, false);
	app.ui.set_attr(input, "enterkeyhint", "done");
	app.ui.on_event(input, EventKind::Blur, move |doc, _| {
		super::defer(doc, move |app| cancel_editor(app, pop));
	});
	show_editor(app, pop, origin, true);
	app.ui.focus(input);
}

/// Opens the rename field under `anchor` for remote host `id`, holding
/// `current`: the name Tern shows for it. Cosmetic: no reconnect, the
/// pinned key stays.
#[cfg(native)]
pub fn rename_host(
	app: &mut Tern,
	anchor: NodeId,
	id: crate::session::hosts::HostId,
	current: &str,
) {
	close(app);
	let blank = app
		.session
		.host(id)
		.and_then(crate::session::hosts::Host::own_name)
		.unwrap_or_default();
	open_rename(
		app,
		&stencil_i18n::tr!("core.menus.rename_host"),
		current,
		&blank,
		anchor,
		Renaming::Host(id),
		None,
		None,
	);
}

/// Opens the rename field under `anchor` for saved host `spec` (in the
/// hosts file, not in the window), holding `current`.
#[cfg(native)]
pub fn rename_saved_host(
	app: &mut Tern,
	anchor: NodeId,
	spec: crate::daemon::remote::HostSpec,
	current: &str,
) {
	close(app);
	let blank = spec.name();
	open_rename(
		app,
		&stencil_i18n::tr!("core.menus.rename_host"),
		current,
		&blank,
		anchor,
		Renaming::Saved(spec),
		None,
		None,
	);
}

/// Opens the title field under `anchor` (a GitHub page's Edit title) for
/// pull request (`pull`) or issue `number` of `repo`, holding `current`;
/// ↵ retitles it on GitHub.
pub fn rename_github(
	app: &mut Tern,
	anchor: NodeId,
	current: &str,
	repo: crate::github::Repo,
	number: u64,
	pull: bool,
) {
	close(app);
	open_rename(
		app,
		&stencil_i18n::tr!("github.more.save_title"),
		current,
		&stencil_i18n::tr!("github.more.title"),
		anchor,
		Renaming::GitHub(repo, number, pull),
		None,
		None,
	);
	if let Some(pop) = app.menus.editor {
		app.ui.add_class(pop, "wide");
	}
}

/// Opens the name field under `anchor` (the block's profile chip) for a new
/// website data profile, which browser block `id` moves to.
pub fn new_profile(app: &mut Tern, id: u64, anchor: NodeId) {
	close(app);
	open_rename(
		app,
		&stencil_i18n::tr!("core.menus.new_profile"),
		"",
		&stencil_i18n::tr!("core.menus.profile_name"),
		anchor,
		Renaming::Profile(id),
		None,
		None,
	);
}

/// Opens the name field under `anchor` (a row of the Functions list, or its New
/// folder button) for a function folder of disassembler block `id`.
pub fn name_function_folder(app: &mut Tern, id: u64, anchor: NodeId, edit: FolderEdit) {
	close(app);
	let (title, current) = match &edit {
		FolderEdit::Create { .. } => (stencil_i18n::tr!("disasm.new_folder_title"), String::new()),
		FolderEdit::Rename { path } => {
			let name = path.rsplit('/').next().unwrap_or_default();
			(stencil_i18n::tr!("disasm.rename_folder_title"), name.to_owned())
		},
	};
	open_rename(
		app,
		&title,
		&current,
		&stencil_i18n::tr!("disasm.folder_name"),
		anchor,
		Renaming::FunctionFolder(id, edit),
		None,
		None,
	);
}

/// The rename field under `anchor`, holding `current`: a menu whose first
/// row is the field itself, borderless, `blank` (what a blank name gives)
/// as its italic placeholder and `title` (what ↵ does) at its end; `tidy`,
/// a name it offers (a tab's tidy title), is a row under it, and
/// `space_color` adds a keyboard-operable color swatch row for session `id`
/// (Tab / Shift+Tab moves between the field and the swatches without losing
/// the draft, ←/→/Home/End step through swatches, Space/Enter toggles the
/// focused color, Esc cancels). ↓ and ↑ move the highlight between the field
/// and offer, typing brings it back to the field, and ↵ in the field saves
/// the highlighted one, as a click on the offer does. No title, no key
/// legend, no buttons: ↵, Esc and a press outside say themselves. On a
/// phone it docks at the window's foot, above the keyboard
/// (phone-layout.css), instead of under `anchor`.
#[allow(clippy::too_many_arguments, reason = "internal popover builder")]
fn open_rename(
	app: &mut Tern,
	title: &str,
	current: &str,
	blank: &str,
	anchor: NodeId,
	target: Renaming,
	tidy: Option<String>,
	space_color: Option<(u64, Option<TabColor>)>,
) {
	app.menus.opener = opener(app);
	let (origin, body) = editor_mount(app, anchor);
	let ui = &mut app.ui;
	let (mut row, mut field, mut offer, mut sws) =
		(NodeId::default(), NodeId::default(), NodeId::default(), NodeId::default());
	// Patch markup binds only a closure literal as a handler (any other
	// expression is an action it emits): the offer's click takes its own copy.
	let offered = tidy.clone().unwrap_or_default();
	let remove = stencil_i18n::tr!("core.menus.remove_color");
	let pop = ui!(retain ui, body =>
		<div class="pop tn-rename" class:has-colors={space_color.is_some()} role="dialog" aria-label={title.to_owned()}>
			<div class="tn-rename-row sel" data-field="" ref={&mut row}>
				<i:pen/>
				<div class="tn-rename-slot" ref={&mut field}></div>
				<span class="tn-rename-act">{title.to_owned()}</span>
			</div>
			if let Some(name) = tidy.clone() {
				<button class="tn-rename-offer" ref={&mut offer} tabindex="-1"
					on:pointerdown={|_: &mut Document, ev: &mut Event| ev.prevent()}
					on:click={move |doc: &mut Document, _: &mut Event| {
						let name = offered.clone();
						super::defer(doc, move |app| {
							if let Some(pop) = app.menus.editor {
								rename_commit(app, pop, &name);
							}
						});
					}}>
					<i:wand/>
					<span class="tn-rename-name">{name}</span>
					<span class="tn-rename-act">{stencil_i18n::tr!("core.menus.suggested")}</span>
				</button>
			}
			if let Some((space, current_color)) = space_color {
				<div class="tn-rename-colors">
					<i:palette/>
					<span class="tn-rename-color-lbl">{stencil_i18n::tr!("core.menus.color")}</span>
					<span class="tn-tc-sws" role="group" aria-label={stencil_i18n::tr!("core.menus.color")} ref={&mut sws}>
						for color in TabColor::ALL, key = color.key() {
							<button class="tn-tc-sw" class:on={Some(color) == current_color}
								tabindex={if Some(color) == current_color || (current_color.is_none() && color == TabColor::ALL[0]) { "0" } else { "-1" }}
								data-tc={color.key()} role="menuitemcheckbox"
								aria-checked={(Some(color) == current_color).to_string()}
								aria-label={swatch_label(color)}
								title={if Some(color) == current_color { remove.clone() } else { swatch_label(color) }}
								on:pointerdown={|_: &mut Document, ev: &mut Event| ev.prevent()}
								on:click={move |doc: &mut Document, _| {
									super::defer(doc, move |app| {
										toggle_rename_swatch(app, sws, space, color);
									});
								}}><i:x/></button>
						}
					</span>
				</div>
			}
		</div>
	);
	if space_color.is_some() {
		tab_menu_skin(ui, pop);
	}
	ui.set_state(pop, target);
	let edit_root = ui.mount_component::<InlineEdit>(
		field,
		InlineEdit::default()
			.value(current)
			.label(title)
			.class("tn-rename-in")
			.walk(space_color.is_some()),
	);
	// The slot is nested, so bind the whole row to its input explicitly.
	// A previous popover can still be fading when this one opens.
	let field_id = format!("tn-rename-{row:?}");
	ui.set_attr(row, "for", field_id.clone());
	ui.set_attr(edit_root, "id", field_id);
	ui.set_attr(edit_root, "placeholder", blank.to_owned());
	// The highlight: on the field (↵ saves what it holds) or on the offer.
	let pick = move |doc: &mut Document, offered: bool| {
		doc.toggle_class(row, "sel", !offered);
		doc.toggle_class(offer, "sel", offered);
	};
	if tidy.is_some() {
		ui.on_event(edit_root, EventKind::KeyDown, move |doc, ev| {
			let offered = match ev.key {
				Some(Key::Down) => true,
				Some(Key::Up) => false,
				_ => return,
			};
			ev.prevent();
			pick(doc, offered);
		});
	}
	if let Some((space, _)) = space_color {
		// Keyboard navigation inside the swatch row: ←/→/Home/End move the
		// roving focus between swatches, Space/Enter toggles the focused color
		// without disturbing the rename draft, Tab/Shift+Tab/↑ returns to the
		// name field, and Esc cancels.
		let focus_swatch = move |doc: &mut Document, target: NodeId| {
			for &btn in &doc.children(sws).to_vec() {
				doc.set_attr(btn, "tabindex", if btn == target { "0" } else { "-1" });
			}
			doc.toggle_class(row, "sel", false);
			doc.toggle_class(offer, "sel", false);
			doc.focus(target);
		};
		ui.on_event(sws, EventKind::KeyDown, move |doc, ev| {
			let buttons = doc.children(sws).to_vec();
			let Some(at) = doc
				.focused()
				.and_then(|f| buttons.iter().position(|&b| b == f))
			else {
				return;
			};
			match ev.key {
				Some(Key::Left) => {
					ev.prevent();
					ev.stop();
					let next = if at == 0 { buttons.len() - 1 } else { at - 1 };
					focus_swatch(doc, buttons[next]);
				},
				Some(Key::Right) => {
					ev.prevent();
					ev.stop();
					focus_swatch(doc, buttons[(at + 1) % buttons.len()]);
				},
				Some(Key::Home) => {
					ev.prevent();
					ev.stop();
					focus_swatch(doc, buttons[0]);
				},
				Some(Key::End) => {
					ev.prevent();
					ev.stop();
					focus_swatch(doc, buttons[buttons.len() - 1]);
				},
				Some(Key::Enter | Key::Space) => {
					ev.prevent();
					ev.stop();
					let color = TabColor::ALL[at];
					super::defer(doc, move |app| {
						toggle_rename_swatch(app, sws, space, color);
					});
				},
				Some(Key::Tab | Key::Up) => {
					ev.prevent();
					ev.stop();
					pick(doc, false);
					doc.focus(edit_root);
				},
				Some(Key::Escape) => {
					ev.prevent();
					ev.stop();
					super::defer(doc, move |app| cancel_editor(app, pop));
				},
				_ => {},
			}
		});
		// Leaving the popover via Tab/click outside from a swatch closes it,
		// while moving between swatches or back to the input keeps the draft.
		ui.on_event(pop, EventKind::FocusOut, move |doc, _| {
			super::defer(doc, move |app| {
				let inside = app
					.ui
					.focused()
					.is_some_and(|f| app.ui.closest(f, ".tn-rename") == Some(pop));
				if !inside {
					cancel_editor(app, pop);
				}
			});
		});
	}
	ui.on_action::<InlineEditAction>(edit_root, move |doc, act| {
		match act {
			InlineEditAction::Commit(name) => {
				let name = match &tidy {
					Some(offered) if doc.has_class(offer, "sel") => offered.clone(),
					_ => name.clone(),
				};
				super::defer(doc, move |app| rename_commit(app, pop, &name));
			},
			InlineEditAction::Blur(_) => {
				let inside = doc
					.focused()
					.is_some_and(|f| doc.closest(f, ".tn-rename") == Some(pop));
				if !inside {
					super::defer(doc, move |app| cancel_editor(app, pop));
				}
			},
			InlineEditAction::Cancel => {
				super::defer(doc, move |app| cancel_editor(app, pop));
			},
			InlineEditAction::Input(_) => pick(doc, false),
			InlineEditAction::Move(_, dir) if space_color.is_some() => {
				let buttons = doc.children(sws).to_vec();
				let target = match dir {
					InlineEditDirection::Next => buttons
						.iter()
						.copied()
						.find(|&b| doc.has_class(b, "on"))
						.or_else(|| buttons.first().copied()),
					InlineEditDirection::Previous => buttons
						.iter()
						.copied()
						.find(|&b| doc.has_class(b, "on"))
						.or_else(|| buttons.last().copied()),
				};
				if let Some(target) = target {
					for &btn in &buttons {
						doc.set_attr(btn, "tabindex", if btn == target { "0" } else { "-1" });
					}
					doc.toggle_class(row, "sel", false);
					doc.toggle_class(offer, "sel", false);
					doc.focus(target);
				}
			},
			InlineEditAction::Move(..) => {},
		}
		true
	});
	show_editor(app, pop, origin, false);
	// The switcher's query keeps keyboard focus until the editor is in
	// the top layer. Row shortcuts must not run while renaming.
	app.ui.focus(edit_root);
}

/// The anchor and logical mount of an editor in the current window layout.
fn editor_mount(app: &Tern, anchor: NodeId) -> (NodeId, NodeId) {
	let origin = if app.ui.contains(anchor) {
		anchor
	} else {
		app.ui.body()
	};
	let body = tern_plugins::replica::slots::resolve(
		&app.ui,
		origin,
		tern_plugins::replica::slots::Slot::Menu,
	)
	.expect("shell menu mount");
	(origin, body)
}

/// Shows editor `pop` under `origin`; one that may `flip` opens over it
/// where its completions have no room under it. A phone docks it at the
/// window's foot (phone-layout.css).
fn show_editor(app: &mut Tern, pop: NodeId, origin: NodeId, flip: bool) {
	if !super::phone::on(app) {
		let rect = app.ui.rect(origin);
		// The field stays where it opens, so a tab still sliding over gets it
		// under where the tab comes to rest.
		let raw = rect.raw() - tabbar::shift(app, origin);
		if !flip {
			place_at(&mut app.ui, pop, raw.x, raw.y + raw.h + 6.0);
		} else if origin == app.ui.body() || raw.is_empty() {
			place_at(&mut app.ui, pop, 8.0, 56.0);
		} else {
			app.ui.set_layer_anchor_sizing(
				pop,
				Some(AnchorPlacement {
					anchor: Anchor::Rect(rect),
					prefer: Side::Below,
					gap:    6.0,
					margin: 8.0,
				}),
				AnchorSizing::Fixed(Overflow::Flip),
			);
		}
		super::dock::seat(app, pop, Some(origin), raw.x, raw.y);
	}
	app.menus.editor = Some(pop);
	app.ui.show_top_layer(
		pop,
		stencil_ui::top_layer::LayerTier::Popover,
		stencil_ui::top_layer::InputTrap::None,
	);
	app.ui
		.set_layer_key_scope(pop, stencil_ui::top_layer::KeyScope::Local);
	app.ui.set_layer_light_dismiss(pop, None);
	app.ui
		.on_layer_dismiss(pop, move |doc| super::defer(doc, move |app| cancel_editor(app, pop)));
}

/// Toggles session `space`'s `color` from the Rename session popover and
/// keeps the swatch row's `.on`, `aria-checked`, and tooltips in sync.
fn toggle_rename_swatch(app: &mut Tern, sws: NodeId, space: u64, color: TabColor) {
	let cur = app.session.space_of(space).and_then(|s| s.color);
	let pick = (cur != Some(color)).then_some(color);
	app.session.color_space(space, pick);
	if app.ui.contains(sws) {
		let remove = stencil_i18n::tr!("core.menus.remove_color");
		for &btn in &app.ui.children(sws).to_vec() {
			let key = app
				.ui
				.attr(btn, "data-tc")
				.and_then(|v| v.text())
				.map(Cow::into_owned);
			let on = pick.is_some_and(|c| Some(c.key()) == key.as_deref());
			app.ui.toggle_class(btn, "on", on);
			app.ui.set_attr(btn, "aria-checked", on.to_string());
			if let Some(c) = TabColor::ALL
				.into_iter()
				.find(|c| Some(c.key()) == key.as_deref())
			{
				let tip = if on { remove.clone() } else { swatch_label(c) };
				app.ui.set_attr(btn, "title", tip);
			}
		}
	}
	app.render();
}

/// Saves the edited name through the target's own operation.
fn rename_commit(app: &mut Tern, pop: NodeId, name: &str) {
	let Some(target) = app.ui.take_state::<Renaming>(pop) else {
		return;
	};
	match target {
		Renaming::Tab(id) => app.session.name_tab(id, Some(name)),
		Renaming::Session(id) => app.session.rename_space(id, name.to_owned()),
		Renaming::Profile(id) => super::webdata::new_profile(app, id, name),
		// GitHub takes no blank title.
		Renaming::GitHub(repo, number, pull) if !name.trim().is_empty() => {
			super::github::act(app, crate::github::Act::Edit {
				repo,
				number,
				pull,
				edit: crate::github::query::Edit::Title(name.trim().to_owned()),
			});
		},
		Renaming::GitHub(..) => {},
		Renaming::FunctionFolder(id, edit) => {
			// A folder needs a name.
			let name = name.trim();
			if !name.is_empty() {
				super::disasm::send_op(app, id, edit.named(name));
			}
		},
		#[cfg(native)]
		Renaming::Host(id) => app.session.rename_host(id, name),
		#[cfg(native)]
		Renaming::Saved(spec) => {
			if let Err(error) = crate::daemon::remote::rename_host(&spec, Some(name)) {
				stencil_kit::toast_level(
					&mut app.ui,
					stencil_kit::ToastLevel::Error,
					&stencil_i18n::tr!("core.menus.could_not_save_the_host_s_name"),
					&error.to_string(),
				);
			} else {
				super::prefs::refresh(app);
			}
		},
	}
	cancel_editor(app, pop);
}

/// A retiring editor's blur must not close its replacement.
fn cancel_editor(app: &mut Tern, pop: NodeId) {
	if app.menus.editor != Some(pop) {
		return;
	}
	let restore = app.menus.opener.take();
	// The palette owns focus when it closes, including while it animates out.
	let palette_closed = app.ui.state::<SessionFolder>(pop).is_some()
		&& !super::palette::is_open(app)
		&& restore.is_some_and(|n| app.ui.contains(n) && app.ui.closest(n, "#pal").is_some());
	close(app);
	app.render();
	if palette_closed {
		return;
	}
	// Saving a host name can rebuild the Settings row that opened the editor.
	if super::prefs::is_open(app) && restore.is_none_or(|n| !app.ui.contains(n)) {
		app.prefs.kit.focus(&mut app.ui);
	} else {
		super::stage::return_focus(app, restore);
	}
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use stencil_kit::{Menu, MenuItem};
	use stencil_ui::{InputEvent, Modifiers, NodeId, Pointer, PointerButton, PointerType, Tag};

	use super::super::{Paste, Tern, phone, softkeys};
	use crate::{session::Session, settings::Settings};

	#[test]
	fn markdown_menu_previews_only_whole_block_copy() {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let pane = app.session.focus_id().unwrap();
		app.session.pane_mut(pane).unwrap().term = Some(super::super::surface::omp_chat(
			serde_json::json!({}),
			crate::session::tests::Played,
		));
		app.render();
		for now in [0.0, 500.0, 1000.0] {
			stencil_window::update(&mut app, now);
		}
		let (at, root) = app
			.ui
			.query_all(".md p")
			.unwrap()
			.into_iter()
			.find_map(|p| {
				let rect = app.ui.rect(p).raw();
				let mut at = rect.center();
				at.x = rect.x + 8.0;
				let block = app.stage.surfaces(pane)?.markdown_at(&app.ui, at)?;
				Some((at, block.root))
			})
			.expect("a visible Markdown paragraph");
		let click = |app: &mut Tern, button, clicks| {
			let (x, y, pointer, mods) = (at.x, at.y, Pointer::MOUSE, Modifiers::default());
			app.stage.lend_terms(&mut app.session);
			app.ui
				.handle_input(InputEvent::PointerDown { x, y, button, clicks, pointer, mods });
			app.ui
				.handle_input(InputEvent::PointerUp { x, y, button, pointer, mods });
			app.stage.reclaim_terms(&mut app.session);
			app.drain_deferred();
		};
		click(&mut app, PointerButton::Secondary, 1);
		assert!(app.ui.has_class(root, "copy-target"));
		assert!(super::close(&mut app));
		assert!(!app.ui.has_class(root, "copy-target"));
		app.ui.update(2000.0);
		click(&mut app, PointerButton::Primary, 2);
		assert!(!stencil_ui::input::selection_text(&app.ui).is_empty());
		click(&mut app, PointerButton::Secondary, 1);
		assert!(super::is_open(&app));
		assert!(!app.ui.has_class(root, "copy-target"));
	}

	/// A screen on which a shell ran `runs`, each a line and its output, and
	/// takes input.
	fn ran(runs: &[(&str, &str)]) -> stencil_term::Screen {
		let config =
			stencil_term::Config { fold_long_output: true, ..stencil_term::Config::default() };
		let mut screen = stencil_term::Screen::with_config(80, 24, config);
		screen
			.set_surface_env(stencil_term::SurfaceEnv { keep_commands: true, ..screen.surface_env() });
		let prompt = "\x1b_npp;s;{\"status\":0}\x1b\\\x1b]133;A\x07  \x1b]133;B\x07";
		for (line, output) in runs {
			screen.feed(
				format!("{prompt}{line}\r\n\x1b]133;C;cmdline={line}\x07{output}\r\n\x1b]133;D;0\x07")
					.as_bytes(),
			);
		}
		screen.feed(prompt.as_bytes());
		screen
	}

	const THREE: [(&str, &str); 3] = [("one", "first"), ("two", "second"), ("three", "third")];

	/// A shell showing `screen` with Command blocks on, on a desktop or a
	/// tablet: the app, the pane and its blocks' rects, the prompt taking
	/// input last.
	fn shell(tablet: bool, screen: stencil_term::Screen) -> (Tern, u64, Vec<stencil_ui::gfx::Rect>) {
		let settings = Settings { command_blocks: true, ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1180.0, 820.0, 1.0);
		if tablet {
			phone::Script::Phone(None)
				.run(&mut app)
				.expect("the touch client");
			assert!(phone::client(&app) && !phone::on(&app), "a tablet");
		}
		let pane = app.session.focus_id().expect("a pane");
		let inbox = stencil_term::Inbox::new();
		app.session.pane_mut(pane).expect("the pane").term =
			Some(stencil_term::Terminal::remote(screen, crate::session::tests::Played, &inbox));
		app.render();
		for now in [0.0, 500.0, 1000.0] {
			stencil_window::update(&mut app, now);
		}
		app.stage.reclaim_terms(&mut app.session);
		let mut blocks: Vec<_> = app
			.ui
			.query_all(".tv-cmd:not(.gone)")
			.expect("selector")
			.into_iter()
			.map(|block| app.ui.rect(block).raw())
			.collect();
		blocks.sort_by(|a, b| a.y.total_cmp(&b.y));
		(app, pane, blocks)
	}

	/// A right-click at (`x`, `y`), or a finger's long press there.
	fn press_menu(app: &mut Tern, x: f32, y: f32, finger: bool) {
		let pointer = if finger {
			Pointer { kind: PointerType::Touch, id: 1, ..Pointer::MOUSE }
		} else {
			Pointer::MOUSE
		};
		let (button, mods) = (PointerButton::Secondary, Modifiers::default());
		app.stage.lend_terms(&mut app.session);
		app.ui
			.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		app.ui
			.handle_input(InputEvent::PointerUp { x, y, button, pointer, mods });
		app.stage.reclaim_terms(&mut app.session);
		app.drain_deferred();
	}

	/// What the open menu's Copy command and output copies; `None` without
	/// that row.
	fn copied_from_menu(app: &mut Tern) -> Option<String> {
		app.ui.update(2000.0);
		let rows = app.ui.query_all(".pop .mi").expect("selector");
		assert!(!rows.is_empty(), "the menu shows");
		let row = rows
			.into_iter()
			.find(|&row| app.ui.text_content(row).contains("Copy command and output"))?;
		app.ui.click(row);
		app.drain_deferred();
		Some(app.ui.copied().unwrap_or("nothing copied").to_owned())
	}

	/// The menu of a right-click or a long press copies the command under it
	/// with its output, not the last one in view, and has no such row off a
	/// command.
	#[test]
	fn a_shell_menu_copies_the_command_under_the_press_with_its_output() {
		for tablet in [false, true] {
			let copied = |nth: usize| {
				let (mut app, _, blocks) = shell(tablet, ran(&THREE));
				assert_eq!(blocks.len(), 4);
				let at = blocks[nth];
				// Right of the text, which a long press would select.
				press_menu(&mut app, at.x + 400.0, at.y + 4.0, tablet);
				copied_from_menu(&mut app)
			};
			assert_eq!(copied(0).as_deref(), Some("one\nfirst\n"), "tablet: {tablet}");
			assert_eq!(copied(1).as_deref(), Some("two\nsecond\n"), "tablet: {tablet}");
			assert_eq!(copied(3), None, "the prompt taking input, tablet: {tablet}");
		}
	}

	/// The menu copies the command it was opened on or nothing, whatever
	/// happens to the screen under it: its lines take other numbers, which
	/// another command had, and the same line may have run before with other
	/// output.
	#[test]
	fn an_open_shell_menu_keeps_to_the_command_it_was_opened_on() {
		// The last command, once `change` is done to the screen under the menu.
		let copied = |screen, change: &dyn Fn(&mut stencil_term::Screen)| {
			let (mut app, pane, blocks) = shell(false, screen);
			let at = blocks[blocks.len() - 2];
			press_menu(&mut app, at.x + 40.0, at.y + 4.0, false);
			let term = app.session.pane_mut(pane).and_then(|p| p.term.as_mut());
			change(term.expect("the shell").screen_mut());
			copied_from_menu(&mut app).expect("the row")
		};
		let long = format!("{0}\r\n{0}", "x".repeat(75));
		let narrow = |screen: &mut stencil_term::Screen| {
			assert_eq!(screen.history_len(), 0, "an empty scrollback");
			screen.resize(40, 40);
			assert_eq!(screen.history_len(), 0, "still empty");
		};
		let named = ran(&[("one", &long), ("two", "second"), ("three", "third")]);
		assert_eq!(copied(named, &narrow), "three\nthird\n", "narrower");
		let same = ran(&[("one", &long), ("make", "second"), ("make", "third")]);
		assert_eq!(copied(same, &narrow), "make\nthird\n", "the same line twice, narrower");

		let runs: Vec<_> = (1..=20)
			.map(|i| (format!("run{i}"), i.to_string()))
			.collect();
		let runs: Vec<_> = runs.iter().map(|(a, b)| (&**a, &**b)).collect();
		let all = ran(&runs);
		let history = all.save_history();
		let tail = stencil_term::Screen::restore(&all.save(), stencil_term::Config::default());
		let older = |screen: &mut stencil_term::Screen| {
			assert_eq!(screen.history_len(), 0, "the scrollback is still to come");
			screen.restore_history(&history).expect("a scrollback");
			assert!(screen.history_len() > 0, "it came");
		};
		assert_eq!(copied(tail.expect("a snapshot"), &older), "run20\n20\n", "older lines");

		let scrolled = |screen: &mut stencil_term::Screen| screen.feed("\r\n".repeat(300).as_bytes());
		assert_eq!(copied(ran(&THREE), &scrolled), "three\nthird\n", "in the scrollback");
		let both = |screen: &mut stencil_term::Screen| {
			scrolled(screen);
			screen.resize(40, 24);
		};
		// Rewrapping the scrollback draws its bars anew.
		assert_eq!(copied(ran(&THREE), &both), "nothing copied", "there, then narrower");
		let reset = |screen: &mut stencil_term::Screen| screen.feed(b"\x1bc");
		assert_eq!(copied(ran(&THREE), &reset), "nothing copied", "gone");
	}

	/// A plugin's override of the command runs from the menu's row too, before
	/// the built-in or in its place. The built-in still copies the command
	/// under the press when the override runs it itself.
	#[test]
	#[cfg(native)]
	fn a_shell_menus_copy_runs_the_commands_override() {
		let copied = |rest: &str| {
			let (mut app, _, blocks) = shell(false, ran(&THREE));
			let dir = tempfile::tempdir().expect("tmp");
			let entry = format!(
				r#"
				local tern = require("tern")
				tern.override("copy_command_and_output", function(cx)
					cx:toast("info", "override ran")
					{rest}
				end)
				"#
			);
			crate::plugins::load_entry(&mut app, dir.path(), "probe", &entry);
			press_menu(&mut app, blocks[0].x + 40.0, blocks[0].y + 4.0, false);
			let copied = copied_from_menu(&mut app).expect("the row");
			let toasts = app.ui.query_all(".toast").expect("selector");
			let ran = toasts
				.into_iter()
				.filter(|&toast| app.ui.text_content(toast).contains("override ran"))
				.count();
			assert_eq!(ran, 1, "{rest}");
			copied
		};
		assert_eq!(copied("return true"), "nothing copied", "in its place");
		assert_eq!(copied("return false"), "one\nfirst\n", "before it");
		let itself = r#"cx:command("copy_command_and_output") return true"#;
		assert_eq!(copied(itself), "one\nfirst\n", "not the last command in view");
	}

	/// On a tablet, the selection's edit menu floats over other commands'
	/// rows: the menu its ⋯ opens is about the selection, not a command.
	#[test]
	#[cfg(native)]
	fn a_tablet_selections_menu_copies_no_command_it_floats_over() {
		for nth in [0, 2] {
			let (mut app, _, blocks) = shell(true, ran(&THREE));
			// The output's row, the block's last, on its first word.
			let at = blocks[nth];
			press_menu(&mut app, at.x + 20.0, at.y + at.h - 6.0, true);
			app.ui.update(1500.0);
			let more = app.ui.query_all(".ts-more").expect("selector");
			app.ui.click(*more.first().expect("the edit menu shows"));
			app.drain_deferred();
			assert_eq!(copied_from_menu(&mut app), None);
		}
	}

	/// Ends `pane`'s shell, keeping its screen as the session does.
	#[cfg(native)]
	fn end(app: &mut Tern, pane: u64) {
		let p = app.session.pane_mut(pane).expect("the pane");
		p.ended = p.term.take();
		redraw(app);
	}

	#[cfg(native)]
	fn redraw(app: &mut Tern) {
		app.render();
		stencil_window::update(app, 1200.0);
		app.stage.reclaim_terms(&mut app.session);
	}

	/// What Copy command, Copy output and Copy command and output copy from
	/// the palette; `None` for one it doesn't offer.
	#[cfg(native)]
	fn copied_from_palette(app: &mut Tern) -> [Option<String>; 3] {
		use super::Command::{CopyCommand, CopyCommandAndOutput, CopyCommandOutput};

		[CopyCommand, CopyCommandOutput, CopyCommandAndOutput].map(|command| {
			app.ui.copy("nothing copied".to_owned());
			command.available(app).then(|| {
				command.run(app);
				app.ui.copied().expect("a clipboard").to_owned()
			})
		})
	}

	/// A shell that ended still shows its commands, and the palette copies them
	/// as it did while it ran, folded lines included.
	#[test]
	#[cfg(native)]
	fn the_palette_copies_an_ended_shells_commands() {
		let some = |texts: [&str; 3]| texts.map(|text| Some(text.to_owned()));
		let (mut app, pane, _) = shell(false, ran(&THREE));
		end(&mut app, pane);
		assert_eq!(copied_from_palette(&mut app), some(["three", "third\n", "three\nthird\n"]));

		let lines: Vec<_> = (1..=60).map(|i| i.to_string()).collect();
		let mut folded = ran(&[("one", &lines.join("\r\n"))]);
		let row = -(folded.history_len() as i64);
		let fold = folded.toggle_command_fold(row);
		assert_eq!(fold, Some(stencil_term::OutputFold::Folded));
		let (mut app, pane, _) = shell(false, folded);
		end(&mut app, pane);
		let all = lines.join("\n") + "\n";
		assert_eq!(copied_from_palette(&mut app), some(["one", &all, &format!("one\n{all}")]));
	}

	/// So does the menu of a right-click or a long press, the command under it.
	#[test]
	#[cfg(native)]
	fn an_ended_shells_menu_copies_the_command_under_the_press() {
		for tablet in [false, true] {
			let (mut app, pane, blocks) = shell(tablet, ran(&THREE));
			end(&mut app, pane);
			press_menu(&mut app, blocks[1].x + 40.0, blocks[1].y + 4.0, tablet);
			let copied = copied_from_menu(&mut app);
			assert_eq!(copied.as_deref(), Some("two\nsecond\n"), "tablet: {tablet}");
		}

		let (mut app, pane, blocks) = shell(false, ran(&THREE));
		press_menu(&mut app, blocks[1].x + 40.0, blocks[1].y + 4.0, false);
		end(&mut app, pane);
		let copied = copied_from_menu(&mut app);
		assert_eq!(copied.as_deref(), Some("two\nsecond\n"), "it ended under the menu");
	}

	/// An ended shell offers only what it has to copy: no output of a command
	/// that printed none, and nothing once its screen is gone, though its
	/// blocks may still be drawn.
	#[test]
	#[cfg(native)]
	fn an_ended_shell_offers_no_copy_of_what_it_lacks() {
		let mut exits = ran(&THREE[..1]);
		exits.feed(b"exit\r\n\x1b]133;C;cmdline=exit\x07");
		let (mut app, pane, _) = shell(false, exits);
		end(&mut app, pane);
		let line = Some("exit".to_owned());
		assert_eq!(copied_from_palette(&mut app), [line.clone(), None, line], "no output");

		let (mut app, pane, blocks) = shell(false, ran(&THREE));
		end(&mut app, pane);
		app.session.pane_mut(pane).expect("the pane").ended = None;
		redraw(&mut app);
		assert_eq!(copied_from_palette(&mut app), [None, None, None], "the palette");
		press_menu(&mut app, blocks[1].x + 40.0, blocks[1].y + 4.0, false);
		assert_eq!(copied_from_menu(&mut app), None, "the menu");
	}

	/// The phone client with its pane's field holding the keys, typing
	/// engaged: the app, the pane and the field.
	fn typing() -> (Tern, u64, NodeId) {
		let mut app = Tern::new(Session::new(Settings::default(), PathBuf::from("/tmp"), true));
		app.ui.set_viewport(390.0, 844.0, 1.0);
		phone::Script::Phone(None)
			.run(&mut app)
			.expect("the phone client");
		app.render();
		app.ui.update(1000.0);
		let id = app.session.focus_id().expect("a pane");
		let input = app.stage.grid(&app.ui, id).expect("its grid").input();
		softkeys::resume(&mut app, true);
		app.ui.focus(input);
		(app, id, input)
	}

	/// The menu a control at the window's foot opens (the composer's +)
	/// stands clear above it and leaves the keys in the field being typed
	/// in, whose keyboard would leave with them and take the control from
	/// under the menu. Typing on puts it away; a menu holding the keys
	/// stays for them.
	#[test]
	#[cfg(native)]
	fn a_menu_over_its_control_leaves_the_keys_in_the_field() {
		let (mut app, id, input) = typing();
		let body = app.ui.body();
		let plus = app.ui.create(Tag::Button);
		app.ui.append(body, plus);
		app.ui
			.set_style(plus, "position:fixed;left:8px;bottom:8px;width:44px;height:44px");
		app.ui.update(1100.0);
		let rows = Menu::default()
			.item(MenuItem::new("Photo Library"))
			.item(MenuItem::new("Take Photo"));

		let menu = super::toggle_above(&mut app, plus, rows, false).expect("it opens");
		// Past its entrance: bounding rects include the growth.
		app.ui.update(3000.0);
		assert_eq!(app.ui.focused(), Some(input), "the field keeps the keys");
		let (card, control) = (app.ui.rect(menu.root).raw(), app.ui.rect(plus).raw());
		assert!(card.y + card.h <= control.y, "above the control: {card:?} {control:?}");
		assert!((card.x - control.x).abs() < 0.5, "from its left edge: {card:?}");
		assert!(super::typed(&mut app));
		assert!(!super::is_open(&app), "typing on puts it away");

		super::field_menu(&mut app, id, 100.0, 300.0);
		assert_ne!(app.ui.focused(), Some(input), "this one has the keys");
		assert!(!super::typed(&mut app));
		assert!(super::is_open(&app), "and stays for them");
	}

	/// The text menu a finger held still in a block's focused field asks
	/// for: Paste (no native editing here to cut, copy or select), none of
	/// the pane menu's rows. A finger's tap on Paste, which would let go of
	/// the field as a tap off it does, gives the field the keys back and
	/// keeps typing engaged, so the phone's keyboard comes back up.
	#[test]
	#[cfg(native)]
	fn a_fields_menu_offers_paste_and_gives_the_keys_back() {
		let (mut app, id, input) = typing();

		super::field_menu(&mut app, id, 100.0, 300.0);
		app.ui.update(2000.0);
		let rows = app.ui.query_all(".pop .mi").expect("selector");
		let labels: Vec<String> = rows.iter().map(|&r| app.ui.text_content(r)).collect();
		assert!(matches!(&labels[..], [paste] if paste.contains("Paste")), "{labels:?}");
		assert_ne!(app.ui.focused(), Some(input), "the menu has the keys");

		let pointer = Pointer {
			kind: PointerType::Touch,
			id: 1,
			pressure: 0.5,
			primary: true,
			..Pointer::MOUSE
		};
		let (button, mods) = (PointerButton::Primary, Modifiers::default());
		let c = app.ui.rect(rows[0]).raw().center();
		app.ui.handle_input(InputEvent::PointerDown {
			x: c.x,
			y: c.y,
			button,
			clicks: 1,
			pointer,
			mods,
		});
		app.ui
			.handle_input(InputEvent::PointerUp { x: c.x, y: c.y, button, pointer, mods });
		app.drain_deferred();
		assert_eq!(app.input.paste, Some(Paste::Pane), "Paste pastes into the pane");
		assert!(!super::is_open(&app), "the menu closed");
		assert_eq!(app.ui.focused(), Some(input), "the field has the keys again");
		assert!(softkeys::engaged(&app), "typing stays engaged");
	}

	/// A paste arriving while a right-click's menu holds the keys (a
	/// dictation app's ⌘V after a stray right-click on the composer) is the
	/// field's: the menu goes and the field takes it. A control's menu stays.
	#[test]
	#[cfg(native)]
	fn input_meant_for_the_field_puts_a_right_clicks_menu_away() {
		let (mut app, id, input) = typing();
		super::field_menu(&mut app, id, 100.0, 300.0);
		assert_ne!(app.ui.focused(), Some(input), "the menu has the keys");
		assert!(super::pressed_input(&mut app));
		assert!(!super::is_open(&app), "the menu closed");
		assert_eq!(app.ui.focused(), Some(input), "the field has the keys again");

		super::open_at(&mut app, 100.0, 300.0, vec![MenuItem::new("Rename")]);
		assert!(!super::pressed_input(&mut app));
		assert!(super::is_open(&app), "a menu no right-click opened stays");
	}

	/// Pick two more tabs out of order and right-click an inactive one.
	/// Pressing outside the pick instead targets just the pressed tab.
	#[test]
	#[cfg(native)]
	fn plugin_tab_items_follow_real_picks_without_activating_the_target() {
		use super::super::{tabbar, vtabs};
		use crate::{plugins, settings::TabOrientation};

		let dir = tempfile::tempdir().expect("tmp");
		for tabs in [TabOrientation::Horizontal, TabOrientation::Vertical] {
			let settings = Settings { tabs, ..Settings::default() };
			let mut app = Tern::new(Session::new(settings, dir.path().into(), true));
			app.ui.set_viewport(1280.0, 800.0, 1.0);
			for _ in 0..3 {
				app.session.new_tab();
			}
			let active = app.session.focus_id();
			plugins::load_entry(
				&mut app,
				dir.path(),
				"probe",
				r#"
				local tern = require("tern")
				heard = {}
				local function hear(info, cx)
					local positions = {}
					for _, tab in info.selection do
						table.insert(positions, tostring(tab.position))
					end
					assert(cx.session:focused() ~= info.tab.pane)
					table.insert(heard, info.tab.position .. ":" .. table.concat(positions, ","))
				end
				tern.chrome.tab_item({ id = "one", title = "Single", run = hear,
					available = function(info) return #info.selection == 1 end })
				tern.chrome.tab_item({ id = "many", title = "Multiple", run = hear,
					available = function(info) return #info.selection > 1 end })
			"#,
			);
			app.render();
			let mut now = 0.0;
			let mut press = |app: &mut Tern, index: usize, button, mods| {
				now += 1000.0;
				app.ui.update(now);
				let id = app.session.tabs[index].id;
				let node = if vtabs::vertical(app) {
					vtabs::row(app, id).expect("sidebar row")
				} else {
					tabbar::tab_nodes(app)
						.into_iter()
						.find(|&(t, _)| t == id)
						.expect("tab")
						.1
				};
				let c = app.ui.rect(node).raw().center();
				let pointer = Pointer::MOUSE;
				app.ui.handle_input(InputEvent::PointerDown {
					x: c.x,
					y: c.y,
					button,
					clicks: 1,
					pointer,
					mods,
				});
				app.drain_deferred();
				app.ui
					.handle_input(InputEvent::PointerUp { x: c.x, y: c.y, button, pointer, mods });
				app.drain_deferred();
				app.render();
			};
			let toggle = Modifiers {
				primary: cfg!(target_os = "macos"),
				secondary: !cfg!(target_os = "macos"),
				..Modifiers::default()
			};
			let choose = |app: &mut Tern, expected: &str| {
				// The previous menu can still be fading out.
				let rows = app.ui.children(app.menus.root().expect("open menu"));
				let last = *rows.last().expect("plugin item");
				assert_eq!(app.ui.text_content(last), expected);
				let offered = rows
					.iter()
					.filter(|&&n| matches!(app.ui.text_content(n).as_str(), "Single" | "Multiple"))
					.count();
				assert_eq!(offered, 1);
				assert!(app.ui.click(last));
				app.drain_deferred();
				assert_eq!(active, app.session.focus_id());
			};
			press(&mut app, 2, PointerButton::Primary, toggle);
			press(&mut app, 0, PointerButton::Primary, toggle);
			press(&mut app, 2, PointerButton::Secondary, Modifiers::default());
			choose(&mut app, "Multiple");
			assert_eq!(plugins::plugin_strings(&app, "heard"), ["3:1,3,4"]);
			press(&mut app, 1, PointerButton::Secondary, Modifiers::default());
			choose(&mut app, "Single");
			assert_eq!(plugins::plugin_strings(&app, "heard"), ["3:1,3,4", "2:2"]);
		}
	}

	/// A plugin's session item ends the session's own menu, and the Session
	/// submenu that stands in for it in a horizontal strip's tab menus.
	#[test]
	#[cfg(native)]
	fn plugin_session_items_end_the_session_menu_and_submenu() {
		let dir = tempfile::tempdir().expect("tmp");
		let mut app = Tern::new(Session::new(Settings::default(), dir.path().into(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let head = app.ui.create(Tag::Button);
		app.ui.append(app.ui.body(), head);
		let first = app.session.space;
		app.session.rename_space(first, "first".into());
		crate::plugins::load_entry(
			&mut app,
			dir.path(),
			"probe",
			r#"
			local tern = require("tern")
			heard = {}
			tern.chrome.session_item({
				id = "say",
				title = function(info) return "Say " .. info.session.name end,
				run = function(info) table.insert(heard, info.session.name) end,
			})
			"#,
		);
		app.render();

		super::tab_menu(&mut app, None, None, 100.0, 40.0);
		app.drain_deferred();
		let rows = app.ui.query_all(".pop .mi").expect("menu rows");
		let said = rows
			.into_iter()
			.filter(|&n| app.ui.text_content(n) == "Say first")
			.collect::<Vec<_>>();
		assert_eq!(said.len(), 1, "only in the Session submenu");
		assert!(app.ui.click(said[0]));
		app.drain_deferred();

		let second = app.session.new_space(Some(String::from("second")));
		app.render();
		super::session_menu(&mut app, first, head, 100.0, 100.0);
		app.drain_deferred();
		let rows = app.ui.children(app.menus.root().expect("open menu"));
		let last = *rows.last().expect("plugin item");
		assert_eq!(app.ui.text_content(last), "Say first");
		assert!(app.ui.click(last));
		app.drain_deferred();
		assert_eq!(crate::plugins::plugin_strings(&app, "heard"), ["first", "first"]);
		assert_eq!(app.session.space, second, "choosing it does not switch sessions");
	}

	#[test]
	#[cfg(native)]
	fn phone_session_rename_row_padding_accepts_a_touch_and_saves() {
		use stencil_math::Vec2;
		use stencil_ui::{HostRequest, Key};

		let dir = tempfile::tempdir().expect("session directory");
		let mut app = Tern::new(Session::new(Settings::default(), dir.path().to_path_buf(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		let space = app.session.space;
		app.session.rename_space(space, "Before".into());
		app.ui.set_viewport(390.0, 844.0, 3.0);
		phone::Script::Phone(None)
			.run(&mut app)
			.expect("the phone client");
		phone::open(&mut app);

		let mut now = 0.0;
		let mut settle = |app: &mut Tern| {
			for elapsed in [0.0, 1000.0] {
				now += elapsed;
				stencil_window::update(app, now);
				app.drain_deferred();
			}
		};
		settle(&mut app);

		let tap = |app: &mut Tern, at: Vec2| {
			let pointer = Pointer {
				kind: PointerType::Touch,
				id: 1,
				pressure: 0.5,
				primary: true,
				..Pointer::MOUSE
			};
			let (button, mods) = (PointerButton::Primary, Modifiers::default());
			app.ui.handle_input(InputEvent::PointerDown {
				x: at.x,
				y: at.y,
				button,
				clicks: 1,
				pointer,
				mods,
			});
			app.drain_deferred();
			app.ui
				.handle_input(InputEvent::PointerUp { x: at.x, y: at.y, button, pointer, mods });
			app.drain_deferred();
		};

		let actions = app
			.ui
			.query_all(".dw-space.on .dw-smore")
			.expect("session actions selector")
			.into_iter()
			.next()
			.expect("active session's actions");
		let at = app.ui.rect_now(actions).raw().center();
		tap(&mut app, at);
		settle(&mut app);
		let label = stencil_i18n::tr!("phone.switch.rename");
		let rename = app
			.ui
			.query_all(".pw-space .ps-row")
			.expect("session action rows")
			.into_iter()
			.find(|&node| app.ui.text_content(node).trim() == &*label)
			.expect("Rename action");
		let at = app.ui.rect_now(rename).raw().center();
		tap(&mut app, at);
		settle(&mut app);

		let field = app
			.ui
			.query_all(".tn-rename-in")
			.expect("rename field selector")
			.into_iter()
			.next()
			.expect("session rename field");
		let row = app.ui.closest(field, ".tn-rename-row").expect("rename row");
		let outer = app.ui.rect_now(row).raw();
		let inner = app.ui.rect_now(field).raw();
		assert!(outer.y < inner.y, "the input has padding above it within the row");
		let padding = Vec2::new(inner.center().x, f32::midpoint(outer.y, inner.y));
		let mut requests = Vec::new();
		app.ui.drain_host_requests(&mut requests);
		requests.clear();
		tap(&mut app, padding);
		settle(&mut app);

		assert!(super::editing(&app), "tapping the row padding must not dismiss the editor");
		assert_eq!(app.ui.focused(), Some(field), "the tapped field takes text input");
		app.ui.drain_host_requests(&mut requests);
		assert!(
			requests
				.iter()
				.any(|request| matches!(request, HostRequest::Tapped(PointerType::Touch))),
			"the touch reaches the keyboard host"
		);

		app.ui.select_input_range(field, 0, "Before".len());
		app.ui.handle_input(InputEvent::Text("After".into()));
		app.ui.handle_input(InputEvent::KeyDown {
			key:      Key::Enter,
			mods:     Modifiers::default(),
			repeat:   false,
			physical: Default::default(),
		});
		app.drain_deferred();
		assert_eq!(app.session.space_of(space).expect("renamed session").name, "After");
		assert!(!super::editing(&app), "the editor closes after saving");
	}

	#[test]
	#[cfg(native)]
	fn session_menu_new_tab_runs_the_new_tab_override() {
		let mut app = Tern::new(Session::new(Settings::default(), PathBuf::from("/tmp"), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let head = app.ui.create(Tag::Button);
		app.ui.append(app.ui.body(), head);
		let first = app.session.space;
		let second = app.session.new_space(Some(String::from("second")));
		assert_eq!(app.session.space, second);
		app.render();

		let click_new_tab = |app: &mut Tern, space: u64| {
			super::session_menu(app, space, head, 100.0, 100.0);
			app.drain_deferred();
			let label = super::Command::NewTab.label_in(app);
			let row = app
				.ui
				.query_all(".mi")
				.expect("menu rows")
				.into_iter()
				.find(|&n| app.ui.text_content(n).starts_with(label.as_ref()))
				.expect("the session menu's New Tab row");
			assert!(app.ui.click(row));
			app.drain_deferred();
			app.render();
		};
		let toasts = |app: &Tern| {
			app.ui
				.children(app.ui.body())
				.iter()
				.copied()
				.filter(|&n| app.ui.has_class(n, "toast"))
				.map(|n| app.ui.text_content(n))
				.collect::<Vec<_>>()
		};

		// With no override, the row opens a tab in its own session.
		click_new_tab(&mut app, first);
		assert_eq!(app.session.space, first);
		assert_eq!(app.session.space_tabs(first).len(), 2);
		assert_eq!(app.session.space_tabs(second).len(), 1);
		assert!(toasts(&app).is_empty());

		let dir = tempfile::tempdir().expect("tmp");
		crate::plugins::load_entry(
			&mut app,
			dir.path(),
			"probe",
			r#"
			local tern = require("tern")
			local calls = 0
			tern.override("new_tab", function(cx)
				calls = calls + 1
				cx:toast("info", "override " .. calls)
				return calls == 1
			end)
			"#,
		);

		// Returning true runs the override instead of the built-in.
		click_new_tab(&mut app, first);
		assert!(toasts(&app).iter().any(|t| t.contains("override 1")));
		assert_eq!(app.session.space_tabs(first).len(), 2);

		// Returning false falls through to the built-in.
		click_new_tab(&mut app, first);
		assert!(toasts(&app).iter().any(|t| t.contains("override 2")));
		assert_eq!(app.session.space_tabs(first).len(), 3);
	}

	/// Picking a session color from the session menu or the Rename session
	/// popover persists on the session, toggles off on a second click, and
	/// drives `html[data-sc]` only while that session is active.
	#[test]
	fn session_color_pickers_update_topbar_attribute_and_toggle_off() {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let first = app.session.space;
		let second = app.session.new_space(Some(String::from("prod")));
		app.render();

		let html_color = |app: &Tern| {
			app.ui
				.attr(app.ui.root(), "data-sc")
				.and_then(|v| v.text())
				.map(std::borrow::Cow::into_owned)
		};
		assert_eq!(html_color(&app), None);

		// Session menu swatch sets the color on `second` and `html[data-sc]`.
		let anchor = super::super::sessions::anchor(&app);
		super::session_menu(&mut app, second, anchor, 100.0, 40.0);
		app.drain_deferred();
		let teal = app
			.ui
			.query_all(".tn-tc-sw[data-tc='teal']")
			.expect("session color swatches")[0];
		assert!(app.ui.click(teal));
		app.drain_deferred();
		assert_eq!(
			app.session.space_of(second).and_then(|s| s.color),
			Some(crate::session::TabColor::Teal)
		);
		assert_eq!(html_color(&app).as_deref(), Some("teal"));

		// Switching to an uncolored session clears `html[data-sc]`; switching
		// back restores it.
		app.session.switch_space(first);
		app.render();
		assert_eq!(html_color(&app), None);
		app.session.switch_space(second);
		app.render();
		assert_eq!(html_color(&app).as_deref(), Some("teal"));

		// Rename session popover exposes the live swatch row and toggles color
		// off via pointer click, then via keyboard without disturbing the draft.
		super::rename_session(&mut app, second, anchor);
		app.drain_deferred();
		let rename_teal = app
			.ui
			.query_all(".tn-rename .tn-tc-sw[data-tc='teal']")
			.expect("rename color swatches")[0];
		assert!(app.ui.has_class(rename_teal, "on"));
		assert!(app.ui.click(rename_teal));
		app.drain_deferred();
		assert_eq!(app.session.space_of(second).and_then(|s| s.color), None);
		assert_eq!(html_color(&app), None);
		assert!(!app.ui.has_class(rename_teal, "on"));

		// Edit the draft name, Tab into the swatches, step with →, pick Orange
		// with Space, Tab back to the input and commit with Enter: both the
		// color and edited name land cleanly.
		let input = app
			.ui
			.query_all(".tn-rename .tn-rename-in")
			.expect("rename input")[0];
		app.ui.set_input_value(input, "production");
		let press = |app: &mut Tern, key: stencil_ui::Key| {
			app.ui.handle_input(InputEvent::KeyDown {
				key,
				physical: stencil_ui::Physical::default(),
				mods: Modifiers::default(),
				repeat: false,
			});
			app.drain_deferred();
		};
		press(&mut app, stencil_ui::Key::Tab);
		let first_sw = app
			.ui
			.query_all(".tn-rename .tn-tc-sw[data-tc='red']")
			.expect("red swatch")[0];
		assert_eq!(app.ui.focused(), Some(first_sw));
		assert!(app.menus.editor.is_some(), "Tab into swatches must keep popover open");
		press(&mut app, stencil_ui::Key::Right);
		let orange_sw = app
			.ui
			.query_all(".tn-rename .tn-tc-sw[data-tc='orange']")
			.expect("orange swatch")[0];
		assert_eq!(app.ui.focused(), Some(orange_sw));
		press(&mut app, stencil_ui::Key::Space);
		assert_eq!(
			app.session.space_of(second).and_then(|s| s.color),
			Some(crate::session::TabColor::Orange)
		);
		assert_eq!(html_color(&app).as_deref(), Some("orange"));
		assert_eq!(app.ui.input_value(input), "production");
		press(&mut app, stencil_ui::Key::Tab);
		assert_eq!(app.ui.focused(), Some(input));
		press(&mut app, stencil_ui::Key::Enter);
		assert_eq!(app.session.space_of(second).map(|s| s.name.as_str()), Some("production"));
		assert_eq!(
			app.session.space_of(second).and_then(|s| s.color),
			Some(crate::session::TabColor::Orange)
		);
	}

	/// In a single-session horizontal strip (where the session button is
	/// hidden and empty bar chrome is a window drag region), the tab context
	/// menu still exposes the Session submenu with rename + color swatches.
	#[test]
	fn single_session_tab_menu_exposes_session_color_submenu() {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let space = app.session.space;
		app.render();

		super::tab_menu(&mut app, None, None, 100.0, 40.0);
		app.drain_deferred();
		let blue = app
			.ui
			.query_all(".pop .tn-tc-sw[data-tc='blue']")
			.expect("tab + session color swatches");
		// One blue swatch for the tab's Color row and one in the Session submenu.
		assert_eq!(blue.len(), 2);
		assert!(app.ui.click(blue[1]));
		app.drain_deferred();
		assert_eq!(
			app.session.space_of(space).and_then(|s| s.color),
			Some(crate::session::TabColor::Blue)
		);
		assert_eq!(
			app.ui
				.attr(app.ui.root(), "data-sc")
				.and_then(|v| v.text())
				.as_deref(),
			Some("blue")
		);
	}
}
