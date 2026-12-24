//! A window's `xdg_toplevel` (or, for a desktop accessory, its layer-shell
//! surface) and what the compositor does for it: configures, scales, frame
//! pacing on frame callbacks, decorations, the client-side frame, blur,
//! moves and resizes, activation, idle inhibition, the input region and the
//! input method's cursor rectangle.
//!
//! An ordinary window has its `xdg_surface` and `xdg_toplevel` only while it
//! shows ([`Xdg`]): they are made as it shows and destroyed as it hides, as
//! GTK does, since a compositor may list every toplevel it was given as a
//! window (GNOME's window switchers do, before any buffer arrives), and
//! minimizing would leave a hidden window there too.
//!
//! [`Level::Status`] windows are `zwlr_layer_surface_v1`s on the overlay
//! layer where the compositor has `zwlr_layer_shell_v1` (KDE, wlroots
//! compositors, Hyprland, COSMIC): above every window (full-screen ones
//! included) on every workspace, anchored at the top-left corner of the
//! output holding their `position`, their margins that position (so
//! `Window::set_frame` moves them, within that output), taking the keyboard
//! only on demand while `Window::make_key` holds, and hidden by unmapping.
//! Elsewhere (GNOME, Weston) they are ordinary toplevels.

use std::{
	cell::{Cell, RefCell},
	ffi::c_void,
	ptr::NonNull,
	rc::Rc,
	sync::Arc,
};

use stencil_thread::CommitGate;
use wayland_client::{
	Connection, Proxy as _,
	protocol::{wl_output::WlOutput, wl_surface::WlSurface},
};
use wayland_protocols::{
	ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
	wp::{
		fractional_scale::v1::client::wp_fractional_scale_v1::WpFractionalScaleV1,
		idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
		pointer_constraints::zv1::client::zwp_pointer_constraints_v1,
		text_input::zv3::client::zwp_text_input_v3::ZwpTextInputV3,
		viewporter::client::wp_viewport::WpViewport,
	},
	xdg::{
		decoration::zv1::client::zxdg_toplevel_decoration_v1::{self, ZxdgToplevelDecorationV1},
		shell::client::{
			xdg_surface::XdgSurface,
			xdg_toplevel::{ResizeEdge, XdgToplevel},
		},
	},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
	zwlr_layer_shell_v1::{self, ZwlrLayerShellV1},
	zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

use super::{
	Conn, NativeInput, TextInputState,
	frame::{self, Frame, Look},
};
use crate::{
	Backdrop, Chrome, Cursor, DRect, DSize, DVec2, Decorations, KeepAwake, Level, Vec2,
	WindowOptions, app_identity,
	linux::{
		GpuSurface,
		window::{Edge, States, Win, outward},
	},
};

/// How long a frame callback may stay outstanding before it counts as lost
/// (a frame that presented nothing on an unmapped surface): hidden windows
/// that want frames get one this often.
const CALLBACK_TIMEOUT: f64 = 1.0;

/// Decodes the `states` array of `xdg_toplevel.configure`.
fn parse_states(raw: &[u8]) -> States {
	let mut states = States::default();
	for chunk in raw.as_chunks::<4>().0 {
		match u32::from_ne_bytes(*chunk) {
			1 => states.maximized = true,
			2 => states.fullscreen = true,
			3 => states.resizing = true,
			4 => states.activated = true,
			5..=8 => states.tiled = true,
			9 => states.suspended = true,
			_ => {},
		}
	}
	states
}

/// The `xdg-decoration` mode that asks for `decorations`.
const fn mode_of(decorations: Decorations) -> zxdg_toplevel_decoration_v1::Mode {
	match decorations {
		Decorations::Server => zxdg_toplevel_decoration_v1::Mode::ServerSide,
		Decorations::Client => zxdg_toplevel_decoration_v1::Mode::ClientSide,
	}
}

/// The `xdg_toplevel` resize edge of `edge`.
const fn resize_edge(edge: Edge) -> ResizeEdge {
	match edge {
		Edge::Top => ResizeEdge::Top,
		Edge::Bottom => ResizeEdge::Bottom,
		Edge::Left => ResizeEdge::Left,
		Edge::Right => ResizeEdge::Right,
		Edge::TopLeft => ResizeEdge::TopLeft,
		Edge::TopRight => ResizeEdge::TopRight,
		Edge::BottomLeft => ResizeEdge::BottomLeft,
		Edge::BottomRight => ResizeEdge::BottomRight,
	}
}

/// What a window's surface is to the compositor.
enum Role {
	/// An ordinary window: a toplevel while it shows.
	Xdg(Xdg),
	/// A desktop accessory on the overlay layer.
	Layer(Layer),
}

/// An ordinary window's toplevel ([`Shell`], while it shows) and what each
/// new one is made with.
struct Xdg {
	/// The role objects while the window shows.
	shell:      RefCell<Option<Shell>>,
	/// The title.
	title:      RefCell<String>,
	/// The minimum size in points.
	min_size:   (i32, i32),
	/// The one size of a window the user cannot resize, in points.
	fixed:      Cell<Option<(i32, i32)>>,
	/// The next toplevel opens maximized (it was as the window hid, or
	/// was asked to be while hidden).
	maximized:  Cell<bool>,
	/// The next toplevel opens in full screen (as `maximized`).
	fullscreen: Cell<bool>,
	/// It negotiates decorations (its chrome is not frameless).
	decorates:  bool,
}

/// A shown window's `xdg_surface`, its `xdg_toplevel` and their decoration
/// negotiation.
struct Shell {
	/// The `xdg_surface` role.
	surface:    XdgSurface,
	/// Its toplevel.
	toplevel:   XdgToplevel,
	/// Decoration negotiation (`None` for frameless chrome and compositors
	/// without `xdg-decoration`).
	decoration: Option<ZxdgToplevelDecorationV1>,
}

impl Xdg {
	/// What an ordinary window with `options` makes its toplevels with.
	fn new(options: &WindowOptions) -> Self {
		let points = |v: f32| f64::from(v).round().max(0.0) as i32;
		Self {
			shell:      RefCell::new(None),
			title:      RefCell::new(options.title.clone()),
			min_size:   (points(options.min_size.w), points(options.min_size.h)),
			fixed:      Cell::new(
				(!options.resizable).then(|| (points(options.size.w), points(options.size.h))),
			),
			maximized:  Cell::new(false),
			fullscreen: Cell::new(false),
			decorates:  !options.chrome.is_frameless(),
		}
	}

	/// Gives `surface` (of window `id`) a toplevel unless it has one, with
	/// the title, app id, icon, size limits, states and decorations
	/// `asked`, sent with the commit that maps it.
	fn make(&self, wl: &Conn, surface: &WlSurface, id: u64, asked: Decorations) {
		let mut shell = self.shell.borrow_mut();
		if shell.is_some() {
			return;
		}
		let globals = &wl.globals;
		let xdg = globals.wm_base.get_xdg_surface(surface, &wl.qh, id);
		let toplevel = xdg.get_toplevel(&wl.qh, id);
		toplevel.set_title(self.title.borrow().clone());
		toplevel.set_app_id(app_identity().id.clone());
		if let (Some(manager), Some(icon)) = (&globals.icons, wl.toplevel_icon()) {
			manager.set_icon(&toplevel, Some(icon));
		}
		match self.fixed.get() {
			Some((width, height)) => {
				toplevel.set_min_size(width, height);
				toplevel.set_max_size(width, height);
			},
			None => toplevel.set_min_size(self.min_size.0, self.min_size.1),
		}
		if self.maximized.get() {
			toplevel.set_maximized();
		}
		if self.fullscreen.get() {
			toplevel.set_fullscreen(None);
		}
		// System and integrated chrome ask for server-side decorations,
		// client chrome for client-side ones; the compositor decides (sway
		// keeps tiled windows server-side).
		let decoration = globals
			.decorations
			.as_ref()
			.filter(|_| self.decorates)
			.map(|manager| {
				let decoration = manager.get_toplevel_decoration(&toplevel, &wl.qh, id);
				decoration.set_mode(mode_of(asked));
				decoration
			});
		*shell = Some(Shell { surface: xdg, toplevel, decoration });
	}

	/// Destroys the toplevel, if any (its decoration negotiation first, as
	/// `xdg-decoration` asks).
	fn destroy(&self) {
		if let Some(shell) = self.shell.borrow_mut().take() {
			if let Some(decoration) = shell.decoration {
				decoration.destroy();
			}
			shell.toplevel.destroy();
			shell.surface.destroy();
		}
	}

	/// The toplevel while the window shows.
	fn toplevel(&self) -> Option<XdgToplevel> {
		self
			.shell
			.borrow()
			.as_ref()
			.map(|shell| shell.toplevel.clone())
	}
}

/// The layer [`Layer`] surfaces are on: above every window, full-screen ones
/// included.
const LAYER: zwlr_layer_shell_v1::Layer = zwlr_layer_shell_v1::Layer::Overlay;

/// A layer-shell surface on the overlay layer, anchored at the top-left
/// corner of its output and placed by its margins from there.
struct Layer {
	/// The layer surface.
	role:     ZwlrLayerSurfaceV1,
	/// The top-left corner of its output in the compositor's space
	/// (points), which the margins count from.
	origin:   DVec2,
	/// Where its top-left corner is asked to be (compositor space, points).
	position: Cell<DVec2>,
	/// Its size in points.
	size:     Cell<(u32, u32)>,
	/// It takes the keyboard ([`Toplevel::make_key`]).
	keyboard: Cell<bool>,
}

impl Layer {
	/// A layer surface for `surface` with `options`, on the output holding
	/// `options.position` (centered on the first output without one).
	fn new(
		wl: &Conn,
		shell: &ZwlrLayerShellV1,
		surface: &WlSurface,
		id: u64,
		options: &WindowOptions,
	) -> Self {
		let screens: Vec<DRect> = wl.screens();
		let wanted = options.size.as_dsize();
		let position = options.position.map(Vec2::as_dvec2);
		let at = output_at(&screens, position);
		let output = at.and_then(|i| wl.outputs.borrow().get(i).map(|o| o.proxy.clone()));
		let screen = at.map_or_default(|i| screens[i]);
		let origin = screen.origin();
		let points = |v: f64| v.round().max(1.0) as u32;
		let size = (points(wanted.w), points(wanted.h));
		let position = position.unwrap_or_else(|| {
			screen.origin() + DVec2::from((screen.size() - wanted) / 2.0).max(DVec2::ZERO)
		});
		let role = shell.get_layer_surface(
			surface,
			output.as_ref(),
			LAYER,
			app_identity().id.clone(),
			&wl.qh,
			id,
		);
		tracing::debug!(id, ?position, ?origin, "layer surface created");
		Self {
			role,
			origin,
			position: Cell::new(position),
			size: Cell::new(size),
			keyboard: Cell::new(false),
		}
	}

	/// Sends the whole surface state (applied with the next commit) before
	/// the commit that maps it: the layer, the anchor, the size, the margins
	/// that put it at its position, no exclusive zone (other surfaces' zones
	/// do not shift it), and its keyboard interactivity. A surface unmapped
	/// returns to its state before the first commit, so remapping sends it
	/// again; the layer too (from version 2), as compositors on Smithay
	/// before October 2026 (niri) reset it to the background on unmap.
	fn arm(&self) {
		let role = &self.role;
		let armed = Armed::new(
			role.version(),
			self.size.get(),
			margins(self.origin, self.position.get()),
			self.keyboard.get(),
		);
		if let Some(layer) = armed.layer {
			role.set_layer(layer);
		}
		role.set_anchor(armed.anchor);
		role.set_exclusive_zone(armed.exclusive_zone);
		role.set_size(armed.size.0, armed.size.1);
		role.set_margin(armed.margins.0, 0, 0, armed.margins.1);
		role.set_keyboard_interactivity(armed.keyboard);
	}

	/// Sends the margins that put the surface at its position.
	fn place(&self) {
		let (top, left) = margins(self.origin, self.position.get());
		self.role.set_margin(top, 0, 0, left);
	}

	/// How the surface takes the keyboard now ([`interactivity`]).
	fn interactivity(&self) -> KeyboardInteractivity {
		interactivity(self.keyboard.get(), self.role.version())
	}
}

/// The state [`Layer::arm`] sends a layer surface of a given protocol
/// version before the commit that maps it.
#[derive(Debug, PartialEq, Eq)]
struct Armed {
	/// The layer (`None` before version 2, which cannot change it: the one
	/// it was made on stays).
	layer:          Option<zwlr_layer_shell_v1::Layer>,
	/// The edges it is anchored to.
	anchor:         Anchor,
	/// Its exclusive zone.
	exclusive_zone: i32,
	/// Its size in points.
	size:           (u32, u32),
	/// Its top and left margins.
	margins:        (i32, i32),
	/// How it takes the keyboard.
	keyboard:       KeyboardInteractivity,
}

impl Armed {
	/// The state of a `version` surface of `size` at `margins`, taking the
	/// keyboard while `keyboard`.
	fn new(version: u32, size: (u32, u32), margins: (i32, i32), keyboard: bool) -> Self {
		Self {
			layer: (version >= 2).then_some(LAYER),
			anchor: Anchor::Top | Anchor::Left,
			exclusive_zone: -1,
			size,
			margins,
			keyboard: interactivity(keyboard, version),
		}
	}
}

/// How a `version` layer surface takes the keyboard: on demand (exclusively
/// before version 4, which lacks on-demand) while it is key (`keyboard`),
/// else never.
const fn interactivity(keyboard: bool, version: u32) -> KeyboardInteractivity {
	if !keyboard {
		KeyboardInteractivity::None
	} else if version >= 4 {
		KeyboardInteractivity::OnDemand
	} else {
		KeyboardInteractivity::Exclusive
	}
}

/// The top and left margins that put a surface anchored at `origin` (the
/// top-left corner of its output) at `position`.
fn margins(origin: DVec2, position: DVec2) -> (i32, i32) {
	((position.y - origin.y).round() as i32, (position.x - origin.x).round() as i32)
}

/// The index of the screen among `screens` holding `at`, else of the first
/// one (`None` without screens).
fn output_at(screens: &[DRect], at: Option<DVec2>) -> Option<usize> {
	at.and_then(|at| screens.iter().position(|s| s.contains(at)))
		.or_else(|| (!screens.is_empty()).then_some(0))
}

/// The only Wayland objects shared with the driver thread. Both are
/// thread-safe; event dispatch and the window itself stay on the UI thread.
/// Keeping this in the gate pins the proxy even for a swapchain image that
/// outlives the app's GPU surface, or an EGL surface still current at close.
struct SurfaceOwner {
	surface:    WlSurface,
	connection: Connection,
}

impl SurfaceOwner {
	fn commit(&self) {
		self.surface.commit();
		// The UI loop may already be asleep waiting for this callback.
		super::alive(self.connection.flush());
	}
}

impl Drop for SurfaceOwner {
	fn drop(&mut self) {
		self.surface.destroy();
		super::alive(self.connection.flush());
	}
}

/// A window's toplevel and the compositor's state for it.
pub struct Toplevel {
	/// The connection.
	pub wl:      Rc<Conn>,
	/// The surface the GPU presents to.
	pub surface: WlSurface,
	/// The owner of the proxy and the handoff between UI and WSI commits.
	commits:     Arc<CommitGate>,
	/// Its role: a toplevel or a layer surface.
	role:        Role,
	/// The surface's first commit went out (it is shown or about to be)
	/// and it was not unmapped since.
	mapped:      Cell<bool>,
	/// Its input region's rectangles (surface points; `None`: the whole
	/// surface).
	input:       RefCell<Option<Vec<[i32; 4]>>>,
	/// The decorations last asked of the compositor.
	asked:       Cell<Decorations>,
	/// `Host::request_decorations` changes what is asked
	/// ([`Chrome::is_switchable`]).
	switchable:  bool,
	/// The compositor draws the title bar and borders.
	decorated:   Cell<bool>,
	/// The shadow and outer resize handles while decorations are the
	/// client's (`None` for [`Chrome::None`] windows and without
	/// subsurfaces or shared memory).
	frame:       Option<Frame>,
	/// The frame strip the pointer is over (`None`: the content).
	strip:       Cell<Option<usize>>,
	/// Background blur behind a window with a material.
	effect:      Option<ExtBackgroundEffectSurfaceV1>,
	/// What the window shows behind its content.
	backdrop:    Cell<Backdrop>,
	/// The blur region last sent (`None`: none).
	blurred:     RefCell<Option<Vec<[i32; 4]>>>,
	/// The window geometry last set.
	geometry:    Cell<Option<(i32, i32)>>,
	/// Fractional scale notifications.
	fractional:  Option<WpFractionalScaleV1>,
	/// Buffer-to-surface scaling (with `fractional`).
	viewport:    Option<WpViewport>,
	/// The toplevel configure waiting for its `xdg_surface.configure`.
	pending:     Cell<(i32, i32, States)>,
	/// Compositor's recommended bounds in points for a floating window.
	bounds:      Cell<Option<DSize>>,
	/// The serial of the latest `xdg_surface.configure`, acknowledged and
	/// applied once the events read with it are dispatched.
	unacked:     Cell<Option<u32>>,
	/// The compositor's fractional scale, as applied.
	fraction:    Cell<Option<f64>>,
	/// A fractional scale that arrived, until [`Toplevel::apply_configure`]
	/// applies it: frames drawn meanwhile keep the size and scale they had.
	next_scale:  Cell<Option<f64>>,
	/// The compositor's preferred integer scale (`wl_surface` v6).
	preferred:   Cell<Option<i32>>,
	/// Outputs the surface is on.
	outputs:     RefCell<Vec<WlOutput>>,
	/// Frame callbacks in flight. While the driver holds up their commit
	/// a timer takes over, without asking for more callbacks.
	callbacks:   Cell<u32>,
	/// Geometry that can be flushed after the driver has already presented.
	web_commit:  Cell<bool>,
	/// Start of the last frame that could draw. A request made before
	/// the first buffer can be reused but cannot pace the next frame.
	requested:   Cell<Option<f64>>,
	/// Keeps the screen awake.
	inhibitor:   RefCell<Option<ZwpIdleInhibitorV1>>,
}

#[expect(
	clippy::unused_self,
	reason = "the window core calls both servers' parts with the same signatures"
)]
impl Toplevel {
	/// The toplevel (or, for a [`Level::Status`] window on a compositor
	/// with the layer shell, the overlay layer surface) of window `id` with
	/// `options`; the compositor's first configure follows once it is
	/// shown (at once unless `options.visible` is off; a hidden ordinary
	/// window gets its toplevel only then).
	pub fn new(wl: &Rc<Conn>, id: u64, options: &WindowOptions) -> Self {
		let qh = &wl.qh;
		let globals = &wl.globals;
		let surface = globals.compositor.create_surface(qh, id);
		let shell = globals
			.layer_shell
			.as_ref()
			.filter(|_| options.level == Level::Status);
		let role = if let Some(shell) = shell {
			Role::Layer(Layer::new(wl, shell, &surface, id, options))
		} else {
			Role::Xdg(Xdg::new(options))
		};
		// System and integrated chrome ask for server-side decorations, client
		// chrome for client-side ones (`Host::request_decorations` changes it
		// later).
		let asked = if matches!(options.chrome, Chrome::System | Chrome::Integrated) {
			Decorations::Server
		} else {
			Decorations::Client
		};
		let frame = match &role {
			Role::Xdg(xdg) if xdg.decorates => Frame::new(wl, &surface, id),
			_ => None,
		};
		let effect = options
			.material
			.and(globals.background_effect.as_ref())
			.map(|manager| manager.get_background_effect(&surface, qh, ()));
		let (fractional, viewport) = match (&globals.fractional, &globals.viewporter) {
			(Some(fractional), Some(viewporter)) => (
				Some(fractional.get_fractional_scale(&surface, qh, id)),
				Some(viewporter.get_viewport(&surface, qh, ())),
			),
			_ => (None, None),
		};
		let input = options.click_through.then(Vec::new);
		if input.is_some() {
			let empty = globals.compositor.create_region(qh, ());
			surface.set_input_region(Some(&empty));
			empty.destroy();
		}
		if options.visible {
			match &role {
				Role::Xdg(xdg) => xdg.make(wl, &surface, id, asked),
				Role::Layer(layer) => layer.arm(),
			}
			surface.commit();
		}
		// No WSI user can exist until the surface is handed out below. Its
		// first buffer must wait for the compositor's initial configure.
		let owner = SurfaceOwner { surface: surface.clone(), connection: wl.connection.clone() };
		Self {
			wl: Rc::clone(wl),
			surface,
			commits: Arc::new(CommitGate::new(move || owner.commit())),
			role,
			mapped: Cell::new(options.visible),
			input: RefCell::new(input),
			asked: Cell::new(asked),
			switchable: options.chrome.is_switchable(),
			decorated: Cell::new(false),
			frame,
			strip: Cell::new(None),
			effect,
			backdrop: Cell::new(Backdrop::Material),
			blurred: RefCell::new(None),
			geometry: Cell::new(None),
			bounds: Cell::new(None),
			fractional,
			viewport,
			pending: Cell::new((0, 0, States::default())),
			unacked: Cell::new(None),
			fraction: Cell::new(None),
			next_scale: Cell::new(None),
			preferred: Cell::new(None),
			outputs: RefCell::new(Vec::new()),
			callbacks: Cell::new(0),
			web_commit: Cell::new(false),
			requested: Cell::new(None),
			inhibitor: RefCell::new(None),
		}
	}

	/// The window's `wl_surface` on the connection, for the GPU.
	pub fn gpu_surface(&self) -> GpuSurface {
		GpuSurface::Wayland {
			display: NonNull::new(self.wl.connection.backend().display_ptr().cast::<c_void>())
				.expect("the host's connection has a display"),
			surface: NonNull::new(self.surface.id().as_ptr().cast::<c_void>())
				.expect("an open window's surface is alive"),
			commits: Arc::clone(&self.commits),
		}
	}

	/// Destroys the role after the app dropped its GPU surface. A close
	/// can be delivered inside a frame; its `end_frame` must not commit.
	pub fn destroy(&self) {
		self.mapped.set(false);
		self.commits.suspend();
		self.unacked.set(None);
		if let Some(inhibitor) = self.inhibitor.borrow_mut().take() {
			inhibitor.destroy();
		}
		if let Some(viewport) = &self.viewport {
			viewport.destroy();
		}
		if let Some(fractional) = &self.fractional {
			fractional.destroy();
		}
		if let Some(effect) = &self.effect {
			effect.destroy();
		}
		if let Some(frame) = &self.frame {
			frame.destroy();
		}
		match &self.role {
			Role::Xdg(xdg) => xdg.destroy(),
			Role::Layer(layer) => layer.role.destroy(),
		}
		// SurfaceOwner destroys the wl_surface after the last native user.
	}

	/// The `xdg_toplevel` of an ordinary window while it shows (`None`: a
	/// hidden window or a layer surface).
	fn xdg(&self) -> Option<XdgToplevel> {
		match &self.role {
			Role::Xdg(xdg) => xdg.toplevel(),
			Role::Layer(_) => None,
		}
	}

	/// Commits the surface's pending state, unless it is not shown: its
	/// first commit (or the one remapping it) is [`show`](Self::show)'s.
	fn commit_shown(&self) {
		if self.mapped.get() {
			// Never split the driver's attach / explicit sync points / commit.
			// A busy driver commits again on return rather than blocking input.
			self.commits.commit(|| self.surface.commit());
		}
	}

	// --------------------------------------------------------- configure

	/// `xdg_toplevel.configure`: remembered until the surface's configure.
	pub fn toplevel_configure(&self, width: i32, height: i32, states: &[u8]) {
		self.pending.set((width, height, parse_states(states)));
	}

	/// `xdg_toplevel.configure_bounds`: the compositor's available size.
	pub fn configure_bounds(&self, width: i32, height: i32) {
		self
			.bounds
			.set((width > 0 && height > 0).then(|| DSize::new(f64::from(width), f64::from(height))));
	}

	/// The compositor's recommended bounds, when it advertised them.
	pub const fn bounds(&self) -> Option<DSize> {
		self.bounds.get()
	}

	/// `xdg_surface.configure`: waits for [`Self::apply_configure`].
	pub fn surface_configure(&self, serial: u32) {
		self.unacked.set(Some(serial));
	}

	/// `zwlr_layer_surface_v1.configure`: the size (0: the surface's own)
	/// waits for [`Self::apply_configure`]. Layer surfaces have no states.
	pub fn layer_configure(&self, serial: u32, width: u32, height: u32) {
		let side = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
		self
			.pending
			.set((side(width), side(height), States::default()));
		self.unacked.set(Some(serial));
	}

	/// Acknowledges and applies `win`'s latest configure, if one arrived
	/// since the last call, else a new fractional scale. The loop calls it
	/// once the events read together are dispatched: of the configures an
	/// interactive resize streams in meanwhile, only the latest is rendered
	/// (xdg-shell lets a client skip to it), so the window keeps up with the
	/// pointer instead of rendering each intermediate size in turn; and a
	/// scale change that comes with a configure (`KWin` sends both) renders
	/// once, at the configure's size on the new scale's grid.
	pub fn apply_configure(&self, win: &Win) {
		let rescaled = self
			.next_scale
			.take()
			.is_some_and(|scale| self.fraction.replace(Some(scale)) != Some(scale));
		if let Some(serial) = self.unacked.take() {
			match &self.role {
				Role::Xdg(xdg) => {
					if let Some(shell) = &*xdg.shell.borrow() {
						shell.surface.ack_configure(serial);
					}
				},
				Role::Layer(layer) => layer.role.ack_configure(serial),
			}
			if !self.mapped.get() {
				return;
			}
			// `configure` can draw synchronously. Only the acknowledged role
			// may receive a buffer; queued work for the old one stays invalid.
			self.commits.resume();
			self.commits.request_frame_commit();
			let (width, height, states) = self.pending.get();
			let size =
				(width > 0 && height > 0).then(|| DSize { w: f64::from(width), h: f64::from(height) });
			win.configure(size, states);
		} else if rescaled {
			win.rescaled();
		}
	}

	/// Never: a configure's size is a suggestion (unless its states
	/// constrain it) and the buffers the window presents set its size.
	pub const fn sizes_window(&self) -> bool {
		false
	}

	/// The size (points) a floating window takes for `size`: on a fractional
	/// scale, a resizable toplevel's is one whose device size is whole pixels
	/// ([`on_grid`]). A half-pixel size has no exact place on screen:
	/// `KWin` draws it one way when it composites the window and another
	/// when it shows it on a hardware plane, which it does while the window
	/// redraws at 20 fps or more, so the window shifted by a pixel each time
	/// an animation started or ended. Layer surfaces and fixed-size windows
	/// keep the size they ask for.
	pub fn floating_size(&self, win: &Win, size: DSize) -> DSize {
		match (&self.role, self.fraction.get(), &self.viewport) {
			(Role::Xdg(_), Some(scale), Some(_)) if win.resizable => {
				on_grid(size, scale, win.min_size)
			},
			_ => size,
		}
	}

	/// Whether the window shows its client-side frame: decorations are the
	/// client's, the chrome is not [`Chrome::None`], and the window floats
	/// (not maximized, full screen or tiled).
	const fn framed(&self, win: &Win) -> bool {
		let states = win.states.get();
		self.frame.is_some()
			&& !self.decorated.get()
			&& !states.maximized
			&& !states.fullscreen
			&& !states.tiled
	}

	/// The corner radius of the window in points: [`frame::RADIUS`] while
	/// [`framed`](Self::framed), else 0 (square).
	pub const fn radius(&self, win: &Win) -> f64 {
		if self.framed(win) { frame::RADIUS } else { 0.0 }
	}

	/// Brings the window geometry (the content, without the shadow), the
	/// client-side frame and the blur region in line with the size, scale
	/// and states. Returns whether anything changed; the changes apply with
	/// the surface's next commit.
	pub fn sync(&self, win: &Win) -> bool {
		let size = win.size.get();
		let (width, height) = (size.w.round() as i32, size.h.round() as i32);
		if width <= 0 || height <= 0 {
			return false;
		}
		let resized = self.geometry.replace(Some((width, height))) != Some((width, height));
		if resized
			&& let Role::Xdg(xdg) = &self.role
			&& let Some(shell) = &*xdg.shell.borrow()
		{
			shell.surface.set_window_geometry(0, 0, width, height);
		}
		let mut changed = resized;
		if let Some(frame) = &self.frame {
			let look = self.framed(win).then(|| Look {
				size:      (width, height),
				scale:     self.scale(win),
				active:    win.states.get().activated,
				resizable: win.resizable,
			});
			changed |= frame.sync(&self.wl, look);
		}
		if changed {
			self.commits.request_frame_commit();
		}
		self.sync_blur(win) || changed
	}

	/// Sends the blur region the backdrop asks for when it changed: the
	/// window (its rounded corners carved out) unless the backdrop is
	/// `Blur(0)`. Nothing without the background-effect object or the
	/// compositor's blur capability. Returns whether a request went out.
	fn sync_blur(&self, win: &Win) -> bool {
		let Some(effect) = &self.effect else {
			return false;
		};
		if !self.wl.blur.get() || !win.is_configured() {
			return false;
		}
		let size = win.size.get();
		let slices = self.backdrop.get().blurs().then(|| {
			frame::rounded_slices(
				size.w.round() as i32,
				size.h.round() as i32,
				self.radius(win).round() as i32,
			)
		});
		let mut blurred = self.blurred.borrow_mut();
		if *blurred == slices {
			return false;
		}
		match &slices {
			Some(slices) => {
				let region = self.wl.globals.compositor.create_region(&self.wl.qh, ());
				for &[x, y, width, height] in slices {
					region.add(x, y, width, height);
				}
				effect.set_blur_region(Some(&region));
				region.destroy();
			},
			None => effect.set_blur_region(None),
		}
		*blurred = slices;
		self.commits.request_frame_commit();
		true
	}

	/// Sets what the window shows behind its content: blur for
	/// [`Backdrop::Material`] and `Blur(r > 0)`, none for `Blur(0)` and
	/// `Opaque`.
	/// Returns whether a frame must carry the change.
	pub fn set_backdrop(&self, win: &Win, backdrop: Backdrop) -> bool {
		self.backdrop.set(backdrop);
		self.sync_blur(win)
	}

	/// The compositor's blur capability came or went: the region is sent
	/// afresh (the compositor forgets it while it cannot blur). Returns
	/// whether a frame must carry it.
	pub fn blur_changed(&self, win: &Win) -> bool {
		self.blurred.replace(None);
		self.sync_blur(win)
	}

	/// Asks the compositor for `decorations` unless they were the last
	/// asked for (a hidden window asks as it next shows); its choice
	/// arrives as a decoration configure ([`Self::set_decorated`]).
	/// [`Chrome::System`] windows keep asking for server-side ones.
	pub fn request_decorations(&self, win: &Win, decorations: Decorations) {
		if !self.switchable || self.asked.replace(decorations) == decorations {
			return;
		}
		if let Role::Xdg(xdg) = &self.role
			&& let Some(decoration) = xdg
				.shell
				.borrow()
				.as_ref()
				.and_then(|shell| shell.decoration.as_ref())
		{
			tracing::debug!(id = win.id, ?decorations, "decorations requested");
			decoration.set_mode(mode_of(decorations));
		}
	}

	/// The compositor chose server-side (`true`) or client-side decorations.
	pub fn set_decorated(&self, win: &Win, mode: zxdg_toplevel_decoration_v1::Mode) {
		let server_side = mode == zxdg_toplevel_decoration_v1::Mode::ServerSide;
		if self.decorated.get() != server_side {
			tracing::debug!(id = win.id, server_side, "decoration mode changed");
		}
		self.decorated.set(server_side);
	}

	/// The compositor draws the title bar and borders.
	pub const fn decorated(&self) -> bool {
		self.decorated.get()
	}

	// ------------------------------------------------------------ scale

	/// The compositor's fractional scale (`wp_fractional_scale_v1`): applied
	/// by [`Self::apply_configure`].
	pub fn set_fraction(&self, win: &Win, scale: f64) {
		tracing::debug!(id = win.id, scale, "scale changed");
		self.next_scale.set(Some(scale));
	}

	/// The compositor's preferred integer scale (`wl_surface` v6).
	pub fn set_preferred_scale(&self, win: &Win, scale: i32) {
		if self.preferred.replace(Some(scale)) != Some(scale) {
			tracing::debug!(id = win.id, scale, "scale changed");
			win.notify_resize();
		}
	}

	/// The surface entered (`true`) or left an output.
	pub fn output(&self, win: &Win, output: &WlOutput, entered: bool) {
		{
			let mut outputs = self.outputs.borrow_mut();
			outputs.retain(|o| o != output);
			if entered {
				outputs.push(output.clone());
			}
		}
		win.notify_resize();
	}

	/// The integer buffer scale: the compositor's preference, else the
	/// largest of the outputs the surface is on.
	fn integer_scale(&self) -> i32 {
		self.preferred.get().unwrap_or_else(|| {
			let outputs = self.outputs.borrow();
			self
				.wl
				.outputs
				.borrow()
				.iter()
				.filter(|o| outputs.contains(&o.proxy))
				.map(|o| o.scale)
				.max()
				.unwrap_or(1)
		})
	}

	/// Device pixels per point.
	pub fn scale(&self, _win: &Win) -> f64 {
		match (self.fraction.get(), &self.viewport) {
			(Some(fraction), Some(_)) => fraction,
			_ => f64::from(self.integer_scale().max(1)),
		}
	}

	/// The app is told `size` at `scale`: the buffer it presents next maps
	/// onto the surface at that size.
	pub fn resized(&self, _win: &Win, size: DSize, scale: f64) {
		match &self.viewport {
			Some(viewport) => {
				viewport.set_destination(size.w.round() as i32, size.h.round() as i32);
			},
			None => self.surface.set_buffer_scale(scale as i32),
		}
		self.commits.request_frame_commit();
	}

	/// Asks for a content size of `size` points and, with `at`, the
	/// content's top-left corner (compositor space, points): a layer surface
	/// asks the compositor for both in one commit (its configure follows;
	/// it moves through its margins, within the output it opened on); a
	/// toplevel cannot be placed and takes the size of the buffers it
	/// presents, and one the user cannot resize moves its size limits along.
	pub fn request_geometry(&self, win: &Win, at: Option<DVec2>, size: Option<DSize>) {
		match &self.role {
			Role::Layer(layer) => {
				let moved = at.is_some_and(|at| layer.position.replace(at) != at);
				if moved {
					layer.place();
				}
				let points = |v: f64| v.round().max(1.0) as u32;
				let size = size.map(|size| (points(size.w), points(size.h)));
				let resized = size.is_some_and(|size| layer.size.replace(size) != size);
				if let Some((width, height)) = size.filter(|_| resized) {
					layer.role.set_size(width, height);
				}
				if moved || resized {
					self.commit_shown();
				}
			},
			Role::Xdg(xdg) if !win.resizable => {
				if let Some(size) = size {
					let (width, height) = (size.w.round() as i32, size.h.round() as i32);
					xdg.fixed.set(Some((width, height)));
					if let Some(toplevel) = xdg.toplevel() {
						toplevel.set_min_size(width, height);
						toplevel.set_max_size(width, height);
						self.commits.request_frame_commit();
					}
				}
			},
			Role::Xdg(_) => {},
		}
	}

	// ------------------------------------------------------------ frames

	/// When a wanted frame may run. A callback still waiting for a busy
	/// driver to commit is not evidence the compositor covered the window:
	/// tick at the display's pace instead of waiting a second for it.
	pub fn frame_due(&self, limit: Option<f64>) -> f64 {
		let Some(start) = self.requested.get() else {
			return 0.0;
		};
		let due = if self.callbacks.get() == 0 {
			0.0
		} else if self.commits.pending() {
			start + self.wl.refresh_period(&self.outputs.borrow())
		} else {
			start + CALLBACK_TIMEOUT
		};
		due.max(self.limit_due(start, limit))
	}

	/// Whether the callback (or its substitute clock) and cap allow a frame.
	pub fn frame_ready(&self, now: f64, limit: Option<f64>) -> bool {
		if self.callbacks.get() > 0
			&& self
				.requested
				.get()
				.is_some_and(|start| now >= start + CALLBACK_TIMEOUT)
			&& !self.commits.pending()
		{
			self.callbacks.set(0);
		}
		now >= self.frame_due(limit)
	}

	fn limit_due(&self, start: f64, limit: Option<f64>) -> f64 {
		if limit.is_none() {
			return 0.0;
		}
		let period = self.wl.refresh_period(&self.outputs.borrow());
		let n = crate::refreshes_per_frame(period.recip(), limit);
		if n == 1 {
			0.0
		} else {
			start + (f64::from(n) - 0.5) * period
		}
	}

	/// A frame starts at `start`. Reuse the outstanding request on a timer
	/// tick: the driver will arm it even if the app never draws again.
	/// Returns the display's refresh period.
	pub fn begin_frame(&self, win: &Win, start: f64) -> f64 {
		if self.callbacks.get() == 0 || (self.requested.get().is_some() && !self.commits.pending()) {
			let _ = self.surface.frame(&self.wl.qh, win.id);
			self.commits.request_frame_commit();
			self.callbacks.update(|n| n + 1);
		}
		self.requested.set(Some(start));
		self.wl.refresh_period(&self.outputs.borrow())
	}

	/// A configure ran before GPU setup finished. The compositor won't
	/// send the callback until the first buffer maps the surface.
	pub fn frame_held(&self) {
		self.requested.set(None);
	}

	/// Web view changes can wait until the flush just before `end_frame`.
	#[cfg(feature = "webview")]
	pub fn web_commit_needed(&self) {
		self.web_commit.set(true);
	}

	/// Only a commit after the geometry was flushed can carry it.
	pub fn web_flushed(&self) {
		if self.web_commit.take() {
			self.commits.request_frame_commit();
		}
	}

	/// Don't follow a buffer that already armed the callback with a second,
	/// bufferless commit. Late changes and skipped draws still need one.
	pub fn end_frame(&self) {
		self.web_flushed();
		if self.mapped.get() {
			self.commits.end_frame(|| self.surface.commit());
		}
	}

	/// A frame callback arrived: the compositor is ready for the next frame.
	pub fn frame_done(&self) {
		self.callbacks.update(|n| n.saturating_sub(1));
	}

	// ------------------------------------------------------------ window

	/// Sets the title (layer surfaces have none).
	pub fn set_title(&self, title: &str) {
		if let Role::Xdg(xdg) = &self.role {
			title.clone_into(&mut xdg.title.borrow_mut());
			if let Some(toplevel) = xdg.toplevel() {
				toplevel.set_title(title.to_owned());
			}
		}
	}

	/// Asks the compositor to minimize the window (layer surfaces cannot).
	pub fn minimize(&self) {
		if let Some(toplevel) = self.xdg() {
			toplevel.set_minimized();
		}
	}

	/// Enters (`true`) or leaves full screen (not layer surfaces; a hidden
	/// window shows so).
	pub fn set_fullscreen(&self, on: bool) {
		let Role::Xdg(xdg) = &self.role else {
			return;
		};
		match xdg.toplevel() {
			Some(toplevel) if on => toplevel.set_fullscreen(None),
			Some(toplevel) => toplevel.unset_fullscreen(),
			None => xdg.fullscreen.set(on),
		}
	}

	/// Maximizes (`true`) or restores the window (not layer surfaces; a
	/// hidden window shows so).
	pub fn set_maximized(&self, on: bool) {
		let Role::Xdg(xdg) = &self.role else {
			return;
		};
		match xdg.toplevel() {
			Some(toplevel) if on => toplevel.set_maximized(),
			Some(toplevel) => toplevel.unset_maximized(),
			None => xdg.maximized.set(on),
		}
	}

	/// Shows a hidden window: an ordinary one gets its toplevel (maximized
	/// or in full screen again if it was as it hid), a layer surface its
	/// state, then the commit that maps it, which the compositor answers
	/// with a configure that starts its frames. `activate` also asks to
	/// raise and focus a toplevel.
	pub fn show(&self, win: &Win, activate: bool) {
		if !self.mapped.replace(true) {
			// Still suspended until this role's configure is acknowledged.
			match &self.role {
				Role::Xdg(xdg) => xdg.make(&self.wl, &self.surface, win.id, self.asked.get()),
				Role::Layer(layer) => layer.arm(),
			}
			self.surface.commit();
		}
		if activate && matches!(self.role, Role::Xdg(_)) {
			self.activate(win);
		}
	}

	/// Hides the window until [`show`](Self::show): the surface unmaps (a
	/// null buffer, which a new toplevel must not find on it), a toplevel
	/// goes with its role objects (so no window list keeps it), and frames
	/// stop.
	pub fn hide(&self, win: &Win) {
		if !self.mapped.replace(false) {
			return;
		}
		// Finish a present already in the driver and invalidate every queued
		// one before unmapping. WSI stays out through role destruction and
		// the next initial commit, without holding a lock across callbacks.
		self.commits.suspend();
		self.surface.attach(None, 0, 0);
		self.surface.commit();
		if let Role::Xdg(xdg) = &self.role {
			let states = win.states.get();
			xdg.maximized.set(states.maximized);
			xdg.fullscreen.set(states.fullscreen);
			xdg.destroy();
			// The next toplevel's first configure sets it again.
			self.geometry.set(None);
		}
		self.unacked.set(None);
		// No frame callback comes for an unmapped surface.
		self.callbacks.set(0);
		win.configure(None, States { suspended: true, ..win.states.get() });
	}

	/// The content area in the compositor's space: where a layer surface is
	/// placed, at the origin for a toplevel (Wayland hides where windows
	/// are).
	pub fn frame(&self, win: &Win) -> DRect {
		let size = win.size.get();
		let at = self.screen_origin().unwrap_or_default();
		DRect::from_origin_size(at, size)
	}

	/// Where the content's top-left corner is in the compositor's space
	/// (points): known for a layer surface only.
	pub const fn screen_origin(&self) -> Option<DVec2> {
		match &self.role {
			Role::Layer(layer) => Some(layer.position.get()),
			Role::Xdg(_) => None,
		}
	}

	/// Gives the window the keyboard: a layer surface takes it on demand
	/// (exclusively before layer-shell version 4) until
	/// [`resign_key`](Self::resign_key); a toplevel is activated.
	pub fn make_key(&self, win: &Win) {
		match &self.role {
			Role::Layer(layer) => {
				if !layer.keyboard.replace(true) {
					layer.role.set_keyboard_interactivity(layer.interactivity());
					self.commit_shown();
				}
			},
			Role::Xdg(_) => self.show(win, true),
		}
	}

	/// Gives the keyboard back after [`make_key`](Self::make_key): a layer
	/// surface stops taking it (the compositor focuses what it focused
	/// before); toplevels leave focus to the compositor.
	pub fn resign_key(&self, _win: &Win) {
		if let Role::Layer(layer) = &self.role
			&& layer.keyboard.replace(false)
		{
			layer.role.set_keyboard_interactivity(layer.interactivity());
			self.commit_shown();
		}
	}

	/// Sets where the window takes the pointer (and touches): the union of
	/// `rects` (view points, rounded outward to whole points; empty: they
	/// pass through everywhere) as the surface's input region, or the whole
	/// surface again (`None`). A repeat of the current region sends
	/// nothing; a change goes out with a commit once the window is shown.
	pub fn set_input_region(&self, rects: Option<&[DRect]>) {
		let points = |rect: &DRect| outward(rect, 1.0);
		let mut input = self.input.borrow_mut();
		let same = match (input.as_deref(), rects) {
			(None, None) => true,
			(Some(current), Some(rects)) => {
				current.iter().copied().eq(rects.iter().filter_map(points))
			},
			_ => false,
		};
		if same {
			return;
		}
		*input = rects.map(|rects| rects.iter().filter_map(points).collect());
		match input.as_deref() {
			Some(rects) => {
				let region = self.wl.globals.compositor.create_region(&self.wl.qh, ());
				for &[x, y, width, height] in rects {
					region.add(x, y, width, height);
				}
				self.surface.set_input_region(Some(&region));
				region.destroy();
			},
			None => self.surface.set_input_region(None),
		}
		drop(input);
		self.commit_shown();
	}

	/// Asks the compositor to raise and focus the window (`xdg_activation`,
	/// vouched for by the latest input in the focused window). Compositors
	/// that refuse to move focus mark the window as wanting attention.
	pub fn activate(&self, win: &Win) {
		let wl = &self.wl;
		let Some(activation) = &wl.globals.activation else {
			return;
		};
		// A notification's click or a launcher carries its own token; one
		// asked for now would name the window's last input, before it lost
		// the focus.
		if let Some(token) = win.shared.activation_token.take() {
			activation.activate(token, &self.surface);
			return;
		}
		let token = activation.get_activation_token(&wl.qh, win.id);
		if let (Some(seat), Some(focused)) = (&wl.globals.seat, win.shared.key_window())
			&& let Some(focused) = focused.wayland()
		{
			token.set_serial(wl.seat.serial.get(), seat);
			token.set_surface(&focused.surface);
		}
		token.set_app_id(app_identity().id.clone());
		token.commit();
	}

	/// Opens the compositor's window menu at `at` for the press being
	/// handled (`xdg_toplevel.show_window_menu`; layer surfaces have none).
	pub fn show_window_menu(&self, _win: &Win, at: DVec2) {
		if let (Some(wl_seat), Some(toplevel)) = (&self.wl.globals.seat, self.xdg()) {
			toplevel.show_window_menu(
				wl_seat,
				self.wl.seat.press_serial.get(),
				at.x.round() as i32,
				at.y.round() as i32,
			);
		}
	}

	/// Moves the window with the pointer from the press being handled;
	/// whether the compositor took the pointer (never a layer surface's:
	/// those move through [`request_geometry`](Self::request_geometry)).
	pub fn begin_move(&self, _win: &Win) -> bool {
		let (Some(wl_seat), Some(toplevel)) = (&self.wl.globals.seat, self.xdg()) else {
			return false;
		};
		toplevel._move(wl_seat, self.wl.seat.press_serial.get());
		true
	}

	/// Resizes the window from `edge` with the pointer from the press being
	/// handled (not a layer surface).
	pub fn begin_resize(&self, _win: &Win, edge: Edge) {
		if let (Some(wl_seat), Some(toplevel)) = (&self.wl.globals.seat, self.xdg()) {
			toplevel.resize(wl_seat, self.wl.seat.press_serial.get(), resize_edge(edge));
		}
	}

	/// The resize edge at `pos` (relative to the content; `on_frame`: over
	/// the frame's strips): the handles outside a framed window's edges and
	/// in its cut-off corners, else a band inside the edges.
	pub fn edge_at(&self, win: &Win, pos: DVec2, on_frame: bool) -> Option<Edge> {
		if self.framed(win) {
			return frame::edge(pos, win.size.get());
		}
		if on_frame {
			return None;
		}
		Edge::within(pos, win.size.get())
	}

	/// The pointer is over frame strip `strip` (`None`: the content).
	pub fn set_strip(&self, strip: Option<usize>) {
		self.strip.set(strip);
	}

	/// `pos` on the surface the pointer is over, relative to the content.
	pub fn content_pos(&self, pos: DVec2) -> DVec2 {
		match self
			.strip
			.get()
			.and_then(|strip| self.frame.as_ref()?.origin(strip))
		{
			Some(origin) => pos + origin,
			None => pos,
		}
	}

	/// Keeps the screen awake while `keep` (Wayland inhibits idleness only
	/// while the surface is visible; both kinds do the same).
	pub fn prevent_sleep(&self, keep: Option<KeepAwake>) {
		let mut inhibitor = self.inhibitor.borrow_mut();
		match (keep, inhibitor.is_some()) {
			(Some(_), false) => {
				if let Some(manager) = &self.wl.globals.idle_inhibit {
					*inhibitor = Some(manager.create_inhibitor(&self.surface, &self.wl.qh, ()));
				}
			},
			(None, true) => {
				if let Some(inhibitor) = inhibitor.take() {
					inhibitor.destroy();
				}
			},
			_ => {},
		}
	}

	/// Locks the pointer (`on`) where it is over the window
	/// (`zwp_locked_pointer_v1`, ending as focus leaves), its motion
	/// arriving from the relative pointer; or frees it. Whether the
	/// compositor has the protocols (the lock itself takes once the pointer
	/// is over the window).
	pub fn set_pointer_lock(&self, _win: &Win, on: bool) -> bool {
		let seat = &self.wl.seat;
		if let Some(lock) = seat.lock.borrow_mut().take() {
			lock.destroy();
		}
		if !on {
			return true;
		}
		let (Some(constraints), Some(_)) = (&self.wl.globals.constraints, &self.wl.globals.relative)
		else {
			return false;
		};
		let Some(pointer) = seat.pointer.borrow().clone() else {
			return false;
		};
		*seat.lock.borrow_mut() = Some(constraints.lock_pointer(
			&self.surface,
			&pointer,
			None,
			zwp_pointer_constraints_v1::Lifetime::Oneshot,
			&self.wl.qh,
			(),
		));
		true
	}

	/// The locked pointer sends no motion (its moves come from the relative
	/// pointer).
	pub const fn locked_motion(&self, _win: &Win, _pos: DVec2) {}

	/// Rings the system bell (`xdg_system_bell_v1`); silent without it.
	pub fn beep(&self) {
		if let Some(bell) = &self.wl.globals.bell {
			bell.ring(Some(&self.surface));
		}
	}

	/// Shows `cursor` over the window under the pointer.
	pub fn apply_cursor(&self, win: &Win, cursor: Cursor) {
		self.wl.cursors.apply(&self.wl, win.scale(), cursor);
	}

	/// Tells the input method whether a field that takes it is focused
	/// here, and where.
	pub fn sync_text_input(&self, win: &Win) {
		let seat = &self.wl.seat;
		let switched = {
			let text = seat.text.borrow();
			let Some(text) = text.as_ref() else {
				return;
			};
			if win.shared.seat.text_focus.get() != Some(win.id) {
				return;
			}
			let mut state = seat.text_state.get();
			#[cfg(feature = "webview")]
			if win
				.webviews
				.sync_ime(text, &seat.web_input, &mut state.commits)
			{
				// A page owns the text input now: a native field enables it again.
				state.clear_native();
				seat.text_state.set(state);
				return;
			}
			let next = win
				.caret
				.get()
				.filter(|_| win.ime.get())
				.map(|caret| (win.input_element.get(), caret));
			let switched = state.sync_native(text, next);
			seat.text_state.set(state);
			switched
		};
		if switched {
			win.reset_composition();
		}
	}

	/// Web views move with the window's next commit.
	#[cfg(feature = "webview")]
	pub const fn webviews_in_step(&self) -> bool {
		true
	}

	/// Web views show translucent where the compositor has
	/// `wp_alpha_modifier_v1`.
	#[cfg(feature = "webview")]
	pub fn webview_alpha(&self) -> bool {
		self.wl.globals.alpha_modifier.is_some()
	}
}

/// Coarsest grid (points) [`on_grid`] snaps to: the scales that need a
/// coarser one (1.05, 1.1, 1.15: 10 to 20 points) would make resizing step
/// visibly.
const MAX_GRID_STEP: u32 = 8;

/// `size` (points) shrunk to the nearest size whose device size at `scale`
/// is whole pixels, or grown to the nearest one when that would go below
/// `min`. Unchanged on whole scales and on scales whose grid is coarser than
/// [`MAX_GRID_STEP`].
fn on_grid(size: DSize, scale: f64, min: DSize) -> DSize {
	// `wp_fractional_scale_v1` scales are in 120ths.
	let n = (scale * 120.0).round() as u32;
	let Some(step) = (1..=MAX_GRID_STEP).find(|k| (k * n).is_multiple_of(120)) else {
		return size;
	};
	if step == 1 {
		return size;
	}
	let snap = |v: f64, min: f64| {
		let down = v.round() as u32 / step * step;
		// The least size on the grid not below `min`, nor empty.
		let least = (min.ceil().max(1.0) as u32).next_multiple_of(step);
		f64::from(down.max(least))
	};
	DSize { w: snap(size.w, min.w), h: snap(size.h, min.h) }
}

/// Requests issued against a `zwp_text_input_v3` object.
trait TextInputSink {
	fn enable(&mut self);
	fn disable(&mut self);
	fn set_cursor_rectangle(&mut self, rect: [i32; 4]);
	fn commit(&mut self);
}

impl TextInputSink for &ZwpTextInputV3 {
	fn enable(&mut self) {
		ZwpTextInputV3::enable(self);
	}

	fn disable(&mut self) {
		ZwpTextInputV3::disable(self);
	}

	fn set_cursor_rectangle(&mut self, [x, y, w, h]: [i32; 4]) {
		ZwpTextInputV3::set_cursor_rectangle(self, x, y, w, h);
	}

	fn commit(&mut self) {
		ZwpTextInputV3::commit(self);
	}
}

/// `caret` in whole surface pixels, at least one wide and tall.
const fn caret_rect(caret: DRect) -> [i32; 4] {
	[
		caret.x.round() as i32,
		caret.y.round() as i32,
		caret.w.round().max(1.0) as i32,
		caret.h.round().max(1.0) as i32,
	]
}

impl TextInputState {
	/// Synchronizes `sink` with the focused native input (`None`: disabled).
	/// Returns `true` when focus switched directly from one native field to
	/// another and restarted the input method session.
	fn sync_native(&mut self, mut sink: impl TextInputSink, next: Option<(u64, DRect)>) -> bool {
		let next = next.map(|(element, caret)| (element, caret_rect(caret)));
		match (self.native, next) {
			(None, None) => false,
			(None, Some((element, rect))) => {
				sink.enable();
				sink.set_cursor_rectangle(rect);
				sink.commit();
				self.note_commit();
				self.native = Some(NativeInput { element, rect, serial: self.commits });
				false
			},
			(Some(was), Some((element, rect))) if was.element == element && was.rect == rect => false,
			(Some(was), Some((element, rect))) if was.element == element => {
				// Moving the caret inside the same field must not re-enable,
				// which makes compositors reactivate the input method and can
				// drop a key release in flight.
				sink.set_cursor_rectangle(rect);
				sink.commit();
				self.note_commit();
				self.native = Some(NativeInput { rect, ..was });
				false
			},
			(Some(_), Some((element, rect))) => {
				// Switching inputs on the same surface restarts the IME session.
				sink.disable();
				sink.commit();
				self.note_commit();
				sink.enable();
				sink.set_cursor_rectangle(rect);
				sink.commit();
				self.note_commit();
				self.native = Some(NativeInput { element, rect, serial: self.commits });
				true
			},
			(Some(_), None) => {
				sink.disable();
				sink.commit();
				self.note_commit();
				self.native = None;
				false
			},
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[derive(Clone, Copy, Debug, PartialEq, Eq)]
	enum TextRequest {
		Enable,
		Disable,
		CursorRect([i32; 4]),
		Commit,
	}

	impl TextInputSink for &mut Vec<TextRequest> {
		fn enable(&mut self) {
			self.push(TextRequest::Enable);
		}

		fn disable(&mut self) {
			self.push(TextRequest::Disable);
		}

		fn set_cursor_rectangle(&mut self, rect: [i32; 4]) {
			self.push(TextRequest::CursorRect(rect));
		}

		fn commit(&mut self) {
			self.push(TextRequest::Commit);
		}
	}

	#[test]
	fn text_input_enables_once_moves_within_an_input_and_restarts_on_switch() {
		let rect = |x, y, w, h| DRect { x, y, w, h };
		let a = rect(10.0, 20.0, 1.0, 16.0);
		let b = rect(19.0, 20.0, 1.0, 16.0);
		let a_px = [10, 20, 1, 16];
		let b_px = [19, 20, 1, 16];
		let mut state = TextInputState::default();
		let mut requests = Vec::new();

		// Focusing an input enables once; typing then only moves the caret.
		assert!(!state.sync_native(&mut requests, Some((1, a))));
		assert_eq!(requests, [
			TextRequest::Enable,
			TextRequest::CursorRect(a_px),
			TextRequest::Commit,
		]);

		requests.clear();
		assert!(!state.sync_native(&mut requests, Some((1, b))));
		assert_eq!(requests, [TextRequest::CursorRect(b_px), TextRequest::Commit]);

		// Unchanged rounded rect and sub-pixel jitter send nothing.
		requests.clear();
		assert!(!state.sync_native(&mut requests, Some((1, b))));
		assert!(requests.is_empty());
		assert!(!state.sync_native(&mut requests, Some((1, rect(19.3, 20.1, 1.0, 16.2)))));
		assert!(requests.is_empty());

		// Switching to another input restarts the session even at the same rect.
		assert!(state.sync_native(&mut requests, Some((2, b))));
		assert_eq!(requests, [
			TextRequest::Disable,
			TextRequest::Commit,
			TextRequest::Enable,
			TextRequest::CursorRect(b_px),
			TextRequest::Commit,
		]);

		// Blurring disables once; repeated blurs send nothing; refocus enables.
		requests.clear();
		assert!(!state.sync_native(&mut requests, None));
		assert_eq!(requests, [TextRequest::Disable, TextRequest::Commit]);
		requests.clear();
		assert!(!state.sync_native(&mut requests, None));
		assert!(requests.is_empty());
		assert!(!state.sync_native(&mut requests, Some((2, a))));
		assert_eq!(requests, [
			TextRequest::Enable,
			TextRequest::CursorRect(a_px),
			TextRequest::Commit,
		]);
	}

	#[test]
	fn text_input_accepts_only_done_batches_from_the_active_field_session() {
		let rect = |x, y| DRect { x, y, w: 1.0, h: 16.0 };
		let mut state = TextInputState::default();
		let mut requests = Vec::new();

		assert!(!state.accepts_done(0));

		// Field 1 enables at serial 1 and moves at serial 2.
		assert!(!state.sync_native(&mut requests, Some((1, rect(10.0, 20.0)))));
		assert!(!state.sync_native(&mut requests, Some((1, rect(19.0, 20.0)))));
		// Smithay's serial for a batch that crossed a caret move.
		assert!(state.accepts_done(0));
		assert!(state.accepts_done(1));
		assert!(state.accepts_done(2));
		assert!(!state.accepts_done(3));

		// Switching to field 2 commits disable (3) and enable (4).
		assert!(state.sync_native(&mut requests, Some((2, rect(19.0, 20.0)))));
		assert!(!state.accepts_done(1));
		assert!(!state.accepts_done(2));
		assert!(!state.accepts_done(3));
		assert!(state.accepts_done(4));
		assert!(!state.accepts_done(5));

		// Clearing native input (e.g. Leave or webview handoff) rejects batches
		// while preserving the commit serial counter.
		state.clear_native();
		state.note_commit();
		assert!(!state.accepts_done(0));
		assert!(!state.accepts_done(4));
		assert!(!state.accepts_done(5));
		assert_eq!(state.commits, 5);

		// Wraparound across u32::MAX stays accurate.
		state.commits = u32::MAX;
		assert!(!state.sync_native(&mut requests, Some((3, rect(1.0, 2.0)))));
		assert!(!state.sync_native(&mut requests, Some((3, rect(3.0, 4.0)))));
		assert!(!state.accepts_done(u32::MAX));
		assert!(state.accepts_done(0));
		assert!(state.accepts_done(1));
		assert!(!state.accepts_done(2));
	}

	#[test]
	fn caret_rects_round_to_whole_pixels_at_least_one_pixel() {
		let rect = |x, y, w, h| DRect { x, y, w, h };
		assert_eq!(caret_rect(rect(10.4, 20.6, 0.0, 15.7)), [10, 21, 1, 16]);
		assert_eq!(caret_rect(rect(-3.6, 0.2, 0.4, 0.0)), [-4, 0, 1, 1]);
	}

	#[test]
	fn floating_sizes_cover_whole_device_pixels() {
		let size = |w, h| DSize { w, h };
		let none = size(0.0, 0.0);
		// 1.25: device size 1312.5 x 647.5 → 1310 x 645.
		assert_eq!(on_grid(size(1050.0, 518.0), 1.25, none), size(1048.0, 516.0));
		assert_eq!(on_grid(size(1052.0, 520.0), 1.25, none), size(1052.0, 520.0), "on the grid");
		assert_eq!(on_grid(size(1051.0, 519.0), 1.5, none), size(1050.0, 518.0));
		assert_eq!(on_grid(size(1051.0, 519.0), 1.75, none), size(1048.0, 516.0));
		assert_eq!(on_grid(size(1051.0, 519.0), 2.0, none), size(1051.0, 519.0), "whole scale");
		assert_eq!(on_grid(size(1051.0, 519.0), 1.1, none), size(1051.0, 519.0), "grid too coarse");
		assert_eq!(on_grid(size(401.0, 301.0), 1.25, size(401.0, 301.0)), size(404.0, 304.0), "min");
		assert_eq!(on_grid(size(3.0, 2.0), 1.25, none), size(4.0, 4.0), "never empty");
	}

	#[test]
	fn configure_states_decode_in_native_order() {
		let raw: Vec<u8> = [1u32, 4, 9].iter().flat_map(|s| s.to_ne_bytes()).collect();
		let states = parse_states(&raw);
		assert!(states.maximized && states.suspended);
		assert!(!states.fullscreen && !states.tiled);
		assert!(states.constrained(), "a maximized window takes the compositor's size");
	}

	#[test]
	fn layer_surfaces_open_on_the_output_holding_their_position() {
		let screens = [DRect { x: 0.0, y: 0.0, w: 1440.0, h: 900.0 }, DRect {
			x: 1440.0,
			y: -200.0,
			w: 1920.0,
			h: 1080.0,
		}];
		assert_eq!(output_at(&screens, Some(DVec2 { x: 1500.0, y: -100.0 })), Some(1));
		assert_eq!(output_at(&screens, Some(DVec2 { x: 10.0, y: 899.0 })), Some(0));
		assert_eq!(output_at(&screens, Some(DVec2 { x: -50.0, y: 0.0 })), Some(0), "off screen");
		assert_eq!(output_at(&screens, None), Some(0));
		assert_eq!(output_at(&[], Some(DVec2::default())), None);
	}

	#[test]
	fn layer_margins_count_from_the_output_origin() {
		let origin = DVec2 { x: 1440.0, y: -200.0 };
		assert_eq!(margins(origin, DVec2 { x: 1500.4, y: -100.0 }), (100, 60));
		assert_eq!(margins(origin, DVec2 { x: 1400.0, y: -250.0 }), (-50, -40), "partly off");
	}

	#[test]
	fn remapped_layer_surfaces_ask_for_the_overlay_and_the_keyboard_again() {
		// Smithay compositors before October 2026 (niri) reset an unmapped
		// layer surface to the background layer without the keyboard: the
		// state sent before each map restores both.
		let key = Armed::new(4, (960, 420), (100, 60), true);
		assert_eq!(key, Armed {
			layer:          Some(zwlr_layer_shell_v1::Layer::Overlay),
			anchor:         Anchor::Top | Anchor::Left,
			exclusive_zone: -1,
			size:           (960, 420),
			margins:        (100, 60),
			keyboard:       KeyboardInteractivity::OnDemand,
		});
		assert_eq!(Armed::new(4, (1, 1), (0, 0), false).keyboard, KeyboardInteractivity::None);
	}

	#[test]
	fn older_layer_shells_get_only_requests_they_have() {
		let v3 = Armed::new(3, (1, 1), (0, 0), true);
		assert_eq!(v3.keyboard, KeyboardInteractivity::Exclusive, "on-demand needs version 4");
		assert_eq!(v3.layer, Some(zwlr_layer_shell_v1::Layer::Overlay));
		let v1 = Armed::new(1, (1, 1), (0, 0), true);
		assert_eq!(v1.layer, None, "set_layer needs version 2");
		assert_eq!(v1.keyboard, KeyboardInteractivity::Exclusive);
	}
}
