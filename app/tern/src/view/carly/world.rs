//! The `carly` world commands: Carly's states without omp (headless windows
//! never start it), and her Tern tools run for real.

use std::{fmt, path::PathBuf, str::FromStr, sync::Arc, time::Instant};

use serde_json::Value;
use stencil_color::Rgba8;
use stencil_harness::{CommandError, Settle};
use stencil_window::{
	ClipboardData,
	grammar::{self, Arg, Grammar, Token},
};
use tern_carly::{
	Answer, Call, Event, Origin, ToolState, Voice,
	schedule::{By, TaskId},
};

use super::{VoiceView, tools};
use crate::view::{Tern, fixture::Fixture};

/// A `carly` world command.
#[derive(Clone, Debug, PartialEq, Grammar)]
pub enum Script {
	/// Shows Carly as her keys do.
	#[op("carly open")]
	Open,
	/// Closes Carly.
	#[op("carly close")]
	Close,
	/// Starts a new conversation.
	#[op("carly new")]
	New,
	/// Pastes a clipboard into Carly's field, opening her first.
	///
	/// She opens with the keys unless her field already takes the paste
	/// ([`super::attach`]).
	#[op("carly paste {clip...}")]
	Paste(Clip),
	/// Asks a question as typed, under way.
	#[op("carly ask {text...}")]
	Ask(String),
	/// Asks a question as typed that omp has not started.
	#[op("carly queue {text...}")]
	Queue(String),
	/// Streams the answer so far of the turn under way.
	#[op("carly stream {markdown...}")]
	Stream(String),
	/// Answers the turn under way, ending it.
	#[op("carly reply {markdown...}")]
	Reply(String),
	/// Records a tool call on the turn under way.
	#[op("carly step {state} {label...}")]
	Step {
		/// How far it got.
		state: StepState,
		/// What the step does.
		label: String,
	},
	/// Records a command line her Lua ran on the turn under way.
	#[op("carly command {state} {line...}")]
	Command {
		/// How far it got.
		state: StepState,
		/// The command line.
		line:  String,
	},
	/// Fails the turn under way, else the question waiting.
	#[op("carly fail {message...}")]
	Fail(String),
	/// Runs one of Carly's Tern tools in this window with JSON arguments.
	///
	/// No arguments are `{}`. `state.carly.last_tool` holds the answer;
	/// pending calls settle before the command does.
	#[op("carly tool {name} {args...}")]
	Tool(String, Json),
	/// Runs Carly's `lua` tool and shows its output in a turn.
	#[op("carly lua {code...}")]
	Lua(String),
	/// Shows the realtime voice in a phase at a level (0–1, default 0).
	#[op("carly voice {phase} [{level}]")]
	Voice(Phase, Option<f32>),
	/// Turns the realtime voice off.
	#[op("carly voice off")]
	VoiceOff,
	/// Shows what the realtime voice heard the user say.
	#[op("carly heard {text...}")]
	Heard(String),
	/// Shows what the realtime voice said.
	#[op("carly said {text...}")]
	Said(String),
	/// Sets the last tool answer to what a question asked now would carry.
	#[op("carly context")]
	Context,
	/// Shows the last tool answer or queued canvas request in a turn,
	/// requiring that it contains the text when one is given.
	///
	/// Fails when no answer exists or the text is absent.
	#[op("carly last [{contains}]")]
	Last(Option<String>),
	/// Requires that the last tool answer exists and is no error.
	///
	/// A scenario's assertion after `carly lua`, whose own errors only show in
	/// the card.
	#[op("carly ok")]
	Ok,
	/// Creates a scheduled task from its Lua API JSON spec.
	#[op("carly task add {spec...}")]
	TaskAdd(Json),
	/// Fires a scheduled task's check or model turn.
	#[op("carly task fire {id}")]
	TaskFire(u32),
	/// Settles a simulated task turn with its answer.
	#[op("carly task run {id} {text...}")]
	TaskRun(u32, String),
	/// Fails a simulated task turn with its error.
	#[op("carly task fail {id} {error...}")]
	TaskFail(u32, String),
	/// Delivers a simulated shell completion event to scheduled tasks.
	#[op("carly task event command_finished {pane} {status} {line...}")]
	TaskEvent(u64, i32, String),
	/// Loads what omp kept from before this window, for Carly blocks.
	///
	/// The file is a JSON array of omp's messages, as its `get_messages`
	/// answers ([`super::block`]).
	#[op("carly history {file}")]
	History(Fixture),
}

/// What `carly paste` puts on the clipboard.
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Clip {
	/// Text.
	#[op("text {text...}")]
	Text(String),
	/// A gray bitmap of a size.
	#[op("image {width} {height}")]
	Image(u32, u32),
	/// A file.
	#[op("file {path}")]
	File(String),
}

impl Clip {
	/// The clipboard holding it.
	fn data(&self) -> ClipboardData {
		match self {
			Self::Text(text) => ClipboardData { text: Some(text.clone()), ..ClipboardData::default() },
			Self::Image(width, height) => ClipboardData {
				image: Some(stencil_window::Image {
					width:    *width,
					height:   *height,
					scale:    1.0,
					pixels:   Arc::from(vec![
						Rgba8::new(128, 128, 128, 255);
						*width as usize * *height as usize
					]),
					template: false,
				}),
				..ClipboardData::default()
			},
			Self::File(path) => {
				ClipboardData { files: vec![PathBuf::from(path)], ..ClipboardData::default() }
			},
		}
	}
}

/// How far a `carly step` or `carly command` got.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub enum StepState {
	/// Running.
	#[op("run")]
	Run,
	/// Done.
	#[op("ok")]
	Ok,
	/// Failed.
	#[op("bad")]
	Bad,
}

impl StepState {
	/// The tool call state it shows.
	const fn tool(self) -> ToolState {
		match self {
			Self::Run => ToolState::Running,
			Self::Ok => ToolState::Done,
			Self::Bad => ToolState::Failed,
		}
	}
}

/// A realtime voice phase, as omp names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
pub enum Phase {
	/// Connecting.
	#[op("connecting")]
	Connecting,
	/// Listening to the user.
	#[op("listening")]
	Listening,
	/// Speaking.
	#[op("speaking")]
	Speaking,
	/// Working on what it heard.
	#[op("working")]
	Working,
	/// Muted.
	#[op("muted")]
	Muted,
	/// Failed.
	#[op("error")]
	Error,
}

/// A JSON value at the end of a line: the words as written, even unquoted
/// (`carly tool arrange {"rest":"keep"}`); none read as `{}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Json(pub Value);

impl FromStr for Json {
	type Err = String;

	fn from_str(text: &str) -> Result<Self, String> {
		serde_json::from_str(text)
			.map(Self)
			.map_err(|e| e.to_string())
	}
}

impl fmt::Display for Json {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Display::fmt(&self.0, f)
	}
}

impl Arg for Json {
	fn from_rest(tokens: &[Token]) -> Result<Self, String> {
		if tokens.is_empty() {
			return Ok(Self(Value::Object(serde_json::Map::new())));
		}
		let texts: Vec<&str> = tokens.iter().map(|t| t.text.as_str()).collect();
		texts.join(" ").parse()
	}

	/// One token, quoted when the JSON has spaces, so it reads back as written;
	/// nothing for `{}`.
	fn spell_rest(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		if self.0.as_object().is_some_and(serde_json::Map::is_empty) {
			return Ok(());
		}
		grammar::word(f, &self.to_string())
	}
}

impl Script {
	/// Puts the state in place.
	///
	/// # Errors
	/// `carly last` fails when no answer exists or its required text is absent.
	pub fn run(&self, app: &mut Tern) -> Result<Settle<Tern>, CommandError> {
		match self {
			Self::TaskAdd(spec) => {
				let id =
					super::tasks::add(app, spec.0.clone(), By::User).map_err(CommandError::Failed)?;
				app.carly.last = Some(Answer::ok(id.0.to_string()));
			},
			Self::TaskFire(id) => super::tasks::run_now(app, TaskId(*id)),
			Self::TaskRun(id, text) | Self::TaskFail(id, text) => {
				let id = TaskId(*id);
				if !app
					.carly
					.turns
					.iter()
					.any(|t| t.task == Some(id) && !t.done)
				{
					super::apply(app, Event::Started(Origin::Task(id)));
				}
				let failed = matches!(self, Self::TaskFail(..));
				super::apply(
					app,
					Event::Done(
						Origin::Task(id),
						if failed { String::new() } else { text.clone() },
						failed.then(|| text.clone()),
					),
				);
			},
			Self::TaskEvent(pane, status, line) => {
				super::tasks::events(app, &[crate::plugins::Event::CommandFinished {
					pane:    *pane,
					status:  *status,
					line:    line.clone(),
					took_ms: 1200,
				}]);
			},
			Self::Paste(clip) => {
				if !super::attach::takes_paste(app) {
					super::open(app);
				}
				super::attach::paste(app, clip.data());
			},
			Self::Open => super::open(app),
			Self::Close => super::close(app),
			Self::New => super::new_conversation(app),
			Self::Ask(text) => {
				app.ui.set_input_value(app.carly.input(&app.ui), text);
				super::submit(app);
				if !app.carly.turns.iter().any(|t| t.started && !t.done) {
					super::apply(app, Event::Started(Origin::User));
				}
			},
			Self::Queue(text) => {
				app.ui.set_input_value(app.carly.input(&app.ui), text);
				super::submit(app);
			},
			Self::Stream(text) => super::apply(app, Event::Reply(text.clone())),
			Self::Reply(text) => {
				super::apply(app, Event::Started(Origin::User));
				super::apply(app, Event::Done(Origin::User, text.clone(), None));
			},
			Self::Fail(error) => {
				super::apply(app, Event::Done(Origin::User, String::new(), Some(error.clone())));
			},
			Self::Step { state, label } | Self::Command { state, line: label } => {
				super::record(app, super::Step {
					id:      format!("step-{label}"),
					label:   label.clone(),
					state:   state.tool(),
					command: matches!(self, Self::Command { .. }),
				});
			},
			Self::Lua(code) => {
				if app.carly.world.is_none() {
					super::push(app, super::Turn::new(super::Kind::Asked, code.clone()));
					super::apply(app, Event::Started(Origin::User));
				}
				let args = Json(serde_json::json!({ "code": code }));
				let settle = Self::Tool(String::from("lua"), args).run(app)?;
				if app.carly.world.is_none()
					&& let Some(answer) = app.carly.last.clone()
				{
					super::apply(app, Event::Done(Origin::User, literal(&answer.text), None));
					super::sync(app);
				}
				return Ok(settle);
			},
			Self::Tool(name, args) => {
				// Advance pending calls until they answer.
				let outcome = app.carly.world.take().map_or_else(
					|| {
						let call = Call {
							id:     String::from("world"),
							name:   name.clone(),
							args:   args.0.clone(),
							origin: Origin::User,
						};
						tools::run(app, &call)
					},
					tools::Outcome::Wait,
				);
				let answer = match outcome {
					tools::Outcome::Now(answer) => Some(answer),
					tools::Outcome::Wait(mut wait) => {
						let answer = wait.step(app, Instant::now());
						if answer.is_none() {
							app.carly.world = Some(wait);
							// World calls start outside Tern::poll; arm window/plugin
							// callbacks before waiting, even when no shell wake
							// arrives.
							app.poll();
							return Ok(Settle::Retry(waited));
						}
						answer
					},
				};
				app.carly.last = answer;
			},
			Self::Voice(phase, level) => {
				let level = level.unwrap_or(0.0);
				app.carly.voice = VoiceView { on: true, phase: phase.to_string(), level };
				super::show_level(app, level.min(1.0));
			},
			Self::VoiceOff => {
				app.carly.voice = VoiceView::default();
				super::show_level(app, 0.0);
			},
			Self::Heard(text) => super::apply_voice(app, Voice::Heard(text.clone(), true)),
			Self::Said(text) => super::apply_voice(app, Voice::Said(text.clone(), true)),
			Self::Ok => {
				let answer = app
					.carly
					.last
					.as_ref()
					.ok_or_else(|| CommandError::Failed(String::from("carly ok: no answer")))?;
				if answer.error {
					return Err(CommandError::Failed(format!("carly ok: {}", answer.text)));
				}
			},
			Self::Last(contains) => {
				let answer = app
					.carly
					.last
					.clone()
					.ok_or_else(|| CommandError::Failed(String::from("carly last: no answer")))?;
				if let Some(contains) = contains
					&& !answer.text.contains(contains)
				{
					return Err(CommandError::Failed(format!(
						"carly last: answer does not contain {contains:?}; answer was {:?}",
						answer.text,
					)));
				}
				if super::current(app).is_none() {
					super::push(
						app,
						super::Turn::new(super::Kind::Asked, String::from("Last tool result")),
					);
					super::apply(app, Event::Started(Origin::Action));
				}
				super::apply(app, Event::Done(Origin::Action, literal(&answer.text), None));
				super::open(app);
			},
			Self::Context => {
				let target = app.carly.target.or_else(|| app.session.focus_id());
				app.carly.last = Some(Answer::ok(tools::context(app, target)));
			},
			Self::History(file) => {
				let failed = |why: String| CommandError::Failed(format!("carly history {file}: {why}"));
				let text = std::fs::read_to_string(file.path()).map_err(|e| failed(e.to_string()))?;
				let messages: Vec<Value> =
					serde_json::from_str(&text).map_err(|e| failed(e.to_string()))?;
				let mut exchanges = tern_carly::history::Exchanges::default();
				exchanges.extend(&messages, super::tool_label);
				app.carly.past = super::Past::Loading;
				super::apply(app, Event::History(Ok(exchanges.finish())));
			},
		}
		super::sync(app);
		Ok(Settle::After(350.0))
	}
}

/// Preserves raw Lua output when the headless card renders Markdown.
fn literal(text: &str) -> String {
	let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
	let fence = "`".repeat(longest.max(2) + 1);
	format!("{fence}text\n{text}\n{fence}")
}

/// Whether a `carly tool` wait has something to do (type or answer).
fn waited(app: &Tern) -> bool {
	app.carly
		.world
		.as_ref()
		.is_none_or(|wait| wait.due(app, Instant::now()))
}

#[cfg(test)]
mod tests {
	use super::{Json, Script, StepState, literal};

	#[test]
	fn voice_transcript_switch_leaves_the_orb_and_carly_block_live() {
		use tern_carly::{Event, Origin, Voice};

		use crate::{
			session::Session,
			settings::Settings,
			view::{Tern, carly, prefs},
		};

		let dir = tempfile::tempdir().unwrap();
		let mut app = Tern::new(Session::new(Settings::default(), dir.path().to_owned(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		carly::block::open(&mut app);
		let play = |app: &mut Tern, line: &str| {
			line.parse::<Script>().unwrap().run(app).unwrap();
		};
		let visible_text = |app: &Tern, selector: &str, text: &str| {
			app.ui
				.query_all(selector)
				.unwrap()
				.into_iter()
				.any(|node| app.ui.visible(node) && app.ui.text_content(node).contains(text))
		};
		let toggle = |app: &mut Tern| {
			prefs::open(app, Some(prefs::Page::Carly));
			let label = stencil_i18n::tr!("prefs.carly.show_voice_transcript_card");
			let selector = format!(r#"[role=switch][aria-label="{label}"]"#);
			let switch = app.ui.query_all(&selector).unwrap()[0];
			assert!(app.ui.click(switch));
			app.drain_deferred();
			prefs::close(app);
			app.ui.update(app.ui.now + 500.0);
		};

		play(&mut app, "carly open");
		play(&mut app, "carly voice listening 0.6");
		play(&mut app, "carly heard Is the build done?");
		carly::apply(&mut app, Event::Started(Origin::Voice));
		app.ui.update(500.0);
		assert!(visible_text(&app, "#carly .cy-card", "Is the build done?"));

		toggle(&mut app);
		assert!(!visible_text(&app, "#carly .cy-card", ""));
		assert!(visible_text(&app, "#carly.live[data-phase=listening] .cy-sphere", ""));
		assert!(visible_text(&app, ".tn-cy-block .cb-side.out", "Is the build done?"));

		play(&mut app, "carly voice working 0.2");
		play(&mut app, "carly step run Check build");
		app.ui.update(app.ui.now + 500.0);
		assert!(visible_text(&app, ".tn-cy-block .cy-step.run", "Check build"));
		play(&mut app, "carly voice speaking 0.8");
		play(&mut app, "carly said The build passed.");
		play(&mut app, "carly voice off");
		app.ui.update(app.ui.now + 500.0);
		assert!(!visible_text(&app, "#carly .cy-card", ""));
		assert!(visible_text(&app, ".tn-cy-block .cb-reply", "The build passed."));

		toggle(&mut app);
		assert!(visible_text(&app, "#carly .cy-card", "The build passed."));
		toggle(&mut app);
		carly::apply(&mut app, Event::Voice(Voice::Ended(Some("Microphone lost".into()))));
		carly::sync(&mut app);
		app.ui.update(app.ui.now + 500.0);
		assert!(visible_text(&app, "#carly .cy-notice", "Microphone lost"));
		assert!(!visible_text(&app, "#carly .cy-log", "The build passed."));

		play(&mut app, "carly ask What changed?");
		play(&mut app, "carly reply The lockfile changed.");
		app.ui.update(app.ui.now + 500.0);
		assert!(visible_text(&app, "#carly .cy-log", "The lockfile changed."));
	}

	#[test]
	fn last_shows_new_context_after_the_previous_turn_completed() {
		use crate::{session::Session, settings::Settings, view::Tern};

		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		Script::Ask(String::from("a question"))
			.run(&mut app)
			.unwrap();
		Script::Reply(String::from("previous answer"))
			.run(&mut app)
			.unwrap();
		Script::Context.run(&mut app).unwrap();
		Script::Last(Some(String::from("Window outline")))
			.run(&mut app)
			.unwrap();
		let turn = app.carly.turns.last().unwrap();
		assert!(turn.reply.contains("Window outline"));
		assert!(!turn.reply.contains("previous answer"));
	}

	#[test]
	fn lua_output_preserves_lines_and_cannot_close_its_display_fence() {
		let output = "hello\n→ 42\n```\nstack traceback:\nlua#3:1";
		assert_eq!(literal(output), format!("````text\n{output}\n````"));
		assert_eq!(literal("plain"), "```text\nplain\n```");
	}

	#[test]
	fn scenario_spellings_read_and_spell_back() {
		for line in [
			"carly open",
			"carly paste text \"now?\"",
			"carly paste image 1280 800",
			"carly paste file \"/Users/demo/Movies/launch.mov\"",
			"carly ask why did my build fail?",
			"carly fail No API key",
			"carly command run \"/bin/sh -c find '~/Tern' -name '*.json'\"",
			"carly tool lua {\"code\":\"local rows = cx.actions:list('new tab'); return rows\"}",
			"carly tool canvas_read {}",
			"carly voice listening 0.55",
			"carly voice off",
			"carly task add {\"title\":\"Build\",\"when\":\"every 30m\"}",
			"carly task run 1 HEARTBEAT_OK",
			"carly task event command_finished 3 1 \"cargo build\"",
			"carly last \"tab 3 of 3 \\\"goldens\\\"\"",
			"carly last",
		] {
			let script: Script = line.parse().unwrap_or_else(|e| panic!("{line}: {e}"));
			assert_eq!(script.to_string().parse::<Script>(), Ok(script), "{line}");
		}
		assert_eq!(
			"carly step ok Read the zsh block".parse(),
			Ok(Script::Step { state: StepState::Ok, label: String::from("Read the zsh block") })
		);
		assert_eq!(
			"carly tool canvas_read".parse(),
			Ok(Script::Tool(String::from("canvas_read"), Json(serde_json::json!({}))))
		);
	}
}
