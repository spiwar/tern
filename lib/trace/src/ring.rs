//! The recent log in memory, for viewers inside the process (the devtools
//! Console) and crash reports ([`crate::crash`]).
//!
//! A bounded ring of the last [`CAPACITY`] events the log file lets through.
//! [`init`](crate::init) installs its layer beside the log file's;
//! [`recent`] reads what arrived after a sequence number, so a viewer that
//! polls drains every record once, in order.

use std::{
	collections::VecDeque,
	fmt::Write as _,
	sync::atomic::{AtomicU64, Ordering},
	thread,
	time::{Duration, Instant},
};

use stencil_thread::{PriorityMutex, PriorityMutexGuard};
use tracing::{
	Event, Level, Subscriber,
	field::{Field, Visit},
};
use tracing_subscriber::{Layer, layer::Context};

/// Records the ring keeps; older ones fall off.
pub const CAPACITY: usize = 2048;

/// One logged event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
	/// Its place in the process's log: 1 for the first event, one more for
	/// each after it.
	pub seq:     u64,
	/// When it was logged.
	pub at:      jiff::Timestamp,
	/// Its level.
	pub level:   Level,
	/// Its target (`stencil_ui::paint`).
	pub target:  String,
	/// The message.
	pub message: String,
	/// The other fields, as `name` and the value's text, in order.
	pub fields:  Vec<(&'static str, String)>,
}

/// The ring itself.
struct Ring {
	/// The newest [`CAPACITY`] records, oldest first.
	records: VecDeque<Record>,
	/// The sequence number of the newest record (0 before any).
	last:    u64,
}

impl Ring {
	/// An empty ring.
	const fn new() -> Self {
		Self { records: VecDeque::new(), last: 0 }
	}

	/// Appends `record` under the next sequence number, dropping the oldest
	/// past `capacity`.
	fn push(&mut self, mut record: Record, capacity: usize) -> u64 {
		self.last += 1;
		record.seq = self.last;
		if self.records.len() == capacity {
			self.records.pop_front();
		}
		self.records.push_back(record);
		self.last
	}

	/// The records after sequence number `after`, oldest first.
	fn since(&self, after: u64) -> Vec<Record> {
		let start = self.records.partition_point(|r| r.seq <= after);
		self.records.range(start..).cloned().collect()
	}
}

/// The process's ring. Every thread that logs takes it, the UI thread and
/// background ones alike, so a waiter lends the holder its priority.
static RING: PriorityMutex<Ring> = PriorityMutex::new(Ring::new());

/// [`Ring::last`] without the lock: what [`last`] reads.
static LAST: AtomicU64 = AtomicU64::new(0);

/// The records logged after sequence number `after` that are still in the
/// ring, oldest first: `recent(0)` is all of it; passing the last returned
/// record's [`Record::seq`] next time gets only newer ones.
pub fn recent(after: u64) -> Vec<Record> {
	if last() <= after {
		return Vec::new();
	}
	RING.lock().since(after)
}

/// The sequence number of the newest record (0 before any): when it equals
/// what a viewer saw last, [`recent`] has nothing new.
pub fn last() -> u64 {
	LAST.load(Ordering::Acquire)
}

/// The newest records as log lines, oldest first, in at most `max` bytes
/// (a crash report's log); `None` when the ring stays locked for `wait` (a
/// panic of the thread holding it).
pub(crate) fn tail(max: usize, wait: Duration) -> Option<String> {
	let ring = lock_within(wait)?;
	Some(lines(&ring.records, max, &jiff::tz::TimeZone::system(), std::process::id()))
}

/// Locks the ring, giving up after `wait`. [`PriorityMutex`] has no timed
/// lock, so this asks again every millisecond.
fn lock_within(wait: Duration) -> Option<PriorityMutexGuard<'static, Ring>> {
	let start = Instant::now();
	loop {
		if let Some(ring) = RING.try_lock() {
			return Some(ring);
		}
		if start.elapsed() >= wait {
			return None;
		}
		thread::sleep(Duration::from_millis(1));
	}
}

/// The newest of `records` as log lines (local time in `zone`, `pid`, level,
/// target, message and fields, as the log file reads), oldest first, whole
/// lines in at most `max` bytes.
fn lines(records: &VecDeque<Record>, max: usize, zone: &jiff::tz::TimeZone, pid: u32) -> String {
	let mut kept = Vec::new();
	let mut size = 0;
	for record in records.iter().rev() {
		let offset = zone.to_offset(record.at);
		let mut line = format!(
			"{:.3} {pid} {:>5} {}: {}",
			record.at.display_with_offset(offset),
			record.level,
			record.target,
			record.message
		);
		for (name, value) in &record.fields {
			let _ = write!(line, " {name}={value}");
		}
		// A newline before each but the first.
		size += line.len() + usize::from(!kept.is_empty());
		if size > max {
			break;
		}
		kept.push(line);
	}
	kept.reverse();
	kept.join("\n")
}

/// The layer that fills the ring; [`init`](crate::init) adds it with the log
/// file's filter.
pub(crate) const fn layer() -> RingLayer {
	RingLayer
}

/// Puts every event it sees into the ring.
pub(crate) struct RingLayer;

/// Targets the ring leaves out: the developer harness drives the app from
/// outside (shots, `serve`, control endpoints), so its diagnostics are the
/// command line's, not the app's own log, and a shot of the Console never
/// shows them.
const LEFT_OUT: &[&str] = &["stencil_harness"];

impl<S: Subscriber> Layer<S> for RingLayer {
	fn on_event(&self, event: &Event<'_>, _cx: Context<'_, S>) {
		let meta = event.metadata();
		if LEFT_OUT
			.iter()
			.any(|target| meta.target().starts_with(target))
		{
			return;
		}
		let mut fields = Fields::default();
		event.record(&mut fields);
		let record = Record {
			seq:     0,
			at:      jiff::Timestamp::now(),
			level:   *meta.level(),
			target:  meta.target().to_owned(),
			message: fields.message,
			fields:  fields.rest,
		};
		let seq = RING.lock().push(record, CAPACITY);
		LAST.fetch_max(seq, Ordering::Release);
	}
}

/// An event's fields as text.
#[derive(Default)]
struct Fields {
	/// The `message` field.
	message: String,
	/// The others.
	rest:    Vec<(&'static str, String)>,
}

impl Visit for Fields {
	fn record_str(&mut self, field: &Field, value: &str) {
		if field.name() == "message" {
			value.clone_into(&mut self.message);
		} else {
			self.rest.push((field.name(), value.to_owned()));
		}
	}

	fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
		if field.name() == "message" {
			let _ = write!(self.message, "{value:?}");
		} else {
			self.rest.push((field.name(), format!("{value:?}")));
		}
	}
}

#[cfg(test)]
mod tests {
	use tracing_subscriber::layer::SubscriberExt;

	use super::*;

	/// A record with `message` (sequence numbers are the ring's to give).
	fn record(message: &str) -> Record {
		Record {
			seq:     0,
			at:      jiff::Timestamp::UNIX_EPOCH,
			level:   Level::INFO,
			target:  "test".to_owned(),
			message: message.to_owned(),
			fields:  Vec::new(),
		}
	}

	/// The messages of `records`.
	fn messages(records: &[Record]) -> Vec<&str> {
		records.iter().map(|r| r.message.as_str()).collect()
	}

	#[test]
	fn draining_after_the_last_seen_record_returns_each_once_in_order() {
		let mut ring = Ring::new();
		for m in ["a", "b", "c"] {
			ring.push(record(m), 8);
		}
		let first = ring.since(0);
		assert_eq!(messages(&first), ["a", "b", "c"]);
		let seen = first.last().map_or_default(|r| r.seq);
		assert!(ring.since(seen).is_empty(), "nothing new, nothing again");
		ring.push(record("d"), 8);
		ring.push(record("e"), 8);
		let next = ring.since(seen);
		assert_eq!(messages(&next), ["d", "e"]);
		assert!(next.array_windows().all(|[a, b]| a.seq + 1 == b.seq));
	}

	#[test]
	fn the_ring_keeps_the_newest_records_and_a_slow_reader_skips_the_lost_ones() {
		let mut ring = Ring::new();
		for i in 0..10 {
			ring.push(record(&i.to_string()), 4);
		}
		assert_eq!(messages(&ring.since(0)), ["6", "7", "8", "9"]);
		assert_eq!(messages(&ring.since(2)), ["6", "7", "8", "9"], "fell-off records are gone");
		assert_eq!(messages(&ring.since(8)), ["8", "9"]);
	}

	#[test]
	fn the_layer_records_level_target_message_and_fields() {
		let subscriber = tracing_subscriber::registry().with(layer());
		let before = last();
		tracing::subscriber::with_default(subscriber, || {
			tracing::warn!(target: "ring_test", path = "a.css", count = 3, "sheet {} failed", "x");
		});
		let mine: Vec<_> = recent(before)
			.into_iter()
			.filter(|r| r.target == "ring_test")
			.collect();
		assert_eq!(mine.len(), 1);
		let r = &mine[0];
		assert_eq!(r.level, Level::WARN);
		assert_eq!(r.message, "sheet x failed");
		assert_eq!(r.fields, [("path", "a.css".to_owned()), ("count", "3".to_owned())]);
		assert!(r.seq > before);
	}

	#[test]
	fn the_tail_gives_up_on_a_ring_its_own_thread_holds() {
		let held = RING.lock();
		assert_eq!(tail(1024, Duration::from_millis(5)), None);
		drop(held);
		assert!(tail(1024, Duration::from_secs(60)).is_some());
	}

	#[test]
	fn the_harness_log_stays_out_of_the_ring() {
		let subscriber = tracing_subscriber::registry().with(layer());
		let before = last();
		tracing::subscriber::with_default(subscriber, || {
			tracing::warn!(target: "stencil_harness::session::frames", "harness_ring_probe");
			tracing::warn!(target: "ring_test_kept", "harness_ring_probe");
		});
		let mine: Vec<_> = recent(before)
			.into_iter()
			.filter(|r| r.message == "harness_ring_probe")
			.map(|r| r.target)
			.collect();
		assert_eq!(mine, ["ring_test_kept"]);
	}

	#[test]
	fn the_tail_keeps_the_newest_whole_lines_within_its_size() {
		let mut ring = Ring::new();
		for i in 0..100 {
			let mut r = record(&format!("m{i:02}"));
			r.fields.push(("n", i.to_string()));
			ring.push(r, 128);
		}
		let utc = jiff::tz::TimeZone::UTC;
		let all = lines(&ring.records, usize::MAX, &utc, 9);
		let first = all.lines().next().unwrap();
		assert_eq!(first, "1970-01-01T00:00:00.000+00:00 9  INFO test: m00 n=0");
		let max = all.lines().last().unwrap().len() * 3 + 2;
		let tail = lines(&ring.records, max, &utc, 9);
		assert!(tail.len() <= max);
		let messages: Vec<_> = tail
			.lines()
			.map(|l| l.split_whitespace().nth(4).unwrap())
			.collect();
		assert_eq!(messages, ["m97", "m98", "m99"]);
	}
}
