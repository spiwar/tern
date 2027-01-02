//! Text selected with a finger in a chat message on the phone: what its menu
//! offers and does, where it stands, and what ends it.

use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{Value, json};
use stencil_harness::{Session, Viewport};
use stencil_i18n::LanguagePref;
use stencil_image::{Format, Limits, decode};
use stencil_math::Vec2;
use stencil_term::{Config, Inbox, Link, Screen, Terminal};
use stencil_ui::{
	TextPos,
	css::{self, Property},
	input::selection_text,
};
use tern::{
	daemon::wire::{TmuxOverlay, TmuxView},
	session::tmux::{Mirror, Tmux},
	view::{Tern, phone, phone_peek, phone_switch},
};

/// The mirror of the tmux pane [`Chat::in_tmux`] draws.
const MIRROR: u64 = 9_000;

/// What the program in a tmux pane is sent.
#[derive(Clone, Default)]
struct Sent(Arc<Mutex<String>>);

impl Link for Sent {
	fn write(&mut self, bytes: &[u8]) {
		self.0.lock().push_str(&String::from_utf8_lossy(bytes));
	}

	fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

	fn paste(&mut self, text: &str, _: Vec<(String, Vec<u8>)>) {
		self.0.lock().push_str(text);
	}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}

	fn answers_surfaces(&self) -> bool {
		true
	}
}

struct Chat {
	/// Boxed: a test holding several chats would overflow its stack.
	session: Box<Session<Tern>>,
	dir:     tempfile::TempDir,
}

impl Chat {
	/// The recorded chat up to surface frame `frame`, on a phone. Text sits
	/// where the finger is told to go.
	fn at(frame: u32) -> Self {
		let mut chat = Self::new();
		chat.play(&format!("until s:1#{frame}"));
		chat
	}

	/// The recorded chat with a word of its reply selected and the menu up.
	fn with_a_word_selected() -> Self {
		let mut chat = Self::at(2);
		let at = chat.word("r2", "merge");
		chat.hold(at);
		assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), ("merge", 1));
		chat
	}

	/// A chat of role `role` showing `main`.
	fn of(role: &str, main: &Value) -> Self {
		Self::opened(role, true, main)
	}

	/// A surface of role `role` showing `main`, opened with `chat` as `styled`.
	fn opened(role: &str, styled: bool, main: &Value) -> Self {
		let mut chat = Self::new();
		let path = chat.dir.path().join("chat.jsonl");
		let line =
			|verb: &str, body: Value| json!({"t": 0, "dir": "out", "verb": verb, "body": body});
		let open = json!({"id": "s:1", "mode": "inline", "role": role, "chat": styled});
		let frame = json!({"sf": "s:1", "s": 1, "ops": [
			["add", "main", "s:1", null, {"id": "main", "k": "col", "c": main}],
		]});
		let lines = [line("o", open), line("f", frame)].map(|l| format!("{l}\n"));
		std::fs::write(&path, lines.concat()).expect("write the chat");
		chat.run(&format!("surface-play \"{}\" until 1", path.display()));
		chat.run("wait 700");
		chat
	}

	/// The recorded chat up to its second frame, in a tmux pane that fills the
	/// tmux client of the phone's pane, with what the program there is sent.
	fn in_tmux() -> (Self, Sent) {
		let mut chat = Self::new();
		let app = chat.session.app();
		// Takes the terminal back from the grid it is lent to between frames.
		let host = app.session.focus_id().expect("a pane");
		app.paste_into(host, "", Vec::new());
		let pane = app.session.pane_mut(host).expect("the pane");
		let screen = pane.term.as_ref().expect("it runs").screen();
		let (cols, rows) = (screen.cols(), screen.rows());
		let mut screen =
			Screen::with_config(cols, rows, Config { surfaces: true, ..Config::default() });
		let recording = include_str!("../goldens/fixtures/phone-chat-select.jsonl");
		for line in recording.lines().take(5) {
			let line: Value = serde_json::from_str(line).expect("a TSP recording");
			let verb = line["verb"].as_str().expect("a verb");
			screen.feed(format!("\x1b_tsp;{verb};{}\x1b\\", line["body"]).as_bytes());
		}
		let sent = Sent::default();
		pane.tmux = Some(Tmux {
			view:    TmuxView {
				cols,
				rows,
				overlays: vec![TmuxOverlay {
					pane: MIRROR,
					cols,
					rows,
					active: true,
					..Default::default()
				}],
				mirrors: vec![MIRROR],
				..TmuxView::default()
			},
			mirrors: vec![Mirror {
				id:   MIRROR,
				term: Some(Terminal::remote(screen, sent.clone(), &Inbox::default())),
			}],
		});
		app.render();
		chat.run("wait 700");
		(chat, sent)
	}

	/// The recorded chat up to its second frame in the peek sheet, over the
	/// pane split off it, which keeps the focus; and the chat's pane.
	fn peeked() -> (Self, u64) {
		let mut chat = Self::at(2);
		let pane = chat.focus();
		chat.run("split right");
		chat.run("wait 700");
		phone_peek::open(chat.session.app());
		chat.run("wait 900");
		assert_eq!(phone_peek::peeked(chat.session.app()), Some(pane));
		assert_ne!(chat.focus(), pane);
		(chat, pane)
	}

	fn focus(&mut self) -> u64 {
		self.session.app().session.focus_id().expect("a pane")
	}

	/// Clicks `selector` with no press before it, which would drop the
	/// selection first.
	fn click(&mut self, selector: &str) {
		let app = self.session.app();
		let node = app.ui.query_all(selector).expect("selector")[0];
		app.ui.click(node);
		self.run("wait 50");
		self.run("wait 700");
	}

	fn new() -> Self {
		let dir = tempfile::tempdir().expect("shots");
		let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
		let mut session = Box::new(Session::<Tern>::new(args).expect("a GPU and a boot"));
		let viewport = Viewport { width: 390.0, height: 844.0, scale: 3.0 };
		session
			.open("chat-select", dir.path().to_path_buf(), viewport, false, "")
			.expect("tern boots");
		let mut chat = Self { session, dir };
		for line in ["phone handles", "phone", "home-indicator 34", "ready"] {
			chat.run(line);
		}
		chat
	}

	fn run(&mut self, line: &str) -> Option<Value> {
		let (result, _) = self.session.control(line);
		result.unwrap_or_else(|e| panic!("{line}: {e}"))
	}

	fn play(&mut self, range: &str) {
		self.run(&format!(r#"surface-play "goldens/fixtures/phone-chat-select.jsonl" {range}"#));
		self.run("wait 700");
	}

	/// The program streams `text` onto the end of Markdown `id`, as frame `s`.
	fn append(&mut self, id: &str, text: &str, s: u32) {
		self.frame(&json!([["text", id, "append", text]]), s);
	}

	/// The program sends `ops` as frame `s`.
	fn frame(&mut self, ops: &Value, s: u32) {
		let path = self.dir.path().join("append.jsonl");
		let line =
			json!({"t": 0, "dir": "out", "verb": "f", "body": {"sf": "s:1", "s": s, "ops": ops}});
		std::fs::write(&path, format!("{line}\n")).expect("write the piece");
		self.run(&format!("surface-play \"{}\"", path.display()));
		self.run("wait 100");
	}

	/// The program opens a screen surface holding a button, over the chat:
	/// `inline` in its place, as a subagent's chat, else as a page.
	fn screen(&mut self, inline: bool) {
		let path = self.dir.path().join("screen.jsonl");
		let line =
			|verb: &str, body: Value| json!({"t": 0, "dir": "out", "verb": verb, "body": body});
		let open = json!({"id": "s:2", "mode": "screen", "inline": inline, "role": "agent.session"});
		let frame = json!({"sf": "s:2", "s": 1, "ops": [
			["add", "main", "s:2", null, {"id": "main", "k": "col", "c": [
				{"id": "go", "k": "button", "p": {"text": "Go", "actions": {"click": "went"}}},
			]}],
		]});
		let lines = [line("o", open), line("f", frame)].map(|l| format!("{l}\n"));
		std::fs::write(&path, lines.concat()).expect("write the screen");
		self.run(&format!("surface-play \"{}\"", path.display()));
		self.run("wait 700");
	}

	/// Where the finger takes the handle at the selection's end, else its
	/// start.
	fn grip(&mut self, end: bool) -> Vec2 {
		let ui = &self.session.app().ui;
		let s = ui.input().selection().expect("selected");
		let caret = ui
			.caret_rect(if end { s.focus } else { s.anchor })
			.expect("drawn");
		let y = if end {
			caret.bottom() + 5.0
		} else {
			caret.y - 5.0
		};
		Vec2::new(caret.x, y)
	}

	/// Where `word` is drawn in node `id`.
	fn word(&mut self, id: &str, word: &str) -> Vec2 {
		self.run("wait 50");
		let ui = &self.session.app().ui;
		let root = ui
			.query_all(&format!("[data-id='{id}']"))
			.expect("selector")[0];
		let mut stack = vec![root];
		while let Some(n) = stack.pop() {
			if let stencil_ui::NodeKind::Text(text) = &ui.node(n).kind
				&& let Some(at) = text.find(word)
			{
				let ends = [at, at + word.len()].map(|at| TextPos::new(ui, n, at));
				return ui.text_rects(ends[0], ends[1])[0].center();
			}
			stack.extend(ui.children(n).iter().rev());
		}
		panic!("{word} is not drawn in {id}");
	}

	fn hold(&mut self, at: Vec2) {
		self.run(&format!("touch down 1 {} {}", at.x, at.y));
		self.run("wait 650");
		self.run(&format!("touch up 1 {} {}", at.x, at.y));
		self.run("wait 400");
	}

	/// A finger drags the transcript `by` px down and lets go at rest.
	fn pan(&mut self, by: f32) {
		self.run("touch down 1 200 300");
		self.run(&format!("touch move 1 200 {} steps 6", 300.0 + by));
		self.run("wait 200");
		self.run(&format!("touch up 1 200 {}", 300.0 + by));
		self.run("wait 900");
	}

	/// Where a finger lands on the chat's grid but on nothing its program drew:
	/// in the `padding` left of the transcript, in the room `under` a short one,
	/// or beside what the `composer` draws.
	fn bare(&mut self, place: &str) -> Vec2 {
		let ui = &self.session.app().ui;
		let main = ui.query_all(".sf-main").expect("selector")[0];
		let block = ui.closest(main, ".tv-block").expect("a block");
		let grid = ui.closest(block, ".tv").expect("a grid");
		let (text, view) = (ui.rect_now(block).raw(), ui.rect_now(grid).raw());
		let at = match place {
			"padding" => {
				assert!(text.x - view.x > 4.0, "{text:?} in {view:?}");
				// Under the edge that opens the drawer, which lets presses through.
				return Vec2::new(view.x.midpoint(text.x), 300.0);
			},
			"under" => Vec2::new(200.0, text.bottom() + 100.0),
			_ => Vec2::new(24.0, text.bottom() + 40.0),
		};
		let hit = ui.hit_test(at.x, at.y).expect("a hit");
		assert_eq!(ui.closest(hit, ".tv"), Some(grid), "{place}: {at:?}");
		assert_eq!(ui.closest(hit, ".tv-block,.tv-dock,.tv-layer"), None, "{place}: {at:?}");
		at
	}

	/// A chat of many screens with `word` of its last reply selected, panned
	/// so far up that the reply is mounted only for the selection.
	fn far_from_the_selection() -> Self {
		let mut main: Vec<Value> = (0..60)
			.map(|i| {
				let text = format!("Step {i}\n\n```sh\necho {i}\n```\n\nIt went well.");
				json!({"id": format!("r{i}"), "k": "col", "p": {"chatPart": "reply"}, "c": [
					{"id": format!("r{i}.t"), "k": "md", "p": {"text": text}},
				]})
			})
			.collect();
		main.push(json!({"id": "z", "k": "col", "p": {"chatPart": "reply"}, "c": [
			{"id": "z.t", "k": "md", "p": {"text": "All of it is merged", "stream": true}},
		]}));
		let mut chat = Self::of("agent.session", &Value::Array(main));
		let at = chat.word("z", "merged");
		chat.hold(at);
		assert_eq!((chat.selected().as_str(), chat.pill()), ("merged", true));
		for _ in 0..8 {
			chat.pan(400.0);
		}
		assert_eq!((chat.selected().as_str(), chat.pill()), ("merged", false));
		chat
	}

	/// Pans back down until the selection's menu shows.
	fn back_to_the_selection(&mut self) {
		for _ in 0..40 {
			if self.pill() {
				return;
			}
			self.run("touch down 1 200 600");
			self.run("touch move 1 200 300 steps 6");
			self.run("wait 200");
			self.run("touch up 1 200 300");
			self.run("wait 900");
		}
		panic!("the menu does not come back");
	}

	/// Whether the menu's pill is in sight.
	fn pill(&mut self) -> bool {
		let ui = &self.session.app().ui;
		let pill = ui.query_all(".ts-pill").expect("selector");
		pill.iter().any(|&n| ui.rect_now(n).raw().w > 0.0)
	}

	fn tap_at(&mut self, at: Vec2) {
		self.run(&format!("touch tap 1 {} {}", at.x, at.y));
		self.run("wait 500");
	}

	/// Taps `selector`, which has to be in reach.
	fn tap(&mut self, selector: &str) {
		let ui = &self.session.app().ui;
		let node = *ui
			.query_all(selector)
			.expect("selector")
			.iter()
			.find(|&&n| ui.rect_now(n).raw().w > 0.0)
			.unwrap_or_else(|| panic!("no {selector}"));
		let at = ui.rect_now(node).raw().center();
		assert!(
			ui.hit_test(at.x, at.y)
				.is_some_and(|hit| ui.inclusive_ancestors(hit).any(|el| el == node)),
			"{selector} is not tappable at {at:?}"
		);
		self.tap_at(at);
	}

	/// Opens the message menu with ⋯ and taps its row `label`.
	fn choose(&mut self, label: &str) {
		self.tap(".ts-more");
		let row = self.rows().iter().position(|row| row == label);
		let row = row.unwrap_or_else(|| panic!("no {label}: {:?}", self.rows()));
		self.tap(&format!(".sf-hold-row:nth-child({})", row + 1));
	}

	/// The labels of the message menu's rows.
	fn rows(&mut self) -> Vec<String> {
		let ui = &self.session.app().ui;
		ui.query_all(".sf-hold-row .sf-hold-label")
			.expect("selector")
			.iter()
			.map(|&n| ui.text_content(n))
			.collect()
	}

	fn selected(&mut self) -> String {
		selection_text(&self.session.app().ui)
	}

	fn count(&mut self, selector: &str) -> usize {
		self
			.session
			.app()
			.ui
			.query_all(selector)
			.expect("selector")
			.len()
	}

	fn events(&mut self) -> Vec<Value> {
		let state = self.run("state").expect("state");
		state["focused"]["surface_events"]
			.as_array()
			.cloned()
			.unwrap_or_default()
	}

	fn sent(&mut self, act: &str) -> bool {
		self.events().iter().any(|e| e["act"] == act)
	}

	/// Ends the pane's program; its transcript stays.
	fn exit(&mut self) {
		let app = self.session.app();
		let id = app.session.focus_id().expect("the chat");
		// Takes the terminal back from the grid it is lent to between frames.
		app.paste_into(id, "", Vec::new());
		let term = app.session.pane_mut(id).and_then(|p| p.term.as_mut());
		term.expect("it runs").write(b"\x03");
		self.run("exited");
		self.run("wait 700");
	}

	fn copied(&mut self) -> Option<String> {
		self.session.app().ui.copied().map(str::to_owned)
	}
}

/// The message's own copy is behind ⋯ from plain text, a link and code, and in
/// the user's own message.
#[test]
fn the_message_menu_copies_the_whole_message_from_any_word() {
	for (node, word, label, act) in [
		("r1", "removed", "Copy reply", "copy-answer"),
		("r2", "guide", "Copy reply", "copy-answer"),
		("r2", "read_rows", "Copy reply", "copy-answer"),
		("u2", "test", "Copy message", "copy-message"),
	] {
		let mut chat = Chat::at(2);
		if node == "r1" {
			chat.run("touch down 1 200 200");
			chat.run("touch move 1 200 700 steps 10");
			chat.run("wait 200");
			chat.run("touch up 1 200 700");
			chat.run("wait 600");
		}
		let at = chat.word(node, word);
		chat.hold(at);
		assert_eq!(chat.selected(), word, "the hold selects the word");
		chat.choose(label);
		assert!(chat.sent(act), "{word}: {:?}", chat.events());
		assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0), "{word}");
		assert_eq!(chat.count(".sf-hold"), 0, "{word}");
	}
}

/// What there is to do with the selected text comes ahead of the message's own
/// rows, with a link's and a code block's.
#[test]
fn the_message_menu_starts_with_the_selections_rows() {
	let own = ["Copy reply", "Retry turn", "Rewind to here…", "Fork from here", "Select text…"];
	for (word, extra) in [
		("merge", &["Quote", "Ask Aside", "Find"][..]),
		("guide", &["Quote", "Ask Aside", "Open link", "Copy link", "Find"]),
		("read_rows", &["Quote", "Ask Aside", "Find", "Copy code", "Open full screen"]),
	] {
		let mut chat = Chat::at(2);
		let at = chat.word("r2", word);
		chat.hold(at);
		chat.tap(".ts-more");
		// The system has no share sheet everywhere.
		let rows: Vec<_> = chat.rows().into_iter().filter(|r| r != "Share…").collect();
		assert_eq!(rows, [extra, &own].concat(), "{word}");
	}

	let mut chat = Chat::at(2);
	let at = chat.word("r2", "guide");
	chat.hold(at);
	chat.choose("Copy link");
	assert_eq!(chat.copied().as_deref(), Some("https://example.com/import"));
	chat.hold(at);
	chat.choose("Open link");
	assert_eq!((chat.selected(), chat.count(".sf-hold")), (String::new(), 0));

	let mut chat = Chat::at(2);
	let at = chat.word("r2", "read_rows");
	chat.hold(at);
	chat.choose("Copy code");
	assert_eq!(
		chat.copied().as_deref().map(str::trim_end),
		Some("rows = read_rows(path)\nif has_header(rows):\n    rows = rows[1:]\ntotal = len(rows)")
	);
	chat.hold(at);
	chat.choose("Open full screen");
	assert_eq!(chat.count(".sf-page"), 1);
}

/// Quote puts the selected text, not the whole message, in the composer.
#[test]
fn quote_takes_the_selected_text() {
	let (mut chat, sent) = Chat::in_tmux();
	let at = chat.word("r2", "merge");
	chat.hold(at);
	chat.choose("Quote");
	let sent = sent.0.lock();
	assert!(sent.contains("> merge\n\n") && !sent.contains("Done."), "{sent}");
}

/// On a small phone the message menu, longer by the selection's rows, stays on
/// screen and scrolls to its last row.
#[test]
fn a_long_message_menu_scrolls_on_a_small_phone() {
	let mut chat = Chat::new();
	chat.run("size 320 480 3");
	chat.play("until s:1#2");
	let at = chat.word("r2", "guide");
	chat.hold(at);
	chat.tap(".ts-more");
	let ui = &mut chat.session.app().ui;
	let menu = ui.query_all(".sf-hold-menu").expect("selector")[0];
	let r = ui.rect_now(menu).raw();
	let card = ui.rect_now(ui.query_all(".sf-hold-card").expect("selector")[0]);
	assert!(r.y >= 0.0 && r.bottom() <= 480.0, "{r:?} in {card:?}");
	assert!(ui.scroll_size(menu).h > ui.client_size(menu).h, "it is long");
	ui.set_scroll(menu, 0.0, 10_000.0);
	chat.run("wait 100");
	let last = chat.rows().len();
	chat.tap(&format!(".sf-hold-row:nth-child({last})"));
	assert_eq!(chat.count(".sf-hold-text"), 1);
}

/// ⋯ is the third touch at most, and a hold beside the text opens the same
/// menu at once.
#[test]
fn more_opens_the_whole_message_menu_and_a_hold_beside_the_text_still_does() {
	let mut chat = Chat::at(2);
	let at = chat.word("r2", "merge");
	chat.hold(at);
	chat.tap(".ts-more");
	let from_more = chat.rows();
	let retry = from_more
		.iter()
		.position(|r| r == "Retry turn")
		.expect("a row");
	chat.tap(&format!(".sf-hold-row:nth-child({})", retry + 1));
	assert!(chat.sent("retry-turn"));
	let at = chat.word("r2", "merge");
	chat.hold(Vec2::new(350.0, at.y));
	assert_eq!(chat.count(".ts-menu"), 0);
	assert_eq!(chat.rows(), from_more[retry - 1..], "the message's own rows alone");
}

#[test]
fn a_tap_beside_the_menu_only_drops_the_selection_and_a_pan_keeps_it() {
	let mut chat = Chat::at(2);
	let at = chat.word("r2", "merge");
	chat.hold(at);
	chat.pan(60.0);
	assert_ne!(chat.word("r2", "merge"), at, "it panned");
	assert_eq!(chat.selected(), "merge", "a pan keeps it");
	assert_eq!(chat.count(".ts-menu"), 1);
	chat.tap("[data-id='r2'] .code-copy");
	assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0));
	assert_eq!(chat.copied(), None, "the tap presses nothing");
	chat.tap("[data-id='r2'] .code-copy");
	assert!(chat.copied().is_some(), "the next one does");
}

/// A press on the chat's grid beside what the program drew there, such as in
/// its padding or under a short chat, is one on the chat too: a pan from there
/// keeps the selection, and a tap drops it as it lifts, the keys staying where
/// they are.
#[test]
fn a_press_beside_the_transcript_is_one_beside_the_menu() {
	let short = json!([{"id": "r2", "k": "col", "p": {"chatPart": "reply"}, "c": [
		{"id": "r2.t", "k": "md", "p": {"text": "Ready to merge"}},
	]}]);
	for place in ["padding", "under", "composer"] {
		let mut chat = match place {
			"padding" => Chat::at(2),
			"under" => Chat::of("agent.session", &short),
			_ => Chat::in_tmux().0,
		};
		let word = chat.word("r2", "merge");
		chat.hold(word);
		let keys = chat.session.app().ui.focused();
		let kept = (String::from("merge"), true);
		assert_eq!((chat.selected(), chat.pill()), kept, "{place}");

		let at = chat.bare(place);
		chat.run(&format!("touch down 1 {} {}", at.x, at.y));
		chat.run("wait 100");
		assert_eq!((chat.selected(), chat.pill()), kept, "{place}: the finger is down");
		chat.run(&format!("touch move 1 {} {} steps 6", at.x, at.y + 60.0));
		chat.run("wait 200");
		chat.run(&format!("touch up 1 {} {}", at.x, at.y + 60.0));
		chat.run("wait 900");
		if place != "under" {
			assert_ne!(chat.word("r2", "merge"), word, "{place}: it panned");
		}
		assert_eq!((chat.selected(), chat.pill()), kept, "{place}: after the pan");
		assert_eq!(chat.session.app().ui.focused(), keys, "{place}: a pan moves no keys");

		chat.tap_at(at);
		assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0), "{place}");
		assert_eq!(chat.session.app().ui.focused(), keys, "{place}: a tap moves no keys");
		assert_eq!(chat.count("#panel.ph-typing"), 0, "{place}: the keyboard stays down");
	}
}

/// Copy on select copies the word a hold selected, once: neither a pan that
/// keeps it nor a tap on its menu after a press was taken away copies it again,
/// over what was copied since, also once the program exited.
#[test]
fn copy_on_select_copies_a_kept_selection_once() {
	for exited in [false, true] {
		let mut chat = Chat::at(2);
		chat.session.app().session.settings.copy_on_select = true;
		if exited {
			chat.exit();
		}
		let at = chat.word("r2", "merge");
		chat.hold(at);
		assert_eq!(chat.copied().as_deref(), Some("merge"), "{exited}: the hold selected it");

		// The next input takes that copy to the clipboard.
		chat.pan(60.0);
		assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), ("merge", 1));
		assert_eq!(chat.copied(), None, "{exited}: a pan selects nothing");

		let at = chat.word("r2", "count");
		chat.hold(at);
		assert_eq!(chat.copied().as_deref(), Some("count"), "{exited}: another hold does");

		chat.run("touch down 1 200 300");
		chat.run("touch cancel 1");
		chat.run("wait 400");
		assert_eq!(chat.selected(), "count");
		chat.tap(".ts-more");
		assert_eq!(chat.copied(), None, "{exited}: nor does the menu's ⋯");
	}
}

/// The way back does not make a pan a tap.
#[test]
fn a_pan_back_to_where_it_started_keeps_the_selection() {
	let mut chat = Chat::at(2);
	let at = chat.word("r2", "merge");
	chat.hold(at);
	chat.run("touch down 1 200 300");
	chat.run("touch move 1 200 350");
	chat.run("touch move 1 200 400");
	assert_ne!(chat.word("r2", "merge"), at, "it panned");
	chat.run("touch move 1 200 350");
	chat.run("touch move 1 200 304");
	chat.run("wait 100");
	chat.run("touch up 1 200 304");
	chat.run("wait 900");
	assert_eq!(chat.selected(), "merge");
	assert_eq!(chat.count(".ts-menu"), 1);
}

/// With the selected text panned out of sight no menu shows, so a tap acts on
/// what it lands on; until then more pans keep the selection and bring its
/// menu back.
#[test]
fn a_tap_with_the_menu_out_of_sight_acts_on_what_it_lands_on() {
	for target in ["[data-id='r2'] .code-copy", ".sf-editor"] {
		let mut chat = Chat::at(2);
		let at = chat.word("r2", "merge");
		chat.hold(at);
		assert!(chat.pill());
		let mut pans = 0;
		while chat.pill() {
			chat.pan(120.0);
			pans += 1;
			assert!(pans < 10, "the text leaves the view");
		}
		chat.pan(-120.0);
		assert_eq!((chat.selected().as_str(), chat.pill()), ("merge", true), "back in sight");
		chat.pan(120.0);
		assert_eq!((chat.selected().as_str(), chat.pill()), ("merge", false));

		// The composer, folded, opens from the bar over it.
		let ui = &chat.session.app().ui;
		let node = ui.query_all(target).expect("selector")[0];
		let at = ui.rect_now(node).raw().center();
		chat.tap_at(at);
		assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0), "{target}");
		if target == ".sf-editor" {
			assert_eq!(chat.count("#panel.ph-typing"), 1, "the composer takes the keys");
		} else {
			assert!(chat.copied().is_some(), "the button copies");
		}
	}
}

/// A pan started screens away from the selected text keeps it and its menu,
/// also while its reply streams on, and so does a press that is canceled.
#[test]
fn a_press_screens_away_from_the_selection_keeps_it() {
	let mut chat = Chat::far_from_the_selection();
	chat.back_to_the_selection();
	assert_eq!(chat.selected(), "merged");

	let mut chat = Chat::far_from_the_selection();
	chat.append("z.t", " and **released", 2);
	assert_eq!(chat.selected(), "merged", "no finger is down");
	// The rest arrives under the finger, before its press is a long one.
	let path = chat.dir.path().join("paced.jsonl");
	let line = |t: u32, s: u32, text: &str| {
		let ops = json!([["text", "z.t", "append", text]]);
		json!({"t": t, "dir": "out", "verb": "f", "body": {"sf": "s:1", "s": s, "ops": ops}})
	};
	let lines = [line(0, 3, "*"), line(150, 4, "* today")].map(|l| format!("{l}\n"));
	std::fs::write(&path, lines.concat()).expect("write the pieces");
	chat.run(&format!("surface-play \"{}\" paced", path.display()));
	chat.run("touch down 1 200 300");
	chat.run("wait 350");
	let ui = &chat.session.app().ui;
	let reply = ui.query_all("[data-id='z.t']").expect("selector")[0];
	let text = ui.text_content(reply);
	assert!(text.starts_with("All of it is merged and released"), "{text}");
	assert_eq!(chat.count(".ts-menu"), 1, "the press is undecided");
	chat.run("touch move 1 200 400 steps 6");
	chat.run("wait 200");
	chat.run("touch up 1 200 400");
	chat.run("wait 900");
	chat.append("z.t", ", all green", 5);
	assert_eq!(chat.selected(), "merged");
	chat.back_to_the_selection();
	assert_eq!(chat.selected(), "merged");

	let mut chat = Chat::far_from_the_selection();
	chat.run("touch down 1 200 300");
	chat.run("wait 100");
	chat.run("touch cancel 1");
	chat.run("wait 400");
	chat.back_to_the_selection();
	assert_eq!(chat.selected(), "merged");
}

/// A tap screens away from the selected text acts on what it lands on and
/// lets go of the selection, whose reply is then unmounted.
#[test]
fn a_tap_screens_away_from_the_selection_acts_and_drops_it() {
	let mut chat = Chat::far_from_the_selection();
	assert_eq!(chat.count("[data-id='z.t']"), 1, "mounted for the selection");
	let ui = &chat.session.app().ui;
	let at = ui
		.query_all(".code-copy")
		.expect("selector")
		.iter()
		.map(|&n| (n, ui.rect_now(n).raw().center()))
		.find(|&(n, at)| {
			ui.hit_test(at.x, at.y)
				.is_some_and(|hit| ui.inclusive_ancestors(hit).any(|el| el == n))
		})
		.expect("a code block in sight")
		.1;
	chat.tap_at(at);
	assert!(chat.copied().is_some_and(|text| text.starts_with("echo ")));
	assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0));
	assert_eq!(chat.count("[data-id='z.t']"), 0, "nothing holds it any more");
}

/// Holding a word outside the messages (omp's question in the dock) while the
/// menu shows ends the menu, and that word stays selected once the finger
/// lifts, also when it moved on first.
#[test]
fn a_hold_on_the_question_in_the_dock_ends_the_menu_and_selects_there() {
	for moves in [false, true] {
		let mut chat = Chat::at(2);
		chat.frame(
			&json!([["add", "q", "dock", null, {"id": "q", "k": "col", "p": {"role": "omp.editor.ask"}, "c": [
				{"id": "q.t", "k": "md", "p": {
					"role": "omp.ask.question", "text": "Which database should sessions use?",
				}},
			]}]]),
			3,
		);
		chat.run("wait 900");
		let at = chat.word("r2", "merge");
		chat.hold(at);
		assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), ("merge", 1));

		let at = chat.word("q.t", "database");
		chat.run(&format!("touch down 1 {} {}", at.x, at.y));
		chat.run("wait 650");
		assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), ("database", 0));
		let to = if moves {
			chat.word("q.t", "sessions")
		} else {
			at
		};
		if moves {
			chat.run(&format!("touch move 1 {} {} steps 6", to.x, to.y));
		}
		chat.run(&format!("touch up 1 {} {}", to.x, to.y));
		chat.run("wait 400");
		let held = if moves {
			"database should sessions"
		} else {
			"database"
		};
		assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), (held, 0));
	}
}

/// A hold that moves first scrolls, selecting nothing.
#[test]
fn a_hold_that_turns_into_a_scroll_selects_nothing() {
	let mut chat = Chat::at(2);
	let at = chat.word("r2", "merge");
	chat.run(&format!("touch down 1 {} {}", at.x, at.y));
	chat.run("wait 300");
	chat.run(&format!("touch move 1 {} {}", at.x, at.y + 40.0));
	chat.run("wait 600");
	chat.run(&format!("touch up 1 {} {}", at.x, at.y + 40.0));
	chat.run("wait 300");
	assert_eq!(chat.selected(), "");
	assert_eq!(chat.count(".ts-menu") + chat.count(".sf-hold"), 0);
}

/// The held message stays its size under the finger.
#[test]
fn a_held_word_does_not_press_its_message_in() {
	let mut chat = Chat::at(2);
	let at = chat.word("r2", "merge");
	let size = |chat: &mut Chat| {
		let ui = &chat.session.app().ui;
		ui.rect_now(ui.query_all("[data-id='r2']").expect("selector")[0])
			.raw()
			.w
	};
	let rest = size(&mut chat);
	chat.run(&format!("touch down 1 {} {}", at.x, at.y));
	chat.run("wait 400");
	assert_eq!(size(&mut chat), rest);
	chat.run(&format!("touch up 1 {} {}", at.x, at.y));
}

/// The end handle reaches no further than its message, and the menu goes
/// while it is dragged.
#[test]
fn a_dragged_handle_stays_inside_the_message() {
	let mut chat = Chat::at(2);
	let at = chat.word("u2", "test");
	chat.hold(at);
	let ui = &chat.session.app().ui;
	let end = ui.input().selection().expect("selected").focus;
	let grip = ui.caret_rect(end).expect("drawn");
	let (x, y) = (grip.x, grip.bottom() + 5.0);
	chat.run(&format!("touch down 1 {x} {y}"));
	chat.run(&format!("touch move 1 {x} {}", y + 60.0));
	chat.run(&format!("touch move 1 200 {}", y + 200.0));
	chat.run("wait 100");
	assert_eq!(chat.count(".ts-menu"), 0);
	chat.run(&format!("touch up 1 200 {}", y + 200.0));
	chat.run("wait 400");
	assert!(!chat.selected().is_empty());
	assert!("Can you fix it and add a test?".contains(&chat.selected()), "{}", chat.selected());
	assert_eq!(chat.count(".ts-menu"), 1);
}

#[test]
fn paragraph_and_message_widen_the_selection() {
	let mut chat = Chat::at(2);
	let at = chat.word("r2", "merge");
	chat.hold(at);
	chat.tap(".ts-paragraph");
	assert_eq!(chat.selected(), "Two things to know before you merge:");
	chat.tap(".ts-message");
	let all = chat.selected();
	assert!(all.starts_with("Done. The count") && all.contains("“First row”."), "{all}");
	assert!(!all.contains("Can you fix it"), "{all}");
}

/// Paragraph and Message take a formula their text ends with, Copy has it,
/// and it stays selected while its paragraph streams on.
#[test]
fn paragraph_and_message_take_a_formula_at_the_end() {
	let area = "The area is $\\pi r^2$";
	let energy = "The energy is:\n\n$$E = mc^2$$";
	let all = format!("{area}\n\n{energy}");
	for (text, word, item, whole) in [
		(all.as_str(), "area", ".ts-paragraph", area),
		(all.as_str(), "energy", ".ts-message", all.as_str()),
		(energy, "energy", ".ts-message", energy),
	] {
		let main = json!([{"id": "a", "k": "col", "p": {"chatPart": "reply"}, "c": [
			{"id": "a.t", "k": "md", "p": {"text": text}},
		]}]);
		let mut chat = Chat::of("agent.session", &main);
		let at = chat.word("a", word);
		chat.hold(at);
		chat.tap(item);
		assert_eq!(chat.selected(), whole, "{item}");
		chat.tap(".ts-copy");
		assert_eq!(chat.copied().as_deref(), Some(whole), "{item}");
	}

	let main = json!([{"id": "a", "k": "col", "p": {"chatPart": "reply"}, "c": [
		{"id": "a.t", "k": "md", "p": {"text": area, "stream": true}},
	]}]);
	let mut chat = Chat::of("agent.session", &main);
	let at = chat.word("a", "area");
	chat.hold(at);
	chat.tap(".ts-message");
	assert_eq!(chat.selected(), area);
	chat.append("a.t", " for any circle", 2);
	assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), (area, 1));
}

/// Message ends at the last displayed text, with both handles in place, when
/// a reply ends in a closed fold; what is folded is not copied.
#[test]
fn message_leaves_a_closed_fold_at_the_end_out() {
	let text = "All tests pass.\n\n<details><summary>Log</summary><p>42 passed</p></details>";
	let main = json!([{"id": "a", "k": "col", "p": {"chatPart": "reply"}, "c": [
		{"id": "a.t", "k": "md", "p": {"text": text}},
	]}]);
	let mut chat = Chat::of("agent.session", &main);
	let at = chat.word("a", "tests");
	chat.hold(at);
	chat.tap(".ts-message");
	let ui = &chat.session.app().ui;
	let s = ui.input().selection().expect("selected");
	assert_eq!([s.anchor, s.focus].map(|end| ui.caret_rect(end).is_some()), [true, true]);
	chat.tap(".ts-copy");
	assert_eq!(chat.copied().as_deref(), Some("All tests pass.\n\nLog"));
}

/// Message, then Copy takes each displayed line of a diff once, not its
/// hidden side-by-side rows too.
#[test]
fn message_copies_each_displayed_diff_line_once() {
	let text =
		"Before it.\n\n```diff a.rs\n@@ -1,2 +1,2 @@\n a();\n-old();\n+new();\n```\n\nAfter it.";
	let main = json!([{"id": "a", "k": "col", "p": {"chatPart": "reply"}, "c": [
		{"id": "a.t", "k": "md", "p": {"text": text}},
	]}]);
	let mut chat = Chat::of("agent.session", &main);
	let at = chat.word("a", "Before");
	chat.hold(at);
	chat.tap(".ts-message");
	chat.tap(".ts-copy");
	let copied = chat.copied().expect("copied");
	for line in ["Before it.", "a();", "old();", "new();", "After it."] {
		assert_eq!(copied.lines().filter(|l| *l == line).count(), 1, "{line} in {copied:?}");
	}
}

/// Find has the selected words as a match, marked where they are, where they
/// cross Markdown markup too: a link, bold text, inline code.
#[test]
fn find_matches_a_selection_across_markup() {
	let marked = json!([{"id": "a", "k": "col", "p": {"chatPart": "reply"}, "c": [
		{"id": "a.t", "k": "md", "p": {"text": "Run **both** jobs, then `check` them."}},
	]}]);
	for (main, node, word) in [(None, "r2", "rules"), (Some(&marked), "a", "jobs")] {
		let mut chat = main.map_or_else(|| Chat::at(2), |main| Chat::of("agent.session", main));
		let at = chat.word(node, word);
		chat.hold(at);
		chat.tap(".ts-paragraph");
		let selected = chat.selected();
		assert!(selected.len() > word.len(), "{selected}");
		chat.choose("Find");
		let find = &chat.run("state").expect("state")["find"];
		assert!(find["hits"].as_u64() > Some(0), "{selected}: {find}");
		assert!(chat.count(".sf-find-mark") > 0, "{selected}");
	}
}

/// Text streaming in under the selection leaves it, and a redrawn or removed
/// reply takes the menu along.
#[test]
fn a_selection_outlives_the_stream_and_goes_with_its_text() {
	let mut chat = Chat::at(3);
	let at = chat.word("r3", "nightly");
	chat.hold(at);
	chat.play("from s:1#3 until s:1#4");
	assert_eq!(chat.selected(), "nightly");
	assert_eq!(chat.count(".ts-menu"), 1);
	chat.play("from s:1#4 until s:1#5");
	assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), ("nightly", 1));
	chat.play("from s:1#5 until s:1#6");
	assert_eq!(chat.selected(), "");
	assert_eq!(chat.count(".ts-menu"), 0);
	let at = chat.word("r3", "Replaced");
	chat.hold(at);
	assert_eq!(chat.count(".ts-menu"), 1);
	chat.play("from s:1#6 until s:1#7");
	assert_eq!(chat.count(".ts-menu"), 0);
}

/// Markdown that closes around the selection as it streams in redraws its
/// text without the markers, the same words stay selected, and a handle held
/// meanwhile goes on.
#[test]
fn a_selection_outlives_markdown_closing_around_it() {
	let reply = |text: &str| {
		json!([{"id": "a", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "a.t", "k": "md", "p": {"text": text, "stream": true}},
		]}])
	};
	for (text, word, piece) in [
		("It runs **nightly", "nightly", "**"),
		("It runs **nightly", "nightly", "** and `daily"),
		("Both *run and **run", "run", "** late"),
		("See [the guide", "guide", "](https://example.com) first"),
	] {
		let mut chat = Chat::of("omp.session", &reply(text));
		let at = chat.word("a", word);
		chat.hold(at);
		assert_eq!(chat.selected(), word, "{text}");
		chat.append("a.t", piece, 2);
		assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), (word, 1), "{text}{piece}");
		chat.append("a.t", " again", 3);
		assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), (word, 1), "{text}{piece}");
	}

	let mut chat = Chat::of("omp.session", &reply("It runs **nightly"));
	let at = chat.word("a", "nightly");
	chat.hold(at);
	let grip = chat.grip(false);
	chat.run(&format!("touch down 1 {} {}", grip.x, grip.y));
	chat.append("a.t", "**", 2);
	assert_eq!(chat.selected(), "nightly", "under the finger");
	let x = chat.word("a", "runs").x;
	chat.run(&format!("touch move 1 {x} {} steps 4", grip.y));
	chat.run("wait 50");
	let held = chat.selected();
	assert!(held.len() > "nightly".len() && held.ends_with("nightly"), "{held}");
	chat.run(&format!("touch up 1 {x} {}", grip.y));
	chat.run("wait 400");
	assert_eq!((chat.selected(), chat.count(".ts-menu")), (held, 1));
}

/// Text streaming into the paragraph while a handle is held leaves the
/// selection, the handle goes on moving its end, and the lift brings the menu
/// back.
#[test]
fn a_held_handle_outlives_the_stream() {
	for (end, to, further) in [(true, "reads", "job"), (false, "nightly", "job")] {
		let mut chat = Chat::at(3);
		let at = chat.word("r3", if end { "nightly" } else { "reads" });
		chat.hold(at);
		let grip = chat.grip(end);
		let aim = |chat: &mut Chat, word: &str| {
			let x = chat.word("r3", word).x;
			chat.run(&format!("touch move 1 {x} {} steps 4", grip.y));
			chat.run("wait 50");
			chat.selected()
		};
		chat.run(&format!("touch down 1 {} {}", grip.x, grip.y));
		let held = aim(&mut chat, to);
		assert!(held.contains("job"), "dragged over the words between: {held}");
		chat.append("r3.t", " It also", 4);
		assert_eq!(chat.selected(), held, "the piece leaves it");
		assert_eq!(chat.count(".ts-menu"), 0, "the finger is still down");
		let less = aim(&mut chat, further);
		assert!(!less.is_empty() && less.len() < held.len() && held.contains(&less), "{less}");
		chat.append("r3.t", " runs", 5);
		assert_eq!(aim(&mut chat, to), held, "the other end stayed");
		chat.append("r3.t", " daily", 6);
		let x = chat.word("r3", to).x;
		chat.run(&format!("touch up 1 {x} {}", grip.y));
		chat.run("wait 400");
		assert_eq!((chat.selected(), chat.count(".ts-menu")), (held, 1));
	}
}

/// The finger that selected a word goes on extending it by words after text
/// streamed into the paragraph.
#[test]
fn a_hold_goes_on_extending_through_the_stream() {
	for (word, to, all) in
		[("nightly", "reads", "nightly job reads"), ("reads", "nightly", "nightly job reads")]
	{
		let mut chat = Chat::at(3);
		let at = chat.word("r3", word);
		chat.run(&format!("touch down 1 {} {}", at.x, at.y));
		chat.run("wait 650");
		let job = chat.word("r3", "job");
		chat.run(&format!("touch move 1 {} {} steps 4", job.x, job.y));
		chat.append("r3.t", " It also", 4);
		let to = chat.word("r3", to);
		chat.run(&format!("touch move 1 {} {} steps 4", to.x, to.y));
		assert_eq!(chat.selected(), all);
		chat.run(&format!("touch move 1 {} {} steps 4", at.x, at.y));
		assert_eq!(chat.selected(), word, "back on the word it took");
		chat.run(&format!("touch up 1 {} {}", at.x, at.y));
		chat.run("wait 400");
		assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), (word, 1));
	}
}

/// Every item of the menu is inside the pill in long languages, on narrow
/// phones and when the width changes under it.
#[test]
fn the_menu_fits_the_pill_in_long_languages_and_narrow_phones() {
	for (language, width) in [("el", 360), ("ru", 320), ("si", 360), ("si", 390), ("en", 260)] {
		let mut chat = Chat::new();
		chat
			.session
			.app()
			.set_language(LanguagePref::parse(language));
		chat.run(&format!("size {width} 844 3"));
		chat.play("until s:1#2");
		let at = chat.word("r2", "read_rows");
		chat.hold(at);
		for width in [width, 300, 390] {
			chat.run(&format!("size {width} 844 3"));
			chat.run("wait 700");
			assert_eq!(chat.selected(), "read_rows", "{language} {width}");
			let ui = &chat.session.app().ui;
			let rect = |n| ui.rect_now(n).raw();
			let pill = rect(ui.query_all(".ts-pill").expect("selector")[0]);
			assert!(pill.x >= 0.0 && pill.right() <= width as f32, "{language} {width}: {pill:?}");
			let items = ui.query_all(".ts-item").expect("selector");
			assert_eq!(items.len(), 4, "{language} {width}");
			for &item in &items {
				let r = rect(item);
				assert!(
					r.w >= 40.0 && r.x >= pill.x - 0.5 && r.right() <= pill.right() + 0.5,
					"{language} {width}: {r:?} in {pill:?}"
				);
			}
		}
		chat.tap(".ts-more");
		assert_eq!(chat.count(".sf-hold"), 1);
	}
}

/// A message that is itself Markdown, or holds some deep in a prompt without
/// a card, selects and copies as one with it right inside.
#[test]
fn a_message_that_is_markdown_itself_selects_and_copies() {
	let main = json!([
		{"id": "u", "k": "md", "p": {"text": "Please look", "chatPart": "prompt"}},
		{"id": "a", "k": "md", "p": {"text": "Looking around", "chatPart": "reply"}},
		{"id": "v", "k": "col", "p": {"chatPart": "prompt"}, "c": [
			{"id": "v.t", "k": "md", "p": {"text": "Thanks again"}},
		]},
		{"id": "w", "k": "col", "p": {"chatPart": "prompt"}, "c": [
			{"id": "w.r", "k": "row", "c": [
				{"id": "w.i", "k": "avatar", "p": {"text": "Jo"}},
				{"id": "w.t", "k": "md", "p": {"text": "One more"}},
			]},
		]},
	]);
	for (node, word, whole) in [
		("u", "look", "Please look"),
		("a", "around", "Looking around"),
		("v", "again", "Thanks again"),
		("w", "more", "One more"),
	] {
		let mut chat = Chat::of("agent.session", &main);
		let at = chat.word(node, word);
		chat.hold(at);
		assert_eq!(chat.selected(), word);
		chat.tap(".ts-message");
		chat.tap(".ts-copy");
		assert_eq!(chat.copied().as_deref(), Some(whole));
	}
}

/// ⋯ opens the message's own menu also from a word in a code block of a
/// message that is itself Markdown; holding the block beside its text still
/// opens the block's.
#[test]
fn more_opens_the_message_menu_from_a_code_block_of_a_markdown_message() {
	let main = json!([{"id": "a", "k": "md", "p": {
		"text": "Run this:\n\n```sh\nls\n```",
		"chatPart": "reply",
		"actions": {"hold": [{"id": "retry-turn", "label": "Retry turn"}]},
	}}]);
	let mut chat = Chat::of("agent.session", &main);
	let at = chat.word("a", "ls");
	chat.hold(at);
	assert_eq!(chat.selected(), "ls");
	chat.tap(".ts-more");
	let rows: Vec<_> = chat.rows().into_iter().filter(|r| r != "Share…").collect();
	assert_eq!(rows, [
		"Find",
		"Copy code",
		"Open full screen",
		"Copy reply",
		"Retry turn",
		"Select text…"
	]);

	let mut chat = Chat::of("agent.session", &main);
	let at = chat.word("a", "ls");
	chat.hold(Vec2::new(300.0, at.y));
	assert_eq!(chat.rows(), ["Copy code", "Open full screen"]);
}

/// Increase Contrast takes the glass off the menu, as off all that floats.
#[test]
fn the_menu_drops_its_glass_under_increased_contrast() {
	let mut chat = Chat::at(2);
	let at = chat.word("r2", "merge");
	chat.hold(at);
	for (on, plain) in [("off", false), ("on", true)] {
		chat.run(&format!("increase-contrast {on}"));
		chat.run("wait 100");
		let ui = &chat.session.app().ui;
		let pill = ui.query_all(".ts-pill").expect("selector")[0];
		let style = &ui.node(pill).style().computed;
		let glass =
			matches!(style.get(Property::BackdropFilter), css::Value::Filters(f) if !f.is_empty());
		assert_eq!(glass, !plain, "{on}");
	}
}

/// The transcript an exited program leaves still copies, by the word and
/// whole, without the program's own copy action.
#[test]
fn a_chat_whose_program_exited_still_offers_its_text() {
	let mut chat = Chat::at(2);
	chat.exit();
	let at = chat.word("r2", "merge");
	chat.hold(at);
	assert_eq!(chat.selected(), "merge");
	assert_eq!(chat.count("#panel.ph-typing"), 0, "the keyboard stays down");
	chat.tap(".ts-copy");
	assert_eq!(chat.copied().as_deref(), Some("merge"));
	chat.hold(at);
	chat.tap(".ts-message");
	chat.tap(".ts-copy");
	let whole = chat.copied().expect("copied");
	assert!(whole.starts_with("Done. The count"), "{whole}");
	chat.hold(at);
	chat.tap(".ts-more");
	let rows = chat.rows();
	assert!(
		!rows
			.iter()
			.any(|r| r == "Quote" || r == "Ask Aside" || r == "Find"),
		"{rows:?}"
	);
	let copy = rows.iter().position(|r| r == "Copy reply").expect("a row");
	chat.tap(&format!(".sf-hold-row:nth-child({})", copy + 1));
	let whole = chat.copied().expect("copied");
	assert!(whole.starts_with("Done. The count"), "{whole}");
}

/// A program that exits under the menu leaves a Copy that copies.
#[test]
fn a_program_exiting_under_the_menu_leaves_a_working_copy() {
	let mut chat = Chat::at(2);
	let at = chat.word("r2", "merge");
	chat.hold(at);
	chat.exit();
	assert_eq!(chat.selected(), "merge");
	chat.tap(".ts-copy");
	assert_eq!(chat.copied().as_deref(), Some("merge"));
}

/// Selecting the composer's draft from a keyboard replaces the chat's
/// selection, and its menu goes. The finger is still down: its lift takes the
/// keys from the composer.
#[test]
fn selecting_the_draft_replaces_the_chats_selection() {
	let mut chat = Chat::at(2);
	// Folded, the composer opens from the bar over it.
	let ui = &chat.session.app().ui;
	let editor = ui.query_all(".sf-editor").expect("selector")[0];
	let at = ui.rect_now(editor).raw().center();
	chat.tap_at(at);
	let path = chat.dir.path().join("draft.jsonl");
	let draft = json!({"t": 0, "dir": "out", "verb": "f", "body": {"sf": "s:1", "s": 3, "ops": [
		["set", "k.line/input", {"text": "a draft", "cursor": 7}],
	]}});
	std::fs::write(&path, format!("{draft}\n")).expect("write the draft");
	chat.run(&format!("surface-play \"{}\"", path.display()));
	chat.run("wait 300");
	let at = chat.word("r2", "merge");
	chat.run(&format!("touch down 1 {} {}", at.x, at.y));
	chat.run("wait 650");
	assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), ("merge", 1));
	chat.run("key Meta+a");
	chat.run("wait 300");
	assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0));
	chat.run(&format!("touch up 1 {} {}", at.x, at.y));
	chat.run("wait 400");
	assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0));
}

/// Ask Aside sends the program the draft with the quote ahead of it, and no
/// Return.
#[test]
fn ask_aside_edits_the_draft_and_sends_nothing() {
	let mut chat = Chat::at(2);
	let at = chat.word("r2", "merge");
	chat.hold(at);
	chat.choose("Ask Aside");
	let edits: Vec<Value> = chat
		.events()
		.into_iter()
		.filter(|e| e["ev"] == "edit")
		.collect();
	assert_eq!(edits.len(), 1, "{edits:?}");
	assert_eq!(edits[0]["text"], "/btw > merge\n\n", "{edits:?}");
	assert_eq!(chat.selected(), "");
}

/// The draft's pasted texts and pictures stay in it: the edit ends ahead of
/// them.
#[test]
fn ask_aside_leaves_what_was_pasted_in_the_draft() {
	for (draft, to) in [("see [Paste #1] please", 0), ("/btw see [Paste #1]", 5)] {
		let mut chat = Chat::at(2);
		let from = draft.find('[').expect("a chip");
		let chip = json!({"from": from, "to": from + "[Paste #1]".len()});
		chat.frame(
			&json!([["set", "k.line/input", {"text": draft, "cursor": draft.len(),
				"attachments": [chip]}]]),
			3,
		);
		let at = chat.word("r2", "merge");
		chat.hold(at);
		chat.choose("Ask Aside");
		let events = chat.events();
		let edit = events.iter().rfind(|e| e["ev"] == "edit").expect("an edit");
		assert_eq!(
			(&edit["from"], &edit["to"], &edit["text"]),
			(&json!(0), &json!(to), &json!("/btw > merge\n\n")),
			"{draft}: {edit}"
		);
	}
}

/// In a subagent's chat standing in for the session, Ask Aside edits the
/// draft typed there, not the session's hidden one, and is not offered when
/// that chat has no composer.
#[test]
fn ask_aside_in_a_stand_in_chat_edits_its_own_draft() {
	let draft = |text: &str| json!(["set", "k.line/input", {"text": text, "cursor": text.len()}]);
	for composer in [true, false] {
		let mut chat = Chat::at(2);
		chat.frame(&json!([draft("main draft")]), 3);
		// The recorded chat again as the subagent's, its composer under the same
		// node id as the session's.
		let last = if composer {
			draft("sub draft")
		} else {
			json!(["del", "e"])
		};
		let open = json!({"id": "s:2", "mode": "screen", "inline": true, "role": "omp.session"});
		let recording = include_str!("../goldens/fixtures/phone-chat-select.jsonl");
		let mut lines = vec![json!({"t": 0, "dir": "out", "verb": "o", "body": open}).to_string()];
		lines.extend(
			recording
				.lines()
				.skip(2)
				.take(3)
				.map(|line| line.replace("s:1", "s:2").replace("\"r2", "\"sub-r2")),
		);
		let last = json!({"sf": "s:2", "s": 3, "ops": [last]});
		lines.push(json!({"t": 500, "dir": "out", "verb": "f", "body": last}).to_string());
		let path = chat.dir.path().join("sub.jsonl");
		std::fs::write(&path, lines.join("\n") + "\n").expect("write the subagent's chat");
		chat.run(&format!("surface-play \"{}\"", path.display()));
		chat.run("wait 700");

		let at = chat.word("sub-r2", "merge");
		chat.hold(at);
		assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), ("merge", 1));
		if !composer {
			chat.tap(".ts-more");
			let rows = chat.rows();
			assert!(rows.iter().any(|r| r == "Copy reply"), "{rows:?}");
			assert!(!rows.iter().any(|r| r == "Ask Aside"), "no composer to ask in: {rows:?}");
			continue;
		}
		chat.choose("Ask Aside");
		let edits: Vec<_> = chat
			.events()
			.iter()
			.filter(|e| e["ev"] == "edit")
			.map(|e| (e["sf"].clone(), e["from"].clone(), e["to"].clone(), e["text"].clone()))
			.collect();
		assert_eq!(edits, [(json!("s:2"), json!(0), json!(0), json!("/btw > merge\n\n"))]);
	}
}

/// Agent chats and an omp from before the long-press list copy through their
/// toolbars, a reply without one by its text, and only omp is asked aside.
#[test]
fn agent_chats_and_an_older_omp_copy_through_their_own_buttons() {
	let copy = |id: &str, role: &str, act: &str| json!({"id": id, "k": "icon", "p": {"name": "copy", "role": role, "actions": {"click": act}}});
	let main = json!([
		{"id": "u", "k": "card", "p": {"role": "omp.user", "tone": "user"}, "c": [
			{"id": "u.tools", "k": "row", "p": {"role": "omp.user.tools"}, "c": [
				copy("u.copy", "omp.user.tool", "copy-message"),
			]},
			{"id": "u.body", "k": "md", "p": {"text": "Please look"}},
		]},
		{"id": "a", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "a.body", "k": "md", "p": {"text": "Looking around"}},
		]},
		{"id": "b", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "b.body", "k": "md", "p": {"text": "Found nothing"}},
			{"id": "b.usage", "k": "row", "p": {"role": "omp.turn.usage"}, "c": [
				copy("b.copy", "omp.turn.copy", "copy-answer"),
			]},
		]},
	]);
	for (role, node, word, copy) in [
		("agent.session", "u", "look", Some(("Copy message", "u.copy"))),
		("agent.session", "b", "nothing", Some(("Copy reply", "b.copy"))),
		("omp.session", "b", "nothing", Some(("Copy reply", "b.copy"))),
		("omp.session", "a", "around", None),
	] {
		let mut chat = Chat::of(role, &main);
		let at = chat.word(node, word);
		chat.hold(at);
		assert_eq!(chat.selected(), word);
		if let Some((label, id)) = copy {
			chat.choose(label);
			let events = chat.events();
			assert!(events.iter().any(|e| e["id"] == id), "{role} {node}: {events:?}");
		} else {
			chat.tap(".ts-message");
			chat.tap(".ts-copy");
			assert_eq!(chat.copied().as_deref(), Some("Looking around"));
		}
		chat.hold(at);
		chat.tap(".ts-more");
		assert!(!chat.rows().iter().any(|r| r == "Ask Aside"), "no composer to ask in");
	}
}

/// The menu stands clear of the top bar and the composer wherever the text
/// is, in every chat style.
#[test]
fn the_menu_stays_in_sight_in_every_chat_style() {
	for style in ["Reader", "Spine", "Console"] {
		let mut chat = Chat::new();
		chat.run(&format!(r#"palette "Chat style: {style}""#));
		chat.run("key Enter");
		chat.play("until s:1#2");
		for word in ["import", "row", "merge", "guide"] {
			let node = if word == "import" || word == "row" {
				"u1"
			} else {
				"r2"
			};
			let word = if word == "row" { "why" } else { word };
			if node == "u1" {
				chat.run("touch down 1 200 200");
				chat.run("touch move 1 200 760 steps 10");
				chat.run("wait 200");
				chat.run("touch up 1 200 760");
			} else {
				chat.run("touch down 1 200 600");
				chat.run("touch move 1 200 100 steps 10");
				chat.run("wait 200");
				chat.run("touch up 1 200 100");
			}
			chat.run("wait 900");
			let at = chat.word(node, word);
			chat.hold(at);
			assert_eq!(chat.selected(), word, "{style}");
			let ui = &chat.session.app().ui;
			let pill = ui
				.rect_now(ui.query_all(".ts-pill").expect("selector")[0])
				.raw();
			let dock = ui
				.rect_now(ui.query_all(".tv-dock").expect("selector")[0])
				.raw();
			assert!(pill.x >= 0.0 && pill.right() <= 390.0, "{style} {word}: {pill:?}");
			assert!(pill.y >= 52.0 && pill.bottom() <= dock.y, "{style} {word}: {pill:?}");
			assert!(!pill.contains_inclusive(at), "{style} {word}: over the word");
			chat.tap(".ts-copy");
			assert_eq!(chat.copied().as_deref(), Some(word));
		}
	}
}

/// Turning the phone leaves its shell, and the menu with it.
#[test]
fn turning_the_phone_ends_the_selection() {
	let mut chat = Chat::at(2);
	let at = chat.word("r2", "merge");
	chat.hold(at);
	chat.run("size 844 390 3");
	chat.run("wait 700");
	assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0));
}

/// A subagent's chat in place of the held one, a page over it and a
/// full-screen program end the selection and its menu; the next tap acts on
/// what shows.
#[test]
fn what_covers_the_chat_ends_its_selection() {
	for inline in [true, false] {
		let mut chat = Chat::at(2);
		let at = chat.word("r2", "merge");
		chat.hold(at);
		assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), ("merge", 1));
		chat.screen(inline);
		assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0), "{inline}");
		chat.tap("[data-id='go']");
		assert!(chat.sent("went"), "{inline}");
	}

	let mut chat = Chat::at(2);
	let at = chat.word("r2", "merge");
	chat.hold(at);
	assert_eq!(chat.count(".ts-menu"), 1);
	let path = chat.dir.path().join("alt");
	std::fs::write(&path, "\x1b[?1049hvim").expect("write the program's output");
	chat.run(&format!("feed \"{}\"", path.display()));
	chat.run("wait 700");
	assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0));
}

/// A sheet the program opens over its own chat ends the selection and its
/// menu, and the first tap presses the button on it.
#[test]
fn a_sheet_of_the_program_ends_the_selection_under_it() {
	for role in ["omp.overlay.planReview", "omp.overlay.usage"] {
		let mut chat = Chat::with_a_word_selected();
		chat.frame(
			&json!([["add", "ov", "layer", null, {"id": "ov", "k": "overlay",
				"p": {"title": "Plan", "modal": true, "role": role},
				"c": [{"id": "go", "k": "button", "p": {"text": "Go", "actions": {"click": "went"}}}],
			}]]),
			3,
		);
		chat.run("wait 900");
		assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0), "{role}");
		chat.tap("[data-id='go']");
		assert!(chat.sent("went"), "{role}");
	}
}

/// So does one of Tern's own.
#[test]
fn a_sheet_of_the_phone_ends_the_selection_under_it() {
	let mut chat = Chat::with_a_word_selected();
	phone_switch::open(chat.session.app());
	chat.run("wait 900");
	assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0));
}

/// The drawer ends the selection and its menu, opened by the app or swiped in
/// from the edge, and the first tap presses the tab in it.
#[test]
fn the_drawer_ends_the_selection_under_it() {
	for swiped in [false, true] {
		let mut chat = Chat::with_a_word_selected();
		if swiped {
			chat.run("touch down 1 6 300");
			chat.run("touch move 1 260 300 steps 8");
			chat.run("touch up 1 260 300");
		} else {
			phone::open(chat.session.app());
		}
		chat.run("wait 900");
		assert_eq!(chat.count("#tn-drawer.tn-dw"), 1, "the drawer is open");
		assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0), "{swiped}");
		chat.tap(".dw-tab.on");
		assert_eq!(chat.count("#tn-drawer.tn-dw"), 0, "the tab is pressed");
	}
}

/// A toast covers little of the chat: the selection and its menu stay, and a
/// tap on the toast's button presses it.
#[test]
fn a_toast_leaves_the_selection_and_takes_its_taps() {
	let mut chat = Chat::with_a_word_selected();
	chat.frame(
		&json!([["add", "n", "layer", null, {"id": "n", "k": "toast",
			"p": {"text": "Moved", "action": "undo", "ttl": 60000},
		}]]),
		3,
	);
	chat.run("wait 400");
	assert_eq!(chat.count(".toast-act"), 1);
	assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), ("merge", 1));
	chat.tap(".toast-act");
	assert!(chat.sent("undo"));
}

/// A tap outside the chat, on the bar over it, does what it does without a
/// selection, and lets go of it.
#[test]
fn a_tap_on_the_bar_acts_and_drops_the_selection() {
	let mut chat = Chat::with_a_word_selected();
	chat.tap(".ph-menu");
	chat.run("wait 600");
	assert_eq!(chat.count("#tn-drawer.tn-dw"), 1, "the drawer is open");
	assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0));
}

/// A finger still down as the chat is covered selects nothing in it again.
#[test]
fn a_pan_after_the_chat_was_covered_leaves_it_unselected() {
	let mut chat = Chat::far_from_the_selection();
	chat.run("touch down 1 200 300");
	chat.screen(true);
	chat.run("touch move 1 200 500 steps 6");
	chat.run("touch up 1 200 500");
	chat.run("wait 400");
	assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0));
}

/// A chat in the peek sheet is on screen without the focus: its selection
/// and menu stay, a handle extends it, and its copies leave the sheet open.
#[test]
fn a_peeked_chat_keeps_its_selection_and_menu() {
	let (mut chat, pane) = Chat::peeked();
	let at = chat.word("r2", "merge");
	chat.hold(at);
	chat.session.app().render();
	chat.run("wait 700");
	assert_eq!((chat.selected().as_str(), chat.count(".ts-menu")), ("merge", 1));
	assert_ne!(chat.focus(), pane, "the keys stay with the chat peeked from");

	let grip = chat.grip(false);
	let to = chat.word("r2", "things");
	chat.run(&format!("touch down 1 {} {}", grip.x, grip.y));
	chat.run(&format!("touch move 1 {} {} steps 6", to.x, to.y));
	chat.run("wait 50");
	chat.run(&format!("touch up 1 {} {}", to.x, to.y));
	chat.run("wait 400");
	let held = chat.selected();
	assert!(held.len() > "merge".len() && held.ends_with("merge"), "{held}");
	assert_eq!(chat.count(".ts-menu"), 1);
	chat.tap(".ts-copy");
	assert_eq!(chat.copied(), Some(held));
	assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0));

	chat.hold(at);
	chat.tap(".ts-more");
	assert_eq!(chat.count(".sf-hold"), 1);
	assert_eq!(phone_peek::peeked(chat.session.app()), Some(pane));
}

/// The selection in a peeked chat goes with the sheet, also when Switch shows
/// that chat in its place, and when another pane is peeked at.
#[test]
fn closing_or_turning_the_peek_ends_its_selection() {
	for (close, stays) in [(".ps-done", false), (".pe-switch", true)] {
		let (mut chat, pane) = Chat::peeked();
		let at = chat.word("r2", "merge");
		chat.hold(at);
		assert_eq!(chat.count(".ts-menu"), 1);
		chat.click(close);
		assert_eq!(phone_peek::peeked(chat.session.app()), None, "{close}");
		assert_eq!(chat.focus() == pane, stays, "{close}");
		assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0), "{close}");
	}

	let mut chat = Chat::at(2);
	let pane = chat.focus();
	chat.run("split right");
	chat.run("split right");
	chat.run("wait 700");
	phone_peek::open(chat.session.app());
	chat.run("wait 900");
	if phone_peek::peeked(chat.session.app()) != Some(pane) {
		chat.click(".pe-tab:not(.on)");
	}
	assert_eq!(phone_peek::peeked(chat.session.app()), Some(pane));
	let at = chat.word("r2", "merge");
	chat.hold(at);
	assert_eq!(chat.count(".ts-menu"), 1);
	chat.click(".pe-tab:not(.on)");
	assert_ne!(phone_peek::peeked(chat.session.app()), Some(pane));
	assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0));
}

/// What types or searches acts on the peeked chat, out of the sheet, not on
/// the chat it was peeked from.
#[test]
fn quote_ask_aside_and_find_bring_a_peeked_chat_out() {
	for item in ["Quote", "Ask Aside", "Find"] {
		let (mut chat, pane) = Chat::peeked();
		let at = chat.word("r2", "merge");
		chat.hold(at);
		chat.choose(item);
		assert_eq!(phone_peek::peeked(chat.session.app()), None, "{item}");
		assert_eq!(chat.focus(), pane, "{item}");
		assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0), "{item}");
		let edited = chat
			.events()
			.iter()
			.any(|e| e["text"] == "/btw > merge\n\n");
		assert_eq!(edited, item == "Ask Aside", "{item}");
		let find = &chat.run("state").expect("state")["find"];
		assert_eq!(find["query"] == "merge", item == "Find", "{item}: {find}");
		assert_eq!(find["hits"].as_u64() > Some(0), item == "Find", "{item}: {find}");
	}
}

/// Output in the old tmux grid must not show through the chat or the status
/// strip, even when the terminal pane itself is translucent.
#[test]
fn tmux_native_layers_hide_the_host_cells_in_a_translucent_pane() {
	let (mut chat, _) = Chat::in_tmux();
	for cmd in ["appearance dark", "pane-glass 60"] {
		chat.run(cmd);
	}
	let host = chat.focus();
	let view = &mut chat
		.session
		.app()
		.session
		.pane_mut(host)
		.and_then(|pane| pane.tmux.as_mut())
		.expect("the tmux client")
		.view;
	view.status_rows = 1;
	view.overlays[0].rows -= 1;

	let pixels = |chat: &mut Chat, background: &str| {
		let app = chat.session.app();
		app.paste_into(host, "", Vec::new());
		let pane = app.session.pane_mut(host).expect("the host pane");
		let screen = pane.term.as_mut().expect("the host terminal").screen_mut();
		let rows = screen.rows();
		screen.feed(
			format!("\x1b[?25l\x1b[H{background}\x1b[2K\x1b[{rows};1H\x1b[2K\x1b[0m").as_bytes(),
		);
		app.render();
		chat.run("wait 100");
		let shot = chat.run("shot tmux-cover").expect("shot info");
		let png = std::fs::read(shot["png"].as_str().expect("PNG path")).expect("read shot");
		decode(Format::Png, &png, Limits::NONE).expect("decode shot")
	};
	let red = "\x1b[48;2;255;0;0m";
	let blank = pixels(&mut chat, "\x1b[49m");
	let covered = pixels(&mut chat, red);
	let ui = &mut chat.session.app().ui;
	let points = [".tn-tmux-ov", ".tn-tmux-st"].map(|selector| {
		let node = ui.query_all(selector).expect("selector")[0];
		let rect = ui.rect_now(node).raw();
		(((rect.right() - 15.0) * 3.0) as u32, ((rect.y + 6.0) * 3.0) as u32)
	});
	// A size mismatch hides the native layers and exposes the host cells.
	chat
		.session
		.app()
		.session
		.pane_mut(host)
		.and_then(|pane| pane.tmux.as_mut())
		.expect("the tmux client")
		.view
		.cols += 1;
	let uncovered = pixels(&mut chat, red);
	for (x, y) in points {
		assert_ne!(uncovered.pixel(x, y), blank.pixel(x, y), "the host draws at ({x}, {y})");
		assert_eq!(covered.pixel(x, y), blank.pixel(x, y), "host output leaks at ({x}, {y})");
	}
}

/// A chat in a tmux pane, drawn over its tmux client, has the same menu, and
/// what it sends reaches the program in that tmux pane.
#[test]
fn a_chat_in_a_tmux_pane_has_the_menu_too() {
	let (mut chat, _) = Chat::in_tmux();
	let at = chat.word("r2", "merge");
	chat.hold(at);
	assert_eq!(chat.selected(), "merge");
	assert_eq!(chat.count("#panel.ph-typing"), 0, "the keyboard stays down");
	chat.tap(".ts-copy");
	assert_eq!(chat.copied().as_deref(), Some("merge"));
	assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0));
	chat.hold(at);
	chat.tap(".ts-more");
	assert_eq!(chat.count(".sf-hold"), 1);

	// Out of sight, it leaves no menu to take the next tap.
	let (mut chat, _) = Chat::in_tmux();
	let at = chat.word("r2", "merge");
	chat.hold(at);
	assert_eq!(chat.count(".ts-menu"), 1);
	let app = chat.session.app();
	let host = app.session.focus_id().expect("a pane");
	let tmux = app.session.pane_mut(host).and_then(|p| p.tmux.as_mut());
	tmux.expect("the tmux client").view.cols += 1;
	app.render();
	chat.run("wait 100");
	assert_eq!((chat.selected(), chat.count(".ts-menu")), (String::new(), 0));

	for (item, gets) in [("Copy reply", "copy-answer"), ("Ask Aside", "/btw > merge")] {
		let (mut chat, sent) = Chat::in_tmux();
		let at = chat.word("r2", "merge");
		chat.hold(at);
		chat.choose(item);
		let sent = sent.0.lock();
		assert!(sent.contains(gets), "{item}: {sent}");
	}
}

/// A message whose program offers no copy action copies its own text from the
/// message menu.
#[test]
fn a_message_without_a_copy_action_copies_its_text() {
	let main = json!([
		{"id": "u", "k": "col", "p": {"chatPart": "prompt"}, "c": [
			{"id": "u.t", "k": "md", "p": {"text": "Please look"}},
		]},
		{"id": "a", "k": "col", "p": {"chatPart": "reply"}, "c": [
			{"id": "a.t", "k": "md", "p": {"text": "Found **nothing**"}},
			{"id": "a.e", "k": "text", "p": {"text": "At all"}},
		]},
	]);
	for (node, word, label, whole) in [
		("u", "look", "Copy message", "Please look"),
		("a", "nothing", "Copy reply", "Found **nothing**\n\nAt all"),
	] {
		let mut chat = Chat::of("agent.session", &main);
		let at = chat.word(node, word);
		chat.hold(at);
		chat.choose(label);
		assert_eq!(chat.copied().as_deref(), Some(whole));
	}
}

/// Messages built of plain `text`, in whatever holds them, select and copy as
/// Markdown ones do; a labelled text keeps the message menu.
#[test]
fn a_message_of_plain_text_selects_and_copies() {
	let text = |id: &str, t: &str| json!({"id": id, "k": "text", "p": {"spans": [{"t": t}]}});
	let main = json!([
		{"id": "u", "k": "col", "p": {"chatPart": "prompt"}, "c": [text("u.t", "Please look")]},
		{"id": "a", "k": "col", "p": {"chatPart": "reply"}, "c": [
			text("a.t", "Looking around"),
			{"id": "a.l", "k": "text", "p": {"text": "Interrupted", "role": "label"}},
		]},
		{"id": "v", "k": "text", "p": {"text": "Thanks again", "chatPart": "prompt"}},
		{"id": "w", "k": "card", "p": {"chatPart": "prompt"}, "c": [text("w.t", "One more")]},
		{"id": "x", "k": "message", "p": {"chatPart": "prompt"}, "c": [text("x.t", "Last one")]},
	]);
	for (node, word, whole) in [
		("u", "look", "Please look"),
		("a", "around", "Looking around"),
		("v", "again", "Thanks again"),
		("w", "more", "One more"),
		("x", "Last", "Last one"),
	] {
		let mut chat = Chat::of("agent.session", &main);
		let at = chat.word(node, word);
		chat.hold(at);
		assert_eq!(chat.selected(), word, "{node}");
		chat.tap(".ts-message");
		chat.tap(".ts-copy");
		assert_eq!(chat.copied().as_deref(), Some(whole), "{node}");
		chat.hold(at);
		chat.tap(".ts-more");
		let ui = &chat.session.app().ui;
		let held = ui.query_all(".sf-hold-b").expect("selector");
		let held: Vec<_> = held.iter().map(|&b| ui.text_content(b)).collect();
		assert_eq!(held, [whole], "{node}");
	}
	let mut chat = Chat::of("agent.session", &main);
	let at = chat.word("a", "Interrupted");
	chat.hold(at);
	assert_eq!((chat.selected(), chat.count(".sf-hold")), (String::new(), 1));
}

/// A prompt of only a picture has no text to copy: once its program exited,
/// the message menu offers no copy that would empty the clipboard.
#[test]
fn a_message_without_text_offers_no_copy_once_its_program_exited() {
	let main = json!([
		{"id": "u", "k": "card", "p": {"role": "omp.user", "tone": "user"}, "c": [
			{"id": "u.tools", "k": "row", "p": {"role": "omp.user.tools"}, "c": [
				{"id": "u.copy", "k": "icon", "p": {"name": "copy", "role": "omp.user.tool", "actions": {"click": "copy-message"}}},
			]},
			{"id": "u.body", "k": "md", "p": {"text": ""}},
			{"id": "u.pic", "k": "image", "p": {"alt": "Meadow"}},
		]},
	]);
	for (exited, rows) in
		[(false, &["Copy message", "Select text…"][..]), (true, &["Select text…"][..])]
	{
		let mut chat = Chat::of("agent.session", &main);
		if exited {
			chat.exit();
		}
		let at = chat.word("u.pic", "Meadow");
		chat.hold(at);
		assert_eq!(chat.rows(), rows, "{exited}");
	}
}

/// Once its program exited, a message's own copy copies its text and code in
/// its place, as does the row a message without one gets. The built-in `copy`
/// goes on working, and any other copy action never copies the message.
#[test]
fn a_message_with_code_copies_once_its_program_exited() {
	let md = |id: &str, text: &str| json!({"id": id, "k": "md", "p": {"text": text}});
	let code = json!({"id": "r.c", "k": "code", "p": {"text": "  make deploy\n  make check\n"}});
	let around = json!([md("r.a", "Run this:"), code, md("r.b", "Then wait")]);
	let alone = json!([code]);
	let own = json!({"id": "copy-answer", "label": "Copy reply"});
	let link = json!({"id": "copy-link=https://example.com", "label": "Copy link"});
	let shown = &["Run this:", "  make deploy\n  make check", "Then wait"][..];
	let cases = [
		(json!(["copy"]), &around, "Copy", shown),
		(json!([link]), &around, "Copy link", shown),
		(json!([link, own]), &around, "Copy reply", shown),
		(json!([own]), &alone, "Copy reply", &shown[1..2]),
		(json!([]), &alone, "Copy reply", &shown[1..2]),
	];
	// What each row copies (no row: `None`), under a preview of the message.
	let copied = cases.map(|(hold, parts, label, shown)| {
		let main = json!([
			{"id": "r", "k": "col", "p": {"chatPart": "reply", "actions": {"hold": hold}}, "c": parts},
		]);
		let mut chat = Chat::of("agent.session", &main);
		chat.exit();
		let at = chat.word("r.c", "make");
		chat.hold(at);
		let ui = &chat.session.app().ui;
		let held = ui.query_all(".sf-hold-b").expect("selector");
		let held: Vec<_> = held.iter().map(|&b| ui.text_content(b)).collect();
		let row = chat.rows().iter().position(|row| row == label)?;
		chat.tap(&format!(".sf-hold-row:nth-child({})", row + 1));
		Some((held == shown, chat.copied()))
	});
	let copied = copied.each_ref().map(|row| {
		row.as_ref()
			.map(|(previewed, text)| (*previewed, text.as_deref()))
	});
	let whole = "Run this:\n\n  make deploy\n  make check\n\nThen wait";
	assert_eq!(copied, [
		Some((true, Some("Run this:\n  make deploy\n  make check\n\nThen wait"))),
		Some((true, None)),
		Some((true, Some(whole))),
		Some((true, Some("  make deploy\n  make check"))),
		Some((true, Some("  make deploy\n  make check"))),
	]);
}

/// The message menu's copy of a reply, without the program's own or in place
/// of an exited one's, leaves out the output of its tools and command blocks.
#[test]
fn copy_reply_leaves_tool_output_out() {
	let copy = json!({"id": "r.copy", "k": "icon", "p": {"name": "copy", "role": "omp.turn.copy", "actions": {"click": "copy-answer"}}});
	for exited in [false, true] {
		let mut parts = vec![
			json!({"id": "r.a", "k": "md", "p": {"text": "Before it"}}),
			json!({"id": "r.t", "k": "tool", "p": {"name": "web_search", "title": "Search", "status": "done"}, "c": [
				{"id": "r.m", "k": "md", "p": {"text": "[1] search result"}},
			]}),
			json!({"id": "r.k", "k": "block", "p": {"cmd": "ls", "state": "done"}, "c": [
				{"id": "r.l", "k": "md", "p": {"text": "listed"}},
			]}),
			json!({"id": "r.b", "k": "md", "p": {"text": "After it"}}),
		];
		if exited {
			parts.push(copy.clone());
		}
		let main = json!([{"id": "r", "k": "col", "p": {"chatPart": "reply"}, "c": parts}]);
		let mut chat = Chat::of("agent.session", &main);
		if exited {
			chat.exit();
		}
		let at = chat.word("r.b", "After");
		chat.hold(at);
		assert_eq!(chat.selected(), "After", "{exited}");
		chat.choose("Copy reply");
		assert_eq!(chat.copied().as_deref(), Some("Before it\n\nAfter it"), "{exited}");
	}
}

/// A selection across a tool in a reply copies none of its output, drawn or
/// out of sight, as it highlights none.
#[test]
fn copying_across_a_tool_leaves_its_output_out() {
	let output: Vec<_> = (0..300).map(|i| format!("output {i}")).collect();
	let main = json!([
		{"id": "p", "k": "text", "p": {"text": "Please check", "chatPart": "prompt"}},
		{"id": "r", "k": "col", "p": {"chatPart": "reply"}, "c": [
			{"id": "r.a", "k": "md", "p": {"text": "Before it"}},
			{"id": "r.t", "k": "tool", "p": {"name": "bash", "title": "Bash", "status": "done"}, "c": [
				{"id": "r.c", "k": "code", "p": {"text": output.join("\n")}},
				{"id": "r.m", "k": "md", "p": {"text": "[1] search result"}},
			]},
			{"id": "r.b", "k": "md", "p": {"text": "After it"}},
		]},
	]);
	let mut chat = Chat::of("agent.session", &main);
	let ui = &chat.session.app().ui;
	let lines = ui
		.query_all("[data-id='r.c'] .sf-code-lines")
		.expect("selector")[0];
	assert!((1..300).contains(&ui.wanted_items(lines).len()), "only some lines are drawn");
	let at = chat.word("r.b", "After");
	chat.hold(at);
	assert_eq!(chat.selected(), "After");
	chat.tap(".ts-message");
	chat.run("wait 100");
	assert_eq!(chat.selected(), "Before it\n\nAfter it");
	chat.tap(".ts-copy");
	assert_eq!(chat.copied().as_deref(), Some("Before it\n\nAfter it"));
}

/// Chat parts in a surface not opened as a chat select as any program's text
/// does: nothing there keeps a selection in its message or tool output out of
/// it, so the chat's menu stays away.
#[test]
fn only_a_chat_surface_has_the_menu() {
	let main = json!([
		{"id": "r", "k": "col", "p": {"chatPart": "reply"}, "c": [
			{"id": "r.a", "k": "md", "p": {"text": "Before it"}},
			{"id": "r.t", "k": "tool", "p": {"name": "bash", "title": "Bash", "status": "done"}, "c": [
				{"id": "r.c", "k": "code", "p": {"text": "output 1"}},
			]},
			{"id": "r.b", "k": "md", "p": {"text": "After it"}},
		]},
		{"id": "s", "k": "col", "p": {"chatPart": "reply"}, "c": [
			{"id": "s.a", "k": "md", "p": {"text": "Second answer"}},
		]},
	]);
	for styled in [true, false] {
		let mut chat = Chat::opened("agent.session", styled, &main);
		let at = chat.word("r.b", "After");
		chat.hold(at);
		assert_eq!(chat.selected(), "After", "{styled}");
		assert_eq!(chat.count(".ts-menu"), usize::from(styled), "{styled}");
	}
}

/// A word at the start of its line lies under the strip the drawer is pulled
/// in from, which shows nothing: the handle there still takes the finger.
#[test]
fn a_handle_under_the_drawers_edge_can_be_dragged() {
	let main = json!([{"id": "t", "k": "md", "p": {"text": "Before it\n\nAfter it"}}]);
	let mut chat = Chat::opened("tool", false, &main);
	let at = chat.word("t", "After");
	chat.hold(at);
	assert_eq!(chat.selected(), "After");
	let grip = chat.grip(false);
	let ui = &chat.session.app().ui;
	let edge = ui.query_all("#tn-ph-edge").expect("selector")[0];
	assert!(ui.rect_now(edge).raw().contains_inclusive(grip), "{grip:?} is beside the edge");
	// The handle stands above its line: move it by the lines' distance.
	let to = grip.y + chat.word("t", "Before").y - at.y;
	chat.run(&format!("touch down 1 {} {}", grip.x, grip.y));
	chat.run(&format!("touch move 1 {} {to} steps 6", grip.x));
	chat.run(&format!("touch up 1 {} {to}", grip.x));
	chat.run("wait 400");
	assert_eq!(chat.selected(), "Before it\n\nAfter");
}

/// Turned into the phone shell, a selection inside one message stays and one
/// across several ends: the shell selects inside one message only.
#[test]
fn turning_into_the_phone_shell_keeps_a_selection_in_one_message() {
	let reply = |id: &str, text: &str| {
		json!({"id": id, "k": "col", "p": {"chatPart": "reply"}, "c": [
			{"id": format!("{id}.t"), "k": "md", "p": {"text": text}},
		]})
	};
	let main = json!([reply("a", "First answer"), reply("b", "Second answer")]);
	for (to, wide, narrow) in
		[("a", "First answer", "First answer"), ("b", "First answer\n\nSecond answer", "")]
	{
		let mut chat = Chat::of("agent.session", &main);
		chat.run("size 844 390 3");
		chat.run("wait 700");
		let ui = &mut chat.session.app().ui;
		let [from, to] = ["a", to].map(|id| {
			let mut at = ui
				.query_all(&format!("[data-id='{id}.t']"))
				.expect("selector")[0];
			while let Some(&child) = ui.children(at).first() {
				at = child;
			}
			at
		});
		let ends = (TextPos::new(ui, from, 0), TextPos::new(ui, to, ui.text_content(to).len()));
		ui.select_text(ends.0, ends.1);
		assert_eq!(chat.selected(), wide);
		chat.run("size 390 844 3");
		chat.run("wait 700");
		assert_eq!(chat.selected(), narrow);
	}
}
