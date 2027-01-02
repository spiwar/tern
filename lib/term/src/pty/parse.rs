//! Parsing a terminal's output into its screen: on the thread that owns the
//! terminal or, for a remote terminal, on a burst worker beside it.
//!
//! A [`Terminal`] keeps its screen in a [`Parsed`] behind a mutex that its
//! owner leases ([`Lease`]): the owner's first access locks it and keeps the
//! lock, so `&Screen` borrows nest freely and cost nothing, until the owner
//! ends its turn ([`Terminal::release`]). A terminal parsing on its owner's
//! thread is never let go: nothing else wants it.
//!
//! The owner samples its surface timebase with
//! [`Terminal::set_surface_clock`]. Background parsing advances real-time
//! samples before receiving output, so an age sent after silence is anchored
//! at receipt rather than at the owner's last poll. Foreground parsing and
//! virtual clocks keep the host's explicit time, including headless replay.
//!
//! A remote terminal may parse in the background instead
//! ([`Terminal::parse_in_background`]): output pushed to its [`Inbox`]
//! wakes a [`Job`] that parses between the owner's turns. Its dedicated
//! worker sleeps between batches and retires when the pane stays drained; a
//! flooded pane neither queues work ahead of another nor holds a general
//! pool thread. While the owner holds the lease the worker parks without
//! retiring, so release can wake it without starting a thread. An owner
//! asking for the screen while the job parses sleeps
//! until the chunk in hand is parsed ([`Job::hand_over`]). Whole turns stand
//! in place of per-draw locks, so the screen keeps its plain references.
//!
//! [`Terminal`]: super::Terminal
//! [`Terminal::release`]: super::Terminal::release
//! [`Terminal::parse_in_background`]: super::Terminal::parse_in_background

#[cfg(native)]
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering, fence};
use std::{cell::OnceCell, collections::VecDeque, sync::Arc, time::Duration};

use bytes::{Buf as _, Bytes};
#[cfg(native)]
use parking_lot::Condvar;
use parking_lot::{ArcMutexGuard, Mutex, RawMutex};
#[cfg(native)]
use stencil_thread::{Builder, Qos, Wake};
use web_time::Instant;

use super::{Inbox, Output, ScreenSummary, SurfaceClock, Tee};
use crate::{Screen, parser::Feed};

/// How long one [`Terminal::pump`](super::Terminal::pump) of a remote
/// terminal parsing on its owner's thread may parse before it leaves the
/// rest for the next ([`Lease::backlogged`]): about half a 60 Hz frame, so a
/// window mirroring a program that floods output still presents every frame
/// instead of parsing the whole flood first.
const PARSE_BUDGET: Duration = Duration::from_millis(8);

/// The bytes a budgeted parse feeds between clock checks.
const PARSE_CHUNK: usize = 64 * 1024;

/// The bytes a background job parses between checks for an owner waiting
/// for the screen: tens of microseconds of text, the longest the owner
/// waits.
#[cfg(native)]
const JOB_CHUNK: usize = 16 * 1024;

/// How long a background job parses before it lets go of the screen to
/// wake the owner with what it parsed: half a 120 Hz frame.
#[cfg(native)]
const JOB_SLICE: Duration = Duration::from_millis(4);

/// Let a streaming sender refill an empty inbox before flushing a partial
/// credit return. A sender waiting on that credit needs no further input
/// to trigger the flush.
#[cfg(native)]
const DRAIN_GRACE: Duration = JOB_SLICE;

/// Keep a parked worker for a few seconds after output so panes that redraw
/// every second or two can reuse it instead of starting a thread each time.
#[cfg(native)]
const WORKER_IDLE: Duration = Duration::from_secs(5);

/// What parsing changes: the screen, and a remote terminal's output taken
/// from its inbox and not parsed yet.
pub(super) struct Parsed {
	/// The screen model.
	pub(super) screen:  Screen,
	/// The host's latest surface-clock sample and when it was taken. The
	/// background parser advances it before stamping incoming node ages;
	/// an idle owner's last poll is not the time new output arrived.
	#[cfg(native)]
	surface_clock:      Option<(u64, Instant)>,
	/// The summary last published by the holder of this screen.
	#[cfg(native)]
	published:          PublishedSummary,
	/// Output taken from the inbox; consumed chunks are released as they finish.
	backlog:            VecDeque<Output>,
	/// Items arriving inside one raw escape/UTF-8 token. Its continuation
	/// precedes these, but the next raw token does not.
	after_token:        Vec<Output>,
	/// Surface work taken off-lock has not been applied yet; keeps
	/// `backlogged()`/`exit_pending()` true until it lands.
	#[cfg(native)]
	deferred_in_flight: bool,
}

enum ParseTarget<'a> {
	Owner(Option<&'a mut Tee>),
	#[cfg(native)]
	Worker,
}

impl ParseTarget<'_> {
	fn feed(&mut self, screen: &mut Screen, bytes: &[u8]) -> usize {
		match self {
			Self::Owner(tee) => {
				feed(screen, Feed::Borrowed(bytes), tee.as_deref_mut());
				bytes.len()
			},
			#[cfg(native)]
			Self::Worker => screen.feed_yielding(bytes),
		}
	}

	fn frame(&mut self, screen: &mut Screen, frame: &crate::surface::Frame) {
		match self {
			Self::Owner(tee) => {
				if screen.apply_surface_frame(frame)
					&& let Some(tee) = tee
				{
					tee_surface_frame(tee, frame);
				}
			},
			#[cfg(native)]
			Self::Worker => {
				screen.defer_surface_work(|screen| screen.apply_surface_frame(frame));
			},
		}
	}

	fn read_blobs(&self, screen: &mut Screen, ids: Vec<String>) {
		match self {
			Self::Owner(_) => screen.read_blobs(ids),
			#[cfg(native)]
			Self::Worker => screen.defer_surface_work(|screen| screen.read_blobs(ids)),
		}
	}
}

impl Parsed {
	/// Advance a realtime clock for an opted-in background mirror, even
	/// when its owner must do the parsing. A virtual sample is untouched.
	#[cfg(native)]
	fn advance_surface_clock(&mut self) {
		if let Some((clock, at)) = self.surface_clock {
			let elapsed = u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX);
			self.screen.set_surface_clock(clock.saturating_add(elapsed));
		}
	}

	/// Whether output taken from the inbox waits to be parsed or applied, or
	/// blobs the screen names wait for a pump to have them looked up.
	const fn backlogged(&self) -> bool {
		#[cfg(native)]
		let in_flight = self.deferred_in_flight;
		#[cfg(not(native))]
		let in_flight = false;
		!self.backlog.is_empty() || in_flight || self.screen.has_unread_blobs()
	}

	/// Takes the next batch without copying or holding the inbox lock while
	/// parsing.
	fn take(&mut self, inbox: &Inbox) {
		if self.backlog.is_empty() {
			std::mem::swap(&mut self.backlog, &mut inbox.queue.lock());
		}
	}

	/// Parses in order, returning whether the screen changed and any credit
	/// reached after processing the preceding output and assets. The worker
	/// pauses when a message needs work off the lock.
	fn parse(
		&mut self,
		chunk: usize,
		mut stop: impl FnMut() -> bool,
		mut target: ParseTarget<'_>,
	) -> (bool, u64) {
		let _span = tracing::trace_span!("pty_parse").entered();
		let mut changed = false;
		let mut consumed = 0u64;
		while let Some(next) = self.backlog.front_mut() {
			match next {
				Output::Bytes { bytes, credit } if self.after_token.is_empty() || !bytes.is_empty() => {
					let continuing = !self.after_token.is_empty();
					let mut len = chunk.min(bytes.len());
					if continuing {
						len = self.screen.continuation_len(&bytes[..len]);
					}
					if len != 0 {
						len = target.feed(&mut self.screen, &bytes[..len]);
						changed = true;
					}
					if len < bytes.len() {
						bytes.advance(len);
					} else {
						if continuing && *credit != 0 {
							self
								.after_token
								.push(Output::Bytes { bytes: Bytes::new(), credit: *credit });
						} else {
							consumed = consumed.saturating_add(*credit);
						}
						self.backlog.pop_front();
					}
					if continuing && !self.screen.mid_sequence() {
						for item in self.after_token.drain(..).rev() {
							self.backlog.push_front(item);
						}
					}
				},
				_ => match self.backlog.pop_front() {
					Some(item) if !self.after_token.is_empty() => self.after_token.push(item),
					Some(Output::SurfaceFrame(frame)) => {
						if self.screen.mid_sequence() {
							self.after_token.push(Output::SurfaceFrame(frame));
						} else {
							target.frame(&mut self.screen, &frame);
							changed = true;
						}
					},
					Some(Output::Blob(blob)) => {
						self.screen.store_relayed_blob(blob);
						changed = true;
					},
					Some(Output::Image(image)) => {
						self.screen.queue_relayed_image(image);
					},
					Some(Output::Unread(ids)) => {
						target.read_blobs(&mut self.screen, ids);
						changed = true;
					},
					_ => unreachable!("byte chunks are handled above"),
				},
			}
			#[cfg(native)]
			if self.screen.has_deferred_surface() {
				break;
			}
			if stop() {
				break;
			}
		}
		// A stalled viewer can accumulate many independent frames. Release
		// a burst's large descriptor array along with its final payload.
		if self.backlog.is_empty() && self.backlog.capacity() > 1024 {
			self.backlog = VecDeque::new();
		}
		(changed, consumed)
	}
}

/// All mirror levels carry legacy frames as TSP. Serialize once and only
/// if at least one stream is wanted; none of those bytes feed this screen.
fn tee_surface_frame(tee: &mut Tee, frame: &crate::surface::Frame) {
	let mut forms = [tee.raw.as_mut(), tee.blobless.as_mut(), tee.imageless.as_mut()]
		.into_iter()
		.flatten();
	if let Some(first) = forms.next() {
		let from = first.len();
		frame.write_tsp(first);
		let bytes = &first[from..];
		tee.parsed += bytes.len();
		for form in forms {
			form.extend_from_slice(bytes);
		}
	}
}

/// Parses a batch and forwards it to the requested mirrors. A local batch
/// can give its allocation to a mirror or a pending upload.
pub(super) fn feed(screen: &mut Screen, mut bytes: Feed<'_>, tee: Option<&mut Tee>) {
	let Some(tee) = tee else {
		screen.feed_tee(bytes, None, None);
		return;
	};
	tee.parsed += bytes.len();
	if let Some(raw) = &mut tee.raw {
		if tee.blobless.is_none() && tee.imageless.is_none() {
			screen.feed_tee(&*bytes, None, None);
			bytes.forward(raw);
			return;
		}
		raw.extend_from_slice(&bytes);
	}
	screen.feed_tee(bytes, tee.blobless.as_mut(), tee.imageless.as_mut());
}

#[cfg(native)]
type PublishedSummary = ScreenSummary<Arc<str>>;

/// A terminal's [`Parsed`] as its owner holds it (see the
/// [module docs](self)).
pub(super) struct Lease {
	/// The initial, globally unique screen version. Unlike its version this
	/// stays fixed across edits, so a screen-local surface id can be scoped.
	pub(super) id: u64,
	/// Shared with the background job; taken at teardown so the last
	/// owner of a large mirror can release it off the window thread.
	state:         Option<Arc<Mutex<Parsed>>>,
	/// The lock the owner holds, from its first access until its turn ends.
	held:          OnceCell<ArcMutexGuard<RawMutex, Parsed>>,
	/// The last summary the owner released. No lock to read it until a
	/// completed worker slice changes it.
	#[cfg(native)]
	known:         PublishedSummary,
	/// A poll missed this lease. An intervening screen read can release
	/// the worker but cannot take the poll's events or observe an exit.
	#[cfg(native)]
	deferred:      bool,
	/// The job parsing in the background, once there is one.
	#[cfg(native)]
	job:           Option<Arc<Job>>,
}

impl Lease {
	/// The state of a terminal showing `screen`, parsed on its owner's
	/// thread.
	pub(super) fn new(screen: Screen) -> Self {
		let id = screen.version();
		let parsed = Parsed {
			screen,
			#[cfg(native)]
			surface_clock: None,
			#[cfg(native)]
			published: ScreenSummary::default(),
			backlog: VecDeque::new(),
			after_token: Vec::new(),
			#[cfg(native)]
			deferred_in_flight: false,
		};
		Self {
			id,
			state: Some(Arc::new(Mutex::new(parsed))),
			held: OnceCell::new(),
			#[cfg(native)]
			known: ScreenSummary::default(),
			#[cfg(native)]
			deferred: false,
			#[cfg(native)]
			job: None,
		}
	}

	/// The screen, locked for the rest of the owner's turn.
	pub(super) fn screen(&self) -> &Screen {
		&self.get().screen
	}

	/// A summary read never takes the parser's lock. Only a summary that
	/// changed after release needs even the short publication lock.
	pub(super) fn with_summary<T>(&self, read: impl FnOnce(ScreenSummary<&str>) -> T) -> T {
		#[cfg(native)]
		if let Some(job) = &self.job
			&& self.held.get().is_none()
		{
			if !job.summary_changed.load(Ordering::Acquire) {
				return read(self.known.borrowed());
			}
			let summary = job.summary.lock().clone();
			return read(summary.borrowed());
		}
		read(ScreenSummary::of(self.screen()))
	}

	/// [`Lease::screen`], to change.
	pub(super) fn screen_mut(&mut self) -> &mut Screen {
		&mut self.get_mut().screen
	}

	/// Applies the host's clock sample, retaining its original timebase for
	/// output parsed between owner turns.
	pub(super) fn set_surface_clock(&mut self, clock: SurfaceClock) {
		self.set_surface_clock_ms(clock, clock.now_ms());
	}

	/// Like [`Self::set_surface_clock`], using a pre-resolved `now_ms`.
	pub(super) fn set_surface_clock_ms(&mut self, clock: SurfaceClock, now: u64) {
		let state = self.get_mut();
		state.screen.set_surface_clock(now);
		#[cfg(native)]
		{
			state.surface_clock = match clock {
				SurfaceClock::Realtime { ms, at } => Some((ms, at)),
				SurfaceClock::Fixed(_) => None,
			};
		}
	}

	/// The state, locked for the rest of the owner's turn.
	fn get(&self) -> &Parsed {
		self.held.get_or_init(|| self.lock())
	}

	/// [`Lease::get`], to change.
	fn get_mut(&mut self) -> &mut Parsed {
		if self.held.get().is_none() {
			let guard = self.lock();
			let _ = self.held.set(guard);
		}
		self.held.get_mut().expect("the lease was just taken")
	}

	const fn state(&self) -> &Arc<Mutex<Parsed>> {
		self
			.state
			.as_ref()
			.expect("only taken when dropping the lease")
	}

	/// Reserve the next turn rather than parking the window behind a
	/// worker parsing an indivisible escape sequence or surface frame.
	/// A missed turn stays backlogged even if the worker has just gone idle.
	#[cfg(native)]
	pub(super) fn try_acquire(&mut self) -> bool {
		if self.held.get().is_some() {
			return true;
		}
		if let Some(guard) = self.state().try_lock_arc() {
			let _ = self.held.set(guard);
			return true;
		}
		let job = self.job.as_ref().expect("only the parser shares the state");
		self.deferred = true;
		job.waits.store(true, Ordering::Release);
		false
	}

	/// Locks the state for the owner; a job parsing it lets go after its
	/// chunk.
	fn lock(&self) -> ArcMutexGuard<RawMutex, Parsed> {
		if let Some(guard) = self.state().try_lock_arc() {
			return guard;
		}
		#[cfg(native)]
		if let Some(job) = &self.job {
			return job.hand_over();
		}
		self.state().lock_arc()
	}

	/// Whether the owner has output to take: past the last pump's budget, or
	/// a background job parses, waits for the owner's turn to end, has yet
	/// to start on output pushed, or parsed output the owner has not pumped
	/// (its events wait in the screen).
	pub(super) fn backlogged(&self) -> bool {
		#[cfg(native)]
		if let Some(job) = &self.job {
			let phase = job.phase.load(Ordering::Acquire);
			// SETTLING keeps frames coming across a brief refill gap. An
			// owner parsing instead of a worker counts the actual backlog.
			let parsing = if phase == ON_OWNER {
				self.get().backlogged()
			} else {
				phase != IDLE
			};
			return self.deferred
				|| self
					.held
					.get()
					.is_some_and(|state| state.screen.has_unread_blobs())
				|| parsing
				|| job.fresh.load(Ordering::Acquire)
				|| job.inbox.pending();
		}
		self.get().backlogged()
	}

	/// Whether the owner's next pump still owes output preceding exit.
	/// Unlike `backlogged`, this checks the actual queues under the screen
	/// lease: a worker settling its credit timer isn't unparsed output.
	pub(super) fn exit_pending(&self, inbox: &Inbox) -> bool {
		let pending = self.get().backlogged() || inbox.pending();
		#[cfg(native)]
		if let Some(job) = &self.job {
			if pending {
				// The owner already knows there is work. Even if it consists
				// only of receipts (no screen change to announce), wake at
				// burst end so the owner can observe the exit.
				job.told.store(true, Ordering::Release);
			}
			return pending || job.fresh.load(Ordering::Acquire);
		}
		pending
	}

	/// A remote terminal's pump: what the background job parsed since the
	/// last one, or else `inbox`'s output parsed here within
	/// [`PARSE_BUDGET`], copied to `tee` when given. True when the screen
	/// changed.
	pub(super) fn pump(&mut self, inbox: &Inbox, tee: Option<&mut Tee>) -> bool {
		#[cfg(native)]
		if let Some(job) = &self.job {
			// Locked for the owner's turn first: whatever the job marked
			// fresh is in the screen by now.
			self.get();
			self.deferred = false;
			let fresh = job.fresh.swap(false, Ordering::AcqRel);
			if job.phase.load(Ordering::Acquire) != ON_OWNER {
				return fresh;
			}
			self.get_mut().advance_surface_clock();
			return self.pump_here(inbox, tee) || fresh;
		}
		self.pump_here(inbox, tee)
	}

	/// Parse a budgeted turn on the owner, whether requested from the start
	/// or because the OS could not start a burst worker.
	fn pump_here(&mut self, inbox: &Inbox, tee: Option<&mut Tee>) -> bool {
		let state = self.get_mut();
		state.take(inbox);
		let deadline = Instant::now() + PARSE_BUDGET;
		let (changed, consumed) =
			state.parse(PARSE_CHUNK, || Instant::now() >= deadline, ParseTarget::Owner(tee));
		let drained = !state.backlogged() && !inbox.pending();
		inbox.note_consumed(consumed, drained);
		changed
	}

	/// Refreshes a command lens's view when it is due ([`Screen::lens_fed`]);
	/// whether its block changed. A background job views a long output
	/// instead, once the owner's turn ends.
	pub(super) fn lens_fed(&mut self) -> bool {
		#[cfg(native)]
		if let Some(job) = &self.job
			&& job.phase.load(Ordering::Acquire) != ON_OWNER
			&& self.screen().lens_read_due()
		{
			job.kick();
			return false;
		}
		self.screen_mut().lens_fed()
	}

	/// Collects the scrollback pages packed since they were sealed
	/// ([`Screen::poll_history`]). Those still packing wake the owner of a
	/// background job; any other owner finds them at its next pump.
	pub(super) fn poll_history(&mut self) {
		#[cfg(native)]
		{
			self.get();
			let nobody = Wake::Noop;
			let wake = self.job.as_ref().map_or(&nobody, |job| &job.wake);
			self
				.held
				.get_mut()
				.expect("the lease was just taken")
				.screen
				.poll_history(wake);
		}
		#[cfg(wasm)]
		self.screen_mut().poll_history();
	}

	/// Ends the owner's turn: a job that parked while the owner held the
	/// state parses on. Nothing without a job, whose owner keeps the lock.
	#[cfg_attr(
		wasm,
		expect(
			clippy::needless_pass_by_ref_mut,
			clippy::unused_self,
			clippy::missing_const_for_fn,
			reason = "wasm parses without a job to resume"
		)
	)]
	pub(super) fn release(&mut self) {
		#[cfg(native)]
		if let Some(job) = &self.job
			&& job.phase.load(Ordering::Acquire) != ON_OWNER
		{
			if let Some(mut state) = self.held.take() {
				// Blobs the owner's changes named: the job looks them up.
				let unread = state.screen.take_unread_blobs();
				if !unread.is_empty() {
					job.inbox.enqueue(Output::Unread(unread));
				}
				job.publish(&mut state);
				if job.summary_changed.load(Ordering::Relaxed) {
					self.known.clone_from(&state.published);
					job.summary_changed.store(false, Ordering::Release);
				}
				job.waits.store(false, Ordering::Release);
				drop(state);
			} else if job.waits.load(Ordering::Acquire) {
				// A nonblocking poll missed the screen. Don't send a parked
				// worker straight back to it before the owner can try again.
				return;
			}
			// Pairs with the fence in `Job::park`: either the job sees the
			// state unlocked or this sees the job parked.
			fence(Ordering::SeqCst);
			job.resume();
		}
	}

	/// Hands parsing to a [`Job`] fed by `inbox`, waking the owner with
	/// `wake`, and starts it on what `inbox` holds already. Nothing when a
	/// job parses already.
	#[cfg(native)]
	pub(super) fn parse_in_background(&mut self, inbox: &Inbox, wake: Wake) {
		if self.job.is_some() {
			return;
		}
		// Switching a partially pumped foreground pane can leave output in
		// the parsed backlog even with an empty inbox.
		// Take the initial lease even for a newly attached screen: its
		// restored surfaces and status must be published before the job runs.
		let backlogged = self.get().backlogged();
		let job = Arc::new(Job {
			state: Arc::clone(self.state()),
			inbox: inbox.clone(),
			phase: AtomicU8::new(IDLE),
			worker: Mutex::new(Worker::Absent),
			ready: Condvar::new(),
			waits: AtomicBool::new(false),
			gate: Mutex::new(()),
			freed: Condvar::new(),
			told: AtomicBool::new(false),
			fresh: AtomicBool::new(false),
			summary: Mutex::new(ScreenSummary::default()),
			summary_changed: AtomicBool::new(false),
			wake,
		});
		*inbox.job.lock() = Arc::downgrade(&job);
		self.job = Some(Arc::clone(&job));
		self.release();
		if backlogged || inbox.pending() {
			job.kick();
		}
	}
}

#[cfg(native)]
impl Drop for Lease {
	fn drop(&mut self) {
		if let Some(job) = self.job.take() {
			// The in-flight slice can finish, but neither it nor an inbox
			// that outlives this terminal may start another.
			let mut registered = job.inbox.job.lock();
			if std::ptr::eq(registered.as_ptr(), Arc::as_ptr(&job)) {
				*registered = std::sync::Weak::new();
			}
			drop(registered);
			*job.worker.lock() = Worker::Closed;
			job.ready.notify_one();
			// Unlock on the leasing thread. A cold pane has no remaining
			// worker to free its scrollback and surface documents; a whole
			// host can detach (or replace all its screens) in one turn.
			drop(self.held.take());
			drop(self.state.take());
			stencil_thread::pool(Qos::Background).spawn(move || drop(job));
		}
	}
}

/// A [`Job`] neither queued nor parsing: output pushed starts it.
#[cfg(native)]
const IDLE: u8 = 0;
/// A [`Job`] with a slice ready to parse.
#[cfg(native)]
const RUNNING: u8 = 1;
/// A [`Job`] waiting for the owner's turn to end ([`Lease::release`]).
#[cfg(native)]
const PARKED: u8 = 2;
/// The inbox just ran dry. More output wakes the same worker; confirmed
/// silence ends the busy period and flushes any partial credit return.
#[cfg(native)]
const SETTLING: u8 = 3;
/// The OS refused the burst thread. The inbox still owns delivery wakes,
/// but the owner pumps the queue directly from now on.
#[cfg(native)]
const ON_OWNER: u8 = 4;

/// Whether a burst has a worker. Its mutex serializes starting a thread
/// with retiring it; the phase says whether that thread has work.
#[cfg(native)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Worker {
	Absent,
	Live,
	Closed,
}

/// Parses a remote terminal's output beside its owner, between the owner's
/// turns (see the [module docs](self)). At most one runs per terminal.
///
/// The owner hears of a busy period (output pushed until all of it is
/// parsed) twice: once it starts, after which the owner pumps every frame
/// while [`Lease::backlogged`] says so, and once it ends. Waking it for
/// every slice parsed would only have it take the state from the job
/// more often than it draws.
#[cfg(native)]
pub(super) struct Job {
	/// The state the owner leases.
	state:           Arc<Mutex<Parsed>>,
	/// Last complete observation. This lock only copies a handful of
	/// fields and a shared name; it is never held while parsing.
	summary:         Mutex<PublishedSummary>,
	/// Changed since the owner's last released observation.
	summary_changed: AtomicBool,
	/// Where the output arrives.
	inbox:           Inbox,
	/// [`IDLE`], [`RUNNING`], [`PARKED`], [`SETTLING`] or [`ON_OWNER`].
	phase:           AtomicU8,
	/// The worker can sleep across bursts and retires when the pane stays quiet.
	worker:          Mutex<Worker>,
	/// Work arrived, the owner released the screen, or the pane closed.
	ready:           Condvar,
	/// An owner waits or deferred its poll: yield after the current chunk.
	waits:           AtomicBool,
	/// Held by an owner checking the state before it sleeps on `freed`, and
	/// by the job telling it the state is free, so the telling is not lost.
	gate:            Mutex<()>,
	/// Where an owner waiting for the state sleeps ([`Job::hand_over`]).
	freed:           Condvar,
	/// The owner knows of this busy period and needs its end wake.
	told:            AtomicBool,
	/// It parsed output the owner has not pumped yet ([`Lease::pump`]).
	fresh:           AtomicBool,
	/// Wakes the owner.
	wake:            Wake,
}

/// Completed off-lock work whose result and credit still have to land.
#[cfg(native)]
struct PendingPrepared {
	surface:    crate::screen::PreparedSurface,
	credit:     u64,
	generation: u64,
}

#[cfg(native)]
impl Job {
	/// Output arrived: starts the job, unless it runs already (it takes the
	/// output before it stops) or waits for the owner's turn to end.
	pub(super) fn kick(self: &Arc<Self>) {
		match self
			.phase
			.try_update(Ordering::SeqCst, Ordering::SeqCst, |phase| {
				matches!(phase, IDLE | SETTLING).then_some(RUNNING)
			}) {
			Ok(_) => self.schedule(),
			Err(ON_OWNER) => self.wake.wake(),
			_ => {},
		}
	}

	/// The owner's turn ended: wake the worker parked on its lease.
	fn resume(&self) {
		if self
			.phase
			.compare_exchange(PARKED, RUNNING, Ordering::SeqCst, Ordering::SeqCst)
			.is_ok()
		{
			tracing::trace!("pty job resumed");
			// Serialize the notification with the worker checking the phase
			// and going to sleep.
			let _worker = self.worker.lock();
			self.ready.notify_one();
		}
	}

	/// Wakes the pane's worker, starting one only on a cold pane.
	fn schedule(self: &Arc<Self>) {
		let mut worker = self.worker.lock();
		match *worker {
			Worker::Absent => {
				let job = Arc::clone(self);
				match Builder::new("term-mirror-parser", Qos::User).spawn(move || job.run(WORKER_IDLE))
				{
					Ok(_) => *worker = Worker::Live,
					Err(error) => {
						*worker = Worker::Closed;
						drop(worker);
						tracing::warn!(%error, "cannot start mirror parser; parsing on owner");
						self.use_owner();
					},
				}
			},
			Worker::Live => {
				self.ready.notify_one();
			},
			Worker::Closed => {},
		}
	}

	/// Transfer parsing to the owner, but keep delivering inbox wakes. The
	/// initial wake covers work queued before this transfer.
	fn use_owner(&self) {
		self.phase.store(ON_OWNER, Ordering::Release);
		self.wake.wake();
	}

	/// Runs ready slices and retires only after the pane has drained.
	/// A kick/resume publishes RUNNING before taking `worker`: either this
	/// sees work or it is woken/started again.
	fn run(&self, idle: Duration) {
		let mut pending: Option<PendingPrepared> = None;
		let mut worker = self.worker.lock();
		loop {
			let phase = self.phase.load(Ordering::Acquire);
			if *worker == Worker::Closed {
				drop(worker);
				drop(pending);
				if matches!(phase, RUNNING | SETTLING) {
					self.inbox.note_consumed(0, true);
				}
				return;
			}
			if phase == RUNNING {
				drop(worker);
				self.slice(&mut pending);
				worker = self.worker.lock();
				continue;
			}

			if phase == PARKED {
				// Pending work is not silence. Keep the worker until the
				// owner releases the screen or closes the pane.
				self.ready.wait(&mut worker);
				continue;
			}

			// A brief refill gap still belongs to the burst. After it, keep
			// the thread warm for a while with no credit or screen lock.
			let delay = if phase == SETTLING { DRAIN_GRACE } else { idle };
			let quiet = self.ready.wait_while_for(
				&mut worker,
				|w| *w == Worker::Live && self.phase.load(Ordering::Acquire) == phase,
				delay,
			);
			if !quiet.timed_out() || *worker == Worker::Closed {
				continue;
			}
			if phase == IDLE {
				if self.phase.load(Ordering::Acquire) == IDLE {
					*worker = Worker::Absent;
					return;
				}
			} else if self
				.phase
				.compare_exchange(SETTLING, IDLE, Ordering::SeqCst, Ordering::SeqCst)
				.is_ok()
			{
				drop(worker);
				if self.told.swap(false, Ordering::AcqRel) {
					self.wake.wake();
				}
				self.inbox.note_consumed(0, true);
				worker = self.worker.lock();
			}
		}
	}

	/// Publishes changes while the producer still holds the screen, but
	/// only takes the publication lock after the comparison and parse.
	fn publish(&self, state: &mut Parsed) {
		let summary = ScreenSummary::of(&state.screen);
		let previous = &state.published;
		if summary == previous.borrowed() {
			return;
		}
		fn shared(value: Option<&str>, previous: &Option<Arc<str>>) -> Option<Arc<str>> {
			if value == previous.as_deref() {
				previous.clone()
			} else {
				value.map(Arc::from)
			}
		}
		state.published = summary.with_strings(
			shared(summary.app, &previous.app),
			shared(summary.live_title, &previous.live_title),
			shared(summary.status_app, &previous.status_app),
		);
		self.summary.lock().clone_from(&state.published);
		self.summary_changed.store(true, Ordering::Release);
	}

	/// Parses one bounded slice, releasing the screen for large frame
	/// preparation, cache reads and command lenses, and checking for teardown
	/// before applying their results on the next slice.
	fn slice(&self, pending: &mut Option<PendingPrepared>) {
		let state = if self.waits.load(Ordering::Acquire) {
			None
		} else {
			self.state.try_lock()
		};
		let Some(mut state) = state else {
			self.park();
			return;
		};
		state.advance_surface_clock();
		let mut stale = None;
		let (parsed, consumed) = if let Some(ready) = pending.take() {
			stale = state
				.screen
				.apply_prepared_surface(ready.surface, ready.generation);
			(true, ready.credit)
		} else {
			state.take(&self.inbox);
			let deadline = Instant::now() + JOB_SLICE;
			let stop = || self.waits.load(Ordering::Relaxed) || Instant::now() >= deadline;
			let (parsed, consumed) = state.parse(JOB_CHUNK, stop, ParseTarget::Worker);
			// Output that paused leaves a view due that no feed brings.
			let viewed = !state.screen.has_deferred_surface()
				&& state.screen.defer_surface_work(Screen::lens_fed);
			(parsed || viewed, consumed)
		};
		if parsed {
			// Set under the lock, so the owner's pump finds it in the screen.
			self.publish(&mut state);
			self.fresh.store(true, Ordering::Release);
		}
		let deferred = state
			.screen
			.take_deferred_surface()
			.map(|work| (work, state.screen.surface_generation()));
		state.deferred_in_flight = deferred.is_some();
		let more = state.backlogged();
		drop(state);
		self.let_go();
		drop(stale);
		if deferred.is_none() {
			self.inbox.note_consumed(consumed, false);
		}
		if parsed {
			self.tell();
		}
		if let Some((work, generation)) = deferred {
			*pending = Some(PendingPrepared { surface: work.prepare(), credit: consumed, generation });
			return;
		}
		if !more {
			// Publish the refill wait under the enqueue lock. Either the next
			// batch is here and we run on, or its kick finds us SETTLING.
			let queue = self.inbox.queue.lock();
			if queue.is_empty() {
				self.phase.store(SETTLING, Ordering::SeqCst);
			}
		}
	}

	/// Takes the state for the owner once this job lets go of it, after the
	/// chunk in hand.
	///
	/// The owner sleeps on `freed` instead of in the mutex's own wait, which
	/// spins with `sched_yield` first: macOS answers a yield by lowering the
	/// thread's priority for up to a scheduler quantum (10 ms), so with the
	/// cores busy parsing and packing a flood, the window's thread stayed off
	/// the CPU long after the state was free, and every window and tab it
	/// draws stalled with it.
	fn hand_over(&self) -> ArcMutexGuard<RawMutex, Parsed> {
		let mut gate = self.gate.lock();
		self.waits.store(true, Ordering::Relaxed);
		// Pairs with the fence in `Job::let_go`: either this sees the state
		// unlocked or the job sees the owner waiting.
		fence(Ordering::SeqCst);
		let guard = loop {
			if let Some(guard) = self.state.try_lock_arc() {
				break guard;
			}
			self.freed.wait(&mut gate);
		};
		self.waits.store(false, Ordering::Relaxed);
		guard
	}

	/// Wakes an owner waiting for the state ([`Job::hand_over`]), which the
	/// job just let go of.
	fn let_go(&self) {
		// Pairs with the fence in `Job::hand_over`.
		fence(Ordering::SeqCst);
		if self.waits.load(Ordering::Relaxed) {
			let _gate = self.gate.lock();
			self.freed.notify_one();
		}
	}

	/// The owner holds the state or waits for it: leaves the job to the end
	/// of its turn ([`Lease::release`]), waking it. If the owner already
	/// released, another slice can run immediately.
	fn park(&self) {
		self.phase.store(PARKED, Ordering::SeqCst);
		// Pairs with the fence in `Lease::release`.
		fence(Ordering::SeqCst);
		if self.state.is_locked() || self.waits.load(Ordering::Acquire) {
			tracing::trace!("pty job parked");
			self.tell();
			self.inbox.note_consumed(0, true);
		} else {
			// Restore RUNNING unless the release already did so.
			let _ = self
				.phase
				.compare_exchange(PARKED, RUNNING, Ordering::SeqCst, Ordering::SeqCst);
		}
	}

	/// Wakes the owner, unless it heard of this busy period already.
	fn tell(&self) {
		if !self.told.swap(true, Ordering::AcqRel) {
			self.wake.wake();
		}
	}
}

#[cfg(all(test, native))]
mod tests {
	use std::{
		fmt::Write as _,
		sync::{
			Arc,
			atomic::{AtomicBool, Ordering},
		},
		time::Duration,
	};

	use bytes::Bytes;
	use stencil_thread::{Builder, Qos, Wake};
	use web_time::Instant;

	use super::{IDLE, Lease, ParseTarget, Worker};
	use crate::{
		Config, Event, Invocation, Lens, LensValue, Lenses, OutputLine, Screen, SurfaceEnv,
		pty::{Inbox, Silent, SurfaceClock, Terminal},
	};

	/// `count` numbered lines, as a program printing them sends them.
	fn numbered(count: usize) -> String {
		let mut text = String::new();
		for n in 0..count {
			let _ = write!(text, "line {n}\r\n");
		}
		text
	}

	#[test]
	fn released_screen_summary_follows_worker_and_owner_edits_without_leasing() {
		use crate::status::{Blocker, State};

		let (sent, received) = flume::bounded(1);
		let inbox = Inbox::with_on_consumed(move |bytes, _| {
			if bytes != 0 {
				let _ = sent.send(bytes);
			}
		});
		let mut screen = Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
		let open = b"\x1b_tsp;o;{\"id\":\"chat\",\"mode\":\"screen\",\"chat\":true}\x1b\\";
		let close = b"\x1b_tsp;x;{\"id\":\"chat\"}\x1b\\";
		screen.feed(open);
		let mut term = Terminal::remote(screen, Silent, &inbox);
		term.parse_in_background(Wake::Noop);
		let first = term.with_screen_summary(|s| s.chat_doc.expect("restored chat"));

		inbox.push_output(Bytes::from_static(close), 1);
		assert_eq!(received.recv_timeout(Duration::from_secs(5)), Ok(1));
		term.with_screen_summary(|s| assert!(!s.live && s.chat_doc.is_none()));
		assert!(term.state.held.get().is_none(), "observing must leave the worker its screen");

		term.screen_mut().feed(open);
		term
			.screen_mut()
			.feed(b"\x1b]7501;state=blocked:kind=question\x07");
		for released in [false, true] {
			if released {
				term.release();
			}
			term.with_screen_summary(|s| {
				assert!(s.live_chat);
				assert_ne!(first.0, s.chat_doc.expect("new chat").0);
				assert_eq!(s.status, Some((State::Blocked, Some(Blocker::Question))));
			});
		}
		assert!(term.state.held.get().is_none(), "unchanged observations must not take a lease");

		let before = term.with_screen_summary(|s| s.chat_doc.expect("reopened chat"));
		let frame = concat!(
			"\x1b_tsp;f;",
			r#"{"sf":"chat","s":1,"ops":[["set","chat",{"tone":"pending"}]]}"#,
			"\x1b\\"
		);
		inbox.push_output(Bytes::from_static(frame.as_bytes()), 2);
		assert_eq!(received.recv_timeout(Duration::from_secs(5)), Ok(2));
		let after = term.with_screen_summary(|s| s.chat_doc.expect("edited chat"));
		assert_eq!(before.0, after.0);
		assert_eq!(before.1.instance(), after.1.instance());
		assert!(
			after.1.newer_than(Some(before.1)),
			"a streamed edit is observable before the next owner pump"
		);
		assert!(term.state.held.get().is_none());
	}

	/// A parser that catches up returns even sub-threshold credit without
	/// another push. Delivering the next batch inside that idle callback
	/// exercises its wake without depending on racing the worker timeout.
	#[test]
	fn parser_reuses_its_worker_and_flushes_partial_credit_on_silence() {
		let (report, reports) = flume::unbounded();
		let (resume, paused) = flume::bounded::<()>(0);
		let inbox = Inbox::with_on_consumed(move |bytes, flush| {
			let _ = report.send((std::thread::current().id(), bytes, flush));
			if flush {
				let _ = paused.recv();
			}
		});
		let mut term = Terminal::remote(Screen::new(8, 1), Silent, &inbox);
		term.parse_in_background(Wake::Noop);
		let next = || {
			reports
				.recv_timeout(Duration::from_secs(30))
				.expect("parser callback")
		};

		inbox.push_output(Bytes::from_static(b"a"), 1);
		let (worker, bytes, flush) = next();
		assert_eq!((bytes, flush), (1, false));
		assert_eq!(next(), (worker, 0, true));

		// The worker is still in the flush callback, but the parser is
		// already idle. This kick must neither spawn again nor be lost.
		inbox.push_output(Bytes::from_static(b"b"), 2);
		resume.send(()).expect("release the callback");
		assert_eq!(next(), (worker, 2, false));
		assert_eq!(next(), (worker, 0, true));
		assert!(term.pump());
		assert!(term.screen().runs(0)[0].text.starts_with("ab"));

		drop(term);
		assert!(!inbox.parses_in_background(), "a live worker must not keep its pane attached");
		drop(resume);
	}

	#[test]
	fn releasing_a_parked_parser_does_not_start_a_thread() {
		let (report, reports) = flume::unbounded();
		let inbox = Inbox::with_on_consumed(move |bytes, _| {
			let _ = report.send((std::thread::current().id(), bytes));
		});
		let mut term = Terminal::remote(Screen::new(8, 1), Silent, &inbox);
		term.parse_in_background(Wake::Noop);
		let _ = term.screen();
		let job = term.state.job.clone().unwrap();
		*job.worker.lock() = Worker::Live;
		inbox.push_output(Bytes::from_static(b"\x07"), 1);

		let (retired, retirement) = flume::bounded(1);
		let worker = Builder::new("test-parked-parser", Qos::User)
			.spawn(move || {
				job.run(Duration::ZERO);
				let _ = retired.send(());
			})
			.unwrap();
		let timeout = Duration::from_secs(5);
		let id = worker.thread().id();
		assert_eq!(reports.recv_timeout(timeout), Ok((id, 0)), "worker parked behind the owner");
		// An immediate idle deadline gives a worker that treats PARKED as
		// quiet a chance to exit before releasing the screen.
		let _ = retirement.recv_timeout(Duration::from_millis(250));

		term.release();
		assert_eq!(
			reports.recv_timeout(timeout),
			Ok((id, 1)),
			"the queued output must be parsed by the parked worker"
		);
		assert!(term.pump());
		assert!(matches!(term.events()[..], [Event::Bell]));
		assert_eq!(retirement.recv_timeout(timeout), Ok(()), "a quiet worker can still retire");
		worker.join().unwrap();
	}

	/// When thread creation fails, the producer can keep relying on the
	/// registered delivery wake. The owner's pump drains real queued bytes
	/// and credit before reporting exit, without needing a worker.
	#[test]
	fn parser_handoff_to_owner_keeps_delivery_wakes_and_exit_order() {
		let (credit_tx, credits) = flume::unbounded();
		let inbox = Inbox::with_on_consumed(move |bytes, flush| {
			let _ = credit_tx.send((bytes, flush));
		});
		let (wake_tx, wakes) = flume::unbounded();
		let mut term = Terminal::remote(Screen::new(8, 1), Silent, &inbox);
		term.parse_in_background(Wake::Channel(wake_tx));
		term.state.job.as_ref().expect("registered").use_owner();
		assert!(wakes.try_recv().is_ok(), "start pumping on handoff");

		for bytes in [b"a", b"b"] {
			inbox.push_output(Bytes::from_static(bytes), 17);
			assert!(inbox.parses_in_background(), "the inbox still owns delivery wakes");
			assert!(wakes.try_recv().is_ok(), "push woke the owner");
			assert!(term.backlogged());
			if bytes == b"b" {
				term.status = Some(3);
				assert_eq!(term.exit_status(), None);
			}
			assert!(term.pump());
			assert_eq!(credits.try_recv(), Ok((17, true)));
			assert!(!term.backlogged());
			term.release();
		}
		assert!(term.screen().runs(0)[0].text.starts_with("ab"));
		assert_eq!(term.exit_status(), Some(3));
	}

	/// An exit that arrives after the last receipt is parsed need not wait
	/// for a later wake from credit settlement: there may be no screen
	/// change (and hence no initial wake) in that entire burst.
	#[test]
	fn receipt_only_worker_does_not_hold_exit_for_its_settlement_timer() {
		let (parsed, receipt) = flume::bounded(1);
		let (resume, paused) = flume::bounded::<()>(0);
		let inbox = Inbox::with_on_consumed(move |bytes, _| {
			if bytes != 0 {
				let _ = parsed.send(bytes);
				let _ = paused.recv();
			}
		});
		let mut term = Terminal::remote(Screen::new(8, 1), Silent, &inbox);
		term.parse_in_background(Wake::Noop);
		inbox.push_credit(17);
		assert_eq!(receipt.recv_timeout(Duration::from_secs(30)), Ok(17));
		// All output is parsed, but the worker is still in the callback
		// before either SETTLING or IDLE is published.
		term.status = Some(3);
		assert_eq!(term.exit_status(), Some(3));
		drop(resume);
	}

	/// A flood parsed in the background while its owner keeps taking the
	/// screen and letting it go ends as the flood parsed in one go: however
	/// the job's parks and resumes fall between the owner's turns, no
	/// output is lost or parsed twice, and the owner always hears of it.
	#[test]
	fn background_parse_survives_owner_turns() {
		let flood = numbered(20_000);
		let mut whole = Screen::new(40, 10);
		whole.feed(flood.as_bytes());
		let inbox = Inbox::new();
		let mut term = Terminal::remote(Screen::new(40, 10), Silent, &inbox);
		let (tx, woken) = flume::bounded(1);
		term.parse_in_background(Wake::Channel(tx));
		let pusher = Builder::new("test-pusher", Qos::User)
			.spawn(move || {
				for chunk in flood.as_bytes().chunks(997) {
					inbox.push(chunk);
				}
			})
			.expect("the pusher starts");
		let deadline = Instant::now() + Duration::from_secs(30);
		loop {
			let _ = woken.recv_timeout(Duration::from_millis(2));
			term.pump();
			let done = pusher.is_finished() && !term.backlogged();
			// The owner's turn: it looks at the screen, then lets go.
			assert!(Instant::now() < deadline, "{}", term.screen().scrollback_text());
			term.release();
			if done {
				break;
			}
		}
		assert_eq!(term.screen().scrollback_text(), whole.scrollback_text());
	}

	/// An owner taking the screen back while the job parses, turn after
	/// turn, always gets it once the job's chunk is parsed, and nothing is
	/// lost or parsed twice: an owner left asleep for a let-go that never
	/// comes would freeze the window drawing the terminal.
	#[test]
	fn owner_takes_the_screen_back_mid_parse() {
		let flood = numbered(400_000);
		let mut whole = Screen::new(40, 10);
		whole.feed(flood.as_bytes());
		let inbox = Inbox::new();
		let mut term = Terminal::remote(Screen::new(40, 10), Silent, &inbox);
		term.parse_in_background(Wake::Noop);
		// Queued at once: the job parses chunk after chunk, so the owner's
		// turns land in the middle of one.
		inbox.push(flood.as_bytes());
		let deadline = Instant::now() + Duration::from_secs(30);
		while term.backlogged() {
			assert!(Instant::now() < deadline, "the job never finished");
			term.pump();
			term.release();
			std::thread::sleep(Duration::from_micros(50));
		}
		term.pump();
		assert_eq!(term.screen().scrollback_text(), whole.scrollback_text());
	}

	#[cfg(unix)]
	#[test]
	fn owner_can_read_the_screen_while_its_parser_waits_for_a_cached_blob() {
		use std::{fs, os::unix::fs::OpenOptionsExt as _, process::Command};

		let dir = std::env::temp_dir().join(format!("stencil-parser-blob-{}", std::process::id()));
		fs::create_dir_all(&dir).unwrap();
		let id = crate::surface::sha256_hex(b"not yet present");
		let path = dir.join(&id);
		// Opening the FIFO for reading models a cache read that has not
		// returned. No writer connects until after the screen read.
		assert!(
			Command::new("mkfifo")
				.arg(&path)
				.status()
				.unwrap()
				.success()
		);
		let png = b"\x89PNG\r\n\x1a\ncached reference";
		let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/>"#;
		let png_id = crate::surface::sha256_hex(png);
		let svg_id = crate::surface::sha256_hex(svg);
		fs::write(dir.join(&png_id), png).unwrap();
		fs::write(dir.join(&svg_id), svg).unwrap();

		let mut screen = Screen::with_config(80, 24, Config {
			surfaces: true,
			blob_cache: Some(dir.clone()),
			..Config::default()
		});
		screen.feed(b"\x1b_tsp;o;{\"id\":\"chat\",\"mode\":\"screen\"}\x1b\\");
		let image =
			|node: &str, blob: &str| serde_json::json!({"id":node,"k":"image","p":{"blob":blob}});
		let frame = serde_json::json!({
			"sf":"chat","s":1,"ops":[
				["add","waiting","chat",null,image("waiting", &id)],
				["add","cached","chat",null,image("cached", &png_id)],
			],
		});
		let absent = crate::surface::sha256_hex(b"no cache entry");
		let query = serde_json::json!({"q":"blobs", "ids":[absent, svg_id, png_id, svg_id]});
		let (sent, received) = flume::bounded(1);
		let inbox = Inbox::with_on_consumed(move |bytes, _| {
			if bytes > 0 {
				sent.send(bytes).unwrap();
			}
		});
		let mut term = Terminal::remote(screen, Silent, &inbox);
		term.parse_in_background(Wake::Noop);
		inbox.push_output(Bytes::from(format!("\x1b_tsp;f;{frame}\x1b\\")), 42);
		inbox.push_output(Bytes::from(format!("\x1b_tsp;q;{query}\x1b\\after")), 43);
		let (seen, observed) = flume::bounded(1);
		let owner = Builder::new("test-screen-owner", Qos::User)
			.spawn(move || {
				let deadline = Instant::now() + Duration::from_secs(5);
				while term.screen().surfaces().live().unwrap().seq() == 0 {
					term.release();
					assert!(Instant::now() < deadline, "parser did not apply the frame");
					std::thread::sleep(Duration::from_millis(1));
				}
				term.release();
				seen.send(()).unwrap();
				term
			})
			.unwrap();
		let before_disk = observed.recv_timeout(Duration::from_secs(2));
		let early_credit = received.try_recv();

		// Unblock and join both sides even when the owner could not read.
		let deadline = Instant::now() + Duration::from_secs(5);
		loop {
			match fs::OpenOptions::new()
				.write(true)
				.custom_flags(libc::O_NONBLOCK)
				.open(&path)
			{
				Ok(writer) => {
					drop(writer);
					break;
				},
				Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
					assert!(Instant::now() < deadline, "parser never opened the cache entry");
					std::thread::sleep(Duration::from_millis(1));
				},
				Err(error) => panic!("cannot open the test cache entry: {error}"),
			}
		}
		let mut term = owner.join().unwrap();
		let credit = received.recv_timeout(Duration::from_secs(5)).unwrap();
		let credit = if credit == 42 {
			credit + received.recv_timeout(Duration::from_secs(5)).unwrap()
		} else {
			credit
		};
		fs::remove_dir_all(dir).unwrap();
		assert_eq!(before_disk, Ok(()), "screen read waited for the cache");
		assert_eq!(early_credit, Err(flume::TryRecvError::Empty));
		assert_eq!(credit, 85);
		assert_eq!(term.screen_mut().take_missing_blobs(), [id]);
		let replies = String::from_utf8(term.screen_mut().take_replies()).unwrap();
		let blobs = replies
			.split("\x1b\\")
			.filter_map(|reply| reply.strip_prefix("\x1b_tsp;r;"))
			.map(|body| serde_json::from_str::<serde_json::Value>(body).unwrap())
			.find(|body| body["r"] == "blobs");
		assert_eq!(blobs.unwrap()["have"], serde_json::json!([svg_id, png_id, svg_id]));
		let screen = term.screen();
		assert!(screen.runs(0)[0].text.starts_with("after"));
		assert_eq!(screen.surfaces().blob(&png_id).unwrap().bytes(), png);
		assert_eq!(screen.surfaces().blob(&svg_id).unwrap().bytes(), svg);
	}

	#[test]
	fn mirror_only_returns_credit_after_parsing_its_preceding_bytes() {
		let inbox = Inbox::new();
		inbox.push_output(Bytes::from_static(b"a"), 200);
		inbox.push_bytes(Bytes::from_static(b"b"));
		inbox.push_credit(312);
		let mut lease = Lease::new(Screen::new(10, 2));
		let state = lease.get_mut();
		state.take(&inbox);
		assert_eq!(state.parse(1, || true, ParseTarget::Owner(None)), (true, 0));
		assert_eq!(state.parse(1, || true, ParseTarget::Owner(None)), (true, 512));
		assert!(state.screen.runs(0)[0].text.starts_with("ab"));
	}

	#[test]
	fn native_frames_and_raw_output_share_token_boundaries_and_replay_order() {
		use serde_json::json;

		use crate::{Tee, surface::Frame};

		let screen = || Screen::with_config(24, 4, Config { surfaces: true, ..Config::default() });
		let inbox = Inbox::new();
		let mut lease = Lease::new(screen());
		let state = lease.get_mut();
		let mut tee = Tee {
			raw: Some(Vec::new()),
			blobless: Some(Vec::new()),
			imageless: Some(Vec::new()),
			..Tee::default()
		};

		// Split the open and a printed scalar across native frames. The
		// pending raw token finishes first; subsequent raw tokens do not.
		inbox.push(b"\x1b_tsp;o;{\"id\":\"p\",\"mode\":\"screen\"}");
		inbox.push_surface_frame(Frame {
			sf:  "p".into(),
			s:   1,
			ops: vec![json!(["add", "t", "p", null, {"id":"t","k":"text","p":{"text":"old"}}])],
		});
		state.take(&inbox);
		state.parse(2, || false, ParseTarget::Owner(Some(&mut tee)));
		inbox.push(b"\x1b\\\xe7");
		inbox.push_surface_frame(Frame {
			sf:  "p".into(),
			s:   2,
			ops: vec![json!(["del", "missing"]), json!(["text", "t", "replace", "new"])],
		});
		inbox.push_credit(12);
		inbox.push(b"\x95\x8c\x1b]2;after\x07\x1b_tsp;f;{\"sf\":\"p\",\"s\":3,\"ops\":[[\"text\",\"t\",\"append\",\"!\"]]}\x1b\\");
		state.take(&inbox);
		assert_eq!(state.parse(2, || false, ParseTarget::Owner(Some(&mut tee))), (true, 12));

		let check = |s: &mut Screen| {
			let surface = s.surfaces().iter().find(|s| s.is_open()).unwrap();
			assert_eq!(surface.seq(), 3);
			assert_eq!(surface.doc().node_text("t"), Some("new!"));
			assert!(s.runs(0)[0].text.starts_with('界'));
			assert_eq!(s.title(), "after");
			let replies = String::from_utf8(s.take_replies()).unwrap();
			assert!(replies.contains("\"s\":2,\"op\":0"), "{replies}");
		};
		check(&mut state.screen);
		for bytes in [tee.raw, tee.blobless, tee.imageless].into_iter().flatten() {
			let mut replay = screen();
			replay.feed(&bytes);
			check(&mut replay);
		}

		// A frame after close must not mutate or resurrect the old instance.
		inbox.push(b"\x1b_tsp;x;{\"id\":\"p\",\"keep\":false}\x1b\\");
		inbox.push_surface_frame(Frame { sf: "p".into(), s: 4, ops: vec![] });
		state.take(&inbox);
		state.parse(2, || false, ParseTarget::Owner(None));
		assert!(state.screen.surfaces().iter().all(|s| !s.is_open()));
	}

	#[test]
	fn mirror_releases_consumed_payloads_before_draining_the_queue() {
		struct Payload(Arc<AtomicBool>);

		impl AsRef<[u8]> for Payload {
			fn as_ref(&self) -> &[u8] {
				b"ab"
			}
		}

		impl Drop for Payload {
			fn drop(&mut self) {
				self.0.store(true, Ordering::Relaxed);
			}
		}

		let released = Arc::new(AtomicBool::new(false));
		let inbox = Inbox::new();
		inbox.push_bytes(Bytes::from_owner(Payload(Arc::clone(&released))));
		// Independent owned frames; tiny consecutive frames may coalesce.
		inbox.push_bytes(Bytes::from(vec![b'c'; 1024]));
		let mut lease = Lease::new(Screen::new(10, 2));
		let state = lease.get_mut();
		state.take(&inbox);

		state.parse(1, || true, ParseTarget::Owner(None));
		assert!(!released.load(Ordering::Relaxed), "the chunk still has an unread byte");
		state.parse(1, || true, ParseTarget::Owner(None));
		assert!(released.load(Ordering::Relaxed), "the consumed payload must not stay allocated");
		state.parse(1, || true, ParseTarget::Owner(None));
		assert!(state.screen.runs(0)[0].text.starts_with("abc"));
	}

	#[test]
	fn a_mirror_keeps_its_final_output_before_reporting_exit() {
		let inbox = Inbox::new();
		let mut term = Terminal::remote(Screen::new(8, 1), Silent, &inbox);
		term.status = Some(7);
		for byte in b"abcdef" {
			inbox.push(&[*byte]);
		}
		assert_eq!(term.exit_status(), None, "output still queued");
		let state = term.state.get_mut();
		state.take(&inbox);
		state.parse(2, || true, ParseTarget::Owner(None));
		assert_eq!(term.exit_status(), None, "output only partially parsed");
		term.pump();
		assert_eq!(term.exit_status(), Some(7));
		assert!(term.screen().runs(0)[0].text.starts_with("abcdef"));
	}

	/// A fresh timer received after silence starts at its sent age, not at
	/// that age plus all the time since the owner's previous poll. The same
	/// clock stamps count-ups, countdowns and nested agent ages.
	#[test]
	fn background_surface_ages_do_not_inherit_idle_time() {
		let screen = Screen::with_config(40, 10, Config { surfaces: true, ..Config::default() });
		let inbox = Inbox::new();
		let mut term = Terminal::remote(screen, Silent, &inbox);
		let started = Instant::now();
		term.set_surface_clock(SurfaceClock::Realtime { ms: 1000, at: started });
		term.parse_in_background(Wake::Noop);
		let job = term
			.state
			.job
			.clone()
			.expect("the terminal parses in the background");
		std::thread::sleep(Duration::from_millis(100));
		let sent = Instant::now();
		inbox.push(
			concat!(
				"\x1b_tsp;o;{\"id\":\"s1\"}\x1b\\",
				"\x1b_tsp;f;{\"sf\":\"s1\",\"s\":1,\"ops\":[",
				"[\"add\",\"main\",\"s1\",null,{\"id\":\"main\",\"k\":\"col\",\"c\":[",
				"{\"id\":\"up\",\"k\":\"elapsed\",\"p\":{\"age\":2500}},",
				"{\"id\":\"down\",\"k\":\"elapsed\",\"p\":{\"age\":-5000}},",
				"{\"id\":\"agent\",\"k\":\"agent\",\"p\":{\"name\":\"worker\",",
				"\"status\":\"running\",\"stats\":{\"age\":1200}}}",
				"]}]]}\x1b\\"
			)
			.as_bytes(),
		);
		let deadline = Instant::now() + Duration::from_secs(30);
		while job.phase.load(Ordering::Acquire) != IDLE || inbox.pending() {
			assert!(Instant::now() < deadline, "the job never finished");
			std::thread::sleep(Duration::from_millis(1));
		}
		// The window's next poll samples its own clock before drawing.
		let at = Instant::now();
		let ms = 1000 + u64::try_from(at.duration_since(started).as_millis()).expect("short test");
		term.set_surface_clock(SurfaceClock::Realtime { ms, at });
		assert!(term.pump());
		let clock = term.screen().surfaces().clock();
		let surface = term.screen().surfaces().live().expect("surface opened");
		let doc = surface.doc();
		let transit = i64::try_from(sent.elapsed().as_millis()).expect("short test") + 1;
		for (id, age) in [("up", 2500), ("down", -5000)] {
			let shown = doc.get(id).expect("timer").age_at(clock).expect("age");
			assert!((age..=age + transit).contains(&shown), "{id}: {shown} after {transit} ms");
		}
		let shown = doc
			.get("agent")
			.expect("agent")
			.nested_age_at("stats", clock)
			.expect("nested age");
		assert!((1200..=1200 + transit).contains(&shown), "{shown} after {transit} ms");
	}

	/// A clock sampled before another pane's slow work retains that original
	/// measurement instant when it finally reaches this terminal. The delay
	/// is simulated by the sample itself, not a sleep or scheduler timing.
	#[test]
	fn delayed_surface_clock_sample_keeps_its_measurement_instant() {
		let inbox = Inbox::new();
		let mut term = Terminal::remote(Screen::new(40, 10), Silent, &inbox);
		let at = Instant::now()
			.checked_sub(Duration::from_millis(500))
			.expect("a past instant");
		let sample = SurfaceClock::Realtime { ms: 1000, at };
		term.set_surface_clock(sample);
		let applied = term.screen().surfaces().clock();
		assert!(applied >= 1500, "delayed sample applied as {applied}");
		term.parse_in_background(Wake::Noop);
		let job = term.state.job.clone().expect("background parser");
		inbox.push(b"output after the delayed clock sample");
		let deadline = Instant::now() + Duration::from_secs(30);
		while job.phase.load(Ordering::Acquire) != IDLE || inbox.pending() {
			assert!(Instant::now() < deadline, "the job never finished");
			std::thread::sleep(Duration::from_millis(1));
		}
		assert!(term.pump());
		assert!(term.screen().surfaces().clock() >= applied, "the worker keeps the same origin");
		// Reusing the sample for a later pane cannot reset its age either.
		term.set_surface_clock(sample);
		assert!(term.screen().surfaces().clock() >= applied);
	}

	/// Foreground parsing and a background replay on a virtual clock advance
	/// only when the host says so, not by time spent executing the replay.
	#[test]
	fn explicit_surface_clocks_stay_on_host_time() {
		for background in [false, true] {
			let clock = |ms| {
				if background {
					SurfaceClock::Fixed(ms)
				} else {
					SurfaceClock::Realtime { ms, at: Instant::now() }
				}
			};
			let inbox = Inbox::new();
			let mut term = Terminal::remote(Screen::new(40, 10), Silent, &inbox);
			term.set_surface_clock(clock(1000));
			let first = term.screen().surfaces().clock();
			if background {
				assert_eq!(first, 1000);
				term.parse_in_background(Wake::Noop);
			}
			let job = term.state.job.clone();
			let wait = || {
				if let Some(job) = &job {
					let deadline = Instant::now() + Duration::from_secs(30);
					while job.phase.load(Ordering::Acquire) != IDLE || inbox.pending() {
						assert!(Instant::now() < deadline, "the job never finished");
						std::thread::sleep(Duration::from_millis(1));
					}
				}
			};
			std::thread::sleep(Duration::from_millis(20));
			inbox.push(b"replayed output");
			wait();
			assert!(term.pump());
			assert_eq!(term.screen().surfaces().clock(), first);
			term.set_surface_clock(clock(4000));
			let second = term.screen().surfaces().clock();
			if background {
				assert_eq!(second, 4000);
			}
			term.release();
			inbox.push(b" later");
			wait();
			assert!(term.pump());
			assert_eq!(term.screen().surfaces().clock(), second);
		}
	}

	#[test]
	fn a_missed_poll_reserves_the_next_turn_without_losing_output() {
		let (sent, received) = flume::bounded(1);
		let inbox = Inbox::with_on_consumed(move |bytes, _| {
			if bytes > 0 {
				sent.send(bytes).unwrap();
			}
		});
		let mut term = Terminal::remote(Screen::new(40, 10), Silent, &inbox);
		term.parse_in_background(Wake::Noop);
		let job = term.state.job.clone().unwrap();
		// Hold the parser's lease across a complete window turn. Even if
		// the burst ended without drawing, that poll must be retried.
		let parsing = job.state.lock();
		assert!(!term.try_acquire());
		term.release();
		drop(parsing);
		assert!(term.backlogged());
		// If another view gets the lease first, rendering it doesn't
		// satisfy a deferred poll. An exit may be all that's left to take.
		let _ = term.screen();
		term.release();
		assert!(term.backlogged());
		assert!(!term.pump());
		assert!(!term.backlogged());
		term.release();

		// Even an active producer must give the next turn to the owner.
		let parsing = job.state.lock();
		assert!(!term.try_acquire());
		term.release();
		drop(parsing);
		inbox.push_output(Bytes::from_static(b"\x07"), 1);
		assert!(term.try_acquire());
		assert!(!term.pump(), "the worker yielded to the pending turn");
		term.release();
		assert_eq!(
			received.recv_timeout(Duration::from_secs(2)),
			Ok(1),
			"the release must resume the worker"
		);
		assert!(term.pump());
		assert!(matches!(term.events()[..], [Event::Bell]));
	}

	/// What the job parsed stays owed to the owner after the job goes idle,
	/// until a pump takes it: a host that pumps only on wakes and while the
	/// terminal is backlogged (a window out of sight draws no frames) still
	/// takes the events that output raised, instead of leaving them in the
	/// screen until something else wakes it.
	#[test]
	fn parsed_output_stays_backlogged_until_pumped() {
		let inbox = Inbox::new();
		let mut term = Terminal::remote(Screen::new(40, 10), Silent, &inbox);
		term.parse_in_background(Wake::Noop);
		let job = term
			.state
			.job
			.clone()
			.expect("the terminal parses in the background");
		inbox.push(b"\x07");
		let deadline = Instant::now() + Duration::from_secs(30);
		while job.phase.load(Ordering::Acquire) != IDLE {
			assert!(Instant::now() < deadline, "the job never finished");
			std::thread::sleep(Duration::from_millis(1));
		}
		assert!(term.backlogged(), "the bell waits in the screen");
		assert!(term.pump());
		assert!(matches!(term.events()[..], [Event::Bell]));
		assert!(!term.backlogged());
	}

	/// A large (>4 KiB) chunked TSP frame parsed by the background worker takes
	/// the off-lock prepare path and preserves exact ordering with follow-up
	/// frames and grid output in the same byte chunk, even while the owner
	/// takes and releases turns concurrently.
	#[test]
	fn background_worker_defers_large_surface_frames_off_lock_in_order() {
		let mut children = Vec::with_capacity(200);
		for i in 0..200 {
			children.push(serde_json::json!({
				"id": format!("n{i}"),
				"k": "text",
				"p": {"text": format!("row {i} payload padding to exceed 4KiB")}
			}));
		}
		let big_body = serde_json::json!({
			"sf": "chat",
			"s": 1,
			"ops": [["add", "main", "chat", null, {"id": "main", "k": "col", "c": children}]]
		})
		.to_string();
		assert!(big_body.len() > 8192);

		let mut wire = Vec::new();
		wire.extend_from_slice(
			b"\x1b_tsp;o;{\"id\":\"chat\",\"mode\":\"inline\",\"chat\":true,\"title\":\"My Chat\"}\x1b\\",
		);
		crate::surface::wire::chunked(&mut wire, "f", "c=big", big_body.as_bytes(), 2048);
		// Follow-up op in the exact same byte burst referring to nodes from the
		// big frame.
		wire.extend_from_slice(
			b"\x1b_tsp;f;{\"sf\":\"chat\",\"s\":2,\"ops\":[[\"text\",\"n199\",\"append\",\"!\"],[\"settle\",\"main\"]]}\x1b\\",
		);

		let mut reference =
			Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
		reference.feed(&wire);

		let (done_tx, done_rx) = flume::bounded(1);
		let inbox = Inbox::with_on_consumed(move |bytes, _| {
			if bytes > 0 {
				let _ = done_tx.send(bytes);
			}
		});
		let screen = Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
		let mut term = Terminal::remote(screen, Silent, &inbox);
		term.parse_in_background(Wake::Noop);

		inbox.push_output(Bytes::from(wire), 42);
		// Repeatedly take and release owner turns while the worker parses.
		let deadline = Instant::now() + Duration::from_secs(10);
		let mut got_credit = false;
		while !got_credit {
			assert!(Instant::now() < deadline, "background large frame never finished");
			if done_rx.try_recv().is_ok() {
				got_credit = true;
			}
			term.pump();
			term.release();
			std::thread::sleep(Duration::from_micros(50));
		}
		term.pump();
		let live = term.screen().surfaces().live().expect("live chat");
		let live_key = live.key();
		let ref_live = reference.surfaces().live().expect("ref live chat");
		live.doc().check();
		assert_eq!(live.doc().to_wire(), ref_live.doc().to_wire());
		assert!(live.doc().get("main").unwrap().settled());
		assert_eq!(live.doc().get("n199").unwrap().text(), "row 199 payload padding to exceed 4KiB!");
		term.release();

		// Verify new ScreenSummary fields without taking a lease.
		term.with_screen_summary(|s| {
			assert!(s.listening);
			assert!(s.live && s.live_chat);
			assert_eq!(s.live_id, Some(live_key));
			assert_eq!(s.live_title, Some("My Chat"));
			assert!(s.live_flows);
			assert_eq!(s.editing_id, Some(live_key));
			assert!(!s.paste_events);
		});
		assert!(term.state.held.get().is_none());

		// Suspend disables `live_flows`; large `del` exercises deferred
		// background drop.
		term.screen_mut().feed(
			b"\x1b_tsp;f;{\"sf\":\"chat\",\"s\":3,\"ops\":[[\"suspend\"],[\"del\",\"main\"]]}\x1b\\",
		);
		term.screen().surfaces().live().unwrap().doc().check();
		term.release();
		term.with_screen_summary(|s| {
			assert!(s.live);
			assert!(!s.live_flows);
		});

		// Hibernation updates `live_id` -> None while `editing_id` stays the
		// inline surface, and ?5522 updates `paste_events`.
		term.screen_mut().feed(b"\x1b[?5522h");
		term.screen_mut().hibernate_live_surfaces();
		let expected_inline = term.screen().surfaces().active_inline_id();
		term.release();
		term.with_screen_summary(|s| {
			assert!(!s.live);
			assert!(!s.listening);
			assert_eq!(s.live_id, None);
			assert_eq!(s.live_title, None);
			assert!(!s.live_flows);
			assert_eq!(s.editing_id, expected_inline);
			assert!(s.paste_events);
		});
	}

	/// A large frame still being prepared when the host is lost never reaches
	/// the screen kept to be read: that is taken out of the terminal, and the
	/// frame goes with what is left there.
	#[test]
	fn a_frame_in_preparation_never_reaches_a_lost_screen() {
		let config = Config { surfaces: true, ..Config::default() };
		let inbox = Inbox::new();
		let mut term = Terminal::remote(Screen::with_config(80, 24, config), Silent, &inbox);
		term.parse_in_background(Wake::Noop);
		term.release();
		let job = Arc::clone(term.state.job.as_ref().expect("a background parser"));
		// This test takes the worker's turns.
		*job.worker.lock() = super::Worker::Live;
		let mut wire = Vec::new();
		wire.extend_from_slice(
			b"\x1b_tsp;o;{\"id\":\"app\",\"mode\":\"screen\"}\x1b\\\x1b_tsp;f;{\"sf\":\"app\",\"s\":1,\"ops\":[[\"add\",\"main\",\"app\",null,{\"id\":\"main\",\"k\":\"col\",\"c\":[{\"id\":\"a\",\"k\":\"text\",\"p\":{\"text\":\"seen\"}}]}]]}\x1b\\",
		);
		let late = serde_json::json!({"sf": "app", "s": 2, "ops": [
			["set", "a", {"text": "late ".repeat(2000)}],
		]});
		crate::surface::wire::chunked(&mut wire, "f", "c=late", late.to_string().as_bytes(), 2048);
		inbox.push_output(Bytes::from(wire), 1);
		let mut pending = {
			let mut state = job.state.lock();
			state.take(&job.inbox);
			let (_, credit) = state.parse(super::JOB_CHUNK, || false, ParseTarget::Worker);
			let late = state.screen.take_deferred_surface().expect("a large frame");
			state.deferred_in_flight = true;
			let generation = state.screen.surface_generation();
			Some(super::PendingPrepared { surface: late.prepare(), credit, generation })
		};

		let mut kept = std::mem::replace(term.screen_mut(), Screen::new(1, 1));
		kept.program_lost();
		term.release();
		job.slice(&mut pending);
		assert!(pending.is_none(), "the frame had its turn");
		assert!(term.screen().surfaces().is_empty());
		let doc = kept.surfaces().iter().next().expect("the kept app").doc();
		doc.check();
		assert_eq!(doc.text(), "seen\n");
	}

	/// Reads `slow`, taking as long over a finished command (`ends`) or over a
	/// view while it runs as the test holds `gate`.
	struct SlowLens {
		ends:    bool,
		ended:   bool,
		lines:   usize,
		tail:    usize,
		reading: flume::Sender<()>,
		gate:    flume::Receiver<()>,
	}

	impl Lens for SlowLens {
		fn id(&self) -> &'static str {
			"test.slow"
		}

		fn live(&self) -> bool {
			!self.ends
		}

		fn line(&mut self, _line: &OutputLine) {
			self.lines += 1;
		}

		fn tail(&mut self, lines: Vec<OutputLine>) {
			self.tail = lines.len();
		}

		fn finish(&mut self, _status: i32) {
			self.ended = true;
			self.tail = 0;
		}

		fn view(&mut self) -> Option<LensValue> {
			if self.ends == self.ended {
				let _ = self.reading.send(());
				let _ = self.gate.recv_timeout(Duration::from_secs(20));
			}
			let text = format!("{} lines", self.lines + self.tail);
			Some(serde_json::json!({"k": "text", "p": {"text": text}}))
		}
	}

	struct SlowLenses {
		ends:    bool,
		reading: flume::Sender<()>,
		gate:    flume::Receiver<()>,
	}

	impl Lenses for SlowLenses {
		fn open(&self, run: &Invocation<'_>) -> Option<Box<dyn Lens>> {
			(run.line == "slow").then(|| {
				Box::new(SlowLens {
					ends:    self.ends,
					ended:   false,
					lines:   0,
					tail:    0,
					reading: self.reading.clone(),
					gate:    self.gate.clone(),
				}) as Box<dyn Lens>
			})
		}
	}

	/// A background-parsed terminal running `slow`, whose lens says on the
	/// first channel that it reads and goes on at a word on the second.
	fn slow_terminal(
		ends: bool,
	) -> (Terminal, Inbox, flume::Receiver<()>, flume::Sender<()>, flume::Receiver<u64>) {
		let (reading, reads) = flume::unbounded();
		let (go, gate) = flume::unbounded();
		let mut screen = Screen::with_config(80, 24, Config {
			lenses: Some(Arc::new(SlowLenses { ends, reading, gate })),
			..Config::default()
		});
		screen.set_surface_env(SurfaceEnv { lenses: true, ..SurfaceEnv::default() });
		let (sent, credits) = flume::unbounded();
		let inbox = Inbox::with_on_consumed(move |bytes, _| {
			if bytes > 0 {
				let _ = sent.send(bytes);
			}
		});
		let mut term = Terminal::remote(screen, Silent, &inbox);
		term.parse_in_background(Wake::Noop);
		(term, inbox, reads, go, credits)
	}

	/// The text of the lens's view, once it shows.
	fn lens_text(term: &Terminal) -> Option<String> {
		let surface = term.screen().surfaces().iter().next()?;
		surface.doc().node_text("native.0").map(str::to_owned)
	}

	/// Whether a row of the grid shows `text`.
	fn shows(term: &Terminal, text: &str) -> bool {
		let screen = term.screen();
		(0..screen.rows()).any(|row| screen.runs(row).iter().any(|run| run.text.contains(text)))
	}

	/// Runs `turn` on the terminal's owner thread; `None` when it still waits
	/// for the screen after two seconds, with the lens let go on then.
	fn owner_turn<T: Send + 'static>(
		mut term: Terminal,
		go: &flume::Sender<()>,
		turn: impl FnOnce(&mut Terminal) -> T + Send + 'static,
	) -> (Terminal, Option<T>) {
		let (done, turned) = flume::bounded(1);
		let owner = Builder::new("test-screen-owner", Qos::User)
			.spawn(move || {
				let _ = done.send(turn(&mut term));
				term.release();
				term
			})
			.unwrap();
		let out = turned.recv_timeout(Duration::from_secs(2)).ok();
		if out.is_none() {
			let _ = go.send(());
		}
		(owner.join().unwrap(), out)
	}

	/// A lens may take seconds over a long output once its command ends. The
	/// owner reads the screen meanwhile, and what follows the command's end
	/// waits for it.
	#[test]
	fn owner_can_read_the_screen_while_a_lens_reads_a_finished_command() {
		let (term, inbox, reads, go, credits) = slow_terminal(true);
		let output = numbered(4_000);
		let bytes = format!("\x1b]133;C;cmdline=slow\x07{output}\x1b]133;D;3\x07\x1b]133;A\x07after");
		inbox.push_output(Bytes::from(bytes), 7);
		let timeout = Duration::from_secs(10);
		reads.recv_timeout(timeout).expect("the lens reads");

		let (term, seen) = owner_turn(term, &go, |term| {
			term.pump();
			let ended = term
				.events()
				.iter()
				.any(|event| matches!(event, Event::CommandFinished { .. }));
			(ended, lens_text(term), shows(term, "after"))
		});
		assert_eq!(seen, Some((false, None, false)), "the screen as the command still runs");
		assert!(credits.try_recv().is_err(), "output not on the screen yet returns no credit");

		go.send(()).unwrap();
		assert_eq!(credits.recv_timeout(timeout), Ok(7));
		let mut term = term;
		term.pump();
		let ends: Vec<_> = term
			.events()
			.into_iter()
			.filter(|event| matches!(event, Event::CommandFinished { .. }))
			.collect();
		assert!(matches!(ends[..], [Event::CommandFinished { exit_status: 3 }]), "{ends:?}");
		assert_eq!(lens_text(&term).as_deref(), Some("4000 lines"));
		assert!(shows(&term, "after"));
	}

	/// A running command's view that comes due while its output pauses is the
	/// worker's to build too: the owner's pump only asks for it.
	#[test]
	fn owner_never_waits_for_a_running_commands_view() {
		let (mut term, inbox, reads, go, credits) = slow_terminal(false);
		term.set_surface_clock(SurfaceClock::Fixed(0));
		term.release();
		let timeout = Duration::from_secs(10);
		let output = numbered(4_000);
		inbox.push_output(Bytes::from(format!("\x1b]133;C;cmdline=slow\x07{output}")), 1);
		reads.recv_timeout(timeout).expect("the first view");
		go.send(()).unwrap();
		assert_eq!(credits.recv_timeout(timeout), Ok(1));
		// Within the tick: this output waits for the next view.
		inbox.push_output(Bytes::from_static(b"one more\r\n"), 2);
		assert_eq!(credits.recv_timeout(timeout), Ok(2));
		assert!(reads.is_empty());

		let (term, pumped) = owner_turn(term, &go, |term| {
			term.set_surface_clock(SurfaceClock::Fixed(1_000));
			term.pump();
		});
		assert_eq!(pumped, Some(()), "the pump leaves the view to the worker");
		reads.recv_timeout(timeout).expect("the view that came due");
		let (mut term, seen) = owner_turn(term, &go, |term| lens_text(term).is_some());
		assert_eq!(seen, Some(true), "the view before stays up");

		go.send(()).unwrap();
		let deadline = Instant::now() + timeout;
		while lens_text(&term).as_deref() != Some("4001 lines") {
			term.release();
			assert!(Instant::now() < deadline, "the new view never showed");
			std::thread::sleep(Duration::from_millis(1));
		}
	}

	/// The owner resets the screen while a lens reads: the block is gone for
	/// good, and what follows the command still arrives.
	#[test]
	fn a_reset_during_a_lens_read_drops_its_block_and_keeps_the_rest() {
		let (term, inbox, reads, go, credits) = slow_terminal(true);
		let output = numbered(4_000);
		let bytes = format!("\x1b]133;C;cmdline=slow\x07{output}\x1b]133;D;0\x07after");
		inbox.push_output(Bytes::from(bytes), 7);
		let timeout = Duration::from_secs(10);
		reads.recv_timeout(timeout).expect("the lens reads");
		let (term, reset) = owner_turn(term, &go, |term| term.screen_mut().feed(b"\x1bc"));
		assert_eq!(reset, Some(()));
		go.send(()).unwrap();
		assert_eq!(credits.recv_timeout(timeout), Ok(7));
		assert!(term.screen().surfaces().is_empty());
		assert!(shows(&term, "after"));
	}
}
