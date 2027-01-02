//! The harness every surface test drives: a pane whose screen receives TSP
//! bytes and whose [`View`] draws them into a `stencil-ui` document.
#![allow(dead_code, reason = "each test file uses its own subset of the harness")]

use std::{cell::Cell, rc::Rc};

use serde_json::{Value, json};
use stencil_math::{Size, Vec2};
use stencil_term::{Config, Screen};
use stencil_ui::{
	Document, Event, EventKind, InputEvent, Key, Modifiers, NodeId, Physical, Pointer,
	PointerButton, PointerType, ScrollBehavior, Tag,
	css::{Keyword, Property},
};
use tern_icons::Icon;
use tern_surface::{
	Chat, ChatWidth, Checkout, Env, Hosts, Intro, MessageTimes, Output, Place, Pull, Tags, View,
	view::{DESIGN_FONT, TAB_WIDTH},
};

/// Regions for a view: three hosts appended to the body.
fn body_hosts(ui: &mut Document) -> Hosts {
	let body = ui.body();
	let mut host = || {
		let el = ui.create(Tag::Div);
		ui.append(body, el);
		el
	};
	Hosts { main: host(), dock: host(), layer: host() }
}

/// A finger.
pub const FINGER: Pointer =
	Pointer { kind: PointerType::Touch, id: 1, pressure: 0.5, primary: true, ..Pointer::MOUSE };

pub struct App {
	pub ui: Document,
}

/// A pane: the app, its screen and view.
pub struct Pane {
	pub app:             App,
	pub screen:          Screen,
	pub view:            View,
	/// A second view of the same surfaces in the same document, as another
	/// pane's chat beside this one ([`Pane::mount_beside`]).
	pub beside:          Option<View>,
	pub seq:             u64,
	/// The chat style synced with.
	pub chat:            Chat,
	/// Which messages show their footer unhovered (Tern's "Message times").
	pub times:           MessageTimes,
	/// The interface font size synced with (px; drives region CSS `zoom`).
	pub ui_font:         f32,
	/// The terminal's font size synced with (px).
	pub font:            f32,
	/// The grid cell synced with (px).
	pub cell:            Size,
	/// Columns per tab stop in native output.
	pub tab_width:       u8,
	/// Tern's Edits setting on Split ([`tern_surface::Env::split_diffs`]).
	pub split_diffs:     bool,
	/// Draw swipe-card asks as plain forms.
	pub plain_ask:       bool,
	/// Animation clock in milliseconds.
	pub now:             f64,
	/// Thoughts stay open (Tern's thinking "Inline"): with [`Self::work`],
	/// they read inline in their runs, not folding into the call after them.
	pub thoughts:        bool,
	/// Tern's "Thought lines": how many lines a folded thought step shows.
	pub thought_lines:   u8,
	/// Code without its own `wrap` wraps (Tern's "Wrap code").
	pub wrap:            bool,
	/// The host pane is its tab's focus.
	pub focused:         bool,
	/// The composer folds while the pane is unfocused (Tern's "Keep composer
	/// open" off).
	pub fold:            bool,
	/// The host window has keyboard focus.
	pub window:          bool,
	/// Runs of work fold under one head (Tern's work fold).
	pub work:            bool,
	/// A finished run reads as its head and the steps it holds (Tern's
	/// "Fold finished work").
	pub finished:        bool,
	/// The host's caption for the composer.
	pub caption:         String,
	/// The directory the host names for the composer bar: its label and
	/// whole path.
	pub place:           (String, String),
	/// The host's tags for the composer bar: the omp profile and the pull
	/// request (number, URL).
	pub tags:            (String, Option<(u64, String)>),
	/// The host's checkout for the composer bar chip ([`Tags::git`]).
	pub git:             Option<Checkout>,
	/// Programs' settings open as a window
	/// ([`tern_surface::Env::settings_window`]).
	pub window_settings: bool,
	/// The composer draws its Markdown.
	pub markdown:        bool,
	/// A plain click opens links.
	pub plain:           bool,
	/// The host runs shell code.
	pub run:             bool,
	/// Command blocks show their native view.
	pub native:          bool,
	/// The host is a phone ([`tern_surface::Env::phone`]).
	pub phone:           bool,
	/// The host attaches to the prompt ([`tern_surface::Env::attach`]).
	pub attach:          bool,
	/// The host edits drafts in its own editor
	/// ([`tern_surface::Env::draft_editor`]).
	pub draft_editor:    bool,
	/// The host draws the pane out of sight, for a picture of it
	/// ([`tern_surface::Env::visible`] off).
	pub unseen:          bool,
	/// The host element `main` flows in: unclipped, or a scroller
	/// ([`Pane::clip`]).
	pub host:            NodeId,
	/// The host's Markdown images ([`tern_surface::Env::images`]).
	pub images:          Option<stencil_markdown_view::OnImage>,
	/// Their version ([`tern_surface::Env::images_version`]).
	pub images_version:  u64,
}

impl Pane {
	/// A pane whose program applies `edit` events.
	pub fn new() -> Self {
		Self::for_program(&["edit"])
	}

	/// A pane whose program's `hello` lists `features`.
	pub fn for_program(features: &[&str]) -> Self {
		<stencil_effects::Effects as stencil_ui::Plugin>::register();
		let mut app = App { ui: Document::new() };
		let ui = &mut app.ui;
		<stencil_effects::Effects as stencil_ui::Plugin>::install(ui);
		stencil_kit::install(ui, &[&stencil_theme_geist::GEIST, &stencil_theme_geist::PRODUCT]);
		stencil_kit::add_sheets(ui, stencil_markdown_view::SHEETS);
		<stencil_markdown_view::Markdown as stencil_ui::Plugin>::register();
		<stencil_markdown_view::Markdown as stencil_ui::Plugin>::install(ui);
		stencil_termview::add_symbols(&mut ui.fonts);
		// As the hosts do: the grid's sheet lays out the mini terminals.
		stencil_kit::add_sheets(ui, &[stencil_termview::SHEET]);
		stencil_kit::add_sheets(ui, tern_surface::SHEETS);
		ui.set_viewport(800.0, 600.0, 1.0);
		// Everything laid out, as a full-content capture: [`Pane::clip`]
		// makes `main`'s host a scroller its windows follow.
		ui.set_lazy(false);
		let hosts = body_hosts(ui);
		let main = hosts.main;
		let view = View::mount(ui, hosts);
		let mut screen = Screen::with_config(100, 30, Config { surfaces: true, ..Config::default() });
		screen.feed(&apc("q", &json!({"q": "hello", "v": [1], "app": "omp", "features": features})));
		// As omp opens its session: the chat style reads omp's surfaces only.
		screen.feed(&apc("o", &json!({"id": "s1", "mode": "inline", "role": "omp.session"})));
		Self {
			app,
			screen,
			view,
			beside: None,
			seq: 0,
			chat: Chat::Reader,
			times: MessageTimes::OnDemand,
			// The sheets' own size: no zoom by default, so their px are window px.
			ui_font: DESIGN_FONT,
			font: DESIGN_FONT,
			cell: Size::new(7.2, 17.0),
			tab_width: TAB_WIDTH,
			split_diffs: false,
			plain_ask: false,
			now: 0.0,
			thoughts: false,
			thought_lines: 1,
			wrap: false,
			focused: true,
			fold: true,
			window: true,
			work: false,
			finished: false,
			caption: String::new(),
			place: (String::new(), String::new()),
			tags: (String::new(), None),
			git: None,
			window_settings: false,
			markdown: false,
			plain: false,
			run: false,
			native: true,
			phone: false,
			attach: false,
			draft_editor: false,
			unseen: false,
			host: main,
			images: None,
			images_version: 0,
		}
	}

	/// Mounts [`Self::beside`] below this view's regions.
	pub fn mount_beside(&mut self) {
		let hosts = body_hosts(&mut self.app.ui);
		self.beside = Some(View::mount(&mut self.app.ui, hosts));
	}

	/// Makes `main`'s host a scroller `height` px tall that its windows
	/// follow (engine virtualization on, as in a host pane).
	pub fn clip(&mut self, height: f32) {
		let ui = &mut self.app.ui;
		ui.set_style(self.host, format!("height:{height}px;overflow-y:auto"));
		ui.set_lazy(true);
		ui.update(self.now);
	}

	/// Hides `main`'s host (a pane in a tab out of sight) or shows it again.
	pub fn hide(&mut self, hidden: bool) {
		let ui = &mut self.app.ui;
		if hidden {
			ui.style(self.host).set(Property::Display, Keyword::None);
		} else {
			ui.style(self.host).clear(Property::Display);
		}
		ui.update(self.now);
	}

	/// Takes the whole pane out of sight as its tab going away does (nothing
	/// of it laid out, the view told [`View::away`]), or shows it again for
	/// the next sync, whose frame is laid out after it.
	pub fn away(&mut self, away: bool) {
		let ui = &mut self.app.ui;
		let body = ui.body();
		if away {
			self.view.away();
			ui.style(body).set(Property::Display, Keyword::None);
			ui.update(self.now);
		} else {
			ui.style(body).clear(Property::Display);
		}
	}

	/// Scrolls `main`'s host ([`Pane::clip`]) to `top` at once.
	pub fn scroll_to(&mut self, top: f32) {
		let ui = &mut self.app.ui;
		ui.update(self.now);
		ui.scroll_to(self.host, 0.0, top, ScrollBehavior::Instant);
		ui.update(self.now);
	}

	/// Scrolls `main`'s host to its end at once.
	pub fn scroll_end(&mut self) {
		self.app.ui.update(self.now);
		let end = self.app.ui.max_scroll(self.host)[1];
		self.scroll_to(end);
	}

	/// `main`'s host scroll offset.
	pub fn scroll_top(&self) -> f32 {
		self.app.ui.node(self.host).scroll[1]
	}

	/// The `.sf-main` region: `main`'s virtual container.
	pub fn region(&self) -> NodeId {
		self.app.ui.children(self.host)[0]
	}

	/// Shows `main` from `top` to `bottom` through its host
	/// ([`Pane::clip`], [`Pane::scroll_to`]) and syncs.
	pub fn sync_range(&mut self, top: f32, bottom: f32) -> bool {
		self.clip(bottom - top);
		self.scroll_to(top);
		self.sync()
	}

	/// Applies `ops` as one frame.
	pub fn frame(&mut self, ops: Value) {
		self.seq += 1;
		self
			.screen
			.feed(&apc("f", &json!({"sf": "s1", "s": self.seq, "ops": ops})));
	}

	/// Puts `nodes` in `main`.
	pub fn main(&mut self, nodes: &[Value]) {
		self.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": nodes}]]));
		self.sync();
	}

	/// The events queued since the last take.
	pub fn events(&mut self) -> Vec<Value> {
		self
			.view
			.take()
			.into_iter()
			.filter_map(|out| match out {
				Output::Event(ev) => Some(ev),
				_ => None,
			})
			.collect()
	}

	/// Syncs and fits the live surface (else the newest, closed); returns
	/// whether the DOM changed.
	pub fn sync(&mut self) -> bool {
		self.draw(true)
	}

	/// Fits the live surface without syncing it first: a host frame laid
	/// out before its view synced what the program sent.
	pub fn fit(&mut self) -> bool {
		self.draw(false)
	}

	/// [`Self::sync`] (`sync`) or [`Self::fit`].
	fn draw(&mut self, sync: bool) -> bool {
		let surfaces = self.screen.surfaces();
		let surface = surfaces
			.live()
			.or_else(|| surfaces.iter().next_back())
			.expect("a surface");
		let env = Env {
			surfaces:          self.screen.surfaces(),
			dark:              false,
			reduce_motion:     self.app.ui.reduced_motion,
			font:              self.font,
			ui_font:           self.ui_font,
			cell:              self.cell,
			advance:           self.cell.w,
			now:               self.now,
			visible:           !self.unseen,
			sized_headings:    false,
			theme_markdown:    false,
			split_diffs:       self.split_diffs,
			plain_ask:         self.plain_ask,
			tab_width:         self.tab_width,
			fold_work:         self.work,
			fold_finished:     self.finished,
			expand_thoughts:   self.thoughts,
			thought_lines:     self.thought_lines,
			wrap_code:         self.wrap,
			chat:              self.chat,
			focused:           self.focused,
			fold_unfocused:    self.fold,
			window_focused:    self.window,
			phone:             self.phone,
			compact:           false,
			caption:           tern_surface::Caption { title: &self.caption, ..Default::default() },
			place:             Place {
				label: &self.place.0,
				path:  &self.place.1,
				icon:  Icon::Folder,
			},
			dir:               "",
			tags:              Tags {
				profile: &self.tags.0,
				pull:    self.tags.1.as_ref().map(|(number, url)| Pull {
					number: *number,
					url,
					title: "",
				}),
				git:     self.git.as_ref(),
			},
			chat_width:        ChatWidth::Standard,
			times:             self.times,
			intro:             Intro::default(),
			settings_window:   self.window_settings,
			native_editing:    true,
			markdown_composer: self.markdown,
			plain_links:       self.plain,
			run_code:          self.run,
			native_output:     self.native,
			images:            self.images.clone(),
			images_version:    self.images_version,
			attach:            self.attach,
			draft_editor:      self.draft_editor,
			web:               None,
		};
		self.app.ui.begin_layout_batch();
		let mut synced = false;
		for view in std::iter::once(&mut self.view).chain(&mut self.beside) {
			synced |= sync && view.sync(&mut self.app.ui, surface, &env);
		}
		self.app.ui.update(self.now);
		let (view, beside) = (&mut self.view, &mut self.beside);
		let mut fitted = false;
		stencil_ui::finish_layout_with(
			&mut self.app,
			|app| &mut app.ui,
			|app| {
				for view in std::iter::once(&mut *view).chain(beside.as_mut()) {
					fitted |= view.fit(&mut app.ui, surface, &env);
				}
			},
		);
		synced || fitted
	}

	/// Elements with `data-id` = `id`.
	pub fn el(&self, id: &str) -> Option<NodeId> {
		self.app.ui.nodes.iter().find_map(|(nid, node)| {
			let attached = self.app.ui.is_attached(nid);
			(attached
				&& node
					.attr("data-id".into())
					.and_then(|v| v.text())
					.is_some_and(|v| v == id))
			.then_some(nid)
		})
	}

	/// The menu row of action `act`.
	pub fn row(&self, act: &str) -> NodeId {
		self
			.app
			.ui
			.query_all(&format!(".sf-menu-item[data-act=\"{act}\"]"))
			.expect("selector")
			.first()
			.copied()
			.expect("row drawn")
	}

	/// The middle of `el`.
	pub fn middle(&mut self, el: NodeId) -> Vec2 {
		self.app.ui.rect(el).raw().center()
	}

	/// The text of `el`'s child with class `class`.
	pub fn child_text(&self, el: NodeId, class: &str) -> String {
		let ui = &self.app.ui;
		let kid = ui
			.children(el)
			.iter()
			.copied()
			.find(|&c| ui.has_class(c, class))
			.expect("child drawn");
		ui.text_content(kid)
	}

	/// `el`'s child with class `class`.
	pub fn child(&self, el: NodeId, class: &str) -> NodeId {
		let ui = &self.app.ui;
		ui.children(el)
			.iter()
			.copied()
			.find(|&c| ui.has_class(c, class))
			.expect("child drawn")
	}

	/// The words a section's head shows (hidden head children left out).
	pub fn shown_head(&self, section: NodeId) -> String {
		let ui = &self.app.ui;
		let title = self.child(self.child(section, "sf-section-head"), "sf-head");
		ui.children(title)
			.iter()
			.filter(|&&c| {
				!ui.node(c)
					.style()
					.computed
					.is(Property::Display, Keyword::None)
			})
			.map(|&c| ui.text_content(c))
			.collect()
	}

	/// The text editor `id` draws selected (its `.sf-ed-sel` runs).
	pub fn selected(&self, id: &str) -> String {
		let ui = &self.app.ui;
		let mut sel = String::new();
		let mut stack = vec![self.el(id).expect("editor drawn")];
		while let Some(n) = stack.pop() {
			if ui.has_class(n, "sf-ed-sel") {
				sel.push_str(&ui.text_content(n));
			} else {
				stack.extend(ui.children(n).iter().rev());
			}
		}
		sel
	}

	/// The id of the tray card drawn selected (`aria-selected`); panics when
	/// more than one is.
	pub fn tray_selected(&self) -> Option<String> {
		let ui = &self.app.ui;
		let on: Vec<String> = ui
			.query_all(".sf-tray-card[aria-selected='true']")
			.expect("selector")
			.into_iter()
			.filter_map(|el| {
				ui.attr(el, "data-id")
					.and_then(|v| v.text())
					.map(|s| s.into_owned())
			})
			.collect();
		assert!(on.len() <= 1, "one card selected at most: {on:?}");
		on.into_iter().next()
	}

	/// Presses and releases `key` (no modifiers) at the focused element.
	pub fn key(&mut self, key: Key) {
		self.app.ui.update(self.now);
		self.app.ui.handle_input(InputEvent::KeyDown {
			key,
			mods: Modifiers::default(),
			repeat: false,
			physical: Physical::default(),
		});
		self.app.ui.handle_input(InputEvent::KeyUp {
			key,
			mods: Modifiers::default(),
			physical: Physical::default(),
		});
	}

	/// Presses the primary button at `(x, y)` as press number `clicks` of a
	/// multi-click.
	pub fn press(&mut self, at: Vec2, clicks: u32) {
		self.app.ui.handle_input(InputEvent::PointerDown {
			x: at.x,
			y: at.y,
			button: PointerButton::Primary,
			clicks,
			pointer: Pointer::default(),
			mods: Modifiers::default(),
		});
	}

	/// Moves the pointer to `(x, y)`.
	pub fn move_to(&mut self, at: Vec2) {
		self.app.ui.handle_input(InputEvent::PointerMove {
			x:       at.x,
			y:       at.y,
			pointer: Pointer::default(),
			mods:    Modifiers::default(),
		});
	}

	/// Releases the primary button at `(x, y)`.
	pub fn release(&mut self, at: Vec2) {
		self.app.ui.handle_input(InputEvent::PointerUp {
			x:       at.x,
			y:       at.y,
			button:  PointerButton::Primary,
			pointer: Pointer::default(),
			mods:    Modifiers::default(),
		});
	}

	pub fn click(&mut self, el: NodeId) {
		self.click_with(el, Modifiers::default());
	}

	/// Clicks node `id`'s element and syncs.
	pub fn click_id(&mut self, id: &str) {
		let el = self.el(id).expect("drawn");
		self.click(el);
		self.sync();
	}

	/// Clicks near `el`'s left edge holding `mods`.
	pub fn click_with(&mut self, el: NodeId, mods: Modifiers) {
		let r = self.app.ui.rect(el).raw();
		let (x, y) = (r.x + 4.0, r.center().y);
		let pointer = Pointer::default();
		self.app.ui.handle_input(InputEvent::PointerDown {
			x,
			y,
			button: PointerButton::Primary,
			clicks: 1,
			pointer,
			mods,
		});
		self.app.ui.handle_input(InputEvent::PointerUp {
			x,
			y,
			button: PointerButton::Primary,
			pointer,
			mods,
		});
	}

	/// Puts the finger down at `(x, y)` and keeps it there until its long
	/// press fires.
	pub fn hold_at(&mut self, at: Vec2) {
		self.app.ui.handle_input(InputEvent::PointerDown {
			x:       at.x,
			y:       at.y,
			button:  PointerButton::Primary,
			clicks:  1,
			pointer: FINGER,
			mods:    Modifiers::default(),
		});
		let due = self.app.ui.now + self.app.ui.host_config().tuning.long_press_ms;
		// Later syncs go on from here.
		self.now = due;
		self.app.ui.update(due);
		self.app.ui.run_callbacks();
	}

	/// Moves the finger to `(x, y)`.
	pub fn drag_to(&mut self, at: Vec2) {
		self.app.ui.handle_input(InputEvent::PointerMove {
			x:       at.x,
			y:       at.y,
			pointer: FINGER,
			mods:    Modifiers::default(),
		});
	}

	/// A finger's tap at `(x, y)`: down and lifted there.
	pub fn tap_at(&mut self, at: Vec2) {
		self.touch_down(at);
		self.lift(at);
	}

	/// Puts a finger down at `(x, y)`, leaving it there.
	pub fn touch_down(&mut self, at: Vec2) {
		self.app.ui.handle_input(InputEvent::PointerDown {
			x:       at.x,
			y:       at.y,
			button:  PointerButton::Primary,
			clicks:  1,
			pointer: FINGER,
			mods:    Modifiers::default(),
		});
	}

	/// Lifts the finger at `(x, y)`.
	pub fn lift(&mut self, at: Vec2) {
		self.app.ui.handle_input(InputEvent::PointerUp {
			x:       at.x,
			y:       at.y,
			button:  PointerButton::Primary,
			pointer: FINGER,
			mods:    Modifiers::default(),
		});
	}

	/// Lets `ms` pass, ticking the view, and syncs.
	pub fn pass(&mut self, ms: f64) {
		self.now += ms;
		self.app.ui.update(self.now);
		self.view.tick(&mut self.app.ui, self.now);
		self.sync();
	}

	/// Watches for the pane's context menu: a secondary press reaching the
	/// body, which opens it in a host.
	pub fn pane_menu(&mut self) -> Rc<Cell<bool>> {
		let asked = Rc::new(Cell::new(false));
		let seen = Rc::clone(&asked);
		let body = self.app.ui.body();
		self
			.app
			.ui
			.on(body, EventKind::PointerDown, move |_: &mut Document, ev: &mut Event| {
				if ev.button == PointerButton::Secondary {
					seen.set(true);
				}
			});
		asked
	}
}

pub fn apc(verb: &str, body: &Value) -> Vec<u8> {
	format!("\x1b_tsp;{verb};{body}\x1b\\").into_bytes()
}

/// Real bytes sent through the protocol's blob verb, and the id (their
/// sha256) Tern names them by.
pub fn image_blob(bytes: &[u8], mime: &str) -> (String, Vec<u8>) {
	use sha2::{Digest as _, Sha256};
	use stencil_encoding::{
		base64::{Engine as _, STANDARD},
		hex,
	};

	let id = hex::encode(&Sha256::digest(bytes));
	let data = STANDARD.encode(bytes);
	let wire = format!("\x1b_tsp;b;mime={mime};{data}\x1b\\").into_bytes();
	(id, wire)
}
