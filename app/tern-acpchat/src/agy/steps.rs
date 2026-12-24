//! The visible part of an Antigravity child's transcript. Project text and
//! tools directly: these are observations, not live ACP requests, resource
//! links, terminal handles or instructions to load local files. The observer
//! only takes a picture from the child's own folder.

use std::path::PathBuf;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Deserializer, de::Error};
use serde_json::{Map, Value, json};
use stencil_acp::acp;

use crate::{
	model::{Block, Entry, Tone, Tool, ToolStatus, Turn, TurnStatus},
	transcript::Transcript,
};

/// A child log record; system and hidden metadata never reach the view.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Step {
	PlannerResponse {
		step_index: u64,
		#[serde(deserialize_with = "timestamp")]
		created_at: u64,
		#[serde(default)]
		status:     String,
		content:    Option<String>,
		#[serde(default)]
		tool_calls: Vec<Call>,
	},
	Generic {
		step_index: u64,
		status:     String,
		/// The pictures it showed the model: where the log says agy copied them,
		/// until the observer leaves only those it found in the child's folder.
		#[serde(default, rename = "media", deserialize_with = "pictures")]
		pictures:   Vec<PathBuf>,
		content:    Option<String>,
		error:      Option<Value>,
		/// What a finished command exited with.
		exit_code:  Option<i64>,
	},
	ErrorMessage {
		content: Option<String>,
		error:   Option<Value>,
	},
	SystemMessage {
		content: Option<String>,
	},
	#[serde(other)]
	Ignored,
}

/// Whether a child's log shows its work finished, which its summary can't
/// say: the main agent closes (kills) most children once they report, and a
/// cancelled turn leaves its children idle, not killed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Progress {
	/// Nothing from the model since the last message to the child.
	#[default]
	Started,
	/// A reply cut off, or the results up to this step index still owed.
	Open(u64),
	/// A finished reply, or the completed results of every tool it asked for.
	Finished,
}

impl Progress {
	/// Takes in the next record of the child's log.
	pub fn see(&mut self, step: &Step) {
		match step {
			Step::PlannerResponse { step_index, status, tool_calls, .. } => {
				*self = match (status.as_str(), tool_calls.len() as u64) {
					("DONE", 0) => Self::Finished,
					("DONE", calls) => Self::Open(step_index.saturating_add(calls)),
					_ => Self::Open(u64::MAX),
				};
			},
			// A failed, refused (a refusal stops the child) or cancelled tool,
			// and a background command's result, which stays RUNNING, leave the
			// work to the next reply.
			Step::Generic { step_index, status, .. } => {
				if status != "DONE" {
					*self = Self::Open(u64::MAX);
				} else if matches!(*self, Self::Open(last) if *step_index >= last) {
					*self = Self::Finished;
				}
			},
			// A message to the child (its task, the main agent's follow-up, a
			// background command's result) starts another turn. agy never ends
			// a child's log with one.
			Step::SystemMessage { .. } => *self = Self::Started,
			Step::ErrorMessage { .. } | Step::Ignored => {},
		}
	}
}

/// A tool requested in a planner response, in result order.
#[derive(Debug, Deserialize)]
pub struct Call {
	name: String,
	#[serde(default, deserialize_with = "arguments")]
	args: Map<String, Value>,
}

/// The pictures among a result's `media`. Videos and anything unknown are
/// skipped, as an error would end the whole log.
fn pictures<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<PathBuf>, D::Error> {
	let media = Value::deserialize(d)?;
	let picture = |item: &Value| {
		let text = |key: &str| item.get(key).and_then(Value::as_str);
		let uri = text("uri")?;
		text("mime_type")?.starts_with("image/").then(|| uri.into())
	};
	Ok(media
		.as_array()
		.into_iter()
		.flatten()
		.filter_map(picture)
		.collect())
}

fn timestamp<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
	let at = String::deserialize(d)?;
	millis(&at).ok_or_else(|| D::Error::custom("not a time since 1970"))
}

/// An RFC 3339 time in epoch milliseconds.
fn millis(at: &str) -> Option<u64> {
	u64::try_from(at.parse::<Timestamp>().ok()?.as_millisecond()).ok()
}

/// A result's start and end, which agy's log writes above it (`Created At:
/// …`, then `Completed At: …` once it settled, to the second), and the text
/// agy's ACP server sends, below them.
fn timed(content: &str) -> (Option<u64>, Option<u64>, &str) {
	let mut text = content;
	let mut at = |label: &str| {
		let (line, rest) = text.split_once('\n').unwrap_or((text, ""));
		let at = millis(line.strip_prefix(label)?)?;
		text = rest;
		Some(at)
	};
	let started = at("Created At: ");
	let ended = at("Completed At: ");
	(started, ended, text)
}

/// What a command had printed when agy moved it to the background. The rest
/// of that record tells the model about the task.
fn background_log(text: &str) -> &str {
	let log = text
		.split_once("\nLog output:\n")
		.map_or("", |(_, log)| log);
	log.split("\nYOU MUST TAKE ONE OF ").next().unwrap_or(log)
}

/// Gives `tool` its result in the shape agy's ACP server sends, so its card is
/// the one the main chat draws; `error` follows unless the text quotes it.
fn set_result(tool: &mut Tool, text: &str, error: Option<String>, exit: Option<i64>) {
	if let Some(code) = exit {
		tool.raw_output = Some(json!({ "output": text, "exit_code": code }));
	}
	let error = error.filter(|error| !text.contains(error.as_str()));
	tool.content = [Some(text.to_owned()), error]
		.into_iter()
		.flatten()
		.filter(|text| !text.is_empty())
		.map(|text| acp::ContentBlock::Text(acp::TextContent::new(text)).into())
		.collect();
}

/// The argument object is JSON, but each field is itself encoded as JSON.
fn arguments<'de, D: Deserializer<'de>>(d: D) -> Result<Map<String, Value>, D::Error> {
	let mut args = Map::deserialize(d)?;
	for value in args.values_mut() {
		if let Value::String(s) = value
			&& let Ok(decoded) = serde_json::from_str(s)
		{
			*value = decoded;
		}
	}
	Ok(args)
}

fn error_text(error: Option<Value>) -> Option<String> {
	let text = match error? {
		Value::Object(mut obj) => obj.remove("message")?,
		value => value,
	};
	if let Value::String(text) = text {
		Some(text)
	} else {
		None
	}
}

/// How a background command ended.
struct TaskResult<'a> {
	/// The step index of the command.
	index:  u64,
	status: ToolStatus,
	exit:   Option<i64>,
	/// How long it ran; agy doesn't say for a cancelled one.
	took:   Option<u64>,
	/// When agy told the child.
	at:     Option<u64>,
	output: &'a str,
}

/// A background command's GENERIC record never changes from RUNNING.
/// Only its own task sender can finish it; ordinary messages stay private.
fn task_result<'a>(content: &'a str, child: &str) -> Option<TaskResult<'a>> {
	let message = content
		.lines()
		.find(|line| line.starts_with("[Message] "))?;
	let sender = message
		.split_once(" sender=")?
		.1
		.split_ascii_whitespace()
		.next()?;
	let at = message
		.split_once(" timestamp=")
		.and_then(|(_, at)| millis(at.split_ascii_whitespace().next()?));
	let index = sender
		.strip_prefix(child)?
		.strip_prefix("/task-")?
		.parse()
		.ok()?;
	let (_, body) = content.split_once(" content=Task id \"")?;
	let result = body.strip_prefix(sender)?.strip_prefix("\" ")?;
	let (outcome, output) = result.split_once(" with result:")?;
	let output = output.split("</SYSTEM_MESSAGE>").next()?.trim();
	// The last line points the model to the task's log.
	let output = match output.rsplit_once('\n') {
		Some((output, last)) if last.starts_with("Log: file://") => output,
		_ => output,
	};
	let fact = |label: &str| output.lines().find_map(|s| s.strip_prefix(label));
	let (status, exit) = match outcome {
		"was canceled" => (ToolStatus::Cancelled, None),
		"finished" => {
			let code = fact("Command exited with code ")?.trim_end_matches('.');
			let status = if code == "0" {
				ToolStatus::Done
			} else {
				ToolStatus::Error
			};
			(status, code.parse().ok())
		},
		_ => return None,
	};
	let took = fact("Duration: ")
		.and_then(|s| s.parse::<SignedDuration>().ok())
		.and_then(|d| u64::try_from(d.as_millis()).ok());
	Some(TaskResult { index, status, exit, took, at, output })
}

impl Transcript {
	/// Append one observed step to this child's read-only transcript.
	pub(crate) fn apply_step(&mut self, step: Step, parent: &str, child: &str) {
		match step {
			Step::PlannerResponse { step_index, created_at, content, tool_calls, .. } => {
				let text = content.filter(|s| !s.trim().is_empty());
				if text.is_none() && tool_calls.is_empty() {
					return;
				}
				// No submission, live turn or synthetic duration for a log
				// projection.
				let turn = if matches!(self.items().last().map(|i| &i.entry), Some(Entry::Turn(_))) {
					self.items().len() - 1
				} else {
					self.push(Entry::Turn(Box::new(Turn::new(TurnStatus::Done, created_at))))
				};
				if let Some(text) = text {
					self.agy_text(turn, text, false);
				}
				// GENERIC results occupy the next K indices, in call order.
				for (offset, Call { name, mut args }) in tool_calls.into_iter().enumerate() {
					let Some(index) = step_index.checked_add(offset as u64 + 1) else {
						break;
					};
					let mut tool = Tool::new(format!("agy:{index}"), created_at);
					let message = if name == "send_message"
						&& args.get("Recipient").and_then(Value::as_str) == Some(parent)
						&& args.get("Message").is_some_and(Value::is_string)
					{
						args.remove("Message")
					} else {
						None
					};
					tool.title.clone_from(&name);
					tool.given = Some(name);
					tool.raw_input = Some(Value::Object(args));
					tool.status = ToolStatus::Running;
					tool.resolve();
					self.place(tool, None, created_at);
					if let Some(Value::String(text)) = message {
						self.agy_text(turn, text, true);
					}
				}
			},
			Step::Generic { step_index, status, pictures, content, error, exit_code } => {
				let id = format!("agy:{step_index}");
				self.with_tool(&id, |tool| {
					tool.status = match status.as_str() {
						"DONE" => ToolStatus::Done,
						"RUNNING" => ToolStatus::Running,
						"ERROR" => ToolStatus::Error,
						"CANCELED" => ToolStatus::Cancelled,
						_ => return,
					};
					let content = content.unwrap_or_default();
					let (started, ended, text) = timed(&content);
					if let Some(started) = started {
						tool.started = started;
						tool.took = ended.map(|ended| ended.saturating_sub(started));
					}
					let text = if tool.status == ToolStatus::Running {
						background_log(text)
					} else {
						text
					};
					set_result(tool, text, error_text(error), exit_code);
				});
				self
					.pictures
					.extend(pictures.into_iter().map(|path| (id.clone(), path)));
			},
			Step::ErrorMessage { content, error } => {
				if let Some(text) = content
					.filter(|s| !s.trim().is_empty())
					.or_else(|| error_text(error))
				{
					self.notice(Tone::Error, text);
				}
			},
			Step::SystemMessage { content: Some(text) } => {
				if let Some(result) = task_result(&text, child) {
					self.with_tool(&format!("agy:{}", result.index), |tool| {
						if tool.name == "bash" && tool.status == ToolStatus::Running {
							tool.status = result.status;
							tool.took = result
								.took
								.or_else(|| Some(result.at?.saturating_sub(tool.started)));
							set_result(tool, result.output, None, result.exit);
						}
					});
				}
			},
			Step::SystemMessage { content: None } | Step::Ignored => {},
		}
	}

	/// A report can also be the planner's visible response on either side
	/// of the send. Keep the delivery status, but show the prose only once.
	fn agy_text(&mut self, index: usize, text: String, report: bool) {
		self.update(index, |entry| {
			let Entry::Turn(turn) = entry else { return };
			let mut blocks = turn.blocks.iter().rev();
			let previous = if report {
				blocks.find(|b| matches!(b, Block::Text(..)))
			} else {
				blocks.next()
			};
			if !text.trim().is_empty()
				&& !matches!(previous, Some(Block::Text(last, _)) if last.trim() == text.trim())
			{
				turn.blocks.push(Block::Text(text, None));
			}
		});
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	fn apply(t: &mut Transcript, step: Value) {
		t.apply_step(serde_json::from_value(step).expect("log record"), "parent", "child");
	}

	#[test]
	fn parallel_results_land_on_their_own_tools_without_synthetic_durations() {
		let mut t = Transcript::new();
		apply(
			&mut t,
			json!({
				"type":"PLANNER_RESPONSE", "step_index":4, "created_at":"2026-01-01T00:00:00Z",
				"content":"Checking both.", "tool_calls":[
					{"name":"read_file", "args":{"Path":"\"src/lib.rs\"", "StartLine":"12"}},
					{"name":"run_command", "args":{"CommandLine":"\"cargo check\""}}
				]
			}),
		);
		apply(&mut t, json!({"type":"GENERIC", "step_index":6, "status":"RUNNING"}));
		apply(
			&mut t,
			json!({"type":"GENERIC", "step_index":5, "status":"DONE", "content":"12: fn f() {}"}),
		);
		let read = t.tool("agy:5").expect("read");
		assert_eq!(read.name, "read");
		assert_eq!(read.raw_input, Some(json!({"Path":"src/lib.rs", "StartLine":12})));
		assert_eq!(
			(read.started, read.status, read.took),
			(1_767_225_600_000, ToolStatus::Done, None)
		);
		assert!(matches!(&read.content[..], [acp::ToolCallContent::Content(c)]
			if matches!(&c.content, acp::ContentBlock::Text(t) if t.text == "12: fn f() {}")));
		assert_eq!(t.tool("agy:6").expect("command").status, ToolStatus::Running);
		apply(
			&mut t,
			json!({"type":"GENERIC", "step_index":6, "status":"ERROR", "error":{"message":"failed"}}),
		);
		let command = t.tool("agy:6").expect("command");
		assert_eq!(command.status, ToolStatus::Error);
		assert!(matches!(&command.content[..], [acp::ToolCallContent::Content(c)]
			if matches!(&c.content, acp::ContentBlock::Text(t) if t.text == "failed")));
	}

	#[test]
	fn only_the_childs_own_background_command_can_report_its_exit() {
		let mut t = Transcript::new();
		apply(
			&mut t,
			json!({
				"type":"PLANNER_RESPONSE", "step_index":42, "created_at":"2026-01-01T00:00:00Z",
				"tool_calls":[{"name":"run_command","args":{"CommandLine":"\"cargo check\""}}]
			}),
		);
		apply(&mut t, json!({"type":"GENERIC","step_index":43,"status":"RUNNING"}));
		for (sender, expected) in [("other", ToolStatus::Running), ("child", ToolStatus::Error)] {
			let id = format!("{sender}/task-43");
			apply(
				&mut t,
				json!({
					"type": "SYSTEM_MESSAGE",
					"content": format!("<SYSTEM_MESSAGE>\n[Message] timestamp=now sender={id} priority=LOW content=Task id \"{id}\" finished with result:\nCommand exited with code 101.\nCommand output:\nfailed\n</SYSTEM_MESSAGE>")
				}),
			);
			assert_eq!(t.tool("agy:43").unwrap().status, expected);
		}
		assert!(t.last_assistant_text().is_none());
	}

	#[test]
	fn only_parent_reports_join_visible_prose_and_are_not_repeated() {
		let mut t = Transcript::new();
		for kind in ["USER_INPUT", "SYSTEM_MESSAGE", "CHECKPOINT"] {
			apply(&mut t, json!({"type":kind, "content":"injected"}));
		}
		apply(
			&mut t,
			json!({
				"type":"PLANNER_RESPONSE", "step_index":8, "created_at":"2026-01-01T00:00:00Z",
				"thinking":"hidden", "tool_calls":[
					{"name":"send_message", "args":{"Recipient":"\"peer\"", "Message":"\"question\""}},
					{"name":"send_message", "args":{"Recipient":"\"parent\"", "Message":"\"report\\nline 2\""}}
				]
			}),
		);
		assert_eq!(t.last_assistant_text().as_deref(), Some("report\nline 2"));
		apply(
			&mut t,
			json!({
				"type":"PLANNER_RESPONSE", "step_index":11, "created_at":"2026-01-01T00:00:01Z",
				"content":"report\nline 2"
			}),
		);
		assert_eq!(t.last_assistant_text().as_deref(), Some("report\nline 2"));
		assert_eq!(
			t.tool("agy:10").expect("delivery").raw_input,
			Some(json!({"Recipient":"parent"}))
		);
		let Some(Entry::Turn(turn)) = t.get(0) else {
			panic!("expected a turn")
		};
		assert!(matches!(&turn.blocks[..], [Block::Tool(_), Block::Tool(_), Block::Text(_, _)]));
	}
}
