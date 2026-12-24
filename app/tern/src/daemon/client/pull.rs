//! The window's half of pulled pane screens ([`wire::PULL_LEVEL`]): which
//! pane's screen to ask the daemon for next ([`Request::Sync`]), which
//! scrollback page ([`Request::HistoryPage`]), and what to say it shows
//! ([`Request::Shown`]). It only decides; [`super::Shared`] sends what it
//! asks for and keeps the mirrors.
//!
//! Each pane's mirror (its inbox and screen) outlives a connection: after a
//! reconnect within the same daemon run the window asks for only the output
//! its mirror missed (`have`), else for a fresh screen.

use std::collections::HashMap;

use crate::daemon::{
	sync::SyncCursor,
	wire::{self, Request},
};

/// The most [`Request::Sync`]s in flight: the link carries one pane's
/// screen while the daemon builds the next, and a pane the user turns to
/// waits behind at most these.
pub(super) const SYNCS: usize = 2;

/// The most bytes of scrollback one [`Request::HistoryPage`] asks for.
pub(super) const PAGE: u32 = 256 << 10;

/// Where a pane's mirror stands on the current connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
	/// It waits for its turn to be synced (or, from a daemon that pushes,
	/// for the screen it sends).
	Due,
	/// Its [`Request::Sync`] is in flight.
	Asked,
	/// In sync: the daemon sends its output as it comes.
	Synced,
}

/// One pane's mirror, as far as syncing goes.
#[derive(Debug)]
struct Mirror {
	/// Where it stands.
	phase:  Phase,
	/// Sync cursor `(epoch, seq, numbering)` of this mirror; `None` until
	/// synced or spawned in the current daemon run.
	cursor: Option<SyncCursor>,
	/// The absolute line its next older scrollback page ends before.
	before: u64,
	/// Older scrollback remains at the daemon.
	more:   bool,
	/// Its first page is still to come without the view asking.
	first:  bool,
	/// The view scrolled to the top of its scrollback: the next older page
	/// is wanted.
	wanted: bool,
	/// The window holds a terminal for it (it started the pane, or the pane
	/// was in sync once): after a reconnect it syncs again whether or not
	/// the window ever said its order.
	held:   bool,
	/// Its pane sleeps ([`wire::Reply::Hibernated`]) and no live screen came
	/// since: syncing it again waits until the window shows it.
	asleep: bool,
}

impl Mirror {
	/// A mirror with nothing in it yet.
	const fn due() -> Self {
		Self {
			phase:  Phase::Due,
			cursor: None,
			before: 0,
			more:   false,
			first:  false,
			wanted: false,
			held:   false,
			asleep: false,
		}
	}
}

/// The sync scheduler of one daemon connection's panes (kept across its
/// reconnects).
#[derive(Debug, Default)]
pub(super) struct Pull {
	/// The daemon of the current connection lets the window pull.
	on:         bool,
	/// A connection is up (welcomed, not lost since).
	live:       bool,
	/// The daemon run the mirrors' `seq`s count in (the last
	/// [`wire::Reply::Panes`]'s).
	epoch:      Option<u64>,
	/// The current connection's [`wire::Reply::Panes`] came.
	listed:     bool,
	/// The panes the window may sync, in the daemon's order.
	panes:      Vec<u64>,
	/// Every pane's mirror the window keeps.
	mirrors:    HashMap<u64, Mirror>,
	/// The panes in the order the window wants their screens
	/// ([`Self::prioritize`]).
	order:      Vec<u64>,
	/// How many of `order` are on screen.
	shown:      usize,
	/// An explicit request for all screens in the daemon's order. A window
	/// with a layout instead names every pane it can actually consume.
	all:        bool,
	/// What the last [`Request::Shown`] on this connection said.
	told:       Option<Vec<u64>>,
	/// The scrollback page in flight: its pane and the request's name
	/// ([`Request::HistoryPage`]'s `request`).
	page:       Option<(u64, u64)>,
	/// Names the latest [`Request::HistoryPage`], counting up from 1 across
	/// connections.
	request:    u64,
	/// Counts connections (bumped as one is welcomed or lost): what was
	/// asked on an earlier one must not reach a later one.
	generation: u64,
}

impl Pull {
	/// A new connection's daemon welcomed the window at protocol `version`:
	/// every mirror waits to be synced again, and the daemon hears what the
	/// window shows.
	pub(super) fn welcomed(&mut self, version: u32, out: &mut Vec<Request>) {
		self.on = version >= wire::PULL_LEVEL;
		self.restart();
		self.live = true;
		self.tell_shown(out);
	}

	/// The connection dropped: what was in flight is gone with it, and no
	/// mirror is in sync until the next connection syncs it.
	pub(super) fn lost(&mut self) {
		self.restart();
		self.live = false;
	}

	/// The connection the requests asked for now are for.
	pub(super) const fn generation(&self) -> u64 {
		self.generation
	}

	/// Forgets what was in flight on the last connection. A scrollback page
	/// is due again: a mirror that resumes by replay gets no fresh screen to
	/// start its paging over, and the page may hold a surface's anchor.
	fn restart(&mut self) {
		self.generation += 1;
		self.listed = false;
		self.told = None;
		if let Some((pane, _)) = self.page.take()
			&& let Some(mirror) = self.mirrors.get_mut(&pane)
		{
			mirror.first = true;
		}
		for mirror in self.mirrors.values_mut() {
			mirror.phase = Phase::Due;
			mirror.wanted = false;
		}
	}

	/// The daemon (run `epoch`) lists the panes the window may sync.
	pub(super) fn listed(&mut self, epoch: u64, mut panes: Vec<u64>, out: &mut Vec<Request>) {
		if !self.on {
			return;
		}
		// One this connection synced already (the window just started it)
		// stays.
		self
			.mirrors
			.retain(|pane, m| panes.contains(pane) || m.phase == Phase::Synced);
		for (&pane, _) in self
			.mirrors
			.iter()
			.filter(|(_, m)| m.phase == Phase::Synced)
		{
			if !panes.contains(&pane) {
				panes.push(pane);
			}
		}
		for &pane in &panes {
			let mirror = self.mirrors.entry(pane).or_insert_with(Mirror::due);
			if mirror.phase == Phase::Synced {
				// A pane this connection already synced counts in `epoch`.
				let prev = mirror.cursor.unwrap_or_default();
				mirror.cursor = Some(SyncCursor::new(epoch, prev.seq, prev.numbering));
			} else if mirror.cursor.is_some_and(|c| !c.same_epoch(epoch)) {
				// Output counts of another run say nothing about this one's.
				mirror.cursor = None;
			}
		}
		self.epoch = Some(epoch);
		self.panes = panes;
		self.listed = true;
		self.pump(out);
	}

	/// Pane `pane`'s output up to `seq` reached its mirror. One that waits
	/// for a fresh screen ([`Self::refresh`]) has nothing to resume from
	/// whatever still reaches it.
	pub(super) fn output(&mut self, pane: u64, seq: u64) {
		if self.on
			&& let Some(mirror) = self.mirrors.get_mut(&pane)
			&& (mirror.phase != Phase::Due || mirror.cursor.is_some())
		{
			let epoch = self.epoch.unwrap_or(0);
			mirror.cursor = Some(
				mirror
					.cursor
					.map_or_else(|| SyncCursor::new(epoch, seq, 0), |c| c.with_seq(seq)),
			);
		}
	}

	/// Pane `pane`'s screen came. One from a daemon that pushes puts its
	/// mirror in sync; a pulled one's [`wire::Reply::Synced`] follows.
	pub(super) fn snapshot(&mut self, pane: u64) {
		if !self.on {
			self.mirrors.entry(pane).or_insert_with(Mirror::due).phase = Phase::Synced;
			return;
		}
		self.drop_page(pane);
		if let Some(mirror) = self.mirrors.get_mut(&pane) {
			// A live screen: the pane is awake again.
			mirror.asleep = false;
		}
	}

	/// Stops waiting for pane `pane`'s scrollback page: it was asked of a
	/// screen the mirror no longer shows.
	fn drop_page(&mut self, pane: u64) {
		self.page.take_if(|(of, _)| *of == pane);
	}

	/// Pane `pane` sleeps: what the window shows of it came
	/// ([`wire::Reply::Hibernated`]), so its mirror is in sync, but the
	/// window holds no live terminal a reconnect must sync again unless the
	/// pane is on screen.
	pub(super) fn hibernated(&mut self, pane: u64, out: &mut Vec<Request>) {
		if !self.on {
			return;
		}
		if !self.panes.contains(&pane) {
			self.panes.push(pane);
		}
		// Neither the cursor nor outstanding scrollback pages from the
		// retired live terminal can be used with a frozen screen.
		self
			.mirrors
			.insert(pane, Mirror { phase: Phase::Synced, asleep: true, ..Mirror::due() });
		if self.page.take_if(|(of, _)| *of == pane).is_some() {
			// No history reply is due to release the one shared page slot.
			self.pump(out);
		}
	}

	/// Clears pane `pane`'s live sync cursor so a reconnect asks for a fresh
	/// snapshot rather than replaying against a discarded inbox.
	pub(super) fn invalidate(&mut self, pane: u64) {
		if let Some(mirror) = self.mirrors.get_mut(&pane) {
			mirror.cursor = None;
		}
	}

	/// The mirrors of `panes` lost cells the daemon still has: each is synced
	/// again from a fresh screen, not from the output it missed. A sleeping
	/// pane's comes as it wakes, and one whose sync is in flight is left to
	/// it.
	pub(super) fn refresh(&mut self, panes: &[u64], out: &mut Vec<Request>) {
		if !self.on {
			return;
		}
		for pane in panes {
			if let Some(mirror) = self.mirrors.get_mut(pane)
				&& !mirror.asleep
				&& mirror.phase != Phase::Asked
			{
				mirror.cursor = None;
				mirror.phase = Phase::Due;
			}
		}
		self.pump(out);
	}

	/// The window dropped sleeping pane `pane`'s mirror: it is synced afresh
	/// (no output to resume from) once the window shows the pane again.
	pub(super) fn evict_hibernated(&mut self, pane: u64) {
		let Some(mirror) = self.mirrors.get_mut(&pane) else {
			return;
		};
		// Leave a newer live mirror or a sync already in flight alone.
		if mirror.asleep && mirror.phase == Phase::Synced {
			mirror.phase = Phase::Due;
		}
	}

	/// Pane `pane` is in sync at output `seq` (`lines`: where its first
	/// scrollback page ends, in the daemon's scrollback numbering
	/// `numbering`; `replayed`: its mirror kept its screen, and its paging
	/// goes on as it was), or `gone`.
	pub(super) fn synced(
		&mut self,
		pane: u64,
		(seq, lines, numbering): (u64, u64, u64),
		replayed: bool,
		gone: bool,
		out: &mut Vec<Request>,
	) {
		if !self.on {
			return;
		}
		if gone {
			self.forget(pane);
		} else {
			if !self.panes.contains(&pane) {
				// Another window started it.
				self.panes.push(pane);
			}
			let epoch = self.epoch.unwrap_or(0);
			let mirror = self.mirrors.entry(pane).or_insert_with(Mirror::due);
			// Hibernated already completed this sync without a live
			// cursor. Record scrollback numbering so cold HistoryPage
			// requests can run when lines > 0; reconnect still sends
			// have: None while mirror.asleep is true.
			if mirror.asleep {
				if !replayed {
					mirror.cursor = Some(SyncCursor::new(epoch, seq, numbering));
					mirror.before = lines;
					mirror.more = lines > 0;
					mirror.first = mirror.more;
					mirror.wanted = false;
					self.drop_page(pane);
				}
				self.pump(out);
				return;
			}
			mirror.phase = Phase::Synced;
			mirror.held = true;
			if replayed {
				let prev_numbering = mirror.cursor.map_or(0, |c| c.numbering);
				mirror.cursor = Some(SyncCursor::new(epoch, seq, prev_numbering));
			} else {
				// A fresh screen: its scrollback starts over, and a page in
				// flight is not coming (the daemon renumbered the scrollback
				// under it and sent this screen instead) or is of the last one.
				mirror.cursor = Some(SyncCursor::new(epoch, seq, numbering));
				mirror.before = lines;
				mirror.more = lines > 0;
				mirror.first = mirror.more;
				mirror.wanted = false;
				self.drop_page(pane);
			}
		}
		self.pump(out);
	}

	/// Pane `pane`'s scrollback page came, answering `request`: older lines
	/// start at `top`, in the daemon's scrollback numbering `numbering`, and
	/// `more` remain (a page nothing asked for, as a daemon that pushes sends
	/// its whole scrollback, changes nothing). False when the page is of a
	/// screen before the one the mirror shows, whose scrollback it must not
	/// join. One naming no request (0, from an older daemon) cannot be told
	/// apart and passes.
	#[must_use]
	pub(super) fn paged(
		&mut self,
		pane: u64,
		request: u64,
		(top, numbering): (u64, u64),
		more: bool,
		out: &mut Vec<Request>,
	) -> bool {
		if request != 0 && self.page != Some((pane, request)) {
			return false;
		}
		if !self.on || self.page.is_none_or(|(of, _)| of != pane) {
			return true;
		}
		self.page = None;
		if let Some(mirror) = self.mirrors.get_mut(&pane) {
			mirror.before = top;
			if let Some(cursor) = mirror.cursor.as_mut() {
				*cursor = cursor.with_numbering(numbering);
			}
			mirror.more = more;
		}
		self.pump(out);
		true
	}

	/// The window started pane `pane` itself: its blank screen is in sync.
	pub(super) fn spawned(&mut self, pane: u64) {
		let fresh = Mirror {
			phase: Phase::Synced,
			cursor: Some(SyncCursor::new(self.epoch.unwrap_or(0), 0, 0)),
			held: true,
			..Mirror::due()
		};
		self.mirrors.insert(pane, fresh);
		if self.on && !self.panes.contains(&pane) {
			self.panes.push(pane);
		}
	}

	/// The window no longer keeps pane `pane`.
	pub(super) fn forget(&mut self, pane: u64) {
		self.mirrors.remove(&pane);
		self.panes.retain(|&p| p != pane);
		self.drop_page(pane);
	}

	/// The window wants the panes' screens in `order`, the first `shown`
	/// on screen.
	pub(super) fn prioritize(
		&mut self,
		order: &[u64],
		shown: usize,
		all: bool,
		out: &mut Vec<Request>,
	) {
		let shown = shown.min(order.len());
		if self.all == all && self.order == order && self.shown == shown {
			return;
		}
		self.all = all;
		self.order.clear();
		self.order.extend_from_slice(order);
		self.shown = shown;
		self.tell_shown(out);
		self.pump(out);
	}

	/// The view scrolled to the top of pane `pane`'s scrollback.
	pub(super) fn want(&mut self, pane: u64, out: &mut Vec<Request>) {
		if !self.on {
			return;
		}
		if let Some(mirror) = self.mirrors.get_mut(&pane)
			&& mirror.more
			&& !mirror.wanted
			&& self.page.is_none_or(|(of, _)| of != pane)
		{
			mirror.wanted = true;
			self.pump(out);
		}
	}

	/// Whether the daemon runs pane `pane` as far as the window knows: one
	/// that lets the window pull lists the panes it runs after each welcome
	/// ([`wire::Reply::Panes`]), and until that list came every pane counts
	/// as running there. Never for a daemon that pushes its screens.
	pub(super) fn runs(&self, pane: u64) -> bool {
		self.on && (!self.listed || self.panes.contains(&pane))
	}

	/// Pane `pane`'s mirror is current.
	pub(super) fn in_sync(&self, pane: u64) -> bool {
		self
			.mirrors
			.get(&pane)
			.is_some_and(|m| m.phase == Phase::Synced)
	}

	/// Tells the daemon which panes the window shows, when that changed
	/// since it last heard on this connection.
	fn tell_shown(&mut self, out: &mut Vec<Request>) {
		if !self.on || !self.live {
			return;
		}
		let shown = &self.order[..self.shown];
		let unchanged = match &self.told {
			Some(told) => told == shown,
			// Nothing shown yet: nothing to say.
			None => shown.is_empty(),
		};
		if !unchanged {
			out.push(Request::Shown { panes: shown.to_vec() });
			self.told = Some(shown.to_vec());
		}
	}

	/// The panes in the order their screens are wanted: the window's order,
	/// then in the daemon's order the mirrors it already holds (they sync
	/// again after a reconnect even without an order), or every other pane
	/// for an explicit request for all. A daemon may also list programs
	/// outside the window: pulling their screens would charge this window
	/// for output no terminal ever parses, its credit never returned.
	fn queue(&self) -> impl Iterator<Item = u64> + '_ {
		let ordered = self.order.iter().filter(|p| self.panes.contains(p));
		let rest = self.panes.iter().filter(|p| {
			(self.all || self.mirrors.get(p).is_some_and(|m| m.held)) && !self.order.contains(p)
		});
		ordered.chain(rest).copied()
	}

	/// The pane's mirror, when it is in sync.
	fn synced_mirror(&self, pane: u64) -> Option<&Mirror> {
		self.mirrors.get(&pane).filter(|m| m.phase == Phase::Synced)
	}

	/// Asks for what is due while there is room in flight.
	pub(super) fn pump(&mut self, out: &mut Vec<Request>) {
		let Some(epoch) = self.epoch.filter(|_| self.on && self.listed) else {
			return;
		};
		let on_screen = &self.order[..self.shown];
		let asked = self
			.mirrors
			.values()
			.filter(|m| m.phase == Phase::Asked)
			.count();
		if asked < SYNCS {
			let due: Vec<u64> = self
				.queue()
				.filter(|p| {
					self
						.mirrors
						.get(p)
						.is_some_and(|m| m.phase == Phase::Due && (!m.asleep || on_screen.contains(p)))
				})
				.take(SYNCS - asked)
				.collect();
			for pane in due {
				let Some(mirror) = self.mirrors.get_mut(&pane) else {
					continue;
				};
				mirror.phase = Phase::Asked;
				out.push(Request::Sync {
					pane,
					epoch,
					have: mirror
						.cursor
						.filter(|c| !mirror.asleep && c.same_epoch(epoch))
						.map(|c| c.seq),
				});
			}
		}
		if self.page.is_some() {
			return;
		}
		let first = |m: &Mirror| m.first && m.more;
		let wanted = |m: &Mirror| m.wanted && m.more;
		// Sleeping panes off screen wait to be shown, not for their pages.
		let all_synced = self.queue().all(|p| {
			self.synced_mirror(p).is_some() || self.mirrors.get(&p).is_some_and(|m| m.asleep)
		});
		// The first page of a pane on screen, then a page the view scrolled
		// to, then (once every screen came) the others' first pages.
		let next = self.order[..self.shown]
			.iter()
			.copied()
			.find(|&p| self.synced_mirror(p).is_some_and(first))
			.or_else(|| {
				self
					.queue()
					.find(|&p| self.synced_mirror(p).is_some_and(wanted))
			})
			.or_else(|| {
				all_synced
					.then(|| {
						self
							.queue()
							.find(|&p| self.synced_mirror(p).is_some_and(first))
					})
					.flatten()
			});
		let Some(pane) = next else {
			return;
		};
		let Some(mirror) = self.mirrors.get_mut(&pane) else {
			return;
		};
		mirror.first = false;
		mirror.wanted = false;
		self.request += 1;
		self.page = Some((pane, self.request));
		out.push(Request::HistoryPage {
			pane,
			before: mirror.before,
			max: PAGE,
			generation: mirror.cursor.map_or(0, |c| c.numbering),
			request: self.request,
		});
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A window that never says its order (one running only its own panes,
	/// as Tern's cloud jobs do) gets those back in sync after a reconnect;
	/// panes it holds no mirror of wait for an order.
	#[test]
	fn held_mirrors_sync_again_without_an_order() {
		let mut pull = Pull::default();
		let mut out = Vec::new();
		pull.welcomed(wire::PULL_LEVEL, &mut out);
		pull.listed(7, vec![1], &mut out);
		pull.spawned(2);
		assert_eq!(out, []);
		pull.lost();
		pull.welcomed(wire::PULL_LEVEL, &mut out);
		pull.listed(7, vec![1, 2], &mut out);
		assert_eq!(out, [Request::Sync { pane: 2, epoch: 7, have: Some(0) }]);
	}

	#[test]
	fn hibernating_during_a_page_request_releases_scroll_back_for_other_panes() {
		let mut pull = Pull::default();
		let mut out = Vec::new();
		pull.welcomed(wire::HIBERNATE_LEVEL, &mut out);
		pull.listed(7, vec![1, 2], &mut out);
		pull.prioritize(&[1, 2], 2, false, &mut out);
		pull.synced(1, (23, 40, 2), false, false, &mut out);
		pull.synced(2, (57, 60, 3), false, false, &mut out);
		assert!(matches!(out.last(), Some(Request::HistoryPage { pane: 1, .. })));
		out.clear();
		pull.hibernated(1, &mut out);
		assert!(matches!(out.as_slice(), [Request::HistoryPage {
			pane: 2,
			before: 60,
			generation: 3,
			..
		}]));
	}

	#[test]
	fn reconnect_after_hibernation_never_resumes_the_retired_live_screen() {
		let mut pull = Pull::default();
		let mut out = Vec::new();
		pull.welcomed(wire::HIBERNATE_LEVEL, &mut out);
		pull.listed(7, vec![1], &mut out);
		pull.prioritize(&[1], 1, false, &mut out);
		pull.synced(1, (23, 40, 2), false, false, &mut out);
		pull.hibernated(1, &mut out);
		pull.lost();
		out.clear();
		pull.welcomed(wire::HIBERNATE_LEVEL, &mut out);
		pull.listed(7, vec![1], &mut out);
		assert_eq!(out, [Request::Shown { panes: vec![1] }, Request::Sync {
			pane:  1,
			epoch: 7,
			have:  None,
		}]);
	}

	/// A sleeping pane whose mirror the window dropped off screen is not
	/// synced again in the background, only once the window shows it, and
	/// then afresh.
	#[test]
	fn a_dropped_sleeping_mirror_syncs_again_only_when_shown() {
		let mut pull = Pull::default();
		let mut out = Vec::new();
		pull.welcomed(wire::HIBERNATE_LEVEL, &mut out);
		pull.listed(7, vec![1, 2], &mut out);
		pull.prioritize(&[1, 2], 2, false, &mut out);
		pull.hibernated(2, &mut out);
		pull.synced(2, (5, 0, 0), false, false, &mut out);
		pull.synced(1, (3, 0, 0), false, false, &mut out);
		pull.evict_hibernated(2);
		out.clear();
		pull.prioritize(&[1, 2], 1, false, &mut out);
		assert_eq!(out, [Request::Shown { panes: vec![1] }]);
		out.clear();
		pull.lost();
		pull.welcomed(wire::HIBERNATE_LEVEL, &mut out);
		pull.listed(7, vec![1, 2], &mut out);
		assert_eq!(out, [Request::Shown { panes: vec![1] }, Request::Sync {
			pane:  1,
			epoch: 7,
			have:  Some(3),
		}]);
		out.clear();
		pull.prioritize(&[2, 1], 1, false, &mut out);
		assert!(out.contains(&Request::Sync { pane: 2, epoch: 7, have: None }));
	}

	/// A page in flight when the connection dropped is asked for again once
	/// the mirror resumes by replay: no fresh screen starts its paging over.
	/// One that came is not.
	#[test]
	fn a_page_lost_with_its_connection_is_asked_for_again() {
		let mut pull = Pull::default();
		let mut out = Vec::new();
		pull.welcomed(wire::PULL_LEVEL, &mut out);
		pull.listed(7, vec![1], &mut out);
		pull.prioritize(&[1], 1, false, &mut out);
		pull.synced(1, (3, 500, 2), false, false, &mut out);
		let page =
			|request| Request::HistoryPage { pane: 1, before: 500, max: PAGE, generation: 2, request };
		assert_eq!(out.last(), Some(&page(1)));
		let resume = |pull: &mut Pull| {
			let mut out = Vec::new();
			pull.lost();
			pull.welcomed(wire::PULL_LEVEL, &mut out);
			pull.listed(7, vec![1], &mut out);
			out.clear();
			pull.synced(1, (3, 0, 0), true, false, &mut out);
			out
		};
		assert_eq!(resume(&mut pull), [page(2)]);
		assert!(pull.paged(1, 2, (400, 2), true, &mut out));
		assert_eq!(resume(&mut pull), []);
	}

	/// The daemon answers a page whose numbering moved (a resize rewrapped
	/// the scrollback) with a fresh screen: paging starts over from it
	/// rather than waiting for a page that never comes.
	#[test]
	fn a_fresh_screen_in_place_of_a_page_starts_paging_over() {
		let mut pull = Pull::default();
		let mut out = Vec::new();
		pull.welcomed(wire::PULL_LEVEL, &mut out);
		pull.listed(7, vec![1], &mut out);
		pull.prioritize(&[1], 1, false, &mut out);
		pull.synced(1, (3, 500, 2), false, false, &mut out);
		assert_eq!(
			out.last(),
			Some(&Request::HistoryPage {
				pane:       1,
				before:     500,
				max:        PAGE,
				generation: 2,
				request:    1,
			})
		);
		out.clear();
		assert!(pull.paged(1, 1, (400, 2), true, &mut out));
		pull.want(1, &mut out);
		assert_eq!(out, [Request::HistoryPage {
			pane:       1,
			before:     400,
			max:        PAGE,
			generation: 2,
			request:    2,
		}]);
		out.clear();
		// The daemon rewrapped the scrollback: the screen comes again, in
		// its new numbering, which the next page request gives.
		pull.synced(1, (9, 900, 5), false, false, &mut out);
		assert_eq!(out, [Request::HistoryPage {
			pane:       1,
			before:     900,
			max:        PAGE,
			generation: 5,
			request:    3,
		}]);
		// A replay leaves paging where it was.
		out.clear();
		assert!(pull.paged(1, 3, (800, 5), true, &mut out));
		pull.synced(1, (10, 0, 0), true, false, &mut out);
		pull.want(1, &mut out);
		assert_eq!(out, [Request::HistoryPage {
			pane:       1,
			before:     800,
			max:        PAGE,
			generation: 5,
			request:    4,
		}]);
	}
}
