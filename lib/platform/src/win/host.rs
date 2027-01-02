//! [`Host`]: the app's handle to its window and host services, and
//! [`Window`], a handle to any open window.

use std::{
	num::NonZeroIsize,
	path::Path,
	rc::Rc,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
};

use windows_sys::Win32::UI::WindowsAndMessaging::{
	GWL_EXSTYLE, GetForegroundWindow, GetShellWindow, GetWindowLongPtrW, IsIconic, IsWindow,
	IsWindowVisible, PostMessageW, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, SW_SHOWNA,
	SetForegroundWindow, SetWindowLongPtrW, ShowWindow, WM_CLOSE,
};

#[cfg(feature = "global-input")]
use super::global_input;
#[cfg(feature = "webview")]
use super::wpe;
use super::{
	accessory, clipboard, clock,
	dialog::{self, Kind, Request},
	frame, shell, system, taskbar,
	window::{self, Deferred, Shared, WM_WAKE},
};
#[cfg(feature = "notifications")]
use crate::Notification;
#[cfg(feature = "share")]
use crate::ShareData;
#[cfg(feature = "tray")]
use crate::Tray;
use crate::{
	Accelerator, App, Backdrop, ClipboardData, Contents, Cursor, DSize, Decorations, DialogId,
	Display, DragData, DragOps, DropOp, HostError, Image, KeepAwake, Menu, MessageBox, OpenDialog,
	PointerType, Progress, Rect, SaveDialog, Size, TextFieldFrame, TextInput, Vec2, WindowAnchor,
	WindowOptions,
};
#[cfg(feature = "webview")]
use crate::{EditCommand, WebNav, WebViewId};

/// Handle passed to every [`App`](crate::App) callback: the window and host
/// services (frame scheduling, cursor, text input, clipboard, window
/// actions, menus, the tray icon, drag and drop, system settings).
///
/// Main-thread only (it is only ever handed out on the window's thread).
pub struct Host {
	/// State shared with the window procedure.
	shared: Rc<Shared>,
}

impl Host {
	/// Wraps the window's state.
	pub(super) const fn new(shared: Rc<Shared>) -> Self {
		Self { shared }
	}

	/// The window handle (`HWND`), for `Surface::from_hwnd`. Valid until
	/// the window closes, which drops the app first.
	pub fn hwnd(&self) -> NonZeroIsize {
		NonZeroIsize::new(self.shared.hwnd() as isize).expect("the window exists once attached")
	}

	/// Current client-area size in points.
	pub fn size(&self) -> Size {
		self.shared.size.get().as_size()
	}

	/// Device pixels per point (the window's DPI / 96).
	pub fn scale(&self) -> f64 {
		self.shared.scale.get()
	}

	/// Current time in seconds on the `QueryPerformanceCounter` clock.
	pub fn now(&self) -> f64 {
		clock::now()
	}

	/// Requests a [`frame`](crate::App::frame) on the next display refresh.
	pub fn request_frame(&mut self) {
		self.shared.request_frame();
	}

	/// The window driver's launch turned interactive (its first frame
	/// presented, input taken again): the web views' host process starts a
	/// moment later ([`super::wpe::start_ahead`]).
	pub fn launched(&mut self) {
		#[cfg(feature = "webview")]
		super::wpe::start_ahead();
	}

	/// Runs requested frames on every n-th display refresh at most; `None`:
	/// every refresh. Synchronous resize frames and frames for a returned
	/// drawable are exempt.
	pub fn set_frame_limit(&mut self, hz: Option<f64>) {
		self.shared.set_frame_limit(hz);
	}

	/// Requests a frame after `seconds` (an earlier pending request wins).
	pub fn request_frame_after(&mut self, seconds: f64) {
		self.shared.request_frame_after(seconds);
	}

	/// A handle other threads use to wake the app on the window's thread
	/// ([`App::wake`](crate::App::wake)).
	pub fn proxy(&self) -> Proxy {
		Proxy { hwnd: self.shared.hwnd() as isize, queued: Arc::clone(&self.shared.wake_queued) }
	}

	/// Resizes the window so its client area is `size` points (restoring it
	/// first when maximized; ignored in full screen); the window reports it
	/// through [`App::resized`](crate::App::resized) after the current
	/// callback returns.
	pub fn set_content_size(&mut self, size: Size) {
		self.shared.defer(Deferred::ContentSize(size.as_dsize()));
	}

	/// Whether the user is moving or resizing the window (the system's
	/// size/move loop, or a pen or touch contact holding the window).
	pub fn live_resizing(&self) -> bool {
		self.shared.live_resizing.get() || self.shared.grip.get().is_some_and(|grip| grip.moving)
	}

	/// Whether the window is in full screen (F11).
	pub fn is_fullscreen(&self) -> bool {
		self.shared.is_fullscreen()
	}

	/// Whether the system rounds the window's corners (Windows 11). Windows 10
	/// leaves them square, so what lies against them should be square too.
	pub fn rounds_corners(&self) -> bool {
		frame::rounds_corners()
	}

	/// Always 0: no system controls sit in the app's topbar (the native
	/// caption's are above it; with the custom frame the app draws its own).
	pub const fn traffic_lights_inset(&self) -> f64 {
		0.0
	}

	/// No-op: the native caption has its own height, and the custom frame
	/// has none (the app's `app-region: drag` areas move the window).
	pub const fn set_titlebar_height(&mut self, _height: f64) {}

	/// Who draws the window's title bar and controls:
	/// [`Decorations::Client`] while a window with
	/// [`Chrome::Client`](crate::Chrome::Client) (opened with it, or
	/// switched to it by [`Self::request_decorations`]) has its custom frame
	/// (no native menu bar, not in full screen). Then it has no caption: the
	/// app's `app-region: drag` areas move it, the app's own controls
	/// minimize ([`Self::minimize`]), maximize
	/// ([`Self::toggle_maximized`], [`Self::set_maximize_rect`]) and
	/// close it ([`Self::close`]), and it resizes from its side and bottom
	/// borders and a band along its top edge. Otherwise
	/// [`Decorations::Server`]: the native caption.
	pub fn decorations(&self) -> Decorations {
		self.shared.decorations()
	}

	/// Switches the window between the native caption
	/// ([`Decorations::Server`]) and the custom frame the app draws its
	/// title bar in ([`Decorations::Client`]), in place of what its chrome
	/// had at open. A menu bar or full screen still keeps the custom frame
	/// away ([`Self::decorations`] tells); a window not shown yet keeps its
	/// content size, a shown one its outer size.
	/// [`Chrome::None`](crate::Chrome::None) windows keep their caption and
	/// ignore it, as every window does a repeat of the current request.
	pub fn request_decorations(&mut self, decorations: Decorations) {
		self.shared.defer(Deferred::Decorations(decorations));
	}

	/// Minimizes the window after the current callback returns.
	pub fn minimize(&mut self) {
		self.shared.defer(Deferred::Minimize);
	}

	/// Brings the app to the front from wherever the user is (a global
	/// shortcut's quick-terminal toggle), after the current callback
	/// returns: the window restores if minimized and takes the foreground.
	pub fn activate_app(&mut self) {
		self.shared.defer(Deferred::Activate);
	}

	/// Gives the front to the app before it: minimizes the window, as
	/// Windows has no app-wide hide.
	pub fn hide_app(&mut self) {
		self.minimize();
	}

	/// Maximizes or restores the window (not in full screen) after the
	/// current callback returns.
	pub fn toggle_maximized(&mut self) {
		self.shared.defer(Deferred::ToggleMaximized);
	}

	/// Maximizes the window unless it is in full screen or already
	/// maximized: after the current callback returns, or for a window not
	/// shown yet (in [`attached`](crate::App::attached)) as it shows (a
	/// non-activating one shows restored).
	pub fn maximize(&mut self) {
		self.shared.maximize();
	}

	/// The client size in points and the outer frame anchor to save on close.
	/// A maximized window gives its normal bounds and sets the last field; one
	/// in full screen gives the bounds it leaves full screen to.
	/// Any other minimized window has no visible place to save.
	pub fn windowed_place(&self) -> Option<(DSize, WindowAnchor, bool)> {
		// SAFETY: plain query of this window.
		if !self.shared.is_fullscreen() && unsafe { IsIconic(self.shared.hwnd()) } != 0 {
			return None;
		}
		let (size, frame, maximized) = self.shared.windowed_place();
		Some((size, WindowAnchor::WindowsPixels(frame), maximized))
	}

	/// Schedules a saved placement if it remains reachable. The client
	/// size is in points; `None` keeps the current size.
	pub fn restore_window_place(&mut self, anchor: WindowAnchor, size: Option<DSize>) -> bool {
		let size = size.unwrap_or(self.shared.size.get());
		let Some((at, scale)) =
			accessory::restore_target(anchor, size, &self.shared.system.displays())
		else {
			return false;
		};
		self
			.shared
			.defer(Deferred::RestorePlace { size, at, scale });
		true
	}

	/// While Windows has the window shrunk clear of the on-screen keyboard
	/// ([`Self::tapped`]), its client size once that goes, which
	/// [`Self::windowed_place`] saves; `None` otherwise.
	pub fn size_off_keyboard(&self) -> Option<Size> {
		self
			.shared
			.place_off_keyboard()
			.map(|(size, _)| size.as_size())
	}

	/// Enters or leaves full screen (F11) after the current callback
	/// returns.
	pub fn toggle_fullscreen(&mut self) {
		self.shared.defer(Deferred::ToggleFullScreen);
	}

	/// Closes the window after the current callback returns, without asking
	/// its app ([`Event::CloseRequested`](crate::Event::CloseRequested)),
	/// dropping it; the last window closing ends [`run`](crate::run).
	pub fn close(&mut self) {
		self.shared.defer(Deferred::Close);
	}

	/// Where the app draws its maximize control (view points; `None`:
	/// nowhere). The custom frame reports it to Windows as the maximize
	/// button (`HTMAXBUTTON`), so resting the pointer on it opens Windows
	/// 11's Snap Layouts flyout; hovers, presses and releases over it still
	/// arrive as ordinary pointer events, so the control hovers and clicks
	/// like the rest of the app. Update it whenever the control moves. No
	/// effect without the custom frame ([`Self::decorations`]).
	pub fn set_maximize_rect(&mut self, rect: Option<Rect>) {
		self.shared.set_maximize_rect(rect.map(Rect::as_drect));
	}

	/// Shows the window's [`material`](crate::WindowOptions::material) as a
	/// DWM system backdrop (`Backdrop::Material`: Acrylic for
	/// [`Material::Hud`](crate::Material::Hud), Mica for
	/// [`Material::Sidebar`](crate::Material::Sidebar)), Acrylic for any
	/// `Backdrop::Blur` radius above 0 (DWM takes no radius), or no backdrop
	/// for `Backdrop::Blur(0)`, leaving the desktop sharp behind the app's
	/// translucent pixels, and for `Backdrop::Opaque`, whose app presents an
	/// opaque swapchain. No-op without a material. Before Windows 11 22H2
	/// the window's accent policy stands in: Acrylic for `Backdrop::Material`
	/// on Windows 10 1803 and 1809 (a plain blur on other builds), a plain blur
	/// for any `Backdrop::Blur` radius above 0, none for `Backdrop::Blur(0)`
	/// and `Backdrop::Opaque`.
	pub fn set_backdrop(&mut self, backdrop: Backdrop) {
		self.shared.set_backdrop(backdrop);
	}

	/// Sets the mouse cursor shown over the client area.
	pub fn set_cursor(&mut self, cursor: Cursor) {
		self.shared.set_cursor(cursor);
	}

	/// Hides the pointer while the user types, until the mouse moves, when
	/// the system's "Hide pointer while typing" is on.
	pub fn hide_pointer(&mut self) {
		self.shared.hide_pointer();
	}

	/// Locks the pointer to the window (`on`): it hides and stays in the
	/// window's middle, and the mouse's moves arrive as
	/// [`Event::PointerDelta`](crate::Event::PointerDelta) instead of
	/// [`Event::PointerMove`](crate::Event::PointerMove), for an app that
	/// drives something with relative motion (a remote screen, a game).
	/// `false` frees it. The window losing focus frees it too
	/// ([`Event::PointerUnlocked`](crate::Event::PointerUnlocked)).
	pub fn set_pointer_lock(&mut self, on: bool) {
		self.shared.set_pointer_lock(on);
	}

	/// Moves the window with the pointer, like dragging its title bar. Only
	/// effective while handling a left-button
	/// [`Event::PointerDown`](crate::Event::PointerDown); runs after the
	/// callback returns.
	pub fn begin_window_drag(&mut self) {
		self.shared.begin_window_drag();
	}

	/// Performs the title-bar double-click action (maximize or restore).
	/// Runs after the callback returns.
	pub fn titlebar_double_click(&mut self) {
		self.shared.defer(Deferred::ToggleMaximized);
	}

	/// Focuses (`Some`) or blurs (`None`) text input. While focused, the IME
	/// is enabled and unconsumed key-downs arrive as
	/// [`Event::Text`](crate::Event::Text),
	/// [`Event::Preedit`](crate::Event::Preedit) and
	/// [`Event::Command`](crate::Event::Command); the caret places the IME
	/// candidate window.
	pub fn set_text_input(&mut self, input: Option<&TextInput>) {
		self
			.shared
			.set_text_input(input.map(|input| input.caret.as_drect()));
	}

	/// A finger or pen tapped (a press that clicked, reported after the text
	/// input it focused): a finger's brings the on-screen keyboard up over a
	/// focused field, where Windows shows it (not while a hardware keyboard is
	/// at hand); a pan or long press reports none, so it brings none. Ignored
	/// when the last press in the window was no finger's. Where Windows leaves
	/// the window's foot under the keyboard (in full screen),
	/// [`App::resized`](crate::App::resized) gives the height above it, and
	/// [`Self::size`] stays the client area's.
	pub fn tapped(&mut self, kind: PointerType) {
		self.shared.tapped(kind);
	}

	/// Always `false`: the IME reads no field ([`TextInput::field`] stays
	/// `None`).
	pub const fn reads_text_fields(&self) -> bool {
		false
	}

	/// No-op: nothing asks for handwriting targets
	/// ([`Event::FindTextFields`](crate::Event::FindTextFields)).
	pub const fn set_text_fields(&mut self, _fields: &[TextFieldFrame]) {}

	/// Turns the IME on (the default) or off for focused text input: off,
	/// keys type what the keyboard layout has on them and no IME composes.
	pub fn set_ime(&mut self, on: bool) {
		self.shared.set_ime(on);
	}

	/// Drops the composition the IME holds, committing nothing: the app
	/// committed it itself.
	pub fn end_composition(&mut self) {
		self.shared.discard_composition();
	}

	/// Plain text on the clipboard (`CF_UNICODETEXT`, line breaks as `\n`).
	pub fn clipboard_text(&self) -> Option<String> {
		clipboard::text()
	}

	/// The clipboard for a worker thread to read
	/// ([`Clipboard::detach`](crate::Clipboard::detach)): a format its owner
	/// renders on request waits on that app, so a paste reads it off the UI
	/// thread.
	pub fn clipboard_reader(&self) -> Box<dyn crate::Clipboard + Send> {
		Box::new(clipboard::GeneralClipboard)
	}

	/// Replaces the clipboard's contents with plain text. The clipboard
	/// takes it on its own thread: a copy never waits on another app.
	pub fn set_clipboard_text(&mut self, text: &str) {
		clipboard::set_text(self.shared.hwnd(), text);
	}

	/// Whether client-area animations are off (Settings → Accessibility →
	/// Visual effects → Animation effects), Chrome's
	/// `prefers-reduced-motion` on Windows.
	pub fn reduce_motion(&self) -> bool {
		self.shared.reduce_motion.get()
	}

	/// The Windows Transparency Effects switch is off. Requires
	/// `reduce-transparency`.
	#[cfg(feature = "reduce-transparency")]
	pub fn reduce_transparency(&self) -> bool {
		self.shared.reduce_transparency.get()
	}

	/// The Windows High Contrast setting.
	pub fn increase_contrast(&self) -> bool {
		self.shared.increase_contrast.get()
	}

	/// Whether Windows reports tablet posture on a device with integrated touch.
	pub fn tablet_posture(&self) -> bool {
		self.shared.tablet_posture.get()
	}

	/// Windows exposes no separate Differentiate Without Color preference here.
	pub const fn differentiate_without_color(&self) -> bool {
		false
	}

	/// Whether apps use the dark theme (Settings → Personalization → Colors).
	pub fn dark_appearance(&self) -> bool {
		self.shared.dark.get()
	}

	/// Closes every window, ending [`run`](crate::run), after the current
	/// callback returns.
	pub fn quit(&mut self) {
		self.shared.defer(Deferred::Quit);
	}

	/// This window's menu bar (`None` removes it; there is none by default)
	/// and its accelerators, which unconsumed key-downs trigger. The bar
	/// takes its height from the client area, except when installed before
	/// the window first shows (from [`App::attached`](crate::App::attached)),
	/// where the window grows to keep its content size; it is hidden in full
	/// screen, where its accelerators stay active. Alt, F10 and `&` access
	/// keys open it. Items show no [`sublabel`](crate::Action::sublabel) or
	/// [`tooltip`](crate::Action::tooltip).
	pub fn set_menu(&mut self, menu: Option<&Menu>) {
		self.shared.set_menu(menu);
	}

	/// Shows `menu` as a context menu with its top-left at `at` (view
	/// points), after the current callback returns; replaces an open one.
	/// Delivers [`Event::Menu`](crate::Event::Menu) for a chosen action
	/// (roles are performed) then
	/// [`Event::MenuClosed`](crate::Event::MenuClosed).
	pub fn popup_menu(&mut self, menu: &Menu, at: Vec2) {
		self.shared.popup_menu(menu, at.as_dvec2());
	}

	/// Closes the open context menu (Electron `closePopup`);
	/// [`Event::MenuClosed`](crate::Event::MenuClosed) follows. No-op without
	/// one.
	pub fn close_popup_menu(&mut self) {
		self.shared.close_popup_menu();
	}

	/// The Dock menu: Windows has no Dock (a no-op).
	#[cfg(feature = "tray")]
	pub const fn set_dock_menu(&mut self, _menu: Option<&Menu>) {}

	/// Lets mouse events pass through the window to whatever is below it
	/// (`on`), or has the window receive them again
	/// ([`WindowOptions::click_through`] is the initial state): the window
	/// is layered and `WS_EX_TRANSPARENT`, which hit testing passes by. The
	/// app decides per frame where it wants the mouse, such as only over its
	/// drawn shape in a [`Chrome::Bare`](crate::Chrome::Bare) window, and
	/// calls this as the pointer moves: a repeat of the current state is
	/// one style read.
	pub fn set_click_through(&mut self, on: bool) {
		let hwnd = self.shared.hwnd();
		// SAFETY: plain read of this window's extended style.
		let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
		let Some(next) = accessory::click_through(ex_style, on) else {
			return;
		};
		// SAFETY: restyles this thread's window; hit testing reads the style
		// live, so no frame change is needed.
		unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next as isize) };
		if ex_style & accessory::WS_EX_LAYERED == 0 {
			frame::show_layered(hwnd);
		}
	}

	/// This window's notification-area icon (`None` removes it; removed when
	/// the window closes). A left click (or keyboard selection) delivers
	/// [`Event::TrayClick`](crate::Event::TrayClick); a right click opens
	/// the tray's menu, or delivers the click without one. Windows shows the
	/// application icon without [`Tray::icon`] and no
	/// [`Tray::title`].
	#[cfg(feature = "tray")]
	pub fn set_tray(&mut self, tray: Option<&Tray>) {
		self.shared.set_tray(tray);
	}

	/// Whether an assistive technology is reading this window: a UI
	/// Automation or MSAA client (Narrator, NVDA, JAWS, Inspect, …) asked for
	/// the window's provider (`WM_GETOBJECT`), and
	/// [`Event::AccessibilityActive(true)`](crate::Event::AccessibilityActive)
	/// follows. UI Automation never reports clients leaving, so it stays
	/// `true` and `AccessibilityActive(false)` never arrives.
	pub fn accessibility_active(&self) -> bool {
		self.shared.a11y.active()
	}

	/// Replaces or amends this window's accessibility tree: an AccessKit
	/// update whose node bounds are in view points (top-left origin, the same
	/// space as [`Event`](crate::Event) positions) and whose root is the
	/// window node. The host scales the root node by [`scale`](Self::scale)
	/// into the client pixels UI Automation works in and raises the resulting
	/// UI Automation events before returning. Ignored while inactive, and
	/// after activation until an update carries the full tree
	/// ([`TreeUpdate::tree`](accesskit::TreeUpdate::tree) set).
	pub fn update_accessibility(&mut self, update: accesskit::TreeUpdate) {
		self.shared.a11y.update(update, self.shared.scale.get());
	}

	/// Answers the [`Event::DragEnter`](crate::Event::DragEnter)/
	/// [`Event::DragOver`](crate::Event::DragOver) being handled: the
	/// operation a drop here would perform, or `None` to reject (the answer
	/// for any event the app leaves unanswered). An operation outside the
	/// event's `allowed` set rejects. No-op outside those events.
	///
	/// The answer is OLE's reply (`DROPEFFECT`) to the same `IDropTarget`
	/// call. OLE also calls while nothing changes; those calls, and any that
	/// arrive while the app is mid-callback (the event is then queued), get
	/// the drag's previous answer.
	pub fn set_drop_operation(&mut self, op: Option<DropOp>) {
		self.shared.drag.set_answer(op);
	}

	/// Drags `data` out of the window, starting from the pointer press or
	/// drag being handled (no-op otherwise): `image` follows the pointer,
	/// held at its point (image points from its top-left; a small default
	/// image when `None`); `allowed` is what targets may do. Runs after the
	/// callback returns; ends with
	/// [`Event::DragEnded`](crate::Event::DragEnded).
	///
	/// Files travel as `CF_HDROP` (absolute paths), text as
	/// `CF_UNICODETEXT` (the URLs, one per line, when there is no text) and
	/// the first URL as `UniformResourceLocatorW`, on a shell data object
	/// whose image the shell draws over targets that show drag images
	/// (Explorer, this window). OLE's modal drag loop (`DoDragDrop`) takes
	/// the mouse: releasing the buttons drops, Esc cancels. It swallows the
	/// release, which arrives as [`Event::PointerUp`](crate::Event::PointerUp)
	/// (at the pointer) right before `DragEnded`. Drags over this window
	/// meanwhile arrive as drag events like any other. Only mouse presses
	/// start drags: the call is ignored during a pen or touch press.
	pub fn start_drag(&mut self, data: &DragData, image: Option<(&Image, Vec2)>, allowed: DragOps) {
		self
			.shared
			.start_drag(data, image.map(|(image, at)| (image, at.as_dvec2())), allowed);
	}

	/// Shows an open-file (or folder) dialog: the shell's `IFileOpenDialog`,
	/// modal and owned by the window, after the current callback returns
	/// (its modal loop keeps the window painting and delivering events).
	/// Answers with [`Event::Dialog`](crate::Event::Dialog)
	/// ([`DialogResult::Open`](crate::DialogResult::Open), no blobs; empty
	/// when canceled or the dialog failed). [`Pick::Both`](crate::Pick::Both)
	/// picks files; [`OpenDialog::message`] is not shown; hidden files are
	/// listed with their protected system neighbors
	/// (`FOS_FORCESHOWHIDDEN`).
	pub fn open_dialog(&mut self, dialog: &OpenDialog) -> DialogId {
		self.request(Kind::Open(dialog.clone()))
	}

	/// Shows a save dialog (`IFileSaveDialog`, which confirms replacing an
	/// existing file) after the current callback returns; answers with
	/// [`DialogResult::Save`](crate::DialogResult::Save). The first filter's
	/// first extension is appended to names typed without one;
	/// [`SaveDialog::message`] is not shown.
	pub fn save_dialog(&mut self, dialog: &SaveDialog) -> DialogId {
		self.request(Kind::Save(dialog.clone()))
	}

	/// [`save_dialog`](Self::save_dialog), then writes `contents` to the
	/// chosen file on the window's thread; answers with
	/// [`DialogResult::Written`](crate::DialogResult::Written).
	pub fn save_file(&mut self, dialog: &SaveDialog, contents: Contents) -> DialogId {
		self.request(Kind::SaveFile(dialog.clone(), contents))
	}

	/// Shows a message box after the current callback returns: a task dialog
	/// (custom buttons in order with `&` access keys, the default button,
	/// the checkbox as its verification checkbox; Escape and the close button
	/// only with a [`cancel`](MessageBox::cancel) button, choosing it),
	/// titled with the window's title when untitled. Answers with
	/// [`DialogResult::Message`](crate::DialogResult::Message).
	///
	/// Task dialogs need Common Controls 6, which the host activates from a
	/// temporary manifest on first use. Where that fails the box falls back
	/// to `MessageBoxW` with system-labeled buttons: OK for one button,
	/// OK/Cancel for two whose second cancels, Yes/No for two, Yes/No/Cancel
	/// for three (more are unreachable), and no checkbox (it reports its
	/// initial state).
	pub fn message_box(&mut self, message: &MessageBox) -> DialogId {
		self.request(Kind::Message(message.clone()))
	}

	/// Whether the identified native dialog is running on this window.
	pub fn dialog_showing(&self, id: DialogId) -> bool {
		dialog::is_showing(self.shared.hwnd(), id)
	}

	/// Ends a showing COM picker or task dialog; its normal result follows.
	/// The legacy `MessageBoxW` fallback cannot be answered this way.
	pub fn answer_dialog(
		&mut self,
		id: DialogId,
		answer: crate::DialogResponse<'_>,
	) -> Result<(), HostError> {
		dialog::answer(self.shared.hwnd(), id, answer)
	}

	/// Queues a dialog to run after the current callback.
	fn request(&self, kind: Kind) -> DialogId {
		let request = Request::new(kind);
		let id = request.id();
		self.shared.defer(Deferred::Dialog(Box::new(request)));
		id
	}

	/// Opens `url` with the app registered for its scheme
	/// (`ShellExecuteExW`'s `open` verb). Text without a URL scheme is
	/// refused rather than run.
	pub fn open_url(&mut self, url: &str) -> Result<(), HostError> {
		shell::open_url(self.shared.hwnd(), url)
	}

	/// Opens `path` with its default app (folders in Explorer; programs
	/// run).
	pub fn open_path(&mut self, path: &Path) -> Result<(), HostError> {
		shell::open_path(self.shared.hwnd(), path)
	}

	/// Opens an Explorer window on `path`'s folder with `path` selected.
	pub fn reveal_path(&mut self, path: &Path) -> Result<(), HostError> {
		shell::reveal(path)
	}

	/// Moves `path` to the Recycle Bin, without confirmation or progress UI
	/// (`IFileOperation`). Items the Recycle Bin cannot hold would be deleted
	/// permanently: the shell asks first, and declining fails (the free
	/// [`trash`](stencil_os::trash::trash), owned by this window).
	pub fn trash_path(&mut self, path: &Path) -> Result<(), HostError> {
		let owner = Some(self.shared.hwnd());
		crate::host_trash::host_result(stencil_os::trash::trash_owned(owner, &[path.to_path_buf()]))
	}

	/// Shows the Windows share sheet for `data` once the current callback
	/// returns (`IDataTransferManagerInterop::ShowShareUIForWindow`).
	/// Windows places the sheet itself, so `anchor` is unused. The package
	/// carries the title (the app's name without one: Windows requires a
	/// title), the text with every URL after the first on its own line, the
	/// first URL as the web link and the files as storage items.
	///
	/// [`Event::ShareFinished`](crate::Event::ShareFinished) follows: the
	/// display name of the app the user picked (`share` when Windows names
	/// none), or `None` when the sheet is dismissed (reported by Windows 11;
	/// on Windows 10, when the window is activated again without a pick) or
	/// fails to open. A share started while another is open ends the
	/// earlier one with `None`.
	///
	/// # Errors
	///
	/// [`HostError::Unsupported`] before Windows 10;
	/// [`HostError::Failed`] for empty `data` or when `WinRT` refuses. No
	/// event follows an error.
	#[cfg(feature = "share")]
	pub fn share(&mut self, data: &ShareData, _anchor: Rect) -> Result<(), HostError> {
		self.shared.share(data)
	}

	/// Plays the default system sound (`MessageBeep`).
	pub fn beep(&mut self) {
		shell::beep();
	}

	/// Posts a toast notification (title, body, action buttons; no
	/// subtitle), replacing this window's toast with the same id. Clicks
	/// arrive as [`Event::NotificationClicked`](crate::Event::NotificationClicked)
	/// while the app runs; the window's toasts are removed when it closes.
	///
	/// The first post registers the process's `AppUserModelID`
	/// (the [`app_identity`](crate::app_identity) id) for the user, named
	/// after the app (the window's initial title). Windows asks no
	/// permission: when the user turned the app's notifications off, posts
	/// succeed and show nothing. `Err` when `WinRT` fails.
	#[cfg(feature = "notifications")]
	pub fn notify(&mut self, notification: &Notification) -> Result<(), HostError> {
		let shared = &self.shared;
		shared
			.toasts
			.post(shared.hwnd(), shared.app_name(), notification)
	}

	/// Removes this window's toast `id` from the screen and the notification
	/// center; no-op without one.
	#[cfg(feature = "notifications")]
	pub fn remove_notification(&mut self, id: &str) {
		self.shared.toasts.remove(self.shared.hwnd(), id);
	}

	/// Registers with the system's push service. No-op: a Windows app is
	/// not reached by remote notifications, so no
	/// [`Event::PushToken`](crate::Event::PushToken) follows.
	#[cfg(feature = "notifications")]
	pub const fn register_push(&mut self) {}

	/// Replaces the keys pushed payloads are opened with. No-op: nothing is
	/// pushed to a Windows app.
	#[cfg(feature = "notifications")]
	pub const fn set_push_keys(&mut self, _keys: &[crate::PushKey]) {}

	/// Whether live surfaces can show. Never: Windows has none.
	#[cfg(feature = "notifications")]
	pub const fn live_activities(&self) -> bool {
		false
	}

	/// Shows the live surface `activity`, or updates it when it runs.
	/// Always [`LiveActivityError::Unsupported`](crate::LiveActivityError)
	/// on Windows.
	#[cfg(feature = "notifications")]
	pub const fn live_activity(
		&mut self,
		_activity: &crate::LiveActivity,
	) -> Result<(), crate::LiveActivityError> {
		Err(crate::LiveActivityError::Unsupported)
	}

	/// Ends the live surface `id`. No-op: a Windows app shows none.
	#[cfg(feature = "notifications")]
	pub const fn end_live_activity(
		&mut self,
		_id: &str,
		_state: Option<&str>,
		_end: crate::LiveActivityEnd,
	) {
	}

	/// Every flavor on the clipboard: text (`CF_UNICODETEXT`, `\n` line
	/// breaks), the HTML fragment (`HTML Format`), the image (a `PNG` when
	/// offered, else the `CF_DIBV5` bitmap; straight alpha, scale 1) and
	/// files (`CF_HDROP`). Empty when the clipboard cannot be opened.
	pub fn clipboard(&self) -> ClipboardData {
		clipboard::read(true)
	}

	/// Every flavor on the clipboard but the image, left `None`: what a
	/// paste that hands the picture on as it was copied reads
	/// ([`Clipboard::data_undecoded`](crate::Clipboard::data_undecoded)).
	///
	/// Windows: [`Self::clipboard`] without reading or decoding the image.
	pub fn clipboard_undecoded(&self) -> ClipboardData {
		clipboard::read(false)
	}

	/// The type names present on the clipboard, distinct, in pasteboard
	/// order: what to look up prefixed types in before
	/// [`Self::clipboard_flavors`].
	///
	/// Windows: the names of the registered formats on the clipboard
	/// (`EnumClipboardFormats`, formats from `0xC000` on, by
	/// `GetClipboardFormatNameW`); predefined formats such as
	/// `CF_UNICODETEXT` have no name and are left out. Empty when the
	/// clipboard cannot be opened.
	pub fn clipboard_types(&self) -> Vec<String> {
		clipboard::types()
	}

	/// The raw bytes of each of `types` present on the clipboard, in
	/// pasteboard order (the first occurrence of each type wins; absent types
	/// are skipped).
	///
	/// Windows: `types` are registered format names (matched without case,
	/// like Windows does), read as the bytes of their global memory blocks
	/// (which may run past what the writer stored: `GlobalSize` rounds up).
	/// Empty when the clipboard cannot be opened.
	pub fn clipboard_flavors(&self, types: &[&str]) -> Vec<(String, Vec<u8>)> {
		clipboard::flavors(types)
	}

	/// Replaces the clipboard with `data`'s flavors (empty data clears it):
	/// text, HTML (as `CF_HTML`), the image (`PNG`, `CF_DIBV5` and `CF_DIB`),
	/// files (`CF_HDROP`) and custom flavors (as formats registered by their
	/// names). The clipboard takes it on its own thread: a copy never waits
	/// on another app.
	pub fn set_clipboard(&mut self, data: &ClipboardData) {
		clipboard::write(self.shared.hwnd(), data);
	}

	/// Shows `text` as the taskbar button's badge (`None` or empty text
	/// removes it): an overlay icon, a red disc with the text in white bold
	/// drawn for the window's DPI (shrunk to fit, so only a few characters
	/// stay legible), which screen readers announce as the text. Shown once
	/// the taskbar has created the window's button, and again after Explorer
	/// restarts.
	pub fn set_badge(&mut self, text: Option<&str>) {
		self.shared.taskbar.set_badge(self.shared.hwnd(), text);
	}

	/// Windows always supports runtime window and taskbar icon updates.
	pub const fn app_icon_supported(&self) -> bool {
		true
	}

	/// Sets the window's title-bar and taskbar icon to `choice` (`None`
	/// restores the primary app icon).
	pub fn set_app_icon(&mut self, choice: Option<&crate::AppIconChoice>) {
		let png = choice.filter(|c| !c.png.is_empty()).map(|c| c.png);
		self.shared.icons.set_override(self.shared.hwnd(), png);
	}

	/// Flashes the taskbar button while the window is not in the foreground
	/// (`FlashWindowEx`): until it comes to the foreground (`critical`), or
	/// three times, after which the button stays highlighted until the
	/// window is activated.
	pub fn request_attention(&mut self, critical: bool) {
		taskbar::flash(self.shared.hwnd(), critical);
	}

	/// Sets the taskbar button's progress indicator (`ITaskbarList3`):
	/// [`Progress::Error`] shows red, [`Progress::Paused`] yellow. Shown once
	/// the taskbar has created the window's button, and again after Explorer
	/// restarts.
	pub fn set_progress(&mut self, progress: Progress) {
		self
			.shared
			.taskbar
			.set_progress(self.shared.hwnd(), progress);
	}

	/// Sets the window title (caption, taskbar button, Alt+Tab). Role labels
	/// and the About box keep the app name from
	/// [`WindowOptions::title`](crate::WindowOptions::title).
	pub fn set_title(&mut self, title: &str) {
		taskbar::set_title(self.shared.hwnd(), title);
	}

	/// The file the window represents (the macOS title-bar proxy icon):
	/// Windows has no such affordance (a no-op).
	pub const fn set_represented_path(&mut self, _path: Option<&Path>) {}

	/// Whether the document has unsaved changes (the macOS close-button
	/// dot): Windows has no such indicator (a no-op).
	pub const fn set_edited(&mut self, _edited: bool) {}

	/// Records `path` as recently used (`SHAddToRecentDocs`): Explorer's
	/// Recent items and, when the app is registered to open the file's type,
	/// the Recent category of the app's Jump List.
	pub fn add_recent_document(&mut self, path: &Path) {
		taskbar::add_recent_document(path);
	}

	/// Clears the Recent and Frequent categories of the app's Jump List
	/// (`IApplicationDestinations`); Explorer's Recent items belong to the
	/// user and stay.
	pub fn clear_recent_documents(&mut self) {
		taskbar::clear_recent_documents();
	}

	/// Registers a system-wide shortcut (`RegisterHotKey`): pressing it in any
	/// app delivers [`Event::GlobalShortcut`](crate::Event::GlobalShortcut)
	/// to this window, once per press (held keys do not repeat it), until
	/// it is unregistered or the window closes. Modifiers resolve as for
	/// menu accelerators on PCs (the shortcut key and Ctrl are Ctrl, Meta the
	/// Windows key); characters other than letters and digits use the key
	/// the current keyboard layout types them with, plus the modifiers that
	/// needs (`CmdOrCtrl+Plus` is Ctrl+Shift+= on US layouts). Registering
	/// one this window holds is a no-op.
	///
	/// Fails with [`HostError::Failed`] when another application (or Windows)
	/// holds the combination, and with [`HostError::Unsupported`] for a key
	/// the layout cannot type.
	pub fn register_global_shortcut(&mut self, accelerator: Accelerator) -> Result<(), HostError> {
		self
			.shared
			.shortcuts
			.register(self.shared.hwnd(), accelerator)
	}

	/// Unregisters a global shortcut of this window (a no-op for one it does
	/// not hold).
	pub fn unregister_global_shortcut(&mut self, accelerator: Accelerator) {
		self
			.shared
			.shortcuts
			.unregister(self.shared.hwnd(), accelerator);
	}

	/// Seconds since the user's last keyboard or mouse input in this session
	/// (`GetLastInputInfo`).
	pub fn idle_seconds(&self) -> Option<f64> {
		system::idle_seconds()
	}

	/// The accent color (Settings → Personalization → Colors), opaque;
	/// changes arrive as [`Event::AccentColor`](crate::Event::AccentColor).
	pub fn accent_color(&self) -> Option<stencil_color::Rgba> {
		system::accent_color()
	}

	/// The connected displays, primary first; additions, removals, moves,
	/// resolution, scale and taskbar changes arrive as
	/// [`Event::DisplaysChanged`](crate::Event::DisplaysChanged). Frames are
	/// in screen points: each monitor's pixels divided by its own scale, from
	/// the primary monitor's top-left, so monitors of different scales may
	/// leave gaps or overlap.
	pub fn displays(&self) -> Vec<Display> {
		self.shared.system.displays().to_vec()
	}

	/// The pointer's position in screen points (the space of
	/// [`displays`](Self::displays)).
	pub fn cursor_position(&self) -> Option<Vec2> {
		system::cursor_position().map(|p| p.as_vec2())
	}

	/// Keeps the system (with [`KeepAwake::Display`], also the display) from
	/// sleeping for idleness while `Some`; `None` lets it sleep again
	/// (`SetThreadExecutionState` on the window's thread).
	pub fn prevent_sleep(&mut self, keep: Option<KeepAwake>) {
		system::prevent_sleep(keep);
	}

	/// Turns the global input monitor on or off for this window: while on,
	/// every key down and wheel turn anywhere on the desktop arrives as
	/// [`Event::GlobalInput`](crate::Event::GlobalInput) (without the key's
	/// identity, wheel notches scrolled as this window's own); closing the
	/// window turns it off.
	///
	/// Windows: low-level keyboard and mouse hooks on a thread of their own
	/// (no permission needed); they miss input to elevated windows and the
	/// secure desktop.
	#[cfg(feature = "global-input")]
	pub fn set_input_monitor(&mut self, on: bool) {
		global_input::set(self.shared.hwnd(), on);
	}

	/// Hides keystrokes from other processes while `on` (macOS Secure
	/// Keyboard Entry). No-op: Windows cannot refuse other processes'
	/// low-level keyboard hooks.
	pub const fn set_secure_input(&mut self, _on: bool) {}

	/// Embeds a web view loading `url` (nothing while empty) at `rect` (view
	/// points) over the app's surface; what it does arrives as
	/// [`Event::WebView`](crate::Event::WebView) under the returned id.
	///
	/// Windows: a `WebView2` controller in a child window, created
	/// asynchronously (calls meanwhile apply once it exists); without the
	/// `WebView2` runtime, [`WebViewEvent::Failed`](crate::WebViewEvent::Failed)
	/// follows. Every page keeps its data in the app's one `WebView2` user
	/// data folder (`store` is not honored) and loads directly: `WebView2`
	/// sets a proxy for a whole browser process, not a view (`proxy` is not
	/// honored either). Where WPE WebKit is installed (`~/.o2/lib/abkit`),
	/// and with `STENCIL_WEBKIT=agent` or `=wpe`, the app's pages are drawn
	/// by it instead ([`wpe`]): in an `ABHost.exe` child process (which
	/// honors `store`, not `proxy`), or with `wpe` in this one (which honors
	/// both); any other value keeps `WebView2`. A web view whose page WPE
	/// WebKit cannot serve (no engine loads, ABKit was given up) becomes a
	/// `WebView2` one after all ([`recover_webview`](Self::recover_webview)).
	/// A page that plays video or audio (`needs`) is `WebView2`'s while its
	/// runtime is installed, unless the installed WPE WebKit build plays media
	/// ([`wpe::draws`]).
	#[cfg(feature = "webview")]
	pub fn create_webview(
		&mut self,
		url: &str,
		rect: Rect,
		store: crate::WebStore<'_>,
		proxy: Option<crate::WebProxy<'_>>,
		needs: crate::WebNeeds,
	) -> WebViewId {
		let id = WebViewId::next();
		if wpe::draws(needs) {
			self
				.shared
				.wpe
				.create(id, &self.shared, url, rect.as_drect(), store, proxy);
		} else {
			self
				.shared
				.webviews
				.create(id, &self.shared, url, rect.as_drect());
		}
		id
	}

	/// Recovers web view `id` from a failure of its page that was WPE
	/// WebKit's, not the page's ([`wpe::Views::recover`]): the page opens
	/// again in a new `ABHost`, or the view becomes a `WebView2` one loading
	/// its address, placed, styled, shown and stacked as it was. Whether it
	/// did: the failure is then not the app's to hear (the window's
	/// [`dispatch`](Shared::dispatch) drops it).
	#[cfg(feature = "webview")]
	pub(crate) fn recover_webview(&self, id: WebViewId) -> bool {
		let shared = &self.shared;
		let Some(recovery) = shared.wpe.recover(shared, id) else {
			return false;
		};
		if let wpe::Recovery::Moved(moved) = recovery {
			let webviews = &shared.webviews;
			webviews.create(id, shared, &moved.url, moved.rect);
			webviews.set_popups(id, moved.popups);
			webviews.update(shared, id, moved.rect, Some(moved.look));
			webviews.restack(id, moved.above);
			webviews.set_visible(shared, id, moved.visible);
			if moved.focused {
				webviews.focus(shared, id, true);
			}
		}
		true
	}

	/// Readies `store` for a page about to load `url` (nothing for a
	/// private store, whose pages each have their own): `ABHost` connects
	/// to its server (TCP, and TLS for `https`), WPE WebKit in this process
	/// connects or looks its host up. `WebView2` offers apps no connecting
	/// ahead of a page: nothing while it draws them.
	#[cfg(feature = "webview")]
	pub fn warm_web(&mut self, store: crate::WebStore<'_>, url: &str) {
		wpe::Views::warm(store, url);
	}

	/// Erases `store`'s website data where WPE WebKit keeps it ([`wpe`]).
	/// `WebView2` keeps every page in the app's one user data folder
	/// ([`Self::create_webview`]), and apps offer no erasing of it there.
	#[cfg(feature = "webview")]
	pub fn clear_web_data(&mut self, store: crate::WebStore<'_>) {
		self.shared.wpe.clear(store);
	}

	/// Runs `op` on web view `id`'s page ([`WebCall`](crate::WebCall)),
	/// driving it from now on (the `webcall` module); `None` when the answer
	/// follows as [`WebViewEvent::Answer`](crate::WebViewEvent::Answer) with
	/// `call`. Calls made before the page's controller exists wait for it.
	/// Every call is answered; frames another process renders (cross-site
	/// frames under site isolation) are out of reach of
	/// [`WebCall::Eval`](crate::WebCall::Eval) and post no messages, and
	/// [`WebCall::Credentials`](crate::WebCall::Credentials) answers HTTP
	/// basic authentication only.
	#[cfg(feature = "webview-drive")]
	pub fn webview_call(
		&mut self,
		id: WebViewId,
		call: u64,
		op: crate::WebCall,
	) -> Option<Result<crate::WebAnswer, String>> {
		if self.shared.wpe.has(id) {
			return self.shared.wpe.call(&self.shared, id, call, op);
		}
		self.shared.webviews.call(&self.shared, id, call, op)
	}

	/// Shows or hides web view `id`; hiding it gives focus back to the
	/// window.
	#[cfg(feature = "webview")]
	pub fn set_webview_visible(&mut self, id: WebViewId, visible: bool) {
		self
			.shared
			.defer(Deferred::Web(WebMutation::Visible(id, visible)));
	}

	/// Lets web view `id`'s page open the popups the user asks it for (a
	/// click that ends in a `window.open` with a size or position) in windows
	/// of `WebView2`'s own, unreported, where they keep their
	/// `window.opener`; off (the default), they are reported as any new window
	/// is ([`WebViewEvent::NewWindow`](crate::WebViewEvent::NewWindow)). A
	/// page WPE WebKit draws always reports them.
	#[cfg(feature = "webview")]
	pub fn set_webview_popups(&mut self, id: WebViewId, on: bool) {
		if self.shared.wpe.has(id) {
			return self.shared.wpe.set_popups(id, on);
		}
		self.shared.webviews.set_popups(id, on);
	}

	/// Loads `url` in web view `id`.
	#[cfg(feature = "webview")]
	pub fn webview_navigate(&mut self, id: WebViewId, url: &str) {
		if self.shared.wpe.has(id) {
			return self.shared.wpe.navigate(id, url);
		}
		self.shared.webviews.navigate(id, url);
	}

	/// Moves web view `id` through its history, reloads or stops it.
	#[cfg(feature = "webview")]
	pub fn webview_go(&mut self, id: WebViewId, nav: WebNav) {
		if self.shared.wpe.has(id) {
			return self.shared.wpe.go(id, nav);
		}
		self.shared.webviews.go(id, nav);
	}

	/// Carries Edit command `command` (Undo, Redo, Cut, Copy, Paste, Select
	/// All) out in web view `id`'s page as its key would, through the
	/// system clipboard: a row of the context menu an ABKit page asked for
	/// ([`WebViewEvent::ContextMenu`](crate::WebViewEvent::ContextMenu)),
	/// which the app shows. `WebView2`'s pages show their own menu and take
	/// nothing here.
	#[cfg(feature = "webview")]
	pub fn webview_edit(&mut self, id: WebViewId, command: EditCommand) {
		if self.shared.wpe.has(id) {
			self.shared.wpe.edit(&self.shared, id, command);
		}
	}

	/// Gives web view `id` keyboard focus (`true`), or hands it back to the
	/// app's surface.
	#[cfg(feature = "webview")]
	pub fn focus_webview(&mut self, id: WebViewId, focus: bool) {
		self
			.shared
			.defer(Deferred::Web(WebMutation::Focus(id, focus)));
	}

	/// Removes web view `id`.
	#[cfg(feature = "webview")]
	pub fn destroy_webview(&mut self, id: WebViewId) {
		self.shared.defer(Deferred::Web(WebMutation::Destroy(id)));
	}

	/// Moves web view `id` to `rect` (view points) and, with `look`, gives
	/// it in the same placement its container window's region (corner
	/// radii, the clip and holes, aliased) and input (disabled while the
	/// page takes none, so clicks and the wheel reach the app's window). An
	/// HWND can be neither transformed nor translucent: such a page hides
	/// ([`webview_transforms`](Self::webview_transforms),
	/// [`webview_alpha`](Self::webview_alpha)).
	#[cfg(feature = "webview")]
	pub fn place_webview(&mut self, id: WebViewId, rect: Rect, look: Option<&crate::WebViewLook>) {
		self.shared.defer(Deferred::Web(WebMutation::Place(
			id,
			rect,
			look.map(|l| Rc::new(l.clone())),
		)));
	}

	/// Stacks the web views in `order`, back to front (`SetWindowPos`);
	/// views it leaves out go behind.
	#[cfg(feature = "webview")]
	pub fn order_webviews(&mut self, order: &[WebViewId]) {
		self
			.shared
			.defer(Deferred::Web(WebMutation::Order(order.to_vec())));
	}

	/// Takes a still of web view `id`'s page (`CapturePreview`, or WPE
	/// WebKit's frame or its host process's capture), delivered as
	/// [`WebViewEvent::Snapshot`](crate::WebViewEvent::Snapshot).
	#[cfg(feature = "webview")]
	pub fn webview_snapshot(&mut self, id: WebViewId) {
		if self.shared.wpe.has(id) {
			return self.shared.wpe.snapshot(&self.shared, id);
		}
		self.shared.webviews.snapshot(&self.shared, id);
	}

	/// Opens web view `id`'s Web Inspector in a window of its own (`None`,
	/// also when there is no such view), or says where it is instead.
	///
	/// Windows: `WebView2`'s `DevTools` window (Microsoft Edge's).
	#[cfg(feature = "webview")]
	pub fn inspect_webview(&mut self, id: WebViewId) -> Option<crate::WebInspector> {
		if self.shared.wpe.has(id) {
			return self.shared.wpe.inspect(id);
		}
		self.shared.webviews.inspect(id)
	}

	/// Whether web views move in the same displayed frame as the app's
	/// surface: no, child windows move when placed (apps show stills during
	/// motion).
	#[cfg(feature = "webview")]
	pub const fn webviews_in_step(&self) -> bool {
		false
	}

	/// Always `true`: a web view is made at once.
	#[cfg(feature = "webview")]
	pub const fn webviews_ready(&self) -> bool {
		true
	}

	/// Whether a web view can show transformed: no (an HWND).
	#[cfg(feature = "webview")]
	pub const fn webview_transforms(&self) -> bool {
		false
	}

	/// Whether a web view can show translucent: no (an HWND).
	#[cfg(feature = "webview")]
	pub const fn webview_alpha(&self) -> bool {
		false
	}

	/// Whether a web view takes stills of its page
	/// ([`webview_snapshot`](Self::webview_snapshot) answers): yes.
	#[cfg(feature = "webview")]
	pub const fn webview_stills(&self) -> bool {
		true
	}

	/// Whether web view `id`'s page shows in the app's own scene (its frames
	/// come as [`WebViewEvent::Frame`](crate::WebViewEvent::Frame), its view
	/// only takes input): no, every page here shows in a view of its own
	/// above the app's.
	#[cfg(feature = "webview")]
	pub const fn webview_in_scene(&self, _id: crate::WebViewId) -> bool {
		false
	}

	/// Whether web view `id`'s page stops being presented while it is kept
	/// live out of sight ([`WebViewLook::offstage`](crate::WebViewLook::offstage)),
	/// so that it must leave that state as soon as nothing keeps it live:
	/// no, a page here draws on, muted until it shows.
	#[cfg(feature = "webview")]
	pub const fn webview_suspends(&self, _id: crate::WebViewId) -> bool {
		false
	}

	/// The time of the input message being handled (seconds on
	/// [`now`](Self::now)'s clock): `GetMessageTime`, aged against the tick
	/// count.
	pub fn event_time(&self) -> Option<f64> {
		// SAFETY: plain reads of this thread's message time and the tick
		// count.
		let (tick, message) = unsafe {
			(
				windows_sys::Win32::System::SystemInformation::GetTickCount(),
				windows_sys::Win32::UI::WindowsAndMessaging::GetMessageTime(),
			)
		};
		let age = tick.wrapping_sub(message as u32);
		Some(self.now() - f64::from(age) / 1000.0)
	}

	/// Predicted positions of the pointer move being delivered (DOM
	/// `getPredictedEvents()`): none, `WM_POINTER` predicts nothing.
	pub const fn predicted(&self) -> Vec<crate::PointerSample> {
		Vec::new()
	}

	/// A handle to this callback's window.
	pub fn window(&self) -> Window {
		Window { shared: Rc::clone(&self.shared) }
	}

	/// Opens another top-level window driven by its own `app`, exactly like
	/// the first one: `app` receives [`attached`](crate::App::attached) and
	/// its first [`resized`](crate::App::resized) +
	/// [`frame`](crate::App::frame) synchronously, before the window shows
	/// and this returns, then its own frames, events and wakes. The window
	/// stays open (and `app` alive) until it closes.
	pub fn open_window(&mut self, options: WindowOptions, app: impl App) -> Window {
		Window { shared: window::open(&options, Box::new(app)) }
	}
}

/// A handle to an open window, from [`Host::window`] or
/// [`Host::open_window`]. Main-thread only.
///
/// Native window mutations requested from an app callback run in order after
/// the outermost callback, even when they target a different window.
#[derive(Clone)]
pub struct Window {
	/// The window's state.
	shared: Rc<Shared>,
}

#[cfg(feature = "webview")]
pub(super) enum WebMutation {
	Place(WebViewId, Rect, Option<Rc<crate::WebViewLook>>),
	Order(Vec<WebViewId>),
	Visible(WebViewId, bool),
	Focus(WebViewId, bool),
	Destroy(WebViewId),
}

#[cfg(feature = "webview")]
impl WebMutation {
	pub(super) fn apply(self, shared: &Shared) {
		match self {
			Self::Place(id, rect, look) if shared.wpe.has(id) => {
				shared.wpe.update(shared, id, rect.as_drect(), look)
			},
			Self::Place(id, rect, look) => shared.webviews.update(shared, id, rect.as_drect(), look),
			Self::Order(order) => {
				shared.wpe.order(&order);
				shared.webviews.order(&order);
			},
			Self::Visible(id, on) if shared.wpe.has(id) => shared.wpe.set_visible(shared, id, on),
			Self::Visible(id, on) => shared.webviews.set_visible(shared, id, on),
			Self::Focus(id, on) if shared.wpe.has(id) => shared.wpe.focus(shared, id, on),
			Self::Focus(id, on) => shared.webviews.focus(shared, id, on),
			Self::Destroy(id) if shared.wpe.has(id) => shared.wpe.destroy(shared, id),
			Self::Destroy(id) => shared.webviews.destroy(shared, id),
		}
	}
}

/// Changes that can synchronously deliver activation and focus messages.
pub(super) enum WindowAction {
	Show(bool),
	Hide,
	MakeKey,
	ResignKey,
}

impl WindowAction {
	pub(super) fn apply(self, shared: Rc<Shared>) {
		let window = Window { shared };
		match self {
			Self::Show(activate) => window.show_now(activate),
			Self::Hide => window.hide_now(),
			Self::MakeKey => window.make_key_now(),
			Self::ResignKey => window.resign_key_now(),
		}
	}
}

impl Window {
	/// Shows the window: `activate` also restores it when minimized and
	/// brings it to the foreground with the keyboard; otherwise it shows
	/// without activating. A window maximized before it ever showed
	/// ([`Shared::maximize`]) shows maximized when activated.
	pub fn show(&self, activate: bool) {
		self
			.shared
			.defer(Deferred::Window(WindowAction::Show(activate)));
	}

	fn show_now(&self, activate: bool) {
		if !self.is_open() {
			return;
		}
		let hwnd = self.shared.hwnd();
		// SAFETY: show-state and foreground changes of this thread's window.
		unsafe {
			if !activate {
				ShowWindow(hwnd, SW_SHOWNA);
				return;
			}
			ShowWindow(
				hwnd,
				if IsIconic(hwnd) != 0 {
					SW_RESTORE
				} else if self.shared.take_show_maximized() {
					SW_SHOWMAXIMIZED
				} else {
					SW_SHOW
				},
			);
			SetForegroundWindow(hwnd);
		}
	}

	/// Hides the window (it stays open).
	pub fn hide(&self) {
		self.shared.defer(Deferred::Window(WindowAction::Hide));
	}

	fn hide_now(&self) {
		if self.is_open() {
			// SAFETY: plain show-state change of this thread's window.
			unsafe { ShowWindow(self.shared.hwnd(), SW_HIDE) };
		}
	}

	/// Gives the window the keyboard: [`show`](Self::show) with activation,
	/// remembering the window it took the foreground from for
	/// [`resign_key`](Self::resign_key). A
	/// [`non_activating`](crate::WindowOptions::non_activating) window
	/// activates too: the system lets the app take the foreground right after
	/// the user's input reached it (a click on the window).
	pub fn make_key(&self) {
		self.shared.defer(Deferred::Window(WindowAction::MakeKey));
	}

	fn make_key_now(&self) {
		if !self.is_open() {
			return;
		}
		// SAFETY: plain query of the foreground window.
		let foreground = unsafe { GetForegroundWindow() };
		if !foreground.is_null() && foreground != self.shared.hwnd() {
			self.shared.resign_to.set(foreground);
		}
		self.show_now(true);
	}

	/// Gives the keyboard back after [`make_key`](Self::make_key): while the
	/// window has the foreground, the window it took it from gets it back
	/// (else the desktop), so the user's app takes typing again.
	pub fn resign_key(&self) {
		self.shared.defer(Deferred::Window(WindowAction::ResignKey));
	}

	fn resign_key_now(&self) {
		if !self.is_open() {
			return;
		}
		let hwnd = self.shared.hwnd();
		let previous = self.shared.resign_to.replace(std::ptr::null_mut());
		// SAFETY: plain window queries, and a foreground change the app may
		// make while it has the foreground.
		unsafe {
			if GetForegroundWindow() != hwnd {
				return;
			}
			let back =
				if !previous.is_null() && IsWindow(previous) != 0 && IsWindowVisible(previous) != 0 {
					previous
				} else {
					GetShellWindow()
				};
			if !back.is_null() {
				SetForegroundWindow(back);
			}
		}
	}

	/// The window frame in screen points (the space of
	/// [`Host::displays`] and [`Host::cursor_position`]); empty once closed.
	pub fn frame(&self) -> Rect {
		if self.is_open() {
			system::window_frame(self.shared.hwnd()).as_rect()
		} else {
			Rect::default()
		}
	}

	/// Moves and resizes the window frame (screen points; pixels at the
	/// scale of the display under it).
	pub fn set_frame(&self, frame: Rect) {
		self.shared.defer(Deferred::Frame(frame.as_drect()));
	}

	/// Moves the top-left corner in screen points, preserving any queued resize.
	pub fn set_position(&self, at: Vec2) {
		self.shared.defer(Deferred::Position(at.as_dvec2()));
	}

	/// Whether the window is open, shown and not minimized.
	pub fn is_visible(&self) -> bool {
		let hwnd = self.shared.hwnd();
		// SAFETY: plain queries of this thread's window.
		self.is_open() && unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 }
	}

	/// Whether the window is still open.
	pub fn is_open(&self) -> bool {
		self.shared.is_open()
	}

	/// Schedules a [`frame`](crate::App::frame) of this window's app.
	pub fn request_frame(&self) {
		self.shared.request_frame();
	}

	/// Asks the window to close as its close button would: its app may keep
	/// it open ([`Event::CloseRequested`](crate::Event::CloseRequested)).
	pub fn request_close(&self) {
		if self.is_open() {
			// SAFETY: posting to this thread's window.
			unsafe { PostMessageW(self.shared.hwnd(), WM_CLOSE, 0, 0) };
		}
	}

	/// A handle other threads use to wake this window's app.
	pub fn proxy(&self) -> Proxy {
		Proxy { hwnd: self.shared.hwnd() as isize, queued: Arc::clone(&self.shared.wake_queued) }
	}
}

impl std::fmt::Debug for Window {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Window")
			.field("open", &self.is_open())
			.finish()
	}
}

/// Wakes the app on the window's thread from any thread. Calls coalesce
/// until [`App::wake`](crate::App::wake) starts; a wake during that callback
/// schedules another delivery.
#[derive(Clone)]
pub struct Proxy {
	/// The window handle (window handles are process-global).
	hwnd:   isize,
	/// A wake waits for delivery; shared by every proxy of the window.
	queued: Arc<AtomicBool>,
}

impl Proxy {
	/// Schedules [`App::wake`](crate::App::wake) on the window's thread.
	pub fn wake(&self) {
		if self.queued.swap(true, Ordering::AcqRel) {
			return;
		}
		// SAFETY: posting to a window handle is thread-safe; after the window
		// is gone the call fails harmlessly.
		if unsafe { PostMessageW(self.hwnd as _, WM_WAKE, 0, 0) } == 0 {
			self.queued.store(false, Ordering::Release);
		}
	}
}

impl std::fmt::Debug for Proxy {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("Proxy")
	}
}
