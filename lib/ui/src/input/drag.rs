//! System drag and drop as the DOM sees it (HTML5 drag-and-drop).
//!
//! A drag over the window ([`InputEvent::DragEnter`] …
//! [`InputEvent::Drop`](super::InputEvent::Drop)) targets the hit-tested
//! element under the pointer: when that element changes, `DragEnter` fires at
//! the new one, then `DragLeave` at the old one (both bubble); every enter or
//! move then fires `DragOver` at the current target, whose handlers answer
//! with [`Event::set_drop_operation`]. The answer of the deepest answering
//! handler is the document's ([`InputState::drop_operation`]); the host
//! passes it to the system. A drop reaches the target only when it accepted
//! the drag; the target then gets its `DragLeave`, as it does when the drag
//! leaves the window. When a redraw removed the target since the last move,
//! the element now under the pointer is asked first, as if the drag had moved
//! onto it.
//!
//! The document drags its own data out with [`Document::start_drag`]: the
//! request waits in [`InputState`] for the host, and `DragEnd` reaches the
//! source element when the host reports the outcome
//! ([`InputEvent::DragEnd`]). A host that drags nothing out of the window
//! (iOS, Android) has the document carry the drag itself instead
//! ([`Document::drag_inside`]): the pressing pointer's moves, release and
//! cancel turn into the events a system drag over the window would bring
//! ([`carry`]).
//!
//! [`InputEvent::DragEnter`]: super::InputEvent::DragEnter
//! [`InputEvent::DragEnd`]: super::InputEvent::DragEnd

use std::sync::Arc;

use smallvec::{SmallVec, smallvec};
use stencil_color::Rgba8;

use super::{
	DragData, DragKinds, DragOps, DropOp, Event, EventKind, InputEvent, InputState, Key, Modifiers,
	dispatch::dispatch,
};
use crate::{Document, NodeId, gfx};

/// The picture that follows the pointer during a drag out of the window.
#[derive(Clone, Debug, PartialEq)]
pub struct DragImage {
	/// Width in device px.
	pub width:  u32,
	/// Height in device px.
	pub height: u32,
	/// Device px per CSS px (the image is `width / scale` CSS px wide).
	pub scale:  f32,
	/// Straight-alpha sRGB pixels, rows from the top-left (`width * height`
	/// of them; shared, so clones are cheap).
	pub pixels: Arc<[Rgba8]>,
	/// Where the pointer holds the image, CSS px from its top-left.
	pub grab:   gfx::Vec2,
}

/// A drag out of the window requested with [`Document::start_drag`], from
/// the request until the host reports its end.
#[derive(Clone, Debug, PartialEq)]
pub struct DragOut {
	/// What is dragged.
	pub data:    DragData,
	/// What follows the pointer (`None`: the host's default).
	pub image:   Option<DragImage>,
	/// What targets may do with the data.
	pub allowed: DragOps,
	/// The element that gets `DragEnd`.
	pub source:  NodeId,
	/// The host took the request ([`crate::HostRequest::StartDrag`]), or
	/// the document carries it ([`Document::drag_inside`]).
	started:     bool,
	/// The pointer whose moves carry the drag inside the window, until it
	/// lifts or is canceled ([`Document::drag_inside`]).
	follows:     Option<u32>,
}

/// The system drag over the document, from `DragEnter` to `DragLeave` or
/// `Drop`.
#[derive(Clone, Copy, Debug)]
pub(super) struct Dropping {
	/// The element under the pointer that got `DragEnter`.
	target:  Option<NodeId>,
	/// What the drag carries.
	kinds:   DragKinds,
	/// Operations the source allows.
	allowed: DragOps,
	/// The answer of the last `DragOver`.
	answer:  Option<DropOp>,
}

impl InputState {
	/// The document's answer to the system drag over it: the operation the
	/// deepest element answering the last `DragOver` chose (within the
	/// source's allowed operations), `None` to reject it or when no drag is
	/// over the document. Hosts pass it on after every
	/// [`InputEvent::DragEnter`](super::InputEvent::DragEnter) and
	/// [`InputEvent::DragOver`](super::InputEvent::DragOver).
	pub fn drop_operation(&self) -> Option<DropOp> {
		self.dropping.and_then(|d| d.answer)
	}

	/// The drag out of the window in progress ([`Document::start_drag`]),
	/// until [`InputEvent::DragEnd`](super::InputEvent::DragEnd).
	pub const fn drag_out(&self) -> Option<&DragOut> {
		self.drag_out.as_ref()
	}

	/// The drag out the host has yet to start, marked started
	/// ([`crate::HostRequest::StartDrag`]; hosts that drag nothing out of the
	/// window call [`Document::drag_inside`] before draining instead).
	pub(super) fn start_drag(&mut self) -> Option<DragOut> {
		let out = self.drag_out.as_mut().filter(|out| !out.started)?;
		out.started = true;
		Some(out.clone())
	}
}

impl Document {
	/// Drags `data` out of the window (Electron's `webContents.startDrag`):
	/// `image` follows the pointer (the host's default when `None`),
	/// `allowed` is what targets may do. Call it while handling the pointer
	/// press (or, on macOS and Windows, a move while the button is down):
	/// the host starts the drag after the handler returns and reports the
	/// outcome as `DragEnd` to the pressed element (the root without a
	/// press), with the performed operation ([`Event::drop_operation`];
	/// `None` when canceled or rejected).
	///
	/// On the web only a drag from the primary `PointerDown` of a mouse or
	/// pen leaves the page: the browser arms it at the press and starts it
	/// once the pointer moves past its threshold (a release without moving
	/// ends it with `None`); one requested later (a move past the app's own
	/// threshold) or by a finger stays inside the page, as on iOS and
	/// Android, where the drag stays inside the window, following the press
	/// ([`Document::drag_inside`]).
	///
	/// The press no longer clicks, a finger's press opens no context menu
	/// and pans nothing, and a text selection drag it started stops. A new
	/// request replaces one still in progress (whose source then gets no
	/// `DragEnd`).
	pub fn start_drag(&mut self, data: DragData, image: Option<DragImage>, allowed: DragOps) {
		let source = match &mut self.input.press {
			Some(press) => {
				press.no_click = true;
				let (id, target) = (press.pointer.id, press.target);
				self.input.touch.dragging(id);
				target
			},
			None => self.root(),
		};
		self.input.drag = None;
		self.input.drag_out =
			Some(DragOut { data, image, allowed, source, started: false, follows: None });
	}
}

impl Document {
	/// Carries the drag the document asked for ([`Document::start_drag`])
	/// inside the window, for hosts that drag nothing out of it (iOS,
	/// Android): they call it after every event in place of handing the
	/// request on ([`crate::HostRequest::StartDrag`]). The pressing
	/// pointer's moves then drag over the document as a system drag's
	/// would (`DragEnter`, `DragOver` at the element under it), its release
	/// drops there when that element accepted the drag, Esc or a cancel
	/// abandons it, and `DragEnd` reaches the source with the operation the
	/// target chose (`None`: abandoned or rejected). No image follows the
	/// pointer. A drag asked for with no press to follow ends at once.
	/// Returns whether a handler ran.
	pub fn drag_inside(&mut self) -> bool {
		let pointer = self.input.press.map(|press| press.pointer.id);
		let Some(out) = self.input.drag_out.as_mut().filter(|out| !out.started) else {
			return false;
		};
		out.started = true;
		out.follows = pointer;
		pointer.is_none() && end(self, None)
	}
}

/// The events a system drag would bring for `event` while the document
/// carries its drag inside the window ([`Document::drag_inside`]); `None` when
/// `event` is not the drag's. The followed pointer's moves drag over the
/// window (`DragEnter`, then `DragOver`); its release drops on the target
/// that accepted the drag (else leaves it), is delivered, then ends the
/// drag with the target's operation; its cancel abandons the drag around
/// its own delivery, and Esc abandons it swallowed, as a system drag
/// swallows it.
pub(super) fn carry(doc: &mut Document, event: &InputEvent) -> Option<SmallVec<[InputEvent; 3]>> {
	let answer = doc.input.drop_operation();
	let entered = doc.input.dropping.is_some();
	let out = doc.input.drag_out.as_mut()?;
	let id = out.follows?;
	let events = match *event {
		InputEvent::PointerMove { x, y, pointer, mods } if pointer.id == id => {
			let allowed = out.allowed;
			return Some(smallvec![if entered {
				InputEvent::DragOver { x, y, allowed, mods }
			} else {
				InputEvent::DragEnter { x, y, kinds: out.data.kinds(), allowed, mods }
			}]);
		},
		InputEvent::PointerUp { x, y, pointer, .. } if pointer.id == id => {
			let ends = answer.map_or(InputEvent::DragLeave, |op| InputEvent::Drop {
				x,
				y,
				data: out.data.clone(),
				op,
			});
			smallvec![ends, event.clone(), InputEvent::DragEnd(answer)]
		},
		InputEvent::PointerCancel { id: canceled } if canceled == id => {
			smallvec![InputEvent::DragLeave, event.clone(), InputEvent::DragEnd(None)]
		},
		InputEvent::KeyDown { key: Key::Escape, .. } => {
			smallvec![InputEvent::DragLeave, InputEvent::DragEnd(None)]
		},
		_ => return None,
	};
	out.follows = None;
	Some(events)
}

/// A drag event of `kind` at `target` carrying `d`'s details.
const fn event(
	kind: EventKind,
	target: NodeId,
	d: &Dropping,
	pos: gfx::Vec2,
	mods: Modifiers,
) -> Event {
	let mut event = Event::new(kind, target);
	event.x = pos.x;
	event.y = pos.y;
	event.mods = mods;
	event.kinds = d.kinds;
	event.allowed = d.allowed;
	event
}

/// A drag entered the window at `hit`: `DragEnter` there, then `DragOver`.
pub(super) fn enter(
	doc: &mut Document,
	hit: Option<NodeId>,
	pos: gfx::Vec2,
	kinds: DragKinds,
	allowed: DragOps,
	mods: Modifiers,
) -> bool {
	let ran = leave(doc);
	doc.input.dropping = Some(Dropping { target: None, kinds, allowed, answer: None });
	ran | over(doc, hit, pos, allowed, mods)
}

/// The drag moved to `hit`: `DragEnter` there and `DragLeave` at the previous
/// target when it changed, then `DragOver`, whose answer the document keeps.
pub(super) fn over(
	doc: &mut Document,
	hit: Option<NodeId>,
	pos: gfx::Vec2,
	allowed: DragOps,
	mods: Modifiers,
) -> bool {
	let d = doc.input.dropping.get_or_insert_with(|| Dropping {
		target: None,
		kinds: DragKinds::default(),
		allowed,
		answer: None,
	});
	d.allowed = allowed;
	let (old, d) = (d.target, *d);
	let mut ran = false;
	if old != hit {
		if let Some(state) = &mut doc.input.dropping {
			state.target = hit;
		}
		if let Some(new) = hit {
			ran |= dispatch(doc, &mut event(EventKind::DragEnter, new, &d, pos, mods));
		}
		if let Some(old) = old {
			ran |= dispatch(doc, &mut event(EventKind::DragLeave, old, &d, pos, mods));
		}
	}
	let answer = hit.and_then(|target| {
		let mut over = event(EventKind::DragOver, target, &d, pos, mods);
		ran |= dispatch(doc, &mut over);
		over.drop_operation().filter(|&op| allowed.contains(op))
	});
	if let Some(state) = &mut doc.input.dropping {
		state.answer = answer;
	}
	ran
}

/// The drag left the window (or was canceled): `DragLeave` at the target.
pub(super) fn leave(doc: &mut Document) -> bool {
	let Some(d) = doc.input.dropping.take() else {
		return false;
	};
	let pos = doc.input.pointer.unwrap_or_default();
	d.target.is_some_and(|target| {
		let mut leave = event(EventKind::DragLeave, target, &d, pos, Modifiers::default());
		dispatch(doc, &mut leave)
	})
}

/// The drag was dropped with `op`: `Drop` at the target when it accepted
/// the drag, then its `DragLeave`.
pub(super) fn drop(
	doc: &mut Document,
	hit: Option<NodeId>,
	pos: gfx::Vec2,
	data: DragData,
	op: DropOp,
) -> bool {
	let mut ran = false;
	if let Some(Dropping { target: Some(target), allowed, .. }) = doc.input.dropping
		&& !(doc.contains(target) && doc.is_attached(target))
	{
		ran |= over(doc, hit, pos, allowed, Modifiers::default());
	}
	let Some(d) = doc.input.dropping.take() else {
		return ran;
	};
	let Some(target) = d.target else {
		return ran;
	};
	if d.answer.is_some() {
		let mut drop = event(EventKind::Drop, target, &d, pos, Modifiers::default());
		drop.kinds = data.kinds();
		drop.data = Some(data);
		drop.drop_op = Some(op);
		ran |= dispatch(doc, &mut drop);
	}
	let mut leave = event(EventKind::DragLeave, target, &d, pos, Modifiers::default());
	ran | dispatch(doc, &mut leave)
}

/// The drag out of the window ended with `op`: `DragEnd` at its source.
pub(super) fn end(doc: &mut Document, op: Option<DropOp>) -> bool {
	let Some(out) = doc.input.drag_out.take() else {
		return false;
	};
	let mut end = Event::new(EventKind::DragEnd, out.source);
	let p = doc.input.pointer.unwrap_or_default();
	end.x = p.x;
	end.y = p.y;
	end.kinds = out.data.kinds();
	end.allowed = out.allowed;
	end.drop_op = op;
	dispatch(doc, &mut end)
}
