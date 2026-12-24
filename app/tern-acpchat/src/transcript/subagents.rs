//! Subagent rows and fold lookups: tracking spawned agents and revealing their
//! cards.

use std::ops::Range;

use super::*;
use crate::agy;

/// About how many bytes of pictures [`Transcript::show_pictures`] uploads at a
/// time. Most subagents looked at less in all, some at over 30 MB.
const PICTURES_AT_ONCE: usize = 2 << 20;

/// Local logs have their own tools. Native sessions share their tools and
/// message payloads with the parent card and only index the event order.
#[derive(Debug)]
pub enum Log {
	/// Antigravity's separately recorded conversation.
	Local(Box<Transcript>),
	/// ACP updates in the parent transcript.
	Native(Stream),
}

impl Log {
	/// Fold a call only in this child's view.
	pub fn toggle(&mut self, key: &str, collapsed: bool) {
		match self {
			Self::Local(t) => t.toggle(key, collapsed),
			Self::Native(s) => {
				s.folds.overrides.insert(key.to_owned(), collapsed);
				s.rev += 1;
			},
		}
	}

	/// Expand all calls in this conversation or restore their default folds.
	pub fn expand_all(&mut self) {
		match self {
			Self::Local(t) => {
				t.expand_all();
			},
			Self::Native(s) => {
				s.folds.expand_all();
				s.rev += 1;
			},
		}
	}
}

/// The native view's references into its parent card, plus local fold choices.
#[derive(Debug, Default)]
pub struct Stream {
	parts:     Vec<Part>,
	/// Fold choices independent of the enclosing task card.
	pub folds: Folds,
	/// Fold changes invalidate the child without rebuilding the parent.
	pub rev:   u64,
}

#[derive(Debug)]
enum Part {
	Call(usize),
	Said(Range<usize>),
	Thought {
		text:    Range<usize>,
		started: u64,
		/// How long it lasted, once a call or a reply followed (ms).
		took:    Option<u64>,
	},
	Relay((String, String)),
}

impl Stream {
	pub(super) fn call(&mut self, index: usize, now: u64) {
		self.end_thought(now);
		self.parts.push(Part::Call(index));
	}

	pub(super) fn chunk(&mut self, range: Range<usize>, thought: bool, now: u64) {
		match (self.parts.last_mut(), thought) {
			(Some(Part::Thought { text: last, took: None, .. }), true)
			| (Some(Part::Said(last)), false)
				if last.end == range.start =>
			{
				last.end = range.end;
			},
			(_, true) => {
				self
					.parts
					.push(Part::Thought { text: range, started: now, took: None });
			},
			(_, false) => {
				self.end_thought(now);
				self.parts.push(Part::Said(range));
			},
		}
	}

	/// Ends the thought the child was at, if any, at `now`.
	fn end_thought(&mut self, now: u64) {
		if let Some(Part::Thought { started, took, .. }) = self.parts.last_mut() {
			took.get_or_insert_with(|| now.saturating_sub(*started));
		}
	}

	pub(super) fn relay(&mut self, key: (String, String)) {
		if !self
			.parts
			.iter()
			.any(|p| matches!(p, Part::Relay(k) if k == &key))
		{
			self.parts.push(Part::Relay(key));
		}
	}
}

/// A visible part of a native child session, in arrival order.
pub enum ChildPart<'a> {
	/// A message sent to the child.
	Prompt(&'a str),
	/// A visible assistant reply or handback.
	Reply(&'a str),
	/// A public ACP thought summary.
	Thought {
		/// Its text.
		text:    &'a str,
		/// When it started (wall-clock ms).
		started: u64,
		/// How long it lasted, once a call or a reply followed (ms).
		took:    Option<u64>,
	},
	/// A call, including any nested subagent task.
	Call(&'a Tool),
}

/// A task with its own transcript, borrowed by the tray and child view.
#[derive(Clone, Copy)]
pub struct Observed<'a> {
	/// Unique label used by the tray and the phone's agent switcher.
	pub name:   &'a str,
	/// Launch card, showing the child's lifetime rather than the spawn duration.
	pub tool:   &'a Tool,
	/// The child's assignment.
	pub prompt: &'a str,
	/// Its visible conversation, never submitted to the parent.
	pub log:    &'a Log,
	/// Where the native view looks up calls and messages.
	pub parent: &'a Transcript,
	/// The revision of the turn containing the launch and all nested calls.
	pub rev:    u64,
}

impl<'a> Observed<'a> {
	/// Number of tools launched, including calls still running.
	pub fn tools(&self) -> usize {
		match self.log {
			Log::Local(log) => log.tools.len(),
			Log::Native(_) => self.tool.children.len(),
		}
	}

	/// Resolve the native event index against the current payloads. Patches to
	/// an earlier tool or message replace it in place.
	pub fn parts(self) -> impl DoubleEndedIterator<Item = ChildPart<'a>> {
		let parts = match self.log {
			Log::Native(stream) => stream.parts.as_slice(),
			Log::Local(_) => &[],
		};
		parts.iter().filter_map(move |part| {
			Some(match part {
				Part::Call(i) => ChildPart::Call(self.parent.tool(&self.tool.children[*i])?),
				Part::Said(range) => ChildPart::Reply(self.tool.said.get(range.clone())?),
				Part::Thought { text, started, took } => ChildPart::Thought {
					text:    self.tool.thought.get(text.clone())?,
					started: *started,
					took:    *took,
				},
				Part::Relay(key) => {
					let relay = self.parent.relays.get(key)?;
					if relay.text.is_empty() {
						return None;
					}
					if relay.to_child {
						ChildPart::Prompt(&relay.text)
					} else {
						ChildPart::Reply(&relay.text)
					}
				},
			})
		})
	}

	/// Latest activity, keeping reports in order with the calls that preceded
	/// them.
	pub fn activity(&self) -> &str {
		let Log::Local(log) = self.log else {
			return match self.parts().next_back() {
				Some(ChildPart::Call(tool)) => tool.title.as_str(),
				Some(
					ChildPart::Reply(text) | ChildPart::Prompt(text) | ChildPart::Thought { text, .. },
				) => text,
				None => self.prompt,
			};
		};
		for item in log.items.iter().rev() {
			match &item.entry {
				Entry::Notice { text, .. } => return text,
				Entry::Turn(turn) => {
					for block in turn.blocks.iter().rev() {
						match block {
							Block::Text(text, _) => return text,
							Block::Tool(tool) => {
								let args = tool.raw_input.as_ref();
								return ["toolSummary", "CommandLine", "Path", "Query"]
									.iter()
									.find_map(|key| args?.get(*key)?.as_str())
									.unwrap_or(&tool.title);
							},
							_ => {},
						}
					}
				},
				_ => {},
			}
		}
		self.prompt
	}
}

impl Agent {
	fn label(&self) -> &str {
		self.alias.as_deref().unwrap_or(&self.name)
	}
}

impl Transcript {
	/// `focus:<label>` and the tray's `ref` use the same name. The launch
	/// id stays the selection key across title changes and re-spawns.
	pub(super) fn alias(&self, name: &str, call: &str) -> Option<String> {
		let base = match name.trim() {
			"" => call,
			label => label,
		};
		let clean;
		let base = if base.contains('>') {
			clean = base.replace('>', ".");
			clean.as_str()
		} else {
			base
		};
		let taken = |s: &str| {
			matches!(s, "Main" | "done")
				|| self.agents.iter().any(|a| a.call != call && a.label() == s)
		};
		if !taken(base) {
			return (base != name).then(|| base.to_owned());
		}
		let mut n = 2;
		loop {
			let label = format!("{base} ({n})");
			if !taken(&label) {
				return Some(label);
			}
			n += 1;
		}
	}

	pub(super) fn stream_mut(&mut self, call: &str) -> Option<&mut Stream> {
		match &mut self.agents.iter_mut().find(|a| a.call == call)?.log {
			Log::Native(s) => Some(s),
			Log::Local(_) => None,
		}
	}

	/// A subagent spawned or settled. `owner`: `None` = the open session,
	/// `Some(child id)` = a subagent's session.
	///
	/// A spawn draws as a running `task` call keyed by the child's session id
	/// (`<id>#<n>` when that key is taken, a re-spawn) in the turn updates
	/// land in, or under the owner's card; it claims the child's thread for
	/// [`Transcript::apply_thread`]. A repeated spawn of a running child is
	/// ignored. A state settles the card (a disconnected child is done with a
	/// `disconnected` note) and drops the child's later updates.
	pub fn subagent(&mut self, owner: Option<&str>, update: Subagent, now: u64) {
		match update {
			Subagent::Spawned { id, name, task, prompt } => {
				if self
					.agents
					.iter()
					.any(|agent| agent.id == id && agent.state.is_none())
				{
					tracing::debug!(id, "subagent announced again while running; ignored");
					return;
				}
				let mut call = id.clone();
				let mut n = 1;
				while self.tools.contains_key(&call) {
					n += 1;
					call = format!("{id}#{n}");
				}
				let owner = owner.and_then(|owner| self.agents.iter().rev().find(|a| a.id == owner));
				let depth = owner.map_or_default(|owner| owner.depth + 1);
				let parent = owner.map(|owner| owner.call.clone());
				let mut tool = Tool::new(call.clone(), now);
				tool.given = Some("Agent".to_owned());
				tool.title.clone_from(&name);
				tool.kind = acp::ToolKind::Think;
				tool.status = ToolStatus::Running;
				let prompt = prompt.unwrap_or_else(|| task.clone());
				tool.raw_input = Some(json!({"name": name, "prompt": prompt}));
				tool.resolve();
				self.place(tool, parent.clone(), now);
				self.threads.insert(id.clone(), call.clone());
				self.agents.push(Agent {
					log: Log::Native(Stream::default()),
					alias: self.alias(&name, &call),
					id,
					call,
					owner: parent,
					name,
					task,
					depth,
					state: None,
					cancellable: false,
					prompted: false,
				});
			},
			Subagent::State { id, state } => {
				let Some(agent) = self
					.agents
					.iter_mut()
					.rev()
					.find(|agent| agent.id == id && agent.state.is_none())
				else {
					tracing::debug!(id, ?state, "state of an unknown or settled subagent; dropped");
					return;
				};
				agent.state = Some(state);
				let call = agent.call.clone();
				let (status, note) = match state {
					SubagentState::Completed => (ToolStatus::Done, None),
					SubagentState::Failed => (ToolStatus::Error, None),
					SubagentState::Cancelled => (ToolStatus::Cancelled, None),
					SubagentState::Disconnected => (ToolStatus::Done, Some("disconnected")),
				};
				self.with_tool(&call, |tool| {
					tool.status = status;
					tool.note = note;
					tool.took = Some(now.saturating_sub(tool.started));
				});
				self.end_child_calls(&call, status, now);
			},
		}
	}

	/// The adapter may omit a command's last patch when its session stops.
	/// Nested agents have lifetimes of their own, independent of this turn.
	pub(super) fn end_child_calls(&mut self, call: &str, status: ToolStatus, now: u64) {
		// The child can run again: what it thinks then is another thought. No
		// part followed to tell how long this one lasted.
		if let Some(stream) = self.stream_mut(call)
			&& let Some(Part::Thought { took, .. }) = stream.parts.last_mut()
		{
			took.get_or_insert(0);
		}
		let Some(loc) = self.tools.get(call) else {
			return;
		};
		let Entry::Turn(turn) = &mut self.items[loc.entry].entry else {
			return;
		};
		for tool in &mut turn.nested {
			if tool.parent.as_deref() == Some(call)
				&& !tool.status.settled()
				&& !self.agents.iter().any(|a| a.call == tool.id)
			{
				finish_call(tool, status, now);
			}
		}
	}

	/// Antigravity's `completed` refers to the launch, not its child. A
	/// successful message to an existing child can wake it again.
	pub(crate) fn agy_launch(&mut self, id: &str) -> Option<String> {
		let tool = self.tool(id)?;
		if tool.status != ToolStatus::Done {
			return None;
		}
		let input = |key: &str| {
			tool
				.raw_input
				.as_ref()?
				.get(key)?
				.as_str()
				.filter(|s| !s.is_empty())
		};
		let given = tool
			.given
			.as_deref()
			.or_else(|| tool.title.strip_prefix("Run "))?;
		if given == "send_message" {
			let recipient = input("Recipient")?;
			return self
				.agents
				.iter()
				.find(|a| matches!(a.log, Log::Local(_)) && a.id == recipient)
				.map(|a| a.call.clone());
		}
		if given != "invoke_subagent" || self.agents.iter().any(|a| a.call == id) {
			return None;
		}

		let name = input("Role")
			.or_else(|| input("TypeName"))
			.unwrap_or(id)
			.to_owned();
		let task = input("Prompt").unwrap_or_default().to_owned();
		self.agents.push(Agent {
			log: Log::Local(Box::default()),
			alias: self.alias(&name, id),
			id: String::new(),
			call: id.to_owned(),
			owner: None,
			name,
			task,
			depth: 0,
			state: None,
			cancellable: false,
			prompted: false,
		});
		self.with_tool(id, |tool| {
			tool.status = ToolStatus::Running;
			tool.took = None;
		});
		Some(id.to_owned())
	}

	/// Append only to the verified launch. A lost observation is not a
	/// successful result and must not leave the tray ticking indefinitely.
	pub(crate) fn observe(&mut self, parent: &str, update: agy::Update, now: u64) {
		let Some(tool) = self.tool(&update.call) else {
			return;
		};
		let old_status = tool.status;
		if !update.session.is_empty()
			&& self
				.agents
				.iter()
				.any(|a| a.call == update.call && a.id.is_empty())
		{
			self.relabel(&update.session);
		}
		let Some(agent) = self.agents.iter_mut().find(|a| a.call == update.call) else {
			return;
		};
		let Log::Local(log) = &mut agent.log else {
			return;
		};
		if !agent.id.is_empty() && agent.id != update.session {
			return;
		}
		agent.id = update.session;
		for step in update.steps {
			log.apply_step(step, parent, &agent.id);
		}
		let disconnected = update.status == ToolStatus::Pending;
		let status = if disconnected {
			ToolStatus::Cancelled
		} else {
			update.status
		};
		if status.settled() {
			for item in &mut log.items {
				if let Entry::Turn(turn) = &mut item.entry {
					settle(turn, status, &HashSet::new(), now);
					item.rev += 1;
				}
			}
		}
		// The separate log updates the tray and the child view. Rebuild the
		// parent's whole turn only when the launch card itself changes.
		if old_status == status && !status.settled() {
			return;
		}
		let report = if status.settled() {
			log.last_assistant_text()
		} else {
			None
		};
		self.with_tool(&update.call, |tool| {
			tool.status = status;
			tool.note = disconnected.then_some("disconnected");
			tool.took = status.settled().then(|| now.saturating_sub(tool.started));
			tool.said = report.unwrap_or_default();
		});
	}

	/// The card of the Antigravity subagent that made call `id`.
	pub(super) fn agy_caller(&self, id: &str) -> Option<String> {
		let child = agy::caller(id)?;
		self
			.agents
			.iter()
			.find(|a| matches!(a.log, Log::Local(_)) && a.id == child)
			.map(|a| a.call.clone())
	}

	/// The tray's name for the subagent running session `id`.
	pub(crate) fn agent_label(&self, id: &str) -> Option<&str> {
		// A session spawned again has a card for each spawn: the last is it.
		self
			.agents
			.iter()
			.rev()
			.find(|a| a.id == id)
			.map(Agent::label)
	}

	/// Rebuilds the entries of Antigravity's messages to and stops of
	/// subagent `id`, drawn with its short id until its tray name is known.
	fn relabel(&mut self, id: &str) {
		let names = |tool: &Tool| {
			let input = |key: &str| tool.raw_input.as_ref().and_then(|i| i.get(key));
			match tool.given.as_deref() {
				Some("send_message") => input("Recipient").and_then(Value::as_str) == Some(id),
				Some("manage_subagents") => input("ConversationIds")
					.and_then(Value::as_array)
					.is_some_and(|ids| ids.iter().any(|v| v.as_str() == Some(id))),
				_ => false,
			}
		};
		let entries: Vec<usize> = self
			.tools
			.iter()
			.filter(|(call, _)| self.tool(call).is_some_and(names))
			.map(|(_, loc)| loc.entry)
			.collect();
		for entry in entries {
			if let Some(item) = self.items.get_mut(entry) {
				item.rev += 1;
			}
		}
	}

	/// The tasks that can open a dedicated transcript.
	pub(crate) fn observed(&self) -> impl Iterator<Item = Observed<'_>> {
		self.agents.iter().filter_map(|a| {
			let tool = self.tool(&a.call)?;
			let prompt = match &a.log {
				Log::Local(_) => a.task.as_str(),
				Log::Native(_) if a.prompted => "",
				Log::Native(_) => tool
					.raw_input
					.as_ref()
					.and_then(|i| i.get("prompt"))
					.and_then(Value::as_str)
					.unwrap_or(&a.task),
			};
			Some(Observed {
				name: a.label(),
				tool,
				prompt,
				log: &a.log,
				parent: self,
				rev: self.items[self.tools[&a.call].entry].rev,
			})
		})
	}

	/// Fold state belongs to the displayed conversation, not its parent.
	pub(crate) fn observed_mut(&mut self, call: &str) -> Option<&mut Log> {
		Some(&mut self.agents.iter_mut().find(|a| a.call == call)?.log)
	}

	/// Uploads some of the pictures the subagent launched by `call` looked at,
	/// the latest first, for its transcript on screen; whether more are left.
	pub(crate) fn show_pictures(
		&mut self,
		call: &str,
		blob: &mut dyn FnMut(Vec<u8>, &str) -> Option<String>,
	) -> bool {
		let Some(Log::Local(log)) = self.observed_mut(call) else {
			return false;
		};
		let mut sent = 0;
		while sent < PICTURES_AT_ONCE
			&& let Some((tool, path)) = log.pictures.pop()
		{
			let Some((bytes, mime)) = drawn_image(&path) else {
				continue;
			};
			sent += bytes.len();
			if let Some(id) = blob(bytes, mime) {
				// In place of the text saying that agy looked at it.
				log.with_tool(&tool, |tool| tool.images.insert(0, (0, id)));
			}
		}
		!log.pictures.is_empty()
	}

	/// Stop observing when switching to a different session without a replay.
	pub(crate) fn forget_observed(&mut self) {
		self.agent_gone(now_ms());
		// The old entries remain in scrollback without their Open actions.
		for agent in &self.agents {
			if let Some(loc) = self.tools.get(&agent.call) {
				self.items[loc.entry].rev += 1;
			}
		}
		self.agents.clear();
		self.threads.clear();
		self.relays.clear();
		self.unplaced.clear();
	}

	/// The subagents of the open session (roster), depth-first: each one
	/// right after its owner, siblings in spawn order.
	pub fn subagents(&self) -> Vec<SubagentRow> {
		let known = |call: &str| self.agents.iter().any(|a| a.call == call);
		let mut stack: Vec<&Agent> = self
			.agents
			.iter()
			.filter(|agent| agent.owner.as_deref().is_none_or(|owner| !known(owner)))
			.rev()
			.collect();
		let mut rows = Vec::with_capacity(self.agents.len());
		while let Some(agent) = stack.pop() {
			rows.push(self.subagent_row(agent));
			stack.extend(
				self
					.agents
					.iter()
					.filter(|child| child.owner.as_deref() == Some(agent.call.as_str()))
					.rev(),
			);
		}
		rows
	}

	/// The roster row of `agent`.
	pub(super) fn subagent_row(&self, agent: &Agent) -> SubagentRow {
		let tool = self.tool(&agent.call);
		let tools = match &agent.log {
			Log::Local(log) => log.tools.len(),
			Log::Native(_) => tool.map_or_default(|tool| {
				tool
					.children
					.iter()
					.filter(|child| !self.agents.iter().any(|a| &a.call == *child))
					.count()
			}),
		};
		let status = tool.map_or(ToolStatus::Pending, |tool| tool.status);
		SubagentRow {
			id: agent.call.clone(),
			name: agent.label().to_owned(),
			task: agent.task.clone(),
			status,
			started: tool.map_or_default(|tool| tool.started),
			took: tool.and_then(|tool| tool.took),
			tools,
			depth: agent.depth,
			output: match &agent.log {
				Log::Local(log) if !status.settled() => log.last_assistant_text().unwrap_or_default(),
				_ => tool.map_or_default(|tool| tool.said.clone()),
			},
			session: agent.id.clone(),
			cancellable: agent.cancellable && !status.settled(),
		}
	}

	/// The fold keys to open, outermost first, so call `id`'s card and its
	/// contents show: for the call and each call enclosing it, its card's key
	/// (the first read's id for a grouped read) and its agent nodes' keys
	/// (`<id>/agent`, or `<id>/<thread>` for a Codex collab call). Empty for
	/// an unknown call.
	pub fn reveal_folds(&self, id: &str) -> Vec<String> {
		let mut chain = Vec::new();
		let mut at = self.tool(id);
		while let Some(tool) = at
			&& chain.len() < 16
		{
			chain.push(tool);
			at = tool.parent.as_deref().and_then(|parent| self.tool(parent));
		}
		let mut keys = Vec::with_capacity(chain.len() * 2);
		for tool in chain.into_iter().rev() {
			keys.push(self.card_key(&tool.id).unwrap_or_else(|| tool.id.clone()));
			let threads = receiver_threads(tool);
			if threads.is_empty() {
				keys.push(format!("{}/agent", tool.id));
			} else {
				keys.extend(threads.iter().map(|thread| format!("{}/{thread}", tool.id)));
			}
		}
		keys
	}

	/// The fold key of the card drawing call `id`: a top-level read in a run
	/// of two or more draws in the run's card, keyed by its first read (see
	/// `view::transcript::tool_node`); any other call is its own card.
	pub(super) fn card_key(&self, id: &str) -> Option<String> {
		let loc = self.tools.get(id)?;
		let Slot::Block(i) = loc.slot else {
			return Some(id.to_owned());
		};
		let Entry::Turn(turn) = &self.items.get(loc.entry)?.entry else {
			return None;
		};
		let read = |b: &Block| matches!(b, Block::Tool(tool) if tool.groups_as_read());
		if !turn.blocks.get(i).is_some_and(read) {
			return Some(id.to_owned());
		}
		let start = turn.blocks[..i]
			.iter()
			.rposition(|b| !read(b))
			.map_or_default(|p| p + 1);
		let len = turn.blocks[start..].iter().take_while(|&b| read(b)).count();
		match &turn.blocks[start] {
			Block::Tool(first) if len > 1 => Some(first.id.clone()),
			_ => Some(id.to_owned()),
		}
	}

	/// How many subagents are running.
	pub fn running_subagents(&self) -> usize {
		self
			.agents
			.iter()
			.filter(|agent| {
				self
					.tool(&agent.call)
					.is_some_and(|tool| !tool.status.settled())
			})
			.count()
	}
}
