//! Restores under way: sessions that handed the portal their restore token
//! and wait for its answer.
//!
//! `xdg-desktop-portal` forgets a grant as a session selects its devices or
//! sources with the grant's token, and remembers it again only once it answers
//! that session's `Start` to a client still connected. A client that leaves in
//! between has lost the grant, and the next session asks the person at the
//! host again. Dropping a source lets its restore finish first; a daemon
//! about to `exec` waits for all restores and stops new ones from starting.
//!
//! A grant revoked meanwhile makes the portal ask instead, which may take
//! minutes; nothing is left to lose then, so nothing waits longer than
//! [`GRACE`] after a restore began.

use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

/// How long a restore gets to finish. One without a dialog only waits for the
/// compositor to start the stream.
const GRACE: Duration = Duration::from_secs(3);

/// This process's restores.
pub static RESTORES: Restores = Restores::new();

/// Counts restores under way and keeps new ones from starting while held.
pub struct Restores {
	state:   Mutex<State>,
	/// A restore ended, or a hold did.
	changed: Condvar,
}

/// What a [`Restores`] guards.
struct State {
	/// Restores under way.
	running: usize,
	/// When the newest of them began.
	newest:  Option<Instant>,
	/// [`Hold`]s alive.
	holds:   usize,
}

/// A portal connection's restore deadline. Mutated under the process gate.
#[derive(Default)]
pub(super) struct Slot(Mutex<Option<Instant>>);

/// A restore under way, until dropped.
pub(super) struct Restore<'a> {
	gate: &'a Restores,
	slot: &'a Slot,
}

/// Keeps new restores from starting until dropped ([`hold_restores`]).
#[must_use = "restores start again once it is dropped"]
pub struct Hold<'a>(&'a Restores);

impl Restores {
	const fn new() -> Self {
		Self {
			state:   Mutex::new(State { running: 0, newest: None, holds: 0 }),
			changed: Condvar::new(),
		}
	}

	/// Begins a restore, once nothing holds them. Its token must be spent, and
	/// the one it is answered with saved, before the guard drops.
	pub(super) fn begin<'a>(&'a self, slot: &'a Slot) -> Restore<'a> {
		let mut state = self.state.lock();
		self.changed.wait_while(&mut state, |state| state.holds > 0);
		let now = Instant::now();
		*slot.0.lock() = Some(now + GRACE);
		state.running += 1;
		state.newest = Some(now);
		Restore { gate: self, slot }
	}

	/// Gives only the restore on this connection time to finish.
	pub(super) fn settle(&self, slot: &Slot) {
		let mut state = self.state.lock();
		loop {
			let deadline = *slot.0.lock();
			let Some(deadline) = deadline else { break };
			if self.changed.wait_until(&mut state, deadline).timed_out() {
				break;
			}
		}
	}

	/// [`hold_restores`] of these.
	fn hold(&self) -> Hold<'_> {
		let mut state = self.state.lock();
		state.holds += 1;
		if let Some(newest) = state.newest {
			self
				.changed
				.wait_while_until(&mut state, |state| state.running > 0, newest + GRACE);
		}
		Hold(self)
	}
}

impl Drop for Restore<'_> {
	fn drop(&mut self) {
		let mut state = self.gate.state.lock();
		*self.slot.0.lock() = None;
		state.running -= 1;
		if state.running == 0 {
			state.newest = None;
		}
		self.gate.changed.notify_all();
	}
}

impl Drop for Hold<'_> {
	fn drop(&mut self) {
		self.0.state.lock().holds -= 1;
		self.0.changed.notify_all();
	}
}

/// Lets in-flight Wayland restores finish before `exec`.
///
/// Waits at most a few seconds. New restores wait until the guard drops.
pub fn hold_restores() -> Hold<'static> {
	RESTORES.hold()
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::{AtomicBool, Ordering};

	use super::*;

	#[test]
	fn a_hold_waits_for_restores_and_keeps_new_ones_waiting() {
		static OURS: Restores = Restores::new();
		static BEGAN: AtomicBool = AtomicBool::new(false);
		let slot = Slot::default();
		let running = OURS.begin(&slot);
		let (held_tx, held) = flume::bounded(1);
		let (release, released) = flume::bounded::<()>(1);
		let spawn = |run: Box<dyn FnOnce() + Send>| {
			stencil_thread::Builder::new("restores", stencil_thread::Qos::User)
				.spawn(run)
				.expect("thread")
		};
		let holder = spawn(Box::new(move || {
			let hold = OURS.hold();
			held_tx.send(()).expect("the test listens");
			let _ = released.recv();
			drop(hold);
		}));
		let brief = Duration::from_millis(100);
		assert!(held.recv_timeout(brief).is_err(), "a restore is under way");
		drop(running);
		held.recv_timeout(GRACE).expect("held once it ended");
		let next = spawn(Box::new(|| {
			let slot = Slot::default();
			let _restore = OURS.begin(&slot);
			BEGAN.store(true, Ordering::SeqCst);
		}));
		std::thread::sleep(brief);
		assert!(!BEGAN.load(Ordering::SeqCst), "none begins while held");
		release.send(()).expect("the holder listens");
		holder.join().expect("holder");
		next.join().expect("begins once released");
	}

	#[test]
	fn a_restore_waiting_for_the_host_holds_nothing_up_for_long() {
		let restores = Restores::new();
		let slot = Slot::default();
		let _asking = restores.begin(&slot);
		let began = Instant::now();
		restores.settle(&Slot::default());
		assert!(began.elapsed() < GRACE / 2, "an unrelated connection need not wait");
		drop(restores.hold());
		assert!(began.elapsed() < GRACE * 2);
		// Its grace is over: nothing waits for it again.
		let again = Instant::now();
		restores.settle(&slot);
		assert!(again.elapsed() < GRACE / 2);
	}
}
