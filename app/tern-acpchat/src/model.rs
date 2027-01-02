//! The transcript as the chat keeps it: structured entries folded from ACP
//! updates (`transcript.rs`), never pre-rendered text. Views (`view/*`)
//! derive TSP nodes from these.

use std::{borrow::Cow, iter::Sum};

use serde_json::Value;
use stencil_acp::{acp, ext, news::Notes};

use crate::transcript::Cost;

/// A button on a transcript card (`row role="omp.btn"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardAction {
	/// Run the adapter install again.
	RetryInstall,
	/// Leave the chat for the agent's own interface.
	Passthrough,
	/// Respawn the agent and reopen its session.
	Restart,
	/// Reopen the sign-in overlay.
	SignIn,
}

impl CardAction {
	/// The button's label; `name` is the agent's.
	pub fn label(self, name: &str) -> String {
		match self {
			Self::RetryInstall => stencil_i18n::tr!("model.retry").into_owned(),
			Self::Passthrough => stencil_i18n::tr!("model.passthrough", name = name),
			Self::Restart => stencil_i18n::tr!("model.restart").into_owned(),
			Self::SignIn => stencil_i18n::tr!("model.sign_in").into_owned(),
		}
	}

	/// The button's node key (and its click action).
	pub const fn key(self) -> &'static str {
		match self {
			Self::RetryInstall => "retry",
			Self::Passthrough => "passthrough",
			Self::Restart => "restart",
			Self::SignIn => "sign-in",
		}
	}
}

/// The color of a notice line (`omp.notice.<tone>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
	/// Neutral information.
	Info,
	/// Something worked.
	Success,
	/// Something degraded.
	Warning,
	/// Something failed.
	Error,
}

impl Tone {
	/// The role suffix and span token.
	pub const fn name(self) -> &'static str {
		match self {
			Self::Info => "info",
			Self::Success => "success",
			Self::Warning => "warning",
			Self::Error => "error",
		}
	}
}

/// How far an adapter install got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupState {
	/// Installing.
	Running,
	/// Installed.
	Done,
	/// The install failed.
	Failed,
}

/// One transcript entry.
#[derive(Clone, Debug)]
pub enum Entry {
	/// The opening card (agent logo, name, version, tip).
	Welcome,
	/// A user prompt.
	User(User),
	/// One assistant turn.
	Turn(Box<Turn>),
	/// A line from the app.
	Notice {
		/// Its color.
		tone: Tone,
		/// The text.
		text: String,
		/// Where the text links to (a saved file's `file://` URL).
		href: Option<String>,
	},
	/// A failure card (`omp.error`) with optional buttons.
	Error {
		/// The head line ("Claude Code exited (exit status: 1)").
		title:   String,
		/// A badge after the title (an RPC code, an exit status).
		code:    Option<String>,
		/// The details (several lines, e.g. the agent's stderr tail).
		message: String,
		/// Buttons under the message.
		actions: Vec<CardAction>,
	},
	/// The adapter install card.
	Setup {
		/// The agent's name ("Setting up {name}").
		name:   String,
		/// The current step.
		step:   String,
		/// Installer output lines.
		output: Vec<String>,
		/// How far it got.
		state:  SetupState,
	},
	/// The agent's release notes (`omp.changelog`). For the user alone: they
	/// never reach the agent, a copy or a stored session. `None` once a newer
	/// card replaced it: it draws nothing, and no entry's index moves.
	News(Option<Notes>),
	/// A side question (`/btw`). For the user alone, like the release notes.
	Aside(Box<Aside>),
}

/// How a side question went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AsideStatus {
	/// Being answered.
	Live,
	/// Answered.
	Done,
	/// Stopped before its answer ended.
	Stopped,
	/// It couldn't be asked or answered, and why.
	Failed(String),
}

/// A side question and its answer, shown where it was asked.
#[derive(Clone, Debug)]
pub struct Aside {
	/// What the user asked.
	pub question: String,
	/// The answer so far (Markdown).
	pub answer:   String,
	/// The call it runs: its id and title.
	pub call:     Option<(String, String)>,
	/// A call came after the last text: the next one is its own paragraph.
	pub split:    bool,
	/// How it went.
	pub status:   AsideStatus,
	/// Folded to one line.
	pub folded:   bool,
}

impl Aside {
	/// `question`, just asked.
	pub const fn new(question: String) -> Self {
		Self {
			question,
			answer: String::new(),
			call: None,
			split: false,
			status: AsideStatus::Live,
			folded: false,
		}
	}

	/// Appends `text` to the answer.
	pub fn say(&mut self, text: &str) {
		if std::mem::take(&mut self.split) && !self.answer.is_empty() {
			self.answer.truncate(self.answer.trim_end().len());
			self.answer.push_str("\n\n");
		}
		self.call = None;
		self.answer.push_str(text);
	}
}

/// A user prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
	/// What the user typed.
	pub text:        String,
	/// How many images went with it.
	pub images:      usize,
	/// Preview blob ids for the images with thumbnails.
	pub blobs:       Vec<String>,
	/// Resource links and embedded resources a replay carried, as chips.
	pub attachments: Vec<Attachment>,
	/// What went with the text, as sent or replayed: a rewind the agent can't
	/// make brings it to a new session. Bounded across the chat, the older
	/// ones going first.
	pub files:       Vec<acp::ContentBlock>,
	/// The replayed chunks' `messageId`: chunks of another id start another
	/// card.
	pub message:     Option<String>,
	/// The id of the session cursor right before it, once the agent told.
	pub cursor:      Option<String>,
	/// When it was sent (wall-clock ms).
	pub at:          u64,
}

impl User {
	/// A prompt of `text` sent at `at` with `images`, one optional preview
	/// blob each: those with one show as thumbnails, the rest are counted.
	pub fn live(text: String, images: Vec<Option<String>>, at: u64) -> Self {
		let mut user = Self::new(text, images.len(), at);
		user.blobs = images.into_iter().flatten().collect();
		user
	}

	/// A prompt of `text` with `images` images (counted, not shown), sent at
	/// `at`.
	pub const fn new(text: String, images: usize, at: u64) -> Self {
		Self {
			text,
			images,
			blobs: Vec::new(),
			attachments: Vec::new(),
			files: Vec::new(),
			message: None,
			cursor: None,
			at,
		}
	}
}

/// A resource shown as a chip (a resource link, an embedded resource, a
/// blob): its name, type and size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
	/// Its display name (the link's title or name, else the URI's last
	/// segment).
	pub name: String,
	/// Its URI.
	pub uri:  String,
	/// Its MIME type, when known.
	pub mime: Option<String>,
	/// Its size in bytes, when known.
	pub size: Option<u64>,
}

impl Attachment {
	/// A transcript chip for an ACP audio block.
	pub fn of_audio(audio: &acp::AudioContent) -> Self {
		let name = stencil_filetype::FileType::from_mime(&audio.mime_type)
			.map_or(audio.mime_type.as_str(), |kind| kind.label());
		Self {
			name: name.to_owned(),
			uri:  String::new(),
			mime: Some(audio.mime_type.clone()),
			size: Some(base64_len(&audio.data)),
		}
	}

	/// A `resource_link`.
	pub fn of_link(link: &acp::ResourceLink) -> Self {
		let name = link
			.title
			.as_deref()
			.filter(|t| !t.is_empty())
			.unwrap_or(&link.name);
		Self {
			name: if name.is_empty() {
				uri_name(&link.uri).to_owned()
			} else {
				name.to_owned()
			},
			uri:  link.uri.clone(),
			mime: link.mime_type.clone(),
			size: link.size.and_then(|s| u64::try_from(s).ok()),
		}
	}

	/// An embedded resource: text (its size is the text's) or a blob (its
	/// size decoded from the base64 length).
	pub fn of_resource(resource: &acp::EmbeddedResourceResource) -> Option<Self> {
		let (uri, mime, size) = match resource {
			acp::EmbeddedResourceResource::TextResourceContents(t) => {
				(&t.uri, t.mime_type.clone(), t.text.len() as u64)
			},
			acp::EmbeddedResourceResource::BlobResourceContents(b) => {
				(&b.uri, b.mime_type.clone(), base64_len(&b.blob))
			},
			_ => return None,
		};
		let name = stencil_encoding::percent::decode_str(uri_name(uri))
			.unwrap_or_else(|| uri_name(uri).into())
			.into_owned();
		Some(Self { name, uri: uri.clone(), mime, size: Some(size) })
	}
}

/// The last non-empty path segment of `uri` (the URI itself when it has
/// none).
fn uri_name(uri: &str) -> &str {
	let path = uri.split(['?', '#']).next().unwrap_or(uri);
	path.rsplit('/').find(|s| !s.is_empty()).unwrap_or(uri)
}

/// The decoded size of base64 `data` (whitespace and padding ignored).
fn base64_len(data: &str) -> u64 {
	let chars = data
		.bytes()
		.filter(|b| !b.is_ascii_whitespace() && *b != b'=')
		.count() as u64;
	chars * 3 / 4
}

/// Whether a content block is meant for the model only
/// (`annotations.audience` is exactly `["assistant"]`): not shown.
pub fn assistant_only(block: &acp::ContentBlock) -> bool {
	let annotations = match block {
		acp::ContentBlock::Text(t) => t.annotations.as_ref(),
		acp::ContentBlock::Image(i) => i.annotations.as_ref(),
		acp::ContentBlock::Audio(a) => a.annotations.as_ref(),
		acp::ContentBlock::ResourceLink(l) => l.annotations.as_ref(),
		acp::ContentBlock::Resource(r) => r.annotations.as_ref(),
		_ => None,
	};
	matches!(annotations.and_then(|a| a.audience.as_deref()), Some([acp::Role::Assistant]))
}

/// Where a turn stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnStatus {
	/// Streaming.
	Live,
	/// Finished.
	Done,
	/// The prompt request failed.
	Error,
	/// Cancelled by the user.
	Interrupted,
}

/// Token counts of one turn (`PromptResponse.usage`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tokens {
	/// All tokens.
	pub total:       u64,
	/// Input tokens.
	pub input:       u64,
	/// Output tokens.
	pub output:      u64,
	/// Prompt tokens read from the cache (`cachedReadTokens`).
	pub cache_read:  u64,
	/// Prompt tokens written to the cache (`cachedWriteTokens`).
	pub cache_write: u64,
}

impl Sum for Tokens {
	fn sum<I: Iterator<Item = Self>>(parts: I) -> Self {
		parts.fold(Self::default(), |sum, part| Self {
			total:       sum.total + part.total,
			input:       sum.input + part.input,
			output:      sum.output + part.output,
			cache_read:  sum.cache_read + part.cache_read,
			cache_write: sum.cache_write + part.cache_write,
		})
	}
}

/// A failed prompt request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
	/// The JSON-RPC error code.
	pub code:    i64,
	/// Its message.
	pub message: String,
}

/// One assistant turn: thoughts, text and tool calls in arrival order.
#[derive(Clone, Debug)]
pub struct Turn {
	/// The parts, in order.
	pub blocks:      Vec<Block>,
	/// Calls subagents made: each is a child of a call in `blocks` (or of
	/// another nested call) through [`Tool::parent`] / [`Tool::children`],
	/// never a block of its own.
	pub nested:      Vec<Tool>,
	/// Where it stands.
	pub status:      TurnStatus,
	/// When it started (wall-clock ms).
	pub started:     u64,
	/// How long it ran, once ended (ms).
	pub took:        Option<u64>,
	/// When the agent first sent anything for it (wall-clock ms).
	pub first:       Option<u64>,
	/// Its tokens, when the agent reported them.
	pub usage:       Option<Tokens>,
	/// What it cost, when the session's cost moved during it.
	pub cost:        Option<Cost>,
	/// Why it stopped early ("Stopped at the output limit").
	pub warning:     Option<String>,
	/// The failed request, for `TurnStatus::Error`.
	pub error:       Option<Failure>,
	/// The agent's token accounting (`PromptResponse._meta.quota`): cached
	/// tokens and the per-model split for the usage footer's tooltip.
	pub quota:       Option<stencil_acp::ext::Quota>,
	/// What started an agent-initiated turn ("Background", "Goal"); `None`
	/// for a turn answering a prompt.
	pub source:      Option<String>,
	/// The agent's per-turn status line (fast-agent's
	/// `_meta["openhands.dev/metrics"].status_line`), shown in the footer.
	pub status_line: Option<String>,
	/// The `messageId` of the last text or thought block: a chunk of another
	/// id starts a new block.
	pub message:     Option<String>,
	/// The session cursor after what the agent did last when it told it.
	pub cursor:      Option<ext::Cursor>,
}

impl Turn {
	/// An empty turn in `status`, started at `now`.
	pub const fn new(status: TurnStatus, now: u64) -> Self {
		Self {
			blocks: Vec::new(),
			nested: Vec::new(),
			status,
			started: now,
			took: None,
			first: None,
			usage: None,
			cost: None,
			warning: None,
			error: None,
			quota: None,
			source: None,
			status_line: None,
			message: None,
			cursor: None,
		}
	}

	/// Whether `anchor` is right after the last thing the agent did in the
	/// turn.
	pub fn ends_at(&self, anchor: &ext::Anchor) -> bool {
		use ext::Anchor::{AfterCompaction, AfterMessage, AfterThought, AfterTool};
		self.blocks.iter().rev().find_map(|block| match block {
			Block::Text(_, id) => {
				Some(matches!((id, anchor), (Some(id), AfterMessage(at)) if id == at))
			},
			Block::Thinking(_) => {
				Some(matches!((&self.message, anchor), (Some(id), AfterThought(at)) if id == at))
			},
			Block::Tool(tool) => Some(matches!(anchor, AfterTool(at) if tool.id == *at)),
			Block::Compaction(c) => Some(matches!(anchor, AfterCompaction(at) if c.id == *at)),
			_ => None,
		}) == Some(true)
	}

	/// Whether the turn made calls after its last message with an id.
	pub fn calls_after_message(&self) -> bool {
		self
			.blocks
			.iter()
			.rev()
			.take_while(|block| !matches!(block, Block::Text(_, Some(_))))
			.any(|block| matches!(block, Block::Tool(_)))
	}

	/// The `messageId` of the turn's last text block that has one: where a
	/// rewind to the next prompt cuts the session.
	pub fn last_message(&self) -> Option<&str> {
		self.blocks.iter().rev().find_map(|b| match b {
			Block::Text(_, Some(id)) => Some(id.as_str()),
			_ => None,
		})
	}
}

/// A part of a turn.
#[derive(Clone, Debug)]
pub enum Block {
	/// Markdown text and the `messageId` its chunks carried.
	Text(String, Option<String>),
	/// A thought.
	Thinking(Thinking),
	/// A tool call.
	Tool(Box<Tool>),
	/// The agent's plan (one per turn, replaced on update).
	Plan(Vec<acp::PlanEntry>),
	/// A plan the agent keeps by id (`plan_update`), one per `planId`,
	/// replaced in place on each update.
	PlanDoc(PlanDoc),
	/// An image, by blob id.
	Image(String),
	/// An agent notice (`notice`), in arrival order.
	Notice(Notice),
	/// A context compaction (`compaction_update`), one per `compactionId`.
	Compaction(Compaction),
	/// A resource the agent sent that isn't drawn inline (a blob resource),
	/// as a chip.
	Attachment(Attachment),
}

/// A plan by id (`plan_update` / `plan_removed`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanDoc {
	/// `planId` (the fold key is `<id>/plan`).
	pub id:      String,
	/// What the latest update said.
	pub body:    PlanBody,
	/// `plan_removed` hid it.
	pub removed: bool,
}

/// The content of a [`PlanDoc`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanBody {
	/// Structured entries (the checklist).
	Items(Vec<acp::PlanEntry>),
	/// Inline Markdown.
	Markdown(String),
	/// A file holding the plan.
	File {
		/// Its URI.
		uri:  String,
		/// Its text, read when the update arrived (a local `file://` URI);
		/// `None` shows the URI as a link.
		text: Option<String>,
	},
}

/// An agent's advisory message (ACP `notice`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
	/// Its color, from the severity.
	pub tone:        Tone,
	/// The line that stands alone.
	pub title:       String,
	/// Detail or guidance under it.
	pub description: Option<String>,
}

/// Where a context compaction stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionStatus {
	/// Compacting.
	Running,
	/// Compacted.
	Done,
	/// It failed.
	Failed,
	/// It was cancelled (or its turn ended first).
	Cancelled,
}

/// A context compaction, patched by `compaction_update` and grown by
/// `compaction_summary_chunk`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compaction {
	/// `compactionId` (the fold key is `<id>/compaction`).
	pub id:      String,
	/// Where it stands.
	pub status:  CompactionStatus,
	/// The summary of the earlier conversation it kept.
	pub summary: String,
	/// Why it failed.
	pub error:   Option<String>,
	/// When it started (wall-clock ms).
	pub started: u64,
	/// How long it ran, once settled (ms).
	pub took:    Option<u64>,
}

/// A thought.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thinking {
	/// Its text.
	pub text:    String,
	/// When it started (wall-clock ms).
	pub started: u64,
	/// How long it lasted, once another block followed (ms).
	pub took:    Option<u64>,
}

/// A tool call's state as the tool node shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
	/// Not started.
	Pending,
	/// Running.
	Running,
	/// Finished.
	Done,
	/// Failed.
	Error,
	/// Cut off by an interrupted turn.
	Cancelled,
}

impl ToolStatus {
	/// The status ACP reports.
	pub const fn from_acp(status: acp::ToolCallStatus) -> Self {
		match status {
			acp::ToolCallStatus::InProgress => Self::Running,
			acp::ToolCallStatus::Completed => Self::Done,
			acp::ToolCallStatus::Failed => Self::Error,
			_ => Self::Pending,
		}
	}

	/// Whether the call has settled.
	pub const fn settled(self) -> bool {
		matches!(self, Self::Done | Self::Error | Self::Cancelled)
	}

	/// The `status` prop.
	pub const fn name(self) -> &'static str {
		match self {
			Self::Pending => "pending",
			Self::Running => "running",
			Self::Done => "done",
			Self::Error => "error",
			Self::Cancelled => "cancelled",
		}
	}
}

/// Terminal output an agent streams in a tool's `_meta` (`terminal_info`,
/// `terminal_output`, `terminal_exit`: the Zed convention), kept for display.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TermBuf {
	/// The terminal's id.
	pub id:     String,
	/// Everything it printed.
	pub output: String,
	/// Its exit code, once it exited.
	pub exit:   Option<i32>,
	/// Whether it exited, also when no exit code came (Claude reports none
	/// for a command that went to the background).
	pub ended:  bool,
}

/// One tool call, merged from `tool_call` and its `tool_call_update`s.
#[derive(Clone, Debug)]
pub struct Tool {
	/// `toolCallId`.
	pub id:         String,
	/// omp's tool name (`bash`, `read`, `edit`, …; see [`tool_name`]).
	pub name:       String,
	/// The name the agent gave (`_meta.tool_name`, `_meta.claudeCode.toolName`
	/// or `name`), before aliasing.
	pub given:      Option<String>,
	/// The call's `_meta`, merged across updates: top-level keys replace,
	/// `claudeCode` merges by key (so `PostToolUse`'s
	/// `claudeCode.toolResponse` stays next to `toolName`). Terminal output
	/// is not kept here (see [`Tool::term`]).
	pub meta:       acp::Meta,
	/// The call that spawned this one (a subagent's call): Claude's
	/// `_meta.claudeCode.parentToolUseId`, or the Codex collab call whose
	/// receiver thread made it.
	pub parent:     Option<String>,
	/// The ids of the calls this one's subagents made, in arrival order (they
	/// live in [`Turn::nested`]).
	pub children:   Vec<String>,
	/// What this call's subagents said (message chunks addressed to it).
	pub said:       String,
	/// What this call's subagents thought.
	pub thought:    String,
	/// ACP's title.
	pub title:      String,
	/// ACP's kind.
	pub kind:       acp::ToolKind,
	/// Where it stands.
	pub status:     ToolStatus,
	/// What it produced.
	pub content:    Vec<acp::ToolCallContent>,
	/// The files it touches.
	pub locations:  Vec<acp::ToolCallLocation>,
	/// Its raw input.
	pub raw_input:  Option<Value>,
	/// Its raw output.
	pub raw_output: Option<Value>,
	/// When it started (wall-clock ms).
	pub started:    u64,
	/// How long it ran, once settled (ms).
	pub took:       Option<u64>,
	/// Terminal output streamed in `_meta`.
	pub term:       Option<TermBuf>,
	/// Uploaded images as (content index, blob id): `image` content items
	/// (a live read's first one from the file it read), and `resource_link`
	/// items naming a local image file (Codex's `view_image` sends only the
	/// path), in content order.
	pub images:     Vec<(usize, String)>,
	/// A state note the card shows (`disconnected`: a subagent whose session
	/// ended without a result, `needs input`: one waiting for the user).
	pub note:       Option<&'static str>,
}

impl Tool {
	/// A call with nothing known but its id, started at `now`.
	pub fn new(id: String, now: u64) -> Self {
		Self {
			id,
			name: "tool".to_owned(),
			given: None,
			meta: acp::Meta::new(),
			parent: None,
			children: Vec::new(),
			said: String::new(),
			thought: String::new(),
			title: String::new(),
			kind: acp::ToolKind::Other,
			status: ToolStatus::Pending,
			content: Vec::new(),
			locations: Vec::new(),
			raw_input: None,
			raw_output: None,
			started: now,
			took: None,
			term: None,
			images: Vec::new(),
			note: None,
		}
	}

	/// The blob id of the image uploaded for content item `index`.
	pub fn image(&self, index: usize) -> Option<&str> {
		self
			.images
			.iter()
			.find(|(i, _)| *i == index)
			.map(|(_, blob)| blob.as_str())
	}

	/// Whether this Bash or Monitor call settled while its process runs on: the
	/// agent left its terminal open (a foreground command's result carries its
	/// `terminal_exit`), and closes it when the process ends.
	pub fn detached(&self) -> bool {
		(self.name == "bash" || self.given.as_deref() == Some("Monitor"))
			&& self.status == ToolStatus::Done
			&& self.term.as_ref().is_some_and(|t| !t.ended)
	}

	/// Re-derives [`Tool::name`] (see [`tool_name`]).
	pub fn resolve(&mut self) {
		self.name = tool_name(self).into_owned();
	}

	/// Whether this call joins a run of reads drawn as one group (omp's
	/// `ReadToolGroupComponent`): a `read` of a file, not of a URL.
	pub fn groups_as_read(&self) -> bool {
		self.name == "read"
			&& self
				.raw_input
				.as_ref()
				.is_none_or(|i| i.get("url").is_none())
	}

	/// The terminal ids this call shows: `terminal` content, then the
	/// `_meta` buffer's.
	pub fn terminals(&self) -> impl Iterator<Item = &str> {
		self
			.content
			.iter()
			.filter_map(|c| match c {
				acp::ToolCallContent::Terminal(t) => Some(&*t.terminal_id.0),
				_ => None,
			})
			.chain(self.term.as_ref().map(|t| t.id.as_str()))
	}
}

/// The call a subagent's update belongs to, from its `_meta`: Claude's
/// `claudeCode.parentToolUseId`, else fast-agent's `parentToolCallId`.
pub fn meta_parent(meta: Option<&acp::Meta>) -> Option<String> {
	meta?
		.get("claudeCode")
		.and_then(|c| c.get("parentToolUseId"))
		.and_then(Value::as_str)
		.filter(|s| !s.is_empty())
		.map(str::to_owned)
		.or_else(|| ext::parent_tool_call(meta))
}

/// The name an agent gave a tool, from a call's `_meta` (`tool_name`, then
/// `claudeCode.toolName`).
pub fn meta_name(meta: Option<&acp::Meta>) -> Option<String> {
	let meta = meta?;
	meta
		.get("tool_name")
		.and_then(Value::as_str)
		.or_else(|| meta.get("claudeCode")?.get("toolName")?.as_str())
		.filter(|s| !s.is_empty())
		.map(str::to_owned)
}

/// The canonical name of a call, from everything the call says about
/// itself: one per omp shape the view draws (`bash`, `proc`, `grep`, `glob`,
/// `find`, `read`, `edit`, `write`, `notebook`, `web_search`, `task`, `ask`,
/// `plan_mode`, `skill`, `todo`, `agent_control`, `review`, `compaction`,
/// `image` for image generation), an MCP call's `mcp__server__tool`, else
/// `tool`:
///
/// - MCP: a given `mcp__…` name; Codex `mcpToolCall` (`_meta.is_mcp_tool_call`
///   or `rawInput {server, tool}`) and Antigravity's `call_mcp_tool` (`rawInput
///   {ServerName, ToolName}`) → `mcp__<server>__<tool>`; Codex MCP startup
///   failures (title `mcp__<server>__startup`) keep their title.
/// - Codex items without a name: guardian reviews (`guardian_assessment:` ids)
///   → `review`; fuzzy file search (`fuzzyFileSearch.` ids) → `find`; collab
///   and legacy subagent items (`receiverThreadIds` / `agentThreadId`) →
///   `task`; `webSearch` → `web_search`; `contextCompaction` → `compaction`;
///   `fileChange` → `edit` (`write` when it adds exactly one file).
/// - A given name through the aliases (Claude's tools, Codex's `exec_command` /
///   `write_stdin` / `view_image`, Antigravity's `run_command` / `edit_file` /
///   `manage_task` / …, common ACP agents'). Codex names non-terminal commands
///   `exec_command` too: their kind decides (`read` → `read`, or `glob` for
///   `List files …`; `search` → `grep`).
/// - Else ACP's kind; an unknown given name (a Codex dynamic tool, a Claude
///   tool without a shape) is `tool`.
pub fn tool_name(tool: &Tool) -> Cow<'static, str> {
	if let Some(mcp) = mcp_name(tool) {
		return Cow::Owned(mcp);
	}
	let input = |key: &str| tool.raw_input.as_ref().and_then(|i| i.get(key));
	if tool.id.starts_with("guardian_assessment:") {
		return Cow::Borrowed("review");
	}
	if tool.id.starts_with("fuzzyFileSearch.") {
		return Cow::Borrowed("find");
	}
	if input("receiverThreadIds").is_some()
		|| input("senderThreadId").is_some()
		|| (input("agentThreadId").is_some() && input("activityKind").is_some())
	{
		return Cow::Borrowed("task");
	}
	if input("type").and_then(Value::as_str) == Some("webSearch")
		|| (tool.given.is_none() && input("query").is_some() && input("action").is_some())
	{
		return Cow::Borrowed("web_search");
	}
	if let Some(given) = tool.given.as_deref() {
		return Cow::Borrowed(alias(&given.to_ascii_lowercase(), tool));
	}
	Cow::Borrowed(match tool.kind {
		_ if tool.title == "Run invoke_subagent" => "task",
		acp::ToolKind::Think if tool.title == "Compact conversation" => "compaction",
		acp::ToolKind::Edit if adds_one_file(tool) => "write",
		acp::ToolKind::Edit | acp::ToolKind::Delete | acp::ToolKind::Move => "edit",
		acp::ToolKind::Read | acp::ToolKind::Search => by_kind(tool),
		acp::ToolKind::Execute => "bash",
		acp::ToolKind::Fetch => "read",
		acp::ToolKind::SwitchMode => "plan_mode",
		_ => "tool",
	})
}

/// A given name (lowercased) through the aliases.
fn alias(given: &str, tool: &Tool) -> &'static str {
	match given {
		"bash" | "powershell" | "shell" | "local_shell" | "run_shell_command" | "run_command" => {
			"bash"
		},
		"exec_command" => match tool.kind {
			acp::ToolKind::Read | acp::ToolKind::Search => by_kind(tool),
			_ => "bash",
		},
		"write_stdin" | "bashoutput" | "taskoutput" | "killshell" | "killbash" | "manage_task" => {
			"proc"
		},
		"read" | "read_file" | "view_image" | "webfetch" | "web_fetch" | "fetch" => "read",
		"notebookedit" | "notebookread" => "notebook",
		"edit" | "multiedit" | "apply_patch" | "patch" | "replace" | "str_replace" | "edit_file" => {
			"edit"
		},
		"write" | "write_file" | "create_file" => "write",
		"grep" | "search_file_content" => "grep",
		"glob" | "ls" | "list_directory" => "glob",
		"find" | "fuzzy_file_search" => "find",
		"websearch" | "web_search" | "google_web_search" | "search_web" => "web_search",
		"task" | "agent" | "invoke_subagent" => "task",
		"todowrite" | "todo" | "taskcreate" | "taskupdate" | "tasklist" | "taskget"
		| "updatetodos" => "todo",
		"exitplanmode" | "enterplanmode" | "createplan" => "plan_mode",
		"askuserquestion" | "ask" => "ask",
		"skill" => "skill",
		"sendmessage" | "taskstop" | "listagents" | "monitor" | "send_message"
		| "manage_subagents" => "agent_control",
		"compact" => "compaction",
		"generateimage" | "generate_image" | "image_generation" | "imagegeneration" => "image",
		_ => "tool",
	}
}

/// A read- or search-kind call without a telling name (Codex's non-terminal
/// commands): `List files …` → `glob`, other reads → `read`, searches → `grep`.
fn by_kind(tool: &Tool) -> &'static str {
	match tool.kind {
		acp::ToolKind::Search => "grep",
		_ if tool.title.starts_with("List files") => "glob",
		_ => "read",
	}
}

/// Whether the call's diffs add exactly one file (Codex `fileChange` with one
/// `add` block: omp's write).
fn adds_one_file(tool: &Tool) -> bool {
	let mut diffs = tool.content.iter().filter_map(|c| match c {
		acp::ToolCallContent::Diff(d) => Some(d),
		_ => None,
	});
	matches!((diffs.next(), diffs.next()), (Some(d), None) if d.old_text.is_none())
}

/// An MCP call's `mcp__server__tool` name.
fn mcp_name(tool: &Tool) -> Option<String> {
	if let Some(given) = tool.given.as_deref()
		&& given.starts_with("mcp__")
	{
		return Some(given.to_owned());
	}
	let input = tool.raw_input.as_ref();
	let field = |key: &str| input?.get(key)?.as_str().filter(|s| !s.is_empty());
	let flagged = tool
		.meta
		.get("is_mcp_tool_call")
		.and_then(Value::as_bool)
		.unwrap_or(false);
	if let (Some(server), Some(name)) = (field("server"), field("tool"))
		&& (flagged || input.is_some_and(|i| i.get("arguments").is_some()))
	{
		return Some(format!("mcp__{server}__{name}"));
	}
	if tool.given.as_deref() == Some("call_mcp_tool")
		&& let (Some(server), Some(name)) = (field("ServerName"), field("ToolName"))
	{
		return Some(format!("mcp__{server}__{name}"));
	}
	if flagged && let Some(rest) = tool.title.strip_prefix("mcp.") {
		let (server, name) = rest.split_once('.')?;
		return Some(format!("mcp__{server}__{name}"));
	}
	(tool.given.is_none() && tool.title.starts_with("mcp__") && !tool.title.contains(' '))
		.then(|| tool.title.clone())
}
