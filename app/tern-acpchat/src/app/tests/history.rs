//! The times and tokens of a reopened Antigravity chat.

use super::*;
use crate::agy::history::tests::{SESSION, store};

/// A chat that reopened [`SESSION`], replayed as agy 1.6.7 does.
fn reopened(home: &Path) -> Chat {
	let mut chat =
		Chat::with(json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}));
	chat.app.home = Some(home.to_owned());
	chat.app.reopen(acp::SessionId::new(SESSION));
	let text = |kind: &str, text: &str| json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}});
	chat.update_in(SESSION, text("user_message_chunk", "look"));
	for (id, said) in [("step-3", "Running it."), ("step-5", "Done.")] {
		let mut reply = text("agent_message_chunk", said);
		reply["messageId"] = json!(id);
		chat.update_in(SESSION, reply);
	}
	chat.reply(|p| matches!(p, Pending::Load(_)), Ok(json!({})));
	chat
}

impl Chat {
	/// Takes events until agy's store was read.
	fn read_past(&mut self) {
		let deadline = Instant::now() + Duration::from_secs(20);
		while self.app.session.past.is_some() {
			assert!(Instant::now() < deadline, "agy's store wasn't read");
			self.app.poll(&mut self.ui);
			std::thread::sleep(Duration::from_millis(1));
		}
	}

	/// When each prompt on screen was sent.
	fn sent_at(&self) -> Vec<u64> {
		let items = self.app.transcript.items().iter();
		items
			.filter_map(|item| match &item.entry {
				Entry::User(user) => Some(user.at),
				_ => None,
			})
			.collect()
	}
}

#[test]
fn a_reopened_antigravity_chat_keeps_its_times_and_tokens() {
	let home = tempfile::tempdir().expect("home");
	store(home.path());
	let mut chat = reopened(home.path());
	chat.read_past();
	assert_eq!(chat.sent_at(), [1_798_825_445_366]);
	let turn = chat
		.app
		.transcript
		.items()
		.iter()
		.find_map(|item| match &item.entry {
			Entry::Turn(turn) => Some(turn),
			_ => None,
		})
		.expect("the reply");
	assert_eq!((turn.started, turn.took), (1_798_825_445_366, Some(4_075)));
	// What the live chat's `PromptResponse.usage` said.
	let usage = turn.usage.expect("its tokens");
	assert_eq!((usage.total, usage.input, usage.output, usage.cache_read), (2386, 800, 186, 1400));
}

#[test]
fn times_still_on_their_way_stay_with_their_own_chat() {
	let home = tempfile::tempdir().expect("home");
	store(home.path());
	// Another chat is opening, and fails: the one it set aside has its times.
	let mut chat = reopened(home.path());
	chat.app.reopen(acp::SessionId::new("s2"));
	let hello = json!({"sessionUpdate": "user_message_chunk",
		"content": {"type": "text", "text": "hello"}});
	chat.update_in("s2", hello.clone());
	chat.read_past();
	assert_eq!(chat.sent_at(), [0]);
	let refused = RpcError::new(-32603, "no such session");
	chat.reply(|p| matches!(p, Pending::Load(_)), Err(refused));
	assert_eq!(chat.sent_at(), [1_798_825_445_366]);

	// It opened first.
	let mut chat = reopened(home.path());
	chat.app.reopen(acp::SessionId::new("s2"));
	chat.update_in("s2", hello);
	chat.reply(|p| matches!(p, Pending::Load(_)), Ok(json!({})));
	chat.read_past();
	assert_eq!(chat.sent_at(), [0]);
}
