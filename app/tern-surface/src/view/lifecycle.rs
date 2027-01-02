//! The view's entry points: mounting, [`View::sync`], [`View::fit`],
//! [`View::tick`], failing to a crashed page and unmounting.

use stencil_i18n::tr;

use super::*;

impl View {
	/// Mounts the three region elements into `hosts`, under a scope token of
	/// their own for the program's stylesheets.
	pub fn mount(ui: &mut stencil_ui::Document, hosts: Hosts) -> Self {
		let scope = format!("sf{}", SCOPES.fetch_add(1, Ordering::Relaxed) + 1);
		let region = |ui: &mut stencil_ui::Document, host: NodeId, class: &str| {
			let el = ui.create(Tag::Div);
			ui.add_class(el, "sf-region");
			ui.add_class(el, class);
			ui.set_attr(el, SCOPE_ATTR, scope.clone());
			ui.append(host, el);
			el
		};
		let main = region(ui, hosts.main, "sf-main");
		let dock = region(ui, hosts.dock, "sf-dock");
		let layer = region(ui, hosts.layer, "sf-layer");
		let st = Rc::new(RefCell::new(State {
			sf: String::new(),
			regions: [main, dock, layer],
			popup_rows: None,
			scope,
			nodes: Nodes::default(),
			out: Vec::new(),
			dirty: false,
			refit: Vec::new(),
			line: 17.0,
			sans: false,
			zoom: 1.0,
			host: Host::default(),
			look: Look { force: true, ..Look::default() },
			sync: Synced::default(),
			walk: Walk::default(),
			dock_motion: DockMotion::default(),
			composer: Composer::default(),
			fit: Fits::default(),
			transcript: Transcript {
				blocks:        Blocks::new(),
				prompts:       Vec::new(),
				flow:          0.0,
				spacing:       (0.0, 0.0),
				pacing:        Pacing::default(),
				fill:          Filling::default(),
				back:          false,
				aside:         false,
				covered:       false,
				folds:         HashMap::default(),
				fold_scan:     fold::Scan::default(),
				fold_stats:    fold::Stats::default(),
				fold_touched:  HashSet::default(),
				fold_index:    fold::Index::default(),
				fold_closed:   fold::Closed::default(),
				fold_arriving: Vec::new(),
				rail_lens:     HashMap::default(),
				rail_seats:    HashMap::default(),
				rail_tail:     HashSet::default(),
				thoughts:      HashMap::default(),
			},
			scrolling: Scrolling::default(),
			editing: Editing::default(),
			pointer: Pointer::default(),
			local: Local::default(),
			resources: Resources::default(),
			clocks: Clocks::default(),
			rail_moves: Vec::new(),
			chrome: Chrome::default(),
			fault: Fault::None,
		}));
		crate::hold::listen(ui, &st, main);
		let rc = Rc::clone(&st);
		ui.on_event(dock, EventKind::PointerDown, move |doc, ev| {
			if let Ok(mut st) = rc.try_borrow_mut() {
				composer_hold(&mut st, doc, ev);
			}
		});
		for el in [main, dock, layer] {
			let in_layer = el == layer;
			for kind in [EventKind::PointerDown, EventKind::Click] {
				let rc = Rc::clone(&st);
				ui.on_capture_event(el, kind, move |doc, ev| {
					if let Ok(mut st) = rc.try_borrow_mut() {
						if in_layer && st.chrome.work_review.is_some() {
							return;
						}
						if kind == EventKind::PointerDown {
							kinds::web::pressed(&mut st, doc, &rc, ev.target);
						}
						acts::outside(&mut st, doc, kind, ev.target, ev.mods);
					}
				});
			}
			let rc = Rc::clone(&st);
			// A click on a link opens it ([`State::link_click`]); a finger's on a
			// message shows its footer ([`crate::times::tap`]).
			ui.on_event(el, EventKind::Click, move |doc, ev| {
				let Ok(mut st) = rc.try_borrow_mut() else {
					return;
				};
				if let Some(open) = st.link_click(doc, ev) {
					st.out.push(open);
					ev.stop();
				} else if el == main {
					crate::times::tap(&mut st, doc, ev);
				}
			});
		}
		Self { st, reload: Rc::new(Cell::new(false)), crash: None, read: None }
	}

	/// Hides the view's regions, or shows them again: its surface is the
	/// inline one a screen surface stands in for
	/// ([`stencil_term::Surfaces::stand_in`]), which draws in its place while
	/// this one keeps its DOM unseen until it comes back.
	pub fn set_hidden(&self, ui: &mut stencil_ui::Document, hidden: bool) {
		for &el in &self.st.borrow().regions {
			ui.toggle_class(el, "sf-hidden", hidden);
		}
	}

	/// Has the view, while shown ([`Env::visible`]), fill an empty `main` a
	/// few blocks a frame, transparent until its window is whole, then
	/// fading in: the frame that first shows a long transcript costs a few
	/// blocks, not its whole window. On later scroll jumps, visible blocks
	/// have first claim on the frame; a heavy reply can take the whole
	/// budget. Lookahead fills over subsequent frames. Hidden
	/// syncs (thumbnails, captures) mount at once unless the host opts
	/// into [`Self::pace_hidden`].
	pub fn pace(&mut self, on: bool) {
		self.st.borrow_mut().transcript.pacing.visible = on;
	}

	/// The pane first opens this surface, on a client that warmed nothing up;
	/// `page`: it covers the pane; `watched`: the pane was in sight as the
	/// surface came. A chat's conversation from before shows as one switched
	/// to does ([`Self::switch_chat`]): any the pane comes into sight with,
	/// else saved turns or a restored screen's. A chat that only starts plays
	/// its opening. Notices of any surface from before the pane came into
	/// sight stay hidden; those that came as the user watched show.
	pub fn open_cold(
		&mut self,
		ui: &mut stencil_ui::Document,
		surface: &Surface,
		page: bool,
		watched: bool,
	) {
		let doc = surface.doc();
		let held = !page
			&& surface.chat()
			&& opening(doc).is_none()
			&& doc.get("main").is_some_and(|main| {
				!watched
					|| restoring_history(doc)
					|| doc.children(main).any(|node| doc.from_snapshot(node))
			});
		if held {
			self.switch_chat(ui, surface);
		}
		self.st.borrow_mut().host.notices_through = (!watched).then(|| doc.epoch());
	}

	/// The pane is switching to this chat. Present its existing messages
	/// and dock together on the first frame, even on a fresh mount.
	pub fn switch_chat(&mut self, ui: &mut stencil_ui::Document, surface: &Surface) {
		let mut st = self.st.borrow_mut();
		st.replay(ui, surface.doc().epoch());
		// Leaving display:none restarts CSS arrivals. Retained blocks
		// don't pass through mount_block again when Main comes back.
		for &el in &st.transcript.blocks.order {
			ui.add_class(el, "sf-back");
		}
	}

	/// Spend only the ordinary per-frame mount budget while warming a
	/// hidden pane. Turn off before a capture that needs the full window.
	pub fn pace_hidden(&mut self, on: bool) {
		self.st.borrow_mut().transcript.pacing.hidden = on;
	}

	/// The host shows the view again after it was out of sight (a tab
	/// shown again); call before its next [`View::fit`]. In that fit, a
	/// paced view ([`View::pace`]) whose window no longer shares a block
	/// with what it holds (output arrived meanwhile) fills it in as it does
	/// a first one. A jump while shown (find, scrolling to the end) still
	/// prioritizes its destination on the first frame.
	pub fn returned(&mut self) {
		self.st.borrow_mut().transcript.back = true;
	}

	/// The host stopped showing the view (its pane's tab went out of
	/// sight); call on every frame it stays away. The frame whose sync
	/// shows it again applies what arrived meanwhile as arrived
	/// ([`State::out_of_sight`]): new blocks skip their arrival, streams
	/// show what they hold, and the dock's folds, reveals and glides land
	/// where they end, so the pane shows settled rather than rearranging
	/// after it appears.
	pub fn away(&mut self) {
		self.st.borrow_mut().host.away = true;
	}

	/// [`View::mount`] for a copy of a view shown elsewhere (a thumbnail):
	/// it draws the same document but shows none of its `toast`s, which the
	/// view it copies shows.
	pub fn mount_copy(ui: &mut stencil_ui::Document, hosts: Hosts) -> Self {
		let view = Self::mount(ui, hosts);
		view.st.borrow_mut().host.copy = true;
		view
	}

	/// Show an edit still held by the host without treating it as sent or
	/// as a draft to resend if the connection drops. A prompt can be drawn
	/// before it has focus or accepts editing.
	pub fn queued(
		&mut self,
		ui: &mut stencil_ui::Document,
		surface: &Surface,
		draft: Option<(&str, usize)>,
	) {
		if draft.is_none() && self.st.borrow().editing.queued.is_none() {
			return;
		}
		let doc = surface.doc();
		self.follow_doc(ui, doc);
		let mut st = self.st.borrow_mut();
		let next = draft.and_then(|(text, cursor)| {
			fn prompt<'a>(doc: &'a Document, node: &'a Node) -> Option<&'a str> {
				if node.kind() == Kind::Editor && part::in_prompt_composer(doc, node) {
					return Some(node.id());
				}
				doc.children(node).find_map(|child| prompt(doc, child))
			}
			let id = prompt(doc, doc.get("dock")?)?;
			Some((id, text, kinds::editing::byte_to_utf16(text, cursor)))
		});
		if st
			.editing
			.queued
			.as_deref()
			.map(|(id, e)| (id.as_str(), e.text.as_str(), e.cursor))
			== next
		{
			return;
		}
		if let Some(old) = st.editing.queued.take() {
			st.editing.redraw.push(old.0);
		}
		if let Some((id, text, cursor)) = next {
			let echo = kinds::editing::Echo { text: text.to_owned(), cursor };
			st.editing.queued = Some(Box::new((id.to_owned(), echo)));
			st.editing.redraw.push(id.to_owned());
		}
		st.dirty = true;
	}

	/// Diffs `surface` into the DOM (see the module docs): the frame's
	/// writes, read from the layout as last flushed and never forcing
	/// another; [`View::fit`] follows once the host laid the frame out.
	/// Returns whether the DOM changed, so the host re-measures `main`.
	///
	/// A panic drawing the document fails this view alone: it shows a
	/// crashed page until Reload remounts it ([`View::fail`]).
	pub fn sync(&mut self, ui: &mut stencil_ui::Document, surface: &Surface, env: &Env<'_>) -> bool {
		self.follow_doc(ui, surface.doc());
		self
			.isolated(ui, |view, ui| view.sync_now(ui, surface, env, false))
			.unwrap_or_else(|changed| changed)
	}

	/// Whether a host that already synced this view in the current frame
	/// must do so again despite unchanged surface, environment and clock:
	/// a local edit, queued action, return from hiding, fault or reload still
	/// needs applying.
	pub fn sync_pending(&self) -> bool {
		let st = self.st.borrow();
		self.reload.get()
			|| matches!(st.fault, Fault::Pending(_))
			|| st.dirty
			|| st.look.force
			|| st.host.away
			|| !st.pointer.acts.is_empty()
	}

	/// [`View::sync`], panics unguarded.
	///
	/// Idle when the document and the host's inputs are as the last sync
	/// left them and nothing local waits.
	fn sync_now(
		&self,
		ui: &mut stencil_ui::Document,
		surface: &Surface,
		env: &Env<'_>,
		returned: bool,
	) -> bool {
		let _span = tracing::trace_span!("surface_apply", nodes = surface.doc().len()).entered();
		let rc = Rc::clone(&self.st);
		let mut guard = rc.borrow_mut();
		let st = &mut *guard;
		// A hibernated surface has no program to tell its features: its
		// composer edits locally (native editing, as a program applying
		// `edit` events would draw it) until the host wakes the program and
		// hands it the draft ([`View::local_draft`]).
		let hibernated = surface.is_hibernated();
		let mut features = env.surfaces.features();
		features.edit |= hibernated;
		st.host.features = features;
		st.host.native_edit = env.native_editing && st.host.features.edit;
		st.host.hibernated = hibernated;
		st.host.plain_links = env.plain_links;
		// A device-mode change (desktop ↔ phone) redraws every phone-dependent
		// kind: their render reads `cx.env.phone`, and only the full `force`
		// pass reaches a region's otherwise-unchanged subtree. One frame, on
		// the change.
		st.look.force |= st.host.phone != env.phone;
		st.host.phone = env.phone;
		st.look.force |= st.look.plain_ask != env.plain_ask;
		st.look.plain_ask = env.plain_ask;
		// Lost with its program, every clock redraws at the count it stopped at.
		let lost = env.surfaces.lost();
		st.look.force |= st.host.lost_at.is_some() != lost;
		st.host.lost_at = lost.then(|| st.host.lost_at.unwrap_or(env.now));
		st.host.visible = env.visible;
		let returned = returned || st.host.follow(env, surface.doc().epoch());
		// A hibernated surface's controls stay live: what they send is the
		// host's to catch, wake the program with and replay.
		st.host.listens = surface.listens() || hibernated;
		// A new font, zoom or cell redraws every node; colors are CSS
		// variables.
		#[expect(
			clippy::cast_possible_truncation,
			clippy::cast_sign_loss,
			reason = "px sizes, rounded to 1/100"
		)]
		let look = {
			let px = |v: f32| (v * 100.0) as u32;
			(px(env.font), px(env.ui_font), px(env.cell.w), px(env.cell.h), px(env.advance))
		};
		if !returned && st.idle(surface, env, look) {
			return false;
		}
		sync_replayable_composers(st, surface.doc());
		let mut changed = std::mem::take(&mut st.dirty);
		// Before the sheets: their `error` events carry the surface id.
		if st.sf != surface.id() {
			surface.id().clone_into(&mut st.sf);
		}
		// The `o` role names the page (`omp.rewind`): sheets style a screen by
		// it. Not `data-role`, which the region nodes' props own. An adopting
		// `o` may replace it on the same surface.
		if st.sync.role.as_deref() != surface.role() {
			st.sync.role = surface.role().map(str::to_owned);
			for &el in &st.regions {
				match surface.role() {
					Some(role) => ui.set_attr(el, "data-surface", role.to_owned()),
					None => ui.remove_attr(el, "data-surface"),
				}
			}
			changed = true;
		}
		if st.sync.app.as_deref() != env.surfaces.app() {
			st.sync.app = env.surfaces.app().map(str::to_owned);
			for &el in &st.regions {
				match env.surfaces.app() {
					Some(app) => ui.set_attr(el, "data-app", app.to_owned()),
					None => ui.remove_attr(el, "data-app"),
				}
			}
			changed = true;
		}
		// The program's stylesheets restyle the regions.
		changed |= sync_sheets(ui, st, surface);
		// `o`'s `font` picks the regions' face and text line (`--sf-lh`),
		// which every node sizes by: a new one redraws them all.
		let sans = surface.font() == SurfaceFont::Sans;
		let refont = st.sans != sans;
		if refont {
			st.sans = sans;
			for &el in &st.regions {
				ui.toggle_class(el, "sf-sans", sans);
			}
		}
		if refont
			|| st.look.metrics != look
			|| st.look.tab_width != env.tab_width
			|| st.look.thought_lines != env.thought_lines
		{
			// Diffs draw their indent guides by the tab width.
			st.look.force = true;
			st.look.metrics = look;
			st.look.tab_width = env.tab_width;
			st.look.thought_lines = env.thought_lines;
			st.line = env.cell.h.max(1.0);
			st.zoom = env.zoom();
			// The grid metrics in the regions' own (zoomed) px, so they come
			// out exact; `--sf-zoom` unzooms the host's px (`--tv-aside`).
			// `--sf-lh` is the regions' text line, `--sf-grid-lh` the
			// terminal's, which mono kinds keep in sans regions; `--sf-ls`
			// spaces the terminal's face out (or in) to its cell width.
			let style = InlineStyle::new()
				.with(Property::Zoom, st.zoom)
				.with_var("--sf-zoom", st.zoom)
				.with_var("--sf-fs", Length::Px(st.css(env.font)))
				.with_var("--sf-lh", Length::Px(st.line_css()))
				.with_var("--sf-grid-lh", Length::Px(st.css(st.line)))
				.with_var("--sf-cw", Length::Px(st.css(env.cell.w)))
				.with_var("--sf-ls", Length::Px(st.css(env.cell.w - env.advance)))
				.with_var("--sf-tab", f32::from(env.tab_width))
				.with_var("--sf-step-lines", f32::from(env.thought_lines.max(1)));
			for &el in &st.regions {
				ui.set_style(el, style.clone());
			}
			changed = true;
		}
		// Diffs pick their layout while rendering: a new choice redraws them.
		if st.look.split_diffs != env.split_diffs {
			st.look.split_diffs = env.split_diffs;
			st.look.force = true;
			changed = true;
		}
		// `main` heads and folds its runs while rendering: a new choice
		// redraws it and measures it again.
		let (fold_work, expand_thoughts) = env.transcript_folds(surface);
		if st.look.fold_work != fold_work {
			st.look.fold_work = fold_work;
			st.look.force = true;
			changed = true;
		}
		// Thoughts take their foldability while rendering: a new choice
		// redraws them.
		if st.look.expand_thoughts != expand_thoughts {
			st.look.expand_thoughts = expand_thoughts;
			st.look.force = true;
			changed = true;
		}
		// Runs pick the steps they hold while rendering: a new choice redraws
		// them.
		if st.look.fold_finished != env.fold_finished {
			st.look.fold_finished = env.fold_finished;
			st.look.force = true;
			changed = true;
		}
		// Code blocks take their wrapping while rendering: a new choice
		// redraws and measures them again.
		if st.look.wrap_code != env.wrap_code {
			st.look.wrap_code = env.wrap_code;
			st.look.force = true;
			changed = true;
		}
		// The composer draws its text while rendering: a new choice redraws it.
		if st.look.markdown != env.markdown_composer {
			st.look.markdown = env.markdown_composer;
			st.look.force = true;
			changed = true;
		}
		// A new chat style changes every block's size: measure and fit again.
		if st.look.chat != env.chat
			|| st.look.chat_width != env.chat_width
			|| st.look.settings_window != env.settings_window
			|| st.look.compact != env.compact
		{
			st.look.chat = env.chat;
			st.look.chat_width = env.chat_width;
			st.look.settings_window = env.settings_window;
			st.look.compact = env.compact;
			st.look.force = true;
			changed = true;
		}
		// A class on the regions or the last messages: nothing redraws.
		if st.look.times != env.times {
			st.look.times = env.times;
			changed = true;
		}
		// The intro is the regions' class alone: nothing redraws.
		if st.look.intro != env.intro {
			st.look.intro = env.intro;
			changed = true;
		}
		// Code blocks offer Run while rendering: a new answer redraws them.
		if st.look.run_code != env.run_code {
			st.look.run_code = env.run_code;
			st.look.force = true;
			changed = true;
		}
		// Command blocks pick Native or Raw while rendering: a new default
		// redraws them.
		if st.look.native_output != env.native_output {
			st.look.native_output = env.native_output;
			st.look.force = true;
			changed = true;
		}
		// The chat style restyles a chat's transcript ([`Surface::chat_styled`]);
		// another program's view looks as its kinds draw, whatever the user's
		// chat style.
		let chat_skin = !is_output(surface) && surface.chat_styled();
		st.look.skin = chat_skin.then_some(env.chat);
		let folded = composer_folds(env, st, surface.doc());
		let fresh = chat_skin
			&& env.chat.docking() == Docking::Floating
			&& !env.phone
			&& !env.surfaces.covers(surface)
			&& env.surfaces.live_id() == Some(surface.key())
			&& opening(surface.doc()).is_some_and(|opening| opening.welcome.is_some());
		// The welcome and saved turns can arrive in separate frames.
		// Place both regions before the first layout that shows history.
		if st.composer.fresh && !fresh && restoring_history(surface.doc()) {
			let [main, dock, _] = st.regions;
			for el in [main, dock] {
				ui.add_class(el, "sf-restoring");
				ui.after_layout(el, move |ui| ui.remove_class(el, "sf-restoring"));
			}
		}
		st.composer.fresh = fresh;
		// A new document revision needn't change any region class. Diff
		// these once per view, before interning tokens or visiting the DOM.
		let classes = [
			env.reduce_motion.then_some("sf-still"),
			(!env.visible).then_some("sf-paused"),
			st.host.hibernated.then_some("sf-hibernated"),
			st.host.lost_at.is_some().then_some("sf-lost"),
			(!env.focused).then_some("sf-unfocused"),
			folded.then_some("sf-folded"),
			(!env.window_focused).then_some("sf-blurred"),
			(!env.sized_headings).then_some("sf-h-annotated"),
			env.theme_markdown.then_some("sf-md-theme"),
			expand_thoughts.then_some("sf-thoughts-open"),
			env.wrap_code.then_some("sf-wrap-code"),
			env.times.class(),
			fresh.then_some("sf-fresh"),
			env.compact.then_some("sf-compact"),
			st.look.skin.map(Chat::class),
			st.look.skin.and_then(|_| env.chat_width.class()),
			chat_skin.then_some(env.intro.class()),
		];
		if st.sync.classes != classes {
			for (old, new) in st.sync.classes.iter_mut().zip(classes) {
				if *old == new {
					continue;
				}
				for &el in &st.regions {
					if let Some(class) = *old {
						ui.remove_class(el, class);
					}
					if let Some(class) = new {
						ui.add_class(el, class);
					}
				}
				*old = new;
			}
		}
		// The version the last sync drew, when the program drew since.
		let drew = st
			.sync
			.drawn
			.as_ref()
			.map(|d| d.doc)
			.filter(|&doc| doc != surface.doc().epoch());
		if drew.is_some() {
			st.sync.since = drew;
		}
		if st.look.force
			|| st
				.fit
				.pending
				.as_ref()
				.is_some_and(|batch| !batch.current(surface.doc()))
		{
			st.fit.restart();
		}
		let mut cx = Cx { ui, st, rc: &rc, env, surface };
		resolve_acts(&mut cx);
		changed |= crate::hold::sync(&mut cx);
		changed |= crate::page::sync(&mut cx);
		let reflow = cx.st.look.force | respace(&mut cx);
		// Where keyed boxes show, before the regions change.
		crate::transition::before(&mut cx);
		// After `before`: a dropped child glides on from where it landed.
		crate::drag::sync(&mut cx);
		crate::swipe::sync(&mut cx);
		let doc = surface.doc();
		let force = cx.st.look.force;
		cx.st.walk.pass += 1;
		let mut tray_keys = None;
		for (i, region) in ["main", "dock", "layer"].into_iter().enumerate() {
			let el = cx.st.regions[i];
			let stale = match (doc.get(region), cx.st.nodes.get(region)) {
				(Some(node), Some(m)) => force || m.subtree != Some(doc.subtree_epoch(node)),
				(Some(_), None) | (None, Some(_)) => true,
				(None, None) => false,
			};
			if stale
				|| (i == 0
					&& (reflow || cx.st.transcript.blocks.unfolded || cx.st.transcript.blocks.regroup)
					&& doc.get(region).is_some())
			{
				if i == 1 {
					tray_keys = crate::tray::keyboard(cx.st, cx.ui);
				}
				changed |= sync_region(&mut cx, region, el, reflow);
				if i == 1 {
					kinds::forms_phone::sync(&mut cx);
					kinds::forms_phone::sync_prompt(&mut cx);
				}
				if i == 2 {
					let layer = cx.st.regions[2];
					let ui = &*cx.ui;
					let in_layer =
						|m: &Mounted| ui.contains(m.el) && ui.ancestors(m.el).any(|a| a == layer);
					// A phone's settings are a full-width sheet, and a settings
					// window floats over the pane: docked nowhere.
					cx.st.transcript.aside = !cx.env.phone
						&& !cx.env.settings_window
						&& cx.st.nodes.of_kind(Kind::Prefs).any(in_layer);
					// A sheet over the pane (a picker, an overlay that
					// `covers`) dims and blurs `main` and `dock`: their
					// motion holds (`.sf-covered`) so the backdrop under it
					// stays as rendered instead of being blurred again on
					// every frame.
					let nodes = &cx.st.nodes;
					let covered = nodes
						.of_kind(Kind::Picker)
						.any(|m| kinds::picker::is_modal(m) && in_layer(m))
						|| (cx.env.settings_window
							&& !cx.env.phone
							&& nodes.of_kind(Kind::Prefs).any(in_layer))
						|| nodes
							.of_kind(Kind::Overlay)
							.any(|m| in_layer(m) && kinds::overlay::covers(ui, m));
					let [main, dock, _] = cx.st.regions;
					cx.ui.toggle_class(main, "sf-covered", covered);
					cx.ui.toggle_class(dock, "sf-covered", covered);
					cx.st.transcript.covered = covered;
				}
			}
		}
		changed |= crate::times::sync(&mut cx);
		// After the editors matched their expectations against the frame.
		if drew.is_some() {
			program_drew(&mut cx);
		}
		crate::transition::collect(&mut cx);
		// After the regions drew the hosts; before `force` ends, which redraws
		// an open card too.
		changed |= crate::hovercard::sync(&mut cx);
		changed |= fold::review(&mut cx);
		cx.st.look.force = false;
		// The caption and the checkout chip ask the bar for what their change
		// calls for themselves: what they say changes far more often than
		// what the bar holds.
		changed |= sync_caption(&mut cx);
		let mut decos = crate::tray::sync(&mut cx, tray_keys);
		crate::agents::sync(&mut cx);
		decos |= sync_brand(&mut cx);
		decos |= sync_attach(&mut cx);
		changed |= sync_expand(&mut cx);
		changed |= sync_slot(&mut cx);
		decos |= sync_place(&mut cx);
		changed |= sync_tags(&mut cx);
		decos |= sync_notes(&mut cx);
		decos |= sync_provider(&mut cx);
		decos |= sync_ask_bar(&mut cx);
		changed |= dialog::sync_ask(&mut cx);
		decos |= crate::rewind::sync(&mut cx);
		// The bar holds other decos, or its items measure anew: fit it again.
		if decos || reflow {
			cx.st.composer.bar.refit();
		}
		changed |= decos;
		sync_fold(&mut cx);
		if refocus(&mut cx) {
			kinds::forms_phone::sync_typed(&mut cx);
			changed = true;
		}
		send_unsent(&mut cx);
		changed |= redraw_edited(&mut cx);
		let blobs = env.surfaces.blob_version();
		if cx.st.resources.blob_version != blobs {
			cx.st.resources.blob_version = blobs;
			changed |= kinds::media::arrived(&mut cx);
		}
		let images = env.images_version;
		if cx.st.resources.images_version != images {
			cx.st.resources.images_version = images;
			changed |= kinds::md::arrived(&mut cx);
			changed |= kinds::doc::arrived(&mut cx);
			changed |= crate::hovercard::arrived(&mut cx);
		}
		changed |= kinds::md::pace(&mut cx);
		changed |= kinds::md::settle(&mut cx);
		kinds::web::sync(&mut cx);
		sweep_orphans(&mut cx);
		if cx.st.out_of_sight() {
			let now = cx.env.now;
			for (el, rate, unit, settled) in cx.st.clocks.rates.values_mut() {
				if cx.ui.contains(*el) && (!*settled || rate.moving(now)) {
					*rate = crate::clock::Rate::at(rate.to, now);
					let text = crate::clock::rate_text(rate.to, unit);
					if cx.ui.text_content(*el) != text {
						cx.ui.set_frame_text(*el, &text);
						changed = true;
					}
					*settled = true;
				}
			}
		}
		kinds::chrome::prune(cx.ui, cx.st, doc);
		kinds::run::prune(cx.st, doc);
		kinds::md::prune(cx.st, doc);
		changed |= crate::files::sweep(&mut cx);
		let ui = &*cx.ui;
		cx.st.fit.tracked.retain(|&c| ui.contains(c));
		Drawn::record(&mut cx.st.sync.drawn, surface, env);
		changed
	}

	/// The frame's fits, once the host laid out what [`View::sync`] wrote
	/// (see the module docs): follows `main`'s width and spacing, mounts the
	/// blocks its clip viewport now wants ([`mount_main`]), handles a new
	/// `reveal`, runs the fits due deepest first, a `scroll` request, brings
	/// a newly focused node into view ([`reveal_focus`]), drops evicted
	/// image uploads and keeps a pinned `reveal` in view.
	/// Local pointer actions resolve here too, without waiting for a later tick.
	/// Returns whether the DOM changed: the host lays out again before it
	/// measures `main`.
	///
	/// Reads one host layout snapshot. When a fit changes the geometry
	/// the next one needs, the host's layout batch resumes it on the next
	/// snapshot. Idle (nothing is fitted or written)
	/// while the last fit changed nothing and since then neither the
	/// surface document nor what the view reads of the UI document changed
	/// ([`State::fit_idle`]): a still frame costs no fit work, nor does one
	/// that only changed another part of the window.
	///
	/// A `main` out of the render tree (its host hidden, as a pane in a tab
	/// out of sight is) has no layout to read. The fits wait until it is
	/// rendered again.
	///
	/// A panic fails this view alone, as in [`View::sync`].
	pub fn fit(&mut self, ui: &mut stencil_ui::Document, surface: &Surface, env: &Env<'_>) -> bool {
		self.follow_doc(ui, surface.doc());
		self
			.isolated(ui, |view, ui| view.fit_now(ui, surface, env))
			.unwrap_or_else(|changed| changed)
	}

	/// Whether a host can reuse the result of the last fit without missing
	/// a queued fit, fault, reload or output. Hosts still prune evicted
	/// surface blobs on a hit with [`Self::prune_fit_images`].
	pub fn fit_settled(&self, ui: &stencil_ui::Document, surface: &Surface) -> bool {
		let st = self.st.borrow();
		!self.reload.get()
			&& matches!(st.fault, Fault::None)
			&& !st.dirty
			&& st.out.is_empty()
			&& st.fit.settled.is_some_and(|settled| {
				settled.doc == surface.doc().epoch()
					&& settled.placement == ui.placement_epoch()
					&& st.quiet(ui)
					&& st.still(ui, &settled)
			})
	}

	/// Performs the upload housekeeping an idle fit would have done.
	pub fn prune_fit_images(&self, ui: &mut stencil_ui::Document, surfaces: &Surfaces) {
		self.st.borrow_mut().resources.images.prune(ui, surfaces);
	}

	/// [`View::fit`], panics unguarded.
	fn fit_now(&self, ui: &mut stencil_ui::Document, surface: &Surface, env: &Env<'_>) -> bool {
		let _span = tracing::trace_span!("surface_fit").entered();
		// A view can start pacing after its first draw (a newly warmed page)
		// or stop for a capture. New Markdown roots pick this up on mount.
		let returned = {
			let mut st = self.st.borrow_mut();
			let returned = st.host.follow(env, surface.doc().epoch());
			let pace = st.transcript.paced(env.visible);
			if std::mem::replace(&mut st.transcript.fill.measure, pace) != pace {
				for (id, m) in st.nodes.iter().filter(|(_, m)| m.kind == Kind::Md) {
					kinds::md::pace_measurements(ui, surface.doc(), id, m.el, pace);
				}
			}
			returned
		};
		let at = ui.generation();
		let changed = self.fit_once(ui, surface, env, returned);
		if surface.paged().is_some() {
			stencil_termview::PagedCopy::finish(ui, self.st.borrow().regions[0]);
		}
		let mut st = self.st.borrow_mut();
		if !st.fit.waiting && ui.generation() != at && ui.needs_flush() {
			// A grid can ask for another fit immediately after placing its
			// blocks. Only the host's next layout can advance this view.
			st.fit.waiting = true;
			let view = Rc::downgrade(&self.st);
			ui.after_layout(st.regions[0], move |_| {
				if let Some(view) = view.upgrade() {
					view.borrow_mut().fit.waiting = false;
				}
			});
		}
		st.transcript.back = false;
		// What the tick steps a frame at a time (pending items, a paced
		// fill, refits) may begin in this fit: it asks for that tick, on the
		// document's repaint grid as the host paces it ([`Self::tick`]).
		if ui.items_pending(st.regions[0])
			|| st.transcript.fill.hidden
			|| !st.refit.is_empty()
			|| st.fit.pending.is_some()
			|| (crate::bar::fitting(&st) && ui.node(st.regions[0]).layout().has_box)
		{
			let now = ui.now;
			let policy = ui.frame_policy();
			ui.wake_at(
				policy
					.next_tick(stencil_ui::anim::AnimClass::Repaint, now)
					.unwrap_or(now),
			);
		}
		drop(st);
		self.settle_fold(ui);
		changed
	}

	/// One callback of the host's `finish_layout` loop. A write that changes
	/// another stage's inputs yields to the driver before that stage runs.
	fn fit_once(
		&self,
		ui: &mut stencil_ui::Document,
		surface: &Surface,
		env: &Env<'_>,
		returned: bool,
	) -> bool {
		// A host may fit before it syncs a newly arrived frame, even a
		// replacement document with the same sequence. Fit only against
		// mounted kinds belonging to this revision.
		let sync_due = returned || {
			let st = self.st.borrow();
			st.dirty
				|| st
					.sync
					.drawn
					.as_ref()
					.is_none_or(|d| d.doc != surface.doc().epoch())
		};
		let synced = sync_due && self.sync_now(ui, surface, env, returned);
		let rc = Rc::clone(&self.st);
		let mut guard = rc.borrow_mut();
		let st = &mut *guard;
		if st.fit.waiting {
			return synced;
		}
		// The blob store evicts on its own clock: an idle fit still lets go
		// of the uploads it dropped.
		if !synced && st.fit_idle(ui, surface) {
			if let Some(settled) = &mut st.fit.settled {
				settled.generation = ui.generation();
				settled.placement = ui.placement_epoch();
			}
			st.resources.images.prune(ui, env.surfaces);
			return false;
		}
		st.fit.settled = None;
		// The grid just placed the transcript (at its end on a switch, or on
		// the same reply below history that arrived above it), so the window
		// the engine wants is still the previous clip's. Mounting it would
		// drop what shows, only to mount it anew once that placement lands.
		// A view with nothing mounted yet has nothing to drop.
		let shows = !ui.children(st.regions[0]).is_empty();
		if (synced || st.transcript.fill.replacing || shows && ui.items_pending(st.regions[0]))
			&& ui.needs_flush()
		{
			return true;
		}
		if !ui.node(st.regions[0]).layout().has_box {
			// Nothing shows: what arrived meanwhile is simply there when it does.
			st.dock_motion.arrivals.clear();
			st.dock_motion.flip = None;
			st.chrome.transitions.skip();
			st.fit.restart();
			return synced;
		}
		let at = ui.generation();
		let mut cx = Cx { ui, st, rc: &rc, env, surface };
		let mut changed = synced;
		if cx.st.fit.pending.is_none() {
			measure_fold(&mut cx);
			glide_in(&mut cx);
			fold::settle(cx.ui, cx.st);
			changed |= kinds::md::ease(cx.ui, cx.st);
			crate::transition::play(&mut cx);
			changed |= fit_popup_rows(&mut cx);
			// The dock and transcript can make progress together. Its facts
			// and glide wait for the bar's last width trial, never a natural
			// size the host measured only to decide what to cut.
			changed |= crate::bar::fit(&mut cx);
			changed |= crate::work_review::fit(&mut cx);
			let reflow = respace(&mut cx);
			let main = cx.st.regions[0];
			if (reflow || cx.ui.items_pending(main))
				&& (surface.doc().get("main").is_some() || cx.st.nodes.contains_key("main"))
			{
				changed |= sync_region(&mut cx, "main", main, reflow);
				changed |= crate::times::sync(&mut cx);
				crate::transition::collect(&mut cx);
			}
			changed |= sync_slot(&mut cx);
			changed |= crate::rewind::sync(&mut cx);
			if crate::bar::fitting(cx.st) || (cx.ui.needs_flush() && cx.ui.generation() != at) {
				return changed || cx.ui.generation() != at;
			}
			glide_bar(&mut cx);
			fit_slot(&mut cx);
			changed |= reveal(&mut cx);
			if cx.ui.needs_flush() && cx.ui.generation() != at {
				return true;
			}
		}
		changed |= fit_pass(&mut cx);
		if cx.st.fit.pending.is_some() {
			return changed;
		}
		fit_bud(&mut cx);
		changed |= fit_expand(&mut cx);
		sweep_orphans(&mut cx);
		if cx.ui.needs_flush() && cx.ui.generation() != at {
			return true;
		}
		clip_fades(&mut cx);
		changed |= crate::files::sweep(&mut cx);
		changed |= crate::hovercard::fit(&mut cx);
		changed |= kinds::chrome::lift(&mut cx);
		scroll(&mut cx);
		reveal_focus(&mut cx);
		cx.st.resources.images.prune(cx.ui, env.surfaces);
		repin(&mut cx);
		changed |= find::fit(&mut cx);
		changed |= crate::notes::fit(&mut cx);
		end_fill(&mut cx);
		if !cx.st.transcript.fill.hidden {
			kinds::web::settle(&mut cx);
		}
		let settled = (cx.ui.generation() == at && !cx.ui.needs_flush())
			.then(|| Settled::of(&*cx.ui, cx.st.regions, surface.doc().epoch()));
		cx.st.fit.settled = settled;
		changed
	}

	/// Advances terminal-clocked text (timers, rates) and removes the
	/// [`Ghost`]s whose exit is over; asks for the frames typing streams
	/// step on ([`kinds::md::pace`], in the next sync). Returns the next
	/// deadline in document ms, `Some(now)` for work that needs the next
	/// frame (motion or an unmounted part of `main`), or `None` when idle.
	///
	/// A panic fails this view alone, as in [`View::sync`].
	pub fn tick(&mut self, ui: &mut stencil_ui::Document, now: f64) -> Option<f64> {
		match self.isolated(ui, |view, ui| view.tick_now(ui, now)) {
			Ok(next) => next,
			Err(_) => self
				.crash
				.as_ref()
				.and_then(|crash| crash.game.tick(ui, now).then_some(now)),
		}
	}

	/// Whether a drawing failure currently replaces this view's document.
	pub fn crashed(&self) -> bool {
		!matches!(self.st.borrow().fault, Fault::None)
	}

	/// Whether keyboard focus is on the crashed page (its runner, its
	/// Reload button); false while the view draws its surface.
	pub fn crash_focused(&self, ui: &stencil_ui::Document) -> bool {
		self.crash.as_ref().is_some_and(|crash| {
			ui.focused()
				.is_some_and(|f| ui.inclusive_ancestors(f).any(|n| n == crash.page))
		})
	}

	/// Reloads a failed view as its crashed page's Reload button does: a
	/// fresh mount at the next entry point ([`View::tick`], [`View::sync`]).
	/// Nothing while the view draws its surface.
	pub fn reload(&self, ui: &mut stencil_ui::Document) {
		if self.crash.is_some() {
			self.reload.set(true);
			let now = ui.now;
			ui.wake_at(now);
		}
	}

	/// Why the view failed, as its crashed page's details line says; `None`
	/// while it draws its surface.
	pub fn crash_why(&self) -> Option<&str> {
		self.crash.as_ref().map(|crash| crash.why.as_str())
	}

	/// Gives the crashed page's runner the keys unless focus is already on
	/// the page; nothing while the view draws its surface.
	pub fn focus_crash(&self, ui: &mut stencil_ui::Document) {
		if let Some(crash) = &self.crash
			&& !self.crash_focused(ui)
		{
			crash.game.focus(ui);
		}
	}

	/// Developer crash injection: panics inside the same isolation boundary
	/// as a drawing failure, including the host's panic hook and reporting.
	pub fn crash(&mut self, ui: &mut stencil_ui::Document, why: &str) {
		let _ = self.isolated(ui, |_, _| panic!("{why}"));
	}

	/// [`View::tick`], panics unguarded.
	fn tick_now(&self, ui: &mut stencil_ui::Document, now: f64) -> Option<f64> {
		let mut guard = self.st.borrow_mut();
		let st = &mut *guard;
		st.host.expire(now);
		let mut next: Option<f64> = reap(ui, st, now);
		let mut due = |t: f64| next = Some(next.map_or(t, |n| n.min(t)));
		// Before the refits: a closing the engine finished asks for one.
		fold::finish(ui, st);
		if ui.items_pending(st.regions[0])
			|| st.transcript.fill.hidden
			|| !st.refit.is_empty()
			|| st.fit.pending.is_some()
			|| (crate::bar::fitting(st) && ui.node(st.regions[0]).layout().has_box)
		{
			due(now);
		}
		// A hibernated program advances nothing: its timers, rates and
		// streams hold as it left them, and only local motion asks for frames.
		let hibernated = st.host.hibernated;
		// A lost one's timers hold too, but what it had sent still settles:
		// rates reach their value, streams type out.
		if !hibernated
			&& st.host.lost_at.is_none()
			&& let Some(t) = st.clocks.timers.tick(ui, now)
		{
			due(t);
		}
		for (el, rate, unit, settled) in st.clocks.rates.values_mut().filter(|_| !hibernated) {
			// A settled rate's text is its target's, written once.
			let moving = rate.moving(now);
			if !moving && *settled {
				continue;
			}
			ui.set_frame_text(*el, &crate::clock::rate_text(rate.value(now), unit));
			*settled = !moving;
			if moving {
				due(now);
			}
		}
		if let Some(t) = st.resources.runs.tick(ui, now) {
			due(t);
		}
		for typing in st.clocks.typing.values().filter(|_| !hibernated) {
			if let Some(t) = typing.due() {
				due(t);
			}
		}
		for &t in st.clocks.rails.values() {
			due(t);
		}
		if let Some(t) = crate::hovercard::tick(ui, st, now) {
			due(t);
		}
		if let Some(t) = crate::drag::tick(ui, st, now) {
			due(t);
		}
		if let Some(t) = crate::swipe::tick(ui, st, now) {
			due(t);
		}
		if let Some(t) = crate::tray::tick(ui, st, now) {
			due(t);
		}
		next
	}

	/// Shows what became of run `id` ([`Output::Run`]) under its code block,
	/// now or once the block is drawn; nothing for a run it no longer
	/// keeps (cleared, run again, its block gone).
	pub fn ran(&mut self, ui: &mut stencil_ui::Document, id: RunId, ran: Ran<'_>) {
		let _ = self.isolated(ui, |view, ui| kinds::run::ran(&mut view.st.borrow_mut(), ui, id, ran));
	}

	/// Hands the view the file read `id` asked for ([`Output::ReadFile`]):
	/// its text, or why it could not be read. The next sync gives it to the
	/// kind that asked ([`State::take_read`]); a read nobody waits for any
	/// more is kept until the view goes.
	pub fn file_read(&mut self, id: ReadId, text: Result<String, String>) {
		let mut st = self.st.borrow_mut();
		st.resources.reads.insert(id, text);
		st.dirty = true;
	}

	/// Hands the view what stat `id` found ([`Output::StatFile`]): the next
	/// sync gives the links waiting for it their icon ([`crate::files`]).
	pub fn file_stat(&mut self, id: ReadId, kind: FileKind) {
		let mut st = self.st.borrow_mut();
		st.resources.files.answer(id, kind);
		st.dirty = true;
	}

	/// Hands the view what the host found of the commit read `id` asked
	/// about ([`Output::ReadCommit`]); `None`: no such commit there (no
	/// repository, an unknown hash, another machine). The next sync opens
	/// the commit chip's card waiting for it ([`crate::hovercard`]).
	pub fn commit_read(&mut self, id: ReadId, card: Option<CommitCard>) {
		let mut st = self.st.borrow_mut();
		st.chrome.hover.commit_read(id, card);
		st.dirty = true;
	}

	/// Runs entry point `f` unless the view failed. A panic in it, or a DOM
	/// handler's since the last entry point, fails the view
	/// ([`View::fail`]). `Err(changed)` when the view is failed: `changed`
	/// once it newly shows its crashed page, so the host re-measures it.
	pub(super) fn isolated<T>(
		&mut self,
		ui: &mut stencil_ui::Document,
		f: impl FnOnce(&mut Self, &mut stencil_ui::Document) -> T,
	) -> Result<T, bool> {
		if self.reload.replace(false) {
			self.remount(ui, None);
		}
		let pending = {
			let mut st = self.st.borrow_mut();
			match &mut st.fault {
				Fault::None => None,
				Fault::Pending(why) => Some(std::mem::take(why)),
				Fault::Shown { told } => return Err(!std::mem::replace(told, true)),
			}
		};
		let why = match pending {
			Some(why) => why,
			None => match catch(|| f(self, ui)) {
				Ok(value) => return Ok(value),
				Err(why) => why,
			},
		};
		self.fail(ui, &why);
		Err(true)
	}

	/// Starts over on a document read anew (a snapshot restored it: the
	/// window reattached or reconnected to the daemon): its stamps restart,
	/// so the nodes' stamps the view drew by, and every kind's state kept
	/// by them, say nothing about it, even at the exact same sequence. The
	/// pages of its `web` nodes go on ([`kinds::web::carry`]).
	fn follow_doc(&mut self, ui: &mut stencil_ui::Document, doc: &Document) {
		let now = doc.epoch().instance();
		if self.read.is_some_and(|instance| instance != now) && self.crash.is_none() {
			// A transcript already showing (a pane that woke, a reconnect)
			// takes its window at once, as a new conversation does, rather
			// than hiding to fill in and fading back.
			let shown = {
				let st = self.st.borrow();
				!st.transcript.fill.hidden && !ui.mounted_items(st.regions[0]).is_empty()
			};
			if self.remount(ui, Some(doc)) && shown {
				self.st.borrow_mut().replay(ui, doc.epoch());
			}
		}
		self.read = Some(now);
	}

	/// Remounts without keeping half-written drawing state. Only the host's
	/// wire id, copy flag and outstanding media releases survive, and with a
	/// document that goes on from the last one (`next`) the pages of the
	/// `web` nodes it still holds.
	fn remount(&mut self, ui: &mut stencil_ui::Document, next: Option<&Document>) -> bool {
		let (regions, sf, copy, paced) = {
			let st = self.st.borrow();
			(st.regions, st.sf.clone(), st.host.copy, st.transcript.pacing)
		};
		let [Some(main), Some(dock), Some(layer)] = regions.map(|el| ui.parent(el)) else {
			return false;
		};
		let webs = next.map(|doc| kinds::web::carry(ui, &mut self.st.borrow_mut(), doc));
		let old = std::mem::replace(self, Self::mount(ui, Hosts { main, dock, layer }));
		let out = catch(|| old.unmount(ui)).unwrap_or_else(|_| {
			for el in regions {
				if ui.parent(el).is_some() {
					ui.remove(el);
				}
			}
			Vec::new()
		});
		let mut st = self.st.borrow_mut();
		st.sf = sf;
		st.host.copy = copy;
		st.transcript.pacing = paced;
		st.resources.webs = webs.unwrap_or_default();
		st.out = out;
		true
	}

	/// Replaces a failed view by a crashed page in the same hosts and tells
	/// the host ([`Output::Crashed`]).
	fn fail(&mut self, ui: &mut stencil_ui::Document, why: &str) {
		tracing::error!(
			sf = self.st.borrow().sf,
			panic = why,
			"a surface view panicked; it shows a crashed page instead"
		);
		if !self.remount(ui, None) {
			self.st.borrow_mut().fault = Fault::Shown { told: true };
			return;
		}
		let main = {
			let mut st = self.st.borrow_mut();
			st.fault = Fault::Shown { told: false };
			st.out.push(Output::Crashed);
			st.regions[0]
		};
		self.crash = Some(notice(ui, main, why, &self.reload));
	}

	/// Lets go of the decoded pictures no mounted image shows (those kept so
	/// scrolling back shows them at once): the system is short of memory.
	/// One scrolled back into view decodes again.
	pub fn release_idle_images(&self, ui: &mut stencil_ui::Document) {
		self.st.borrow_mut().resources.images.drop_idle(ui);
	}

	/// Removes the regions, their handlers and the program's stylesheets.
	/// Returns what the host must still do about its media viewers, as it
	/// would on [`View::take`]'s outputs: the [`Output::Media`] and
	/// [`Output::Unmedia`] not taken yet, then an [`Output::Unmedia`] for
	/// every `media` slot still mounted. The other untaken outputs are
	/// dropped with the view.
	#[must_use]
	pub fn unmount(self, ui: &mut stencil_ui::Document) -> Vec<Output> {
		let mut st = self.st.borrow_mut();
		let st = &mut *st;
		let mut out: Vec<Output> = std::mem::take(&mut st.out)
			.into_iter()
			.filter(|o| matches!(o, Output::Media { .. } | Output::Unmedia { .. }))
			.collect();
		for m in st.nodes.values().chain(st.walk.orphans.values()) {
			kinds::viewer::unmount(&mut out, m);
		}
		for m in st.nodes.values_mut().chain(st.walk.orphans.values_mut()) {
			kinds::web::discard(ui, &mut st.resources.webs, m);
		}
		kinds::web::clear(ui, &mut st.resources.webs, st.regions);
		// A head's pictures and held steps, and the line of a step that shows
		// none, can be detached: no descendants of the regions discarded below.
		for head in std::mem::take(&mut st.transcript.folds).into_values() {
			head.remove(ui, st);
		}
		st.resources.images.clear(ui);
		for (name, _) in &st.sync.sheets {
			ui.remove_sheet(&sheet_name(&st.scope, name));
		}
		// A whole view goes, often as the one replacing it mounts: its nodes'
		// storage is freed over the frames after.
		for &el in &st.regions {
			ui.discard(el);
		}
		out
	}
}

/// A quiet, full-pane crash page; its game sleeps until explicitly started.
fn notice(
	ui: &mut stencil_ui::Document,
	main: NodeId,
	why: &str,
	reload: &Rc<Cell<bool>>,
) -> Crashed {
	let node = |ui: &mut stencil_ui::Document, parent: NodeId, tag: Tag, class: &str| {
		let el = ui.create(tag);
		ui.add_class(el, class);
		ui.append(parent, el);
		el
	};
	ui.add_class(main, "sf-crashed");
	let page = node(ui, main, Tag::Div, "sf-crash");
	let inner = node(ui, page, Tag::Div, "sf-crash-in");
	let icon = node(ui, inner, Tag::Div, "sf-crash-icon");
	ui.set_attr(icon, "aria-hidden", "true");
	// Original inline pixel art: a dog-eared page with a small sad face.
	for class in ["fold", "eye left", "eye right", "mouth"] {
		let pixel = node(ui, icon, Tag::Span, "sf-crash-pixel");
		for class in class.split_whitespace() {
			ui.add_class(pixel, class);
		}
	}
	let title = node(ui, inner, Tag::H1, "sf-crash-title");
	ui.append_text(title, &tr!("view_lifecycle.aw_snap"));
	let text = node(ui, inner, Tag::Div, "sf-crash-copy");
	// The phone's copy says what Reload keeps (crash.css).
	ui.append_text(text, &tr!("view_lifecycle.this_pane_crashed_reload_it_to"));
	let kept = node(ui, text, Tag::Span, "sf-crash-kept");
	ui.append_text(kept, &tr!("view_lifecycle.the_shell_s_session_and_scrollback"));
	ui.append_text(text, ".");
	let details = node(ui, inner, Tag::Div, "sf-crash-details");
	ui.set_attr(details, "role", "status");
	ui.append_text(details, why);
	let button = node(ui, inner, Tag::Button, "sf-crash-reload");
	ui.set_attr(button, "title", tr!("view_lifecycle.reload_this_pane"));
	ui.append_text(button, &tr!("view_lifecycle.reload"));
	let reload = Rc::clone(reload);
	ui.on_event(button, EventKind::Click, move |ui, ev| {
		reload.set(true);
		let now = ui.now;
		ui.wake_at(now);
		ev.stop();
	});
	Crashed { page, game: crate::dino::Dino::mount(ui, inner), why: why.to_owned() }
}

/// The document-wide name of program stylesheet `name` of the view with
/// scope token `scope`.
fn sheet_name(scope: &str, name: &str) -> String {
	format!("tsp:{scope}:{name}")
}

/// Installs `surface`'s stylesheets confined to the view's regions (see the
/// module docs): a sheet whose CSS changed is replaced in its place (its
/// parse errors reported), a new one added last, a vanished one removed.
/// Sheets that changed their order are all installed again. False when
/// [`Surface::sheets_version`] is as installed.
fn sync_sheets(ui: &mut stencil_ui::Document, st: &mut State, surface: &Surface) -> bool {
	if st.sync.sheets_version == surface.sheets_version() {
		return false;
	}
	st.sync.sheets_version = surface.sheets_version();
	let sheets = surface.sheets();
	let mut installed = std::mem::take(&mut st.sync.sheets);
	// The sheets both lists hold, in each one's order.
	let old = installed
		.iter()
		.map(|(n, _)| n.as_str())
		.filter(|n| sheets.iter().any(|s| s.name == *n));
	let new = sheets
		.iter()
		.map(|s| s.name.as_str())
		.filter(|n| installed.iter().any(|(m, _)| m == n));
	if !old.eq(new) {
		for (name, _) in std::mem::take(&mut installed) {
			ui.remove_sheet(&sheet_name(&st.scope, &name));
		}
	}
	let mut next = Vec::with_capacity(sheets.len());
	for sheet in sheets {
		let mut hasher = stencil_hash::hasher();
		sheet.css.hash(&mut hasher);
		let hash = hasher.finish();
		if !installed.contains(&(sheet.name.clone(), hash)) {
			let errors =
				ui.replace_scoped_sheet(&sheet_name(&st.scope, &sheet.name), &sheet.css, &st.scope);
			if !errors.is_empty() {
				let msg: Vec<String> = errors
					.iter()
					.map(|e| format!("{}:{}: {}", e.line, e.column, e.message))
					.collect();
				st.event(json!({ "ev": "error", "sheet": sheet.name, "msg": msg.join("; ") }));
			}
		}
		next.push((sheet.name.clone(), hash));
	}
	for (name, _) in &installed {
		if !next.iter().any(|(n, _)| n == name) {
			ui.remove_sheet(&sheet_name(&st.scope, name));
		}
	}
	st.sync.sheets = next;
	true
}
