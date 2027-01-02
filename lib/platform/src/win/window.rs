//! The windows: class registration, the message loop, the window procedure,
//! the open windows ([`open`]) and [`Shared`], the state each shares with
//! its [`Host`]. Input, resizes,
//! frames, timers and wakes are dispatched to the [`App`] from here, and
//! the menu bar, context menus, menu accelerators, the tray icon, the
//! accessibility adapter and drag and drop are driven from here, as are the
//! taskbar button, global shortcuts, second launches, the share sheet and
//! power, session, accent-color and display changes.

use std::{
	cell::{Cell, OnceCell, RefCell},
	ffi::c_void,
	mem,
	panic::{self, AssertUnwindSafe},
	ptr,
	rc::Rc,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
};

use stencil_input::Held;
#[cfg(feature = "webview")]
use windows_sys::Win32::UI::WindowsAndMessaging::IsChild;
#[cfg(feature = "share")]
use windows_sys::Win32::UI::WindowsAndMessaging::{WA_INACTIVE, WM_ACTIVATE};
#[cfg(feature = "tray")]
use windows_sys::Win32::UI::{
	Shell::{NIN_SELECT, NINF_KEY},
	WindowsAndMessaging::{
		RegisterWindowMessageW, SM_MENUDROPALIGNMENT, TPM_RIGHTALIGN, WM_CONTEXTMENU, WM_NULL,
	},
};
use windows_sys::{
	Win32::{
		Devices::Display::{AR_ENABLED, AR_NOSENSOR, AR_NOT_SUPPORTED, GetAutoRotationState},
		Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
		Graphics::{
			Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
			Gdi::{
				BeginPaint, ClientToScreen, CreateSolidBrush, DeleteObject, EndPaint, FillRect,
				GetMonitorInfoW, HBRUSH, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
				MONITORINFO, MonitorFromPoint, MonitorFromWindow, PAINTSTRUCT, ScreenToClient,
			},
		},
		System::{
			LibraryLoader::GetModuleHandleW,
			Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
			SystemServices::{MK_LBUTTON, MK_MBUTTON, MK_RBUTTON},
		},
		UI::{
			Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
			Controls::WM_MOUSELEAVE,
			HiDpi::{
				AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
				SetProcessDpiAwarenessContext,
			},
			Input::{
				Ime::ISC_SHOWUICOMPOSITIONWINDOW,
				KeyboardAndMouse::{
					GetActiveWindow, GetFocus, ReleaseCapture, SetCapture, TME_LEAVE, TME_NONCLIENT,
					TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_F11, VK_MENU, VK_PACKET,
					VK_PROCESSKEY,
				},
				Pointer::POINTER_FLAG_CANCELED,
			},
			WindowsAndMessaging::{
				CREATESTRUCTW, CW_USEDEFAULT, ClipCursor, CreateWindowExW, DefWindowProcW,
				DestroyWindow, DispatchMessageW, DrawMenuBar, EndMenu, GWL_EXSTYLE, GWL_STYLE,
				GWLP_USERDATA, GetClientRect, GetCursorPos, GetMenu, GetMessageW, GetSystemMetrics,
				GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, HMENU, HTCAPTION, HTCLIENT,
				HTMAXBUTTON, HTTOP, HTTOPLEFT, HTTOPRIGHT, HWND_TOP, IDC_ARROW, IsIconic,
				IsWindowVisible, IsZoomed, KillTimer, LoadCursorW, MA_NOACTIVATE, MB_ICONINFORMATION,
				MB_OK, MINMAXINFO, MSG, MessageBoxW, NID_INTEGRATED_TOUCH, PEEK_MESSAGE_REMOVE_TYPE,
				PM_QS_INPUT, PM_QS_POSTMESSAGE, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage,
				RegisterClassExW, SIZE_MINIMIZED, SM_CONVERTIBLESLATEMODE, SM_CXDOUBLECLK,
				SM_CYDOUBLECLK, SM_DIGITIZER, SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST,
				SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWMAXIMIZED, SW_SHOWNOACTIVATE,
				SW_SHOWNORMAL, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
				SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetCursor, SetCursorPos, SetForegroundWindow,
				SetMenu, SetTimer, SetWindowLongPtrW, SetWindowPlacement, SetWindowPos, ShowWindow,
				SystemParametersInfoW, TPM_LEFTALIGN, TPM_TOPALIGN, TranslateMessage, WINDOWPLACEMENT,
				WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DISPLAYCHANGE,
				WM_DPICHANGED, WM_DWMCOLORIZATIONCOLORCHANGED, WM_ENTERMENULOOP, WM_ENTERSIZEMOVE,
				WM_ERASEBKGND, WM_EXITMENULOOP, WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_GETOBJECT,
				WM_HOTKEY, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_KEYLAST,
				WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KEYFIRST, WM_KEYUP,
				WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
				WM_MOUSEACTIVATE, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCACTIVATE,
				WM_NCCALCSIZE, WM_NCCREATE, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDBLCLK,
				WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_NCPOINTERDOWN,
				WM_NCPOINTERUP, WM_NCPOINTERUPDATE, WM_PAINT, WM_POINTERCAPTURECHANGED, WM_POINTERDOWN,
				WM_POINTERLEAVE, WM_POINTERUP, WM_POINTERUPDATE, WM_POWERBROADCAST, WM_QUIT,
				WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SETTINGCHANGE, WM_SIZE,
				WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WM_WTSSESSION_CHANGE, WM_XBUTTONDOWN,
				WM_XBUTTONUP, WNDCLASSEXW, WS_MAXIMIZE, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_THICKFRAME,
				WindowFromPoint,
			},
		},
	},
	core::{BOOL, PCWSTR, w},
};

#[cfg(feature = "global-input")]
use super::global_input;
#[cfg(feature = "notifications")]
use super::notify::{self, Toasts};
#[cfg(feature = "share")]
use super::share::Sharing;
#[cfg(feature = "tray")]
use super::tray::TrayIcon;
#[cfg(feature = "webview")]
use super::webview::WebViews;
use super::{
	a11y::Accessibility,
	accessory,
	alt_code::AltCode,
	app_events,
	clock::{self, Pacer},
	dialog,
	drag::{self, Drag},
	frame,
	grip::{self, Corner, Grip},
	host::Host,
	icon::{self, WindowIcons},
	ime,
	input::{self, Contact, KeyMessage},
	input_pane::TouchKeyboard,
	menu::{Chosen, MenuBar, NativeMenu, colorref, wide},
	pinch::{self, Pinch},
	shortcuts::Shortcuts,
	system::{self, SystemState},
	taskbar::{self, Taskbar},
	touch_keyboard,
};
#[cfg(feature = "tray")]
use crate::Tray;
use crate::{
	App, Backdrop, Chrome, Cursor, DRect, DSize, DVec2, Decorations, DragData, DragOps, EditCommand,
	Event, FrameTime, Image, Keymap, Material, Menu, Pointer, PointerButton, PointerType, Role,
	ScrollPhase, Vec2, WindowOptions,
	conventions::{self, Binding, MultiClick, Press, TextInput},
	menu::{Command, Entry, Target, find_accelerator, resolve},
};

/// Posted by the [`Pacer`] once per display refresh while frames are
/// wanted.
const WM_TICK: u32 = WM_APP;
/// Posted by [`Proxy::wake`](crate::Proxy::wake).
pub const WM_WAKE: u32 = WM_APP + 1;
/// The tray icon's callback message.
#[cfg(feature = "tray")]
pub const WM_TRAY: u32 = WM_APP + 2;
/// Posted when the accessibility adapter activates or forwards an action
/// request.
pub const WM_ACCESSIBILITY: u32 = WM_APP + 3;
/// Posted by a toast's activation handler with the click
/// ([`notify::clicked`]).
#[cfg(feature = "notifications")]
pub const WM_TOAST: u32 = WM_APP + 4;
/// Posted when another launch forwarded its command line
/// ([`app_events`]).
pub const WM_SECOND_INSTANCE: u32 = WM_APP + 5;
/// Posted to show the share sheet and when a share ends ([`Sharing`]).
#[cfg(feature = "share")]
pub const WM_SHARE: u32 = WM_APP + 6;
/// Posted when web view stills were decoded ([`WebViews::snapshot`]).
#[cfg(feature = "webview")]
pub const WM_WEBVIEW: u32 = WM_APP + 7;
/// Posted by the global input monitor's hooks ([`global_input`]).
#[cfg(feature = "global-input")]
pub const WM_GLOBAL_INPUT: u32 = WM_APP + 8;
/// Posted as the on-screen keyboard comes, changes and goes while the window
/// is in full screen ([`TouchKeyboard::told`]).
pub const WM_TOUCH_KEYBOARD: u32 = WM_APP + 9;
/// Posted when a worker read the displays ([`Shared::displays_changed`]).
pub const WM_DISPLAYS: u32 = WM_APP + 10;
/// Timer id of [`Host::request_frame_after`].
const FRAME_TIMER: usize = 1;
/// Timer id of [`pinch::PAUSE_MS`], set while a touchpad pinch is under way.
const PINCH_TIMER: usize = 2;
/// The window class.
const CLASS: PCWSTR = w!("StencilWindow");
/// Points per inch at scale 1.
const BASE_DPI: f64 = 96.0;

/// The app together with the host handle it is called with.
struct Client {
	/// The application.
	app:  Box<dyn App>,
	/// The handle passed to every callback.
	host: Host,
}

/// Host requests that must run after the app callback returns (they enter
/// modal loops or re-enter the window procedure).
pub enum Deferred {
	/// Set the client size in points.
	ContentSize(DSize),
	/// Set the outer frame in screen points.
	Frame(DRect),
	/// Move the window without undoing a preceding resize.
	Position(DVec2),
	/// Restore the client size and physical corner at the destination scale.
	RestorePlace {
		/// Client size in points.
		size:  DSize,
		/// Physical virtual-screen corner.
		at:    [i32; 2],
		/// Destination device pixels per point.
		scale: f64,
	},
	/// Switching a native caption delivers WM_SIZE synchronously.
	Decorations(Decorations),
	/// Change a window's visibility or keyboard ownership.
	Window(super::host::WindowAction),
	/// Mutations of native child windows may synchronously run app callbacks.
	#[cfg(feature = "webview")]
	Web(super::host::WebMutation),
	/// Move the window with the mouse (title-bar drag).
	Drag,
	/// Maximize or restore.
	ToggleMaximized,
	/// Maximize unless maximized.
	Maximize,
	/// Enter or leave full screen.
	ToggleFullScreen,
	/// Minimize.
	Minimize,
	/// Restore if minimized and bring to the foreground.
	Activate,
	/// Destroy the window; the last one closing ends the message loop.
	Close,
	/// Destroy every window, ending the message loop.
	Quit,
	/// Show the pending context menu.
	Popup,
	/// Run the drag [`Host::start_drag`] requested.
	StartDrag,
	/// Show a dialog modally and deliver its answer.
	Dialog(Box<dialog::Request>),
	/// Show the About box.
	About,
	/// Ask for the on-screen keyboard.
	TouchKeyboard,
}

pub(crate) struct QueuedCommand(Rc<Shared>, Deferred);

impl QueuedCommand {
	pub(crate) fn apply(self) {
		let Self(window, command) = self;
		if window.is_open() {
			window.perform(command);
		}
	}
}

/// A `WebView2` callback that runs app code is on the stack
/// ([`web_callback`]); ends when dropped.
#[cfg(feature = "webview")]
pub struct WebCallback(());

#[cfg(feature = "webview")]
impl Drop for WebCallback {
	fn drop(&mut self) {
		let depth = WEB_CALLBACKS.get() - 1;
		WEB_CALLBACKS.set(depth);
		if depth > 0 {
			return;
		}
		for shared in WINDOWS.with_borrow(Clone::clone) {
			if !shared.deferred.borrow().is_empty() || shared.webviews.has_retired() {
				shared.post_webview();
			}
		}
	}
}

/// Marks a `WebView2` callback that runs app code (the guard ends it).
/// `WebView2` supports neither a nested message loop nor modal UI inside
/// its callbacks: they would stay on the stack indefinitely, leaving the
/// page frozen and the callback's caller with it. Another window's app may
/// run nested in one (a window it opens), so while one is on the stack
/// every window's host actions (dialogs, menus, drags, closing windows)
/// wait for [`WM_WEBVIEW`], posted when the outermost callback returns.
#[cfg(feature = "webview")]
pub fn web_callback() -> WebCallback {
	WEB_CALLBACKS.update(|n| n + 1);
	WebCallback(())
}

/// Whether a `WebView2` callback is on the stack ([`web_callback`]).
#[cfg(feature = "webview")]
fn in_web_callback() -> bool {
	WEB_CALLBACKS.get() > 0
}

/// Never: without web views no `WebView2` callback runs.
#[cfg(not(feature = "webview"))]
#[inline]
const fn in_web_callback() -> bool {
	false
}

/// A window's web views without the `webview` feature: there are none.
#[cfg(not(feature = "webview"))]
pub struct WebViews;

#[cfg(not(feature = "webview"))]
impl WebViews {
	/// No web views.
	const fn new() -> Self {
		Self
	}

	/// No web view to place again.
	#[inline]
	const fn rescale(&self, _scale: f64) {}

	/// No web view to close.
	#[inline]
	const fn close_all(&self) {}
}

/// A context menu waiting to be shown.
struct Popup {
	/// Its resolved rows.
	entries: Vec<Entry>,
	/// Its top-left corner in view points.
	at:      DVec2,
}

/// A popup menu being tracked (a modal loop is running).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenMenu {
	/// A [`Host::popup_menu`] context menu.
	Popup,
	/// The tray icon's menu.
	#[cfg(feature = "tray")]
	Tray,
}

/// Work that arrived while the app was already being called (re-entrancy).
enum Queued {
	/// An event to deliver.
	Event(Event),
	/// A resize (+ synchronous frame) to run.
	Resize,
	/// A [`Proxy::wake`](crate::Proxy::wake) to deliver.
	Wake,
}

/// The left-button press being dispatched, as [`Shared::begin_window_drag`]
/// takes it up.
#[derive(Clone, Copy)]
enum Pressing {
	/// The mouse's.
	Mouse,
	/// The primary pen or touch contact's.
	Contact {
		/// Its pointer id.
		id: u32,
		/// Where it landed, in screen px.
		at: POINT,
	},
}

/// The windowed placement full screen replaced.
struct Restore {
	/// `GWL_STYLE` before full screen.
	style:     isize,
	/// Position, size and show state before full screen.
	placement: WINDOWPLACEMENT,
	/// The client size and frame [`Shared::windowed_place`] gives in full
	/// screen.
	place:     (DSize, [i32; 4]),
	/// That position without the on-screen keyboard, where Windows had the
	/// window clear of it.
	home:      Option<RECT>,
}

/// Everything the window procedure and the [`Host`] share.
pub struct Shared {
	/// The window (null until `WM_NCCREATE`).
	hwnd:                    Cell<HWND>,
	/// A proxy wake waits for delivery on the window's thread.
	pub(super) wake_queued:  Arc<AtomicBool>,
	/// Minimum client size in points.
	min_size:                DSize,
	/// Background painted until the first frame (`None` for a translucent
	/// window, which has no redirection surface to paint).
	background:              Option<HBRUSH>,
	/// The window's chrome as opened, or as [`Self::request_decorations`]
	/// switched it between [`Chrome::Integrated`] and [`Chrome::Client`];
	/// `Client` has the custom frame while [`Self::custom_frame`].
	chrome:                  Cell<Chrome>,
	/// The window's material: DWM draws a backdrop behind it.
	material:                Option<Material>,
	/// The app's maximize control in view points ([`Host::set_maximize_rect`]).
	maximize_button:         Cell<Option<DRect>>,
	/// The pointer is over the maximize control, a non-client area
	/// (`HTMAXBUTTON`), and the app was told it moved there.
	on_maximize:             Cell<bool>,
	/// The app and host; `None` before attach and while a callback runs.
	client:                  RefCell<Option<Client>>,
	/// `attach` ran and the window is not destroyed.
	attached:                Cell<bool>,
	/// Host actions to perform once the current callback returns.
	deferred:                RefCell<Vec<Deferred>>,
	/// Events, resizes and wakes that arrived re-entrantly.
	queued:                  RefCell<Vec<Queued>>,
	/// The frame clock.
	pacer:                   OnceCell<Arc<Pacer>>,
	/// The app asked for another frame.
	frame_requested:         Cell<bool>,
	/// A frame ran; the background is no longer painted.
	framed:                  Cell<bool>,
	/// When the pending `request_frame_after` timer is due.
	timer_deadline:          Cell<Option<f64>>,
	/// Size (points) and DPI last delivered to [`App::resized`].
	delivered:               Cell<Option<(DSize, u32)>>,
	/// Client size in points.
	pub size:                Cell<DSize>,
	/// Device px per point.
	pub scale:               Cell<f64>,
	/// Requested cursor.
	cursor:                  Cell<Cursor>,
	/// `TrackMouseEvent` is armed: the pointer is over the client area.
	tracking:                Cell<bool>,
	/// Typing hid the pointer ([`Self::hide_pointer`]) until the mouse moves.
	typing_hidden:           Cell<bool>,
	/// The pointer is locked ([`Self::set_pointer_lock`]): hidden, confined
	/// to the client area and put back in its middle after each move.
	pointer_locked:          Cell<bool>,
	/// Client position (`WM_MOUSEMOVE` `lParam`) of the last mouse move, to
	/// tell motion from the moves Windows repeats in place.
	mouse_at:                Cell<Option<LPARAM>>,
	/// Mouse buttons held since a press in the client area (bit per
	/// [`PointerButton`]); the window has mouse capture while non-zero.
	buttons:                 Cell<u8>,
	/// Previous press, for click counting.
	last_press:              Cell<Option<Press>>,
	/// Pen and touch contacts the app was told are down (pointer ids), in
	/// press order.
	contacts:                RefCell<Vec<u32>>,
	/// The contact holding the window: it moves or sizes it, and the app
	/// hears nothing of it.
	pub grip:                Cell<Option<Grip>>,
	/// Where the mouse cursor was, in screen px, as such a contact took the
	/// window along: the window goes by under it ([`Self::cursor_rests`]).
	cursor_rest:             Cell<Option<(i32, i32)>>,
	/// Previous primary pen or touch press, for tap counting.
	last_tap:                Cell<Option<Press>>,
	/// The touchpad pinch under way over the window.
	pinch:                   Cell<Pinch>,
	/// A left-button press is being dispatched (window drags allowed).
	pressing:                Cell<Option<Pressing>>,
	/// Caret rect of the focused text field; `Some` enables text input.
	caret:                   Cell<Option<DRect>>,
	/// The IME is enabled while text input is on ([`Self::set_ime`]).
	ime:                     Cell<bool>,
	/// What pressed in the client area last.
	pressed_by:              Cell<PointerType>,
	/// The on-screen keyboard over the window.
	touch_keyboard:          TouchKeyboard,
	/// A non-empty IME composition was reported.
	marked:                  Cell<bool>,
	/// High surrogate of a `WM_CHAR` pair awaiting its low half.
	high_surrogate:          Cell<Option<u16>>,
	/// The Alt code being typed on the numeric keypad.
	alt_code:                Cell<AltCode>,
	/// Inside the system's size/move loop.
	pub live_resizing:       Cell<bool>,
	/// Windowed placement while in full screen.
	fullscreen:              RefCell<Option<Restore>>,
	/// Show maximized as the window first shows ([`Self::maximize`] before
	/// it showed).
	show_maximized:          Cell<bool>,
	/// The backdrop the app last asked for ([`Self::set_backdrop`]).
	backdrop:                Cell<Backdrop>,
	/// Last reported dark theme.
	pub dark:                Cell<bool>,
	/// Last reported Reduce Motion setting.
	pub reduce_motion:       Cell<bool>,
	/// The user's Transparency Effects switch is off: reported to the app
	/// with the `reduce-transparency` feature, else the backdrop keeps its
	/// blur through it ([`Self::effects`]).
	pub reduce_transparency: Cell<bool>,
	/// Last reported high-contrast setting.
	pub increase_contrast:   Cell<bool>,
	/// Last reported tablet posture.
	pub tablet_posture:      Cell<bool>,
	/// The app's name (the window title) for role labels and the About box.
	title:                   String,
	/// The message the taskbar broadcasts when it is (re)created.
	#[cfg(feature = "tray")]
	taskbar_created:         u32,
	/// The installed menu (detached from the window in full screen).
	bar:                     RefCell<Option<MenuBar>>,
	/// The menu `bar` replaced, kept for `WM_COMMAND`s still queued from it.
	retired_bar:             RefCell<Option<MenuBar>>,
	/// Generation of the next menu bar's command ids.
	bar_generation:          Cell<u16>,
	/// The context menu to show next.
	popup:                   RefCell<Option<Popup>>,
	/// The popup menu being tracked.
	open_menu:               Cell<Option<OpenMenu>>,
	/// The tray icon.
	#[cfg(feature = "tray")]
	tray:                    RefCell<Option<TrayIcon>>,
	/// The window's icons at its DPI.
	pub(super) icons:        WindowIcons,
	/// The accessibility adapter and its state.
	pub a11y:                Accessibility,
	/// Drag and drop in both directions.
	pub drag:                Drag,
	/// The taskbar button's progress and badge.
	pub taskbar:             Taskbar,
	/// The global shortcuts this window registered.
	pub shortcuts:           Shortcuts,
	/// The system state last reported to the app.
	pub system:              SystemState,
	/// The toast notifications this window posted.
	#[cfg(feature = "notifications")]
	pub toasts:              Toasts,
	/// The share sheet and the share in flight.
	#[cfg(feature = "share")]
	pub sharing:             Sharing,
	/// The app's web views (`WebView2`).
	pub webviews:            WebViews,
	/// The app's web views drawn by WPE WebKit instead
	/// ([`super::wpe::enabled`]).
	#[cfg(feature = "webview")]
	pub wpe:                 super::wpe::Views,
	/// Clicks do not activate the window
	/// ([`WindowOptions::non_activating`]).
	non_activating:          bool,
	/// The window that had the foreground when [`Window::make_key`] took it,
	/// for [`Window::resign_key`] to hand it back to (null: none).
	///
	/// [`Window::make_key`]: crate::Window::make_key
	/// [`Window::resign_key`]: crate::Window::resign_key
	pub resign_to:           Cell<HWND>,
}

thread_local! {
	/// The open windows, in the order they opened: from creation until
	/// `WM_DESTROY`.
	static WINDOWS: RefCell<Vec<Rc<Shared>>> = const { RefCell::new(Vec::new()) };
	/// `WebView2` callbacks running app code on this thread's stack
	/// ([`web_callback`]), whichever window's.
	#[cfg(feature = "webview")]
	static WEB_CALLBACKS: Cell<u32> = const { Cell::new(0) };
}

impl Drop for Shared {
	fn drop(&mut self) {
		if let Some(brush) = self.background {
			// SAFETY: the brush `new` created, used by nothing else.
			unsafe { DeleteObject(brush) };
		}
	}
}

/// Sets up the process, opens the first window and runs the message loop;
/// exits the process when the last window is destroyed.
pub fn run(options: WindowOptions, app: Box<dyn App>) -> ! {
	tracing::info!("app launched");
	// SAFETY: process-wide setting, before any window exists; fails
	// harmlessly when a manifest already chose the awareness.
	unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
	drag::init();
	register_class();
	taskbar::set_app_id();
	open(&options, app);
	// SAFETY: `MSG` is plain data; all-zero is valid.
	let mut msg: MSG = unsafe { mem::zeroed() };
	loop {
		// SAFETY: `msg` is writable; all windows of this thread.
		let got = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
		if got <= 0 {
			break;
		}
		if matches!(msg.message, WM_TICK | WM_WAKE) {
			dispatch_input();
		}
		dispatch(&msg);
	}
	crate::finish_exit_work();
	std::process::exit(0)
}

/// Opens a window with `options` driven by `app` (the class is registered):
/// `app` receives [`attached`](App::attached) and its first
/// [`resized`](App::resized) + [`frame`](App::frame) before the window
/// shows (without activating when it is non-activating; not at all unless
/// `options.visible`) and this returns. The window's styles follow
/// `options` ([`accessory::styles`]), and it sits at `options.position`
/// (else centered on its monitor). The window stays open, and `app` alive,
/// until it is destroyed.
pub fn open(options: &WindowOptions, app: Box<dyn App>) -> Rc<Shared> {
	let shared = Rc::new(Shared::new(options));
	let title: Vec<u16> = options.title.encode_utf16().chain([0]).collect();
	// A translucent window (a material, or bare chrome) has no redirection
	// surface: what its composition swapchain leaves transparent shows the
	// backdrop or the desktop.
	let mut styles = accessory::styles(options);
	let mut hwnd = create(&shared, &title, styles);
	if hwnd.is_null() && styles.ex_style & accessory::WS_EX_NOREDIRECTIONBITMAP != 0 {
		// Windows 7 refuses the style (Windows 8's) as an invalid parameter:
		// keep the redirection surface; the renderer then presents opaque
		// with a swapchain of the window itself.
		tracing::warn!(
			error = %std::io::Error::last_os_error(),
			"window without a redirection surface refused: it opens opaque"
		);
		styles.ex_style &= !accessory::WS_EX_NOREDIRECTIONBITMAP;
		hwnd = create(&shared, &title, styles);
	}
	assert!(!hwnd.is_null(), "CreateWindowExW failed: {}", std::io::Error::last_os_error());
	crate::launch_mark("window");
	WINDOWS.with_borrow_mut(|windows| windows.push(Rc::clone(&shared)));
	input::disable_touch_feedback(hwnd);
	if styles.ex_style & accessory::WS_EX_LAYERED != 0 {
		frame::show_layered(hwnd);
	}
	shared.init_frame();
	shared.place(options.size.as_dsize());
	if let Some(at) = options.position.map(Vec2::as_dvec2) {
		let frame = system::window_frame(hwnd);
		shared.place_frame(DRect::from_origin_size(at, frame.size()));
	}
	shared.attach(app);
	if options.visible {
		let show = if options.non_activating {
			SW_SHOWNOACTIVATE
		} else if shared.show_maximized.take() {
			SW_SHOWMAXIMIZED
		} else {
			SW_SHOWNORMAL
		};
		// SAFETY: `hwnd` is the window created above; harmless when its app
		// already closed it.
		unsafe { ShowWindow(hwnd, show) };
	}
	shared
}

/// The open window `hwnd` (not its child windows), if it is one.
fn window_of(hwnd: HWND) -> Option<Rc<Shared>> {
	WINDOWS.with_borrow(|windows| windows.iter().find(|w| w.hwnd() == hwnd).cloned())
}

/// The open window with the keyboard (the active one), else the first.
pub fn key_window() -> Option<Rc<Shared>> {
	// SAFETY: plain query of this thread's active window.
	let active = unsafe { GetActiveWindow() };
	WINDOWS.with_borrow(|windows| {
		windows
			.iter()
			.find(|w| w.hwnd() == active)
			.or_else(|| windows.first())
			.cloned()
	})
}

/// Closes every open window (the app quits), each at once or once its
/// app's running callback returns ([`Shared::close`]); the last one ends the
/// message loop.
fn close_all() {
	for shared in WINDOWS.with_borrow(Clone::clone) {
		shared.close();
	}
}

/// Translates and dispatches `msg` unless Alt-code typing or a key press
/// in its window used it up.
fn dispatch(msg: &MSG) {
	if let Some(shared) = window_of(msg.hwnd)
		&& (shared.alt_code(msg) || shared.key_down(msg))
	{
		return;
	}
	// SAFETY: `msg` was filled by `GetMessageW` or `PeekMessageW`.
	unsafe {
		TranslateMessage(msg);
		DispatchMessageW(msg);
	}
}

/// Dispatches the keyboard and mouse input waiting in the queue, ahead of
/// a tick or wake just taken from it. `GetMessageW` returns posted messages
/// before input, and the pacer posts the next tick while a frame runs, so a
/// frame that lasts a refresh (waiting on the display, or just heavy) would
/// otherwise hold input back for as long as frames are wanted.
///
/// What translating a key posted (its `WM_CHAR`, IMM32's composition) goes
/// before the next input, where `GetMessageW` would put it: a key the app
/// takes at once must not overtake text typed before it. Vietnamese input
/// methods (`UniKey`, `EVKey`) rewrite a word with synthetic Backspaces right
/// after the letter typed last; were its `WM_CHAR` left behind them, they
/// would delete other letters.
fn dispatch_input() {
	loop {
		while let Some(msg) = take(ptr::null_mut(), WM_KEYFIRST, WM_IME_KEYLAST, PM_QS_POSTMESSAGE) {
			dispatch(&msg);
		}
		let Some(msg) = take(ptr::null_mut(), 0, 0, PM_QS_INPUT) else {
			break;
		};
		dispatch(&msg);
	}
}

/// Removes the next message of this thread's queue for `hwnd` (null: any
/// window) in `first..=last` (`0, 0`: any) among the `queues` kinds (`0`:
/// all), if there is one. A `WM_QUIT`, which every filter matches, is
/// posted again for `run`'s `GetMessageW` and ends the search.
fn take(hwnd: HWND, first: u32, last: u32, queues: PEEK_MESSAGE_REMOVE_TYPE) -> Option<MSG> {
	// SAFETY: `MSG` is plain data; all-zero is valid.
	let mut msg: MSG = unsafe { mem::zeroed() };
	// SAFETY: `msg` is writable; `hwnd` is null or a window of this thread.
	if unsafe { PeekMessageW(&mut msg, hwnd, first, last, PM_REMOVE | queues) } == 0 {
		return None;
	}
	if msg.message == WM_QUIT {
		// SAFETY: plain call on the window's thread.
		unsafe { PostQuitMessage(msg.wParam as i32) };
		return None;
	}
	Some(msg)
}

/// The executable's module, which registers the window class.
fn module() -> HINSTANCE {
	// SAFETY: a null name is the executable's own module.
	unsafe { GetModuleHandleW(ptr::null()) }
}

/// A window of the registered class with `styles` and `title` (UTF-16,
/// NUL-terminated) for `shared`, at the default place and size; null when
/// the system refuses it, with the reason in the thread's last error.
fn create(shared: &Rc<Shared>, title: &[u16], styles: accessory::Styles) -> HWND {
	shared.hwnd.set(ptr::null_mut());
	let param = Rc::into_raw(Rc::clone(shared));
	// SAFETY: the class is registered and `title` is NUL-terminated; the
	// create parameter is a strong reference to `shared`, which
	// `WM_NCCREATE` hands to the window.
	let hwnd = unsafe {
		CreateWindowExW(
			styles.ex_style,
			CLASS,
			title.as_ptr(),
			styles.style,
			CW_USEDEFAULT,
			CW_USEDEFAULT,
			CW_USEDEFAULT,
			CW_USEDEFAULT,
			ptr::null_mut(),
			ptr::null_mut(),
			module(),
			param.cast(),
		)
	};
	if hwnd.is_null() && shared.hwnd.get().is_null() {
		// Refused before `WM_NCCREATE`: no window took the reference.
		// SAFETY: `param` came from `Rc::into_raw` above and nothing else
		// released it.
		drop(unsafe { Rc::from_raw(param) });
	}
	hwnd
}

/// Registers the window class (no background brush: the app paints every
/// pixel, and `WM_PAINT` fills the background before the first frame) with
/// the app's icon, once for every window.
fn register_class() {
	let (large_icon, small_icon) = icon::class_icons();
	let class = WNDCLASSEXW {
		cbSize:        mem::size_of::<WNDCLASSEXW>() as u32,
		style:         0,
		lpfnWndProc:   Some(window_proc),
		cbClsExtra:    0,
		cbWndExtra:    0,
		hInstance:     module(),
		hIcon:         large_icon,
		// SAFETY: a shared system cursor.
		hCursor:       unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
		hbrBackground: ptr::null_mut(),
		lpszMenuName:  ptr::null(),
		lpszClassName: CLASS,
		hIconSm:       small_icon,
	};
	// SAFETY: `class` is fully initialized and its strings are static.
	let atom = unsafe { RegisterClassExW(&class) };
	assert!(atom != 0, "RegisterClassExW failed: {}", std::io::Error::last_os_error());
}

/// The window procedure: finds [`Shared`] in `GWLP_USERDATA` (the window's
/// strong reference, stored by `WM_NCCREATE` and released by
/// `WM_NCDESTROY`) and lets it handle the message, holding a reference of
/// its own meanwhile; default processing otherwise.
unsafe extern "system" fn window_proc(
	hwnd: HWND,
	msg: u32,
	wparam: WPARAM,
	lparam: LPARAM,
) -> LRESULT {
	if msg == WM_NCCREATE {
		// SAFETY: `lParam` of `WM_NCCREATE` is the `CREATESTRUCTW` whose
		// create parameter `open` set to a strong reference to its `Shared`.
		let shared = unsafe { (*(lparam as *const CREATESTRUCTW)).lpCreateParams }.cast::<Shared>();
		// SAFETY: that reference keeps `shared` alive; the window owns it
		// from now on.
		unsafe {
			(*shared).hwnd.set(hwnd);
			SetWindowLongPtrW(hwnd, GWLP_USERDATA, shared as isize);
		}
	}
	// SAFETY: reading this window's user data.
	let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Shared;
	if raw.is_null() {
		// SAFETY: default processing of the message with its own parameters.
		return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
	}
	// SAFETY: `raw` came from `Rc::into_raw` and the window's reference
	// keeps it alive; this call takes one more, so the window may be
	// destroyed (and its reference released) while the message is handled.
	let shared = unsafe {
		Rc::increment_strong_count(raw);
		Rc::from_raw(raw)
	};
	if msg == WM_NCDESTROY {
		// SAFETY: the window's last message: no later one finds the
		// reference, which is released here.
		unsafe {
			SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
			Rc::decrement_strong_count(raw);
		}
	}
	// A panic must not unwind into the system's frames (it would abort as
	// "panic in a function that cannot unwind", reported a second time). The
	// panic hook has reported it, and the window can't go on (an app callback
	// panicking loses the client it took out), so the process ends as a panic
	// out of `main` does.
	let handled = panic::catch_unwind(AssertUnwindSafe(|| shared.handle(msg, wparam, lparam)))
		.unwrap_or_else(|_| {
			tracing::error!(msg, "a window message handler panicked; exiting");
			std::process::exit(101)
		});
	// SAFETY: default processing of the message with its own parameters.
	handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}

#[cfg(feature = "testing")]
impl Host {
	/// A host before window creation: native requests receive their normal
	/// IDs, but no modal loop can run without an attached window.
	#[must_use]
	pub fn for_test() -> Self {
		Self::new(Rc::new(Shared::new(&WindowOptions::default())))
	}
}

impl Shared {
	/// Host state before the window exists.
	fn new(options: &WindowOptions) -> Self {
		let color = colorref(options.background.to_rgba8().rgb());
		let background = (!options.translucent()).then(|| {
			// SAFETY: plain GDI object creation (deleted on drop).
			unsafe { CreateSolidBrush(color) }
		});
		#[cfg(feature = "tray")]
		// SAFETY: registers (or looks up) a named message; 0 on failure.
		let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
		Self {
			hwnd: Cell::new(ptr::null_mut()),
			wake_queued: Arc::new(AtomicBool::new(false)),
			min_size: options.min_size.as_dsize(),
			background,
			chrome: Cell::new(options.chrome),
			// A bare window shows only the app's pixels, an opaque one none of
			// the system's backdrop.
			material: options
				.material
				.filter(|_| options.chrome != Chrome::Bare && !options.opaque),
			maximize_button: Cell::new(None),
			on_maximize: Cell::new(false),
			client: RefCell::new(None),
			attached: Cell::new(false),
			deferred: RefCell::new(Vec::new()),
			queued: RefCell::new(Vec::new()),
			pacer: OnceCell::new(),
			frame_requested: Cell::new(false),
			framed: Cell::new(false),
			timer_deadline: Cell::new(None),
			delivered: Cell::new(None),
			size: Cell::new(options.size.as_dsize()),
			scale: Cell::new(1.0),
			cursor: Cell::new(Cursor::Default),
			tracking: Cell::new(false),
			typing_hidden: Cell::new(false),
			pointer_locked: Cell::new(false),
			mouse_at: Cell::new(None),
			buttons: Cell::new(0),
			last_press: Cell::new(None),
			contacts: RefCell::new(Vec::new()),
			grip: Cell::new(None),
			cursor_rest: Cell::new(None),
			last_tap: Cell::new(None),
			pinch: Cell::default(),
			pressing: Cell::new(None),
			caret: Cell::new(None),
			ime: Cell::new(true),
			pressed_by: Cell::default(),
			touch_keyboard: TouchKeyboard::default(),
			marked: Cell::new(false),
			high_surrogate: Cell::new(None),
			alt_code: Cell::default(),
			live_resizing: Cell::new(false),
			fullscreen: RefCell::new(None),
			show_maximized: Cell::new(false),
			backdrop: Cell::new(Backdrop::Material),
			dark: Cell::new(false),
			reduce_motion: Cell::new(false),
			reduce_transparency: Cell::new(reduce_transparency()),
			increase_contrast: Cell::new(false),
			tablet_posture: Cell::new(false),
			title: options.title.clone(),
			#[cfg(feature = "tray")]
			taskbar_created,
			bar: RefCell::new(None),
			retired_bar: RefCell::new(None),
			bar_generation: Cell::new(0),
			popup: RefCell::new(None),
			open_menu: Cell::new(None),
			#[cfg(feature = "tray")]
			tray: RefCell::new(None),
			icons: WindowIcons::new(),
			a11y: Accessibility::new(),
			drag: Drag::new(),
			taskbar: Taskbar::new(),
			shortcuts: Shortcuts::new(),
			system: SystemState::new(),
			#[cfg(feature = "notifications")]
			toasts: Toasts::new(),
			#[cfg(feature = "share")]
			sharing: Sharing::new(),
			webviews: WebViews::new(),
			#[cfg(feature = "webview")]
			wpe: super::wpe::Views::new(),
			non_activating: options.non_activating,
			resign_to: Cell::new(ptr::null_mut()),
		}
	}

	/// The window handle.
	pub const fn hwnd(&self) -> HWND {
		self.hwnd.get()
	}

	/// Whether `other` is one of the window's child windows (a web view's).
	#[cfg(feature = "webview")]
	fn owns(&self, other: HWND) -> bool {
		// SAFETY: plain query; a null or stale handle answers false.
		!other.is_null() && unsafe { IsChild(self.hwnd(), other) } != 0
	}

	/// Never: without web views the window has no child windows.
	#[cfg(not(feature = "webview"))]
	#[inline]
	const fn owns(&self, _other: HWND) -> bool {
		false
	}

	/// The app's name (the window's initial title).
	#[cfg(feature = "notifications")]
	pub fn app_name(&self) -> &str {
		&self.title
	}

	/// Right after creation: the backdrop of a window with a material, for
	/// a [`Chrome::Client`] window rounded corners and the custom frame
	/// (`SWP_FRAMECHANGED` has `WM_NCCALCSIZE` lay it out), and for a
	/// [`Chrome::Bare`] window no corners, border, shadow or animations.
	fn init_frame(&self) {
		let hwnd = self.hwnd();
		self.apply_backdrop();
		if self.chrome.get() == Chrome::Client {
			frame::round_corners(hwnd);
			self.frame_changed();
		}
		if self.chrome.get() == Chrome::Bare {
			frame::bare(hwnd);
		}
	}

	/// Trades the custom frame ([`Decorations::Client`]) for the native
	/// caption ([`Decorations::Server`]) or back (see
	/// [`Host::request_decorations`]); a window not shown yet keeps its
	/// content size. [`Chrome::System`] and [`Chrome::None`] windows keep
	/// their caption.
	pub fn request_decorations(&self, decorations: Decorations) {
		let chrome = match decorations {
			Decorations::Client => Chrome::Client,
			Decorations::Server => Chrome::Integrated,
		};
		if !self.chrome.get().is_switchable() || self.chrome.replace(chrome) == chrome {
			return;
		}
		let hwnd = self.hwnd();
		if chrome == Chrome::Client {
			frame::round_corners(hwnd);
		}
		self.frame_changed();
		// SAFETY: plain query of this window.
		let shown = unsafe { IsWindowVisible(hwnd) } != 0;
		if !shown && !self.is_fullscreen() {
			self.place(self.size.get());
		}
	}

	/// Has the system recompute the non-client area (`WM_NCCALCSIZE`) and
	/// redraw the frame.
	fn frame_changed(&self) {
		// SAFETY: a frame-only change of this window.
		unsafe {
			SetWindowPos(
				self.hwnd(),
				ptr::null_mut(),
				0,
				0,
				0,
				0,
				SWP_NOMOVE
					| SWP_NOSIZE
					| SWP_NOZORDER
					| SWP_NOOWNERZORDER
					| SWP_NOACTIVATE
					| SWP_FRAMECHANGED,
			);
		}
	}

	/// Whether the window has the custom frame: its chrome is
	/// [`Chrome::Client`], it has no menu bar (which needs the caption) and
	/// is not in full screen.
	pub fn custom_frame(&self) -> bool {
		self.chrome.get() == Chrome::Client && !self.is_fullscreen() && !self.has_bar()
	}

	/// Who draws the window's title bar and controls.
	pub fn decorations(&self) -> Decorations {
		if self.custom_frame() {
			Decorations::Client
		} else {
			Decorations::Server
		}
	}

	/// Shows `backdrop` behind a window with a material (see
	/// [`Host::set_backdrop`]).
	pub fn set_backdrop(&self, backdrop: Backdrop) {
		self.backdrop.set(backdrop);
		self.apply_backdrop();
	}

	/// Applies [`Self::backdrop`] for the current full-screen state.
	fn apply_backdrop(&self) {
		if let Some(material) = self.material {
			let fullscreen = self.is_fullscreen();
			frame::set_backdrop(
				self.hwnd(),
				material,
				self.backdrop.get(),
				fullscreen,
				self.effects(),
			);
		}
	}

	/// Transparency Effects as the backdrop follows them: switched off, DWM
	/// fills its system backdrops solid, so without the `reduce-transparency`
	/// feature the accent policy blurs in their place and the window looks
	/// the same either way; with it the app hears of the switch and the
	/// backdrop shows what DWM draws.
	const fn effects(&self) -> frame::Effects {
		if cfg!(not(feature = "reduce-transparency")) && self.reduce_transparency.get() {
			frame::Effects::Off
		} else {
			frame::Effects::On
		}
	}

	/// Where the app draws its maximize control (view points), which the
	/// custom frame reports as the maximize button.
	pub fn set_maximize_rect(&self, rect: Option<DRect>) {
		self.maximize_button.set(rect);
	}

	/// `WM_NCHITTEST` with the custom frame (see [`frame::hit_test`]), with
	/// the app's maximize control in client px.
	fn hit_test(&self, lparam: LPARAM) -> LRESULT {
		let scale = self.scale.get();
		let maximize = self.maximize_button.get().map(|rect| RECT {
			left:   (rect.x * scale).round() as i32,
			top:    (rect.y * scale).round() as i32,
			right:  ((rect.x + rect.w) * scale).round() as i32,
			bottom: ((rect.y + rect.h) * scale).round() as i32,
		});
		frame::hit_test(self.hwnd(), lparam, maximize)
	}

	/// Whether a non-client mouse message's hit-test code `wparam` is the
	/// app's maximize control: `HTMAXBUTTON` from the custom frame.
	fn is_maximize_hit(&self, wparam: WPARAM) -> bool {
		wparam == HTMAXBUTTON as WPARAM && self.custom_frame()
	}

	/// What the pointer is over now: the hit-test code at the cursor, or
	/// `None` when another window (or a web view) is there.
	fn cursor_hit(&self) -> Option<LRESULT> {
		if !self.custom_frame() {
			return None;
		}
		let mut cursor = POINT { x: 0, y: 0 };
		// SAFETY: plain cursor and window queries.
		let over = unsafe {
			GetCursorPos(&mut cursor);
			WindowFromPoint(cursor)
		};
		let packed = (cursor.x as u16 as LPARAM) | ((cursor.y as u16 as LPARAM) << 16);
		(over == self.hwnd()).then(|| self.hit_test(packed))
	}

	/// The screen point packed in a non-client message's `lParam`, packed
	/// the same way in client coordinates.
	fn client_lparam(&self, lparam: LPARAM) -> LPARAM {
		let (x, y) = input::lparam_point(lparam);
		let mut point = POINT { x, y };
		// SAFETY: converts a screen point for this window.
		unsafe { ScreenToClient(self.hwnd(), &mut point) };
		(point.x as u16 as LPARAM) | ((point.y as u16 as LPARAM) << 16)
	}

	/// `WM_NCMOUSEMOVE` over the app's maximize control: an ordinary
	/// [`Event::PointerMove`] (the control hovers; Windows 11 opens the Snap
	/// Layouts flyout meanwhile), watching for the pointer to leave the
	/// non-client area.
	fn maximize_hovered(&self, lparam: LPARAM) {
		if self.cursor_rests() {
			return;
		}
		if !self.on_maximize.replace(true) {
			let mut track = TRACKMOUSEEVENT {
				cbSize:      mem::size_of::<TRACKMOUSEEVENT>() as u32,
				dwFlags:     TME_LEAVE | TME_NONCLIENT,
				hwndTrack:   self.hwnd(),
				dwHoverTime: 0,
			};
			// SAFETY: `track` is sized and names this window.
			unsafe { TrackMouseEvent(&mut track) };
		}
		self.dispatch(Event::PointerMove {
			pos:     self
				.point(input::lparam_point(self.client_lparam(lparam)))
				.as_vec2(),
			pressed: false,
			pointer: Pointer::MOUSE,
			mods:    input::held().modifiers(Keymap::Pc),
		});
	}

	/// The pointer moved from the app's maximize control to another
	/// non-client part (`WM_NCMOUSEMOVE`) or left the non-client area
	/// (`left`, `WM_NCMOUSELEAVE`): [`Event::PointerLeave`], unless a button
	/// is held or the pointer is back over the client area or the control
	/// (whose own messages follow).
	fn maximize_left(&self, left: bool) {
		if !self.on_maximize.replace(false) || self.buttons.get() != 0 {
			return;
		}
		let back = left
			&& self
				.cursor_hit()
				.is_some_and(|hit| hit == HTCLIENT as LRESULT || hit == HTMAXBUTTON as LRESULT);
		if !back {
			self.dispatch(Event::PointerLeave);
		}
	}

	/// Handles `msg`; `None` asks for default processing.
	fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
		match msg {
			WM_TICK => self.tick(),
			WM_WAKE => self.wake(),
			WM_TIMER if wparam == FRAME_TIMER => {
				// SAFETY: kills this window's own timer.
				unsafe { KillTimer(self.hwnd(), FRAME_TIMER) };
				self.timer_deadline.set(None);
				self.request_frame();
			},
			WM_TIMER if wparam == PINCH_TIMER => {
				self.end_pinch_if(|pinch| pinch.paused(input::ctrl_down()));
			},
			WM_PAINT => self.paint(),
			WM_ERASEBKGND => return Some(1),
			WM_SIZE if wparam != SIZE_MINIMIZED as usize => {
				self.notify_resize();
				// Restored from minimized: the frame held meanwhile ticks.
				self.pace();
			},
			WM_TOUCH_KEYBOARD => {
				self.touch_keyboard.told(wparam, lparam);
				self.notify_resize();
			},
			WM_DPICHANGED => {
				// SAFETY: `lParam` of `WM_DPICHANGED` is the suggested window
				// rect.
				let rect = unsafe { *(lparam as *const RECT) };
				// SAFETY: resizing this window to the system's suggestion.
				unsafe {
					SetWindowPos(
						self.hwnd(),
						ptr::null_mut(),
						rect.left,
						rect.top,
						rect.right - rect.left,
						rect.bottom - rect.top,
						SWP_NOZORDER | SWP_NOACTIVATE,
					);
				}
				tracing::debug!(scale = self.scale.get(), "scale changed");
				self.notify_resize();
				self.icons.update(self.hwnd());
				self.taskbar.dpi_changed(self.hwnd());
				#[cfg(feature = "tray")]
				self.with_tray(TrayIcon::look_changed);
				self.displays_changed();
			},
			WM_GETMINMAXINFO => {
				// SAFETY: `lParam` of `WM_GETMINMAXINFO` is a writable
				// `MINMAXINFO`.
				let info = unsafe { &mut *(lparam as *mut MINMAXINFO) };
				let (width, height) = self.frame_size(self.min_size);
				info.ptMinTrackSize = POINT { x: width, y: height };
			},
			WM_ENTERSIZEMOVE => {
				self.live_resizing.set(true);
				self.a11y.window_focus(false);
			},
			WM_EXITSIZEMOVE => {
				self.live_resizing.set(false);
				self.a11y.window_focus(self.has_focus());
				self.request_frame();
			},
			// The system's menu takes UI Automation's focus while it is open.
			WM_ENTERMENULOOP => self.a11y.window_focus(false),
			WM_EXITMENULOOP => self.a11y.window_focus(self.has_focus()),
			WM_GETOBJECT => return self.a11y.get_object(self.hwnd(), wparam, lparam),
			WM_ACCESSIBILITY => self.accessibility(),
			#[cfg(feature = "webview")]
			WM_WEBVIEW => self.web_pump(),
			WM_SETCURSOR if (lparam & 0xffff) as u32 == HTCLIENT => {
				self.apply_cursor();
				return Some(1);
			},
			WM_NCCALCSIZE if wparam != 0 && self.custom_frame() => {
				// SAFETY: this window's own `WM_NCCALCSIZE` with a non-zero
				// `wParam`.
				return Some(unsafe { frame::calc_size(self.hwnd(), wparam, lparam) });
			},
			WM_NCHITTEST if self.custom_frame() => return Some(self.hit_test(lparam)),
			// Activation changes as usual, but repaints no caption (`lParam`
			// -1).
			WM_NCACTIVATE if self.custom_frame() => {
				// SAFETY: default processing with the documented "don't repaint"
				// `lParam`.
				return Some(unsafe { DefWindowProcW(self.hwnd(), msg, wparam, -1) });
			},
			WM_NCMOUSEMOVE if self.is_maximize_hit(wparam) => self.maximize_hovered(lparam),
			WM_NCMOUSEMOVE | WM_NCMOUSELEAVE => {
				self.maximize_left(msg == WM_NCMOUSELEAVE);
				return None;
			},
			WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if self.is_maximize_hit(wparam) => {
				self.on_maximize.set(false);
				self.pointer_button(PointerButton::Primary, true, self.client_lparam(lparam));
			},
			WM_NCLBUTTONUP if self.is_maximize_hit(wparam) => {
				if self.buttons.get() & 1 != 0 {
					self.pointer_button(PointerButton::Primary, false, self.client_lparam(lparam));
				}
			},
			WM_MOUSEMOVE => self.pointer_moved(wparam, lparam),
			WM_MOUSELEAVE => {
				self.tracking.set(false);
				if self.buttons.get() == 0
					&& !self.on_maximize.get()
					&& self.cursor_hit() != Some(HTMAXBUTTON as LRESULT)
				{
					self.dispatch(Event::PointerLeave);
				}
			},
			WM_LBUTTONDOWN => self.pointer_button(PointerButton::Primary, true, lparam),
			WM_LBUTTONUP => self.pointer_button(PointerButton::Primary, false, lparam),
			WM_RBUTTONDOWN => self.pointer_button(PointerButton::Secondary, true, lparam),
			WM_RBUTTONUP => self.pointer_button(PointerButton::Secondary, false, lparam),
			WM_MBUTTONDOWN => self.pointer_button(PointerButton::Auxiliary, true, lparam),
			WM_MBUTTONUP => self.pointer_button(PointerButton::Auxiliary, false, lparam),
			// The side buttons (high word of `wParam`: `XBUTTON1` back,
			// `XBUTTON2` forward) want TRUE back.
			WM_XBUTTONDOWN | WM_XBUTTONUP => {
				let button = match (wparam >> 16) & 0xffff {
					1 => PointerButton::Back,
					2 => PointerButton::Forward,
					_ => return None,
				};
				self.pointer_button(button, msg == WM_XBUTTONDOWN, lparam);
				return Some(1);
			},
			WM_CAPTURECHANGED if lparam as HWND != self.hwnd() => self.buttons.set(0),
			WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP => {
				return self.contact_message(msg, input::pointer_id(wparam));
			},
			WM_NCPOINTERDOWN | WM_NCPOINTERUPDATE | WM_NCPOINTERUP => {
				return self.frame_contact(msg, wparam);
			},
			WM_POINTERCAPTURECHANGED => self.contact_lost(input::pointer_id(wparam)),
			WM_POINTERLEAVE => return self.contact_left(input::pointer_id(wparam)),
			WM_MOUSEWHEEL | WM_MOUSEHWHEEL => self.wheel(msg == WM_MOUSEHWHEEL, wparam, lparam),
			WM_KEYUP | WM_SYSKEYUP => {
				if wparam == usize::from(VK_CONTROL) {
					self.end_pinch();
				}
				if !self.key_up(KeyMessage::new(wparam, lparam)) {
					return None;
				}
			},
			WM_CHAR => self.typed(wparam as u16),
			// Without a menu bar Alt+letter has no menu to open: no beep.
			// Alt+Space still opens the window menu, and with a bar the default
			// processing opens the menu whose access key was typed.
			WM_SYSCHAR if wparam != usize::from(b' ') && !self.has_bar() => {},
			// A menu bar item (high word 0) or accelerator (1); controls send
			// their handle in `lParam`.
			WM_COMMAND if lparam == 0 && (wparam >> 16) & 0xffff <= 1 => {
				self.bar_command(wparam & 0xffff);
			},
			#[cfg(feature = "tray")]
			WM_TRAY => self.tray_event(wparam, lparam),
			#[cfg(feature = "notifications")]
			WM_TOAST => {
				// SAFETY: `WM_TOAST` carries the click a toast's activation
				// handler posted, taken once here.
				let clicked = unsafe { notify::clicked(lparam) };
				self.dispatch(clicked);
			},
			WM_SECOND_INSTANCE => self.second_instance(),
			#[cfg(feature = "share")]
			WM_SHARE => {
				if let Some(finished) = self.sharing.message(self.hwnd(), wparam, lparam) {
					self.dispatch(finished);
				}
			},
			// Clicked, a non-activating window takes the click without
			// activating.
			WM_MOUSEACTIVATE if self.non_activating => return Some(MA_NOACTIVATE as LRESULT),
			#[cfg(feature = "global-input")]
			WM_GLOBAL_INPUT => global_input::deliver(self, wparam, lparam),
			// Default processing sets the keyboard focus.
			#[cfg(feature = "share")]
			WM_ACTIVATE => {
				self
					.sharing
					.activated(self.hwnd(), wparam & 0xffff != WA_INACTIVE as usize);
				return None;
			},
			WM_HOTKEY => self.hot_key(wparam),
			// Default processing grants the request.
			WM_POWERBROADCAST => {
				self.power_broadcast(wparam);
				return None;
			},
			WM_WTSSESSION_CHANGE => self.session_changed(wparam),
			WM_DWMCOLORIZATIONCOLORCHANGED => self.accent_changed(),
			WM_DISPLAYCHANGE => self.displays_changed(),
			WM_DISPLAYS => self.displays_read(),
			_ if self.taskbar.is_button_created(msg) => self.taskbar.button_created(self.hwnd()),
			#[cfg(feature = "tray")]
			_ if msg == self.taskbar_created && msg != 0 => {
				self.with_tray(TrayIcon::taskbar_created);
			},
			WM_SETFOCUS => {
				if self.caret.get().is_some() {
					self.place_ime();
				}
				// Back from one of its web views: the window kept focus.
				if !self.owns(wparam as HWND) {
					self.a11y.window_focus(true);
					self.dispatch(Event::WindowFocus(true));
				}
			},
			// Focus moving into one of its web views stays in the window.
			WM_KILLFOCUS if self.owns(wparam as HWND) => {},
			WM_KILLFOCUS => {
				if self.set_pointer_lock(false) {
					self.dispatch(Event::PointerUnlocked);
				}
				self.end_pinch();
				self.a11y.window_focus(false);
				self.dispatch(Event::WindowFocus(false));
			},
			WM_SETTINGCHANGE => {
				self.settings_changed();
				return None;
			},
			WM_IME_SETCONTEXT => {
				// The app draws the composition inline.
				let lparam = lparam & !(ISC_SHOWUICOMPOSITIONWINDOW as LPARAM);
				// SAFETY: default processing with the adjusted flags.
				return Some(unsafe { DefWindowProcW(self.hwnd(), msg, wparam, lparam) });
			},
			WM_IME_STARTCOMPOSITION => self.place_ime(),
			WM_IME_COMPOSITION => self.composition(lparam as u32),
			WM_IME_ENDCOMPOSITION => {
				self.end_composition();
				return None;
			},
			// The close button, Alt+F4, the taskbar's Close window, the Close
			// role: the app may keep the window open. Not default processing,
			// which would destroy the window under a running callback.
			WM_CLOSE => {
				if !self.dispatch(Event::CloseRequested) {
					self.close();
				}
			},
			WM_DESTROY => self.detach(),
			_ => return None,
		}
		Some(0)
	}

	/// Centers the window on its monitor's work area with a client area of
	/// `size` points at the window's DPI.
	fn place(&self, size: DSize) {
		let (width, height) = self.frame_size(size);
		let work = monitor_rect(self.hwnd(), true);
		let width = width.min(work.right - work.left);
		let height = height.min(work.bottom - work.top);
		let x = work.left + (work.right - work.left - width) / 2;
		let y = work.top + (work.bottom - work.top - height) / 2;
		// SAFETY: positioning this thread's window.
		unsafe {
			SetWindowPos(
				self.hwnd(),
				ptr::null_mut(),
				x,
				y,
				width,
				height,
				SWP_NOZORDER | SWP_NOACTIVATE,
			);
		}
	}

	/// Outer window size (px) whose client area is `size` points at the
	/// window's DPI, styles and menu bar (one row); the custom frame has no
	/// caption or top border.
	fn frame_size(&self, size: DSize) -> (i32, i32) {
		// SAFETY: plain query of this window.
		self.frame_size_at(size, unsafe { GetDpiForWindow(self.hwnd()) })
	}

	/// Outer window size for a client area of `size` points at `dpi`.
	fn frame_size_at(&self, size: DSize, dpi: u32) -> (i32, i32) {
		let hwnd = self.hwnd();
		// SAFETY: plain queries of this window.
		let (style, ex_style, menu) = unsafe {
			(
				GetWindowLongPtrW(hwnd, GWL_STYLE) as u32,
				GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32,
				BOOL::from(!GetMenu(hwnd).is_null()),
			)
		};
		let scale = f64::from(dpi.max(1)) / BASE_DPI;
		let mut rect = RECT {
			left:   0,
			top:    0,
			right:  (size.w * scale).round() as i32,
			bottom: (size.h * scale).round() as i32,
		};
		// SAFETY: `rect` is writable.
		unsafe { AdjustWindowRectExForDpi(&mut rect, style, menu, ex_style, dpi) };
		if self.custom_frame() {
			rect.top = 0;
		}
		(rect.right - rect.left, rect.bottom - rect.top)
	}

	/// Starts the frame clock and settings, installs the app, and
	/// runs `attached` followed by the first resize + frame.
	fn attach(self: &Rc<Self>, app: Box<dyn App>) {
		let hwnd = self.hwnd();
		self.dark.set(dark_theme());
		self.reduce_motion.set(reduce_motion());
		self.increase_contrast.set(increase_contrast());
		self.tablet_posture.set(tablet_posture());
		set_dark_title_bar(hwnd, self.dark.get());
		self.icons.update(hwnd);
		let _ = self.pacer.set(Pacer::start(hwnd, WM_TICK));
		ime::enable(hwnd, false);
		self.a11y.attach(hwnd, self.has_focus());
		Drag::register(self);
		self.taskbar.attach(hwnd);
		system::attach(hwnd);
		self.measure();
		tracing::info!(
			width = self.size.get().w,
			height = self.size.get().h,
			scale = self.scale.get(),
			"window created"
		);
		self
			.client
			.replace(Some(Client { app, host: Host::new(Rc::clone(self)) }));
		self.attached.set(true);
		self.with_client(|app, host| app.attached(host));
		self.notify_resize();
		// Forwarded launches go to the first open window, from once its app
		// attached: launches forwarded meanwhile heard that this instance
		// still starts, and wait for it.
		if WINDOWS.with_borrow(|windows| windows.first().is_some_and(|first| first.hwnd() == hwnd)) {
			app_events::attach(hwnd);
		}
	}

	/// Whether the window is open: its app attached and not closed.
	pub const fn is_open(&self) -> bool {
		self.attached.get()
	}

	/// Closes the window: destroys it now, or, while its app runs a callback
	/// (another window's app may close it from one nested in it) or a
	/// `WebView2` callback is on the stack, once that returned
	/// ([`Deferred::Close`]), so its app and GPU surface go with the window
	/// rather than outliving it.
	pub fn close(&self) {
		if !self.attached.get() {
			return;
		}
		if self.client.borrow().is_none() || in_web_callback() {
			self.defer(Deferred::Close);
			return;
		}
		self.destroy();
	}

	/// Detaches the app first (destroying sends activation and focus
	/// messages synchronously, which must not reach it) and destroys the
	/// window, dropping the app ([`Self::detach`]).
	fn destroy(&self) {
		self.attached.set(false);
		// SAFETY: destroys this thread's window; `WM_DESTROY` detaches it.
		unsafe { DestroyWindow(self.hwnd()) };
	}

	/// Stops the frame clock and timer, removes the tray icon and the drop
	/// target, destroys the menu, unregisters the global shortcuts and
	/// session notifications, turns the global input monitor off, stops app
	/// sounds, releases the taskbar, drops the app and leaves the
	/// open windows; the last one ends the message loop.
	fn detach(&self) {
		tracing::info!("window closed");
		self.attached.set(false);
		self.drag.revoke(self.hwnd());
		#[cfg(feature = "notifications")]
		self.toasts.clear(self.hwnd());
		#[cfg(feature = "tray")]
		self.tray.replace(None);
		self.popup.replace(None);
		// SAFETY: detaches the menu so the window's destruction leaves it to
		// `MenuBar`'s drop.
		unsafe { SetMenu(self.hwnd(), ptr::null_mut()) };
		self.bar.replace(None);
		self.retired_bar.replace(None);
		self.shortcuts.clear(self.hwnd());
		self.taskbar.detach();
		self.icons.release(self.hwnd());
		self.webviews.close_all();
		#[cfg(feature = "webview")]
		self.wpe.close_all();
		system::detach(self.hwnd());
		#[cfg(feature = "global-input")]
		global_input::window_closed(self.hwnd());
		#[cfg(feature = "sound")]
		crate::sound::stop_all();
		if let Some(pacer) = self.pacer.get() {
			pacer.stop();
		}
		// SAFETY: this window's own timer; harmless when not set.
		unsafe { KillTimer(self.hwnd(), FRAME_TIMER) };
		let (closed, first) = WINDOWS.with_borrow_mut(|windows| {
			let at = windows.iter().position(|w| w.hwnd() == self.hwnd());
			let closed = at.map(|at| (at, windows.remove(at)));
			(closed, windows.first().map(|first| first.hwnd()))
		});
		match (first, &closed) {
			(Some(first), Some((0, _))) => app_events::attach(first),
			(Some(_), _) => {},
			// SAFETY: plain call on the windows' thread.
			(None, _) => unsafe { PostQuitMessage(0) },
		}
		// A callback running now drops it on return instead.
		drop(self.client.take());
	}

	/// Reads the client size and DPI into `size` and `scale`; returns the
	/// client size in px and the DPI.
	fn measure(&self) -> (i32, i32, u32) {
		let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
		// SAFETY: plain queries of this window.
		let dpi = unsafe {
			GetClientRect(self.hwnd(), &mut rect);
			GetDpiForWindow(self.hwnd())
		};
		let scale = f64::from(dpi.max(1)) / BASE_DPI;
		let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
		self.scale.set(scale);
		self
			.size
			.set(DSize { w: f64::from(width) / scale, h: f64::from(height) / scale });
		(width, height, dpi)
	}

	/// Size or DPI changed, or the on-screen keyboard over a window in full
	/// screen: `resized` then a synchronous `frame`. There the app gets the
	/// height above the keyboard, since Windows leaves the window under it;
	/// [`Self::size`] stays the client area's, which apps keep to open the
	/// window at again.
	fn notify_resize(&self) {
		if !self.attached.get() {
			return;
		}
		let (width, height, dpi) = self.measure();
		self.a11y.rescale(self.scale.get());
		self.webviews.rescale(self.scale.get());
		#[cfg(feature = "webview")]
		self.wpe.rescale(self.scale.get());
		let (mut size, scale) = (self.size.get(), self.scale.get());
		if self.is_fullscreen() {
			size.h = size
				.h
				.min(f64::from(self.touch_keyboard.room(self.hwnd())) / scale);
		}
		if width <= 0 || height <= 0 || self.delivered.get() == Some((size, dpi)) {
			return;
		}
		let requested = self.frame_requested.replace(false);
		let now = clock::now();
		let ran = self.with_client(|app, host| {
			app.resized(host, size.as_size(), scale);
			if let Some(pacer) = self.pacer.get() {
				pacer.resized(now);
			}
			app.frame(host, FrameTime { now, target: now });
		});
		if ran.is_none() {
			self.frame_requested.set(requested);
			self.queued.borrow_mut().push(Queued::Resize);
			return;
		}
		self.delivered.set(Some((size, dpi)));
		self.framed.set(true);
		self.pace();
	}

	/// Requests a frame on the next display refresh.
	pub fn request_frame(&self) {
		self.frame_requested.set(true);
		if self.attached.get() {
			self.pace();
		}
	}

	/// Applies the user ceiling to the composition clock.
	pub(super) fn set_frame_limit(&self, hz: Option<f64>) {
		if let Some(pacer) = self.pacer.get() {
			pacer.set_frame_limit(hz);
		}
	}

	/// Requests a frame after `seconds`; an earlier pending deadline wins.
	pub fn request_frame_after(&self, seconds: f64) {
		if seconds <= 0.0 {
			self.request_frame();
			return;
		}
		let due = clock::now() + seconds;
		if self
			.timer_deadline
			.get()
			.is_some_and(|deadline| deadline <= due)
		{
			return;
		}
		let ms = (seconds * 1000.0).ceil().min(f64::from(u32::MAX)) as u32;
		// SAFETY: (re)arms this window's own timer.
		unsafe { SetTimer(self.hwnd(), FRAME_TIMER, ms.max(1), None) };
		self.timer_deadline.set(Some(due));
	}

	/// Ticks while a frame is requested.
	fn pace(&self) {
		if let Some(pacer) = self.pacer.get() {
			pacer.want(self.frame_requested.get());
		}
	}

	/// A display refresh: one `frame` if requested. Minimized, a requested
	/// frame waits (ticking stops) until `WM_SIZE` restores the window, as
	/// macOS skips frames while a window is occluded: nothing would show.
	fn tick(&self) {
		let Some(pacer) = self.pacer.get() else {
			return;
		};
		pacer.ticked();
		// SAFETY: plain query of this window.
		let minimized = unsafe { IsIconic(self.hwnd()) } != 0;
		if !self.frame_requested.get() || !self.attached.get() || minimized {
			pacer.want(false);
			return;
		}
		let now = clock::now();
		if !pacer.allows_after_resize(now) {
			return;
		}
		self.frame_requested.set(false);
		let time = FrameTime { now, target: now + pacer.period() };
		if self
			.with_client(|app, host| app.frame(host, time))
			.is_none()
		{
			self.frame_requested.set(true);
		}
		self.framed.set(true);
		self.pace();
	}

	/// `WM_PAINT`: validates the window, fills the background until the app
	/// has drawn (a window with a material shows its backdrop instead), and
	/// asks for a frame (the window was exposed or restored).
	fn paint(&self) {
		let _span = tracing::trace_span!("paint").entered();
		// SAFETY: `PAINTSTRUCT` is plain data; all-zero is valid.
		let mut paint: PAINTSTRUCT = unsafe { mem::zeroed() };
		// SAFETY: paired Begin/EndPaint on this window; the brush lives as
		// long as `self`.
		unsafe {
			let dc = BeginPaint(self.hwnd(), &mut paint);
			if let Some(brush) = self.background
				&& !self.framed.get()
				&& !dc.is_null()
			{
				FillRect(dc, &paint.rcPaint, brush);
			}
			EndPaint(self.hwnd(), &paint);
		}
		self.request_frame();
	}

	/// Runs `f` with the app and host, then performs deferred work. Returns
	/// `None` when the app is already running a callback (re-entrancy).
	fn with_client<R>(&self, f: impl FnOnce(&mut dyn App, &mut Host) -> R) -> Option<R> {
		let mut client = self.client.borrow_mut().take()?;
		let callback = crate::window_commands::Callback::enter();
		let result = f(client.app.as_mut(), &mut client.host);
		self.restore_client(client, Some(callback));
		Some(result)
	}

	/// `WM_WEBVIEW`: delivers the stills decoded meanwhile, performs the host
	/// actions that waited for `WebView2` callbacks to return and closes the
	/// web views removed meanwhile.
	#[cfg(feature = "webview")]
	fn web_pump(&self) {
		self.webviews.deliver_stills(self);
		if in_web_callback() {
			return;
		}
		let client = self.client.borrow_mut().take();
		if let Some(client) = client {
			self.restore_client(client, None);
		}
		self.webviews.reap();
	}

	/// Puts the client back (drops it once the window closed) and drains
	/// deferred actions and queued work.
	fn restore_client(&self, client: Client, callback: Option<crate::window_commands::Callback>) {
		if self.attached.get() {
			self.client.replace(Some(client));
		} else {
			drop(client);
			self.deferred.borrow_mut().clear();
			self.queued.borrow_mut().clear();
			return;
		}
		drop(callback);
		loop {
			let deferred = if in_web_callback() {
				Vec::new()
			} else {
				mem::take(&mut *self.deferred.borrow_mut())
			};
			let queued = mem::take(&mut *self.queued.borrow_mut());
			if deferred.is_empty() && queued.is_empty() {
				break;
			}
			for action in deferred {
				self.perform(action);
			}
			for work in queued {
				match work {
					Queued::Event(event) => {
						self.dispatch(event);
					},
					Queued::Resize => self.notify_resize(),
					Queued::Wake => self.wake(),
				}
			}
		}
	}

	/// Queues a host action to run after the current callback.
	pub fn defer(&self, action: Deferred) {
		if self.is_open()
			&& let Some(shared) = window_of(self.hwnd())
		{
			crate::window_commands::submit(QueuedCommand(shared, action));
		}
	}

	/// Executes a deferred host action, or leaves it to [`Self::web_pump`]
	/// while a `WebView2` callback is on the stack.
	fn perform(&self, action: Deferred) {
		if in_web_callback() {
			self.deferred.borrow_mut().push(action);
			return;
		}
		let hwnd = self.hwnd();
		match action {
			Deferred::ContentSize(size) => self.set_content_size(size),
			Deferred::Frame(frame) => self.place_frame(frame),
			Deferred::Position(at) => {
				let size = system::window_frame(hwnd).size();
				self.place_frame(DRect::from_origin_size(at, size));
			},
			Deferred::RestorePlace { size, at: [x, y], scale } => {
				let dpi = (scale * BASE_DPI).round() as u32;
				let (w, h) = self.frame_size_at(size, dpi);
				system::set_window_pixels(hwnd, [x, y, w, h]);
				// Windows may assign a different DPI to a spanning frame;
				// native menus can also wrap at the destination width.
				// SAFETY: plain query of this window.
				if unsafe { GetDpiForWindow(hwnd) } != dpi || self.has_bar() {
					self.set_content_size(size);
				}
			},
			Deferred::Decorations(decorations) => self.request_decorations(decorations),
			#[cfg(feature = "webview")]
			Deferred::Web(action) => action.apply(self),
			Deferred::Window(action) => {
				if let Some(shared) = window_of(hwnd) {
					action.apply(shared);
				}
			},
			Deferred::Drag => {
				if self.is_fullscreen() {
					return;
				}
				let mut cursor = POINT { x: 0, y: 0 };
				self.buttons.set(0);
				// SAFETY: hands the press to the system's move loop, exactly
				// like a press on the caption; returns when it ends.
				unsafe {
					GetCursorPos(&mut cursor);
					ReleaseCapture();
					let packed = (cursor.x as u16 as isize) | ((cursor.y as u16 as isize) << 16);
					crate::window_commands::native_loop(|| {
						SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as WPARAM, packed)
					});
				}
			},
			Deferred::ToggleMaximized => {
				if self.is_fullscreen() {
					return;
				}
				// SAFETY: plain show-state changes of this window.
				unsafe {
					let command = if IsZoomed(hwnd) != 0 {
						SW_RESTORE
					} else {
						SW_MAXIMIZE
					};
					ShowWindow(hwnd, command);
				}
			},
			Deferred::Maximize => {
				if self.is_fullscreen() {
					return;
				}
				// SAFETY: plain show-state query and change of this window.
				unsafe {
					if IsZoomed(hwnd) == 0 {
						ShowWindow(hwnd, SW_MAXIMIZE);
					}
				}
			},
			Deferred::ToggleFullScreen => self.toggle_fullscreen(),
			// SAFETY: plain show-state change of this window.
			Deferred::Minimize => unsafe {
				ShowWindow(hwnd, SW_MINIMIZE);
			},
			// SAFETY: show-state and foreground changes of this thread's
			// window; a hot key's `WM_HOTKEY` lets it take the foreground.
			Deferred::Activate => unsafe {
				if IsIconic(hwnd) != 0 {
					ShowWindow(hwnd, SW_RESTORE);
				}
				SetForegroundWindow(hwnd);
			},
			Deferred::Close => self.close(),
			Deferred::Quit => close_all(),
			Deferred::Popup => crate::window_commands::native_loop(|| self.show_popups()),
			Deferred::StartDrag => crate::window_commands::native_loop(|| self.run_drag()),
			Deferred::Dialog(request) => {
				let reply = crate::window_commands::native_loop(|| request.run(hwnd));
				self.dispatch(reply);
			},
			Deferred::About => crate::window_commands::native_loop(|| self.about()),
			Deferred::TouchKeyboard => {
				if self.is_fullscreen() {
					self.touch_keyboard.watch(hwnd);
					// It may be up already.
					self.notify_resize();
				}
				self.touch_keyboard.ask(hwnd);
			},
		}
	}

	/// Prepares a drag of `data` out of the window (see
	/// [`Host::start_drag`]) while a pointer press or pressed move is being
	/// handled; runs it after the callback.
	pub fn start_drag(&self, data: &DragData, image: Option<(&Image, DVec2)>, allowed: DragOps) {
		let buttons = self.buttons.get();
		if !self.drag.sourcing() || buttons == 0 {
			return;
		}
		if self
			.drag
			.request(data, image, allowed, self.scale.get(), buttons)
		{
			self.defer(Deferred::StartDrag);
		}
	}

	/// Runs the requested drag in OLE's modal loop, which takes the mouse
	/// and swallows the buttons' release: the release is delivered as
	/// [`Event::PointerUp`] (at the pointer, per button that started the
	/// drag) right before [`Event::DragEnded`].
	fn run_drag(&self) {
		let Some(outgoing) = self.drag.take_pending() else {
			return;
		};
		let buttons = outgoing.buttons;
		self.buttons.set(0);
		// SAFETY: releases this thread's capture; `DoDragDrop` captures the
		// mouse itself.
		unsafe { ReleaseCapture() };
		let op = outgoing.run();
		let mut cursor = POINT { x: 0, y: 0 };
		// SAFETY: plain cursor query, converted for this window.
		unsafe {
			GetCursorPos(&mut cursor);
			ScreenToClient(self.hwnd(), &mut cursor);
		}
		let pos = self.point((cursor.x, cursor.y));
		let mods = input::held().modifiers(Keymap::Pc);
		for (bit, button) in [
			(1, PointerButton::Primary),
			(2, PointerButton::Secondary),
			(4, PointerButton::Auxiliary),
			(8, PointerButton::Back),
			(16, PointerButton::Forward),
		] {
			if buttons & bit != 0 {
				self.dispatch(Event::PointerUp {
					pos: pos.as_vec2(),
					button,
					pointer: Pointer::MOUSE,
					mods,
				});
			}
		}
		self.dispatch(Event::DragEnded(op));
	}

	/// Delivers a [`Proxy::wake`](crate::Proxy::wake) to the app (queued when
	/// a callback is running).
	fn wake(&self) {
		if !self.attached.get() {
			self.wake_queued.store(false, Ordering::Release);
			return;
		}
		if self
			.with_client(|app, host| {
				// Keep re-entrant wakes coalesced until the callback can run.
				// Clear first so work queued during it posts the next wake.
				self.wake_queued.store(false, Ordering::Release);
				app.wake(host);
			})
			.is_none()
		{
			self.queued.borrow_mut().push(Queued::Wake);
		}
	}

	/// `WM_ACCESSIBILITY`: delivers the adapter's activation (with a frame
	/// request, so the app sends its full tree) and the action requests UI
	/// Automation forwarded, in order.
	fn accessibility(&self) {
		if self.a11y.take_activation() {
			self.request_frame();
			self.dispatch(Event::AccessibilityActive(true));
		}
		while let Some(request) = self.a11y.next_action() {
			self.dispatch(Event::AccessibilityAction(request));
		}
	}

	/// Whether the window has keyboard focus.
	fn has_focus(&self) -> bool {
		// SAFETY: plain query of this thread's focus.
		unsafe { GetFocus() == self.hwnd() }
	}

	/// Delivers an event to the app (queued when a callback is running);
	/// returns whether it was consumed.
	pub fn dispatch(&self, event: Event) -> bool {
		if !self.attached.get() {
			return false;
		}
		let taken = self.client.borrow_mut().take();
		let Some(mut client) = taken else {
			self.queued.borrow_mut().push(Queued::Event(event));
			return false;
		};
		let callback = crate::window_commands::Callback::enter();
		// A page its WPE engine failed opens again, or moves to WebView2:
		// the app never hears of it.
		#[cfg(feature = "webview")]
		if let Event::WebView { id, event: crate::WebViewEvent::Failed(_) } = &event
			&& client.host.recover_webview(*id)
		{
			self.restore_client(client, Some(callback));
			return true;
		}
		self.drag.enter_callback(&event);
		let consumed = client.app.event(&mut client.host, event);
		self.drag.exit_callback();
		self.restore_client(client, Some(callback));
		consumed
	}

	/// Delivers `events` to the app in one callback, so that the host actions
	/// and events that handling one of them causes come after the last; queues
	/// them like [`dispatch`](Self::dispatch) when a callback is running.
	fn dispatch_together(&self, mut events: impl Iterator<Item = Event>) {
		if !self.attached.get() {
			return;
		}
		let delivered = self.with_client(|app, host| {
			for event in events.by_ref() {
				app.event(host, event);
			}
		});
		if delivered.is_none() {
			self.queued.borrow_mut().extend(events.map(Queued::Event));
		}
	}

	/// Key-down, before `TranslateMessage` (Alt codes aside, see
	/// [`alt_code`](Self::alt_code)): [`Event::Key`] first, then
	/// (unconsumed) the installed menu's accelerators, the Edit-menu and
	/// clipboard equivalents, the text field's key bindings while text input
	/// is on, and F11 full screen.
	/// Returns `true` when the key is used up (no `WM_CHAR`, no default
	/// processing); keys the IME is processing are left alone, and so are
	/// characters injected as `VK_PACKET` (`SendInput` with
	/// `KEYEVENTF_UNICODE`: Vietnamese input methods, on-screen keyboards),
	/// which are no key: their text comes as `WM_CHAR`.
	pub(super) fn key_down(&self, msg: &MSG) -> bool {
		if msg.hwnd != self.hwnd()
			|| !matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN)
			|| !self.attached.get()
		{
			return false;
		}
		let key = KeyMessage::new(msg.wParam, msg.lParam);
		if matches!(key.vk, VK_PROCESSKEY | VK_PACKET) {
			return false;
		}
		let held = input::held();
		let logical = key.key(held);
		let mods = held.modifiers(Keymap::Pc);
		let event = Event::Key {
			key: logical,
			code: key.code(),
			unshifted: key.unshifted(),
			chars: key.characters(logical, held),
			mods,
			repeat: key.repeat(),
			down: true,
		};
		if self.dispatch(event) {
			return true;
		}
		// Chords by their US keys on non-Latin layouts (Ctrl+С copies).
		let chord = crate::input::latin_key(logical, key.code());
		let accelerated = self
			.bar
			.borrow()
			.as_ref()
			.and_then(|bar| find_accelerator(&bar.entries, chord, mods, Keymap::Pc).cloned());
		if let Some(command) = accelerated {
			self.run_command(command);
			return true;
		}
		let text_input = if self.caret.get().is_some() {
			TextInput::On
		} else {
			TextInput::Off
		};
		match conventions::binding(chord, held, Keymap::Pc, text_input) {
			Some(Binding::Menu(command)) => return self.dispatch(Event::Command(command)),
			Some(Binding::Text(command)) => {
				if let Some(command) = command {
					self.dispatch(Event::Command(command));
				}
				return true;
			},
			None => {},
		}
		if let Some(command) = input::clipboard_command(chord, held) {
			return self.dispatch(Event::Command(command));
		}
		if key.vk == VK_F11 && held == Held::default() {
			self.toggle_fullscreen();
			return true;
		}
		false
	}

	/// Key-up: [`Event::Key`] (none for an injected character's release, as
	/// for its press); returns whether it was consumed.
	fn key_up(&self, key: KeyMessage) -> bool {
		if key.vk == VK_PACKET {
			return false;
		}
		let held = input::held();
		let logical = key.key(held);
		self.dispatch(Event::Key {
			key:       logical,
			code:      key.code(),
			unshifted: key.unshifted(),
			chars:     key.characters(logical, held),
			mods:      held.modifiers(Keymap::Pc),
			repeat:    false,
			down:      false,
		})
	}

	/// Alt codes, before `TranslateMessage`: while Alt alone is held,
	/// numeric-keypad digits (Num Lock on or off) compose a code instead of
	/// reaching the app (so they are neither Alt shortcuts nor Alt-prefixed
	/// terminal input), and releasing Alt types its character into the
	/// focused field. Any other key-down drops the code. Composing here
	/// rather than through `TranslateMessage` keeps the digits from the app
	/// while still knowing which `WM_CHAR` they produce (its 1–31 are bare
	/// control characters, not CP437's ☺…▼); since none of these messages
	/// reaches `TranslateMessage`, Windows composes no `WM_CHAR` of its own,
	/// and since Alt's release skips default processing it opens no menu.
	/// Returns `true` when the message is used up.
	pub(super) fn alt_code(&self, msg: &MSG) -> bool {
		let down = matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN);
		if msg.hwnd != self.hwnd()
			|| !self.attached.get()
			|| !(down || matches!(msg.message, WM_KEYUP | WM_SYSKEYUP))
		{
			return false;
		}
		let key = KeyMessage::new(msg.wParam, msg.lParam);
		let mut code = self.alt_code.get();
		let alt_alone = Held { alt: true, ..Held::default() };
		let used = match (down, key.numpad_digit()) {
			(true, Some(digit)) if input::held() == alt_alone => {
				if !key.repeat() {
					code.digit(digit);
				}
				true
			},
			(true, _) => {
				// Alt's own auto-repeat keeps the code.
				if key.vk != VK_MENU {
					code.cancel();
				}
				false
			},
			(false, Some(_)) => code.composing(),
			(false, None) if key.vk == VK_MENU && code.composing() => {
				let typed = code.finish().and_then(input::alt_code_char);
				self.key_up(key);
				if let Some(ch) = typed.filter(|ch| !ch.is_control())
					&& self.caret.get().is_some()
				{
					self.dispatch(Event::Text(ch.into()));
				}
				true
			},
			(false, None) => false,
		};
		self.alt_code.set(code);
		used
	}

	/// `WM_CHAR`: typed text for the focused field (surrogate pairs joined,
	/// control characters dropped: their keys arrive as commands).
	fn typed(&self, unit: u16) {
		if self.caret.get().is_none() {
			self.high_surrogate.set(None);
			return;
		}
		let units = match (self.high_surrogate.take(), unit) {
			(_, 0xd800..=0xdbff) => {
				self.high_surrogate.set(Some(unit));
				return;
			},
			(Some(high), 0xdc00..=0xdfff) => vec![high, unit],
			(_, unit) => vec![unit],
		};
		let text: String = char::decode_utf16(units)
			.filter_map(Result::ok)
			.filter(|ch| !ch.is_control())
			.collect();
		if !text.is_empty() {
			self.dispatch(Event::Text(text));
		}
	}

	/// Converts a client-area `lParam` point (px) to view points.
	fn point(&self, (x, y): (i32, i32)) -> DVec2 {
		let scale = self.scale.get();
		DVec2 { x: f64::from(x) / scale, y: f64::from(y) / scale }
	}

	/// The middle of the client area (client px) and that point on the
	/// screen; the client area's screen rect.
	fn client_middle(&self) -> ((i32, i32), POINT, RECT) {
		let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
		// SAFETY: `client` is a valid out-pointer for this window's rect.
		unsafe { GetClientRect(self.hwnd(), &mut client) };
		let middle = (client.right / 2, client.bottom / 2);
		let mut corner = POINT { x: 0, y: 0 };
		let mut at = POINT { x: middle.0, y: middle.1 };
		// SAFETY: valid points of this window's client area.
		unsafe {
			ClientToScreen(self.hwnd(), &mut corner);
			ClientToScreen(self.hwnd(), &mut at);
		}
		let screen = RECT {
			left:   corner.x,
			top:    corner.y,
			right:  corner.x + client.right,
			bottom: corner.y + client.bottom,
		};
		(middle, at, screen)
	}

	/// Locks the pointer (`on`): hidden, confined to the client area and
	/// held in its middle, its moves delivered as [`Event::PointerDelta`];
	/// or frees it. Whether it changed.
	pub fn set_pointer_lock(&self, on: bool) -> bool {
		if self.pointer_locked.replace(on) == on {
			return false;
		}
		if on {
			let (_, at, screen) = self.client_middle();
			// SAFETY: plain calls with a valid rect and point.
			unsafe {
				ClipCursor(&screen);
				SetCursorPos(at.x, at.y);
			}
		} else {
			// SAFETY: a null rect frees the cursor.
			unsafe { ClipCursor(ptr::null()) };
		}
		self.apply_cursor();
		true
	}

	/// A move of the locked pointer: how far it went from the middle, which
	/// it goes back to (the move that puts it back reports nothing).
	fn locked_moved(&self, lparam: LPARAM) {
		let (middle, at, screen) = self.client_middle();
		let (x, y) = input::lparam_point(lparam);
		if (x, y) == middle {
			return;
		}
		// SAFETY: plain calls with a valid rect and point; the window may
		// have moved or resized since the lock.
		unsafe {
			ClipCursor(&screen);
			SetCursorPos(at.x, at.y);
		}
		let scale = self.scale.get();
		self.dispatch(Event::PointerDelta {
			dx:   f64::from(x - middle.0) / scale,
			dy:   f64::from(y - middle.1) / scale,
			mods: input::held().modifiers(Keymap::Pc),
		});
	}

	/// Hover or drag movement; arms the leave notification.
	fn pointer_moved(&self, wparam: WPARAM, lparam: LPARAM) {
		if self.pointer_locked.get() {
			self.locked_moved(lparam);
			return;
		}
		if self.cursor_rests() {
			return;
		}
		let moved = self.mouse_at.replace(Some(lparam)) != Some(lparam);
		if moved && self.typing_hidden.replace(false) {
			self.apply_cursor();
		}
		if !self.tracking.replace(true) {
			let mut track = TRACKMOUSEEVENT {
				cbSize:      mem::size_of::<TRACKMOUSEEVENT>() as u32,
				dwFlags:     TME_LEAVE,
				hwndTrack:   self.hwnd(),
				dwHoverTime: 0,
			};
			// SAFETY: `track` is sized and names this window.
			unsafe { TrackMouseEvent(&mut track) };
		}
		let buttons = (MK_LBUTTON | MK_RBUTTON | MK_MBUTTON) as WPARAM;
		self.dispatch(Event::PointerMove {
			pos:     self.point(input::lparam_point(lparam)).as_vec2(),
			pressed: wparam & buttons != 0,
			pointer: Pointer::MOUSE,
			mods:    input::held().modifiers(Keymap::Pc),
		});
	}

	/// A contact takes the window along under the mouse cursor: the app hears
	/// that the pointer left.
	fn rest_cursor(&self) {
		self.cursor_rest.set(Some(cursor_at()));
		if self.buttons.get() == 0 {
			self.dispatch(Event::PointerLeave);
		}
	}

	/// Whether the mouse cursor is still where it was as a contact took the
	/// window along: a move over the window is the window's then, which Windows
	/// may repeat long after the contact lifted.
	fn cursor_rests(&self) -> bool {
		let rests = self
			.cursor_rest
			.get()
			.is_some_and(|rest| rest == cursor_at());
		if !rests {
			self.cursor_rest.set(None);
		}
		rests
	}

	/// Mouse press or release, with mouse capture while any button is held
	/// and click counts like AppKit's at the system's double-click time and
	/// distance.
	fn pointer_button(&self, button: PointerButton, down: bool, lparam: LPARAM) {
		if down && self.cursor_rest.take().is_some() && self.buttons.get() == 0 {
			// The mouse is in use where it rested: the app hears where first.
			self.pointer_moved(0, lparam);
		}
		let pos = self.point(input::lparam_point(lparam));
		let mods = input::held().modifiers(Keymap::Pc);
		let bit = match button {
			PointerButton::Primary => 1,
			PointerButton::Secondary => 2,
			PointerButton::Auxiliary => 4,
			PointerButton::Back => 8,
			PointerButton::Forward => 16,
		};
		if down {
			self.pressed_by.set(PointerType::Mouse);
			if self.buttons.get() == 0 {
				// SAFETY: captures the mouse for this thread's window.
				unsafe { SetCapture(self.hwnd()) };
			}
			self.buttons.update(|held| held | bit);
			let press =
				Press::next(self.last_press.get(), clock::now(), pos, button, self.multi_click());
			self.last_press.set(Some(press));
			self.end_pinch();
			self
				.pressing
				.set((button == PointerButton::Primary).then_some(Pressing::Mouse));
			self.dispatch(Event::PointerDown {
				pos: pos.as_vec2(),
				button,
				clicks: press.clicks,
				pointer: Pointer::MOUSE,
				mods,
			});
			self.pressing.set(None);
		} else {
			let held = self.buttons.get();
			self.buttons.set(held & !bit);
			if held != 0 && held & !bit == 0 {
				// SAFETY: releases this thread's capture.
				unsafe { ReleaseCapture() };
			}
			self.dispatch(Event::PointerUp {
				pos: pos.as_vec2(),
				button,
				pointer: Pointer::MOUSE,
				mods,
			});
		}
	}

	/// `WM_POINTERDOWN`/`UPDATE`/`UP` of a pen or touch contact: a touch
	/// down, move or lift is [`Event::PointerDown`] (left button, taps
	/// counted like clicks), a pressed [`Event::PointerMove`] and
	/// [`Event::PointerUp`]; a pen in range but not touching hovers with
	/// unpressed moves; a canceled contact is [`Event::PointerCancel`]. The
	/// contact holding the window ([`Self::grip`]) moves or sizes it instead;
	/// the app hears of one on a corner only once it lifts as a tap.
	/// Handled messages return 0 so Windows synthesizes no mouse messages
	/// from them; the mouse and touchpad get default processing (they keep
	/// the `WM_MOUSE*` path).
	fn contact_message(&self, msg: u32, id: u32) -> Option<LRESULT> {
		let contact = input::contact(id)?;
		if contact.flags & POINTER_FLAG_CANCELED != 0 {
			self.contact_lost(id);
			return Some(0);
		}
		if let Some(grip) = self.grip.get().filter(|grip| grip.id == id) {
			if msg != WM_POINTERUP {
				self.follow(grip, contact.screen);
				return Some(0);
			}
			self.grip.set(None);
			let (.., client) = self.client_middle();
			// Not beside another contact, whose scroll it would end.
			if self.contacts.borrow().is_empty()
				&& grip.tapped(clock::now(), window_rect(self.hwnd()), client)
			{
				let pressure = input::pressure_of(None, true);
				let pointer = Pointer { pressure, ..contact.pointer };
				self.tell_contact(WM_POINTERDOWN, id, &Contact {
					screen: grip.from,
					pointer,
					..contact
				});
				// It is up already: no press to drag the window by.
				self.grip.set(None);
				self.tell_contact(msg, id, &contact);
			}
			return Some(0);
		}
		if msg == WM_POINTERDOWN
			&& !self.contacts.borrow().contains(&id)
			&& let Some(corner) = self.corner_under(&contact)
		{
			self.hold(id, contact.screen, Some(corner));
			return Some(0);
		}
		self.tell_contact(msg, id, &contact);
		Some(0)
	}

	/// Tells the app what `msg` of `contact` is to it
	/// ([`Self::contact_message`]).
	fn tell_contact(&self, msg: u32, id: u32, contact: &Contact) {
		let pointer = contact.pointer;
		let mut client = contact.screen;
		// SAFETY: converts a screen point for this window.
		unsafe { ScreenToClient(self.hwnd(), &mut client) };
		let pos = self.point((client.x, client.y));
		let mods = input::held().modifiers(Keymap::Pc);
		let down = self.contacts.borrow().contains(&id);
		let hovering = pointer.kind == PointerType::Pen && !contact.in_contact();
		match msg {
			WM_POINTERDOWN if !down => {
				self.contacts.borrow_mut().push(id);
				self.pressed_by.set(pointer.kind);
				let clicks = if pointer.primary {
					let limits = self.multi_click().for_taps();
					let tap = Press::next(
						self.last_tap.get(),
						clock::now(),
						pos,
						PointerButton::Primary,
						limits,
					);
					self.last_tap.set(Some(tap));
					tap.clicks
				} else {
					1
				};
				self.end_pinch();
				self.pressing.set(
					pointer
						.primary
						.then_some(Pressing::Contact { id, at: contact.screen }),
				);
				self.dispatch(Event::PointerDown {
					pos: pos.as_vec2(),
					button: PointerButton::Primary,
					clicks,
					pointer,
					mods,
				});
				self.pressing.set(None);
			},
			WM_POINTERUP if down => {
				self.contacts.borrow_mut().retain(|&held| held != id);
				self.dispatch(Event::PointerUp {
					pos: pos.as_vec2(),
					button: PointerButton::Primary,
					pointer,
					mods,
				});
			},
			WM_POINTERUPDATE if down || hovering => {
				self.dispatch(Event::PointerMove { pos: pos.as_vec2(), pressed: down, pointer, mods });
			},
			_ => {},
		}
	}

	/// `WM_NCPOINTERDOWN`/`UPDATE`/`UP` of a contact that landed on the
	/// window's frame. A finger on a bottom corner ([`Self::corner_under`]), or
	/// on the resize band along the top of the client area, which is the
	/// app's title bar to it and too thin to aim for, is handled like one in
	/// the client area; default processing sizes the window with the others.
	/// So is a contact on the app's maximize button in tablet posture, which
	/// Snap Layouts makes non-client even for touch: the button gets it, and
	/// the mouse's hit test stays what Snap Layouts needs.
	fn frame_contact(&self, msg: u32, wparam: WPARAM) -> Option<LRESULT> {
		let id = input::pointer_id(wparam);
		if msg == WM_NCPOINTERDOWN {
			let hit = (wparam >> 16) & 0xffff;
			if !(self.tablet_posture.get() && self.is_maximize_hit(hit)) {
				let contact = input::contact(id)?;
				let (.., client) = self.client_middle();
				let top = matches!(hit as u32, HTTOP | HTTOPLEFT | HTTOPRIGHT)
					&& (client.left..client.right).contains(&contact.screen.x)
					&& contact.screen.y >= client.top;
				if contact.pointer.kind != PointerType::Touch
					|| !top && self.corner_under(&contact).is_none()
				{
					return None;
				}
			}
			return self.contact_message(WM_POINTERDOWN, id);
		}
		if !self.holds(id) && !self.contacts.borrow().contains(&id) {
			return None;
		}
		let msg = if msg == WM_NCPOINTERUP {
			WM_POINTERUP
		} else {
			WM_POINTERUPDATE
		};
		self.contact_message(msg, id)
	}

	/// The bottom corner the primary touch `contact` is on, by which it sizes
	/// the window: one with a sizing border, not maximized.
	fn corner_under(&self, contact: &Contact) -> Option<Corner> {
		if contact.pointer.kind != PointerType::Touch || !contact.pointer.primary {
			return None;
		}
		// SAFETY: plain query of this window.
		let style = unsafe { GetWindowLongPtrW(self.hwnd(), GWL_STYLE) } as u32;
		if style & (WS_THICKFRAME | WS_MAXIMIZE) != WS_THICKFRAME {
			return None;
		}
		let (.., client) = self.client_middle();
		grip::corner_at(contact.screen, client, (grip::CORNER * self.scale.get()).round() as i32)
	}

	/// Moves the window with the press being dispatched (see
	/// [`Host::begin_window_drag`]): the mouse in the system's move loop, which
	/// a contact is not seen by, so that one holds the window itself.
	pub fn begin_window_drag(&self) {
		match self.pressing.get() {
			Some(Pressing::Mouse) => self.defer(Deferred::Drag),
			Some(Pressing::Contact { id, at }) if !self.is_fullscreen() => self.hold(id, at, None),
			_ => {},
		}
	}

	/// Has contact `id`, which landed at `from` (screen px), hold the window by
	/// `corner`, or to move it. The app hears no more of it, as it hears no
	/// release of the mouse from the system's move loop.
	fn hold(&self, id: u32, from: POINT, corner: Option<Corner>) {
		self.contacts.borrow_mut().retain(|&held| held != id);
		let hwnd = self.hwnd();
		// SAFETY: plain query of this window.
		let zoomed = unsafe { IsZoomed(hwnd) } != 0;
		let (since, frame, work) = (clock::now(), window_rect(hwnd), work_area(from));
		self
			.grip
			.set(Some(Grip { id, since, from, frame, work, corner, zoomed, moving: false }));
	}

	/// Whether contact `id` holds the window.
	fn holds(&self, id: u32) -> bool {
		self.grip.get().is_some_and(|grip| grip.id == id)
	}

	/// Has the window follow the contact holding it, now at `at` (screen px),
	/// once it went further than a tap does; a maximized one restores under it.
	fn follow(&self, mut grip: Grip, at: POINT) {
		let hwnd = self.hwnd();
		let work = work_area(at);
		let at = grip::confine(at, work);
		// SAFETY: plain queries of this window.
		let (zoomed, minimized, dpi) =
			unsafe { (IsZoomed(hwnd) != 0, IsIconic(hwnd) != 0, GetDpiForWindow(hwnd)) };
		if self.is_fullscreen() || minimized || zoomed != grip.zoomed {
			// A shortcut made it so while it was held: it stays.
			return;
		}
		if !grip.moving {
			if !grip.drags(at, grip::SLOP * self.scale.get()) {
				return;
			}
			grip.moving = true;
			// The window goes along, so the next press may well land on the same
			// spot of it: that is no double tap.
			self.last_tap.set(None);
			self.grip.set(Some(grip));
			self.rest_cursor();
		}
		if zoomed {
			grip = self.restore_under(grip, at);
		}
		let (least, flags) = match grip.corner {
			Some(_) => (self.frame_size(self.min_size), SWP_NOZORDER | SWP_NOACTIVATE),
			None => ((0, 0), SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE),
		};
		let RECT { left, top, right, bottom } = grip.frame_at(at, work, least);
		// SAFETY: positioning this thread's window.
		unsafe {
			SetWindowPos(hwnd, ptr::null_mut(), left, top, right - left, bottom - top, flags);
		}
		// SAFETY: plain query of this window.
		if unsafe { GetDpiForWindow(hwnd) } != dpi && self.holds(grip.id) {
			// Mostly on a display of another scale now, it took the rect the
			// system suggested (`WM_DPICHANGED`): the contact holds that one.
			self
				.grip
				.set(Some(Grip { from: at, frame: window_rect(hwnd), ..grip }));
		}
	}

	/// Restores the maximized window under the contact holding it, now at `at`
	/// (screen px), like the system's move loop does under the mouse.
	fn restore_under(&self, grip: Grip, at: POINT) -> Grip {
		let hwnd = self.hwnd();
		let length = mem::size_of::<WINDOWPLACEMENT>() as u32;
		let mut placement = WINDOWPLACEMENT { length, ..Default::default() };
		// SAFETY: plain query of this window; `placement` is sized.
		unsafe { GetWindowPlacement(hwnd, &mut placement) };
		let grip = grip.restored(at, placement.rcNormalPosition);
		self.grip.set(Some(grip));
		// Workspace coordinates: off by a taskbar at the top or left, which the
		// caller's move makes up for.
		placement.rcNormalPosition = grip.frame;
		placement.showCmd = SW_SHOWNORMAL as u32;
		// SAFETY: a show-state and position change of this window; `placement`
		// is sized.
		unsafe { SetWindowPlacement(hwnd, &placement) };
		grip
	}

	/// The system took contact `id` away (`WM_POINTERCAPTURECHANGED`, a
	/// canceled pointer): [`Event::PointerCancel`] if it was down here. The
	/// window stays where a contact that held it left it.
	fn contact_lost(&self, id: u32) {
		if self.holds(id) {
			self.grip.set(None);
			return;
		}
		let mut contacts = self.contacts.borrow_mut();
		let Some(index) = contacts.iter().position(|&held| held == id) else {
			return;
		};
		contacts.remove(index);
		drop(contacts);
		self.dispatch(Event::PointerCancel { id });
	}

	/// `WM_POINTERLEAVE`: a hovering pen left the window or its range
	/// ([`Event::PointerLeave`]); touches only leave after lifting and never
	/// hovered.
	fn contact_left(&self, id: u32) -> Option<LRESULT> {
		let contact = input::contact(id)?;
		if contact.pointer.kind == PointerType::Pen && !self.contacts.borrow().contains(&id) {
			self.dispatch(Event::PointerLeave);
		}
		Some(0)
	}

	/// The system's double-click time and distance (half the double-click
	/// rectangle), in seconds and points.
	fn multi_click(&self) -> MultiClick {
		// SAFETY: plain system queries.
		let (width, height) =
			unsafe { (GetSystemMetrics(SM_CXDOUBLECLK), GetSystemMetrics(SM_CYDOUBLECLK)) };
		MultiClick {
			interval: system::double_click_time().as_secs_f64(),
			slop:     f64::from(width.max(height)) / 2.0 / self.scale.get(),
		}
	}

	/// A step of a touchpad pinch at `pos`: its phased [`Event::Magnify`]s.
	fn pinch_step(&self, pos: Vec2, notches: f64) {
		let mut pinch = self.pinch.get();
		let events = pinch.step(pos, notches);
		self.pinch.set(pinch);
		// SAFETY: (re)arms this window's own timer.
		unsafe { SetTimer(self.hwnd(), PINCH_TIMER, pinch::PAUSE_MS, None) };
		// Were the app to open a dialog as the pinch begins, losing the focus
		// would end it ahead of its first step.
		self.dispatch_together(events);
	}

	/// Ends the touchpad pinch under way, if there is one.
	fn end_pinch(&self) {
		self.end_pinch_if(Pinch::end);
	}

	/// Ends the touchpad pinch if `over` does, delivering the event it gives.
	fn end_pinch_if(&self, over: impl FnOnce(&mut Pinch) -> Option<Event>) {
		let mut pinch = self.pinch.get();
		let ended = over(&mut pinch);
		self.pinch.set(pinch);
		if let Some(ended) = ended {
			// SAFETY: kills this window's own timer.
			unsafe { KillTimer(self.hwnd(), PINCH_TIMER) };
			self.dispatch(ended);
		}
	}

	/// Wheel: [`Event::Scroll`] in DOM sign and points (Shift turns a
	/// vertical wheel horizontal), or [`Event::Magnify`] for Ctrl+wheel: one
	/// phased gesture for a touchpad pinch, which arrives that way, phaseless
	/// steps otherwise.
	fn wheel(&self, horizontal: bool, wparam: WPARAM, lparam: LPARAM) {
		let (x, y) = input::lparam_point(lparam);
		let mut client = POINT { x, y };
		// SAFETY: converts a screen point for this window.
		unsafe { ScreenToClient(self.hwnd(), &mut client) };
		let pos: crate::Vec2 = self.point((client.x, client.y)).as_vec2();
		let notches = input::wheel_notches(wparam);
		let held = input::held();
		if !horizontal && !held.shift && input::is_pinch_step(wparam, self.pinch.get().under_way()) {
			self.pinch_step(pos, notches);
			return;
		}
		// Fingers scrolling under a held Ctrl may turn the wheel by exactly a
		// notch once: the zoom steps that follow are not that pinch's.
		self.end_pinch();
		if held.ctrl && !horizontal && !held.shift {
			self.dispatch(Event::Magnify {
				pos,
				delta: conventions::notch_magnification(notches),
				phase: ScrollPhase::None,
			});
			return;
		}
		let size = self.size.get();
		let (mut dx, mut dy) = if horizontal {
			(notches * input::wheel_step(true, size.w), 0.0)
		} else {
			(0.0, -notches * input::wheel_step(false, size.h))
		};
		if held.shift && dx == 0.0 {
			(dx, dy) = (dy, 0.0);
		}
		self.dispatch(Event::Scroll {
			pos,
			dx,
			dy,
			precise: false,
			phase: ScrollPhase::None,
			momentum: ScrollPhase::None,
			mods: held.modifiers(Keymap::Pc),
		});
	}

	/// Sets the cursor shape and applies it when the pointer is over (or
	/// captured by) the client area.
	pub fn set_cursor(&self, cursor: Cursor) {
		self.cursor.set(cursor);
		if self.tracking.get() || self.buttons.get() != 0 {
			self.apply_cursor();
		}
	}

	/// Hides the pointer over the client area until the mouse moves, when
	/// the system's "Hide pointer while typing" (`SPI_GETMOUSEVANISH`) is on.
	pub fn hide_pointer(&self) {
		if mouse_vanish() && !self.typing_hidden.replace(true) && self.tracking.get() {
			self.apply_cursor();
		}
	}

	/// Shows the requested cursor (`Hidden`: none): the nearest system one
	/// ([`set_system`](super::cursor::set_system)), a custom cursor drawn at
	/// the window's scale (its fallback if it cannot be).
	fn apply_cursor(&self) {
		let cursor = if self.typing_hidden.get() || self.pointer_locked.get() {
			Cursor::None
		} else {
			self.cursor.get()
		};
		let cursor = match cursor {
			Cursor::Custom { id, angle } => {
				if let Some(custom) = super::cursor::custom(id, angle, self.scale.get()) {
					// SAFETY: a live cursor the cache keeps for the thread.
					unsafe { SetCursor(custom) };
					return;
				}
				cursor.keyword()
			},
			cursor => cursor,
		};
		super::cursor::set_system(cursor);
	}

	/// Enables (`Some`, with the caret rect in view points) or disables text
	/// input and the IME (unless [`Self::set_ime`] turned it off).
	pub fn set_text_input(&self, caret: Option<DRect>) {
		let previous = self.caret.replace(caret);
		let hwnd = self.hwnd();
		match (previous, caret) {
			(None, Some(_)) => {
				ime::enable(hwnd, self.ime.get());
				self.place_ime();
			},
			(Some(old), Some(new)) if old != new => self.place_ime(),
			(Some(_), None) => {
				self.high_surrogate.set(None);
				if self.marked.replace(false) {
					ime::cancel(hwnd);
				}
				ime::enable(hwnd, false);
			},
			_ => {},
		}
	}

	/// A tap of `kind` ([`Host::tapped`]): a finger's asks for the on-screen
	/// keyboard ([`touch_keyboard::wanted`]).
	pub fn tapped(&self, kind: PointerType) {
		let typing = self.caret.get().is_some() && self.has_focus();
		if touch_keyboard::wanted(kind, self.pressed_by.get(), typing) {
			self.defer(Deferred::TouchKeyboard);
		}
	}

	/// Turns the IME on (the default) or off for focused text fields: off,
	/// the window has no input context and keys type through the keyboard
	/// layout alone. A composition in progress ends.
	pub fn set_ime(&self, on: bool) {
		if self.ime.replace(on) == on || self.caret.get().is_none() {
			return;
		}
		let hwnd = self.hwnd();
		if on {
			ime::enable(hwnd, true);
			self.place_ime();
			return;
		}
		if self.marked.get() {
			self.end_composition();
			ime::cancel(hwnd);
		}
		ime::enable(hwnd, false);
	}

	/// Ends the composition in progress without committing it: the app
	/// committed it itself, and the IME forgets it.
	pub fn discard_composition(&self) {
		if self.marked.get() {
			self.end_composition();
			ime::cancel(self.hwnd());
		}
	}

	/// Places the IME windows at the caret.
	fn place_ime(&self) {
		let Some(caret) = self.caret.get() else {
			return;
		};
		let scale = self.scale.get();
		let px = |v: f64| (v * scale).round() as i32;
		ime::place(self.hwnd(), RECT {
			left:   px(caret.x),
			top:    px(caret.y),
			right:  px(caret.x + caret.w),
			bottom: px(caret.y + caret.h),
		});
	}

	/// `WM_IME_COMPOSITION`: committed text ends the composition and arrives
	/// as [`Event::Text`]; the ongoing composition as [`Event::Preedit`].
	fn composition(&self, flags: u32) {
		if self.caret.get().is_none() {
			return;
		}
		let update = ime::update(self.hwnd(), flags);
		if let Some(result) = update.result {
			self.end_composition();
			if !result.is_empty() {
				self.dispatch(Event::Text(result));
			}
		}
		match update.preedit {
			Some((text, _)) if text.is_empty() => self.end_composition(),
			Some((text, cursor)) => {
				self.marked.set(true);
				self.dispatch(Event::Preedit { text, cursor });
			},
			None => {},
		}
	}

	/// Reports the end of a non-empty composition.
	fn end_composition(&self) {
		if self.marked.replace(false) {
			self.dispatch(Event::Preedit { text: String::new(), cursor: None });
		}
	}

	/// Whether the window is in full screen.
	pub fn is_fullscreen(&self) -> bool {
		self.fullscreen.borrow().is_some()
	}

	/// F11: covers the monitor with a borderless window, or restores the
	/// windowed placement. [`Event::Fullscreen`] precedes the resize, like
	/// AppKit's `windowWillEnterFullScreen:`.
	fn toggle_fullscreen(&self) {
		let hwnd = self.hwnd();
		let restore = self.fullscreen.borrow_mut().take();
		if let Some(mut restore) = restore {
			let keyboard = self.touch_keyboard.unwatch();
			if let Some(home) = restore.home.filter(|_| !keyboard) {
				restore.placement.rcNormalPosition = home;
			}
			self.apply_backdrop();
			self.dispatch(Event::Fullscreen(false));
			let bar = self.bar_handle();
			// SAFETY: restores this window's saved style, menu bar and
			// placement.
			unsafe {
				SetWindowLongPtrW(hwnd, GWL_STYLE, restore.style);
				SetMenu(hwnd, bar);
				SetWindowPlacement(hwnd, &restore.placement);
				SetWindowPos(
					hwnd,
					ptr::null_mut(),
					0,
					0,
					0,
					0,
					SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
				);
			}
			return;
		}
		// SAFETY: `WINDOWPLACEMENT` is plain data; all-zero is valid.
		let mut placement: WINDOWPLACEMENT = unsafe { mem::zeroed() };
		placement.length = mem::size_of::<WINDOWPLACEMENT>() as u32;
		// SAFETY: plain queries of this window; `placement` is sized.
		let style = unsafe {
			GetWindowPlacement(hwnd, &mut placement);
			GetWindowLongPtrW(hwnd, GWL_STYLE)
		};
		let monitor = monitor_rect(hwnd, false);
		let (size, frame, _) = self.windowed_place();
		let asked = self.touch_keyboard.asked();
		let home = asked
			.then(|| {
				self
					.touch_keyboard
					.normal_home(hwnd, placement.rcNormalPosition)
			})
			.flatten();
		self
			.fullscreen
			.replace(Some(Restore { style, placement, place: (size, frame), home }));
		if asked {
			self.touch_keyboard.watch(hwnd);
		}
		self.apply_backdrop();
		self.dispatch(Event::Fullscreen(true));
		let windowed = WS_OVERLAPPEDWINDOW as isize;
		// SAFETY: restyles and resizes this window; the menu bar is hidden
		// (its accelerators stay active) and kept in `bar`.
		unsafe {
			SetMenu(hwnd, ptr::null_mut());
			SetWindowLongPtrW(hwnd, GWL_STYLE, (style & !windowed) | WS_POPUP as isize);
			SetWindowPos(
				hwnd,
				HWND_TOP,
				monitor.left,
				monitor.top,
				monitor.right - monitor.left,
				monitor.bottom - monitor.top,
				SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
			);
		}
	}

	/// Maximizes the window unless it is in full screen or maximized: a
	/// shown window after the current callback returns, one not shown yet
	/// as it first shows, from [`open`] or an activating `Window::show` (a
	/// non-activating one shows restored).
	pub fn maximize(&self) {
		if self.is_fullscreen() {
			return;
		}
		// SAFETY: plain query of this window.
		if unsafe { IsWindowVisible(self.hwnd()) } != 0 {
			self.defer(Deferred::Maximize);
		} else {
			self.show_maximized.set(true);
		}
	}

	/// Whether [`Self::maximize`] waits for the window's first showing; it
	/// no longer does.
	pub(super) fn take_show_maximized(&self) -> bool {
		self.show_maximized.take()
	}

	/// The client size in points and outer frame in pixels; for a maximized
	/// window, the normal bounds and a flag to maximize after reopening; in
	/// full screen, the bounds it had before; for one clear of the on-screen
	/// keyboard, [`Self::place_off_keyboard`].
	pub fn windowed_place(&self) -> (DSize, [i32; 4], bool) {
		if let Some(restore) = &*self.fullscreen.borrow() {
			let (size, frame) = restore.place;
			return (size, frame, false);
		}
		let hwnd = self.hwnd();
		// SAFETY: plain query of this window.
		if unsafe { IsZoomed(hwnd) } == 0 {
			let (size, frame) = self
				.place_off_keyboard()
				.unwrap_or_else(|| (self.size.get(), system::window_pixels(hwnd)));
			return (size, frame, false);
		}
		// SAFETY: `WINDOWPLACEMENT` is plain data; all-zero is valid.
		let mut placement: WINDOWPLACEMENT = unsafe { mem::zeroed() };
		placement.length = mem::size_of::<WINDOWPLACEMENT>() as u32;
		// SAFETY: plain queries of this window; `placement` is sized.
		let ex_style = unsafe {
			GetWindowPlacement(hwnd, &mut placement);
			GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32
		};
		// Workspace coordinates: those of a window with a taskbar button
		// count from the primary monitor's work area.
		let (dx, dy) = if ex_style & accessory::WS_EX_TOOLWINDOW == 0 {
			// SAFETY: `MONITORINFO` is plain data; all-zero is valid.
			let mut info: MONITORINFO = unsafe { mem::zeroed() };
			info.cbSize = mem::size_of::<MONITORINFO>() as u32;
			// SAFETY: `info` is sized; the primary monitor always exists.
			unsafe {
				GetMonitorInfoW(
					MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY),
					&mut info,
				)
			};
			(info.rcWork.left - info.rcMonitor.left, info.rcWork.top - info.rcMonitor.top)
		} else {
			(0, 0)
		};
		let normal = placement.rcNormalPosition;
		let frame = [
			normal.left + dx,
			normal.top + dy,
			normal.right - normal.left,
			normal.bottom - normal.top,
		];
		(self.client_size(frame), frame, true)
	}

	/// While Windows has the window clear of the on-screen keyboard, the client
	/// size in points and outer frame in pixels it goes back to as that goes.
	pub fn place_off_keyboard(&self) -> Option<(DSize, [i32; 4])> {
		let hwnd = self.hwnd();
		// SAFETY: plain query of this window.
		let minimized = unsafe { IsIconic(hwnd) } != 0;
		// Neither of those frames is one Windows moved clear of it.
		if !self.touch_keyboard.asked() || minimized || self.is_fullscreen() {
			return None;
		}
		let [left, top, right, bottom] = self.touch_keyboard.home(hwnd)?;
		let frame = [left, top, right - left, bottom - top];
		Some((self.client_size(frame), frame))
	}

	/// The client size in points of the window at an outer frame in pixels.
	fn client_size(&self, [_, _, width, height]: [i32; 4]) -> DSize {
		// SAFETY: plain query of this window.
		let dpi = unsafe { GetDpiForWindow(self.hwnd()) };
		let scale = f64::from(dpi.max(1)) / BASE_DPI;
		let (border_width, border_height) = self.frame_size(DSize { w: 0.0, h: 0.0 });
		DSize {
			w: f64::from(width - border_width) / scale,
			h: f64::from(height - border_height) / scale,
		}
	}

	/// Resizes the client area to `size` points (restoring a maximized
	/// window first; ignored in full screen). A menu bar wrapped onto more
	/// rows than `AdjustWindowRectExForDpi` assumes is corrected for
	/// afterwards.
	pub fn set_content_size(&self, size: DSize) {
		if self.is_fullscreen() {
			return;
		}
		let hwnd = self.hwnd();
		let (width, height) = self.frame_size(size);
		// SAFETY: plain show-state and size changes of this window.
		unsafe {
			if IsZoomed(hwnd) != 0 {
				ShowWindow(hwnd, SW_RESTORE);
			}
			SetWindowPos(
				hwnd,
				ptr::null_mut(),
				0,
				0,
				width,
				height,
				SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
			);
		}
		if !self.has_bar() {
			return;
		}
		let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
		// SAFETY: plain queries of this window.
		let dpi = unsafe {
			GetClientRect(hwnd, &mut client);
			GetDpiForWindow(hwnd)
		};
		let wanted = (size.h * f64::from(dpi.max(1)) / BASE_DPI).round() as i32;
		let missing = wanted - (client.bottom - client.top);
		if missing != 0 {
			// SAFETY: plain size change of this window.
			unsafe {
				SetWindowPos(
					hwnd,
					ptr::null_mut(),
					0,
					0,
					width,
					height + missing,
					SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
				);
			}
		}
	}

	/// Whether the window shows a menu bar.
	fn has_bar(&self) -> bool {
		// SAFETY: plain query of this window.
		!unsafe { GetMenu(self.hwnd()) }.is_null()
	}

	/// The installed menu bar's handle (null without one).
	fn bar_handle(&self) -> HMENU {
		self
			.bar
			.borrow()
			.as_ref()
			.map_or(ptr::null_mut(), |bar| bar.native.handle())
	}

	/// Installs (`Some`) or removes the window's menu bar and accelerators.
	/// The client area shrinks by the bar's height, except before the window
	/// is first shown, where the window grows to keep its content size. In
	/// full screen the bar stays hidden until full screen ends.
	pub fn set_menu(&self, menu: Option<&Menu>) {
		let hwnd = self.hwnd();
		let bar = menu
			.map(|menu| resolve(menu, Target::Windows, &self.title))
			.filter(|entries| !entries.is_empty())
			.map(|entries| {
				let generation = self.bar_generation.get();
				self.bar_generation.set(generation.wrapping_add(1));
				let native = NativeMenu::bar(&entries, self.scale.get(), generation);
				MenuBar { entries, native }
			});
		let handle = bar
			.as_ref()
			.map_or(ptr::null_mut(), |bar| bar.native.handle());
		let size = self.size.get();
		let fullscreen = self.is_fullscreen();
		// SAFETY: plain query of this window.
		let shown = unsafe { IsWindowVisible(hwnd) } != 0;
		if !fullscreen {
			// SAFETY: attaches a menu owned by `bar` to this window.
			unsafe {
				SetMenu(hwnd, handle);
				DrawMenuBar(hwnd);
			}
			// The menu bar needs the caption: the custom frame goes while it
			// shows.
			if self.chrome.get() == Chrome::Client {
				self.frame_changed();
			}
		}
		// The previous menu is detached now; the one before it is destroyed.
		let previous = self.bar.replace(bar);
		self.retired_bar.replace(previous);
		if !shown && !fullscreen {
			self.place(size);
		}
	}

	/// `WM_COMMAND` from the menu bar (or the one it replaced): runs item
	/// `id`'s command.
	fn bar_command(&self, id: usize) {
		let lookup = |bar: &RefCell<Option<MenuBar>>| {
			bar.borrow()
				.as_ref()
				.and_then(|bar| bar.native.command(id).cloned())
		};
		let chosen = lookup(&self.bar).or_else(|| lookup(&self.retired_bar));
		if let Some(chosen) = chosen {
			self.choose(chosen);
		}
	}

	/// Runs what a chosen native menu item does: its command, or the share
	/// sheet for a share row.
	fn choose(&self, chosen: Chosen) {
		match chosen {
			Chosen::Command(command) => self.run_command(command),
			#[cfg(feature = "share")]
			Chosen::Share(data) => self.share_from_menu(&data),
		}
	}

	/// Runs a chosen menu command: [`Event::Menu`] for app actions; roles are
	/// performed (Edit roles arrive as [`Event::Command`]).
	fn run_command(&self, command: Command) {
		let hwnd = self.hwnd();
		let role = match command {
			Command::Id(id) => {
				self.dispatch(Event::Menu(id));
				return;
			},
			Command::Role(role) => role,
		};
		let edit = match role {
			Role::Undo => EditCommand::Undo,
			Role::Redo => EditCommand::Redo,
			Role::Cut => EditCommand::Cut,
			Role::Copy => EditCommand::Copy,
			Role::Paste => EditCommand::Paste,
			Role::SelectAll => EditCommand::SelectAll,
			Role::Minimize => {
				// SAFETY: plain show-state change of this window.
				unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
				return;
			},
			Role::Close => {
				// SAFETY: asks this window to close, like its close button.
				unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
				return;
			},
			Role::Quit => {
				self.perform(Deferred::Quit);
				return;
			},
			Role::ToggleFullScreen => {
				self.toggle_fullscreen();
				return;
			},
			Role::About => {
				self.perform(Deferred::About);
				return;
			},
			// Resolution drops the macOS-only roles for Windows.
			Role::Services
			| Role::Hide
			| Role::HideOthers
			| Role::ShowAll
			| Role::Zoom
			| Role::BringAllToFront => return,
		};
		self.dispatch(Event::Command(edit));
	}

	/// The About role: a message box titled "About {app}".
	fn about(&self) {
		let text = wide(&self.title);
		let caption = wide(&stencil_i18n::tr!("menu.about", app = &self.title));
		// SAFETY: both strings are NUL-terminated and outlive the modal call.
		unsafe {
			MessageBoxW(self.hwnd(), text.as_ptr(), caption.as_ptr(), MB_OK | MB_ICONINFORMATION)
		};
	}

	/// Queues `menu` as the context menu shown at `at` (view points) after
	/// the current callback; an open popup (or tray) menu is closed first.
	pub fn popup_menu(&self, menu: &Menu, at: DVec2) {
		let entries = resolve(menu, Target::Windows, &self.title);
		let replaced = self.popup.replace(Some(Popup { entries, at })).is_some();
		if self.open_menu.get().is_some() {
			// The tracking loop shows the new menu once the open one closed.
			// SAFETY: ends this thread's active popup menu.
			unsafe { EndMenu() };
		} else if !replaced {
			self.defer(Deferred::Popup);
		}
	}

	/// Closes the open (or not yet shown) context menu;
	/// [`Event::MenuClosed`] follows.
	pub fn close_popup_menu(&self) {
		let pending = self.popup.take().is_some();
		if self.open_menu.get() == Some(OpenMenu::Popup) {
			// SAFETY: ends this thread's active popup menu.
			unsafe { EndMenu() };
		} else if pending {
			self
				.queued
				.borrow_mut()
				.push(Queued::Event(Event::MenuClosed));
		}
	}

	/// Shows pending context menus, one after another: each runs its chosen
	/// command, then delivers [`Event::MenuClosed`].
	fn show_popups(&self) {
		while let Some(Popup { entries, at }) = self.popup.take() {
			let scale = self.scale.get();
			let p = (at * scale).round();
			let mut point = POINT { x: p.x as i32, y: p.y as i32 };
			// SAFETY: converts a client point of this window.
			unsafe { ClientToScreen(self.hwnd(), &mut point) };
			let menu = NativeMenu::popup(&entries, scale);
			self.open_menu.set(Some(OpenMenu::Popup));
			let chosen = menu.track(self.hwnd(), point, TPM_LEFTALIGN | TPM_TOPALIGN);
			self.open_menu.set(None);
			drop(menu);
			if let Some(chosen) = chosen {
				self.choose(chosen);
			}
			self.dispatch(Event::MenuClosed);
		}
	}

	/// Shows (`Some`) or removes the tray icon. The icon is taken out while
	/// the shell is called, which may deliver sent messages.
	#[cfg(feature = "tray")]
	pub fn set_tray(&self, tray: Option<&Tray>) {
		let next = match (self.tray.take(), tray) {
			(Some(mut icon), Some(tray)) => {
				icon.set(tray);
				Some(icon)
			},
			(None, Some(tray)) => Some(TrayIcon::new(self.hwnd(), tray)),
			(_, None) => None,
		};
		self.tray.replace(next);
	}

	/// Runs `change` on the tray icon, if there is one. The icon is taken
	/// out while the shell is called, which may deliver sent messages.
	#[cfg(feature = "tray")]
	fn with_tray(&self, change: impl FnOnce(&mut TrayIcon)) {
		if let Some(mut tray) = self.tray.take() {
			change(&mut tray);
			self.tray.replace(Some(tray));
		}
	}

	/// A [`WM_TRAY`] callback (version 4: the event in the low word of
	/// `lParam`, the anchor point in screen px in `wParam`). Left clicks and
	/// keyboard selection report [`Event::TrayClick`]; the context-menu
	/// gesture opens the tray menu, or reports a click without one.
	#[cfg(feature = "tray")]
	fn tray_event(&self, wparam: WPARAM, lparam: LPARAM) {
		let event = (lparam & 0xffff) as u32;
		if event == NIN_SELECT || event == NIN_SELECT | NINF_KEY {
			self.dispatch(Event::TrayClick);
		} else if event == WM_CONTEXTMENU {
			let menu = self
				.tray
				.borrow()
				.as_ref()
				.and_then(|tray| tray.menu().cloned());
			match menu {
				Some(menu) => {
					let (x, y) = input::lparam_point(wparam as LPARAM);
					self.tray_menu(&menu, POINT { x, y });
				},
				None => {
					self.dispatch(Event::TrayClick);
				},
			}
		}
	}

	/// Tracks the tray menu at `anchor` (screen px) with the foreground dance
	/// notification-area menus need to close on outside clicks; runs the
	/// chosen command (no [`Event::MenuClosed`]), then any context menu
	/// requested meanwhile.
	#[cfg(feature = "tray")]
	fn tray_menu(&self, menu: &Menu, anchor: POINT) {
		let hwnd = self.hwnd();
		let entries = resolve(menu, Target::Windows, &self.title);
		let native = NativeMenu::popup(&entries, self.scale.get());
		// SAFETY: plain system metric query.
		let align = if unsafe { GetSystemMetrics(SM_MENUDROPALIGNMENT) } != 0 {
			TPM_RIGHTALIGN
		} else {
			TPM_LEFTALIGN
		};
		// SAFETY: brings this thread's window forward so the menu closes when
		// the user clicks elsewhere.
		unsafe { SetForegroundWindow(hwnd) };
		self.open_menu.set(Some(OpenMenu::Tray));
		let chosen = native.track(hwnd, anchor, align);
		self.open_menu.set(None);
		// SAFETY: the documented follow-up that lets the next tray menu open.
		unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
		drop(native);
		if let Some(chosen) = chosen {
			self.choose(chosen);
		}
		self.show_popups();
	}

	/// `WM_SETTINGCHANGE`: refreshes appearance and device settings.
	fn settings_changed(&self) {
		let tablet = tablet_posture();
		if self.tablet_posture.replace(tablet) != tablet {
			self.dispatch(Event::TabletPosture(tablet));
		}
		let dark = dark_theme();
		if self.dark.replace(dark) != dark {
			set_dark_title_bar(self.hwnd(), dark);
			tracing::debug!(dark, "appearance changed");
			self.dispatch(Event::Appearance { dark });
		}
		let reduce = reduce_motion();
		if self.reduce_motion.replace(reduce) != reduce {
			self.dispatch(Event::ReduceMotion(reduce));
		}
		let reduce = reduce_transparency();
		if self.reduce_transparency.replace(reduce) != reduce {
			#[cfg(feature = "reduce-transparency")]
			self.dispatch(Event::ReduceTransparency(reduce));
			// The app never hears of it: the backdrop moves between DWM's
			// system backdrop and the accent policy instead.
			#[cfg(not(feature = "reduce-transparency"))]
			if self.material.is_some() {
				if !reduce {
					frame::drop_accent(self.hwnd());
				}
				self.apply_backdrop();
			}
		}
		let contrast = increase_contrast();
		if self.increase_contrast.replace(contrast) != contrast {
			self.dispatch(Event::IncreaseContrast(contrast));
		}
		#[cfg(feature = "tray")]
		self.with_tray(TrayIcon::look_changed);
		self.accent_changed();
		self.displays_changed();
	}
}

/// The rect of the monitor showing most of `hwnd`: its work area (without
/// the taskbar) or the whole monitor.
pub fn monitor_rect(hwnd: HWND, work: bool) -> RECT {
	// SAFETY: `MONITORINFO` is plain data; all-zero is valid.
	let mut info: MONITORINFO = unsafe { mem::zeroed() };
	info.cbSize = mem::size_of::<MONITORINFO>() as u32;
	// SAFETY: `info` is sized; the nearest monitor always exists.
	unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info) };
	if work { info.rcWork } else { info.rcMonitor }
}

/// The work area of the display at `at` (screen px).
fn work_area(at: POINT) -> RECT {
	let mut info =
		MONITORINFO { cbSize: mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
	// SAFETY: `info` is sized; the nearest monitor always exists.
	unsafe { GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut info) };
	info.rcWork
}

/// Where the mouse cursor is, in screen px.
fn cursor_at() -> (i32, i32) {
	let mut at = POINT { x: 0, y: 0 };
	// SAFETY: `at` is writable.
	unsafe { GetCursorPos(&mut at) };
	(at.x, at.y)
}

/// The outer rect of `hwnd` in screen px.
fn window_rect(hwnd: HWND) -> RECT {
	let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
	// SAFETY: `rect` is writable.
	unsafe { GetWindowRect(hwnd, &mut rect) };
	rect
}

/// Whether apps use the dark theme
/// (`HKCU\…\Themes\Personalize\AppsUseLightTheme` is 0).
fn dark_theme() -> bool {
	personalize(w!("AppsUseLightTheme")) == Some(0)
}

/// The DWORD `name` under `HKCU\…\Themes\Personalize`, if set.
pub fn personalize(name: PCWSTR) -> Option<u32> {
	user_dword(w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"), name)
}

/// The DWORD `name` under `HKEY_CURRENT_USER\{key}`, if set.
pub fn user_dword(key: PCWSTR, name: PCWSTR) -> Option<u32> {
	let mut value: u32 = 0;
	let mut size = mem::size_of::<u32>() as u32;
	// SAFETY: reads one DWORD into `value`, whose size is passed.
	let status = unsafe {
		RegGetValueW(
			HKEY_CURRENT_USER,
			key,
			name,
			RRF_RT_REG_DWORD,
			ptr::null_mut(),
			(&raw mut value).cast::<c_void>(),
			&mut size,
		)
	};
	(status == 0).then_some(value)
}

/// The system's "Hide pointer while typing" mouse setting.
fn mouse_vanish() -> bool {
	use windows_sys::Win32::UI::WindowsAndMessaging::SPI_GETMOUSEVANISH;
	let mut on: BOOL = 0;
	// SAFETY: the action writes one `BOOL` to the pointer.
	unsafe { SystemParametersInfoW(SPI_GETMOUSEVANISH, 0, (&raw mut on).cast::<c_void>(), 0) };
	on != 0
}

/// Whether client-area animations are off, which Chrome reports as
/// `prefers-reduced-motion: reduce`.
fn reduce_motion() -> bool {
	let mut animate: BOOL = 1;
	// SAFETY: the action writes one `BOOL` to the pointer.
	unsafe {
		SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut animate).cast::<c_void>(), 0)
	};
	animate == 0
}

/// The user's Transparency Effects switch is off; absent values are not a
/// preference.
fn reduce_transparency() -> bool {
	personalize(w!("EnableTransparency")) == Some(0)
}

/// The real Windows High Contrast setting (not inferred from the theme).
fn increase_contrast() -> bool {
	let mut setting =
		HIGHCONTRASTW { cbSize: mem::size_of::<HIGHCONTRASTW>() as u32, ..HIGHCONTRASTW::default() };
	// SAFETY: SPI_GETHIGHCONTRAST writes the sized HIGHCONTRASTW structure.
	let read = unsafe {
		SystemParametersInfoW(
			SPI_GETHIGHCONTRAST,
			setting.cbSize,
			(&raw mut setting).cast::<c_void>(),
			0,
		)
	};
	read != 0 && setting.dwFlags & HCF_HIGHCONTRASTON != 0
}

/// Slate mode is not defined for desktops, so require integrated touch and a
/// screen that can rotate: a touch all-in-one may read as a slate for good,
/// but has no rotation sensor.
fn tablet_posture() -> bool {
	let mut rotation = AR_ENABLED;
	// SAFETY: the metrics take no pointers; GetAutoRotationState writes one
	// AR_STATE to the live local.
	unsafe {
		GetSystemMetrics(SM_CONVERTIBLESLATEMODE) == 0
			&& GetSystemMetrics(SM_DIGITIZER) as u32 & NID_INTEGRATED_TOUCH != 0
			&& (GetAutoRotationState(&raw mut rotation) == 0
				|| rotation & (AR_NOSENSOR | AR_NOT_SUPPORTED) == 0)
	}
}

/// Draws the title bar dark or light (Windows 10 20H1 and later; ignored
/// before).
fn set_dark_title_bar(hwnd: HWND, dark: bool) {
	let value = BOOL::from(dark);
	// SAFETY: the attribute takes one `BOOL`, whose size is passed.
	unsafe {
		DwmSetWindowAttribute(
			hwnd,
			DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
			(&raw const value).cast::<c_void>(),
			mem::size_of::<BOOL>() as u32,
		)
	};
}
