//! Connected hosts' own omp usage reports, each asked of its daemon and
//! kept apart: the same account may be signed in on several hosts. In a
//! browser tab the daemon's own machine is one of them.

use jiff::Timestamp;
use web_time::Instant;

use super::{
	Feeds, STALE, Tern,
	hosts::{self, HostId},
};
use crate::{
	daemon::{
		client::{Client, OmpSession},
		omp::OmpFailure,
	},
	usage::{CURRENT, Report},
};

/// One host's omp, as its daemon reports it.
pub(in crate::view::widgets) struct HostUsage {
	/// The host.
	pub(super) host: HostId,
	/// Its name, as of the last answer.
	pub(super) name: String,
	/// Asks its daemon.
	session: OmpSession,
	/// The run asked for last.
	ticket: u64,
	/// Whether that run has not answered yet.
	pub(super) busy: bool,
	/// When the last run ended (`None`: ask at the next chance).
	fetched: Option<Instant>,
	/// Its last report, the providers named with the host.
	pub(in crate::view::widgets) report: Option<Report>,
	/// Why the last run brought no report.
	pub(super) failed: Option<OmpFailure>,
}

/// Asks every connected host but this machine whose report is missing or
/// [`STALE`] (`fresh`: all of them, without omp's cached reports).
pub(super) fn ask(app: &mut Tern, fresh: bool) {
	// A run a dropped link lost is asked again.
	poll(app);
	let Tern { session, widgets, .. } = app;
	let hosts: Vec<_> = session
		.hosts()
		.iter()
		.filter(|h| !hosts::on_this_machine(h.id))
		.map(|h| (h.id, h.link.client()))
		.collect();
	let now = stencil_time::clock::now();
	widgets.feeds.ask_hosts(&hosts, fresh, now);
}

/// Takes the hosts' answers; whether any came.
pub(super) fn poll(app: &mut Tern) -> bool {
	let Tern { session, widgets, .. } = app;
	let now = stencil_time::clock::now();
	let mut news = false;
	for usage in &mut widgets.feeds.hosts {
		if let Some(host) = session.host(usage.host) {
			news |= usage.take(&host.name, now);
		}
	}
	news
}

impl Feeds {
	/// Asks `hosts`, the other machines with their clients while attached. A
	/// host out of reach keeps its last reading, held; one that left or
	/// whose daemon is too old has none.
	fn ask_hosts(&mut self, hosts: &[(HostId, Option<&Client>)], fresh: bool, now: Timestamp) {
		self.hosts.retain(|usage| {
			hosts
				.iter()
				.any(|(id, client)| *id == usage.host && client.is_none_or(Client::runs_omp_usage))
		});
		for &(host, client) in hosts {
			let known = self.hosts.iter().position(|usage| usage.host == host);
			let Some(client) = client else {
				if let Some(at) = known {
					self.hosts[at].hold(now);
				}
				continue;
			};
			if !client.runs_omp_usage() {
				continue;
			}
			let at = known.unwrap_or_else(|| {
				self.hosts.push(HostUsage {
					host,
					name: String::new(),
					session: client.usage_session(),
					ticket: 0,
					busy: false,
					fetched: None,
					report: None,
					failed: None,
				});
				self.hosts.len() - 1
			});
			self.hosts[at].ask(client, fresh);
		}
	}
}

impl HostUsage {
	/// Asks for a report over `client`, unless one is on its way or the last
	/// is recent enough.
	fn ask(&mut self, client: &Client, fresh: bool) {
		// On a new connection a run in flight answers as lost ([`Self::take`]).
		self.session.reattach(client);
		if self.busy || (!fresh && self.fetched.is_some_and(|at| at.elapsed() < STALE)) {
			return;
		}
		self.ticket += 1;
		self.busy = true;
		self.session.usage(self.ticket, fresh);
	}

	/// Takes the answer, if it came, for the host called `name`.
	fn take(&mut self, name: &str, now: Timestamp) -> bool {
		let mut news = false;
		for (ticket, result) in self.session.drain() {
			if ticket != self.ticket {
				continue;
			}
			news = true;
			self.busy = false;
			name.clone_into(&mut self.name);
			if result == Err(OmpFailure::Lost) {
				self.fetched = None;
				continue;
			}
			self.fetched = Some(Instant::now());
			let report = result
				.and_then(|doc| crate::usage::read(&doc).map_err(|error| crate::usage::unread(&error)));
			match report {
				Ok(mut report) => {
					// The host's clock may run ahead of this one.
					report.generated = Some(report.generated.map_or(now, |at| at.min(now)));
					for provider in &mut report.providers {
						provider.at_host(name);
					}
					if let Some(last) = &self.report {
						report.hold(last, now);
					}
					self.report = Some(report);
					self.failed = None;
				},
				// One failed run says nothing of the last reading; a row of them
				// lets it age.
				Err(why) => {
					if self.failed.replace(why).is_some()
						&& let Some(report) = &mut self.report
					{
						report.lapse(now, CURRENT);
					}
				},
			}
		}
		news
	}

	/// The host is out of reach: its reading is held at once, and asked for
	/// again once it is back.
	fn hold(&mut self, now: Timestamp) {
		self.fetched = None;
		if let Some(report) = &mut self.report {
			report.lapse(now, jiff::SignedDuration::ZERO);
		}
	}
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use serde_json::{Value, json};

	use super::*;
	use crate::{
		daemon::{
			client::recording,
			omp::{OmpReply, OmpRequest},
			wire::{OMP_USAGE_LEVEL, Reply, Request},
		},
		session::Session,
		settings::Settings,
		view::{
			Tern,
			widgets::{cards, feeds::Source},
		},
		widgets::Placed,
	};

	const NOW: Timestamp = Timestamp::UNIX_EPOCH;

	fn doc(provider: &str, used: f64) -> Value {
		json!({ "generatedAt": 0, "reports": [{ "provider": provider, "limits": [{
			"id": "5h", "label": "5 Hour",
			"scope": { "provider": provider, "windowId": "5h" },
			"window": { "id": "5h", "label": "5 Hour", "durationMs": 18_000_000 },
			"amount": { "usedFraction": used, "unit": "percent" },
		}] }] })
	}

	/// The usage runs `sent` asked for: (session, ticket, fresh).
	fn asked(sent: &parking_lot::Mutex<Vec<Request>>) -> Vec<(u64, u64, bool)> {
		sent
			.lock()
			.iter()
			.filter_map(|request| match request {
				Request::Omp { id, json } => match serde_json::from_str(json).unwrap() {
					OmpRequest::Usage { ticket, fresh } => Some((*id, ticket, fresh)),
					_ => None,
				},
				_ => None,
			})
			.collect()
	}

	fn answer(client: &Client, id: u64, ticket: u64, result: Result<Value, OmpFailure>) {
		let json = serde_json::to_string(&OmpReply::Posted { ticket, result }).unwrap();
		client.hear(Reply::Omp { id, json });
	}

	fn take(feeds: &mut Feeds) {
		take_at(feeds, NOW);
	}

	fn take_at(feeds: &mut Feeds, now: Timestamp) {
		for usage in &mut feeds.hosts {
			let name = if usage.host == 1 { "Loft" } else { "Studio" };
			usage.take(name, now);
		}
	}

	#[test]
	fn the_focused_hosts_omp_wins_then_this_machines_then_another_hosts() {
		let (loft, loft_sent) = recording(OMP_USAGE_LEVEL, None);
		let (studio, studio_sent) = recording(OMP_USAGE_LEVEL, None);
		let mut feeds = Feeds::default();
		feeds.ask_hosts(&[(1, Some(&loft)), (2, Some(&studio))], false, NOW);
		let (id, ticket, _) = asked(&loft_sent)[0];
		answer(&loft, id, ticket, Ok(doc("anthropic", 0.25)));
		let (id, ticket, _) = asked(&studio_sent)[0];
		answer(&studio, id, ticket, Ok(doc("anthropic", 0.5)));
		take(&mut feeds);

		// Nothing here: another host's, named, and never a sum.
		let (p, source) = feeds.provider("anthropic").unwrap();
		assert!(p.name.ends_with(" · Loft"), "{}", p.name);
		assert!(matches!(source, Source::Host(_)));
		assert_eq!((p.peak(), p.accounts.len()), (0.25, 1));
		assert_eq!(feeds.providers().count(), 1);
		feeds.host = 2;
		assert_eq!(feeds.provider("anthropic").unwrap().0.peak(), 0.5);

		feeds.usage = Some(crate::usage::read(&doc("anthropic", 0.75)).unwrap());
		assert_eq!(feeds.provider("anthropic").unwrap().0.peak(), 0.5);
		for host in [0, 3] {
			feeds.host = host;
			let (p, source) = feeds.provider("anthropic").unwrap();
			assert_eq!(p.peak(), 0.75);
			assert!(matches!(source, Source::Here));
		}
	}

	#[test]
	fn a_host_is_asked_once_until_stale_and_an_older_daemon_never() {
		let (old, old_sent) = recording(OMP_USAGE_LEVEL - 1, None);
		let (client, sent) = recording(OMP_USAGE_LEVEL, None);
		let hosts = [(1, Some(&client)), (2, Some(&old))];
		let mut feeds = Feeds::default();
		feeds.ask_hosts(&hosts, false, NOW);
		feeds.ask_hosts(&hosts, true, NOW);
		assert_eq!(asked(&sent).len(), 1, "one run at a time");
		let (id, ticket, fresh) = asked(&sent)[0];
		assert!(!fresh);
		answer(&client, id, ticket, Ok(doc("anthropic", 0.25)));
		take(&mut feeds);
		feeds.ask_hosts(&hosts, false, NOW);
		assert_eq!(asked(&sent).len(), 1, "recent enough");
		feeds.ask_hosts(&hosts, true, NOW);
		assert_eq!(asked(&sent).last(), Some(&(id, ticket + 1, true)));
		assert!(old_sent.lock().is_empty());

		// A failed run keeps the last reading and says why.
		answer(&client, id, ticket + 1, Err(OmpFailure::Exited("no login".into())));
		take(&mut feeds);
		let (p, source) = feeds.provider("anthropic").unwrap();
		assert_eq!(p.peak(), 0.25);
		assert_eq!(feeds.failure(Some(source)).as_deref(), Some("no login"));
	}

	#[test]
	fn a_failed_refresh_keeps_the_account_until_a_row_of_them_ages_it() {
		let (client, sent) = recording(OMP_USAGE_LEVEL, None);
		let hosts = [(1, Some(&client))];
		let here = crate::usage::read(&doc("anthropic", 0.75)).unwrap();
		let mut feeds = Feeds { host: 1, usage: Some(here), ..Feeds::default() };
		let run = |feeds: &mut Feeds, minutes: i64, result: Result<Value, OmpFailure>| {
			let now = NOW + jiff::SignedDuration::from_mins(minutes);
			feeds.ask_hosts(&hosts, true, now);
			let &(id, ticket, _) = asked(&sent).last().unwrap();
			answer(&client, id, ticket, result);
			take_at(feeds, now);
			let (p, _) = feeds.provider("anthropic").unwrap();
			(p.peak(), p.held)
		};
		let fail = || Err(OmpFailure::Exited("timed out".into()));
		assert_eq!(run(&mut feeds, 0, Ok(doc("anthropic", 0.25))), (0.25, None));
		assert_eq!(run(&mut feeds, 5, fail()), (0.25, None));
		assert_eq!(run(&mut feeds, 10, fail()), (0.25, None));
		assert_eq!(run(&mut feeds, 60, fail()), (0.75, None), "an hour without news");
		feeds.usage = None;
		assert_eq!(run(&mut feeds, 65, fail()), (0.25, Some(NOW)));
	}

	#[test]
	fn a_host_that_never_reported_says_why() {
		let (client, sent) = recording(OMP_USAGE_LEVEL, None);
		let mut feeds = Feeds { failed: Some(OmpFailure::Missing), ..Feeds::default() };
		feeds.ask_hosts(&[(1, Some(&client))], false, NOW);
		let (id, ticket, _) = asked(&sent)[0];
		answer(&client, id, ticket, Err(OmpFailure::Exited("no login".into())));
		take(&mut feeds);
		assert!(!feeds.reported());
		assert_eq!(feeds.failure(None).as_deref(), Some("omp isn't installed\nLoft: no login"));
		feeds.host = 1;
		assert_eq!(feeds.failure(None).as_deref(), Some("Loft: no login\nomp isn't installed"));
	}

	#[test]
	fn a_hosts_failure_is_told_in_the_usage_widgets_words() {
		let (client, sent) = recording(OMP_USAGE_LEVEL, None);
		let mut feeds = Feeds::default();
		let german = stencil_i18n::Locale::parse("de").unwrap();
		for (why, english, told) in [
			(OmpFailure::Missing, "omp isn't installed", "omp ist nicht installiert"),
			(
				OmpFailure::Unread,
				"omp's usage report didn't read",
				"Der Nutzungsbericht von omp konnte nicht gelesen werden",
			),
			(
				OmpFailure::Failed { status: "exit status: 1".into() },
				"omp failed (exit status: 1)",
				"omp ist fehlgeschlagen (exit status: 1)",
			),
			(OmpFailure::Timeout { ms: 60_000 }, "omp didn't answer", "omp hat nicht geantwortet"),
			(
				OmpFailure::Start("denied".into()),
				"can't run omp: denied",
				"omp kann nicht ausgeführt werden: denied",
			),
			(OmpFailure::Exited("no login".into()), "no login", "no login"),
		] {
			feeds.ask_hosts(&[(1, Some(&client))], true, NOW);
			let &(id, ticket, _) = asked(&sent).last().unwrap();
			answer(&client, id, ticket, Err(why));
			take(&mut feeds);
			assert_eq!(feeds.failure(None), Some(format!("Loft: {english}")));
			stencil_i18n::with_locale(german.clone(), || {
				assert_eq!(feeds.failure(None), Some(format!("Loft: {told}")));
			});
		}
	}

	/// The card tells a missing omp from a failed one in every language.
	#[test]
	fn the_card_says_no_usage_only_where_no_omp_is_installed() {
		let german = stencil_i18n::Locale::parse("de").unwrap();
		stencil_i18n::with_locale(german, || {
			for (why, says) in [
				(OmpFailure::Missing, vec!["Keine Nutzung"]),
				(OmpFailure::Unread, vec![
					"omp hat keine Nutzungsdaten gemeldet. Aktualisiere die Anzeige, um sie erneut \
					 abzufragen.",
					"omp ist nicht installiert\nLoft: Der Nutzungsbericht von omp konnte nicht gelesen \
					 werden",
				]),
			] {
				let (client, sent) = recording(OMP_USAGE_LEVEL, None);
				let mut feeds = Feeds { failed: Some(OmpFailure::Missing), ..Feeds::default() };
				feeds.ask_hosts(&[(1, Some(&client))], true, NOW);
				let (id, ticket, _) = asked(&sent)[0];
				answer(&client, id, ticket, Err(why));
				take(&mut feeds);

				let settings =
					Settings { widgets: vec![Placed::new("usage:anthropic")], ..Settings::default() };
				let mut app = Tern::new(Session::new(settings, PathBuf::from("/tmp"), true));
				app.widgets.feeds = feeds;
				app.ui.set_viewport(1280.0, 800.0, 1.0);
				app.render();
				assert!(cards::open(&mut app, "usage:anthropic"));
				app.render();
				let said = app.ui.query_all(".wgc-usage-empty span").unwrap();
				let said: Vec<_> = said.iter().map(|&n| app.ui.text_content(n)).collect();
				assert_eq!(said, says);
			}
		});
	}

	#[test]
	fn a_lost_host_holds_its_reading_for_a_day_and_is_asked_again_when_back() {
		let (client, sent) = recording(OMP_USAGE_LEVEL, None);
		let mut feeds = Feeds::default();
		feeds.ask_hosts(&[(1, Some(&client))], false, NOW);
		let (id, ticket, _) = asked(&sent)[0];
		answer(&client, id, ticket, Ok(doc("anthropic", 0.25)));
		take(&mut feeds);
		// A refresh is under way as the link drops.
		feeds.ask_hosts(&[(1, Some(&client))], true, NOW);
		feeds.ask_hosts(&[(1, None)], false, NOW);
		assert_eq!(feeds.provider("anthropic").unwrap().0.held, Some(NOW));

		let (back, sent) = recording(OMP_USAGE_LEVEL, None);
		feeds.ask_hosts(&[(1, Some(&back))], false, NOW);
		take(&mut feeds);
		feeds.ask_hosts(&[(1, Some(&back))], false, NOW);
		let (id, ticket, _) = asked(&sent)[0];
		answer(&back, id, ticket, Ok(doc("anthropic", 0.5)));
		take(&mut feeds);
		let (p, _) = feeds.provider("anthropic").unwrap();
		assert_eq!((p.peak(), p.held), (0.5, None));

		let late = NOW + jiff::SignedDuration::from_hours(25);
		feeds.ask_hosts(&[(1, None)], false, late);
		assert!(feeds.provider("anthropic").is_none());
		feeds.ask_hosts(&[], false, late);
		assert!(feeds.hosts.is_empty());
	}
}
