//! When each step of an Antigravity conversation happened and what it used.
//!
//! `session/load` replays a conversation without times or token counts, but
//! names its replies by step (`step-<n>`) and its calls by id. agy's own store
//! has the rest under the same steps, in a fork's as in the original's.

use std::{io, path::Path, time::Duration};

use flume::Receiver;
use prost::Message;
use rusqlite::{Connection, OpenFlags};
use stencil_thread::{Builder, Qos, Wake};

use super::{directory, uuid};
use crate::model::Tokens;

/// `steps.step_type` of a prompt the user sent.
const USER_INPUT: i64 = 14;
/// `steps.step_type` of a model reply.
const PLANNER_RESPONSE: i64 = 15;

/// What a step is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
	/// A prompt the user sent, steers included.
	Prompt,
	/// What the model said, thought and called in one go.
	Reply,
	/// A tool's run, or a message from the system.
	Other,
}

/// One step of a conversation. Times are wall-clock ms.
#[derive(Clone, Debug)]
pub struct Record {
	/// The `n` of its `step-<n>` message id.
	pub index:   u64,
	/// What it is.
	pub kind:    Kind,
	/// The id of the tool call it ran, empty for other steps.
	pub call:    String,
	/// When it was made: for a prompt, when it was sent.
	pub created: u64,
	/// When the model first sent anything for it.
	pub first:   Option<u64>,
	/// When the model was done with it. A tool may run on after that: agy
	/// doesn't tell when one that it lost track of ended.
	pub ended:   u64,
	/// What it used.
	pub usage:   Tokens,
}

/// `steps.metadata`, as far as Tern reads it.
#[derive(Clone, PartialEq, Message)]
struct Metadata {
	#[prost(message, optional, tag = "1")]
	created_at:             Option<Timestamp>,
	#[prost(message, optional, tag = "4")]
	tool_call:              Option<ToolCall>,
	#[prost(message, optional, tag = "6")]
	viewable_at:            Option<Timestamp>,
	#[prost(message, optional, tag = "7")]
	finished_generating_at: Option<Timestamp>,
	#[prost(message, optional, tag = "9")]
	model_usage:            Option<Usage>,
}

#[derive(Clone, PartialEq, Message)]
struct Timestamp {
	#[prost(int64, tag = "1")]
	seconds: i64,
	#[prost(int32, tag = "2")]
	nanos:   i32,
}

impl Timestamp {
	fn millis(&self) -> Option<u64> {
		let seconds = u64::try_from(self.seconds).ok()?;
		let nanos = u64::try_from(self.nanos).ok()?;
		seconds.checked_mul(1000)?.checked_add(nanos / 1_000_000)
	}
}

#[derive(Clone, PartialEq, Message)]
struct ToolCall {
	#[prost(string, tag = "1")]
	id: String,
}

#[derive(Clone, PartialEq, Message)]
struct Usage {
	#[prost(uint64, tag = "2")]
	input:       u64,
	#[prost(uint64, tag = "3")]
	output:      u64,
	#[prost(uint64, tag = "4")]
	cache_write: u64,
	#[prost(uint64, tag = "5")]
	cache_read:  u64,
}

/// Reads the steps of conversation `session` on a thread of its own, then
/// wakes the chat. Nothing arrives when agy's store can't be read: the chat
/// stays without times.
pub fn read(home: &Path, session: &str, wake: Wake) -> Option<Receiver<Vec<Record>>> {
	if !uuid(session) {
		return None;
	}
	let (home, session) = (home.to_owned(), session.to_owned());
	let (tx, records) = flume::bounded(1);
	Builder::new("acp-agy-past", Qos::User)
		.spawn(move || match steps(&home, &session) {
			Ok(steps) => {
				let _ = tx.send(steps);
				wake.wake();
			},
			Err(error) => tracing::debug!(%error, "no times for the Antigravity chat"),
		})
		.ok()?;
	Some(records)
}

/// The steps of conversation `session`, in order; those that say no time are
/// left out.
fn steps(home: &Path, session: &str) -> io::Result<Vec<Record>> {
	let db = directory(home.to_owned(), &[".gemini", "antigravity-cli", "conversations"])?
		.join(format!("{session}.db"));
	if !db.symlink_metadata()?.is_file() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	query(&db).map_err(io::Error::other)
}

fn query(db: &Path) -> rusqlite::Result<Vec<Record>> {
	let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
	conn.busy_timeout(Duration::from_secs(1))?;
	let mut stmt =
		conn.prepare("SELECT idx, step_type, COALESCE(metadata, X'') FROM steps ORDER BY idx")?;
	let mut rows = stmt.query([])?;
	let mut records = Vec::new();
	// The steps after a prompt without a time would count as the turn before.
	let mut undated = false;
	while let Some(row) = rows.next()? {
		let Ok(index) = u64::try_from(row.get::<_, i64>(0)?) else {
			continue;
		};
		let kind = match row.get(1)? {
			USER_INPUT => Kind::Prompt,
			PLANNER_RESPONSE => Kind::Reply,
			_ => Kind::Other,
		};
		let step = record(index, kind, row.get_ref(2)?.as_blob()?);
		if kind == Kind::Prompt {
			undated = step.is_none();
		}
		if !undated {
			records.extend(step);
		}
	}
	Ok(records)
}

fn record(index: u64, kind: Kind, metadata: &[u8]) -> Option<Record> {
	let step = Metadata::decode(metadata).ok()?;
	let created = step.created_at?.millis()?;
	let first = step.viewable_at.and_then(|at| at.millis());
	let usage = step.model_usage.unwrap_or_default();
	Some(Record {
		index,
		kind,
		call: step.tool_call.map_or_default(|call| call.id),
		created,
		first,
		ended: step
			.finished_generating_at
			.and_then(|at| at.millis())
			.or(first)
			.unwrap_or(created),
		usage: Tokens {
			total:       usage.input + usage.output + usage.cache_read + usage.cache_write,
			input:       usage.input,
			output:      usage.output,
			cache_read:  usage.cache_read,
			cache_write: usage.cache_write,
		},
	})
}

#[cfg(test)]
pub mod tests {
	use super::*;

	/// The conversation [`store`] writes.
	pub const SESSION: &str = "00000000-0000-0000-0000-000000000001";

	/// Writes to `home` one turn as agy 1.6.7 stored it: a prompt, a reply
	/// calling a tool, the call and the last reply. The fields that Tern
	/// doesn't read are cut off the end.
	pub fn store(home: &Path) {
		let dir = home.join(".gemini/antigravity-cli/conversations");
		std::fs::create_dir_all(&dir).expect("agy's folder");
		Connection::open(dir.join(format!("{SESSION}.db")))
			.expect("a database")
			.execute_batch(
				"CREATE TABLE steps (idx integer, step_type integer NOT NULL DEFAULT 0, metadata blob,
					PRIMARY KEY (idx));
				INSERT INTO steps VALUES
				(2, 14, x'0A0C08E5CBDFD90610F0B1D7AE011804'),
				(3, 15, x'0A0C08E5CBDFD90610DD88F6B6011802320C08E7CBDFD90610C5BB8FB8013A0C08E7CBDFD90610D4C2C7B801420C08E7CBDFD90610D4C2C7B8014A1108BB0B109003185D28BC0530184821503C'),
				(4, 132, x'0A0C08E7CBDFD90610BB99B6B801180222330A2463373138303966312D616535382D346161372D383236622D623838663832376666653830120B72756E5F636F6D6D616E64'),
				(5, 15, x'0A0C08E7CBDFD9061085FCA5BD011802320C08E9CBDFD90610D58FBBD2013A0C08E9CBDFD9061081CADFD201420C08E9CBDFD9061081CADFD2014A1108BB0B109003185D28BC0530184821503C'),
				(6, 14, NULL), (7, 15, x'FF');",
			)
			.expect("the steps");
	}

	#[test]
	fn reads_what_agy_stored_of_each_step() {
		let home = tempfile::tempdir().expect("home");
		assert!(steps(home.path(), SESSION).is_err(), "no store yet");
		store(home.path());
		let steps = steps(home.path(), SESSION).expect("the steps");
		let usage = Tokens {
			total:       1193,
			input:       400,
			output:      93,
			cache_read:  700,
			cache_write: 0,
		};
		let read: Vec<_> = steps
			.iter()
			.map(|s| (s.index, s.kind, &*s.call, s.created, s.first, s.ended, s.usage))
			.collect();
		assert_eq!(read, [
			(2, Kind::Prompt, "", 1_798_825_445_366, None, 1_798_825_445_366, Tokens::default()),
			(3, Kind::Reply, "", 1_798_825_445_383, Some(1_798_825_447_386), 1_798_825_447_387, usage),
			(
				4,
				Kind::Other,
				"c71809f1-ae58-4aa7-826b-b88f827ffe80",
				1_798_825_447_386,
				None,
				1_798_825_447_386,
				Tokens::default()
			),
			(5, Kind::Reply, "", 1_798_825_447_396, Some(1_798_825_449_441), 1_798_825_449_441, usage),
		]);
	}

	#[test]
	fn a_reply_to_a_prompt_without_a_time_counts_for_no_other_turn() {
		let home = tempfile::tempdir().expect("home");
		store(home.path());
		let db = home
			.path()
			.join(".gemini/antigravity-cli/conversations")
			.join(format!("{SESSION}.db"));
		Connection::open(db)
			.expect("the store")
			.execute_batch(
				"INSERT INTO steps SELECT 8, step_type, metadata FROM steps WHERE idx = 5;
				INSERT INTO steps SELECT 9, step_type, metadata FROM steps WHERE idx = 2;
				INSERT INTO steps SELECT 10, step_type, metadata FROM steps WHERE idx = 5;",
			)
			.expect("two more turns");
		let steps = steps(home.path(), SESSION).expect("the steps");
		let read: Vec<_> = steps.iter().map(|s| s.index).collect();
		assert_eq!(read, [2, 3, 4, 5, 9, 10], "8 answers 6, which has no time");
	}
}
