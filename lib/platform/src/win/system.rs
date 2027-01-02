//! System state: sleep, wake, lock and unlock (`WM_POWERBROADCAST`,
//! `WM_WTSSESSION_CHANGE`) as [`Event::Power`], the accent color
//! (`HKCU\Software\Microsoft\Windows\DWM\AccentColor`, else
//! `DwmGetColorizationColor`) and its changes, the displays
//! (`EnumDisplayMonitors`) and their changes (see `displays`), the idle
//! time, the cursor position and keeping the system awake
//! (`SetThreadExecutionState`).
//!
//! Screen points are a monitor's virtual-screen pixels divided by its
//! scale (its effective DPI / 96), with the primary monitor's top-left at
//! the origin: every point of a display lies in its frame, but displays of
//! different scales may leave gaps or overlap in point space. Window frames
//! (`Window::frame`, `Window::set_frame`, `WindowOptions::position`) are in
//! the same space, at the scale of the display under the window.

use std::{
	cell::{Cell, Ref},
	mem, ptr,
	time::Duration,
};

use stencil_color::{Rgb8, Rgba};
use windows_sys::{
	Win32::{
		Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
		Graphics::{
			Dwm::DwmGetColorizationColor,
			Gdi::{
				EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST,
				MONITORINFO, MonitorFromPoint,
			},
		},
		System::{
			Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
			RemoteDesktop::{
				NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
				WTSUnRegisterSessionNotification,
			},
			SystemInformation::GetTickCount,
		},
		UI::{
			HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
			Input::KeyboardAndMouse::{GetDoubleClickTime, GetLastInputInfo, LASTINPUTINFO},
			WindowsAndMessaging::{
				GetCursorPos, GetWindowRect, MONITORINFOF_PRIMARY, PBT_APMRESUMEAUTOMATIC,
				PBT_APMSUSPEND, PostMessageW, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
				WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
			},
		},
	},
	core::{BOOL, w},
};

use super::{
	accessory,
	displays::Displays,
	menu::rgb,
	window::{Shared, WM_DISPLAYS, user_dword},
};
use crate::{DRect, DVec2, Display, Event, KeepAwake, PowerEvent};

/// Points per inch at scale 1.
const BASE_DPI: f64 = 96.0;

/// The system state last reported to the app, to report changes only.
pub struct SystemState {
	/// The accent color.
	accent:   Cell<Option<Rgba>>,
	/// The displays.
	displays: Displays,
}

impl SystemState {
	/// The current accent color and displays.
	pub fn new() -> Self {
		Self { accent: Cell::new(accent_color()), displays: Displays::new(displays()) }
	}

	/// The connected displays, primary first, as last reported to the app:
	/// no system call, so a frame may ask.
	pub fn displays(&self) -> Ref<'_, [Display]> {
		self.displays.get()
	}

	/// Reads the accent color: the new one when it changed.
	fn accent_changed(&self) -> Option<Rgba> {
		let accent = accent_color()?;
		(self.accent.replace(Some(accent)) != Some(accent)).then_some(accent)
	}
}

/// Asks for the session's lock and unlock notifications to `hwnd`.
pub fn attach(hwnd: HWND) {
	// SAFETY: registers this thread's window; fails harmlessly (no lock
	// events) when the session service is unavailable.
	if unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) } == 0 {
		tracing::warn!("cannot register for session notifications");
	}
}

/// Stops the session notifications of the destroyed window.
pub fn detach(hwnd: HWND) {
	// SAFETY: unregisters this window; harmless when it never was.
	unsafe { WTSUnRegisterSessionNotification(hwnd) };
}

impl Shared {
	/// `WM_POWERBROADCAST`: sleep and automatic wake as [`Event::Power`].
	pub(super) fn power_broadcast(&self, wparam: WPARAM) {
		let event = match wparam as u32 {
			PBT_APMSUSPEND => PowerEvent::Suspend,
			PBT_APMRESUMEAUTOMATIC => PowerEvent::Resume,
			_ => return,
		};
		self.dispatch(Event::Power(event));
	}

	/// `WM_WTSSESSION_CHANGE`: the session locked or unlocked, as
	/// [`Event::Power`].
	pub(super) fn session_changed(&self, wparam: WPARAM) {
		let event = match wparam as u32 {
			WTS_SESSION_LOCK => PowerEvent::Lock,
			WTS_SESSION_UNLOCK => PowerEvent::Unlock,
			_ => return,
		};
		self.dispatch(Event::Power(event));
	}

	/// Reports a changed accent color ([`Event::AccentColor`]).
	pub(super) fn accent_changed(&self) {
		if let Some(accent) = self.system.accent_changed() {
			self.dispatch(Event::AccentColor(accent));
		}
	}

	/// The displays may have changed: a worker reads them, and
	/// [`WM_DISPLAYS`] brings them back.
	pub(super) fn displays_changed(&self) {
		let hwnd = self.hwnd() as isize;
		self.system.displays.refresh(displays, move || {
			// SAFETY: posting to a window that is gone fails without harm.
			unsafe { PostMessageW(hwnd as HWND, WM_DISPLAYS, 0, 0) };
		});
	}

	/// [`WM_DISPLAYS`]: reports changed displays
	/// ([`Event::DisplaysChanged`]).
	pub(super) fn displays_read(&self) {
		if self.system.displays.update() {
			self.dispatch(Event::DisplaysChanged);
		}
	}

	/// Moves and resizes the window to `frame` (screen points) in pixels at
	/// the scale of the display under it ([`accessory::to_pixels`]).
	pub(super) fn place_frame(&self, frame: DRect) {
		let pixels = accessory::to_pixels(frame, &self.system.displays());
		set_window_pixels(self.hwnd(), pixels);
	}
}

/// The longest gap between the clicks of a double click (Control Panel ›
/// Mouse › Double-click speed).
pub fn double_click_time() -> Duration {
	// SAFETY: a plain system query.
	Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }))
}

/// Seconds since the last keyboard or mouse input in the session.
pub fn idle_seconds() -> Option<f64> {
	let mut info = LASTINPUTINFO { cbSize: mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
	// SAFETY: `info` is sized and writable.
	if unsafe { GetLastInputInfo(&mut info) } == 0 {
		return None;
	}
	// SAFETY: plain query; both counts wrap every 49.7 days alike.
	let now = unsafe { GetTickCount() };
	Some(f64::from(now.wrapping_sub(info.dwTime)) / 1000.0)
}

/// The accent color (Settings → Personalization → Colors) as opaque sRGB:
/// DWM's `AccentColor` (`0xAABBGGRR`), else the colorization color
/// (`0xAARRGGBB`).
pub fn accent_color() -> Option<Rgba> {
	if let Some(color) = user_dword(w!("Software\\Microsoft\\Windows\\DWM"), w!("AccentColor")) {
		// `0xAABBGGRR` is a `COLORREF` layout with alpha on top.
		return Some(rgb(color).into());
	}
	let mut color = 0u32;
	let mut opaque: BOOL = 0;
	// SAFETY: both pointers are writable.
	let status = unsafe { DwmGetColorizationColor(&mut color, &mut opaque) };
	// `Rgb8::from_u32` reads the low `0xRRGGBB` and ignores the alpha byte.
	if status < 0 {
		tracing::debug!(status, "cannot read the colorization color");
	}
	(status >= 0).then(|| Rgb8::from_u32(color).into())
}

/// Enumerates the connected displays in screen points, the primary one first
/// (as on macOS). Waits on the window manager: [`SystemState::displays`] is
/// the list for the window's thread.
fn displays() -> Vec<Display> {
	/// Appends the display of `monitor` to the `Vec<Display>` at `data`.
	unsafe extern "system" fn each(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
		// SAFETY: `data` is the vector `displays` passed, borrowed for the
		// enumeration.
		let found = unsafe { &mut *(data as *mut Vec<Display>) };
		found.extend(display(monitor));
		1
	}
	let mut found: Vec<Display> = Vec::new();
	// SAFETY: enumerates every monitor synchronously; `found` outlives the
	// call.
	unsafe {
		EnumDisplayMonitors(ptr::null_mut(), ptr::null(), Some(each), (&raw mut found) as LPARAM)
	};
	found.sort_by_key(|display| !display.primary);
	found
}

/// The pointer's position in screen points.
pub fn cursor_position() -> Option<DVec2> {
	let mut cursor = POINT { x: 0, y: 0 };
	// SAFETY: `cursor` is writable.
	if unsafe { GetCursorPos(&mut cursor) } == 0 {
		return None;
	}
	// SAFETY: plain query; the nearest monitor always exists.
	let scale = monitor_scale(unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) });
	Some(DVec2 { x: f64::from(cursor.x) / scale, y: f64::from(cursor.y) / scale })
}

/// Keeps the system (and the display) awake while `keep` is set, for as long
/// as the window's thread runs; `None` lets it sleep again.
pub fn prevent_sleep(keep: Option<KeepAwake>) {
	let flags = match keep {
		None => ES_CONTINUOUS,
		Some(KeepAwake::System) => ES_CONTINUOUS | ES_SYSTEM_REQUIRED,
		Some(KeepAwake::Display) => ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED,
	};
	// SAFETY: sets this thread's execution state.
	unsafe { SetThreadExecutionState(flags) };
}

/// `monitor` as a [`Display`].
fn display(monitor: HMONITOR) -> Option<Display> {
	// SAFETY: `MONITORINFO` is plain data; all-zero is valid.
	let mut info: MONITORINFO = unsafe { mem::zeroed() };
	info.cbSize = mem::size_of::<MONITORINFO>() as u32;
	// SAFETY: `info` is sized and writable.
	if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
		return None;
	}
	let scale = monitor_scale(monitor);
	Some(Display {
		frame: points(info.rcMonitor, scale).as_rect(),
		work_area: points(info.rcWork, scale).as_rect(),
		scale,
		primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
	})
}

/// Device pixels per point of `monitor` (its effective DPI / 96).
fn monitor_scale(monitor: HMONITOR) -> f64 {
	let (mut x, mut y) = (0u32, 0u32);
	// SAFETY: both pointers are writable.
	let status = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) };
	if status < 0 || x == 0 {
		1.0
	} else {
		f64::from(x) / BASE_DPI
	}
}

/// A virtual-screen pixel rect in points at `scale`.
fn points(rect: RECT, scale: f64) -> DRect {
	accessory::to_points(rect.left, rect.top, rect.right, rect.bottom, scale)
}

/// The frame of window `hwnd` in screen points: its pixels divided by its
/// scale, which is the scale of the monitor showing most of it.
pub fn window_frame(hwnd: HWND) -> DRect {
	let [x, y, w, h] = window_pixels(hwnd);
	// SAFETY: plain query of this window.
	let dpi = unsafe { GetDpiForWindow(hwnd) };
	accessory::to_points(x, y, x + w, y + h, f64::from(dpi.max(1)) / BASE_DPI)
}

/// The outer frame `[left, top, width, height]` in virtual-screen pixels.
pub(super) fn window_pixels(hwnd: HWND) -> [i32; 4] {
	let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
	// SAFETY: `rect` is writable.
	unsafe { GetWindowRect(hwnd, &mut rect) };
	[rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top]
}

/// Places a window at a physical outer frame. A DPI change applies Windows'
/// suggested rect during the move, so place the requested frame again.
pub(super) fn set_window_pixels(hwnd: HWND, [x, y, width, height]: [i32; 4]) {
	let place = || {
		// SAFETY: positioning a window of this thread.
		unsafe {
			SetWindowPos(hwnd, ptr::null_mut(), x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE)
		};
	};
	// SAFETY: plain query of the window.
	let dpi = unsafe { GetDpiForWindow(hwnd) };
	place();
	// SAFETY: as above.
	if unsafe { GetDpiForWindow(hwnd) } != dpi {
		place();
	}
}
