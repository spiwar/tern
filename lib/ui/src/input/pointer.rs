//! Pointer handling: the hovered chain with enter/leave events, `:active`,
//! implicit (and explicit) capture, click and double-click synthesis, press
//! default actions (focus, caret placement, selection), canceled presses
//! and the cursor. Touch contacts neither hover nor move the cursor, and a
//! touch press places a field's caret but starts no selection drag (see
//! [`super::touch`] for what a finger does beyond that). A pen that touches
//! the screen hovers only until its contact ends ([`lifted`]).

use super::{
	ChainKind, Cursor, Drag, Event, EventKind, Modifiers, Pointer, PointerButton, PointerType,
	Press, aim,
	autoscroll::ARM,
	dispatch::{dispatch, element_of},
	field, focus, handles, host_text, resizer, scrollbar, select, set_chain, touch,
};
use crate::{
	Document, NodeId, SelectionHandles, Tag,
	css::{Keyword, Property},
	gfx::Vec2,
};

/// Completion of a custom mouse drag, given the release hit inside its owner.
pub(super) type MouseRelease = Box<dyn FnOnce(&mut Document, NodeId)>;

/// Details of one pointer event.
#[derive(Clone, Copy, Debug)]
pub(super) struct PointerInput {
	/// Viewport CSS px.
	pub(super) pos:     Vec2,
	/// Button pressed or released (primary for moves).
	pub(super) button:  PointerButton,
	/// Platform click count (presses only).
	pub(super) clicks:  u32,
	/// The pointer behind the event.
	pub(super) pointer: Pointer,
	/// Modifier keys.
	pub(super) mods:    Modifiers,
}

impl PointerInput {
	/// A mouse move at `pos`.
	pub(super) const fn at(pos: Vec2, mods: Modifiers) -> Self {
		Self { pos, button: PointerButton::Primary, clicks: 0, pointer: Pointer::MOUSE, mods }
	}

	/// Whether a finger is behind the event.
	pub(super) fn touch(&self) -> bool {
		self.pointer.kind == PointerType::Touch
	}
}

/// A pointer event of `kind` at `target` with `p`'s details.
const fn event(kind: EventKind, target: NodeId, p: &PointerInput) -> Event {
	let mut event = Event::new(kind, target);
	event.x = p.pos.x;
	event.y = p.pos.y;
	event.button = p.button;
	event.clicks = p.clicks;
	event.pointer = p.pointer;
	event.mods = p.mods;
	event
}

/// The element events at hit-tested node `hit` go to (text and generated
/// boxes → their element); records the generated `::before`/`::after` box
/// under the pointer, whose own `cursor` applies.
pub(super) fn target(doc: &mut Document, hit: Option<NodeId>) -> Option<NodeId> {
	let pseudo = hit.and_then(|node| {
		doc.inclusive_ancestors(node)
			.find(|&n| !doc.node(n).is_text())
			.filter(|&n| doc.node(n).pseudo.is_some())
	});
	doc.input.hovered_pseudo = pseudo;
	hit.and_then(|node| element_of(doc, node))
}

/// Makes `hit` (and its ancestors) the hovered chain: flips `:hover` and
/// fires `PointerLeave` (deepest first) on nodes that left it and
/// `PointerEnter` (outermost first) on nodes that joined it, and ends a hover
/// aim held elsewhere ([`aim`]). Returns whether a handler ran.
pub(super) fn hover(doc: &mut Document, hit: Option<NodeId>, p: &PointerInput) -> bool {
	if doc.input.aim.is_some() && doc.input.hovered != hit {
		doc.input.aim = None;
	}
	doc.input.hovered = hit;
	let Some((left, entered)) = set_chain(doc, ChainKind::Hover, hit) else {
		return false;
	};
	scrollbar::entered(doc, &entered);
	let mut ran = false;
	for node in left {
		ran |= dispatch(doc, &mut event(EventKind::PointerLeave, node, p));
	}
	for node in entered {
		ran |= dispatch(doc, &mut event(EventKind::PointerEnter, node, p));
	}
	ran
}

/// The node pointer moves and the release go to while a button is down, and
/// whether a handler ran: `None` once it left the document, which the first
/// time fires `LostPointerCapture` at the root (the caller falls back to the
/// hit node).
fn captured(doc: &mut Document, p: &PointerInput) -> (Option<NodeId>, bool) {
	let Some(press) = doc
		.input
		.press
		.filter(|press| press.pointer.id == p.pointer.id)
	else {
		return (None, false);
	};
	if doc.contains(press.capture) {
		return (Some(press.capture), false);
	}
	if press.lost {
		return (None, false);
	}
	if let Some(press) = &mut doc.input.press {
		press.lost = true;
	}
	let root = doc.root();
	(None, dispatch(doc, &mut event(EventKind::LostPointerCapture, root, p)))
}

/// Button pressed over `hit` (a mouse reports pressure 0.5 while a button is
/// down, like the DOM).
pub(super) fn down(doc: &mut Document, hit: Option<NodeId>, mut p: PointerInput) -> bool {
	if p.pointer.kind == PointerType::Mouse {
		p.pointer.pressure = 0.5;
	}
	let touch = p.touch();
	doc.input.aim = None;
	let mut ran = if touch {
		false
	} else {
		doc.input.pointer = Some(p.pos);
		hover(doc, hit, &p)
	};
	// Cancel a release lost to another window or a native loop. A tracked
	// release also ends if a different press replaces it in this lane.
	if let Some(old) = doc.input.press.filter(|press| {
		doc.input.mouse_release.is_some()
			|| (press.pointer.id == p.pointer.id && press.button == p.button)
	}) {
		ran |= cancel(doc, old.pointer.id);
	}
	let target = hit.unwrap_or_else(|| doc.root());
	doc.input.press = Some(Press {
		target,
		focus: if p.button == PointerButton::Primary {
			press_focus(doc, target)
		} else {
			PressFocus::Normal
		},
		hosted: touch::host_owned(doc, target, p.pos),
		capture: target,
		explicit: false,
		lost: false,
		button: p.button,
		clicks: p.clicks,
		pointer: p.pointer,
		pos: p.pos,
		origin: p.pos,
		armed: false,
		claimed: false,
		pans: None,
		no_click: false,
		forced: false,
		won: None,
	});
	doc.input.drag = None;
	let primary = p.button == PointerButton::Primary;
	// A press on a resizer or an overlay scrollbar moves it and reaches no
	// element.
	if primary && !touch {
		let drag = if let Some((node, grip, local)) = resizer::at(doc, hit, p.pos) {
			Some(resizer::press(doc, node, grip, local))
		} else if let Some((node, axis, bar, local)) = scrollbar::at(doc, hit, p.pos) {
			Some(scrollbar::press(doc, node, axis, bar, local))
		} else {
			None
		};
		if let Some(drag) = drag {
			if let Some(press) = &mut doc.input.press {
				press.no_click = true;
			}
			doc.input.drag = Some(drag);
			update_cursor(doc, p.pos);
			return true;
		}
	}
	if primary {
		focus::pointer_pressed(doc);
		set_chain(doc, ChainKind::Active, hit);
	}
	let mut down = event(EventKind::PointerDown, target, &p);
	ran |= dispatch(doc, &mut down);
	if down.is_prevented()
		&& let Some(press) = &mut doc.input.press
		&& press.pointer.id == p.pointer.id
	{
		press.claimed = true;
	}
	if primary && !down.is_prevented() && doc.input.mouse_release.is_none() && doc.contains(target) {
		ran |= default_down(doc, &down, &p);
	}
	if p.button == PointerButton::Auxiliary {
		if !down.is_prevented() && doc.contains(target) {
			doc.start_middle_scroll(target, [false; 2]);
		}
		// The scroll keeps the button: the pressed element sees no release.
		if doc.middle_scrolling() {
			cancel(doc, p.pointer.id);
			ran = true;
		}
	}
	if !touch {
		update_cursor(doc, p.pos);
	}
	ran
}

/// Text input ownership of a primary press, shared by capture handlers,
/// bubbling containers and the default action
/// ([`super::InputState::press_focus`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PressFocus {
	/// Ordinary focus rules: the nearest focusable ancestor, or blur.
	#[default]
	Normal,
	/// An input, textarea or edit context owns the keys, not its container.
	Field(NodeId),
	/// An accessory (`data-preserve-focus`) leaves focus, the selection and
	/// IME composition where they are. Keyboard navigation is unchanged.
	Preserve,
}

impl Document {
	/// Reserve the current field until the primary press ends. A capture
	/// handler deferring blur to release uses this instead of just skipping
	/// the default action: intermediate containers must not claim the keys.
	pub fn preserve_press_focus(&mut self) {
		if let Some(press) = &mut self.input.press
			&& press.button == PointerButton::Primary
		{
			press.focus = PressFocus::Preserve;
		}
	}

	/// Lets a finger's drag pan although a handler prevents the press under
	/// way. A row of a list keeps its press this way (it takes no focus, opens
	/// no context menu and clicks however long the finger rested) in a list
	/// that scrolls. The drag stays in `within`: it pans that or a scroll
	/// container inside it and goes to no `data-gesture-drag` owner or
	/// `data-gesture-edge` strip outside it, so at its end a menu stretches and
	/// the page or sheet behind stays still. A handler preventing a move still
	/// takes the drag.
	pub const fn let_press_pan(&mut self, within: NodeId) {
		if let Some(press) = &mut self.input.press {
			press.pans = Some(within);
		}
	}
}

/// A label or `data-field` well owns the blank space and decorations
/// around its input. Keep the actual pointer target for gestures and clicks;
/// pressing a button inside a well must not activate the input.
fn press_focus(doc: &Document, target: NodeId) -> PressFocus {
	let mut control = false;
	for n in doc.inclusive_ancestors(target) {
		let node = doc.node(n);
		if doc.attr(n, "data-preserve-focus").is_some() {
			return PressFocus::Preserve;
		}
		if node.tag().is_some_and(Tag::is_text_field) || node.input.edit.is_some() {
			return if control {
				PressFocus::Normal
			} else {
				PressFocus::Field(n)
			};
		}
		if control {
			continue;
		}
		if node.tag() == Some(Tag::Label) || doc.attr(n, "data-field").is_some() {
			let field = if let Some(id) = doc.attr(n, "for").and_then(|v| v.text()) {
				doc.get_element_by_id(&id)
					.filter(|&id| field::is_field(doc, id))
			} else {
				doc.children(n)
					.iter()
					.copied()
					.find(|&c| field::is_field(doc, c))
			};
			if let Some(field) = field
				&& doc.visible(field)
				&& focus::focusable(doc, field)
			{
				return PressFocus::Field(field);
			}
		}
		control = touch::arena::is_control(doc, n) || doc.attr(n, "tabindex").is_some();
	}
	PressFocus::Normal
}

/// Default actions of primary press `down`: focus the nearest focusable
/// ancestor (or blur) unless a handler kept focus ([`Event::keep_focus`]),
/// then place the caret in a focused field or start a document selection (or
/// clear it). A finger's caret stays where it is in a field the host's text
/// interaction edited before the press ([`Press::hosted`]); its double tap on
/// selectable text selects the word there where selections show handles.
fn default_down(doc: &mut Document, down: &Event, p: &PointerInput) -> bool {
	let target = down.target;
	let focus_target = match doc.input.press_focus() {
		PressFocus::Preserve => return false,
		_ if down.focus_kept => None,
		PressFocus::Field(field) => {
			(doc.contains(field) && focus::focusable(doc, field)).then_some(field)
		},
		PressFocus::Normal => doc
			.inclusive_ancestors(target)
			.find(|&n| focus::focusable(doc, n)),
	};
	// So do a modal's accessory chrome ([`Document::set_layer_accessory`]: a
	// dock's tabs beside its palette) unless the press lands in text there.
	if doc.in_layer_accessory(target)
		&& focus_target.is_none_or(|n| !field::is_field(doc, n) && !super::edit::is_edit(doc, n))
	{
		return false;
	}
	if !down.focus_kept {
		// Mouse focus shows a ring only on text fields until a key goes down.
		focus::set_focus(doc, focus_target, focus::FocusType::Mouse);
	}
	// A finger (or a pen that touches as one) places the caret; dragging it
	// pans instead of selecting.
	let finger = p.touch() || doc.input.touch.holds(p.pointer.id);
	// The click that activates the window only focuses: the caret and any
	// selection stay as they were.
	let drag = if p.pointer.activating {
		None
	} else if field::is_field(doc, target) && doc.focused() == Some(target) {
		select::set_selection(doc, None);
		if finger && doc.input.press.is_some_and(|press| press.hosted) {
			None
		} else {
			let drag = field::pointer_down(doc, target, p.pos, p.clicks, p.mods.shift);
			if finger {
				handles::arm_field(doc, target);
			}
			drag
		}
	} else if !finger && select::can_start(doc, target) {
		select::pointer_down(doc, target, p.pos, p.clicks, p.mods.shift)
	} else if finger
		&& p.clicks == 2
		&& doc.host.caps.selection_handles != SelectionHandles::None
		&& touch::host_frame(doc, target, p.pos).is_none()
		&& select::over_text(doc, target, p.pos)
	{
		select::pointer_down(doc, target, p.pos, 2, false)
	} else {
		select::set_selection(doc, None);
		None
	};
	doc.input.drag = drag.filter(|_| !finger);
	focus_target.is_some() || drag.is_some()
}

/// Opening a blocking surface during a drag ends the old capture on its
/// next sample instead of sending that sample or a release-click behind it.
fn covered_capture(doc: &Document, id: u32) -> bool {
	doc.input.press.is_some_and(|p| {
		p.pointer.id == id && doc.contains(p.capture) && !doc.layer_allows(p.capture)
	})
}

/// Pointer moved over `hit`: hover, the move and the cursor go to the
/// element a hover aim holds instead, while one does ([`aim`]).
pub(super) fn moved(doc: &mut Document, mut hit: Option<NodeId>, mut p: PointerInput) -> bool {
	if covered_capture(doc, p.pointer.id) {
		return cancel(doc, p.pointer.id);
	}
	let touch = p.touch();
	let mut ran = false;
	if p.pointer.kind == PointerType::Mouse {
		p.pointer.pressure = if doc.input.press.is_some() { 0.5 } else { 0.0 };
	}
	let direct_text_drag = doc.direct(p.pointer) && doc.input.selecting_text();
	if let Some(press) = &mut doc.input.press
		&& press.pointer.id == p.pointer.id
	{
		press.pos = p.pos;
		if direct_text_drag && !press.armed {
			press.armed = p.pos.distance(press.origin) >= ARM;
		}
	}
	if !touch {
		// Drags never aim.
		let from = doc
			.input
			.pointer
			.replace(p.pos)
			.filter(|_| doc.input.press.is_none());
		hit = aim::steer(doc, hit, from, p.pos);
		ran = hover(doc, hit, &p);
		match doc.input.drag {
			Some(Drag::Thumb { node, axis, grab }) => {
				scrollbar::moved(doc, node, axis, grab, p.pos);
				update_cursor(doc, p.pos);
				return true;
			},
			Some(Drag::Resize { node, axes, grab }) => {
				resizer::moved(doc, node, axes, grab, p.pos);
				update_cursor(doc, p.pos);
				return true;
			},
			_ => {},
		}
		if doc.input.press.is_none() {
			let bar = scrollbar::at(doc, hit, p.pos).map(|(node, axis, ..)| (node, axis));
			scrollbar::hold(doc, bar);
		}
	}
	if !touch {
		arbitrate(doc, &p);
	}
	let (capture, lost) = captured(doc, &p);
	ran |= lost;
	let target = capture.or(hit).unwrap_or_else(|| doc.root());
	let mut moved = event(EventKind::PointerMove, target, &p);
	ran |= dispatch(doc, &mut moved);
	if moved.is_prevented()
		&& let Some(press) = &mut doc.input.press
		&& press.pointer.id == p.pointer.id
	{
		press.claimed = true;
		press.pans = None;
	}
	if !moved.is_prevented() {
		match doc.input.drag {
			Some(Drag::Field { unit, origin }) => {
				if let Some(node) = field::drag(doc, unit, origin, p.pos)
					&& doc.direct(p.pointer)
				{
					handles::arm_field(doc, node);
				}
			},
			Some(Drag::Text { unit, origin }) => {
				if let Some(hit) = hit {
					select::drag(doc, hit, unit, origin, p.pos);
				}
			},
			Some(Drag::Host { node, origin }) => {
				host_text::drag_words(doc, node, origin, p.pos);
			},
			Some(Drag::Thumb { .. } | Drag::Resize { .. }) | None => {},
		}
	}
	if !touch {
		update_cursor(doc, p.pos);
	}
	ran
}

/// The nearest common inclusive ancestor of `a` and `b`.
fn common_ancestor(doc: &Document, a: NodeId, b: NodeId) -> Option<NodeId> {
	let chain: smallvec::SmallVec<[NodeId; 32]> = doc.inclusive_ancestors(a).collect();
	doc.inclusive_ancestors(b).find(|n| chain.contains(n))
}

/// Button released over `hit`: `PointerUp` to the capture target (to `hit`
/// once it left the document, after `LostPointerCapture`), then Click
/// (and `DblClick` on a second click) at the common ancestor of the press and
/// release targets, unless the press started a drag out of the window or was
/// denied its click (a prevented [`EventKind::ForceClick`], a touch that
/// moved past the slop or long-pressed, [`Document::deny_click`]). A pen that
/// touched the screen then stops hovering ([`lifted`]).
pub(super) fn up(doc: &mut Document, hit: Option<NodeId>, p: PointerInput) -> bool {
	let ran = release(doc, hit, p);
	lifted(doc, &p) || ran
}

/// [`up`] before the pen leaves.
fn release(doc: &mut Document, hit: Option<NodeId>, mut p: PointerInput) -> bool {
	if covered_capture(doc, p.pointer.id) {
		return cancel(doc, p.pointer.id);
	}
	if p.pointer.kind == PointerType::Mouse {
		p.pointer.pressure = 0.0;
	}
	let touch = p.touch();
	if !touch && doc.input.pointer != Some(p.pos) {
		// The release does not synthesize a move: check hover at its new
		// position even if every footprint missed the old position.
		doc.input.pointer = Some(p.pos);
		let root = doc.root();
		doc.input.moved(root);
	}
	if let Some(Drag::Thumb { .. } | Drag::Resize { .. }) = doc.input.drag
		&& doc
			.input
			.press
			.is_some_and(|press| press.button == p.button)
	{
		doc.input.press = None;
		doc.input.drag = None;
		let bar = scrollbar::at(doc, hit, p.pos).map(|(node, axis, ..)| (node, axis));
		scrollbar::hold(doc, bar);
		update_cursor(doc, p.pos);
		return true;
	}
	let (capture, lost) = captured(doc, &p);
	let press = doc
		.input
		.press
		.filter(|press| press.button == p.button && press.pointer.id == p.pointer.id);
	let target = capture.or(hit).unwrap_or_else(|| doc.root());
	if let Some(press) = press {
		doc.input.press = None;
		doc.input.drag = None;
		if let Some(release) = doc.input.mouse_release.take() {
			// A layer may open under the pointer, so a click's jitter must not
			// choose from it.
			if p.pos.distance(press.origin) > doc.host.tuning.touch_slop
				&& let Some(hit) = hit
				&& doc.inclusive_ancestors(hit).any(|n| n == press.capture)
			{
				release(doc, hit);
				crate::component::deliver_actions(doc);
			}
			update_cursor(doc, p.pos);
			return true;
		}
		p.pointer.activating = press.pointer.activating;
	}
	let primary = p.button == PointerButton::Primary;
	if primary {
		set_chain(doc, ChainKind::Active, None);
	}
	let mut ran = dispatch(doc, &mut event(EventKind::PointerUp, target, &p)) || lost;
	if primary
		&& doc.input.drag_out.is_none()
		&& let Some(press) = press
		&& !press.no_click
		&& let Some(hit) = hit
		&& doc.contains(press.target)
		&& doc.contains(hit)
		&& let Some(click_target) = common_ancestor(doc, press.target, hit)
	{
		let clicked = PointerInput { clicks: press.clicks, ..p };
		if p.pointer.kind != PointerType::Mouse {
			doc.input.tapped = Some(p.pointer.kind);
		}
		ran |= dispatch(doc, &mut event(EventKind::Click, click_target, &clicked));
		if press.clicks == 2 {
			ran |= dispatch(doc, &mut event(EventKind::DblClick, click_target, &clicked));
		}
	}
	if !touch {
		update_cursor(doc, p.pos);
	}
	ran
}

/// The press of pointer `id` ended without a release (the host took the
/// contact away, a touch drag started panning, or the same button pressed
/// again with no release in between): `PointerCancel` at the
/// capture target (the root once it left the document), with the press,
/// `:active` and any selection drag cleared and no `Click`. Returns whether
/// a handler ran; false without such a press.
pub(super) fn cancel(doc: &mut Document, id: u32) -> bool {
	let Some(press) = doc.input.press.filter(|press| press.pointer.id == id) else {
		return false;
	};
	doc.input.press = None;
	doc.input.mouse_release = None;
	if let Some(Drag::Thumb { .. }) = doc.input.drag.take() {
		scrollbar::hold(doc, None);
	}
	if press.button == PointerButton::Primary {
		set_chain(doc, ChainKind::Active, None);
	}
	let target = if doc.contains(press.capture) {
		press.capture
	} else {
		doc.root()
	};
	let p = PointerInput {
		pos:     press.pos,
		button:  press.button,
		clicks:  0,
		pointer: Pointer { pressure: 0.0, ..press.pointer },
		mods:    Modifiers::default(),
	};
	let ran = dispatch(doc, &mut event(EventKind::PointerCancel, target, &p));
	if !p.touch() {
		update_cursor(doc, press.pos);
	}
	lifted(doc, &p) || ran
}

/// The contact of `p` ended: a pen that touches the screen
/// ([`crate::HostCaps::direct_pens`]) points at nothing any more, so content
/// scrolled under its last position must not hover. A pen still in range
/// hovers again with its next move. Returns whether a handler ran.
fn lifted(doc: &mut Document, p: &PointerInput) -> bool {
	p.pointer.kind == PointerType::Pen && doc.direct(p.pointer) && left(doc, p)
}

/// An ancestor won this contact. Only descendants that lost the press
/// receive cancellation; neither their handler nor a global capture listener
/// can cancel the winning recognizer.
/// The arena gives the press under way on `target` to drag `owner`: the
/// nested target loses it (`PointerCancel` below the owner), the owner holds
/// the pointer, the release clicks nothing and `:active` lets go.
pub(super) fn award(doc: &mut Document, target: NodeId, owner: NodeId, p: PointerInput) {
	cancel_loser(doc, target, owner, p);
	doc.set_pointer_capture(owner);
	doc.deny_click();
	if let Some(press) = &mut doc.input.press
		&& press.pointer.id == p.pointer.id
	{
		press.won = Some(true);
	}
	doc.input.drag = None;
	set_chain(doc, ChainKind::Active, None);
}

/// A mouse or pen press judged once past the slop, as a finger's is
/// ([`super::touch`]): a `data-gesture-drag` owner declaring the way it
/// went takes it ([`award`]); any other way leaves it to the press target.
fn arbitrate(doc: &mut Document, p: &PointerInput) {
	let Some(press) = doc.input.press.filter(|press| {
		press.pointer.id == p.pointer.id
			&& press.button == PointerButton::Primary
			&& press.won.is_none()
			&& !press.claimed
			&& !press.explicit
	}) else {
		return;
	};
	let moved = press.origin - p.pos;
	if moved.length() <= doc.host.tuning.touch_slop {
		return;
	}
	let owner = doc
		.contains(press.target)
		.then(|| super::touch::drag_owner(doc, press.target, moved))
		.flatten();
	match owner {
		Some(owner) => award(doc, press.target, owner, *p),
		None => {
			if let Some(press) = &mut doc.input.press {
				press.won = Some(false);
			}
		},
	}
}

pub(super) fn cancel_loser(
	doc: &mut Document,
	target: NodeId,
	owner: NodeId,
	p: PointerInput,
) -> bool {
	if target == owner || !doc.contains(target) {
		return false;
	}
	let mut ev = event(EventKind::PointerCancel, target, &p);
	ev.pointer.pressure = 0.0;
	super::dispatch::dispatch_below(doc, &mut ev, Some(owner))
}

/// A pointer event of `kind` from a contact outside the press machinery (a
/// raw touch, see [`super::touch`]): dispatched at `target`, the element it
/// touched down on (touch pointers are implicitly captured), or the root
/// once that left the document. No hover, `:active`, focus, click, capture
/// or cursor change. Returns whether a handler ran.
pub(super) fn raw(doc: &mut Document, kind: EventKind, target: NodeId, p: PointerInput) -> bool {
	if matches!(kind, EventKind::PointerDown | EventKind::PointerMove | EventKind::PointerUp)
		&& doc.contains(target)
		&& !doc.layer_allows(target)
	{
		return false;
	}
	let target = if doc.contains(target) {
		target
	} else {
		doc.root()
	};
	// A raw contact has implicit capture of its own. Its handlers cannot
	// capture, deny the click of, or start a drag from an unrelated press.
	let saved = (doc.input.press.take(), doc.input.drag.take(), doc.input.mouse_release.take());
	let ran = dispatch(doc, &mut event(kind, target, &p));
	(doc.input.press, doc.input.drag, doc.input.mouse_release) = saved;
	ran
}

/// Pointer left the window: the hovered chain empties. An explicit capture
/// keeps its cursor (the drag goes on outside the window).
pub(super) fn leave(doc: &mut Document) -> bool {
	let pos = doc.input.pointer.unwrap_or(Vec2::ZERO);
	left(doc, &PointerInput::at(pos, Modifiers::default()))
}

/// Pointer `p` points at nothing any more: [`leave`] with its details.
fn left(doc: &mut Document, p: &PointerInput) -> bool {
	let ran = hover(doc, None, p);
	if !matches!(doc.input.drag, Some(Drag::Thumb { .. })) {
		scrollbar::hold(doc, None);
	}
	doc.input.hovered_pseudo = None;
	doc.input.cursor =
		explicit_capture(doc).map_or(Cursor::Default, |n| cursor_for(doc, n, None, p.pos));
	doc.input.pointer = None;
	ran
}

/// The node holding the pointer through
/// [`Document::set_pointer_capture`], while it does.
fn explicit_capture(doc: &Document) -> Option<NodeId> {
	doc.input
		.press
		.filter(|press| press.explicit && doc.contains(press.capture))
		.map(|press| press.capture)
}

/// The cursor over `node` at `pos`: the computed `cursor` of the generated
/// box `pseudo` under the pointer, else the one set on `node`
/// ([`Document::set_cursor`]), else its computed `cursor` (`auto`: I-beam
/// over text fields, edit contexts and selectable text, else the arrow).
fn cursor_for(doc: &Document, node: NodeId, pseudo: Option<NodeId>, pos: Vec2) -> Cursor {
	let n = doc.node(node);
	if pseudo.is_none()
		&& let Some(cursor) = n.input.cursor
	{
		return cursor;
	}
	let source = pseudo.map_or(n, |p| doc.node(p));
	if let Some(cursor) = source
		.style
		.computed
		.keyword(Property::Cursor)
		.and_then(cursor_of)
	{
		return cursor;
	}
	if n.tag().is_some_and(Tag::is_text_field)
		|| n.input.edit.is_some()
		|| select::over_text(doc, node, pos)
	{
		Cursor::Text
	} else {
		Cursor::Default
	}
}

/// The cursor a computed `cursor` keyword names; `None` for `auto` (and
/// keywords that are not cursors).
const fn cursor_of(keyword: Keyword) -> Option<Cursor> {
	Some(match keyword {
		Keyword::Default => Cursor::Default,
		Keyword::None => Cursor::None,
		Keyword::ContextMenu => Cursor::ContextMenu,
		Keyword::Help => Cursor::Help,
		Keyword::Pointer => Cursor::Pointer,
		Keyword::Progress => Cursor::Progress,
		Keyword::Wait => Cursor::Wait,
		Keyword::Cell => Cursor::Cell,
		Keyword::Crosshair => Cursor::Crosshair,
		Keyword::Text => Cursor::Text,
		Keyword::VerticalText => Cursor::VerticalText,
		Keyword::Alias => Cursor::Alias,
		Keyword::Copy => Cursor::Copy,
		Keyword::Move => Cursor::Move,
		Keyword::NoDrop => Cursor::NoDrop,
		Keyword::NotAllowed => Cursor::NotAllowed,
		Keyword::Grab => Cursor::Grab,
		Keyword::Grabbing => Cursor::Grabbing,
		Keyword::AllScroll => Cursor::AllScroll,
		Keyword::ColResize => Cursor::ColResize,
		Keyword::RowResize => Cursor::RowResize,
		Keyword::NResize => Cursor::NResize,
		Keyword::EResize => Cursor::EResize,
		Keyword::SResize => Cursor::SResize,
		Keyword::WResize => Cursor::WResize,
		Keyword::NeResize => Cursor::NeResize,
		Keyword::NwResize => Cursor::NwResize,
		Keyword::SeResize => Cursor::SeResize,
		Keyword::SwResize => Cursor::SwResize,
		Keyword::EwResize => Cursor::EwResize,
		Keyword::NsResize => Cursor::NsResize,
		Keyword::NeswResize => Cursor::NeswResize,
		Keyword::NwseResize => Cursor::NwseResize,
		Keyword::ZoomIn => Cursor::ZoomIn,
		Keyword::ZoomOut => Cursor::ZoomOut,
		_ => return None,
	})
}

/// Recomputes [`super::InputState::cursor`] for the pointer at `pos`: the
/// arrow over a held scrollbar, the resize cursor while resizing or over a
/// resizer, else what the explicit capture target, or the hovered node,
/// shows.
pub(super) fn update_cursor(doc: &mut Document, pos: Vec2) {
	if doc.input.bar.is_some() {
		doc.input.cursor = Cursor::Default;
		return;
	}
	let resizing = match doc.input.drag {
		Some(Drag::Resize { axes, .. }) => Some(axes),
		_ if doc.input.press.is_none() => {
			let hovered = doc.input.hovered.filter(|&n| doc.contains(n));
			resizer::at(doc, hovered, pos).map(|(_, grip, _)| grip.axes)
		},
		_ => None,
	};
	if let Some(axes) = resizing {
		doc.input.cursor = resizer::cursor(axes);
		return;
	}
	let (node, pseudo) = if let Some(capture) = explicit_capture(doc) {
		(Some(capture), None)
	} else {
		let hovered = doc.input.hovered.filter(|&n| doc.contains(n));
		let pseudo = doc
			.input
			.hovered_pseudo
			.filter(|&p| doc.contains(p) && hovered.is_some() && element_of(doc, p) == hovered);
		(hovered, pseudo)
	};
	doc.input.cursor = node.map_or(Cursor::Default, |n| cursor_for(doc, n, pseudo, pos));
}

impl Document {
	/// Hands the held primary or secondary mouse press to a new layer.
	/// Cancels its old target and replaces its release and click with `choose`
	/// only if the pointer releases inside `owner`, farther than
	/// [`crate::InputTuning::touch_slop`] from the press point.
	pub fn track_mouse_release(
		&mut self,
		owner: NodeId,
		choose: impl FnOnce(&mut Document, NodeId) + 'static,
	) {
		let Some(press) = self.input.press.filter(|p| {
			p.pointer.kind == PointerType::Mouse
				&& matches!(p.button, PointerButton::Primary | PointerButton::Secondary)
		}) else {
			return;
		};
		cancel(self, press.pointer.id);
		self.input.press =
			Some(Press { capture: owner, explicit: true, no_click: true, lost: false, ..press });
		self.input.mouse_release = Some(Box::new(choose));
	}

	/// Routes pointer moves and the release to `node` until the button is
	/// released, and takes the cursor from it (DOM `setPointerCapture`).
	/// Without it, the press target captures implicitly. No-op when no button
	/// is down.
	pub const fn set_pointer_capture(&mut self, node: NodeId) {
		if let Some(press) = &mut self.input.press {
			press.capture = node;
			press.explicit = true;
			press.lost = false;
		}
	}

	/// Keeps the press under way from ending in a click: a handler that
	/// turned it into a drag (reordering, moving) calls this once the drag
	/// starts, so the release does not also activate what was pressed. No-op
	/// when no button is down.
	pub const fn deny_click(&mut self) {
		if let Some(press) = &mut self.input.press {
			press.no_click = true;
		}
	}

	/// Whether the gesture arena gave the press under way to `node`, the
	/// `data-gesture-drag` owner it went past the slop for (any pointer
	/// kind): its moves are then the drag's, and its nested target was
	/// canceled. False before the slop, for another way, or with no press.
	pub fn gesture_won(&self, node: NodeId) -> bool {
		self
			.input
			.press
			.is_some_and(|press| press.won == Some(true) && press.capture == node)
	}

	/// Shows `cursor` over `node` in place of its computed `cursor` (`None`:
	/// back to CSS), while the pointer is over the node itself or the node
	/// holds it; descendants keep their own. For cursors CSS cannot name,
	/// such as a turned [`Cursor::Custom`].
	pub fn set_cursor(&mut self, node: NodeId, cursor: Option<Cursor>) {
		if !self.contains(node) {
			return;
		}
		if std::mem::replace(&mut self.node_mut(node).input.cursor, cursor) != cursor {
			self.input.cursor_changed(node);
		}
	}

	/// Shows `cursor` wherever the pointer is, in place of what the elements
	/// under it ask for (`None`: theirs again). For tools that change what
	/// the pointer is: the devtools' touch emulation shows a fingertip.
	pub const fn override_cursor(&mut self, cursor: Option<Cursor>) {
		self.input.cursor_override = cursor;
	}

	/// Returns capture to the press target (DOM `releasePointerCapture`).
	pub const fn release_pointer_capture(&mut self) {
		if let Some(press) = &mut self.input.press {
			press.capture = press.target;
			press.explicit = false;
			press.lost = false;
		}
	}
}
