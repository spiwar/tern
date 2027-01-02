//! Antigravity's replays, dated from its own records.

use super::*;
use crate::{
	agy::history::{Kind, Record},
	model::Tokens,
};

/// The step `index`, which took from `created` to `ended`; a reply read 10
/// tokens and wrote 1.
fn record(index: u64, kind: Kind, created: u64, ended: u64) -> Record {
	let usage = if kind == Kind::Reply {
		Tokens { total: 11, input: 10, output: 1, ..Tokens::default() }
	} else {
		Tokens::default()
	};
	Record { index, kind, call: String::new(), created, first: None, ended, usage }
}

fn asked(text: &str) -> Value {
	json!({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": text}})
}

fn replied(step: u64, text: &str) -> Value {
	json!({"sessionUpdate": "agent_message_chunk", "messageId": format!("step-{step}"),
		"content": {"type": "text", "text": text}})
}

fn replay(updates: impl IntoIterator<Item = Value>) -> Transcript {
	let mut t = Transcript::new();
	for update in updates {
		apply(&mut t, update, 90_000);
	}
	t
}

/// When each prompt was sent, and when each turn started, how long it took
/// and its tokens.
fn times(t: &Transcript) -> Vec<(u64, Option<u64>, Option<u64>)> {
	t.items()
		.iter()
		.filter_map(|item| match &item.entry {
			Entry::User(user) => Some((user.at, None, None)),
			Entry::Turn(turn) => Some((turn.started, turn.took, turn.usage.map(|u| u.total))),
			_ => None,
		})
		.collect()
}

#[test]
fn a_replayed_chat_shows_the_times_and_tokens_of_its_steps() {
	let mut t = replay([
		asked("first"),
		replied(1, "Looking."),
		replied(3, "Done."),
		// Stopped while it called a tool: nothing but the call came back.
		asked("second"),
		json!({"sessionUpdate": "tool_call", "toolCallId": "call", "title": "ls",
			"kind": "execute", "status": "failed"}),
		// The prompt before this one was stopped before an answer: agy replays
		// both as one.
		asked("third"),
		asked("fourth"),
		replied(9, "Here."),
		asked("fifth"),
	]);
	let footers = |t: &Transcript| {
		with_role_in(&render(t), "omp.turn.usage")
			.iter()
			.filter(|footer| !footer.child_nodes().is_empty())
			.count()
	};
	let sent = |t: &Transcript| with_role_in(&render(t), "omp.user.time").len();
	assert_eq!((footers(&t), sent(&t)), (0, 0));
	t.date_replay(&[
		record(0, Kind::Prompt, 1_000, 1_000),
		record(1, Kind::Reply, 1_100, 2_000),
		record(2, Kind::Other, 2_000, 2_000),
		record(3, Kind::Reply, 2_500, 4_000),
		record(4, Kind::Prompt, 10_000, 10_000),
		record(5, Kind::Reply, 10_100, 11_000),
		Record { call: "call".to_owned(), ..record(6, Kind::Other, 11_000, 11_500) },
		record(7, Kind::Prompt, 20_000, 20_000),
		record(8, Kind::Prompt, 30_000, 30_000),
		record(9, Kind::Reply, 30_100, 33_000),
		record(10, Kind::Prompt, 40_000, 40_000),
	]);
	assert_eq!(times(&t), [
		(1_000, None, None),
		(1_000, Some(3_000), Some(22)),
		(10_000, None, None),
		(10_000, Some(1_500), Some(11)),
		(30_000, None, None),
		(30_000, Some(3_000), Some(11)),
		(40_000, None, None),
	]);
	assert_eq!((footers(&t), sent(&t)), (3, 4));
}

/// agy's load can leave out the end of a chat, and its records can arrive
/// after the next prompt went out.
#[test]
fn records_never_date_a_message_they_are_not_of() {
	let records = [
		record(0, Kind::Prompt, 1_000, 1_000),
		record(1, Kind::Reply, 1_100, 2_000),
		record(2, Kind::Prompt, 10_000, 10_000),
		record(3, Kind::Reply, 10_100, 11_000),
		record(4, Kind::Prompt, 20_000, 20_000),
		record(5, Kind::Reply, 20_100, 21_000),
	];
	let first = [(1_000, None, None), (1_000, Some(1_000), Some(11))];
	let mut t = replay([asked("first"), replied(1, "One."), asked("second")]);
	t.date_replay(&records);
	assert_eq!(times(&t), [first[0], first[1], (10_000, None, None)]);

	let mut t = replay([asked("first"), replied(1, "One.")]);
	t.submit("new", 0, 95_000);
	apply(&mut t, replied(3, "Two."), 96_000);
	t.date_replay(&records);
	assert_eq!(times(&t), [first[0], first[1], (95_000, None, None), (95_000, None, None)]);

	// A reply without an id of agy's.
	let mut t = replay([asked("first"), said("One.")]);
	t.date_replay(&records);
	assert_eq!(times(&t)[1], (90_000, Some(0), None));
}
