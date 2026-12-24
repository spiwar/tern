//! Subagent, relay, plan and extension-card tests.

use super::*;

#[test]
fn agy_launch_completion_does_not_finish_the_child_or_mix_parallel_reports() {
	use crate::agy::Update;

	let mut t = Transcript::new();
	t.submit("Review both changes", 0, 1000);
	for call in ["one", "two"] {
		apply(
			&mut t,
			json!({
				"sessionUpdate": "tool_call", "toolCallId": call, "status": "in_progress",
				"title": "Run invoke_subagent", "name": "invoke_subagent",
				"rawInput": {"Role": "Review", "TypeName": "worker", "Prompt": call}
			}),
			1100,
		);
		assert!(t.agy_launch(call).is_none());
		apply(
			&mut t,
			json!({
				"sessionUpdate": "tool_call_update", "toolCallId": call, "status": "completed", "rawOutput": {}
			}),
			1200,
		);
		assert_eq!(t.agy_launch(call).as_deref(), Some(call));
		apply(
			&mut t,
			json!({
				"sessionUpdate":"tool_call_update", "toolCallId":call, "status":"completed"
			}),
			1300,
		);
		assert!(t.agy_launch(call).is_none());
	}
	t.end_turn(End::Response(json!({"stopReason":"end_turn"})), 1400);
	assert_eq!(t.running_subagents(), 2);

	let update = |status, content| Update {
		call: "two".into(),
		session: "child".into(),
		status,
		steps: vec![
			serde_json::from_value(json!({
				"type": "PLANNER_RESPONSE", "step_index": 1, "created_at": "2026-01-02T03:04:05Z",
				"content": content
			}))
			.expect("step"),
		],
	};
	t.observe("parent", update(ToolStatus::Running, "Checking signatures"), 1500);
	let mut children = t.observed();
	let first = children.next().expect("first");
	let second = children.next().expect("second");
	assert_ne!(first.name, second.name, "each tray action identifies a single launch");
	assert_eq!(first.activity(), "one");
	assert_eq!(second.activity(), "Checking signatures");
	assert_eq!(t.subagents()[1].output, "Checking signatures");
	assert!(t.last_assistant_text().is_none(), "child text is not a parent answer");
	drop(children);

	t.observe("parent", update(ToolStatus::Done, "Types agree"), 2000);
	assert_eq!(t.running_subagents(), 1);
	let rows = t.subagents();
	assert_eq!(rows[1].output, "Checking signatures\n\nTypes agree");
	assert!(!rows[1].cancellable);
	assert_eq!(rows[1].took, Some(900));
	apply(
		&mut t,
		json!({
			"sessionUpdate": "tool_call", "toolCallId": "msg", "status": "completed",
			"name": "send_message", "title": "Run send_message", "rawInput": {"Recipient": "child"}
		}),
		2100,
	);
	assert_eq!(t.agy_launch("msg").as_deref(), Some("two"));
	t.observe("parent", update(ToolStatus::Running, "Checking again"), 2200);
	assert_eq!(t.running_subagents(), 2);
	t.observe("parent", update(ToolStatus::Pending, ""), 2300);
	assert_eq!(t.running_subagents(), 1, "unavailable records stop the clock");
	t.clear();
	t.observe("parent", update(ToolStatus::Done, "Late"), 2400);
	assert!(t.subagents().is_empty());
}

/// A Claude child's calls and text land once under
/// its card, by its session, not by the `parentToolUseId` they carry.
#[test]
fn a_claude_subagent_owns_its_session() {
	let mut t = Transcript::new();
	t.submit("where is the parser?", 0, 1_000);
	apply(&mut t, said("I'll look into it."), 1_100);
	t.subagent(
		None,
		spawned(
			"a7f3c2",
			"Find parser",
			"Find the parser entry points",
			Some("Find the parser entry points"),
		),
		1_200,
	);
	assert_eq!(t.running_subagents(), 1);
	assert!(thread(
		&mut t,
		"a7f3c2",
		json!({"sessionUpdate": "tool_call", "toolCallId": "toolu_02", "name": "Grep", "title": "grep parse", "kind": "search", "status": "pending",
			"rawInput": {"pattern": "parse"}, "content": [], "_meta": {"claudeCode": {"toolName": "Grep", "parentToolUseId": "toolu_01"}}}),
		1_300,
	));
	assert!(thread(
		&mut t,
		"a7f3c2",
		json!({"sessionUpdate": "tool_call_update", "toolCallId": "toolu_02", "status": "completed", "rawOutput": "src/parser.rs:12: pub fn parse",
			"_meta": {"claudeCode": {"toolName": "Grep"}}}),
		1_400,
	));
	let mut chunk = said("Entry point is parse() in src/parser.rs:12.");
	chunk["_meta"] = json!({"claudeCode": {"parentToolUseId": "toolu_01"}});
	assert!(thread(&mut t, "a7f3c2", chunk, 1_500));
	t.subagent(None, state("a7f3c2", SubagentState::Completed), 2_200);
	assert!(thread(&mut t, "a7f3c2", said(" Late."), 2_300), "a settled child's update is claimed");
	apply(&mut t, said("The parser is in src/parser.rs."), 2_400);
	t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 2_500);

	let blocks = &turn(&t, 1).blocks;
	let [Block::Text(..), Block::Tool(card), Block::Text(..)] = &blocks[..] else {
		panic!("{blocks:?}")
	};
	assert_eq!(
		(card.id.as_str(), card.name.as_str(), card.title.as_str()),
		("a7f3c2", "task", "Find parser")
	);
	assert_eq!((card.status, card.took), (ToolStatus::Done, Some(1_000)));
	assert_eq!(card.children, ["toolu_02"]);
	assert_eq!(
		card.said, "Entry point is parse() in src/parser.rs:12.",
		"the late chunk is dropped"
	);
	let child = t.tool("toolu_02").expect("the child call");
	assert_eq!((child.parent.as_deref(), child.status), (Some("a7f3c2"), ToolStatus::Done));
	assert_eq!(t.running_subagents(), 0);
	let rows = t.subagents();
	assert_eq!(rows.len(), 1);
	assert_eq!(
		(rows[0].id.as_str(), rows[0].name.as_str(), rows[0].task.as_str()),
		("a7f3c2", "Find parser", "Find the parser entry points")
	);
	assert_eq!(
		(rows[0].status, rows[0].tools, rows[0].depth, rows[0].took),
		(ToolStatus::Done, 1, 0, Some(1_000))
	);

	let nodes = render(&t);
	for (id, want) in
		[("a7f3c2", "main.tool:a7f3c2"), ("toolu_02", "main.tool:a7f3c2.a7f3c2/agent.tool:toolu_02")]
	{
		let node = tool_node(&t, id).expect("on screen");
		assert_eq!(node, want);
		assert_eq!(at(&nodes, &node).map(Node::kind), Some("tool"), "{node} is the card");
	}
}

/// A replayed spawn lands in the done turn, its
/// assignment is the task.
#[test]
fn a_replayed_subagent_lands_in_the_done_turn() {
	let mut t = Transcript::new();
	let child = "sess-P:replay-subagent:toolu_01";
	apply(
		&mut t,
		json!({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "where is the parser?"}}),
		0,
	);
	apply(&mut t, said("I'll look into it."), 0);
	t.subagent(None, spawned(child, "Find parser", "Find the parser entry points", None), 0);
	thread(
		&mut t,
		child,
		json!({"sessionUpdate": "tool_call", "toolCallId": "toolu_02", "title": "grep parse", "kind": "search", "status": "pending",
			"_meta": {"claudeCode": {"toolName": "Grep", "parentToolUseId": "toolu_01"}}}),
		0,
	);
	thread(
		&mut t,
		child,
		json!({"sessionUpdate": "tool_call_update", "toolCallId": "toolu_02", "status": "completed"}),
		0,
	);
	t.subagent(None, state(child, SubagentState::Completed), 0);
	let turn = turn(&t, 1);
	assert_eq!(turn.status, TurnStatus::Done);
	assert!(matches!(&turn.blocks[..], [Block::Text(..), Block::Tool(card)] if card.id == child));
	let card = t.tool(child).expect("the card");
	assert_eq!(
		card.raw_input,
		Some(json!({"name": "Find parser", "prompt": "Find the parser entry points"}))
	);
	assert_eq!(card.children, ["toolu_02"]);
	assert!(t.get(2).is_none());
}

/// Codex's `wait` names the child's thread but the
/// subagent keeps it; a re-spawn of the same id is a new card.
#[test]
fn a_codex_wait_never_takes_a_subagents_thread() {
	let mut t = Transcript::new();
	t.submit("audit", 0, 1_000);
	t.subagent(None, spawned("thr-C1", "Auditor", "Audit the parser", None), 1_100);
	let mut message = said("Reading parser.rs");
	message["messageId"] = json!("m1");
	assert!(thread(&mut t, "thr-C1", message, 1_200));
	let read = |id: &str| json!({"sessionUpdate": "tool_call", "toolCallId": id, "kind": "read", "title": "Read file 'src/parser.rs'", "status": "in_progress", "locations": [{"path": "src/parser.rs"}]});
	thread(&mut t, "thr-C1", read("item_c1"), 1_300);
	thread(
		&mut t,
		"thr-C1",
		json!({"sessionUpdate": "tool_call_update", "toolCallId": "item_c1", "status": "completed"}),
		1_400,
	);
	apply(
		&mut t,
		json!({"sessionUpdate": "tool_call", "toolCallId": "call_w1", "title": "wait", "kind": "other", "status": "in_progress",
			"rawInput": {"senderThreadId": "thr-P", "receiverThreadIds": ["thr-C1"], "agentsStates": {"thr-C1": {"status": "running"}}}}),
		1_500,
	);
	thread(&mut t, "thr-C1", read("item_c2"), 1_600);
	t.subagent(None, state("thr-C1", SubagentState::Completed), 1_700);
	apply(
		&mut t,
		json!({"sessionUpdate": "tool_call_update", "toolCallId": "call_w1", "status": "completed"}),
		1_800,
	);

	let card = t.tool("thr-C1").expect("the subagent card");
	assert_eq!(card.children, ["item_c1", "item_c2"]);
	assert_eq!(card.said, "Reading parser.rs");
	let wait = t.tool("call_w1").expect("the wait call");
	assert!(wait.children.is_empty() && wait.said.is_empty());
	let nodes = render(&t);
	let wait = at(&nodes, &tool_node(&t, "call_w1").expect("on screen")).expect("the wait card");
	assert_eq!(wait.child_nodes().len(), 1, "the wait card still shows its receiver");

	t.subagent(None, spawned("thr-C1:generation:2", "Auditor", "Audit the parser", None), 2_000);
	t.subagent(None, spawned("thr-C1", "Auditor", "Audit again", None), 2_100);
	t.subagent(None, spawned("thr-C1", "Auditor", "Audit again", None), 2_150);
	assert!(thread(&mut t, "thr-C1", read("item_c3"), 2_200));
	assert_eq!(t.tool("thr-C1#2").map(|c| c.children.clone()), Some(vec!["item_c3".to_owned()]));
	let ids: Vec<_> = t.subagents().into_iter().map(|row| row.id).collect();
	assert_eq!(
		ids,
		["thr-C1", "thr-C1:generation:2", "thr-C1#2"],
		"an announcement while running isn't a new card"
	);
	assert_eq!(t.running_subagents(), 2);
}

/// The roster is depth-first: a grandchild right after its owner, before
/// the owner's later sibling; each row carries what it said.
#[test]
fn the_roster_lists_each_subagent_after_its_owner() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	t.subagent(None, spawned("a7f3c2", "Find parser", "Find it", None), 1_100);
	t.subagent(None, spawned("c4", "Write docs", "Write the docs", None), 1_150);
	t.subagent(Some("a7f3c2"), spawned("b9", "Check tests", "Check the tests", None), 1_200);
	assert!(thread(&mut t, "b9", said("Tests pass."), 1_300));
	let rows = t.subagents();
	let got: Vec<_> = rows
		.iter()
		.map(|r| (r.id.as_str(), r.depth, r.output.as_str()))
		.collect();
	assert_eq!(got, [("a7f3c2", 0, ""), ("b9", 1, "Tests pass."), ("c4", 0, "")]);
}

/// Revealing a grandchild's call opens every enclosing card and agent
/// node, outermost first.
#[test]
fn reveal_folds_open_every_enclosing_card() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	t.subagent(None, spawned("a7f3c2", "Find parser", "Find it", None), 1_100);
	t.subagent(Some("a7f3c2"), spawned("b9", "Check tests", "Check the tests", None), 1_200);
	thread(
		&mut t,
		"b9",
		json!({"sessionUpdate": "tool_call", "toolCallId": "toolu_g", "title": "ls", "kind": "execute", "status": "in_progress"}),
		1_300,
	);
	let keys = t.reveal_folds("b9");
	assert_eq!(keys, ["a7f3c2", "a7f3c2/agent", "b9", "b9/agent"]);
	assert_eq!(t.reveal_folds("toolu_g")[..4], keys[..]);
	assert!(t.reveal_folds("nope").is_empty());

	let nodes = render(&t);
	let card = at(&nodes, "main.tool:a7f3c2.a7f3c2/agent.tool:b9").expect("the grandchild card");
	assert_eq!(card.props()["collapsed"], true, "folded by default");
	for key in &keys {
		t.toggle(key, false);
	}
	let nodes = render(&t);
	for id in [
		"main.tool:a7f3c2",
		"main.tool:a7f3c2.a7f3c2/agent",
		"main.tool:a7f3c2.a7f3c2/agent.tool:b9",
		"main.tool:a7f3c2.a7f3c2/agent.tool:b9.b9/agent",
	] {
		let node = at(&nodes, id).unwrap_or_else(|| panic!("{id} on screen"));
		assert_eq!(node.props()["collapsed"], false, "{id} is open");
	}
}

/// A grouped read reveals through its group's card (keyed by its first
/// read).
#[test]
fn reveal_folds_of_a_grouped_read_name_the_group() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	let read = |id: &str, path: &str| {
		claude(
			id,
			"Read",
			json!({"kind": "read", "rawInput": {"file_path": path}, "locations": [{"path": path}]}),
		)
	};
	apply(&mut t, read("toolu_r1", "/work/app/a.rs"), 1_100);
	apply(&mut t, read("toolu_r2", "/work/app/b.rs"), 1_200);
	assert_eq!(t.reveal_folds("toolu_r2")[0], "toolu_r1");
	assert_eq!(tool_node(&t, "toolu_r2").as_deref(), Some("main.tool:toolu_r1"));
}

/// A child's own subagent nests under the child's card; a disconnected
/// child is done with a note.
#[test]
fn a_grandchild_nests_under_its_owner() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	t.subagent(None, spawned("a7f3c2", "Find parser", "Find it", None), 1_100);
	t.subagent(Some("a7f3c2"), spawned("b9", "Check tests", "Check the tests", None), 1_200);
	thread(
		&mut t,
		"b9",
		json!({"sessionUpdate": "tool_call", "toolCallId": "toolu_g", "title": "ls", "kind": "execute", "status": "in_progress"}),
		1_300,
	);
	t.subagent(Some("a7f3c2"), state("b9", SubagentState::Disconnected), 1_400);

	assert_eq!(turn(&t, 1).blocks.len(), 1, "the grandchild isn't a block");
	let grandchild = t.tool("b9").expect("the grandchild card");
	assert_eq!(
		(grandchild.parent.as_deref(), grandchild.children.clone()),
		(Some("a7f3c2"), vec!["toolu_g".to_owned()])
	);
	assert_eq!((grandchild.status, grandchild.note), (ToolStatus::Done, Some("disconnected")));
	let rows = t.subagents();
	assert_eq!(rows.iter().map(|r| (r.depth, r.tools)).collect::<Vec<_>>(), [(0, 0), (1, 1)]);

	let nodes = render(&t);
	let id = tool_node(&t, "toolu_g").expect("on screen");
	assert_eq!(id, "main.tool:a7f3c2.a7f3c2/agent.tool:b9.b9/agent.tool:toolu_g");
	assert!(at(&nodes, &id).is_some());
	let card = at(&nodes, "main.tool:a7f3c2.a7f3c2/agent.tool:b9").expect("the grandchild card");
	assert_eq!(card.props()["note"], "disconnected");

	t.clear();
	assert!(t.subagents().is_empty());
	assert!(!thread(&mut t, "b9", said("gone"), 1_500));
}

/// Applies `update` at `now`, uploading images through `blob`.
fn apply_blob(
	t: &mut Transcript,
	update: Value,
	now: u64,
	blob: &mut dyn FnMut(Vec<u8>, &str) -> Option<String>,
) {
	let update: acp::SessionUpdate = serde_json::from_value(update).expect("valid update");
	t.apply(update, now, blob);
}

/// A chunk of `kind` (`agent_message_chunk`, …) with `text` and
/// `messageId` `id`.
fn chunk(kind: &str, text: &str, id: Option<&str>) -> Value {
	let mut chunk = json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}});
	if let Some(id) = id {
		chunk["messageId"] = json!(id);
	}
	chunk
}

/// Whether any node under `node` (itself included) has a prop mentioning
/// `needle`.
fn mentions(node: &Node<Msg>, needle: &str) -> bool {
	let mut stack = vec![node];
	while let Some(n) = stack.pop() {
		if serde_json::to_string(n.props()).is_ok_and(|props| props.contains(needle)) {
			return true;
		}
		stack.extend(n.child_nodes());
	}
	false
}

/// The user entry at `index`.
fn user(t: &Transcript, index: usize) -> &crate::model::User {
	match t.get(index) {
		Some(Entry::User(user)) => user,
		other => panic!("entry {index} isn't a user card: {other:?}"),
	}
}

#[test]
fn costs_keep_their_currency() {
	use crate::{transcript::Cost, view::money};

	let cost = |amount: f64, currency: &str| Cost { amount, currency: currency.to_owned() };
	assert_eq!(money(&cost(0.42, "USD")), "$0.42");
	assert_eq!(money(&cost(0.42, "eur")), "€0.42");
	assert_eq!(money(&cost(1.5, "GBP")), "£1.50");
	assert_eq!(money(&cost(0.42, "CHF")), "0.42 CHF");

	let mut t = Transcript::new();
	let usage = |amount: f64| {
		json!({"sessionUpdate": "usage_update", "used": 1_000, "size": 200_000,
			"cost": {"amount": amount, "currency": "EUR"}})
	};
	apply(&mut t, usage(1.0), 900);
	t.submit("hi", 0, 1_000);
	apply(&mut t, usage(1.42), 1_100);
	let session = t.session.usage.as_ref().and_then(|u| u.cost.as_ref());
	assert_eq!(session, Some(&cost(1.42, "EUR")));
	let spent = turn(&t, 1).cost.as_ref().expect("the turn's cost");
	assert!((spent.amount - 0.42).abs() < 1e-9 && spent.currency == "EUR", "{spent:?}");
	t.end_turn(
		End::Response(json!({"stopReason": "end_turn",
			"usage": {"totalTokens": 10, "inputTokens": 6, "outputTokens": 4}})),
		2_000,
	);
	let nodes = render(&t);
	let footer = with_role(&nodes[1], "omp.turn.usage");
	let title = footer[0].props()["title"].as_str().expect("title");
	assert!(title.ends_with("· €0.42"), "{title}");
}

#[test]
fn message_ids_start_new_blocks_and_cards() {
	let mut t = Transcript::new();
	t.submit("hi", 0, 1_000);
	for (kind, text, id, at) in [
		("agent_thought_chunk", "a", Some("t1"), 1_100),
		("agent_thought_chunk", "b", Some("t1"), 1_200),
		("agent_thought_chunk", "c", Some("t2"), 1_300),
		("agent_message_chunk", "Hel", Some("m1"), 1_400),
		("agent_message_chunk", "lo", Some("m1"), 1_500),
		("agent_message_chunk", "Bye", Some("m2"), 1_600),
		("agent_message_chunk", "!", None, 1_700),
	] {
		apply(&mut t, chunk(kind, text, id), at);
	}
	let blocks = &turn(&t, 1).blocks;
	let shape: Vec<(&str, &str)> = blocks
		.iter()
		.map(|b| match b {
			Block::Thinking(th) => ("thought", th.text.as_str()),
			Block::Text(text, _) => ("text", text.as_str()),
			other => panic!("{other:?}"),
		})
		.collect();
	assert_eq!(shape, [("thought", "ab"), ("thought", "c"), ("text", "Hello"), ("text", "Bye!")]);
	let Block::Thinking(first) = &blocks[0] else {
		unreachable!()
	};
	assert_eq!(first.took, Some(200), "a new thought ends the one before");

	// Replay: the same id is one card, another id another.
	let mut t = Transcript::new();
	for (text, id) in
		[("Hi ", Some("u1")), ("there", Some("u1")), ("Again", Some("u2")), (" more", None)]
	{
		apply(&mut t, chunk("user_message_chunk", text, id), 0);
	}
	assert_eq!(t.items().len(), 2);
	assert_eq!(user(&t, 0).text, "Hi there");
	assert_eq!(user(&t, 1).text, "Again more");
}

#[test]
fn replayed_prompts_keep_images_and_resources() {
	let mut t = Transcript::new();
	let mut uploads = Vec::new();
	let mut blob = |bytes: Vec<u8>, mime: &str| {
		uploads.push((bytes, mime.to_owned()));
		Some(format!("blob{}", uploads.len()))
	};
	for content in [
		json!({"type": "text", "text": "Look at these"}),
		json!({"type": "image", "mimeType": "image/png", "data": "cG5n"}),
		json!({"type": "resource_link", "name": "main.rs", "uri": "file:///work/app/src/main.rs",
			"mimeType": "text/x-rust", "size": 2048}),
		json!({"type": "resource", "resource": {"uri": "file:///work/app/notes.md",
			"mimeType": "text/markdown", "text": "abc"}}),
		json!({"type": "resource", "resource": {"uri": "file:///work/app/spec.pdf",
			"mimeType": "application/pdf", "blob": "AAAA"}}),
	] {
		let update =
			json!({"sessionUpdate": "user_message_chunk", "messageId": "u1", "content": content});
		apply_blob(&mut t, update, 0, &mut blob);
	}
	assert_eq!(uploads, [(b"png".to_vec(), "image/png".to_owned())]);
	let card = user(&t, 0);
	assert_eq!(
		(card.text.as_str(), card.images, card.blobs.clone()),
		("Look at these", 1, vec!["blob1".to_owned()])
	);
	let chips: Vec<(&str, Option<&str>, Option<u64>)> = card
		.attachments
		.iter()
		.map(|a| (a.name.as_str(), a.mime.as_deref(), a.size))
		.collect();
	assert_eq!(chips, [
		("main.rs", Some("text/x-rust"), Some(2048)),
		("notes.md", Some("text/markdown"), Some(3)),
		("spec.pdf", Some("application/pdf"), Some(3)),
	]);
	let nodes = render(&t);
	let images = with_role(&nodes[0], "omp.user.image");
	assert_eq!(images.len(), 1);
	assert_eq!(images[0].props()["blob"], "blob1");
	assert_eq!(with_role(&nodes[0], "omp.attachment").len(), 3);
	assert!(at(&nodes, "main.e0.images").is_none(), "uploaded images aren't counted again");
}

#[test]
fn blob_resources_are_chips_and_assistant_only_content_is_hidden() {
	let mut t = Transcript::new();
	t.submit("hi", 0, 1_000);
	let blob = json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "resource",
		"resource": {"uri": "file:///tmp/out.zip", "mimeType": "application/zip", "blob": "AAAAAAAA"}}});
	apply(&mut t, blob, 1_100);
	let hidden = json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text",
		"text": "<context>", "annotations": {"audience": ["assistant"]}}});
	apply(&mut t, hidden, 1_200);
	let shared = json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text",
		"text": "Done", "annotations": {"audience": ["user", "assistant"]}}});
	apply(&mut t, shared, 1_300);
	let call = json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Run", "kind": "other",
		"status": "completed", "content": [
			{"type": "content", "content": {"type": "text", "text": "secret", "annotations": {"audience": ["assistant"]}}},
			{"type": "content", "content": {"type": "text", "text": "visible"}},
			{"type": "content", "content": {"type": "resource", "resource": {"uri": "file:///tmp/a.bin", "blob": "AAAA"}}}]});
	apply(&mut t, call, 1_400);

	let blocks = &turn(&t, 1).blocks;
	let Block::Attachment(zip) = &blocks[0] else {
		panic!("{:?}", blocks[0])
	};
	assert_eq!(
		(zip.name.as_str(), zip.mime.as_deref(), zip.size),
		("out.zip", Some("application/zip"), Some(6))
	);
	assert!(matches!(&blocks[1], Block::Text(text, _) if text == "Done"));
	assert_eq!(t.tool("c1").expect("the call").content.len(), 2);
	let nodes = render(&t);
	// The out.zip chip and the call's a.bin chip.
	assert_eq!(with_role_in(&nodes, "omp.attachment").len(), 2);
}

#[test]
fn a_single_location_shows_and_links_its_line() {
	let mut t = Transcript::new();
	t.submit("look", 0, 1_000);
	for update in [
		json!({"sessionUpdate": "tool_call", "toolCallId": "r1", "kind": "read", "title": "Read file 'src/main.rs'",
			"status": "completed", "locations": [{"path": "/work/app/src/main.rs", "line": 42}]}),
		json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "and"}}),
		json!({"sessionUpdate": "tool_call", "toolCallId": "e1", "kind": "edit", "title": "Edit",
			"status": "completed", "locations": [{"path": "/work/app/src/lib.rs", "line": 7}]}),
		json!({"sessionUpdate": "tool_call", "toolCallId": "fuzzyFileSearch.s1", "kind": "search",
			"title": "Search for 'main'", "status": "completed", "rawInput": {"query": "main"},
			"locations": [{"path": "/work/app/src/main.rs", "line": 3}, {"path": "/work/app/src/bin/main.rs"}]}),
	] {
		apply(&mut t, update, 1_100);
	}
	let nodes = render(&t);
	let read = at(&nodes, "main.tool:r1").expect("the read");
	assert_eq!(read.props()["target"], "src/main.rs:42");
	assert_eq!(read.props()["href"], "file:///work/app/src/main.rs#L42");
	let edit = at(&nodes, "main.tool:e1").expect("the edit");
	assert_eq!(edit.props()["target"], "src/lib.rs:7");
	assert_eq!(edit.props()["href"], "file:///work/app/src/lib.rs#L7");
	// Its id has a dot of its own, which `at` would split.
	let find = nodes
		.iter()
		.find(|n| n.props()["key"] == "tool:fuzzyFileSearch.s1")
		.expect("the find");
	let hits = with_role(find, "omp.tool.file");
	let hrefs: Vec<String> = hits
		.iter()
		.flat_map(|row| row.child_nodes())
		.flat_map(|n| {
			n.props()
				.get("spans")
				.and_then(Value::as_array)
				.cloned()
				.unwrap_or_default()
		})
		.filter_map(|span| span.get("href").and_then(Value::as_str).map(str::to_owned))
		.collect();
	assert!(hrefs.contains(&"file:///work/app/src/main.rs#L3".to_owned()), "{hrefs:?}");
	assert!(hrefs.contains(&"file:///work/app/src/bin/main.rs".to_owned()), "{hrefs:?}");
}

#[test]
fn high_priority_plan_entries_are_marked() {
	let mut t = Transcript::new();
	t.submit("plan", 0, 1_000);
	apply(
		&mut t,
		json!({"sessionUpdate": "plan", "entries": [
			{"content": "Fix the crash", "status": "pending", "priority": "high"},
			{"content": "Tidy up", "status": "pending", "priority": "low"}]}),
		1_100,
	);
	let nodes = render(&t);
	let list = nodes
		.iter()
		.find_map(|n| find(n, "checklist"))
		.expect("the checklist");
	let items = list.props()["phases"][0]["items"]
		.as_array()
		.expect("items")
		.clone();
	assert!(items[0]["note"].to_string().contains("high priority"), "{items:?}");
	assert!(items[1].get("note").is_none(), "{items:?}");
}

#[test]
fn cursor_todos_merge_by_id_and_replace_otherwise() {
	use stencil_acp::ext::cursor::UpdateTodos;

	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	let todos = |params: Value| UpdateTodos::parse(&params).expect("todos");
	t.todos(
		todos(json!({"toolCallId": "c1", "merge": false, "todos": [
			{"id": "1", "content": "Read", "status": "completed"},
			{"id": "2", "content": "Write", "status": "in_progress"}]})),
		1_100,
	);
	t.todos(
		todos(json!({"toolCallId": "c1", "merge": true, "todos": [
			{"id": "2", "content": "Write", "status": "completed"},
			{"id": "3", "content": "Ship", "status": "pending"}]})),
		1_200,
	);
	let list = |t: &Transcript| -> Vec<(String, String)> {
		t.tool("c1")
			.expect("the todo card")
			.raw_input
			.as_ref()
			.expect("input")["todos"]
			.as_array()
			.expect("todos")
			.iter()
			.map(|todo| {
				(
					todo["content"].as_str().unwrap_or("").to_owned(),
					todo["status"].as_str().unwrap_or("").to_owned(),
				)
			})
			.collect()
	};
	let expect = |items: &[(&str, &str)]| -> Vec<(String, String)> {
		items
			.iter()
			.map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
			.collect()
	};
	assert_eq!(
		list(&t),
		expect(&[("Read", "completed"), ("Write", "completed"), ("Ship", "pending")])
	);
	assert_eq!(turn(&t, 1).blocks.len(), 1, "one card for the call");
	let nodes = render(&t);
	let card = at(&nodes, "main.tool:c1").expect("the todo card");
	assert_eq!(card.props()["role"], "omp.tool.todo");
	assert_eq!(card.props()["target"], "2/3");

	t.todos(
		todos(json!({"toolCallId": "c1", "merge": false, "todos": [
			{"id": "9", "content": "Start over", "status": "pending"}]})),
		1_300,
	);
	assert_eq!(list(&t), expect(&[("Start over", "pending")]));
}

#[test]
fn a_cursor_task_is_an_agent_card() {
	use stencil_acp::ext::cursor::Task;

	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	let task = Task::parse(&json!({"toolCallId": "c2", "description": "Explore the repo",
		"prompt": "Find the parser", "subagentType": "explore", "model": "gpt-5", "durationMs": 4_200}))
	.expect("task");
	t.cursor_task(task, 5_200);
	let tool = t.tool("c2").expect("the task card");
	assert_eq!(
		(tool.name.as_str(), tool.status, tool.took),
		("task", ToolStatus::Done, Some(4_200))
	);
	let nodes = render(&t);
	let card = at(&nodes, "main.tool:c2").expect("the card");
	assert_eq!(card.props()["role"], "omp.tool.task");
	assert_eq!(card.props()["target"], "Explore the repo");
	let agent = find(card, "agent").expect("the agent node");
	assert_eq!(agent.props()["model"], "gpt-5");
	assert_eq!(with_role(card, "omp.task.assignment").len(), 1);
}

#[test]
fn a_generated_image_uploads_a_local_file_else_links_its_path() {
	use stencil_acp::ext::cursor::GenerateImage;

	let path = std::env::temp_dir().join(format!("acpchat-generated-{}.png", std::process::id()));
	std::fs::write(&path, b"png").expect("write the image");
	let mut t = Transcript::new();
	t.submit("draw", 0, 1_000);
	let image = |id: &str, file: &str| {
		GenerateImage::parse(&json!({"toolCallId": id, "description": "A cat", "filePath": file}))
			.expect("image")
	};
	let mut uploads = Vec::new();
	let mut blob = |bytes: Vec<u8>, mime: &str| {
		uploads.push((bytes, mime.to_owned()));
		Some("cat".to_owned())
	};
	t.generated_image(image("g1", path.to_str().expect("a UTF-8 path")), 1_100, &mut blob);
	t.generated_image(image("g2", "/nowhere/cat.png"), 1_200, &mut blob);
	std::fs::remove_file(&path).expect("remove the image");

	assert_eq!(uploads, [(b"png".to_vec(), "image/png".to_owned())]);
	assert_eq!(t.tool("g1").expect("g1").images, [(0, "cat".to_owned())]);
	assert!(t.tool("g2").expect("g2").images.is_empty());
	let nodes = render(&t);
	let shown = at(&nodes, "main.tool:g1").expect("g1");
	assert_eq!(find(shown, "image").expect("the image").props()["blob"], "cat");
	assert_eq!(shown.props()["role"], "omp.tool.image", "the image icon");
	assert_eq!(shown.props()["title"], "Generate image");
	assert_eq!(shown.props()["target"], "A cat");
	let linked = at(&nodes, "main.tool:g2").expect("g2");
	assert!(find(linked, "image").is_none());
	assert!(mentions(linked, "file:///nowhere/cat.png"));
}

#[test]
fn a_live_image_read_shows_the_file_it_read() {
	// On disk; the agent sends the model its own re-encoding.
	let png = pixel();
	let dir = std::env::temp_dir().join(format!("acpchat-read-{}", std::process::id()));
	std::fs::create_dir_all(&dir).expect("create the dir");
	let (good, bad) = (dir.join("logo.png"), dir.join("broken.png"));
	std::fs::write(&good, &png).expect("write the image");
	std::fs::write(&bad, b"not a png").expect("write the broken image");
	let read = |id: &str, path: &Path| {
		serde_json::from_value::<acp::SessionUpdate>(json!({"sessionUpdate":"tool_call","toolCallId":id,
			"kind":"read","title":"Read","status":"completed","locations":[{"path":path}],
			"content":[{"type":"content","content":{"type":"image","data":"anBlZw==","mimeType":"image/jpeg"}}]}))
		.expect("valid update")
	};
	let mut uploads = Vec::new();
	let mut blob = |bytes: Vec<u8>, mime: &str| {
		uploads.push((bytes, mime.to_owned()));
		Some(format!("b{}", uploads.len()))
	};
	// A replay keeps the agent's copy: the file may have changed since.
	Transcript::new().apply(read("r0", &good), 500, &mut blob);
	let mut t = Transcript::new();
	t.submit("look", 0, 1_000);
	t.apply(read("r1", &good), 1_100, &mut blob);
	// A file Tern can't draw falls back to the agent's copy.
	t.apply(read("r2", &bad), 1_200, &mut blob);
	std::fs::remove_dir_all(&dir).expect("remove the dir");

	let copy = (b"jpeg".to_vec(), "image/jpeg".to_owned());
	assert_eq!(uploads, [copy.clone(), (png, "image/png".to_owned()), copy]);
	assert_eq!(t.tool("r1").expect("r1").images, [(0, "b2".to_owned())]);
	assert_eq!(t.tool("r2").expect("r2").images, [(0, "b3".to_owned())]);
}

/// Antigravity shows its model a picture without sending it.
#[test]
fn a_live_antigravity_read_shows_the_picture_it_only_mentions() {
	let dir = tempfile::tempdir().expect("dir");
	let read = |id: &str, name: &str, bytes: &[u8], answer: &str| {
		let path = dir.path().join(name);
		std::fs::write(&path, bytes).expect("write the file");
		serde_json::from_value::<acp::SessionUpdate>(json!({"sessionUpdate":"tool_call_update",
			"toolCallId":id,"name":"read_file","kind":"read","title":format!("File {name}"),
			"status":"completed","locations":[{"path":path}],"rawInput":{"Path":path},"rawOutput":answer,
			"content":[{"type":"content","content":{"type":"text","text":answer}}]}))
		.expect("valid update")
	};
	let looked = "Showing binary file of type image/png (MediaResolution=high)";
	let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
	let updates = [
		read("picture", "shot.png", &pixel(), looked),
		read("broken", "broken.png", b"not a png", looked),
		read("source", "icon.svg", svg, "Showing lines 1-1 of 1\n<svg/>"),
	];
	let mut uploads = Vec::new();
	let mut blob = |bytes: Vec<u8>, mime: &str| {
		uploads.push((bytes, mime.to_owned()));
		Some(format!("b{}", uploads.len()))
	};
	let mut replayed = Transcript::new();
	let mut live = Transcript::new();
	live.submit("look", 0, 1_000);
	for update in updates {
		// The file may have changed since a replayed read.
		replayed.apply(update.clone(), 500, &mut blob);
		live.apply(update, 1_100, &mut blob);
	}
	assert_eq!(uploads, [(pixel(), "image/png".to_owned())]);
	let images = |t: &Transcript, id: &str| t.tool(id).expect(id).images.clone();
	assert_eq!(images(&live, "picture"), [(0, "b1".to_owned())]);
	for (t, id) in [(&replayed, "picture"), (&live, "broken"), (&live, "source")] {
		assert!(images(t, id).is_empty(), "{id} keeps its text");
	}
}

#[test]
fn a_cursor_plan_waits_for_its_outcome() {
	use stencil_acp::ext::cursor::{CreatePlan, PlanOutcome};

	let plan = CreatePlan::parse(&json!({"toolCallId": "p1", "name": "Refactor", "overview": "Split the parser",
		"plan": "## Steps\n1. Split", "todos": [{"id": "t1", "content": "Split", "status": "pending"}],
		"phases": [{"name": "Phase 1", "todos": [{"id": "t2", "content": "Test", "status": "pending"}]}]}))
	.expect("plan");
	let mut t = Transcript::new();
	t.submit("plan it", 0, 1_000);
	t.cursor_plan(&plan, 1_100);
	assert_eq!(t.tool("p1").expect("the plan").status, ToolStatus::Pending);
	let nodes = render(&t);
	let card = at(&nodes, "main.tool:p1").expect("the plan card");
	assert_eq!(card.props()["role"], "omp.tool.plan_mode");
	assert_eq!(card.props()["target"], "Refactor");
	let list = find(card, "checklist").expect("the todos");
	assert_eq!(list.props()["phases"].as_array().map(Vec::len), Some(2));

	t.cursor_plan_outcome("p1", &PlanOutcome::Rejected(Some("Too big".to_owned())), 1_500);
	let tool = t.tool("p1").expect("the plan");
	assert_eq!((tool.status, tool.took), (ToolStatus::Done, Some(400)));
	let nodes = render(&t);
	let card = at(&nodes, "main.tool:p1").expect("the plan card");
	assert_eq!(card.props()["badges"][0]["text"], "rejected");
	assert_eq!(with_role(card, "omp.tool.context").len(), 2, "the overview and the reason");

	let mut t = Transcript::new();
	t.cursor_plan(&plan, 1_100);
	t.cursor_plan_outcome("p1", &PlanOutcome::Cancelled, 1_200);
	assert_eq!(t.tool("p1").expect("the plan").status, ToolStatus::Cancelled);

	// Unnamed phases read `Phase N`.
	let plan = CreatePlan::parse(&json!({"toolCallId": "p2", "plan": "x",
		"phases": [{"name": "Build", "todos": []}, {"name": "", "todos": []}]}))
	.expect("plan");
	t.cursor_plan(&plan, 1_300);
	let input = t
		.tool("p2")
		.expect("the plan")
		.raw_input
		.clone()
		.expect("input");
	assert_eq!(input["phases"][0]["name"], "Build");
	assert_eq!(input["phases"][1]["name"], "Phase 2");
}

#[test]
fn codex_errors_and_thread_states_notice_once() {
	let mut t = Transcript::new();
	let info =
		|codex: Value| json!({"sessionUpdate": "session_info_update", "_meta": {"codex": codex}});
	for codex in [
		json!({"error": {"message": "Overloaded", "willRetry": true}}),
		json!({"error": {"message": "Overloaded", "willRetry": true}}),
		json!({"error": {"message": "Overloaded", "willRetry": false}}),
		json!({"closed": true}),
		json!({"closed": true, "archived": true}),
		json!({"threadStatus": {"type": "idle"}}),
	] {
		apply(&mut t, info(codex), 1_000);
	}
	let notices: Vec<(Tone, &str)> = t
		.items()
		.iter()
		.filter_map(|item| match &item.entry {
			Entry::Notice { tone, text, .. } => Some((*tone, text.as_str())),
			_ => None,
		})
		.collect();
	assert_eq!(notices, [
		(Tone::Warning, "Retrying: Overloaded"),
		(Tone::Error, "Overloaded"),
		(Tone::Info, "This thread was closed"),
		(Tone::Info, "This thread was archived"),
	]);

	// In a live turn the notice goes in with its output.
	t.submit("again", 0, 2_000);
	apply(&mut t, info(json!({"error": {"message": "Rate limited", "willRetry": false}})), 2_100);
	let last = t.items().len() - 1;
	assert!(matches!(
		turn(&t, last).blocks.as_slice(),
		[Block::Notice(n)] if n.tone == Tone::Error && n.title == "Rate limited"
	));
}

#[test]
fn agent_turns_open_without_a_prompt_and_end_before_one() {
	let mut t = Transcript::new();
	t.agent_turn("background_notification", 1_000);
	apply(&mut t, said("Build finished"), 1_100);
	assert_eq!(t.items().len(), 1, "no user card");
	let bg = turn(&t, 0);
	assert_eq!((bg.status, bg.source.as_deref()), (TurnStatus::Live, Some("Background")));
	assert!(matches!(bg.blocks.as_slice(), [Block::Text(text, _)] if text == "Build finished"));
	let nodes = render(&t);
	assert_eq!(with_role(&nodes[0], "omp.turn.source").len(), 1);
	t.end_agent_turn(1_500);
	assert_eq!((turn(&t, 0).status, turn(&t, 0).took), (TurnStatus::Done, Some(500)));

	// A prompt while an agent turn runs ends that turn first.
	t.agent_turn("goal", 2_000);
	assert_eq!(turn(&t, 1).source.as_deref(), Some("Goal"));
	t.submit("thanks", 0, 2_500);
	assert_eq!(turn(&t, 1).status, TurnStatus::Done);
	apply(&mut t, said("You're welcome"), 2_600);
	// The agent turn's end doesn't touch the prompt's turn.
	t.end_agent_turn(2_700);
	assert_eq!(turn(&t, 3).status, TurnStatus::Live);
	t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 3_000);
	let answer = turn(&t, 3);
	assert_eq!((answer.status, answer.source.as_deref()), (TurnStatus::Done, None));
	assert!(matches!(answer.blocks.as_slice(), [Block::Text(text, _)] if text == "You're welcome"));
}

#[test]
fn fast_agent_parents_nest_and_status_lines_show() {
	let mut t = Transcript::new();
	t.submit("research", 0, 1_000);
	for update in [
		json!({"sessionUpdate": "tool_call", "toolCallId": "p", "title": "researcher", "kind": "other", "status": "in_progress"}),
		json!({"sessionUpdate": "tool_call", "toolCallId": "c", "title": "fetch", "kind": "fetch", "status": "completed",
			"_meta": {"parentToolCallId": "p"}}),
		json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": ""},
			"_meta": {"openhands.dev/metrics": {"status_line": "12,345 in, 987 out, 3 tools (4.1%)"}}}),
	] {
		apply(&mut t, update, 1_100);
	}
	let live = turn(&t, 1);
	assert_eq!(live.blocks.len(), 1, "the child isn't a block");
	assert!(
		live.blocks.iter().all(|b| !matches!(b, Block::Text(..))),
		"the empty chunk adds no text"
	);
	assert_eq!(live.status_line.as_deref(), Some("12,345 in, 987 out, 3 tools (4.1%)"));
	let parent = t.tool("p").expect("the parent");
	assert_eq!(parent.children, ["c"]);
	assert_eq!(t.tool("c").expect("the child").parent.as_deref(), Some("p"));

	let nodes = render(&t);
	let id = tool_node(&t, "c").expect("on screen");
	assert_eq!(id, "main.tool:p.tool:c");
	assert!(at(&nodes, &id).is_some());
	let status = with_role_in(&nodes, "omp.turn.status");
	assert_eq!(status.len(), 1);
}

/// The plan documents of turn `index`: (planId, body, removed).
fn plan_docs(t: &Transcript, index: usize) -> Vec<(String, crate::model::PlanBody, bool)> {
	turn(t, index)
		.blocks
		.iter()
		.filter_map(|b| match b {
			Block::PlanDoc(doc) => Some((doc.id.clone(), doc.body.clone(), doc.removed)),
			_ => None,
		})
		.collect()
}

#[test]
fn plan_updates_keep_one_card_per_id_and_removal_hides_it() {
	use crate::model::PlanBody;

	let mut t = Transcript::new();
	t.submit("plan it", 0, 1_000);
	let items = |entries: Value| json!({"sessionUpdate": "plan_update", "plan": {"type": "items", "planId": "p1", "entries": entries}});
	let markdown = |text: &str| json!({"sessionUpdate": "plan_update", "plan": {"type": "markdown", "planId": "p2", "content": text}});
	apply(
		&mut t,
		items(json!([
			{"content": "Read", "priority": "high", "status": "completed"},
			{"content": "Write", "priority": "medium", "status": "in_progress"},
		])),
		1_100,
	);
	apply(&mut t, markdown("# Plan\n"), 1_200);
	apply(&mut t, markdown("# Plan\n- step 1"), 1_350);
	apply(
		&mut t,
		json!({"sessionUpdate": "plan", "entries": [{"content": "v1", "priority": "low", "status": "pending"}]}),
		1_400,
	);
	assert_eq!(t.working(), Some("Write"), "a plan_update checklist says what runs");
	apply(
		&mut t,
		items(json!([{"content": "Write", "priority": "medium", "status": "in_progress"}])),
		1_500,
	);
	let docs = plan_docs(&t, 1);
	assert_eq!(docs.len(), 2, "one card per planId, replaced in place: {docs:?}");
	assert!(
		matches!(&docs[0], (id, PlanBody::Items(entries), false) if id == "p1" && entries.len() == 1)
	);
	assert!(
		matches!(&docs[1], (id, PlanBody::Markdown(text), false) if id == "p2" && text == "# Plan\n- step 1")
	);
	assert!(
		turn(&t, 1)
			.blocks
			.iter()
			.any(|b| matches!(b, Block::Plan(e) if e.len() == 1)),
		"the v1 plan is its own checklist"
	);

	let nodes = render(&t);
	let card = at(&nodes, "main.p2/plan").expect("the markdown plan");
	assert_eq!(card.props()["role"], "omp.tool.plan_mode");
	assert_eq!(card.props()["collapsed"], false, "open while the turn runs");
	assert!(find(card, "md").is_some());
	let list = at(&nodes, "main.p1/plan").expect("the items plan");
	assert_eq!(list.props()["target"], "0/1");
	assert!(find(list, "checklist").is_some());

	apply(&mut t, json!({"sessionUpdate": "plan_removed", "planId": "p2"}), 1_600);
	assert!(plan_docs(&t, 1)[1].2, "removed");
	let nodes = render(&t);
	assert!(at(&nodes, "main.p2/plan").is_none(), "a removed plan isn't drawn");
	apply(&mut t, json!({"sessionUpdate": "plan_removed", "planId": "nope"}), 1_650);

	t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 2_000);
	let nodes = render(&t);
	let list = at(&nodes, "main.p1/plan").expect("the items plan");
	assert_eq!(list.props()["collapsed"], true, "folded once the turn ended");
	t.toggle("p1/plan", false);
	assert_eq!(t.fold("p1/plan"), Some(false));
	let nodes = render(&t);
	let list = at(&nodes, "main.p1/plan").expect("the items plan");
	assert_eq!(list.props()["collapsed"], false, "the user's fold wins");

	// A replayed plan lands in a done turn.
	let mut t = Transcript::new();
	apply(&mut t, markdown("# Replayed"), 0);
	assert_eq!(turn(&t, 0).status, TurnStatus::Done);
	assert_eq!(plan_docs(&t, 0).len(), 1);
}

#[test]
fn a_file_plan_reads_a_local_file_else_links_its_uri() {
	use crate::model::PlanBody;

	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("plan doc.md");
	std::fs::write(&path, "# From file\n- one").unwrap();
	let uri = format!("file://{}", path.display()).replace(' ', "%20");
	let file = |uri: &str| json!({"sessionUpdate": "plan_update", "plan": {"type": "file", "planId": "f", "uri": uri}});
	let mut t = Transcript::new();
	t.submit("plan", 0, 1_000);
	apply(&mut t, file(&uri), 1_100);
	let docs = plan_docs(&t, 1);
	assert!(
		matches!(&docs[0].1, PlanBody::File { text: Some(text), .. } if text == "# From file\n- one"),
		"{docs:?}"
	);
	let nodes = render(&t);
	let card = at(&nodes, "main.f/plan").expect("the file plan");
	assert!(
		card.props()["target"]
			.as_str()
			.is_some_and(|name| name.ends_with("doc.md"))
	);
	assert!(find(card, "md").is_some());

	std::fs::write(&path, "x".repeat(300 << 10)).unwrap();
	apply(&mut t, file(&uri), 1_200);
	assert!(
		matches!(&plan_docs(&t, 1)[0].1, PlanBody::File { text: Some(text), .. } if text.len() == 256 << 10),
		"read up to 256 KiB"
	);

	apply(&mut t, file("https://example.com/plan.md"), 1_300);
	let docs = plan_docs(&t, 1);
	assert_eq!(docs.len(), 1);
	assert!(
		matches!(&docs[0].1, PlanBody::File { text: None, uri } if uri == "https://example.com/plan.md")
	);
	let nodes = render(&t);
	let card = at(&nodes, "main.f/plan").expect("the file plan");
	assert!(mentions(card, "https://example.com/plan.md"), "the URI is a link");
	assert!(find(card, "md").is_none());

	apply(&mut t, file("file:///no/such/plan.md"), 1_400);
	assert!(matches!(&plan_docs(&t, 1)[0].1, PlanBody::File { text: None, .. }));
}

/// A `subagent_update` of child `child` with `fields`.
fn subagent_update(child: &str, fields: Value) -> Value {
	let mut update = json!({"sessionUpdate": "subagent_update", "sessionId": child});
	for (key, value) in fields.as_object().into_iter().flatten() {
		update[key] = value.clone();
	}
	update
}

#[test]
fn native_children_share_neither_tool_ids_nor_folds_and_keep_their_own_message_order() {
	let mut t = Transcript::new();
	t.submit("Investigate", 0, 1000);
	for id in ["A", "B"] {
		apply(
			&mut t,
			subagent_update(
				id,
				json!({
					"title":"Worker", "description":"Explorer", "state":{"state":"running"}
				}),
			),
			1100,
		);
	}
	let cx = Context {
		cwd:      Path::new("/work/app"),
		now:      3000,
		terminal: &|_| None,
		name:     "Agent",
		version:  "",
		logo:     None,
	};
	let mut main = Main::child(t.observed().next().unwrap());
	let show =
		|cache: &mut Main, t: &Transcript| cache.child_nodes(t.observed().next().unwrap(), &cx);
	let early = show(&mut main, &t);
	assert_eq!(find(&early, "md").unwrap().props()["text"], "Explorer");

	// Claude sends two linked views of a launch. Codex may use a
	// different message id on the receiving session.
	let message = |id: &str| {
		json!({
			"sessionUpdate":"session_message", "messageId": id, "senderSessionId":"P", "recipientSessionId":"A",
			"content":[{"type":"text", "text":"Check the parser"}]
		})
	};
	apply(&mut t, message("out"), 1150);
	thread(&mut t, "A", message("in"), 1151);
	thread(&mut t, "A", said("Reading "), 1200);
	thread(&mut t, "A", said("parser."), 1201);
	for (id, path) in [("A", "parser.rs"), ("B", "lexer.rs")] {
		thread(
			&mut t,
			id,
			json!({"sessionUpdate":"tool_call","toolCallId":"read",
			"kind":"read","title":path,"status":"in_progress","locations":[{"path":path}]}),
			1300,
		);
	}
	let rows = t.subagents();
	assert_ne!(rows[0].name, rows[1].name);
	let mut agents = t.observed();
	assert_eq!(agents.next().unwrap().activity(), "parser.rs");
	assert_eq!(agents.next().unwrap().activity(), "lexer.rs");
	drop(agents);
	thread(
		&mut t,
		"B",
		json!({"sessionUpdate":"tool_call_update","toolCallId":"read","status":"failed"}),
		1350,
	);
	assert_eq!(t.tool("read").unwrap().status, ToolStatus::Running);
	thread(
		&mut t,
		"A",
		json!({"sessionUpdate":"tool_call_update","toolCallId":"read","status":"completed",
		"rawOutput":"1: fn parse() {}"}),
		1400,
	);
	thread(&mut t, "A", said("Done."), 1450);
	apply(
		&mut t,
		subagent_update("A", json!({"state":{"state":"idle","stopReason":"end_turn"}})),
		1500,
	);
	let root = show(&mut main, &t);
	let [assignment, before, read, after] = root.child_nodes() else {
		panic!("{root:?}")
	};
	assert_eq!(find(assignment, "md").unwrap().props()["text"], "Check the parser");
	assert_eq!(find(before, "md").unwrap().props()["text"], "Reading parser.");
	assert_eq!(read.props()["status"], "done");
	assert_eq!(find(after, "md").unwrap().props()["text"], "Done.");
	assert_eq!(t.running_subagents(), 1);
	t.observed_mut("A").unwrap().toggle("read", false);
	assert_eq!(show(&mut main, &t).child_nodes()[2].props()["collapsed"], false);
	assert_eq!(t.fold("read"), None, "opening a child must not unfold the parent's card");
	t.forget_observed();
	assert!(t.observed().next().is_none());
	assert!(!thread(&mut t, "A", said("Late"), 1600));
}

#[test]
fn a_childs_thoughts_are_sections_like_the_main_chats() {
	let mut t = Transcript::new();
	t.submit("Investigate", 0, 1000);
	apply(&mut t, subagent_update("A", json!({"title":"Worker"})), 1100);
	let cx = Context {
		cwd:      Path::new("/w"),
		now:      9000,
		terminal: &|_| None,
		name:     "Agent",
		version:  "",
		logo:     None,
	};
	let mut main = Main::child(t.observed().next().unwrap());
	let mut parts = |t: &Transcript| -> Vec<Value> {
		let root = main.child_nodes(t.observed().next().unwrap(), &cx);
		let parts = root.child_nodes().iter().map(|part| {
			let Some(section) = find(part, "section") else {
				return json!(part.props()["role"]);
			};
			let p = section.props();
			let text = &find(section, "md").unwrap().props()["text"];
			let answer = part.child_nodes().get(1).map(|md| &md.props()["text"]);
			json!([part.props()["at"], p["role"], p["collapsed"], p.get("took"), text, answer])
		});
		parts.collect()
	};
	let thought = |text| chunk("agent_thought_chunk", text, None);
	thread(&mut t, "A", thought("Look at "), 2000);
	thread(&mut t, "A", thought("the parser."), 3000);
	let live = json!([2000, "omp.thinking.live", false, null, "Look at the parser.", null]);
	assert_eq!(parts(&t), [live]);

	let read = json!({"sessionUpdate":"tool_call","toolCallId":"read","kind":"read",
		"title":"parser.rs","status":"completed"});
	thread(&mut t, "A", read, 6000);
	thread(&mut t, "A", thought("It is fine."), 7000);
	thread(&mut t, "A", said("Done."), 7500);
	thread(&mut t, "A", thought("Anything else?"), 8000);
	let idle = json!({"state":{"state":"idle","stopReason":"end_turn"}});
	apply(&mut t, subagent_update("A", idle), 8500);
	assert_eq!(parts(&t), [
		json!([2000, "omp.thinking", true, 4000, "Look at the parser.", null]),
		json!("omp.tool.read"),
		json!([7000, "omp.thinking", true, 500, "It is fine.", "Done."]),
		// No part followed to tell when it ended.
		json!([8000, "omp.thinking", true, null, "Anything else?", null]),
	]);

	// Running again, it thinks anew: the old thought stays as it ended.
	apply(&mut t, subagent_update("A", json!({"state":{"state":"running"}})), 20_000);
	thread(&mut t, "A", thought("One more look."), 21_000);
	let all = parts(&t);
	assert_eq!(all[3], json!([8000, "omp.thinking", true, null, "Anything else?", null]));
	assert_eq!(all[4], json!([21_000, "omp.thinking.live", false, null, "One more look.", null]));
}

#[test]
fn cancellation_stops_the_childs_command_but_not_its_independent_subagent() {
	let mut t = Transcript::new();
	t.submit("Review", 0, 1000);
	apply(&mut t, subagent_update("a", json!({"title":"Reviewer"})), 1100);
	thread(&mut t, "a", subagent_update("b", json!({"title":"Assistant"})), 1150);
	thread(
		&mut t,
		"a",
		json!({
			"sessionUpdate":"tool_call","toolCallId":"command","kind":"execute",
			"title":"cargo check","status":"in_progress"
		}),
		1200,
	);
	apply(
		&mut t,
		subagent_update("a", json!({"state":{"state":"idle","stopReason":"cancelled"}})),
		1700,
	);
	let command = t.tool("command").unwrap();
	assert_eq!((command.status, command.took), (ToolStatus::Cancelled, Some(500)));
	assert_eq!(t.tool("b").unwrap().status, ToolStatus::Running);
}

#[test]
fn nested_handback_is_the_childs_report_not_its_owners_assignment() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1000);
	t.subagent(None, spawned("a", "Review", "Audit", Some("Audit the parser")), 1100);
	t.subagent(Some("a"), spawned("b", "Check", "Check lexer", None), 1200);
	let report = json!({"sessionUpdate":"session_message", "messageId":"report",
		"senderSessionId":"b", "recipientSessionId":"a", "content":[{"type":"text", "text":"Lexer OK"}]});
	thread(&mut t, "b", report.clone(), 1300);
	thread(&mut t, "a", report, 1301);
	let mut agents = t.observed();
	let owner = agents.next().unwrap();
	assert_eq!(owner.prompt, "Audit the parser");
	assert_eq!(owner.parts().count(), 1);
	let child = agents.next().unwrap();
	assert_eq!(child.activity(), "Lexer OK");
	assert_eq!(child.parts().count(), 1);
}

#[test]
fn subagent_updates_announce_patch_and_map_states() {
	let mut t = Transcript::new();
	t.submit("investigate", 0, 1_000);
	apply(
		&mut t,
		subagent_update(
			"C1",
			json!({"title": "Investigator", "description": "Find the bug", "capabilities": {"cancel": {}}, "state": {"state": "running"}}),
		),
		1_100,
	);
	let rows = t.subagents();
	assert_eq!(rows.len(), 1);
	let row = &rows[0];
	assert_eq!(
		(row.id.as_str(), row.session.as_str(), row.name.as_str(), row.task.as_str()),
		("C1", "C1", "Investigator", "Find the bug")
	);
	assert_eq!((row.status, row.cancellable), (ToolStatus::Running, true));
	let card = t.tool("C1").expect("the card");
	assert_eq!(card.name, "task");
	assert_eq!(card.raw_input, Some(json!({"name": "Investigator", "prompt": "Find the bug"})));
	assert!(thread(&mut t, "C1", said("Looking."), 1_200));
	assert_eq!(t.tool("C1").expect("the card").said, "Looking.");

	apply(&mut t, subagent_update("C1", json!({"state": {"state": "requires_action"}})), 1_300);
	let card = t.tool("C1").expect("the card");
	assert_eq!((card.status, card.note), (ToolStatus::Running, Some("needs input")));

	// Omitted keeps, null clears.
	apply(&mut t, subagent_update("C1", json!({"title": null, "capabilities": null})), 1_400);
	let row = &t.subagents()[0];
	assert_eq!(
		(row.name.as_str(), row.task.as_str(), row.cancellable),
		("C1", "Find the bug", false)
	);
	let card = t.tool("C1").expect("the card");
	assert_eq!(card.raw_input, Some(json!({"prompt": "Find the bug"})));
	assert_eq!(card.title, "");

	apply(
		&mut t,
		subagent_update("C1", json!({"state": {"state": "idle", "stopReason": "end_turn"}})),
		2_000,
	);
	let card = t.tool("C1").expect("the card");
	assert_eq!((card.status, card.note, card.took), (ToolStatus::Done, None, Some(900)));
	assert_eq!(t.running_subagents(), 0);
	assert!(thread(&mut t, "C1", said(" More."), 2_100), "an idle child stays open");
	assert_eq!(t.tool("C1").expect("the card").said, "Looking. More.");

	for (state, now, status) in [
		(json!({"state": "running"}), 2_200, ToolStatus::Running),
		(json!({"state": "unknown"}), 2_300, ToolStatus::Running),
		(json!({"state": "_custom"}), 2_350, ToolStatus::Running),
		(Value::Null, 2_400, ToolStatus::Running),
		(json!({"state": "idle", "stopReason": "cancelled"}), 2_500, ToolStatus::Cancelled),
		(json!({"state": "idle", "stopReason": "refusal"}), 2_600, ToolStatus::Error),
		(
			json!({"state": "idle", "stopReason": "error",
				"error": {"code": -32603, "message": "Internal error"}}),
			2_650,
			ToolStatus::Error,
		),
		(json!({"state": "idle"}), 2_700, ToolStatus::Done),
	] {
		apply(&mut t, subagent_update("C1", json!({ "state": state })), now);
		assert_eq!(t.tool("C1").expect("the card").status, status, "{now}");
	}
	apply(&mut t, subagent_update("C1", json!({"state": {"state": "running"}})), 2_800);
	assert_eq!(t.tool("C1").expect("the card").took, None, "running again");
	assert_eq!(t.subagents().len(), 1, "every update patches the one card");
}

#[test]
fn a_child_announced_by_both_paths_is_one_card() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	t.subagent(None, spawned("C1", "Helper", "Help", Some("Help with the parser")), 1_100);
	apply(&mut t, subagent_update("C1", json!({"title": "Parser helper"})), 1_150);
	apply(&mut t, subagent_update("C2", json!({"title": "Second"})), 1_200);
	t.subagent(None, spawned("C2", "Second", "", None), 1_250);
	let rows = t.subagents();
	let names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
	assert_eq!(names, ["Parser helper", "Second"]);
	assert_eq!(
		t.tool("C1").expect("the card").raw_input,
		Some(json!({"name": "Parser helper", "prompt": "Help with the parser"})),
		"an omitted description keeps the private prompt"
	);

	// The private path settles it; the schema's `running` takes it back.
	t.subagent(None, state("C1", SubagentState::Completed), 1_300);
	assert!(thread(&mut t, "C1", said("late"), 1_350));
	assert_eq!(t.tool("C1").expect("the card").said, "", "a settled child's updates drop");
	apply(&mut t, subagent_update("C1", json!({"state": {"state": "running"}})), 1_400);
	assert!(thread(&mut t, "C1", said("again"), 1_450));
	assert_eq!(t.tool("C1").expect("the card").said, "again");
	assert_eq!(t.subagents().len(), 2);

	// A grandchild announced on its owner's session nests under it.
	assert!(thread(&mut t, "C1", subagent_update("G1", json!({"title": "Grandchild"})), 1_500));
	let rows = t.subagents();
	assert_eq!(rows.len(), 3);
	assert_eq!((rows[1].session.as_str(), rows[1].depth), ("G1", 1));
	assert_eq!(t.tool("G1").expect("the grandchild").parent.as_deref(), Some("C1"));
}

#[test]
fn session_messages_land_on_the_childs_card() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	apply(
		&mut t,
		subagent_update("C1", json!({"title": "Investigator", "description": "Look around"})),
		1_100,
	);
	let message = |id: &str, from: &str, to: &str, content: Value| {
		json!({"sessionUpdate": "session_message", "messageId": id, "senderSessionId": from,
			"recipientSessionId": to, "content": content})
	};
	let text = |text: &str| json!([{"type": "text", "text": text}]);
	let piece = |id: &str, text: &str| {
		json!({"sessionUpdate": "session_message_chunk", "messageId": id,
			"content": {"type": "text", "text": text}})
	};
	let prompt = |t: &Transcript| {
		t.tool("C1")
			.and_then(|c| c.raw_input.as_ref())
			.and_then(|i| i.get("prompt"))
			.and_then(Value::as_str)
			.map(str::to_owned)
	};
	let output = |t: &Transcript| t.tool("C1").expect("the card").said.clone();

	// Sent to the child: its prompt, which a later description doesn't
	// replace.
	apply(&mut t, message("m1", "P", "C1", text("Check parser.rs")), 1_200);
	assert_eq!(prompt(&t).as_deref(), Some("Check parser.rs"));
	apply(&mut t, subagent_update("C1", json!({"description": "Parser"})), 1_250);
	assert_eq!(prompt(&t).as_deref(), Some("Check parser.rs"));
	assert_eq!(t.subagents()[0].task, "Parser");

	// Sent by the child: what it said, streamed before and after the
	// upsert naming it (chunks name no participants), replaced, cleared.
	apply(&mut t, piece("m2", "Parser "), 1_300);
	assert_eq!(output(&t), "", "held until an upsert places it");
	apply(
		&mut t,
		json!({"sessionUpdate": "session_message", "messageId": "m2",
		"senderSessionId": "C1", "recipientSessionId": "P"}),
		1_305,
	);
	assert_eq!(output(&t), "Parser ");
	apply(&mut t, piece("m2", "is fine."), 1_310);
	assert_eq!(output(&t), "Parser is fine.");
	apply(&mut t, message("m2", "C1", "P", text("Parser is fine!")), 1_320);
	assert_eq!(output(&t), "Parser is fine!");
	apply(&mut t, message("m2", "C1", "P", Value::Null), 1_330);
	assert_eq!(output(&t), "");
	// An upsert without content keeps the text.
	apply(&mut t, json!({"sessionUpdate": "session_message", "messageId": "m1"}), 1_340);
	assert_eq!(prompt(&t).as_deref(), Some("Check parser.rs"));

	// On the child's own session, unnamed: received.
	assert!(thread(
		&mut t,
		"C1",
		json!({"sessionUpdate": "session_message", "messageId": "m3", "content": text("Also check the lexer")}),
		1_400
	));
	assert_eq!(prompt(&t).as_deref(), Some("Also check the lexer"));

	// What its own stream already said isn't repeated.
	assert!(thread(&mut t, "C1", said("Done here."), 1_500));
	apply(&mut t, message("m4", "C1", "P", text("Done here.")), 1_510);
	assert_eq!(output(&t), "Done here.");
	apply(&mut t, message("m5", "C1", "P", text("Summary.")), 1_520);
	assert_eq!(output(&t), "Done here.\n\nSummary.");

	// A message between unknown sessions is dropped, with what streamed
	// before its upsert.
	apply(&mut t, piece("m6", "not "), 1_590);
	apply(&mut t, message("m6", "X", "Y", text("not ours")), 1_600);
	assert_eq!(output(&t), "Done here.\n\nSummary.");
	assert!(t.unplaced.is_empty());
	assert_eq!(t.items().len(), 2, "no entry for it");
}

#[test]
fn fork_points_name_the_last_message_with_its_fingerprint_and_occurrence() {
	use stencil_acp::ext::fingerprint;

	let mut t = Transcript::new();
	let read = |id: &str| json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": "Read a.rs", "kind": "read", "status": "completed"});
	let done = json!({"stopReason": "end_turn"});
	// 1: one message.
	t.submit("a", 0, 1_000);
	apply(&mut t, chunk("agent_message_chunk", "Same answer", Some("msg_1")), 1_100);
	t.end_turn(End::Response(done.clone()), 1_200);
	// 3: the same text again, split by a call.
	t.submit("b", 0, 2_000);
	apply(&mut t, chunk("agent_thought_chunk", "hmm", Some("msg_2")), 2_050);
	apply(&mut t, chunk("agent_message_chunk", "Same ", Some("msg_2")), 2_100);
	apply(&mut t, read("r1"), 2_150);
	apply(&mut t, chunk("agent_message_chunk", "answer", Some("msg_2")), 2_200);
	t.end_turn(End::Response(done.clone()), 2_300);
	// 5: two messages; the last one forks.
	t.submit("c", 0, 3_000);
	apply(&mut t, chunk("agent_message_chunk", "Same answer", Some("msg_3")), 3_100);
	apply(&mut t, chunk("agent_message_chunk", "Same answer", Some("msg_4")), 3_200);
	t.end_turn(End::Response(done.clone()), 3_300);
	// 7: segments of one message.
	t.submit("d", 0, 4_000);
	apply(&mut t, chunk("agent_message_chunk", "Part one. ", Some("msg_5:segment:1")), 4_100);
	apply(&mut t, read("r2"), 4_150);
	apply(&mut t, chunk("agent_message_chunk", "Part two.", Some("msg_5:segment:2")), 4_200);
	t.end_turn(End::Response(done.clone()), 4_300);
	// 9: no ids.
	t.submit("e", 0, 5_000);
	apply(&mut t, chunk("agent_message_chunk", "Same answer", None), 5_100);
	t.end_turn(End::Response(done), 5_200);

	let point = |index: usize| t.fork_point(index).expect("a fork point");
	let same = Some(fingerprint("Same answer"));
	assert_eq!(point(1), ForkPoint {
		message_id:  "msg_1".into(),
		fingerprint: same.clone(),
		occurrence:  Some(1),
	});
	assert_eq!(point(3), ForkPoint {
		message_id:  "msg_2".into(),
		fingerprint: same.clone(),
		occurrence:  Some(2),
	});
	assert_eq!(point(5), ForkPoint {
		message_id:  "msg_4".into(),
		fingerprint: same,
		occurrence:  Some(4),
	});
	assert_eq!(point(7), ForkPoint {
		message_id:  "msg_5:segment:2".into(),
		fingerprint: Some(fingerprint("Part one. Part two.")),
		occurrence:  Some(1),
	});
	assert_eq!(t.fork_point(9), None, "no message id");
	assert_eq!(t.fork_point(0), None, "a user entry");

	// Rewinding to a prompt cuts after the answer before it.
	let (first, seventh) = (point(1), point(7));
	t.submit("f", 0, 6_000);
	assert_eq!(t.rewind_point(0, true), Some(Rewind::Start));
	assert_eq!(t.rewind_point(2, true), Some(Rewind::At(first)));
	assert_eq!(t.rewind_point(8, true), Some(Rewind::At(seventh)));
	assert_eq!(t.rewind_point(8, false), Some(Rewind::WithContext(8)), "whole forks cannot cut");
	assert_eq!(t.rewind_point(10, true), Some(Rewind::WithContext(10)), "no message id");
	assert_eq!(t.rewind_point(1, true), None, "a turn");

	let nodes = render(&t);
	for entry in [0, 2, 4, 10] {
		let card = at(&nodes, &format!("main.e{}", t.items()[entry].id)).expect("the card");
		assert!(
			with_role(card, "omp.user.tool")
				.iter()
				.any(|b| b.props()["key"] == "edit")
		);
	}
}

#[test]
fn a_steer_doesnt_split_a_message_for_its_fork_point() {
	use stencil_acp::ext::fingerprint;

	let mut t = Transcript::new();
	let done = json!({"stopReason": "end_turn"});
	t.submit("a", 0, 1_000);
	apply(&mut t, chunk("agent_message_chunk", "Same answer", Some("msg_0")), 1_050);
	t.end_turn(End::Response(done.clone()), 1_080);
	// 3: one message split by a steer (4 is the steer, 5 the segment).
	t.submit("b", 0, 1_100);
	apply(&mut t, chunk("agent_message_chunk", "Same ", Some("msg_1")), 1_150);
	t.steer("more", 0, 1_200);
	apply(&mut t, chunk("agent_message_chunk", "answer", Some("msg_1")), 1_250);
	t.end_turn(End::Response(done), 1_300);
	assert_eq!(
		t.fork_point(5),
		Some(ForkPoint {
			message_id:  "msg_1".into(),
			fingerprint: Some(fingerprint("Same answer")),
			occurrence:  Some(2),
		})
	);
}

#[test]
fn a_subagent_outlives_its_parent_turn_until_its_own_state() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	t.subagent(None, spawned("c2", "Helper", "Help", None), 1_100);
	assert!(thread(
		&mut t,
		"c2",
		json!({"sessionUpdate": "tool_call", "toolCallId": "k1", "title": "grep", "kind": "search", "status": "pending"}),
		1_150,
	));
	t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 1_200);
	assert!(!t.tool("c2").expect("the card").status.settled(), "still running");
	assert!(!t.tool("k1").expect("its call").status.settled(), "its call too");
	assert_eq!(t.running_subagents(), 1);
	t.subagent(None, state("c2", SubagentState::Completed), 1_500);
	assert_eq!(t.tool("c2").expect("the card").status, ToolStatus::Done);
	assert_eq!(t.running_subagents(), 0);
}

#[test]
fn the_agent_exiting_cancels_subagents_left_running_by_earlier_turns() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	t.subagent(None, spawned("c2", "Helper", "Help", None), 1_100);
	t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 1_200);
	t.submit("next", 0, 1_300);
	t.end_turn(End::Interrupted, 1_400);
	assert!(!t.tool("c2").expect("the card").status.settled(), "a turn ending spares it");
	t.agent_gone(1_500);
	assert_eq!(t.tool("c2").expect("the card").status, ToolStatus::Cancelled);
	assert_eq!(t.running_subagents(), 0);
}
