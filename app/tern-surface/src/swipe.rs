//! Throwing a node: the common prop `actions.swipe`
//! (`docs/src/protocol/input.md`, Throwing a node).
//!
//! A node with `actions.swipe: {left?, right?, up?, down?}` (class
//! `.sf-swipe`) follows a pointer that drags it: a mouse's or pen's primary
//! press, or a finger, moving past a few px (the dead zone, so a click inside
//! stays a click). While it follows (`.sf-swiping`) it moves with the
//! pointer and tilts with the horizontal drag (inline `translate` and
//! `rotate`, which leave the sheets their `transform`), and tells the sheets
//! how far it went: `--sf-swipe-x` / `--sf-swipe-y`, the drag over the
//! throw's threshold on each axis (signed, right and down positive, clamped
//! to ±[`MAX_PROGRESS`]), the same toward each side in `0..=1`
//! (`--sf-swipe-left`, `--sf-swipe-right`, `--sf-swipe-up`, `--sf-swipe-down`:
//! an `opacity` as it is, since sheets cannot compute numbers), and
//! `data-swipe` naming the side it is past the threshold toward, while that
//! side has an action.
//!
//! Released past the threshold toward a side with an action (or flicked
//! that way), it flies off that way, fading (`.sf-thrown`, `data-swipe`
//! kept), and then the action runs as a click's would: `{"ev":"action",
//! "id":<node>,"act":<side's action>}`. Under reduced motion the action runs
//! at once. The program removes the node when it hears it; one it keeps
//! comes back when a frame redraws it, or after [`SETTLE_MS`]. A release
//! short of it, toward a side without an action, a lost pointer, Escape or a
//! frame redrawing the node mid-drag springs it back home.

use stencil_hash::HashMap;
use stencil_kit::motion::{Keyframe, timing};
use stencil_math::Vec2;
use stencil_term::Node;
use stencil_ui::{
	Document, Event, EventKind, Key, Modifiers, NodeId, PointerButton, PointerType,
	anim::{AnimId, Fill},
	css::{Length, Property, TimingFunction, Transform},
};

use crate::{
	Haptic,
	props::Props,
	view::{Cx, Mounted, Output, State, run_act},
};

/// How far a mouse or pen press moves before the node follows (window px).
const DEAD: f32 = 6.0;
/// How far a finger moves before the node follows (window px).
const DEAD_TOUCH: f32 = 10.0;
/// The throw's threshold: this share of the node's size on the axis...
const THRESHOLD_SHARE: f32 = 0.4;
/// ...but at least this far (window px)...
const THRESHOLD_MIN: f32 = 56.0;
/// ...and at most this far (window px).
const THRESHOLD_MAX: f32 = 150.0;
/// A release this fast toward a side (window px per ms) throws it...
const FLICK: f32 = 0.6;
/// ...once the drag went this share of the threshold that way.
const FLICK_SHARE: f32 = 0.25;
/// How long a move may be ago and still give the release its speed (ms).
const FLICK_MS: f64 = 80.0;
/// The tilt a drag the node's width across gives it (degrees)...
const TILT: f32 = 18.0;
/// ...up to this much.
const MAX_TILT: f32 = 15.0;
/// The progress `--sf-swipe-x` / `--sf-swipe-y` stop at.
const MAX_PROGRESS: f32 = 1.5;
/// How long a thrown node flies off (ms).
const FLY_MS: f64 = 260.0;
/// How long a released node springs home (ms).
const SPRING_MS: f64 = 420.0;
/// How long a thrown node the program keeps stays gone before it comes
/// back (ms).
const SETTLE_MS: f64 = 1500.0;

/// A side a node is thrown toward.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
	Left,
	Right,
	Up,
	Down,
}

impl Side {
	const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Up, Self::Down];

	/// Its key in `actions.swipe`, and its `data-swipe`.
	const fn name(self) -> &'static str {
		match self {
			Self::Left => "left",
			Self::Right => "right",
			Self::Up => "up",
			Self::Down => "down",
		}
	}

	/// Its custom property: the drag toward it over the threshold, in
	/// `0..=1`.
	const fn var(self) -> &'static str {
		match self {
			Self::Left => "--sf-swipe-left",
			Self::Right => "--sf-swipe-right",
			Self::Up => "--sf-swipe-up",
			Self::Down => "--sf-swipe-down",
		}
	}

	/// The way it points (window axes: right and down positive).
	const fn unit(self) -> Vec2 {
		match self {
			Self::Left => Vec2::new(-1.0, 0.0),
			Self::Right => Vec2::new(1.0, 0.0),
			Self::Up => Vec2::new(0.0, -1.0),
			Self::Down => Vec2::new(0.0, 1.0),
		}
	}
}

/// A node's `actions.swipe`, by [`Side`] (in [`Side::ALL`]'s order).
#[derive(Clone, Default, PartialEq, Eq)]
struct Sides([Option<String>; 4]);

impl Sides {
	/// The action thrown toward `side`.
	fn act(&self, side: Side) -> Option<&str> {
		self.0[side as usize].as_deref()
	}

	/// Whether it throws up or down: a finger's vertical drag is the node's,
	/// not a scroll.
	const fn vertical(&self) -> bool {
		self.0[Side::Up as usize].is_some() || self.0[Side::Down as usize].is_some()
	}
}

/// A pointer's drag: where it began, where it is and how fast it goes.
#[derive(Clone, Copy, Debug)]
pub struct Track {
	/// Where the press was (window px).
	press: Vec2,
	/// Where the pointer is (window px).
	at:    Vec2,
	/// When it last moved (document ms).
	moved: f64,
	/// Its velocity (window px per ms).
	speed: Vec2,
}

impl Track {
	/// A press at `at` (window px), `now` (document ms).
	pub const fn new(at: Vec2, now: f64) -> Self {
		Self { press: at, at, moved: now, speed: Vec2::ZERO }
	}

	/// The pointer moved to `at`.
	pub fn follow(&mut self, at: Vec2, now: f64) {
		let dt = now - self.moved;
		if dt > 0.0 {
			#[expect(clippy::cast_possible_truncation, reason = "a frame's ms")]
			let v = (at - self.at) / dt as f32;
			// A pause forgets the speed before it; quick moves blend in.
			self.speed = if dt > FLICK_MS {
				v
			} else {
				self.speed * 0.3 + v * 0.7
			};
			self.moved = now;
		}
		self.at = at;
	}

	/// The drag so far (window px).
	pub fn drag(&self) -> Vec2 {
		self.at - self.press
	}

	/// The speed a release at `now` has: none after a pause.
	pub fn release(&self, now: f64) -> Vec2 {
		if now - self.moved > FLICK_MS {
			Vec2::ZERO
		} else {
			self.speed
		}
	}
}

/// The throw's threshold (window px) over a box `len` long.
pub fn reach(len: f32) -> f32 {
	(len * THRESHOLD_SHARE).clamp(THRESHOLD_MIN, THRESHOLD_MAX)
}

/// The view's nodes with `actions.swipe`, the one dragged, the one thrown.
#[derive(Default)]
pub struct Swipes {
	/// Their sides' actions, by node id.
	sides:  HashMap<String, Sides>,
	/// The node pressed or following the pointer.
	held:   Option<Held>,
	/// The node thrown, until the program removes it.
	thrown: Option<Thrown>,
	/// A node springing home, and its motion (a new drag stops it).
	spring: Option<(NodeId, AnimId)>,
}

/// A node pressed (armed) or following the pointer.
struct Held {
	/// The node's id.
	id:      String,
	/// Its element.
	el:      NodeId,
	/// The pointer's id.
	pointer: u32,
	/// A finger's.
	touch:   bool,
	/// Its drag.
	track:   Track,
	/// The throw's threshold on each axis (window px).
	reach:   Vec2,
	/// The node's width (window px), for its tilt.
	width:   f32,
	/// It passed the dead zone and follows the pointer.
	follows: bool,
	/// The side it is past the threshold toward (with an action).
	past:    Option<Side>,
}

impl Held {
	/// The drag so far (window px).
	fn drag(&self) -> Vec2 {
		self.track.drag()
	}

	/// The drag over the threshold, on each axis.
	fn progress(&self) -> Vec2 {
		let d = self.drag();
		Vec2::new(d.x / self.reach.x, d.y / self.reach.y)
	}

	/// The tilt the drag gives the node (degrees).
	fn tilt(&self) -> f32 {
		(self.drag().x / self.width.max(1.0) * TILT).clamp(-MAX_TILT, MAX_TILT)
	}
}

/// A thrown node, flying off and then waiting for the program to remove it.
struct Thrown {
	/// The node's id.
	id:    String,
	/// Its element.
	el:    NodeId,
	/// Its flight (filling: it stays gone).
	anim:  AnimId,
	/// Where it flew to: translation (own px) and tilt (degrees).
	to:    (Vec2, f32),
	/// The action, until it runs, and the modifiers the release held.
	act:   Option<(String, Modifiers)>,
	/// When the action runs (document ms).
	fires: f64,
	/// When it comes back unless the program removed it (document ms).
	until: f64,
}

/// Records node `node`'s `actions.swipe` (from the common props) and hooks
/// its pointer handlers once.
pub fn props(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	let id = node.id();
	let p = Props(node.props());
	let plain_card = cx.env.plain_ask && p.str("role") == Some(crate::ask_deck::CARD);
	if plain_card {
		let sw = &mut cx.st.chrome.swipe;
		if let Some((_, anim)) = sw.spring.take_if(|(el, _)| *el == m.el) {
			cx.ui.anim_cancel(anim);
		}
		if let Some(t) = sw.thrown.take_if(|t| t.el == m.el) {
			cx.ui.anim_cancel(t.anim);
			cx.ui.remove_class(m.el, "sf-thrown");
			cx.ui.remove_attr(m.el, "data-swipe");
		}
	}
	let sides = p
		.obj("actions")
		.filter(|_| !plain_card)
		.and_then(|a| a.obj("swipe"))
		.map(|s| {
			Sides(Side::ALL.map(|side| {
				s.str(side.name())
					.filter(|a| !a.is_empty())
					.map(str::to_owned)
			}))
		})
		.filter(|s| s.0.iter().any(Option::is_some));
	cx.ui.toggle_class(m.el, "sf-swipe", sides.is_some());
	cx.ui
		.toggle_class(m.el, "sf-swipe-pan-y", sides.as_ref().is_some_and(|s| !s.vertical()));
	let Some(sides) = sides else {
		if !cx.st.chrome.swipe.sides.is_empty() {
			cx.st.chrome.swipe.sides.remove(id);
		}
		return;
	};
	cx.st.chrome.swipe.sides.insert(id.to_owned(), sides);
	if m.swipes {
		return;
	}
	m.swipes = true;
	let key = id.to_owned();
	cx.on(m.el, EventKind::PointerDown, move |st, ui, ev| press(st, ui, &key, ev));
	let key = id.to_owned();
	cx.on(m.el, EventKind::PointerMove, move |st, ui, ev| follow(st, ui, &key, ev));
	let key = id.to_owned();
	cx.on(m.el, EventKind::PointerUp, move |st, ui, ev| release(st, ui, &key, ev));
	for kind in [EventKind::PointerCancel, EventKind::LostPointerCapture] {
		let key = id.to_owned();
		cx.on(m.el, kind, move |st, ui, _| {
			if st.chrome.swipe.held.as_ref().is_some_and(|h| h.id == key) {
				cancel(st, ui);
			}
		});
	}
	let key = id.to_owned();
	cx.on(m.el, EventKind::KeyDown, move |st, ui, ev| {
		if ev.key == Some(Key::Escape)
			&& st
				.chrome
				.swipe
				.held
				.as_ref()
				.is_some_and(|h| h.id == key && h.follows)
		{
			ev.stop();
			ev.prevent();
			cancel(st, ui);
		}
	});
}

/// A press on node `id`: arms its drag (a primary press of any pointer that
/// does not land in a control inside it).
fn press(st: &mut State, ui: &mut Document, id: &str, ev: &Event) {
	if !st.host.listens || ev.button != PointerButton::Primary {
		return;
	}
	let Some(el) = st.nodes.get(id).map(|m| m.el) else {
		return;
	};
	if let Some(h) = &st.chrome.swipe.held {
		// A node inside this one took the press.
		if h.id != id && !h.follows && ui.contains(h.el) && ui.ancestors(h.el).any(|n| n == el) {
			return;
		}
		// What is left of a press that never ended.
		cancel(st, ui);
	}
	let sw = &mut st.chrome.swipe;
	if !sw.sides.contains_key(id) || sw.thrown.as_ref().is_some_and(|t| t.id == id) {
		return;
	}
	if ui
		.closest(ev.target, "input,textarea,button,select,.sf-editor")
		.is_some_and(|c| ui.ancestors(c).any(|n| n == el))
	{
		return;
	}
	if let Some((spring_el, anim)) = sw.spring.take() {
		// Caught on its way home: it follows from where it shows.
		if spring_el == el {
			ui.anim_cancel(anim);
		} else {
			sw.spring = Some((spring_el, anim));
		}
	}
	let r = ui.rect(el).raw();
	st.chrome.swipe.held = Some(Held {
		id: id.to_owned(),
		el,
		pointer: ev.pointer.id,
		touch: ev.pointer.kind == PointerType::Touch,
		track: Track::new(Vec2::new(ev.x, ev.y), ui.now),
		reach: Vec2::new(reach(r.w), reach(r.h)),
		width: r.w,
		follows: false,
		past: None,
	});
}

/// The pointer moved over node `id`: past the dead zone the node follows it.
fn follow(st: &mut State, ui: &mut Document, id: &str, ev: &mut Event) {
	let now = ui.now;
	let Some(h) = st
		.chrome
		.swipe
		.held
		.as_mut()
		.filter(|h| h.id == id && h.pointer == ev.pointer.id)
	else {
		return;
	};
	h.track.follow(Vec2::new(ev.x, ev.y), now);
	if !h.follows {
		let dead = if h.touch { DEAD_TOUCH } else { DEAD };
		if h.drag().length() < dead {
			return;
		}
		h.follows = true;
		ui.deny_click();
		ui.set_pointer_capture(h.el);
		ui.add_class(h.el, "sf-swiping");
	}
	ev.prevent();
	ev.stop();
	show(st, ui);
}

/// The release over node `id`: a node that followed the pointer is thrown or
/// springs home (a press that never moved was a click).
fn release(st: &mut State, ui: &mut Document, id: &str, ev: &mut Event) {
	let Some(h) = st
		.chrome
		.swipe
		.held
		.take_if(|h| h.id == id && h.pointer == ev.pointer.id)
	else {
		return;
	};
	if !h.follows {
		return;
	}
	ev.prevent();
	ev.stop();
	let speed = h.track.release(ui.now);
	let side = st
		.chrome
		.swipe
		.sides
		.get(id)
		.and_then(|s| thrown_toward(h.progress(), speed, |side| s.act(side).is_some()));
	match side {
		Some(side) => throw(st, ui, &h, side, ev.mods),
		None => spring(st, ui, &h),
	}
}

/// The side a release with drag `progress` (over the threshold) and `speed`
/// throws toward: the one furthest past the threshold that `has` something
/// there, else a flick's (fast that way, and a little way there) when it does.
pub fn thrown_toward(
	progress: Vec2,
	speed: Vec2,
	has: impl Fn(Side) -> bool + Copy,
) -> Option<Side> {
	past(progress, has).or_else(|| {
		let side = if speed.x.abs() >= speed.y.abs() {
			if speed.x < 0.0 {
				Side::Left
			} else {
				Side::Right
			}
		} else if speed.y < 0.0 {
			Side::Up
		} else {
			Side::Down
		};
		let way = side.unit();
		(speed.dot(way) >= FLICK && progress.dot(way) >= FLICK_SHARE && has(side)).then_some(side)
	})
}

/// The side `has` something on that drag `progress` is furthest past the
/// threshold toward.
fn past(progress: Vec2, has: impl Fn(Side) -> bool) -> Option<Side> {
	Side::ALL
		.into_iter()
		.filter(|&s| has(s))
		.map(|s| (s, progress.dot(s.unit())))
		.filter(|&(_, p)| p >= 1.0)
		.max_by(|a, b| a.1.total_cmp(&b.1))
		.map(|(s, _)| s)
}

/// Puts the held node under the pointer, tilted, and tells the sheets how
/// far it went.
fn show(st: &mut State, ui: &mut Document) {
	let Some(h) = st.chrome.swipe.held.as_mut().filter(|h| h.follows) else {
		return;
	};
	let z = ui.zoom_of(h.el);
	let d = h.drag();
	let p = h.progress();
	ui.style(h.el)
		.set(
			Property::Translate,
			Transform::translate(Length::Px(z.local(d.x)), Length::Px(z.local(d.y))),
		)
		.set(Property::Rotate, Transform::rotate(h.tilt()))
		.var("--sf-swipe-x", p.x.clamp(-MAX_PROGRESS, MAX_PROGRESS))
		.var("--sf-swipe-y", p.y.clamp(-MAX_PROGRESS, MAX_PROGRESS));
	for side in Side::ALL {
		ui.style(h.el)
			.var(side.var(), p.dot(side.unit()).clamp(0.0, 1.0));
	}
	let side = st
		.chrome
		.swipe
		.sides
		.get(&h.id)
		.and_then(|s| past(p, |side| s.act(side).is_some()));
	if side != h.past {
		h.past = side;
		match side {
			Some(s) => ui.set_attr(h.el, "data-swipe", s.name()),
			None => ui.remove_attr(h.el, "data-swipe"),
		}
		if h.touch && side.is_some() {
			st.out.push(Output::Haptic(Haptic::Selection));
		}
	}
	st.dirty = true;
}

/// Takes the drag's inline translation, tilt and progress off `el`.
fn unstyle(ui: &mut Document, el: NodeId) {
	ui.style(el)
		.clear(Property::Translate)
		.clear(Property::Rotate)
		.clear_var("--sf-swipe-x")
		.clear_var("--sf-swipe-y");
	for side in Side::ALL {
		ui.style(el).clear_var(side.var());
	}
	ui.remove_class(el, "sf-swiping");
}

/// The keyframe of a node moved `by` (own px) and tilted `tilt` degrees,
/// at `opacity`.
fn pose(by: Vec2, tilt: f32, opacity: f32) -> Keyframe {
	Keyframe::new()
		.set(Property::Translate, Transform::translate(by.x, by.y))
		.set(Property::Rotate, Transform::rotate(tilt))
		.set(Property::Opacity, opacity)
}

/// Ends the drag under way: the node springs home.
fn cancel(st: &mut State, ui: &mut Document) {
	let Some(h) = st.chrome.swipe.held.take() else {
		return;
	};
	if h.follows {
		ui.release_pointer_capture();
		spring(st, ui, &h);
	}
}

/// Springs released node `h` from where it shows back home.
fn spring(st: &mut State, ui: &mut Document, h: &Held) {
	if !ui.contains(h.el) {
		return;
	}
	unstyle(ui, h.el);
	ui.remove_attr(h.el, "data-swipe");
	let z = ui.zoom_of(h.el);
	let d = h.drag();
	let from = Vec2::new(z.local(d.x), z.local(d.y));
	st.chrome.swipe.spring = Some((h.el, home(ui, h.el, pose(from, h.tilt(), 1.0))));
	st.dirty = true;
}

/// Glides `el` from keyframe `from` home, with a little bounce.
fn home(ui: &mut Document, el: NodeId, from: Keyframe) -> AnimId {
	#[expect(clippy::cast_possible_truncation, reason = "a spring's seconds")]
	let easing = TimingFunction::Spring { duration: (SPRING_MS / 1000.0) as f32, bounce: 0.2 };
	ui.animate(el, vec![from, pose(Vec2::ZERO, 0.0, 1.0)], timing(SPRING_MS, easing, Fill::None))
}

/// Throws released node `h` toward `side`: it flies off from where it
/// shows, and its action runs once it is gone (at once under reduced
/// motion).
fn throw(st: &mut State, ui: &mut Document, h: &Held, side: Side, mods: Modifiers) {
	let Some(act) = st
		.chrome
		.swipe
		.sides
		.get(&h.id)
		.and_then(|s| s.act(side))
		.map(str::to_owned)
	else {
		return;
	};
	unstyle(ui, h.el);
	ui.set_attr(h.el, "data-swipe", side.name());
	ui.add_class(h.el, "sf-thrown");
	let z = ui.zoom_of(h.el);
	let d = h.drag();
	let from = Vec2::new(z.local(d.x), z.local(d.y));
	// Well past its own size that way: out of whatever clips it.
	let r = ui.rect(h.el).raw();
	let far = z.local(r.w.max(r.h)) * 1.5;
	let to = from + side.unit() * far;
	let tilt = h.tilt();
	let spin = match side {
		Side::Left => tilt - 10.0,
		Side::Right => tilt + 10.0,
		Side::Up | Side::Down => tilt,
	};
	let anim = ui.animate(
		h.el,
		vec![pose(from, tilt, 1.0), pose(to, spin, 0.0)],
		timing(FLY_MS, TimingFunction::CubicBezier(0.3, 0.5, 0.6, 1.0), Fill::Forwards),
	);
	if h.touch {
		st.out.push(Output::Haptic(Haptic::Light));
	}
	let now = ui.now;
	let fires = if ui.reduced_motion { now } else { now + FLY_MS };
	st.chrome.swipe.thrown = Some(Thrown {
		id: h.id.clone(),
		el: h.el,
		anim,
		to: (to, spin),
		act: Some((act, mods)),
		fires,
		until: fires + SETTLE_MS,
	});
	if ui.reduced_motion {
		fire(st, ui);
	}
	st.dirty = true;
}

/// Runs the thrown node's action, once.
fn fire(st: &mut State, ui: &mut Document) {
	let Some((id, (act, mods))) = st
		.chrome
		.swipe
		.thrown
		.as_mut()
		.and_then(|t| Some((t.id.clone(), t.act.take()?)))
	else {
		return;
	};
	run_act(st, ui, &id, &act, mods);
}

/// Brings back the thrown node the program kept.
fn back(st: &mut State, ui: &mut Document) {
	let Some(t) = st.chrome.swipe.thrown.take() else {
		return;
	};
	if !ui.contains(t.el) {
		return;
	}
	ui.anim_cancel(t.anim);
	ui.remove_class(t.el, "sf-thrown");
	ui.remove_attr(t.el, "data-swipe");
	st.chrome.swipe.spring = Some((t.el, home(ui, t.el, pose(t.to.0, t.to.1, 0.0))));
	st.dirty = true;
}

/// Before the regions draw a new document: a drag whose node the frame
/// redraws (or drops) springs home, a thrown node the frame dropped is
/// done with and one it redraws after its action ran comes back.
pub fn sync(cx: &mut Cx<'_>) {
	let sw = &cx.st.chrome.swipe;
	if sw.sides.is_empty() && sw.held.is_none() && sw.thrown.is_none() {
		return;
	}
	let doc = cx.doc();
	let force = cx.st.look.force;
	// Whether node `id` is gone from the document, or drawn again.
	let state = |st: &State, id: &str| match (doc.get(id), st.nodes.get(id)) {
		(Some(node), Some(m)) => (false, force || Some(doc.subtree_epoch(node)) != m.subtree),
		_ => (true, true),
	};
	if let Some(h) = &cx.st.chrome.swipe.held
		&& state(cx.st, &h.id).1
	{
		cancel(cx.st, cx.ui);
	}
	if let Some(t) = &cx.st.chrome.swipe.thrown {
		match state(cx.st, &t.id) {
			(true, _) => cx.st.chrome.swipe.thrown = None,
			(false, true) if t.act.is_none() => back(cx.st, cx.ui),
			_ => {},
		}
	}
	cx.st
		.chrome
		.swipe
		.sides
		.retain(|id, _| doc.get(id).is_some());
}

/// Runs the thrown node's action once it flew off, and brings it back when
/// the program left it; returns when that is (document ms) while it waits.
pub fn tick(ui: &mut Document, st: &mut State, now: f64) -> Option<f64> {
	let t = st.chrome.swipe.thrown.as_ref()?;
	if t.act.is_some() {
		if now < t.fires {
			return Some(t.fires);
		}
		fire(st, ui);
	}
	let until = st.chrome.swipe.thrown.as_ref()?.until;
	if now < until {
		return Some(until);
	}
	back(st, ui);
	None
}

#[cfg(test)]
mod tests {
	use super::*;

	fn sides(left: bool, right: bool, up: bool) -> impl Fn(Side) -> bool + Copy {
		move |side| match side {
			Side::Left => left,
			Side::Right => right,
			Side::Up => up,
			Side::Down => false,
		}
	}

	#[test]
	fn a_release_throws_toward_the_side_furthest_past_its_threshold() {
		let all = sides(true, true, true);
		assert_eq!(thrown_toward(Vec2::new(1.2, -0.4), Vec2::ZERO, all), Some(Side::Right));
		assert_eq!(thrown_toward(Vec2::new(-1.0, 0.2), Vec2::ZERO, all), Some(Side::Left));
		// Past both: the further wins.
		assert_eq!(thrown_toward(Vec2::new(1.1, -1.4), Vec2::ZERO, all), Some(Side::Up));
		// Short of it, slow: home.
		assert_eq!(thrown_toward(Vec2::new(0.9, 0.0), Vec2::ZERO, all), None);
		// Past the threshold toward a side without an action: home.
		assert_eq!(thrown_toward(Vec2::new(0.0, 1.3), Vec2::ZERO, all), None);
		assert_eq!(thrown_toward(Vec2::new(-1.3, 0.0), Vec2::ZERO, sides(false, true, true)), None);
	}

	#[test]
	fn a_flick_throws_short_of_the_threshold_only_the_way_it_went() {
		let all = sides(true, true, true);
		let fast_right = Vec2::new(FLICK + 0.1, 0.0);
		assert_eq!(thrown_toward(Vec2::new(0.3, 0.0), fast_right, all), Some(Side::Right));
		// Barely moved: a flick needs some way.
		assert_eq!(thrown_toward(Vec2::new(0.1, 0.0), fast_right, all), None);
		// Flicked back toward home: no throw.
		assert_eq!(thrown_toward(Vec2::new(-0.5, 0.0), fast_right, all), None);
		// Too slow.
		assert_eq!(thrown_toward(Vec2::new(0.5, 0.0), Vec2::new(FLICK - 0.1, 0.0), all), None);
	}
}
