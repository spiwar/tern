//! `StencilView`: the window's content view. A flipped, layer-backed
//! `NSView` whose backing layer is the `CAMetalLayer` the app renders into. It
//! owns the display link, the redraw timer, input translation, the
//! `NSTextInputClient` (IME) implementation, the window's menus (menu bar,
//! context menus, status item), its accessibility adapter and system drag
//! and drop (`NSDraggingDestination` for drops onto the window,
//! `NSDraggingSource` for the app's own drags out), and it dispatches
//! everything to the [`App`].

use std::{
	cell::{Cell, RefCell},
	ptr,
	sync::{Arc, atomic::AtomicBool},
};

use dispatch2::{DispatchQueue, MainThreadBound};
use objc2::{
	AnyThread, DefinedClass, MainThreadOnly, Message, define_class, msg_send,
	rc::{Retained, Weak},
	runtime::{AnyObject, Bool, ProtocolObject, Sel},
	sel,
};
use objc2_app_kit::{
	NSAllRomanInputSourcesLocaleIdentifier, NSAppearanceCustomization, NSAppearanceNameAqua,
	NSAppearanceNameDarkAqua, NSApplication, NSCursor, NSDragOperation, NSDraggingContext,
	NSDraggingInfo, NSDraggingSession, NSDraggingSource, NSEvent, NSEventModifierFlags, NSEventType,
	NSMenu, NSMenuItem, NSResponder, NSScreen, NSTextCursorAccessoryPlacement, NSTextInputClient,
	NSTouch, NSTouchPhase, NSTouchTypeMask, NSTrackingArea, NSTrackingAreaOptions, NSView,
	NSViewFrameDidChangeNotification, NSViewLayerContentsPlacement, NSViewLayerContentsRedrawPolicy,
	NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
};
#[cfg(feature = "tray")]
use objc2_app_kit::{NSCellImagePosition, NSStatusBar, NSStatusItem, NSVariableStatusItemLength};
use objc2_foundation::{
	MainThreadMarker, NSArray, NSAttributedString, NSAttributedStringKey, NSDate, NSNotification,
	NSNotificationCenter, NSObject, NSObjectProtocol, NSPoint, NSRange, NSRangePointer, NSRect,
	NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSTimer, NSUInteger,
};
use objc2_quartz_core::{
	CACurrentMediaTime, CADisplayLink, CAFrameRateRange, CAFrameRateRangeDefault, CALayer,
	CAMetalLayer,
};

use super::{
	Post as _,
	a11y::Accessibility,
	cursor::{self, ns_cursor},
	drag::{self, DropTarget, Outgoing, Source},
	host::Host,
	input::{
		self, edit_command, key_event, modifier_key_down, modifiers, pc_command, scroll_delta,
		scroll_phase, swipe_direction, unbound_command, utf16_len,
	},
	menu::{self, Built, Mode},
	window,
};
#[cfg(feature = "tray")]
use crate::Tray;
use crate::{
	App, Chrome, Cursor, DRect, DSize, DVec2, Decorations, DragData, DragOps, DropOp, EditCommand,
	Event, FrameTime, Image, Key, Menu, Modifiers, Pointer, PointerButton, PowerEvent, Vec2,
	input::utf16_to_byte,
};

/// `NSNotFound` (`NSIntegerMax`) as an `NSUInteger` range location.
pub(super) const NOT_FOUND: NSUInteger = isize::MAX as NSUInteger;

/// Window options the view needs after creation.
pub struct ViewConfig {
	/// Topbar height the traffic lights are centered in (the app may change
	/// it, [`Host::set_titlebar_height`](crate::Host::set_titlebar_height)).
	pub titlebar_height:  Cell<f64>,
	/// Left edge of the close button.
	pub traffic_lights_x: f64,
	/// sRGB background shown by the layer before the first frame.
	pub background:       stencil_color::Rgba,
	/// The system title bar, native traffic lights in the topbar, the app's
	/// own, or none.
	pub chrome:           Chrome,
	/// A vibrancy material or the desktop ([`Chrome::Bare`]) shows through:
	/// the view and its layer are non-opaque over a clear background.
	pub translucent:      bool,
	/// Whether AppKit displays caret accessories for this text input client.
	pub text_accessories: bool,
}

/// The app together with the host handle it is called with.
pub struct Client {
	/// The application.
	app:  Box<dyn App>,
	/// The handle passed to every callback.
	host: Host,
}

/// Host requests that must run after the app callback returns (they can
/// re-enter the view synchronously, e.g. zoom resizes it).
pub enum Deferred {
	/// `performWindowDragWithEvent:` with the mouse-down being handled.
	Drag(Retained<NSEvent>),
	/// Titlebar double-click action (zoom / minimize / nothing).
	TitlebarDoubleClick,
	/// `miniaturize:`.
	Minimize,
	/// `zoom:`.
	Zoom,
	/// `zoom:` unless zoomed or in full screen.
	Maximize,
	/// `toggleFullScreen:`.
	ToggleFullScreen,
	/// Terminate the application.
	Quit,
	/// Close the window (`close`, which skips `windowShouldClose:`).
	Close,
	/// Show the requested context menus (`popup_next`).
	Popup,
	/// Begin the app's drag out of the window
	/// (`beginDraggingSessionWithItems:event:source:`).
	StartDrag(Outgoing),
}

/// Display refreshes after a synchronous resize frame in which the display
/// link holds requested frames back for the next resize (see
/// [`StencilView::tick`]). A window manager animating a resize sends its
/// steps every refresh, or every other one when it animates at 60 Hz on a
/// 120 Hz display; the held-back frame draws once the stream ends.
const RESIZE_STREAM: u64 = 2;

/// Refresh rate the [`Clock::Timer`] ticks at when the screen reports none.
const FALLBACK_HZ: f64 = 60.0;

/// The view's vsync clock, paused while no frame is requested: the view's
/// `CADisplayLink` (macOS 14 and later), or on macOS 13, whose views have no
/// display link, a repeating `NSTimer` at the screen's refresh rate.
enum Clock {
	/// The display link.
	Link(Retained<CADisplayLink>),
	/// The timer standing in for a display link: fires every `interval`
	/// seconds while not `paused` (its fire date is in the distant future
	/// then).
	Timer {
		timer:    Retained<NSTimer>,
		interval: f64,
		paused:   Cell<bool>,
		/// When the tick due as it paused was to fire (seconds since the
		/// reference date): resuming never ticks sooner, so requests between
		/// ticks keep to the interval.
		next:     Cell<f64>,
	},
}

impl Clock {
	/// Caps the link's ticks at `hz` a second (`None`: the display's own
	/// rate), so a variable-refresh display can refresh slower while the
	/// app's frames need no more. The timer (macOS 13) keeps its interval.
	fn set_rate(&self, hz: Option<f64>) {
		let Self::Link(link) = self else {
			return;
		};
		let range = match hz {
			Some(hz) => {
				#[expect(clippy::cast_possible_truncation, reason = "a frame rate")]
				let hz = hz as f32;
				// A zero minimum under a nonzero maximum throws: pin all three.
				CAFrameRateRange::new(hz, hz, hz)
			},
			// SAFETY: an immutable QuartzCore constant.
			None => unsafe { CAFrameRateRangeDefault },
		};
		link.setPreferredFrameRateRange(range);
		tracing::debug!(?hz, "display link rate");
	}

	/// Stops or resumes the ticks. A resumed timer ticks when its paused
	/// tick was due (at once when that has passed), then every interval.
	fn set_paused(&self, paused: bool) {
		match self {
			Self::Link(link) => link.setPaused(paused),
			Self::Timer { timer, interval, paused: state, next } => {
				if state.replace(paused) == paused {
					return;
				}
				if paused {
					// Inside its own callback the timer still names the tick
					// that fired: the next one is an interval later.
					let due = timer.fireDate().timeIntervalSinceReferenceDate();
					let now = NSDate::now().timeIntervalSinceReferenceDate();
					next.set(if due <= now { due + *interval } else { due });
					timer.setFireDate(&NSDate::distantFuture());
				} else {
					timer.setFireDate(&NSDate::dateWithTimeIntervalSinceReferenceDate(next.get()));
				}
			},
		}
	}

	/// `CACurrentMediaTime` of the refresh the current tick's frame shows at.
	fn target_timestamp(&self) -> f64 {
		match self {
			Self::Link(link) => link.targetTimestamp(),
			Self::Timer { interval, .. } => CACurrentMediaTime() + *interval,
		}
	}

	/// Stops the clock for good, releasing its target.
	fn invalidate(&self) {
		match self {
			Self::Link(link) => link.invalidate(),
			Self::Timer { timer, .. } => timer.invalidate(),
		}
	}
}

/// Work that arrived while the app was already being called (re-entrancy).
enum Queued {
	/// An event to deliver.
	Event(Event),
	/// A resize (+ synchronous frame) to run; `coalesce` as passed to
	/// [`StencilView::notify_resize`].
	Resize { coalesce: bool },
	/// A [`Proxy::wake`](crate::Proxy::wake) to deliver.
	Wake,
	/// Reapply the backdrop when the private system preference changes.
	#[cfg(not(feature = "reduce-transparency"))]
	Backdrop,
}

/// Instance variables of [`StencilView`].
pub struct ViewIvars {
	/// Options from the window.
	config: ViewConfig,
	/// The app and host; `None` before attach and while a callback runs.
	client: RefCell<Option<Client>>,
	/// `attach` ran; before that events and resizes are dropped.
	attached: Cell<bool>,
	/// Inside the `attach` of a window that shows once attached: its frames
	/// draw and present as on screen ([`StencilView::opening`]).
	opening: Cell<bool>,
	/// Events and resizes that arrived re-entrantly.
	queued: RefCell<Vec<Queued>>,
	/// A [`Proxy::wake`](crate::Proxy::wake) waits on the main queue; shared
	/// by every proxy of the view so later wakes ride on it.
	wake_queued: Arc<AtomicBool>,
	/// The vsync clock; paused while no frame is requested.
	clock: RefCell<Option<Clock>>,
	/// The cap the app asked the clock for ([`StencilView::set_frame_rate`]).
	frame_rate: Cell<Option<f64>>,
	/// User frame cap, independent of the preferred display-link range.
	frame_gate: crate::FrameGate,
	/// Frames run unpaced ([`StencilView::set_paced`]): a
	/// requested frame runs from the main queue as soon as it is wanted
	/// instead of at the clock's next tick.
	unpaced: Cell<bool>,
	/// Spaces unpaced frames under the user's cap.
	unpaced_gate: crate::Unpaced,
	/// An unpaced frame waits on the main queue.
	unpaced_queued: Cell<bool>,
	/// Wakes an unpaced frame the user's cap holds back
	/// ([`StencilView::run_unpaced`]); apart from the app's own
	/// [`timer`](Self::timer), so it never asks for a frame by itself.
	unpaced_timer: RefCell<Option<Retained<NSTimer>>>,
	/// Full refresh rate of the screen the clock follows.
	screen_hz: Cell<f64>,
	/// A screen, backing scale or color profile change awaiting a new drawable.
	backing_changed: Cell<bool>,
	/// The app asked for another frame.
	frame_requested: Cell<bool>,
	/// Display-link callbacks so far: numbers the refresh interval running
	/// now (it only advances while the link runs).
	refresh: Cell<u64>,
	/// The refresh in which the last synchronous resize frame ran.
	resized_in: Cell<Option<u64>>,
	/// A resize waits for the next display-link frame (coalesced).
	resize_deferred: Cell<bool>,
	/// Pending `request_frame_after` timer.
	timer: RefCell<Option<Retained<NSTimer>>>,
	/// `CACurrentMediaTime` at which `timer` fires.
	timer_deadline: Cell<f64>,
	/// The `NSEvent` being dispatched (for window drags).
	current_event: RefCell<Option<Retained<NSEvent>>>,
	/// Key-down already delivered from `performKeyEquivalent:` that AppKit
	/// will re-send to `keyDown:`.
	passed_equivalent: RefCell<Option<Retained<NSEvent>>>,
	/// The key-down being dispatched is `performKeyEquivalent:`'s, which
	/// the menu bar gets next.
	menus_next: Cell<bool>,
	/// The app held that key-down for the menu bar
	/// ([`Host::hold_key`](crate::Host::hold_key)).
	key_held: Cell<bool>,
	/// The visible-rect tracking area is installed for the view's lifetime.
	tracking_installed: Cell<bool>,
	/// Requested cursor.
	cursor: Cell<Cursor>,
	/// Cursor last pushed to AppKit (`None` after leaving view or entering a
	/// webview).
	applied_cursor: Cell<Option<Cursor>>,
	/// The pointer is locked ([`StencilView::set_pointer_lock`]).
	pointer_locked: Cell<bool>,
	/// Caret rect of the focused text field; `Some` enables text input.
	caret: Cell<Option<DRect>>,
	/// Input methods compose in the focused text field (`set_ime`).
	ime: Cell<bool>,
	/// Keys' editing commands are what PCs bind them to (`set_pc_keys`).
	pc_keys: Cell<bool>,
	/// Current IME marked text.
	marked: RefCell<String>,
	/// IME selection inside `marked`, in UTF-16 units.
	marked_selection: Cell<NSRange>,
	/// What `insertText:` last committed, the caret after it:
	/// `selectedRange` reports it so, and the press-and-hold
	/// accent menu names the letter it replaces in it.
	typed: RefCell<String>,
	/// Inside `viewWillStartLiveResize` / `viewDidEndLiveResize`.
	live_resizing: Cell<bool>,
	/// Entering or in full screen.
	fullscreen: Cell<bool>,
	/// The window's frame (screen coordinates) before `zoom:` last zoomed
	/// it, until it zooms back.
	unzoomed: Cell<Option<NSRect>>,
	/// Last reported dark appearance.
	dark: Cell<bool>,
	/// Last reported Reduce Motion setting.
	reduce_motion: Cell<bool>,
	/// Last reported Reduce Transparency setting.
	reduce_transparency: Cell<bool>,
	/// Last reported Increase Contrast setting.
	increase_contrast: Cell<bool>,
	/// Last reported Differentiate Without Color setting.
	differentiate_without_color: Cell<bool>,
	/// Re-entrancy guard for traffic-light layout (it posts frame
	/// notifications we observe).
	laying_out_titlebar: Cell<bool>,
	/// A traffic-light layout is queued on the main queue, to run after
	/// the titlebar layout pass AppKit is in the middle of.
	titlebar_relayout: Cell<bool>,
	/// Native traffic-light spacing and group width, measured once.
	traffic_light_metrics: Cell<Option<window::TrafficLightMetrics>>,
	/// The decorations the chrome or the app asked for: the native traffic
	/// lights ([`Decorations::Server`]) or the app's own in their place.
	decorations: Cell<Decorations>,
	/// The window's menu bar, shown while the window is key.
	menu: RefCell<Option<Built>>,
	/// The context menu being tracked.
	popup: RefCell<Option<Retained<NSMenu>>>,
	/// The next context menu to show and its top-left in view points.
	popup_next: RefCell<Option<(Retained<NSMenu>, NSPoint)>>,
	/// The row chosen in the tracked context menu.
	popup_choice: RefCell<Option<Retained<NSMenuItem>>>,
	/// A chosen context menu retained until AppKit sends its delayed action;
	/// dropping it earlier discards the action along with its rows.
	popup_late: RefCell<Option<Retained<NSMenu>>>,
	/// The window's status item.
	#[cfg(feature = "tray")]
	tray: RefCell<Option<Retained<NSStatusItem>>>,
	/// The AccessKit adapter exposing the app's accessibility tree.
	accessibility: Accessibility,
	/// The system drag over the view and the app's answer to it.
	drop_target: DropTarget,
	/// The app's own drag out, from its start until it ends.
	drag_source: Cell<Option<Source>>,
	/// Three fingers on the trackpad, as the swipe tracker follows them.
	fingers: Cell<Fingers>,
	/// Whether a click in this view can activate and raise its window.
	click_activates_window: Cell<bool>,
	/// The `eventNumber` of the press AppKit asked `acceptsFirstMouse:`
	/// about while the window was not key: the click that activates it.
	first_mouse: Cell<Option<isize>>,
}

/// Three fingers on the trackpad, as [`StencilView::track_fingers`] follows
/// them.
#[derive(Clone, Copy)]
enum Fingers {
	/// Not three fingers.
	Idle,
	/// A swipe: their centroid at the last step (normalized trackpad
	/// coordinates, y up).
	Swiping(NSPoint),
	/// Moving the pointer with a button down (Accessibility's three-finger
	/// drag): no swipe until they stop being three.
	Dragging,
}

impl ViewIvars {
	/// Fresh state for a view that is not attached yet.
	fn new(config: ViewConfig) -> Self {
		let decorations = if matches!(config.chrome, Chrome::System | Chrome::Integrated) {
			Decorations::Server
		} else {
			Decorations::Client
		};
		Self {
			config,
			client: RefCell::new(None),
			attached: Cell::new(false),
			opening: Cell::new(false),
			queued: RefCell::new(Vec::new()),
			wake_queued: Arc::new(AtomicBool::new(false)),
			clock: RefCell::new(None),
			frame_rate: Cell::new(None),
			frame_gate: crate::FrameGate::default(),
			unpaced: Cell::new(false),
			unpaced_gate: crate::Unpaced::default(),
			unpaced_queued: Cell::new(false),
			unpaced_timer: RefCell::new(None),
			screen_hz: Cell::new(FALLBACK_HZ),
			backing_changed: Cell::new(false),
			frame_requested: Cell::new(false),
			refresh: Cell::new(0),
			resized_in: Cell::new(None),
			resize_deferred: Cell::new(false),
			timer: RefCell::new(None),
			timer_deadline: Cell::new(0.0),
			current_event: RefCell::new(None),
			passed_equivalent: RefCell::new(None),
			menus_next: Cell::new(false),
			key_held: Cell::new(false),
			tracking_installed: Cell::new(false),
			cursor: Cell::new(Cursor::Default),
			applied_cursor: Cell::new(None),
			pointer_locked: Cell::new(false),
			caret: Cell::new(None),
			ime: Cell::new(true),
			pc_keys: Cell::new(false),
			marked: RefCell::new(String::new()),
			marked_selection: Cell::new(NSRange::new(0, 0)),
			typed: RefCell::new(String::new()),
			live_resizing: Cell::new(false),
			fullscreen: Cell::new(false),
			unzoomed: Cell::new(None),
			dark: Cell::new(false),
			reduce_motion: Cell::new(false),
			reduce_transparency: Cell::new(false),
			increase_contrast: Cell::new(false),
			differentiate_without_color: Cell::new(false),
			laying_out_titlebar: Cell::new(false),
			titlebar_relayout: Cell::new(false),
			traffic_light_metrics: Cell::new(None),
			decorations: Cell::new(decorations),
			menu: RefCell::new(None),
			popup: RefCell::new(None),
			popup_next: RefCell::new(None),
			popup_choice: RefCell::new(None),
			popup_late: RefCell::new(None),
			#[cfg(feature = "tray")]
			tray: RefCell::new(None),
			accessibility: Accessibility::new(),
			drop_target: DropTarget::new(),
			drag_source: Cell::new(None),
			fingers: Cell::new(Fingers::Idle),
			click_activates_window: Cell::new(true),
			first_mouse: Cell::new(None),
		}
	}
}

define_class!(
	// SAFETY:
	// - NSView may be subclassed; it is main-thread-only, declared below.
	// - `StencilView` does not implement `Drop`.
	#[unsafe(super(NSView, NSResponder, NSObject))]
	#[thread_kind = MainThreadOnly]
	#[ivars = ViewIvars]
	pub struct StencilView;

	// SAFETY: every method signature matches the AppKit declaration of its
	// selector (or is a private selector only used as a target/action here).
	impl StencilView {
		#[unsafe(method(isFlipped))]
		fn is_flipped(&self) -> bool {
			true
		}

		#[unsafe(method(isOpaque))]
		fn is_opaque(&self) -> bool {
			!self.ivars().config.translucent
		}

		#[unsafe(method(acceptsFirstResponder))]
		fn accepts_first_responder(&self) -> bool {
			true
		}

		#[unsafe(method(acceptsFirstMouse:))]
		fn accepts_first_mouse(&self, event: Option<&NSEvent>) -> bool {
			let key = self.window().is_some_and(|window| window.isKeyWindow());
			self.ivars()
				.first_mouse
				.set(event.filter(|_| !key).map(NSEvent::eventNumber));
			true
		}

		#[unsafe(method(shouldDelayWindowOrderingForEvent:))]
		fn should_delay_window_ordering(&self, _event: &NSEvent) -> bool {
			!self.ivars().click_activates_window.get()
		}

		#[unsafe(method(mouseDownCanMoveWindow))]
		fn mouse_down_can_move_window(&self) -> bool {
			false
		}

		#[unsafe(method(wantsUpdateLayer))]
		fn wants_update_layer(&self) -> bool {
			true
		}

		#[unsafe(method_id(makeBackingLayer))]
		fn make_backing_layer(&self) -> Retained<CALayer> {
			self.create_layer()
		}

		#[unsafe(method(setFrameSize:))]
		fn set_frame_size(&self, size: NSSize) {
			let old = self.frame().size;
			// SAFETY: forwarding the same selector and argument to NSView.
			let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
			if old != size {
				self.notify_resize(true);
			}
		}

		#[unsafe(method(viewDidMoveToWindow))]
		fn view_did_move_to_window(&self) {
			// SAFETY: forwarding the same selector to NSView.
			let _: () = unsafe { msg_send![super(self), viewDidMoveToWindow] };
			self.update_contents_scale();
		}

		#[unsafe(method(viewDidChangeBackingProperties))]
		fn view_did_change_backing_properties(&self) {
			// SAFETY: forwarding the same selector to NSView.
			let _: () = unsafe { msg_send![super(self), viewDidChangeBackingProperties] };
			self.backing_changed();
		}

		#[unsafe(method(accessibilityChildren))]
		fn accessibility_children(&self) -> *mut AnyObject {
			self.ivars().accessibility.children(self).unwrap_or_else(|| {
				// SAFETY: forwarding the same selector to NSView.
				unsafe { msg_send![super(self), accessibilityChildren] }
			})
		}

		#[unsafe(method(accessibilityFocusedUIElement))]
		fn accessibility_focused_ui_element(&self) -> *mut AnyObject {
			self.ivars().accessibility.focused(self).unwrap_or_else(|| {
				// SAFETY: forwarding the same selector to NSView.
				unsafe { msg_send![super(self), accessibilityFocusedUIElement] }
			})
		}

		#[unsafe(method(accessibilityHitTest:))]
		fn accessibility_hit_test(&self, point: NSPoint) -> *mut AnyObject {
			self.ivars().accessibility.hit_test(self, point).unwrap_or_else(|| {
				// SAFETY: forwarding the same selector and argument to NSView.
				unsafe { msg_send![super(self), accessibilityHitTest: point] }
			})
		}

		#[unsafe(method(viewWillStartLiveResize))]
		fn view_will_start_live_resize(&self) {
			// SAFETY: forwarding the same selector to NSView.
			let _: () = unsafe { msg_send![super(self), viewWillStartLiveResize] };
			self.set_live_resizing(true);
		}

		#[unsafe(method(viewDidEndLiveResize))]
		fn view_did_end_live_resize(&self) {
			// SAFETY: forwarding the same selector to NSView.
			let _: () = unsafe { msg_send![super(self), viewDidEndLiveResize] };
			self.set_live_resizing(false);
		}

		#[unsafe(method(viewDidChangeEffectiveAppearance))]
		fn view_did_change_effective_appearance(&self) {
			// SAFETY: forwarding the same selector to NSView.
			let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
			self.appearance_changed();
		}

		#[unsafe(method(updateTrackingAreas))]
		fn update_tracking_areas(&self) {
			// SAFETY: forwarding the same selector to NSView.
			let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
			self.install_tracking_area();
		}

		#[unsafe(method(cursorUpdate:))]
		fn cursor_update(&self, event: &NSEvent) {
			self.ivars().applied_cursor.set(None);
			if !self.under_web_view(event.locationInWindow()) {
				self.apply_cursor(self.ivars().cursor.get());
			}
		}

		#[unsafe(method(mouseMoved:))]
		fn mouse_moved(&self, event: &NSEvent) {
			self.pointer_moved(event);
		}

		#[unsafe(method(mouseDragged:))]
		fn mouse_dragged(&self, event: &NSEvent) {
			self.pointer_moved(event);
		}

		#[unsafe(method(rightMouseDragged:))]
		fn right_mouse_dragged(&self, event: &NSEvent) {
			self.pointer_moved(event);
		}

		#[unsafe(method(otherMouseDragged:))]
		fn other_mouse_dragged(&self, event: &NSEvent) {
			self.pointer_moved(event);
		}

		#[unsafe(method(mouseExited:))]
		fn mouse_exited(&self, event: &NSEvent) {
			self.ivars().applied_cursor.set(None);
			self.dispatch_ns(event, Event::PointerLeave);
		}

		#[unsafe(method(mouseDown:))]
		fn mouse_down(&self, event: &NSEvent) {
			self.pointer_button(event, PointerButton::Primary, true);
		}

		#[unsafe(method(mouseUp:))]
		fn mouse_up(&self, event: &NSEvent) {
			self.pointer_button(event, PointerButton::Primary, false);
		}

		#[unsafe(method(rightMouseDown:))]
		fn right_mouse_down(&self, event: &NSEvent) {
			self.pointer_button(event, PointerButton::Secondary, true);
		}

		#[unsafe(method(rightMouseUp:))]
		fn right_mouse_up(&self, event: &NSEvent) {
			self.pointer_button(event, PointerButton::Secondary, false);
		}

		#[unsafe(method(otherMouseDown:))]
		fn other_mouse_down(&self, event: &NSEvent) {
			if let Some(button) = input::other_button(event) {
				self.pointer_button(event, button, true);
			}
		}

		#[unsafe(method(otherMouseUp:))]
		fn other_mouse_up(&self, event: &NSEvent) {
			if let Some(button) = input::other_button(event) {
				self.pointer_button(event, button, false);
			}
		}

		#[unsafe(method(scrollWheel:))]
		fn scroll_wheel(&self, event: &NSEvent) {
			let (dx, dy, precise) = scroll_delta(event);
			let scroll = Event::Scroll {
				pos: self.event_pos(event),
				dx,
				dy,
				precise,
				phase: scroll_phase(event.phase()),
				momentum: scroll_phase(event.momentumPhase()),
				mods: modifiers(event.modifierFlags()),
			};
			self.dispatch_ns(event, scroll);
		}

		#[unsafe(method(magnifyWithEvent:))]
		fn magnify_with_event(&self, event: &NSEvent) {
			let magnify = Event::Magnify {
				pos:   self.event_pos(event),
				delta: event.magnification(),
				phase: scroll_phase(event.phase()),
			};
			self.dispatch_ns(event, magnify);
		}

		#[unsafe(method(rotateWithEvent:))]
		fn rotate_with_event(&self, event: &NSEvent) {
			// AppKit's rotation is counterclockwise-positive.
			let rotate = Event::Rotate {
				pos:     self.event_pos(event),
				degrees: -f64::from(event.rotation()),
				phase:   scroll_phase(event.phase()),
			};
			self.dispatch_ns(event, rotate);
		}

		#[unsafe(method(smartMagnifyWithEvent:))]
		fn smart_magnify_with_event(&self, event: &NSEvent) {
			self.dispatch_ns(event, Event::SmartMagnify { pos: self.event_pos(event) });
		}

		#[unsafe(method(swipeWithEvent:))]
		fn swipe_with_event(&self, event: &NSEvent) {
			if let Some(direction) = swipe_direction(event.deltaX(), event.deltaY()) {
				self.dispatch_ns(event, Event::Swipe { pos: self.event_pos(event), direction });
			}
		}

		#[unsafe(method(touchesBeganWithEvent:))]
		fn touches_began_with_event(&self, event: &NSEvent) {
			self.track_fingers(event, false);
		}

		#[unsafe(method(touchesMovedWithEvent:))]
		fn touches_moved_with_event(&self, event: &NSEvent) {
			self.track_fingers(event, false);
		}

		#[unsafe(method(touchesEndedWithEvent:))]
		fn touches_ended_with_event(&self, event: &NSEvent) {
			self.track_fingers(event, false);
		}

		#[unsafe(method(touchesCancelledWithEvent:))]
		fn touches_canceled_with_event(&self, event: &NSEvent) {
			self.track_fingers(event, true);
		}

		#[unsafe(method(pressureChangeWithEvent:))]
		fn pressure_change_with_event(&self, event: &NSEvent) {
			let pressure = Event::Pressure {
				pos:      self.event_pos(event),
				stage:    event.stage().clamp(0, 2) as u8,
				pressure: event.pressure().clamp(0.0, 1.0),
			};
			self.dispatch_ns(event, pressure);
		}

		#[unsafe(method(tabletPoint:))]
		fn tablet_point(&self, event: &NSEvent) {
			self.pointer_moved(event);
		}

		#[unsafe(method(tabletProximity:))]
		fn tablet_proximity(&self, event: &NSEvent) {
			// Which end the pen entered by decides `Pointer::eraser`. A pen
			// leaving the tablet's range stops hovering (DOM `pointerleave`);
			// entering needs nothing more, its points follow.
			input::proximity(event);
			if !event.isEnteringProximity() {
				self.dispatch_ns(event, Event::PointerLeave);
			}
		}

		#[unsafe(method(performKeyEquivalent:))]
		fn perform_key_equivalent(&self, event: &NSEvent) -> Bool {
			// Menu key equivalents: ⌘ shortcuts, and ⌃ or function keys (F5,
			// arrows) that menu items may claim before `keyDown:`.
			let equivalent = NSEventModifierFlags::Command
				| NSEventModifierFlags::Control
				| NSEventModifierFlags::Function;
			// A key a driver played into a page that left it unhandled.
			if super::webinput::stray(event) {
				return Bool::YES;
			}
			let iv = self.ivars();
			// AppKit may ask again for the same key-down (unclaimed ⌘ keys come
			// back up to three times); the app sees it once.
			if !self.passed_equivalent(event) && event.modifierFlags().intersects(equivalent) {
				iv.menus_next.set(true);
				let consumed = self.dispatch_ns(event, key_event(event, true));
				iv.menus_next.set(false);
				// Asked here rather than by returning NO: AppKit also
				// performs the items whose keys are the app's own.
				if iv.key_held.take() {
					let claimed = menu::perform_system_key(self.mtm(), event);
					return Bool::new(claimed || self.dispatch_ns(event, Event::KeyUnclaimed));
				}
				if consumed {
					return Bool::YES;
				}
				// Unconsumed: menus get it next; if nothing claims it AppKit
				// re-sends it to `keyDown:`, which must not deliver it twice.
				iv.passed_equivalent.replace(Some(event.retain()));
			}
			// SAFETY: forwarding the same selector and argument to NSView.
			unsafe { msg_send![super(self), performKeyEquivalent: event] }
		}

		#[unsafe(method(keyDown:))]
		fn key_down(&self, event: &NSEvent) {
			if super::webinput::stray(event) {
				return;
			}
			if !self.passed_equivalent(event) && self.dispatch_ns(event, key_event(event, true)) {
				// The app moved on from what the input system typed.
				self.ivars().typed.borrow_mut().clear();
				return;
			}
			// A key a web view left unhandled comes up the responder chain
			// here: the document's text input is not its to type into.
			if self.ivars().caret.get().is_some() && self.is_first_responder() {
				let events = NSArray::from_slice(&[event]);
				self.with_event(event, || self.interpretKeyEvents(&events));
			} else {
				// SAFETY: forwarding the same selector and argument to NSView.
				let _: () = unsafe { msg_send![super(self), keyDown: event] };
			}
		}

		#[unsafe(method(keyUp:))]
		fn key_up(&self, event: &NSEvent) {
			if super::webinput::stray(event) {
				return;
			}
			if !self.dispatch_ns(event, key_event(event, false)) {
				// SAFETY: forwarding the same selector and argument to NSView.
				let _: () = unsafe { msg_send![super(self), keyUp: event] };
			}
		}

		#[unsafe(method(flagsChanged:))]
		fn flags_changed(&self, event: &NSEvent) {
			if super::webinput::stray(event) {
				return;
			}
			let code = event.keyCode();
			let flags = event.modifierFlags();
			let at = crate::keycodes::from_mac(code);
			let key = Event::Key {
				key: Key::from(at),
				code: at,
				unshifted: None,
				chars: String::new(),
				mods: modifiers(flags),
				repeat: false,
				down: modifier_key_down(code, flags),
			};
			if !self.dispatch_ns(event, key) {
				// SAFETY: forwarding the same selector and argument to NSView.
				let _: () = unsafe { msg_send![super(self), flagsChanged: event] };
			}
		}

		#[unsafe(method(undo:))]
		fn menu_undo(&self, sender: Option<&AnyObject>) {
			self.edit_action(sel!(undo:), sender, EditCommand::Undo);
		}

		#[unsafe(method(redo:))]
		fn menu_redo(&self, sender: Option<&AnyObject>) {
			self.edit_action(sel!(redo:), sender, EditCommand::Redo);
		}

		#[unsafe(method(cut:))]
		fn menu_cut(&self, sender: Option<&AnyObject>) {
			self.edit_action(sel!(cut:), sender, EditCommand::Cut);
		}

		#[unsafe(method(copy:))]
		fn menu_copy(&self, sender: Option<&AnyObject>) {
			self.edit_action(sel!(copy:), sender, EditCommand::Copy);
		}

		#[unsafe(method(paste:))]
		fn menu_paste(&self, sender: Option<&AnyObject>) {
			self.edit_action(sel!(paste:), sender, EditCommand::Paste);
		}

		#[unsafe(method(selectAll:))]
		fn menu_select_all(&self, sender: Option<&AnyObject>) {
			self.edit_action(sel!(selectAll:), sender, EditCommand::SelectAll);
		}

		#[unsafe(method(stencilMenuItem:))]
		fn menu_item_chosen(&self, item: &NSMenuItem) {
			if let Some(id) = menu::represented_string(item) {
				self.dispatch(Event::Menu(id));
			}
		}

		#[unsafe(method(stencilPopupItem:))]
		fn popup_item_chosen(&self, item: &NSMenuItem) {
			let iv = self.ivars();
			if iv.popup.borrow().is_some() {
				iv.popup_choice.replace(Some(item.retain()));
			} else if let Some(_menu) = iv.popup_late.take() {
				self.finish_popup(Some(item));
			}
		}

		#[cfg(feature = "tray")]
		#[unsafe(method(stencilTrayClick:))]
		fn tray_click(&self, _sender: Option<&AnyObject>) {
			self.dispatch(Event::TrayClick);
		}

		#[unsafe(method(stencilDisplayTick:))]
		fn display_tick(&self, _link: &CADisplayLink) {
			self.tick();
		}

		#[unsafe(method(stencilClockTimerTick:))]
		fn clock_timer_tick(&self, _timer: &NSTimer) {
			self.tick();
		}

		#[unsafe(method(stencilUnpacedTimerFired:))]
		fn unpaced_timer_fired(&self, timer: &NSTimer) {
			let iv = self.ivars();
			let current = iv
				.unpaced_timer
				.borrow()
				.as_ref()
				.is_some_and(|ours| std::ptr::eq(&**ours, timer));
			if current {
				iv.unpaced_timer.replace(None);
				self.run_unpaced();
			}
		}

		#[unsafe(method(stencilTimerFired:))]
		fn timer_fired(&self, timer: &NSTimer) {
			let iv = self.ivars();
			let current = iv.timer.borrow().as_ref().is_some_and(|ours| std::ptr::eq(&**ours, timer));
			if current {
				iv.timer.replace(None);
				iv.timer_deadline.set(0.0);
				self.request_frame();
			}
		}

		#[unsafe(method(stencilTitlebarFrameChanged:))]
		fn titlebar_frame_changed(&self, _notification: &NSNotification) {
			if self.ivars().laying_out_titlebar.get() {
				self.queue_traffic_light_layout();
			} else {
				self.layout_traffic_lights();
			}
		}

		#[unsafe(method(stencilAccessibilityChanged:))]
		fn accessibility_changed(&self, _notification: &NSNotification) {
			let workspace = NSWorkspace::sharedWorkspace();
			let iv = self.ivars();
			let motion: fn(bool) -> Event = Event::ReduceMotion;
			let settings = [
				(&iv.reduce_motion, workspace.accessibilityDisplayShouldReduceMotion(), motion),
				#[cfg(feature = "reduce-transparency")]
				(&iv.reduce_transparency, workspace.accessibilityDisplayShouldReduceTransparency(), Event::ReduceTransparency),
				(&iv.increase_contrast, workspace.accessibilityDisplayShouldIncreaseContrast(), Event::IncreaseContrast),
				(&iv.differentiate_without_color, workspace.accessibilityDisplayShouldDifferentiateWithoutColor(), Event::DifferentiateWithoutColor),
			];
			// Not the app's to see: the host keeps the material see-through
			// under it (`Host::set_backdrop`), queued while the app is busy.
			#[cfg(not(feature = "reduce-transparency"))]
			{
				let reduce = workspace.accessibilityDisplayShouldReduceTransparency();
				if iv.reduce_transparency.replace(reduce) != reduce
					&& self.with_client(|_, host| host.refresh_backdrop()).is_none()
					&& iv.attached.get()
				{
					iv.queued.borrow_mut().push(Queued::Backdrop);
				}
			}
			for (previous, on, event) in settings {
				if previous.replace(on) != on {
					self.dispatch(event(on));
				}
			}
		}

		#[unsafe(method(draggingEntered:))]
		fn dragging_entered(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
			self.drag_entered(info)
		}

		#[unsafe(method(draggingUpdated:))]
		fn dragging_updated(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
			let target = &self.ivars().drop_target;
			if !target.inside() {
				return self.drag_entered(info);
			}
			let mask = info.draggingSourceOperationMask();
			target.update(mask);
			self.dispatch(Event::DragOver {
				pos:     self.drag_pos(info),
				allowed: drag::ops(mask),
				mods:    modifiers(NSEvent::modifierFlags_class()),
			});
			target.reply()
		}

		#[unsafe(method(draggingExited:))]
		fn dragging_exited(&self, _info: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
			self.drag_left();
		}

		#[unsafe(method(prepareForDragOperation:))]
		fn prepare_for_drag_operation(&self, _info: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
			let accepted = self.ivars().drop_target.accepted().is_some();
			if !accepted {
				self.drag_left();
			}
			accepted
		}

		#[unsafe(method(performDragOperation:))]
		fn perform_drag_operation(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
			let target = &self.ivars().drop_target;
			let accepted = target.accepted();
			if let Some(op) = accepted {
				target.leave();
				let data = drag::read(&info.draggingPasteboard());
				self.dispatch(Event::Drop { pos: self.drag_pos(info), data, op });
			} else {
				self.drag_left();
			}
			accepted.is_some()
		}

		#[unsafe(method(concludeDragOperation:))]
		fn conclude_drag_operation(&self, _info: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
			self.ivars().drop_target.leave();
		}

		#[unsafe(method(draggingEnded:))]
		fn dragging_ended(&self, _info: &ProtocolObject<dyn NSDraggingInfo>) {
			// Backstop for drags that end over the view without an exit.
			self.drag_left();
		}

		#[unsafe(method(wantsPeriodicDraggingUpdates))]
		fn wants_periodic_dragging_updates(&self) -> bool {
			// `draggingUpdated:` then follows movement and modifier changes.
			false
		}
	}

	// SAFETY: `NSObjectProtocol` has no safety requirements.
	unsafe impl NSObjectProtocol for StencilView {}

	// SAFETY: the methods match the protocol's signatures.
	unsafe impl NSDraggingSource for StencilView {
		#[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
		fn dragging_session_source_operation_mask(
			&self,
			_session: &NSDraggingSession,
			_context: NSDraggingContext,
		) -> NSDragOperation {
			self.ivars()
				.drag_source
				.get()
				.map_or(NSDragOperation::None, |source| drag::mask(source.allowed))
		}

		#[unsafe(method(draggingSession:endedAtPoint:operation:))]
		fn dragging_session_ended(
			&self,
			_session: &NSDraggingSession,
			point: NSPoint,
			operation: NSDragOperation,
		) {
			self.drag_out_ended(point, operation);
		}
	}

	// SAFETY: all required methods are implemented with the protocol's
	// signatures; out-pointers are checked for null before writing.
	unsafe impl NSTextInputClient for StencilView {
		#[unsafe(method(preferredTextAccessoryPlacement))]
		fn preferred_text_accessory_placement(&self) -> NSTextCursorAccessoryPlacement {
			if self.ivars().config.text_accessories {
				NSTextCursorAccessoryPlacement::Unspecified
			} else {
				NSTextCursorAccessoryPlacement::Invisible
			}
		}

		#[unsafe(method(insertText:replacementRange:))]
		fn insert_text(&self, string: &AnyObject, replacement: NSRange) {
			let text = ns_text(string);
			let iv = self.ivars();
			// A composition's commit replaces the marked text; otherwise the
			// range is in what was typed before (the press-and-hold accent
			// menu replacing the `e` typed as the key went down with `é`),
			// which Backspace takes back as typing would.
			let replaced = if iv.marked.borrow().is_empty() {
				input::typed_replaced(&iv.typed.borrow(), replacement)
			} else {
				0
			};
			self.end_composition();
			for _ in 0..replaced {
				self.tap_backspace();
			}
			{
				let mut typed = iv.typed.borrow_mut();
				typed.clear();
				typed.push_str(&text);
			}
			if !text.is_empty() {
				self.dispatch(Event::Text(text));
			}
		}

		#[unsafe(method(doCommandBySelector:))]
		fn do_command_by_selector(&self, selector: Sel) {
			// A web view with the keyboard passes up the commands its page
			// left (`WebKit` runs them through the responder chain, `noop:`
			// for every ⌘ key the page did not take): they go on, so
			// `WebKit` learns nobody took them and hands the key to the
			// menu bar (⌘C copies, ⌘V pastes).
			if !self.is_first_responder() {
				// SAFETY: AppKit keeps a live view's next responder alive; it
				// is retained for the call.
				if let Some(next) = unsafe { self.nextResponder() } {
					// SAFETY: every NSResponder takes `doCommandBySelector:`;
					// `selector` is the command AppKit handed this view.
					let () = unsafe { msg_send![&next, doCommandBySelector: selector] };
				}
				return;
			}
			self.ivars().typed.borrow_mut().clear();
			let name = selector.name().to_str().ok();
			let key = self.current_event();
			let appkit = || {
				if name == Some("noop:") {
					// The key being interpreted, which AppKit leaves unbound.
					key.as_deref().and_then(unbound_command)
				} else {
					name.and_then(edit_command)
				}
			};
			let command = match key.as_deref() {
				// Read as on a PC, the key being interpreted means what Windows
				// and Linux bind it to; the keys they leave unbound in text (⌥←)
				// keep AppKit's binding.
				Some(event) if self.ivars().pc_keys.get() && event.r#type() == NSEventType::KeyDown => {
					pc_command(event, appkit)
				},
				_ => appkit(),
			};
			if let Some(command) = command {
				self.dispatch(Event::Command(command));
			}
		}

		#[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
		fn set_marked_text(&self, string: &AnyObject, selected: NSRange, _replacement: NSRange) {
			let text = ns_text(string);
			let iv = self.ivars();
			// The marked text is all the input system sees of the field.
			iv.typed.borrow_mut().clear();
			if text.is_empty() {
				iv.marked.borrow_mut().clear();
				iv.marked_selection.set(NSRange::new(0, 0));
				self.dispatch(Event::Preedit { text, cursor: None });
				return;
			}
			let cursor = (selected.location != NOT_FOUND).then(|| {
				let start = utf16_to_byte(&text, selected.location);
				let end = utf16_to_byte(&text, selected.location.saturating_add(selected.length));
				(start, end)
			});
			iv.marked_selection.set(if selected.location == NOT_FOUND {
				NSRange::new(utf16_len(&text), 0)
			} else {
				selected
			});
			iv.marked.replace(text.clone());
			self.dispatch(Event::Preedit { text, cursor });
		}

		#[unsafe(method(unmarkText))]
		fn unmark_text(&self) {
			let text = self.ivars().marked.take();
			if !text.is_empty() {
				self.ivars().marked_selection.set(NSRange::new(0, 0));
				self.dispatch(Event::Preedit { text: String::new(), cursor: None });
				self.dispatch(Event::Text(text));
			}
		}

		#[unsafe(method(selectedRange))]
		fn selected_range(&self) -> NSRange {
			let iv = self.ivars();
			if !iv.marked.borrow().is_empty() {
				iv.marked_selection.get()
			} else if iv.caret.get().is_some() {
				NSRange::new(utf16_len(&iv.typed.borrow()), 0)
			} else {
				NSRange::new(NOT_FOUND, 0)
			}
		}

		#[unsafe(method(markedRange))]
		fn marked_range(&self) -> NSRange {
			let marked = self.ivars().marked.borrow();
			if marked.is_empty() {
				NSRange::new(NOT_FOUND, 0)
			} else {
				NSRange::new(0, utf16_len(&marked))
			}
		}

		#[unsafe(method(hasMarkedText))]
		fn has_marked_text(&self) -> bool {
			!self.ivars().marked.borrow().is_empty()
		}

		#[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
		fn attributed_substring_for_proposed_range(
			&self,
			_range: NSRange,
			actual: NSRangePointer,
		) -> Option<Retained<NSAttributedString>> {
			if !actual.is_null() {
				// SAFETY: AppKit passes either null or a valid, writable
				// `NSRange` out-pointer.
				unsafe { actual.write(NSRange::new(NOT_FOUND, 0)) };
			}
			None
		}

		#[unsafe(method_id(validAttributesForMarkedText))]
		fn valid_attributes_for_marked_text(&self) -> Retained<NSArray<NSAttributedStringKey>> {
			NSArray::new()
		}

		#[unsafe(method(firstRectForCharacterRange:actualRange:))]
		fn first_rect_for_character_range(&self, range: NSRange, actual: NSRangePointer) -> NSRect {
			if !actual.is_null() {
				// SAFETY: AppKit passes either null or a valid, writable
				// `NSRange` out-pointer.
				unsafe { actual.write(range) };
			}
			self.caret_screen_rect()
		}

		#[unsafe(method(characterIndexForPoint:))]
		fn character_index_for_point(&self, _point: NSPoint) -> NSUInteger {
			0
		}
	}
);

impl StencilView {
	/// Creates the content view with its `CAMetalLayer` backing.
	pub(crate) fn new(mtm: MainThreadMarker, frame: NSRect, config: ViewConfig) -> Retained<Self> {
		let this = Self::alloc(mtm).set_ivars(ViewIvars::new(config));
		// SAFETY: `initWithFrame:` is NSView's designated initializer.
		let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
		view.setLayerContentsPlacement(NSViewLayerContentsPlacement::TopLeft);
		view.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::Never);
		view.setWantsLayer(true);
		view.ivars().accessibility.init(&view);
		view.registerForDraggedTypes(&drag::accepted_types());
		// Trackpad touches, for three-finger gestures that follow the
		// fingers (`Event::FingerSwipe`).
		view.setAllowedTouchTypes(NSTouchTypeMask::Indirect);
		view
	}

	/// The view's backing layer as the `CAMetalLayer` created by
	/// `makeBackingLayer`.
	pub(crate) fn metal_layer(&self) -> Option<Retained<CAMetalLayer>> {
		self
			.layer()
			.and_then(|layer| layer.downcast::<CAMetalLayer>().ok())
	}

	/// Installs the app, starts the frame clock and observers, and runs
	/// `attached` followed by the first resize + frame. A window that shows
	/// once attached (`showing`) draws and presents that frame before it
	/// does, so it comes up with it instead of empty until the window server
	/// reports it visible and a frame follows.
	pub(crate) fn attach(&self, app: Box<dyn App>, host: Host, showing: bool) {
		let iv = self.ivars();
		iv.dark.set(self.is_dark());
		let workspace = NSWorkspace::sharedWorkspace();
		iv.reduce_motion
			.set(workspace.accessibilityDisplayShouldReduceMotion());
		iv.reduce_transparency
			.set(workspace.accessibilityDisplayShouldReduceTransparency());
		iv.increase_contrast
			.set(workspace.accessibilityDisplayShouldIncreaseContrast());
		iv.differentiate_without_color
			.set(workspace.accessibilityDisplayShouldDifferentiateWithoutColor());
		self.start_clock();
		let center = NSWorkspace::sharedWorkspace().notificationCenter();
		let observer: &AnyObject = self;
		// SAFETY: the observer implements the selector taking an
		// NSNotification and is never deallocated (the process ends with the
		// window); the notification name is an immutable AppKit constant.
		unsafe {
			center.addObserver_selector_name_object(
				observer,
				sel!(stencilAccessibilityChanged:),
				Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
				None,
			);
		}
		iv.client.replace(Some(Client { app, host }));
		iv.attached.set(true);
		iv.opening.set(showing);
		// Under Reduce Transparency the material starts as its stand-in blur.
		#[cfg(not(feature = "reduce-transparency"))]
		if iv.reduce_transparency.get() {
			self.with_client(|_, host| host.refresh_backdrop());
		}
		self.with_client(|app, host| app.attached(host));
		self.notify_resize(false);
		iv.opening.set(false);
		iv.accessibility.attached(self);
	}

	/// Whether the view is inside the `attach` of a window that shows once
	/// attached ([`Host::visible`]).
	pub(crate) fn opening(&self) -> bool {
		self.ivars().opening.get()
	}

	/// Stops the display link and timer, closes the context menu, removes
	/// the window's menus, status item, notifications, global shortcuts and
	/// power assertion, stops app sounds, and drops the app (right away,
	/// or when its running callback returns).
	pub(crate) fn detach(&self) {
		let iv = self.ivars();
		iv.attached.set(false);
		self.set_menu(None);
		#[cfg(feature = "tray")]
		{
			self.set_tray(None);
			menu::set_dock_menu(self.mtm(), self, None);
		}
		#[cfg(feature = "notifications")]
		super::notify::window_closed(self);
		super::shortcuts::window_closed(self);
		super::system::window_closed(self);
		super::secure_input::window_closed(self);
		#[cfg(feature = "global-input")]
		super::global_input::window_closed(self);
		#[cfg(feature = "sound")]
		crate::sound::stop_all();
		self.close_popup_menu();
		if let Some(clock) = iv.clock.replace(None) {
			clock.invalidate();
		}
		if let Some(timer) = iv.timer.replace(None) {
			timer.invalidate();
		}
		if let Some(timer) = iv.unpaced_timer.replace(None) {
			timer.invalidate();
		}
		iv.accessibility.close();
		let client = iv.client.take();
		drop(client);
	}

	/// Observes frame changes of the titlebar views AppKit re-lays out, so
	/// the traffic lights can be put back.
	pub(crate) fn observe_titlebar_frames(&self, views: &[Retained<NSView>]) {
		let center = NSNotificationCenter::defaultCenter();
		let observer: &AnyObject = self;
		for view in views {
			view.setPostsFrameChangedNotifications(true);
			let object: &AnyObject = view;
			// SAFETY: the observer implements the selector taking an
			// NSNotification and outlives the observed views; the name is an
			// immutable AppKit constant.
			unsafe {
				center.addObserver_selector_name_object(
					observer,
					sel!(stencilTitlebarFrameChanged:),
					Some(NSViewFrameDidChangeNotification),
					Some(object),
				);
			}
		}
	}

	/// Shows the native traffic lights unless the app draws its own
	/// ([`Decorations::Client`]; full screen shows them in AppKit's
	/// titlebar regardless) and re-positions them in the topbar. No-op
	/// without a topbar of the app's or while a layout is already in
	/// progress.
	pub(crate) fn layout_traffic_lights(&self) {
		let iv = self.ivars();
		if !iv.config.chrome.is_switchable() || iv.laying_out_titlebar.replace(true) {
			return;
		}
		if let Some(window) = self.window() {
			let fullscreen = iv.fullscreen.get();
			let native = fullscreen || iv.decorations.get() == Decorations::Server;
			window::show_traffic_lights(&window, native);
			if native && !fullscreen {
				window::layout_traffic_lights(
					&window,
					iv.config.titlebar_height.get(),
					iv.config.traffic_lights_x,
					&iv.traffic_light_metrics,
				);
			}
		}
		iv.laying_out_titlebar.set(false);
	}

	/// Lays the traffic lights out again once the current main-queue turn is
	/// over, for a frame change posted while a layout held the re-entrancy
	/// guard. AppKit's titlebar layout resets the buttons one at a time, each
	/// change posting a notification, and moving one button can make it
	/// reset the next (the zoom button) inside our layout; nothing else
	/// would put that button back before the next resize.
	fn queue_traffic_light_layout(&self) {
		if self.ivars().titlebar_relayout.replace(true) {
			return;
		}
		let view = MainThreadBound::new(self.retain(), self.mtm());
		DispatchQueue::main().post(move || {
			if let Some(mtm) = MainThreadMarker::new() {
				let view = view.get(mtm);
				view.ivars().titlebar_relayout.set(false);
				view.layout_traffic_lights();
			}
		});
	}

	/// Centers the traffic lights in a topbar `height` points tall.
	pub(crate) fn set_titlebar_height(&self, height: f64) {
		if self.ivars().config.titlebar_height.replace(height) != height {
			self.layout_traffic_lights();
		}
	}

	/// Leading width the topbar reserves for the native traffic lights,
	/// derived from the configured placement (0 in full screen, without
	/// chrome, under the system title bar, or while the app draws its own).
	pub(crate) fn traffic_lights_inset(&self) -> f64 {
		let iv = self.ivars();
		if !iv.config.chrome.is_switchable()
			|| iv.fullscreen.get()
			|| iv.decorations.get() == Decorations::Client
		{
			return 0.0;
		}
		self
			.window()
			.and_then(|window| window::traffic_light_metrics(&window, &iv.traffic_light_metrics))
			.map_or_default(|metrics| metrics.inset(iv.config.traffic_lights_x))
	}

	/// Who draws the window's controls: AppKit in full screen; otherwise
	/// the native traffic lights or the app, as asked
	/// ([`Self::request_decorations`]); always the app without chrome and
	/// always AppKit under the system title bar.
	pub(crate) fn decorations(&self) -> Decorations {
		let iv = self.ivars();
		if iv.config.chrome.is_frameless() {
			Decorations::Client
		} else if iv.fullscreen.get() || iv.config.chrome == Chrome::System {
			Decorations::Server
		} else {
			iv.decorations.get()
		}
	}

	/// Shows the native traffic lights ([`Decorations::Server`]) or hides
	/// them for the app's own; windows without chrome or under the system
	/// title bar ignore it.
	pub(crate) fn request_decorations(&self, decorations: Decorations) {
		let iv = self.ivars();
		if !iv.config.chrome.is_switchable() || iv.decorations.replace(decorations) == decorations {
			return;
		}
		tracing::debug!(?decorations, "decorations requested");
		self.layout_traffic_lights();
	}

	/// Records a full-screen transition and tells the app; AppKit's
	/// full-screen titlebar shows the native traffic lights even where the
	/// app draws its own.
	pub(crate) fn set_fullscreen(&self, on: bool) {
		if self.ivars().fullscreen.replace(on) != on {
			self.dispatch(Event::Fullscreen(on));
		}
		self.layout_traffic_lights();
	}

	/// Entering or in full screen.
	pub(crate) fn is_fullscreen(&self) -> bool {
		self.ivars().fullscreen.get()
	}

	/// Notes the frame the window is about to zoom from
	/// (`windowShouldZoom:toFrame:`), or forgets it as the window zooms back.
	pub(crate) fn zooming(&self) {
		let frame = self
			.window()
			.filter(|window| !window.isZoomed())
			.map(|window| window.frame());
		self.ivars().unzoomed.set(frame);
	}

	/// The frame (screen coordinates) the window had before `zoom:` last
	/// zoomed it, unless it zoomed back since.
	pub(crate) fn unzoomed(&self) -> Option<NSRect> {
		self.ivars().unzoomed.get()
	}

	/// Inside a live resize.
	pub(crate) fn live_resizing(&self) -> bool {
		self.ivars().live_resizing.get()
	}

	pub(crate) fn take_backing_change(&self) -> bool {
		self.ivars().backing_changed.take()
	}

	/// Last known dark-appearance state.
	pub(crate) fn dark_appearance(&self) -> bool {
		self.ivars().dark.get()
	}

	/// Last known Reduce Motion state.
	pub(crate) fn reduce_motion(&self) -> bool {
		self.ivars().reduce_motion.get()
	}

	/// Last known Reduce Transparency state.
	pub(crate) fn reduce_transparency(&self) -> bool {
		self.ivars().reduce_transparency.get()
	}

	/// Last known Increase Contrast state.
	pub(crate) fn increase_contrast(&self) -> bool {
		self.ivars().increase_contrast.get()
	}

	/// Last known Differentiate Without Color state.
	pub(crate) fn differentiate_without_color(&self) -> bool {
		self.ivars().differentiate_without_color.get()
	}

	/// Whether the app is attached (events reach it).
	pub(crate) fn is_attached(&self) -> bool {
		self.ivars().attached.get()
	}

	/// The view's accessibility adapter and state.
	pub(crate) fn accessibility(&self) -> &Accessibility {
		&self.ivars().accessibility
	}

	/// Caps the vsync clock at `hz` frames a second (`None`: uncapped) while
	/// the window is on the built-in display ([`Self::screen_changed`]).
	pub(crate) fn set_frame_rate(&self, hz: Option<f64>) {
		self.ivars().frame_rate.set(hz);
		self.apply_frame_rate();
	}

	/// Sets the user's frame ceiling and updates the preferred link range.
	pub(crate) fn set_frame_limit(&self, hz: Option<f64>) {
		let iv = self.ivars();
		if iv.frame_gate.set_limit(hz) {
			self.apply_frame_rate();
			// An unpaced frame waiting for the old cap waits for the new.
			if let Some(timer) = iv.unpaced_timer.replace(None) {
				timer.invalidate();
				self.queue_unpaced();
			}
		}
	}

	/// The running frame held back its work (it could not draw): if it is
	/// an unpaced frame, the user's cap does not count it.
	pub(crate) fn frame_held(&self) {
		self.ivars().unpaced_gate.undo();
	}

	/// The window moved to another screen: its clock takes the cap the app
	/// asked for there, or runs at that display's own rate. Its display link
	/// is rebuilt for the new screen; the timer standing in for one (macOS
	/// 13) starts again at the new screen's rate.
	pub(crate) fn screen_changed(&self) {
		let iv = self.ivars();
		let hz = self.screen_hz();
		let previous_hz = iv.screen_hz.replace(hz);
		let screen = self.window().and_then(|window| window.screen());
		tracing::info!(
			previous_hz,
			hz,
			builtin = screen.as_deref().is_some_and(window::is_builtin),
			scale = screen.as_ref().map(|screen| screen.backingScaleFactor()),
			"window changed screen"
		);
		let stale = matches!(
			iv.clock.borrow().as_ref(),
			Some(Clock::Timer { interval, .. }) if (*interval - 1.0 / hz).abs() > 1e-6
		);
		if stale {
			if let Some(clock) = iv.clock.replace(None) {
				clock.invalidate();
			}
			self.start_clock();
			if iv.frame_requested.get() {
				self.pause_clock(false);
			}
		}
		self.rebuild_display_link();
		self.apply_frame_rate();
		// Moving between displays need not change the backing *size*. The
		// old display may still be scanning out buffers from this window.
		self.backing_changed();
	}

	fn backing_changed(&self) {
		self.update_contents_scale();
		self.ivars().backing_changed.set(true);
		self.notify_resize(false);
	}

	/// Cached refresh of the current screen.
	pub(crate) fn display_hz(&self) -> f64 {
		self.ivars().screen_hz.get()
	}

	/// The refresh rate of the window's screen (the main screen's before it
	/// has one), [`FALLBACK_HZ`] when it reports none.
	fn screen_hz(&self) -> f64 {
		let hz = self
			.window()
			.and_then(|window| window.screen())
			.or_else(|| NSScreen::mainScreen(self.mtm()))
			.map_or(FALLBACK_HZ, |screen| screen.maximumFramesPerSecond() as f64);
		if hz >= 1.0 { hz } else { FALLBACK_HZ }
	}

	/// Gives the clock the app's cap ([`Self::set_frame_rate`]) on the
	/// built-in display only. The cap lets its variable refresh (`ProMotion`)
	/// slow down with the app's frames, and its 120 Hz divides every paced
	/// rate. Another display saves nothing by it: a fixed refresh keeps its
	/// rate, one of 144 or 165 Hz cannot divide into it (frames alternate
	/// two and three refreshes apart), and an Adaptive-Sync monitor follows
	/// every switch between the cap and full rate with its refresh rate,
	/// which many panels show as flicker.
	fn apply_frame_rate(&self) {
		let iv = self.ivars();
		let builtin = self
			.window()
			.and_then(|window| window.screen())
			.is_some_and(|screen| window::is_builtin(&screen));
		if let Some(clock) = iv.clock.borrow().as_ref() {
			let ambient = iv.frame_rate.get();
			let full = iv.screen_hz.get();
			let limit = iv.frame_gate.limit().filter(|cap| *cap < full);
			let rate = match (ambient, limit) {
				(Some(a), Some(b)) => Some(a.min(b)),
				(a, b) => a.or(b),
			};
			clock.set_rate(rate.filter(|_| builtin));
		}
	}

	/// Requests a display-link frame, or while unpaced one from the main
	/// queue right away.
	pub(crate) fn request_frame(&self) {
		let iv = self.ivars();
		iv.frame_requested.set(true);
		if iv.unpaced.get() {
			self.queue_unpaced();
		} else {
			self.pause_clock(false);
		}
	}

	/// Whether requested frames wait for the clock's next tick (`true`, the
	/// default) or run unpaced, as soon as they are wanted (`false`).
	pub(crate) fn set_paced(&self, paced: bool) {
		let iv = self.ivars();
		if iv.unpaced.replace(!paced) != paced {
			return;
		}
		// The gate taking over counts the user's cap from the current frame.
		let now = CACurrentMediaTime();
		if paced {
			iv.frame_gate.ran(now);
		} else {
			iv.unpaced_gate.seed(now);
		}
		if let Some(timer) = iv.unpaced_timer.replace(None) {
			timer.invalidate();
		}
		if iv.frame_requested.get() {
			self.request_frame();
		}
	}

	/// Queues the unpaced frame on the main queue unless one waits there:
	/// it runs once the main thread is back in its run loop, after the
	/// events and work already waiting.
	fn queue_unpaced(&self) {
		if self.ivars().unpaced_queued.replace(true) {
			return;
		}
		let view = MainThreadBound::new(Weak::from(self), self.mtm());
		DispatchQueue::main().post(move || {
			let Some(mtm) = MainThreadMarker::new() else {
				return;
			};
			if let Some(view) = view.into_inner(mtm).load() {
				view.run_unpaced();
			}
		});
	}

	/// Runs the requested frame unpaced: now, or once the user's cap allows
	/// it (woken by [`ViewIvars::unpaced_timer`], it runs only if the frame
	/// is still requested then). A frame that cannot run (the app is in a
	/// callback) waits for the clock's next tick, which queues it again.
	fn run_unpaced(&self) {
		let iv = self.ivars();
		iv.unpaced_queued.set(false);
		if !iv.unpaced.get() || !iv.frame_requested.get() || !iv.attached.get() {
			return;
		}
		let now = CACurrentMediaTime();
		let limit = iv.frame_gate.limit();
		let due = iv.unpaced_gate.due(limit);
		if now < due {
			self.arm_unpaced_timer(due - now);
			return;
		}
		iv.frame_requested.set(false);
		let time = FrameTime { now, target: now };
		let ran = self.with_client(|app, host| {
			iv.unpaced_gate.ran(now, limit);
			app.frame(host, time);
			iv.unpaced_gate.settle();
		});
		if ran.is_none() {
			iv.frame_requested.set(true);
			self.pause_clock(false);
		}
	}

	/// Wakes the unpaced frame in `seconds`, unless a wake is already armed.
	fn arm_unpaced_timer(&self, seconds: f64) {
		let iv = self.ivars();
		if iv.unpaced_timer.borrow().is_some() {
			return;
		}
		let target: &AnyObject = self;
		// SAFETY: the target implements `stencilUnpacedTimerFired:` taking
		// the NSTimer, and the timer retains it until it fires or is
		// invalidated.
		let timer = unsafe {
			NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
				seconds,
				target,
				sel!(stencilUnpacedTimerFired:),
				None,
				false,
			)
		};
		// SAFETY: scheduling on the main run loop from the main thread; the
		// mode is an immutable Foundation constant.
		unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
		iv.unpaced_timer.replace(Some(timer));
	}

	/// Pauses or resumes the vsync clock, if it runs.
	fn pause_clock(&self, paused: bool) {
		if let Some(clock) = self.ivars().clock.borrow().as_ref() {
			clock.set_paused(paused);
		}
	}

	/// Requests a frame after `seconds`; an earlier pending deadline wins.
	pub(crate) fn request_frame_after(&self, seconds: f64) {
		if seconds <= 0.0 {
			self.request_frame();
			return;
		}
		let iv = self.ivars();
		let due = CACurrentMediaTime() + seconds;
		if iv.timer.borrow().is_some() && iv.timer_deadline.get() <= due {
			return;
		}
		if let Some(old) = iv.timer.replace(None) {
			old.invalidate();
		}
		let target: &AnyObject = self;
		// SAFETY: the target implements `stencilTimerFired:` taking the
		// NSTimer, and the timer retains it until it fires or is invalidated.
		let timer = unsafe {
			NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
				seconds,
				target,
				sel!(stencilTimerFired:),
				None,
				false,
			)
		};
		// SAFETY: scheduling on the main run loop from the main thread; the
		// mode is an immutable Foundation constant.
		unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
		iv.timer_deadline.set(due);
		iv.timer.replace(Some(timer));
	}

	/// Locks the pointer (`on`): hidden, held where it is (the mouse no
	/// longer moves it: `CGAssociateMouseAndMouseCursorPosition`), its
	/// moves delivered as [`Event::PointerDelta`]; or frees it. Whether it
	/// changed.
	pub(crate) fn set_pointer_lock(&self, on: bool) -> bool {
		if self.ivars().pointer_locked.replace(on) == on {
			return false;
		}
		// The two calls balance: AppKit counts hides.
		if on {
			NSCursor::hide();
		} else {
			NSCursor::unhide();
		}
		let error = objc2_core_graphics::CGAssociateMouseAndMouseCursorPosition(!on);
		if error != objc2_core_graphics::CGError::Success {
			tracing::warn!(?error, on, "the pointer did not follow the lock");
		}
		true
	}

	/// The window stopped being key: a locked pointer goes free
	/// ([`Event::PointerUnlocked`]), so it shows over other apps.
	pub(crate) fn unlock_pointer(&self) {
		if self.set_pointer_lock(false) {
			self.dispatch(Event::PointerUnlocked);
		}
	}

	/// Applies `cursor` to AppKit only when it differs from the last applied
	/// cursor, avoiding redundant `SLSSetRegisteredCursor` IPC on mouse moves.
	fn apply_cursor(&self, cursor: Cursor) {
		if self.ivars().applied_cursor.get() != Some(cursor) {
			ns_cursor(cursor).set();
			self.ivars().applied_cursor.set(Some(cursor));
		}
	}

	/// Applies a changed cursor, unless a web view takes the pointer (its
	/// page shows its own); tracking callbacks restore it on re-entry.
	pub(crate) fn set_cursor(&self, cursor: Cursor) {
		if self.ivars().cursor.replace(cursor) == cursor {
			return;
		}
		let covered = self
			.window()
			.is_some_and(|window| self.under_web_view(window.mouseLocationOutsideOfEventStream()));
		if !covered {
			self.apply_cursor(cursor);
		} else {
			self.ivars().applied_cursor.set(None);
		}
	}

	/// Whether a web view above this view takes the pointer at `at` (window
	/// coordinates). Both get its moves (each owns a tracking area there),
	/// so the app's cursor would replace the page's on every move.
	fn under_web_view(&self, at: NSPoint) -> bool {
		if self.subviews().is_empty() {
			return false;
		}
		cursor::owner(self, at)
			.is_some_and(|hit| !ptr::eq(&*hit, &**self) && hit.isDescendantOf(self))
	}

	/// The `NSEvent` currently being dispatched, if any.
	pub(crate) fn current_event(&self) -> Option<Retained<NSEvent>> {
		self.ivars().current_event.borrow().clone()
	}

	/// Queues a host action to run after the current callback.
	pub(crate) fn defer(&self, action: Deferred) {
		crate::window_commands::submit(super::QueuedCommand::deferred(self.retain(), action));
	}

	/// The app's answer to the drag query being handled (no-op otherwise).
	pub(crate) fn set_drop_operation(&self, op: Option<DropOp>) {
		self.ivars().drop_target.answer(op);
	}

	/// Queues a drag of `data` out of the window from the mouse press or
	/// drag being handled (no-op without one or without data).
	pub(crate) fn start_drag(
		&self,
		data: &DragData,
		image: Option<(&Image, DVec2)>,
		allowed: DragOps,
	) {
		if let Some(event) = self.current_event()
			&& let Some(outgoing) = Outgoing::new(self, event, data, image, allowed)
		{
			self.defer(Deferred::StartDrag(outgoing));
		}
	}

	/// A drag entered the view: asks the app about it.
	fn drag_entered(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
		let target = &self.ivars().drop_target;
		let mask = info.draggingSourceOperationMask();
		target.enter(mask);
		self.dispatch(Event::DragEnter {
			pos:     self.drag_pos(info),
			kinds:   drag::kinds(&info.draggingPasteboard()),
			allowed: drag::ops(mask),
			mods:    modifiers(NSEvent::modifierFlags_class()),
		});
		target.reply()
	}

	/// The drag over the view left, was canceled or rejected: forgets it
	/// and tells the app once.
	fn drag_left(&self) {
		if self.ivars().drop_target.leave() {
			self.dispatch(Event::DragLeave);
		}
	}

	/// The drag's location in view points.
	fn drag_pos(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> Vec2 {
		let p = self.convertPoint_fromView(info.draggingLocation(), None);
		DVec2 { x: p.x, y: p.y }.as_vec2()
	}

	/// Begins the app's drag session; `draggingSession:endedAtPoint:…`
	/// finishes it.
	fn begin_drag(&self, outgoing: Outgoing) {
		let iv = self.ivars();
		if !iv.attached.get() || self.window().is_none() || iv.drag_source.get().is_some() {
			return;
		}
		iv.drag_source.set(Some(outgoing.source));
		self.beginDraggingSessionWithItems_event_source(
			&outgoing.items,
			&outgoing.event,
			ProtocolObject::from_ref(self),
		);
	}

	/// The app's drag ended at `point` (screen) with `operation`: delivers
	/// the button release the drag loop swallowed (`PointerUp` at the end
	/// point, in view points), then `DragEnded`.
	fn drag_out_ended(&self, point: NSPoint, operation: NSDragOperation) {
		let Some(source) = self.ivars().drag_source.take() else {
			return;
		};
		if let Some(button) = source.button
			&& let Some(window) = self.window()
		{
			let p = self.convertPoint_fromView(window.convertPointFromScreen(point), None);
			self.dispatch(Event::PointerUp {
				pos: DVec2 { x: p.x, y: p.y }.as_vec2(),
				button,
				pointer: Pointer { pressure: 0.0, ..source.pointer },
				mods: modifiers(NSEvent::modifierFlags_class()),
			});
		}
		self.dispatch(Event::DragEnded(drag::performed(operation)));
	}

	/// Enables (`Some`, with the caret rect in view coordinates) or disables
	/// text input.
	pub(crate) fn set_text_input(&self, caret: Option<DRect>) {
		let iv = self.ivars();
		let previous = iv.caret.replace(caret);
		let context = self.inputContext();
		if caret.is_some() {
			if previous.is_none()
				&& let Some(window) = self.window()
			{
				window.makeFirstResponder(Some(self));
			}
			if previous != caret
				&& let Some(context) = context
			{
				context.invalidateCharacterCoordinates();
			}
		} else if previous.is_some() {
			iv.typed.borrow_mut().clear();
			let had_marked = !iv.marked.take().is_empty();
			iv.marked_selection.set(NSRange::new(0, 0));
			if had_marked && let Some(context) = context {
				context.discardMarkedText();
			}
		}
		if previous.is_some() != caret.is_some() {
			self.sync_input_sources();
		}
	}

	/// Makes keys' editing commands what PCs bind them to, or AppKit's
	/// ([`Host::set_pc_keys`]).
	pub(crate) fn set_pc_keys(&self, on: bool) {
		self.ivars().pc_keys.set(on);
	}

	/// Turns input methods on (the default) or off in focused text fields.
	pub(crate) fn set_ime(&self, on: bool) {
		if self.ivars().ime.replace(on) != on {
			self.sync_input_sources();
		}
	}

	/// Ends the composition in progress without committing it: the app
	/// committed it itself, and the input context forgets it.
	pub(crate) fn discard_composition(&self) {
		if self.ivars().marked.borrow().is_empty() {
			return;
		}
		self.end_composition();
		if let Some(context) = self.inputContext() {
			context.discardMarkedText();
		}
	}

	/// Restricts the text input context to Roman input sources while text
	/// input is on with input methods off, as AppKit does for password
	/// fields: the system switches to the last Roman keyboard layout (ABC,
	/// U.S.) meanwhile and back after. A composition in progress ends.
	fn sync_input_sources(&self) {
		let iv = self.ivars();
		let Some(context) = self.inputContext() else {
			return;
		};
		if iv.caret.get().is_none() || iv.ime.get() {
			context.setAllowedInputSourceLocales(None);
			return;
		}
		if !iv.marked.borrow().is_empty() {
			self.end_composition();
			context.discardMarkedText();
		}
		// SAFETY: an immutable AppKit string constant.
		let roman = NSArray::from_slice(&[unsafe { NSAllRomanInputSourcesLocaleIdentifier }]);
		context.setAllowedInputSourceLocales(Some(&*roman));
	}

	/// Replaces the window's menu bar (`None` removes it), showing it when
	/// the window is key or no window is (at launch), or when the replaced
	/// one was showing; the standard bar returns when the window's bar is
	/// removed while showing.
	pub(crate) fn set_menu(&self, menu: Option<&Menu>) {
		let mtm = self.mtm();
		let built = menu.map(|menu| Built::new(mtm, menu, Some(self), Mode::Direct));
		let old = self.ivars().menu.replace(built);
		let showing = old.is_some_and(|old| old.is_installed(mtm));
		let current = self.ivars().menu.borrow();
		match current.as_ref() {
			Some(bar) => {
				let key = self.window().is_some_and(|window| window.isKeyWindow())
					|| NSApplication::sharedApplication(mtm).keyWindow().is_none();
				if key || showing {
					bar.install(mtm);
				}
			},
			None if showing => menu::install_standard(mtm),
			None => {},
		}
	}

	/// Shows the window's menu bar, if it has one (it became key).
	pub(crate) fn install_menu(&self) {
		let mtm = self.mtm();
		if let Some(bar) = self.ivars().menu.borrow().as_ref()
			&& !bar.is_installed(mtm)
		{
			bar.install(mtm);
		}
	}

	/// Queues `menu` as a context menu at `at` (view points), canceling the
	/// one being tracked; it shows once the current callback returns.
	pub(crate) fn popup_menu(&self, menu: &Menu, at: DVec2) {
		let iv = self.ivars();
		let built = Built::new(self.mtm(), menu, Some(self), Mode::Popup).menu;
		iv.popup_next
			.replace(Some((built, NSPoint::new(at.x, at.y))));
		let open = iv.popup.borrow().clone();
		match open {
			// Tracking ends, then the loop in `run_popups` shows the next one.
			Some(open) => open.cancelTracking(),
			None => self.defer(Deferred::Popup),
		}
	}

	/// Drops a context menu not shown yet and cancels the tracked one.
	pub(crate) fn close_popup_menu(&self) {
		let iv = self.ivars();
		iv.popup_next.replace(None);
		let open = iv.popup.borrow().clone();
		if let Some(open) = open {
			open.cancelTracking();
		}
	}

	/// Tracks the requested context menus one after another; each ends with
	/// its choice (if any) and `MenuClosed`.
	fn run_popups(&self) {
		let iv = self.ivars();
		while let Some((menu, at)) = iv.popup_next.take() {
			if !iv.attached.get() {
				return;
			}
			iv.popup_choice.replace(None);
			iv.popup_late.replace(None);
			iv.popup.replace(Some(menu.clone()));
			let chosen = menu.popUpMenuPositioningItem_atLocation_inView(None, at, Some(self));
			iv.popup.replace(None);
			let item = iv.popup_choice.take();
			if chosen && item.is_none() {
				// AppKit sends the mouse action after tracking returns.
				iv.popup_late.replace(Some(menu));
				continue;
			}
			self.finish_popup(item.as_deref());
		}
	}

	/// Acts on a closed context menu's chosen row (delivers its id or
	/// performs its role), then delivers `MenuClosed`.
	fn finish_popup(&self, item: Option<&NSMenuItem>) {
		if let Some(item) = item
			&& let Some(name) = menu::represented_string(item)
		{
			if item.tag() == menu::ROLE_TAG {
				if let Some(action) = menu::selector_named(&name) {
					let sender: &AnyObject = item;
					// SAFETY: role selectors are standard `action:` methods of
					// the responder chain, taking the sending item.
					unsafe {
						NSApplication::sharedApplication(self.mtm()).sendAction_to_from(
							action,
							None,
							Some(sender),
						);
					}
				}
			} else {
				self.dispatch(Event::Menu(name));
			}
		}
		self.dispatch(Event::MenuClosed);
	}

	/// Creates, updates (`Some`) or removes (`None`) the window's status
	/// item.
	#[cfg(feature = "tray")]
	pub(crate) fn set_tray(&self, tray: Option<&Tray>) {
		let iv = self.ivars();
		let Some(tray) = tray else {
			if let Some(item) = iv.tray.take() {
				NSStatusBar::systemStatusBar().removeStatusItem(&item);
			}
			return;
		};
		let item = iv
			.tray
			.borrow_mut()
			.get_or_insert_with(|| {
				NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength)
			})
			.clone();
		let mtm = self.mtm();
		let Some(button) = item.button(mtm) else {
			return;
		};
		let icon = tray.icon.as_ref().and_then(menu::image);
		let title = tray.title.as_deref().unwrap_or_default();
		button.setImage(icon.as_deref());
		button.setTitle(&NSString::from_str(title));
		button.setImagePosition(match (icon.is_some(), title.is_empty()) {
			(true, false) => NSCellImagePosition::ImageLeading,
			(true, true) => NSCellImagePosition::ImageOnly,
			(false, _) => NSCellImagePosition::NoImage,
		});
		// Setting a tool tip, even the same, has AppKit drop the one it
		// shows without hiding its window: from a menu bar item of an app
		// in the background that window then floats above every app.
		let shown = button.toolTip().map(|t| t.to_string());
		if shown.as_deref() != tray.tooltip.as_deref() {
			button.setToolTip(tray.tooltip.as_deref().map(NSString::from_str).as_deref());
		}
		let built = tray
			.menu
			.as_ref()
			.map(|menu| Built::new(mtm, menu, Some(self), Mode::Direct).menu);
		item.setMenu(built.as_deref());
		let target: &AnyObject = self;
		// SAFETY: `StencilView` implements `stencilTrayClick:`; the button
		// references its target weakly and the view removes the item when
		// its window closes. With a menu the button opens it instead.
		unsafe {
			button.setTarget(built.is_none().then_some(target));
			button.setAction(built.is_none().then_some(sel!(stencilTrayClick:)));
		}
	}

	/// Whether the view is its window's first responder: the document has
	/// the keyboard, not a subview (a web view) that does.
	fn is_first_responder(&self) -> bool {
		self
			.window()
			.and_then(|window| window.firstResponder())
			.is_some_and(|responder| {
				std::ptr::eq(Retained::as_ptr(&responder).cast::<Self>(), std::ptr::from_ref(self))
			})
	}

	/// The Edit menu's `action` (sent by `sender`) as `command` for the
	/// document while it has the keyboard. A subview that has it passes up
	/// the actions it lacks (a web view has no `undo:`: its edits are on the
	/// window's undo manager); they go on up the responder chain.
	fn edit_action(&self, action: Sel, sender: Option<&AnyObject>, command: EditCommand) {
		if self.is_first_responder() {
			self.dispatch(Event::Command(command));
			return;
		}
		// SAFETY: AppKit keeps a live view's next responder alive; it is
		// retained for the call.
		if let Some(next) = unsafe { self.nextResponder() } {
			// SAFETY: `action` is a standard `action:` method taking the
			// sender it came with.
			let _ = unsafe { next.tryToPerform_with(action, sender) };
		}
	}

	/// A web view whose app asked for a plain Escape before its page
	/// ([`crate::WebViewLook::escapes`]) got Escape press `event`: the app
	/// gets it as any key press; whether it consumed it. Left unconsumed it
	/// is the page's, and should the page leave it too, the `keyDown:` it
	/// comes back up to does not deliver it again.
	#[cfg(feature = "webview")]
	pub(super) fn page_escape(&self, event: &NSEvent) -> bool {
		if self.dispatch_ns(event, key_event(event, true)) {
			return true;
		}
		self.ivars().passed_equivalent.replace(Some(event.retain()));
		false
	}

	/// See [`Host::menus_next`](crate::Host::menus_next).
	pub(crate) fn menus_next(&self) -> bool {
		self.ivars().menus_next.get()
	}

	/// See [`Host::hold_key`](crate::Host::hold_key); nothing outside a
	/// key-down the menu bar gets next.
	pub(crate) fn hold_key(&self) {
		self.ivars().key_held.set(self.menus_next());
	}

	/// Whether `event` is the key-down `performKeyEquivalent:` already
	/// delivered unconsumed. AppKit hands the same key-down to
	/// `performKeyEquivalent:` and `keyDown:` as different `NSEvent` objects,
	/// so it is recognized by time, key and type.
	fn passed_equivalent(&self, event: &NSEvent) -> bool {
		self
			.ivars()
			.passed_equivalent
			.borrow()
			.as_ref()
			.is_some_and(|passed| {
				passed.timestamp().to_bits() == event.timestamp().to_bits()
					&& passed.keyCode() == event.keyCode()
					&& passed.r#type() == event.r#type()
			})
	}

	/// Whether the effective appearance is Dark Aqua.
	fn is_dark(&self) -> bool {
		// SAFETY: immutable AppKit appearance-name constants.
		let (aqua, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
		let names = NSArray::from_slice(&[aqua, dark]);
		self
			.effectiveAppearance()
			.bestMatchFromAppearancesWithNames(&names)
			.is_some_and(|best| &*best == dark)
	}

	/// Emits [`Event::Appearance`] when dark mode flipped.
	fn appearance_changed(&self) {
		let dark = self.is_dark();
		if self.ivars().dark.replace(dark) != dark {
			tracing::debug!(dark, "appearance changed");
			self.dispatch(Event::Appearance { dark });
		}
	}

	/// Builds the `CAMetalLayer` returned from `makeBackingLayer`, which the
	/// renderer's surface shows its frames on (`stencil_gfx` adds the
	/// sublayer they show in): opaque over the window background, or
	/// non-opaque and clear over a vibrancy material or, for
	/// [`Chrome::Bare`], the desktop.
	fn create_layer(&self) -> Retained<CALayer> {
		let config = &self.ivars().config;
		let layer = CAMetalLayer::new();
		layer.setOpaque(!config.translucent);
		let background = if config.translucent {
			stencil_color::Rgba::TRANSPARENT
		} else {
			config.background
		};
		layer.setBackgroundColor(Some(&super::window::ns_color(background).CGColor()));
		if let Some(window) = self.window() {
			layer.setContentsScale(window.backingScaleFactor());
		}
		layer.into_super()
	}

	/// Keeps the layer's `contentsScale` equal to the window's backing scale.
	fn update_contents_scale(&self) {
		if let (Some(window), Some(layer)) = (self.window(), self.layer()) {
			let scale = window.backingScaleFactor();
			let previous = layer.contentsScale();
			tracing::info!(previous, scale, "window backing properties changed");
			if previous != scale {
				layer.setContentsScale(scale);
			}
		}
	}

	/// Live-resize bookkeeping: transactional presents keep the Metal
	/// contents in lock-step with the window frame.
	fn set_live_resizing(&self, on: bool) {
		self.ivars().live_resizing.set(on);
		// The presenter owns both transitions. A final refresh picks up
		// the ordinary presentation mode even if the size did not change.
		if !on {
			self.request_frame();
		}
	}

	/// Creates the paused vsync clock on the main run loop: the view's
	/// display link, or where `NSView` has none (macOS 13) a timer at the
	/// screen's refresh rate.
	fn start_clock(&self) {
		let target: &AnyObject = self;
		let hz = self.screen_hz();
		self.ivars().screen_hz.set(hz);
		let clock = if self.respondsToSelector(sel!(displayLinkWithTarget:selector:)) {
			// SAFETY: the target implements `stencilDisplayTick:` taking the
			// CADisplayLink.
			let link =
				unsafe { self.displayLinkWithTarget_selector(target, sel!(stencilDisplayTick:)) };
			link.setPaused(true);
			// No preferred range at first: the link runs at the display's own
			// rate until the app caps it ([`Clock::set_rate`]). A fixed 120 Hz
			// ceiling (ProMotion's) would ask a 144 or 165 Hz display for a
			// rate its refreshes do not divide into.
			// SAFETY: scheduling on the main run loop from the main thread;
			// the mode is an immutable Foundation constant.
			unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
			Clock::Link(link)
		} else {
			let interval = 1.0 / hz;
			tracing::debug!(hz, "no display link (before macOS 14): frames follow a timer");
			// SAFETY: the target implements `stencilClockTimerTick:` taking
			// the NSTimer, and the timer retains it until invalidated
			// (`detach`).
			let timer = unsafe {
				NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
					interval,
					target,
					sel!(stencilClockTimerTick:),
					None,
					true,
				)
			};
			timer.setFireDate(&NSDate::distantFuture());
			// SAFETY: scheduling on the main run loop from the main thread;
			// the mode is an immutable Foundation constant.
			unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
			Clock::Timer { timer, interval, paused: Cell::new(true), next: Cell::new(0.0) }
		};
		self.ivars().clock.replace(Some(clock));
	}

	/// Replaces the display link with one on the window's current display,
	/// keeping whether the clock ran. macOS discards the display object a
	/// `CADisplayLink` was made for when a display sleeps and wakes (or
	/// reconnects) under the same display ID, leaving the link unpaused but
	/// silent; only a new link binds to the live display. No-op for the timer
	/// (macOS 13) or a detached view.
	pub(crate) fn rebuild_display_link(&self) {
		let iv = self.ivars();
		let Some(old) = iv.clock.borrow_mut().take() else {
			return;
		};
		let paused = match &old {
			Clock::Link(link) => Some(link.isPaused()),
			Clock::Timer { .. } => None,
		};
		let Some(paused) = paused else {
			iv.clock.replace(Some(old));
			return;
		};
		// AppKit may re-enter the view while making the link; the clock stays
		// empty until the new one is ready, so re-entrant calls stay out.
		old.invalidate();
		self.start_clock();
		if !paused || iv.frame_requested.get() {
			self.pause_clock(false);
		}
		self.apply_frame_rate();
	}

	/// Display-link tick: starts the next refresh interval and runs one
	/// `frame` when one was requested, except while resizes stream (a
	/// synchronous resize frame ran within [`RESIZE_STREAM`] refreshes):
	/// the next resize's frame draws the request with its size, so a window
	/// manager's animation costs one frame per step instead of two. When
	/// the stream ends, the first refresh past it draws. Pauses once nothing
	/// is requested and the next refresh is past the stream.
	fn tick(&self) {
		let _span = tracing::trace_span!("display_link").entered();
		let iv = self.ivars();
		let refresh = iv.refresh.get() + 1;
		iv.refresh.set(refresh);
		if !iv.attached.get() {
			self.pause_clock(true);
			return;
		}
		if iv.unpaced.get() {
			// Unpaced frames run from the main queue; the clock only numbers
			// the refreshes of a resize stream.
			if iv.frame_requested.get() {
				self.queue_unpaced();
			}
			self.pause_clock(!self.streaming(refresh + 1));
			return;
		}
		let target = iv.clock.borrow().as_ref().map(Clock::target_timestamp);
		if let Some(target) = target {
			self.draw_requested(refresh, target);
		}
		self.pause_clock(!iv.frame_requested.get() && !self.streaming(refresh + 1));
	}

	/// Whether resizes stream at refresh `refresh`: a synchronous resize
	/// frame ran within [`RESIZE_STREAM`] refreshes before it.
	fn streaming(&self, refresh: u64) -> bool {
		self
			.ivars()
			.resized_in
			.get()
			.is_some_and(|resized| refresh - resized <= RESIZE_STREAM)
	}

	/// Runs the requested frame in refresh `refresh` of the clock, unless
	/// resizes stream and the next resize's frame draws it
	/// ([`Self::tick`]).
	fn draw_requested(&self, refresh: u64, target: f64) {
		let iv = self.ivars();
		if iv.frame_requested.get() && (iv.resize_deferred.get() || !self.streaming(refresh)) {
			let now = CACurrentMediaTime();
			if !iv.frame_gate.allows(target, iv.screen_hz.get()) {
				return;
			}
			iv.frame_requested.set(false);
			let time = FrameTime { now, target };
			if self
				.with_client(|app, host| {
					iv.frame_gate.ran(target);
					app.frame(host, time);
				})
				.is_none()
			{
				iv.frame_requested.set(true);
			} else {
				iv.resize_deferred.set(false);
			}
		}
	}

	/// Size or scale changed: `resized`, then a synchronous `frame` so the
	/// window shows the new size with content drawn for it.
	///
	/// A window manager resizing through the Accessibility API sends every
	/// step as its own `setFrame`, and can send several within one display
	/// refresh; only the last frame presented before the refresh reaches the
	/// screen. So with `coalesce` set, outside a live resize, at most one
	/// synchronous frame runs per refresh: a later resize within the same
	/// refresh only runs `resized`, and the display link draws the latest
	/// size at the next refresh. The tradeoff: for that one refresh the
	/// window may show its newest frame with the content drawn for the
	/// earlier size of the same refresh, pinned top-left (the layer never
	/// stretches it), instead of blocking the main thread (and the resizing
	/// app, which waits for the reply) on frames that are never shown. A
	/// live resize (the user dragging an edge) keeps a synchronous frame per
	/// `setFrame`: its transactional presents land in the same transaction
	/// as the window's new frame. Scale changes and the first resize
	/// (`coalesce` false) always draw at once.
	fn notify_resize(&self, coalesce: bool) {
		let iv = self.ivars();
		if !iv.attached.get() {
			return;
		}
		let Some(window) = self.window() else { return };
		// AppKit resets the buttons while resizing; put them back first so
		// the synchronous frame and the native buttons agree.
		self.layout_traffic_lights();
		let scale = window.backingScaleFactor();
		let bounds = self.bounds().size;
		let size: crate::Size = DSize { w: bounds.width, h: bounds.height }.as_size();
		let refresh = iv.refresh.get();
		if coalesce && !iv.live_resizing.get() && iv.resized_in.get() == Some(refresh) {
			if self
				.with_client(|app, host| app.resized(host, size, scale))
				.is_none()
			{
				iv.queued.borrow_mut().push(Queued::Resize { coalesce });
				return;
			}
			iv.resize_deferred.set(true);
			self.request_frame();
			return;
		}
		let requested = iv.frame_requested.replace(false);
		let now = CACurrentMediaTime();
		let ran = self.with_client(|app, host| {
			app.resized(host, size, scale);
			iv.frame_gate.ran(now);
			app.frame(host, FrameTime { now, target: now });
			iv.resized_in.set(Some(refresh));
			iv.resize_deferred.set(false);
		});
		if ran.is_none() {
			iv.frame_requested.set(requested);
			iv.queued.borrow_mut().push(Queued::Resize { coalesce });
			return;
		}
		// The link runs through the stream's refreshes even with nothing
		// requested: its ticks number the refreshes coalescing counts.
		self.pause_clock(false);
	}

	/// Runs `f` with the app and host, then performs deferred work. Returns
	/// `None` when the app is already running a callback (re-entrancy).
	fn with_client<R>(&self, f: impl FnOnce(&mut dyn App, &mut Host) -> R) -> Option<R> {
		let mut client = self.ivars().client.borrow_mut().take()?;
		let callback = crate::window_commands::Callback::enter();
		let result = f(client.app.as_mut(), &mut client.host);
		self.restore_client(client, callback);
		Some(result)
	}

	/// Puts the client back and drains deferred actions and queued work;
	/// drops it instead when the window closed during the callback.
	fn restore_client(&self, client: Client, callback: crate::window_commands::Callback) {
		if !self.ivars().attached.get() {
			drop(client);
			self.ivars().queued.borrow_mut().clear();
			return;
		}
		self.ivars().client.replace(Some(client));
		drop(callback);
		loop {
			let queued = std::mem::take(&mut *self.ivars().queued.borrow_mut());
			if queued.is_empty() {
				break;
			}
			for work in queued {
				match work {
					Queued::Event(event) => {
						self.dispatch(event);
					},
					Queued::Resize { coalesce } => self.notify_resize(coalesce),
					Queued::Wake => self.wake(),
					#[cfg(not(feature = "reduce-transparency"))]
					Queued::Backdrop => {
						self.with_client(|_, host| host.refresh_backdrop());
					},
				}
			}
		}
	}

	/// Executes a deferred host action.
	pub(super) fn perform(&self, action: Deferred) {
		match action {
			Deferred::Drag(event) => {
				if let Some(window) = self.window() {
					crate::window_commands::native_loop(|| window.performWindowDragWithEvent(&event));
				}
			},
			Deferred::TitlebarDoubleClick => {
				if let Some(window) = self.window() {
					window::titlebar_double_click(&window);
				}
			},
			Deferred::Minimize => {
				if let Some(window) = self.window() {
					window.miniaturize(None);
				}
			},
			Deferred::Zoom => {
				if let Some(window) = self.window() {
					window.zoom(None);
				}
			},
			Deferred::Maximize => {
				if let Some(window) = self.window()
					&& !self.is_fullscreen()
					&& !window.isZoomed()
				{
					window.zoom(None);
				}
			},
			Deferred::ToggleFullScreen => {
				if let Some(window) = self.window() {
					window.toggleFullScreen(None);
				}
			},
			Deferred::Quit => window::terminate(self.mtm()),
			Deferred::Close => {
				if let Some(window) = self.window() {
					window.close();
				}
			},
			Deferred::Popup => crate::window_commands::native_loop(|| self.run_popups()),
			Deferred::StartDrag(outgoing) => {
				crate::window_commands::native_loop(|| self.begin_drag(outgoing))
			},
		}
	}

	/// The flag every [`Proxy`](crate::Proxy) of this view shares: set while
	/// a wake waits on the main queue.
	pub(crate) fn wake_queued(&self) -> Arc<AtomicBool> {
		Arc::clone(&self.ivars().wake_queued)
	}

	/// Delivers a [`Proxy::wake`](crate::Proxy::wake) to the app (queued when
	/// a callback is running).
	pub(crate) fn wake(&self) {
		if !self.ivars().attached.get() {
			return;
		}
		if self.with_client(|app, host| app.wake(host)).is_none() {
			self.ivars().queued.borrow_mut().push(Queued::Wake);
		}
	}

	/// Delivers an event to the app; returns whether it was consumed.
	pub(crate) fn dispatch(&self, event: Event) -> bool {
		let iv = self.ivars();
		if !iv.attached.get() {
			return false;
		}
		let taken = iv.client.borrow_mut().take();
		let Some(mut client) = taken else {
			iv.queued.borrow_mut().push(Queued::Event(event));
			return false;
		};
		// Display sleep or reconnection can leave the link on a display macOS
		// discarded; rebuild it when the system reports the display back,
		// whether or not an occlusion change follows.
		if matches!(
			&event,
			Event::Power(PowerEvent::Resume | PowerEvent::DisplayWake | PowerEvent::Unlock)
				| Event::DisplaysChanged
		) {
			self.rebuild_display_link();
		}
		let callback = crate::window_commands::Callback::enter();
		// A page its WPE engine failed opens again, or moves to WKWebView:
		// the app never hears of it.
		#[cfg(feature = "webview")]
		if let Event::WebView { id, event: crate::WebViewEvent::Failed(_) } = &event
			&& client.host.recover_webview(*id)
		{
			self.restore_client(client, callback);
			return true;
		}
		// A drag query's answer (`Host::set_drop_operation`) is only taken
		// while the app handles it; queued queries answer when delivered, and
		// AppKit meanwhile gets the drag's previous answer.
		iv.drop_target.answering(&event);
		let consumed = client.app.event(&mut client.host, event);
		iv.drop_target.answered();
		self.restore_client(client, callback);
		consumed
	}

	/// Runs `f` with `event` recorded as the event being dispatched.
	fn with_event<R>(&self, event: &NSEvent, f: impl FnOnce() -> R) -> R {
		let previous = self.ivars().current_event.replace(Some(event.retain()));
		let result = f();
		self.ivars().current_event.replace(previous);
		result
	}

	/// Sets whether clicks in this view can activate and raise the window.
	pub(crate) fn set_click_activates_window(&self, on: bool) {
		self.ivars().click_activates_window.set(on);
	}

	/// [`dispatch`](Self::dispatch) while `ns_event` is the current event.
	fn dispatch_ns(&self, ns_event: &NSEvent, event: Event) -> bool {
		self.with_event(ns_event, || self.dispatch(event))
	}

	/// Event location in view points (top-left origin).
	fn event_pos(&self, event: &NSEvent) -> Vec2 {
		let p = self.convertPoint_fromView(event.locationInWindow(), None);
		DVec2 { x: p.x, y: p.y }.as_vec2()
	}

	/// Follows three fingers on the trackpad (resting thumbs ignored) as
	/// [`Event::FingerSwipe`] steps: the centroid's travel in trackpad
	/// points. Fewer fingers end the gesture; more, or `canceled` (the
	/// system took the touches), cancel it. While a mouse button is down
	/// they move the pointer instead (Accessibility's three-finger drag
	/// presses the left button), so no swipe starts or goes on; see
	/// [`pointer_dragging`](Self::pointer_dragging).
	fn track_fingers(&self, event: &NSEvent, canceled: bool) {
		/// Fingers the gesture follows.
		const FINGERS: usize = 3;
		let iv = self.ivars();
		let touching = event.touchesMatchingPhase_inView(NSTouchPhase::Touching, Some(self));
		let touches: Vec<Retained<NSTouch>> = touching
			.allObjects()
			.iter()
			.filter(|t| !t.isResting())
			.collect();
		let pos = self.event_pos(event);
		let tracked = iv.fingers.get();
		if touches.len() != FINGERS || canceled {
			iv.fingers.set(Fingers::Idle);
			if matches!(tracked, Fingers::Swiping(_)) {
				let phase = if canceled || touches.len() > FINGERS {
					crate::ScrollPhase::Canceled
				} else {
					crate::ScrollPhase::Ended
				};
				self.dispatch_ns(event, Event::FingerSwipe { pos, dx: 0.0, dy: 0.0, phase });
			}
			return;
		}
		if matches!(tracked, Fingers::Dragging) {
			return;
		}
		if NSEvent::pressedMouseButtons() != 0 {
			self.pointer_dragging(event);
			iv.fingers.set(Fingers::Dragging);
			return;
		}
		#[expect(clippy::cast_precision_loss, reason = "three fingers")]
		let n = FINGERS as f64;
		let centroid = touches.iter().fold(NSPoint::new(0.0, 0.0), |sum, t| {
			let p = t.normalizedPosition();
			NSPoint::new(sum.x + p.x / n, sum.y + p.y / n)
		});
		iv.fingers.set(Fingers::Swiping(centroid));
		let finger_swipe = match tracked {
			Fingers::Swiping(last) => {
				let size = touches[0].deviceSize();
				let (dx, dy) =
					((centroid.x - last.x) * size.width, (last.y - centroid.y) * size.height);
				if dx == 0.0 && dy == 0.0 {
					return;
				}
				Event::FingerSwipe { pos, dx, dy, phase: crate::ScrollPhase::Changed }
			},
			Fingers::Idle | Fingers::Dragging => {
				Event::FingerSwipe { pos, dx: 0.0, dy: 0.0, phase: crate::ScrollPhase::Began }
			},
		};
		self.dispatch_ns(event, finger_swipe);
	}

	/// A mouse button is down (`event`): three fingers swiping on the
	/// trackpad move the pointer instead (three-finger drag), so their swipe
	/// ends `Canceled` and none starts until they stop being three.
	fn pointer_dragging(&self, event: &NSEvent) {
		let iv = self.ivars();
		if matches!(iv.fingers.get(), Fingers::Swiping(_)) {
			iv.fingers.set(Fingers::Dragging);
			let pos = self.event_pos(event);
			let phase = crate::ScrollPhase::Canceled;
			self.dispatch_ns(event, Event::FingerSwipe { pos, dx: 0.0, dy: 0.0, phase });
		}
	}

	/// Mouse press or release (a pen touching or lifting reports the left
	/// button).
	fn pointer_button(&self, event: &NSEvent, button: PointerButton, down: bool) {
		let pos = self.event_pos(event);
		let mut pointer = input::pointer(event);
		let mods = modifiers(event.modifierFlags());
		let translated = if down {
			let activate = self.ivars().click_activates_window.get();
			if !activate {
				// Delaying alone lets AppKit order the window on mouse-up.
				NSApplication::sharedApplication(self.mtm()).preventWindowOrdering();
			}
			self.pointer_dragging(event);
			pointer.activating =
				self.ivars().first_mouse.take() == Some(event.eventNumber()) && activate;
			let clicks = event.clickCount().max(0) as u32;
			Event::PointerDown { pos, button, clicks, pointer, mods }
		} else {
			Event::PointerUp { pos, button, pointer, mods }
		};
		self.dispatch_ns(event, translated);
	}

	/// Hover or drag movement of the mouse or a pen (`tabletPoint:` too);
	/// while the pointer is locked, how far the mouse moved instead.
	fn pointer_moved(&self, event: &NSEvent) {
		if self.ivars().pointer_locked.get() {
			let delta = Event::PointerDelta {
				dx:   event.deltaX(),
				dy:   event.deltaY(),
				mods: modifiers(event.modifierFlags()),
			};
			self.dispatch_ns(event, delta);
			return;
		}
		if !self.under_web_view(event.locationInWindow()) {
			self.apply_cursor(self.ivars().cursor.get());
		} else {
			self.ivars().applied_cursor.set(None);
		}
		let moved = Event::PointerMove {
			pos:     self.event_pos(event),
			pressed: NSEvent::pressedMouseButtons() & 0b111 != 0,
			pointer: input::pointer(event),
			mods:    modifiers(event.modifierFlags()),
		};
		self.dispatch_ns(event, moved);
	}

	/// Installs one tracking area; `InVisibleRect` follows bounds and clipping
	/// without replacing it during AppKit's tracking updates.
	fn install_tracking_area(&self) {
		if self.ivars().tracking_installed.replace(true) {
			return;
		}
		// AppKit doesn't send cursor updates for ActiveAlways areas; pointer
		// moves set it.
		let options = NSTrackingAreaOptions::MouseMoved
			| NSTrackingAreaOptions::MouseEnteredAndExited
			| NSTrackingAreaOptions::ActiveAlways
			| NSTrackingAreaOptions::InVisibleRect;
		let owner: &AnyObject = self;
		// SAFETY: the owner implements the mouse-tracking responder methods
		// and outlives the tracking area (it owns it).
		let area = unsafe {
			NSTrackingArea::initWithRect_options_owner_userInfo(
				NSTrackingArea::alloc(),
				NSRect::ZERO,
				options,
				Some(owner),
				None,
			)
		};
		self.addTrackingArea(&area);
	}

	/// A Backspace press and release as the app gets typing one: the key,
	/// then, unless the app took it, the text system's `deleteBackward:`.
	fn tap_backspace(&self) {
		let (code, unshifted) = Key::Backspace.us_physical();
		let key = |down| Event::Key {
			key: Key::Backspace,
			code,
			unshifted,
			chars: String::from('\u{7f}'),
			mods: Modifiers::default(),
			repeat: false,
			down,
		};
		if !self.dispatch(key(true)) {
			self.dispatch(Event::Command(EditCommand::DeleteBackward));
		}
		self.dispatch(key(false));
	}

	/// Ends an IME composition before committed text arrives.
	fn end_composition(&self) {
		let had_marked = !self.ivars().marked.take().is_empty();
		self.ivars().marked_selection.set(NSRange::new(0, 0));
		if had_marked {
			self.dispatch(Event::Preedit { text: String::new(), cursor: None });
		}
	}

	/// The focused field's caret rect in screen coordinates (IME candidate
	/// window placement).
	fn caret_screen_rect(&self) -> NSRect {
		let caret = self.ivars().caret.get().unwrap_or_default();
		let local = NSRect::new(NSPoint::new(caret.x, caret.y), NSSize::new(caret.w, caret.h));
		let in_window = self.convertRect_toView(local, None);
		self
			.window()
			.map_or(NSRect::ZERO, |window| window.convertRectToScreen(in_window))
	}
}

/// Text of an `NSString` or `NSAttributedString` passed by the input system.
pub(super) fn ns_text(object: &AnyObject) -> String {
	if let Some(attributed) = object.downcast_ref::<NSAttributedString>() {
		attributed.string().to_string()
	} else if let Some(string) = object.downcast_ref::<NSString>() {
		string.to_string()
	} else {
		String::new()
	}
}
