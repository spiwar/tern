//! Windows on a Wayland compositor: `xdg_toplevel`s on any compositor that
//! speaks `xdg-shell` ([`Toplevel`]), the globals the host binds once, the
//! seat's devices and the event loop.
//!
//! Frames follow the compositor's frame callbacks; sizes and scales follow
//! `xdg_toplevel` configures, fractional scales (`wp_fractional_scale_v1`
//! with `wp_viewporter`) or integer buffer scales. Decorations are
//! negotiated through `zxdg_decoration_manager_v1` where the compositor
//! offers it: integrated chrome asks for server-side ones, `Chrome::Client`
//! for client-side ones (`Host::request_decorations` switches at run time),
//! and the compositor decides (client-side where it lacks the protocol).
//! Client-side windows are the app's to title (its `app-region: drag`
//! areas move them, its controls minimize, maximize and close them);
//! unless frameless they get a GTK-like frame while they float (see
//! [`frame`]): libadwaita's shadow on subsurfaces below the window, drawn
//! into shared memory, resize handles in a band outside the edges, and
//! rounded corners the app clips its content to, all kept out of the window
//! geometry. Frameless and tiled windows resize from a thin band inside
//! their edges. Windows with a material are translucent; compositors with
//! `ext_background_effect_v1` blur behind them (the blur region carves out
//! the rounded corners). Keys go through xkbcommon with the compositor's
//! keymap (else a fallback layout following the keys) and client-side
//! repeat; text input through `zwp_text_input_v3`; cursors through
//! `wp_cursor_shape_v1` or the cursor theme; the clipboard
//! and drag and drop through the data device, the primary selection through
//! `zwp_primary_selection_device_v1` ([`data`]). Windows carry the
//! app icon through `xdg_toplevel_icon_v1` where the compositor has it;
//! elsewhere docks find it through the app id, the desktop entry's
//! `StartupWMClass` and the `hicolor` theme icon registration installs. Web
//! views show on subsurfaces of the window. `Level::Status` windows are
//! overlay layer surfaces where the compositor has `zwlr_layer_shell_v1`
//! (see [`toplevel`]). Click-through windows have an empty input region.
//! What Wayland has no equivalent for (idle time, input to other clients,
//! the cursor's screen position outside layer surfaces, toplevels'
//! positions) is reported as unknown.

mod conn;
mod cursor;
pub mod data;
mod dispatch;
pub mod frame;
mod toplevel;

use std::{
	cell::{Cell, OnceCell, RefCell},
	fs::File,
	io::{self, Write},
	os::fd::{AsFd, FromRawFd, OwnedFd},
	rc::Rc,
};

pub use conn::{connection, gpu_display};
use stencil_color::Rgba8;
pub use toplevel::Toplevel;
use wayland_client::{
	Connection, EventQueue, QueueHandle,
	backend::WaylandError,
	globals::{GlobalList, registry_queue_init},
	protocol::{
		wl_buffer::WlBuffer,
		wl_compositor::WlCompositor,
		wl_data_device::WlDataDevice,
		wl_data_device_manager::WlDataDeviceManager,
		wl_keyboard::WlKeyboard,
		wl_output::WlOutput,
		wl_pointer::{AxisSource, WlPointer},
		wl_seat::WlSeat,
		wl_shm::{self, WlShm},
		wl_subcompositor::WlSubcompositor,
		wl_touch::WlTouch,
	},
};
#[cfg(feature = "webview")]
use wayland_protocols::wp::{
	alpha_modifier::v1::client::wp_alpha_modifier_v1::WpAlphaModifierV1,
	linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};
use wayland_protocols::{
	ext::background_effect::v1::client::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1,
	wp::{
		cursor_shape::v1::client::{
			wp_cursor_shape_device_v1::WpCursorShapeDeviceV1,
			wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
		},
		fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
		idle_inhibit::zv1::client::zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
		pointer_constraints::zv1::client::{
			zwp_locked_pointer_v1::ZwpLockedPointerV1,
			zwp_pointer_constraints_v1::ZwpPointerConstraintsV1,
		},
		pointer_gestures::zv1::client::{
			zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1,
			zwp_pointer_gesture_swipe_v1::ZwpPointerGestureSwipeV1,
			zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
		},
		primary_selection::zv1::client::{
			zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
			zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
		},
		relative_pointer::zv1::client::{
			zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
			zwp_relative_pointer_v1::ZwpRelativePointerV1,
		},
		text_input::zv3::client::{
			zwp_text_input_manager_v3::ZwpTextInputManagerV3, zwp_text_input_v3::ZwpTextInputV3,
		},
		viewporter::client::wp_viewporter::WpViewporter,
	},
	xdg::{
		activation::v1::client::xdg_activation_v1::XdgActivationV1,
		decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
		shell::client::xdg_wm_base::XdgWmBase,
		system_bell::v1::client::xdg_system_bell_v1::XdgSystemBellV1,
		toplevel_icon::v1::client::{
			xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1,
			xdg_toplevel_icon_v1::XdgToplevelIconV1,
		},
	},
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1;

use self::{cursor::Cursors, data::Data, dispatch::State};
use super::{
	fail,
	shared::{Axes, Message, Server, Shared},
};
use crate::{App, DRect, Display, WindowOptions, app_identity};

/// Largest app icon render handed to the compositor as a toplevel icon
/// (the 1024 px one would take 4 MiB of shared memory).
const TOPLEVEL_ICON_MAX: u32 = 512;

/// The globals the host binds once.
pub struct Globals {
	/// Surfaces.
	pub compositor:        WlCompositor,
	/// Subsurfaces (the client-side frame's shadow, web views).
	pub subcompositor:     Option<WlSubcompositor>,
	/// Toplevel windows.
	pub wm_base:           XdgWmBase,
	/// Shared-memory buffers (cursor themes, drag icons, toplevel icons,
	/// window shadows).
	pub shm:               Option<WlShm>,
	/// The seat (the first one the compositor announces).
	pub seat:              Option<WlSeat>,
	/// The clipboard and drag and drop.
	pub data:              Option<WlDataDeviceManager>,
	/// The primary selection (`zwp_primary_selection_device_manager_v1`).
	pub primary:           Option<ZwpPrimarySelectionDeviceManagerV1>,
	/// Server-side decorations.
	pub decorations:       Option<ZxdgDecorationManagerV1>,
	/// Fractional scales.
	pub fractional:        Option<WpFractionalScaleManagerV1>,
	/// Surface scaling (fractional scales need it).
	pub viewporter:        Option<WpViewporter>,
	/// Named cursor shapes.
	pub cursor_shape:      Option<WpCursorShapeManagerV1>,
	/// Input methods.
	pub text_input:        Option<ZwpTextInputManagerV3>,
	/// Keeping the screen awake.
	pub idle_inhibit:      Option<ZwpIdleInhibitManagerV1>,
	/// Raising windows and asking for attention.
	pub activation:        Option<XdgActivationV1>,
	/// Touchpad pinches and swipes.
	pub gestures:          Option<ZwpPointerGesturesV1>,
	/// Locking the pointer in place (`Host::set_pointer_lock`).
	pub constraints:       Option<ZwpPointerConstraintsV1>,
	/// The mouse's motion, also while the pointer is locked.
	pub relative:          Option<ZwpRelativePointerManagerV1>,
	/// The system bell.
	pub bell:              Option<XdgSystemBellV1>,
	/// Window icons (`xdg_toplevel_icon_manager_v1`, staging).
	pub icons:             Option<XdgToplevelIconManagerV1>,
	/// Background blur (`ext_background_effect_manager_v1`, staging).
	pub background_effect: Option<ExtBackgroundEffectManagerV1>,
	/// GPU buffers (web pages' frames shown as the engine drew them).
	#[cfg(feature = "webview")]
	pub dmabuf:            Option<ZwpLinuxDmabufV1>,
	/// Surface opacity (translucent web pages, staging).
	#[cfg(feature = "webview")]
	pub alpha_modifier:    Option<WpAlphaModifierV1>,
	/// Overlay layer surfaces for desktop accessories (wlroots' layer
	/// shell: KDE, wlroots compositors, Hyprland, COSMIC).
	pub layer_shell:       Option<ZwlrLayerShellV1>,
}

/// The app's icon as an `xdg_toplevel_icon_v1`, made once and set on
/// every window.
struct ToplevelIcon {
	/// The icon.
	icon:     XdgToplevelIconV1,
	/// Its pixel data, which must outlive it.
	_buffers: Vec<WlBuffer>,
}

/// A connected output (monitor).
pub struct Output {
	/// Its global name, for removal.
	pub name:    u32,
	/// The output.
	pub proxy:   WlOutput,
	/// Position in the compositor's space (px).
	pub origin:  (i32, i32),
	/// Current mode size (px).
	pub size:    (i32, i32),
	/// Refresh rate (mHz); 0 when unknown.
	pub refresh: i32,
	/// Integer scale.
	pub scale:   i32,
}

/// What the input method sent since its last `done`.
#[derive(Clone, Debug, Default)]
pub struct Ime {
	/// The new preedit and its cursor (byte offsets; negative: hidden).
	pub preedit: Option<(String, i32, i32)>,
	/// Text to insert.
	pub commit:  Option<String>,
	/// Bytes before and after the selection to delete.
	#[cfg(feature = "webview")]
	pub delete:  Option<(u32, u32)>,
}

/// The native input last committed while `zwp_text_input_v3` is enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeInput {
	/// Focused input element id (`TextInput::element`).
	pub element: u64,
	/// Caret rectangle `[x, y, w, h]` in whole surface pixels.
	pub rect:    [i32; 4],
	/// Commit serial that started this field's active session.
	pub serial:  u32,
}

/// Client-side state of `zwp_text_input_v3` on a seat: how many `commit`
/// requests have been sent on the current object, and which native field
/// (if any) owns the active session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextInputState {
	/// Commits issued on the current `zwp_text_input_v3` object.
	pub commits: u32,
	/// The native field currently enabled on `zwp_text_input_v3`, if any.
	pub native:  Option<NativeInput>,
}

impl TextInputState {
	/// Records a `zwp_text_input_v3.commit` request on the current object.
	pub const fn note_commit(&mut self) {
		self.commits = self.commits.wrapping_add(1);
	}

	/// Clears the active native field while preserving the object's commit
	/// serial counter.
	pub const fn clear_native(&mut self) {
		self.native = None;
	}

	/// Whether a `zwp_text_input_v3.done` event with `serial` belongs to the
	/// active native field session. Serial 0 says nothing about the session:
	/// Smithay (niri, COSMIC) sends it whenever the input method had not yet
	/// seen the latest commit, such as a caret move while typing. The protocol
	/// has clients apply such a batch, and dropping it would lose typed text.
	pub const fn accepts_done(&self, serial: u32) -> bool {
		let Some(native) = self.native else {
			return false;
		};
		serial == 0 || serial.wrapping_sub(native.serial) <= self.commits.wrapping_sub(native.serial)
	}
}

/// The seat's devices and the state of their protocols.
#[derive(Default)]
pub struct Seat {
	/// The pointer.
	pub pointer:      RefCell<Option<WlPointer>>,
	/// The keyboard.
	pub keyboard:     RefCell<Option<WlKeyboard>>,
	/// The touch screen.
	pub touch:        RefCell<Option<WlTouch>>,
	/// Cursor shapes for the pointer.
	pub shape:        RefCell<Option<WpCursorShapeDeviceV1>>,
	/// The input method.
	pub text:         RefCell<Option<ZwpTextInputV3>>,
	/// The input method's pending changes.
	pub ime:          RefCell<Ime>,
	/// Commit serial counter and active native field session for `text`.
	/// Enabling again on the same field makes compositors reactivate the
	/// input method, which regrabs the keyboard and can drop a key release
	/// in flight.
	pub text_state:   Cell<TextInputState>,
	/// The web field currently enabled on this text input, if any.
	#[cfg(feature = "webview")]
	pub web_input:    Cell<Option<crate::WebViewId>>,
	/// Clipboard and drag and drop.
	pub device:       RefCell<Option<WlDataDevice>>,
	/// The primary selection.
	pub primary:      RefCell<Option<ZwpPrimarySelectionDeviceV1>>,
	/// Touchpad pinches.
	pub pinch:        RefCell<Option<ZwpPointerGesturePinchV1>>,
	/// Touchpad swipes.
	pub swipe:        RefCell<Option<ZwpPointerGestureSwipeV1>>,
	/// The pointer's relative motion.
	pub relative:     RefCell<Option<ZwpRelativePointerV1>>,
	/// The pointer's lock, while a window holds it.
	pub lock:         RefCell<Option<ZwpLockedPointerV1>>,
	/// Serial of the pointer's `enter` (cursor changes need it).
	pub enter_serial: Cell<u32>,
	/// Serial of the latest key press or button press (clipboard,
	/// activation).
	pub serial:       Cell<u32>,
	/// Serial of the latest button press (moves, resizes, drags).
	pub press_serial: Cell<u32>,
	/// This pointer frame's scroll.
	pub axes:         Cell<Axes>,
	/// Optional and unordered with respect to the frame's wheel steps.
	axis_source:      Cell<Option<AxisSource>>,
	/// The frame's steps came as whole notches (`axis_discrete`).
	axis_discrete:    Cell<bool>,
}

impl Seat {
	/// An explicit source wins over any wheel steps, whichever arrived first.
	/// Without one, whole notches only mark a wheel: WSLg counts a notch in the
	/// frame that completes it, after the axis values already told its travel.
	fn take_axes(&self) -> Axes {
		let mut axes = self.axes.take();
		let discrete = self.axis_discrete.take();
		if let Some(source) = self.axis_source.take() {
			axes.wheel = matches!(source, AxisSource::Wheel | AxisSource::WheelTilt);
			axes.finger = source == AxisSource::Finger;
		} else if discrete {
			axes.steps = (0, 0);
		}
		axes
	}

	/// Clears the active native field while preserving `text`'s commit serial.
	pub fn clear_native_text_input(&self) {
		let mut state = self.text_state.get();
		state.clear_native();
		self.text_state.set(state);
	}

	/// Sends `commit` on `text` and advances its commit serial counter.
	pub fn commit_text_input(&self, text: &ZwpTextInputV3) {
		text.commit();
		let mut state = self.text_state.get();
		state.note_commit();
		self.text_state.set(state);
	}
}

/// The compositor connection and what the host binds and tracks on it.
pub struct Conn {
	/// The connection.
	pub connection: Connection,
	/// The queue every object dispatches on.
	pub qh:         QueueHandle<State>,
	/// Bound globals.
	pub globals:    Globals,
	/// Connected outputs.
	pub outputs:    RefCell<Vec<Output>>,
	/// The seat's devices.
	pub seat:       Seat,
	/// The clipboard and drag and drop.
	pub data:       Data,
	/// Pointer cursors.
	pub cursors:    Cursors,
	/// The compositor blurs behind surfaces (`ext_background_effect_v1`'s
	/// blur capability).
	pub blur:       Cell<bool>,
	/// The app's toplevel icon, made with the first window.
	icon:           OnceCell<Option<ToplevelIcon>>,
}

impl Conn {
	/// Binds the globals of `list`.
	fn new(
		connection: Connection,
		qh: QueueHandle<State>,
		list: &GlobalList,
	) -> Result<Self, String> {
		let required = |what: &str, err| format!("the compositor lacks {what}: {err}");
		let globals = Globals {
			compositor: list
				.bind(&qh, 4..=6, ())
				.map_err(|err| required("wl_compositor", err))?,
			subcompositor: list.bind(&qh, 1..=1, ()).ok(),
			// Version 1 (WSLg's) lacks only the tiled states, which then
			// never arrive: tiled windows there count as floating.
			wm_base: list
				.bind(&qh, 1..=6, ())
				.map_err(|err| required("xdg_wm_base", err))?,
			shm: list.bind(&qh, 1..=1, ()).ok(),
			seat: list.bind(&qh, 5..=9, ()).ok(),
			data: list.bind(&qh, 3..=3, ()).ok(),
			primary: list.bind(&qh, 1..=1, ()).ok(),
			decorations: list.bind(&qh, 1..=1, ()).ok(),
			fractional: list.bind(&qh, 1..=1, ()).ok(),
			viewporter: list.bind(&qh, 1..=1, ()).ok(),
			cursor_shape: list.bind(&qh, 1..=1, ()).ok(),
			text_input: list.bind(&qh, 1..=1, ()).ok(),
			idle_inhibit: list.bind(&qh, 1..=1, ()).ok(),
			activation: list.bind(&qh, 1..=1, ()).ok(),
			gestures: list.bind(&qh, 1..=1, ()).ok(),
			constraints: list.bind(&qh, 1..=1, ()).ok(),
			relative: list.bind(&qh, 1..=1, ()).ok(),
			bell: list.bind(&qh, 1..=1, ()).ok(),
			icons: list.bind(&qh, 1..=1, ()).ok(),
			background_effect: list.bind(&qh, 1..=1, ()).ok(),
			#[cfg(feature = "webview")]
			dmabuf: list.bind(&qh, 3..=3, ()).ok(),
			#[cfg(feature = "webview")]
			alpha_modifier: list.bind(&qh, 1..=1, ()).ok(),
			layer_shell: list.bind(&qh, 1..=4, ()).ok(),
		};
		let cursors = Cursors::new(&connection, globals.shm.clone());
		let wl = Self {
			connection,
			qh,
			globals,
			outputs: RefCell::new(Vec::new()),
			seat: Seat::default(),
			data: Data::default(),
			cursors,
			blur: Cell::new(false),
			icon: OnceCell::new(),
		};
		for global in list.contents().clone_list() {
			if global.interface == "wl_output" {
				wl.add_output(list.registry(), global.name, global.version);
			}
		}
		Ok(wl)
	}

	/// Binds output `name` (announced with `version`).
	pub fn add_output(
		&self,
		registry: &wayland_client::protocol::wl_registry::WlRegistry,
		name: u32,
		version: u32,
	) {
		let proxy: WlOutput = registry.bind(name, version.min(4), &self.qh, name);
		self.outputs.borrow_mut().push(Output {
			name,
			proxy,
			origin: (0, 0),
			size: (0, 0),
			refresh: 0,
			scale: 1,
		});
	}

	/// A `width` × `height` shared-memory buffer holding straight-alpha
	/// `pixels` (as premultiplied ARGB); `None` without `wl_shm` or when
	/// `pixels` falls short.
	pub fn shm_buffer(&self, width: u32, height: u32, pixels: &[Rgba8]) -> Option<WlBuffer> {
		let shm = self.globals.shm.as_ref()?;
		let count = width as usize * height as usize;
		let stride = width as usize * 4;
		let size = stride * height as usize;
		if count == 0 || pixels.len() < count {
			return None;
		}
		// SAFETY: the name is NUL-terminated; the result is checked.
		let fd = unsafe { libc::memfd_create(c"stencil-shm".as_ptr(), libc::MFD_CLOEXEC) };
		if fd < 0 {
			tracing::warn!(error = %io::Error::last_os_error(), "cannot create a shm memfd");
			return None;
		}
		// SAFETY: a new descriptor owned by nobody else.
		let fd = unsafe { OwnedFd::from_raw_fd(fd) };
		let mut bytes = Vec::with_capacity(size);
		for pixel in &pixels[..count] {
			let [r, g, b, a] = pixel.0;
			let premul = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
			bytes.extend_from_slice(&[premul(b), premul(g), premul(r), a]);
		}
		let mut file = File::from(fd);
		if let Err(err) = file.write_all(&bytes) {
			tracing::warn!(error = %err, "cannot fill a shm buffer");
			return None;
		}
		let pool = shm.create_pool(file.as_fd(), size as i32, &self.qh, ());
		let buffer = pool.create_buffer(
			0,
			width as i32,
			height as i32,
			stride as i32,
			wl_shm::Format::Argb8888,
			&self.qh,
			(),
		);
		pool.destroy();
		Some(buffer)
	}

	/// The app's icon for toplevels: named after the app id (the themed
	/// icon `register_associations` installs) with the app's square PNG
	/// renders up to [`TOPLEVEL_ICON_MAX`] as pixel data. `None` when the
	/// compositor lacks `xdg_toplevel_icon_manager_v1` or the app has no
	/// icon; docks then match windows by app id to the desktop entry.
	pub fn toplevel_icon(&self) -> Option<&XdgToplevelIconV1> {
		self
			.icon
			.get_or_init(|| {
				let manager = self.globals.icons.as_ref()?;
				let app = app_identity();
				let art = app.icon?;
				let icon = manager.create_icon(&self.qh, ());
				icon.set_name(app.id.clone());
				let buffers = art
					.png
					.iter()
					.filter(|&&(px, _)| px <= TOPLEVEL_ICON_MAX)
					.filter_map(|&(_, png)| {
						let image = stencil_image::decode(
							stencil_image::Format::Png,
							png,
							stencil_image::Limits::NONE,
						)
						.ok()?;
						if image.width != image.height {
							return None;
						}
						let buffer = self.shm_buffer(image.width, image.height, &image.pixels)?;
						icon.add_buffer(&buffer, 1);
						Some(buffer)
					})
					.collect();
				Some(ToplevelIcon { icon, _buffers: buffers })
			})
			.as_ref()
			.map(|icon| &icon.icon)
	}

	/// Seconds between display refreshes of `outputs` (the fastest; every
	/// output's when empty), 1/60 when unknown.
	pub fn refresh_period(&self, outputs: &[WlOutput]) -> f64 {
		let fastest = self
			.outputs
			.borrow()
			.iter()
			.filter(|o| outputs.is_empty() || outputs.contains(&o.proxy))
			.map(|o| o.refresh)
			.max()
			.unwrap_or(0);
		if fastest > 0 {
			1000.0 / f64::from(fastest)
		} else {
			1.0 / 60.0
		}
	}

	/// The connected outputs in the compositor's space (points: pixels
	/// divided by each output's scale), the first announced as primary;
	/// work areas are the whole outputs (Wayland does not report panels).
	pub fn displays(&self) -> Vec<Display> {
		self
			.outputs
			.borrow()
			.iter()
			.enumerate()
			.map(|(i, output)| {
				let frame = Self::screen(output).as_rect();
				let scale = f64::from(output.scale.max(1));
				Display { frame, work_area: frame, scale, primary: i == 0 }
			})
			.collect()
	}

	/// The outputs' frames as [`displays`](Self::displays) has them, in
	/// full precision.
	pub fn screens(&self) -> Vec<DRect> {
		self.outputs.borrow().iter().map(Self::screen).collect()
	}

	/// `output`'s frame in the compositor's space (points).
	fn screen(output: &Output) -> DRect {
		let scale = f64::from(output.scale.max(1));
		DRect {
			x: f64::from(output.origin.0),
			y: f64::from(output.origin.1),
			w: f64::from(output.size.0) / scale,
			h: f64::from(output.size.1) / scale,
		}
	}

	/// Sends what the loop queued; exits on a broken connection.
	fn flush(&self) {
		alive(self.connection.flush());
	}
}

/// Registers the window runtime's handler for a fatal buffer or explicit-sync
/// protocol violation. Losing the display itself says nothing about the driver.
pub fn on_presentation_error(report: fn()) {
	let _ = PRESENTATION_ERROR.set(report);
}

static PRESENTATION_ERROR: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

fn presentation_error(interface: &str) -> bool {
	matches!(
		interface,
		"wp_linux_drm_syncobj_surface_v1"
			| "zwp_linux_surface_synchronization_v1"
			| "zwp_linux_buffer_params_v1"
			| "zwp_linux_dmabuf_v1"
			| "wl_buffer"
	)
}

fn protocol_error(err: &wayland_backend::protocol::ProtocolError) -> ! {
	if presentation_error(&err.object_interface)
		&& let Some(report) = PRESENTATION_ERROR.get()
	{
		report();
	}
	fail(&format!("Wayland protocol error: {err}"))
}

/// Exits when a call on the connection failed for good: it broke, or the
/// compositor reported a protocol error (`WouldBlock` is no failure).
fn alive<T>(result: Result<T, WaylandError>) {
	match result {
		Err(WaylandError::Io(err)) if err.kind() != io::ErrorKind::WouldBlock => {
			fail(&format!("the Wayland connection broke: {err}"));
		},
		Err(WaylandError::Protocol(err)) => protocol_error(&err),
		_ => {},
	}
}

/// Runs the handlers of the events read; exits when dispatching fails.
fn dispatch(queue: &mut EventQueue<State>, state: &mut State) {
	if let Err(err) = queue.dispatch_pending(state) {
		if let wayland_client::DispatchError::Backend(WaylandError::Protocol(err)) = &err {
			protocol_error(err);
		}
		fail(&format!("Wayland dispatch failed: {err}"));
	}
}

/// Opens the first window with `options` driven by `app` on the
/// compositor and runs the loop until the last window closed or the app
/// quit; exits with status 1 when the compositor is unusable.
pub fn run(options: &WindowOptions, app: Box<dyn App>) -> ! {
	let conn = connection().unwrap_or_else(|err| fail(&err.to_string()));
	tracing::info!("compositor connection established");
	let (list, mut queue) = registry_queue_init::<State>(&conn)
		.unwrap_or_else(|err| fail(&format!("cannot read the Wayland globals: {err}")));
	let wl = Rc::new(Conn::new(conn, queue.handle(), &list).unwrap_or_else(|err| fail(&err)));
	let shared =
		Rc::new(Shared::new(Server::Wayland(Rc::clone(&wl))).unwrap_or_else(|err| fail(&err)));
	let mut state = State { shared: Rc::clone(&shared), wl: Rc::clone(&wl) };
	// Seat capabilities, keymap, outputs' modes and scales before the first
	// window: its first configure then has what it needs.
	if let Err(err) = queue.roundtrip(&mut state) {
		fail(&format!("Wayland roundtrip failed: {err}"));
	}
	shared.server.open(&shared, options, app);
	// Launches forwarded while the first window opened heard that this
	// instance still starts; they wait for it.
	let waker = std::sync::Arc::clone(&shared.waker);
	crate::instance::set_waker(move || waker.send(Message::SecondInstance));
	loop {
		let span = tracing::trace_span!("dispatch").entered();
		dispatch(&mut queue, &mut state);
		// Key repeat is the client's: a repeat that came due while a handler
		// was busy waits for what arrived meanwhile (a read never blocks),
		// whose key release cancels it.
		if shared.repeat_due()
			&& let Some(guard) = queue.prepare_read()
		{
			alive(guard.read());
			dispatch(&mut queue, &mut state);
		}
		for win in shared.all_windows() {
			if let Some(toplevel) = win.wayland() {
				toplevel.apply_configure(&win);
			}
		}
		shared.service();
		drop(span);
		if shared.finished() {
			break;
		}
		wl.flush();
		let Some(guard) = queue.prepare_read() else {
			continue;
		};
		let polled = shared.poll(guard.connection_fd());
		if polled.conn {
			alive(guard.read());
		} else {
			drop(guard);
		}
		shared.after_poll(polled);
	}
	shared.close_all();
	let _ = wl.connection.flush();
	crate::finish_exit_work();
	std::process::exit(0)
}

#[cfg(test)]
mod tests {
	use super::presentation_error;

	#[test]
	fn only_buffer_and_sync_violations_change_the_next_launchs_driver() {
		assert!(presentation_error("wp_linux_drm_syncobj_surface_v1"));
		assert!(presentation_error("zwp_linux_buffer_params_v1"));
		assert!(!presentation_error("zwp_text_input_v3"));
		assert!(!presentation_error("xdg_toplevel"));
	}
}
