//! With Tern in front, what would post a system notification plays a sound
//! when the user asked for it; never both.

use std::path::Path;

use serde_json::Value;
use stencil_harness::{Session, Viewport};
use tern::{session::Alert, settings::agents::AgentSettings, view::Tern};

/// A window in front, with a pane in another tab.
struct Front {
	session: Session<Tern>,
	/// The pane out of sight.
	pane:    u64,
}

impl Front {
	fn open(name: &str, dir: &Path, agents: AgentSettings) -> Self {
		let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
		let viewport = Viewport { width: 800.0, height: 600.0, scale: 1.0 };
		session
			.open(name, dir.to_path_buf(), viewport, false, "")
			.expect("tern boots");
		session.app().session.settings.agents = agents;
		let mut window = Self { session, pane: 0 };
		window.run("ready");
		window.run("window-focus on");
		window.pane = window.session.app().session.focus_id().expect("a pane");
		window.run("tab new");
		assert_ne!(window.session.app().session.focus_id(), Some(window.pane));
		window
	}

	/// Runs control line `line`; panics on an error.
	fn run(&mut self, line: &str) -> Option<Value> {
		let (result, _) = self.session.control(line);
		result.unwrap_or_else(|e| panic!("{line}: {e}"))
	}

	/// The pane out of sight records `alerts` between two frames; the sounds
	/// played and the notifications posted for them.
	fn alert(&mut self, alerts: &[(Alert, &str)]) -> (usize, usize) {
		let before = self.calls();
		let pane = self.pane;
		let app = self.session.app();
		for &(alert, detail) in alerts {
			app.session.record(pane, alert, detail.to_owned());
		}
		app.render();
		self.run("wait 50");
		let after = self.calls();
		(after.0 - before.0, after.1 - before.1)
	}

	/// How many sounds played and notifications were posted so far.
	fn calls(&mut self) -> (usize, usize) {
		let system = self.run("system").expect("an answer");
		let log = system["log"].as_array().expect("a list");
		let count = |op: &str| log.iter().filter(|call| call["op"] == op).count();
		(count("play-sound"), count("notify"))
	}
}

/// Every notification and the sound on.
fn all() -> AgentSettings {
	AgentSettings {
		notify_needs_attention: true,
		notify_turn_finished: true,
		sound_in_front: true,
		..AgentSettings::default()
	}
}

#[test]
fn an_agent_calls_with_a_sound_in_front_and_a_notification_in_the_background() {
	let dir = tempfile::tempdir().expect("a folder");
	let mut window = Front::open("sound-in-front", dir.path(), all());
	assert_eq!(window.alert(&[(Alert::Waiting, "Allow edit?")]), (1, 0));
	assert_eq!(window.alert(&[(Alert::Finished, "Edited")]), (1, 0));
	assert_eq!(window.alert(&[(Alert::Failed, "Overloaded")]), (1, 0));
	for alert in [Alert::Bell, Alert::Done(1), Alert::Exited(1)] {
		assert_eq!(window.alert(&[(alert, "make")]), (0, 0), "{alert:?}");
	}
	window.run("window-focus off");
	assert_eq!(window.alert(&[(Alert::Waiting, "Allow push?")]), (0, 1));
	window.run("window-focus on");
	assert_eq!(window.alert(&[]), (0, 0), "coming back sounds nothing");
	assert_eq!(window.alert(&[(Alert::Waiting, "Allow push?")]), (0, 0), "it was posted");
}

#[test]
fn alerts_at_once_and_repeats_sound_once() {
	let dir = tempfile::tempdir().expect("a folder");
	let mut window = Front::open("sound-repeats", dir.path(), all());
	let both = [(Alert::Finished, "Edited"), (Alert::Waiting, "Allow edit?")];
	assert_eq!(window.alert(&both), (1, 0));
	assert_eq!(window.alert(&both), (0, 0), "they say nothing new");
	assert_eq!(window.alert(&[(Alert::Waiting, "Allow push?")]), (1, 0));
	window.run("inbox clear");
	assert_eq!(window.alert(&[(Alert::Waiting, "Allow push?")]), (1, 0), "asked anew");
}

#[test]
fn the_sound_follows_its_switch_and_the_notifications_switches() {
	let dir = tempfile::tempdir().expect("a folder");
	let mut window =
		Front::open("sound-switches", dir.path(), AgentSettings { sound_in_front: false, ..all() });
	assert_eq!(window.alert(&[(Alert::Waiting, "Allow edit?")]), (0, 0), "off");
	let agents = &mut window.session.app().session.settings.agents;
	agents.sound_in_front = true;
	agents.notify_needs_attention = false;
	assert_eq!(window.alert(&[(Alert::Waiting, "Allow push?")]), (0, 0));
	assert_eq!(window.alert(&[(Alert::Finished, "Edited")]), (1, 0));
	let agents = &mut window.session.app().session.settings.agents;
	agents.notify_needs_attention = true;
	agents.notify_turn_finished = false;
	assert_eq!(window.alert(&[(Alert::Finished, "Tested")]), (0, 0));
	assert_eq!(window.alert(&[(Alert::Waiting, "Allow deploy?")]), (1, 0));
}

#[test]
fn an_agent_in_the_focused_pane_is_silent() {
	let dir = tempfile::tempdir().expect("a folder");
	let mut window = Front::open("sound-focused", dir.path(), all());
	// The account's own shell may be one that only exits.
	if cfg!(unix) {
		window.session.app().session.settings.shell = String::from("/bin/sh");
	}
	let output = dir.path().join("output.txt");
	std::fs::write(&output, r"\e]7501;state=done\a").expect("the output");
	window.run(&format!("feed {:?}", output.to_str().expect("test path")));
	assert_eq!(window.alert(&[]), (0, 0));
	assert_eq!(window.calls(), (0, 0));
}
