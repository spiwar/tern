//! Rearranging tabs by dragging them, in the tab bar ([`super::tabbar`])
//! and the vertical list ([`super::vtabs`]).
//!
//! A primary press on a tab arms a drag (a finger's does not: it scrolls
//! the list). Past [`THRESHOLD`] px of travel along the list the tab lifts
//! (`.lifted`, its list `.dragging`) and follows the pointer along its list —
//! across the tab bar, down the rail's tab bar and the vertical list — while
//! the tabs between its place and the one under it slide out of its way. The
//! release drops it there: the drag lets go, the session takes the new
//! order ([`Session::move_tab_to`]) and the list's own re-layout motion
//! carries each tab from where it showed into its place ([`shift`]), the
//! dropped one still a card over the tabs it passes until it lands
//! ([`carries`]). A tab that left its place is not selected by the
//! release, but the tab bar's let go in its own place (a click whose
//! pointer wandered) clicks as usual (the held tab takes the pointer,
//! `layouts.css`); Esc puts it back ([`cancel`]).
//!
//! A tab moves among its own session's tabs; under a filter it trades
//! places with the matching tabs it passes. In the vertical list it also
//! drops onto another session's group on its host, folded or empty too:
//! the group's head shows it takes the tab (`.drop`), and the release moves
//! the tab, whole, to the end of that session
//! ([`Session::move_tab_to_space`]). It leaves its own group only
//! [`CROSSING`] px past the group's end, so a drag that overshoots still
//! drops at the first or last place; from there each group it enters takes
//! it, and between groups the last one keeps it ([`other_group`]).
//!
//! Released more than [`EDGE`] px outside the window across the edge away
//! from its list (above or below a tab bar, left or right of a vertical
//! list), a tab tears off into a window of its own ([`windows::move_to`]):
//! the whole tab, splits and programs running on. Out there the held card
//! fades and a label at the window's edge names what the release does
//! (`.tearing`, [`tears`]). A tab that can't leave (the window's only one,
//! one that can't be handed off, no window to open) shows neither and
//! springs back into its place. Travel past the list's ends stays
//! reordering, even where it leaves the window.
//!
//! A session moves the same way in the vertical list: a press on its
//! group's head ([`arm_session`]) lifts the whole group, the other groups
//! of its host slide out of its way, and the drop gives the sessions the
//! new switcher order ([`Session::move_space_to`]), which the saved
//! structure keeps. A drag never folds the group whose head it pressed.
//!
//! The list's host holds the pointer while a press lasts, so a list
//! rebuilt under a drag (a title or a live dot changed) keeps it: [`sync`]
//! finds the tabs' new elements by id.
//!
//! [`Session::move_tab_to`]: crate::session::Session::move_tab_to
//! [`Session::move_tab_to_space`]: crate::session::Session::move_tab_to_space
//! [`Session::move_space_to`]: crate::session::Session::move_space_to

use stencil_i18n::tr;
use stencil_kit::{
	drag::{self, Arm, AutoScroll, Axis},
	motion::{Keyframe, spring_frames, timing},
};
use stencil_math::Vec2;
use stencil_ui::{
	Document, Event, EventKind, NodeId, PointerButton, TimerId, Zoom,
	anim::{AnimId, Fill},
	css::{Property, TimingFunction, Transform},
	gfx::Size,
	ui,
};

use super::{
	Tern,
	reactive::{self, Change, Phase, Reaction},
	tabbar, vtabs, windows,
};
use crate::{session::hosts::host_of, settings::Layout};

/// Pointer travel (px) before a press on a tab becomes a drag.
const THRESHOLD: f32 = 4.0;
/// How far (px) a held tab may travel past the first or last place.
const OVERDRAG: f32 = 8.0;
/// How far (px, at the list's zoom) past its own group's end a held side
/// tab goes before another session takes it: over the gap between groups
/// and well into the next one's head.
const CROSSING: f32 = 16.0;
/// How far (px) past the window's edge a held tab tears off, and how far
/// beside the vertical list another session still takes it: a reorder that
/// drifts off sideways stays one.
const EDGE: f32 = 32.0;
/// How long a landing card takes to fade back into a tab (ms), ending with
/// the motion carrying it: the `.landing` transitions (`layouts.css`,
/// `tabs.css`).
const CARD_FADE_MS: f64 = 200.0;

/// A tab list that drags run in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
	/// The tab bar's tabs (`.tb-tabs`): the current session's.
	Bar,
	/// The vertical list (`.tn-vt`): every session's, by group.
	Vertical,
}

/// What a drag moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
	/// A tab, among its session's tabs.
	Tab,
	/// A session's group in the vertical list, among its host's sessions.
	Session,
}

/// The tab drag under way.
#[derive(Debug, Default)]
pub struct TabDrag {
	/// The press, and once it lifted, the drag.
	press:   Option<Press>,
	/// While a drop re-renders: where each of its tabs' (or groups')
	/// elements showed relative to its place ([`shift`]).
	landing: Vec<(NodeId, Vec2)>,
	/// The dropped tab (or group) on its way into its place.
	landed:  Option<Landed>,
	/// Invisible top-layer sentinel active while a tab is lifted so Escape
	/// cancels through `TopLayer` / `KeyScope::Back`.
	layer:   Option<NodeId>,
}

/// A dropped tab (or session group) on its way into its place: it stays a
/// card over the elements it passes (`.lifted`, its list `.landing`),
/// fading back into a tab over the last [`CARD_FADE_MS`] of the motion
/// carrying it. Without it the drop leaves the tab transparent while the
/// tabs it passed slide under it.
#[derive(Debug)]
struct Landed {
	/// The list's host.
	host:   NodeId,
	/// The dropped element.
	node:   NodeId,
	/// How long the motion carrying it lasts (ms): its spring's, or the
	/// longest a list reported while the drop re-rendered ([`carries`]).
	ms:     f64,
	/// The timer of its next step (fading, then ending), once its motion
	/// runs.
	timer:  Option<TimerId>,
	/// The spring carrying it back into its own place, if it went back.
	spring: Option<AnimId>,
}

#[derive(Clone, Copy)]
struct RefreshSlots;

/// A press on a tab (or a session's head), and once it lifted, the drag.
#[derive(Debug)]
struct Press {
	/// The list it runs in.
	list:         List,
	/// What it moves.
	what:         What,
	/// The pressed tab's id, or the pressed session's.
	id:           u64,
	/// The tab's session, or the session itself.
	space:        u64,
	/// The session shown when armed. The vertical list can keep the
	/// dragged tab mounted even after the window switches sessions.
	shown_space:  u64,
	/// The pointer at the press (viewport px).
	start:        Vec2,
	/// The armed press and its movement threshold.
	arm:          Arm,
	/// The host's scroll offset when armed.
	scroll_start: f32,
	/// Edge-scroll state.
	scroll:       AutoScroll,
	/// The pointer now.
	at:           Vec2,
	/// The list runs down rather than across.
	vertical:     bool,
	/// The list's zoom (the frame's, `layouts.css`): slots and shifts are
	/// in its px, the pointer's travel is divided by it.
	zoom:         Zoom,
	/// Past the threshold: the tab follows the pointer.
	lifted:       bool,
	/// It left its place at some point: the release clicks nothing.
	moved:        bool,
	/// The session's tabs in the list (a session's drag: its host's
	/// groups), as laid out (measured on lifting and after a rebuild).
	slots:        Vec<Slot>,
	/// The held tab's slot.
	from:         usize,
	/// The slot it would drop into.
	to:           usize,
	/// The other session the tab left its own group for, whether or not it
	/// can take it ([`other_group`]).
	over:         Option<u64>,
	/// The other session it would move to instead, and its group's head
	/// (`.drop`).
	target:       Option<(u64, NodeId)>,
}

/// One tab's (or session group's) place in its list along the list's axis,
/// in the host's layout px at its zoom (what its tabs' transforms write).
#[derive(Clone, Copy, Debug)]
struct Slot {
	/// The tab's id, or the session's.
	id:    u64,
	/// Its element.
	node:  NodeId,
	/// Where its box starts.
	start: f32,
	/// How long its box is.
	size:  f32,
	/// How far it shows from there (the held tab: the pointer's travel;
	/// the others: out of its way, or 0).
	shift: f32,
}

impl Slot {
	/// Its box's center.
	fn center(&self) -> f32 {
		self.start + self.size / 2.0
	}
}

/// Makes `host`, the element holding `list`'s tabs, carry their drags: the
/// pointer's moves and release reach it while a press on a tab lasts.
pub fn attach(ui: &mut Document, host: NodeId, list: List) {
	ui.on_event(host, EventKind::PointerMove, move |doc, ev| {
		let (x, y) = (ev.x, ev.y);
		let held = doc.input().pressed() == Some(PointerButton::Primary);
		super::defer(doc, move |app| {
			if held {
				follow(app, list, x, y);
			} else if app.tab_drag.press.as_ref().is_some_and(|p| p.list == list) {
				cancel(app);
			}
		});
	});
	ui.on_event(host, EventKind::PointerUp, move |doc, ev| {
		let at = Vec2::new(ev.x, ev.y);
		super::defer(doc, move |app| {
			if let Some(p) = app.tab_drag.press.as_mut()
				&& p.lifted
				&& p.list == List::Vertical
				&& p.what == What::Tab
			{
				// Which session takes it is where it is let go, not the
				// last move.
				p.at = at;
				place(app);
			}
			drop_held(app, list, at);
		});
	});
	ui.on_event(host, EventKind::PointerCancel, |doc, _| {
		super::defer(doc, |app| {
			cancel(app);
		});
	});
	ui.on_action::<RefreshSlots>(host, |doc, _| {
		super::defer(doc, |app| {
			if app.tab_drag.press.as_ref().is_some_and(|p| p.lifted) {
				place(app);
			}
		});
		true
	});
}

/// A press on tab `tab` in `list`: a primary one (not ⌃ on a Mac, not a
/// finger or a pen that touches as one) arms a drag.
pub fn arm(app: &mut Tern, list: List, tab: u64, ev: &Event) {
	let Some(space) = app.session.tab_by_id(tab).map(|t| t.space) else {
		return;
	};
	start(app, list, What::Tab, tab, space, ev);
}

/// A press on session `space`'s group head in the vertical list: a primary
/// one (as [`arm`]) arms a drag of the whole group among its host's.
pub fn arm_session(app: &mut Tern, space: u64, ev: &Event) {
	if app.session.space_of(space).is_none() {
		return;
	}
	start(app, List::Vertical, What::Session, space, space, ev);
}

/// Arms a drag of `what` `id` (of session `space`) in `list` on press
/// `ev`, unless it is not a primary press (⌃ on a Mac, a finger or a pen
/// that touches as one).
fn start(app: &mut Tern, list: List, what: What, id: u64, space: u64, ev: &Event) {
	if ev.button != PointerButton::Primary
		|| (cfg!(target_os = "macos") && ev.mods.secondary)
		|| app.ui.direct(ev.pointer)
		// Deferred past the release: capture would be a no-op, leaving
		// an armed tab to lift on the next ordinary hover.
		|| app.ui.input().pressed() != Some(PointerButton::Primary)
	{
		return;
	}
	cancel(app);
	// The rail's tab bar is a column.
	let vertical = list == List::Vertical || super::shell::layout(app) == Some(Layout::Rail);
	let host = host(app, list);
	drag::capture(&mut app.ui, host);
	let zoom = app.ui.zoom_of(host);
	app.tab_drag.press = Some(Press {
		list,
		what,
		id,
		space,
		shown_space: app.session.space,
		start: Vec2::new(ev.x, ev.y),
		arm: Arm::new(
			Vec2::new(ev.x, ev.y),
			THRESHOLD,
			if vertical {
				Axis::Vertical
			} else {
				Axis::Horizontal
			},
		),
		scroll_start: app.ui.node(host).scroll[usize::from(vertical)],
		scroll: AutoScroll::default(),
		at: Vec2::new(ev.x, ev.y),
		vertical,
		zoom,
		lifted: false,
		moved: false,
		slots: Vec::new(),
		from: 0,
		to: 0,
		over: None,
		target: None,
	});
}

/// Where element `node` showed relative to its place while a drop
/// re-renders its list: the offset of the dragged tab it is, or of the
/// dragged session group it lies in.
///
/// `[x, y]` px at the list's zoom; zero for any other element and outside a
/// drop. The lists measure their elements' places with the drag let go
/// and carry them on from there.
pub fn shift(app: &Tern, node: NodeId) -> Vec2 {
	let landing = &app.tab_drag.landing;
	if landing.is_empty() {
		return Vec2::ZERO;
	}
	app.ui
		.inclusive_ancestors(node)
		.find_map(|n| landing.iter().find(|&&(at, _)| at == n))
		.map_or_default(|&(_, at)| at)
}

pub(in crate::view) fn install(app: &mut Tern) {
	let owner = tabbar::tabs_host(app);
	reactive::install::<TabDrag>(&mut app.ui, owner, ());
}

impl Reaction for TabDrag {
	type Props = ();

	const INPUTS: &'static [reactive::Input] = &[
		reactive::Input::Session,
		reactive::Input::Mode,
		reactive::Input::Pane,
		reactive::Input::Local,
	];
	const PHASE: Phase = Phase::Details;
	const SCREENS: bool = true;

	// Both lists have patched their rows. Re-measure a drag even if only
	// a label changed, or end it if its tab is no longer listed; and again
	// once the patch is laid out, since a row can change length without
	// changing element (a status line coming or going).
	fn react(app: &mut Tern, _: NodeId, _: &(), _: Change) {
		if app
			.tab_drag
			.press
			.as_ref()
			.is_some_and(|p| p.shown_space != app.session.space)
		{
			cancel(app);
		} else if let Some(list) = app
			.tab_drag
			.press
			.as_ref()
			.filter(|p| p.lifted)
			.map(|p| p.list)
		{
			place(app);
			let host = host(app, list);
			app.ui.after_layout(host, move |doc| {
				doc.emit(host, RefreshSlots);
			});
		}
	}
}

/// Whether a tab (or session) is lifted and following the pointer: a
/// focused terminal then leaves Esc to [`cancel`].
pub fn lifted(app: &Tern) -> bool {
	app.tab_drag.press.as_ref().is_some_and(|p| p.lifted)
}

/// Esc during a drag: the tab goes back to its place. False when none
/// runs (an unmoved press is forgotten too, and stays a click).
pub fn cancel(app: &mut Tern) -> bool {
	let Some(p) = app.tab_drag.press.take() else {
		return false;
	};
	let lifted = p.lifted;
	app.ui.release_pointer_capture();
	drag::finish(app, drag::Finish::Cancel(p), commit, cancel_press, None);
	lifted
}

/// `list`'s host.
const fn host(app: &Tern, list: List) -> NodeId {
	match list {
		List::Bar => tabbar::tabs_host(app),
		List::Vertical => vtabs::list(app),
	}
}

/// The elements a drag of `what` in session `space` moves among in `list`,
/// in order: the session's tabs by tab id, or its host's groups by space
/// id.
fn shown(app: &Tern, list: List, what: What, space: u64) -> Vec<(u64, NodeId)> {
	match (what, list) {
		(What::Session, List::Vertical) => vtabs::groups_of(app, host_of(space)),
		(What::Session, List::Bar) => Vec::new(),
		(What::Tab, List::Bar) if app.session.space == space => tabbar::tab_nodes(app),
		(What::Tab, List::Bar) => Vec::new(),
		(What::Tab, List::Vertical) => vtabs::rows_of(app, space),
	}
}

/// The other session `p`'s tab is held over in the vertical list: the one
/// whose group is level with the pointer, up to [`EDGE`] px beside the
/// list. Level with none (a gap, a list's end) it stays with the last one,
/// and it leaves its own group only [`CROSSING`] px past that one's end.
fn other_group(app: &Tern, p: &Press) -> Option<u64> {
	if p.list != List::Vertical || p.what != What::Tab {
		return None;
	}
	let list = app.ui.rect_now(vtabs::list(app)).raw();
	// Beside a window edge the reach is up to where the tab tears off.
	let width = app.ui.viewport.w;
	let left = if list.x < EDGE { 0.0 } else { list.x };
	let right = if list.right() > width - EDGE {
		width
	} else {
		list.right()
	};
	if p.at.x < left - EDGE || p.at.x > right + EDGE {
		return None;
	}
	let Some((space, _)) = vtabs::group_at(app, Vec2::new(list.center().x, p.at.y)) else {
		return p.over;
	};
	if space == p.space {
		return None;
	}
	if p.over.is_none()
		&& let Some(own) = vtabs::group(app, p.space)
	{
		let own = app.ui.rect_now(own.root).raw();
		let past = (own.y - p.at.y).max(p.at.y - own.bottom());
		if p.zoom.local(past) < CROSSING {
			return None;
		}
	}
	Some(space)
}

/// Shows that `target`'s group takes the held tab, and `p`'s last one no
/// longer.
fn aim(ui: &mut Document, p: &mut Press, target: Option<(u64, NodeId)>) {
	if p.target == target {
		return;
	}
	unaim(ui, p);
	if let Some((_, head)) = target {
		ui.add_class(head, "drop");
	}
	p.target = target;
}

/// Takes the mark off the group `p`'s tab was held over.
fn unaim(ui: &mut Document, p: &Press) {
	if let Some((_, head)) = p.target
		&& ui.contains(head)
	{
		ui.remove_class(head, "drop");
	}
}

/// The pointer moved over or held by `list`'s host: past the threshold the
/// pressed tab lifts, then follows. One pulled straight off its list lifts
/// where it would tear off.
fn follow(app: &mut Tern, list: List, x: f32, y: f32) {
	let viewport = app.ui.viewport;
	let Some(p) = app.tab_drag.press.as_mut().filter(|p| p.list == list) else {
		return;
	};
	p.at = Vec2::new(x, y);
	if !p.lifted {
		if !p.arm.advance(p.at) && !outside(viewport, p) {
			return;
		}
		p.lifted = true;
		end_landing(app);
		if list == List::Bar {
			// The strip's last motion would hold the tab where it plays.
			tabbar::end_motion(app);
		}
		let host = host(app, list);
		app.ui.add_class(host, "dragging");
		let body = app.ui.body();
		let layer = ui!(retain &mut app.ui, body =>
			<div class="tn-tabdrag-layer" aria-hidden="true"
				style="position:fixed;left:0;top:0;width:0;height:0;pointer-events:none">
				<span class="tn-tear">{tr!("stage.picker.new_window")}</span>
			</div>
		);
		app.ui
			.attach_component_sheets(layer, "tn-tabdrag", &[tabbar::TABS]);
		app.ui.show_top_layer(
			layer,
			stencil_ui::top_layer::LayerTier::Popover,
			stencil_ui::top_layer::InputTrap::None,
		);
		app.ui
			.set_layer_key_scope(layer, stencil_ui::top_layer::KeyScope::Back);
		app.ui.on_layer_dismiss(layer, |doc| {
			super::defer(doc, |app| {
				cancel(app);
			});
		});
		app.tab_drag.layer = Some(layer);
	}
	place(app);
	edge_scroll(app);
}

/// Keeps the scrollable tab strip moving while the pointer is near an edge.
fn edge_scroll(app: &mut Tern) {
	let Some(p) = app.tab_drag.press.as_ref().filter(|p| p.lifted) else {
		return;
	};
	let node = host(app, p.list);
	let rect = app.ui.rect(node).raw();
	let (point, start, size) = if p.vertical {
		(p.at[1], rect.y, rect.h)
	} else {
		(p.at[0], rect.x, rect.w)
	};
	let speed = drag::edge_speed(point, start, size, p.zoom.factor(), 24.0, 14.0);
	let p = app.tab_drag.press.as_mut().expect("press is still present");
	p.scroll
		.update(&mut app.ui, node, speed, |doc| super::defer(doc, scroll_tick));
}

/// One edge-scroll tick, followed by a new drop-position calculation.
fn scroll_tick(app: &mut Tern) {
	let Some(p) = app.tab_drag.press.as_mut() else {
		return;
	};
	let (speed, list, vertical) = (p.scroll.tick(), p.list, p.vertical);
	if speed == 0.0 {
		return;
	}
	let node = host(app, list);
	let axis = if vertical {
		Axis::Vertical
	} else {
		Axis::Horizontal
	};
	if drag::scroll_axis(&mut app.ui, node, speed, axis) {
		place(app);
	}
	edge_scroll(app);
}

/// Shows the held tab at the pointer and the tabs it passed out of its way,
/// measuring the list first when its elements or their places changed
/// (lifting, a rebuild, a row growing or shrinking); ends the drag when its
/// tab is no longer listed.
fn place(app: &mut Tern) {
	let Some(mut p) = app.tab_drag.press.take() else {
		return;
	};
	let nodes = shown(app, p.list, p.what, p.space);
	let host = host(app, p.list);
	let same = nodes.len() == p.slots.len()
		&& nodes.iter().zip(&p.slots).all(|(&(id, node), s)| {
			let now = measure(app, &p, host, id, node);
			id == s.id
				&& node == s.node
				&& (now.start - s.start).abs() < 0.5
				&& (now.size - s.size).abs() < 0.5
		});
	if !same {
		// What remains of the old elements (a closed tab's, fading out)
		// stops showing the drag.
		rest(&mut app.ui, &p.slots);
		let needs_layout = nodes.iter().any(|&(_, node)| {
			let s = app.ui.box_size(node);
			s.w <= 0.0 && s.h <= 0.0
		});
		if needs_layout {
			app.tab_drag.press = Some(p);
			app.ui.after_layout(host, move |doc| {
				doc.emit(host, RefreshSlots);
			});
			return;
		}
		p.slots = nodes
			.iter()
			.map(|&(id, node)| measure(app, &p, host, id, node))
			.collect();
		let Some(from) = p.slots.iter().position(|s| s.id == p.id) else {
			release(app, &p);
			return;
		};
		p.from = from;
		app.ui.add_class(p.slots[from].node, "lifted");
	}
	let along = usize::from(p.vertical);
	let scroll = app.ui.node(host).scroll[along] - p.scroll_start;
	let travel = p.zoom.local(p.at[along] - p.start[along] + scroll);
	let (from, held) = (p.from, p.slots[p.from]);
	// The list's extent from every slot: the first and last slot need not
	// be its ends (tabs measured while they move), and bounds taken from
	// them crossed.
	let (low, high) = p
		.slots
		.iter()
		.fold((held.start, held.start + held.size), |(lo, hi), s| {
			(lo.min(s.start), hi.max(s.start + s.size))
		});
	let offset =
		travel.clamp(low - held.start - OVERDRAG, high - (held.start + held.size) + OVERDRAG);
	p.to = drop_slot(&p.slots, from, offset);
	p.over = other_group(app, &p);
	let target = p
		.over
		.filter(|&space| host_of(space) == host_of(p.space))
		.and_then(|space| Some((space, vtabs::group(app, space)?.head)));
	aim(&mut app.ui, &mut p, target);
	let tearing = tears(app, &p);
	show_tearing(app, host, p.at, tearing);
	if p.over.is_some() && target.is_none() {
		// Another host's session cannot take it: it goes back.
		p.to = from;
	}
	// Over a session that takes it the card leaves its own group for the
	// pointer, but stays clear of the head that says so.
	let shown = target.map_or(offset, |(space, head)| {
		let head = measure(app, &p, host, space, head);
		travel.max(head.start + head.size - held.start)
	});
	if (p.to != from || target.is_some() || tearing) && !p.moved {
		// A drag now, so the release selects nothing.
		p.moved = true;
		app.ui.deny_click();
	}
	// The tabs it passed close up by its length and the gap between tabs.
	let gap = match p.slots.as_slice() {
		[a, b, ..] => (b.start - (a.start + a.size)).max(0.0),
		_ => 0.0,
	};
	let step = held.size + gap;
	let to = p.to;
	let axis: fn(f32) -> Transform = if p.vertical {
		Transform::translate_y
	} else {
		Transform::translate_x
	};
	for (j, slot) in p.slots.iter_mut().enumerate() {
		let shift = if j == from {
			shown
		} else if from < j && j <= to {
			-step
		} else if to <= j && j < from {
			step
		} else {
			0.0
		};
		if (shift - slot.shift).abs() < 0.01 && same {
			continue;
		}
		slot.shift = shift;
		if shift.abs() < 0.01 {
			app.ui.style(slot.node).clear(Property::Transform);
		} else {
			app.ui
				.style(slot.node)
				.set(Property::Transform, axis(shift));
		}
	}
	app.tab_drag.press = Some(p);
}

/// Tab (or group) `id`'s element `node` where the last layout placed it in
/// `host`, along the drag's axis, unshifted.
fn measure(app: &Tern, p: &Press, host: NodeId, id: u64, node: NodeId) -> Slot {
	let size = app.ui.box_size(node);
	let len = if p.vertical { size.h } else { size.w };
	Slot {
		id,
		node,
		start: p
			.zoom
			.local(app.ui.offset_in(node, host)[usize::from(p.vertical)]),
		size: p.zoom.local(len),
		shift: 0.0,
	}
}

/// The slot the tab in slot `from`, shown `offset` px from its place, drops
/// into: past every tab whose center its leading edge crossed (its start
/// heading for the list's start, its end for the end).
///
/// The leading edge, not the center: the held tab stops [`OVERDRAG`] px
/// past the list's ends, where the center of a tab longer than its
/// neighbor by more than that never reached the neighbor's.
fn drop_slot(slots: &[Slot], from: usize, offset: f32) -> usize {
	let held = slots[from];
	let (start, end) = (held.start + offset, held.start + held.size + offset);
	let after = slots[from + 1..]
		.iter()
		.take_while(|s| end > s.center())
		.count();
	let before = slots[..from]
		.iter()
		.rev()
		.take_while(|s| start < s.center())
		.count();
	from + after - before
}

/// The pointer was released over or held by `list`'s host at `at` (viewport
/// px): a drag drops its tab (or session) into the place under it, while a
/// tab released outside the window opens in a window of its own
/// ([`tear_off`]).
fn drop_held(app: &mut Tern, list: List, at: Vec2) {
	let Some(mut p) = app.tab_drag.press.take_if(|p| p.list == list) else {
		return;
	};
	p.at = at;
	if p.lifted && outside(app.ui.viewport, &p) {
		tear_off(app, &p);
		return;
	}
	drag::finish(app, drag::Finish::Commit(p), commit, cancel_press, None);
}

/// Whether `p` holds a tab more than [`EDGE`] px outside the window (its
/// `viewport`) across the edge away from its list (above or below a
/// horizontal list, left or right of a vertical one), where a release is no
/// reorder. Travel past the list's ends stays one.
fn outside(viewport: Size, p: &Press) -> bool {
	let (at, size) = if p.vertical {
		(p.at.x, viewport.w)
	} else {
		(p.at.y, viewport.h)
	};
	p.what == What::Tab && (at < -EDGE || at > size + EDGE)
}

/// Whether releasing `p` now tears its tab off into a new window: held
/// [`outside`], one that can be handed off and not the window's only one
/// (the window would stay behind with a fresh shell).
fn tears(app: &Tern, p: &Press) -> bool {
	outside(app.ui.viewport, p)
		&& app.session.tabs.len() > 1
		&& windows::can_open(app)
		&& app.session.can_hand_off_tab(p.id)
}

/// Shows whether a release tears the held tab off (`.tearing`): its card in
/// `host` fades, and the drag's layer names the new window at the edge of
/// this one nearest the pointer `at`.
fn show_tearing(app: &mut Tern, host: NodeId, at: Vec2, tearing: bool) {
	app.ui.toggle_class(host, "tearing", tearing);
	let Some(layer) = app.tab_drag.layer else {
		return;
	};
	app.ui.toggle_class(layer, "tearing", tearing);
	if tearing {
		let size = app.ui.viewport;
		app.ui
			.style(layer)
			.var("--tear-x", (at.x / size.w).clamp(0.0, 1.0))
			.var("--tear-y", (at.y / size.h).clamp(0.0, 1.0));
	}
}

/// A tab released [`outside`] the window moves whole to a new window (Move
/// tab to window… → New window), its programs running on. One that can't
/// springs back into its place, a toast saying why when it can't be handed
/// off.
fn tear_off(app: &mut Tern, p: &Press) {
	if tears(app, p) {
		release(app, p);
	} else {
		settle(app, p);
		if app.session.tabs.len() < 2 || !windows::can_open(app) {
			return;
		}
	}
	windows::move_to(app, windows::Moving::Tab(p.id), windows::Target::New);
}

/// Restores a canceled press without changing the session.
fn cancel_press(app: &mut Tern, p: Press) {
	if p.lifted {
		settle(app, &p);
	}
}

/// Commits a held tab or session to its target.
fn commit(app: &mut Tern, p: Press) {
	if !p.lifted {
		// A click: the tab's (or head's) own handlers take it.
		return;
	}
	let s = &app.session;
	let nth = (p.to != p.from)
		.then(|| p.slots.get(p.to))
		.flatten()
		.and_then(|target| match p.what {
			What::Tab => s
				.space_tabs(p.space)
				.iter()
				.position(|&i| s.tabs[i].id == target.id),
			What::Session => s
				.host_spaces(host_of(p.space))
				.iter()
				.position(|sp| sp.id == target.id),
		});
	if nth.is_none() && p.target.is_none() {
		settle(app, &p);
		return;
	}
	app.tab_drag.landing = offsets(app, &p);
	// The lists measure their new places without the drag's shifts: left
	// on through the render, they moved each element's place with it and
	// its motion started from where it stood before the drag.
	release(app, &p);
	keep_card(app, &p, None);
	match (p.what, p.target, nth) {
		(What::Tab, Some((space, _)), _) => {
			app.session.move_tab_to_space(p.id, space);
		},
		(What::Tab, None, Some(nth)) => app.session.move_tab_to(p.id, nth),
		(What::Session, _, Some(nth)) => app.session.move_space_to(p.id, nth),
		(_, _, None) => {},
	}
	app.render();
	app.tab_drag.landing.clear();
	touch_down(app);
}

/// The list's motion carries element `node` into its place over `ms` while
/// a drop re-renders it ([`shift`]): the dropped tab, or the group whose
/// head or row `node` is, stays a card for as long as that.
pub fn carries(app: &mut Tern, node: NodeId, ms: f64) {
	if app.tab_drag.landing.is_empty() {
		return;
	}
	let ui = &app.ui;
	if let Some(l) = app.tab_drag.landed.as_mut()
		&& ui.inclusive_ancestors(node).any(|n| n == l.node)
	{
		l.ms = l.ms.max(ms);
	}
}

/// Where `p`'s elements show relative to their places, in its list's px:
/// the held one under the pointer, the ones it passed out of its way or
/// still sliding there.
fn offsets(app: &mut Tern, p: &Press) -> Vec<(NodeId, Vec2)> {
	let host = host(app, p.list);
	let content = app.ui.rect(host).raw().origin() - app.ui.node(host).scroll;
	p.slots
		.iter()
		.map(|s| {
			let place = content + app.ui.offset_in(s.node, host);
			let at = app.ui.rect(s.node).raw().origin() - place;
			(s.node, Vec2::new(p.zoom.local(at.x), p.zoom.local(at.y)))
		})
		.collect()
}

/// Shows `slots`' elements still in the document in their places, unheld.
fn rest(ui: &mut Document, slots: &[Slot]) {
	for slot in slots {
		if ui.contains(slot.node) {
			ui.remove_class(slot.node, "lifted");
			ui.style(slot.node).clear(Property::Transform);
		}
	}
}

/// The `[x, y]` shift along the list's axis.
const fn axis_vector(vertical: bool, shift: f32) -> Vec2 {
	if vertical {
		Vec2::new(0.0, shift)
	} else {
		Vec2::new(shift, 0.0)
	}
}

/// Ends `p`'s drag: its tabs show in their places, unheld.
fn release(app: &mut Tern, p: &Press) {
	if let Some(layer) = app.tab_drag.layer.take()
		&& app.ui.contains(layer)
	{
		app.ui.hide_top_layer(layer);
		app.ui.remove(layer);
	}
	let mut scroll = p.scroll;
	scroll.stop(&mut app.ui);
	let host = host(app, p.list);
	app.ui.remove_class(host, "dragging");
	app.ui.remove_class(host, "tearing");
	unaim(&mut app.ui, p);
	rest(&mut app.ui, &p.slots);
}

/// [`release`]s `p`'s drag, the held tab springing back into its own place
/// from where it shows, a card over the tabs it passes ([`keep_card`]).
fn settle(app: &mut Tern, p: &Press) {
	release(app, p);
	let Some(held) = p.slots.get(p.from).copied() else {
		return;
	};
	if !app.ui.contains(held.node) || held.shift.abs() < 0.5 {
		return;
	}
	let [dx, dy] = axis_vector(p.vertical, held.shift)
		.to_array()
		.map(f64::from);
	let (k, c) = tabbar::TAB_SPRING;
	let (keys, ms) = spring_frames(k, c, |x, _, _| {
		Keyframe::new().set(Property::Transform, Transform::translate(dx * (1.0 - x), dy * (1.0 - x)))
	});
	let anim = app
		.ui
		.animate(held.node, keys, timing(ms, TimingFunction::Linear, Fill::None));
	keep_card(app, p, Some((anim, ms)));
	touch_down(app);
}

/// Keeps `p`'s held element a card (`.lifted`, its list `.landing`) as it
/// lands, carried by `spring` (the animation and its ms) or by its list's
/// motion ([`carries`]), until [`touch_down`] ends it.
fn keep_card(app: &mut Tern, p: &Press, spring: Option<(AnimId, f64)>) {
	end_landing(app);
	let Some(node) = p
		.slots
		.get(p.from)
		.map(|s| s.node)
		.filter(|&n| app.ui.contains(n))
	else {
		return;
	};
	let host = host(app, p.list);
	app.ui.add_class(node, "lifted");
	app.ui.add_class(host, "landing");
	app.tab_drag.landed = Some(Landed {
		host,
		node,
		ms: spring.map_or(0.0, |(_, ms)| ms),
		timer: None,
		spring: spring.map(|(anim, _)| anim),
	});
}

/// Ends the landing card once the motion carrying it ends, or now when no
/// motion carries it.
fn touch_down(app: &mut Tern) {
	let Some(l) = app.tab_drag.landed.as_mut() else {
		return;
	};
	if l.ms <= 0.0 {
		end_landing(app);
		return;
	}
	// Solid while the tabs it passed slide out from under it; the motion's
	// tail is the card settling back into a tab.
	let fade_at = (l.ms - CARD_FADE_MS).max(0.0);
	l.timer = Some(app.ui.after_for(l.host, fade_at, |doc| {
		reactive::defer_tracked(doc, fade_card);
	}));
}

/// The landing card fades back into a tab (`.lifted` goes, its list's
/// `.landing` transitions carry it), then the landing ends.
fn fade_card(app: &mut Tern) {
	let Some(l) = app.tab_drag.landed.as_mut() else {
		return;
	};
	if app.ui.contains(l.node) {
		app.ui.remove_class(l.node, "lifted");
	}
	l.timer = Some(app.ui.after_for(l.host, CARD_FADE_MS, |doc| {
		reactive::defer_tracked(doc, |app| {
			if let Some(l) = app.tab_drag.landed.take() {
				unlift(&mut app.ui, l.host, l.node);
			}
		});
	}));
}

/// Ends the landing card now (a new drag lifts), stopping its spring.
fn end_landing(app: &mut Tern) {
	let Some(l) = app.tab_drag.landed.take() else {
		return;
	};
	if let Some(timer) = l.timer {
		app.ui.cancel_timer_for(l.host, timer);
	}
	if let Some(anim) = l.spring
		&& app.ui.contains(l.node)
	{
		app.ui.anim_cancel(anim);
	}
	unlift(&mut app.ui, l.host, l.node);
}

/// Takes the card look off a landed `node` and its list's `host`.
fn unlift(ui: &mut Document, host: NodeId, node: NodeId) {
	if ui.contains(node) {
		ui.remove_class(node, "lifted");
	}
	if ui.contains(host) {
		ui.remove_class(host, "landing");
	}
}

#[cfg(test)]
mod tests {
	use stencil_ui::{InputEvent, Modifiers, Pointer, gfx::Rect};

	use super::*;
	use crate::{session::Session, settings::Settings};

	/// A window whose session attaches as window `2` to a daemon of its own
	/// under `dir`, so it can open another window and hand a tab to it; its
	/// tab bar shows two tabs titled `names`, laid out at t = 1000 ms, and
	/// their ids.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn attached_window(dir: &std::path::Path, names: [&str; 2]) -> (Tern, [u64; 2]) {
		use std::time::{Duration, Instant};

		let socket = crate::daemon::private_socket(dir);
		let served = socket.clone();
		stencil_thread::Builder::new("tern-test-daemon", stencil_thread::Qos::User)
			.spawn(move || crate::daemon::serve(&served))
			.expect("daemon thread");
		let deadline = Instant::now() + Duration::from_secs(5);
		let (client, welcome) = loop {
			match crate::daemon::client::Client::connect_as(
				&socket,
				crate::daemon::wire::ClientKind::Window,
				"2",
			) {
				Ok(attached) => break attached,
				Err(error) => assert!(Instant::now() < deadline, "no daemon: {error}"),
			}
			std::thread::sleep(Duration::from_millis(5));
		};
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut session = Session::new(settings, dir.to_path_buf(), true);
		session.set_wake(stencil_thread::Wake::Noop);
		session.set_window_key(String::from("2"));
		session.attach(client, welcome);
		let mut app = Tern::new(session);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.session.new_tab();
		let [first, second] = ids(&app)[..] else {
			panic!("two tabs");
		};
		for (id, name) in [first, second].into_iter().zip(names) {
			app.session.name_tab(id, Some(name));
		}
		app.render();
		app.ui.update(1000.0);
		(app, [first, second])
	}

	/// A window whose tab bar shows two tabs titled `names`, laid out at
	/// t = 1000 ms, and their ids.
	fn window(names: [&str; 2]) -> (Tern, [u64; 2]) {
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.session.new_tab();
		let [first, second] = ids(&app)[..] else {
			panic!("two tabs");
		};
		for (id, name) in [first, second].into_iter().zip(names) {
			app.session.name_tab(id, Some(name));
		}
		app.render();
		app.ui.update(1000.0);
		(app, [first, second])
	}

	/// The current session's tab ids, in order.
	fn ids(app: &Tern) -> Vec<u64> {
		let s = &app.session;
		s.space_tabs(s.space)
			.into_iter()
			.map(|i| s.tabs[i].id)
			.collect()
	}

	/// Tab `id`'s button where it shows.
	fn shown(app: &mut Tern, id: u64) -> Rect {
		let (_, node) = tabbar::tab_nodes(app)
			.into_iter()
			.find(|&(tab, _)| tab == id)
			.expect("the tab shows");
		app.ui.rect(node).raw()
	}

	/// Presses the mouse at `(x, y)` and moves it along the row through
	/// `path`.
	fn lift(app: &mut Tern, (x, y): (f32, f32), path: &[f32]) {
		let (pointer, mods, button) = (Pointer::MOUSE, Modifiers::default(), PointerButton::Primary);
		send(app, InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		for &x in path {
			send(app, InputEvent::PointerMove { x, y, pointer, mods });
		}
	}

	/// Lets the mouse go at `(x, y)`.
	fn let_go(app: &mut Tern, (x, y): (f32, f32)) {
		let (pointer, mods, button) = (Pointer::MOUSE, Modifiers::default(), PointerButton::Primary);
		send(app, InputEvent::PointerUp { x, y, button, pointer, mods });
	}

	/// Hands `ev` to the window and runs the actions it deferred.
	fn send(app: &mut Tern, ev: InputEvent) {
		app.ui.handle_input(ev);
		app.drain_deferred();
	}

	#[test]
	fn switching_sessions_releases_a_lifted_vertical_tab_even_while_its_row_stays() {
		let (mut app, [first, _]) = window(["alpha", "beta"]);
		app.session.settings.tabs = crate::settings::TabOrientation::Vertical;
		app.render();
		app.ui.update(2000.0);
		app.ui.update(3000.0);
		let row = vtabs::row(&app, first).expect("tab in sidebar");
		let Vec2 { x, y } = app.ui.rect(row).raw().center();
		let (pointer, mods, button) = (Pointer::MOUSE, Modifiers::default(), PointerButton::Primary);
		send(&mut app, InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		send(&mut app, InputEvent::PointerMove { x, y: y + 24.0, pointer, mods });
		assert!(lifted(&app));
		app.session.new_space(Some(String::from("other")));
		app.render();
		// The tab springs back into its place as a landing card, which then
		// fades back into a row on the window's timers.
		for now in [4000.0, 5000.0] {
			app.ui.update(now);
			app.ui.run_callbacks();
			app.drain_deferred();
		}
		assert!(!lifted(&app));
		let row = vtabs::row(&app, first).expect("the old session is still listed");
		assert!(!app.ui.has_class(row, "lifted"));
	}

	/// Drags `tab`'s row onto session `space`'s group head in the vertical
	/// list, the last bit of the way without a move; returns the head and
	/// where the pointer is.
	fn drag_onto(app: &mut Tern, tab: u64, space: u64) -> (NodeId, Vec2) {
		let row = vtabs::row(app, tab).expect("listed");
		let Vec2 { x, y } = app.ui.rect(row).raw().center();
		let (_, group) = vtabs::groups_of(app, host_of(space))
			.into_iter()
			.find(|&(id, _)| id == space)
			.expect("listed");
		let to = Vec2::new(x, app.ui.rect(group).raw().y + 14.0);
		let (head_space, head) = vtabs::group_at(app, to).expect("the group's head");
		assert_eq!(head_space, space);
		let (pointer, mods, button) = (Pointer::MOUSE, Modifiers::default(), PointerButton::Primary);
		send(app, InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		send(app, InputEvent::PointerMove { x, y: y + 10.0, pointer, mods });
		send(app, InputEvent::PointerMove { x, y: to.y - 2.0, pointer, mods });
		assert!(lifted(app));
		(head, to)
	}

	/// The vertical list with `home` (two tabs) and two more sessions, the
	/// window on `home`: `other`, folded, and `remote`, on another host.
	fn grouped() -> (Tern, [u64; 2], [u64; 3]) {
		let (mut app, tabs) = window(["alpha", "beta"]);
		let home = app.session.space;
		let other = app.session.new_space(Some(String::from("other")));
		app.session.set_folded(other, true);
		let host = app.session.stage_host("me@devbox").expect("a host");
		app.session
			.set_host_state(host, crate::session::hosts::HostState::Connected);
		let remote = app.session.new_space_on(host, Some(String::from("remote")));
		app.session.switch_space(home);
		app.session.settings.tabs = crate::settings::TabOrientation::Vertical;
		app.render();
		app.ui.update(2000.0);
		app.ui.update(3000.0);
		(app, tabs, [home, other, remote])
	}

	#[test]
	fn a_side_tab_dropped_on_another_session_moves_to_its_end() {
		let (mut app, [first, second], [home, other, _]) = grouped();
		let (head, at) = drag_onto(&mut app, second, other);
		assert!(app.ui.has_class(head, "drop"));
		let_go(&mut app, (at.x, at.y));
		assert!(!app.ui.has_class(head, "drop"));
		let s = &app.session;
		assert_eq!(s.space, home, "the window stays on its session");
		assert_eq!(ids(&app), [first]);
		let moved = s.space_tabs(other).last().map(|&i| s.tabs[i].id);
		assert_eq!(moved, Some(second));
	}

	#[cfg(native)]
	#[test]
	fn only_the_held_side_tab_grows_to_its_title() {
		let (mut app, [first, second], [_, other, _]) = grouped();
		let long = "A title much longer than the side list is wide, which it cuts short";
		for tab in [first, second] {
			app.session.name_tab(tab, Some(long));
		}
		app.render();
		app.ui.update(4000.0);
		let width = |app: &mut Tern, tab| {
			let row = vtabs::row(app, tab).expect("listed");
			app.ui.rect(row).raw().w
		};
		let list = width(&mut app, second);
		let (_, at) = drag_onto(&mut app, second, other);
		app.ui.update(5000.0);
		assert_eq!(width(&mut app, first), list, "the others keep the list's width");
		let held = width(&mut app, second);
		assert!(held > list, "the held card shows its title: {held} of {list}");
		assert!(cancel(&mut app));
		let_go(&mut app, (at.x, at.y));

		// A title that fits leaves its card as wide as the list, whatever its
		// agent says it is doing.
		app.session.name_tab(second, Some("beta"));
		app.session.settings.tab_activity = true;
		let pane = app
			.session
			.tab_by_id(second)
			.expect("the tab")
			.focused_leaf();
		// "Running the checkout tests on every platform the release supports"
		let working = b"\x1b]7501;state=working:app=omp:msg=UnVubmluZyB0aGUgY2hlY2tvdXQgdGVzdHMgb24gZXZlcnkgcGxhdGZvcm0gdGhlIHJlbGVhc2Ugc3VwcG9ydHM=\x07";
		vtabs::tests::print_to(&mut app, pane, working);
		app.render();
		app.ui.update(6000.0);
		app.ui.run_callbacks();
		app.drain_deferred();
		let (_, at) = drag_onto(&mut app, second, other);
		app.ui.update(7000.0);
		assert_eq!(width(&mut app, second), list);
		let_go(&mut app, (at.x, at.y));
	}

	#[test]
	fn a_side_tab_stays_when_canceled_or_dropped_on_another_host() {
		let (mut app, tabs, [_, other, remote]) = grouped();
		let (head, at) = drag_onto(&mut app, tabs[1], other);
		assert!(cancel(&mut app));
		let_go(&mut app, (at.x, at.y));
		assert!(!app.ui.has_class(head, "drop"));
		assert_eq!(ids(&app), tabs);

		let (head, at) = drag_onto(&mut app, tabs[0], remote);
		assert!(!app.ui.has_class(head, "drop"));
		let_go(&mut app, (at.x, at.y));
		assert_eq!(ids(&app), tabs);
	}

	#[test]
	fn a_side_tab_let_go_over_another_sessions_row_goes_after_its_tabs() {
		let (mut app, [first, second], [home, other, _]) = grouped();
		app.session.set_folded(other, false);
		app.session.switch_space(other);
		app.session.new_tab();
		app.session.switch_space(home);
		app.render();
		app.ui.update(4000.0);
		app.ui.update(5000.0);
		let listed = |app: &Tern| -> Vec<u64> {
			let s = &app.session;
			s.space_tabs(other).iter().map(|&i| s.tabs[i].id).collect()
		};
		let mut tabs = listed(&app);
		let over = vtabs::row(&app, tabs[0]).expect("listed");
		let over = app.ui.rect(over).raw().center();
		let row = vtabs::row(&app, second).expect("listed");
		let Vec2 { x, y } = app.ui.rect(row).raw().center();
		let (pointer, mods, button) = (Pointer::MOUSE, Modifiers::default(), PointerButton::Primary);
		send(&mut app, InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		// No move over the other session before the release.
		send(&mut app, InputEvent::PointerMove { x, y: y - 10.0, pointer, mods });
		assert!(lifted(&app));
		let_go(&mut app, (over.x, over.y));
		tabs.push(second);
		assert_eq!(listed(&app), tabs);
		assert_eq!(ids(&app), [first]);
	}

	/// A head sliding to its new place takes the tab where it shows, not
	/// where the list already laid it out.
	#[test]
	fn a_moving_session_head_is_found_where_it_shows() {
		let (mut app, [first, _], [_, other, _]) = grouped();
		let below = app.session.new_space(Some(String::from("below")));
		app.session.set_folded(below, true);
		let home = app.session.spaces[0].id;
		app.session.switch_space(home);
		app.render();
		app.ui.update(4000.0);
		app.ui.update(5000.0);
		let (_, group) = vtabs::groups_of(&app, host_of(other))
			.into_iter()
			.find(|&(id, _)| id == other)
			.expect("listed");
		let at = app.ui.rect(group).raw().center();
		let index = app.session.tab_index(first).expect("open");
		app.session.close_tab(index);
		app.render();
		app.ui.update(5001.0);
		let was = app.ui.rect(group).raw();
		assert!(!was.contains(at), "the group is laid out higher up already");
		assert_eq!(vtabs::group_at(&app, at).map(|(space, _)| space), Some(other));
	}

	/// The release decides, even with no move since the pointer was over
	/// another session.
	#[test]
	fn a_side_tab_let_go_back_over_its_own_session_stays() {
		let (mut app, tabs, [_, other, _]) = grouped();
		let row = vtabs::row(&app, tabs[1]).expect("listed");
		let own = app.ui.rect(row).raw().center();
		drag_onto(&mut app, tabs[1], other);
		let_go(&mut app, (own.x, own.y));
		assert_eq!(ids(&app), tabs);
	}

	/// Session `space`'s group in the vertical list.
	fn group_rect(app: &mut Tern, space: u64) -> Rect {
		let group = vtabs::group(app, space).expect("listed");
		app.ui.rect(group.root).raw()
	}

	/// Between two groups the session the tab was held over last keeps it.
	#[test]
	fn a_side_tab_let_go_between_groups_goes_to_the_session_it_was_over() {
		let (mut app, [first, second], [home, other, _]) = grouped();
		let (head, at) = drag_onto(&mut app, second, other);
		let above = group_rect(&mut app, home).bottom();
		let gap = f32::midpoint(above, group_rect(&mut app, other).y);
		assert_eq!(vtabs::group_at(&app, Vec2::new(at.x, gap)), None, "no group shows there");
		let (pointer, mods) = (Pointer::MOUSE, Modifiers::default());
		send(&mut app, InputEvent::PointerMove { x: at.x, y: gap, pointer, mods });
		assert!(app.ui.has_class(head, "drop"));
		let_go(&mut app, (at.x, gap));
		assert_eq!(ids(&app), [first]);
		let s = &app.session;
		let moved = s.space_tabs(other).last().map(|&i| s.tabs[i].id);
		assert_eq!(moved, Some(second));
	}

	/// A side tab dragged a little past its own group's end, onto the next
	/// one's head, drops at the end of its own session.
	#[test]
	fn a_side_tab_that_overshoots_its_group_drops_at_its_end() {
		let (mut app, [first, second], [home, other, _]) = grouped();
		let row = vtabs::row(&app, first).expect("listed");
		let Vec2 { x, y } = app.ui.rect(row).raw().center();
		let to = group_rect(&mut app, other).y + 2.0;
		assert!(to - group_rect(&mut app, home).bottom() < CROSSING);
		let (head_space, head) = vtabs::group_at(&app, Vec2::new(x, to)).expect("a head");
		assert_eq!(head_space, other);
		let (pointer, mods, button) = (Pointer::MOUSE, Modifiers::default(), PointerButton::Primary);
		send(&mut app, InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		send(&mut app, InputEvent::PointerMove { x, y: to, pointer, mods });
		assert!(!app.ui.has_class(head, "drop"));
		let_go(&mut app, (x, to));
		assert_eq!(ids(&app), [second, first]);
	}

	/// A reorder that slips a little past the window's edge stays one.
	#[test]
	fn a_tab_dragged_just_past_the_window_edge_still_reorders() {
		let (mut app, [first, second]) = window(["alpha", "beta"]);
		let Vec2 { x, y } = shown(&mut app, first).center();
		let end = shown(&mut app, second).right();
		lift(&mut app, (x, y), &[x + 10.0, end]);
		let_go(&mut app, (end, 4.0 - EDGE));
		assert_eq!(ids(&app), [second, first]);
	}

	/// Whether the drag shows that a release opens a new window.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn shows_tearing(app: &Tern) -> bool {
		let layer = app.tab_drag.layer.expect("a lifted tab");
		let shows = app.ui.has_class(layer, "tearing");
		assert_eq!(app.ui.has_class(tabbar::tabs_host(app), "tearing"), shows);
		shows
	}

	/// The window's only tab never leaves it for a fresh shell: let go
	/// outside, it springs back.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	#[test]
	fn the_only_tab_released_outside_the_window_springs_back() {
		let dir = tempfile::tempdir().expect("tmp");
		let (mut app, [first, second]) = attached_window(dir.path(), ["alpha", "beta"]);
		let index = app.session.tab_index(second).expect("open");
		app.session.close_tab(index);
		app.render();
		app.ui.update(2000.0);
		app.ui.update(3000.0);
		assert!(app.session.can_hand_off_tab(first), "only its being alone keeps it");
		let Vec2 { x, y } = shown(&mut app, first).center();
		lift(&mut app, (x, y), &[x + 20.0]);
		let (pointer, mods) = (Pointer::MOUSE, Modifiers::default());
		send(&mut app, InputEvent::PointerMove { x: x + 20.0, y: 900.0, pointer, mods });
		assert!(!shows_tearing(&app));
		let_go(&mut app, (x + 20.0, 900.0));
		assert_eq!(ids(&app), [first]);
		assert!(app.tab_drag.landed.is_some(), "it springs back");
	}

	/// A tab that can't be handed off springs back when let go outside.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	#[test]
	fn a_tab_that_cannot_be_handed_off_springs_back() {
		let dir = tempfile::tempdir().expect("tmp");
		let (mut app, [first, second]) = attached_window(dir.path(), ["alpha", "beta"]);
		let pane = app.session.tab_by_id(first).expect("open").focus;
		app.session.pane_mut(pane).expect("a pane").exited = Some(1);
		assert!(!app.session.can_hand_off_tab(first));
		let Vec2 { x, y } = shown(&mut app, first).center();
		lift(&mut app, (x, y), &[x + 20.0]);
		let (pointer, mods) = (Pointer::MOUSE, Modifiers::default());
		send(&mut app, InputEvent::PointerMove { x: x + 20.0, y: 900.0, pointer, mods });
		assert!(!shows_tearing(&app));
		let_go(&mut app, (x + 20.0, 900.0));
		assert_eq!(ids(&app), [first, second]);
		assert!(app.tab_drag.landed.is_some(), "it springs back");
	}

	/// A tab let go outside the window away from its list springs back to
	/// its place when no window can open, instead of dropping at the list's
	/// end.
	#[test]
	fn a_tab_released_outside_the_window_stays_put_when_no_window_can_open() {
		let (mut app, [first, second]) = window(["alpha", "beta"]);
		assert!(!windows::can_open(&app), "the test window can't open another");
		let Vec2 { x, y } = shown(&mut app, first).center();
		let (pointer, mods, button) = (Pointer::MOUSE, Modifiers::default(), PointerButton::Primary);
		send(&mut app, InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		send(&mut app, InputEvent::PointerMove { x, y: 900.0, pointer, mods });
		assert!(lifted(&app));
		let_go(&mut app, (x, 900.0));
		// The tab springs back as a landing card, which then fades back into
		// a tab on the window's timers.
		for now in [2000.0, 3000.0, 4000.0] {
			app.ui.update(now);
			app.ui.run_callbacks();
			app.drain_deferred();
		}
		assert!(!lifted(&app));
		assert_eq!(ids(&app), [first, second], "the tab went back to its place");
	}

	/// A tab let go outside the window away from its list moves whole to a
	/// new window, its program running on, when the window can open one.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	#[test]
	fn a_tab_released_outside_the_window_opens_in_a_new_window() {
		let dir = tempfile::tempdir().expect("tmp");
		let (mut app, [first, second]) = attached_window(dir.path(), ["alpha", "beta"]);
		assert!(windows::can_open(&app), "the window can open another");
		assert!(app.session.can_hand_off_tab(first), "a local shell tab hands off");
		let Vec2 { x, y } = shown(&mut app, first).center();
		let (pointer, mods, button) = (Pointer::MOUSE, Modifiers::default(), PointerButton::Primary);
		send(&mut app, InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		send(&mut app, InputEvent::PointerMove { x, y: 900.0, pointer, mods });
		assert!(lifted(&app));
		assert!(shows_tearing(&app), "the tab shows that it will leave");
		send(&mut app, InputEvent::PointerMove { x, y, pointer, mods });
		assert!(!shows_tearing(&app), "back over the list it stays");
		let_go(&mut app, (x, 900.0));
		assert!(!lifted(&app));
		assert!(!app.ui.has_class(tabbar::tabs_host(&app), "tearing"));
		assert_eq!(ids(&app), [second], "the tab left this window for a new one");
	}

	/// A tab longer than the one before it, dragged onto it, takes its
	/// place: held where its travel stops, its center never reached the
	/// short tab's, and the drop kept the order.
	#[test]
	fn a_long_tab_dragged_onto_a_short_one_takes_its_place() {
		let (mut app, [short, long]) = window(["a", "SPLIT: Split branch commits into PRs"]);
		let (a, b) = (shown(&mut app, short), shown(&mut app, long));
		assert!(b.w > a.w + 2.0 * OVERDRAG, "the second tab is the longer one");
		let Vec2 { x, y } = b.center();
		let far = a.x - 100.0;
		lift(&mut app, (x, y), &[x - 10.0, far]);
		let_go(&mut app, (far, y));
		assert_eq!(ids(&app), [long, short]);
	}

	/// A side tab dropped where it shows lands there even when a row above
	/// it shrank while it was held: an agent's activity line went away
	/// as its report cleared, moving the rows up, and the boundaries
	/// between them moved with them.
	#[test]
	#[cfg(native)]
	fn a_report_clearing_mid_drag_moves_the_drop_boundaries_with_the_rows() {
		let settings = Settings {
			shell: String::from("/bin/sh"),
			tabs: crate::settings::TabOrientation::Vertical,
			tab_activity: true,
			..Settings::default()
		};
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let pane = app.session.focus_id().expect("a pane");
		// "Running the checkout tests"
		let working = b"\x1b]7501;state=working:app=omp:msg=UnVubmluZyB0aGUgY2hlY2tvdXQgdGVzdHM=\x07";
		vtabs::tests::print_to(&mut app, pane, working);
		app.session.new_tab();
		app.session.new_tab();
		let [agent, middle, held] = ids(&app)[..] else {
			panic!("three tabs");
		};
		app.render();
		app.ui.update(1000.0);
		app.ui.update(2000.0);
		let rect = |app: &mut Tern, id| {
			let row = vtabs::row(app, id).expect("listed");
			app.ui.rect(row).raw()
		};
		let (tall, from) = (rect(&mut app, agent), rect(&mut app, held));
		let Vec2 { x, y } = from.center();
		let (pointer, mods, button) = (Pointer::MOUSE, Modifiers::default(), PointerButton::Primary);
		send(&mut app, InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		send(&mut app, InputEvent::PointerMove { x, y: y - 8.0, pointer, mods });
		assert!(lifted(&app));

		vtabs::tests::print_to(&mut app, pane, b"\x1b]7501;state=done:app=omp\x07");
		app.ui.update(3000.0);
		app.ui.run_callbacks();
		app.drain_deferred();
		let short = rect(&mut app, agent);
		let shrank = tall.h - short.h;
		assert!(shrank > 10.0, "the agent's row lost its activity line");
		// How far up the held tab's top had to travel to pass the agent's
		// center when lifted, and how far now: release between the two.
		let (was, now) = (tall.center().y - from.y, short.center().y - (from.y - shrank));
		assert!(was < now);
		let to = y + f32::midpoint(was, now);
		send(&mut app, InputEvent::PointerMove { x, y: to, pointer, mods });
		let_go(&mut app, (x, to));
		assert_eq!(ids(&app), [held, agent, middle]);
	}

	/// The tabs a drop rearranged carry on from where they showed when it
	/// let go, the dropped one under the pointer and the one it passed
	/// partway out of its way: neither goes back to its place before the
	/// drag first.
	#[test]
	fn a_drop_carries_the_tabs_on_from_where_they_showed() {
		let (mut app, [first, second]) = window(["alpha", "beta"]);
		let (a, b) = (shown(&mut app, first), shown(&mut app, second));
		let Vec2 { x, y } = a.center();
		let end = b.right();
		lift(&mut app, (x, y), &[x + 10.0, end]);
		// The passed tab is partway through its slide out of the way.
		app.ui.update(1100.0);
		let held = [shown(&mut app, first), shown(&mut app, second)];
		let_go(&mut app, (end, y));
		app.ui.update(1100.0);
		assert_eq!(ids(&app), [second, first]);
		for (id, was) in [first, second].into_iter().zip(held) {
			let now = shown(&mut app, id);
			assert!((now.x - was.x).abs() < 1.0, "tab {id} jumped from {} to {}", was.x, now.x);
		}
	}
}
