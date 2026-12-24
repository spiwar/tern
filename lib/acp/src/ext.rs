//! Vendor extensions agents speak beyond the schema.
//!
//! Both adapters (claude-agent-acp, codex-acp):
//!
//! - Steering: the `_session/steering` request `{sessionId, prompt, _meta:
//!   {steering: {idleBehavior}}}` answered with `{outcome}`; advertised by
//!   `InitializeResponse._meta.steering.supported`.
//! - Account status: the `_auth/status_update` notification `{authStatus:
//!   {kind, label, detail?, account?, vendor?}}`.
//! - Quota: `session/prompt` results carry `_meta.quota: {token_count:
//!   {totalTokens, …}, model_usage: [{model, token_count}]}`.
//! - Rate limits: Claude's `usage_update._meta["_claude/rateLimit"]` `{status,
//!   rateLimitType?, utilization?, resetsAt?, unifiedWindows?: {<window>:
//!   {status?, utilization?, resetsAt?}}}`. Agents that advertise
//!   `agentCapabilities.quota` also answer `quota/status` and push
//!   `quota/status_update` ([`QuotaStatus`], ACP unstable).
//! - Subagents: `session/update`s tagged `subagent_spawned`
//!   `{subagentSessionId, name, task, prompt?}` and `subagent_state_update`
//!   `{subagentSessionId, state}` on the owner session.
//! - API keys: auth methods carrying `_meta["api-key"]` take a key in
//!   `authenticate._meta["api-key"]` ([`ApiKeyPrompt`]; Gemini too).
//! - Fork points: `session/fork._meta.jetbrains.air.fork {version: 1,
//!   messageId, messageFingerprint?, messageOccurrence?}` forks up to a message
//!   ([`fork_meta`], [`fingerprint`]); both read it from any client.
//!
//! Other agents:
//!
//! - Cursor's `cursor/*` requests and notifications: [`cursor`].
//! - The legacy `models` state and `session/set_model` (Gemini, Qwen,
//!   `OpenCode`, Grok): [`legacy`].
//! - Codex without AIR: `session_info_update._meta.codex` ([`CodexStatus`]).
//! - Qwen: `_qwencode/start_turn` / `_qwencode/end_turn` around turns it starts
//!   itself ([`AgentTurn`]), `agentCapabilities._meta.imageCapability`
//!   ([`ImageLimits`]).
//! - fast-agent: `_meta.parentToolCallId` ([`parent_tool_call`]) and
//!   `_meta["openhands.dev/metrics"].status_line` ([`status_line`]).
//! - Kimi, Qwen: auth methods in an error's `data.authMethods`
//!   ([`error_auth_methods`]).
//! - Antigravity: its step list as `update_steps` tool calls ([`steps`]),
//!   steering by another `session/prompt` ([`prompt_steering`]), and AIR's fork
//!   points by `messageId` alone, from 1.6.0 ([`message_cut`]).
//!
//! Parsing is lenient: unknown strings and missing optional fields degrade
//! to `None` (or [`AuthKind::Other`]) instead of failing.

pub mod cursor;
pub mod legacy;

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{acp, news::Version};

/// `value[key]` as an owned string; `None` when absent or not a string.
fn text(value: &Value, key: &str) -> Option<String> {
	value.get(key)?.as_str().map(str::to_owned)
}

/// The first Antigravity release trusted to cut `session/fork` at a message.
/// 1.5.28 introduced it, but until 1.6.0 it could fail on a session configured
/// before its first prompt, as a saved model does.
const ANTIGRAVITY_CUT: (u64, u64, u64) = (1, 6, 0);

/// Whether the agent's `session/fork` takes a fork point ([`fork_meta`])
/// without its launch saying so.
///
/// Antigravity advertises only the plain fork, so its version decides.
pub fn message_cut(init: &acp::InitializeResponse) -> bool {
	init.agent_info.as_ref().is_some_and(|info| {
		info.name == ANTIGRAVITY
			&& Version::parse(&info.version)
				.is_some_and(|v| (v.major, v.minor, v.patch) >= ANTIGRAVITY_CUT)
	})
}

/// `_session/steering` (request).
pub const STEERING: &str = "_session/steering";

/// Whether `initialize` advertised steering (`_meta.steering.supported ==
/// true`).
pub fn steering(init: &acp::InitializeResponse) -> bool {
	init
		.meta
		.as_ref()
		.and_then(|meta| meta.get("steering"))
		.and_then(|steering| steering.get("supported"))
		.and_then(Value::as_bool)
		.unwrap_or(false)
}

/// Antigravity's `agentInfo.name` (`agy acp`).
const ANTIGRAVITY: &str = "Antigravity ACP Server";

/// Whether the agent steers its running turn with another `session/prompt`.
///
/// Antigravity, which advertises nothing for it, answers the prompt before
/// `end_turn` at once and carries the turn on under the new one.
pub fn prompt_steering(init: &acp::InitializeResponse) -> bool {
	init
		.agent_info
		.as_ref()
		.is_some_and(|info| info.name == ANTIGRAVITY)
}

/// `_session/steering` params: `{sessionId, prompt, _meta: {steering:
/// {idleBehavior: "promptRequired"}}}`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SteerRequest {
	/// The session whose running turn takes the input.
	session_id: acp::SessionId,
	/// What to inject.
	prompt:     Vec<acp::ContentBlock>,
	/// Asks for `promptRequired` instead of a detached turn when idle.
	#[serde(rename = "_meta")]
	meta:       Value,
}

impl SteerRequest {
	/// Steers `session`'s running turn with `prompt`.
	pub fn new(session: acp::SessionId, prompt: Vec<acp::ContentBlock>) -> Self {
		Self {
			session_id: session,
			prompt,
			meta: json!({ "steering": { "idleBehavior": "promptRequired" } }),
		}
	}
}

/// The `_session/steering` answer's `outcome`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SteerOutcome {
	/// Joined the running turn.
	Injected,
	/// No turn was running; the agent started a detached one.
	StartedNewTurn,
	/// No turn was running; send it as `session/prompt` instead.
	PromptRequired,
	/// The agent could not steer.
	Failed,
}

impl SteerOutcome {
	/// The outcome of a `_session/steering` result; `None` when unrecognized.
	pub fn parse(result: &Value) -> Option<Self> {
		match result.get("outcome")?.as_str()? {
			"injected" => Some(Self::Injected),
			"startedNewTurn" => Some(Self::StartedNewTurn),
			"promptRequired" => Some(Self::PromptRequired),
			"failed" => Some(Self::Failed),
			_ => None,
		}
	}
}

/// `_auth/status_update`'s `authStatus`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct AuthStatus {
	/// How the agent is signed in.
	pub kind:    AuthKind,
	/// What to show ("Claude Max", "Not logged in").
	pub label:   String,
	/// A secondary line (key helper, gateway host).
	#[serde(default)]
	pub detail:  Option<String>,
	/// The signed-in account.
	#[serde(default)]
	pub account: Option<Account>,
	/// The provider behind the account.
	#[serde(default)]
	pub vendor:  Option<String>,
}

/// How an agent is signed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthKind {
	/// A subscription account.
	Account,
	/// An API key.
	ApiKey,
	/// A custom model gateway.
	Gateway,
	/// A cloud provider (Bedrock, Vertex).
	External,
	/// Signed out.
	None,
	/// A kind this client doesn't know.
	#[serde(other)]
	Other,
}

/// A signed-in account.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Account {
	/// The account's email.
	#[serde(default)]
	pub email:        Option<String>,
	/// Its organization.
	#[serde(default)]
	pub organization: Option<String>,
	/// Its plan ("max", "plus").
	#[serde(default)]
	pub plan:         Option<String>,
}

/// `PromptResponse._meta.quota` (`token_count` + `model_usage`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quota {
	/// All tokens of the turn's main loop.
	pub total:     u64,
	/// Input tokens.
	pub input:     u64,
	/// Cached input tokens.
	pub cached:    u64,
	/// Output tokens.
	pub output:    u64,
	/// Reasoning output tokens.
	pub reasoning: u64,
	/// Per-model totals, subagents and compaction included.
	pub models:    Vec<ModelUsage>,
}

/// One model's share of a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelUsage {
	/// The model id.
	pub model: String,
	/// Its total tokens.
	pub total: u64,
}

impl Quota {
	/// From the whole `session/prompt` result JSON.
	pub fn from_response(result: &Value) -> Option<Self> {
		let quota = result.pointer("/_meta/quota")?;
		let count = quota.get("token_count").filter(|count| count.is_object())?;
		let tokens = |key: &str| count.get(key).and_then(Value::as_u64).unwrap_or(0);
		let models = quota
			.get("model_usage")
			.and_then(Value::as_array)
			.into_iter()
			.flatten()
			.filter_map(|usage| {
				Some(ModelUsage {
					model: usage.get("model")?.as_str()?.to_owned(),
					total: usage
						.pointer("/token_count/totalTokens")
						.and_then(Value::as_u64)
						.unwrap_or(0),
				})
			})
			.collect();
		Some(Self {
			total: tokens("totalTokens"),
			input: tokens("inputTokens"),
			cached: tokens("cachedInputTokens"),
			output: tokens("outputTokens"),
			reasoning: tokens("reasoningOutputTokens"),
			models,
		})
	}
}

/// Claude's `usage_update._meta["_claude/rateLimit"]`.
#[derive(Clone, Debug, PartialEq)]
pub struct RateLimit {
	/// Whether requests still go through.
	pub status:      LimitStatus,
	/// `rateLimitType`: `five_hour`, `seven_day`, ….
	pub window:      Option<String>,
	/// How much of the window is used, `0..=1`.
	pub utilization: Option<f64>,
	/// When the window resets, Unix seconds.
	pub resets_at:   Option<i64>,
}

/// A rate limit's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitStatus {
	/// Under the limit.
	Allowed,
	/// Close to the limit (`allowed_warning`).
	Warning,
	/// Over the limit.
	Rejected,
}

impl LimitStatus {
	/// From a limit's `status`; `None` when it isn't a known one.
	fn parse(status: &Value) -> Option<Self> {
		match status.as_str()? {
			"allowed" => Some(Self::Allowed),
			"allowed_warning" => Some(Self::Warning),
			"rejected" => Some(Self::Rejected),
			_ => None,
		}
	}
}

impl RateLimit {
	/// From a `usage_update`'s `_meta`: the limit the event is about, then the
	/// other plan windows (`five_hour`, `seven_day`) it lists in
	/// `unifiedWindows`. Limits with an unknown status are left out, and so is
	/// the event's own without one; a listed window without one is allowed.
	pub fn from_meta(meta: Option<&acp::Meta>) -> Vec<Self> {
		let Some(event) = meta.and_then(|meta| meta.get("_claude/rateLimit")) else {
			return Vec::new();
		};
		let window = |name: &str| {
			let entry = event.get("unifiedWindows")?.get(name)?.as_object()?;
			let status = match entry.get("status") {
				Some(status) => LimitStatus::parse(status)?,
				None => LimitStatus::Allowed,
			};
			Some(Self { window: Some(name.to_owned()), ..Self::read(entry, status) })
		};
		let mut limits = Vec::new();
		if let Some(entry) = event.as_object()
			&& let Some(status) = entry.get("status").and_then(LimitStatus::parse)
		{
			let mut limit = Self::read(entry, status);
			// The event may leave out what its window's own entry says.
			if let Some(own) = limit.window.as_deref().and_then(window) {
				limit.utilization = limit.utilization.or(own.utilization);
				limit.resets_at = limit.resets_at.or(own.resets_at);
			}
			limits.push(limit);
		}
		for name in ["five_hour", "seven_day"] {
			if limits.iter().all(|l| l.window.as_deref() != Some(name)) {
				limits.extend(window(name));
			}
		}
		limits
	}

	/// One limit object, in the given state.
	fn read(limit: &acp::Meta, status: LimitStatus) -> Self {
		Self {
			status,
			window: limit
				.get("rateLimitType")
				.and_then(Value::as_str)
				.map(str::to_owned),
			utilization: limit.get("utilization").and_then(Value::as_f64),
			resets_at: limit.get("resetsAt").and_then(Value::as_i64),
		}
	}
}

/// `quota/status` (request): the account's quota snapshot ([`QuotaStatus`]).
pub const QUOTA_STATUS: &str = "quota/status";
/// `quota/status_update` (notification): a new quota snapshot, sent whenever
/// it changes.
pub const QUOTA_STATUS_UPDATE: &str = "quota/status_update";

/// Whether the raw `initialize` result advertises `agentCapabilities.quota`,
/// ACP's unstable quota capability: the agent answers [`QUOTA_STATUS`] and
/// pushes [`QUOTA_STATUS_UPDATE`].
pub fn supports_quota_status(init: &Value) -> bool {
	init
		.pointer("/agentCapabilities/quota")
		.is_some_and(Value::is_object)
}

/// A quota snapshot: ACP's unstable `quota/status` answer and
/// `quota/status_update` params.
///
/// It lists every pool the agent knows, in display order, such as a plan's
/// usage limits or a model's weekly limit. Each snapshot replaces the last
/// one whole.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuotaStatus {
	/// The pools, in display order.
	pub pools: Vec<QuotaPool>,
}

/// An allowance usage counts against, such as `Plan usage` or `Opus weekly`.
#[derive(Clone, Debug, PartialEq)]
pub struct QuotaPool {
	/// `poolId`: a stable id, such as `plan` or `seven_day_opus`.
	pub id:     Option<String>,
	/// `label`: a display name.
	pub label:  Option<String>,
	/// `meters`, in display order.
	pub meters: Vec<QuotaMeter>,
}

/// One measurement of a [`QuotaPool`], such as its 5-hour or weekly window.
#[derive(Clone, Debug, PartialEq)]
pub struct QuotaMeter {
	/// `label`: a display name, such as `5-hour limit`.
	pub label:        Option<String>,
	/// `usedPercent`: how much of the limit is used, `0..=100` (more when
	/// over it).
	pub used_percent: Option<f64>,
	/// `window`: the window's length as an ISO 8601 duration (`PT5H`,
	/// `P7D`).
	pub window:       Option<String>,
	/// `resetsAt`: when the window resets, Unix seconds.
	pub resets_at:    Option<i64>,
	/// `status` (`ok`, `warning`, `exceeded`); `None` when absent or unknown.
	pub status:       Option<LimitStatus>,
}

impl QuotaStatus {
	/// From a `quota/status` answer or `quota/status_update` params; `None`
	/// without a `pools` list. Pools and meters that aren't objects are
	/// skipped.
	pub fn parse(value: &Value) -> Option<Self> {
		let pools = value.get("pools")?.as_array()?;
		Some(Self { pools: pools.iter().filter_map(QuotaPool::parse).collect() })
	}
}

impl QuotaPool {
	fn parse(pool: &Value) -> Option<Self> {
		pool.as_object()?;
		let meters = pool
			.get("meters")
			.and_then(Value::as_array)
			.map_or(&[][..], Vec::as_slice);
		Some(Self {
			id:     text(pool, "poolId"),
			label:  text(pool, "label"),
			meters: meters.iter().filter_map(QuotaMeter::parse).collect(),
		})
	}
}

impl QuotaMeter {
	fn parse(meter: &Value) -> Option<Self> {
		meter.as_object()?;
		let status = match meter.get("status").and_then(Value::as_str) {
			Some("ok") => Some(LimitStatus::Allowed),
			Some("warning") => Some(LimitStatus::Warning),
			Some("exceeded") => Some(LimitStatus::Rejected),
			_ => None,
		};
		Some(Self {
			label: text(meter, "label"),
			used_percent: meter.get("usedPercent").and_then(Value::as_f64),
			window: text(meter, "window"),
			resets_at: meter
				.get("resetsAt")
				.and_then(Value::as_str)
				.and_then(|at| at.parse::<jiff::Timestamp>().ok())
				.map(jiff::Timestamp::as_second),
			status,
		})
	}
}

/// `sessionUpdate` tag of [`Subagent::Spawned`].
pub(crate) const SUBAGENT_SPAWNED: &str = "subagent_spawned";
/// `sessionUpdate` tag of [`Subagent::State`].
pub(crate) const SUBAGENT_STATE: &str = "subagent_state_update";

/// Adapter-private subagent lifecycle updates (`subagent_spawned`,
/// `subagent_state_update`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subagent {
	/// A subagent started; its updates arrive on session `id`.
	Spawned {
		/// The child's `subagentSessionId`.
		id:     String,
		/// Its display name.
		name:   String,
		/// What it was asked to do.
		task:   String,
		/// The full prompt, when the adapter sends it.
		prompt: Option<String>,
	},
	/// A subagent settled.
	State {
		/// The child's `subagentSessionId`.
		id:    String,
		/// How it ended.
		state: SubagentState,
	},
}

/// How a subagent ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubagentState {
	/// It finished.
	Completed,
	/// It failed.
	Failed,
	/// It was stopped.
	Cancelled,
	/// It was lost (replay of an unfinished child).
	Disconnected,
}

impl Subagent {
	/// From a `session/update`'s `update` object; `None` when it is not a
	/// well-formed subagent update (other tags, missing ids, unknown states).
	pub(crate) fn parse(update: &Value) -> Option<Self> {
		let text = |key: &str| update.get(key).and_then(Value::as_str).map(str::to_owned);
		let id = text("subagentSessionId")?;
		match update.get("sessionUpdate")?.as_str()? {
			SUBAGENT_SPAWNED => Some(Self::Spawned {
				id,
				name: text("name").unwrap_or_default(),
				task: text("task").unwrap_or_default(),
				prompt: text("prompt"),
			}),
			SUBAGENT_STATE => {
				let state = match update.get("state")?.as_str()? {
					"completed" => SubagentState::Completed,
					"failed" => SubagentState::Failed,
					"cancelled" => SubagentState::Cancelled,
					"disconnected" => SubagentState::Disconnected,
					_ => return None,
				};
				Some(Self::State { id, state })
			},
			_ => None,
		}
	}
}

/// `_meta.codex` on a `session_info_update` (Codex without AIR): one of the
/// thread's status, archival, closing or a turn error per update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexStatus {
	/// `threadStatus`'s kind (`idle`, `active`, `systemError`, …).
	pub thread:   Option<String>,
	/// The thread was closed.
	pub closed:   bool,
	/// The thread was archived.
	pub archived: bool,
	/// A turn failed.
	pub error:    Option<CodexError>,
}

/// A Codex turn error (`_meta.codex.error`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexError {
	/// What went wrong.
	pub message:    String,
	/// Codex retries the turn on its own.
	pub will_retry: bool,
}

impl CodexStatus {
	/// From a `session_info_update`'s `_meta`; `None` without `codex` or
	/// when it carries none of the fields above.
	pub fn from_meta(meta: Option<&acp::Meta>) -> Option<Self> {
		let codex = meta?.get("codex")?;
		// `threadStatus` is `{type, activeFlags?}`; older Codex sent the bare
		// kind.
		let thread = codex.get("threadStatus").and_then(|status| {
			status
				.as_str()
				.or_else(|| status.get("type")?.as_str())
				.map(str::to_owned)
		});
		let flag = |key: &str| codex.get(key).and_then(Value::as_bool);
		let (closed, archived) = (flag("closed"), flag("archived"));
		let error = codex.get("error").and_then(|error| {
			Some(CodexError {
				message:    text(error, "message")?,
				will_retry: error
					.get("willRetry")
					.and_then(Value::as_bool)
					.unwrap_or(false),
			})
		});
		if thread.is_none() && closed.is_none() && archived.is_none() && error.is_none() {
			return None;
		}
		Some(Self {
			thread,
			closed: closed.unwrap_or(false),
			archived: archived.unwrap_or(false),
			error,
		})
	}
}

/// `_qwencode/start_turn`: Qwen starts a turn on its own (a background
/// notification or its goal). It comes as a request when Qwen waits for
/// admission: answer `{}` (or `{"accepted": false}` to defer the turn).
pub const QWEN_START_TURN: &str = "_qwencode/start_turn";
/// `_qwencode/end_turn` (notification): that turn ended.
pub const QWEN_END_TURN: &str = "_qwencode/end_turn";

/// Qwen's [`QWEN_START_TURN`] (`start` = true) / [`QWEN_END_TURN`]: a turn
/// no prompt of ours started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTurn {
	/// Whether the turn starts (or ends).
	pub start:  bool,
	/// Why it runs: `background_notification` or `goal`.
	pub source: String,
	/// How it ended (a stop reason); ends only.
	pub reason: Option<String>,
}

impl AgentTurn {
	/// From either method's params; `None` for other methods and without a
	/// `source`.
	pub fn parse(method: &str, params: &Value) -> Option<Self> {
		let start = match method {
			QWEN_START_TURN => true,
			QWEN_END_TURN => false,
			_ => return None,
		};
		Some(Self { start, source: text(params, "source")?, reason: text(params, "reason") })
	}
}

/// fast-agent's `_meta.parentToolCallId` on a tool call: the call (an agent
/// used as a tool) it runs under.
pub fn parent_tool_call(meta: Option<&acp::Meta>) -> Option<String> {
	meta?
		.get("parentToolCallId")?
		.as_str()
		.filter(|id| !id.is_empty())
		.map(str::to_owned)
}

/// fast-agent's `_meta["openhands.dev/metrics"].status_line` ("12,345 in,
/// 987 out, 3 tools (4.1%)") on a chunk or a prompt result.
pub fn status_line(meta: Option<&acp::Meta>) -> Option<String> {
	meta?
		.get("openhands.dev/metrics")?
		.get("status_line")?
		.as_str()
		.filter(|line| !line.trim().is_empty())
		.map(str::to_owned)
}

/// The `_meta` key of a plan entry [`steps`] made from a `skipped` or
/// `failed` step (statuses ACP's plan lacks): that status.
pub const STEP_STATUS: &str = "stepStatus";

/// Antigravity's step list as the turn's plan entries.
///
/// An `update_steps` call (`name`) carries the whole list each time
/// (`rawInput.steps: [{title, status}]`, statuses `pending`, `in_progress`,
/// `done`, `skipped`, `failed`); a skipped or failed step is a pending entry
/// marked with [`STEP_STATUS`]. `None` for other calls and lists that don't
/// parse.
pub fn steps(name: Option<&str>, input: Option<&Value>) -> Option<Vec<acp::PlanEntry>> {
	if name != Some("update_steps") {
		return None;
	}
	input?
		.get("steps")?
		.as_array()?
		.iter()
		.map(|step| {
			let title = step.get("title")?.as_str()?;
			let given = step.get("status").and_then(Value::as_str);
			let status = match given {
				Some("in_progress") => acp::PlanEntryStatus::InProgress,
				Some("done") => acp::PlanEntryStatus::Completed,
				_ => acp::PlanEntryStatus::Pending,
			};
			let mut entry = acp::PlanEntry::new(title, acp::PlanEntryPriority::Medium, status);
			if let Some(other @ ("skipped" | "failed")) = given {
				entry.meta = Some(acp::Meta::from_iter([(STEP_STATUS.to_owned(), other.into())]));
			}
			Some(entry)
		})
		.collect()
}

/// Qwen's `agentCapabilities._meta.imageCapability{maxBytes,
/// maxImagesPerTurn}`: what a prompt's images may weigh; no limits when
/// absent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageLimits {
	/// The most bytes one image may have (`maxBytes`).
	pub max_bytes:  Option<u64>,
	/// The most images one prompt may carry (`maxImagesPerTurn`).
	pub max_images: Option<usize>,
}

impl ImageLimits {
	/// From the `initialize` result.
	pub fn from_init(init: &acp::InitializeResponse) -> Self {
		let Some(image) = init
			.agent_capabilities
			.meta
			.as_ref()
			.and_then(|meta| meta.get("imageCapability"))
		else {
			return Self::default();
		};
		Self {
			max_bytes:  image.get("maxBytes").and_then(Value::as_u64),
			max_images: image
				.get("maxImagesPerTurn")
				.and_then(Value::as_u64)
				.and_then(|max| usize::try_from(max).ok()),
		}
	}
}

/// The auth methods an error carries in `data.authMethods` (Kimi, Qwen on a
/// -32000 from `session/new`); the ones that don't parse are skipped.
pub fn error_auth_methods(data: Option<&Value>) -> Vec<acp::AuthMethod> {
	data
		.and_then(|data| data.get("authMethods"))
		.and_then(Value::as_array)
		.into_iter()
		.flatten()
		.filter_map(|method| match acp::AuthMethod::deserialize(method) {
			Ok(method) => Some(method),
			Err(error) => {
				tracing::debug!(%error, %method, "skipped an error auth method that doesn't parse");
				None
			},
		})
		.collect()
}

/// What an API-key auth method asks for: methods whose `_meta["api-key"]`
/// is present (`{provider: "google"}` on Gemini's `gemini-api-key`,
/// `{provider: "openai"}` on Codex's `api-key`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiKeyPrompt {
	/// Whose key (`google`, `openai`).
	pub provider: Option<String>,
	/// What to tell the user about it: the meta's `hint` (or
	/// `instructions`), else the method's description.
	pub hint:     Option<String>,
	/// How the agent reads the key.
	shape:        KeyShape,
}

/// Where in `authenticate._meta["api-key"]` an agent reads the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyShape {
	/// The key itself: Gemini (`typeof meta["api-key"] === "string"`).
	Bare,
	/// `{apiKey}`: Codex (`meta["api-key"]?.apiKey`), and the guess for
	/// agents not known to read the bare key.
	Object,
}

impl ApiKeyPrompt {
	/// `None` unless `method` carries `_meta["api-key"]` (an object, or
	/// `true`).
	pub fn of(method: &acp::AuthMethod) -> Option<Self> {
		let api = method.meta()?.get("api-key")?;
		if !api.is_object() && api.as_bool() != Some(true) {
			return None;
		}
		let provider = text(api, "provider");
		let shape = if provider.as_deref() == Some("google") || &*method.id().0 == "gemini-api-key" {
			KeyShape::Bare
		} else {
			KeyShape::Object
		};
		let hint = text(api, "hint")
			.or_else(|| text(api, "instructions"))
			.or_else(|| method.description().map(str::to_owned));
		Some(Self { provider, hint, shape })
	}

	/// `authenticate` params for `method` carrying `key` in the shape the
	/// agent reads: `{methodId, _meta: {"api-key": "<key>"}}` (Gemini) or
	/// `{methodId, _meta: {"api-key": {apiKey: "<key>"}}}` (Codex).
	pub fn params(&self, method: &acp::AuthMethodId, key: &str) -> Value {
		let key = match self.shape {
			KeyShape::Bare => json!(key),
			KeyShape::Object => json!({ "apiKey": key }),
		};
		json!({ "methodId": method, "_meta": { "api-key": key } })
	}
}

/// `sha256:<hex>` of `text` (Claude's fork fingerprint): Claude hashes the
/// text of the whole assistant message (every entry with its API message
/// id), Codex an agent message item's text.
pub fn fingerprint(text: &str) -> String {
	let mut print = String::with_capacity(7 + 64);
	print.push_str("sha256:");
	for byte in Sha256::digest(text.as_bytes()) {
		let _ = write!(print, "{byte:02x}");
	}
	print
}

/// `_meta` for `session/fork` naming the fork point.
///
/// Its shape is `{jetbrains: {air: {fork: {version: 1, messageId,
/// messageFingerprint?, messageOccurrence?}}}}`. The adapters fork up to and
/// including message `message_id` (Claude's API message id or uuid, Codex's
/// item id, Antigravity's `step-<n>`); `fingerprint` ([`fingerprint`]) and the
/// 1-based `occurrence` among the messages with that fingerprint find it when
/// Claude's or Codex's adapter doesn't know the id.
pub fn fork_meta(
	message_id: &str,
	fingerprint: Option<&str>,
	occurrence: Option<u32>,
) -> acp::Meta {
	let mut fork = serde_json::Map::new();
	fork.insert(String::from("version"), json!(1));
	fork.insert(String::from("messageId"), json!(message_id));
	if let Some(fingerprint) = fingerprint {
		fork.insert(String::from("messageFingerprint"), json!(fingerprint));
	}
	if let Some(occurrence) = occurrence {
		fork.insert(String::from("messageOccurrence"), json!(occurrence));
	}
	let mut meta = acp::Meta::new();
	meta.insert(String::from("jetbrains"), json!({ "air": { "fork": fork } }));
	meta
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn fingerprints_text_like_the_adapters() {
		assert_eq!(
			fingerprint("abc"),
			"sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
		);
		assert_eq!(
			fingerprint(""),
			"sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
		);
	}

	#[test]
	fn builds_the_fork_point_meta() {
		let full = fork_meta("msg_01", Some("sha256:ab"), Some(2));
		assert_eq!(
			Value::Object(full),
			json!({ "jetbrains": { "air": { "fork": { "version": 1, "messageId": "msg_01",
				"messageFingerprint": "sha256:ab", "messageOccurrence": 2 } } } })
		);
		let bare = fork_meta("item_9", None, None);
		assert_eq!(
			Value::Object(bare),
			json!({ "jetbrains": { "air": { "fork": { "version": 1, "messageId": "item_9" } } } })
		);
	}

	#[test]
	fn reads_steering_support_and_outcomes() {
		let init: acp::InitializeResponse = serde_json::from_value(json!({
			"protocolVersion": 1,
			"_meta": { "steering": { "supported": true } },
		}))
		.unwrap();
		assert!(steering(&init));
		let plain: acp::InitializeResponse =
			serde_json::from_value(json!({ "protocolVersion": 1 })).unwrap();
		assert!(!steering(&plain));
		// agy 1.6.1's answer, trimmed: nothing advertised, yet a second
		// `session/prompt` steers its turn.
		let agy: acp::InitializeResponse = serde_json::from_value(json!({
			"protocolVersion": 1,
			"agentCapabilities": { "_meta": { "antigravity": { "turnUsage": true } } },
			"agentInfo": { "name": "Antigravity ACP Server", "version": "1.6.1" },
		}))
		.unwrap();
		assert!(!steering(&agy));
		assert!(prompt_steering(&agy));
		assert!(!prompt_steering(&init));
		assert!(!prompt_steering(&plain));

		let outcome = |value| SteerOutcome::parse(&value);
		assert_eq!(outcome(json!({ "outcome": "injected" })), Some(SteerOutcome::Injected));
		assert_eq!(
			outcome(json!({ "outcome": "promptRequired", "reason": "noRunningTurn" })),
			Some(SteerOutcome::PromptRequired)
		);
		assert_eq!(
			outcome(json!({ "outcome": "startedNewTurn" })),
			Some(SteerOutcome::StartedNewTurn)
		);
		assert_eq!(outcome(json!({ "outcome": "failed" })), Some(SteerOutcome::Failed));
		assert_eq!(outcome(json!({ "outcome": "later" })), None);
		assert_eq!(outcome(json!({})), None);
	}

	#[test]
	fn steer_request_has_the_wire_shape() {
		let request =
			SteerRequest::new(acp::SessionId::new("sess_01"), vec![acp::ContentBlock::from(
				"use the staging database instead",
			)]);
		assert_eq!(
			serde_json::to_value(request).unwrap(),
			json!({
				"sessionId": "sess_01",
				"prompt": [{ "type": "text", "text": "use the staging database instead" }],
				"_meta": { "steering": { "idleBehavior": "promptRequired" } },
			})
		);
	}

	#[test]
	fn antigravity_cuts_at_a_message_from_1_6_0() {
		let cuts = |info: Value| {
			let mut init = json!({ "protocolVersion": 1 });
			if !info.is_null() {
				init["agentInfo"] = info;
			}
			message_cut(&serde_json::from_value(init).unwrap())
		};
		for (name, version, cut) in [
			(ANTIGRAVITY, "1.5.32", false),
			(ANTIGRAVITY, "1.6.0", true),
			(ANTIGRAVITY, "1.10.0", true),
			(ANTIGRAVITY, "", false),
			("claude-agent-acp", "1.6.1", false),
		] {
			assert_eq!(cuts(json!({ "name": name, "version": version })), cut, "{name} {version}");
		}
		assert!(!cuts(Value::Null));
	}

	#[test]
	fn auth_status_tolerates_unknown_kinds_and_missing_fields() {
		let status: AuthStatus = serde_json::from_value(json!({
			"kind": "account",
			"label": "Claude Max",
			"account": { "email": "dev@example.com", "organization": "Acme", "plan": "max" },
		}))
		.unwrap();
		assert_eq!(status.kind, AuthKind::Account);
		assert_eq!(status.account.unwrap().plan.as_deref(), Some("max"));

		let key: AuthStatus = serde_json::from_value(
			json!({ "kind": "api_key", "label": "Anthropic API key", "detail": "apiKeyHelper" }),
		)
		.unwrap();
		assert_eq!((key.kind, key.detail.as_deref()), (AuthKind::ApiKey, Some("apiKeyHelper")));

		let odd: AuthStatus =
			serde_json::from_value(json!({ "kind": "sso", "label": "Okta" })).unwrap();
		assert_eq!(odd.kind, AuthKind::Other);
	}

	#[test]
	fn quota_reads_token_counts_and_models() {
		let result = json!({
			"stopReason": "end_turn",
			"_meta": { "quota": {
				"token_count": { "totalTokens": 9540, "inputTokens": 1200, "cachedInputTokens": 8000,
					"cachedWriteTokens": 0, "outputTokens": 340, "reasoningOutputTokens": 0 },
				"model_usage": [
					{ "model": "claude-sonnet-4-5", "token_count": { "totalTokens": 9540 } },
					{ "token_count": { "totalTokens": 1 } },
				],
			} },
		});
		assert_eq!(
			Quota::from_response(&result),
			Some(Quota {
				total:     9540,
				input:     1200,
				cached:    8000,
				output:    340,
				reasoning: 0,
				models:    vec![ModelUsage { model: "claude-sonnet-4-5".into(), total: 9540 }],
			})
		);
		let empty = json!({ "_meta": { "quota": { "token_count": null, "model_usage": [] } } });
		assert_eq!(Quota::from_response(&empty), None);
		assert_eq!(Quota::from_response(&json!({ "stopReason": "end_turn" })), None);
	}

	#[test]
	fn rate_limit_reads_claude_meta() {
		let meta = json!({
			"_claude/rateLimit": { "status": "allowed_warning", "rateLimitType": "five_hour",
				"utilization": 0.82, "resetsAt": 1767225600 },
		});
		let meta = meta.as_object();
		assert_eq!(RateLimit::from_meta(meta), [RateLimit {
			status:      LimitStatus::Warning,
			window:      Some("five_hour".into()),
			utilization: Some(0.82),
			resets_at:   Some(1_767_225_600),
		}]);
		let bare = json!({ "_claude/rateLimit": { "status": "rejected" } });
		assert_eq!(RateLimit::from_meta(bare.as_object()), [RateLimit {
			status:      LimitStatus::Rejected,
			window:      None,
			utilization: None,
			resets_at:   None,
		}]);
		let odd = json!({ "_claude/rateLimit": { "status": "throttled" } });
		assert_eq!(RateLimit::from_meta(odd.as_object()), []);
		assert_eq!(RateLimit::from_meta(None), []);
	}

	#[test]
	fn rate_limit_reads_every_unified_window() {
		let limit = |status, window: &str, utilization, resets_at| RateLimit {
			status,
			window: Some(window.into()),
			utilization: Some(utilization),
			resets_at: Some(resets_at),
		};
		let read =
			|event: Value| RateLimit::from_meta(json!({ "_claude/rateLimit": event }).as_object());
		let windows = json!({
			"five_hour": { "status": "allowed", "utilization": 0.06, "resetsAt": 1_797_867_000 },
			"seven_day": { "status": "allowed_warning", "utilization": 0.82,
				"resetsAt": 1_797_930_000, "surpassedThreshold": 0.75 },
		});
		let five_hour = limit(LimitStatus::Allowed, "five_hour", 0.06, 1_797_867_000);
		let seven_day = limit(LimitStatus::Warning, "seven_day", 0.82, 1_797_930_000);
		assert_eq!(
			read(json!({ "status": "allowed_warning", "rateLimitType": "seven_day",
				"utilization": 0.82, "resetsAt": 1_797_930_000, "unifiedWindows": windows })),
			[seven_day.clone(), five_hour.clone()]
		);
		// The event's own window fills in what the event leaves out.
		assert_eq!(
			read(json!({ "status": "allowed", "rateLimitType": "five_hour",
				"unifiedWindows": windows })),
			[five_hour.clone(), seven_day.clone()]
		);
		// A model's cap comes with both plan windows.
		assert_eq!(
			read(json!({ "status": "rejected", "rateLimitType": "seven_day_opus",
				"utilization": 1.0, "resetsAt": 1_797_940_000, "unifiedWindows": windows })),
			[limit(LimitStatus::Rejected, "seven_day_opus", 1.0, 1_797_940_000), five_hour, seven_day]
		);
		// Windows may come without a status; an unknown one drops the
		// window.
		let event = |five_hour: Value| {
			json!({ "status": "allowed", "rateLimitType": "seven_day", "unifiedWindows": {
				"five_hour": five_hour,
				"seven_day": { "utilization": 0.368, "resetsAt": 2_051_654_400 },
			} })
		};
		let seven_day = limit(LimitStatus::Allowed, "seven_day", 0.368, 2_051_654_400);
		assert_eq!(read(event(json!({ "utilization": 0.125, "resetsAt": 2_051_222_400 }))), [
			seven_day.clone(),
			limit(LimitStatus::Allowed, "five_hour", 0.125, 2_051_222_400),
		]);
		assert_eq!(read(event(json!({ "status": "throttled", "utilization": 0.125 }))), [seven_day]);
	}

	/// A `quota/status_update` as claude-agent-acp 0.118 sends it.
	#[test]
	fn quota_status_reads_pools_and_meters() {
		let update = json!({ "pools": [
			{ "poolId": "plan", "label": "Plan usage", "state": "available", "meters": [
				{ "meterId": "five_hour", "label": "5-hour limit", "usedPercent": 41.5,
					"window": "PT5H", "resetsAt": "2026-12-21T14:00:00.000Z", "status": "ok" },
				{ "meterId": "seven_day", "label": "Weekly limit", "usedPercent": 12, "window": "P7D" },
			] },
			{ "poolId": "extra_usage", "label": "Extra usage", "state": "unavailable", "meters": [] },
			"not a pool",
			{ "poolId": "odd", "meters": [{ "meterId": "x", "status": "throttled" }, 7] },
		] });
		let status = QuotaStatus::parse(&update).expect("a snapshot");
		assert_eq!(status.pools.len(), 3);
		assert_eq!(status.pools[0].meters, vec![
			QuotaMeter {
				label:        Some("5-hour limit".into()),
				used_percent: Some(41.5),
				window:       Some("PT5H".into()),
				resets_at:    Some(1_797_861_600),
				status:       Some(LimitStatus::Allowed),
			},
			QuotaMeter {
				label:        Some("Weekly limit".into()),
				used_percent: Some(12.0),
				window:       Some("P7D".into()),
				resets_at:    None,
				status:       None,
			},
		]);
		assert!(status.pools[1].meters.is_empty());
		assert_eq!(status.pools[2].meters.len(), 1, "a meter that isn't an object is skipped");
		assert_eq!(status.pools[2].meters[0].status, None, "an unknown status reads as none");

		assert_eq!(QuotaStatus::parse(&json!({})), None);
		assert!(supports_quota_status(&json!({ "agentCapabilities": { "quota": {} } })));
		assert!(!supports_quota_status(&json!({ "agentCapabilities": {} })));
	}

	#[test]
	fn subagent_updates_parse_and_reject_unknown_states() {
		let spawned = json!({ "sessionUpdate": "subagent_spawned", "subagentSessionId": "a7f3c2",
			"name": "Find parser", "task": "Find the parser entry points", "capabilities": {} });
		assert_eq!(
			Subagent::parse(&spawned),
			Some(Subagent::Spawned {
				id:     "a7f3c2".into(),
				name:   "Find parser".into(),
				task:   "Find the parser entry points".into(),
				prompt: None,
			})
		);
		let done = json!({ "sessionUpdate": "subagent_state_update", "subagentSessionId": "a7f3c2",
			"state": "disconnected" });
		assert_eq!(
			Subagent::parse(&done),
			Some(Subagent::State { id: "a7f3c2".into(), state: SubagentState::Disconnected })
		);
		let running = json!({ "sessionUpdate": "subagent_state_update", "subagentSessionId": "a7f3c2",
			"state": "running" });
		assert_eq!(Subagent::parse(&running), None);
		let anonymous = json!({ "sessionUpdate": "subagent_spawned", "name": "x", "task": "y" });
		assert_eq!(Subagent::parse(&anonymous), None);
	}

	#[test]
	fn codex_status_reads_each_meta_kind() {
		let status = |meta: Value| CodexStatus::from_meta(meta.as_object());
		assert_eq!(
			status(json!({ "codex": { "threadStatus": { "type": "systemError" } } })),
			Some(CodexStatus {
				thread:   Some("systemError".into()),
				closed:   false,
				archived: false,
				error:    None,
			})
		);
		assert_eq!(
			status(json!({ "codex": { "threadStatus": "idle" } })).and_then(|status| status.thread),
			Some("idle".into())
		);
		assert!(
			status(json!({ "codex": { "closed": true } }))
				.unwrap()
				.closed
		);
		assert!(
			status(json!({ "codex": { "archived": true } }))
				.unwrap()
				.archived
		);
		assert_eq!(
			status(json!({ "codex": { "error": { "message": "stream disconnected before completion",
				"codexErrorInfo": "other", "additionalDetails": null, "turnId": "t1",
				"willRetry": true } } }))
			.and_then(|status| status.error),
			Some(CodexError {
				message:    "stream disconnected before completion".into(),
				will_retry: true,
			})
		);
		assert_eq!(status(json!({ "codex": {} })), None);
		assert_eq!(status(json!({ "codex": { "error": { "turnId": "t1" } } })), None);
		assert_eq!(status(json!({ "other": true })), None);
		assert_eq!(CodexStatus::from_meta(None), None);
	}

	#[test]
	fn agent_turn_reads_qwens_start_and_end() {
		let start = json!({ "sessionId": "s1", "source": "background_notification",
			"turnId": "t7", "afterPromptId": "p3" });
		assert_eq!(
			AgentTurn::parse("_qwencode/start_turn", &start),
			Some(AgentTurn { start: true, source: "background_notification".into(), reason: None })
		);
		let end = json!({ "sessionId": "s1", "reason": "end_turn", "source": "goal",
			"promptId": "s1########2" });
		assert_eq!(
			AgentTurn::parse("_qwencode/end_turn", &end),
			Some(AgentTurn { start: false, source: "goal".into(), reason: Some("end_turn".into()) })
		);
		assert_eq!(AgentTurn::parse("_qwencode/end_turn", &json!({ "sessionId": "s1" })), None);
		assert_eq!(AgentTurn::parse("cursor/task", &start), None);
	}

	#[test]
	fn reads_fast_agent_meta() {
		let child = json!({ "parentToolCallId": "call_parent" });
		assert_eq!(parent_tool_call(child.as_object()).as_deref(), Some("call_parent"));
		assert_eq!(parent_tool_call(json!({ "parentToolCallId": 3 }).as_object()), None);
		assert_eq!(parent_tool_call(None), None);

		let metrics = json!({ "openhands.dev/metrics": {
			"status_line": "12,345 in, 987 out, 3 tools (4.1%)" } });
		assert_eq!(
			status_line(metrics.as_object()).as_deref(),
			Some("12,345 in, 987 out, 3 tools (4.1%)")
		);
		assert_eq!(status_line(json!({ "openhands.dev/metrics": {} }).as_object()), None);
		assert_eq!(
			status_line(json!({ "openhands.dev/metrics": { "status_line": " " } }).as_object()),
			None
		);
	}

	#[test]
	fn image_limits_read_qwens_capability() {
		let init: acp::InitializeResponse = serde_json::from_value(json!({
			"protocolVersion": 1,
			"agentCapabilities": { "loadSession": true, "_meta": { "imageCapability": {
				"autoHandlesWrongModel": true, "maxBytes": 10485760, "maxImagesPerTurn": 8 } } },
		}))
		.unwrap();
		assert_eq!(ImageLimits::from_init(&init), ImageLimits {
			max_bytes:  Some(10_485_760),
			max_images: Some(8),
		});
		let plain: acp::InitializeResponse =
			serde_json::from_value(json!({ "protocolVersion": 1 })).unwrap();
		assert_eq!(ImageLimits::from_init(&plain), ImageLimits::default());
	}

	#[test]
	fn error_auth_methods_read_kimi_and_qwen_errors() {
		// Kimi 1.52.0's `session/new` error data, probed live.
		let kimi = json!({ "authMethods": [{ "id": "login", "name": "Login with Kimi account",
			"description": "Run `kimi login` command in the terminal, then follow the instructions to finish login.",
			"type": "terminal", "args": ["login"], "env": {} }] });
		let methods = error_auth_methods(Some(&kimi));
		let [acp::AuthMethod::Terminal(login)] = methods.as_slice() else {
			panic!("expected one terminal method: {methods:?}");
		};
		assert_eq!((&*login.id.0, login.args.as_slice()), ("login", ["login".to_owned()].as_slice()));

		// Qwen 0.25.0's `buildAuthMethods`: an agent method with a terminal hint.
		let qwen = json!({ "authMethods": [
			{ "id": "openai", "name": "Use OpenAI API key",
				"description": "Requires setting the `OPENAI_API_KEY` environment variable",
				"_meta": { "type": "terminal", "args": ["--auth-type=openai"] } },
			{ "name": "No id" },
		] });
		let methods = error_auth_methods(Some(&qwen));
		assert!(
			matches!(methods.as_slice(), [acp::AuthMethod::Agent(openai)] if &*openai.id.0 == "openai")
		);

		assert!(error_auth_methods(Some(&json!("Authentication required"))).is_empty());
		assert!(error_auth_methods(None).is_empty());
	}

	/// An auth method from its wire JSON.
	fn method(value: Value) -> acp::AuthMethod {
		serde_json::from_value(value).unwrap()
	}

	#[test]
	fn api_key_prompts_send_the_key_where_each_agent_reads_it() {
		let gemini = method(json!({ "id": "gemini-api-key", "name": "Gemini API key",
			"description": "Use an API key with Gemini Developer API",
			"_meta": { "api-key": { "provider": "google" } } }));
		let prompt = ApiKeyPrompt::of(&gemini).unwrap();
		assert_eq!(prompt.provider.as_deref(), Some("google"));
		assert_eq!(prompt.hint.as_deref(), Some("Use an API key with Gemini Developer API"));
		assert_eq!(
			prompt.params(gemini.id(), "AIza-test"),
			json!({ "methodId": "gemini-api-key", "_meta": { "api-key": "AIza-test" } })
		);

		let codex = method(json!({ "id": "api-key", "name": "API Key",
			"description": "Use an API key to authenticate",
			"_meta": { "api-key": { "provider": "openai" } } }));
		let prompt = ApiKeyPrompt::of(&codex).unwrap();
		assert_eq!(prompt.provider.as_deref(), Some("openai"));
		assert_eq!(
			prompt.params(codex.id(), "sk-test"),
			json!({ "methodId": "api-key", "_meta": { "api-key": { "apiKey": "sk-test" } } })
		);

		let oauth = method(json!({ "id": "oauth-personal", "name": "Log in with Google" }));
		assert_eq!(ApiKeyPrompt::of(&oauth), None);
		let odd = method(json!({ "id": "k", "name": "Key", "_meta": { "api-key": "yes" } }));
		assert_eq!(ApiKeyPrompt::of(&odd), None);
	}
}
