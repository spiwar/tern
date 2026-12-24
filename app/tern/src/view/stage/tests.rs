use stencil_kit::Select;
use stencil_platform::PowerEvent;
use stencil_ui::{InputEvent, Key, KeyPress, Modifiers, Pointer, PointerButton};
use stencil_window::system::{HasSystem, SystemEvent};

use super::*;
use crate::{
	daemon::{
		client::{Client, Welcome},
		identity::Identity,
		wire,
	},
	session::{HibernatedMeta, Session, tests::Played},
	settings::Settings,
};

mod folds;

/// A frame at `t` ms, as a window draws it; whether it asks for another.
fn frame_at(app: &mut Tern, t: f64) -> bool {
	let ticked = stencil_window::Doc::tick(app, t);
	stencil_window::update(app, t) || ticked
}

/// Plays from `t` until a sleeping pane that just left sight has let its
/// terminal and views go ([`LINGER_MS`]); the time then.
fn outlast(app: &mut Tern, t: f64) -> f64 {
	let due = t + LINGER_MS;
	frame_at(app, due);
	frame_at(app, due + 8.33);
	due + 8.33
}

/// Whether pane view `root` holds a transcript still filling in
/// ([`tern_surface::View::pace`]: `.sf-filling`).
fn filling(ui: &stencil_ui::Document, root: NodeId) -> bool {
	ui.has_class(root, "sf-filling") || ui.children(root).iter().any(|&c| filling(ui, c))
}

/// Shows, for the first time, a tab whose pane holds a resumed omp
/// transcript it never showed (as one the session daemon kept across a
/// restart), after the window idled 2 s resting, or with the user's
/// input held (`rest`). Returns whether its transcript was still filling
/// in on the frame that showed it, and the frames the last second of the
/// idling asked for.
fn first_show(rest: bool) -> (bool, usize) {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.ui.set_viewport(1440.0, 900.0, 1.0);
	app.session.new_tab();
	// A long omp transcript, left open: the recording ends closing its surface.
	let recording = std::fs::read_to_string("goldens/fixtures/omp-scrollback.jsonl").unwrap();
	let open = recording
		.lines()
		.filter(|line| !line.contains(r#""verb":"x""#))
		.collect::<Vec<_>>()
		.join("\n");
	let bytes = super::super::surface::recorded(&open);
	let pane = app.session.focus_id().expect("a pane");
	app.session
		.pane_mut(pane)
		.and_then(|p| p.term.as_mut())
		.expect("a terminal")
		.screen_mut()
		.feed(&bytes);
	app.session.select_tab(0);
	app.render();
	let policy = app.ui.frame_policy();
	app.ui
		.set_frame_policy(stencil_ui::anim::FramePolicy { interacting: !rest, ..policy });
	let mut t = 0.0;
	let mut asked = 0;
	for n in 0..240 {
		t += 8.33;
		asked += usize::from(frame_at(&mut app, t) && n >= 120);
	}
	app.ui
		.set_frame_policy(stencil_ui::anim::FramePolicy { interacting: false, ..policy });
	app.session.select_tab(1);
	app.render();
	frame_at(&mut app, t + 8.33);
	let root = app.stage.pane_root(pane).expect("its view");
	(filling(&app.ui, root), asked)
}

/// A tab never shown since its panes mounted warms up while the window
/// rests, then asks for no frames, and shows its transcript whole on the
/// frame that shows it. Shown before it warmed up (input held), the
/// transcript fills in over the next frames instead of holding that one.
#[test]
fn a_tab_never_shown_warms_up_while_the_window_rests() {
	let (cold, _) = first_show(false);
	let (warmed, asked) = first_show(true);
	assert!(cold, "shown cold, the transcript fills in");
	assert!(!warmed, "warmed up, the transcript shows whole at once");
	assert_eq!(asked, 0, "frames asked for at rest once warm");
}

/// Delivers the Focus/Blur events focus moves queued, then the frame's
/// deferred hooks, as a frame does.
fn deliver(app: &mut Tern) {
	app.ui.dispatch_pending();
	app.drain_deferred();
}

/// An omp chat surface `s1`: `turns` turns in `main` (a prompt `p{n}` and
/// three answers saying "Needle"), an empty composer `ed` in `dock`,
/// focused.
fn chat_surface(turns: usize) -> Vec<u8> {
	let mut ops = vec![
		serde_json::json!(["add", "main", "s1", null, {"id": "main", "k": "col"}]),
		serde_json::json!(["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": ""}},
			]},
		]}]),
	];
	for turn in 0..turns {
		let prompt = format!("p{turn}");
		ops.push(serde_json::json!(["add", prompt, "main", null, {
			"id": prompt, "k": "text", "p": {"chatPart": "prompt", "text": format!("Question {turn}")},
		}]));
		for work in 0..3 {
			let id = format!("w{turn}.{work}");
			ops.push(serde_json::json!(["add", id, "main", null, {"id": id, "k": "col", "c": [
				{"id": format!("{id}.t"), "k": "text", "p": {"text": format!("Answer {turn} part {work} Needle")}},
			]}]));
		}
	}
	ops.push(serde_json::json!(["focus", "ed"]));
	let open = serde_json::json!({"id": "s1", "mode": "inline", "chat": true});
	let frame = serde_json::json!({"sf": "s1", "s": 1, "ops": ops});
	format!("\x1b_tsp;o;{open}\x1b\\\x1b_tsp;f;{frame}\x1b\\").into_bytes()
}

/// A screen its program drew [`chat_surface`] of `turns` turns on.
fn chat_screen(turns: usize) -> stencil_term::Screen {
	let lenses = std::sync::Arc::new(tern_lens::Registry::default());
	let config = crate::profile::config(stencil_term::Theme::default(), 1000, lenses);
	let mut screen = stencil_term::Screen::with_config(80, 24, config);
	screen.set_surface_env(stencil_term::SurfaceEnv {
		enabled: true,
		..stencil_term::SurfaceEnv::default()
	});
	screen.feed(&chat_surface(turns));
	screen
}

#[test]
fn run_card_reveals_the_start_of_a_chat_and_an_earlier_command() {
	use crate::widgets::Placed;

	let settings = Settings { widgets: vec![Placed::new("run")], ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	let pane = app.session.focus_id().unwrap();
	let screen = stencil_term::Screen::with_config(80, 24, stencil_term::Config {
		surfaces: true,
		..stencil_term::Config::default()
	});
	let inbox = stencil_term::Inbox::new();
	app.session.pane_mut(pane).unwrap().term =
		Some(stencil_term::Terminal::remote(screen, Played, &inbox));
	let click = |app: &mut Tern, selector: &str| {
		let node = app.ui.query_all(selector).unwrap()[0];
		assert!(app.ui.click(node));
		app.stage.reclaim_terms(&mut app.session);
		deliver(app);
	};

	// Leave a row before the first command so scrolling to the very top is
	// wrong.
	inbox.push(b"welcome\r\n$ earlier\r\n\x1b]133;C;cmdline=earlier\x07");
	inbox.push(&b"output\r\n".repeat(80));
	inbox.push(b"\x1b]133;D;0\x07");
	app.session.poll();
	inbox.push(b"$ omp\r\n\x1b]133;C;cmdline=omp\x07");
	inbox.push(&chat_surface(20));
	app.session.poll();
	let screen = app
		.session
		.focused()
		.unwrap()
		.term
		.as_ref()
		.unwrap()
		.screen();
	let (_, key) = screen.owning_anchor().unwrap();
	app.render();
	frame_at(&mut app, 0.0);
	let chat_top = |app: &Tern| {
		let grid = app.stage.grid(&app.ui, pane).unwrap();
		grid.block_view(key).unwrap().0
	};
	assert!(chat_top(&app) > 800.0, "the view starts deep in the chat");
	click(&mut app, "#widgetbar [data-widget='run']");
	click(&mut app, ".wgc-foot .wgc-btn");
	frame_at(&mut app, 100.0);
	// `block_view` clamps to (0, 0) for a block wholly below the viewport,
	// so the chat must also show.
	let (top, bottom) = app
		.stage
		.grid(&app.ui, pane)
		.unwrap()
		.block_view(key)
		.unwrap();
	assert!(top < 1.0 && bottom > 400.0, "Show output reveals the first turn: {top}..{bottom}");

	// Once omp exits its transcript stays in scrollback and the shell rows
	// around it can show again. Jump across it from the live end.
	app.stage.reclaim_terms(&mut app.session);
	inbox.push(b"\x1b_tsp;x;{\"id\":\"s1\",\"keep\":true}\x1b\\\x1b]133;D;0\x07");
	app.session.poll();
	app.render();
	frame_at(&mut app, 200.0);
	app.stage.reclaim_terms(&mut app.session);
	let term = app.session.pane_mut(pane).unwrap().term.as_mut().unwrap();
	let handle = app.stage.grid_handle(pane).unwrap();
	handle.with_grid(&mut app.ui, |grid, ui| grid.scroll_to_end(ui, term));
	assert!(chat_top(&app) > 800.0);
	click(&mut app, ".wgc-run-row.jumps");
	frame_at(&mut app, 300.0);
	app.stage.reclaim_terms(&mut app.session);
	let screen = app
		.session
		.focused()
		.unwrap()
		.term
		.as_ref()
		.unwrap()
		.screen();
	let top = screen.lines_pushed() - screen.display_offset() as u64;
	assert_eq!(top, 1, "the earlier command line");
}

/// The first frame of either chat must already show its latest reply
/// even if the other chat was scrolled back when the user switched.
#[test]
fn switching_agents_starts_at_the_bottom_without_replaying_messages() {
	use serde_json::json;

	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	let pane = app.session.focus_id().unwrap();
	let feed = |app: &mut Tern, bytes: &[u8]| {
		app.stage.reclaim_terms(&mut app.session);
		let term = app.session.pane_mut(pane).unwrap().term.as_mut().unwrap();
		term.screen_mut().feed(bytes);
		app.render();
	};
	let scroll_back = |app: &mut Tern| {
		app.stage.reclaim_terms(&mut app.session);
		let term = app.session.pane_mut(pane).unwrap().term.as_mut().unwrap();
		let handle = app.stage.grid_handle(pane).unwrap();
		handle.with_grid(&mut app.ui, |grid, ui| {
			grid.scroll_by(ui, term, i32::MAX);
			assert!(!grid.follows());
		});
	};
	let check = |app: &Tern, last: &str| {
		let ui = &app.ui;
		let main = ui.query_all(".sf-main:not(.sf-hidden)").unwrap()[0];
		let dock = ui.query_all(".tv-dock").unwrap()[0];
		let reply = ui.query_all(&format!("[data-id='{last}']")).unwrap()[0];
		let end = ui.rect_now(main).raw().bottom();
		let top = ui.rect_now(dock).raw().y;
		assert!((end - top).abs() < 1.0, "{last}: transcript ends at {end}, dock at {top}");
		let last_y = ui.rect_now(reply).raw().bottom();
		assert!((0.0..80.0).contains(&(top - last_y)), "{last}: reply at {last_y}, dock at {top}");
		for el in [main, reply] {
			assert_eq!(ui.node(el).style().computed.number(Property::Opacity), Some(1.0), "{last}");
		}
	};
	let mut main = chat_surface(20);
	main.extend_from_slice(b"\x1b_tsp;f;{\"sf\":\"s1\",\"s\":2,\"ops\":[[\"set\",\"w19.2\",{\"role\":\"omp.assistant\"}]]}\x1b\\");
	feed(&mut app, &main);
	for i in 1..=12 {
		frame_at(&mut app, f64::from(i) * 50.0);
	}

	let replies: Vec<_> = (0..80).map(|i| json!({
		"id": format!("a{i}"), "k": "text", "p": {"role": "omp.assistant", "text": format!("Reply {i}")},
	})).collect();
	let open = json!({"id": "sub", "mode": "screen", "inline": true, "role": "omp.session"});
	let frame = json!({"sf": "sub", "s": 1, "ops": [
		["add", "main", "sub", null, {"id": "main", "k": "col", "c": replies}],
		["add", "dock", "sub", null, {"id": "dock", "k": "col", "c": [
			{"id": "input", "k": "editor", "p": {"text": ""}},
		]}],
		["focus", "input"],
	]});
	let switch = format!("\x1b_tsp;o;{open}\x1b\\\x1b_tsp;f;{frame}\x1b\\");
	// Once with Main's latest reply retained, then with it scrolled
	// out of the virtual window and mounted anew on return.
	for t in [700.0, 1000.0] {
		feed(&mut app, switch.as_bytes());
		frame_at(&mut app, t);
		check(&app, "a79");
		scroll_back(&mut app);
		frame_at(&mut app, t + 50.0);
		feed(&mut app, b"\x1b_tsp;x;{\"id\":\"sub\"}\x1b\\");
		frame_at(&mut app, t + 100.0);
		check(&app, "w19.2");
		scroll_back(&mut app);
		frame_at(&mut app, t + 150.0);
	}
}

/// A window of two tabs with daemon answers driven by the test,
/// the first tab shown and drawn: its pane
/// sleeps ([`Pane::hibernated`]) with what its daemon showed of it, a
/// chat surface of ten turns archived in chunks of two turns, the newest
/// chunk sent along.
pub(in crate::view) struct Asleep {
	pub app:     Tern,
	/// The sleeping pane, in the first tab.
	pub pane:    u64,
	/// The second tab's pane.
	pub other:   u64,
	/// Its surface's archive, as its daemon keeps it.
	pub archive: stencil_term::FrozenSurfaceArchive,
	pub client:  Client,
}

pub(in crate::view) fn asleep() -> Asleep {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	let welcome = Welcome {
		ids:      1,
		layout:   None,
		identity: Identity { hops: Vec::new() },
		conn:     1,
		build:    None,
		version:  wire::VERSION,
		plugins:  None,
		window:   Some(String::new()),
	};
	let client = Client::replaying(wire::VERSION);
	app.session.attach(client.clone(), welcome);
	while app.session.tabs.len() < 2 {
		app.session.new_tab();
	}
	app.session.select_tab(1);
	let other = app.session.focus_id().expect("the second tab's pane");
	app.session.select_tab(0);
	let pane = app.session.focus_id().expect("the first tab's pane");

	let lenses = std::sync::Arc::new(tern_lens::Registry::default());
	let config = crate::profile::config(stencil_term::Theme::default(), 1000, lenses);
	let mut screen = stencil_term::Screen::with_config(80, 24, config.clone());
	screen.set_surface_env(stencil_term::SurfaceEnv {
		enabled: true,
		..stencil_term::SurfaceEnv::default()
	});
	screen.feed(&chat_surface(10));
	let surface = screen
		.surfaces()
		.iter()
		.rev()
		.find(|s| s.id() == "s1")
		.expect("the chat surface");
	let archive = stencil_term::FrozenSurfaceArchive::from_surface(
		surface,
		&std::collections::HashMap::<String, f32>::new(),
		6,
	)
	.expect("a main region");
	assert!(archive.header.chunks.len() > 1, "chunks stay out of the window");
	let newest = archive.header.chunks.last().expect("chunks").index;
	// As on the daemon, the saved terminal already contains the frozen
	// document. The window restores paging information, not a second copy.
	let mut tail = stencil_term::Screen::with_config(80, 24, config);
	tail.set_surface_env(stencil_term::SurfaceEnv {
		enabled: true,
		..stencil_term::SurfaceEnv::default()
	});
	tail.feed(b"\x1b[?1004h");
	tail.load_hibernated_surface(&archive.header, &[archive.decode_chunk(newest).unwrap()]);
	let meta = HibernatedMeta {
		title:            String::from("omp"),
		cwd:              String::new(),
		cols:             80,
		rows:             24,
		omp_session_file: None,
		header:           bytes::Bytes::from(archive.encode_header()),
		tail_screen:      tail.save().into(),
		loaded:           vec![newest],
		snapshot:         42,
		mirror_gen:       1,
		rebuilt:          false,
	};
	let p = app.session.pane_mut(pane).expect("the pane");
	p.term = None;
	p.ended = None;
	p.hibernated = true;
	p.waking = false;
	p.hibernate_meta = Some(meta);
	app.render();
	deliver(&mut app);
	frame_at(&mut app, 8.33);
	deliver(&mut app);
	Asleep { app, pane, other, archive, client }
}

/// A memory warning drops the views of the panes the last sync did not lay
/// out, but an awake one's whose composer holds text, which no keystroke
/// may lose; a sleeping pane's draft rides its wake, so it goes all the
/// same.
#[test]
fn a_memory_warning_sheds_panes_out_of_sight_but_awake_drafts() {
	let held = |id, placed, asleep, draft| Held { id, placed, mounted: true, asleep, draft };
	let dropped = sheddable([
		held(1, true, false, false),
		held(2, false, false, false),
		held(3, false, false, true),
		held(4, false, true, true),
		held(5, true, true, false),
		Held { id: 6, placed: false, mounted: false, asleep: false, draft: false },
	]);
	assert_eq!(dropped, [2, 4], "out of sight with views, and no awake draft");
}

/// After a memory warning a pane out of sight has let go of its views and
/// kept its terminal, the pane in sight kept its own, and the first mounts
/// its transcript again from its program's screen once it shows.
#[test]
fn panes_shed_on_a_memory_warning_mount_again_as_they_show() {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.session.new_tab();
	let away = app.session.focus_id().expect("the second tab's pane");
	app.session.select_tab(0);
	let shown = app.session.focus_id().expect("the first tab's pane");
	// No shell runs in them: its first prompt would end the chat.
	let inbox = stencil_term::Inbox::new();
	for pane in [shown, away] {
		app.session.pane_mut(pane).expect("the pane").term =
			Some(stencil_term::Terminal::remote(chat_screen(3), Played, &inbox));
	}
	// Each tab shown once, the second one left last.
	app.session.select_tab(1);
	app.render();
	frame_at(&mut app, 8.33);
	deliver(&mut app);
	app.session.select_tab(0);
	app.render();
	frame_at(&mut app, 16.66);
	deliver(&mut app);
	let mounted = |app: &Tern, pane| app.stage.surfaces(pane).is_some_and(|v| !v.is_empty());
	assert!(mounted(&app, shown) && mounted(&app, away), "out of sight, it keeps its views");

	app.system_event(&SystemEvent::Power(PowerEvent::LowMemory));
	assert!(mounted(&app, shown), "the pane in sight keeps its views");
	assert!(!mounted(&app, away), "the pane out of sight lets them go");
	assert!(
		app.session.pane(away).is_some_and(|p| p.term.is_some()),
		"awake, it keeps its program's screen"
	);

	app.session.select_tab(1);
	app.render();
	frame_at(&mut app, 25.0);
	deliver(&mut app);
	assert!(mounted(&app, away), "shown again, its transcript mounts");
}

/// The daemon starts waking sleeping pane `id` of `app`.
fn wakes(app: &mut Tern, client: &Client, id: u64) {
	let native = crate::session::hosts::native(id);
	client.replay(wire::Reply::Waking { pane: native, instance: 1 });
	app.session.poll();
}

/// Waking pane `id` of `app` is back: its daemon sends its program's live
/// screen, the chat it showed asleep.
fn woke(app: &mut Tern, client: &Client, id: u64) {
	let live = chat_screen(10);
	client.replay(wire::Reply::Snapshot {
		pane:       crate::session::hosts::native(id),
		cols:       80,
		rows:       24,
		exited:     None,
		keep_open:  false,
		screen:     live.save().into(),
		instance:   1,
		restart_id: 0,
	});
	app.session.poll();
	app.render();
}

/// The circle in colour of the drain the grid of pane view `root` wears
/// now; `None` without one.
fn drained(app: &Tern, root: NodeId) -> Option<f32> {
	let grid = app
		.ui
		.query_all(".tv")
		.expect("a selector")
		.into_iter()
		.find(|&el| app.ui.ancestors(el).any(|a| a == root))
		.expect("its grid");
	match app
		.ui
		.node(grid)
		.style()
		.computed
		.get(stencil_ui::css::Property::Filter)
	{
		stencil_ui::css::Value::Filters(list) => match &list[..] {
			[stencil_ui::css::FilterFn::Registered { args, .. }] => match &args[..] {
				[stencil_ui::css::Value::Number(reveal)] => Some(*reveal),
				other => panic!("drain's args: {other:?}"),
			},
			[] => None,
			other => panic!("filters: {other:?}"),
		},
		_ => None,
	}
}

/// A sleeping pane drains to grey; woken, with what resumes named on its
/// card, a circle of it in colour grows from the middle; back, the circle
/// opens to the corners from where it stood.
#[test]
fn a_sleeping_pane_drains_to_grey_and_floods_back_as_it_wakes() {
	let Asleep { mut app, pane, client, .. } = asleep();
	frame_at(&mut app, 16.66);
	let root = app.stage.pane_root(pane).expect("its view");
	let has = |app: &Tern, class| app.ui.has_class(root, class);
	assert!(has(&app, "asleep") && !has(&app, "waking"), "asleep");
	assert_eq!(drained(&app, root), Some(0.0), "drained whole");
	wakes(&mut app, &client, pane);
	app.render();
	frame_at(&mut app, 33.33);
	assert!(has(&app, "waking") && !has(&app, "asleep"), "waking");
	frame_at(&mut app, 500.0);
	let early = drained(&app, root).expect("draining");
	assert!(early > 0.0, "growing: {early}");
	frame_at(&mut app, 2000.0);
	let grown = drained(&app, root).expect("draining");
	assert!(grown > early && grown < 0.7, "toward its hold: {grown}");
	woke(&mut app, &client, pane);
	frame_at(&mut app, 2016.66);
	assert!(!has(&app, "waking") && !has(&app, "asleep"), "awake");
	let opening = drained(&app, root).expect("opening");
	assert!(opening >= grown - 1e-3 && opening < 1.0, "opens from where it stood: {opening}");
	frame_at(&mut app, 2500.0);
	assert_eq!(drained(&app, root), None, "open");
}
/// Whether pane `id` wakes ([`Pane::waking`]).
fn waking(app: &Tern, id: u64) -> bool {
	app.session.pane(id).expect("the pane").waking
}

/// A sleeping pane on screen that wakes swaps its frozen transcript for
/// its program's live one in place: the transcript never empties to fill
/// in and fade back.
#[test]
fn a_woken_pane_keeps_its_transcript_on_screen() {
	let Asleep { mut app, pane, client, .. } = asleep();
	let mut t = 16.66;
	for _ in 0..30 {
		t += 8.33;
		frame_at(&mut app, t);
	}
	let root = app.stage.pane_root(pane).expect("its view");
	assert!(!filling(&app.ui, root), "asleep, the transcript shows");
	let blocks = |app: &Tern| {
		app.ui
			.query_all(".sf-main > [data-id]")
			.map_or(0, |els| els.len())
	};
	assert!(blocks(&app) > 0, "asleep, its blocks are mounted");
	wakes(&mut app, &client, pane);
	woke(&mut app, &client, pane);
	for n in 0..20 {
		t += 8.33;
		frame_at(&mut app, t);
		let p = app.session.pane(pane).expect("the pane");
		assert!(!p.hibernated, "the live screen installed");
		let root = app.stage.pane_root(pane).expect("its view");
		assert!(!filling(&app.ui, root), "frame {n} after the wake hid the transcript");
		assert!(blocks(&app) > 0, "frame {n} after the wake emptied the transcript");
	}
}

/// A sleeping pane out of sight lets its terminal go and is never warmed
/// up; back in sight its tail and dock are rebuilt from what its daemon
/// showed, and a new size reflows it here without waking it.
#[test]
fn a_hibernated_pane_evicts_off_tab_skips_warming_and_reflows_without_waking() {
	let Asleep { mut app, pane, other, .. } = asleep();
	assert!(app.session.pane(pane).is_some_and(|p| p.term.is_some()), "shown, it is rebuilt");

	app.session.select_tab(1);
	app.render();
	frame_at(&mut app, 16.66);
	assert_eq!(app.session.focus_id(), Some(other));
	let t = outlast(&mut app, 16.66);
	let p = app.session.pane(pane).expect("the pane");
	assert!(p.hibernated, "it sleeps on");
	assert!(p.term.is_none(), "out of sight, its terminal is evicted");
	assert!(app.stage.surfaces(pane).is_none_or(|v| v.is_empty()), "and its views");
	assert_ne!(cold(&app), Some(pane), "a sleeping pane is never warmed up");

	app.session.select_tab(0);
	app.render();
	frame_at(&mut app, t + 8.33);
	deliver(&mut app);
	let p = app.session.pane(pane).expect("the pane");
	assert!(!p.waking, "coming into sight does not wake it");
	let term = p.term.as_ref().expect("back in sight, its tail is rebuilt");
	assert_eq!(
		term
			.screen()
			.surfaces()
			.iter()
			.filter(|s| s.id() == "s1")
			.count(),
		1
	);
	let doc = term
		.screen()
		.surfaces()
		.hibernated()
		.expect("its frozen surface")
		.doc();
	assert!(doc.get("dock").is_some(), "its dock is back");
	assert!(doc.get("main").is_some(), "its transcript is back");
	assert!(app.stage.surfaces(pane).is_some_and(|v| !v.is_empty()), "its surface is mounted");
	let cols = term.screen().cols();

	app.ui.set_viewport(760.0, 600.0, 1.0);
	app.render();
	frame_at(&mut app, t + 16.66);
	frame_at(&mut app, t + 25.0);
	let p = app.session.pane(pane).expect("the pane");
	assert!(p.hibernated && !p.waking, "a resize never wakes it");
	let reflowed = p.term.as_ref().expect("its terminal").screen().cols();
	assert!(reflowed < cols, "it reflowed here to the narrower stage: {cols} -> {reflowed}");
}

/// The actual text drawn by the sleeping editor.
fn draft(app: &Tern, id: u64) -> Option<&str> {
	let term = app.session.pane(id)?.term.as_ref()?;
	Some(
		term
			.screen()
			.surfaces()
			.hibernated()?
			.doc()
			.get("ed")?
			.text(),
	)
}

/// Typing into a sleeping pane's composer edits its draft here at once.
/// Without Wake on type the pane sleeps on while drafting and Return
/// wakes it to send; with it the first keystroke wakes it.
#[test]
fn typing_in_a_hibernated_composer_updates_locally_and_respects_wake_on_type() {
	use super::super::composer;

	let Asleep { mut app, pane, .. } = asleep();
	app.session.settings.hibernate.wake_on_type = false;
	assert_eq!(composer::focused_grid(&app), Some(pane), "its composer has the keys");
	assert!(composer::insert(&mut app, "hello"), "the composer takes the text");
	assert_eq!(draft(&app, pane), Some("hello"), "the draft is edited here");
	assert!(!waking(&app, pane), "drafting does not wake it");
	assert!(composer::key(&mut app, &KeyPress::new(Key::Enter, Modifiers::default())));
	let p = app.session.pane(pane).expect("the pane");
	assert_eq!(draft(&app, pane), Some(""), "the next key starts a new message");
	assert!(p.waking, "Return wakes it");

	let Asleep { mut app, pane, .. } = asleep();
	app.session.settings.hibernate.wake_on_type = true;
	assert!(composer::insert(&mut app, "x"), "the composer takes the text");
	assert_eq!(draft(&app, pane), Some("x"), "the draft is edited here");
	assert!(waking(&app, pane), "the first keystroke wakes it");
}

/// Flipping away from a sleeping pane and back keeps its transcript mounted,
/// each visit counting its time out of sight anew.
#[test]
fn a_hibernated_pane_shown_again_soon_keeps_its_views() {
	let Asleep { mut app, pane, .. } = asleep();
	let transcript = |app: &Tern| {
		app.ui
			.query_all(".sf-main > [data-id]")
			.expect("a valid selector")
	};
	let mounted = transcript(&app);
	assert!(!mounted.is_empty(), "shown, its transcript is mounted");
	let mut t = 16.66;
	for _ in 0..3 {
		app.session.select_tab(1);
		app.render();
		frame_at(&mut app, t);
		t += LINGER_MS / 2.0;
		frame_at(&mut app, t);
		app.session.select_tab(0);
		app.render();
		t += 8.33;
		frame_at(&mut app, t);
		assert_eq!(transcript(&app), mounted, "the same elements");
	}
	outlast(&mut app, t);
	assert!(app.session.pane(pane).is_some_and(|p| p.term.is_some()), "in sight, it stays");
	assert_eq!(transcript(&app), mounted);
}

#[test]
fn sleeping_draft_survives_eviction_and_a_failed_return_is_editable_again() {
	use super::super::composer;
	let Asleep { mut app, pane, client, archive, .. } = asleep();
	app.session.settings.hibernate.wake_on_type = false;
	assert!(composer::insert(&mut app, "résumé"));
	app.session.select_tab(1);
	app.render();
	frame_at(&mut app, 16.66);
	let t = outlast(&mut app, 16.66);
	assert!(app.session.pane(pane).unwrap().term.is_none());
	app.session.select_tab(0);
	app.render();
	frame_at(&mut app, t + 8.33);
	deliver(&mut app);
	assert_eq!(draft(&app, pane), Some("résumé"));
	assert!(composer::insert(&mut app, "!"));
	assert!(composer::key(&mut app, &KeyPress::new(Key::Enter, Modifiers::default())));
	assert!(composer::insert(&mut app, "second"));
	assert!(composer::key(&mut app, &KeyPress::new(Key::Enter, Modifiers::default())));
	assert!(composer::insert(&mut app, "draft"));
	let snapshot = held(&app, pane).snapshot;
	resend(&mut app, &client, pane, &archive, snapshot, Some("offline".into()));
	app.render();
	frame_at(&mut app, t + 16.66);
	assert_eq!(draft(&app, pane), Some("résumé!\nsecond\ndraft"));
	assert!(composer::insert(&mut app, "?"));
	assert_eq!(draft(&app, pane), Some("résumé!\nsecond\ndraft?"));
	assert!(!waking(&app, pane));
}

/// What the window keeps of sleeping pane `pane`.
fn held(app: &Tern, pane: u64) -> &HibernatedMeta {
	let pane = app.session.pane(pane).expect("the pane");
	pane.hibernate_meta.as_ref().expect("it sleeps")
}

/// Its daemon shows sleeping pane `pane` as the window already holds it, as
/// archive `snapshot`.
fn resend(
	app: &mut Tern,
	client: &Client,
	pane: u64,
	archive: &stencil_term::FrozenSurfaceArchive,
	snapshot: u64,
	wake_error: Option<String>,
) {
	let meta = held(app, pane);
	client.replay(wire::Reply::Hibernated {
		pane: crate::session::hosts::native(pane),
		snapshot,
		title: meta.title.clone(),
		cwd: meta.cwd.clone(),
		cols: meta.cols,
		rows: meta.rows,
		omp_session_file: None,
		keep_awake: false,
		header: meta.header.clone(),
		tail_screen: meta.tail_screen.clone(),
		tail_chunks: archive.header.chunks.len() as u32,
		loaded_chunks: meta.loaded.clone(),
		wake_error,
		instance: 1,
		history_lines: 0,
	});
	app.session.poll();
}

/// Back in sight after its eviction, a sleeping pane is rebuilt from what
/// the window kept; its daemon then answers the sync that eviction asked
/// for. The same archive leaves the mounted transcript alone, another one
/// replaces it.
#[test]
fn a_returning_hibernated_pane_is_rebuilt_once_for_the_same_archive() {
	let Asleep { mut app, pane, client, archive, .. } = asleep();
	let transcript = |app: &Tern| {
		app.ui
			.query_all(".sf-main > [data-id]")
			.expect("a valid selector")
	};
	app.session.select_tab(1);
	app.render();
	frame_at(&mut app, 16.66);
	let t = outlast(&mut app, 16.66);
	assert!(app.session.pane(pane).unwrap().term.is_none());
	app.session.select_tab(0);
	app.render();
	frame_at(&mut app, t + 8.33);
	deliver(&mut app);
	let mounted = transcript(&app);
	assert!(!mounted.is_empty(), "back in sight, its transcript is mounted");

	let snapshot = held(&app, pane).snapshot;
	resend(&mut app, &client, pane, &archive, snapshot, None);
	app.render();
	frame_at(&mut app, t + 16.66);
	deliver(&mut app);
	assert_eq!(transcript(&app), mounted, "the same archive keeps its elements");

	resend(&mut app, &client, pane, &archive, snapshot + 1, None);
	app.render();
	frame_at(&mut app, t + 25.0);
	deliver(&mut app);
	let replaced = transcript(&app);
	assert!(!replaced.is_empty(), "the new archive's transcript is mounted");
	assert!(replaced.iter().all(|el| !mounted.contains(el)), "another archive replaces them");
}

/// The replacement's first screen confirms an atomic restart.
pub(in crate::view) fn confirm_restart(app: &mut Tern, client: &Client, id: u64) {
	let restart_id = app.session.pane(id).and_then(|p| p.restart_id).unwrap_or(0);
	client.replay(wire::Reply::Snapshot {
		pane: crate::session::hosts::native(id),
		cols: 80,
		rows: 24,
		exited: None,
		keep_open: false,
		screen: stencil_term::Screen::new(80, 24).save().into(),
		instance: 1,
		restart_id,
	});
	app.session.poll();
}

#[test]
fn failed_atomic_restart_keeps_the_original_mirror_and_its_editable_draft() {
	use super::super::composer;
	let Asleep { mut app, pane, client, .. } = asleep();
	app.session.settings.hibernate.wake_on_type = false;
	assert!(composer::insert(&mut app, "unsaved"));
	app.session.restart(pane);
	client.replay(wire::Reply::Failed {
		pane:       crate::session::hosts::native(pane),
		error:      "cannot start".to_owned(),
		terminal:   false,
		restart_id: app
			.session
			.pane(pane)
			.and_then(|p| p.restart_id)
			.unwrap_or(0),
	});
	app.session.poll();
	assert_eq!(draft(&app, pane), Some("unsaved"));
	assert!(app.session.pane(pane).unwrap().error.is_none());
	assert!(composer::insert(&mut app, "!"));
	assert_eq!(draft(&app, pane), Some("unsaved!"));
}

#[test]
fn failed_wake_recovers_forwarded_paste_and_return_as_editable_text() {
	use super::super::composer;
	let Asleep { mut app, pane, client, .. } = asleep();
	assert!(composer::insert(&mut app, "before "));
	app.paste_into(pane, "paste", Vec::new());
	let term = app.session.pane_mut(pane).unwrap().term.as_mut().unwrap();
	term.write(b"\rnext");
	client.replay(wire::Reply::SleepAnswer {
		id:    0,
		pane:  crate::session::hosts::native(pane),
		error: Some("offline".into()),
		input: false,
	});
	app.session.poll();
	app.render();
	frame_at(&mut app, 16.66);
	assert_eq!(draft(&app, pane), Some("before paste\nnext"));
	assert!(composer::insert(&mut app, "!"));
	assert_eq!(draft(&app, pane), Some("before paste\nnext!"));
	let retries = app
		.session
		.pane(pane)
		.unwrap()
		.wake_input
		.as_ref()
		.unwrap()
		.take();
	assert!(matches!(&retries[..], [crate::session::WakeInput::Draft { text, submit: false, .. }]
		if text == "before paste\nnext!"));
}

#[test]
fn restart_retires_the_frozen_screen_and_input_even_after_switching_tabs() {
	let Asleep { mut app, pane, client, .. } = asleep();
	assert!(super::super::composer::insert(&mut app, "abandoned"));
	app.session.restart(pane);
	confirm_restart(&mut app, &client, pane);
	app.session.select_tab(1);
	app.render();
	frame_at(&mut app, 16.66);
	let p = app.session.pane(pane).unwrap();
	assert!(!p.hibernated && !p.waking && p.hibernate_meta.is_none());
	assert!(p.wake_input.is_none());
	assert!(
		p.term
			.as_ref()
			.is_some_and(|term| term.screen().surfaces().hibernated().is_none())
	);
}

#[test]
fn off_tab_agent_prompt_requests_wake_and_only_the_daemon_confirms_a_pin() {
	let Asleep { mut app, pane, client, .. } = asleep();
	client.replay(wire::Reply::SleepState {
		pane:       crate::session::hosts::native(pane),
		can_sleep:  true,
		keep_awake: false,
	});
	app.session.poll();
	app.session.set_keep_awake(pane, true);
	assert!(!app.session.pane(pane).unwrap().keep_awake);
	client.replay(wire::Reply::SleepState {
		pane:       crate::session::hosts::native(pane),
		can_sleep:  true,
		keep_awake: true,
	});
	app.session.poll();
	assert!(app.session.pane(pane).unwrap().keep_awake);
	app.session.select_tab(1);
	app.render();
	frame_at(&mut app, 16.66);
	outlast(&mut app, 16.66);
	assert!(app.session.pane(pane).unwrap().term.is_none());
	crate::plugins::ops::agents::ask(&mut app, pane, "review", true).unwrap();
	assert!(waking(&app, pane));
	client.replay(wire::Reply::SleepAnswer {
		id:    0,
		pane:  crate::session::hosts::native(pane),
		error: Some("offline".into()),
		input: false,
	});
	app.session.poll();
	let agent = &app.session.pane(pane).unwrap().agent;
	assert_eq!(agent.error.as_deref(), Some("offline"));
	assert!(!agent.pending && !agent.carly_turn && agent.prompt.is_none());
	crate::plugins::ops::agents::submit(&mut app, pane, "try again").unwrap();
	assert!(waking(&app, pane));
	let agent = &app.session.pane(pane).unwrap().agent;
	assert_eq!(agent.prompt.as_deref(), Some("try again"));
	assert!(agent.error.is_none());
}

#[test]
fn sleeping_focus_reports_stay_local() {
	let Asleep { mut app, pane, .. } = asleep();
	let term = app.session.pane_mut(pane).unwrap().term.as_mut().unwrap();
	assert!(!term.focus(false));
	assert!(!term.focus(true));
}

/// A program whose received keys, pastes and surface events are observable.
fn capture_terminal(
	screen: stencil_term::Screen,
) -> (stencil_term::Terminal, flume::Receiver<Vec<u8>>) {
	struct Input(flume::Sender<Vec<u8>>);
	impl stencil_term::Link for Input {
		fn write(&mut self, bytes: &[u8]) {
			self.0.send(bytes.to_vec()).unwrap();
		}

		fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

		fn paste(&mut self, text: &str, _: Vec<(String, Vec<u8>)>) {
			self.write(text.as_bytes());
		}

		fn exit_status(&mut self) -> Option<i32> {
			None
		}

		fn clear(&mut self) {}
	}

	let (tx, rx) = flume::unbounded();
	let mut term = stencil_term::Terminal::remote(screen, Input(tx), &stencil_term::Inbox::new());
	term.respond(|_| {});
	rx.drain().for_each(drop);
	(term, rx)
}

/// Send pressed while the link to a remote chat is lost reaches the agent
/// once, when the link is back; a confirmation pressed meanwhile never does.
#[test]
fn send_pressed_while_the_link_is_lost_goes_once_when_it_is_back() {
	use std::sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	};

	/// A link that is lost while its flag is set.
	struct Lossy(flume::Sender<Vec<u8>>, Arc<AtomicBool>);
	impl stencil_term::Link for Lossy {
		fn write(&mut self, bytes: &[u8]) {
			self.0.send(bytes.to_vec()).unwrap();
		}

		fn holds_input(&self) -> bool {
			self.1.load(Ordering::Relaxed)
		}

		fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

		fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {}

		fn exit_status(&mut self) -> Option<i32> {
			None
		}

		fn clear(&mut self) {}
	}

	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	let pane = app.session.focus_id().unwrap();
	let mut screen = chat_screen(1);
	let frame = serde_json::json!({"sf": "s1", "s": 2, "ops": [
		["set", "ed", {"text": "hello"}],
		["add", "send", "composer", null, {"id": "send", "k": "kbd", "p": {
			"role": "omp.composer.send", "keys": ["enter"], "actions": {"click": "send"},
		}}],
		["add", "allow", "dock", null, {"id": "allow", "k": "button", "p": {
			"role": "test.allow", "text": "Allow", "actions": {"click": "allow"},
		}}],
	]});
	screen.feed(format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
	let (tx, rx) = flume::unbounded();
	let lost = Arc::new(AtomicBool::new(false));
	app.session.pane_mut(pane).unwrap().term = Some(stencil_term::Terminal::remote(
		screen,
		Lossy(tx, Arc::clone(&lost)),
		&stencil_term::Inbox::new(),
	));
	app.render();
	frame_at(&mut app, 0.0);
	deliver(&mut app);
	let actions = || {
		let bytes: Vec<u8> = rx.drain().flatten().collect();
		captured_events(&bytes)
			.into_iter()
			.filter(|event| event["ev"] == "action")
			.map(|event| event["id"].as_str().unwrap().to_owned())
			.collect::<Vec<_>>()
	};
	assert!(actions().is_empty());

	lost.store(true, Ordering::Relaxed);
	let mut t = 100.0;
	for role in ["omp.composer.send", "test.allow", "omp.composer.send"] {
		let node = app.ui.query_all(&format!("[data-role='{role}']")).unwrap()[0];
		assert!(app.ui.click(node));
		app.stage.reclaim_terms(&mut app.session);
		deliver(&mut app);
		app.render();
		frame_at(&mut app, t);
		t += 100.0;
	}
	assert!(actions().is_empty(), "nothing goes while the link is lost");

	lost.store(false, Ordering::Relaxed);
	for _ in 0..2 {
		app.render();
		frame_at(&mut app, t);
		t += 100.0;
	}
	assert_eq!(actions(), ["send"]);
}

fn captured_events(bytes: &[u8]) -> Vec<serde_json::Value> {
	std::str::from_utf8(bytes)
		.unwrap()
		.split("\x1b_tsp;e;")
		.skip(1)
		.map(|s| serde_json::from_str(s.split_once("\x1b\\").unwrap().0).unwrap())
		.collect()
}

#[test]
fn a_failed_plugin_restart_does_not_leave_an_interactive_looking_mirror() {
	let Asleep { mut app, other, client, .. } = asleep();
	let block = app.session.pane_mut(other).unwrap();
	block.plugin = Some(crate::session::PluginPane {
		kind:       String::from("hello.counter"),
		args:       Vec::new(),
		title:      String::from("Counter"),
		icon:       String::from("puzzle"),
		fullscreen: false,
	});
	let (term, _rx) = capture_terminal(stencil_term::Screen::new(80, 24));
	block.term = Some(term);
	app.session.restart(other);
	client.replay(wire::Reply::Failed {
		pane:       crate::session::hosts::native(other),
		error:      String::from("plugin unavailable"),
		terminal:   true,
		restart_id: app
			.session
			.pane(other)
			.and_then(|p| p.restart_id)
			.unwrap_or(0),
	});
	app.session.poll();
	let block = app.session.pane(other).unwrap();
	assert!(block.term.is_none() && block.ended.is_none());
	assert_eq!(block.error.as_deref(), Some("plugin unavailable"));
}

/// The replacement announces its actual session independently of its composer
/// id.
fn replacement_chat(file: &str) -> stencil_term::Screen {
	let mut screen = stencil_term::Screen::with_config(80, 24, stencil_term::Config {
		surfaces: true,
		..stencil_term::Config::default()
	});
	open_replacement_chat(&mut screen, file);
	screen
}

fn open_replacement_chat(screen: &mut stencil_term::Screen, file: &str) {
	use stencil_encoding::base64::{Engine as _, STANDARD};
	screen.feed(
		format!("\x1b]1337;SetUserVar=omp_session_file={}\x07", STANDARD.encode(file.as_bytes()))
			.as_bytes(),
	);
	screen.feed(b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"omp\",\"features\":[\"edit\",\"send\"]}\x1b\\");
	screen.feed(&chat_surface(1));
	screen.feed(
		b"\x1b_tsp;f;{\"sf\":\"s1\",\"s\":2,\"ops\":[[\"set\",\"ed\",{\"sendable\":true}]]}\x1b\\",
	);
}

/// Makes sleeping pane `pane` an omp chat resuming `original.jsonl`, whose
/// path it returns.
fn omp_chat(app: &mut Tern, pane: u64) -> String {
	let file = std::env::temp_dir()
		.join("original.jsonl")
		.to_string_lossy()
		.into_owned();
	let owner = app.session.pane_mut(pane).unwrap();
	owner.agent.command = Some(format!("omp --resume {file}"));
	owner.hibernate_meta.as_mut().unwrap().omp_session_file = Some(file.clone());
	file
}

#[test]
fn restart_drafts_are_never_delivered_to_an_unrelated_chat() {
	use super::super::{composer, draft as editor};
	for shell in [true, false] {
		let Asleep { mut app, pane, client, .. } = asleep();
		omp_chat(&mut app, pane);
		if shell {
			// The chat was entered as a command, not an agent block.
			app.session.pane_mut(pane).unwrap().agent.command = None;
		}
		app.session.restart(pane);
		assert!(composer::insert(&mut app, "private prompt"));
		assert!(composer::key(&mut app, &KeyPress::new(Key::Enter, Modifiers::default())));
		confirm_restart(&mut app, &client, pane);
		if shell {
			assert_eq!(app.session.pane(pane).unwrap().unsent.as_deref(), Some("private prompt"));
		}
		let other = std::env::temp_dir().join("unrelated.jsonl");
		let (term, rx) = capture_terminal(replacement_chat(&other.to_string_lossy()));
		app.session.pane_mut(pane).unwrap().install_mirror(term);
		app.session.poll();
		app.render();
		frame_at(&mut app, 16.66);
		deliver(&mut app);
		assert_eq!(editor::state(&mut app)["text"], "private prompt");
		assert!(editor::close(&mut app));
		assert!(editor::open(&mut app, pane));
		assert_eq!(editor::state(&mut app)["text"], "private prompt");
		assert!(editor::close(&mut app));
		let bytes: Vec<u8> = rx.drain().flatten().collect();
		assert!(
			!captured_events(&bytes)
				.iter()
				.any(|e| e["ev"] == "edit" || e["ev"] == "send")
		);
		assert!(!String::from_utf8_lossy(&bytes).contains("private prompt"));
	}
}

#[test]
fn failed_agent_startup_releases_the_terminal_and_recovers_held_typing() {
	use super::super::composer;
	let Asleep { mut app, pane, client, .. } = asleep();
	omp_chat(&mut app, pane);
	app.session.restart(pane);
	assert!(composer::insert(&mut app, "waiting"));
	confirm_restart(&mut app, &client, pane);
	let term = app.session.pane_mut(pane).unwrap().term.as_mut().unwrap();
	term.write(b" for startup");
	// A shell reporting its prompt again is definitive; a diagnostic alone
	// isn't.
	term
		.screen_mut()
		.feed(b"startup failed\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
	app.session.poll();
	let p = app.session.pane(pane).unwrap();
	assert!(!p.term.as_ref().unwrap().deferring_input());
	assert_eq!(p.unsent.as_deref(), Some("waiting for startup"));
}

#[test]
fn terminal_only_startup_recovers_input_at_the_deadline() {
	use super::super::composer;
	let Asleep { mut app, pane, client, .. } = asleep();
	omp_chat(&mut app, pane);
	app.session.restart(pane);
	assert!(composer::insert(&mut app, "waiting"));
	confirm_restart(&mut app, &client, pane);
	let p = app.session.pane_mut(pane).unwrap();
	let term = p.term.as_mut().unwrap();
	term.write(b" for startup");
	term.screen_mut().feed(b"\x1b[?2026hterminal\x1b[?2026l");
	app.session.poll();
	let p = app.session.pane_mut(pane).unwrap();
	p.watch_startup(1_000.0);
	assert!(!p.expire_startup(999.0));
	assert!(p.term.as_ref().unwrap().deferring_input());
	assert!(p.expire_startup(1_000.0));
	assert!(!p.term.as_ref().unwrap().deferring_input());
	assert_eq!(p.unsent.as_deref(), Some("waiting for startup"));
}

#[test]
fn a_startup_deadline_that_passes_during_a_failed_restart_is_armed_again() {
	use super::super::composer;
	let Asleep { mut app, pane, client, .. } = asleep();
	omp_chat(&mut app, pane);
	app.session.restart(pane);
	assert!(composer::insert(&mut app, "waiting"));
	confirm_restart(&mut app, &client, pane);
	let p = app.session.pane_mut(pane).unwrap();
	p.term.as_mut().unwrap().screen_mut().feed(b"terminal");
	app.session.poll();
	assert!(app.session.pane_mut(pane).unwrap().watch_startup(1_000.0));

	// The deadline passes while a second restart is pending, then that
	// restart fails: the surviving program gets a fresh wait, not none.
	app.session.restart(pane);
	assert!(!app.session.pane_mut(pane).unwrap().expire_startup(1_000.0));
	client.replay(wire::Reply::Failed {
		pane:       crate::session::hosts::native(pane),
		error:      "cannot start".to_owned(),
		terminal:   false,
		restart_id: app
			.session
			.pane(pane)
			.and_then(|p| p.restart_id)
			.unwrap_or(0),
	});
	app.session.poll();
	let p = app.session.pane_mut(pane).unwrap();
	assert!(p.watch_startup(2_000.0));
	assert!(p.expire_startup(2_000.0));
	assert_eq!(p.unsent.as_deref(), Some("waiting"));
}

#[test]
fn launcher_banner_before_the_same_chat_keeps_the_prompt_and_later_input_in_order() {
	use super::super::composer;
	let Asleep { mut app, pane, client, .. } = asleep();
	let original = omp_chat(&mut app, pane);
	app.session.restart(pane);
	assert!(composer::insert(&mut app, "first message"));
	assert!(composer::key(&mut app, &KeyPress::new(Key::Enter, Modifiers::default())));
	confirm_restart(&mut app, &client, pane);

	let screen = stencil_term::Screen::with_config(80, 24, stencil_term::Config {
		surfaces: true,
		..stencil_term::Config::default()
	});
	let (mut term, rx) = capture_terminal(screen);
	term
		.screen_mut()
		.feed(b"Launcher: checking for updates...\r\n");
	app.session.pane_mut(pane).unwrap().install_mirror(term);
	app.session.poll();
	let p = app.session.pane_mut(pane).unwrap();
	assert!(p.unsent.is_none());
	p.term.as_mut().unwrap().write(b"second-");
	app.session.paste_into(pane, "message", Vec::new());
	let before: Vec<u8> = rx.drain().flatten().collect();
	assert!(!String::from_utf8_lossy(&before).contains("message"));

	let term = app.session.pane_mut(pane).unwrap().term.as_mut().unwrap();
	open_replacement_chat(term.screen_mut(), &original);
	app.session.poll();
	let bytes: Vec<u8> = rx.drain().flatten().collect();
	let events = captured_events(&bytes);
	let messages: Vec<_> = events
		.iter()
		.filter(|e| e["ev"] == "send")
		.map(|e| e["text"].as_str().unwrap())
		.collect();
	assert_eq!(messages, ["first message"]);
	let received = std::str::from_utf8(&bytes).unwrap();
	assert!(received.rfind("first message").unwrap() < received.find("second-message").unwrap());
}

#[test]
fn restart_preserves_typing_after_the_request_but_retires_previous_submissions() {
	use super::super::composer;
	let Asleep { mut app, pane, client, .. } = asleep();
	let original = omp_chat(&mut app, pane);
	let enter = KeyPress::new(Key::Enter, Modifiers::default());
	assert!(composer::insert(&mut app, "old prompt"));
	assert!(composer::key(&mut app, &enter));
	app.session.restart(pane);
	assert!(composer::insert(&mut app, "new prompt"));
	assert!(composer::key(&mut app, &enter));
	assert!(composer::insert(&mut app, "unfinished"));
	confirm_restart(&mut app, &client, pane);

	// The daemon announces a blank terminal before the agent opens its
	// composer. Typing and paste in this gap must follow the previous draft.
	app.session
		.pane_mut(pane)
		.unwrap()
		.term
		.as_mut()
		.unwrap()
		.write(b"later-");
	app.session.paste_into(pane, "paste", Vec::new());
	let (term, rx) = capture_terminal(replacement_chat(&original));
	app.session.pane_mut(pane).unwrap().install_mirror(term);
	app.session.poll();
	let bytes: Vec<u8> = rx.drain().flatten().collect();
	let events = captured_events(&bytes);
	let prompts: Vec<_> = events
		.iter()
		.filter(|e| e["ev"] == "send")
		.map(|e| e["text"].as_str().unwrap())
		.collect();
	assert_eq!(prompts, ["new prompt"]);
	let draft = events.iter().rev().find(|e| e["ev"] == "edit").unwrap();
	assert_eq!(draft["text"], "unfinished");
	let received = std::str::from_utf8(&bytes).unwrap();
	assert!(received.find("unfinished").unwrap() < received.find("later-paste").unwrap());
}

/// A woken chat reaches the window as a checkpoint, after the output in
/// which it reported its session: the draft typed asleep still goes to it,
/// never to the draft editor as if another chat had taken the pane.
#[test]
fn wake_sends_the_draft_to_its_chat_restored_from_a_checkpoint() {
	use super::super::composer;
	let Asleep { mut app, pane, .. } = asleep();
	let file = omp_chat(&mut app, pane);
	assert!(composer::insert(&mut app, "hello"));
	let config = stencil_term::Config { surfaces: true, ..stencil_term::Config::default() };
	let checkpoint = replacement_chat(&file).save_live();
	let restored = stencil_term::Screen::restore(&checkpoint, config).expect("restores");
	let (term, rx) = capture_terminal(restored);
	let p = app.session.pane_mut(pane).unwrap();
	p.waking = false;
	p.hibernated = false;
	p.hibernate_meta = None;
	p.install_mirror(term);
	app.session.poll();
	let bytes: Vec<u8> = rx.drain().flatten().collect();
	let edits: Vec<_> = captured_events(&bytes)
		.into_iter()
		.filter(|e| e["ev"] == "edit")
		.map(|e| e["text"].clone())
		.collect();
	assert_eq!(edits, ["hello"]);
	assert!(app.session.pane(pane).unwrap().unsent.is_none());
}

#[test]
fn wake_replays_each_return_and_the_remaining_draft_off_tab_once_ready() {
	use super::super::composer;
	let Asleep { mut app, pane, .. } = asleep();
	for prompt in ["first", "second"] {
		assert!(composer::insert(&mut app, prompt));
		assert!(composer::key(&mut app, &KeyPress::new(Key::Enter, Modifiers::default())));
	}
	assert!(composer::insert(&mut app, "third"));
	app.session.select_tab(1);
	app.render();
	frame_at(&mut app, 16.66);
	let mut screen = stencil_term::Screen::with_config(80, 24, stencil_term::Config {
		surfaces: true,
		..stencil_term::Config::default()
	});
	screen.feed(b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"omp\",\"features\":[\"edit\",\"send\"]}\x1b\\");
	let chat = String::from_utf8(chat_surface(1))
		.unwrap()
		.replace("\"ed\"", "\"renamed\"");
	screen.feed(chat.as_bytes());
	screen.feed(b"\x1b_tsp;f;{\"sf\":\"s1\",\"s\":2,\"ops\":[[\"set\",\"renamed\",{\"text\":\"saved\",\"sendable\":false}]]}\x1b\\");
	let (term, rx) = capture_terminal(screen);
	let p = app.session.pane_mut(pane).unwrap();
	p.waking = false;
	p.hibernated = false;
	p.hibernate_meta = None;
	p.install_mirror(term);
	app.session.poll();
	// A paste ordinarily releases held grid keys. While the program starts
	// both must instead follow the draft, even if the tab is hidden.
	app.session
		.pane_mut(pane)
		.unwrap()
		.term
		.as_mut()
		.unwrap()
		.write(b"typed-before-");
	app.paste_into(pane, "pasted-", Vec::new());
	app.session
		.pane_mut(pane)
		.unwrap()
		.term
		.as_mut()
		.unwrap()
		.write(b"typed-after");
	// Hiding a pane acknowledges its frames, but never submits the prompt.
	let before: Vec<u8> = rx.drain().flatten().collect();
	assert!(!before.contains(&b'\r'));
	assert!(!String::from_utf8_lossy(&before).contains("typed-"));
	assert!(!String::from_utf8_lossy(&before).contains("pasted-"));
	assert!(
		!captured_events(&before)
			.iter()
			.any(|e| e["ev"] == "edit" || e["ev"] == "send")
	);
	// Authentication can appear after the first frame. A docked sign-in
	// dialog owns input even before it focuses a text field.
	let term = app.session.pane_mut(pane).unwrap().term.as_mut().unwrap();
	term.screen_mut().feed(b"\x1b_tsp;f;{\"sf\":\"s1\",\"s\":3,\"ops\":[[\"add\",\"auth\",\"dock\",null,{\"id\":\"auth\",\"k\":\"col\",\"p\":{\"role\":\"omp.dock.dialog\"}}]]}\x1b\\");
	app.session.poll();
	let term = app.session.pane_mut(pane).unwrap().term.as_mut().unwrap();
	term.write(b"choice");
	app.paste_into(pane, "response", Vec::new());
	let login: Vec<u8> = rx.drain().flatten().collect();
	assert!(
		std::str::from_utf8(&login)
			.unwrap()
			.contains("choiceresponse")
	);
	assert!(
		!captured_events(&login)
			.iter()
			.any(|e| e["ev"] == "edit" || e["ev"] == "send")
	);
	// A terminal-based login closes the surface and runs a foreground
	// command. None of the command's input belongs in the pending draft.
	let term = app.session.pane_mut(pane).unwrap().term.as_mut().unwrap();
	term
		.screen_mut()
		.feed(b"\x1b_tsp;x;{\"id\":\"s1\",\"keep\":false}\x1b\\");
	app.session.poll();
	let term = app.session.pane_mut(pane).unwrap().term.as_mut().unwrap();
	assert!(term.screen().surfaces().live().is_none());
	term.write(b"terminal-");
	app.paste_into(pane, "login", Vec::new());
	let login: Vec<u8> = rx.drain().flatten().collect();
	assert!(
		std::str::from_utf8(&login)
			.unwrap()
			.contains("terminal-login")
	);
	assert!(
		!captured_events(&login)
			.iter()
			.any(|e| e["ev"] == "edit" || e["ev"] == "send")
	);

	let term = app.session.pane_mut(pane).unwrap().term.as_mut().unwrap();
	let screen = term.screen_mut();
	screen.feed(b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"omp\",\"features\":[\"edit\",\"send\"]}\x1b\\");
	screen.feed(chat.as_bytes());
	screen.feed(b"\x1b_tsp;f;{\"sf\":\"s1\",\"s\":2,\"ops\":[[\"set\",\"renamed\",{\"text\":\"saved\",\"sendable\":true}]]}\x1b\\");
	app.session.poll();
	app.session.poll();
	let bytes: Vec<u8> = rx.drain().flatten().collect();
	let events = captured_events(&bytes);
	let edits: Vec<_> = events
		.iter()
		.filter(|e| e["ev"] == "edit" || e["ev"] == "send")
		.collect();
	let messages: Vec<_> = edits
		.iter()
		.map(|e| (e["ev"].as_str().unwrap(), e["text"].as_str().unwrap()))
		.collect();
	assert_eq!(messages, [
		("edit", "first"),
		("send", "first"),
		("edit", "second"),
		("send", "second"),
		("edit", "third"),
	]);
	assert!(edits.iter().all(|e| e["id"] == "renamed"));
	assert_eq!(edits[0]["len"], 5, "replace the program's restored draft");
	assert_eq!(edits[2]["len"], 0);
	assert_eq!(edits[4]["len"], 0, "after Return the previous draft has gone");
	let received = std::str::from_utf8(&bytes).unwrap();
	assert!(
		!received.contains("choice")
			&& !received.contains("response")
			&& !received.contains("terminal-login")
	);
	assert!(
		received.find("third").unwrap() < received.find("typed-before-pasted-typed-after").unwrap()
	);
}

/// Paging through a sleeping pane reads what it shows, never waking it.
#[test]
fn scrolling_a_hibernated_pane_never_wakes_it() {
	let Asleep { mut app, pane, .. } = asleep();
	for mods in [Modifiers::default(), Modifiers { shift: true, ..Modifiers::default() }] {
		app.ui.handle_input(InputEvent::KeyDown {
			key: Key::PageUp,
			mods,
			repeat: false,
			physical: Default::default(),
		});
		app.drain_deferred();
		deliver(&mut app);
		frame_at(&mut app, 16.66);
	}
	let p = app.session.pane(pane).expect("the pane");
	assert!(p.hibernated && !p.waking, "scrolling does not wake it");
	assert!(!p.wake_input.as_ref().is_some_and(|q| q.pending()), "nothing waits for a wake");
}

/// A window with the native canvas Lua `code` opens (run as Carly), drawn,
/// and that canvas's pane.
#[cfg(desktop)]
fn canvas(code: &str) -> (Tern, u64) {
	use tern_plugins::catalog::CANVAS;

	use crate::view::carly::{lua, tools::Outcome};

	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	let call = tern_carly::Call {
		id:     String::from("canvas"),
		name:   String::from("lua"),
		origin: tern_carly::Origin::User,
		args:   serde_json::json!({ "code": code }),
	};
	let mut outcome = lua::run(&mut app, &call);
	// A hang guard: a loaded run can take seconds.
	let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
	loop {
		assert!(std::time::Instant::now() < deadline, "canvas Lua call settles");
		match outcome {
			Outcome::Now(answer) => {
				assert!(!answer.error, "{}", answer.text);
				break;
			},
			Outcome::Wait(mut pending) => {
				app.poll();
				if let Some(answer) = pending.step(&mut app, std::time::Instant::now()) {
					assert!(!answer.error, "{}", answer.text);
					break;
				}
				outcome = Outcome::Wait(pending);
				std::thread::sleep(std::time::Duration::from_millis(1));
			},
		}
	}
	let pane = app
		.session
		.panes
		.iter()
		.find(|p| p.plugin.as_ref().is_some_and(|p| p.kind == CANVAS))
		.expect("Lua opened a native canvas")
		.id;
	// The call answers once the canvas is queued; its worker draws it after.
	let drawn = |app: &Tern| {
		let term = app.session.pane(pane).and_then(|p| p.term.as_ref());
		term.is_some_and(|term| {
			term.screen().surfaces().iter().any(|sf| {
				sf.role() == Some("plugin.tern.canvas")
					&& sf
						.doc()
						.get("main")
						.is_some_and(|main| main.children().len() > 1)
			})
		})
	};
	while !drawn(&app) {
		assert!(std::time::Instant::now() < deadline, "the canvas is drawn");
		app.poll();
		std::thread::sleep(std::time::Duration::from_millis(1));
	}
	app.render();
	app.ui.update(0.0);
	fit(&mut app);
	app.ui.update(1000.0);
	deliver(&mut app);
	(app, pane)
}

#[cfg(desktop)]
#[test]
fn canvas_actions_are_delivered_without_a_layout_pass() {
	let (mut app, pane) = canvas(
		r#"
			return cx.canvas:open {
				title = "CI", about = "Retry checks CI status.",
				view = tern.ui.node("badge", {text = "Retry", actions = {click = "retry"}}),
			}
		"#,
	);
	assert_eq!(
		crate::plugins::cx::canvas::metadata(&app.session, pane)
			.expect("native replica has metadata")
			.owner,
		"carly",
	);
	let badge = app
		.ui
		.query_all("[data-surface='plugin.tern.canvas'] .sf-badge")
		.unwrap()[0];
	let r = app.ui.rect(badge).raw();
	let c = r.center();
	let (button, pointer, mods) = (PointerButton::Primary, Pointer::MOUSE, Modifiers::default());
	app.ui
		.handle_input(InputEvent::PointerMove { x: c.x, y: c.y, pointer, mods });
	app.drain_deferred();
	app.ui.dispatch_pending();
	stencil_window::Doc::tick(&mut app, 1000.0);
	app.ui.update(1000.0);
	stencil_window::Doc::fit(&mut app, 1000.0);
	app.ui.update(1000.0);
	app.ui.handle_input(InputEvent::PointerDown {
		x: c.x,
		y: c.y,
		button,
		clicks: 1,
		pointer,
		mods,
	});
	app.drain_deferred();
	app.ui.dispatch_pending();
	app.ui
		.handle_input(InputEvent::PointerUp { x: c.x, y: c.y, button, pointer, mods });
	app.drain_deferred();
	deliver(&mut app);
	// Only the input-frame update follows: no later tick or terminal wake.
	stencil_window::update(&mut app, 1000.0);
	let action = app
		.carly
		.last
		.as_ref()
		.expect("the Action fallback was queued");
	assert!(action.text.contains("[canvas action]"));
	assert!(action.text.contains("Retry checks CI status."));
}

/// A canvas opened as a glimpse takes the keys, and Esc closes it, as its
/// footer says and as it closes a file glimpse.
#[cfg(desktop)]
#[test]
fn escape_closes_a_canvas_glimpse() {
	let (mut app, pane) = canvas(
		r#"
			return cx.canvas:open {
				title = "Test", how = "glimpse",
				view = tern.ui.node("badge", {text = "Retry"}),
			}
		"#,
	);
	app.render();
	deliver(&mut app);
	assert_eq!(app.session.glimpse().map(|g| g.pane), Some(pane), "the canvas is a glimpse");
	assert_eq!(app.session.focus_id(), Some(pane), "the glimpse has the keys");
	let owner = app.session.glimpse().expect("glimpse").owner;
	let Tern { ui, stage, .. } = &mut app;
	assert!(stage.grid(ui, pane).is_some_and(|g| g.focused(ui)), "its grid reads the keys");
	assert!(
		stage.grid(ui, owner).is_some_and(|g| !g.focused(ui)),
		"the pane behind reads none, so Esc cannot reach its program"
	);
	app.ui.handle_input(InputEvent::KeyDown {
		key:      Key::Escape,
		mods:     Modifiers::default(),
		repeat:   false,
		physical: Default::default(),
	});
	app.drain_deferred();
	deliver(&mut app);
	assert!(app.session.glimpse().is_none(), "Esc closed the glimpse");
	assert_eq!(app.session.focus_id(), Some(owner), "the keys went back to the pane behind");
}

#[test]
fn a_sync_leaves_the_keys_in_an_open_popover() {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	let pane = app.session.focus_id().expect("the first tab's pane");
	let Tern { ui, stage, .. } = &mut app;
	assert!(stage.grid(ui, pane).is_some_and(|g| g.focused(ui)), "the grid takes the keys");

	// A select's options open under `<body>`, outside every pane; a sync
	// (pane output re-renders the stage) must not take the keys back,
	// which would close them.
	let body = app.ui.body();
	let select = Select::<u8>::default()
		.option(0, "Code")
		.option(1, "Markdown")
		.value(0)
		.mount_in(&mut app.ui, body);
	app.ui.focus(select.root());
	select.open(&mut app.ui);
	deliver(&mut app);
	app.render();
	deliver(&mut app);
	assert!(select.is_open(&app.ui), "the options stay open");
}

#[test]
fn a_crashed_pane_gives_its_runner_the_keys() {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	let pane = app.session.focus_id().expect("the first tab's pane");
	crash_pane(&mut app, pane, "test drawing failure").expect("the pane crashes");
	let runner = app.ui.query_all(".sf-dino").expect("parses")[0];
	// Pane output re-renders the stage: the keys stay with the runner
	// rather than going back to the covered grid.
	app.render();
	deliver(&mut app);
	assert_eq!(app.ui.focused(), Some(runner), "the runner has the keys");
	app.ui.handle_input(InputEvent::KeyDown {
		key:      Key::Space,
		mods:     Modifiers::default(),
		repeat:   false,
		physical: Default::default(),
	});
	app.drain_deferred();
	app.ui.dispatch_pending();
	let Tern { ui, stage, .. } = &mut app;
	let cover = stage.panes.iter_mut().find_map(|v| v.crash.as_mut());
	let now = ui.now;
	assert!(cover.expect("the cover").view.tick(ui, now).is_some(), "Space starts the run");
}

#[test]
fn a_render_while_new_tab_is_pressed_keeps_the_new_tab() {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	app.ui.update(0.0);
	deliver(&mut app);
	let add = app.ui.query_all(".tb-add").expect("parses")[0];
	let r = app.ui.rect(add).raw();
	let c = r.center();
	let (button, pointer, mods) = (PointerButton::Primary, Pointer::MOUSE, Modifiers::default());

	// The press focuses ＋; pane output re-renders before the release (a
	// wake: no frame delivers its events), handing the keys back to the
	// first tab's grid; the click then opens a tab whose grid takes them.
	let press = InputEvent::PointerDown { x: c.x, y: c.y, button, clicks: 1, pointer, mods };
	app.ui.handle_input(press);
	app.drain_deferred();
	deliver(&mut app);
	app.render();
	app.ui
		.handle_input(InputEvent::PointerUp { x: c.x, y: c.y, button, pointer, mods });
	app.drain_deferred();
	deliver(&mut app);
	assert_eq!(app.session.nav.active, 1, "the new tab shows");
	let pane = app.session.focus_id().expect("the new tab's pane");
	let Tern { ui, stage, .. } = &mut app;
	assert!(stage.grid(ui, pane).is_some_and(|g| g.focused(ui)), "its grid has the keys");
	// The first tab's stale Focus took nothing back: no refocus queued the
	// next one, the two tabs trading focus every frame.
	assert!(!app.ui.dispatch_pending(), "focus settled");
}

#[test]
fn shrinking_grid_resizes_once_when_the_split_lands() {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	frame_at(&mut app, 0.0);
	frame_at(&mut app, 1000.0);
	let id = app.session.focus_id().unwrap();
	let cols = |app: &Tern| {
		app.session
			.pane(id)
			.unwrap()
			.term
			.as_ref()
			.unwrap()
			.screen()
			.cols()
	};
	let initial = cols(&app);
	app.session.split(crate::layout::Axis::Row);
	app.render();
	let mut widths = vec![initial];
	for n in 1..=90 {
		frame_at(&mut app, 1000.0 + f64::from(n) * 16.7);
		let width = cols(&app);
		if widths.last() != Some(&width) {
			widths.push(width);
		}
	}
	assert!(cols(&app) < initial);
	assert_eq!(widths, [initial, cols(&app)]);
}

/// Moving the keys from one chat to another opens the new one's composer at
/// once and folds the old one's in the next frame: no frame restyles both. Back
/// before that frame, the first never folds.
#[test]
fn a_focus_move_folds_the_old_composer_a_frame_after_the_new_one_opens() {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.ui.set_viewport(1400.0, 800.0, 1.0);
	let old = app.session.focus_id().unwrap();
	app.session.split(crate::layout::Axis::Row);
	let new = app.session.focus_id().unwrap();
	for id in [old, new] {
		app.session.pane_mut(id).unwrap().term = Some(super::super::surface::omp_chat(
			serde_json::json!({}),
			crate::session::tests::Played,
		));
	}
	let dock = |app: &Tern, id: u64, class: &str| {
		let root = app.stage.pane(id).expect("mounted").root;
		let docks = app.ui.query_all(".sf-dock").expect("a valid selector");
		docks
			.into_iter()
			.filter(|&d| app.ui.ancestors(d).any(|a| a == root))
			.any(|d| app.ui.has_class(d, class))
	};
	let folded = |app: &Tern| [old, new].map(|id| dock(app, id, "sf-folded"));
	app.session.focus(old);
	app.render();
	let mut t = 0.0;
	for _ in 0..60 {
		frame_at(&mut app, t);
		t += 16.7;
	}
	assert_eq!(folded(&app), [false, true], "only the chat without the keys is folded");

	app.session.focus(new);
	app.render();
	frame_at(&mut app, t);
	assert_eq!(folded(&app), [false, false], "the new one opens first");
	assert!(dock(&app, old, "sf-unfocused"), "the old one has lost the keys all the same");
	frame_at(&mut app, t + 8.3);
	assert_eq!(folded(&app), [true, false], "the old one folds in the next frame");

	t += 1000.0;
	frame_at(&mut app, t);
	app.session.focus(old);
	app.render();
	app.session.focus(new);
	app.render();
	for n in 0..4 {
		frame_at(&mut app, t + f64::from(n) * 8.3);
		assert_eq!(folded(&app), [true, false], "a move and back changes neither");
	}
}

/// Of two stacked panes only the lower one reaches the stage's foot
/// (`.foot`): the dock layout runs that pane's wash on down under the dock,
/// which a pane ending at a divider would paint over the pane below it.
#[test]
fn only_a_pane_at_the_stages_foot_is_marked_so() {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	app.session.split(crate::layout::Axis::Column);
	app.render();
	app.ui.update(0.0);
	let mut panes = app
		.ui
		.query_all(".tn-stage > .tn-pane:not(.off)")
		.expect("parses");
	panes.sort_by(|&a, &b| app.ui.rect(a).raw().y.total_cmp(&app.ui.rect(b).raw().y));
	let at_foot: Vec<bool> = panes
		.iter()
		.map(|&pane| app.ui.has_class(pane, "foot"))
		.collect();
	assert_eq!(at_foot, [false, true]);
}

#[test]
fn failed_wake_recovery_does_not_duplicate_unsubmitted_draft_across_action() {
	use super::super::composer;
	let Asleep { mut app, pane, client, .. } = asleep();
	assert!(composer::insert(&mut app, "a"));
	app.session
		.pane_mut(pane)
		.unwrap()
		.wake_queue()
		.push(crate::session::WakeInput::Action(serde_json::json!({"ev": "action", "id": "btn"})));
	assert!(composer::insert(&mut app, "b"));
	client.replay(wire::Reply::SleepAnswer {
		id:    0,
		pane:  crate::session::hosts::native(pane),
		error: Some("offline".into()),
		input: false,
	});
	app.session.poll();
	app.render();
	frame_at(&mut app, 16.66);
	assert_eq!(draft(&app, pane), Some("ab"));
}

#[test]
fn expanded_draft_is_preserved_when_sleeping_pane_tab_hides() {
	use super::super::{composer, draft as draft_editor};
	let Asleep { mut app, pane, .. } = asleep();
	app.session.settings.hibernate.wake_on_type = false;
	assert!(composer::insert(&mut app, "hello"));
	assert!(draft_editor::open(&mut app, pane));
	// Switch to a new tab so `pane` leaves the stage and, later, is evicted.
	app.session.new_tab();
	app.render();
	frame_at(&mut app, 16.66);
	assert!(!draft_editor::is_open(&app));
	let t = outlast(&mut app, 16.66);
	assert!(app.session.pane(pane).unwrap().term.is_none());
	// Return to the sleeping pane's tab: its draft must still be intact.
	app.session.focus(pane);
	app.render();
	frame_at(&mut app, t + 8.33);
	assert_eq!(draft(&app, pane), Some("hello"));
}

#[test]
fn moving_a_sleeping_panes_session_wakes_it_with_a_queued_move() {
	let dir = tempfile::tempdir().expect("temp dir");
	let target = dir.path().to_path_buf();
	let Asleep { mut app, pane, .. } = asleep();
	app.session.pane_mut(pane).unwrap().dir.path = target.clone();
	super::super::picker::open_browse(&mut app, super::super::picker::Browse::MoveSession);
	super::super::picker::choose_selected(&mut app, false);
	assert!(waking(&app, pane), "picking a folder wakes the sleeping pane");
	let queued = app.session.pane_mut(pane).unwrap().wake_queue().take();
	assert_eq!(queued.len(), 1);
	match &queued[0] {
		crate::session::WakeInput::Move(dir) => {
			assert_eq!(dir, target.to_string_lossy().as_ref());
		},
		_ => panic!("expected queued session move"),
	}
}

#[test]
fn sleeping_session_move_waits_for_ready_composer_and_targets_the_woken_composer() {
	use stencil_encoding::base64::{Engine as _, STANDARD};

	let dir = tempfile::tempdir().expect("temp dir");
	let target = dir.path().to_path_buf();
	let Asleep { mut app, pane, .. } = asleep();
	let session_var =
		format!("\x1b]1337;SetUserVar=tern_acp_session={}\x07", STANDARD.encode(b"claude:s1"));
	{
		let p = app.session.pane_mut(pane).unwrap();
		p.dir.path = target.clone();
		p.term
			.as_mut()
			.unwrap()
			.screen_mut()
			.feed(session_var.as_bytes());
	}

	super::super::picker::open_browse(&mut app, super::super::picker::Browse::MoveSession);
	super::super::picker::choose_selected(&mut app, false);
	assert!(waking(&app, pane));

	let mut screen = stencil_term::Screen::with_config(80, 24, stencil_term::Config {
		surfaces: true,
		..stencil_term::Config::default()
	});
	// First frame: dock and composer exist (readonly, not yet sendable) before
	// focus or `tern_acp_session` arrives.
	screen.feed(
		b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"claude\",\"features\":[\"edit\",\"send\"]}\x1b\\",
	);
	screen.feed(b"\x1b_tsp;o;{\"id\":\"acp\",\"mode\":\"inline\",\"role\":\"omp.session\"}\x1b\\");
	screen.feed(
		b"\x1b_tsp;f;{\"sf\":\"acp\",\"s\":1,\"ops\":[\
			[\"add\",\"dock\",\"acp\",null,{\"id\":\"dock\",\"k\":\"col\",\"c\":[\
				{\"id\":\"dock.composer.editor\",\"k\":\"col\",\"p\":{\"composerPart\":\"composer\"},\"c\":[\
					{\"id\":\"dock.composer.editor.line.input\",\"k\":\"editor\",\"p\":{\"text\":\"\",\"readonly\":true,\"sendable\":false}}\
				]}\
			]}]\
		]}\x1b\\",
	);
	let (term, rx) = capture_terminal(screen);
	{
		let p = app.session.pane_mut(pane).unwrap();
		p.hibernated = false;
		p.waking = false;
		p.install_mirror(term);
	}

	// Frame 1 (no focus, no tern_acp_session): must wait instead of failing
	// target verification and canceling the queued move.
	app.session.poll();
	let p = app.session.pane(pane).unwrap();
	assert!(p.wake_error.is_none());
	assert!(p.handing_over());
	assert!(captured_events(&rx.drain().flatten().collect::<Vec<u8>>()).is_empty());

	// Frame 2 (focused, still readonly / unsendable): still waits.
	app.session
		.pane_mut(pane)
		.unwrap()
		.term
		.as_mut()
		.unwrap()
		.screen_mut()
		.feed(
			b"\x1b_tsp;f;{\"sf\":\"acp\",\"s\":2,\"ops\":[[\"focus\",\"dock.composer.editor.line.input\"]]}\x1b\\",
		);
	app.session.poll();
	let p = app.session.pane(pane).unwrap();
	assert!(p.wake_error.is_none());
	assert!(p.handing_over());
	assert!(captured_events(&rx.drain().flatten().collect::<Vec<u8>>()).is_empty());

	// Session adopted: `tern_acp_session` is announced and composer becomes
	// writable and sendable; the queued `session.move` replays against the
	// woken surface's composer node.
	let screen = app
		.session
		.pane_mut(pane)
		.unwrap()
		.term
		.as_mut()
		.unwrap()
		.screen_mut();
	screen.feed(session_var.as_bytes());
	screen.feed(
		b"\x1b_tsp;f;{\"sf\":\"acp\",\"s\":3,\"ops\":[[\"set\",\"dock.composer.editor.line.input\",{\"readonly\":false,\"sendable\":true}]]}\x1b\\",
	);
	app.session.poll();
	let p = app.session.pane(pane).unwrap();
	assert!(p.wake_error.is_none());
	assert!(!p.handing_over());
	let bytes: Vec<u8> = rx.drain().flatten().collect();
	let events = captured_events(&bytes);
	assert_eq!(events.len(), 1);
	assert_eq!(events[0]["ev"], "action");
	assert_eq!(events[0]["sf"], "acp");
	assert_eq!(events[0]["id"], "dock.composer.editor");
	assert_eq!(events[0]["act"], "session.move");
	assert_eq!(events[0]["value"], target.to_string_lossy().as_ref());
}

#[test]
fn unchanged_pane_header_does_not_repatch_dom_on_repeat_render() {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.session.split(crate::layout::Axis::Row);
	app.render();
	let pane = app.session.focus_id().expect("focused pane");
	let root = app.stage.pane_root(pane).expect("pane root");
	let bar = resolve(&app.ui, root, Slot::Header).expect("pane header");
	let title_before = app
		.ui
		.query_all_in(bar, ".tn-title")
		.expect("parses")
		.first()
		.copied()
		.expect("title node");

	// A repeat render with identical pane state must hit the header memo
	// and keep the DOM generation unchanged across the stage sync.
	let gen_before = app.ui.generation();
	app.render_screens();
	assert_eq!(app.ui.generation(), gen_before);
	let title_after = app
		.ui
		.query_all_in(bar, ".tn-title")
		.expect("parses")
		.first()
		.copied()
		.expect("title node");
	assert_eq!(title_before, title_after);
}

#[test]
fn desktop_termlinks_sync_does_not_touch_dom_without_phone_marks() {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	for _ in 0..4 {
		app.session.new_tab();
	}
	app.render();
	let gen_before = app.ui.generation();
	super::super::termlinks::sync(&mut app);
	assert_eq!(app.ui.generation(), gen_before);
}

#[test]
fn grid_style_wires_windows_right_click_setting() {
	let paste = Settings::default();
	assert_eq!(
		GridStyle::of(&paste, false).options.right_click,
		stencil_termview::RightClick::Paste
	);

	let menu =
		Settings { right_click: crate::settings::RightClick::ContextMenu, ..Settings::default() };
	assert_eq!(GridStyle::of(&menu, false).options.right_click, stencil_termview::RightClick::Menu);
}
