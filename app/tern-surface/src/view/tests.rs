use serde_json::{Value, json};
use stencil_hash::HashMap;
use stencil_math::Size;
use stencil_term::{
	Config, FrozenSurfaceArchive, Kind, Screen, Surface, SurfaceId, SurfaceState, Surfaces,
	surface::{EpochId, InstanceUid},
};
use stencil_ui::{Document as UiDocument, EditCommand, ScrollBehavior, Tag, css::Property};

use super::{
	Chat, ChatWidth, DESIGN_FONT, EditOp, EditSent, Env, FIT_SIGHT_READS, Hosts, Intro, Output,
	Place, Settled, TAB_WIDTH, Tags, View, isolating, list_at_caret, spacing,
};
use crate::{LocalDraft, kinds::editing::EXPECT_MS};

struct Keyboard {
	ui:     UiDocument,
	view:   View,
	screen: Screen,
	seq:    u64,
}

impl Keyboard {
	fn new() -> Self {
		let mut ui = UiDocument::new();
		let host = ui.body();
		let view = View::mount(&mut ui, Hosts { main: host, dock: host, layer: host });
		let mut screen = Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
		screen.feed(b"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\"}\x1b\\");
		Self { ui, view, screen, seq: 0 }
	}

	fn surface(&self) -> &Surface {
		self.screen.surfaces().active_inline().unwrap()
	}

	fn frame(&mut self, ops: Value) {
		self.seq += 1;
		let frame = json!({"sf":"s1", "s":self.seq, "ops":ops});
		self
			.screen
			.feed(format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
		self.sync();
	}

	/// Syncs the view with the session surface, live or hibernated.
	fn sync(&mut self) {
		let surfaces = self.screen.surfaces();
		let surface = surfaces.active_inline().unwrap();
		let now = self.ui.now;
		self.view.sync(&mut self.ui, surface, &env(surfaces, now));
		assert!(self.view.crash_why().is_none(), "{:?}", self.view.crash_why());
	}
}

/// The host state of the tests' views.
fn env(surfaces: &Surfaces, now: f64) -> Env<'_> {
	Env {
		surfaces,
		dark: false,
		reduce_motion: false,
		font: DESIGN_FONT,
		ui_font: DESIGN_FONT,
		cell: Size::new(8.0, 17.0),
		advance: 8.0,
		now,
		visible: true,
		sized_headings: false,
		theme_markdown: false,
		split_diffs: false,
		plain_ask: false,
		tab_width: TAB_WIDTH,
		fold_work: false,
		fold_finished: false,
		expand_thoughts: false,
		thought_lines: 1,
		wrap_code: false,
		chat: Chat::default(),
		focused: true,
		fold_unfocused: false,
		window_focused: true,
		phone: false,
		compact: false,
		caption: Default::default(),
		place: Place::default(),
		dir: "",
		tags: Tags::default(),
		chat_width: ChatWidth::default(),
		times: crate::MessageTimes::default(),
		intro: Intro::default(),
		settings_window: false,
		native_editing: true,
		markdown_composer: false,
		plain_links: false,
		run_code: false,
		native_output: true,
		images: None,
		images_version: 0,
		attach: false,
		draft_editor: false,
		web: None,
	}
}

/// Syncs and fits `view` with surface `key` of `screen` until its layout
/// holds.
fn settle(ui: &mut UiDocument, view: &mut View, screen: &Screen, key: SurfaceId) {
	let surfaces = screen.surfaces();
	let surface = surfaces.get(key).unwrap();
	for _ in 0..8 {
		let env = env(surfaces, ui.now);
		view.sync(ui, surface, &env);
		ui.update(ui.now);
		view.fit(ui, surface, &env);
		ui.update(ui.now);
		assert!(view.crash_why().is_none(), "{:?}", view.crash_why());
	}
}

#[test]
fn keyboard_lists_follow_kind_replacement_removal_and_remount() {
	let mut pane = Keyboard::new();
	let all = EditOp::Command(EditCommand::SelectAll);
	let list = |p: &Keyboard| list_at_caret(&p.ui, &p.view.st.borrow());
	pane.frame(json!([["add", "layer", "s1", null, {"id":"layer", "k":"col", "c":[
		{"id":"menu", "k":"picker", "p":{"query":"abc", "cursor":3, "items":[]}}
	]}]]));
	assert!(pane.view.accepts(&pane.ui, all));
	assert!(!list(&pane));

	pane.frame(json!([["set", "menu", {"modal":false}]]));
	assert!(!pane.view.accepts(&pane.ui, all));
	assert!(list(&pane));

	pane.frame(json!([
		["del", "menu"],
		["add", "menu", "layer", null, {"id":"menu", "k":"overlay", "p":{"anchor":{"caret":"ed"}}}]
	]));
	assert!(list(&pane));
	assert!(
		pane
			.view
			.st
			.borrow()
			.nodes
			.of_kind(Kind::Picker)
			.next()
			.is_none()
	);
	pane.frame(json!([["del", "menu"]]));
	assert!(!list(&pane));

	pane.frame(json!([
		["add", "menu", "layer", null, {"id":"menu", "k":"picker", "p":{"modal":false}}],
		["add", "hint", "layer", null, {"id":"hint", "k":"overlay", "p":{"anchor":{"caret":"ed"}}}]
	]));
	// A replacement can also arrive under an occupied id without a separate
	// unmount.
	{
		let mut st = pane.view.st.borrow_mut();
		let hint = st.nodes.remove("hint").unwrap();
		st.nodes.insert("menu".to_owned(), hint);
		assert!(st.nodes.of_kind(Kind::Picker).next().is_none());
		assert!(list_at_caret(&pane.ui, &st));
	}
	pane.view.reload.set(true);
	pane.view.isolated(&mut pane.ui, |_, _| ()).unwrap();
	assert!(!list(&pane), "remount must forget the old surface's lists");
}

#[test]
fn leaving_an_agent_tracks_actionable_exits_and_layer_changes() {
	let mut pane = Keyboard::new();
	let leaves = |p: &Keyboard| p.view.leaves_agent(&p.ui, p.surface());
	pane.frame(json!([
		["add", "dock", "s1", null, {"id":"dock", "k":"col", "c":[
			{"id":"col", "k":"col", "p":{"composerPart":"composer"}, "c":[
				{"id":"crumb", "k":"text", "p":{"composerPart":"crumb", "actions":{"click":"up"}}},
				{"id":"exit", "k":"row", "p":{"composerPart":"exit"}},
				{"id":"ed", "k":"editor", "p":{"text":""}}
			]}
		]}],
		["focus", "ed"]
	]));
	assert!(!leaves(&pane), "a crumb without a clickable exit is not a way back");
	pane.frame(json!([["set", "exit", {"actions":{"click":"root"}}]]));
	assert!(
		pane
			.view
			.st
			.borrow()
			.composer
			.has_ancestors(pane.surface().doc())
	);
	assert!(leaves(&pane));
	pane.frame(json!([["add", "layer", "s1", null, {"id":"layer", "k":"col", "c":[
		{"id":"notice", "k":"toast", "p":{"text":"Saved"}}
	]}]]));
	assert!(leaves(&pane), "a toast does not take Escape");
	pane.frame(json!([["add", "sheet", "layer", null, {"id":"sheet", "k":"col"}]]));
	assert!(!leaves(&pane));
	pane.frame(json!([["del", "sheet"]]));
	assert!(leaves(&pane));
	pane.frame(json!([["set", "exit", {"actions":null}]]));
	assert!(!leaves(&pane), "removing the click invalidates the cached exit");
	pane.frame(json!([["set", "exit", {"actions":{"click":"root"}}]]));
	assert!(leaves(&pane));
	pane.frame(json!([["del", "exit"]]));
	assert!(!leaves(&pane), "removing the exit invalidates its ancestors' stamp");
}

#[test]
fn a_settled_fit_holds_while_only_another_part_of_the_window_lays_out() {
	let mut ui = UiDocument::new();
	let body = ui.body();
	let [main, dock, layer, other] = [(); 4].map(|()| {
		let el = ui.create(Tag::Div);
		ui.append(body, el);
		el
	});
	let regions = [main, dock, layer];
	let grow = |ui: &mut UiDocument, parent| {
		let el = ui.create(Tag::Div);
		ui.style(el).set(Property::Height, 10.0);
		ui.append(parent, el);
		ui.update(ui.now);
	};
	ui.update(ui.now);
	let epoch = EpochId::new(InstanceUid::fresh(), 7);
	let settled = Settled::of(&ui, regions, epoch);
	grow(&mut ui, other);
	let elsewhere = Settled::of(&ui, regions, epoch);
	assert_ne!(elsewhere.generation, settled.generation, "the document did change");
	assert_ne!(elsewhere.placement, settled.placement);
	assert_eq!((elsewhere.layout, elsewhere.sight), (settled.layout, settled.sight));
	grow(&mut ui, dock);
	assert_ne!(Settled::of(&ui, regions, epoch).layout, settled.layout, "a region grew");
}

#[test]
fn a_paint_animation_keeps_settled_fit_without_reading_visibility() {
	let mut ui = UiDocument::new();
	#[expect(
		clippy::literal_string_with_formatting_args,
		reason = "CSS braces, not a format string"
	)]
	let css = "html,body{margin:0}.port{overflow:hidden;height:40px}
		.sf-main{height:80px}.pulse{animation:pulse 1s linear infinite}
		@keyframes pulse{from{background-color:#000}to{background-color:#fff}}";
	assert!(ui.add_sheet("fit.css", css).is_empty());
	let body = ui.body();
	let host = ui.create(Tag::Div);
	ui.add_class(host, "port");
	ui.append(body, host);
	let pulse = ui.create(Tag::Div);
	ui.add_class(pulse, "pulse");
	ui.append(body, pulse);
	let view = View::mount(&mut ui, Hosts { main: host, dock: host, layer: host });
	ui.update(0.0);
	ui.update(16.0);
	let mut st = view.st.borrow_mut();
	st.transcript.spacing = spacing(&ui, st.regions[0]);
	let epoch = EpochId::new(InstanceUid::fresh(), 7);
	st.scrolling.scrolled = Some((epoch.instance(), 0));
	let settled = Settled::of(&ui, st.regions, epoch);
	st.fit.settled = Some(settled);
	FIT_SIGHT_READS.with(|n| n.set(0));

	ui.update(32.0);
	assert_ne!(ui.generation(), settled.generation, "the animation changed the document");
	assert_eq!(ui.placement_epoch(), settled.placement);
	assert!(st.ui_idle(&ui, &settled));
	assert_eq!(st.fit.settled, Some(settled));
	assert_eq!(FIT_SIGHT_READS.with(|n| n.get()), 0);

	ui.set_scroll(host, 0.0, 10.0);
	ui.update(ui.now);
	assert_ne!(ui.placement_epoch(), settled.placement);
	assert!(!st.still(&ui, &settled), "scrolling exposes a different slice");
	assert_eq!(FIT_SIGHT_READS.with(|n| n.get()), 3);
}

#[test]
fn a_panic_drawing_a_view_leaves_a_crashed_page_in_its_hosts_alone() {
	let mut ui = UiDocument::new();
	let body = ui.body();
	let [main, dock, layer] = [(); 3].map(|()| {
		let el = ui.create(Tag::Div);
		ui.append(body, el);
		el
	});
	let mut view = View::mount(&mut ui, Hosts { main, dock, layer });
	let before = view.st.borrow().regions;
	let failed = view.isolated(&mut ui, |_, _| -> u8 { panic!("drawing went wrong") });
	assert_eq!(failed, Err(true), "the failure is a change the host lays out");
	assert!(!isolating(), "the depth unwinds with the panic");
	let after = view.st.borrow().regions;
	assert!(before.iter().all(|&el| ui.parent(el).is_none()), "the half-drawn regions go");
	assert_eq!(after.map(|el| ui.parent(el)), [Some(main), Some(dock), Some(layer)]);
	let shown = ui.text_content(after[0]);
	assert!(shown.contains("drawing went wrong"), "the crashed page names the panic: {shown}");
	assert_eq!(view.isolated(&mut ui, |_, _| unreachable!()), Err::<(), _>(true));
	assert_eq!(view.isolated(&mut ui, |_, _| unreachable!()), Err::<(), _>(false));
	assert_eq!(ui.text_content(view.st.borrow().regions[0]), shown, "the crashed page stays");

	view.reload.set(true);
	let failed = view.isolated(&mut ui, |_, _| -> () { panic!("failed again on reload") });
	assert_eq!(failed, Err(true), "a fresh draw can fail through the same boundary");
	let shown = ui.text_content(view.st.borrow().regions[0]);
	assert!(shown.contains("failed again on reload"), "Reload does not suppress a fresh panic");
}

#[test]
fn a_hibernated_non_composer_field_leaves_keys_for_the_program() {
	for kind in ["input", "editor"] {
		let mut pane = Keyboard::new();
		pane.frame(json!([
			["add","main","s1",null,{"id":"main","k":"col"}],
			["add","dock","s1",null,{"id":"dock","k":"col","c":[
				{"id":"field","k":kind,"p":{"text":"original","typeahead":true}},
				{"id":"col","k":"col","p":{"composerPart":"composer"},"c":[
					{"id":"ed","k":"editor","p":{"text":"draft"}}
				]}
			]}],
			["focus","field"]
		]));
		assert!(pane.screen.hibernate_live_surfaces());
		let key = pane.surface().key();
		settle(&mut pane.ui, &mut pane.view, &pane.screen, key);
		assert!(!pane.view.accepts(&pane.ui, EditOp::Insert("x")));
		assert!(pane.view.edit(&mut pane.ui, EditOp::Insert("x")).is_none());
		assert_eq!(pane.view.local_draft(&pane.ui).unwrap().text, "draft");
	}
}

/// What a field expects the program to show when the link to it is lost
/// (typing still on its way) and what is typed meanwhile is a draft: it
/// draws, sends nothing while the link is down and makes a Return wait;
/// once the link is back it goes as one `edit` replacing the program's
/// text, again over a new connection when that one dropped too or when an
/// edit landing late moved that text on, until the program shows it: the
/// text sent is the text shown.
#[test]
fn a_draft_typed_while_the_link_is_lost_is_what_the_program_gets() {
	let mut pane = Keyboard::new();
	pane
		.screen
		.feed(b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"t\",\"features\":[\"edit\",\"send\"]}\x1b\\");
	let composer = |text: &str, cursor: usize| json!(["set","ed",{"text":text,"cursor":cursor}]);
	pane.frame(json!([
		["add","dock","s1",null,{"id":"dock","k":"col","c":[
			{"id":"col","k":"col","p":{"composerPart":"composer"},"c":[
				{"id":"ed","k":"editor","p":{"text":"abc","cursor":3}}
			]}
		]}],
		["focus","ed"]
	]));
	let edits = |pane: &mut Keyboard| -> Vec<Value> {
		pane
			.view
			.take()
			.into_iter()
			.filter_map(|out| match out {
				Output::Event(ev) if ev["ev"] == "edit" => Some(ev),
				_ => None,
			})
			.collect()
	};
	// Typed while the link still seemed up: it went, and is still on its way.
	pane.view.sent(&mut pane.ui, EditSent::Text(" def"));
	assert!(!pane.view.unsent());
	pane.view.set_offline(true, pane.ui.now);
	assert!(pane.view.unsent(), "what never reached the program is a draft");
	pane.view.sent(&mut pane.ui, EditSent::Text(" ghi"));
	pane.sync();
	assert_eq!(
		pane.view.local_draft(&pane.ui).map(|d| d.text).as_deref(),
		Some("abc def ghi"),
		"the draft draws"
	);
	assert!(edits(&mut pane).is_empty());

	// Back over a new connection: the program lost " def" and still shows "abc".
	pane.view.set_offline(false, pane.ui.now);
	pane.sync();
	let sent = edits(&mut pane);
	assert_eq!(sent.len(), 1, "{sent:?}");
	assert_eq!(
		(&sent[0]["from"], &sent[0]["to"], &sent[0]["len"]),
		(&json!(0), &json!(3), &json!(3))
	);
	assert_eq!(sent[0]["text"], "abc def ghi");
	assert!(pane.view.unsent(), "a Return waits until the program shows it");
	pane.sync();
	assert!(edits(&mut pane).is_empty(), "the same text is not measured against twice");

	// That connection drops before the edit lands, and stays down longer than
	// the program has to show a draft: the draft goes again over the next one.
	pane.view.set_offline(true, pane.ui.now);
	pane.ui.now += EXPECT_MS * 2.0;
	pane.view.set_offline(false, pane.ui.now);
	pane.sync();
	let sent = edits(&mut pane);
	assert_eq!(sent.len(), 1, "{sent:?}");
	assert_eq!(sent[0]["text"], "abc def ghi");

	// An edit sent before the link went lands late: the program dropped the
	// one measured against "abc", so it goes again against what it shows.
	pane.frame(json!([composer("abc def", 7)]));
	let sent = edits(&mut pane);
	assert_eq!(sent.len(), 1, "{sent:?}");
	assert_eq!((&sent[0]["to"], &sent[0]["len"]), (&json!(7), &json!(7)));
	pane.frame(json!([composer("abc def ghi", 11)]));
	assert!(!pane.view.unsent(), "the program shows the draft");
	assert!(edits(&mut pane).is_empty());
}

/// What was typed into a shown secret field while the link was lost is not
/// kept once the program is lost for good; a plain field's draft is.
#[test]
fn a_lost_programs_secret_draft_goes() {
	for secret in [false, true] {
		let mut pane = Keyboard::new();
		pane.screen.feed(
			b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"t\",\"features\":[\"edit\"]}\x1b\\",
		);
		pane.frame(json!([
			["add","dock","s1",null,{"id":"dock","k":"col","c":[
				{"id":"field","k":"input","p":{"text":"","cursor":0,"secret":secret,"reveal":true}}
			]}],
			["focus","field"]
		]));
		pane.view.set_offline(true, pane.ui.now);
		pane.view.sent(&mut pane.ui, EditSent::Text("hunter2"));
		assert!(pane.view.unsent(), "typed while the link is lost, secret={secret}");
		let kept = pane.view.take_drafts();
		let want = (!secret).then(|| ("field".to_owned(), "hunter2".to_owned(), 7));
		assert_eq!(kept, Vec::from_iter(want));
		assert!(!pane.view.unsent(), "none waits any more");
	}
}

#[test]
fn a_hibernated_surface_draws_main_and_dock_edits_locally_and_its_controls_still_act() {
	let mut pane = Keyboard::new();
	pane.frame(json!([
		["add", "main", "s1", null, {"id":"main", "k":"col", "c":[
			{"id":"said", "k":"text", "p":{"text":"Earlier words"}}
		]}],
		["add", "dock", "s1", null, {"id":"dock", "k":"col", "c":[
			{"id":"col", "k":"col", "p":{"composerPart":"composer"}, "c":[
				{"id":"ed", "k":"editor", "p":{"text":"", "cursor":0}}
			]},
			{"id":"go", "k":"button", "p":{"label":"Go"}}
		]}],
		["focus", "ed"]
	]));
	assert!(pane.screen.hibernate_live_surfaces());
	let key = pane.surface().key();
	assert_eq!(pane.surface().state(), SurfaceState::Hibernated);
	settle(&mut pane.ui, &mut pane.view, &pane.screen, key);
	{
		let st = pane.view.st.borrow();
		assert!(st.host.hibernated && st.host.listens, "its controls stay live for the host");
		for id in ["said", "ed", "go"] {
			let m = st.nodes.get(id).unwrap_or_else(|| panic!("{id} is drawn"));
			assert!(pane.ui.contains(m.el), "{id} is in the DOM");
		}
		assert!(pane.ui.has_class(st.regions[1], "sf-hibernated"));
	}

	// The composer edits here at once, with no program to answer.
	let edited = pane
		.view
		.edit(&mut pane.ui, EditOp::Insert("hi"))
		.expect("a local edit");
	assert!(edited.event.is_some(), "the edit is the host's to replay on wake");
	let draft =
		LocalDraft { node: "ed".to_owned(), text: "hi".to_owned(), cursor: 2, decor: None };
	assert_eq!(pane.view.local_draft(&pane.ui).as_ref(), Some(&draft));
	settle(&mut pane.ui, &mut pane.view, &pane.screen, key);
	assert_eq!(pane.view.local_draft(&pane.ui).as_ref(), Some(&draft), "no frame takes it back");
	assert!(pane.screen.set_hibernated_draft(
		key,
		&draft.node,
		draft.text,
		draft.cursor,
		draft.decor,
	));
	settle(&mut pane.ui, &mut pane.view, &pane.screen, key);
	pane
		.view
		.edit(&mut pane.ui, EditOp::Insert("!"))
		.expect("continued typing");
	assert_eq!(pane.view.local_draft(&pane.ui).unwrap().text, "hi!", "the caret survived redraw");

	// A program's button still reports its click, for the host to wake the
	// program with.
	let go = pane.view.st.borrow().nodes.get("go").expect("go").el;
	pane.view.take();
	pane.ui.click(go);
	pane.sync();
	let acted = pane.view.take().into_iter().any(|out| {
		matches!(out, Output::Event(ev) if ev["ev"] == "action" && ev["id"] == "go" && ev["act"] == "click")
	});
	assert!(acted, "the click reaches the host");
}

/// A transcript with one item per page, selected from the first row through
/// `end`.
fn selected_pages(
	missing: &[u32],
	end: usize,
) -> (UiDocument, View, Screen, SurfaceId, stencil_ui::NodeId, FrozenSurfaceArchive) {
	use stencil_ui::{InputEvent, Modifiers, Pointer, PointerButton};

	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	let mut live = Keyboard::new();
	let blocks: Vec<_> = (0..100)
		.map(|i| {
			json!({
				"id":format!("p{i}"),"k":"text","p":{"chatPart":"prompt","text":format!("Message {i}")}
			})
		})
		.collect();
	live.frame(json!([
		["add","main","s1",null,{"id":"main","k":"col","c":blocks}],
		["focus","p4"]
	]));
	let archive = FrozenSurfaceArchive::from_surface(
		live.surface(),
		&std::collections::HashMap::<String, f32>::new(),
		1,
	)
	.unwrap();
	let chunks: Vec<_> = (0..100)
		.filter(|i| !missing.contains(i))
		.map(|i| archive.decode_chunk(i).unwrap())
		.collect();
	let mut screen = Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
	let key = screen.load_hibernated_surface(&archive.header, &chunks);
	let mut ui = UiDocument::new();
	<stencil_effects::Effects as stencil_ui::Plugin>::install(&mut ui);
	stencil_kit::install(&mut ui, &[&stencil_theme_geist::GEIST, &stencil_theme_geist::PRODUCT]);
	stencil_kit::add_sheets(&mut ui, crate::SHEETS);
	ui.set_viewport(800.0, 600.0, 1.0);
	assert!(
		ui.add_sheet("pager.css", ".pager { height: 240px; overflow-y: auto }")
			.is_empty()
	);
	let body = ui.body();
	let pager = ui.create(Tag::Div);
	ui.add_class(pager, "pager");
	ui.append(body, pager);
	let mut view = View::mount(&mut ui, Hosts { main: pager, dock: body, layer: body });
	settle(&mut ui, &mut view, &screen, key);
	let main = view.st.borrow().regions[0];
	let mut row = |index| ui.rect(ui.item_element(main, index).unwrap()).raw();
	let (a, b) = (row(0), row(end));
	ui.handle_input(InputEvent::PointerDown {
		x:       a.x + 1.0,
		y:       a.center().y,
		button:  PointerButton::Primary,
		clicks:  1,
		pointer: Pointer::default(),
		mods:    Modifiers::default(),
	});
	ui.handle_input(InputEvent::PointerMove {
		x:       b.x + 40.0,
		y:       b.center().y,
		pointer: Pointer::default(),
		mods:    Modifiers::default(),
	});
	ui.handle_input(InputEvent::PointerUp {
		x:       b.x + 40.0,
		y:       b.center().y,
		button:  PointerButton::Primary,
		pointer: Pointer::default(),
		mods:    Modifiers::default(),
	});
	assert!(ui.input().selection().is_some(), "selection from {a:?} to {b:?}");
	(ui, view, screen, key, pager, archive)
}

#[test]
fn copying_before_selected_pages_arrive_waits_for_the_whole_range() {
	use std::{cell::RefCell, rc::Rc};

	let (mut ui, mut view, mut screen, key, pager, archive) = selected_pages(&[1, 2, 3], 4);
	let main = view.st.borrow().regions[0];
	let body = ui.body();
	let grid = stencil_termview::GridHandle::mount(
		&mut ui,
		body,
		Rc::new(RefCell::new(None::<stencil_term::Terminal>)),
	);
	// The selection, not the viewport, must request all three missing pages.
	ui.scroll_to(pager, 0.0, ui.items_total(main), ScrollBehavior::Auto);
	settle(&mut ui, &mut view, &screen, key);
	assert_eq!(view.needed_chunks(&ui, screen.surfaces().get(key).unwrap()), [1, 2, 3]);
	let selected = ui.input().selection();
	ui.copy("previous".to_owned());
	assert_eq!(grid.with_grid(&mut ui, |g, ui| g.copy(ui, None)), Some(true));
	assert_eq!(ui.copied(), Some("previous"));
	for i in [3, 1, 2] {
		assert!(screen.splice_surface_chunk(key, archive.decode_chunk(i).unwrap()));
		settle(&mut ui, &mut view, &screen, key);
		assert_eq!(ui.input().selection(), selected, "page {i} moved the selection");
		if i != 2 {
			assert_eq!(
				ui.copied(),
				Some("previous"),
				"a partial response never replaces the clipboard"
			);
		}
	}
	let copied = ui.copied().unwrap();
	assert!(copied.contains("Message 1\nMessage 2\nMessage 3"), "{copied:?}");
	assert_eq!(copied, stencil_ui::input::selection_text(&ui));
}

#[test]
fn eviction_keeps_the_selection_focus_and_navigation_targets() {
	let (mut ui, mut view, mut screen, key, pager, _) = selected_pages(&[], 2);
	let main = view.st.borrow().regions[0];
	let selection = stencil_ui::input::selection_text(&ui);
	assert!(selection.contains("Message 1"), "{selection:?}");
	ui.pin_item(main, Some(5));
	view.pin_chunk(Some(6));
	ui.scroll_to(pager, 0.0, ui.items_total(main), ScrollBehavior::Auto);
	settle(&mut ui, &mut view, &screen, key);
	let pages = view.evictable_chunks(&ui, screen.surfaces().get(key).unwrap());
	assert!(pages.iter().any(|&(i, _)| i == 7), "unprotected old messages page out");
	assert!(pages.iter().all(|&(i, _)| ![0, 1, 2, 4, 5, 6].contains(&i)), "{pages:?}");
	for (i, height) in pages {
		assert!(screen.evict_surface_chunk(key, i, Some(height)));
	}
	settle(&mut ui, &mut view, &screen, key);
	assert_eq!(stencil_ui::input::selection_text(&ui), selection);
	assert_eq!(screen.surfaces().get(key).unwrap().doc().focus(), Some("p4"));
	view.pin_chunk(None);
	assert!(
		view
			.evictable_chunks(&ui, screen.surfaces().get(key).unwrap())
			.iter()
			.any(|&(i, _)| i == 6)
	);
}

#[test]
fn a_paged_main_stands_in_cold_chunks_asks_for_near_ones_and_takes_them_in_place() {
	// Three turns of four blocks: three chunks of a turn each.
	let mut live = Keyboard::new();
	let mut ops = vec![json!(["add", "main", "s1", null, {"id":"main", "k":"col"}])];
	let mut heights = std::collections::HashMap::new();
	for turn in 0..3 {
		// Chunk 0 is far taller than the viewport, chunk 1 a little.
		let height = [1250.0_f32, 75.0, 40.0][turn];
		let prompt = format!("p{turn}");
		heights.insert(prompt.clone(), height);
		ops.push(json!(["add", prompt, "main", null, {"id":prompt, "k":"text", "p":{
			"chatPart":"prompt", "text":format!("Question {turn}")
		}}]));
		for work in 0..3 {
			let id = format!("w{turn}.{work}");
			heights.insert(id.clone(), height);
			ops.push(json!(["add", id, "main", null, {"id":id, "k":"text", "p":{
				"text":format!("Answer {turn}.{work}")
			}}]));
		}
	}
	live.frame(Value::Array(ops));
	let archive =
		FrozenSurfaceArchive::from_surface(live.surface(), &heights, 4).expect("a main region");
	assert_eq!(archive.header.chunks.len(), 3);

	let mut screen = Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
	let key =
		screen.load_hibernated_surface(&archive.header, &[archive.decode_chunk(2).expect("chunk 2")]);
	let mut ui = UiDocument::new();
	assert!(
		ui.add_sheet("pager.css", ".pager { height: 600px; overflow-y: auto }")
			.is_empty()
	);
	let body = ui.body();
	let pager = ui.create(Tag::Div);
	ui.add_class(pager, "pager");
	ui.append(body, pager);
	let mut view = View::mount(&mut ui, Hosts { main: pager, dock: body, layer: body });
	settle(&mut ui, &mut view, &screen, key);
	let main = view.st.borrow().regions[0];
	{
		let st = view.st.borrow();
		let b = &st.transcript.blocks;
		let cold: Vec<_> = b.cold.iter().map(|c| (c.chunk, c.at, c.item)).collect();
		assert_eq!(cold, [(0, 0, 0), (1, 0, 1)], "two stand-ins lead chunk 2");
		assert_eq!(b.units.len(), 4, "chunk 2's blocks");
		assert_eq!(ui.items_len(main), 6);
		assert!(ui.item_extent(main, 0).px >= 5000.0, "chunk 0 at its height");
	}

	// Near chunk 2's top, chunk 1 (just above it) loads first.
	let top = ui.item_top(main, 2);
	ui.scroll_to(pager, 0.0, top - 100.0, ScrollBehavior::Auto);
	settle(&mut ui, &mut view, &screen, key);
	let needed = view.needed_chunks(&ui, screen.surfaces().get(key).expect("paged"));
	assert_eq!(needed.first(), Some(&1), "{needed:?}");
	let p2 = view.st.borrow().transcript.blocks.keys["p2"];
	// A pane anchors a reading line in the block. The placeholder above
	// it is only an estimate, and shrinks when the real turn arrives.
	ui.set_scroll_anchor(main, Some(top + 8.0));

	assert!(screen.splice_surface_chunk(key, archive.decode_chunk(1).expect("chunk 1")));
	settle(&mut ui, &mut view, &screen, key);
	let needed = view.needed_chunks(&ui, screen.surfaces().get(key).expect("paged"));
	assert!(!needed.contains(&1), "{needed:?}");
	let st = view.st.borrow();
	let b = &st.transcript.blocks;
	let cold: Vec<_> = b.cold.iter().map(|c| (c.chunk, c.item)).collect();
	assert_eq!(cold, [(0, 0)], "chunk 1's stand-in gave way to its blocks");
	assert_eq!(b.units.len(), 8);
	assert_eq!(ui.items_len(main), 9);
	assert_eq!(b.keys["p2"], p2, "chunk 2's blocks keep their items");
	assert_eq!(b.unit(4), Some(5), "chunk 2 follows chunk 1's blocks");
	let held = ui
		.scroll_anchor(main)
		.expect("the reading line stays anchored");
	assert!((held - ui.item_top(main, 5) - 8.0).abs() < 1.0, "the same line remains in sight");
}

#[test]
fn hibernated_and_cold_paged_blocks_receive_sf_back() {
	let mut pane = Keyboard::new();
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "b0", "k": "text", "p": {"role": "omp.user", "text": "hello"}}
		]}]
	]));
	assert!(pane.screen.hibernate_live_surfaces());
	let key = pane.surface().key();
	settle(&mut pane.ui, &mut pane.view, &pane.screen, key);
	let st = pane.view.st.borrow();
	let el = st.nodes.get("b0").expect("b0 mounted").el;
	assert!(pane.ui.has_class(el, "sf-back"), "hibernated block must not play entrance animation");
}

#[test]
fn hydrating_two_consecutive_cold_pages_preserves_scroll_anchor() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	let mut source = Keyboard::new();
	source.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "b0", "k": "text", "p": {"chatPart": "prompt", "text": "chunk 0 a"}},
			{"id": "b1", "k": "text", "p": {"text": "chunk 0 b"}},
			{"id": "b2", "k": "text", "p": {"chatPart": "prompt", "text": "chunk 1 a"}},
			{"id": "b3", "k": "text", "p": {"text": "chunk 1 b"}},
			{"id": "b4", "k": "text", "p": {"chatPart": "prompt", "text": "chunk 2 a"}},
			{"id": "b5", "k": "text", "p": {"text": "chunk 2 b"}}
		]}]
	]));
	let heights: HashMap<String, f32> = (0..6).map(|i| (format!("b{i}"), 100.0)).collect();
	let archive =
		FrozenSurfaceArchive::from_surface(source.surface(), &heights, 2).expect("archive");
	assert_eq!(archive.header.chunks.len(), 3);

	let mut screen = Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
	let key =
		screen.load_hibernated_surface(&archive.header, &[archive.decode_chunk(2).expect("chunk 2")]);
	let mut ui = UiDocument::new();
	<stencil_effects::Effects as stencil_ui::Plugin>::install(&mut ui);
	stencil_kit::install(&mut ui, &[&stencil_theme_geist::GEIST, &stencil_theme_geist::PRODUCT]);
	stencil_kit::add_sheets(&mut ui, crate::SHEETS);
	ui.set_viewport(800.0, 400.0, 1.0);
	assert!(
		ui.add_sheet("pager.css", ".pager { height: 240px; overflow-y: auto }")
			.is_empty()
	);
	let body = ui.body();
	let pager = ui.create(Tag::Div);
	ui.add_class(pager, "pager");
	ui.append(body, pager);
	let mut view = View::mount(&mut ui, Hosts { main: pager, dock: body, layer: body });
	settle(&mut ui, &mut view, &screen, key);
	let main = view.st.borrow().regions[0];

	// Anchor inside cold chunk 0 (item 0), right before cold chunk 1 (item 1).
	let anchor_y = ui.item_top(main, 0) + 40.0;
	ui.set_scroll_anchor(main, Some(anchor_y));
	assert!(ui.scroll_anchor(main).is_some());

	// Hydrate BOTH consecutive cold pages (chunks 0 and 1) before the next sync.
	assert!(screen.splice_surface_chunk(key, archive.decode_chunk(0).expect("chunk 0")));
	assert!(screen.splice_surface_chunk(key, archive.decode_chunk(1).expect("chunk 1")));
	settle(&mut ui, &mut view, &screen, key);

	let held = ui
		.scroll_anchor(main)
		.expect("scroll anchor must survive hydrating two consecutive cold pages");
	assert!(
		(held - ui.item_top(main, 0) - 40.0).abs() < 1.0,
		"viewport offset within chunk 0 must be preserved: held={held}"
	);
}

#[test]
fn hibernated_non_prompt_editors_are_excluded_from_local_drafts() {
	for role in ["omp.editor.ask", "omp.editor.bash", "omp.editor.python"] {
		let mut pane = Keyboard::new();
		pane.frame(json!([
			["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
				{"id": "col", "k": "col", "p": {"role": role}, "c": [
					{"id": "ed", "k": "editor", "p": {"role": role, "text": "keep"}}
				]}
			]}],
			["focus", "ed"]
		]));
		assert!(pane.screen.hibernate_live_surfaces());
		let key = pane.surface().key();
		settle(&mut pane.ui, &mut pane.view, &pane.screen, key);
		assert!(
			pane.view.local_draft(&pane.ui).is_none(),
			"{role} must not be treated as a prompt composer draft"
		);
		assert!(
			!pane.view.accepts(&pane.ui, EditOp::Insert("x")),
			"{role} must not accept local edits while hibernated"
		);
		assert!(pane.view.edit(&mut pane.ui, EditOp::Insert("x")).is_none());
	}
}

#[test]
fn hibernated_atomic_decor_delete_remaps_decor_for_subsequent_edits() {
	let mut pane = Keyboard::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "col", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "ed", "k": "editor", "p": {
					"text": "ABCDtail",
					"cursor": 4,
					"decor": [{"from": 0, "to": 4, "atom": true, "s": "chip"}]
				}}
			]}
		]}],
		["focus", "ed"]
	]));
	assert!(pane.screen.hibernate_live_surfaces());
	let key = pane.surface().key();
	settle(&mut pane.ui, &mut pane.view, &pane.screen, key);

	// Backspace deletes the entire atomic decoration "ABCD" (0..4).
	assert!(
		pane
			.view
			.edit(&mut pane.ui, EditOp::Command(stencil_ui::EditCommand::DeleteBackward))
			.is_some()
	);
	let draft = pane.view.local_draft(&pane.ui).expect("local draft");
	assert_eq!(draft.text, "tail");
	assert_eq!(draft.cursor, 0);
	assert_eq!(draft.decor, Some(serde_json::Value::Null), "removed atom clears decor");

	// Persisting the draft clears decor on the hibernated surface.
	assert!(pane.screen.set_hibernated_draft(
		key,
		&draft.node,
		draft.text,
		draft.cursor,
		draft.decor,
	));
	settle(&mut pane.ui, &mut pane.view, &pane.screen, key);

	// A subsequent forward delete removes only 't', not "tail".
	assert!(
		pane
			.view
			.edit(&mut pane.ui, EditOp::Command(stencil_ui::EditCommand::DeleteForward))
			.is_some()
	);
	let after = pane
		.view
		.local_draft(&pane.ui)
		.expect("local draft after delete");
	assert_eq!(after.text, "ail");
	assert_eq!(after.cursor, 0);
	assert_eq!(after.decor, None);
}
