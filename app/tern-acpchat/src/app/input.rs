//! Tern's input: keys, handler messages, transcript cards and the dock,
//! and what overlays ask for, including the agent requests' sheets.

use std::time::{Duration, Instant};

use serde_json::Value;
use stencil_acp::{acp, ext::cursor};
use tern_sdk::{Input, Key, wire};

use super::{
	App, INPUT_ID, Ui, params,
	requests::{Pending, Request, Sheet, Shown, Waiting},
	session::place_of,
};
use crate::{
	Exit, ForkRequest, agy,
	composer::KeyResult,
	model::{CardAction, Tone},
	msg::Msg,
	osc,
	overlay::{Effect, Outcome},
	overlays::{
		ask::{self, Ask},
		auth::Method,
		completion,
		link::Link,
		permission::Permission,
		picker,
		plan::PlanSheet,
	},
	paste::PasteStep,
	transcript::now_ms,
	view::{
		self,
		dock::{self, Delivery},
	},
};

/// How long a first Ctrl+C on an empty draft arms the exit, and a first Esc
/// on a draft its clearing.
const EXIT_ARM: Duration = Duration::from_millis(1500);

/// The chat's own keys, after Claude Code's prompt, that an open overlay
/// or completion list did not take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shortcut {
	/// Esc: stops the turn, else clears the draft on a second press
	/// ([`escape`]).
	Escape,
	/// Alt+M: the next mode (`session/set_mode`, or the mode option's
	/// `session/set_config_option`).
	CycleMode,
	/// Alt+↑: the last queued prompt back into the composer.
	Unqueue,
	/// Ctrl+Enter or Ctrl+Q: sends the draft once the running turn ends
	/// instead of interrupting it, as omp's follow-up.
	FollowUp,
	/// Ctrl+D on an empty draft: quits.
	Quit,
	/// Ctrl+R: searches the prompts sent before.
	SearchHistory,
	/// Alt+P: the model picker.
	PickModel,
	/// Shift+Tab or Alt+T: the thought level's next value
	/// (`session/set_config_option`).
	CycleThinking,
	/// Ctrl+O: every tool's output open, or back as it was.
	ExpandAll,
	/// Ctrl+T: folds or unfolds the to-do list.
	Todos,
	/// `?` on an empty draft: the shortcuts and commands.
	Help,
}

/// The shortcut `key` is; `empty`: the draft holds no text.
pub(super) fn shortcut(key: &Key, empty: bool) -> Option<Shortcut> {
	const KEYS: &[(&str, Shortcut)] = &[
		("escape", Shortcut::Escape),
		("alt+m", Shortcut::CycleMode),
		("alt+up", Shortcut::Unqueue),
		("ctrl+enter", Shortcut::FollowUp),
		("ctrl+q", Shortcut::FollowUp),
		("ctrl+r", Shortcut::SearchHistory),
		("alt+p", Shortcut::PickModel),
		("shift+tab", Shortcut::CycleThinking),
		("alt+t", Shortcut::CycleThinking),
		("ctrl+o", Shortcut::ExpandAll),
		("ctrl+t", Shortcut::Todos),
	];
	if let Some(&(_, shortcut)) = KEYS.iter().find(|(chord, _)| key.is(chord)) {
		return Some(shortcut);
	}
	if !empty {
		return None;
	}
	if key.is("ctrl+d") {
		Some(Shortcut::Quit)
	} else if key.typed() == Some("?") {
		Some(Shortcut::Help)
	} else {
		None
	}
}

/// What an Esc does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Escape {
	/// Stops the running turn (`session/cancel`).
	Stop,
	/// Arms a second Esc to clear the draft or rewind.
	Arm,
	/// Clears the draft (a second Esc soon after the first).
	Clear,
	/// Opens the selector for editing a past prompt.
	Rewind,
}

/// What an Esc does: stops a running `turn`, else on a `draft` clears it
/// when `armed` by an Esc just before, or arms it.
pub(super) const fn escape(turn: bool, draft: bool, armed: bool) -> Escape {
	match (turn, draft, armed) {
		(true, ..) => Escape::Stop,
		(false, true, true) => Escape::Clear,
		(false, _, false) => Escape::Arm,
		(false, false, true) => Escape::Rewind,
	}
}

/// The outcome a plan sheet's answer ([`cursor::PlanOutcome::to_result`],
/// `{outcome: {outcome, reason?}}`) carries, for the plan's card.
pub(super) fn plan_outcome(result: &Value) -> cursor::PlanOutcome {
	let outcome = result.get("outcome");
	match outcome
		.and_then(|o| o.get("outcome"))
		.and_then(Value::as_str)
	{
		Some("accepted") => cursor::PlanOutcome::Accepted,
		Some("rejected") => {
			let reason = outcome
				.and_then(|o| o.get("reason"))
				.and_then(Value::as_str)
				.map(str::to_owned);
			cursor::PlanOutcome::Rejected(reason)
		},
		_ => cursor::PlanOutcome::Cancelled,
	}
}

impl App {
	/// One input from Tern.
	pub(super) fn input(&mut self, ui: &mut Ui, input: Input<Msg>) {
		match input {
			Input::Key(key) => self.key(ui, &key),
			Input::Msg(msg, _) => self.msg(ui, msg),
			Input::Event(event) => self.tern_event(ui, &event),
			Input::Clipboard(_) if self.screen.child.is_some() => {},
			Input::Clipboard(bytes) => {
				for step in self.draft.paste.feed(&bytes) {
					match step {
						PasteStep::Write(bytes) => ui.raw(&bytes),
						PasteStep::Attach(mut attachment) => {
							attachment.upload_preview(|bytes, mime| {
								ui.tern
									.blob(bytes, Some(mime))
									.map_err(|err| tracing::warn!(%err, "could not preview pasted image"))
									.ok()
							});
							self.draft.composer.attach(attachment);
						},
						// A question's text field on top takes it, as it takes
						// typing.
						PasteStep::Text(text) if self.overlays.paste(&text) => {},
						PasteStep::Text(text) if self.draft.composer.attach_paths(&text) => {},
						PasteStep::Text(text) => {
							let at = self.draft.composer.cursor;
							self.draft.composer.splice(at, at, &text);
						},
					}
				}
			},
		}
		// The sessions picker closed with a page still loading.
		if !self.overlays.contains(picker::SESSIONS) {
			self.abandon(|p| matches!(p, Pending::Sessions));
		}
		self.show_waiting();
		self.sync_status(ui);
	}

	/// A key: Ctrl+C, the top overlay, completion, the chat's keys, then
	/// the composer.
	fn key(&mut self, ui: &mut Ui, key: &Key) {
		if key.is("ctrl+c") && self.screen.child.is_none() {
			return self.ctrl_c(ui);
		}
		match self.overlays.key_press(key) {
			Outcome::Taken(Some(effect)) => return self.effect(ui, effect),
			Outcome::Taken(None) => return,
			Outcome::Pass => {},
		}
		if let Some((call, _)) = &self.screen.child {
			if key.is("escape") {
				self.screen.child = None;
			} else if key.is("ctrl+o")
				&& let Some(log) = self.transcript.observed_mut(call)
			{
				log.expand_all();
			}
			return;
		}
		if self
			.draft
			.completion
			.key_press(key, &mut self.draft.composer)
		{
			return;
		}
		// Esc in the composer under a docked question gives the question the
		// keys back (its own Esc then answers it).
		if key.is("escape") && self.overlays.reclaim() {
			return;
		}
		// Only an Esc right after an Esc clears the draft.
		let armed = self
			.draft
			.escaped
			.take()
			.is_some_and(|at| at.elapsed() < EXIT_ARM);
		if let Some(shortcut) = shortcut(key, self.draft.composer.text.is_empty()) {
			return self.shortcut(ui, shortcut, armed);
		}
		if key.name == "paste"
			&& key
				.text
				.as_deref()
				.is_some_and(|s| self.draft.composer.attach_paths(s))
		{
			return;
		}
		if self.draft.composer.key(key) == KeyResult::Submit {
			let text = self.draft.composer.take();
			self.submit(ui, &text, Delivery::Interrupt);
		}
	}

	/// Runs a chat shortcut; `armed`: an Esc came just before.
	fn shortcut(&mut self, ui: &mut Ui, shortcut: Shortcut, armed: bool) {
		match shortcut {
			Shortcut::Escape => {
				let draft = !self.draft.composer.text.is_empty();
				let opening = |p: &Pending| {
					matches!(
						p,
						Pending::New(..) | Pending::Load(_) | Pending::Resume(_) | Pending::Authenticate
					)
				};
				if self.prompts.turn.is_none() && !draft && self.requests.in_flight(opening) {
					self.abandon(opening);
					return;
				}
				match escape(self.prompts.turn.is_some(), draft, armed) {
					Escape::Stop => self.cancel_turn(ui),
					Escape::Arm => {
						self.draft.escaped = Some(Instant::now());
						if draft {
							self.transcript.notice(
								Tone::Info,
								stencil_i18n::tr!("app_input.press_esc_again_to_clear").into_owned(),
							);
						}
					},
					// One undo step: Ctrl+Z brings it back.
					Escape::Clear => self.draft.composer.set("", None),
					Escape::Rewind => self.open_rewind(),
				}
			},
			Shortcut::CycleMode => self.cycle_mode(),
			Shortcut::Unqueue => self.unqueue(),
			Shortcut::FollowUp => {
				let text = self.draft.composer.take();
				self.submit(ui, &text, Delivery::FollowUp);
			},
			Shortcut::Quit => self.leave.exit = Some(Exit::Quit(0)),
			Shortcut::SearchHistory => {
				let picker = picker::Picker::prompts(self.draft.composer.history());
				self.overlays.open(picker);
			},
			Shortcut::PickModel => self.open_model(),
			Shortcut::CycleThinking => self.cycle_effort(),
			Shortcut::ExpandAll => {
				self.transcript.expand_all();
			},
			Shortcut::Todos => {
				self.transcript.toggle_todos();
			},
			Shortcut::Help => {
				self.local(ui, "help", "");
			},
		}
	}

	/// Ctrl+C: clears the draft, else stops the turn, else arms the exit
	/// (a second press within 1.5 s quits).
	fn ctrl_c(&mut self, ui: &mut Ui) {
		if !self.draft.composer.text.is_empty() {
			self.draft.composer.set("", None);
		} else if self.prompts.turn.is_some() {
			self.cancel_turn(ui);
		} else if self.leave.armed.is_some_and(|at| at.elapsed() < EXIT_ARM) {
			self.leave.exit = Some(Exit::Quit(0));
		} else {
			self.leave.armed = Some(Instant::now());
			self.transcript.notice(
				Tone::Info,
				stencil_i18n::tr!("app_input.press_ctrl_c_again_to_exit").into_owned(),
			);
		}
	}

	/// A handler's message.
	fn msg(&mut self, ui: &mut Ui, msg: Msg) {
		match msg {
			Msg::Transcript(view::Action::Toggle { key, collapsed }) => {
				if let Some((call, _)) = &self.screen.child {
					if let Some(log) = self.transcript.observed_mut(call) {
						log.toggle(&key, collapsed);
					}
				} else {
					self.transcript.toggle(&key, collapsed);
				}
			},
			Msg::Transcript(view::Action::Copy(index)) => {
				if let Some(text) = self.transcript.user_text(index) {
					let bytes = osc::copy(text);
					ui.raw(&bytes);
				}
			},
			Msg::Transcript(view::Action::CopyReply(id)) => {
				if let Some(text) = self.transcript.reply_text(id) {
					ui.raw(&osc::copy(&text));
				}
			},
			Msg::Transcript(view::Action::Edit(index)) => self.rewind(index),
			Msg::Transcript(view::Action::Card(action)) => self.card(action),
			Msg::Dock(action) => self.dock(ui, action),
			Msg::Overlay(key, action) if key == completion::KEY => {
				self
					.draft
					.completion
					.action(&action, &mut self.draft.composer);
			},
			Msg::Overlay(key, action) => {
				if let Some(effect) = self.overlays.action(&key, action) {
					self.effect(ui, effect);
				}
			},
		}
	}

	/// A transcript card's button.
	fn card(&mut self, action: CardAction) {
		match action {
			CardAction::RetryInstall => self.install_or_spawn(),
			CardAction::Passthrough => self.leave.exit = Some(Exit::Passthrough),
			CardAction::Restart if self.agent.client.is_none() => self.restart(),
			CardAction::Restart => {},
			CardAction::SignIn => self.open_auth(),
		}
	}

	/// Splits the pane into a copy of the open session (`/fork`).
	pub(super) fn fork(&mut self) {
		if !self.agent.can_fork() {
			self.transcript.notice(
				Tone::Info,
				stencil_i18n::tr!("app_input.can_t_fork_sessions", agent = self.name()),
			);
			return;
		}
		match (&self.launch.fork, &self.session.id) {
			(Some(fork), Some(session)) => {
				let request = ForkRequest { session: &session.0, add_dirs: &self.launch.add_dirs };
				if let Err(err) = fork(&request) {
					self.transcript.notice(Tone::Error, err);
				}
			},
			(Some(_), None) => {
				self.transcript.notice(
					Tone::Info,
					stencil_i18n::tr!("app_input.no_session_to_fork_yet").into_owned(),
				);
			},
			(None, _) => {
				self.transcript.notice(
					Tone::Info,
					stencil_i18n::tr!("app_input.forking_needs_a_tern_pane").into_owned(),
				);
			},
		}
	}

	/// A dock node's action.
	fn dock(&mut self, ui: &mut Ui, action: dock::Action) {
		match action {
			dock::Action::Agents => self.open_roster(),
			dock::Action::NextJobs => self.transcript.next_jobs(),
			dock::Action::View(id) => self.view_child(&id),
			dock::Action::Task(id) => self.reveal(ui, &id),
			dock::Action::Focus(name) => {
				let call = self
					.transcript
					.observed()
					.find(|a| a.name == name)
					.map(|a| a.tool.id.clone());
				if let Some(call) = call {
					self.view_child(&call);
				}
			},
			dock::Action::Back => self.screen.child = None,
			dock::Action::Move(cwd) => self.move_session(ui, cwd),
			_ if self.screen.child.is_some() => {},
			dock::Action::Edit(edit) => self.draft.composer.edit_draft(&edit),
			dock::Action::Undo => self.draft.composer.undo(),
			dock::Action::Send(text) => {
				if text == self.draft.composer.text {
					self.draft.composer.take();
				}
				self.submit(ui, &text, Delivery::Interrupt);
			},
			dock::Action::Submit => {
				let text = self.draft.composer.take();
				self.submit(ui, &text, Delivery::Interrupt);
			},
			dock::Action::Stop => self.cancel_turn(ui),
			dock::Action::Model => self.open_model(),
			dock::Action::Effort => self.cycle_effort(),
			dock::Action::Mode => self.open_mode(),
			dock::Action::Config => {
				self.local(ui, "config", "");
			},
			dock::Action::Unqueue => self.unqueue(),
			dock::Action::Detach(i) => self.draft.composer.detach(i),
		}
	}

	/// A Tern event no handler took.
	fn tern_event(&mut self, ui: &mut Ui, event: &wire::Event) {
		let wire::Event::Focus(focus) = event else {
			return;
		};
		if focus.id != INPUT_ID {
			return;
		}
		// A click on the composer's folded row under a docked question: the
		// composer opens with the keys, the question staying over it (the
		// render moves the caret).
		if self.overlays.lend() {
			return;
		}
		// A click in the composer asks for the keys back from an overlay.
		if !self.overlays.modal() {
			ui.focus = Some(INPUT_ID.to_owned());
			if let Err(err) = ui.tern.focus(ui.sf, Some(INPUT_ID)) {
				tracing::warn!(%err, "focusing the composer failed");
			}
		}
	}

	/// What an overlay asked for.
	fn effect(&mut self, ui: &mut Ui, effect: Effect) {
		match effect {
			Effect::Permission { id, outcome } => {
				self.requests.close_sheet(&id);
				if let Some(client) = &self.agent.client {
					client.respond(id, Ok(params(&acp::RequestPermissionResponse::new(outcome))));
				}
			},
			Effect::Elicitation { id, response } => {
				// A URL sheet's Continue keeps it open, waiting for the browser.
				let accepted = matches!(response.action, acp::ElicitationAction::Accept(_));
				self.requests.elicited(&id, accepted);
				if let Some(client) = &self.agent.client {
					client.respond(id, Ok(params(&response)));
				}
			},
			Effect::DeleteSession(id) => {
				let request = acp::DeleteSessionRequest::new(id.clone());
				self.request(acp::AGENT_METHOD_NAMES.session_delete, &request, Pending::Delete(id));
			},
			Effect::Logout => {
				self.request(
					acp::AGENT_METHOD_NAMES.logout,
					&acp::LogoutRequest::new(),
					Pending::Logout,
				);
			},
			Effect::ViewChild(id) => self.view_child(&id),
			Effect::Authenticate(Method::Agent(id)) => {
				self.request(
					acp::AGENT_METHOD_NAMES.authenticate,
					&acp::AuthenticateRequest::new(id),
					Pending::Authenticate,
				);
			},
			Effect::Authenticate(Method::ApiKey { id, prompt, key }) => {
				// The key goes on the wire only; nothing keeps or logs it.
				let body = prompt.params(&id, &key);
				if let Some(client) = &self.agent.client {
					let request = Request {
						what:   Pending::Authenticate,
						method: acp::AGENT_METHOD_NAMES.authenticate,
						params: Value::Null,
					};
					self.requests.issue_secret(client, request, &body);
				}
			},
			Effect::Authenticate(method) => self.sign_in.login = Some(method),
			Effect::NotSignedIn => {
				self.abandon(|p| matches!(p, Pending::Authenticate));
				self.sign_in.signed_out = true;
				if let Some(text) = self.sign_in.resend.take()
					&& self.draft.composer.text.is_empty()
				{
					self.draft.composer.set(text, None);
				}
				self.transcript.error(
					stencil_i18n::tr!("app_input.not_signed_in").into_owned(),
					None,
					stencil_i18n::tr!(
						"app_input.needs_you_to_sign_in_before_it_can_answer",
						agent = self.name()
					),
					vec![CardAction::SignIn],
				);
			},
			Effect::SetConfig { id, value } => self.set_config(id, value),
			Effect::SetMode(mode) => self.set_mode(mode),
			Effect::Load { id, cwd, add_dirs } => {
				if self.prompts.turn.is_some() {
					self.transcript.notice(
						Tone::Warning,
						stencil_i18n::tr!("app_input.stop_the_turn_esc_before_opening_another_session")
							.into_owned(),
					);
				} else {
					let place =
						place_of(&self.launch.cwd, &self.launch.add_dirs, cwd.as_deref(), &add_dirs);
					self.reopen_in(id, place);
				}
			},
			Effect::MoreSessions(cursor) => {
				self.fetch_sessions((!cursor.is_empty()).then_some(cursor));
			},
			Effect::SessionScope(scope) => self.rescope(scope),
			Effect::StopSubagent(id) => {
				if let Some(client) = &self.agent.client {
					client.notify(
						acp::AGENT_METHOD_NAMES.session_cancel,
						&acp::CancelNotification::new(acp::SessionId::new(id)),
					);
				}
			},
			Effect::ExportLog => self.export_log(),
			Effect::Draft(text) => self.draft.composer.set(text, None),
			Effect::Copy(text) => {
				ui.raw(&osc::copy(&text));
				self
					.transcript
					.notice(Tone::Success, stencil_i18n::tr!("app_input.copied").into_owned());
			},
			Effect::NewSession => self.new_session(),
			Effect::Switch(target) => self.leave.exit = Some(Exit::Switch(target)),
			Effect::Rewind(entry) => self.rewind(entry),
			Effect::Open(overlay) => self.overlays.open(overlay),
			Effect::Respond { id, result } => {
				if let Some(Sheet::Plan { tool_call }) = self.requests.take_sheet(&id) {
					self
						.transcript
						.cursor_plan_outcome(&tool_call, &plan_outcome(&result), now_ms());
				}
				if let Some(client) = &self.agent.client {
					client.respond(id, Ok(result));
				}
			},
			Effect::SwitchModel { model, effort } => self.switch_model(model, effort),
		}
	}

	/// The subagent that sent `request`, as the tray names it: the one whose
	/// session it came on or, with Antigravity, whose conversation made the
	/// call. The tray doesn't know every conversation: such a one goes by its
	/// first 8 characters, as in Antigravity's messages.
	fn asker(&self, request: &acp::RequestPermissionRequest) -> Option<String> {
		let label = |id: &str| self.transcript.agent_label(id);
		match agy::caller(&request.tool_call.tool_call_id.0).filter(|_| self.agy()) {
			Some(child) => label(child).or_else(|| child.get(..8)),
			None => label(&request.session_id.0),
		}
		.map(str::to_owned)
	}

	/// Opens the next agent request's sheet when none shows.
	pub(super) fn show_waiting(&mut self) {
		let Some(next) = self.requests.next_waiting(&self.overlays) else {
			return;
		};
		self.screen.dirty = true;
		self.draft.completion.dismiss();
		let (sheet, scope) = (next.sheet(), next.scope());
		let question = |msg: String| (osc::Kind::Question, msg);
		let (id, key, blocker) = match next {
			Waiting::Permission(id, request) => {
				let known = self
					.transcript
					.tool_title(&request.tool_call.tool_call_id.0)
					.map(str::to_owned);
				let title = known
					.clone()
					.or_else(|| request.tool_call.fields.title.clone())
					.unwrap_or_else(|| stencil_i18n::tr!("app_input.permission").into_owned());
				let from = self.asker(&request);
				let sheet = Permission::new(id.clone(), *request, known.as_deref(), from);
				self.overlays.open(sheet);
				let key = Permission::key_for(&id);
				(id, key, (osc::Kind::Permission, title))
			},
			Waiting::Ask(id, message, form) => {
				let blocker = question(message.clone());
				self.overlays.open(Ask::new(id.clone(), message, &form));
				(id, ask::KEY.to_owned(), blocker)
			},
			Waiting::Link(id, message, url) => {
				let key = Link::key_for(&url.elicitation_id.0);
				let blocker = question(message.clone());
				let sheet = Link::new(self.name(), id.clone(), message, *url);
				self.overlays.open(sheet);
				(id, key, blocker)
			},
			Waiting::CursorAsk(id, asked) => {
				let msg = asked
					.title
					.clone()
					.or_else(|| asked.questions.first().map(|q| q.prompt.clone()))
					.unwrap_or_else(|| stencil_i18n::tr!("app_input.question").into_owned());
				self.overlays.open(Ask::cursor(id.clone(), *asked));
				(id, ask::KEY.to_owned(), question(msg))
			},
			Waiting::CursorPlan(id, plan) => {
				let msg = plan
					.name
					.clone()
					.unwrap_or_else(|| stencil_i18n::tr!("app_input.plan").into_owned());
				let sheet = PlanSheet::new(self.name(), id.clone(), *plan);
				self.overlays.open(sheet);
				(id, PlanSheet::KEY.to_owned(), question(msg))
			},
		};
		self.requests.show(Shown { id, key, sheet, scope, blocker });
	}
}
