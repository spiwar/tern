//! Dates the turns an Antigravity chat replayed, which come without times or
//! token counts, from agy's own records of them.

use super::{Item, Transcript};
use crate::{
	agy::history::{Kind, Record},
	model::{Block, Entry, Tokens, Turn, TurnStatus},
};

impl Transcript {
	/// Gives the replayed prompts and turns of the open session the times and
	/// tokens in `records`, its steps in order. What was sent since stays as
	/// it is, and so does a turn that none of the records is of.
	///
	/// A prompt's replay doesn't say which step it was: it is the last one
	/// before the turn that answers it, whose replies and calls do.
	pub fn date_replay(&mut self, records: &[Record]) {
		// The records after the turns dated so far.
		let mut rest = records;
		let mut asked = None;
		for index in self.session_start..self.items.len() {
			let Item { entry, rev, .. } = &mut self.items[index];
			match entry {
				Entry::User(user) if user.at > 0 => break,
				Entry::User(_) => asked = Some(index),
				Entry::Turn(turn) if replayed(turn) => {
					let Some(at) = rest.iter().position(|record| made(turn, record)) else {
						asked = None;
						continue;
					};
					let end = rest[at..]
						.iter()
						.position(|record| record.kind == Kind::Prompt)
						.map_or(rest.len(), |next| at + next);
					let prompt = last_prompt(&rest[..at]);
					date(turn, &rest[prompt.unwrap_or(0)..end]);
					*rev += 1;
					if let (Some(user), Some(prompt)) = (asked.take(), prompt) {
						self.date_prompt(user, rest[prompt].created);
					}
					rest = &rest[end..];
				},
				_ => {},
			}
		}
		// A last prompt that no replayed turn answers.
		if let Some(user) = asked {
			let answer = rest
				.iter()
				.position(|record| record.kind == Kind::Reply)
				.unwrap_or(rest.len());
			if let Some(prompt) = last_prompt(&rest[..answer]) {
				self.date_prompt(user, rest[prompt].created);
			}
		}
	}

	fn date_prompt(&mut self, index: usize, at: u64) {
		let item = &mut self.items[index];
		if let Entry::User(user) = &mut item.entry {
			user.at = at;
			item.rev += 1;
		}
	}
}

fn last_prompt(records: &[Record]) -> Option<usize> {
	records
		.iter()
		.rposition(|record| record.kind == Kind::Prompt)
}

/// Whether `turn` came without its times, as a replay's do.
fn replayed(turn: &Turn) -> bool {
	turn.status == TurnStatus::Done && turn.took == Some(0) && turn.usage.is_none()
}

/// Whether `record` is of a reply or call in `turn`.
fn made(turn: &Turn, record: &Record) -> bool {
	let said = |id: &Option<String>| {
		id.as_deref()
			.and_then(|id| id.strip_prefix("step-")?.parse().ok())
			== Some(record.index)
	};
	// A thought keeps its id only on the turn, while it is the last block.
	said(&turn.message)
		|| turn.blocks.iter().any(|block| match block {
			Block::Text(_, id) => said(id),
			Block::Tool(tool) => tool.id == record.call,
			_ => false,
		})
}

/// Gives `turn` the time and tokens of `steps`: its prompt, then all that
/// followed until the next one.
fn date(turn: &mut Turn, steps: &[Record]) {
	let Some(started) = steps.first().map(|step| step.created) else {
		return;
	};
	let ended = steps.iter().map(|step| step.ended).max();
	turn.started = started;
	turn.took = ended.map(|ended| ended.saturating_sub(started));
	turn.first = steps.iter().find_map(|step| step.first);
	let usage: Tokens = steps.iter().map(|step| step.usage).sum();
	turn.usage = (usage.total > 0).then_some(usage);
}
