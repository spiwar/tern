//! Packing scrollback pages off the thread that feeds the screen.
//!
//! Sealing a page ([`super::scrollback`]) hands its lines to the background
//! packer thread, which packs them straight from their cells in the compact
//! live format ([`pack::encode_live`], [`Codec::Live`]); the page holds a
//! [`Packed`] that waits for the bytes only when someone needs them (reading,
//! changing or saving the page). At most [`BACKLOG`] pages wait for the
//! packer: a page sealed while that many do packs in place, on the thread
//! feeding the screen, so output arriving faster than the packer keeps up
//! shares its work instead of piling up unpacked lines or sleeping until a
//! job runs (a waiting thread yields, which macOS deprioritizes). A page
//! needed before its job started packs in place as well, so nobody waits for
//! a job queued behind others. Without threads (wasm32), pages pack in place.
//!
//! The packer is a thread of its own that sleeps on a condvar between bursts,
//! not jobs on the shared pool ([`stencil_thread::pool`]): a pool thread
//! spins, yielding, for a while after every job before it sleeps, and a job
//! per page kept every thread spinning while output streamed.
//!
//! The job hands the packed lines' cell buffers back ([`Packed::poll`]) via
//! [`Line::into_buffer`] with their dirty span recorded so
//! [`Line::from_buffer`] can blank them lazily via [`Line::stale`] instead of
//! zeroing every cell eagerly across cores before the screen overwrites them.

use std::{cell::OnceCell, sync::Arc};
#[cfg(native)]
use std::{
	cell::RefCell,
	collections::VecDeque,
	panic::{self, AssertUnwindSafe},
	sync::{
		LazyLock,
		atomic::{AtomicBool, AtomicUsize, Ordering},
	},
};

#[cfg(native)]
use parking_lot::{Condvar, Mutex};
#[cfg(native)]
use stencil_thread::{Builder, Qos};

use super::pack::{self, Codec, Corrupt, Writer};
use crate::cell::{Cell, Line};

/// A cell buffer and how many of its cells may not be blank.
pub(super) type Buffer = (Vec<Cell>, usize);

/// Pages waiting for the packer at most; sealing one more packs it in place,
/// bounding unpacked in-flight cell buffers while keeping the packer fed.
#[cfg(native)]
const BACKLOG: usize = 8;

/// Packer threads per process: one thread handles streaming bursts without
/// cross-core lock or allocator contention; overflow packs in place on the
/// screen thread.
#[cfg(native)]
const PACKERS: usize = 1;

/// A page's packed bytes, possibly still being packed.
#[derive(Debug)]
pub(super) struct Packed {
	/// The packed bytes and codec, once known.
	data:    OnceCell<(Arc<[u8]>, Codec)>,
	/// The job packing the page while `data` is unset.
	pending: Option<Arc<Slot>>,
	/// The cell buffers of lines packed in place, until [`Packed::poll`]
	/// hands them back.
	spares:  Vec<Buffer>,
}

/// Shared hand-off state between a [`Packed`] page and the packer thread:
/// avoids allocating a separate channel and mutex per page, and lets
/// [`Packed::poll`] check completion with a single atomic load.
#[derive(Debug)]
#[cfg_attr(wasm, allow(dead_code, reason = "wasm32 packs every page in place"))]
struct Slot {
	/// Fast-path flag set once `state` holds `Done` or `Disconnected`.
	#[cfg(native)]
	done:  AtomicBool,
	#[cfg(native)]
	state: Mutex<SlotState>,
	#[cfg(native)]
	wake:  Condvar,
}

#[cfg(native)]
#[derive(Debug)]
enum SlotState {
	/// Waiting for the packer thread (or a reader needing it first) to take it.
	Queued(Vec<Line>),
	/// Taken by the packer thread and currently being encoded.
	Running,
	/// Finished; ready for [`Packed::poll`] or [`Packed::resolved`].
	Done(Arc<[u8]>, Codec, Vec<Buffer>),
	/// Already consumed by [`Packed::poll`].
	Taken,
	/// The packer job dropped without publishing an answer.
	Disconnected,
}

#[cfg(native)]
impl Slot {
	fn queued(lines: Vec<Line>) -> Arc<Self> {
		Arc::new(Self {
			done:  AtomicBool::new(false),
			state: Mutex::new(SlotState::Queued(lines)),
			wake:  Condvar::new(),
		})
	}

	/// Takes the queued lines if the job has not started yet.
	fn take_queued(&self) -> Option<Vec<Line>> {
		let mut state = self.state.lock();
		if matches!(*state, SlotState::Queued(_)) {
			let prev = std::mem::replace(&mut *state, SlotState::Running);
			if let SlotState::Queued(lines) = prev {
				return Some(lines);
			}
		}
		None
	}

	/// Publishes the finished packed bytes and recycled cell buffers.
	fn finish(&self, bytes: Arc<[u8]>, codec: Codec, spares: Vec<Buffer>) {
		let mut state = self.state.lock();
		*state = SlotState::Done(bytes, codec, spares);
		self.done.store(true, Ordering::Release);
		self.wake.notify_all();
	}

	/// Marks the slot disconnected when a job unwinds without publishing.
	fn disconnect(&self) {
		let mut state = self.state.lock();
		if matches!(*state, SlotState::Running | SlotState::Queued(_)) {
			*state = SlotState::Disconnected;
			self.done.store(true, Ordering::Release);
			self.wake.notify_all();
		}
	}

	/// Non-blocking poll for completion.
	fn try_take(&self) -> Option<(Arc<[u8]>, Codec, Vec<Buffer>)> {
		if !self.done.load(Ordering::Acquire) {
			return None;
		}
		let mut state = self.state.lock();
		match std::mem::replace(&mut *state, SlotState::Taken) {
			SlotState::Done(bytes, codec, spares) => Some((bytes, codec, spares)),
			SlotState::Disconnected => panic!("scrollback packer disconnected"),
			SlotState::Taken => panic!("scrollback packer slot polled twice"),
			other => {
				*state = other;
				None
			},
		}
	}

	/// Blocks for the packed bytes, or packs queued lines in place if the job
	/// has not started yet.
	fn resolve(&self) -> (Arc<[u8]>, Codec) {
		let mut state = self.state.lock();
		if matches!(*state, SlotState::Queued(_)) {
			let prev = std::mem::replace(&mut *state, SlotState::Taken);
			drop(state);
			if let SlotState::Queued(lines) = prev {
				return pack_live(&lines);
			}
			unreachable!();
		}
		loop {
			match &*state {
				SlotState::Done(..) => {
					let SlotState::Done(bytes, codec, _spares) =
						std::mem::replace(&mut *state, SlotState::Taken)
					else {
						unreachable!();
					};
					drop(state);
					return (bytes, codec);
				},
				SlotState::Disconnected => panic!("scrollback packer disconnected"),
				SlotState::Running => self.wake.wait(&mut state),
				SlotState::Queued(_) | SlotState::Taken => {
					panic!("scrollback packer disconnected")
				},
			}
		}
	}
}

#[cfg(wasm)]
impl Slot {
	fn try_take(&self) -> Option<(Arc<[u8]>, Codec, Vec<Buffer>)> {
		panic!("scrollback packer disconnected")
	}

	fn resolve(&self) -> (Arc<[u8]>, Codec) {
		panic!("scrollback packer disconnected")
	}
}

impl Packed {
	/// Bytes compressed with `codec` already (a restored page).
	pub(super) fn new(bytes: Box<[u8]>, codec: Codec) -> Self {
		Self {
			data:    OnceCell::from((Arc::from(bytes), codec)),
			pending: None,
			spares:  Vec::new(),
		}
	}

	/// Stores freshly rewritten uncompressed `raw` bytes (from link remapping),
	/// re-compressing with the reusable thread-local fast LZ4 table when the
	/// original page used LZ4.
	pub(super) fn repack_live(raw: &[u8], codec: Codec) -> Self {
		let data = if codec.is_lz4() {
			#[cfg(native)]
			{
				SCRATCH.with_borrow_mut(|s| {
					if let Some(lz4) = pack::compress_fast_lz4_into(
						raw,
						&mut s.lz4_out,
						&mut s.fast_table,
						&mut s.lz4_large,
					) && lz4.len() < raw.len()
					{
						(Arc::from(lz4), codec)
					} else {
						(Arc::from(raw), codec.as_raw())
					}
				})
			}
			#[cfg(wasm)]
			{
				let lz4 = codec.compress(raw);
				if lz4.len() < raw.len() {
					(Arc::from(lz4), codec)
				} else {
					(Arc::from(raw), codec.as_raw())
				}
			}
		} else {
			(Arc::from(raw), codec)
		};
		Self { data: OnceCell::from(data), pending: None, spares: Vec::new() }
	}

	/// `lines`, packed by a packer thread when the backlog has room.
	pub(super) fn lines(lines: Vec<Line>) -> Self {
		match send(lines) {
			Ok(pending) => {
				Self { data: OnceCell::new(), pending: Some(pending), spares: Vec::new() }
			},
			Err(lines) => Self::here(lines),
		}
	}

	/// Submits a batch of pages to the packer thread under a single lock and
	/// wakeup; any pages past [`BACKLOG`] pack in place.
	pub(super) fn batch(pages: Vec<Vec<Line>>) -> Vec<Self> {
		send_batch(pages)
	}

	/// `lines`, packed on this thread; [`Packed::poll`] hands their cell
	/// buffers back.
	pub(super) fn here(lines: Vec<Line>) -> Self {
		let mut packed =
			Self { data: OnceCell::from(pack_live(&lines)), pending: None, spares: Vec::new() };
		let mut spares = Vec::with_capacity(lines.len());
		for line in lines {
			spares.push(line.into_buffer());
		}
		packed.spares = spares;
		packed
	}

	/// How many packed bytes the page takes; `None` while its job still
	/// packs it.
	pub(super) fn packed_len(&self) -> Option<usize> {
		self.data.get().map(|(bytes, _)| bytes.len())
	}

	/// The packed lines, decoded (waiting for live work).
	///
	/// # Errors
	/// When the bytes do not decompress or decode (a corrupt snapshot page).
	pub(super) fn decode_lines(&self) -> Result<Vec<Line>, Corrupt> {
		let (bytes, codec) = self.resolved();
		pack::decode_packed(*codec, bytes)
	}

	/// The page as snapshots store it: deflated (waiting for live work).
	/// When `strip_links` is `true`, drops stale OSC 8 hyperlink ids while
	/// transcoding without materializing `Line`/`Vec<Cell>`.
	///
	/// # Panics
	/// If an unresolved job disconnects, or a live page fails to
	/// transcode (memory the job wrote).
	pub(super) fn deflated(&self, strip_links: bool) -> Box<[u8]> {
		let (bytes, codec) = self.resolved();
		if !strip_links {
			return match codec {
				Codec::Deflate => bytes.as_ref().into(),
				Codec::Wire => Codec::Deflate.compress(bytes),
				Codec::WireLz4 | Codec::Live | Codec::LiveLz4 => deflate_live(bytes, *codec, false),
			};
		}
		deflate_live(bytes, *codec, true)
	}

	/// Resolves the page (dropping any pending slot and spare buffers) and
	/// LZ4-compresses uncompressed live/wire bytes whenever that shrinks them,
	/// so bounded overflow stores retain as much output as possible.
	pub(super) fn into_compressed(mut self) -> Self {
		let (bytes, codec) = self.shared();
		self.pending = None;
		self.spares.clear();
		let data = match codec {
			Codec::Wire | Codec::Live => compress_to_smallest(&bytes, codec),
			Codec::WireLz4 | Codec::LiveLz4 | Codec::Deflate => (bytes, codec),
		};
		Self { data: OnceCell::from(data), pending: None, spares: Vec::new() }
	}

	/// The bytes and codec, waiting for a running job, or packing the lines
	/// here when their job has not started (their cell buffers are then not
	/// handed back).
	///
	/// # Panics
	/// If an unresolved job disconnects instead of publishing history.
	fn resolved(&self) -> &(Arc<[u8]>, Codec) {
		self.data.get_or_init(|| {
			let pending = self
				.pending
				.as_ref()
				.expect("scrollback packer disconnected");
			pending.resolve()
		})
	}

	/// The bytes, without waiting for a running job.
	///
	/// # Panics
	/// If an unresolved job disconnects instead of publishing history.
	pub(super) fn bytes(&self) -> &[u8] {
		&self.resolved().0
	}

	/// The bytes and their codec, sharing the packed buffer.
	pub(super) fn shared(&self) -> (Arc<[u8]>, Codec) {
		let (bytes, codec) = self.resolved();
		(Arc::clone(bytes), *codec)
	}

	/// `None` while packing; otherwise takes the recycled buffers (possibly
	/// empty) and caches the bytes. Panics on unresolved job disconnection.
	pub(super) fn poll(&mut self) -> Option<Vec<Buffer>> {
		if self.data.get().is_some() {
			self.pending = None;
			return Some(std::mem::take(&mut self.spares));
		}
		let pending = self
			.pending
			.as_ref()
			.expect("scrollback packer disconnected");
		let (bytes, codec, spares) = pending.try_take()?;
		self.pending = None;
		let _ = self.data.set((bytes, codec));
		Some(spares)
	}
}

impl Clone for Packed {
	fn clone(&self) -> Self {
		Self { data: OnceCell::from(self.shared()), pending: None, spares: Vec::new() }
	}
}

/// Encodes `lines` for live scrollback storage on the current thread, keeping
/// LZ4 compression when it shrinks the page meaningfully.
fn pack_live(lines: &[Line]) -> (Arc<[u8]>, Codec) {
	let _span = tracing::trace_span!("scrollback_pack", lines = lines.len()).entered();
	#[cfg(native)]
	{
		SCRATCH.with_borrow_mut(|s| {
			s.raw.0.clear();
			let used_live = pack::encode_live(&mut s.raw, lines);
			let base = if used_live { Codec::Live } else { Codec::Wire };
			let raw = &s.raw.0;
			if pack::looks_compressible(raw)
				&& let Some(lz4) = pack::compress_fast_lz4_into(
					raw,
					&mut s.lz4_out,
					&mut s.fast_table,
					&mut s.lz4_large,
				)
				&& lz4.len() <= raw.len() * 7 / 8
			{
				return (Arc::from(lz4), base.as_lz4());
			}
			(Arc::from(raw.as_slice()), base)
		})
	}
	#[cfg(wasm)]
	{
		let mut w = Writer::default();
		let used_live = pack::encode_live(&mut w, lines);
		let base = if used_live { Codec::Live } else { Codec::Wire };
		let lz4 = base.as_lz4().compress(&w.0);
		if lz4.len() <= w.0.len() * 7 / 8 {
			(Arc::from(lz4), base.as_lz4())
		} else {
			(Arc::from(w.0.into_boxed_slice()), base)
		}
	}
}

/// Compresses uncompressed `raw` bytes with LZ4 whenever that makes them
/// strictly smaller (used by bounded overflow stores).
fn compress_to_smallest(raw: &[u8], base: Codec) -> (Arc<[u8]>, Codec) {
	#[cfg(native)]
	{
		SCRATCH.with_borrow_mut(|s| {
			if let Some(lz4) =
				pack::compress_live_lz4_into(raw, &mut s.lz4_out, &mut s.lz4_small, &mut s.lz4_large)
				&& lz4.len() < raw.len()
			{
				return (Arc::from(lz4), base.as_lz4());
			}
			(Arc::from(raw), base)
		})
	}
	#[cfg(wasm)]
	{
		let lz4 = base.as_lz4().compress(raw);
		if lz4.len() < raw.len() {
			(Arc::from(lz4), base.as_lz4())
		} else {
			(Arc::from(raw), base)
		}
	}
}

/// Transcodes live, wire, or deflated page bytes directly into deflated
/// snapshot wire bytes without materializing `Line`/`Vec<Cell>`, optionally
/// stripping stale OSC 8 hyperlink ids.
fn deflate_live(bytes: &[u8], codec: Codec, strip_links: bool) -> Box<[u8]> {
	#[cfg(native)]
	{
		SCRATCH.with_borrow_mut(|s| {
			let decoded_deflate;
			let raw: &[u8] = if codec.is_lz4() {
				pack::decompress_live_lz4_into(bytes, &mut s.decode).expect("live pages decompress");
				&s.decode
			} else if codec == Codec::Deflate {
				decoded_deflate = codec.decompress(bytes).expect("deflated pages decompress");
				&decoded_deflate
			} else {
				bytes
			};
			if !strip_links && codec.is_wire() {
				return Codec::Deflate.compress(raw);
			}
			s.wire.clear();
			pack::live_to_wire_ex(raw, &mut s.wire, strip_links).expect("live pages transcode");
			Codec::Deflate.compress(&s.wire)
		})
	}
	#[cfg(wasm)]
	{
		let decoded;
		let raw = if codec.is_lz4() || codec == Codec::Deflate {
			decoded = codec.decompress(bytes).expect("live pages decompress");
			decoded.as_slice()
		} else {
			bytes
		};
		if !strip_links && codec.is_wire() {
			return Codec::Deflate.compress(raw);
		}
		let mut wire = Vec::new();
		pack::live_to_wire_ex(raw, &mut wire, strip_links).expect("live pages transcode");
		Codec::Deflate.compress(&wire)
	}
}

/// The packer threads and the pages handed to them: how many wait, and how
/// many are unfinished, including pages already evicted.
#[cfg(native)]
struct Packer {
	/// Jobs not started yet, at most [`BACKLOG`].
	waiting:  AtomicUsize,
	/// Jobs not finished yet.
	progress: Arc<Progress>,
	/// Pending job queue and sleeper count; `None` when the OS started no
	/// packer thread.
	queue:    Option<Arc<Queue>>,
}

#[cfg(native)]
#[derive(Default)]
struct Queue {
	inner:    Mutex<QueueState>,
	has_work: Condvar,
}

#[cfg(native)]
#[derive(Default)]
struct QueueState {
	jobs:     VecDeque<Job>,
	sleepers: usize,
}

/// A page handed to a packer thread.
#[cfg(native)]
struct Job {
	/// Shared slot holding the lines and receiving the packed answer.
	slot:       Arc<Slot>,
	completion: Completion,
}

#[cfg(native)]
impl Job {
	/// Packs the page and answers, unless a reader packed it in place first.
	fn run(self) {
		// Bound in this order so unwinding drops job-owned data before
		// publishing completion too.
		let Self { completion, slot } = self;
		PACKER.waiting.fetch_sub(1, Ordering::Relaxed);
		let Some(lines) = slot.take_queued() else {
			drop(completion);
			return;
		};
		struct Guard<'a>(&'a Slot, bool);
		impl Drop for Guard<'_> {
			fn drop(&mut self) {
				if !self.1 {
					self.0.disconnect();
				}
			}
		}
		let mut guard = Guard(&slot, false);
		let (bytes, codec) = pack_live(&lines);
		let mut spares = Vec::with_capacity(lines.len());
		for line in lines {
			spares.push(line.into_buffer());
		}
		slot.finish(bytes, codec, spares);
		guard.1 = true;
		drop(guard);
		drop(slot);
		drop(completion);
	}
}

#[cfg(native)]
#[derive(Default)]
struct Progress {
	outstanding: AtomicUsize,
	waiters:     AtomicUsize,
	lock:        Mutex<()>,
	settled:     Condvar,
}

#[cfg(native)]
impl Progress {
	fn begin(self: &Arc<Self>) -> Completion {
		self.outstanding.fetch_add(1, Ordering::Relaxed);
		Completion(Arc::clone(self))
	}

	#[cfg(any(test, feature = "bench"))]
	fn settle(&self) {
		if self.outstanding.load(Ordering::Acquire) == 0 {
			return;
		}
		self.waiters.fetch_add(1, Ordering::SeqCst);
		let mut guard = self.lock.lock();
		while self.outstanding.load(Ordering::SeqCst) != 0 {
			self.settled.wait(&mut guard);
		}
		drop(guard);
		self.waiters.fetch_sub(1, Ordering::Relaxed);
	}
}

#[cfg(native)]
struct Completion(Arc<Progress>);

#[cfg(native)]
impl Drop for Completion {
	fn drop(&mut self) {
		if self.0.outstanding.fetch_sub(1, Ordering::SeqCst) == 1
			&& self.0.waiters.load(Ordering::SeqCst) != 0
		{
			let _guard = self.0.lock.lock();
			self.0.settled.notify_all();
		}
	}
}

#[cfg(native)]
static PACKER: LazyLock<Packer> = LazyLock::new(|| {
	let queue = Arc::new(Queue::default());
	let mut started = 0;
	for i in 0..PACKERS {
		let queue = Arc::clone(&queue);
		let thread = Builder::new(format!("term-packer-{i}"), Qos::User).spawn(move || {
			loop {
				let job = {
					let mut state = queue.inner.lock();
					loop {
						if let Some(job) = state.jobs.pop_front() {
							break job;
						}
						state.sleepers += 1;
						queue.has_work.wait(&mut state);
						state.sleepers -= 1;
					}
				};
				// A panic is a bug in packing; log it and keep the thread.
				if let Err(payload) = panic::catch_unwind(AssertUnwindSafe(|| job.run())) {
					let message = payload
						.downcast_ref::<&str>()
						.copied()
						.or_else(|| payload.downcast_ref::<String>().map(String::as_str))
						.unwrap_or("non-string payload");
					tracing::error!(message, "scrollback packer panicked");
				}
			}
		});
		match thread {
			Ok(_) => started += 1,
			Err(error) => tracing::warn!(%error, "the OS refused a scrollback packer thread"),
		}
	}
	Packer {
		waiting:  AtomicUsize::new(0),
		progress: Arc::new(Progress::default()),
		queue:    (started > 0).then_some(queue),
	}
});

#[cfg(native)]
struct Scratch {
	/// Encoded [`Codec::Live`] bytes before copying into `Arc<[u8]>`.
	raw:        Writer,
	/// Reusable LZ4 output buffer (4-byte LE size prefix + block).
	lz4_out:    Vec<u8>,
	/// Reusable 8 KiB L1-resident hash table for fast live LZ4 compression.
	fast_table: Box<[u16; 4096]>,
	/// Reusable 8 KiB LZ4 hash table for full-effort overflow compression.
	lz4_small:  lz4_flex::block::CompressTable,
	/// Lazily allocated 16 KiB LZ4 hash table for pages at or over 64 KiB.
	lz4_large:  Option<lz4_flex::block::CompressTable>,
	/// Transcoded wire bytes during snapshot saves.
	wire:       Vec<u8>,
	/// Decompressed [`Codec::Live`] bytes during snapshot saves.
	decode:     Vec<u8>,
}

#[cfg(native)]
impl Default for Scratch {
	fn default() -> Self {
		Self {
			raw:        Writer::default(),
			lz4_out:    Vec::new(),
			fast_table: Box::new([0; 4096]),
			lz4_small:  lz4_flex::block::CompressTable::small(),
			lz4_large:  None,
			wire:       Vec::new(),
			decode:     Vec::new(),
		}
	}
}

#[cfg(native)]
thread_local! {
	/// Per-thread packing and snapshot-transcoding scratch buffers, reused page to page.
	static SCRATCH: RefCell<Scratch> = RefCell::default();
}

/// Waits for all pages handed to the packers; benchmarks run in isolation.
#[cfg(any(test, feature = "bench"))]
pub(super) fn settle() {
	#[cfg(native)]
	PACKER.progress.settle();
}

/// Hands `lines` to the packer threads; gives them back when [`BACKLOG`]
/// pages wait for them already, when the OS started none, or while the
/// clock is pinned (a headless run packs every page in place, so what the
/// scrollback holds and takes at a shot never depends on the packers' pace).
#[cfg(native)]
fn send(lines: Vec<Line>) -> Result<Arc<Slot>, Vec<Line>> {
	if stencil_time::clock::pinned().is_some() {
		return Err(lines);
	}
	let packer = &*PACKER;
	let Some(queue) = &packer.queue else {
		return Err(lines);
	};
	if packer.waiting.fetch_add(1, Ordering::Relaxed) >= BACKLOG {
		packer.waiting.fetch_sub(1, Ordering::Relaxed);
		return Err(lines);
	}
	let slot = Slot::queued(lines);
	let job = Job { slot: Arc::clone(&slot), completion: packer.progress.begin() };
	let wake = {
		let mut state = queue.inner.lock();
		state.jobs.push_back(job);
		state.sleepers > 0
	};
	if wake {
		queue.has_work.notify_one();
	}
	Ok(slot)
}

/// Hands a batch of pages to the packer thread under one queue lock and at
/// most one condvar wakeup; pages that exceed [`BACKLOG`] pack in place after
/// admitted jobs are published so the worker runs concurrently with fallback
/// packing.
#[cfg(native)]
fn send_batch(pages: Vec<Vec<Line>>) -> Vec<Packed> {
	if pages.len() <= 1 || stencil_time::clock::pinned().is_some() {
		return pages.into_iter().map(Packed::lines).collect();
	}
	let packer = &*PACKER;
	let Some(queue) = &packer.queue else {
		return pages.into_iter().map(Packed::here).collect();
	};
	let mut out: Vec<Option<Packed>> = Vec::with_capacity(pages.len());
	let mut queued_jobs = Vec::with_capacity(pages.len());
	let mut overflow = Vec::new();
	for (idx, lines) in pages.into_iter().enumerate() {
		if packer.waiting.fetch_add(1, Ordering::Relaxed) >= BACKLOG {
			packer.waiting.fetch_sub(1, Ordering::Relaxed);
			out.push(None);
			overflow.push((idx, lines));
		} else {
			let slot = Slot::queued(lines);
			queued_jobs
				.push(Job { slot: Arc::clone(&slot), completion: packer.progress.begin() });
			out.push(Some(Packed {
				data:    OnceCell::new(),
				pending: Some(slot),
				spares:  Vec::new(),
			}));
		}
	}
	if !queued_jobs.is_empty() {
		let wake = {
			let mut state = queue.inner.lock();
			state.jobs.extend(queued_jobs);
			state.sleepers > 0
		};
		if wake {
			queue.has_work.notify_one();
		}
	}
	for (idx, lines) in overflow {
		out[idx] = Some(Packed::here(lines));
	}
	out.into_iter()
		.map(|packed| packed.expect("every batch page was populated"))
		.collect()
}

/// No threads: the page packs in place.
#[cfg(wasm)]
const fn send(lines: Vec<Line>) -> Result<Arc<Slot>, Vec<Line>> {
	Err(lines)
}

#[cfg(wasm)]
fn send_batch(pages: Vec<Vec<Line>>) -> Vec<Packed> {
	pages.into_iter().map(Packed::here).collect()
}

#[cfg(all(test, native))]
mod tests {
	use std::time::Duration;

	use super::*;
	use crate::cell::Color;

	/// A page whose job took its lines and answers through `slot`.
	fn taken() -> (Arc<Slot>, Packed) {
		let slot = Arc::new(Slot {
			done:  AtomicBool::new(false),
			state: Mutex::new(SlotState::Running),
			wake:  Condvar::new(),
		});
		let packed =
			Packed { data: OnceCell::new(), pending: Some(Arc::clone(&slot)), spares: Vec::new() };
		(slot, packed)
	}

	#[test]
	fn live_results_distinguish_pending_cached_and_disconnected() {
		let (slot, mut packed) = taken();
		assert!(packed.poll().is_none());
		let lines = vec![Line::blank(2, Color::Indexed(4))];
		let mut raw = Writer::default();
		pack::encode_live(&mut raw, &lines);
		let bytes = Arc::from(raw.0.as_slice());
		slot.finish(Arc::clone(&bytes), Codec::Live, Vec::new());
		assert_eq!(packed.bytes(), &*bytes);
		assert_eq!(packed.poll(), Some(Vec::new()));
		assert_eq!(packed.decode_lines().expect("valid"), lines);
		assert_eq!(pack::unpack_lines(&packed.deflated(false)).expect("valid"), lines);

		for read_bytes in [true, false] {
			let (slot, mut packed) = taken();
			slot.disconnect();
			let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
				if read_bytes {
					packed.bytes();
				} else {
					packed.poll();
				}
			}));
			let error = failed.expect_err("a dead job must not produce blank history");
			let message = error
				.downcast_ref::<String>()
				.map(String::as_str)
				.or_else(|| error.downcast_ref::<&str>().copied())
				.expect("panic message");
			assert!(message.contains("scrollback packer disconnected"), "{message}");
		}
	}

	#[test]
	fn a_page_needed_before_its_job_starts_packs_in_place() {
		let lines = vec![Line::blank(2, Color::Indexed(4))];
		let slot = Slot::queued(lines.clone());
		let mut packed =
			Packed { data: OnceCell::new(), pending: Some(Arc::clone(&slot)), spares: Vec::new() };
		assert!(packed.poll().is_none(), "the job has not answered");
		assert_eq!(packed.decode_lines().expect("valid"), lines);
		// The job finds its lines already taken.
		assert!(slot.take_queued().is_none());
		assert_eq!(packed.poll(), Some(Vec::new()));
	}

	#[test]
	fn pages_pack_on_the_packers() {
		let lines = vec![Line::blank(3, Color::Indexed(2)); 4];
		let mut packed = Packed::lines(lines.clone());
		assert_eq!(packed.decode_lines().expect("valid"), lines);
		assert!(packed.poll().is_some());
		settle();
	}

	#[test]
	fn completion_waits_for_unfinished_jobs() {
		let progress = Arc::new(Progress::default());
		let completion = progress.begin();
		let (started, running) = flume::unbounded();
		let (release, released) = flume::unbounded::<()>();
		let worker = Builder::new("packer-test-job", Qos::User)
			.spawn(move || {
				let completion = completion;
				started.send(()).expect("test waiting");
				released.recv().expect("released");
				drop(completion);
			})
			.expect("start the job");
		running.recv().expect("job started");
		let (settled, result) = flume::unbounded();
		let waiting = Arc::clone(&progress);
		let waiter = Builder::new("packer-test-settle", Qos::User)
			.spawn(move || {
				waiting.settle();
				settled.send(()).expect("test waiting");
			})
			.expect("start the waiter");
		let early = result.recv_timeout(Duration::from_millis(50));
		release.send(()).expect("job waiting");
		worker.join().expect("job");
		let finished = result.recv_timeout(Duration::from_secs(5));
		waiter.join().expect("waiter");
		assert!(early.is_err(), "settle returned with a job still running");
		assert!(finished.is_ok(), "settle did not observe completion");
		assert_eq!(progress.outstanding.load(Ordering::Acquire), 0);
		settle();
	}

	#[test]
	fn resolving_a_finished_job_releases_its_cell_buffers() {
		let (slot, mut packed) = taken();
		let lines = vec![Line::blank(80, Color::Indexed(4)); 4];
		let mut raw = Writer::default();
		pack::encode_live(&mut raw, &lines);
		let bytes = Arc::from(raw.0.as_slice());
		let spares: Vec<Buffer> = lines.clone().into_iter().map(Line::into_buffer).collect();
		slot.finish(Arc::clone(&bytes), Codec::Live, spares);
		// Resolving via `bytes()` (the path overflow `Store::push_page` takes
		// after an incomplete `poll()`) must consume `SlotState::Done` and
		// release the recycled cell buffers rather than retaining them inside
		// `Slot`.
		assert_eq!(packed.bytes(), &*bytes);
		assert!(matches!(*slot.state.lock(), SlotState::Taken));
		assert_eq!(packed.poll(), Some(Vec::new()));
		assert_eq!(packed.decode_lines().expect("valid"), lines);
	}

	#[test]
	fn send_batch_preserves_order_across_queued_and_overflow_pages() {
		let pages: Vec<Vec<Line>> = (0..BACKLOG + 4)
			.map(|i| vec![Line::blank(4, Color::Indexed((i % 200) as u8)); 2])
			.collect();
		let packed = Packed::batch(pages.clone());
		assert_eq!(packed.len(), pages.len());
		for (got, expected) in packed.iter().zip(&pages) {
			assert_eq!(got.decode_lines().expect("valid"), *expected);
		}
		settle();
	}
}
