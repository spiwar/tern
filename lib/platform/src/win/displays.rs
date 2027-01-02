//! The connected displays as the window's thread knows them.
//!
//! Enumerating them waits on the window manager, for as long as it is busy.
//! Windows announces every change, so the thread answers from the list it
//! keeps, and a change has a worker read the next one. Platform-independent
//! so it is tested on every host; the calls are `system`'s.

use std::{
	cell::{Ref, RefCell},
	mem,
	sync::Arc,
};

use parking_lot::Mutex;
use stencil_thread::{Qos, blocking};

use crate::Display;

/// The displays last told to the app, and the read of newer ones under way.
pub struct Displays {
	/// What [`Self::get`] answers.
	kept: RefCell<Vec<Display>>,
	/// Shared with the worker; never locked across a read.
	read: Arc<Mutex<Read>>,
}

/// A read of the displays on a worker.
#[derive(Default)]
struct Read {
	/// A worker is reading.
	running: bool,
	/// The displays changed after that worker began: it reads again.
	stale:   bool,
	/// The list read, until [`Displays::update`] takes it.
	found:   Option<Vec<Display>>,
}

impl Displays {
	/// Starts from the displays `kept`.
	pub fn new(kept: Vec<Display>) -> Self {
		Self { kept: RefCell::new(kept), read: Arc::default() }
	}

	/// The displays as of the last [`Self::update`], without waiting.
	pub fn get(&self) -> Ref<'_, [Display]> {
		Ref::map(self.kept.borrow(), Vec::as_slice)
	}

	/// Has a worker `read` the displays and then call `done`, for the window's
	/// thread to [`Self::update`]. Changes announced while one reads share its
	/// `done`, which follows a read begun after the last of them.
	pub fn refresh(
		&self,
		read: impl Fn() -> Vec<Display> + Send + 'static,
		done: impl FnOnce() + Send + 'static,
	) {
		{
			let mut state = self.read.lock();
			// An answer not taken yet is older than this change.
			state.found = None;
			if mem::replace(&mut state.running, true) {
				state.stale = true;
				return;
			}
		}
		let shared = Arc::clone(&self.read);
		let started = blocking::run(Qos::User, move || {
			loop {
				let found = read();
				let mut state = shared.lock();
				if !mem::take(&mut state.stale) {
					state.running = false;
					state.found = Some(found);
					break;
				}
			}
			done();
		});
		if let Err(error) = started {
			tracing::warn!(%error, "cannot read the changed displays");
			*self.read.lock() = Read::default();
		}
	}

	/// Keeps the displays a worker read: whether any was added, removed,
	/// moved, resized or rescaled.
	pub fn update(&self) -> bool {
		let Some(found) = self.read.lock().found.take() else {
			return false;
		};
		if *self.kept.borrow() == found {
			return false;
		}
		tracing::debug!(count = found.len(), "display changed");
		self.kept.replace(found);
		true
	}
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use super::*;

	const DEADLINE: Duration = Duration::from_secs(10);

	fn at_scale(scale: f64) -> Vec<Display> {
		vec![Display { scale, primary: true, ..Display::default() }]
	}

	#[test]
	fn a_stalled_read_keeps_the_known_displays_in_reach() {
		let displays = Displays::new(at_scale(1.0));
		let (answer, answers) = flume::unbounded();
		let (done, finished) = flume::unbounded();
		displays.refresh(
			move || answers.recv().expect("an answer"),
			move || done.send(()).expect("the test waits"),
		);

		assert!(!displays.update(), "nothing was read yet");
		assert_eq!(*displays.get(), *at_scale(1.0));

		answer.send(at_scale(2.0)).expect("the worker reads");
		finished.recv_timeout(DEADLINE).expect("the read ends");
		assert_eq!(*displays.get(), *at_scale(1.0), "the app was not told yet");
		assert!(displays.update());
		assert_eq!(*displays.get(), *at_scale(2.0));
		assert!(!displays.update(), "told once");
	}

	#[test]
	fn a_change_during_a_read_is_read_too() {
		let displays = Displays::new(at_scale(1.0));
		let (answer, answers) = flume::unbounded();
		let (began, begun) = flume::unbounded();
		let (done, finished) = flume::unbounded();
		for _ in 0..3 {
			let (answers, began, done) = (answers.clone(), began.clone(), done.clone());
			displays.refresh(
				move || {
					began.send(()).expect("the test waits");
					answers.recv().expect("an answer")
				},
				move || done.send(()).expect("the test waits"),
			);
		}

		begun.recv_timeout(DEADLINE).expect("the first read");
		answer.send(at_scale(2.0)).expect("the worker reads");
		begun
			.recv_timeout(DEADLINE)
			.expect("the read after the changes");
		assert!(!displays.update(), "the outdated list is dropped");
		answer.send(at_scale(3.0)).expect("the worker reads again");
		finished.recv_timeout(DEADLINE).expect("the reads end");
		assert!(displays.update());
		assert_eq!(*displays.get(), *at_scale(3.0));
	}

	#[test]
	fn an_unchanged_list_is_no_news_and_the_next_change_is_read() {
		let displays = Displays::new(at_scale(1.0));
		for (scale, changed) in [(1.0, false), (1.5, true)] {
			let (done, finished) = flume::unbounded();
			displays.refresh(move || at_scale(scale), move || done.send(()).expect("the test waits"));
			finished.recv_timeout(DEADLINE).expect("the read ends");
			assert_eq!(displays.update(), changed);
		}
	}
}
