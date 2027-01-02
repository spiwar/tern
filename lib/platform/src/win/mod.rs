//! Win32 host: per-monitor-DPI-aware windows on one thread (the first, and
//! more through `Host::open_window`, each driven by its own app until it
//! closes; the last one closing ends the message loop), each with the
//! native title bar (dark when apps use the dark theme) and the app's icon
//! at its DPI (see `icon`), a DXGI swapchain on a `DirectComposition`
//! visual over its client area, and a frame clock that ticks on display
//! refreshes (`DwmFlush`) while frames are requested. A window opened with
//! [`Chrome::Client`](crate::Chrome::Client) trades the title bar for a
//! custom frame while it has no menu bar and is not in full screen (see
//! `frame`): no caption, the side and bottom borders and a band along the
//! top edge resize it, DWM keeps its shadow and rounded corners, the app's
//! own controls minimize, maximize and close it, and the rect it reports
//! for its maximize control is the maximize button to Windows (Snap
//! Layouts); `Host::request_decorations` switches it to the title bar and
//! back. A window with a [`Material`](crate::Material) has no
//! redirection surface: its swapchain's transparent pixels show a DWM
//! system backdrop (Acrylic or Mica, Windows 11 22H2 and later; an Acrylic or
//! blur accent before) or the desktop.
//! Desktop accessories (see `accessory` for the rules, tested everywhere): a
//! [`Chrome::Bare`](crate::Chrome::Bare) window is a layered `WS_POPUP`
//! without a redirection surface, DWM frame, corners or backdrop (see
//! `frame`), showing only the app's premultiplied pixels; floating and
//! status windows are topmost; non-activating ones (`WS_EX_NOACTIVATE`,
//! `MA_NOACTIVATE`) take the foreground only through `Window::make_key`,
//! which `Window::resign_key` hands back; tool windows stay off the taskbar
//! and on every virtual desktop; click-through is `WS_EX_TRANSPARENT` on the
//! layered window. The global input monitor's low-level hooks run on a
//! thread of their own (see `global_input`).
//! Input comes from window messages, typing and IME
//! composition from `WM_CHAR` and IMM32; Alt codes (Alt held while typing a
//! code on the numeric keypad) are composed by the host itself, their
//! digits withheld from the app. A finger's tap on a text field asks for the
//! on-screen keyboard, above which the app is laid out where Windows leaves
//! the window under it (see `touch_keyboard`). Menus are native `HMENU`s: the
//! window's menu bar (with its
//! accelerators matched against unconsumed key-downs), context menus from
//! `TrackPopupMenuEx`, and the menu of a notification-area (tray) icon
//! added with `Shell_NotifyIconW`; there is no Dock menu. Accessibility is
//! a UI Automation provider (AccessKit's Windows adapter) answering
//! `WM_GETOBJECT`: Narrator and other screen readers read the app's
//! accessibility tree and drive it with UI Automation actions. Drag and
//! drop goes through OLE on the window's thread (a single-threaded
//! apartment): the window is an `IDropTarget` reporting files (`CF_HDROP`),
//! text and URLs dragged onto it, with the shell drawing the source's drag
//! image, and `Host::start_drag` runs `DoDragDrop` with a shell data object
//! and drag image. File dialogs are the shell's common item dialogs and
//! message boxes task dialogs, run modally after the app callback; shell
//! services go through `ShellExecuteExW`, `SHOpenFolderAndSelectItems` and
//! `IFileOperation`; notifications are `WinRT` toasts under an
//! `AppUserModelID` of the app's id; the clipboard carries
//! text, HTML (`CF_HTML`), images (PNG and DIBs) and files (`CF_HDROP`).
//! The taskbar button takes progress and a GDI-drawn badge overlay from
//! `ITaskbarList3` once `TaskbarButtonCreated` arrives, and flashes with
//! `FlashWindowEx`; recent documents go through `SHAddToRecentDocs` and
//! `IApplicationDestinations`; global shortcuts are the window's hot keys
//! (`WM_HOTKEY`); second launches, sleep and wake (`WM_POWERBROADCAST`),
//! session lock (`WM_WTSSESSION_CHANGE`), accent-color and display changes
//! arrive as window messages. Spell checking is `ISpellChecker` on its own
//! thread (see `spelling`); secrets live in Credential Manager and encryption
//! uses DPAPI (see `secrets`). Sharing opens the share sheet through
//! `IDataTransferManagerInterop` (see `share`); URL schemes and file types
//! register per user under `HKCU\Software\Classes`, opens arriving on the
//! command line (see `associations`).
//!
//! Where AppKit supplies behavior the macOS host relies on, this host
//! follows Windows and Chrome-on-Windows conventions instead: Ctrl is the
//! shortcut key ([`Modifiers::meta`](crate::Modifiers::meta)), the text-field
//! key bindings and Edit-menu equivalents come from
//! [`conventions`](crate::conventions), wheel notches scroll the system's
//! lines at Chrome's 100/3 px per line, F11 toggles full screen, and the
//! app's topbar drags the window like a caption.
//!
//! Pointer input: the mouse and touchpad stay on the `WM_MOUSE*` messages
//! (no `EnableMouseInPointer`) as [`Pointer::MOUSE`](crate::Pointer::MOUSE);
//! pens and touch screens arrive as `WM_POINTER*` messages, handled so
//! Windows synthesizes no mouse messages from them, and become pointer
//! events of their own kind and id with pressure (`0..=1024` scaled to
//! `0..=1`), pen tilt and the primary flag. A contact is the left button;
//! taps count like clicks (the double-click time, a fingertip-wide slop); a
//! pen in range hovers with unpressed moves; a canceled contact or lost
//! pointer capture is [`Event::PointerCancel`](crate::Event::PointerCancel).
//! The system's move and size loops don't see contacts, so one that drags
//! the app's topbar, or a finger on a bottom corner (reaching further than
//! the border there), moves or sizes the window itself (see `grip`), without
//! Aero Snap.
//! The system's touch and pen feedback (contact visualization, tap and
//! press-and-hold indicators, press-and-hold right-click) is off for the
//! window: the document recognizes long presses, touch pinches and touch
//! rotations from the contacts itself. Pens and touches don't start OLE
//! drags (its loop follows the mouse). Precision-touchpad pinches reach
//! windows as Ctrl+wheel. Where the system tells their wheel from a mouse's
//! (Windows 11 24H2 and later) they become phased
//! [`Event::Magnify`](crate::Event::Magnify) gestures (see `pinch`);
//! Ctrl+wheel is phaseless steps otherwise. There is no rotate,
//! smart-magnify, discrete swipe or pressure-stage event: Win32 exposes no
//! touchpad gestures beyond `DirectManipulation` (which drives its own
//! content and viewport transforms rather than reporting gestures), and
//! touchpads have no force click; two-finger navigation swipes stay
//! horizontal wheel scrolls, which the document may turn into swipes.

mod a11y;
mod accessory;
pub mod agent;
mod alt_code;
mod app_events;
pub mod associations;
mod clipboard;
mod clock;
mod cursor;
mod dialog;
mod displays;
mod drag;
mod frame;
#[cfg(feature = "global-input")]
mod global_input;
mod grip;
mod host;
mod icon;
mod ime;
mod input;
mod input_pane;
mod menu;
#[cfg(feature = "notifications")]
mod notify;
mod pinch;
#[cfg(feature = "secrets")]
pub mod secrets;
#[cfg(feature = "share")]
mod share;
mod shell;
mod shortcuts;
#[cfg(feature = "spelling")]
pub mod spelling;
mod system;
mod taskbar;
mod touch_keyboard;
#[cfg(feature = "tray")]
mod tray;
#[cfg(feature = "webview-drive")]
mod webcall;
#[cfg(feature = "webview")]
mod webfile;
#[cfg(feature = "webview")]
mod webview;
mod window;
#[cfg(feature = "webview")]
pub mod wpe;

pub use host::{Host, Proxy, Window};
pub use system::{double_click_time, idle_seconds};
pub(crate) use window::QueuedCommand;
pub use window::run;
