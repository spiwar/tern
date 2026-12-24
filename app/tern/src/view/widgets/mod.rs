//! The widget bar along the window's foot (`#widgetbar`) and its editor.
//!
//! The bar shows the widgets the settings place ([`crate::widgets`]), in
//! order, while it holds any (`html.tn-widgets`; never in the phone shell
//! or the quick terminal: [`has_bar`]) and the user has not put it away
//! ([`toggle`]: Show/hide widget bar, ⌘J):
//! the focused pane's directory, branch, last command, scrollback and grid
//! size ([`pane`]), plugins' status segments and widgets, the meters of the
//! focused pane's host, providers' usage from omp, the agents at work, the
//! clock, and flexible spaces that push what follows to the far end ([`face`]).
//! Each widget is a `.wg` element kept across renders and redrawn in place when
//! what it shows changes ([`draw`]); the feeds behind the meters, usage and
//! clock run only while a widget shows them ([`feeds`]). A widget naming
//! the directory or the branch takes them from the pane headers
//! (`html.tn-w-cwd`, `html.tn-w-git`): nothing is said twice.
//!
//! The editor ([`edit`]: the palette's Edit widgets…, the bar's menu,
//! Settings › Appearance) opens the bar even when empty, outlines it, and
//! raises a gallery of every widget above it: drag one into the bar, along
//! it to rearrange, or out of it to remove it; a widget's menu picks its
//! style. A secondary click on the bar opens the same menu outside it.
//!
//! Outside the editor, the pointer resting on a widget (or a click on it)
//! shows its card above it ([`cards`]): what the widget sums up, in full.
//!
//! Styles: `styles/widgets.css`.

mod cards;
mod draw;
mod edit;
mod face;
mod feeds;
pub(crate) use feeds::reattach;
mod pane;
#[cfg(native)]
mod script;
mod skins;
mod tree;

use smallvec::SmallVec;
use stencil_i18n::tr;
use stencil_kit::MenuItem;
use stencil_math::Vec2;
use stencil_ui::{
	Atom, Document, Event, EventKind, Key, NodeId, PointerButton, Retention, Sheet, Tag, sheet, ui,
};

#[cfg(native)]
pub use self::script::{Script, state};
use self::{
	draw::{Act, Face},
	face::Cx,
};
pub use self::{
	edit::{done, edit, editing},
	feeds::Feeds,
	pane::{Status, status},
};
use super::{Tern, keymap, menus, services::Capability};
use crate::{
	plugins::{PaneInput, WidgetDecl},
	session::hosts::HostId,
	widgets::{Builtin, Kind, Look, Placed, StyleDef},
};

/// The widget bar: its elements, the widgets it shows, and their feeds.
#[derive(Default)]
pub struct Widgets {
	/// `#widgetbar`.
	bar:       NodeId,
	/// `.wg-row`, the widgets' row.
	row:       NodeId,
	/// `.wg-empty`, what an empty bar says in the editor.
	empty:     NodeId,
	/// The settings last reconciled into the row.
	placed:    Vec<Placed>,
	/// Shared inputs of the faces last drawn.
	drawn:     Option<Drawn>,
	/// Window plugin declarations, stable between registrations.
	decls:     Option<(u64, Vec<WidgetDecl>)>,
	/// The pane widgets' facts last shown.
	facts:     Option<pane::Facts>,
	/// What feeds the meters, usage and clock.
	pub feeds: Feeds,
	/// The editor, while it is open.
	editor:    Option<edit::Editor>,
	/// The widgets' cards.
	cards:     cards::Cards,
	/// The widget whose menu previews a style (its key, the style's word):
	/// the pointer or the keys rest on that style's item.
	preview:   Option<(NodeId, &'static str)>,
	/// [`hidden`] as the menu bar's Widget Bar item last showed it.
	menu:      Option<bool>,
}

const WIDGETS: Sheet = sheet!("../../../styles/widgets.css", effects);

fn attach_skin(doc: &mut Document, root: NodeId, placed: &Placed) {
	let (host, sheets): (&'static str, &[Sheet]) = match placed.kind() {
		Some(Kind::Builtin(Builtin::Cwd)) => ("tn-widget-skin-cwd", &[
			WIDGETS,
			sheet!("widget-skin-cwd.css", "../../../styles/skins/cwd.css"),
		]),
		Some(Kind::Builtin(Builtin::Git)) => ("tn-widget-skin-git", &[
			crate::view::place::PLACE,
			WIDGETS,
			sheet!("widget-skin-git.css", "../../../styles/skins/git.css", effects),
		]),
		Some(Kind::Builtin(Builtin::Run)) => ("tn-widget-skin-run", &[
			WIDGETS,
			sheet!("widget-skin-run.css", "../../../styles/skins/run.css", effects),
		]),
		Some(Kind::Builtin(Builtin::Lines)) => ("tn-widget-skin-lines", &[
			WIDGETS,
			sheet!("widget-skin-lines.css", "../../../styles/skins/lines.css"),
		]),
		Some(Kind::Builtin(Builtin::Size)) => ("tn-widget-skin-size", &[
			WIDGETS,
			sheet!("widget-skin-size.css", "../../../styles/skins/size.css"),
		]),
		Some(Kind::Builtin(Builtin::Status)) => ("tn-widget-skin-status", &[
			WIDGETS,
			sheet!("widget-skin-status.css", "../../../styles/skins/status.css"),
		]),
		Some(Kind::Builtin(Builtin::Cpu)) => ("tn-widget-skin-cpu", &[
			WIDGETS,
			sheet!("widget-skin-cpu.css", "../../../styles/skins/cpu.css"),
		]),
		Some(Kind::Builtin(Builtin::Memory)) => ("tn-widget-skin-memory", &[
			WIDGETS,
			sheet!("widget-skin-memory.css", "../../../styles/skins/memory.css"),
		]),
		Some(Kind::Builtin(Builtin::Gpu)) => ("tn-widget-skin-gpu", &[
			WIDGETS,
			sheet!("widget-skin-gpu.css", "../../../styles/skins/gpu.css"),
		]),
		Some(Kind::Builtin(Builtin::Disk)) => ("tn-widget-skin-disk", &[
			WIDGETS,
			sheet!("widget-skin-disk.css", "../../../styles/skins/disk.css"),
		]),
		Some(Kind::Builtin(Builtin::Network)) => ("tn-widget-skin-network", &[
			WIDGETS,
			sheet!("widget-skin-network.css", "../../../styles/skins/network.css"),
		]),
		Some(Kind::Builtin(Builtin::Load)) => ("tn-widget-skin-load", &[
			WIDGETS,
			sheet!("widget-skin-load.css", "../../../styles/skins/load.css"),
		]),
		Some(Kind::Builtin(Builtin::Agents)) => ("tn-widget-skin-agents", &[
			WIDGETS,
			sheet!("widget-skin-agents.css", "../../../styles/skins/agents.css"),
		]),
		Some(Kind::Builtin(Builtin::Clock)) => ("tn-widget-skin-clock", &[
			WIDGETS,
			sheet!("widget-skin-clock.css", "../../../styles/skins/clock.css"),
		]),
		Some(Kind::Usage(_)) => ("tn-widget-skin-usage", &[
			WIDGETS,
			sheet!("widget-skin-usage.css", "../../../styles/skins/usage.css"),
		]),
		_ => ("tn-widgets", &[WIDGETS]),
	};
	doc.attach_component_sheets(root, host, sheets);
}

pub(in crate::view) fn install(app: &mut Tern) {
	// The first render starts samplers before the window attaches. Give
	// them the bus wake now; it follows the driver when it connects.
	let wake = app.service_wake(Capability::Widgets);
	app.widgets.feeds.set_wake(wake);
	// Remote vitals and process samples arrive as daemon process replies.
	app.subscribe(app.widgets.bar, &[Capability::Widgets, Capability::Procs], poll);
}

/// Mounts the bar (hidden until it holds a widget).
pub fn mount(app: &mut Tern) {
	let body = app.ui.body();
	let doc = &mut app.ui;
	let mut row = NodeId::default();
	let mut empty = NodeId::default();
	let bar = ui!(retain doc, body =>
		<footer id="widgetbar" aria-label={tr!("widgets.mod.widgets")}>
			<div ref={&mut row} class="wg-row">
				<span ref={&mut empty} class="wg-empty" hidden>{tr!("widgets.mod.drag_widgets_here")}</span>
			</div>
		</footer>
	);
	doc.attach_component_sheets(bar, "tn-widgets", &[WIDGETS]);
	// A change to a widget records the bar alone.
	doc.set_retention(bar, Retention::FRAGMENT);
	doc.on(bar, EventKind::PointerDown, |doc, ev| {
		let secondary = ev.button == PointerButton::Secondary
			|| (cfg!(target_os = "macos") && ev.button == PointerButton::Primary && ev.mods.secondary);
		if !secondary || doc.closest(ev.target, "#widgetbar.editing").is_some() {
			return;
		}
		ev.prevent();
		ev.stop();
		let (x, y) = (ev.x, ev.y);
		crate::view::defer(doc, move |app| bar_press(app, x, y));
	});
	edit::attach(doc, bar);
	cards::attach(doc, bar);
	tern_plugins::replica::slots::register(
		doc,
		body,
		tern_plugins::replica::slots::Slot::Widget,
		row,
	);
	app.widgets.bar = bar;
	app.widgets.row = row;
	app.widgets.empty = empty;
}

/// Whether window `app` has a widget bar: not the phone shell (its top bar
/// names the directory and branch) nor the quick terminal, a terminal alone.
pub const fn has_bar(app: &Tern) -> bool {
	!super::phone::on(app) && !app.is_quick()
}

/// Whether the widget bar runs along the window's top edge rather than its
/// foot (`Layout::Dock` puts the dock at the foot and moves widgets into the
/// title bar's strip).
pub(super) fn at_top(app: &Tern) -> bool {
	super::shell::layout(app) == Some(crate::settings::Layout::Dock)
}

/// `#widgetbar`.
pub const fn bar(app: &Tern) -> NodeId {
	app.widgets.bar
}

fn external(app: &Tern) -> bool {
	app.ui.contains(app.widgets.row)
		&& app.ui.children(app.widgets.row).iter().any(|&node| {
			app.ui.has_class(node, "plugin-mount") && app.ui.attr(node, "hidden").is_none()
		})
}

/// Whether the user put the bar away ([`toggle`]), or `None` with no bar
/// to put away: none in this window ([`has_bar`]), or no widget in it.
pub fn hidden(app: &Tern) -> Option<bool> {
	let settings = &app.session.settings;
	(has_bar(app) && (!settings.widgets.is_empty() || external(app)))
		.then_some(settings.widgets_hidden)
}

/// Puts the bar away, keeping its widgets, or shows it again, and saves it
/// ([`Settings::widgets_hidden`](crate::settings::Settings::widgets_hidden)).
/// The editor closes first; a toast names the keys that bring the bar back.
pub fn toggle(app: &mut Tern) {
	let Some(hidden) = hidden(app) else {
		return;
	};
	if editing(app) {
		done(app);
	}
	app.session.set_widgets_hidden(!hidden);
	if !hidden {
		let keys = super::commands::Command::WidgetBar.shortcut();
		let sub = if keys.is_empty() {
			tr!("widgets.mod.show_widget_bar_in_the_palette_brings_it_back").into_owned()
		} else {
			tr!("widgets.mod.brings_it_back", keys = stencil_i18n::Arg::display(&keys))
		};
		stencil_kit::toast(&mut app.ui, &tr!("widgets.mod.widget_bar_hidden"), &sub);
	}
	sync(app);
}

/// Takes what the feeds brought (the window's wake for the widgets) and
/// shows it; while a card shows, the wake may be its own background job's
/// ([`feeds::Feeds::wake`]), so the card reads again.
pub fn poll(app: &mut Tern) {
	if feeds::poll(app) || cards::shown(app).is_some() {
		sync(app);
	}
}

/// On app frames, including occlusion changes: pause out-of-sight meters.
pub fn tick(app: &mut Tern) {
	feeds::tick(app);
}

/// Brings the bar up to date with the settings and what its widgets show:
/// shows it while it holds a widget or the editor is open, keeps one
/// element per widget, and redraws those whose face changed.
pub fn sync(app: &mut Tern) {
	let _span = tracing::trace_span!("widgets_sync").entered();
	// Record a chat's last reading even before its widget is placed.
	#[cfg(desktop)]
	feeds::observe(app);
	let bar = has_bar(app);
	// A window narrowed into the phone shell has none left to edit.
	if !bar && editing(app) {
		done(app);
		return;
	}
	let editing = editing(app);
	let menu = hidden(app);
	let shows = editing || menu == Some(false);
	let was_shown = app.widgets.drawn.is_some();
	let list = &app.session.settings.widgets;
	// Defer mounting a hidden bar, but retire slots removed from an
	// existing bar even while it is away. Restyling keeps the same slots.
	if (shows || !app.widgets.placed.is_empty()) && list != &app.widgets.placed {
		if !list
			.iter()
			.map(|w| &w.id)
			.eq(app.widgets.placed.iter().map(|w| &w.id))
		{
			reconcile(app);
		}
		app.widgets.placed.clone_from(&app.session.settings.widgets);
		app.widgets.drawn = None;
	}
	cards::sync(app);
	if app.widgets.menu != menu {
		app.widgets.menu = menu;
		app.bar.set_bar(super::window::menu_bar(app));
	}
	let html = app.ui.root();
	app.ui.toggle_class(html, "tn-widgets", shows);
	let list = &app.session.settings.widgets;
	let (cwd, git) = (
		shows && crate::widgets::holds(list, Builtin::Cwd),
		shows && crate::widgets::holds(list, Builtin::Git),
	);
	app.ui.toggle_class(html, "tn-w-cwd", cwd);
	app.ui.toggle_class(html, "tn-w-git", git);
	let look = app.session.settings.widget_look;
	for each in Look::ALL {
		app.ui.toggle_class(html, each.class(), each == look);
	}
	// A hidden bar needs to stop the feeds once, not on every output frame.
	if shows || was_shown {
		feeds::sync(app);
	}
	if shows {
		draw_all(app, editing);
	} else {
		app.widgets.drawn = None;
	}
}

/// Inputs that let us reuse a whole skin, before constructing its tree.
/// Other skins (including plugins) still compare the resulting face.
struct Drawn {
	locale:  u64,
	preview: Option<(NodeId, &'static str)>,
	meters:  Option<(HostId, bool, u64, Option<Atom>)>,
	clock:   Option<(jiff::civil::Date, i8, i8)>,
	status:  bool,
	lines:   Option<Lines>,
}

/// The scrollback skin reads every prompt bar, including the grid's, and
/// marks the viewport even when scrolling didn't change the screen version.
#[derive(PartialEq, Eq)]
struct Lines {
	history: (u64, u64),
	grid:    SmallVec<[(i64, Option<i32>); 4]>,
	lines:   usize,
	rows:    u16,
	limit:   usize,
	offset:  usize,
	prompt:  bool,
}

impl Lines {
	fn read(app: &Tern) -> Option<Self> {
		let pane = app.session.focused()?;
		let screen = pane.term.as_ref()?.screen();
		if screen.alt_screen()
			|| screen.history_len() == 0
			|| app
				.stage
				.registered::<stencil_editor::FileHandle>(pane.id)
				.is_some()
		{
			return None;
		}
		Some(Self {
			history: screen.history_bars_stamp(),
			grid:    screen
				.grid_bars()
				.map(|(row, bar)| (row, bar.status()))
				.collect(),
			lines:   screen.history_len(),
			rows:    screen.rows(),
			limit:   app.session.settings.scrollback_lines,
			offset:  screen.display_offset(),
			prompt:  screen.at_shell_prompt(),
		})
	}
}

impl Drawn {
	fn reusable(&self, before: &Self, placed: &Placed, cx: &Cx<'_>) -> bool {
		match placed.kind() {
			Some(Kind::Builtin(Builtin::Spacer)) => true,
			Some(Kind::Builtin(Builtin::Status)) => !self.status && !before.status,
			Some(Kind::Builtin(Builtin::Clock)) => before.clock == self.clock,
			Some(Kind::Builtin(Builtin::Git)) => cx
				.app
				.widgets
				.facts
				.as_ref()
				.zip(cx.facts)
				.is_some_and(|(a, b)| a.git == b.git),
			Some(Kind::Builtin(Builtin::Lines)) => self.lines.is_some() && before.lines == self.lines,
			Some(Kind::Builtin(b)) if b.metered() => before.meters == self.meters,
			_ => false,
		}
	}
}

/// Read every widget and its live previews from one snapshot. The retained
/// faces patch their own leaves.
fn draw_all(app: &mut Tern, editing: bool) {
	let list = &app.session.settings.widgets;
	let paned = editing
		|| list.iter().any(|placed| {
			matches!(
				placed.kind(),
				Some(Kind::Builtin(
					Builtin::Cwd | Builtin::Git | Builtin::Run | Builtin::Lines | Builtin::Size
				))
			)
		});
	let plugged = editing
		|| list
			.iter()
			.any(|w| matches!(w.kind(), Some(Kind::Plugin { .. })));
	let status = app.plugins.formatters().status && crate::widgets::holds(list, Builtin::Status);
	// Host halves publish live widget lists independently of their plugin
	// catalogs. Only a window-only list has a registration revision.
	let version = (plugged
		&& app
			.session
			.hosts()
			.iter()
			.all(|h| h.plugins.widgets.is_empty()))
	.then(|| app.plugins.version());
	let decls = if plugged {
		app.widgets
			.decls
			.take()
			.filter(|(v, _)| Some(*v) == version)
			.map_or_else(|| crate::plugins::widgets(app), |(_, decls)| decls)
	} else {
		Vec::new()
	};
	let facts = paned.then(|| pane::facts(app, app.widgets.facts.as_ref()));
	let pane = if plugged || status {
		app.session
			.focused()
			.map(|p| PaneInput::of(&app.session, p))
	} else {
		None
	};
	let now = stencil_time::clock::now();
	let feeds = &app.widgets.feeds;
	let drawn = Drawn {
		locale: stencil_i18n::revision(),
		preview: app.widgets.preview,
		meters: feeds.latest().map(|sample| {
			(feeds.host(), feeds.fixed(), sample.seq, feeds::remote(app).map(Atom::new))
		}),
		clock: crate::widgets::holds(list, Builtin::Clock).then(|| {
			let zone = if stencil_time::clock::pinned().is_some() {
				jiff::tz::TimeZone::UTC
			} else {
				jiff::tz::TimeZone::system()
			};
			let at = now.to_zoned(zone);
			(at.date(), at.hour(), at.minute())
		}),
		status,
		lines: if crate::widgets::holds(list, Builtin::Lines) {
			Lines::read(app)
		} else {
			None
		},
	};
	let mut card = cards::take(app);
	let cx = Cx { app, facts: facts.as_ref(), decls: &decls, pane, now };
	let previous = app.widgets.drawn.as_ref();
	let locale_changed = previous.is_some_and(|d| d.locale != drawn.locale);
	let previous = previous.filter(|_| !locale_changed);
	let mut after = false;
	let mut patches = Vec::new();
	for root in slots(app) {
		let at = index_of(app, root).expect("mounted widget");
		let base = &app.session.settings.widgets[at];
		let old = app
			.ui
			.component_state::<Face>(root)
			.and_then(Option::as_ref);
		let preview = drawn.preview.filter(|(key, _)| *key == root);
		let same_style = previous.filter(|d| d.preview.filter(|(k, _)| *k == root) == preview);
		let reuse = same_style.is_some_and(|d| drawn.reusable(d, base, &cx));
		let preview = preview
			.filter(|_| !reuse)
			.map(|(_, word)| Placed { id: base.id.clone(), style: Some(word.to_owned()) });
		let placed = preview.as_ref().unwrap_or(base);
		let face = (!reuse).then(|| face::named(app, face::face(&cx, placed), placed));
		let shown = face.as_ref().or(old).expect("drawn widget");
		let space = matches!(shown, Face::Spacer);
		let visible = editing || !shown.blank();
		let next = visible && after && !space;
		if visible {
			after = !space;
		}
		let patch = same_style.is_none() || (!reuse && old != Some(shown));
		if patch || editing || next != app.ui.has_class(root, "next") {
			let label = editing.then(|| name(app, placed));
			patches.push((root, at, preview, face.filter(|_| patch), next, label));
		}
	}
	let read = card
		.as_mut()
		.is_some_and(|c| c.read(&cx) || previous.is_none());
	let pane = cx.pane;
	let ui = &mut app.ui;
	for (root, at, preview, face, next, name) in patches {
		ui.toggle_class(root, "next", next);
		if let Some(face) = face {
			let placed = preview
				.as_ref()
				.unwrap_or(&app.session.settings.widgets[at]);
			ui.patch_component::<Face>(root, (placed, Some(face)));
		}
		if let Some(name) = name {
			edit::mark(ui, root, at, app.session.settings.widgets.len(), &name);
		}
	}
	ui.set_attr(app.widgets.empty, "hidden", !(editing && app.session.settings.widgets.is_empty()));
	cards::give(app, card, read || locale_changed);
	if editing {
		edit::sync(app, &Seen { facts: facts.as_ref(), decls: &decls, pane, now });
	}
	app.widgets.drawn = Some(drawn);
	app.widgets.facts = facts;
	app.widgets.decls = version.map(|v| (v, decls));
}

/// Previews style `word` on widget `key` (its menu's item for it has the
/// highlight), or ends the preview (`None`).
fn preview(app: &mut Tern, key: NodeId, word: Option<&'static str>) {
	// A highlight that came in as its menu closed previews nothing.
	let next = word.map(|w| (key, w)).filter(|_| menus::is_open(app));
	if app.widgets.preview != next {
		app.widgets.preview = next;
		sync(app);
	}
}

/// A menu closed: whatever style it previewed goes back to the widget's
/// own (`menus` calls it; a chosen style was saved before).
pub fn menu_closed(app: &mut Tern) {
	if app.widgets.preview.take().is_some() {
		sync(app);
	}
}

/// What [`draw_all`] gathered for the faces, handed to the editor's
/// previews.
struct Seen<'a> {
	/// The pane widgets' facts.
	facts: Option<&'a pane::Facts>,
	/// The plugins' widgets.
	decls: &'a [WidgetDecl],
	/// The focused pane as plugins see it.
	pane:  Option<PaneInput>,
	/// The time.
	now:   jiff::Timestamp,
}

impl Seen<'_> {
	/// The faces' context over `app`.
	fn cx<'a>(&'a self, app: &'a Tern) -> Cx<'a> {
		Cx { app, facts: self.facts, decls: self.decls, pane: self.pane.clone(), now: self.now }
	}
}

/// Index in settings, independent of temporary drag order. Widget identity
/// is its retained node, keyed by id and occurrence (spaces may repeat).
struct Position(usize);

fn slots(app: &Tern) -> impl Iterator<Item = NodeId> + '_ {
	app.ui
		.children(app.widgets.row)
		.iter()
		.copied()
		.filter(|&root| app.ui.state::<Position>(root).is_some())
}

fn slot_at(app: &Tern, at: usize) -> Option<NodeId> {
	slots(app).find(|&node| index_of(app, node) == Some(at))
}

/// Keep each dialog's owner beside its button, never inside one. Both keys
/// leave together; unrelated plugin mounts remain unmanaged by the list.
fn reconcile(app: &mut Tern) {
	let list = &app.session.settings.widgets;
	let row = app.widgets.row;
	let rows = list.iter().enumerate().flat_map(|(at, placed)| {
		let id = Atom::new(&placed.id);
		let occurrence = list[..at].iter().filter(|p| p.id == placed.id).count();
		[false, true].map(|overlay| (row, (id, occurrence, overlay), (at, placed)))
	});
	let ui = &mut app.ui;
	let mut invoker = None;
	ui.reconcile_children(
		row,
		rows,
		|doc, parent, &(_, _, overlay), &(at, placed)| {
			if overlay {
				let node = doc.create(Tag::Div);
				doc.append(parent, node);
				doc.add_class(node, "wg-host");
				let root = invoker
					.take()
					.expect("the widget and its overlay mount together");
				tern_plugins::replica::slots::register(
					doc,
					root,
					tern_plugins::replica::slots::Slot::Popover,
					node,
				);
				node
			} else {
				let node = doc.mount_component::<Face>(parent, (placed, None));
				doc.set_state(node, Position(at));
				mount_slot(doc, node, placed);
				invoker = Some(node);
				node
			}
		},
		|doc, node, &(_, _, overlay), &(at, _)| {
			if !overlay && let Some(position) = doc.state_mut::<Position>(node) {
				position.0 = at;
			}
		},
	);
	edit::restore_drag(app);
}

fn mount_slot(doc: &mut Document, root: NodeId, placed: &Placed) {
	let key = root;
	if matches!(placed.kind(), Some(Kind::Builtin(Builtin::Status))) {
		draw::attach(doc, root);
	}
	if cards::has_card(placed) {
		doc.add_class(root, "carded");
		doc.set_attr(root, "role", "button");
		doc.set_attr(root, "aria-haspopup", "dialog");
	}
	doc.on(root, EventKind::Click, move |doc, ev| {
		if editing_root(doc, root) || doc.has_class(root, "on") || doc.has_class(root, "carded") {
			ev.stop();
		}
		crate::view::defer(doc, move |app| slot_click(app, key));
	});
	doc.on(root, EventKind::PointerDown, move |doc, ev| {
		if !editing_root(doc, root) {
			return;
		}
		let (button, mods, at) = (ev.button, ev.mods, Vec2::new(ev.x, ev.y));
		crate::view::defer(doc, move |app| edit::press_slot(app, key, button, mods, at));
	});
	doc.on(root, EventKind::KeyDown, move |doc, ev| {
		if !editing_root(doc, root) {
			return;
		}
		let Some(edit) = edit_key(ev) else {
			return;
		};
		ev.prevent();
		ev.stop();
		crate::view::defer(doc, move |app| edit::slot_key(app, key, edit));
	});
}

/// The word of the style `placed` draws in: its own where its widget offers
/// it, else the widget's default (a plugin's offered styles are its
/// declaration's, so unknown here: its own generic style, else text).
fn style_of(placed: &Placed) -> &'static str {
	match placed.kind() {
		Some(kind @ (Kind::Builtin(_) | Kind::Usage(_))) => placed.style_in(skins::styles(kind)).word,
		Some(Kind::Plugin { .. }) | None => {
			skins::generic_style(placed.style.as_deref().unwrap_or_default()).word()
		},
	}
}

/// The styles widget `placed` offers, its default first.
fn styles(app: &Tern, placed: &Placed) -> Vec<StyleDef> {
	match placed.kind() {
		Some(kind @ (Kind::Builtin(_) | Kind::Usage(_))) => skins::styles(kind).to_vec(),
		Some(Kind::Plugin { plugin, widget }) => crate::plugins::widgets(app)
			.into_iter()
			.find(|d| d.plugin == plugin && d.id == widget)
			.map_or_default(|d| d.styles.iter().map(|s| s.def()).collect()),
		None => Vec::new(),
	}
}

/// What the editor and menus call widget `placed`.
fn name(app: &Tern, placed: &Placed) -> String {
	match placed.kind() {
		Some(Kind::Builtin(b)) => edit::builtin_name(b).into_owned(),
		Some(Kind::Usage(id)) => app
			.widgets
			.feeds
			.usage
			.as_ref()
			.and_then(|r| r.provider(id))
			.map_or_else(
				|| tr!("widgets.mod.usage_2", id = stencil_i18n::Arg::display(&id)),
				|p| tr!("widgets.mod.usage", value = stencil_i18n::Arg::display(&p.name),),
			),
		Some(Kind::Plugin { plugin, widget }) => crate::plugins::widgets(app)
			.into_iter()
			.find(|d| d.plugin == plugin && d.id == widget)
			.map_or_else(|| placed.id.clone(), |d| d.name),
		None => placed.id.clone(),
	}
}

/// Whether widget element `root` sits in the bar while its editor is open
/// (`#widgetbar.editing`), which makes every widget a button.
fn editing_root(doc: &Document, root: NodeId) -> bool {
	doc.closest(root, "#widgetbar.editing").is_some()
}

/// The slot keyed `key`'s index in the bar.
fn index_of(app: &Tern, key: NodeId) -> Option<usize> {
	app.ui.state::<Position>(key).map(|pos| pos.0)
}

/// A click on widget `key`: in the editor, its menu; else what the widget
/// does on a click (a plugin's command, the agent to see, the Branch
/// widget's review), its card going, or its card. A glimpse the click opens
/// (the review) stays open on presses on the widget, whose next click
/// decides.
fn slot_click(app: &mut Tern, key: NodeId) {
	if editing(app) {
		edit::open_menu(app, key);
		return;
	}
	let Some(at) = index_of(app, key) else { return };
	let root = key;
	let act = app
		.ui
		.component_state::<Face>(root)
		.and_then(Option::as_ref)
		.and_then(Face::click)
		.cloned();
	let carded = cards::has_card(&app.session.settings.widgets[at]);
	if let Some(act) = act {
		cards::dismissed(app, key);
		super::glimpse::set_invoker(app, root);
		self::act(app, &act);
	} else if carded {
		cards::toggle(app, key);
	}
}

/// Does what a widget's click (or its action button) asks.
fn act(app: &mut Tern, act: &Act) {
	match act {
		Act::Command(command) => match command.parse::<keymap::Action>() {
			Ok(action) => super::keys::run(app, action),
			Err(err) => stencil_kit::toast_level(
				&mut app.ui,
				stencil_kit::ToastLevel::Error,
				&tr!("widgets.mod.a_widget_s_command_is_unknown"),
				&format!("{command}: {err}"),
			),
		},
		&Act::Focus(id) => {
			app.session.focus(id);
			app.render();
		},
		Act::Refresh => {
			feeds::fetch(app, true);
			sync(app);
		},
	}
}

/// A press on the bar: a secondary one (⌃-click on a Mac) opens its menu
/// for the widget under the pointer, outside the editor.
fn bar_press(app: &mut Tern, x: f32, y: f32) {
	if editing(app) {
		return;
	}
	let hit = app.ui.hit_test(x, y).and_then(|n| app.ui.closest(n, ".wg"));
	let key = hit.filter(|&node| index_of(app, node).is_some());
	let mut bar = vec![
		MenuItem::new(tr!("widgets.mod.edit_widgets"))
			.lead(tern_icons::Icon::Sliders)
			.on_click(|doc| crate::view::defer(doc, edit)),
	];
	if hidden(app).is_some() {
		let command = super::commands::Command::WidgetBar;
		bar.push(
			MenuItem::new(tr!("widgets.mod.hide_widget_bar"))
				.lead(command.icon())
				.sub(menus::keycaps(command))
				.on_click(move |doc| crate::view::defer(doc, move |app| command.run(app))),
		);
	}
	let items = match key {
		Some(key) => widget_items(app, key, bar),
		None => bar,
	};
	menus::open_at(app, x, y, items);
}

/// Widget `key`'s menu items: its name, its styles (when it offers more
/// than one, each previewed on the widget while it has the highlight), the
/// `bar`'s own rows (the bar's menu: Edit widgets, Hide widget bar), and
/// Remove last.
fn widget_items(app: &Tern, key: NodeId, bar: Vec<MenuItem>) -> Vec<MenuItem> {
	let Some(at) = index_of(app, key) else {
		return bar;
	};
	let placed = &app.session.settings.widgets[at];
	let offered = styles(app, placed);
	let current = placed.style_in(&offered);
	let mut items = vec![MenuItem::section(name(app, placed))];
	if offered.len() > 1 {
		for style in offered {
			items.push(
				MenuItem::new(match placed.kind() {
					Some(Kind::Builtin(_) | Kind::Usage(_)) => crate::i18n::t(style.label),
					_ => std::borrow::Cow::Borrowed(style.label),
				})
				.radio(style == current)
				.on_highlight(move |doc, on| {
					crate::view::defer(doc, move |app| preview(app, key, on.then_some(style.word)));
				})
				.on_click(move |doc| crate::view::defer(doc, move |app| restyle(app, key, style))),
			);
		}
		items.push(MenuItem::separator());
	}
	if !bar.is_empty() {
		items.extend(bar);
		items.push(MenuItem::separator());
	}
	items.push(
		MenuItem::new(tr!("widgets.mod.remove"))
			.lead(tern_icons::Icon::Trash)
			.danger()
			.on_click(move |doc| crate::view::defer(doc, move |app| remove(app, key))),
	);
	items
}

/// Draws widget `key` in `style` from now on.
fn restyle(app: &mut Tern, key: NodeId, style: StyleDef) {
	let Some(at) = index_of(app, key) else {
		return;
	};
	let mut list = app.session.settings.widgets.clone();
	let offered = styles(app, &list[at]);
	// The default is stored as none, so a later default reaches it.
	list[at].style = (offered.first() != Some(&style)).then(|| style.word.to_owned());
	app.widgets.preview = None;
	set(app, list);
}

/// Takes widget `key` out of the bar.
fn remove(app: &mut Tern, key: NodeId) {
	let Some(at) = index_of(app, key) else {
		return;
	};
	let mut list = app.session.settings.widgets.clone();
	list.remove(at);
	edit::flip(app, |app| set(app, list));
}

/// Saves `list` as the bar's widgets and shows it.
fn set(app: &mut Tern, list: Vec<Placed>) {
	app.session.set_widgets(list);
	sync(app);
}

/// The key `ev` presses while widget `key` (or a tile) has keyboard focus in
/// the editor, as an edit: ⌫ / ⌦ remove, ⌥← / ⌥→ move, ⏎ / Space its menu.
fn edit_key(ev: &Event) -> Option<EditKey> {
	let m = ev.mods;
	if m.primary || m.secondary || m.shift {
		return None;
	}
	match ev.key? {
		Key::Backspace | Key::Delete if !m.alt => Some(EditKey::Remove),
		Key::Left if m.alt => Some(EditKey::Move(-1)),
		Key::Right if m.alt => Some(EditKey::Move(1)),
		Key::Enter | Key::Space if !m.alt => Some(EditKey::Menu),
		_ => None,
	}
}

/// An edit a key asks of a widget in the editor ([`edit_key`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditKey {
	/// Take it out.
	Remove,
	/// Move it by this many places.
	Move(isize),
	/// Open its menu.
	Menu,
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use super::*;
	use crate::{session::Session, settings::Settings};

	fn app(widgets: &[&str]) -> Tern {
		let settings = Settings {
			widgets: widgets.iter().map(|&id| Placed::new(id)).collect(),
			..Settings::default()
		};
		let mut app = Tern::new(Session::new(settings, PathBuf::from("/tmp"), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();
		app
	}

	#[test]
	fn a_newer_usage_report_patches_the_drawn_meters_in_place() {
		let mut app = app(&["usage:anthropic"]);
		let now = stencil_time::clock::now();
		app.widgets.feeds.fixture(now);
		sync(&mut app);
		let fills = app.ui.query_all("#widgetbar .wg-usage-f").unwrap();
		assert!(!fills.is_empty());
		let slot = slot_at(&app, 0).unwrap();
		let before = app.ui.text_content(slot);
		app.widgets.feeds.usage =
			Some(crate::usage::fixture(now - jiff::SignedDuration::from_mins(2)));
		sync(&mut app);
		assert_ne!(app.ui.text_content(slot), before);
		assert_eq!(app.ui.query_all("#widgetbar .wg-usage-f").unwrap(), fills);
	}

	/// The logo's name is no text to translate, and a provider without one
	/// (an agent of the user's own) shows a generic mark, not a gap.
	#[test]
	fn usage_widgets_have_a_logo_in_every_language_and_for_every_agent() {
		let chinese = stencil_i18n::Locale::parse("zh-Hans").unwrap();
		stencil_i18n::with_locale(chinese, || {
			for id in ["anthropic", "acp-atlas"] {
				for style in ["stack", "text"] {
					let mut app = app(&[]);
					app.session.settings.widgets =
						vec![Placed { id: format!("usage:{id}"), style: Some(style.to_owned()) }];
					let now = stencil_time::clock::now();
					app.widgets.feeds.fixture(now);
					let mut report = crate::usage::fixture(now);
					report.providers.truncate(1);
					report.providers[0].id = id.to_owned();
					app.widgets.feeds.usage = Some(report);
					sync(&mut app);
					let logos = app.ui.query_all("#widgetbar .wg-ico svg").unwrap();
					assert_eq!(logos.len(), 1, "{id} as {style}");
				}
			}
		});
	}

	/// A plugin's status segment draws a brand logo (`provider:openai`, a
	/// 24-unit mark) as large as any other icon, not at its own 24 px.
	#[test]
	fn segment_brand_logos_take_the_icon_size() {
		let mut app = app(&["status"]);
		let segment = |icon: &str| crate::plugins::Segment {
			plugin:  String::from("probe"),
			text:    String::from("label"),
			icon:    Some(icon.to_owned()),
			tone:    None,
			command: None,
		};
		let root = slot_at(&app, 0).unwrap();
		app.ui.remove_class(root, "blank");
		draw::segments_into(&mut app.ui, root, &[segment("provider:openai"), segment("sparkle")]);
		app.ui.update(1000.0);
		let icons = app.ui.query_all("#widgetbar .wg-seg svg").unwrap();
		assert_eq!(icons.len(), 2, "both segments show an icon");
		for icon in icons {
			assert_eq!(app.ui.box_size(icon), stencil_ui::gfx::Size::new(12.0, 12.0));
		}
	}

	/// The bar shows only while it holds a widget, and a widget naming the
	/// directory or the branch takes it from the pane headers alone.
	#[test]
	fn the_bar_shows_with_widgets_and_names_the_place_once() {
		let mut app = app(&[]);
		let html = app.ui.root();
		assert!(!app.ui.has_class(html, "tn-widgets"));
		app.session
			.set_widgets(vec![Placed::new("cwd"), Placed::new("clock")]);
		sync(&mut app);
		assert!(app.ui.has_class(html, "tn-widgets"));
		assert!(app.ui.has_class(html, "tn-w-cwd") && !app.ui.has_class(html, "tn-w-git"));
		let kept = slot_at(&app, 1).expect("clock widget");
		app.session.set_widgets(vec![Placed::new("clock")]);
		sync(&mut app);
		assert_eq!(slot_at(&app, 0).unwrap(), kept, "a widget that stays keeps its element");
		assert!(!app.ui.has_class(html, "tn-w-cwd"));
	}

	/// Put away, the bar keeps its widgets and leaves the place to the pane
	/// headers; its editor shows it again.
	#[test]
	fn a_bar_put_away_keeps_its_widgets_until_it_shows_again() {
		let mut app = app(&["cwd", "clock"]);
		let html = app.ui.root();
		toggle(&mut app);
		assert_eq!(hidden(&app), Some(true));
		assert!(!app.ui.has_class(html, "tn-widgets") && !app.ui.has_class(html, "tn-w-cwd"));
		assert_eq!(app.session.settings.widgets, [Placed::new("cwd"), Placed::new("clock")]);
		edit(&mut app);
		done(&mut app);
		assert_eq!(hidden(&app), Some(false));
		assert!(app.ui.has_class(html, "tn-widgets") && app.ui.has_class(html, "tn-w-cwd"));
	}
}
