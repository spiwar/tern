use std::path::Path;

use serde_json::{Value, json};
use stencil_acp::{
	acp,
	ext::{self, LimitStatus, Subagent, SubagentState},
};
use tern_sdk::ui::Node;

use super::{Carry, Cut, Effect, End, Fork, ForkPoint, Limits, Rewind, Transcript};
use crate::{
	model::{Block, CompactionStatus, Entry, Tone, ToolStatus, TurnStatus, User},
	msg::Msg,
	view::{Context, Main, transcript::tool_node},
};

mod past;
mod rewind;
mod subagents;

impl Transcript {
	pub(crate) fn submit(&mut self, text: impl Into<String>, images: usize, now: u64) {
		self.submit_user(User::new(text.into(), images, now));
	}

	fn steer(&mut self, text: impl Into<String>, images: usize, now: u64) {
		self.steer_user(User::new(text.into(), images, now));
	}
}

#[test]
fn live_prompt_shows_previews_and_counts_only_missing_ones() {
	let mut pasted = crate::composer::Attachment::new(vec![1], "image/png".into());
	let missing = pasted.clone();
	pasted.upload_preview(|_, _| Some("preview".into()));
	let prompt = crate::prompt::build(
		"look",
		Path::new("."),
		vec![missing, pasted],
		&acp::PromptCapabilities::new().image(true),
	);
	let mut t = Transcript::new();
	t.submit_user(User::live("look".into(), prompt.images, 1_000));
	let Some(Entry::User(user)) = t.get(0) else {
		panic!("missing user card");
	};
	assert_eq!(user.images, 2);
	let nodes = render(&t);
	let images = with_role(&nodes[0], "omp.user.image");
	assert_eq!(images.len(), 1);
	assert_eq!(images[0].props()["blob"], "preview");
	assert!(at(&nodes, "main.e0.images").is_some());
}

/// A 1×1 PNG.
fn pixel() -> Vec<u8> {
	stencil_encoding::base64::decode_forgiving(
		b"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==",
	)
	.expect("base64")
}

/// Applies `update` of thread `thread` at `now`; whether a call claims
/// the thread.
fn thread(t: &mut Transcript, thread: &str, update: Value, now: u64) -> bool {
	let update: acp::SessionUpdate = serde_json::from_value(update).expect("valid update");
	t.apply_thread(thread, update, now, &mut |_, _| None)
}

/// An `agent_message_chunk` of `text`.
fn said(text: &str) -> Value {
	json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}})
}

/// A `subagent_spawned`.
fn spawned(id: &str, name: &str, task: &str, prompt: Option<&str>) -> Subagent {
	Subagent::Spawned {
		id:     id.to_owned(),
		name:   name.to_owned(),
		task:   task.to_owned(),
		prompt: prompt.map(str::to_owned),
	}
}

/// A `subagent_state_update`.
fn state(id: &str, state: SubagentState) -> Subagent {
	Subagent::State { id: id.to_owned(), state }
}

/// The `main` nodes at t=6000.
fn render(t: &Transcript) -> Vec<Node<Msg>> {
	let lookup = |_: &str| None;
	let cx = Context {
		cwd:      Path::new("/work/app"),
		now:      6_000,
		terminal: &lookup,
		name:     "Agent",
		version:  "",
		logo:     None,
	};
	Main::new().nodes(t, &cx).child_nodes().to_vec()
}

/// The node with TSP id `id` (`main.<key>.<key>…`) among the `main`
/// nodes.
fn at<'a>(nodes: &'a [Node<Msg>], id: &str) -> Option<&'a Node<Msg>> {
	let key = |n: &Node<Msg>| {
		n.props()
			.get("key")
			.and_then(Value::as_str)
			.map(str::to_owned)
	};
	let mut keys = id.strip_prefix("main.")?.split('.');
	let first = keys.next()?;
	let mut node = nodes.iter().find(|n| key(n).as_deref() == Some(first))?;
	for k in keys {
		node = node
			.child_nodes()
			.iter()
			.find(|n| key(n).as_deref() == Some(k))?;
	}
	Some(node)
}

/// The nodes under `node` (itself included) with role `role`.
fn with_role<'a>(node: &'a Node<Msg>, role: &str) -> Vec<&'a Node<Msg>> {
	let mut out = Vec::new();
	let mut stack = vec![node];
	while let Some(n) = stack.pop() {
		if n.props().get("role").and_then(Value::as_str) == Some(role) {
			out.push(n);
		}
		stack.extend(n.child_nodes());
	}
	out
}

/// The nodes among `nodes`' subtrees with role `role`.
fn with_role_in<'a>(nodes: &'a [Node<Msg>], role: &str) -> Vec<&'a Node<Msg>> {
	nodes.iter().flat_map(|n| with_role(n, role)).collect()
}

/// Applies `update` (a `session/update` notification's `update`) at `now`.
fn apply(t: &mut Transcript, update: Value, now: u64) {
	let update: acp::SessionUpdate = serde_json::from_value(update).expect("valid update");
	t.apply(update, now, &mut |_, _| None);
}

fn turn(t: &Transcript, index: usize) -> &crate::model::Turn {
	match t.get(index) {
		Some(Entry::Turn(turn)) => turn,
		other => panic!("entry {index} isn't a turn: {other:?}"),
	}
}

/// The first node in `node`'s subtree of kind `kind`.
fn find<'a>(node: &'a Node<Msg>, kind: &str) -> Option<&'a Node<Msg>> {
	if node.kind() == kind {
		return Some(node);
	}
	node.child_nodes().iter().find_map(|c| find(c, kind))
}

#[test]
fn chunks_merge_into_text_and_a_timed_thought() {
	let mut t = Transcript::new();
	t.submit("hi", 0, 1_000);
	for (text, at) in [("Let me ", 1_000), ("think", 1_500)] {
		let chunk =
			json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": text}});
		apply(&mut t, chunk, at);
	}
	for (text, at) in [("Hel", 3_000), ("lo", 3_100)] {
		let chunk =
			json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}});
		apply(&mut t, chunk, at);
	}
	let blocks = &turn(&t, 1).blocks;
	assert_eq!(blocks.len(), 2);
	let Block::Thinking(thought) = &blocks[0] else {
		panic!("{:?}", blocks[0])
	};
	assert_eq!((thought.text.as_str(), thought.took), ("Let me think", Some(2_000)));
	assert!(matches!(&blocks[1], Block::Text(text, _) if text == "Hello"));
}

/// A call whose id is one of the turn's own keys (`b0`, its first text
/// block's) draws beside that block instead of failing the whole chat
/// with a duplicate key: cards key in their own namespace.
#[test]
fn a_call_named_like_a_text_block_renders_beside_it() {
	let mut t = Transcript::new();
	t.submit("list it", 0, 1_000);
	apply(&mut t, said("Looking."), 1_050);
	apply(
		&mut t,
		json!({"sessionUpdate": "tool_call", "toolCallId": "b0", "title": "Run ls", "kind": "execute",
			"status": "completed", "rawInput": {"command": "ls"}}),
		1_100,
	);
	apply(&mut t, said("Done."), 1_200);
	let nodes = render(&t);
	let card = tool_node(&t, "b0").expect("on screen");
	assert!(at(&nodes, &card).is_some(), "the card is at {card}");
	let rendered = tern_sdk::reconcile::Doc::from_view(tern_sdk::View::new().main(nodes));
	assert_eq!(rendered.err().map(|e| e.to_string()), None);
}

#[test]
fn an_edit_with_a_diff_carries_clawdis_props() {
	let mut t = Transcript::new();
	t.submit("rename b", 0, 1_000);
	let path = "/work/app/src/main.rs";
	apply(
		&mut t,
		json!({
			"sessionUpdate": "tool_call",
			"toolCallId": "toolu_01Edit",
			"title": format!("Edit `{path}`"),
			"kind": "edit",
			"status": "pending",
			"rawInput": {"file_path": path, "old_string": "b", "new_string": "B\nc\nd"},
			"content": [],
			"locations": [{"path": path}],
			"_meta": {"claudeCode": {"toolName": "Edit"}}
		}),
		1_100,
	);
	apply(
		&mut t,
		json!({
			"sessionUpdate": "tool_call_update",
			"toolCallId": "toolu_01Edit",
			"status": "completed",
			"content": [{"type": "diff", "path": path, "oldText": "a\nb\nc\n", "newText": "a\nB\nc\nd\n"}],
			"_meta": {"claudeCode": {"toolName": "Edit", "toolResponse": {"filePath": path}}}
		}),
		1_400,
	);
	let lookup = |_: &str| None;
	let cx = Context {
		cwd:      Path::new("/work/app"),
		now:      1_500,
		terminal: &lookup,
		name:     "Claude Code",
		version:  "",
		logo:     None,
	};
	let main = Main::new().nodes(&t, &cx);
	let tool = find(&main, "tool").expect("a tool node");
	let props = tool.props();
	assert_eq!(props["role"], "omp.tool.edit");
	assert_eq!(props["status"], "done");
	assert_eq!(props["href"], format!("file://{path}"));
	assert_eq!(props["meta"], json!(["+2 −1"]));
}

#[test]
fn a_cancelled_turn_cancels_its_unfinished_tools() {
	let mut t = Transcript::new();
	t.submit("list files", 0, 1_000);
	apply(
		&mut t,
		json!({
			"sessionUpdate": "tool_call",
			"toolCallId": "toolu_01Bash",
			"title": "`ls -la`",
			"kind": "execute",
			"status": "pending",
			"rawInput": {"command": "ls -la", "description": "List files"},
			"_meta": {"claudeCode": {"toolName": "Bash"}}
		}),
		1_100,
	);
	t.end_turn(End::Response(json!({"stopReason": "cancelled"})), 2_000);
	let turn = turn(&t, 1);
	assert_eq!(turn.status, TurnStatus::Interrupted);
	let Block::Tool(tool) = &turn.blocks[0] else {
		panic!("{:?}", turn.blocks[0])
	};
	assert_eq!((tool.name.as_str(), tool.status), ("bash", ToolStatus::Cancelled));
}

#[test]
fn a_rewind_without_a_native_cut_carries_only_prior_dialogue_once() {
	let mut t = Transcript::new();
	let done = || End::Response(json!({"stopReason":"end_turn"}));
	t.submit("first", 0, 1_000);
	for (kind, text) in [("agent_thought_chunk", "private"), ("agent_message_chunk", "reply")] {
		apply(&mut t, json!({"sessionUpdate":kind,"content":{"type":"text","text":text}}), 1_100);
	}
	t.end_turn(done(), 1_200);
	t.submit("replace", 0, 2_000);
	t.end_turn(done(), 2_100);
	t.submit("later", 0, 3_000);
	t.end_turn(done(), 3_100);
	t.start_session(2);
	assert_eq!(t.items().len(), 2);
	let context = brought(&t, usize::MAX);
	assert!(crate::model::assistant_only(&context[0]));
	let [acp::ContentBlock::Text(history)] = &context[..] else {
		panic!("one text: {context:?}")
	};
	assert!(history.text.contains("first") && history.text.contains("reply"));
	for excluded in ["private", "replace", "later", "left out"] {
		assert!(!history.text.contains(excluded));
	}
	t.submit("edited", 0, 4_000);
	t.end_turn(done(), 4_100);
	assert!(brought(&t, usize::MAX).is_empty());
	assert_eq!(t.user_text(2), Some("edited"));
}

/// Antigravity drops what is past 190 KB of a prompt: the newest messages, and
/// the prompt itself.
#[test]
fn a_rewind_of_a_long_chat_carries_its_newest_messages() {
	let mut t = Transcript::new();
	let filler = "\"quoted\"\n".repeat(60);
	for n in 0..400 {
		t.submit(format!("question {n}. {filler}"), 0, 1_000);
		let text = format!("reply {n}. {filler}");
		apply(
			&mut t,
			json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}}),
			1_100,
		);
		t.end_turn(End::Response(json!({"stopReason":"end_turn"})), 1_200);
	}
	let text = carried(&mut t, 128 << 10);
	assert!(text.len() < 132_000, "{} bytes", text.len());
	let at = |what: &str| text.find(what);
	assert!(at("question 398.") < at("reply 398.") && at("reply 398.") < at("question 399."));
	assert!(at("question 399.") < at("reply 399.") && at("question 398.").is_some());
	assert!(at("question 0.").is_none());
	let kept = text.matches("User: ").count() + text.matches("Assistant: ").count();
	assert!(text.contains(&format!("({} older messages are left out.)", 800 - kept)));
	let all = carried(&mut t, usize::MAX);
	assert!(all.contains("question 0.") && !all.contains("left out") && !all.contains("truncated"));
}

/// What the next prompt brings of the kept conversation in `room` bytes of
/// text, to an agent that takes every kind of content.
fn brought(t: &Transcript, room: usize) -> Vec<acp::ContentBlock> {
	let caps = acp::PromptCapabilities::new()
		.image(true)
		.audio(true)
		.embedded_context(true);
	t.rewind_context(&Carry {
		room,
		caps: &caps,
		images: ext::ImageLimits::default(),
		terminal: &|_: &str| None,
	})
}

/// The conversation so far as a new session gets it in `room` bytes.
fn carried(t: &mut Transcript, room: usize) -> String {
	let entries = t.items().len();
	t.start_session(entries);
	match brought(t, room).into_iter().next() {
		Some(acp::ContentBlock::Text(history)) => history.text,
		other => panic!("no text context: {other:?}"),
	}
}

#[test]
fn a_rewind_keeps_both_ends_of_a_message_that_fits_only_in_part() {
	// What JSON quotes in two or six bytes, and characters of several.
	let log = "\"\\\n\r\t\u{8}\u{c}\u{1b} é 漢 🦉".repeat(5_000);
	let paste = format!("Why does this fail? {log} The last line is new.");
	for reply in ["", "a short reply"] {
		let mut t = Transcript::new();
		for (text, reply) in [("old", "an old reply"), (paste.as_str(), reply)] {
			t.submit(text, 0, 1_000);
			if !reply.is_empty() {
				let chunk = json!({"type":"text","text":reply});
				apply(&mut t, json!({"sessionUpdate":"agent_message_chunk","content":chunk}), 1_100);
			}
			t.end_turn(End::Response(json!({"stopReason":"end_turn"})), 1_200);
		}
		for room in (3_000..3_040).chain([60_000]) {
			let text = carried(&mut t, room);
			assert!((room - 100..room + 110).contains(&text.len()), "{} of {room}", text.len());
			assert!(text.contains("(2 older messages are left out.)"));
			assert_eq!(text.contains("Assistant: \"a short reply\""), !reply.is_empty());
			let user = text.lines().find_map(|line| line.strip_prefix("User: "));
			let user: String = serde_json::from_str(user.expect("the paste")).expect("JSON");
			let (start, rest) = user.split_once("<truncated ").expect("a note of the cut");
			let (gone, end) = rest.split_once(" bytes>").expect("how much is gone");
			assert!(start.starts_with("Why does this fail?") && paste.starts_with(start));
			assert!(end.ends_with("The last line is new.") && paste.ends_with(end));
			assert_eq!(start.len() + gone.parse::<usize>().unwrap() + end.len(), paste.len());
		}
		// No room for anything but the note.
		let text = carried(&mut t, 0);
		assert!(!text.contains("User: ") && !text.contains("Assistant: "));
	}
}

#[test]
fn a_new_session_replaces_the_conversation_and_its_title() {
	let mut t = Transcript::new();
	t.session.title = Some("old topic".into());
	t.submit("old question", 0, 1_000);
	apply(
		&mut t,
		json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"old reply"}}),
		1_100,
	);
	t.start_session(0);
	assert!(t.session.title.is_none());
	assert!(matches!(t.get(0), Some(Entry::Welcome)));
	t.submit("new question", 0, 2_000);
	assert_eq!(t.user_text(1), Some("new question"));
	assert!(turn(&t, 2).blocks.is_empty());
	assert_eq!(t.items().len(), 3);
}

#[test]
fn a_refused_prompt_is_taken_back_and_its_resend_streams_into_a_new_turn() {
	let mut t = Transcript::new();
	t.submit("first", 0, 1_000);
	let chunk = |text: &str| json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}});
	apply(&mut t, chunk("one"), 1_100);
	t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 1_200);
	t.submit("second", 0, 2_000);
	t.retract();
	assert_eq!(t.items().len(), 2);
	assert_eq!(t.user_text(0), Some("first"));
	t.submit("second", 0, 3_000);
	apply(&mut t, chunk("two"), 3_100);
	assert_eq!(t.user_text(2), Some("second"));
	assert!(matches!(&turn(&t, 1).blocks[..], [Block::Text(text, _)] if text == "one"));
	let resent = turn(&t, 3);
	assert_eq!(resent.status, TurnStatus::Live);
	assert!(matches!(&resent.blocks[..], [Block::Text(text, _)] if text == "two"));
}

#[test]
fn replayed_user_chunks_rebuild_user_entries() {
	let mut t = Transcript::new();
	let user = |text: &str| json!({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": text}});
	apply(&mut t, user("fix "), 0);
	apply(&mut t, user("the bug"), 0);
	apply(
		&mut t,
		json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Fixed."}}),
		0,
	);
	apply(&mut t, user("thanks"), 0);
	assert_eq!(t.user_text(0), Some("fix the bug"));
	assert_eq!(turn(&t, 1).status, TurnStatus::Done);
	assert_eq!(t.user_text(2), Some("thanks"));
	assert!(t.get(3).is_none());
}

/// A Claude `tool_call` of tool `name` (`_meta.claudeCode.toolName`, the
/// top-level `name`) with `fields` merged in.
fn claude(id: &str, name: &str, fields: Value) -> Value {
	let mut call = json!({
		"sessionUpdate": "tool_call", "toolCallId": id, "name": name,
		"title": name, "kind": "other", "status": "pending", "content": [],
		"_meta": {"claudeCode": {"toolName": name}}
	});
	if let (Some(call), Value::Object(fields)) = (call.as_object_mut(), fields) {
		call.extend(fields);
	}
	call
}

#[test]
fn every_claude_tool_codex_item_and_antigravity_tool_gets_one_canonical_name() {
	let claude_names: &[(&str, &str)] = &[
		("Bash", "bash"),
		("PowerShell", "bash"),
		("BashOutput", "proc"),
		("TaskOutput", "proc"),
		("KillShell", "proc"),
		("Read", "read"),
		("WebFetch", "read"),
		("NotebookRead", "notebook"),
		("NotebookEdit", "notebook"),
		("Edit", "edit"),
		("MultiEdit", "edit"),
		("Write", "write"),
		("Grep", "grep"),
		("Glob", "glob"),
		("LS", "glob"),
		("WebSearch", "web_search"),
		("Agent", "task"),
		("Task", "task"),
		("TodoWrite", "todo"),
		("TaskCreate", "todo"),
		("TaskUpdate", "todo"),
		("TaskList", "todo"),
		("TaskGet", "todo"),
		("ExitPlanMode", "plan_mode"),
		("EnterPlanMode", "plan_mode"),
		("AskUserQuestion", "ask"),
		("Skill", "skill"),
		("SendMessage", "agent_control"),
		("TaskStop", "agent_control"),
		("ListAgents", "agent_control"),
		("Monitor", "agent_control"),
		("compact", "compaction"),
		("ReportFindings", "tool"),
		("ListMcpResources", "tool"),
		("mcp__github__create_issue", "mcp__github__create_issue"),
	];
	let mut cases: Vec<(String, Vec<Value>, String)> = claude_names
		.iter()
		.map(|&(name, want)| {
			let id = format!("toolu_{name}");
			(id.clone(), vec![claude(&id, name, json!({}))], want.to_owned())
		})
		.collect();
	let codex: Vec<(&str, Vec<Value>, &str)> = vec![
		(
			"item_term",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_term","name":"exec_command","kind":"execute","title":"npm test","status":"in_progress","content":[{"type":"terminal","terminalId":"item_term"}],"rawInput":{"command":"npm test","cwd":"/work/repo"},"_meta":{"terminal_info":{"cwd":"/work/repo","terminal_id":"item_term"}}}),
			],
			"bash",
		),
		(
			"item_shell",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_shell","kind":"execute","title":"ls","status":"in_progress","content":[{"type":"terminal","terminalId":"item_shell"}],"rawInput":{"command":"ls","cwd":"/w"}}),
			],
			"bash",
		),
		(
			"item_stdin",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_stdin","name":"write_stdin","kind":"execute","title":"python","status":"in_progress","content":[{"type":"terminal","terminalId":"item_stdin"}]}),
			],
			"proc",
		),
		(
			"item_read",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_read","kind":"read","title":"Read file 'src/lib.rs'","status":"in_progress","locations":[{"path":"src/lib.rs"}]}),
				json!({"sessionUpdate":"tool_call_update","toolCallId":"item_read","name":"exec_command","status":"completed","content":[{"type":"content","content":{"type":"text","text":"pub fn main() {}\n"}}],"rawOutput":{"exit_code":0}}),
			],
			"read",
		),
		(
			"item_ls",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_ls","kind":"read","title":"List files in 'src'","status":"in_progress","locations":[{"path":"src"}]}),
				json!({"sessionUpdate":"tool_call_update","toolCallId":"item_ls","name":"exec_command","status":"completed","rawOutput":{"exit_code":0}}),
			],
			"glob",
		),
		(
			"item_search",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_search","kind":"search","title":"Search for 'todo' in src","status":"in_progress"}),
				json!({"sessionUpdate":"tool_call_update","toolCallId":"item_search","name":"exec_command","status":"completed","rawOutput":{"exit_code":0}}),
			],
			"grep",
		),
		(
			"item_patch",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_patch","title":"Editing files","kind":"edit","status":"in_progress","content":[{"type":"diff","oldText":"fn a() {}\n","newText":"fn a() { 1 }\n","path":"/work/repo/src/a.rs","_meta":{"kind":"update"}}]}),
				json!({"sessionUpdate":"tool_call_update","toolCallId":"item_patch","status":"completed"}),
			],
			"edit",
		),
		(
			"item_add",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_add","title":"Editing files","kind":"edit","status":"in_progress","content":[{"type":"diff","oldText":null,"newText":"x\n","path":"/work/repo/new.rs","_meta":{"kind":"add"}}]}),
			],
			"write",
		),
		(
			"item_delete",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_delete","title":"Editing files","kind":"edit","status":"in_progress","content":[{"type":"diff","oldText":"x\n","newText":"","path":"/work/repo/old.rs","_meta":{"kind":"delete"}}]}),
			],
			"edit",
		),
		(
			"item_mcp",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_mcp","kind":"execute","title":"mcp.github.search_issues","status":"in_progress","rawInput":{"server":"github","tool":"search_issues","arguments":{"q":"is:open"}},"_meta":{"is_mcp_tool_call":true}}),
			],
			"mcp__github__search_issues",
		),
		(
			"item_dyn",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_dyn","name":"open","kind":"execute","title":"open","status":"in_progress","rawInput":{"arguments":{"url":"https://example.com"}}}),
			],
			"tool",
		),
		(
			"item_web",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_web","kind":"search","title":"Web search: codex","status":"in_progress","rawInput":{"type":"webSearch","id":"item_web","query":"codex","action":{"type":"search","query":"codex"}}}),
			],
			"web_search",
		),
		(
			"item_web_history",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_web_history","kind":"search","title":"Open page: https://x.dev","status":"completed","rawInput":{"query":"","action":{"type":"openPage","url":"https://x.dev"}}}),
			],
			"web_search",
		),
		(
			"item_image",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_image","name":"view_image","kind":"read","title":"View Image /work/repo/shot.png","status":"completed","content":[{"type":"content","content":{"type":"resource_link","name":"/work/repo/shot.png","uri":"/work/repo/shot.png"}}],"locations":[{"path":"/work/repo/shot.png"}],"rawInput":{"path":"/work/repo/shot.png"}}),
			],
			"read",
		),
		(
			"item_gen",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_gen","kind":"other","title":"Image generation","status":"in_progress","rawInput":{"id":"item_gen"}}),
			],
			"tool",
		),
		(
			"item_collab",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_collab","kind":"other","title":"spawnAgent","status":"in_progress","rawInput":{"prompt":"Audit","senderThreadId":"thr_01","receiverThreadIds":["thr_02"],"agentsStates":{},"model":"gpt-5","reasoningEffort":"medium","status":"inProgress"}}),
			],
			"task",
		),
		(
			"item_sub",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_sub","kind":"other","title":"Start subagent fixer","status":"in_progress","rawInput":{"agentThreadId":"thr_09","agentPath":"/root/fixer","activityKind":"start"}}),
			],
			"task",
		),
		(
			"item_compact",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"item_compact","title":"Compact conversation","kind":"think","status":"in_progress"}),
				json!({"sessionUpdate":"tool_call_update","toolCallId":"item_compact","title":"Compact conversation","status":"completed"}),
			],
			"compaction",
		),
		(
			"guardian_assessment:rev_01",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"guardian_assessment:rev_01","kind":"think","title":"Guardian Review","status":"in_progress","rawInput":{"reviewId":"rev_01","action":{"type":"command","command":"curl x"}}}),
			],
			"review",
		),
		(
			"mcp_startup.fs.u1",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"mcp_startup.fs.u1","kind":"other","title":"mcp__fs__startup","status":"failed","content":[{"type":"content","content":{"type":"text","text":"MCP server `fs` failed to start: boom"}}]}),
			],
			"mcp__fs__startup",
		),
		(
			"fuzzyFileSearch.s1",
			vec![
				json!({"sessionUpdate":"tool_call","toolCallId":"fuzzyFileSearch.s1","kind":"search","title":"Search for 'main'","status":"in_progress","locations":[{"path":"/work/repo/src/main.rs"}],"rawInput":{"query":"main"}}),
			],
			"find",
		),
	];
	cases.extend(
		codex
			.into_iter()
			.map(|(id, updates, want)| (id.to_owned(), updates, want.to_owned())),
	);
	let antigravity = [
		("run_command", "bash"),
		("manage_task", "proc"),
		("read_file", "read"),
		("edit_file", "edit"),
		("write_file", "write"),
		("search_web", "web_search"),
		("invoke_subagent", "task"),
		("send_message", "agent_control"),
		("manage_subagents", "agent_control"),
		("define_subagent", "tool"),
	];
	cases.extend(antigravity.map(|(name, want)| {
		let id = format!("call_{name}");
		let call = json!({"sessionUpdate":"tool_call","toolCallId":id,"name":name,"kind":"other",
			"title":format!("Run {name}"),"status":"in_progress","rawInput":{}});
		(id, vec![call], want.to_owned())
	}));
	cases.push((
		"call_mcp".to_owned(),
		vec![json!({"sessionUpdate":"tool_call","toolCallId":"call_mcp","name":"call_mcp_tool",
			"kind":"execute","title":"MCP Tool hindsight_recall","status":"in_progress",
			"rawInput":{"Arguments":{"query":"retry"},"ServerName":"hindsight",
				"ToolName":"hindsight_recall"}})],
		"mcp__hindsight__hindsight_recall".to_owned(),
	));
	let mut wrong = Vec::new();
	for (id, updates, want) in cases {
		let mut t = Transcript::new();
		t.submit("go", 0, 1_000);
		for update in updates {
			apply(&mut t, update, 1_100);
		}
		let got = t.tool(&id).map(|tool| tool.name.clone());
		if got.as_deref() != Some(want.as_str()) {
			wrong.push(format!("{id}: want {want}, got {got:?}"));
		}
	}
	assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_claude_agents_child_calls_nest_under_it() {
	let mut t = Transcript::new();
	t.submit("find the bug", 0, 1_000);
	let parent = json!({"parentToolUseId": "toolu_09A"});
	apply(
		&mut t,
		claude(
			"toolu_09A",
			"Agent",
			json!({"kind": "think", "title": "Find auth bug", "rawInput": {"description": "Find auth bug", "prompt": "Locate the token refresh bug", "subagent_type": "Explore"}}),
		),
		1_100,
	);
	let mut read = claude(
		"toolu_09C",
		"Read",
		json!({"kind": "read", "rawInput": {"file_path": "/work/app/src/auth.ts"}, "locations": [{"path": "/work/app/src/auth.ts", "line": 1}]}),
	);
	read["_meta"]["claudeCode"]["parentToolUseId"] = parent["parentToolUseId"].clone();
	apply(&mut t, read, 1_200);
	let mut grep =
		claude("toolu_09D", "Grep", json!({"kind": "search", "rawInput": {"pattern": "refresh"}}));
	grep["_meta"]["claudeCode"]["parentToolUseId"] = parent["parentToolUseId"].clone();
	apply(&mut t, grep, 1_300);
	apply(
		&mut t,
		json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "The refresh path drops the lock"}, "_meta": {"claudeCode": {"parentToolUseId": "toolu_09A"}}}),
		1_400,
	);
	let rev = t.items()[1].rev;
	apply(
		&mut t,
		json!({"sessionUpdate": "tool_call_update", "toolCallId": "toolu_09C", "status": "completed", "_meta": {"claudeCode": {"toolName": "Read"}}}),
		1_500,
	);
	assert!(t.items()[1].rev > rev, "a child's change rebuilds the parent's entry");

	let turn = turn(&t, 1);
	assert!(
		matches!(&turn.blocks[..], [Block::Tool(tool)] if tool.id == "toolu_09A"),
		"children aren't blocks and the subagent's text isn't the turn's: {:?}",
		turn.blocks
	);
	let agent = t.tool("toolu_09A").expect("the agent call");
	assert_eq!(agent.children, ["toolu_09C", "toolu_09D"]);
	assert_eq!(agent.said, "The refresh path drops the lock");
	let child = t.tool("toolu_09C").expect("the child call");
	assert_eq!((child.name.as_str(), child.parent.as_deref()), ("read", Some("toolu_09A")));
	assert_eq!(child.status, ToolStatus::Done);
	assert_eq!(t.tool("toolu_09D").map(|c| c.name.as_str()), Some("grep"));

	let lookup = |_: &str| None;
	let cx = Context {
		cwd:      Path::new("/work/app"),
		now:      2_000,
		terminal: &lookup,
		name:     "Claude Code",
		version:  "",
		logo:     None,
	};
	let main = Main::new().nodes(&t, &cx);
	let keys = main
		.child_nodes()
		.iter()
		.filter(|n| n.kind() == "tool")
		.map(|n| n.props()["key"].clone())
		.collect::<Vec<_>>();
	assert_eq!(keys, [json!("tool:toolu_09A")], "the subagent's calls nest in its card");
}

#[test]
fn a_codex_collab_threads_updates_land_under_its_call() {
	let mut t = Transcript::new();
	t.submit("audit", 0, 1_000);
	apply(
		&mut t,
		json!({"sessionUpdate":"tool_call","toolCallId":"item_0009","kind":"other","title":"spawnAgent","status":"in_progress","rawInput":{"prompt":"Audit the parser","senderThreadId":"thr_01","receiverThreadIds":["thr_02"],"agentsStates":{"thr_02":{"status":"pendingInit"}},"model":"gpt-5","reasoningEffort":"medium","status":"inProgress"}}),
		1_100,
	);
	let update = |v: Value| serde_json::from_value::<acp::SessionUpdate>(v).expect("valid update");
	let child = json!({"sessionUpdate":"tool_call","toolCallId":"item_c1","kind":"read","title":"Read file 'parser.rs'","status":"in_progress","locations":[{"path":"parser.rs"}]});
	assert!(t.apply_thread("thr_02", update(child.clone()), 1_200, &mut |_, _| None));
	let said = json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Parser looks fine."}});
	assert!(t.apply_thread("thr_02", update(said), 1_300, &mut |_, _| None));
	assert!(!t.apply_thread("thr_99", update(child), 1_400, &mut |_, _| None));
	let collab = t.tool("item_0009").expect("the collab call");
	assert_eq!(collab.name, "task");
	assert_eq!(collab.children, ["item_c1"]);
	assert_eq!(collab.said, "Parser looks fine.");
	assert_eq!(turn(&t, 1).blocks.len(), 1);
}

#[test]
fn updates_patch_the_call_and_merge_its_meta() {
	let mut t = Transcript::new();
	t.submit("test", 0, 1_000);
	for (update, at) in [
		(
			json!({"sessionUpdate":"tool_call","toolCallId":"item_0001","name":"exec_command","kind":"execute","title":"npm test","status":"in_progress","content":[{"type":"terminal","terminalId":"item_0001"}],"rawInput":{"command":"npm test","cwd":"/work/repo"},"_meta":{"terminal_info":{"cwd":"/work/repo","terminal_id":"item_0001"}}}),
			1_100,
		),
		(
			json!({"sessionUpdate":"tool_call_update","toolCallId":"item_0001","_meta":{"terminal_output":{"data":"> vitest\n","terminal_id":"item_0001"}}}),
			1_200,
		),
		(
			json!({"sessionUpdate":"tool_call_update","toolCallId":"item_0001","_meta":{"terminal_output":{"data":"PASS\n","terminal_id":"item_0001"}}}),
			1_300,
		),
		(
			json!({"sessionUpdate":"tool_call_update","toolCallId":"item_0001","name":"exec_command","status":"completed","_meta":{"terminal_exit":{"exit_code":0,"signal":null,"terminal_id":"item_0001"}}}),
			1_400,
		),
	] {
		apply(&mut t, update, at);
	}
	let tool = t.tool("item_0001").expect("the call");
	assert_eq!((tool.name.as_str(), tool.title.as_str()), ("bash", "npm test"));
	assert_eq!(tool.raw_input, Some(json!({"command": "npm test", "cwd": "/work/repo"})));
	assert_eq!(tool.content.len(), 1, "an update without content keeps it");
	assert_eq!((tool.status, tool.took), (ToolStatus::Done, Some(300)));
	let term = tool.term.as_ref().expect("terminal output");
	assert_eq!((term.output.as_str(), term.exit), ("> vitest\nPASS\n", Some(0)));
	assert!(tool.meta.get("terminal_output").is_none());
	assert!(tool.meta.contains_key("terminal_exit") && tool.meta.contains_key("terminal_info"));

	let path = "/work/app/src/a.ts";
	for (update, at) in [
		(
			claude(
				"toolu_03E",
				"Edit",
				json!({"kind": "edit", "rawInput": {"file_path": path, "old_string": "1", "new_string": "2"}}),
			),
			2_000,
		),
		(
			json!({"sessionUpdate":"tool_call_update","toolCallId":"toolu_03E","status":"completed","rawOutput":"updated","_meta":{"claudeCode":{"toolName":"Edit"}}}),
			2_100,
		),
		(
			json!({"sessionUpdate":"tool_call_update","toolCallId":"toolu_03E","_meta":{"claudeCode":{"toolName":"Edit","toolResponse":{"filePath":path,"structuredPatch":[]}}}}),
			2_200,
		),
		(
			json!({"sessionUpdate":"tool_call_update","toolCallId":"toolu_03E","_meta":{"claudeCode":{"toolName":"Edit"}}}),
			2_300,
		),
	] {
		apply(&mut t, update, at);
	}
	let edit = t.tool("toolu_03E").expect("the edit");
	assert_eq!(edit.raw_output, Some(json!("updated")));
	assert_eq!(edit.raw_input.as_ref().and_then(|i| i.get("file_path")), Some(&json!(path)));
	let claude = &edit.meta["claudeCode"];
	assert_eq!(claude["toolName"], "Edit");
	assert_eq!(claude["toolResponse"]["filePath"], path, "toolResponse outlives later updates");
}

#[test]
fn notices_keep_their_order_and_map_severity_to_tone() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	let notice = |severity: &str, title: &str, description: Value| json!({"sessionUpdate": "notice", "severity": severity, "title": title, "description": description});
	apply(
		&mut t,
		notice(
			"warning",
			"Fast mode turned off",
			json!("Fast mode is not available for this model."),
		),
		1_100,
	);
	apply(&mut t, said("Carrying on."), 1_200);
	apply(
		&mut t,
		notice("info", "Model rerouted", json!("Switched from gpt-5 to gpt-5-mini (capacity).")),
		1_300,
	);
	apply(&mut t, notice("error", "Hook failed", Value::Null), 1_400);
	apply(&mut t, notice("critical", "Something new", json!("  ")), 1_500);
	let got: Vec<_> = turn(&t, 1)
		.blocks
		.iter()
		.map(|b| match b {
			Block::Notice(n) => (Some(n.tone), n.title.clone(), n.description.is_some()),
			Block::Text(text, _) => (None, text.clone(), false),
			other => panic!("{other:?}"),
		})
		.collect();
	assert_eq!(got, [
		(Some(Tone::Warning), "Fast mode turned off".to_owned(), true),
		(None, "Carrying on.".to_owned(), false),
		(Some(Tone::Info), "Model rerouted".to_owned(), true),
		(Some(Tone::Error), "Hook failed".to_owned(), false),
		(Some(Tone::Info), "Something new".to_owned(), false),
	]);
	let nodes = render(&t);
	let keys: stencil_hash::HashSet<&str> = nodes
		.iter()
		.filter_map(|n| n.props()["key"].as_str())
		.collect();
	assert_eq!(keys.len(), nodes.len(), "a notice opening the turn keys apart from its reply");
	let shown = with_role_in(&nodes, "omp.notice.agent");
	assert_eq!(shown.len(), 4);
	let warning = shown
		.iter()
		.find(|n| n.props()["tone"] == "warning")
		.expect("the warning");
	assert_eq!(warning.child_nodes().len(), 2, "head and description");
	// A warning's icon and title wear its tone; the description is muted
	// body text; an info notice stays quiet.
	let parts = |n: &Node<Msg>| {
		let head = &n.child_nodes()[0];
		let [icon, title] = head.child_nodes() else {
			panic!("the head is the icon and the title")
		};
		(icon.props().get("tone").cloned(), title.props()["spans"][0].get("s").cloned())
	};
	assert_eq!(parts(warning), (Some(json!("warning")), Some(json!("warning"))));
	let body = &warning.child_nodes()[1];
	assert_eq!((body.kind(), body.props()["tone"].clone()), ("md", json!("muted")));
	assert_eq!(body.props()["text"], "Fast mode is not available for this model.");
	let error = shown
		.iter()
		.find(|n| n.props()["tone"] == "error")
		.expect("the error");
	assert_eq!(parts(error), (Some(json!("error")), Some(json!("error"))));
	let info = shown
		.iter()
		.find(|n| n.props()["tone"] == "info")
		.expect("an info notice");
	assert_eq!(parts(info), (None, None));
}

#[test]
fn compaction_updates_patch_one_block_and_turn_end_cancels_a_running_one() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	let update = |fields: Value| {
		let mut u = json!({"sessionUpdate": "compaction_update"});
		if let (Some(u), Value::Object(fields)) = (u.as_object_mut(), fields) {
			u.extend(fields);
		}
		u
	};
	let chunk = |id: &str, text: &str| json!({"sessionUpdate": "compaction_summary_chunk", "compactionId": id, "content": {"type": "text", "text": text}});
	let compaction = |t: &Transcript, id: &str| {
		let found: Vec<_> = t
			.items()
			.iter()
			.filter_map(|item| match &item.entry {
				Entry::Turn(turn) => Some(turn),
				_ => None,
			})
			.flat_map(|turn| &turn.blocks)
			.filter_map(|b| match b {
				Block::Compaction(c) if c.id == id => Some(c.clone()),
				_ => None,
			})
			.collect();
		assert_eq!(found.len(), 1, "one block per compaction");
		found.into_iter().next().expect("the compaction")
	};

	apply(&mut t, update(json!({"compactionId": "cmp_01", "status": "in_progress"})), 1_100);
	apply(&mut t, chunk("cmp_01", "Goal: finish "), 1_200);
	apply(&mut t, chunk("cmp_01", "the parser."), 1_300);
	let c = compaction(&t, "cmp_01");
	assert_eq!(
		(c.status, c.summary.as_str(), c.took),
		(CompactionStatus::Running, "Goal: finish the parser.", None)
	);
	apply(&mut t, update(json!({"compactionId": "cmp_01", "status": "completed"})), 1_600);
	let c = compaction(&t, "cmp_01");
	assert_eq!(
		(c.status, c.summary.as_str(), c.took),
		(CompactionStatus::Done, "Goal: finish the parser.", Some(500))
	);
	apply(
		&mut t,
		update(
			json!({"compactionId": "cmp_01", "status": "completed", "summary": [{"type": "text", "text": "Keep the v1 API."}]}),
		),
		1_700,
	);
	assert_eq!(compaction(&t, "cmp_01").summary, "Keep the v1 API.");
	apply(
		&mut t,
		update(json!({"compactionId": "cmp_01", "status": "other_thing", "summary": []})),
		1_800,
	);
	let c = compaction(&t, "cmp_01");
	assert_eq!(
		(c.status, c.summary.as_str()),
		(CompactionStatus::Done, ""),
		"[] clears, an unknown status keeps"
	);

	apply(
		&mut t,
		update(
			json!({"compactionId": "cmp_02", "status": "failed", "error": "context still too large"}),
		),
		1_900,
	);
	apply(&mut t, update(json!({"compactionId": "cmp_02", "status": "failed"})), 1_950);
	assert_eq!(compaction(&t, "cmp_02").error.as_deref(), Some("context still too large"));
	apply(
		&mut t,
		update(json!({"compactionId": "cmp_02", "status": "failed", "error": null})),
		1_960,
	);
	assert_eq!(compaction(&t, "cmp_02").error, None);

	apply(&mut t, update(json!({"compactionId": "cmp_03", "status": "in_progress"})), 2_000);
	t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 2_500);
	let c = compaction(&t, "cmp_03");
	assert_eq!((c.status, c.took), (CompactionStatus::Cancelled, Some(500)));
	assert_eq!(compaction(&t, "cmp_01").status, CompactionStatus::Done);

	// Done with a summary folds (collapsed by default), without one it
	// doesn't.
	apply(
		&mut t,
		update(
			json!({"compactionId": "cmp_01", "status": "completed", "summary": [{"type": "text", "text": "Keep the v1 API."}]}),
		),
		3_000,
	);
	let nodes = render(&t);
	let done = at(&nodes, "main.cmp_01/compaction").expect("the compaction section");
	assert_eq!(done.props()["role"], "omp.compaction");
	assert_eq!(
		(done.props()["collapsible"].clone(), done.props()["collapsed"].clone()),
		(json!(true), json!(true))
	);
	assert_eq!(with_role(done, "omp.compaction.caption").len(), 1);
	let rev = t.items()[1].rev;
	t.toggle("cmp_01/compaction", false);
	assert!(t.items()[1].rev > rev, "the fold rebuilds the compaction's turn");
	assert_eq!(t.fold("cmp_01/compaction"), Some(false));
	let failed = at(&nodes, "main.cmp_02/compaction").expect("the failed compaction");
	assert_eq!(failed.props()["tone"], "error");
	assert!(failed.props().get("collapsible").is_none());
}

#[test]
fn ctrl_o_opens_every_fold_until_pressed_again_and_ctrl_t_folds_the_to_do_list() {
	let mut t = Transcript::new();
	assert!(!t.toggle_todos(), "no to-do list yet");
	t.submit("go", 0, 1_000);
	let compaction = |fields: Value| {
		let mut u = json!({"sessionUpdate": "compaction_update", "compactionId": "c1"});
		if let (Some(u), Value::Object(fields)) = (u.as_object_mut(), fields) {
			u.extend(fields);
		}
		u
	};
	apply(&mut t, compaction(json!({"status": "in_progress"})), 1_100);
	apply(
		&mut t,
		json!({"sessionUpdate": "compaction_summary_chunk", "compactionId": "c1", "content": {"type": "text", "text": "Keep the v1 API."}}),
		1_150,
	);
	apply(
		&mut t,
		compaction(
			json!({"status": "completed", "summary": [{"type": "text", "text": "Keep the v1 API."}]}),
		),
		1_200,
	);
	apply(
		&mut t,
		json!({"sessionUpdate": "plan", "entries": [{"content": "v1", "priority": "low", "status": "pending"}]}),
		1_300,
	);
	let collapsed = |t: &Transcript| {
		let nodes = render(t);
		at(&nodes, "main.c1/compaction")
			.expect("the compaction")
			.props()["collapsed"]
			.clone()
	};
	assert_eq!(collapsed(&t), json!(true), "a done summary folds by default");
	let rev = t.items()[1].rev;
	assert!(t.expand_all());
	assert!(t.items()[1].rev > rev, "every entry draws again");
	assert_eq!(collapsed(&t), json!(false));
	t.toggle("c1/compaction", true);
	assert_eq!(collapsed(&t), json!(true), "the user's fold wins");
	assert!(!t.expand_all());
	assert_eq!(t.fold("c1/compaction"), None, "back to the defaults");
	assert_eq!(collapsed(&t), json!(true));

	let todos = format!("plan-{}", t.items()[1].id);
	assert!(t.toggle_todos());
	assert_eq!(t.fold(&todos), Some(true));
	assert!(t.toggle_todos());
	assert_eq!(t.fold(&todos), Some(false));
}

/// A running compaction without a summary is a bare divider (no fold, no
/// body); its streamed summary shows open under it; done, it folds.
#[test]
fn a_running_compaction_shows_its_summary_only_once_it_streams() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	apply(
		&mut t,
		json!({"sessionUpdate": "compaction_update", "compactionId": "cmp_s", "status": "in_progress"}),
		1_100,
	);
	let nodes = render(&t);
	let c = at(&nodes, "main.cmp_s/compaction").expect("the compaction");
	assert!(c.props().get("collapsible").is_none() && c.props().get("collapsed").is_none());
	assert_eq!(c.child_nodes().len(), 1, "only the head");

	apply(
		&mut t,
		json!({"sessionUpdate": "compaction_summary_chunk", "compactionId": "cmp_s", "content": {"type": "text", "text": "Goal: ship."}}),
		1_200,
	);
	let nodes = render(&t);
	let c = at(&nodes, "main.cmp_s/compaction").expect("the compaction");
	assert_eq!(
		(c.props()["collapsible"].clone(), c.props()["collapsed"].clone()),
		(json!(true), json!(false)),
		"open while it streams"
	);
	let summary = at(&nodes, "main.cmp_s/compaction.summary").expect("the summary");
	assert_eq!(
		(summary.props()["text"].clone(), summary.props()["stream"].clone()),
		(json!("Goal: ship."), json!(true))
	);

	apply(
		&mut t,
		json!({"sessionUpdate": "compaction_update", "compactionId": "cmp_s", "status": "completed"}),
		1_300,
	);
	let nodes = render(&t);
	let c = at(&nodes, "main.cmp_s/compaction").expect("the compaction");
	assert_eq!(c.props()["collapsed"], true, "done folds");
	let summary = at(&nodes, "main.cmp_s/compaction.summary").expect("the summary");
	assert!(summary.props().get("stream").is_none());
}

#[test]
fn a_steer_splits_the_live_turn_and_earlier_calls_still_update() {
	let mut t = Transcript::new();
	t.submit("fix the build", 0, 1_000);
	apply(&mut t, said("Looking."), 1_100);
	let bash = |id: &str, command: &str| {
		claude(id, "Bash", json!({"kind": "execute", "rawInput": {"command": command}}))
	};
	apply(&mut t, bash("toolu_A", "cargo build"), 1_200);
	apply(&mut t, bash("toolu_B", "cargo test"), 1_250);
	t.steer("use the staging database instead", 0, 1_300);
	apply(&mut t, said("Switching."), 1_400);
	apply(
		&mut t,
		json!({"sessionUpdate": "tool_call_update", "toolCallId": "toolu_A", "status": "completed"}),
		1_500,
	);
	t.end_turn(
		End::Response(json!({"stopReason": "end_turn", "usage": {"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}})),
		2_000,
	);

	assert_eq!(t.user_text(2), Some("use the staging database instead"));
	let first = turn(&t, 1);
	assert_eq!((first.status, first.usage), (TurnStatus::Done, None));
	let [Block::Text(text, _), Block::Tool(a), Block::Tool(b)] = &first.blocks[..] else {
		panic!("{:?}", first.blocks)
	};
	assert_eq!(text, "Looking.");
	assert_eq!((a.status, a.took), (ToolStatus::Done, Some(300)), "the early call took its update");
	assert_eq!(b.status, ToolStatus::Error, "turn end settles the early segment too");
	let last = turn(&t, 3);
	assert!(matches!(&last.blocks[..], [Block::Text(text, _)] if text == "Switching."));
	assert_eq!((last.took, last.usage.map(|u| u.total)), (Some(1_000), Some(15)));
	assert!(t.get(4).is_none());

	let nodes = render(&t);
	assert_eq!(with_role_in(&nodes, "omp.turn.usage").len(), 1);
	let last = nodes.last().expect("blocks");
	assert_eq!(with_role(last, "omp.turn.usage").len(), 1, "the whole turn's, at its end");
}

/// Tern's work fold reads a turn's steps among `main`'s blocks: a turn lays
/// out as omp's do, its calls between its replies and stamped with their
/// start, and the ended turn's footer, which tells the fold its work is
/// over, closes it in a reply of its own after trailing calls.
#[test]
fn a_turns_calls_are_blocks_of_main_between_its_replies() {
	let mut t = Transcript::new();
	t.submit("fix the build", 0, 1_000);
	let thought = json!({"sessionUpdate": "agent_thought_chunk",
		"content": {"type": "text", "text": "Where does it fail?"}});
	apply(&mut t, thought, 1_100);
	apply(&mut t, said("Looking."), 1_200);
	let bash = |id: &str, command: &str| {
		claude(id, "Bash", json!({"kind": "execute", "rawInput": {"command": command}}))
	};
	apply(&mut t, bash("toolu_A", "cargo build"), 1_300);
	apply(&mut t, bash("toolu_B", "cargo test"), 1_400);
	let roles = |nodes: &[Node<Msg>]| -> Vec<String> {
		nodes
			.iter()
			.map(|n| {
				n.props()
					.get("role")
					.and_then(Value::as_str)
					.unwrap_or_default()
					.to_owned()
			})
			.collect()
	};
	let nodes = render(&t);
	assert_eq!(roles(&nodes), ["omp.user", "omp.assistant", "omp.tool.bash", "omp.tool.bash"]);
	assert_eq!(nodes[1].props()["at"], 1_100, "the reply began with its thought");
	assert_eq!(nodes[3].props()["at"], 1_400);
	let text = at(&nodes, &format!("main.e{}-0.b1", t.items()[1].id)).expect("the text");
	assert!(text.props().get("stream").is_none(), "the calls after it ended it");

	t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 2_000);
	let nodes = render(&t);
	assert_eq!(roles(&nodes), [
		"omp.user",
		"omp.assistant",
		"omp.tool.bash",
		"omp.tool.bash",
		"omp.assistant"
	]);
	let end = nodes.last().expect("the turn's end");
	assert_eq!(roles(end.child_nodes()), ["omp.turn.usage"]);
}

#[test]
fn a_steer_before_any_output_or_without_a_turn_is_only_a_user_card() {
	let mut t = Transcript::new();
	t.steer("hello", 0, 500);
	assert_eq!(t.user_text(0), Some("hello"));
	assert!(t.get(1).is_none());

	t.submit("go", 0, 1_000);
	t.steer("and quickly", 0, 1_050);
	assert_eq!((t.user_text(1), t.user_text(2)), (Some("go"), Some("and quickly")));
	apply(&mut t, said("On it."), 1_100);
	t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 1_200);
	let turn = turn(&t, 3);
	assert_eq!((turn.status, turn.took), (TurnStatus::Done, Some(200)));
	assert!(matches!(&turn.blocks[..], [Block::Text(text, _)] if text == "On it."));
	assert!(t.get(4).is_none());
}

#[test]
fn rewinding_an_early_steer_keeps_the_prompt_before_it() {
	let mut t = Transcript::new();
	let done = || End::Response(json!({"stopReason": "end_turn"}));
	t.submit("first", 0, 1_000);
	let answer = json!({"sessionUpdate": "agent_message_chunk", "messageId": "m1",
		"content": {"type": "text", "text": "One"}});
	apply(&mut t, answer, 1_100);
	t.end_turn(done(), 1_200);
	t.submit("second", 0, 2_000);
	t.steer("third", 0, 2_050);
	apply(&mut t, said("Two."), 2_100);
	t.end_turn(done(), 2_200);
	assert_eq!((t.user_text(2), t.user_text(3)), (Some("second"), Some("third")));
	assert!(matches!(t.rewind_point(2, true, Some(Cut::Turn)), Some(Rewind::At(_))));
	assert_eq!(t.rewind_point(3, true, Some(Cut::Turn)), Some(Rewind::WithContext(3)));
}
#[test]
fn a_steer_keeps_its_images() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	apply(&mut t, said("On it."), 1_100);
	t.steer_user(User::live(String::new(), vec![Some("blob".into()), None], 1_200));
	assert!(
		matches!(t.get(2), Some(Entry::User(user)) if user.text.is_empty() && user.images == 2 && user.blobs == ["blob"]),
		"{:?}",
		t.get(2)
	);
}

/// A refused prompt that was steered before any output: the prompt, the
/// steer and the turn all go, so its resend shows once.
#[test]
fn retract_after_an_early_steer_takes_back_the_whole_submission() {
	let mut t = Transcript::new();
	t.submit("first", 0, 1_000);
	apply(
		&mut t,
		claude("toolu_old", "Bash", json!({"kind": "execute", "rawInput": {"command": "ls"}})),
		1_100,
	);
	t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 1_200);
	t.submit("A", 0, 2_000);
	t.steer("B", 0, 2_050);
	assert_eq!((t.user_text(2), t.user_text(3)), (Some("A"), Some("B")));
	t.retract();
	assert_eq!(t.items().len(), 2, "{:?}", t.items());
	assert_eq!(t.user_text(0), Some("first"));
	assert_eq!(t.tool("toolu_old").map(|tool| tool.id.as_str()), Some("toolu_old"));

	t.submit("A", 0, 3_000);
	apply(&mut t, said("Done."), 3_100);
	let prompts: Vec<_> = (0..t.items().len())
		.filter_map(|i| t.user_text(i))
		.collect();
	assert_eq!(prompts, ["first", "A"]);
	assert!(matches!(&turn(&t, 3).blocks[..], [Block::Text(text, _)] if text == "Done."));
}

/// A refused prompt whose turn split at a steer: its segments, calls,
/// compactions and subagents go; what followed the turn stays, its
/// indices moved.
#[test]
fn retract_after_a_split_steer_keeps_indices_right() {
	let mut t = Transcript::new();
	t.submit("A", 0, 1_000);
	apply(
		&mut t,
		claude("toolu_A", "Bash", json!({"kind": "execute", "rawInput": {"command": "ls"}})),
		1_100,
	);
	t.subagent(None, spawned("sub1", "Helper", "Help", None), 1_150);
	t.steer("B", 0, 1_200);
	apply(
		&mut t,
		json!({"sessionUpdate": "compaction_update", "compactionId": "cmp_r", "status": "in_progress"}),
		1_300,
	);
	let notice = t.notice(Tone::Info, "Sign in to continue");
	assert_eq!(notice, 4);
	t.retract();
	assert_eq!(t.items().len(), 1);
	assert!(matches!(t.get(0), Some(Entry::Notice { .. })));
	assert!(t.tool("toolu_A").is_none() && t.tool("sub1").is_none());
	assert!(t.subagents().is_empty());
	assert!(!thread(&mut t, "sub1", said("late"), 1_400));

	t.submit("A", 0, 2_000);
	apply(
		&mut t,
		json!({"sessionUpdate": "compaction_update", "compactionId": "cmp_r", "status": "in_progress"}),
		2_100,
	);
	apply(
		&mut t,
		claude("toolu_A", "Bash", json!({"kind": "execute", "rawInput": {"command": "ls"}})),
		2_200,
	);
	let resent = turn(&t, 2);
	assert!(
		matches!(&resent.blocks[..], [Block::Compaction(c), Block::Tool(tool)] if c.id == "cmp_r" && tool.id == "toolu_A"),
		"{:?}",
		resent.blocks
	);
}

#[test]
fn the_quota_feeds_the_usage_title() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	let count = |total: u64| json!({"totalTokens": total, "inputTokens": 1200, "cachedInputTokens": 8000, "cachedWriteTokens": 0, "outputTokens": 340, "reasoningOutputTokens": 0});
	t.end_turn(
		End::Response(json!({
			"stopReason": "end_turn",
			"usage": {"inputTokens": 1200, "outputTokens": 340, "cachedReadTokens": 8000, "cachedWriteTokens": 0, "totalTokens": 9540},
			"_meta": {"quota": {"token_count": count(9540), "model_usage": [
				{"model": "claude-sonnet-4-5", "token_count": count(9000)},
				{"model": "claude-haiku-4-5", "token_count": count(540)}
			]}}
		})),
		3_000,
	);
	let quota = turn(&t, 1).quota.as_ref().expect("the quota");
	assert_eq!((quota.cached, quota.models.len()), (8_000, 2));
	let nodes = render(&t);
	let footer = with_role(&nodes[1], "omp.turn.usage");
	assert_eq!(
		footer[0].props()["title"],
		"This turn: 2.0s · 9,540 tokens (1,200 in · 8,000 cached · 340 out)\nclaude-sonnet-4-5: \
		 9,000 tokens\nclaude-haiku-4-5: 540 tokens\nCache: 8,000 read · 0 written · 87% hit"
	);
}

#[test]
fn skill_commands_lose_their_dash_twins_and_keep_one_line_with_flag_hints() {
	let mut t = Transcript::new();
	apply(
		&mut t,
		json!({"sessionUpdate": "available_commands_update", "availableCommands": [
			{"name": "ck:cook", "description": "Cook a feature end to end.\n\nUse --fast to skip review, --tdd for tests first."},
			{"name": "ck-cook", "description": "Cook (legacy alias) --interactive"},
			{"name": "ck-plan", "description": "Plan only"},
			{"name": "review", "description": "Review --staged changes", "input": {"hint": "file  to review"}},
		]}),
		1_000,
	);
	let commands: Vec<_> = t
		.session
		.commands
		.iter()
		.map(|c| {
			let hint = match &c.input {
				Some(acp::AvailableCommandInput::Unstructured(i)) => i.hint.clone(),
				_ => String::new(),
			};
			(c.name.as_str(), c.description.as_str(), hint)
		})
		.collect();
	assert_eq!(commands, [
		("ck:cook", "Cook a feature end to end.", "--fast --tdd --interactive".to_owned()),
		("ck-plan", "Plan only", String::new()),
		("review", "Review --staged changes", "file to review --staged".to_owned()),
	]);
}

#[test]
fn a_finished_turns_footer_copies_and_tells_rate_cache_and_first_output() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	apply(&mut t, said("Done."), 1_500);
	t.end_turn(
		End::Response(json!({"stopReason": "end_turn", "usage": {"inputTokens": 100,
			"outputTokens": 200, "cachedReadTokens": 300, "cachedWriteTokens": 100,
			"totalTokens": 700}})),
		3_500,
	);
	let done = turn(&t, 1);
	let usage = done.usage.expect("tokens");
	assert_eq!((usage.cache_read, usage.cache_write, done.first), (300, 100, Some(1_500)));
	let nodes = render(&t);
	let footer = with_role_in(&nodes, "omp.turn.usage");
	let title = footer[0].props()["title"].as_str().expect("title");
	assert!(
		title.ends_with("\nCache: 300 read · 100 written · 60% hit\nFirst output after 500ms"),
		"{title}"
	);
	let text = with_role(footer[0], "omp.turn.usage")[0]
		.child_nodes()
		.iter()
		.find(|n| n.props().get("key").and_then(Value::as_str) == Some("text"))
		.and_then(|n| n.props()["text"].as_str())
		.expect("the line");
	// 200 tokens over the 2s after the first output.
	assert!(text.contains(" · 100.0 tok/s · "), "{text}");
	let copy = with_role(footer[0], "omp.turn.copy");
	assert_eq!(copy[0].props()["actions"]["click"], "copy-answer");
	assert_eq!(t.reply_text(t.items()[1].id).as_deref(), Some("Done."));
}

#[test]
fn the_context_window_ends_where_claude_auto_compacts() {
	let mut t = Transcript::new();
	let mut window = |meta: Value| {
		let mut u = json!({"sessionUpdate": "usage_update", "used": 120_000, "size": 1_000_000});
		if !meta.is_null() {
			u["_meta"] = meta;
		}
		let u = serde_json::from_value(u).expect("valid update");
		t.apply(u, 1_000, &mut |_, _| None);
		t.session.usage.as_ref().expect("the usage").size
	};
	let auto = |auto: Value| json!({"claudeCode": {"autoCompact": auto}});
	assert_eq!(window(auto(json!({"enabled": true, "threshold": 400_000}))), 400_000);
	assert_eq!(
		window(auto(json!({"enabled": true, "threshold": 2_000_000}))),
		1_000_000,
		"never raised"
	);
	for full in [
		Value::Null,
		json!({"_claude/model": "claude-opus-5-6"}),
		json!({"claudeCode": null}),
		auto(json!({"enabled": false, "threshold": 400_000})),
		auto(json!({"threshold": 400_000})),
		auto(json!({"enabled": "true", "threshold": 400_000})),
		auto(json!({"enabled": true})),
		auto(json!({"enabled": true, "threshold": 0})),
		auto(json!({"enabled": true, "threshold": -1})),
		auto(json!({"enabled": true, "threshold": "400000"})),
		auto(json!(400_000)),
	] {
		// A window an earlier update lowered doesn't stick either.
		window(auto(json!({"enabled": true, "threshold": 400_000})));
		assert_eq!(window(full.clone()), 1_000_000, "{full}");
	}
}

#[test]
fn a_rate_limit_stays_until_another_replaces_it() {
	let mut t = Transcript::new();
	let usage = |t: &mut Transcript, meta: Option<Value>| {
		let mut u = json!({"sessionUpdate": "usage_update", "used": 184000, "size": 200000});
		if let Some(meta) = meta {
			u["_meta"] = meta;
		}
		let u: acp::SessionUpdate = serde_json::from_value(u).expect("valid update");
		t.apply(u, 1_000, &mut |_, _| None)
	};
	let effect = usage(
		&mut t,
		Some(
			json!({"_claude/rateLimit": {"status": "allowed_warning", "rateLimitType": "five_hour", "utilization": 0.82, "resetsAt": 1767225600}, "_claude/model": "claude-sonnet-4-5"}),
		),
	);
	assert_eq!(effect, Effect::Usage);
	let limit = t.session.limits.five_hour.clone().expect("the limit");
	assert_eq!(limit.status, LimitStatus::Warning);
	assert_eq!(limit.window.as_deref(), Some("five_hour"));
	assert_eq!(limit.utilization, Some(0.82));
	assert_eq!(limit.resets_at, Some(1_767_225_600));
	usage(&mut t, None);
	usage(&mut t, Some(json!({"_claude/model": "claude-sonnet-4-5"})));
	usage(
		&mut t,
		Some(json!({"_claude/rateLimit": {
			"status":"allowed","rateLimitType":"seven_day","utilization":0.08
		}})),
	);
	assert_eq!(
		t.session
			.limits
			.seven_day
			.as_ref()
			.and_then(|l| l.utilization),
		Some(0.08)
	);
	assert_eq!(t.session.limits.five_hour.as_ref(), Some(&limit), "independent windows");
	usage(&mut t, Some(json!({"_claude/rateLimit": {"status": "rejected"}})));
	assert_eq!(t.session.limits.other.as_ref().map(|l| l.status), Some(LimitStatus::Rejected));
}

#[test]
fn a_rate_limit_without_utilization_keeps_it_until_the_window_resets() {
	let mut t = Transcript::new();
	let mut five_hour = |entry: Value| {
		let u = serde_json::from_value(json!({
			"sessionUpdate": "usage_update", "used": 184000, "size": 200000,
			"_meta": {"_claude/rateLimit": {
				"status": "allowed", "rateLimitType": "seven_day",
				"unifiedWindows": {"five_hour": entry},
			}},
		}))
		.expect("valid update");
		t.apply(u, 1_000, &mut |_, _| None);
		let limit = t.session.limits.five_hour.as_ref().expect("the limit");
		(limit.status, limit.utilization)
	};
	five_hour(json!({"status": "allowed", "utilization": 0.06, "resetsAt": 1797867000}));
	assert_eq!(
		five_hour(json!({"status": "allowed_warning", "resetsAt": 1797867000})),
		(LimitStatus::Warning, Some(0.06))
	);
	assert_eq!(
		five_hour(json!({"status": "allowed", "resetsAt": 1797885000})),
		(LimitStatus::Allowed, None),
		"a new window"
	);
}

#[test]
fn a_quota_snapshot_sets_plan_windows_and_one_near_limit() {
	let snapshot = ext::QuotaStatus::parse(&json!({ "pools": [
		{ "poolId": "plan", "label": "Plan usage", "meters": [
			{ "meterId": "five_hour", "usedPercent": 41.5, "window": "PT5H", "status": "ok",
				"resetsAt": "2026-12-21T14:00:00Z" },
			{ "meterId": "seven_day", "usedPercent": 12, "window": "P7D" },
			{ "meterId": "seven_day_overage_included", "usedPercent": 3, "window": "P7D" },
		] },
		{ "poolId": "seven_day_sonnet", "label": "Sonnet weekly", "meters": [
			{ "meterId": "seven_day", "usedPercent": 20, "window": "P7D" },
		] },
		{ "poolId": "seven_day_opus", "label": "Opus weekly", "meters": [
			{ "meterId": "seven_day", "usedPercent": 91, "window": "P7D", "status": "warning" },
		] },
	] }))
	.expect("a snapshot");
	let limits = Limits::from_quota(&snapshot);
	let five_hour = limits.five_hour.as_ref().expect("the 5-hour limit");
	assert_eq!(
		(five_hour.status, five_hour.utilization, five_hour.resets_at),
		(LimitStatus::Allowed, Some(0.415), Some(1_797_861_600))
	);
	assert_eq!(limits.seven_day.as_ref().and_then(|l| l.utilization), Some(0.12), "the plan's week");
	let other = limits.other.as_ref().expect("the limit near its cap");
	assert_eq!(
		(other.window.as_deref(), other.status, other.utilization),
		(Some("Opus weekly"), LimitStatus::Warning, Some(0.91))
	);

	let empty = Limits::from_quota(&ext::QuotaStatus::default());
	assert!(empty.five_hour.is_none() && empty.seven_day.is_none() && empty.other.is_none());
}

/// A model's weekly meter alone is not the plan's weekly window: it must not
/// fill the bare `7d` slot.
#[test]
fn a_model_weekly_meter_does_not_fill_the_plan_week() {
	let snapshot = ext::QuotaStatus::parse(&json!({ "pools": [
		{ "poolId": "plan", "label": "Plan usage", "meters": [
			{ "meterId": "five_hour", "usedPercent": 41, "window": "PT5H" },
		] },
		{ "poolId": "seven_day_opus", "label": "Opus weekly", "meters": [
			{ "meterId": "seven_day", "usedPercent": 100, "window": "P7D", "status": "exceeded" },
		] },
	] }))
	.expect("a snapshot");
	let limits = Limits::from_quota(&snapshot);
	assert_eq!(limits.five_hour.as_ref().and_then(|l| l.utilization), Some(0.41));
	assert!(limits.seven_day.is_none(), "an Opus-only week is not the plan's");
	let other = limits.other.as_ref().expect("the Opus limit");
	assert_eq!(
		(other.window.as_deref(), other.status, other.utilization),
		(Some("Opus weekly"), LimitStatus::Rejected, Some(1.0))
	);
}

/// After its 5-hour window resets, the plan can report its week alone; that
/// week still fills `7d`, and a model's week beside it still does not.
#[test]
fn a_plan_with_only_its_week_still_fills_the_plan_week() {
	let snapshot = ext::QuotaStatus::parse(&json!({ "pools": [
		{ "poolId": "seven_day_opus", "label": "Opus weekly", "meters": [
			{ "meterId": "seven_day", "usedPercent": 30, "window": "P7D" },
		] },
		{ "poolId": "plan", "label": "Plan usage", "meters": [
			{ "meterId": "seven_day", "usedPercent": 12, "window": "P7D" },
		] },
	] }))
	.expect("a snapshot");
	let limits = Limits::from_quota(&snapshot);
	assert!(limits.five_hour.is_none());
	assert_eq!(limits.seven_day.as_ref().and_then(|l| l.utilization), Some(0.12), "the plan's week");
	assert!(limits.other.is_none(), "the Opus week is under its cap");
}

#[test]
fn preempted_turn_ends_without_abort_error_and_cancels_open_tools() {
	let mut t = Transcript::new();
	t.submit("first", 0, 1_000);
	apply(
		&mut t,
		claude("toolu_1", "Bash", json!({"kind": "execute", "rawInput": {"command": "sleep 60"}})),
		1_200,
	);
	t.end_turn(
		End::Preempted(Some(json!({
			"stopReason": "cancelled",
			"usage": {"inputTokens": 100, "outputTokens": 20, "totalTokens": 120}
		}))),
		2_000,
	);
	let done = turn(&t, 1);
	assert_eq!(done.status, TurnStatus::Done);
	assert_eq!(done.usage.map(|u| u.total), Some(120));
	assert!(matches!(&done.blocks[..], [Block::Tool(tool)] if tool.status == ToolStatus::Cancelled));
	let nodes = render(&t);
	assert!(with_role(&nodes[1], "omp.assistant.abort").is_empty());
}
