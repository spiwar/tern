//! Carly's conversation as omp keeps it, read back for the window to show:
//! omp's messages grouped into [`Exchange`]s, each a request
//! ([`prompt::parse`]) and what she did and said back.

use std::borrow::Cow;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{event::ToolState, prompt};

/// One exchange of Carly's conversation as omp keeps it: a request and what
/// she did and said back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exchange {
	/// What was asked, split back into what the host wrapped around it.
	pub asked: prompt::Request,
	/// Her tool calls, in order.
	pub steps: Vec<Step>,
	/// Her visible reply: the assistant messages' text, each trimmed, a blank
	/// line apart (as the turn showed it).
	pub reply: String,
	/// The last assistant message's error, if it failed.
	pub error: Option<String>,
	/// When it was asked.
	pub at:    Option<Timestamp>,
}

/// A tool call of an exchange.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
	/// The call's id.
	pub id:    String,
	/// omp's intent for it, else the tool's label.
	pub label: String,
	/// [`ToolState::Done`], or [`ToolState::Failed`] when its result is an
	/// error; [`ToolState::Running`] when no result followed (an interrupted
	/// turn).
	pub state: ToolState,
}

/// Groups omp messages into exchanges without retaining raw history pages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exchanges {
	exchanges: Vec<Exchange>,
	texts:     Vec<String>,
}

impl Exchanges {
	/// Adds the next messages in chronological order; `label` names calls
	/// without an intent.
	///
	/// User messages start exchanges. Assistant messages and tool results before
	/// the first are ignored; shell runs, summaries, and custom entries are
	/// skipped.
	pub fn extend(&mut self, messages: &[Value], label: impl Fn(&str) -> String) {
		for message in messages {
			match message.get("role").and_then(Value::as_str) {
				Some("user") => {
					self.finish_exchange();
					let text = match message.get("content") {
						Some(Value::String(text)) => Cow::Borrowed(text.as_str()),
						_ => Cow::Owned(visible_text(message)),
					};
					let at = message
						.get("timestamp")
						.and_then(Value::as_i64)
						.and_then(|ms| Timestamp::from_millisecond(ms).ok());
					self.exchanges.push(Exchange {
						asked: prompt::parse(&text),
						steps: Vec::new(),
						reply: String::new(),
						error: None,
						at,
					});
				},
				Some("assistant") => {
					let Some(exchange) = self.exchanges.last_mut() else {
						continue;
					};
					self.texts.push(visible_text(message));
					let calls = message
						.get("content")
						.and_then(Value::as_array)
						.into_iter()
						.flatten()
						.filter(|block| is_tool_call(block));
					for call in calls {
						let label = call
							.get("intent")
							.and_then(Value::as_str)
							.filter(|intent| !intent.trim().is_empty())
							.map_or_else(|| label(&str_of(call, "name")), str::to_owned);
						exchange.steps.push(Step {
							id: str_of(call, "id"),
							label,
							state: ToolState::Running,
						});
					}
					exchange.error = (message.get("stopReason").and_then(Value::as_str)
						== Some("error"))
					.then(|| str_of(message, "errorMessage"));
				},
				Some("toolResult") => {
					let Some(exchange) = self.exchanges.last_mut() else {
						continue;
					};
					let id = message
						.get("toolCallId")
						.and_then(Value::as_str)
						.unwrap_or_default();
					if let Some(step) = exchange.steps.iter_mut().find(|step| step.id == id) {
						let failed = message
							.get("isError")
							.and_then(Value::as_bool)
							.unwrap_or(false);
						step.state = if failed {
							ToolState::Failed
						} else {
							ToolState::Done
						};
					}
				},
				_ => {},
			}
		}
	}

	/// Returns the exchanges, including the last reply, once all pages have
	/// arrived.
	pub fn finish(mut self) -> Vec<Exchange> {
		self.finish_exchange();
		self.exchanges
	}

	fn finish_exchange(&mut self) {
		if let Some(exchange) = self.exchanges.last_mut() {
			exchange.reply = reply(self.texts.iter().map(String::as_str));
		}
		self.texts.clear();
	}
}

/// A reply from its assistant messages' `texts`: each trimmed, the empty
/// ones dropped, a blank line apart (a turn's, and a history exchange's).
pub(crate) fn reply<'a>(texts: impl IntoIterator<Item = &'a str>) -> String {
	texts
		.into_iter()
		.map(str::trim)
		.filter(|text| !text.is_empty())
		.collect::<Vec<_>>()
		.join("\n\n")
}

fn is_tool_call(block: &Value) -> bool {
	block.get("type").and_then(Value::as_str) == Some("toolCall")
}

/// The filler some models send alongside a tool call.
pub(crate) fn placeholder(text: &str) -> bool {
	text.trim().chars().all(|c| matches!(c, '.' | '…'))
}

/// A message's text blocks, joined, without a tool call's filler.
pub(crate) fn visible_text(message: &Value) -> String {
	message
		.get("content")
		.and_then(Value::as_array)
		.map_or_default(|blocks| {
			let text = blocks
				.iter()
				.filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
				.filter_map(|b| b.get("text").and_then(Value::as_str))
				.collect::<Vec<_>>()
				.join("");
			if !text.is_empty()
				&& placeholder(&text)
				&& message.get("role").and_then(Value::as_str) == Some("assistant")
				&& blocks.iter().any(is_tool_call)
			{
				String::new()
			} else {
				text
			}
		})
}

/// String field `key` of `value` (empty when missing).
pub(crate) fn str_of(value: &Value, key: &str) -> String {
	value
		.get(key)
		.and_then(Value::as_str)
		.unwrap_or_default()
		.to_owned()
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;
	use crate::{
		heartbeat,
		prompt::{Asked, Mention, MentionKind, Request},
		schedule::TaskId,
	};

	fn label(name: &str) -> String {
		format!("label of {name}")
	}

	#[test]
	fn reply_drops_tool_placeholders_but_keeps_prefaces_and_literal_answers() {
		let asked = |text: &str| json!({"role": "user", "content": text});
		let call = |text: &str| {
			json!({"role": "assistant", "content": [
				{"type": "text", "text": text},
				{"type": "toolCall", "id": "call", "name": "inspect", "arguments": {}},
			], "stopReason": "toolUse"})
		};
		let said = |text: &str| {
			json!({"role": "assistant", "content": [{"type": "text", "text": text}],
				"stopReason": "stop"})
		};
		let messages = [
			asked("why?"),
			call("."),
			call(" . "),
			call("…"),
			call("..."),
			said("The answer."),
			asked("check"),
			call("."),
			call("…"),
			asked("why did the build fail?"),
			call("Checking."),
			call("."),
			said("The build ran out of disk."),
			asked("Relative path to the parent directory only"),
			said(".."),
		];
		let mut exchanges = Exchanges::default();
		exchanges.extend(&messages, label);
		let exchanges = exchanges.finish();
		assert_eq!(exchanges[0].reply, "The answer.");
		assert_eq!(exchanges[1].reply, "");
		assert_eq!(exchanges[2].reply, "Checking.\n\nThe build ran out of disk.");
		assert_eq!(exchanges[3].reply, "..");
	}

	#[test]
	fn messages_group_into_exchanges_with_steps_replies_and_errors() {
		let question = prompt::request(
			"Focused: block 3",
			"why did #1 fail?\n\n<attachment id=\"#1\" kind=\"image\"/>",
		);
		let asked = |text: &str| json!({"role": "user", "content": [{"type": "text", "text": text}]});
		let said = |text: &str| {
			json!({"role": "assistant", "content": [{"type": "text", "text": text}],
				"stopReason": "stop"})
		};
		let result = |id: &str, error: bool| {
			json!({"role": "toolResult", "toolCallId": id, "toolName": "x", "content": [],
				"isError": error})
		};
		let messages = [
			// Before the first question: ignored.
			said("stray"),
			json!({"role": "user", "content": [
				{"type": "text", "text": question},
				{"type": "image", "data": "iVBO", "mimeType": "image/png"},
			], "timestamp": 1_791_260_640_378_i64, "attribution": "user"}),
			json!({"role": "assistant", "content": [
				{"type": "thinking", "thinking": "Let me look."},
				{"type": "text", "text": "Checking. "},
				{"type": "toolCall", "id": "call_1", "name": "read_block",
					"intent": "Read focused pane", "arguments": {}},
				{"type": "toolCall", "id": "call_2", "name": "inspect", "intent": "  ",
					"arguments": {}},
			], "stopReason": "toolUse"}),
			result("call_1", false),
			result("call_2", true),
			json!({"role": "bashExecution", "command": "ls"}),
			said("The build ran out of disk."),
			// A turn that failed, its call never answered.
			json!({"role": "user", "content": "and now?", "timestamp": 1_791_260_700_000_i64}),
			json!({"role": "assistant", "content": [
				{"type": "toolCall", "id": "call_3", "name": "read_block", "arguments": {}},
			], "stopReason": "toolUse"}),
			json!({"role": "assistant", "content": [], "stopReason": "error",
				"errorMessage": "overloaded"}),
			asked(&prompt::task(TaskId(0), "Heartbeat", "check", "")),
			said(heartbeat::ACK),
			json!({"role": "custom", "customType": "note"}),
			asked(prompt::FLUSH),
			said(heartbeat::NO_REPLY),
		];
		let mut exchanges = Exchanges::default();
		for page in messages.chunks(2) {
			exchanges.extend(page, label);
		}
		let exchanges = exchanges.finish();
		let step =
			|id: &str, label: &str, state| Step { id: id.to_owned(), label: label.to_owned(), state };
		assert_eq!(exchanges, [
			Exchange {
				asked: Request {
					kind:        Asked::User,
					context:     String::from("Focused: block 3"),
					text:        String::from("why did #1 fail?"),
					attachments: vec![Mention {
						n:    1,
						kind: MentionKind::Image,
						body: String::new(),
					}],
				},
				steps: vec![
					step("call_1", "Read focused pane", ToolState::Done),
					step("call_2", "label of inspect", ToolState::Failed),
				],
				reply: String::from("Checking.\n\nThe build ran out of disk."),
				error: None,
				at:    Some(Timestamp::from_millisecond(1_791_260_640_378).unwrap()),
			},
			Exchange {
				asked: Request {
					kind:        Asked::User,
					context:     String::new(),
					text:        String::from("and now?"),
					attachments: Vec::new(),
				},
				steps: vec![step("call_3", "label of read_block", ToolState::Running)],
				reply: String::new(),
				error: Some(String::from("overloaded")),
				at:    Some(Timestamp::from_millisecond(1_791_260_700_000).unwrap()),
			},
			Exchange {
				asked: Request {
					kind:        Asked::Task { id: TaskId(0), title: String::from("Heartbeat") },
					context:     String::new(),
					text:        String::from("check"),
					attachments: Vec::new(),
				},
				steps: Vec::new(),
				reply: String::from(heartbeat::ACK),
				error: None,
				at:    None,
			},
			Exchange {
				asked: Request {
					kind:        Asked::Flush,
					context:     String::new(),
					text:        String::from(prompt::FLUSH),
					attachments: Vec::new(),
				},
				steps: Vec::new(),
				reply: String::from(heartbeat::NO_REPLY),
				error: None,
				at:    None,
			},
		]);
	}
}
