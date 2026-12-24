//! Rendering the whole view: the transcript, the dock and the overlays.

use stencil_acp::{acp, ext::legacy};
use tern_sdk::{View, ui};

use super::{App, DIALOG_ID, INPUT_ID, Ui};
use crate::{
	config::{choices, current_name, select_of},
	transcript::now_ms,
	view::{Context, dock},
};

/// The legacy state's current model, by name when listed.
pub(super) fn legacy_current(models: &legacy::Models) -> &str {
	models
		.available
		.iter()
		.find(|m| m.id == models.current)
		.map_or(models.current.as_str(), |m| m.name.as_str())
}

/// The composer's placeholder: the session's title (italic in smart quotes, as
/// omp draws it) once named, else the agent's ask hint.
pub(super) fn placeholder(title: Option<&str>, agent: &str) -> ui::Text {
	match title.map(str::trim).filter(|t| !t.is_empty()) {
		Some(title) => ui::span(format!("“{title}”")).style("em").into(),
		None => stencil_i18n::tr!("app_render.ask_commands_files", agent = agent).into(),
	}
}

impl App {
	/// The active model's name, when the session reports one.
	pub(super) fn active_model(&self) -> Option<&str> {
		match select_of(&self.transcript.session.config, &acp::SessionConfigOptionCategory::Model) {
			Some((_, s)) => current_name(s),
			None => self.session.legacy.as_ref().map(legacy_current),
		}
	}

	/// Uploads what the open subagent looked at. The loop comes back for the
	/// rest, taking keys and the agent's events in between.
	fn show_pictures(&mut self, ui: &mut Ui) {
		if let Some((call, _)) = &self.screen.child
			&& self
				.transcript
				.show_pictures(call, &mut |bytes, mime| ui.blob(bytes, mime))
		{
			self.screen.dirty = true;
			self.wake().wake();
		}
	}

	/// Renders the whole view (only while the surface is open) and moves
	/// the caret to the field that should hold it.
	pub(super) fn render(&mut self, ui: &mut Ui) {
		self.screen.dirty = false;
		if !ui.tern.is_open(ui.sf) {
			return;
		}
		self.show_pictures(ui);
		let child = self
			.screen
			.child
			.as_ref()
			.and_then(|(id, _)| self.transcript.observed().find(|a| a.tool.id == *id));
		if child.is_none() {
			self.screen.child = None;
		}
		let modal = self.overlays.modal() || child.is_some();
		if modal {
			self.draft.completion.dismiss();
		} else {
			let commands = self.all_commands();
			self.draft.completion.update(
				&self.draft.composer,
				&commands,
				&self.transcript.session.commands,
				&mut self.draft.files,
				&self.launch.cwd,
			);
		}
		let now = now_ms();
		let client = self.agent.client.as_ref();
		let terminal = |id: &str| {
			client
				.and_then(|c| c.terminal(id))
				.map(|t| (t.output.to_owned(), t.exit, t.running))
		};
		let version = if self.agent.version.is_empty() {
			self.launch.agent.version.clone().unwrap_or_default()
		} else {
			self.agent.version.clone()
		};
		let cx = Context {
			cwd: &self.launch.cwd,
			now,
			terminal: &terminal,
			name: &self.launch.agent.name,
			version: &version,
			logo: self.screen.logo.as_ref().map(|(_, id)| id.as_str()),
		};
		let main = match (child, &mut self.screen.child) {
			(Some(child), Some((_, cache))) => cache.child_nodes(child, &cx),
			_ => self.screen.main.nodes(&self.transcript, &cx),
		};
		let age = self.prompts.turn.as_mut().map(|turn| {
			*turn
				.age
				.get_or_insert_with(|| i64::try_from(turn.started.elapsed().as_millis()).unwrap_or(0))
		});
		let config = &self.transcript.session.config;
		let model = self.active_model().unwrap_or(&self.launch.agent.name);
		let effort = select_of(config, &acp::SessionConfigOptionCategory::ThoughtLevel)
			.and_then(|(_, s)| current_name(s));
		let mode = match self
			.session
			.modes
			.as_ref()
			.filter(|m| m.available_modes.len() > 1)
		{
			Some(modes) => {
				let current = self.transcript.session.mode.as_deref();
				modes
					.available_modes
					.iter()
					.find(|m| Some(&*m.id.0) == current)
					.map(|m| m.name.as_str())
			},
			None => select_of(config, &acp::SessionConfigOptionCategory::Mode)
				.filter(|(_, s)| choices(s).len() > 1)
				.and_then(|(_, s)| current_name(s)),
		};
		let label = self.transcript.working().map_or_else(
			|| {
				if self.prompts.turn.as_ref().is_some_and(|turn| turn.stopping) {
					stencil_i18n::tr!("app_render.stopping")
				} else {
					stencil_i18n::tr!("app_render.working")
				}
			},
			std::borrow::Cow::Borrowed,
		);
		let usage = self.transcript.session.usage.as_ref();
		let readonly =
			self.agent.client.is_none() || self.sign_in.signed_out || self.agent.install.is_some();
		let placeholder =
			placeholder(self.transcript.session.title.as_deref(), self.launch.agent.name.as_str());
		let ghost = if modal {
			String::new()
		} else {
			self.draft.completion.ghost(&self.draft.composer)
		};
		let dock = dock::nodes(
			&dock::Dock {
				composer: &self.draft.composer,
				placeholder,
				sendable: self.session.id.is_some() && !readonly,
				readonly,
				busy: age.map(|age| dock::Busy { label: &label, age }),
				queued: &self.prompts.queue,
				steering: self
					.prompts
					.steering
					.as_ref()
					.map(|s| s.prompt.text.as_str()),
				account: self.sign_in.account.as_ref(),
				transcript: &self.transcript,
				limits: self.limits(),
				tray: ui.tern.caps().has_feature("tray"),
				child,
				now,
				model,
				effort,
				mode,
				context: usage.map(|u| (u.used, u.size)),
				cost: usage.and_then(|u| u.cost.as_ref()),
				ghost: &ghost,
				folded: child.is_none() && self.overlays.folded(),
			},
			self.overlays.dialog(DIALOG_ID),
		);
		let mut layer = self.overlays.nodes();
		if !modal && let Some(node) = self.draft.completion.node(INPUT_ID) {
			layer.push(node);
		}
		let mut dock = tern_sdk::ui::Node::from(dock);
		if let Some(snapshot) = &self.agent.quota.snapshot {
			dock = dock.prop(crate::quota::PROP, snapshot);
		}
		let view = View::new().main(main).dock(dock).layer(layer);
		if let Err(err) = ui.tern.render(ui.sf, view) {
			tracing::warn!(%err, "rendering the chat failed");
			return;
		}
		let focus = self
			.overlays
			.focus(INPUT_ID, DIALOG_ID)
			.filter(|id| child.is_none() || id != INPUT_ID);
		if focus != ui.focus {
			if let Err(err) = ui.tern.focus(ui.sf, focus.as_deref()) {
				tracing::warn!(%err, "moving the caret failed");
			}
			ui.focus = focus;
		}
	}
}
