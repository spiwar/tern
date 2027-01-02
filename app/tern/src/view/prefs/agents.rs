//! The Agents page: Default (what agent blocks run, where they open),
//! Notifications (which agent events post a system notification while Tern
//! is in the background, whether a command asking for a password calls for
//! you too, on a desktop whether an agent waiting on you comes to the middle
//! of the window, and on a phone whether they reach it while Tern is closed
//! and whether the Lock Screen shows what the agents do), Hibernation (when
//! idle panes' programs sleep to free memory and how they wake);
//! on desktop also ACP chats (typed agent CLIs open as ACP chats, Claude's
//! thinking), a group per built-in agent (its CLI and adapter, whether it
//! opens as one and uses its own file and terminal tools), Custom agents
//! (the user's own ACP commands) and MCP servers (what agents' sessions
//! get).
//!
//! Agent rows read [`crate::agents::Agents`], which detects off the UI
//! thread; the page rebuilds when its answer or an install changes
//! ([`super::Prefs`]' key).

#[cfg(desktop)]
use std::cell::RefCell;
use std::{collections::BTreeMap, rc::Rc};

#[cfg(desktop)]
use omp_voice::device::{self, AudioDevice};
#[cfg(desktop)]
use stencil_acp::catalog::{Agent, Launch, Source};
use stencil_kit::{
	MenuItem,
	prefs::{self as kit, Steps, row, section, segmented, stepper, switch, text},
};
#[cfg(desktop)]
use stencil_kit::{Switch, SwitchAction, prefs::actions};
#[cfg(desktop)]
use stencil_ui::Event;
use stencil_ui::{Document, EventKind, NodeId, Tag, ui};
use tern_icons::Icon;
use tern_surface::{Chat, MessageTimes};

use super::{At, TernPrefsModel};
#[cfg(desktop)]
use crate::settings::agents::{CustomAgent, McpServer};
use crate::{
	settings::{
		AgentPlacement, DEFAULT_AGENT, HibernateSettings, MAX_HIBERNATE_IDLE_MINUTES,
		MAX_HIBERNATE_RSS_MB, THOUGHT_LINES_RANGE,
		agents::{AgentSettings, McpTransport},
	},
	view::{commands::Command, keymap::command_label as key, menus},
};

/// The agent settings for the focused tab’s host, which runs the agents
/// typed in its shells.
#[cfg(desktop)]
fn host_agents(model: &mut TernPrefsModel) -> &mut AgentSettings {
	&mut super::remote::settings(model, At::Host).agents
}

/// Builds the page.
pub fn build(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	default(doc, prefs, model);
	chat(doc, prefs, model);
	#[cfg(desktop)]
	live_voice(doc, prefs, model);
	notifications(doc, prefs, model);
	hibernation(doc, prefs, model, cfg!(wasm));
	#[cfg(desktop)]
	acp_chats(doc, prefs, model);
	#[cfg(desktop)]
	custom_list(doc, prefs, model);
	#[cfg(desktop)]
	mcp_list(doc, prefs, model);
}

/// `settings` without what the Custom agents and MCP servers fields change
/// as they are typed (rebuilding would take their focus); the lists' lengths,
/// the servers' transports, switches and agents stay, so they rebuild. A
/// custom agent's `own_tools` entry following its typed id marks the page
/// seen itself ([`Claims::follow_id`]).
pub fn discrete(settings: &AgentSettings) -> AgentSettings {
	AgentSettings {
		mcp: settings
			.mcp
			.iter()
			.map(|server| crate::settings::agents::McpServer {
				name:      String::new(),
				enabled:   server.enabled,
				agents:    server.agents.clone(),
				transport: retransport(
					&McpTransport::Stdio {
						command: String::new(),
						args:    Vec::new(),
						env:     BTreeMap::new(),
					},
					server.transport.label(),
				),
			})
			.collect(),
		custom: settings
			.custom
			.iter()
			.map(|_| crate::settings::agents::CustomAgent {
				id:      String::new(),
				name:    String::new(),
				command: String::new(),
				args:    Vec::new(),
				env:     BTreeMap::new(),
			})
			.collect(),
		..settings.clone()
	}
}

/// The agent choices: (name, command it writes, sub), omp first.
fn choices(model: &TernPrefsModel) -> Vec<(String, String, String)> {
	#[cfg(desktop)]
	let (omp, found): (bool, Vec<(String, String, String)>) = (
		model.agents_omp,
		model
			.agents_list
			.iter()
			.filter(|a| a.available)
			.map(|agent| (agent.name.clone(), crate::agents::acp_command(&agent.id), String::new()))
			.collect(),
	);
	// No catalog on the web and iOS: omp alone.
	#[cfg(not(desktop))]
	let (omp, found) = {
		let _ = model;
		(true, Vec::new())
	};
	let sub = if omp {
		String::new()
	} else {
		stencil_i18n::tr!("prefs.agents.not_found").into_owned()
	};
	std::iter::once((String::from("omp"), String::from(DEFAULT_AGENT), sub))
		.chain(found)
		.collect()
}

/// The choice `command` is, if any.
fn chosen<'a>(choices: &'a [(String, String, String)], command: &str) -> Option<&'a str> {
	let command = command.trim();
	choices
		.iter()
		.find(|(_, c, _)| c == command)
		.map(|(name, ..)| name.as_str())
}

/// Default: the agent agent blocks run (a menu, or a command of your own)
/// and where they open.
fn default(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &stencil_i18n::tr!("prefs.agents.default"));
	let choices = choices(model);
	let command = model.settings.agent_command.clone();
	let choice = chosen(&choices, &command);
	let custom = choice.is_none();
	let shown =
		choice.map_or_else(|| stencil_i18n::tr!("prefs.agents.custom").into_owned(), str::to_owned);
	let ctl = row(
		doc,
		prefs,
		sec,
		&stencil_i18n::tr!("prefs.agents.agent"),
		&stencil_i18n::tr!(
			"prefs.agents.what_agent_blocks_shortcut_run",
			shortcut = stencil_i18n::Arg::display(&(key(Command::NewAgentBlock, "cmd+shift+a")))
		),
	);
	let choices: Rc<[(String, String, String)]> = choices.into();
	let btn = doc.create(Tag::Button);
	doc.append(ctl, btn);
	ui!(patch doc, btn =>
		<button class="btn sm pf-pick" aria-label={stencil_i18n::tr!("prefs.agents.agent")} aria-haspopup="menu">
			<span class="v">{shown}</span><i:chev/>
		</button>
	);
	doc.on(btn, EventKind::Click, move |doc: &mut Document, ev: &mut stencil_ui::Event| {
		let anchor = ev.current;
		let current = super::with_model(doc, prefs, |m| m.settings.agent_command.clone());
		let picked = chosen(&choices, &current).is_some();
		let mut items: Vec<MenuItem> = choices
			.iter()
			.map(|(name, command, sub)| {
				let item = MenuItem::new(name.clone());
				let item = if command == current.trim() {
					item.lead(Icon::Check)
				} else {
					item
				};
				let item = if sub.is_empty() {
					item
				} else {
					item.sub(sub.clone())
				};
				let command = command.clone();
				item.on_click(move |doc: &mut Document| {
					super::with_model(doc, prefs, |m| {
						m.settings.agent_command.clone_from(&command);
					});
					kit::refresh(doc, prefs);
					kit::save_with::<TernPrefsModel>(doc, prefs, At::Client);
				})
			})
			.collect();
		let item = MenuItem::new(stencil_i18n::tr!("prefs.agents.custom_command"));
		let item = if picked { item } else { item.lead(Icon::Check) };
		items.push(item.on_click(move |doc: &mut Document| {
			if picked {
				super::with_model(doc, prefs, |m| m.settings.agent_command.clear());
			}
			kit::refresh(doc, prefs);
			kit::save_with::<TernPrefsModel>(doc, prefs, At::Client);
		}));
		crate::view::defer(doc, move |app| {
			menus::toggle_below(app, anchor, items);
		});
	});
	if custom {
		text(
			doc,
			prefs,
			model,
			sec,
			&stencil_i18n::tr!("prefs.agents.agent_command"),
			&stencil_i18n::tr!("prefs.agents.what_agent_blocks_run_through_the_shell"),
			DEFAULT_AGENT,
			|s| s.agent_command.clone(),
			|s, v| s.agent_command = v,
		);
	}
	segmented(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.agent_opens"),
		&stencil_i18n::tr!("prefs.agents.where_a_new_agent_block_goes_replace"),
		&[
			(AgentPlacement::Split, &stencil_i18n::tr!("prefs.agents.split")),
			(AgentPlacement::ReplaceIfAlone, &stencil_i18n::tr!("prefs.agents.replace")),
			(AgentPlacement::NewTab, &stencil_i18n::tr!("prefs.agents.new_tab")),
		],
		|s| s.agent_placement,
		|s, v| s.agent_placement = v,
	);
}

/// One scan per visit. Core Audio can block indefinitely, so even closing
/// and reopening Settings must not start another scan while one is pending.
#[cfg(desktop)]
#[derive(Default)]
pub(super) struct VoiceDevices {
	section: Option<NodeId>,
	labels:  [NodeId; 2],
	scan:    Scan,
	devices: [Vec<AudioDevice>; 2],
}

#[cfg(desktop)]
#[derive(Default, PartialEq)]
enum Scan {
	#[default]
	Idle,
	Pending,
	Ready,
}

#[cfg(desktop)]
impl VoiceDevices {
	pub(super) fn leave(&mut self) {
		if self.scan == Scan::Ready {
			self.scan = Scan::Idle;
		}
	}

	fn visible(&self, doc: &Document) -> bool {
		self
			.section
			.is_some_and(|s| doc.contains(s) && doc.attr(s, "hidden").is_none())
	}

	pub(super) fn search(&mut self, doc: &mut Document, prefs: kit::Prefs) {
		if self.scan == Scan::Idle && self.visible(doc) {
			self.start(doc, prefs, discover);
		}
	}

	fn label(&self, index: usize, saved: &str) -> String {
		if saved.is_empty() {
			return stencil_i18n::tr!("prefs.agents.live_system_default").into_owned();
		}
		if let Some(device) = self.devices[index].iter().find(|d| d.id == saved) {
			return device.name.clone();
		}
		if self.scan == Scan::Ready {
			saved.to_owned()
		} else {
			stencil_i18n::tr!("prefs.disasm.checking").into_owned()
		}
	}

	fn options(&self, index: usize, saved: &str) -> Vec<(String, String)> {
		let devices = &self.devices[index];
		let mut choices = Vec::with_capacity(devices.len() + 1);
		choices.push((String::new(), self.label(index, "")));
		choices.extend(devices.iter().map(|d| (d.id.clone(), d.name.clone())));
		if self.scan == Scan::Ready && !choices.iter().any(|(id, _)| id == saved) {
			choices.push((saved.to_owned(), saved.to_owned()));
		}
		choices
	}

	fn start(
		&mut self,
		doc: &mut Document,
		prefs: kit::Prefs,
		list: impl FnOnce() -> [Vec<AudioDevice>; 2] + Send + 'static,
	) {
		if self.scan != Scan::Idle {
			return;
		}
		let (tx, rx) = flume::bounded(1);
		let wake = doc.receive(prefs.root(), rx, move |doc, devices| {
			let model = Rc::clone(super::model_cell(doc, prefs));
			let model = &mut *model.borrow_mut();
			let voice = &mut model.voice;
			voice.devices = devices;
			if !prefs.is_open(doc) || !voice.section.is_some_and(|s| doc.contains(s)) {
				voice.scan = Scan::Idle;
				return;
			}
			voice.scan = Scan::Ready;
			// Search can reveal hidden rows without rebuilding them.
			doc.set_text(voice.labels[0], &voice.label(0, &model.settings.live_input));
			doc.set_text(voice.labels[1], &voice.label(1, &model.settings.live_output));
		});
		// Never occupy a shared worker with a potentially stuck audio driver.
		let worker = stencil_thread::Builder::new("tern-voice-devices", stencil_thread::Qos::User)
			.spawn(move || {
				if tx.send(list()).is_ok() {
					wake.wake();
				}
			});
		self.scan = match worker {
			Ok(_) => Scan::Pending,
			Err(error) => {
				tracing::warn!(%error, "cannot list audio devices");
				Scan::Ready
			},
		};
	}
}

#[cfg(desktop)]
fn discover() -> [Vec<AudioDevice>; 2] {
	[device::list_inputs(), device::list_outputs()].map(|result| {
		result.unwrap_or_else(|error| {
			tracing::debug!(%error, "audio devices unlisted");
			Vec::new()
		})
	})
}

/// Live voice: the microphone and speaker this window hosts an omp's
/// `/live` voice with, for an omp on another machine
/// ([`crate::live_audio`]): this machine's devices, saved by id, the system
/// default first. A saved device not plugged in stays listed by its id.
#[cfg(desktop)]
fn live_voice(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &stencil_i18n::tr!("prefs.agents.live_voice"));
	model.voice.section = doc.parent(sec);
	if prefs.query(doc).is_empty() {
		model.voice.start(doc, prefs, discover);
	}
	model.voice.labels[0] = super::databases::select_with(
		doc,
		prefs,
		sec,
		&stencil_i18n::tr!("prefs.agents.live_microphone"),
		&stencil_i18n::tr!("prefs.agents.live_microphone_detail"),
		model.voice.label(0, &model.settings.live_input),
		|m| m.voice.options(0, &m.settings.live_input),
		|s| s.live_input.clone(),
		|s, v| s.live_input = v,
	);
	model.voice.labels[1] = super::databases::select_with(
		doc,
		prefs,
		sec,
		&stencil_i18n::tr!("prefs.agents.live_speaker"),
		&stencil_i18n::tr!("prefs.agents.live_speaker_detail"),
		model.voice.label(1, &model.settings.live_output),
		|m| m.voice.options(1, &m.settings.live_output),
		|s| s.live_output.clone(),
		|s, v| s.live_output = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.live_echo_cancellation"),
		&stencil_i18n::tr!("prefs.agents.live_echo_cancellation_detail"),
		|s| s.live_echo_cancellation,
		|s, v| s.live_echo_cancellation = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.live_noise_suppression"),
		&stencil_i18n::tr!("prefs.agents.live_noise_suppression_detail"),
		|s| s.live_noise_suppression,
		|s, v| s.live_noise_suppression = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.live_auto_gain"),
		&stencil_i18n::tr!("prefs.agents.live_auto_gain_detail"),
		|s| s.live_auto_gain,
		|s, v| s.live_auto_gain = v,
	);
}

/// Chat: how chat transcripts read (style, message times, agent work, thoughts)
/// and the composer's context line and folding, mapped into the surface's env
/// by [`crate::view::surface`].
fn chat(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &stencil_i18n::tr!("prefs.agents.chat"));
	let chats = Chat::ALL.map(|c| (c, c.label()));
	let chats = chats.each_ref().map(|(c, label)| (*c, label.as_ref()));
	segmented(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.chat_style"),
		&stencil_i18n::tr!("prefs.agents.chat_style_detail"),
		&chats,
		|s| s.surface_chat,
		|s, v| s.surface_chat = v,
	);
	let times = MessageTimes::ALL.map(|t| (t, t.label()));
	let times = times.each_ref().map(|(t, label)| (*t, label.as_ref()));
	segmented(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.message_times"),
		&stencil_i18n::tr!("prefs.agents.message_times_detail"),
		&times,
		|s| s.message_times,
		|s, v| s.message_times = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.ask_swipe_cards"),
		&stencil_i18n::tr!("prefs.agents.ask_swipe_cards_detail"),
		|s| s.agents.ask_swipe_cards,
		|s, v| s.agents.ask_swipe_cards = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.fold_work"),
		&stencil_i18n::tr!("prefs.agents.fold_work_detail"),
		|s| s.surface_fold_work,
		|s, v| s.surface_fold_work = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.fold_finished"),
		&stencil_i18n::tr!("prefs.agents.fold_finished_detail"),
		|s| s.surface_fold_finished,
		|s, v| s.surface_fold_finished = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.fold_thinking"),
		&stencil_i18n::tr!("prefs.agents.fold_thinking_detail"),
		|s| s.surface_fold_thinking,
		|s, v| s.surface_fold_thinking = v,
	);
	stepper(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.thought_lines"),
		&stencil_i18n::tr!("prefs.agents.thought_lines_detail"),
		|s| i64::from(s.surface_thought_lines),
		|s, v| s.surface_thought_lines = u8::try_from(v).unwrap_or(THOUGHT_LINES_RANGE.0),
		Steps::new(i64::from(THOUGHT_LINES_RANGE.0), i64::from(THOUGHT_LINES_RANGE.1), 1),
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.context_line"),
		&stencil_i18n::tr!("prefs.agents.context_line_detail"),
		|s| s.context_bar,
		|s, v| s.context_bar = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.keep_composer_open"),
		&stencil_i18n::tr!("prefs.agents.keep_composer_open_detail"),
		|s| s.keep_composer_open,
		|s, v| s.keep_composer_open = v,
	);
}

/// Browsers save preferences in local storage, not on the daemon's machine.
/// Only how panes wake belongs to the viewer, independent of whether the
/// browser's saved copy of the host switch is on.
fn hibernation(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &mut TernPrefsModel,
	viewer_only: bool,
) {
	let supported = match model.remote_host {
		None => HibernateSettings::supported_on(std::env::consts::OS),
		Some(id) => model
			.hosts
			.iter()
			.find(|h| h.id == id)
			.and_then(|h| h.service.as_ref())
			.and_then(|s| s.target.split_once('-'))
			.is_some_and(|(os, _)| HibernateSettings::supported_on(os)),
	};
	if !viewer_only && !supported {
		return;
	}
	let sec = section(doc, prefs, &stencil_i18n::tr!("prefs.agents.hibernation"));
	if viewer_only {
		waking(doc, prefs, model, sec);
		return;
	}
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.hibernate_enabled"),
		&stencil_i18n::tr!("prefs.agents.hibernate_enabled_detail"),
		|s| s.hibernate.enabled,
		|s, v| s.hibernate.enabled = v,
	);
	// The switch is a host setting: a remote tab's host decides.
	if !super::remote::settings(model, super::remote::At::Host)
		.hibernate
		.enabled
	{
		return;
	}
	let minutes = || {
		Steps::new(0, i64::from(MAX_HIBERNATE_IDLE_MINUTES), 5)
			.unit(stencil_i18n::tr!("prefs.units.min"))
			.zero(stencil_i18n::tr!("prefs.zero.never"))
	};
	stepper(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.hibernate_hidden"),
		&stencil_i18n::tr!("prefs.agents.hibernate_hidden_detail"),
		|s| i64::from(s.hibernate.idle_minutes),
		|s, v| s.hibernate.idle_minutes = u32::try_from(v).unwrap_or(0),
		minutes(),
	);
	stepper(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.hibernate_visible"),
		&stencil_i18n::tr!("prefs.agents.hibernate_visible_detail"),
		|s| i64::from(s.hibernate.visible_idle_minutes),
		|s, v| s.hibernate.visible_idle_minutes = u32::try_from(v).unwrap_or(0),
		minutes(),
	);
	stepper(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.hibernate_min_memory"),
		&stencil_i18n::tr!("prefs.agents.hibernate_min_memory_detail"),
		|s| i64::from(s.hibernate.min_rss_mb),
		|s, v| s.hibernate.min_rss_mb = u32::try_from(v).unwrap_or(0),
		Steps::new(0, i64::from(MAX_HIBERNATE_RSS_MB), 50).unit(stencil_i18n::tr!("prefs.units.mib")),
	);
	waking(doc, prefs, model, sec);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.lazy_restore"),
		&stencil_i18n::tr!("prefs.agents.lazy_restore_detail"),
		|s| s.hibernate.lazy_restore,
		|s, v| s.hibernate.lazy_restore = v,
	);
}

/// What wakes a hibernated pane besides sending or choosing an action.
fn waking(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel, sec: NodeId) {
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.wake_on_type"),
		&stencil_i18n::tr!("prefs.agents.wake_on_type_detail"),
		|s| s.hibernate.wake_on_type,
		|s, v| s.hibernate.wake_on_type = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.wake_on_focus"),
		&stencil_i18n::tr!("prefs.agents.wake_on_focus_detail"),
		|s| s.hibernate.wake_on_focus,
		|s, v| s.hibernate.wake_on_focus = v,
	);
}

/// Notifications: which agent events post a system notification while Tern
/// is not the active app ([`crate::view::notices`]), and outside the phone
/// shell whether macOS shows a Dock badge, whether they play a sound while
/// Tern is active, and whether an agent waiting on you comes to the middle
/// of the window ([`crate::view::summon`]). Between them, whether a command
/// asking for a password waits on you as an agent does.
fn notifications(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &stencil_i18n::tr!("prefs.agents.notifications"));
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.needs_attention"),
		&stencil_i18n::tr!("prefs.agents.while_tern_is_in_the_background_an"),
		|s| s.agents.notify_needs_attention,
		|s, v| s.agents.notify_needs_attention = v,
	);
	if !model.phone {
		switch(
			doc,
			prefs,
			model,
			sec,
			&stencil_i18n::tr!("prefs.agents.bring_to_the_middle"),
			&stencil_i18n::tr!("prefs.agents.an_agent_in_another_tab_that_starts"),
			|s| s.agents.summon_needs_attention,
			|s, v| s.agents.summon_needs_attention = v,
		);
	}
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.turn_finished"),
		&stencil_i18n::tr!("prefs.agents.while_tern_is_in_the_background_an_2"),
		|s| s.agents.notify_turn_finished,
		|s, v| s.agents.notify_turn_finished = v,
	);
	if cfg!(native) {
		switch(
			doc,
			prefs,
			model,
			sec,
			&stencil_i18n::tr!("prefs.agents.password"),
			&stencil_i18n::tr!("prefs.agents.password_detail"),
			|s| s.agents.notify_password,
			|s, v| s.agents.notify_password = v,
		);
	}
	if cfg!(target_os = "macos") && !model.phone {
		switch(
			doc,
			prefs,
			model,
			sec,
			&stencil_i18n::tr!("prefs.agents.dock_badge"),
			&stencil_i18n::tr!("prefs.agents.dock_badge_detail"),
			|s| s.agents.dock_badge,
			|s, v| s.agents.dock_badge = v,
		);
	}
	// A phone in front calls with haptics (`crate::view::banners`).
	if !model.phone {
		switch(
			doc,
			prefs,
			model,
			sec,
			&stencil_i18n::tr!("prefs.agents.sound_in_front"),
			&stencil_i18n::tr!("prefs.agents.sound_in_front_detail"),
			|s| s.agents.sound_in_front,
			|s, v| s.agents.sound_in_front = v,
		);
	}
	#[cfg(native)]
	if model.push_live_offered {
		switch(
			doc,
			prefs,
			model,
			sec,
			&stencil_i18n::tr!("prefs.agents.live_activity"),
			&stencil_i18n::tr!("prefs.agents.while_agents_on_a_connected_computer_work"),
			|s| s.agents.live_activity,
			|s, v| s.agents.live_activity = v,
		);
	}
	#[cfg(native)]
	if let Some(line) = model.push_line.as_deref() {
		let ctl = row(doc, prefs, sec, &stencil_i18n::tr!("prefs.agents.while_tern_is_closed"), line);
		if let Some(status) = doc.parent(ctl) {
			doc.add_class(status, "push-status");
		}
	}
}

/// What the Notifications section says about notifications reaching a phone
/// while Tern is closed ([`crate::view::push::status`]); `None` on a
/// desktop, which no push service reaches.
#[cfg(native)]
pub fn push_line(app: &crate::view::Tern) -> Option<String> {
	crate::view::phone::client(app).then(|| crate::view::push::status(app).line())
}

/// Reads the local pane's first-run answers (opening typed agent CLIs as
/// chats, and the feedback tool offered with it) off the UI thread. The sheet
/// owns the read so rebuilding the page or searching does not start another
/// one.
#[cfg(desktop)]
fn read_acp_answers(doc: &mut Document, prefs: kit::Prefs, model: &TernPrefsModel) {
	use stencil_thread::{Qos, blocking};

	struct Reading;

	let root = prefs.root();
	if model.ephemeral
		|| model.remote_host.is_some()
		|| model.settings.agents.auto_acp.is_some()
		|| doc.state::<Reading>(root).is_some()
	{
		return;
	}
	doc.set_state(root, Reading);
	let (tx, rx) = flume::bounded(1);
	let wake = doc.receive(root, rx, move |doc, saved: crate::settings::AcpAnswers| {
		doc.take_state::<Reading>(root);
		let changed = super::with_model(doc, prefs, |model| {
			let local = &mut model.settings.agents;
			if local.auto_acp.is_some() {
				return false;
			}
			let before = (local.opens_chats(), local.drafts_feedback());
			local.auto_acp = saved.auto_acp;
			local.feedback_mcp = local.feedback_mcp.or(saved.feedback_mcp);
			before != (local.opens_chats(), local.drafts_feedback()) && model.remote_host.is_none()
		});
		if changed
			&& (prefs.page::<super::Page>(doc) == Some(super::Page::Agents)
				|| !prefs.query(doc).is_empty())
		{
			kit::refresh(doc, prefs);
			kit::sync(doc, prefs);
		}
	});
	if let Err(error) = blocking::run(Qos::User, move || {
		if tx
			.send(crate::settings::Settings::saved_acp_answers())
			.is_ok()
		{
			wake.wake();
		}
	}) {
		doc.take_state::<Reading>(root);
		tracing::warn!(%error, "could not read the pane's ACP chat answer");
	}
}

/// ACP chats: typed agent CLIs open as ACP chats (`auto_acp`); then a group
/// per built-in agent under its name: its CLI, adapter and install, whether
/// it opens as an ACP chat (`keep_tui`) and whether it uses its own tools
/// (`own_tools`), each on its own labeled row.
#[cfg(desktop)]
fn acp_chats(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	read_acp_answers(doc, prefs, model);
	let sec = section(doc, prefs, &stencil_i18n::tr!("prefs.agents.acp_chats"));
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.open_agent_commands_as_acp_chats"),
		&stencil_i18n::tr!("prefs.agents.typing_claude_codex_copilot_or_agy_in_a"),
		|s| s.agents.opens_chats(),
		|s, v| s.agents.auto_acp = Some(v),
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.show_claude_s_thinking"),
		&stencil_i18n::tr!("prefs.agents.claude_s_chat_shows_a_summary_of"),
		|s| s.agents.show_claude_thinking,
		|s, v| s.agents.show_claude_thinking = v,
	);
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.show_whats_new"),
		&stencil_i18n::tr!("prefs.agents.the_first_new_chat_shows_the_release_notes"),
		|s| s.agents.whats_new,
		|s, v| s.agents.whats_new = v,
	);
	let builtins: Vec<Agent> = model
		.agents_list
		.iter()
		.filter(|a| a.source == Source::BuiltIn)
		.cloned()
		.collect();
	for agent in builtins {
		let found = agent.cli_path.as_ref().map_or_else(
			|| stencil_i18n::tr!("prefs.agents.not_installed").into_owned(),
			|p| {
				stencil_i18n::tr!(
					"prefs.agents.found_at_path",
					path = stencil_i18n::Arg::display(&(p.display()))
				)
			},
		);
		let adapter = match (&agent.launch, &agent.installed) {
			(Launch::Npm { .. }, Some(installed)) => stencil_i18n::tr!(
				"prefs.agents.adapter_version",
				version = stencil_i18n::Arg::display(&(installed.version))
			),
			(Launch::Npm { .. }, None) => {
				stencil_i18n::tr!("prefs.agents.adapter_installs_on_first_use").into_owned()
			},
			_ => String::new(),
		};
		let name = &agent.name;
		let sec = section(doc, prefs, name);
		let ctl = agent_row(doc, prefs, model, sec, &agent, &format!("{found}{adapter}"));
		super::remote::place_key(doc, prefs, model, ctl, "agents.keep_tui");
		let label = stencil_i18n::tr!(
			"prefs.agents.open_name_as_an_acp_chat",
			name = stencil_i18n::Arg::display(&(name))
		);
		let ctl = row(
			doc,
			prefs,
			sec,
			&label,
			&stencil_i18n::tr!(
				"prefs.agents.typing_command_in_a_new_tern_shell",
				command = stencil_i18n::Arg::display(&(agent.id)),
				name = stencil_i18n::Arg::display(&(name))
			),
		);
		super::remote::place_key(doc, prefs, model, ctl, "agents.keep_tui");
		let on = !host_agents(model).keep_tui.contains(&agent.id);
		let id = agent.id.clone();
		let sw = doc.mount_component::<Switch>(
			ctl,
			Switch::default()
				.checked(on)
				.aria_label(label.clone())
				.title(label),
		);
		doc.on_action::<SwitchAction>(sw, move |doc, SwitchAction::Changed(now)| {
			let id = id.clone();
			super::with_model(doc, prefs, |m| {
				let keep = &mut host_agents(m).keep_tui;
				if *now {
					keep.retain(|k| *k != id);
				} else {
					keep.push(id);
				}
			});
			kit::save_with::<TernPrefsModel>(doc, prefs, At::Host);
			true
		});
		// Agents that never call Tern's file and terminal tools (Pi) have no
		// such switch: it would do nothing.
		if agent.host_tools {
			let ctl = row(
				doc,
				prefs,
				sec,
				&stencil_i18n::tr!(
					"prefs.agents.use_name_s_own_file_and_terminal",
					name = stencil_i18n::Arg::display(&(name))
				),
				&stencil_i18n::tr!(
					"prefs.agents.in_its_acp_chat_name_reads_and",
					name = stencil_i18n::Arg::display(&name)
				),
			);
			super::remote::place_key(doc, prefs, model, ctl, "agents.own_tools");
			let own = host_agents(model).own_tools.contains(&agent.id);
			let id = agent.id.clone();
			own_tools_switch(doc, prefs, ctl, name, own, move |agents| {
				toggle_agent(&mut agents.own_tools, &id);
				Some(agents.own_tools.contains(&id))
			});
		}
	}
}

/// A switch in slot `ctl` letting agent `name` use its own file and terminal
/// tools instead of Tern's (`own_tools`), `on` when it does; `flip` flips
/// it, saying whether it is on now (`None`: it can't flip).
#[cfg(desktop)]
fn own_tools_switch(
	doc: &mut Document,
	prefs: kit::Prefs,
	ctl: NodeId,
	name: &str,
	on: bool,
	flip: impl Fn(&mut AgentSettings) -> Option<bool> + 'static,
) {
	let label = stencil_i18n::tr!(
		"prefs.agents.use_name_s_own_file_and_terminal",
		name = stencil_i18n::Arg::display(&(name))
	);
	let sw = doc.mount_component::<Switch>(
		ctl,
		Switch::default()
			.checked(on)
			.aria_label(label.clone())
			.title(label),
	);
	doc.on_action::<SwitchAction>(sw, move |doc, SwitchAction::Changed(now)| {
		let result = super::with_model(doc, prefs, |m| flip(host_agents(m)));
		let actual = result.unwrap_or(!now);
		doc.toggle_class(sw, "on", actual);
		doc.set_attr(sw, "aria-checked", actual.to_string());
		if result.is_some() {
			kit::save_with::<TernPrefsModel>(doc, prefs, At::Host);
		}
		true
	});
}

/// The command line tool row in built-in `agent`'s group, with
/// Install/Update and Remove for its adapter (or its running job's step, or
/// its failed job's error as the hint); returns the slot.
#[cfg(desktop)]
fn agent_row(
	doc: &mut Document,
	prefs: kit::Prefs,
	model: &TernPrefsModel,
	sec: NodeId,
	agent: &Agent,
	hint: &str,
) -> NodeId {
	let job = model.agents_jobs.iter().find(|j| j.id == agent.id).cloned();
	let hint = match job.as_ref().and_then(|j| j.error.as_deref()) {
		Some(error) => error.to_owned(),
		None => hint.to_owned(),
	};
	let ctl = actions(doc, prefs, sec, &stencil_i18n::tr!("prefs.agents.command_line_tool"), &hint);
	if let Some(job) = job.filter(|j| j.running()) {
		let span = doc.create(Tag::Span);
		doc.append(ctl, span);
		ui!(patch doc, span => <span class="pf-db-path">{job.step}</span>);
		return ctl;
	}
	if !matches!(agent.launch, Launch::Npm { .. }) {
		return ctl;
	}
	let installed = agent.installed.as_ref().map(|i| i.version.as_str());
	let current = installed.is_some() && installed == agent.version.as_deref();
	if !current {
		let label = if installed.is_some() {
			stencil_i18n::tr!("prefs.agents.update")
		} else {
			stencil_i18n::tr!("prefs.agents.install")
		};
		let id = agent.id.clone();
		let btn = doc.create(Tag::Button);
		doc.append(ctl, btn);
		ui!(patch doc, btn =>
			<button class="btn sm" on:click={move |doc: &mut Document, _| {
				let id = id.clone();
				crate::view::defer(doc, move |app| {
					app.session.agents.install(&id);
					super::refresh(app);
					app.render();
				});
			}}>{label}</button>
		);
	}
	if installed.is_some() {
		let id = agent.id.clone();
		let btn = doc.create(Tag::Button);
		doc.append(ctl, btn);
		ui!(patch doc, btn =>
			<button class="btn sm" on:click={move |doc: &mut Document, _| {
				let id = id.clone();
				crate::view::defer(doc, move |app| {
					app.session.agents.remove(&id);
					super::refresh(app);
					app.render();
				});
			}}>{stencil_i18n::tr!("prefs.agents.remove")}</button>
		);
	}
	ctl
}

/// Custom agents: the user's own ACP commands (desktop; wasm and iOS show
/// only Default). The Custom agents list editor.
#[cfg(desktop)]
fn custom_list(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &stencil_i18n::tr!("prefs.agents.custom_agents"));
	let ctl = actions(
		doc,
		prefs,
		sec,
		&stencil_i18n::tr!("prefs.agents.agents"),
		&stencil_i18n::tr!("prefs.agents.commands_that_speak_acp_over_stdio_environment"),
	);
	super::remote::place_key(doc, prefs, model, ctl, "agents.custom");
	let agents = host_agents(model).custom.clone();
	let mut claims = Claims { owns: vec![None; agents.len()] };
	let settings = &*host_agents(model);
	for (i, agent) in agents.iter().enumerate() {
		if settings.own_tools.contains(&agent.id) && claims.claimable(settings, i, &agent.id) {
			claims.owns[i] = Some(agent.id.clone());
		}
	}
	let claims = Rc::new(RefCell::new(claims));
	kit::EditableList::add(
		doc,
		ctl,
		Icon::Plus,
		&stencil_i18n::tr!("prefs.agents.add"),
		move |doc: &mut Document| {
			super::with_model(doc, prefs, |m| {
				let custom = &mut host_agents(m).custom;
				let id = (1..=custom.len() + 1)
					.map(|n| format!("agent-{n}"))
					.find(|id| !custom.iter().any(|a| a.id == *id))
					.unwrap_or_default();
				custom.push(CustomAgent {
					id,
					name: stencil_i18n::tr!("prefs.agents.my_agent").into_owned(),
					command: String::new(),
					args: Vec::new(),
					env: BTreeMap::new(),
				});
			});
			kit::refresh(doc, prefs);
			kit::save_with::<TernPrefsModel>(doc, prefs, At::Host);
		},
	);
	let list = kit::EditableList::mount(
		doc,
		sec,
		agents.len(),
		&stencil_i18n::tr!("prefs.agents.no_custom_agents"),
	);
	doc.add_class(list.root, "pf-db-list");
	for (i, agent) in agents.iter().enumerate() {
		let (claims_id, claims_remove) = (Rc::clone(&claims), Rc::clone(&claims));
		let row = list.row(doc, "pf-db-ft");
		let mut name = NodeId::default();
		let mut id = NodeId::default();
		let mut command = NodeId::default();
		let mut args = NodeId::default();
		let mut btns = NodeId::default();
		let box_el = doc.create(Tag::Div);
		doc.append(row, box_el);
		ui!(patch doc, box_el =>
			<div class="pf-db-ft-in">
				<input ref={&mut name} class="pf-in" placeholder={stencil_i18n::tr!("prefs.agents.name")} autocomplete="off" spellcheck="false"
					aria-label={stencil_i18n::tr!("prefs.agents.name")}
					on:input={move |doc: &mut Document, ev: &mut Event| {
						let v = doc.input_value(ev.current).to_owned();
						edit(doc, prefs, i, |a| a.name = v);
					}}/>
				<input ref={&mut id} class="pf-in" placeholder={stencil_i18n::tr!("prefs.agents.id")} autocomplete="off" spellcheck="false"
					aria-label={stencil_i18n::tr!("prefs.agents.id")}
					on:input={move |doc: &mut Document, ev: &mut Event| {
						let v = doc.input_value(ev.current).to_owned();
						let changed = super::with_model(doc, prefs, |m| {
							let Some(agent) = host_agents(m).custom.get_mut(i) else {
								return false;
							};
							agent.id = v;
							let agents = host_agents(m);
							claims_id.borrow_mut().follow_id(agents, i);
							true
						});
						if changed {
							kit::save_soon::<TernPrefsModel>(doc, prefs, At::Host);
						}
					}}/>
				<input ref={&mut command} class="pf-in mono" placeholder={stencil_i18n::tr!("prefs.agents.command")} autocomplete="off" spellcheck="false"
					aria-label={stencil_i18n::tr!("prefs.agents.command")}
					on:input={move |doc: &mut Document, ev: &mut Event| {
						let v = doc.input_value(ev.current).to_owned();
						edit(doc, prefs, i, |a| a.command = v);
					}}/>
				<input ref={&mut args} class="pf-in mono" placeholder={stencil_i18n::tr!("prefs.agents.arguments")} autocomplete="off" spellcheck="false"
					aria-label={stencil_i18n::tr!("prefs.agents.arguments")}
					on:input={move |doc: &mut Document, ev: &mut Event| {
						let v = split_args(doc.input_value(ev.current));
						edit(doc, prefs, i, |a| a.args = v);
					}}/>
				<div ref={&mut btns} class="pf-btns"/>
			</div>
		);
		kit::EditableList::action(
			doc,
			row,
			Icon::Trash,
			&stencil_i18n::tr!("prefs.agents.remove"),
			&stencil_i18n::tr!("prefs.agents.remove"),
			move |doc: &mut Document| {
				let removed = super::with_model(doc, prefs, |m| {
					let agents = host_agents(m);
					claims_remove.borrow_mut().remove(agents, i)
				});
				if removed {
					kit::refresh(doc, prefs);
					kit::save_with::<TernPrefsModel>(doc, prefs, At::Host);
				}
			},
		);
		let label_name = if agent.name.trim().is_empty() {
			stencil_i18n::tr!("prefs.agents.unnamed_agent")
		} else {
			std::borrow::Cow::Borrowed(agent.name.as_str())
		};
		let on = claims.borrow().owns[i].is_some();
		let claims = Rc::clone(&claims);
		own_tools_switch(doc, prefs, btns, &label_name, on, move |agents| {
			claims.borrow_mut().flip(agents, i)
		});
		doc.set_input_value(name, &agent.name);
		doc.set_input_value(id, &agent.id);
		doc.set_input_value(command, &agent.command);
		doc.set_input_value(args, &join_args(&agent.args));
	}
}

/// MCP servers: what agents' sessions get: Tern's own feedback tool, by a
/// switch, then the user's servers, each with its transport, the agents it
/// goes to and a switch (desktop).
#[cfg(desktop)]
fn mcp_list(doc: &mut Document, prefs: kit::Prefs, model: &mut TernPrefsModel) {
	let sec = section(doc, prefs, &stencil_i18n::tr!("prefs.agents.mcp_servers"));
	switch(
		doc,
		prefs,
		model,
		sec,
		&stencil_i18n::tr!("prefs.agents.draft_feedback"),
		&stencil_i18n::tr!("prefs.agents.draft_feedback_hint"),
		|s| s.agents.drafts_feedback(),
		|s, v| s.agents.feedback_mcp = Some(v),
	);
	let ctl = actions(
		doc,
		prefs,
		sec,
		&stencil_i18n::tr!("prefs.agents.servers"),
		&stencil_i18n::tr!("prefs.agents.tools_agents_get_in_tern_s_chat", syntax = "${VAR}"),
	);
	super::remote::place_key(doc, prefs, model, ctl, "agents.mcp");
	let servers = host_agents(model).mcp.clone();
	let catalog: Rc<[(String, String)]> = model
		.agents_list
		.iter()
		.map(|agent| (agent.id.clone(), agent.name.clone()))
		.collect::<Vec<_>>()
		.into();
	kit::EditableList::add(
		doc,
		ctl,
		Icon::Plus,
		&stencil_i18n::tr!("prefs.agents.add"),
		move |doc: &mut Document| {
			super::with_model(doc, prefs, |m| {
				let mcp = &mut host_agents(m).mcp;
				let name = (1..=mcp.len() + 1)
					.map(|n| format!("server-{n}"))
					.find(|name| !mcp.iter().any(|s| s.name == *name))
					.unwrap_or_default();
				mcp.push(McpServer {
					name,
					enabled: true,
					agents: Vec::new(),
					transport: McpTransport::Stdio {
						command: String::new(),
						args:    Vec::new(),
						env:     BTreeMap::new(),
					},
				});
			});
			kit::refresh(doc, prefs);
			kit::save_with::<TernPrefsModel>(doc, prefs, At::Host);
		},
	);
	let list = kit::EditableList::mount(
		doc,
		sec,
		servers.len(),
		&stencil_i18n::tr!("prefs.agents.no_mcp_servers"),
	);
	doc.add_class(list.root, "pf-db-list");
	for (i, server) in servers.iter().enumerate() {
		let on = server.enabled;
		let row = list.row(doc, "pf-db-ft");
		let mut fields = NodeId::default();
		let mut name = NodeId::default();
		let box_el = doc.create(Tag::Div);
		doc.append(row, box_el);
		ui!(patch doc, box_el =>
			<div ref={&mut fields} class="pf-db-ft-in">
				<input ref={&mut name} class="pf-in" placeholder={stencil_i18n::tr!("prefs.agents.name")} autocomplete="off" spellcheck="false"
					aria-label={stencil_i18n::tr!("prefs.agents.name")}
					on:input={move |doc: &mut Document, ev: &mut Event| {
						let v = doc.input_value(ev.current).to_owned();
						edit_mcp(doc, prefs, i, |s| s.name = v);
					}}/>
			</div>
		);
		kit::EditableList::action(
			doc,
			row,
			Icon::Trash,
			&stencil_i18n::tr!("prefs.agents.remove"),
			&stencil_i18n::tr!("prefs.agents.remove"),
			move |doc: &mut Document| {
				let removed = super::with_model(doc, prefs, |m| {
					let mcp = &mut host_agents(m).mcp;
					if i < mcp.len() {
						mcp.remove(i);
						true
					} else {
						false
					}
				});
				if removed {
					kit::refresh(doc, prefs);
					kit::save_with::<TernPrefsModel>(doc, prefs, At::Host);
				}
			},
		);
		doc.set_input_value(name, &server.name);
		match &server.transport {
			McpTransport::Stdio { command, args, .. } => {
				let cmd_input = doc.create(Tag::Input);
				doc.append(fields, cmd_input);
				ui!(patch doc, cmd_input =>
					<input class="pf-in mono" placeholder={stencil_i18n::tr!("prefs.agents.command")} autocomplete="off" spellcheck="false"
						aria-label={stencil_i18n::tr!("prefs.agents.command")}
						on:input={move |doc: &mut Document, ev: &mut Event| {
							let v = doc.input_value(ev.current).to_owned();
							edit_mcp(doc, prefs, i, |s| {
								if let McpTransport::Stdio { command, .. } = &mut s.transport {
									*command = v;
								}
							});
						}}/>
				);
				doc.set_input_value(cmd_input, command);
				let args_input = doc.create(Tag::Input);
				doc.append(fields, args_input);
				ui!(patch doc, args_input =>
					<input class="pf-in mono" placeholder={stencil_i18n::tr!("prefs.agents.arguments")} autocomplete="off" spellcheck="false"
						aria-label={stencil_i18n::tr!("prefs.agents.arguments")}
						on:input={move |doc: &mut Document, ev: &mut Event| {
							let v = split_args(doc.input_value(ev.current));
							edit_mcp(doc, prefs, i, |s| {
								if let McpTransport::Stdio { args, .. } = &mut s.transport {
									*args = v;
								}
							});
						}}/>
				);
				doc.set_input_value(args_input, &join_args(args));
			},
			McpTransport::Http { url, .. } | McpTransport::Sse { url, .. } => {
				let url_input = doc.create(Tag::Input);
				doc.append(fields, url_input);
				ui!(patch doc, url_input =>
					<input class="pf-in" placeholder="https://…" autocomplete="off" spellcheck="false"
						aria-label={stencil_i18n::tr!("prefs.agents.url")}
						on:input={move |doc: &mut Document, ev: &mut Event| {
							let v = doc.input_value(ev.current).to_owned();
							edit_mcp(doc, prefs, i, |s| {
								if let McpTransport::Http { url, .. } | McpTransport::Sse { url, .. } =
									&mut s.transport
								{
									*url = v;
								}
							});
						}}/>
				);
				doc.set_input_value(url_input, url);
			},
		}
		let transport_text = transport_name(server.transport.label());
		let who = served(&server.agents, &catalog);
		let mut transport = NodeId::default();
		let mut agents_btn = NodeId::default();
		let btns = doc.create(Tag::Div);
		doc.append(fields, btns);
		ui!(patch doc, btns =>
			<div class="pf-btns">
				<button ref={&mut transport} class="btn sm pf-pick" aria-label={stencil_i18n::tr!("prefs.agents.transport")} aria-haspopup="menu">
					<span class="v">{transport_text}</span><i:chev/>
				</button>
				<button ref={&mut agents_btn} class="btn sm pf-pick" aria-label={stencil_i18n::tr!("prefs.agents.agents")} aria-haspopup="menu">
					<span class="v">{who}</span><i:chev/>
				</button>
			</div>
		);
		let sw = doc.mount_component::<Switch>(
			btns,
			Switch::default()
				.checked(on)
				.aria_label(stencil_i18n::tr!("prefs.agents.enabled"))
				.title(stencil_i18n::tr!("prefs.agents.enabled")),
		);
		doc.on_action::<SwitchAction>(sw, move |doc, SwitchAction::Changed(now)| {
			let updated = super::with_model(doc, prefs, |m| {
				let Some(server) = host_agents(m).mcp.get_mut(i) else {
					return false;
				};
				server.enabled = *now;
				true
			});
			if updated {
				kit::save_with::<TernPrefsModel>(doc, prefs, At::Host);
			}
			true
		});
		doc.on(transport, EventKind::Click, move |doc: &mut Document, ev: &mut Event| {
			let anchor = ev.current;
			let Some(current) = super::with_model(doc, prefs, |m| {
				host_agents(m).mcp.get(i).map(|s| s.transport.label())
			}) else {
				return;
			};
			let items: Vec<MenuItem> = ["stdio", "http", "sse"]
				.into_iter()
				.map(|label| {
					let item = MenuItem::new(transport_name(label));
					let item = if label == current {
						item.lead(Icon::Check)
					} else {
						item
					};
					item.on_click(move |doc: &mut Document| {
						super::with_model(doc, prefs, |m| {
							if let Some(server) = host_agents(m).mcp.get_mut(i) {
								server.transport = retransport(&server.transport, label);
							}
						});
						kit::refresh(doc, prefs);
						kit::save_with::<TernPrefsModel>(doc, prefs, At::Host);
					})
				})
				.collect();
			crate::view::defer(doc, move |app| {
				menus::toggle_below(app, anchor, items);
			});
		});
		let catalog = Rc::clone(&catalog);
		doc.on(agents_btn, EventKind::Click, move |doc: &mut Document, ev: &mut Event| {
			let anchor = ev.current;
			let Some(listed) =
				super::with_model(doc, prefs, |m| host_agents(m).mcp.get(i).map(|s| s.agents.clone()))
			else {
				return;
			};
			let all = MenuItem::new(stencil_i18n::tr!("prefs.agents.all_agents"));
			let all = if listed.is_empty() {
				all.lead(Icon::Check)
			} else {
				all
			};
			let mut items = vec![all.on_click(move |doc: &mut Document| {
				super::with_model(doc, prefs, |m| {
					if let Some(server) = host_agents(m).mcp.get_mut(i) {
						server.agents.clear();
					}
				});
				kit::refresh(doc, prefs);
				kit::save_with::<TernPrefsModel>(doc, prefs, At::Host);
			})];
			// The catalog's agents, then ids it no longer has, so they can go.
			let unknown = listed
				.iter()
				.filter(|id| !catalog.iter().any(|(known, _)| known == *id))
				.map(|id| (id.clone(), id.clone()));
			let choices: Vec<(String, String)> = catalog.iter().cloned().chain(unknown).collect();
			for (id, name) in choices {
				let item = MenuItem::new(name);
				let item = if listed.contains(&id) {
					item.lead(Icon::Check)
				} else {
					item
				};
				items.push(item.on_click(move |doc: &mut Document| {
					super::with_model(doc, prefs, |m| {
						if let Some(server) = host_agents(m).mcp.get_mut(i) {
							toggle_agent(&mut server.agents, &id);
						}
					});
					kit::refresh(doc, prefs);
					kit::save_with::<TernPrefsModel>(doc, prefs, At::Host);
				}));
			}
			crate::view::defer(doc, move |app| {
				menus::toggle_below(app, anchor, items);
			});
		});
	}
}

/// Changes MCP server `i` with `f`, saving shortly after.
#[cfg(desktop)]
fn edit_mcp(doc: &mut Document, prefs: kit::Prefs, i: usize, f: impl FnOnce(&mut McpServer)) {
	let changed = super::with_model(doc, prefs, |m| {
		if let Some(server) = host_agents(m).mcp.get_mut(i) {
			f(server);
			true
		} else {
			false
		}
	});
	if changed {
		kit::save_soon::<TernPrefsModel>(doc, prefs, At::Host);
	}
}

/// `transport` changed to the one `label` names (`stdio`, `http`, `sse`):
/// HTTP and SSE trade their URL and headers, stdio starts blank (and stays
/// as it is when it already was).
fn retransport(transport: &McpTransport, label: &str) -> McpTransport {
	let (url, headers) = match transport {
		McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
			(url.clone(), headers.clone())
		},
		McpTransport::Stdio { .. } => (String::new(), BTreeMap::new()),
	};
	match (label, transport) {
		("http", _) => McpTransport::Http { url, headers },
		("sse", _) => McpTransport::Sse { url, headers },
		(_, McpTransport::Stdio { .. }) => transport.clone(),
		_ => McpTransport::Stdio {
			command: String::new(),
			args:    Vec::new(),
			env:     BTreeMap::new(),
		},
	}
}

/// What the transport `label` names reads as on the page.
#[cfg(desktop)]
fn transport_name(label: &str) -> &'static str {
	match label {
		"http" => "HTTP",
		"sse" => "SSE",
		_ => "Stdio",
	}
}

/// Which agents a server goes to, by name from `catalog` (id, name).
#[cfg(desktop)]
fn served(agents: &[String], catalog: &[(String, String)]) -> String {
	if agents.is_empty() {
		return stencil_i18n::tr!("prefs.agents.all_agents").into_owned();
	}
	agents
		.iter()
		.map(|id| {
			catalog
				.iter()
				.find(|(known, _)| known == id)
				.map_or(id.as_str(), |(_, name)| name.as_str())
		})
		.collect::<Vec<_>>()
		.join(", ")
}

/// Adds agent `id` to `agents`, or takes it out when it is there.
#[cfg(desktop)]
fn toggle_agent(agents: &mut Vec<String>, id: &str) {
	if let Some(at) = agents.iter().position(|listed| listed == id) {
		agents.remove(at);
	} else {
		agents.push(id.to_owned());
	}
}

/// The `own_tools` entries the Custom agents rows hold, shared by the rows
/// so one row never claims an id another still holds while it is retyped.
#[cfg(desktop)]
struct Claims {
	/// Each row's own `own_tools` entry (the id it last settled on, when it
	/// uses its own tools), by row.
	owns: Vec<Option<String>>,
}

#[cfg(desktop)]
impl Claims {
	/// Whether custom agent `i` of `agents` may go by `id`: valid, and no
	/// built-in's, other custom agent's or other row's entry.
	fn claimable(&self, agents: &AgentSettings, i: usize, id: &str) -> bool {
		agents.custom_id_free(i, id)
			&& !self
				.owns
				.iter()
				.enumerate()
				.any(|(row, own)| row != i && own.as_deref() == Some(id))
	}

	/// Moves custom agent `i`'s entry to the id now typed into its row, once
	/// that id is [`Claims::claimable`]: a half-typed id that is another
	/// agent's (`codex` on the way to `codex-local`) or no id at all leaves
	/// the entry where it is, and never claims or renames another agent's.
	/// Whether `own_tools` changed.
	fn follow_id(&mut self, agents: &mut AgentSettings, i: usize) -> bool {
		let (Some(Some(entry)), Some(typed)) =
			(self.owns.get(i), agents.custom.get(i).map(|a| a.id.as_str()))
		else {
			return false;
		};
		if entry == typed || !self.claimable(agents, i, typed) {
			return false;
		}
		if !agents.own_tools.iter().any(|listed| listed == entry) {
			// Taken out elsewhere (settings.json): the row no longer has one.
			self.owns[i] = None;
			return false;
		}
		let typed = typed.to_owned();
		rename_agent(&mut agents.own_tools, entry, &typed);
		self.owns[i] = Some(typed);
		true
	}

	/// Flips custom agent `i`'s own tools: takes out its entry, or lists it
	/// under its id when that is [`Claims::claimable`] (else it can't flip).
	/// Whether it is on now.
	fn flip(&mut self, agents: &mut AgentSettings, i: usize) -> Option<bool> {
		if let Some(entry) = self.owns.get_mut(i)?.take() {
			agents.own_tools.retain(|listed| *listed != entry);
			return Some(false);
		}
		let id = agents.custom.get(i)?.id.clone();
		if !self.claimable(agents, i, &id) {
			return None;
		}
		if !agents.own_tools.contains(&id) {
			agents.own_tools.push(id.clone());
		}
		self.owns[i] = Some(id);
		Some(true)
	}

	/// Removes custom agent `i` and its own entry, never what its half-typed
	/// id names (another agent's, maybe). Whether there was one to remove.
	fn remove(&mut self, agents: &mut AgentSettings, i: usize) -> bool {
		if i >= agents.custom.len() || i >= self.owns.len() {
			return false;
		}
		agents.custom.remove(i);
		if let Some(entry) = self.owns.remove(i) {
			agents.own_tools.retain(|listed| *listed != entry);
		}
		true
	}
}

/// Renames agent `old` in `agents` to `new`, if it is there (and `new` isn't
/// already).
#[cfg(desktop)]
fn rename_agent(agents: &mut Vec<String>, old: &str, new: &str) {
	let Some(at) = agents.iter().position(|listed| listed == old) else {
		return;
	};
	if agents.iter().any(|listed| listed == new) {
		agents.remove(at);
	} else {
		new.clone_into(&mut agents[at]);
	}
}

/// Changes custom agent `i` with `f`, saving shortly after.
#[cfg(desktop)]
fn edit(doc: &mut Document, prefs: kit::Prefs, i: usize, f: impl FnOnce(&mut CustomAgent)) {
	let changed = super::with_model(doc, prefs, |m| {
		if let Some(agent) = host_agents(m).custom.get_mut(i) {
			f(agent);
			true
		} else {
			false
		}
	});
	if changed {
		kit::save_soon::<TernPrefsModel>(doc, prefs, At::Host);
	}
}

/// `typed` split on whitespace, `"…"` keeping what it holds as one
/// argument.
#[cfg(desktop)]
fn split_args(typed: &str) -> Vec<String> {
	let mut args = Vec::new();
	let mut arg = String::new();
	let mut quoted = false;
	let mut started = false;
	for c in typed.chars() {
		match c {
			'"' => {
				quoted = !quoted;
				started = true;
			},
			c if c.is_whitespace() && !quoted => {
				if started {
					args.push(std::mem::take(&mut arg));
					started = false;
				}
			},
			c => {
				arg.push(c);
				started = true;
			},
		}
	}
	if started {
		args.push(arg);
	}
	args
}

/// `args` as [`split_args`] reads them back.
#[cfg(desktop)]
fn join_args(args: &[String]) -> String {
	args
		.iter()
		.map(|a| {
			if a.is_empty() || a.chars().any(char::is_whitespace) {
				format!("\"{a}\"")
			} else {
				a.clone()
			}
		})
		.collect::<Vec<_>>()
		.join(" ")
}

#[cfg(all(test, desktop))]
mod tests {
	use super::*;

	#[cfg(desktop)]
	#[test]
	fn a_slow_device_scan_survives_reopening_and_keeps_the_saved_choices() {
		use std::time::{Duration, Instant};

		use crate::{
			session::Session,
			settings::Settings,
			view::{Tern, prefs},
		};

		let settings = Settings {
			agent_command: "my-agent --interactive".into(),
			live_input: "mic-id".into(),
			live_output: "unplugged".into(),
			..Settings::default()
		};
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		let kit = app.prefs.kit;
		let (wake, wakes) = flume::unbounded();
		app.ui.set_work_wake(stencil_thread::Wake::Channel(wake));
		let (release, wait) = flume::bounded(1);
		let discover = move || {
			wait
				.recv_timeout(Duration::from_secs(10))
				.expect("settings stayed responsive");
			let mic = AudioDevice {
				id:         "mic-id".into(),
				name:       "Studio mic".into(),
				is_default: false,
			};
			let other = AudioDevice {
				id:         "other".into(),
				name:       "USB mic".into(),
				is_default: false,
			};
			[vec![mic, other], Vec::new()]
		};
		app.prefs
			.model
			.borrow_mut()
			.voice
			.start(&mut app.ui, kit, discover);

		let text = |app: &Tern| app.ui.text_content(kit.target(&app.ui));
		prefs::open(&mut app, Some(prefs::Page::Agents));
		assert!(!text(&app).contains("mic-id"));
		prefs::close(&mut app);
		prefs::open(&mut app, Some(prefs::Page::Agents));
		assert!(!text(&app).contains("unplugged"));
		let field = app
			.ui
			.query_all_in(kit.target(&app.ui), "input")
			.unwrap()
			.into_iter()
			.find(|&n| app.ui.input_value(n) == "my-agent --interactive")
			.expect("custom agent command");
		app.ui.focus(field);
		assert_eq!(app.ui.focused(), Some(field));
		let mic = app
			.ui
			.parent(app.prefs.model.borrow().voice.labels[0])
			.unwrap();
		release.send(()).unwrap();

		let deadline = Instant::now() + Duration::from_secs(5);
		while !text(&app).contains("Studio mic") {
			wakes.recv_deadline(deadline).expect("device list arrived");
			app.ui.drain_work();
		}
		assert!(app.ui.contains(field));
		assert_eq!(app.ui.focused(), Some(field));
		assert!(text(&app).contains("unplugged"));
		assert_eq!(app.session.settings.live_input, "mic-id");
		assert_eq!(app.session.settings.live_output, "unplugged");
		app.ui.click(mic);
		app.drain_deferred();
		assert!(menus::is_open(&app));
		assert!(app.ui.text_content(app.ui.root()).contains("USB mic"));
	}

	#[cfg(desktop)]
	#[test]
	fn only_a_search_showing_live_voice_requests_devices() {
		use crate::{
			session::Session,
			settings::Settings,
			view::{Tern, prefs},
		};

		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		prefs::open(&mut app, Some(prefs::Page::General));
		let kit = app.prefs.kit;
		kit::set_query(&mut app.ui, kit, "unrelated-query-123");
		stencil_window::update(&mut app, 0.0);
		assert!(app.prefs.model.borrow().voice.scan == Scan::Idle);
		kit::set_query(&mut app.ui, kit, &stencil_i18n::tr!("prefs.agents.live_microphone"));
		stencil_window::update(&mut app, 0.0);
		assert!(app.prefs.model.borrow().voice.scan != Scan::Idle);
	}

	#[test]
	fn a_browser_can_change_how_panes_wake_without_editing_the_host() {
		use crate::{session::Session, settings::Settings, view::Tern};

		for enabled in [false, true] {
			let mut settings = Settings::default();
			settings.hibernate.enabled = enabled;
			settings.hibernate.wake_on_type = false;
			let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
			let prefs = app.prefs.kit;
			{
				let mut model = app.prefs.model.borrow_mut();
				model.settings.clone_from(&app.session.settings);
				hibernation(&mut app.ui, prefs, &mut model, true);
			}
			let page = prefs.target(&app.ui);
			let rows = app.ui.query_all_in(page, ".pf-row").unwrap();
			let [typing, focus] = rows.as_slice() else {
				panic!("expected only the viewer settings")
			};
			for row in [typing, focus] {
				let toggle = app.ui.query_all_in(*row, "[role=switch]").unwrap()[0];
				app.ui.click(toggle);
				app.drain_deferred();
			}
			assert!(app.session.settings.hibernate.wake_on_type);
			assert!(app.session.settings.hibernate.wake_on_focus);
			assert_eq!(app.session.settings.hibernate.enabled, enabled);
		}
	}

	#[test]
	fn hibernation_follows_the_focused_tabs_host() {
		use crate::{
			daemon::remote::Service,
			session::Session,
			settings::Settings,
			view::{Tern, prefs},
		};

		#[cfg(windows)]
		stencil_platform::set_app_identity(<Tern as stencil_window::App>::identity());
		let mut settings = Settings::default();
		settings.hibernate.enabled = true;
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		prefs::open(&mut app, Some(prefs::Page::Agents));
		let shown = |app: &Tern, expected: bool| {
			let text = app.ui.text_content(app.prefs.kit.target(&app.ui));
			assert!(text.contains(stencil_i18n::tr!("prefs.agents.notifications").as_ref()));
			for label in [
				stencil_i18n::tr!("prefs.agents.hibernation"),
				stencil_i18n::tr!("prefs.agents.hibernate_enabled"),
			] {
				assert_eq!(text.contains(label.as_ref()), expected, "{label}");
			}
		};
		let local = cfg!(any(target_os = "macos", target_os = "linux"));
		shown(&app, local);

		let host = app.session.stage_host("me@devbox").unwrap();
		app.session.new_space_on(host, None);
		for (target, expected) in
			[("linux-musl-x86_64", true), ("windows-arm64", false), ("macos-arm64", true), ("", false)]
		{
			app.session
				.set_host_service(host, Service { target: target.into(), ..Service::default() });
			app.render();
			shown(&app, expected);
		}
	}

	#[test]
	fn arguments_split_on_whitespace_keeping_quoted_runs() {
		let args = split_args(r#"--acp  --dir "my folder" "" x"#);
		assert_eq!(args, ["--acp", "--dir", "my folder", "", "x"]);
		assert_eq!(split_args(&join_args(&args)), args);
	}

	#[test]
	fn mcp_transport_changes_keep_what_carries_over() {
		let headers = BTreeMap::from([(
			stencil_i18n::tr!("prefs.agents.authorization").into_owned(),
			stencil_i18n::tr!("prefs.agents.bearer_x").into_owned(),
		)]);
		let http =
			McpTransport::Http { url: "https://a.example/mcp".into(), headers: headers.clone() };
		assert_eq!(retransport(&http, "sse"), McpTransport::Sse {
			url: "https://a.example/mcp".into(),
			headers
		});
		let blank = McpTransport::Stdio {
			command: String::new(),
			args:    Vec::new(),
			env:     BTreeMap::new(),
		};
		assert_eq!(retransport(&http, "stdio"), blank);
		let stdio = McpTransport::Stdio {
			command: "npx".into(),
			args:    vec!["-y".into()],
			env:     BTreeMap::new(),
		};
		assert_eq!(retransport(&stdio, "stdio"), stdio);
		assert_eq!(retransport(&stdio, "http"), McpTransport::Http {
			url:     String::new(),
			headers: BTreeMap::new(),
		});
	}

	#[test]
	fn mcp_agents_toggle_and_read_by_name() {
		let catalog =
			[(String::from("claude"), stencil_i18n::tr!("prefs.agents.claude_code").into_owned())];
		let mut agents = Vec::new();
		assert_eq!(served(&agents, &catalog), "All agents");
		toggle_agent(&mut agents, "claude");
		toggle_agent(&mut agents, "gone");
		assert_eq!(served(&agents, &catalog), "Claude Code, gone");
		toggle_agent(&mut agents, "claude");
		assert_eq!(agents, ["gone"]);
	}

	fn custom(id: &str) -> CustomAgent {
		CustomAgent {
			id:      id.into(),
			name:    stencil_i18n::tr!("prefs.agents.mine").into_owned(),
			command: String::from("mine-acp"),
			args:    Vec::new(),
			env:     BTreeMap::new(),
		}
	}

	/// The rows' claims, row `i` holding `owns[i]`.
	fn claims(owns: &[Option<&str>]) -> Claims {
		Claims { owns: owns.iter().map(|own| own.map(str::to_owned)).collect() }
	}

	/// Types `id` into custom agent `i`'s Id field a key at a time after
	/// clearing it, as its row's handler sees it.
	fn type_id(settings: &mut AgentSettings, claims: &mut Claims, i: usize, id: &str) {
		for end in 0..=id.len() {
			id[..end].clone_into(&mut settings.custom[i].id);
			claims.follow_id(settings, i);
		}
	}

	#[test]
	fn typing_a_custom_id_through_a_built_in_one_leaves_its_tools_alone() {
		// Codex uses its own tools; a new custom agent doesn't.
		let mut settings = AgentSettings {
			custom: vec![custom("agent-1")],
			own_tools: vec!["codex".into()],
			..AgentSettings::default()
		};
		let mut claims = claims(&[None]);
		type_id(&mut settings, &mut claims, 0, "codex-local");
		assert_eq!(settings.own_tools, ["codex"]);
		assert_eq!(claims.owns, [None]);
	}

	#[test]
	fn a_custom_agents_own_tools_follow_its_settled_ids_only() {
		let mut settings = AgentSettings {
			custom: vec![custom("mine"), custom("other")],
			own_tools: vec!["codex".into(), "mine".into()],
			..AgentSettings::default()
		};
		let before = discrete(&settings);
		let mut claims = claims(&[Some("mine"), None]);
		// Through no id and a built-in's, the entry stays under the last free
		// one.
		type_id(&mut settings, &mut claims, 0, "codex-local");
		assert_eq!(settings.own_tools, ["codex", "codex-local"]);
		assert_eq!(claims.owns[0].as_deref(), Some("codex-local"));
		// Never another custom agent's id.
		type_id(&mut settings, &mut claims, 0, "other");
		assert_eq!(settings.own_tools, ["codex", "othe"]);
		// Its switch flips only its own entry; a taken id can't turn it on.
		assert_eq!(claims.flip(&mut settings, 0), Some(false));
		assert_eq!(settings.own_tools, ["codex"]);
		assert_eq!(claims.owns[0], None);
		assert_eq!(claims.flip(&mut settings, 0), None);
		settings.custom[0].id = "mine".into();
		assert_eq!(claims.flip(&mut settings, 0), Some(true));
		assert_eq!(settings.own_tools, ["codex", "mine"]);
		assert_eq!(claims.owns[0].as_deref(), Some("mine"));
		// The ids typed never rebuild the page.
		assert_eq!(discrete(&settings), before);
	}

	#[test]
	fn a_row_never_takes_the_entry_another_row_holds_while_retyped() {
		let mut settings = AgentSettings {
			custom: vec![custom("alpha"), custom("beta")],
			own_tools: vec!["alpha".into(), "beta".into()],
			..AgentSettings::default()
		};
		let mut claims = claims(&[Some("alpha"), Some("beta")]);
		// Alpha's id is cleared: its entry stays put.
		type_id(&mut settings, &mut claims, 0, "");
		// Beta can't settle on the id alpha's entry still holds.
		type_id(&mut settings, &mut claims, 1, "alpha");
		assert_eq!(claims.owns[1].as_deref(), Some("alph"));
		// Alpha moving on leaves beta's entry, and frees the id.
		type_id(&mut settings, &mut claims, 0, "gamma");
		assert_eq!(settings.own_tools, ["gamma", "alph"]);
		type_id(&mut settings, &mut claims, 1, "alpha");
		assert_eq!(settings.own_tools, ["gamma", "alpha"]);
		// Removing a row takes out its entry only.
		assert!(claims.remove(&mut settings, 0));
		assert_eq!(settings.own_tools, ["alpha"]);
		assert_eq!(claims.owns, [Some("alpha".to_owned())]);
	}

	#[test]
	fn renaming_onto_a_listed_id_lists_it_once() {
		let mut agents = vec![String::from("codex"), String::from("mine2")];
		rename_agent(&mut agents, "mine2", "codex");
		assert_eq!(agents, ["codex"]);
		rename_agent(&mut agents, "absent", "x");
		assert_eq!(agents, ["codex"]);
	}
}
