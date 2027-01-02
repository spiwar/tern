//! Folds ACP session updates into the structured transcript (`model.rs`).
//!
//! One live turn at a time: [`Transcript::submit_user`] pushes the user's
//! prompt and opens it (ACP doesn't echo live prompts), [`Transcript::apply`]
//! lands each `session/update` in it, and [`Transcript::end_turn`] closes it
//! from the `session/prompt` answer. Updates arriving with no live turn (a
//! `session/load` replay, agent-initiated output) go into a turn created as
//! done.
//!
//! API, for the controller:
//! - entries: [`Transcript::push`], [`Transcript::update`] (mutate one in
//!   place), [`Transcript::clear`], and the shorthands [`Transcript::notice`],
//!   [`Transcript::error`]; read with [`Transcript::get`];
//! - turns: `submit_user(user)`, `apply(update, now, &mut blob) -> Effect`,
//!   `end_turn(End, now)`, `working()` (the live plan's `in_progress` entry);
//! - session state the updates carry is in the public [`Transcript::session`]
//!   ([`Session`]: commands, mode, config options, usage, rate limit, title);
//!   `apply`'s [`Effect`] names what changed (`Effect::Title` → OSC 2);
//! - view state: `terminal_changed(id)` and `toggle(key, collapsed)` bump the
//!   containing entry's revision; `fold(key)` reads a toggle back;
//! - text: `last_assistant_text()` (`/copy`), `user_text(index)` (the user
//!   card's Copy), `tool_title(id)` (a permission request's tool);
//! - calls: `tool(id)` finds any call, top-level or nested;
//! - subagents: a call whose `_meta.claudeCode.parentToolUseId` names a known
//!   call becomes its child (in `Turn::nested`, listed in the parent's
//!   `Tool::children`, never a block); message and thought chunks with that
//!   `_meta` go to the parent's `Tool::said` / `Tool::thought`. Codex runs a
//!   collab agent in its own thread: `apply_thread(thread, update, …)` lands
//!   that thread's updates under the collab call that named it in
//!   `rawInput.receiverThreadIds` (`false`: no call claims the thread);
//! - native subagents (`subagent(owner, update, now)`): a spawn draws as a
//!   synthetic `task` call keyed by the child's session id and claims that
//!   thread, so `apply_thread(child, …)` lands the child's calls and text under
//!   it (a Codex collab call never re-claims it); a final state settles the
//!   call and drops the child's later updates; `subagents()` is the roster
//!   (depth-first: each subagent right after its owner);
//! - schema subagents: `subagent_update` (seen on the owner's session, so
//!   through `apply` for the open session's children and `apply_thread(owner,
//!   …)` for a subagent's) announces or patches the same synthetic card (one
//!   per child, whichever path announced it); its `state` sets the card's,
//!   `capabilities.cancel` makes the roster row cancellable; an idle child
//!   stays open. `session_message` / `session_message_chunk` land on the card
//!   of the subagent they were sent to (its prompt) or by (what it said);
//! - plans by id: `plan_update` is one [`Block::PlanDoc`] per `planId`,
//!   replaced in place (fold key `<planId>/plan`; a local `file://` plan is
//!   read when the update arrives), `plan_removed` hides it; the v1 `plan`
//!   stays the turn's checklist, and so do Antigravity's `update_steps` calls
//!   (`ext::steps`; no card of their own);
//! - fork points: `fork_point(index)` names the turn's last assistant message
//!   (`messageId`, text fingerprint, occurrence) for `session/fork`;
//!   `cursor(cursor)` notes a position the agent announced for it;
//!   `rewind_point(index, …)` picks where to go on before a prompt;
//! - rewinds without a fork: `rewind_context(carry)` is what a new session's
//!   first prompt brings from the entries kept (`transcript/context.rs`), and
//!   `keep_files(sent)` the attachments it needs for that;
//! - steering: `steer_user(user)` splits the live turn at a user card; the part
//!   before stays a segment whose calls still update, `end_turn` settles every
//!   segment and the footer sits on the last; `retract` takes back the whole
//!   submission (its prompt, steers and segments);
//! - reveal: `reveal_folds(id)` names the folds to open so call `id` shows;
//! - `notice` and `compaction_update` / `compaction_summary_chunk` become
//!   [`Block::Notice`] / [`Block::Compaction`] blocks (a compaction's fold key
//!   is `<compactionId>/compaction`);
//! - `tool_call_update` is a PATCH: absent fields keep their value; `_meta`
//!   merges into `Tool::meta` (top-level keys replace, `claudeCode` merges by
//!   key);
//! - message ids: a text, thought or replayed user chunk whose `messageId`
//!   differs from the one its block (card) started with starts a new one;
//!   chunks without an id append as before;
//! - replays keep their content: a replayed prompt's images upload (the card's
//!   thumbnails), its resource links and embedded resources become chips; a
//!   blob resource anywhere is an attachment chip; content whose
//!   `annotations.audience` is only `assistant` is dropped;
//! - a live read of a local image file shows the file, not the re-encoded copy
//!   the agent sent the model (when Tern draws it); a replay shows the copy, as
//!   the file may have changed since;
//! - Cursor's notifications draw as calls keyed by their `toolCallId`: `todos`
//!   (a todo card, merged by todo id), `cursor_task` (an agent card),
//!   `generated_image` (the image, else its path), `cursor_plan` /
//!   `cursor_plan_outcome` (a plan card, pending until answered);
//! - agent-initiated turns (Qwen's `_qwencode/start_turn`): `agent_turn` opens
//!   a live turn labelled by its source, `end_agent_turn` ends it; a submit
//!   ends it first;
//! - vendor `_meta`: fast-agent's `parentToolCallId` nests a call like Claude's
//!   `parentToolUseId`, its `status_line` sets the turn's footer line; Codex's
//!   `_meta.codex` on `session_info_update` turns `error` (deduped), `closed`
//!   and `archived` into notices.
//!
//! Every mutation bumps the changed entry's `rev`; `view::Main` caches built
//! nodes per entry and rebuilds only entries whose `rev` moved. Times are
//! wall-clock milliseconds passed in as `now` (see [`now_ms`]).

use std::{
	collections::{HashMap, HashSet},
	fmt::Write as _,
	io::Read as _,
	path::{Path, PathBuf},
	time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use stencil_acp::{
	acp,
	ext::{self, Anchor, Cut, Quota, RateLimit, Subagent, SubagentState, cursor},
};
use stencil_filetype::FileType;
use stencil_image::Format;

use crate::model::{
	Aside, Attachment, Block, CardAction, Compaction, CompactionStatus, Entry, Failure, Notice,
	PlanBody, PlanDoc, Thinking, Tokens, Tone, Tool, ToolStatus, Turn, TurnStatus, User,
	assistant_only, meta_name, meta_parent,
};

mod context;
mod past;
mod plans;
mod relays;
mod subagents;
pub use context::Carry;
pub use subagents::{ChildPart, Log, Observed};
#[cfg(test)]
mod tests;
mod tools;

/// How many cards draw around a call at most. Agents nest calls as deep as
/// they like; calls past this list side by side in the innermost card, so
/// drawing them stays within the stack and the surface's depth limit.
pub const MAX_NESTING: usize = 16;

/// Where a tool call lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Loc {
	/// The entry (a turn).
	entry: usize,
	/// Where in the turn.
	slot:  Slot,
}

/// A call's place in its turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
	/// `Turn::blocks[i]`.
	Block(usize),
	/// `Turn::nested[i]`.
	Nested(usize),
}

/// The call at `slot` of `turn`.
fn slot_mut(turn: &mut Turn, slot: Slot) -> Option<&mut Tool> {
	match slot {
		Slot::Block(i) => match turn.blocks.get_mut(i)? {
			Block::Tool(tool) => Some(tool),
			_ => None,
		},
		Slot::Nested(i) => turn.nested.get_mut(i),
	}
}

/// Wall-clock milliseconds since the Unix epoch (the `now` every method
/// takes).
pub fn now_ms() -> u64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_or_default(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// One entry with its identity and revision.
#[derive(Debug)]
pub struct Item {
	/// Unique within the transcript (the node key is `e<id>`).
	pub id:    u64,
	/// Bumped on every change to the entry.
	pub rev:   u64,
	/// The entry.
	pub entry: Entry,
}

/// An amount of money (`usage_update.cost`), shown by `view::money`.
#[derive(Clone, Debug, PartialEq)]
pub struct Cost {
	/// The amount.
	pub amount:   f64,
	/// Its ISO 4217 currency code (`USD`, `EUR`).
	pub currency: String,
}

/// The session's context window (`usage_update`).
#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
	/// Tokens in context.
	pub used: u64,
	/// The context window, up to where the agent compacts by itself if it says
	/// so ([`ext::auto_compact_threshold`]).
	pub size: u64,
}

/// Session-level state the updates carry.
#[derive(Clone, Debug, Default)]
pub struct Session {
	/// `available_commands_update`.
	pub commands: Vec<acp::AvailableCommand>,
	/// The current mode id (`current_mode_update`).
	pub mode:     Option<String>,
	/// `config_option_update` (the whole set).
	pub config:   Vec<acp::SessionConfigOption>,
	/// `usage_update`.
	pub usage:    Option<Usage>,
	/// A result can report the total before the first context reading.
	pub cost:     Option<Cost>,
	/// `session_info_update.title`.
	pub title:    Option<String>,
	/// Plan windows arrive one at a time, independently of context usage.
	pub limits:   Limits,
}

/// The account's usage limits the dock shows: the plan's 5-hour and weekly
/// windows, and one other limit close to its cap.
#[derive(Clone, Debug, Default)]
pub struct Limits {
	pub five_hour: Option<RateLimit>,
	pub seven_day: Option<RateLimit>,
	/// The other limit near or at its cap, e.g. a model-specific cap.
	pub other:     Option<RateLimit>,
}

impl Limits {
	/// A legacy `_claude/rateLimit` event. An update without a utilization
	/// keeps the shown one while the window hasn't reset.
	fn update(&mut self, mut limit: RateLimit) {
		let slot = match limit.window.as_deref() {
			Some("five_hour") => &mut self.five_hour,
			Some("seven_day") => &mut self.seven_day,
			_ => &mut self.other,
		};
		if limit.utilization.is_none()
			&& limit.resets_at.is_some()
			&& let Some(old) = slot
			&& old.window == limit.window
			&& old.resets_at == limit.resets_at
		{
			limit.utilization = old.utilization;
		}
		*slot = Some(limit);
	}

	/// Limits from the agent's quota snapshot (`quota/status`,
	/// `quota/status_update`).
	///
	/// The plan's 5-hour and weekly windows come from the `plan` pool, else
	/// the pool with a `PT5H` meter, in display order: the plan lists only
	/// the windows it has readings for, so after its 5-hour window resets it
	/// can hold its week alone. A `P7D` meter of another pool is a model's
	/// weekly limit, never the plan's week. The other limit is the first
	/// remaining meter [`near_limit`].
	pub fn from_quota(status: &ext::QuotaStatus) -> Self {
		let mut limits = Self::default();
		let plan = status
			.pools
			.iter()
			.position(|pool| pool.id.as_deref() == Some("plan"))
			.or_else(|| {
				status.pools.iter().position(|pool| {
					pool
						.meters
						.iter()
						.any(|m| m.window.as_deref() == Some("PT5H"))
				})
			});
		for (index, pool) in status.pools.iter().enumerate() {
			let plan = plan == Some(index);
			for meter in &pool.meters {
				let limit = quota_limit(pool, meter);
				if plan && meter.window.as_deref() == Some("PT5H") && limits.five_hour.is_none() {
					limits.five_hour = Some(limit);
				} else if plan && meter.window.as_deref() == Some("P7D") && limits.seven_day.is_none() {
					limits.seven_day = Some(limit);
				} else if limits.other.is_none() && near_limit(&limit) {
					limits.other = Some(limit);
				}
			}
		}
		limits
	}
}

/// A quota meter as a rate limit. A meter without a status is under its
/// limit; it is named after its pool (`Opus weekly`), else its own label.
fn quota_limit(pool: &ext::QuotaPool, meter: &ext::QuotaMeter) -> RateLimit {
	RateLimit {
		status:      meter.status.unwrap_or(ext::LimitStatus::Allowed),
		window:      pool.label.clone().or_else(|| meter.label.clone()),
		utilization: meter.used_percent.map(|percent| percent / 100.0),
		resets_at:   meter.resets_at,
	}
}

/// Whether `limit` is worth a warning: near its cap (`allowed_warning`, or
/// at least 80% used) or over it.
pub fn near_limit(limit: &RateLimit) -> bool {
	limit.status != ext::LimitStatus::Allowed || limit.utilization.is_some_and(|u| u >= 0.8)
}

/// One subagent of the roster ([`Transcript::subagents`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentRow {
	/// Its card's call id (for `view::transcript::tool_node`).
	pub id:          String,
	/// Its display name.
	pub name:        String,
	/// What it was asked to do.
	pub task:        String,
	/// Where it stands.
	pub status:      ToolStatus,
	/// When it spawned (wall-clock ms).
	pub started:     u64,
	/// How long it ran, once settled (ms).
	pub took:        Option<u64>,
	/// How many calls it made (not counting its own subagents).
	pub tools:       usize,
	/// How deep it nests: 0 for the open session's own subagents.
	pub depth:       usize,
	/// What it has said so far.
	pub output:      String,
	/// Its session id (what `session/cancel` names).
	pub session:     String,
	/// The agent lets the client stop its current work
	/// (`subagent_update.capabilities.cancel`) and it hasn't settled.
	pub cancellable: bool,
}

/// A native subagent's synthetic call or an observed Antigravity launch.
#[derive(Debug)]
struct Agent {
	/// The child's transcript, in presentation order.
	log:         Log,
	/// Disambiguates missing, reserved or repeated names in the switcher.
	alias:       Option<String>,
	/// Its session id: the thread its updates arrive on.
	id:          String,
	/// Its card's call id (the session id, `<id>#<n>` for a re-spawn).
	call:        String,
	/// The owner's card call id (`None`: the open session's own).
	owner:       Option<String>,
	/// Its display name.
	name:        String,
	/// What it was asked to do.
	task:        String,
	/// How deep it nests (0: the open session's own).
	depth:       usize,
	/// Its final state, once the private path reported one (the schema's
	/// `idle` doesn't end a child: it can be messaged again).
	state:       Option<SubagentState>,
	/// `capabilities.cancel` was given: the client may stop its work.
	cancellable: bool,
	/// A message to it (`session_message`) set its card's prompt; the
	/// description no longer does.
	prompted:    bool,
}

/// A message between sessions (`session_message`,
/// `session_message_chunk`) as it landed on a subagent's card.
#[derive(Clone, Debug)]
struct Relay {
	/// The card's call id.
	call:     String,
	/// Sent to the subagent (its prompt), else sent by it (what it said).
	to_child: bool,
	/// Its text so far.
	text:     String,
}

/// What a `session_message` or `session_message_chunk` does to its message's
/// text.
enum RelayText {
	/// Upsert without content: unchanged.
	Keep,
	/// Upsert with content (empty: cleared).
	Replace(String),
	/// A chunk.
	Append(String),
}

impl RelayText {
	/// Applies this to the message's `text`.
	fn apply(self, text: &mut String) {
		match self {
			Self::Keep => {},
			Self::Replace(new) => *text = new,
			Self::Append(more) => text.push_str(&more),
		}
	}
}

/// Where a copy of the session cut after a turn ends
/// (`Transcript::fork_point`): the fields of
/// `session/fork._meta.jetbrains.air.fork`.
///
/// Claude resolves `message_id` against its assistant message ids
/// (`msg_…`, the `messageId` its chunks carry), falling back to the
/// fingerprint of the message group's text and its occurrence; Codex resolves
/// it against the item ids of its turns (its agent message chunks carry the
/// item id) and forks after the turn holding it, falling back to the
/// fingerprint of an agent message's text. Antigravity resolves only the id
/// (`step-<n>`) and forks after the turn holding it. All read the same id: the
/// `messageId` of the turn's last text block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForkPoint {
	/// The assistant message's `messageId`.
	pub message_id:  String,
	/// `sha256:<hex>` of the message's full text.
	pub fingerprint: Option<String>,
	/// Which message with that text it is, counting from the transcript's
	/// start (1-based).
	pub occurrence:  Option<u32>,
}

/// Where a copy of the session ends that goes on from right before a prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fork {
	/// At the cursor with this id, which the agent announced there.
	Cursor(String),
	/// After this answer, or the turn holding it ([`Cut`]).
	Answer(ForkPoint),
	/// After the turn that the user message with this id started.
	Prompt(String),
}

/// Where rewinding to a prompt (`Transcript::rewind_point`) takes the
/// session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rewind {
	/// Before the first prompt: a new session.
	Start,
	/// A fresh session with this many earlier entries as context.
	WithContext(usize),
	/// A copy of the session cut right before the prompt.
	At(Fork),
}

/// What an applied update changed outside the entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
	/// Only entries (or nothing).
	Entries,
	/// [`Session::commands`].
	Commands,
	/// [`Session::mode`].
	Mode,
	/// [`Session::config`].
	Config,
	/// [`Session::usage`].
	Usage,
	/// [`Session::title`].
	Title,
}

/// How a turn ended.
#[derive(Clone, Debug)]
pub enum End {
	/// `session/prompt` answered: the response as sent (its `usage` is read
	/// from the JSON; the schema crate gates the field).
	Response(Value),
	/// `session/prompt` failed.
	Failed {
		/// The JSON-RPC code.
		code:    i64,
		/// Its message.
		message: String,
	},
	/// Abandoned without an answer (the agent exited, a new session).
	Interrupted,
	/// Interrupted to send a queued prompt: ends without an abort error,
	/// settling open tool calls as cancelled.
	Preempted(Option<Value>),
}

/// Per-conversation fold choices. A child view and the inline parent card
/// can show the same call without changing each other's folds.
#[derive(Debug, Default)]
pub struct Folds {
	overrides: HashMap<String, bool>,
	expanded:  bool,
}

impl Folds {
	/// The user's override, or the state set by Expand all.
	pub fn get(&self, key: &str) -> Option<bool> {
		self
			.overrides
			.get(key)
			.copied()
			.or_else(|| self.expanded.then_some(false))
	}

	fn expand_all(&mut self) -> bool {
		self.expanded = !self.expanded;
		self.overrides.clear();
		self.expanded
	}
}

/// The ordered entries of one chat plus the reducer that grows them.
#[derive(Debug, Default)]
pub struct Transcript {
	/// The entries, in order.
	items:         Vec<Item>,
	/// The next entry id.
	next:          u64,
	/// The prefix the first edited prompt must bring to a fresh session.
	rewind_prefix: usize,
	/// The records such a prompt brought to this session, as its replay told:
	/// their conversation is on no entry.
	prior:         String,
	/// The open session's first entry. Those before it were kept from one it
	/// replaced: it doesn't hold their messages, and may use their ids again
	/// (Antigravity's count its steps).
	session_start: usize,
	/// The streaming turn's index.
	live:          Option<usize>,
	/// The live turn's earlier segments (entry indices, oldest first): each
	/// steer closes the live segment and opens the next after its user card.
	segments:      Vec<usize>,
	/// The live submission's user entry (its index): where it starts.
	submission:    Option<usize>,
	/// Where each tool call is.
	tools:         HashMap<String, Loc>,
	/// Running shell calls in display order. Never populated by history replay.
	jobs:          Vec<String>,
	/// Threads (Codex collab threads, subagent sessions) → the call their
	/// updates land under.
	threads:       HashMap<String, String>,
	/// Where each compaction is, by `compactionId`.
	compactions:   HashMap<String, Loc>,
	/// Where each plan document is, by `planId`.
	plans:         HashMap<String, Loc>,
	/// Inter-session messages, by (the session they were seen on, empty for
	/// the open one; `messageId`).
	relays:        HashMap<(String, String), Relay>,
	/// The text of messages streamed before the `session_message` that
	/// places them, keyed as `relays`.
	unplaced:      HashMap<(String, String), String>,
	/// The subagents spawned, in spawn order.
	agents:        Vec<Agent>,
	/// Fold choices in the main conversation.
	pub folds:     Folds,
	/// The session's cost when the live turn started.
	cost_at_start: Option<f64>,
	/// The live turn is agent-initiated ([`Transcript::agent_turn`]).
	agent_live:    bool,
	/// The last Codex error notice (`_meta.codex.error`), to drop repeats.
	codex_error:   Option<String>,
	/// Codex said the thread closed (noticed once).
	codex_closed:  bool,
	/// Codex said the thread was archived (noticed once).
	codex_archive: bool,
	/// Session-level state the updates carry.
	pub session:   Session,
	/// The pictures this Antigravity subagent's calls looked at, by call, until
	/// its transcript opens ([`Transcript::show_pictures`]).
	pub pictures:  Vec<(String, PathBuf)>,
}

impl Transcript {
	/// An empty transcript.
	pub fn new() -> Self {
		Self::default()
	}

	/// The entries with their ids and revisions.
	pub fn items(&self) -> &[Item] {
		&self.items
	}

	/// Entry `index`.
	pub fn get(&self, index: usize) -> Option<&Entry> {
		self.items.get(index).map(|i| &i.entry)
	}

	/// Appends an entry; returns its index.
	pub fn push(&mut self, entry: Entry) -> usize {
		let id = self.next;
		self.next += 1;
		self.items.push(Item { id, rev: 0, entry });
		self.items.len() - 1
	}

	/// Whether neither the conversation has begun nor release notes show:
	/// Tern may still seat the composer in the middle of the pane, and the
	/// first such entry moves it down.
	pub fn opening(&self) -> bool {
		!self.items.iter().any(|item| {
			matches!(
				item.entry,
				Entry::User(_) | Entry::Turn(_) | Entry::News(Some(_)) | Entry::Aside(_)
			)
		})
	}

	/// Places `entry` after the welcome card (first without one), unless the
	/// conversation has begun (nothing in it may move) or release notes show
	/// already ([`Transcript::opening`]). Whether it did.
	pub fn introduce(&mut self, entry: Entry) -> bool {
		if !self.opening() {
			return false;
		}
		let index = self
			.items
			.iter()
			.position(|item| matches!(item.entry, Entry::Welcome))
			.map_or(0, |welcome| welcome + 1);
		self.insert(index, entry);
		true
	}

	/// Appends the card of `notes`, in place of the one shown before.
	pub fn show_news(&mut self, notes: stencil_acp::news::Notes) {
		for item in &mut self.items {
			if let Entry::News(shown @ Some(_)) = &mut item.entry {
				*shown = None;
				item.rev += 1;
			}
		}
		self.push(Entry::News(Some(notes)));
	}

	/// Appends the note of side question `question`; its entry id.
	pub fn push_aside(&mut self, question: String) -> u64 {
		let index = self.push(Entry::Aside(Box::new(Aside::new(question))));
		self.items[index].id
	}

	/// The side question whose note has entry id `id`.
	pub fn aside(&self, id: u64) -> Option<&Aside> {
		self.items.iter().rev().find_map(|item| match &item.entry {
			Entry::Aside(aside) if item.id == id => Some(&**aside),
			_ => None,
		})
	}

	/// Changes the side question whose note has entry id `id`, if it is still
	/// here.
	pub fn with_aside(&mut self, id: u64, f: impl FnOnce(&mut Aside)) {
		if let Some(item) = self.items.iter_mut().rev().find(|item| item.id == id)
			&& let Entry::Aside(aside) = &mut item.entry
		{
			f(aside);
			item.rev += 1;
		}
	}

	/// Changes entry `index` in place (a setup card's progress).
	pub fn update(&mut self, index: usize, f: impl FnOnce(&mut Entry)) {
		if let Some(item) = self.items.get_mut(index) {
			f(&mut item.entry);
			item.rev += 1;
		}
	}

	/// A fresh conversation. Keep agent settings (including updates sent
	/// before `session/new` answered), but not the old title or usage.
	pub fn start_session(&mut self, keep: usize) {
		if keep != 0 {
			self.forget_observed();
		}
		self.reset(keep);
		self.session.title = None;
		self.session.usage = None;
		self.session.cost = None;
		if keep == 0 {
			self.push(Entry::Welcome);
		}
	}

	/// The prefix belongs only to the new session it was created for.
	/// A session switch without replay can leave those entries on screen.
	pub fn forget_rewind_context(&mut self) {
		self.rewind_prefix = 0;
	}

	/// Drops every entry and the session's turn state (not [`Session`]).
	pub fn clear(&mut self) {
		self.reset(0);
	}

	/// Sets the entries aside for a `session/load` that replays the
	/// conversation from empty, leaving this as [`Transcript::clear`] would;
	/// [`Transcript::put_back`] restores them should the load fail.
	pub fn set_aside(&mut self) -> Self {
		let replay = Self { next: self.next, session: self.session.clone(), ..Self::default() };
		std::mem::replace(self, replay)
	}

	/// Puts back the entries [`Transcript::set_aside`] took, dropping what
	/// replayed since. Entry ids keep counting, so none comes back reused.
	pub fn put_back(&mut self, kept: Self) {
		let next = self.next;
		*self = kept;
		self.next = next;
	}

	fn reset(&mut self, keep: usize) {
		if keep == 0 {
			self.prior.clear();
		}
		self.items.truncate(keep);
		self.rewind_prefix = self.items.len();
		self.session_start = self.items.len();
		self.live = None;
		self.segments.clear();
		self.submission = None;
		self.tools.retain(|_, loc| loc.entry < keep);
		self.jobs.clear();
		self.threads.clear();
		self.compactions.retain(|_, loc| loc.entry < keep);
		self.plans.retain(|_, loc| loc.entry < keep);
		self.relays.clear();
		self.unplaced.clear();
		self.agents.clear();
		self.folds.overrides.clear();
		self.folds.expanded = false;
		self.agent_live = false;
		self.codex_error = None;
		self.codex_closed = false;
		self.codex_archive = false;
	}

	/// Appends a notice line.
	pub fn notice(&mut self, tone: Tone, text: impl Into<String>) -> usize {
		self.push(Entry::Notice { tone, text: text.into(), href: None })
	}

	/// Appends a notice line whose text links to `href` (a saved file's
	/// `file://` URL).
	pub fn notice_link(
		&mut self,
		tone: Tone,
		text: impl Into<String>,
		href: impl Into<String>,
	) -> usize {
		self.push(Entry::Notice { tone, text: text.into(), href: Some(href.into()) })
	}

	/// Appends an error card.
	pub fn error(
		&mut self,
		title: impl Into<String>,
		code: Option<String>,
		message: impl Into<String>,
		actions: Vec<CardAction>,
	) -> usize {
		self.push(Entry::Error { title: title.into(), code, message: message.into(), actions })
	}

	/// The live plan's `in_progress` entry (the `plan` checklist, else a
	/// shown `plan_update` checklist): what the agent is doing now.
	pub fn working(&self) -> Option<&str> {
		let live = self.live?;
		std::iter::once(live)
			.chain(self.segments.iter().rev().copied())
			.find_map(|index| {
				let Entry::Turn(turn) = &self.items.get(index)?.entry else {
					return None;
				};
				turn
					.blocks
					.iter()
					.rev()
					.find_map(|b| match b {
						Block::Plan(entries) => in_progress(entries),
						_ => None,
					})
					.or_else(|| {
						turn.blocks.iter().rev().find_map(|b| match b {
							Block::PlanDoc(PlanDoc {
								body: PlanBody::Items(entries),
								removed: false,
								..
							}) => in_progress(entries),
							_ => None,
						})
					})
			})
	}

	/// Pushes the user's entry and starts a live turn.
	pub fn submit_user(&mut self, user: User) {
		let now = user.at;
		// A live agent-initiated turn is over once the user speaks.
		self.end_agent_turn(now);
		if self.live.is_some() {
			self.end_turn(End::Interrupted, now);
		}
		self.submission = Some(self.push(Entry::User(user)));
		self.cost_at_start = self.session_cost();
		let index = self.push(Entry::Turn(Box::new(Turn::new(TurnStatus::Live, now))));
		self.live = Some(index);
	}

	/// The session's cost so far, when reported.
	fn session_cost(&self) -> Option<f64> {
		self.session.cost.as_ref().map(|c| c.amount)
	}

	/// The agent started a turn of its own (Qwen's `_qwencode/start_turn`):
	/// a live turn without a user card, labelled by `source`
	/// (`background_notification` → `Background`, `goal` → `Goal`), that
	/// updates land in until [`Transcript::end_agent_turn`]. A live
	/// agent-initiated turn ends first; while a prompt's turn is live its
	/// updates stay in that turn.
	pub fn agent_turn(&mut self, source: &str, now: u64) {
		self.end_agent_turn(now);
		if self.live.is_some() {
			tracing::debug!(source, "agent turn while a prompt runs; it joins the prompt's turn");
			return;
		}
		self.cost_at_start = self.session_cost();
		let mut turn = Turn::new(TurnStatus::Live, now);
		turn.source = Some(source_label(source));
		self.live = Some(self.push(Entry::Turn(Box::new(turn))));
		self.agent_live = true;
	}

	/// The agent-initiated turn ended (Qwen's `_qwencode/end_turn`): closed
	/// like [`Transcript::end_turn`], without usage. Nothing when the live
	/// turn (if any) answers a prompt.
	pub fn end_agent_turn(&mut self, now: u64) {
		if self.agent_live {
			self.end_turn(End::Response(Value::Null), now);
		}
	}

	/// What the session cost so far, as the live agent-initiated turn ends:
	/// that turn takes its share and the next one counts from there.
	pub fn agent_turn_cost(&mut self, cost: Cost) {
		if self.agent_live {
			self.charge(&cost);
		} else {
			// Stop already released a prompt. Its cycle hasn't started yet.
			self.cost_at_start = Some(cost.amount);
		}
		self.session.cost = Some(cost);
	}

	/// The live turn cost what the session's `cost` grew by since it started.
	fn charge(&mut self, cost: &Cost) {
		let spent = cost.amount - self.cost_at_start.unwrap_or(0.0);
		if spent > 0.0
			&& let Some(index) = self.live
			&& let Some(Item { entry: Entry::Turn(turn), rev, .. }) = self.items.get_mut(index)
		{
			turn.cost = Some(Cost { amount: spent, currency: cost.currency.clone() });
			*rev += 1;
		}
	}

	/// A steer joined the live turn: a user card
	/// at this point, later output after it. The live turn splits there: the
	/// part before becomes a segment whose calls keep taking their updates,
	/// the part after is the live turn (started when the turn did, so its
	/// footer covers the whole turn). With no live turn it is only the user
	/// card.
	pub fn steer_user(&mut self, user: User) {
		let now = user.at;
		let user = Entry::User(user);
		let Some(index) = self.live else {
			self.push(user);
			return;
		};
		let Some(Item { entry: Entry::Turn(turn), rev, .. }) = self.items.get_mut(index) else {
			return;
		};
		if turn.blocks.is_empty() && turn.nested.is_empty() {
			// Nothing streamed yet: the card goes before the live turn.
			self.insert(index, user);
			return;
		}
		*rev += 1;
		end_thinking(turn, now);
		turn.status = TurnStatus::Done;
		let started = turn.started;
		let first = turn.first;
		self.segments.push(index);
		self.push(user);
		let mut next = Turn::new(TurnStatus::Live, started);
		next.first = first;
		self.live = Some(self.push(Entry::Turn(Box::new(next))));
	}

	/// Inserts `entry` at `index`, moving the entries from there down (and
	/// every index pointing at them).
	fn insert(&mut self, index: usize, entry: Entry) {
		let id = self.next;
		self.next += 1;
		self.items.insert(index, Item { id, rev: 0, entry });
		let shift = |i: &mut usize| {
			if *i >= index {
				*i += 1;
			}
		};
		for loc in self
			.tools
			.values_mut()
			.chain(self.compactions.values_mut())
			.chain(self.plans.values_mut())
		{
			shift(&mut loc.entry);
		}
		self
			.live
			.iter_mut()
			.chain(&mut self.submission)
			.chain(&mut self.segments)
			.for_each(shift);
		// Moved user cards rebuild: their Copy carries the entry index.
		for item in &mut self.items[index + 1..] {
			item.rev += 1;
		}
	}

	/// Takes back a prompt the agent refused before answering (it wants a
	/// sign-in): everything from the user entry `submit_user` pushed to the live
	/// turn goes (steers and segments too), as if the prompt was never sent.
	pub fn retract(&mut self) {
		let Some(index) = self.live.take() else {
			return;
		};
		self.agent_live = false;
		self.segments.clear();
		let from = self
			.submission
			.take()
			.filter(|&i| i <= index)
			.unwrap_or(index);
		let gone = index + 1 - from;
		self.items.drain(from..=index);
		// Moved user cards rebuild: their Copy carries the entry index.
		for item in &mut self.items[from..] {
			item.rev += 1;
		}
		let kept = |entry: usize| entry < from || entry > index;
		self.tools.retain(|_, loc| kept(loc.entry));
		self.compactions.retain(|_, loc| kept(loc.entry));
		self.plans.retain(|_, loc| kept(loc.entry));
		let tools = &self.tools;
		self.threads.retain(|_, parent| tools.contains_key(parent));
		self.agents.retain(|agent| tools.contains_key(&agent.call));
		self.jobs.retain(|id| tools.contains_key(id));
		self
			.relays
			.retain(|_, relay| tools.contains_key(&relay.call));
		for loc in self
			.tools
			.values_mut()
			.chain(self.compactions.values_mut())
			.chain(self.plans.values_mut())
		{
			if loc.entry > index {
				loc.entry -= gone;
			}
		}
	}

	/// Folds in one `session/update` of thread `thread` (a subagent's
	/// session, a Codex collab agent's thread): its calls become children of
	/// the call that claimed the thread (the subagent's card, the collab
	/// call), its messages and thoughts that call's `said` / `thought`; the
	/// update's own `parentToolUseId` doesn't matter. `false` when no call
	/// claims the thread (the update is not ours); a settled subagent's
	/// updates are claimed and dropped.
	///
	/// A subagent's own `subagent_update` announces or patches its children
	/// (owned by it: their cards nest under its card), and the
	/// `session_message` / `session_message_chunk` it sees land on the card
	/// of the subagent they were sent to or by (see
	/// [`Transcript::apply`]).
	pub fn apply_thread(
		&mut self,
		thread: &str,
		update: acp::SessionUpdate,
		now: u64,
		blob: &mut dyn FnMut(Vec<u8>, &str) -> Option<String>,
	) -> bool {
		let Some(parent) = self.threads.get(thread).cloned() else {
			return false;
		};
		match update {
			acp::SessionUpdate::SubagentUpdate(update) => {
				self.subagent_update(Some(thread), update, now);
				return true;
			},
			acp::SessionUpdate::SessionMessage(message) => {
				self.session_message(Some(thread), message);
				return true;
			},
			acp::SessionUpdate::SessionMessageChunk(chunk) => {
				self.session_message_chunk(Some(thread), chunk);
				return true;
			},
			_ => {},
		}
		if self
			.agents
			.iter()
			.any(|agent| agent.call == parent && agent.state.is_some())
		{
			tracing::debug!(thread, "update from a settled subagent; dropped");
			return true;
		}
		match update {
			acp::SessionUpdate::AgentMessageChunk(chunk) => {
				self.sub_chunk(&parent, chunk.content, false, now);
			},
			acp::SessionUpdate::AgentThoughtChunk(chunk) => {
				self.sub_chunk(&parent, chunk.content, true, now);
			},
			acp::SessionUpdate::ConfigOptionUpdate(update) => {
				let model = crate::config::select_of(
					&update.config_options,
					&acp::SessionConfigOptionCategory::Model,
				)
				.and_then(|(_, option)| crate::config::current_name(option));
				if let Some(model) = model
					&& self.agents.iter().any(|a| a.call == parent)
				{
					self.with_tool(&parent, |tool| set_input(tool, "model", model));
				}
			},
			acp::SessionUpdate::ToolCall(mut call) => {
				self.scope_call(&parent, &mut call.tool_call_id);
				self.tool_call(call, Some(parent), now, blob);
			},
			acp::SessionUpdate::ToolCallUpdate(mut update) => {
				self.scope_call(&parent, &mut update.tool_call_id);
				self.tool_update(update, Some(parent), now, blob);
			},
			_ => {},
		}
		true
	}

	/// ACP call ids are session-local. Preserve the adapter id when free,
	/// but never let a sibling's call or patch mutate the first child's tool.
	fn scope_call(&self, parent: &str, id: &mut acp::ToolCallId) {
		let mut n = 0;
		let original = id.0.clone();
		while self
			.tool(&id.0)
			.is_some_and(|t| t.parent.as_deref() != Some(parent))
		{
			n += 1;
			*id = acp::ToolCallId::new(format!("{parent}:{n}:{original}"));
		}
	}

	/// Call `id`, top-level or nested.
	pub fn tool(&self, id: &str) -> Option<&Tool> {
		let loc = self.tools.get(id)?;
		let Entry::Turn(turn) = &self.items.get(loc.entry)?.entry else {
			return None;
		};
		match loc.slot {
			Slot::Block(i) => match turn.blocks.get(i)? {
				Block::Tool(tool) => Some(tool),
				_ => None,
			},
			Slot::Nested(i) => turn.nested.get(i),
		}
	}

	/// Active processes for the dock. A completed launch alone is not
	/// evidence that a detached process is still alive.
	pub fn jobs(&self) -> impl Iterator<Item = &Tool> {
		self.jobs.iter().filter_map(|id| self.tool(id))
	}

	/// Page through the two-line job preview without growing the dock.
	pub fn next_jobs(&mut self) {
		if self.jobs.len() > 2 {
			self.jobs.rotate_left(2);
		}
	}

	fn track_job(&mut self, id: &str) {
		let running = self.tool(id).is_some_and(|t| {
			t.detached()
				|| (t.name == "bash"
					&& t.status == ToolStatus::Running
					&& t.term.as_ref().is_none_or(|b| !b.ended))
		});
		match self.jobs.iter().position(|key| key == id) {
			None if running && self.live.is_some() => self.jobs.push(id.to_owned()),
			Some(index) if !running => {
				self.jobs.remove(index);
			},
			_ => {},
		}
	}

	/// Folds one `session/update` in. `blob` uploads image bytes with their
	/// MIME type and returns the blob id (`None`: the image is dropped).
	///
	/// - `plan_update` places or replaces the plan document of its `planId`
	///   ([`Block::PlanDoc`], one per id, in place); `plan_removed` hides it.
	/// - `subagent_update` (on the owner's session; the update's `sessionId` is
	///   the child) announces a subagent card like `subagent_spawned` (title →
	///   name, description → task) or patches it (omitted keeps, `null` clears);
	///   see [`Transcript::subagent`]'s card.
	/// - `session_message` / `session_message_chunk` land on the card of the
	///   subagent named as recipient (its prompt) or sender (what it said).
	pub fn apply(
		&mut self,
		update: acp::SessionUpdate,
		now: u64,
		blob: &mut dyn FnMut(Vec<u8>, &str) -> Option<String>,
	) -> Effect {
		match update {
			acp::SessionUpdate::UserMessageChunk(chunk) => {
				let message = chunk.message_id.map(|m| m.0.to_string());
				self.user_chunk(chunk.content, message, blob);
			},
			acp::SessionUpdate::AgentMessageChunk(chunk) => {
				if let Some(line) = ext::status_line(chunk.meta.as_ref()) {
					self.status_line(line);
				}
				if !assistant_only(&chunk.content) {
					let message = chunk.message_id.map(|m| m.0.to_string());
					match self.known_parent(meta_parent(chunk.meta.as_ref())) {
						Some(parent) => self.sub_chunk(&parent, chunk.content, false, now),
						None => self.agent_chunk(chunk.content, message, now, blob),
					}
				}
			},
			acp::SessionUpdate::AgentThoughtChunk(chunk) => {
				if !assistant_only(&chunk.content) {
					match self.known_parent(meta_parent(chunk.meta.as_ref())) {
						Some(parent) => self.sub_chunk(&parent, chunk.content, true, now),
						None => {
							if let acp::ContentBlock::Text(t) = chunk.content {
								let message = chunk.message_id.map(|m| m.0.to_string());
								self.thought(t.text, message, now);
							}
						},
					}
				}
			},
			acp::SessionUpdate::ToolCall(call) => {
				if let Some(entries) = ext::steps(call.name.as_deref(), call.raw_input.as_ref()) {
					self.plan(entries, now);
				} else {
					let parent =
						meta_parent(call.meta.as_ref()).or_else(|| self.agy_caller(&call.tool_call_id.0));
					self.tool_call(call, parent, now, blob);
				}
			},
			acp::SessionUpdate::ToolCallUpdate(update) => {
				let fields = &update.fields;
				if let Some(entries) = ext::steps(fields.name.as_deref(), fields.raw_input.as_ref()) {
					self.plan(entries, now);
				} else {
					let parent = meta_parent(update.meta.as_ref())
						.or_else(|| self.agy_caller(&update.tool_call_id.0));
					self.tool_update(update, parent, now, blob);
				}
			},
			acp::SessionUpdate::Plan(plan) => self.plan(plan.entries, now),
			acp::SessionUpdate::PlanUpdate(update) => self.plan_update(update.plan, now),
			acp::SessionUpdate::PlanRemoved(removed) => {
				let id = removed.plan_id.0.to_string();
				if !self.with_plan(&id, |doc| doc.removed = true) {
					tracing::debug!(id, "removal of an unknown plan; dropped");
				}
			},
			acp::SessionUpdate::SubagentUpdate(update) => self.subagent_update(None, update, now),
			acp::SessionUpdate::SessionMessage(message) => self.session_message(None, message),
			acp::SessionUpdate::SessionMessageChunk(chunk) => self.session_message_chunk(None, chunk),
			acp::SessionUpdate::Notice(notice) => {
				let tone = match notice.severity {
					acp::NoticeSeverity::Warning => Tone::Warning,
					acp::NoticeSeverity::Error => Tone::Error,
					_ => Tone::Info,
				};
				let description = notice.description.filter(|d| !d.trim().is_empty());
				self.push_block(Block::Notice(Notice { tone, title: notice.title, description }), now);
			},
			acp::SessionUpdate::CompactionUpdate(update) => self.compaction_update(update, now),
			acp::SessionUpdate::CompactionSummaryChunk(chunk) => {
				if let acp::ContentBlock::Text(t) = chunk.content {
					let id = chunk.compaction_id.0.to_string();
					self.with_compaction(&id, now, |c| c.summary.push_str(&t.text));
				}
			},
			acp::SessionUpdate::AvailableCommandsUpdate(u) => {
				self.session.commands = commands(u.available_commands);
				return Effect::Commands;
			},
			acp::SessionUpdate::CurrentModeUpdate(u) => {
				self.session.mode = Some(u.current_mode_id.0.to_string());
				return Effect::Mode;
			},
			acp::SessionUpdate::ConfigOptionUpdate(u) => {
				self.session.config = u.config_options;
				return Effect::Config;
			},
			acp::SessionUpdate::SessionInfoUpdate(u) => {
				if let Some(status) = ext::CodexStatus::from_meta(u.meta.as_ref()) {
					self.codex_status(status, now);
				}
				return match u.title.as_opt_ref() {
					Some(title) => {
						self.session.title = title.cloned();
						Effect::Title
					},
					None => Effect::Entries,
				};
			},
			acp::SessionUpdate::UsageUpdate(u) => {
				let cost = u
					.cost
					.map(|c| Cost { amount: c.amount, currency: c.currency });
				for limit in RateLimit::from_meta(u.meta.as_ref()) {
					self.session.limits.update(limit);
				}
				if let Some(cost) = cost {
					self.charge(&cost);
					self.session.cost = Some(cost);
				}
				let size = ext::auto_compact_threshold(u.meta.as_ref())
					.map_or(u.size, |threshold| threshold.min(u.size));
				self.session.usage = Some(Usage { used: u.used, size });
				return Effect::Usage;
			},
			_ => {},
		}
		Effect::Entries
	}

	/// Closes the live turn: the last segment takes the outcome and the
	/// footer; what any segment left running settles, except subagent cards
	/// and the calls nested under them: they live on until their own state
	/// updates or the agent goes away ([`Transcript::agent_gone`]).
	pub fn end_turn(&mut self, end: End, now: u64) {
		let Some(index) = self.live.take() else {
			return;
		};
		self.agent_live = false;
		let segments = std::mem::take(&mut self.segments);
		self.submission = None;
		let Some(Item { entry: Entry::Turn(turn), .. }) = self.items.get_mut(index) else {
			return;
		};
		turn.took = Some(now.saturating_sub(turn.started));
		turn.status = TurnStatus::Done;
		let mut cancelled = false;
		match end {
			End::Response(response) => {
				self.rewind_prefix = 0;
				let reason = response
					.get("stopReason")
					.and_then(|r| serde_json::from_value::<acp::StopReason>(r.clone()).ok());
				match reason {
					Some(acp::StopReason::Cancelled) => {
						turn.status = TurnStatus::Interrupted;
						cancelled = true;
					},
					Some(acp::StopReason::MaxTokens) => {
						turn.warning = Some(stencil_i18n::tr!("transcript.output_limit").into());
					},
					Some(acp::StopReason::MaxTurnRequests) => {
						turn.warning = Some(stencil_i18n::tr!("transcript.request_limit").into());
					},
					Some(acp::StopReason::Refusal) => {
						turn.warning = Some(stencil_i18n::tr!("transcript.declined").into());
					},
					_ => {},
				}
				turn.quota = Quota::from_response(&response);
				turn.usage =
					tokens(response.get("usage")).or_else(|| turn.quota.as_ref().and_then(quota_tokens));
			},
			End::Preempted(response) => {
				cancelled = true;
				if let Some(response) = response {
					turn.quota = Quota::from_response(&response);
					turn.usage = tokens(response.get("usage"))
						.or_else(|| turn.quota.as_ref().and_then(quota_tokens));
				}
			},
			End::Failed { code, message } => {
				turn.status = TurnStatus::Error;
				turn.error = Some(Failure { code, message });
			},
			End::Interrupted => {
				turn.status = TurnStatus::Interrupted;
				cancelled = true;
			},
		}
		let unsettled = if cancelled {
			ToolStatus::Cancelled
		} else {
			ToolStatus::Error
		};
		let finished = turn.status == TurnStatus::Done;
		let indices: Vec<usize> = segments.into_iter().chain([index]).collect();
		let mut spared = self.subagent_calls(&indices);
		// An explicitly asynchronous invocation can keep sending tool updates
		// after the reply. Ordinary calls must still settle with their turn.
		if !cancelled && finished {
			for job in self.jobs() {
				if job.detached()
					|| job
						.raw_input
						.as_ref()
						.and_then(|i| i.get("run_in_background"))
						.and_then(Value::as_bool)
						== Some(true)
				{
					spared.insert(job.id.clone());
				}
			}
		}
		let tools = &self.tools;
		self.jobs.retain(|id| {
			spared.contains(id)
				|| tools
					.get(id)
					.is_some_and(|loc| !indices.contains(&loc.entry))
		});
		for index in indices {
			if let Some(Item { entry: Entry::Turn(turn), rev, .. }) = self.items.get_mut(index) {
				*rev += 1;
				settle(turn, unsettled, &spared, now);
			}
		}
	}

	/// The agent went away: every subagent still running, in whichever turn
	/// it started, ends cancelled with the calls nested under it.
	pub fn agent_gone(&mut self, now: u64) {
		let indices: Vec<usize> = (0..self.items.len()).collect();
		let mut calls = self.subagent_calls(&indices);
		calls.extend(self.jobs.drain(..));
		for item in &mut self.items {
			let Entry::Turn(turn) = &mut item.entry else {
				continue;
			};
			let turn: &mut Turn = turn;
			let tools = turn
				.blocks
				.iter_mut()
				.filter_map(|block| match block {
					Block::Tool(tool) => Some(&mut **tool),
					_ => None,
				})
				.chain(turn.nested.iter_mut());
			let mut changed = false;
			for tool in tools.filter(|tool| calls.contains(&tool.id)) {
				if let Some(term) = tool.term.as_mut().filter(|term| !term.ended) {
					term.ended = true;
					changed = true;
				}
				if !tool.status.settled() {
					tool.status = ToolStatus::Cancelled;
					tool.took = Some(now.saturating_sub(tool.started));
					changed = true;
				}
			}
			if changed {
				item.rev += 1;
			}
		}
	}

	/// The subagent cards and every call nested under them, at any depth,
	/// in the turns at `indices`.
	fn subagent_calls(&self, indices: &[usize]) -> HashSet<String> {
		let mut calls: HashSet<String> = self.agents.iter().map(|agent| agent.call.clone()).collect();
		loop {
			let before = calls.len();
			for &index in indices {
				if let Some(Item { entry: Entry::Turn(turn), .. }) = self.items.get(index) {
					for tool in &turn.nested {
						if tool.parent.as_ref().is_some_and(|p| calls.contains(p)) {
							calls.insert(tool.id.clone());
						}
					}
				}
			}
			if calls.len() == before {
				return calls;
			}
		}
	}

	/// A terminal's output or exit changed: the entries showing it rebuild.
	pub fn terminal_changed(&mut self, terminal: &str) {
		for item in &mut self.items {
			let Entry::Turn(turn) = &item.entry else {
				continue;
			};
			let shows = turn
				.blocks
				.iter()
				.filter_map(|b| match b {
					Block::Tool(tool) => Some(&**tool),
					_ => None,
				})
				.chain(&turn.nested)
				.any(|tool| tool.terminals().any(|t| t == terminal));
			if shows {
				item.rev += 1;
			}
		}
	}

	/// The user folded (`collapsed`) or unfolded the tool node `key`.
	pub fn toggle(&mut self, key: &str, collapsed: bool) {
		self.folds.overrides.insert(key.to_owned(), collapsed);
		let call = key
			.strip_suffix("/compaction")
			.and_then(|id| self.compactions.get(id))
			.or_else(|| key.strip_suffix("/plan").and_then(|id| self.plans.get(id)))
			.or_else(|| self.tools.get(key))
			.or_else(|| {
				// A node inside a call's (`<toolCallId>/agent`,
				// `<toolCallId>/<thread>`).
				key.split_once('/').and_then(|(id, _)| self.tools.get(id))
			});
		let index = call.map(|loc| loc.entry).or_else(|| {
			key.strip_prefix("plan-")
				.or_else(|| Some(key.strip_prefix("news-")?.split_once('/')?.0))
				.and_then(|i| i.parse::<u64>().ok())
				.and_then(|id| self.items.iter().position(|item| item.id == id))
		});
		if let Some(item) = index.and_then(|i| self.items.get_mut(i)) {
			item.rev += 1;
		}
	}

	/// The user's fold of the tool node `key`, if they toggled it, else
	/// open while every node is expanded ([`Transcript::expand_all`]).
	pub fn fold(&self, key: &str) -> Option<bool> {
		self.folds.get(key)
	}

	/// Ctrl+O: opens every foldable node (tool output, subagents, plans,
	/// summaries), or puts each back as it opens by default; the user's
	/// own folds are forgotten either way. Whether they are now expanded.
	pub fn expand_all(&mut self) -> bool {
		for item in &mut self.items {
			item.rev += 1;
		}
		self.folds.expand_all()
	}

	/// Ctrl+T: folds or unfolds the newest turn's to-do list; `false`
	/// without one.
	pub fn toggle_todos(&mut self) -> bool {
		let Some(id) = self.items.iter().rev().find_map(|item| match &item.entry {
			Entry::Turn(turn) if turn.blocks.iter().any(|b| matches!(b, Block::Plan(_))) => {
				Some(item.id)
			},
			_ => None,
		}) else {
			return false;
		};
		let key = format!("plan-{id}");
		let collapsed = self.fold(&key).unwrap_or(false);
		self.toggle(&key, !collapsed);
		true
	}

	/// The text of the newest turn that has any (`/copy`).
	pub fn last_assistant_text(&self) -> Option<String> {
		self.items.iter().rev().find_map(|item| match &item.entry {
			Entry::Turn(turn) => turn_text(turn),
			_ => None,
		})
	}

	/// The text of the turn entry with id `id` (a turn footer's Copy).
	pub fn reply_text(&self, id: u64) -> Option<String> {
		match &self.items.iter().find(|item| item.id == id)?.entry {
			Entry::Turn(turn) => turn_text(turn),
			_ => None,
		}
	}

	/// The title of tool call `tool_call_id`, when it is known and has one.
	pub fn tool_title(&self, tool_call_id: &str) -> Option<&str> {
		self
			.tool(tool_call_id)
			.map(|tool| tool.title.as_str())
			.filter(|t| !t.is_empty())
	}

	/// The prompt of user entry `index`.
	pub fn user_text(&self, index: usize) -> Option<&str> {
		match self.get(index)? {
			Entry::User(user) => Some(&user.text),
			_ => None,
		}
	}

	/// Where a copy cut after turn entry `index` ends: the message id,
	/// fingerprint and occurrence the agents read (see [`ForkPoint`]). The
	/// message is the turn's last text block that carries a `messageId`; its
	/// text is every text block in the transcript with that id (ids that
	/// differ only by a `:segment:<n>` suffix are one message, and a steer
	/// splitting a turn into segments doesn't split its messages, as Claude
	/// groups them), and its occurrence counts the distinct messages with the
	/// same text before it in the session, plus one. `None` for an entry that
	/// isn't a turn of the open session or a turn without such a block.
	pub fn fork_point(&self, index: usize) -> Option<ForkPoint> {
		if index < self.session_start {
			return None;
		}
		let Entry::Turn(turn) = self.get(index)? else {
			return None;
		};
		let message_id = turn.last_message()?.to_owned();
		let session = &self.items[self.session_start..];
		let messages = assistant_messages(session.iter().filter_map(|item| match &item.entry {
			Entry::Turn(turn) => Some(&**turn),
			_ => None,
		}));
		let at = messages
			.iter()
			.position(|(group, _)| *group == Some(message_group(&message_id)))?;
		let text = &messages[at].1;
		let before = messages[..at].iter().filter(|(_, t)| t == text).count();
		let occurrence = u32::try_from(before + 1).unwrap_or(u32::MAX);
		Some(ForkPoint {
			message_id,
			fingerprint: Some(ext::fingerprint(text)),
			occurrence: Some(occurrence),
		})
	}

	/// Cut immediately before the chosen prompt, natively where the agent
	/// `forks` sessions and one of its cursors, or how it cuts (`cut`), gets a
	/// copy with everything it did until then.
	pub fn rewind_point(&self, index: usize, forks: bool, cut: Option<Cut>) -> Option<Rewind> {
		self.user_text(index)?;
		if !self.items[..index]
			.iter()
			.any(|item| matches!(item.entry, Entry::User(_)))
		{
			// What went along with the first prompt goes along again.
			return Some(if self.prior.is_empty() {
				Rewind::Start
			} else {
				Rewind::WithContext(index)
			});
		}
		let fork = if forks {
			self.fork_before(index, cut)
		} else {
			None
		};
		Some(fork.map_or(Rewind::WithContext(index), Rewind::At))
	}

	/// Where a copy of the open session ends right before the prompt `index`.
	///
	/// `None` when the session doesn't hold what is before the prompt, or the
	/// cut would lose part of it: even a capable adapter can omit a message
	/// id, a prompt that got no answer of its own (a steer before any output)
	/// would be dropped too, and so would, by a [`Cut::Message`], the calls
	/// after the last message of a turn that was stopped.
	fn fork_before(&self, index: usize, cut: Option<Cut>) -> Option<Fork> {
		let earlier = self.items.get(self.session_start..index)?;
		let asked = earlier.iter().rev().find_map(|item| match &item.entry {
			Entry::User(user) => Some(user),
			_ => None,
		})?;
		if let Entry::User(prompt) = &self.items[index].entry
			&& let Some(cursor) = &prompt.cursor
		{
			return Some(Fork::Cursor(cursor.clone()));
		}
		let last = earlier
			.iter()
			.rposition(|item| matches!(item.entry, Entry::User(_) | Entry::Turn(_)))?;
		let turn = match &earlier[last].entry {
			Entry::Turn(turn) => Some(turn),
			_ => None,
		};
		if let Some(turn) = turn
			&& let Some(cursor) = &turn.cursor
			&& turn.ends_at(&cursor.at)
		{
			return Some(Fork::Cursor(cursor.id.clone()));
		}
		match cut? {
			Cut::Prompt => asked.message.clone().map(Fork::Prompt),
			Cut::Message if turn?.calls_after_message() => None,
			Cut::Message | Cut::Turn => self.fork_point(self.session_start + last).map(Fork::Answer),
		}
	}

	/// The agent can end a copy of the open session at `cursor`. Noted on the
	/// prompt it is before, or on the turn it ends: the agent didn't tell the
	/// id of a prompt sent live, so its cursor is after what it did last.
	pub fn cursor(&mut self, cursor: ext::Cursor) {
		let open = self.items[self.session_start..].iter_mut().rev();
		if let Anchor::BeforeUser(message) = &cursor.at {
			for Item { entry, .. } in open {
				if let Entry::User(user) = entry
					&& user.message.as_ref() == Some(message)
				{
					user.cursor = Some(cursor.id);
					return;
				}
			}
			return;
		}
		for Item { entry, .. } in open {
			if let Entry::Turn(turn) = entry
				&& turn.ends_at(&cursor.at)
			{
				// A later one there can be after a prompt that got no answer.
				if turn
					.cursor
					.as_ref()
					.is_none_or(|known| known.at != cursor.at)
				{
					turn.cursor = Some(cursor);
				}
				return;
			}
		}
	}

	/// A replayed prompt chunk: it extends the last entry when that is a user
	/// entry of the same `message` (or either has no id), else starts one.
	/// Text appends; an image uploads through `blob` (a thumbnail, counted
	/// even when the upload fails); a resource link or embedded resource
	/// becomes a chip; all of these are kept for a later rewind. Ignored while
	/// a turn is live (ACP doesn't echo live prompts; the submitted entry is
	/// already there) and when it is meant for the model only. The
	/// conversation a rewind brought to the session stays off the card
	/// ([`Transcript::rewind_context`]).
	fn user_chunk(
		&mut self,
		mut content: acp::ContentBlock,
		message: Option<String>,
		blob: &mut dyn FnMut(Vec<u8>, &str) -> Option<String>,
	) {
		if self.live.is_some() {
			return;
		}
		if let acp::ContentBlock::Text(t) = &mut content
			&& let Some((records, rest)) = context::split(&t.text)
		{
			records.clone_into(&mut self.prior);
			t.text = rest.to_owned();
		}
		if assistant_only(&content) {
			return;
		}
		let mut text = String::new();
		let mut images = 0;
		let mut thumb = None;
		let mut attachment = None;
		match &mut content {
			acp::ContentBlock::Text(t) => text = std::mem::take(&mut t.text),
			acp::ContentBlock::Image(image) => {
				images = 1;
				if let Ok(bytes) = stencil_encoding::base64::decode_forgiving(image.data.as_bytes()) {
					thumb = blob(bytes, &image.mime_type);
				} else {
					tracing::warn!(mime = image.mime_type, "replayed image isn't base64");
				}
			},
			acp::ContentBlock::Audio(audio) => attachment = Some(Attachment::of_audio(audio)),
			acp::ContentBlock::ResourceLink(link) => attachment = Some(Attachment::of_link(link)),
			acp::ContentBlock::Resource(res) => attachment = Attachment::of_resource(&res.resource),
			_ => return,
		}
		if text.is_empty() && images == 0 && attachment.is_none() {
			return;
		}
		let file = (!matches!(content, acp::ContentBlock::Text(_))).then_some(content);
		if let Some(Item { entry: Entry::User(user), rev, .. }) = self.items.last_mut()
			&& same_message(user.message.as_deref(), message.as_deref())
		{
			user.text.push_str(&text);
			user.images += images;
			user.blobs.extend(thumb);
			user.attachments.extend(attachment);
			user.files.extend(file);
			if message.is_some() {
				user.message = message;
			}
			*rev += 1;
			self.trim_files();
			return;
		}
		let mut user = User::new(text, images, 0);
		user.blobs.extend(thumb);
		user.attachments.extend(attachment);
		user.files.extend(file);
		user.message = message;
		self.push(Entry::User(user));
		self.trim_files();
	}

	/// The agent's status line for the live turn (else the trailing turn).
	fn status_line(&mut self, line: String) {
		let trailing = matches!(self.items.last(), Some(Item { entry: Entry::Turn(_), .. }))
			.then(|| self.items.len() - 1);
		let Some(index) = self.live.or(trailing) else {
			tracing::debug!(line, "status line without a turn; dropped");
			return;
		};
		if let Some(Item { entry: Entry::Turn(turn), rev, .. }) = self.items.get_mut(index)
			&& turn.status_line.as_deref() != Some(line.as_str())
		{
			turn.status_line = Some(line);
			*rev += 1;
		}
	}

	/// Codex's thread state (`session_info_update._meta.codex`): an error is
	/// a notice (`Retrying: …` as a warning when Codex retries) unless it
	/// repeats the last one; a closed or archived thread is noticed once.
	fn codex_status(&mut self, status: ext::CodexStatus, now: u64) {
		if let Some(error) = status.error {
			let (tone, text) = if error.will_retry {
				(
					Tone::Warning,
					stencil_i18n::tr!("transcript.retrying", error = error.message.as_str()),
				)
			} else {
				(Tone::Error, error.message)
			};
			if self.codex_error.as_deref() != Some(text.as_str()) {
				self.codex_error = Some(text.clone());
				self.codex_notice(tone, text, now);
			}
		}
		if status.closed && !self.codex_closed {
			self.codex_closed = true;
			self.codex_notice(
				Tone::Info,
				stencil_i18n::tr!("transcript.thread_closed").into_owned(),
				now,
			);
		}
		if status.archived && !self.codex_archive {
			self.codex_archive = true;
			self.codex_notice(
				Tone::Info,
				stencil_i18n::tr!("transcript.thread_archived").into_owned(),
				now,
			);
		}
	}

	/// A notice in the live turn (in order with its output), else a notice
	/// line.
	fn codex_notice(&mut self, tone: Tone, title: String, now: u64) {
		if self.live.is_some() {
			self.push_block(Block::Notice(Notice { tone, title, description: None }), now);
		} else {
			self.notice(tone, title);
		}
	}

	/// The turn updates land in: the live one, else a trailing turn, else a
	/// new done one.
	fn turn_index(&mut self, now: u64) -> usize {
		if let Some(index) = self.live {
			return index;
		}
		if let Some(Item { entry: Entry::Turn(_), .. }) = self.items.last() {
			return self.items.len() - 1;
		}
		let mut turn = Turn::new(TurnStatus::Done, now);
		turn.took = Some(0);
		self.push(Entry::Turn(Box::new(turn)))
	}

	/// Runs `f` on the turn updates land in, bumping its revision.
	fn with_turn<R>(&mut self, now: u64, f: impl FnOnce(&mut Turn, usize) -> R) -> R {
		let index = self.turn_index(now);
		let item = &mut self.items[index];
		item.rev += 1;
		let Entry::Turn(turn) = &mut item.entry else {
			unreachable!("turn_index returns a turn");
		};
		turn.first.get_or_insert(now);
		f(turn, index)
	}

	/// Pushes a block that isn't a thought, ending a running thought.
	fn push_block(&mut self, block: Block, now: u64) {
		self.with_turn(now, |turn, _| {
			end_thinking(turn, now);
			turn.blocks.push(block);
		});
	}

	/// An agent message chunk: text (and a resource link as a Markdown link,
	/// a text resource as its text) appends to the last text block unless
	/// its `message` differs from the block's; an image uploads; a blob
	/// resource is an attachment chip.
	fn agent_chunk(
		&mut self,
		content: acp::ContentBlock,
		message: Option<String>,
		now: u64,
		blob: &mut dyn FnMut(Vec<u8>, &str) -> Option<String>,
	) {
		let text = match content {
			acp::ContentBlock::Text(t) => t.text,
			acp::ContentBlock::ResourceLink(link) => format!("[{}]({})", link.name, link.uri),
			acp::ContentBlock::Resource(res) => match res.resource {
				acp::EmbeddedResourceResource::TextResourceContents(t) => t.text,
				other => {
					if let Some(attachment) = Attachment::of_resource(&other) {
						self.push_block(Block::Attachment(attachment), now);
					}
					return;
				},
			},
			acp::ContentBlock::Image(image) => {
				let Ok(bytes) = stencil_encoding::base64::decode_forgiving(image.data.as_bytes())
				else {
					tracing::warn!(mime = image.mime_type, "agent image isn't base64; dropped");
					return;
				};
				if let Some(id) = blob(bytes, &image.mime_type) {
					self.push_block(Block::Image(id), now);
				}
				return;
			},
			_ => return,
		};
		if text.is_empty() {
			return;
		}
		self.with_turn(now, |turn, _| {
			end_thinking(turn, now);
			let same = same_message(turn.message.as_deref(), message.as_deref());
			match turn.blocks.last_mut() {
				Some(Block::Text(last, id)) if same => {
					last.push_str(&text);
					if message.is_some() {
						id.clone_from(&message);
						turn.message = message;
					}
				},
				_ => {
					turn.blocks.push(Block::Text(text, message.clone()));
					turn.message = message;
				},
			}
		});
	}

	/// A thought chunk: appends to the running thought unless its `message`
	/// differs from the thought's (that one ends, a new one starts).
	fn thought(&mut self, text: String, message: Option<String>, now: u64) {
		if text.is_empty() {
			return;
		}
		self.with_turn(now, |turn, _| {
			let same = same_message(turn.message.as_deref(), message.as_deref());
			match turn.blocks.last_mut() {
				Some(Block::Thinking(t)) if t.took.is_none() && same => {
					t.text.push_str(&text);
					if message.is_some() {
						turn.message = message;
					}
				},
				_ => {
					end_thinking(turn, now);
					turn
						.blocks
						.push(Block::Thinking(Thinking { text, started: now, took: None }));
					turn.message = message;
				},
			}
		});
	}

	/// A known call's id, when `parent` names one.
	fn known_parent(&self, parent: Option<String>) -> Option<String> {
		parent.filter(|p| self.tools.contains_key(p))
	}

	/// A subagent's message or thought chunk for call `parent`.
	fn sub_chunk(&mut self, parent: &str, content: acp::ContentBlock, thought: bool, now: u64) {
		if assistant_only(&content) {
			return;
		}
		let acp::ContentBlock::Text(t) = content else {
			return;
		};
		if t.text.is_empty() {
			return;
		}
		let range = self.with_tool(parent, |tool| {
			let text = if thought {
				&mut tool.thought
			} else {
				&mut tool.said
			};
			let start = text.len();
			text.push_str(&t.text);
			start..text.len()
		});
		if let Some(range) = range
			&& let Some(stream) = self.stream_mut(parent)
		{
			stream.chunk(range, thought, now);
		}
	}
}

/// The card state of a subagent's `subagent_update.state`: (status, note);
/// `None` keeps the card's (`unknown`, custom states).
const fn subagent_status(state: &acp::StateUpdate) -> Option<(ToolStatus, Option<&'static str>)> {
	match state {
		acp::StateUpdate::Running(_) => Some((ToolStatus::Running, None)),
		acp::StateUpdate::RequiresAction(_) => Some((ToolStatus::Running, Some("needs input"))),
		acp::StateUpdate::Idle(idle) => Some(match idle.stop_reason {
			Some(acp::IdleStopReason::Cancelled) => (ToolStatus::Cancelled, None),
			Some(acp::IdleStopReason::Refusal | acp::IdleStopReason::Error(_)) => {
				(ToolStatus::Error, None)
			},
			_ => (ToolStatus::Done, None),
		}),
		_ => None,
	}
}

/// Sets `rawInput[key]` of a synthetic call to `value`, or removes it when
/// `value` is empty.
fn set_input(tool: &mut Tool, key: &str, value: &str) {
	let input = tool.raw_input.get_or_insert_with(|| json!({}));
	if let Some(map) = input.as_object_mut() {
		if value.is_empty() {
			map.remove(key);
		} else {
			map.insert(key.to_owned(), Value::String(value.to_owned()));
		}
	}
}

/// The text of a message's content: its text, resource links as Markdown
/// links, text resources' text; content for the model only is skipped.
fn message_text(blocks: &[acp::ContentBlock]) -> String {
	let mut out = String::new();
	for block in blocks.iter().filter(|b| !assistant_only(b)) {
		match block {
			acp::ContentBlock::Text(t) => out.push_str(&t.text),
			acp::ContentBlock::ResourceLink(link) => {
				let _ = write!(out, "[{}]({})", link.name, link.uri);
			},
			acp::ContentBlock::Resource(res) => {
				if let acp::EmbeddedResourceResource::TextResourceContents(t) = &res.resource {
					out.push_str(&t.text);
				}
			},
			_ => {},
		}
	}
	out
}

/// Moves a subagent's message from `old` to `new` text in what it said:
/// replaced in place while `said` still ends with the old text, else added
/// as its own paragraph unless `said` already holds it (the subagent's own
/// stream carried it); an emptied message leaves no trailing gap.
fn relay_said(said: &mut String, old: &str, new: &str) {
	if !old.is_empty() && said.ends_with(old) {
		said.truncate(said.len() - old.len());
		if new.is_empty() {
			let kept = said.trim_end().len();
			said.truncate(kept);
		} else {
			said.push_str(new);
		}
	} else if !new.is_empty() && !said.contains(new) {
		if !said.is_empty() && !said.ends_with('\n') {
			said.push_str("\n\n");
		}
		said.push_str(new);
	}
}

/// The largest plan file read into the transcript (longer ones are cut).
const PLAN_FILE_MAX: u64 = 256 << 10;

/// The text of a plan file at `uri` when it is a local `file://` URI (no
/// host, or `localhost`), read up to [`PLAN_FILE_MAX`] bytes; `None` for
/// other URIs and unreadable files.
fn plan_file(uri: &str) -> Option<String> {
	let path = local_path(uri)?;
	let file = match std::fs::File::open(&path) {
		Ok(file) => file,
		Err(err) => {
			tracing::warn!(path = path.as_str(), %err, "plan file unreadable");
			return None;
		},
	};
	let mut bytes = Vec::new();
	if let Err(err) = file.take(PLAN_FILE_MAX).read_to_end(&mut bytes) {
		tracing::warn!(path = path.as_str(), %err, "plan file unreadable");
		return None;
	}
	Some(String::from_utf8_lossy_owned(bytes))
}

/// The absolute path a local `file://` URI names (`%XX` escapes decoded).
pub fn local_path(uri: &str) -> Option<String> {
	let rest = uri.strip_prefix("file://")?;
	let rest = rest.strip_prefix("localhost").unwrap_or(rest);
	let path = rest.split(['?', '#']).next().unwrap_or(rest);
	if !path.starts_with('/') {
		return None;
	}
	let path = stencil_encoding::percent::decode_str(path)?;
	#[cfg(windows)]
	if path.as_bytes().get(2..4) == Some(b":/") {
		return Some(path[1..].to_owned());
	}
	Some(path.into_owned())
}

/// The assistant messages of `turns` (turn entries, steer segments
/// included) in order of first appearance: (the message group, its full
/// text). Text blocks with a `messageId` join the message of their group
/// ([`message_group`]) wherever it started; each block without one is a
/// message of its own (group `None`).
fn assistant_messages<'a>(turns: impl Iterator<Item = &'a Turn>) -> Vec<(Option<&'a str>, String)> {
	let mut messages: Vec<(Option<&str>, String)> = Vec::new();
	let mut groups: HashMap<&str, usize> = HashMap::new();
	for block in turns.flat_map(|turn| &turn.blocks) {
		let Block::Text(text, id) = block else {
			continue;
		};
		let group = id.as_deref().map(message_group);
		if let Some(&at) = group.and_then(|g| groups.get(g)) {
			messages[at].1.push_str(text);
		} else {
			if let Some(g) = group {
				groups.insert(g, messages.len());
			}
			messages.push((group, text.clone()));
		}
	}
	messages
}

/// The message a `messageId` belongs to: the id without a `:segment:<n>`
/// suffix (Claude and Codex both strip it when they resolve a fork point).
fn message_group(id: &str) -> &str {
	match id.rsplit_once(":segment:") {
		Some((base, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => base,
		_ => id,
	}
}

/// The `in_progress` entry of a plan.
fn in_progress(entries: &[acp::PlanEntry]) -> Option<&str> {
	entries
		.iter()
		.find(|e| e.status == acp::PlanEntryStatus::InProgress)
		.map(|e| e.content.as_str())
}

/// Whether a chunk of `message` continues a block (or user card) of
/// `current`: unless both have ids and they differ.
fn same_message(current: Option<&str>, message: Option<&str>) -> bool {
	match (current, message) {
		(Some(current), Some(message)) => current == message,
		_ => true,
	}
}

/// The label of an agent-initiated turn's `source`.
fn source_label(source: &str) -> String {
	match source {
		"background_notification" | "background" => {
			stencil_i18n::tr!("transcript.background").into_owned()
		},
		"goal" => stencil_i18n::tr!("transcript.goal").into_owned(),
		"" => stencil_i18n::tr!("transcript.agent").into_owned(),
		other => {
			let words = other.replace(['_', '-'], " ");
			let mut chars = words.chars();
			chars
				.next()
				.map_or_default(|first| first.to_uppercase().chain(chars).collect())
		},
	}
}

/// A Cursor todo as `TodoWrite`'s `{id, content, status}` (the todo card's
/// shape).
fn todo_json(todo: &cursor::Todo) -> Value {
	let status = match todo.status {
		cursor::TodoStatus::Pending => "pending",
		cursor::TodoStatus::InProgress => "in_progress",
		cursor::TodoStatus::Completed => "completed",
		cursor::TodoStatus::Cancelled => "cancelled",
	};
	json!({ "id": todo.id, "content": todo.content, "status": status })
}

/// Sets a call's `status`, timing it when that settles it.
const fn finish_call(tool: &mut Tool, status: ToolStatus, now: u64) {
	tool.status = status;
	if status.settled() && tool.took.is_none() {
		tool.took = Some(now.saturating_sub(tool.started));
	}
}

/// Tool content without the items meant for the model only.
fn shown(content: Vec<acp::ToolCallContent>) -> Vec<acp::ToolCallContent> {
	content
		.into_iter()
		.filter(|c| !matches!(c, acp::ToolCallContent::Content(c) if assistant_only(&c.content)))
		.collect()
}

/// The largest local image a `resource_link` uploads.
const LINKED_IMAGE_MAX: u64 = 20 << 20;

/// How Antigravity's `read_file` answers for an image: the model sees it, the
/// client only gets `Showing binary file of type image/png (…)`.
const LOOKED_AT_IMAGE: &str = "Showing binary file of type image/";

/// The largest SVG Tern draws (`docs/src/elements/data.md`).
const DRAWN_SVG_MAX: usize = 256 << 10;

/// Uploads the images of tool content: `image` items, and `resource_link`s
/// naming a local image file (read from disk, up to [`LINKED_IMAGE_MAX`]);
/// (content index, blob id) in order. `read` is the file a read call read
/// ([`read_image`]): it stands in for the first `image` item when Tern draws
/// it, as agents send the model a re-encoded copy (rescaled, recompressed,
/// sometimes flattened), and for the text Antigravity sends instead of one
/// ([`LOOKED_AT_IMAGE`]).
fn upload(
	content: &[acp::ToolCallContent],
	mut read: Option<&Path>,
	blob: &mut dyn FnMut(Vec<u8>, &str) -> Option<String>,
) -> Vec<(usize, String)> {
	content
		.iter()
		.enumerate()
		.filter_map(|(i, c)| {
			let acp::ToolCallContent::Content(c) = c else {
				return None;
			};
			let id = match &c.content {
				acp::ContentBlock::Text(text) if text.text.starts_with(LOOKED_AT_IMAGE) => read
					.take()
					.and_then(drawn_image)
					.and_then(|(bytes, mime)| blob(bytes, mime)),
				acp::ContentBlock::Image(image) => read
					.take()
					.and_then(drawn_image)
					.and_then(|(bytes, mime)| blob(bytes, mime))
					.or_else(|| {
						let bytes =
							stencil_encoding::base64::decode_forgiving(image.data.as_bytes()).ok()?;
						blob(bytes, &image.mime_type)
					}),
				acp::ContentBlock::ResourceLink(link) => {
					let path = link.uri.strip_prefix("file://").unwrap_or(&link.uri);
					local_image(Path::new(path)).and_then(|(bytes, mime)| blob(bytes, mime))
				},
				_ => None,
			}?;
			Some((i, id))
		})
		.collect()
}

/// The image file a live `read` call read, by its first location, else its
/// `file_path` / `path` input (`Path` for Antigravity): an absolute path
/// [`image_mime`] knows. `None` on replay (`live` false), as the file may
/// have changed since.
fn read_image(tool: &Tool, live: bool) -> Option<&Path> {
	if !live || tool.name != "read" {
		return None;
	}
	let input = tool.raw_input.as_ref();
	let path = tool
		.locations
		.first()
		.map(|l| l.path.as_path())
		.or_else(|| input?.get("file_path")?.as_str().map(Path::new))
		.or_else(|| input?.get("path")?.as_str().map(Path::new))
		.or_else(|| input?.get("Path")?.as_str().map(Path::new))?;
	image_mime(path).is_some().then_some(path)
}

/// The image file at `path` (by [`image_mime`]) and its MIME type, up to
/// [`LINKED_IMAGE_MAX`].
fn local_image(path: &Path) -> Option<(Vec<u8>, &'static str)> {
	let mime = image_mime(path)?;
	let size = std::fs::metadata(path).ok()?.len();
	if size > LINKED_IMAGE_MAX {
		tracing::warn!(path = %path.display(), size, "local image too large");
		return None;
	}
	match std::fs::read(path) {
		Ok(bytes) => Some((bytes, mime)),
		Err(err) => {
			tracing::warn!(path = %path.display(), %err, "local image unreadable");
			None
		},
	}
}

/// The image file at `path`, if Tern draws it ([`local_image`],
/// [`drawable`]).
fn drawn_image(path: &Path) -> Option<(Vec<u8>, &'static str)> {
	local_image(path).filter(|(bytes, mime)| drawable(bytes, mime))
}

/// Whether Tern draws `bytes` of type `mime`: a raster image it can shrink
/// ([`Format::shrinks`]), or an SVG of at most [`DRAWN_SVG_MAX`] bytes.
fn drawable(bytes: &[u8], mime: &str) -> bool {
	if mime == FileType::Svg.mime() {
		return bytes.len() <= DRAWN_SVG_MAX;
	}
	let info = stencil_image::info(bytes).or_else(|_| {
		FileType::from_mime(mime)
			.and_then(Format::from_file_type)
			.ok_or(())
			.and_then(|format| stencil_image::read_info(format, bytes).map_err(|_| ()))
	});
	info.is_ok_and(|info| info.format.shrinks(info.width, info.height))
}

/// The MIME type of an absolute image file path, by extension.
fn image_mime(path: &Path) -> Option<&'static str> {
	if !path.is_absolute() {
		return None;
	}
	let kind = FileType::from_path(path)?;
	stencil_image::is_picture_type(kind.unwrapped().unwrap_or(kind)).then_some(kind.mime())
}

/// Ends a running thought at `now`.
fn end_thinking(turn: &mut Turn, now: u64) {
	for block in &mut turn.blocks {
		if let Block::Thinking(t) = block
			&& t.took.is_none()
		{
			t.took = Some(now.saturating_sub(t.started));
		}
	}
}

/// Settles what a turn (segment) left running at its end: the thought ends,
/// unsettled calls but the `spared` ones become `unsettled`, a running
/// compaction is cancelled.
fn settle(turn: &mut Turn, unsettled: ToolStatus, spared: &HashSet<String>, now: u64) {
	end_thinking(turn, now);
	let settle_tool = |tool: &mut Tool| {
		if !tool.status.settled() && !spared.contains(&tool.id) {
			tool.status = unsettled;
			tool.took = Some(now.saturating_sub(tool.started));
		}
	};
	for block in &mut turn.blocks {
		match block {
			Block::Tool(tool) => settle_tool(tool),
			Block::Compaction(c) if c.status == CompactionStatus::Running => {
				c.status = CompactionStatus::Cancelled;
				c.took = Some(now.saturating_sub(c.started));
			},
			_ => {},
		}
	}
	turn.nested.iter_mut().for_each(settle_tool);
}

/// A turn's text blocks, trimmed, one paragraph each; `None` without any.
fn turn_text(turn: &Turn) -> Option<String> {
	let text = turn
		.blocks
		.iter()
		.filter_map(|b| match b {
			Block::Text(t, _) if !t.trim().is_empty() => Some(t.trim()),
			_ => None,
		})
		.collect::<Vec<_>>()
		.join("\n\n");
	(!text.is_empty()).then_some(text)
}

/// ClaudeKit advertises the same skill as both `ck:name` and `ck-name`.
/// Prefer the namespaced spelling only if it exists. Carry flags from both
/// descriptions into the argument hint before reducing each to one line.
fn commands(mut commands: Vec<acp::AvailableCommand>) -> Vec<acp::AvailableCommand> {
	let mut aliases = HashMap::new();
	for c in &commands {
		if let Some(name) = c.name.strip_prefix("ck:") {
			aliases.insert(name.to_owned(), String::new());
		}
	}
	commands.retain(|c| {
		if let Some(alias) = c.name.strip_prefix("ck-").and_then(|n| aliases.get_mut(n)) {
			alias.clone_from(&c.description);
			return false;
		}
		true
	});
	for command in &mut commands {
		let other = command
			.name
			.strip_prefix("ck:")
			.and_then(|n| aliases.get(n));
		let description = &mut command.description;
		if description.trim().is_empty()
			&& let Some(alias) = other
		{
			description.clone_from(alias);
		}
		let mut hint = match &command.input {
			Some(acp::AvailableCommandInput::Unstructured(input)) => {
				input.hint.split_whitespace().collect::<Vec<_>>().join(" ")
			},
			None => String::new(),
			_ => continue,
		};
		let mut flags = Vec::new();
		for text in std::iter::once(description.as_str()).chain(other.map(String::as_str)) {
			for word in text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_')) {
				if let Some(flag) = word.strip_prefix("--")
					&& flag.starts_with(|c: char| c.is_ascii_alphabetic())
					&& !flags.contains(&word)
					&& !hint.split_whitespace().any(|w| w == word)
				{
					flags.push(word);
				}
			}
		}
		for flag in flags {
			if !hint.is_empty() {
				hint.push(' ');
			}
			hint.push_str(flag);
		}
		if !hint.is_empty() {
			command.input = Some(acp::AvailableCommandInput::Unstructured(
				acp::UnstructuredCommandInput::new(hint),
			));
		}
		let line = description
			.trim()
			.lines()
			.next()
			.unwrap_or_default()
			.trim_end();
		if line.len() != description.len() {
			*description = line.to_owned();
		}
	}
	commands
}

/// The tokens of a turn from its quota, when its `usage` had none.
fn quota_tokens(quota: &Quota) -> Option<Tokens> {
	(quota.total > 0).then_some(Tokens {
		total:       quota.total,
		input:       quota.input,
		output:      quota.output,
		cache_read:  quota.cached,
		cache_write: 0,
	})
}

/// A compaction summary's text: its text blocks, one paragraph each.
fn summary_text(blocks: &[acp::ContentBlock]) -> String {
	blocks
		.iter()
		.filter_map(|b| match b {
			acp::ContentBlock::Text(t) => Some(t.text.as_str()),
			_ => None,
		})
		.collect::<Vec<_>>()
		.join("\n\n")
}

/// Merges an update's `_meta` into the call's: terminal output goes to the
/// display buffer (see [`terminal_meta`]); `claudeCode` merges by key; other
/// keys replace.
fn merge_meta(tool: &mut Tool, meta: Option<&acp::Meta>) {
	let Some(meta) = meta else {
		return;
	};
	terminal_meta(tool, meta);
	for (key, value) in meta {
		match key.as_str() {
			"terminal_output" => {},
			"claudeCode"
				if let (Some(Value::Object(old)), Value::Object(new)) =
					(tool.meta.get_mut(key), value) =>
			{
				old.extend(new.iter().map(|(k, v)| (k.clone(), v.clone())));
			},
			_ => {
				tool.meta.insert(key.clone(), value.clone());
			},
		}
	}
}

/// The Codex threads a collab call runs its agents in
/// (`rawInput.receiverThreadIds`, legacy `agentThreadId`).
fn receiver_threads(tool: &Tool) -> Vec<String> {
	let Some(input) = tool.raw_input.as_ref() else {
		return Vec::new();
	};
	let ids = input
		.get("receiverThreadIds")
		.and_then(Value::as_array)
		.into_iter()
		.flatten()
		.chain(input.get("agentThreadId"));
	ids.filter_map(Value::as_str)
		.filter(|s| !s.is_empty())
		.map(str::to_owned)
		.collect()
}

/// Folds `_meta.terminal_info` / `terminal_output` / `terminal_exit` into the
/// tool's display buffer.
fn terminal_meta(tool: &mut Tool, meta: &acp::Meta) {
	let id_of = |v: &Value| {
		v.get("terminal_id")
			.and_then(Value::as_str)
			.map(str::to_owned)
	};
	if let Some(info) = meta.get("terminal_info") {
		let buf = tool.term.get_or_insert_default();
		if let Some(id) = id_of(info) {
			buf.id = id;
		}
	}
	if let Some(out) = meta.get("terminal_output") {
		let buf = tool.term.get_or_insert_default();
		if let Some(id) = id_of(out) {
			buf.id = id;
		}
		if let Some(data) = out.get("data").and_then(Value::as_str) {
			buf.output.push_str(data);
		}
	}
	if let Some(exit) = meta.get("terminal_exit") {
		let buf = tool.term.get_or_insert_default();
		buf.ended = true;
		buf.exit = exit
			.get("exit_code")
			.and_then(Value::as_i64)
			.and_then(|c| i32::try_from(c).ok());
	}
}

/// `PromptResponse.usage` (`{totalTokens, inputTokens, outputTokens}`).
fn tokens(usage: Option<&Value>) -> Option<Tokens> {
	let usage = usage?;
	let n = |k: &str| usage.get(k).and_then(Value::as_u64);
	let input = n("inputTokens").unwrap_or(0);
	let output = n("outputTokens").unwrap_or(0);
	let cache_read = n("cachedReadTokens").unwrap_or(0);
	let cache_write = n("cachedWriteTokens").unwrap_or(0);
	let total = n("totalTokens").unwrap_or(input + output + cache_read + cache_write);
	(total > 0).then_some(Tokens { total, input, output, cache_read, cache_write })
}
