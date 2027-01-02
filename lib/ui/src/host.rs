//! What a document takes from its host and hands back to it: the host's
//! settings and capabilities ([`HostConfig`]), the one-shot requests it
//! makes of the host ([`HostRequest`]), and the stage state drivers read.

use stencil_math::Vec2;

use crate::{
	Atom, Dirty, Document, FlushTimes, Node, PaintCounts, anim,
	input::{self, DragOut, EditMenu, InputState, PointerType},
	layout, paint, style,
};

/// What a document takes from its host.
///
/// That is the platform's capabilities (the driver sets them), the user's
/// preferences (the app sets them) and the input and scrollbar policy both
/// may tune ([`Document::set_host_config`]). Every part defaults to the
/// engine's own behavior; input reads it by value, a field load where a
/// constant was.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HostConfig {
	/// What the platform does itself or offers ([`HostCaps`]).
	pub caps:       HostCaps,
	/// The user's preferences ([`HostPrefs`]).
	pub prefs:      HostPrefs,
	/// Gesture recognition, momentum and timing ([`InputTuning`]).
	pub tuning:     InputTuning,
	/// Overlay scrollbar geometry and timing ([`ScrollbarPolicy`]).
	pub scrollbars: ScrollbarPolicy,
}

/// The platform's capabilities a document's input follows
/// ([`HostConfig::caps`]): the window runtime sets them for the platform it
/// runs on; apps leave them alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostCaps {
	/// Whether the engine coasts trackpad scrolls on after the fingers lift
	/// (momentum-phase Wheel events): for hosts whose platform ends them
	/// without momentum, where kinetic scrolling is the client's job
	/// (Wayland's `axis_stop`, an iPad trackpad's pan). Off by default:
	/// AppKit, Windows and browsers supply the momentum themselves.
	pub kinetic_wheel:     bool,
	/// Whether pens touch the screen they point at (iOS, Android): a pen
	/// pressed while no finger is down then pans, taps and long-presses as a
	/// finger does and starts no text selection, though it hovers until that
	/// contact ends ([`crate::input`]'s touch rules). Off by default: a desktop
	/// tablet's pen is a precise pointer, like a mouse.
	pub direct_pens:       bool,
	/// Whether the host shows the system edit menu
	/// ([`Document::show_edit_menu`], iOS and Android): a long press that
	/// selects text offers Copy there when the finger lifts; without one it
	/// opens the context menu instead. Off by default.
	pub edit_menus:        bool,
	/// Whether the clipboard is the host's to hand over (iOS): its own
	/// Paste (the system edit menu's, [`Document::show_edit_menu`]) reads
	/// it freely, while any other read of what another app copied asks the
	/// user first, and is refused once the copy is no longer fresh. An
	/// app's own paste commands then show that menu rather than read. Off
	/// by default.
	pub guarded_clipboard: bool,
	/// Whether the host's own text interaction edits the focused text field
	/// (iOS `UITextInteraction`): it draws the field's caret, selection,
	/// handles and loupe, and touches on the field place its caret, select
	/// and open the edit menu. The document then paints neither caret nor
	/// selection in the focused field and leaves long presses on it to the
	/// host; an app drawing the text it keeps for an input
	/// ([`Document::set_host_text`]) hides its own caret and selection
	/// there. Off by default.
	pub text_interaction:  bool,
	/// The drag handles a selection made by touch shows at its ends
	/// (Android, and iOS outside the field its text interaction edits):
	/// dragging one moves that end while the host's loupe
	/// ([`HostRequest::Loupe`]) magnifies it. None by default.
	pub selection_handles: SelectionHandles,
	/// Whether a middle press on something that scrolls makes it follow the
	/// pointer ([`Document::start_middle_scroll`]), as Windows apps and
	/// browsers do. Off by default: elsewhere the button pastes the primary
	/// selection or does nothing.
	pub middle_scroll:     bool,
	/// The host's current keyboard layout by its platform id (macOS's input
	/// source id, `com.apple.keylayout.US`), refreshed by the window runtime
	/// before each key press; key handling that depends on the layout reads
	/// it (terminal grids pick which Option keys act as Alt by it). `None`
	/// where the platform reports none, and by default.
	pub keyboard_layout:   Option<Atom>,
}

/// The user's preferences a document's input follows
/// ([`HostConfig::prefs`]): apps set them from their settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HostPrefs {
	/// Whether scrolling rubber-bands past a scroll container's ends (touch
	/// pans here; trackpad views like terminal grids and code views consult
	/// it too). On by default.
	pub rubber_band:             bool,
	/// Whether fingers moving together that never scroll (three on a trackpad,
	/// two on a touch screen, and discrete three-finger swipes) are offered as
	/// [`crate::EventKind::Swipe`]s; off, they do nothing. On by default.
	pub finger_swipes:           bool,
	/// What wheel and trackpad scroll travel is multiplied by before it is
	/// dispatched (a user's scroll speed): every Wheel event's handlers and
	/// default scrolling see the scaled delta. 1 by default.
	pub wheel_scale:             f32,
	/// Whether discrete mouse-wheel travel glides with [`crate::WheelScroll`].
	/// On by default; precise trackpad/touch deltas stay direct. Reduced
	/// motion overrides this preference. Disabling it resolves pending wheel
	/// travel on the next [`Document::update`] instead of discarding distance.
	pub smooth_scroll:           bool,
	/// Whether a middle click pastes the primary selection
	/// ([`HostRequest::PastePrimary`]): `None` (the default) follows the
	/// desktop's own setting where it has one (Linux).
	pub middle_paste:            Option<bool>,
	/// Whether a Mac's text editing keys mean what they do on Windows and
	/// Linux, for a keyboard whose Ctrl and ⌘ the system swaps (Karabiner,
	/// Modifier Keys): the ⌘ the host reports is the Ctrl key, so it moves
	/// and deletes by word (Ctrl+←), Home and End go to the line's ends,
	/// and the chords PCs leave unbound in text (⌥←, ⌃A) keep AppKit's
	/// bindings. Off by default; other hosts keep their own conventions.
	pub pc_keys:                 bool,
	/// macOS: the right Option key acts as Control rather than Option.
	/// Off by default; the left Option and other platforms are unchanged.
	pub right_option_as_control: bool,
}

impl Default for HostPrefs {
	fn default() -> Self {
		Self {
			rubber_band:             true,
			finger_swipes:           true,
			wheel_scale:             1.0,
			smooth_scroll:           true,
			middle_paste:            None,
			pc_keys:                 false,
			right_option_as_control: false,
		}
	}
}

/// How the document recognizes gestures and times its input feedback.
///
/// See [`HostConfig::tuning`]: the same on every host by default, tunable
/// by apps. Input reads it from the document's host config where it decides;
/// apps' own gesture code (kit pans, terminal flicks, swipe followers)
/// reads the same values so it agrees with the document.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputTuning {
	/// How far (CSS px) a touch contact travels before it pans instead of
	/// tapping or long-pressing. 10 by default.
	pub touch_slop:             f32,
	/// How long (ms) a touch held within [`Self::touch_slop`] waits before
	/// it opens the context menu or selects. 500 by default.
	pub long_press_ms:          f64,
	/// Per-ms velocity decay of momentum after a pan or kinetic trackpad
	/// lift (`UIScrollView`'s normal deceleration rate): a fling travels
	/// about 500 ms × its lift velocity. 0.998 by default.
	pub fling_decay:            f32,
	/// Lift velocity (CSS px per ms) below which a pan ends without
	/// momentum. 0.05 by default.
	pub fling_min:              f32,
	/// Momentum velocity (CSS px per ms) at which it stops. 0.02 by default.
	pub fling_stop:             f32,
	/// Rubber-band resistance coefficient when a pan stretches past an end
	/// (`UIScrollView`'s 0.55 by default).
	pub rubber_band_resistance: f32,
	/// Rate (per ms) of the critically damped spring that returns
	/// overscroll to the edge: within half a pixel ≈ 400 ms after a 50 px
	/// stretch. 0.016 by default.
	pub spring_rate:            f32,
	/// Rest time (ms) before a tooltip shows. 500 by default.
	pub tooltip_delay_ms:       f64,
	/// How long (ms) after a tooltip hides the next one still shows at
	/// once. 400 by default.
	pub tooltip_warm_ms:        f64,
	/// How long (ms) hover holds still after the last Wheel event under a
	/// still pointer: hover moves once the scroll pauses, not on every
	/// frame of it, as browsers do. 100 by default.
	pub hover_hold_ms:          f64,
	/// How long (ms) hover holds on what the pointer left while it heads for
	/// something hover revealed (a submenu, a × beside a pill, a hover card)
	/// without closing in: the safe triangle's patience
	/// (`-stencil-aim`, [`crate::Document::set_aim_host`]). 300 by default.
	pub aim_ms:                 f64,
	/// How long (ms) after a mouse-wheel tick the next one still scrolls
	/// the element the first hit (Chrome's wheel latching; Firefox waits
	/// 1.5 s). 500 by default.
	pub wheel_ticks_ms:         f64,
	/// How many times farther a wheel or trackpad scrolls while ⌥ (Alt)
	/// is held, in scroll containers and the views that scroll themselves
	/// (VS Code's fast scroll). 5 by default; 1 turns it off.
	pub fast_wheel:             f32,
	/// Undo steps a text field keeps. 100 by default.
	pub undo_limit:             usize,
	/// Navigation and finger swipes ([`SwipeTuning`]).
	pub swipe:                  SwipeTuning,
}

impl Default for InputTuning {
	fn default() -> Self {
		Self {
			touch_slop:             10.0,
			long_press_ms:          500.0,
			fling_decay:            0.998,
			fling_min:              0.05,
			fling_stop:             0.02,
			rubber_band_resistance: 0.55,
			spring_rate:            0.016,
			tooltip_delay_ms:       500.0,
			tooltip_warm_ms:        400.0,
			hover_hold_ms:          100.0,
			aim_ms:                 300.0,
			wheel_ticks_ms:         500.0,
			fast_wheel:             5.0,
			undo_limit:             100,
			swipe:                  SwipeTuning::default(),
		}
	}
}

/// How phased scroll gestures and fingers moving together become
/// [`crate::EventKind::Swipe`]s ([`InputTuning::swipe`]); apps following a
/// swipe (tab switchers, dismissable banners) read the same distances.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwipeTuning {
	/// Finger travel (CSS px of scroll delta) after which a phased scroll
	/// gesture is judged a swipe candidate or a scroll. 8 by default.
	pub decide:         f32,
	/// Finger travel (CSS px of scroll delta) of a claimed swipe at
	/// progress 1. 256 by default.
	pub distance:       f32,
	/// Progress from which lifting the fingers commits a claimed swipe.
	/// 0.5 by default.
	pub commit:         f32,
	/// A last step (CSS px) this fast in the swipe's direction commits it
	/// from [`Self::flick_progress`]; this fast against it cancels it at
	/// any progress. 12 by default.
	pub flick:          f32,
	/// Progress a claimed swipe needs before a flick on ([`Self::flick`])
	/// commits it: a brisk start alone does not. 0.1 by default.
	pub flick_progress: f32,
	/// Travel (points) after which fingers moving together are judged: a
	/// deliberate move, not touches landing or shifting. 24 by default.
	pub fingers_decide: f32,
	/// How many times farther along one axis than across it fingers moving
	/// together must have traveled to be judged a swipe that way. 2 by
	/// default.
	pub fingers_lean:   f32,
}

impl Default for SwipeTuning {
	fn default() -> Self {
		Self {
			decide:         8.0,
			distance:       256.0,
			commit:         0.5,
			flick:          12.0,
			flick_progress: 0.1,
			fingers_decide: 24.0,
			fingers_lean:   2.0,
		}
	}
}

/// Overlay scrollbar geometry and timing ([`HostConfig::scrollbars`]).
///
/// A scroll container shows a thumb along each axis it scrolls and
/// overflows (as macOS scroll views do), read by paint and by scrollbar hit
/// tests.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollbarPolicy {
	/// Width of the thumb, CSS px. 6 by default.
	pub thumb:   f32,
	/// Gap between the thumb and the container's padding edge, CSS px. 2 by
	/// default.
	pub inset:   f32,
	/// How far in from its edge a scrollbar takes the pointer (hover,
	/// press), CSS px: wider than the thumb so it is easy to hit. 12 by
	/// default ([`Document::scrollbar_reach`]).
	pub grab:    f32,
	/// How long (ms) a thumb stays fully visible after a scroll. 1000 by
	/// default.
	pub hold_ms: f64,
	/// How long (ms) it then fades out over. 300 by default.
	pub fade_ms: f64,
}

impl Default for ScrollbarPolicy {
	fn default() -> Self {
		Self { thumb: 6.0, inset: 2.0, grab: 12.0, hold_ms: 1000.0, fade_ms: 300.0 }
	}
}

/// The platform look of the drag handles at a touch selection's ends
/// ([`HostCaps::selection_handles`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectionHandles {
	/// No handles: a touch selection cannot be dragged wider.
	#[default]
	None,
	/// iOS's: a bar the height of the line at each end, a dot above the
	/// start's and below the end's.
	Lollipop,
	/// Android's: a teardrop hanging below each end, pointing at it.
	Teardrop,
}

/// A one-shot request a document makes of its host, which drivers take
/// with [`Document::drain_host_requests`] after every turn and carry out
/// (or drop, where the platform has no such thing).
#[derive(Clone, Debug, PartialEq)]
pub enum HostRequest {
	/// Read the system primary selection and paste it as Edit ▸ Paste
	/// pastes the clipboard: the app's own paste first (`stencil-window`'s
	/// `Doc::paste`: a terminal's), else into the focused edit context at
	/// its caret (a middle click; platforms without a primary selection
	/// ignore it).
	PastePrimary,
	/// A finger or pen tapped (its press clicked): hosts with a software
	/// keyboard bring it up for the focused field now, not when a touch pans
	/// or long-presses.
	Tapped(PointerType),
	/// Show the system edit menu ([`Document::show_edit_menu`]), replacing
	/// one shown; hosts without one drop it.
	EditMenu(EditMenu),
	/// Magnify the document around a viewport point with the system loupe
	/// (a selection handle being dragged), or (`None`) put it away; hosts
	/// without one drop it.
	Loupe(Option<Vec2>),
	/// Put `text` on the clipboard, with `html` as its HTML flavor and
	/// `markdown` as its Markdown flavor ([`crate::MARKDOWN_FLAVOR`]) when
	/// set.
	Clipboard {
		/// The plain-text flavor.
		text:     String,
		/// The HTML flavor (rendered Markdown, a table).
		html:     Option<String>,
		/// The Markdown source of rendered Markdown copied as its text.
		markdown: Option<String>,
	},
	/// A view's selected text for the system primary selection (what a
	/// middle click pastes in other apps): Linux owns `PRIMARY` with it,
	/// other platforms drop it.
	PrimarySelection(String),
	/// A view took typing: hide the system pointer until the mouse moves,
	/// where the platform does so while typing.
	HidePointer,
	/// The app committed the focused field's composition itself
	/// ([`Document::commit_composition`]): the input method drops its own,
	/// committing nothing, and composes afresh from the next key. Also sent
	/// by [`Document::restart_input_method`], maybe with no composition under
	/// way: the input method still forgets the text it typed.
	EndComposition,
	/// Start the drag out of the window requested with
	/// [`Document::start_drag`] (hosts that drag nothing out of the window
	/// call [`crate::Document::drag_inside`] before draining instead).
	StartDrag(DragOut),
}

impl Document {
	/// The host's capabilities, preferences and input policy ([`HostConfig`]).
	pub const fn host_config(&self) -> &HostConfig {
		&self.host
	}

	/// Replaces the host's config: the driver's platform capabilities, the
	/// app's user preferences and tuning, read by the next input and paint.
	pub const fn set_host_config(&mut self, config: HostConfig) {
		self.host = config;
	}

	/// How far in from a scroll container's edge its overlay scrollbar takes
	/// the pointer, CSS px ([`ScrollbarPolicy::grab`]): views that place
	/// their own chrome inside a scroller keep it clear of that band.
	pub const fn scrollbar_reach(&self) -> f32 {
		self.host.scrollbars.grab
	}

	/// Appends the requests made of the host since the last drain to `out`,
	/// in the order hosts carry them out ([`HostRequest`]).
	pub fn drain_host_requests(&mut self, out: &mut Vec<HostRequest>) {
		self.input.drain_host_requests(out);
	}

	/// Flushes a pending text-field caret reveal so a field focused outside
	/// [`Document::handle_input`] (e.g. from deferred callbacks drained during
	/// host sync) is laid out and publishes its caret before the driver syncs
	/// text input and tap requests.
	pub fn flush_field_reveal(&mut self) {
		crate::input::field::flush_reveal(self);
	}

	/// Brings a host's software keyboard up for the focused field, as a
	/// finger's tap on it would ([`HostRequest::Tapped`]).
	///
	/// For a gesture that asks to type without tapping a field: a long press
	/// that opens a composer and focuses it. Hosts without a software keyboard
	/// drop the request.
	pub const fn raise_keyboard(&mut self) {
		self.input.tapped = Some(PointerType::Touch);
	}

	/// Takes back the tap a click comes from, before hosts hear of it
	/// ([`HostRequest::Tapped`]): it asks for no typing, though a field has the
	/// keys.
	pub const fn forget_tap(&mut self) {
		self.input.tapped = None;
	}

	/// Puts `text` on the clipboard: the host takes it after this turn,
	/// replacing what an earlier copy of the turn put there.
	pub fn copy(&mut self, text: String) {
		self.input.copied = Some(text);
		self.input.copied_html = None;
		self.input.copied_markdown = None;
	}

	/// Puts `text` on the clipboard with its HTML flavor `html` (rendered
	/// Markdown, a table).
	pub fn copy_html(&mut self, text: String, html: String) {
		self.input.copied = Some(text);
		self.input.copied_html = Some(html);
		self.input.copied_markdown = None;
	}

	/// Puts rendered Markdown on the clipboard: `text` as it reads, `html`
	/// as its HTML flavor and its source `markdown` as the Markdown flavor
	/// ([`crate::MARKDOWN_FLAVOR`]), which a Markdown editor's paste takes.
	pub fn copy_markdown(&mut self, text: String, html: String, markdown: String) {
		self.input.copied = Some(text);
		self.input.copied_html = Some(html);
		self.input.copied_markdown = Some(markdown);
	}

	/// The text copied this turn that the host has yet to take.
	pub fn copied(&self) -> Option<&str> {
		self.input.copied.as_deref()
	}

	/// Offers a view's selected `text` as the system primary selection
	/// ([`HostRequest::PrimarySelection`]).
	pub fn set_primary_selection(&mut self, text: String) {
		self.input.primary = Some(text);
	}

	/// Asks the host to paste the primary selection where it pastes the
	/// clipboard ([`HostRequest::PastePrimary`]).
	pub const fn paste_primary(&mut self) {
		self.input.paste_primary = true;
	}

	/// Asks the host to hide the system pointer while typing
	/// ([`HostRequest::HidePointer`]).
	pub const fn hide_pointer(&mut self) {
		self.input.hide_pointer = true;
	}

	/// Pointer, focus, selection and gesture state.
	pub const fn input(&self) -> &InputState {
		&self.input
	}

	/// Stylesheets and cascade state.
	pub const fn styles(&self) -> &style::Styles {
		&self.styles
	}

	/// Animation timeline state.
	pub const fn anim(&self) -> &anim::AnimState {
		&self.anim
	}

	/// Layout state.
	pub const fn layout(&self) -> &layout::LayoutState {
		&self.layout
	}

	/// Display list and layer caches.
	pub const fn paint(&self) -> &paint::PaintState {
		&self.paint
	}

	/// Style and layout time accumulated across frame updates and geometry
	/// reads since the driver's last [`Document::take_flush_times`].
	pub const fn flush_times(&self) -> &FlushTimes {
		&self.flush_times
	}

	/// Takes the style and layout time spent since the last take (frame
	/// profiling).
	pub fn take_flush_times(&mut self) -> FlushTimes {
		std::mem::take(&mut self.flush_times)
	}

	/// Takes the fragment work of the paints since the last take (the
	/// window's perf sampler).
	pub fn take_paint_counts(&mut self) -> PaintCounts {
		std::mem::take(&mut self.paint_counts)
	}

	/// The elements behind [`Document::flush_times`] recorded so far, while
	/// recording ([`Document::set_work_trace`]).
	#[cfg(feature = "inspect")]
	pub const fn work_trace(&self) -> Option<&crate::WorkTrace> {
		self.work_trace.as_ref()
	}

	/// Starts recording the elements behind [`Document::flush_times`] into
	/// a fresh trace (`on`), or stops (a driver's diagnostic).
	#[cfg(feature = "inspect")]
	pub fn set_work_trace(&mut self, on: bool) {
		self.work_trace = on.then(crate::WorkTrace::default);
	}

	/// Takes the trace recorded so far, recording on into a fresh one;
	/// `None` while not recording.
	#[cfg(feature = "inspect")]
	pub fn take_work_trace(&mut self) -> Option<crate::WorkTrace> {
		self.work_trace.as_mut().map(std::mem::take)
	}
}

impl Node {
	/// Cascade output.
	pub const fn style(&self) -> &style::NodeStyle {
		&self.style
	}

	/// Running transitions and animations.
	pub const fn anim(&self) -> &anim::NodeAnim {
		&self.anim
	}

	/// Box geometry.
	pub const fn layout(&self) -> &layout::NodeLayout {
		&self.layout
	}

	/// Paint caches and layer bookkeeping.
	pub const fn paint(&self) -> &paint::NodePaint {
		&self.paint
	}

	/// Text-field and pointer bookkeeping.
	pub fn input(&self) -> &input::NodeInput {
		&self.input
	}

	/// Pending pipeline work.
	pub const fn dirty(&self) -> Dirty {
		self.dirty
	}
}
