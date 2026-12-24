//! Agent shapes: `task` (Claude `Task`/`Agent` with its child calls, Codex
//! collab agents, Cursor's `cursor/task`, Antigravity's `invoke_subagent`),
//! `ask` (`AskUserQuestion`), `plan_mode` (`ExitPlanMode`, `EnterPlanMode`,
//! Codex plan review, Cursor's `cursor/create_plan`), `skill`,
//! `agent_control` (`SendMessage`/`TaskStop`/`ListAgents`/`Monitor`,
//! Antigravity's `send_message`/`manage_subagents`),
//! `review` (Codex guardian) and `compaction`. A native subagent
//! (`subagent_spawned`) is a synthetic `task` call (`rawInput {name,
//! prompt}`, titled by its name) drawn as Claude's agent card.

use serde_json::Value;
use tern_sdk::ui::{self, AgentStats, AgentStatus, AgentTool, BadgeSpec, Node, Span};

use super::{
	Action, Card, Clamp, Cx, context_text, error_message, error_text, fail, input, input_bool,
	input_value, json_view, non_execution, note_text, output_text, plain_title, texts,
	tool_response, unfence,
};
use crate::{
	model::{Tool, ToolStatus},
	msg::Msg,
	transcript::Log,
	view::{compact, duration},
};

// ---------------------------------------------------------------------------
// task
// ---------------------------------------------------------------------------

/// omp's task (`task.ts`): `Task` · the description (or `N agents`), the
/// agent's tool/token/duration stats, and one `agent` node per subagent
/// holding its assignment, the calls it made (full tool nodes), its
/// thoughts while it runs and its report. No preview once it started.
pub(super) fn task<'a>(tool: &'a Tool, cx: &Cx<'a>) -> Card {
	let mut card = Card::new(stencil_i18n::tr!("view_tools_agents.task").into_owned(), "text");
	if tool.status != ToolStatus::Pending {
		card.preview = Some(Clamp::None);
	}
	card.note = tool.note.map(|note| match note {
		"needs input" => stencil_i18n::tr!("transcript.needs_input").into_owned(),
		"disconnected" => stencil_i18n::tr!("transcript.disconnected").into_owned(),
		other => other.to_owned(),
	});
	if input_value(tool, "receiverThreadIds").is_some()
		|| input_value(tool, "agentThreadId").is_some()
	{
		collab(tool, cx, &mut card);
	} else {
		subagent(tool, cx, &mut card);
	}
	card
}

/// Claude's `Task`/`Agent` (Antigravity's `invoke_subagent {Prompt, Role,
/// TypeName}` reads as its prompt, description and type): `rawInput
/// {description, prompt, subagent_type, model, effort, name,
/// run_in_background, isolation}`, the `PostToolUse`
/// `AgentOutput` (`content[]`, `totalToolUseCount`, `totalTokens`,
/// `totalDurationMs`, `status`), children by `parentToolUseId`.
fn subagent<'a>(tool: &'a Tool, cx: &Cx<'a>, card: &mut Card) {
	let response = tool_response(tool);
	let field = |key: &str| response.and_then(|r| r.get(key));
	let kind = input(tool, "subagent_type")
		.or_else(|| field("subagentType").and_then(Value::as_str))
		.or_else(|| input(tool, "TypeName"));
	let observed = cx.transcript.observed().find(|a| a.tool.id == tool.id);
	let description = input(tool, "description").or_else(|| input(tool, "Role"));
	card.target = description.map(one_line).or_else(|| plain_title(tool));
	let children = observed.map_or(tool.children.len(), |a| a.tools()) as u64;
	let tools = field("totalToolUseCount")
		.and_then(Value::as_u64)
		.or_else(|| (children > 0).then_some(children));
	let tokens = field("totalTokens").and_then(Value::as_u64);
	let took = field("totalDurationMs").and_then(Value::as_u64);
	if let Some(n) = tools {
		card.meta.push(
			stencil_i18n::tr!("counts.tools", count = usize::try_from(n).unwrap_or(usize::MAX)).into(),
		);
	}
	if let Some(n) = tokens {
		card.meta.push(format!("{} tokens", compact(n)).into());
	}
	if let Some(ms) = took {
		card.meta.push(duration(ms).into());
	}
	let launched = field("status").and_then(Value::as_str) == Some("async_launched");
	let mut badges = Vec::new();
	if launched || input_bool(tool, "run_in_background") == Some(true) {
		badges.push(badge(&stencil_i18n::tr!("view_tools_agents.background"), None));
	}
	if input(tool, "isolation").is_some() {
		badges.push(badge(&stencil_i18n::tr!("view_tools_agents.isolated"), None));
	}
	let prompt = input(tool, "prompt").or_else(|| input(tool, "Prompt"));
	let mut body = Vec::new();
	if let Some(prompt) = prompt {
		body.push(assignment(prompt));
	}
	if observed.is_some() {
		body.push(
			ui::row()
				.key("open")
				.gap("xs")
				.align("center")
				.role("omp.btn")
				.on_click(Msg::Dock(crate::view::dock::Action::View(tool.id.clone())))
				.child(ui::icon("eye").key("icon"))
				.child(
					ui::text(stencil_i18n::tr!("overlays_roster.open_transcript").into_owned())
						.key("label"),
				)
				.into(),
		);
	}
	if observed.is_some_and(|a| matches!(a.log, Log::Local(_))) {
		if !tool.said.is_empty() {
			body.push(output(&tool.said, false));
		}
	} else {
		body.extend(cx.children(tool).map(|child| super::node(child, cx)));
		match tool.status {
			ToolStatus::Done => {
				if let Some(report) = report(tool, prompt) {
					body.push(output(&report, false));
				}
			},
			ToolStatus::Error => {
				card.tone = Some("error");
				let message = error_message(tool).map_or_else(
					|| stencil_i18n::tr!("view_tools_agents.task_failed").into_owned(),
					|m| strip_trailers(&m),
				);
				body.push(error_text(&message));
			},
			_ => {
				if !tool.thought.trim().is_empty() && tool.said.trim().is_empty() {
					body.push(thought(&tool.thought));
				}
				if !tool.said.trim().is_empty() {
					body.push(output(&tool.said, !tool.status.settled()));
				}
			},
		}
	}
	let name = observed
		.map(|a| a.name)
		.or_else(|| input(tool, "name"))
		.or(kind)
		.unwrap_or("agent");
	let mut agent = ui::agent(name).status(agent_status(tool.status));
	if let Some(kind) = kind.filter(|k| *k != name) {
		agent = agent.agent(kind);
	}
	if let Some(task) = row_task(description.or(prompt), prompt).filter(|task| task != name) {
		agent = agent.task(task);
	}
	if let Some(model) = input(tool, "model") {
		agent = agent.model(model);
	}
	if let Some(level) = input(tool, "effort").and_then(thinking) {
		agent = agent.thinking(level);
	}
	if let Some(now) = current_tool(tool, cx) {
		agent = agent.tool(now);
	}
	let mut stats = AgentStats { tools, tokens, ..AgentStats::default() };
	if tool.status.settled() {
		stats.took = took.or(tool.took);
	} else {
		stats.age = Some(stencil_time::elapsed_millis(cx.now, tool.started));
	}
	agent = agent.stats(stats);
	if !badges.is_empty() {
		agent = agent.badges(badges);
	}
	card
		.body
		.push(agent_node(agent, &tool.id, format!("{}/agent", tool.id), body, cx));
}

/// Codex's collab calls (`spawnAgent`, `sendInput`, `resumeAgent`, `wait`,
/// `closeAgent`, …: `rawInput {prompt, receiverThreadIds, agentsStates,
/// model, reasoningEffort}`) and the legacy `subAgentActivity`
/// (`{agentThreadId, agentPath, activityKind}`): one agent per receiver
/// thread; the thread's calls and messages go under the agent when there
/// is one, else after the agents.
fn collab<'a>(tool: &'a Tool, cx: &Cx<'a>, card: &mut Card) {
	let legacy = input(tool, "agentThreadId");
	let threads: Vec<&str> = match legacy {
		Some(thread) => vec![thread],
		None => input_value(tool, "receiverThreadIds")
			.and_then(Value::as_array)
			.map_or_default(|ids| ids.iter().filter_map(Value::as_str).collect()),
	};
	let prompt = input(tool, "prompt");
	let op = match legacy {
		Some(_) => input(tool, "activityKind").map(words),
		None => plain_title(tool)
			.filter(|t| t != "spawnAgent" && !t.contains(' '))
			.map(|t| words(&t)),
	};
	let legacy_name = input(tool, "agentPath").and_then(|p| p.rsplit('/').find(|s| !s.is_empty()));
	card.target = if threads.len() > 1 {
		Some(stencil_i18n::tr!("counts.agents", count = threads.len()))
	} else {
		prompt
			.map(one_line)
			.or_else(|| legacy_name.map(str::to_owned))
	};
	if let Some(op) = op {
		card.meta.push(op.into());
	}
	let mut nested = Vec::new();
	nested.extend(cx.children(tool).map(|child| super::node(child, cx)));
	if !tool.thought.trim().is_empty() && tool.said.trim().is_empty() && !tool.status.settled() {
		nested.push(thought(&tool.thought));
	}
	if !tool.said.trim().is_empty() {
		nested.push(output(&tool.said, !tool.status.settled()));
	}
	let single = threads.len() == 1;
	let states = input_value(tool, "agentsStates");
	for thread in &threads {
		let state = states.and_then(|s| s.get(*thread));
		let status = state
			.and_then(|s| s.get("status"))
			.and_then(Value::as_str)
			.and_then(collab_status)
			.unwrap_or_else(|| agent_status(tool.status));
		let name = legacy_name.map_or_else(|| short_id(thread), str::to_owned);
		// The prompt is the assignment the body shows: no task on the row.
		let mut agent = ui::agent(name).status(status);
		if let Some(model) = input(tool, "model") {
			agent = agent.model(model);
		}
		if let Some(level) = input(tool, "reasoningEffort").and_then(thinking) {
			agent = agent.thinking(level);
		}
		let mut body = Vec::new();
		if let Some(prompt) = prompt {
			body.push(assignment(prompt));
		}
		if single {
			if let Some(now) = current_tool(tool, cx) {
				agent = agent.tool(now);
			}
			let tools = tool.children.len() as u64;
			let mut stats =
				AgentStats { tools: (tools > 0).then_some(tools), ..AgentStats::default() };
			if tool.status.settled() {
				stats.took = tool.took;
			} else {
				stats.age = Some(stencil_time::elapsed_millis(cx.now, tool.started));
			}
			agent = agent.stats(stats);
			body.append(&mut nested);
		}
		let said = body
			.iter()
			.any(|n| n.props().get("role").and_then(Value::as_str) == Some("omp.task.output"));
		if !said
			&& let Some(message) = state
				.and_then(|s| s.get("message"))
				.and_then(Value::as_str)
				.filter(|m| !m.trim().is_empty())
		{
			body.push(output(message, false));
		}
		card
			.body
			.push(agent_node(agent, &tool.id, format!("{}/{thread}", tool.id), body, cx));
	}
	card.body.append(&mut nested);
	if tool.status == ToolStatus::Error {
		card.tone = Some("error");
		if !card.body.is_empty()
			&& let Some(message) = error_message(tool)
		{
			card.body.push(error_text(&message));
		}
	}
}

/// An `agent` node keyed `key` with `children`; it folds with the task
/// (open when the user opened the task) unless the user folded it.
fn agent_node(
	agent: ui::Agent<Msg>,
	parent: &str,
	key: String,
	children: Vec<Node<Msg>>,
	cx: &Cx<'_>,
) -> Node<Msg> {
	let mut agent = agent.key(key.as_str());
	if !children.is_empty() {
		let collapsed = cx
			.fold(&key)
			.unwrap_or_else(|| cx.fold(parent).unwrap_or(true));
		agent = agent
			.collapsible(true)
			.collapsed(collapsed)
			.on_toggle(move |collapsed| {
				Msg::Transcript(Action::Toggle { key: key.clone(), collapsed })
			});
	}
	agent.children(children).into()
}

/// The agent row's task: `task` on one line, unless it only repeats the
/// assignment (`prompt`) its body shows.
fn row_task(task: Option<&str>, prompt: Option<&str>) -> Option<String> {
	let task = one_line(task?);
	match prompt {
		Some(prompt) if one_line(prompt) == task => None,
		_ => Some(task),
	}
}

/// The assignment, Markdown (`omp.task.assignment`).
fn assignment(prompt: &str) -> Node<Msg> {
	ui::md(prompt.trim())
		.key("assignment")
		.role("omp.task.assignment")
		.into()
}

/// What the subagent reported (`omp.task.output`), streaming while it runs.
fn output(text: &str, stream: bool) -> Node<Msg> {
	let mut md = ui::md(text.trim()).key("output").role("omp.task.output");
	if stream {
		md = md.stream(true);
	}
	md.into()
}

/// The subagent's thinking while it runs (omp's think shape: muted
/// Markdown, `omp.think`).
fn thought(text: &str) -> Node<Msg> {
	ui::md(text.trim())
		.key("thought")
		.role("omp.think")
		.tone("muted")
		.stream(true)
		.into()
}

/// The subagent's report: `AgentOutput.content` texts, else the result's
/// content (not the prompt copy the call carried), else the raw result
/// without the `agentId:` / `<usage>` trailers.
fn report(tool: &Tool, prompt: Option<&str>) -> Option<String> {
	let structured = tool_response(tool)
		.and_then(|r| r.get("content"))
		.and_then(Value::as_array)
		.map(|blocks| {
			blocks
				.iter()
				.filter_map(|b| b.get("text").and_then(Value::as_str))
				.collect::<Vec<_>>()
				.join("\n\n")
		});
	if let Some(text) = structured.filter(|t| !t.trim().is_empty()) {
		return Some(text);
	}
	let content = texts(tool)
		.map(unfence)
		.filter(|t| Some(t.trim()) != prompt.map(str::trim))
		.collect::<Vec<_>>()
		.join("\n\n");
	if !content.trim().is_empty() {
		return Some(content);
	}
	match &tool.raw_output {
		Some(Value::String(raw)) => Some(strip_trailers(raw)).filter(|t| !t.is_empty()),
		_ => (!tool.said.trim().is_empty()).then(|| tool.said.clone()),
	}
}

/// `text` without Claude's `agentId: … (use SendMessage …)` line and
/// `<usage>…</usage>` block.
fn strip_trailers(text: &str) -> String {
	let mut cut = text.len();
	if let Some(i) = text.find("<usage>") {
		cut = cut.min(i);
	}
	if let Some(i) = text.find("\nagentId:") {
		cut = cut.min(i);
	}
	if text.starts_with("agentId:") {
		cut = 0;
	}
	text[..cut].trim().to_owned()
}

/// The call the subagent runs now: its last unsettled child.
fn current_tool(tool: &Tool, cx: &Cx<'_>) -> Option<AgentTool> {
	if tool.status.settled() {
		return None;
	}
	let child = tool
		.children
		.iter()
		.rev()
		.filter_map(|id| cx.transcript.tool(id))
		.find(|c| !c.status.settled())?;
	Some(AgentTool {
		name:   child.name.clone(),
		intent: plain_title(child),
		age:    Some(stencil_time::elapsed_millis(cx.now, child.started)),
	})
}

/// The agent state of a call in `status`.
const fn agent_status(status: ToolStatus) -> AgentStatus {
	match status {
		ToolStatus::Pending => AgentStatus::Pending,
		ToolStatus::Running => AgentStatus::Running,
		ToolStatus::Done => AgentStatus::Done,
		ToolStatus::Error => AgentStatus::Failed,
		ToolStatus::Cancelled => AgentStatus::Aborted,
	}
}

/// The agent state of a Codex `agentsStates[thread].status`.
fn collab_status(status: &str) -> Option<AgentStatus> {
	Some(match status {
		"pendingInit" => AgentStatus::Pending,
		"running" => AgentStatus::Running,
		"completed" | "shutdown" => AgentStatus::Done,
		"errored" | "notFound" => AgentStatus::Failed,
		"interrupted" => AgentStatus::Aborted,
		_ => return None,
	})
}

/// omp's `thinkingToken`: the model chip's dot for a reasoning level.
fn thinking(level: &str) -> Option<&'static str> {
	Some(match level {
		"minimal" => "thinkingMinimal",
		"low" => "thinkingLow",
		"medium" => "thinkingMedium",
		"high" => "thinkingHigh",
		"xhigh" | "max" => "thinkingXhigh",
		"persistent" => "thinkingPersistent",
		_ => return None,
	})
}

/// A thread id short enough for an agent chip.
fn short_id(id: &str) -> String {
	if id.chars().count() <= 12 {
		id.to_owned()
	} else {
		id.chars().take(8).collect()
	}
}

// ---------------------------------------------------------------------------
// ask
// ---------------------------------------------------------------------------

/// One question asked.
struct Question {
	/// Its text.
	text:    String,
	/// The option labels.
	options: Vec<String>,
	/// Several options may be picked.
	multi:   bool,
}

/// What the user said to one question.
struct Answer {
	/// The answer (`a, b` for several picks).
	value: Option<String>,
	/// A note they added.
	note:  Option<String>,
}

impl Answer {
	/// No answer.
	const NONE: Self = Self { value: None, note: None };
}

/// omp's ask (`ask.ts`): `Ask` · the first question, `N questions`; while
/// pending an inline head waiting for the answer; then the question(s) as
/// Markdown over the options, the chosen ones checked (`omp.tool.answer`),
/// the rest muted (`omp.tool.answer.off`), a custom answer quoted.
pub(super) fn ask(tool: &Tool, _cx: &Cx<'_>) -> Card {
	let questions = questions(tool);
	let mut card = Card::new(stencil_i18n::tr!("view_tools_agents.ask").into_owned(), "text");
	card.target = questions
		.first()
		.map(|q| first_line(&q.text))
		.or_else(|| plain_title(tool));
	if questions.len() > 1 {
		card
			.meta
			.push(stencil_i18n::tr!("view_tools_agents.questions", count = questions.len()).into());
	}
	match tool.status {
		ToolStatus::Pending | ToolStatus::Running => {
			card.inline = true;
			card.body.push(waiting());
		},
		ToolStatus::Done => {
			if let Some(answers) = answers(tool, &questions) {
				let answered = answers
					.iter()
					.any(|a| a.value.is_some() || a.note.is_some());
				if !answered {
					card.tone = Some("warning");
				}
				if let [q] = questions.as_slice() {
					card.body.push(question(&q.text));
					card
						.body
						.extend(answer_rows(q, answers.first().unwrap_or(&Answer::NONE)));
				} else {
					for (i, (q, a)) in questions.iter().zip(&answers).enumerate() {
						let mut rows = vec![question(&q.text)];
						rows.extend(answer_rows(q, a));
						card
							.body
							.push(ui::section().key(format!("q{i}")).children(rows).into());
					}
				}
			} else {
				card.tone = Some("warning");
				if let Some(text) = output_text(tool) {
					card.body.push(note_text(text));
				}
			}
		},
		ToolStatus::Error | ToolStatus::Cancelled => {},
	}
	card
}

/// The questions of an `AskUserQuestion` (`rawInput.questions`, else the
/// structured output's), or omp's own `{question, options}`.
fn questions(tool: &Tool) -> Vec<Question> {
	let list = input_value(tool, "questions")
		.or_else(|| tool_response(tool).and_then(|r| r.get("questions")))
		.and_then(Value::as_array);
	if let Some(list) = list {
		return list
			.iter()
			.filter_map(|q| {
				let text = q.get("question").and_then(Value::as_str)?;
				let options = labels(q.get("options"));
				let multi = q
					.get("multiSelect")
					.and_then(Value::as_bool)
					.unwrap_or(false);
				Some(Question { text: text.to_owned(), options, multi })
			})
			.collect();
	}
	input(tool, "question").map_or_default(|text| {
		vec![Question {
			text:    text.to_owned(),
			options: labels(input_value(tool, "options")),
			multi:   input_bool(tool, "multi").unwrap_or(false),
		}]
	})
}

/// The labels of `options`: strings or `{label}`s.
fn labels(options: Option<&Value>) -> Vec<String> {
	options.and_then(Value::as_array).map_or_default(|o| {
		o.iter()
			.filter_map(|option| {
				option
					.as_str()
					.or_else(|| option.get("label").and_then(Value::as_str))
					.map(str::to_owned)
			})
			.collect()
	})
}

/// The answers per question, in order: Claude's structured
/// `AskUserQuestionOutput.answers` / `annotations` (keyed by question text),
/// the input's `answers`, else parsed from the result text (`"<q>"="<a>"`);
/// `None` when nothing says how they answered.
fn answers(tool: &Tool, questions: &[Question]) -> Option<Vec<Answer>> {
	let response = tool_response(tool);
	let notes = response.and_then(|r| r.get("annotations"));
	let map = response
		.and_then(|r| r.get("answers"))
		.or_else(|| input_value(tool, "answers"))
		.filter(|a| a.is_object());
	if let Some(map) = map {
		return Some(
			questions
				.iter()
				.map(|q| Answer {
					value: map
						.get(&q.text)
						.and_then(value_text)
						.filter(|v| !v.trim().is_empty()),
					note:  notes
						.and_then(|n| n.get(&q.text))
						.and_then(|n| n.get("notes"))
						.and_then(Value::as_str)
						.filter(|n| !n.trim().is_empty())
						.map(str::to_owned),
				})
				.collect(),
		);
	}
	let text = output_text(tool)?;
	let parsed: Vec<Answer> = questions
		.iter()
		.map(|q| Answer { value: quoted_answer(&text, &q.text), note: None })
		.collect();
	parsed.iter().any(|a| a.value.is_some()).then_some(parsed)
}

/// An answer value: a string, or an array of picks joined by `, `.
fn value_text(value: &Value) -> Option<String> {
	match value {
		Value::String(s) => Some(s.clone()),
		Value::Array(items) => Some(
			items
				.iter()
				.filter_map(Value::as_str)
				.collect::<Vec<_>>()
				.join(", "),
		),
		_ => None,
	}
}

/// The answer to `question` in Claude's result text: `"<question>"="<answer>"`
/// followed by `, "`, `.` or the end.
fn quoted_answer(text: &str, question: &str) -> Option<String> {
	let head = format!("\"{question}\"=\"");
	let start = text.find(&head)? + head.len();
	let rest = &text[start..];
	let end = rest.match_indices('"').map(|(i, _)| i).find(|&i| {
		let after = &rest[i + 1..];
		after.is_empty()
			|| after.starts_with(", \"")
			|| after.starts_with('.')
			|| after.starts_with(' ')
	})?;
	Some(rest[..end].to_owned()).filter(|a| !a.trim().is_empty())
}

/// The muted `Waiting for your answer…` line of a pending question.
fn waiting() -> Node<Msg> {
	ui::text(
		Span::new(stencil_i18n::tr!("view_tools_agents.waiting_for_your_answer").into_owned())
			.style("muted"),
	)
	.key("waiting")
	.into()
}

/// A question as Markdown.
fn question(text: &str) -> Node<Msg> {
	ui::md(text).key("question").into()
}

/// omp's `describeAnswers`: every option, chosen ones checked; a custom
/// answer quoted; the note as context; `Cancelled` when nothing was chosen.
fn answer_rows(q: &Question, a: &Answer) -> Vec<Node<Msg>> {
	let Some(value) = a.value.as_deref() else {
		return match &a.note {
			Some(note) => vec![context_text(vec![Span::new(note.as_str()).style("muted")])],
			None => vec![
				ui::text(
					Span::new(stencil_i18n::tr!("view_tools_agents.cancelled").into_owned())
						.style("warning"),
				)
				.key("cancelled")
				.tone("warning")
				.into(),
			],
		};
	};
	let picks: Vec<&str> = if q.options.iter().any(|o| o == value) || !q.multi {
		vec![value]
	} else {
		value.split(", ").collect()
	};
	let mut rows: Vec<Node<Msg>> = q
		.options
		.iter()
		.enumerate()
		.map(|(i, label)| answer_row(i.to_string(), label, picks.contains(&label.as_str())))
		.collect();
	let custom: Vec<&str> = picks
		.iter()
		.copied()
		.filter(|p| !q.options.iter().any(|o| o == p))
		.collect();
	if !custom.is_empty() {
		rows.push(answer_row(
			"custom".to_owned(),
			&format!("\u{201c}{}\u{201d}", custom.join(", ")),
			true,
		));
	}
	if let Some(note) = &a.note {
		rows.push(context_text(vec![Span::new(note.as_str()).style("muted")]));
	}
	rows
}

/// omp's `answerRow`: a success check and the label (`omp.tool.answer`), or
/// the muted label alone (`omp.tool.answer.off`).
fn answer_row(key: String, label: &str, chosen: bool) -> Node<Msg> {
	let mut row = ui::row()
		.key(key)
		.gap("sm")
		.align("baseline")
		.role(if chosen {
			"omp.tool.answer"
		} else {
			"omp.tool.answer.off"
		});
	if chosen {
		row = row.child(ui::icon("check").key("icon").tone("success"));
	}
	row.child(
		ui::text(Span::new(label).style(if chosen { "toolOutput" } else { "muted" }))
			.key("label")
			.wrap("word"),
	)
	.into()
}

// ---------------------------------------------------------------------------
// plan mode
// ---------------------------------------------------------------------------

/// Plan mode, ask-shaped (omp has no plan tool): leaving it (`ExitPlanMode`,
/// Codex's `Implement this plan?` review) is `Plan` · the question, the
/// plan as Markdown and the outcome as answer rows; entering it
/// (`EnterPlanMode`) is an inline `Plan` · `enter plan mode` head.
pub(super) fn plan_mode(tool: &Tool, _cx: &Cx<'_>) -> Card {
	if tool.given.as_deref() == Some("CreatePlan") {
		return cursor_plan(tool);
	}
	let mut card = Card::new(stencil_i18n::tr!("view_tools_agents.plan").into_owned(), "text");
	if tool.given.as_deref() == Some("EnterPlanMode") {
		card.target = Some(stencil_i18n::tr!("view_tools_agents.enter_plan_mode").into_owned());
		card.inline = true;
		return card;
	}
	let claude = tool.given.as_deref() == Some("ExitPlanMode");
	let (yes, no) = if claude {
		(
			stencil_i18n::tr!("view_tools_agents.yes").into_owned(),
			stencil_i18n::tr!("view_tools_agents.no_keep_planning").into_owned(),
		)
	} else {
		(
			stencil_i18n::tr!("view_tools_agents.yes_implement_this_plan").into_owned(),
			stencil_i18n::tr!("view_tools_agents.no_and_tell_codex_what_to_do_differently")
				.into_owned(),
		)
	};
	card.target = Some(
		plain_title(tool)
			.filter(|t| !claude && t.ends_with('?'))
			.unwrap_or_else(|| {
				if claude {
					stencil_i18n::tr!("view_tools_agents.ready_to_code").into_owned()
				} else {
					stencil_i18n::tr!("view_tools_agents.implement_this_plan").into_owned()
				}
			}),
	);
	let plan = input(tool, "plan")
		.or_else(|| {
			tool_response(tool)
				.and_then(|r| r.get("plan"))
				.and_then(Value::as_str)
		})
		.map(str::to_owned)
		.or_else(|| (!tool.status.settled()).then(|| texts(tool).collect::<Vec<_>>().join("\n\n")))
		.filter(|p| !p.trim().is_empty());
	if let Some(plan) = plan {
		card.body.push(ui::md(plan.trim()).key("plan").into());
	}
	let rejected = non_execution(tool) == Some("user-rejected")
		|| (tool.status == ToolStatus::Error
			&& error_message(tool).is_some_and(|m| {
				let m = m.to_lowercase();
				m.contains("keep planning") || m.contains("reject")
			}));
	match tool.status {
		ToolStatus::Pending | ToolStatus::Running => card.body.push(waiting()),
		ToolStatus::Done | ToolStatus::Error if rejected => {
			card.body.push(answer_row("0".to_owned(), &yes, false));
			card.body.push(answer_row("1".to_owned(), &no, true));
			if let Some(feedback) = tool
				.meta
				.get("claudeCode")
				.and_then(|c| c.get("userFeedback"))
				.and_then(Value::as_str)
				.filter(|f| !f.trim().is_empty())
			{
				card
					.body
					.push(context_text(vec![Span::new(feedback).style("muted")]));
			}
		},
		ToolStatus::Done => {
			card.body.push(answer_row("0".to_owned(), &yes, true));
			card.body.push(answer_row("1".to_owned(), &no, false));
		},
		ToolStatus::Error => {
			if !card.body.is_empty() {
				let message = error_message(tool)
					.unwrap_or_else(|| stencil_i18n::tr!("view_tools_agents.plan_failed").into_owned());
				fail(&mut card, &message);
			}
		},
		ToolStatus::Cancelled => {},
	}
	card
}

/// Cursor's `cursor/create_plan` (`rawInput {name, overview, plan, todos,
/// phases}`, the answer in `rawOutput {outcome, reason}`): `Plan` · its
/// name, an outcome badge (`accepted`, `rejected`, `cancelled`); the
/// overview as context, the plan as Markdown, its todos as a checklist,
/// then the wait for the answer or a rejection's reason.
fn cursor_plan(tool: &Tool) -> Card {
	let mut card = Card::new(stencil_i18n::tr!("view_tools_agents.plan").into_owned(), "text");
	card.preview = Some(Clamp::None);
	card.open = !tool.status.settled();
	card.target = input(tool, "name")
		.map(one_line)
		.or_else(|| plain_title(tool));
	let outcome = tool
		.raw_output
		.as_ref()
		.and_then(|o| o.get("outcome"))
		.and_then(Value::as_str);
	match outcome {
		Some("accepted") => card
			.badges
			.push(badge(&stencil_i18n::tr!("view_tools_agents.accepted_badge"), Some("success"))),
		Some("rejected") => card
			.badges
			.push(badge(&stencil_i18n::tr!("view_tools_agents.rejected_badge"), Some("error"))),
		Some("cancelled") => card
			.badges
			.push(badge(&stencil_i18n::tr!("view_tools_agents.cancelled_badge"), Some("warning"))),
		_ => {},
	}
	// A context line keyed `key` (the overview and the reason both are).
	let context = |key: &str, text: &str| -> Node<Msg> {
		ui::text(Span::new(text.trim()).style("muted"))
			.key(key)
			.wrap("word")
			.role("omp.tool.context")
			.into()
	};
	if let Some(overview) = input(tool, "overview") {
		card.body.push(context("overview", overview));
	}
	if let Some(plan) = input(tool, "plan").filter(|p| !p.trim().is_empty()) {
		card.body.push(ui::md(plan.trim()).key("plan").into());
	}
	if let Some(list) = tool
		.raw_input
		.as_ref()
		.and_then(super::todo::plan_checklist)
	{
		card.body.push(list);
	}
	if !tool.status.settled() {
		card.body.push(waiting());
	} else if outcome == Some("rejected")
		&& let Some(reason) = tool
			.raw_output
			.as_ref()
			.and_then(|o| o.get("reason"))
			.and_then(Value::as_str)
			.filter(|r| !r.trim().is_empty())
	{
		card.body.push(context("reason", reason));
	}
	card
}

// ---------------------------------------------------------------------------
// skill
// ---------------------------------------------------------------------------

/// A skill load (Claude `Skill`, `rawInput {skill, args}`): `Skill` · the
/// skill, its arguments as meta; what it loaded as Markdown when the result
/// says more than `Launching skill: …`; inline without a body.
pub(super) fn skill(tool: &Tool, _cx: &Cx<'_>) -> Card {
	let mut card = Card::new(stencil_i18n::tr!("view_tools_agents.skill").into_owned(), "text");
	card.target = input(tool, "skill")
		.or_else(|| input(tool, "name"))
		.map(str::to_owned)
		.or_else(|| {
			plain_title(tool).map(|t| {
				t.strip_prefix("Load skill:")
					.map_or_else(|| t.clone(), |s| s.trim().to_owned())
			})
		})
		.filter(|t| t != "Load skill");
	if let Some(args) = input(tool, "args") {
		card.meta.push(one_line(args).into());
	}
	if tool.status == ToolStatus::Done
		&& let Some(text) = output_text(tool)
	{
		let loaded = text
			.lines()
			.skip_while(|l| l.trim().is_empty() || l.starts_with("Launching skill:"))
			.collect::<Vec<_>>()
			.join("\n");
		if !loaded.trim().is_empty() {
			card.body.push(ui::md(loaded.trim()).key("output").into());
		}
	}
	card.inline = card.body.is_empty();
	card
}

// ---------------------------------------------------------------------------
// agent control
// ---------------------------------------------------------------------------

/// Messages to and control of running agents (Claude `SendMessage`,
/// `TaskStop`, `ListAgents`, `Monitor`; Antigravity's `send_message`
/// `{Recipient, Message}` and `manage_subagents {Action, ConversationIds}`):
/// a titled head with the recipient, task or description as target; the
/// message as Markdown, the result as a note (`ListAgents`: Markdown), or a
/// JSON tree when it is structured; inline without a body. Antigravity names
/// subagents by conversation id: the tray's name for it, else its first 8
/// characters.
pub(super) fn agent_control(tool: &Tool, cx: &Cx<'_>) -> Card {
	let given = tool.given.as_deref().unwrap_or("");
	let response = tool_response(tool);
	let field = |key: &str| response.and_then(|r| r.get(key));
	let agent = |id: &str| {
		cx.transcript
			.agent_label(id)
			.unwrap_or_else(|| id.get(..8).unwrap_or(id))
			.to_owned()
	};
	let mut card = match given {
		"SendMessage" | "send_message" => {
			let mut card =
				Card::new(stencil_i18n::tr!("view_tools_agents.send_message").into_owned(), "text");
			card.target = input(tool, "Recipient")
				.map(agent)
				.or_else(|| first_input(tool, &["to", "recipient", "agent_id", "agentId", "name"]));
			if let Some(message) =
				first_input(tool, &["message", "Message", "content", "prompt", "text"])
			{
				card.body.push(ui::md(message.trim()).key("message").into());
			}
			card
		},
		"manage_subagents" if input(tool, "Action") == Some("kill") => {
			let ids: Vec<String> = input_value(tool, "ConversationIds")
				.and_then(Value::as_array)
				.into_iter()
				.flatten()
				.filter_map(Value::as_str)
				.map(agent)
				.collect();
			let mut card = Card::new(
				stencil_i18n::tr!("view_tools_agents.stop_agents", count = ids.len()),
				"text",
			);
			card.target = (!ids.is_empty()).then(|| ids.join(", "));
			card
		},
		"manage_subagents" if input(tool, "Action") == Some("kill_all") => {
			Card::new(stencil_i18n::tr!("view_tools_agents.stop_all_agents"), "text")
		},
		"manage_subagents" if input(tool, "Action") == Some("list") => {
			Card::new(stencil_i18n::tr!("view_tools_agents.list_agents").into_owned(), "text")
		},
		"TaskStop" => {
			let mut card =
				Card::new(stencil_i18n::tr!("view_tools_agents.stop_task").into_owned(), "text");
			card.target = first_input(tool, &["task_id", "shell_id"])
				.or_else(|| field("task_id").and_then(Value::as_str).map(str::to_owned));
			if let Some(kind) = field("task_type").and_then(Value::as_str) {
				card.meta.push(kind.to_owned().into());
			}
			card
		},
		"ListAgents" => {
			Card::new(stencil_i18n::tr!("view_tools_agents.list_agents").into_owned(), "text")
		},
		"Monitor" => {
			let mut card = Card::new(stencil_i18n::tr!("view_tools_agents.monitor"), "text");
			card.target = input(tool, "description").map(one_line);
			let source = input(tool, "command").or_else(|| {
				input_value(tool, "ws")
					.and_then(|w| w.get("url"))
					.and_then(Value::as_str)
			});
			if let Some(source) = source {
				card.meta.push(one_line(source).into());
			}
			if field("persistent").and_then(Value::as_bool) == Some(true) {
				card.meta.push("persistent".into());
			} else if let Some(ms) = field("timeoutMs")
				.and_then(Value::as_u64)
				.or_else(|| input_value(tool, "timeout_ms").and_then(Value::as_u64))
				.filter(|&ms| ms > 0)
			{
				card.meta.push(format!("timeout {}", duration(ms)).into());
			}
			card
		},
		other => {
			let mut card = Card::new(
				if other.is_empty() {
					stencil_i18n::tr!("view_tools_agents.agent")
				} else {
					std::borrow::Cow::Borrowed(other)
				},
				"text",
			);
			card.target = plain_title(tool).filter(|t| t != other);
			card
		},
	};
	if tool.status == ToolStatus::Done {
		if let Some(text) = output_text(tool) {
			card.body.push(if given == "ListAgents" {
				ui::md(text.trim()).key("output").into()
			} else {
				note_text(text.trim())
			});
		} else if let Some(result) = &tool.raw_output
			&& match result {
				Value::Object(o) => !o.is_empty(),
				Value::Array(a) => !a.is_empty(),
				_ => false,
			} {
			card.body.push(json_view(result.clone()));
		}
	}
	card.inline = card.body.is_empty();
	if tool.status == ToolStatus::Error && !card.body.is_empty() {
		let message = error_message(tool).unwrap_or_else(|| {
			stencil_i18n::tr!("view_tools_agents.tool_failed", tool = card.title.as_str())
		});
		fail(&mut card, &message);
	}
	card
}

/// The first non-empty string input among `keys`, on one line.
fn first_input(tool: &Tool, keys: &[&str]) -> Option<String> {
	keys.iter().find_map(|k| input(tool, k)).map(str::to_owned)
}

// ---------------------------------------------------------------------------
// review
// ---------------------------------------------------------------------------

/// Codex's guardian review of an action (`rawInput {reviewId, action}`,
/// `rawOutput {review: {status, riskLevel, rationale, userAuthorization}}`,
/// content `Status: …\nAction: …\nRisk: …\nRationale: …`): `Review` · the
/// action, a verdict badge toned by the outcome and a risk badge; the
/// rationale as Markdown and the authorization as context.
pub(super) fn review(tool: &Tool, _cx: &Cx<'_>) -> Card {
	let mut card = Card::new(stencil_i18n::tr!("view_tools_agents.review").into_owned(), "text");
	let lines: Vec<(&str, &str)> = texts(tool)
		.flat_map(str::lines)
		.filter_map(|l| l.split_once(": "))
		.collect();
	let line = |key: &str| {
		lines
			.iter()
			.rev()
			.find(|(k, _)| *k == key)
			.map(|(_, v)| v.trim())
			.filter(|v| !v.is_empty())
	};
	let action = input_value(tool, "action");
	let command = action.and_then(|a| a.get("command")).and_then(|c| match c {
		Value::String(s) => Some(s.clone()),
		Value::Array(parts) => Some(
			parts
				.iter()
				.filter_map(Value::as_str)
				.collect::<Vec<_>>()
				.join(" "),
		),
		_ => None,
	});
	if let Some(command) = command.filter(|c| !c.trim().is_empty()) {
		card.target = Some(command);
		card.target_kind = "command";
		card.lang = Some("bash");
	} else {
		card.target = line("Action").map(str::to_owned);
	}
	let review = tool.raw_output.as_ref().and_then(|o| o.get("review"));
	let field = |key: &str| review.and_then(|r| r.get(key)).and_then(Value::as_str);
	let verdict = field("status")
		.map(str::to_owned)
		.or_else(|| line("Status").map(str::to_owned))
		.filter(|_| tool.status.settled());
	if let Some(verdict) = verdict {
		let (text, tone) = match verdict.to_lowercase().replace([' ', '_'], "").as_str() {
			"approved" => (stencil_i18n::tr!("view_tools_agents.approved_badge"), "success"),
			"denied" => (stencil_i18n::tr!("view_tools_agents.denied_badge"), "error"),
			"aborted" => (stencil_i18n::tr!("view_tools_agents.aborted_badge"), "warning"),
			"timedout" => (stencil_i18n::tr!("view_tools_agents.timed_out_badge"), "warning"),
			_ => (std::borrow::Cow::Borrowed(""), ""),
		};
		if !text.is_empty() {
			card.badges.push(badge(&text, Some(tone)));
			if tone != "success" {
				card.tone = Some(tone);
			}
		}
	}
	if let Some(risk) = field("riskLevel").or_else(|| line("Risk")) {
		let tone = match risk.to_lowercase().as_str() {
			"medium" => Some("warning"),
			"high" | "critical" => Some("error"),
			_ => None,
		};
		card.badges.push(badge(
			&stencil_i18n::tr!("view_tools_agents.risk", risk = risk.to_lowercase()),
			tone,
		));
	}
	if let Some(rationale) = field("rationale").or_else(|| line("Rationale")) {
		card.body.push(ui::md(rationale).key("rationale").into());
	}
	if let Some(auth) = field("userAuthorization").or_else(|| line("Authorization")) {
		card.body.push(context_text(vec![
			Span::new(stencil_i18n::tr!("view_tools_agents.authorization").into_owned())
				.style("muted"),
			Span::new(auth).style("muted"),
		]));
	}
	card.inline = card.body.is_empty() && !tool.status.settled();
	card
}

// ---------------------------------------------------------------------------
// compaction
// ---------------------------------------------------------------------------

/// A context compaction (Claude's legacy `compact` call, Codex's
/// `contextCompaction`), omp's compaction notice as an inline head:
/// `Compacting` / `Compacted` · the trigger, `180K → 12K tokens`, the time.
pub(super) fn compaction(tool: &Tool, _cx: &Cx<'_>) -> Card {
	let title = match tool.status {
		ToolStatus::Pending | ToolStatus::Running => {
			stencil_i18n::tr!("view_tools_agents.compacting").into_owned()
		},
		ToolStatus::Done => stencil_i18n::tr!("view_tools_agents.compacted").into_owned(),
		ToolStatus::Error | ToolStatus::Cancelled => {
			stencil_i18n::tr!("view_tools_agents.compaction").into_owned()
		},
	};
	let mut card = Card::new(title, "text");
	card.inline = true;
	let out = tool.raw_output.as_ref();
	let field = |key: &str| out.and_then(|o| o.get(key));
	if let Some(trigger) = field("trigger").and_then(Value::as_str) {
		card.target = Some(trigger.to_owned());
	}
	let before = field("preTokens")
		.and_then(Value::as_u64)
		.filter(|&n| n > 0);
	let after = field("postTokens").and_then(Value::as_u64);
	match (before, after) {
		(Some(b), Some(a)) => card
			.meta
			.push(format!("{} → {} tokens", compact(b), compact(a)).into()),
		(Some(b), None) => card.meta.push(format!("from {} tokens", compact(b)).into()),
		(None, Some(a)) => card.meta.push(format!("to {} tokens", compact(a)).into()),
		(None, None) => {},
	}
	if let Some(ms) = field("durationMs").and_then(Value::as_u64) {
		card.meta.push(duration(ms).into());
	}
	card
}

// ---------------------------------------------------------------------------
// Shared
// ---------------------------------------------------------------------------

/// A head or agent badge.
fn badge(text: &str, tone: Option<&str>) -> BadgeSpec {
	BadgeSpec { text: text.to_owned(), tone: tone.map(Into::into), title: None }
}

/// `text` on one line, whitespace collapsed (omp's `taskSummary`).
fn one_line(text: &str) -> String {
	text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first line of `text`, trimmed.
fn first_line(text: &str) -> String {
	text.trim().lines().next().unwrap_or("").trim().to_owned()
}

/// `sendInput` → `send input`.
fn words(camel: &str) -> String {
	let mut out = String::with_capacity(camel.len() + 4);
	for c in camel.chars() {
		if c.is_uppercase() && !out.is_empty() {
			out.push(' ');
		}
		out.extend(c.to_lowercase());
	}
	out.replace('_', " ")
}

#[cfg(test)]
mod tests {
	use serde_json::{Value, json};
	use tern_sdk::ui::Node;

	use super::super::testkit::{CWD, all, apply, end, live, render, render_in, tool};
	use crate::{msg::Msg, transcript::Transcript, view::Main};

	/// The `agent` nodes under `n`.
	fn agents(n: &Node<Msg>) -> Vec<&Node<Msg>> {
		all(n, "agent")
	}

	/// The nodes under `n` with role `role`.
	fn with_role<'a>(n: &'a Node<Msg>, role: &str) -> Vec<&'a Node<Msg>> {
		let mut out = Vec::new();
		let mut stack = vec![n];
		while let Some(x) = stack.pop() {
			if x.props().get("role").and_then(Value::as_str) == Some(role) {
				out.push(x);
			}
			stack.extend(x.child_nodes());
		}
		out
	}

	/// Prop `key` of `n` as a string.
	fn s<'a>(n: &'a Node<Msg>, key: &str) -> Option<&'a str> {
		n.props().get(key).and_then(Value::as_str)
	}

	/// One rendered head: (case, key, role, title, target, meta, frame, body
	/// roles that must appear).
	struct Case {
		name:    &'static str,
		updates: Vec<Value>,
		key:     &'static str,
		role:    &'static str,
		title:   &'static str,
		target:  Option<&'static str>,
		meta:    Option<Value>,
		frame:   &'static str,
		roles:   &'static [&'static str],
		kinds:   &'static [&'static str],
	}

	#[test]
	fn agent_shapes_render_like_omp() {
		let cases = [
			Case {
				name:    "claude ask pending (8.11)",
				updates: vec![
					json!({"_meta":{"claudeCode":{"toolName":"AskUserQuestion"}},"toolCallId":"toolu_11Q","sessionUpdate":"tool_call","name":"AskUserQuestion",
						"rawInput":{"questions":[{"question":"Which database should we use?","header":"Database","multiSelect":false,"options":[{"label":"Postgres","description":"Managed, relational"},{"label":"SQLite","description":"Embedded"}]}]},
						"status":"pending","title":"Which database should we use?","kind":"other",
						"content":[{"type":"content","content":{"type":"text","text":"Which database should we use?"}}]}),
				],
				key:     "toolu_11Q",
				role:    "omp.tool.ask",
				title:   "Ask",
				target:  Some("Which database should we use?"),
				meta:    None,
				frame:   "inline",
				roles:   &[],
				kinds:   &["text"],
			},
			Case {
				name:    "claude ask answered (8.11)",
				updates: vec![
					json!({"_meta":{"claudeCode":{"toolName":"AskUserQuestion"}},"toolCallId":"toolu_11Q","sessionUpdate":"tool_call","name":"AskUserQuestion",
						"rawInput":{"questions":[{"question":"Which database should we use?","header":"Database","multiSelect":false,"options":[{"label":"Postgres","description":"Managed, relational"},{"label":"SQLite","description":"Embedded"}]}]},
						"status":"pending","title":"Which database should we use?","kind":"other",
						"content":[{"type":"content","content":{"type":"text","text":"Which database should we use?"}}]}),
					json!({"_meta":{"claudeCode":{"toolName":"AskUserQuestion"}},"toolCallId":"toolu_11Q","sessionUpdate":"tool_call_update","status":"completed",
						"rawOutput":"User has answered your questions: \"Which database should we use?\"=\"Postgres\".",
						"content":[{"type":"content","content":{"type":"text","text":"User has answered your questions: …"}}]}),
				],
				key:     "toolu_11Q",
				role:    "omp.tool.ask",
				title:   "Ask",
				target:  Some("Which database should we use?"),
				meta:    None,
				frame:   "card",
				roles:   &["omp.tool.answer", "omp.tool.answer.off"],
				kinds:   &["md", "row", "icon"],
			},
			Case {
				name:    "claude exit plan mode approved (8.10)",
				updates: vec![
					json!({"_meta":{"claudeCode":{"toolName":"ExitPlanMode"}},"toolCallId":"toolu_10X","sessionUpdate":"tool_call","name":"ExitPlanMode",
						"rawInput":{"plan":"## Plan\n1. Add retry\n2. Test"},"status":"pending","title":"Approve Plan","kind":"switch_mode",
						"content":[{"type":"content","content":{"type":"text","text":"## Plan\n1. Add retry\n2. Test"}}]}),
					json!({"_meta":{"claudeCode":{"toolName":"ExitPlanMode"}},"toolCallId":"toolu_10X","sessionUpdate":"tool_call_update",
						"status":"completed","title":"Exited Plan Mode","rawOutput":"User has approved your plan. You can now start coding."}),
				],
				key:     "toolu_10X",
				role:    "omp.tool.plan_mode",
				title:   "Plan",
				target:  Some("Ready to code?"),
				meta:    None,
				frame:   "card",
				roles:   &["omp.tool.answer", "omp.tool.answer.off"],
				kinds:   &["md", "row"],
			},
			Case {
				name:    "claude enter plan mode (8.15)",
				updates: vec![
					json!({"_meta":{"claudeCode":{"toolName":"EnterPlanMode"}},"toolCallId":"toolu_15P","sessionUpdate":"tool_call","name":"EnterPlanMode",
						"rawInput":{},"status":"pending","title":"EnterPlanMode","kind":"other","content":[]}),
					json!({"_meta":{"claudeCode":{"toolName":"EnterPlanMode"}},"toolCallId":"toolu_15P","sessionUpdate":"tool_call_update","status":"completed",
						"rawOutput":"Entered plan mode. You should now focus on exploring…"}),
					json!({"sessionUpdate":"current_mode_update","currentModeId":"plan"}),
				],
				key:     "toolu_15P",
				role:    "omp.tool.plan_mode",
				title:   "Plan",
				target:  Some("enter plan mode"),
				meta:    None,
				frame:   "inline",
				roles:   &[],
				kinds:   &[],
			},
			Case {
				name:    "claude skill (8.14)",
				updates: vec![
					json!({"_meta":{"claudeCode":{"toolName":"Skill"}},"toolCallId":"toolu_14K","sessionUpdate":"tool_call","name":"Skill",
						"rawInput":{"skill":"review","args":"src/"},"status":"pending","title":"Load skill: review","kind":"other","content":[]}),
					json!({"_meta":{"claudeCode":{"toolName":"Skill"}},"toolCallId":"toolu_14K","sessionUpdate":"tool_call_update","status":"completed",
						"rawOutput":"Launching skill: review"}),
				],
				key:     "toolu_14K",
				role:    "omp.tool.skill",
				title:   "Skill",
				target:  Some("review"),
				meta:    Some(json!(["src/"])),
				frame:   "inline",
				roles:   &[],
				kinds:   &[],
			},
			Case {
				name:    "claude compaction (8.19)",
				updates: vec![
					json!({"sessionUpdate":"tool_call","toolCallId":"uuid-c1","title":"Compact conversation","kind":"think","status":"in_progress","_meta":{"claudeCode":{"toolName":"compact"}}}),
					json!({"sessionUpdate":"tool_call_update","toolCallId":"uuid-c1","status":"completed",
						"rawOutput":{"trigger":"manual","preTokens":180000,"postTokens":12000,"durationMs":9000},"_meta":{"claudeCode":{"toolName":"compact"}}}),
				],
				key:     "uuid-c1",
				role:    "omp.tool.compaction",
				title:   "Compacted",
				target:  Some("manual"),
				meta:    Some(json!(["180K → 12K tokens", "9.0s"])),
				frame:   "inline",
				roles:   &[],
				kinds:   &[],
			},
			Case {
				name:    "codex compaction (13.11)",
				updates: vec![
					json!({"sessionUpdate":"tool_call","toolCallId":"item_0010","title":"Compact conversation","kind":"think","status":"in_progress"}),
					json!({"sessionUpdate":"tool_call_update","toolCallId":"item_0010","title":"Compact conversation","status":"completed"}),
				],
				key:     "item_0010",
				role:    "omp.tool.compaction",
				title:   "Compacted",
				target:  None,
				meta:    None,
				frame:   "inline",
				roles:   &[],
				kinds:   &[],
			},
			Case {
				name:    "codex guardian review (13.12)",
				updates: vec![
					json!({"sessionUpdate":"tool_call","toolCallId":"guardian_assessment:rev_01","kind":"think","title":"Guardian Review","status":"in_progress",
						"rawInput":{"reviewId":"rev_01","action":{"type":"command","command":"curl x","source":"agent"}},"readableInput":"Action: agent curl x",
						"content":[{"type":"content","content":{"type":"text","text":"Status: In progress\nAction: agent curl x"}}]}),
					json!({"sessionUpdate":"tool_call_update","toolCallId":"guardian_assessment:rev_01","status":"completed",
						"rawOutput":{"reviewId":"rev_01","review":{"status":"approved","riskLevel":"low","rationale":"ok"}},
						"content":[{"type":"content","content":{"type":"text","text":"Status: Approved\nAction: agent curl x\nRisk: low\nRationale: ok"}}]}),
				],
				key:     "guardian_assessment:rev_01",
				role:    "omp.tool.review",
				title:   "Review",
				target:  Some("curl x"),
				meta:    None,
				frame:   "card",
				roles:   &[],
				kinds:   &["md"],
			},
		];
		for case in cases {
			let mut t = live();
			apply(&mut t, &case.updates);
			let nodes = render(&t);
			let n = tool(&nodes, case.key);
			let name = case.name;
			assert_eq!(s(n, "role"), Some(case.role), "{name}: role");
			assert_eq!(s(n, "title"), Some(case.title), "{name}: title");
			assert_eq!(s(n, "target"), case.target, "{name}: target");
			assert_eq!(n.props().get("meta"), case.meta.as_ref(), "{name}: meta");
			assert_eq!(s(n, "frame"), Some(case.frame), "{name}: frame");
			for role in case.roles {
				assert!(!with_role(n, role).is_empty(), "{name}: no {role}");
			}
			for kind in case.kinds {
				assert!(!all(n, kind).is_empty(), "{name}: no {kind}");
			}
			if case.kinds.is_empty() {
				assert!(n.child_nodes().is_empty(), "{name}: unexpected body");
			}
		}
	}

	#[test]
	fn ask_and_review_details() {
		// The answered question: Postgres checked, SQLite muted.
		let mut t = live();
		apply(&mut t, &[
			json!({"_meta":{"claudeCode":{"toolName":"AskUserQuestion"}},"toolCallId":"toolu_11Q","sessionUpdate":"tool_call","name":"AskUserQuestion",
				"rawInput":{"questions":[{"question":"Which database should we use?","header":"Database","multiSelect":false,"options":[{"label":"Postgres","description":"Managed, relational"},{"label":"SQLite","description":"Embedded"}]}]},
				"status":"pending","title":"Which database should we use?","kind":"other"}),
			json!({"_meta":{"claudeCode":{"toolName":"AskUserQuestion"}},"toolCallId":"toolu_11Q","sessionUpdate":"tool_call_update","status":"completed",
				"rawOutput":"User has answered your questions: \"Which database should we use?\"=\"Postgres\"."}),
		]);
		let nodes = render(&t);
		let n = tool(&nodes, "toolu_11Q");
		let chosen = with_role(n, "omp.tool.answer");
		assert_eq!(chosen.len(), 1);
		let label = all(chosen[0], "text");
		assert!(format!("{:?}", label[0].props()).contains("Postgres"));
		let off = with_role(n, "omp.tool.answer.off");
		assert!(format!("{:?}", all(off[0], "text")[0].props()).contains("SQLite"));

		// Structured answers to two questions: one section each, a custom answer
		// quoted.
		let mut t = live();
		apply(&mut t, &[
			json!({"_meta":{"claudeCode":{"toolName":"AskUserQuestion"}},"toolCallId":"toolu_11R","sessionUpdate":"tool_call","name":"AskUserQuestion",
				"rawInput":{"questions":[
					{"question":"Which database?","header":"DB","multiSelect":false,"options":[{"label":"Postgres","description":""},{"label":"SQLite","description":""}]},
					{"question":"Which features?","header":"Features","multiSelect":true,"options":[{"label":"Auth","description":""},{"label":"Billing","description":""}]}]},
				"status":"pending","title":"Asking for your input","kind":"other"}),
			json!({"_meta":{"claudeCode":{"toolName":"AskUserQuestion","toolResponse":{"questions":[],"answers":{"Which database?":"MySQL","Which features?":"Auth, Billing"}}}},
				"toolCallId":"toolu_11R","sessionUpdate":"tool_call_update","status":"completed"}),
		]);
		let nodes = render(&t);
		let n = tool(&nodes, "toolu_11R");
		assert_eq!(n.props()["meta"], json!(["2 questions"]));
		assert_eq!(all(n, "section").len(), 2);
		assert_eq!(with_role(n, "omp.tool.answer").len(), 3);
		assert!(format!("{:?}", with_role(n, "omp.tool.answer")).contains("\u{201c}MySQL\u{201d}"));

		// The guardian's verdict and risk as badges.
		let mut t = live();
		apply(&mut t, &[
			json!({"sessionUpdate":"tool_call","toolCallId":"guardian_assessment:rev_01","kind":"think","title":"Guardian Review","status":"in_progress",
				"rawInput":{"reviewId":"rev_01","action":{"type":"command","command":"curl x","source":"agent"}}}),
			json!({"sessionUpdate":"tool_call_update","toolCallId":"guardian_assessment:rev_01","status":"completed",
				"rawOutput":{"reviewId":"rev_01","review":{"status":"approved","riskLevel":"low","rationale":"ok"}}}),
		]);
		let nodes = render(&t);
		let n = tool(&nodes, "guardian_assessment:rev_01");
		assert_eq!(
			n.props()["badges"],
			json!([{"text":"approved","tone":"success"},{"text":"low risk"}])
		);
		assert_eq!(s(n, "targetKind"), Some("command"));
	}

	#[test]
	fn claude_agent_nests_its_calls_and_report() {
		let call = json!({"_meta":{"claudeCode":{"toolName":"Agent"}},"toolCallId":"toolu_09A","sessionUpdate":"tool_call","name":"Agent",
			"rawInput":{"description":"Find auth bug","prompt":"Locate the token refresh bug…","subagent_type":"Explore"},
			"status":"pending","title":"Find auth bug","kind":"think",
			"content":[{"type":"content","content":{"type":"text","text":"Locate the token refresh bug…"}}]});
		let beat = json!({"_meta":{"claudeCode":{"toolName":"Agent","toolResponse":{"elapsedTimeSeconds":14.2,"subagentType":"Explore"}}},
			"toolCallId":"toolu_09A","sessionUpdate":"tool_call_update","status":"in_progress"});
		let child = json!({"_meta":{"claudeCode":{"toolName":"Read","parentToolUseId":"toolu_09A"}},"toolCallId":"toolu_09C","sessionUpdate":"tool_call",
			"name":"Read","rawInput":{"file_path":"/work/app/src/auth.ts"},"status":"pending",
			"title":"Read src/auth.ts","kind":"read","content":[],"locations":[{"path":"/work/app/src/auth.ts","line":1}]});
		let chunk = json!({"_meta":{"claudeCode":{"parentToolUseId":"toolu_09A"}},"sessionUpdate":"agent_message_chunk",
			"content":{"type":"text","text":"The refresh path drops the lock…"}});
		let done = json!({"_meta":{"claudeCode":{"toolName":"Agent"}},"toolCallId":"toolu_09A","sessionUpdate":"tool_call_update","status":"completed",
			"rawOutput":"Found it in src/auth.ts:42\n\nagentId: a1b2c3 (use SendMessage with to: 'a1b2c3' to continue this agent)\n<usage>…</usage>",
			"content":[{"type":"content","content":{"type":"text","text":"Found it in src/auth.ts:42"}}]});

		// Running: the agent runs the read, its streamed text is the output so
		// far.
		let mut t = live();
		apply(&mut t, &[call.clone(), beat.clone(), child.clone(), chunk.clone()]);
		let nodes = render(&t);
		let n = tool(&nodes, "toolu_09A");
		assert_eq!(s(n, "role"), Some("omp.tool.task"));
		assert_eq!(s(n, "title"), Some("Task"));
		assert_eq!(s(n, "target"), Some("Find auth bug"));
		assert_eq!(n.props()["preview"], "none");
		let a = agents(n);
		assert_eq!(a.len(), 1);
		assert_eq!(s(a[0], "name"), Some("Explore"));
		assert_eq!(s(a[0], "status"), Some("running"));
		assert_eq!(s(a[0], "task"), Some("Find auth bug"));
		assert_eq!(a[0].props()["tool"]["name"], "read");
		assert_eq!(a[0].props()["tool"]["intent"], "Read src/auth.ts");
		let nested = tool(a[0].child_nodes(), "toolu_09C");
		assert_eq!(s(nested, "role"), Some("omp.tool.read"));
		let out = with_role(a[0], "omp.task.output");
		assert_eq!(s(out[0], "text"), Some("The refresh path drops the lock…"));
		assert_eq!(out[0].props()["stream"], true);
		assert_eq!(with_role(a[0], "omp.task.assignment").len(), 1);

		// Settled: the report without trailers, the child still nested.
		let mut t = live();
		apply(&mut t, &[call, beat, child, chunk, done]);
		let nodes = render(&t);
		let n = tool(&nodes, "toolu_09A");
		assert_eq!(n.props()["meta"], json!(["1 tool"]));
		let a = agents(n);
		assert_eq!(s(a[0], "status"), Some("done"));
		assert!(a[0].props().get("tool").is_none());
		assert_eq!(a[0].props()["stats"]["tools"], 1);
		tool(a[0].child_nodes(), "toolu_09C");
		let out = with_role(a[0], "omp.task.output");
		assert_eq!(s(out[0], "text"), Some("Found it in src/auth.ts:42"));
		assert_eq!(a[0].props()["collapsible"], true);
		assert_eq!(a[0].props()["collapsed"], true);
	}

	#[test]
	fn claude_agent_structured_stats() {
		let mut t = live();
		apply(&mut t, &[
			json!({"_meta":{"claudeCode":{"toolName":"Task"}},"toolCallId":"toolu_T","sessionUpdate":"tool_call","name":"Task",
				"rawInput":{"description":"Audit","prompt":"Audit it","subagent_type":"general-purpose","model":"sonnet","run_in_background":true},
				"status":"pending","title":"Audit","kind":"think"}),
			json!({"_meta":{"claudeCode":{"toolName":"Task","toolResponse":{"status":"completed","agentId":"x","content":[{"type":"text","text":"All good"}],
				"totalToolUseCount":7,"totalDurationMs":14000,"totalTokens":12345,"usage":{}}}},
				"toolCallId":"toolu_T","sessionUpdate":"tool_call_update","status":"completed","rawOutput":"All good\nagentId: x"}),
		]);
		let nodes = render(&t);
		let n = tool(&nodes, "toolu_T");
		assert_eq!(n.props()["meta"], json!(["7 tools", "12K tokens", "14s"]));
		let a = agents(n);
		assert_eq!(s(a[0], "model"), Some("sonnet"));
		assert_eq!(a[0].props()["stats"], json!({"tools":7,"tokens":12345,"took":14000}));
		assert_eq!(a[0].props()["badges"], json!([{"text":"background"}]));
		assert_eq!(s(with_role(a[0], "omp.task.output")[0], "text"), Some("All good"));
	}

	#[test]
	fn a_native_subagent_draws_as_an_agent_card() {
		use stencil_acp::ext::{Subagent, SubagentState};

		let mut t = live();
		t.subagent(
			None,
			Subagent::Spawned {
				id:     "thr-C1".into(),
				name:   "Auditor".into(),
				task:   "Audit the parser".into(),
				prompt: None,
			},
			1_100,
		);
		let read = json!({"sessionUpdate":"tool_call","toolCallId":"item_c1","kind":"read","title":"Read file 'src/parser.rs'","status":"in_progress",
			"locations":[{"path":format!("{CWD}/src/parser.rs")}]});
		let update = serde_json::from_value(read).expect("update");
		assert!(t.apply_thread("thr-C1", update, 1_200, &mut |_, _| None));
		let nodes = render(&t);
		let n = tool(&nodes, "thr-C1");
		assert_eq!(s(n, "role"), Some("omp.tool.task"));
		assert_eq!(s(n, "target"), Some("Auditor"));
		let a = agents(n);
		assert_eq!(a.len(), 1);
		assert_eq!(
			(s(a[0], "name"), s(a[0], "task")),
			(Some("Auditor"), None),
			"the row doesn't repeat the assignment"
		);
		assert_eq!(s(a[0], "status"), Some("running"));
		assert_eq!(s(with_role(a[0], "omp.task.assignment")[0], "text"), Some("Audit the parser"));
		tool(a[0].child_nodes(), "item_c1");

		t.subagent(
			None,
			Subagent::State { id: "thr-C1".into(), state: SubagentState::Disconnected },
			1_500,
		);
		let nodes = render(&t);
		let n = tool(&nodes, "thr-C1");
		assert_eq!((s(n, "status"), s(n, "note")), (Some("done"), Some("disconnected")));
		assert_eq!(s(agents(n)[0], "status"), Some("done"));
	}

	#[test]
	fn antigravity_messages_and_stops_name_the_subagent() {
		const CHILD: &str = "01c47052-81cc-4bdc-ba2d-fc48a1e0a269";
		let mut t = live();
		// agy 1.6.1's calls, as sent.
		apply(&mut t, &[
			json!({"sessionUpdate":"tool_call","toolCallId":"call_IS","name":"invoke_subagent",
			"title":"Run invoke_subagent","kind":"other","status":"completed",
			"rawInput":{"Prompt":"Echo what I send you.","Role":"Echoer","TypeName":"self"}}),
		]);
		assert!(t.agy_launch("call_IS").is_some());
		t.observe(
			"parent",
			crate::agy::Update {
				call:    "call_IS".into(),
				session: CHILD.into(),
				status:  crate::model::ToolStatus::Running,
				steps:   Vec::new(),
			},
			1_100,
		);
		let call = |id: &str, name: &str, input: Value| {
			json!({"sessionUpdate":"tool_call","toolCallId":id,"name":name,"title":format!("Run {name}"),
				"kind":"other","status":"completed","rawInput":input})
		};
		apply(&mut t, &[
			call("call_SM", "send_message", json!({"Message":"ping-42","Recipient":CHILD})),
			call(
				"call_SU",
				"send_message",
				json!({"Message":"hi","Recipient":"9e83ed5e-6e76-4dad-bbad-d4ad32516ca1"}),
			),
			call("call_KL", "manage_subagents", json!({"Action":"kill","ConversationIds":[CHILD]})),
			call(
				"call_K2",
				"manage_subagents",
				json!({"Action":"kill","ConversationIds":[CHILD, "9e83ed5e-6e76-4dad-bbad-d4ad32516ca1"]}),
			),
			call("call_KA", "manage_subagents", json!({"Action":"kill_all"})),
			call("call_LS", "manage_subagents", json!({"Action":"list"})),
			json!({"sessionUpdate":"tool_call","toolCallId":"call_LJ","name":"manage_subagents",
				"title":"Run manage_subagents","kind":"other","status":"completed","rawInput":{"Action":"list"},
				"rawOutput":{"subagents":[{"conversationId":CHILD,"status":"running"}]}}),
		]);
		let nodes = render(&t);
		let head = |id: &str| {
			let n = tool(&nodes, id);
			assert_eq!(s(n, "role"), Some("omp.tool.agent_control"), "{id}");
			(s(n, "title"), s(n, "target"), all(n, "md").len())
		};
		assert_eq!(head("call_SM"), (Some("Send message"), Some("Echoer"), 1));
		// A conversation the tray doesn't know: agy's short id.
		assert_eq!(head("call_SU"), (Some("Send message"), Some("9e83ed5e"), 1));
		assert_eq!(head("call_KL"), (Some("Stop agent"), Some("Echoer"), 0));
		assert_eq!(head("call_K2"), (Some("Stop agents"), Some("Echoer, 9e83ed5e"), 0));
		assert_eq!(head("call_KA"), (Some("Stop all agents"), None, 0));
		assert_eq!(head("call_LS"), (Some("List agents"), None, 0));
		// A structured result stays a JSON tree.
		assert_eq!(head("call_LJ"), (Some("List agents"), None, 0));
		assert_eq!(all(tool(&nodes, "call_LJ"), "json").len(), 1);
	}

	#[test]
	fn antigravity_subagent_calls_awaiting_approval_stay_out_of_the_main_chat() {
		const CHILD: &str = "3b3f949c-742c-4ba1-92fc-0f589485e94a";
		const UNKNOWN: &str = "f8c1212e-8784-402f-8c84-e108523b26f3";
		// agy 1.6.3 sends a subagent's call on the main session once it needs
		// approval, under the subagent's conversation id.
		let command = |child: &str, update: &str, status: &str| {
			json!({"sessionUpdate":update,"toolCallId":format!("{child}:call_RC"),"name":"run_command",
				"title":"echo sub-ok; exit 3","kind":"execute","status":status,
				"rawInput":{"CommandLine":"echo sub-ok; exit 3","WaitMsBeforeAsync":5000,
					"toolSummary":"Run echo and exit 3"}})
		};
		let rows = |t: &Transcript| -> Vec<String> {
			render(t)
				.iter()
				.flat_map(|n| all(n, "tool"))
				.filter_map(|n| s(n, "key").map(str::to_owned))
				.collect()
		};
		let mut t = live();
		apply(&mut t, &[
			json!({"sessionUpdate":"tool_call","toolCallId":"call_IS","name":"invoke_subagent",
				"title":"Run invoke_subagent","kind":"other","status":"completed",
				"rawInput":{"Prompt":"Run it.","Role":"Exit checker","TypeName":"self"}}),
		]);
		assert!(t.agy_launch("call_IS").is_some());
		t.observe(
			"parent",
			crate::agy::Update {
				call:    "call_IS".into(),
				session: CHILD.into(),
				status:  crate::model::ToolStatus::Running,
				steps:   Vec::new(),
			},
			1_100,
		);
		let launch = rows(&t);
		apply(&mut t, &[command(CHILD, "tool_call", "pending")]);
		assert_eq!(rows(&t), launch);
		let nodes = render(&t);
		assert_eq!(agents(tool(&nodes, "call_IS"))[0].props()["tool"]["name"], "bash");
		apply(&mut t, &[
			command(CHILD, "tool_call_update", "in_progress"),
			command(CHILD, "tool_call_update", "completed"),
		]);
		assert_eq!(rows(&t), launch);
		// A conversation the tray doesn't know has no card to go under.
		apply(&mut t, &[command(UNKNOWN, "tool_call", "pending")]);
		assert_eq!(rows(&t).len(), launch.len() + 1);
	}

	#[test]
	fn antigravity_rows_drawn_before_the_tray_finds_a_subagent_take_its_name() {
		const CHILD: &str = "01c47052-81cc-4bdc-ba2d-fc48a1e0a269";
		let call = |id: &str, name: &str, input: Value| {
			json!({"sessionUpdate":"tool_call","toolCallId":id,"name":name,"title":format!("Run {name}"),
				"kind":"other","status":"completed","rawInput":input})
		};
		let mut t = live();
		apply(&mut t, &[call(
			"call_IS",
			"invoke_subagent",
			json!({"Prompt":"Echo what I send you.","Role":"Echoer","TypeName":"self"}),
		)]);
		assert!(t.agy_launch("call_IS").is_some());
		apply(&mut t, &[call(
			"call_SM",
			"send_message",
			json!({"Message":"ping-42","Recipient":CHILD}),
		)]);
		end(&mut t);
		// The subagent outlives its turn; the next one stops it.
		t.submit("stop it", 0, 5_100);
		apply(&mut t, &[call(
			"call_KL",
			"manage_subagents",
			json!({"Action":"kill","ConversationIds":[CHILD]}),
		)]);
		let mut main = Main::new();
		let targets = |nodes: &[Node<Msg>]| {
			["call_SM", "call_KL"].map(|id| s(tool(nodes, id), "target").map(str::to_owned))
		};
		let short = Some("01c47052".to_owned());
		assert_eq!(targets(&render_in(&mut main, &t)), [short.clone(), short]);
		// Found, and still running: the launch card doesn't change.
		t.observe(
			"parent",
			crate::agy::Update {
				call:    "call_IS".into(),
				session: CHILD.into(),
				status:  crate::model::ToolStatus::Running,
				steps:   Vec::new(),
			},
			5_200,
		);
		let named = Some("Echoer".to_owned());
		assert_eq!(targets(&render_in(&mut main, &t)), [named.clone(), named]);
	}

	/// The transcript of an agy subagent whose log holds `records`, as its
	/// card opens it.
	fn agy_child(records: &[Value]) -> Node<Msg> {
		let mut t = live();
		apply(&mut t, &[
			json!({"sessionUpdate":"tool_call","toolCallId":"call_IS","name":"invoke_subagent",
			"title":"Run invoke_subagent","kind":"other","status":"completed",
			"rawInput":{"Prompt":"Check it.","Role":"Exit checker","TypeName":"self"}}),
		]);
		assert!(t.agy_launch("call_IS").is_some());
		let steps = records
			.iter()
			.map(|record| serde_json::from_value(record.clone()).expect("log record"))
			.collect();
		let update = crate::agy::Update {
			call: "call_IS".into(),
			session: "child".into(),
			status: crate::model::ToolStatus::Running,
			steps,
		};
		t.observe("parent", update, 1_100);
		let lookup = |_: &str| None;
		let cx = crate::view::Context {
			cwd:      std::path::Path::new(CWD),
			now:      1_100,
			terminal: &lookup,
			name:     "Antigravity",
			version:  "",
			logo:     None,
		};
		let child = t.observed().next().expect("the subagent");
		Main::child(child).child_nodes(child, &cx)
	}

	#[test]
	fn antigravity_subagent_commands_read_like_the_main_chats() {
		// agy 1.6.3's result of one command, sent over ACP and logged.
		const RESULT: &str = "Command exited with code 3.\n\nThere were sandbox errors that may or \
		                      may not be related to the failure. If you think the failure is \
		                      because of running in the sandbox, you can run the command again with \
		                      `BypassSandbox` set to true to request explicit user \
		                      permission.\n\nCommand output:\nsub-ok\r\n";
		let input = json!({"CommandLine":"echo sub-ok; exit 3","WaitMsBeforeAsync":5000,
			"toolSummary":"Run echo and exit 3"});
		let mut t = live();
		apply(&mut t, &[
			json!({"sessionUpdate":"tool_call","toolCallId":"call_RC","name":"run_command",
				"title":"echo sub-ok; exit 3","kind":"execute","status":"in_progress","rawInput":input}),
			json!({"sessionUpdate":"tool_call_update","toolCallId":"call_RC","name":"run_command",
				"title":"echo sub-ok; exit 3","kind":"execute","status":"completed","rawInput":input,
				"rawOutput":{"output":RESULT,"exit_code":3}}),
		]);
		let main = render(&t);
		let child = agy_child(&[
			json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE",
				"created_at":"2026-12-23T22:23:08Z","tool_calls":[{"name":"run_command","args":{
					"CommandLine":"\"echo sub-ok; exit 3\"","WaitMsBeforeAsync":"5000",
					"toolSummary":"\"Run echo and exit 3\""}}]}),
			json!({"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","exit_code":3,
				"created_at":"2026-12-23T22:23:09Z","content":format!("Created At: \
				2026-12-23T15:23:09-07:00\nCompleted At: 2026-12-23T15:23:16-07:00\n{RESULT}")}),
		]);
		let facts = |n: &Node<Msg>| {
			let state = with_role(n, "omp.run.state")[0];
			(
				["status", "exit", "command", "target"].map(|key| n.props().get(key).cloned()),
				s(all(n, "ansi")[0], "text").map(str::to_owned),
				state.props()["spans"][0]["t"].clone(),
			)
		};
		let logged = tool(child.child_nodes(), "agy:2");
		assert_eq!(facts(logged), facts(tool(&main, "call_RC")));
		assert_eq!(s(all(logged, "ansi")[0], "text"), Some("sub-ok"));
		assert_eq!(
			(logged.props()["exit"].as_i64(), logged.props()["took"].as_i64()),
			(Some(3), Some(7_000))
		);
	}

	#[test]
	fn antigravity_subagent_background_commands_show_their_log_then_their_result() {
		let task = "child/task-2";
		let launch = json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE",
			"created_at":"2026-12-21T08:05:15Z","tool_calls":[{"name":"run_command","args":{
				"CommandLine":"\"cargo test\"","WaitMsBeforeAsync":"500"}}]});
		let running = json!({"step_index":2,"type":"GENERIC","status":"RUNNING",
			"created_at":"2026-12-21T08:05:16Z","content":format!("Created At: \
			2026-12-21T00:05:16-08:00\nTool is running as a background task with task id: {task}\n\
			Task Description: cargo test\nTask logs are available at: file:///tmp/task-2.log\n\
			Log output:\ncompiling\r\n\nYOU MUST TAKE ONE OF THE FOLLOWING TWO ACTIONS: A) either \
			proceed to other relevant work (if any) or, B) simply update the user")});
		let ended = |outcome: &str, result: &str| {
			json!({"step_index":5,"type":"SYSTEM_MESSAGE","status":"DONE",
				"created_at":"2026-12-21T08:05:50Z","content":format!("<SYSTEM_MESSAGE>\n[Message] \
				timestamp=2026-12-21T08:05:46Z sender={task} priority=MESSAGE_PRIORITY_HIGH \
				content=Task id \"{task}\" {outcome} with result:\n{result}\n\
				Log: file:///tmp/task-2.log\n</SYSTEM_MESSAGE>")})
		};
		let card = |records: &[Value]| {
			let root = agy_child(records);
			let n = tool(root.child_nodes(), "agy:2");
			let output = all(n, "ansi")
				.first()
				.and_then(|a| s(a, "text"))
				.map(str::to_owned);
			(
				s(n, "status").map(str::to_owned),
				output,
				n.props().get("exit").cloned(),
				n.props().get("took").cloned(),
			)
		};
		let text = |s: &str| Some(s.to_owned());
		assert_eq!(
			card(&[launch.clone(), running.clone()]),
			(text("running"), text("compiling"), None, None)
		);
		let done =
			ended("finished", "Duration: 19s\nCommand exited with code 0.\n\nCommand output:\nok\r\n");
		assert_eq!(
			card(&[launch.clone(), running.clone(), done]),
			(text("done"), text("ok"), None, Some(json!(19_000)))
		);
		let failed = ended(
			"finished",
			"Duration: 1m5s\nCommand exited with code 101.\n\nCommand output:\nfailed\r\n",
		);
		assert_eq!(
			card(&[launch.clone(), running.clone(), failed]),
			(text("error"), text("failed"), Some(json!(101)), Some(json!(65_000)))
		);
		// agy gives a cancelled task no duration: until it told the child.
		let cancelled = ended("was canceled", "Tool execution was canceled");
		assert_eq!(
			card(&[launch, running, cancelled]),
			(text("cancelled"), text("Tool execution was canceled"), None, Some(json!(30_000)))
		);
	}

	#[test]
	fn antigravity_subagent_failures_say_their_error_once() {
		let root = agy_child(&[
			json!({"step_index":18,"type":"PLANNER_RESPONSE","status":"DONE",
				"created_at":"2026-12-21T02:49:34Z","tool_calls":[
					{"name":"read_file","args":{"Path":"\"/work/app/gone.rs\""}},
					{"name":"run_command","args":{"CommandLine":"\"sleep 25\""}}]}),
			json!({"step_index":19,"type":"GENERIC","status":"ERROR","error":"file does not exist",
				"created_at":"2026-12-21T02:49:35Z","content":"Created At: 2026-12-20T18:49:35-08:00\n\
				Completed At: 2026-12-20T18:49:49-08:00\nEncountered error in step execution: file does \
				not exist"}),
			json!({"step_index":20,"type":"GENERIC","status":"CANCELED",
				"created_at":"2026-12-21T02:49:50Z","content":"Created At: 2026-12-20T18:49:50-08:00\n\
				Completed At: 2026-12-20T18:50:08-08:00\nStep was canceled"}),
		]);
		let read = tool(root.child_nodes(), "agy:19");
		assert_eq!((s(read, "status"), read.props()["took"].as_i64()), (Some("error"), Some(14_000)));
		assert_eq!(
			read.props()["meta"][0][0]["t"],
			"— Encountered error in step execution: file does not exist"
		);
		assert!(read.child_nodes().is_empty(), "the head says it all");
		assert_eq!(s(tool(root.child_nodes(), "agy:20"), "status"), Some("cancelled"));
	}

	#[test]
	fn codex_collab_agent_owns_its_thread() {
		let mut t: Transcript = live();
		apply(&mut t, &[
			json!({"sessionUpdate":"tool_call","toolCallId":"item_0009","kind":"other","title":"spawnAgent","status":"in_progress",
			"rawInput":{"prompt":"Audit the parser","senderThreadId":"thr_01","receiverThreadIds":["thr_02"],"agentsStates":{"thr_02":{"status":"pendingInit"}},
			"model":"gpt-5","reasoningEffort":"medium","status":"inProgress"}}),
		]);
		for (now, update) in [
			json!({"sessionUpdate":"tool_call","toolCallId":"item_0100","kind":"read","title":"Read file 'src/parser.rs'","status":"in_progress",
				"locations":[{"path":format!("{CWD}/src/parser.rs")}]}),
			json!({"sessionUpdate":"agent_message_chunk","messageId":"m1","content":{"type":"text","text":"Parser looks fine."}}),
		]
		.into_iter()
		.enumerate()
		{
			let update = serde_json::from_value(update).expect("update");
			assert!(t.apply_thread("thr_02", update, 1_200 + now as u64 * 100, &mut |_, _| None));
		}
		let nodes = render(&t);
		let n = tool(&nodes, "item_0009");
		assert_eq!(s(n, "role"), Some("omp.tool.task"));
		assert_eq!(s(n, "title"), Some("Task"));
		assert_eq!(s(n, "target"), Some("Audit the parser"));
		let a = agents(n);
		assert_eq!(a.len(), 1);
		assert_eq!((s(a[0], "name"), s(a[0], "task")), (Some("thr_02"), None));
		assert_eq!(s(with_role(a[0], "omp.task.assignment")[0], "text"), Some("Audit the parser"));
		assert_eq!(s(a[0], "status"), Some("pending"));
		assert_eq!(s(a[0], "model"), Some("gpt-5"));
		assert_eq!(s(a[0], "thinking"), Some("thinkingMedium"));
		assert_eq!(a[0].props()["tool"]["name"], "read");
		tool(a[0].child_nodes(), "item_0100");

		apply(&mut t, &[
			json!({"sessionUpdate":"tool_call_update","toolCallId":"item_0009","title":"spawnAgent","status":"completed",
			"rawInput":{"prompt":"Audit the parser","senderThreadId":"thr_01","receiverThreadIds":["thr_02"],"agentsStates":{"thr_02":{"status":"completed"}},
			"model":"gpt-5","reasoningEffort":"medium","status":"completed"}}),
		]);
		let nodes = render(&t);
		let n = tool(&nodes, "item_0009");
		let a = agents(n);
		assert_eq!(s(a[0], "status"), Some("done"));
		assert_eq!(s(with_role(a[0], "omp.task.output")[0], "text"), Some("Parser looks fine."));
		assert_eq!(with_role(a[0], "omp.task.assignment").len(), 1);
	}
}
