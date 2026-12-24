//! [`Host`]: the app's handle to its window (on a Wayland compositor or an
//! X server) and host services; [`Window`] and [`Proxy`] handles.

use std::{path::Path, rc::Rc, sync::Arc};

use super::{
	GpuSurface, desktop,
	dialog::{self, Kind},
	now,
	shared::{Message, Waker},
	window::Win,
};
#[cfg(feature = "notifications")]
use crate::Notification;
#[cfg(feature = "share")]
use crate::ShareData;
#[cfg(feature = "tray")]
use crate::Tray;
use crate::{
	Accelerator, App, Backdrop, Clipboard, ClipboardData, Contents, Cursor, DRect, DVec2,
	Decorations, DialogId, Display, DragData, DragOps, DropOp, Event, HostError, Image, KeepAwake,
	Menu, MessageBox, OpenDialog, Progress, Rect, SaveDialog, Size, TextFieldFrame, TextInput, Vec2,
	WindowOptions, menu,
};
#[cfg(feature = "webview")]
use crate::{EditCommand, WebNav, WebViewId};

/// Handle passed to every [`App`](crate::App) callback: the window and host
/// services.
///
/// Frame scheduling, cursors, text input, the clipboard, drag and drop,
/// full screen, moving and resizing, keeping the screen awake and asking
/// for attention map to Wayland protocols, or on X11 to the core protocol,
/// its extensions and the EWMH and ICCCM conventions window managers
/// follow; dialogs, notifications and shell services go through the
/// desktop's tools (see [`super`]); the tray icon is a status notifier item
/// on the session bus. Services neither server nor the
/// freedesktop specifications have an equivalent for are documented no-ops
/// or [`HostError::Unsupported`]. Main-thread only.
pub struct Host {
	/// This callback's window.
	win: Rc<Win>,
}

impl Host {
	/// Wraps `win`.
	pub(super) const fn new(win: Rc<Win>) -> Self {
		Self { win }
	}

	/// What the GPU presents the window's frames to: its `wl_surface` on the
	/// compositor's connection, or its X window on the server's. Valid until
	/// the window closes, which drops the app (and its GPU surface) first.
	pub fn gpu_surface(&self) -> GpuSurface {
		match &self.win.native {
			super::window::Native::Wayland(toplevel) => toplevel.gpu_surface(),
			super::window::Native::X11(toplevel) => toplevel.gpu_surface(),
		}
	}

	/// Current content size in points.
	pub fn size(&self) -> Size {
		self.win.size.get().as_size()
	}

	/// Device pixels per point: on Wayland the compositor's fractional
	/// scale, else the integer scale of the outputs the window is on; on
	/// X11 the `Xft.dpi` resource over 96 (1 without it), the same on every
	/// monitor.
	pub fn scale(&self) -> f64 {
		self.win.scale()
	}

	/// Current time in seconds on `CLOCK_MONOTONIC`.
	pub fn now(&self) -> f64 {
		now()
	}

	/// Requests a [`frame`](crate::App::frame) on the compositor's next frame
	/// callback (Wayland) or the next refresh of the monitor the window is
	/// on (X11); none run while the window is hidden.
	pub fn request_frame(&mut self) {
		self.win.request_frame();
	}

	/// Runs requested frames on every n-th display refresh at most; `None`:
	/// every refresh. Synchronous resize frames and frames for a returned
	/// drawable are exempt.
	pub fn set_frame_limit(&mut self, hz: Option<f64>) {
		self.win.frame_limit.set(hz);
	}

	/// Whether requested frames wait for the server's pace (`true`, the
	/// default: frame callbacks on Wayland, the monitor's refresh on X11) or
	/// run unpaced (`false`): the next one as soon as the frame
	/// before returned, at most [`Self::set_frame_limit`]'s cap a second.
	/// X11 only: on Wayland frame callbacks are the only sign a window is
	/// covered, so frames there stay paced. No frames run while none is
	/// requested either way. Returns whether frames now wait for the
	/// server's pace (always on Wayland).
	pub fn set_paced(&mut self, paced: bool) -> bool {
		self.win.set_paced(paced)
	}

	/// The frame could not draw yet. Don't charge the unpaced frame cap
	/// or wait for a Wayland callback before the first buffer is attached.
	pub fn frame_held(&mut self) {
		self.win.frame_held();
	}

	/// Requests a frame after `seconds` (an earlier pending request wins).
	pub fn request_frame_after(&mut self, seconds: f64) {
		self.win.request_frame_after(seconds);
	}

	/// Whether the server lost what the window showed since the last call
	/// (an X11 expose, the window shown again): the frame must draw it all,
	/// changed or not.
	pub fn take_exposed(&mut self) -> bool {
		self.win.take_exposed()
	}

	/// A handle other threads use to wake the app on the main thread
	/// ([`App::wake`](crate::App::wake)).
	pub fn proxy(&self) -> Proxy {
		Proxy { window: self.win.id, waker: Arc::clone(&self.win.shared.waker) }
	}

	/// Asks for a content size of `size` points; applied (through
	/// [`App::resized`](crate::App::resized) after the current callback)
	/// unless the server dictates the size (maximized, full screen, tiled).
	pub fn set_content_size(&mut self, size: Size) {
		self.window().submit(Mutation::Size(size));
	}

	/// Whether the user is resizing the window interactively (the
	/// compositor's `resizing` state; X servers do not say: always `false`
	/// there).
	pub fn live_resizing(&self) -> bool {
		self.win.states.get().resizing
	}

	/// Whether the window is in full screen (F11).
	pub fn is_fullscreen(&self) -> bool {
		self.win.states.get().fullscreen
	}

	/// Always 0: there are no traffic lights (the window controls are the
	/// compositor's decorations or the app's own).
	pub const fn traffic_lights_inset(&self) -> f64 {
		0.0
	}

	/// No-op: there are no traffic lights to center.
	pub const fn set_titlebar_height(&mut self, _height: f64) {}

	/// Sets what a window opened with a
	/// [`material`](crate::WindowOptions::material) shows behind its
	/// translucent content: the compositor blurs the desktop behind it for
	/// [`Backdrop::Material`] (the default) and [`Backdrop::Blur`] with a
	/// radius above 0 (the blur's strength is the compositor's policy), and
	/// nothing for `Blur(0)`, which leaves the desktop sharp, or for
	/// [`Backdrop::Opaque`], whose app presents an opaque surface. The blur
	/// covers the window, less its rounded corners, and follows its size;
	/// it applies with the window's next frame. Needs the compositor's
	/// `ext_background_effect_v1` with its blur capability (KDE Plasma) on
	/// Wayland, `KWin`'s `_KDE_NET_WM_BLUR_BEHIND_REGION` on X11; elsewhere
	/// (GNOME, Weston, other X window managers) and for windows without a
	/// material this is a no-op and the desktop shows through unblurred.
	pub fn set_backdrop(&mut self, backdrop: Backdrop) {
		self.win.set_backdrop(backdrop);
	}

	/// The radius of the window's rounded corners in points: on Wayland
	/// libadwaita's 15 while the window shows its client-side frame
	/// (decorations are the client's, the chrome is not
	/// [`Chrome::None`](crate::Chrome::None), and the window is neither
	/// maximized, full screen nor tiled), else 0 for square corners. The
	/// host draws the frame's shadow and resize handles outside the window
	/// to match; the app clips its content to the rounded rect and leaves
	/// the corners transparent (which needs a translucent swapchain).
	/// Changes arrive with a resize or a frame. Always 0 on X11, whose
	/// client-decorated windows have no host-drawn frame.
	pub fn window_radius(&self) -> f64 {
		self.win.radius()
	}

	/// Sets the mouse cursor shown over the window.
	pub fn set_cursor(&mut self, cursor: Cursor) {
		self.win.set_cursor(cursor);
	}

	/// Hides the pointer while the user types, until the mouse moves.
	pub fn hide_pointer(&mut self) {
		self.win.hide_pointer();
	}

	/// Locks the pointer to the window (`on`): it hides and stays in the
	/// window, and the mouse's moves arrive as
	/// [`Event::PointerDelta`](crate::Event::PointerDelta) instead of
	/// [`Event::PointerMove`](crate::Event::PointerMove), for an app that
	/// drives something with relative motion (a remote screen, a game).
	/// `false` frees it. The window losing focus frees it too
	/// ([`Event::PointerUnlocked`](crate::Event::PointerUnlocked)); a
	/// Wayland compositor without `zwp_pointer_constraints_v1` and
	/// `zwp_relative_pointer_manager_v1` takes no lock.
	pub fn set_pointer_lock(&mut self, on: bool) {
		self.win.set_pointer_lock(on);
	}

	/// Moves the window with the pointer, like dragging a title bar
	/// (`xdg_toplevel.move`, X11's `_NET_WM_MOVERESIZE`). Only effective
	/// while handling a [`Event::PointerDown`](crate::Event::PointerDown);
	/// the server takes the pointer, so no `PointerUp` follows.
	pub fn begin_window_drag(&mut self) {
		self.win.begin_move();
	}

	/// Maximizes or restores the window, like double-clicking a title bar.
	pub fn titlebar_double_click(&mut self) {
		self.window().mutate(Win::toggle_maximized);
	}

	/// Who draws the window's decorations: [`Decorations::Server`] once the
	/// compositor chose server-side ones (`zxdg_decoration_manager_v1`),
	/// which [`Chrome::System`](crate::Chrome::System) and
	/// [`Chrome::Integrated`](crate::Chrome::Integrated) ask for (and
	/// a compositor may impose on `Chrome::Client` windows: sway's tiled
	/// ones); else [`Decorations::Client`]: the client-side ones
	/// [`Chrome::Client`](crate::Chrome::Client) asks for, every window of
	/// compositors without the protocol (GNOME, Weston), and frameless
	/// [`Chrome::None`](crate::Chrome::None) windows. Wayland's client-side
	/// windows other than frameless ones get a GTK-like frame from the host
	/// (see [`window_radius`](Self::window_radius)); the app draws the title
	/// bar and window controls. On X11 the window manager frames windows
	/// unless their `_MOTIF_WM_HINTS` ask it not to, which client-side and
	/// frameless windows do.
	pub fn decorations(&self) -> Decorations {
		if self.win.decorated() {
			Decorations::Server
		} else {
			Decorations::Client
		}
	}

	/// Asks the server for `decorations` in place of the ones the window's
	/// chrome asked for at open: server-side ones (a system title bar) or
	/// client-side ones (the app's). A Wayland compositor decides;
	/// [`decorations`](Self::decorations) reports its choice once its
	/// configure arrives. On X11 the window's `_MOTIF_WM_HINTS` change at
	/// once. [`Chrome::System`](crate::Chrome::System) windows, frameless
	/// [`Chrome::None`](crate::Chrome::None) windows and compositors
	/// without `xdg-decoration` (always client-side) ignore it,
	/// as every window does a repeat of the last request.
	pub fn request_decorations(&mut self, decorations: Decorations) {
		self.window().submit(Mutation::Decorations(decorations));
	}

	/// Minimizes the window (the server may ignore it).
	pub fn minimize(&mut self) {
		self.window().mutate(Win::minimize);
	}

	/// Brings the window to the front and asks for focus, as far as the
	/// server lets clients (Wayland compositors may only mark it urgent).
	pub fn activate_app(&mut self) {
		self.window().show(true);
	}

	/// [`activate_app`](Self::activate_app) with another program's
	/// `xdg_activation` token: a Wayland compositor that accepts it raises the
	/// window though the user's focus is elsewhere. X11 activates as usual.
	pub fn activate_app_with_token(&mut self, token: String) {
		self.win.shared.activation_token.replace(Some(token));
		self.window().show(true);
	}

	/// Gives the front back: minimizes the window (the server may ignore it).
	pub fn hide_app(&mut self) {
		self.window().mutate(Win::minimize);
	}

	/// Maximizes or restores the window (not in full screen).
	pub fn toggle_maximized(&mut self) {
		self.window().mutate(Win::toggle_maximized);
	}

	/// Maximizes the window unless it is in full screen or already
	/// maximized; a window not shown yet (in
	/// [`attached`](crate::App::attached)) shows maximized.
	pub fn maximize(&mut self) {
		self.window().mutate(Win::maximize);
	}

	/// Whether the window has a screen position the app can save and
	/// restore. Wayland keeps ordinary toplevel positions private; the
	/// origin in their frame is local, not the top left of a display.
	pub fn can_position_window(&self) -> bool {
		self
			.win
			.wayland()
			.is_none_or(|w| w.screen_origin().is_some())
	}

	/// While the window is maximized (not in full screen), where it restores
	/// to: its content size in points and, as no server tells where it puts
	/// a restored window, its content's top-left corner now in screen points
	/// (the space of [`Window::frame`]); `None` otherwise.
	pub fn restored_place(&self) -> Option<(Size, Vec2)> {
		self
			.win
			.restored_place()
			.map(|(size, at)| (size.as_size(), at.as_vec2()))
	}

	/// Enters or leaves full screen.
	pub fn toggle_fullscreen(&mut self) {
		self.window().mutate(Win::toggle_fullscreen);
	}

	/// Opens the server's window menu (move, resize, always on top, …) at
	/// `at` (view points), as a right-click on a title bar does (on X11
	/// through `_GTK_SHOW_WINDOW_MENU`, which GNOME's, KDE's and Xfce's
	/// window managers answer). Only effective while handling a pointer
	/// press.
	pub fn show_window_menu(&mut self, at: Vec2) {
		self.win.show_window_menu(at.as_dvec2());
	}

	/// Focuses (`Some`) or blurs (`None`) text input. While focused, the
	/// input method (`zwp_text_input_v3` on
	/// Wayland; on X11 the XIM server `XMODIFIERS` names, which sees the
	/// window's keys first and places its candidates under the caret) is
	/// enabled with the caret rect (unless [`Host::set_ime`] turned it
	/// off); its preedit and commits arrive as
	/// [`Event::Preedit`](crate::Event::Preedit) and
	/// [`Event::Text`](crate::Event::Text), unconsumed key-downs as typed
	/// text (through the locale's compose sequences) and
	/// [`Event::Command`](crate::Event::Command)s.
	pub fn set_text_input(&mut self, input: Option<&TextInput>) {
		self
			.win
			.set_text_input(input.map(|input| (input.element, input.caret.as_drect())));
	}

	/// Always `false`: the input method reads no field
	/// ([`TextInput::field`] stays `None`).
	pub const fn reads_text_fields(&self) -> bool {
		false
	}

	/// No-op: nothing asks for handwriting targets
	/// ([`Event::FindTextFields`](crate::Event::FindTextFields)).
	pub const fn set_text_fields(&mut self, _fields: &[TextFieldFrame]) {}

	/// Turns the input method on (the default) or off for focused text
	/// input: off, it is never enabled and keys type through the keymap and
	/// the locale's compose sequences alone.
	pub fn set_ime(&mut self, on: bool) {
		self.win.set_ime(on);
	}

	/// Drops the composition the input method holds, committing nothing:
	/// the app committed it itself.
	pub fn end_composition(&mut self) {
		self.win.discard_composition();
	}

	/// Plain text of the clipboard (the seat's selection, X11's `CLIPBOARD`).
	pub fn clipboard_text(&self) -> Option<String> {
		self.win.shared.server.clipboard().text()
	}

	/// The clipboard for a worker thread to read
	/// ([`Clipboard::detach`](crate::Clipboard::detach)): another client's is
	/// read from it, which waits on that client, so a paste reads it off the
	/// UI thread; this process's own is answered from memory.
	pub fn clipboard_reader(&self) -> Box<dyn Clipboard + Send> {
		Box::new(self.win.shared.server.clipboard())
	}

	/// Replaces the clipboard's contents with plain text.
	pub fn set_clipboard_text(&mut self, text: &str) {
		let data = ClipboardData { text: Some(text.to_owned()), ..ClipboardData::default() };
		let shared = &self.win.shared;
		shared.server.set_clipboard(shared, &data);
	}

	/// Every flavor on the clipboard: text, HTML, a PNG image and files
	/// (`text/uri-list`).
	pub fn clipboard(&self) -> ClipboardData {
		self.win.shared.server.clipboard().data()
	}

	/// Every flavor on the clipboard but the image, left `None`: what a
	/// paste that hands the picture on as it was copied reads
	/// ([`Clipboard::data_undecoded`](crate::Clipboard::data_undecoded)).
	///
	/// Linux: [`Self::clipboard`] without fetching or decoding the image.
	pub fn clipboard_undecoded(&self) -> ClipboardData {
		self.win.shared.server.clipboard().data_undecoded()
	}

	/// The type names present on the clipboard, distinct, in pasteboard
	/// order: what to look up prefixed types in before
	/// [`Self::clipboard_flavors`].
	///
	/// Linux: the media types (targets) the selection's owner offers (this
	/// process's own when it holds the clipboard); X11's protocol targets
	/// (`TARGETS`, `TIMESTAMP`, `MULTIPLE`, `SAVE_TARGETS`) are left out.
	pub fn clipboard_types(&self) -> Vec<String> {
		self.win.shared.server.clipboard().types()
	}

	/// The raw bytes of each of `types` present on the clipboard, in
	/// pasteboard order (the first occurrence of each type wins; absent types
	/// are skipped).
	///
	/// Linux: `types` are media types, fetched from the selection's owner
	/// (each bounded by the read timeout; unreadable ones are skipped), or
	/// served from memory when this process holds the clipboard.
	pub fn clipboard_flavors(&self, types: &[&str]) -> Vec<(String, Vec<u8>)> {
		self.win.shared.server.clipboard().flavors(types)
	}

	/// Replaces the clipboard with `data`'s flavors (empty data clears it);
	/// files also go out as `x-special/gnome-copied-files` for file
	/// managers, custom flavors under their media types.
	pub fn set_clipboard(&mut self, data: &ClipboardData) {
		let shared = &self.win.shared;
		shared.server.set_clipboard(shared, data);
	}

	/// The primary selection (the seat's `zwp_primary_selection_device_v1`
	/// selection, X11's `PRIMARY`) for a worker thread to read, like
	/// [`Self::clipboard_reader`]: a middle click's paste reads its text
	/// there. Another client's is read like the clipboard's (bounded by the
	/// read timeout); this process's own is answered from memory.
	pub fn primary_reader(&self) -> Box<dyn Clipboard + Send> {
		Box::new(self.win.shared.server.primary())
	}

	/// Whether a middle click pastes the primary selection: false once the
	/// desktop turned middle-click paste off (GNOME's
	/// `gtk-enable-primary-paste`, through the settings portal). KDE's
	/// switch takes the primary selection away on Wayland instead, so
	/// [`Self::primary_reader`] finds none.
	pub fn middle_paste(&self) -> bool {
		!self.win.shared.settings.get().middle_paste_off
	}

	/// Makes `text` the primary selection, which other apps paste on a
	/// middle click (Wayland compositors accept it only while a window has
	/// focus).
	pub fn set_primary(&mut self, text: String) {
		self.win.shared.server.set_primary(text);
	}

	/// Shows an open-file (or folder) dialog (the desktop portal's file
	/// chooser, else `zenity`, else `kdialog`);
	/// answers with [`Event::Dialog`](crate::Event::Dialog).
	/// [`Pick::Both`](crate::Pick::Both) picks files; [`OpenDialog::message`]
	/// and hidden-file listing are the tool's.
	pub fn open_dialog(&mut self, dialog: &OpenDialog) -> DialogId {
		self.show(Kind::Open(dialog.clone()))
	}

	/// Shows a save dialog, which confirms replacing an existing file;
	/// answers with [`DialogResult::Save`](crate::DialogResult::Save).
	pub fn save_dialog(&mut self, dialog: &SaveDialog) -> DialogId {
		self.show(Kind::Save(dialog.clone()))
	}

	/// [`save_dialog`](Self::save_dialog), then writes `contents` to the
	/// chosen file; answers with
	/// [`DialogResult::Written`](crate::DialogResult::Written).
	pub fn save_file(&mut self, dialog: &SaveDialog, contents: Contents) -> DialogId {
		self.show(Kind::SaveFile(dialog.clone(), contents))
	}

	/// Shows a message box with the buttons in order; answers with
	/// [`DialogResult::Message`](crate::DialogResult::Message). The dialog
	/// tools have no checkbox: it reports its initial state.
	pub fn message_box(&mut self, message: &MessageBox) -> DialogId {
		self.show(Kind::Message(message.clone()))
	}

	/// Desktop dialog tools provide no API for selecting their answers.
	pub const fn answer_dialog(
		&mut self,
		_id: DialogId,
		_answer: crate::DialogResponse<'_>,
	) -> Result<(), HostError> {
		Err(HostError::Unsupported)
	}

	/// Runs a dialog for this window, parented to it where the portal can
	/// name it (X11; a Wayland toplevel has no exported handle).
	fn show(&self, kind: Kind) -> DialogId {
		let parent = match &self.win.native {
			super::window::Native::X11(toplevel) => format!("x11:{:x}", toplevel.window),
			super::window::Native::Wayland(_) => String::new(),
		};
		dialog::show(&self.win.shared.waker, self.win.id, parent, kind)
	}

	/// Opens `url` with the handler of its scheme (`xdg-open`). Text without
	/// a URL scheme is refused rather than run.
	pub fn open_url(&mut self, url: &str) -> Result<(), HostError> {
		desktop::open_url(url)
	}

	/// Opens `path` with its default app (`xdg-open`).
	pub fn open_path(&mut self, path: &Path) -> Result<(), HostError> {
		desktop::open_path(path)
	}

	/// Shows `path` selected in the file manager
	/// (`org.freedesktop.FileManager1` on the session bus), else opens its
	/// folder (`xdg-open`).
	pub fn reveal_path(&mut self, path: &Path) -> Result<(), HostError> {
		desktop::reveal_path(self.win.shared.desktop.as_ref(), path)
	}

	/// Moves `path` to the trash (the freedesktop.org trash specification,
	/// the free [`trash`](stencil_os::trash::trash)).
	pub fn trash_path(&mut self, path: &Path) -> Result<(), HostError> {
		crate::host_trash::trash_path(path)
	}

	/// [`HostError::Unsupported`]: the Linux desktop has no share sheet.
	#[cfg(feature = "share")]
	pub const fn share(&mut self, _data: &ShareData, _anchor: Rect) -> Result<(), HostError> {
		Err(HostError::Unsupported)
	}

	/// Rings the system bell (`xdg_system_bell_v1`, X11's `Bell`); silent on
	/// compositors without it.
	pub fn beep(&mut self) {
		self.win.beep();
	}

	/// Posts a notification (the notification server on the session bus):
	/// title (with the subtitle after it), body and action buttons,
	/// replacing this process's notification with the same id. Clicks arrive as
	/// [`Event::NotificationClicked`](crate::Event::NotificationClicked).
	#[cfg(feature = "notifications")]
	pub fn notify(&mut self, notification: &Notification) -> Result<(), HostError> {
		match &self.win.shared.desktop {
			Some(desktop) => desktop.notify(self.win.id, notification),
			None => Err(HostError::Failed(stencil_i18n::tr!("desktop_error.no_thread").into_owned())),
		}
	}

	/// Closes this process's notification `id`; no-op without one.
	#[cfg(feature = "notifications")]
	pub fn remove_notification(&mut self, id: &str) {
		if let Some(desktop) = &self.win.shared.desktop {
			desktop.remove_notification(id);
		}
	}

	/// Registers with the system's push service. No-op: a Linux app is not
	/// reached by remote notifications, so no
	/// [`Event::PushToken`](crate::Event::PushToken) follows.
	#[cfg(feature = "notifications")]
	pub const fn register_push(&mut self) {}

	/// Replaces the keys pushed payloads are opened with. No-op: nothing is
	/// pushed to a Linux app.
	#[cfg(feature = "notifications")]
	pub const fn set_push_keys(&mut self, _keys: &[crate::PushKey]) {}

	/// Whether live surfaces can show. Never: a Linux desktop has none.
	#[cfg(feature = "notifications")]
	pub const fn live_activities(&self) -> bool {
		false
	}

	/// Shows the live surface `activity`, or updates it when it runs.
	/// Always [`LiveActivityError::Unsupported`](crate::LiveActivityError)
	/// on Linux.
	#[cfg(feature = "notifications")]
	pub const fn live_activity(
		&mut self,
		_activity: &crate::LiveActivity,
	) -> Result<(), crate::LiveActivityError> {
		Err(crate::LiveActivityError::Unsupported)
	}

	/// Ends the live surface `id`. No-op: a Linux app shows none.
	#[cfg(feature = "notifications")]
	pub const fn end_live_activity(
		&mut self,
		_id: &str,
		_state: Option<&str>,
		_end: crate::LiveActivityEnd,
	) {
	}

	/// Whether the desktop turned animations off (GNOME's
	/// `enable-animations`, through the settings portal).
	pub fn reduce_motion(&self) -> bool {
		self.win.shared.settings.get().reduce_motion
	}

	/// No reduced-transparency signal is exposed by the desktop settings portal.
	/// Requires `reduce-transparency`.
	#[cfg(feature = "reduce-transparency")]
	pub const fn reduce_transparency(&self) -> bool {
		false
	}

	/// The settings portal's `org.freedesktop.appearance` contrast preference.
	/// False until the initial asynchronous read, or if the portal lacks it.
	pub fn increase_contrast(&self) -> bool {
		self.win.shared.settings.get().increase_contrast
	}

	/// The settings portal exposes no Differentiate Without Color preference.
	pub const fn differentiate_without_color(&self) -> bool {
		false
	}

	/// Whether the desktop prefers the dark color scheme (the settings
	/// portal's `color-scheme`).
	pub fn dark_appearance(&self) -> bool {
		self.win.shared.settings.get().dark
	}

	/// Always `false`: the host does not export its accessibility tree
	/// (AT-SPI is not wired).
	pub const fn accessibility_active(&self) -> bool {
		false
	}

	/// No-op: see [`accessibility_active`](Self::accessibility_active).
	pub fn update_accessibility(&mut self, _update: accesskit::TreeUpdate) {}

	/// This window's menu: Linux windows show no menu bar, so only the
	/// accelerators of `menu`'s enabled items apply (`None` removes them). A
	/// key-down the app does not consume and that matches one performs the
	/// item (its [`Event::Menu`](crate::Event::Menu), an Edit role's
	/// [`Event::Command`](crate::Event::Command), Minimize, Close, Quit,
	/// Toggle Full Screen).
	pub fn set_menu(&mut self, menu: Option<&Menu>) {
		self.win.set_menu(menu);
	}

	/// Neither Wayland nor X11 has native menus (toolkits draw their own):
	/// the menu is not shown and
	/// [`Event::MenuClosed`](crate::Event::MenuClosed) follows
	/// after the current callback, as if dismissed. Apps draw context menus
	/// in the document (`stencil-window` does, from the rows
	/// [`menu::resolve`] gives for [`menu::Target::Linux`]) and end them with
	/// [`end_drawn_menu`](Self::end_drawn_menu).
	pub fn popup_menu(&mut self, _menu: &Menu, _at: Vec2) {
		self.win.post(Event::MenuClosed);
	}

	/// No-op: no native context menu is ever open (see
	/// [`popup_menu`](Self::popup_menu)).
	pub const fn close_popup_menu(&mut self) {}

	/// Ends a context menu the app drew in its document as a native one
	/// ends, after the current callback: the chosen row's
	/// [`Event::Menu`](crate::Event::Menu), or its role performed as the
	/// role's accelerator would (an Edit role arrives as
	/// [`Event::Command`](crate::Event::Command); Minimize, Close, Quit and
	/// Toggle Full Screen act on the window), then
	/// [`Event::MenuClosed`](crate::Event::MenuClosed). `None` ends it
	/// without a choice.
	pub fn end_drawn_menu(&mut self, chosen: Option<menu::Command>) {
		self.win.end_menu(chosen);
	}

	/// A context menu the app draws in its document shows (`true`) or no
	/// longer does. While it shows it takes the keyboard and the pointer
	/// from the web views, as a native menu's grab would: a press on a page
	/// reaches the app (dismissing the menu), not the page.
	pub fn set_drawn_menu(&mut self, shown: bool) {
		self.win.webviews.set_menu_shown(shown);
	}

	/// No-op: Linux has no Dock.
	#[cfg(feature = "tray")]
	pub const fn set_dock_menu(&mut self, _menu: Option<&Menu>) {}

	/// Lets pointer (and touch) input pass through the window to whatever
	/// is below it (`on`), or has the window receive it again
	/// ([`WindowOptions::click_through`] is the initial state): an empty
	/// input shape on X11 (the SHAPE extension), an empty input region on
	/// Wayland. It is [`set_input_region`](Self::set_input_region) with no
	/// rects (`on`) or `None`, and the latest call of the two wins. A repeat
	/// of the current state is skipped, so the app may call this every
	/// frame. While it passes the pointer through, a Wayland window hears
	/// nothing of it (not even [`cursor_position`](Self::cursor_position)),
	/// so an app that decides from the cursor where to take clicks sets an
	/// input region there instead; X11 reports the pointer anywhere.
	pub fn set_click_through(&mut self, on: bool) {
		self.win.set_click_through(on);
	}

	/// Sets where the window takes pointer and touch input: only over the
	/// union of `rects` (view points, the window's top-left origin; no rects:
	/// nowhere, as [`set_click_through`](Self::set_click_through) on does),
	/// or over the whole window again (`None`). Elsewhere input passes
	/// through to whatever is below; a press inside keeps its pointer until
	/// release (the implicit grab), wherever it moves. Rects round outward
	/// to whole pixels (X11, at the current scale) or points (Wayland). It
	/// replaces the click-through state and the other way round: the latest
	/// call of the two wins. A repeat of the current region is skipped, so
	/// the app may call this every frame.
	///
	/// X11: the window's SHAPE input shape (the whole window without the
	/// extension). Wayland: the surface's input region, sent with a commit
	/// once the window is shown, so the window hears the pointer (and
	/// [`cursor_position`](Self::cursor_position) reports it) wherever it
	/// takes input. Linux only: macOS and Windows have no per-region pass
	/// through, so apps there poll the cursor and switch
	/// [`set_click_through`](Self::set_click_through).
	pub fn set_input_region(&mut self, rects: Option<&[Rect]>) {
		let rects: Option<Vec<DRect>> =
			rects.map(|rects| rects.iter().map(|&r| r.as_drect()).collect());
		self.win.set_input_region(rects.as_deref());
	}

	/// Shows `tray` as the window's tray icon, replacing any, or removes it
	/// (`None`; it also goes when the window closes): a status notifier
	/// item on the session bus, which KDE Plasma's system tray shows, and
	/// GNOME, Xfce and the Wayland bars where a status notifier host runs
	/// (there is no `XEmbed` icon for trays without one). Without a status
	/// notifier watcher there is no icon until one starts; without a session
	/// bus there is none until the tray is set again with a bus to reach.
	///
	/// A left click delivers [`Event::TrayClick`](crate::Event::TrayClick);
	/// the right button opens the tray's menu, drawn by the panel, or
	/// delivers the click without one. Choosing an action delivers
	/// [`Event::Menu`](crate::Event::Menu); of the roles a tray menu keeps
	/// Quit, Close, Minimize and Toggle Full Screen, which act on this
	/// window. Rows show no shortcuts, sublabels or tooltips.
	///
	/// A status notifier item shows no text beside its icon:
	/// [`Tray::title`] names the item to the host (its `Title`) instead. A
	/// template icon is drawn in the desktop color scheme's text color
	/// ([`dark_appearance`](Self::dark_appearance)), since hosts do not tint
	/// pixmaps; without an icon the item shows the app's icon from the icon
	/// theme.
	#[cfg(feature = "tray")]
	pub fn set_tray(&mut self, tray: Option<&Tray>) {
		self.win.set_tray(tray);
	}

	/// Answers the [`Event::DragEnter`](crate::Event::DragEnter) /
	/// [`Event::DragOver`](crate::Event::DragOver) being handled: the
	/// operation a drop here would perform, or `None` to reject (the answer
	/// for any event the app leaves unanswered). An operation outside the
	/// event's `allowed` set rejects. No-op outside those events. Wayland has
	/// no link action: links are accepted as copies there.
	pub fn set_drop_operation(&mut self, op: Option<DropOp>) {
		self.win.shared.drop.set(op);
	}

	/// Drags `data` out of the window, starting from the pointer press or
	/// pressed move being handled (otherwise
	/// [`Event::DragEnded`](crate::Event::DragEnded) with `None` follows at
	/// once): `image` follows the pointer, held at its point; `allowed` is
	/// what targets may do. Starts after the callback returns; the drag
	/// takes the pointer (the compositor's on Wayland, an XDND grab on
	/// X11), so the button's release arrives as
	/// [`Event::PointerUp`](crate::Event::PointerUp) right before
	/// `DragEnded`. Files and URLs travel as `text/uri-list`, the text (else
	/// the URLs) as text.
	pub fn start_drag(&mut self, data: &DragData, image: Option<(&Image, Vec2)>, allowed: DragOps) {
		let shared = &self.win.shared;
		let image = image.map(|(image, at)| (image, at.as_dvec2()));
		shared.server.request_drag(&self.win, data, image, allowed);
	}

	/// Closes every window and ends [`run`](crate::run) after the current
	/// callback returns.
	pub fn quit(&mut self) {
		self.win.shared.quitting.set(true);
	}

	/// Closes this window after the current callback returns, dropping its
	/// app; the last window closing ends [`run`](crate::run).
	pub fn close(&mut self) {
		self.window().mutate(Win::close);
	}

	/// No-op: the badge of a launcher entry is a D-Bus service of the
	/// desktop's dock the host does not reach.
	pub const fn set_badge(&mut self, _text: Option<&str>) {}

	/// Asks the server for attention (`xdg_activation`, X11's
	/// `_NET_ACTIVE_WINDOW`: servers that do not raise the window mark it as
	/// demanding attention); `critical` makes no difference.
	pub fn request_attention(&mut self, _critical: bool) {
		self.win.activate();
	}

	/// No-op: see [`set_badge`](Self::set_badge).
	pub const fn set_progress(&mut self, _progress: Progress) {}

	/// Sets the window title (the server's title bar, task switcher). Role
	/// labels keep the app name from
	/// [`WindowOptions::title`](crate::WindowOptions::title).
	pub fn set_title(&mut self, title: &str) {
		self.win.set_title(title);
	}

	/// No-op: Linux windows have no proxy icon.
	pub const fn set_represented_path(&mut self, _path: Option<&Path>) {}

	/// No-op: Linux windows have no unsaved-changes indicator.
	pub const fn set_edited(&mut self, _edited: bool) {}

	/// No-op: recent documents are the file choosers' own list.
	pub const fn add_recent_document(&mut self, _path: &Path) {}

	/// No-op: see [`add_recent_document`](Self::add_recent_document).
	pub const fn clear_recent_documents(&mut self) {}

	/// [`HostError::Unsupported`]: Wayland gives clients no global
	/// shortcuts, and the host grabs no keys on X11.
	pub const fn register_global_shortcut(
		&mut self,
		_accelerator: Accelerator,
	) -> Result<(), HostError> {
		Err(HostError::Unsupported)
	}

	/// No-op: see
	/// [`register_global_shortcut`](Self::register_global_shortcut).
	pub const fn unregister_global_shortcut(&mut self, _accelerator: Accelerator) {}

	/// Seconds since the user's last input: the X server's
	/// (`MIT-SCREEN-SAVER`); `None` on Wayland, which does not report it to
	/// clients.
	pub fn idle_seconds(&self) -> Option<f64> {
		self.win.shared.server.idle_seconds()
	}

	/// The desktop's accent color (the settings portal's `accent-color`);
	/// changes arrive as [`Event::AccentColor`](crate::Event::AccentColor).
	pub fn accent_color(&self) -> Option<stencil_color::Rgba> {
		self.win.shared.settings.get().accent
	}

	/// The connected monitors in points. On Wayland the outputs in the
	/// compositor's space (pixels divided by each output's scale), the
	/// first announced as primary, their work areas the whole outputs
	/// (Wayland does not report panels); on X11 the `RandR` monitors (pixels
	/// divided by the scale), the one `RandR` marks primary as primary, their
	/// work areas cut to the window manager's `_NET_WORKAREA`.
	pub fn displays(&self) -> Vec<Display> {
		self.win.shared.server.displays()
	}

	/// The pointer's position on the screen in points, top-left origin (the
	/// space of [`displays`](Self::displays) and [`Window::frame`]): the X
	/// server's anywhere; on Wayland, which hides the pointer outside a
	/// client's surfaces and where its toplevels are, only while it is over
	/// (or a press holds it on) a layer-shell window (a
	/// [`Level::Status`](crate::Level::Status) one where the compositor
	/// has the layer shell), else `None`.
	pub fn cursor_position(&self) -> Option<Vec2> {
		let shared = &self.win.shared;
		shared.server.cursor_position(shared).map(DVec2::as_vec2)
	}

	/// Turns the global input monitor on or off for this window: while on,
	/// every key down and wheel notch anywhere on the display arrives as
	/// [`Event::GlobalInput`] (without the key's identity; a notch scrolls
	/// 40 points); closing the window turns it off.
	///
	/// X11: the master devices' raw `XInput` 2 key and button presses on the
	/// root window (touchpads scroll through the wheel buttons the server
	/// emulates). Wayland lets no client see input to others: nothing ever
	/// arrives there.
	#[cfg(feature = "global-input")]
	pub fn set_input_monitor(&mut self, on: bool) {
		self.win.shared.set_input_monitor(self.win.id, on);
	}

	/// Keeps the screen from blanking and the system from idling while
	/// `Some` and the window is visible (`zwp_idle_inhibitor_v1`; on X11
	/// while `Some`, through `MIT-SCREEN-SAVER`'s suspend); `None` or
	/// closing the window releases it.
	pub fn prevent_sleep(&mut self, keep: Option<KeepAwake>) {
		self.win.prevent_sleep(keep);
	}

	/// Hides keystrokes from other processes while `on` (macOS Secure
	/// Keyboard Entry). No-op: Wayland never shows a window's keystrokes to
	/// other clients, and X11 offers no per-window refusal.
	pub const fn set_secure_input(&mut self, _on: bool) {}

	/// A handle to this callback's window.
	pub fn window(&self) -> Window {
		Window { win: Rc::clone(&self.win) }
	}

	/// Opens another top-level window driven by its own `app`: `app`
	/// receives [`attached`](crate::App::attached) before this returns, its
	/// first [`resized`](crate::App::resized) + [`frame`](crate::App::frame)
	/// when the server configures the window, then its own frames, events
	/// and wakes. Where it appears is the compositor's or window manager's
	/// choice, unless `position` places it (X11, Wayland layer-shell
	/// windows); see [`WindowOptions`] for what else applies.
	pub fn open_window(&mut self, options: WindowOptions, app: impl App) -> Window {
		let shared = &self.win.shared;
		Window { win: shared.server.open(shared, &options, Box::new(app)) }
	}

	/// Embeds a web view loading `url` (nothing while empty) at `rect`
	/// (points), above the app's content and the views made before, its
	/// cookies, storage and caches kept in `store`: a persistent store's
	/// under the app's state and cache directories (`WebKit/default` for
	/// the default store, `WebKit/<name>` for a named one, a hash added to
	/// names with other characters than letters, digits, `-` and `_`), a
	/// private page's in memory only (an ephemeral session of its own).
	/// The page is WPE WebKit's, else WebKitGTK 4.1's (see the `web`
	/// module), loaded on the first web view, its frames shown on
	/// subsurfaces (Wayland) or put as pixels into a child window (X11:
	/// `MIT-SHM`, else `PutImage`; GPU frames read back first); when
	/// neither engine is installed (or the compositor lacks subsurfaces or
	/// `wp_viewporter`, or the X server a 24- or 32-bit `TrueColor` visual)
	/// [`WebViewEvent::Failed`](crate::WebViewEvent::Failed) follows, naming
	/// the packages to install. The page runs in the engine's web process:
	/// when that dies (a crash, its memory limit) the view reports
	/// [`WebViewEvent::Failed`](crate::WebViewEvent::Failed) and shows
	/// nothing more until reloaded or navigated. With a `proxy` the page
	/// loads through it, in a store of the proxy's realm beside `store`
	/// (the engine's network proxy settings, set on that store). Either
	/// engine serves every page (`needs` changes nothing).
	#[cfg(feature = "webview")]
	pub fn create_webview(
		&mut self,
		url: &str,
		rect: Rect,
		store: crate::WebStore<'_>,
		proxy: Option<crate::WebProxy<'_>>,
		_needs: crate::WebNeeds,
	) -> WebViewId {
		self
			.win
			.webviews
			.create(&self.win, url, rect.as_drect(), store, proxy)
	}

	/// Readies `store` for a page about to load `url` (nothing for a
	/// private store, whose pages each have their own) once a page loaded
	/// the engine: WebKitGTK and the system's WPE WebKit look its host up,
	/// ABKit's WPE WebKit connects to its server.
	#[cfg(feature = "webview")]
	pub fn warm_web(&mut self, store: crate::WebStore<'_>, url: &str) {
		self.win.webviews.warm(store, url);
	}

	/// Erases every cookie, storage and cache entry of `store` (a private
	/// one: nothing, its data goes with its page); once erased, this
	/// window's web views keeping their data there reload. Before any page
	/// loaded the engine, the store's directories are removed.
	#[cfg(feature = "webview")]
	pub fn clear_web_data(&mut self, store: crate::WebStore<'_>) {
		self.win.webviews.clear(store);
	}

	/// Runs `op` on web view `id`'s page, which reports
	/// [`WebPageEvent`](crate::WebPageEvent)s from its first call on (see
	/// the `web` module's `drive`); `None` when the answer follows as
	/// [`WebViewEvent::Answer`](crate::WebViewEvent::Answer) with `call`.
	/// Both engines answer every call but these: [`WebCall::Media`]
	/// (neither overrides the CSS media type) and, on WPE WebKit,
	/// [`WebCall::Appearance`] (WebKitGTK's applies to every page of the
	/// process); WPE WebKit's [`WebCall::Pdf`] is an image of the document.
	///
	/// [`WebCall::Media`]: crate::WebCall::Media
	/// [`WebCall::Appearance`]: crate::WebCall::Appearance
	/// [`WebCall::Pdf`]: crate::WebCall::Pdf
	#[cfg(feature = "webview-drive")]
	pub fn webview_call(
		&mut self,
		id: WebViewId,
		call: u64,
		op: crate::WebCall,
	) -> Option<Result<crate::WebAnswer, String>> {
		self.win.webviews.call(&self.win, id, call, op)
	}

	/// Shows or hides web view `id` with the window's next commit (Wayland)
	/// or at once (X11); hiding the focused one hands the keyboard back (a
	/// [`WebViewEvent::Focus`](crate::WebViewEvent::Focus) of `false`). A
	/// hidden page stops rendering, unless it is driven
	/// ([`webview_call`](Self::webview_call)): that one runs on unseen.
	#[cfg(feature = "webview")]
	pub fn set_webview_visible(&mut self, id: WebViewId, visible: bool) {
		self.win.webviews.set_visible(&self.win, id, visible);
	}

	/// Loads `url` in web view `id`.
	#[cfg(feature = "webview")]
	pub fn webview_navigate(&mut self, id: WebViewId, url: &str) {
		self.win.webviews.navigate(id, url);
	}

	/// Moves web view `id` through its history, reloads or stops it.
	#[cfg(feature = "webview")]
	pub fn webview_go(&mut self, id: WebViewId, nav: WebNav) {
		self.win.webviews.go(id, nav);
	}

	/// Carries Edit command `command` (Undo, Redo, Cut, Copy, Paste, Select
	/// All) out in web view `id`'s page as its key would, through the
	/// system clipboard: a row of the context menu the page asked for
	/// ([`WebViewEvent::ContextMenu`](crate::WebViewEvent::ContextMenu)),
	/// which the app draws.
	#[cfg(feature = "webview")]
	pub fn webview_edit(&mut self, id: WebViewId, command: EditCommand) {
		self.win.webviews.edit(&self.win, id, command);
	}

	/// Gives web view `id` the keyboard (`focus`) or hands it back to the
	/// app; [`WebViewEvent::Focus`](crate::WebViewEvent::Focus) follows.
	/// While a page has the keyboard
	/// its keys go to it, except chords with Ctrl, Alt or Super and function
	/// keys, which reach it only when the app and its menu leave them
	/// unused (the Edit menu's roles always reach it).
	#[cfg(feature = "webview")]
	pub fn focus_webview(&mut self, id: WebViewId, focus: bool) {
		self.win.webviews.focus(&self.win, id, focus);
	}

	/// Removes web view `id`.
	#[cfg(feature = "webview")]
	pub fn destroy_webview(&mut self, id: WebViewId) {
		self.win.webviews.destroy(id);
	}

	/// Moves web view `id` to `rect` (points) and, with `look`, shapes it:
	/// the part within the clip, less rounded corners and holes, shows in
	/// whole points on Wayland (subsurfaces) and whole pixels on X11 (the
	/// child window's SHAPE), corners aliased; opacity needs the
	/// compositor's `wp_alpha_modifier_v1` (never on X11, whose child
	/// windows are opaque), else a translucent page hides
	/// ([`webview_alpha`](Self::webview_alpha)); a transformed page hides
	/// ([`webview_transforms`](Self::webview_transforms)); a non-interactive
	/// page passes clicks and moves to the app (and the wheel too unless
	/// `look.wheel`). `look.zoom` draws the page at that scale (its layout
	/// stays at `look.size`). `look.scrollbars` is not applied. Goes out
	/// with the window's next commit on Wayland, at once on X11
	/// ([`webviews_in_step`](Self::webviews_in_step)).
	#[cfg(feature = "webview")]
	pub fn place_webview(&mut self, id: WebViewId, rect: Rect, look: Option<&crate::WebViewLook>) {
		self
			.win
			.webviews
			.place(&self.win, id, rect.as_drect(), look);
	}

	/// Commits the web views' geometry placed since the window's last commit
	/// (Wayland; X11 placed it at once), so the window's next commit carries
	/// it: called right before a frame presents, whose swapchain commits the
	/// window. Geometry no present carried goes out at the end of the frame.
	pub fn flush_webviews(&mut self) {
		self.win.webviews.flush();
		if let Some(wayland) = self.win.wayland() {
			wayland.web_flushed();
		}
	}

	/// Stacks web views in `order`, back to front, above the ones it leaves
	/// out (with the window's next commit on Wayland, at once on X11).
	#[cfg(feature = "webview")]
	pub fn order_webviews(&mut self, order: &[WebViewId]) {
		self.win.webviews.order(&self.win, order);
	}

	/// Takes a still of web view `id`'s last frame
	/// ([`WebViewEvent::Snapshot`](crate::WebViewEvent::Snapshot) after the
	/// callback); nothing before its
	/// first frame.
	#[cfg(feature = "webview")]
	pub fn webview_snapshot(&mut self, id: WebViewId) {
		self.win.webviews.snapshot(id);
	}

	/// Opens web view `id`'s Web Inspector in a window of its own (`None`,
	/// also when there is no such view), or says where it is instead.
	///
	/// Linux: WebKitGTK's inspector window; WPE WebKit's inspector server
	/// as a page when the app was started with
	/// `WEBKIT_INSPECTOR_HTTP_SERVER`, else how to inspect the page.
	#[cfg(feature = "webview")]
	pub fn inspect_webview(&mut self, id: WebViewId) -> Option<crate::WebInspector> {
		self.win.webviews.inspect(id)
	}

	/// Whether web views move in the same displayed frame as what the app
	/// presents: on Wayland, whose subsurfaces' changes wait for the
	/// window's next commit; not on X11, where a page's child window moves,
	/// reshapes and restacks as soon as it is placed, ahead of the frame the
	/// app presents with it.
	#[cfg(feature = "webview")]
	pub fn webviews_in_step(&self) -> bool {
		self.win.webviews_in_step()
	}

	/// Whether a web view can show transformed: no (a subsurface or child
	/// window is an axis-aligned rectangle).
	#[cfg(feature = "webview")]
	pub const fn webview_transforms(&self) -> bool {
		false
	}

	/// Whether a web view can show translucent: where the compositor has
	/// `wp_alpha_modifier_v1`; never on X11, whose pages are opaque child
	/// windows (a page's own transparent parts show black there).
	#[cfg(feature = "webview")]
	pub fn webview_alpha(&self) -> bool {
		self.win.webview_alpha()
	}

	/// Whether a web view takes stills of its page
	/// ([`webview_snapshot`](Self::webview_snapshot) answers): yes, once
	/// the page drew its first frame.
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

	/// Host time ([`now`](Self::now)'s clock) of the scroll being
	/// dispatched, from the server's timestamp; `None` for other input,
	/// which carries the document clock.
	pub fn event_time(&self) -> Option<f64> {
		self.win.shared.seat.event_time.get()
	}

	/// Predicted positions of the pointer move being delivered (DOM
	/// `getPredictedEvents()`): none, Wayland and X11 predict nothing.
	pub const fn predicted(&self) -> Vec<crate::PointerSample> {
		Vec::new()
	}
}

/// A handle to an open window, from [`Host::window`] or
/// [`Host::open_window`]. Main-thread only; using it after the window
/// closed is harmless.
#[derive(Clone)]
pub struct Window {
	/// The window.
	win: Rc<Win>,
}

enum Mutation {
	Action(fn(&Win)),
	Size(Size),
	Frame(Rect),
	Position(Vec2),
	Show(bool),
	Decorations(Decorations),
}

pub(crate) struct QueuedCommand(Rc<Win>, Mutation);

impl QueuedCommand {
	pub(crate) fn apply(self) {
		let Self(win, mutation) = self;
		if !win.is_open() {
			return;
		}
		match mutation {
			Mutation::Action(apply) => apply(&win),
			Mutation::Size(size) => win.set_content_size(size.as_dsize()),
			Mutation::Frame(frame) => win.set_frame(frame.as_drect()),
			Mutation::Position(at) => win.set_position(at.as_dvec2()),
			Mutation::Show(activate) => win.show(activate),
			Mutation::Decorations(decorations) => win.request_decorations(decorations),
		}
	}
}

impl Window {
	fn mutate(&self, action: fn(&Win)) {
		self.submit(Mutation::Action(action));
	}

	fn submit(&self, mutation: Mutation) {
		crate::window_commands::submit(QueuedCommand(Rc::clone(&self.win), mutation));
	}

	/// Shows the window (X11 maps a hidden one; on Wayland a hidden window
	/// gets its toplevel, or a layer-shell window its state, and makes the
	/// commit that maps it): `activate` also asks the server to raise and
	/// focus it (`xdg_activation`, `_NET_ACTIVE_WINDOW`).
	pub fn show(&self, activate: bool) {
		self.submit(Mutation::Show(activate));
	}

	/// Hides the window: X11 withdraws it, Wayland unmaps it (a toplevel
	/// goes with its role objects, so no window switcher lists it); its
	/// frames stop until it shows.
	pub fn hide(&self) {
		self.mutate(Win::hide);
	}

	/// Gives the window the keyboard. A
	/// [`non_activating`](crate::WindowOptions::non_activating) window on
	/// X11 (which the window manager never focuses) sets the input focus on
	/// itself, remembering where it was; a Wayland layer-shell window takes
	/// the keyboard on demand (the compositor focuses it as it is clicked);
	/// other windows are [`show`](Self::show)n with activation.
	pub fn make_key(&self) {
		self.mutate(Win::make_key);
	}

	/// Gives the keyboard back after [`make_key`](Self::make_key): the X
	/// input focus returns to where it was (unless it moved on since), a
	/// Wayland layer-shell window stops taking the keyboard; for other
	/// windows the window manager moves focus as the user does.
	pub fn resign_key(&self) {
		self.mutate(Win::resign_key);
	}

	/// Whether the window is open, was shown and is not hidden from view
	/// (the compositor's `suspended` state, a hidden layer-shell window;
	/// unmapped or minimized on X11).
	pub fn is_visible(&self) -> bool {
		self.is_open() && self.win.is_configured() && !self.win.states.get().suspended
	}

	/// Whether the window is still open.
	pub fn is_open(&self) -> bool {
		self.win.is_open()
	}

	/// The content area in screen points, top-left origin: where the X
	/// server has it (where [`set_frame`](Self::set_frame) put it while the
	/// window manager has not moved it yet); on Wayland where a layer-shell
	/// window is placed, at the origin for others (Wayland hides where
	/// toplevels are).
	pub fn frame(&self) -> Rect {
		self.win.frame().as_rect()
	}

	/// Moves and resizes the window's content area (screen points, top-left
	/// origin; the size applies as
	/// [`Host::set_content_size`]'s). X11: the content's top-left corner goes
	/// where asked (`WM_NORMAL_HINTS` position with static gravity and a
	/// configure request; the window manager may still constrain it);
	/// Wayland: a layer-shell window moves through its margins within the
	/// output it opened on, other windows only resize (clients cannot place
	/// toplevels).
	pub fn set_frame(&self, frame: Rect) {
		self.submit(Mutation::Frame(frame));
	}

	/// Moves the content's top-left corner where supported, preserving any
	/// queued resize. Wayland toplevels cannot be placed.
	pub fn set_position(&self, at: Vec2) {
		self.submit(Mutation::Position(at));
	}

	/// Schedules a [`frame`](crate::App::frame) of this window's app.
	pub fn request_frame(&self) {
		self.win.request_frame();
	}

	/// Asks the window to close as its close button would: its app may keep
	/// it open ([`Event::CloseRequested`](crate::Event::CloseRequested)).
	pub fn request_close(&self) {
		self.mutate(Win::request_close);
	}

	/// A handle other threads use to wake this window's app.
	pub fn proxy(&self) -> Proxy {
		Proxy { window: self.win.id, waker: Arc::clone(&self.win.shared.waker) }
	}
}

impl std::fmt::Debug for Window {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Window").field("id", &self.win.id).finish()
	}
}

/// Wakes the app on the main thread from any thread: a [`wake`](Self::wake)
/// delivers one [`App::wake`](crate::App::wake) unless one is already queued
/// for the window, which covers it.
#[derive(Clone)]
pub struct Proxy {
	/// The window to wake.
	window: u64,
	/// The event loop's waker.
	waker:  Arc<Waker>,
}

impl Proxy {
	/// Schedules [`App::wake`](crate::App::wake) on the main thread.
	pub fn wake(&self) {
		self.waker.send(Message::Wake(self.window));
	}
}

impl std::fmt::Debug for Proxy {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("Proxy")
	}
}
