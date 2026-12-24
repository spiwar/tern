//! The permission sheet for `session/request_permission` (← Hermes
//! `prompts.tsx` approval), docked over the composer: the tool's title, its
//! command or diff, and the agent's options as the buttons of the action row
//! under them, so a long command never scrolls them away: rejects first,
//! then allows, the default last. Enter
//! picks the default (the first `allow_once`, else `allow_always`), Esc the
//! first `reject_once` (else cancels), digits a button left to right.

use std::path::Path;

use serde_json::Value;
use stencil_acp::acp;
use tern_sdk::{Key, Node, ui};

use crate::{
	msg::Msg,
	overlay::{Action, Button, Effect, Overlay, Step, actions_row, digit},
	view::tools::{diff_text, lang_of},
};

/// One permission request on screen (the rest queue).
pub struct Permission {
	/// The sheet's key, its request's own: a click still on its way when the
	/// sheet closes must not land on the next request's button.
	key:      String,
	/// The JSON-RPC id to answer.
	id:       Value,
	/// The request.
	request:  acp::RequestPermissionRequest,
	/// The question: the tool's title.
	question: String,
	/// The subagent that asks, when it isn't the chat's own agent.
	from:     Option<String>,
	/// The foot's buttons left to right, as indices into the options.
	order:    Vec<usize>,
}

impl Permission {
	/// The sheet for request `id`; `known` is the title of the transcript's
	/// tool with the same id, for requests that carry none; `from` names the
	/// subagent that asks.
	pub fn new(
		id: Value,
		request: acp::RequestPermissionRequest,
		known: Option<&str>,
		from: Option<String>,
	) -> Self {
		let question = request
			.tool_call
			.fields
			.title
			.clone()
			.filter(|t| !t.trim().is_empty())
			.or_else(|| known.map(str::to_owned))
			.unwrap_or_else(|| {
				stencil_i18n::tr!("overlays_permission.allow_this_tool_call").into_owned()
			});
		let mut sheet =
			Self { key: Self::key_for(&id), id, request, question, from, order: Vec::new() };
		let default = sheet.default();
		let mut order: Vec<usize> = (0..sheet.request.options.len()).collect();
		order.sort_by_key(|&i| {
			let allows = matches!(
				sheet.request.options[i].kind,
				acp::PermissionOptionKind::AllowOnce | acp::PermissionOptionKind::AllowAlways
			);
			(allows, Some(i) == default)
		});
		sheet.order = order;
		sheet
	}

	/// The overlay key of the sheet for request `id`.
	pub fn key_for(id: &Value) -> String {
		format!("permission-{id}")
	}

	/// The option Enter picks: the first `allow_once`, else `allow_always`.
	fn default(&self) -> Option<usize> {
		let first = |kind| self.request.options.iter().position(|o| o.kind == kind);
		first(acp::PermissionOptionKind::AllowOnce)
			.or_else(|| first(acp::PermissionOptionKind::AllowAlways))
	}

	/// The option Esc picks: the first `reject_once`.
	fn rejecting(&self) -> Option<usize> {
		self
			.request
			.options
			.iter()
			.position(|o| o.kind == acp::PermissionOptionKind::RejectOnce)
	}

	/// Answers with option `index`.
	fn pick(&self, index: usize) -> Step {
		match self.request.options.get(index) {
			Some(option) => Step::Finish(Effect::Permission {
				id:      self.id.clone(),
				outcome: acp::RequestPermissionOutcome::Selected(acp::SelectedPermissionOutcome::new(
					option.option_id.clone(),
				)),
			}),
			None => Step::Stay,
		}
	}

	/// Esc: the first `reject_once`, else `cancelled`.
	fn reject(&self) -> Step {
		match self.rejecting() {
			Some(index) => self.pick(index),
			None => Step::Finish(Effect::Permission {
				id:      self.id.clone(),
				outcome: acp::RequestPermissionOutcome::Cancelled,
			}),
		}
	}

	/// The command or diff shown under the question.
	fn detail(&self) -> Option<Node<Msg>> {
		let fields = &self.request.tool_call.fields;
		if let Some(command) = fields
			.raw_input
			.as_ref()
			.and_then(|input| input.get("command").or_else(|| input.get("CommandLine")))
			.and_then(command_text)
		{
			return Some(ui::code(command).key("detail").lang("bash").into());
		}
		let diffs: Vec<&acp::Diff> = fields
			.content
			.iter()
			.flatten()
			.filter_map(|c| match c {
				acp::ToolCallContent::Diff(diff) => Some(diff),
				_ => None,
			})
			.collect();
		let first = diffs.first()?;
		let text = diffs
			.iter()
			.map(|d| diff_text(d.old_text.as_deref(), &d.new_text))
			.collect::<Vec<_>>()
			.join("\n");
		let mut node = ui::diff()
			.key("detail")
			.text(text)
			.path(path_text(&first.path));
		if let Some(lang) = lang_of(&first.path) {
			node = node.lang(lang);
		}
		Some(node.into())
	}
}

/// A command given as a string, or as an argv list.
fn command_text(value: &Value) -> Option<String> {
	match value {
		Value::String(s) => Some(s.clone()),
		Value::Array(argv) => Some(
			argv
				.iter()
				.filter_map(Value::as_str)
				.collect::<Vec<_>>()
				.join(" "),
		),
		_ => None,
	}
}

/// A path as text.
fn path_text(path: &Path) -> String {
	path.to_string_lossy().into_owned()
}

impl Overlay for Permission {
	fn key(&self) -> &str {
		&self.key
	}

	fn docked(&self) -> bool {
		true
	}

	/// The action row under the body holds the options: each button keyed by
	/// its option's index, except Esc's, keyed `deny` (where Tern's
	/// notifications find it).
	fn node(&self, _id: &str) -> Node<Msg> {
		let options = &self.request.options;
		let (enter, escape) = (self.default(), self.rejecting());
		let digits: Vec<String> = (1..=self.order.len().min(9))
			.map(|n| n.to_string())
			.collect();
		let keys: Vec<Option<&str>> = self
			.order
			.iter()
			.enumerate()
			.map(|(at, &i)| {
				if Some(i) == enter {
					Some("enter")
				} else if Some(i) == escape {
					Some("escape")
				} else {
					digits.get(at).map(String::as_str)
				}
			})
			.collect();
		let acts: Vec<String> = self
			.order
			.iter()
			.map(|&i| {
				if Some(i) == escape {
					String::from("deny")
				} else {
					i.to_string()
				}
			})
			.collect();
		let buttons: Vec<Button<'_>> = self
			.order
			.iter()
			.zip(&keys)
			.zip(&acts)
			.map(|((&i, key), act)| Button {
				act,
				label: &options[i].name,
				keys: key.as_slice(),
				hint: key.unwrap_or_default(),
				primary: Some(i) == enter,
			})
			.collect();
		// Its own node: Tern's notifications read the question's.
		let from: Option<Node<Msg>> = self.from.as_deref().map(|agent| {
			ui::text(stencil_i18n::tr!("overlays_permission.subagent_asks", agent = agent))
				.key("from")
				.role("omp.ask.from")
				.wrap("word")
				.into()
		});
		ui::col()
			.key(self.key.as_str())
			.role("omp.overlay.permission")
			.children(from)
			.child(
				ui::col()
					.gap("md")
					.key("body")
					.child(
						ui::md(self.question.as_str())
							.key("question")
							.role("omp.ask.question"),
					)
					.children(self.detail()),
			)
			.child(actions_row(&self.key, &buttons))
			.into()
	}

	fn key_press(&mut self, key: &Key) -> Step {
		if let Some(at) = digit(key, self.order.len()) {
			self.pick(self.order[at])
		} else if key.is("enter")
			&& let Some(index) = self.default()
		{
			self.pick(index)
		} else if key.is("escape") {
			self.reject()
		} else {
			Step::Stay
		}
	}

	fn action(&mut self, action: Action) -> Step {
		match action {
			Action::Act(act) if act == "deny" => self.reject(),
			Action::Act(act) if let Ok(index) = act.parse::<usize>() => self.pick(index),
			_ => Step::Stay,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A request whose options are allow once, reject always, reject once.
	fn request() -> acp::RequestPermissionRequest {
		serde_json::from_value(serde_json::json!({
			"sessionId": "s1",
			"toolCall": {"toolCallId": "t1", "title": "Run `ls`", "rawInput": {"command": "ls"}},
			"options": [
				{"optionId": "allow", "name": "Allow", "kind": "allow_once"},
				{"optionId": "never", "name": "Never", "kind": "reject_always"},
				{"optionId": "reject", "name": "Reject", "kind": "reject_once"}
			]
		}))
		.expect("a valid request")
	}

	/// The option a step answers with.
	fn chosen(step: Step) -> Option<String> {
		match step {
			Step::Finish(Effect::Permission {
				outcome: acp::RequestPermissionOutcome::Selected(selected),
				..
			}) => Some(selected.option_id.0.to_string()),
			_ => None,
		}
	}

	#[test]
	fn enter_allows_escape_rejects_once_and_digits_pick_left_to_right() {
		let mut sheet = Permission::new(Value::from(6), request(), None, None);
		assert_eq!(chosen(sheet.key_press(&Key::named("enter"))).as_deref(), Some("allow"));
		assert_eq!(chosen(sheet.key_press(&Key::named("escape"))).as_deref(), Some("reject"));
		assert_eq!(chosen(sheet.key_press(&Key::named("1"))).as_deref(), Some("never"));
		assert_eq!(chosen(sheet.key_press(&Key::named("3"))).as_deref(), Some("allow"));
		assert_eq!(chosen(sheet.key_press(&Key::named("4"))), None);
	}

	/// The next request's sheet can take a closed one's place before a click
	/// on that one arrives, which must then name nothing.
	#[test]
	fn a_late_click_on_a_closed_sheet_does_not_name_the_next_ones_button() {
		let key = |id: i32| {
			let node = Permission::new(Value::from(id), request(), None, None).node("");
			node
				.props()
				.get("key")
				.and_then(Value::as_str)
				.expect("the sheet's key")
				.to_owned()
		};
		assert_ne!(key(1), key(2));
	}

	#[test]
	fn the_options_are_the_action_rows_buttons_rejects_first_and_the_default_last() {
		let mut sheet = Permission::new(Value::from(9), request(), None, None);
		let node = sheet.node("dock.composer.dialog.permission");
		let prop = |n: &Node<Msg>, name: &str| {
			n.props()
				.get(name)
				.and_then(Value::as_str)
				.map(str::to_owned)
		};
		let child = |key: &str| {
			node
				.child_nodes()
				.iter()
				.find(|&c| prop(c, "key").as_deref() == Some(key))
				.unwrap_or_else(|| panic!("the sheet's {key}"))
		};
		let actions = child("actions");
		assert_eq!(prop(actions, "role").as_deref(), Some("omp.actions"));
		let buttons: Vec<(String, Option<String>)> = actions
			.child_nodes()
			.iter()
			.filter(|&b| prop(b, "role").as_deref() == Some("omp.btn"))
			.filter_map(|b| Some((prop(b, "key")?, prop(b, "tone"))))
			.collect();
		let keys: Vec<&str> = buttons.iter().map(|(key, _)| key.as_str()).collect();
		assert_eq!(keys, ["1", "deny", "0"], "Never, Reject (Esc), Allow");
		assert_eq!(buttons[2].1.as_deref(), Some("accent"), "the default is the primary");
		for (key, option) in [("1", "never"), ("deny", "reject"), ("0", "allow")] {
			assert_eq!(chosen(sheet.action(Action::Act(key.to_owned()))).as_deref(), Some(option));
		}
		let body = child("body");
		assert!(
			body
				.child_nodes()
				.iter()
				.all(|c| prop(c, "role").as_deref() != Some("omp.actions")),
			"the body scrolls; the buttons stay under it"
		);
		assert!(
			body
				.child_nodes()
				.iter()
				.any(|c| prop(c, "key").as_deref() == Some("detail")),
			"the command is in the body"
		);
	}
}
