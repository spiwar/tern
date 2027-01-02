//! Quick pickers on the palette's glass, one open at a time:
//!
//! - **Change interface style**: the layout, the material (Liquid Glass, clear
//!   or solid) and the density (islands or compact). Arrowing previews the
//!   highlighted option across the whole window, ↵ (or a click) keeps it, Esc
//!   or a press outside restores what was there.
//! - **Change language**: follow the system or choose an available interface
//!   language by its native name, English name or tag. ↵ applies it.
//! - **Go to directory** (⇧⌘G) and **Insert path** (⌥⌘P): one file browser
//!   ([`crate::browse`]) with two entry points. It starts in the focused pane's
//!   directory. With no query it lists the directory's children; typing
//!   fuzzy-matches across the tree under it (walked in the background, bounded,
//!   `.gitignore`-aware) with the hits marked by tint. `/` or ⇥ descends into
//!   the highlighted directory, `..` or ⌫ on an empty query goes up, `~` goes
//!   home. `/` on an empty query goes to the root, and on Windows `C:/` (or
//!   `C:\`) to that drive; a pasted absolute path goes to its directory, the
//!   name after its last `/` left as the query. Go to directory lists
//!   directories and ↵ opens a tab whose shell starts there (⌘↵ a split).
//!   Insert path lists files too, opens under the terminal cursor without
//!   dimming the window, and ↵ types the shell-quoted path at the cursor
//!   (bracketed paste when the program asked for it), relative to the pane's
//!   directory when it is inside it. In a pane on a remote host both browse
//!   that host's files through its daemon ([`browse::Source`]) and name the
//!   host in the field and the path line.
//! - **Move agent to directory** (a click on the directory in an agent's
//!   composer bar): the same file browser over directories, from the pane's
//!   directory; ↵ moves the pane's agent session there (omp's `/move`,
//!   [`tern_surface::View::move_session`]).
//! - **Move pane to tab…**: the session's other tabs, a new tab, then the other
//!   sessions' tabs on the focused pane's host (`Session › tab`); ↵ moves the
//!   focused pane there (the keyboard twin of dropping a pane on a tab).
//! - **Move pane to session…**: the other sessions on the focused pane's host;
//!   ↵ moves the pane into a new tab there (the keyboard twin of dropping a
//!   pane on a session).
//! - **Move pane to window…** and **Move tab to window…**: the process's other
//!   windows, then a new window; ↵ moves the focused pane (or the active tab,
//!   whole) there, its programs running on ([`super::windows::move_to`]).
//! - **Switch host window…**: the windows of the current remote host, as its
//!   daemon lists them live (the ones open, then those whose sessions run with
//!   no window open), each with its panes; ↵ shows that window here in place of
//!   the one shown
//!   ([`Session::show_host_window`](crate::session::Session::show_host_window)).
//!   Connecting with Add remote host offers it unasked ([`offer_host_windows`])
//!   when the host kept nothing for this window, so a new session opened there,
//!   while other windows of the host run sessions: ↵ attaches to one of those
//!   instead, Esc keeps the new session.
//! - **Picture in picture over…**: every split block of every tab on the
//!   focused block's host; ↵ floats the focused block over it (bottom right).
//! - **Send selection to agent**: the session's agent blocks, the one focused
//!   most recently first; ↵ pastes the file block's selection into that agent's
//!   prompt ([`super::file::send`]).
//! - **Plugin questions** ([`ask`], a plugin's `cx:pick` and `cx:prompt`): the
//!   plugin's items to choose from, or a line to type, over the focused pane
//!   without dimming the window, or in the command palette's place
//!   ([`Placement::Window`]). The answer goes back to the plugin; closing the
//!   picker any other way answers `None`.
//! - **Host path asks** ([`pick_path`], [`super::pathask`] off this machine):
//!   the file browser over the asked host's files ([`Browse::Pick`]), the host
//!   named on the path line. Open lists directories and the files with the
//!   asked extensions and ↵ on a file answers it; Save starts with the proposed
//!   name in the field, lists the folder beside it, appends the first extension
//!   to a name without one and asks (a second ↵) before replacing an existing
//!   file. Closing the picker any other way answers `None`.
//!
//! Paths show the parent dim, the name strong. The kit listbox owns
//! navigation and activation; a popover layer owns outside dismissal and
//! Escape.

use std::{
	borrow::Cow,
	cell::RefCell,
	mem,
	path::{Path, PathBuf},
	rc::Rc,
};

use stencil_i18n::{LanguagePref, Locale, available_locales, system_locales, tr};
use stencil_kit::{
	AttachedPopover, Empty, EmptyKind, EmptySize, Kbd, Listbox, ListboxAction, ListboxHandle,
	ListboxReveal, ListboxRow, Popover, PopoverDismiss, SelectOption, Theme,
};
use stencil_textbuf::fuzzy::fuzzy;
use stencil_ui::{
	Document, Event, InlineStyle, Key, NodeId, Tag,
	color::Rgba,
	css::{Length, Property as P, Transform},
	ui,
};
use stencil_window::grammar::Grammar;
use tern_icons::Icon;

use super::{
	Tern, deck,
	file::send::Parcel,
	pathask::{PathAsk, PathKind, PathReply},
	reactive::{self, Change, Phase, Reaction},
	services::Capability,
	windows::{self, Moving, Target},
};
use crate::{
	browse::{self, Entry, Listing, Source},
	layout::Axis,
	pathlink,
	session::{display_path, file::FileRef, hosts::HostId},
	settings::{DEFAULT_OPACITY, Density, Layout, Material},
	themes::Variant,
};

/// Most rows listed for a query.
const LIMIT: usize = 200;

/// The window's look: what Change interface style picks from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
	/// The chrome.
	pub layout:   Layout,
	/// Glass, clear or solid surfaces.
	pub material: Material,
	/// Pane cards or flush panes.
	pub density:  Density,
}

impl Style {
	/// The style the settings hold.
	const fn of(app: &Tern) -> Self {
		let s = &app.session.settings;
		Self { layout: s.layout, material: s.material, density: s.density }
	}

	/// This style with `option` applied.
	const fn with(self, option: StyleOption) -> Self {
		match option {
			StyleOption::Layout(layout) => Self { layout, ..self },
			StyleOption::Material(material) => Self { material, ..self },
			StyleOption::Density(density) => Self { density, ..self },
		}
	}

	/// Whether `option` is this style's.
	fn has(self, option: StyleOption) -> bool {
		self.with(option) == self
	}
}

/// One choice of Change interface style, by its word (`style islands`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub enum StyleOption {
	/// A layout.
	#[op("{layout}")]
	Layout(Layout),
	/// A material.
	#[op("{material}")]
	Material(Material),
	/// A density.
	#[op("{density}")]
	Density(Density),
}

/// Which way into the file browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Browse {
	/// Go to directory: directories; ↵ opens a tab there.
	Goto,
	/// Insert path: files and directories; ↵ types the path.
	Insert,
	/// Move agent to directory: directories; ↵ moves the pane's agent
	/// session there.
	MoveSession,
	/// A host path ask ([`pick_path`]): directories and the asked files; ↵
	/// answers the ask.
	Pick,
}

/// The open host path ask ([`pick_path`]).
struct PathPick {
	/// What it picks.
	kind:    PathKind,
	/// The host browsed.
	host:    HostId,
	/// Takes the answer.
	reply:   PathReply,
	/// The existing file a Save was asked to replace once: the next ↵ on
	/// it replaces it.
	replace: Option<PathBuf>,
}

/// A plugin's question ([`ask`]).
pub struct Ask {
	/// The empty field's hint, also the card's accessible name.
	pub placeholder: String,
	/// The field's leading icon.
	pub icon:        Icon,
	/// What ↵ does, in the key legend (`create branch`).
	pub action:      String,
	/// What it asks for.
	pub question:    Question,
	/// Where it is drawn.
	pub placement:   Placement,
}

/// Where a plugin's question is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
	/// Over the focused pane, the window undimmed.
	Pane,
	/// Like the command palette: centered over the dimmed window.
	Window,
}

/// What a plugin asks for.
pub enum Question {
	/// One of these items, filtered by what is typed.
	Items(Vec<Item>),
	/// A line of text, starting as this (selected).
	Text(String),
}

/// One choice of a plugin's picker.
#[derive(Clone, Debug)]
pub struct Item {
	/// What the row says; the query filters on it.
	pub label:   String,
	/// Dim text after the label.
	pub detail:  String,
	/// The heading over a run of items in the same group (empty: none).
	pub group:   String,
	/// The row's icon.
	pub icon:    Icon,
	/// Checked as the current choice.
	pub current: bool,
}

/// What the user answered a plugin's question with.
pub enum Answer {
	/// The item at this index of [`Question::Items`].
	Item(usize),
	/// The text typed for [`Question::Text`].
	Text(String),
}

/// Takes the answer to a plugin's question once its picker closes: `None`
/// when it was dismissed (Esc, a press outside, another picker or the
/// palette taking its place).
pub type Reply = Box<dyn FnOnce(Option<Answer>)>;

/// What the open picker picks.
#[derive(Clone, Debug)]
enum Mode {
	/// Change interface style; the style to restore on Esc.
	Style(Style),
	/// Change language; the options shown by Settings › General too.
	Language(Rc<[SelectOption<LanguagePref>]>),
	/// The file browser.
	Browse {
		/// Which way in.
		kind:   Browse,
		/// The directory browsed.
		dir:    PathBuf,
		/// The focused pane's directory (Insert path makes paths relative
		/// to it).
		origin: PathBuf,
		/// The pane a path is typed into.
		pane:   u64,
	},
	/// Move pane `0` to a tab.
	MoveTo(u64),
	/// Move pane `0` to a session.
	MoveToSession(u64),
	/// Move a pane or a tab to another window.
	MoveToWindow(Moving),
	/// Show one of host `0`'s windows.
	#[cfg(native)]
	HostWindows(HostId),
	/// Float pane `0` over a block.
	PipOver(u64),
	/// Send a selection to an agent block.
	SendTo(Rc<Parcel>),
	/// Insert a snippet into file block `0`.
	Snippets(u64, Rc<[stencil_code::SnippetDef]>),
	/// A plugin's items ([`Question::Items`]).
	Items(Rc<[Item]>),
	/// A plugin's line of text ([`Question::Text`]): the field, no list.
	Text,
}

/// What a row does.
#[derive(Clone, Debug, PartialEq)]
enum Pick {
	/// Apply a style option.
	Style(StyleOption),
	/// Commit a language preference.
	Language(LanguagePref),
	/// The browsed directory itself.
	Here,
	/// Its parent.
	Up,
	/// A file or directory under it.
	Entry(Entry),
	/// Save under the typed name in the browsed directory.
	Save,
	/// Tab `0` (an index into the session's tabs).
	Tab(usize),
	/// A new tab.
	NewTab,
	/// A new tab in space `0`.
	Space(u64),
	/// Block `0` (a split pane of some tab).
	Block(u64),
	/// A plugin's item `0` (an index into [`Mode::Items`]).
	Item(usize),
	/// A snippet `0` (an index into [`Mode::Snippets`]).
	Snippet(usize),
	/// The process's open window of slot `0`.
	OpenWindow(u64),
	/// A new window.
	NewWindow,
	/// The host's window of key `0`.
	#[cfg(native)]
	HostWindow(String),
}

/// A remote host's windows as Switch host window… follows them.
#[cfg(native)]
struct HostWindows {
	/// Its daemon's summaries.
	feed:    crate::daemon::client::AttentionFeed,
	/// The newest one (`None` until the first arrives).
	summary: Option<crate::daemon::wire::Summary>,
}

/// Add remote host's offer of a host's running windows
/// ([`offer_host_windows`]), waiting on the host's first summary.
#[cfg(native)]
struct Offer {
	/// The host just connected.
	host: HostId,
	/// Its daemon's summaries.
	feed: crate::daemon::client::AttentionFeed,
}

/// One listed row.
struct Row {
	/// What choosing it does.
	pick:  Pick,
	/// Group heading it lists under (empty: none).
	group: Cow<'static, str>,
	/// Leading icon.
	icon:  stencil_icons::AnyIcon,
	/// Dim leading part of the label (a path's parent).
	dim:   String,
	/// The label's strong part.
	label: String,
	/// Matched char indices into `dim` + `label`.
	hits:  Vec<usize>,
	/// Trailing detail.
	sub:   String,
	/// Shows a check (the current style option).
	check: bool,
	/// A deck instead of the icon (tabs).
	deck:  Option<deck::Deck>,
}

/// The mounted picker and its state.
#[derive(Default)]
pub struct Picker {
	/// `#pick`, the backdrop; `[hidden]` while closed.
	root:     NodeId,
	/// The glass card.
	card:     NodeId,
	/// What it picks (`None`: closed).
	mode:     Option<Mode>,
	/// Listbox owns the rendered options and their interactions.
	listbox:  Option<ListboxHandle>,
	/// Content consumed by the listbox's row and empty slots.
	content:  Rc<RefCell<ListContent>>,
	/// Registered picker layer.
	layer:    Option<AttachedPopover>,
	/// The browsed directory's children.
	children: Vec<Entry>,
	/// Where the browsed files are.
	source:   Source,
	/// The children arriving (a remote host answers later).
	listing:  Option<Listing>,
	/// The host named on the path line (remote panes), with its separator.
	host:     String,
	/// The background walk under it.
	walk:     Option<Listing>,
	/// What the walk found so far.
	walked:   Vec<Entry>,
	/// The walk still runs.
	walking:  bool,
	/// The browser went where a typed `..` or `~` leads: the `/` that
	/// usually follows only ends it ([`slash`]).
	owed:     bool,
	/// Where focus was before it opened ([`super::stage::return_focus`]).
	restore:  Option<NodeId>,
	/// The window has glass (`html.glass`, set at boot outside headless
	/// runs), which the solid material or an opaque surface takes off.
	glass:    bool,
	/// The window's swapchain cannot composite with the desktop (Vulkan or
	/// OpenGL on Windows, or Direct3D 11 without DirectComposition), so
	/// `html.glass` must stay off even when settings ask for Glass/Clear.
	opaque:   bool,
	/// Last corrections installed on the document root.
	colors:   crate::settings::ColorAdjustments,
	/// Takes the answer to a plugin's question ([`ask`]).
	reply:    Option<Reply>,
	/// The open host path ask.
	asked:    Option<PathPick>,
	/// The host windows Switch host window… lists.
	#[cfg(native)]
	windows:  Option<HostWindows>,
	/// The host windows Add remote host offers once the host says them.
	#[cfg(native)]
	offer:    Option<Offer>,
}

impl Picker {
	fn list(&self) -> ListboxHandle {
		self.listbox.expect("mounted picker list")
	}

	fn input(&self) -> NodeId {
		self.list().input.expect("picker query")
	}
}

const PICKER: stencil_ui::Sheet = stencil_ui::sheet!("../../styles/picker.css");

impl Reaction for Picker {
	type Props = ();

	const PHASE: Phase = Phase::Layout;
	const SHEET: Option<(&'static str, &'static stencil_ui::Sheet)> = Some(("tn-picker", &PICKER));

	fn react(app: &mut Tern, _: NodeId, _: &(), _: Change) {
		sync_style(app);
	}
}

pub(in crate::view) fn install(app: &mut Tern) {
	let root = app.picker.root;
	reactive::install::<Picker>(&mut app.ui, root, ());
	app.subscribe(root, &[Capability::Picker, Capability::Browse], poll);
}

#[derive(Clone, Copy)]
struct QueryChanged;

fn query_row(ui: &mut Document, top: NodeId, icon: Icon, placeholder: &str) -> NodeId {
	let mut input = None;
	ui!(patch ui, top =>
		<div class="ck-top">
			<span class="tn-pk-ic"><i:{icon}/></span>
			<input ref={&mut input} autocomplete="off" spellcheck="false"
				aria-label={tr!("stage.picker.filter")} placeholder={placeholder}
				on:input={QueryChanged} on:keydown={|doc, ev| keydown(doc, ev)}/>
			<Kbd key="esc"/>
		</div>
	);
	input.expect("picker query")
}

/// Per-render content for the listbox slots.
#[derive(Default)]
struct ListContent {
	rows:    Vec<Row>,
	walking: bool,
	text:    bool,
}

/// Mounts the hidden picker into `<body>`.
pub fn mount(app: &mut Tern) {
	let ui = &mut app.ui;
	let body = ui.body();
	let (mut card, mut top) = (None, None);
	let root = ui!(retain ui, body =>
		<div id="pick" class="tn-pick" hidden>
			<div ref={&mut card} class="cmdk tn-cmdk tn-pk" role="dialog" aria-label={tr!("stage.picker.picker")}>
				<div ref={&mut top} class="ck-top"/>
			</div>
		</div>
	);
	let card = card.expect("picker card");
	let input = query_row(ui, top.expect("picker query row"), Icon::Search, "");
	ui.on_action::<QueryChanged>(root, |doc, _| {
		super::defer(doc, query_changed);
		true
	});
	fill_path(ui, card, "", None);
	let content = Rc::new(RefCell::new(ListContent::default()));
	let row_content = Rc::clone(&content);
	let empty_content = Rc::clone(&content);
	let listbox = Listbox::new(Vec::new())
		.virtual_rows(true)
		.class("ck-list")
		.row_class("tn-pk-item")
		.input(input)
		.keep_focus(true)
		.row_slot(move |doc, node, index| {
			let content = row_content.borrow();
			if let Some(row) = content.rows.get(index) {
				fill_row(doc, node, row);
			}
		})
		.empty(move |doc, parent| {
			let content = empty_content.borrow();
			if !content.text {
				let (text, kind) = if content.walking {
					(tr!("stage.picker.looking"), EmptyKind::Loading)
				} else {
					(tr!("stage.picker.no_matches"), EmptyKind::Empty)
				};
				let empty = Empty::default()
					.title(text)
					.kind(kind)
					.size(EmptySize::Inline)
					.skin(stencil_kit::EmptySkin { root: "tn-pk-empty", ..Default::default() })
					.mount(doc, parent);
				doc.add_class(empty.root, "ck-empty");
				doc.attach_component_sheets(empty.root, "empty", &[PICKER]);
			}
		})
		.mount(ui, card);
	ui.on_action::<ListboxAction>(listbox.root, |doc, action| {
		let action = *action;
		crate::view::defer(doc, move |app| match action {
			ListboxAction::Select(index) => select(app, index),
			ListboxAction::Activate(index, activation) => {
				choose(app, index, activation.mods.primary);
			},
		});
		true
	});
	ui.add_class(listbox.root, "tn-pl-list");
	ui.attach_component_sheets(listbox.root, "listbox", &[PICKER]);
	ui.set_attr(listbox.root, "aria-label", tr!("stage.picker.choices"));
	app.picker = Picker { root, card, listbox: Some(listbox), content, ..Picker::default() };
}

/// Sync the root filter alone while a color slider is moving.
pub(super) fn sync_colors(app: &mut Tern) {
	let colors = app.session.settings.color_adjustments;
	if app.picker.colors != colors {
		app.picker.colors = colors;
		super::colors::apply(&mut app.ui, colors);
	}
}

/// Applies the interface style's material, density, opacity and glass frost
/// to `<html>`.
///
/// `mat-glass`/`mat-clear`/`mat-solid` (solid takes `glass` off, so the kit
/// paints its opaque surfaces over the window's material),
/// `dense-compact`/`dense-islands` (`styles/style.css`), the glass's alpha
/// for the opacity (`--tn-panel-a`/`--tn-page-a`, `styles/themes.css`), the
/// inks of the text on the page (`--tn-page-t1` … `--tn-page-t4`: the theme's
/// own from the default opacity up, stronger on a clearer page,
/// [`Variant::glass_inks`]),
/// floating glass's frost, 0–1 (`--glass-frost`), and the pane cards' gaps
/// (`--tn-pane-gap`/`--tn-edge-gap`, `styles/layouts.css`).
/// The window's backdrop follows through `Doc::backdrop` (`view::window`).
pub fn sync_style(app: &mut Tern) {
	sync_colors(app);
	let s = &app.session.settings;
	let (material, islands) = (s.material, s.density == Density::Islands);
	let alpha = (s.opacity, app.theme == Theme::Dark);
	let pane = s.pane_opacity;
	let frost = f32::from(s.glass_frost) / 100.0;
	let gaps = s.gaps(super::shell::layout(app));
	let html = app.ui.root();
	let ui = &mut app.ui;
	if ui.has_class(html, "glass") {
		app.picker.glass = true;
	}
	ui.toggle_class(
		html,
		"glass",
		app.picker.glass && !app.picker.opaque && material != Material::Solid,
	);
	ui.toggle_class(html, "mat-glass", material == Material::Glass);
	ui.toggle_class(html, "mat-clear", material == Material::Clear);
	ui.toggle_class(html, "mat-solid", material == Material::Solid);
	ui.toggle_class(html, "dense-islands", islands);
	ui.toggle_class(html, "dense-compact", !islands);
	let floor = app.tint.as_ref().map_or(0.0, Variant::glass_floor);
	let (panel, page) = glass_alpha(alpha.0, alpha.1, floor);
	if let Some(look) = &app.tint {
		let (_, home) = glass_alpha(DEFAULT_OPACITY, alpha.1, floor);
		let mut style = ui.style(html);
		for (name, ink) in PAGE_INKS.into_iter().zip(look.glass_inks(page, home)) {
			style.var(name, Rgba::from(ink.opaque()));
		}
	}
	ui.toggle_class(html, "pane-a", pane.is_some());
	ui.style(html)
		.var("--tn-panel-a", panel)
		.var("--tn-pane-a", pane.map_or(panel, |o| glass_alpha(o, alpha.1, floor).0))
		.var("--tn-page-a", page)
		.var("--glass-frost", frost)
		.var("--tn-pane-gap", Length::Px(f32::from(gaps.pane)))
		.var("--tn-edge-gap", Length::Px(f32::from(gaps.edge)));
}

/// The text tiers of what sits on a see-through window's page
/// (`styles/themes.css`).
const PAGE_INKS: [&str; 4] = ["--tn-page-t1", "--tn-page-t2", "--tn-page-t3", "--tn-page-t4"];

/// The glass's panel and page alpha for `opacity` (%) in the dark or light
/// appearance. Dark takes the opacity as is (black at .6); light
/// paper lifts it halfway to opaque (.6 → .8), since the desktop washes it
/// out sooner. The default look has a .38 page under a .6 dark panel, .62
/// under .8 light. From there up the page's transparency shrinks with the
/// panel's, so 100 % is opaque everywhere; from there down the page thins to
/// `floor` at 0 %, the clearest its text allows
/// ([`Variant::glass_floor`]).
fn glass_alpha(opacity: u8, dark: bool, floor: f32) -> (f32, f32) {
	let opacity = opacity.min(100);
	let o = f32::from(opacity) / 100.0;
	let (panel, home) = if dark {
		(o, 0.38)
	} else {
		(1.0 - (1.0 - o) / 2.0, 0.62)
	};
	let default = f32::from(DEFAULT_OPACITY) / 100.0;
	let page = if opacity < DEFAULT_OPACITY {
		let floor = floor.min(home);
		(home - floor).mul_add(o / default, floor)
	} else {
		1.0 - (1.0 - home) * (1.0 - o) / (1.0 - default)
	};
	(panel, page)
}

/// Marks this window's surface as opaque (no desktop translucency): takes
/// `html.glass` off and keeps it off so dark themes render opaque instead of
/// blending translucent glass over a white opaque clear color.
pub(super) fn set_opaque_surface(app: &mut Tern) {
	if !app.picker.opaque {
		app.picker.opaque = true;
		sync_style(app);
	}
}

/// `#pick`, which the dock uses to position unanchored pickers.
pub(super) const fn root(app: &Tern) -> NodeId {
	app.picker.root
}

/// `#pick`, its `.cmdk` card and its `.ck-top` query row.
pub(super) fn query_parts(app: &Tern) -> (NodeId, NodeId, NodeId) {
	let top = app.ui.parent(app.picker.input()).expect("picker query row");
	(app.picker.root, app.picker.card, top)
}

/// Whether a picker shows.
pub const fn is_open(app: &Tern) -> bool {
	app.picker.mode.is_some()
}

/// Opens Change interface style on the current style.
pub fn open_style(app: &mut Tern) {
	let before = Style::of(app);
	open(
		app,
		Mode::Style(before),
		Icon::Layers,
		&tr!("stage.picker.change_interface_style"),
		&tr!("stage.picker.layout_material_density"),
	);
	legend(app, &[(&["↑", "↓"], "preview"), (&["↵"], "keep"), (&["esc"], "restore")]);
}

/// Opens Change language on the current preference.
pub fn open_language(app: &mut Tern) {
	open(
		app,
		Mode::Language(language_choices().into()),
		Icon::Globe,
		&tr!("language.command"),
		&tr!("language.search"),
	);
	language_legend(app);
	highlight_language(app, None);
}

/// Updates an open language picker without losing the query or selection.
pub(super) fn locale_changed(app: &mut Tern) {
	let chosen = selected(app).and_then(|i| {
		let content = app.picker.content.borrow();
		match &content.rows.get(i)?.pick {
			Pick::Language(pref) => Some(pref.clone()),
			_ => None,
		}
	});
	let Some(Mode::Language(choices)) = &mut app.picker.mode else {
		return;
	};
	*choices = language_choices().into();
	app.ui
		.set_attr(app.picker.card, "aria-label", tr!("language.command").into_owned());
	app.ui
		.set_attr(app.picker.input(), "placeholder", tr!("language.search").into_owned());
	language_legend(app);
	render(app);
	if chosen.is_some() || app.ui.input_value(app.picker.input()).is_empty() {
		highlight_language(app, chosen.as_ref());
	}
}

/// Shows the language picker's commit key.
fn language_legend(app: &mut Tern) {
	legend(app, &[(&["↵"], &tr!("language.apply"))]);
}

/// Highlights `pref` or, if absent, the current setting.
fn highlight_language(app: &mut Tern, pref: Option<&LanguagePref>) {
	let pref = pref.unwrap_or(&app.session.settings.language);
	let index = app
		.picker
		.content
		.borrow()
		.rows
		.iter()
		.position(|row| matches!(&row.pick, Pick::Language(value) if value == pref));
	if let (Some(list), Some(index)) = (app.picker.listbox, index) {
		list.select(&mut app.ui, Some(index), ListboxReveal::Nearest);
	}
}

/// Opens the file browser `kind` in the focused pane's directory.
pub fn open_browse(app: &mut Tern, kind: Browse) {
	let Some(pane) = app.session.focused() else {
		return;
	};
	let (origin, id) = (pane.dir.path.clone(), pane.id);
	let host = app.session.remote_host_of(id).map(|h| h.name.clone());
	let (icon, label, placeholder) = match kind {
		Browse::Goto => {
			(Icon::Folder, tr!("stage.picker.go_to_directory"), tr!("stage.picker.goto_placeholder"))
		},
		Browse::Insert => {
			(Icon::File, tr!("stage.picker.insert_path"), tr!("stage.picker.insert_placeholder"))
		},
		Browse::MoveSession => (
			Icon::FolderGo,
			tr!("stage.picker.move_agent"),
			tr!("stage.picker.move_agent_placeholder"),
		),
		// Host path asks open through `pick_path`.
		Browse::Pick => return,
	};
	let placeholder = if let Some(host) = &host {
		tr!(
			"stage.picker.on",
			placeholder = AsRef::<str>::as_ref(&placeholder),
			host = AsRef::<str>::as_ref(&host),
		)
	} else {
		tr!("stage.picker.local_placeholder", placeholder = &placeholder)
	};
	let mode = Mode::Browse { kind, dir: origin.clone(), origin, pane: id };
	open(app, mode, icon, &label, &placeholder);
	app.picker.source = app.session.source_of(id);
	app.picker.host = host.map_or_default(|h| format!("{h}:"));
	let root = app.picker.root;
	app.ui
		.toggle_class(root, "anchored", kind == Browse::Insert);
	super::dock::sync_queries(app);
	match kind {
		Browse::Goto => legend(app, &[
			(&["/"], &tr!("stage.picker.open_folder")),
			(&[&super::keymap::chord_label("backspace")], &tr!("stage.picker.hint_up")),
			(&["↵"], &tr!("stage.picker.new_tab")),
			(&[&super::keymap::chord_label("cmd"), "↵"], "split"),
		]),
		Browse::Insert => legend(app, &[
			(&["/"], &tr!("stage.picker.open_folder")),
			(&[&super::keymap::chord_label("backspace")], &tr!("stage.picker.hint_up")),
			(&["↵"], &tr!("stage.picker.hint_insert")),
		]),
		Browse::MoveSession => legend(app, &[
			(&["/"], &tr!("stage.picker.open_folder")),
			(&[&super::keymap::chord_label("backspace")], &tr!("stage.picker.hint_up")),
			(&["↵"], &tr!("stage.picker.hint_move")),
		]),
		Browse::Pick => {},
	}
	enter_dir(app, None);
	if kind == Browse::Insert {
		place_at_cursor(app);
	}
}

/// Opens Move pane to tab for the focused pane.
pub fn open_move(app: &mut Tern) {
	let Some(pane) = app.session.focus_id() else {
		return;
	};
	open(
		app,
		Mode::MoveTo(pane),
		Icon::Split,
		&tr!("stage.picker.move_pane_to_tab"),
		&tr!("stage.picker.move_the_pane_to"),
	);
	legend(app, &[
		(&["↑", "↓"], &tr!("stage.picker.hint_choose")),
		(&["↵"], &tr!("stage.picker.hint_move")),
		(&["esc"], &tr!("stage.picker.hint_cancel")),
	]);
}

/// Opens Move pane to session for the focused pane.
pub fn open_move_to_session(app: &mut Tern) {
	let Some(pane) = app.session.focus_id() else {
		return;
	};
	let mode = Mode::MoveToSession(pane);
	open(
		app,
		mode,
		Icon::Layers,
		&tr!("stage.picker.move_pane_to_session"),
		&tr!("stage.picker.move_the_pane_to_a_new_tab"),
	);
	legend(app, &[
		(&["↑", "↓"], &tr!("stage.picker.hint_choose")),
		(&["↵"], &tr!("stage.picker.hint_move")),
		(&["esc"], &tr!("stage.picker.hint_cancel")),
	]);
}

/// Opens Move pane to window… (or Move tab to window…) for `moving`.
pub fn open_move_to_window(app: &mut Tern, moving: Moving) {
	let (label, placeholder) = match moving {
		Moving::Pane(_) => {
			(tr!("stage.picker.move_pane_to_window"), tr!("stage.picker.move_the_pane_to"))
		},
		Moving::Tab(_) => {
			(tr!("stage.picker.move_tab_to_window"), tr!("stage.picker.move_tab_placeholder"))
		},
	};
	open(app, Mode::MoveToWindow(moving), Icon::Monitor, &label, &placeholder);
	legend(app, &[
		(&["↑", "↓"], &tr!("stage.picker.hint_choose")),
		(&["↵"], &tr!("stage.picker.hint_move")),
		(&["esc"], &tr!("stage.picker.hint_cancel")),
	]);
}

/// Opens Switch host window… for remote host `host`.
///
/// Its windows arrive from its daemon and stay current while the picker
/// shows them. A toast says why when the host can't list them (not
/// connected, or too old).
#[cfg(native)]
pub fn open_host_windows(app: &mut Tern, host: HostId) {
	let feed = match app.session.follow_host_windows(host) {
		Ok(feed) => feed,
		Err(why) => {
			let name = app.session.host(host).map_or_default(|h| h.name.clone());
			let title =
				tr!("stage.picker.couldn_t_list_the_windows_of", name = AsRef::<str>::as_ref(&name),);
			stencil_kit::toast_level(&mut app.ui, stencil_kit::ToastLevel::Error, &title, why);
			return;
		},
	};
	show_host_windows(app, host, HostWindows { feed, summary: None }, false);
}

/// Opens the host window picker for `host` on `windows` (`offered`: as Add
/// remote host's offer of its running windows, [`offer_host_windows`]).
#[cfg(native)]
fn show_host_windows(app: &mut Tern, host: HostId, windows: HostWindows, offered: bool) {
	let name = app.session.host(host).map_or_default(|h| h.name.clone());
	let name = AsRef::<str>::as_ref(&name);
	let label = tr!("stage.picker.windows_of", name = name);
	let (placeholder, pick, keep) = if offered {
		(
			tr!("stage.picker.attach_to_a_session_running_on", name = name),
			tr!("stage.picker.hint_attach"),
			tr!("stage.picker.hint_keep_new_session"),
		)
	} else {
		(
			tr!("stage.picker.show_the_host_s_window").into_owned(),
			Cow::Borrowed("show"),
			tr!("stage.picker.hint_cancel"),
		)
	};
	open(app, Mode::HostWindows(host), Icon::Monitor, &label, &placeholder);
	app.picker.walking = windows.summary.is_none();
	app.picker.windows = Some(windows);
	legend(app, &[
		(&["↑", "↓"], &tr!("stage.picker.hint_choose")),
		(&["↵"], &pick),
		(&["esc"], &keep),
	]);
	render(app);
}

/// Offers, once remote host `host` (just connected with Add remote host)
/// says what its windows show, to show one of them here instead: when its
/// daemon kept nothing for this window ([`Host::new_session`]) and another
/// of its windows runs panes ([`runs_elsewhere`]), the host window picker
/// opens on them. A host too old to say, or one with nothing else running,
/// offers nothing.
///
/// [`Host::new_session`]: crate::session::hosts::Host::new_session
#[cfg(native)]
pub fn offer_host_windows(app: &mut Tern, host: HostId) {
	app.picker.offer = app
		.session
		.host(host)
		.is_some_and(|h| h.new_session && h.link.client().is_some_and(|c| !c.shows_every()))
		.then(|| app.session.follow_host_windows(host).ok())
		.flatten()
		.map(|feed| Offer { host, feed });
}

/// Opens the offered host windows ([`offer_host_windows`]) once the host's
/// first summary came, if the host still shows here connected, nothing
/// else asks for the user, and another of its windows runs panes.
#[cfg(native)]
fn take_offer(app: &mut Tern) {
	let Some(summary) = app.picker.offer.as_ref().and_then(|o| o.feed.latest()) else {
		return;
	};
	let Some(Offer { host, feed }) = app.picker.offer.take() else {
		return;
	};
	let connected = app
		.session
		.host(host)
		.is_some_and(|h| h.link.state == crate::session::hosts::HostState::Connected);
	if !connected
		|| app.session.current_host() != host
		|| is_open(app)
		|| super::palette::is_open(app)
		|| !runs_elsewhere(&summary, &app.session.host_window(host))
	{
		return;
	}
	show_host_windows(app, host, HostWindows { feed, summary: Some(summary) }, true);
}

/// Whether a window of the host listed in `summary` other than the one
/// this window shows (`shown`) runs panes, the quick terminal's aside: one
/// Switch host window… would list.
#[cfg(native)]
fn runs_elsewhere(summary: &crate::daemon::wire::Summary, shown: &str) -> bool {
	summary.panes.iter().any(|p| {
		p.window != shown
			&& p.window != crate::daemon::QUICK_WINDOW
			&& (summary.attached.contains(&p.window) || summary.kept.contains(&p.window))
	})
}

/// Opens Picture in picture over… for the focused block.
pub fn open_pip_over(app: &mut Tern) {
	let Some(pane) = app.session.focus_id() else {
		return;
	};
	open(
		app,
		Mode::PipOver(pane),
		Icon::Pip,
		&tr!("stage.picker.picture_in_picture_over"),
		&tr!("stage.picker.float_the_block_over"),
	);
	legend(app, &[
		(&["↑", "↓"], &tr!("stage.picker.hint_choose")),
		(&["↵"], "float"),
		(&["esc"], &tr!("stage.picker.hint_cancel")),
	]);
}

/// Opens Send selection to agent for `parcel`: the session's agent blocks
/// ([`super::file::send::targets`]), the most recent highlighted.
pub fn open_send(app: &mut Tern, parcel: Parcel) {
	let (title, placeholder) = match &parcel {
		Parcel::Snippet(snippet) if snippet.is_single_file() => {
			(tr!("stage.picker.send_file_to_agent"), tr!("stage.picker.send_the_file_to"))
		},
		Parcel::Snippet(_) => {
			(tr!("stage.picker.send_selection_to_agent"), tr!("stage.picker.send_the_selection_to"))
		},
		Parcel::Comments(_) => {
			(tr!("stage.picker.send_comments_to_agent"), tr!("stage.picker.send_the_comments_to"))
		},
	};
	open(app, Mode::SendTo(Rc::new(parcel)), Icon::Send, &title, &placeholder);
	legend(app, &[
		(&["↑", "↓"], &tr!("stage.picker.hint_choose")),
		(&["↵"], &tr!("stage.picker.hint_send")),
		(&["esc"], &tr!("stage.picker.hint_cancel")),
	]);
}

/// Opens Insert snippet… for file block `block_id`.
pub fn open_snippets(app: &mut Tern, block_id: u64, defs: Vec<stencil_code::SnippetDef>) {
	let mode = Mode::Snippets(block_id, defs.into());
	open(app, mode, Icon::FileCode, "Insert snippet…", "Filter snippets by prefix or name…");
	legend(app, &[
		(&["↑", "↓"], &tr!("stage.picker.hint_choose")),
		(&["↵"], "insert"),
		(&["esc"], &tr!("stage.picker.hint_cancel")),
	]);
}

/// Asks a plugin's question where its [`Ask::placement`] says; `reply` takes
/// the answer once the picker closes.
///
/// [`Placement::Pane`]: the card sits across the pane near its top and the
/// window stays undimmed; without a pane on screen it is centered over the
/// dimmed window. [`Placement::Window`]: it takes the command palette's place,
/// dim and instant arrival.
pub fn ask(app: &mut Tern, ask: Ask, reply: impl FnOnce(Option<Answer>) + 'static) {
	let Ask { placeholder, icon, action, question, placement } = ask;
	let (mode, value) = match question {
		Question::Items(items) => (Mode::Items(items.into()), None),
		Question::Text(value) => (Mode::Text, Some(value)),
	};
	let label = match (&value, placeholder.is_empty()) {
		(_, false) => Cow::Borrowed(placeholder.as_str()),
		(None, true) => tr!("stage.picker.choose"),
		(Some(_), true) => tr!("stage.picker.enter_text"),
	};
	open(app, mode, icon, &label, &placeholder);
	app.picker.reply = Some(Box::new(reply));
	let (root, input, list) = (app.picker.root, app.picker.input(), app.picker.list().root);
	match value {
		Some(value) => {
			app.ui.set_attr(list, "hidden", true);
			app.ui.set_input_value(input, &value);
			app.ui.select_input(input);
			legend(app, &[(&["↵"], &action), (&["esc"], &tr!("stage.picker.hint_cancel"))]);
		},
		None => legend(app, &[
			(&["↑", "↓"], &tr!("stage.picker.hint_choose")),
			(&["↵"], &action),
			(&["esc"], &tr!("stage.picker.hint_cancel")),
		]),
	}
	match placement {
		Placement::Window => app.ui.add_class(root, "like-palette"),
		Placement::Pane => {
			app.ui.add_class(root, "anchored");
			if !app
				.session
				.focus_id()
				.is_some_and(|pane| place_over(app, pane))
			{
				app.ui.remove_class(root, "anchored");
			}
		},
	}
	super::dock::sync_queries(app);
}

/// Asks host path ask `ask` in the file browser over its host's files
/// (through its daemon); `reply` takes the answer once the picker closes.
/// A host that isn't connected answers `None` at once.
pub fn pick_path(
	app: &mut Tern,
	ask: PathAsk,
	reply: impl FnOnce(&mut Tern, Option<FileRef>) + 'static,
) {
	let PathAsk { host, dir, title, kind, .. } = ask;
	let Some(client) = app.session.files_client(host) else {
		stencil_kit::toast_level(
			&mut app.ui,
			stencil_kit::ToastLevel::Error,
			&tr!("stage.picker.couldn_t_browse_the_host"),
			&tr!("stage.picker.it_isn_t_connected"),
		);
		reply(app, None);
		return;
	};
	let source = Source::Remote(client);
	let name = app
		.session
		.host(host)
		.filter(|h| !h.is_local())
		.map(|h| h.name.clone());
	let dir = dir.unwrap_or_else(|| source.home());
	let saving = match &kind {
		PathKind::Save { name, .. } => Some(name.clone()),
		PathKind::Open { .. } | PathKind::File => None,
	};
	let placeholder = match (&saving, &name) {
		(Some(_), _) => tr!("stage.picker.file_name").into_owned(),
		(None, Some(host)) => tr!("stage.picker.find_a_file_on", host = AsRef::<str>::as_ref(&host)),
		(None, None) => tr!("stage.picker.find_a_file").into_owned(),
	};
	let mode = Mode::Browse { kind: Browse::Pick, dir: dir.clone(), origin: dir, pane: 0 };
	open(app, mode, Icon::File, &title, &placeholder);
	app.picker.source = source;
	app.picker.host = name.map_or_default(|h| format!("{h}:"));
	app.picker.asked = Some(PathPick { kind, host, reply: Box::new(reply), replace: None });
	let input = app.picker.input();
	match &saving {
		Some(name) => {
			app.ui.set_input_value(input, name);
			legend(app, &[
				(&["/"], &tr!("stage.picker.open_folder")),
				(&["↵"], &tr!("stage.picker.hint_save")),
				(&["esc"], &tr!("stage.picker.hint_cancel")),
			]);
		},
		None => legend(app, &[
			(&["/"], &tr!("stage.picker.open_folder")),
			(&[&super::keymap::chord_label("backspace")], &tr!("stage.picker.hint_up")),
			(&["↵"], &tr!("stage.picker.hint_open")),
		]),
	}
	enter_dir(app, None);
	if saving.is_some() {
		app.ui.select_input(input);
	}
}

/// The proposed name of the open Save ask.
fn saving_name(p: &Picker) -> Option<&str> {
	match &p.asked.as_ref()?.kind {
		PathKind::Save { name, .. } => Some(name),
		PathKind::Open { .. } | PathKind::File => None,
	}
}

/// Shows the picker for `mode`.
fn open(app: &mut Tern, mode: Mode, icon: Icon, label: &str, placeholder: &str) {
	super::palette::close(app);
	super::menus::close(app);
	cancel(app);
	let restore = app
		.ui
		.focused()
		.or_else(|| app.palette.handle.and_then(|handle| handle.opener(&app.ui)));
	let (root, card, top) = query_parts(app);
	let p = &mut app.picker;
	p.restore = restore;
	let list = p.list().root;
	p.mode = Some(mode);
	p.walk = None;
	p.listing = None;
	p.source = Source::Local;
	p.host.clear();
	p.walked.clear();
	p.children.clear();
	p.walking = false;
	let ui = &mut app.ui;
	ui.cancel_exit(root);
	ui.remove_attr(root, "hidden");
	ui.remove_class(root, "anchored");
	ui.remove_class(root, "like-palette");
	ui.remove_attr(list, "hidden");
	ui.set_style(card, "");
	ui.set_attr(card, "aria-label", label.to_owned());
	let input = query_row(ui, top, icon, placeholder);
	ui.set_input_value(input, "");
	fill_path(ui, card, "", None);
	ui.set_scroll(list, 0.0, 0.0);
	if let Some(listbox) = app.picker.listbox {
		listbox.clear_selection(ui);
	}
	app.picker.layer = Some(
		Popover::new()
			.dismiss(PopoverDismiss::Light { invoker: Some(top) })
			.attach_with(ui, card, |doc| crate::view::defer(doc, cancel)),
	);
	ui.set_layer_key_scope(card, stencil_ui::top_layer::KeyScope::Local);
	super::dock::sync_queries(app);
	render(app);
	app.ui.focus(input);
}

/// Fills the key legend.
fn legend(app: &mut Tern, keys: &[(&[&str], &str)]) {
	let ui = &mut app.ui;
	ui!(retain ui, app.picker.card =>
		<div class="ck-foot">
			for &(caps, what) in keys.iter(), key = stencil_hash::hash(caps) {
				<span>
					for &cap in caps.iter(), key = stencil_hash::hash(cap) {
						<Kbd key={cap}/>
					}
					{what}
				</span>
			}
		</div>
	);
}

/// Closes the picker, restoring a previewed style; focus returns to the
/// focused pane.
pub fn cancel(app: &mut Tern) {
	if let Some(Mode::Style(before)) = app.picker.mode {
		apply(app, before);
	}
	close(app);
}

/// Hides the picker and stops its walk; focus returns to the focused pane.
fn close(app: &mut Tern) {
	if app.picker.mode.is_none() {
		return;
	}
	dismiss(app);
	app.render();
	let restore = app.picker.restore.take();
	super::stage::return_focus(app, restore);
}

/// Hides the picker, stops its walk and drops its focus without
/// refocusing a pane: for picks that change the tab first. Refocusing the
/// old pane here would queue a `FocusIn` that, delivered after the change,
/// makes a file block activate its own pane and revert it.
fn dismiss(app: &mut Tern) {
	if app.picker.mode.take().is_none() {
		return;
	}
	let root = app.picker.root;
	if let Some(layer) = app.picker.layer.take() {
		layer.close(&mut app.ui);
	}
	app.picker.walk = None;
	app.picker.listing = None;
	app.picker.walked.clear();
	#[cfg(native)]
	{
		app.picker.windows = None;
		app.picker.walking = false;
	}
	stencil_kit::motion::leave(&mut app.ui, root, move |ui| ui.set_attr(root, "hidden", true));
	app.ui.blur();
	if let Some(reply) = app.picker.reply.take() {
		reply(None);
	}
	if let Some(ask) = app.picker.asked.take() {
		(ask.reply)(app, None);
	}
}

/// Closes a host path ask's picker with `path` on its host ([`pick_path`]).
fn answer_path(app: &mut Tern, path: PathBuf) {
	let Some(ask) = app.picker.asked.take() else {
		return;
	};
	close(app);
	(ask.reply)(app, Some(FileRef { host: ask.host, path }));
}

/// Closes a plugin's picker with `answer` ([`ask`]).
fn answer(app: &mut Tern, answer: Answer) {
	let reply = app.picker.reply.take();
	close(app);
	if let Some(reply) = reply {
		reply(Some(answer));
	}
}

/// Types `query` into the open picker (automation): `/`-separated
/// segments go where typing each then `/` would ([`slash`]: a leading `/`
/// goes to the root), the rest is the query.
///
/// A segment waits for the listing it picks from ([`settled`]; another
/// host's lands in the background): what is left to type once it landed,
/// `None` when all of `query` was typed.
pub fn set_query<'q>(app: &mut Tern, query: &'q str) -> Option<&'q str> {
	let mut query = query;
	loop {
		let browsing = matches!(app.picker.mode, Some(Mode::Browse { .. }));
		let Some((segment, rest)) = query.split_once('/').filter(|_| browsing) else {
			break;
		};
		if !settled(app) {
			return Some(query);
		}
		let input = app.picker.input();
		app.ui.set_input_value(input, segment);
		query_changed(app);
		slash(app);
		query = rest;
	}
	let input = app.picker.input();
	app.ui.set_input_value(input, query);
	query_changed(app);
	None
}

/// The highlighted source row.
fn selected(app: &Tern) -> Option<usize> {
	app.picker
		.listbox
		.and_then(|listbox| listbox.selected_source(&app.ui))
}

/// Resets the highlight for a new query or directory.
fn clear_selection(app: &mut Tern) {
	if let Some(listbox) = app.picker.listbox {
		listbox.clear_selection(&mut app.ui);
	}
}

/// Moves the highlight `step` rows (automation; previews a style).
pub fn step(app: &mut Tern, step: isize) {
	let Some(listbox) = app.picker.listbox else {
		return;
	};
	let n = listbox.len(&app.ui);
	if n > 0 {
		let current = listbox.selected(&app.ui).unwrap_or(0);
		let selected = (current as isize + step).rem_euclid(n as isize) as usize;
		listbox.select(&mut app.ui, Some(selected), ListboxReveal::Nearest);
	}
}

/// Chooses the highlighted row, or answers a plugin's line of text with
/// what was typed.
pub fn choose_selected(app: &mut Tern, split: bool) {
	if matches!(app.picker.mode, Some(Mode::Text)) {
		let text = app.ui.input_value(app.picker.input()).to_owned();
		answer(app, Answer::Text(text));
		return;
	}
	if let Some(sel) = selected(app) {
		choose(app, sel, split);
	}
}

/// Whether the picker is idle: the children arrived and no walk runs
/// (automation).
pub const fn settled(app: &Tern) -> bool {
	!app.picker.walking && app.picker.listing.is_none()
}

/// The picker's automation state: its mode, query, browsed directory and
/// highlighted row.
pub fn state(app: &Tern) -> Option<serde_json::Value> {
	let p = &app.picker;
	let mode = p.mode.as_ref()?;
	let (kind, dir) = match mode {
		Mode::Style(_) => ("style", None),
		Mode::Language(_) => ("language", None),
		Mode::Browse { kind: Browse::Goto, dir, .. } => ("goto", Some(display_path(dir))),
		Mode::Browse { kind: Browse::Insert, dir, .. } => ("insert", Some(display_path(dir))),
		Mode::Browse { kind: Browse::MoveSession, dir, .. } => ("move-dir", Some(display_path(dir))),
		Mode::Browse { kind: Browse::Pick, dir, .. } => ("path", Some(display_path(dir))),
		Mode::MoveTo(_) => ("move", None),
		Mode::MoveToSession(_) => ("move-session", None),
		Mode::MoveToWindow(_) => ("move-window", None),
		#[cfg(native)]
		Mode::HostWindows(_) => ("host-windows", None),
		Mode::PipOver(_) => ("pip-over", None),
		Mode::SendTo(_) => ("send", None),
		Mode::Snippets(..) => ("snippets", None),
		Mode::Items(_) => ("pick", None),
		Mode::Text => ("prompt", None),
	};
	let selected = selected(app).and_then(|index| {
		p.content
			.borrow()
			.rows
			.get(index)
			.map(|row| format!("{}{}{}", row.dim, row.label, row.sub))
	});
	Some(serde_json::json!({
		"mode": kind,
		"query": app.ui.input_value(p.input()),
		"dir": dir,
		"rows": p.listbox.map_or(0, |list| list.len(&app.ui)),
		"walked": p.walked.len(),
		"selected": selected,
	}))
}

/// Takes the children and what the background walk found so far and
/// re-lists (called on wakes).
pub fn poll(app: &mut Tern) {
	#[cfg(native)]
	take_offer(app);
	#[cfg(native)]
	let windows = take_windows(app);
	#[cfg(wasm)]
	let windows = false;
	if take_listed(app) | windows {
		render(app);
	}
}

/// Takes the host's newest summary of its windows; true when it changed
/// and the list should be rebuilt.
#[cfg(native)]
fn take_windows(app: &mut Tern) -> bool {
	let Some(windows) = &mut app.picker.windows else {
		return false;
	};
	let Some(summary) = windows.feed.latest() else {
		return false;
	};
	if windows.summary.as_ref() == Some(&summary) {
		return false;
	}
	windows.summary = Some(summary);
	app.picker.walking = false;
	true
}

/// Takes the children and walk entries that arrived; true when the list
/// should be rebuilt.
fn take_listed(app: &mut Tern) -> bool {
	let mut relist = false;
	if let Some(listing) = &mut app.picker.listing {
		let (entries, done) = listing.drain();
		let (root, error) = (listing.root(), listing.error());
		if done {
			app.picker.listing = None;
		}
		relist |= done || !entries.is_empty();
		app.picker.children.extend(entries);
		browse::sort_entries(&mut app.picker.children);
		if let Some(root) = root {
			resolve_dir(app, root);
		}
		if let Some(error) = error {
			stencil_kit::toast_level(
				&mut app.ui,
				stencil_kit::ToastLevel::Error,
				&tr!("stage.picker.could_not_list_the_folder"),
				&error,
			);
		}
	}
	let query = app.ui.input_value(app.picker.input()).trim().to_owned();
	if let Some(walk) = &mut app.picker.walk {
		let (entries, done) = walk.drain();
		if done {
			app.picker.walking = false;
		}
		relist |= !query.is_empty() && (done || !entries.is_empty());
		app.picker.walked.extend(entries);
	}
	relist
}

/// The browsed directory as its host resolved it (a remote `~` becomes
/// the remote home): shown from now on.
fn resolve_dir(app: &mut Tern, root: PathBuf) {
	let Some(Mode::Browse { dir, .. }) = &mut app.picker.mode else {
		return;
	};
	if *dir == root {
		return;
	}
	dir.clone_from(&root);
	fill_path(&mut app.ui, app.picker.card, &app.picker.host, Some(&root));
}

// ---------------------------------------------------------------- browse

/// Starts browsing `to` (`None`: the current directory again): lists its
/// children and walks the tree under it; the query clears. A Save ask
/// keeps the typed name (the proposed one again after `..` or `~`) and
/// walks nothing.
fn enter_dir(app: &mut Tern, to: Option<PathBuf>) {
	let wake = app.service_wake(Capability::Picker);
	let Some(Mode::Browse { kind, dir, .. }) = &mut app.picker.mode else {
		return;
	};
	if let Some(to) = to {
		*dir = to;
	}
	let (kind, dir) = (*kind, dir.clone());
	app.picker.owed = false;
	let dirs_only = matches!(kind, Browse::Goto | Browse::MoveSession);
	let saving = saving_name(&app.picker).map(str::to_owned);
	if let Some(ask) = &mut app.picker.asked {
		ask.replace = None;
	}
	let source = &app.picker.source;
	app.picker.children.clear();
	// Dot-named children too: typing `.` lists them ([`browse_rows`]).
	app.picker.listing = Some(source.children(&dir, dirs_only, true));
	app.picker.walked.clear();
	app.picker.walking = saving.is_none();
	app.picker.walk = saving.is_none().then(|| source.walk(&dir, dirs_only, wake));
	clear_selection(app);
	let input = app.picker.input();
	match saving {
		Some(name) => {
			if matches!(app.ui.input_value(input), ".." | "../" | "~" | "~/") {
				app.ui.set_input_value(input, &name);
			}
		},
		None => app.ui.set_input_value(input, ""),
	}
	fill_path(&mut app.ui, app.picker.card, &app.picker.host, Some(&dir));
	take_listed(app);
	render(app);
}

/// Writes directory `dir` as a path: the host (remote panes) and the
/// parent dim, the name strong.
fn fill_path(ui: &mut Document, card: NodeId, host: &str, dir: Option<&Path>) {
	let (parent, name, title) = dir.map_or_default(|dir| path_line(host, dir));
	ui!(retain ui, card =>
		<div class="tn-pk-path" hidden={dir.is_none()} title={title}>
			<span class="dim">{parent}</span>
			<span class="nm">{name}</span>
		</div>
	);
}

/// Directory `dir` on the path line: the dim part (the host, `host:` or
/// empty, and the parent), the strong name, and the whole as its tooltip.
fn path_line(host: &str, dir: &Path) -> (String, String, String) {
	let shown = display_path(dir);
	let (parent, name) = match shown.rsplit_once('/') {
		Some((parent, name)) if !name.is_empty() => (format!("{host}{parent}/"), name.to_owned()),
		_ => (host.to_owned(), shown.clone()),
	};
	(parent, name, format!("{host}{shown}"))
}

/// Descends into the highlighted directory; false when it is not one.
fn descend(app: &mut Tern) -> bool {
	let Some(Mode::Browse { dir, .. }) = &app.picker.mode else {
		return false;
	};
	let target = {
		let content = app.picker.content.borrow();
		match selected(app).and_then(|index| content.rows.get(index)) {
			Some(Row { pick: Pick::Entry(e), .. }) if e.dir => e.under(dir),
			Some(Row { pick: Pick::Up, .. }) => {
				pathlink::parent(dir).map_or_else(|| dir.clone(), Path::to_path_buf)
			},
			_ => return false,
		}
	};
	enter_dir(app, Some(target));
	true
}

/// `/` (also `\` in a Windows tree): on an empty query the root, unless it
/// ends a `..` or `~` just typed ([`Picker::owed`]); after a drive (`C:`)
/// in a Windows tree, that drive's root; else descends into the highlighted
/// directory.
fn slash(app: &mut Tern) {
	let p = &mut app.picker;
	let Some(Mode::Browse { dir, .. }) = &p.mode else {
		return;
	};
	let query = app.ui.input_value(p.input());
	let windows = windows_tree(&p.source, dir);
	let to = if query.is_empty() {
		if mem::take(&mut p.owed) {
			return;
		}
		tree_root(dir, windows)
	} else if windows
		&& query.len() == 2
		&& let Some(letter) = drive(query)
	{
		format!("{letter}:\\")
	} else {
		descend(app);
		return;
	};
	enter_dir(app, Some(PathBuf::from(to)));
}

/// Whether the browsed tree is Windows': drives (`C:`) start its absolute
/// paths and `\` separates like `/`. This machine's on Windows; a remote
/// host's when `dir` is on a drive.
fn windows_tree(source: &Source, dir: &Path) -> bool {
	match source {
		Source::Local => cfg!(windows),
		Source::Remote(_) => drive_of(dir).is_some(),
	}
}

/// The drive letter `text` starts with (`c:` → `C`).
fn drive(text: &str) -> Option<char> {
	match text.as_bytes() {
		[letter, b':', ..] if letter.is_ascii_alphabetic() => {
			Some(char::from(letter.to_ascii_uppercase()))
		},
		_ => None,
	}
}

/// The drive directory `dir` is on (`C:\…`, verbatim `\\?\C:\…`).
fn drive_of(dir: &Path) -> Option<char> {
	let text = dir.to_string_lossy();
	drive(text.strip_prefix(r"\\?\").unwrap_or(&text))
}

/// The root of the tree `dir` is in: its drive's (`C:\`) in a Windows tree,
/// else the top of `dir` (`/`, a UNC share), or `/` for a remote `~` its
/// host has not resolved yet.
fn tree_root(dir: &Path, windows: bool) -> String {
	if windows && let Some(letter) = drive_of(dir) {
		return format!("{letter}:\\");
	}
	dir.ancestors()
		.last()
		.filter(|top| top.has_root())
		.map_or_else(|| String::from("/"), |top| top.to_string_lossy().into_owned())
}

/// `query` as an absolute path typed or pasted into the browser over `dir`:
/// the directory up to its last separator and the name after it, left to
/// filter by (`/usr/lo` → `/usr`, `lo`); `None` when it is no absolute path.
/// A Windows tree (`windows`) also takes drives (`c:/win` → `C:\`, `win`)
/// and `\`, and a lone leading separator starts at the root of `dir`'s
/// drive; UNC paths (`\\server\share`) stay a query.
fn absolute<'q>(query: &'q str, dir: &Path, windows: bool) -> Option<(PathBuf, &'q str)> {
	let sep = |c: char| c == '/' || (windows && c == '\\');
	let (mut path, rest) = match drive(query) {
		Some(letter) if windows && query[2..].starts_with(sep) => {
			(format!("{letter}:\\"), &query[3..])
		},
		_ if query.starts_with(sep) && !(windows && query[1..].starts_with(sep)) => {
			(tree_root(dir, windows), &query[1..])
		},
		_ => return None,
	};
	let (parents, name) = rest.rsplit_once(sep).unwrap_or(("", rest));
	let separator = if windows { '\\' } else { '/' };
	for part in parents.split(sep).filter(|part| !part.is_empty()) {
		if !path.ends_with(sep) {
			path.push(separator);
		}
		path.push_str(part);
	}
	Some((PathBuf::from(path), name))
}

/// Goes up to the browsed directory's parent.
fn up(app: &mut Tern) {
	let parent = match &app.picker.mode {
		Some(Mode::Browse { dir, .. }) => pathlink::parent(dir).map(Path::to_path_buf),
		_ => None,
	};
	if let Some(parent) = parent {
		enter_dir(app, Some(parent));
	}
}

/// The input changed: `..` goes up, `~` goes home, an absolute path
/// (pasted) goes to its directory with the name after it as the query,
/// else re-list.
fn query_changed(app: &mut Tern) {
	let input = app.picker.input();
	let query = app.ui.input_value(input).to_owned();
	app.picker.owed = false;
	if let Some(Mode::Browse { dir, .. }) = &app.picker.mode {
		match query.as_str() {
			".." | "../" => {
				up(app);
				app.picker.owed = query == "..";
				return;
			},
			"~" | "~/" => {
				enter_dir(app, Some(app.picker.source.home()));
				app.picker.owed = query == "~";
				return;
			},
			_ if let Some((to, name)) =
				absolute(&query, dir, windows_tree(&app.picker.source, dir)) =>
			{
				enter_dir(app, Some(to));
				if app.ui.input_value(input) != name {
					app.ui.set_input_value(input, name);
					render(app);
				}
				return;
			},
			_ => {},
		}
	}
	if let Some(ask) = &mut app.picker.asked {
		ask.replace = None;
	}
	clear_selection(app);
	render(app);
}

/// The browser's rows for `query`: without one, the directory itself, its
/// parent and its children; with one, fuzzy hits across the walked tree
/// (the children until the walk delivers), best first. A host path ask
/// lists no directory row, and only directories and the files it asks for;
/// a Save ask's query is the name, so its rows are always the Save row, the
/// parent and the children.
fn browse_rows(p: &Picker, kind: Browse, dir: &Path, query: &str) -> Vec<Row> {
	let entry_row = |e: &Entry, hits: Vec<usize>| {
		let (dim, label) = match e.rel.rsplit_once('/') {
			Some((parent, name)) => (format!("{parent}/"), name.to_owned()),
			None => (String::new(), e.rel.clone()),
		};
		let icon = super::explorer::entry_icon(&label, e.dir, false).any();
		let label = if e.dir { format!("{label}/") } else { label };
		Row {
			pick: Pick::Entry(e.clone()),
			group: Cow::Borrowed(""),
			icon,
			dim,
			label,
			hits,
			sub: String::new(),
			check: false,
			deck: None,
		}
	};
	let ask = p.asked.as_ref().filter(|_| kind == Browse::Pick);
	// Dot-named entries show once the query starts with `.`, and only then:
	// the walk under `dir` skips them.
	let dotted = query.starts_with('.');
	let listed =
		|e: &&Entry| (dotted || !e.rel.starts_with('.')) && ask.is_none_or(|a| lists(&a.kind, e));
	let save = ask.and_then(|a| match &a.kind {
		PathKind::Save { exts, .. } => Some((a, exts)),
		PathKind::Open { .. } | PathKind::File => None,
	});
	if query.is_empty() || save.is_some() {
		let here = match kind {
			Browse::Goto => Some(tr!("stage.picker.open_here")),
			Browse::Insert => Some(tr!("stage.picker.current_directory")),
			Browse::MoveSession => Some(tr!("stage.picker.move_here")),
			Browse::Pick => None,
		};
		let mut rows: Vec<Row> = here
			.map(|here| Row {
				pick:  Pick::Here,
				group: Cow::Borrowed(""),
				icon:  Icon::Check.any(),
				dim:   String::new(),
				label: String::from(here),
				hits:  Vec::new(),
				sub:   display_path(dir),
				check: false,
				deck:  None,
			})
			.into_iter()
			.collect();
		if let Some((ask, exts)) = save {
			rows.extend(save_row(&p.host, ask, exts, dir, query));
		}
		if let Some(parent) = pathlink::parent(dir) {
			rows.push(Row {
				pick:  Pick::Up,
				group: Cow::Borrowed(""),
				icon:  Icon::Back.any(),
				dim:   String::new(),
				label: String::from(".."),
				hits:  Vec::new(),
				sub:   display_path(parent),
				check: false,
				deck:  None,
			});
		}
		rows.extend(
			p.children
				.iter()
				.filter(listed)
				.take(LIMIT)
				.map(|e| entry_row(e, Vec::new())),
		);
		return rows;
	}
	let pool = if dotted || p.walked.is_empty() {
		&p.children
	} else {
		&p.walked
	};
	let mut hits: Vec<(&Entry, Vec<usize>, f64)> = pool
		.iter()
		.filter(listed)
		.filter_map(|e| fuzzy(query, &e.rel).map(|m| (e, m.hits, m.score)))
		.collect();
	hits.sort_by(|a, b| {
		b.2.total_cmp(&a.2)
			.then(a.0.rel.len().cmp(&b.0.rel.len()))
			.then(a.0.rel.cmp(&b.0.rel))
	});
	hits
		.into_iter()
		.take(LIMIT)
		.map(|(e, hits, _)| entry_row(e, hits))
		.collect()
}

/// Whether a host path ask for `kind` lists `entry`: directories always,
/// files when they have one of its extensions (any file without them).
fn lists(kind: &PathKind, entry: &Entry) -> bool {
	let exts = match kind {
		PathKind::Open { exts } | PathKind::Save { exts, .. } => exts,
		PathKind::File => return true,
	};
	entry.dir || has_ext(entry.name(), exts)
}

/// Whether file `name` has one of `exts` (case-insensitive; empty or `*`:
/// any).
fn has_ext(name: &str, exts: &[String]) -> bool {
	if exts.is_empty() || exts.iter().any(|e| e == "*") {
		return true;
	}
	Path::new(name)
		.extension()
		.and_then(|e| e.to_str())
		.is_some_and(|ext| exts.iter().any(|e| e.eq_ignore_ascii_case(ext)))
}

/// The name a Save ask saves under for what was `typed`: trimmed, with the
/// first of `exts` appended when it has no extension; `None` for no name,
/// `.`, `..` or one holding a `/`.
fn save_name(typed: &str, exts: &[String]) -> Option<String> {
	let typed = typed.trim();
	if matches!(typed, "" | "." | "..") || typed.contains('/') {
		return None;
	}
	match exts.first().filter(|e| *e != "*") {
		Some(ext) if Path::new(typed).extension().is_none() => Some(format!("{typed}.{ext}")),
		_ => Some(typed.to_owned()),
	}
}

/// A Save ask's first row: Save under the typed name in `dir`, or Replace
/// once a save was asked over an existing file of that name; none without
/// a name. `host` (`host:` or empty) leads the folder it names.
fn save_row(host: &str, ask: &PathPick, exts: &[String], dir: &Path, typed: &str) -> Option<Row> {
	let name = save_name(typed, exts)?;
	let target = stencil_files::proto::join(dir, name.as_bytes());
	let replacing = ask.replace.as_ref() == Some(&target);
	let (label, sub) = if replacing {
		(
			tr!("stage.picker.replace", name = AsRef::<str>::as_ref(&name),),
			tr!(
				"stage.picker.it_already_exists_replaces_it",
				shortcut = super::keymap::chord_label("enter")
			),
		)
	} else {
		(
			tr!("stage.picker.save_file", name = &name,),
			tr!("stage.picker.save_location", host = host, path = display_path(dir),),
		)
	};
	Some(Row {
		pick: Pick::Save,
		group: Cow::Borrowed(""),
		icon: Icon::Check.any(),
		dim: String::new(),
		label,
		hits: Vec::new(),
		sub,
		check: false,
		deck: None,
	})
}

/// Places the Insert path card under the focused pane's cursor (kept on
/// screen); without a visible cursor it stays centered.
fn place_at_cursor(app: &mut Tern) {
	let cursor = app
		.ui
		.query_all(".tn-pane.on .tv-cursor")
		.ok()
		.and_then(|nodes| nodes.first().copied());
	let Some(cursor) = cursor else {
		return;
	};
	let r = app.ui.rect(cursor).raw();
	if r.w <= 0.0 && r.h <= 0.0 {
		return;
	}
	let size = app.ui.rect(app.picker.card).raw();
	let stencil_ui::gfx::Size { w: vw, h: vh } = app.ui.viewport;
	let left = r.x.min(vw - size.w - 12.0).max(12.0);
	let below = r.y + r.h + 6.0;
	let top = if below + size.h > vh - 12.0 {
		(r.y - size.h - 6.0).max(12.0)
	} else {
		below
	};
	place(app, left, top);
}

/// Places a plugin's question over pane `pane`: centered across it, a
/// little below its top, kept on screen. False when the pane isn't shown.
fn place_over(app: &mut Tern, pane: u64) -> bool {
	let Some(node) = app.stage.pane_root(pane) else {
		return false;
	};
	let r = app.ui.rect(node).raw();
	if r.w <= 0.0 || r.h <= 0.0 {
		return false;
	}
	let size = app.ui.rect(app.picker.card).raw();
	let stencil_ui::gfx::Size { w: vw, h: vh } = app.ui.viewport;
	let left = (r.x + (r.w - size.w) / 2.0)
		.min(vw - size.w - 12.0)
		.max(12.0);
	let top = (r.y + (r.h * 0.12).min(64.0))
		.min(vh - size.h - 12.0)
		.max(12.0);
	place(app, left, top);
	true
}

/// Puts the card's corner at `left`, `top` (window px). The card follows the
/// font size, so the corner is written over its zoom.
fn place(app: &mut Tern, left: f32, top: f32) {
	let card = app.picker.card;
	let zoom = app.ui.zoom_of(card);
	app.ui.set_style(
		card,
		InlineStyle::new()
			.with(P::Left, zoom.local(left))
			.with(P::Top, zoom.local(top))
			.with(P::Transform, Transform::default()),
	);
}

// ---------------------------------------------------------------- style

/// The rows of Change interface style: every layout, material and
/// density, the current ones checked.
fn style_rows(current: Style, query: &str) -> Vec<Row> {
	let layouts = Layout::ALL
		.into_iter()
		.map(|l| (StyleOption::Layout(l), tr!("stage.picker.layout_group"), l.label(), Icon::Layers));
	let materials = Material::ALL.into_iter().map(|m| {
		(StyleOption::Material(m), tr!("stage.picker.material_group"), m.label(), Icon::Sparkle)
	});
	let densities = Density::ALL.into_iter().map(|d| {
		(StyleOption::Density(d), tr!("stage.picker.density_group"), d.label(), Icon::Split)
	});
	layouts
		.chain(materials)
		.chain(densities)
		.filter_map(|(option, group, label, icon)| {
			let hits = fuzzy(query, label)?.hits;
			Some(Row {
				pick: Pick::Style(option),
				group,
				icon: icon.any(),
				dim: String::new(),
				label: label.to_owned(),
				hits,
				sub: style_detail(option).into_owned(),
				check: current.has(option),
				deck: None,
			})
		})
		.collect()
}

/// One line on what a style option looks like.
fn style_detail(option: StyleOption) -> std::borrow::Cow<'static, str> {
	match option {
		StyleOption::Layout(Layout::Rail) => tr!("stage.picker.rail_hint"),
		StyleOption::Layout(Layout::Float) => tr!("stage.picker.float_hint"),
		StyleOption::Layout(Layout::Tiles) => tr!("stage.picker.tiles_hint"),
		StyleOption::Layout(Layout::Studio) => tr!("stage.picker.studio_hint"),
		StyleOption::Layout(Layout::Dock) => tr!("stage.picker.dock_hint"),
		StyleOption::Material(Material::Glass) => tr!("stage.picker.glass_hint"),
		StyleOption::Material(Material::Clear) => tr!("stage.picker.clear_hint"),
		StyleOption::Material(Material::Solid) => tr!("stage.picker.solid_hint"),
		StyleOption::Density(Density::Islands) => tr!("stage.picker.islands_hint"),
		StyleOption::Density(Density::Compact) => tr!("stage.picker.compact_hint"),
	}
}

/// Applies `style` to the settings (unsaved) and re-renders.
fn apply(app: &mut Tern, style: Style) {
	let s = &mut app.session.settings;
	s.layout = style.layout;
	s.material = style.material;
	s.density = style.density;
	app.session.settings_changed();
	app.render();
}

// ------------------------------------------------------------- language

/// System default, then every locale registered by the app and its overlays.
pub(super) fn language_choices() -> Vec<SelectOption<LanguagePref>> {
	let locales = available_locales();
	let system = LanguagePref::Auto.resolve(&system_locales(), &locales);
	let name = system.native_name().unwrap_or_else(|| system.tag());
	let system = SelectOption::new(LanguagePref::Auto, tr!("language.system", name = name));
	std::iter::once(system)
		.chain(locales.into_iter().map(fixed_language_choice))
		.collect()
}

/// A fixed language named in its own language, with an English name and tag.
fn fixed_language_choice(locale: Locale) -> SelectOption<LanguagePref> {
	let tag = locale.tag();
	let name = locale.native_name().unwrap_or(tag).to_owned();
	let detail = locale
		.english_name()
		.map_or_else(|| tag.to_owned(), |english| format!("{english} · {tag}"));
	SelectOption::new(LanguagePref::Fixed(locale), name).detail(detail)
}

/// Matches both the native name and the trailing English name and tag.
fn language_rows(
	choices: &[SelectOption<LanguagePref>],
	current: &LanguagePref,
	query: &str,
) -> Vec<Row> {
	let mut rows: Vec<_> = choices
		.iter()
		.filter_map(|choice| {
			let hits = fuzzy(query, &choice.label).map(|m| m.hits);
			let sub = choice.detail.as_deref().unwrap_or_default();
			if hits.is_none() {
				fuzzy(query, sub)?;
			}
			Some(Row {
				pick:  Pick::Language(choice.value.clone()),
				group: Cow::Borrowed(""),
				icon:  if choice.value == LanguagePref::Auto {
					Icon::Laptop.any()
				} else {
					Icon::Globe.any()
				},
				dim:   String::new(),
				label: choice.label.clone(),
				hits:  hits.unwrap_or_default(),
				sub:   sub.to_owned(),
				check: &choice.value == current,
				deck:  None,
			})
		})
		.collect();
	// An exact name or tag beats a fuzzy match, including the resolved system
	// label.
	if let Some(index) = rows.iter().position(|row| match &row.pick {
		Pick::Language(LanguagePref::Fixed(locale)) => {
			locale.tag().eq_ignore_ascii_case(query)
				|| row.label.eq_ignore_ascii_case(query)
				|| locale
					.english_name()
					.is_some_and(|name| name.eq_ignore_ascii_case(query))
		},
		_ => false,
	}) {
		rows[..=index].rotate_right(1);
	}
	rows
}

// -------------------------------------------------------------- listing

/// The rows for the mode and query.
fn rows(app: &Tern, query: &str) -> Vec<Row> {
	let p = &app.picker;
	match &p.mode {
		None => Vec::new(),
		Some(Mode::Style(before)) => style_rows(*before, query),
		Some(Mode::Language(choices)) => {
			language_rows(choices, &app.session.settings.language, query)
		},
		Some(Mode::Browse { kind, dir, .. }) => browse_rows(p, *kind, dir, query),
		Some(Mode::MoveTo(pane)) => move_rows(app, *pane, query),
		Some(Mode::MoveToSession(pane)) => session_rows(app, *pane, query),
		Some(Mode::MoveToWindow(_)) => window_rows(app, query),
		#[cfg(native)]
		Some(Mode::HostWindows(host)) => host_window_rows(app, *host, query),
		Some(Mode::PipOver(pane)) => owner_rows(app, *pane, query),
		Some(Mode::SendTo(_)) => agent_rows(app, query),
		Some(Mode::Snippets(_, defs)) => snippet_rows(defs, query),
		Some(Mode::Items(items)) => item_rows(items, query),
		Some(Mode::Text) => Vec::new(),
	}
}

/// The rows of a plugin's items matching `query`, in the plugin's order.
fn item_rows(items: &[Item], query: &str) -> Vec<Row> {
	items
		.iter()
		.enumerate()
		.filter_map(|(i, item)| {
			let hits = fuzzy(query, &item.label)?.hits;
			Some(Row {
				pick: Pick::Item(i),
				group: Cow::Owned(item.group.clone()),
				icon: item.icon.any(),
				dim: String::new(),
				label: item.label.clone(),
				hits,
				sub: item.detail.clone(),
				check: item.current,
				deck: None,
			})
		})
		.take(LIMIT)
		.collect()
}

/// The rows of Insert snippet… matching `query` by prefix or name.
fn snippet_rows(defs: &[stencil_code::SnippetDef], query: &str) -> Vec<Row> {
	defs
		.iter()
		.enumerate()
		.filter_map(|(i, def)| {
			let title = format!("{}  {}", def.prefix, def.name);
			let hits = fuzzy(query, &title)?.hits;
			Some(Row {
				pick: Pick::Snippet(i),
				group: Cow::Borrowed(""),
				icon: Icon::FileCode.any(),
				dim: String::new(),
				label: title,
				hits,
				sub: def.description.clone(),
				check: false,
				deck: None,
			})
		})
		.take(LIMIT)
		.collect()
}

/// The rows of Picture in picture over…: every split block of every tab on
/// pane `pane`'s host but itself, its own tab's first.
fn owner_rows(app: &Tern, pane: u64, query: &str) -> Vec<Row> {
	let s = &app.session;
	let host = crate::session::hosts::host_of(pane);
	let own = s.tabs.iter().position(|t| t.holds(pane));
	let mut order: Vec<usize> = (0..s.tabs.len()).collect();
	order.sort_by_key(|&i| Some(i) != own);
	let mut out = Vec::new();
	for i in order {
		let tab = &s.tabs[i];
		if crate::session::hosts::host_of(tab.id) != host {
			continue;
		}
		let title = s.tab_title(tab);
		// Nothing floats over a block that has its tab to itself.
		let owners = tab
			.root
			.leaves()
			.into_iter()
			.filter(|&id| id != pane && !s.indivisible(id));
		for id in owners {
			let Some(p) = s.pane(id) else {
				continue;
			};
			let label = p.label();
			let Some(m) = fuzzy(query, &label) else {
				continue;
			};
			let icon = p.icon();
			out.push(Row {
				pick: Pick::Block(id),
				group: Cow::Borrowed(if Some(i) == own {
					"This tab"
				} else {
					"Other tabs"
				}),
				icon,
				dim: String::new(),
				label,
				hits: m.hits,
				sub: title.clone(),
				check: s.pip(pane).is_some_and(|x| x.owner == id),
				deck: None,
			});
		}
	}
	out
}

/// The rows of Send selection to agent: the session's agent blocks, the
/// one focused most recently first (under Used last), each with where it
/// runs.
fn agent_rows(app: &Tern, query: &str) -> Vec<Row> {
	let s = &app.session;
	super::file::send::targets(app)
		.into_iter()
		.enumerate()
		.filter_map(|(i, id)| {
			let pane = s.pane(id)?;
			let label = pane.label();
			let hits = fuzzy(query, &label)?.hits;
			let sub = s.place(pane).label;
			Some(Row {
				pick: Pick::Block(id),
				group: if i == 0 {
					tr!("stage.picker.used_last")
				} else {
					tr!("stage.picker.other_agents")
				},
				icon: pane.icon(),
				dim: String::new(),
				label,
				hits,
				sub,
				check: false,
				deck: None,
			})
		})
		.collect()
}

/// The rows of Move pane to tab: the current session's other tabs, a new
/// tab, then the other sessions' tabs on the pane's host, each labeled
/// `Session › tab` (a pane cannot move to another host).
fn move_rows(app: &Tern, pane: u64, query: &str) -> Vec<Row> {
	let s = &app.session;
	let row = |i: usize, group: &'static str, dim: String| {
		let tab = &s.tabs[i];
		// A block that has its tab to itself takes none in; a Workplane
		// takes a terminal block onto its plane.
		let leaf = tab.focused_leaf();
		if s.indivisible(leaf) && !(s.workplane_of(leaf).is_some() && s.can_lie(pane)) {
			return None;
		}
		let deck = deck::Deck::of(s, tab);
		let label = deck.beside(s.tab_title(tab));
		let hits = fuzzy(query, &format!("{dim}{label}"))?.hits;
		let sub = s.pane(tab.focus).map_or_default(|p| s.place(p).label);
		Some(Row {
			pick: Pick::Tab(i),
			group: Cow::Borrowed(group),
			icon: Icon::Terminal.any(),
			dim,
			label,
			hits,
			sub,
			check: false,
			deck: Some(deck),
		})
	};
	let mut out: Vec<Row> = s
		.space_tabs(s.space)
		.into_iter()
		.filter(|&i| !s.tabs[i].root.contains(pane))
		.filter_map(|i| row(i, "Tabs", String::new()))
		.collect();
	let alone = s.tab().is_some_and(|t| t.root.leaves().len() < 2);
	if !alone && let Some(m) = fuzzy(query, &tr!("stage.picker.new_tab_2")) {
		out.push(Row {
			pick:  Pick::NewTab,
			group: tr!("stage.picker.tabs"),
			icon:  Icon::Plus.any(),
			dim:   String::new(),
			label: tr!("stage.picker.new_tab_2").into_owned(),
			hits:  m.hits,
			sub:   tr!("stage.picker.break_the_pane_out").into_owned(),
			check: false,
			deck:  None,
		});
	}
	for space in other_spaces(app, pane) {
		let dim = format!("{} › ", space.name);
		out.extend(
			s.space_tabs(space.id)
				.into_iter()
				.filter_map(|i| row(i, "Other sessions", dim.clone())),
		);
	}
	out
}

/// The rows of Move pane to session: the other sessions on the pane's
/// host.
fn session_rows(app: &Tern, pane: u64, query: &str) -> Vec<Row> {
	let s = &app.session;
	other_spaces(app, pane)
		.into_iter()
		.filter_map(|space| {
			let hits = fuzzy(query, &space.name)?.hits;
			let tabs = s.space_tabs(space.id).len();
			Some(Row {
				pick: Pick::Space(space.id),
				group: tr!("stage.picker.sessions"),
				icon: Icon::Layers.any(),
				dim: String::new(),
				label: space.name.clone(),
				hits,
				sub: format!("{tabs} tab{}", if tabs == 1 { "" } else { "s" }),
				check: false,
				deck: None,
			})
		})
		.collect()
}

/// A row choosing a window: its name (`Window 2`), matched by `query`
/// against the name and then `sub` (unmarked).
fn window_row(
	pick: Pick,
	group: Cow<'static, str>,
	label: String,
	sub: String,
	query: &str,
) -> Option<Row> {
	let hits = fuzzy(query, &label).map(|m| m.hits);
	if hits.is_none() {
		fuzzy(query, &sub)?;
	}
	Some(Row {
		pick,
		group,
		icon: Icon::Monitor.any(),
		dim: String::new(),
		label,
		hits: hits.unwrap_or_default(),
		sub,
		check: false,
		deck: None,
	})
}

/// The rows of Move pane to window…: the process's other windows, each
/// with its title, then a new window when this one can open one.
fn window_rows(app: &Tern, query: &str) -> Vec<Row> {
	let mut out: Vec<Row> = windows::others(app)
		.into_iter()
		.filter_map(|other| {
			let pick = Pick::OpenWindow(other.slot);
			let name = windows::name(&other.key);
			window_row(pick, tr!("stage.picker.windows"), name, other.title, query)
		})
		.collect();
	if windows::can_open(app)
		&& let Some(m) = fuzzy(query, &tr!("stage.picker.new_window"))
	{
		out.push(Row {
			pick:  Pick::NewWindow,
			group: tr!("stage.picker.windows"),
			icon:  Icon::Plus.any(),
			dim:   String::new(),
			label: tr!("stage.picker.new_window").into_owned(),
			hits:  m.hits,
			sub:   tr!("stage.picker.a_window_of_its_own").into_owned(),
			check: false,
			deck:  None,
		});
	}
	out
}

/// The rows of Switch host window…: host `host`'s windows as its daemon
/// last listed them, the first window first (the ones a window shows, then
/// those whose sessions run with no window open), each with its panes; the
/// one this window shows is checked. Nothing until the first list arrives.
#[cfg(native)]
fn host_window_rows(app: &Tern, host: HostId, query: &str) -> Vec<Row> {
	let Some(summary) = app.picker.windows.as_ref().and_then(|w| w.summary.as_ref()) else {
		return Vec::new();
	};
	let shown = app.session.host_window(host);
	let mut keys: Vec<(&str, bool)> = summary
		.attached
		.iter()
		.map(|key| (key.as_str(), true))
		.chain(summary.kept.iter().map(|key| (key.as_str(), false)))
		.filter(|(key, _)| *key != crate::daemon::QUICK_WINDOW)
		.collect();
	// Keys count from 2 after the empty one: shorter is lower.
	keys.sort_by_key(|&(key, _)| (key.len(), key));
	keys.dedup_by_key(|(key, _)| *key);
	keys
		.into_iter()
		.filter_map(|(key, open)| {
			let panes: Vec<&str> = summary
				.panes
				.iter()
				.filter(|p| p.window == key)
				.map(|p| p.label.as_str())
				.collect();
			let mut sub = vec![tr!("stage.picker.pane_count", count = panes.len())];
			let mut named: Vec<&str> = Vec::new();
			for label in panes.into_iter().filter(|l| !l.is_empty()) {
				if !named.contains(&label) && named.len() < 3 {
					named.push(label);
				}
			}
			if !named.is_empty() {
				sub.push(named.join(", "));
			}
			sub.push(if open {
				tr!("stage.picker.window_open").into_owned()
			} else {
				tr!("stage.picker.no_window_open").into_owned()
			});
			let pick = Pick::HostWindow(key.to_owned());
			let mut row = window_row(
				pick,
				tr!("stage.picker.windows"),
				windows::name(key),
				sub.join(" · "),
				query,
			)?;
			row.check = key == shown;
			Some(row)
		})
		.collect()
}

/// The sessions besides the current one on pane `pane`'s host, in
/// switcher order.
fn other_spaces(app: &Tern, pane: u64) -> Vec<&crate::session::Space> {
	let s = &app.session;
	let mut out: Vec<_> = s
		.host_spaces(crate::session::hosts::host_of(pane))
		.into_iter()
		.filter(|space| space.id != s.space)
		.collect();
	out.sort_by_key(|space| s.switcher_rank(space.id));
	out
}

/// Rebuilds the list.
#[derive(Clone, Copy, Default)]
struct PickerKeyState {
	browsing:     bool,
	is_text:      bool,
	windows_tree: bool,
	listbox:      Option<ListboxHandle>,
}

fn render(app: &mut Tern) {
	let _span = tracing::trace_span!("picker_render").entered();
	let key_state = PickerKeyState {
		browsing:     matches!(app.picker.mode, Some(Mode::Browse { .. })),
		is_text:      matches!(app.picker.mode, Some(Mode::Text)),
		windows_tree: matches!(&app.picker.mode, Some(Mode::Browse { dir, .. }) if windows_tree(&app.picker.source, dir)),
		listbox:      app.picker.listbox,
	};
	app.ui.set_state(app.picker.input(), key_state);
	let rows = rows(app, app.ui.input_value(app.picker.input()).trim());
	let options = rows
		.iter()
		.map(|row| ListboxRow {
			group: row.group.to_string(),
			label: row.label.clone(),
			score: Some(0.0),
			marks: Some(if row.dim.is_empty() {
				row.hits.clone()
			} else {
				let split = row.dim.chars().count();
				row.hits
					.iter()
					.filter_map(|h| h.checked_sub(split))
					.collect()
			}),
			key: pick_key(&row.pick).or_else(|| {
				(!row.dim.is_empty()).then(|| stencil_hash::hash((&row.group, &row.dim, &row.label)))
			}),
			revision: super::palette::stamp(&(
				row.icon, &row.deck, row.check, &row.sub, &row.dim, &row.hits,
			)),
			..ListboxRow::default()
		})
		.collect();
	{
		let mut content = app.picker.content.borrow_mut();
		content.rows = rows;
		content.walking = app.picker.walking;
		content.text = matches!(app.picker.mode, Some(Mode::Text));
	}
	if let Some(listbox) = app.picker.listbox {
		listbox.set_rows(&mut app.ui, options, "");
		if let Some(index) = listbox.selected(&app.ui) {
			listbox.select(&mut app.ui, Some(index), ListboxReveal::Nearest);
		}
	}
}

/// The identity of a row whose label may repeat or change (tabs, blocks,
/// windows and plugin items share titles); `None` lets the list key it by
/// its group and label (paths, styles, languages).
fn pick_key(pick: &Pick) -> Option<u64> {
	let id = match pick {
		Pick::Tab(i) => (1u8, *i as u64),
		Pick::Space(id) => (2, *id),
		Pick::Block(id) => (3, *id),
		Pick::Item(i) => (4, *i as u64),
		Pick::Snippet(i) => (5, *i as u64),
		Pick::OpenWindow(slot) => (6, *slot),
		#[cfg(native)]
		Pick::HostWindow(key) => return Some(stencil_hash::hash((7u8, key))),
		_ => return None,
	};
	Some(stencil_hash::hash(id))
}

/// Fills the listbox's option slot with the picker's path and deck content.
fn fill_row(ui: &mut Document, root: NodeId, row: &Row) {
	let children = ui.children(root);
	let (Some(&ic), Some(&label)) = (children.first(), children.get(1)) else {
		return;
	};
	ui.remove_attr(ic, "hidden");
	match &row.deck {
		Some(d) => {
			ui.add_class(ic, "deck");
			let stack = deck::mount(ui, ic, d, None);
			ui.attach_component_sheets(stack, "tn-deck", &[PICKER]);
		},
		None => {
			stencil_kit::decorative_icon(ui, row.icon, ic);
		},
	}
	ui.toggle_class(label, "path", matches!(row.pick, Pick::Entry(_)));
	if !row.dim.is_empty() {
		let before = ui.children(label).first().copied();
		let dim = ui!(retain ui, label => <span class="dim"/>);
		patch_hits(ui, dim, &row.dim, &row.hits, 0);
		ui.insert_before(label, dim, before);
	}
	if !row.sub.is_empty() {
		ui!(retain ui, label => <span class="ck-sub">{row.sub.as_str()}</span>);
	}
	if row.check {
		ui!(retain ui, root =>
			<span class="tn-pk-check" aria-label={tr!("stage.picker.current")}><i:check/></span>
		);
	}
}

/// Patch contiguous marked and plain runs in a label slot. `offset` is the
/// first character's index in the full name when a path has a dim parent.
pub(super) fn patch_hits(
	ui: &mut Document,
	slot: NodeId,
	text: &str,
	hits: &[usize],
	offset: usize,
) {
	let mut chars = text.char_indices().enumerate().peekable();
	let runs = std::iter::from_fn(|| {
		let (index, (start, _)) = chars.next()?;
		let marked = hits.contains(&(offset + index));
		while chars
			.next_if(|(i, _)| hits.contains(&(offset + i)) == marked)
			.is_some()
		{}
		let end = chars.peek().map_or(text.len(), |(_, (at, _))| *at);
		Some((slot, (start, marked), &text[start..end]))
	});
	ui.reconcile_children(
		slot,
		runs,
		|doc, parent, &(_, marked), run| {
			if marked {
				let mark = doc.create(Tag::Mark);
				doc.append_text(mark, run);
				doc.append(parent, mark);
				mark
			} else {
				doc.append_text(parent, run)
			}
		},
		|doc, node, _, run| doc.set_text(node, run),
	);
}

/// Moves the highlight to the selected row; a style option previews.
fn select(app: &mut Tern, sel: usize) {
	let preview = {
		let content = app.picker.content.borrow();
		let (Some(Mode::Style(before)), Some(Row { pick: Pick::Style(option), .. })) =
			(&app.picker.mode, content.rows.get(sel))
		else {
			return;
		};
		before.with(*option)
	};
	apply(app, preview);
}

/// Runs row `i` (`split`: ⌘↵, Go to directory opens a split).
fn choose(app: &mut Tern, i: usize, split: bool) {
	let pick = app
		.picker
		.content
		.borrow()
		.rows
		.get(i)
		.map(|row| row.pick.clone());
	let (Some(pick), Some(mode)) = (pick, app.picker.mode.clone()) else {
		return;
	};
	match (mode, pick) {
		(Mode::Style(before), Pick::Style(option)) => {
			apply(app, before.with(option));
			app.session.save_settings();
			close(app);
		},
		(Mode::Language(_), Pick::Language(pref)) => {
			close(app);
			app.set_language(pref);
		},
		(Mode::Browse { .. }, Pick::Up) => up(app),
		(Mode::Browse { kind: Browse::Pick, dir, .. }, pick) => choose_path(app, &dir, pick),
		(Mode::Browse { kind, dir, origin, pane }, pick) => {
			let (target, folder) = match &pick {
				Pick::Entry(e) if e.dir => (e.under(&dir), e.under(&dir)),
				Pick::Entry(e) => {
					let file = e.under(&dir);
					let folder = pathlink::parent(&file).map_or_else(|| dir.clone(), Path::to_path_buf);
					(file, folder)
				},
				_ => (dir.clone(), dir),
			};
			dismiss(app);
			match kind {
				Browse::Goto => open_dir(app, folder, split),
				Browse::Insert => insert(app, pane, &origin, target),
				Browse::MoveSession => move_session(app, pane, &folder),
				// Answered by `choose_path`.
				Browse::Pick => {},
			}
			app.render();
			super::stage::focus_grid(app);
		},
		(Mode::MoveTo(pane), Pick::Tab(index)) => {
			dismiss(app);
			if app.session.move_pane_to_tab(pane, index) {
				app.session.focus(pane);
			}
			app.render();
			super::stage::focus_grid(app);
		},
		(Mode::MoveTo(pane), Pick::NewTab) => {
			dismiss(app);
			if app.session.move_pane_to_new_tab(pane) {
				app.session.focus(pane);
			}
			app.render();
			super::stage::focus_grid(app);
		},
		(Mode::MoveToSession(pane), Pick::Space(space)) => {
			close(app);
			if app.session.move_pane_to_space(pane, space) {
				app.session.focus(pane);
			}
			app.render();
		},
		(Mode::MoveToWindow(moving), Pick::OpenWindow(slot)) => {
			dismiss(app);
			windows::move_to(app, moving, Target::Open(slot));
			app.render();
			super::stage::focus_grid(app);
		},
		(Mode::MoveToWindow(moving), Pick::NewWindow) => {
			dismiss(app);
			windows::move_to(app, moving, Target::New);
			app.render();
			super::stage::focus_grid(app);
		},
		#[cfg(native)]
		(Mode::HostWindows(host), Pick::HostWindow(key)) => {
			dismiss(app);
			app.session.show_host_window(host, key);
			app.render();
			super::stage::focus_grid(app);
		},
		(Mode::Items(_), Pick::Item(i)) => answer(app, Answer::Item(i)),
		(Mode::SendTo(parcel), Pick::Block(agent)) => {
			dismiss(app);
			super::file::send::deliver(app, agent, &parcel);
		},
		(Mode::Snippets(block_id, defs), Pick::Snippet(i)) => {
			let body = defs.get(i).map(|d| d.body.clone());
			dismiss(app);
			if let Some(body) = body {
				super::file::insert_snippet(app, block_id, &body);
			}
		},
		(Mode::PipOver(pane), Pick::Block(owner)) => {
			close(app);
			let corner = app
				.session
				.pip(pane)
				.map_or(crate::layout::Corner::BottomRight, |p| p.corner);
			if app
				.session
				.move_pane(pane, owner, crate::layout::Place::Float(corner))
			{
				app.session.focus(owner);
				app.render();
			}
		},
		_ => {},
	}
}

/// Runs row `pick` of a host path ask browsing `dir`: a directory opens;
/// Open answers a file; Save takes a file's name to replace it, and saves
/// under the typed name, asking first (a second ↵) when that names an
/// existing file. A directory's name opens it.
fn choose_path(app: &mut Tern, dir: &Path, pick: Pick) {
	let input = app.picker.input();
	let Some(ask) = &mut app.picker.asked else {
		return;
	};
	let exts = match &ask.kind {
		PathKind::Save { exts, .. } => Some(exts.clone()),
		PathKind::Open { .. } | PathKind::File => None,
	};
	match (pick, exts) {
		(Pick::Entry(e), _) if e.dir => enter_dir(app, Some(e.under(dir))),
		(Pick::Entry(e), None) => answer_path(app, e.under(dir)),
		(Pick::Entry(e), Some(_)) => {
			ask.replace = Some(e.under(dir));
			app.ui.set_input_value(input, e.name());
			clear_selection(app);
			render(app);
		},
		(Pick::Save, Some(exts)) => {
			// The listing names what exists; a save waits for it.
			if app.picker.listing.is_some() {
				return;
			}
			let typed = app.ui.input_value(input);
			let Some(name) = save_name(typed, &exts) else {
				return;
			};
			let target = stencil_files::proto::join(dir, name.as_bytes());
			match app.picker.children.iter().find(|e| e.rel == name) {
				Some(e) if e.dir => {
					if let Some(proposed) = saving_name(&app.picker).map(str::to_owned) {
						app.ui.set_input_value(input, &proposed);
					}
					enter_dir(app, Some(target));
				},
				Some(_) if ask.replace.as_ref() != Some(&target) => {
					ask.replace = Some(target);
					render(app);
				},
				_ => answer_path(app, target),
			}
		},
		_ => {},
	}
}

/// Opens a tab (or with `split` a split) whose shell starts in `dir`, on
/// the focused pane's host.
fn open_dir(app: &mut Tern, dir: PathBuf, split: bool) {
	if split {
		app.session.split_in(Axis::Row, dir);
	} else {
		app.session.new_tab_in(dir);
	}
	app.render();
}

/// Types `target` into pane `pane` at its cursor as
/// [`browse::insert_text`] words it for `origin`, and focuses the pane.
fn insert(app: &mut Tern, pane: u64, origin: &Path, target: PathBuf) {
	let text = browse::insert_text(origin, &[target]);
	if app.session.focus_id() != Some(pane) {
		app.session.focus(pane);
	}
	app.paste_into(pane, &text, Vec::new());
	app.render();
}

/// Moves pane `pane`'s agent session to `dir` (omp's `/move` or an agent chat's
/// `session.move`); wakes a sleeping pane and queues the move for it.
fn move_session(app: &mut Tern, pane: u64, dir: &Path) {
	let dir = dir.to_string_lossy();
	let deferred = {
		let Tern { session, stage, .. } = app;
		session
			.pane_mut(pane)
			.and_then(|p| p.term.as_mut())
			.zip(stage.surfaces_only_mut(pane))
			.is_some_and(|(term, views)| views.move_session(term, &dir))
	};
	if deferred {
		app.session
			.wake_with(pane, crate::session::WakeInput::Move(dir.into_owned()));
	}
}

/// The field's keys: ↑/↓ (⌃P/⌃N) move, ⇞/⇟ page, Home/End (empty query)
/// go to the ends, ↵ chooses (⌘↵ splits), Esc cancels (focus goes back
/// where it was); in the browser ⇥ descends, `/` too ([`slash`]: on an
/// empty query it goes to the root; `\` in a Windows tree), ⌫ on an empty
/// query goes up and `~` goes home; elsewhere ⇥ stays in the picker.
fn keydown(doc: &mut Document, ev: &mut Event) {
	let state = doc
		.state::<PickerKeyState>(ev.current)
		.copied()
		.unwrap_or_default();
	let empty = doc.input_value(ev.current).is_empty();
	let query = if empty {
		stencil_kit::ListboxQuery::Empty
	} else {
		stencil_kit::ListboxQuery::NonEmpty
	};
	if !state.is_text
		&& let Some(listbox) = state.listbox
		&& listbox.key(doc, ev, query)
	{
		ev.prevent();
		ev.stop();
		return;
	}
	let primary = ev.mods.primary;
	match ev.key {
		Some(Key::Down) => crate::view::defer(doc, |app| step(app, 1)),
		Some(Key::Char('n')) if super::palette::ctrl_key(ev) => {
			crate::view::defer(doc, |app| step(app, 1));
		},
		Some(Key::Up) => crate::view::defer(doc, |app| step(app, -1)),
		Some(Key::Char('p')) if super::palette::ctrl_key(ev) => {
			crate::view::defer(doc, |app| step(app, -1));
		},
		Some(Key::Enter) => crate::view::defer(doc, move |app| choose_selected(app, primary)),
		Some(Key::Escape) => {
			if !stencil_kit::dismiss_top_layer(doc) {
				crate::view::defer(doc, cancel);
			}
		},
		Some(Key::Char('/')) if state.browsing => {
			crate::view::defer(doc, |app| {
				slash(app);
			});
		},
		Some(Key::Char('\\')) if state.windows_tree => {
			crate::view::defer(doc, |app| {
				slash(app);
			});
		},
		Some(Key::Tab) if state.browsing => {
			crate::view::defer(doc, |app| {
				descend(app);
			});
		},
		Some(Key::Backspace) if state.browsing && empty => {
			crate::view::defer(doc, |app| {
				up(app);
			});
		},
		Some(Key::Char('~')) if state.browsing && empty => {
			crate::view::defer(doc, |app| {
				enter_dir(app, Some(app.picker.source.home()));
				app.picker.owed = true;
			});
		},
		_ => return,
	}
	ev.prevent();
	ev.stop();
}

#[cfg(test)]
mod tests {
	use std::path::{Path, PathBuf};

	use stencil_i18n::{LanguagePref, Locale};
	use stencil_kit::SelectOption;

	use super::{
		Browse, Entry, PathKind, PathPick, Pick, Picker, absolute, browse_rows,
		fixed_language_choice, glass_alpha, language_rows, path_line, save_name, set_opaque_surface,
		sync_style, tree_root,
	};

	#[cfg(native)]
	#[test]
	fn opaque_surface_keeps_glass_off_across_material_changes() {
		let dir = tempfile::tempdir().unwrap();
		let mut app = crate::view::Tern::new(crate::session::Session::new(
			crate::settings::Settings::default(),
			dir.path().to_owned(),
			true,
		));
		let html = app.ui.root();
		stencil_kit::set_glass(&mut app.ui);
		app.session.settings.material = crate::settings::Material::Glass;
		sync_style(&mut app);
		assert!(app.ui.has_class(html, "glass"));

		set_opaque_surface(&mut app);
		assert!(!app.ui.has_class(html, "glass"));

		app.session.settings.material = crate::settings::Material::Clear;
		sync_style(&mut app);
		assert!(!app.ui.has_class(html, "glass"));
	}

	#[test]
	fn absolute_queries_go_to_their_directory_and_keep_the_name() {
		let at = |query, dir, windows| absolute(query, Path::new(dir), windows);
		let to = |dir: &str, name| Some((PathBuf::from(dir), name));
		assert_eq!(at("/", "/work/pi", false), to("/", ""));
		assert_eq!(at("/usr/lo", "/work/pi", false), to("/usr", "lo"));
		assert_eq!(at("/usr//local/", "/work/pi", false), to("/usr/local", ""));
		assert_eq!(at("src/view", "/work/pi", false), None);
		assert_eq!(at(r"\usr", "/work/pi", false), None, "`\\` names a file off Windows");
		assert_eq!(at("C:/Users", "/work/pi", false), None, "drives are Windows'");
		assert_eq!(at("c:/Users/ca", r"D:\work", true), to(r"C:\Users", "ca"));
		assert_eq!(at(r"D:\", r"C:\work", true), to(r"D:\", ""));
		assert_eq!(at("C:", r"D:\work", true), None, "a drive waits for its separator");
		assert_eq!(at(r"\Windows\Sys", r"D:\work", true), to(r"D:\Windows", "Sys"));
		assert_eq!(at(r"\\server\share", r"D:\work", true), None);
	}

	#[test]
	fn the_root_is_the_drive_on_windows_and_slash_elsewhere() {
		assert_eq!(tree_root(Path::new("/work/pi"), false), "/");
		assert_eq!(tree_root(Path::new("~"), false), "/", "a remote home not resolved yet");
		assert_eq!(tree_root(Path::new(r"c:\Users\can"), true), r"C:\");
		assert_eq!(tree_root(Path::new(r"\\?\D:\work"), true), r"D:\");
	}

	#[test]
	fn language_rows_match_native_and_english_names_and_prioritize_tags() {
		let german = Locale::parse("de").unwrap();
		let french = Locale::parse("fr").unwrap();
		let current = LanguagePref::Fixed(german.clone());
		let choices = [
			SelectOption::new(LanguagePref::Auto, "System default (English)"),
			fixed_language_choice(german),
			fixed_language_choice(Locale::EN),
			fixed_language_choice(french.clone()),
		];
		for query in ["Deutsch", "German", "de"] {
			let rows = language_rows(&choices, &current, query);
			assert_eq!(rows[0].pick, Pick::Language(current.clone()));
			assert!(rows[0].check);
		}
		for query in ["English", "en"] {
			let rows = language_rows(&choices, &current, query);
			assert_eq!(rows[0].pick, Pick::Language(LanguagePref::Fixed(Locale::EN)));
		}
		let rows = language_rows(&choices, &current, "fr");
		assert_eq!(rows[0].pick, Pick::Language(LanguagePref::Fixed(french)));
	}

	/// Move chat to another folder names the folder as its host spells it:
	/// a chat on Linux moved from a Windows window, one on Windows moved
	/// from a Mac.
	#[cfg(native)]
	#[test]
	fn a_chat_moves_to_the_folder_as_its_host_spells_it() {
		use super::super::stage::tests::{Asleep, asleep};
		use crate::session::WakeInput;

		let moved = |dir: &str, picks: &[Pick]| {
			let Asleep { mut app, pane, client, .. } = asleep();
			app.session.pane_mut(pane).unwrap().dir.path = PathBuf::from(dir);
			super::open_browse(&mut app, Browse::MoveSession);
			app.picker.source = super::Source::Remote(client);
			for pick in picks {
				if let Pick::Entry(entry) = pick {
					app.picker.children = vec![entry.clone()];
					super::render(&mut app);
				}
				let row = app
					.picker
					.content
					.borrow()
					.rows
					.iter()
					.position(|row| row.pick == *pick)
					.expect("the picked row");
				super::choose(&mut app, row, false);
			}
			match app
				.session
				.pane_mut(pane)
				.unwrap()
				.wake_queue()
				.take()
				.as_slice()
			{
				[WakeInput::Move(dir)] => dir.clone(),
				_ => panic!("expected one queued move"),
			}
		};
		let folder = |rel: &str| Pick::Entry(Entry { rel: rel.to_owned(), dir: true });

		let posix = "/home/kelvin/workspace";
		assert_eq!(moved(posix, &[Pick::Here]), posix);
		assert_eq!(moved(posix, &[folder("focal")]), "/home/kelvin/workspace/focal");
		assert_eq!(moved(posix, &[folder("C:")]), "/home/kelvin/workspace/C:");
		assert_eq!(moved(posix, &[Pick::Up, Pick::Here]), "/home/kelvin");

		let windows = r"C:\Users\kelvin";
		assert_eq!(moved(windows, &[Pick::Here]), windows);
		assert_eq!(
			moved(windows, &[folder("focal")]),
			format!("{windows}{}focal", std::path::MAIN_SEPARATOR)
		);
		assert_eq!(moved(windows, &[Pick::Up, Pick::Here]), r"C:\Users");
		assert_eq!(moved(windows, &[Pick::Up, Pick::Up, Pick::Here]), r"C:\");
	}

	/// A picker answering a host path ask of `kind`, browsing `children`
	/// on host `devbox`.
	fn picking(kind: PathKind, children: &[(&str, bool)]) -> Picker {
		Picker {
			children: children
				.iter()
				.map(|&(rel, dir)| Entry { rel: rel.to_owned(), dir })
				.collect(),
			host: String::from("devbox:"),
			asked: Some(PathPick {
				kind,
				host: 1,
				reply: Box::new(|_: &mut super::super::Tern, _| {}),
				replace: None,
			}),
			..Picker::default()
		}
	}

	/// The rows' labels for `query` in `dir`.
	fn labels(p: &Picker, dir: &str, query: &str) -> Vec<String> {
		browse_rows(p, Browse::Pick, Path::new(dir), query)
			.into_iter()
			.map(|r| format!("{}{}", r.dim, r.label))
			.collect()
	}

	#[test]
	fn open_lists_folders_and_the_asked_extensions() {
		let kind = PathKind::Open { exts: vec![String::from("ipynb")] };
		let children = [("sub", true), ("a.ipynb", false), ("b.py", false), ("C.IPYNB", false)];
		let p = picking(kind, &children);
		assert_eq!(labels(&p, "/srv/nb", ""), ["..", "sub/", "a.ipynb", "C.IPYNB"]);
		assert!(labels(&p, "/srv/nb", "b").iter().all(|l| l != "b.py"));
		let any = picking(PathKind::File, &children);
		assert_eq!(labels(&any, "/srv/nb", "").len(), 5);
	}

	#[test]
	fn save_takes_the_typed_name() {
		let exts = vec![String::from("ipynb")];
		assert_eq!(save_name(" report ", &exts).as_deref(), Some("report.ipynb"));
		assert_eq!(save_name("data.json", &exts).as_deref(), Some("data.json"));
		assert_eq!(save_name("", &exts), None);
		assert_eq!(save_name("a/b", &exts), None);
		let kind = PathKind::Save { name: String::from("old.ipynb"), exts };
		let mut p = picking(kind, &[("report.ipynb", false), ("notes.txt", false)]);
		let rows = browse_rows(&p, Browse::Pick, Path::new("/srv/nb"), "report");
		assert_eq!(rows[0].pick, Pick::Save);
		assert_eq!(rows[0].label, "Save “report.ipynb”");
		assert_eq!(labels(&p, "/srv/nb", "report")[1..], ["..", "report.ipynb"]);
		if let Some(ask) = &mut p.asked {
			ask.replace = Some(PathBuf::from("/srv/nb/report.ipynb"));
		}
		assert_eq!(labels(&p, "/srv/nb", "report")[0], "Replace “report.ipynb”");
		assert!(
			labels(&p, "/srv/nb", "")
				.iter()
				.all(|l| !l.starts_with("Save"))
		);
	}

	#[test]
	fn the_host_leads_the_path() {
		let (parent, name, title) = path_line("devbox:", Path::new("/srv/data"));
		assert_eq!((parent.as_str(), name.as_str()), ("devbox:/srv/", "data"));
		assert_eq!(title, "devbox:/srv/data");
		let kind = PathKind::Save { name: String::from("x.ipynb"), exts: Vec::new() };
		let p = picking(kind, &[]);
		let rows = browse_rows(&p, Browse::Pick, Path::new("/srv/data"), "x.ipynb");
		assert_eq!(rows[0].sub, "in devbox:/srv/data");
	}

	/// Rounded to the three decimals the CSS gets.
	fn at(opacity: u8, dark: bool) -> (String, String) {
		let (panel, page) = glass_alpha(opacity, dark, 0.25);
		(format!("{panel:.3}"), format!("{page:.3}"))
	}

	/// Every step of the slider changes the page, down to its floor.
	#[test]
	fn default_keeps_the_look_and_full_opacity_is_opaque() {
		let s = |a: &str, b: &str| (a.to_owned(), b.to_owned());
		assert_eq!(at(60, true), s("0.600", "0.380"));
		assert_eq!(at(60, false), s("0.800", "0.620"));
		assert_eq!(at(100, true), s("1.000", "1.000"));
		assert_eq!(at(100, false), s("1.000", "1.000"));
		assert_eq!(at(0, true), s("0.000", "0.250"));
		assert_eq!(at(0, false), s("0.500", "0.250"));
		assert_eq!(at(250, true), at(100, true));
		for dark in [true, false] {
			for opacity in 0..100 {
				let page = |opacity| glass_alpha(opacity, dark, 0.25).1;
				assert!(page(opacity) < page(opacity + 1), "{opacity} %, dark {dark}");
			}
		}
	}

	/// Switch host window… on a phone attached to a host's window 2 lists
	/// every window of the host as its daemon says them, the ones open and
	/// the one with no window open, each with its panes, and checks the one
	/// shown; it follows the host's later lists.
	#[test]
	#[cfg(native)]
	fn switch_host_window_lists_every_window_of_the_host() {
		use crate::{
			attention::AttentionState,
			daemon::{
				client::{self, Welcome},
				identity::Identity,
				wire::{self, PaneSummary, Reply, Summary},
			},
			session::Session,
			settings::Settings,
			view::Tern,
		};

		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let (client, _sent) = client::recording(wire::VERSION, None);
		let welcome = Welcome {
			ids:      1 << 20,
			layout:   None,
			identity: Identity::local(),
			conn:     1,
			build:    None,
			version:  wire::VERSION,
			plugins:  None,
			window:   Some(String::from("2")),
		};
		let host = app
			.session
			.attach_client("box", client.clone(), welcome)
			.expect("a host");
		super::open_host_windows(&mut app, host);
		assert!(super::is_open(&app));
		assert!(app.picker.content.borrow().rows.is_empty(), "looking until the host answers");
		let pane = |pane: u64, window: &str, label: &str| PaneSummary {
			pane,
			window: window.to_owned(),
			label: label.to_owned(),
			program: String::from("zsh"),
			cwd: String::from("~"),
			state: AttentionState::Idle,
			message: String::new(),
			state_ms: 0,
			approval: None,
			shown: false,
		};
		let summary = |kept: &[&str]| Summary {
			panes: vec![
				pane(1, "", "zsh"),
				pane(2, "2", "nvim"),
				pane(3, "2", "omp"),
				pane(4, "3", "cargo"),
			],
			attached: vec![
				String::new(),
				String::from("2"),
				String::from(crate::daemon::QUICK_WINDOW),
			],
			kept: kept.iter().map(|&k| k.to_owned()).collect(),
			..Summary::default()
		};
		client.hear(Reply::Attention(summary(&["3"])));
		super::poll(&mut app);
		let listed = |app: &Tern| {
			app.picker
				.content
				.borrow()
				.rows
				.iter()
				.map(|r| (r.label.clone(), r.sub.clone(), r.check))
				.collect::<Vec<_>>()
		};
		assert_eq!(listed(&app), [
			(String::from("Window 1"), String::from("1 pane · zsh · open"), false),
			(String::from("Window 2"), String::from("2 panes · nvim, omp · open"), true),
			(String::from("Window 3"), String::from("1 pane · cargo · no window open"), false),
		]);
		assert!(
			app.picker
				.content
				.borrow()
				.rows
				.iter()
				.all(|r| r.pick != Pick::HostWindow(String::from(crate::daemon::QUICK_WINDOW)))
		);
		// A window the host closes for good leaves the list.
		client.hear(Reply::Attention(summary(&[])));
		super::poll(&mut app);
		assert_eq!(listed(&app).len(), 2);
		super::cancel(&mut app);
		assert!(app.picker.windows.is_none(), "it stops following the host");
	}

	/// A host that kept nothing for this window (connecting opened a new
	/// session there) offers its other windows running panes once its
	/// daemon says them; with none running elsewhere nothing opens.
	#[test]
	#[cfg(native)]
	fn connecting_offers_the_host_s_running_windows_instead_of_the_new_session() {
		use crate::{
			attention::AttentionState,
			daemon::{
				client::{self, Welcome},
				identity::Identity,
				wire::{self, PaneSummary, Reply, Summary},
			},
			session::Session,
			settings::Settings,
			view::Tern,
		};

		let pane = |pane: u64, window: &str| PaneSummary {
			pane,
			window: window.to_owned(),
			label: String::from("zsh"),
			program: String::from("zsh"),
			cwd: String::from("~"),
			state: AttentionState::Idle,
			message: String::new(),
			state_ms: 0,
			approval: None,
			shown: false,
		};
		let connect = |kept: Option<&str>| {
			let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
			let (client, _sent) = client::recording(wire::VERSION, None);
			let welcome = Welcome {
				ids:      1 << 20,
				layout:   None,
				identity: Identity::local(),
				conn:     1,
				build:    None,
				version:  wire::VERSION,
				plugins:  None,
				window:   Some(String::from("2")),
			};
			let host = app
				.session
				.attach_client("box", client.clone(), welcome)
				.expect("a host");
			assert!(app.session.host(host).is_some_and(|h| h.new_session));
			super::offer_host_windows(&mut app, host);
			let mut panes = vec![pane(1, "2")];
			panes.extend(kept.map(|key| pane(2, key)));
			client.hear(Reply::Attention(Summary {
				panes,
				attached: vec![String::from("2")],
				kept: kept.map(str::to_owned).into_iter().collect(),
				..Summary::default()
			}));
			super::poll(&mut app);
			app
		};
		let offered = connect(Some("3"));
		assert!(matches!(offered.picker.mode, Some(super::Mode::HostWindows(_))));
		let rows: Vec<(String, bool)> = offered
			.picker
			.content
			.borrow()
			.rows
			.iter()
			.map(|r| (r.label.clone(), r.check))
			.collect();
		assert_eq!(rows, [(String::from("Window 2"), true), (String::from("Window 3"), false)]);
		let alone = connect(None);
		assert!(!super::is_open(&alone), "nothing else runs there");
		assert!(alone.picker.offer.is_none(), "the offer is spent");
	}
}
