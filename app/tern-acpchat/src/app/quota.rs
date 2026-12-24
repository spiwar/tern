//! Bind readings to their source before publishing the dock.

use serde_json::json;
use stencil_acp::{
	catalog::Source,
	ext::{self, LimitStatus, QuotaStatus},
};

use super::{
	App,
	requests::{Pending, Request},
};
use crate::{
	agy,
	quota::{Meter, Snapshot},
	transcript::{Limits, now_ms},
};

impl App {
	/// Drops the limits of an account the agent is no longer signed in to,
	/// and the readings of it still on their way.
	pub(super) fn drop_quota(&mut self) {
		self.transcript.session.limits = Limits::default();
		self.forget(|p| matches!(p, Pending::QuotaStatus));
		self.agent.quota.limits = None;
		self.agent.quota.snapshot = None;
		self.agent.quota.agy.discard();
	}

	/// Asks for the account's limits. The agent reads them through a live
	/// session, so it has a full snapshot only once one exists.
	pub(super) fn ask_quota(&mut self) {
		if self.agent.quota.supported {
			self.send(Request {
				what:   Pending::QuotaStatus,
				method: ext::QUOTA_STATUS,
				params: json!({}),
			});
		} else {
			self.refresh_agy(true);
		}
	}

	pub(super) fn read_quota(&mut self, status: &QuotaStatus) {
		self.agent.quota.limits = Some(Limits::from_quota(status));
		let agent = &self.launch.agent;
		let account = self
			.sign_in
			.account
			.as_ref()
			.and_then(|a| a.account.as_ref());
		let meters: Vec<_> = status
			.pools
			.iter()
			.flat_map(|pool| {
				pool.meters.iter().filter_map(move |meter| {
					let used = meter.used_percent? / 100.0;
					Some(Meter {
						pool: (status.pools.len() > 1)
							.then(|| pool.label.as_ref().or(pool.id.as_ref()).cloned())
							.flatten(),
						label: meter.label.clone(),
						window: meter.window.clone(),
						used,
						reset: meter.resets_at,
						exhausted: meter.status == Some(LimitStatus::Rejected) || used >= 1.0,
					})
				})
			})
			.take(64)
			.collect();
		self.agent.quota.snapshot = (!meters.is_empty()).then(|| Snapshot {
			// Match existing widgets by provider, not by an agent's editable name.
			provider: match (agent.source, agent.id.as_str()) {
				(Source::BuiltIn, "claude") => "anthropic".to_owned(),
				(Source::BuiltIn, "codex") => "openai-codex".to_owned(),
				(Source::BuiltIn, "copilot") => "github-copilot".to_owned(),
				(Source::BuiltIn, "agy") => "google-antigravity".to_owned(),
				_ => format!("acp-{}", agent.id),
			},
			name: agent.name.clone(),
			at: now_ms(),
			account: account.and_then(|a| a.email.clone()),
			plan: account.and_then(|a| a.plan.clone()),
			meters,
		});
	}

	pub(super) fn refresh_agy(&mut self, opened: bool) {
		if self.agent.quota.supported
			|| self.session.id.is_none()
			|| self.sign_in.signed_out
			|| self.sign_in.owed
			|| self.launch.agent.source != Source::BuiltIn
			|| self.launch.agent.id != "agy"
		{
			return;
		}
		let Some(info) = self.agent.init.as_ref().and_then(|i| i.agent_info.as_ref()) else {
			return;
		};
		if agy::quota::supports(&info.version)
			&& let Some(spec) = &self.agent.spec
		{
			let wake = self.wake();
			self
				.agent
				.quota
				.agy
				.start(spec, &self.launch.cwd, opened, wake);
		}
	}
}
