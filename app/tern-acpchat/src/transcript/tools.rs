//! Tool calls: placing, updating and extension-driven cards (todos, tasks,
//! images, Cursor plans).

use super::*;

impl Transcript {
	/// Runs `f` on call `id`, bumping its entry's revision (and its
	/// ancestors' entries').
	pub(crate) fn with_tool<R>(&mut self, id: &str, f: impl FnOnce(&mut Tool) -> R) -> Option<R> {
		let loc = *self.tools.get(id)?;
		let item = self.items.get_mut(loc.entry)?;
		let Entry::Turn(turn) = &mut item.entry else {
			return None;
		};
		let tool = slot_mut(turn, loc.slot)?;
		item.rev += 1;
		let out = f(tool);
		let mut parent = tool.parent.clone();
		let mut hops = 0;
		while let Some(id) = parent.take()
			&& hops < 16
		{
			hops += 1;
			let Some(&loc) = self.tools.get(&id) else {
				break;
			};
			let Some(item) = self.items.get_mut(loc.entry) else {
				break;
			};
			item.rev += 1;
			if let Entry::Turn(turn) = &mut item.entry {
				parent = slot_mut(turn, loc.slot).and_then(|t| t.parent.clone());
			}
		}
		Some(out)
	}

	/// Places a new call: a child of `parent` when that call is known, else
	/// a block of the turn updates land in.
	pub(crate) fn place(&mut self, mut tool: Tool, parent: Option<String>, now: u64) {
		let id = tool.id.clone();
		if let Some(parent) = self.known_parent(parent) {
			let entry = self.tools[&parent].entry;
			if let Some(Item { entry: Entry::Turn(turn), .. }) = self.items.get_mut(entry) {
				tool.parent = Some(parent.clone());
				turn.nested.push(tool);
				let slot = Slot::Nested(turn.nested.len() - 1);
				self.tools.insert(id.clone(), Loc { entry, slot });
				let index = self.with_tool(&parent, |p| {
					let index = p.children.len();
					p.children.push(id);
					index
				});
				if let Some(index) = index
					&& let Some(stream) = self.stream_mut(&parent)
				{
					stream.call(index, now);
				}
				return;
			}
		}
		let at = self.with_turn(now, |turn, index| {
			end_thinking(turn, now);
			turn.blocks.push(Block::Tool(Box::new(tool)));
			Loc { entry: index, slot: Slot::Block(turn.blocks.len() - 1) }
		});
		self.tools.insert(id, at);
	}

	pub(super) fn tool_call(
		&mut self,
		call: acp::ToolCall,
		parent: Option<String>,
		now: u64,
		blob: &mut dyn FnMut(Vec<u8>, &str) -> Option<String>,
	) {
		let id = call.tool_call_id.0.to_string();
		if self.tools.contains_key(&id) {
			let mut fields = acp::ToolCallUpdateFields::new();
			fields.kind = Some(call.kind);
			fields.status = Some(call.status);
			fields.title = Some(call.title);
			fields.name = call.name;
			fields.content = Some(call.content);
			fields.locations = Some(call.locations);
			fields.raw_input = call.raw_input;
			fields.raw_output = call.raw_output;
			let mut update = acp::ToolCallUpdate::new(call.tool_call_id, fields);
			update.meta = call.meta;
			self.tool_update(update, parent, now, blob);
			return;
		}
		let live = self.live.is_some();
		let mut tool = Tool::new(id.clone(), now);
		tool.given = meta_name(call.meta.as_ref()).or(call.name);
		tool.title = call.title;
		tool.kind = call.kind;
		tool.status = ToolStatus::from_acp(call.status);
		tool.content = shown(call.content);
		tool.locations = call.locations;
		tool.raw_input = call.raw_input;
		tool.raw_output = call.raw_output;
		merge_meta(&mut tool, call.meta.as_ref());
		tool.resolve();
		tool.images = upload(&tool.content, read_image(&tool, live), blob);
		if tool.status.settled() {
			tool.took = Some(0);
		}
		let threads = receiver_threads(&tool);
		self.place(tool, parent, now);
		self.track_job(&id);
		self.claim_threads(&id, threads);
	}

	/// A `tool_call_update`: a PATCH, absent fields keep their value.
	pub(super) fn tool_update(
		&mut self,
		update: acp::ToolCallUpdate,
		parent: Option<String>,
		now: u64,
		blob: &mut dyn FnMut(Vec<u8>, &str) -> Option<String>,
	) {
		let id = update.tool_call_id.0.to_string();
		if !self.tools.contains_key(&id) {
			self.place(Tool::new(id.clone(), now), parent, now);
		}
		let live = self.live.is_some();
		// Once a launch resolves, only the child can settle its card. The
		// adapter can repeat the launch status while patching the result.
		let observed = update.fields.status.is_some()
			&& self
				.agents
				.iter()
				.any(|a| matches!(a.log, Log::Local(_)) && a.call == id);
		let threads = self.with_tool(&id, |tool| {
			let f = update.fields;
			let content_changed = f.content.is_some();
			if let Some(name) = meta_name(update.meta.as_ref()).or(f.name) {
				tool.given = Some(name);
			}
			if let Some(kind) = f.kind {
				tool.kind = kind;
			}
			if let Some(title) = f.title {
				tool.title = title;
			}
			if let Some(content) = f.content {
				tool.content = shown(content);
			}
			if let Some(locations) = f.locations {
				tool.locations = locations;
			}
			if f.raw_input.is_some() {
				tool.raw_input = f.raw_input;
			}
			if f.raw_output.is_some() {
				tool.raw_output = f.raw_output;
			}
			if let Some(status) = f.status
				&& !observed
			{
				tool.status = ToolStatus::from_acp(status);
				if tool.status.settled() && tool.took.is_none() {
					tool.took = Some(now.saturating_sub(tool.started));
				}
			}
			merge_meta(tool, update.meta.as_ref());
			tool.resolve();
			if content_changed {
				tool.images = upload(&tool.content, read_image(tool, live), blob);
			}
			receiver_threads(tool)
		});
		self.track_job(&id);
		if let Some(threads) = threads {
			self.claim_threads(&id, threads);
		}
	}

	/// Runs `f` on call `id` (placing a pending one in the turn updates land
	/// in when it is new), then re-derives its name: Cursor's notifications
	/// draw into the call their `toolCallId` names.
	pub(super) fn with_ext_call(&mut self, id: &str, now: u64, f: impl FnOnce(&mut Tool)) {
		if !self.tools.contains_key(id) {
			self.place(Tool::new(id.to_owned(), now), None, now);
		}
		self.with_tool(id, |tool| {
			f(tool);
			tool.resolve();
		});
	}

	/// Cursor's `cursor/update_todos`: the todo card of its call. `merge`
	/// replaces the todos with the same id and appends the rest; otherwise
	/// the list is replaced.
	pub fn todos(&mut self, update: cursor::UpdateTodos, now: u64) {
		let merge = update.merge;
		let todos = update.todos;
		self.with_ext_call(&update.tool_call_id, now, |tool| {
			let mut list: Vec<Value> = if merge {
				tool
					.raw_input
					.as_ref()
					.and_then(|i| i.get("todos"))
					.and_then(Value::as_array)
					.cloned()
					.unwrap_or_default()
			} else {
				Vec::with_capacity(todos.len())
			};
			for todo in &todos {
				let entry = todo_json(todo);
				match list
					.iter_mut()
					.find(|t| t.get("id").and_then(Value::as_str) == Some(todo.id.as_str()))
				{
					Some(old) => *old = entry,
					None => list.push(entry),
				}
			}
			tool.given = Some("UpdateTodos".to_owned());
			if tool.title.is_empty() {
				"Update todos".clone_into(&mut tool.title);
			}
			tool.raw_input = Some(json!({ "todos": list }));
			finish_call(tool, ToolStatus::Done, now);
		});
	}

	/// Cursor's `cursor/task`: an agent card (Claude's `Task` shape: the
	/// description, the prompt as its assignment, the subagent type and
	/// model); done after `duration_ms` once that is known, else running.
	pub fn cursor_task(&mut self, task: cursor::Task, now: u64) {
		let mut input = json!({ "description": task.description, "prompt": task.prompt });
		if let Some(kind) = task.subagent_type {
			input["subagent_type"] = Value::String(kind);
		}
		if let Some(model) = task.model {
			input["model"] = Value::String(model);
		}
		let took = task.duration_ms;
		self.with_ext_call(&task.tool_call_id, now, |tool| {
			tool.given = Some("Task".to_owned());
			if tool.title.is_empty()
				&& let Some(description) = input.get("description").and_then(Value::as_str)
			{
				description.clone_into(&mut tool.title);
			}
			tool.raw_input = Some(input);
			match took {
				Some(ms) => {
					tool.status = ToolStatus::Done;
					tool.took = Some(ms);
				},
				None if !tool.status.settled() => tool.status = ToolStatus::Running,
				None => {},
			}
		});
	}

	/// Cursor's `cursor/generate_image`: an image card titled by the
	/// description; the image at `file_path` uploads through `blob` when it
	/// is a readable local image, else the path shows as a link.
	pub fn generated_image(
		&mut self,
		image: cursor::GenerateImage,
		now: u64,
		blob: &mut dyn FnMut(Vec<u8>, &str) -> Option<String>,
	) {
		let content: Vec<acp::ToolCallContent> = image
			.file_path
			.into_iter()
			.map(|path| {
				let uri = if path.starts_with('/') {
					format!("file://{path}")
				} else {
					path.clone()
				};
				acp::ToolCallContent::from(acp::ContentBlock::ResourceLink(acp::ResourceLink::new(
					path, uri,
				)))
			})
			.collect();
		let images = upload(&content, None, blob);
		let description = image.description;
		self.with_ext_call(&image.tool_call_id, now, |tool| {
			tool.given = Some("GenerateImage".to_owned());
			tool.title = description;
			tool.images = images;
			tool.content = content;
			finish_call(tool, ToolStatus::Done, now);
		});
	}

	/// Cursor's `cursor/create_plan`: a plan card (name, overview, the plan
	/// as Markdown, its todos and phases) waiting for the user's answer
	/// ([`Transcript::cursor_plan_outcome`]).
	pub fn cursor_plan(&mut self, plan: &cursor::CreatePlan, now: u64) {
		let todos = |list: &[cursor::Todo]| list.iter().map(todo_json).collect::<Vec<_>>();
		let phases: Vec<Value> = plan
			.phases
			.iter()
			.enumerate()
			.map(|(i, p)| {
				// An unnamed phase reads `Phase N` (1-based), not an empty head.
				let name = if p.name.trim().is_empty() {
					format!("Phase {}", i + 1)
				} else {
					p.name.clone()
				};
				json!({ "name": name, "todos": todos(&p.todos) })
			})
			.collect();
		let mut input = json!({ "plan": plan.plan, "todos": todos(&plan.todos), "phases": phases });
		if let Some(name) = &plan.name {
			input["name"] = Value::String(name.clone());
		}
		if let Some(overview) = &plan.overview {
			input["overview"] = Value::String(overview.clone());
		}
		self.with_ext_call(&plan.tool_call_id, now, |tool| {
			tool.given = Some("CreatePlan".to_owned());
			if tool.title.is_empty() {
				tool.title = plan.name.clone().unwrap_or_else(|| "Plan".to_owned());
			}
			tool.raw_input = Some(input);
			tool.raw_output = None;
			tool.status = ToolStatus::Pending;
			tool.took = None;
		});
	}

	/// The user answered Cursor's plan `tool_call_id`: accepted and rejected
	/// plans are done (the outcome, with the reason, in `rawOutput`), a
	/// cancelled one is cancelled.
	pub fn cursor_plan_outcome(
		&mut self,
		tool_call_id: &str,
		outcome: &cursor::PlanOutcome,
		now: u64,
	) {
		let (status, output) = match outcome {
			cursor::PlanOutcome::Accepted => (ToolStatus::Done, json!({ "outcome": "accepted" })),
			cursor::PlanOutcome::Rejected(reason) => {
				(ToolStatus::Done, json!({ "outcome": "rejected", "reason": reason }))
			},
			cursor::PlanOutcome::Cancelled => {
				(ToolStatus::Cancelled, json!({ "outcome": "cancelled" }))
			},
		};
		let found = self.with_tool(tool_call_id, |tool| {
			tool.raw_output = Some(output);
			finish_call(tool, status, now);
		});
		if found.is_none() {
			tracing::debug!(tool_call_id, "outcome of an unknown plan; dropped");
		}
	}

	/// Codex threads `threads` run subagents of call `id`; a subagent's
	/// session stays its own card's.
	pub(super) fn claim_threads(&mut self, id: &str, threads: Vec<String>) {
		for thread in threads {
			if self.agents.iter().any(|agent| agent.id == thread) {
				continue;
			}
			self.threads.insert(thread, id.to_owned());
		}
	}
}
