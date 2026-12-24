//! The requests between the chat and the agent: ours in flight, and the
//! agent's waiting on the user behind their sheets ([`Requests`]).

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::Value;
use stencil_acp::{Client, RpcError, acp, ext::cursor};

use super::{params, session::Place};
use crate::{osc, overlay::Stack};

/// What an outstanding request was for.
#[derive(Clone, Debug)]
pub(super) enum Pending {
	/// `initialize`.
	Initialize,
	/// `session/new`, retaining this many transcript entries for a rewind;
	/// with the place it stands in for a session the agent can't reopen,
	/// where the chat moves once it opens.
	New(usize, Option<Place>),
	/// `session/load` of this session.
	Load(acp::SessionId),
	/// `session/resume` of this session.
	Resume(acp::SessionId),
	/// `session/fork`; a rewind's keeps this many transcript entries should
	/// the agent refuse to cut the session.
	Fork(Option<usize>),
	/// `session/list`, to continue the newest session.
	Newest,
	/// `session/list`, for the sessions picker.
	Sessions,
	/// `session/prompt`: the turn's own with its text, which a sign-in sends
	/// again when the agent refuses it, or one steered into the turn
	/// (`None`).
	Prompt(Option<String>),
	/// `authenticate`.
	Authenticate,
	/// `session/set_mode` to this mode.
	SetMode(acp::SessionModeId),
	/// `session/set_config_option`; once it is answered, thought level
	/// `effort` (the model switcher's, after its model).
	SetConfig {
		/// The thought level's value to set next.
		effort: Option<acp::SessionConfigValueId>,
	},
	/// `_session/steering` of the steer out (`Prompts::steering`).
	Steer,
	/// `session/delete` of this session.
	Delete(acp::SessionId),
	/// `session/close` of a replaced session.
	Close,
	/// `logout`.
	Logout,
	/// `quota/status`: the account's quota snapshot.
	QuotaStatus,
	/// The legacy `session/set_model` to `model`; once it is answered,
	/// thought level `effort` (the model switcher's).
	SetLegacyModel {
		/// The model.
		model:  String,
		/// The thought level's value to set next.
		effort: Option<acp::SessionConfigValueId>,
	},
}

/// An outstanding request, kept whole so a sign-in can send it again.
#[derive(Clone, Debug)]
pub(super) struct Request {
	/// What it is for.
	pub(super) what:   Pending,
	/// The method.
	pub(super) method: &'static str,
	/// Its params.
	pub(super) params: Value,
}

/// A request from the agent waiting for its sheet.
pub(super) enum Waiting {
	/// `session/request_permission`.
	Permission(Value, Box<acp::RequestPermissionRequest>),
	/// Form-mode `elicitation/create`.
	Ask(Value, String, Box<acp::ElicitationFormMode>),
	/// URL-mode `elicitation/create`.
	Link(Value, String, Box<acp::ElicitationUrlMode>),
	/// Cursor's `cursor/ask_question`.
	CursorAsk(Value, Box<cursor::AskQuestion>),
	/// Cursor's `cursor/create_plan`.
	CursorPlan(Value, Box<cursor::CreatePlan>),
}

impl Waiting {
	/// The JSON-RPC id it answers.
	const fn id(&self) -> &Value {
		match self {
			Self::Permission(id, _)
			| Self::Ask(id, ..)
			| Self::Link(id, ..)
			| Self::CursorAsk(id, _)
			| Self::CursorPlan(id, _) => id,
		}
	}

	/// What ends it before the user answers.
	pub(super) fn scope(&self) -> Scope {
		match self {
			Self::Permission(_, request) => Scope::Call {
				session: request.session_id.clone(),
				call:    request.tool_call.tool_call_id.clone(),
			},
			Self::CursorAsk(..) | Self::CursorPlan(..) => Scope::Turn,
			Self::Ask(_, _, form) => Scope::of(&form.scope),
			Self::Link(_, _, url) => Scope::of(&url.scope),
		}
	}

	/// The sheet it opens.
	pub(super) fn sheet(&self) -> Sheet {
		match self {
			Self::Permission(..) => Sheet::Permission,
			Self::Ask(..) => Sheet::Ask,
			Self::Link(_, _, url) => {
				Sheet::Link { elicitation: url.elicitation_id.0.to_string(), answered: false }
			},
			Self::CursorAsk(..) => Sheet::CursorAsk,
			Self::CursorPlan(_, plan) => Sheet::Plan { tool_call: plan.tool_call_id.clone() },
		}
	}
}

/// What an agent request belongs to: cancelling that answers it and closes
/// its sheet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Scope {
	/// Whatever turn runs: one of Cursor's blocking asks (they may come from a
	/// subagent's session).
	Turn,
	/// A permission's tool call, which may be of a subagent's session, and
	/// whatever turn runs.
	Call {
		/// The session the call belongs to.
		session: acp::SessionId,
		/// The call.
		call:    acp::ToolCallId,
	},
	/// An elicitation scoped to this session (or one of its tool calls).
	Session(String),
	/// An elicitation scoped to our request with this id.
	Request(u64),
	/// Nothing Tern can cancel.
	Unscoped,
}

impl Scope {
	/// An elicitation's `scope`.
	pub(super) fn of(scope: &acp::ElicitationScope) -> Self {
		match scope {
			acp::ElicitationScope::Session(s) => Self::Session(s.session_id.0.to_string()),
			acp::ElicitationScope::Request(r) if let acp::RequestId::Number(n) = &r.request_id => {
				u64::try_from(*n).map_or(Self::Unscoped, Self::Request)
			},
			_ => Self::Unscoped,
		}
	}

	/// Whether cancelling `cancel` ends it.
	pub(super) fn ends(&self, cancel: &Cancel<'_>) -> bool {
		match self {
			Self::Turn | Self::Call { .. } => cancel.session.is_some(),
			Self::Session(s) => cancel.session == Some(s.as_str()),
			Self::Request(id) => cancel.requests.contains(id),
			Self::Unscoped => false,
		}
	}
}

/// What the user cancelled: a session's turn (Esc) and our requests
/// withdrawn with it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Cancel<'a> {
	/// The session whose turn stops.
	pub(super) session:  Option<&'a str>,
	/// Our requests withdrawn (`$/cancel_request`) or stopped.
	pub(super) requests: &'a [u64],
}

/// The kind of sheet answering an agent request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Sheet {
	/// The permission sheet.
	Permission,
	/// The form question sheet.
	Ask,
	/// The URL sheet for `elicitation`.
	Link {
		/// Its `elicitationId`.
		elicitation: String,
		/// The user pressed Continue: the sheet waits for the browser.
		answered:    bool,
	},
	/// Cursor's question sheet.
	CursorAsk,
	/// Cursor's plan sheet for this tool call.
	Plan {
		/// The plan's `toolCallId`.
		tool_call: String,
	},
}

impl Sheet {
	/// Whether its request still waits for an answer: all but a URL sheet
	/// already answered with Continue do.
	pub(super) const fn owed(&self) -> bool {
		!matches!(self, Self::Link { answered: true, .. })
	}

	/// The answer its request gets when the user's turn (or the request it
	/// belongs to) is cancelled; `None` when it was already answered.
	pub(super) fn cancelled(&self) -> Option<Value> {
		if !self.owed() {
			return None;
		}
		Some(match self {
			Self::Permission => {
				params(&acp::RequestPermissionResponse::new(acp::RequestPermissionOutcome::Cancelled))
			},
			Self::Ask | Self::Link { .. } => {
				params(&acp::CreateElicitationResponse::new(acp::ElicitationAction::Cancel))
			},
			Self::CursorAsk => cursor::AskOutcome::Cancelled.to_result(),
			Self::Plan { .. } => cursor::PlanOutcome::Cancelled.to_result(),
		})
	}
}

/// The error a request the agent withdrew (`$/cancel_request`) is answered
/// with.
pub(super) fn withdrawn_error() -> RpcError {
	RpcError {
		code:    RpcError::REQUEST_CANCELLED,
		message: stencil_i18n::tr!("app_requests.request_cancelled").into_owned(),
		data:    None,
	}
}

/// An agent request whose sheet is open.
pub(super) struct Shown {
	/// The JSON-RPC id it answers.
	pub(super) id:      Value,
	/// The sheet's overlay key.
	pub(super) key:     String,
	/// Which sheet.
	pub(super) sheet:   Sheet,
	/// What ends it before the user answers.
	pub(super) scope:   Scope,
	/// What the program status says the turn waits on, and its message.
	pub(super) blocker: (osc::Kind, String),
}

impl Shown {
	/// Whether it holds back the next request's sheet: all but a URL sheet
	/// already waiting for the browser do.
	const fn blocks(&self) -> bool {
		self.sheet.owed()
	}
}

/// Every request between the chat and the agent still open: ours in flight
/// (and those we withdrew), and the agent's waiting for or showing their
/// sheets. Issuing, answering, withdrawing and clearing go through here so
/// each keeps the four in step.
#[derive(Default)]
pub(super) struct Requests {
	/// Our requests in flight, by id.
	pending:   HashMap<u64, Request>,
	/// Our requests in flight we withdrew (`$/cancel_request`).
	abandoned: HashSet<u64>,
	/// Agent requests waiting for their sheet.
	waiting:   VecDeque<Waiting>,
	/// The agent requests whose sheets are open.
	shown:     Vec<Shown>,
}

impl Requests {
	/// Sends `request` over `client` and keeps it until it is answered.
	pub(super) fn issue(&mut self, client: &Client, request: Request) {
		let id = client.request(request.method, &request.params);
		self.pending.insert(id, request);
	}

	/// Sends `request` with `params` on the wire in place of its own: a
	/// secret goes to the agent but is never kept.
	pub(super) fn issue_secret(&mut self, client: &Client, request: Request, params: &Value) {
		let id = client.request(request.method, params);
		self.pending.insert(id, request);
	}

	/// Our request `id` was answered: what it was, unless it was forgotten.
	pub(super) fn answered(&mut self, id: u64) -> Option<Request> {
		self.abandoned.remove(&id);
		self.pending.remove(&id)
	}

	/// Whether one of our requests in flight is one `picks` chooses.
	pub(super) fn in_flight(&self, picks: impl Fn(&Pending) -> bool) -> bool {
		self.pending.values().any(|r| picks(&r.what))
	}

	/// The ids of our requests in flight `picks` chooses.
	pub(super) fn ids(&self, picks: impl Fn(&Pending) -> bool) -> Vec<u64> {
		self
			.pending
			.iter()
			.filter(|(_, r)| picks(&r.what))
			.map(|(id, _)| *id)
			.collect()
	}

	/// Withdraws our requests in flight `picks` chooses that weren't already
	/// (`$/cancel_request`); their ids. Their answers still come, and end
	/// them.
	pub(super) fn withdraw(
		&mut self,
		client: &Client,
		picks: impl Fn(&Pending) -> bool,
	) -> Vec<u64> {
		let ids: Vec<u64> = self
			.pending
			.iter()
			.filter(|(id, r)| picks(&r.what) && !self.abandoned.contains(*id))
			.map(|(id, _)| *id)
			.collect();
		for id in &ids {
			tracing::debug!(id, "withdrawing a request");
			client.cancel_request(*id);
		}
		self.abandoned.extend(ids.iter().copied());
		ids
	}

	/// Forgets our requests in flight `picks` chooses, withdrawing each from
	/// `client` when it runs. Their answers are ignored; the caller closes
	/// agent requests scoped to the returned ids.
	pub(super) fn forget(
		&mut self,
		client: Option<&Client>,
		picks: impl Fn(&Pending) -> bool,
	) -> Vec<u64> {
		let mut ids = Vec::new();
		for (id, _) in self.pending.extract_if(|_, r| picks(&r.what)) {
			if !self.abandoned.remove(&id)
				&& let Some(client) = client
			{
				client.cancel_request(id);
			}
			ids.push(id);
		}
		ids
	}

	/// Queues agent request `waiting` for its sheet.
	pub(super) fn wait(&mut self, waiting: Waiting) {
		self.waiting.push_back(waiting);
	}

	/// The next agent request to show, once no open sheet holds it back;
	/// sheets whose overlay closed are let go first.
	pub(super) fn next_waiting(&mut self, overlays: &Stack) -> Option<Waiting> {
		self.shown.retain(|s| overlays.contains(&s.key));
		if self.shown.iter().any(Shown::blocks) {
			return None;
		}
		self.waiting.pop_front()
	}

	/// The sheet `shown` opened.
	pub(super) fn show(&mut self, shown: Shown) {
		self.shown.push(shown);
	}

	/// What the first sheet holding back the turn waits on, and its message.
	pub(super) fn blocker(&self) -> Option<(osc::Kind, &str)> {
		self
			.shown
			.iter()
			.find(|s| s.blocks())
			.map(|s| (s.blocker.0, s.blocker.1.as_str()))
	}

	/// The user answered agent request `id`'s sheet, which closed.
	pub(super) fn close_sheet(&mut self, id: &Value) {
		self.shown.retain(|s| s.id != *id);
	}

	/// The user answered elicitation `id`'s sheet: it closes, but a URL
	/// sheet's Continue (`accepted`) keeps it open, waiting for the browser.
	pub(super) fn elicited(&mut self, id: &Value, accepted: bool) {
		self.shown.retain_mut(|s| {
			if s.id != *id {
				return true;
			}
			match &mut s.sheet {
				Sheet::Link { answered, .. } if accepted => {
					*answered = true;
					true
				},
				_ => false,
			}
		});
	}

	/// The user answered agent request `id` through its sheet's own
	/// response: the sheet it had.
	pub(super) fn take_sheet(&mut self, id: &Value) -> Option<Sheet> {
		let at = self.shown.iter().position(|s| s.id == *id)?;
		Some(self.shown.remove(at).sheet)
	}

	/// `elicitation/complete` for URL flow `elicitation`: its request leaves
	/// the queue or its sheet closes; `owed` gets each id still waiting for
	/// an answer (all but a sheet already past Continue).
	pub(super) fn complete_link(
		&mut self,
		overlays: &mut Stack,
		elicitation: &str,
		mut owed: impl FnMut(&Value),
	) {
		self.waiting.retain(|w| match w {
			Waiting::Link(id, _, url) if &*url.elicitation_id.0 == elicitation => {
				owed(id);
				false
			},
			_ => true,
		});
		self.shown.retain(|s| match &s.sheet {
			Sheet::Link { elicitation: e, answered } if e == elicitation => {
				if !answered {
					owed(&s.id);
				}
				overlays.close(&s.key);
				false
			},
			_ => true,
		});
	}

	/// Drops the queued agent requests and closes the sheets `ends` picks,
	/// handing each to `end`.
	pub(super) fn end(
		&mut self,
		overlays: &mut Stack,
		ends: impl Fn(&Value, &Scope) -> bool,
		mut end: impl FnMut(&Value, &Sheet),
	) {
		self.waiting.retain(|w| {
			if !ends(w.id(), &w.scope()) {
				return true;
			}
			end(w.id(), &w.sheet());
			false
		});
		self.shown.retain(|s| {
			if !ends(&s.id, &s.scope) {
				return true;
			}
			overlays.close(&s.key);
			end(&s.id, &s.sheet);
			false
		});
	}

	/// The agent exited: nothing it asked or was asked is open any more, and
	/// every sheet closes.
	pub(super) fn clear(&mut self, overlays: &mut Stack) {
		self.pending.clear();
		self.abandoned.clear();
		self.waiting.clear();
		for shown in self.shown.drain(..) {
			overlays.close(&shown.key);
		}
	}
}
