//! Input: platform-agnostic input events in, DOM-style dispatch out.
//!
//! Hit testing ([`crate::paint::hits`]) finds the target (the wheel's also
//! stops at `pointer-events: -stencil-wheel` content, which passes the rest
//! of the pointer's input through); handlers run
//! target → ancestors (bubbling) until one calls [`Event::stop`]. Default
//! actions run unless [`Event::prevent`] is called: wheel scrolls the nearest
//! scroll container (chaining, `overscroll-behavior`, then settling onto a
//! scroll-snap position). Discrete wheel travel glides
//! ([`crate::WheelScroll`]) unless [`crate::HostPrefs::smooth_scroll`] is off;
//! precise gestures stay direct, and reduced motion or turning the
//! preference off resolves pending travel.
//! Clicks focus focusable elements, keys edit a
//! focused `<input>` or `<textarea>`, or reach the focused element with an
//! [`EditContext`] as [`EventKind::BeforeInput`] ([`edit`]: app-owned text
//! such as a code editor's). The module also maintains the
//! `:hover` / `:active` / `:focus*` state flags, pointer capture, the cursor
//! (CSS `cursor`, I-beam over selectable text) and the tooltip to show
//! (`title`, or an icon-only control's `aria-label`, after the pointer rests;
//! see [`Tooltip`]). Hover holds while the pointer heads for something hover
//! revealed (`-stencil-aim`, [`Document::set_aim_host`]: the safe triangle,
//! [`aim`]). Popups presented as light-dismiss top layers close when
//! a press, scroll or pinch starts outside them, before any handler sees it.
//! System drag and drop follows HTML5's (`dragenter`,
//! `dragover`, `dragleave`, `drop`, `dragend`): drops onto the window reach
//! the element under the pointer that accepts them in `DragOver`
//! ([`Event::set_drop_operation`], [`InputState::drop_operation`]), and
//! [`Document::start_drag`] drags the app's data out (or within the window,
//! where the host drags nothing out: [`Document::drag_inside`]). Text fields
//! are spell-checked through a driver-provided [`spelling::SpellChecker`]
//! following the HTML `spellcheck` attribute ([`spelling`]). A host whose
//! text system edits fields itself (Apple Pencil writing on iPadOS) finds
//! the fields under the pencil ([`Document::handwriting_fields`]), focuses
//! the one written in ([`InputEvent::FocusField`]), measures its characters
//! ([`Document::field_lines`]) and selects the range it then types over
//! ([`InputEvent::Select`]).
//!
//! Pointer events carry the [`Pointer`] behind them (mouse, pen or touch;
//! [`Event::pointer`]); a host that takes a pen or touch contact away sends
//! [`InputEvent::PointerCancel`], delivered as [`EventKind::PointerCancel`]
//! with no release or click; a press whose release never came (a second
//! press of the same pointer and button) is canceled the same way before
//! the new press. Gestures: trackpad and two-finger pinches
//! arrive as [`EventKind::Magnify`], rotations as [`EventKind::Rotate`]
//! (a phased gesture stays with the element its `Began` hit), two-finger
//! double taps as [`EventKind::SmartMagnify`] — none has a default action.
//! A horizontal trackpad scroll that no scroll container takes is offered as
//! a navigation [`EventKind::Swipe`], which a handler claims by preventing
//! its `Began` (Safari's back/forward swipe; see [`crate::SwipeTuning`]);
//! three fingers moving together on the trackpad
//! ([`InputEvent::FingerSwipe`]) are offered the same way in any direction,
//! and discrete three-finger swipes arrive as a lone `Ended`
//! ([`Event::swipe_kind`] tells the two apart). Force
//! Touch pressure reaching stage 2 during a press fires
//! [`EventKind::ForceClick`]. Touch contacts get the defaults of a touch
//! screen: no hover or tooltip, a tap clicks, a drag past the touch slop
//! pans the nearest scroll container (canceling the press) with
//! rubber-band overscroll, momentum and spring back after the finger lifts
//! (the host's [`crate::InputTuning`]), a long press opens the context
//! menu (a secondary press, no click; an element declaring `-stencil-hold`
//! presses in under the finger meanwhile, [`hold`])
//! or, on selectable text, selects the word and offers Copy when it lifts,
//! and two fingers pinch and rotate; where the host asks for them
//! ([`crate::HostCaps::selection_handles`]), a selection made after a
//! touch shows drag handles at its ends that move them, with the host's
//! loupe ([`handles`]); CSS `touch-action` takes pans and
//! pinches away (`none`: every finger reaches the document as its own
//! pointer, as drawing surfaces need; [`InputState::raw_touches`]). Pen
//! pointers say when their eraser end is used ([`Pointer::eraser`]); a move
//! may carry the host's predicted samples ([`Event::predicted`]); Apple
//! Pencil double taps and squeezes arrive at the focused element as
//! [`EventKind::Pencil`]. Momentum and springs keep
//! [`Document::update`] asking for frames; the long-press timer is part of
//! [`Document::next_timer_due`] and fires from [`Document::run_callbacks`].
//! Where the platform ends trackpad scrolls without momentum
//! ([`crate::HostCaps::kinetic_wheel`]), the engine coasts them on itself as
//! momentum-phase Wheel events, sent from [`Document::run_callbacks`].
//! Overlay scrollbars flash when the pointer enters their container, stay
//! shown while it is over one, and drag by their thumb ([`scrollbar`]); a
//! text selection dragged past a scroll container's edge scrolls it
//! ([`autoscroll`]).
//!
//! Handlers receive `&mut Document`, so handlers may mutate the tree
//! freely (removed nodes are skipped). Events raised by default actions and
//! document-level calls (Focus, Blur, Input, Scroll) are queued and delivered
//! at the end of [`Document::handle_input`] (or by
//! [`Document::dispatch_pending`]).

mod aim;
mod assist;
mod autoscroll;
mod caret;
pub(crate) mod dismiss;
pub(crate) mod dispatch;
mod drag;
pub mod edit;
mod field;
mod focus;
mod gesture;
pub(crate) mod glyphs;
pub(crate) mod handles;
mod hold;
mod host_text;
mod keys;
mod kinetic;
mod momentum;
mod pointer;
mod region;
mod resizer;
pub(crate) mod scroll;
mod scrollbar;
mod select;
mod shortcut;
mod smooth;
mod snap;
pub mod spelling;
mod swipe;
#[cfg(test)]
mod tests;
mod tooltip;
mod touch;
mod wheel_smooth;

use std::{collections::VecDeque, rc::Rc};

pub(crate) use assist::perform as perform_action;
pub use caret::{CARET_BLINK_TIMEOUT_MS, CaretAnimation};
pub(crate) use caret::{caret_due, caret_fading, caret_opacity, caret_paint};
pub use drag::{DragImage, DragOut};
pub use edit::{AccessibleText, BeforeInput, EditContext, MAX_ACCESSIBLE_TEXT};
pub(crate) use field::input_scroll;
pub use field::{FieldBehavior, FieldHighlight, FieldIdentity, FieldMetrics, FieldSpan};
pub(crate) use handles::paint as paint_handles;
pub use host_text::{FieldLine, FieldLinesKey, HostText};
pub use pointer::PressFocus;
pub use scroll::{ScrollBehavior, ScrollBlock};
pub(crate) use scroll::{align_axis, programmatic_scroller};
pub(crate) use select::Bounds;
#[cfg(test)]
pub(crate) use select::set_selection;
pub use shortcut::{KeyPress, Shortcut, ShortcutError};
use smallvec::SmallVec;
use stencil_hash::{HashMap, HashSet};
pub use stencil_input::{
	Blob, Code, Cursor, DragData, DragKinds, DragOps, DropOp, EditCommand, EventKind, Held, Key,
	Keymap, Modifiers, PencilAction, PencilGesture, Pointer, PointerButton, PointerType,
	ScrollPhase, SwipeDirection,
};
pub use tooltip::{HoverTiming, HoverWatch, Tooltip};

use crate::{Document, ElementState, HostRequest, NodeId, gfx, paint::Hits};

/// A position in the document's text: a text node and a byte offset into it.
///
/// DOM `Range` boundary points inside text nodes: returned by
/// [`Document::text_position_at`], measured by [`Document::caret_rect`] and
/// [`Document::text_rects`], and the ends of a [`Selection`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextPos {
	/// The text node.
	pub node:   NodeId,
	/// Byte offset into the node's text.
	pub offset: usize,
	revision:   u64,
}

impl TextPos {
	/// Capture a byte boundary in the node's current revision. Consumers reject
	/// removed nodes, superseded revisions and offsets inside a UTF-8 character.
	pub fn new(doc: &Document, node: NodeId, offset: usize) -> Self {
		Self { node, offset, revision: doc.node(node).text_revision }
	}

	/// Whether this boundary point still indexes the revision it was taken from.
	pub fn is_current(self, doc: &Document) -> bool {
		let node = doc.node(self.node);
		doc.contains(self.node)
			&& self.revision == node.text_revision
			&& match &node.kind {
				crate::NodeKind::Text(text) => text.is_char_boundary(self.offset),
				crate::NodeKind::Element(_) => {
					self.offset == 0
						|| node
							.input
							.painted_text
							.as_ref()
							.is_some_and(|painted| self.offset <= painted.end())
				},
			}
	}
}

/// The physical side of a key press, as the host reports it: which key it
/// was and what it types alone. Shortcuts match through it
/// ([`Shortcut::pressed`]); the default knows neither.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Physical {
	/// The key at that position of a US keyboard, whatever the layout;
	/// [`Code::Unidentified`] when the host cannot name it.
	pub code:      Code,
	/// What the key types with no modifier held on the active layout (`2`
	/// for the key whose Shift types `@` or `'`); `None` when it types no
	/// character or the host cannot tell.
	pub unshifted: Option<char>,
}

/// Where the pointer of a move will probably be next ([`Event::predicted`],
/// DOM `PointerEvent.getPredictedEvents()`), as the host predicted it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerSample {
	/// Position in viewport CSS px.
	pub x:        f32,
	/// Position in viewport CSS px.
	pub y:        f32,
	/// Normalized pressure `0..=1`, as [`Pointer::pressure`].
	pub pressure: f32,
	/// Pen tilt in degrees, as [`Pointer::tilt`].
	pub tilt:     gfx::Vec2,
	/// When, in document time ms (like [`Event::time`]).
	pub time:     f64,
}

/// An Apple Pencil gesture ([`EventKind::Pencil`], [`Event::pencil`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pencil {
	/// What the user did.
	pub gesture:   PencilGesture,
	/// What they want it to do.
	pub preferred: PencilAction,
	/// Where the Pencil hovered over the window (viewport CSS px), when the
	/// host knows; [`Event::x`] and [`Event::y`] carry it too.
	pub hover:     Option<gfx::Vec2>,
}

/// What made a [`EventKind::Swipe`] ([`Event::swipe_kind`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SwipeKind {
	/// A two-finger trackpad scroll gesture nothing scrolled: Safari's back /
	/// forward swipe.
	Scroll,
	/// Fingers moving together that never scroll: three on a trackpad (two on
	/// a touch screen, [`InputEvent::FingerSwipe`]), or a discrete
	/// three-finger `swipeWithEvent:` ([`InputEvent::Swipe`]).
	Fingers,
}

/// Raw input fed to [`Document::handle_input`] (translated from platform events
/// by the host). Positions are viewport CSS px.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs, reason = "variant docs describe their fields; x/y/mods are uniform")]
pub enum InputEvent {
	/// Pointer moved (viewport CSS px); `buttons` down while moving.
	PointerMove { x: f32, y: f32, pointer: Pointer, mods: Modifiers },
	/// Button pressed (a pen or finger touched down as `Primary`); `clicks`
	/// is the platform click count.
	PointerDown {
		x:       f32,
		y:       f32,
		button:  PointerButton,
		clicks:  u32,
		pointer: Pointer,
		mods:    Modifiers,
	},
	/// Button released (a pen or finger lifted).
	PointerUp {
		x:       f32,
		y:       f32,
		button:  PointerButton,
		pointer: Pointer,
		mods:    Modifiers,
	},
	/// The host took pen or touch contact `id` away; no `PointerUp` follows.
	PointerCancel { id: u32 },
	/// Pointer left the window.
	PointerLeave,
	/// Pinch: zoom by `scale` (this step's factor, `1 + magnification`)
	/// about `(x, y)`.
	Magnify { x: f32, y: f32, scale: f32, phase: ScrollPhase },
	/// Two-finger rotation by `degrees` (positive clockwise) about `(x, y)`.
	Rotate { x: f32, y: f32, degrees: f32, phase: ScrollPhase },
	/// Two-finger double tap at `(x, y)`.
	SmartMagnify { x: f32, y: f32 },
	/// Discrete swipe (three-finger `swipeWithEvent:`) at `(x, y)`.
	Swipe { x: f32, y: f32, direction: SwipeDirection },
	/// A step of three fingers moving together on a trackpad, over `(x,
	/// y)` (the pointer): `dx`/`dy` is this step's travel in trackpad points
	/// (positive: the fingers moved right / down), `phase` its course
	/// (`Began` with no travel, `Changed`s, then `Ended` when a finger lifts
	/// or `Canceled`). The document turns it into a [`EventKind::Swipe`]
	/// that follows the fingers (see [`crate::SwipeTuning::distance`]).
	FingerSwipe { x: f32, y: f32, dx: f32, dy: f32, phase: ScrollPhase },
	/// Force Touch pressure while the primary button is down: `stage` 0
	/// released, 1 click, 2 force click; `pressure` within the stage.
	Pressure { x: f32, y: f32, stage: u8, pressure: f32 },
	/// An Apple Pencil gesture; `phase` is a squeeze's course (`None` for a
	/// double tap). Fired as [`EventKind::Pencil`] at the focused element.
	Pencil { pencil: Pencil, phase: ScrollPhase },
	/// Scroll deltas in CSS px, web convention (positive `dy` scrolls content up
	/// / toward the end).
	Wheel {
		x:        f32,
		y:        f32,
		dx:       f32,
		dy:       f32,
		precise:  bool,
		phase:    ScrollPhase,
		momentum: ScrollPhase,
		mods:     Modifiers,
	},
	/// Key pressed (`repeat` for auto-repeat) at `physical`.
	KeyDown { key: Key, mods: Modifiers, repeat: bool, physical: Physical },
	/// The host's menu bar left the key press a handler held for it
	/// ([`Document::after_menus`]): what the handler held runs.
	KeyUnclaimed,
	/// Key released at `physical`.
	KeyUp { key: Key, mods: Modifiers, physical: Physical },
	/// Committed text for the focused field.
	Text(String),
	/// IME marked text for the focused field (`cursor` = selected range as
	/// UTF-8 byte offsets into `text`).
	Preedit { text: String, cursor: Option<(usize, usize)> },
	/// Editing command for the focused field.
	Command(EditCommand),
	/// The host's text system moved the focused text field's selection
	/// (Apple Pencil selecting words, or picking the range the next `Text`
	/// replaces): byte offsets into its value.
	Select { anchor: usize, focus: usize },
	/// The host's text system is about to write into text field `node`
	/// (Apple Pencil writing in it): it takes focus, its caret nearest
	/// viewport `(x, y)` unless it had focus already.
	FocusField { node: NodeId, x: f32, y: f32 },
	/// Clipboard text to insert (the host answers `EditCommand::Paste` with
	/// this).
	Paste(String),
	/// The window gained or lost key focus.
	WindowFocus(bool),
	/// A system drag carrying `kinds` entered the window; the source allows
	/// `allowed`. The document's answer is [`InputState::drop_operation`]
	/// afterwards.
	DragEnter {
		x:       f32,
		y:       f32,
		kinds:   DragKinds,
		allowed: DragOps,
		mods:    Modifiers,
	},
	/// The drag moved or its modifiers changed; answer as for `DragEnter`.
	DragOver { x: f32, y: f32, allowed: DragOps, mods: Modifiers },
	/// The drag left the window or was canceled.
	DragLeave,
	/// The drag was dropped with the accepted operation `op`.
	Drop { x: f32, y: f32, data: DragData, op: DropOp },
	/// The drag out of the window ([`Document::start_drag`]) ended with the
	/// operation the target performed (`None`: canceled or rejected).
	DragEnd(Option<DropOp>),
}

/// A dispatched event, passed to handlers.
#[derive(Clone, Debug)]
pub struct Event {
	/// What happened.
	pub kind:           EventKind,
	/// The innermost node the event is about.
	pub target:         NodeId,
	/// The node whose handler is running (changes while bubbling).
	pub current:        NodeId,
	/// Why a layer received [`EventKind::Dismiss`]. Only meaningful for that
	/// event.
	pub dismiss_reason: crate::top_layer::DismissReason,
	/// Pointer position in viewport CSS px (pointer and wheel events).
	pub x:              f32,
	/// Pointer position in viewport CSS px.
	pub y:              f32,
	/// Button for pointer down/up/click.
	pub button:         PointerButton,
	/// The pointer behind a pointer, click or force-click event (the mouse
	/// for others).
	pub pointer:        Pointer,
	/// Gesture phase (`Magnify`, `Rotate`, `Swipe`, a trackpad's `Wheel`).
	pub phase:          ScrollPhase,
	/// Momentum phase of a `Wheel` after the fingers lifted (the platform's
	/// or the engine's coast).
	pub momentum:       ScrollPhase,
	/// Zoom factor of this `Magnify` step (1 otherwise).
	pub scale:          f32,
	/// Rotation of this `Rotate` step in degrees, positive clockwise.
	pub rotation:       f32,
	/// The way the fingers moved (`Swipe`).
	pub swipe:          Option<SwipeDirection>,
	/// What made a `Swipe`.
	pub swipe_kind:     SwipeKind,
	/// A `Swipe`'s progress toward navigating, `0..=1`.
	pub progress:       f32,
	/// Click count (1, 2, …) for pointer down / click / dblclick.
	pub clicks:         u32,
	/// Wheel deltas in CSS px (web convention). Unlike the DOM's, a `Wheel`
	/// handler may rewrite them: the default scroll moves by what they hold
	/// after dispatch (a tab strip turning a vertical wheel sideways).
	pub delta:          gfx::Vec2,
	/// Whether wheel deltas are pixel-precise (trackpad).
	pub precise:        bool,
	/// Modifier keys.
	pub mods:           Modifiers,
	/// Key for key events.
	pub key:            Option<Key>,
	/// The physical key of a `KeyDown` or `KeyUp`.
	pub physical:       Physical,
	/// What the drag carries (drag events).
	pub kinds:          DragKinds,
	/// Operations the drag source allows (drag events).
	pub allowed:        DragOps,
	/// What was dropped (`Drop`).
	pub data:           Option<DragData>,
	/// What the native view reported (`Native`), as its extension's type
	/// ([`Event::native`] reads it).
	pub native:         Option<std::rc::Rc<dyn std::any::Any>>,
	/// The text input (`BeforeInput`).
	pub before_input:   Option<BeforeInput>,
	/// Where the pointer of a `PointerMove` will probably be next, oldest
	/// first, when the host predicted it ([`Document::set_predicted`]; DOM
	/// `getPredictedEvents()`): empty otherwise.
	pub predicted:      Vec<PointerSample>,
	/// The Apple Pencil gesture (`Pencil`).
	pub pencil:         Option<Pencil>,
	/// The transitioned longhand (`TransitionEnd`, `TransitionCancel`).
	pub property:       Option<crate::css::Property>,
	/// The `animation-name` (`AnimationEnd`, `AnimationCancel`).
	pub animation:      Option<Rc<str>>,
	/// When it happened, in document time ms: the host's timestamp of the
	/// input behind it ([`Document::set_input_time`]), else the document
	/// clock ([`Document::now`]) when it was dispatched (synthesized and
	/// scenario input, events outside input).
	pub time:           f64,
	/// A `Scroll` that scroll anchoring made ([`crate::anchor`]): content
	/// changed above the scrollport and the offset followed it, so what
	/// shows did not move. Handlers that treat scrolls as the user's (a
	/// view unpinning from its end) ignore these.
	pub anchored:       bool,
	stopped:            bool,
	prevented:          bool,
	/// The node whose handler first called [`Event::prevent`] (the claimant
	/// of a `Swipe` `Began`).
	prevented_by:       Option<NodeId>,
	/// [`Event::keep_focus`] was called.
	focus_kept:         bool,
	/// The drop operation: the answer (`DragOver`), the accepted operation
	/// (`Drop`) or the performed one (`DragEnd`).
	drop_op:            Option<DropOp>,
	/// The node whose handler answered first ([`Event::set_drop_operation`]).
	answered:           Option<NodeId>,
}

impl Event {
	/// A new event of `kind` at `target` with zeroed details.
	pub const fn new(kind: EventKind, target: NodeId) -> Self {
		Self {
			kind,
			target,
			current: target,
			dismiss_reason: crate::top_layer::DismissReason::Request,
			x: 0.0,
			y: 0.0,
			button: PointerButton::Primary,
			pointer: Pointer::MOUSE,
			phase: ScrollPhase::None,
			momentum: ScrollPhase::None,
			scale: 1.0,
			rotation: 0.0,
			swipe: None,
			swipe_kind: SwipeKind::Scroll,
			progress: 0.0,
			clicks: 0,
			delta: gfx::Vec2::ZERO,
			precise: false,
			mods: Modifiers {
				shift:     false,
				secondary: false,
				alt:       false,
				primary:   false,
				alt_right: false,
			},
			key: None,
			physical: Physical { code: Code::Unidentified, unshifted: None },
			kinds: DragKinds { files: 0, text: false, urls: false },
			allowed: DragOps::NONE,
			data: None,
			native: None,
			before_input: None,
			predicted: Vec::new(),
			pencil: None,
			property: None,
			animation: None,
			time: 0.0,
			anchored: false,
			stopped: false,
			prevented: false,
			prevented_by: None,
			focus_kept: false,
			drop_op: None,
			answered: None,
		}
	}

	/// What the element's native view reported (`Native`), when it is a `T`.
	pub fn native<T: 'static>(&self) -> Option<&T> {
		self.native.as_deref()?.downcast_ref()
	}

	/// The key press of a key event, for keymap matching
	/// ([`Shortcut::pressed`]); `None` for other events.
	pub fn key_press(&self) -> Option<KeyPress> {
		let key = self.key?;
		Some(KeyPress { key, mods: self.mods, physical: self.physical })
	}

	/// Answers a `DragOver` (HTML `dropEffect` plus `preventDefault`): a drop
	/// here would perform `op`; `None` rejects the drag. The deepest answering
	/// element decides: once a node's handler answered, ancestors' answers are
	/// ignored (the node's own later handlers may still change it). An
	/// operation outside [`Event::allowed`] rejects. Ignored on other events.
	pub fn set_drop_operation(&mut self, op: Option<DropOp>) {
		if self.kind == EventKind::DragOver && self.answered.is_none_or(|n| n == self.current) {
			self.answered = Some(self.current);
			self.drop_op = op;
		}
	}

	/// The drop operation: the answer so far (`DragOver`), the accepted
	/// operation (`Drop`) or what the target did (`DragEnd`; `None` when the
	/// drag was canceled or rejected).
	pub const fn drop_operation(&self) -> Option<DropOp> {
		self.drop_op
	}

	/// Stops propagation (DOM `stopPropagation`): bubbling to ancestors, or,
	/// from a capture-phase handler
	/// ([`Document::on_capture`](crate::Document::on_capture)), the rest of the
	/// path down to the target and back.
	pub const fn stop(&mut self) {
		self.stopped = true;
	}

	/// Suppresses the default action (DOM `preventDefault`).
	pub const fn prevent(&mut self) {
		self.prevented = true;
		if self.prevented_by.is_none() {
			self.prevented_by = Some(self.current);
		}
	}

	/// Keeps focus where it is through a primary `PointerDown`'s default
	/// action, which would otherwise move it to the nearest focusable
	/// ancestor of the target (or blur): the press still places a caret or
	/// starts a document selection, unlike [`Event::prevent`]. For content
	/// whose keys belong to an element a handler focused (a terminal's
	/// surfaces, whose keys go to its program). Ignored on other events.
	pub const fn keep_focus(&mut self) {
		self.focus_kept = true;
	}

	/// Whether [`Event::stop`] was called.
	pub const fn is_stopped(&self) -> bool {
		self.stopped
	}

	/// Whether [`Event::prevent`] was called.
	pub const fn is_prevented(&self) -> bool {
		self.prevented
	}

	/// The payload of a `KeyDown` or `KeyUp`, for handlers that read keys
	/// without picking through every field; `None` for other kinds.
	pub fn as_key(&self) -> Option<KeyEvent> {
		if !matches!(self.kind, EventKind::KeyDown | EventKind::KeyUp) {
			return None;
		}
		Some(KeyEvent { key: self.key?, physical: self.physical, mods: self.mods })
	}

	/// The payload of a pointer event (`PointerDown`/`Up`/`Move`/`Enter`/
	/// `Leave`/`Cancel`, `LostPointerCapture`, `Click`, `DblClick`,
	/// `ForceClick`) for pointer handlers; `None` for other kinds.
	pub fn as_pointer(&self) -> Option<PointerEvent<'_>> {
		use EventKind as K;
		matches!(
			self.kind,
			K::PointerDown
				| K::PointerUp
				| K::PointerMove
				| K::PointerEnter
				| K::PointerLeave
				| K::PointerCancel
				| K::LostPointerCapture
				| K::Click
				| K::DblClick
				| K::ForceClick
		)
		.then_some(PointerEvent {
			x:         self.x,
			y:         self.y,
			button:    self.button,
			pointer:   self.pointer,
			mods:      self.mods,
			clicks:    self.clicks,
			predicted: &self.predicted,
		})
	}

	/// The payload of a `Wheel`, with its deltas writable (the default scroll
	/// moves by what they hold after dispatch), for wheel handlers that
	/// redirect scrolling; `None` for other kinds.
	pub fn as_wheel_mut(&mut self) -> Option<WheelEvent<'_>> {
		(self.kind == EventKind::Wheel).then_some(WheelEvent {
			x:        self.x,
			y:        self.y,
			delta:    &mut self.delta,
			precise:  self.precise,
			phase:    self.phase,
			momentum: self.momentum,
			mods:     self.mods,
		})
	}

	/// The payload of a system drag event (`DragEnter`, `DragOver`,
	/// `DragLeave`, `Drop`, `DragEnd`) for drop-target handlers; `None` for
	/// other kinds.
	pub fn as_drag(&self) -> Option<DragEvent<'_>> {
		use EventKind as K;
		matches!(self.kind, K::DragEnter | K::DragOver | K::DragLeave | K::Drop | K::DragEnd)
			.then_some(DragEvent {
				x:       self.x,
				y:       self.y,
				kinds:   self.kinds,
				allowed: self.allowed,
				data:    self.data.as_ref(),
				mods:    self.mods,
			})
	}
}

/// What a `KeyDown` or `KeyUp` carries ([`Event::as_key`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
	/// The logical key.
	pub key:      Key,
	/// The physical key.
	pub physical: Physical,
	/// Modifier keys.
	pub mods:     Modifiers,
}

/// What a pointer event carries ([`Event::as_pointer`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerEvent<'a> {
	/// Position in viewport CSS px.
	pub x:         f32,
	/// Position in viewport CSS px.
	pub y:         f32,
	/// Button of a down, up or click.
	pub button:    PointerButton,
	/// The pointer (kind, id, pressure, tilt).
	pub pointer:   Pointer,
	/// Modifier keys.
	pub mods:      Modifiers,
	/// Click count of a down or click.
	pub clicks:    u32,
	/// Where a `PointerMove`'s pointer will probably be next
	/// ([`Event::predicted`]).
	pub predicted: &'a [PointerSample],
}

/// What a `Wheel` carries ([`Event::as_wheel_mut`]); writing `delta`
/// rewrites the event's deltas.
#[derive(Debug)]
pub struct WheelEvent<'a> {
	/// Pointer position in viewport CSS px.
	pub x:        f32,
	/// Pointer position in viewport CSS px.
	pub y:        f32,
	/// The event's deltas in CSS px ([`Event::delta`]).
	pub delta:    &'a mut gfx::Vec2,
	/// Whether the deltas are pixel-precise (trackpad).
	pub precise:  bool,
	/// Gesture phase of a trackpad scroll.
	pub phase:    ScrollPhase,
	/// Momentum phase after the fingers lifted.
	pub momentum: ScrollPhase,
	/// Modifier keys.
	pub mods:     Modifiers,
}

/// What a system drag event carries ([`Event::as_drag`]).
#[derive(Clone, Copy, Debug)]
pub struct DragEvent<'a> {
	/// Pointer position in viewport CSS px.
	pub x:       f32,
	/// Pointer position in viewport CSS px.
	pub y:       f32,
	/// What the drag carries.
	pub kinds:   DragKinds,
	/// Operations the drag source allows.
	pub allowed: DragOps,
	/// What was dropped (`Drop`).
	pub data:    Option<&'a DragData>,
	/// Modifier keys.
	pub mods:    Modifiers,
}

/// Per-node input bookkeeping.
///
/// Holds what scroll containers, edit contexts and cursors need inline, and
/// the text-field state of `<input>` and
/// `<textarea>` elements boxed behind [`NodeInput::value`] and friends, so
/// other elements carry one pointer for it.
#[derive(Debug, Default)]
pub struct NodeInput {
	/// Explicit scroll writes (not layout clamps or anchor correction).
	pub(crate) scroll_revision: u64,
	/// Horizontal scroll of an `<input>`'s text in CSS px (keeps the caret
	/// visible; a `<textarea>` scrolls as a scroll container instead).
	pub scroll_x: f32,
	/// Document time (ms) of the last scroll of this container (overlay
	/// scrollbar fade).
	pub last_scroll: f64,
	/// Rubber-band displacement of a scroll container's content past its
	/// scroll range `[x, y]` in CSS px, in scroll-offset terms (negative past
	/// the start, positive past the end): a touch pan stretching past an edge,
	/// or momentum overshooting one, until it springs back. Paint only
	/// ([`crate::Node::painted_scroll`]); the scroll offset stays in range.
	pub overscroll: gfx::Vec2,
	/// The host's input method is off while this text input is focused
	/// ([`Document::set_ime`]).
	ime_off: bool,
	/// This text input takes a secret, as a password input does
	/// ([`Document::set_secret`]).
	secret: bool,
	/// Text-field state, boxed on the element's first edit (`None` reads as
	/// [`FieldState::EMPTY`]).
	field: Option<Box<FieldState>>,
	/// The edit context (elements given one with
	/// [`Document::set_edit_context`]).
	pub(crate) edit: Option<Box<edit::EditState>>,
	/// The text the app keeps in place of the value
	/// ([`Document::set_host_text`]).
	pub(crate) host_text: Option<Box<host_text::HostText>>,
	/// Host text identity for delayed selections; excludes glyph/selection
	/// updates.
	pub(crate) host_value_revision: u64,
	/// Host text and line stops as shared with the host's input method.
	pub(crate) host_lines_revision: u64,
	/// The cursor shown over the element in place of its computed `cursor`
	/// ([`Document::set_cursor`]).
	pub(crate) cursor: Option<Cursor>,
	/// The text a selection covering the element copies in place of its
	/// content ([`Document::set_copy_text`]).
	copy_text: Option<Box<str>>,
	/// What the element's source has around its text
	/// ([`Document::set_copy_marks`]).
	copy_marks: Option<Box<CopyMarks>>,
	/// What a selection inside the element copies in place of its drawn
	/// text ([`Document::set_copy_source`]).
	copy_source: Option<Rc<dyn SourceCopy>>,
	/// The text the element paints itself, which the selection runs
	/// through ([`Document::set_painted_text`]).
	painted_text: Option<Rc<dyn PaintedText>>,
}

/// What [`NodeInput::field`] reads for elements whose field state was never
/// created.
static EMPTY_FIELD: FieldState = FieldState::EMPTY;

crate::lazy::vacant!(NodeInput, NodeInput {
	scroll_revision:     0,
	scroll_x:            0.0,
	last_scroll:         0.0,
	overscroll:          gfx::Vec2::ZERO,
	ime_off:             false,
	secret:              false,
	field:               None,
	edit:                None,
	host_text:           None,
	host_value_revision: 0,
	host_lines_revision: 0,
	cursor:              None,
	copy_text:           None,
	copy_marks:          None,
	copy_source:         None,
	painted_text:        None,
});

impl NodeInput {
	/// The text field's value (empty for other elements); read by hosts'
	/// text systems and tools.
	pub fn value(&self) -> &str {
		&self.field().value
	}

	/// The text field's caret byte offset into [`NodeInput::value`] (0 for
	/// other elements); read by hosts' text systems and tools.
	pub fn caret(&self) -> usize {
		self.field().caret
	}

	/// The text field's selection anchor byte offset (`== caret` when
	/// collapsed); read by hosts' text systems and tools.
	pub fn anchor(&self) -> usize {
		self.field().anchor
	}

	/// The text field's IME composition in progress, shown at the caret;
	/// read by views that mirror a field's composition (terminals).
	pub fn preedit(&self) -> Option<&Preedit> {
		self.field().preedit.as_ref()
	}

	/// The text-field state; the empty one when it was never created.
	/// Read by field editing, layout, paint and accessibility.
	pub(crate) fn field(&self) -> &FieldState {
		self.field.as_deref().unwrap_or(&EMPTY_FIELD)
	}

	/// The text-field state, boxed on first use: called by the edits that
	/// make an element a text field (value, caret, composition, behavior).
	pub(crate) fn field_mut(&mut self) -> &mut FieldState {
		self.field.get_or_insert_default()
	}
}

/// Text-field state of an `<input>` or `<textarea>` ([`NodeInput::field`]):
/// layout shapes `value` (with `preedit` spliced in at `caret`), paint
/// draws caret and selection from it.
#[derive(Debug, Default)]
pub(crate) struct FieldState {
	/// Current field value.
	pub(crate) value:     String,
	/// Caret byte offset into `value`.
	pub(crate) caret:     usize,
	/// Selection anchor byte offset (`== caret` when collapsed).
	pub(crate) anchor:    usize,
	/// IME composition in progress, shown at `caret`.
	pub(crate) preedit:   Option<Preedit>,
	/// Document time (ms) of the last caret move; blink phase starts there.
	caret_epoch:          f64,
	/// Undo history (text fields that were edited).
	history:              Option<Box<field::History>>,
	/// Paragraph x a textarea's caret keeps across consecutive Up/Down moves.
	goal_x:               Option<f32>,
	/// Counts changes of the caret/anchor independently of edits to the value.
	selection_generation: u64,
	/// Logical identity and last model value, for controlled fields only.
	controlled:           Option<Box<field::Controlled>>,
	/// Counts value changes (spelling results carry the generation they were
	/// computed for).
	generation:           u64,
	/// Spelling marks (text fields that were spell-checked).
	spelling:             Option<Box<spelling::FieldSpelling>>,
	/// Editing beyond plain text ([`Document::set_field_behavior`]).
	behavior:             Option<Box<dyn FieldBehavior>>,
}

impl FieldState {
	/// A field that was never edited: what elements without field state read.
	const EMPTY: Self = Self {
		value:                String::new(),
		caret:                0,
		anchor:               0,
		preedit:              None,
		caret_epoch:          0.0,
		history:              None,
		goal_x:               None,
		generation:           0,
		selection_generation: 0,
		controlled:           None,
		spelling:             None,
		behavior:             None,
	};

	fn set_selection(&mut self, caret: usize, anchor: usize) {
		if (self.caret, self.anchor) != (caret, anchor) {
			self.caret = caret;
			self.anchor = anchor;
			self.selection_generation = self.selection_generation.wrapping_add(1);
		}
	}
}

/// IME marked text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preedit {
	/// Marked text.
	pub text:   String,
	/// Selected range inside the marked text, in bytes.
	pub cursor: Option<(usize, usize)>,
}

/// A document text selection between two text positions, in the order the
/// user made it (`anchor` may follow `focus`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
	/// Where the selection started.
	pub anchor: TextPos,
	/// Where it currently ends.
	pub focus:  TextPos,
}

/// Text an element paints itself (a terminal's cells) that the document
/// text selection runs through as it does laid-out text
/// ([`Document::set_painted_text`]).
///
/// Positions in it are offsets from 0 to [`PaintedText::end`] in reading
/// order, which only the element interprets: a [`TextPos`] at the element
/// with that offset. A selection starting, ending or passing through the
/// element covers the offsets between its ends there, which the element
/// highlights ([`PaintedText::show`]) and copies ([`PaintedText::text`])
/// among the document's text.
pub trait PaintedText {
	/// The offset after the last character (the first is 0).
	fn end(&self) -> usize;
	/// The offset nearest viewport point `pos` (CSS px): 0 above the text,
	/// [`PaintedText::end`] below it.
	fn offset_at(&self, doc: &Document, pos: gfx::Vec2) -> usize;
	/// The word around offset `at`, as a double click selects it.
	fn word(&self, at: usize) -> (usize, usize);
	/// The line around offset `at`, as a triple click selects it.
	fn line(&self, at: usize) -> (usize, usize);
	/// The text between offsets `from` and `to`, as copying takes it.
	fn text(&self, from: usize, to: usize) -> String;
	/// The viewport rects (CSS px) of what [`PaintedText::show`] highlights
	/// where it shows.
	fn rects(&self, doc: &Document) -> Vec<gfx::Rect>;
	/// Highlights offsets `from..to`, or nothing (`None`).
	fn show(&self, doc: &mut Document, range: Option<(usize, usize)>);
}

impl std::fmt::Debug for dyn PaintedText {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("PaintedText")
	}
}

/// What an element's source has around its text and the element doesn't draw
/// ([`Document::set_copy_marks`]): a code span's backticks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyMarks {
	/// Before the text.
	pub open:  Box<str>,
	/// After the text.
	pub close: Box<str>,
}

/// How a document's selection copies as text where content conventions
/// decide ([`Document::set_selection_serializer`]), such as rendered
/// Markdown's blank lines between blocks.
///
/// Without one, copied lines join with one line break and only `::marker`
/// boxes head their list item's line; table cells, list indents,
/// [`Document::set_copy_text`] and [`Document::set_copy_marks`] apply either
/// way.
pub trait SelectionSerializer {
	/// Whether element `node`, entered or left between two copied lines,
	/// sets them apart by a blank line.
	fn spaced(&self, doc: &Document, node: NodeId) -> bool;

	/// Whether generated `::before` box `before` draws its parent list
	/// item's marker (a list styled `list-style: none` drawing its own), so
	/// it heads the item's line like a `::marker`.
	fn before_is_marker(&self, doc: &Document, before: NodeId) -> bool;

	/// Whether element `node` copies as one line: the text of the boxes it
	/// lays out side by side (a flex row's items) joins with no line break.
	fn one_line(&self, _doc: &Document, _node: NodeId) -> bool {
		false
	}
}

/// What a selection inside an element copies in place of the text drawn
/// there: the source it was drawn from, such as rendered Markdown's
/// ([`Document::set_copy_source`]).
pub trait SourceCopy {
	/// The source a selection from `from` to `to` covers of the element:
	/// `None` for an end outside it (the selection starts before it or ends
	/// after it). `None` when the selection covers no source of it: the
	/// element then copies the text drawn in it.
	fn copy(&self, doc: &Document, from: Option<TextPos>, to: Option<TextPos>) -> Option<String>;
}

impl std::fmt::Debug for dyn SourceCopy {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("SourceCopy")
	}
}

/// The system edit menu of a document.
///
/// The system edit menu a document asks the host to show
/// ([`Document::show_edit_menu`]): a touch's long press in a text field
/// ([`touch`]) or on selected text. Its items reach the document as the
/// [`EditCommand`]s they name; iOS shows it (`UIEditMenuInteraction`), other
/// hosts drop it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EditMenu {
	/// What the menu points at in viewport CSS px (the caret, the
	/// selection): it shows beside it, never over it.
	pub rect:       gfx::Rect,
	/// Copy is offered (something is selected).
	pub copy:       bool,
	/// Cut is offered (something editable is selected).
	pub cut:        bool,
	/// Paste is offered (an editable field; the host adds it only while
	/// the clipboard holds text or a picture).
	pub paste:      bool,
	/// Select All is offered (there is more to select).
	pub select_all: bool,
}

#[derive(Debug, Default, PartialEq)]
enum Loupe {
	#[default]
	Unchanged,
	Show(gfx::Vec2),
	Hide,
}

/// Document-wide input state (hovered chain, pressed node, focus, capture,
/// cursor, tooltip, gestures, touch).
#[derive(Default)]
pub struct InputState {
	/// Cursor the elements under the pointer ask for.
	pub(crate) cursor: Cursor,
	/// Cursor shown in its place wherever the pointer is
	/// ([`Document::override_cursor`]).
	cursor_override: Option<Cursor>,
	/// The tooltip to draw now: shown once the pointer rested
	/// [`crate::InputTuning::tooltip_delay_ms`] on an element with a `title`
	/// (see [`Tooltip`]).
	pub(crate) tooltip: Option<Tooltip>,
	/// Rest timer, warm and dismissed state behind `tooltip`.
	tip: tooltip::TooltipTimer,
	/// Press, key, scroll, blur and drag dismissals of hover UI so far
	/// ([`InputState::dismissals`]).
	dismissals: u64,
	/// Caret rect `[x, y, w, h]` in viewport CSS px of the focused text field
	/// (for IME).
	pub(crate) caret: Option<gfx::Rect>,
	/// The focused element.
	pub(crate) focused: Option<NodeId>,
	/// Current document text selection.
	pub(crate) selection: Option<Selection>,
	/// The elements painting text the selection runs through
	/// ([`Document::set_painted_text`]), each with the offsets it last
	/// highlighted.
	painted: Vec<(NodeId, Option<(usize, usize)>)>,
	/// How the selection copies where content conventions decide
	/// ([`Document::set_selection_serializer`]).
	serializer: Option<Rc<dyn SelectionSerializer>>,
	/// The elements the window takes pointer input over; `None`: all of it
	/// ([`Document::set_input_region`]).
	input_region: Option<Vec<NodeId>>,
	/// Text for the host to put on the clipboard (set by copy/cut;
	/// [`HostRequest::Clipboard`]).
	pub(crate) copied: Option<String>,
	/// The HTML flavor of `copied`, set with it by a rich copy (rendered
	/// Markdown, a table); the host takes both, and drops this one alone.
	pub(crate) copied_html: Option<String>,
	/// The Markdown flavor of `copied`, set with it by a copy of rendered
	/// Markdown ([`crate::Document::copy_markdown`]).
	pub(crate) copied_markdown: Option<String>,
	/// A view's selected text for the system primary selection
	/// ([`HostRequest::PrimarySelection`]).
	pub(crate) primary: Option<String>,
	/// A middle-click paste request ([`HostRequest::PastePrimary`]).
	pub(crate) paste_primary: bool,
	/// A view took typing ([`HostRequest::HidePointer`]).
	pub(crate) hide_pointer: bool,
	/// The app committed a composition itself
	/// ([`HostRequest::EndComposition`]).
	pub(crate) end_composition: bool,
	/// A finger or pen tapped (its press clicked; [`HostRequest::Tapped`]).
	pub(crate) tapped: Option<PointerType>,
	/// The edit menu to show ([`Document::show_edit_menu`];
	/// [`HostRequest::EditMenu`]).
	pub(crate) edit_menu: Option<EditMenu>,
	/// The pending loupe update for a selection handle's drag
	/// ([`HostRequest::Loupe`]).
	loupe: Loupe,
	/// Whether selections show drag handles, and the one dragged
	/// ([`handles`]).
	handles: handles::HandleState,
	/// The text field whose edit menu was asked for last, until a press, key
	/// or the next command: Select All from it shows the menu again
	/// ([`assist::field_menu`]).
	menu_field: Option<NodeId>,
	/// The drag out of the window requested with [`Document::start_drag`],
	/// until its `DragEnd`.
	drag_out: Option<DragOut>,
	/// The system drag over the document.
	dropping: Option<drag::Dropping>,
	/// Deepest hovered element.
	hovered: Option<NodeId>,
	/// The generated `::before`/`::after` box of `hovered` under the pointer
	/// (its own `cursor` applies).
	hovered_pseudo: Option<NodeId>,
	/// Elements with `:hover`, deepest first.
	hover_chain: Vec<NodeId>,
	/// Hover held while the pointer heads for something hover revealed
	/// ([`aim`]).
	aim: Option<aim::Aim>,
	/// Overlays linked to the element whose hover reveals them, as
	/// `(target, host)` ([`Document::set_aim_host`]).
	aim_links: Vec<(NodeId, NodeId)>,
	/// Elements with `:active`, deepest first.
	active_chain: Vec<NodeId>,
	/// Elements with `:focus-within`, deepest first.
	focus_chain: Vec<NodeId>,
	/// The pressed button, while down.
	press: Option<Press>,
	/// The selection or scrollbar drag in progress, while the primary
	/// button is down.
	drag: Option<Drag>,
	/// Document time of the last selection drag autoscroll step, while the
	/// pointer is past a scrollable edge ([`autoscroll`]).
	autoscroll_at: Option<f64>,
	/// The scroll container whose overlay scrollbar the pointer is over or
	/// drags ([`scrollbar`]).
	bar: Option<NodeId>,
	/// Last pointer position in the window.
	pointer: Option<gfx::Vec2>,
	/// Changes that can affect a still pointer's target since the last hit
	/// test ([`InputState::moved`], [`InputState::moved_inside`]).
	moved: HashMap<NodeId, HoverMove>,
	/// Cursor style or explicit override changed on a node since the last
	/// hover update: refreshes [`Self::cursor`] without a hit test when no
	/// geometry moved.
	cursor_dirty: bool,
	/// Scratch of [`crate::paint::shows_moves`].
	moved_seen: HashSet<NodeId>,
	/// A pointer pressed or moved focus last (Blink `LastFocusType() ==
	/// kMouse`, and any primary press: `focus::pointer_pressed`).
	last_focus_mouse: bool,
	/// A key without Control/Option/Command went down since the last primary
	/// press (Blink `HadKeyboardEvent`).
	had_keyboard_event: bool,
	/// The window is not key (no caret blinking).
	window_blurred: bool,
	/// A text field's caret moved or its value changed: bring it into view
	/// after layout.
	reveal: Option<NodeId>,
	/// The caret last followed; an explicit scroll parks the draft instead.
	following_caret: Option<NodeId>,
	/// Caret opacity last painted.
	caret_alpha: f32,
	/// Caret cycle shared by painting and scheduling.
	caret_animation: CaretAnimation,
	/// The key press an open IME composition kept from handlers
	/// (`keys::down`), until the next input other than the IME's commit and
	/// commands: handed to them if the IME passes it back as a command.
	ime_key: Option<KeyPress>,
	/// The host's menu bar gets the next key press handlers leave
	/// ([`Document::set_menus_next`]).
	menus_next: bool,
	/// What a handler does with the key press if the menu bar leaves it
	/// ([`Document::after_menus`]), until the next input.
	held_key: Option<Box<dyn FnOnce(&mut Document)>>,
	/// The host's timestamp of the input being handled (document time ms),
	/// until [`Document::handle_input`] returns.
	time: Option<f64>,
	/// The host's predicted samples of the pointer move being handled
	/// ([`Document::set_predicted`]), until [`Document::handle_input`] returns.
	predicted: Vec<PointerSample>,
	/// Events raised by default actions and document calls, awaiting delivery.
	pending: VecDeque<Event>,
	/// Recently scrolled boxes whose overlay scrollbars are fading.
	scrolling: SmallVec<[NodeId; 4]>,
	/// The box a trackpad scroll gesture latched onto.
	latch: Option<NodeId>,
	/// The element the Wheel events of the trackpad scroll gesture go to.
	wheel_target: Option<NodeId>,
	/// The mouse-wheel transaction under way (see `scroll::wheel_target`).
	wheel_ticks: Option<scroll::Ticks>,
	/// Document time (ms) hover holds still until after the last Wheel
	/// event, while the scroll goes on
	/// ([`crate::InputTuning::hover_hold_ms`] after it).
	hover_until: Option<f64>,
	/// Running smooth scrolls.
	smooth: SmallVec<[smooth::Animation; 2]>,
	/// Critically damped discrete mouse-wheel glides.
	wheels: SmallVec<[wheel_smooth::Animation; 2]>,
	/// User scrolls of scroll-snap containers awaiting their end.
	snaps: SmallVec<[snap::Pending; 2]>,
	/// Engine-driven momentum and overscroll springs of touch pans.
	motions: SmallVec<[momentum::Motion; 1]>,
	/// Engine-driven momentum of trackpad scrolls.
	kinetic: kinetic::Kinetic,
	/// The elements holding the phased magnify and rotate gestures.
	gestures: gesture::Latches,
	/// The navigation swipe the trackpad scroll gesture may turn into.
	swipe: swipe::Track,
	/// The navigation swipe three fingers on the trackpad are making.
	fingers: swipe::Fingers,
	/// Two fingers scroll on the trackpad: a phased precise scroll gesture
	/// moved and has not ended (three touches meanwhile are no swipe).
	two_fingers: bool,
	/// Touch contacts and what they are doing.
	touch: touch::TouchState,
	/// Other independent controls pressed in this sequence.
	lanes: SmallVec<[touch::arena::Lane; 1]>,
	/// The press-in of the element a held touch is on.
	hold: hold::Hold,
	/// The selection's endpoints in tree order.
	ordered: Option<(TextPos, TextPos)>,
	/// The text caret is not painted (screenshots).
	caret_hidden: bool,
	/// The spelling checker and the fields awaiting a check.
	spelling: spelling::SpellState,
}

impl InputState {
	/// Stops one container's pending discrete wheel travel.
	pub(crate) fn cancel_wheel(&mut self, node: NodeId) {
		if self.wheels.is_empty() {
			return;
		}
		let before = self.wheels.len();
		self.wheels.retain(|a| a.node != node);
		if self.wheels.len() != before {
			self.snaps.retain(|p| p.node != node);
		}
	}

	/// Whether the text caret is hidden (see [`Document::set_caret_hidden`]).
	pub const fn caret_hidden(&self) -> bool {
		self.caret_hidden
	}

	/// Cursor the host should show: the override
	/// ([`Document::override_cursor`]), else the one the elements under the
	/// pointer ask for.
	pub const fn cursor(&self) -> Cursor {
		match self.cursor_override {
			Some(cursor) => cursor,
			None => self.cursor,
		}
	}

	/// The tooltip to draw now: shown once the pointer rested
	/// [`crate::InputTuning::tooltip_delay_ms`] on an element with a `title`
	/// (see [`Tooltip`]).
	pub const fn tooltip(&self) -> Option<&Tooltip> {
		self.tooltip.as_ref()
	}

	/// An explicit offset overrides caret-follow until the next focus/edit.
	pub(crate) fn scrolled_field(&mut self, node: NodeId) {
		if self.following_caret == Some(node) {
			self.following_caret = None;
			self.reveal = None;
		}
	}

	pub(crate) fn viewport_resized(&mut self) {
		self.reveal = self.following_caret.filter(|n| Some(*n) == self.focused);
	}

	/// Caret rect `[x, y, w, h]` in viewport CSS px of the focused text field
	/// (for IME).
	pub const fn caret(&self) -> Option<gfx::Rect> {
		self.caret
	}

	/// Current document text selection.
	pub const fn selection(&self) -> Option<Selection> {
		self.selection
	}

	/// Whether queued dispatch or hover work requires a document update.
	pub fn frame_work_pending(&self) -> bool {
		!self.pending.is_empty()
			|| ((!self.moved.is_empty() || self.cursor_dirty)
				&& self.pointer.is_some()
				&& self.press.is_none()
				&& !self.window_blurred)
	}

	/// Appends the requests made of the host since the last drain to `out`
	/// ([`Document::drain_host_requests`]).
	pub(crate) fn drain_host_requests(&mut self, out: &mut Vec<HostRequest>) {
		if std::mem::take(&mut self.paste_primary) {
			out.push(HostRequest::PastePrimary);
		}
		if let Some(kind) = self.tapped.take() {
			out.push(HostRequest::Tapped(kind));
		}
		match std::mem::take(&mut self.loupe) {
			Loupe::Unchanged => {},
			Loupe::Show(at) => out.push(HostRequest::Loupe(Some(at))),
			Loupe::Hide => out.push(HostRequest::Loupe(None)),
		}
		if let Some(menu) = self.edit_menu.take() {
			out.push(HostRequest::EditMenu(menu));
		}
		let html = self.copied_html.take();
		let markdown = self.copied_markdown.take();
		if let Some(text) = self.copied.take() {
			out.push(HostRequest::Clipboard { text, html, markdown });
		}
		if let Some(text) = self.primary.take() {
			out.push(HostRequest::PrimarySelection(text));
		}
		if std::mem::take(&mut self.hide_pointer) {
			out.push(HostRequest::HidePointer);
		}
		if std::mem::take(&mut self.end_composition) {
			out.push(HostRequest::EndComposition);
		}
		if let Some(out_drag) = self.start_drag() {
			out.push(HostRequest::StartDrag(out_drag));
		}
	}

	/// The button held down since a pointer press the document saw, until
	/// its release (drivers synthesize the release when a native loop, such
	/// as a context menu or a window drag, swallows it).
	pub fn pressed(&self) -> Option<PointerButton> {
		self.press.map(|press| press.button)
	}

	/// Which text input, if any, owns the primary press. Containers that
	/// normally take the keys defer to a field or its accessories.
	pub fn press_focus(&self) -> PressFocus {
		self.press.map_or_default(|press| press.focus)
	}

	/// The pointer behind the press [`InputState::pressed`] reports and its
	/// last position in viewport CSS px (the press point, updated by its
	/// moves; drivers synthesize a swallowed touch release there).
	pub fn pressed_pointer(&self) -> Option<(Pointer, gfx::Vec2)> {
		self.press.map(|press| (press.pointer, press.pos))
	}

	/// The last pointer position in viewport CSS px (`None` after the
	/// pointer left the window).
	pub const fn pointer(&self) -> Option<gfx::Vec2> {
		self.pointer
	}

	/// The scroll container whose overlay scrollbar the pointer is over or
	/// drags; paint shows it fully meanwhile.
	pub const fn bar(&self) -> Option<NodeId> {
		self.bar
	}

	/// Document time (ms) the tooltip the pointer rests on shows at, while
	/// one is pending (drivers wake for it).
	pub const fn tooltip_due(&self) -> Option<f64> {
		self.tip.due()
	}

	/// Document time (ms) a hover aim lets go unless the pointer closes in
	/// on its target, while one holds hover (drivers wake for it).
	pub(crate) fn aim_due(&self) -> Option<f64> {
		self.aim.map(|aim| aim.due)
	}

	/// Whether hover UI shows at once at document time `now`: a tooltip
	/// shows, or one hid less than [`crate::InputTuning::tooltip_warm_ms`]
	/// ago.
	pub fn tooltip_warm(&self, now: f64) -> bool {
		self.tooltip.is_some() || now < self.tip.warm_until()
	}

	/// The deepest hovered element (`None` while the pointer is out of the
	/// window; touches hover nothing).
	pub const fn hovered(&self) -> Option<NodeId> {
		self.hovered
	}

	/// How many times hover UI was dismissed so far: by a press, key,
	/// scroll, window blur or drag, which hide a tooltip. Hover UI drawn
	/// by a view (a hover card) closes when this moves.
	pub const fn dismissals(&self) -> u64 {
		self.dismissals
	}

	/// Document time (ms) a held touch opens the context menu at
	/// ([`crate::InputTuning::long_press_ms`] after it touched down), while
	/// one is pending (drivers wake for it; [`crate::run_callbacks`] fires
	/// it).
	pub fn long_press_due(&self) -> Option<f64> {
		touch::arena::due(self)
	}

	/// Whether a press extends the document text selection: a mouse drag
	/// from a press on text, or a finger whose long press selected text.
	/// Views that pan under a finger leave its moves to the selection.
	pub const fn selecting_text(&self) -> bool {
		matches!(self.drag, Some(Drag::Text { .. }))
	}

	/// Whether the fingers of the touch sequence in progress go to the
	/// document as pointers of their own rather than pinching: the first
	/// finger landed where `touch-action` allows no `pinch-zoom` (`none`,
	/// `pan-x`, …), on an independently activatable control, or while another
	/// pointer held a press. Hosts that recognize multi-finger gestures
	/// themselves (iOS) deliver further fingers raw while this holds.
	pub fn raw_touches(&self) -> bool {
		touch::arena::raw(self)
	}
}

impl Document {
	/// Hides or shows the focused text field's caret (screenshots hide it,
	/// like Playwright's `caret: "hide"`). Editing is unaffected.
	pub fn set_caret_hidden(&mut self, hidden: bool) {
		if self.input.caret_hidden != hidden {
			self.input.caret_hidden = hidden;
			if let Some(node) = self.focused() {
				self.mark_paint(node);
			}
		}
	}

	/// Turns the host's input method (IME) off for text field or edit context
	/// `node`, or back on (the default). While `node` is focused and it is
	/// off, no input method composes: keys type what the keyboard layout has
	/// on them. Drivers hand the focused element's choice to the host with
	/// its caret.
	pub fn set_ime(&mut self, node: NodeId, on: bool) {
		self.node_mut(node).input.ime_off = !on;
	}

	/// Whether text input `node` takes the input method
	/// ([`Self::set_ime`]).
	pub fn ime(&self, node: NodeId) -> bool {
		!self.node(node).input.ime_off
	}

	/// Marks text field or edit context `node` as taking a secret, as an
	/// `<input type="password">` does (a field standing in for one the app
	/// draws), or not (the default): while it is focused, phone keyboards
	/// type a password there ([`Self::password_focused`]), and a field shows
	/// its value as masks.
	pub fn set_secret(&mut self, node: NodeId, on: bool) {
		let input = &mut self.node_mut(node).input;
		if input.secret != on {
			input.secret = on;
			self.mark_layout(node);
		}
	}

	/// Stamps the input the next [`Document::handle_input`] feeds with the
	/// host's timestamp `ms` (document time: the host's event clock mapped onto
	/// the document timeline): its events and those it raises carry it as
	/// [`Event::time`]. Without it they carry the document clock.
	pub const fn set_input_time(&mut self, ms: f64) {
		self.input.time = Some(ms);
	}

	/// Hands the next [`Document::handle_input`], a pointer move, the host's
	/// predictions of where that pointer goes next (oldest first): its
	/// `PointerMove` events carry them as [`Event::predicted`].
	pub fn set_predicted(&mut self, samples: Vec<PointerSample>) {
		self.input.predicted = samples;
	}

	/// Asks the host to show the system edit menu `menu` (replacing one it
	/// shows); hosts without one drop it. A chosen item arrives as its
	/// [`EditCommand`].
	pub const fn show_edit_menu(&mut self, menu: EditMenu) {
		self.input.edit_menu = Some(menu);
	}
}

/// Selection granularity of a pointer drag (single, double, triple click).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
	/// Characters.
	Char,
	/// Words.
	Word,
	/// Whole paragraphs (inline formatting contexts / the whole field).
	Paragraph,
}

/// A primary-button pointer drag: extending a selection, moving a scrollbar
/// thumb or resizing a box.
#[derive(Clone, Copy, Debug)]
enum Drag {
	/// Selecting inside text field `node`; `origin` is the initially selected
	/// byte range (anchor twice for character drags).
	Field {
		/// Granularity.
		unit:   Unit,
		/// Initial byte range in its field and value generation.
		origin: field::FieldSpan,
	},
	/// Selecting document text; `origin` is the initially selected range.
	Text {
		/// Granularity.
		unit:   Unit,
		/// Initial range.
		origin: (TextPos, TextPos),
	},
	/// A finger's long press selected word `origin` (byte range) of the
	/// text the app keeps for focused input `node` ([`HostText`]): its
	/// moves extend the selection by words.
	Host {
		/// The input.
		node:   NodeId,
		/// The word selected first.
		origin: (usize, usize),
	},
	/// Moving the overlay scrollbar thumb of scroll container `node` along
	/// `axis` (0 horizontal, 1 vertical), held `grab` CSS px from its start.
	Thumb {
		/// The scroll container.
		node: NodeId,
		/// The bar's axis.
		axis: usize,
		/// Where along the thumb the pointer holds it.
		grab: f32,
	},
	/// Resizing box `node` by its resizer (`resize`) along `axes` (`[x, y]`).
	Resize {
		/// The box.
		node: NodeId,
		/// The axes it resizes along.
		axes: [bool; 2],
		/// The pointer's offset from the box's bottom-right border corner,
		/// window px, as it pressed.
		grab: gfx::Vec2,
	},
}

/// A pressed pointer button.
#[derive(Clone, Copy, Debug)]
struct Press {
	/// Element the press hit.
	target:   NodeId,
	/// The field or accessory identified before capture handlers run.
	focus:    PressFocus,
	/// Element receiving moves and the release.
	capture:  NodeId,
	/// Capture was set with [`Document::set_pointer_capture`].
	explicit: bool,
	/// The capture target's removal was reported
	/// ([`EventKind::LostPointerCapture`]).
	lost:     bool,
	/// Which button.
	button:   PointerButton,
	/// Platform click count of the press.
	clicks:   u32,
	/// The pointer that pressed.
	pointer:  Pointer,
	/// Its last position (viewport CSS px).
	pos:      gfx::Vec2,
	/// Where it went down (viewport CSS px).
	origin:   gfx::Vec2,
	/// A handler prevented the `PointerDown` or a `PointerMove`: the document
	/// handles the drag (a touch does not pan).
	claimed:  bool,
	/// The release clicks nothing (a prevented force click, a touch that
	/// moved past the slop or long-pressed).
	no_click: bool,
	/// The press reached Force Touch stage 2 ([`EventKind::ForceClick`]
	/// fired).
	forced:   bool,
	/// The gesture arena's verdict past the slop: given to a
	/// `data-gesture-drag` owner (`true`) or left to its target (`false`).
	won:      Option<bool>,
}

/// The state-flag chains input maintains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChainKind {
	/// `:hover`.
	Hover,
	/// `:active`.
	Active,
	/// `:focus-within`.
	FocusWithin,
}

/// Up to one chain of nodes (target plus ancestors).
type Chain = SmallVec<[NodeId; 32]>;

/// Sets or clears `flag` on `node` and invalidates the selectors that can
/// observe the flip, including `:has()` on other elements.
fn set_flag(doc: &mut Document, node: NodeId, flag: ElementState, on: bool) {
	let state = &mut doc.node_mut(node).element_state;
	if state.contains(flag) == on {
		return;
	}
	state.set(flag, on);
	crate::style::state_changed(doc, node, flag);
}

/// Makes `node` and its ancestors the chain of `kind`, flipping the flag on
/// nodes that left or joined. Returns `(left deepest first, joined outermost
/// first)`, or `None` when the chain is unchanged.
fn set_chain(doc: &mut Document, kind: ChainKind, node: Option<NodeId>) -> Option<(Chain, Chain)> {
	let flag = match kind {
		ChainKind::Hover => ElementState::HOVER,
		ChainKind::Active => ElementState::ACTIVE,
		ChainKind::FocusWithin => ElementState::FOCUS_WITHIN,
	};
	let chain: Chain = node.map_or_else(Chain::new, |n| doc.inclusive_ancestors(n).collect());
	let list = match kind {
		ChainKind::Hover => &mut doc.input.hover_chain,
		ChainKind::Active => &mut doc.input.active_chain,
		ChainKind::FocusWithin => &mut doc.input.focus_chain,
	};
	if list[..] == chain[..] {
		return None;
	}
	let mut old = std::mem::take(list);
	let mut left = Chain::new();
	for &n in &old {
		if !chain.contains(&n) && doc.contains(n) {
			if kind != ChainKind::Active || !doc.input.lanes.iter().any(|lane| lane.active(n)) {
				set_flag(doc, n, flag, false);
			}
			left.push(n);
		}
	}
	let mut joined = Chain::new();
	for &n in chain.iter().rev() {
		if !old.contains(&n) {
			set_flag(doc, n, flag, true);
			joined.push(n);
		}
	}
	old.clear();
	old.extend_from_slice(&chain);
	match kind {
		ChainKind::Hover => doc.input.hover_chain = old,
		ChainKind::Active => doc.input.active_chain = old,
		ChainKind::FocusWithin => doc.input.focus_chain = old,
	}
	Some((left, joined))
}

/// A live subtree acquired new ancestors. Keep the existing targets (and
/// capture/selection) while transferring their ancestor pseudo-classes.
pub(crate) fn relinked(doc: &mut Document, root: NodeId) {
	let state = doc.node(root).element_state;
	if state.contains(ElementState::FOCUS_WITHIN) {
		let focused = doc.focused();
		set_chain(doc, ChainKind::FocusWithin, focused);
	}
	if state.contains(ElementState::ACTIVE) {
		let active = doc.input.active_chain.first().copied();
		set_chain(doc, ChainKind::Active, active);
	}
}

/// The byte range of text node `text` covered by the document selection, if
/// any (paint draws `::selection` highlights from it).
pub fn selection_range(doc: &crate::Document, text: NodeId) -> Option<(usize, usize)> {
	select::Bounds::new(doc)?.range_in(doc, text)
}

/// The document selection as text (DOM `getSelection().toString()`).
///
/// Text nodes in tree order, a line break between lines (a blank line where
/// the document's [`SelectionSerializer`] spaces blocks apart), a list
/// item's marker (`::marker`, or a `::before` the serializer calls one) on
/// its first line, nested items indented by their parents' markers, table
/// cells tab-separated with a row per line, the copy text of an element
/// covered whole in place of its content ([`Document::set_copy_text`], a
/// formula's TeX), the [`CopyMarks`] the selection reaches, the selected part
/// of an element's [`PaintedText`]; empty when nothing is selected. Exactly
/// what is selected, as drawn: an element with a [`SourceCopy`] gives its
/// drawn text here
/// ([`selection_source`] gives its source).
pub fn selection_text(doc: &crate::Document) -> String {
	select::text(doc, false)
}

/// The document selection as [`selection_text`] does, but with sources.
///
/// It copies the source of what is selected in an element with a [`SourceCopy`]
/// ([`Document::set_copy_source`], a block of its own): a Markdown view's
/// Markdown (Copy as Markdown).
pub fn selection_source(doc: &crate::Document) -> String {
	select::text(doc, true)
}

/// The viewport rectangles (CSS px, through transforms and scrolling) the
/// document selection highlights, in document order (an element's
/// [`PaintedText`] giving its own); empty when nothing is selected.
pub fn selection_rects(doc: &crate::Document) -> Vec<gfx::Rect> {
	select::rects(doc)
}

/// Whether `node` can take focus (see [`Document::focus`]).
pub(crate) fn focusable(doc: &Document, node: NodeId) -> bool {
	focus::focusable(doc, node)
}

/// The user-scrollable range of `node`: the maximum offset `[left, top]` and
/// which axes the user may scroll (`overflow: auto | scroll`); `None` unless
/// it is a scroll container with something to scroll.
pub(crate) fn scroll_range(doc: &Document, node: NodeId) -> Option<(gfx::Vec2, [bool; 2])> {
	scroll::scroller(doc, node).map(|s| (s.max, s.user))
}

/// The color the focused field's caret paints in: `caret-color`, else the
/// text color.
pub(crate) fn caret_color(style: &crate::ComputedStyle) -> stencil_color::Rgba {
	match style.get(crate::css::Property::CaretColor) {
		crate::css::Value::Color(c) => *c,
		_ => style.color(crate::css::Property::Color),
	}
}

/// Advances time-based input state (touch momentum and overscroll springs,
/// discrete wheel glides, scroll-snap settles, smooth scrolls, selection drag
/// autoscroll, caret blink, overlay scrollbar fade, the tooltip delay). Returns
/// whether another frame is needed for it (the
/// caret blink, the tooltip delay and the long press are timers instead:
/// [`caret_due`], [`InputState::tooltip_due`], [`InputState::long_press_due`]).
pub(crate) fn tick(doc: &mut crate::Document) -> bool {
	if let Some(focused) = doc.input.focused
		&& (!doc.contains(focused) || !doc.is_attached(focused))
	{
		focus::set_focus(doc, None, focus::FocusType::Script);
	}
	tooltip::tick(doc);
	let moving = momentum::tick(doc) || kinetic::running(doc);
	let wheeling = wheel_smooth::tick(doc);
	let settling = snap::tick(doc);
	let smoothing = smooth::tick(doc);
	if moving || wheeling || settling || smoothing {
		select::follow_scroll(doc);
	}
	let autoscrolling = autoscroll::tick(doc);
	let fading = scroll::tick(doc);
	let mut caret_fading = false;
	if let Some(node) = focus::focused_field(doc) {
		// A caret move or value change outside `handle_input` (script value,
		// focus) is brought into view here.
		let follow = doc.input.reveal.take() == Some(node);
		if follow {
			doc.flush();
		}
		field::reveal(doc, node, follow);
		caret_fading = caret::tick(doc, node);
	} else if focus::edit_context(doc).is_none() {
		// A focused edit context keeps the caret its app reported.
		doc.input.caret = None;
	}
	moving || wheeling || settling || smoothing || autoscrolling || fading || caret_fading
}

/// Scroll anchoring moved `node`'s offset by `delta` ([`crate::anchor`]):
/// its running smooth scroll, wheel glide and snap tracking move with it, so
/// they land on the content they were heading for, and an anchored Scroll
/// event is queued.
pub(crate) fn anchored(doc: &mut Document, node: NodeId, delta: gfx::Vec2) {
	anchored_ends(doc, node, delta, delta);
}

fn anchored_ends(doc: &mut Document, node: NodeId, delta: gfx::Vec2, target_delta: gfx::Vec2) {
	smooth::shift_ends(doc, node, delta, target_delta);
	if delta == gfx::Vec2::ZERO {
		return;
	}
	wheel_smooth::shift(doc, node, delta);
	snap::shift(doc, node, delta);
	let mut event = Event::new(EventKind::Scroll, node);
	event.anchored = true;
	doc.input.pending.push_back(event);
}

/// Runs the document's due input timers — the long press of a held touch —
/// steps the engine's trackpad momentum ([`kinetic`]) and delivers events
/// queued outside input handling (Scroll events of momentum, snap and smooth
/// scrolls; Focus/Blur from document calls). Returns whether a handler ran.
/// Called by [`Document::run_callbacks`].
pub(crate) fn run_due(doc: &mut Document) -> bool {
	let mut ran = kinetic::run(doc, &crate::paint::hits);
	if doc.input.long_press_due().is_some_and(|due| due <= doc.now) {
		ran |= touch::arena::fire(doc);
		hold::sync(doc);
	}
	dispatch::flush_pending(doc) || ran
}

/// Whether input has work that can enter an app handler in [`run_due`].
pub(crate) fn callbacks_pending(doc: &Document) -> bool {
	!doc.input.pending.is_empty()
		|| kinetic::running(doc)
		|| doc.input.long_press_due().is_some_and(|at| at <= doc.now)
}

/// Hit testing used by [`handle`]: viewport point → the topmost nodes taking
/// the pointer and the wheel there.
type HitTest<'a> = &'a dyn Fn(&Document, f32, f32) -> Hits;

/// Where changes to a node could reach the stationary pointer. Changes to
/// the whole box include changes to its contents; the converse is not true.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HoverMove {
	/// The box itself or its descendants.
	Box,
	/// Only content inside the box.
	Inside,
}

impl InputState {
	/// `node`'s box or subtree moved or changed (layout moved it or it
	/// restyled): the next [`Document::update_hover`] hit-tests again if the
	/// pointer is where the subtree may paint.
	pub(crate) fn moved(&mut self, node: NodeId) {
		self.moved_within(node, None);
	}

	/// What `node` holds moved (its content scrolled or its children
	/// changed): the next [`Document::update_hover`] hit-tests again if the
	/// pointer is where its descendants may paint (inside it when it clips).
	pub(crate) fn moved_inside(&mut self, node: NodeId) {
		self.note(node, HoverMove::Inside);
	}

	/// Records the union of a box's old and new hit bounds, or `None` when
	/// they cannot be bounded without walking its whole subtree.
	pub(crate) fn moved_within(&mut self, node: NodeId, bounds: Option<crate::gfx::Rect>) {
		let Some(p) = self.pointer else { return };
		// A footprint is supplied only when it encloses *both* positions
		// and every descendant that can take a hit. Real pointer movement
		// hits afresh; a release at a new position also invalidates hover.
		if bounds.is_some_and(|r| p.x < r.x || p.y < r.y || p.x > r.right() || p.y > r.bottom()) {
			return;
		}
		self.note(node, HoverMove::Box);
	}

	/// Whether a movement could need a footprint.
	pub(crate) const fn tracks_hover(&self) -> bool {
		self.pointer.is_some()
	}

	/// A freed node can no longer reach the pointer. Unlinking its subtree
	/// already noted the parent it left.
	pub(crate) fn forget_hover_move(&mut self, node: NodeId) {
		if !self.moved.is_empty() {
			self.moved.remove(&node);
		}
		if self.hovered == Some(node) || self.hovered_pseudo == Some(node) {
			self.cursor_dirty = true;
		}
	}

	/// A node's cursor property or explicit cursor override changed: the next
	/// [`Document::update_hover`] recomputes the cursor without a hit test
	/// unless geometry also moved.
	pub(crate) fn cursor_changed(&mut self, node: NodeId) {
		if self.pointer.is_none() || self.cursor_dirty {
			return;
		}
		if self.hovered == Some(node)
			|| self.hovered_pseudo == Some(node)
			|| self.hover_chain.contains(&node)
			|| self.press.is_some_and(|p| p.explicit && p.capture == node)
		{
			self.cursor_dirty = true;
		}
	}

	/// Notes `change` for the next [`Document::update_hover`].
	fn note(&mut self, node: NodeId, change: HoverMove) {
		if self.pointer.is_some() {
			// Coalesce by live node, not by event count. A wheel hold or
			// blurred window may accumulate many frames before evaluation.
			let pending = self.moved.entry(node).or_insert(change);
			if change == HoverMove::Box {
				*pending = change;
			}
		}
	}

	/// Hover is up to date with every move so far.
	fn hover_settled(&mut self) {
		self.moved.clear();
		self.cursor_dirty = false;
	}

	/// While a scroll holds hover still at document time `now`
	/// ([`crate::InputTuning::hover_hold_ms`]), when it lets go.
	/// Accessibility geometry holds with it
	/// ([`crate::Document::accessibility_pending`]).
	pub(crate) fn hover_held(&self, now: f64) -> Option<f64> {
		self.hover_until.filter(|&until| now < until)
	}
}

/// [`Document::update_hover`] with an injectable hit test. Only what moved,
/// scrolled, restyled or changed children where the pointer is invalidates
/// its target (and the hovered element leaving the document); a repaint
/// alone (such as a caret blink) skips the hit test, and so does a blurred
/// window until it is key again, and a wheel scroll until it pauses
/// ([`crate::InputTuning::hover_hold_ms`]).
fn update_hover(doc: &mut Document, hit_test: HitTest<'_>) -> bool {
	let Some(pos) = doc.input.pointer else {
		// Entering again hit-tests afresh.
		doc.input.hover_settled();
		return false;
	};
	// An extension or the host's frame completion hook can have written
	// after fit. Never query an order for pending style or layout.
	if doc.needs_flush() {
		doc.flush();
	}
	// A hover aim that ran out of patience lets go under a still pointer
	// (dropped before any early return: a due in the past wakes every frame).
	let now = doc.now;
	let lapsed = doc.input.aim.take_if(|aim| now >= aim.due).is_some();
	let input = &doc.input;
	let geometry_dirty = !input.moved.is_empty();
	let cursor_dirty = input.cursor_dirty;
	if input.press.is_some() || input.window_blurred || (!geometry_dirty && !cursor_dirty && !lapsed)
	{
		return false;
	}
	// A drag released beyond the window's edge leaves the pointer there
	// (no exit follows): what moved waits for it to come back.
	let crate::gfx::Size { w, h } = doc.viewport;
	if pos.x < 0.0 || pos.y < 0.0 || pos.x > w || pos.y > h {
		return false;
	}
	if let Some(until) = input.hover_held(doc.now) {
		// What moved waits for the scroll to pause.
		doc.wake_at(until);
		return false;
	}
	let detached = [input.hovered, input.hovered_pseudo]
		.into_iter()
		.flatten()
		.any(|h| !doc.is_attached(h));
	if !geometry_dirty && !detached && !lapsed {
		doc.input.cursor_dirty = false;
		pointer::update_cursor(doc, pos);
		return false;
	}
	let mut seen = std::mem::take(&mut doc.input.moved_seen);
	let input = &doc.input;
	// The old target is evidence, too: its former hit region need no
	// longer be inside the current clips after a reparent or restyle.
	let stale = lapsed
		|| detached
		|| input
			.hover_chain
			.iter()
			.any(|n| input.moved.contains_key(n))
		|| crate::paint::shows_moves(doc, &input.moved, pos, &mut seen);
	doc.input.moved_seen = seen;
	doc.input.hover_settled();
	if !stale {
		if cursor_dirty {
			pointer::update_cursor(doc, pos);
		}
		return false;
	}
	let hit = pointer::target(doc, hit_test(doc, pos.x, pos.y).pointer);
	let hit = aim::steer(doc, hit, None, pos);
	let before = doc.input.hovered;
	let generation = doc.generation();
	let entered = pointer::hover(doc, hit, &pointer::PointerInput::at(pos, Modifiers::default()));
	let pending = dispatch::flush_pending(doc);
	// Reparenting the same target can change the hovered chain and enter
	// handlers just as a new target does.
	let changed = before != hit || entered || pending || generation != doc.generation();
	if changed {
		doc.flush();
	}
	pointer::update_cursor(doc, pos);
	changed
}

/// [`Document::handle_input`] with an injectable hit test.
fn handle(doc: &mut Document, event: InputEvent, hit_test: HitTest<'_>) -> bool {
	// A drag the document carries turns its pointer's input into the events
	// a system drag would bring.
	if let Some(events) = drag::carry(doc, &event) {
		let mut ran = false;
		for event in events {
			ran |= handle(doc, event, hit_test);
		}
		return ran;
	}
	// Hit testing reads laid-out inline spans: DOM changed since the last frame
	// (code run by a wake or an earlier event) would leave them naming
	// removed nodes.
	doc.flush_layout();
	if !doc.host.prefs.smooth_scroll || doc.reduced_motion {
		// Resolve a preference change before an interaction can cancel the
		// previously accepted travel.
		wheel_smooth::tick(doc);
	}
	let hit = |doc: &mut Document, x: f32, y: f32| pointer::target(doc, hit_test(doc, x, y).pointer);
	// Input starting at a point first dismisses the popups it falls outside
	// of; their closing changed the DOM, so it hits again.
	let hit_dismissing = |doc: &mut Document, x: f32, y: f32| {
		let target = hit(doc, x, y);
		if !dismiss::outside(doc, |_| target) {
			return target;
		}
		doc.flush_layout();
		hit(doc, x, y)
	};
	let starts = |phase: ScrollPhase| matches!(phase, ScrollPhase::None | ScrollPhase::Began);
	if matches!(event, InputEvent::PointerDown { .. } | InputEvent::Wheel { .. })
		&& kinetic::stop(doc, hit_test)
	{
		// The handlers of its end may have changed the DOM.
		doc.flush_layout();
	}
	match &event {
		InputEvent::PointerDown { .. }
		| InputEvent::Wheel { .. }
		| InputEvent::Magnify { .. }
		| InputEvent::Rotate { .. }
		| InputEvent::Swipe { .. }
		| InputEvent::FingerSwipe { phase: ScrollPhase::Began, .. }
		| InputEvent::KeyDown { .. }
		| InputEvent::WindowFocus(false)
		| InputEvent::DragEnter { .. } => tooltip::dismiss(doc),
		InputEvent::PointerLeave => tooltip::clear(doc),
		_ => {},
	}
	// Only a command right after it can come from a field's edit menu.
	if matches!(
		event,
		InputEvent::PointerDown { .. } | InputEvent::KeyDown { .. } | InputEvent::Text(_)
	) {
		doc.input.menu_field = None;
	}
	// A key the IME kept waits through the IME's answer to it (preedit,
	// commit, the key passed back as a command), nothing else.
	if !matches!(event, InputEvent::Preedit { .. } | InputEvent::Text(_) | InputEvent::Command(_)) {
		doc.input.ime_key = None;
	}
	if !matches!(event, InputEvent::KeyUnclaimed) {
		doc.input.held_key = None;
	}
	let handled = match event {
		InputEvent::PointerMove { x, y, pointer, mods } => {
			if let Some(ran) = handles::moved(doc, pointer.id, gfx::Vec2::new(x, y)) {
				return finish(doc, ran);
			}
			let target = hit(doc, x, y);
			// The hit is fresh: hover is up to date with the flushed layout.
			doc.input.hover_settled();
			scroll::end_ticks(doc, Some(gfx::Vec2::new(x, y)));
			let p = pointer::PointerInput {
				pos: gfx::Vec2::new(x, y),
				button: PointerButton::Primary,
				clicks: 0,
				pointer,
				mods,
			};
			if touch::takes(doc, &p, false) {
				touch::arena::with(doc, pointer.id, |d| touch::moved(d, target, p))
			} else {
				let ran = touch::arena::with(doc, pointer.id, |d| pointer::moved(d, target, p));
				tooltip::moved(doc);
				ran
			}
		},
		InputEvent::PointerDown { x, y, button, clicks, pointer, mods } => {
			let p = pointer::PointerInput { pos: gfx::Vec2::new(x, y), button, clicks, pointer, mods };
			// Selection handles take a finger's press before anything under
			// them.
			let direct = touch::takes(doc, &p, true) && button == PointerButton::Primary;
			if direct && handles::grab(doc, pointer.id, gfx::Vec2::new(x, y)) {
				return finish(doc, true);
			}
			handles::pressed(doc, direct);
			let target = hit_dismissing(doc, x, y);
			scroll::end_ticks(doc, None);
			if let Some(target) = target {
				wheel_smooth::cancel_path(doc, target);
			}
			if touch::takes(doc, &p, true) {
				touch::arena::down(doc, target, p, &hit)
			} else {
				touch::arena::pointer_down(doc, p, target)
			}
		},
		InputEvent::PointerUp { x, y, button, pointer, mods } => {
			if let Some(ran) = handles::up(doc, pointer.id) {
				return finish(doc, ran);
			}
			let target = hit(doc, x, y);
			let p =
				pointer::PointerInput { pos: gfx::Vec2::new(x, y), button, clicks: 0, pointer, mods };
			if touch::takes(doc, &p, false) {
				touch::arena::with(doc, pointer.id, |d| touch::up(d, target, p))
			} else {
				touch::arena::with(doc, pointer.id, |d| pointer::up(d, target, p))
			}
		},
		InputEvent::PointerCancel { id } => {
			handles::cancel(doc, id) || touch::arena::with(doc, id, |d| touch::cancel(d, id))
		},
		InputEvent::PointerLeave => pointer::leave(doc),
		InputEvent::Magnify { x, y, scale, phase } => {
			let target = if starts(phase) {
				hit_dismissing(doc, x, y)
			} else {
				hit(doc, x, y)
			};
			gesture::magnify(doc, target, gfx::Vec2::new(x, y), scale, phase)
		},
		InputEvent::Rotate { x, y, degrees, phase } => {
			let target = if starts(phase) {
				hit_dismissing(doc, x, y)
			} else {
				hit(doc, x, y)
			};
			gesture::rotate(doc, target, gfx::Vec2::new(x, y), degrees, phase)
		},
		InputEvent::SmartMagnify { x, y } => {
			let target = hit_dismissing(doc, x, y);
			gesture::smart_magnify(doc, target, gfx::Vec2::new(x, y))
		},
		InputEvent::Swipe { x, y, direction } => {
			let target = hit(doc, x, y);
			swipe::discrete(doc, target, gfx::Vec2::new(x, y), direction)
		},
		InputEvent::FingerSwipe { x, y, dx, dy, phase } => {
			let target = hit(doc, x, y);
			swipe::fingers(doc, target, gfx::Vec2::new(x, y), gfx::Vec2::new(dx, dy), phase)
		},
		InputEvent::Pressure { x, y, stage, pressure } => {
			gesture::pressure(doc, gfx::Vec2::new(x, y), stage, pressure)
		},
		InputEvent::Pencil { pencil, phase } => gesture::pencil(doc, pencil, phase),
		InputEvent::Wheel { x, y, dx, dy, precise, phase, momentum, mods } => {
			// A scroll starts with a wheel tick, or when a trackpad gesture's
			// fingers first move: fingers merely resting on it (AppKit's
			// `MayBegin`, a `Began` without a delta) are no scroll, and a
			// two-finger press, which opens a context menu, sends them.
			let moved = dx != 0.0 || dy != 0.0;
			let scroll_starts = match phase {
				ScrollPhase::None => true,
				ScrollPhase::Began | ScrollPhase::Changed => moved && !doc.input.two_fingers,
				ScrollPhase::Ended | ScrollPhase::Canceled => false,
			};
			if momentum == ScrollPhase::None
				&& scroll_starts
				&& dismiss::outside(doc, |doc| hit(doc, x, y))
			{
				doc.flush_layout();
			}
			let scale = doc.host.prefs.wheel_scale;
			let delta = gfx::Vec2::new(dx * scale, dy * scale);
			let wheel =
				scroll::Wheel { pos: gfx::Vec2::new(x, y), delta, precise, phase, momentum, mods };
			// Latched events skip the hit test (see `scroll::wheel`).
			let ran = scroll::wheel(doc, |doc| hit_test(doc, x, y), wheel);
			kinetic::track(doc, &wheel);
			ran
		},
		InputEvent::KeyDown { key, mods, physical, .. } => {
			let handled = keys::down(doc, key, mods, physical);
			doc.input.menus_next = false;
			handled
		},
		InputEvent::KeyUnclaimed => doc.input.held_key.take().is_some_and(|run| {
			run(doc);
			true
		}),
		InputEvent::KeyUp { key, mods, physical } => keys::up(doc, key, mods, physical),
		InputEvent::Text(text) => keys::text(doc, text, false),
		InputEvent::Paste(text) => keys::text(doc, text, true),
		InputEvent::Preedit { text, cursor } => keys::preedit(doc, Preedit { text, cursor }),
		InputEvent::Command(command) => keys::command(doc, command),
		InputEvent::Select { anchor, focus } => host_text::select(doc, anchor, focus),
		InputEvent::FocusField { node, x, y } => {
			host_text::focus_field(doc, node, gfx::Vec2::new(x, y))
		},
		InputEvent::WindowFocus(focused) => {
			doc.input.window_blurred = !focused;
			// Coming back, the caret blinks again from now (it may have gone
			// idle).
			if focused && let Some(node) = focus::focused_field(doc) {
				let now = doc.now;
				doc.node_mut(node).input.field_mut().caret_epoch = now;
			}
			focus::update_visible(doc);
			if let Some(node) = doc.focused() {
				doc.mark_paint(node);
			}
			!focused && swipe::blurred(doc)
		},
		InputEvent::DragEnter { x, y, kinds, allowed, mods } => {
			let target = hit(doc, x, y);
			drag::enter(doc, target, gfx::Vec2::new(x, y), kinds, allowed, mods)
		},
		InputEvent::DragOver { x, y, allowed, mods } => {
			let target = hit(doc, x, y);
			drag::over(doc, target, gfx::Vec2::new(x, y), allowed, mods)
		},
		InputEvent::DragLeave => drag::leave(doc),
		InputEvent::Drop { x, y, data, op } => {
			let target = hit(doc, x, y);
			drag::drop(doc, target, gfx::Vec2::new(x, y), data, op)
		},
		InputEvent::DragEnd(op) => drag::end(doc, op),
	};
	finish(doc, handled)
}

/// Ends [`handle`]'s turn: delivers the events it queued and brings a
/// field whose caret moved into view. Returns `handled`.
fn finish(doc: &mut Document, handled: bool) -> bool {
	dispatch::flush_pending(doc);
	hold::sync(doc);
	doc.input.time = None;
	doc.input.predicted.clear();
	field::flush_reveal(doc);
	handled
}

impl Document {
	/// Says whether the host's menu bar gets the next
	/// [`InputEvent::KeyDown`] should handlers leave it, so they can hold it
	/// ([`Self::after_menus`]): the window runtime calls it before each on
	/// macOS.
	pub const fn set_menus_next(&mut self, next: bool) {
		self.input.menus_next = next;
	}

	/// Holds the key press being handled until the host's menu bar had it:
	/// `run` acts on it if no menu item does. For handlers that take keys
	/// they do not know, as a terminal passing them to its program, which
	/// would otherwise take the shortcuts macOS and its user gave menu items.
	///
	/// Returns false, dropping `run`, when no menu bar is next: the caller
	/// acts on the key itself. The key's default action does not run.
	pub fn after_menus(&mut self, run: impl FnOnce(&mut Self) + 'static) -> bool {
		if self.input.menus_next {
			self.input.held_key = Some(Box::new(run));
		}
		self.input.menus_next
	}

	/// Whether a handler of the last input held its key for the menu bar
	/// ([`Self::after_menus`]): the host answers with
	/// [`InputEvent::KeyUnclaimed`] unless a menu item took it.
	pub const fn holds_key(&self) -> bool {
		self.input.held_key.is_some()
	}

	/// Feeds one input event: updates hover/active/focus state, dispatches to
	/// handlers, runs default actions and delivers the events they raised.
	///
	/// Returns whether anything handled it: a handler ran or a default action
	/// consumed it. Keys are the exception while a text field or an edit
	/// context is focused: only [`Event::prevent`] or a default action
	/// consumes a `KeyDown`, so unhandled keys reach the host's text input
	/// system (which answers with [`InputEvent::Text`] /
	/// [`InputEvent::Command`]). Text, preedit and paste are consumed when a
	/// field or an edit context is focused; editing commands when the field
	/// applied them or the edit context's handler prevented them.
	pub fn handle_input(&mut self, event: InputEvent) -> bool {
		handle(self, event, &crate::paint::hits)
	}

	/// Re-hit-tests the last pointer position after content moved under a
	/// stationary pointer (Blink's hover update after the frame lifecycle):
	/// flips `:hover` and fires `PointerLeave` / `PointerEnter` for the change,
	/// without a `PointerMove`. Call once per frame after [`Document::update`]
	/// (layout current). Skipped while the pointer is outside the window (or
	/// beyond its edge, where a drag released), a button is down (capture)
	/// or the window is not key, and when nothing moved, scrolled, restyled
	/// or changed children where the pointer is since the last hit test
	/// (outside the overflow clip of the nearest clipping ancestor of every
	/// such change) while the hovered element stays in the document, and
	/// held while a wheel scroll goes on (a wake-up asks
	/// for the frame it pauses in). Returns whether the hovered chain changed
	/// or a boundary handler ran (style is flushed again then; the caller
	/// should request another frame).
	pub fn update_hover(&mut self) -> bool {
		update_hover(self, &crate::paint::hits)
	}

	/// Delivers events queued outside [`Document::handle_input`] (Focus/Blur
	/// from [`Document::focus`] / [`Document::blur`]). Returns whether any
	/// handler ran.
	pub fn dispatch_pending(&mut self) -> bool {
		dispatch::flush_pending(self)
	}

	/// Clicks `node` (DOM `el.click()`): a Click with `clicks == 0`, as a
	/// keyboard activation sends, through its handlers. Returns whether any
	/// ran.
	pub fn click(&mut self, node: NodeId) -> bool {
		dispatch::dispatch(self, &mut Event::new(EventKind::Click, node))
	}
}
