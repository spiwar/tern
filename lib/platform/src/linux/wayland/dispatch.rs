//! The event queue's state and the handlers of every protocol object the
//! host creates (the data device's are in [`super::data`]): each routes to
//! the window the object belongs to (its user data is the window id) or to
//! the seat and output state.

use std::{
	rc::Rc,
	sync::atomic::{AtomicBool, Ordering},
};

#[cfg(feature = "webview")]
use wayland_client::protocol::wl_buffer;
use wayland_client::{
	Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop,
	globals::GlobalListContents,
	protocol::{
		wl_buffer::WlBuffer,
		wl_callback::{self, WlCallback},
		wl_compositor::WlCompositor,
		wl_keyboard::{self, WlKeyboard},
		wl_output::{self, WlOutput},
		wl_pointer::{self, WlPointer},
		wl_region::WlRegion,
		wl_registry::{self, WlRegistry},
		wl_seat::{self, WlSeat},
		wl_shm::WlShm,
		wl_shm_pool::WlShmPool,
		wl_subcompositor::WlSubcompositor,
		wl_subsurface::WlSubsurface,
		wl_surface::{self, WlSurface},
		wl_touch::{self, WlTouch},
	},
};
#[cfg(feature = "webview")]
use wayland_protocols::wp::{
	alpha_modifier::v1::client::{
		wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1,
		wp_alpha_modifier_v1::WpAlphaModifierV1,
	},
	linux_dmabuf::zv1::client::{
		zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
		zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
	},
};
use wayland_protocols::{
	ext::background_effect::v1::client::{
		ext_background_effect_manager_v1::{self, ExtBackgroundEffectManagerV1},
		ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
	},
	wp::{
		cursor_shape::v1::client::{
			wp_cursor_shape_device_v1::WpCursorShapeDeviceV1,
			wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
		},
		fractional_scale::v1::client::{
			wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
			wp_fractional_scale_v1::{self, WpFractionalScaleV1},
		},
		idle_inhibit::zv1::client::{
			zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
			zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
		},
		pointer_constraints::zv1::client::{
			zwp_locked_pointer_v1::{self, ZwpLockedPointerV1},
			zwp_pointer_constraints_v1::ZwpPointerConstraintsV1,
		},
		pointer_gestures::zv1::client::{
			zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
			zwp_pointer_gesture_swipe_v1::{self, ZwpPointerGestureSwipeV1},
			zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
		},
		relative_pointer::zv1::client::{
			zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
			zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
		},
		text_input::zv3::client::{
			zwp_text_input_manager_v3::ZwpTextInputManagerV3,
			zwp_text_input_v3::{self, ZwpTextInputV3},
		},
		viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
	},
	xdg::{
		activation::v1::client::{
			xdg_activation_token_v1::{self, XdgActivationTokenV1},
			xdg_activation_v1::XdgActivationV1,
		},
		decoration::zv1::client::{
			zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
			zxdg_toplevel_decoration_v1::{self, ZxdgToplevelDecorationV1},
		},
		shell::client::{
			xdg_surface::{self, XdgSurface},
			xdg_toplevel::{self, XdgToplevel},
			xdg_wm_base::{self, XdgWmBase},
		},
		system_bell::v1::client::xdg_system_bell_v1::XdgSystemBellV1,
		toplevel_icon::v1::client::{
			xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1,
			xdg_toplevel_icon_v1::XdgToplevelIconV1,
		},
	},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
	zwlr_layer_shell_v1::ZwlrLayerShellV1,
	zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};

use super::{Conn, TextInputState, frame::StripOf};
#[cfg(feature = "webview")]
use crate::linux::{
	shared::Touch,
	web::{self, BufferData, WebFrame, WebSurface},
};
use crate::{
	DVec2, ScrollPhase,
	linux::{
		keyboard::{Keyboard, Names, StateFrom},
		shared::{Axes, Shared},
		web::engine::TouchPhase,
		window::Win,
	},
};

/// What the event queue dispatches to.
pub struct State {
	/// Everything the windows share.
	pub shared: Rc<Shared>,
	/// The compositor connection.
	pub wl:     Rc<Conn>,
}

impl State {
	/// Window `id`.
	fn window(&self, id: u64) -> Option<Rc<Win>> {
		self.shared.window(id)
	}

	/// The window of `surface` (its user data is the window id).
	fn window_of(&self, surface: &WlSurface) -> Option<Rc<Win>> {
		surface.data::<u64>().and_then(|&id| self.window(id))
	}

	/// The window under the pointer.
	fn pointer_window(&self) -> Option<Rc<Win>> {
		self
			.shared
			.seat
			.pointer_focus
			.get()
			.and_then(|id| self.window(id))
	}
}

delegate_noop!(State: WlCompositor);
delegate_noop!(State: WlSubcompositor);
delegate_noop!(State: WlSubsurface);
delegate_noop!(State: WlRegion);
delegate_noop!(State: ExtBackgroundEffectSurfaceV1);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: WlShmPool);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ZxdgDecorationManagerV1);
delegate_noop!(State: WpFractionalScaleManagerV1);
delegate_noop!(State: WpViewporter);
delegate_noop!(State: WpViewport);
delegate_noop!(State: WpCursorShapeManagerV1);
delegate_noop!(State: WpCursorShapeDeviceV1);
delegate_noop!(State: ZwpTextInputManagerV3);
delegate_noop!(State: ZwpIdleInhibitManagerV1);
delegate_noop!(State: ZwpIdleInhibitorV1);
delegate_noop!(State: XdgActivationV1);
delegate_noop!(State: ZwpPointerGesturesV1);
delegate_noop!(State: ZwpPointerConstraintsV1);
delegate_noop!(State: ZwpRelativePointerManagerV1);
delegate_noop!(State: XdgSystemBellV1);
delegate_noop!(State: ignore XdgToplevelIconManagerV1);
delegate_noop!(State: XdgToplevelIconV1);
#[cfg(feature = "webview")]
delegate_noop!(State: ignore ZwpLinuxDmabufV1);
#[cfg(feature = "webview")]
delegate_noop!(State: WpAlphaModifierV1);
#[cfg(feature = "webview")]
delegate_noop!(State: WpAlphaModifierSurfaceV1);
delegate_noop!(State: ZwlrLayerShellV1);

#[cfg(feature = "webview")]
impl Dispatch<WlSurface, WebSurface> for State {
	fn event(
		_: &mut Self,
		_: &WlSurface,
		_: wl_surface::Event,
		_: &WebSurface,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
	}
}

#[cfg(feature = "webview")]
impl Dispatch<WlBuffer, BufferData> for State {
	fn event(
		state: &mut Self,
		_: &WlBuffer,
		event: wl_buffer::Event,
		data: &BufferData,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		if matches!(event, wl_buffer::Event::Release)
			&& let Some(buffer) = data.get()
			&& let Some(win) = state.window(buffer.window)
		{
			win.webviews.released(buffer.view, buffer.slot);
		}
	}
}

#[cfg(feature = "webview")]
impl Dispatch<ZwpLinuxBufferParamsV1, BufferData> for State {
	wayland_client::event_created_child!(State, ZwpLinuxBufferParamsV1, [
		zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, BufferData::new()),
	]);

	fn event(
		state: &mut Self,
		params: &ZwpLinuxBufferParamsV1,
		event: zwp_linux_buffer_params_v1::Event,
		data: &BufferData,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		let Some(&made) = data.get() else {
			return;
		};
		let web::Slot::Dmabuf(key) = made.slot else {
			return;
		};
		let buffer = match event {
			zwp_linux_buffer_params_v1::Event::Created { buffer } => {
				if let Some(data) = buffer.data::<BufferData>() {
					let _ = data.set(made);
				}
				Some(buffer)
			},
			zwp_linux_buffer_params_v1::Event::Failed => {
				tracing::warn!("the compositor rejected a dmabuf import");
				None
			},
			_ => return,
		};
		params.destroy();
		match state.window(made.window) {
			Some(win) => win.webviews.imported(made.view, key, buffer),
			None => {
				if let Some(buffer) = buffer {
					buffer.destroy();
				}
			},
		}
	}
}

#[cfg(feature = "webview")]
impl Dispatch<WlCallback, WebFrame> for State {
	fn event(
		state: &mut Self,
		_: &WlCallback,
		event: wl_callback::Event,
		frame: &WebFrame,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		if let wl_callback::Event::Done { .. } = event
			&& let Some(win) = state.window(frame.window)
		{
			win.webviews.frame_done(frame.view);
		}
	}
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
	fn event(
		state: &mut Self,
		registry: &WlRegistry,
		event: wl_registry::Event,
		_: &GlobalListContents,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		match event {
			wl_registry::Event::Global { name, interface, version } if interface == "wl_output" => {
				state.wl.add_output(registry, name, version);
			},
			wl_registry::Event::GlobalRemove { name } => {
				let mut outputs = state.wl.outputs.borrow_mut();
				if let Some(at) = outputs.iter().position(|o| o.name == name) {
					let output = outputs.remove(at);
					tracing::debug!(remaining = outputs.len(), "display removed");
					if output.proxy.version() >= 3 {
						output.proxy.release();
					}
				}
			},
			_ => {},
		}
	}
}

impl Dispatch<XdgWmBase, ()> for State {
	fn event(
		_: &mut Self,
		wm_base: &XdgWmBase,
		event: xdg_wm_base::Event,
		(): &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		if let xdg_wm_base::Event::Ping { serial } = event {
			wm_base.pong(serial);
		}
	}
}

impl Dispatch<WlOutput, u32> for State {
	fn event(
		state: &mut Self,
		output: &WlOutput,
		event: wl_output::Event,
		_: &u32,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		{
			let mut outputs = state.wl.outputs.borrow_mut();
			let Some(entry) = outputs.iter_mut().find(|o| &o.proxy == output) else {
				return;
			};
			match event {
				wl_output::Event::Geometry { x, y, .. } => entry.origin = (x, y),
				wl_output::Event::Mode { flags, width, height, refresh } => {
					if let WEnum::Value(flags) = flags
						&& flags.contains(wl_output::Mode::Current)
					{
						entry.size = (width, height);
						entry.refresh = refresh;
						tracing::debug!(width, height, refresh, "display changed");
					}
				},
				wl_output::Event::Scale { factor } => {
					entry.scale = factor.max(1);
					tracing::debug!(scale = entry.scale, "scale changed");
				},
				wl_output::Event::Done => {},
				_ => return,
			}
		}
		// An output changed its scale: the windows re-evaluate theirs.
		for win in state.shared.all_windows() {
			win.notify_resize();
		}
	}
}

impl Dispatch<WlSurface, u64> for State {
	fn event(
		state: &mut Self,
		_: &WlSurface,
		event: wl_surface::Event,
		&id: &u64,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		let Some(win) = state.window(id) else {
			return;
		};
		let Some(toplevel) = win.wayland() else {
			return;
		};
		match event {
			wl_surface::Event::Enter { output } => toplevel.output(&win, &output, true),
			wl_surface::Event::Leave { output } => toplevel.output(&win, &output, false),
			wl_surface::Event::PreferredBufferScale { factor } => {
				toplevel.set_preferred_scale(&win, factor);
			},
			_ => {},
		}
	}
}

impl Dispatch<WlSurface, StripOf> for State {
	fn event(
		_: &mut Self,
		_: &WlSurface,
		_: wl_surface::Event,
		_: &StripOf,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
	}
}

impl Dispatch<ExtBackgroundEffectManagerV1, ()> for State {
	fn event(
		state: &mut Self,
		_: &ExtBackgroundEffectManagerV1,
		event: ext_background_effect_manager_v1::Event,
		(): &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		if let ext_background_effect_manager_v1::Event::Capabilities { flags } = event {
			let blur = matches!(
				flags,
				WEnum::Value(flags) if flags.contains(ext_background_effect_manager_v1::Capability::Blur)
			);
			if state.wl.blur.replace(blur) != blur {
				for win in state.shared.all_windows() {
					if win
						.wayland()
						.is_some_and(|toplevel| toplevel.blur_changed(&win))
					{
						win.request_frame();
					}
				}
			}
		}
	}
}

impl Dispatch<WlCallback, u64> for State {
	fn event(
		state: &mut Self,
		_: &WlCallback,
		event: wl_callback::Event,
		&id: &u64,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		if let wl_callback::Event::Done { .. } = event
			&& let Some(win) = state.window(id)
			&& let Some(toplevel) = win.wayland()
		{
			toplevel.frame_done();
		}
	}
}

impl Dispatch<XdgSurface, u64> for State {
	fn event(
		state: &mut Self,
		_: &XdgSurface,
		event: xdg_surface::Event,
		&id: &u64,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		if let xdg_surface::Event::Configure { serial } = event
			&& let Some(win) = state.window(id)
			&& let Some(toplevel) = win.wayland()
		{
			toplevel.surface_configure(serial);
		}
	}
}

impl Dispatch<XdgToplevel, u64> for State {
	fn event(
		state: &mut Self,
		_: &XdgToplevel,
		event: xdg_toplevel::Event,
		&id: &u64,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		let Some(win) = state.window(id) else {
			return;
		};
		match event {
			xdg_toplevel::Event::Configure { width, height, states } => {
				if let Some(toplevel) = win.wayland() {
					toplevel.toplevel_configure(width, height, &states);
				}
			},
			xdg_toplevel::Event::ConfigureBounds { width, height } => {
				if let Some(toplevel) = win.wayland() {
					toplevel.configure_bounds(width, height);
				}
			},
			xdg_toplevel::Event::Close => win.request_close(),
			_ => {},
		}
	}
}

impl Dispatch<ZwlrLayerSurfaceV1, u64> for State {
	fn event(
		state: &mut Self,
		_: &ZwlrLayerSurfaceV1,
		event: zwlr_layer_surface_v1::Event,
		&id: &u64,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		let Some(win) = state.window(id) else {
			return;
		};
		match event {
			zwlr_layer_surface_v1::Event::Configure { serial, width, height } => {
				if let Some(toplevel) = win.wayland() {
					toplevel.layer_configure(serial, width, height);
				}
			},
			// The compositor will not show it again (its output went away).
			zwlr_layer_surface_v1::Event::Closed => win.request_close(),
			_ => {},
		}
	}
}

impl Dispatch<ZxdgToplevelDecorationV1, u64> for State {
	fn event(
		state: &mut Self,
		_: &ZxdgToplevelDecorationV1,
		event: zxdg_toplevel_decoration_v1::Event,
		&id: &u64,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		if let zxdg_toplevel_decoration_v1::Event::Configure { mode: WEnum::Value(mode) } = event
			&& let Some(win) = state.window(id)
			&& let Some(toplevel) = win.wayland()
		{
			toplevel.set_decorated(&win, mode);
		}
	}
}

impl Dispatch<WpFractionalScaleV1, u64> for State {
	fn event(
		state: &mut Self,
		_: &WpFractionalScaleV1,
		event: wp_fractional_scale_v1::Event,
		&id: &u64,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
			&& let Some(win) = state.window(id)
			&& let Some(toplevel) = win.wayland()
		{
			toplevel.set_fraction(&win, f64::from(scale) / 120.0);
		}
	}
}

impl Dispatch<XdgActivationTokenV1, u64> for State {
	fn event(
		state: &mut Self,
		token: &XdgActivationTokenV1,
		event: xdg_activation_token_v1::Event,
		&id: &u64,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		if let xdg_activation_token_v1::Event::Done { token: text } = event {
			if let (Some(win), Some(activation)) = (state.window(id), &state.wl.globals.activation)
				&& let Some(toplevel) = win.wayland()
			{
				activation.activate(text, &toplevel.surface);
			}
			token.destroy();
		}
	}
}

impl Dispatch<WlSeat, ()> for State {
	fn event(
		state: &mut Self,
		wl_seat: &WlSeat,
		event: wl_seat::Event,
		(): &(),
		_: &Connection,
		qh: &QueueHandle<Self>,
	) {
		let wl_seat::Event::Capabilities { capabilities: WEnum::Value(caps) } = event else {
			return;
		};
		let seat = &state.wl.seat;
		let globals = &state.wl.globals;
		let has_pointer = caps.contains(wl_seat::Capability::Pointer);
		if has_pointer != seat.pointer.borrow().is_some() {
			if has_pointer {
				let pointer = wl_seat.get_pointer(qh, ());
				*seat.shape.borrow_mut() = globals
					.cursor_shape
					.as_ref()
					.map(|manager| manager.get_pointer(&pointer, qh, ()));
				if let Some(gestures) = &globals.gestures {
					*seat.pinch.borrow_mut() = Some(gestures.get_pinch_gesture(&pointer, qh, ()));
					*seat.swipe.borrow_mut() = Some(gestures.get_swipe_gesture(&pointer, qh, ()));
				}
				if let Some(manager) = &globals.relative {
					*seat.relative.borrow_mut() = Some(manager.get_relative_pointer(&pointer, qh, ()));
				}
				*seat.pointer.borrow_mut() = Some(pointer);
			} else {
				if let Some(shape) = seat.shape.borrow_mut().take() {
					shape.destroy();
				}
				if let Some(pinch) = seat.pinch.borrow_mut().take() {
					pinch.destroy();
				}
				if let Some(swipe) = seat.swipe.borrow_mut().take() {
					swipe.destroy();
				}
				if let Some(relative) = seat.relative.borrow_mut().take() {
					relative.destroy();
				}
				if let Some(lock) = seat.lock.borrow_mut().take() {
					lock.destroy();
				}
				if let Some(pointer) = seat.pointer.borrow_mut().take() {
					pointer.release();
				}
				state.shared.seat.pointer_focus.set(None);
			}
		}
		let has_keyboard = caps.contains(wl_seat::Capability::Keyboard);
		if has_keyboard != seat.keyboard.borrow().is_some() {
			if has_keyboard {
				*seat.keyboard.borrow_mut() = Some(wl_seat.get_keyboard(qh, ()));
				*seat.text.borrow_mut() = globals
					.text_input
					.as_ref()
					.map(|manager| manager.get_text_input(wl_seat, qh, ()));
				seat.text_state.set(TextInputState::default());
				if let Some(manager) = &globals.data {
					*seat.device.borrow_mut() = Some(manager.get_data_device(wl_seat, qh, ()));
				}
				if let Some(manager) = &globals.primary {
					*seat.primary.borrow_mut() = Some(manager.get_device(wl_seat, qh, ()));
				}
			} else {
				if let Some(text) = seat.text.borrow_mut().take() {
					text.destroy();
					seat.ime.take();
					seat.text_state.set(TextInputState::default());
					#[cfg(feature = "webview")]
					seat.web_input.set(None);
				}
				if let Some(keyboard) = seat.keyboard.borrow_mut().take() {
					keyboard.release();
				}
				state.shared.seat.keyboard_focus.set(None);
				state.shared.seat.text_focus.set(None);
				state.shared.seat.repeat.set(None);
			}
		}
		let has_touch = caps.contains(wl_seat::Capability::Touch);
		if has_touch != seat.touch.borrow().is_some() {
			if has_touch {
				*seat.touch.borrow_mut() = Some(wl_seat.get_touch(qh, ()));
			} else if let Some(touch) = seat.touch.borrow_mut().take() {
				touch.release();
				state.shared.seat.touches.borrow_mut().clear();
			}
		}
	}
}

impl Dispatch<WlPointer, ()> for State {
	fn event(
		state: &mut Self,
		_: &WlPointer,
		event: wl_pointer::Event,
		(): &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		let seat = &state.shared.seat;
		let wl_seat = &state.wl.seat;
		match event {
			wl_pointer::Event::Enter { serial, surface, surface_x, surface_y } => {
				#[cfg(feature = "webview")]
				if let Some(at) = web::surface_of(&surface) {
					let Some(win) = state.window(at.window) else {
						return;
					};
					wl_seat.enter_serial.set(serial);
					seat.pointer_focus.set(Some(win.id));
					let local = DVec2 { x: surface_x, y: surface_y };
					win.webviews.pointer_enter(&win, at.view, at.strip, local);
					return;
				}
				let (win, strip) = match surface.data::<StripOf>() {
					Some(of) => (state.window(of.window), Some(of.strip)),
					None => (state.window_of(&surface), None),
				};
				let Some(win) = win else {
					return;
				};
				let Some(toplevel) = win.wayland() else {
					return;
				};
				wl_seat.enter_serial.set(serial);
				seat.pointer_focus.set(Some(win.id));
				toplevel.set_strip(strip);
				let pos = toplevel.content_pos(DVec2 { x: surface_x, y: surface_y });
				win.pointer_enter(pos, strip.is_some());
			},
			wl_pointer::Event::Leave { .. } => {
				wl_seat.take_axes();
				seat.buttons.set(0);
				if let Some(win) = state.pointer_window() {
					seat.pointer_focus.set(None);
					if win.webviews.pointing() {
						win.webviews.pointer_leave(&win);
					} else {
						win.pointer_leave();
					}
					if let Some(toplevel) = win.wayland() {
						toplevel.set_strip(None);
					}
				}
			},
			wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
				if let Some(win) = state.pointer_window() {
					let pos = DVec2 { x: surface_x, y: surface_y };
					if win.webviews.pointing() {
						win.webviews.pointer_motion(&win, pos);
					} else if let Some(toplevel) = win.wayland() {
						win.pointer_motion(toplevel.content_pos(pos));
					}
				}
			},
			wl_pointer::Event::Button { serial, button, state: pressed, .. } => {
				if let Some(win) = state.pointer_window() {
					let pressed = pressed == WEnum::Value(wl_pointer::ButtonState::Pressed);
					if pressed {
						wl_seat.serial.set(serial);
						wl_seat.press_serial.set(serial);
					}
					if win.webviews.pointing() {
						win.webviews.pointer_button(&win, button, pressed);
					} else {
						win.pointer_button(button, pressed);
					}
				}
			},
			wl_pointer::Event::Axis { time, axis: WEnum::Value(axis), value } => {
				let mut axes = wl_seat.axes.get();
				match axis {
					wl_pointer::Axis::HorizontalScroll => axes.dx += value,
					wl_pointer::Axis::VerticalScroll => axes.dy += value,
					_ => {},
				}
				axes.any = true;
				axes.time = Some(time);
				wl_seat.axes.set(axes);
			},
			// Notches: high-resolution steps (120 a notch) from `wl_seat` 8
			// on, whole notches before (an axis value is 10 or 15 a notch, by
			// compositor).
			wl_pointer::Event::AxisValue120 { axis: WEnum::Value(axis), value120 } => {
				wl_seat
					.axes
					.set(stepped(wl_seat.axes.get(), axis, value120));
			},
			wl_pointer::Event::AxisDiscrete { axis: WEnum::Value(axis), discrete } => {
				wl_seat.axis_discrete.set(true);
				wl_seat
					.axes
					.set(stepped(wl_seat.axes.get(), axis, discrete.saturating_mul(120)));
			},
			wl_pointer::Event::AxisSource { axis_source: WEnum::Value(source) } => {
				wl_seat.axis_source.set(Some(source));
			},
			wl_pointer::Event::AxisStop { time, .. } => {
				let mut axes = wl_seat.axes.get();
				axes.stopped = true;
				axes.time = Some(time);
				axes.any = true;
				axes.finger = true;
				wl_seat.axes.set(axes);
			},
			wl_pointer::Event::Frame => {
				let axes = wl_seat.take_axes();
				if axes.any
					&& let Some(win) = state.pointer_window()
				{
					if win.webviews.pointing() {
						win.web_pointer_frame(axes);
					} else {
						win.pointer_frame(axes);
					}
				}
			},
			_ => {},
		}
	}
}

/// `axes` with `steps` wheel steps (120 a notch) more along `axis`.
const fn stepped(mut axes: Axes, axis: wl_pointer::Axis, steps: i32) -> Axes {
	match axis {
		wl_pointer::Axis::HorizontalScroll => axes.steps.0 += steps,
		wl_pointer::Axis::VerticalScroll => axes.steps.1 += steps,
		_ => {},
	}
	// WSLg sends axis_discrete without axis_source, even for a fraction
	// of a notch (zero steps, travel in the accompanying axis value).
	axes.wheel = true;
	axes.any = true;
	axes
}

impl Dispatch<WlKeyboard, ()> for State {
	fn event(
		state: &mut Self,
		_: &WlKeyboard,
		event: wl_keyboard::Event,
		(): &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		let seat = &state.shared.seat;
		match event {
			wl_keyboard::Event::Keymap { format, fd, size } => {
				let keymap = if format == WEnum::Value(wl_keyboard::KeymapFormat::XkbV1) {
					Keyboard::from_keymap(fd, size)
				} else {
					// A compositor may repeat `no_keymap` (wlroots does on every
					// change of its seat's keyboard): say so once.
					static REPORTED: AtomicBool = AtomicBool::new(false);
					if REPORTED.swap(true, Ordering::Relaxed) {
						tracing::debug!(?format, "the compositor sent no xkb keymap");
					} else {
						tracing::warn!(
							?format,
							"the compositor sent no xkb keymap: keys follow a fallback layout"
						);
					}
					None
				};
				// The compositor's modifier masks are for its own keymap: a
				// fallback follows the keys instead.
				*seat.xkb.borrow_mut() = Some(
					keymap.unwrap_or_else(|| Keyboard::fallback(&Names::default(), StateFrom::Keys)),
				);
			},
			wl_keyboard::Event::Enter { serial, surface, keys } => {
				let Some(win) = state.window_of(&surface) else {
					return;
				};
				state.wl.seat.serial.set(serial);
				seat.keyboard_focus.set(Some(win.id));
				let pressed = keys
					.as_chunks::<4>()
					.0
					.iter()
					.map(|&key| u32::from_ne_bytes(key));
				if let Some(held) = seat
					.xkb
					.borrow()
					.as_ref()
					.and_then(|xkb| xkb.refocus(pressed))
				{
					seat.held.set(held);
				}
				win.keyboard_focus(true);
			},
			wl_keyboard::Event::Leave { surface, .. } => {
				seat.repeat.set(None);
				if let Some(win) = state.window_of(&surface) {
					if seat.keyboard_focus.get() == Some(win.id) {
						seat.keyboard_focus.set(None);
					}
					win.keyboard_focus(false);
				}
			},
			wl_keyboard::Event::Key { serial, key, state: key_state, .. } => {
				let down = key_state == WEnum::Value(wl_keyboard::KeyState::Pressed);
				if let Some(win) = seat.keyboard_focus.get().and_then(|id| state.window(id)) {
					if down {
						state.wl.seat.serial.set(serial);
					}
					win.key(key, down, false);
				}
				// After the key, as the compositor's modifiers event would be.
				if let Some(held) = seat
					.xkb
					.borrow()
					.as_ref()
					.and_then(|xkb| xkb.follow(key, down))
				{
					seat.held.set(held);
				}
			},
			wl_keyboard::Event::Modifiers {
				mods_depressed, mods_latched, mods_locked, group, ..
			} => {
				let held = seat.xkb.borrow().as_ref().map(|xkb| {
					xkb.set_modifiers([mods_depressed, mods_latched, mods_locked], [0, 0, group]);
					xkb.held()
				});
				if let Some(held) = held {
					seat.held.set(held);
				}
			},
			wl_keyboard::Event::RepeatInfo { rate, delay } => seat.repeat_info.set((rate, delay)),
			_ => {},
		}
	}
}

impl Dispatch<WlTouch, ()> for State {
	fn event(
		state: &mut Self,
		_: &WlTouch,
		event: wl_touch::Event,
		(): &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		let seat = &state.shared.seat;
		match event {
			wl_touch::Event::Down { serial, surface, id, x, y, .. } => {
				#[cfg(feature = "webview")]
				if let Some(at) = web::surface_of(&surface) {
					let Some(win) = state.window(at.window) else {
						return;
					};
					state.wl.seat.serial.set(serial);
					let pos = DVec2 { x, y };
					let web = Some((at.view, at.strip));
					seat.touches.borrow_mut().push(Touch {
						id,
						window: win.id,
						pos,
						primary: false,
						web,
					});
					win.webviews
						.touch(&win, at.view, at.strip, id, TouchPhase::Down, pos);
					return;
				}
				if let Some(win) = state.window_of(&surface) {
					state.wl.seat.serial.set(serial);
					win.touch_down(id, DVec2 { x, y });
				}
			},
			wl_touch::Event::Motion { id, x, y, .. } => {
				let touch = {
					let mut touches = seat.touches.borrow_mut();
					let Some(touch) = touches.iter_mut().find(|t| t.id == id) else {
						return;
					};
					touch.pos = DVec2 { x, y };
					*touch
				};
				if let Some(win) = state.window(touch.window) {
					match touch.web {
						Some((view, strip)) => {
							win.webviews
								.touch(&win, view, strip, id, TouchPhase::Motion, touch.pos);
						},
						None => win.touch_motion(touch),
					}
				}
			},
			wl_touch::Event::Up { id, .. } => {
				let touch = {
					let mut touches = seat.touches.borrow_mut();
					let Some(at) = touches.iter().position(|t| t.id == id) else {
						return;
					};
					touches.remove(at)
				};
				if let Some(win) = state.window(touch.window) {
					match touch.web {
						Some((view, strip)) => {
							win.webviews
								.touch(&win, view, strip, id, TouchPhase::Up, touch.pos);
						},
						None => win.touch_up(touch),
					}
				}
			},
			wl_touch::Event::Cancel => {
				let touches = std::mem::take(&mut *seat.touches.borrow_mut());
				for touch in touches {
					if let Some(win) = state.window(touch.window) {
						match touch.web {
							Some((view, strip)) => {
								win.webviews
									.touch(&win, view, strip, touch.id, TouchPhase::Up, touch.pos);
							},
							None => win.touch_cancel(touch.id),
						}
					}
				}
			},
			_ => {},
		}
	}
}

impl Dispatch<ZwpTextInputV3, ()> for State {
	fn event(
		state: &mut Self,
		input: &ZwpTextInputV3,
		event: zwp_text_input_v3::Event,
		(): &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		let seat = &state.shared.seat;
		match event {
			zwp_text_input_v3::Event::Enter { surface } => {
				// A new focus starts disabled: its first sync enables.
				seat.text_focus.set(None);
				state.wl.seat.ime.take();
				state.wl.seat.clear_native_text_input();
				#[cfg(feature = "webview")]
				state.wl.seat.web_input.set(None);
				if let Some(win) = state.window_of(&surface) {
					seat.text_focus.set(Some(win.id));
					win.sync_text_input();
				}
			},
			zwp_text_input_v3::Event::Leave { .. } => {
				seat.text_focus.set(None);
				state.wl.seat.ime.take();
				state.wl.seat.clear_native_text_input();
				#[cfg(feature = "webview")]
				state.wl.seat.web_input.set(None);
				// The protocol asks for disable once the surface has no input
				// focus. Compositors that keep a text input enabled across
				// leave (Hyprland) only activate the input method when it
				// turns enabled, so without it the next enter's enable
				// changes nothing and fcitx5 never gets the focus back.
				input.disable();
				state.wl.seat.commit_text_input(input);
			},
			zwp_text_input_v3::Event::PreeditString { text, cursor_begin, cursor_end } => {
				state.wl.seat.ime.borrow_mut().preedit =
					text.map(|text| (text, cursor_begin, cursor_end));
			},
			zwp_text_input_v3::Event::CommitString { text } => {
				state.wl.seat.ime.borrow_mut().commit = text;
			},
			#[cfg(feature = "webview")]
			zwp_text_input_v3::Event::DeleteSurroundingText { before_length, after_length } => {
				state.wl.seat.ime.borrow_mut().delete = Some((before_length, after_length));
			},
			zwp_text_input_v3::Event::Done { serial } => {
				let ime = std::mem::take(&mut *state.wl.seat.ime.borrow_mut());
				if let Some(win) = seat.text_focus.get().and_then(|id| state.window(id)) {
					#[cfg(feature = "webview")]
					if win.webviews.keyed() || state.wl.seat.web_input.get().is_some() {
						win.webviews
							.ime_done(&win, state.wl.seat.web_input.get(), ime);
						return;
					}
					if !state.wl.seat.text_state.get().accepts_done(serial) {
						return;
					}
					win.ime_done(ime.preedit, ime.commit);
				}
			},
			_ => {},
		}
	}
}

impl Dispatch<ZwpPointerGesturePinchV1, ()> for State {
	fn event(
		state: &mut Self,
		_: &ZwpPointerGesturePinchV1,
		event: zwp_pointer_gesture_pinch_v1::Event,
		(): &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		let Some(win) = state.pointer_window() else {
			return;
		};
		match event {
			zwp_pointer_gesture_pinch_v1::Event::Begin { .. } => {
				win.pinch(ScrollPhase::Began, 1.0, 0.0);
			},
			zwp_pointer_gesture_pinch_v1::Event::Update { scale, rotation, .. } => {
				let rotation = state.shared.seat.pinch_rotation.get() + rotation;
				win.pinch(ScrollPhase::Changed, scale, rotation);
			},
			zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } => {
				let phase = if cancelled == 0 {
					ScrollPhase::Ended
				} else {
					ScrollPhase::Canceled
				};
				win.pinch(phase, 1.0, 0.0);
			},
			_ => {},
		}
	}
}

impl Dispatch<ZwpRelativePointerV1, ()> for State {
	fn event(
		state: &mut Self,
		_: &ZwpRelativePointerV1,
		event: zwp_relative_pointer_v1::Event,
		(): &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		// Only while locked: otherwise the pointer's own motion counts.
		if state.wl.seat.lock.borrow().is_none() {
			return;
		}
		if let zwp_relative_pointer_v1::Event::RelativeMotion { dx, dy, .. } = event
			&& let Some(win) = state.pointer_window()
		{
			win.pointer_delta(dx, dy);
		}
	}
}

impl Dispatch<ZwpLockedPointerV1, ()> for State {
	fn event(
		state: &mut Self,
		_: &ZwpLockedPointerV1,
		event: zwp_locked_pointer_v1::Event,
		(): &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		// A one-shot lock ends for good (focus moved away).
		if !matches!(event, zwp_locked_pointer_v1::Event::Unlocked) {
			return;
		}
		if let Some(lock) = state.wl.seat.lock.borrow_mut().take() {
			lock.destroy();
		}
		let focused = state.shared.seat.keyboard_focus.get();
		if let Some(win) = state
			.pointer_window()
			.or_else(|| focused.and_then(|id| state.window(id)))
		{
			win.pointer_unlocked();
		}
	}
}

impl Dispatch<ZwpPointerGestureSwipeV1, ()> for State {
	fn event(
		state: &mut Self,
		_: &ZwpPointerGestureSwipeV1,
		event: zwp_pointer_gesture_swipe_v1::Event,
		(): &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		let seat = &state.shared.seat;
		let Some(win) = state.pointer_window() else {
			return;
		};
		match event {
			zwp_pointer_gesture_swipe_v1::Event::Begin { fingers, .. } => {
				seat.swipe_fingers.set(fingers);
				if fingers == 3 {
					win.swipe(ScrollPhase::Began, 0.0, 0.0);
				}
			},
			zwp_pointer_gesture_swipe_v1::Event::Update { dx, dy, .. } => {
				if seat.swipe_fingers.get() == 3 {
					win.swipe(ScrollPhase::Changed, dx, dy);
				}
			},
			zwp_pointer_gesture_swipe_v1::Event::End { cancelled, .. }
				if seat.swipe_fingers.replace(0) == 3 =>
			{
				let phase = if cancelled == 0 {
					ScrollPhase::Ended
				} else {
					ScrollPhase::Canceled
				};
				win.swipe(phase, 0.0, 0.0);
			},
			_ => {},
		}
	}
}

#[cfg(test)]
mod tests {
	use wl_pointer::{Axis, AxisSource};

	use super::{super::Seat, *};

	#[test]
	fn wheel_steps_without_a_source_still_scroll_as_a_wheel() {
		let seat = Seat::default();
		for (steps, value) in [(120, 10.0), (0, 1.0), (-30, -2.5)] {
			let axes = Axes { dy: value, ..Axes::default() };
			seat.axes.set(stepped(axes, Axis::VerticalScroll, steps));
			let frame = seat.take_axes();
			assert!(frame.any && frame.wheel && !frame.finger);
			assert_eq!((frame.steps.1, frame.dy), (steps, value));
		}
		// No step metadata on the next frame: keep precise pixel travel.
		seat
			.axes
			.set(Axes { dy: 1.0, any: true, ..Axes::default() });
		assert!(!seat.take_axes().wheel);
	}

	/// WSLg counts a notch in the frame that completes it: two halves of a
	/// notch are one notch of travel, not one and a half.
	#[test]
	fn whole_notches_without_a_source_do_not_count_their_travel_twice() {
		let seat = Seat::default();
		let travel: f64 = [0, 120]
			.into_iter()
			.map(|steps| {
				let axes = Axes { dy: 5.0, ..Axes::default() };
				seat.axis_discrete.set(true);
				seat.axes.set(stepped(axes, Axis::VerticalScroll, steps));
				let frame = seat.take_axes();
				assert!(frame.wheel);
				assert_eq!(frame.steps, (0, 0));
				frame.dy
			})
			.sum();
		assert!((travel - 10.0).abs() < 1e-9);
	}

	#[test]
	fn explicit_axis_source_wins_in_either_order() {
		let seat = Seat::default();
		for source in [AxisSource::Finger, AxisSource::Continuous] {
			for source_first in [true, false] {
				if source_first {
					seat.axis_source.set(Some(source));
				}
				seat
					.axes
					.set(stepped(Axes::default(), Axis::HorizontalScroll, 120));
				if !source_first {
					seat.axis_source.set(Some(source));
				}
				let frame = seat.take_axes();
				assert!(!frame.wheel);
				assert_eq!(frame.finger, source == AxisSource::Finger);
			}
		}
	}
}
