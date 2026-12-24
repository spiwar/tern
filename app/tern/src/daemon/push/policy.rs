//! What to push when: a pure function ([`decide`]) of how the panes
//! changed, who looks at them, what each grant asks for and what its phone
//! already shows.
//!
//! - A pane starts waiting on its user: with nobody watching ([`watch`]), every
//!   grant that takes them is pushed at once ([`Kind::NeedsYou`]).
//! - The host's user is at the machine with a window of it open
//!   ([`Watch::Here`]: they touched its keyboard or pointer within
//!   [`AWAY_AFTER`]): the window tells them, and nothing is pushed for as long
//!   as they stay. The push goes the moment they are gone, if the pane still
//!   waits.
//! - Somebody may be watching ([`Watch::Maybe`]: a phone whose app is in front,
//!   or the focused window of a host that cannot tell where its user is): they
//!   may be about to answer there, so the push waits [`DEFER`], or until they
//!   left, and goes only if the pane still waits.
//! - A pane that was pushed stops waiting: its notification is taken back
//!   ([`Kind::Clear`]), unless a newer push about the pane replaces it.
//! - A pane's program finishes or fails its turn with nobody watching: grants
//!   that take turns are pushed ([`Kind::Finished`], [`Kind::Failed`]).
//! - One alert per event: a grant whose live surface tells its phone what the
//!   agents do hears of a wait or a turn's end there, with the surface's next
//!   state, and is pushed no notification for it ([`Decision::announced`]). The
//!   notification goes after all when that state cannot be posted
//!   ([`falls_back`]).
//!
//! Every pushed notification says what the window's system notification
//! says of the same event ([`crate::inbox::notice_body`]).

use std::{
	collections::BTreeMap,
	time::{Duration, Instant},
};

use super::{Grant, Kind};
use crate::{
	attention::AttentionState,
	inbox::{notice_body, without_icons},
	session::Alert,
};

/// How long a pane waits on its user before a phone hears of it while
/// somebody may be watching it ([`Watch::Maybe`]).
pub(in crate::daemon) const DEFER: Duration = Duration::from_secs(30);

/// How long the host's user may leave its keyboard and pointer alone and
/// still count as at the machine.
pub(in crate::daemon) const AWAY_AFTER: Duration = Duration::from_mins(1);

/// Where the host's own user is, as far as the daemon can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::daemon) enum Desk {
	/// At the machine: they touched its keyboard or pointer within
	/// [`AWAY_AFTER`].
	Here {
		/// When they count as gone unless they touch it again.
		until: Instant,
	},
	/// Gone: they touched nothing for [`AWAY_AFTER`] or longer.
	Away,
	/// The system does not say (Linux, a host no login session runs the
	/// daemon of): the window focused last stands in for its user.
	Unknown,
}

impl Desk {
	/// What it comes to at `now` that the user last touched the machine
	/// `idle` ago (`None`: the system does not say).
	pub(in crate::daemon) fn of(idle: Option<Duration>, now: Instant) -> Self {
		match idle {
			Some(idle) if idle < AWAY_AFTER => {
				Self::Here { until: now + AWAY_AFTER.saturating_sub(idle) }
			},
			Some(_) => Self::Away,
			None => Self::Unknown,
		}
	}
}

/// Who may see a pane ask, on the host or a phone: what holds a push back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::daemon) enum Watch {
	/// Nobody: what the panes ask is pushed at once.
	Nobody,
	/// Somebody may ([`Looker::active`]): a push waits [`DEFER`] for them.
	Maybe,
	/// The host's user is at the machine with a window of it open, which
	/// tells them what the panes ask: nothing is pushed until they are
	/// gone.
	Here {
		/// When they count as gone unless they touch the machine again:
		/// the soonest another look can find them so.
		until: Instant,
	},
}

/// Who watches: of the attached clients that show panes (`lookers`) and the
/// host's user at `desk`.
pub(in crate::daemon) fn watch(lookers: &[Looker], desk: Desk) -> Watch {
	// Without a window on the host nothing there tells its user anything.
	let window = lookers.iter().any(|looker| !looker.remote);
	match desk {
		Desk::Here { until } if window => Watch::Here { until },
		_ if lookers.iter().any(|looker| looker.active(desk)) => Watch::Maybe,
		_ => Watch::Nobody,
	}
}

/// One attached client that shows panes (a script shows none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::daemon) struct Looker {
	/// It is on another machine: a phone, or a desktop attached over the
	/// network.
	pub(in crate::daemon) remote:  bool,
	/// It is the window focused last.
	pub(in crate::daemon) focused: bool,
	/// It said its app left the front and has not said it came back.
	pub(in crate::daemon) away:    bool,
}

impl Looker {
	/// Whether its user may see a pane ask: a client on another machine
	/// until it says its app left the front, a window on the host while it
	/// is the focused one, when the host cannot tell where its user is
	/// (`desk`; one that can, and finds them gone, has nobody before it).
	pub(in crate::daemon) const fn active(self, desk: Desk) -> bool {
		if self.remote {
			!self.away
		} else {
			self.focused && matches!(desk, Desk::Unknown)
		}
	}
}

/// How one pane stands and what it went through since the last look.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::daemon) struct Fact {
	/// The pane.
	pub(in crate::daemon) pane:    u64,
	/// What to call it.
	pub(in crate::daemon) label:   String,
	/// What its program is doing now.
	pub(in crate::daemon) state:   AttentionState,
	/// What its program said of that.
	pub(in crate::daemon) message: String,
	/// The states it entered since the last look, oldest first, each with
	/// what its program said of it; empty when its state did not change.
	pub(in crate::daemon) entered: Vec<(AttentionState, String)>,
}

/// What the last look left of a pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::daemon) struct Watched {
	/// When the push of its wait, held back while somebody may be
	/// watching, goes at the latest if it still waits and the host's user
	/// is not at the machine then.
	due: Option<Instant>,
}

/// One push to make.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::daemon) struct Push {
	/// The grant's id.
	pub(in crate::daemon) grant: String,
	/// The pane it is about.
	pub(in crate::daemon) pane:  u64,
	/// What it is.
	pub(in crate::daemon) kind:  Kind,
	/// Its number among the grant's pushes.
	pub(in crate::daemon) seq:   u64,
	/// The notification's title: the pane's label (empty for a
	/// [`Kind::Clear`]).
	pub(in crate::daemon) title: String,
	/// Its body (empty for a [`Kind::Clear`]).
	pub(in crate::daemon) body:  String,
}

/// What [`decide`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::daemon) struct Decision {
	/// How the panes stand now: the next look's `previous`.
	pub(in crate::daemon) watched:   BTreeMap<u64, Watched>,
	/// The pushes to make, in order.
	pub(in crate::daemon) pushes:    Vec<Push>,
	/// Grants (by id) and panes whose turn notification stands for
	/// nothing any more: the pane moved on, so its next turn is told anew.
	pub(in crate::daemon) forgotten: Vec<(String, u64)>,
	/// What the grants' live surfaces announce instead of a notification,
	/// in order and not numbered: each grant's surface alerts with its next
	/// state, and the caller makes the push after all ([`falls_back`]) when
	/// that state does not reach the phone.
	pub(in crate::daemon) announced: Vec<Push>,
	/// When to look again though no pane changed: the earliest held-back
	/// push, or when the host's user who holds them back may be gone
	/// ([`Watch::Here`]). While it is set, the caller also looks again as
	/// soon as nobody watches ([`Watch::Nobody`]).
	pub(in crate::daemon) next:      Option<Instant>,
}

/// The push kind of a turn that ended in `state`; `None` for a state that
/// ends none.
const fn turn_of(state: AttentionState) -> Option<Kind> {
	match state {
		AttentionState::Finished => Some(Kind::Finished),
		AttentionState::Failed => Some(Kind::Failed),
		AttentionState::Idle | AttentionState::Working | AttentionState::Waiting => None,
	}
}

/// The inbox alert a push of `kind` tells of; `None` for one that takes a
/// notification back.
const fn alert_of(kind: Kind) -> Option<Alert> {
	match kind {
		Kind::NeedsYou => Some(Alert::Waiting),
		Kind::Finished => Some(Alert::Finished),
		Kind::Failed => Some(Alert::Failed),
		Kind::Clear => None,
	}
}

/// The push of `kind` about `fact` for `grant`, numbered `seq`, saying
/// `message`.
fn push(grant: &Grant, fact: &Fact, kind: Kind, seq: u64, message: &str) -> Push {
	let (title, body) = alert_of(kind).map_or_default(|alert| {
		(without_icons(fact.label.clone()), notice_body(alert, &fact.label, message))
	});
	Push { grant: grant.grant.clone(), pane: fact.pane, kind, seq, title, body }
}

/// Whether a push of `kind` its live surface announced for `grant` goes as
/// a notification once the surface's state did not reach the phone: a
/// surface alerts for every wait, a notification only tells what the grant
/// asks to be pushed.
pub(in crate::daemon) const fn falls_back(grant: &Grant, kind: Kind) -> bool {
	match kind {
		Kind::NeedsYou => grant.needs,
		Kind::Finished | Kind::Failed => grant.turns,
		Kind::Clear => false,
	}
}

/// What to push at `now`.
///
/// `previous` is the last decision's [`Decision::watched`] (empty for a
/// daemon that just started), `facts` every pane by id, `watch` who may
/// see them ask ([`watch`]), `grants` the grants with their
/// numbers and what each phone shows ([`Grant::pushed`]), `surfaces` the
/// grants (by id) whose live surface announces what the panes ask. Each
/// push takes the next number of its grant; the caller records it
/// (`Store::pushed`, `Store::forget`) before the next call.
///
/// Only a change is told: a pane a restarted or upgraded daemon finds
/// waiting as its phone shows it is not pushed again, and one it finds no
/// longer waiting has its notification taken back.
pub(in crate::daemon) fn decide(
	previous: &BTreeMap<u64, Watched>,
	facts: &[Fact],
	watch: Watch,
	grants: &[Grant],
	surfaces: &[&str],
	now: Instant,
) -> Decision {
	let active = watch != Watch::Nobody;
	// Whether a wait held back until `at` is held no longer.
	let over = |at: Instant| match watch {
		Watch::Nobody => true,
		Watch::Maybe => at <= now,
		Watch::Here { .. } => false,
	};
	let mut seqs: Vec<u64> = grants.iter().map(|g| g.seq).collect();
	let mut decision = Decision::default();
	for fact in facts {
		let changed = !fact.entered.is_empty();
		// A wait that began is told at once or held back; one that goes on
		// is told when its time comes.
		let mut due = previous
			.get(&fact.pane)
			.and_then(|w| w.due)
			.filter(|_| !changed);
		let mut waits = false;
		if fact.state != AttentionState::Waiting {
			due = None;
		} else if changed && active {
			due = Some(now + DEFER);
		} else if changed || due.is_some_and(over) {
			// Nobody watches, its time came, or whoever watched left:
			// somebody who is back by now leaves its time as it was.
			due = None;
			waits = true;
		}
		// The last turn that ended among the states it went through.
		let turn = fact
			.entered
			.iter()
			.rev()
			.find_map(|(state, message)| Some((turn_of(*state)?, message.as_str())))
			.filter(|_| !active);
		for (grant, seq) in grants.iter().zip(&mut seqs) {
			let shown = grant.pushed.get(&fact.pane).copied();
			let waited = shown == Some(Kind::NeedsYou);
			let live = surfaces.contains(&grant.grant.as_str());
			// A surface alerts for every wait, asked for as a push or not.
			let calls = if waits && (grant.needs || live) {
				Some((Kind::NeedsYou, fact.message.as_str()))
			} else {
				turn.filter(|_| grant.turns)
			};
			// The wait its phone shows ended, or gave way to a new one
			// that is held back or that its surface announces.
			let clear = (waited && (changed || fact.state != AttentionState::Waiting))
				.then_some((Kind::Clear, ""));
			let told = match calls {
				Some((kind, message)) if live => {
					decision.announced.push(push(grant, fact, kind, 0, message));
					clear
				},
				Some(call) => Some(call),
				None => clear,
			};
			let Some((kind, message)) = told else {
				let moved_on = shown
					.is_some_and(|kind| kind != Kind::NeedsYou && turn_of(fact.state) != Some(kind));
				if moved_on {
					decision.forgotten.push((grant.grant.clone(), fact.pane));
				}
				continue;
			};
			*seq += 1;
			decision.pushes.push(push(grant, fact, kind, *seq, message));
		}
		if let Some(at) = due {
			// Nothing goes while the host's user stays: the next look is
			// when they may be gone.
			let at = if let Watch::Here { until } = watch {
				until
			} else {
				at
			};
			decision.next = Some(decision.next.map_or(at, |next| next.min(at)));
		}
		decision.watched.insert(fact.pane, Watched { due });
	}
	// Panes that are gone ask nothing any more.
	for (grant, seq) in grants.iter().zip(&mut seqs) {
		for (&pane, &kind) in &grant.pushed {
			if decision.watched.contains_key(&pane) {
				continue;
			}
			if kind == Kind::NeedsYou {
				*seq += 1;
				decision.pushes.push(Push {
					grant: grant.grant.clone(),
					pane,
					kind: Kind::Clear,
					seq: *seq,
					title: String::new(),
					body: String::new(),
				});
			} else {
				decision.forgotten.push((grant.grant.clone(), pane));
			}
		}
	}
	decision
}

#[cfg(test)]
mod tests {
	use std::slice;

	use stencil_encoding::base64::{Engine as _, URL_SAFE_NO_PAD};

	use super::*;
	use crate::{
		attention::AttentionState::{Failed, Finished, Idle, Waiting, Working},
		daemon::{identity::Identity, push::Store, wire::PushGrant},
	};

	/// The pane the tests watch.
	const PANE: u64 = 12;

	/// A daemon's push state between looks, as its loop keeps it.
	struct Host {
		/// The grants.
		store:     Store,
		/// The last decision's panes.
		watched:   BTreeMap<u64, Watched>,
		/// When the next look is due without a change.
		next:      Option<Instant>,
		/// The grants whose live surface announces what the panes ask.
		live:      Vec<String>,
		/// Where its user is: [`Desk::Unknown`] unless a test says.
		desk:      Desk,
		/// What the surfaces announced at the last look, as `(grant, kind)`.
		announced: Vec<(String, Kind)>,
	}

	/// The id of the grant whose id's bytes are `n`.
	fn id(n: u8) -> String {
		URL_SAFE_NO_PAD.encode([n; 16])
	}

	impl Host {
		/// A host with one grant per `(needs, turns)`, the first with id
		/// [`id`] 1.
		fn with(grants: &[(bool, bool)]) -> Self {
			let mut store = Store::open(None);
			for (n, &(needs, turns)) in (1..).zip(grants) {
				let grant = PushGrant {
					gateway: String::from("https://push.stencil.so"),
					grant: id(n),
					secret: URL_SAFE_NO_PAD.encode([n; 32]),
					key: [n; 32],
					device: String::from("phone"),
					needs,
					turns,
					activity: false,
				};
				assert_eq!(store.grant(grant, &Identity::local().actor(), 1), Ok(Vec::new()));
			}
			Self {
				store,
				watched: BTreeMap::new(),
				next: None,
				live: Vec::new(),
				desk: Desk::Unknown,
				announced: Vec::new(),
			}
		}

		/// Looks at `facts` at `now` with `lookers` attached and records
		/// what was decided: the pushes as `(grant, pane, kind, seq)`.
		fn look(
			&mut self,
			facts: &[Fact],
			lookers: &[Looker],
			now: Instant,
		) -> Vec<(String, u64, Kind, u64)> {
			let live: Vec<&str> = self.live.iter().map(String::as_str).collect();
			let watch = watch(lookers, self.desk);
			let decision = decide(&self.watched, facts, watch, self.store.grants(), &live, now);
			for push in &decision.pushes {
				self.store.pushed(push, 1);
			}
			self.announced = decision
				.announced
				.iter()
				.map(|p| (p.grant.clone(), p.kind))
				.collect();
			for (grant, pane) in &decision.forgotten {
				self.store.forget(grant, *pane);
			}
			self.watched = decision.watched;
			self.next = decision.next;
			decision
				.pushes
				.into_iter()
				.map(|p| (p.grant, p.pane, p.kind, p.seq))
				.collect()
		}
	}

	/// [`PANE`] having just entered `state` saying `message`.
	fn entered(state: AttentionState, message: &str) -> Fact {
		Fact { entered: vec![(state, message.to_owned())], ..still(state, message) }
	}

	/// [`PANE`] in `state` saying `message`, as at the last look.
	fn still(state: AttentionState, message: &str) -> Fact {
		Fact {
			pane: PANE,
			label: String::from("omp · stencil"),
			state,
			message: message.to_owned(),
			entered: Vec::new(),
		}
	}

	/// A push of `kind` numbered `seq` about [`PANE`] to grant [`id`] 1.
	fn pushed(kind: Kind, seq: u64) -> (String, u64, Kind, u64) {
		(id(1), PANE, kind, seq)
	}

	/// The focused window on the host.
	const WINDOW: Looker = Looker { remote: false, focused: true, away: false };

	/// A phone that never said where its app is.
	const PHONE: Looker = Looker { remote: true, focused: false, away: false };

	/// No pushes.
	const NONE: [(String, u64, Kind, u64); 0] = [];

	#[test]
	fn a_wait_nobody_looks_at_is_pushed_at_once_saying_what_the_window_says() {
		let now = Instant::now();
		let grants = Host::with(&[(true, false)]).store;
		let facts = [entered(Waiting, "Allow edit to src/main.rs?")];
		let decision = decide(&BTreeMap::new(), &facts, Watch::Nobody, grants.grants(), &[], now);
		assert_eq!(decision.pushes, [Push {
			grant: id(1),
			pane:  PANE,
			kind:  Kind::NeedsYou,
			seq:   1,
			title: String::from("omp · stencil"),
			body:  String::from("Waiting for you: Allow edit to src/main.rs?"),
		}]);
		assert_eq!(decision.next, None);
		// A program that only says it waits reads as the window puts it.
		let silent = decide(
			&BTreeMap::new(),
			&[entered(Waiting, "")],
			Watch::Nobody,
			grants.grants(),
			&[],
			now,
		);
		assert_eq!(silent.pushes[0].body, "Waiting for you");
	}

	#[test]
	fn a_push_leaves_out_the_icon_a_phone_cannot_draw() {
		let grants = Host::with(&[(true, false)]).store;
		let fact =
			Fact { label: String::from("\u{f0e7} BUN: Fix CPU"), ..entered(Waiting, "Allow?") };
		let decision =
			decide(&BTreeMap::new(), &[fact], Watch::Nobody, grants.grants(), &[], Instant::now());
		assert_eq!(decision.pushes[0].title, "BUN: Fix CPU");
	}

	#[test]
	fn a_live_surface_announces_a_wait_and_a_turn_and_only_the_other_grant_is_pushed() {
		let now = Instant::now();
		let mut host = Host::with(&[(true, true), (true, true)]);
		host.live = vec![id(1)];
		let theirs = |kind, seq| (id(2), PANE, kind, seq);

		let facts = [entered(Waiting, "Allow edit?")];
		let live = [id(1)];
		let live: Vec<&str> = live.iter().map(String::as_str).collect();
		let decision = decide(&host.watched, &facts, Watch::Nobody, host.store.grants(), &live, now);
		assert_eq!(decision.announced, [Push {
			grant: id(1),
			pane:  PANE,
			kind:  Kind::NeedsYou,
			seq:   0,
			title: String::from("omp · stencil"),
			body:  String::from("Waiting for you: Allow edit?"),
		}]);
		assert_eq!(host.look(&facts, &[], now), [theirs(Kind::NeedsYou, 1)]);
		assert_eq!(host.announced, [(id(1), Kind::NeedsYou)]);
		assert_eq!(host.store.get(&id(1)).map(|g| g.seq), Some(0), "no number is spent on it");

		// Nothing was pushed to the first, so nothing is taken back from it.
		assert_eq!(host.look(&[entered(Working, "")], &[], now), [theirs(Kind::Clear, 2)]);
		assert_eq!(host.announced, []);
		assert_eq!(host.look(&[entered(Failed, "")], &[], now), [theirs(Kind::Failed, 3)]);
		assert_eq!(host.announced, [(id(1), Kind::Failed)]);

		// Its surface gone, the next wait is pushed to it as before.
		host.live.clear();
		assert_eq!(host.look(&[entered(Waiting, "")], &[], now), [
			pushed(Kind::NeedsYou, 1),
			theirs(Kind::NeedsYou, 4)
		]);
		assert_eq!(host.announced, []);
	}

	#[test]
	fn a_surface_announces_a_wait_when_its_push_would_go_not_while_it_is_held_back() {
		let start = Instant::now();
		let mut host = Host::with(&[(true, false)]);
		host.live = vec![id(1)];
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[WINDOW], start), NONE);
		assert_eq!(host.announced, [], "its user may answer at the window");
		assert_eq!(host.next, Some(start + DEFER));
		assert_eq!(host.look(&[still(Waiting, "Allow?")], &[WINDOW], start + DEFER), NONE);
		assert_eq!(host.announced, [(id(1), Kind::NeedsYou)]);
		assert_eq!(host.next, None);
		// A turn that ends while somebody looks is nobody's news.
		assert_eq!(host.look(&[entered(Finished, "")], &[WINDOW], start + DEFER), NONE);
		assert_eq!(host.announced, []);
	}

	#[test]
	fn a_surface_alerts_for_every_wait_but_only_what_its_grant_takes_falls_back_to_a_push() {
		let now = Instant::now();
		let mut host = Host::with(&[(false, false), (true, false), (false, true)]);
		host.live = vec![id(1), id(2), id(3)];
		assert_eq!(host.look(&[entered(Waiting, "")], &[], now), NONE);
		let waits = |n| (id(n), Kind::NeedsYou);
		assert_eq!(host.announced, [waits(1), waits(2), waits(3)]);
		assert_eq!(host.look(&[entered(Finished, "")], &[], now), NONE);
		assert_eq!(host.announced, [(id(3), Kind::Finished)], "the others take no turns");

		let grant = |n: u8| host.store.get(&id(n)).expect("a grant");
		let back = |n: u8| {
			[Kind::NeedsYou, Kind::Finished, Kind::Failed, Kind::Clear]
				.map(|kind| falls_back(grant(n), kind))
		};
		assert_eq!(back(1), [false, false, false, false]);
		assert_eq!(back(2), [true, false, false, false]);
		assert_eq!(back(3), [false, true, true, false]);
	}

	#[test]
	fn a_notification_pushed_before_the_surface_ran_is_taken_back_when_the_surface_takes_over() {
		let now = Instant::now();
		let mut host = Host::with(&[(true, false)]);
		assert_eq!(host.look(&[entered(Waiting, "")], &[], now), [pushed(Kind::NeedsYou, 1)]);
		host.live = vec![id(1)];
		// A new wait is the surface's to tell: the old notification goes.
		let again = Fact {
			entered: vec![(Working, String::new()), (Waiting, String::new())],
			..still(Waiting, "")
		};
		assert_eq!(host.look(&[again], &[], now), [pushed(Kind::Clear, 2)]);
		assert_eq!(host.announced, [(id(1), Kind::NeedsYou)]);
		assert_eq!(host.look(&[entered(Working, "")], &[], now), NONE);
	}

	#[test]
	fn only_a_focused_window_or_a_phone_in_front_holds_a_push_back() {
		let now = Instant::now();
		let holds = |lookers: &[Looker]| {
			Host::with(&[(true, false)])
				.look(&[entered(Waiting, "")], lookers, now)
				.is_empty()
		};
		assert!(holds(&[WINDOW]));
		assert!(holds(&[PHONE]), "a phone that never said where its app is");
		assert!(holds(&[Looker { focused: true, ..PHONE }]));
		assert!(!holds(&[Looker { away: true, ..PHONE }]));
		assert!(!holds(&[Looker { away: true, focused: true, ..PHONE }]));
		assert!(!holds(&[Looker { focused: false, ..WINDOW }]));
		assert!(!holds(&[Looker { focused: false, away: true, ..WINDOW }]));
		assert!(holds(&[Looker { away: true, ..PHONE }, WINDOW]), "one of several");
	}

	#[test]
	fn the_hosts_user_counts_as_there_for_a_minute_after_touching_it() {
		let now = Instant::now();
		assert_eq!(Desk::of(Some(Duration::ZERO), now), Desk::Here { until: now + AWAY_AFTER });
		let nearly = AWAY_AFTER.saturating_sub(Duration::from_millis(1));
		assert_eq!(Desk::of(Some(nearly), now), Desk::Here { until: now + Duration::from_millis(1) });
		assert_eq!(Desk::of(Some(AWAY_AFTER), now), Desk::Away);
		assert_eq!(Desk::of(None, now), Desk::Unknown);
	}

	#[test]
	fn a_user_at_the_host_is_watching_only_with_a_window_of_it_open() {
		let until = Instant::now() + AWAY_AFTER;
		let here = Desk::Here { until };
		let behind = Looker { focused: false, ..WINDOW };
		let away = Looker { away: true, ..PHONE };
		assert_eq!(watch(&[behind], here), Watch::Here { until }, "focused or not");
		assert_eq!(watch(&[behind, away], here), Watch::Here { until });
		// Nothing on the host tells them: its phones hear at once.
		assert_eq!(watch(&[], here), Watch::Nobody);
		assert_eq!(watch(&[away], here), Watch::Nobody);
		assert_eq!(watch(&[PHONE], here), Watch::Maybe, "a phone in front, as ever");
		// Gone from a host that can tell: its focused window has nobody
		// before it.
		assert_eq!(watch(&[WINDOW], Desk::Away), Watch::Nobody);
		assert_eq!(watch(&[WINDOW, PHONE], Desk::Away), Watch::Maybe);
		assert_eq!(watch(&[WINDOW], Desk::Unknown), Watch::Maybe);
	}

	#[test]
	fn a_user_at_the_host_holds_a_wait_until_they_are_gone_however_long() {
		let start = Instant::now();
		let behind = [Looker { focused: false, ..WINDOW }];
		let mut host = Host::with(&[(true, false)]);
		let until = start + AWAY_AFTER;
		host.desk = Desk::Here { until };
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &behind, start), NONE);
		assert_eq!(host.next, Some(until), "the next look is when they may be gone");
		// Its thirty seconds pass, and they touched the machine again.
		let later = start + DEFER * 4;
		let still_here = later + AWAY_AFTER;
		host.desk = Desk::Here { until: still_here };
		assert_eq!(host.look(&[still(Waiting, "Allow?")], &behind, later), NONE);
		assert_eq!(host.next, Some(still_here));
		// Gone: the phone hears at once, once.
		host.desk = Desk::Away;
		let pushes = host.look(&[still(Waiting, "Allow?")], &behind, still_here);
		assert_eq!(pushes, [pushed(Kind::NeedsYou, 1)]);
		assert_eq!(host.next, None);
		assert_eq!(host.look(&[still(Waiting, "Allow?")], &behind, still_here + DEFER), NONE);
	}

	#[test]
	fn a_wait_answered_while_its_user_is_at_the_host_never_reaches_a_phone() {
		let start = Instant::now();
		let window = [Looker { focused: false, ..WINDOW }];
		let mut host = Host::with(&[(true, true)]);
		host.desk = Desk::Here { until: start + AWAY_AFTER };
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &window, start), NONE);
		// Answered, and its turn ends before their eyes: neither is told.
		let soon = start + Duration::from_secs(5);
		assert_eq!(host.look(&[entered(Working, "")], &window, soon), NONE);
		assert_eq!(host.next, None);
		assert_eq!(host.look(&[entered(Finished, "Done")], &window, soon), NONE);
		host.desk = Desk::Away;
		assert_eq!(host.look(&[still(Finished, "Done")], &window, start + AWAY_AFTER), NONE);
	}

	#[test]
	fn a_user_who_leaves_the_host_for_a_phone_in_front_keeps_the_waits_first_deadline() {
		let start = Instant::now();
		let both = [Looker { focused: false, ..WINDOW }, PHONE];
		let mut host = Host::with(&[(true, false)]);
		host.desk = Desk::Here { until: start + AWAY_AFTER };
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &both, start), NONE);
		// Gone from the host within the wait's thirty seconds: the phone
		// in front may still answer.
		host.desk = Desk::Away;
		let soon = start + Duration::from_secs(10);
		assert_eq!(host.look(&[still(Waiting, "Allow?")], &both, soon), NONE);
		assert_eq!(host.next, Some(start + DEFER));
		let pushes = host.look(&[still(Waiting, "Allow?")], &both, start + DEFER);
		assert_eq!(pushes, [pushed(Kind::NeedsYou, 1)]);
	}

	#[test]
	fn with_somebody_looking_a_wait_is_pushed_after_thirty_seconds_if_it_still_waits() {
		let start = Instant::now();
		let mut host = Host::with(&[(true, false)]);
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[WINDOW], start), NONE);
		assert_eq!(host.next, Some(start + DEFER));
		let soon = start + DEFER.saturating_sub(Duration::from_millis(1));
		assert_eq!(host.look(&[still(Waiting, "Allow?")], &[WINDOW], soon), NONE);
		assert_eq!(host.next, Some(start + DEFER));
		// The window is still there: the user is not.
		let pushes = host.look(&[still(Waiting, "Allow?")], &[WINDOW], start + DEFER);
		assert_eq!(pushes, [pushed(Kind::NeedsYou, 1)]);
		assert_eq!(host.next, None);
		let later = start + DEFER * 2;
		assert_eq!(host.look(&[still(Waiting, "Allow?")], &[WINDOW], later), NONE);
	}

	#[test]
	fn a_held_back_wait_goes_the_moment_its_looker_says_it_is_away() {
		let start = Instant::now();
		let soon = start + Duration::from_secs(3);
		let mut host = Host::with(&[(true, false)]);
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[PHONE], start), NONE);
		let away = Looker { away: true, ..PHONE };
		let pushes = host.look(&[still(Waiting, "Allow?")], &[away], soon);
		assert_eq!(pushes, [pushed(Kind::NeedsYou, 1)]);
		assert_eq!(host.next, None);
		assert_eq!(host.look(&[still(Waiting, "Allow?")], &[away], start + DEFER), NONE, "once");
		// A window on the host that is no longer the focused one left too.
		let mut host = Host::with(&[(true, false)]);
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[WINDOW], start), NONE);
		let behind = Looker { focused: false, ..WINDOW };
		let pushes = host.look(&[still(Waiting, "Allow?")], &[behind], soon);
		assert_eq!(pushes, [pushed(Kind::NeedsYou, 1)]);
	}

	#[test]
	fn a_held_back_wait_goes_the_moment_its_looker_detaches_if_it_still_waits() {
		let start = Instant::now();
		let soon = start + Duration::from_secs(3);
		let mut host = Host::with(&[(true, false)]);
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[PHONE], start), NONE);
		assert_eq!(host.look(&[still(Waiting, "Allow?")], &[], soon), [pushed(Kind::NeedsYou, 1)]);
		assert_eq!(host.next, None);
		// Answered in the turn the looker went: nothing to tell.
		let mut host = Host::with(&[(true, false)]);
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[PHONE], start), NONE);
		assert_eq!(host.look(&[entered(Working, "")], &[], soon), NONE);
		assert_eq!(host.look(&[still(Working, "")], &[], start + DEFER), NONE);
	}

	#[test]
	fn a_wait_stays_held_at_its_first_deadline_while_any_looker_is_active() {
		let start = Instant::now();
		let soon = start + Duration::from_secs(3);
		let later = start + Duration::from_secs(6);
		let away = Looker { away: true, ..PHONE };
		let mut host = Host::with(&[(true, false)]);
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[PHONE, WINDOW], start), NONE);
		// One of the two leaves.
		assert_eq!(host.look(&[still(Waiting, "Allow?")], &[away, WINDOW], soon), NONE);
		assert_eq!(host.next, Some(start + DEFER));
		// The other detaches as the first comes back: somebody looked all
		// along, and the wait is not timed anew.
		assert_eq!(host.look(&[still(Waiting, "Allow?")], &[PHONE], later), NONE);
		assert_eq!(host.next, Some(start + DEFER));
		let pushes = host.look(&[still(Waiting, "Allow?")], &[PHONE], start + DEFER);
		assert_eq!(pushes, [pushed(Kind::NeedsYou, 1)]);
	}

	#[test]
	fn a_wait_answered_within_thirty_seconds_pushes_nothing() {
		let start = Instant::now();
		let mut host = Host::with(&[(true, true)]);
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[PHONE], start), NONE);
		let answered = start + Duration::from_secs(10);
		assert_eq!(host.look(&[entered(Working, "")], &[PHONE], answered), NONE);
		assert_eq!(host.next, None);
		assert_eq!(host.look(&[still(Working, "")], &[PHONE], start + DEFER), NONE);
	}

	#[test]
	fn leaving_a_wait_takes_back_only_a_notification_that_was_pushed() {
		let now = Instant::now();
		let mut host = Host::with(&[(true, false)]);
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[], now), [pushed(Kind::NeedsYou, 1)]);
		assert_eq!(host.look(&[entered(Working, "")], &[], now), [pushed(Kind::Clear, 2)]);
		assert_eq!(host.look(&[entered(Idle, "")], &[], now), NONE);
		// Held back and answered: nothing reached the phone.
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[WINDOW], now), NONE);
		assert_eq!(host.look(&[entered(Working, "")], &[WINDOW], now), NONE);
		// A pane closed while it waited.
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[], now), [pushed(Kind::NeedsYou, 3)]);
		assert_eq!(host.look(&[], &[], now), [pushed(Kind::Clear, 4)]);
		assert_eq!(host.look(&[], &[], now), NONE);
	}

	#[test]
	fn turns_are_pushed_only_to_grants_that_take_them_and_only_while_nobody_looks() {
		let now = Instant::now();
		let mut host = Host::with(&[(true, false), (true, true)]);
		let turns = |kind: Kind, seq: u64| (id(2), PANE, kind, seq);
		assert_eq!(host.look(&[entered(Finished, "Done")], &[WINDOW], now), NONE);
		assert_eq!(host.look(&[entered(Working, "")], &[], now), NONE);
		assert_eq!(host.look(&[entered(Finished, "Done")], &[], now), [turns(Kind::Finished, 1)]);
		assert_eq!(host.look(&[still(Finished, "Done")], &[], now), NONE);
		assert_eq!(host.look(&[entered(Working, "")], &[], now), [], "no turn is taken back");
		let failed = decide(
			&host.watched,
			&[entered(Failed, "")],
			Watch::Nobody,
			host.store.grants(),
			&[],
			now,
		);
		assert_eq!(failed.pushes.len(), 1);
		assert_eq!((failed.pushes[0].kind, failed.pushes[0].body.as_str()), (Kind::Failed, "Failed"));
		// A turn that ends a pushed wait replaces its notification where it
		// is told, and takes it back where it is not.
		assert_eq!(host.look(&[entered(Waiting, "")], &[], now), [
			pushed(Kind::NeedsYou, 1),
			turns(Kind::NeedsYou, 2)
		]);
		assert_eq!(host.look(&[entered(Finished, "")], &[], now), [
			pushed(Kind::Clear, 2),
			turns(Kind::Finished, 3)
		]);
	}

	#[test]
	fn a_pane_that_waits_works_and_waits_again_is_pushed_twice_with_rising_numbers() {
		let now = Instant::now();
		let mut host = Host::with(&[(true, false)]);
		assert_eq!(host.look(&[entered(Waiting, "Allow edit?")], &[], now), [pushed(
			Kind::NeedsYou,
			1
		)]);
		assert_eq!(host.look(&[entered(Working, "")], &[], now), [pushed(Kind::Clear, 2)]);
		assert_eq!(host.look(&[entered(Waiting, "Allow push?")], &[], now), [pushed(
			Kind::NeedsYou,
			3
		)]);
		// Both changes within one look: the new question replaces the old.
		let flapped = Fact {
			entered: vec![(Working, String::new()), (Waiting, String::from("Allow tag?"))],
			..still(Waiting, "Allow tag?")
		};
		assert_eq!(host.look(slice::from_ref(&flapped), &[], now), [pushed(Kind::NeedsYou, 4)]);
		// With somebody looking the old question goes and the new one waits
		// its turn.
		assert_eq!(host.look(&[flapped], &[WINDOW], now), [pushed(Kind::Clear, 5)]);
		assert_eq!(host.look(&[still(Waiting, "Allow tag?")], &[], now + DEFER), [pushed(
			Kind::NeedsYou,
			6
		)]);
	}

	#[test]
	fn a_grant_that_takes_no_waits_hears_of_none() {
		let now = Instant::now();
		let mut host = Host::with(&[(false, true)]);
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[], now), NONE);
		assert_eq!(host.look(&[entered(Working, "")], &[], now), NONE);
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[WINDOW], now), NONE);
		assert_eq!(host.look(&[still(Waiting, "Allow?")], &[WINDOW], now + DEFER), NONE);
		assert_eq!(host.look(&[entered(Failed, "")], &[], now), [pushed(Kind::Failed, 1)]);
	}

	#[test]
	fn a_restarted_daemon_does_not_repeat_what_a_phone_shows_and_clears_what_ended() {
		let now = Instant::now();
		let mut host = Host::with(&[(true, true)]);
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[], now), [pushed(Kind::NeedsYou, 1)]);
		// Upgraded in place: the program still waits, read from its screen.
		host.watched.clear();
		assert_eq!(host.look(&[still(Waiting, "Allow?")], &[], now), NONE);
		assert_eq!(host.look(&[entered(Working, "")], &[], now), [pushed(Kind::Clear, 2)]);
		// Restarted after a stop: the program is gone.
		assert_eq!(host.look(&[entered(Waiting, "Allow?")], &[], now), [pushed(Kind::NeedsYou, 3)]);
		host.watched.clear();
		assert_eq!(host.look(&[still(Idle, "")], &[], now), [pushed(Kind::Clear, 4)]);
	}
}
