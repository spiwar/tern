//! The conversation: one omp child per window, the work queued for it and
//! what the window hears back.
//!
//! The [`Agent`] lives on the window's thread. Work goes through a queue run
//! one job at a time, each after the run under way ends (a prompt settles on
//! its `prompt_result`, a run omp starts without one once the agent yields),
//! so each run starts and ends as one turn; the child
//! starts with the first job and stops after [`Config::idle`] with nothing to
//! do. What omp says comes back from [`Agent::poll`] as [`Event`]s: the visible
//! turn's reply and tool steps, the host's tool calls to run and answer
//! ([`Agent::answer`]), scheduled task results and the voice's state. Memory
//! tools run here, never reaching the host.
//!
//! A conversation spans a day: the child resumes it (`--continue`) until
//! the date changes, then a silent memory flush lets Carly save what matters
//! before a new one starts ([`Agent::new_conversation`] does the same on
//! request). [`Agent::history`] asks omp for the conversation so far, for
//! the window to show it ([`Event::History`]).

use std::{
	borrow::Cow,
	collections::VecDeque,
	fmt::Write as _,
	fs, io,
	path::{Path, PathBuf},
	time::{Duration, Instant},
};

use jiff::{Zoned, civil::Date};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stencil_thread::{Later, Qos, Wake, blocking};

use crate::{
	event::{Answer, Attachment, Call, Dictation, Event, Image, Origin, Tool, ToolState, Voice},
	heartbeat,
	history::{self, Exchanges, reply, str_of, visible_text},
	memory::{self, Workspace},
	prompt,
	rpc::{Launcher, Process},
	schedule::TaskId,
};

/// How long the child may sit idle before it is stopped (it holds hundreds
/// of megabytes).
pub const IDLE: Duration = Duration::from_mins(10);

/// The longest an escalated scheduled task may run.
const TASK_LIMIT: Duration = Duration::from_mins(3);

/// How long work in flight may go without a word from omp (no host call
/// pending) before it fails.
const SILENCE: Duration = Duration::from_mins(3);

/// How long omp gets to settle a stopped turn before its child is retired.
const ABORT_GRACE: Duration = Duration::from_secs(5);

/// The events Carly's child streams (the rest are filtered out by omp).
const EVENTS: &[&str] = &[
	"agent_start",
	"agent_end",
	"message_update",
	"message_end",
	"tool_execution_start",
	"tool_execution_end",
];

/// How Carly runs.
pub struct Config {
	/// Builds the omp command.
	pub launcher:  Launcher,
	/// The omp model selector (`@smol`).
	pub model:     String,
	/// The memory workspace ([`Workspace`]).
	pub workspace: PathBuf,
	/// This window's own state: the system prompt, omp's sessions and the
	/// conversation's day.
	pub state:     PathBuf,
	/// What the host says about itself.
	pub host:      prompt::Host,
	/// The host's tools.
	pub tools:     Vec<Tool>,
	/// How long an idle child lives.
	pub idle:      Duration,
}

/// A prompt's message: its text and the images omp sends with it (taken
/// when the prompt is sent).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Message {
	text:   String,
	images: Vec<Image>,
}

impl From<String> for Message {
	fn from(text: String) -> Self {
		Self { text, images: Vec::new() }
	}
}

/// A job for the child, run one at a time.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Job {
	/// A prompt; settles on its `prompt_result`.
	Prompt(Message, Origin),
	/// Archive the conversation and start a new one.
	NewSession,
	/// Fetch the conversation's messages ([`Agent::history`]).
	Messages(Exchanges),
}

/// One page of the conversation; omp may return fewer messages to fit the
/// frame.
fn history_page(id: &str, cursor: Option<&str>) -> Value {
	let mut frame = json!({ "id": id, "type": "get_messages_page", "limit": 256 });
	if let Some(cursor) = cursor {
		frame["cursor"] = json!(cursor);
	}
	frame
}

/// The conversation's day, kept in [`Config::state`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Day {
	/// The day the conversation started.
	day:   Option<Date>,
	/// The turns the user took in it.
	turns: u32,
}

/// The running child and what is in flight on it.
struct Child {
	/// The process.
	process:  Process,
	/// The job sent and not settled, with its request id.
	job:      Option<(String, Job)>,
	/// The agent run streaming now.
	turn:     Option<Turn>,
	/// The id of a `live_start` or `live_connect` waiting for its response.
	live:     Option<String>,
	/// The id of the `live_stop` ending a window's call. omp reports the end
	/// (`live_end`) before it can take another call, and answers this once it
	/// can.
	hangup:   Option<String>,
	/// The selector this child was launched with.
	model:    String,
	/// The host's guide or tools changed since it launched
	/// ([`Agent::configure`]): replaced before its next job.
	stale:    bool,
	/// An orderly voice stop before replacing this child.
	stopping: Option<String>,
	/// The running task's ceiling, measured from sending its prompt.
	deadline: Option<Instant>,
	/// When a stopped turn must have settled ([`ABORT_GRACE`]).
	aborted:  Option<Instant>,
}

/// A window's realtime voice call ([`Agent::voice_connect`]).
struct WindowCall {
	/// The window's name for it.
	id:      String,
	/// Why it failed, once omp said so and until it has let go of it.
	error:   Option<String>,
	/// Its window let go of it ([`Agent::voice_drop`]).
	dropped: bool,
}

/// One agent run, from `agent_start` to its settling.
#[derive(Default)]
struct Turn {
	/// Where it came from.
	origin: Option<Origin>,
	/// Assistant messages' visible text, by message id, in order.
	texts:  Vec<(String, String)>,
	/// The last assistant message's error.
	error:  Option<String>,
	/// The reply changed since the window last heard it.
	dirty:  bool,
}

impl Turn {
	/// The assistant messages' texts in order.
	fn texts(&self) -> impl Iterator<Item = &str> {
		self.texts.iter().map(|(_, text)| text.as_str())
	}

	/// Message `id`'s text, made on first use.
	fn message(&mut self, id: &str) -> &mut String {
		let at = self
			.texts
			.iter()
			.position(|(m, _)| m == id)
			.unwrap_or_else(|| {
				self.texts.push((id.to_owned(), String::new()));
				self.texts.len() - 1
			});
		&mut self.texts[at].1
	}
}

/// Carly's agent: one window's assistant.
pub struct Agent {
	/// How it runs.
	config:       Config,
	/// The memory.
	workspace:    Workspace,
	/// Pokes the window when frames arrive (held until [`Self::set_wake`]).
	wake:         Later,
	/// The child, while it runs.
	child:        Option<Child>,
	/// Jobs waiting for the child.
	queue:        VecDeque<Job>,
	/// An accepted heartbeat waiting for its prompt to be readied off-thread.
	heartbeat:    Option<flume::Receiver<io::Result<Option<String>>>>,
	/// What the window hears next.
	events:       Vec<Event>,
	/// The last request id.
	next:         u64,
	/// The in-memory identity of the omp conversation.
	conversation: u64,
	/// Stable identity of the current agent turn.
	turn:         u64,
	/// When something last happened (the idle stop counts from it).
	active:       Instant,
	/// The voice is on (or starting).
	voice:        bool,
	/// The voice is a window's call ([`Agent::voice_connect`]). Held until the
	/// call has ended, not only been told to stop: a child replaced meanwhile
	/// must not restart it as a local voice, which would open this machine's
	/// microphone.
	voice_call:   Option<WindowCall>,
	/// The user stopped the voice: whatever omp then says failed (a start it
	/// cut short, the session it could not close cleanly) is no news.
	voice_quit:   bool,
	/// Voice choice to restore across an orderly child replacement.
	voice_name:   String,
	voice_resume: Option<String>,
	/// The dictation capture under way (its id, also its start's request
	/// id), until omp ends it.
	dictation:    Option<String>,
	/// A successful reset needs a freshly bootstrapped child.
	refresh:      bool,
	/// Host calls that have not been answered or cancelled.
	calls:        Vec<String>,
}

impl Agent {
	/// Carly over `config`; nothing starts until the first job.
	pub fn new(config: Config) -> Self {
		let workspace = Workspace::new(config.workspace.clone());
		Self {
			config,
			workspace,
			wake: Later::default(),
			child: None,
			queue: VecDeque::new(),
			heartbeat: None,
			events: Vec::new(),
			next: 0,
			conversation: 0,
			turn: 0,
			active: Instant::now(),
			voice: false,
			voice_call: None,
			voice_quit: false,
			voice_name: String::new(),
			voice_resume: None,
			dictation: None,
			refresh: false,
			calls: Vec::new(),
		}
	}

	/// Sets how the window is woken; frames that arrived before wake it now.
	pub fn set_wake(&mut self, wake: Wake) {
		self.wake.set(wake);
	}

	/// Changes whenever omp successfully starts a new conversation.
	pub const fn conversation(&self) -> u64 {
		self.conversation
	}

	/// Identifies the current turn across all of its host calls.
	pub const fn turn(&self) -> u64 {
		self.turn
	}

	/// The memory workspace.
	pub const fn workspace(&self) -> &Workspace {
		&self.workspace
	}

	/// Uses `host` and `tools` from the next child on: a running one is
	/// replaced once in-flight work settles, as for [`Self::set_model`].
	pub fn configure(&mut self, host: prompt::Host, tools: Vec<Tool>) {
		if self.config.host == host && self.config.tools == tools {
			return;
		}
		self.config.host = host;
		self.config.tools = tools;
		if let Some(child) = &mut self.child {
			child.stale = true;
		}
		self.pump();
	}

	/// Uses `model` for the next request, after any in-flight work settles.
	/// Voice is stopped and restored across the child replacement; a call
	/// whose media is the window's ([`Self::voice_connect`]) ends instead.
	pub fn set_model(&mut self, model: &str) {
		if self.config.model != model {
			model.clone_into(&mut self.config.model);
			self.pump();
		}
	}

	/// Whether a job or turn is in flight or waiting; fetching the
	/// conversation ([`Agent::history`]) is not work the window waits on.
	pub fn busy(&self) -> bool {
		self
			.queue
			.iter()
			.any(|job| !matches!(job, Job::Messages(_)))
			|| self.child.as_ref().is_some_and(|c| {
				c.turn.is_some()
					|| c
						.job
						.as_ref()
						.is_some_and(|(_, job)| !matches!(job, Job::Messages(_)))
			})
	}

	/// Whether the voice is on.
	pub const fn voice(&self) -> bool {
		self.voice
	}

	/// Whether the child runs.
	pub const fn running(&self) -> bool {
		self.child.is_some()
	}

	/// Asks Carly `text` with what the user `attached` (each with the number
	/// the host shows it by, `#1`), the host's `context` ahead of it.
	pub fn ask(&mut self, text: &str, attached: Vec<(u32, Attachment)>, context: &str) {
		self.rollover();
		let text = prompt::request(context, &prompt::attached(text, &attached));
		let images = attached
			.into_iter()
			.filter_map(|(_, a)| match a {
				Attachment::Image(image) => Some(image),
				Attachment::Text(_) | Attachment::File(_) => None,
			})
			.collect();
		self
			.queue
			.push_back(Job::Prompt(Message { text, images }, Origin::User));
		self.pump();
	}

	/// Queues a user-clicked canvas action, with the host's window context.
	pub fn act(&mut self, text: &str, context: &str) {
		self.rollover();
		self
			.queue
			.push_back(Job::Prompt(prompt::action(context, text).into(), Origin::Action));
		self.pump();
	}

	/// Runs task `id` unless Carly is busy or the voice is on. The heartbeat
	/// (id zero) reads the workspace's checklist off-thread, then runs it
	/// with `text` after it. An empty checklist reports [`Event::Skipped`].
	pub fn run_task(&mut self, id: TaskId, title: &str, text: &str, context: &str) -> bool {
		if self.busy() || self.voice {
			return false;
		}
		if id == TaskId(0) {
			if self.heartbeat.is_some() {
				return false;
			}
			let workspace = self.workspace.clone();
			let (title, text, context) = (title.to_owned(), text.to_owned(), context.to_owned());
			let wake = Wake::Later(self.wake.clone());
			let (tx, rx) = flume::bounded(1);
			match blocking::run(Qos::Utility, move || {
				let ready = workspace.checklist().map(|checklist| {
					checklist.map(|checklist| {
						prompt::task(id, &title, &(heartbeat::prompt(&checklist) + &text), &context)
					})
				});
				if tx.send(ready).is_ok() {
					wake.wake();
				}
			}) {
				Ok(()) => self.heartbeat = Some(rx),
				Err(error) => {
					self.heartbeat_failed(error);
					Wake::Later(self.wake.clone()).wake();
				},
			}
		} else {
			self.queue_task(id, prompt::task(id, title, text, context));
		}
		true
	}

	/// Dispatches a ready heartbeat without cutting into work or voice that
	/// began while the checklist was being read.
	fn finish_heartbeat(&mut self) {
		let Some(ready) = &self.heartbeat else {
			return;
		};
		if self.busy() || self.voice {
			return;
		}
		let result = match ready.try_recv() {
			Ok(result) => result,
			Err(flume::TryRecvError::Empty) => return,
			Err(error) => Err(io::Error::other(error)),
		};
		self.heartbeat = None;
		match result {
			Ok(Some(prompt)) => self.queue_task(TaskId(0), prompt),
			Ok(None) => self.events.push(Event::Skipped(TaskId(0))),
			Err(error) => self.heartbeat_failed(error),
		}
	}

	/// Reports a checklist read that failed instead of recording an empty beat.
	fn heartbeat_failed(&mut self, error: io::Error) {
		let why = stencil_i18n::tr!("error.heartbeat", error = error.to_string());
		self
			.events
			.push(Event::Dropped(Origin::Task(TaskId(0)), why));
	}

	/// Runs a prepared task prompt in the current day's conversation.
	fn queue_task(&mut self, id: TaskId, prompt: String) {
		self.rollover();
		self
			.queue
			.push_back(Job::Prompt(prompt.into(), Origin::Task(id)));
		self.pump();
	}

	/// Asks omp for the conversation so far ([`Event::History`]); with no
	/// conversation to show, answers at once without starting omp. The
	/// window calls it to fill its conversation view.
	pub fn history(&mut self) {
		let day = self.load_day();
		if self.child.is_some() || (day.day == Some(Zoned::now().date()) && day.turns > 0) {
			self.queue.push_back(Job::Messages(Exchanges::default()));
			self.pump();
		} else {
			self.events.push(Event::History(Ok(Vec::new())));
		}
	}

	/// Starts a new conversation: outstanding host calls are cancelled and
	/// Carly saves what matters after the current work settles. An accepted
	/// reset reloads the workspace bootstrap before any subsequent request.
	pub fn new_conversation(&mut self) {
		for id in std::mem::take(&mut self.calls) {
			self.answer(&id, Answer::err(stencil_i18n::tr!("status.cancelled")));
			self
				.events
				.retain(|event| !matches!(event, Event::Call(call) if call.id == id));
			self.events.push(Event::Cancel(id));
		}
		if self.load_day().turns == 0 && !self.busy() {
			return;
		}
		self
			.queue
			.push_back(Job::Prompt(String::from(prompt::FLUSH).into(), Origin::Flush));
		self.queue.push_back(Job::NewSession);
		self.pump();
	}

	/// Stops the running turn and discards waiting user prompts (their turns
	/// end, stopped), keeping scheduled jobs. A child that has not settled
	/// the turn [`ABORT_GRACE`] later is retired.
	pub fn abort(&mut self) {
		let (dropped, kept): (VecDeque<Job>, VecDeque<Job>) = std::mem::take(&mut self.queue)
			.into_iter()
			.partition(|job| matches!(job, Job::Prompt(_, Origin::User | Origin::Action)));
		self.queue = kept;
		self.discard(dropped, &stencil_i18n::tr!("status.stopped"));
		if let Some(child) = &mut self.child
			&& (child.job.is_some() || child.turn.is_some())
		{
			child.process.send(&json!({ "type": "abort" }));
			child
				.aborted
				.get_or_insert_with(|| Instant::now() + ABORT_GRACE);
		}
	}

	/// Starts the realtime voice (`voice` names it; empty: omp's setting),
	/// told what `USER.md` says at this moment.
	pub fn voice_start(&mut self, voice: &str) {
		if self.voice {
			return;
		}
		voice.clone_into(&mut self.voice_name);
		self.voice_open("live_start", None, voice);
	}

	/// Starts the realtime voice over the window's own WebRTC offer (`voice`
	/// names it; empty: omp's setting): the window owns the microphone and
	/// speaker, omp the signaling. Reports omp's [`Voice::Answer`], then
	/// [`Voice::CallEnded`], both naming the window's `call`.
	///
	/// A blank offer is refused here, so omp never opens this machine's
	/// microphone for it. An offer while the voice is on is refused too and
	/// ends the call under way, whose window has moved on to another.
	pub fn voice_connect(&mut self, call: String, sdp_offer: &str, voice: &str) {
		let refused = if sdp_offer.trim().is_empty() {
			stencil_i18n::tr!("error.voice_connect")
		} else if self.voice {
			if !self.voice_quit {
				self.voice_stop();
			}
			stencil_i18n::tr!("error.voice_ending")
		} else {
			self.voice_call = Some(WindowCall { id: call, error: None, dropped: false });
			self.voice_resume = None;
			self.voice_open("live_connect", Some(sdp_offer), voice);
			return;
		};
		self
			.events
			.push(Event::Voice(Voice::CallEnded { call, error: Some(refused.into()) }));
	}

	/// Sends the command that turns the voice on, starting the child first.
	fn voice_open(&mut self, command: &str, sdp_offer: Option<&str>, voice: &str) {
		self.voice = true;
		self.voice_quit = false;
		self.ensure_child();
		let id = self.id();
		let instructions = prompt::live(self.workspace.preferences().as_deref());
		let mut frame = json!({ "id": id, "type": command, "instructions": instructions });
		if let Some(offer) = sdp_offer {
			frame["sdpOffer"] = json!(offer);
		}
		if !voice.trim().is_empty() {
			frame["voice"] = json!(voice.trim());
		}
		if let Some(child) = &mut self.child {
			child.process.send(&frame);
			child.live = Some(id);
		}
	}

	/// The voice ended, with why when it failed; whether it was on. A window's
	/// call says which one, unless that window let go of it.
	fn voice_ended(&mut self, error: Option<String>) -> bool {
		let call = self.voice_call.take();
		if !std::mem::take(&mut self.voice) {
			return false;
		}
		let voice = match call {
			None => Voice::Ended(error),
			Some(WindowCall { dropped: true, .. }) => return true,
			Some(call) => {
				let failed = call.error.filter(|_| !self.voice_quit);
				Voice::CallEnded { call: call.id, error: failed.or(error) }
			},
		};
		self.events.push(Event::Voice(voice));
		true
	}

	/// Ends a window's call whose window is gone, microphone and all. The next
	/// window to hold Carly hears nothing more of it.
	pub fn voice_drop(&mut self) {
		if let Some(call) = &mut self.voice_call {
			call.dropped = true;
			self.voice_stop();
		}
	}

	/// Stops the realtime voice.
	pub fn voice_stop(&mut self) {
		self.voice_resume = None;
		if !self.voice {
			return;
		}
		self.voice_quit = true;
		if self.voice_call.is_some() {
			self.hang_up();
		} else if let Some(child) = &self.child {
			child.process.send(&json!({ "type": "live_stop" }));
		}
	}

	/// Asks omp to let go of the window's call, which ends with the answer.
	fn hang_up(&mut self) {
		let id = self.id();
		if let Some(child) = self.child.as_mut().filter(|child| child.hangup.is_none()) {
			child
				.process
				.send(&json!({ "id": id, "type": "live_stop" }));
			child.hangup = Some(id);
			// omp gets the whole silence to answer, however quiet the call was.
			self.active = Instant::now();
		}
	}

	/// Starts dictating for the host's field: omp records with its
	/// speech-to-text settings and reports [`Event::Dictation`] until the
	/// capture ends, exactly once ([`Dictation::Ended`]). No-op while a
	/// capture runs; omp refuses one while the voice is on or its
	/// speech-to-text is off.
	pub fn dictation_start(&mut self) {
		if self.dictation.is_some() {
			return;
		}
		let id = self.id();
		self.dictation = Some(id.clone());
		self.ensure_child();
		if let Some(child) = &self.child {
			child
				.process
				.send(&json!({ "id": id, "type": "dictation_start", "captureId": id }));
		}
	}

	/// Stops the capture: omp transcribes what it recorded and ends it.
	pub fn dictation_stop(&mut self) {
		if self.dictation.is_none() {
			return;
		}
		if let Some(child) = &self.child {
			child.process.send(&json!({ "type": "dictation_stop" }));
		}
	}

	/// Answers host tool call `id`.
	pub fn answer(&mut self, id: &str, answer: Answer) {
		self.calls.retain(|call| call != id);
		self
			.events
			.retain(|event| !matches!(event, Event::Call(call) if call.id == id));
		self.active = Instant::now();
		if let Some(child) = &self.child {
			let content: Vec<Value> = std::iter::once(json!({ "type": "text", "text": answer.text }))
				.chain(answer.images.into_iter().map(Image::content))
				.collect();
			child.process.send(&json!({
				"type": "host_tool_result",
				"id": id,
				"result": { "content": content, "details": {} },
				"isError": answer.error,
			}));
		}
	}

	/// Applies child frames, enforces task deadlines, fails work omp stopped
	/// answering or did not stop, and stops an idle child.
	pub fn poll(&mut self, now: Instant) -> Vec<Event> {
		if self
			.child
			.as_ref()
			.and_then(|child| child.deadline)
			.is_some_and(|at| now >= at)
		{
			self.retire(&stencil_i18n::tr!("status.timeout"));
		}
		if let Some(child) = &self.child {
			let taken = child.process.take();
			if !taken.frames.is_empty() {
				self.active = now;
			}
			for frame in taken.frames {
				self.frame(frame);
			}
			if let Some(why) = taken.ended {
				self.ended(why);
			}
		}
		if let Some(child) = &mut self.child
			&& child.job.is_none()
			&& child.turn.is_none()
		{
			// The stopped turn settled.
			child.aborted = None;
		}
		if let Some((at, why)) = self.overdue()
			&& now >= at
		{
			self.retire(&stencil_i18n::tr!(why));
		}
		if let Some(turn) = self.child.as_mut().and_then(|c| c.turn.as_mut())
			&& turn.dirty
		{
			turn.dirty = false;
			if turn.origin.is_some_and(Origin::shown) {
				// A streamed dot may still turn out to be tool filler.
				let text = reply(turn.texts().filter(|text| !history::placeholder(text)));
				self.events.push(Event::Reply(text));
			}
		}
		self.pump();
		self.finish_heartbeat();
		if self.idle() && now.duration_since(self.active) >= self.config.idle {
			tracing::debug!("stopping carly's idle omp");
			self.child = None;
		}
		std::mem::take(&mut self.events)
	}

	/// When polling is next needed for an idle stop, a task deadline or work
	/// that is [overdue](Self::overdue).
	pub fn due(&self) -> Option<Instant> {
		let idle = self.idle().then(|| self.active + self.config.idle);
		let deadline = self.child.as_ref().and_then(|child| child.deadline);
		let overdue = self.overdue().map(|(at, _)| at);
		[idle, deadline, overdue].into_iter().flatten().min()
	}

	/// When the work in flight fails unless omp settles it first, and why: a
	/// stopped turn after [`ABORT_GRACE`], else [`SILENCE`] after omp last
	/// said anything while no host call waits on the window. A window's call
	/// omp never lets go of counts too: it would refuse every later one.
	fn overdue(&self) -> Option<(Instant, &'static str)> {
		let child = self.child.as_ref()?;
		if child.job.is_none() && child.turn.is_none() && child.hangup.is_none() {
			return None;
		}
		if let Some(at) = child.aborted {
			return Some((at, "status.stopped"));
		}
		self
			.calls
			.is_empty()
			.then(|| (self.active + SILENCE, "status.silent"))
	}

	/// Stops the child (the window closes).
	pub fn stop(&mut self) {
		self.child = None;
		self.queue.clear();
		self.heartbeat = None;
		self.calls.clear();
		self.voice = false;
		self.voice_call = None;
		self.voice_resume = None;
		self.dictation = None;
		self.refresh = false;
	}

	/// Whether a running child has nothing to do.
	fn idle(&self) -> bool {
		!self.voice
			&& self.dictation.is_none()
			&& self.queue.is_empty()
			&& self
				.child
				.as_ref()
				.is_some_and(|c| c.job.is_none() && c.turn.is_none() && c.live.is_none())
	}

	/// The next request id.
	fn id(&mut self) -> String {
		self.next += 1;
		format!("c{}", self.next)
	}

	/// Sends the next job when the child is free, starting it first.
	fn pump(&mut self) {
		let replace = self
			.child
			.as_ref()
			.is_some_and(|child| self.refresh || child.stale || child.model != self.config.model);
		if replace {
			let Some(child) = self.child.as_ref() else {
				return;
			};
			if child.job.is_some()
				|| child.turn.is_some()
				|| child.live.is_some()
				|| child.stopping.is_some()
				|| self.dictation.is_some()
			{
				return;
			}
			if self.voice {
				// The window's call ends here: its offer is spent, and restarting
				// it as a local voice would open this machine's microphone.
				if self.voice_call.is_none() {
					self.voice_resume = Some(self.voice_name.clone());
				}
				let id = self.id();
				if let Some(child) = &mut self.child {
					child
						.process
						.send(&json!({ "id": id, "type": "live_stop" }));
					child.stopping = Some(id);
				}
				return;
			}
			self.child = None;
			let refresh = std::mem::take(&mut self.refresh);
			if refresh {
				self.ensure_child();
			}
			if let Some(voice) = self.voice_resume.take() {
				self.voice_start(&voice);
			}
		}
		if self.queue.is_empty() {
			return;
		}
		self.ensure_child();
		let id = self.id();
		// Every job waits for the run under way (the voice's, or one omp woke
		// for on its own) to end: a prompt joining it would settle that run as
		// its own, and the window would never hear the run end.
		let Some(child) = self
			.child
			.as_mut()
			.filter(|c| c.job.is_none() && c.turn.is_none())
		else {
			return;
		};
		let Some(mut job) = self.queue.pop_front() else {
			return;
		};
		let frame = match &mut job {
			Job::Prompt(message, origin) => {
				// A run omp started whose `agent_start` is still on its way takes
				// the prompt as a follow-up instead of refusing it, and becomes
				// its turn.
				let mut frame = json!({
					"id": id,
					"type": "prompt",
					"message": message.text,
					"streamingBehavior": "followUp",
				});
				// The settling job keeps its text, not the images' bytes.
				let images: Vec<Value> = std::mem::take(&mut message.images)
					.into_iter()
					.map(Image::content)
					.collect();
				if !images.is_empty() {
					frame["images"] = Value::Array(images);
				}
				tracing::debug!(origin = ?origin, "carly prompt sent");
				frame
			},
			Job::NewSession => json!({ "id": id, "type": "new_session" }),
			Job::Messages(_) => history_page(&id, None),
		};
		self.active = Instant::now();
		child.deadline =
			matches!(&job, Job::Prompt(_, Origin::Task(_))).then(|| self.active + TASK_LIMIT);
		child.aborted = None;
		child.process.send(&frame);
		child.job = Some((id, job));
	}

	/// Starts the child with the workspace, tools and current conversation.
	fn ensure_child(&mut self) {
		if self.child.is_some() {
			return;
		}
		match self.spawn(Wake::Later(self.wake.clone())) {
			Ok(child) => self.child = Some(child),
			Err(why) => self.start_failed(why),
		}
	}

	/// A failed launch fails what waited for it: every queued prompt's turn
	/// (so task runners record it too), the dictation and the voice.
	fn start_failed(&mut self, why: String) {
		let jobs = std::mem::take(&mut self.queue);
		let dropped = self.discard(jobs, &why);
		let dictated = self.dictation.take().is_some();
		if dictated {
			self
				.events
				.push(Event::Dictation(Dictation::Ended(String::new(), Some(why.clone()))));
		}
		let said = dropped || dictated;
		if self.voice {
			self.voice_resume = None;
			self.voice_ended(Some(why));
		} else if !said {
			self.events.push(Event::Failed(why));
		}
	}

	/// Settles waiting `jobs`, which will never run: each shown prompt's turn
	/// ends with `why` ([`Event::Dropped`]; not counting toward the day), each
	/// conversation fetch fails with it ([`Event::History`]); the memory
	/// flush and resets are dropped. Whether the window heard of one.
	fn discard(&mut self, jobs: VecDeque<Job>, why: &str) -> bool {
		let mut fetches = 0;
		let dropped: Vec<Event> = jobs
			.into_iter()
			.rev()
			.filter_map(|job| match job {
				Job::Prompt(_, origin) if origin.shown() => {
					Some(Event::Dropped(origin, why.to_owned()))
				},
				Job::Messages(_) => {
					fetches += 1;
					None
				},
				_ => None,
			})
			.collect();
		let said = !dropped.is_empty() || fetches > 0;
		// Drops the window has yet to hear are of older prompts (each failed
		// start drops the one just queued): these go ahead of them, keeping
		// every drop newest first.
		let at = self
			.events
			.iter()
			.position(|event| matches!(event, Event::Dropped(..)))
			.unwrap_or(self.events.len());
		self.events.splice(at..at, dropped);
		for _ in 0..fetches {
			self.events.push(Event::History(Err(why.to_owned())));
		}
		said
	}

	/// Writes the system prompt and starts omp.
	fn spawn(&mut self, wake: Wake) -> Result<Child, String> {
		if let Err(e) = self.workspace.ensure() {
			tracing::warn!(error = %e, "cannot seed carly's workspace");
		}
		let day = self.load_day();
		let today = Zoned::now().date();
		let resume = day.turns > 0;
		if resume && day.day != Some(today) && !self.queue.contains(&Job::NewSession) {
			self.queue.push_front(Job::NewSession);
			self
				.queue
				.push_front(Job::Prompt(String::from(prompt::FLUSH).into(), Origin::Flush));
		} else if !resume {
			self.save_day(Day { day: Some(today), turns: 0 });
		}
		let state = &self.config.state;
		fs::create_dir_all(state.join("sessions"))
			.map_err(|e| stencil_i18n::tr!("error.prepare", error = e.to_string()))?;
		let system =
			prompt::system(&self.config.host, &self.workspace, &self.workspace.bootstrap(today));
		let system_file = state.join("system.md");
		write_private(&system_file, &system)
			.map_err(|e| stencil_i18n::tr!("error.prompt", error = e.to_string()))?;
		let mut args: Vec<String> = [
			"--mode",
			"rpc",
			"--no-tools",
			// omp's file and shell tools beside the host's. They start in her
			// workspace (this process's cwd); the user's files are absolute
			// paths or a `cd` away.
			"--tools",
			"read,grep,bash,write",
			"--no-skills",
			"--no-rules",
			"--no-extensions",
			"--no-lsp",
			"--no-title",
		]
		.map(String::from)
		.to_vec();
		args.extend([
			String::from("--model"),
			self.config.model.clone(),
			String::from("--system-prompt"),
			system_file.display().to_string(),
			String::from("--session-dir"),
			state.join("sessions").display().to_string(),
		]);
		if resume {
			args.push(String::from("--continue"));
		}
		let process =
			Process::start(self.config.launcher.clone(), args, self.workspace.root().to_owned(), wake);
		let mut tools: Vec<Value> = self.config.tools.iter().map(definition).collect();
		tools.extend(memory_tools().iter().map(definition));
		process.send(&json!({ "type": "set_host_tools", "tools": tools }));
		process
			.send(&json!({ "type": "set_event_filter", "events": EVENTS, "messageUpdates": "delta" }));
		self.active = Instant::now();
		Ok(Child {
			process,
			job: None,
			turn: None,
			live: None,
			hangup: None,
			model: self.config.model.clone(),
			stale: false,
			stopping: None,
			deadline: None,
			aborted: None,
		})
	}

	/// Starts the new day with a fresh session, saving any remembered turns
	/// first.
	fn rollover(&mut self) {
		let day = self.load_day();
		let today = Zoned::now().date();
		if self.child.is_some() && day.day != Some(today) && !self.queue.contains(&Job::NewSession) {
			if day.turns > 0 {
				self
					.queue
					.push_back(Job::Prompt(String::from(prompt::FLUSH).into(), Origin::Flush));
			}
			self.queue.push_back(Job::NewSession);
		}
	}

	/// Applies one frame.
	fn frame(&mut self, frame: Value) {
		let kind = frame
			.get("type")
			.and_then(Value::as_str)
			.unwrap_or_default();
		match kind {
			"response" => self.response(&frame),
			"prompt_result" => self.prompt_result(&frame),
			"agent_start" => self.agent_start(),
			"message_update" => self.message_update(&frame),
			"message_end" => self.message_end(&frame),
			"tool_execution_start" | "tool_execution_end" => self.tool_event(kind, &frame),
			"agent_end" => self.agent_end(&frame),
			"host_tool_call" => self.host_call(&frame),
			"host_tool_cancel" => {
				if let Some(id) = frame.get("targetId").and_then(Value::as_str) {
					self.calls.retain(|call| call != id);
					self.events.push(Event::Cancel(id.to_owned()));
				}
			},
			"extension_ui_request" => self.ui_request(&frame),
			"dictation_state" | "dictation_transcript" | "dictation_end" => {
				self.dictation_frame(kind, &frame);
			},
			// A call its window let go of still talks until omp ends it.
			"live_phase" | "live_levels" | "live_transcript"
				if self.voice_call.as_ref().is_some_and(|call| call.dropped) => {},
			"live_phase" => {
				let phase = str_of(&frame, "phase");
				self.events.push(Event::Voice(Voice::Phase(phase)));
			},
			"live_levels" => {
				let level = |key| frame.get(key).and_then(Value::as_f64).unwrap_or(0.0) as f32;
				self
					.events
					.push(Event::Voice(Voice::Levels(level("input"), level("output"))));
			},
			"live_transcript" => {
				let text = str_of(&frame, "text");
				let done = frame.get("final").and_then(Value::as_bool).unwrap_or(false);
				let voice = if frame.get("role").and_then(Value::as_str) == Some("user") {
					Voice::Heard(text, done)
				} else {
					Voice::Said(text, done)
				};
				self.events.push(Event::Voice(voice));
			},
			"live_end" => {
				// The orderly stop before a child replacement ends this session,
				// not the voice: the stop's response hands it to the next child.
				if self.child.as_ref().is_some_and(|c| c.stopping.is_some()) {
					return;
				}
				let error = frame
					.get("error")
					.and_then(Value::as_str)
					.filter(|_| !self.voice_quit)
					.map(str::to_owned);
				if let Some(call) = &mut self.voice_call {
					call.error = call.error.take().or(error);
					self.hang_up();
				} else {
					self.voice_ended(error);
				}
			},
			_ => {},
		}
	}

	/// A frame of the capture under way (a stopped one's are stale).
	fn dictation_frame(&mut self, kind: &str, frame: &Value) {
		let capture = frame.get("captureId").and_then(Value::as_str);
		if capture.is_none() || capture != self.dictation.as_deref() {
			return;
		}
		let news = match kind {
			"dictation_state" => Dictation::Phase(str_of(frame, "state")),
			"dictation_transcript" => Dictation::Heard(str_of(frame, "text")),
			_ => {
				self.dictation = None;
				let error = frame
					.get("error")
					.and_then(Value::as_str)
					.map(str::to_owned);
				Dictation::Ended(str_of(frame, "text"), error)
			},
		};
		self.events.push(Event::Dictation(news));
	}

	/// A command's response: a failed job settles with its error, a failed
	/// voice start ends the voice, a new session starts the day afresh.
	fn response(&mut self, frame: &Value) {
		let Some(child) = &mut self.child else {
			return;
		};
		let id = frame.get("id").and_then(Value::as_str).unwrap_or_default();
		let ok = frame
			.get("success")
			.and_then(Value::as_bool)
			.unwrap_or(false);
		let error = || str_of(frame, "error");
		// A start omp refused before recording (the voice on, speech-to-text
		// off) gets no `dictation_end`; one that failed later had its own.
		if self.dictation.as_deref() == Some(id) {
			if !ok {
				self.dictation = None;
				self
					.events
					.push(Event::Dictation(Dictation::Ended(String::new(), Some(error()))));
			}
			return;
		}
		if child.stopping.as_deref() == Some(id) {
			child.stopping = None;
			if ok {
				// The user stopped the voice while it moved, or its media is the
				// window's: it ends here, the session's `live_end` having gone
				// unreported.
				if self.voice_resume.is_none() {
					self.voice_ended(None);
				} else {
					self.voice = false;
				}
			} else {
				// No agent work is in flight; retire the failed bridge without
				// silently reconnecting it. Queued prompts still use the new child.
				self.voice_resume = None;
				let why = stencil_i18n::tr!("error.voice_restart", error = error());
				self.voice_ended(Some(why));
			}
			return;
		}
		if child.hangup.as_deref() == Some(id) {
			child.hangup = None;
			self.voice_ended(None);
			return;
		}
		if child.live.as_deref() == Some(id) {
			child.live = None;
			// A start that ended before its answer (`live_end` came first)
			// was reported then; this failure only says it was cut short.
			if ok {
				// Once stopped, a call's answer is no news: its window has hung up.
				let Some(call) = self.voice_call.as_mut().filter(|_| !self.voice_quit) else {
					return;
				};
				let answer = frame
					.pointer("/data/sdpAnswer")
					.and_then(Value::as_str)
					.filter(|answer| !answer.trim().is_empty());
				if let Some(sdp) = answer {
					let answer = Voice::Answer { call: call.id.clone(), sdp: sdp.to_owned() };
					self.events.push(Event::Voice(answer));
				} else {
					call.error = Some(stencil_i18n::tr!("error.voice_connect").into());
					self.hang_up();
				}
			} else if child.hangup.is_none() {
				let error = error();
				let error = if error.starts_with("Unknown command") {
					String::from(stencil_i18n::tr!("status.voice_update"))
				} else {
					error
				};
				self.voice_ended((!self.voice_quit).then_some(error));
			}
			return;
		}
		if child.job.as_ref().is_some_and(|(job, _)| job == id) {
			let Some((_, job)) = child.job.take() else {
				return;
			};
			let local = frame.pointer("/data/agentInvoked").and_then(Value::as_bool) == Some(false);
			match job {
				Job::NewSession => {
					if ok && frame.pointer("/data/cancelled").and_then(Value::as_bool) != Some(true) {
						self.refresh = true;
						self.conversation += 1;
						self.save_day(Day { day: Some(Zoned::now().date()), turns: 0 });
					} else {
						tracing::warn!(error = %error(), "carly's new session failed");
					}
				},
				Job::Messages(mut exchanges) => {
					let history = if !ok {
						Err(error())
					} else if let Some(messages) =
						frame.pointer("/data/messages").and_then(Value::as_array)
					{
						exchanges.extend(messages, |name| self.label(name));
						if let Some(cursor) = frame.pointer("/data/nextCursor").and_then(Value::as_str) {
							// Keep the fetch in flight so a queued prompt or reset
							// can't change omp's conversation between pages.
							let next = self.id();
							if let Some(child) = &mut self.child {
								child.process.send(&history_page(&next, Some(cursor)));
								child.job = Some((next, Job::Messages(exchanges)));
							}
							return;
						}
						Ok(exchanges.finish())
					} else {
						Err(String::from(stencil_i18n::tr!("status.no_messages")))
					};
					self.events.push(Event::History(history));
				},
				// Refused, or handled by omp without the agent (no
				// `prompt_result` follows `agentInvoked: false`).
				Job::Prompt(_, origin) if !ok || local => {
					child.deadline = None;
					let turn = child.turn.take();
					self.settle(origin, turn, (!ok).then(error));
				},
				// Accepted: it settles on its `prompt_result`.
				job @ Job::Prompt(..) => child.job = Some((id.to_owned(), job)),
			}
			return;
		}
		if !ok {
			let command = str_of(frame, "command");
			tracing::warn!(command, error = %error(), "carly's omp refused a command");
			if command == "set_host_tools" {
				self
					.events
					.push(Event::Failed(stencil_i18n::tr!("error.tools", error = error())));
			}
		}
	}

	/// A prompt settled: its turn ends.
	fn prompt_result(&mut self, frame: &Value) {
		let Some(child) = &mut self.child else {
			return;
		};
		let id = frame.get("id").and_then(Value::as_str).unwrap_or_default();
		if child.job.as_ref().is_none_or(|(job, _)| job != id) {
			return;
		}
		let Some((_, Job::Prompt(_, origin))) = child.job.take() else {
			return;
		};
		child.deadline = None;
		let turn = child.turn.take();
		let error = match frame.get("status").and_then(Value::as_str) {
			Some("error") => Some(
				frame
					.pointer("/error/message")
					.and_then(Value::as_str)
					.map_or_else(|| stencil_i18n::tr!("status.turn_failed").into_owned(), str::to_owned),
			),
			Some("aborted") => Some(String::from(stencil_i18n::tr!("status.stopped"))),
			_ => None,
		};
		self.settle(origin, turn, error);
	}

	/// Tells the window how a turn of `origin` ended.
	fn settle(&mut self, origin: Origin, turn: Option<Turn>, error: Option<String>) {
		let text = turn.as_ref().map_or_default(|turn| reply(turn.texts()));
		let counts = match origin {
			Origin::User | Origin::Voice | Origin::Action => true,
			Origin::Task(_) => !heartbeat::is_ack(&text),
			Origin::Flush => false,
		};
		if counts {
			let mut day = self.load_day();
			day.turns += 1;
			day.day.get_or_insert_with(|| Zoned::now().date());
			self.save_day(day);
		}
		match origin {
			Origin::User | Origin::Voice | Origin::Action | Origin::Task(_) => {
				self.events.push(Event::Done(origin, text, error));
			},
			Origin::Flush => {
				if let Some(error) = error {
					tracing::warn!(%error, "carly's memory flush failed");
				}
			},
		}
	}

	/// A run began: the job's, else the voice's delegation.
	fn agent_start(&mut self) {
		let Some(child) = &mut self.child else {
			return;
		};
		if child.turn.is_some() {
			return;
		}
		let origin = match &child.job {
			Some((_, Job::Prompt(_, origin))) => *origin,
			_ => Origin::Voice,
		};
		self.turn += 1;
		child.turn = Some(Turn { origin: Some(origin), ..Turn::default() });
		if origin.shown() {
			self.events.push(Event::Started(origin));
		}
	}

	/// Streams a text delta into its message.
	fn message_update(&mut self, frame: &Value) {
		let Some(turn) = self.child.as_mut().and_then(|c| c.turn.as_mut()) else {
			return;
		};
		let event = frame.get("assistantMessageEvent");
		if event.and_then(|e| e.get("type")).and_then(Value::as_str) != Some("text_delta") {
			return;
		}
		let id = str_of(frame, "messageId");
		let delta = event
			.and_then(|e| e.get("delta"))
			.and_then(Value::as_str)
			.unwrap_or_default();
		turn.message(&id).push_str(delta);
		turn.dirty = true;
	}

	/// An assistant message ended: its final text, and its error.
	fn message_end(&mut self, frame: &Value) {
		let Some(turn) = self.child.as_mut().and_then(|c| c.turn.as_mut()) else {
			return;
		};
		let Some(message) = frame
			.get("message")
			.filter(|m| m.get("role").and_then(Value::as_str) == Some("assistant"))
		else {
			return;
		};
		let text = visible_text(message);
		let id = str_of(frame, "messageId");
		*turn.message(&id) = text;
		turn.error = (message.get("stopReason").and_then(Value::as_str) == Some("error"))
			.then(|| str_of(message, "errorMessage"));
		turn.dirty = true;
	}

	/// A tool call of the shown turn starts or ends.
	fn tool_event(&mut self, kind: &str, frame: &Value) {
		let Some(turn) = self.child.as_ref().and_then(|c| c.turn.as_ref()) else {
			return;
		};
		if !turn.origin.is_some_and(Origin::shown) {
			return;
		}
		let id = str_of(frame, "toolCallId");
		let name = str_of(frame, "toolName");
		let label = frame
			.get("intent")
			.and_then(Value::as_str)
			.filter(|i| !i.trim().is_empty())
			.map_or_else(|| self.label(&name), str::to_owned);
		let state = if kind == "tool_execution_start" {
			ToolState::Running
		} else if frame
			.get("isError")
			.and_then(Value::as_bool)
			.unwrap_or(false)
		{
			ToolState::Failed
		} else {
			ToolState::Done
		};
		self.events.push(Event::Tool(id, label, state));
	}

	/// A run ended: a voice turn (or one omp started on its own) settles once
	/// the agent yields (a later wake for queued input or a background result
	/// starts a run of its own), even while a fetch or reset waits for its
	/// response; a prompt's waits for its `prompt_result`.
	fn agent_end(&mut self, frame: &Value) {
		let flag = |key: &str| frame.get(key).and_then(Value::as_bool);
		// omps before `yielded` marked only their terminal ends.
		if !flag("yielded").unwrap_or_else(|| flag("isTerminal") != Some(false)) {
			return;
		}
		let Some(child) = &mut self.child else {
			return;
		};
		if matches!(child.job, Some((_, Job::Prompt(..)))) {
			return;
		}
		if let Some(turn) = child.turn.take() {
			let error = turn.error.clone();
			let origin = turn.origin.unwrap_or(Origin::Voice);
			self.settle(origin, Some(turn), error);
		}
	}

	/// A host tool call: memory runs here, the rest goes to the window.
	fn host_call(&mut self, frame: &Value) {
		let id = str_of(frame, "id");
		let name = str_of(frame, "toolName");
		let args = frame.get("arguments").cloned().unwrap_or_else(|| json!({}));
		if let Some(answer) = self.memory_call(&name, &args) {
			self.answer(&id, answer);
		} else {
			let origin = self
				.child
				.as_ref()
				.and_then(|child| {
					child
						.turn
						.as_ref()
						.and_then(|turn| turn.origin)
						.or_else(|| {
							child.job.as_ref().and_then(|(_, job)| match job {
								Job::Prompt(_, origin) => Some(*origin),
								Job::NewSession | Job::Messages(_) => None,
							})
						})
				})
				.unwrap_or(Origin::Voice);
			self.calls.push(id.clone());
			self
				.events
				.push(Event::Call(Call { id, name, args, origin }));
		}
	}

	/// Runs memory tool `name`; `None` for any other tool.
	fn memory_call(&self, name: &str, args: &Value) -> Option<Answer> {
		let ws = &self.workspace;
		let text = |key| args.get(key).and_then(Value::as_str).unwrap_or_default();
		let number = |key, default: usize| {
			args
				.get(key)
				.and_then(Value::as_u64)
				.map_or(default, |n| n as usize)
		};
		Some(match name {
			"memory_search" => match ws.search(text("query"), number("limit", 20)) {
				Ok(hits) if hits.is_empty() => Answer::ok("No matches."),
				Ok(hits) => Answer::ok(
					hits
						.iter()
						.fold(String::new(), |mut out, h| {
							let _ = writeln!(out, "{}:{}: {}", h.path, h.line, h.text);
							out
						})
						.trim_end()
						.to_owned(),
				),
				Err(e) => Answer::err(format!("cannot search memory: {e}")),
			},
			"memory_get" => match ws.read(text("path"), number("from", 1), number("lines", 200)) {
				Ok(text) => Answer::ok(text),
				Err(e) => Answer::err(e),
			},
			"memory_write" => {
				let Some(target) = memory::Target::named(text("file")) else {
					return Some(Answer::err(
						"file must be daily, MEMORY.md, USER.md, SOUL.md or HEARTBEAT.md",
					));
				};
				let mode = if text("mode") == "replace" {
					memory::Mode::Replace
				} else {
					memory::Mode::Append
				};
				if text("text").trim().is_empty() && mode == memory::Mode::Append {
					return Some(Answer::err("text is empty"));
				}
				match ws
					.ensure()
					.and_then(|()| ws.write(target, text("text"), mode, &Zoned::now()))
				{
					Ok(file) => Answer::ok(format!("Saved to {file}.")),
					Err(e) => Answer::err(format!("cannot write memory: {e}")),
				}
			},
			_ => return None,
		})
	}

	/// Answers what an extension asks the user: Carly has no one to ask.
	fn ui_request(&self, frame: &Value) {
		let method = frame
			.get("method")
			.and_then(Value::as_str)
			.unwrap_or_default();
		if !matches!(method, "select" | "confirm" | "input" | "editor" | "ask") {
			return;
		}
		if let Some(child) = &self.child {
			let id = str_of(frame, "id");
			child
				.process
				.send(&json!({ "type": "extension_ui_response", "id": id, "cancelled": true }));
		}
	}

	/// Retires the child, failing its work in flight with `why` (a task past
	/// its deadline, a turn omp did not stop or stopped answering), so late
	/// frames cannot settle it again.
	fn retire(&mut self, why: &str) {
		let Some(child) = self.child.take() else {
			return;
		};
		tracing::debug!(reason = why, "retiring carly's omp");
		child.process.send(&json!({ "type": "abort" }));
		for id in std::mem::take(&mut self.calls) {
			self
				.events
				.retain(|event| !matches!(event, Event::Call(call) if call.id == id));
			self.events.push(Event::Cancel(id));
		}
		self.voice_resume = None;
		self.refresh = false;
		if matches!(child.job, Some((_, Job::Messages(_)))) {
			self.events.push(Event::History(Err(why.to_owned())));
		}
		if let Some((_, Job::Prompt(_, origin))) = child.job {
			self.settle(origin, child.turn, Some(why.to_owned()));
		} else if let Some(turn) = child.turn {
			let origin = turn.origin.unwrap_or(Origin::Voice);
			self.settle(origin, Some(turn), Some(why.to_owned()));
		}
		self.voice_ended(Some(why.to_owned()));
		if self.dictation.take().is_some() {
			self
				.events
				.push(Event::Dictation(Dictation::Ended(String::new(), Some(why.to_owned()))));
		}
		// Dropping the process closes stdin and kills a child that ignores abort.
		// Unlike a process crash, a deadline never discards waiting jobs.
	}

	/// The child ended: whatever was in flight fails with `why`.
	fn ended(&mut self, why: String) {
		let Some(child) = self.child.take() else {
			return;
		};
		tracing::debug!(reason = %why, "carly's omp ended");
		for id in std::mem::take(&mut self.calls) {
			self
				.events
				.retain(|event| !matches!(event, Event::Call(call) if call.id == id));
			self.events.push(Event::Cancel(id));
		}
		self.voice_resume = None;
		self.refresh = false;
		let mut said = matches!(child.job, Some((_, Job::Messages(_))));
		if said {
			self.events.push(Event::History(Err(why.clone())));
		}
		if let Some((_, Job::Prompt(_, origin))) = child.job {
			self.settle(origin, child.turn, Some(why.clone()));
			said |= origin.shown();
		} else if let Some(turn) = child.turn {
			let origin = turn.origin.unwrap_or(Origin::Voice);
			self.settle(origin, Some(turn), Some(why.clone()));
			said |= origin.shown();
		}
		said |= self.voice_ended(Some(why.clone()));
		if self.dictation.take().is_some() {
			self
				.events
				.push(Event::Dictation(Dictation::Ended(String::new(), Some(why.clone()))));
			said = true;
		}
		if !self.queue.is_empty() {
			let jobs = std::mem::take(&mut self.queue);
			if !self.discard(jobs, &why) && !said {
				self.events.push(Event::Failed(why));
			}
		}
	}

	/// The host tool's label for `name` (memory tools have their own).
	fn label(&self, name: &str) -> String {
		self
			.config
			.tools
			.iter()
			.find(|t| t.name == name)
			.map(|t| t.label.clone())
			.or_else(|| memory_tool_label(name))
			.map_or_else(|| name.to_owned(), Cow::into_owned)
	}

	/// The conversation's day.
	fn load_day(&self) -> Day {
		fs::read(self.config.state.join("day.json"))
			.ok()
			.and_then(|bytes| serde_json::from_slice(&bytes).ok())
			.unwrap_or_default()
	}

	/// Records the conversation's day.
	fn save_day(&self, day: Day) {
		let file = self.config.state.join("day.json");
		let saved = fs::create_dir_all(&self.config.state)
			.and_then(|()| serde_json::to_vec(&day).map_err(std::io::Error::other))
			.and_then(|json| fs::write(&file, json));
		if let Err(e) = saved {
			tracing::warn!(error = %e, "cannot record carly's conversation day");
		}
	}
}

impl Drop for Agent {
	fn drop(&mut self) {
		self.stop();
	}
}

/// The display label for one of Carly's memory tools.
pub fn memory_tool_label(name: &str) -> Option<Cow<'static, str>> {
	Some(match name {
		"memory_search" => stencil_i18n::tr!("tools.search"),
		"memory_get" => stencil_i18n::tr!("tools.read"),
		"memory_write" => stencil_i18n::tr!("tools.remember"),
		_ => return None,
	})
}

/// Carly's own tools: the memory.
pub fn memory_tools() -> &'static [Tool] {
	static TOOLS: std::sync::LazyLock<Vec<Tool>> = std::sync::LazyLock::new(|| {
		vec![
			Tool {
				name:        Cow::Borrowed("memory_search"),
				label:       Cow::Borrowed("Search memory"),
				description: String::from(
					"Search Carly's memory (MEMORY.md, USER.md, SOUL.md, HEARTBEAT.md and the daily \
					 notes, newest first) for lines holding every word of the query, any case.",
				),
				parameters:  json!({
					"type": "object",
					"properties": {
						"query": { "type": "string", "description": "Words to find." },
						"limit": { "type": "integer", "description": "Most lines (default 20, at most 40)." }
					},
					"required": ["query"]
				}),
			},
			Tool {
				name:        Cow::Borrowed("memory_get"),
				label:       Cow::Borrowed("Read memory"),
				description: String::from(
					"Read a file of Carly's workspace by its relative path (MEMORY.md, \
					 memory/2026-10-03.md), with line numbers.",
				),
				parameters:  json!({
					"type": "object",
					"properties": {
						"path": { "type": "string", "description": "Relative path inside the workspace." },
						"from": { "type": "integer", "description": "First line, 1-based (default 1)." },
						"lines": { "type": "integer", "description": "How many lines (default 200)." }
					},
					"required": ["path"]
				}),
			},
			Tool {
				name:        Cow::Borrowed("memory_write"),
				label:       Cow::Borrowed("Remember"),
				description: String::from(
					"Save to Carly's memory. file: daily (today's notes; appends a timed bullet), \
					 MEMORY.md (durable facts and decisions), USER.md (the user's preferences), \
					 SOUL.md (who Carly is) or HEARTBEAT.md (the heartbeat checklist). mode: append \
					 (default) or replace (the whole file: read it first and write it back edited).",
				),
				parameters:  json!({
					"type": "object",
					"properties": {
						"file": { "type": "string", "enum": ["daily", "MEMORY.md", "USER.md", "SOUL.md", "HEARTBEAT.md"] },
						"text": { "type": "string", "description": "What to write (Markdown)." },
						"mode": { "type": "string", "enum": ["append", "replace"] }
					},
					"required": ["file", "text"]
				}),
			},
		]
	});
	&TOOLS
}

/// A tool as `set_host_tools` defines it: always in the model's schema.
fn definition(tool: &Tool) -> Value {
	json!({
		"name": tool.name,
		"label": tool.label,
		"description": tool.description,
		"parameters": tool.parameters,
		"loadMode": "essential",
	})
}

/// Writes `text` to `file` readable by its owner alone (it holds memory).
fn write_private(file: &Path, text: &str) -> std::io::Result<()> {
	use std::io::Write as _;
	stencil_os::fs::private_files()
		.write(true)
		.create(true)
		.truncate(true)
		.open(file)?
		.write_all(text.as_bytes())
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
	use std::{process::Command, sync::Arc, thread};

	use super::*;

	/// A stand-in for `omp --mode rpc`: logs its arguments and every line it
	/// reads to `$CARLY_FAKE_LOG`, accepts commands with an id, and answers
	/// prompts by what they say: `use-tool` streams tool events and calls
	/// `read_block`, `remember` calls `memory_write`, `crash` dies saying why,
	/// `alert-me` reports a failure, `heartbeat` is all clear, `local-only` is
	/// handled without the agent (no `prompt_result`, as omp's slash commands
	/// are), and anything else gets `Hello there` in two parts. `get_messages`
	/// answers with the conversation of those plain prompts so far.
	pub const FAKE_OMP: &str = r#"
log="$CARLY_FAKE_LOG"
echo "args: $*" >> "$log"
previous=
for arg in "$@"; do
	if [ "$previous" = "--system-prompt" ]; then
		echo "bootstrap-begin" >> "$log"
		cat "$arg" >> "$log"
		echo "bootstrap-end" >> "$log"
	fi
	previous="$arg"
done
echo '{"type":"ready"}'
messages=
reply() {
	echo '{"type":"agent_start"}'
	echo "{\"type\":\"message_update\",\"messageId\":\"m-$1\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"$2\"}}"
	echo "{\"type\":\"message_end\",\"messageId\":\"m-$1\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"$2$3\"}],\"stopReason\":\"stop\"}}"
	echo '{"type":"agent_end"}'
	echo "{\"type\":\"prompt_result\",\"id\":\"$1\",\"status\":\"completed\",\"agentInvoked\":true,\"sessionSettled\":true}"
}
call() {
	echo "{\"type\":\"host_tool_call\",\"id\":\"h-$1\",\"toolCallId\":\"t-$1\",\"toolName\":\"$1\",\"arguments\":$2}"
	while IFS= read -r line; do
		printf '%s\n' "$line" >> "$log"
		case $line in
		*'"type":"host_tool_result"'*) return ;;
		*'"type":"abort"'*) return 1 ;;
		esac
	done
}
while IFS= read -r line; do
	printf '%s\n' "$line" >> "$log"
	id=$(printf '%s' "$line" | sed -n 's/^{"id":"\([^"]*\)".*/\1/p')
	case $line in
	*'"type":"prompt"'*)
		case $line in
		*local-only*)
			echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"prompt\",\"success\":true,\"data\":{\"agentInvoked\":false}}"
			continue ;;
		esac
		echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"prompt\",\"success\":true}"
		case $line in
		*crash*) echo "Error: boom" >&2; exit 1 ;;
		*use-tool*)
			echo '{"type":"agent_start"}'
			echo '{"type":"message_update","messageId":"checking","assistantMessageEvent":{"type":"text_delta","delta":"Checking"}}'
			echo '{"type":"tool_execution_start","toolCallId":"t-read_block","toolName":"read_block"}'
			if call read_block '{"block":"3"}'; then
				echo '{"type":"tool_execution_end","toolCallId":"t-read_block","toolName":"read_block","isError":false}'
				echo '{"type":"message_end","messageId":"checking","message":{"role":"assistant","content":[],"stopReason":"stop"}}'
				reply "$id" "Read"
			else
				echo '{"type":"agent_end"}'
				echo "{\"type\":\"prompt_result\",\"id\":\"$id\",\"status\":\"aborted\"}"
			fi ;;
		*remember*) call memory_write '{"file":"daily","text":"likes tea"}'; reply "$id" "Saved" ;;
		*"[memory flush]"*) call memory_write '{"file":"USER.md","text":"FRESH-PREFERENCE","mode":"replace"}'; reply "$id" "Saved" ;;
		*alert-me*) reply "$id" "Build failed" ;;
		*go-quiet*) ;;
		*heartbeat*) reply "$id" "HEARTBEAT_OK" ;;
		*)
			reply "$id" "Hello" " there"
			message=$(printf '%s' "$line" | sed -E -n 's/.*"message":("([^"\\]|\\.)*").*/\1/p')
			messages="$messages${messages:+,}{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":$message}],\"timestamp\":1791260640378},{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Hello there\"}],\"stopReason\":\"stop\"}" ;;
		esac ;;
	*'"type":"get_messages_page"'*)
		response="{\"id\":\"$id\",\"type\":\"response\",\"command\":\"get_messages_page\""
		if [ -f "$log.large-history" ]; then
			case $line in
			*'"cursor":"after-question"'*)
				if [ -f "$log.history-error" ]; then
					printf '%s\n' "$response,\"success\":false,\"error\":\"RPC response exceeded the transport limit\"}"
				else
					printf '%s,"success":true,"data":{"messages":[{"role":"assistant","content":[{"type":"text","text":"Answer %0600000d"}]},{"role":"user","content":"Next question"},{"role":"assistant","content":[{"type":"text","text":"Next answer"}]}]}}\n' "$response" 0
				fi ;;
			*) printf '%s,"success":true,"data":{"messages":[{"role":"user","content":"Question %0600000d"}],"nextCursor":"after-question"}}\n' "$response" 0 ;;
			esac
		else
			printf '%s\n' "$response,\"success\":true,\"data\":{\"messages\":[$messages]}}"
		fi ;;
	*'"type":"new_session"'*)
		cancelled=false
		if [ -f "$log.cancel-reset" ]; then cancelled=true; fi
		echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"new_session\",\"success\":true,\"data\":{\"cancelled\":$cancelled}}" ;;
	*'"type":"dictation_start"'*)
		capture=$id
		if [ -f "$log.stt-off" ]; then
			echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"dictation_start\",\"success\":false,\"error\":\"Speech-to-text is disabled\"}"
		else
			echo "{\"type\":\"dictation_state\",\"captureId\":\"$id\",\"state\":\"recording\"}"
			echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"dictation_start\",\"success\":true}"
			echo "{\"type\":\"dictation_transcript\",\"captureId\":\"$id\",\"text\":\"open the\"}"
		fi ;;
	*'"type":"dictation_stop"'*)
		echo "{\"type\":\"dictation_state\",\"captureId\":\"$capture\",\"state\":\"transcribing\"}"
		echo "{\"type\":\"dictation_end\",\"captureId\":\"$capture\",\"text\":\"open the logs\"}"
		echo '{"type":"response","command":"dictation_stop","success":true,"data":{"text":"open the logs"}}' ;;
	*'"type":"live_start"'*)
		cut_short="{\"id\":\"$id\",\"type\":\"response\",\"command\":\"live_start\",\"success\":false,\"error\":\"Native live WebRTC peer was closed while starting\"}"
		case $line in
		*slow-voice*)
			# Still connecting when a stop comes.
			starting=$cut_short ;;
		*broken-voice*)
			echo '{"type":"live_end","error":"No microphone"}'
			echo "$cut_short" ;;
		*)
			echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"live_start\",\"success\":true}"
			case $line in
			*hold-voice*)
				echo '{"type":"agent_start"}'
				call read_block '{"block":"3"}'
				echo '{"type":"agent_end","isTerminal":true}' ;;
			esac ;;
		esac ;;
	*'"type":"live_connect"'*)
		case $line in
		*slow-voice*)
			starting="{\"id\":\"$id\",\"type\":\"response\",\"command\":\"live_connect\",\"success\":false,\"error\":\"Live session stopped while connecting\"}" ;;
		*refused-voice*)
			echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"live_connect\",\"success\":false,\"error\":\"No voice access\"}" ;;
		*no-answer*)
			echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"live_connect\",\"success\":true,\"data\":{}}" ;;
		*crossing-voice*)
			# Answered as the stop comes.
			crossing="{\"id\":\"$id\",\"type\":\"response\",\"command\":\"live_connect\",\"success\":true,\"data\":{\"sdpAnswer\":\"v=0 answer\"}}" ;;
		*blank-answer*)
			echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"live_connect\",\"success\":true,\"data\":{\"sdpAnswer\":\" \"}}" ;;
		*)
			echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"live_connect\",\"success\":true,\"data\":{\"sdpAnswer\":\"v=0 answer\"}}"
			echo '{"type":"live_phase","phase":"listening"}'
			echo '{"type":"live_transcript","role":"user","turn":1,"text":"what is running","final":true}'
			echo '{"type":"live_transcript","role":"assistant","turn":2,"text":"Two builds","final":false}' ;;
		esac ;;
	*'"type":"live_stop"'*)
		if [ -n "$crossing" ]; then
			echo "$crossing"
			crossing=
		fi
		if [ -n "$starting" ]; then
			echo '{"type":"live_end","error":"Codex live sideband is not connected"}'
			echo "$starting"
			starting=
		else
			echo '{"type":"live_end"}'
		fi
		echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"live_stop\",\"success\":true}" ;;
	esac
done
"#;

	/// Carly on the fake omp, in a temporary home.
	struct Fake {
		/// Holds the workspace, state and script.
		dir:   tempfile::TempDir,
		/// The fake's log.
		log:   PathBuf,
		/// Carly.
		carly: Agent,
	}

	impl Fake {
		fn new() -> Self {
			let dir = tempfile::tempdir().expect("a temporary directory");
			let script = dir.path().join("omp.sh");
			let log = dir.path().join("omp.log");
			fs::write(&script, FAKE_OMP).unwrap();
			let carly = Self::carly(dir.path(), &script, &log);
			Self { dir, log, carly }
		}

		fn carly(root: &Path, script: &Path, log: &Path) -> Agent {
			let (script, log) = (script.to_owned(), log.to_owned());
			let launcher: Launcher = Arc::new(move || {
				let mut command = Command::new("/bin/sh");
				command.arg(&script).env("CARLY_FAKE_LOG", &log);
				Ok(command)
			});
			let mut carly = Agent::new(Config {
				launcher,
				model: String::from("@smol"),
				workspace: root.join("workspace"),
				state: root.join("state").join("main"),
				host: prompt::Host {
					name:  String::from("Tern"),
					guide: String::from("Blocks in tabs."),
				},
				tools: vec![Tool {
					name:        Cow::Borrowed("read_block"),
					label:       Cow::Borrowed("Read block"),
					description: String::from("Reads a block."),
					parameters:  json!({ "type": "object", "properties": {} }),
				}],
				idle: IDLE,
			});
			carly.set_wake(Wake::Noop);
			carly
		}

		/// Makes omp unstartable (a file stands where its sessions directory
		/// goes) and returns the reason a start then gives. The rest of the
		/// state, such as the conversation's day, stays readable.
		fn unstartable(&self) -> String {
			let state = &self.carly.config.state;
			let sessions = state.join("sessions");
			fs::create_dir_all(state).expect("create the state directory");
			if sessions.is_dir() {
				fs::remove_dir_all(&sessions).expect("remove the sessions directory");
			}
			fs::write(&sessions, "").expect("block the sessions directory");
			let error = fs::create_dir_all(&sessions).unwrap_err();
			format!("cannot prepare Carly's state: {error}")
		}

		/// A fresh Carly over the same home (a relaunch).
		fn relaunch(&mut self) {
			self.carly.stop();
			let script = self.dir.path().join("omp.sh");
			self.carly = Self::carly(self.dir.path(), &script, &self.log);
		}

		/// Polls until `done` holds for Carly and the events so far.
		fn until(&mut self, done: impl Fn(&Agent, &[Event]) -> bool) -> Vec<Event> {
			let deadline = Instant::now() + Duration::from_secs(10);
			let mut all = Vec::new();
			loop {
				all.extend(self.carly.poll(Instant::now()));
				if done(&self.carly, &all) {
					return all;
				}
				assert!(Instant::now() < deadline, "timed out with {all:?}");
				thread::sleep(Duration::from_millis(10));
			}
		}

		/// Polls until a shown turn settles.
		fn settled(&mut self) -> Vec<Event> {
			self.until(|_, events| events.iter().any(|e| matches!(e, Event::Done(..))))
		}

		fn large_history(&mut self) {
			fs::write(self.log.with_added_extension("large-history"), "").unwrap();
			self
				.carly
				.save_day(Day { day: Some(Zoned::now().date()), turns: 2 });
			self.carly.history();
		}

		fn log(&self) -> String {
			fs::read_to_string(&self.log).unwrap_or_default()
		}

		/// Writes the heartbeat's checklist (`HEARTBEAT.md`).
		fn checklist(&self, text: &str) {
			let workspace = self.carly.workspace();
			workspace.ensure().unwrap();
			fs::write(workspace.root().join(memory::HEARTBEAT), text).unwrap();
		}
	}

	#[test]
	fn a_question_streams_its_reply_and_settles_as_a_turn() {
		let mut fake = Fake::new();
		fake.carly.set_model("@Carly");
		fake.carly.ask("hi", Vec::new(), "Focused: block 3");
		let events = fake.settled();
		assert_eq!(events.first(), Some(&Event::Started(Origin::User)));
		assert_eq!(
			events.last(),
			Some(&Event::Done(Origin::User, String::from("Hello there"), None))
		);
		assert!(!fake.carly.busy());
		let log = fake.log();
		assert!(log.contains("--model @Carly"), "{log}");
		assert!(!log.contains("--model @smol"), "{log}");
		assert!(!log.contains("--continue"), "a first conversation starts fresh: {log}");
		assert!(log.contains(r#""name":"read_block","label":"Read block""#), "{log}");
		assert!(log.contains(r#""properties":{}},"loadMode":"essential"}"#), "{log}");
		assert!(log.contains(r#""name":"memory_write""#), "{log}");
		assert!(log.contains(r"<context>\nFocused: block 3\n</context>\n\nhi"), "{log}");
		assert_eq!(fake.carly.load_day().turns, 1);
	}

	#[test]
	fn attachments_ride_the_prompt_with_images_in_omps_images() {
		let mut fake = Fake::new();
		let image = Image {
			mime: String::from(stencil_filetype::mime::IMAGE_PNG),
			data: String::from("iVBO"),
		};
		fake.carly.ask(
			"what is #2?",
			vec![(1, Attachment::Text(String::from("pasted"))), (2, Attachment::Image(image))],
			"",
		);
		fake.settled();
		let log = fake.log();
		assert!(
			log.contains(r#""images":[{"type":"image","data":"iVBO","mimeType":"image/png"}]"#),
			"{log}"
		);
	}

	#[test]
	fn host_tools_reach_the_window_and_memory_stays_inside() {
		let mut fake = Fake::new();
		fake.carly.ask("use-tool", Vec::new(), "");
		let events = fake.until(|_, events| events.iter().any(|e| matches!(e, Event::Call(_))));
		let call = events.iter().find_map(|e| match e {
			Event::Call(call) => Some(call.clone()),
			_ => None,
		});
		assert_eq!(
			call,
			Some(Call {
				id:     String::from("h-read_block"),
				name:   String::from("read_block"),
				args:   json!({ "block": "3" }),
				origin: Origin::User,
			})
		);
		let shot = Image {
			mime: String::from(stencil_filetype::mime::IMAGE_PNG),
			data: String::from("iVBO"),
		};
		fake
			.carly
			.answer("h-read_block", Answer::ok("Read block 3").with_image(shot));
		let events = fake.settled();
		assert_eq!(events.last(), Some(&Event::Done(Origin::User, String::from("Read"), None)));
		let log = fake.log();
		let answered = r#""result":{"content":[{"type":"text","text":"Read block 3"},{"type":"image","data":"iVBO","mimeType":"image/png"}],"details":{}},"isError":false"#;
		assert!(log.contains(answered), "{log}");

		fake.carly.ask("remember", Vec::new(), "");
		let events = fake.settled();
		assert!(!events.iter().any(|e| matches!(e, Event::Call(_))), "{events:?}");
		let notes = fs::read_to_string(fake.carly.workspace().daily(Zoned::now().date())).unwrap();
		assert!(notes.contains(" likes tea\n"), "{notes}");
		assert!(fake.log().contains("Saved to memory/"));
	}

	#[test]
	fn a_stalled_heartbeat_read_does_not_block_the_caller() {
		use std::{
			io::Write as _,
			os::{fd::AsRawFd, unix::fs::symlink},
		};

		use stencil_thread::Builder;

		let mut fake = Fake::new();
		let workspace = fake.carly.workspace().root();
		fs::create_dir_all(workspace).unwrap();
		// Hold EOF back until the caller has had a chance to dispatch and poll.
		let (reader, mut writer) = std::io::pipe().unwrap();
		symlink(format!("/dev/fd/{}", reader.as_raw_fd()), workspace.join(memory::HEARTBEAT))
			.unwrap();
		let (wake, news) = flume::bounded(1);
		fake.carly.set_wake(Wake::Channel(wake));
		let (returned, result) = flume::bounded(1);
		let caller = Builder::new("test-heartbeat", Qos::User)
			.spawn(move || {
				let accepted = fake.carly.run_task(TaskId(0), "Heartbeat", "", "");
				let events = fake.carly.poll(Instant::now());
				let _ = returned.send((accepted, events));
				fake
			})
			.unwrap();

		let before_eof = result.recv_timeout(Duration::from_secs(2));
		writer.write_all(b"- check the builds\n").unwrap();
		drop(writer);
		let mut fake = caller.join().unwrap();

		assert_eq!(before_eof, Ok((true, Vec::new())), "waiting for HEARTBEAT.md blocked the caller");
		news
			.recv_timeout(Duration::from_secs(2))
			.expect("the checklist read should wake the caller");
		assert_eq!(
			fake.settled().last(),
			Some(&Event::Done(Origin::Task(TaskId(0)), String::from("HEARTBEAT_OK"), None))
		);
	}

	#[test]
	fn host_calls_keep_unattended_and_voice_origins() {
		let mut fake = Fake::new();
		fake.checklist("- use-tool");
		assert!(fake.carly.run_task(TaskId(0), "Heartbeat", "", ""));
		let events = fake.until(|_, events| events.iter().any(|e| matches!(e, Event::Call(_))));
		assert!(events.iter().any(|event| {
			matches!(event, Event::Call(call) if call.origin == Origin::Task(TaskId(0)))
		}));
		fake
			.carly
			.answer("h-read_block", Answer::ok("Read block 3"));
		fake.until(|agent, _| !agent.busy());
		// A voice delegation has no queued prompt job; omp starts it itself.
		fake.carly.frame(json!({"type": "agent_start"}));
		fake
			.carly
			.frame(json!({"type": "host_tool_call", "id": "voice",
			"toolName": "read_block", "arguments": {}}));
		assert!(
			fake
				.carly
				.events
				.iter()
				.any(|event| matches!(event, Event::Call(call) if call.origin == Origin::Voice))
		);
		fake.carly.child.as_mut().unwrap().turn =
			Some(Turn { origin: Some(Origin::Flush), ..Turn::default() });
		fake
			.carly
			.frame(json!({"type": "host_tool_call", "id": "flush",
			"toolName": "read_block", "arguments": {}}));
		assert!(
			fake
				.carly
				.events
				.iter()
				.any(|event| matches!(event, Event::Call(call) if call.origin == Origin::Flush))
		);
	}

	#[test]
	fn a_crash_fails_the_turn_in_omps_words() {
		let mut fake = Fake::new();
		fake.carly.ask("crash", Vec::new(), "");
		let events = fake.settled();
		let failed =
			Event::Done(Origin::User, String::new(), Some(String::from("omp stopped: boom")));
		assert_eq!(events.last(), Some(&failed));
		assert!(!fake.carly.running());
	}

	#[test]
	fn tasks_settle_when_the_child_cannot_start() {
		let mut fake = Fake::new();
		let why = fake.unstartable();
		assert!(fake.carly.run_task(TaskId(3), "Reminder", "hi", ""));
		assert_eq!(fake.carly.poll(Instant::now()), vec![Event::Dropped(
			Origin::Task(TaskId(3)),
			why,
		)]);
		assert!(!fake.carly.busy());
		assert_eq!(fake.carly.load_day().turns, 0);
	}

	#[test]
	fn task_crashes_settle_as_task_errors() {
		let mut fake = Fake::new();
		assert!(fake.carly.run_task(TaskId(5), "Crash", "crash", ""));
		assert_eq!(
			fake.settled().last(),
			Some(&Event::Done(
				Origin::Task(TaskId(5)),
				String::new(),
				Some(String::from("omp stopped: boom")),
			))
		);
		assert!(!fake.carly.running());
		assert!(fake.carly.due().is_none());
	}

	#[test]
	fn tasks_refuse_busy_agents_and_voice_without_queuing_work() {
		let mut fake = Fake::new();
		fake.carly.ask("use-tool", Vec::new(), "");
		assert!(!fake.carly.run_task(TaskId(1), "Reminder", "hi", ""));
		assert!(fake.carly.queue.is_empty());
		fake.until(|_, events| events.iter().any(|event| matches!(event, Event::Call(_))));
		assert!(!fake.carly.run_task(TaskId(1), "Reminder", "hi", ""));
		fake.carly.answer("h-read_block", Answer::ok("Read"));
		fake.settled();

		fake.carly.voice_start("");
		assert!(!fake.carly.run_task(TaskId(1), "Reminder", "hi", ""));
		assert!(fake.carly.queue.is_empty());
	}

	#[test]
	fn tasks_show_started_reply_tool_and_done_with_the_call_origin() {
		let mut fake = Fake::new();
		let origin = Origin::Task(TaskId(4));
		assert!(
			fake
				.carly
				.run_task(TaskId(4), "Release build", "use-tool", "Block 3")
		);
		let mut events =
			fake.until(|_, events| events.iter().any(|event| matches!(event, Event::Call(_))));
		assert_eq!(events.first(), Some(&Event::Started(origin)));
		assert!(events.contains(&Event::Reply(String::from("Checking"))), "{events:?}");
		assert!(events.contains(&Event::Tool(
			String::from("t-read_block"),
			String::from("Read block"),
			ToolState::Running,
		)));
		assert!(
			events
				.iter()
				.any(|event| matches!(event, Event::Call(call) if call.origin == origin))
		);
		fake.carly.answer("h-read_block", Answer::ok("Read"));
		events.extend(fake.settled());
		assert!(events.contains(&Event::Tool(
			String::from("t-read_block"),
			String::from("Read block"),
			ToolState::Done,
		)));
		assert_eq!(events.last(), Some(&Event::Done(origin, String::from("Read"), None)));
		assert_eq!(fake.carly.load_day().turns, 1);
		let log = fake.log();
		assert!(log.contains(r#"[task #4 \"Release build\"]"#), "{log}");
		assert!(log.contains(r"<context>\nBlock 3\n</context>"), "{log}");
	}

	#[test]
	fn quiet_tasks_settle_visibly_but_only_said_tasks_count_for_resume() {
		let mut fake = Fake::new();
		let origin = Origin::Task(TaskId(0));
		fake.checklist("- check the builds");
		assert!(fake.carly.run_task(TaskId(0), "Heartbeat", "", ""));
		let events = fake.settled();
		assert!(events.contains(&Event::Started(origin)));
		assert_eq!(events.last(), Some(&Event::Done(origin, String::from("HEARTBEAT_OK"), None)));
		assert_eq!(fake.carly.load_day().turns, 0);

		assert!(
			fake
				.carly
				.run_task(TaskId(0), "Heartbeat", "\nalert-me", "")
		);
		let events = fake.settled();
		assert_eq!(events.last(), Some(&Event::Done(origin, String::from("Build failed"), None)));
		assert_eq!(fake.carly.load_day().turns, 1);
		fake.relaunch();
		fake.carly.ask("follow up", Vec::new(), "");
		fake.settled();
		assert!(fake.log().contains("--continue"));
	}

	#[test]
	fn empty_and_missing_checklists_skip_the_heartbeat_without_a_prompt() {
		let mut fake = Fake::new();
		let skipped = Event::Skipped(TaskId(0));
		assert!(fake.carly.run_task(TaskId(0), "Heartbeat", "", ""));
		assert_eq!(fake.until(|_, events| events.contains(&skipped)), vec![skipped.clone()]);

		fake.checklist("# Heartbeat\n\n<!-- nothing to check -->\n");
		assert!(fake.carly.run_task(TaskId(0), "Heartbeat", "", ""));
		assert_eq!(fake.until(|_, events| events.contains(&skipped)), vec![skipped]);
		assert!(!fake.carly.busy());
		assert!(!fake.carly.running());
		assert!(!fake.log().contains(r#""type":"prompt""#), "{}", fake.log());
	}

	#[test]
	fn an_unreadable_checklist_fails_the_heartbeat_without_a_prompt() {
		let mut fake = Fake::new();
		fake.checklist("");
		fs::write(fake.carly.workspace().root().join(memory::HEARTBEAT), [0xff]).unwrap();
		assert!(fake.carly.run_task(TaskId(0), "Heartbeat", "", ""));
		let events = fake.until(|_, events| !events.is_empty());
		assert!(matches!(&events[..], [Event::Dropped(Origin::Task(TaskId(0)), _)]));
		assert!(!fake.carly.running());
	}

	#[test]
	fn abort_stops_the_turn_and_preserves_queued_task_jobs() {
		let mut fake = Fake::new();
		fake.carly.ask("use-tool", Vec::new(), "");
		fake.until(|_, events| events.iter().any(|event| matches!(event, Event::Call(_))));
		fake
			.carly
			.queue
			.push_back(Job::Prompt(String::from("queued task").into(), Origin::Task(TaskId(2))));
		fake.carly.ask("discard this question", Vec::new(), "");
		fake.carly.act("discard this action", "");
		fake.carly.abort();
		assert_eq!(
			fake.carly.queue,
			VecDeque::from([Job::Prompt(String::from("queued task").into(), Origin::Task(TaskId(2)))])
		);
		let events = fake.until(|agent, _| !agent.busy());
		// The discarded action and question end at once, newest first and
		// never sent; the stopped turn then ends as its own, with its reply.
		let stopped = String::from("Stopped");
		let ends: Vec<_> = events
			.iter()
			.filter(|e| {
				matches!(e, Event::Done(Origin::User | Origin::Action, ..) | Event::Dropped(..))
			})
			.collect();
		assert_eq!(ends, [
			&Event::Dropped(Origin::Action, stopped.clone()),
			&Event::Dropped(Origin::User, stopped.clone()),
			&Event::Done(Origin::User, String::from("Checking"), Some(stopped)),
		]);
		assert!(events.contains(&Event::Done(
			Origin::Task(TaskId(2)),
			String::from("Hello there"),
			None,
		)));
		let log = fake.log();
		assert!(!log.contains("discard this question"), "{log}");
		assert!(!log.contains("discard this action"), "{log}");
	}

	#[test]
	fn a_failed_start_ends_every_waiting_turn_and_the_voice() {
		let mut fake = Fake::new();
		let why = fake.unstartable();
		fake.carly.ask("hi", Vec::new(), "");
		fake.carly.act("click", "");
		fake.carly.voice_start("");
		assert_eq!(fake.carly.poll(Instant::now()), vec![
			Event::Dropped(Origin::Action, why.clone()),
			Event::Dropped(Origin::User, why.clone()),
			Event::Voice(Voice::Ended(Some(why))),
		]);
		assert!(!fake.carly.busy());
		assert!(!fake.carly.voice());
		assert_eq!(fake.carly.load_day().turns, 0);
	}

	#[test]
	fn a_voice_stopped_while_starting_ends_without_a_failure() {
		let mut fake = Fake::new();
		fake.carly.voice_start("slow-voice");
		fake.carly.voice_stop();
		let events = fake.until(|agent, _| {
			!agent.voice() && agent.child.as_ref().is_some_and(|c| c.live.is_none())
		});
		assert!(
			!events
				.iter()
				.any(|e| matches!(e, Event::Voice(Voice::Ended(Some(_))))),
			"{events:?}"
		);
	}

	#[test]
	fn a_voice_failing_while_starting_reports_why_not_that_it_was_cut_short() {
		let mut fake = Fake::new();
		fake.carly.voice_start("broken-voice");
		let events = fake.until(|agent, _| agent.child.as_ref().is_some_and(|c| c.live.is_none()));
		let ended: Vec<&Event> = events
			.iter()
			.filter(|e| matches!(e, Event::Voice(Voice::Ended(_))))
			.collect();
		assert_eq!(ended, [&Event::Voice(Voice::Ended(Some(String::from("No microphone"))))]);
	}

	#[test]
	fn each_voice_start_carries_the_users_current_preferences() {
		let mut fake = Fake::new();
		fake.carly.workspace.ensure().unwrap();
		let file = fake.carly.workspace.root().join(memory::USER);
		for preference in ["Call me Captain", "Answer in Turkish"] {
			fs::write(&file, preference).unwrap();
			fake.carly.voice_start("");
			fake.until(|agent, _| agent.child.as_ref().is_some_and(|c| c.live.is_none()));
			fake.carly.voice_stop();
			fake.until(|agent, _| !agent.voice());
		}
		let log = fake.log();
		let starts: Vec<&str> = log
			.lines()
			.filter(|line| line.contains(r#""type":"live_start""#))
			.collect();
		let [first, second] = starts[..] else {
			panic!("two starts: {starts:?}")
		};
		assert!(first.contains("Call me Captain"), "{first}");
		assert!(second.contains("Answer in Turkish") && !second.contains("Captain"), "{second}");
	}

	#[test]
	fn a_child_replaced_under_the_voice_restarts_it_without_ending_it() {
		let mut fake = Fake::new();
		fake.carly.voice_start("");
		fake.until(|agent, _| agent.child.as_ref().is_some_and(|c| c.live.is_none()));
		fake.carly.set_model("@other");
		let events = fake.until(|agent, _| {
			agent
				.child
				.as_ref()
				.is_some_and(|c| c.model == "@other" && c.live.is_none())
		});
		assert!(fake.carly.voice());
		assert!(
			!events
				.iter()
				.any(|e| matches!(e, Event::Voice(Voice::Ended(_)))),
			"the window must keep showing the voice: {events:?}"
		);
		assert_eq!(fake.log().matches(r#""type":"live_start""#).count(), 2);
	}

	/// The voice events of `events`.
	fn voices(events: &[Event]) -> Vec<&Voice> {
		events
			.iter()
			.filter_map(|event| match event {
				Event::Voice(voice) => Some(voice),
				_ => None,
			})
			.collect()
	}

	/// The fake's answer to `call`.
	fn answer(call: &str) -> Voice {
		Voice::Answer { call: call.to_owned(), sdp: String::from("v=0 answer") }
	}

	/// The orderly end of `call`.
	fn ended(call: &str) -> Voice {
		Voice::CallEnded { call: call.to_owned(), error: None }
	}

	/// Whether the call's last scripted frame arrived.
	fn talking(_: &Agent, events: &[Event]) -> bool {
		events
			.iter()
			.any(|event| matches!(event, Event::Voice(Voice::Said(..))))
	}

	impl Fake {
		/// Asks a question and waits for it to settle, so the log holds every
		/// frame sent before it; its log and what was heard meanwhile.
		fn asked(&mut self) -> (String, Vec<Event>) {
			self.carly.ask("hi", Vec::new(), "");
			let events = self.settled();
			(self.log(), events)
		}
	}

	#[test]
	fn a_windows_call_is_answered_heard_and_stopped() {
		let mut fake = Fake::new();
		let offer = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n";
		fake
			.carly
			.voice_connect(String::from("c-1"), offer, " marin ");
		assert!(fake.carly.voice());
		let events = fake.until(talking);
		assert_eq!(voices(&events), [
			&answer("c-1"),
			&Voice::Phase(String::from("listening")),
			&Voice::Heard(String::from("what is running"), true),
			&Voice::Said(String::from("Two builds"), false),
		]);
		let log = fake.log();
		let sent: Value = log
			.lines()
			.find(|line| line.contains(r#""type":"live_connect""#))
			.map(|line| serde_json::from_str(line).unwrap())
			.expect("the connect");
		assert_eq!(sent["sdpOffer"], offer);
		assert_eq!(sent["voice"], "marin");
		assert_eq!(sent["instructions"], prompt::live(None));
		assert!(!log.contains(r#""type":"live_stop""#), "{log}");

		fake.carly.voice_stop();
		let events = fake.until(|agent, _| !agent.voice());
		assert_eq!(voices(&events), [&ended("c-1")]);
		let (log, _) = fake.asked();
		assert_eq!(log.matches(r#""type":"live_stop""#).count(), 1, "{log}");
		assert!(!log.contains(r#""type":"live_start""#), "{log}");
	}

	#[test]
	fn a_blank_offer_is_refused_without_omp() {
		for offer in ["", " \r\n\t"] {
			let mut fake = Fake::new();
			fake
				.carly
				.voice_connect(String::from("c-1"), offer, "marin");
			assert!(!fake.carly.voice());
			assert!(!fake.carly.running());
			let events = fake.carly.poll(Instant::now());
			assert!(
				matches!(voices(&events)[..], [Voice::CallEnded { error: Some(_), .. }]),
				"{events:?}"
			);
			let (log, _) = fake.asked();
			assert!(!log.contains(r#""type":"live_"#), "{log}");
		}
	}

	#[test]
	fn a_windows_call_ends_with_the_child_it_ran_on() {
		let changes: [fn(&mut Agent); 3] = [
			|carly| carly.set_model("@other"),
			|carly| {
				let host =
					prompt::Host { name: String::from("Tern"), guide: String::from("Other tabs.") };
				carly.configure(host, Vec::new());
			},
			// Taken by another window whose model differs: the stop is still
			// under way when the child is replaced.
			|carly| {
				carly.voice_stop();
				carly.set_model("@other");
			},
		];
		for change in changes {
			let mut fake = Fake::new();
			// A local voice before it leaves nothing to restore.
			fake.carly.voice_name = String::from("local-voice");
			fake
				.carly
				.voice_connect(String::from("c-1"), "v=0 offer", "");
			fake.until(talking);
			change(&mut fake.carly);
			let mut events = fake.until(|agent, _| !agent.voice());
			let (log, rest) = fake.asked();
			events.extend(rest);
			assert_eq!(voices(&events), [&ended("c-1")]);
			assert!(!fake.carly.voice());
			assert_eq!(log.matches("args:").count(), 2, "{log}");
			let stop = log.find(r#""type":"live_stop""#).expect("the stop");
			assert!(stop < log.rfind("args:").unwrap(), "{log}");
			assert!(!log.contains(r#""type":"live_start""#), "{log}");
			assert_eq!(log.matches(r#""type":"live_connect""#).count(), 1, "{log}");
		}
	}

	#[test]
	fn a_reset_during_a_windows_call_ends_it() {
		let mut fake = Fake::new();
		fake.asked();
		fake
			.carly
			.voice_connect(String::from("c-1"), "v=0 offer", "");
		fake.until(talking);
		fake.carly.new_conversation();
		let events = fake.until(|agent, _| agent.conversation() == 1 && !agent.voice());
		assert_eq!(voices(&events), [&ended("c-1")]);
		let (log, _) = fake.asked();
		assert_eq!(log.matches("args:").count(), 2, "{log}");
		assert!(log.contains(r#""type":"live_stop""#), "{log}");
		assert!(!log.contains(r#""type":"live_start""#), "{log}");
	}

	#[test]
	fn a_call_omp_gives_no_answer_for_stops_and_ends_once() {
		for voice in ["no-answer", "blank-answer"] {
			let mut fake = Fake::new();
			fake
				.carly
				.voice_connect(String::from("c-1"), "v=0 offer", voice);
			let mut events = fake.until(|agent, _| !agent.voice());
			let (log, rest) = fake.asked();
			events.extend(rest);
			assert!(
				matches!(voices(&events)[..], [Voice::CallEnded { error: Some(_), .. }]),
				"{events:?}"
			);
			assert_eq!(log.matches(r#""type":"live_stop""#).count(), 1, "{log}");
		}
	}

	#[test]
	fn a_call_after_a_missing_answer_survives_the_old_live_end() {
		let mut fake = Fake::new();
		fake
			.carly
			.voice_connect(String::from("c-1"), "v=0 bad", "no-answer");
		let events = fake.until(|agent, _| !agent.voice());
		assert!(
			matches!(voices(&events)[..], [Voice::CallEnded { error: Some(_), .. }]),
			"{events:?}"
		);
		fake
			.carly
			.voice_connect(String::from("c-2"), "v=0 good", "");
		let events = fake.until(talking);
		assert!(fake.carly.voice());
		assert!(voices(&events).contains(&&answer("c-2")), "{events:?}");
		assert!(
			!voices(&events)
				.iter()
				.any(|v| matches!(v, Voice::CallEnded { .. })),
			"{events:?}"
		);
	}

	#[test]
	fn a_refused_call_ends_with_omps_reason_and_the_next_voice_is_local() {
		let mut fake = Fake::new();
		fake
			.carly
			.voice_connect(String::from("c-1"), "v=0 offer", "refused-voice");
		let events = fake.until(|agent, _| !agent.voice());
		assert_eq!(voices(&events), [&Voice::CallEnded {
			call:  String::from("c-1"),
			error: Some(String::from("No voice access")),
		}]);
		// A local voice after it is restored across a new child again.
		fake.carly.voice_start("");
		fake.until(|agent, _| agent.child.as_ref().is_some_and(|c| c.live.is_none()));
		fake.carly.set_model("@other");
		fake.until(|agent, _| {
			agent
				.child
				.as_ref()
				.is_some_and(|c| c.model == "@other" && c.live.is_none())
		});
		assert!(fake.carly.voice());
	}

	#[test]
	fn a_call_stopped_while_connecting_ends_without_a_failure() {
		let mut fake = Fake::new();
		fake
			.carly
			.voice_connect(String::from("c-1"), "v=0 offer", "slow-voice");
		fake.carly.voice_stop();
		let events = fake.until(|agent, _| {
			!agent.voice() && agent.child.as_ref().is_some_and(|c| c.live.is_none())
		});
		assert_eq!(voices(&events), [&ended("c-1")]);
	}

	#[test]
	fn an_offer_during_a_call_ends_it_and_the_next_one_connects() {
		let mut fake = Fake::new();
		fake
			.carly
			.voice_connect(String::from("c-1"), "v=0 first", "");
		fake.until(talking);
		fake
			.carly
			.voice_connect(String::from("c-2"), "v=0 second", "");
		let events = fake.until(|agent, _| !agent.voice());
		assert!(
			matches!(voices(&events)[..], [Voice::CallEnded { call: refused, error: Some(_) }, Voice::CallEnded { call: first, error: None }]
				if refused == "c-2" && first == "c-1"),
			"{events:?}"
		);
		fake
			.carly
			.voice_connect(String::from("c-3"), "v=0 third", "");
		fake.until(talking);
		let log = fake.log();
		assert!(!log.contains("v=0 second"), "{log}");
		assert!(log.contains("v=0 third"), "{log}");
	}

	#[test]
	fn an_answer_crossing_the_stop_is_not_reported() {
		let mut fake = Fake::new();
		fake
			.carly
			.voice_connect(String::from("c-1"), "v=0 offer", "crossing-voice");
		fake.carly.voice_stop();
		let mut events = fake.until(|agent, _| !agent.voice());
		let (log, rest) = fake.asked();
		events.extend(rest);
		assert_eq!(voices(&events), [&ended("c-1")]);
		assert_eq!(log.matches(r#""type":"live_stop""#).count(), 1, "{log}");
	}

	#[test]
	fn a_failed_call_ends_once_omp_can_take_another() {
		let mut fake = Fake::new();
		fake
			.carly
			.voice_connect(String::from("c-1"), "v=0 offer", "");
		fake.until(talking);
		// omp says it ended while still letting go of it.
		fake
			.carly
			.frame(json!({"type": "live_end", "error": "The connection dropped"}));
		assert!(fake.carly.voice());
		let events = fake.until(|agent, _| !agent.voice());
		assert_eq!(voices(&events), [&Voice::CallEnded {
			call:  String::from("c-1"),
			error: Some(String::from("The connection dropped")),
		}]);
		fake
			.carly
			.voice_connect(String::from("c-2"), "v=0 next", "");
		let events = fake.until(talking);
		assert_eq!(voices(&events)[0], &answer("c-2"));
	}

	#[test]
	fn a_dropped_call_ends_unheard_and_the_next_window_calls() {
		for voice in ["", "crossing-voice", "slow-voice"] {
			let mut fake = Fake::new();
			fake
				.carly
				.voice_connect(String::from("c-1"), "v=0 offer", voice);
			fake.carly.voice_drop();
			// The next window's offer, too early: only it hears of that.
			fake
				.carly
				.voice_connect(String::from("c-2"), "v=0 early", "");
			let events = fake.until(|agent, _| !agent.voice());
			assert!(
				matches!(voices(&events)[..], [Voice::CallEnded { call, error: Some(_) }] if call == "c-2"),
				"{voice}: {events:?}"
			);
			fake
				.carly
				.voice_connect(String::from("c-3"), "v=0 next", "");
			let events = fake.until(talking);
			assert_eq!(voices(&events)[0], &answer("c-3"), "{voice}");
			let log = fake.log();
			assert_eq!(log.matches(r#""type":"live_stop""#).count(), 1, "{log}");
		}
	}

	/// The dictation events of `events`.
	fn dictation(events: &[Event]) -> Vec<&Dictation> {
		events
			.iter()
			.filter_map(|e| match e {
				Event::Dictation(news) => Some(news),
				_ => None,
			})
			.collect()
	}

	#[test]
	fn a_dictation_previews_its_transcript_and_ends_once_with_the_whole() {
		let mut fake = Fake::new();
		fake.carly.dictation_start();
		let mut events = fake.until(|_, events| dictation(events).len() == 2);
		fake.carly.dictation_stop();
		events.extend(fake.until(|_, events| {
			dictation(events)
				.iter()
				.any(|news| matches!(news, Dictation::Ended(..)))
		}));
		assert_eq!(dictation(&events), [
			&Dictation::Phase(String::from("recording")),
			&Dictation::Heard(String::from("open the")),
			&Dictation::Phase(String::from("transcribing")),
			&Dictation::Ended(String::from("open the logs"), None),
		]);
		assert!(!fake.carly.busy(), "dictating asks Carly nothing");
	}

	#[test]
	fn a_refused_dictation_ends_with_omps_reason_and_the_next_one_starts() {
		let mut fake = Fake::new();
		let off = fake.log.with_extension("log.stt-off");
		fs::write(&off, "").unwrap();
		fake.carly.dictation_start();
		let events = fake.until(|_, events| !dictation(events).is_empty());
		assert_eq!(dictation(&events), [&Dictation::Ended(
			String::new(),
			Some(String::from("Speech-to-text is disabled"))
		)]);
		fs::remove_file(&off).unwrap();
		fake.carly.dictation_start();
		let events = fake.until(|_, events| !dictation(events).is_empty());
		assert_eq!(dictation(&events)[0], &Dictation::Phase(String::from("recording")));
	}

	#[test]
	fn a_crash_ends_the_questions_waiting_behind_the_turn() {
		let mut fake = Fake::new();
		fake.carly.ask("crash", Vec::new(), "");
		fake.carly.ask("then this", Vec::new(), "");
		let events = fake.until(|agent, _| !agent.busy());
		let why = String::from("omp stopped: boom");
		let done: Vec<_> = events
			.iter()
			.filter(|e| matches!(e, Event::Done(..) | Event::Dropped(..) | Event::Failed(_)))
			.collect();
		assert_eq!(done, [
			&Event::Done(Origin::User, String::new(), Some(why.clone())),
			&Event::Dropped(Origin::User, why),
		]);
		assert!(!fake.log().contains("then this"));
	}

	#[test]
	fn a_turn_omp_stops_answering_fails_after_the_silence_limit() {
		let mut fake = Fake::new();
		fake.carly.ask("go-quiet", Vec::new(), "");
		let due = fake.carly.due().expect("a silence deadline");
		assert!(due <= Instant::now() + SILENCE, "{due:?}");
		assert!(
			!fake
				.carly
				.poll(Instant::now())
				.iter()
				.any(|e| matches!(e, Event::Done(..)))
		);
		// Each frame (ready, the prompt's acceptance) restarts the silence.
		let mut at = Instant::now();
		let events = loop {
			at += SILENCE;
			let events = fake.carly.poll(at);
			if !events.is_empty() || !fake.carly.busy() {
				break events;
			}
			assert!(at < Instant::now() + SILENCE * 10, "never failed");
			thread::sleep(Duration::from_millis(20));
		};
		assert_eq!(events, [Event::Done(
			Origin::User,
			String::new(),
			Some(String::from("omp stopped answering")),
		)]);
		assert!(!fake.carly.busy());
		assert!(!fake.carly.running());
		// The next question gets a fresh child.
		fake.carly.ask("hi", Vec::new(), "");
		let events = fake.settled();
		assert_eq!(
			events.last(),
			Some(&Event::Done(Origin::User, String::from("Hello there"), None))
		);
	}

	#[test]
	fn a_stop_omp_ignores_retires_the_child_after_the_grace() {
		let mut fake = Fake::new();
		fake.carly.ask("go-quiet", Vec::new(), "");
		fake.carly.abort();
		assert!(fake.carly.busy());
		let due = fake.carly.due().expect("the grace's end");
		assert!(due <= Instant::now() + ABORT_GRACE, "{due:?}");
		assert!(
			!fake
				.carly
				.poll(Instant::now())
				.iter()
				.any(|e| matches!(e, Event::Done(..)))
		);
		assert_eq!(fake.carly.poll(Instant::now() + ABORT_GRACE), vec![Event::Done(
			Origin::User,
			String::new(),
			Some(String::from("Stopped")),
		)]);
		assert!(!fake.carly.busy());
		assert!(!fake.carly.running());
	}

	#[test]
	fn a_run_omp_starts_on_its_own_ends_before_the_next_question_starts() {
		let mut fake = Fake::new();
		fake.carly.ask("hi", Vec::new(), "");
		fake.settled();
		// omp wakes after the prompt's result (`sessionSettled: false`): a run
		// with no prompt of Carly's in flight, shown as the voice's.
		fake.carly.frame(json!({"type": "agent_start"}));
		fake
			.carly
			.frame(json!({"type": "message_update", "messageId": "w",
			"assistantMessageEvent": {"type": "text_delta", "delta": "Noted"}}));
		fake.carly.ask("btw, what changed?", Vec::new(), "");
		// The question waits for that run instead of joining it: joined, the
		// run settled as the question's and the window's turn for it never
		// ended, thinking forever.
		let child = fake.carly.child.as_ref().expect("omp runs");
		assert!(child.job.is_none(), "the question was sent into the run");
		assert!(fake.carly.busy());
		fake
			.carly
			.frame(json!({"type": "agent_end", "isTerminal": true}));
		let asked = |e: &Event| matches!(e, Event::Done(Origin::User, ..));
		let events = fake.until(|_, events| events.iter().any(asked));
		let turns: Vec<&Event> = events
			.iter()
			.filter(|e| matches!(e, Event::Started(_) | Event::Done(..)))
			.collect();
		assert_eq!(turns, [
			&Event::Started(Origin::Voice),
			&Event::Done(Origin::Voice, String::from("Noted"), None),
			&Event::Started(Origin::User),
			&Event::Done(Origin::User, String::from("Hello there"), None),
		]);
		assert!(!fake.carly.busy());
	}

	#[test]
	fn a_run_omp_starts_during_a_fetch_settles_on_its_end() {
		let mut fake = Fake::new();
		fake.carly.ask("hi", Vec::new(), "");
		fake.settled();
		fake.carly.history();
		let job = fake.carly.child.as_ref().and_then(|c| c.job.as_ref());
		assert!(matches!(job, Some((_, Job::Messages(_)))), "the fetch is in flight");
		fake.carly.frame(json!({"type": "agent_start"}));
		fake
			.carly
			.frame(json!({"type": "agent_end", "isTerminal": true}));
		let events = fake.until(|agent, events| {
			!agent.busy() && events.iter().any(|e| matches!(e, Event::History(_)))
		});
		assert!(events.contains(&Event::Done(Origin::Voice, String::new(), None)), "{events:?}");
	}

	#[test]
	fn a_run_without_a_prompt_ends_when_the_agent_yields() {
		let mut fake = Fake::new();
		fake.carly.ask("hi", Vec::new(), "");
		fake.settled();
		fake.carly.frame(json!({"type": "agent_start"}));
		// A retry goes on with the same run.
		fake
			.carly
			.frame(json!({"type": "agent_end", "isTerminal": false, "yielded": false}));
		assert!(fake.carly.busy());
		fake.carly.frame(json!({"type": "agent_start"}));
		// Waiting only for a background result ends it: the result wakes a run
		// of its own.
		fake
			.carly
			.frame(json!({"type": "agent_end", "isTerminal": false, "yielded": true,
			"awaitingAsyncWork": true}));
		assert!(!fake.carly.busy());
		assert_eq!(fake.carly.poll(Instant::now()), vec![
			Event::Started(Origin::Voice),
			Event::Done(Origin::Voice, String::new(), None),
		]);
	}

	#[test]
	fn a_prompt_omp_handles_without_the_agent_settles_on_its_response() {
		let mut fake = Fake::new();
		fake.carly.ask("local-only", Vec::new(), "");
		let events = fake.settled();
		assert_eq!(events.last(), Some(&Event::Done(Origin::User, String::new(), None)));
		assert!(!fake.carly.busy());
	}

	#[test]
	fn task_deadlines_fail_once_cancel_calls_and_preserve_waiting_jobs() {
		let mut fake = Fake::new();
		let origin = Origin::Task(TaskId(1));
		let before = Instant::now();
		assert!(fake.carly.run_task(TaskId(1), "Slow task", "use-tool", ""));
		let after = Instant::now();
		fake.until(|_, events| events.iter().any(|event| matches!(event, Event::Call(_))));
		let child = fake.carly.child.as_ref().unwrap();
		let deadline = child.deadline.unwrap();
		let request = child.job.as_ref().unwrap().0.clone();
		assert_eq!(fake.carly.due(), Some(deadline));
		assert!(deadline >= before + TASK_LIMIT && deadline <= after + TASK_LIMIT);
		fake
			.carly
			.queue
			.push_back(Job::Prompt(String::from("queued task").into(), Origin::Task(TaskId(2))));
		fake.carly.ask("queued question", Vec::new(), "");
		let mut events = fake.carly.poll(deadline);
		assert!(events.contains(&Event::Cancel(String::from("h-read_block"))));
		assert!(events.contains(&Event::Done(
			origin,
			String::from("Checking"),
			Some(String::from("Task took too long")),
		)));
		assert!(fake.carly.calls.is_empty());
		// The original child is gone; even an injected late result cannot settle
		// it twice.
		fake
			.carly
			.frame(json!({"type": "prompt_result", "id": request, "status": "aborted"}));
		events.extend(fake.until(|agent, _| !agent.busy()));
		assert_eq!(
			events
				.iter()
				.filter(|event| matches!(event, Event::Done(o, _, _) if *o == origin))
				.count(),
			1
		);
		assert!(events.contains(&Event::Done(
			Origin::Task(TaskId(2)),
			String::from("Hello there"),
			None,
		)));
		assert!(events.contains(&Event::Done(Origin::User, String::from("Hello there"), None)));
		assert!(fake.carly.child.as_ref().unwrap().deadline.is_none());
	}

	#[test]
	fn an_empty_previous_day_still_changes_the_conversation() {
		let mut fake = Fake::new();
		fake.carly.ask("hi", Vec::new(), "");
		fake.settled();
		let before = fake.carly.conversation();
		fake
			.carly
			.save_day(Day { day: Some(Zoned::now().date().yesterday().unwrap()), turns: 0 });
		fake.carly.ask("good morning", Vec::new(), "");
		fake.settled();
		assert_eq!(fake.carly.conversation(), before + 1);
		assert!(!fake.log().contains("[memory flush]"));
	}

	#[test]
	fn explicit_new_conversation_changes_identity_after_omp_accepts() {
		let mut fake = Fake::new();
		fake.carly.ask("hi", Vec::new(), "");
		fake.settled();
		let before = fake.carly.conversation();
		fake.carly.new_conversation();
		fake.until(|agent, _| !agent.busy());
		assert_eq!(fake.carly.conversation(), before + 1);
	}

	#[test]
	fn a_busy_model_change_preserves_work_and_applies_before_the_next_prompt() {
		let mut fake = Fake::new();
		fake.carly.ask("use-tool", Vec::new(), "");
		fake.until(|_, events| events.iter().any(|event| matches!(event, Event::Call(_))));
		fake.carly.set_model("@next");
		fake.carly.ask("next question", Vec::new(), "");
		assert_eq!(fake.log().matches("args:").count(), 1);
		fake.carly.answer("h-read_block", Answer::ok("Read"));
		let events = fake.until(|agent, _| !agent.busy());
		assert_eq!(
			events
				.iter()
				.filter(|e| matches!(e, Event::Done(_, _, None)))
				.count(),
			2
		);
		let log = fake.log();
		let answer = log.find(r#""type":"host_tool_result""#).unwrap();
		let launch = log.find("--model @next").unwrap();
		let next = log.find("next question").unwrap();
		assert!(answer < launch && launch < next, "{log}");
		assert!(log[launch..].contains("--continue"), "{log}");
	}

	#[test]
	fn a_model_change_waits_for_voice_work_and_restores_the_live_bridge() {
		let mut fake = Fake::new();
		fake.carly.voice_start("hold-voice");
		fake.until(|_, events| events.iter().any(|event| matches!(event, Event::Call(_))));
		fake.carly.set_model("@voice-next");
		assert_eq!(fake.log().matches("args:").count(), 1);
		fake.carly.answer("h-read_block", Answer::ok("Read"));
		fake.until(|agent, events| {
			agent.voice()
				&& events.iter().any(|e| matches!(e, Event::Call(_)))
				&& agent
					.child
					.as_ref()
					.is_some_and(|child| child.model == "@voice-next")
		});
		let log = fake.log();
		let stop = log.find(r#""type":"live_stop""#).unwrap();
		let launch = log.find("--model @voice-next").unwrap();
		let start = log.rfind(r#""type":"live_start""#).unwrap();
		assert!(stop < launch && launch < start, "{log}");
		assert!(log[start..].contains("hold-voice"), "{log}");
		fake.carly.answer("h-read_block", Answer::ok("Read again"));
		fake.until(|agent, _| !agent.busy());
	}

	#[test]
	fn reset_bootstrap_includes_memory_saved_by_the_flush() {
		let mut fake = Fake::new();
		fake.carly.workspace.ensure().unwrap();
		fs::write(fake.carly.workspace.root().join("USER.md"), "OLD-PREFERENCE").unwrap();
		fake.carly.ask("hi", Vec::new(), "");
		fake.settled();
		fake.carly.new_conversation();
		fake.carly.ask("after reset", Vec::new(), "");
		fake.settled();
		let log = fake.log();
		let new = log.find(r#""type":"new_session""#).unwrap();
		let bootstrap = log[new..].find("bootstrap-begin").unwrap() + new;
		let ask = log.find("after reset").unwrap();
		assert!(new < bootstrap && bootstrap < ask, "{log}");
		assert!(log[bootstrap..ask].contains("FRESH-PREFERENCE"), "{log}");
		assert!(!log[bootstrap..ask].contains("OLD-PREFERENCE"), "{log}");
		assert_eq!(fake.carly.conversation(), 1);
	}

	#[test]
	fn reset_settles_unpolled_calls_without_answering_known_calls_twice() {
		for already_answered in [false, true] {
			let mut fake = Fake::new();
			fake.carly.ask("use-tool", Vec::new(), "");
			// Read actual child frames into the engine without draining its event
			// queue.
			let deadline = Instant::now() + Duration::from_secs(10);
			while fake.carly.calls.is_empty() {
				let frames = fake.carly.child.as_ref().unwrap().process.take().frames;
				for frame in frames {
					fake.carly.frame(frame);
				}
				assert!(Instant::now() < deadline);
				thread::sleep(Duration::from_millis(10));
			}
			if already_answered {
				fake
					.carly
					.answer("h-read_block", Answer::err("Conversation reset"));
			}
			fake.carly.new_conversation();
			let events = fake.until(|agent, _| !agent.busy());
			assert_eq!(fake.log().matches(r#""id":"h-read_block""#).count(), 1);
			assert!(!events.iter().any(|e| matches!(e, Event::Call(_))), "{events:?}");
			if !already_answered {
				assert!(events.contains(&Event::Cancel(String::from("h-read_block"))));
			}
			assert_eq!(fake.carly.conversation(), 1);
		}
	}

	#[test]
	fn a_cancelled_reset_keeps_the_conversation_and_child() {
		let mut fake = Fake::new();
		fake.carly.ask("hi", Vec::new(), "");
		fake.settled();
		let day = fake.carly.load_day();
		fs::write(fake.log.with_extension("log.cancel-reset"), "").unwrap();
		fake.carly.new_conversation();
		fake.until(|agent, _| !agent.busy());
		assert_eq!(fake.carly.conversation(), 0);
		assert_eq!(fake.carly.load_day(), day);
		assert_eq!(fake.log().matches("args:").count(), 1);
	}

	#[test]
	fn a_new_day_flushes_memory_then_starts_a_new_conversation() {
		let mut fake = Fake::new();
		fake.carly.ask("hi", Vec::new(), "");
		fake.settled();
		fake.relaunch();
		fake.carly.ask("again", Vec::new(), "");
		fake.settled();
		assert_eq!(fake.log().matches("--continue").count(), 1, "today's conversation resumes");

		assert_eq!(fake.carly.conversation(), 0);
		let yesterday = Zoned::now().date().yesterday().unwrap();
		fake.carly.save_day(Day { day: Some(yesterday), turns: 2 });
		fake.relaunch();
		fake.carly.ask("good morning", Vec::new(), "");
		fake.settled();
		let log = fake.log();
		let flush = log.rfind("[memory flush]").expect("a flush");
		let new = log.rfind(r#""type":"new_session""#).expect("a new session");
		let ask = log.rfind("good morning").expect("the question");
		assert!(flush < new && new < ask, "{log}");
		let bootstrap = log[new..].find("bootstrap-begin").unwrap() + new;
		assert!(bootstrap < ask, "{log}");
		assert!(log[bootstrap..ask].contains("FRESH-PREFERENCE"), "{log}");
		assert_eq!(fake.carly.load_day(), Day { day: Some(Zoned::now().date()), turns: 1 });
		assert_eq!(fake.carly.conversation(), 1);
	}

	/// The exchange the fake keeps for plain question `text` behind
	/// `context`.
	fn hello(context: &str, text: &str) -> history::Exchange {
		history::Exchange {
			asked: prompt::parse(&prompt::request(context, text)),
			steps: Vec::new(),
			reply: String::from("Hello there"),
			error: None,
			at:    Some(jiff::Timestamp::from_millisecond(1_791_260_640_378).unwrap()),
		}
	}

	/// Whether `events` hold a history.
	fn has_history(_: &Agent, events: &[Event]) -> bool {
		events.iter().any(|e| matches!(e, Event::History(_)))
	}

	#[test]
	fn history_without_a_conversation_today_answers_without_omp() {
		let mut fake = Fake::new();
		fake.carly.history();
		assert_eq!(fake.carly.poll(Instant::now()), [Event::History(Ok(Vec::new()))]);
		let yesterday = Zoned::now().date().yesterday().unwrap();
		fake.carly.save_day(Day { day: Some(yesterday), turns: 3 });
		fake.carly.history();
		assert_eq!(fake.carly.poll(Instant::now()), [Event::History(Ok(Vec::new()))]);
		assert!(!fake.carly.running());
		assert_eq!(fake.log(), "");
	}

	#[test]
	fn history_after_a_question_holds_its_exchange() {
		let mut fake = Fake::new();
		fake.carly.ask("hi", Vec::new(), "Focused: block 3");
		fake.carly.history();
		let events = fake.until(has_history);
		let done = events.iter().position(|e| matches!(e, Event::Done(..)));
		let history = events.iter().position(|e| matches!(e, Event::History(_)));
		assert!(done.is_some_and(|done| Some(done) < history), "{events:?}");
		let first = hello("Focused: block 3", "hi");
		assert_eq!(events.last(), Some(&Event::History(Ok(vec![first.clone()]))));

		fake.carly.ask("and \"this\"?", Vec::new(), "");
		fake.settled();
		fake.carly.history();
		assert!(!fake.carly.busy(), "fetching is not work the window waits on");
		let events = fake.until(has_history);
		assert_eq!(events, [Event::History(Ok(vec![first, hello("", "and \"this\"?")]))]);
	}

	#[test]
	fn history_waits_for_the_running_prompt_to_settle() {
		let mut fake = Fake::new();
		fake.carly.ask("use-tool", Vec::new(), "");
		fake.carly.history();
		fake.until(|_, events| events.iter().any(|e| matches!(e, Event::Call(_))));
		fake.carly.answer("h-read_block", Answer::ok("Read"));
		let events = fake.until(has_history);
		let done = events.iter().position(|e| matches!(e, Event::Done(..)));
		assert!(done.is_some_and(|done| done + 1 < events.len()), "{events:?}");
		assert_eq!(events.last(), Some(&Event::History(Ok(Vec::new()))));
		let log = fake.log();
		let answered = log.find(r#""type":"host_tool_result""#).unwrap();
		let fetched = log.find(r#""type":"get_messages_page""#).unwrap();
		assert!(answered < fetched, "{log}");
	}

	#[test]
	fn history_of_todays_conversation_resumes_omp_to_ask() {
		let mut fake = Fake::new();
		fake.carly.ask("hi", Vec::new(), "");
		fake.settled();
		fake.relaunch();
		fake.carly.history();
		assert!(fake.carly.running());
		// The relaunched fake remembers nothing; omp would.
		assert_eq!(fake.until(has_history), [Event::History(Ok(Vec::new()))]);
		let log = fake.log();
		let relaunch = log.rfind("args:").unwrap();
		assert!(log[relaunch..].contains("--continue"), "{log}");
		assert!(log[relaunch..].contains(r#""type":"get_messages_page""#), "{log}");
	}

	#[test]
	fn large_history_keeps_exchanges_in_order_across_pages_before_the_next_prompt() {
		let mut fake = Fake::new();
		fake.large_history();
		fake.carly.ask("after reopening", Vec::new(), "");
		let events = fake.settled();
		let histories: Vec<_> = events
			.iter()
			.filter_map(|event| match event {
				Event::History(history) => Some(history),
				_ => None,
			})
			.collect();
		let [Ok(exchanges)] = histories.as_slice() else {
			panic!("expected exactly one complete history");
		};
		let [first, second] = exchanges.as_slice() else {
			panic!("expected both restored exchanges");
		};
		assert!(first.asked.text.starts_with("Question "));
		assert_eq!(first.asked.text.len(), "Question ".len() + 600_000);
		assert!(first.reply.starts_with("Answer "));
		assert_eq!(first.reply.len(), "Answer ".len() + 600_000);
		assert_eq!(second.asked.text, "Next question");
		assert_eq!(second.reply, "Next answer");
		let started = events
			.iter()
			.position(|event| matches!(event, Event::Started(Origin::User)));
		let restored = events
			.iter()
			.position(|event| matches!(event, Event::History(_)));
		assert!(restored < started);
	}

	#[test]
	fn a_failed_history_page_reports_the_error_and_releases_the_next_prompt() {
		let mut fake = Fake::new();
		fs::write(fake.log.with_added_extension("history-error"), "").unwrap();
		fake.large_history();
		fake.carly.ask("after a failed fetch", Vec::new(), "");
		let events = fake.settled();
		let histories: Vec<_> = events
			.iter()
			.filter_map(|event| match event {
				Event::History(history) => Some(history),
				_ => None,
			})
			.collect();
		assert_eq!(histories, [&Err(String::from("RPC response exceeded the transport limit"))]);
		assert_eq!(
			events.last(),
			Some(&Event::Done(Origin::User, String::from("Hello there"), None))
		);
	}

	#[test]
	fn a_fetch_omp_cannot_answer_fails_instead_of_hanging() {
		let mut fake = Fake::new();
		fake.carly.ask("crash", Vec::new(), "");
		fake.carly.history();
		let events = fake.until(has_history);
		let why = String::from("omp stopped: boom");
		assert!(events.contains(&Event::History(Err(why))), "{events:?}");
		assert!(!events.iter().any(|e| matches!(e, Event::Failed(_))), "{events:?}");

		fake
			.carly
			.save_day(Day { day: Some(Zoned::now().date()), turns: 1 });
		let why = fake.unstartable();
		fake.carly.history();
		assert_eq!(fake.carly.poll(Instant::now()), [Event::History(Err(why))]);
	}
}
