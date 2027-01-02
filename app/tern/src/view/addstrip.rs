//! The New tab button's block strip.
//!
//! A click on + opens a new tab, holding what new tabs open (a terminal, an
//! agent, or the block chooser, `super::chooser`); a pane dropped on + moves
//! into a new tab of its own (`panedrag::attach_space`), and files dropped on
//! it open each in a new tab (`files::drag::attach_new_tab`). Holding it, its
//! secondary press, resting the pointer on it, or ↓ / → while it has focus
//! stretches an icon-only strip out of it: the blocks a new tab can hold
//! (terminal, omp, files, browser, …), each opening its block in a tab
//! of its own ([`open_block`]).
//! The first, the terminal ([`LEAD`]), is + itself while the strip is out:
//! it turns into the terminal's icon and opens one. An icon dragged onto a
//! pane instead opens its block on the side of that pane the drop overlay
//! shows ([`land`]; the drag is `panedrag`'s). Esc, input elsewhere, or
//! (when hovering opened it) the pointer leaving folds it back. The morph
//! itself is CSS (`styles/layouts.css`, `.tb-add.open`, `.tb-blocks.open`).
//!
//! In a horizontal bar the strip stands over the bar rather than taking room
//! from the tabs, so neither they nor + move as it comes and goes ([`side`]):
//! right of +, or, where + is at the bar's end, left of it over the last
//! tabs, the blocks in mirrored order.

use std::borrow::Cow;

use stencil_i18n::tr;
use stencil_icons::IconHandle;
use stencil_math::Vec2;
use stencil_ui::{
	Document, Event, EventKind, Key, NodeId, PointerButton, Tag, TimerId,
	placement::{Overflow, Side},
	top_layer::{Anchor, AnchorPlacement, AnchorSizing, InputTrap, LayerTier},
	ui,
};

use super::{
	Tern,
	commands::Command,
	panedrag::{self, Dragged},
};
use crate::{
	layout::Dir,
	session::Landing,
	settings::{DEFAULT_AGENT, Layout},
};

/// How long a press on + is held before the strip opens (ms).
const HOLD_MS: f64 = 400.0;

/// How long the pointer rests on + before the strip opens (ms).
const HOVER_MS: f64 = 600.0;

/// How long a hover-opened strip stays after the pointer left + and the
/// strip, so it can come back (ms). On its way from + into the strip, +
/// stays hovered (the strip is its aim target).
const LEAVE_MS: f64 = 250.0;

/// Blocks shared with the chooser. After the terminal the strip offers
/// omp specifically, the chooser the user's configured agent.
pub const BLOCKS: [(&str, Command); 11] = [
	("stage.addstrip.terminal", Command::NewShellBlock),
	("stage.crumbs.files", Command::NewFilesBlock),
	("stage.addstrip.browser", Command::NewBrowserBlock),
	("stage.addstrip.note", Command::NewNote),
	("stage.addstrip.database", Command::NewMemoryDatabase),
	("stage.addstrip.notebook", Command::NewNotebook),
	("stage.addstrip.board", Command::NewBoardBlock),
	("stage.addstrip.canvas", Command::NewCanvasBlock),
	("stage.addstrip.task_manager", Command::NewTaskManagerBlock),
	("stage.addstrip.screen", Command::NewScreenBlock),
	("stage.addstrip.git", Command::NewGitBlock),
];

/// The block + turns into while the strip is out, what a new tab holds by
/// default: the terminal.
const LEAD: (&str, Command) = BLOCKS[0];

/// What a strip button opens. The omp button is independent of both the
/// configured agent and the New agent block shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
	/// A block opened by its regular command.
	Command(Command),
	/// An omp chat, regardless of the configured agent.
	Omp,
}

impl Block {
	/// The block's drag payload, without the `tern-block:` prefix.
	pub const fn id(self) -> &'static str {
		match self {
			Self::Command(command) => command.id(),
			Self::Omp => "new_omp_block",
		}
	}

	/// Only accept blocks offered by the strip, never arbitrary commands.
	pub fn from_id(id: &str) -> Option<Self> {
		std::iter::once(Self::Command(LEAD.1))
			.chain(icons().map(|(_, block)| block))
			.find(|block| block.id() == id)
	}
}

/// The icons that stretch out of +, in display and keyboard order.
fn icons() -> impl Iterator<Item = (&'static str, Block)> {
	let rest = BLOCKS[1..]
		.iter()
		.map(|&(key, command)| (key, Block::Command(command)));
	std::iter::once(("omp", Block::Omp)).chain(rest)
}

/// The strip's state.
#[derive(Default)]
pub struct AddStrip {
	/// The pending hold or hover timer.
	timer:   Option<TimerId>,
	/// The strip is out.
	open:    bool,
	/// Resting the pointer on + opened it: it folds once the pointer leaves
	/// both.
	hovered: bool,
	/// A held press opened it: the release's click opens no tab.
	held:    bool,
	/// The pointer is over + or the strip.
	over:    bool,
	/// The New tab button.
	button:  Option<NodeId>,
	/// Its icon: + while the strip is folded, [`LEAD`]'s while it is out.
	icon:    Option<IconHandle>,
	/// The strip.
	strip:   Option<NodeId>,
}

/// Fills `strip` with the blocks' icons but [`LEAD`]'s and wires New tab
/// button `button`, whose icon is `icon` ([`click`] stays its click
/// handler).
pub fn mount(ui: &mut Document, button: NodeId, icon: IconHandle, strip: NodeId) -> AddStrip {
	for (i, (key, block)) in icons().enumerate() {
		let (name, tip, glyph) = match block {
			Block::Omp => (Cow::Borrowed(key), Cow::Borrowed(key), tern_icons::Icon::AppOmp),
			Block::Command(command) => {
				let name = tr!(key);
				let tip = Cow::Owned(title(&name, command));
				(name, tip, command.icon())
			},
		};
		let btn = ui.create(Tag::Button);
		ui.append(strip, btn);
		ui!(patch ui, btn =>
			<button class="icon-btn tb-blk" style:--i={i} aria-label={name} title={tip}
				on:pointerdown={move |doc, ev| {
					let ev = ev.clone();
					super::defer_tracked(doc, move |app| panedrag::arm(app, Dragged::Block(block), &ev));
				}}
				on:click={move |doc, _| super::defer(doc, move |app| choose(app, block))}/>
		);
		IconHandle::mount(glyph, ui, btn);
	}
	// The pointer heading from + into the strip keeps + hovered on the way
	// (an inert, folded strip takes no pointer and holds nothing).
	ui.set_aim_host(strip, Some(button));
	ui.set_attr(strip, "id", "tb-blocks");
	ui.set_attr(strip, "inert", true);
	ui.set_attr(button, "aria-haspopup", "true");
	ui.set_attr(button, "aria-controls", "tb-blocks");
	ui.set_attr(button, "aria-expanded", "false");
	ui.on_layer_dismiss(strip, |doc| super::defer_tracked(doc, close));
	ui.on_event(button, EventKind::PointerDown, press);
	for kind in [EventKind::PointerUp, EventKind::PointerCancel] {
		ui.on_event(button, kind, |doc, _| super::defer_tracked(doc, stop_timer));
	}
	for node in [button, strip] {
		ui.on_event(node, EventKind::KeyDown, move |doc, ev| key(doc, button, strip, ev));
		ui.on_event(node, EventKind::PointerEnter, |doc, _| super::defer_tracked(doc, enter));
		ui.on_event(node, EventKind::PointerLeave, |doc, _| {
			super::defer_tracked(doc, |app| {
				app.tabbar.add.over = false;
				stop_timer(app);
				leave(app);
			});
		});
	}
	AddStrip { button: Some(button), icon: Some(icon), strip: Some(strip), ..AddStrip::default() }
}

/// Whether the strip is out.
pub const fn is_open(app: &Tern) -> bool {
	app.tabbar.add.open
}

/// A block's tooltip: its name, with its command's keys when it has some.
fn title(name: &str, command: Command) -> String {
	let keys = command.shortcut();
	if keys.is_empty() {
		name.to_owned()
	} else {
		format!("{name}  {keys}")
	}
}

/// A click on +: a new tab after the last one; while the strip is out, + is
/// [`LEAD`]'s icon, which it opens in a tab of its own.
pub fn click(app: &mut Tern, _: &mut Event) {
	if std::mem::take(&mut app.tabbar.add.held) {
		return;
	}
	if app.tabbar.add.open {
		choose(app, Block::Command(LEAD.1));
	} else {
		open_block(app, Block::Command(Command::NewTab), Landing::Tab);
	}
}

/// A press on +: the secondary button (⌃ on macOS) opens the strip now, the
/// primary one once held [`HOLD_MS`]; with the strip out, it may start
/// dragging [`LEAD`] as the strip's icons do.
fn press(doc: &mut Document, ev: &mut Event) {
	if ev.button == PointerButton::Secondary || (cfg!(target_os = "macos") && ev.mods.secondary) {
		ev.stop();
		super::defer_tracked(doc, |app| {
			app.tabbar.add.held = false;
			open(app, false);
		});
		return;
	}
	let ev = ev.clone();
	super::defer_tracked(doc, move |app| arm(app, &ev));
}

fn arm(app: &mut Tern, ev: &Event) {
	app.tabbar.add.held = false;
	stop_timer(app);
	if ev.button != PointerButton::Primary {
		return;
	}
	if app.tabbar.add.open {
		panedrag::arm(app, Dragged::Block(Block::Command(LEAD.1)), ev);
		return;
	}
	let Some(button) = app.tabbar.add.button else {
		return;
	};
	let timer = app.ui.after_for(button, HOLD_MS, |doc| {
		super::defer_tracked(doc, |app| {
			app.tabbar.add.timer = None;
			app.tabbar.add.held = true;
			open(app, false);
		});
	});
	app.tabbar.add.timer = Some(timer);
}

/// The pointer came over + or the strip: resting on + opens it after
/// [`HOVER_MS`].
fn enter(app: &mut Tern) {
	app.tabbar.add.over = true;
	if app.tabbar.add.timer.is_some() || app.tabbar.add.open {
		return;
	}
	let Some(button) = app.tabbar.add.button else {
		return;
	};
	let timer = app.ui.after_for(button, HOVER_MS, |doc| {
		super::defer_tracked(doc, |app| {
			app.tabbar.add.timer = None;
			if app.tabbar.add.over && !app.tabbar.add.open {
				open(app, true);
			}
		});
	});
	app.tabbar.add.timer = Some(timer);
}

/// The pointer left + or the strip: a hover-opened strip folds once the
/// pointer is over neither.
fn leave(app: &mut Tern) {
	if !app.tabbar.add.hovered || !app.tabbar.add.open {
		return;
	}
	let Some(button) = app.tabbar.add.button else {
		return;
	};
	app.ui.debounce(button, LEAVE_MS, |doc| {
		super::defer_tracked(doc, |app| {
			let add = &app.tabbar.add;
			if add.open && add.hovered && !add.over {
				close(app);
			}
		});
	});
}

/// Cancels the pending hold or hover timer.
fn stop_timer(app: &mut Tern) {
	let Some(timer) = app.tabbar.add.timer.take() else {
		return;
	};
	if let Some(button) = app.tabbar.add.button {
		app.ui.cancel_timer_for(button, timer);
	}
}

/// The blocks that can open now, in the strip's order: + ([`LEAD`]), then
/// the strip's icons.
fn shown(ui: &Document, button: NodeId, strip: NodeId) -> Vec<NodeId> {
	let icons = ui.children(strip).iter().copied();
	std::iter::once(button)
		.chain(icons.filter(|&n| !ui.has_class(n, "off")))
		.collect()
}

/// The side of + the strip opens on over the bar: the right where the bar is
/// empty that far, else the left where the tabs reach that far. `None` where
/// neither holds it or the tabs stand in a column: it then opens in the
/// bar's flow.
fn side(app: &mut Tern, button: NodeId, strip: NodeId) -> Option<Side> {
	let ui = &app.ui;
	if !ui.has_class(ui.root(), "tabs-h") || super::shell::layout(app) == Some(Layout::Rail) {
		return None;
	}
	// The icons come and go (`.off`) with what can open: measured now.
	let add = app.ui.rect(button).raw();
	let ui = &app.ui;
	let icons = shown(ui, button, strip);
	// Each icon and the 1px gap after it, in 8px of padding (`layouts.css`).
	let zoom = ui.node(strip).style().computed.zoom();
	let width = icons[1..]
		.iter()
		.map(|&icon| ui.box_size(icon).w + zoom)
		.sum::<f32>()
		+ 8.0 * zoom;
	let space = ui
		.children(super::tabbar::strip(app))
		.iter()
		.copied()
		.find(|&n| ui.has_class(n, "tb-sp") && ui.rendered(n));
	if space.is_some_and(|n| ui.rect_now(n).raw().right() - add.right() >= width) {
		return Some(Side::Right);
	}
	let tabs = ui.rect_now(super::tabbar::tabs_host(app)).raw();
	(add.x - tabs.x >= width).then_some(Side::Left)
}

/// Stretches the strip out of + (`hovered`: by resting the pointer on it),
/// + turning into [`LEAD`]. Input outside it and + folds it.
fn open(app: &mut Tern, hovered: bool) {
	stop_timer(app);
	let add = &app.tabbar.add;
	let (Some(button), Some(icon), Some(strip)) = (add.button, add.icon, add.strip) else {
		return;
	};
	let children = app.ui.children(strip).to_vec();
	for (&child, (_, block)) in children.iter().zip(icons()) {
		let available = match block {
			Block::Command(command) => command.available(app),
			#[cfg(desktop)]
			Block::Omp => app.session.agents.omp(),
			#[cfg(not(desktop))]
			Block::Omp => true,
		};
		app.ui.toggle_class(child, "off", !available);
	}
	if !app.tabbar.add.open {
		// Kept as it folds, so the bar never makes room for it on the way.
		let side = side(app, button, strip);
		let back = side == Some(Side::Left);
		app.ui.toggle_class(button, "back", back);
		app.ui.toggle_class(strip, "back", back);
		app.ui.toggle_class(strip, "over", side.is_some());
		app.ui.set_layer_anchor_sizing(
			strip,
			side.map(|prefer| AnchorPlacement {
				anchor: Anchor::Node(button),
				prefer,
				gap: 0.0,
				margin: 0.0,
			}),
			AnchorSizing::Fixed(Overflow::Prefer),
		);
	}
	let (key, lead) = LEAD;
	let name = tr!(key);
	icon.show(&mut app.ui, lead.icon());
	app.ui.add_class(button, "open");
	app.ui.add_class(strip, "open");
	app.ui.remove_attr(strip, "inert");
	app.ui.set_attr(button, "aria-expanded", "true");
	app.ui.set_attr(button, "aria-label", name.clone());
	app.ui.set_attr(button, "title", title(&name, lead));
	app.ui
		.show_top_layer(strip, LayerTier::Popover, InputTrap::None);
	app.ui.set_layer_light_dismiss(strip, Some(button));
	let add = &mut app.tabbar.add;
	add.hovered = hovered;
	if !add.open {
		add.open = true;
		app.edited();
	}
}

/// Folds the strip back into +, handing focus back to + if it was inside.
fn close(app: &mut Tern) {
	stop_timer(app);
	let add = &app.tabbar.add;
	let (Some(button), Some(icon), Some(strip)) = (add.button, add.icon, add.strip) else {
		return;
	};
	if !add.open {
		return;
	}
	app.ui.hide_top_layer(strip);
	let had_focus = app
		.ui
		.focused()
		.is_some_and(|f| app.ui.inclusive_ancestors(f).any(|n| n == strip));
	app.ui.remove_class(button, "open");
	app.ui.remove_class(strip, "open");
	app.ui.set_attr(strip, "inert", true);
	icon.show(&mut app.ui, Command::NewTab.icon());
	app.ui.set_attr(button, "aria-expanded", "false");
	app.ui
		.set_attr(button, "aria-label", tr!("stage.addstrip.new_tab"));
	app.ui.set_attr(button, "title", Command::NewTab.title());
	let add = &mut app.tabbar.add;
	add.open = false;
	add.hovered = false;
	if had_focus {
		app.ui.focus(button);
	}
	// An auto-hidden column it held out may go back in now.
	super::sidebar::sync(app);
	app.edited();
}

/// Keys on + and in the strip: ↓ or → on + opens it, focus staying on +
/// (now [`LEAD`]); while it is out, ← → move between + and the strip's icons
/// the way they stand, Home and End to the first and last, Esc folds it.
fn key(doc: &mut Document, button: NodeId, strip: NodeId, ev: &mut Event) {
	if !doc.has_class(strip, "open") {
		if matches!(ev.key, Some(Key::Down | Key::Right)) {
			ev.prevent();
			super::defer_tracked(doc, |app| open(app, false));
		}
		return;
	}
	let items = shown(doc, button, strip);
	let at = doc
		.focused()
		.and_then(|f| items.iter().position(|&n| n == f));
	let (on, back) = if doc.has_class(strip, "back") {
		(Key::Left, Key::Right)
	} else {
		(Key::Right, Key::Left)
	};
	let next = match (&ev.key, at) {
		(Some(Key::Escape), _) => {
			ev.prevent();
			ev.stop();
			super::defer_tracked(doc, close);
			return;
		},
		(Some(key), Some(i)) if *key == on => (i + 1) % items.len(),
		(Some(key), Some(i)) if *key == back => (i + items.len() - 1) % items.len(),
		(Some(Key::Home), Some(_)) => 0,
		(Some(Key::End), Some(_)) => items.len() - 1,
		_ => return,
	};
	ev.prevent();
	ev.stop();
	doc.focus(items[next]);
}

/// A block's icon chosen: the strip folds and the block opens in a new tab.
fn choose(app: &mut Tern, block: Block) {
	close(app);
	open_block(app, block, Landing::Tab);
}

/// A block's icon dropped on pane `pane`: the strip folds and the block
/// opens on that pane's `dir` side, as though it had focus (a git block
/// shows its checkout, a terminal starts in its directory).
pub fn land(app: &mut Tern, block: Block, pane: u64, dir: Dir) {
	close(app);
	app.session.focus(pane);
	open_block(app, block, Landing::Edge(dir));
}

/// A block's icon dropped on a card of a Workplane: the strip folds and the
/// block opens hanging off the sheet `card` is or hangs off, as though the
/// card had focus. The tile it opened, if it opened one.
pub fn hang(app: &mut Tern, block: Block, card: u64) -> Option<u64> {
	close(app);
	app.session.focus(card);
	open_block(app, block, Landing::Over);
	app.session
		.focus_id()
		.filter(|&pane| pane != card && app.session.tile(pane).is_some())
}

/// The terminal's icon dropped on Workplane `plane`: the strip folds and a
/// shell starts as a sheet at the free place nearest `at` of the plane, in
/// the Workplane's directory. The sheet, if the plane took one.
pub fn lay(app: &mut Tern, plane: u64, at: Vec2) -> Option<u64> {
	close(app);
	let cwd = app.session.pane(plane)?.dir.path.clone();
	app.session.dispatch(plane, Some(at), cwd, None)
}

/// Opens the block at `landing` rather than beside the focused pane or
/// right of the active tab.
fn open_block(app: &mut Tern, block: Block, landing: Landing) {
	app.session.nav.landing = landing;
	match block {
		Block::Command(command) => command.run(app),
		Block::Omp => {
			app.session.new_agent_block(String::from(DEFAULT_AGENT));
			app.render();
		},
	}
	app.session.nav.landing = Landing::Beside;
}

#[cfg(test)]
mod tests {
	use stencil_ui::{InputEvent, gfx::Rect};

	use super::*;
	use crate::{
		session::Session,
		settings::{AgentPlacement, Settings},
	};

	/// `tabs` named tabs in a `layout` bar 1000px wide, the last one open, at
	/// rest at 1000 ms.
	fn bar(layout: Layout, tabs: usize) -> Tern {
		let settings = Settings { layout, ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.ui.set_viewport(1000.0, 500.0, 1.0);
		for _ in 1..tabs {
			app.session.new_tab();
		}
		for tab in &mut app.session.tabs {
			tab.name = Some("logs from the staging host".into());
		}
		app.render();
		frame(&mut app, 1000.0);
		app
	}

	fn frame(app: &mut Tern, now: f64) {
		app.ui.update(now);
		super::super::tabbar::follow(app);
		app.drain_deferred();
	}

	/// The tabs' boxes, the strip's scroll offset and +'s box.
	fn places(app: &mut Tern) -> (Vec<Rect>, f32, Rect) {
		let host = super::super::tabbar::tabs_host(app);
		let tabs = super::super::tabbar::tab_nodes(app);
		let button = app.tabbar.add.button.expect("mounted");
		let tabs = tabs
			.into_iter()
			.map(|(_, n)| app.ui.rect(n).raw())
			.collect();
		(tabs, app.ui.node(host).scroll.x, app.ui.rect(button).raw())
	}

	#[test]
	fn the_strip_moves_neither_the_tabs_nor_the_button() {
		for (layout, tabs, back) in [
			(Layout::Tiles, 1, false),
			(Layout::Tiles, 8, true),
			(Layout::Float, 8, true),
			(Layout::Studio, 4, true),
			(Layout::Dock, 8, true),
		] {
			let mut app = bar(layout, tabs);
			let rest = places(&mut app);
			open(&mut app, false);
			for now in [1100.0, 2000.0] {
				frame(&mut app, now);
				assert_eq!(places(&mut app), rest, "{layout:?} with {tabs} tabs, open");
			}
			let (strip, add) = (app.tabbar.add.strip.expect("mounted"), rest.2);
			let out = app.ui.rect(strip).raw();
			let gap = if back {
				add.x - out.right()
			} else {
				out.x - add.right()
			};
			assert!(gap.abs() < 0.5 && out.w > 200.0, "{layout:?}: {out:?} beside {add:?}");
			let last = *app.ui.children(strip).last().expect("icons");
			let git = app.ui.rect(last).raw();
			assert!(
				out.contains_rect(&git) && (git.x < add.x) == back,
				"{layout:?}: the last icon shows whole, farthest from +: {git:?} in {out:?}"
			);
			close(&mut app);
			for now in [2060.0, 3000.0] {
				frame(&mut app, now);
				assert_eq!(places(&mut app), rest, "{layout:?} with {tabs} tabs, folding");
			}
		}
	}

	/// The new tab used to be revealed in the room the folding strip left,
	/// and the tabs jumped back as it went.
	#[test]
	fn a_block_chosen_in_a_full_bar_scrolls_the_tabs_once() {
		let mut app = bar(Layout::Tiles, 8);
		open(&mut app, false);
		frame(&mut app, 2000.0);
		choose(&mut app, Block::Command(LEAD.1));
		frame(&mut app, 2000.0);
		let (_, scroll, add) = places(&mut app);
		for now in [2060.0, 2200.0, 4000.0] {
			frame(&mut app, now);
			let (_, at, button) = places(&mut app);
			assert_eq!((at, button), (scroll, add), "at {now}");
		}
	}

	#[test]
	fn a_bar_too_narrow_for_the_strip_keeps_it_in_its_flow() {
		let mut app = bar(Layout::Float, 1);
		open(&mut app, false);
		frame(&mut app, 2000.0);
		let strip = app.tabbar.add.strip.expect("mounted");
		let (_, _, add) = places(&mut app);
		assert!(!app.ui.has_class(strip, "over"));
		assert!(app.ui.rect(strip).raw().x >= add.right() - 0.5);
	}

	#[test]
	fn the_arrows_follow_the_way_the_strip_opened() {
		for (tabs, on, back) in [(1, Key::Right, Key::Left), (8, Key::Left, Key::Right)] {
			let mut app = bar(Layout::Tiles, tabs);
			open(&mut app, false);
			frame(&mut app, 2000.0);
			let (button, strip) =
				(app.tabbar.add.button.expect("mounted"), app.tabbar.add.strip.expect("mounted"));
			let items = shown(&app.ui, button, strip);
			app.ui.focus(button);
			let mut press = |key: &Key| {
				app.ui.handle_input(InputEvent::KeyDown {
					key:      key.clone(),
					mods:     Default::default(),
					repeat:   false,
					physical: Default::default(),
				});
				app.ui.focused()
			};
			assert_eq!(press(&on), Some(items[1]), "{tabs} tabs");
			assert_eq!(press(&back), Some(button), "{tabs} tabs");
			assert_eq!(press(&back), items.last().copied(), "{tabs} tabs: round to the far end");
		}
	}

	#[test]
	fn omp_uses_the_strips_destination_even_with_another_default_agent() {
		let settings = Settings { agent_command: "other".into(), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		let shell = app.session.focus_id().expect("a shell");
		app.session.settings.agent_placement = AgentPlacement::Split;
		choose(&mut app, Block::Omp);
		assert_eq!(app.session.tabs.len(), 2);
		let omp = app.session.focused().expect("new tab");
		assert_eq!(omp.agent.command.as_deref(), Some("omp"));
		assert_eq!(app.session.tabs[0].root.leaves(), [shell]);

		app.session.settings.agent_placement = AgentPlacement::NewTab;
		app.session.select_tab(0);
		land(&mut app, Block::Omp, shell, Dir::Left);
		let split = app.session.focused().expect("new split");
		assert_eq!(split.agent.command.as_deref(), Some("omp"));
		assert_eq!(app.session.tabs.len(), 2);
		assert_eq!(app.session.tabs[0].root.leaves(), [split.id, shell]);
	}
}
