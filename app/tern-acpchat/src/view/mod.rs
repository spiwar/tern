//! Views: TSP nodes derived from the model.
//!
//! The transcript becomes the `main` region through [`Main`], which caches
//! each entry's blocks per revision (a turn lays out as several:
//! [`transcript::entry`]):
//!
//! ```text
//! let cx = Context { cwd: &cwd, now: now_ms(), terminal: &lookup, name, version, logo };
//! let view = View::new().main(main.nodes(&transcript, &cx)).dock(…);
//! ```
//!
//! - `cx.terminal(id)` returns a client terminal's `(output, exit, running)`
//!   (`Client::terminal`); call `Transcript::terminal_changed(id)` on
//!   `Event::Terminal` so the tool showing it rebuilds.
//! - `cx.now` is wall-clock ms (`transcript::now_ms`); running tools and
//!   thoughts send their `age` from it, Tern clocks them after.
//! - `cx.logo` is the blob id of the welcome logo: upload
//!   [`welcome::logo_svg`]'s bytes as `image/svg+xml`.
//! - Every user card offers Edit (`Action::Edit(index)`, the app rewinds to
//!   it).
//! - Handlers send `Msg::Transcript(Action)`: a tool fold
//!   (`Transcript::toggle`), the user card's Copy (`Transcript::user_text`,
//!   then OSC 52) and Edit, and card buttons.

pub mod dock;
mod news;
pub mod tools;
pub mod transcript;
mod tray;
pub mod welcome;

use std::path::Path;

use stencil_hash::HashMap;
use tern_sdk::ui::{self, Node, Span};

use crate::{
	model::{Attachment, CardAction, Entry},
	msg::Msg,
	transcript::{ChildPart, Cost, Item, Log, Observed, Transcript},
};

/// What a transcript node asks of the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
	/// The user folded or unfolded the tool node `key`.
	Toggle {
		/// The node's fold key (a `toolCallId`, `<toolCallId>/agent`,
		/// `plan-<entry id>`, `<compactionId>/compaction`, `<planId>/plan`,
		/// `news-<entry id>/<group index>`).
		key:       String,
		/// The new fold.
		collapsed: bool,
	},
	/// The user card at this entry index asked to copy its prompt.
	Copy(usize),
	/// The user card at this entry index asked to rewind to its prompt.
	Edit(usize),
	/// The turn footer's Copy: the reply of the turn entry with this id.
	CopyReply(u64),
	/// A button on a transcript card.
	Card(CardAction),
}

/// A client terminal's `(output, exit code, running)`, by terminal id.
pub type TerminalLookup<'a> = &'a dyn Fn(&str) -> Option<(String, Option<i32>, bool)>;

/// What entry views need from the app.
pub struct Context<'a> {
	/// The session's working directory (tool paths show relative to it).
	pub cwd:      &'a Path,
	/// Wall-clock ms.
	pub now:      u64,
	/// Client terminal output, for `terminal` tool content.
	pub terminal: TerminalLookup<'a>,
	/// The agent's name.
	pub name:     &'a str,
	/// The agent's version (`agentInfo.version`), or empty.
	pub version:  &'a str,
	/// The welcome logo's blob id.
	pub logo:     Option<&'a str>,
}

/// The `main` region's nodes, cached per entry revision.
#[derive(Default)]
pub struct Main {
	/// `(id, rev)` of the entry each of `blocks` was built from, in order.
	built:      Vec<(u64, u64)>,
	/// A child's assignment is context, not an editable prompt.
	assignment: Option<Node<Msg>>,
	/// The launch turn and child-local folds that built the native view.
	native:     Option<(u64, u64)>,
	/// Each entry's blocks, in transcript order.
	blocks:     Vec<Vec<Node<Msg>>>,
	/// The `main` root over `blocks`, rebuilt only when one of them changes.
	root:       Option<Node<Msg>>,
	/// The name, version and logo the welcome card was built with.
	welcome:    Option<(String, String, Option<String>)>,
	/// Entries built by the last [`Main::nodes`].
	#[cfg(test)]
	rebuilt:    usize,
}

impl Main {
	/// An empty cache.
	pub fn new() -> Self {
		Self::default()
	}

	/// The observed child's conversation starts with its read-only assignment.
	pub(crate) fn child(child: Observed<'_>) -> Self {
		let assignment = (matches!(child.log, Log::Local(_)) && !child.prompt.is_empty())
			.then(|| assignment("assignment", child.prompt));
		Self { assignment, ..Self::default() }
	}

	/// Native ACP tools stay in their enclosing turn. Resolve them in
	/// chronological order here without cloning their payloads into a second
	/// log.
	pub fn child_nodes(&mut self, agent: Observed<'_>, cx: &Context<'_>) -> Node<Msg> {
		let stream = match agent.log {
			Log::Local(log) => return self.nodes(log, cx),
			Log::Native(stream) => stream,
		};
		let stamp = (agent.rev, stream.rev);
		if self.native == Some(stamp)
			&& let Some(root) = &self.root
		{
			return root.clone();
		}
		let tools = tools::Cx { view: cx, transcript: agent.parent, folds: &stream.folds };
		let mut nodes = Vec::new();
		if !agent.prompt.is_empty() {
			nodes.push(assignment("assignment", agent.prompt));
		}
		let running = !agent.tool.status.settled();
		let mut parts = agent.parts().enumerate().peekable();
		while let Some((i, part)) = parts.next() {
			nodes.push(match part {
				ChildPart::Prompt(text) => assignment(&format!("prompt:{i}"), text),
				ChildPart::Call(call) => tools::node(call, &tools),
				ChildPart::Reply(text) => reply(i).child(ui::md(text).key("text")).into(),
				ChildPart::Thought { text, started, took } => {
					let live = running && parts.peek().is_none();
					let id = format!("main.reply:{i}.thought");
					let thought = transcript::thinking(text, started, took, live, &id, "thought", cx);
					// The answer to a thought is in its reply, as in the main chat.
					let answer =
						|(_, part): &(usize, ChildPart<'_>)| matches!(part, ChildPart::Reply(_));
					let mut reply = reply(i).prop("at", started).child(thought);
					if let Some((_, ChildPart::Reply(text))) = parts.next_if(answer) {
						reply = reply.child(ui::md(text).key("text"));
					}
					reply.into()
				},
			});
		}
		if nodes.is_empty() {
			nodes.push(
				ui::md(stencil_i18n::tr!("overlays_roster.no_output_yet").into_owned())
					.key("waiting")
					.tone("muted")
					.into(),
			);
		}
		let root = Node::from(nodes);
		self.native = Some(stamp);
		self.root = Some(root.clone());
		root
	}

	/// The `main` root: a `col` of every entry's blocks, keyed from `e<id>`.
	/// Entries whose revision didn't move reuse their last blocks, the
	/// welcome card while the agent's name, version and logo stay; when no
	/// entry moved, the last root is returned as is.
	pub fn nodes(&mut self, transcript: &Transcript, cx: &Context<'_>) -> Node<Msg> {
		#[cfg(test)]
		{
			self.rebuilt = 0;
		}
		let relabelled = self.welcome.as_ref().is_none_or(|(name, version, logo)| {
			(name.as_str(), version.as_str(), logo.as_deref()) != (cx.name, cx.version, cx.logo)
		});
		if relabelled {
			self.welcome =
				Some((cx.name.to_owned(), cx.version.to_owned(), cx.logo.map(str::to_owned)));
		}
		let stale = |item: &Item, rev: u64| {
			rev != item.rev || (relabelled && matches!(item.entry, Entry::Welcome))
		};
		let items = transcript.items();
		let same = self.built.len() == items.len()
			&& self
				.built
				.iter()
				.zip(items)
				.all(|(&(id, _), item)| id == item.id);
		let mut changed = !same;
		if same {
			for (index, item) in items.iter().enumerate() {
				if stale(item, self.built[index].1) {
					#[cfg(test)]
					{
						self.rebuilt += 1;
					}
					self.blocks[index] = entry_blocks(transcript, index, item, cx);
					self.built[index].1 = item.rev;
					changed = true;
				}
			}
		} else {
			let mut old: HashMap<u64, (u64, Vec<Node<Msg>>)> = self
				.built
				.drain(..)
				.zip(self.blocks.drain(..))
				.map(|((id, rev), blocks)| (id, (rev, blocks)))
				.collect();
			for (index, item) in items.iter().enumerate() {
				let blocks = match old.remove(&item.id) {
					Some((rev, blocks)) if !stale(item, rev) => blocks,
					_ => {
						#[cfg(test)]
						{
							self.rebuilt += 1;
						}
						entry_blocks(transcript, index, item, cx)
					},
				};
				self.built.push((item.id, item.rev));
				self.blocks.push(blocks);
			}
		}
		match &self.root {
			Some(root) if !changed => root.clone(),
			_ => {
				let root = Node::from(
					self
						.assignment
						.iter()
						.chain(self.blocks.iter().flatten())
						.cloned()
						.collect::<Vec<_>>(),
				);
				self.root = Some(root.clone());
				root
			},
		}
	}
}

/// The column of a child's reply that starts with its part `i`.
fn reply(i: usize) -> ui::Col<Msg> {
	ui::col().key(format!("reply:{i}")).role("omp.assistant")
}

/// An assignment is a message to the child, never a rewind point of the parent.
fn assignment(key: &str, text: &str) -> Node<Msg> {
	ui::card()
		.key(key)
		.role("omp.user")
		.tone("user")
		.child(ui::md(text).key("body"))
		.into()
}

/// The blocks of `item`, entry `index`, keyed from `e<id>`.
fn entry_blocks(
	transcript: &Transcript,
	index: usize,
	item: &Item,
	cx: &Context<'_>,
) -> Vec<Node<Msg>> {
	transcript::entry(transcript, index, item, &format!("e{}", item.id), cx)
}

/// `12s`, `3m 05s`, `1h 02m`: a duration as omp's turn footers write it.
pub fn duration(ms: u64) -> String {
	if ms < 1000 {
		return format!("{ms}ms");
	}
	let tenths = (ms + 50) / 100;
	if tenths < 600 {
		return if tenths < 100 {
			format!("{}.{}s", tenths / 10, tenths % 10)
		} else {
			format!("{}s", (tenths + 5) / 10)
		};
	}
	let s = (ms + 500) / 1000;
	let m = s / 60;
	if m < 60 {
		return format!("{m}m {:02}s", s % 60);
	}
	format!("{}h {:02}m", m / 60, m % 60)
}

/// `1.2K`, `34K`, `1.1M`.
pub fn compact(n: u64) -> String {
	/// `n / unit` with one decimal below 10 (`.0` dropped), else rounded.
	fn scaled(n: u64, unit: u64, suffix: char) -> String {
		let tenths = (n * 10 + unit / 2) / unit;
		if tenths < 100 {
			if tenths.is_multiple_of(10) {
				format!("{}{suffix}", tenths / 10)
			} else {
				format!("{}.{}{suffix}", tenths / 10, tenths % 10)
			}
		} else {
			format!("{}{suffix}", (n + unit / 2) / unit)
		}
	}
	match n {
		0..1000 => n.to_string(),
		1000..1_000_000 => scaled(n, 1000, 'K'),
		_ => scaled(n, 1_000_000, 'M'),
	}
}

/// An amount of money with its currency: `$0.42`, `€0.42`, `£0.42`; other
/// currencies after the amount (`0.42 CHF`). An empty currency is dollars.
pub fn money(cost: &Cost) -> String {
	let amount = cost.amount;
	let code = cost.currency.trim();
	let symbol = match code.to_ascii_uppercase().as_str() {
		"" | "USD" => Some('$'),
		"EUR" => Some('€'),
		"GBP" => Some('£'),
		_ => None,
	};
	match symbol {
		Some(symbol) => format!("{symbol}{amount:.2}"),
		None => format!("{amount:.2} {code}"),
	}
}

/// `512 B`, `1.2 KB`, `34 MB`: a byte count.
pub fn bytes(n: u64) -> String {
	match n {
		0..1024 => format!("{n} B"),
		1024..1_048_576 => scaled_bytes(n, 1024, "KB"),
		1_048_576..1_073_741_824 => scaled_bytes(n, 1_048_576, "MB"),
		_ => scaled_bytes(n, 1_073_741_824, "GB"),
	}
}

/// `n / unit` with one decimal below 10, else rounded, then `suffix`.
fn scaled_bytes(n: u64, unit: u64, suffix: &str) -> String {
	let tenths = (n * 10 + unit / 2) / unit;
	if tenths < 100 {
		format!("{}.{} {suffix}", tenths / 10, tenths % 10)
	} else {
		format!("{} {suffix}", (n + unit / 2) / unit)
	}
}

/// An attachment chip (role `omp.attachment`, key `key`): a file icon, the
/// name linking to its URI, its type and size muted after it.
pub fn attachment(a: &Attachment, key: String) -> Node<Msg> {
	if let Some(mime) = &a.mime
		&& let Some(kind) = stencil_filetype::FileType::from_mime(mime)
		&& crate::composer::media_kind(kind).is_some()
	{
		let mut chip = ui::attachment(a.name.as_str())
			.key(key)
			.role("omp.attachment")
			.prop("mime", mime)
			.prop("size", a.size);
		if !a.uri.is_empty() {
			chip = chip.prop("href", a.uri.as_str());
		}
		return chip.into();
	}
	let mut detail = Vec::with_capacity(2);
	if let Some(mime) = a.mime.as_deref().filter(|m| !m.is_empty()) {
		detail.push(mime.to_owned());
	}
	if let Some(size) = a.size {
		detail.push(bytes(size));
	}
	let mut row = ui::row()
		.key(key)
		.role("omp.attachment")
		.gap("xs")
		.align("center")
		.title(a.uri.as_str())
		.child(ui::icon("file").key("icon"))
		.child(
			ui::text(Span::new(a.name.as_str()).href(a.uri.as_str()))
				.key("name")
				.truncate("end"),
		);
	if !detail.is_empty() {
		row = row.child(ui::text(Span::new(detail.join(" · ")).style("muted")).key("detail"));
	}
	row.into()
}

/// `1,234,567`.
pub fn grouped(n: u64) -> String {
	let digits = n.to_string();
	let mut out = String::with_capacity(digits.len() + digits.len() / 3);
	for (i, c) in digits.chars().enumerate() {
		if i > 0 && (digits.len() - i).is_multiple_of(3) {
			out.push(',');
		}
		out.push(c);
	}
	out
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use serde_json::json;
	use stencil_acp::acp;

	use super::{Context, Main};
	use crate::transcript::{End, Transcript};

	#[test]
	fn a_streamed_chunk_rebuilds_only_the_live_turn() {
		let mut t = Transcript::new();
		for turn in 0..250 {
			t.submit(format!("question {turn}"), 0, turn * 10);
			t.end_turn(End::Response(json!({"stopReason": "end_turn"})), turn * 10 + 5);
		}
		t.submit("last", 0, 5_000);
		let lookup = |_: &str| None;
		let cx = Context {
			cwd:      Path::new("/work/app"),
			now:      6_000,
			terminal: &lookup,
			name:     "Agent",
			version:  "",
			logo:     None,
		};
		let mut main = Main::new();
		let entries = main.nodes(&t, &cx).child_nodes().len();
		assert_eq!(entries, t.items().len());
		assert_eq!(main.rebuilt, entries, "the first view builds every entry");
		main.nodes(&t, &cx);
		assert_eq!(main.rebuilt, 0, "an unchanged transcript rebuilds nothing");
		for (now, text) in [(5_100, "Parser "), (5_200, "looks fine.")] {
			let chunk: acp::SessionUpdate = serde_json::from_value(json!({
				"sessionUpdate": "agent_message_chunk",
				"content": {"type": "text", "text": text},
			}))
			.expect("an agent chunk");
			t.apply(chunk, now, &mut |_, _| None);
			let root = main.nodes(&t, &cx);
			assert_eq!(main.rebuilt, 1, "a streamed chunk rebuilds only the live turn");
			assert_eq!(root.child_nodes().len(), entries);
		}
	}
}
