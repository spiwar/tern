//! Collecting the answers given on the phones' live surfaces, off the
//! daemon's loop.
//!
//! An approval answered on a Lock Screen waits at the gateway for its
//! host. While a grant's surface shows a question, one thread long-polls
//! `GET {gateway}/v1/grants/{grant}/answers?wait=25` with the grant's
//! secret and hands what arrives, still sealed, to the loop ([`Polled`]),
//! which alone opens and applies it. The thread stops at its next turn
//! once no question is shown, and goes on in place when one is shown again
//! before that. A grant that goes takes its poll along: the one request
//! that may be under way is the last made with its secret, and nothing it
//! brings is reported. A gateway that cannot be reached or fails is asked again
//! after the sender's wait ([`backoff`]); one that does not know the grant
//! any more ends the grant.

use std::{
	collections::BTreeMap,
	sync::Arc,
	time::{Duration, Instant},
};

use parking_lot::{Condvar, Mutex};
use serde::Deserialize;
use stencil_thread::{Builder, Qos};

use super::{
	Grant,
	send::{Verdict, backoff, roll, verdict},
};

/// How many seconds the gateway holds a poll open for an answer.
const WAIT_S: u64 = 25;

/// How long one poll may take, connecting and the gateway's wait included.
const POLL_TIMEOUT: Duration = Duration::from_secs(WAIT_S + 10);

/// The least a poll and the pause after it take together: a gateway that
/// answers "nothing" at once instead of holding the poll open is not asked
/// in a tight loop.
const LEAST_TURN: Duration = Duration::from_millis(200);

/// Lifecycle state of one grant's polling thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
	/// Exit at the next opportunity (no question is shown).
	Stop,
	/// Keep polling while questions are shown.
	Wanted,
	/// Polling thread has exited.
	Done,
}

/// Deadline requested by the gateway or local poll pacing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitUntil {
	/// Wait until this instant unless stopped.
	At(Instant),
	/// Requested duration overflowed `Instant`: sleep untimed until stopped.
	Forever,
}

impl WaitUntil {
	fn after(now: Instant, duration: Duration) -> Self {
		now.checked_add(duration).map_or(Self::Forever, Self::At)
	}

	fn elapsed(&self, now: Instant) -> bool {
		matches!(self, Self::At(at) if now >= *at)
	}
}

/// Active `Heard::Later` backoff carried across revivals and stop/respawn
/// cycles so busy surfaces cannot cut short a gateway-requested backoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Backoff {
	until:   WaitUntil,
	attempt: u32,
}

/// Shared state protected by [`Control`].
struct Inner {
	/// Lifecycle state.
	state:   State,
	/// Active `Heard::Later` deadline if still pending.
	backoff: Option<Backoff>,
}

/// Coordinates stop, revival, backoff preservation, and interruptible sleep for
/// a grant's polling thread without blocking on long backoff sleeps.
struct Control {
	/// Lifecycle state and pending gateway backoff.
	inner: Mutex<Inner>,
	/// Notifies a sleeping poller when asked to stop or when the grant ends.
	wake:  Condvar,
}

impl Control {
	/// Starts active (`State::Wanted`), inheriting any unexpired `backoff`.
	const fn with_backoff(backoff: Option<Backoff>) -> Self {
		Self { inner: Mutex::new(Inner { state: State::Wanted, backoff }), wake: Condvar::new() }
	}

	/// Whether polling should continue (`State::Wanted`).
	fn is_wanted(&self) -> bool {
		self.inner.lock().state == State::Wanted
	}

	/// Requests the polling thread to exit and wakes any wait in progress.
	fn stop(&self) {
		let mut guard = self.inner.lock();
		if guard.state == State::Wanted {
			guard.state = State::Stop;
			self.wake.notify_all();
		}
	}

	/// Keeps an existing thread running if still active or revives a stopping
	/// one without truncating any active backoff deadline.
	fn keep_or_revive(&self) -> bool {
		let mut guard = self.inner.lock();
		match guard.state {
			State::Wanted => true,
			State::Stop => {
				guard.state = State::Wanted;
				true
			},
			State::Done => false,
		}
	}

	/// Atomically transitions from `State::Stop` to `State::Done` before
	/// exiting the loop.
	fn try_finish_stop(&self) -> bool {
		let mut guard = self.inner.lock();
		if guard.state == State::Stop {
			guard.state = State::Done;
			true
		} else {
			false
		}
	}

	/// Marks the thread done when the gateway forgets the grant.
	fn finish(&self) {
		let mut guard = self.inner.lock();
		guard.state = State::Done;
		guard.backoff = None;
		self.wake.notify_all();
	}

	/// Records or clears the active `Heard::Later` backoff.
	fn set_backoff(&self, backoff: Option<Backoff>) {
		self.inner.lock().backoff = backoff;
	}

	/// Returns the still-unexpired backoff at `now`, clearing an expired one.
	fn pending_backoff(&self, now: Instant) -> Option<Backoff> {
		let mut guard = self.inner.lock();
		if guard.backoff.is_some_and(|b| b.until.elapsed(now)) {
			guard.backoff = None;
		}
		guard.backoff
	}

	/// Sleeps until `until` unless stopped first (`true` when `until` elapsed).
	fn wait_until(&self, until: WaitUntil) -> bool {
		let mut guard = self.inner.lock();
		while guard.state == State::Wanted {
			match until {
				WaitUntil::At(deadline) => {
					if Instant::now() >= deadline {
						return true;
					}
					if self.wake.wait_until(&mut guard, deadline).timed_out() {
						return true;
					}
				},
				WaitUntil::Forever => self.wake.wait(&mut guard),
			}
		}
		false
	}

	/// Checks stop status and waits out any active gateway backoff before the
	/// next poll; returns `false` once stopped (`State::Done`). Keeping wait
	/// handling here prevents any revival race from bypassing `Retry-After`.
	fn before_poll(&self) -> bool {
		loop {
			if self.try_finish_stop() {
				return false;
			}
			let Some(backoff) = self.pending_backoff(Instant::now()) else {
				return true;
			};
			if self.wait_until(backoff.until) {
				self.set_backoff(None);
			}
		}
	}

	/// Sleeps for up to `duration` unless stopped first.
	fn wait(&self, duration: Duration) -> bool {
		if duration.is_zero() {
			return self.is_wanted();
		}
		self.wait_until(WaitUntil::after(Instant::now(), duration))
	}
}

/// What a grant's poll brought.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::daemon) struct Polled {
	/// The grant's id.
	pub(in crate::daemon) grant: String,
	/// What the gateway had.
	pub(in crate::daemon) heard: Heard,
}

/// What the gateway had for a poll.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::daemon) enum Heard {
	/// Answers, oldest first, each as its phone sealed it.
	Answers(Vec<String>),
	/// It does not know the grant or its secret any more (the status it
	/// answered): the grant is to be forgotten.
	Forget(u16),
	/// Nothing: ask again, no sooner than after the given time when the
	/// gateway failed or said so.
	Later(Option<Duration>),
}

/// The body of the gateway's answer to a poll.
#[derive(Deserialize)]
struct Answers {
	/// The queued answers, oldest first.
	answers: Vec<Sealed>,
}

/// One queued answer.
#[derive(Deserialize)]
struct Sealed {
	/// The reply as its phone sealed it.
	sealed: String,
}

/// What the gateway answering a poll with `status` and `body`, with the
/// `Retry-After` header `retry_after` if any, had: its answers on `2xx`
/// (none when the body does not read as them), the end of the grant as for
/// a push ([`verdict`]), else nothing yet: its own failures, a rate limit,
/// and a poll another one took the place of (`409`).
fn heard(status: u16, retry_after: Option<&str>, body: &[u8]) -> Heard {
	match verdict(status, retry_after) {
		Verdict::Sent => serde_json::from_slice::<Answers>(body).map_or_else(
			|error| {
				tracing::debug!(%error, "unreadable answers from the push gateway");
				Heard::Later(None)
			},
			|read| Heard::Answers(read.answers.into_iter().map(|a| a.sealed).collect()),
		),
		Verdict::Forget => Heard::Forget(status),
		Verdict::Retry(after) => Heard::Later(after),
		Verdict::Refuse | Verdict::Missing | Verdict::Gone => Heard::Later(None),
	}
}

/// The loop's handle on the polling threads.
pub(in crate::daemon) struct Poller {
	/// Tells the loop what each poll brought.
	report: Arc<dyn Fn(Polled) + Send + Sync>,
	/// Each grant's thread control, by the grant's id.
	polls:  BTreeMap<String, Arc<Control>>,
}

impl Poller {
	/// A poller telling `report` (from its threads) what each poll brought.
	pub(in crate::daemon) fn new(report: impl Fn(Polled) + Send + Sync + 'static) -> Self {
		Self { report: Arc::new(report), polls: BTreeMap::new() }
	}

	/// Polls for `grant`'s answers from now on: its thread goes on when it
	/// has not ended yet, else a new one starts while keeping any unexpired
	/// gateway backoff.
	pub(in crate::daemon) fn poll(&mut self, grant: &Grant) {
		if self
			.polls
			.get(&grant.grant)
			.is_some_and(|control| control.keep_or_revive())
		{
			return;
		}
		let inherited = self
			.polls
			.get(&grant.grant)
			.and_then(|control| control.pending_backoff(Instant::now()));
		let control = Arc::new(Control::with_backoff(inherited));
		let report = Arc::clone(&self.report);
		let (id, secret) = (grant.grant.clone(), grant.secret.clone());
		let url = grant.answers_url(WAIT_S);
		let theirs = Arc::clone(&control);
		let spawned = Builder::new("tern-daemon-answers", Qos::Utility)
			.spawn(move || run(&id, &url, &secret, &theirs, &*report));
		match spawned {
			Ok(_) => {
				self.polls.insert(grant.grant.clone(), control);
			},
			Err(error) => tracing::error!(%error, "cannot start polling for answers"),
		}
	}

	/// Stops polling for grant `grant`'s answers once any in-flight poll
	/// returns, waking any backoff wait immediately.
	pub(in crate::daemon) fn stop(&self, grant: &str) {
		if let Some(control) = self.polls.get(grant) {
			control.stop();
		}
	}

	/// Grant `grant` is gone: its poll stops and a grant given again
	/// starts anew.
	pub(in crate::daemon) fn forget(&mut self, grant: &str) {
		self.stop(grant);
		self.polls.remove(grant);
	}
}

impl Drop for Poller {
	fn drop(&mut self) {
		for control in self.polls.values() {
			control.stop();
		}
	}
}

/// A grant's thread: polls `url` with `secret` and reports what arrives
/// until `control` says to stop or the gateway ends the grant.
fn run(
	grant: &str,
	url: &str,
	secret: &str,
	control: &Control,
	report: &(dyn Fn(Polled) + Send + Sync),
) {
	let agent = crate::account::http_agent(Some(POLL_TIMEOUT));
	let mut attempt = control
		.pending_backoff(Instant::now())
		.map_or(0, |b| b.attempt);
	loop {
		if !control.before_poll() {
			return;
		}
		let began = Instant::now();
		let heard = poll(&agent, url, secret);
		// Told to stop meanwhile: what it brought is nobody's any more.
		if !control.is_wanted() {
			continue;
		}
		match heard {
			Heard::Answers(answers) => {
				attempt = 0;
				control.set_backoff(None);
				if answers.is_empty() {
					let _ = control.wait(LEAST_TURN.saturating_sub(began.elapsed()));
				} else {
					report(Polled { grant: grant.to_owned(), heard: Heard::Answers(answers) });
				}
			},
			Heard::Forget(status) => {
				control.finish();
				report(Polled { grant: grant.to_owned(), heard: Heard::Forget(status) });
				return;
			},
			Heard::Later(after) => {
				let wait = backoff(attempt, roll()).max(after.unwrap_or_default());
				attempt = attempt.saturating_add(1);
				let until = WaitUntil::after(Instant::now(), wait);
				control.set_backoff(Some(Backoff { until, attempt }));
			},
		}
	}
}

/// One poll of `url` with `secret`: what the gateway had (nothing yet
/// when it was not reached or its answer did not arrive whole).
fn poll(agent: &ureq::Agent, url: &str, secret: &str) -> Heard {
	let answer = agent
		.get(url)
		.header("Authorization", &format!("Bearer {secret}"))
		.header("Accept", stencil_filetype::mime::APPLICATION_JSON)
		.call();
	match answer {
		Ok(mut response) => {
			let status = response.status().as_u16();
			let retry_after = response
				.headers()
				.get("retry-after")
				.and_then(|value| value.to_str().ok())
				.map(str::to_owned);
			tracing::debug!(status, "the push gateway answered a poll");
			match response.body_mut().read_to_vec() {
				Ok(body) => heard(status, retry_after.as_deref(), &body),
				Err(error) => {
					tracing::debug!(%error, "cannot read the push gateway's answers");
					Heard::Later(None)
				},
			}
		},
		Err(error) => {
			tracing::debug!(%error, "cannot reach the push gateway for answers");
			Heard::Later(None)
		},
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_poll_brings_its_answers_oldest_first_or_none() {
		let body = br#"{"answers":[{"sealed":"b25l"},{"sealed":"dHdv","later":true}]}"#;
		assert_eq!(
			heard(200, None, body),
			Heard::Answers(vec![String::from("b25l"), String::from("dHdv")])
		);
		assert_eq!(heard(200, None, br#"{"answers":[]}"#), Heard::Answers(Vec::new()));
		// A body that is not the gateway's is asked for again, not trusted.
		for broken in [&b"<html>"[..], b"{}", br#"{"answers":[{"seal":"x"}]}"#, b""] {
			assert_eq!(heard(200, None, broken), Heard::Later(None));
		}
	}

	#[test]
	fn a_poll_another_took_over_or_a_failing_gateway_is_asked_again_and_a_lost_grant_ends() {
		assert_eq!(heard(409, None, br#"{"error":"replaced"}"#), Heard::Later(None));
		for status in [400, 500, 502, 503] {
			assert_eq!(heard(status, None, b""), Heard::Later(None), "{status}");
		}
		assert_eq!(heard(429, Some("30"), b""), Heard::Later(Some(Duration::from_secs(30))));
		for status in [401, 404, 410] {
			assert_eq!(heard(status, None, br#"{"answers":[]}"#), Heard::Forget(status));
		}
		assert_eq!(heard(429, Some("86400"), b""), Heard::Later(Some(Duration::from_hours(24))));
	}

	#[test]
	fn poll_stop_wakes_waits_while_revive_and_respawn_keep_gateway_backoff() {
		// 1. Stopping wakes both a long wait and an overflow (`Forever`) wait
		//    promptly so the worker thread can finish.
		for wait in [Duration::from_secs(60), Duration::MAX] {
			let control = Arc::new(Control::with_backoff(Some(Backoff {
				until:   WaitUntil::after(Instant::now(), wait),
				attempt: 1,
			})));
			let worker = Arc::clone(&control);
			let (ready_tx, ready_rx) = flume::bounded(1);
			let (done_tx, done_rx) = flume::bounded(1);
			Builder::new("test-poll-stop", Qos::Utility)
				.spawn(move || {
					let _ = ready_tx.send(());
					let should_poll = worker.before_poll();
					let _ = done_tx.send(should_poll);
				})
				.expect("spawn stop test");
			ready_rx.recv().expect("worker ready");
			control.stop();
			assert_eq!(
				done_rx.recv_timeout(Duration::from_secs(1)),
				Ok(false),
				"stop must wake wait promptly"
			);
		}

		// 2a. Deterministically verify stopping and reviving keeps the active
		//     Retry-After backoff deadline intact when the worker has not yet
		//     observed `State::Stop`.
		let started = Instant::now();
		let control = Control::with_backoff(Some(Backoff {
			until:   WaitUntil::after(started, Duration::from_millis(250)),
			attempt: 2,
		}));
		control.stop();
		assert!(control.keep_or_revive());
		assert_eq!(control.pending_backoff(Instant::now()).map(|b| b.attempt), Some(2));
		assert!(control.before_poll());
		assert!(started.elapsed() >= Duration::from_millis(180));

		// 2b. Under real multi-thread contention between `stop()` and
		//     `keep_or_revive()`, whichever branch wins (revived thread waits
		//     in `before_poll()`, or thread transitions to `Done` and a
		//     replacement inherits `pending_backoff`), the next poll cannot
		//     proceed before the active Retry-After deadline.
		let started = Instant::now();
		let until = WaitUntil::after(started, Duration::from_millis(250));
		let control = Arc::new(Control::with_backoff(Some(Backoff { until, attempt: 1 })));
		let worker = Arc::clone(&control);
		let (ready_tx, ready_rx) = flume::bounded(1);
		let (done_tx, done_rx) = flume::bounded(1);
		Builder::new("test-poll-revive", Qos::Utility)
			.spawn(move || {
				let _ = ready_tx.send(());
				let should_poll = worker.before_poll();
				let _ = done_tx.send((should_poll, started.elapsed()));
			})
			.expect("spawn revive test");
		ready_rx.recv().expect("revive worker ready");
		control.stop();
		if control.keep_or_revive() {
			assert!(
				matches!(
					done_rx.recv_timeout(Duration::from_millis(80)),
					Err(flume::RecvTimeoutError::Timeout)
				),
				"revive must not cut short remaining backoff"
			);
			let (should_poll, elapsed) = done_rx
				.recv_timeout(Duration::from_secs(2))
				.expect("backoff settles naturally");
			assert!(should_poll && elapsed >= Duration::from_millis(180), "{elapsed:?}");
		} else {
			assert!(matches!(done_rx.recv_timeout(Duration::from_secs(1)), Ok((false, _))));
			let inherited = control
				.pending_backoff(Instant::now())
				.expect("unexpired backoff survives stop");
			assert!(Control::with_backoff(Some(inherited)).before_poll());
			assert!(started.elapsed() >= Duration::from_millis(180));
		}

		// 3. If a thread exited via `stop()` while holding an unexpired backoff,
		//    a replacement Control inherits the remaining deadline and attempt.
		let dead = Control::with_backoff(Some(Backoff {
			until:   WaitUntil::after(Instant::now(), Duration::from_millis(250)),
			attempt: 3,
		}));
		dead.stop();
		assert!(!dead.before_poll());
		assert!(!dead.keep_or_revive());
		let inherited = dead
			.pending_backoff(Instant::now())
			.expect("unexpired backoff survives stop");
		assert_eq!(inherited.attempt, 3);
		let respawned = Control::with_backoff(Some(inherited));
		let started = Instant::now();
		assert!(respawned.before_poll());
		assert!(started.elapsed() >= Duration::from_millis(180));
	}
}
