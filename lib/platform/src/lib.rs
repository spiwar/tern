//! Host for Stencil: a surface to render into, a frame clock, input (mouse,
//! trackpad and its gestures, pen, touch, keyboard, IME), cursors, clipboard
//! and accessibility/appearance signals, behind one API on every target.
//!
//! - macOS: [`run`] owns the AppKit event loop, opens the first window (by
//!   default a standard titled window, [`Chrome::System`]; with
//!   [`Chrome::Integrated`] the native traffic lights sit in the app's topbar,
//!   with [`Chrome::Client`] the app draws its own in their place until
//!   `Host::request_decorations` brings the native ones back; optionally
//!   frameless, vibrancy-backed and floating) with a `CAMetalLayer`-backed
//!   view, and drives an [`App`] per window until the last window closes.
//!   Desktop accessories get the rest of AppKit's window behaviors: bare
//!   borderless windows that show only the app's pixels over the desktop
//!   ([`Chrome::Bare`]), the status-bar level, non-activating panels that still
//!   take typing, windows on every Space and over full-screen apps, and
//!   click-through windows (`Host::set_click_through`). `Host::open_window`
//!   opens further windows, each driven by its own [`App`] and reachable
//!   through a `Window` handle. Input is the mouse and trackpad (phased
//!   scrolls; pinch, rotate, smart-magnify, swipe and Force Touch pressure
//!   gestures) and tablet pens (pressure, tilt); Macs have no touch screens, so
//!   touch pointers never arrive. Menus are native: each window's menu bar
//!   (shown while it is key), context menus, the Dock menu and status items.
//!   Each window's accessibility tree is exposed to `VoiceOver` through
//!   AccessKit's `NSAccessibility` adapter. Drag and drop is AppKit's: windows
//!   accept files (paths), URLs and text dragged from other apps (promised
//!   files are not read), and `Host::start_drag` runs an `NSDraggingSession`
//!   out to Finder, other apps or the app's own windows. Dialogs are sheets on
//!   the window (`NSOpenPanel`, `NSSavePanel`, `NSAlert`); `NSWorkspace` opens
//!   files, `open -R` reveals them and `NSFileManager` trashes them;
//!   notifications go through `UNUserNotificationCenter` (bundled apps only);
//!   the clipboard is the general `NSPasteboard` with text, HTML, image and
//!   file flavors. The Dock tile shows the badge, attention bounces and a
//!   progress bar drawn over the app icon; recent documents go to
//!   `NSDocumentController` (listed in the Dock menu of bundled apps). Files
//!   and URLs the system opens with the app (`application:openURLs:`) and
//!   forwarded second launches reach the key (or first) window. Global
//!   shortcuts are Carbon hot keys; sleep, wake, screen lock, accent-color and
//!   display changes are observed through `NSWorkspace`, distributed and
//!   `NSApplication` notifications, idle time comes from `CGEventSource` (a
//!   windowless process's, [`user_idle`], from the `IOKit` HID system's
//!   `HIDIdleTime`), and `IOKit` power assertions keep the system or display
//!   awake. A listen-only `CGEventTap` reports key downs and scrolls anywhere
//!   (`Host::set_input_monitor`, Input Monitoring), [`permission`] reads the
//!   privacy permissions macOS tells (Accessibility, Input Monitoring, Full
//!   Disk Access) and [`request_permission`] prompts (those two, Local
//!   Network). Linux's and Windows' counterparts are described below; iOS and
//!   the web have none of these.
//! - iOS: [`run`] hands the app to `UIApplicationMain`; the scene's one window
//!   shows the app's `CAMetalLayer`-backed view inside the safe area and above
//!   the software keyboard. Fingers and Apple Pencil are touch and pen pointers
//!   (coalesced moves; Apple Pencil's predicted touches through
//!   `Host::predicted`, its hover as unpressed pen moves and a `PointerLeave`
//!   (iPadOS 16.1+), its double taps and squeezes as `Pencil`; two fingers
//!   pinch as `Magnify` or swipe as `FingerSwipe` unless the document asked for
//!   raw touches with `Host::set_raw_touches`), hardware keys arrive like the
//!   macOS host's, typing and IMEs come through `UITextInput`, and
//!   `Host::set_key_row` puts keys above the software keyboard. Context menus
//!   are action sheets, dialogs alerts and document pickers; the pasteboard,
//!   share sheet, notifications, Keychain and web views are `UIKit`'s. Images
//!   other apps share through the app's share extension arrive as `Received`
//!   from the inbox in its app group (`StencilAppGroup` in `Info.plist`). There
//!   is no accessibility adapter, Dock, tray, cursor or global shortcut.
//! - Windows: [`run`] owns the Win32 message loop and opens
//!   per-monitor-DPI-aware windows with the native title bar (and the app's
//!   native menu bar, context menus and notification-area icon): the first, and
//!   more through `Host::open_window`, each driven by its own [`App`] and
//!   reachable through a `Window` handle, until the last closes; forwarded
//!   second launches reach the key (or first) window. With [`Chrome::Client`] a
//!   window has a custom frame instead while it shows no menu bar and is not in
//!   full screen: no caption, resize borders, the DWM shadow and rounded
//!   corners, and the app's own window controls (`Host::decorations`), its
//!   maximize control opening Snap Layouts (`Host::set_maximize_rect`);
//!   `Host::request_decorations` trades it for the caption and back at run
//!   time. The GPU presents through a `DirectComposition` swapchain; a window
//!   with a [`Material`] has no redirection surface, so its transparent pixels
//!   show a DWM system backdrop (Acrylic or Mica on Windows 11 22H2 and later,
//!   an Acrylic or blur accent before) or else the desktop. Desktop accessories
//!   get Win32's counterparts of the macOS behaviors: bare popup windows
//!   without frame, shadow, corners or backdrop that show only the app's pixels
//!   over the desktop ([`Chrome::Bare`], premultiplied alpha through
//!   `DirectComposition`), topmost windows ([`Level::Floating`] and
//!   [`Level::Status`] alike), non-activating windows that take clicks without
//!   taking the foreground and the keyboard only through `Window::make_key`,
//!   tool windows that show on every virtual desktop (`all_spaces`; no public
//!   API pins other windows there), click-through layered windows
//!   (`Host::set_click_through`), placement in screen points
//!   (`WindowOptions::position`, `Window::frame`, `Window::set_frame`), a
//!   global input monitor of low-level keyboard and mouse hooks
//!   (`Host::set_input_monitor`; no permission, blind to elevated windows).
//!   Input is the mouse and touchpad (wheel steps, magnify steps with Ctrl;
//!   pinches as phased ones) plus pen and touch contacts from `WM_POINTER*`
//!   messages (pressure, pen tilt); touch pinch and rotate are the document's
//!   to recognize from the touches. A finger's tap on a text field asks for the
//!   on-screen keyboard (`Host::tapped`), and the content of a window left
//!   under it is laid out above it. The close button, Alt+F4 and the taskbar's
//!   Close window arrive as `Event::CloseRequested` first. Its accessibility
//!   tree is exposed to Narrator and other UI Automation clients through
//!   AccessKit's Windows adapter. Drag and drop goes through OLE: the window is
//!   a drop target for files, text and URLs from other apps, and
//!   `Host::start_drag` runs `DoDragDrop` with a shell data object and drag
//!   image. Dialogs are modal, owned by the window (`IFileOpenDialog`,
//!   `IFileSaveDialog`, task dialogs); the shell opens, reveals and recycles
//!   files; notifications are `WinRT` toasts under an `AppUserModelID` derived
//!   from the executable's name; the clipboard carries text, HTML (`CF_HTML`),
//!   images (PNG and DIBs) and files (`CF_HDROP`). The taskbar button shows
//!   progress and a drawn badge overlay (`ITaskbarList3`) and flashes for
//!   attention; recent documents feed the Jump List; global shortcuts are hot
//!   keys (`RegisterHotKey`); sleep, wake, lock and unlock, accent-color and
//!   display changes come from window messages. There is no represented file or
//!   edited dot, and files and URLs the system opens the app with arrive on the
//!   command line (with [`single_instance`], as `Event::SecondInstance`), not
//!   as `Event::OpenFiles`/`Event::OpenUrl`.
//! - Linux: [`run`] connects to the Wayland compositor (`$WAYLAND_DISPLAY`) or,
//!   without one, the X server (`$DISPLAY`; `STENCIL_DISPLAY_SERVER` picks
//!   either), through the system libwayland or libxcb loaded at run time
//!   ([`gpu_display`] hands the connection to the GPU), opens top-level windows
//!   (the first, and more through `Host::open_window`, each driven by its own
//!   [`App`] and reachable through a `Window` handle) and runs until the last
//!   closes. On Wayland they are `xdg_toplevel`s whose frames follow the
//!   compositor's frame callbacks and whose scale is its fractional scale (with
//!   the viewporter) or integer buffer scale; on X11 they are X windows the
//!   window manager frames through the EWMH and ICCCM conventions, whose frames
//!   run at the refresh rate of their monitor (`RandR`) and whose scale is the
//!   `Xft.dpi` resource over 96. Windows ask for server-side decorations when
//!   their chrome is integrated and client-side ones when it is
//!   `Chrome::Client` (`Host::request_decorations` switches at run time); a
//!   Wayland compositor decides, client-side without `xdg-decoration`
//!   (`Host::decorations` reports its choice), and an X window manager follows
//!   `_MOTIF_WM_HINTS`. Wayland's client-decorated windows other than frameless
//!   ones get a GTK-like frame while they float: libadwaita's shadow outside
//!   the window on subsurfaces, resize handles in a band outside the edges, and
//!   rounded corners (`Host::window_radius`) the app clips its content to;
//!   maximized, tiled and full-screen windows are square without a shadow. No
//!   host draws a line around them: over a dark window behind, the app's own
//!   edge parts the two (`Host::edge_radius`). Frameless, tiled and X11's
//!   client-decorated windows resize from a band inside their edges and are
//!   square. Windows with a material are translucent (the desktop shows through
//!   unblurred; on X11 only where a compositing manager runs), blurred behind
//!   by compositors with `ext_background_effect_v1` or `KWin` on X11
//!   (`Host::set_backdrop`). Desktop accessories: [`Chrome::Bare`] windows show
//!   only the app's pixels (no frame, decorations or host-drawn shadow;
//!   translucent on Wayland and on X11 where a compositing manager runs, opaque
//!   X11 windows elsewhere), and where a window takes the pointer
//!   (`Host::set_input_region`: rects, or none for click-through windows) is
//!   its input region (Wayland) or input shape (X11). On Wayland compositors
//!   with `zwlr_layer_shell_v1` (KDE, wlroots compositors, Hyprland, COSMIC)
//!   [`Level::Status`] windows are overlay layer surfaces: above every window
//!   on every workspace, placed at their `position` (and `Window::set_frame`)
//!   within the output they opened on, taking the keyboard only on demand while
//!   `Window::make_key` holds; elsewhere (GNOME, Weston) they are ordinary
//!   toplevels the compositor places, neither above nor sticky. On X11 the
//!   window manager is asked through the EWMH: `_NET_WM_STATE_ABOVE` for the
//!   floating and status levels, sticky on every desktop for `all_spaces`, out
//!   of the taskbar and pager and never focused (ICCCM's No Input model) for
//!   `non_activating` until `Window::make_key` sets the input focus, `position`
//!   and `Window::set_frame` as `USPosition` with static gravity. The global
//!   input monitor (`Host::set_input_monitor`) reports raw `XInput` 2 key and
//!   wheel presses on X11 and nothing on Wayland, which shows no client others'
//!   input. The pointer's screen position is the X server's, on Wayland known
//!   only over layer surfaces; idle time is `MIT-SCREEN-SAVER`'s, unknown on
//!   Wayland. The server's close button arrives as `Event::CloseRequested`
//!   first. Input is the pointer (wheel notches, touchpad scrolls, pinch,
//!   rotate and three-finger swipe gestures; touchpad scrolls carry phases on
//!   Wayland only), touch points and the keyboard through xkbcommon (compose
//!   sequences; client-side repeat on Wayland, the server's on X11, where input
//!   is `XInput` 2); text input goes through the input method
//!   (`zwp_text_input_v3`, XIM on X11), cursors through the cursor-shape
//!   protocol or the cursor theme. There is no menu bar (its accelerators
//!   apply), no native context menu (`Host::popup_menu` closes at once; apps
//!   draw them and end them with `Host::end_drawn_menu`), no Dock, badge or
//!   global shortcuts, and no accessibility adapter. A tray icon is a
//!   `StatusNotifierItem` on the session bus with a `com.canonical.dbusmenu`
//!   menu (KDE Plasma's system tray and other hosts of the protocol); a desktop
//!   without a `StatusNotifierWatcher` shows none. The clipboard and drag and
//!   drop are the data device's on Wayland, the `CLIPBOARD` selection and XDND
//!   on X11 (text, HTML, PNG images, files as URI lists); the primary selection
//!   (`Host::set_primary`, `Host::primary_reader`, Linux only) is
//!   `primary-selection-unstable-v1`'s on Wayland and `PRIMARY` on X11, pasted
//!   on a middle click unless the desktop turned that off
//!   (`Host::middle_paste`); dialogs and opening files go through the
//!   freedesktop tools (`zenity` or `kdialog`, `xdg-open`); notifications, the
//!   desktop's settings, revealing files and secrets are the notification
//!   server's, the settings portal's, the file manager's
//!   (`org.freedesktop.FileManager1`, else `xdg-open` of the folder) and the
//!   Secret Service's, spoken to over D-Bus directly; the trash is the
//!   freedesktop.org trash specification's, implemented directly.
//! - wasm32: [`run`] attaches to an HTML canvas and returns a [`Mount`]; the
//!   browser's event loop drives the [`App`] until it is unmounted. The window
//!   menu has no visible bar (its accelerators apply), context menus are an
//!   HTML overlay drawn by the host, and there is no Dock menu or tray. Input
//!   comes from DOM pointer events (mouse, pen and touch with pressure and
//!   tilt), wheel events (pinches as phaseless Ctrl+wheel magnify steps) and
//!   Safari's phased pinch and rotate `GestureEvent`s. The accessibility tree
//!   is mirrored into transparent ARIA elements over the canvas (always active:
//!   pages cannot detect screen readers), whose activation and focus arrive as
//!   accessibility actions. Drops onto the canvas arrive through HTML5 drag
//!   events with file contents as [`Blob`]s (pages see no paths; `Event::Drop`
//!   comes once they are read); `Host::start_drag` works from a press (browsers
//!   start drags themselves) and carries text and URLs out. The app badge uses
//!   the Badging API, keeping awake the Screen Wake Lock API, the accent color
//!   the CSS `AccentColor` keyword, and the screen is the one display; global
//!   shortcuts, idle time, the cursor position, power events and
//!   Dock/taskbar/recent-document state have no web source. The open dialog is
//!   the browser's file chooser (contents as [`Blob`]s, no folders),
//!   `Host::save_file` the File System Access save picker or a download,
//!   message boxes an in-page modal like the context menu; notifications use
//!   the Notification API, the clipboard's text, HTML and images come from the
//!   last paste and go out through the copy event or the Clipboard API, and
//!   URLs open in a new tab (paths cannot be opened, revealed or trashed).
//!
//! Web views (`Host::create_webview`) embed the system's browser engine over
//! the app's surface at a rectangle the app keeps in step with its layout: a
//! `WKWebView` on macOS, `WebView2` on Windows, WPE WebKit (else WebKitGTK
//! 4.1, both optional and loaded at run time) on subsurfaces (Wayland) or
//! child windows (X11) on Linux, an
//! `<iframe>` on the web; what they do arrives as [`Event::WebView`]
//! ([`WebViewEvent`]). Apps do not
//! call them directly: `stencil-window` keeps them in step with the
//! document's web view slots (`stencil_ui::Document::embed_web`). Their
//! pages can be driven ([`WebCall`]: scripts, images, trusted input,
//! cookies, dialogs, downloads, …) on macOS, Linux and Windows; other hosts
//! answer that they cannot. On macOS and Linux each page keeps its website data
//! in the store it was made in ([`WebStore`]: the default one, a named
//! persistent one, or a private one of its own), which
//! `Host::clear_web_data` erases; other hosts keep every page in their
//! default store. `Host::inspect_webview` opens a page's Web Inspector
//! ([`WebInspector`]): Safari's on macOS, Edge's `DevTools` on Windows,
//! WebKitGTK's in a window of its own, WPE WebKit's as a page served by its
//! inspector server; iOS and the web point the user elsewhere.
//!
//! The services beyond the core windowing host are cargo features, none on
//! by default, each adding its `Host` methods, types and `Event` variants:
//! `webview` (web views), `webview-drive` (driving their pages), `camera`,
//! `secrets`, `spelling`, `share`, `notifications`, `audio` (streaming sound
//! out and recording what the computer plays, [`audio`]), `sound` (the app's
//! sounds, `Host::play_sound`, through `audio` on every host), `global-input`
//! (the global input monitor), `associations` (registering file types and
//! URL schemes), `tray` (tray icons and the Dock menu) and `locale` (preferred
//! languages and regional formats).
//!
//! Everything happens on the main thread; the app receives a [`Host`] handle
//! in every callback. The OS primitives that need no [`Host`] (processes,
//! signals, files, paths, the user's directories, the trash, file system
//! watches, …) live in `stencil-os`.
// Unix-domain sockets for the single-instance handoff on Windows.
#![cfg_attr(windows, feature(windows_unix_domain_sockets))]

#[cfg(not(any(
	target_os = "macos",
	target_os = "ios",
	target_os = "android",
	windows,
	target_os = "linux",
	wasm
)))]
compile_error!("stencil-platform supports macOS, iOS, Android, Windows, Linux and wasm32 only");

mod accelerator;
mod agent;
#[cfg(target_os = "android")]
pub mod android;
// The Android host's field sync with its input connection, tested everywhere.
#[cfg(all(test, not(target_os = "android")))]
#[allow(dead_code, reason = "only its tests run off Android")]
#[path = "android/field.rs"]
mod android_field;
// How long the Android host's frames wait for a finger, tested everywhere.
#[cfg(all(test, not(target_os = "android")))]
#[path = "android/moves.rs"]
mod android_moves;
// The refresh rate the Android host asks for, tested everywhere.
#[cfg(all(test, not(target_os = "android")))]
#[path = "android/refresh.rs"]
mod android_refresh;
mod associations;
#[cfg(feature = "audio")]
pub mod audio;
#[cfg(feature = "camera")]
pub mod camera;
#[cfg(not(target_os = "android"))]
mod clipboard_png;
#[cfg_attr(
	target_os = "macos",
	allow(
		dead_code,
		reason = "macOS takes only the keymap, key characters and the PC's text bindings"
	)
)]
mod conventions;
#[cfg(any(target_os = "macos", target_os = "linux", windows, wasm))]
mod custom_cursor;
mod dialog;
#[cfg(any(target_os = "macos", target_os = "ios"))]
mod dispatch;
#[cfg(all(any(target_os = "macos", target_os = "ios"), feature = "webview"))]
mod webkit_encoding;
// Shared libraries loaded at run time: the web engines, PulseAudio on Linux,
// AAudio on Android.
#[cfg(any(
	all(target_os = "linux", any(feature = "webview", feature = "audio")),
	all(target_os = "android", feature = "audio"),
	all(any(target_os = "macos", windows), feature = "webview")
))]
mod dl;
#[cfg(target_os = "ios")]
mod drawables;
#[cfg(feature = "global-input")]
mod global_input;
mod helper;
#[cfg(native)]
mod host_trash;
mod identity;
mod input;
mod instance;
#[cfg(target_os = "ios")]
mod ios;
#[allow(dead_code, reason = "each host maps from a different column")]
mod keycodes;
#[cfg(all(feature = "webview", any(target_os = "macos", target_os = "ios")))]
mod layers;
// The iOS host's text-input document, tested everywhere.
#[cfg(all(test, not(target_os = "ios")))]
#[allow(dead_code, reason = "only its tests run off iOS")]
#[path = "ios/document.rs"]
mod ios_document;
// The iOS host's platform-independent input translation, tested everywhere.
#[cfg(all(test, not(target_os = "ios")))]
#[allow(dead_code, reason = "only its tests run off iOS")]
#[path = "ios/gesture.rs"]
mod ios_gesture;
#[cfg(all(test, not(target_os = "ios")))]
#[allow(dead_code, reason = "only its tests run off iOS")]
#[path = "ios/keys.rs"]
mod ios_keys;
// The iOS host's checks on pushed payloads, tested where its cipher is built.
#[cfg(all(test, feature = "notifications", any(target_os = "macos", target_os = "linux")))]
#[allow(dead_code, reason = "only its tests run off iOS")]
#[path = "ios/clear.rs"]
mod ios_clear;
// The iOS host's Live Activity bridge conversions, tested everywhere.
#[cfg(all(test, feature = "notifications", not(target_os = "ios")))]
#[allow(dead_code, reason = "only its tests run off iOS")]
#[path = "ios/bridge.rs"]
mod ios_bridge;
// The iOS host's background task bookkeeping, tested everywhere.
#[allow(dead_code, reason = "the catalog macro provides helpers beyond translation lookup")]
mod i18n;
#[cfg(all(test, not(target_os = "ios")))]
#[allow(dead_code, reason = "only its tests run off iOS")]
#[path = "ios/reasons.rs"]
mod ios_reasons;
// Which answers of the iOS share sheet end the share, tested everywhere.
#[cfg(all(test, feature = "share", not(target_os = "ios")))]
#[path = "ios/share_end.rs"]
mod ios_share_end;
#[cfg(target_os = "linux")]
mod linux;
// The Linux host's tray item (its dbusmenu layout and icon pixmaps), tested
// everywhere.
#[cfg(all(test, not(target_os = "linux")))]
#[allow(dead_code, reason = "only its tests run off Linux")]
#[path = "linux/tray/model.rs"]
mod linux_tray_model;
#[cfg(feature = "locale")]
mod locale;
#[cfg(target_os = "macos")]
mod mac;
pub mod menu;
mod permission;
mod plist;
mod power;
#[cfg(feature = "secrets")]
pub mod secrets;
#[cfg(feature = "share")]
mod share;
#[cfg(any(test, windows, target_os = "macos", target_os = "linux"))]
mod window_commands;
// The Linux host's CPU renderer setup; its discovery is tested everywhere.
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code, reason = "only its tests run off Linux"))]
pub mod software_gl;
#[cfg(feature = "sound")]
mod sound;
#[cfg(feature = "spelling")]
pub mod spelling;
mod system;
mod text_input;
// Sounds are WAV files read here, then played through `audio`; tested
// everywhere.
#[cfg(any(feature = "sound", test))]
#[cfg_attr(not(feature = "sound"), allow(dead_code, reason = "only its tests run without sounds"))]
mod wav;
#[cfg(wasm)]
mod web;
#[cfg(feature = "webview-drive")]
mod webcall;
#[cfg(all(feature = "webview", any(target_os = "macos", target_os = "linux", windows)))]
mod webdrive;
#[cfg(all(feature = "webview", any(target_os = "macos", target_os = "linux", windows)))]
mod webengine;
#[cfg(feature = "webview")]
mod webview;
#[cfg(windows)]
mod win;
// The Windows host's Alt-code composition, tested everywhere.
#[cfg(all(test, not(windows)))]
#[allow(dead_code, reason = "only its tests run off Windows")]
#[path = "win/alt_code.rs"]
mod win_alt_code;
// The Windows host's touchpad pinch phases, tested everywhere.
#[cfg(all(test, not(windows)))]
#[allow(dead_code, reason = "only its tests run off Windows")]
#[path = "win/pinch.rs"]
mod win_pinch;
// The Windows host's accessory-window rules (styles, click-through, screen
// pixels, hook messages, wave formats), tested everywhere.
#[cfg(all(test, not(windows)))]
#[allow(dead_code, reason = "only its tests run off Windows")]
#[path = "win/accessory.rs"]
mod win_accessory;
// The Windows host's list of displays, tested on every native host.
#[cfg(all(test, not(any(windows, target_arch = "wasm32"))))]
#[allow(dead_code, reason = "only its tests run off Windows")]
#[path = "win/displays.rs"]
mod win_displays;
// The Windows host's on-screen keyboard rules, tested everywhere.
#[cfg(all(test, not(windows)))]
#[allow(dead_code, reason = "only its tests run off Windows")]
#[path = "win/touch_keyboard.rs"]
mod win_touch_keyboard;

pub use accelerator::{AccelMods, Accelerator, AcceleratorError};
/// The accessibility tree vocabulary of [`Host::update_accessibility`] and
/// [`Event::AccessibilityAction`].
pub use accesskit;
#[cfg(target_os = "linux")]
pub use agent::repair_login_agent;
pub use agent::{
	Agent, AgentError, Daemon, agent_process, daemon_registered, login_agent_registered,
	open_login_items, register_daemon, register_login_agent, start_agent, unregister_login_agent,
};
#[cfg(windows)]
pub use agent::{login_command, register_login_command, unregister_login_command};
#[cfg(target_os = "android")]
pub use android::{Host, Proxy};
#[cfg(all(feature = "associations", target_os = "linux"))]
pub use associations::is_current as associations_current;
#[cfg(all(feature = "associations", windows))]
pub use associations::is_registered as associations_registered;
pub use associations::{
	Associations, FileRole, FileType, Launch, OPEN_FILE_FLAG, OPEN_URL_FLAG, UrlScheme, info_plist,
	split_launch,
};
#[cfg(feature = "associations")]
pub use associations::{
	is_default_for_scheme, register as register_associations, unregister as unregister_associations,
};
pub use conventions::edits_text;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub use custom_cursor::{image as cursor_image, set_cursor_rasterizer};
pub use dialog::{
	Contents, DialogId, DialogResponse, DialogResult, FileFilter, MessageBox, MessageKind,
	OpenDialog, Pick, PickSource, SaveDialog,
};
#[cfg(feature = "global-input")]
pub use global_input::GlobalInput;
pub use helper::{app_program, helper_program};
pub use identity::{
	AppIcon, AppIconChoice, AppIdentity, BundleConfig, DesktopEntry, MacBundle, app_identity,
	set_app_identity,
};
pub use input::{Event, PointerSample, keyboard_layout};
#[cfg(native)]
pub use instance::claim_instance;
pub use instance::single_instance;
#[cfg(target_os = "ios")]
pub use ios::{Host, Proxy, RowKey};
#[cfg(target_os = "linux")]
pub use linux::{
	GpuDisplay, GpuSurface, Host, Proxy, Window, gpu_display, on_presentation_error, select_display,
};
#[cfg(feature = "locale")]
pub use locale::{NumberFormat, hour12, number_format, preferred_languages};
/// WebExtensions in `WKWebView` pages (macOS 15.4 and later).
#[cfg(all(target_os = "macos", feature = "webview"))]
pub use mac::webext;
#[cfg(target_os = "macos")]
pub use mac::{Host, Proxy, Window};
#[cfg(feature = "tray")]
pub use menu::Tray;
pub use menu::{Action, Check, Menu, MenuItem, Role, RoleItem, Submenu, SubmenuKind};
pub use permission::{Permission, permission, request_permission};
pub use plist::{PlistValue, agent_plist, daemon_plist, helper_bundle, helper_plist};
pub use power::saving_power;
#[cfg(feature = "share")]
pub use share::{ShareData, ShareMenu};
#[cfg(feature = "sound")]
pub use sound::Sound;
pub use stencil_input::{
	Blob, Clipboard, ClipboardData, Code, Cursor, CursorId, CursorImage, DragData, DragKinds,
	DragOps, DropOp, EditCommand, Image, Key, Keymap, Modifiers, PencilAction, PencilGesture,
	Pointer, PointerButton, PointerType, ScrollPhase, SwipeDirection, register_cursor,
};
#[cfg(not(target_os = "android"))]
pub(crate) use stencil_math::DRect;
pub(crate) use stencil_math::{DSize, DVec2};
pub use stencil_math::{Rect, Size, Vec2};
#[cfg(any(target_os = "macos", windows))]
pub use system::OpenTarget;
pub use system::{
	AppPhase, Display, HapticCapability, HapticFeedback, HapticOutcome, HostError, KeepAwake,
	PowerEvent, Progress, REVEAL, WindowAnchor, double_click_time, in_file_manager_label,
	reveal_label, user_idle,
};
#[cfg(feature = "notifications")]
pub use system::{
	LiveActivity, LiveActivityEnd, LiveActivityError, Notification, NotificationAction,
	NotificationChannel, PushKey, PushService, PushToken,
};
pub use text_input::{EditMenu, TextField, TextFieldFrame, TextInput, TextLine};
#[cfg(wasm)]
pub use web::{Host, Mount, Proxy, browser_keymap, download_blob, rasterize_svg, touch_first};
#[cfg(feature = "webview-drive")]
pub use webcall::{
	DialogKind, DownloadState, ImageEncoding, PointerAction, WebAnswer, WebCall, WebCookie, WebEdit,
	WebInput, WebPageEvent, WebScript, WebWorld,
};
#[cfg(feature = "webview")]
pub use webview::{
	UserAgent, WebContextMenu, WebFrame, WebInspector, WebNav, WebNeeds, WebPatch, WebPixels,
	WebProxy, WebProxyProtocol, WebRect, WebRelease, WebStore, WebViewEvent, WebViewHole, WebViewId,
	WebViewLook, WebViewPolicy, WebViewSnapshot, set_webview_policy, webview_pinch_to_page,
	webview_policy, webview_proxies,
};
#[cfg(windows)]
pub use win::{Host, Proxy, Window};

/// Configuration of a window: the first one, opened by [`run`], and on
/// macOS, Linux and Windows the ones opened through `Host::open_window`.
///
/// On the web only `background` applies: the page lays out the canvas. On
/// Windows `titlebar_height`, `traffic_lights_x` and `resizable` do not
/// apply, `background` only fills opaque windows (no `material`, not
/// [`Chrome::Bare`]) until the first frame, and the desktop-accessory
/// options apply as Win32 allows (see each field). On Linux
/// `titlebar_height` and `traffic_lights_x` do not apply, `background`
/// only fills an X11 window without a `material` until the first frame,
/// and the desktop-accessory options apply as far as the server lets
/// clients ask (see each field): fully on
/// X11 window managers that follow the EWMH and on Wayland compositors
/// with the layer shell, while on other Wayland compositors (GNOME, Weston)
/// `level`, `position`, `all_spaces` and `non_activating` do not apply.
/// iOS's one scene window takes none of the macOS window behaviors either.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowOptions {
	/// Window title (shown in the system title bar with [`Chrome::System`],
	/// hidden behind the app's topbar otherwise; Mission Control and the
	/// Window menu show it either way).
	pub title:            String,
	/// Initial content size in points.
	pub size:             Size,
	/// Minimum content size in points.
	pub min_size:         Size,
	/// Window background (straight-alpha sRGB), shown before the first frame
	/// and behind the titlebar.
	pub background:       stencil_color::Rgba,
	/// Height of the app's topbar; the traffic lights are centered in it
	/// ([`Chrome::Integrated`] and [`Chrome::Client`]).
	pub titlebar_height:  f64,
	/// Left edge of the close button in points from the window's left edge
	/// ([`Chrome::Integrated`] and [`Chrome::Client`]).
	pub traffic_lights_x: f64,
	/// Window chrome: the system's title bar, the system's controls in or
	/// above the app's topbar, the app's own controls, none at all, or only
	/// the app's pixels.
	pub chrome:           Chrome,
	/// Whether the user can resize the window.
	pub resizable:        bool,
	/// What shows through the app's translucent pixels; render into a
	/// non-opaque swapchain. macOS: vibrancy, the window, the view and its
	/// `CAMetalLayer` non-opaque over a clear background (ignoring
	/// `background`); `Host::set_material_clip` limits the material to an
	/// animated rounded rect. Windows: a window without a redirection
	/// surface over the DWM system backdrop (Windows 11 22H2 and later;
	/// the Acrylic accent before). Linux: a translucent surface the
	/// compositor blurs behind where it offers `ext-background-effect-v1`
	/// (sharp elsewhere); on X11 a 32-bit window where a compositing manager
	/// runs (opaque elsewhere), blurred behind by `KWin`.
	/// `Host::set_backdrop` trades it for a plain blur or an opaque window.
	/// Ignored by [`Chrome::Bare`] windows on macOS and Windows, and by
	/// `opaque` ones.
	pub material:         Option<Material>,
	/// The window is opaque whatever its `material` and `chrome`: no
	/// material, and [`Self::translucent`] is false, so a [`Chrome::Bare`]
	/// window keeps its bare frame but not its see-through surface. For a
	/// renderer that presents only through the window itself. Windows: the
	/// window keeps its redirection surface (no `WS_EX_NOREDIRECTIONBITMAP`),
	/// which DWM composites opaque, and `background` fills it until the first
	/// frame; `stencil-window` sets it on every window of a process that
	/// draws with Vulkan or OpenGL (`stencil_gfx::translucent_windows`),
	/// whose swapchains present only through that surface. Other hosts read it
	/// only through [`Self::translucent`].
	pub opaque:           bool,
	/// Stacking level (macOS; Linux and Windows: see [`Level`]).
	pub level:            Level,
	/// The window is a non-activating panel (macOS: an `NSPanel` with
	/// `NSWindowStyleMaskNonactivatingPanel` that never hides on
	/// deactivation): clicking it does not activate the app or take focus
	/// from the frontmost app, yet it still becomes key when clicked, so a
	/// text field in it takes typing, and the first click reaches the app.
	/// It never becomes the main window. For desktop accessories such as a
	/// pet or an overlay over other apps. Linux: on X11 the window stays
	/// out of the taskbar and pager and the window manager never focuses it
	/// (`WM_HINTS` input off), not even when clicked, until
	/// `Window::make_key` sets the input focus on it; a Wayland layer-shell
	/// window ([`Level::Status`]) takes the keyboard only while
	/// `Window::make_key` holds; other Wayland windows activate as usual.
	/// Windows: `WS_EX_NOACTIVATE`, and `WM_MOUSEACTIVATE` answers
	/// `MA_NOACTIVATE`, so clicks reach the app without activating the
	/// window or taking the foreground from the user's app; the window
	/// takes the keyboard only through `Window::make_key`, and
	/// `Window::resign_key` hands the foreground back. It has no taskbar
	/// button, and a [`Chrome::Bare`] one is a tool window (no Alt+Tab
	/// entry either).
	pub non_activating:   bool,
	/// The window shows on every Space, stays put while Spaces switch and
	/// shows over other apps' full-screen windows (macOS collection
	/// behavior `canJoinAllSpaces | stationary | fullScreenAuxiliary`).
	/// Linux: sticky on every X11 desktop (`_NET_WM_STATE_STICKY`,
	/// `_NET_WM_DESKTOP` all), though below a focused full-screen window;
	/// Wayland layer-shell windows ([`Level::Status`]) are on every
	/// workspace and over full-screen windows by nature, other Wayland
	/// windows stay on their workspace.
	/// Windows: a tool window (`WS_EX_TOOLWINDOW`: no taskbar button or
	/// Alt+Tab entry), which the virtual desktops leave out, so it shows on
	/// every desktop and stays put while they switch (Windows has no public
	/// API to pin an app window to all desktops: Task View's "Show this
	/// window on all desktops" is private). Over full screen it is as
	/// [`Level`] has it: a topmost window shows over borderless full-screen
	/// windows, not over exclusive-mode full-screen games.
	pub all_spaces:       bool,
	/// The window starts out letting mouse events pass through to what is
	/// below it (macOS `ignoresMouseEvents`; Linux an empty input shape on
	/// X11, an empty input region on Wayland; Windows a layered
	/// `WS_EX_TRANSPARENT` window, which hit testing passes by);
	/// `Host::set_click_through` changes it at run time, and on Linux
	/// `Host::set_input_region` lets only some rects take the pointer.
	pub click_through:    bool,
	/// Whether the window is shown when opened; hidden windows are shown
	/// later through `Window::show` (macOS, Windows, Linux: an X11 window
	/// maps then, a Wayland window gets its toplevel and makes its first
	/// commit, so no window switcher lists it before).
	pub visible:          bool,
	/// The app is an accessory: it lives in the menu bar's status items or
	/// the notification area (`Host::set_tray`), not in the Dock or the
	/// taskbar. For helper processes whose only UI is a tray icon: they
	/// open the window with `visible` off and never show it, and the icon
	/// stays for as long as the window is open. macOS: read from the first
	/// window's options ([`run`]) only: the app launches with
	/// `NSApplicationActivationPolicyAccessory` (what `LSUIElement` gives a
	/// bundle) in place of the regular policy, so it has no Dock icon
	/// (`Host::set_dock_menu`, the badge, the progress bar and attention
	/// requests have nothing to show on), is not in the ⌘Tab switcher, and
	/// its menu bar shows only while one of its windows is key. Nothing
	/// activates it at launch unless the window is `visible`. Closing a
	/// window, the About panel or any other panel does not end it while a
	/// window of its own is still open, shown or not (a regular app ends
	/// when AppKit finds its last window closed); it ends when its last
	/// window closes or it quits. Windows: the window is a tool window
	/// (`WS_EX_TOOLWINDOW`: no taskbar button or Alt+Tab entry, and on
	/// every virtual desktop, as `all_spaces` has it) whenever it is shown.
	/// Hidden it is still a top-level window, not a message-only one, so
	/// its tray icon comes back when Explorer restarts. Linux: no effect (a
	/// window that is never shown has no taskbar entry; a shown one stays
	/// out of the taskbar only through `non_activating`, on X11). iOS,
	/// Android and the web: no effect.
	pub accessory:        bool,
	/// Top-left corner of the window frame in screen points (origin at the
	/// top-left of the primary screen, y down); `None` centers the window
	/// (macOS). Linux: the content's top-left corner on X11 (where the
	/// window manager honors `USPosition`; `None` leaves placement to it)
	/// and for Wayland layer-shell windows ([`Level::Status`], on the
	/// output holding it; `None` centers them on the first output); other
	/// Wayland windows are placed by the compositor. Windows: the window
	/// frame's top-left in the host's screen points (each monitor's pixels
	/// over its scale; `None` centers the window on its monitor's work
	/// area).
	pub position:         Option<Vec2>,
	/// Whether macOS shows its caret accessories in the window's own text input.
	#[cfg(target_os = "macos")]
	pub text_accessories: bool,
}

/// Who draws a window's title bar, controls and borders (`Host::decorations`,
/// macOS, Linux and Windows).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decorations {
	/// The system: the native traffic lights (macOS), the Wayland
	/// compositor's server-side decorations or the X window manager's frame
	/// (Linux), or the native caption (Windows).
	Server,
	/// The app: its `app-region: drag` areas move the window and it draws
	/// its own window controls (minimize, maximize, close; on macOS in
	/// place of the hidden traffic lights); the host resizes from the edges.
	Client,
}

/// Window chrome.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Chrome {
	/// The system's own title bar showing the window title, with the app's
	/// content below it: a standard titled window on macOS, the native
	/// caption on Windows, server-side decorations on Linux (the
	/// compositor's or the X window manager's frame; client-side where the
	/// compositor offers no `xdg-decoration`). `titlebar_height` and
	/// `traffic_lights_x` do not apply and `Host::request_decorations`
	/// leaves it alone. iOS, Android and the web treat it as any other
	/// chrome.
	#[default]
	System,
	/// The native traffic lights sit inside the app's topbar
	/// (`titlebar_height`, `traffic_lights_x`); the app draws everything
	/// else. Linux asks the compositor (or X window manager) for server-side
	/// decorations, and Windows keeps its native caption, above the app's
	/// topbar.
	Integrated,
	/// The app's topbar is the title bar on every platform, and the app
	/// draws its own minimize, maximize and close controls while
	/// `Host::decorations` is [`Decorations::Client`]: macOS hides the
	/// native traffic lights (full screen shows them in AppKit's titlebar);
	/// Linux and Windows show no system title bar (Linux asks the
	/// compositor for client-side decorations, which sway refuses tiled
	/// windows, or the X window manager for no frame through
	/// `_MOTIF_WM_HINTS`). `Host::request_decorations` switches windows
	/// between this and [`Chrome::Integrated`]'s system controls at run
	/// time.
	Client,
	/// No traffic lights (Electron `frame: false`): still a titled,
	/// rounded-corner, shadowed window that can become key, whose whole
	/// content the app draws. Moving it is up to the app
	/// (`Host::begin_window_drag`). Linux: frameless, resized from a band
	/// inside its edges; Windows keeps the native caption.
	None,
	/// Only the app's pixels: a borderless window (macOS
	/// `NSWindowStyleMaskBorderless`) without a title bar, controls,
	/// shadow or rounded corners, whose surface is non-opaque over a clear
	/// background, so wherever the app draws nothing (or translucently,
	/// like a document without a canvas background) the desktop and the
	/// windows behind show through, unblurred. `material` and `background`
	/// do not apply, the user cannot resize it (`resizable` does not apply)
	/// and moving it is up to the app (`Host::begin_window_drag`); it can
	/// still become key. For desktop pets and screen overlays. Linux makes
	/// it the same (no frame, decorations or host-drawn shadow; the
	/// swapchain composites with alpha): Wayland surfaces are always
	/// translucent, X11 windows get a 32-bit visual where a compositing
	/// manager runs and are opaque without one (a compositing manager that
	/// shadows every window, such as picom by default, may still add one).
	/// Windows makes it the same: a `WS_POPUP` window without caption,
	/// border, DWM shadow, rounded corners, border color, system backdrop
	/// or show and hide animations, and without a redirection surface, so
	/// its `DirectComposition` swapchain composites with premultiplied
	/// alpha over the desktop (a process drawing with OpenGL, which presents
	/// without `DirectComposition`, makes it opaque instead:
	/// [`WindowOptions::opaque`]); it is layered, so `Host::set_click_through`
	/// only flips a style. iOS
	/// and the web treat it as any other chrome.
	Bare,
}

impl Chrome {
	/// Whether the window has no title bar for the system to manage
	/// ([`Chrome::None`] and [`Chrome::Bare`]): its decorations are always
	/// the app's and `Host::request_decorations` leaves it alone.
	pub const fn is_frameless(self) -> bool {
		matches!(self, Self::None | Self::Bare)
	}

	/// Whether `Host::request_decorations` switches the window between the
	/// system's controls and the app's ([`Chrome::Integrated`] and
	/// [`Chrome::Client`]).
	pub const fn is_switchable(self) -> bool {
		matches!(self, Self::Integrated | Self::Client)
	}
}

/// The system material behind a window's content.
///
/// macOS vibrancy (`NSVisualEffectView`, blending behind the window, always
/// active), Windows' DWM system backdrop (the Acrylic accent before Windows
/// 11 22H2, whatever the material). Linux has no material of its own:
/// the compositor's blur stands in for either (on X11 `KWin`'s, where a
/// compositing manager makes 32-bit windows translucent at all).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Material {
	/// `NSVisualEffectMaterialSidebar`; Mica (`DWMSBT_MAINWINDOW`).
	Sidebar,
	/// `NSVisualEffectMaterialHUDWindow`; Acrylic (`DWMSBT_TRANSIENTWINDOW`).
	Hud,
}

/// What a window opened with a [`Material`] shows behind its content
/// (`Host::set_backdrop`; macOS, Windows and Linux).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backdrop {
	/// The window's material: the system's vibrancy, tint and blur.
	#[default]
	Material,
	/// No material: the desktop behind the window blurred by the window
	/// server with this radius in points (0: sharp). Only macOS takes the
	/// radius: Windows blurs any non-zero radius with Acrylic (a plain blur
	/// accent before Windows 11 22H2), a Linux compositor with its own strength.
	Blur(u32),
	/// Nothing: no material or blur, and the window composites opaque, so
	/// the window server need not blend it over the desktop every refresh.
	/// For an app whose pixels cover the window, on a swapchain it makes
	/// opaque too (`stencil-window` does for `Doc::backdrop`). macOS fills
	/// the window with `Host::set_background`'s color where no frame has
	/// drawn yet.
	Opaque,
}

impl Backdrop {
	/// Whether the desktop shows blurred behind the window: its material
	/// (Linux: the compositor's blur) or a blur radius above 0.
	pub const fn blurs(self) -> bool {
		matches!(self, Self::Material | Self::Blur(1..))
	}
}

/// Window stacking level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Level {
	/// Regular application window.
	#[default]
	Normal,
	/// Above regular windows (`NSFloatingWindowLevel`; Electron
	/// `alwaysOnTop`). Linux: `_NET_WM_STATE_ABOVE` on X11; Wayland
	/// toplevels cannot ask for it. Windows: topmost (`WS_EX_TOPMOST`).
	Floating,
	/// Above floating windows and the Dock, with the menu bar's status
	/// items (`NSStatusWindowLevel`): desktop accessories that stay in
	/// view over every app, such as a pet.
	///
	/// Linux: on Wayland compositors with `zwlr_layer_shell_v1` (KDE,
	/// wlroots compositors, Hyprland, COSMIC) a layer surface on the overlay
	/// layer, above every window (full-screen ones included) and panel, on
	/// every workspace, placed through its margins; without it (GNOME,
	/// Weston) an ordinary toplevel the compositor places and stacks. On X11
	/// `_NET_WM_STATE_ABOVE`, as [`Level::Floating`] (EWMH has no higher
	/// layer; a focused full-screen window still covers it).
	///
	/// Windows: topmost (`WS_EX_TOPMOST`), as [`Level::Floating`]: Win32
	/// has one band above normal windows, shared with the taskbar and other
	/// apps' topmost windows (whichever was raised last is on top; the band
	/// above it is reserved for signed accessibility tools). It shows over
	/// borderless full-screen windows, not over exclusive-mode full-screen
	/// games.
	Status,
}

impl WindowOptions {
	/// Whether the window's surface is non-opaque, so the app's
	/// transparent pixels show what is behind it: it has a `material`, or
	/// its chrome is [`Chrome::Bare`], and it is not [`Self::opaque`]. Hosts
	/// that do not make a window translucent (see [`Chrome::Bare`]) keep it
	/// opaque regardless; headless renders keep the alpha.
	pub const fn translucent(&self) -> bool {
		!self.opaque && (self.material.is_some() || matches!(self.chrome, Chrome::Bare))
	}
}

impl Default for WindowOptions {
	fn default() -> Self {
		Self {
			title: String::new(),
			size: Size::new(1440.0, 900.0),
			min_size: Size::new(720.0, 480.0),
			background: stencil_color::Rgba::WHITE,
			titlebar_height: 0.0,
			traffic_lights_x: 0.0,
			chrome: Chrome::System,
			resizable: true,
			material: None,
			opaque: false,
			level: Level::Normal,
			non_activating: false,
			all_spaces: false,
			click_through: false,
			visible: true,
			accessory: false,
			position: None,
			#[cfg(target_os = "macos")]
			text_accessories: true,
		}
	}
}

/// Timing of a frame, in seconds on the host clock ([`Host::now`]:
/// `CACurrentMediaTime` on macOS, `QueryPerformanceCounter` on Windows,
/// `performance.now()` on the web).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameTime {
	/// When the frame callback started.
	pub now:    f64,
	/// When the frame is expected to reach the display (the display link's
	/// `targetTimestamp`, or the frame's start plus one refresh interval on
	/// Windows and the web; equals `now` for synchronous resize frames).
	pub target: f64,
}

/// Refreshes between frames: the fewest whose rate stays at or under the
/// cap (one without a cap or with an unknown rate).
pub(crate) fn refreshes_per_frame(display_hz: f64, hz: Option<f64>) -> u32 {
	let Some(hz) = hz.filter(|hz| hz.is_finite() && *hz > 0.0) else {
		return 1;
	};
	if !display_hz.is_finite() || display_hz <= 0.0 {
		return 1;
	}
	((display_hz / hz - 1e-3).ceil() as u32).max(1)
}

/// The refresh a timer-paced frame starting at `start` belongs to, on the
/// grid of refreshes the frame before it began at `last`: the grid point
/// nearest `start` (`start` itself for the first frame or an unknown
/// period). Counting the next frame from there instead of from `start` keeps
/// timer wake-up latency from adding up frame after frame (half a
/// millisecond a frame turns 60 Hz into 58 fps).
#[cfg(any(test, target_os = "linux", target_os = "macos"))]
pub(crate) fn refresh_slot(last: f64, start: f64, period: f64) -> f64 {
	if !last.is_finite() || !period.is_finite() || period <= 0.0 || start < last {
		return start;
	}
	((start - last) / period).round().mul_add(period, last)
}

/// Main-thread frame spacing on hosts whose display callback may run even
/// when the next frame is not due. All times are seconds on the host clock.
#[cfg(any(test, target_os = "macos", target_os = "ios", target_os = "android", wasm))]
pub(crate) struct FrameGate {
	limit: std::cell::Cell<Option<f64>>,
	last:  std::cell::Cell<f64>,
}

#[cfg(any(test, target_os = "macos", target_os = "ios", target_os = "android", wasm))]
impl Default for FrameGate {
	fn default() -> Self {
		Self { limit: None.into(), last: f64::NEG_INFINITY.into() }
	}
}

#[cfg(any(test, target_os = "macos", target_os = "ios", target_os = "android", wasm))]
impl FrameGate {
	const fn limit(&self) -> Option<f64> {
		self.limit.get()
	}

	fn set_limit(&self, hz: Option<f64>) -> bool {
		let hz = hz.filter(|hz| hz.is_finite() && *hz > 0.0);
		self.limit.replace(hz) != hz
	}

	fn allows(&self, target: f64, display_hz: f64) -> bool {
		let limit = self.limit();
		if limit.is_none() || !display_hz.is_finite() || display_hz <= 0.0 {
			return true;
		}
		let n = refreshes_per_frame(display_hz, limit);
		// Half a refresh of slack accommodates callback jitter without
		// deliberately landing on an earlier refresh.
		target >= self.last.get() + (f64::from(n) - 0.5) / display_hz
	}

	fn ran(&self, target: f64) {
		self.last.set(target);
	}
}

/// Spacing of unpaced frames: a wanted frame starts as soon as
/// the one before it returned, or under a frame cap `1 / cap` seconds after
/// the one before it started, counted on the cap's grid
/// ([`refresh_slot`]). Host clock seconds.
#[cfg(any(test, target_os = "linux", target_os = "macos"))]
pub(crate) struct Unpaced {
	/// The cap's grid point the last frame started on.
	last:     std::cell::Cell<f64>,
	/// [`Self::last`] before the running frame charged it, while that frame
	/// runs ([`Self::undo`]).
	previous: std::cell::Cell<Option<f64>>,
}

#[cfg(any(test, target_os = "linux", target_os = "macos"))]
impl Default for Unpaced {
	fn default() -> Self {
		Self { last: f64::NEG_INFINITY.into(), previous: None.into() }
	}
}

#[cfg(any(test, target_os = "linux", target_os = "macos"))]
impl Unpaced {
	/// Seconds between frames under the cap `limit` (0: uncapped).
	fn period(limit: Option<f64>) -> f64 {
		limit
			.filter(|hz| hz.is_finite() && *hz > 0.0)
			.map_or(0.0, f64::recip)
	}

	/// When the next frame may start under the cap `limit` (frames a second;
	/// `None`: at once).
	fn due(&self, limit: Option<f64>) -> f64 {
		self.last.get() + Self::period(limit)
	}

	/// An unpaced frame starts at `start` under the cap `limit`: it is
	/// charged to the cap until it returns ([`Self::settle`]).
	fn ran(&self, start: f64, limit: Option<f64>) {
		let last = self.last.get();
		self.previous.set(Some(last));
		self
			.last
			.set(refresh_slot(last, start, Self::period(limit)));
	}

	/// The running frame did no work (it held back until it can draw): if
	/// this gate charged it, the cap counts from the frame before it again.
	/// A frame another path ran (a synchronous resize) charged nothing here.
	fn undo(&self) {
		if let Some(previous) = self.previous.take() {
			self.last.set(previous);
		}
	}

	/// The frame [`Self::ran`] started returned: it stays charged.
	fn settle(&self) {
		self.previous.set(None);
	}

	/// Frames turn unpaced during the frame that started at `start`: the
	/// next one keeps the cap's distance from it.
	fn seed(&self, start: f64) {
		self.previous.set(None);
		self.last.set(start);
	}
}

/// The application driven by the host. All callbacks run on the main thread.
pub trait App: 'static {
	/// The render target exists (the window, view and `CAMetalLayer` on
	/// macOS, the window on Windows, the canvas on the web); create the GPU
	/// surface here. Called once, before the first [`resized`](Self::resized).
	fn attached(&mut self, host: &mut Host);

	/// The view's size or backing scale changed. The host calls
	/// [`frame`](Self::frame) synchronously right after, so live resize stays
	/// smooth. On macOS a window resized again within the display refresh
	/// that already drew a synchronous resize frame (another app resizing it
	/// step by step, outside a live resize) gets its frame at the next
	/// refresh instead.
	fn resized(&mut self, host: &mut Host, size: Size, scale: f64);

	/// Render a frame. Called on display refreshes (display link, DWM
	/// composition, animation frames) while frames are requested
	/// ([`Host::request_frame`]) and right after a resize (see
	/// [`resized`](Self::resized)). On macOS, for two refreshes after a
	/// synchronous resize frame a requested frame is left to the next
	/// resize's frame; with no further resize it draws on the third.
	fn frame(&mut self, host: &mut Host, time: FrameTime);

	/// Handle an input or environment event. Return `true` when consumed;
	/// unconsumed keys continue to text input (when a field is focused), the
	/// menus, or AppKit (the browser on the web, the system on Windows).
	fn event(&mut self, host: &mut Host, event: Event) -> bool;

	/// [`Proxy::wake`] was called (from another thread on macOS and
	/// Windows). Wakes that arrive while a callback runs are delivered right
	/// after it. Wakes coalesce: one call stands for every wake posted since
	/// the last one started, so drain all pending work, not one item.
	fn wake(&mut self, _host: &mut Host) {}

	/// Android: the system is destroying the window (the app left the
	/// screen); drop the GPU surface. No frame is drawn until
	/// [`surface_created`](Self::surface_created).
	#[cfg(target_os = "android")]
	fn surface_destroyed(&mut self, _host: &mut Host) {}

	/// Android: a new window replaced the one destroyed; create the GPU
	/// surface again. [`resized`](Self::resized) and a frame follow.
	#[cfg(target_os = "android")]
	fn surface_created(&mut self, _host: &mut Host) {}
}

/// The app's launch timer ([`set_launch_marker`]).
static LAUNCH_MARKER: std::sync::OnceLock<fn(&'static str)> = std::sync::OnceLock::new();

/// Has the platform report its launch milestones to `mark` (the app's
/// launch timer; the first call wins).
///
/// macOS reports `appkit` (the application object and its connection to
/// the window server), `menus`
/// (the standard menu bar installed), `platform` (the rest of the
/// application's setup), `launching` (AppKit's will-finish-launching, where
/// the first window opens), `window` (that window created, before the app
/// attaches to it) and `launched` (did-finish-launching); Windows reports
/// `window` (the first window created, before the app attaches to it).
pub fn set_launch_marker(mark: fn(&'static str)) {
	let _ = LAUNCH_MARKER.set(mark);
}

/// Reports launch milestone `name` to the app's launch timer, if it set one.
pub fn launch_mark(name: &'static str) {
	if let Some(mark) = LAUNCH_MARKER.get() {
		mark(name);
	}
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
thread_local! {
	/// What [`before_exit`] queued, in order.
	static EXIT_WORK: std::cell::RefCell<Vec<Box<dyn FnOnce()>>> =
		const { std::cell::RefCell::new(Vec::new()) };
}

/// Has `work` run on this (the main) thread once [`run`] stops serving the
/// windows, right before the process exits: on Windows and Linux after the
/// last window is gone, on macOS as the app terminates
/// (`applicationWillTerminate:`, its windows still up). For what the
/// process must finish on its way out (files to move, a program to start,
/// a worker doing those to join) but no window callback may wait on: none
/// runs meanwhile, so the freeze watchdog times none. Queued work runs in
/// order, once; work queued where [`run`] never ends (a headless run, a
/// test) never runs.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub fn before_exit(work: impl FnOnce() + 'static) {
	EXIT_WORK.with_borrow_mut(|queued| queued.push(Box::new(work)));
}

/// Runs what [`before_exit`] queued on this thread, taking it.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub(crate) fn finish_exit_work() {
	let queued = EXIT_WORK.with_borrow_mut(std::mem::take);
	for work in queued {
		work();
	}
}

/// Runs the AppKit application, opening the first window with `options`
/// driven by `app`, until the last window closes or the app quits. Must be
/// called on the main thread; never returns.
#[cfg(target_os = "macos")]
pub fn run(options: WindowOptions, app: impl App) -> ! {
	mac::run(options, Box::new(app))
}

/// Runs the `NativeActivity` [`android::init`] handed over, driving
/// its window with `app` until the system destroys the activity. Must be
/// called on the thread `android_main` runs on; never returns.
#[cfg(target_os = "android")]
pub fn run(options: WindowOptions, app: impl App) -> ! {
	android::run(options, Box::new(app))
}

/// Runs the UIKit application (`UIApplicationMain`), opening the window on
/// its scene driven by `app`, until the system ends the app. Must be called
/// on the main thread; never returns.
#[cfg(target_os = "ios")]
pub fn run(options: WindowOptions, app: impl App) -> ! {
	ios::run(options, Box::new(app))
}

/// Opens the first window with `options` driven by `app` and runs the Win32
/// message loop until the last window closes or the app quits.
///
/// `Host::open_window` opens further windows. Call it on the thread that
/// should own the windows; never returns.
#[cfg(windows)]
pub fn run(options: WindowOptions, app: impl App) -> ! {
	win::run(options, Box::new(app))
}

/// Opens the first window with `options` driven by `app` and runs the event
/// loop until the last window closes or the app quits.
///
/// The display server is the Wayland compositor at `$WAYLAND_DISPLAY`, else
/// the X server at `$DISPLAY` (see [`gpu_display`]). `Host::open_window`
/// opens further windows. Must be called on the main thread; never returns
/// (exits with status 1 when no display server is reachable).
#[cfg(target_os = "linux")]
pub fn run(options: WindowOptions, app: impl App) -> ! {
	linux::run(&options, Box::new(app))
}

/// Attaches `app` to `canvas` and returns immediately; the browser's event
/// loop drives it from then on.
///
/// The page sizes the canvas with CSS (its backing store follows the CSS
/// size times `devicePixelRatio`), and only `options.background` applies.
/// The app runs until the returned [`Mount`] is unmounted or dropped, or the
/// app calls [`Host::quit`].
#[cfg(wasm)]
pub fn run(canvas: web_sys::HtmlCanvasElement, options: WindowOptions, app: impl App) -> Mount {
	web::run(canvas, &options, Box::new(app))
}

#[cfg(test)]
mod frame_rate_tests {
	use super::{FrameGate, Unpaced, refresh_slot, refreshes_per_frame};

	#[test]
	fn turning_unpaced_keeps_the_cap_from_the_current_frame() {
		let unpaced = Unpaced::default();
		unpaced.seed(5.0);
		assert_eq!(unpaced.due(Some(30.0)), 5.0 + 1.0 / 30.0, "a 30 fps cap holds across the switch");
		assert_eq!(unpaced.due(None), 5.0, "uncapped runs at once");
		// Back to paced, the paced gate counts from the current frame too.
		let gate = FrameGate::default();
		gate.set_limit(Some(30.0));
		gate.ran(5.0);
		assert!(!gate.allows(5.0 + 1.0 / 60.0, 60.0), "the next refresh is under the cap");
		assert!(gate.allows(5.0 + 2.0 / 60.0, 60.0));
	}

	#[test]
	fn a_held_frame_does_not_use_up_the_cap() {
		let unpaced = Unpaced::default();
		let limit = Some(30.0);
		unpaced.ran(1.0, limit);
		// A frame at the cap's next slot could not draw and held back.
		unpaced.ran(1.0 + 1.0 / 30.0, limit);
		unpaced.undo();
		assert_eq!(unpaced.due(limit), 1.0 + 1.0 / 30.0, "its retry may run at once");
		// A frame the gate did not start (it returned, or another path ran
		// it) is not undone.
		unpaced.ran(1.0 + 1.0 / 30.0, limit);
		unpaced.settle();
		unpaced.undo();
		assert!(
			(unpaced.due(limit) - (1.0 + 2.0 / 30.0)).abs() < 1e-12,
			"a returned frame stays charged"
		);
	}

	#[test]
	fn unpaced_frames_run_at_once_or_on_the_cap_grid() {
		let unpaced = Unpaced::default();
		assert!(unpaced.due(None) <= 0.0, "the first frame runs at once");
		assert!(unpaced.due(Some(500.0)) <= 0.0, "the first frame runs at once under a cap");
		// Uncapped, the next frame is due as soon as the last one started,
		// however close together they come.
		for start in [1.0, 1.0001, 1.0002] {
			assert!(unpaced.due(None) <= start);
			unpaced.ran(start, None);
		}
		assert_eq!(unpaced.due(None), 1.0002);
		assert_eq!(unpaced.due(Some(f64::NAN)), 1.0002, "an invalid cap is none");
		// Capped at 1000 fps: a millisecond apart, timer lateness not adding
		// up frame after frame.
		let limit = Some(1000.0);
		let unpaced = Unpaced::default();
		unpaced.ran(2.0, limit);
		let mut start = 2.0;
		for _ in 0..1000 {
			let due = unpaced.due(limit);
			assert!(due > start, "a capped frame waits for its slot");
			start = due + 0.000_2;
			unpaced.ran(start, limit);
		}
		assert!((unpaced.due(limit) - 3.001).abs() < 1e-9, "drifted to {}", unpaced.due(limit));
	}

	#[test]
	fn late_timer_wakes_stay_on_the_refresh_grid() {
		let period = 1.0 / 60.0;
		let mut last = 10.0;
		for _ in 0..600 {
			// The timer wakes half a millisecond after the frame is due.
			last = refresh_slot(last, last + period + 0.0005, period);
		}
		assert!((last - 600.0f64.mul_add(period, 10.0)).abs() < 1e-9, "drifted to {last}");
		// A frame that overran, or ran after an idle gap, takes the nearest
		// refresh: never more than half a period from its start.
		assert!(
			(refresh_slot(10.0, 1.7f64.mul_add(period, 10.0), period) - 2.0f64.mul_add(period, 10.0))
				.abs()
				< 1e-9
		);
		assert!((refresh_slot(10.0, 25.0, period) - 25.0).abs() <= period / 2.0);
		assert_eq!(refresh_slot(f64::NEG_INFINITY, 3.0, period), 3.0, "first frame");
		assert_eq!(refresh_slot(10.0, 11.0, 0.0), 11.0, "unknown refresh");
	}

	#[test]
	fn limits_divide_display_refreshes_and_fall_back_when_unknown() {
		for (display, limit, n) in [
			(165.0, Some(60.0), 3),
			(165.0, Some(120.0), 2),
			(144.0, Some(120.0), 2),
			(120.0, Some(60.0), 2),
			(120.0, Some(30.0), 4),
			(240.0, Some(30.0), 8),
			(60.0, Some(60.0), 1),
			(59.94, Some(60.0), 1),
			(119.88, Some(60.0), 2),
			(60.0, Some(120.0), 1),
			(165.0, None, 1),
			(0.0, Some(60.0), 1),
			(f64::NAN, Some(60.0), 1),
		] {
			assert_eq!(refreshes_per_frame(display, limit), n, "{display} Hz, {limit:?}");
		}
	}

	#[test]
	fn gate_allows_the_first_frame_and_the_half_refresh_boundary() {
		let gate = FrameGate::default();
		assert!(gate.set_limit(Some(60.0)));
		assert!(gate.allows(0.0, 165.0));
		gate.ran(0.0);
		let boundary = 2.5 / 165.0;
		assert!(!gate.allows(boundary - 1e-9, 165.0));
		assert!(gate.allows(boundary, 165.0));
		assert!(gate.set_limit(None));
		assert!(gate.allows(1.0 / 165.0, 165.0));
		assert!(gate.set_limit(Some(60.0)));
		assert!(!gate.allows(0.0, 60.0), "the same refresh cannot run a second frame");
		assert!(gate.allows(1.0 / 60.0, 60.0));
	}

	#[test]
	fn gate_skips_exactly_two_refreshes_with_callback_jitter() {
		let gate = FrameGate::default();
		gate.set_limit(Some(60.0));
		let jitter = [0.0, 0.2, -0.2, 0.4, 0.0, -0.4];
		for refresh in 0..1000 {
			let target = (f64::from(refresh) + jitter[refresh as usize % jitter.len()]) / 165.0;
			let allowed = gate.allows(target, 165.0);
			assert_eq!(allowed, refresh % 3 == 0, "refresh {refresh}");
			if allowed {
				gate.ran(target);
			}
		}
	}
}
