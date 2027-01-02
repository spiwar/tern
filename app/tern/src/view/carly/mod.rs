//! Carly, the personal assistant (⌘ tapped twice, palette Ask Carly…).
//!
//! A liquid glass pill at the window's top right in Siri's shape (her small
//! glyph, "Ask Carly…", the microphone, which turns into a spinner around a
//! stop button while she thinks and the field says so; a close button on the
//! corner while the pointer is over her)
//! over a card holding her last answer, no thread: each question replaces
//! it, while omp keeps the conversation. She stays
//! above web pages: the pill, the card and the × (while it shows) cut holes
//! in the native views under them (native-view holes,
//! `Document::set_native_hole`).
//!
//! She runs on the user's omp ([`tern_carly`]: `omp --mode rpc` on the
//! model Settings › Carly picks, `@smol` by default): in a desktop window's
//! process, or on her host's daemon for a browser tab or an iOS window
//! ([`brain`], whose notices say when she is out of reach), with Tern's tools
//! ([`tools`]): she looks around, reads blocks, types into terminals,
//! switches tabs and blocks, opens things, runs Tern's commands and draws
//! on canvas blocks ([`canvas`]). Each
//! request carries the block the user was looking at when they opened her
//! ([`tools::context`]); the pill's placeholder names it. The microphone
//! (in-process only) starts omp's realtime voice, which talks and hands the
//! work to the same agent; with Settings › Carly › Start with voice, opening
//! her does too. While it talks the pill folds into a glass orb that moves
//! with the sound (a click on it stops the voice), the card under it
//! holding what she heard and what she says. Her memory is a folder of
//! Markdown on her host (Settings ›
//! Carly › Open memory); the window holding her key's lease runs her
//! heartbeat, whose alerts open the card without taking the keys (and post a
//! notification while the window is in the background; a browser tab asks
//! for that permission at her first summon).
//!
//! Esc anywhere in her, the corner's ×, or ⌘ twice again closes her (the
//! voice stops; a turn under way goes on and its answer comes back as a
//! toast); input outside her ([`dismissed`]) closes her when she is idle or
//! only peeking. A press on her card keeps the keys with her. ↵ asks (the
//! field empties) with the attachments whose tokens the field holds
//! ([`attach`]: what a paste of files, an image or a long text becomes), ↵
//! on an empty field is a click on the microphone, Space held dictates into
//! the field with omp's speech-to-text and sends on release ([`dictate`]),
//! ↑/↓ walk the questions asked, `/new` starts a new conversation, a click on
//! the glyph or the spinner's stop stops her mid-turn (as omp does when it
//! stops answering for a while).
//!
//! The card shows one exchange; the window keeps the whole conversation
//! (`turns`), which a Carly block shows as a chat ([`block`], palette New
//! Carly block): what omp kept from before this window ([`Brain::history`]),
//! then every question asked here, in the block or the pill, with what Tern
//! sent along and her steps folded away.
//!
//! Headless windows never start omp: the `carly …` world commands play her
//! states (`world`).

pub mod attach;
pub mod block;
pub mod brain;
pub mod canvas;
pub mod dictate;
#[cfg(native)]
pub mod lua;
pub mod tasks;
pub mod tools;
#[cfg(desktop)]
pub mod world;

use std::{borrow::Cow, rc::Rc, time::Duration};

use jiff::Timestamp;
use serde_json::{Value, json};
use stencil_kit::{Button, Composer, ToastLevel};
use stencil_markdown_view::{Fence, MarkdownHandle, MarkdownView};
use stencil_thread::Wake;
use stencil_ui::{
	Document, EventKind, Key, NodeId, PointerButton, RetainedComponent, Tag, TimerId,
	css::Transform,
	text::{HiddenText, marked},
	top_layer::{InputTrap, LayerTier},
	ui,
};
use tern_carly::{
	Answer, Attachment, Call, Event, Origin, ToolState, Voice,
	history::Exchange,
	prompt::{Asked, Mention, MentionKind},
};
use tern_icons::Icon;
use tern_surface::clock::{self, Format};
use web_time::Instant;

use self::brain::{Brain, HostBrain};
use super::{Tern, services::Capability};

const CARLY: stencil_ui::Sheet = stencil_ui::sheet!("../../../styles/carly.css", effects);

pub(in crate::view) fn install(app: &mut Tern) {
	app.subscribe(app.carly.root, &[Capability::Carly], poll_news);
}

/// The notification a heartbeat alert posts (its click opens Carly).
pub const NOTIFICATION: &str = "carly";

/// Ticks in the thinking spinner (`.cy-spin`).
const SPIN_TICKS: u8 = 12;

/// How often a `send_input` wait is looked at between output.
const WAIT_TICK: Duration = Duration::from_millis(150);

/// Carly in the window (a [`Tern`] field).
#[derive(Default)]
pub struct Carly {
	/// `#carly` ([`CarlyPill`] root).
	root: NodeId,
	/// She shows.
	open: bool,
	/// An unsolicited task peek, without keyboard focus.
	peek: bool,
	/// Invalidates delayed quiet-peek dismissal after interaction.
	peek_epoch: u64,
	/// Window-owned scheduled tasks.
	tasks: tasks::State,
	/// What held focus when she opened.
	restore: Option<NodeId>,
	/// The block the user was on when she opened.
	target: Option<u64>,
	/// What the phone's Attention sheet lists, told her with each question
	/// asked from its foot ([`super::attention`]).
	pub(super) aside: Option<String>,
	/// Where she thinks: in this process or on her host (none headless).
	brain: Option<Brain>,
	/// The conversation's turns, oldest first: the card shows the last one
	/// this window had, Carly blocks every one ([`block`]); one under way
	/// keeps taking its events when a later one shows.
	turns: Vec<Turn>,
	/// The next turn's id.
	next_turn: u64,
	/// Where the conversation omp kept before this window stands.
	past: Past,
	/// `send_input` calls waiting for output, by call id.
	waits: Vec<(String, tools::Pending)>,
	/// Scratch VM shared by this conversation's Lua calls.
	#[cfg(native)]
	lua: Option<lua::State>,
	/// The first pre-mutation arrangement in the current Carly turn.
	pub(crate) arrangement: Option<(u64, Origin, crate::session::Arrangement)>,
	/// Window operations awaiting terminal output, held by their Lua VM.
	#[cfg(native)]
	pub(crate) pending: Vec<crate::plugins::pending::Pending>,
	/// The one timer re-polling window-kind awaits.
	#[cfg(native)]
	pub(crate) pending_timer: Option<Instant>,
	/// The one poll shared by the agent, tool waits and scheduled tasks.
	timer: PollTimer,
	/// The realtime voice.
	voice: VoiceView,
	/// Space held in a field and the dictation it started.
	dictation: dictate::State,
	/// A problem shown under the pill (omp missing, the voice failed).
	notice: Option<String>,
	/// The field's placeholder (it names the block she knows).
	placeholder: String,
	/// The last `carly tool` world command's answer.
	pub(crate) last: Option<Answer>,
	/// A `carly tool` world command's `send_input` waiting for output.
	#[cfg(desktop)]
	world: Option<tools::Pending>,
}

impl Carly {
	fn pill<'a>(&self, doc: &'a Document) -> &'a PillState {
		doc.component_state::<CarlyPill>(self.root)
			.expect("mounted Carly pill")
	}

	fn input(&self, doc: &Document) -> NodeId {
		composer_input(doc, self.pill(doc).editor.expect("pill composer"))
	}
}

/// Where the conversation omp kept before this window stands for Carly
/// blocks ([`Brain::history`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Past {
	/// Not asked for yet: the first Carly block shown asks omp.
	#[default]
	Unasked,
	/// omp is asked.
	Loading,
	/// Its turns are in the thread (or it had none).
	Loaded,
	/// omp could not say, and why.
	Failed(String),
}

/// The realtime voice as the pill shows it.
#[derive(Clone, Debug, Default)]
struct VoiceView {
	/// It is on (or starting).
	on:    bool,
	/// omp's phase (`listening`, `speaking`, …).
	phase: String,
	/// The louder of microphone and speaker (0–1).
	level: f32,
}

/// Where a turn came from, as the card and Carly blocks show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
	/// Typed.
	Asked,
	/// Spoken.
	Spoken,
	/// A scheduled background turn.
	Task,
	/// A background result needing attention.
	Alert,
	/// The silent memory save before a new conversation (only in the
	/// conversation omp keeps: the window never shows it under way).
	Flush,
}

/// One exchange of the conversation: the card shows the last, Carly blocks
/// all of them.
struct Turn {
	/// Stable in the window: Carly blocks key their DOM by it.
	id:       u64,
	/// Where it came from.
	kind:     Kind,
	/// When it was asked (or arrived).
	at:       Option<Timestamp>,
	/// It came from the conversation omp keeps ([`Event::History`]), not
	/// from this window: the card never shows it.
	past:     bool,
	/// Its agent has actually started (queued questions cannot take events).
	started:  bool,
	/// The scheduled task, including heartbeat zero.
	task:     Option<tern_carly::schedule::TaskId>,
	/// The question (typed, or what the voice heard).
	asked:    String,
	/// What Tern sent with it that the question doesn't say (the window's
	/// context, a canvas action's data, a task's prompt): Carly blocks show
	/// it on request.
	context:  String,
	/// Its attachments, as Carly blocks list them.
	mentions: Vec<Mention>,
	/// The heard transcript is final.
	heard:    bool,
	/// Its tool calls, in order.
	steps:    Vec<Step>,
	/// When its steps ran, as this window saw them: the first one's start
	/// and the latest step's news (none for a past turn).
	worked:   Option<(Timestamp, Timestamp)>,
	/// The user unfolded its steps (a quiet turn heading a run in a Carly
	/// block: the run).
	unfolded: bool,
	/// The user showed what Tern sent with it, in Carly blocks.
	revealed: bool,
	/// The agent's reply (Markdown).
	reply:    Rc<String>,
	/// What the voice said.
	said:     Rc<String>,
	/// Why it failed.
	error:    Option<String>,
	/// It ended.
	done:     bool,
}

impl Turn {
	fn new(kind: Kind, asked: String) -> Self {
		Self {
			id: 0,
			kind,
			at: None,
			past: false,
			started: false,
			task: None,
			asked,
			context: String::new(),
			mentions: Vec::new(),
			heard: kind != Kind::Spoken,
			steps: Vec::new(),
			worked: None,
			unfolded: false,
			revealed: false,
			reply: Rc::default(),
			said: Rc::default(),
			error: None,
			done: false,
		}
	}

	/// What the card shows as the answer: the voice's words, else the
	/// agent's reply.
	fn answer(&self) -> &str {
		self.answer_source().as_str()
	}

	fn answer_source(&self) -> &Rc<String> {
		if self.said.is_empty() {
			&self.reply
		} else {
			&self.said
		}
	}

	/// Whether the card has something of it to show: what the voice heard,
	/// work, an answer or a failure (until then the pill's spinner is all
	/// she shows).
	fn shows(&self) -> bool {
		matches!(self.kind, Kind::Alert | Kind::Task)
			|| (self.kind == Kind::Spoken && !self.asked.is_empty())
			|| !self.steps.is_empty()
			|| !self.answer().is_empty()
			|| self.error.is_some()
	}
}

/// One tool call of a turn: a row in its steps.
struct Step {
	/// The call's id.
	id:      String,
	/// What it does: omp's intent, the host tool's label or a command line.
	label:   String,
	state:   ToolState,
	/// The label is a command line (mono).
	command: bool,
}

/// Action emitted when a turn's steps head is clicked to fold/unfold.
#[derive(Clone, Copy)]
pub(super) struct FoldSteps(pub(super) u64);

/// View model for one tool call step.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct StepItem {
	pub id:      String,
	pub label:   String,
	pub state:   ToolState,
	pub command: bool,
}

/// Props for [`StepsList`], shared by [`CarlyPill`] and
/// [`block::CarlyBlockPane`].
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct StepsProps {
	pub turn_id:  u64,
	pub steps:    Vec<StepItem>,
	pub unfolded: bool,
	pub done:     bool,
	pub worked:   Option<(Timestamp, Timestamp)>,
}

impl StepsProps {
	fn from_turn(turn: &Turn, unfolded: bool) -> Self {
		Self {
			turn_id: turn.id,
			steps: turn
				.steps
				.iter()
				.map(|s| StepItem {
					id:      s.id.clone(),
					label:   s.label.clone(),
					state:   s.state,
					command: s.command,
				})
				.collect(),
			unfolded,
			done: turn.done,
			worked: turn.worked,
		}
	}
}

/// Retained component rendering a turn's tool call steps (`.cy-steps`).
pub(super) struct StepsList;

impl RetainedComponent for StepsList {
	type Action = FoldSteps;
	type Props<'a> = StepsProps;
	type State = StepsProps;

	fn mount(doc: &mut Document, parent: NodeId, props: StepsProps) -> (NodeId, StepsProps) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		(root, props)
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut StepsProps, props: StepsProps) {
		*state = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut StepsProps) {
		let steps = &state.steps;
		let folds = steps.len() > 1;
		let held = match (folds && !state.unfolded, state.done) {
			(false, _) => 0,
			(true, true) => steps.len(),
			(true, false) => steps.len().saturating_sub(RECENT),
		};
		let label = if !folds {
			String::new()
		} else if !state.done {
			stencil_i18n::tr!("files_carly.carly_mod.working").into_owned()
		} else if let Some((start, end)) = state.worked {
			let ms = (end.duration_since(start).as_secs_f64() * 1000.0).max(100.0);
			stencil_i18n::tr!(
				"files_carly.carly_mod.worked_for",
				duration = clock::format(ms, Format::Short)
			)
		} else {
			stencil_i18n::tr!("files_carly.carly_mod.worked").into_owned()
		};
		let shows_more = held > 0 && held < steps.len();
		let failed = steps
			.iter()
			.filter(|s| s.state == ToolState::Failed)
			.count();
		let turn_id = state.turn_id;
		let (expanded, title) = if state.unfolded {
			("true", stencil_i18n::tr!("files_carly.carly_mod.hide_the_steps"))
		} else {
			("false", stencil_i18n::tr!("files_carly.carly_mod.show_the_steps"))
		};
		ui!(patch doc, root =>
			<div class="cy-steps" class:single={!folds} hidden={steps.is_empty()}>
				<button class="cy-steps-head" aria-expanded={expanded} title={title}
					hidden={!folds} on:click={FoldSteps(turn_id)}>
					<span class="lbl">{label}</span>
					<span class="meta more" hidden={!shows_more}>{format!("+{held}")}</span>
					<span class="meta failed" hidden={failed == 0}>{
						stencil_i18n::tr!("files_carly.carly_mod.failed_failed", failed = failed)
					}</span>
					<span class="chev" aria-hidden="true"><i:chev/></span>
				</button>
				<div class="cy-steps-list" hidden={held > 0 && held == steps.len()}>
					for (at, step) in steps.iter().enumerate(), key = step.id.clone() {
						<div class="cy-step"
							class:cmd={step.command}
							class:run={step.state == ToolState::Running}
							class:ok={step.state == ToolState::Done}
							class:bad={step.state == ToolState::Failed}
							hidden={at < held && held < steps.len()}
							title={step.label.as_str()}>
							<span class="ic" aria-hidden="true"><Icon props={tone_icon(step.state)}/></span>
							<span class="lbl">{step.label.as_str()}</span>
						</div>
					}
				</div>
			</div>
		);
	}
}

/// The keyed turn owns the Markdown tree, including streamed images and fences.
struct Reply;

impl RetainedComponent for Reply {
	type Action = std::convert::Infallible;
	type Props<'a> = (&'a str, bool, bool);
	type State = MarkdownHandle;

	fn mount(
		doc: &mut Document,
		parent: NodeId,
		props: Self::Props<'_>,
	) -> (NodeId, MarkdownHandle) {
		let (source, done, fences) = props;
		let mut handle = super::lightbox::hooked(
			MarkdownView::default()
				.streaming(!done)
				.fences(fences)
				.source(source),
		)
		.mount(doc, parent);
		if done && fences {
			Self::offer_commands(doc, &mut handle);
		}
		(handle.root, handle)
	}

	fn patch(doc: &mut Document, _: NodeId, handle: &mut MarkdownHandle, props: Self::Props<'_>) {
		let (source, done, fences) = props;
		handle.set_streaming(!done);
		if let Some(delta) = source.strip_prefix(handle.source()) {
			handle.append(doc, delta);
		} else {
			handle.set_source(doc, source);
		}
		if done && fences {
			Self::offer_commands(doc, handle);
		}
	}
}

impl Reply {
	fn offer_commands(doc: &mut Document, handle: &mut MarkdownHandle) {
		let fences = handle.take_fences();
		if !fences.is_empty() {
			crate::view::defer(doc, move |app| run_in(app, fences));
		}
	}
}

/// Actions emitted by [`CarlyPill`].
#[derive(Clone)]
enum PillAction {
	Orb,
	ToggleVoice,
	Stop,
	Close,
	UseHere,
	Escape,
	PeekTimeout(u64),
	Poll(u64),
}

/// View model for the current turn shown inside [`CarlyPill`].
#[derive(Clone, Default, PartialEq, Eq)]
struct PillTurnProps {
	id:     u64,
	done:   bool,
	alert:  bool,
	task:   bool,
	spoken: bool,
	asked:  String,
	heard:  bool,
	steps:  StepsProps,
	answer: Rc<String>,
	error:  Option<String>,
}

/// Inputs for [`CarlyPill`].
#[derive(Clone, Default)]
struct PillProps {
	open:             bool,
	live:             bool,
	phase:            String,
	placeholder:      String,
	orb_title:        Cow<'static, str>,
	mic_hidden:       bool,
	mic_pressed:      bool,
	mic_title:        Cow<'static, str>,
	dictation_phase:  Option<String>,
	notice:           Option<String>,
	link:             Option<(String, bool)>,
	turn:             Option<PillTurnProps>,
	answers:          bool,
	shows_card:       bool,
	voice_transcript: bool,
}

/// Retained state of [`CarlyPill`].
struct PillState {
	props:            PillProps,
	asked_permission: bool,
	editor:           Option<NodeId>,
	sphere:           Option<NodeId>,
	log:              Option<NodeId>,
}

/// Retained DOM component for `#carly` (the pill and card).
struct CarlyPill;

impl RetainedComponent for CarlyPill {
	type Action = PillAction;
	type Props<'a> = PillProps;
	type State = PillState;

	const SHEET: Option<(&'static str, &'static stencil_ui::Sheet)> = Some(("tn-carly", &CARLY));
	const SKINS: &'static [stencil_ui::Sheet] =
		&[super::phone_sheet::SHEET, super::attention::ATTENTION];

	fn mount(doc: &mut Document, parent: NodeId, props: PillProps) -> (NodeId, PillState) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		(root, PillState { props, asked_permission: false, editor: None, sphere: None, log: None })
	}

	fn patch(doc: &mut Document, root: NodeId, state: &mut PillState, props: PillProps) {
		let input = composer_input(doc, state.editor.expect("pill composer"));
		let sphere = state.sphere.expect("voice sphere");
		if props.live != state.props.live {
			if props.live && doc.focused() == Some(input) {
				doc.focus(sphere);
			} else if !props.live && doc.focused() == Some(sphere) {
				doc.focus(input);
			}
		}
		let held = props.phase == "thinking" || props.link.is_some();
		if held && doc.focused() == Some(input) {
			doc.focus(root);
		}
		doc.set_attr(input, "disabled", held);
		if state.props.placeholder != props.placeholder {
			doc.set_attr(input, "placeholder", props.placeholder.clone());
		}
		if !held
			&& doc.focused() == Some(root)
			&& (state.props.phase == "thinking" || state.props.link.is_some())
		{
			doc.focus(input);
			doc.select_input(input);
		}
		state.props = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut PillState) {
		let p = &state.props;
		let (mut pill, mut close, mut card) = (None, None, None);
		let editor_ref = &mut state.editor;
		let sphere_ref = &mut state.sphere;
		let log_ref = &mut state.log;
		let (link_text, link_take) = p.link.clone().unwrap_or_default();

		ui!(patch doc, root =>
			<div id="carly" class="tn-carly" class:live={p.live} role="dialog"
				aria-label={stencil_i18n::tr!("files_carly.carly_mod.carly")}
				tabindex="-1" hidden={!p.open}
				data-phase={p.phase.as_str()}
				on:keydown={|doc, ev| {
					if ev.key == Some(Key::Escape) {
						ev.prevent();
						ev.stop();
						doc.emit(ev.current, PillAction::Escape);
					}
				}}>
				<div ref={&mut pill} class="cy-pill">
					<span class="cy-glow" aria-hidden="true"/>
					<div class="cy-face">
						<button class="cy-orb" title={p.orb_title.clone()}
							aria-label={stencil_i18n::tr!("files_carly.carly_mod.carly")}
							on:click={PillAction::Orb}>
							<span class="cy-blob a" aria-hidden="true"/>
							<span class="cy-blob b" aria-hidden="true"/>
							<span class="cy-blob c" aria-hidden="true"/>
						</button>
						<div class="cy-editor">
							<Composer ref={editor_ref} props={composer(false)}/>
						</div>
						<button class="cy-mic"
							hidden={p.mic_hidden}
							title={p.mic_title.clone()}
							aria-label={stencil_i18n::tr!("files_carly.carly_mod.talk_to_carly")}
							aria-pressed={if p.mic_pressed { "true" } else { "false" }}
							data-dictation={p.dictation_phase.as_deref()}
							on:click={PillAction::ToggleVoice}>
							<i:mic/>
						</button>
						<button class="cy-spin"
							title={stencil_i18n::tr!("files_carly.carly_mod.stop_carly")}
							aria-label={stencil_i18n::tr!("files_carly.carly_mod.stop_carly")}
							on:click={PillAction::Stop}>
							<span class="cy-stop" aria-hidden="true"><span class="cb-square"/></span>
							for i in 0..SPIN_TICKS, key = i {
								<span class="cy-tick" style:--i={i}
									style:transform={Transform::rotate(f32::from(i) * 360.0 / f32::from(SPIN_TICKS))}/>
							}
						</button>
					</div>
					<button ref={sphere_ref} class="cy-sphere"
						title={stencil_i18n::tr!("files_carly.carly_mod.stop_talking")}
						aria-label={stencil_i18n::tr!("files_carly.carly_mod.stop_talking")}
						on:click={PillAction::ToggleVoice}>
						<span class="cy-horizon" aria-hidden="true"/>
					</button>
				</div>
				<button ref={&mut close} class="cy-close"
					title={stencil_i18n::tr!("files_carly.carly_mod.close_esc")}
					aria-label={stencil_i18n::tr!("files_carly.carly_mod.close_carly")}
					on:click={PillAction::Close}>
					<i:x/>
				</button>
				<div ref={&mut card} class="cy-card" hidden={!p.shows_card}>
					<div class="cy-link" role="status" hidden={p.link.is_none()}>
						<span class="cy-link-t">{link_text}</span>
						<button class="btn sm cy-take" hidden={!link_take}
							on:click={PillAction::UseHere}>
							{stencil_i18n::tr!("files_carly.carly_mod.use_here")}
						</button>
					</div>
					<div ref={log_ref} class="cy-log" role="log" aria-live="polite" hidden={!p.answers}>
						for t in p.turn.iter(), key = t.id {
							<div class="cy-turn"
								class:done={t.done}
								class:alert={t.alert}
								class:spoken={t.spoken}>
								if t.alert || t.task {
									<div class="cy-head"><span class="cy-ic"><i:bell/></span>{t.asked.as_str()}</div>
								}
								<div class="cy-heard" class:partial={!t.heard}
									hidden={!(t.spoken && !t.asked.is_empty())}>
									{t.asked.as_str()}
								</div>
								<StepsList props={t.steps.clone()}/>
								<div class="cy-reply">
									<Reply props={(t.answer.as_str(), t.done, true)}/>
								</div>
								<div class="cy-error" hidden={t.error.is_none()}>
									{t.error.as_deref().unwrap_or("")}
								</div>
							</div>
						}
					</div>
					<div class="cy-notice" hidden={p.notice.is_none()}>
						{p.notice.as_deref().unwrap_or("")}
					</div>
				</div>
			</div>
		);
		for hole in [pill, card, close].into_iter().flatten() {
			doc.set_native_hole(hole, true);
		}
	}
}

/// Mounts the hidden pill and card into the shell's `overlay.panel` slot.
pub fn mount(app: &mut Tern) {
	let ui = &mut app.ui;
	let body = ui.body();
	let host =
		tern_plugins::replica::slots::resolve(ui, body, tern_plugins::replica::slots::Slot::Panel)
			.expect("shell overlay panel mount");
	ui.set_state(body, Questions(Vec::new()));
	ui.set_state(body, Recall::default());
	let initial = PillProps {
		phase: String::from("idle"),
		orb_title: stencil_i18n::tr!("files_carly.carly_mod.carly"),
		mic_title: stencil_i18n::tr!("files_carly.carly_mod.talk_to_carly"),
		voice_transcript: app.session.settings.carly.show_voice_transcript,
		..PillProps::default()
	};
	let root = ui.mount_component::<CarlyPill>(host, initial);
	app.carly.root = root;
	let state = app.carly.pill(ui);
	let editor = state.editor.expect("pill composer");
	let log = state.log.expect("pill log");
	bind_composer(ui, editor, None);
	links(ui, log, None);
	ui.on(root, EventKind::Dismiss, |doc, _| crate::view::defer(doc, dismissed));
	// Before whatever in her takes the press: a press on her while she
	// peeks gives her the keys.
	ui.on_capture(root, EventKind::PointerDown, |doc, _| {
		crate::view::defer(doc, |app| {
			if app.carly.open && app.carly.peek {
				app.carly.peek = false;
				app.carly.peek_epoch = app.carly.peek_epoch.wrapping_add(1);
				open(app);
			}
		});
	});
	ui.on_action::<PillAction>(root, |doc, action| {
		let action = action.clone();
		crate::view::defer(doc, move |app| match action {
			PillAction::Orb => orb(app),
			PillAction::ToggleVoice => toggle_voice(app),
			PillAction::Stop => stop(app),
			PillAction::Close | PillAction::Escape => close(app),
			PillAction::UseHere => use_here(app),
			PillAction::PeekTimeout(epoch) => {
				if app.carly.peek && app.carly.peek_epoch == epoch {
					close(app);
				}
			},
			PillAction::Poll(epoch) => {
				if app.carly.timer.fired(epoch) {
					poll(app);
				}
			},
		});
		true
	});
	ui.on_action::<FoldSteps>(root, |doc, FoldSteps(id)| {
		let id = *id;
		crate::view::defer(doc, move |app| {
			if let Some(turn) = app.carly.turns.iter_mut().find(|t| t.id == id) {
				turn.unfolded = !turn.unfolded;
				sync(app);
			}
		});
		true
	});
}

/// Input outside Carly (and the menus opened over her, a link's) closes her
/// when she only peeks or is idle; while she works she stays, waiting for
/// the next.
fn dismissed(app: &mut Tern) {
	if !app.carly.open {
		return;
	}
	if app.carly.peek || !working(app) {
		close(app);
	} else {
		let root = app.carly.root;
		app.ui.set_layer_light_dismiss(root, None);
	}
}

/// Makes the links in Carly's replies under `root` work as a pane's do: a
/// click opens one ([`super::open_url`]: a web page where
/// Settings › General › Links says, a path in a file block), unless it ended
/// a text selection; a secondary press (⌃-click on macOS) opens its menu, to
/// open or copy it. A path resolves against `pane` (the Carly block's), else
/// the focused pane.
fn links(ui: &mut Document, root: NodeId, pane: Option<u64>) {
	ui.on(root, EventKind::Click, move |doc, ev| {
		let Some(url) = stencil_termview::link_at(doc, ev.target) else {
			return;
		};
		if !stencil_ui::input::selection_text(doc).is_empty() {
			return;
		}
		ev.prevent();
		ev.stop();
		let mods = ev.mods;
		crate::view::defer(doc, move |app| {
			let id = pane.or_else(|| app.session.focus_id()).unwrap_or_default();
			super::open_url(app, id, &url, mods);
		});
	});
	ui.on(root, EventKind::PointerDown, move |doc, ev| {
		let ctrl_click = cfg!(target_os = "macos") && ev.mods.secondary;
		if ev.button != PointerButton::Secondary && !ctrl_click {
			return;
		}
		let Some(url) = stencil_termview::link_at(doc, ev.target) else {
			return;
		};
		// The pane's own menu would open over it.
		ev.prevent();
		ev.stop();
		let (x, y) = (ev.x, ev.y);
		crate::view::defer(doc, move |app| {
			let id = pane.or_else(|| app.session.focus_id()).unwrap_or_default();
			let target = app.session.settings.link_target;
			let mut items = super::menus::link_items(app, id, url, false, target);
			// Its closing separator.
			items.pop();
			let menu = super::menus::open_at(app, x, y, items);
			// Over Carly, who sits above the other menus.
			app.ui.add_class(menu.root, "cy-menu");
			app.ui.attach_component_sheets(menu.root, "popup", [&CARLY]);
		});
	});
}

/// Gives Carly her brain once the window can be woken, unless it keeps no
/// state (headless runs never start omp).
pub fn set_wake(app: &mut Tern, wake: Wake) {
	if app.session.ephemeral() || app.carly.brain.is_some() {
		return;
	}
	#[cfg(desktop)]
	let brain = brain(app, wake);
	#[cfg(not(desktop))]
	let brain = Some(brain(app, wake));
	app.carly.brain = brain;
	// Until the brain is attached the window already uses the local
	// schedule. Only a host changes its source.
	if !thinks_here(app) {
		tasks::reload(app);
	}
	configure(app);
}

/// This window's Carly host: this machine for a desktop window and a
/// browser tab (the machine serving it), an iOS window's first remote host
/// (`None`: none yet).
fn home(app: &Tern) -> Option<crate::session::hosts::HostId> {
	use crate::session::hosts;

	if cfg!(not(hosts)) {
		app.session
			.hosts()
			.iter()
			.find(|h| h.id != hosts::LOCAL)
			.map(|h| h.id)
	} else {
		Some(hosts::LOCAL)
	}
}

/// Where Carly thinks: in this process when her host is this machine,
/// else on her host's daemon; `None` without the folders an in-process
/// Carly keeps her state in.
#[cfg(desktop)]
fn brain(app: &Tern, wake: Wake) -> Option<Brain> {
	let home = home(app);
	if home.is_some_and(crate::session::hosts::on_this_machine) {
		let mut agent = agent(app)?;
		agent.set_wake(wake);
		return Some(Brain::Local(Box::new(agent)));
	}
	drop(wake);
	Some(Brain::Host(HostBrain::new(home, opening(app))))
}

/// Without an in-process Carly every window is hosted, so there is always a
/// brain.
#[cfg(not(desktop))]
fn brain(app: &Tern, wake: Wake) -> Brain {
	drop(wake);
	Brain::Host(HostBrain::new(home(app), opening(app)))
}

/// How this window opens a hosted Carly: its model, its build's guide and
/// tools, and the heartbeat's interval.
fn opening(app: &Tern) -> tern_carly::remote::Open {
	tern_carly::remote::Open {
		take:      false,
		seen:      None,
		model:     app.session.settings.carly.model.trim().to_owned(),
		host:      host(),
		tools:     tools::definitions(),
		heartbeat: tasks::heartbeat(app),
	}
}

/// What Carly is told about the window she works in.
fn host() -> tern_carly::prompt::Host {
	tern_carly::prompt::Host { name: String::from("Tern"), guide: String::from(tools::GUIDE) }
}

/// Carly's memory folder: `carly` in Tern's configuration directory.
pub fn workspace() -> Option<std::path::PathBuf> {
	crate::settings::config_dir().map(|dir| dir.join("carly"))
}

/// The agent over this window's paths and Tern's tools; `None` without a
/// configuration or cache directory.
#[cfg(desktop)]
fn agent(app: &Tern) -> Option<tern_carly::Agent> {
	let workspace = workspace()?;
	let key = app.session.window_key();
	let window = if key.is_empty() { "main" } else { key };
	let state = stencil_os::user::Env::current()
		.cache_dir("Tern")?
		.join("carly")
		.join(window);
	Some(tern_carly::Agent::new(tern_carly::Config {
		launcher: std::sync::Arc::new(crate::omp::carly_command),
		model: app.session.settings.carly.model().to_owned(),
		workspace,
		state,
		host: host(),
		tools: tools::definitions(),
		idle: tern_carly::IDLE,
	}))
}

/// Applies Carly's model, heartbeat and voice transcript preferences.
pub fn configure(app: &mut Tern) {
	let heartbeat = tasks::heartbeat(app);
	if let Some(brain) = &mut app.carly.brain {
		brain.set_model(&app.session.settings.carly);
		if let Some(host) = brain.host_mut() {
			host.set_heartbeat(heartbeat);
		}
	}
	tasks::configure(app);
	schedule(app);
	if app.carly.pill(&app.ui).props.voice_transcript
		!= app.session.settings.carly.show_voice_transcript
	{
		sync_pill(app);
	}
}

/// Whether Carly thinks on this machine (in this process, or headless):
/// she reaches its files by their paths and has the realtime voice.
pub fn thinks_here(app: &Tern) -> bool {
	app.carly.brain.as_ref().is_none_or(Brain::is_local)
}

/// Her memory folder: on this machine, or on her host once she opened
/// (`None` before).
pub fn memory(app: &Tern) -> Option<crate::session::file::FileRef> {
	use crate::session::{file::FileRef, hosts};

	match app.carly.brain.as_ref().and_then(Brain::host) {
		Some(hosted) => hosted
			.workspace()
			.map(|(host, path)| FileRef { host, path: std::path::PathBuf::from(path) }),
		None => workspace().map(|path| FileRef { host: hosts::LOCAL, path }),
	}
}

/// Takes a hosted Carly from another window holding her (a summon).
fn take(app: &mut Tern) {
	if let Some(host) = app.carly.brain.as_mut().and_then(Brain::host_mut) {
		host.take();
	}
}

/// **Use here**: takes her from the window holding her.
fn use_here(app: &mut Tern) {
	take(app);
	open(app);
}

/// Whether Carly shows.
pub const fn is_open(app: &Tern) -> bool {
	app.carly.open
}

/// Carly's bottom edge from the current layout (window px), for post-layout
/// banner placement.
pub fn bottom(app: &Tern) -> Option<f32> {
	let r = app.ui.rect_now(app.carly.root).raw();
	(r.h > 0.0).then_some(r.y + r.h)
}

/// Whether Carly can be asked: not on the demo computer, which runs no real
/// agent for her to think with.
pub fn offered(app: &Tern) -> bool {
	!app.session.on_demo()
}

/// Opens Carly with the keys, or closes her when she has them (⌘ twice).
pub fn toggle(app: &mut Tern) {
	let held = app
		.ui
		.focused()
		.is_some_and(|f| app.ui.closest(f, "#carly").is_some());
	if app.carly.open && held {
		close(app);
	} else {
		summon(app);
	}
}

/// Opens Carly with the keys at the user's call (⌘ twice, the palette).
///
/// A hosted Carly another window holds comes here, the first summon asks for
/// permission to post her alerts (a browser asks only from a user
/// gesture), and when that shows her (she was closed or only peeking),
/// Settings › Carly › Start with voice turns the microphone on.
pub fn summon(app: &mut Tern) {
	if !offered(app) {
		return;
	}
	// On the phone she lives at the Attention sheet's foot.
	if super::phone::on(app) && !super::attention::holds_carly(app) {
		super::attention::open(app, true);
		return;
	}
	if !app.carly.pill(&app.ui).asked_permission {
		app.ui
			.update_component::<CarlyPill, _>(app.carly.root, |_, state| {
				state.asked_permission = true;
			});
		app.system.request_notifications();
	}
	take(app);
	let shows = !app.carly.open || app.carly.peek;
	open(app);
	let voice = app.session.settings.carly.voice_on_open && thinks_here(app);
	if shows && voice && !app.carly.voice.on {
		toggle_voice(app);
	}
}

/// Opens Carly with the keys in her field, knowing the block the user is
/// on.
pub fn open(app: &mut Tern) {
	if !offered(app) {
		return;
	}
	app.carly.peek = false;
	app.carly.peek_epoch = app.carly.peek_epoch.wrapping_add(1);
	super::menus::close(app);
	super::palette::close(app);
	if !app.carly.open {
		app.carly.restore = app
			.ui
			.focused()
			.or_else(|| app.palette.handle.and_then(|handle| handle.opener(&app.ui)));
		show(app);
	}
	let (root, input) = (app.carly.root, app.carly.input(&app.ui));
	// While she works the field is disabled: her root takes the keys (Esc).
	if app.ui.attr(input, "disabled").is_some() {
		app.ui.focus(root);
	} else {
		app.ui.focus(input);
		app.ui.select_input(input);
	}
}

/// Shows Carly without moving the keys (an alert).
fn show(app: &mut Tern) {
	let c = &mut app.carly;
	c.open = true;
	c.target = app.session.focus_id();
	let placeholder = c
		.target
		.and_then(|id| app.session.pane(id))
		.filter(|p| !p.is_carly())
		.map_or_else(
			|| stencil_i18n::tr!("files_carly.carly_mod.ask_carly").into_owned(),
			|p| format!("Ask Carly about “{}”", marked(&clip(&p.label(), 32), HiddenText::Mark)),
		);
	let root = c.root;
	c.placeholder = placeholder;
	app.ui.remove_attr(root, "hidden");
	// In the phone's Attention sheet she goes with it.
	if !super::attention::holds_carly(app) {
		app.ui
			.show_top_layer(root, LayerTier::Popover, InputTrap::None);
		app.ui.set_layer_light_dismiss(root, None);
	}
	sync(app);
}

/// Shows Carly in the phone's Attention sheet, without the keys
/// ([`super::attention`] docks her at its foot first).
pub(super) fn reveal(app: &mut Tern) {
	if !app.carly.open {
		show(app);
	}
}

/// Carly's root, for the phone's Attention sheet to dock her at its foot.
pub(super) const fn root(app: &Tern) -> NodeId {
	app.carly.root
}

/// How many turns her conversation holds (one more: she was just asked).
pub(super) const fn turns(app: &Tern) -> usize {
	app.carly.turns.len()
}

/// Asks Carly `text` about pane `pane` from the phone's Attention sheet.
pub(super) fn ask_about(app: &mut Tern, pane: u64, text: &str) {
	if !offered(app) {
		return;
	}
	reveal(app);
	app.carly.target = Some(pane);
	app.ui.set_input_value(app.carly.input(&app.ui), text);
	submit(app);
}

/// Closes Carly (the voice stops); the keys go back to the block.
pub fn close(app: &mut Tern) {
	if !app.carly.open {
		return;
	}
	#[cfg(desktop)]
	if app.carly.voice.on
		&& let Some(agent) = app.carly.brain.as_mut().and_then(Brain::local)
	{
		agent.voice_stop();
	}
	let c = &mut app.carly;
	c.open = false;
	c.peek = false;
	c.peek_epoch = c.peek_epoch.wrapping_add(1);
	reset_recall(&mut app.ui);
	let root = c.root;
	let moved = c.target != app.session.focus_id();
	let restore = c.restore.take();
	app.ui.hide_top_layer(root);
	app.ui.set_attr(root, "hidden", true);
	app.ui
		.update_component::<CarlyPill, _>(root, |_, s| s.props.open = false);
	if app
		.ui
		.focused()
		.is_some_and(|f| app.ui.closest(f, "#carly").is_some())
	{
		app.ui.blur();
		super::stage::return_focus(app, if moved { None } else { restore });
	}
}

/// Opens Carly and submits a question from a plugin's user-initiated handler.
pub fn ask(app: &mut Tern, text: &str) {
	if !offered(app) {
		return;
	}
	if super::phone::on(app) && !super::attention::holds_carly(app) {
		super::attention::open(app, false);
	}
	open(app);
	app.ui.set_input_value(app.carly.input(&app.ui), text);
	submit(app);
}

/// Asks what her field holds, with the attachments of its tokens, about what
/// the user is looking at and empties it, so the next opening starts blank
/// (↑ recalls the question); `/new` starts a new conversation instead, and
/// an empty field is a click on the microphone.
fn submit(app: &mut Tern) {
	let input = app.carly.input(&app.ui);
	let (text, attached) = attach::take(app, input);
	let text = text.trim().to_owned();
	if text.is_empty() {
		toggle_voice(app);
		return;
	}
	app.ui.set_input_value(input, "");
	if text == "/new" {
		new_conversation(app);
		return;
	}
	let target = app.carly.target.or_else(|| app.session.focus_id());
	send(app, text, attached, target);
}

/// Asks Carly `text` with what the user `attached`, about block `target`
/// (`None`: the window alone, as from a Carly block): the question shows at
/// once in her card and Carly blocks, before omp says anything.
fn send(app: &mut Tern, text: String, attached: Vec<(u32, Attachment)>, target: Option<u64>) {
	app.ui
		.state_mut::<Questions>(app.ui.body())
		.expect("Carly history")
		.0
		.push(text.clone());
	reset_recall(&mut app.ui);
	app.carly.notice = None;
	let mut context = tools::context(app, target);
	if let Some(aside) = &app.carly.aside {
		context.push_str(aside);
	}
	let mut turn = Turn::new(Kind::Asked, text.clone());
	turn.mentions = attached.iter().map(|(n, body)| mention(*n, body)).collect();
	turn.context.clone_from(&context);
	push(app, turn);
	match &mut app.carly.brain {
		Some(brain) => brain.ask(&text, attached, &context),
		// Headless windows play her side with `carly …`; a desktop window
		// without one had no folder to keep her state in.
		None if !app.session.ephemeral() => {
			let why = stencil_i18n::tr!(
				"files_carly.carly_mod.carly_needs_tern_s_configuration_and_cache_folders"
			)
			.into_owned();
			apply(app, Event::Failed(why));
		},
		None => {},
	}
	// The spinner turns at once, before omp says anything.
	sync(app);
	// Asked from the phone's Attention sheet: her answer is a page there.
	if super::attention::holds_carly(app) {
		super::attention::asked(app);
	}
	poll(app);
}

/// What a tool call omp gave no intent for is called: its tool's label
/// (Tern's, or her memory's), else its name.
#[cfg(desktop)]
fn tool_label(name: &str) -> String {
	tools::BUILTINS
		.iter()
		.map(|b| &b.tool)
		.find(|t| t.name == name)
		.map(|t| t.label.clone())
		.or_else(|| tern_carly::agent::memory_tool_label(name))
		.map_or_else(|| name.to_owned(), std::borrow::Cow::into_owned)
}

/// How a Carly block lists attachment `body`, numbered `n`.
fn mention(n: u32, body: &Attachment) -> Mention {
	let (kind, body) = match body {
		Attachment::Text(text) => (MentionKind::Text, text.clone()),
		Attachment::Image(_) => (MentionKind::Image, String::new()),
		Attachment::File(path) => (MentionKind::File, path.display().to_string()),
	};
	Mention { n, kind, body }
}

/// Queues a clicked canvas action without taking the keys from its pane.
pub fn act(app: &mut Tern, pane: u64, payload: &str) {
	let context = tools::context(app, Some(pane));
	app.carly.target = Some(pane);
	app.carly.notice = None;
	let mut turn =
		Turn::new(Kind::Asked, stencil_i18n::tr!("files_carly.carly_mod.canvas_action").into_owned());
	turn.context = format!("{context}\n\n{payload}");
	push(app, turn);
	match &mut app.carly.brain {
		Some(brain) => brain.act(payload, &context),
		None if app.session.ephemeral() => {
			app.carly.last = Some(Answer::ok(tern_carly::prompt::action(&context, payload)));
		},
		None => apply(
			app,
			Event::Failed(
				stencil_i18n::tr!(
					"files_carly.carly_mod.carly_needs_tern_s_configuration_and_cache_folders"
				)
				.into_owned(),
			),
		),
	}
	sync(app);
	poll(app);
}

/// Starts a new conversation: Carly saves what matters first.
pub fn new_conversation(app: &mut Tern) {
	if !offered(app) {
		return;
	}
	// Settle host calls before the engine queues its reset. Dropping a wait
	// alone leaves omp's host-tool promise unresolved.
	for (id, _) in app.carly.waits.drain(..) {
		if let Some(brain) = &mut app.carly.brain {
			brain.answer(&id, Answer::err("Conversation reset"));
		}
	}
	if let Some(brain) = &mut app.carly.brain {
		brain.new_conversation();
	}
	app.carly.turns.clear();
	// A new conversation has nothing before it: history omp may still send
	// for the old one is dropped.
	app.carly.past = Past::Loaded;
	app.carly.notice = None;
	#[cfg(native)]
	if let Some(state) = app.carly.lua.take() {
		crate::plugins::pending::cancel(app, state.vm().lua());
	}
	#[cfg(desktop)]
	{
		app.carly.world = None;
	}
	app.carly.arrangement = None;
	sync(app);
}

/// Applies what the agent said, answers its tool calls and finished waits,
/// and schedules the next look.
pub fn poll(app: &mut Tern) {
	poll_news(app);
	poll_shared(app);
}

/// Applies agent traffic and due tasks without checking cross-domain waits.
pub(super) fn poll_news(app: &mut Tern) {
	let now = Instant::now();
	let Tern { carly, session, .. } = app;
	let hosted = carly.brain.as_mut().and_then(Brain::host_mut);
	let reached = hosted.map(|host| {
		let before = host.notice().cloned();
		host.connect(session);
		before
	});
	let events = app.carly.brain.as_mut().map_or_default(|b| b.poll(now));
	let reached = reached.is_some_and(|before| before.as_ref() != link(app));
	let changed = !events.is_empty() || reached;
	for event in events {
		apply(app, event);
	}
	#[cfg(native)]
	lua::poll(app);
	tasks::poll(app);
	if changed {
		sync(app);
	}
}

/// Settles tools and tasks that depend on other producers' window state.
pub(super) fn poll_shared(app: &mut Tern) {
	let now = Instant::now();
	tasks::adopt(app);
	let waits = std::mem::take(&mut app.carly.waits);
	let before = waits.len();
	let mut left = Vec::with_capacity(before);
	for (id, mut wait) in waits {
		match wait.step(app, now) {
			Some(answer) => {
				if let Some(brain) = &mut app.carly.brain {
					brain.answer(&id, answer);
				}
			},
			None => left.push((id, wait)),
		}
	}
	let answered = left.len() != before;
	app.carly.waits = left;
	if answered {
		sync(app);
	}
	schedule(app);
}

/// Applies one event from the agent.
fn apply(app: &mut Tern, event: Event) {
	match event {
		Event::Started(Origin::Voice) => {
			if !app
				.carly
				.turns
				.last()
				.is_some_and(|t| t.kind == Kind::Spoken && !t.done)
			{
				push(app, Turn::new(Kind::Spoken, String::new()));
			}
			if let Some(turn) = app.carly.turns.last_mut() {
				turn.started = true;
			}
		},
		Event::Started(Origin::Task(id)) => {
			let title = tasks::rows(app)
				.into_iter()
				.find(|row| row.id == id)
				.map_or_else(|| format!("Task #{}", id.0), |row| row.title);
			let mut turn = Turn::new(Kind::Task, title);
			turn.started = true;
			turn.task = Some(id);
			push(app, turn);
			// A Carly block in sight shows it already.
			if !app.carly.open && !block::shows(app) {
				show(app);
				app.carly.peek = true;
				app.carly.peek_epoch = app.carly.peek_epoch.wrapping_add(1);
			}
		},
		Event::Started(Origin::User | Origin::Action) => {
			let turn = app
				.carly
				.turns
				.iter_mut()
				.find(|t| t.kind == Kind::Asked && !t.started && !t.done);
			if let Some(turn) = turn {
				turn.started = true;
			}
		},
		Event::Started(Origin::Flush) => {},
		Event::Reply(text) => {
			if let Some(turn) = current(app) {
				turn.reply = Rc::new(text);
			}
		},
		Event::Tool(id, label, state) => record(app, Step { id, label, state, command: false }),
		Event::Call(call) => run_call(app, &call),
		Event::Cancel(id) => {
			#[cfg(native)]
			if let Some((_, tools::Pending::Lua(call))) =
				app.carly.waits.iter().find(|(w, _)| *w == id)
			{
				call.cancel(app);
			}
			app.carly.waits.retain(|(w, _)| *w != id);
		},
		Event::Done(origin, text, error) => {
			if let Origin::Task(id) = origin {
				settle_task(app, id, &text, error);
				finish_arrangement(app, origin);
				return;
			}
			let asked = matches!(origin, Origin::User | Origin::Action);
			if let Some(at) = settling(app, asked) {
				end(app, at, asked, text, error);
			}
			finish_arrangement(app, origin);
		},
		// Never sent, so it captured no arrangement.
		Event::Dropped(Origin::Task(id), why) => settle_task(app, id, "", Some(why)),
		Event::Dropped(_, why) => {
			// Dropped prompts come newest first: each is the newest question
			// still waiting, never the one under way.
			let at = app
				.carly
				.turns
				.iter()
				.rposition(|t| t.kind == Kind::Asked && !t.started && !t.done);
			if let Some(at) = at {
				end(app, at, true, String::new(), Some(why));
			}
		},
		Event::Skipped(id) => tasks::skipped(app, id),
		Event::Voice(voice) => apply_voice(app, voice),
		Event::Dictation(news) => dictate::apply(app, news),
		Event::Failed(why) => {
			if let Some(turn) = settling(app, true).and_then(|at| app.carly.turns.get_mut(at)) {
				turn.error = Some(why.clone());
				turn.done = true;
			}
			app.carly.notice = Some(why);
		},
		// History asked for before a new conversation started is the old
		// one's.
		Event::History(_) if app.carly.past != Past::Loading => {},
		Event::History(Ok(exchanges)) => remember(app, exchanges),
		Event::History(Err(why)) => {
			tracing::warn!(error = %why, "carly's earlier messages did not load");
			app.carly.past = Past::Failed(why);
		},
	}
}

/// Puts what omp kept from before this window ahead of the turns this
/// window had: the exchanges asked before its first one (the later ones are
/// its own turns already).
fn remember(app: &mut Tern, exchanges: Vec<Exchange>) {
	let first = app.carly.turns.iter().filter_map(|t| t.at).min();
	let mut past: Vec<Turn> = exchanges
		.into_iter()
		.filter(|e| first.is_none_or(|first| e.at.is_none_or(|at| at < first)))
		.map(remembered)
		.collect();
	for turn in &mut past {
		turn.id = app.carly.next_turn;
		app.carly.next_turn += 1;
	}
	app.carly.turns.splice(0..0, past);
	app.carly.past = Past::Loaded;
}

/// Exchange `e` of the conversation omp kept, as a turn: a scheduled run
/// that found nothing for the user is quiet, as the card has it.
fn remembered(e: Exchange) -> Turn {
	let request = e.asked;
	let (kind, asked, context, task) = match request.kind {
		Asked::User => (Kind::Asked, request.text, request.context, None),
		Asked::Action => (
			Kind::Asked,
			stencil_i18n::tr!("files_carly.carly_mod.canvas_action").into_owned(),
			format!("{}\n\n{}", request.context, request.text),
			None,
		),
		Asked::Task { id, title } => {
			let quiet = e.error.is_none() && tern_carly::heartbeat::is_ack(&e.reply);
			let kind = if quiet { Kind::Task } else { Kind::Alert };
			(kind, title, format!("{}\n\n{}", request.context, request.text), Some(id))
		},
		Asked::Flush => (
			Kind::Flush,
			stencil_i18n::tr!("files_carly.carly_mod.memory_saved").into_owned(),
			request.text,
			None,
		),
	};
	let quiet = matches!(kind, Kind::Task | Kind::Flush);
	let mut turn = Turn::new(kind, asked);
	turn.at = e.at;
	turn.past = true;
	turn.started = true;
	turn.done = true;
	turn.task = task;
	context.trim().clone_into(&mut turn.context);
	turn.mentions = request.attachments;
	turn.steps = e
		.steps
		.into_iter()
		.map(|s| Step { id: s.id, label: s.label, state: s.state, command: false })
		.collect();
	turn.reply = Rc::new(if quiet { String::new() } else { e.reply });
	turn.error = e.error;
	turn
}

/// Offers one layout undo when the turn that captured it finishes.
fn finish_arrangement(app: &mut Tern, origin: Origin) {
	let Some((_, captured, _)) = &app.carly.arrangement else {
		return;
	};
	if *captured != origin {
		return;
	}
	let (_, _, before) = app.carly.arrangement.take().expect("captured arrangement");
	if before == app.session.snapshot() {
		return;
	}
	let before = Rc::new(before);
	let sub = format!("{} tabs · restores splits, names, colors and order", app.session.tabs.len());
	stencil_kit::toast_action(
		&mut app.ui,
		ToastLevel::Info,
		&stencil_i18n::tr!("files_carly.carly_mod.carly_rearranged_your_workspace"),
		&sub,
		"Undo",
		"",
		move |doc: &mut Document| {
			let before = Rc::clone(&before);
			crate::view::defer(doc, move |app| {
				if let Err(why) = app.session.restore(&before) {
					stencil_kit::toast_level(
						&mut app.ui,
						ToastLevel::Info,
						&stencil_i18n::tr!("files_carly.carly_mod.could_not_undo_rearrangement"),
						why,
					);
				}
				app.render();
				// Restored tabs are not newly opened tabs: show their titles and
				// selected fill now.
				super::tabbar::end_motion(app);
			});
		},
	);
}

/// Runs a host tool call, answering at once or once its wait is over.
fn run_call(app: &mut Tern, call: &Call) {
	let held = app
		.ui
		.focused()
		.filter(|&f| app.carly.open && app.ui.closest(f, "#carly").is_some());
	match tools::run(app, call) {
		tools::Outcome::Now(answer) => {
			if let Some(brain) = &mut app.carly.brain {
				brain.answer(&call.id, answer);
			}
		},
		tools::Outcome::Wait(wait) => app.carly.waits.push((call.id.clone(), wait)),
	}
	// A focus Carly moved leaves her the keys while she shows.
	if let Some(node) = held
		&& app.carly.open
	{
		app.ui.focus(node);
	}
}

/// Applies the voice's news.
fn apply_voice(app: &mut Tern, voice: Voice) {
	match voice {
		Voice::Phase(phase) => app.carly.voice.phase = phase,
		Voice::Levels(input, output) => {
			// Speech's RMS sits around 0.01–0.2: a square root spreads it over
			// the orb's range.
			let level = (input.max(output) * 4.0).sqrt().min(1.0);
			app.carly.voice.level = level;
			show_level(app, level);
		},
		Voice::Heard(text, last) => {
			if !app
				.carly
				.turns
				.last()
				.is_some_and(|t| t.kind == Kind::Spoken && !t.heard)
			{
				push(app, Turn::new(Kind::Spoken, String::new()));
			}
			if let Some(turn) = app.carly.turns.last_mut() {
				turn.asked = text;
				turn.heard = last;
			}
		},
		Voice::Said(text, last) => {
			if !app
				.carly
				.turns
				.last()
				.is_some_and(|t| t.kind == Kind::Spoken)
			{
				push(app, Turn::new(Kind::Spoken, String::new()));
			}
			if let Some(turn) = app.carly.turns.last_mut() {
				turn.said = Rc::new(text);
				turn.done |= last;
			}
		},
		// Only a window that made a call hears these, and none does yet.
		Voice::Answer { .. } | Voice::CallEnded { .. } => {},
		Voice::Ended(error) => {
			app.carly.voice = VoiceView::default();
			show_level(app, 0.0);
			app.carly.notice = error;
			for turn in &mut app.carly.turns {
				if turn.kind == Kind::Spoken && !turn.done {
					turn.done = true;
				}
			}
		},
	}
}

/// Shows the voice's loudness `level` (0–1): the pill's orb and glow
/// and Carly blocks' waveforms breathe with it. Opacity and transform
/// functions take scalar numbers, not CSS length calculations.
fn show_level(app: &mut Tern, level: f32) {
	app.ui
		.style(app.carly.root)
		.var("--cy-glow-opacity", 0.5 + level * 0.35)
		.var("--cy-glow-scale", 0.45 + level * 1.2)
		.var("--cy-orb-scale", 1.0 + level * 0.07)
		.var("--cy-speech-opacity", 0.6 + level * 0.3)
		.var("--cy-speech-scale", 0.8 + level * 1.8);
	block::show_level(app, level);
}

/// Settles a task in its own turn even when a user's question is queued.
fn settle_task(
	app: &mut Tern,
	id: tern_carly::schedule::TaskId,
	text: &str,
	error: Option<String>,
) {
	if !app
		.carly
		.turns
		.iter()
		.any(|t| t.task == Some(id) && !t.done)
	{
		apply(app, Event::Started(Origin::Task(id)));
	}
	tasks::finished(app, id, text, error.as_deref());
	let quiet = error.is_none() && tern_carly::heartbeat::is_ack(text);
	let turn = app
		.carly
		.turns
		.iter_mut()
		.find(|t| t.task == Some(id) && !t.done);
	if let Some(turn) = turn {
		turn.reply = Rc::new(if quiet {
			String::new()
		} else {
			text.to_owned()
		});
		turn.error.clone_from(&error);
		turn.done = true;
		if !quiet {
			turn.kind = Kind::Alert;
		}
	}
	if quiet {
		let epoch = app.carly.peek_epoch;
		let root = app.carly.root;
		app.ui.after_for(root, 1200.0, move |doc| {
			doc.emit(root, PillAction::PeekTimeout(epoch));
		});
	} else {
		if !app.carly.open && !block::shows(app) {
			show(app);
		}
		notify_task(app, error.as_deref().unwrap_or(text));
	}
}

/// Shows a check's direct alert without starting a model turn.
fn task_alert(app: &mut Tern, id: tern_carly::schedule::TaskId, title: &str, text: &str) {
	let mut turn = Turn::new(Kind::Alert, title.to_owned());
	turn.task = Some(id);
	turn.reply = Rc::new(text.to_owned());
	turn.started = true;
	turn.done = true;
	push(app, turn);
	if !app.carly.open && !block::shows(app) {
		show(app);
	}
	notify_task(app, text);
	sync(app);
}

fn notify_task(app: &mut Tern, text: &str) {
	if super::windows::any_focused(app) {
		return;
	}
	if let Some(notification) = task_notification(text) {
		app.system.notify(notification);
	}
}

/// The notification for a scheduled task's `text`; `None` when it said
/// nothing.
fn task_notification(text: &str) -> Option<stencil_window::system::Notification> {
	(!text.trim().is_empty()).then(|| stencil_window::system::Notification {
		id: String::from(NOTIFICATION),
		title: stencil_i18n::tr!("files_carly.carly_mod.carly").into_owned(),
		body: clip(text, 240),
		..stencil_window::system::Notification::default()
	})
}

/// Adds `turn` to the conversation, now: the card shows it in place of the
/// last one (one still under way keeps taking its events, unseen), Carly
/// blocks after the others.
fn push(app: &mut Tern, mut turn: Turn) {
	let Tern { ui, carly, .. } = app;
	turn.id = carly.next_turn;
	carly.next_turn += 1;
	turn.at.get_or_insert_with(stencil_time::clock::now);
	carly.turns.push(turn);
	// The new answer reads from its top.
	ui.set_scroll(carly.pill(ui).log.expect("pill log"), 0.0, 0.0);
}

/// The running turn, never a user's not-yet-started queued question.
fn current(app: &mut Tern) -> Option<&mut Turn> {
	app.carly.turns.iter_mut().find(|t| t.started && !t.done)
}

/// Adds `step` to the running turn, or moves its step with the same id to
/// `step`'s state.
fn record(app: &mut Tern, step: Step) {
	let Some(turn) = current(app) else {
		return;
	};
	match turn.steps.iter_mut().find(|s| s.id == step.id) {
		Some(known) => known.state = step.state,
		None => turn.steps.push(step),
	}
	let now = stencil_time::clock::now();
	turn.worked = Some((turn.worked.map_or(now, |(start, _)| start), now));
}

/// Where the turn an end settles is: for a question or action (`asked`),
/// the running one, else the oldest still waiting, as omp can refuse a
/// request before starting it; otherwise the running turn ([`current`]).
/// Questions dropped before omp got them end apart ([`Event::Dropped`]).
fn settling(app: &Tern, asked: bool) -> Option<usize> {
	let turns = &app.carly.turns;
	if !asked {
		return turns.iter().position(|t| t.started && !t.done);
	}
	let waiting = |t: &Turn| t.kind == Kind::Asked && !t.done;
	turns
		.iter()
		.position(|t| waiting(t) && t.started)
		.or_else(|| turns.iter().position(waiting))
}

/// Ends turn `at` with `text` (kept when empty) and `error`; a question or
/// action (`asked`) that ends while Carly is closed and no Carly block is in
/// sight says so in a toast.
fn end(app: &mut Tern, at: usize, asked: bool, text: String, error: Option<String>) {
	let shown = app.carly.open || block::shows(app);
	let Some(turn) = app.carly.turns.get_mut(at) else {
		return;
	};
	if !text.is_empty() {
		turn.reply = Rc::new(text);
	}
	turn.error = error;
	turn.done = true;
	if !shown && asked {
		let sub = summary(turn);
		stencil_kit::toast_click(
			&mut app.ui,
			ToastLevel::Info,
			&stencil_i18n::tr!("files_carly.carly_mod.carly"),
			&sub,
			|doc: &mut Document| crate::view::defer(doc, open),
		);
	}
}

/// Whether Carly works: a turn under way, the voice on, or a wait.
fn working(app: &Tern) -> bool {
	app.carly.voice.on
		|| !app.carly.waits.is_empty()
		|| app.carly.brain.as_ref().is_some_and(Brain::busy)
		|| app
			.carly
			.turns
			.iter()
			.any(|t| !t.done && t.kind == Kind::Asked && app.carly.brain.is_some())
}

/// The orb: stops a turn under way, else gives the field the keys.
fn orb(app: &mut Tern) {
	if app.carly.brain.as_ref().is_some_and(Brain::busy) {
		stop(app);
	} else {
		app.ui.focus(app.carly.input(&app.ui));
	}
}

/// Stops the turn under way and the questions waiting behind it.
fn stop(app: &mut Tern) {
	if let Some(brain) = &mut app.carly.brain {
		brain.abort();
	}
	// The waiting questions end now; a turn omp does not stop is timed.
	poll(app);
}

/// The microphone: starts or stops the realtime voice (in-process only: a
/// hosted Carly's would listen on her host, so she has none).
fn toggle_voice(app: &mut Tern) {
	if app.carly.brain.is_some() && !thinks_here(app) {
		return;
	}
	#[cfg(desktop)]
	{
		let voice = app.session.settings.carly.voice.clone();
		if let Some(agent) = app.carly.brain.as_mut().and_then(Brain::local) {
			if app.carly.voice.on {
				agent.voice_stop();
			} else {
				app.carly.notice = None;
				app.carly.voice =
					VoiceView { on: true, phase: String::from("connecting"), level: 0.0 };
				agent.voice_start(&voice);
			}
			poll(app);
			return;
		}
	}
	app.carly.notice = Some(
		stencil_i18n::tr!("files_carly.carly_mod.carly_s_voice_needs_a_desktop_window").into_owned(),
	);
	sync(app);
}

/// The pill and conversation blocks share the window's questions. Keep
/// them available during dispatch: only a successful recall owns the key.
struct Questions(Vec<String>);

pub(crate) fn history(doc: &Document) -> &[String] {
	&doc.state::<Questions>(doc.body()).expect("Carly history").0
}

#[derive(Default)]
struct Recall {
	at:    Option<usize>,
	draft: String,
}

fn reset_recall(doc: &mut Document) {
	doc.state_mut::<Recall>(doc.body())
		.expect("Carly recall")
		.at = None;
}

impl Recall {
	fn step<'a>(
		&'a mut self,
		questions: &'a [String],
		current: &str,
		direction: stencil_kit::HistoryDirection,
	) -> Option<&'a str> {
		use stencil_kit::HistoryDirection;

		if self.at.is_some_and(|at| questions[at] != current) {
			self.at = None;
		}
		match direction {
			HistoryDirection::Older => {
				let at = match self.at {
					Some(at) => at.saturating_sub(1),
					None => {
						let last = questions.len().checked_sub(1)?;
						current.clone_into(&mut self.draft);
						last
					},
				};
				self.at = Some(at);
				Some(&questions[at])
			},
			HistoryDirection::Newer => {
				let next = self.at? + 1;
				self.at = (next < questions.len()).then_some(next);
				Some(questions.get(next).unwrap_or(&self.draft))
			},
		}
	}
}

fn composer(block: bool) -> Composer {
	let label = if block {
		stencil_i18n::tr!("files_carly.carly_mod.message_carly")
	} else {
		stencil_i18n::tr!("files_carly.carly_mod.ask_carly")
	};
	Composer::default()
		.placeholder(label.clone())
		.label(label)
		.max_rows(if block { 8 } else { 1 })
		.spellcheck(block)
		.submit_policy(stencil_kit::SubmitPolicy::Enter)
}

fn composer_input(doc: &Document, root: NodeId) -> NodeId {
	doc.component_state::<Composer>(root)
		.expect("mounted composer")
		.area()
		.input
}

fn bind_composer(ui: &mut Document, comp_root: NodeId, block: Option<u64>) {
	use stencil_kit::{ComposerAction, HistoryDirection};

	let input = composer_input(ui, comp_root);
	// ::placeholder and ::highlight belong to the native field itself;
	// they cannot be chained onto the composer's ::part(input).
	let skin = if block.is_some() {
		&block::CARLY_BLOCK
	} else {
		&CARLY
	};
	ui.attach_component_sheets(comp_root, "composer", [skin]);
	ui.add_class(
		input,
		if block.is_some() {
			block::INPUT
		} else {
			"cy-input"
		},
	);
	if let Some(row) = ui.parent(input) {
		ui.set_attr(row, "part", "row");
	}
	ui.on_action::<ComposerAction>(comp_root, move |doc, action| match action {
		ComposerAction::Submit(_) => {
			crate::view::defer(doc, move |app| {
				if let Some(id) = block {
					block::submit(app, id);
				} else {
					submit(app);
				}
			});
			true
		},
		ComposerAction::Input(_) => {
			if let Some(id) = block {
				crate::view::defer(doc, move |app| block::refresh(app, id));
			}
			false
		},
		_ => false,
	});
	dictate::bind(ui, input, block);
	ui.on(input, EventKind::KeyDown, move |doc, ev| {
		let m = ev.mods;
		if m.shift || m.alt || m.primary || m.secondary {
			return;
		}
		let state = doc.node(input).input();
		let caret = state.caret();
		if caret != state.anchor() {
			return;
		}
		let direction = match ev.key {
			Some(Key::Up) if !state.value()[..caret].contains('\n') => HistoryDirection::Older,
			Some(Key::Down) if !state.value()[caret..].contains('\n') => HistoryDirection::Newer,
			_ => return,
		};
		let recalled = doc.with_node_state::<Recall, _>(doc.body(), |doc, recall| {
			recall
				.step(history(doc), doc.input_value(input), direction)
				.map(str::to_owned)
		});
		if let Some(Some(text)) = recalled {
			ev.prevent();
			ev.stop();
			doc.set_input_value(input, &text);
			doc.emit(comp_root, ComposerAction::Input(text));
		}
	});
}

/// Why a hosted Carly can't take questions now (a desktop window's never
/// says).
fn link(app: &Tern) -> Option<&brain::Notice> {
	app.carly
		.brain
		.as_ref()
		.and_then(Brain::host)
		.and_then(HostBrain::notice)
}

/// Updates the corner pill and Carly blocks from the shared conversation.
pub fn sync(app: &mut Tern) {
	sync_pill(app);
	block::sync(app);
}

fn sync_pill(app: &mut Tern) {
	let phase = phase(app);
	let link = link(app).cloned();
	let busy = phase == "thinking";
	let live = app.carly.voice.on;
	let root = app.carly.root;
	let input = app.carly.input(&app.ui);
	let orb_title = if working(app) {
		stencil_i18n::tr!("files_carly.carly_mod.stop_carly")
	} else {
		stencil_i18n::tr!("files_carly.carly_mod.carly")
	};
	let mic_title = if live {
		stencil_i18n::tr!("files_carly.carly_mod.stop_talking")
	} else {
		stencil_i18n::tr!("files_carly.carly_mod.talk_to_carly")
	};
	let notice = app.carly.notice.clone();
	let mic_hidden = !thinks_here(app);
	let dictation_phase = app.carly.dictation.phase(input).map(str::to_owned);
	let voice_transcript = app.session.settings.carly.show_voice_transcript;
	// A failed spoken turn shows either way: its card is the only place that
	// says so.
	let last_turn = app
		.carly
		.turns
		.last()
		.filter(|t| !t.past && (voice_transcript || t.kind != Kind::Spoken || t.error.is_some()));
	let answers = last_turn.is_some_and(Turn::shows);
	let shows_card = answers || notice.is_some() || link.is_some();
	let turn_props = last_turn.map(|t| PillTurnProps {
		id:     t.id,
		done:   t.done,
		alert:  t.kind == Kind::Alert,
		task:   t.kind == Kind::Task,
		spoken: t.kind == Kind::Spoken,
		asked:  t.asked.clone(),
		heard:  t.heard,
		steps:  StepsProps::from_turn(t, t.unfolded),
		answer: Rc::clone(t.answer_source()),
		error:  t.error.clone(),
	});
	let props = PillProps {
		open: app.carly.open,
		live,
		phase,
		placeholder: if busy {
			stencil_i18n::tr!("files_carly.carly_mod.thinking").into_owned()
		} else {
			app.carly.placeholder.clone()
		},
		orb_title,
		mic_hidden,
		mic_pressed: live,
		mic_title,
		dictation_phase,
		notice,
		link: link.map(|l| (l.text(), l.offers_take())),
		turn: turn_props,
		answers,
		shows_card,
		voice_transcript,
	};
	app.ui.patch_component::<CarlyPill>(root, props);
}

/// The orb's phase: the voice's, else thinking while a turn runs, else
/// idle.
fn phase(app: &Tern) -> String {
	if app.carly.voice.on {
		return if app.carly.voice.phase.is_empty() {
			String::from("connecting")
		} else {
			app.carly.voice.phase.clone()
		};
	}
	if app.carly.turns.iter().any(|t| !t.done) {
		return String::from("thinking");
	}
	String::from("idle")
}

/// Fence languages whose code a shell runs: her code cards in them offer
/// Run in a pane.
const SHELLS: [&str; 5] = ["sh", "bash", "zsh", "shell", "fish"];

/// On the phone, where her answer is a page of the Attention sheet, puts
/// **Run in** the pane she was asked about (a shell at its prompt) on her
/// answer's shell code cards, before Copy: named, so a Run from the sheet
/// never lands in the wrong terminal ([`super::attention::run_in`]).
fn run_in(app: &mut Tern, fences: Vec<Fence>) {
	if fences.is_empty() || !super::phone::on(app) {
		return;
	}
	let Some((pane, name)) = app
		.carly
		.target
		.and_then(|id| app.session.pane(id))
		.filter(|p| p.term.is_some() && !p.is_carly() && !p.is_agent() && !p.busy())
		.map(|p| (p.id, p.label()))
	else {
		return;
	};
	for fence in fences {
		let code = fence.code().trim_end();
		if code.is_empty() || !SHELLS.contains(&fence.lang.as_str()) {
			continue;
		}
		let code = code.to_owned();
		let ui = &mut app.ui;
		let run = ui.mount_component::<Button>(
			fence.head,
			Button::default()
				// Cut first: no marker is cut in two.
				.label(format!("Run in {}", marked(&clip(&name, 16), HiddenText::Mark)))
				.label_slot(true)
				.icon(Some(Icon::Play))
				.title(stencil_i18n::tr!(
					"files_carly.carly_mod.run_in_name",
					name = marked(&name, HiddenText::Mark)
				))
				.sm(true)
				.quiet(true),
		);
		ui.add_class(run, "cy-run");
		ui.insert_before(fence.head, run, Some(fence.copy));
		ui.on(run, EventKind::Click, move |doc, ev| {
			let code = code.clone();
			ev.stop();
			crate::view::defer(doc, move |app| super::attention::run_in(app, pane, &code));
		});
	}
}

/// The steps shown under the head while she works: the latest, the one
/// under way last.
const RECENT: usize = 5;

/// The icon representing a step's state.
const fn tone_icon(state: ToolState) -> Icon {
	match state {
		ToolState::Running => Icon::Sparkle,
		ToolState::Done => Icon::Check,
		ToolState::Failed => Icon::Warn,
	}
}

/// The document can stop advancing while a hidden window still processes
/// service wakes. Keep both deadlines: a passed wall deadline needs a poll
/// on the next frame, but an already imminent document timer *is* that poll.
#[derive(Default)]
struct PollTimer {
	armed: Option<(Instant, f64, TimerId)>,
	epoch: u64,
}

impl PollTimer {
	fn schedule(&mut self, ui: &mut Document, root: NodeId, now: Instant, due: Option<Instant>) {
		let Some(mut due) = due else {
			if let Some((_, _, timer)) = self.armed.take() {
				ui.cancel_timer_for(root, timer);
			}
			return;
		};
		if let Some((wall, at, timer)) = self.armed {
			if at <= ui.now + 1.0 || (wall > now && wall <= due) {
				return;
			}
			// Don't slide an expired rolling deadline (e.g. a tool wait)
			// forward because a service woke us before the frame ran.
			due = due.min(wall);
			ui.cancel_timer_for(root, timer);
		}
		self.epoch = self.epoch.wrapping_add(1);
		let epoch = self.epoch;
		let ms = (due.saturating_duration_since(now).as_secs_f64() * 1000.0)
			.ceil()
			.max(1.0);
		let timer = ui.after_for(root, ms, move |doc| {
			doc.emit(root, PillAction::Poll(epoch));
		});
		self.armed = Some((due, ui.now + ms, timer));
	}

	/// A callback can have emitted its action before a cancellation. Only
	/// its own action can consume the outstanding poll.
	const fn fired(&mut self, epoch: u64) -> bool {
		self.epoch == epoch && self.armed.take().is_some()
	}
}

/// Sends a hosted Carly the schedule's changes, and schedules a poll for
/// when the agent next has something to do on its own, or soon while a
/// wait runs.
fn schedule(app: &mut Tern) {
	tasks::flush(app);
	let now = Instant::now();
	#[cfg(native)]
	let lua = lua::deadline(app);
	#[cfg(wasm)]
	let lua: Option<Instant> = None;
	let waits = app
		.carly
		.waits
		.iter()
		.map(|(_, w)| w.deadline().min(now + WAIT_TICK))
		.chain(lua)
		.min();
	let background = tasks::due(app);
	let waits = waits.into_iter().chain(background).min();
	let due = match (app.carly.brain.as_ref().and_then(Brain::due), waits) {
		(Some(a), Some(b)) => Some(a.min(b)),
		(a, b) => a.or(b),
	};
	app.carly
		.timer
		.schedule(&mut app.ui, app.carly.root, now, due);
}

/// A toast's line for a finished turn: its error, else its answer's first
/// line.
fn summary(turn: &Turn) -> String {
	turn.error.clone().unwrap_or_else(|| {
		// The first line of prose or code, never a Markdown fence.
		let answer = turn.answer();
		let line = answer
			.lines()
			.find(|line| !line.trim_start().starts_with("```") && !line.trim().is_empty());
		clip(line.unwrap_or_default(), 120)
	})
}

/// `text` cut to `max` characters with an ellipsis.
fn clip(text: &str, max: usize) -> String {
	let text = text.trim();
	if text.chars().count() <= max {
		return text.to_owned();
	}
	let cut: String = text.chars().take(max.saturating_sub(1)).collect();
	format!("{}…", cut.trim_end())
}

/// Carly for `state`: whether she shows, her phase, the block she knows,
/// the turns (with where omp's earlier ones stand) and the voice.
pub fn state(app: &Tern) -> Value {
	let c = &app.carly;
	json!({
		"past": match &c.past {
			Past::Unasked => json!("unasked"),
			Past::Loading => json!("loading"),
			Past::Loaded => json!("loaded"),
			Past::Failed(why) => json!({ "failed": why }),
		},
		"open": c.open,
		"peek": c.peek,
		"tasks": tasks::info(app),
		"phase": phase(app),
		"target": c.target,
		"field": app.ui.input_value(c.input(&app.ui)),
		"attachments": attach::state(app, c.input(&app.ui)),
		"placeholder": c.placeholder,
		"notice": c.notice,
		"voice": c.voice.on.then(|| json!({ "phase": c.voice.phase, "level": c.voice.level })),
		"turns": c.turns.iter().map(|t| json!({
			"kind": match t.kind { Kind::Asked => "asked", Kind::Spoken => "spoken",
				Kind::Task => "task", Kind::Alert => "alert", Kind::Flush => "flush" },
			"past": t.past,
			"started": t.started,
			"task": t.task.map(|id| id.0),
			"asked": t.asked,
			"steps": t.steps.iter().map(|s| json!({ "label": s.label, "state": format!("{:?}", s.state).to_lowercase() })).collect::<Vec<_>>(),
			"unfolded": t.unfolded,
			"answer": t.answer(),
			"error": t.error,
			"done": t.done,
		})).collect::<Vec<_>>(),
		"last_tool": c.last.as_ref().map(|a| json!({ "text": a.text, "error": a.error })),
	})
}

#[cfg(test)]
mod poll_tests {
	use std::cell::RefCell;

	use super::*;

	#[test]
	fn overdue_polls_coalesce_across_service_wakes_and_suspended_frames() {
		let mut ui = Document::new();
		let root = ui.body();
		let delivered = Rc::new(RefCell::new(Vec::new()));
		let seen = delivered.clone();
		ui.on_action::<PillAction>(root, move |_, action| {
			if let PillAction::Poll(epoch) = action {
				seen.borrow_mut().push(*epoch);
			}
			true
		});
		let mut timer = PollTimer::default();
		let now = Instant::now();
		let later = now + Duration::from_secs(60);
		timer.schedule(&mut ui, root, now, Some(later));
		timer.schedule(&mut ui, root, now, Some(now + WAIT_TICK));
		// No frame since the first requests, but the monotonic deadline
		// has passed. A moving wait must not postpone that poll.
		timer.schedule(&mut ui, root, later, Some(later + WAIT_TICK));
		for _ in 0..128 {
			timer.schedule(&mut ui, root, later, Some(later));
		}
		ui.update(2.0);
		ui.run_callbacks();
		assert_eq!(delivered.borrow().len(), 1);
		let first = delivered.borrow()[0];

		// Delivery to the window is deferred. Cancel and re-arm before
		// consuming the old action, as an earlier service can do.
		timer.schedule(&mut ui, root, later, None);
		timer.schedule(&mut ui, root, later, Some(later + WAIT_TICK));
		assert!(!timer.fired(first));
		ui.update(200.0);
		ui.run_callbacks();
		assert_eq!(delivered.borrow().len(), 2);
		assert!(timer.fired(delivered.borrow()[1]));

		timer.schedule(&mut ui, root, now, Some(later));
		timer.schedule(&mut ui, root, now, None);
		ui.update(61_000.0);
		ui.run_callbacks();
		assert_eq!(delivered.borrow().len(), 2, "no superseded or cancelled poll survived");

		// In an idle window each wake asks for another five minutes from
		// *now*. Wakes at a frame boundary must not multiply that timer.
		let nap = Duration::from_mins(5);
		let mut now = later;
		delivered.borrow_mut().clear();
		for _ in 0..4 {
			timer.schedule(&mut ui, root, now, Some(now + nap));
			now += nap;
			for _ in 0..128 {
				timer.schedule(&mut ui, root, now, Some(now + nap));
			}
			ui.update(ui.now + nap.as_secs_f64() * 1000.0);
			ui.run_callbacks();
			let mut polls = delivered.borrow_mut();
			assert_eq!(polls.len(), 1);
			assert!(timer.fired(polls.pop().unwrap()));
		}
	}
}

#[cfg(all(test, unix, hosts))]
mod tests {
	use std::sync::Arc;

	use super::*;
	use crate::{session::Session, settings::Settings};

	#[test]
	fn history_leaves_selections_alone_and_recalls_before_dispatch_finishes() {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		world::Script::Queue(String::from("earlier"))
			.run(&mut app)
			.unwrap();
		world::Script::Reply(String::from("done"))
			.run(&mut app)
			.unwrap();
		open(&mut app);
		let input = app.carly.input(&app.ui);
		let arrow = |key| stencil_ui::InputEvent::KeyDown {
			key,
			mods: Default::default(),
			repeat: false,
			physical: Default::default(),
		};
		app.ui.set_input_value(input, "draft");
		app.ui.select_input(input);
		app.ui.handle_input(arrow(Key::Up));
		app.drain_deferred();
		assert_eq!(app.ui.input_value(input), "draft");

		app.ui.select_input_range(input, 5, 5);
		assert!(app.ui.handle_input(arrow(Key::Up)));
		assert_eq!(app.ui.input_value(input), "earlier");
		assert!(app.ui.handle_input(arrow(Key::Down)));
		assert_eq!(app.ui.input_value(input), "draft");
	}

	#[test]
	fn a_task_that_said_nothing_posts_nothing() {
		assert_eq!(task_notification(""), None);
		assert_eq!(task_notification(" \n\t"), None);
		let posted = task_notification("Disk is 91% full").expect("posts");
		assert_eq!(posted.body, "Disk is 91% full");
		assert_eq!(posted.id, NOTIFICATION);
	}

	/// An omp that starts each prompt, says "Partial" and settles the turn
	/// only when stopped.
	const SLOW_OMP: &str = r#"
echo '{"type":"ready"}'
while IFS= read -r line; do
	id=$(printf '%s' "$line" | sed -n 's/^{"id":"\([^"]*\)".*/\1/p')
	case $line in
	*'"type":"prompt"'*)
		running=$id
		echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"prompt\",\"success\":true}"
		echo '{"type":"agent_start"}'
		echo '{"type":"message_update","messageId":"m","assistantMessageEvent":{"type":"text_delta","delta":"Partial"}}' ;;
	*'"type":"abort"'*)
		echo '{"type":"agent_end"}'
		echo "{\"type\":\"prompt_result\",\"id\":\"$running\",\"status\":\"aborted\"}" ;;
	esac
done
"#;

	#[test]
	fn earlier_messages_go_ahead_of_this_windows_without_repeating_them() {
		use jiff::SignedDuration;
		use tern_carly::{prompt, schedule::TaskId};

		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		world::Script::Ask(String::from("now"))
			.run(&mut app)
			.unwrap();
		world::Script::Reply(String::from("Here"))
			.run(&mut app)
			.unwrap();
		let asked = app.carly.turns[0].at.expect("asked now");
		let exchange = |message: String, reply: &str, at: Timestamp| Exchange {
			asked: prompt::parse(&message),
			steps: Vec::new(),
			reply: reply.to_owned(),
			error: None,
			at:    Some(at),
		};
		let earlier = asked - SignedDuration::from_hours(1);
		app.carly.past = Past::Loading;
		apply(
			&mut app,
			Event::History(Ok(vec![
				exchange(prompt::request("Time: 09:00", "earlier"), "Hi", earlier),
				exchange(
					prompt::task(TaskId(0), "Heartbeat", "check", ""),
					tern_carly::heartbeat::ACK,
					earlier,
				),
				// omp holds this window's own question too.
				exchange(prompt::request("", "now"), "Here", asked + SignedDuration::from_secs(1)),
			])),
		);
		let shown: Vec<_> = app
			.carly
			.turns
			.iter()
			.map(|t| {
				(t.kind, t.asked.as_str(), t.reply.as_str(), t.past.then_some(t.context.as_str()))
			})
			.collect();
		assert_eq!(shown, [
			(Kind::Asked, "earlier", "Hi", Some("Time: 09:00")),
			// A run that found nothing is quiet: its all-clear never shows.
			(Kind::Task, "Heartbeat", "", Some("check")),
			(Kind::Asked, "now", "Here", None),
		]);
		let mut ids: Vec<_> = app.carly.turns.iter().map(|t| t.id).collect();
		ids.sort_unstable();
		ids.dedup();
		assert_eq!(ids.len(), 3, "every turn keeps its own id");
		assert_eq!(app.carly.past, Past::Loaded);

		// History omp sends for the conversation a reset left behind is dropped.
		new_conversation(&mut app);
		apply(&mut app, Event::History(Ok(vec![exchange(String::from("old"), "", earlier)])));
		assert!(app.carly.turns.is_empty());
	}

	/// Polls Carly until `done` holds.
	fn until(app: &mut Tern, what: &str, done: impl Fn(&Tern) -> bool) {
		let deadline = Instant::now() + Duration::from_secs(10);
		while !done(&*app) {
			assert!(Instant::now() < deadline, "timed out waiting for {what}");
			std::thread::sleep(Duration::from_millis(10));
			poll(app);
		}
	}

	/// An omp for hosted Carlys: a prompt saying `use-tool` calls
	/// `read_block` on the window and then replies "Read"; any other gets
	/// "Hello there".
	const HOSTED_OMP: &str = r#"
printf '%s\n' "$@" > "$0.args"
echo '{"type":"ready"}'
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
		case $line in
		*'"type":"host_tool_result"'*) return ;;
		*'"type":"abort"'*) return 1 ;;
		esac
	done
}
while IFS= read -r line; do
	id=$(printf '%s' "$line" | sed -n 's/^{"id":"\([^"]*\)".*/\1/p')
	case $line in
	*'"type":"prompt"'*)
		echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"prompt\",\"success\":true}"
		case $line in
		*use-tool*)
			echo '{"type":"agent_start"}'
			echo '{"type":"tool_execution_start","toolCallId":"t-read_block","toolName":"read_block"}'
			if call read_block '{}'; then
				echo '{"type":"tool_execution_end","toolCallId":"t-read_block","toolName":"read_block","isError":false}'
				reply "$id" "Read"
			else
				echo '{"type":"agent_end"}'
				echo "{\"type\":\"prompt_result\",\"id\":\"$id\",\"status\":\"aborted\"}"
			fi ;;
		*) reply "$id" "Hello" " there" ;;
		esac ;;
	*'"type":"get_messages_page"'*)
		echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"get_messages_page\",\"success\":true,\"data\":{\"messages\":[]}}" ;;
	*'"type":"new_session"'*)
		echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"new_session\",\"success\":true,\"data\":{\"cancelled\":false}}" ;;
	esac
done
"#;

	/// A headless window on the in-process daemon serving `socket`, its
	/// Carly hosted there.
	fn hosted_window(socket: &std::path::Path, home: &std::path::Path) -> Tern {
		use crate::daemon::client::Client;

		let deadline = Instant::now() + Duration::from_secs(10);
		let (client, welcome) = loop {
			match Client::connect_to(socket) {
				Ok(attached) => break attached,
				Err(error) => {
					assert!(Instant::now() < deadline, "no daemon: {error}");
					std::thread::sleep(Duration::from_millis(5));
				},
			}
		};
		let mut app = Tern::new(Session::new(Settings::default(), home.to_owned(), true));
		let host = app
			.session
			.attach_client("box", client, welcome)
			.expect("the host attaches");
		app.carly.brain = Some(Brain::Host(HostBrain::new(Some(host), opening(&app))));
		tasks::reload(&mut app);
		app
	}

	/// The hosted Carly of `app`.
	fn hosted(app: &Tern) -> &HostBrain {
		app.carly
			.brain
			.as_ref()
			.and_then(Brain::host)
			.expect("a hosted Carly")
	}

	/// A window asks its daemon's Carly; her tool call runs in the window,
	/// whose answer lets her reply on the card. A scheduled task fires only
	/// in the window holding her lease: not in one she is open elsewhere
	/// for, until **Use here** moves her.
	#[test]
	fn a_hosted_carly_runs_tools_in_the_window_and_fires_tasks_only_with_the_lease() {
		use tern_carly::schedule::By;

		let dir = tempfile::tempdir().expect("a temporary directory");
		let script = dir.path().join("omp.sh");
		std::fs::write(&script, HOSTED_OMP).unwrap();
		std::fs::write(dir.path().join("settings.json"), br#"{"carly":{"model":"@Carly"}}"#).unwrap();
		let socket = crate::daemon::private_socket(dir.path());
		crate::daemon::carly_for_tests(
			&socket,
			Arc::new(move || {
				let mut command = std::process::Command::new("/bin/sh");
				command.arg(&script);
				Ok(command)
			}),
			dir.path().join("carly"),
			dir.path().join("cache"),
		);
		let served = socket.clone();
		stencil_thread::Builder::new("tern-test-daemon", stencil_thread::Qos::User)
			.spawn(move || crate::daemon::serve(&served))
			.expect("daemon thread");

		let mut first = hosted_window(&socket, dir.path());
		until(&mut first, "her session to open", |app| hosted(app).held());
		assert!(link(&first).is_none(), "{:?}", link(&first));
		assert!(memory(&first).is_some_and(|m| m.path.ends_with("carly")));

		ask(&mut first, "use-tool on what I see");
		until(&mut first, "the reply", |app| app.carly.turns.first().is_some_and(|t| t.done));
		let args = std::fs::read_to_string(dir.path().join("omp.sh.args")).unwrap();
		assert!(args.contains("--model\n@Carly\n"), "{args}");
		// The omp replies only once the window answered her `read_block`.
		let turn = &first.carly.turns[0];
		assert_eq!((turn.reply.as_str(), turn.error.as_deref()), ("Read", None));

		// A second window of the same key: she is open in the first.
		let mut second = hosted_window(&socket, dir.path());
		until(&mut second, "the notice", |app| {
			hosted(app).notice() == Some(&brain::Notice::Elsewhere)
		});
		assert!(!hosted(&second).leased());

		// A task due shortly, scheduled by the first, which then waits.
		let stretch = tasks::add(
			&mut first,
			json!({ "title": "Stretch", "when": "in PT0.05S", "prompt": "Time to stretch." }),
			By::Carly,
		)
		.expect("the task is scheduled");
		std::thread::sleep(Duration::from_millis(60));
		poll(&mut second);
		assert!(
			second.carly.turns.iter().all(|t| t.task.is_none()),
			"a window without her lease fires nothing"
		);

		// Use here: the second window takes her, adopts her host's schedule
		// and fires the due task; the first lets go without firing it.
		take(&mut second);
		// Her reply ("Hello there") turns the task's turn into an alert.
		until(&mut second, "the task to run", |app| {
			app.carly
				.turns
				.iter()
				.any(|t| t.task == Some(stretch) && t.asked == "Stretch" && t.done)
		});
		assert!(hosted(&second).leased());
		let deadline = Instant::now() + Duration::from_secs(10);
		while hosted(&first).notice() != Some(&brain::Notice::Elsewhere) {
			assert!(Instant::now() < deadline, "the first window never heard she moved");
			std::thread::sleep(Duration::from_millis(10));
			let events = first
				.carly
				.brain
				.as_mut()
				.expect("her brain")
				.poll(Instant::now());
			assert!(
				events
					.iter()
					.all(|e| !matches!(e, Event::Started(Origin::Task(_)))),
				"{events:?}"
			);
		}
		poll(&mut first);
		assert!(!hosted(&first).leased());
		assert!(first.carly.turns.iter().all(|t| t.task.is_none()));
	}

	/// A headless window in `dir` whose Carly runs the script `omp` in
	/// process.
	fn with_local_carly(dir: &std::path::Path, omp: &str) -> Tern {
		let script = dir.join("omp.sh");
		std::fs::write(&script, omp).unwrap();
		let mut app = Tern::new(Session::new(Settings::default(), dir.to_owned(), true));
		let mut agent = tern_carly::Agent::new(tern_carly::Config {
			launcher:  Arc::new(move || {
				let mut command = std::process::Command::new("/bin/sh");
				command.arg(&script);
				Ok(command)
			}),
			model:     String::from("@smol"),
			workspace: dir.join("workspace"),
			state:     dir.join("state"),
			host:      tern_carly::prompt::Host { name: String::from("Tern"), guide: String::new() },
			tools:     Vec::new(),
			idle:      tern_carly::IDLE,
		});
		agent.set_wake(Wake::Noop);
		app.carly.brain = Some(Brain::Local(Box::new(agent)));
		app
	}

	/// An omp that hears "open the", then "open the logs" once its
	/// dictation stops, and settles every prompt at once.
	const DICTATING_OMP: &str = r#"
echo '{"type":"ready"}'
while IFS= read -r line; do
	id=$(printf '%s' "$line" | sed -n 's/^{"id":"\([^"]*\)".*/\1/p')
	case $line in
	*'"type":"dictation_start"'*)
		capture=$id
		echo "{\"type\":\"dictation_state\",\"captureId\":\"$id\",\"state\":\"recording\"}"
		echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"dictation_start\",\"success\":true}"
		echo "{\"type\":\"dictation_transcript\",\"captureId\":\"$id\",\"text\":\"open the\"}" ;;
	*'"type":"dictation_stop"'*)
		echo "{\"type\":\"dictation_end\",\"captureId\":\"$capture\",\"text\":\"open the logs\"}" ;;
	*'"type":"new_session"'*)
		echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"new_session\",\"success\":true,\"data\":{\"cancelled\":false}}" ;;
	*'"type":"prompt"'*)
		echo "{\"id\":\"$id\",\"type\":\"response\",\"command\":\"prompt\",\"success\":true}"
		echo '{"type":"agent_start"}'
		echo '{"type":"agent_end"}'
		echo "{\"type\":\"prompt_result\",\"id\":\"$id\",\"status\":\"completed\",\"agentInvoked\":true,\"sessionSettled\":true}" ;;
	esac
done
"#;

	#[test]
	fn a_held_space_dictates_after_the_word_and_sends_on_release_while_a_tap_types() {
		use stencil_ui::{InputEvent, Modifiers};

		let dir = tempfile::tempdir().expect("a temporary directory");
		let mut app = with_local_carly(dir.path(), DICTATING_OMP);
		let input = app.carly.input(&app.ui);
		open(&mut app);
		let press = |app: &mut Tern| {
			let mods = Modifiers::default();
			let physical = Default::default();
			app.ui.handle_input(InputEvent::KeyDown {
				key: Key::Space,
				mods,
				repeat: false,
				physical,
			});
			app.ui.handle_input(InputEvent::Text(String::from(" ")));
			app.ui.run_callbacks();
			app.drain_deferred();
		};
		let release = |app: &mut Tern| {
			let (mods, physical) = (Modifiers::default(), Default::default());
			app.ui
				.handle_input(InputEvent::KeyUp { key: Key::Space, mods, physical });
			app.ui.run_callbacks();
			app.drain_deferred();
		};
		let wait = |app: &mut Tern, ms: f64| {
			let now = app.ui.now + ms;
			app.ui.update(now);
			app.ui.run_callbacks();
			app.drain_deferred();
		};

		app.ui.set_input_value(input, "fix");
		press(&mut app);
		release(&mut app);
		wait(&mut app, 500.0);
		assert_eq!(app.ui.input_value(input), "fix ", "a tap is a space");
		assert_eq!(app.carly.dictation.phase(input), None);

		app.ui.set_input_value(input, "fix");
		press(&mut app);
		wait(&mut app, 400.0);
		// The hold took its space back; the transcript keeps a space after the
		// word.
		until(&mut app, "the preview", |app| app.ui.input_value(input) == "fix open the");
		assert_eq!(app.carly.dictation.phase(input), Some("recording"));
		release(&mut app);
		until(&mut app, "the question", |app| app.carly.turns.iter().any(|t| t.kind == Kind::Asked));
		assert_eq!(app.carly.turns.last().map(|t| t.asked.as_str()), Some("fix open the logs"));
		assert_eq!(app.ui.input_value(input), "");
		assert_eq!(app.carly.dictation.phase(input), None);
	}

	#[test]
	fn a_stop_ends_the_waiting_action_and_the_running_question_each_in_its_own_turn() {
		let dir = tempfile::tempdir().expect("a temporary directory");
		let mut app = with_local_carly(dir.path(), SLOW_OMP);

		app.ui
			.set_input_value(app.carly.input(&app.ui), "What failed?");
		submit(&mut app);
		until(&mut app, "the question to start", |app| {
			app.carly.turns[0].started && app.carly.turns[0].reply.as_str() == "Partial"
		});
		let pane = app.session.focus_id().expect("a focused block");
		act(&mut app, pane, r#"{"act":"retry"}"#);
		assert_eq!(app.carly.turns.len(), 2);
		assert!(!app.carly.turns[1].started, "the action waits behind the question");

		stop(&mut app);
		// The action, never sent, ends at once.
		let action = &app.carly.turns[1];
		assert!(action.done);
		assert_eq!(action.error.as_deref(), Some("Stopped"));

		until(&mut app, "the question to settle", |app| app.carly.turns[0].done);
		let (question, action) = (&app.carly.turns[0], &app.carly.turns[1]);
		assert_eq!(
			(question.reply.as_str(), question.error.as_deref()),
			("Partial", Some("Stopped"))
		);
		assert_eq!(
			(action.reply.as_str(), action.error.as_deref()),
			("", Some("Stopped")),
			"the question's reply reached the action"
		);
	}
}
