//! Program surfaces in panes (the Tern Surface Protocol,
//! `docs/src/protocol/`).
//!
//! A program that speaks TSP (omp) describes its UI as documents the pane's
//! screen keeps (`stencil_term::surface`). Each pane mounts one
//! [`tern_surface::View`] per surface: an inline surface's `main` region
//! in the grid's block for its anchor row, the live surface's `dock` pinned
//! to the pane's bottom and its overlays over the pane, a screen-mode
//! surface (overlays included) over the whole pane, hiding the inline one
//! until it closes. Every frame the views diff the documents (cheap when
//! nothing changed) with the frame's other writes ([`tick`], [`sync`]);
//! once the frame is laid out one coordinated pass settles the pane
//! ([`fit`]): the views materialize what their blocks show, layout measures
//! it, the grid places the view on the held reading position (the content
//! the user scrolled to, clamped while the blocks are too short for it)
//! and the views fit again, until nothing moves. The UI engine holds the
//! reading line and commits item measurements after layout-dependent fits;
//! provisional sizes are not persistent measurements. A frame with nothing
//! moving lays out once; one still settling asks for another frame.
//! Every drawn frame is acknowledged to the program
//! (`ack`, flow control in `docs/src/protocol/operations.md`); a pane out of
//! sight (another tab, its window covered or minimized) draws none, so its
//! screen acknowledges frames as it applies them
//! ([`stencil_term::Terminal::set_visible`]).
//! What the pane does to the program's view of it is reported as events:
//! `resize` when the columns or cell change, `visible` when the pane is
//! hidden or shown (the appearance and Reduce Motion go out from
//! [`crate::session::Session::set_surface_view`]). A session daemon of
//! the sight level tells `visible` itself, from what every window shows
//! ([`stencil_term::Sight::FarEnd`]); a window going out of sight tells
//! the panes it alone shows ([`crate::session::Session::set_window_shown`]).
//!
//! A `media` node's slot gets its viewer from [`super::surface_media`]: its
//! view's [`Output::Media`] and [`Output::Unmedia`] go there as
//! [`Ask::Media`] and [`Ask::Unmedia`], those of a view unmounted when its
//! surface goes or changes mode included, and a surface that goes is
//! [`Ask::Gone`]. Thumbnail copies show the slots empty.
//!
//! Command blocks (`SurfaceMode::Block`) are closed, program-less surfaces:
//! they mount in their anchor row's place like a closed inline surface, are
//! never acknowledged, and what their views would tell a program is dropped.
//!
//! A single thumbnail darkroom job mounts copies into grid mirrors
//! ([`mirror`]). Copies sync and fit only during that job ([`sync_copies`]),
//! never on the primary pane's frame loop. Hidden primary panes are measured
//! at their real geometry without resizing the PTY or reporting visibility,
//! focus, viewport or input events.
//!
//! Find searches surface text too ([`find_hits`]): each occurrence of the
//! query in a node's text is a hit, which its view opens if folded away and
//! marks ([`tern_surface::find`]), and the pane scrolls to. A command
//! block showing its lens's native view is searched in that view's nodes;
//! showing its raw output, it is one hit when that output's plain text holds
//! the query, ringed whole.
//!
//! A held key reaches a program's focused field as `hold` events when the
//! field lists it ([`hold`]: omp's push-to-talk Space), not as auto-repeat.
//!
//! World command (`surface-play`, [`Play`]): feeds a
//! recording of a program's TSP output (the SDKs' `TERN_TSP_RECORD` JSONL: one
//! `{"t","dir","verb","params","body"}` per message; the `out`
//! `o`/`t`/`s`/`f`/`x`/`b` messages are replayed, a hand-written `osc`
//! line, `{"dir":"out","verb":"osc","body":"2;Title"}`, is played as the
//! plain `ESC ] <body> BEL` omp prints around its frames, such as its
//! session title, and a hand-written `pty` line's body is printed as it is:
//! cursor moves, shapes and text at their times) into the focused pane, as
//! if the program had printed it after `omp` was typed at the prompt. `until`
//! stops after a frame (`<seq>`, or `<sf>#<seq>` for one surface's), `from`
//! starts after it (a second `surface-play` continuing the first). The pane
//! answers a recording like a live program (acks, events, errors), so the
//! first play restarts the pane as a stand-in `omp` that reads those
//! answers and ignores them ([`StandIn`]). Played at once, the whole range
//! lands in one frame; `paced` plays it at its recorded pace instead
//! (`<times>` faster, default 1) without holding up the script: each message
//! goes into the pane the play started in when its time comes on the
//! document clock ([`Plays`], [`pump`]), whichever pane has focus by then,
//! so a recorded turn streams in while the script moves elsewhere.

use std::{cell::Cell, collections::VecDeque, fmt, path::PathBuf, rc::Rc, str::FromStr, sync::Arc};

use serde_json::{Value, json};
#[cfg(native)]
use stencil_harness::{CommandError, Settle};
use stencil_i18n::tr;
use stencil_math::{Size, Vec2};
use stencil_term::{
	RevealAt, SurfaceId, SurfaceMode, SurfaceState, Terminal, status::State, surface::part,
};
use stencil_termview::{Align, Cover, Fit, Grid, GridHandle, Target};
use stencil_ui::{Document, EventKind, Key, KeyPress, Modifiers, NodeId, ui};
use stencil_window::grammar::{Arg, Grammar};
use tern_surface::{
	Caption, CaptionState, Chat, ChatWidth, EditOp, Edited, Env, Hosts, Intro, MessageTimes, Output,
	Ran, RunId, Shell, View,
	find::{Hit, Query},
	view::DoubleLeft,
};

use super::{Tern, fixture::Fixture, lightbox, menus, runs, surface_media};
#[cfg(native)]
use crate::session::Pane;
use crate::{
	session::place::Place,
	settings::{DiffLayout, random_intro},
	view::notebook::output::Images,
};

/// Largest APC body the player sends in one message (the protocol's
/// default `apc` limit); longer ones are chunked.
#[cfg(native)]
const CHUNK: usize = 65_536;
/// Settle time after a played recording (ms): layout, then the views'
/// arrivals.
#[cfg(native)]
const PLAYED_MS: f64 = 450.0;

/// One surface's views in a pane.
struct Mounted {
	/// The surface.
	key:             SurfaceId,
	/// Its view in the pane.
	view:            View,
	/// Mounted over the whole pane (a screen-mode surface covering it as a
	/// page, [`stencil_term::Surfaces::covers`]).
	cover:           bool,
	/// Hidden while a screen surface stands in for it
	/// ([`stencil_term::Surfaces::stand_in`]), its DOM kept for its return.
	under:           bool,
	/// The last frame drawn. The program may count from 1 again (an adopted
	/// surface), so [`stencil_term::Surface::unacked`] says what to
	/// acknowledge.
	seq:             u64,
	/// The last `reveal` request handled.
	reveal:          u64,
	/// The document instance and its count of `focus` ops that left no
	/// field focused, as last handled ([`stencil_term::Surface::unfocused`]).
	unfocused:       (stencil_term::surface::InstanceUid, u64),
	/// Views in thumbnails: the mirror and its view.
	copies:          Vec<(NodeId, View)>,
	/// Primary outputs queued before a hidden capture started, and the
	/// media outputs of the capture ([`refresh_hidden`]). Capture-only
	/// layout events are discarded, but earlier user actions are not.
	held:            Vec<Output>,
	/// A press on the prompt composer's Send ([`sends`]) made while the link
	/// to the program was lost: like a Return, it goes once the link is back
	/// and the program shows the draft ([`View::unsent`]).
	send:            Option<Value>,
	/// The part of its block shown at its last fit ([`View::fit`]): a
	/// change (a reflow, a scroll) fits it again and reads its marks
	/// ([`View::marks`]) again.
	fitted:          Option<(f32, f32)>,
	/// Drawn since its marks were last read.
	remark:          bool,
	/// The version of its blocks' extents ([`View::items_revision`]) its
	/// marks were last read at: a layout that measured its blocks anew
	/// moves it, and the marks are read again from those heights.
	marked:          Option<stencil_ui::ItemsRevision>,
	/// `dock` subtree epoch when `has_ancestors` was last computed.
	ancestors_epoch: Option<stencil_term::surface::EpochId>,
	/// Whether `dock` holds an actionable `exit` part (omp viewing a
	/// subagent), so [`leaves_agent`] skips locking `term.screen()` on the
	/// main session.
	has_ancestors:   bool,
}

/// A pane's surface views (see the module docs).
#[derive(Default)]
pub struct Views {
	/// Mounted surfaces.
	mounted:       Vec<Mounted>,
	/// A sent edit to show over the waking program's checkpoint.
	wake_draft:    Option<Box<tern_surface::view::Replay>>,
	/// Drafting behind a startup screen, before the program accepts edits.
	wake_queue:    Option<crate::session::WakeQueue>,
	/// The last visible line before the sleeping document goes away.
	reading:       Option<Box<tern_surface::view::Reading>>,
	/// A host resize, return to visibility or unfinished layout needs a
	/// pass even without a new screen or document revision.
	fit_pending:   bool,
	/// What the program was last told: columns, cell size, shown.
	told:          Option<(u16, (u32, u32), bool)>,
	/// What the program was last told of its checkout, when this window
	/// tells it itself: the live surface's handle and whether the window
	/// reads and shows it (the `checkout` event). The handle, not the wire
	/// id: a program restarted in the pane opens a surface under the same id
	/// (omp's first is always `s:1`) and must hear it again.
	checkout_told: Option<(SurfaceId, bool)>,
	/// Continuous motion or pending fits from the last [`Views::tick`].
	/// Frames drawn meanwhile run the app ([`Views::frame_pending`]).
	stepping:      bool,
	/// The media asks of views unmounted in [`Views::sync`] (their
	/// [`View::unmount`]), which the next [`Views::after_draw`] passes on
	/// before the mounted views' own.
	parted:        Vec<Ask>,
	/// The last [`HEARD`] events the views sent the program, oldest first:
	/// the window's `state` shows the focused pane's (`surface_events`).
	heard:         VecDeque<Value>,
	/// The live screen-mode surface on its way over the pane.
	page:          Option<Page>,
	/// The screen surface standing in for the inline one as last synced,
	/// once drawn ([`stencil_term::Surfaces::stand_in`]): the pane goes to
	/// the end of whichever chat shows once it comes or goes.
	stand_in:      Option<stencil_term::StandIn>,
	/// The revision of the pane's notes ([`crate::session::PaneNotes`]) the
	/// views draw; `None` once a view mounts without them.
	notes_rev:     Option<u64>,
	/// Whether the pane has the keys ([`Views::follow_keys`]).
	keys:          Rc<Cell<Keys>>,
	/// The pane drew in sight, its screen there yet or not ([`Views::enter`]),
	/// and has not left since ([`Views::leave`]): a surface not mounted yet
	/// came as the user watched.
	in_sight:      bool,
}

/// Whether a pane has the keys ([`PaneCx::focused`]).
#[derive(Clone, Copy, Debug, Default)]
struct Keys {
	/// At the last sync.
	synced: bool,
	/// In the frame last laid out.
	drawn:  bool,
}

impl Keys {
	/// Whether the composer still stays open: the pane lost the keys in the
	/// frame at hand. The pane that got them opens its own composer in it, so
	/// a frame restyles one of them, and the two still glide as one.
	const fn hold_fold(self) -> bool {
		self.drawn && !self.synced
	}
}

/// How many of the events sent to a pane's program [`Views`] keeps for
/// `state`.
const HEARD: usize = 16;

/// The live screen-mode surface (omp's rewind page, a fullscreen app) on its
/// way over the pane. Its view fills the cover unseen, its whole window at
/// once, while the pane shows what it showed ([`Cover::Warming`]); once the
/// window is whole ([`View::window_pending`]) it shows ([`Cover::On`]) and
/// paces later fills as a transcript does. So the page never shows empty,
/// half filled or scrolling to where it opens.
#[derive(Clone, Copy)]
struct Page {
	/// The surface.
	key:   SurfaceId,
	/// When its view drew the program's first frame (document ms).
	drawn: Option<f64>,
	/// It covers the pane.
	shown: bool,
}

/// How long a page may fill unseen after its first frame drew (ms) before
/// it shows as it stands: a window that never settles must not keep it out.
const WARM_MS: f64 = 250.0;

/// A capture needs the whole window. A tab warming in the background
/// can spread the same work over frames without running its live clocks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Hidden {
	Capture,
	Warm,
}

/// Presentation shared by all surfaces in the window. The same values
/// passed to the renderer are the retained inputs, not a second digest.
#[derive(Clone, Copy, PartialEq)]
struct Look {
	/// Dark appearance.
	pub dark:              bool,
	/// Reduce Motion.
	pub reduce_motion:     bool,
	/// The viewer hides tray cards even when another window requests them.
	pub no_tray:           bool,
	/// Markdown headings scale by level (else annotated).
	pub sized_headings:    bool,
	/// Chats' Markdown headings, inline code and bullets take the theme's
	/// colors (else the text color).
	pub theme_markdown:    bool,
	/// Diffs without a program `mode` go side by side when wide.
	pub split_diffs:       bool,
	/// omp's swipe decks use plain answer controls.
	pub plain_ask:         bool,
	/// Columns per tab stop in code and diffs.
	pub tab_width:         u8,
	/// Runs of tool calls and thoughts fold under one head.
	pub fold_work:         bool,
	/// A finished run of work reads as its head and its tools' icons.
	pub fold_finished:     bool,
	/// omp's thoughts stay open without their heads.
	pub expand_thoughts:   bool,
	/// Lines a folded thinking step shows before it is cut off.
	pub thought_lines:     u8,
	/// Code in chats wraps long lines.
	pub wrap_code:         bool,
	/// omp's composer draws its Markdown.
	pub markdown_composer: bool,
	/// omp's composer folds while its pane is unfocused (not "Keep composer
	/// open", [`tern_surface::Env::fold_unfocused`]).
	pub fold_unfocused:    bool,
	/// How chat transcripts read.
	pub chat:              Chat,
	/// How wide Spine's column runs.
	pub chat_width:        ChatWidth,
	/// Which messages show their footer unhovered.
	pub times:             MessageTimes,
	/// How an empty Reader chat opens; `None` (Random): each chat draws its
	/// own ([`crate::settings::random_intro`]).
	pub intro:             Option<Intro>,
	/// Programs' settings open as a window over the pane, not a sheet
	/// beside the chat ([`crate::settings::ProgramSettings`]).
	pub settings_window:   bool,
	/// The grid's font size (px).
	pub font:              f32,
	/// The interface's font size (px), which the views zoom by.
	pub ui_font:           f32,
	/// Why a hidden pane is being laid out; `None` when shown.
	hidden:                Option<Hidden>,
	/// How wide a program's settings sheet docks (px,
	/// [`crate::settings::Settings::prefs_width`]).
	pub aside:             f32,
	/// Program composers keep a native selection ([`super::composer`]).
	pub native_editing:    bool,
	/// A plain click opens links ([`crate::settings::LinkClick::Click`]).
	pub plain_links:       bool,
	/// Command blocks show their native view ("Native command output").
	pub native_output:     bool,
	/// The window has keyboard focus: carets blink
	/// ([`tern_surface::Env::window_focused`]).
	pub window_focused:    bool,
	/// The phone shell ([`tern_surface::Env::phone`]).
	pub phone:             bool,
	/// The quick terminal's Summon card, which grows with its chat
	/// ([`tern_surface::Env::compact`], [`super::quick::compact`]).
	pub compact:           bool,
	/// The window is the touch-first phone client at any width (a phone,
	/// a tablet, [`super::phone::client`]): its chats' composers offer +
	/// ([`PaneCx::attach`]), its keyboard having no paste of a photo or a
	/// file.
	pub touch_client:      bool,
}

/// What a pane's views need from the window this frame.
#[derive(Clone)]
pub struct Cx {
	/// Each tick reaches the renderer even if the document clock is frozen.
	stage_tick: Option<u64>,
	session:    u64,
	look:       Look,
	/// The cell another grid measured, on the client that warms no pane up:
	/// a chat first shown there estimates its blocks by it until its own grid
	/// is laid out ([`cell`]).
	cell:       Option<stencil_termview::Cell>,
	/// The window's image cache (the notebooks'): the `md` images of a
	/// pane's chats resolve through it, against the pane's directory
	/// ([`tern_surface::Env::images`]).
	pub images: Images,
	/// The routes of the attached remote hosts' pages: a chat's `web`
	/// pages load their host's files and `localhost`
	/// ([`tern_surface::Env::web`], [`super::file::served`]).
	#[cfg(native)]
	routes:     Rc<Routes>,
}

impl Look {
	fn of(app: &Tern, visible: bool) -> Self {
		let env = app.session.surface_env();
		Self {
			dark: env.dark,
			reduce_motion: env.reduce_motion,
			no_tray: env.no_tray,
			sized_headings: app.session.settings.headings() == crate::settings::Headings::Sized,
			theme_markdown: app.session.settings.md_colors() == crate::settings::MarkdownColors::Theme,
			split_diffs: app.session.settings.surface_diffs == DiffLayout::Split,
			plain_ask: !app.session.settings.agents.ask_swipe_cards,
			tab_width: app.session.settings.surface_tab_width,
			fold_work: app.session.settings.surface_fold_work,
			fold_finished: app.session.settings.surface_fold_finished,
			expand_thoughts: !app.session.settings.surface_fold_thinking,
			thought_lines: app.session.settings.surface_thought_lines,
			wrap_code: app.session.settings.surface_wrap,
			fold_unfocused: !app.session.settings.keep_composer_open,
			markdown_composer: app.session.settings.composer_text
				== crate::settings::ComposerText::Markdown,
			chat: app.session.settings.surface_chat,
			chat_width: app.session.settings.chat_width,
			times: app.session.settings.message_times,
			intro: app
				.session
				.settings
				.welcome_intro
				.fixed(app.session.files.headless),
			settings_window: app.session.settings.program_settings
				== crate::settings::ProgramSettings::Window,
			font: f32::from(app.session.settings.font_size),
			ui_font: f32::from(app.session.settings.ui_size()),
			hidden: (!visible).then_some(Hidden::Capture),
			aside: f32::from(app.session.settings.prefs_width),
			native_editing: app.session.settings.native_editing,
			plain_links: app.session.settings.link_click == crate::settings::LinkClick::Click,
			native_output: app.session.settings.command_lenses,
			window_focused: app.session.window_focused,
			phone: super::phone::on(app),
			#[cfg(any(target_os = "macos", target_os = "linux", windows))]
			compact: super::quick::compact(app),
			#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
			compact: false,
			touch_client: super::phone::client(app),
		}
	}
}

impl Cx {
	/// The window's context for pane views.
	pub fn of(app: &mut Tern, visible: bool) -> Self {
		Self {
			stage_tick:            app.stage.surface_tick().filter(|_| visible),
			session:               app.session.version,
			look:                  Look::of(app, visible),
			cell:                  super::phone::client(app)
				.then(|| super::stage::measured(app))
				.flatten(),
			images:                app.notebooks.images.clone(),
			#[cfg(native)]
			routes:                Routes::snapshot(&mut app.stage.routes, &app.session),
		}
	}

	/// This context as a hidden pass (`visible: false`, no stage tick).
	pub(super) fn hidden(&self, why: Hidden) -> Self {
		Self { stage_tick: None, look: Look { hidden: Some(why), ..self.look }, ..self.clone() }
	}

	#[cfg_attr(wasm, expect(clippy::missing_const_for_fn, reason = "only native has host routes"))]
	fn route(&self, pane: u64) -> Option<&stencil_webview::WebAddresses> {
		#[cfg(native)]
		{
			let host = crate::session::hosts::host_of(pane);
			self.routes.hosts.get(&host)?.addresses.as_ref()
		}
		#[cfg(not(native))]
		{
			let _ = pane;
			None
		}
	}

	/// Session mutations version pane metadata (directory, caption, git
	/// and profile). Image decoding and web routing advance independently.
	fn inputs(&self, pane: u64) -> impl PartialEq + use<> {
		(self.session, self.look, self.images.revision(), self.route(pane).cloned())
	}
}

/// A login fixes the host's forwarding policy. Attach, reconnect (even to
/// the same daemon) and loss change the link incarnation. A slot can also
/// be reused between frames, so check the client itself as well.
#[cfg(native)]
struct Route {
	client:      crate::daemon::client::Client,
	incarnation: u64,
	forward:     bool,
	addresses:   Option<stencil_webview::WebAddresses>,
}

/// The window's remote page routes, rebuilt only when a host's link, its
/// forwarding or the localhost setting changes: building a route
/// ([`Client::page_addresses`](crate::daemon::client::Client::page_addresses))
/// is too costly per tick.
#[cfg(native)]
#[derive(Default)]
pub(super) struct Routes {
	localhost: crate::settings::RemoteLocalhost,
	hosts:     stencil_hash::HashMap<crate::session::hosts::HostId, Route>,
}

#[cfg(native)]
impl Routes {
	fn snapshot(cache: &mut Rc<Self>, session: &crate::session::Session) -> Rc<Self> {
		let localhost = session.settings.remote_localhost;
		let attached = session.hosts().iter().filter_map(|host| {
			if host.is_local() {
				return None;
			}
			let client = host.link.client()?;
			// A reconnect services the new login before its welcome moves the
			// incarnation, so the forwarding policy is checked on its own.
			let forward = localhost == crate::settings::RemoteLocalhost::Host && client.forwards();
			Some((host.id, host.link.incarnation, client, forward))
		});
		let mut count = 0;
		let current = cache.localhost == localhost
			&& attached.clone().all(|(id, incarnation, client, forward)| {
				count += 1;
				cache.hosts.get(&id).is_some_and(|route| {
					route.incarnation == incarnation
						&& route.forward == forward
						&& route.client.same(client)
				})
			})
			&& count == cache.hosts.len();
		if !current {
			let hosts = attached
				.map(|(id, incarnation, client, forward)| {
					let route = Route {
						client: client.clone(),
						incarnation,
						forward,
						addresses: client.page_addresses(localhost),
					};
					(id, route)
				})
				.collect();
			*cache = Rc::new(Self { localhost, hosts });
		}
		Rc::clone(cache)
	}
}

/// What one pane adds to the window's [`Cx`] for its views.
#[derive(Clone, Debug)]
pub struct PaneCx<'a> {
	/// The pane.
	pub id:       u64,
	/// Where the pane works ([`crate::session::Pane::cwd`]): what the
	/// images of its chats' Markdown resolve relative sources against
	/// ([`tern_surface::Env::images`]).
	pub dir:      PathBuf,
	/// The pane is its tab's focus: the composer unfolds; elsewhere it
	/// folds to its caption and usage ([`tern_surface::Env::focused`]).
	pub focused:  bool,
	/// What the pane is called ([`crate::session::Pane::label`]): the
	/// folded composer's caption.
	pub caption:  Caption<'a>,
	/// The pane's directory for the composer bar
	/// ([`tern_surface::Env::place`]), its folder chip the way to move the
	/// session elsewhere.
	pub place:    Option<&'a Place>,
	/// Shell code blocks offer Run ([`tern_surface::Env::run_code`]):
	/// the pane's program runs on this machine ([`runs::here`]).
	pub run_code: bool,
	/// The omp profile the pane's program runs under
	/// ([`crate::session::Session::omp_profile`]); empty for the default.
	pub profile:  &'a str,
	/// The pull request of the branch the pane works on
	/// ([`crate::session::Session::pull_of`]).
	pub pull:     Option<&'a crate::pulls::Pull>,
	/// The checkout the pane works in ([`crate::session::ChatTags::git`]),
	/// for its composer bar chip.
	pub git:      Option<&'a tern_surface::Checkout>,
	/// The window reads and shows this pane's checkout
	/// ([`crate::session::Session::shows_checkout`]): its program hears so
	/// (`checkout`) and reads none itself.
	pub checkout: bool,
	/// Pictures and files can be attached to its program's prompt
	/// ([`tern_surface::Env::attach`], [`attaches`]).
	pub attach:   bool,
}

/// Whether pictures and files can be attached to `pane`'s program's prompt:
/// it reads pastes itself (mode 5522, as omp does), so what is pasted to it
/// reaches it wherever it runs ([`super::attach`]).
pub fn attaches(pane: &crate::session::Pane) -> bool {
	pane
		.term
		.as_ref()
		.is_some_and(|t| t.with_screen_summary(|s| s.paste_events))
}

/// What a view asked the window to do (menus, the clipboard, URLs, images).
pub enum Ask {
	/// Show node `node`'s context menu from surface `key` of pane `pane`.
	Menu {
		/// The pane.
		pane:  u64,
		/// The surface.
		key:   SurfaceId,
		/// The node.
		node:  String,
		/// The node's row it is for (a `table` row).
		item:  Option<String>,
		/// Viewport x.
		x:     f32,
		/// Viewport y.
		y:     f32,
		/// The entries.
		items: Vec<tern_surface::view::MenuItem>,
		/// The element it rises out of ([`menus::rise`]), when one.
		from:  Option<NodeId>,
	},
	/// Show the text menu of pane `pane`'s focused field
	/// ([`menus::field_menu`]).
	FieldMenu {
		/// The pane.
		pane: u64,
		/// Viewport x.
		x:    f32,
		/// Viewport y.
		y:    f32,
	},
	/// Play this haptic ([`super::touch::haptic`]; the phone shell only).
	Haptic(tern_surface::Haptic),
	/// Pane `pane`'s program put its focus on no field: a touch client's
	/// keyboard goes down ([`super::softkeys::end_typing`]).
	EndTyping {
		/// The pane.
		pane: u64,
	},
	/// A chat's full-screen page opened or closed: the phone's top bar
	/// shows the way back (`‹ Chat`) again.
	Paged,
	/// Offer what to attach to pane `pane`'s prompt ([`super::attach`]).
	Attach {
		/// The pane.
		pane:   u64,
		/// The composer's + button, which the menu opens from.
		anchor: NodeId,
	},
	/// Edit pane `pane`'s composer draft in the draft editor (its expand
	/// button, [`super::draft`]).
	EditDraft {
		/// The pane.
		pane: u64,
	},
	/// Show a pasted text in the draft editor ([`super::draft::open_pasted`]):
	/// read-only from a sent prompt (`card: None`), or editable for a composer
	/// paste chip (`card: Some((sf, card_id))`).
	Pasted {
		/// The pane.
		pane: u64,
		/// The text.
		text: String,
		/// Target `(sf, card_id)` when editing a composer chip.
		card: Option<(String, String)>,
	},
	/// Type into pane `pane`'s composer: on a phone it unfolds over the
	/// keyboard ([`super::softkeys::resume`]); elsewhere it takes the keys.
	Compose {
		/// The pane.
		pane: u64,
	},
	/// Read file `path` (at most `limit` bytes of it) for read `id` of
	/// surface `key` of pane `pane` ([`super::surface_read`]).
	ReadFile {
		/// The pane.
		pane:  u64,
		/// The surface.
		key:   SurfaceId,
		/// The read.
		id:    tern_surface::ReadId,
		/// The file, as the program named it.
		path:  String,
		/// Most bytes to read; `None`: all of it.
		limit: Option<u64>,
	},
	/// Tell surface `key` of pane `pane` what `path` is, for stat `id`
	/// ([`super::surface_read::stat`]).
	StatFile {
		/// The pane.
		pane: u64,
		/// The surface.
		key:  SurfaceId,
		/// The stat.
		id:   tern_surface::ReadId,
		/// The path, as a link names it.
		path: String,
	},
	/// Look up commit `hash` for lookup `id` of surface `key` of pane `pane`
	/// ([`super::surface_commit::read`]).
	ReadCommit {
		/// The pane.
		pane: u64,
		/// The surface.
		key:  SurfaceId,
		/// The lookup.
		id:   tern_surface::ReadId,
		/// The hash, as a commit chip names it.
		hash: String,
	},
	/// Show commit `hash` of pane `pane`'s repository over the tab (a
	/// commit chip clicked, [`super::surface_commit::open`]).
	OpenCommit {
		/// The pane.
		pane: u64,
		/// The hash, as a commit chip names it.
		hash: String,
	},
	/// Show this file in the phone's Files page, from pane `pane`.
	ShowInFiles {
		/// The pane.
		pane: u64,
		/// The path (or `file://` URL).
		path: String,
	},
	/// Put this on the clipboard.
	Copy(String),
	/// Open this URL or path from pane `pane`, as a ⌘-click on the grid
	/// would ([`super::open_url`]).
	Open {
		/// The pane.
		pane:   u64,
		/// The URL or path.
		target: String,
		/// The modifiers the click held.
		mods:   Modifiers,
	},
	/// A path clicked in a command's Raw output.
	OpenOutputPath {
		/// The terminal that ran the command.
		pane:  u64,
		/// The command's recorded working directory.
		cwd:   Option<String>,
		/// The paths to check.
		paths: stencil_termview::mini::OutputPaths,
		/// The modifiers the click held.
		mods:  Modifiers,
		/// The output element that received the click.
		owner: NodeId,
	},
	/// Open the file a built-in lens's activated row names, from pane
	/// `pane`, as [`Ask::Open`] does, dropping the word the activating
	/// double click selected.
	OpenRow {
		/// The pane.
		pane:   u64,
		/// The row's file link: a `file://` URL or a path as written
		/// (`~/notes`).
		target: String,
	},
	/// Review the pane's checkout's changes over the tab
	/// ([`tern_surface::Output::ReviewChanges`], its composer bar chip).
	ReviewChanges {
		/// The pane.
		pane: u64,
	},
	/// Pick a directory to move the pane's agent session to
	/// ([`tern_surface::Output::MoveSession`], its composer bar's place
	/// chip): Move agent to directory
	/// ([`super::picker::Browse::MoveSession`]).
	MoveSession {
		/// The pane.
		pane: u64,
	},
	/// Show these images large, from the one at `at` ([`super::lightbox`]).
	Zoom {
		/// The images, their bytes from the screen's blob store.
		shots: Vec<lightbox::Shot>,
		/// The one clicked.
		at:    usize,
	},
	/// Let the user draw on this picture of a program's ([`super::annotate`]).
	Annotate {
		/// Where the drawing goes.
		target: super::annotate::Target,
		/// The picture, from the screen's blob store.
		bytes:  Arc<[u8]>,
		/// What it is called (may be empty).
		name:   String,
	},
	/// Show this mermaid diagram large ([`lightbox::open_diagram`]).
	Diagram(String),
	/// Show this standalone SVG figure large ([`lightbox::open_figure`]).
	Figure {
		/// The drawing as a standalone SVG.
		svg:    String,
		/// Its fence's source.
		source: String,
	},
	/// Show this 3D model fence large on the phone
	/// ([`lightbox::open_model`]).
	Model {
		/// The fence's language (`obj`, `wrl`).
		lang:   String,
		/// Its source.
		source: String,
	},
	/// Deliver an action from a native canvas to its owner in this window.
	Canvas {
		/// The pane.
		pane:  u64,
		/// The surface's action event.
		event: Value,
	},
	/// Hand note `id` of plugin `owner` on pane `pane` what the reader did
	/// to it ([`tern_surface::Output::Note`]).
	Note {
		/// The pane.
		pane:  u64,
		/// The plugin.
		owner: String,
		/// The note.
		id:    String,
		/// What happened.
		act:   tern_surface::notes::NoteAct,
	},
	/// Pass this user event from plugin lens block `key` of pane `pane` to
	/// the plugin ([`crate::session::Session::block_event`]).
	Block {
		/// The pane.
		pane:  u64,
		/// The lens block.
		key:   SurfaceId,
		/// The event (`{"ev": …}`).
		event: Value,
	},
	/// Run a code block of surface `key` of pane `pane` ([`runs::start`]).
	Run {
		/// The pane.
		pane:  u64,
		/// The surface.
		key:   SurfaceId,
		/// The run its view reports on.
		id:    RunId,
		/// What runs it.
		shell: Shell,
		/// The code.
		code:  String,
		/// The folder its `md` node names (`cwd`), as written.
		cwd:   Option<String>,
	},
	/// Interrupt run `id` of surface `key` of pane `pane` ([`runs::stop`]).
	Stop {
		/// The pane.
		pane: u64,
		/// The surface.
		key:  SurfaceId,
		/// The run.
		id:   RunId,
	},
	/// End run `id` of surface `key` of pane `pane`, whose code block is
	/// gone ([`runs::forget`]).
	Forget {
		/// The pane.
		pane: u64,
		/// The surface.
		key:  SurfaceId,
		/// The run.
		id:   RunId,
	},
	/// Show file `path` in a viewer in slot `el` of `media` node `node` of
	/// surface `key` of pane `pane` ([`surface_media::mount`]).
	Media {
		/// The pane.
		pane: u64,
		/// The surface.
		key:  SurfaceId,
		/// The `media` node.
		node: String,
		/// Its slot, where the viewer mounts.
		el:   NodeId,
		/// The file.
		path: String,
		/// The git object of it to show instead (`HEAD`, a sha, `:0`).
		rev:  Option<String>,
		/// The pan/zoom group.
		link: Option<String>,
	},
	/// Drop the viewer of `media` node `node` of surface `key` of pane
	/// `pane`, whose slot went ([`surface_media::unmount`]).
	Unmedia {
		/// The pane.
		pane: u64,
		/// The surface.
		key:  SurfaceId,
		/// The `media` node.
		node: String,
	},
	/// Surface `key` of pane `pane` is gone: what its `media` slots kept
	/// goes with it ([`surface_media::forget`]).
	Gone {
		/// The pane.
		pane: u64,
		/// The surface.
		key:  SurfaceId,
	},
	/// Pane `pane`'s screen surface view failed: its crashed page fills the
	/// pane and takes its keys ([`super::stage::focus_grid`]).
	Crashed {
		/// The pane.
		pane: u64,
	},
	/// Pane `pane`'s hibernated transcript scrolled to cold chunk `chunk`
	/// of its paged `main`, not loaded yet
	/// ([`crate::session::Session::request_surface_chunk`]).
	NeedSurfaceChunk {
		/// The pane.
		pane:  u64,
		/// The chunk.
		chunk: u32,
	},
	/// A control of pane `pane`'s hibernated surface was used (a button, a
	/// chip, a picker row): the pane wakes and its program hears `event`
	/// once it runs again.
	WakeWithAction {
		/// The pane.
		pane:  u64,
		/// The surface's event (`{"ev": "action", …}`).
		event: Value,
	},
	/// A hibernated surface's internal widget handler mutated the composer
	/// draft locally; persist it to the screen and wake queue.
	KeepDraft {
		/// The pane whose composer draft changed.
		pane: u64,
	},
}

/// Whether hibernated surface event `event` is the user acting on a
/// control, which wakes the pane ([`Ask::WakeWithAction`]); the rest
/// (edits, scrolls, focus) are the view's own and need no program.
fn wakes(event: &Value) -> bool {
	matches!(
		event.get("ev").and_then(Value::as_str),
		Some("action" | "submit" | "change" | "activate" | "select")
	)
}

/// Whether `event` of surface `key` presses its prompt composer's Send.
fn sends(surfaces: &stencil_term::Surfaces, key: SurfaceId, event: &Value) -> bool {
	event.get("ev").and_then(Value::as_str) == Some("action")
		&& event
			.get("id")
			.and_then(Value::as_str)
			.and_then(|id| surfaces.get(key)?.doc().get(id))
			.is_some_and(|node| node.role() == Some("omp.composer.send"))
}

/// The ask of a media output of surface `key` of pane `pane`
/// ([`Output::Media`], [`Output::Unmedia`]); `None` for any other output.
fn media_ask(pane: u64, key: SurfaceId, out: Output) -> Option<Ask> {
	match out {
		Output::Media { node, el, path, rev, link } => {
			Some(Ask::Media { pane, key, node, el, path, rev, link })
		},
		Output::Unmedia { node } => Some(Ask::Unmedia { pane, key, node }),
		_ => None,
	}
}

/// The file link of the row a lens's `activate` `event` names (a list's
/// item node, or a table's row): the last in the row's `label` (a rename's
/// new path), else the first anywhere in the row. `None` for any other
/// event and a row that names no file.
fn activated_file(doc: &stencil_term::Document, event: &Value) -> Option<String> {
	/// The file hrefs of the spans in `v` in order: `file://` URLs and paths
	/// as written (`~/notes`, [`crate::pathlink::linked`]).
	fn files(v: &Value, out: &mut Vec<String>) {
		match v {
			Value::Object(o) => {
				if let Some(href) = o.get("href").and_then(Value::as_str)
					&& (href.starts_with("file://") || crate::pathlink::linked(href).is_some())
				{
					out.push(href.to_owned());
				}
				o.values().for_each(|v| files(v, out));
			},
			Value::Array(a) => a.iter().for_each(|v| files(v, out)),
			_ => {},
		}
	}
	if event.get("ev").and_then(Value::as_str) != Some("activate") {
		return None;
	}
	let item = event.get("item").and_then(Value::as_str)?;
	let row = match doc.get(item) {
		Some(node) if node.kind() == stencil_term::Kind::Item => node.props(),
		_ => doc
			.get(event.get("id").and_then(Value::as_str)?)?
			.prop("rows")?
			.as_array()?
			.iter()
			.find(|r| r.get("id").and_then(Value::as_str) == Some(item))?
			.as_object()?,
	};
	let mut found = Vec::new();
	if let Some(label) = row.get("label") {
		files(label, &mut found);
	}
	if let Some(last) = found.pop() {
		return Some(last);
	}
	row.values().for_each(|v| files(v, &mut found));
	found.into_iter().next()
}

/// The measured cell of `grid` and its face's advance
/// ([`tern_surface::Env::advance`]), else the `other` grid's ([`Cx::cell`]),
/// else the pty's whole-pixel cell of
/// `screen` as wide as the advance: `--sf-cw` widths must hold as many
/// glyphs as they count.
fn cell(
	grid: &Grid,
	screen: &stencil_term::Screen,
	other: Option<stencil_termview::Cell>,
) -> (Size, f32) {
	grid.cell().or(other).map_or_else(
		|| {
			let c = screen.cell_size();
			(Size::new(px(c.width), px(c.height)), px(c.width))
		},
		|cell| (cell.size(), cell.advance()),
	)
}

/// The folded chat label, keeping omp's title glyph separate from its text.
pub(super) fn caption<'a>(pane: &crate::session::Pane, label: &'a str) -> Caption<'a> {
	use super::deck::Mark;
	use crate::session::mark;

	let (glyph, title) = if mark::Mark::of(label).is_some() {
		label.split_once(' ').unwrap_or(("", label))
	} else {
		("", label)
	};
	let state = if pane.state() == Some(State::Working) {
		Some(CaptionState::Working)
	} else {
		match Mark::for_composer(pane) {
			Some(Mark::Failed) => Some(CaptionState::Failed),
			Some(Mark::Waiting) => None,
			Some(Mark::Done) => Some(CaptionState::Finished),
			_ => Some(CaptionState::Idle),
		}
	};
	Caption { title, glyph, state }
}

/// What a view of `surfaces` in pane `pane` syncs and fits with, its composer
/// still open while its fold is `held` ([`Keys::hold_fold`]).
fn env<'a>(
	surfaces: &'a stencil_term::Surfaces,
	window: &'a Cx,
	pane: &'a PaneCx<'a>,
	(cell, advance): (Size, f32),
	held: bool,
	now: f64,
) -> Env<'a> {
	let cx = &window.look;
	Env {
		surfaces,
		dark: cx.dark,
		reduce_motion: cx.reduce_motion,
		font: cx.font,
		ui_font: cx.ui_font,
		cell,
		advance,
		now,
		visible: cx.hidden.is_none(),
		sized_headings: cx.sized_headings,
		theme_markdown: cx.theme_markdown,
		split_diffs: cx.split_diffs,
		plain_ask: cx.plain_ask,
		tab_width: cx.tab_width,
		fold_work: cx.fold_work,
		fold_finished: cx.fold_finished,
		expand_thoughts: cx.expand_thoughts,
		thought_lines: cx.thought_lines,
		wrap_code: cx.wrap_code,
		chat: cx.chat,
		chat_width: cx.chat_width,
		times: cx.times,
		intro: cx.intro.unwrap_or_else(|| random_intro(pane.id)),
		settings_window: cx.settings_window,
		focused: pane.focused,
		// Summon's card is its chat: it never folds it into a pill.
		fold_unfocused: cx.fold_unfocused && !cx.compact && !held,
		window_focused: cx.window_focused,
		phone: cx.phone,
		compact: cx.compact,
		caption: pane.caption,
		place: pane.place.map_or_default(|p| tern_surface::Place {
			label: &p.label,
			path:  &p.path,
			icon:  p.icon,
		}),
		dir: pane.dir.to_str().unwrap_or_default(),
		tags: tern_surface::Tags {
			profile: pane.profile,
			pull:    pane.pull.map(|p| tern_surface::Pull {
				number: p.number,
				url:    &p.url,
				title:  &p.title,
			}),
			git:     pane.git,
		},
		native_editing: cx.native_editing,
		markdown_composer: cx.markdown_composer,
		plain_links: cx.plain_links,
		run_code: pane.run_code,
		native_output: cx.native_output,
		// A chat's Markdown images: the pane's directory, its host's files
		// through its hub ([`crate::view::notebook::fetch_images`]), `data:`
		// URIs and addresses; the window's cache decodes them off the UI
		// thread.
		images: Some(window.images.resolver(pane.id, pane.dir.clone(), None)),
		images_version: window.images.revision(),
		attach: cx.touch_client && pane.attach,
		// The draft editor stands over the tab as a glimpse does: the
		// phone, which has no glimpses, keeps the composer's own.
		draft_editor: !cx.phone,
		web: window.route(pane.id),
	}
}

impl Views {
	/// Notes whether the pane has the keys, for the frame at hand and, once
	/// that is laid out under `owner`, for the next one, which a fold held
	/// till then ([`Keys::hold_fold`]) needs. Out of sight nothing is held.
	fn follow_keys(&self, ui: &mut Document, owner: NodeId, cx: &Cx, pane: &PaneCx<'_>) {
		let synced = pane.focused;
		if self.keys.get().synced == synced {
			return;
		}
		let shown = cx.look.hidden.is_none() && ui.contains(owner);
		self
			.keys
			.update(|keys| Keys { synced, drawn: if shown { keys.drawn } else { synced } });
		if shown {
			let keys = Rc::clone(&self.keys);
			ui.after_layout(owner, move |ui| {
				keys.update(|keys| Keys { drawn: keys.synced, ..keys });
				let now = ui.now;
				ui.wake_at(now);
			});
		}
	}

	/// A render or the stage clock can be first to draw a new mirror.
	pub(super) fn take_replay(&mut self, pane: &mut crate::session::Pane) {
		self.wake_queue = pane.preview_queue();
		if let Some(draft) = pane.wake_draft.take() {
			self.wake_draft = Some(draft);
		}
	}

	/// Mounts views for new surfaces, drops those of gone ones and diffs
	/// every view with its document ([`View::sync`]); true when any DOM
	/// changed.
	fn sync(
		&mut self,
		ui: &mut Document,
		grid: &mut Grid,
		term: &mut Terminal,
		cx: &Cx,
		pane: &PaneCx<'_>,
	) -> bool {
		// Its documents are on their way ([`Session::outline_pane`]).
		if term.screen().is_outline() {
			return false;
		}
		// The link to a remote program is lost: its fields keep what is typed
		// as drafts until it is back ([`View::set_offline`]).
		let offline = term.input_held();
		let screen = term.screen();
		let surfaces = screen.surfaces();
		let stand_in = surfaces.stand_in();
		// Keep the inline chat, composer included, through a multi-frame open.
		let waiting = stand_in.filter(|s| !s.drawn).map(|s| s.screen);
		let stand_in = stand_in.filter(|s| s.drawn);
		let switching = stand_in != self.stand_in;
		let live_id = surfaces.live_id();
		let mut wake_draft = self.wake_draft.take();
		let transferring = grid.chat_transition(screen);
		if grid.follows() {
			self.reading = None;
		}
		let reading = self.reading.take_if(|_| transferring);
		let paragraph = reading.as_ref().and_then(|r| r.paragraph(ui));
		grid.set_underlap(cx.look.chat.underlap());
		grid.set_docking(cx.look.chat.docking());
		let mut changed = false;
		// Keep handle order across removals, so an unchanged transcript is
		// one ordered pass, not a search through all older blocks per view.
		for gone in self.mounted.extract_if(.., |m| {
			surfaces
				.get(m.key)
				.is_none_or(|s| surfaces.covers(s) != m.cover)
		}) {
			let key = gone.key;
			let unmedia = gone.view.unmount(ui);
			self.parted.extend(
				gone
					.held
					.into_iter()
					.chain(unmedia)
					.filter_map(|out| media_ask(pane.id, key, out)),
			);
			for (_, copy) in gone.copies {
				// A copy's media slots stay empty: it tells the host nothing.
				drop(copy.unmount(ui));
			}
			if surfaces.get(key).is_none() {
				self.parted.push(Ask::Gone { pane: pane.id, key });
			}
			if !gone.cover {
				grid.drop_block(ui, key);
			}
			changed = true;
		}
		// Laid out before the views sync: a screen surface's first `reveal`
		// scrolls its `main`, which a cover out of layout can't.
		let page = surfaces.page().map(stencil_term::Surface::key);
		if self.page.map(|p| p.key) != page {
			self.page = page.map(|key| Page { key, drawn: None, shown: false });
		}
		grid.set_cover(ui, self.cover());
		let cell = cell(grid, screen, cx.cell);
		self.follow_keys(ui, grid.root(), cx, pane);
		let held = self.keys.get().hold_fold();
		let mut environment = None;
		let tail = surfaces
			.iter()
			.rfind(|surface| !surfaces.covers(surface) && Some(surface.key()) != waiting)
			.map(|surface| surface.key());
		let mut at = 0;
		let mut carry = false;
		for surface in surfaces.iter() {
			let key = surface.key();
			let cover = surfaces.covers(surface);
			if self.mounted.get(at).is_none_or(|m| m.key != key) {
				if Some(key) == waiting {
					continue;
				}
				// A page's dock and overlays live in the cover with it: the
				// pane's dock and layer hold the inline surface's, hidden
				// with the rest of it while covered. A screen surface standing
				// in for the inline one draws where it does.
				let (main, dock, layer) = if cover {
					(grid.cover(), grid.cover(), grid.cover())
				} else {
					(grid.block(ui, key), grid.dock(), grid.layer())
				};
				if !cover && surface.mode() == SurfaceMode::Block {
					tern_plugins::replica::slots::register(
						ui,
						main,
						tern_plugins::replica::slots::Slot::Lens,
						main,
					);
				}
				let mut view = View::mount(ui, Hosts { main, dock, layer });
				// A transcript the pane first shows fills in over frames; a
				// page fills unseen at once ([`Page`]).
				view.pace(!cover);
				// The touch client warms no pane up ([`super::stage`]).
				if cx.look.touch_client {
					view.open_cold(ui, surface, cover, self.in_sight);
				}
				// The pane's notes reach it at the next [`Views::sync_notes`].
				self.notes_rev = None;
				let mut m = Mounted {
					key,
					view,
					cover,
					under: false,
					seq: 0,
					reveal: 0,
					unfocused: (surface.doc().epoch().instance(), surface.unfocused()),
					copies: Vec::new(),
					held: Vec::new(),
					send: None,
					fitted: None,
					remark: false,
					marked: None,
					ancestors_epoch: None,
					has_ancestors: false,
				};
				// Thumbnails already showing the pane (a level open while
				// the program opens a surface) copy it too: a screen one
				// covers them along with the pane.
				for mirror in grid.mirrors().to_vec() {
					copy(ui, grid, &mut m, mirror);
				}
				self.mounted.insert(at, m);
			}
			let m = &mut self.mounted[at];
			at += 1;
			if let Some(why) = cx.look.hidden {
				m.view.pace_hidden(why == Hidden::Warm);
			}
			m.view.set_offline(offline, ui.now);
			// A surface that closed under held input (its host was lost) shows
			// what its document has.
			match &self.wake_queue {
				Some(queue) if Some(key) == live_id => {
					queue.with_preview(|draft| m.view.queued(ui, surface, draft));
				},
				_ => m.view.queued(ui, surface, None),
			}
			let resumed = transferring && Some(key) == surfaces.active_inline_id();
			if (switching || resumed) && Some(key) == tail && surface.chat() {
				m.view.switch_chat(ui, surface);
			}
			// A stage draw and its clock can share the same application of
			// the document. Each block retains its own revision: a changed
			// sibling does not rebuild the environment for an idle view.
			let host = m.view.main_region();
			let pending = wake_draft.is_some() || cx.stage_tick.is_none() || m.view.sync_pending();
			let mut apply = |ui: &mut Document, _: NodeId| {
				let env =
					environment.get_or_insert_with(|| env(surfaces, cx, pane, cell, held, ui.now));
				let mut drawn = m.view.sync(ui, surface, env);
				if Some(key) == live_id
					&& let Some(draft) = wake_draft.take()
					&& surface
						.doc()
						.get(&draft.node)
						.is_some_and(|n| surface.doc().node_epoch(n) == draft.epoch)
					&& m.view.replayed(*draft)
				{
					drawn |= m.view.sync(ui, surface, env);
				}
				m.remark |= drawn;
				changed |= drawn;
			};
			let applied = ui.memo::<View, _>(
				host,
				(
					cx.stage_tick,
					ui.now,
					cx.inputs(pane.id),
					(pane.focused, held, pane.place.is_some(), pane.run_code, pane.attach),
					cell,
					screen.version(),
					surfaces.blob_version(),
					(surface.doc().epoch(), surface.sheets_version(), surface.is_open()),
				),
				&mut apply,
			);
			if !applied && pending {
				apply(ui, host);
			}
			if resumed
				&& let Some(reading) = &reading
				&& let Some((index, offset)) = m.view.block_item(surface, reading)
			{
				// Even the same surface key can remount during sync.
				grid.resume_item(m.view.main_region(), index, offset, paragraph);
			}
			let doc = surface.doc();
			let dock = doc.get("dock");
			let dock_epoch = dock.map(|d| doc.subtree_epoch(d));
			if m.ancestors_epoch != dock_epoch {
				m.ancestors_epoch = dock_epoch;
				m.has_ancestors = dock.is_some_and(|d| has_exit_action(doc, d));
			}
			let under = stand_in.is_some_and(|s| s.inline == key);
			if under != m.under {
				m.under = under;
				// The keys in its cards would stay on a strip no longer shown.
				carry |= under && m.view.tray_focused(ui);
				m.view.set_hidden(ui, under);
				for (_, copy) in &m.copies {
					copy.set_hidden(ui, under);
				}
				if !under {
					m.view.returned();
				}
				changed = true;
			}
		}
		let inline = tail.and_then(|key| surfaces.get(key));
		// A hibernated session surface keeps its dock as the live one does:
		// its composer still edits, only no working row pulses.
		let live_inline = inline.filter(|s| {
			s.mode() == SurfaceMode::Inline
				&& match s.state() {
					SurfaceState::Live => Some(s.key()) == live_id,
					SurfaceState::Hibernated => Some(s.key()) == surfaces.active_inline_id(),
					_ => false,
				}
		});
		let edited = editing_id(surfaces);
		let dock = inline
			.map(|s| (s.key(), s.doc().epoch(), ui.structure_generation(), live_inline.is_some()));
		ui.memo::<Grid, _>(grid.dock(), dock, |ui, _| {
			let live = inline.and_then(|s| {
				let at = self
					.mounted
					.binary_search_by_key(&s.key(), |m| m.key)
					.ok()?;
				Some((&self.mounted[at].view, s))
			});
			grid.set_floor(live.and_then(|(view, s)| view.floor(ui, s)));
			grid.set_slot(live.and_then(|(view, _)| view.slot(ui)));
			grid.suppress_scrollbar(live_inline.is_some_and(View::empty_chat));
		});
		// The IME composition in the grid's field draws in the edited view's
		// focused editor, at the caret the field sits at ([`Self::place_caret`]).
		let preedit = grid.composition(ui).cloned();
		for m in &mut self.mounted {
			m.view
				.compose(ui, preedit.as_ref().filter(|_| Some(m.key) == edited));
		}
		self.hold_folds(ui, grid);
		// Another chat shows in the pane (a subagent's in place of the
		// session's, or the session's back): it opens at its end.
		if switching {
			self.stand_in = stand_in;
			grid.scroll_to_end(ui, term);
		}
		// The chat standing in takes them in its own cards, else its composer,
		// unless it already focused a field of its own as it synced.
		let stranded = |ui: &Document| {
			ui.focused().is_none_or(|f| {
				ui.inclusive_ancestors(f)
					.any(|a| ui.has_class(a, "sf-hidden"))
			})
		};
		if carry && stranded(ui) {
			// The composer first: the cards give the keys back to where they
			// were.
			ui.blur();
			grid.focus(ui);
			if let Some(m) = stand_in.and_then(|s| self.mounted.iter_mut().find(|m| m.key == s.screen))
			{
				m.view.enter_tray(ui);
			}
		}
		changed
	}

	/// The pane drew with `cx`: in sight, what starts in it from now on
	/// starts as the user watches.
	pub(super) const fn enter(&mut self, cx: &Cx) {
		self.in_sight |= cx.look.hidden.is_none();
	}

	/// The pane went out of sight: what starts in it until it shows again
	/// started unseen.
	pub(super) const fn leave(&mut self) {
		self.in_sight = false;
	}

	/// Lets the grid go of the content's end where the user opened a fold
	/// ([`View::hold_fold`]). A cover scrolls itself.
	fn hold_folds(&self, ui: &mut Document, grid: &mut Grid) {
		for m in self.mounted.iter().filter(|m| !m.cover) {
			m.view.hold_fold(ui, grid);
		}
	}

	/// Whether a fold the user flipped still settles in a view shown.
	pub(super) fn folding(&self) -> bool {
		self.mounted.iter().any(|m| !m.under && m.view.folding())
	}

	/// Fits the views to the laid-out frame ([`View::fit`]): every view,
	/// or with `moved` only those whose part of their block shown changed
	/// since their last fit (a draw of the grid scrolled them), and reads
	/// the marks of the views drawn, scrolled or measured anew since (their
	/// extents moved: marks read off an earlier layout would stay on heights
	/// already gone). True when the marks changed: the grid draws its track
	/// again.
	fn fit(
		&mut self,
		ui: &mut Document,
		grid: &mut Grid,
		term: &Terminal,
		cx: &Cx,
		pane: &PaneCx<'_>,
		moved: bool,
	) -> bool {
		let screen = term.screen();
		let surfaces = screen.surfaces();
		let cell = cell(grid, screen, cx.cell);
		let held = self.keys.get().hold_fold();
		let mut marked = false;
		let mut environment = None;
		// Back in sight since the program heard the pane went: a window the
		// output meanwhile moved off what a view holds fills in over frames.
		let back = cx.look.hidden.is_none() && self.told.is_some_and(|(.., shown)| !shown);
		for m in &mut self.mounted {
			let Some(surface) = surfaces.get(m.key).filter(|_| !m.under) else {
				continue;
			};
			let measured = if m.cover {
				None
			} else {
				grid.block_view(m.key)
			};
			if !moved || measured != m.fitted {
				let env =
					environment.get_or_insert_with(|| env(surfaces, cx, pane, cell, held, ui.now));
				if back {
					m.view.returned();
				}
				m.remark |= m.view.fit(ui, surface, env);
			}
			if m.cover {
				m.fitted = measured;
				continue;
			}
			let revision = m.view.items_revision(ui);
			// The scrollbar's minimap: the transcript's prompts, read off
			// the same layout as the track is drawn by.
			if m.remark || m.fitted != measured || m.marked != revision {
				if surface.chat()
					&& surface.has_dock()
					&& !grid.follows()
					&& let Some((top, _)) = measured
				{
					self.reading = m.view.reading_at(ui, surface, top, self.reading.take());
				}
				m.remark = false;
				m.marked = revision;
				if let Some(marks) = m.view.marks(ui, surface) {
					grid.set_marks(m.key, marks);
					marked = true;
				}
			}
			m.fitted = measured;
		}
		marked
	}

	/// Reserves the grid's aside ([`Grid::set_aside`]) for a settings sheet
	/// docked in the live inline surface's layer: the grid (and the
	/// program) narrow beside it at the pane's right edge.
	fn reserve(&self, ui: &mut Document, grid: &mut Grid, term: &Terminal, cx: &Cx) {
		let covered = term.screen().surfaces().page().is_some();
		let aside = !covered && self.live(term).is_some_and(View::aside);
		grid.set_aside(ui, aside.then_some(cx.look.aside));
	}

	/// After the grid drew: acknowledges the frames now on screen, tells
	/// the program about size and visibility changes, handles `reveal`
	/// requests and collects what the views asked for.
	fn after_draw(
		&mut self,
		ui: &mut Document,
		grid: &mut Grid,
		term: &mut Terminal,
		pane: &PaneCx<'_>,
		cx: &Cx,
		asks: &mut Vec<Ask>,
	) {
		asks.append(&mut self.parted);
		if self.mounted.is_empty() && term.screen().surfaces().live_id().is_none() {
			return;
		}
		let checkout = pane.checkout;
		let (pane, dir) = (pane.id, pane.dir.as_path());
		// No program runs to hear the views: what they send waits for the
		// wake ([`Ask::WakeWithAction`]).
		let sleeping = asleep(term.screen().surfaces());
		let handing_over = term.deferring_input();
		let mut reveals = Vec::new();
		let mut events = Vec::new();
		let mut typed = String::new();
		let mut escape = false;
		let mut presses = Vec::new();
		for m in &mut self.mounted {
			let Some(surface) = term.screen().surfaces().get(m.key) else {
				continue;
			};
			let (open, seq, hibernated) = (surface.is_open(), surface.seq(), surface.is_hibernated());
			let unacked = surface.unacked();
			// A command block's program has exited (or never listened): its
			// view's events go to the plugin whose lens shows it, if any.
			let block = surface.mode() == SurfaceMode::Block;
			let canvas = surface.role() == Some("plugin.tern.canvas");
			let plugin_lens = block
				&& surface
					.role()
					.is_some_and(|role| role.starts_with("lens.plugin."));
			if hibernated && m.view.take_local_draft_dirty() {
				asks.push(Ask::KeepDraft { pane });
			}
			if let Some(r) = surface.reveal()
				&& r.serial > m.reveal
			{
				m.reveal = r.serial;
				reveals.push((m.key, r.id.clone(), None, r.at));
			}
			// A modal picker clears editor focus but receives the program's
			// keys itself. Continue typing into its search without raising a
			// keyboard that was down when the picker opened.
			// A document read anew (a restore, a reconnect) counts from its
			// own start: what it counted was before this view saw it.
			let unfocused = (surface.doc().epoch().instance(), surface.unfocused());
			if unfocused != m.unfocused {
				let ended = unfocused.0 == m.unfocused.0 && unfocused.1 > m.unfocused.1;
				m.unfocused = unfocused;
				if ended && open && !m.view.picker_search(ui) {
					asks.push(Ask::EndTyping { pane });
				}
			}
			m.seq = seq;
			if unacked {
				let key = m.key;
				term.respond(|s| s.surface_rendered(key, seq));
			}
			// The link to the program is lost: a click now acts on a frame it
			// may no longer show (a confirmation it already withdrew), and it
			// would land unasked once the link is back (tern-sdk#375). Send
			// acts on the user's own draft instead: it waits, once however
			// often it is pressed, and goes after the draft's edits if the
			// composer still offers it. A program lost for good gets none
			// ([`Views::drop_input`]).
			let stale = term.input_held();
			let lost = term.screen().surfaces().lost();
			let waits = stale || m.view.unsent();
			let send = if waits {
				None
			} else {
				m.send
					.take()
					.filter(|event| sends(term.screen().surfaces(), m.key, event))
			};
			let outs = m.held.drain(..).chain(m.view.take());
			for out in outs.chain(send.map(Output::Event)) {
				match out {
					Output::Event(event)
						if waits && !lost && sends(term.screen().surfaces(), m.key, &event) =>
					{
						m.send = Some(event);
					},
					Output::Event(_) if stale => {},
					// Clicks, and splits let go of (`change`), go to the
					// canvas's owner.
					Output::Event(event) if canvas => {
						let ev = event.get("ev").and_then(Value::as_str);
						if matches!(ev, Some("action" | "change")) {
							asks.push(Ask::Canvas { pane, event });
						}
					},
					Output::Event(event) if plugin_lens => {
						asks.push(Ask::Block { pane, key: m.key, event });
					},
					Output::Event(event) if hibernated => {
						if wakes(&event) {
							asks.push(Ask::WakeWithAction { pane, event });
						}
					},
					// An authentication choice or other prerequisite is live
					// already. Only the composer's own controls wait behind it.
					Output::Event(event) if handing_over && !block && wakes(&event) => {
						let composer = term.screen().surfaces().get(m.key).is_some_and(|s| {
							event
								.get("id")
								.and_then(Value::as_str)
								.and_then(|id| s.doc().get(id))
								.is_some_and(|target| part::in_prompt_composer(s.doc(), target))
						});
						if composer {
							asks.push(Ask::WakeWithAction { pane, event });
						} else {
							events.push(event);
						}
					},
					// A built-in lens's row activated (a double click, a tap on
					// the phone): one that names a file opens it as ⌘-clicking
					// its path does.
					Output::Event(event) if block => {
						if let Some(target) = term
							.screen()
							.surfaces()
							.get(m.key)
							.and_then(|s| activated_file(s.doc(), &event))
						{
							asks.push(Ask::OpenRow { pane, target });
						}
					},
					Output::Event(event) => events.push(event),
					// Typing a field kept until its program could read it.
					Output::Typed(text) if open && !block => typed.push_str(&text),
					Output::Typed(_) => {},
					// A press outside a panel that closes on one.
					Output::Escape if open && !block => escape = true,
					Output::Escape => {},
					// A touch control pressing the program's keys.
					Output::Press(keys) if open && !block => presses.extend(keys),
					Output::Press(_) => {},
					// A transcript's crashed page leaves the keys at the prompt.
					Output::Crashed if m.cover => asks.push(Ask::Crashed { pane }),
					Output::Crashed => {},
					Output::Reveal { id, span, at } => reveals.push((m.key, id, span, at)),
					Output::Copy { text, node } => {
						// It shows where it came from, as a copied selection does.
						if let Some(rect) = node.and_then(|id| m.view.rect(ui, &id)) {
							grid.flash_copied_at(ui, rect);
						}
						asks.push(Ask::Copy(text));
					},
					Output::Open { target, mods } => asks.push(Ask::Open { pane, target, mods }),
					Output::OpenOutputPath { cwd, paths, mods, owner } => {
						asks.push(Ask::OpenOutputPath { pane, cwd, paths, mods, owner });
					},
					Output::OpenCommit { hash } => asks.push(Ask::OpenCommit { pane, hash }),
					Output::ReviewChanges => asks.push(Ask::ReviewChanges { pane }),
					Output::MoveSession => asks.push(Ask::MoveSession { pane }),
					Output::ShowInFiles(path) => asks.push(Ask::ShowInFiles { pane, path }),
					Output::Paged => asks.push(Ask::Paged),
					Output::Compose => asks.push(Ask::Compose { pane }),
					Output::Attach { anchor } => asks.push(Ask::Attach { pane, anchor }),
					Output::EditDraft => asks.push(Ask::EditDraft { pane }),
					Output::Pasted { text, card } => {
						let card = card.and_then(|id| {
							let sf = term
								.screen()
								.surfaces()
								.get(m.key)
								.filter(|s| s.is_open() && s.listens())
								.map(|s| s.id().to_owned())?;
							Some((sf, id))
						});
						asks.push(Ask::Pasted { pane, text, card });
					},
					Output::ReadFile { id, path, limit } => {
						asks.push(Ask::ReadFile { pane, key: m.key, id, path, limit });
					},
					Output::StatFile { id, path } => {
						asks.push(Ask::StatFile { pane, key: m.key, id, path });
					},
					Output::ReadCommit { id, hash } => {
						asks.push(Ask::ReadCommit { pane, key: m.key, id, hash });
					},
					Output::Note { owner, id, act } => asks.push(Ask::Note { pane, owner, id, act }),
					Output::Diagram(source) => asks.push(Ask::Diagram(source)),
					Output::Figure { svg, source } => asks.push(Ask::Figure { svg, source }),
					Output::Model { figure } => {
						if let Some((lang, source)) = stencil_model::fence_source(ui, figure) {
							asks.push(Ask::Model { lang, source });
						}
					},
					Output::Zoom { images, at } => {
						let shots = images
							.into_iter()
							.map(|z| lightbox::Shot {
								bytes:  z.bytes,
								name:   z.name,
								href:   z.href,
								source: None,
							})
							.collect();
						asks.push(Ask::Zoom { shots, at });
					},
					// A surface the program closed takes no drawing back: the
					// picture only shows large.
					Output::Annotate { node, blob, name } => {
						let surfaces = term.screen().surfaces();
						let Some(bytes) = surfaces.blob(&blob).map(|b| b.shared()) else {
							continue;
						};
						let sf = surfaces
							.get(m.key)
							.filter(|s| s.is_open() && s.listens())
							.map(|s| s.id().to_owned());
						asks.push(if let Some(sf) = sf {
							Ask::Annotate {
								target: super::annotate::Target { pane, sf, node },
								bytes,
								name,
							}
						} else {
							let shot = lightbox::Shot { bytes, name, href: None, source: None };
							Ask::Zoom { shots: vec![shot], at: 0 }
						});
					},
					// A chat's Markdown image, as its `md` resolved it (`env`).
					Output::Image { src, name } => {
						if let Some(shot) = cx.images.shot(pane, dir, None, &src, &name) {
							asks.push(Ask::Zoom { shots: vec![shot], at: 0 });
						}
					},
					Output::Run { id, shell, code, cwd } => {
						asks.push(Ask::Run { pane, key: m.key, id, shell, code, cwd });
					},
					Output::Stop(id) => asks.push(Ask::Stop { pane, key: m.key, id }),
					Output::Forget(id) => asks.push(Ask::Forget { pane, key: m.key, id }),
					out @ (Output::Media { .. } | Output::Unmedia { .. }) => {
						asks.extend(media_ask(pane, m.key, out));
					},
					Output::Menu { node, item, x, y, items, from } => {
						asks.push(Ask::Menu { pane, key: m.key, node, item, x, y, items, from });
					},
					Output::FieldMenu { x, y } => asks.push(Ask::FieldMenu { pane, x, y }),
					Output::Haptic(h) => asks.push(Ask::Haptic(h)),
				}
			}
			// A hibernated transcript pages its cold chunks: those its
			// window reaches come from the daemon, those far behind it go,
			// leaving their measured heights.
			if hibernated {
				let Some(paged) = term
					.screen()
					.surfaces()
					.get(m.key)
					.filter(|s| s.paged().is_some())
				else {
					continue;
				};
				let evictable = m.view.evictable_chunks(ui, paged);
				asks.extend(
					m.view
						.needed_chunks(ui, paged)
						.into_iter()
						.map(|chunk| Ask::NeedSurfaceChunk { pane, chunk }),
				);
				for (chunk, height) in evictable {
					term
						.screen_mut()
						.evict_surface_chunk(m.key, chunk, Some(height));
				}
			}
		}
		let screen = term.screen();
		let cell = screen.cell_size();
		let told = (screen.cols(), (cell.width, cell.height), cx.look.hidden.is_none());
		if self.told != Some(told)
			&& let Some(sf) = screen.surfaces().live().map(|s| s.id().to_owned())
		{
			let was = self.told;
			self.told = Some(told);
			let (cols, (w, h), visible) = told;
			// A daemon's pane, which other windows may show at other sizes,
			// hears its size from the daemon: the one it gives the program.
			if was.is_none_or(|(c, size, _)| (c, size) != (cols, (w, h)))
				&& !term.far_end_sizes_surfaces()
			{
				events.push(
					json!({"ev": "resize", "sf": sf, "cols": cols, "cell": {"w": w, "h": h}, "visible": visible}),
				);
			}
			// A daemon of the sight level tells it whether any window shows it.
			if was.is_some_and(|(.., v)| v != visible) && term.sight() != stencil_term::Sight::FarEnd {
				events.push(json!({"ev": "visible", "sf": sf, "visible": visible}));
			}
		}
		// The program hears whether the window reads and shows its checkout:
		// while it does, the program's own git and pull-request reads stand
		// down, and they come back when it stops. A daemon showing the pane
		// in several windows tells it what the window its sizes come from
		// says, else this window tells it.
		if let Some(live) = screen.surfaces().live() {
			let told = Some((live.key(), checkout));
			let sf = (self.checkout_told != told).then(|| live.id().to_owned());
			self.checkout_told = told;
			if !term.tell_checkout(checkout)
				&& let Some(sf) = sf
			{
				events.push(json!({"ev": "checkout", "sf": sf, "shown": checkout}));
			}
		}
		if sleeping {
			events.clear();
		}
		if !typed.is_empty() {
			term.write(typed.as_bytes());
		}
		if escape {
			let _ = term.press(stencil_term::Key::Escape, stencil_term::Mods::EMPTY);
		}
		for key in presses {
			let _ = term.press(key, stencil_term::Mods::EMPTY);
		}
		if !events.is_empty() {
			term.respond(|s| {
				for event in &events {
					s.surface_event(event);
				}
			});
			for event in events {
				self.hear(event);
			}
		}
		for (key, id, span, at) in reveals {
			self.reveal(ui, grid, term, key, &id, span, match at {
				RevealAt::Start => Align::Start,
				RevealAt::End => Align::End,
				RevealAt::Nearest => Align::Nearest,
			});
		}
		self.warm(ui, grid);
	}

	/// What the cover does over the pane ([`Page`]).
	const fn cover(&self) -> Cover {
		match self.page {
			None => Cover::Off,
			Some(Page { shown: true, .. }) => Cover::On,
			Some(_) => Cover::Warming,
		}
	}

	/// Shows the page over the pane once its view drew a frame of the
	/// program's and holds the whole window a committed layout wants (the
	/// blocks a fit mounted are measured as the frame's layout batch
	/// commits, and their heights may move the window:
	/// [`stencil_ui::Document::frame_layout_pending`]), or [`WARM_MS`] after
	/// that frame; from then on its view paces fills as a transcript's does.
	/// Until then it asks for frames.
	fn warm(&mut self, ui: &mut Document, grid: &mut Grid) {
		let Some(page) = self.page.as_mut().filter(|p| !p.shown) else {
			return;
		};
		let Some(m) = self
			.mounted
			.iter_mut()
			.find(|m| m.key == page.key && m.cover && m.seq > 0)
		else {
			return;
		};
		let now = ui.now;
		let since = *page.drawn.get_or_insert(now);
		let whole = !ui.frame_layout_pending() && !m.view.window_pending(ui);
		if !whole && now - since < WARM_MS {
			ui.wake_at(now);
			return;
		}
		tracing::debug!(waited = now - since, whole, "page shown");
		page.shown = true;
		m.view.pace(true);
		grid.set_cover(ui, Cover::On);
		ui.wake_at(now);
	}

	/// Scrolls the pane so node `id` of surface `key` shows, or the part
	/// `span` (top, height down its box) of it, placed by `align`; nothing
	/// while the node is not mounted (virtualized away).
	fn reveal(
		&self,
		ui: &mut Document,
		grid: &mut Grid,
		term: &mut Terminal,
		key: SurfaceId,
		id: &str,
		span: Option<(f32, f32)>,
		align: Align,
	) {
		let Some((top, h)) = self.offset(ui, term, key, id) else {
			return;
		};
		let (top, h) = span.map_or((top, h), |(at, h)| (top + at, h));
		grid.reveal(ui, term, Target::Block { key, top, h }, align);
	}

	/// Node `id`'s (top, height) inside surface `key`'s block (px): exact
	/// when drawn, else its view's estimate (it may be virtualized away).
	pub fn offset(
		&self,
		ui: &mut Document,
		term: &Terminal,
		key: SurfaceId,
		id: &str,
	) -> Option<(f32, f32)> {
		let m = self.mounted.iter().find(|m| m.key == key && !m.cover)?;
		let surface = term.screen().surfaces().get(key)?;
		m.view.offset(ui, surface, id)
	}

	/// Keeps continuous motion on the repaint grid, or requests the next
	/// display frame with no grid. Discrete changes keep their deadlines
	/// even when one is closer than the next grid step.
	fn tick(&mut self, ui: &mut Document) -> bool {
		let now = ui.now;
		let mut next: Option<f64> = None;
		// A view hidden under a stand-in shows no motion till it returns.
		for m in self.mounted.iter_mut().filter(|m| !m.under) {
			let views = std::iter::once(&mut m.view).chain(m.copies.iter_mut().map(|(_, v)| v));
			for view in views {
				if let Some(due) = view.tick(ui, now) {
					next = Some(next.map_or(due, |n: f64| n.min(due)));
				}
			}
		}
		self.stepping = next.is_some_and(|due| due <= now);
		let Some(due) = next else {
			return false;
		};
		if self.stepping {
			let paced = ui
				.frame_policy()
				.next_tick(stencil_ui::anim::AnimClass::Repaint, now);
			let Some(at) = paced else {
				return true;
			};
			ui.wake_at(at);
			return false;
		}
		ui.wake_at(due);
		false
	}

	/// Whether a visible pane needs the app on the next frame drawn. A
	/// fit or an item commit can queue work after the last tick ran.
	pub(super) fn frame_pending(&self, ui: &Document) -> bool {
		self.stepping
			|| self
				.mounted
				.iter()
				.any(|m| !m.under && m.view.window_pending(ui))
	}

	/// Puts the grid's IME field at the live view's focused editor's caret
	/// ([`Grid::set_caret`]), where the frame's draws left it; there it
	/// takes a password while that editor is a secret field
	/// ([`View::secret`]: phone keyboards type one), and a Return keeps the
	/// view while that editor's sends are answered elsewhere
	/// ([`View::sends_stay`]: follow-ups to a side question's note). With
	/// no editor focused, an inline surface's program keeps the keys for
	/// what it draws (omp's ask walking its options), so they keep the view
	/// where it is ([`Grid::set_keys_held`]).
	fn place_caret(&self, ui: &mut Document, grid: &mut Grid, term: &Terminal) {
		let live = self.editing(term);
		let caret = live.and_then(|v| v.caret(ui));
		let secret = caret.is_some() && live.is_some_and(|v| v.secret());
		grid.set_caret(ui, caret);
		ui.set_secret(grid.input(), secret);
		let surfaces = term.screen().surfaces();
		let surface = surfaces.live().or_else(|| surfaces.hibernated());
		let stays = caret.is_some() && live.zip(surface).is_some_and(|(v, s)| v.sends_stay(s));
		grid.set_composer_stays(stays);
		let inline =
			surface.is_some_and(|s| s.mode() == SurfaceMode::Inline) || surfaces.stand_in().is_some();
		grid.set_keys_held(caret.is_none() && inline);
	}

	/// Whether one of the pane's views shows a full-screen page or hold
	/// menu over the chat ([`View::page_open`]): the phone's Back closes it.
	pub fn page_open(&self) -> bool {
		self.mounted.iter().any(|m| m.view.page_open())
	}

	/// Closes the hold menu or page one of the pane's views shows; whether
	/// one closed.
	pub fn close_page(&mut self, ui: &mut Document) -> bool {
		self.mounted.iter_mut().any(|m| m.view.close_page(ui))
	}

	/// The view of `term`'s live surface: where the program's focused
	/// editor is ([`super::composer`]).
	pub fn live(&self, term: &Terminal) -> Option<&View> {
		if self.mounted.is_empty() {
			return None;
		}
		let live = term.with_screen_summary(|s| s.live_id)?;
		self.mounted.iter().find(|m| m.key == live).map(|m| &m.view)
	}

	/// Whether plain `PageUp` and `PageDown` page the pane for `term`'s live
	/// surface ([`View::pages_pane`]).
	pub fn pages(&self, ui: &Document, term: &Terminal) -> bool {
		if self.mounted.is_empty() {
			return false;
		}
		let (Some(live), true) = term.with_screen_summary(|s| (s.live_id, s.live_flows)) else {
			return false;
		};
		self
			.mounted
			.iter()
			.find(|m| m.key == live)
			.is_some_and(|m| m.view.pages_pane_with(ui, true))
	}

	/// The live view's focused editor as the host's text system reads it
	/// ([`View::host_text`]) while `shown`; every other view's editor stops
	/// being hosted.
	pub fn host_text(
		&mut self,
		ui: &mut Document,
		term: &Terminal,
		shown: bool,
	) -> Option<stencil_ui::HostText> {
		if self.mounted.is_empty() {
			return None;
		}
		let target = term.with_screen_summary(|s| s.editing_id);
		let mut text = None;
		let mut found = false;
		for m in &mut self.mounted {
			let is_target = !found && Some(m.key) == target;
			found |= is_target;
			let t = m.view.host_text(ui, shown && is_target);
			if is_target {
				text = t;
			}
		}
		text
	}

	/// [`Views::live`], to edit through.
	pub fn live_mut(&mut self, term: &Terminal) -> Option<&mut View> {
		if self.mounted.is_empty() {
			return None;
		}
		let live = term.with_screen_summary(|s| s.live_id)?;
		self
			.mounted
			.iter_mut()
			.find(|m| m.key == live)
			.map(|m| &mut m.view)
	}

	/// The view of `term`'s session surface
	/// ([`stencil_term::Surfaces::active_inline`]): its open inline
	/// surface, else its hibernated one.
	pub fn active_inline(&self, term: &Terminal) -> Option<&View> {
		if self.mounted.is_empty() {
			return None;
		}
		let key = term.screen().surfaces().active_inline_id()?;
		self.mounted.iter().find(|m| m.key == key).map(|m| &m.view)
	}

	/// [`Views::active_inline`], to edit through.
	pub fn active_inline_mut(&mut self, term: &Terminal) -> Option<&mut View> {
		if self.mounted.is_empty() {
			return None;
		}
		let key = term.screen().surfaces().active_inline_id()?;
		self
			.mounted
			.iter_mut()
			.find(|m| m.key == key)
			.map(|m| &mut m.view)
	}

	/// The view the pane's keys edit: the live surface's, else, while no
	/// program runs, its hibernated session surface's
	/// ([`Views::active_inline`]).
	pub fn editing(&self, term: &Terminal) -> Option<&View> {
		if self.mounted.is_empty() {
			return None;
		}
		let key = term.with_screen_summary(|s| s.editing_id)?;
		self.mounted.iter().find(|m| m.key == key).map(|m| &m.view)
	}

	/// [`Views::editing`], to edit through.
	pub fn editing_mut(&mut self, term: &Terminal) -> Option<&mut View> {
		if self.mounted.is_empty() {
			return None;
		}
		let key = term.with_screen_summary(|s| s.editing_id)?;
		self
			.mounted
			.iter_mut()
			.find(|m| m.key == key)
			.map(|m| &mut m.view)
	}

	/// Drains queued teardown asks ([`Ask::Unmedia`], [`Ask::Gone`]) so callers
	/// that unmount surfaces outside `after_draw` can dispatch them at once.
	pub fn take_parted(&mut self, asks: &mut Vec<Ask>) {
		asks.append(&mut self.parted);
	}

	/// The hibernated session surface's composer draft as edited here
	/// ([`View::local_draft`]), kept on its screen
	/// ([`stencil_term::Screen::set_hibernated_draft`]) so it draws at
	/// once and survives the view; `None` while the pane is not asleep or
	/// shows no composer editor.
	pub fn keep_draft(
		&self,
		ui: &Document,
		term: &mut Terminal,
	) -> Option<tern_surface::LocalDraft> {
		let surfaces = term.screen().surfaces();
		if !asleep(surfaces) {
			return None;
		}
		let key = surfaces.active_inline_id()?;
		let draft = self
			.mounted
			.iter()
			.find(|m| m.key == key)?
			.view
			.local_draft(ui)?;
		term.screen_mut().set_hibernated_draft(
			key,
			&draft.node,
			draft.text.clone(),
			draft.cursor,
			draft.decor.clone(),
		);
		Some(draft)
	}

	/// Whether any surface is mounted.
	pub const fn is_empty(&self) -> bool {
		self.mounted.is_empty()
	}

	/// Whether a view holds input its program does not have
	/// ([`tern_surface::View::holds_input`]), or some it gave waits here: a
	/// Send for the link to be back, or what a hidden capture set aside.
	pub fn holds_input(&self) -> bool {
		self
			.mounted
			.iter()
			.any(|m| m.send.is_some() || m.view.holds_input() || m.held.iter().any(Output::is_input))
	}

	/// Lets go of the pictures the views keep after they scrolled out of
	/// them ([`tern_surface::View::release_idle_images`]), the system being
	/// short of memory.
	pub fn release_idle_images(&self, ui: &mut Document) {
		for m in &self.mounted {
			m.view.release_idle_images(ui);
			for (_, copy) in &m.copies {
				copy.release_idle_images(ui);
			}
		}
	}

	/// Unmounts every view of pane `pane` (a hibernated pane out of sight
	/// lets its mirror go, [`crate::session::Session::evict_hibernated_pane`]):
	/// their DOM, thumbnail copies and grid blocks go, their media asks and
	/// [`Ask::Gone`] wait in [`Views::after_draw`]'s queue, and the grid
	/// forgets the dock, cover and caret they placed. What the program was
	/// told starts over with the views mounted next.
	pub fn unmount_all(&mut self, ui: &mut Document, grid: &mut Grid, pane: u64) {
		for gone in self.mounted.drain(..) {
			let key = gone.key;
			let unmedia = gone.view.unmount(ui);
			self.parted.extend(
				gone
					.held
					.into_iter()
					.chain(unmedia)
					.filter_map(|out| media_ask(pane, key, out)),
			);
			for (_, copy) in gone.copies {
				drop(copy.unmount(ui));
			}
			self.parted.push(Ask::Gone { pane, key });
			if !gone.cover {
				grid.drop_block(ui, key);
			}
		}
		self.page = None;
		self.stand_in = None;
		self.told = None;
		self.checkout_told = None;
		self.stepping = false;
		self.leave();
		self.fit_pending = true;
		grid.set_cover(ui, Cover::Off);
		grid.set_floor(None);
		grid.set_slot(None);
		grid.suppress_scrollbar(false);
		grid.set_aside(ui, None);
		grid.set_caret(ui, None);
		grid.set_composer_stays(false);
		grid.set_keys_held(false);
	}

	/// Whether surface `key` has a view.
	pub fn mounts(&self, key: SurfaceId) -> bool {
		self.mounted.iter().any(|m| m.key == key)
	}

	/// The screen surface's view while it shows its crashed page, which
	/// fills the pane.
	pub fn crashed_screen(&self) -> Option<&View> {
		self
			.mounted
			.iter()
			.find(|m| m.cover && m.view.crashed())
			.map(|m| &m.view)
	}

	/// Whether keyboard focus is on one of the views' crashed pages
	/// ([`View::crash_focused`]).
	pub fn crash_focused(&self, ui: &Document) -> bool {
		self.mounted.iter().any(|m| m.view.crash_focused(ui))
	}

	/// Whether one of the views has a popover open ([`View::popover_open`]).
	pub fn popover_open(&self, ui: &Document) -> bool {
		self.mounted.iter().any(|m| m.view.popover_open(ui))
	}

	/// Closes the views' open popovers ([`View::dismiss`]); whether any
	/// closed.
	pub fn dismiss(&mut self, ui: &mut Document) -> bool {
		let mut closed = false;
		for m in &mut self.mounted {
			closed |= m.view.dismiss(ui);
		}
		closed
	}

	/// Whether a web page one of the views shows has the keyboard
	/// ([`View::web_focused`]).
	pub fn web_focused(&self, ui: &Document) -> bool {
		self.mounted.iter().any(|m| m.view.web_focused(ui))
	}

	/// The last events the views sent the program, oldest first.
	pub fn heard(&self) -> impl Iterator<Item = &Value> {
		self.heard.iter()
	}

	/// Keeps `event`, just sent the program, among the last ([`Views::heard`]).
	fn hear(&mut self, event: Value) {
		if self.heard.len() == HEARD {
			self.heard.pop_front();
		}
		self.heard.push_back(event);
	}

	/// Puts `text` in the live view's composer editor `node` in place of its
	/// draft, the caret at byte `cursor`, telling the program; the last
	/// `kept` bytes of `text` are the draft's own and stay
	/// ([`View::redraft`]). False when that editor is gone.
	pub fn redraft(
		&mut self,
		ui: &mut Document,
		term: &mut Terminal,
		node: &str,
		text: &str,
		kept: usize,
		cursor: usize,
	) -> bool {
		// Asleep, the draft stays here and on the screen until the wake
		// hands it over.
		if asleep(term.screen().surfaces()) {
			let Some(key) = term.screen().surfaces().active_inline_id() else {
				return false;
			};
			let redrafted = self
				.active_inline_mut(term)
				.and_then(|view| view.redraft(ui, node, text, kept, cursor))
				.is_some();
			if redrafted {
				let decor = text.is_empty().then_some(Value::Null);
				term
					.screen_mut()
					.set_hibernated_draft(key, node, text.to_owned(), cursor, decor);
			}
			return redrafted;
		}
		let Some(event) = self
			.live_mut(term)
			.and_then(|view| view.redraft(ui, node, text, kept, cursor))
		else {
			return false;
		};
		self.send_event(term, event);
		true
	}

	/// Sends `event` to the pane's surface and records it among
	/// [`Views::heard`].
	pub fn send_event(&mut self, term: &mut Terminal, event: Value) {
		term.respond(|s| s.surface_event(&event));
		self.hear(event);
	}

	/// Whether a view keeps a draft typed while the program's link was lost
	/// that the program does not show yet ([`View::unsent`]).
	pub fn unsent(&self) -> bool {
		self.mounted.iter().any(|m| m.view.unsent())
	}

	/// Applies native editing `op` to the live view's focused editor
	/// ([`View::edit`]), sending the program its `edit` event; `None` when
	/// the editor does not take `op`. The copy and the pass are the caller's.
	/// Asleep, the hibernated session surface's editor applies it here and
	/// the event goes nowhere: the wake hands the program the draft
	/// ([`Views::keep_draft`]).
	pub fn edit(
		&mut self,
		ui: &mut Document,
		term: &mut Terminal,
		op: EditOp<'_>,
	) -> Option<Edited> {
		if asleep(term.screen().surfaces()) {
			let mut edited = self.active_inline_mut(term)?.edit(ui, op)?;
			edited.event = None;
			return Some(edited);
		}
		let mut edited = self.live_mut(term)?.edit(ui, op)?;
		if let Some(event) = edited.event.take() {
			term.respond(|s| s.surface_event(&event));
			self.hear(event);
		}
		Some(edited)
	}

	/// Moves the session surface's program to directory `dir` (`session.move`,
	/// [`View::move_session`]). Returns `true` when the pane is asleep or
	/// handing over input and shows a composer so the caller can queue a wake
	/// move; `false` once sent live or when no composer is shown.
	pub fn move_session(&mut self, term: &mut Terminal, dir: &str) -> bool {
		if asleep(term.screen().surfaces()) || term.deferring_input() {
			return self
				.active_inline(term)
				.and_then(|view| view.move_session(dir))
				.is_some();
		}
		let Some(event) = self.live(term).and_then(|view| view.move_session(dir)) else {
			return false;
		};
		term.respond(|s| s.surface_event(&event));
		self.hear(event);
		false
	}

	/// Whether a chat tray's cards ([`View::tray_focused`]) or an unfolded
	/// agent's head, where a reveal put the keyboard
	/// ([`View::thread_focused`]), have the keyboard: both keep it from the
	/// pane and pass on the keys they leave alike.
	pub fn tray_focused(&self, ui: &Document) -> bool {
		self
			.mounted
			.iter()
			.any(|m| m.view.tray_focused(ui) || m.view.thread_focused(ui))
	}

	/// Gives the keyboard to a view's shown Work Tape
	/// ([`View::hold_tape`]); whether one shows.
	pub fn hold_tape(&self, ui: &mut Document) -> bool {
		self.mounted.iter().any(|m| m.view.hold_tape(ui))
	}

	/// Whether a view shows a tray's closer look ([`View::look_open`]).
	pub fn look_open(&self) -> bool {
		self.mounted.iter().any(|m| m.view.look_open())
	}

	/// Clears a view's tray group while the keyboard is elsewhere in the pane.
	fn clear_tray_selection(&mut self, ui: &mut Document, now: f64) -> bool {
		self
			.mounted
			.iter_mut()
			.any(|m| m.view.clear_tray_selection(ui, now))
	}

	/// Closes the views' trays' closer looks ([`View::close_look`]), `now`
	/// the Escape's time; whether one was open.
	pub fn close_look(&mut self, now: f64) -> bool {
		let mut closed = false;
		for m in &mut self.mounted {
			closed |= m.view.close_look(now);
		}
		closed
	}

	/// Latest end of an Escape echo window among the pane's trays.
	fn escape_echo_until(&self) -> Option<f64> {
		self
			.mounted
			.iter()
			.filter_map(|m| m.view.escape_echo_until())
			.reduce(f64::max)
	}

	/// Takes the keyboard back from the views' focused web page
	/// ([`View::blur_web`]); whether one had it.
	pub fn blur_web(&mut self, ui: &mut Document) -> bool {
		let mut left = false;
		for m in &mut self.mounted {
			left |= m.view.blur_web(ui);
		}
		left
	}

	/// Whether a `doc` one of the views shows is being edited with the
	/// keyboard ([`View::doc_editing`]).
	pub fn doc_editing(&self, ui: &Document) -> bool {
		self.mounted.iter().any(|m| m.view.doc_editing(ui))
	}

	/// Ends editing in the views' `doc`s ([`View::leave_doc`]); whether one
	/// was editing.
	pub fn leave_doc(&mut self, ui: &mut Document) -> bool {
		let mut left = false;
		for m in &mut self.mounted {
			left |= m.view.leave_doc(ui);
		}
		left
	}

	/// Shows surface `key`'s view what became of its run `id`
	/// ([`View::ran`]); false when the surface has no view.
	pub fn ran(&mut self, ui: &mut Document, key: SurfaceId, id: RunId, ran: Ran<'_>) -> bool {
		let Some(m) = self.mounted.iter_mut().find(|m| m.key == key) else {
			return false;
		};
		m.view.ran(ui, id, ran);
		m.remark = true;
		true
	}

	/// Hands surface `key`'s view the file read `id` asked for
	/// ([`View::file_read`]); false when the surface has no view.
	pub fn file_read(
		&mut self,
		key: SurfaceId,
		id: tern_surface::ReadId,
		text: Result<String, String>,
	) -> bool {
		let Some(m) = self.mounted.iter_mut().find(|m| m.key == key) else {
			return false;
		};
		m.view.file_read(id, text);
		true
	}

	/// Hands surface `key`'s view what stat `id` found
	/// ([`View::file_stat`]); false when the surface has no view.
	pub fn file_stat(
		&mut self,
		key: SurfaceId,
		id: tern_surface::ReadId,
		kind: tern_surface::FileKind,
	) -> bool {
		let Some(m) = self.mounted.iter_mut().find(|m| m.key == key) else {
			return false;
		};
		m.view.file_stat(id, kind);
		true
	}

	/// Hands surface `key`'s view what commit lookup `id` found
	/// ([`View::commit_read`]); false when the surface has no view.
	pub fn commit_read(
		&mut self,
		key: SurfaceId,
		id: tern_surface::ReadId,
		card: Option<tern_surface::CommitCard>,
	) -> bool {
		let Some(m) = self.mounted.iter_mut().find(|m| m.key == key) else {
			return false;
		};
		m.view.commit_read(id, card);
		true
	}

	/// The surface itself, never a cover drawn in its place.
	pub fn uncovered(&self, key: SurfaceId) -> Option<&View> {
		self
			.mounted
			.iter()
			.find(|m| m.key == key && !m.cover)
			.map(|m| &m.view)
	}

	/// Where run `id`'s output is in surface `key`'s block (top and height,
	/// px; [`View::run_offset`]), for the pane to scroll to.
	pub fn run_offset(
		&self,
		ui: &mut Document,
		term: &Terminal,
		key: SurfaceId,
		id: RunId,
	) -> Option<(f32, f32)> {
		let surface = term.screen().surfaces().get(key)?;
		self.uncovered(key)?.run_offset(ui, surface, id)
	}

	/// Keeps the selected Find page resident from request through reveal.
	pub fn pin_find(&mut self, pin: Option<(SurfaceId, u32)>) {
		for m in &mut self.mounted {
			m.view
				.pin_chunk(pin.and_then(|(key, chunk)| (key == m.key).then_some(chunk)));
		}
	}

	/// Shows `hit` in surface `key`'s view as the find's current match
	/// ([`View::set_hit`]), clearing it from every other view; `None` clears
	/// them all.
	pub fn set_hit(&mut self, ui: &mut Document, hit: Option<(SurfaceId, &Hit)>) {
		for m in &mut self.mounted {
			let mine = hit
				.filter(|(key, _)| *key == m.key)
				.map(|(_, hit)| hit.clone());
			m.view.set_hit(ui, mine);
		}
	}

	/// Where the find's current match is in surface `key`'s block (top and
	/// height, px), once its view measured it ([`View::hit_offset`]).
	pub fn hit_offset(&self, key: SurfaceId) -> Option<(f32, f32)> {
		self.uncovered(key)?.hit_offset()
	}

	/// The viewport rectangle of the find's current match in surface `key`,
	/// once its view measured it.
	pub fn hit_rect(&self, ui: &mut Document, key: SurfaceId) -> Option<stencil_ui::gfx::Rect> {
		self.uncovered(key)?.hit_rect(ui)
	}

	/// The viewport rectangle of node `id` of surface `key`, when mounted.
	pub fn rect(
		&self,
		ui: &mut Document,
		key: SurfaceId,
		id: &str,
	) -> Option<stencil_ui::gfx::Rect> {
		self
			.mounted
			.iter()
			.find(|m| m.key == key)?
			.view
			.rect(ui, id)
	}

	/// The id of the native view command block `block` of surface `key`
	/// shows, `None` while it shows its raw output ([`View::block_native`]).
	fn block_native<'s>(
		&self,
		key: SurfaceId,
		surface: &'s stencil_term::Surface,
		block: &str,
	) -> Option<&'s str> {
		self.uncovered(key)?.block_native(surface, block)
	}

	/// The original image under the pointer in one of the pane's surfaces.
	pub fn image_at(&self, ui: &Document, term: &Terminal, hit: NodeId) -> Option<Arc<[u8]>> {
		let surfaces = term.screen().surfaces();
		self
			.mounted
			.iter()
			.find_map(|m| m.view.image_at(ui, surfaces, hit))
	}

	/// The rendered markdown block under viewport point `at` in any of the
	/// pane's surfaces ([`View::markdown_at`]).
	pub fn markdown_at(&self, ui: &Document, at: Vec2) -> Option<tern_surface::MarkdownAt> {
		self.mounted.iter().find_map(|m| m.view.markdown_at(ui, at))
	}

	/// Answers node `node`'s menu of surface `key` (for its row `item`):
	/// action `act` chosen.
	fn menu_chosen(&mut self, key: SurfaceId, node: &str, item: Option<&str>, act: &str) {
		if let Some(m) = self.mounted.iter_mut().find(|m| m.key == key) {
			m.view.menu_chosen(node, item, act);
		}
	}
}

/// Draws of the grid one [`fit`] makes at most: a draw scrolls the views,
/// whose fits may settle their blocks to heights the next draw lays out.
const DRAW_ROUNDS: usize = 3;

/// The writes of pane `pane`'s frame: syncs its surfaces' views and draws
/// its grid, both from the layout as last flushed; [`fit`] follows once
/// the frame is laid out.
pub fn sync(
	ui: &mut Document,
	grid: &mut Grid,
	views: &mut Views,
	term: &mut Terminal,
	pane: &PaneCx<'_>,
	cx: &Cx,
) {
	let _span = tracing::trace_span!("pane_draw", id = pane.id).entered();
	views.sync(ui, grid, term, cx, pane);
	grid.draw(ui, term);
}

/// Fits a live pane on its own, outside the stage's batch of resizes.
/// True when its terminal took a new size.
pub fn fit(
	ui: &mut Document,
	grid: &mut Grid,
	views: &mut Views,
	term: &mut Terminal,
	pane: &PaneCx<'_>,
	cx: &Cx,
	asks: &mut Vec<Ask>,
) -> bool {
	let planned = plan(ui, grid, views, term, cx, Sizing::Live);
	if let Some(resize) = planned.fit.resize {
		resize.apply(term);
	}
	finish(ui, grid, views, term, pane, cx, planned, asks)
}

/// A pane's grid fitted to its element ([`plan`]), its terminal still at
/// the size it had.
#[derive(Clone, Copy, Debug)]
pub struct Planned {
	/// The terminal's columns and rows before the fit.
	size:    (u16, u16),
	/// The size the terminal takes before [`finish`], and whether the grid
	/// draws again.
	pub fit: Fit,
}

/// Which parts of a pane follow its current layout box.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Sizing {
	/// The terminal and its program follow the pane.
	Live,
	/// A hibernated terminal reflows without notifying its program.
	Local,
	/// Only the viewport moves during a shrink or after the program exits.
	Fixed,
	/// Only the viewport moves, its end on the pane's foot, while the software
	/// keyboard slides.
	Covered,
}

/// Reserves the views' edge and fits the grid. The host applies any
/// terminal resize before [`finish`] positions the surface blocks.
pub(super) fn plan(
	ui: &mut Document,
	grid: &mut Grid,
	views: &Views,
	term: &Terminal,
	cx: &Cx,
	sizing: Sizing,
) -> Planned {
	let _span = tracing::trace_span!("pane_plan").entered();
	views.reserve(ui, grid, term, cx);
	let size = (term.screen().cols(), term.screen().rows());
	let fit = match sizing {
		Sizing::Live | Sizing::Local => grid.fit(ui, term),
		Sizing::Fixed => grid.fit_viewport(ui),
		Sizing::Covered => grid.fit_covered(ui),
	};
	Planned { size, fit }
}

impl Views {
	/// Height needed by the controls open over this pane.
	pub(super) fn float_height(&self, ui: &Document) -> Option<f32> {
		self
			.mounted
			.iter()
			.filter_map(|m| m.view.float_height(ui))
			.reduce(f32::max)
	}

	/// Request a pass after a host-only viewport change.
	pub(super) const fn request_fit(&mut self) {
		self.fit_pending = true;
	}

	/// Drops what waits at `now` for a program lost for good, whose text
	/// `term` keeps: what it was to get must not reach the one that runs once
	/// its host is back. What was typed joins the text, which outlives the
	/// views, but not in the field `shown`: the recovered draft shown there
	/// ([`crate::session::Pane::unsent_shown`]) has it already.
	pub(super) fn drop_input(
		&mut self,
		term: &mut Terminal,
		shown: Option<&(SurfaceId, String)>,
		now: f64,
	) {
		for m in &mut self.mounted {
			m.view.set_offline(true, now);
			for (node, text, cursor) in m.view.take_drafts() {
				if shown.is_some_and(|(key, field)| *key == m.key && *field == node) {
					continue;
				}
				term
					.screen_mut()
					.keep_lost_draft(m.key, &node, &text, cursor);
			}
			m.send = None;
			m.held.extend(m.view.take());
			m.held.retain(|out| !out.is_input());
		}
	}

	/// Hands the views the pane's `notes` when they changed since the
	/// views took them, or a view mounted since.
	pub fn sync_notes(&mut self, ui: &mut Document, notes: &crate::session::PaneNotes) {
		if self.notes_rev == Some(notes.rev) {
			return;
		}
		self.notes_rev = Some(notes.rev);
		for m in &mut self.mounted {
			m.view.set_notes(ui, notes.list.clone());
		}
		self.request_fit();
	}

	/// The chat message shown that `at` is in, and its surface.
	pub fn held(
		&self,
		ui: &Document,
		term: &Terminal,
		at: NodeId,
	) -> Option<(SurfaceId, tern_surface::select::Held)> {
		self.mounted.iter().filter(|m| !m.under).find_map(|m| {
			let surface = term.screen().surfaces().get(m.key)?;
			let main = m.view.main_region();
			ui.ancestors(at)
				.any(|n| n == main)
				.then(|| m.view.held(ui, surface, at))
				.flatten()
				.map(|held| (m.key, held))
		})
	}

	/// The view drawing surface `key`.
	pub fn view(&self, key: SurfaceId) -> Option<&View> {
		self.mounted.iter().find(|m| m.key == key).map(|m| &m.view)
	}

	/// [`Self::view`], mutably.
	pub fn view_mut(&mut self, key: SurfaceId) -> Option<&mut View> {
		self
			.mounted
			.iter_mut()
			.find(|m| m.key == key)
			.map(|m| &mut m.view)
	}

	/// Where the window's text selection lies in the pane's surfaces
	/// ([`View::selection`]): the first surface shown whose view holds some
	/// of it, with that part of it per node.
	pub fn selection<'t>(
		&self,
		ui: &Document,
		term: &'t Terminal,
	) -> Option<(&'t stencil_term::Surface, Vec<tern_surface::notes::Selected>)> {
		self.mounted.iter().filter(|m| !m.under).find_map(|m| {
			let surface = term.screen().surfaces().get(m.key)?;
			let parts = m.view.selection(ui, surface);
			(!parts.is_empty()).then_some((surface, parts))
		})
	}

	/// The grid owns its layout work. A live renderer also gets a pass for
	/// its own deadlines, output or caret motion, without a document write.
	/// Only a live program needs a pass to hear about an untold size.
	#[expect(clippy::too_many_arguments, reason = "borrowed grid and pane inputs")]
	pub(super) fn plan_visible(
		&self,
		ui: &mut Document,
		grid: GridHandle,
		term: &Terminal,
		cx: &Cx,
		pane: u64,
		sizing: Sizing,
		focused: bool,
		run_code: bool,
	) -> Option<Planned> {
		let screen = term.screen();
		let surfaces = screen.surfaces();
		let cell = screen.cell_size();
		// Leave the grid in its document slot on an idle pass.
		let prepare =
			|ui: &mut Document| grid.with_grid(ui, |grid, ui| plan(ui, grid, self, term, cx, sizing));
		let mut planned = None;
		if ui.memo::<Planned, _>(
			grid.root(),
			(
				ui.generation(),
				ui.placement_epoch(),
				cx.inputs(pane),
				(sizing, focused, run_code),
				screen.version(),
				screen.display_offset(),
				(screen.alt_screen(), screen.paste_events(), cell.width, cell.height),
				(surfaces.len(), surfaces.blob_version()),
			),
			|ui, _| planned = prepare(ui),
		) {
			return planned;
		}
		if self.fit_pending
			|| ui.needs_flush()
			|| (sizing == Sizing::Live && term.size_untold())
			|| !self.parted.is_empty()
			|| self.mounted.iter().any(|m| {
				!m.held.is_empty()
					|| (m.send.is_some() && !term.input_held())
					|| surfaces.get(m.key).is_none_or(|s| {
						m.seq != s.seq()
							|| s.unacked()
							|| s.reveal().is_some_and(|r| r.serial > m.reveal)
							|| !m.view.fit_settled(ui, s)
							|| (s.is_open()
								&& m
									.view
									.caret(ui)
									.is_some_and(|caret| ui.placement_animating(caret)))
					})
			}) {
			return prepare(ui);
		}
		for m in &self.mounted {
			m.view.prune_fit_images(ui, surfaces);
		}
		None
	}
}

/// [`fit`]'s second half, once the terminal took the size [`plan`] found.
///
/// Draws the grid again when its fit or its blocks' heights moved, fits
/// the views to the part of their blocks it then shows (drawing again
/// while their fits move what it lays out: materialize, lay out and
/// measure, place the view on its held anchor), while the engine holds the
/// keyed reading position. A pass that runs out of rounds asks for the
/// next frame and keeps that position. It acknowledges what the pane
/// shows and, once layout is current, puts the IME field at the surface
/// caret. Asks for the window go to `asks`.
#[expect(clippy::too_many_arguments, reason = "a pane's parts, borrowed apart")]
pub(super) fn finish(
	ui: &mut Document,
	grid: &mut Grid,
	views: &mut Views,
	term: &mut Terminal,
	pane: &PaneCx<'_>,
	cx: &Cx,
	planned: Planned,
	asks: &mut Vec<Ask>,
) -> bool {
	let _span = tracing::trace_span!("pane_fit", id = pane.id).entered();
	let resized = planned.size != (term.screen().cols(), term.screen().rows());
	// A fold flipped since the last sync may be in this layout already.
	views.hold_folds(ui, grid);
	// Draw against the frame's committed block heights. A fit that writes
	// new layout yields to the document driver before it measures again.
	if !grid.laid_out(ui) || planned.fit.draw {
		grid.draw(ui, term);
	}
	let mut draw = views.fit(ui, grid, term, cx, pane, false);
	let mut rounds = 0;
	let settled = loop {
		if grid.laid_out(ui) && !draw {
			break true;
		}
		if ui.needs_flush() {
			// A marks update also changes the track when every block keeps
			// its height. Publish it before yielding the layout round.
			if draw {
				grid.draw(ui, term);
			}
			break false;
		}
		// Still settling after the rounds (a long transcript's windows
		// measuring what they mounted): the next frame goes on from here
		// rather than leaving the view drawn on heights already gone, and
		// the reading position stays the one held.
		if rounds == DRAW_ROUNDS {
			let now = ui.now;
			ui.wake_at(now);
			break false;
		}
		rounds += 1;
		grid.draw(ui, term);
		draw = views.fit(ui, grid, term, cx, pane, true);
	};
	if settled {
		for m in views.mounted.iter().filter(|m| !m.under) {
			if m.view.take_fold_settled() && !m.cover {
				grid.follow_at_end(ui, term);
			}
		}
	}
	let generation = ui.generation();
	views.after_draw(ui, grid, term, pane, cx, asks);
	// A dirty fit yields to finish_layout_with and tries again after commit.
	// Exhausting DRAW_ROUNDS with clean geometry still places the caret for
	// this frame. Its own input transform isn't outstanding view work.
	let dirty = ui.needs_flush();
	views.fit_pending = !settled || dirty || generation != ui.generation();
	if !dirty {
		views.place_caret(ui, grid, term);
	}
	resized
}

/// Where the content pane `views` show across `band` starts.
///
/// `band` is viewport px, top and bottom; the result is the left edge
/// (viewport px) of the leftmost of their `main` regions' content there
/// ([`View::left`]), `None` while they show none there.
pub fn left(ui: &mut Document, views: &Views, band: [f32; 2]) -> Option<f32> {
	views
		.mounted
		.iter()
		.filter_map(|m| m.view.left(ui, band))
		.reduce(f32::min)
}

/// Where the content pane `views` show ends (viewport px): the lowest end
/// of their `main` regions' content ([`View::bottom`]), `None` while they
/// show none.
pub fn bottom(ui: &mut Document, views: &Views) -> Option<f32> {
	views
		.mounted
		.iter()
		.filter_map(|m| m.view.bottom(ui))
		.reduce(f32::max)
}

/// Refreshes a hidden primary at its real, temporarily laid-out geometry.
///
/// Unlike `fit`, this never resizes the terminal, moves its input field,
/// consumes view outputs or sends visibility/viewport events: the pane is shown
/// again on the content it was held on.
pub fn refresh_hidden(
	ui: &mut Document,
	grid: &mut Grid,
	views: &mut Views,
	term: &mut Terminal,
	pane: &PaneCx<'_>,
	cx: &Cx,
) -> bool {
	let hidden;
	let cx = if cx.look.hidden.is_none() {
		hidden = cx.hidden(Hidden::Capture);
		&hidden
	} else {
		cx
	};
	views.request_fit();
	for m in &mut views.mounted {
		m.held.extend(m.view.take());
	}
	if views.sync(ui, grid, term, cx, pane) {
		let now = ui.now;
		ui.wake_at(now);
		return false;
	}
	grid.draw(ui, term);
	let mut changed = views.fit(ui, grid, term, cx, pane, false);
	for _ in 0..DRAW_ROUNDS {
		if grid.laid_out(ui) && !changed {
			break;
		}
		grid.draw(ui, term);
		if ui.needs_flush() {
			break;
		}
		changed = views.fit(ui, grid, term, cx, pane, false);
	}
	let ready = settled_hidden(ui, grid, views) && !changed;
	for m in &mut views.mounted {
		// This pass isn't the program's visible viewport or an input event,
		// but the media viewers its slots need (or let go of) are real.
		let media = m
			.view
			.take()
			.into_iter()
			.filter(|out| matches!(out, Output::Media { .. } | Output::Unmedia { .. }));
		m.held.extend(media);
	}
	ready
}

/// Whether a hidden primary shows all it would where [`refresh_hidden`]
/// left it.
///
/// Its grid is laid out from its blocks' heights as they are, and no
/// view's window wants what it has not mounted. Views that never painted
/// learn what their windows show only from a painted frame, so the answer
/// before one is not final: a capture asks again once its frame was painted
/// (`park::face`).
pub fn settled_hidden(ui: &mut Document, grid: &Grid, views: &Views) -> bool {
	grid.laid_out(ui)
		&& views
			.mounted
			.iter()
			.all(|m| m.under || !m.view.window_pending(ui))
}

/// Syncs and fits the darkroom copies only, returning actual window
/// readiness. A first-painted Markdown window continues on a later frame;
/// it is never frozen after an arbitrary number of fit rounds.
pub fn sync_copies(
	ui: &mut Document,
	grid: &mut Grid,
	views: &mut Views,
	term: &Terminal,
	pane: &PaneCx<'_>,
	cx: &Cx,
) -> bool {
	let surfaces = term.screen().surfaces();
	let cell = cell(grid, term.screen(), cx.cell);
	let mut ready = true;
	for m in &mut views.mounted {
		let Some(surface) = surfaces.get(m.key).filter(|_| !m.under) else {
			continue;
		};
		let env = env(surfaces, cx, pane, cell, views.keys.get().hold_fold(), ui.now);
		for (_, copy) in &mut m.copies {
			if copy.sync(ui, surface, &env) {
				let now = ui.now;
				ui.wake_at(now);
				ready = false;
				continue;
			}
			let changed = copy.fit(ui, surface, &env);
			ready &= !changed && !copy.window_pending(ui) && !copy.pending_images();
		}
	}
	ready
}

/// Whether the focused pane's mounted diffs have received their syntax spans.
#[cfg(native)]
pub(super) fn highlighted(app: &Tern) -> bool {
	app.session
		.focus_id()
		.and_then(|id| app.stage.surfaces(id))
		.is_none_or(|views| {
			views
				.mounted
				.iter()
				.all(|m| !m.view.pending_diff_highlights())
		})
}

/// Advances the pane's views, syncing them first unless this window tick
/// already drew them with the same inputs. Motion and deadlines always run.
pub fn tick(
	ui: &mut Document,
	grid: &mut Grid,
	views: &mut Views,
	term: &mut Terminal,
	pane: &PaneCx<'_>,
	cx: &Cx,
) -> bool {
	let _span = tracing::trace_span!("pane_surface_tick", id = pane.id).entered();
	views.sync(ui, grid, term, cx, pane);
	views.tick(ui)
}

/// The pane went out of sight (another tab): its views catch up on what
/// arrives meanwhile in the frame that shows them again, settled
/// ([`View::away`]); its live surface's program hears it once
/// (`visible:false`); the next draw reports it shown. Edits on their way as
/// the link to the program is lost, at `now`, stay as drafts
/// ([`View::set_offline`]), also when that comes after.
pub fn hide(views: &mut Views, term: &mut Terminal, now: f64) {
	views.request_fit();
	let lost = term.input_held();
	for m in &mut views.mounted {
		m.view.away();
		if lost {
			m.view.set_offline(true, now);
		}
	}
	// A pane this window owns visibility for draws no frames while hidden:
	// mark its screen hidden immediately so any unacked frames already applied
	// are acknowledged now rather than stalling the program until the next
	// poll (or its stall timeout).
	if term.sight() != stencil_term::Sight::FarEnd {
		term.set_visible(false);
	}
	let Some((cols, cell, true)) = views.told else {
		return;
	};
	views.told = Some((cols, cell, false));
	views.stepping = false;
	// Its daemon tells it, once no other window shows it either.
	if term.sight() == stencil_term::Sight::FarEnd {
		return;
	}
	let Some(sf) = term.screen().surfaces().live().map(|s| s.id().to_owned()) else {
		return;
	};
	term.respond(|s| s.surface_event(&json!({"ev": "visible", "sf": sf, "visible": false})));
}

/// The phone's levels above where pane `pane`'s live surface is
/// ([`super::phone_nav`]): above a subagent omp shows, the main session
/// and its ancestors ([`View::crumbs`]); none elsewhere.
pub fn phone_crumbs(app: &Tern, pane: u64) -> Vec<super::phone_nav::Crumb> {
	let surface = app
		.session
		.pane(pane)
		.and_then(|p| p.term.as_ref())
		.and_then(|t| t.screen().surfaces().live());
	let mut crumbs: Vec<_> = surface
		.map_or_default(View::crumbs)
		.into_iter()
		.map(|label| super::phone_nav::Crumb { label })
		.collect();
	// A full-screen page, a hold menu or omp's rewind page sits over the chat.
	let page = app.stage.surfaces(pane).is_some_and(Views::page_open);
	if page || surface.is_some_and(|s| s.role() == Some("omp.rewind")) {
		crumbs.push(super::phone_nav::Crumb { label: tr!("stage.surface.chat").into_owned() });
	}
	crumbs
}

/// Goes up `levels` of pane `pane`'s [`phone_crumbs`] ([`View::pop`]):
/// omp shows that agent once it answers.
pub fn phone_pop(app: &mut Tern, pane: u64, levels: usize) {
	// The chat's own pages come off first: the code page or hold menu, then
	// omp's rewind page (Escape cancels it, as the bar's Cancel does).
	let Tern { ui, stage, .. } = app;
	if let Some(views) = stage.surfaces_only_mut(pane)
		&& views.close_page(ui)
	{
		app.render();
		return;
	}
	let Tern { session, stage, .. } = app;
	let Some(term) = session.pane(pane).and_then(|p| p.term.as_ref()) else {
		return;
	};
	let Some(surface) = term.screen().surfaces().live() else {
		return;
	};
	let rewinding = surface.role() == Some("omp.rewind");
	let Some(view) = stage.surfaces_only_mut(pane).and_then(|v| v.live_mut(term)) else {
		return;
	};
	if rewinding {
		if let Some(term) = app.session.pane_mut(pane).and_then(|p| p.term.as_mut()) {
			let _ = term.press(stencil_term::Key::Escape, stencil_term::Mods::EMPTY);
		}
		app.render();
		return;
	}
	if view.pop(surface, levels) {
		app.render();
	}
}

/// Whether the focused pane shows a surface popover or a tray's closer
/// look, which Escape closes ([`escape`]) rather than reaching the program.
pub fn popover_open(app: &Tern) -> bool {
	app.session
		.focus_id()
		.and_then(|id| app.stage.surfaces(id))
		.is_some_and(|views| views.popover_open(&app.ui) || views.look_open())
}

/// How soon after a ← a second one makes ←← (ms), as omp's own ←← does.
const LEFT_TAP_MS: f64 = 500.0;

/// The ← taps ←← is made of ([`tray_keys`]), one detector for the main
/// session and an agent's view.
///
/// When the ← that may start a pair went down
/// (event time, ms), and whether ← is held (a down then is an auto-repeat).
/// Any two ← in a row that are not auto-repeats, under [`LEFT_TAP_MS`]
/// apart, make ←←; there is no floor and no lockout, so a missed try works
/// again at once.
#[derive(Clone, Copy, Debug, Default)]
pub struct LeftTaps {
	at:   Option<f64>,
	held: bool,
}

impl LeftTaps {
	/// A ← went down at `time`: whether it makes ←← with the one before.
	/// An auto-repeat never does, and the pair starts over.
	pub fn down(&mut self, time: f64) -> bool {
		if self.held {
			self.at = None;
			return false;
		}
		self.held = true;
		match self.at.take() {
			Some(at) if time - at < LEFT_TAP_MS => true,
			_ => {
				self.at = Some(time);
				false
			},
		}
	}

	/// ← came up.
	pub const fn up(&mut self) {
		self.held = false;
	}

	/// Another key went down: the next ← starts a pair.
	pub const fn other(&mut self) {
		self.at = None;
	}
}

/// The tray can give the keyboard back before the next keymap publication.
/// Ask the grid that received this press, not the last published focus.
fn double_left(doc: &mut Document, input: NodeId) -> Option<DoubleLeft> {
	let grid = super::input_grid(doc, input)?;
	grid.with(doc, |_, ui, term| {
		let live = term?.screen().surfaces().live()?;
		View::double_left(ui, grid.root(), live)
	})?
}

/// Whether the focused pane's chat has a glance, its tray, to move the
/// keyboard into ([`tern_surface::tray::enterable`]): the glance key's
/// test ([`Command::FocusGlance`](super::commands::Command::FocusGlance)).
pub fn has_glance(app: &Tern) -> bool {
	let Some(id) = app.session.focus_id() else {
		return false;
	};
	let Some(term) = app.session.pane(id).and_then(|p| p.term.as_ref()) else {
		return false;
	};
	app.stage
		.surfaces(id)
		.and_then(|views| views.live(term))
		.is_some_and(|view| view.has_glance(&app.ui))
}

/// The glance key (⌘.): the keyboard goes into the focused chat's tray, its
/// cards coming in as ←← brings them; whether it did.
pub fn focus_glance(app: &mut Tern) -> bool {
	enter_tray(app)
}

/// ←← brings the keyboard into the focused pane's tray
/// ([`View::enter_tray`]); whether it did.
fn enter_tray(app: &mut Tern) -> bool {
	let Some(id) = app.session.focus_id() else {
		return false;
	};
	let Tern { session, stage, ui, .. } = app;
	let Some(term) = session.pane(id).and_then(|p| p.term.as_ref()) else {
		return false;
	};
	let entered = stage
		.surfaces_only_mut(id)
		.and_then(|views| views.live_mut(term))
		.is_some_and(|view| view.enter_tray(ui));
	if entered {
		app.render();
	}
	entered
}

/// Published before terms are lent to the document. The tap detector lives
/// across publications; only dispatch advances it.
#[derive(Default)]
struct TrayKeys {
	taps:       LeftTaps,
	focus:      Option<NodeId>,
	echo_until: Option<f64>,
}

pub(super) fn sync_tray_keys(app: &mut Tern) {
	let focus = app.ui.focused();
	let pane = app.session.focus_id();
	let views = pane.and_then(|id| app.stage.surfaces(id));
	let in_tray = views.is_some_and(|v| v.tray_focused(&app.ui));
	let echo_until = views
		.filter(|v| !in_tray && !v.look_open())
		.and_then(Views::escape_echo_until);
	let body = app.ui.body();
	let state = TrayKeys { focus, echo_until, ..TrayKeys::default() };
	if let Some(keys) = app.ui.state_mut::<TrayKeys>(body) {
		*keys = TrayKeys { taps: keys.taps, ..state };
	} else {
		app.ui.set_state(body, state);
	}
}

/// The document's capture-phase key listener for omp's chats, ahead of the
/// composer's own keys:
///
/// - ←← ([`LeftTaps`]) with the composer's draft empty brings the keyboard into
///   the pane's tray when it has cards, in the main session and in an agent's
///   view alike: the first ← goes on to omp, the second is Tern's. Without a
///   tray to enter, in an agent's view, it goes back to the main session
///   ([`leave_agent`]), omp getting neither ←.
/// - A plain Escape right after one a tray took is dropped when it would reach
///   the program, which it would interrupt.
pub fn tray_keys(doc: &mut Document, ev: &mut stencil_ui::Event) {
	let Some(press) = ev.key_press() else {
		return;
	};
	let covered = doc.layer_owns_keys() || (press.key == Key::Escape && doc.layer_owns_back());
	let down = ev.kind == EventKind::KeyDown;
	let plain = press.mods == Modifiers::default();
	let target = if !covered && down && plain && press.key == Key::Left {
		double_left(doc, ev.target)
	} else {
		None
	};
	let focus = doc.focused();
	let body = doc.body();
	let Some(keys) = doc.state_mut::<TrayKeys>(body) else {
		return;
	};
	if covered {
		keys.taps = LeftTaps::default();
		return;
	}
	if press.key != Key::Left || !plain {
		if down {
			keys.taps.other();
			if plain
				&& press.key == Key::Escape
				&& focus == keys.focus
				&& keys
					.echo_until
					.is_some_and(|end| (end - tern_surface::tray::ESC_ECHO_MS..end).contains(&ev.time))
			{
				ev.prevent();
				ev.stop();
			}
		}
		return;
	}
	if !down {
		keys.taps.up();
		return;
	}
	let Some(target) = target else {
		keys.taps.other();
		return;
	};
	let pair = keys.taps.down(ev.time);
	if target == DoubleLeft::Tray && !pair {
		return;
	}
	ev.prevent();
	ev.stop();
	if pair {
		super::defer(doc, move |app| match target {
			DoubleLeft::Tray => {
				enter_tray(app);
			},
			DoubleLeft::Main => {
				leave_agent(app, &KeyPress::new(Key::Escape, Modifiers::default()));
			},
		});
	}
}

/// Whether `press` is one [`leave_agent`] takes from the focused pane's
/// program: a plain Escape while omp there shows a subagent with nothing
/// typed and nothing open over its composer ([`View::leaves_agent`]).
pub fn leaves_agent(app: &Tern, press: &KeyPress) -> bool {
	if press.mods != Modifiers::default() || press.key != Key::Escape {
		return false;
	}
	let Some(id) = app.session.focus_id() else {
		return false;
	};
	let Some(views) = app.stage.surfaces(id).filter(|v| !v.is_empty()) else {
		return false;
	};
	let Some(term) = app.session.pane(id).and_then(|p| p.term.as_ref()) else {
		return false;
	};
	let Some(live_id) = term.with_screen_summary(|s| s.live_id) else {
		return false;
	};
	let Some(m) = views.mounted.iter().find(|m| m.key == live_id) else {
		return false;
	};
	if !m.has_ancestors || views.popover_open(&app.ui) || views.look_open() {
		return false;
	}
	let Some(surface) = term.screen().surfaces().get(live_id) else {
		return false;
	};
	m.view.leaves_agent(&app.ui, surface)
}

/// Takes `press` when [`leaves_agent`] says so: omp goes back to its main
/// session through its viewing row's way back ([`View::pop`]), as
/// `esc main` does, the program getting no key. Whether it took `press`.
pub fn leave_agent(app: &mut Tern, press: &KeyPress) -> bool {
	if !leaves_agent(app, press) {
		return false;
	}
	let Some(id) = app.session.focus_id() else {
		return false;
	};
	let Tern { session, stage, .. } = app;
	let Some(term) = session.pane(id).and_then(|p| p.term.as_ref()) else {
		return false;
	};
	let Some(surface) = term.screen().surfaces().live() else {
		return false;
	};
	let popped = stage
		.surfaces_only_mut(id)
		.and_then(|views| views.live_mut(term))
		.is_some_and(|view| view.pop(surface, usize::MAX));
	if popped {
		app.render();
	}
	popped
}

pub(super) mod hold;
#[cfg(test)]
mod left_taps;

/// Escape closes the focused pane's open surface popovers; whether any was
/// open.
pub fn escape(app: &mut Tern) -> bool {
	let Some(id) = app.session.focus_id() else {
		return false;
	};
	let Tern { ui, stage, .. } = app;
	let now = ui.now;
	let closed = stage.surfaces_only_mut(id).is_some_and(|views| {
		// Dismiss overlays before clearing the group that opened them. A closer
		// look still closes from anywhere without interrupting the program.
		if views.dismiss(ui) {
			views.close_look(now);
			true
		} else {
			views.clear_tray_selection(ui, now) || views.close_look(now)
		}
	});
	if closed {
		app.render();
	}
	closed
}

/// The tray already had its turn. Give its unhandled key to the grid
/// before the window keymap, leaving text and IME commits to the platform.
pub(super) fn tray_key(doc: &mut Document, ev: &mut stencil_ui::Event) -> bool {
	if doc.layer_owns_keys() {
		return false;
	}
	let (Some(press), Some(tray)) = (ev.key_press(), doc.focused()) else {
		return false;
	};
	if press.key == Key::Escape && press.mods == Modifiers::default() && doc.layer_owns_back() {
		return false;
	}
	// An agent can open and the user can start typing before the next
	// keymap publication. Route the first character from the live widget.
	let Some(grid) = super::owning_grid(doc, tray) else {
		return false;
	};
	if !grid
		.with(doc, |grid, ui, term| {
			!grid.focused(ui)
				&& term
					.and_then(|term| term.screen().surfaces().live())
					.is_some_and(|live| View::forwards_keys(ui, grid.root(), live))
		})
		.unwrap_or(false)
	{
		return false;
	}
	grid.focus(doc);
	stencil_termview::keydown(doc, grid.root(), ev);
	if ev.is_stopped() || ev.is_prevented() {
		return ev.is_stopped();
	}
	if !super::keys::edits_grid(doc, &press) {
		doc.focus(tray);
	}
	false
}

/// Whether a web page in the focused pane's chat has the keyboard (a click
/// into a page omp showed).
///
/// The keys that reach the window are the page's,
/// not the program's, until Escape hands the keyboard back
/// ([`leave_web`]).
pub fn web_focused(app: &Tern) -> bool {
	app.session
		.focus_id()
		.and_then(|id| app.stage.surfaces(id))
		.is_some_and(|views| views.web_focused(&app.ui))
}

/// Escape hands the keyboard back from the focused pane's web page to its
/// chat, the page passive again; whether a page had it.
pub fn leave_web(app: &mut Tern) -> bool {
	let Some(id) = app.session.focus_id() else {
		return false;
	};
	let Tern { ui, stage, .. } = app;
	let left = stage
		.surfaces_only_mut(id)
		.is_some_and(|views| views.blur_web(ui));
	if left {
		// Tapping the page disengages a phone's composer. Escape is an
		// explicit handoff: the next physical key belongs to the transcript.
		if super::phone::client(app) {
			super::softkeys::resume(app, true);
			super::stage::focus_grid(app);
		}
		app.render();
	}
	left
}

/// Whether a `doc` in the focused pane's surfaces is being edited (a
/// double click into an omp plan).
///
/// The keys that reach the window are its
/// own, not the program's, until Escape ([`leave_doc`]) or a press outside
/// ends the editing.
pub fn doc_editing(app: &Tern) -> bool {
	app.session
		.focus_id()
		.and_then(|id| app.stage.surfaces(id))
		.is_some_and(|views| views.doc_editing(&app.ui))
}

/// Escape ends editing in the focused pane's `doc`, focus going back to the
/// pane; whether one was editing.
pub fn leave_doc(app: &mut Tern) -> bool {
	let Some(id) = app.session.focus_id() else {
		return false;
	};
	let Tern { ui, stage, .. } = app;
	let left = stage
		.surfaces_only_mut(id)
		.is_some_and(|views| views.leave_doc(ui));
	if left {
		app.render();
	}
	left
}

/// Does what the views asked of the window.
pub fn answer(app: &mut Tern, asks: Vec<Ask>) {
	for ask in asks {
		match ask {
			Ask::Copy(text) => {
				app.ui.copy(text);
				super::touch::haptic(app, super::touch::Haptic::Success);
			},
			Ask::Canvas { pane, event } => crate::plugins::canvas_event(app, pane, event),
			Ask::Note { pane, owner, id, act } => {
				crate::plugins::notes::event(app, pane, &owner, &id, act);
			},
			Ask::Open { pane, target, mods } => super::open_url(app, pane, &target, mods),
			Ask::OpenOutputPath { pane, cwd, paths, mods, owner } => {
				let pane = app.session.mirror_host(pane).unwrap_or(pane);
				super::termlinks::open_output_path(
					app,
					pane,
					cwd.as_deref().map(AsRef::as_ref),
					paths,
					mods,
					owner,
				);
			},
			Ask::OpenRow { pane, target } => {
				app.ui.clear_selection();
				super::open_url(app, pane, &target, Modifiers::default());
			},
			Ask::ReviewChanges { pane } => {
				if app.session.focus_id() != Some(pane) {
					app.session.focus(pane);
				}
				super::commands::Command::ReviewChanges.run(app);
			},
			Ask::MoveSession { pane } => {
				if app.session.focus_id() != Some(pane) {
					app.session.focus(pane);
				}
				super::picker::open_browse(app, super::picker::Browse::MoveSession);
			},
			Ask::Paged => app.render(),
			Ask::Compose { pane } => {
				if app.session.focus_id() != Some(pane) {
					app.session.focus(pane);
				}
				super::softkeys::resume(app, true);
				super::stage::focus_grid(app);
				app.render();
			},
			Ask::ReadFile { pane, key, id, path, limit } => {
				super::surface_read::ask(app, pane, key, id, &path, limit);
			},
			Ask::StatFile { pane, key, id, path } => {
				super::surface_read::stat(app, pane, key, id, &path);
			},
			Ask::ReadCommit { pane, key, id, hash } => {
				super::surface_commit::read(app, pane, key, id, hash);
			},
			Ask::OpenCommit { pane, hash } => super::surface_commit::open(app, pane, hash),
			Ask::ShowInFiles { pane, path } => {
				let path = path.strip_prefix("file://").unwrap_or(&path);
				super::files::phone::open_at(
					app,
					crate::session::hosts::host_of(pane),
					std::path::Path::new(path),
				);
			},
			Ask::Zoom { shots, at } => lightbox::open(app, shots, at),
			Ask::Annotate { target, bytes, name } => {
				super::annotate::open(app, target, &bytes, &name);
			},
			Ask::Diagram(source) => lightbox::open_diagram(app, &source),
			Ask::Figure { svg, source } => lightbox::open_figure(app, svg, source),
			Ask::Model { lang, source } => lightbox::open_model(app, &lang, source),
			Ask::Block { pane, key, event } => {
				app.session.block_event(pane, key.get(), event.to_string());
			},
			Ask::Run { pane, key, id, shell, code, cwd } => {
				runs::start(app, pane, key, id, shell, code, cwd.as_deref());
			},
			Ask::Stop { pane, key, id } => runs::stop(app, pane, key, id),
			Ask::Forget { pane, key, id } => runs::forget(app, pane, key, id),
			Ask::Media { pane, key, node, el, path, rev, link } => {
				surface_media::mount(app, pane, key, node, el, path, rev, link);
			},
			Ask::Unmedia { pane, key, node } => surface_media::unmount(app, pane, key, node),
			Ask::Gone { pane, key } => surface_media::forget(app, pane, key),
			Ask::Crashed { pane } => {
				if app.session.focus_id() == Some(pane) {
					super::stage::focus_grid(app);
				}
			},
			Ask::NeedSurfaceChunk { pane, chunk } => app.session.request_surface_chunk(pane, chunk),
			Ask::WakeWithAction { pane, event } => {
				if app
					.session
					.wake_with(pane, crate::session::WakeInput::Action(event))
				{
					app.render();
				}
			},
			Ask::KeepDraft { pane } => {
				let wake = app.session.settings.hibernate.wake_on_type;
				super::composer::keep_draft(app, pane, wake);
			},
			Ask::Menu { pane, key, node, item, x, y, items, from } => {
				let detail = if super::phone::on(app) {
					Detail::Line
				} else {
					Detail::Tooltip
				};
				let mut items = kit_menu(pane, key, &node, item.as_deref(), items, detail);
				if from.is_none()
					&& let Some(hit) = app.ui.hit_test(x, y)
					&& let Some(copy) = menus::copy_image_item(app, pane, hit)
				{
					items.insert(0, copy);
				}
				match from {
					Some(from) => menus::rise(app, from, x, y, items),
					None => menus::open_at(app, x, y, items),
				};
			},
			Ask::FieldMenu { pane, x, y } => menus::field_menu(app, pane, x, y),
			Ask::Attach { pane, anchor } => super::attach::menu(app, pane, anchor),
			Ask::EditDraft { pane } => {
				super::draft::open(app, pane);
			},
			Ask::Pasted { pane, text, card } => {
				super::draft::open_pasted(app, pane, &text, card);
			},
			Ask::Haptic(h) => super::touch::haptic(app, haptic(h)),
			Ask::EndTyping { pane } => super::softkeys::end_typing(app, pane),
		}
	}
}

/// The phone's feel for a view's [`tern_surface::Haptic`].
const fn haptic(h: tern_surface::Haptic) -> super::touch::Haptic {
	use tern_surface::Haptic as S;

	use super::touch::Haptic as T;
	match h {
		S::Selection => T::Selection,
		S::Light => T::Light,
		S::Medium => T::Medium,
		S::Rigid => T::Rigid,
		S::Success => T::Success,
		S::Warning => T::Warning,
		S::Error => T::Error,
	}
}

/// Where a surface menu row shows its detail line
/// ([`tern_surface::view::MenuItem::detail`]).
#[derive(Clone, Copy)]
enum Detail {
	/// As its tooltip, which a resting pointer shows.
	Tooltip,
	/// As a second line under its label: on the phone, where nothing hovers.
	Line,
}

/// Kit menu items for a surface node's context-menu `items`: icons, keycaps,
/// checks, radios, disabled and danger rows, separators, titles and
/// submenus; a detail line shows as `detail` says. Choosing one answers
/// [`tern_surface::View::menu_chosen`] for node `node` (row `item`).
fn kit_menu(
	pane: u64,
	key: SurfaceId,
	node: &str,
	item: Option<&str>,
	items: Vec<tern_surface::view::MenuItem>,
	detail: Detail,
) -> Vec<stencil_kit::MenuItem> {
	use tern_surface::view::MenuRow;
	items
		.into_iter()
		.map(|entry| {
			if !entry.actions.is_empty() {
				let label = entry
					.actions
					.iter()
					.map(|action| action.label.as_str())
					.collect::<Vec<_>>()
					.join(", ");
				let choose = |act: String| {
					let (node, item) = (node.to_owned(), item.map(str::to_owned));
					move |app: &mut Tern| {
						if let Some(views) = app.stage.surfaces_only_mut(pane) {
							views.menu_chosen(key, &node, item.as_deref(), &act);
						}
						app.render();
					}
				};
				let buttons = entry
					.actions
					.into_iter()
					.filter_map(|action| {
						let icon = action
							.icon
							.as_deref()
							.and_then(tern_surface::icons::named)?;
						let mut button = menus::IconAction::new(icon, action.label, choose(action.act));
						if action.danger {
							button = button.danger();
						}
						if let Some(held) = action.hold
							&& let Some(icon) = held.icon.as_deref().and_then(tern_surface::icons::named)
						{
							button = button.hold(icon, choose(held.act));
						}
						Some(button)
					})
					.collect();
				return menus::icon_actions_row(label, buttons);
			}
			match entry.row {
				MenuRow::Separator => stencil_kit::MenuItem::separator(),
				MenuRow::Header => stencil_kit::MenuItem::section(entry.label),
				MenuRow::Item if !entry.items.is_empty() => {
					let sub = kit_menu(pane, key, node, item, entry.items, detail);
					let mut row = stencil_kit::MenuItem::submenu(entry.label, sub)
						.disabled(entry.disabled.is_some());
					if let Some(icon) = entry.icon.as_deref().and_then(tern_surface::icons::named) {
						row = row.lead(icon);
					}
					row
				},
				MenuRow::Item => {
					let (node, item, act) = (node.to_owned(), item.map(str::to_owned), entry.act);
					let mut row = stencil_kit::MenuItem::new(entry.label)
						.disabled(entry.disabled.is_some())
						.on_click(move |doc: &mut Document| {
							let (node, item, act) = (node.clone(), item.clone(), act.clone());
							super::defer(doc, move |app| {
								if let Some(views) = app.stage.surfaces_only_mut(pane) {
									views.menu_chosen(key, &node, item.as_deref(), &act);
								}
								app.render();
							});
						});
					if let Some(icon) = entry.icon.as_deref().and_then(tern_surface::icons::named) {
						row = row.lead(icon);
					}
					if !entry.keys.is_empty() {
						row = row.keys(&stencil_kit::named_chord(&entry.keys));
					}
					if let Some(on) = entry.checked {
						row = if entry.radio.is_some() {
							row.radio(on)
						} else {
							row.checked(on)
						};
					}
					if entry.danger {
						row = row.danger();
					}
					match (entry.disabled.filter(|r| !r.is_empty()), entry.detail, detail) {
						(Some(reason), ..) => row.title(reason),
						(None, Some(line), Detail::Line) => row.detail(line),
						(None, Some(tip), Detail::Tooltip) => row.title(tip),
						(None, None, _) => row,
					}
				},
			}
		})
		.collect()
}

/// Mounts views of pane `pane`'s surfaces into its grid's mirror `mirror` (a
/// thumbnail).
///
/// Inline ones go into the mirror's copies of their blocks, with the dock
/// and overlays in the mirror too; screen-mode ones into the mirror's copy
/// of the cover ([`Grid::mirror_cover`]), which shows instead of the
/// mirrored cells while the pane is covered.
pub fn mirror(app: &mut Tern, pane: u64, mirror: NodeId) {
	let Tern { ui, stage, .. } = app;
	let Some(handle) = stage.grid_handle(pane) else {
		return;
	};
	let Some(views) = stage.surfaces_only_mut(pane) else {
		return;
	};
	handle.with_grid(ui, |grid, doc| {
		for m in &mut views.mounted {
			copy(doc, grid, m, mirror);
		}
	});
}

/// Mounts a copy of `m`'s view into `grid`'s mirror `mirror`: a screen
/// surface's into the mirror's cover, an inline one's into the mirror's
/// copy of its block, with the mirror's dock and layer ([`mirror_regions`]).
fn copy(ui: &mut Document, grid: &mut Grid, m: &mut Mounted, mirror: NodeId) {
	let hosts = if m.cover {
		let Some(cover) = grid.mirror_cover(ui, mirror) else {
			return;
		};
		Hosts { main: cover, dock: cover, layer: cover }
	} else {
		let Some(main) = grid.mirror_block(ui, mirror, m.key) else {
			return;
		};
		let (dock, layer) = mirror_regions(ui, mirror);
		Hosts { main, dock, layer }
	};
	let view = View::mount_copy(ui, hosts);
	view.set_hidden(ui, m.under);
	m.copies.push((mirror, view));
}

/// Mirror `mirror`'s `.tv-dock` and `.tv-layer`, which its inline surfaces'
/// copies share; created on first use.
fn mirror_regions(ui: &mut Document, mirror: NodeId) -> (NodeId, NodeId) {
	let mut dock = NodeId::default();
	let mut layer = NodeId::default();
	ui!(retain ui, mirror =>
		<div>
			<div ref={&mut dock} class="tv-dock"/>
			<div ref={&mut layer} class="tv-layer"/>
		</div>
	);
	(dock, layer)
}

/// Unmounts the views mounted into mirror `mirror` of pane `pane` (before
/// the grid removes it).
pub fn unmirror(app: &mut Tern, pane: u64, mirror: NodeId) {
	let Tern { ui, stage, .. } = app;
	let Some(views) = stage.surfaces_only_mut(pane) else {
		return;
	};
	for m in &mut views.mounted {
		for (_, view) in m.copies.extract_if(.., |(node, _)| *node == mirror) {
			// A copy's media slots stay empty: it tells the host nothing.
			drop(view.unmount(ui));
		}
	}
}

// ---------------------------------------------------------------- find

/// A find hit inside a surface: an occurrence of the query in a node's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeHit {
	/// The surface.
	pub key: SurfaceId,
	/// The surface's anchor range row (orders hits among the grid's).
	pub row: i64,
	/// The node.
	pub id:  String,
	/// Which occurrence in the node's own text, from 0; `None`: the whole
	/// node (a command block).
	pub nth: Option<usize>,
}

/// Whether `node` or any descendant is an actionable composer `exit` part
/// (omp viewing a subagent), matching `tern_surface`'s `has_ancestors`.
fn has_exit_action(
	doc: &stencil_term::surface::Document,
	node: &stencil_term::surface::Node,
) -> bool {
	(part::composer(node) == Some("exit")
		&& node
			.prop("actions")
			.and_then(Value::as_object)
			.and_then(|actions| actions.get("click"))
			.and_then(Value::as_str)
			.is_some())
		|| doc.children(node).any(|child| has_exit_action(doc, child))
}

/// Whether `surfaces` have no program running and a hibernated session
/// surface in its place ([`stencil_term::SurfaceState::Hibernated`]):
/// what its views edit stays here until the pane wakes.
fn asleep(surfaces: &stencil_term::Surfaces) -> bool {
	surfaces.live_id().is_none() && surfaces.hibernated().is_some()
}

/// The surface the pane's keys edit ([`Views::editing`]): the live one,
/// else, asleep, the hibernated session surface.
fn editing_id(surfaces: &stencil_term::Surfaces) -> Option<SurfaceId> {
	if asleep(surfaces) {
		surfaces.active_inline_id()
	} else {
		surfaces.live_id()
	}
}

/// Every occurrence of `query` in the nodes of `term`'s inline surfaces
/// (a command block's: those of the native view `views` show it in), by
/// anchor row, then document order, then place in the node.
pub fn find_hits(term: &Terminal, views: &Views, query: &Query) -> Vec<NodeHit> {
	let screen = term.screen();
	let mut hits = Vec::new();
	for (row, key) in screen.anchors() {
		let Some(surface) = screen.surfaces().get(key) else {
			continue;
		};
		let doc = surface.doc();
		let Some(main) = doc.get("main") else {
			continue;
		};
		// A command block showing its lens's native view is searched there;
		// showing its raw output, it is found by that output's text and
		// rings as a whole.
		let root = if surface.mode() == SurfaceMode::Block {
			let Some(block) = main.children().first() else {
				continue;
			};
			if let Some(native) = views
				.block_native(key, surface, block)
				.and_then(|id| doc.get(id))
			{
				native
			} else {
				if surface
					.block_text()
					.is_some_and(|text| query.find_in(&text).next().is_some())
				{
					hits.push(NodeHit { key, row, id: block.to_string(), nth: None });
				}
				continue;
			}
		} else {
			main
		};
		let mut stack = vec![root];
		while let Some(node) = stack.pop() {
			let n = query.find_in(&stencil_term::searchable_text(node)).count();
			hits.extend((0..n).map(|nth| NodeHit {
				key,
				row,
				id: node.id().to_owned(),
				nth: Some(nth),
			}));
			let mark = stack.len();
			stack.extend(doc.children(node));
			stack[mark..].reverse();
		}
	}
	hits
}

/// Whether a surface's main content, dock or native lens view holds `text`.
#[cfg(native)]
pub fn shows(term: &Terminal, text: &str) -> bool {
	term.screen().surfaces().iter().any(|surface| {
		let doc = surface.doc();
		let mut stack: Vec<_> = ["main", "native", "dock"]
			.into_iter()
			.filter_map(|id| doc.get(id))
			.collect();
		while let Some(node) = stack.pop() {
			if stencil_term::searchable_text(node).contains(text) {
				return true;
			}
			stack.extend(doc.children(node));
		}
		false
	})
}

// ---------------------------------------------------------------- play

/// The `surface-play` world command (see the module docs).
#[derive(Clone, Debug, PartialEq, Grammar)]
pub enum Play {
	/// Replays a surface protocol recording into the focused pane, restarted
	/// as a stand-in `omp` first.
	///
	/// `from` starts after a frame (continuing a play in the focused pane),
	/// `until` stops after one; `paced` plays it at its recorded pace instead
	/// of at once.
	#[op("surface-play {file} [from {from}] [until {until}] [paced]")]
	Recording {
		/// The recording (JSONL).
		file:  Fixture,
		/// Start after this frame.
		from:  Option<Mark>,
		/// Stop after this frame.
		until: Option<Mark>,
		/// Play at the recorded pace, else at once.
		paced: bool,
	},
	/// Replays a surface protocol recording at its recorded pace, this many
	/// times faster.
	#[op("surface-play {file} [from {from}] [until {until}] paced {times}")]
	Faster {
		/// The recording (JSONL).
		file:  Fixture,
		/// Start after this frame.
		from:  Option<Mark>,
		/// Stop after this frame.
		until: Option<Mark>,
		/// How many times faster than recorded.
		times: Times,
	},
}

/// How many times faster than recorded a paced play goes: finite and over
/// zero.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Times(f64);

impl FromStr for Times {
	type Err = &'static str;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		s.parse::<f64>()
			.ok()
			.filter(|t| t.is_finite() && *t > 0.0)
			.map(Self)
			.ok_or("a speed is a number over 0")
	}
}

impl fmt::Display for Times {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{}", self.0)
	}
}

impl Arg for Times {}

/// A frame of a recording: `<seq>` (the first frame with that sequence
/// number, whatever its surface) or `<sf>#<seq>` (surface `sf`'s).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
	/// The surface's wire id, when given.
	pub sf:  Option<String>,
	/// The frame's sequence number.
	pub seq: u64,
}

impl Mark {
	/// Whether frame `body` is this one.
	#[cfg(native)]
	fn is(&self, body: &Value) -> bool {
		body.get("s").and_then(Value::as_u64) == Some(self.seq)
			&& self
				.sf
				.as_deref()
				.is_none_or(|sf| body.get("sf").and_then(Value::as_str) == Some(sf))
	}
}

/// `<seq>` or `<sf>#<seq>`.
impl FromStr for Mark {
	type Err = &'static str;

	fn from_str(word: &str) -> Result<Self, Self::Err> {
		const BAD: &str = "a frame is <seq> or <sf>#<seq>";
		match word.rsplit_once('#') {
			Some((sf, seq)) => {
				Ok(Self { sf: Some(sf.to_owned()), seq: seq.parse().map_err(|_| BAD)? })
			},
			None => Ok(Self { sf: None, seq: word.parse().map_err(|_| BAD)? }),
		}
	}
}

impl fmt::Display for Mark {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match &self.sf {
			Some(sf) => write!(f, "{sf}#{}", self.seq),
			None => write!(f, "{}", self.seq),
		}
	}
}

impl Arg for Mark {}

impl Play {
	/// The pace: this many times faster than recorded; `None`: at once.
	#[cfg(native)]
	const fn pace(&self) -> Option<f64> {
		match self {
			Self::Recording { paced: true, .. } => Some(1.0),
			Self::Recording { paced: false, .. } => None,
			Self::Faster { times: Times(times), .. } => Some(*times),
		}
	}

	/// Feeds the recording into the focused pane: at once ([`feed`]), or
	/// paced ([`Plays`]).
	#[cfg(native)]
	pub fn run(&self, app: &mut Tern) -> Result<Settle<Tern>, CommandError> {
		let (Self::Recording { file, from, until, .. } | Self::Faster { file, from, until, .. }) =
			self;
		let text = std::fs::read_to_string(file.path())
			.map_err(|e| CommandError::Failed(format!("{}: {e}", file.path().display())))?;
		let absent = app
			.session
			.focused()
			.is_none_or(|pane| StandIn::of(pane) == StandIn::Absent);
		if from.is_some() && absent {
			return Err(CommandError::Failed(String::from(
				"surface-play from <frame> continues a recording playing in the focused pane",
			)));
		}
		let messages =
			messages(&text, from.as_ref(), until.as_ref()).map_err(CommandError::Failed)?;
		let Some(times) = self.pace() else {
			return feed(
				app,
				&messages
					.into_iter()
					.flat_map(|(_, bytes)| bytes)
					.collect::<Vec<_>>(),
			);
		};
		let Some(pane) = listener(app)? else {
			return Ok(Settle::Retry(listening));
		};
		if app.plays.in_pane(pane) {
			return Err(CommandError::Failed(String::from(
				"a paced recording is still playing in the focused pane",
			)));
		}
		let first = messages.first().map_or_default(|(t, _)| *t);
		let queue = messages
			.into_iter()
			.map(|(t, bytes)| (t - first, bytes))
			.collect();
		app.plays
			.playing
			.push(Paced { pane, times, start: app.ui.now, queue });
		pump(app);
		Ok(Settle::NONE)
	}
}

/// Recordings playing at their recorded pace (`surface-play … paced`), each
/// into the pane it started in; [`pump`] feeds them on the document clock.
#[cfg(native)]
#[derive(Default)]
pub struct Plays {
	/// The recordings with messages still to feed.
	playing: Vec<Paced>,
	/// When the pending [`pump`] timer fires (document ms).
	wake:    Option<f64>,
}

#[cfg(native)]
impl Plays {
	/// Whether any pane still has frames due on the document clock.
	pub(super) fn any(&self) -> bool {
		!self.playing.is_empty()
	}

	/// Whether the pane still has frames due on the document clock.
	pub(super) fn in_pane(&self, pane: u64) -> bool {
		self.playing.iter().any(|p| p.pane == pane)
	}
}

/// A recording playing at its pace ([`Plays`]).
#[cfg(native)]
struct Paced {
	/// The pane it plays into.
	pane:  u64,
	/// How many times faster than recorded.
	times: f64,
	/// Document time (ms) its first message was due.
	start: f64,
	/// Messages not fed yet, in order: recorded ms after the first, bytes.
	queue: VecDeque<(f64, Vec<u8>)>,
}

/// Feeds every paced recording's messages due by now into its pane (one
/// whose pane closed stops), applies what they raised, and sets a timer for
/// the next one due.
#[cfg(native)]
#[derive(Clone, Copy)]
struct PumpPlays;

#[cfg(native)]
struct PlaysWired;

#[cfg(native)]
fn pump(app: &mut Tern) {
	let now = app.ui.now;
	let Tern { plays, session, .. } = app;
	if plays.wake.is_some_and(|w| w <= now) {
		plays.wake = None;
	}
	let mut fed = false;
	let mut next: Option<f64> = None;
	plays.playing.retain_mut(|play| {
		let Some(term) = session.pane_mut(play.pane).and_then(|p| p.term.as_mut()) else {
			return false;
		};
		let due = |at: f64| play.start + at / play.times;
		while let Some((_, bytes)) = play.queue.pop_front_if(|(at, _)| due(*at) <= now) {
			term.screen_mut().feed(&bytes);
			fed = true;
		}
		let Some((at, _)) = play.queue.front() else {
			return false;
		};
		let at = due(*at);
		next = Some(next.map_or(at, |n: f64| n.min(at)));
		true
	});
	if let Some(due) = next
		&& plays.wake.is_none_or(|w| due < w)
	{
		plays.wake = Some(due);
		let stage = app.stage.root();
		if app.ui.state::<PlaysWired>(stage).is_none() {
			app.ui.set_state(stage, PlaysWired);
			app.ui.on_action::<PumpPlays>(stage, |doc, _| {
				super::defer(doc, pump);
				true
			});
		}
		app.ui.after_for(stage, due - now, move |doc| {
			doc.emit(stage, PumpPlays);
		});
	}
	if fed {
		// Fed bytes raise events (titles, surface changes) that only a poll
		// applies, and the silent stand-in never wakes one; text and cursor
		// moves (`pty` lines) change only the screens, which no poll sees.
		app.poll_and_render_screens();
	}
}

/// Feeds `bytes` into the focused pane as if its program printed them, once
/// the stand-in runs there ([`listener`]), then runs again once it listens.
///
/// # Errors
/// No pane has focus.
#[cfg(native)]
pub fn feed(app: &mut Tern, bytes: &[u8]) -> Result<Settle<Tern>, CommandError> {
	let Some(id) = listener(app)? else {
		return Ok(Settle::Retry(listening));
	};
	if let Some(term) = app.session.pane_mut(id).and_then(|p| p.term.as_mut()) {
		term.screen_mut().feed(bytes);
	}
	// Fed bytes raise events (titles, surface changes) that only a poll
	// applies, and the silent stand-in never wakes one.
	app.session.poll();
	app.render();
	Ok(Settle::After(PLAYED_MS))
}

/// The focused pane once the stand-in listens there (see [`StandIn`]);
/// `None` while it starts, restarting the pane as the stand-in first.
///
/// # Errors
/// No pane has focus.
#[cfg(native)]
fn listener(app: &mut Tern) -> Result<Option<u64>, CommandError> {
	let unfocused = || CommandError::Failed(String::from("no pane has focus"));
	let id = app.session.focus_id().ok_or_else(unfocused)?;
	let pane = app.session.pane_mut(id).ok_or_else(unfocused)?;
	match StandIn::of(pane) {
		StandIn::Listening => Ok(Some(id)),
		StandIn::Starting => Ok(None),
		StandIn::Absent => {
			pane.agent.command = Some(String::from(STAND_IN));
			app.session.restart(id);
			Ok(None)
		},
	}
}

/// Whether the focused pane is ready to play a recording.
///
/// A recording plays over a program that reads what the pane answers it
/// (acks, `resize`/`visible` events, errors) as omp would. A shell would
/// read them as typing and redraw its prompt over the anchor rows, so the
/// pane is restarted as a block running the stand-in ([`STAND_IN`]) through
/// the login shell, the way an agent block runs its command: no prompt,
/// no shell integration, the same screen on every machine.
#[cfg(native)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StandIn {
	/// It runs, echo off, and reads: play.
	Listening,
	/// The pane was restarted as the stand-in, which has not set up yet.
	Starting,
	/// The pane runs something else.
	Absent,
}

/// The stand-in: titles the pane `omp`, turns echo and line editing off
/// (long answers never wait on a line), hides the cursor as omp does before
/// its first frame, then reads its input into nothing until Ctrl+C. The
/// cursor goes only after the terminal is set up, so a hidden cursor means
/// it listens.
#[cfg(native)]
const STAND_IN: &str =
	"stty -echo -icanon; printf '\\033]2;omp\\007\\033[?25l'; exec cat >/dev/null";

#[cfg(native)]
impl StandIn {
	/// Where `pane` is.
	fn of(pane: &Pane) -> Self {
		if pane.agent.command.as_deref() != Some(STAND_IN) {
			return Self::Absent;
		}
		let set_up = pane.alive()
			&& pane
				.term
				.as_ref()
				.is_some_and(|t| t.screen().cursor().is_none());
		if set_up {
			Self::Listening
		} else {
			Self::Starting
		}
	}
}

/// The focused pane's stand-in listens (a [`Settle::Retry`] condition).
#[cfg(native)]
fn listening(app: &Tern) -> bool {
	app.session
		.focus_id()
		.and_then(|id| app.session.pane(id))
		.is_some_and(|p| StandIn::of(p) == StandIn::Listening)
}

/// The terminal-bound bytes of a recording's `out` `q`/`o`/`t`/`f`/`x`/`b`
/// messages after frame `from` and through frame `until`, one entry per
/// message with its recorded time `t` (ms; a line without one keeps the
/// previous line's): each as `ESC _ tsp;<verb>[;<params>];<body> ESC \`,
/// chunked past [`CHUNK`], its `osc` lines as `ESC ] <body> BEL` and its
/// `pty` lines as their bodies. A blob recorded as its size only (`<N base64
/// chars>`) is left out.
///
/// # Errors
/// A line that is not JSON.
#[cfg(native)]
fn messages(
	recording: &str,
	from: Option<&Mark>,
	until: Option<&Mark>,
) -> Result<Vec<(f64, Vec<u8>)>, String> {
	let mut played = Vec::new();
	let mut started = from.is_none();
	let mut chunks = 0u32;
	let mut t = 0.0;
	for (n, line) in recording
		.lines()
		.enumerate()
		.filter(|(_, l)| !l.trim().is_empty())
	{
		let message: Value =
			serde_json::from_str(line).map_err(|e| format!("line {}: {e}", n + 1))?;
		t = message.get("t").and_then(Value::as_f64).unwrap_or(t);
		let verb = message
			.get("verb")
			.and_then(Value::as_str)
			.unwrap_or_default();
		if message.get("dir").and_then(Value::as_str) != Some("out")
			|| !matches!(verb, "q" | "o" | "t" | "s" | "f" | "x" | "b" | "osc" | "pty")
		{
			continue;
		}
		let body = message.get("body").cloned().unwrap_or(Value::Null);
		let frame = verb == "f";
		if !started {
			started = frame && from.is_some_and(|m| m.is(&body));
			continue;
		}
		let mut out = Vec::new();
		if verb == "osc" || verb == "pty" {
			if let Some(text) = body.as_str() {
				if verb == "osc" {
					out.extend_from_slice(b"\x1b]");
					out.extend_from_slice(text.as_bytes());
					out.push(0x07);
				} else {
					out.extend_from_slice(text.as_bytes());
				}
				played.push((t, out));
			}
			continue;
		}
		let (params, payload) = if verb == "b" {
			let Some(data) = body.as_str().filter(|b| !b.starts_with('<')) else {
				continue;
			};
			let params: String = message
				.get("params")
				.and_then(Value::as_object)
				.map_or_default(|p| {
					p.iter()
						.filter_map(|(k, v)| Some(format!(";{k}={}", v.as_str()?)))
						.collect()
				});
			(params, data.to_owned())
		} else {
			(String::new(), body.to_string())
		};
		if payload.len() <= CHUNK {
			encode(&mut out, verb, &params, None, payload.as_bytes());
		} else {
			chunks += 1;
			let id = format!("p{chunks}");
			let parts: Vec<&[u8]> = stencil_term::tsp_chunks(payload.as_bytes(), CHUNK).collect();
			for (i, part) in parts.iter().enumerate() {
				encode(&mut out, verb, &params, Some((&id, i + 1 < parts.len())), part);
			}
		}
		played.push((t, out));
		if frame && until.is_some_and(|m| m.is(&body)) {
			break;
		}
	}
	Ok(played)
}

/// The bytes `surface-play` feeds for the whole of `recording`.
#[cfg(test)]
pub(crate) fn recorded(recording: &str) -> Vec<u8> {
	messages(recording, None, None)
		.expect("a TSP recording")
		.into_iter()
		.flat_map(|(_, bytes)| bytes)
		.collect()
}

/// An omp chat showing its composer, its focused field (`k.line/input`)
/// given `props`, what the window writes to omp going to `link`.
#[cfg(test)]
pub(crate) fn omp_chat(props: Value, link: impl Into<Box<dyn stencil_term::Link>>) -> Terminal {
	let mut screen = stencil_term::Screen::with_config(160, 48, stencil_term::Config {
		surfaces: true,
		..stencil_term::Config::default()
	});
	let hello = json!({"q": "hello", "v": [1], "app": "omp", "features": ["edit", "send"]});
	screen.feed(format!("\x1b_tsp;q;{hello}\x1b\\").as_bytes());
	for line in include_str!("../../goldens/fixtures/omp-chat.jsonl").lines() {
		let mut value: Value = serde_json::from_str(line).expect("fixture JSON");
		if value["verb"] == "f" && value["body"]["s"] == 1 {
			value["body"]["ops"]
				.as_array_mut()
				.expect("ops")
				.push(json!(["set", "k.line/input", props]));
		}
		let verb = value["verb"].as_str().expect("verb");
		if value["dir"] == "out" && matches!(verb, "o" | "f") {
			screen.feed(format!("\x1b_tsp;{verb};{}\x1b\\", value["body"]).as_bytes());
		}
	}
	Terminal::remote(screen, link, &stencil_term::Inbox::new())
}

/// Appends one TSP message:
/// `ESC _ tsp;<verb><params>[;c=<id>[;m=1]];<body> ESC \` (`params` is
/// `;k=v…` or empty).
#[cfg(native)]
fn encode(out: &mut Vec<u8>, verb: &str, params: &str, chunk: Option<(&str, bool)>, body: &[u8]) {
	out.extend_from_slice(b"\x1b_tsp;");
	out.extend_from_slice(verb.as_bytes());
	out.extend_from_slice(params.as_bytes());
	if let Some((id, more)) = chunk {
		out.extend_from_slice(format!(";c={id}").as_bytes());
		if more {
			out.extend_from_slice(b";m=1");
		}
	}
	out.push(b';');
	out.extend_from_slice(body);
	out.extend_from_slice(b"\x1b\\");
}

/// A cell dimension as px.
#[expect(clippy::cast_precision_loss, reason = "cell sizes are small")]
const fn px(v: u32) -> f32 {
	v as f32
}

#[cfg(test)]
mod tests;
