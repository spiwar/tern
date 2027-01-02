//! Touch: what fingers do beyond the pointer events every pointer gets
//! ([`super::pointer`]).
//!
//! - The first finger presses like a mouse button (`PointerDown`, `:active`,
//!   focus, a field's caret) but never hovers, shows a tooltip, moves the
//!   cursor or starts a selection drag on touching down. Lifting it within the
//!   slop ([`crate::InputTuning::touch_slop`]) of where it touched down is a
//!   tap: `PointerUp` and `Click`. Touching down on a scroll container in
//!   momentum stops it, and that touch clicks nothing.
//! - Past the slop the finger pans the nearest scroll container that can move
//!   that way (else the nearest one that could on that axis, which
//!   rubber-bands), after a `PointerCancel` of the press — unless the document
//!   kept the press (a prevented `PointerDown` without
//!   [`crate::Document::let_press_pan`], a prevented `PointerMove`, or
//!   [`crate::Document::set_pointer_capture`]) or nothing scrolls there; then
//!   the moves go on as pointer moves and the lift clicks nothing (`:active`
//!   lets go then, unless the document kept the press from its start). A
//!   handler capturing the pointer or denying the click on a move (a drag of
//!   its own starting, within the slop or past it) takes the touch the same
//!   way: `:active` and the hold's press-in let go, no long press, no click.
//!   The pan runs through the trackpad scroll machinery (snap settles) with
//!   rubber-band overscroll, momentum and spring back ([`super::momentum`]).
//! - Held within the slop for [`crate::InputTuning::long_press_ms`], a press
//!   the document did not claim opens the context menu: a secondary
//!   `PointerDown` + `PointerUp` at the press target (the assistive
//!   `ShowContextMenu` path); in a text field no handler prevented it on, the
//!   host's edit menu ([`crate::Document::show_edit_menu`]). `:active` stays
//!   until the finger lifts, which clicks nothing. Meanwhile an element
//!   declaring `-stencil-hold` presses in under the finger and pops back as a
//!   handler takes the long press ([`super::hold`]).
//! - Held so over selectable text (where a mouse press would start a
//!   selection), the press selects the word there instead of opening the
//!   context menu; the finger's moves extend the selection by words, and its
//!   lift offers Copy: the host's edit menu beside the selection where it has
//!   one ([`crate::HostCaps::edit_menus`]), else the context menu at the lift.
//!   A view receiving [`TouchText`] actions shows a menu of its own instead.
//!   Where selections show handles ([`crate::HostCaps::selection_handles`]) and
//!   the host has no text interaction of its own
//!   ([`crate::HostCaps::text_interaction`]), a press held in a text field
//!   (which it focuses) or inside the focused input's host text
//!   ([`crate::HostText::frame`]) selects the word there the same way, its lift
//!   offering the field's edit menu (Copy, Cut, Paste, Select All); a double
//!   tap selects the word under it in either, or on selectable text, and its
//!   lift offers the menu too.
//! - Where the host's text interaction edits the focused field or host text
//!   ([`crate::Document::host_interacts`]), a press there (on the field, or
//!   inside the host text's frame) neither moves its caret nor long-presses:
//!   the host handles those touches. It still pans and taps. The press that
//!   focuses a field places its caret: the host has not seen that touch.
//! - Contacts on distinct controls arbitrate separately. A declared
//!   `data-gesture-drag` wins after slop on its axis (`x`, `y`, `both`) or
//!   direction (`left`, `right`, `up`, `down`), canceling its losing
//!   descendant. `data-gesture-edge="right"` (or `"left"`) makes a strip
//!   passive: taps, holds, and vertical scrolling go to the content underneath
//!   until an unclaimed horizontal drag in that direction wins. `"outset"`
//!   reserves an enlarged handle's area outside its border box for drags only:
//!   taps there still reach the content underneath. A mouse or pen press under
//!   a `data-gesture-drag` owner is judged the same way past the slop
//!   ([`crate::Document::gesture_won`] tells the owner it holds the press);
//!   edges are a finger's only, and trackpad scrolling is untouched.
//! - On one surface, a second finger turns the contact into a pinch:
//!   `PointerCancel` of the first finger's press (or the end of its pan), then
//!   `Magnify` and `Rotate` about the two fingers' centroid — `Began` at the
//!   element under it, which keeps the gesture, `Changed` as they move, `Ended`
//!   when either lifts (`Canceled` when the host cancels one). The second
//!   finger gets no pointer events of its own; further fingers, and the one
//!   left after a pinch, are ignored until every finger lifted.
//! - CSS `touch-action` (Pointer Events) takes those behaviors away where the
//!   first finger lands: what is allowed is the intersection of the values on
//!   the element and its ancestors. A pan needs `pan-x` / `pan-y` for its axis
//!   on every element from the press target up to the container it pans (else
//!   the moves go on as pointer moves, like a kept press); without `pinch-zoom`
//!   (as under `touch-action: none`), further fingers pinch nothing and are
//!   *raw*: each gets its own `PointerDown`, `PointerMove`s and `PointerUp` (or
//!   `PointerCancel`) at the element it touched down on, with no `:active`,
//!   focus, click or long press. A finger landing while another pointer (a pen)
//!   holds a press is raw too, so drawing surfaces see every contact
//!   ([`crate::input::InputState::raw_touches`]).
//! - Where pens touch the screen ([`crate::HostCaps::direct_pens`]), a pen
//!   pressed while no finger is down is such a contact as well: it taps, pans
//!   and long-presses as the first finger does and starts no selection drag,
//!   though it hovers and moves the cursor until it lifts, pans or is canceled;
//!   it never pinches (a finger landing during its press is raw), and while
//!   hovering it moves as a pointer.

use smallvec::SmallVec;

use super::{
	Drag, EventKind, Modifiers, Pointer, PointerButton, PointerType, ScrollPhase, TouchText, assist,
	dispatch::dispatch,
	edit, field, focus, gesture,
	handles::{self, Owner},
	host_text, momentum,
	pointer::{self, PointerInput},
	scroll, select,
};
use crate::{
	Document, NodeId, SelectionHandles,
	css::{Keyword, Property, Value},
	gfx::Vec2,
};

pub(crate) mod arena;

/// The `data-gesture-drag` owner around `target` (inclusive) declaring the
/// way a press traveled: `moved` is its start less where it is now. The
/// value is a whitespace-separated list of the ways it takes: axes (`x`,
/// `y`), directions (`left`, `right`, `up`, `down`) or `both`; a way it
/// leaves out (a row with no actions on that side) goes on to an owner
/// further out, or the pan.
pub(super) fn drag_owner(doc: &Document, target: NodeId, moved: Vec2) -> Option<NodeId> {
	let horizontal = moved.x.abs() > moved.y.abs();
	let axis = if horizontal { "x" } else { "y" };
	let direction = if horizontal {
		if moved.x < 0.0 { "right" } else { "left" }
	} else if moved.y < 0.0 {
		"down"
	} else {
		"up"
	};
	doc.inclusive_ancestors(target).find(|&n| {
		doc.attr(n, "data-gesture-drag")
			.and_then(|v| v.text())
			.is_some_and(|v| {
				v.split_whitespace()
					.any(|w| w == axis || w == direction || w == "both")
			})
	})
}

#[derive(Clone, Copy, Debug)]
enum EdgeDrag {
	Right,
	Left,
	Outset,
}

#[derive(Clone, Copy, Debug)]
struct Edge {
	strip: NodeId,
	drag:  EdgeDrag,
}

impl Edge {
	fn at(doc: &Document, hit: Option<NodeId>, pos: Vec2) -> Option<Self> {
		let strip = hit?;
		let val = doc.attr(strip, "data-gesture-edge")?.text()?;
		let drag = match val.as_ref() {
			"right" => EdgeDrag::Right,
			"left" => EdgeDrag::Left,
			"outset" => {
				let r = doc.rect_now(strip).raw();
				if pos.x >= r.x && pos.x < r.right() && pos.y >= r.y && pos.y < r.bottom() {
					return None;
				}
				EdgeDrag::Outset
			},
			_ => return None,
		};
		Some(Self { strip, drag })
	}

	/// The contact already moved past slop; directional edges also need
	/// that much travel on their own axis.
	fn takes(self, moved: Vec2, slop: f32) -> bool {
		match self.drag {
			EdgeDrag::Right => -moved.x > slop.max(moved.y.abs()),
			EdgeDrag::Left => moved.x > slop.max(moved.y.abs()),
			EdgeDrag::Outset => true,
		}
	}

	fn below(self, doc: &Document, hit: Option<NodeId>, pos: Vec2) -> Option<NodeId> {
		if hit == Some(self.strip) {
			crate::paint::hit_below(doc, pos.x, pos.y, self.strip)
		} else {
			hit
		}
	}
}

/// A finger on the screen.
#[derive(Clone, Copy, Debug)]
struct Contact {
	/// Pointer id.
	id:      u32,
	/// Last position, viewport CSS px.
	pos:     Vec2,
	/// The element it touched down on (the root when it hit nothing).
	target:  NodeId,
	/// A direction-matched edge shortcut, passive until it wins over a tap.
	edge:    Option<Edge>,
	/// Independent control landed on; native hosts must send subsequent
	/// contacts as pointers so the arena can compare their actual targets.
	control: Option<NodeId>,
	/// Its events go straight to `target`, outside the press machinery.
	raw:     bool,
	/// A pen ([`crate::HostCaps::direct_pens`]): fingers landing beside it are
	/// raw.
	pen:     bool,
}

/// What `touch-action` lets fingers do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Allowed {
	/// Panning on each axis (`pan-x`, `pan-y`).
	pan:   [bool; 2],
	/// Pinching (`pinch-zoom`).
	pinch: bool,
}

impl Allowed {
	/// `auto` (and `manipulation`): everything.
	const ALL: Self = Self { pan: [true; 2], pinch: true };

	/// What both allow.
	const fn and(self, other: Self) -> Self {
		Self {
			pan:   [self.pan[0] && other.pan[0], self.pan[1] && other.pan[1]],
			pinch: self.pinch && other.pinch,
		}
	}
}

impl Default for Allowed {
	fn default() -> Self {
		Self::ALL
	}
}

/// What `node`'s own `touch-action` allows (text nodes allow everything).
fn touch_action(doc: &Document, node: NodeId) -> Allowed {
	let n = doc.node(node);
	if n.is_text() {
		return Allowed::ALL;
	}
	match n.style.computed.get(Property::TouchAction) {
		Value::Keyword(Keyword::None) => Allowed { pan: [false; 2], pinch: false },
		Value::Keywords(list) => Allowed {
			pan:   [list.contains(&Keyword::PanX), list.contains(&Keyword::PanY)],
			pinch: list.contains(&Keyword::PinchZoom),
		},
		_ => Allowed::ALL,
	}
}

/// What fingers landing on `hit` may do: the intersection of `touch-action`
/// over it and its ancestors.
fn allowed_at(doc: &Document, hit: NodeId) -> Allowed {
	doc.inclusive_ancestors(hit)
		.fold(Allowed::ALL, |allowed, node| allowed.and(touch_action(doc, node)))
}

/// A pan in progress.
#[derive(Clone, Debug)]
struct Pan {
	/// The panning finger.
	id:      u32,
	/// The scroll container it pans.
	node:    NodeId,
	/// The finger's last position.
	last:    Vec2,
	/// Finger travel past the edges ([`momentum::drag`]).
	stretch: Vec2,
	/// Recent finger positions with their event times (the document's where
	/// the host gave none): a frame may move the document clock past a move
	/// before the lift that follows it arrives.
	samples: momentum::Tracker,
}

impl Pan {
	/// Scroll velocity when the finger lifts (CSS px per ms, scroll-delta
	/// convention: the opposite of the finger's).
	fn velocity(&self) -> Vec2 {
		self.samples.velocity().map(|v| -v)
	}
}

/// What the fingers are doing.
#[derive(Clone, Debug, Default)]
enum Mode {
	/// No finger down.
	#[default]
	Idle,
	/// The first finger presses, within the slop of `start`.
	Press {
		/// The finger.
		id:    u32,
		/// Where it touched down.
		start: Vec2,
	},
	/// The first finger's press moves on as pointer moves (the document
	/// kept it, or it long-pressed); its lift clicks nothing.
	Held {
		/// The finger.
		id: u32,
	},
	/// The first finger pans a scroll container.
	Pan(Pan),
	/// The fingers down are raw (one landed while another pointer held a
	/// press); later ones are too.
	Raw,
	/// Two fingers pinch and rotate.
	Pinch {
		/// The element holding the gesture.
		target: NodeId,
		/// The fingers' distance at the last step.
		span:   f32,
		/// Their angle (degrees, clockwise from the x axis) at the last step.
		angle:  f32,
	},
	/// A pinch ended; the fingers left are ignored until they lift.
	Done,
}

/// Touch contacts and what they are doing.
#[derive(Clone, Debug, Default)]
pub(super) struct TouchState {
	/// Fingers down (at most two tracked, besides raw ones), in touch-down
	/// order.
	contacts: SmallVec<[Contact; 2]>,
	/// What they are doing.
	mode:     Mode,
	/// What `touch-action` allows them, from where the first one landed.
	allowed:  Allowed,
	/// Document time the held press opens the context menu at.
	long_due: Option<f64>,
	/// The selection the first finger's long press (or double tap) made:
	/// its moves extend it, its lift offers the edit menu ([`offer_menu`]).
	select:   Option<Owner>,
}

impl TouchState {
	/// Document time the long press fires at, while one is pending.
	pub(super) const fn long_press_due(&self) -> Option<f64> {
		self.long_due
	}

	/// Whether further fingers of the touch sequence in progress are raw
	/// (see [`crate::input::InputState::raw_touches`]).
	pub(super) fn raw(&self) -> bool {
		!self.contacts.is_empty()
			&& (self.contacts.first().is_some_and(|c| c.control.is_some())
				|| !self.allowed.pinch
				|| matches!(self.mode, Mode::Raw)
				|| self.contacts.iter().any(|c| c.pen))
	}

	/// Whether pointer `id` is one of the contacts.
	pub(super) fn holds(&self, id: u32) -> bool {
		self.contacts.iter().any(|c| c.id == id)
	}

	/// Finger `id`'s press started a drag ([`crate::Document::start_drag`]):
	/// it opens no context menu and pans nothing, its moves going on as
	/// pointer moves.
	pub(super) fn dragging(&mut self, id: u32) {
		if matches!(self.mode, Mode::Press { id: pressing, .. } if pressing == id) {
			self.mode = Mode::Held { id };
			self.long_due = None;
		}
	}
}

/// The two tracked fingers' centroid, distance and angle (degrees).
fn span(contacts: &[Contact]) -> Option<(Vec2, f32, f32)> {
	let [a, b] = contacts else {
		return None;
	};
	let delta = b.pos - a.pos;
	Some((a.pos.midpoint(b.pos), delta.length(), delta.y.atan2(delta.x).to_degrees()))
}

/// `degrees` wrapped into `(-180, 180]`.
fn wrap(degrees: f32) -> f32 {
	let d = degrees.rem_euclid(360.0);
	if d > 180.0 { d - 360.0 } else { d }
}

/// Dispatches one pinch step (`Magnify` by `scale`, `Rotate` by `degrees`)
/// at `target` about `pos`; a `Changed` step skips what did not change.
fn pinch_step(
	doc: &mut Document,
	target: NodeId,
	pos: Vec2,
	scale: f32,
	degrees: f32,
	phase: ScrollPhase,
) -> bool {
	let changed = phase == ScrollPhase::Changed;
	let mut ran = false;
	if !changed || scale != 1.0 {
		let mut event = gesture::event(EventKind::Magnify, target, pos, phase);
		event.scale = scale;
		ran |= dispatch(doc, &mut event);
	}
	if !changed || degrees != 0.0 {
		let mut event = gesture::event(EventKind::Rotate, target, pos, phase);
		event.rotation = degrees;
		ran |= dispatch(doc, &mut event);
	}
	ran
}

/// The scroll container a finger dragging by `delta` (scroll-delta
/// convention) from `from` pans: the nearest one on the dominant axis that
/// can move that way, else the nearest one on that axis (which stretches);
/// the search stops at a scroll container whose `overscroll-behavior` on the
/// axis is not `auto` ([`scroll::stops_chain`], whether or not it has
/// anything to scroll), and at an element whose `touch-action` forbids
/// panning that axis (only containers below it may pan), and after `within`
/// ([`Document::let_press_pan`]).
fn pan_target(doc: &Document, from: NodeId, delta: Vec2, within: Option<NodeId>) -> Option<NodeId> {
	let axis = usize::from(delta[1].abs() >= delta[0].abs());
	let d = delta[axis];
	let moving = [axis == 0, axis == 1];
	let mut edge = None;
	for node in doc.inclusive_ancestors(from) {
		if !touch_action(doc, node).pan[axis] {
			return edge;
		}
		if let Some(s) = scroll::scroller(doc, node)
			&& s.user[axis]
			&& s.max[axis] > 0.0
		{
			let at = doc.node(node).scroll[axis];
			if (d > 0.0 && at < s.max[axis]) || (d < 0.0 && at > 0.0) {
				return Some(node);
			}
			edge.get_or_insert(node);
		}
		if within == Some(node) || scroll::stops_chain(doc, node, moving) {
			break;
		}
	}
	edge
}

/// Whether pointer input `p` goes through the touch rules: a finger's, or a
/// pen's where pens touch the screen ([`crate::HostCaps::direct_pens`]) — its
/// tip pressing (`down`) while no finger is down, else while it is a contact (a
/// hovering pen, or one that landed among fingers, is a pointer of its own).
pub(super) fn takes(doc: &Document, p: &PointerInput, down: bool) -> bool {
	match p.pointer.kind {
		PointerType::Touch => true,
		PointerType::Pen if down => {
			doc.direct(p.pointer)
				&& p.button == PointerButton::Primary
				&& doc.input.touch.contacts.is_empty()
		},
		PointerType::Pen => doc.input.touch.holds(p.pointer.id),
		PointerType::Mouse => false,
	}
}

impl Document {
	/// Whether `pointer` touches the screen it points at: a finger, or a pen
	/// where pens do ([`crate::HostCaps::direct_pens`]). Its presses follow
	/// the touch rules (a drag pans, a tap clicks, a hold opens the context
	/// menu or selects text, no selection drag on touching down), so views
	/// that pan, tap or select by themselves ask this rather than the
	/// pointer's kind.
	pub const fn direct(&self, pointer: Pointer) -> bool {
		match pointer.kind {
			PointerType::Touch => true,
			PointerType::Pen => self.host.caps.direct_pens,
			PointerType::Mouse => false,
		}
	}
}

/// A finger touched down over `hit` (`hit_at` hit-tests other points).
pub(super) fn down(
	doc: &mut Document,
	hit: Option<NodeId>,
	p: PointerInput,
	hit_at: &dyn Fn(&mut Document, f32, f32) -> Option<NodeId>,
) -> bool {
	let id = p.pointer.id;
	if doc.input.touch.contacts.iter().any(|c| c.id == id) {
		return false;
	}
	let edge = Edge::at(doc, hit, p.pos);
	let hit = edge.map_or(hit, |e| e.below(doc, hit, p.pos));
	let target = hit.unwrap_or_else(|| doc.root());
	let control = arena::owner(doc, target);
	if doc.input.touch.contacts.is_empty() {
		doc.input.touch.allowed = allowed_at(doc, target);
	}
	let pressed_by_other = doc
		.input
		.press
		.is_some_and(|press| press.pointer.id != id && doc.contains(press.target));
	let pen = p.pointer.kind == PointerType::Pen;
	let raw = doc.input.touch.contacts.iter().any(|c| c.pen)
		|| match doc.input.touch.mode {
			Mode::Raw => true,
			Mode::Idle => pressed_by_other,
			Mode::Done => false,
			_ => !doc.input.touch.allowed.pinch,
		};
	if raw {
		let touch = &mut doc.input.touch;
		touch
			.contacts
			.push(Contact { id, pos: p.pos, target, edge: None, control, raw: true, pen });
		if matches!(touch.mode, Mode::Idle) {
			touch.mode = Mode::Raw;
		}
		return pointer::raw(doc, EventKind::PointerDown, target, p);
	}
	let touch = &mut doc.input.touch;
	if touch.contacts.len() >= 2 {
		return false;
	}
	touch
		.contacts
		.push(Contact { id, pos: p.pos, target, edge, control, raw: false, pen });
	match std::mem::take(&mut touch.mode) {
		Mode::Idle => {
			let from = hit.unwrap_or_else(|| doc.root());
			let caught = momentum::catch(doc, from);
			doc.input.touch.mode = Mode::Press { id, start: p.pos };
			// Long presses where the host's text interaction handles touches
			// are the host's.
			let due = doc.now + doc.host.tuning.long_press_ms;
			doc.input.touch.long_due = (!host_owned(doc, target, p.pos)).then_some(due);
			let mut ran = pointer::down(doc, hit, p);
			if doc.input.press.is_some_and(|press| press.claimed) {
				doc.input.touch.long_due = None;
			}
			if caught && let Some(press) = &mut doc.input.press {
				press.no_click = true;
			}
			if p.clicks == 2 && doc.host.caps.selection_handles != SelectionHandles::None {
				ran |= double_tap(doc, p);
			}
			ran
		},
		Mode::Done => {
			doc.input.touch.mode = Mode::Done;
			false
		},
		mode => {
			// The second finger: the first one's press or pan ends, a pinch
			// begins.
			doc.input.touch.long_due = None;
			let first = doc.input.touch.contacts[0].id;
			let mut ran = match mode {
				Mode::Pan(pan) => {
					momentum::release(doc, pan.node, Vec2::ZERO, true);
					false
				},
				_ => pointer::cancel(doc, first),
			};
			let Some((centroid, span, angle)) = span(&doc.input.touch.contacts) else {
				return ran;
			};
			let target = hit_at(doc, centroid[0], centroid[1]).unwrap_or_else(|| doc.root());
			doc.input.touch.mode = Mode::Pinch { target, span, angle };
			ran |= pinch_step(doc, target, centroid, 1.0, 0.0, ScrollPhase::Began);
			ran
		},
	}
}

/// A finger moved over `hit`.
pub(super) fn moved(doc: &mut Document, hit: Option<NodeId>, p: PointerInput) -> bool {
	let id = p.pointer.id;
	let Some(contact) = doc.input.touch.contacts.iter_mut().find(|c| c.id == id) else {
		return false;
	};
	contact.pos = p.pos;
	let contact = *contact;
	let hit = contact.edge.map_or(hit, |e| e.below(doc, hit, p.pos));
	if contact.raw {
		return pointer::raw(doc, EventKind::PointerMove, contact.target, p);
	}
	if presses(doc, id) && !owns_press(doc, id) {
		// Another pointer took the press: this finger goes on raw.
		go_raw(doc, id);
		return pointer::raw(doc, EventKind::PointerMove, contact.target, p);
	}
	let slop = doc.host.tuning.touch_slop;
	match &mut doc.input.touch.mode {
		Mode::Press { id: pressing, start } if *pressing == id => {
			let start = *start;
			let moved = start - p.pos;
			if moved.length() <= slop {
				return press_move(doc, hit, p);
			}
			doc.input.touch.long_due = None;
			let press = doc
				.input
				.press
				.filter(|press| press.pointer.id == id && doc.contains(press.target));
			let kept =
				press.is_none_or(|press| (press.claimed && press.pans.is_none()) || press.explicit);
			let within = press.and_then(|press| press.pans);
			let drag = (!kept)
				.then(|| drag_owner(doc, contact.target, moved))
				.flatten()
				.filter(|&owner| {
					within.is_none_or(|within| doc.inclusive_ancestors(owner).any(|n| n == within))
				});
			if let Some(owner) = drag {
				pointer::award(doc, contact.target, owner, p);
				doc.input.touch.mode = Mode::Held { id };
				return pointer::moved(doc, hit, p);
			}
			if !kept
				&& within.is_none()
				&& let Some(edge) = contact.edge
				&& edge.takes(moved, slop)
				&& doc.contains(edge.strip)
				&& doc.layer_allows(edge.strip)
			{
				let mut ran = pointer::cancel(doc, id);
				let start = PointerInput { pos: start, clicks: 1, ..p };
				ran |= pointer::down(doc, Some(edge.strip), start);
				doc.deny_click();
				doc.input.touch.mode = Mode::Held { id };
				return pointer::moved(doc, Some(edge.strip), p) || ran;
			}
			let node = press
				.filter(|_| !kept)
				.and_then(|press| pan_target(doc, press.target, moved, within));
			let Some(node) = node else {
				// The document keeps the press: plain moves, no tap. Past the
				// slop it activates nothing, so it lets go of `:active`, unless
				// a handler took it from its start (a drag it runs and styles).
				doc.input.touch.mode = Mode::Held { id };
				if let Some(press) = &mut doc.input.press {
					press.no_click = true;
				}
				if !kept {
					super::set_chain(doc, super::ChainKind::Active, None);
				}
				return press_move(doc, hit, p);
			};
			pointer::cancel(doc, id);
			let stretch = momentum::grab(doc, node);
			let mut pan =
				Pan { id, node, last: start, stretch, samples: momentum::Tracker::default() };
			pan.samples.sample(doc.input.time.unwrap_or(doc.now), start);
			pan_to(doc, &mut pan, p.pos, ScrollPhase::Began);
			doc.input.touch.mode = Mode::Pan(pan);
			true
		},
		Mode::Held { id: holding } if *holding == id => press_move(doc, hit, p),
		Mode::Pan(pan) if pan.id == id => {
			let mut pan = pan.clone();
			pan_to(doc, &mut pan, p.pos, ScrollPhase::Changed);
			doc.input.touch.mode = Mode::Pan(pan);
			true
		},
		Mode::Pinch { target, span: last_span, angle: last_angle } => {
			let (target, last_span, last_angle) = (*target, *last_span, *last_angle);
			let Some((centroid, span, angle)) = span(&doc.input.touch.contacts) else {
				return false;
			};
			doc.input.touch.mode = Mode::Pinch { target, span, angle };
			let scale = if last_span > 0.0 && span > 0.0 {
				span / last_span
			} else {
				1.0
			};
			let degrees = wrap(angle - last_angle);
			pinch_step(doc, target, centroid, scale, degrees, ScrollPhase::Changed)
		},
		_ => false,
	}
}

/// Whether a handler captured the press of finger `id`
/// ([`Document::set_pointer_capture`]), and whether its click is denied
/// ([`Document::deny_click`], a move past the slop); `None` without that
/// press.
fn taken(doc: &Document, id: u32) -> Option<(bool, bool)> {
	doc.input
		.press
		.filter(|press| press.pointer.id == id)
		.map(|press| (press.explicit, press.no_click))
}

/// Dispatches the pressing finger's move as a pointer move. A handler that
/// takes the press with it — captures the pointer or denies the click, as a
/// drag of its own starts (a sheet or a row following the finger) — takes
/// the touch as a pan does: the press lets go of `:active` (and the hold's
/// press-in), opens no context menu, and its lift clicks nothing.
fn press_move(doc: &mut Document, hit: Option<NodeId>, p: PointerInput) -> bool {
	let id = p.pointer.id;
	let before = taken(doc, id);
	let ran = pointer::moved(doc, hit, p);
	if let (Some((captured, denied)), Some((capturing, denying))) = (before, taken(doc, id))
		&& ((capturing && !captured) || (denying && !denied))
	{
		super::set_chain(doc, super::ChainKind::Active, None);
		doc.input.touch.long_due = None;
		if matches!(doc.input.touch.mode, Mode::Press { id: pressing, .. } if pressing == id) {
			doc.input.touch.mode = Mode::Held { id };
		}
		if let Some(press) = &mut doc.input.press {
			press.no_click = true;
			let (target, owner) = (press.target, press.capture);
			if capturing && !captured {
				return pointer::cancel_loser(doc, target, owner, p) || ran;
			}
		}
	}
	ran
}

/// Whether finger `id` is the one pressing (`Press` or `Held`).
const fn presses(doc: &Document, id: u32) -> bool {
	match doc.input.touch.mode {
		Mode::Press { id: pressing, .. } | Mode::Held { id: pressing } => pressing == id,
		_ => false,
	}
}

/// Whether finger `id` holds the document's press.
fn owns_press(doc: &Document, id: u32) -> bool {
	doc.input.press.is_some_and(|press| press.pointer.id == id)
}

/// Finger `id`, whose press another pointer took, goes on raw; so do the
/// fingers that land after it.
fn go_raw(doc: &mut Document, id: u32) {
	let touch = &mut doc.input.touch;
	if let Some(contact) = touch.contacts.iter_mut().find(|c| c.id == id) {
		contact.raw = true;
	}
	touch.mode = Mode::Raw;
	touch.long_due = None;
}

/// Pans by the finger's move to `pos`.
fn pan_to(doc: &mut Document, pan: &mut Pan, pos: Vec2, phase: ScrollPhase) {
	let delta = pan.last - pos;
	pan.last = pos;
	pan.samples.sample(doc.input.time.unwrap_or(doc.now), pos);
	momentum::drag(doc, pan.node, delta, &mut pan.stretch, phase);
}

/// Ends the pinch at `target` with `phase` (the fingers left are ignored).
fn end_pinch(doc: &mut Document, target: NodeId, phase: ScrollPhase) -> bool {
	let pos = span(&doc.input.touch.contacts).map_or_else(
		|| doc.input.touch.contacts.first().map_or_default(|c| c.pos),
		|(centroid, ..)| centroid,
	);
	pinch_step(doc, target, pos, 1.0, 0.0, phase)
}

/// Forgets finger `id`; back to idle once none is left.
fn lift(doc: &mut Document, id: u32) {
	let touch = &mut doc.input.touch;
	touch.contacts.retain(|c| c.id != id);
	if touch.contacts.is_empty() {
		touch.mode = Mode::Idle;
		touch.long_due = None;
		touch.select = None;
	}
}

/// Whether touch selections in fields and host text are the document's:
/// it shows their handles and the host has no text interaction of its own.
fn touch_selects(doc: &Document) -> bool {
	!doc.host.caps.text_interaction && doc.host.caps.selection_handles != SelectionHandles::None
}

/// The focused input whose host text a press on `target` at viewport point
/// `pos` lands in: inside the text's frame, and on the element drawing it (or
/// one holding that) rather than on what lies over it, as a menu does.
pub(super) fn host_frame(doc: &Document, target: NodeId, pos: Vec2) -> Option<NodeId> {
	let node = doc.input.focused?;
	let text = doc.host_text(node)?;
	let within = |inner, outer| doc.inclusive_ancestors(inner).any(|n| n == outer);
	(handles::inside(text.frame, pos)
		&& (within(target, text.element) || within(text.element, target)))
	.then_some(node)
}

/// Whether the host's text interaction takes a touch at viewport point `pos`
/// ([`Document::host_takes_touch`]), judged by what a finger there presses.
pub(super) fn host_takes(doc: &Document, pos: Vec2) -> bool {
	let hit = doc.hit_test(pos.x, pos.y);
	let hit = Edge::at(doc, hit, pos).map_or(hit, |edge| edge.below(doc, hit, pos));
	host_owned(doc, hit.unwrap_or_else(|| doc.root()), pos)
}

/// Whether a finger pressing `target` at viewport point `pos` presses where
/// the host's text interaction handles touches: on the focused input it
/// edits ([`Document::host_interacts`]), or inside its host text's frame.
pub(super) fn host_owned(doc: &Document, target: NodeId, pos: Vec2) -> bool {
	doc.input
		.focused
		.filter(|&node| doc.host_interacts(node))
		.is_some_and(|node| {
			host_frame(doc, target, pos) == Some(node)
				|| doc.inclusive_ancestors(target).any(|n| n == node)
		})
}

/// The first finger's second tap in a row pressed (where selections show
/// handles): inside the focused input's host text, it selects the word
/// there; its lift offers the edit menu over the selection the press made
/// (a word in a field or selectable text, [`pointer`]'s default action).
/// Returns whether text was selected.
fn double_tap(doc: &mut Document, p: PointerInput) -> bool {
	let Some(press) = doc
		.input
		.press
		.filter(|press| press.pointer.id == p.pointer.id && !press.claimed)
	else {
		return false;
	};
	if touch_selects(doc)
		&& let Some(node) = host_frame(doc, press.target, p.pos)
		&& host_text::select_word(doc, node, p.pos).is_some()
	{
		doc.input.touch.select = Some(Owner::Host(node));
		return true;
	}
	doc.input.touch.select = handles::selected(doc);
	doc.input.touch.select.is_some()
}

/// A finger lifted over `hit`.
pub(super) fn up(doc: &mut Document, hit: Option<NodeId>, p: PointerInput) -> bool {
	let id = p.pointer.id;
	let Some(contact) = doc
		.input
		.touch
		.contacts
		.iter()
		.find(|c| c.id == id)
		.copied()
	else {
		return false;
	};
	if contact.raw || (presses(doc, id) && !owns_press(doc, id)) {
		lift(doc, id);
		return pointer::raw(doc, EventKind::PointerUp, contact.target, p);
	}
	let hit = contact.edge.map_or(hit, |e| e.below(doc, hit, p.pos));
	let mode = doc.input.touch.mode.clone();
	// A host may report the finger's travel only with its lift: past the slop
	// that is no tap either.
	if let Mode::Press { id: pressing, start } = mode
		&& pressing == id
		&& (start - p.pos).length() > doc.host.tuning.touch_slop
	{
		doc.deny_click();
	}
	match mode {
		Mode::Press { id: pressing, .. } | Mode::Held { id: pressing } if pressing == id => {
			let selected = doc.input.touch.select;
			lift(doc, id);
			let ran = pointer::up(doc, hit, p);
			if let Some(owner) = selected {
				return offer_menu(doc, owner, contact.target, p) || ran;
			}
			ran
		},
		Mode::Pan(mut pan) if pan.id == id => {
			pan_to(doc, &mut pan, p.pos, ScrollPhase::Changed);
			momentum::release(doc, pan.node, pan.velocity(), false);
			lift(doc, id);
			true
		},
		Mode::Pinch { target, .. } => {
			let ran = end_pinch(doc, target, ScrollPhase::Ended);
			doc.input.touch.mode = Mode::Done;
			lift(doc, id);
			ran
		},
		_ => {
			lift(doc, id);
			false
		},
	}
}

/// The host took finger (or pen) `id` away: its press is canceled, its pan
/// springs back without momentum, its pinch is canceled.
pub(super) fn cancel(doc: &mut Document, id: u32) -> bool {
	let Some(contact) = doc
		.input
		.touch
		.contacts
		.iter()
		.find(|c| c.id == id)
		.copied()
	else {
		return pointer::cancel(doc, id);
	};
	if contact.raw || (presses(doc, id) && !owns_press(doc, id)) {
		lift(doc, id);
		let p = PointerInput {
			pos:     contact.pos,
			button:  PointerButton::Primary,
			clicks:  0,
			pointer: Pointer { kind: PointerType::Touch, id, pressure: 0.0, ..Pointer::MOUSE },
			mods:    Modifiers::default(),
		};
		return pointer::raw(doc, EventKind::PointerCancel, contact.target, p);
	}
	let mode = doc.input.touch.mode.clone();
	match mode {
		Mode::Press { id: pressing, .. } | Mode::Held { id: pressing } if pressing == id => {
			lift(doc, id);
			pointer::cancel(doc, id)
		},
		Mode::Pan(pan) if pan.id == id => {
			momentum::release(doc, pan.node, Vec2::ZERO, true);
			lift(doc, id);
			true
		},
		Mode::Pinch { target, .. } => {
			let ran = end_pinch(doc, target, ScrollPhase::Canceled);
			doc.input.touch.mode = Mode::Done;
			lift(doc, id);
			ran
		},
		_ => {
			lift(doc, id);
			false
		},
	}
}

/// Whether a long press on `target` at viewport point `pos` selects the
/// document text there rather than opening the context menu.
pub(super) fn selects_word(doc: &Document, target: NodeId, pos: Vec2) -> bool {
	select::over_text(doc, target, pos)
		&& !doc
			.inclusive_ancestors(target)
			.any(|n| edit::is_edit(doc, n))
		&& doc
			.closest(target, "[role=textbox],[role=searchbox]")
			.is_none()
}

/// The held press's long-press time came: selects the word under it when it
/// is over selectable text (or, where touch selects there, in a field or
/// the focused input's host text), else opens the context menu with a
/// secondary press at the press target ([`super::hold::fired`] hears
/// whether a handler took it); `:active` stays, the lift clicks nothing.
/// Returns whether a handler ran or text was selected.
pub(super) fn long_press(doc: &mut Document) -> bool {
	doc.input.touch.long_due = None;
	let Mode::Press { id, .. } = doc.input.touch.mode else {
		return false;
	};
	let Some(press) = &mut doc.input.press else {
		return false;
	};
	// A press the document handles (a prevented `PointerDown` or
	// `PointerMove`) opens no menu.
	if press.pointer.id != id || press.claimed {
		return false;
	}
	press.no_click = true;
	let press = *press;
	doc.input.drag = None;
	doc.input.touch.mode = Mode::Held { id };
	if !doc.contains(press.target) {
		return false;
	}
	if touch_selects(doc) {
		// Host text and fields select the word under the finger, which
		// goes on extending it by words; the lift offers their edit menu.
		if let Some(node) = host_frame(doc, press.target, press.pos)
			&& let Some(origin) = host_text::select_word(doc, node, press.pos)
		{
			doc.input.drag = Some(Drag::Host { node, origin });
			doc.input.touch.select = Some(Owner::Host(node));
			return true;
		}
		let field = doc
			.inclusive_ancestors(press.target)
			.find(|&n| field::is_field(doc, n))
			.filter(|&n| doc.focused() == Some(n) || focus::focusable(doc, n));
		if let Some(node) = field {
			if doc.focused() != Some(node) {
				focus::set_focus(doc, Some(node), focus::FocusType::Mouse);
			}
			if let Some(drag) = field::select_word(doc, node, press.pos) {
				handles::arm_field(doc, node);
				doc.input.drag = Some(drag);
				doc.input.touch.select = Some(Owner::Field(node));
				return true;
			}
		}
	}
	// Over selectable text the press selects the word there, as a double
	// click does, and goes on extending it by words; editors (edit
	// contexts, and text boxes a view edits itself, `role=textbox`) keep
	// the context menu's press, which offers Paste.
	if selects_word(doc, press.target, press.pos)
		&& let Some(drag) = select::pointer_down(doc, press.target, press.pos, 2, false)
	{
		doc.input.drag = Some(drag);
		doc.input.touch.select = Some(Owner::Text);
		doc.emit(press.target, TouchText::Selected);
		return true;
	}
	let menu = assist::context_menu(doc, press.target, press.pos, press.pointer);
	super::hold::fired(doc, menu.taken);
	menu.ran
}

/// A finger whose long press (or double tap) made selection `owner` lifted
/// at `p` (it touched down on `target`): the host's edit menu shows beside
/// the selection (Copy over document text; a field's or host text's
/// menu), or, without one, the context menu opens at the lift. Nothing
/// when the selection is gone. Returns whether a handler ran or a menu was
/// asked for.
fn offer_menu(doc: &mut Document, owner: Owner, target: NodeId, p: PointerInput) -> bool {
	if !handles::live(doc, owner) {
		return false;
	}
	if handles::offered(doc, owner) {
		return true;
	}
	if doc.host.caps.edit_menus {
		return handles::show_menu(doc, owner);
	}
	doc.contains(target) && assist::context_menu(doc, target, p.pos, p.pointer).ran
}
