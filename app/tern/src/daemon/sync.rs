//! Canonical sync, replay, and history-ordering invariants shared across the
//! daemon (`server`, `server::replay`), the pull scheduler (`client::pull`),
//! and the remote transport (`remote::client`).
//!
//! Every pane mirror synced over [`wire::PULL_LEVEL`] tracks a [`SyncCursor`]
//! binding the daemon run `epoch`, the last applied output `seq`, and the
//! scrollback `numbering` generation. When a client reconnects and sends
//! [`Request::Sync`], [`can_resume`] / [`plan_resume`] decides whether the
//! daemon can stream missed frames ([`ResumePlan::Replay`]) or must send a
//! full screen snapshot ([`ResumePlan::Snapshot`]).
//!
//! Over transports where scrollback rides an independent stream
//! ([`Route::History`]), [`HistoryGate`] holds each pane's [`Reply::History`]
//! behind its [`Reply::Snapshot`] or non-gone [`Reply::Synced`] so scrollback
//! is never applied to a screen about to be replaced.

use stencil_hash::HashSet;

use crate::daemon::wire::Reply;
#[cfg(doc)]
use crate::daemon::wire::{self, Request, Route};

/// Where a pane mirror's sync and scrollback paging stand for a daemon run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncCursor {
	/// Daemon run epoch the output sequence number counts in.
	pub epoch:     u64,
	/// Last applied output sequence number within `epoch`.
	pub seq:       u64,
	/// Daemon scrollback numbering generation for scrollback paging.
	pub numbering: u64,
}

impl SyncCursor {
	/// Creates a cursor at `(epoch, seq, numbering)`.
	pub const fn new(epoch: u64, seq: u64, numbering: u64) -> Self {
		Self { epoch, seq, numbering }
	}

	/// Whether this cursor belongs to daemon run `epoch`.
	pub const fn same_epoch(self, epoch: u64) -> bool {
		self.epoch == epoch
	}

	/// Returns this cursor with output sequence `seq`.
	pub const fn with_seq(self, seq: u64) -> Self {
		Self { seq, ..self }
	}

	/// Returns this cursor with scrollback numbering generation `numbering`.
	pub const fn with_numbering(self, numbering: u64) -> Self {
		Self { numbering, ..self }
	}
}

/// How the daemon brings a pulling mirror into sync for a [`Request::Sync`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumePlan {
	/// Stream the missed frames after the client's `have` output sequence.
	Replay,
	/// Send a fresh screen snapshot and restart scrollback paging.
	Snapshot,
}

/// Whether a mirror at `(have_epoch, have_seq)` can resume via replay.
///
/// The daemon pane is at `(current_epoch, current_seq)`, its replay buffer
/// retains frames after `complete`, and its last scrollback renumbering
/// occurred at `renumbered`.
/// Replay is valid only when:
/// - the daemon run epochs match (`have_epoch == current_epoch`);
/// - the mirror is not ahead of the daemon (`have_seq <= current_seq`);
/// - no frame after `have_seq` has been evicted (`have_seq >= complete`);
/// - no scrollback renumbering occurred at or after `have_seq` (a renumbering
///   seen at `have_seq` may have happened right after output `have_seq`).
pub const fn can_resume(
	current_epoch: u64,
	current_seq: u64,
	have_epoch: u64,
	have_seq: u64,
	complete: u64,
	renumbered: Option<u64>,
) -> bool {
	if have_epoch != current_epoch || have_seq > current_seq || have_seq < complete {
		return false;
	}
	match renumbered {
		Some(seq) => seq < have_seq,
		None => true,
	}
}

/// Plans whether a sync request for `(current_epoch, current_seq)` can resume
/// from `(have_epoch, have_seq)` or requires a full screen snapshot.
pub const fn plan_resume(
	current_epoch: u64,
	current_seq: u64,
	have_epoch: u64,
	have_seq: Option<u64>,
	complete: u64,
	renumbered: Option<u64>,
) -> ResumePlan {
	match have_seq {
		Some(have)
			if can_resume(current_epoch, current_seq, have_epoch, have, complete, renumbered) =>
		{
			ResumePlan::Replay
		},
		_ => ResumePlan::Snapshot,
	}
}

/// Orders a connection's scrollback behind each pane's screen.
///
/// A pane's [`Reply::History`] can arrive on a separate stream
/// ([`Route::History`]) before its [`Reply::Snapshot`], whose fresh terminal
/// would overwrite the scrollback if applied early. [`HistoryGate`] holds each
/// pane's scrollback until that pane's [`Reply::Snapshot`] or non-gone
/// [`Reply::Synced`] is applied, releasing held entries in arrival order.
#[derive(Debug, Default)]
pub struct HistoryGate {
	/// Panes whose snapshot or non-gone sync has been applied on this
	/// connection.
	shown: HashSet<u64>,
	/// Scrollback replies waiting for their pane's screen, in arrival order.
	held:  Vec<Reply>,
}

impl HistoryGate {
	/// Creates an empty gate for a fresh connection.
	pub fn new() -> Self {
		Self::default()
	}

	/// Passes `reply` to `apply`, unless it is scrollback for a pane whose
	/// screen or sync has not arrived yet; applying a pane's [`Reply::Snapshot`]
	/// or non-gone [`Reply::Synced`] immediately flushes any scrollback held
	/// for that pane in arrival order.
	pub fn pass(&mut self, reply: Reply, mut apply: impl FnMut(Reply)) {
		let history_of = |reply: &Reply| match reply {
			Reply::History { pane, .. } => Some(*pane),
			_ => None,
		};
		if let Some(pane) = history_of(&reply)
			&& !self.shown.contains(&pane)
		{
			self.held.push(reply);
			return;
		}
		// A pulled pane's screen ends with its `Synced`, which also stands
		// for a mirror the window kept (a resumed one gets no snapshot).
		let (Reply::Snapshot { pane, .. } | Reply::Synced { pane, gone: false, .. }) = reply else {
			apply(reply);
			return;
		};
		apply(reply);
		self.shown.insert(pane);
		self
			.held
			.extract_if(.., |r| history_of(r) == Some(pane))
			.for_each(apply);
	}

	/// Whether `pane` has already had its snapshot or non-gone sync applied.
	pub fn is_shown(&self, pane: u64) -> bool {
		self.shown.contains(&pane)
	}

	/// Number of scrollback replies currently held waiting for a pane screen.
	pub const fn held_len(&self) -> usize {
		self.held.len()
	}

	/// Resets all tracked state for a new connection.
	pub fn clear(&mut self) {
		self.shown.clear();
		self.held.clear();
	}
}

#[cfg(test)]
mod tests {
	use bytes::Bytes;

	use super::*;

	fn snapshot(pane: u64) -> Reply {
		Reply::Snapshot {
			pane,
			cols: 80,
			rows: 24,
			exited: None,
			keep_open: false,
			screen: Bytes::new(),
			instance: 0,
			restart_id: 0,
		}
	}

	fn history(pane: u64, text: &'static str) -> Reply {
		Reply::History {
			pane,
			cols: 80,
			bytes: Bytes::from_static(text.as_bytes()),
			top: 0,
			more: false,
			generation: 0,
			request: 0,
		}
	}

	#[test]
	fn resume_requires_matching_epoch_bounds_and_stable_numbering() {
		// Happy path: matching epoch, within [complete, current_seq], no
		// renumbering.
		assert!(can_resume(7, 10, 7, 5, 3, None));
		assert_eq!(plan_resume(7, 10, 7, Some(5), 3, None), ResumePlan::Replay);
		assert_eq!(plan_resume(7, 10, 7, Some(3), 3, None), ResumePlan::Replay);
		assert_eq!(plan_resume(7, 10, 7, Some(10), 3, None), ResumePlan::Replay);

		// Missing cursor always snapshots.
		assert_eq!(plan_resume(7, 10, 7, None, 0, None), ResumePlan::Snapshot);

		// Epoch mismatch forces a snapshot.
		assert!(!can_resume(7, 10, 8, 5, 0, None));
		assert_eq!(plan_resume(7, 10, 6, Some(5), 0, None), ResumePlan::Snapshot);

		// Client ahead of daemon forces a snapshot.
		assert!(!can_resume(7, 10, 7, 11, 0, None));
		assert_eq!(plan_resume(7, 10, 7, Some(11), 0, None), ResumePlan::Snapshot);

		// Evicted replay prefix (`have < complete`) forces a snapshot.
		assert!(!can_resume(7, 10, 7, 2, 3, None));
		assert_eq!(plan_resume(7, 10, 7, Some(2), 3, None), ResumePlan::Snapshot);

		// Renumbering strictly before `have` still allows replay.
		assert!(can_resume(7, 10, 7, 5, 0, Some(4)));
		assert_eq!(plan_resume(7, 10, 7, Some(5), 0, Some(4)), ResumePlan::Replay);

		// Renumbering at or after `have` forces a snapshot.
		assert!(!can_resume(7, 10, 7, 5, 0, Some(5)));
		assert!(!can_resume(7, 10, 7, 5, 0, Some(6)));
		assert_eq!(plan_resume(7, 10, 7, Some(5), 0, Some(5)), ResumePlan::Snapshot);
		assert_eq!(plan_resume(7, 10, 7, Some(5), 0, Some(6)), ResumePlan::Snapshot);
	}

	#[test]
	fn sync_cursor_helpers_preserve_unrelated_fields() {
		let cursor = SyncCursor::new(42, 7, 3);
		assert!(cursor.same_epoch(42));
		assert!(!cursor.same_epoch(43));
		assert_eq!(cursor.with_seq(9), SyncCursor::new(42, 9, 3));
		assert_eq!(cursor.with_numbering(11), SyncCursor::new(42, 7, 11));
	}

	#[test]
	fn history_gate_holds_until_own_snapshot_or_live_sync() {
		let mut gate = HistoryGate::new();
		let mut applied = Vec::new();

		gate.pass(history(2, "b1"), |r| applied.push(r));
		gate.pass(history(1, "a1"), |r| applied.push(r));
		gate.pass(history(2, "b2"), |r| applied.push(r));
		assert!(applied.is_empty());
		assert_eq!(gate.held_len(), 3);
		assert!(!gate.is_shown(1));

		// Unrelated replies pass straight through while history waits.
		let ping = Reply::Layout { json: String::from("{}"), revision: 0 };
		gate.pass(ping.clone(), |r| applied.push(r));
		assert_eq!(applied.as_slice(), std::slice::from_ref(&ping));

		// Pane 1's snapshot releases only pane 1's held history.
		gate.pass(snapshot(1), |r| applied.push(r));
		assert!(gate.is_shown(1));
		assert!(!gate.is_shown(2));
		assert_eq!(gate.held_len(), 2);

		// A gone `Synced` for pane 2 does NOT release pane 2's held history.
		let gone = Reply::Synced {
			pane:       2,
			seq:        0,
			lines:      0,
			replayed:   false,
			gone:       true,
			generation: 0,
			child_pid:  None,
		};
		gate.pass(gone.clone(), |r| applied.push(r));
		assert!(!gate.is_shown(2));
		assert_eq!(gate.held_len(), 2);

		// A live `Synced` for pane 2 releases pane 2's history in order.
		let synced = Reply::Synced {
			pane:       2,
			seq:        4,
			lines:      0,
			replayed:   true,
			gone:       false,
			generation: 1,
			child_pid:  None,
		};
		gate.pass(synced.clone(), |r| applied.push(r));
		assert!(gate.is_shown(2));
		assert_eq!(gate.held_len(), 0);

		// Subsequent history for already-shown panes passes through immediately.
		gate.pass(history(1, "a2"), |r| applied.push(r));
		assert_eq!(applied, [
			ping,
			snapshot(1),
			history(1, "a1"),
			gone,
			synced,
			history(2, "b1"),
			history(2, "b2"),
			history(1, "a2"),
		]);

		gate.clear();
		assert!(!gate.is_shown(1));
		assert_eq!(gate.held_len(), 0);
	}
}
