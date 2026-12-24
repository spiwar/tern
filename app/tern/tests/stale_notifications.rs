//! A system notification goes once what it says no longer holds: its inbox
//! entry went, because the program moved on or the user dealt with it.

use std::path::Path;

use serde_json::{Value, json};
use stencil_harness::{Session, Viewport};
use tern::view::Tern;

/// A program waiting on the user, working and done.
const BLOCKED: &str = r"\e]7501;state=blocked:kind=question:msg=QWxsb3cgZWRpdD8=\a";
const WORKING: &str = r"\e]7501;state=working\a";
const DONE: &str = r"\e]7501;state=done\a";

/// A window in the background, posting for waits and finished turns.
struct Background(Session<Tern>);

impl Background {
	fn open(name: &str, dir: &Path) -> Self {
		let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
		let viewport = Viewport { width: 800.0, height: 600.0, scale: 1.0 };
		session
			.open(name, dir.to_path_buf(), viewport, false, "")
			.expect("tern boots");
		session.app().session.settings.agents.notify_turn_finished = true;
		let mut window = Self(session);
		window.run("ready");
		window.run("window-focus off");
		window
	}

	/// Runs control line `line`; panics on an error.
	fn run(&mut self, line: &str) -> Option<Value> {
		let (result, _) = self.0.control(line);
		result.unwrap_or_else(|e| panic!("{line}: {e}"))
	}

	/// The program prints `output`.
	fn feed(&mut self, dir: &Path, output: &str) {
		let path = dir.join("output.txt");
		std::fs::write(&path, output).expect("the output");
		self.run(&format!("feed {:?}", path.to_str().expect("test path")));
	}

	/// The bodies of the notifications shown.
	fn shown(&mut self) -> Vec<String> {
		let system = self.run("system").expect("an answer");
		let posted = system["notifications"].as_array().expect("a list");
		posted
			.iter()
			.map(|n| n["body"].as_str().expect("a body").to_owned())
			.collect()
	}
}

#[test]
fn a_notification_goes_with_its_entry_not_with_the_panes_others() {
	let dir = tempfile::tempdir().expect("a folder");
	let mut window = Background::open("stale-notifications", dir.path());
	window.feed(dir.path(), BLOCKED);
	assert_eq!(window.shown(), ["Waiting for you: Allow edit?"]);
	window.feed(dir.path(), WORKING);
	assert!(window.shown().is_empty(), "it no longer waits");

	window.feed(dir.path(), DONE);
	assert_eq!(window.shown(), ["Finished"]);
	window.feed(dir.path(), BLOCKED);
	assert_eq!(window.shown(), ["Waiting for you: Allow edit?"], "the newest replaces it");
	window.feed(dir.path(), WORKING);
	assert!(window.shown().is_empty(), "the finished turn's entry does not keep the wait's");

	window.feed(dir.path(), DONE);
	window.feed(dir.path(), WORKING);
	assert_eq!(window.shown(), ["Finished"], "a finished turn is news until it is seen");
	window.run("window-focus on");
	assert_eq!(window.shown(), ["Finished"], "coming back alone reads nothing");
	window.run("wait 1100");
	assert!(window.shown().is_empty(), "its pane was seen");
}

#[test]
fn a_new_wait_does_not_keep_the_last_ones_notification() {
	let dir = tempfile::tempdir().expect("a folder");
	let mut window = Background::open("renewed-wait", dir.path());
	window.feed(dir.path(), BLOCKED);
	assert_eq!(window.shown(), ["Waiting for you: Allow edit?"]);
	// Waits anew in one read, a child's question passing over its own: the
	// repeat of the new wait is none of the last one's.
	let child = r"\e]7501;state=blocked:id=child:kind=question\a\e]7501;state=clear:id=child\a";
	window.feed(dir.path(), &format!("{WORKING}{BLOCKED}{child}"));
	assert_eq!(window.shown(), ["Waiting for you: Allow edit?"], "it still waits");
	// And anew, posting nothing.
	let agents = &mut window.0.app().session.settings.agents;
	agents.notify_needs_attention = false;
	window.feed(dir.path(), &format!("{WORKING}{BLOCKED}"));
	assert!(window.shown().is_empty());
}

#[test]
fn an_approvals_outcome_outlives_the_wait_it_answered() {
	let dir = tempfile::tempdir().expect("a folder");
	let recording = dir.path().join("ask.jsonl");
	let open = json!({"t":0,"dir":"out","verb":"o","body":{"id":"s1","mode":"inline"}});
	let ask = json!({"t":0,"dir":"out","verb":"f","body":{"sf":"s1","s":1,"ops":[
		["add","ask","s1",null,{"id":"ask","k":"text","p":{"text":"Allow edit?","status":"ask"}}]
	]}});
	std::fs::write(&recording, format!("{open}\n{ask}\n")).expect("the recording");

	let mut window = Background::open("approval-outcome", dir.path());
	window.run(&format!("surface-play {:?}", recording.to_str().expect("test path")));
	window.run(r#"alert waiting "Allow edit?""#);
	let system = window.run("system").expect("an answer");
	let id = system["notifications"][0]["id"]
		.as_str()
		.expect("one posted");
	window.run(&format!("notification-click {id} allow-once"));
	let outcome = window.shown();
	assert!(outcome[0].starts_with("Allowed once"), "{outcome:?}");
	window.run(r#"alert waiting "Allow edit?""#);
	assert_eq!(window.shown(), outcome, "a repeat does not post again");
	window.run("inbox clear");
	assert!(window.0.app().session.inbox.is_empty());
	assert_eq!(window.shown(), outcome);
}
