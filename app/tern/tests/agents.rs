//! The `agents` world commands answer a control client what a window's
//! plugins read with `cx.agents`: every agent's row, one agent's row by its
//! id or `@focused`, and its conversation's last messages; a block that runs
//! no agent, or no block at all, fails the command.

use std::path::Path;

use serde_json::{Value, json};
use stencil_harness::{Session, Viewport};
use tern::view::Tern;

use crate::checkout;

/// What agent blocks run here: a program that prints and stays.
const AGENT: &str = "printf ready; sleep 600";

/// A headless Tern, booted, writing its shots to `shots`.
fn session(shots: &Path) -> Session<Tern> {
	session_in(shots, &checkout::crate_dir())
}

fn session_in(shots: &Path, cwd: &Path) -> Session<Tern> {
	let args = vec![String::from("--dir"), cwd.display().to_string()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 900.0, height: 600.0, scale: 1.0 };
	session
		.open("agents", shots.to_path_buf(), viewport, false, "")
		.expect("tern boots");
	session
}

/// Runs `line`, which must succeed; what it answered.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Value> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|error| panic!("`{line}` failed: {error}"))
}

/// What `line` answered, which must be something.
fn answer(session: &mut Session<Tern>, line: &str) -> Value {
	run(session, line).unwrap_or_else(|| panic!("`{line}` answered nothing"))
}

#[test]
fn agents_commands_answer_the_window_s_agents_and_their_conversations() {
	let shots = tempfile::tempdir().expect("a shots directory");
	let mut session = session(shots.path());
	run(&mut session, "ready");

	// A window of shells has no agents, and its focused shell is none.
	assert_eq!(answer(&mut session, "agents list"), json!({ "agents": [] }));
	let (shell, _) = session.control("agents get @focused");
	assert!(shell.is_err(), "a shell answered as an agent: {shell:?}");

	assert_eq!(run(&mut session, &format!("agent-command {AGENT:?}")), None);
	run(&mut session, "block agent");

	let listed = answer(&mut session, "agents list");
	let rows = listed["agents"].as_array().expect("the agents' rows");
	assert_eq!(rows.len(), 1, "one agent block was opened: {listed}");
	let row = &rows[0];
	assert_eq!(row["kind"], "agent");
	assert_eq!(row["command"], AGENT);
	assert!(
		matches!(row["state"].as_str(), Some("working" | "idle")),
		"a running agent is working or idle: {row}"
	);
	let pane = row["pane"].as_i64().expect("the agent's block id");

	// The agent is the focused block, and its id names it.
	assert_eq!(answer(&mut session, "agents get @focused")["agent"]["pane"], json!(pane));
	assert_eq!(answer(&mut session, &format!("agents get {pane}"))["agent"]["pane"], json!(pane));

	// A program that shows no conversation has no messages.
	assert_eq!(
		answer(&mut session, &format!("agents transcript {pane} 5")),
		json!({ "messages": [] })
	);

	let (missing, _) = session.control("agents transcript 999999");
	assert!(missing.is_err(), "no block has that id: {missing:?}");
}

/// Each agent reads one line. A submission would end its prompt, so typing
/// one more character must still extend the same draft after the paste.
#[test]
fn files_menu_sends_the_mixed_selection_only_to_the_chosen_agent() {
	let dir = tempfile::tempdir().unwrap();
	let root = dir.path();
	std::fs::create_dir(root.join("src")).unwrap();
	for path in ["src/x", "src/other", "a"] {
		std::fs::write(root.join(path), "").unwrap();
	}
	let mut session = session_in(&root.join("shots"), root);
	let prompt = if cfg!(windows) {
		"cmd.exe /d /c set /p draft=Draft:"
	} else {
		"printf 'Draft:'; read -r draft"
	};
	for line in [
		"size 1440 720",
		"ready",
		&format!("agent-command {prompt:?}"),
		"block agent",
		"expect Draft:",
		"type A",
		"expect Draft:A",
		"block agent",
		"expect Draft:",
		"type B",
		"expect Draft:B",
		"files show",
		"files wait",
		"files expand src",
		"files wait",
		"files select src src/x a",
		"files wait",
		"click .ft-row.on right",
		"wait 300",
	] {
		run(&mut session, line);
	}
	let ui = &mut session.app().ui;
	let send = ui
		.query_all(".pop .mi")
		.unwrap()
		.into_iter()
		.find(|&node| ui.text_content(node).contains("Send to Agent"))
		.expect("Send to Agent in the Files menu");
	let at = ui.rect_now(send).raw().center();
	run(&mut session, &format!("click {} {}", at.x, at.y));

	// B is most recent. Pick A instead, then check both live prompts.
	let child = if cfg!(windows) { r"src\x" } else { "src/x" };
	let draft = format!("Draft:Asrc/ {child} a !");
	for line in [
		"picker down",
		"picker enter",
		"type !",
		&format!("expect {draft:?}"),
		"focus next",
		"type ?",
		"expect Draft:B?",
	] {
		run(&mut session, line);
	}
}

#[test]
fn agents_transcript_returns_only_the_requested_tail_in_conversation_order() {
	let shots = tempfile::tempdir().expect("a shots directory");
	let mut session = session(shots.path());
	run(&mut session, "ready");

	let cards: Vec<_> = [
		("omp.user", "check formatting"),
		("omp.assistant", "formatted"),
		("omp.user", "read the tests"),
		("omp.assistant", "read"),
		("omp.user", "run the tests"),
		("omp.assistant", "all green"),
	]
	.into_iter()
	.enumerate()
	.map(|(ix, (role, text))| {
		json!({
			"id": format!("message-{ix}"), "k": "card", "p": { "role": role },
			"c": [{ "id": format!("text-{ix}"), "k": "md", "p": { "text": text } }],
		})
	})
	.collect();
	let frames = [
		json!({ "t": 0, "dir": "out", "verb": "q", "body": {
			"q": "hello", "v": [1], "app": "omp", "features": ["send"],
		} }),
		json!({ "t": 0, "dir": "out", "verb": "o", "body": {
			"id": "s:1", "mode": "inline", "title": "omp", "role": "omp.session",
		} }),
		json!({ "t": 1, "dir": "out", "verb": "f", "body": {
			"sf": "s:1", "s": 1, "ops": [
				["add", "main", "s:1", null, {"id": "main", "k": "col", "c": cards}],
			],
		} }),
	];
	let fixture = shots.path().join("conversation.jsonl");
	let recording = frames.map(|frame| frame.to_string()).join("\n");
	std::fs::write(&fixture, recording).expect("write the conversation recording");
	run(&mut session, &format!("surface-play {:?}", fixture.display().to_string()));

	let full = answer(&mut session, "agents transcript @focused");
	assert_eq!(
		full["messages"]
			.as_array()
			.expect("the full conversation")
			.len(),
		6
	);
	assert_eq!(
		answer(&mut session, "agents transcript @focused 2"),
		json!({ "messages": [
			{ "role": "user", "text": "run the tests", "tools": [] },
			{ "role": "assistant", "text": "all green", "tools": [] },
		] })
	);
}

/// Launches an ACP agent that counts prompts and reports quota.
#[cfg(unix)]
fn custom_agent(dir: &Path) -> String {
	let agent = dir.join("agent");
	std::fs::write(
		&agent,
		r#"#!/bin/sh
turn=0
while IFS= read -r line; do
  case "$line" in
   *'"method":"initialize"'*) result='{"protocolVersion":1,"agentCapabilities":{"quota":{}}}' ;;
   *'"method":"session/new"'*) result='{"sessionId":"case-1"}' ;;
   *'"method":"session/prompt"'*)
      turn=$((turn+1))
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"case-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Atlas reply %s"}}}}\n' "$turn"
      result='{"stopReason":"end_turn"}' ;;
   *'"method":"quota/status"'*) result='{"pools":[{"poolId":"plan","meters":[{"label":"Session","usedPercent":41,"window":"PT5H"},{"label":"Weekly","usedPercent":18,"window":"P7D"}]}]}' ;;
   *) continue ;;
  esac
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#,
	)
	.unwrap();
	let settings = json!({"agents":{"custom":[{
		"id":"atlas", "name":"Atlas", "command":"/bin/sh", "args":[agent]
	}]}});
	std::fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
	format!("env TERN_CONFIG_DIR='{}' '{}' acp atlas", dir.display(), checkout::tern().display())
}

/// Runs quota reporting over a real PTY without omp.
#[cfg(unix)]
#[test]
fn a_custom_agents_quota_reaches_the_widget_without_omp() {
	let dir = tempfile::tempdir().unwrap();
	let command = custom_agent(dir.path());
	let mut window = session(dir.path());
	for line in [
		"ready",
		&format!("agent-command {command:?}"),
		"block agent",
		"widgets set usage:acp-atlas",
		"widgets card usage:acp-atlas",
		"expect-node .wgc-usage-wp",
	] {
		run(&mut window, line);
	}
	let ui = &window.app().ui;
	let text = |selector: &str| {
		ui.query_all(selector)
			.unwrap()
			.iter()
			.map(|&n| ui.text_content(n))
			.collect::<Vec<_>>()
	};
	assert_eq!(text(".wgc-title"), ["Atlas"]);
	assert_eq!(text(".wgc-usage-wp"), ["41%", "18%"]);
}

#[cfg(unix)]
#[test]
fn an_acp_chat_keeps_its_conversation_and_draft_when_the_anchor_is_erased() {
	use std::{
		fs,
		time::{Duration, Instant},
	};

	const EDITOR: &str = "[data-role='omp.editor']:not(.readonly)";
	fn tap_composer(window: &mut Session<Tern>) {
		run(window, &format!("expect-node {EDITOR}"));
		let ui = &window.app().ui;
		let composer = ui.query_all(EDITOR).unwrap()[0];
		let at = ui.rect_now(composer).raw().center();
		run(window, &format!("touch tap 1 {} {}", at.x, at.y));
		run(window, r##"expect-node "#panel.ph-typing""##);
	}
	fn chat(app: &Tern) -> Option<&stencil_term::surface::Surface> {
		app.session
			.focused()?
			.term
			.as_ref()?
			.screen()
			.surfaces()
			.iter()
			.find(|sf| sf.is_open() && sf.role() == Some("omp.session"))
	}
	fn wait_for(
		window: &mut Session<Tern>,
		state: &str,
		mut ready: impl FnMut(&mut Session<Tern>) -> bool,
	) {
		let start = Instant::now();
		while !ready(window) {
			assert!(start.elapsed() < Duration::from_secs(5), "did not reach {state}");
			run(window, "wait 16");
		}
	}
	fn expect_reply(window: &mut Session<Tern>, prompt: &str, reply: &str) {
		wait_for(window, reply, |window| {
			let log = answer(window, "agents transcript @focused 2");
			log["messages"][0]["text"] == prompt
				&& log["messages"][1]["text"]
					.as_str()
					.is_some_and(|text| text.starts_with(reply))
		});
	}

	let dir = tempfile::tempdir().unwrap();
	let tty = dir.path().join("tty");
	let command = format!(
		"tty > '{}'; printf 'launch-marker\\n'; exec {}",
		tty.display(),
		custom_agent(dir.path())
	);
	let mut window = session(dir.path());
	for line in [
		"size 390 844",
		"phone",
		"home-indicator 34",
		"ready",
		&format!("agent-command {command:?}"),
		"block agent",
	] {
		run(&mut window, line);
	}
	tap_composer(&mut window);
	run(&mut window, "type first");
	run(&mut window, "key Enter");
	expect_reply(&mut window, "first", "Atlas reply 1");

	let tty = fs::read_to_string(tty).unwrap();
	for (i, erase) in ["\x1b[2;1H\x1b[J", "\x1b[H\x1b[2J"].into_iter().enumerate() {
		tap_composer(&mut window);
		run(&mut window, "type kept");
		wait_for(&mut window, "the draft before erasing", |window| {
			let app = window.app();
			// Takes the terminal back from the grid it is lent to between frames.
			let pane = app.session.focus_id().expect("the chat");
			app.paste_into(pane, "", Vec::new());
			chat(app)
				.and_then(|sf| sf.composer_draft())
				.is_some_and(|draft| draft.text == "kept" && draft.focused)
		});
		fs::write(tty.trim(), format!("{erase}erase-{i}\r\n")).unwrap();
		run(&mut window, &format!("expect erase-{i}"));
		if i == 0 {
			run(&mut window, "expect launch-marker");
		}
		run(&mut window, &format!("size 390 {}", [690, 844][i]));
		tap_composer(&mut window);
		let prompt = if i == 0 { "first" } else { "kept-going" };
		expect_reply(&mut window, prompt, &format!("Atlas reply {}", i + 1));
		run(&mut window, "type -going");
		run(&mut window, "key Enter");
		expect_reply(&mut window, "kept-going", &format!("Atlas reply {}", i + 2));
	}
}

/// With `TERN_CONFIG_DIR` set, a chat installs its adapter and keeps its
/// prompt history there, not in the platform's state directory. The scripted
/// npm writes only the adapter's manifest, and the scripted node is the agent.
#[cfg(unix)]
#[test]
fn a_chat_keeps_its_adapter_and_history_in_a_relocated_config_dir() {
	use std::{fs, os::unix::fs::PermissionsExt as _, time::Duration};

	let dir = tempfile::tempdir().unwrap();
	let [bin, home, config] = ["bin", "home", "config"].map(|name| {
		let path = dir.path().join(name);
		fs::create_dir(&path).unwrap();
		path
	});
	let script = |name: &str, text: &str| {
		let path = bin.join(name);
		fs::write(&path, text).unwrap();
		fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
	};
	script(
		"npm",
		r#"#!/bin/sh
package="$3/node_modules/@agentclientprotocol/claude-agent-acp"
mkdir -p "$package"
echo '{"bin":"agent.js"}' > "$package/package.json"
: > "$package/agent.js"
"#,
	);
	script(
		"node",
		r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
   *'"method":"initialize"'*) result='{"protocolVersion":1,"agentCapabilities":{}}' ;;
   *'"method":"session/new"'*) result='{"sessionId":"case-1"}' ;;
   *'"method":"session/prompt"'*) result='{"stopReason":"end_turn"}' ;;
   *) continue ;;
  esac
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#,
	);
	let command = format!(
		"env -u XDG_STATE_HOME -u XDG_CACHE_HOME HOME='{}' TERN_CONFIG_DIR='{}' \
		 PATH='{}:/usr/bin:/bin' '{}' acp claude",
		home.display(),
		config.display(),
		bin.display(),
		checkout::tern().display()
	);
	let mut window = session(dir.path());
	for line in [
		"ready",
		&format!("agent-command {command:?}"),
		"block agent",
		"expect-node [data-role='omp.editor']:not(.readonly)",
		"type \"remember me\"",
		"key Enter",
	] {
		run(&mut window, line);
	}
	// The chat process writes the history after the window sent the key.
	let state = stencil_os::user::Env::new(&|key| (key == "HOME").then(|| home.clone().into()))
		.state_dir("Tern")
		.unwrap();
	let written = |root: &Path| root.join("acp/history").exists();
	for _ in 0..100 {
		if written(&config) || written(&state) {
			break;
		}
		run(&mut window, "wait 50");
		std::thread::sleep(Duration::from_millis(50));
	}
	assert!(config.join("agents/claude/installed.json").is_file(), "the adapter is elsewhere");
	assert_eq!(
		fs::read_to_string(config.join("acp/history")).expect("the prompt history"),
		"\"remember me\"\n"
	);
	for name in ["agents", "acp"] {
		assert!(!state.join(name).exists(), "{name} is in {}", state.display());
	}
}
