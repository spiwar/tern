use std::{
	io,
	path::{Path, PathBuf},
	process::Command,
	time::{Duration, Instant},
};

use jiff::Timestamp;
use serde_json::json;
use stencil_acp::{
	Event, RpcError,
	catalog::{Launch as Via, Source},
	ext::{QuotaStatus, SteerOutcome, cursor},
};
use tern_sdk::ui::Node;

use super::{
	agent::{client_caps, thinking, thinking_meta},
	answers::advertised_name,
	commands::{log_name, log_text, next_mode, next_value},
	events::{owner, turn_is_ours},
	input::{Escape, Shortcut, escape, plan_outcome, shortcut},
	prompts::{
		Gate, Lane, decoded_len, enqueue, limit_images, preempted_end, run_status, settled_of, taken,
	},
	render::{legacy_current, placeholder},
	requests::{Cancel, Pending, Scope, Sheet, withdrawn_error},
	session::{
		config_pick, legacy_find, list_request, mcp_for, merge_meta, place_of, saved_model,
		usable_dirs,
	},
	sign_in::{AuthNeed, auth_need, merge_methods},
	*,
};
use crate::{
	model::{Block, Tone},
	transcript::End,
	view::dock::{self, Delivery, Dock},
};

mod news;

/// `name` with modifiers (`"ctrl+r"`, `"shift+tab"`, a typed `"?"`).
fn chord(chord: &str) -> tern_sdk::Key {
	let mut key = tern_sdk::Key::default();
	let mut name = chord;
	while let Some((modifier, rest)) = name.split_once('+').filter(|(_, rest)| !rest.is_empty()) {
		match modifier {
			"ctrl" => key.ctrl = true,
			"alt" => key.alt = true,
			"shift" => key.shift = true,
			_ => break,
		}
		name = rest;
	}
	key.name = name.to_owned();
	if !(key.ctrl || key.alt) && name.chars().count() == 1 {
		key.text = Some(name.to_owned());
	}
	key
}

#[test]
fn claude_code_keys_reach_their_shortcuts() {
	for (keys, expected) in [
		("escape", Shortcut::Escape),
		("shift+tab", Shortcut::CycleThinking),
		("alt+m", Shortcut::CycleMode),
		("alt+up", Shortcut::Unqueue),
		("ctrl+enter", Shortcut::FollowUp),
		("ctrl+q", Shortcut::FollowUp),
		("ctrl+r", Shortcut::SearchHistory),
		("alt+p", Shortcut::PickModel),
		("alt+t", Shortcut::CycleThinking),
		("ctrl+o", Shortcut::ExpandAll),
		("ctrl+t", Shortcut::Todos),
	] {
		for empty in [true, false] {
			assert_eq!(shortcut(&chord(keys), empty), Some(expected), "{keys}");
		}
	}
	// On an empty draft only: elsewhere Ctrl+D deletes and `?` types.
	assert_eq!(shortcut(&chord("ctrl+d"), true), Some(Shortcut::Quit));
	assert_eq!(shortcut(&chord("ctrl+d"), false), None);
	assert_eq!(shortcut(&chord("?"), true), Some(Shortcut::Help));
	assert_eq!(shortcut(&chord("?"), false), None);
	// The composer's own keys pass.
	for keys in ["enter", "ctrl+j", "ctrl+_", "tab", "up", "a", "/", "@", "!", "#"] {
		assert_eq!(shortcut(&chord(keys), true), None, "{keys}");
	}
}

#[test]
fn esc_stops_a_turn_and_clears_a_draft_only_on_a_second_press() {
	assert_eq!(escape(true, true, true), Escape::Stop);
	assert_eq!(escape(true, false, false), Escape::Stop);
	assert_eq!(escape(false, true, false), Escape::Arm);
	assert_eq!(escape(false, true, true), Escape::Clear);
	assert_eq!(escape(false, false, false), Escape::Arm);
	assert_eq!(escape(false, false, true), Escape::Rewind);
}

#[test]
fn alt_m_cycles_claudes_modes_through_plan_and_wraps() {
	let modes: acp::SessionModeState = serde_json::from_value(json!({
		"currentModeId": "default",
		"availableModes": [
			{"id": "default", "name": "Default"},
			{"id": "acceptEdits", "name": "Accept Edits"},
			{"id": "plan", "name": "Plan Mode"},
			{"id": "bypassPermissions", "name": "Bypass Permissions"},
		],
	}))
	.expect("modes");
	let next = |current| next_mode(&modes, current).0.to_string();
	assert_eq!(next(Some("acceptEdits")), "plan");
	assert_eq!(next(Some("bypassPermissions")), "default");
	assert_eq!(next(None), "default");
}

#[test]
fn shift_tab_steps_the_thought_level_and_leaves_other_options() {
	let config: Vec<acp::SessionConfigOption> = serde_json::from_value(json!([
		{"id": "model", "name": "Model", "category": "model", "type": "select",
			"currentValue": "opus", "options": [{"value": "sonnet", "name": "Sonnet"}, {"value": "opus", "name": "Opus"}]},
		{"id": "effort", "name": "Thinking", "category": "thought_level", "type": "select",
			"currentValue": "high", "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]},
	]))
	.expect("config");
	let (id, value) =
		next_value(&config, &acp::SessionConfigOptionCategory::ThoughtLevel).expect("a level");
	assert_eq!((&*id.0, &*value.0), ("effort", "low"));
	assert_eq!(next_value(&config, &acp::SessionConfigOptionCategory::Mode), None);
}

#[test]
fn spawns_on_the_open_or_opening_session_are_root_others_nest() {
	let (open, child) = (acp::SessionId::new("sess-P"), acp::SessionId::new("a7f3c2"));
	assert_eq!(owner(&open, Some(&open), None), None);
	assert_eq!(owner(&child, Some(&open), None), Some("a7f3c2"));
	// A load replays the opening session's spawns before it is adopted.
	assert_eq!(owner(&open, None, Some(&open)), None);
	assert_eq!(owner(&child, Some(&child), Some(&open)), None);
	assert_eq!(owner(&child, None, Some(&open)), Some("a7f3c2"));
	// A session being created has no id yet: its spawns are root.
	assert_eq!(owner(&child, None, None), None);
}

#[test]
fn only_injected_and_started_turns_keep_a_steer_out_of_the_queue() {
	let outcome = |result: Value| SteerOutcome::parse(&result);
	assert!(taken(outcome(json!({"outcome": "injected"}))));
	assert!(taken(outcome(json!({"outcome": "startedNewTurn"}))));
	assert!(!taken(outcome(json!({"outcome": "promptRequired", "reason": "noRunningTurn"}))));
	assert!(!taken(outcome(json!({"outcome": "failed"}))));
	assert!(!taken(outcome(json!({}))));
	assert!(!taken(None));
}

/// A gate with a session, an idle agent that takes steers.
const IDLE: Gate = Gate {
	session:  true,
	settling: false,
	turn:     false,
	stopping: false,
	steering: false,
	steers:   true,
	owed:     false,
};

#[test]
fn an_unanswered_steer_holds_every_submission_and_the_queue() {
	let running = Gate { turn: true, ..IDLE };
	assert_eq!(running.lane(Delivery::Interrupt), Lane::Steer);
	// A second steer, or a prompt after the turn ended, would overtake
	// the first if it were refused.
	assert_eq!(Gate { steering: true, ..running }.lane(Delivery::Interrupt), Lane::Queue);
	assert_eq!(Gate { steering: true, ..IDLE }.lane(Delivery::Interrupt), Lane::Queue);
	assert!(!Gate { steering: true, ..IDLE }.drains());
	assert!(IDLE.drains());
	assert_eq!(IDLE.lane(Delivery::Interrupt), Lane::Prompt);
}

#[test]
fn enter_interrupts_a_running_turn_and_a_follow_up_waits_for_it() {
	let running = Gate { turn: true, ..IDLE };
	let plain = Gate { steers: false, ..running };
	// Without steering the turn stops so the prompt goes next.
	assert_eq!(plain.lane(Delivery::Interrupt), Lane::Interrupt);
	// A turn already stopping isn't stopped again.
	assert_eq!(Gate { stopping: true, ..plain }.lane(Delivery::Interrupt), Lane::Queue);
	assert_eq!(Gate { stopping: true, ..running }.lane(Delivery::Interrupt), Lane::Queue);
	// A follow-up neither steers nor stops the turn, and starts one when idle.
	assert_eq!(running.lane(Delivery::FollowUp), Lane::Queue);
	assert_eq!(plain.lane(Delivery::FollowUp), Lane::Queue);
	assert_eq!(IDLE.lane(Delivery::FollowUp), Lane::Prompt);
	assert!(!running.drains());
	assert_eq!(Gate { session: false, ..IDLE }.lane(Delivery::Interrupt), Lane::Queue);
	assert!(!Gate { session: false, ..IDLE }.drains());
}

/// A queued prompt `text` without images, sent with Enter.
fn queued(text: &str) -> Queued {
	Queued {
		text:        text.to_owned(),
		attachments: Vec::new(),
		delivery:    Delivery::Interrupt,
	}
}

/// A queued follow-up `text` without images, sent with Ctrl+Enter.
fn follow_up(text: &str) -> Queued {
	Queued { delivery: Delivery::FollowUp, ..queued(text) }
}

#[test]
fn prompts_that_interrupt_queue_ahead_of_follow_ups() {
	let mut queue = Vec::new();
	enqueue(&mut queue, follow_up("X"));
	enqueue(&mut queue, queued("A"));
	enqueue(&mut queue, follow_up("Y"));
	enqueue(&mut queue, queued("B"));
	assert_eq!(texts(&queue), ["A", "B", "X", "Y"]);
	// A refused steer goes back among them, never behind a follow-up.
	Steer { prompt: queued("S"), images: vec![], media: Vec::new(), before: 4 }.requeue(&mut queue);
	assert_eq!(texts(&queue), ["A", "B", "S", "X", "Y"]);
}

/// The queue's texts, in order.
fn texts(queue: &[Queued]) -> Vec<&str> {
	queue.iter().map(|q| q.text.as_str()).collect()
}

#[test]
fn a_refused_steer_requeues_between_earlier_and_later_submissions() {
	// X was queued before steer A; B and C while A was out.
	let mut queue = vec![queued("X"), queued("B"), queued("C")];
	Steer { prompt: queued("A"), images: vec![], media: Vec::new(), before: 1 }.requeue(&mut queue);
	assert_eq!(texts(&queue), ["X", "A", "B", "C"]);
	// Nothing queued before it: it goes first.
	let mut queue = vec![queued("B")];
	Steer { prompt: queued("A"), images: vec![], media: Vec::new(), before: 0 }.requeue(&mut queue);
	assert_eq!(texts(&queue), ["A", "B"]);
	// Earlier prompts pulled back out: it never lands past the end.
	let mut queue = Vec::new();
	Steer { prompt: queued("A"), images: vec![], media: Vec::new(), before: 2 }.requeue(&mut queue);
	assert_eq!(texts(&queue), ["A"]);
}

#[test]
fn a_withdrawn_or_cancelled_url_sheet_past_continue_gets_nothing_more() {
	let answered = Sheet::Link { elicitation: "e1".to_owned(), answered: true };
	assert!(!answered.owed());
	assert_eq!(answered.cancelled(), None);
	let open = Sheet::Link { elicitation: "e1".to_owned(), answered: false };
	assert!(open.owed());
	assert_eq!(open.cancelled(), Some(json!({"action": "cancel"})));
	assert_eq!(Sheet::Ask.cancelled(), Some(json!({"action": "cancel"})));
}

#[test]
fn cancelled_sheets_answer_in_their_requests_shape() {
	assert_eq!(Sheet::Permission.cancelled(), Some(json!({"outcome": {"outcome": "cancelled"}})));
	assert_eq!(Sheet::CursorAsk.cancelled(), Some(cursor::AskOutcome::Cancelled.to_result()));
	let plan = Sheet::Plan { tool_call: "t1".to_owned() };
	assert_eq!(plan.cancelled(), Some(cursor::PlanOutcome::Cancelled.to_result()));
	assert_eq!(withdrawn_error().code, -32800);
}

#[test]
fn esc_ends_its_sessions_requests_and_its_prompts_only() {
	let session =
		Scope::of(&acp::ElicitationSessionScope::new(acp::SessionId::new("sess-A")).into());
	assert_eq!(session, Scope::Session("sess-A".to_owned()));
	let request = Scope::of(&acp::ElicitationRequestScope::new(acp::RequestId::Number(7)).into());
	assert_eq!(request, Scope::Request(7));
	let named =
		Scope::of(&acp::ElicitationRequestScope::new(acp::RequestId::Str("x".into())).into());
	assert_eq!(named, Scope::Unscoped);

	let esc = Cancel { session: Some("sess-A"), requests: &[7] };
	assert!(session.ends(&esc));
	assert!(request.ends(&esc));
	assert!(Scope::Turn.ends(&esc));
	assert!(!Scope::Unscoped.ends(&esc));
	let other = Cancel { session: Some("sess-B"), requests: &[8] };
	assert!(!session.ends(&other));
	assert!(!request.ends(&other));
	// Withdrawing a request of ours ends only what it scopes, not the turn.
	let withdrawn = Cancel { session: None, requests: &[7] };
	assert!(request.ends(&withdrawn));
	assert!(!session.ends(&withdrawn));
	assert!(!Scope::Turn.ends(&withdrawn));
}

#[test]
fn an_approval_closes_once_its_call_settles_without_an_answer() {
	/// A subagent's call: its conversation id, then the call's.
	const CALL: &str = "3b3f949c-742c-4ba1-92fc-0f589485e94a:call_RC";
	let mut chat = Chat::agy();
	chat.submit("Check the exit code", Delivery::Interrupt);
	for (id, call, title) in [(1, CALL, "echo sub-ok; exit 3"), (2, "call_LS", "ls")] {
		let request = serde_json::from_value(json!({"sessionId": "s1",
			"toolCall": {"toolCallId": call, "title": title, "kind": "execute", "status": "pending"},
			"options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"},
				{"optionId": "deny", "name": "Deny", "kind": "reject_once"}]}))
		.expect("a permission request");
		chat
			.app
			.event(&mut chat.ui, Event::Permission { id: json!(id), request });
	}
	let mut asks_after = |session: &str, call: &str, status: &str| {
		let update = serde_json::from_value(
			json!({"sessionUpdate": "tool_call_update", "toolCallId": call, "status": status}),
		)
		.expect("a call's update");
		let note = acp::SessionNotification::new(acp::SessionId::new(session.to_owned()), update);
		chat.app.event(&mut chat.ui, Event::Update(note));
		chat.app.show_waiting();
		chat
			.app
			.requests
			.blocker()
			.map(|(_, title)| title.to_owned())
	};
	let first = Some("echo sub-ok; exit 3".to_owned());
	assert_eq!(asks_after("s1", CALL, "pending"), first);
	assert_eq!(asks_after("s1", "call_RF", "failed"), first, "another call");
	assert_eq!(asks_after("child", CALL, "failed"), first, "another session's call");
	// What agy 1.6.3 sends after 60 seconds without an answer.
	assert_eq!(asks_after("s1", CALL, "in_progress"), first);
	assert_eq!(asks_after("s1", CALL, "failed").as_deref(), Some("ls"), "the next approval");
	assert_eq!(
		chat.wire(2)[1],
		json!({"jsonrpc": "2.0", "id": 1, "result": {"outcome": {"outcome": "cancelled"}}})
	);
}

#[test]
fn mcp_servers_go_by_the_agents_transports() {
	let servers = vec![
		acp::McpServer::Stdio(acp::McpServerStdio::new("files", "/usr/bin/mcp-files")),
		acp::McpServer::Http(acp::McpServerHttp::new("docs", "https://mcp.example/docs")),
		acp::McpServer::Sse(acp::McpServerSse::new("events", "https://mcp.example/sse")),
	];
	// Goose and Kimi: HTTP only.
	let (kept, skipped) = mcp_for(&servers, &acp::McpCapabilities::new().http(true));
	assert_eq!(kept, servers[..2]);
	assert_eq!(skipped, ["events"]);
	// Vibe: none, stdio still goes.
	let (kept, skipped) = mcp_for(&servers, &acp::McpCapabilities::new());
	assert_eq!(kept, servers[..1]);
	assert_eq!(skipped, ["docs", "events"]);
	let both = acp::McpCapabilities::new().http(true).sse(true);
	let (kept, skipped) = mcp_for(&servers, &both);
	assert_eq!(kept, servers);
	assert!(skipped.is_empty());
}

#[test]
fn only_existing_absolute_directories_are_added() {
	let tmp = std::env::temp_dir();
	let missing = tmp.join("tern-acp-no-such-dir-4f1c");
	let relative = PathBuf::from("relative/dir");
	let dirs = vec![tmp.clone(), relative.clone(), missing.clone()];
	let (kept, skipped) = usable_dirs(&dirs);
	assert_eq!(kept, [tmp]);
	assert_eq!(skipped, [&relative, &missing]);
}

#[test]
fn auth_errors_and_gooses_missing_provider_open_the_sign_in_sheet() {
	let err = |code: i64, message: &str| RpcError { code, message: message.to_owned(), data: None };
	assert_eq!(
		auth_need(&err(-32000, "This client is no longer supported for Gemini Code Assist")),
		AuthNeed::SignIn
	);
	assert_eq!(
		auth_need(&err(
			-32603,
			"Failed to resolve provider: Configuration value not found: GOOSE_PROVIDER"
		)),
		AuthNeed::Configure
	);
	assert_eq!(auth_need(&err(-32603, "Internal error")), AuthNeed::None);
	assert_eq!(auth_need(&err(-32602, "Failed to resolve provider")), AuthNeed::None);
}

#[test]
fn images_past_the_agents_limits_stay_behind() {
	// `bytes` a multiple of 3: unpadded base64.
	let image = |bytes: usize| {
		acp::ContentBlock::Image(acp::ImageContent::new("AAAA".repeat(bytes / 3), "image/png"))
	};
	assert_eq!(decoded_len("AAAA"), 3);
	assert_eq!(decoded_len("AAA="), 2);
	assert_eq!(decoded_len("AA=="), 1);
	let blocks = vec![
		acp::ContentBlock::Text(acp::TextContent::new("look")),
		image(9),
		image(99),
		image(21),
		image(30),
	];
	let limits = ext::ImageLimits { max_bytes: Some(50), max_images: Some(2) };
	let mut prompt = crate::prompt::Prompt {
		blocks,
		images: vec![None, Some("large".into()), Some("kept".into()), Some("extra".into())],
		dropped: 0,
		media: Vec::new(),
	};
	assert_eq!(limit_images(&mut prompt, &limits), 2);
	assert_eq!(prompt.images, [None, Some("kept".into())]);
	let blocks = prompt.blocks;
	let kept: Vec<u64> = blocks
		.iter()
		.filter_map(|b| match b {
			acp::ContentBlock::Image(i) => Some(decoded_len(&i.data)),
			_ => None,
		})
		.collect();
	assert_eq!(kept, [9, 21]);
	assert_eq!(blocks.len(), 3);
	let mut free = crate::prompt::Prompt {
		blocks:  vec![image(9_999)],
		images:  vec![None],
		dropped: 0,
		media:   Vec::new(),
	};
	assert_eq!(limit_images(&mut free, &ext::ImageLimits::default()), 0);
}

#[test]
fn a_plan_sheets_answer_reads_back_as_its_outcome() {
	for outcome in [
		cursor::PlanOutcome::Accepted,
		cursor::PlanOutcome::Rejected(Some("smaller steps".to_owned())),
		cursor::PlanOutcome::Rejected(None),
		cursor::PlanOutcome::Cancelled,
	] {
		assert_eq!(plan_outcome(&outcome.to_result()), outcome);
	}
	assert_eq!(plan_outcome(&json!({})), cursor::PlanOutcome::Cancelled);
}

#[test]
fn launch_options_pick_config_values_by_id_then_name() {
	// Antigravity's: models without their thinking levels, which a level
	// option of its own picks.
	let config: Vec<acp::SessionConfigOption> = serde_json::from_value(json!([
		{"id": "model", "name": "Model", "category": "model", "type": "select",
			"currentValue": "gemini-4-neon", "options": [
				{"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
				{"value": "gemini-4-carbon", "name": "Gemini 4 Carbon"}]},
		{"id": "thought_level", "name": "Thinking Level", "category": "thought_level",
			"type": "select", "currentValue": "high", "options": [
				{"value": "high", "name": "High"}, {"value": "xhigh", "name": "Extra"}]},
	]))
	.expect("config");
	let pick = |category, wanted| {
		config_pick(&config, &category, wanted)
			.map(|(id, value, current)| (id.0.to_string(), value.0.to_string(), current))
	};
	let model = acp::SessionConfigOptionCategory::Model;
	let level = acp::SessionConfigOptionCategory::ThoughtLevel;
	let hit = |id: &str, value: &str, current| Some((id.to_owned(), value.to_owned(), current));
	assert_eq!(pick(model.clone(), "gemini 4 carbon"), hit("model", "gemini-4-carbon", false));
	assert_eq!(pick(model.clone(), "gemini-4-neon"), hit("model", "gemini-4-neon", true));
	// Its legacy list's id, which `--model` then sets.
	assert_eq!(pick(model, "gemini-4-neon-high"), None);
	assert_eq!(pick(level.clone(), "xhigh"), hit("thought_level", "xhigh", false));
	assert_eq!(pick(level.clone(), "extra"), hit("thought_level", "xhigh", false));
	assert_eq!(pick(level, "max"), None);
	assert_eq!(pick(acp::SessionConfigOptionCategory::Mode, "plan"), None);
}

#[test]
fn saved_antigravity_model_resolves_orchestrators_and_separate_effort() {
	let dir = tempfile::tempdir().expect("home");
	let folder = dir.path().join(".gemini/antigravity-cli");
	std::fs::create_dir_all(&folder).expect("settings folder");
	let path = folder.join("settings.json");
	std::fs::write(&path, r#"{"model":" Orchestrator (Neon) ","other":true}"#).expect("settings");
	let saved = crate::agy::default_model(dir.path()).expect("model");
	let config: Vec<acp::SessionConfigOption> = serde_json::from_value(json!([
		{"id":"model","name":"Model","category":"model","type":"select","currentValue":"neon",
		"options":[{"value":"neon","name":"Gemini Neon"},{"value":"orch","name":"Orchestrator (Neon)"}]},
		{"id":"level","name":"Effort","category":"thought_level","type":"select","currentValue":"low",
		"options":[{"value":"xhigh","name":"Extra"},{"value":"low","name":"Low"}]}
	]))
	.expect("options");
	let pick = |s: &str| saved_model(&config, None, s);
	assert!(
		matches!(pick(&saved), Some((crate::overlay::ModelChoice::Config(_, id), None)) if &*id.0 == "orch")
	);
	assert!(matches!(pick("Gemini Neon (XHigh)"), Some((_, Some(id))) if &*id.0 == "xhigh"));
	assert!(pick("Gemini Neon (Low)").is_none());
	assert!(pick("Retired").is_none());
	std::fs::write(path, "{").expect("incomplete settings");
	assert!(crate::agy::default_model(dir.path()).is_none());
}

#[test]
fn saved_antigravity_model_under_its_older_name_resolves_through_its_id() {
	// agy 1.6.1's `session/new`, trimmed. Its CLI still resolves names that
	// earlier versions saved, such as `Gemini 4 Neon (XHigh)`.
	let session = json!({
		"sessionId": "s",
		"models": {"currentModelId": "gemini-4-neon-high", "availableModels": [
			{"modelId": "gemini-4-neon-high", "name": "Gemini Neon (High)"},
			{"modelId": "gemini-4-neon-xhigh", "name": "Gemini Neon (XHigh)"},
			{"modelId": "gemini-4-carbon-high", "name": "Gemini Carbon (High)"}]},
		"configOptions": [
			{"id": "model", "name": "Model", "category": "model", "type": "select",
				"currentValue": "gemini-4-neon", "options": [
					{"value": "gemini-4-neon", "name": "Gemini Neon"},
					{"value": "gemini-4-carbon", "name": "Gemini Carbon"}]},
			{"id": "thought_level", "name": "Thinking Level", "category": "thought_level",
				"type": "select", "currentValue": "high", "options": [
					{"value": "high", "name": "High"}, {"value": "xhigh", "name": "Extra"}]}]
	});
	let legacy = legacy::Models::from_response(&session).expect("models state");
	let config: Vec<acp::SessionConfigOption> =
		serde_json::from_value(session["configOptions"].clone()).expect("options");
	let pick = |saved: &str| {
		saved_model(&config, Some(&legacy), saved).map(|(model, effort)| match model {
			crate::overlay::ModelChoice::Config(_, value) => {
				(value.0.to_string(), effort.map(|e| e.0.to_string()))
			},
			crate::overlay::ModelChoice::Legacy(id) => (id, None),
		})
	};
	assert_eq!(
		pick("Gemini 4 Neon (XHigh)"),
		Some(("gemini-4-neon".to_owned(), Some("xhigh".to_owned())))
	);
	assert!(pick("Gemini 4 Neon (High)").is_none(), "already the session's model");
	assert!(pick("Gemini 3 Pro (High)").is_none());
}

#[test]
fn legacy_models_match_by_id_then_name_and_show_by_name() {
	let models = legacy::Models::from_response(&json!({
		"sessionId": "s",
		"models": {
			"currentModelId": "gemini-2.5-pro",
			"availableModels": [
				{"modelId": "gemini-2.5-pro", "name": "Gemini 2.5 Pro"},
				{"modelId": "gemini-2.5-flash", "name": "Gemini 2.5 Flash"}
			]
		}
	}))
	.expect("models state");
	assert_eq!(legacy_current(&models), "Gemini 2.5 Pro");
	assert_eq!(
		legacy_find(&models, "gemini-2.5-flash").map(|m| m.id.as_str()),
		Some("gemini-2.5-flash")
	);
	assert_eq!(
		legacy_find(&models, "gemini 2.5 flash").map(|m| m.id.as_str()),
		Some("gemini-2.5-flash")
	);
	assert!(legacy_find(&models, "gpt-5").is_none());
}

#[test]
fn a_custom_agent_without_a_name_takes_the_advertised_one() {
	let agent = |name: &str, source: Source| stencil_acp::catalog::Agent {
		id: "my-agent".to_owned(),
		name: name.to_owned(),
		cli: None,
		cli_path: None,
		launch: Via::Command {
			program: "my-agent".to_owned(),
			args:    Vec::new(),
			env:     Vec::new(),
		},
		source,
		version: None,
		icon: stencil_acp::catalog::AgentIcon::None,
		installed: None,
		available: true,
		typed: false,
	};
	let info = acp::Implementation::new("fast-agent", "0.3").title("Fast Agent".to_owned());
	assert_eq!(
		advertised_name(&agent("my-agent", Source::Custom), &info).as_deref(),
		Some("Fast Agent")
	);
	assert_eq!(advertised_name(&agent("", Source::Custom), &info).as_deref(), Some("Fast Agent"));
	let untitled = acp::Implementation::new("fast-agent", "0.3");
	assert_eq!(
		advertised_name(&agent("", Source::Custom), &untitled).as_deref(),
		Some("fast-agent")
	);
	assert_eq!(advertised_name(&agent("Mine", Source::Custom), &info), None);
	assert_eq!(advertised_name(&agent("my-agent", Source::BuiltIn), &info), None);
}

#[test]
fn a_refused_steer_keeps_its_own_images() {
	let image = crate::composer::Attachment::new(vec![1, 2], "image/png".to_owned());
	let prompt = Queued { attachments: vec![image.clone()], ..queued("look") };
	let mut queue = vec![queued("later")];
	Steer { prompt, images: vec![None], media: Vec::new(), before: 0 }.requeue(&mut queue);
	assert_eq!(queue[0].attachments, [image]);
	assert!(queue[1].attachments.is_empty());
}

#[test]
fn a_subagents_pictures_upload_once_it_opens_the_latest_first() {
	use crate::{
		agy,
		model::ToolStatus,
		transcript::{Log, now_ms},
	};

	let dir = tempfile::tempdir().expect("dir");
	// The result of `step`, its picture padded to 1.5 MB: not all go at once.
	let result = |step: u64| {
		let path = dir.path().join(format!("media_{step}.png"));
		let mut png = stencil_encoding::base64::decode_forgiving(
			b"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==",
		)
		.expect("base64");
		png.resize(3 << 19, step as u8);
		std::fs::write(&path, png).expect("write the picture");
		json!({"type": "GENERIC", "status": "DONE", "step_index": step,
			"content": "Showing binary file of type image/png (MediaResolution=high)",
			"media": [{"mime_type": "image/png", "uri": path}]})
	};
	// A reply looking at a picture in each of `steps`, and their results.
	let look = |steps: std::ops::Range<u64>| {
		let call = json!({"name": "read_file", "args": {"Path": "\"shot.png\""}});
		let reply = json!({"type": "PLANNER_RESPONSE", "status": "DONE",
			"step_index": steps.start - 1, "created_at": "2026-12-23T17:10:15-07:00",
			"tool_calls": steps.clone().map(|_| &call).collect::<Vec<_>>()});
		std::iter::once(reply)
			.chain(steps.map(result))
			.map(|record| serde_json::from_value(record).expect("a record"))
			.collect()
	};
	let mut chat = Chat::agy();
	chat.app.transcript.submit("look", 0, now_ms());
	for status in ["in_progress", "completed"] {
		let launch = json!({"sessionUpdate": "tool_call", "toolCallId": "call", "status": status,
			"title": "Run invoke_subagent", "name": "invoke_subagent",
			"rawInput": {"Role": "Reader", "TypeName": "self", "Prompt": "look"}});
		let launch = serde_json::from_value(launch).expect("a launch");
		chat
			.app
			.transcript
			.apply(launch, now_ms(), &mut |_, _| None);
	}
	assert_eq!(chat.app.transcript.agy_launch("call").as_deref(), Some("call"));
	let observe = |chat: &mut Chat, steps: Vec<agy::Step>| {
		let update = agy::Update {
			call: "call".to_owned(),
			session: "child".to_owned(),
			status: ToolStatus::Running,
			steps,
		};
		chat.app.transcript.observe("s1", update, now_ms());
		chat.app.render(&mut chat.ui);
	};
	let shown = |chat: &Chat| -> Vec<u64> {
		let child = chat.app.transcript.observed().next().expect("the child");
		let Log::Local(log) = child.log else {
			panic!("a log of its own")
		};
		let drawn = |step: &u64| {
			log.tool(&format!("agy:{step}"))
				.is_some_and(|tool| tool.image(0).is_some())
		};
		(0..9).filter(drawn).collect()
	};

	observe(&mut chat, look(2..5));
	assert!(shown(&chat).is_empty(), "nobody looks at them yet");
	chat.app.view_child("call");
	chat.app.render(&mut chat.ui);
	assert_eq!(shown(&chat), [3, 4]);
	assert!(chat.app.screen.dirty, "the rest is still to come");
	chat.app.render(&mut chat.ui);
	assert_eq!(shown(&chat), [2, 3, 4]);
	assert!(!chat.app.screen.dirty);
	observe(&mut chat, look(6..7));
	assert_eq!(shown(&chat), [2, 3, 4, 6], "one it looks at while open");
}

/// The reply that opens a TSP session.
const HELLO: &[u8] = b"\x1b_tsp;r;{\"r\":\"hello\",\"v\":1,\"credits\":2}\x1b\\";

/// A terminal that reads what the test queues, Tern's `hello` reply first,
/// and drops what the chat writes.
struct Scripted(flume::Receiver<Vec<u8>>);

impl tern_sdk::term::Terminal for Scripted {
	fn write(&mut self, _: &[u8]) -> io::Result<()> {
		Ok(())
	}

	fn read(&mut self, buf: &mut [u8], _: Option<Duration>) -> io::Result<Option<usize>> {
		let Ok(bytes) = self.0.try_recv() else {
			return Ok(None);
		};
		buf[..bytes.len()].copy_from_slice(&bytes);
		Ok(Some(bytes.len()))
	}
}

/// Set for this test binary rerun as the agent.
const SILENT_AGENT: &str = "TERN_ACPCHAT_SILENT_AGENT";

/// The agent the chat tests talk to: this binary rerun with
/// [`SILENT_AGENT`] reads what the chat sends until it closes and answers
/// nothing, the tests answering for it. Returns at once otherwise.
#[test]
fn silent_agent_main() {
	if std::env::var_os(SILENT_AGENT).is_some() {
		io::copy(&mut io::stdin().lock(), &mut io::sink()).expect("the chat's messages");
	}
}

/// The `omp.composer.fact` segments under `node`: their text and tooltip.
fn collect_facts(node: &Node<Msg>, out: &mut Vec<(String, Option<String>)>) {
	if node.props().get("role").and_then(Value::as_str) == Some("omp.composer.fact") {
		let mut text = String::new();
		collect_text(node, &mut text);
		let title = node
			.props()
			.get("title")
			.and_then(Value::as_str)
			.map(str::to_owned);
		out.push((text, title));
	}
	for child in node.child_nodes() {
		collect_facts(child, out);
	}
}

fn collect_text(node: &Node<Msg>, out: &mut String) {
	if let Some(text) = node.props().get("text").and_then(Value::as_str) {
		out.push_str(text);
	}
	if let Some(spans) = node.props().get("spans").and_then(Value::as_array) {
		for span in spans {
			if let Some(text) = span.get("t").and_then(Value::as_str) {
				out.push_str(text);
			}
		}
	}
	for child in node.child_nodes() {
		collect_text(child, out);
	}
}

/// A chat in session `s1` of a [`silent_agent_main`].
struct Chat {
	/// The chat.
	app:    App,
	/// Its TSP side.
	ui:     Ui,
	/// What the terminal reads next.
	input:  flume::Sender<Vec<u8>>,
	/// A wake for each message the chat sends or reads.
	wakes:  flume::Receiver<()>,
	/// Keeps the wakes coming.
	_watch: traffic::Watch,
	/// The chat's folder.
	_cwd:   tempfile::TempDir,
}

impl Chat {
	/// A chat with Antigravity, which steers its turn with another
	/// `session/prompt`.
	fn agy() -> Self {
		Self::with(json!({
			"protocolVersion": 1,
			"agentInfo": {"name": "Antigravity ACP Server", "version": "1.6.1"},
		}))
	}

	/// A chat with an agent that answered `initialize` with `init` and has
	/// session `s1` open.
	fn with(init: Value) -> Self {
		let mut chat = Self::opening();
		chat.app.agent.init = Some(serde_json::from_value(init).expect("an initialize answer"));
		chat.app.session.id = Some(acp::SessionId::new("s1"));
		chat
	}

	/// A chat after `initialize` answered `init` and its first session
	/// opened as `s1`. A `quota/status` request stays pending.
	fn opened(init: Value) -> Self {
		let mut chat = Self::opening();
		chat.app.answer(
			&mut chat.ui,
			Request {
				what:   Pending::Initialize,
				method: acp::AGENT_METHOD_NAMES.initialize,
				params: Value::Null,
			},
			Ok(init),
		);
		assert_eq!(chat.sent(1), ["session/new"]);
		chat.reply(|p| matches!(p, Pending::New(..)), Ok(json!({"sessionId": "s1"})));
		chat
	}

	/// A chat connected to its scripted agent, before `initialize` answered
	/// and before a session opened.
	fn opening() -> Self {
		let cwd = tempfile::tempdir().expect("cwd");
		let dir = cwd.path();
		let agent = stencil_acp::catalog::Agent {
			id:        "agy".to_owned(),
			name:      "Antigravity".to_owned(),
			cli:       None,
			cli_path:  None,
			launch:    Via::Command {
				program: "agy".to_owned(),
				args:    vec!["acp".to_owned()],
				env:     Vec::new(),
			},
			source:    Source::BuiltIn,
			version:   None,
			icon:      stencil_acp::catalog::AgentIcon::None,
			installed: None,
			available: true,
			typed:     false,
		};
		let launch = Launch {
			agent,
			agents: Vec::new(),
			omp: false,
			cwd: dir.to_owned(),
			start: crate::Start::New,
			model: None,
			effort: None,
			mode: None,
			prompt: None,
			dirs: stencil_acp::Dirs { agents: dir.join("agents"), cache: dir.join("cache") },
			path: std::ffi::OsString::new(),
			fork: None,
			tern_version: "1.0.0".to_owned(),
			exe: None,
			mcp_servers: Vec::new(),
			add_dirs: Vec::new(),
			show_thinking: false,
			whats_new: false,
			host_tools: false,
			state_dir: dir.join("state"),
			forward: crate::Forward::default(),
		};
		let (input, typed) = flume::unbounded();
		input.send(HELLO.to_vec()).expect("the terminal");
		let mut tern = Session::with_terminal(Scripted(typed), Options::new().record(None))
			.expect("the handshake")
			.expect("a TSP session");
		let sf = tern
			.open(SurfaceOptions::inline().id(SURFACE))
			.expect("the surface");
		let mut ui = Ui { tern, sf, focus: None };
		let mut app = App::new(launch, Options::new().record(None), &mut ui);
		let mut command = Command::new(std::env::current_exe().expect("this test binary"));
		command
			.args(["--exact", "app::tests::silent_agent_main", "--nocapture"])
			.env(SILENT_AGENT, "1");
		let (woke, wakes) = flume::unbounded();
		let client = Client::spawn(command, dir.to_owned(), Wake::Channel(woke)).expect("the agent");
		let watch = client.watch_traffic();
		app.agent.client = Some(client);
		Self { app, ui, input, wakes, _watch: watch, _cwd: cwd }
	}

	/// The user runs `act` with `value` on node `id`, as Tern reports it.
	fn act(&mut self, id: &str, act: &str, value: Value) {
		self.app.render(&mut self.ui);
		let event = json!({"ev": "action", "sf": SURFACE, "id": id, "act": act, "value": value});
		let bytes = format!("\x1b_tsp;e;{event}\x1b\\").into_bytes();
		self.input.send(bytes).expect("the terminal");
		let input = self
			.ui
			.tern
			.next(Some(Duration::ZERO))
			.expect("reading the terminal")
			.expect("the action");
		assert!(matches!(input, tern_sdk::Input::Msg(..)), "nothing on {id} takes {act}");
		self.app.input(&mut self.ui, input);
	}

	/// The user picks `dir` from the composer bar's folder chip.
	fn pick_folder(&mut self, dir: &Path) {
		self.act("dock.composer.editor", "session.move", json!(dir));
	}

	/// Submits `text` from the composer as `delivery`.
	fn submit(&mut self, text: &str, delivery: Delivery) {
		self.app.submit(&mut self.ui, text, delivery);
	}

	/// The agent answers the one request in flight `picks` chooses with
	/// `result`.
	fn reply(&mut self, picks: impl Fn(&Pending) -> bool, result: Result<Value, RpcError>) {
		let ids = self.app.requests.ids(picks);
		assert_eq!(ids.len(), 1, "requests in flight");
		let request = self.app.requests.answered(ids[0]).expect("in flight");
		self.app.answer(&mut self.ui, request, result);
	}

	/// The agent answers the prompt sent as `text` (`None`: the steer) with
	/// `result`.
	fn answer(&mut self, text: Option<&str>, result: Result<Value, RpcError>) {
		self.reply(|p| matches!(p, Pending::Prompt(t) if t.as_deref() == text), result);
	}

	/// The agent streams `text` into its reply.
	fn stream(&mut self, text: &str) {
		self.stream_in("s1", text);
	}

	fn stream_in(&mut self, session: &str, text: &str) {
		self.update_in(
			session,
			json!({
				"sessionUpdate": "agent_message_chunk",
				"content": {"type": "text", "text": text},
			}),
		);
	}

	/// The agent sends `update` on `session`.
	fn update_in(&mut self, session: &str, update: Value) {
		let update = serde_json::from_value(update).expect("a session update");
		let note = acp::SessionNotification::new(acp::SessionId::new(session.to_owned()), update);
		self.app.event(&mut self.ui, Event::Update(note));
	}

	/// The user signs in from the sheet the chat opened.
	fn sign_in(&mut self) {
		assert!(self.app.overlays.contains(auth::KEY), "the sign-in sheet is open");
		let request = Request {
			what:   Pending::Authenticate,
			method: acp::AGENT_METHOD_NAMES.authenticate,
			params: Value::Null,
		};
		self.app.answer(&mut self.ui, request, Ok(json!({})));
	}

	/// The messages sent to the agent, once `done` says enough went out.
	fn wire_until(&self, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
		let client = self.app.agent.client.as_ref().expect("the agent");
		let deadline = Instant::now() + Duration::from_secs(30);
		loop {
			let sent: Vec<Value> = client
				.traffic_since(0)
				.0
				.into_iter()
				.filter(|m| m.direction == traffic::Direction::Out)
				.map(|m| serde_json::from_str(&m.json).expect("a JSON message"))
				.collect();
			if done(&sent) {
				return sent;
			}
			let left = deadline.saturating_duration_since(Instant::now());
			assert!(self.wakes.recv_timeout(left).is_ok(), "only {sent:?} went out");
		}
	}

	/// The methods sent to the agent, once `count` went out.
	fn sent(&self, count: usize) -> Vec<String> {
		self
			.wire(count)
			.iter()
			.map(|m| m["method"].as_str().expect("a method").to_owned())
			.collect()
	}

	/// The messages sent to the agent, once `count` went out.
	fn wire(&self, count: usize) -> Vec<Value> {
		self.wire_until(|sent| sent.len() >= count)
	}

	/// The dock's limit facts: each fact's text and tooltip.
	fn limit_facts(&self) -> Vec<(String, Option<String>)> {
		let cx = Dock {
			composer:    &self.app.draft.composer,
			placeholder: "".into(),
			sendable:    true,
			readonly:    false,
			busy:        None,
			queued:      &[],
			steering:    None,
			account:     None,
			transcript:  &self.app.transcript,
			limits:      self.app.limits(),
			tray:        false,
			child:       None,
			now:         10_000,
			model:       "Model",
			effort:      None,
			mode:        None,
			context:     None,
			cost:        None,
			ghost:       "",
			folded:      false,
		};
		let mut facts = Vec::new();
		for node in dock::nodes(&cx, None) {
			collect_facts(&node, &mut facts);
		}
		facts
	}

	/// The texts of the prompts sent to the agent, once `count` went out.
	fn prompted(&self, count: usize) -> Vec<String> {
		let texts = |sent: &[Value]| -> Vec<String> {
			sent
				.iter()
				.filter(|m| m["method"] == "session/prompt")
				.map(|m| {
					m["params"]["prompt"][0]["text"]
						.as_str()
						.expect("a text")
						.to_owned()
				})
				.collect()
		};
		texts(&self.wire_until(|sent| texts(sent).len() >= count))
	}

	/// Whether the agent's replies show `text`.
	fn says(&self, text: &str) -> bool {
		self.app.transcript.items().iter().any(|item| {
			let Entry::Turn(turn) = &item.entry else {
				return false;
			};
			turn
				.blocks
				.iter()
				.any(|block| matches!(block, Block::Text(said, _) if said.contains(text)))
		})
	}

	/// The user cards in the transcript.
	fn cards(&self) -> usize {
		self
			.app
			.transcript
			.items()
			.iter()
			.filter(|item| matches!(item.entry, Entry::User(_)))
			.count()
	}
}

#[test]
fn antigravity_turns_take_a_second_prompt_and_end_with_its_answer() {
	let end_turn = || Ok(json!({"stopReason": "end_turn"}));
	let mut chat = Chat::agy();
	chat.submit("A", Delivery::Interrupt);
	chat.submit("later", Delivery::FollowUp);
	// Enter steers the running turn with another prompt; nothing stops it.
	chat.submit("B", Delivery::Interrupt);
	assert_eq!(chat.sent(2), ["session/prompt", "session/prompt"]);
	// The agent answers the first prompt at once and works on.
	chat.answer(Some("A"), end_turn());
	assert!(chat.app.prompts.turn.is_some());
	assert_eq!(texts(&chat.app.prompts.queue), ["later"]);
	// The steer's answer ends the turn, and the follow-up goes.
	chat.answer(None, end_turn());
	assert!(chat.app.prompts.queue.is_empty());
	assert_eq!(chat.sent(3), ["session/prompt", "session/prompt", "session/prompt"]);
	chat.answer(Some("later"), end_turn());
	assert!(chat.app.prompts.turn.is_none());
}

#[test]
fn editing_an_antigravity_prompt_cuts_the_session_before_it_where_agy_can() {
	for (version, method) in [("1.6.0", "session/fork"), ("1.5.32", "session/new")] {
		let mut chat = Chat::with(json!({
			"protocolVersion": 1,
			"agentCapabilities": {"loadSession": true, "sessionCapabilities": {"fork": {}}},
			"agentInfo": {"name": "Antigravity ACP Server", "version": version},
		}));
		for (text, id) in [("A", "step-1"), ("B", "step-2")] {
			chat.submit(text, Delivery::Interrupt);
			let update = serde_json::from_value(json!({
				"sessionUpdate": "agent_message_chunk",
				"messageId": id,
				"content": {"type": "text", "text": "reply"},
			}))
			.expect("a reply chunk");
			let note = acp::SessionNotification::new(acp::SessionId::new("s1"), update);
			chat.app.event(&mut chat.ui, Event::Update(note));
			chat.answer(Some(text), Ok(json!({"stopReason": "end_turn"})));
		}
		let items = chat.app.transcript.items();
		let second = items
			.iter()
			.rposition(|item| matches!(item.entry, Entry::User(_)))
			.expect("B's card");
		chat.app.rewind(second);
		assert_eq!(chat.app.draft.composer.text, "B");
		let edit = &chat.wire(3)[2];
		assert_eq!(edit["method"], method, "{version}");
		if method == "session/fork" {
			assert_eq!(edit["params"]["sessionId"], "s1");
			assert_eq!(edit["params"]["_meta"]["jetbrains"]["air"]["fork"]["messageId"], "step-1");
		}
	}
}

#[test]
fn a_steer_refused_for_a_sign_in_keeps_the_reply_and_asks_once_the_turn_settles() {
	let auth = || Err(RpcError::new(RpcError::AUTH_REQUIRED, "Authentication required"));
	let end_turn = || Ok(json!({"stopReason": "end_turn"}));
	let errors = |chat: &Chat| {
		let items = chat.app.transcript.items();
		items
			.iter()
			.filter(|item| matches!(item.entry, Entry::Notice { tone: Tone::Error, .. }))
			.count()
	};
	let mut chat = Chat::agy();
	chat.submit("A", Delivery::Interrupt);
	chat.stream("A's reply");
	chat.submit("B", Delivery::Interrupt);
	chat.submit("later", Delivery::FollowUp);
	// Refused while the first prompt runs: the turn and its reply stay, the
	// refusal shows as an error, and sign-in waits for the turn.
	chat.answer(None, auth());
	assert!(chat.app.prompts.turn.is_some());
	assert!(chat.says("A's reply"));
	assert_eq!(chat.cards(), 2);
	assert_eq!(errors(&chat), 1);
	assert!(!chat.app.overlays.contains(auth::KEY));
	// The turn settles: sign-in is asked for, and the follow-up waits for it.
	chat.answer(Some("A"), end_turn());
	assert!(chat.app.overlays.contains(auth::KEY));
	assert!(!chat.app.prompting());
	assert_eq!(texts(&chat.app.prompts.queue), ["later"]);
	chat.sign_in();
	assert!(chat.app.prompts.queue.is_empty());
	chat.answer(Some("later"), end_turn());

	// Refused once the first prompt was answered: the turn ends with its
	// reply, and sign-in is asked for at once.
	chat.submit("C", Delivery::Interrupt);
	chat.stream("C's reply");
	chat.submit("D", Delivery::Interrupt);
	chat.answer(Some("C"), end_turn());
	chat.answer(None, auth());
	assert!(chat.app.prompts.turn.is_none());
	assert!(chat.says("C's reply"));
	chat.sign_in();

	// The turn's own prompt refused is taken back and goes again once signed
	// in; no steer does.
	chat.submit("E", Delivery::Interrupt);
	chat.answer(Some("E"), auth());
	chat.sign_in();
	assert_eq!(chat.prompted(7), ["A", "B", "later", "C", "D", "E", "E"]);
}

#[test]
fn an_approval_names_the_subagent_that_asks() {
	/// The text of the node with `role` in the sheet.
	fn text_of(node: &Node<Msg>, role: &str) -> Option<String> {
		if node.props().get("role").and_then(Value::as_str) == Some(role) {
			let mut text = String::new();
			collect_text(node, &mut text);
			return Some(text);
		}
		node.child_nodes().iter().find_map(|n| text_of(n, role))
	}
	const CHILD: &str = "3b3f949c-742c-4ba1-92fc-0f589485e94a";
	let mut chat = Chat::agy();
	chat.submit("Check the exit code", Delivery::Interrupt);
	chat.update_in(
		"s1",
		json!({"sessionUpdate": "tool_call", "toolCallId": "call_IS", "name": "invoke_subagent",
			"title": "Run invoke_subagent", "kind": "other", "status": "completed",
			"rawInput": {"Prompt": "Run it.", "Role": "Exit checker", "TypeName": "self"}}),
	);
	chat.app.transcript.observe(
		"s1",
		crate::agy::Update {
			call:    "call_IS".into(),
			session: CHILD.into(),
			status:  crate::model::ToolStatus::Running,
			steps:   Vec::new(),
		},
		1_100,
	);
	// A subagent with an ACP session of its own, as Claude's and Codex's have.
	chat.update_in(
		"s1",
		json!({"sessionUpdate": "subagent_update", "sessionId": "child", "title": "Reviewer",
			"description": "Review it", "state": {"state": "running"}}),
	);
	let mut sheet = |session: &str, call: &str| {
		// agy 1.6.3's request.
		let request = serde_json::from_value(json!({"sessionId": session, "toolCall": {
				"toolCallId": call, "name": "run_command", "kind": "execute", "status": "pending",
				"title": "echo sub-ok; exit 3", "rawInput": {"CommandLine": "echo sub-ok; exit 3"}},
			"options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"},
				{"optionId": "deny", "name": "Deny", "kind": "reject_once"}]}))
		.expect("a permission request");
		chat
			.app
			.event(&mut chat.ui, Event::Permission { id: json!(1), request });
		chat.app.show_waiting();
		let node = chat.app.overlays.dialog(DIALOG_ID).expect("the sheet");
		chat.app.requests.clear(&mut chat.app.overlays);
		// Tern's notifications read the question alone.
		assert_eq!(text_of(&node, "omp.ask.question").as_deref(), Some("echo sub-ok; exit 3"));
		text_of(&node, "omp.ask.from")
	};
	let asks = |name: &str| Some(format!("Subagent {name} asks for approval"));
	assert_eq!(sheet("s1", &format!("{CHILD}:call_RC")), asks("Exit checker"));
	assert_eq!(sheet("s1", "f8c1212e-8784-402f-8c84-e108523b26f3:call_RC"), asks("f8c1212e"));
	assert_eq!(sheet("child", "toolu_01"), asks("Reviewer"));
	assert_eq!(sheet("s1", "call_RC"), None, "the chat's own agent");
}

/// agy 1.6.1's `session/new` answer, trimmed: Gemini Neon at thinking level
/// high.
fn agy_session() -> Value {
	json!({
		"sessionId": "s1",
		"models": {"currentModelId": "gemini-4-neon-high", "availableModels": [
			{"modelId": "gemini-4-neon-high", "name": "Gemini Neon (High)"},
			{"modelId": "gemini-4-neon-xhigh", "name": "Gemini Neon (XHigh)"}]},
		"configOptions": [
			{"id": "model", "name": "Model", "category": "model", "type": "select",
				"currentValue": "gemini-4-neon", "options": [
					{"value": "gemini-4-neon", "name": "Gemini Neon"}]},
			{"id": "thought_level", "name": "Thinking Level", "category": "thought_level",
				"type": "select", "currentValue": "high", "options": [
					{"value": "high", "name": "High"}, {"value": "xhigh", "name": "Extra"}]}]
	})
}

#[test]
fn a_saved_antigravity_model_lands_before_the_launch_prompt() {
	let session = agy_session();
	let config: Vec<acp::SessionConfigOption> =
		serde_json::from_value(session["configOptions"].clone()).expect("options");
	let answered = || Ok(json!({"configOptions": session["configOptions"]}));
	let mut chat = Chat::agy();
	chat.app.launch.prompt = Some("hi".to_owned());
	chat.app.session.legacy = legacy::Models::from_response(&session);
	let id = acp::SessionId::new("s1");
	chat
		.app
		.adopt(&mut chat.ui, id, None, Some(config), Some("Gemini 4 Neon (XHigh)"));
	// The model goes first, and the prompt waits for it and for the thinking
	// level, which only goes once the model is set.
	assert_eq!(chat.sent(1), ["session/set_config_option"]);
	assert_eq!(texts(&chat.app.prompts.queue), ["hi"]);
	chat.reply(|p| matches!(p, Pending::SetConfig { .. }), answered());
	let level = &chat.wire(2)[1]["params"];
	assert_eq!((&level["configId"], &level["value"]), (&json!("thought_level"), &json!("xhigh")));
	assert_eq!(texts(&chat.app.prompts.queue), ["hi"]);
	chat.reply(|p| matches!(p, Pending::SetConfig { .. }), answered());
	assert_eq!(chat.prompted(1), ["hi"]);
	assert_eq!(chat.sent(3), [
		"session/set_config_option",
		"session/set_config_option",
		"session/prompt"
	]);
}

#[test]
fn rewinding_an_antigravity_chat_forks_it_after_the_answer_before_the_prompt() {
	// What agy 1.6.3 answers `initialize` with, trimmed. Its messages carry
	// their step as an id since 1.5.28, which also learned to cut there.
	let init = json!({
		"protocolVersion": 1,
		"agentInfo": {"name": "Antigravity ACP Server", "version": "1.6.3"},
		"agentCapabilities": {"loadSession": true, "sessionCapabilities": {"fork": {}, "resume": {}}},
	});
	let rewound = |ids: bool| {
		let mut chat = Chat::with(init.clone());
		for (prompt, answer, step) in [("first", "ONE", "step-2"), ("second", "TWO", "step-4")] {
			chat.submit(prompt, Delivery::Interrupt);
			let mut chunk = json!({"sessionUpdate": "agent_message_chunk",
				"content": {"type": "text", "text": answer}});
			if ids {
				chunk["messageId"] = json!(step);
			}
			let update = serde_json::from_value(chunk).expect("a reply chunk");
			let note = acp::SessionNotification::new(acp::SessionId::new("s1"), update);
			chat.app.event(&mut chat.ui, Event::Update(note));
			chat.answer(Some(prompt), Ok(json!({"stopReason": "end_turn"})));
		}
		let second = (0..chat.app.transcript.items().len())
			.find(|&i| chat.app.transcript.user_text(i) == Some("second"))
			.expect("the second prompt");
		chat.app.rewind(second);
		assert_eq!(chat.app.draft.composer.text, "second");
		chat
	};

	let mut chat = rewound(true);
	let fork = &chat.wire(3)[2];
	assert_eq!(
		(&fork["method"], &fork["params"]["sessionId"]),
		(&json!("session/fork"), &json!("s1"))
	);
	assert_eq!(
		fork["params"]["_meta"]["jetbrains"]["air"]["fork"],
		json!({"version": 1, "messageId": "step-2", "messageFingerprint": ext::fingerprint("ONE"),
			"messageOccurrence": 1})
	);
	chat.reply(|p| matches!(p, Pending::Fork(_)), Ok(json!({"sessionId": "s2"})));
	let load = &chat.wire(4)[3];
	assert_eq!(
		(&load["method"], &load["params"]["sessionId"]),
		(&json!("session/load"), &json!("s2"))
	);

	// agy won't fork a conversation that has run subagents: the messages
	// before the prompt go along as text.
	let mut chat = rewound(true);
	let error = RpcError {
		code:    -32603,
		message: "Failed to fork session s1: failed to fork conversation s1: forking is not \
		          supported for conversations that have invoked subagents"
			.to_owned(),
		data:    None,
	};
	chat.reply(|p| matches!(p, Pending::Fork(_)), Err(error));
	assert_eq!(chat.wire(4)[3]["method"], "session/new");
	chat.reply(|p| matches!(p, Pending::New(..)), Ok(json!({"sessionId": "s3"})));
	assert_eq!(chat.app.draft.composer.text, "second");
	let texts: Vec<&str> = (0..chat.app.transcript.items().len())
		.filter_map(|i| chat.app.transcript.user_text(i))
		.collect();
	assert_eq!(texts, ["first"]);
	assert!(chat.app.transcript.rewind_context().is_some());
	assert!(
		!chat
			.app
			.transcript
			.items()
			.iter()
			.any(|item| matches!(item.entry, Entry::Error { .. }))
	);
	// The new session counts its steps from the start, so the kept answer's id
	// names another message there: editing again can't cut at it.
	chat.submit("second", Delivery::Interrupt);
	let update = serde_json::from_value(json!({"sessionUpdate": "agent_message_chunk",
		"messageId": "step-2", "content": {"type": "text", "text": "TWO"}}))
	.expect("a reply chunk");
	let note = acp::SessionNotification::new(acp::SessionId::new("s3"), update);
	chat.app.event(&mut chat.ui, Event::Update(note));
	chat.answer(Some("second"), Ok(json!({"stopReason": "end_turn"})));
	let second = (0..chat.app.transcript.items().len())
		.find(|&i| chat.app.transcript.user_text(i) == Some("second"))
		.expect("the second prompt");
	chat.app.rewind(second);
	assert_eq!(chat.wire(6)[5]["method"], "session/new");

	// An older agy sends no ids to cut at.
	assert_eq!(rewound(false).wire(3)[2]["method"], "session/new");
}

#[test]
fn only_antigravity_takes_a_model_name_for_the_id_it_spells() {
	let mut agy = Chat::agy();
	agy.app.session.legacy = legacy::Models::from_response(&agy_session());
	agy.app.apply_model("Gemini 4 Neon (XHigh)");
	assert_eq!(agy.wire(1)[0]["params"]["modelId"], "gemini-4-neon-xhigh");
	// Grok lists `grok-4` as `Grok 4`: `grok/4` names neither.
	let mut grok = Chat::agy();
	grok.app.launch.agent.id = "grok".to_owned();
	grok.app.session.legacy = legacy::Models::from_response(&json!({"sessionId": "s1", "models": {
		"currentModelId": "grok-3", "availableModels": [
			{"modelId": "grok-3", "name": "Grok 3"}, {"modelId": "grok-4", "name": "Grok 4"}]}}));
	grok.app.apply_model("grok/4");
	assert!(grok.app.requests.ids(|_| true).is_empty(), "no model change");
	let warned = grok.app.transcript.items().iter().any(|item| {
		matches!(&item.entry, Entry::Notice { tone: Tone::Warning, text, .. } if text.contains("grok/4"))
	});
	assert!(warned);
}

#[test]
fn own_tools_turn_off_fs_and_terminals() {
	let host = params(&client_caps(true));
	assert_eq!(host["fs"], json!({"readTextFile": true, "writeTextFile": true}));
	assert_eq!(host["terminal"], json!(true));
	assert_eq!(host["_meta"], json!({"terminal_output": true, "terminal-auth": true}));
	assert_eq!(host["plan"], json!({}));
	assert_eq!(host["subagents"], json!({}));
	let own = params(&client_caps(false));
	assert_eq!(own["fs"], json!({"readTextFile": false, "writeTextFile": false}));
	assert_eq!(own["terminal"], json!(false));
	assert_eq!(own["_meta"], json!({"terminal-auth": true}));
	assert_eq!(own["plan"], json!({}));
}

#[test]
fn claudes_thinking_follows_max_thinking_tokens() {
	let adaptive = json!({"type": "adaptive", "display": "summarized"});
	assert_eq!(thinking(None), Some(adaptive.clone()));
	assert_eq!(
		thinking(Some("8000")),
		Some(json!({"type": "enabled", "budgetTokens": 8000, "display": "summarized"}))
	);
	assert_eq!(thinking(Some("0")), None);
	assert_eq!(thinking(Some("lots")), Some(adaptive.clone()));
	let meta = thinking_meta(adaptive.clone());
	assert_eq!(
		Value::Object(meta.clone()),
		json!({"claudeCode": {"options": {"thinking": adaptive}}})
	);
	// A fork point rides along with it.
	let fork = ext::fork_meta("msg_1", Some("sha256:ab"), Some(2));
	let both = merge_meta(Some(meta), fork);
	assert!(both.contains_key("claudeCode"));
	assert_eq!(both["jetbrains"]["air"]["fork"]["messageId"], json!("msg_1"));
	assert_eq!(merge_meta(None, acp::Meta::new()), acp::Meta::new());
	// Flags typed with `claude` sit beside the thinking, not over it.
	let Value::Object(typed) = json!({"claudeCode": {"options": {"extraArgs": {"bare": null}}}})
	else {
		unreachable!("an object");
	};
	let both = merge_meta(Some(both), typed);
	assert_eq!(
		both["claudeCode"],
		json!({"options": {"thinking": adaptive, "extraArgs": {"bare": null}}})
	);
}

#[test]
fn refusal_auth_methods_merge_by_id_not_name() {
	let method = |id: &str, name: &str| {
		acp::AuthMethod::Agent(acp::AuthMethodAgent::new(id.to_owned(), name.to_owned()))
	};
	let mut methods = vec![method("oauth", "Sign in")];
	merge_methods(&mut methods, vec![
		method("oauth", "Sign in with a browser"),
		method("api-key", "Sign in"),
	]);
	let ids: Vec<&str> = methods.iter().map(|m| &*m.id().0).collect();
	assert_eq!(ids, ["oauth", "api-key"]);
	assert_eq!(methods[0], method("oauth", "Sign in"));
}

#[test]
fn qwen_turn_events_belong_to_their_session() {
	let open = acp::SessionId::new("s1");
	let ours = json!({"sessionId": "s1", "source": "goal"});
	let theirs = json!({"sessionId": "s2", "source": "goal"});
	let unnamed = json!({"source": "goal"});
	assert!(turn_is_ours(&ours, Some(&open)));
	assert!(!turn_is_ours(&theirs, Some(&open)));
	assert!(!turn_is_ours(&ours, None));
	assert!(turn_is_ours(&unnamed, Some(&open)));
}

#[test]
fn turns_settle_the_program_status() {
	let done = settled_of(&End::Response(json!({"stopReason": "end_turn"})));
	assert_eq!(done, (osc::State::Done, None));
	let stopped = settled_of(&End::Response(json!({"stopReason": "cancelled"})));
	assert_eq!(stopped, (osc::State::Idle, None));
	let failed = settled_of(&End::Failed { code: -32603, message: "quota".to_owned() });
	assert_eq!(failed, (osc::State::Error, Some("quota".to_owned())));
	assert_eq!(settled_of(&End::Interrupted), (osc::State::Idle, None));

	// Nothing happened yet: nothing to report.
	assert_eq!(run_status(None, false, None), None);
	assert_eq!(run_status(None, true, None), Some((osc::State::Working, None, None)));
	// A sheet blocks over a running turn; answered, the turn works on.
	let blocked = run_status(Some((osc::Kind::Permission, "npm test")), true, Some(&done));
	assert_eq!(blocked, Some((osc::State::Blocked, Some(osc::Kind::Permission), Some("npm test"))));
	assert_eq!(run_status(None, true, Some(&done)), Some((osc::State::Working, None, None)));
	assert_eq!(run_status(None, false, Some(&done)), Some((osc::State::Done, None, None)));
	assert_eq!(
		run_status(None, false, Some(&failed)),
		Some((osc::State::Error, None, Some("quota")))
	);
}

#[test]
fn sessions_from_elsewhere_open_in_their_own_folder() {
	let here = Path::new("/work/app");
	let launch = vec![PathBuf::from("/work/shared")];
	let theirs = vec![PathBuf::from("/work/lib-extra")];
	assert_eq!(place_of(here, &launch, Some(Path::new("/work/lib")), &theirs), Place {
		cwd:      PathBuf::from("/work/lib"),
		add_dirs: theirs.clone(),
	});
	assert_eq!(place_of(here, &launch, Some(here), &theirs), Place {
		cwd:      here.to_path_buf(),
		add_dirs: vec![PathBuf::from("/work/shared"), PathBuf::from("/work/lib-extra")],
	});
	assert_eq!(place_of(here, &launch, None, &launch), Place {
		cwd:      here.to_path_buf(),
		add_dirs: launch.clone(),
	});
}

#[test]
fn the_folder_chip_reopens_the_session_there_and_the_chat_follows_once_it_opens() {
	let load = |p: &Pending| matches!(p, Pending::Load(_));
	let mut chat =
		Chat::with(json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}));
	let here = chat.app.launch.cwd.clone();
	let (there, elsewhere) = (here.join("there"), here.join("elsewhere"));
	chat.submit("hello", Delivery::Interrupt);
	chat.answer(Some("hello"), Ok(json!({"stopReason": "end_turn"})));
	chat.pick_folder(&there);
	let sent = chat.wire(2);
	assert_eq!(sent[1]["method"], "session/load");
	assert_eq!(sent[1]["params"]["sessionId"], "s1");
	assert_eq!(sent[1]["params"]["cwd"], json!(there));
	assert_eq!(chat.app.launch.cwd, here);
	// Refused: the conversation comes back and the chat stays.
	chat.reply(load, Err(RpcError::new(-32603, "no such folder")));
	assert_eq!(chat.app.launch.cwd, here);
	assert_eq!(chat.cards(), 1);
	// Another pick waits for the session opening, which decides the folder.
	chat.pick_folder(&there);
	chat.pick_folder(&elsewhere);
	chat.reply(load, Ok(json!({})));
	assert_eq!(chat.app.launch.cwd, there);
	assert_eq!(chat.wire(3)[2]["params"]["cwd"], json!(there));
}

#[test]
fn a_malformed_load_discards_the_partial_replay_and_keeps_the_original_chat() {
	let mut chat =
		Chat::with(json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}));
	chat.submit("hello", Delivery::Interrupt);
	chat.stream("original");
	chat.answer(Some("hello"), Ok(json!({"stopReason": "end_turn"})));
	chat.app.reopen(acp::SessionId::new("s2"));
	chat.stream_in("s2", "partial replay");
	assert!(chat.says("partial replay"));
	chat.reply(|p| matches!(p, Pending::Load(_)), Ok(json!(true)));
	chat.stream_in("s2", "late chunk");
	assert!(chat.says("original"));
	assert!(!chat.says("partial replay") && !chat.says("late chunk"));
	chat.submit("continue", Delivery::Interrupt);
	assert_eq!(chat.wire(3)[2]["params"]["sessionId"], "s1");
}

#[test]
fn a_malformed_resume_at_startup_falls_back_to_a_new_session() {
	let mut chat = Chat::with(json!({
		"protocolVersion": 1, "agentCapabilities": {"sessionCapabilities": {"resume": {}}}
	}));
	chat.app.session.id = None;
	chat.app.reopen(acp::SessionId::new("saved"));
	chat.reply(|p| matches!(p, Pending::Resume(_)), Ok(json!(true)));
	assert_eq!(chat.sent(2), ["session/resume", "session/new"]);
	chat.reply(|p| matches!(p, Pending::New(..)), Ok(json!({"sessionId": "fresh"})));
	chat.submit("hello", Delivery::Interrupt);
	assert_eq!(chat.wire(3)[2]["params"]["sessionId"], "fresh");
}

/// Starts reopening an `OpenCode` session from a different pane directory.
fn restore_open_code(folder: &str, capabilities: Value) -> (Chat, PathBuf, PathBuf) {
	let mut chat = Chat::with(json!({
		"protocolVersion": 1,
		"agentInfo": {"name": "OpenCode", "version": "2.6.6"},
		"agentCapabilities": capabilities,
	}));
	let saved = chat.app.launch.cwd.clone();
	let pane = saved.join(folder);
	chat.app.session.id = None;
	chat.app.launch.cwd.clone_from(&pane);
	chat.app.launch.start = crate::Start::Resume("saved".into());
	chat.app.open_start();
	(chat, saved, pane)
}

/// The structured refusal `OpenCode` returns with its session's directory.
fn cwd_mismatch(cwd: &Path, directory: &Path) -> RpcError {
	RpcError {
		code:    RpcError::INVALID_PARAMS,
		message: format!("Invalid params: session saved does not belong to cwd: {}", cwd.display()),
		data:    Some(json!({"sessionId": "saved", "cwd": cwd, "directory": directory})),
	}
}

#[test]
fn opencode_startup_reopens_the_saved_session_in_its_own_directory() {
	for (method, load, folder) in
		[("session/load", true, "Документы"), ("session/resume", false, "node_modules")]
	{
		let (mut chat, saved, pane) = restore_open_code(
			folder,
			json!({"loadSession": load, "sessionCapabilities": {"resume": {}}}),
		);
		let reopening = |p: &Pending| matches!(p, Pending::Load(_) | Pending::Resume(_));
		chat.reply(reopening, Err(cwd_mismatch(&pane, &saved)));
		let sent = chat.wire(2);
		assert_eq!(sent[0]["method"], method);
		assert_eq!(sent[0]["params"]["cwd"], json!(pane));
		assert_eq!(sent[1]["method"], method);
		assert_eq!(sent[1]["params"]["sessionId"], "saved");
		assert_eq!(sent[1]["params"]["cwd"], json!(saved));
		assert_eq!(chat.app.launch.cwd, pane);
		chat.reply(reopening, Ok(json!({})));
		assert_eq!(chat.app.launch.cwd, saved);
		chat.submit("continue", Delivery::Interrupt);
		assert_eq!(chat.wire(3)[2]["params"]["sessionId"], "saved");
	}
}

#[test]
fn opencode_startup_does_not_follow_a_second_directory_refusal() {
	let (mut chat, saved, pane) = restore_open_code("elsewhere", json!({"loadSession": true}));
	let load = |p: &Pending| matches!(p, Pending::Load(_));
	chat.reply(load, Err(cwd_mismatch(&pane, &saved)));
	chat.reply(load, Err(cwd_mismatch(&saved, &pane)));
	let sent = chat.wire(3);
	assert_eq!(sent[2]["method"], "session/new");
	assert_eq!(sent[2]["params"]["cwd"], json!(pane));
	chat.reply(|p| matches!(p, Pending::New(..)), Ok(json!({"sessionId": "fresh"})));
	chat.submit("continue", Delivery::Interrupt);
	assert_eq!(chat.wire(4)[3]["params"]["sessionId"], "fresh");
}

#[test]
fn a_superseded_load_cannot_steal_the_next_prompt_or_undo_a_newer_replay() {
	for cancelled in [false, true] {
		let mut chat =
			Chat::with(json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}));
		chat.app.reopen(acp::SessionId::new("s2"));
		let id = chat.wire(1)[0]["id"].as_u64().expect("load id");
		if cancelled {
			// Esc already withdrew this load; switching must not cancel it twice.
			chat.app.abandon(|p| matches!(p, Pending::Load(_)));
		}
		chat.app.reopen(acp::SessionId::new("s3"));
		chat.stream_in("s3", "latest replay");
		if cancelled {
			let result = Err(RpcError::new(-32800, "cancelled"));
			chat.app.event(&mut chat.ui, Event::Answer { id, result });
		}
		let latest = acp::SessionId::new("s3");
		chat.reply(|p| matches!(p, Pending::Load(s) if *s == latest), Ok(Value::Null));
		if !cancelled {
			chat
				.app
				.event(&mut chat.ui, Event::Answer { id, result: Ok(json!({})) });
		}
		assert!(chat.says("latest replay"));
		chat.submit("continue", Delivery::Interrupt);
		let sent = chat.wire_until(|sent| sent.iter().any(|m| m["method"] == "session/prompt"));
		let cancelled_ids: Vec<_> = sent
			.iter()
			.filter(|m| m["method"] == "$/cancel_request")
			.map(|m| &m["params"]["requestId"])
			.collect();
		assert_eq!(cancelled_ids, [&json!(id)]);
		let prompt = sent
			.iter()
			.find(|m| m["method"] == "session/prompt")
			.unwrap();
		assert_eq!(prompt["params"]["sessionId"], "s3");
	}
}

#[test]
fn a_new_session_stands_in_for_one_the_agent_cant_reopen_once_it_opens() {
	let new = |p: &Pending| matches!(p, Pending::New(..));
	let mut chat = Chat::with(json!({"protocolVersion": 1}));
	let here = chat.app.launch.cwd.clone();
	let there = here.join("there");
	chat.pick_folder(&there);
	let sent = chat.wire(1);
	assert_eq!(sent[0]["method"], "session/new");
	assert_eq!(sent[0]["params"]["cwd"], json!(there));
	// Refused: the chat and its session stay.
	chat.reply(new, Err(RpcError::new(-32603, "no such folder")));
	assert_eq!(chat.app.launch.cwd, here);
	assert_eq!(chat.app.session.id, Some(acp::SessionId::new("s1")));
	// Opened: the chat follows it and says why the conversation stayed.
	chat.pick_folder(&there);
	chat.reply(new, Ok(json!({"sessionId": "s2"})));
	assert_eq!(chat.app.launch.cwd, there);
	assert_eq!(chat.app.session.id, Some(acp::SessionId::new("s2")));
	let warned = chat
		.app
		.transcript
		.items()
		.iter()
		.any(|item| matches!(item.entry, Entry::Notice { tone: Tone::Warning, .. }));
	assert!(warned);
}

/// A plan quota snapshot with the 5-hour and weekly windows used at
/// `five_hour` and `seven_day` percent.
fn quota_snapshot(five_hour: u64, seven_day: u64) -> Value {
	json!({ "pools": [
		{ "poolId": "plan", "label": "Plan usage", "meters": [
			{ "meterId": "five_hour", "label": "5-hour limit", "usedPercent": five_hour,
				"window": "PT5H", "status": "ok", "resetsAt": "2035-01-15T14:00:00Z" },
			{ "meterId": "seven_day", "label": "Weekly limit", "usedPercent": seven_day,
				"window": "P7D", "status": "ok", "resetsAt": "2035-01-20T14:00:00Z" },
		] },
	] })
}

/// The reset tooltip `dock` shows for the RFC 3339 time `at`.
fn reset_title(at: &str) -> String {
	let at = at
		.parse::<jiff::Timestamp>()
		.expect("a timestamp")
		.as_second();
	let time = jiff::Timestamp::from_second(at)
		.expect("a timestamp")
		.to_zoned(jiff::tz::TimeZone::system())
		.strftime("%a %H:%M")
		.to_string();
	stencil_i18n::tr!("view_dock.resets_at", time = time)
}

#[test]
fn a_quota_capable_session_open_shows_plan_usage_before_the_first_prompt() {
	let mut chat = Chat::opened(json!({
		"protocolVersion": 1,
		"agentCapabilities": {"quota": {}},
	}));
	assert_eq!(chat.sent(2), ["session/new", "quota/status"]);
	chat.reply(|p| matches!(p, Pending::QuotaStatus), Ok(quota_snapshot(41, 12)));
	let facts = chat.limit_facts();
	assert_eq!(facts.len(), 2);
	assert_eq!(facts[0].0, "5h 41%");
	assert_eq!(facts[0].1.as_deref(), Some(reset_title("2035-01-15T14:00:00Z").as_str()));
	assert_eq!(facts[1].0, "7d 12%");
	assert_eq!(facts[1].1.as_deref(), Some(reset_title("2035-01-20T14:00:00Z").as_str()));
	assert_eq!(chat.cards(), 0, "before the first prompt");

	// A legacy rate-limit event no longer replaces the snapshot's figures.
	let update: acp::SessionUpdate = serde_json::from_value(json!({
		"sessionUpdate": "usage_update", "used": 1, "size": 2,
		"_meta": {"_claude/rateLimit": {
			"status": "allowed", "rateLimitType": "five_hour", "utilization": 0.9
		}},
	}))
	.expect("valid update");
	let note = acp::SessionNotification::new(acp::SessionId::new("s1"), update);
	chat.app.event(&mut chat.ui, Event::Update(note));
	assert_eq!(
		chat
			.app
			.transcript
			.session
			.limits
			.five_hour
			.as_ref()
			.and_then(|l| l.utilization),
		Some(0.9)
	);
	assert_eq!(chat.limit_facts()[0].0, "5h 41%");
}

#[test]
fn a_session_open_without_quota_capability_keeps_rate_limits() {
	let mut chat = Chat::opened(json!({"protocolVersion": 1}));
	assert!(
		chat
			.app
			.requests
			.ids(|p| matches!(p, Pending::QuotaStatus))
			.is_empty()
	);
	assert_eq!(chat.sent(1), ["session/new"]);
	assert!(chat.limit_facts().is_empty());

	let update: acp::SessionUpdate = serde_json::from_value(json!({
		"sessionUpdate": "usage_update", "used": 1, "size": 2,
		"_meta": {"_claude/rateLimit": {
			"status": "allowed", "rateLimitType": "five_hour", "utilization": 0.5
		}},
	}))
	.expect("valid update");
	let note = acp::SessionNotification::new(acp::SessionId::new("s1"), update);
	chat.app.event(&mut chat.ui, Event::Update(note));
	let facts = chat.limit_facts();
	assert_eq!(facts.len(), 2);
	assert_eq!(facts[0].0, "5h 50%");
	assert_eq!(facts[1].0, "7d N/A");
}

#[test]
fn a_refused_session_load_keeps_the_quota_snapshot_until_the_connection_ends() {
	let mut chat = Chat::opened(json!({
		"protocolVersion": 1,
		"agentCapabilities": {"quota": {}, "loadSession": true},
	}));
	assert_eq!(chat.sent(2), ["session/new", "quota/status"]);
	chat.reply(|p| matches!(p, Pending::QuotaStatus), Ok(quota_snapshot(41, 12)));
	let there = chat.app.launch.cwd.join("there");
	chat.pick_folder(&there);
	assert_eq!(chat.wire(3)[2]["method"], "session/load");

	let pushed = QuotaStatus::parse(&quota_snapshot(55, 20)).expect("a snapshot");
	chat.app.event(&mut chat.ui, Event::QuotaStatus(pushed));
	chat.reply(|p| matches!(p, Pending::Load(_)), Err(RpcError::new(-32603, "no such folder")));
	assert_eq!(chat.limit_facts()[0].0, "5h 55%");

	chat
		.app
		.event(&mut chat.ui, Event::Closed { status: None, stderr: Vec::new() });
	assert!(chat.app.agent.quota.limits.is_none());
	assert!(chat.limit_facts().is_empty());
}

#[test]
fn all_folders_lists_without_the_cwd_filter() {
	let here = Path::new("/work/app");
	let mine = params(&list_request(here, overlay::Scope::Here, None));
	assert_eq!(mine, json!({"cwd": "/work/app"}));
	let all = params(&list_request(here, overlay::Scope::All, Some("c2".to_owned())));
	assert_eq!(all, json!({"cursor": "c2"}));
}

#[test]
fn an_exported_log_has_each_message_then_stderr_and_initialize() {
	let at = Timestamp::from_second(1_791_892_800).expect("a timestamp");
	assert_eq!(log_name("claude", at), "claude-20261013-120000.jsonl");
	let message = |direction, json: &str| traffic::Message {
		at,
		direction,
		method: Some("session/new".to_owned()),
		id: Some(json!(1)),
		error: false,
		bytes: json.len(),
		json: json.to_owned(),
	};
	let messages = vec![
		message(traffic::Direction::Out, r#"{"jsonrpc":"2.0","id":1,"method":"session/new"}"#),
		message(traffic::Direction::In, r#"{"jsonrpc":"2.0","id":1,"res … [truncated: 99 bytes]"#),
	];
	let init: acp::InitializeResponse = serde_json::from_value(json!({
		"protocolVersion": 1,
		"agentInfo": {"name": "claude-agent-acp", "version": "1.2.3"},
		"authMethods": [{"id": "claude-login", "name": "Log in"}]
	}))
	.expect("an initialize answer");
	let text = log_text(&messages, &["boom".to_owned()], Some(&init));
	let lines: Vec<Value> = text
		.lines()
		.map(|l| serde_json::from_str(l).expect("a JSON line"))
		.collect();
	assert_eq!(lines.len(), 3);
	assert_eq!(lines[0]["dir"], json!("out"));
	assert_eq!(lines[0]["json"]["method"], json!("session/new"));
	assert_eq!(lines[1]["dir"], json!("in"));
	assert!(lines[1]["json"].is_string(), "a cut message stays text");
	assert_eq!(lines[2]["stderr"], json!(["boom"]));
	assert_eq!(lines[2]["initialize"]["agentInfo"]["version"], json!("1.2.3"));
	assert_eq!(lines[2]["initialize"]["authMethods"], json!(["claude-login"]));
	let empty: Value = serde_json::from_str(&log_text(&[], &[], None)).expect("one JSON line");
	assert_eq!(empty, json!({"stderr": [], "initialize": null}));
}

#[test]
fn preempted_turns_quiet_cancellations_without_hiding_failures() {
	let cancelled = json!({"stopReason": "cancelled", "usage": {"totalTokens": 42}});
	assert!(matches!(
		preempted_end(End::Response(cancelled.clone())),
		End::Preempted(Some(v)) if v == cancelled
	));
	assert!(matches!(preempted_end(End::Interrupted), End::Preempted(None)));
	assert!(matches!(
		preempted_end(End::Response(json!({"stopReason": "end_turn"}))),
		End::Response(_)
	));
	assert!(matches!(
		preempted_end(End::Failed { code: -32603, message: "boom".to_owned() }),
		End::Failed { .. }
	));
	assert_eq!(settled_of(&End::Preempted(None)), (osc::State::Idle, None));
}

#[test]
fn composer_placeholder_uses_session_title_once_named() {
	assert_eq!(
		serde_json::to_value(placeholder(Some("Frame queue"), "Antigravity")).unwrap(),
		json!([{"t": "“Frame queue”", "s": "em"}])
	);
	assert_eq!(
		serde_json::to_value(placeholder(Some("   "), "Antigravity")).unwrap(),
		json!("Ask Antigravity — / commands · @ files")
	);
	assert_eq!(
		serde_json::to_value(placeholder(None, "Antigravity")).unwrap(),
		json!("Ask Antigravity — / commands · @ files")
	);
}

#[test]
fn quota_switch_discards_the_pending_answer_and_never_renames_a_reading() {
	let mut chat = Chat::opened(json!({"protocolVersion":1,"agentCapabilities":{"quota":{}}}));
	let auth = |email: &str| {
		Event::AuthStatus(
			serde_json::from_value(json!({"kind":"account","label":"Plan","account":{"email":email}}))
				.unwrap(),
		)
	};
	chat.app.event(&mut chat.ui, auth("sun@example.org"));
	let pushed = || Event::QuotaStatus(QuotaStatus::parse(&quota_snapshot(10, 20)).unwrap());
	chat.app.event(&mut chat.ui, pushed());
	assert_eq!(
		chat
			.app
			.agent
			.quota
			.snapshot
			.as_ref()
			.unwrap()
			.account
			.as_deref(),
		Some("sun@example.org")
	);
	let asked = |chat: &Chat| chat.app.requests.ids(|p| matches!(p, Pending::QuotaStatus));
	let old = asked(&chat);
	assert_eq!(old.len(), 1);
	chat.app.event(&mut chat.ui, auth("moon@example.org"));
	assert!(chat.app.agent.quota.snapshot.is_none());
	let new = asked(&chat);
	assert_eq!(new.len(), 1, "asked once for the new account");
	assert_ne!(new, old);
	let answer = Event::Answer { id: old[0], result: Ok(quota_snapshot(10, 20)) };
	chat.app.event(&mut chat.ui, answer);
	assert!(chat.app.agent.quota.snapshot.is_none(), "the old account's answer");
	// The same account told again changes nothing.
	chat.app.event(&mut chat.ui, auth("moon@example.org"));
	assert_eq!(asked(&chat), new);
	chat.app.event(&mut chat.ui, pushed());
	assert_eq!(
		chat
			.app
			.agent
			.quota
			.snapshot
			.as_ref()
			.unwrap()
			.account
			.as_deref(),
		Some("moon@example.org")
	);
}

#[test]
fn signing_out_drops_the_accounts_limits_without_an_auth_push() {
	let mut chat = Chat::opened(json!({"protocolVersion":1,"agentCapabilities":{"quota":{}}}));
	let auth = |status: Value| Event::AuthStatus(serde_json::from_value(status).unwrap());
	let account = json!({"kind":"account","label":"Plan","account":{"email":"sun@example.org"}});
	chat.app.event(&mut chat.ui, auth(account));
	let pushed = QuotaStatus::parse(&quota_snapshot(10, 20)).unwrap();
	chat.app.event(&mut chat.ui, Event::QuotaStatus(pushed));
	assert!(chat.app.agent.quota.snapshot.is_some());

	let sign_out = |chat: &mut Chat| {
		let request = Request {
			what:   Pending::Logout,
			method: acp::AGENT_METHOD_NAMES.logout,
			params: Value::Null,
		};
		chat.app.answer(&mut chat.ui, request, Ok(json!({})));
	};
	sign_out(&mut chat);
	assert!(chat.app.agent.quota.snapshot.is_none());
	assert!(chat.limit_facts().is_empty());
	assert!(chat.app.sign_in.account.is_none(), "the next reading is not this account's");
	assert!(
		!chat
			.app
			.requests
			.in_flight(|p| matches!(p, Pending::QuotaStatus))
	);

	// What an agent that does report it says stays.
	let out = json!({"kind":"none","label":"Not logged in"});
	chat.app.event(&mut chat.ui, auth(out));
	sign_out(&mut chat);
	assert!(chat.app.sign_in.account.is_some());
}

#[test]
fn signing_in_asks_for_the_limits_again() {
	let mut chat = Chat::opened(json!({"protocolVersion":1,"agentCapabilities":{"quota":{}}}));
	let pushed = QuotaStatus::parse(&quota_snapshot(10, 20)).unwrap();
	chat.app.event(&mut chat.ui, Event::QuotaStatus(pushed));
	assert!(chat.app.agent.quota.snapshot.is_some());

	let request = Request {
		what:   Pending::Authenticate,
		method: acp::AGENT_METHOD_NAMES.authenticate,
		params: Value::Null,
	};
	chat.app.answer(&mut chat.ui, request, Ok(json!({})));
	assert!(chat.app.agent.quota.snapshot.is_none(), "it may be another account's");
	assert!(chat.limit_facts().is_empty());
	let asked = |sent: &[Value]| {
		sent
			.iter()
			.filter(|m| m["method"] == ext::QUOTA_STATUS)
			.count()
	};
	chat.wire_until(|sent| asked(sent) == 2);
}

/// The agent may tell the new account only after the sign-in ended, with the
/// limits asked for already.
#[test]
fn an_account_told_after_signing_in_still_gets_its_limits() {
	let mut chat = Chat::opened(json!({"protocolVersion":1,"agentCapabilities":{"quota":{}}}));
	let auth = |status: Value| Event::AuthStatus(serde_json::from_value(status).unwrap());
	let account = |email: &str| json!({"kind":"account","label":"Plan","account":{"email":email}});
	chat
		.app
		.event(&mut chat.ui, auth(account("sun@example.org")));
	let request = Request {
		what:   Pending::Authenticate,
		method: acp::AGENT_METHOD_NAMES.authenticate,
		params: Value::Null,
	};
	chat.app.answer(&mut chat.ui, request, Ok(json!({})));
	chat
		.app
		.event(&mut chat.ui, auth(account("moon@example.org")));
	chat.reply(|p| matches!(p, Pending::QuotaStatus), Ok(quota_snapshot(10, 20)));
	let snapshot = chat.app.agent.quota.snapshot.as_ref().expect("the limits");
	assert_eq!(snapshot.account.as_deref(), Some("moon@example.org"));

	// Signed out, there are none to ask for.
	chat
		.app
		.event(&mut chat.ui, auth(json!({"kind":"none","label":"Not logged in"})));
	assert!(
		!chat
			.app
			.requests
			.in_flight(|p| matches!(p, Pending::QuotaStatus))
	);
}

#[test]
fn an_agent_without_quota_cannot_publish_unsolicited_limits() {
	let mut chat = Chat::opened(json!({"protocolVersion":1}));
	chat.app.event(
		&mut chat.ui,
		Event::QuotaStatus(QuotaStatus::parse(&quota_snapshot(10, 20)).unwrap()),
	);
	assert!(chat.app.agent.quota.snapshot.is_none());
}

#[test]
fn agy_quota_never_runs_the_command_for_old_clients_or_when_acp_can_answer() {
	for (version, capabilities) in
		[("1.6.0", json!({})), ("1.6.1", json!({"quota":{}})), ("1.6.1-preview", json!({}))]
	{
		let mut chat = Chat::opened(
			json!({"protocolVersion":1,"agentInfo":{"name":"agy","version":version},"agentCapabilities":capabilities}),
		);
		chat.app.agent.spec = Some(stencil_acp::launch::Spec {
			program: "missing-agent".into(),
			args:    vec![],
			env:     vec![],
		});
		chat.app.refresh_agy(true);
		assert!(!chat.app.agent.quota.agy.running());
	}
	assert!(crate::agy::quota::supports("1.6.1"));
}
