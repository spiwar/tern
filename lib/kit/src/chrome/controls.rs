//! Window controls an app draws itself ([`WindowControls`]) where the
//! window shows no system ones.
//!
//! On macOS they are traffic lights where the system's sit
//! ([`Controls::Lights`], root class `html.csd-tl`): gray while the window is
//! in the background, the close light dotted while it has unsaved changes
//! ([`WindowControls::sync`]); the green one enters full screen, ⌥-clicked
//! it zooms. Elsewhere minimize, maximize and close sit at the trailing end
//! ([`Controls::Buttons`], `html.csd`). Both mount once under `<body>` in a
//! `div.csd-ctl` (the lights also `.tl-ctl`, each light `.tl`, the buttons
//! `.icon-btn.csd-min`/`.csd-max`/`.csd-close`); the app's sheets place
//! and style them. Moving the window stays with the app's draggable bar
//! (`app-region: drag`).
//!
//! The app asks the host for the decorations it wants and shows the
//! controls for the ones the host reports ([`WindowControls::apply`]);
//! headless shots have no window, so [`WindowControls::force`] shows them
//! regardless.

use std::{cell::Cell, rc::Rc};

use stencil_icons::Icon;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use stencil_platform::{Decorations, Host};
use stencil_ui::{Document, EventKind, NodeId, ui};
use stencil_window::grammar::Grammar;

/// Who draws the window controls (`system|lights|buttons`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub enum Controls {
	/// The system: macOS's traffic lights, a title bar elsewhere.
	#[op("system")]
	System,
	/// The app's traffic lights at the leading end, as macOS has them.
	#[op("lights")]
	Lights,
	/// The app's minimize, maximize and close at the trailing end (Linux,
	/// Windows).
	#[op("buttons")]
	Buttons,
}

impl Controls {
	/// The app's own, in the platform's style.
	pub const OWN: Self = if cfg!(target_os = "macos") {
		Self::Lights
	} else {
		Self::Buttons
	};
}

/// What a control asked the window to do (carried out by
/// [`WindowControls::apply`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
	/// Minimize the window.
	Minimize,
	/// Maximize or restore it (macOS zooms it: the green light ⌥-clicked).
	Maximize,
	/// Enter or leave full screen (the green light).
	FullScreen,
	/// Close it (the app decides).
	Close,
}

/// An app drawing its own window controls: lends them to their click
/// handlers.
pub trait HasWindowControls {
	/// The document's window controls.
	fn window_controls(&mut self) -> &mut WindowControls;
}

/// One document's drawn window controls (see the module docs).
#[derive(Debug, Default)]
pub struct WindowControls {
	/// The minimize, maximize and close buttons, once mounted.
	buttons:  Option<NodeId>,
	/// The maximize button, whose rect Windows' Snap Layouts flyout needs.
	#[cfg_attr(not(windows), allow(dead_code, reason = "Snap Layouts: read on Windows only"))]
	maximize: Option<NodeId>,
	/// The traffic lights, once mounted.
	lights:   Option<NodeId>,
	/// The close light, dotted while the window has unsaved changes.
	close:    Option<NodeId>,
	/// Controls forced regardless of the host ([`WindowControls::force`]).
	forced:   Option<Controls>,
	/// The window is in the background (as last synced).
	blurred:  bool,
	/// The window has unsaved changes (as last synced).
	edited:   bool,
	/// A control was clicked.
	#[cfg_attr(
		not(any(target_os = "macos", target_os = "linux", windows)),
		allow(dead_code, reason = "carried out by `apply` on desktop hosts only")
	)]
	action:   Rc<Cell<Option<Action>>>,
}

impl WindowControls {
	/// Mounts the minimize, maximize and close buttons (once) under `<body>`.
	fn mount_buttons(&mut self, doc: &mut Document) {
		if self.buttons.is_some() {
			return;
		}
		let body = doc.body();
		let minimize = stencil_i18n::tr!("controls.minimize");
		let maximize = stencil_i18n::tr!("controls.maximize");
		let close = stencil_i18n::tr!("controls.close");
		let (mut min_btn, mut max_btn, mut close_btn) =
			(NodeId::default(), NodeId::default(), NodeId::default());
		let root = ui!(retain doc, body =>
			<div class="csd-ctl" role="group" aria-label={stencil_i18n::tr!("controls.window")}>
				<button ref={&mut min_btn} class="icon-btn csd-min" title={minimize.clone()} aria-label={minimize}>
					<i:minus/>
				</button>
				<button ref={&mut max_btn} class="icon-btn csd-max"
					title={maximize.clone()} aria-label={maximize}>
					<i:expand/>
				</button>
				<button ref={&mut close_btn} class="icon-btn csd-close" title={close.clone()} aria-label={close}>
					<i:x/>
				</button>
			</div>
		);
		let bind = |doc: &mut Document, node: NodeId, kind: Action| {
			let action = Rc::clone(&self.action);
			doc.on_event(node, EventKind::Click, move |_, _| action.set(Some(kind)));
		};
		bind(doc, min_btn, Action::Minimize);
		bind(doc, max_btn, Action::Maximize);
		bind(doc, close_btn, Action::Close);
		self.buttons = Some(root);
		self.maximize = Some(max_btn);
	}

	/// Mounts the traffic lights (once) under `<body>`.
	fn mount_lights(&mut self, doc: &mut Document) {
		if self.lights.is_some() {
			return;
		}
		let body = doc.body();
		let close = stencil_i18n::tr!("controls.close");
		let minimize = stencil_i18n::tr!("controls.minimize");
		let full_screen = stencil_i18n::tr!("controls.full_screen");
		let (mut close_btn, mut min_btn, mut zoom_btn) =
			(NodeId::default(), NodeId::default(), NodeId::default());
		let root = ui!(retain doc, body =>
			<div class="csd-ctl tl-ctl" role="group" aria-label={stencil_i18n::tr!("controls.window")}>
				<button ref={&mut close_btn} class="tl tl-close" title={close.clone()} aria-label={close}>
					<i:x/>
				</button>
				<button ref={&mut min_btn} class="tl tl-min" title={minimize.clone()} aria-label={minimize}>
					<i:minus/>
				</button>
				<button ref={&mut zoom_btn} class="tl tl-zoom" title={full_screen.clone()} aria-label={full_screen}>
					<i:full-screen/>
				</button>
			</div>
		);
		let close_action = Rc::clone(&self.action);
		doc.on_event(close_btn, EventKind::Click, move |_, _| close_action.set(Some(Action::Close)));
		let min_action = Rc::clone(&self.action);
		doc.on_event(min_btn, EventKind::Click, move |_, _| min_action.set(Some(Action::Minimize)));
		let zoom_action = Rc::clone(&self.action);
		doc.on_event(zoom_btn, EventKind::Click, move |_, ev| {
			zoom_action.set(Some(if ev.mods.alt {
				Action::Maximize
			} else {
				Action::FullScreen
			}));
		});
		self.lights = Some(root);
		self.close = Some(close_btn);
		self.paint_lights(doc);
	}

	/// Shows `controls`, unless [`WindowControls::force`]d otherwise: mounts
	/// the app's own once and sets the root class their CSS hangs on.
	/// Returns what shows.
	fn show(&mut self, doc: &mut Document, controls: Controls) -> Controls {
		let controls = self.forced.unwrap_or(controls);
		match controls {
			Controls::System => {},
			Controls::Lights => self.mount_lights(doc),
			Controls::Buttons => self.mount_buttons(doc),
		}
		let html = doc.root();
		doc.toggle_class(html, "csd", controls == Controls::Buttons);
		doc.toggle_class(html, "csd-tl", controls == Controls::Lights);
		controls
	}

	/// Shows `controls` from now on regardless of the host (headless shots).
	pub fn force(&mut self, doc: &mut Document, controls: Controls) {
		self.forced = Some(controls);
		self.show(doc, controls);
	}

	/// Keeps the traffic lights in step with the window: gray while it is
	/// in the background (`focused` false), the close light dotted while it
	/// has unsaved changes (`edited`).
	pub fn sync(&mut self, doc: &mut Document, focused: bool, edited: bool) {
		self.blurred = !focused;
		self.edited = edited;
		self.paint_lights(doc);
	}

	/// Writes the last synced window state onto the traffic lights.
	fn paint_lights(&self, doc: &mut Document) {
		let (Some(lights), Some(close)) = (self.lights, self.close) else {
			return;
		};
		doc.toggle_class(lights, "blur", self.blurred);
		doc.toggle_class(close, "edited", self.edited);
	}

	/// Asks `host` for the system's decorations (`system`) or none, so the
	/// app draws its own; the host ignores a repeated request.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	pub fn request(host: &mut Host, system: bool) {
		host.request_decorations(if system {
			Decorations::Server
		} else {
			Decorations::Client
		});
	}

	/// Asks for the decorations `system` picks ([`WindowControls::request`]),
	/// shows the controls for the ones `host` reports, tells Windows where
	/// the maximize button is (Snap Layouts), and carries out a clicked
	/// control. Returns whether close was clicked: closing is the app's
	/// call ([`Host::close`]).
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	pub fn apply(&mut self, doc: &mut Document, host: &mut Host, system: bool) -> bool {
		Self::request(host, system);
		let own = host.decorations() == Decorations::Client;
		let shown = self.show(doc, if own { Controls::OWN } else { Controls::System });
		#[cfg(windows)]
		{
			let rect = self
				.maximize
				.filter(|_| shown == Controls::Buttons)
				.map(|node| doc.rect(node).raw());
			host.set_maximize_rect(rect);
		}
		#[cfg(not(windows))]
		let _ = shown;
		match self.action.take() {
			Some(Action::Minimize) => host.minimize(),
			Some(Action::Maximize) => host.toggle_maximized(),
			Some(Action::FullScreen) => host.toggle_fullscreen(),
			Some(Action::Close) => return true,
			None => {},
		}
		false
	}
}

#[cfg(test)]
mod tests {
	use stencil_ui::{InputEvent, Modifiers, Pointer, PointerButton};

	use super::*;

	#[test]
	fn window_buttons_click_at_the_edge_but_not_across_buttons() {
		let mut doc = Document::new();
		crate::install(&mut doc, &[&crate::testing::GEIST]);
		doc.set_viewport(1920.0, 1080.0, 2.0);
		let mut controls = WindowControls::default();
		controls.force(&mut doc, Controls::Buttons);
		let errors = doc.add_sheet(
			"flush-caption.css",
			"html.csd div.csd-ctl {
				position: fixed; top: 0; right: 0; height: 49px; gap: 0; margin: 0; display: flex;
			}
			html.csd div.csd-ctl > button.icon-btn { width: 46px; height: 49px; border-radius: 0; }",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let mut now = 1000.0;
		doc.update(now);

		let pointer = Pointer::MOUSE;
		let button = PointerButton::Primary;
		let mods = Modifiers::default();
		let mut click = |[x, y]: [f32; 2], [to_x, to_y]: [f32; 2]| {
			doc.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
			now += 16.0;
			doc.update(now);
			if [x, y] != [to_x, to_y] {
				doc.handle_input(InputEvent::PointerMove { x: to_x, y: to_y, pointer, mods });
			}
			doc.handle_input(InputEvent::PointerUp { x: to_x, y: to_y, button, pointer, mods });
			now += 16.0;
			doc.update(now);
			controls.action.take()
		};
		for (point, action) in [
			([1827.5, 0.0], Action::Minimize),
			([1873.5, 0.5], Action::Maximize),
			([1919.5, 0.0], Action::Close),
			([1919.5, 0.5], Action::Close),
			([1919.5, 1.0], Action::Close),
			([1900.0, 24.0], Action::Close),
		] {
			assert_eq!(click(point, point), Some(action), "{point:?}");
		}
		assert_eq!(click([1919.5, 0.0], [1873.5, 0.0]), None);
		assert_eq!(click([1919.5, 0.0], [1919.5, 49.0]), None);
	}
}
