use std::thread;

use super::*;
use crate::{
	attention::AttentionState,
	daemon::identity::{Hop, Method},
};

/// Connects to the daemon on `socket`, waiting for it to listen.
fn connect(socket: &Path) -> transport::Stream {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		match transport::connect(socket) {
			Ok(stream) => {
				stream
					.set_read_timeout(Some(Duration::from_secs(5)))
					.expect("timeout");
				return stream;
			},
			Err(error) if Instant::now() >= deadline => panic!("no daemon: {error}"),
			Err(_) => thread::sleep(Duration::from_millis(20)),
		}
	}
}

#[test]
fn only_the_restored_panes_are_marked_and_other_structures_pass_through() {
	let layout = r#"{"panes":[{"id":3,"command":"omp"},{"id":4,"command":null}],"space":1}"#;
	let marked: serde_json::Value =
		serde_json::from_str(&mark_restored(layout, &[4])).expect("JSON");
	assert_eq!(marked["panes"][0].get("restored"), None, "a pane not restored");
	assert_eq!(marked["panes"][1]["restored"], true);
	assert_eq!(marked["panes"][0]["command"], "omp", "the rest stays");
	assert_eq!(marked["space"], 1);
	for opaque in ["{\"layout\":1}", "not json"] {
		assert_eq!(mark_restored(opaque, &[4]), opaque);
	}
}

#[test]
fn panes_not_brought_back_leave_the_structure_and_the_rest_stays() {
	let layout = r#"{"panes":[{"id":3},{"id":4}],"space":1}"#;
	let kept: serde_json::Value = serde_json::from_str(&without_panes(layout, &[3])).expect("JSON");
	assert_eq!(kept["panes"], serde_json::json!([{ "id": 4 }]));
	assert_eq!(kept["space"], 1);
	assert_eq!(without_panes(layout, &[]), layout);
	assert_eq!(without_panes("not json", &[3]), "not json");
}

/// Frames still charged to one test connection until read or dropped.
pub(super) type Frames = crate::daemon::outbox::Inbox;

/// Connection `id` joining `daemon` without a transport; its frames
/// arrive on the receiver.
pub(super) fn join(daemon: &mut Daemon, id: u64) -> Frames {
	let (tx, rx) = Budget::default().channel();
	daemon.note(Note::Joined(id, tx, None));
	rx
}

/// The application replies waiting on `rx`.
pub(super) fn heard(rx: &Frames) -> Vec<Reply> {
	received(rx)
		.filter(|reply| !matches!(reply, Reply::PaneReceipt { .. }))
		.collect()
}

fn received(rx: &Frames) -> impl Iterator<Item = Reply> {
	rx.try_iter().map(|frame| {
		let bytes = frame.into_bytes();
		let mut stream = bytes.as_ref();
		let payload = wire::read_frame(&mut stream).expect("one whole frame");
		assert!(stream.is_empty(), "one frame per message");
		Reply::decode(Bytes::from(payload)).expect("decodes")
	})
}

#[cfg(hosts)]
#[test]
fn only_windows_that_own_host_looks_change_the_plugin_locale() {
	use stencil_i18n::Locale;

	let (_, notes) = channel().unwrap();
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let mut connect = |id: u64, kind, identity| {
		let frames = join(&mut daemon, id);
		daemon.request(id, Request::Hello {
			version: wire::VERSION,
			identity,
			kind,
			window: id.to_string(),
			fresh: false,
			every: false,
		});
		frames
	};
	let _cli = connect(1, ClientKind::Cli, None);
	let _remote = connect(2, ClientKind::Window, Some(Identity::local()));
	let _local = connect(3, ClientKind::Window, None);

	daemon.request(1, Request::PluginLocale(Locale::EN_XA));
	daemon.request(2, Request::PluginLocale(Locale::AR_XB));
	assert_eq!(daemon.hubs.plugin_locale, None);
	daemon.request(3, Request::PluginLocale(Locale::EN_XA));
	assert_eq!(daemon.hubs.plugin_locale, Some(Locale::EN_XA));

	daemon.note(Note::Gone(3));
	daemon.request(2, Request::PluginLocale(Locale::AR_XB));
	assert_eq!(daemon.hubs.plugin_locale, Some(Locale::AR_XB));
}

#[cfg(hosts)]
#[test]
fn a_cap_call_is_answered_only_to_a_current_window_that_sees_the_pane_and_never_granted_here_by_default()
 {
	let (_, notes) = channel().unwrap();
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let mut connect = |id: u64, kind, version| {
		let frames = join(&mut daemon, id);
		daemon.request(id, Request::Hello {
			version,
			identity: None,
			kind,
			window: id.to_string(),
			fresh: false,
			every: false,
		});
		frames
	};
	let cli = connect(1, ClientKind::Cli, wire::VERSION);
	let old = connect(2, ClientKind::Window, wire::NAMED_UI_LEVEL - 1);
	let window = connect(3, ClientKind::Window, wire::VERSION);
	let ask = |pane: u64, query: &str| Request::CapCall {
		ticket: 7,
		plugin: String::from("k8s"),
		entry: String::from("main"),
		pane,
		query: String::from(query),
	};
	let answer = |frames: &Frames| {
		heard(frames)
			.into_iter()
			.find_map(|r| match r {
				Reply::CapAnswer { ticket: 7, ok, value } => Some((ok, value)),
				_ => None,
			})
			.expect("an answer")
	};
	daemon.request(1, ask(1, "\"git_status\""));
	assert_eq!(answer(&cli), (false, String::from("not a window that may ask")));
	daemon.request(2, ask(1, "\"git_status\""));
	assert_eq!(answer(&old), (false, String::from("not a window that may ask")));
	daemon.request(3, ask(424_242, "\"git_status\""));
	assert_eq!(answer(&window), (false, String::from("no such pane in this window")));
	// What the window sends is a query, never a path or a command.
	daemon.request(3, ask(424_242, "{\"shell\":\"rm -rf\"}"));
	assert!(!answer(&window).0);
}

#[cfg(hosts)]
#[test]
fn viewer_settings_keep_only_a_windows_allowed_keys_until_it_leaves() {
	let (_, notes) = channel().unwrap();
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	for (id, kind) in [(1, ClientKind::Cli), (2, ClientKind::Window)] {
		let _frames = join(&mut daemon, id);
		daemon.request(id, Request::Hello {
			version: wire::VERSION,
			identity: None,
			kind,
			window: id.to_string(),
			fresh: false,
			every: false,
		});
	}
	daemon.request(1, Request::ViewerSettings(String::from("{\"font_size\":30}")));
	daemon.request(
		2,
		Request::ViewerSettings(String::from("{\"font_size\":14,\"shell\":\"/bin/evil\"}")),
	);
	{
		let viewers = daemon.hubs.viewers.read();
		assert!(!viewers.contains_key(&1), "only a window says its settings");
		assert_eq!(
			viewers[&2],
			serde_json::json!({ "font_size": 14 }),
			"only the keys a plugin may read"
		);
	}
	daemon.note(Note::Gone(2));
	assert!(daemon.hubs.viewers.read().is_empty(), "forgotten with the window");
}

#[test]
fn live_credit_travels_with_output_only_to_windows_that_parse_it() {
	let (_, notes) = channel().unwrap();
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let modern = hello_at(&mut daemon, 1, wire::OUTPUT_CREDIT_LEVEL);
	let older = hello_at(&mut daemon, 2, wire::CREDIT_LEVEL);
	let epoch = daemon.epoch;
	for (id, rx) in [(1, &modern), (2, &older)] {
		heard(rx);
		synced(&mut daemon, rx, id, 7, epoch, None);
	}
	written(&mut daemon, 7, b"payload");
	let delivered: Vec<_> = received(&modern).collect();
	let legacy: Vec<_> = received(&older).collect();
	let [Reply::Output { bytes, seq, credit, .. }] = delivered.as_slice() else {
		panic!("expected a single credited output: {delivered:?}");
	};
	let [
		Reply::Output { bytes: same, seq: same_seq, credit: 0, .. },
		Reply::PaneReceipt { bytes: owed, .. },
	] = legacy.as_slice()
	else {
		panic!("expected a legacy frame and its receipt: {legacy:?}");
	};
	assert_eq!((bytes, seq, credit), (same, same_seq, owed));
	assert_eq!(bytes.as_ref(), b"payload");
	assert!(*credit > 0);
}

#[cfg(desktop)]
#[test]
fn unplaced_panes_do_not_stall_a_windows_chat_surface() {
	let (_, notes) = channel().unwrap();
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	for pane in 1..=4 {
		fed_pane(&mut daemon, pane, "");
	}
	let rx = hello_at(&mut daemon, 1, wire::VERSION);
	let (window, requests) = crate::daemon::client::recording(wire::VERSION, None);
	let exchange = |daemon: &mut Daemon| {
		loop {
			for reply in received(&rx) {
				window.hear(reply);
			}
			let batch = std::mem::take(&mut *requests.lock());
			if batch.is_empty() {
				break;
			}
			for request in batch {
				daemon.request(1, request);
			}
		}
	};
	window.surfaces(stencil_term::SurfaceEnv { enabled: true, ..Default::default() });
	window.prioritize(&[1], 1);
	exchange(&mut daemon);
	let mut chat = window.take_terminal(1, surface_config()).unwrap();
	written(&mut daemon, 1, &chat_surface(1));
	exchange(&mut daemon);
	chat.pump();
	exchange(&mut daemon);
	assert!(
		chat
			.screen()
			.surfaces()
			.live()
			.unwrap()
			.doc()
			.get("p0")
			.is_some()
	);

	// The daemon also listed programs outside this window's layout. No
	// terminal in the session can parse their output or repay its credit.
	let mut burst = Vec::from(b"\x1b]6;".as_slice());
	burst.resize(48 << 10, b'x');
	burst.push(b'\x07');
	for _ in 0..64 {
		for pane in 2..=4 {
			written(&mut daemon, pane, &burst);
		}
		exchange(&mut daemon);
	}
	let answer = "x".repeat(52 << 10);
	let frame = serde_json::json!({"sf":"s1", "s":2,"ops":[
		["add", "reply", "main", null, {"id":"reply", "k":"text", "p":{"text":answer}}]
	]});
	written(&mut daemon, 1, format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
	exchange(&mut daemon);
	chat.pump();
	let has_reply = |term: &Terminal| {
		term
			.screen()
			.surfaces()
			.live()
			.unwrap()
			.doc()
			.get("reply")
			.is_some()
	};
	assert!(has_reply(&daemon.panes[&1].term));
	assert!(has_reply(&chat), "the same window should receive the new reply");
}

#[test]
fn metered_mirror_recovers_on_the_same_connection_after_replay_and_eviction() {
	let (_, notes) = channel().unwrap();
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	fed_pane(&mut daemon, 8, "");
	let slow = hello_at(&mut daemon, 1, wire::CREDIT_LEVEL);
	let fast = hello_at(&mut daemon, 2, wire::CREDIT_LEVEL);
	heard(&slow);
	heard(&fast);
	let epoch = daemon.epoch;
	let read = |rx: &Frames, pane| {
		let mut replies = Vec::new();
		let mut credit = 0;
		for reply in received(rx) {
			match reply {
				Reply::PaneReceipt { pane: id, bytes } if id == pane => credit += bytes,
				other => replies.push(other),
			}
		}
		(replies, credit)
	};
	for (id, rx) in [(1, &slow), (2, &fast)] {
		daemon.sync(id, 7, epoch, None);
		let (_, bytes) = read(rx, 7);
		daemon.pane_credit(id, 7, bytes);
	}
	daemon.sync(1, 8, epoch, None);
	let (_, bytes) = read(&slow, 8);
	daemon.pane_credit(1, 8, bytes);

	let mut output = Vec::from(b"\x1b]6;".as_slice());
	output.resize(48 << 10, b'x');
	output.push(b'\x07');
	for evict in [false, true] {
		let mut held = 0;
		for _ in 0..128 {
			written(&mut daemon, 7, &output);
			let (_, bytes) = read(&slow, 7);
			held += bytes;
			let (replies, bytes) = read(&fast, 7);
			assert_eq!(outputs(&replies).len(), 1, "the other viewer stays current");
			daemon.pane_credit(2, 7, bytes);
			if daemon.clients[&1].pane_paused(7) {
				break;
			}
		}
		assert!(daemon.clients[&1].pane_paused(7), "withholding credit pauses that pane");
		if evict {
			for _ in 0..32 {
				written(&mut daemon, 7, &output);
				let (_, bytes) = read(&fast, 7);
				daemon.pane_credit(2, 7, bytes);
			}
		}
		written(&mut daemon, 8, b"other pane");
		daemon.request(1, Request::Inspect { id: 9 });
		let (replies, bytes) = read(&slow, 8);
		assert!(matches!(replies.as_slice(), [Reply::Output { pane: 8, .. }, Reply::Inspect {
			id: 9,
			..
		}]));
		daemon.pane_credit(1, 8, bytes);
		daemon.pane_credit(1, 7, held);
		let (replies, bytes) = read(&slow, 7);
		assert!(
			replies
				.iter()
				.any(|r| matches!(r, Reply::Synced { pane: 7, replayed, .. } if *replayed != evict))
		);
		assert_eq!(
			replies
				.iter()
				.any(|r| matches!(r, Reply::Snapshot { pane: 7, .. })),
			evict
		);
		assert!(bytes != 0, "catch-up still spends credit");
		daemon.pane_credit(1, 7, bytes);
		written(&mut daemon, 7, b"tail");
		for (id, rx) in [(1, &slow), (2, &fast)] {
			let (replies, bytes) = read(rx, 7);
			assert_eq!(outputs(&replies).last().unwrap().1.as_ref(), b"tail");
			daemon.pane_credit(id, 7, bytes);
		}
	}
}

/// A mirror paused inside a synchronized update, whose missed output left
/// the replay log, catches up on a checkpoint that shows the frame the
/// update holds and parses on from the live screen (`kitten __benchmark__`
/// floods its payload between frames it holds this way).
#[test]
fn a_mirror_paused_inside_a_synchronized_update_catches_up_on_the_held_frame() {
	let (_, notes) = channel().unwrap();
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let rx = hello_at(&mut daemon, 1, wire::CREDIT_LEVEL);
	heard(&rx);
	let epoch = daemon.epoch;
	let read = |rx: &Frames| {
		let mut replies = Vec::new();
		let mut credit = 0;
		for reply in received(rx) {
			match reply {
				Reply::PaneReceipt { bytes, .. } => credit += bytes,
				other => replies.push(other),
			}
		}
		(replies, credit)
	};
	daemon.sync(1, 7, epoch, None);
	let (_, bytes) = read(&rx);
	daemon.pane_credit(1, 7, bytes);
	written(&mut daemon, 7, b"\x1b[?1049h\x1b[H\x1b[2JRunning\x1b[?2026h");
	let (_, bytes) = read(&rx);
	daemon.pane_credit(1, 7, bytes);
	let payload = vec![b'x'; 48 << 10];
	let mut held = 0;
	for _ in 0..256 {
		written(&mut daemon, 7, &payload);
		held += read(&rx).1;
		if daemon.clients[&1].pane_paused(7) {
			break;
		}
	}
	assert!(daemon.clients[&1].pane_paused(7), "withholding credit pauses the pane");
	// Past the replay log: only a checkpoint catches the mirror up.
	for _ in 0..32 {
		written(&mut daemon, 7, &payload);
	}
	daemon.pane_credit(1, 7, held);
	assert!(!daemon.clients[&1].pane_paused(7), "the mirror resumes inside the held update");
	let (replies, _) = read(&rx);
	let screen = replies
		.iter()
		.find_map(|r| match r {
			Reply::Snapshot { pane: 7, screen, .. } => Some(screen.clone()),
			_ => None,
		})
		.expect("a checkpoint");
	let mirror =
		stencil_term::Screen::restore(&screen, stencil_term::Config::default()).expect("restores");
	let text = |runs: Vec<stencil_term::Run>| runs.into_iter().map(|r| r.text).collect::<String>();
	assert!(mirror.synchronized());
	assert_eq!(text(mirror.shown().runs(0)).trim_end(), "Running", "the held frame shows");
	assert_eq!(text(mirror.runs(0)), "x".repeat(20), "the live screen parses on");
}

/// A metered window whose mirror lacks more of a pane's blobs than its
/// credit covers (a reconnecting phone, an image-heavy transcript) gets
/// them as it parses them, in the order it asked: all at once they would
/// overrun a slow link's reply budget, and the host would drop it.
#[test]
fn blobs_a_window_asks_for_wait_for_its_credit() {
	use sha2::{Digest as _, Sha256};
	use stencil_encoding::hex;

	let (_, notes) = channel().unwrap();
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let panes = [7, 8, 9];
	for pane in panes {
		fed_pane(&mut daemon, pane, "");
	}

	// Three panes request more than the connection budget in total. The
	// last blob also exceeds a pane's ordinary credit on its own.
	let p = daemon.panes.get_mut(&7).expect("pane 7");
	let inbox = p.inbox.as_ref().expect("program inbox");
	let ids: Vec<String> = (0..5u8)
		.map(|n| {
			let len = if n == 4 { 5 << 20 } else { 1 << 20 };
			let bytes: Arc<[u8]> = vec![n; len].into();
			let id = hex::encode(&Sha256::digest(&bytes));
			inbox.push_blob(RelayedBlob { id: id.clone(), mime: String::from("image/png"), bytes });
			id
		})
		.collect();
	p.term.pump();

	let rx = hello_at(&mut daemon, 1, 74);
	heard(&rx);
	let epoch = daemon.epoch;
	for pane in panes {
		synced(&mut daemon, &rx, 1, pane, epoch, None);
	}
	for pane in panes {
		daemon.note(Note::Request(1, Request::Blobs { pane, ids: ids.clone() }));
	}
	let mut sent: BTreeMap<u64, Vec<String>> = BTreeMap::new();
	let mut receipts = VecDeque::new();
	let mut take = |receipts: &mut VecDeque<(u64, u64)>| {
		let mut total = 0;
		for reply in received(&rx) {
			match reply {
				Reply::Blob { pane, id, bytes, .. } => {
					total += bytes.len();
					sent.entry(pane).or_default().push(id);
				},
				Reply::PaneReceipt { pane, bytes } => receipts.push_back((pane, bytes)),
				reply => panic!("only blobs and their receipts: {reply:?}"),
			}
		}
		total
	};
	let first = take(&mut receipts);
	assert!(
		(1..client::CLIENT_PANE_CREDIT as usize).contains(&first),
		"{first} bytes before credit"
	);
	// Each parsed blob's credit lets the next ones go.
	while let Some((pane, bytes)) = receipts.pop_front() {
		daemon.pane_credit(1, pane, bytes);
		take(&mut receipts);
	}
	for pane in panes {
		assert_eq!(sent[&pane], ids);
	}
}

/// A window closing for good ends its panes for every window of its key: a
/// viewer still connected loses its state of them, and the bytes it had in
/// flight for them no longer count toward its viewer-wide allowance.
#[test]
fn closing_a_window_frees_other_viewers_credit_for_its_panes() {
	let (_, notes) = channel().unwrap();
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let closing = hello_at(&mut daemon, 1, wire::CREDIT_LEVEL);
	let other = hello_at(&mut daemon, 2, wire::CREDIT_LEVEL);
	let epoch = daemon.epoch;
	for (id, rx) in [(1, &closing), (2, &other)] {
		heard(rx);
		synced(&mut daemon, rx, id, 7, epoch, None);
	}
	let viewer = daemon.clients.get_mut(&2).expect("window 2");
	assert!(viewer.metered() && viewer.view.synced(7));
	viewer.view.charge(7, PANE_CREDIT, 0);
	assert_eq!(viewer.view.in_flight(7), PANE_CREDIT);
	// Window 2 closes first, keeping its connection; window 1, the last
	// to show the key, closes too and its panes end.
	daemon.note(Note::Request(2, Request::CloseWindow));
	assert!(daemon.panes.contains_key(&7), "another window still shows the key");
	daemon.note(Note::Request(1, Request::CloseWindow));
	assert!(!daemon.panes.contains_key(&7));
	let viewer = daemon.clients.get_mut(&2).expect("window 2");
	assert!(!viewer.view.synced(7), "nothing left of the closed pane");
	assert_eq!(viewer.view.in_flight(7), 0);
	// Its whole allowance is back: a pane's full credit on each of two
	// other panes fits.
	viewer.view.charge(8, PANE_CREDIT, 0);
	assert!(viewer.view.has_credit(9, PANE_CREDIT, 0), "the closed pane's bytes still count");
}

#[tokio::test]
async fn a_stalled_window_disconnects_mid_frame_while_its_peer_keeps_receiving_output() {
	use tokio::io::{AsyncReadExt as _, duplex};

	tokio::time::timeout(Duration::from_secs(5), async {
		let (wakeup, notes) = channel().expect("channel");
		let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
		let (stream, mut stalled) = duplex(4);
		let task =
			tokio::spawn(connection(1, stream, None, Arc::clone(&daemon.notes), Budget::new(1024)));

		// No panes yet: a window before the pull protocol gets just its
		// welcome.
		let version = wire::PULL_LEVEL - 1;
		let hello = Request::Hello {
			version,
			identity: None,
			kind: ClientKind::Window,
			window: String::new(),
			fresh: false,
			every: false,
		};
		wire::write_frame_async(&mut stalled, &hello.frame().expect("hello"))
			.await
			.expect("connected");
		daemon.note(wakeup.rx.recv_async().await.expect("joined"));
		daemon.note(wakeup.rx.recv_async().await.expect("hello"));
		let welcome = wire::read_frame_async(&mut stalled).await.expect("welcome");
		assert!(matches!(Reply::decode(welcome.into()), Ok(Reply::Welcome { .. })));
		let healthy = hello_at(&mut daemon, 2, version);
		heard(&healthy);
		fed_pane(&mut daemon, 7, "");

		// Individually each output fits. Reading only the prefix proves
		// the first has left the queue but is still in the stalled write.
		let first = Bytes::from_static(&[b'a'; 640]);
		let second = Bytes::from_static(&[b'b'; 640]);
		written(&mut daemon, 7, &first);
		let len = stalled.read_u32_le().await.expect("frame in flight");
		assert!(len >= 640);
		written(&mut daemon, 7, &second);
		task.await.expect("overflow ends both directions");
		let gone = wakeup.rx.try_recv().expect("detach");
		assert!(matches!(gone, Note::Gone(1)));
		daemon.note(gone);
		assert!(wakeup.rx.try_recv().is_err(), "only one detach");
		let mut tail = Vec::new();
		stalled.read_to_end(&mut tail).await.expect("closed");
		assert!(tail.len() < len as usize, "closed without waiting for the reader");

		let third = Bytes::from_static(b"still attached");
		written(&mut daemon, 7, &third);
		assert_eq!(outputs(&heard(&healthy)), [(1, first), (2, second), (3, third)]);
	})
	.await
	.expect("a stalled write must not hold the connection open");
}

#[tokio::test]
async fn a_half_closed_connection_still_receives_its_final_reply() {
	use tokio::io::{AsyncWriteExt as _, duplex};

	tokio::time::timeout(Duration::from_secs(5), async {
		let (wakeup, notes) = channel().expect("channel");
		let (stream, mut window) = duplex(4);
		let task = tokio::spawn(connection(1, stream, None, Arc::new(notes), Budget::default()));
		let Note::Joined(1, tx, _) = wakeup.rx.recv_async().await.expect("connection") else {
			panic!("expected join");
		};
		window.shutdown().await.expect("no more requests");
		assert!(matches!(wakeup.rx.recv_async().await, Ok(Note::Gone(1))));
		tx.send(Reply::Quit.frame().expect("quit"))
			.expect("last reply");
		drop(tx);
		let frame = wire::read_frame_async(&mut window)
			.await
			.expect("still receiving");
		assert_eq!(Reply::decode(frame.into()), Ok(Reply::Quit));
		task.await.expect("drained");
		assert!(wakeup.rx.try_recv().is_err(), "only one detach");
	})
	.await
	.expect("the final reply must drain");
}

/// A window closing for good says so and hangs up: what it said is read
/// even when a reply to it fails first.
#[tokio::test]
async fn a_request_sent_before_a_hang_up_is_read_after_a_failed_reply() {
	use tokio::io::duplex;

	tokio::time::timeout(Duration::from_secs(5), async {
		let (wakeup, notes) = channel().expect("channel");
		let (stream, mut window) = duplex(64);
		let task = tokio::spawn(connection(1, stream, None, Arc::new(notes), Budget::default()));
		let Note::Joined(1, tx, _) = wakeup.rx.recv_async().await.expect("connection") else {
			panic!("expected join");
		};
		tx.send(Reply::Quit.frame().expect("quit"))
			.expect("a reply");
		wire::write_frame_async(&mut window, &Request::CloseWindow.frame().expect("close"))
			.await
			.expect("sent");
		drop(window);
		assert!(matches!(wakeup.rx.recv_async().await, Ok(Note::Request(1, Request::CloseWindow))));
		assert!(matches!(wakeup.rx.recv_async().await, Ok(Note::Gone(1))));
		task.await.expect("ended");
	})
	.await
	.expect("the connection must end");
}

/// A stand-in for `omp auth-gateway stdio` answering by the request's
/// `model`: `later` after a pause (out of order), `hold` never, anything
/// else at once; each answer echoes the model.
#[cfg(unix)]
const FAKE_GATEWAY: &str = r#"#!/bin/sh
[ "$1 $2" = "auth-gateway stdio" ] || { echo "Error: unexpected arguments: $*" >&2; exit 2; }
echo '{"ready":true}'
while IFS= read -r line; do
id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
model=$(printf '%s' "$line" | sed 's/.*"model":"\([^"]*\)".*/\1/')
case $model in
hold) ;;
later) (sleep 0.1; printf '{"id":%s,"status":200,"body":{"model":"%s"}}\n' "$id" "$model") & ;;
*) printf '{"id":%s,"status":200,"body":{"model":"%s"}}\n' "$id" "$model" ;;
esac
done
"#;

/// [`FAKE_GATEWAY`]'s command.
#[cfg(unix)]
#[expect(clippy::unnecessary_wraps, reason = "the gateway launcher's signature")]
fn fake_gateway() -> Option<std::process::Command> {
	use std::{os::unix::fs::PermissionsExt as _, sync::LazyLock};
	static SCRIPT: LazyLock<PathBuf> = LazyLock::new(|| {
		let dir = std::env::temp_dir().join(format!("tern-omp-gateway-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let script = dir.join("omp");
		std::fs::write(&script, FAKE_GATEWAY).unwrap();
		std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
		script
	});
	Some(std::process::Command::new(&*SCRIPT))
}

/// The omp answers on `rx` within `wait`: (session, ticket, result).
#[cfg(unix)]
fn omp_answers(
	rx: &Frames,
	count: usize,
	wait: Duration,
) -> Vec<(u64, u64, Result<serde_json::Value, super::super::omp::OmpFailure>)> {
	use super::super::omp::OmpReply;
	let deadline = Instant::now() + wait;
	let mut answers = Vec::new();
	while answers.len() < count {
		let Ok(frame) = rx.recv_deadline(deadline) else {
			break;
		};
		let bytes = frame.into_bytes();
		let mut stream = bytes.as_ref();
		let payload = wire::read_frame(&mut stream).expect("one whole frame");
		if let Ok(Reply::Omp { id, json }) = Reply::decode(Bytes::from(payload))
			&& let OmpReply::Posted { ticket, result } = serde_json::from_str(&json).expect("a reply")
		{
			answers.push((id, ticket, result));
		}
	}
	answers
}

/// Posts to omp session `id` of client `from` for `model`.
#[cfg(unix)]
fn omp_post(daemon: &mut Daemon, from: u64, id: u64, ticket: u64, model: &str) {
	let post = super::super::omp::OmpRequest::Post {
		ticket,
		path: String::from("/v1/chat/completions"),
		body: serde_json::json!({ "model": model }),
		timeout_ms: 3_000,
	};
	let json = serde_json::to_string(&post).unwrap();
	daemon.note(Note::Request(from, Request::Omp { id, json }));
}

#[test]
#[cfg(unix)]
fn omp_posts_answer_by_ticket_out_of_order_and_cancels_closes_and_caps_hold() {
	use super::super::omp::{OmpFailure, OmpRequest};

	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	daemon.agents.omp_launcher = fake_gateway;
	let hello = Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	};
	let request = |daemon: &mut Daemon, from, id, request: &OmpRequest| {
		let json = serde_json::to_string(request).unwrap();
		daemon.note(Note::Request(from, Request::Omp { id, json }));
	};
	let window = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello.clone()));
	heard(&window);

	// Sixteen at once, the even ones slow: each answered once, by
	// ticket, the quick ones first; a cancelled one never.
	for ticket in 0..16 {
		omp_post(&mut daemon, 1, 5, ticket, if ticket % 2 == 0 { "later" } else { "now" });
	}
	omp_post(&mut daemon, 1, 5, 99, "later");
	request(&mut daemon, 1, 5, &OmpRequest::Cancel { ticket: 99 });
	let answers = omp_answers(&window, 16, Duration::from_secs(10));
	assert_eq!(answers.len(), 16, "{answers:?}");
	let order: Vec<u64> = answers.iter().map(|&(_, ticket, _)| ticket).collect();
	let mut tickets = order.clone();
	tickets.sort_unstable();
	assert_eq!(tickets, (0..16).collect::<Vec<_>>());
	assert_ne!(order, tickets, "answered as they finish");
	for (id, ticket, result) in answers {
		assert_eq!(id, 5);
		let model = if ticket % 2 == 0 { "later" } else { "now" };
		assert_eq!(result, Ok(serde_json::json!({ "model": model })));
	}

	// Close drops what the session has in flight; so does the client
	// going. Neither, nor the cancelled post, is answered past the time
	// a slow one takes.
	omp_post(&mut daemon, 1, 6, 1, "later");
	request(&mut daemon, 1, 6, &OmpRequest::Close);
	let gone = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello));
	heard(&gone);
	omp_post(&mut daemon, 2, 1, 1, "later");
	daemon.note(Note::Gone(2));
	let dropped = omp_answers(&window, 1, Duration::from_millis(400));
	assert!(dropped.is_empty(), "{dropped:?}");
	assert!(omp_answers(&gone, 1, Duration::ZERO).is_empty());

	// Past 64 in flight, a post is refused at once.
	for ticket in 0..64 {
		omp_post(&mut daemon, 1, 7, ticket, "hold");
	}
	omp_post(&mut daemon, 1, 7, 64, "now");
	let refused = omp_answers(&window, 1, Duration::from_secs(1));
	assert!(matches!(&refused[..], [(7, 64, Err(OmpFailure::Refused(_)))]), "{refused:?}");
}

#[test]
#[cfg(unix)]
fn omp_usage_answers_with_the_hosts_report_and_a_fresh_one_drops_its_cache() {
	use std::os::unix::fs::PermissionsExt as _;

	use super::super::omp::{OmpFailure, OmpRequest};

	fn dir() -> PathBuf {
		std::env::temp_dir().join(format!("tern-omp-usage-{}", std::process::id()))
	}
	fn omp() -> Option<std::process::Command> {
		Some(std::process::Command::new(dir().join("omp")))
	}
	let write = |script: &str| {
		let omp = dir().join("omp");
		std::fs::write(&omp, script).unwrap();
		std::fs::set_permissions(&omp, std::fs::Permissions::from_mode(0o755)).unwrap();
	};
	std::fs::create_dir_all(dir()).unwrap();
	write(
		r#"#!/bin/sh
case "$*" in
"usage invalidate") : > "$0.fresh" ;;
"usage --json") [ -e "$0.fresh" ] && echo '{"fresh":true}' || echo '{"fresh":false}' ;;
*) exit 2 ;;
esac
"#,
	);

	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	daemon.agents.omp_launcher = omp;
	let window = welcomed(&mut daemon, 1);
	let older = join(&mut daemon, 2);
	daemon.note(Note::Request(2, Request::Hello {
		version:  wire::OMP_FAILURE_LEVEL - 1,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	}));
	let mut ask_from = |from, ticket, fresh| {
		let json = serde_json::to_string(&OmpRequest::Usage { ticket, fresh }).unwrap();
		daemon.note(Note::Request(from, Request::Omp { id: 5, json }));
		let frames = if from == 1 { &window } else { &older };
		omp_answers(frames, 1, Duration::from_secs(10))
	};
	let mut ask = |ticket, fresh| ask_from(1, ticket, fresh);
	assert_eq!(ask(1, false), [(5, 1, Ok(serde_json::json!({ "fresh": false })))]);
	assert_eq!(ask(2, true), [(5, 2, Ok(serde_json::json!({ "fresh": true })))]);
	write("#!/bin/sh\necho 'no login' >&2\nexit 1\n");
	assert_eq!(ask(3, false), [(5, 3, Err(OmpFailure::Exited(String::from("no login"))))]);
	// Tern's own reasons go typed, and in words to a window that can't read
	// them.
	let status = String::from("exit status: 1");
	for (ticket, script, failure) in [
		(5, "#!/bin/sh\nexit 1\n", OmpFailure::Failed { status }),
		(6, "#!/bin/sh\necho nonsense\n", OmpFailure::Unread),
	] {
		write(script);
		let words = OmpFailure::Exited(failure.to_string());
		assert_eq!(ask_from(1, ticket, false), [(5, ticket, Err(failure))]);
		assert_eq!(ask_from(2, ticket, false), [(5, ticket, Err(words))]);
	}
	std::fs::remove_dir_all(dir()).unwrap();
	assert_eq!(ask_from(1, 4, false), [(5, 4, Err(OmpFailure::Missing))]);
}

/// The hosted Carly replies waiting on `rx`.
#[cfg(hosts)]
fn carly_heard(rx: &Frames) -> Vec<tern_carly::remote::Reply> {
	use super::super::omp::OmpReply;
	heard(rx)
		.into_iter()
		.filter_map(|reply| match reply {
			Reply::Omp { json, .. } => match serde_json::from_str(&json).expect("a reply") {
				OmpReply::Agent(reply) => Some(reply),
				OmpReply::Posted { .. } => None,
			},
			_ => None,
		})
		.collect()
}

#[test]
#[cfg(hosts)]
fn hosted_carly_parks_per_actor_and_key_and_a_swept_park_starts_over() {
	use tern_carly::remote::{Open, Reply as CarlyReply, Request as CarlyRequest};

	use super::super::{
		identity::{Hop, Identity, Method},
		omp::OmpRequest,
	};

	let dir = tempfile::tempdir().expect("a directory");
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	// Nothing here asks her anything, so omp never starts.
	daemon.agents.carly_launcher = Arc::new(|| Err(String::from("no omp in this test")));
	daemon.agents.carly_dirs =
		Some(CarlyDirs { workspace: dir.path().join("carly"), cache: dir.path().join("cache") });
	let hello = Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	};
	let open = |take, seen| {
		OmpRequest::Agent(CarlyRequest::Open(Open {
			take,
			seen,
			model: String::from("@smol"),
			host: tern_carly::prompt::Host::default(),
			tools: Vec::new(),
			heartbeat: None,
		}))
	};
	let send = |daemon: &mut Daemon, from, id, request: &OmpRequest| {
		let json = serde_json::to_string(request).unwrap();
		daemon.note(Note::Request(from, Request::Omp { id, json }));
	};
	let fresh = |rx: &Frames| {
		carly_heard(rx).into_iter().find_map(|reply| match reply {
			CarlyReply::Opened { fresh, .. } => Some(fresh),
			_ => None,
		})
	};
	let window = |daemon: &mut Daemon, id| {
		let rx = join(daemon, id);
		daemon.note(Note::Request(id, hello.clone()));
		heard(&rx);
		rx
	};

	let first = window(&mut daemon, 1);
	send(&mut daemon, 1, 1, &open(false, None));
	assert_eq!(fresh(&first), Some(true));
	// Another window of the same user and key: she is held.
	let second = window(&mut daemon, 2);
	send(&mut daemon, 2, 1, &open(false, None));
	assert!(matches!(&carly_heard(&second)[..], [CarlyReply::Elsewhere]));
	// Her holder going parks her; the same actor adopts her.
	daemon.note(Note::Gone(1));
	assert_eq!((daemon.agents.carlys.len(), daemon.agents.parked_carlys.len()), (0, 1));
	send(&mut daemon, 2, 1, &open(false, Some(0)));
	assert_eq!(fresh(&second), Some(false));

	// Another user gets her own.
	let other = window(&mut daemon, 3);
	daemon.clients.get_mut(&3).unwrap().conn.identity =
		Identity { hops: vec![Hop::new("eve", Method::Local, "", "box", "eve")] };
	send(&mut daemon, 3, 1, &open(false, None));
	assert_eq!(fresh(&other), Some(true));
	assert_eq!(daemon.agents.carlys.len(), 2);

	// Close parks her; once swept, she starts over.
	send(&mut daemon, 2, 1, &OmpRequest::Close);
	assert_eq!(daemon.agents.parked_carlys.len(), 1);
	retire(
		daemon
			.agents
			.parked_carlys
			.sweep(Instant::now() + CARLY_PARK + Duration::from_secs(1)),
	);
	send(&mut daemon, 2, 2, &open(false, Some(3)));
	assert_eq!(fresh(&second), Some(true));
}

/// A pid no system hands out (past every `pid_max`).
const NO_PID: u32 = 0x3fff_fff0;

/// A daemon for profile sessions, with its note channel's loop side.
fn profile_daemon() -> (Wakeup, Daemon) {
	let (wakeup, notes) = channel().expect("channel");
	(wakeup, Daemon::new(Path::new("daemon.sock"), Store::new(None), notes))
}

/// Window `id` joined and welcomed; its frames arrive on the receiver.
pub(super) fn welcomed(daemon: &mut Daemon, id: u64) -> Frames {
	let rx = join(daemon, id);
	daemon.note(Note::Request(id, Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	}));
	heard(&rx);
	rx
}

/// Sends client `from`'s profile session `id` `request`.
fn profile_send(
	daemon: &mut Daemon,
	from: u64,
	id: u64,
	request: &super::super::profile::ProfileRequest,
) {
	let json = serde_json::to_string(request).unwrap();
	daemon.note(Note::Request(from, Request::Profile { id, json }));
}

/// Recording [`NO_PID`] under `key`.
fn record_request(key: super::super::profile::Key) -> super::super::profile::ProfileRequest {
	super::super::profile::ProfileRequest::Record {
		key,
		pid: NO_PID,
		process: String::from("nothing"),
		secs: 1,
		forget: None,
	}
}

/// The profile replies waiting on `rx`: (session, reply).
fn profile_replies(rx: &Frames) -> Vec<(u64, super::super::profile::ProfileReply)> {
	heard(rx)
		.into_iter()
		.filter_map(|reply| match reply {
			Reply::Profile { id, json } => Some((id, serde_json::from_str(&json).expect("a reply"))),
			_ => None,
		})
		.collect()
}

/// Runs the recordings' news until `rx` hears an outcome (or 20 s
/// pass); every profile reply it heard.
fn profile_until_done(
	daemon: &mut Daemon,
	wakeup: &Wakeup,
	rx: &Frames,
) -> Vec<(u64, super::super::profile::ProfileReply)> {
	use super::super::profile::ProfileReply;
	let deadline = Instant::now() + Duration::from_secs(20);
	let mut replies = profile_replies(rx);
	while !replies
		.iter()
		.any(|(_, r)| matches!(r, ProfileReply::Done(_)))
	{
		let Ok(note) = wakeup.rx.recv_deadline(deadline) else {
			break;
		};
		daemon.note(note);
		replies.extend(profile_replies(rx));
	}
	replies
}

#[test]
fn a_profile_session_records_on_the_daemons_machine_under_its_key() {
	use super::super::profile::{Key, ProfileReply};
	let (wakeup, mut daemon) = profile_daemon();
	let window = welcomed(&mut daemon, 1);
	let key = Key { block: 7, since: 1_700_000_000_000 };
	profile_send(&mut daemon, 1, 3, &record_request(key));
	let replies = profile_until_done(&mut daemon, &wakeup, &window);
	let Some((3, ProfileReply::Started { path })) = replies.first() else {
		panic!("not started: {replies:?}");
	};
	let cache = stencil_os::user::Env::current()
		.cache_dir("Tern")
		.expect("a cache folder");
	assert!(Path::new(path).starts_with(cache.join("profiles")), "{path}");
	assert!(path.contains(&format!("nothing-{NO_PID}-{}", key.since)), "{path}");
	assert!(matches!(replies.last(), Some((3, ProfileReply::Done(Err(_))))), "{replies:?}");
}

#[test]
fn a_recording_outlives_the_client_that_started_it_and_a_replay_follows_it() {
	use super::super::profile::{Key, ProfileReply};
	let (wakeup, mut daemon) = profile_daemon();
	let a = welcomed(&mut daemon, 1);
	let key = Key { block: 9, since: 1_700_000_000_001 };
	profile_send(&mut daemon, 1, 1, &record_request(key));
	assert!(
		matches!(profile_replies(&a).first(), Some((1, ProfileReply::Started { .. }))),
		"started"
	);
	daemon.note(Note::Gone(1));

	let b = welcomed(&mut daemon, 2);
	profile_send(&mut daemon, 2, 5, &record_request(key));
	let replies = profile_until_done(&mut daemon, &wakeup, &b);
	assert!(
		!replies
			.iter()
			.any(|(_, r)| matches!(r, ProfileReply::Started { .. })),
		"no second recording: {replies:?}"
	);
	assert!(matches!(replies.last(), Some((5, ProfileReply::Done(Err(_))))), "{replies:?}");
	assert!(daemon.clients[&2].sessions.profiles.contains_key(&5));
}

#[test]
fn watching_an_unknown_recording_answers_unknown() {
	use super::super::profile::{Key, ProfileReply, ProfileRequest};
	let (_wakeup, mut daemon) = profile_daemon();
	let window = welcomed(&mut daemon, 1);
	let key = Key { block: 1, since: 2 };
	profile_send(&mut daemon, 1, 4, &ProfileRequest::Watch { key });
	assert_eq!(profile_replies(&window), vec![(4, ProfileReply::Unknown)]);
	assert!(daemon.clients[&1].sessions.profiles.is_empty(), "no session kept");
}

#[test]
fn a_client_keeps_at_most_sixteen_profile_sessions() {
	use super::super::profile::{Key, ProfileReply, ProfileRequest};
	let (_wakeup, mut daemon) = profile_daemon();
	let window = welcomed(&mut daemon, 1);
	let key = Key { block: 3, since: 1_700_000_000_002 };
	profile_send(&mut daemon, 1, 0, &record_request(key));
	for id in 1..16 {
		profile_send(&mut daemon, 1, id, &ProfileRequest::Watch { key });
	}
	assert_eq!(daemon.clients[&1].sessions.profiles.len(), 16);
	profile_replies(&window);
	profile_send(&mut daemon, 1, 16, &ProfileRequest::Watch { key });
	let replies = profile_replies(&window);
	assert!(matches!(&replies[..], [(16, ProfileReply::Refused(_))]), "{replies:?}");
	assert_eq!(daemon.clients[&1].sessions.profiles.len(), 16);
	profile_send(&mut daemon, 1, 0, &ProfileRequest::Cancel);
}

#[test]
fn recordings_past_the_cap_are_refused() {
	use super::super::profile::{Key, ProfileReply};
	let (_wakeup, mut daemon) = profile_daemon();
	daemon.recordings.cap = 0;
	let window = welcomed(&mut daemon, 1);
	profile_send(&mut daemon, 1, 2, &record_request(Key { block: 4, since: 5 }));
	let replies = profile_replies(&window);
	assert!(matches!(&replies[..], [(2, ProfileReply::Refused(_))]), "{replies:?}");
	assert!(daemon.clients[&1].sessions.profiles.is_empty());
}

#[test]
fn every_protocol_level_is_welcomed_and_only_the_network_service_names_a_remote_client() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |version, identity, kind| Request::Hello {
		version,
		identity,
		kind,
		window: String::new(),
		fresh: false,
		every: false,
	};
	// Another protocol level, newer or older, is served; the welcome
	// says the daemon's own.
	for (id, version) in [(1, wire::VERSION + 1), (4, wire::VERSION - 1)] {
		let other = join(&mut daemon, id);
		daemon.note(Note::Request(id, hello(version, None, ClientKind::Window)));
		let welcome = heard(&other);
		assert!(
			matches!(&welcome[..], [Reply::Welcome { conn, version, .. }, ..] if *conn == id && *version == wire::VERSION),
			"{welcome:?}"
		);
		assert!(daemon.clients[&id].conn.ready);
	}
	// A local connection cannot pass for a remote one…
	let local = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello(wire::VERSION, None, ClientKind::Remote)));
	let welcome = heard(&local);
	assert!(
		matches!(&welcome[..], [Reply::Welcome { conn: 2, identity, .. }, ..] if *identity == daemon.local),
		"{welcome:?}"
	);
	assert_eq!(daemon.clients[&2].conn.kind, ClientKind::Window);
	// …while the chain the network service verified makes one remote.
	let chain = Identity::chain(
		Vec::new(),
		Hop::new("SHA256:k", Method::SshKey, "100.64.0.2", "server", "me"),
	);
	let remote = join(&mut daemon, 3);
	daemon.note(Note::Request(3, hello(wire::VERSION, Some(chain.clone()), ClientKind::Cli)));
	let welcome = heard(&remote);
	assert!(
		matches!(&welcome[..], [Reply::Welcome { identity, .. }, ..] if *identity == chain),
		"{welcome:?}"
	);
	assert_eq!(daemon.clients[&3].conn.kind, ClientKind::Remote);
}

#[test]
fn a_script_that_used_no_ids_hands_its_block_back() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |kind| Request::Hello {
		version: wire::VERSION,
		identity: None,
		kind,
		window: String::new(),
		fresh: false,
		every: false,
	};
	let ids = |replies: &[Reply]| match replies {
		[Reply::Welcome { ids, .. }, ..] => *ids,
		other => panic!("no welcome: {other:?}"),
	};
	// Scripts that only look (`tern ls`, polled) take no ids for good.
	for id in 1..=3 {
		let script = join(&mut daemon, id);
		daemon.note(Note::Request(id, hello(ClientKind::Cli)));
		assert_eq!(ids(&heard(&script)), 1);
		daemon.note(Note::Gone(id));
	}
	// One that spawned keeps its block, as does a window.
	let script = join(&mut daemon, 4);
	daemon.note(Note::Request(4, hello(ClientKind::Cli)));
	assert_eq!(ids(&heard(&script)), 1);
	daemon.note(Note::Request(4, Request::Layout(String::from("{}"))));
	daemon.note(Note::Gone(4));
	let window = join(&mut daemon, 5);
	daemon.note(Note::Request(5, hello(ClientKind::Window)));
	assert_eq!(ids(&heard(&window)), 1 + ID_BLOCK);
	// A script whose block is no longer the last one out keeps it.
	let script = join(&mut daemon, 6);
	daemon.note(Note::Request(6, hello(ClientKind::Cli)));
	assert_eq!(ids(&heard(&script)), 1 + 2 * ID_BLOCK);
	let later = join(&mut daemon, 7);
	daemon.note(Note::Request(7, hello(ClientKind::Window)));
	heard(&later);
	daemon.note(Note::Gone(6));
	assert_eq!(daemon.windows.next_block, 1 + 4 * ID_BLOCK);
}

#[test]
fn a_launch_mirrors_the_first_window_of_another_machine_and_not_of_its_own() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |identity, fresh| Request::Hello {
		version: wire::VERSION,
		identity,
		kind: ClientKind::Window,
		window: String::new(),
		fresh,
		every: false,
	};
	let welcome = |replies: &[Reply]| match replies {
		[Reply::Welcome { window, layout, .. }, ..] => (window.clone(), layout.clone()),
		other => panic!("no welcome: {other:?}"),
	};
	// Another machine's first window, through the network service, came
	// first and keeps its sessions under the first key.
	let chain = Identity::chain(
		Vec::new(),
		Hop::new("SHA256:k", Method::SshKey, "100.64.0.2", "server", "me"),
	);
	let remote = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello(Some(chain), false)));
	heard(&remote);
	let shared = String::from(r#"{"panes":[{"id":7}],"spaces":[1]}"#);
	daemon.note(Note::Request(1, Request::Layout(shared.clone())));
	// This machine's Tern launching after it shows those sessions…
	let launch = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello(None, true)));
	assert_eq!(welcome(&heard(&launch)), (Some(String::new()), Some(shared)));
	// …and a second Tern launching here, beside that window, opens one
	// of its own.
	let second = join(&mut daemon, 3);
	daemon.note(Note::Request(3, hello(None, true)));
	assert_eq!(welcome(&heard(&second)), (Some(String::from("2")), None));
}

#[test]
fn each_window_key_keeps_and_relays_its_own_structure() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |window: &str| Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   window.to_owned(),
		fresh:    false,
		every:    false,
	};
	let layout_of = |replies: &[Reply]| match replies {
		[Reply::Welcome { layout, .. }, ..] => layout.clone(),
		other => panic!("no welcome: {other:?}"),
	};
	let first = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello("")));
	let second = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello("2")));
	let mirror = join(&mut daemon, 3);
	daemon.note(Note::Request(3, hello("2")));
	heard(&first);
	heard(&second);
	heard(&mirror);
	// A structure reaches only the other windows of its key.
	let mine = String::from(r#"{"panes":[{"id":7}],"spaces":[1]}"#);
	daemon.note(Note::Request(2, Request::Layout(mine.clone())));
	assert_eq!(heard(&mirror), [Reply::Layout { json: mine.clone(), revision: 1 }]);
	assert!(heard(&first).is_empty());
	daemon.note(Note::Request(1, Request::Layout(String::from(r#"{"panes":[]}"#))));
	assert!(heard(&second).is_empty());
	// Window 2 closes: the first window's next welcome names it to
	// reopen, and window 2's own welcome is its structure.
	daemon.note(Note::Gone(2));
	daemon.note(Note::Gone(3));
	let relaunch = join(&mut daemon, 4);
	daemon.note(Note::Request(4, hello("")));
	let offered = layout_of(&heard(&relaunch)).expect("the first window's structure");
	let offered: serde_json::Value = serde_json::from_str(&offered).expect("JSON");
	assert_eq!(offered["windows"], serde_json::json!(["2"]));
	let back = join(&mut daemon, 5);
	daemon.note(Note::Request(5, hello("2")));
	assert_eq!(layout_of(&heard(&back)), Some(mine));
	// Shown again, it is no longer offered; once its blocks are all
	// closed it is forgotten.
	daemon.note(Note::Request(5, Request::Layout(String::from(r#"{"panes":[]}"#))));
	assert!(!daemon.windows.layouts.contains_key("2"));
	let later = join(&mut daemon, 6);
	daemon.note(Note::Request(6, hello("")));
	assert_eq!(layout_of(&heard(&later)).as_deref(), Some(r#"{"panes":[]}"#));
}

#[test]
fn sessions_kept_without_blocks_survive_an_idle_stop_and_a_cold_restore() {
	let hello = |window: &str, fresh: bool| Request::Hello {
		version: wire::VERSION,
		identity: None,
		kind: ClientKind::Window,
		window: window.to_owned(),
		fresh,
		every: false,
	};
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let window = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello("2", false)));
	heard(&window);
	// Every block closed, the sessions its user kept (Close empty sessions
	// off, or locked) stay until closed.
	let several = r#"{"panes":[],"spaces":[{"id":1,"name":"main"},{"id":2,"name":"ledger"}]}"#;
	daemon.note(Note::Request(1, Request::Layout(several.to_owned())));
	assert_eq!(daemon.windows.layouts.get("2").map(String::as_str), Some(several));
	let locked = r#"{"panes":[],"spaces":[{"id":2,"name":"ledger","locked":true}]}"#;
	daemon.note(Note::Request(1, Request::Layout(locked.to_owned())));
	assert_eq!(daemon.windows.layouts.get("2").map(String::as_str), Some(locked));
	// Its window quits; the daemon idles out saving what it keeps, and the
	// next one gives it to the next launch.
	daemon.note(Note::Gone(1));
	let saved = daemon.state().expect("a structure to save");
	let (_wakeup, notes) = channel().expect("channel");
	let mut next = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	next.restore(saved);
	let launch = join(&mut next, 1);
	next.note(Note::Request(1, hello("", true)));
	match &heard(&launch)[..] {
		[Reply::Welcome { layout, .. }, ..] => assert_eq!(layout.as_deref(), Some(locked)),
		other => panic!("no welcome: {other:?}"),
	}
	// One empty session nobody locked is a window whose blocks are all
	// closed: it goes.
	next.note(Note::Request(
		1,
		Request::Layout(String::from(r#"{"panes":[],"spaces":[{"id":2,"name":"ledger"}]}"#)),
	));
	assert!(!next.windows.layouts.contains_key("2"));
}

#[cfg(unix)]
#[test]
fn a_chat_whose_folder_is_missing_waits_for_it_instead_of_resuming_elsewhere() {
	let dir = tempfile::tempdir().expect("tmp");
	let folder = dir.path().join("checkout");
	let session = dir.path().join("chat.jsonl");
	std::fs::write(&session, "").expect("a session file");
	let saved = PaneState {
		pane:               7,
		program:            String::from("/bin/sh"),
		args:               vec![String::from("-c"), String::from("omp")],
		omp_session_file:   Some(session.to_string_lossy().into_owned()),
		acp_session:        None,
		command:            None,
		cut_off:            false,
		resume:             Vec::new(),
		saved_at_ms:        None,
		cwd:                folder.to_string_lossy().into_owned(),
		width:              0,
		height:             0,
		identity:           Identity::local(),
		cols:               80,
		rows:               24,
		exited:             None,
		keep_open:          false,
		prompt:             None,
		screen:             Bytes::new(),
		history:            Bytes::new(),
		plugin:             None,
		limits:             None,
		hibernated:         false,
		keep_awake:         false,
		hibernate_snapshot: None,
		hibernate_draft:    None,
	};
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	daemon
		.windows
		.layouts
		.insert(String::new(), String::from(r#"{"panes":[{"id":7}]}"#));
	// Its folder is not there (an unmounted drive or checkout): a login
	// shell at home stands in, and the chat is saved as it was kept.
	assert!(daemon.restore_pane(saved.clone(), String::new()), "a login shell in its place");
	assert!(
		!daemon.panes[&7]
			.args
			.iter()
			.any(|arg| arg.contains("--resume"))
	);
	assert_ne!(daemon.panes[&7].cwd, folder);
	assert_eq!(daemon.state().expect("a state").panes, [saved.clone()]);
	daemon.resume_awaiting();
	assert!(daemon.saves.awaiting.contains_key(&7), "still waiting");
	// The folder is back: the chat resumes there, in the same pane.
	std::fs::create_dir(&folder).expect("the folder back");
	daemon.resume_awaiting();
	assert!(daemon.saves.awaiting.is_empty());
	let pane = &daemon.panes[&7];
	assert_eq!(pane.instance, 2);
	assert_eq!(pane.cwd, folder);
	assert!(pane.args.iter().any(|arg| arg.contains("--resume")), "{:?}", pane.args);
	assert_ne!(daemon.state().expect("a state").panes, [saved]);
}

/// A program whose OSC 7577 record names a folder that is not there runs
/// nowhere, a login shell standing in, and resumes in its pane once the
/// folder is: also when it was the pane's own first process, and when the
/// daemon restarts while it waits.
#[cfg(unix)]
#[test]
fn a_record_whose_explicit_folder_is_missing_waits_for_it() {
	if stencil_os::user::is_elevated() {
		return; // OSC resume is disabled for an elevated daemon.
	}
	let dir = tempfile::tempdir().expect("tmp");
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let template = Daemon::snapshot_pane(7, &daemon.panes[&7], 0);
	daemon.drop_pane(7);
	let cases = [
		("agent", "/bin/sh", vec![String::from("-c"), String::from("cat")], false),
		("first", "/bin/cat", Vec::new(), true),
	];
	for (name, program, args, first_process) in cases {
		let folder = dir.path().join(name);
		let saved = PaneState {
			program: program.to_owned(),
			args,
			// The pane's own folder is there: only the record's is not.
			cwd: dir.path().to_string_lossy().into_owned(),
			resume: vec![ResumeRecord {
				pid: 2,
				argv: vec![String::from("/bin/cat")],
				cwd: Some(folder.to_string_lossy().into_owned()),
				process_cwd: None,
				first_process,
				ancestors: Vec::new(),
				user: stencil_os::user::current_id().expect("a user"),
				started: Some(1),
				exited_at_ms: None,
			}],
			saved_at_ms: Some(1),
			..template.clone()
		};
		let (_wakeup, notes) = channel().expect("channel");
		let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
		daemon
			.windows
			.layouts
			.insert(String::new(), String::from(r#"{"panes":[{"id":7}]}"#));
		assert!(daemon.restore_pane(saved.clone(), String::new()), "{name}: a login shell");
		assert_ne!(daemon.panes[&7].program, "/bin/cat", "{name}: not run elsewhere");
		assert!(!daemon.panes[&7].args.iter().any(|arg| arg == "/bin/cat"), "{name}");
		let kept = daemon.state().expect("a state");
		assert_eq!(kept.panes, [saved], "{name}: saved as it was kept");
		// A daemon starting meanwhile waits again.
		let (_wakeup, notes) = channel().expect("channel");
		let mut next = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
		next.restore(kept);
		next.resume_awaiting();
		assert!(next.saves.awaiting.contains_key(&7), "{name}: still waiting");
		std::fs::create_dir(&folder).expect("the folder back");
		next.resume_awaiting();
		assert!(next.saves.awaiting.is_empty(), "{name}");
		let pane = &next.panes[&7];
		assert_eq!((pane.instance, &pane.cwd), (2, &folder), "{name}");
		assert!(
			pane.program == "/bin/cat" || pane.args.iter().any(|arg| arg == "/bin/cat"),
			"{name}: {} {:?}",
			pane.program,
			pane.args
		);
	}
}

#[test]
fn a_script_edit_goes_in_only_over_the_structure_it_was_made_from() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |kind| Request::Hello {
		version: wire::VERSION,
		identity: None,
		kind,
		window: String::new(),
		fresh: false,
		every: false,
	};
	let inspect = |daemon: &mut Daemon, id: u64, rx: &Frames| {
		daemon.note(Note::Request(id, Request::Inspect { id: 1 }));
		match &heard(rx)[..] {
			[Reply::Inspect { inspect, .. }] => (inspect.revision, inspect.layout.clone()),
			other => panic!("no inspection: {other:?}"),
		}
	};
	let swap = |id, base, json: &str| Request::SwapLayout { id, base, json: json.to_owned() };
	let swapped = |rx: &Frames, id: u64| match &heard(rx)[..] {
		[Reply::LayoutSwapped { id: answered, swapped: true, revision }] if *answered == id => {
			*revision
		},
		other => panic!("swap {id} refused: {other:?}"),
	};
	let window = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello(ClientKind::Window)));
	let (a, b) = (join(&mut daemon, 2), join(&mut daemon, 3));
	daemon.note(Note::Request(2, hello(ClientKind::Cli)));
	daemon.note(Note::Request(3, hello(ClientKind::Cli)));
	heard(&window);
	heard(&a);
	heard(&b);
	let base = String::from(r#"{"panes":[{"id":7}],"spaces":[1]}"#);
	daemon.note(Note::Request(1, Request::Layout(base.clone())));
	// Two scripts load the window's structure…
	let (loaded, layout) = inspect(&mut daemon, 2, &a);
	assert_eq!(layout.as_deref(), Some(base.as_str()));
	assert_ne!(loaded, 0, "a kept structure has a revision");
	assert_eq!(inspect(&mut daemon, 3, &b), (loaded, Some(base.clone())));
	// …the first one's edit goes in and reaches the window…
	let one = String::from(r#"{"panes":[{"id":7},{"id":8}],"spaces":[1]}"#);
	daemon.note(Note::Request(2, swap(2, loaded, &one)));
	let first = swapped(&a, 2);
	assert!(first > loaded);
	assert_eq!(heard(&window), [Reply::Layout { json: one.clone(), revision: first }]);
	// …and the second one's, made from the structure the first one's
	// replaced, does not: it would lose block 8.
	let two = r#"{"panes":[{"id":7},{"id":9}],"spaces":[1]}"#;
	daemon.note(Note::Request(3, swap(3, loaded, two)));
	assert_eq!(heard(&b), [Reply::LayoutSwapped { id: 3, swapped: false, revision: first }]);
	assert!(heard(&window).is_empty());
	assert_eq!(daemon.windows.layouts.get("").map(String::as_str), Some(one.as_str()));
	// Made again over the first one's, it goes in with both blocks.
	assert_eq!(inspect(&mut daemon, 3, &b), (first, Some(one)));
	let both = String::from(r#"{"panes":[{"id":7},{"id":8},{"id":9}],"spaces":[1]}"#);
	daemon.note(Note::Request(3, swap(4, first, &both)));
	let second = swapped(&b, 4);
	assert!(second > first);
	assert_eq!(heard(&window), [Reply::Layout { json: both.clone(), revision: second }]);
	// A window's structure moves the revision on as well.
	daemon.note(Note::Request(1, Request::Layout(base.clone())));
	let (after, _) = inspect(&mut daemon, 2, &a);
	assert!(after > second);
	daemon.note(Note::Request(2, swap(5, second, &both)));
	assert_eq!(heard(&a), [Reply::LayoutSwapped { id: 5, swapped: false, revision: after }]);
	assert_eq!(daemon.windows.layouts.get("").map(String::as_str), Some(base.as_str()));
}

#[test]
fn a_window_edit_goes_in_over_its_own_last_and_not_over_one_it_has_not_heard() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |kind| Request::Hello {
		version: wire::VERSION,
		identity: None,
		kind,
		window: String::new(),
		fresh: false,
		every: false,
	};
	let swap = |id, base, json: &str| Request::SwapLayout { id, base, json: json.to_owned() };
	let window = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello(ClientKind::Window)));
	let script = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello(ClientKind::Cli)));
	heard(&window);
	heard(&script);
	// Edits a window sends one after another, each before hearing back
	// about the one before, go in: each is made over its own last.
	daemon.note(Note::Request(1, swap(1, 0, r#"{"panes":[{"id":7}],"spaces":[1]}"#)));
	daemon.note(Note::Request(1, swap(2, 0, r#"{"panes":[{"id":7},{"id":8}],"spaces":[1]}"#)));
	assert_eq!(heard(&window), [
		Reply::LayoutSwapped { id: 1, swapped: true, revision: 1 },
		Reply::LayoutSwapped { id: 2, swapped: true, revision: 2 },
	]);
	// A script's edit over the window's last reaches the window…
	let three = r#"{"panes":[{"id":7},{"id":8},{"id":9}],"spaces":[1]}"#;
	daemon.note(Note::Request(2, swap(1, 2, three)));
	assert_eq!(heard(&script), [Reply::LayoutSwapped { id: 1, swapped: true, revision: 3 }]);
	assert_eq!(heard(&window), [Reply::Layout { json: three.to_owned(), revision: 3 }]);
	// …and the window's next edit, made before it took that structure
	// (a block's directory changed, say), would drop block 9: it does not
	// go in.
	daemon.note(Note::Request(1, swap(3, 2, r#"{"panes":[{"id":7},{"id":8}],"spaces":[2]}"#)));
	assert_eq!(heard(&window), [Reply::LayoutSwapped { id: 3, swapped: false, revision: 3 }]);
	assert_eq!(daemon.windows.layouts.get("").map(String::as_str), Some(three));
	// Made again over it, it does.
	let four = r#"{"panes":[{"id":7},{"id":8},{"id":9}],"spaces":[2]}"#;
	daemon.note(Note::Request(1, swap(4, 3, four)));
	assert_eq!(heard(&window), [Reply::LayoutSwapped { id: 4, swapped: true, revision: 4 }]);
	assert_eq!(daemon.windows.layouts.get("").map(String::as_str), Some(four));
}

/// A script closing the last block of a window other than the first leaves
/// it no structure to keep. The window is still open: what it opens next is
/// kept, and an edit it sent before it heard brings nothing back.
#[test]
fn a_window_whose_last_block_a_script_closed_keeps_what_it_opens_next() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |kind| Request::Hello {
		version: wire::VERSION,
		identity: None,
		kind,
		window: String::from("2"),
		fresh: false,
		every: false,
	};
	let swap = |id, base, json: &str| Request::SwapLayout { id, base, json: json.to_owned() };
	let script = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello(ClientKind::Cli)));
	let one = r#"{"panes":[{"id":7}],"spaces":[1]}"#;
	daemon.note(Note::Request(1, swap(1, 0, one)));
	let window = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello(ClientKind::Window)));
	heard(&script);
	heard(&window);
	let emptied = r#"{"panes":[],"spaces":[1]}"#;
	daemon.note(Note::Request(1, swap(2, 1, emptied)));
	let [Reply::LayoutSwapped { id: 2, swapped: true, revision }] = heard(&script)[..] else {
		panic!("the script's close did not go in");
	};
	assert!(!daemon.windows.layouts.contains_key("2"), "nothing is left to reopen");
	assert_eq!(heard(&window), [Reply::Layout { json: emptied.to_owned(), revision }]);
	// Sent before the window heard. Its first edits say base 0, for the
	// structure its welcome carried: block 7 stays closed.
	daemon.note(Note::Request(2, swap(1, 0, one)));
	assert_eq!(heard(&window), [Reply::LayoutSwapped { id: 1, swapped: false, revision }]);
	assert!(!daemon.windows.layouts.contains_key("2"));
	// The session it opens next, over what it heard, is kept.
	let next = r#"{"panes":[{"id":9}],"spaces":[2]}"#;
	daemon.note(Note::Request(2, swap(2, revision, next)));
	assert!(
		matches!(&heard(&window)[..], [Reply::LayoutSwapped { id: 2, swapped: true, .. }]),
		"the window's new session was refused"
	);
	assert_eq!(daemon.windows.layouts.get("2").map(String::as_str), Some(next));
}

/// The revision of a window key left with no structure lasts while a client
/// uses the key, and goes with the last one: scripts opening and emptying
/// one window after another leave nothing behind.
#[test]
fn an_emptied_window_keys_revision_goes_with_its_last_client() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |kind, window: &str, every| Request::Hello {
		version: wire::VERSION,
		identity: None,
		kind,
		window: window.to_owned(),
		fresh: false,
		every,
	};
	let one = r#"{"spaces":[{"id":1,"name":"s"}],"space":1,"tabs":[{"id":11,"space":1,"name":null,"root":{"Leaf":7},"focus":7,"zoomed":false}],"active":11,"panes":[{"id":7,"cwd":"/","command":null}],"recent":[]}"#;
	let emptied = r#"{"spaces":[],"space":0,"tabs":[],"active":null,"panes":[],"recent":[]}"#;
	let _script = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello(ClientKind::Cli, "2", false)));
	let _window = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello(ClientKind::Window, "2", false)));
	daemon.note(Note::Request(1, Request::Layout(one.to_owned())));
	daemon.note(Note::Request(1, Request::Layout(emptied.to_owned())));
	let (revision, every) = (daemon.revision_of("2"), daemon.windows.every);
	assert_ne!(revision, 0);
	daemon.note(Note::Gone(1));
	assert_eq!(daemon.revision_of("2"), revision, "the window still edits over it");
	daemon.note(Note::Gone(2));
	assert!(!daemon.windows.revisions.contains_key("2"));
	assert_eq!(daemon.windows.every, every, "the structures together did not change");

	// A key with a structure keeps its revision with no client on it. A
	// window showing every window that empties it leaves none.
	let _script = join(&mut daemon, 3);
	daemon.note(Note::Request(3, hello(ClientKind::Cli, "2", false)));
	daemon.note(Note::Request(3, Request::Layout(one.to_owned())));
	daemon.note(Note::Gone(3));
	assert_ne!(daemon.revision_of("2"), 0);
	let _phone = join(&mut daemon, 4);
	daemon.note(Note::Request(4, hello(ClientKind::Window, "", true)));
	daemon.note(Note::Request(4, Request::Layout(emptied.to_owned())));
	assert!(!daemon.windows.layouts.contains_key("2"));
	assert!(!daemon.windows.revisions.contains_key("2"));
}

#[test]
fn another_machines_window_takes_the_sessions_no_window_shows() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let chain = || {
		Some(Identity::chain(
			Vec::new(),
			Hop::new("SHA256:k", Method::SshKey, "100.64.0.2", "server", "me"),
		))
	};
	let hello = |identity, window: &str| Request::Hello {
		version: wire::VERSION,
		identity,
		kind: ClientKind::Window,
		window: window.to_owned(),
		fresh: false,
		every: false,
	};
	let welcome = |replies: &[Reply]| match replies {
		[Reply::Welcome { window, layout, .. }, ..] => (window.clone(), layout.clone()),
		other => panic!("no welcome: {other:?}"),
	};
	// Window 2 left its agents running and never came back.
	let gone = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello(None, "2")));
	heard(&gone);
	let kept = String::from(r#"{"panes":[{"id":7}],"spaces":[1]}"#);
	daemon.note(Note::Request(1, Request::Layout(kept.clone())));
	daemon.note(Note::Gone(1));
	// A phone's first window, which the host keeps nothing for, shows
	// them rather than an empty session of its own.
	let phone = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello(chain(), "")));
	assert_eq!(welcome(&heard(&phone)), (Some(String::from("2")), Some(kept)));
	// Shown there, they are no one else's: another machine's new
	// window gets a key of its own.
	let other = join(&mut daemon, 3);
	daemon.note(Note::Request(3, hello(chain(), "3")));
	assert_eq!(welcome(&heard(&other)), (Some(String::from("3")), None));
	// This machine's windows keep the key they ask for.
	daemon.note(Note::Gone(2));
	let local = join(&mut daemon, 4);
	daemon.note(Note::Request(4, hello(None, "4")));
	assert_eq!(welcome(&heard(&local)), (Some(String::from("4")), None));
	// A window whose sessions are all on a remote host keeps its
	// structure to reopen there, until it shows none.
	let shown = String::from(r#"{"panes":[],"shown":{"host":"box","space":3,"tab":5}}"#);
	daemon.note(Note::Request(4, Request::Layout(shown)));
	assert!(daemon.windows.layouts.contains_key("4"));
	daemon.note(Note::Request(4, Request::Layout(String::from(r#"{"panes":[]}"#))));
	assert!(!daemon.windows.layouts.contains_key("4"));
}

/// A phone follows every window of the host, the ones shown and the
/// ones whose sessions run with no window open, and shows any of them by
/// asking for its key, not only the first; a window closed for good
/// leaves its key to the next new window.
#[test]
fn a_remote_window_lists_and_shows_any_window_and_a_closed_key_comes_back() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let chain = || {
		Some(Identity::chain(
			Vec::new(),
			Hop::new("SHA256:k", Method::SshKey, "100.64.0.2", "server", "me"),
		))
	};
	let hello = |identity, window: &str, fresh| Request::Hello {
		version: wire::VERSION,
		identity,
		kind: ClientKind::Window,
		window: window.to_owned(),
		fresh,
		every: false,
	};
	let welcome = |replies: &[Reply]| match replies {
		[Reply::Welcome { window, layout, .. }, ..] => (window.clone(), layout.clone()),
		other => panic!("no welcome: {other:?}"),
	};
	let structure = |pane: u64| format!(r#"{{"panes":[{{"id":{pane}}}],"spaces":[1]}}"#);
	// This machine shows windows 1 and 2; window 3 left its programs
	// running.
	let first = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello(None, "", false)));
	daemon.note(Note::Request(1, Request::Layout(structure(7))));
	let second = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello(None, "2", true)));
	assert_eq!(welcome(&heard(&second)).0.as_deref(), Some("2"));
	daemon.note(Note::Request(2, Request::Layout(structure(8))));
	let third = join(&mut daemon, 3);
	daemon.note(Note::Request(3, hello(None, "3", false)));
	heard(&third);
	daemon.note(Note::Request(3, Request::Layout(structure(9))));
	daemon.note(Note::Gone(3));
	heard(&first);
	// The phone, showing the first window, hears of all three.
	let phone = join(&mut daemon, 4);
	daemon.note(Note::Request(4, hello(chain(), "", false)));
	assert_eq!(welcome(&heard(&phone)), (Some(String::new()), Some(structure(7))));
	daemon.note(Note::Request(4, Request::Attention { on: true }));
	let summary = heard(&phone)
		.into_iter()
		.find_map(|reply| match reply {
			Reply::Attention(summary) => Some(summary),
			_ => None,
		})
		.expect("a summary");
	assert_eq!(summary.attached, ["", "2"]);
	assert_eq!(summary.kept, ["3"]);
	daemon.note(Note::Gone(4));
	// Asking for a window's key shows that window: one shown here (a
	// mirror of it), or one no window shows.
	for (id, key, pane) in [(5, "2", 8), (6, "3", 9)] {
		let shows = join(&mut daemon, id);
		daemon.note(Note::Request(id, hello(chain(), key, false)));
		assert_eq!(welcome(&heard(&shows)), (Some(key.to_owned()), Some(structure(pane))));
		daemon.note(Note::Gone(id));
	}
	// Window 2 closes for good: the next new window takes its key again.
	daemon.note(Note::Request(2, Request::CloseWindow));
	daemon.note(Note::Gone(2));
	let new = join(&mut daemon, 7);
	daemon.note(Note::Request(7, hello(None, "2", true)));
	assert_eq!(welcome(&heard(&new)), (Some(String::from("2")), None));
}

#[test]
fn a_window_closes_for_good_past_a_mirror_and_a_mirror_closing_ends_nothing_shown_here() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let chain = || {
		Some(Identity::chain(
			Vec::new(),
			Hop::new("SHA256:k", Method::SshKey, "100.64.0.2", "server", "me"),
		))
	};
	let hello = |identity, window: &str, fresh| Request::Hello {
		version: wire::VERSION,
		identity,
		kind: ClientKind::Window,
		window: window.to_owned(),
		fresh,
		every: false,
	};
	let welcome = |replies: &[Reply]| match replies {
		[Reply::Welcome { window, layout, .. }, ..] => (window.clone(), layout.clone()),
		other => panic!("no welcome: {other:?}"),
	};
	let structure = |pane: u64| format!(r#"{{"panes":[{{"id":{pane}}}],"spaces":[1]}}"#);
	// This machine shows the first window and window 2, a program running
	// in each; another machine mirrors each.
	fed_pane(&mut daemon, 7, "");
	fed_pane(&mut daemon, 8, "2");
	let first = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello(None, "", false)));
	daemon.note(Note::Request(1, Request::Layout(structure(7))));
	let second = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello(None, "2", true)));
	daemon.note(Note::Request(2, Request::Layout(structure(8))));
	heard(&first);
	heard(&second);
	// Both stay connected to the end.
	let [mirror, _other] = [(3, "", 7), (4, "2", 8)].map(|(id, key, pane)| {
		let mirror = join(&mut daemon, id);
		daemon.note(Note::Request(id, hello(chain(), key, false)));
		assert_eq!(welcome(&heard(&mirror)), (Some(key.to_owned()), Some(structure(pane))));
		mirror
	});
	// The mirror shows the first window's program.
	let epoch = daemon.epoch;
	synced(&mut daemon, &mirror, 3, 7, epoch, None);
	let known = daemon.revision_of("");
	// The first window closes for good here: its mirror, which nobody
	// viewed, does not keep it. Its program ends, window 2's runs on, and
	// the mirror sees the program end and hears that no structure is kept.
	daemon.note(Note::Request(1, Request::CloseWindow));
	daemon.note(Note::Gone(1));
	assert!(!daemon.panes.contains_key(&7) && daemon.panes.contains_key(&8));
	let told = heard(&mirror);
	assert!(told.contains(&Reply::Exited { pane: 7, status: 0 }), "{told:?}");
	let gone = daemon.revision_of("");
	assert!(gone > known);
	assert!(told.contains(&Reply::Layout { json: String::from("{}"), revision: gone }), "{told:?}");
	// A launch beside window 2 finds nothing under its key.
	let launch = join(&mut daemon, 5);
	daemon.note(Note::Request(5, hello(None, "", true)));
	assert_eq!(welcome(&heard(&launch)), (Some(String::new()), None));
	// The mirror, still connected, edits on: an edit made over the
	// structure that went is refused, the next one goes in.
	let swap = |id, base| Request::SwapLayout { id, base, json: structure(9) };
	daemon.note(Note::Request(3, swap(1, known)));
	daemon.note(Note::Request(3, swap(2, gone)));
	let answers: Vec<(u64, bool)> = heard(&mirror)
		.into_iter()
		.filter_map(|reply| match reply {
			Reply::LayoutSwapped { id, swapped, .. } => Some((id, swapped)),
			_ => None,
		})
		.collect();
	assert_eq!(answers, [(1, false), (2, true)]);
	// Window 2's mirror closes: this machine still shows it, so it stays.
	daemon.note(Note::Request(4, Request::CloseWindow));
	daemon.note(Note::Gone(4));
	daemon.note(Note::Gone(2));
	assert!(daemon.panes.contains_key(&8));
	let back = join(&mut daemon, 6);
	daemon.note(Note::Request(6, hello(None, "2", false)));
	assert_eq!(welcome(&heard(&back)), (Some(String::from("2")), Some(structure(8))));
}

/// A mirror somebody viewed keeps a window's programs as that closes for
/// good, as does one too old to say whether anybody did; the window hears
/// beforehand who keeps them and which phone would lose them, and they end
/// with the next close once nobody is left.
#[test]
fn a_viewed_mirror_keeps_a_closed_windows_programs_and_the_window_hears_who_views_them() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |who: Option<&str>, version, every| Request::Hello {
		version,
		identity: who.map(|name| {
			let key = format!("SHA256:k {name}");
			Identity::chain(Vec::new(), Hop::new(&key, Method::SshKey, "100.64.0.2", "server", "me"))
		}),
		kind: ClientKind::Window,
		window: String::new(),
		fresh: false,
		every,
	};
	let viewers = |rx: &Frames| {
		heard(rx)
			.into_iter()
			.filter_map(|reply| match reply {
				Reply::Viewers(viewers) => Some((viewers.keeping, viewers.losing)),
				_ => None,
			})
			.next_back()
	};
	let names = |names: &[&str]| -> Vec<String> { names.iter().map(|&n| n.to_owned()).collect() };
	let structure = r#"{"panes":[{"id":7}],"spaces":[1]}"#;
	fed_pane(&mut daemon, 7, "");
	let window = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello(None, wire::VERSION, false)));
	daemon.note(Note::Request(1, Request::Layout(structure.to_owned())));
	daemon.note(Note::Request(1, Request::FollowViewers));
	let _mirror = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello(Some("can@laptop"), wire::VERSION, false)));
	let _phone = join(&mut daemon, 3);
	daemon.note(Note::Request(3, hello(Some("phone"), wire::VERSION, true)));
	assert_eq!(viewers(&window), None, "nobody looks at it yet");
	daemon.note(Note::Request(3, Request::Shown { panes: vec![7] }));
	assert_eq!(viewers(&window), Some((names(&[]), names(&["phone"]))));
	daemon.note(Note::Request(2, Request::Viewed));
	assert_eq!(viewers(&window), Some((names(&["can@laptop"]), names(&["phone"]))));
	daemon.note(Note::Request(1, Request::CloseWindow));
	daemon.note(Note::Gone(1));
	assert!(daemon.panes.contains_key(&7), "the laptop still uses it");
	assert_eq!(daemon.windows.layouts.get("").map(String::as_str), Some(structure));
	daemon.note(Note::Gone(2));

	// Back in a window here, an older Tern on the laptop counts as viewed.
	let window = join(&mut daemon, 4);
	daemon.note(Note::Request(4, hello(None, wire::VERSION, false)));
	daemon.note(Note::Request(4, Request::FollowViewers));
	let _old = join(&mut daemon, 5);
	daemon.note(Note::Request(5, hello(Some("can@laptop"), wire::VIEWERS_LEVEL - 1, false)));
	assert_eq!(viewers(&window), Some((names(&["can@laptop"]), names(&["phone"]))));
	daemon.note(Note::Gone(5));
	assert_eq!(viewers(&window), Some((names(&[]), names(&["phone"]))));
	daemon.note(Note::Request(4, Request::CloseWindow));
	assert!(!daemon.panes.contains_key(&7), "a phone keeps nothing");
}

/// A launch taking a kept window forgets the bare first window's structure:
/// another machine's window showing that key hears it, so its next edit
/// goes in rather than being refused over a structure nobody keeps.
#[test]
fn a_mirror_of_a_forgotten_first_window_edits_on() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |identity, window: &str, fresh| Request::Hello {
		version: wire::VERSION,
		identity,
		kind: ClientKind::Window,
		window: window.to_owned(),
		fresh,
		every: false,
	};
	fed_pane(&mut daemon, 8, "2");
	for (id, key, structure) in
		[(1, "", r#"{"panes":[],"spaces":[1]}"#), (2, "2", r#"{"panes":[{"id":8}],"spaces":[1]}"#)]
	{
		let _window = join(&mut daemon, id);
		daemon.note(Note::Request(id, hello(None, key, false)));
		daemon.note(Note::Request(id, Request::Layout(structure.to_owned())));
		daemon.note(Note::Gone(id));
	}
	let mirror = join(&mut daemon, 3);
	let chain = Identity::chain(
		Vec::new(),
		Hop::new("SHA256:k", Method::SshKey, "100.64.0.2", "server", "me"),
	);
	daemon.note(Note::Request(3, hello(Some(chain), "", false)));
	heard(&mirror);
	let launch = join(&mut daemon, 4);
	daemon.note(Note::Request(4, hello(None, "", true)));
	assert!(matches!(
		&heard(&launch)[..],
		[Reply::Welcome { window: Some(window), .. }, ..] if window == "2"
	));
	let revision = heard(&mirror)
		.into_iter()
		.find_map(|reply| match reply {
			Reply::Layout { json, revision } if json == "{}" => Some(revision),
			_ => None,
		})
		.expect("the mirror hears it went");
	daemon.note(Note::Request(3, Request::SwapLayout {
		id:   1,
		base: revision,
		json: String::from(r#"{"panes":[{"id":9}],"spaces":[1]}"#),
	}));
	assert!(
		heard(&mirror)
			.iter()
			.any(|reply| matches!(reply, Reply::LayoutSwapped { id: 1, swapped: true, .. }))
	);
}

/// A phone shows every window of the host at once: welcomed with every
/// window key's structure together and their panes, it hears each
/// window's edits put together, and its own edits go back into the
/// structures of the windows they changed, each window hearing only its
/// own. It keeps no window's programs running as that window closes for
/// good, and closing it ends nothing.
#[test]
fn a_phone_shows_every_window_and_its_edits_go_back_to_each() {
	use crate::session::attach::Structure;

	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let chain = || {
		Some(Identity::chain(
			Vec::new(),
			Hop::new("SHA256:k", Method::SshKey, "100.64.0.2", "server", "me"),
		))
	};
	let hello = |identity, window: &str, every| Request::Hello {
		version: wire::VERSION,
		identity,
		kind: ClientKind::Window,
		window: window.to_owned(),
		fresh: false,
		every,
	};
	let structure = |space: u64, tab: u64, pane: u64| {
		format!(
			r#"{{"spaces":[{{"id":{space},"name":"s"}}],"space":{space},"active":{tab},
			"tabs":[{{"id":{tab},"space":{space},"name":null,"root":{{"Leaf":{pane}}},
			"focus":{pane},"zoomed":false}}],"panes":[{{"id":{pane},"cwd":"/","command":null}}]}}"#
		)
	};
	let layout = |rx: &Frames| {
		heard(rx).into_iter().find_map(|reply| match reply {
			Reply::Layout { json, revision } => {
				Some((serde_json::from_str::<Structure>(&json).expect("reads"), revision))
			},
			_ => None,
		})
	};
	let tabs = |s: &Structure| s.tabs.iter().map(|t| (t.id, t.space)).collect::<Vec<_>>();
	fed_pane(&mut daemon, 7, "");
	fed_pane(&mut daemon, 8, "2");
	fed_pane(&mut daemon, 9, QUICK_WINDOW);
	let first = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello(None, "", false)));
	daemon.note(Note::Request(1, Request::Layout(structure(1, 11, 7))));
	let second = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello(None, "2", false)));
	daemon.note(Note::Request(2, Request::Layout(structure(2, 21, 8))));
	let quick = join(&mut daemon, 4);
	daemon.note(Note::Request(4, hello(None, QUICK_WINDOW, false)));
	daemon.note(Note::Request(4, Request::Layout(structure(3, 31, 9))));
	heard(&first);
	heard(&second);
	let phone = join(&mut daemon, 3);
	daemon.note(Note::Request(3, hello(chain(), "", true)));
	let welcome = heard(&phone);
	let [Reply::Welcome { layout: Some(json), .. }, Reply::Panes { panes, .. }, ..] = &welcome[..]
	else {
		panic!("a welcome with every window, then the panes: {welcome:?}");
	};
	let all: Structure = serde_json::from_str(json).expect("reads");
	assert_eq!(tabs(&all), [(11, 1), (21, 2)], "both windows, not the quick terminal");
	assert_eq!(panes, &[7, 8]);
	// Window 2's edit reaches the phone put together, and not window 1.
	daemon.note(Note::Request(2, Request::Layout(structure(2, 22, 8))));
	let (all, revision) = layout(&phone).expect("the phone hears window 2's edit");
	assert_eq!(tabs(&all), [(11, 1), (22, 2)]);
	assert!(layout(&first).is_none());
	// The phone moves window 2's tab into window 1's session: each window
	// hears its own part, and the pane follows its tab there.
	let mut moved = all;
	moved.tabs[1].space = 1;
	let json = serde_json::to_string(&moved).expect("encodes");
	daemon.note(Note::Request(3, Request::SwapLayout {
		id:   5,
		base: revision,
		json: json.clone(),
	}));
	let [Reply::LayoutSwapped { id: 5, swapped: true, revision: after }] = heard(&phone)[..] else {
		panic!("the phone's edit went in");
	};
	assert!(after > revision);
	let (one, _) = layout(&first).expect("window 1 hears its part");
	assert_eq!(tabs(&one), [(11, 1), (22, 1)]);
	let (two, _) = layout(&second).expect("window 2 hears its part");
	assert_eq!((two.spaces.len(), tabs(&two)), (1, Vec::new()));
	assert_eq!(daemon.panes[&8].window, "");
	assert!(layout(&quick).is_none(), "the quick terminal is no part of it");
	// Once window 1 edited its own since, an edit over the structures before
	// goes in no more.
	daemon.note(Note::Request(1, Request::Layout(structure(1, 12, 7))));
	let (_, now) = layout(&phone).expect("the phone hears window 1's edit");
	assert!(now > after);
	daemon.note(Note::Request(3, Request::SwapLayout { id: 6, base: after, json }));
	assert_eq!(heard(&phone), [Reply::LayoutSwapped {
		id:       6,
		swapped:  false,
		revision: now,
	}]);
	// The phone's own key is no window: closing it ends nothing, and window
	// 1 closing for good ends its panes though the phone showed them.
	daemon.note(Note::Request(3, Request::CloseWindow));
	assert!(daemon.panes.contains_key(&7));
	daemon.note(Note::Request(1, Request::CloseWindow));
	assert!(!daemon.panes.contains_key(&7) && !daemon.panes.contains_key(&8));
}

/// A phone keeps nothing of what it showed: relaunched, it is welcomed with
/// the session and tab it showed last, not the focused window's, until they
/// are gone.
#[test]
fn a_relaunched_phone_opens_on_the_tab_it_showed_last() {
	use crate::session::attach::Structure;

	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	// A phone says hello with its key, from an address that changes.
	let hello = |phone: Option<(&str, &str)>| Request::Hello {
		version:  wire::VERSION,
		identity: phone.map(|(key, from)| {
			Identity::chain(Vec::new(), Hop::new(key, Method::SshKey, from, "server", "me"))
		}),
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    phone.is_some(),
	};
	let welcomed = |rx: &Frames| {
		heard(rx)
			.into_iter()
			.find_map(|reply| match reply {
				Reply::Welcome { layout: Some(json), .. } => {
					Some(serde_json::from_str::<Structure>(&json).expect("reads"))
				},
				_ => None,
			})
			.expect("a welcome with the structure")
	};
	let shows = |s: &Structure| (s.space, s.active);
	// Session 1 has tab 11; session 2 tabs 21 and 22. The computer shows 11,
	// and 21 last in session 2.
	let tab = |id: u64, space: u64, pane: u64| {
		format!(
			r#"{{"id":{id},"space":{space},"name":null,"root":{{"Leaf":{pane}}},"focus":{pane},"zoomed":false}}"#
		)
	};
	let desktop = |tabs: &[String]| {
		format!(
			r#"{{"spaces":[{{"id":1,"name":"a"}},{{"id":2,"name":"b"}}],"space":1,"active":11,
			"recent":[[2,21]],"tabs":[{}],"panes":[{{"id":7,"cwd":"/","command":null}},
			{{"id":8,"cwd":"/","command":null}},{{"id":9,"cwd":"/","command":null}}]}}"#,
			tabs.join(",")
		)
	};
	for pane in [7, 8, 9] {
		fed_pane(&mut daemon, pane, "");
	}
	let mac = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello(None)));
	let every_tab = [tab(11, 1, 7), tab(21, 2, 8), tab(22, 2, 9)];
	daemon.note(Note::Request(1, Request::Layout(desktop(&every_tab))));
	let phone = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello(Some(("SHA256:k", "100.64.0.2")))));
	let mut mine = welcomed(&phone);
	assert_eq!(shows(&mine), (1, Some(11)), "at first what the computer shows");
	heard(&mac);
	// The phone switches to 22, then is gone.
	(mine.space, mine.active, mine.recent) = (2, Some(22), vec![(1, 11), (2, 22)]);
	daemon.note(Note::Request(2, Request::Layout(serde_json::to_string(&mine).expect("encodes"))));
	daemon.note(Note::Gone(2));
	assert!(
		!heard(&mac)
			.iter()
			.any(|r| matches!(r, Reply::Layout { .. })),
		"the computer keeps its own tab"
	);
	let phone = join(&mut daemon, 3);
	daemon.note(Note::Request(3, hello(Some(("SHA256:k", "192.168.1.5")))));
	let back = welcomed(&phone);
	assert_eq!(shows(&back), (2, Some(22)));
	assert!(back.recent.contains(&(2, 22)) && !back.recent.contains(&(2, 21)));
	daemon.note(Note::Gone(3));
	// Another phone is not taken there.
	let other = join(&mut daemon, 5);
	daemon.note(Note::Request(5, hello(Some(("SHA256:other", "100.64.0.3")))));
	assert_eq!(shows(&welcomed(&other)), (1, Some(11)));
	daemon.note(Note::Gone(5));
	// Its tab closed on the computer: its session still shows, on the tab the
	// computer showed there.
	daemon.note(Note::Request(1, Request::Layout(desktop(&every_tab[..2]))));
	let phone = join(&mut daemon, 4);
	daemon.note(Note::Request(4, hello(Some(("SHA256:k", "100.64.0.2")))));
	let back = welcomed(&phone);
	assert_eq!(shows(&back), (2, None));
	assert!(back.recent.contains(&(2, 21)));
	// A script focuses a block of session 1: the phone follows, publishing
	// nothing, and opens there next.
	let _script = join(&mut daemon, 6);
	daemon.note(Note::Request(6, Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Cli,
		window:   String::new(),
		fresh:    false,
		every:    false,
	}));
	let focused = desktop(&every_tab[..2]).replacen(
		r#""space":1,"active":11,"#,
		r#""space":1,"active":11,"reveal":7,"#,
		1,
	);
	daemon.note(Note::Request(6, Request::Layout(focused)));
	daemon.note(Note::Gone(4));
	let phone = join(&mut daemon, 7);
	daemon.note(Note::Request(7, hello(Some(("SHA256:k", "100.64.0.2")))));
	assert_eq!(shows(&welcomed(&phone)), (1, Some(11)));
}

#[test]
fn a_browser_op_of_a_closed_first_window_goes_to_another_browsing_window() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |window: &str| Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   window.to_owned(),
		fresh:    false,
		every:    false,
	};
	let second = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello("2")));
	let third = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello("3")));
	heard(&second);
	heard(&third);
	assert_eq!(browser_window(&daemon.clients, "", None, None, None), None);
	daemon.note(Note::Request(1, Request::Browsers));
	daemon.note(Note::Request(2, Request::Browsers));
	// No window of the first key: the focused browsing window, else the
	// one that said hello last.
	assert_eq!(browser_window(&daemon.clients, "", Some(1), None, None), Some(1));
	assert_eq!(browser_window(&daemon.clients, "", None, None, None), Some(2));
	// A window of the asked key still wins over the focused one.
	assert_eq!(browser_window(&daemon.clients, "3", Some(1), None, None), Some(2));
	// A block's window keeps its ops whatever key the script says.
	assert_eq!(browser_window(&daemon.clients, "3", None, Some(1), None), Some(1));
}

/// A hello the network service stamped: a client on another machine at
/// protocol level `version` showing window key `window`.
fn remote_hello(version: u32, window: &str) -> Request {
	let chain = Identity::chain(
		Vec::new(),
		Hop::new("SHA256:k", Method::SshKey, "100.64.0.2", "server", "me"),
	);
	Request::Hello {
		version,
		identity: Some(chain),
		kind: ClientKind::Window,
		window: window.to_owned(),
		fresh: false,
		every: false,
	}
}

#[test]
fn with_no_local_window_a_browser_op_goes_to_a_remote_client_showing_its_session() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let pick = |daemon: &Daemon, window: &str, focused, pinned, owner| {
		browser_window(&daemon.clients, window, focused, pinned, owner)
	};
	// No client at all.
	assert_eq!(pick(&daemon, "", None, None, Some((7, ""))), None);

	// One client of the session: only once it runs browser ops.
	let first = join(&mut daemon, 1);
	daemon.note(Note::Request(1, remote_hello(wire::VERSION, "")));
	heard(&first);
	assert_eq!(daemon.clients[&1].conn.kind, ClientKind::Remote);
	assert_eq!(pick(&daemon, "", None, None, None), None);
	daemon.note(Note::Request(1, Request::Browsers));
	assert_eq!(pick(&daemon, "", None, None, None), Some(1));
	assert_eq!(pick(&daemon, "", None, None, Some((7, ""))), Some(1));

	// A client before the level runs none, though it says so (no build
	// before it does) and said hello last.
	let old = join(&mut daemon, 2);
	daemon.note(Note::Request(2, remote_hello(wire::REMOTE_BROWSERS_LEVEL - 1, "")));
	daemon.note(Note::Request(2, Request::Browsers));
	heard(&old);
	assert_eq!(pick(&daemon, "", None, None, None), Some(1));

	// Several: the one showing the owner's pane, else the focused one,
	// else the one that said hello last.
	let second = join(&mut daemon, 3);
	daemon.note(Note::Request(3, remote_hello(wire::VERSION, "")));
	daemon.note(Note::Request(3, Request::Browsers));
	heard(&second);
	assert_eq!(pick(&daemon, "", None, None, None), Some(3), "the newest");
	assert_eq!(pick(&daemon, "", Some(1), None, None), Some(1), "the focused one");
	daemon.note(Note::Request(1, Request::Shown { panes: vec![7] }));
	assert_eq!(pick(&daemon, "", Some(3), None, Some((7, ""))), Some(1), "the one showing it");
	assert_eq!(pick(&daemon, "", Some(3), None, Some((8, ""))), Some(3), "none shows that one");

	// A client without the session never gets its ops: the owner's key
	// decides, else the script's.
	let other = join(&mut daemon, 4);
	daemon.note(Note::Request(4, remote_hello(wire::VERSION, "2")));
	daemon.note(Note::Request(4, Request::Browsers));
	heard(&other);
	assert_eq!(pick(&daemon, "3", None, None, None), None);
	assert_eq!(pick(&daemon, "", None, None, Some((9, "3"))), None);
	assert_eq!(pick(&daemon, "", Some(1), None, Some((9, "2"))), Some(4));
	assert_eq!(pick(&daemon, "2", None, None, None), Some(4));
	// A block's client keeps its ops while it is connected.
	assert_eq!(pick(&daemon, "3", None, Some(4), None), Some(4));

	// A window on this machine still comes first, whatever key it shows.
	let local = join(&mut daemon, 5);
	daemon.note(Note::Request(5, Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::from("5"),
		fresh:    false,
		every:    false,
	}));
	daemon.note(Note::Request(5, Request::Browsers));
	heard(&local);
	assert_eq!(pick(&daemon, "", Some(1), None, Some((7, ""))), Some(5));
}

#[test]
fn a_remote_clients_browser_answer_reaches_the_hosts_script_and_an_older_client_gets_none() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let cli = join(&mut daemon, 1);
	daemon.note(Note::Request(1, Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Cli,
		window:   String::new(),
		fresh:    false,
		every:    false,
	}));
	heard(&cli);
	let ask = |daemon: &mut Daemon, id, op: serde_json::Value| {
		daemon.note(Note::Request(1, Request::Browser { id, json: op.to_string() }));
	};
	let answer = |replies: Vec<Reply>| {
		let mut answers = replies.into_iter().filter_map(|reply| match reply {
			Reply::Browser { id, json } => {
				Some((id, serde_json::from_str::<serde_json::Value>(&json).expect("JSON")))
			},
			_ => None,
		});
		let answer = answers.next().expect("a browser answer");
		assert!(answers.next().is_none(), "one answer");
		answer
	};
	let calls = |replies: Vec<Reply>| -> Vec<(u64, String)> {
		replies
			.into_iter()
			.filter_map(|reply| match reply {
				Reply::BrowserCall { call, json } => Some((call, json)),
				_ => None,
			})
			.collect()
	};

	// A client older than the level says it runs ops: the script gets
	// the error it always got.
	let old = join(&mut daemon, 2);
	daemon.note(Note::Request(2, remote_hello(wire::REMOTE_BROWSERS_LEVEL - 1, "")));
	daemon.note(Note::Request(2, Request::Browsers));
	heard(&old);
	ask(&mut daemon, 3, serde_json::json!({ "op": "blocks" }));
	let (id, none) = answer(heard(&cli));
	assert_eq!((id, &none["error"]["kind"]), (3, &serde_json::json!("no_window")));
	assert!(calls(heard(&old)).is_empty(), "the old client gets no call");

	// A current one runs it: the call crosses as sent, and the answer
	// comes back under the script's id.
	let client = join(&mut daemon, 3);
	daemon.note(Note::Request(3, remote_hello(wire::VERSION, "")));
	daemon.note(Note::Request(3, Request::Browsers));
	heard(&client);
	let open = serde_json::json!({ "op": "open", "owner": 7, "url": "http://127.0.0.1:8765/" });
	ask(&mut daemon, 4, open.clone());
	let mut relayed = calls(heard(&client));
	assert_eq!(relayed.len(), 1, "one browser call");
	let (call, json) = relayed.remove(0);
	assert_eq!(serde_json::from_str::<serde_json::Value>(&json).expect("JSON"), open);
	// The client's handler answers as the window's automation does.
	let opened = r#"{"ok":{"block":12,"url":"http://127.0.0.1:8765/"}}"#;
	daemon.note(Note::Request(3, Request::BrowserAnswer { call, json: opened.to_owned() }));
	let (id, ok) = answer(heard(&cli));
	assert_eq!((id, &ok["ok"]["block"]), (4, &serde_json::json!(12)));

	// The block stays with that client, and its leaving fails what it held.
	ask(&mut daemon, 5, serde_json::json!({ "op": "state", "block": 12 }));
	assert_eq!(calls(heard(&client)).len(), 1, "the block's client runs it");
	daemon.note(Note::Gone(3));
	let (id, closed) = answer(heard(&cli));
	assert_eq!((id, &closed["error"]["kind"]), (5, &serde_json::json!("window_closed")));
}

#[test]
fn a_launch_whose_first_window_closed_for_good_takes_a_kept_window() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |window: &str, fresh| Request::Hello {
		version: wire::VERSION,
		identity: None,
		kind: ClientKind::Window,
		window: window.to_owned(),
		fresh,
		every: false,
	};
	let welcome = |replies: &[Reply]| match replies {
		[Reply::Welcome { window, layout, .. }, ..] => (window.clone(), layout.clone()),
		other => panic!("no welcome: {other:?}"),
	};
	let first = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello("", true)));
	let second = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello("2", true)));
	let third = join(&mut daemon, 3);
	daemon.note(Note::Request(3, hello("3", true)));
	heard(&first);
	heard(&second);
	heard(&third);
	let kept = r#"{"panes":[{"id":7}],"spaces":[1]}"#;
	for (id, layout) in [
		(1, r#"{"panes":[{"id":6}],"spaces":[1]}"#),
		(2, kept),
		(3, r#"{"panes":[{"id":8}],"spaces":[1]}"#),
	] {
		daemon.note(Note::Request(id, Request::Layout(layout.to_owned())));
	}
	// The first window closes for good while the others stay; then Tern
	// quits, keeping theirs.
	daemon.note(Note::Request(1, Request::CloseWindow));
	for id in 1..=3 {
		daemon.note(Note::Gone(id));
	}
	// The next launch's first window shows window 2's sessions, not an
	// empty one beside them, and reopens window 3.
	let launch = join(&mut daemon, 4);
	daemon.note(Note::Request(4, hello("", true)));
	let (key, layout) = welcome(&heard(&launch));
	assert_eq!(key.as_deref(), Some("2"));
	let layout: serde_json::Value =
		serde_json::from_str(&layout.expect("window 2's structure")).expect("JSON");
	let mut expected: serde_json::Value = serde_json::from_str(kept).expect("JSON");
	expected["windows"] = serde_json::json!(["3"]);
	assert_eq!(layout, expected);
	// Window 3 reopens as itself.
	let reopened = join(&mut daemon, 5);
	daemon.note(Note::Request(5, hello("3", false)));
	assert_eq!(welcome(&heard(&reopened)).0.as_deref(), Some("3"));
	// A launch beside it, the first key's structure still gone, opens
	// afresh: nothing is left to take.
	let beside = join(&mut daemon, 6);
	daemon.note(Note::Request(6, hello("", true)));
	assert_eq!(welcome(&heard(&beside)), (Some(String::new()), None));
}

#[test]
fn a_launch_whose_first_window_holds_nothing_takes_a_kept_window() {
	let hello = |window: &str, fresh| Request::Hello {
		version: wire::VERSION,
		identity: None,
		kind: ClientKind::Window,
		window: window.to_owned(),
		fresh,
		every: false,
	};
	let welcome = |replies: &[Reply]| match replies {
		[Reply::Welcome { window, layout, .. }, ..] => (window.clone(), layout.clone()),
		other => panic!("no welcome: {other:?}"),
	};
	let kept = r#"{"panes":[{"id":7}],"spaces":[1]}"#;
	// The first window's last block closed (its one session stays, empty),
	// or it keeps two sessions without blocks, or a program of its key
	// still runs (`stray`); then Tern quits.
	let launched = |first_layout: &str, stray: bool| {
		let (_wakeup, notes) = channel().expect("channel");
		let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
		let first = join(&mut daemon, 1);
		daemon.note(Note::Request(1, hello("", true)));
		let second = join(&mut daemon, 2);
		daemon.note(Note::Request(2, hello("2", true)));
		heard(&first);
		heard(&second);
		daemon.note(Note::Request(1, Request::Layout(first_layout.to_owned())));
		daemon.note(Note::Request(2, Request::Layout(kept.to_owned())));
		daemon.note(Note::Gone(1));
		daemon.note(Note::Gone(2));
		if stray {
			fed_pane(&mut daemon, 9, "");
		}
		let launch = join(&mut daemon, 3);
		daemon.note(Note::Request(3, hello("", true)));
		let welcomed = welcome(&heard(&launch));
		// What a later launch beside it would open.
		daemon.note(Note::Gone(3));
		let again = join(&mut daemon, 4);
		daemon.note(Note::Request(4, hello("", true)));
		(welcomed, welcome(&heard(&again)).0)
	};
	// Nothing to show: the launch shows window 2's sessions alone, and
	// keeps doing so.
	let bare = r#"{"panes":[],"spaces":[1]}"#;
	let (welcomed, again) = launched(bare, false);
	assert_eq!(welcomed, (Some(String::from("2")), Some(kept.to_owned())));
	assert_eq!(again.as_deref(), Some("2"));
	// Sessions its user kept empty are something to show: it stays the
	// first window and reopens window 2 beside it.
	let kept_empty = r#"{"panes":[],"spaces":[1,2]}"#;
	let ((key, layout), again) = launched(kept_empty, false);
	assert_eq!(key.as_deref(), Some(""));
	let layout: serde_json::Value =
		serde_json::from_str(&layout.expect("its structure")).expect("JSON");
	assert_eq!(layout["windows"], serde_json::json!(["2"]));
	assert_eq!(again.as_deref(), Some(""));
	// So is a program still running under its key, which the structure
	// does not name: taking window 2 would leave it with no window.
	let ((key, _), again) = launched(bare, true);
	assert_eq!(key.as_deref(), Some(""));
	assert_eq!(again.as_deref(), Some(""));
}

#[test]
fn a_launch_taking_a_kept_window_tells_the_windows_showing_every_window() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |window: &str, fresh, every| Request::Hello {
		version: wire::VERSION,
		identity: None,
		kind: ClientKind::Window,
		window: window.to_owned(),
		fresh,
		every,
	};
	let first = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello("", true, false)));
	let second = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello("2", true, false)));
	heard(&first);
	heard(&second);
	daemon.note(Note::Request(1, Request::Layout(String::from(r#"{"panes":[],"spaces":[1]}"#))));
	daemon.note(Note::Request(
		2,
		Request::Layout(String::from(r#"{"panes":[{"id":7}],"spaces":[1]}"#)),
	));
	daemon.note(Note::Gone(1));
	daemon.note(Note::Gone(2));
	// A phone shows every window, the bare first one included.
	let phone = join(&mut daemon, 3);
	daemon.note(Note::Request(3, hello("9", false, true)));
	heard(&phone);
	// The launch takes window 2 and the bare structure goes: the phone
	// hears the structures without it, and its next edit goes in.
	let launch = join(&mut daemon, 4);
	daemon.note(Note::Request(4, hello("", true, false)));
	assert!(
		matches!(&heard(&launch)[..], [Reply::Welcome { window: Some(key), .. }, ..] if key == "2")
	);
	let told: Vec<(String, u64)> = heard(&phone)
		.into_iter()
		.filter_map(|reply| match reply {
			Reply::Layout { json, revision } => Some((json, revision)),
			_ => None,
		})
		.collect();
	let [(json, revision)] = &told[..] else {
		panic!("the phone hears the structures once: {told:?}");
	};
	daemon.note(Note::Request(3, Request::SwapLayout {
		id:   1,
		base: *revision,
		json: json.clone(),
	}));
	assert!(matches!(&heard(&phone)[..], [Reply::LayoutSwapped { id: 1, swapped: true, .. }]));
}

#[test]
fn the_quick_terminal_keeps_its_sessions_and_no_launch_reopens_it() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |kind, window: &str, fresh| Request::Hello {
		version: wire::VERSION,
		identity: None,
		kind,
		window: window.to_owned(),
		fresh,
		every: false,
	};
	let welcome = |replies: &[Reply]| match replies {
		[Reply::Welcome { window, layout, .. }, ..] => (window.clone(), layout.clone()),
		other => panic!("no welcome: {other:?}"),
	};
	let first = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello(ClientKind::Window, "", true)));
	let quick = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello(ClientKind::Window, QUICK_WINDOW, false)));
	let second = join(&mut daemon, 3);
	daemon.note(Note::Request(3, hello(ClientKind::Window, "2", true)));
	heard(&first);
	assert_eq!(welcome(&heard(&quick)).0.as_deref(), Some(QUICK_WINDOW));
	heard(&second);
	let kept = r#"{"panes":[{"id":7}],"spaces":[1]}"#;
	let quick_layout = r#"{"panes":[{"id":9}],"spaces":[1]}"#;
	for (id, layout) in [(1, r#"{"panes":[{"id":6}],"spaces":[1]}"#), (2, quick_layout), (3, kept)] {
		daemon.note(Note::Request(id, Request::Layout(layout.to_owned())));
	}
	// The first window closes for good while the others stay; then Tern
	// quits, keeping theirs.
	daemon.note(Note::Request(1, Request::CloseWindow));
	for id in 1..=3 {
		daemon.note(Note::Gone(id));
	}
	// The tray offers window 2 to reopen, never the quick terminal.
	let tray = join(&mut daemon, 4);
	daemon.note(Note::Request(4, hello(ClientKind::Tray, "", false)));
	daemon.note(Note::Request(4, Request::Attention { on: true }));
	let summary = summaries(&tray).pop().expect("a summary");
	assert_eq!(summary.kept, vec![String::from("2")]);
	// The next launch's first window takes window 2's sessions and
	// reopens no other window: the quick terminal's wait for it.
	let launch = join(&mut daemon, 5);
	daemon.note(Note::Request(5, hello(ClientKind::Window, "", true)));
	assert_eq!(welcome(&heard(&launch)), (Some(String::from("2")), Some(kept.to_owned())));
	// With window 2 gone for good, a launch takes nothing at all.
	daemon.note(Note::Request(5, Request::CloseWindow));
	daemon.note(Note::Gone(5));
	let beside = join(&mut daemon, 6);
	daemon.note(Note::Request(6, hello(ClientKind::Window, "", true)));
	assert_eq!(welcome(&heard(&beside)), (Some(String::new()), None));
	// The quick terminal opening again gets its sessions back.
	let back = join(&mut daemon, 7);
	daemon.note(Note::Request(7, hello(ClientKind::Window, QUICK_WINDOW, false)));
	assert_eq!(
		welcome(&heard(&back)),
		(Some(String::from(QUICK_WINDOW)), Some(quick_layout.to_owned()))
	);
}

#[test]
fn a_launch_beside_a_window_takes_the_sessions_a_killed_window_left() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |window: &str, fresh| Request::Hello {
		version: wire::VERSION,
		identity: None,
		kind: ClientKind::Window,
		window: window.to_owned(),
		fresh,
		every: false,
	};
	let welcome = |replies: &[Reply]| match replies {
		[Reply::Welcome { window, layout, .. }, ..] => (window.clone(), layout.clone()),
		other => panic!("no welcome: {other:?}"),
	};
	let shown = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello("", true)));
	heard(&shown);
	daemon.note(Note::Request(1, Request::Layout(String::from(r#"{"panes":[{"id":6}]}"#))));
	// Two more Terns launch beside the first window, each in a window of
	// its own, and are killed: neither closes its window.
	let left = [
		(2, "2", r#"{"panes":[{"id":7}],"spaces":[1]}"#),
		(3, "3", r#"{"panes":[{"id":8}],"spaces":[1]}"#),
	];
	for (id, key, layout) in left {
		let launch = join(&mut daemon, id);
		daemon.note(Note::Request(id, hello("", true)));
		assert_eq!(welcome(&heard(&launch)).0.as_deref(), Some(key));
		daemon.note(Note::Request(id, Request::Layout(layout.to_owned())));
	}
	daemon.note(Note::Gone(2));
	daemon.note(Note::Gone(3));
	// New Window in the first window's Tern still opens a window of its
	// own.
	let new = join(&mut daemon, 4);
	daemon.note(Note::Request(4, hello("2", true)));
	assert_eq!(welcome(&heard(&new)), (Some(String::from("4")), None));
	// Relaunched beside it, each takes a killed window's sessions, the
	// lowest key first, rather than leaving them running unseen.
	for (id, (_, key, layout)) in (5..).zip(left) {
		let relaunch = join(&mut daemon, id);
		daemon.note(Note::Request(id, hello("", true)));
		assert_eq!(welcome(&heard(&relaunch)), (Some(key.to_owned()), Some(layout.to_owned())));
	}
	// None is left: the next opens a window of its own.
	let more = join(&mut daemon, 7);
	daemon.note(Note::Request(7, hello("", true)));
	assert_eq!(welcome(&heard(&more)), (Some(String::from("5")), None));
	// A window reconnecting keeps its key, which no launch takes from it.
	daemon.note(Note::Gone(5));
	let back = join(&mut daemon, 8);
	daemon.note(Note::Request(8, hello("2", false)));
	assert_eq!(welcome(&heard(&back)).0.as_deref(), Some("2"));
	let beside = join(&mut daemon, 9);
	daemon.note(Note::Request(9, hello("", true)));
	assert_eq!(welcome(&heard(&beside)), (Some(String::from("6")), None));
	// A window closed for good ends its sessions: none are left to take.
	daemon.note(Note::Request(6, Request::CloseWindow));
	daemon.note(Note::Gone(6));
	let after = join(&mut daemon, 10);
	daemon.note(Note::Request(10, hello("", true)));
	assert_eq!(welcome(&heard(&after)), (Some(String::from("3")), None));
}

/// The update report: a Tern launched while another still showed the
/// first window took a key of its own, then the other quit, leaving the
/// first window's sessions with no window. Restarting the new Tern
/// (`tern restart`, an update) reopens every window whose sessions run
/// on unseen, the first window's among them, in place; a window its
/// process reopens beside its first reopens none itself.
#[test]
fn a_restart_reopens_every_kept_window_whichever_key_it_showed() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	// Connection `id`, of process `pid`.
	let join_from = |daemon: &mut Daemon, id: u64, pid: u32| {
		let (tx, rx) = Budget::default().channel();
		daemon.note(Note::Joined(id, tx, Some(pid)));
		rx
	};
	let hello = |window: &str, fresh| Request::Hello {
		version: wire::VERSION,
		identity: None,
		kind: ClientKind::Window,
		window: window.to_owned(),
		fresh,
		every: false,
	};
	let welcome = |replies: &[Reply]| match replies {
		[Reply::Welcome { window, layout, .. }, ..] => (window.clone(), layout.clone()),
		other => panic!("no welcome: {other:?}"),
	};
	// The keys a welcome's structure names to reopen.
	let reopens = |layout: Option<String>| {
		layout
			.and_then(|layout| serde_json::from_str::<serde_json::Value>(&layout).ok())
			.and_then(|value| value.get("windows").cloned())
	};
	let main = r#"{"panes":[{"id":6}],"spaces":[1]}"#;
	// Tern (process 100) shows the first window and window 2.
	let first = join_from(&mut daemon, 1, 100);
	daemon.note(Note::Request(1, hello("", true)));
	let second = join_from(&mut daemon, 2, 100);
	daemon.note(Note::Request(2, hello("2", true)));
	heard(&first);
	heard(&second);
	daemon.note(Note::Request(1, Request::Layout(main.to_owned())));
	daemon.note(Note::Request(2, Request::Layout(String::from(r#"{"panes":[{"id":7}]}"#))));
	// A launch (process 200) while it still shows them gets a key of
	// its own and reopens nothing…
	let launch = join_from(&mut daemon, 3, 200);
	daemon.note(Note::Request(3, hello("", true)));
	let (key, layout) = welcome(&heard(&launch));
	assert_eq!(key.as_deref(), Some("3"));
	assert_eq!(reopens(layout), None);
	daemon.note(Note::Request(3, Request::Layout(String::from(r#"{"panes":[{"id":8}]}"#))));
	// …and the first Tern quits, keeping its windows' sessions.
	daemon.note(Note::Gone(1));
	daemon.note(Note::Gone(2));
	// The new Tern restarts as process 300: its first window takes
	// window 3 as it is and hears of the first window and window 2.
	daemon.note(Note::Gone(3));
	let restarted = join_from(&mut daemon, 4, 300);
	daemon.note(Note::Request(4, hello("3", false)));
	let (key, layout) = welcome(&heard(&restarted));
	assert_eq!(key.as_deref(), Some("3"));
	assert_eq!(reopens(layout), Some(serde_json::json!(["", "2"])));
	// The first window reopens beside it in place, with its sessions as
	// they were, and names nothing more to reopen.
	let reopened = join_from(&mut daemon, 5, 300);
	daemon.note(Note::Request(5, hello("", false)));
	assert_eq!(welcome(&heard(&reopened)), (Some(String::new()), Some(main.to_owned())));
	let back = join_from(&mut daemon, 6, 300);
	daemon.note(Note::Request(6, hello("2", false)));
	assert_eq!(welcome(&heard(&back)).0.as_deref(), Some("2"));
	// A launch beside them all opens a window of its own: no window's
	// sessions are left unseen.
	let beside = join_from(&mut daemon, 7, 400);
	daemon.note(Note::Request(7, hello("", true)));
	assert_eq!(welcome(&heard(&beside)), (Some(String::from("4")), None));
}

/// The window that started the daemon connects after its first frame,
/// which a cold start on Windows took 13 seconds to show: the daemon
/// waits [`FIRST_CLIENT`] for it, and [`IDLE_EXIT`] once a client came
/// and went.
#[test]
fn a_daemon_waits_longer_for_its_first_client_than_after_the_last_leaves() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let start = Instant::now();
	let at = |secs| start + Duration::from_secs(secs);
	assert!(!daemon.idled_out(at(0)));
	assert!(!daemon.idled_out(at(13)), "the first window is still starting");
	assert!(!daemon.idled_out(at(59)));
	assert!(daemon.idled_out(at(60)), "nobody came");
	let _window = join(&mut daemon, 1);
	assert!(!daemon.idled_out(at(61)), "a window is attached");
	daemon.note(Note::Gone(1));
	assert!(!daemon.idled_out(at(62)));
	assert!(!daemon.idled_out(at(71)));
	assert!(daemon.idled_out(at(72)), "the window left ten seconds ago");
}

/// The tray is the daemon's face, not a reason for it to stay: its
/// helper attached is neither the first client a fresh daemon waits for
/// nor one that keeps it from idling out; a running program does, as
/// ever.
#[test]
fn a_daemon_idles_out_with_only_its_tray_attached_unless_a_program_runs() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let hello = |kind| Request::Hello {
		version: wire::VERSION,
		identity: None,
		kind,
		window: String::new(),
		fresh: false,
		every: false,
	};
	let start = Instant::now();
	let at = |secs| start + Duration::from_secs(secs);
	let _tray = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello(ClientKind::Tray)));
	assert!(!daemon.idled_out(at(0)));
	assert!(!daemon.idled_out(at(59)), "the first window may still be starting");
	assert!(daemon.idled_out(at(60)), "only the tray came");

	fed_pane(&mut daemon, 7, "");
	assert!(!daemon.idled_out(at(61)));
	assert!(!daemon.idled_out(at(600)), "a program runs");
	daemon.panes.remove(&7);

	let _window = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello(ClientKind::Window)));
	assert!(!daemon.idled_out(at(601)), "a window is attached");
	daemon.note(Note::Gone(2));
	assert!(!daemon.idled_out(at(602)));
	assert!(!daemon.idled_out(at(611)));
	assert!(daemon.idled_out(at(612)), "the tray holds nothing once the window left");
}

#[test]
fn a_client_keeps_at_most_eight_file_trees_until_it_closes_them_or_leaves() {
	let tmp = tempfile::tempdir().expect("tmp");
	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let rx = join(&mut daemon, 1);
	let hello = Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	};
	daemon.note(Note::Request(1, hello));
	heard(&rx);
	let root = tmp.path().to_path_buf();
	let open = |id| {
		let request = fs::Request::Open { root: root.clone(), opts: fs::Opts::default() };
		Note::Request(1, Request::Fs { id, request })
	};
	for id in 1..=9 {
		daemon.note(open(id));
	}
	assert_eq!(daemon.clients[&1].sessions.fs.len(), MAX_TREES);
	let refused = heard(&rx);
	assert!(
		matches!(&refused[..], [Reply::Fs {
			id:    9,
			event: fs::Event::Opened { error: Some(_), .. },
		}]),
		"the ninth is refused at once: {refused:?}"
	);
	// The others answer once their engines nudge the loop.
	let mut opened = std::collections::BTreeSet::new();
	let deadline = Instant::now() + Duration::from_secs(10);
	while opened.len() < MAX_TREES && Instant::now() < deadline {
		if let Ok(note) = wakeup.rx.recv_timeout(Duration::from_millis(50)) {
			daemon.note(note);
		}
		for reply in heard(&rx) {
			if let Reply::Fs { id, event: fs::Event::Opened { error: None, .. } } = reply {
				opened.insert(id);
			}
		}
	}
	assert_eq!(opened, (1..=8).collect(), "every tree opened");
	daemon.note(Note::Request(1, Request::Fs { id: 1, request: fs::Request::Close }));
	assert_eq!(daemon.clients[&1].sessions.fs.len(), MAX_TREES - 1, "closing ends the engine");
	daemon.note(open(9));
	assert!(daemon.clients[&1].sessions.fs.contains_key(&9), "a closed tree frees its place");
	daemon.note(Note::Gone(1));
	assert!(daemon.clients.is_empty());
}

#[test]
fn a_file_tree_works_on_this_machines_names_and_answers_in_the_clients() {
	// A Mac showing a Windows host's WSL pane follows its Linux directory;
	// the host reaches it through WSL's share.
	let linux = Path::new("/home/me/repo/src");
	let native = PathBuf::from(r"\\wsl.localhost\Ubuntu\home\me\repo\src");
	let root = PathBuf::from(r"\\wsl.localhost\Ubuntu\home\me\repo");
	let wsl = |path: &Path| (path == linux).then(|| native.clone());
	let mut names = Names::default();
	let resolve = names.ask(fs::Request::Resolve { dir: linux.into() }, wsl);
	assert_eq!(resolve, fs::Request::Resolve { dir: native.clone() });
	let resolved = fs::Event::Resolved { dir: native.clone(), root: root.clone() };
	assert_eq!(
		names.answer(resolved),
		fs::Event::Resolved { dir: linux.into(), root: root.clone() },
		"the client hears of the directory it asked about, in the project the host found"
	);
	let open = |at: &Path| fs::Request::Open { root: at.into(), opts: fs::Opts::default() };
	let opened = |at: &Path| fs::Event::Opened { root: at.into(), repo: None, error: None };
	assert_eq!(names.ask(open(linux), wsl), open(&native));
	assert_eq!(names.answer(opened(&native)), opened(linux));
	// A folder asked by the host's own name stays so.
	assert_eq!(names.ask(open(&root), wsl), open(&root));
	assert_eq!(names.answer(opened(&root)), opened(&root));
	// Asked by both names, the latest is answered.
	names.ask(open(linux), wsl);
	names.ask(open(&native), wsl);
	assert_eq!(names.answer(opened(&native)), opened(&native));
}

#[test]
fn a_git_result_too_large_for_a_frame_fails_under_its_ticket() {
	use stencil_git::{ops::Op, worker::Event as GitEvent};

	use super::super::git::GitReply;

	let decode = |json: &str| match serde_json::from_str::<GitReply>(json) {
		Ok(GitReply::Event { ticket, event }) => (ticket, event),
		other => panic!("{other:?}"),
	};
	let patch = |text: &str| GitReply::Event {
		ticket: 7,
		event:  GitEvent::Patch {
			scope:  stencil_git::model::Scope::Staged,
			text:   text.into(),
			agents: None,
		},
	};
	let small = git_json(1, &patch("x"), 1024).expect("sent");
	assert!(matches!(decode(&small), (7, GitEvent::Patch { .. })));
	let big = "x".repeat(4096);
	let (ticket, event) = decode(&git_json(1, &patch(&big), 1024).expect("sent"));
	assert_eq!(ticket, 7, "the failure answers the same ask");
	assert!(matches!(event, GitEvent::Failed { .. }), "{event:?}");
	// An operation's answer stays a `Done`, so its spinner stops.
	let done =
		GitReply::Event { ticket: 8, event: GitEvent::Done { op: Op::StageAll, result: Err(big) } };
	let (ticket, event) = decode(&git_json(1, &done, 1024).expect("sent"));
	assert_eq!(ticket, 8);
	assert!(
		matches!(&event, GitEvent::Done { op: Op::StageAll, result: Err(e) } if e.len() < 100),
		"{event:?}"
	);
}

#[test]
fn a_git_session_finds_and_opens_a_repository_on_the_daemons_machine() {
	use stencil_git::{GitConfig, worker::Event as GitEvent};

	use super::super::git::{GitReply, GitRequest};

	let tmp = tempfile::tempdir().expect("tmp");
	let git = |args: &[&str]| {
		let out = std::process::Command::new("git")
			.args(args)
			.current_dir(tmp.path())
			.output()
			.expect("git runs");
		assert!(out.status.success(), "git {args:?}");
	};
	git(&["init", "-q"]);
	git(&["config", "user.email", "t@example.com"]);
	git(&["config", "user.name", "T"]);
	std::fs::write(tmp.path().join("a.txt"), "a").expect("write");
	git(&["add", "a.txt"]);
	git(&["commit", "-qm", "first"]);
	git(&["commit", "-q", "--allow-empty", "-m", "second"]);
	let root = std::fs::canonicalize(tmp.path()).expect("canonical");

	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let rx = join(&mut daemon, 1);
	let hello = Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	};
	daemon.note(Note::Request(1, hello));
	heard(&rx);
	let send = |daemon: &mut Daemon, id, request: &GitRequest| {
		let json = serde_json::to_string(request).expect("encode");
		daemon.note(Note::Request(1, Request::Git { id, json }));
	};
	let config = GitConfig::default();
	let dir = stencil_files::proto::path_string(tmp.path());
	send(&mut daemon, 1, &GitRequest::Find { dir, config: config.clone() });
	let root_string = stencil_files::proto::path_string(&root);
	// A reopened engine keeps the history its view paged in.
	let open = GitRequest::Open { root: root_string.clone(), config, ticket: 7, limit: 1 };
	send(&mut daemon, 2, &open);
	assert_eq!(daemon.clients[&1].sessions.gits.len(), 1);

	let (mut found, mut snapshot) = (None, false);
	let deadline = Instant::now() + Duration::from_secs(20);
	while (found.is_none() || !snapshot) && Instant::now() < deadline {
		if let Ok(note) = wakeup.rx.recv_timeout(Duration::from_millis(50)) {
			daemon.note(note);
		}
		for reply in heard(&rx) {
			let Reply::Git { id, json } = reply else {
				continue;
			};
			match serde_json::from_str::<GitReply>(&json).expect("decode") {
				GitReply::Found(root) => found = Some((id, root)),
				GitReply::Event { ticket: 7, event: GitEvent::Snapshot(snap) } => {
					assert_eq!(id, 2);
					if !snap.provisional {
						assert_eq!(snap.commits.len(), 1, "the open reads `limit` commits");
						assert!(snap.has_more);
						snapshot = true;
					}
				},
				_ => {},
			}
		}
	}
	assert_eq!(found, Some((1, Ok(root_string))), "find answers with the root");
	assert!(snapshot, "the open ticket gets a snapshot");
	send(&mut daemon, 2, &GitRequest::Close);
	assert!(daemon.clients[&1].sessions.gits.is_empty(), "closing ends the engine");
	daemon.note(Note::Gone(1));
}

#[test]
fn a_vitals_session_sends_the_machines_meters_not_its_processes() {
	use super::super::procs::{ProcsReply, ProcsRequest};

	let (mut daemon, wakeup, rx) = git_daemon();
	let send = |daemon: &mut Daemon, request: &ProcsRequest| {
		let json = serde_json::to_string(request).expect("encode");
		daemon.note(Note::Request(1, Request::Procs { id: 3, json }));
	};
	send(&mut daemon, &ProcsRequest::Vitals { on: true, every_ms: 100 });
	let mut vitals = None;
	let deadline = Instant::now() + Duration::from_secs(20);
	while vitals.is_none() && Instant::now() < deadline {
		if let Ok(note) = wakeup.rx.recv_timeout(Duration::from_millis(50)) {
			daemon.note(note);
		}
		for reply in heard(&rx) {
			let Reply::Procs { id: 3, json } = reply else {
				continue;
			};
			match serde_json::from_str::<ProcsReply>(&json).expect("decode") {
				ProcsReply::Vitals(sample) => vitals = Some(sample),
				other => panic!("a vitals session sent {other:?}"),
			}
		}
	}
	let vitals = vitals.expect("a vitals sample arrives");
	assert!(vitals.cores > 0 && vitals.memory_total > 0, "{vitals:?}");
	send(&mut daemon, &ProcsRequest::Close);
	assert!(daemon.clients[&1].sessions.procs.is_empty(), "closing ends the sampler");
	daemon.note(Note::Gone(1));
}

#[cfg(unix)]
#[test]
fn a_load_session_measures_the_panes_programs_alone() {
	use super::super::procs::{Loads, PaneLoad, ProcsReply, ProcsRequest};

	let run = tempfile::tempdir().expect("run dir");
	let (mut daemon, wakeup, rx) = git_daemon();
	let pane = 5;
	daemon.note(Note::Request(
		1,
		Request::Spawn(Spawn {
			pane,
			cwd: run.path().to_string_lossy().into_owned(),
			program: String::from("/bin/cat"),
			args: Vec::new(),
			cols: 80,
			rows: 24,
			theme: None,
			keep_open: false,
			prompt: None,
			plugin: None,
			limits: None,
			reopens: None,
		}),
	));
	let send = |daemon: &mut Daemon, request: &ProcsRequest| {
		let json = serde_json::to_string(request).expect("encode");
		daemon.note(Note::Request(1, Request::Procs { id: 3, json }));
	};
	// Pane 6 does not exist: it is left out.
	send(&mut daemon, &ProcsRequest::Load {
		on:       true,
		every_ms: 100,
		panes:    vec![pane, 6],
	});
	let mut loads: Vec<Loads> = Vec::new();
	let rated = |loads: &[Loads]| loads.iter().flat_map(|l| &l.panes).any(|l| l.cpu.is_some());
	let deadline = Instant::now() + Duration::from_secs(20);
	while !rated(&loads) && Instant::now() < deadline {
		if let Ok(note) = wakeup.rx.recv_timeout(Duration::from_millis(50)) {
			daemon.note(note);
		}
		for reply in heard(&rx) {
			let Reply::Procs { id: 3, json } = reply else {
				continue;
			};
			match serde_json::from_str::<ProcsReply>(&json).expect("decode") {
				ProcsReply::Load(load) => loads.push(load),
				other => panic!("a load session sent {other:?}"),
			}
		}
	}
	assert!(rated(&loads), "a sample measures CPU: {loads:?}");
	for load in &loads {
		assert!(
			matches!(load.panes[..], [PaneLoad { pane: 5, memory, .. }] if memory > 0),
			"{load:?}"
		);
		assert!(load.cores > 0 && load.memory > 0, "the machine's figures: {load:?}");
	}
	send(&mut daemon, &ProcsRequest::Close);
	assert!(daemon.clients[&1].sessions.procs.is_empty(), "closing ends the sampler");
	daemon.note(Note::Request(1, Request::Kill { pane }));
	daemon.note(Note::Gone(1));
}

/// A daemon with window 1 joined, its notes' receiver and its frames.
fn git_daemon() -> (Daemon, Wakeup, Frames) {
	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let rx = join(&mut daemon, 1);
	let hello = Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	};
	daemon.note(Note::Request(1, hello));
	heard(&rx);
	(daemon, wakeup, rx)
}

#[test]
fn remote_git_summaries_follow_the_panes_directory_without_opening_history() {
	use super::super::git::{GitReply, GitRequest};

	let tmp = tempfile::tempdir().expect("tmp");
	let root = tmp.path().join("repo");
	let dir = root.join("src");
	std::fs::create_dir_all(&dir).unwrap();
	assert!(
		std::process::Command::new("git")
			.current_dir(&root)
			.args(["init", "-q", "-b", "pane-branch"])
			.status()
			.unwrap()
			.success()
	);
	std::fs::write(dir.join("new"), "new").unwrap();
	let (mut daemon, wakeup, rx) = git_daemon();
	let watch = GitRequest::Watch(vec![stencil_files::proto::path_string(&dir)]);
	send_git_request(&mut daemon, 7, &watch);
	let summary = git_reply(&mut daemon, &wakeup, &rx, |id, reply| match reply {
		GitReply::Summaries(mut entries) if id == 7 => entries.pop().flatten(),
		_ => None,
	});
	assert_eq!(summary.branch.as_deref(), Some("pane-branch"));
	assert_eq!(summary.untracked, 1);
	assert!(daemon.clients[&1].sessions.gits.is_empty());
	send_git_request(&mut daemon, 8, &GitRequest::Watch(Vec::new()));
}

#[test]
fn remote_git_summaries_are_not_sent_to_older_windows() {
	use super::super::git::GitRequest;

	let (_, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let rx = hello_at(&mut daemon, 1, wire::GIT_SUMMARY_LEVEL - 1);
	heard(&rx);
	send_git_request(&mut daemon, 7, &GitRequest::Watch(vec![String::from("/project")]));
	assert!(heard(&rx).is_empty());
}

/// Sends window 1's git session `id` `request`.
fn send_git_request(daemon: &mut Daemon, id: u64, request: &super::super::git::GitRequest) {
	let json = serde_json::to_string(request).expect("encode");
	daemon.note(Note::Request(1, Request::Git { id, json }));
}

/// Applies the daemon's notes until a git reply `pick` takes arrives.
fn git_reply<T>(
	daemon: &mut Daemon,
	wakeup: &Wakeup,
	rx: &Frames,
	mut pick: impl FnMut(u64, super::super::git::GitReply) -> Option<T>,
) -> T {
	let deadline = Instant::now() + Duration::from_secs(20);
	while Instant::now() < deadline {
		for reply in heard(rx) {
			let Reply::Git { id, json } = reply else {
				continue;
			};
			if let Some(picked) = pick(id, serde_json::from_str(&json).expect("decode")) {
				return picked;
			}
		}
		if let Ok(note) = wakeup.rx.recv_timeout(Duration::from_millis(50)) {
			daemon.note(note);
		}
	}
	panic!("no such git reply");
}

/// A git session creates repositories on the daemon's machine, refusing a
/// create past [`MAX_GIT_CREATES`] running and taking one again once a
/// place frees.
#[test]
fn a_git_session_creates_repositories_on_the_daemons_machine_two_at_a_time() {
	use stencil_git::GitConfig;

	use super::super::git::{Create, GitReply, GitRequest};

	let tmp = tempfile::tempdir().expect("tmp");
	let (mut daemon, wakeup, rx) = git_daemon();
	let dir = tmp.path().join("made");
	let init = GitRequest::Create {
		how:    Create::Init {
			dir:    stencil_files::proto::path_string(&dir),
			branch: String::from("main"),
		},
		config: GitConfig::default(),
	};

	// Two creates already running: a third is refused at once.
	let errands = Arc::clone(&daemon.clients[&1].sessions.errands);
	let running: Vec<_> = (0..MAX_GIT_CREATES)
		.map(|_| errands.start(Errand::Create).expect("a place"))
		.collect();
	send_git_request(&mut daemon, 4, &init);
	let refused = git_reply(&mut daemon, &wakeup, &rx, |id, reply| match reply {
		GitReply::Created(created) => Some((id, created)),
		_ => None,
	});
	assert!(matches!(&refused, (4, Err(why)) if why.starts_with("Too many")), "{refused:?}");
	assert!(!dir.exists(), "nothing was made");

	drop(running);
	send_git_request(&mut daemon, 5, &init);
	let created = git_reply(&mut daemon, &wakeup, &rx, |id, reply| match reply {
		GitReply::Created(created) => Some((id, created)),
		_ => None,
	});
	let root = std::fs::canonicalize(&dir).expect("made");
	assert_eq!(created, (5, Ok(stencil_files::proto::path_string(&root))));
	assert!(root.join(".git").exists(), "a repository");
	// The finished create freed its place: two may run again.
	let again: Vec<_> = (0..MAX_GIT_CREATES)
		.map(|_| errands.start(Errand::Create))
		.collect();
	assert!(again.iter().all(Option::is_some), "a finished create frees its place");
	daemon.note(Note::Gone(1));
}

#[test]
fn a_git_session_reads_ai_staging_units_on_the_daemons_machine() {
	use stencil_git::{
		GitConfig,
		ai_stage::UnitKind,
		worker::{Event as GitEvent, Job},
	};

	use super::super::git::{GitReply, GitRequest};

	let tmp = tempfile::tempdir().expect("tmp");
	let git = |args: &[&str]| {
		let out = std::process::Command::new("git")
			.args(args)
			.current_dir(tmp.path())
			.output()
			.expect("git runs");
		assert!(out.status.success(), "git {args:?}");
	};
	git(&["init", "-q"]);
	git(&["config", "user.email", "t@example.com"]);
	git(&["config", "user.name", "T"]);
	std::fs::write(tmp.path().join("a.txt"), "one\ntwo\n").expect("write");
	git(&["add", "a.txt"]);
	git(&["commit", "-qm", "first"]);
	std::fs::write(tmp.path().join("a.txt"), "one\nTWO\n").expect("write");
	std::fs::write(tmp.path().join("n.txt"), "new\n").expect("write");
	let root = std::fs::canonicalize(tmp.path()).expect("canonical");

	let (mut daemon, wakeup, rx) = git_daemon();
	let root = stencil_files::proto::path_string(&root);
	let config = GitConfig::default();
	send_git_request(&mut daemon, 2, &GitRequest::Open { root, config, ticket: 1, limit: 10 });
	let job = Job::StageUnits {
		tracked:   vec![String::from("a.txt")],
		untracked: vec![String::from("n.txt")],
	};
	send_git_request(&mut daemon, 2, &GitRequest::Job { ticket: 2, job });
	let units = git_reply(&mut daemon, &wakeup, &rx, |id, reply| match reply {
		GitReply::Event { ticket: 2, event: GitEvent::StageUnits(units) } => {
			assert_eq!(id, 2);
			Some(units)
		},
		_ => None,
	})
	.expect("units");
	assert_eq!(units.paths, ["a.txt", "n.txt"]);
	let kinds: Vec<_> = units
		.units
		.iter()
		.map(|u| (u.path.as_str(), u.kind))
		.collect();
	assert_eq!(kinds, [("a.txt", UnitKind::Hunk), ("n.txt", UnitKind::NewFile)]);
	assert_eq!(units.units[1].change.as_deref(), Some("new\n"));
	daemon.note(Note::Gone(1));
}

#[test]
fn a_client_keeps_at_most_four_screens_until_it_closes_them_or_leaves() {
	stencil_screen::source::force_synthetic();
	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let rx = join(&mut daemon, 1);
	let hello = Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	};
	daemon.note(Note::Request(1, hello));
	heard(&rx);
	let ask = |id, request| Note::Request(1, Request::Screen { id, request });
	let open = |id| ask(id, screen::Request::Open(screen::Open::default()));
	// What `id` reports once its engine nudges the loop, until `done`.
	let events = |daemon: &mut Daemon, id: u64, done: &dyn Fn(&screen::Event) -> bool| {
		let mut got = Vec::new();
		let deadline = Instant::now() + Duration::from_secs(10);
		while !got.iter().any(done) {
			assert!(Instant::now() < deadline, "screen {id} reported only {got:?}");
			if let Ok(note) = wakeup.rx.recv_timeout(Duration::from_millis(50)) {
				daemon.note(note);
			}
			got.extend(heard(&rx).into_iter().filter_map(|reply| match reply {
				Reply::Screen { id: from, event } if from == id => Some(event),
				_ => None,
			}));
		}
		got
	};

	// Nothing but an open starts a session.
	daemon.note(ask(1, screen::Request::Ack(1)));
	assert!(daemon.clients[&1].sessions.screens.is_empty(), "an ack opens nothing");
	for id in 1..=5 {
		daemon.note(open(id));
	}
	assert_eq!(daemon.clients[&1].sessions.screens.len(), MAX_SCREENS);
	let refused = heard(&rx);
	assert!(
		matches!(&refused[..], [Reply::Screen {
			id:    5,
			event: screen::Event::Failed(Failure { kind: FailureKind::Other, .. }),
		}]),
		"the fifth is refused at once: {refused:?}"
	);

	// A session answers with the host, the start and a whole frame.
	let first = events(&mut daemon, 1, &|e| matches!(e, screen::Event::Frame { .. }));
	let host = first
		.iter()
		.position(|e| matches!(e, screen::Event::Host { .. }));
	let started = first
		.iter()
		.position(|e| matches!(e, screen::Event::Started { .. }));
	let Some(screen::Event::Started { width, height, .. }) = started.map(|at| &first[at]) else {
		panic!("no start before the frame: {first:?}");
	};
	assert!(host < started, "the host comes first: {first:?}");
	let Some(screen::Event::Frame { seq: 1, tiles }) = first.last() else {
		panic!("the first frame is 1: {first:?}");
	};
	let covered: u64 = tiles
		.iter()
		.map(|t| u64::from(t.rect.width) * u64::from(t.rect.height))
		.sum();
	assert_eq!(covered, u64::from(*width) * u64::from(*height), "the first frame covers all");

	// Input reaches the host, whose pattern draws it into another frame.
	daemon.note(ask(1, screen::Request::Ack(1)));
	let (x, y) = (f32::from(u16::try_from(*width / 2).unwrap_or(1)), 2.0);
	for buttons in [stencil_screen::Button::Left.bit(), stencil_screen::Buttons::default()] {
		let mods = stencil_screen::Mods::NONE;
		daemon.note(ask(1, screen::Request::Pointer { x, y, buttons, mods }));
	}
	events(&mut daemon, 1, &|e| matches!(e, screen::Event::Frame { seq: 2.., .. }));

	// Closing ends the session and frees its place; leaving ends the rest.
	daemon.note(ask(1, screen::Request::Close));
	assert_eq!(daemon.clients[&1].sessions.screens.len(), MAX_SCREENS - 1, "closing ends it");
	daemon.note(ask(1, screen::Request::Ack(2)));
	assert!(!daemon.clients[&1].sessions.screens.contains_key(&1), "a closed session stays closed");
	daemon.note(open(5));
	assert!(daemon.clients[&1].sessions.screens.contains_key(&5), "a closed screen frees its place");
	daemon.note(Note::Gone(1));
	assert!(daemon.clients.is_empty());
}

#[test]
fn a_screen_shares_the_graphical_session_a_window_on_this_machine_names() {
	let session: screen::SessionEnv =
		[("WAYLAND_DISPLAY", "wayland-1"), ("XDG_RUNTIME_DIR", "/run/user/1000")]
			.into_iter()
			.collect();
	let named = || {
		screen::Request::Open(screen::Open {
			session: Some(session.clone()),
			..screen::Open::default()
		})
	};
	// This machine's clients are in its graphical sessions; the daemon,
	// started at login before the compositor, may be in none.
	for kind in [ClientKind::Window, ClientKind::Cli] {
		assert_eq!(Daemon::screen_ask(kind, named()), named(), "{kind:?}");
	}
	// Another machine's session is not one of this machine's.
	assert_eq!(
		Daemon::screen_ask(ClientKind::Remote, named()),
		screen::Request::Open(screen::Open::default())
	);
	// A client that names none leaves the daemon's own, and nothing else
	// of a request changes.
	for kind in [ClientKind::Window, ClientKind::Remote] {
		let plain = screen::Request::Open(screen::Open {
			quality: screen::Quality::LOSSY,
			..screen::Open::default()
		});
		assert_eq!(Daemon::screen_ask(kind, plain.clone()), plain);
		assert_eq!(Daemon::screen_ask(kind, screen::Request::Ack(3)), screen::Request::Ack(3));
	}

	// A window's open carrying its session starts the daemon's engine.
	stencil_screen::source::force_synthetic();
	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let rx = join(&mut daemon, 1);
	daemon.note(Note::Request(1, Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	}));
	heard(&rx);
	daemon.note(Note::Request(1, Request::Screen { id: 1, request: named() }));
	let deadline = Instant::now() + Duration::from_secs(10);
	let mut started = false;
	while !started {
		assert!(Instant::now() < deadline, "the screen never started");
		if let Ok(note) = wakeup.rx.recv_timeout(Duration::from_millis(50)) {
			daemon.note(note);
		}
		started = heard(&rx).iter().any(|reply| {
			matches!(reply, Reply::Screen { id: 1, event: screen::Event::Started { .. } })
		});
	}
	daemon.note(Note::Gone(1));
}

#[test]
fn the_socket_is_private_and_requests_wait_for_the_hello() {
	let tmp = tempfile::tempdir().expect("tmp");
	let socket = crate::daemon::private_socket(&tmp.path().join("d"));
	let path = socket.clone();
	stencil_thread::Builder::new("test-daemon", stencil_thread::Qos::User)
		.spawn(move || serve(&path))
		.expect("spawn");
	let mut early = connect(&socket);
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt as _;
		let mode = |p: &Path| std::fs::metadata(p).expect("stat").permissions().mode() & 0o777;
		assert_eq!(mode(socket.parent().expect("dir")), 0o700, "the directory is private");
		assert_eq!(mode(&socket), 0o600, "the socket is private");
	}
	// `tern whoami` may ask before a hello…
	wire::write_frame(&mut early, &Request::Whoami { pane: 9 }.frame().expect("frame"))
		.expect("write");
	let reply = Reply::decode(Bytes::from(wire::read_frame(&mut early).expect("an answer")))
		.expect("decodes");
	assert!(matches!(reply, Reply::Failed { pane: 9, .. }), "{reply:?}");
	// …but anything else before it drops the connection.
	let spawn = Spawn {
		pane:      1,
		cwd:       String::from("/"),
		program:   String::from("/bin/sh"),
		args:      Vec::new(),
		cols:      80,
		rows:      24,
		theme:     Some(Box::default()),
		keep_open: false,
		prompt:    None,
		plugin:    None,
		limits:    None,
		reopens:   None,
	};
	wire::write_frame(&mut early, &Request::Spawn(spawn).frame().expect("frame")).expect("write");
	assert!(wire::read_frame(&mut early).is_err(), "dropped without an answer");
	let mut window = connect(&socket);
	wire::write_frame(
		&mut window,
		&Request::Hello {
			version:  wire::VERSION,
			identity: None,
			kind:     ClientKind::Window,
			window:   String::new(),
			fresh:    false,
			every:    false,
		}
		.frame()
		.expect("frame"),
	)
	.expect("write");
	let welcome =
		Reply::decode(Bytes::from(wire::read_frame(&mut window).expect("welcome"))).expect("decodes");
	assert!(
		matches!(welcome, Reply::Welcome { panes: 0, .. }),
		"the early spawn started nothing: {welcome:?}"
	);
}

/// Runs `daemon`'s loop for up to 20 seconds until `done` holds for
/// what windows `rxs` heard (each window's replies so far).
#[cfg(unix)]
fn run_until(
	daemon: &mut Daemon,
	wakeup: &Wakeup,
	rxs: &[&Frames],
	mut done: impl FnMut(&Daemon, &[Vec<Reply>]) -> bool,
) -> Vec<Vec<Reply>> {
	let mut seen = vec![Vec::new(); rxs.len()];
	let deadline = Instant::now() + Duration::from_secs(20);
	while Instant::now() < deadline {
		if let Ok(note) = wakeup.rx.recv_timeout(Duration::from_millis(50)) {
			daemon.note(note);
		}
		for (seen, rx) in seen.iter_mut().zip(rxs) {
			seen.extend(heard(rx));
		}
		if done(daemon, &seen) {
			return seen;
		}
	}
	panic!("timed out; heard {seen:?}");
}

/// A spawn of a running pane's id (a window that took the running pane
/// for one never started) fails and leaves its program running, still
/// reading its input; once killed, the id starts a fresh program.
#[cfg(unix)]
#[test]
fn a_spawn_never_replaces_a_running_pane() {
	let run = tempfile::tempdir().expect("run dir");
	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(&run.path().join("daemon.sock"), Store::new(None), notes);
	let window = join(&mut daemon, 1);
	daemon.note(Note::Request(1, Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	}));
	heard(&window);
	let pane = 5;
	let spawn = Spawn {
		pane,
		cwd: run.path().to_string_lossy().into_owned(),
		program: String::from("/bin/cat"),
		args: Vec::new(),
		cols: 80,
		rows: 24,
		theme: None,
		keep_open: false,
		prompt: None,
		plugin: None,
		limits: None,
		reopens: None,
	};
	let pid = |daemon: &Daemon| daemon.panes.get(&pane).and_then(|p| p.term.child_pid());
	daemon.note(Note::Request(1, Request::Spawn(spawn.clone())));
	let first = pid(&daemon).expect("it runs");
	heard(&window);

	daemon.note(Note::Request(1, Request::Spawn(spawn.clone())));
	let replies = heard(&window);
	assert!(
		replies
			.iter()
			.any(|r| matches!(r, Reply::Failed { pane: p, .. } if *p == pane)),
		"{replies:?}"
	);
	assert_eq!(pid(&daemon), Some(first), "the pane is the one that ran");
	daemon.note(Note::Request(1, Request::Input { pane, bytes: Bytes::from("still\n") }));
	run_until(&mut daemon, &wakeup, &[&window], |_, seen| {
		seen[0].iter().any(|r| {
			matches!(r, Reply::Output { pane: p, bytes, .. } if *p == pane
				&& bytes.array_windows().any(|w| w == b"still"))
		})
	});

	daemon.note(Note::Request(1, Request::Kill { pane }));
	daemon.note(Note::Request(1, Request::Spawn(spawn)));
	let second = pid(&daemon).expect("a fresh program runs");
	assert_ne!(second, first);
}

/// A block reopened with its closed tab comes back as a restart would bring
/// it: an agent block whose omp reported its session relaunches its own
/// command resuming it, as does a running one that restarts reopening
/// itself. One with nothing to resume, or reopening a block the daemon no
/// longer keeps, runs its command afresh, never a login shell in its place.
#[cfg(unix)]
#[test]
fn a_reopened_agent_block_resumes_its_chat_and_else_starts_afresh() {
	let run = tempfile::tempdir().expect("run dir");
	let file = run.path().join("session.jsonl");
	std::fs::write(&file, "").expect("session file");
	let file = file.to_string_lossy().into_owned();
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(&run.path().join("daemon.sock"), Store::new(None), notes);
	let window = join(&mut daemon, 1);
	daemon.note(Note::Request(1, Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	}));
	heard(&window);
	let agent = |pane: u64, reopens: Option<u64>| Spawn {
		pane,
		cwd: run.path().to_string_lossy().into_owned(),
		program: String::from("/bin/sh"),
		args: vec![String::from("-c"), String::from("sleep 30")],
		cols: 80,
		rows: 24,
		theme: None,
		keep_open: false,
		prompt: None,
		plugin: None,
		limits: None,
		reopens,
	};
	let args = |daemon: &Daemon, pane: u64| daemon.panes[&pane].args.clone();

	daemon.note(Note::Request(1, Request::Spawn(agent(5, None))));
	daemon.panes.get_mut(&5).expect("it runs").handles.handle = Some(Handle::Omp(file.clone()));
	daemon.note(Note::Request(1, Request::Kill { pane: 5 }));
	daemon.note(Note::Request(1, Request::Spawn(agent(6, Some(5)))));
	assert_eq!(args(&daemon, 6), ["-c", "sleep 30 --resume \"$1\"", "tern", file.as_str()]);

	daemon.note(Note::Request(1, Request::Spawn(agent(7, None))));
	daemon.note(Note::Request(1, Request::Kill { pane: 7 }));
	daemon.note(Note::Request(1, Request::Spawn(agent(8, Some(7)))));
	assert_eq!(args(&daemon, 8), ["-c", "sleep 30"]);
	// Pane 5 reopened once already.
	daemon.note(Note::Request(1, Request::Spawn(agent(9, Some(5)))));
	assert_eq!(args(&daemon, 9), ["-c", "sleep 30"]);

	// A running block reopening itself goes on with its chat, however often;
	// restarted without, it starts afresh.
	let resumed = ["-c", "sleep 30 --resume \"$1\"", "tern", file.as_str()];
	daemon.panes.get_mut(&9).expect("it runs").handles.handle = Some(Handle::Omp(file.clone()));
	for id in [1, 2] {
		daemon.note(Note::Request(1, Request::RestartPane { id, spawn: agent(9, Some(9)) }));
		assert_eq!(args(&daemon, 9), resumed);
	}
	daemon.note(Note::Request(1, Request::RestartPane { id: 3, spawn: agent(9, None) }));
	assert_eq!(args(&daemon, 9), ["-c", "sleep 30"]);
	// One with no chat reopens as it started.
	daemon.note(Note::Request(1, Request::RestartPane { id: 4, spawn: agent(9, Some(9)) }));
	assert_eq!(args(&daemon, 9), ["-c", "sleep 30"]);
}

/// The values window replies carry for `pane`, oldest first.
#[cfg(unix)]
fn values_of(replies: &[Reply], pane: u64) -> Vec<Arc<stencil_term::Values>> {
	replies
		.iter()
		.filter_map(|r| match r {
			Reply::PromptValues { pane: p, values } if *p == pane => Some(Arc::clone(values)),
			_ => None,
		})
		.collect()
}

#[cfg(unix)]
#[test]
fn windows_get_the_images_they_take_apart_and_older_ones_the_raw_output() {
	use sha2::{Digest as _, Sha256};
	use stencil_encoding::{
		base64::{Engine as _, STANDARD},
		hex,
	};

	let run = tempfile::tempdir().expect("run dir");
	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(&run.path().join("daemon.sock"), Store::new(None), notes);
	let hello = |version| Request::Hello {
		version,
		identity: None,
		kind: ClientKind::Window,
		window: String::new(),
		fresh: false,
		every: false,
	};
	let (new, old) = (join(&mut daemon, 1), join(&mut daemon, 2));
	let blobbed = join(&mut daemon, 3);
	daemon.note(Note::Request(1, hello(wire::VERSION)));
	daemon.note(Note::Request(2, hello(wire::BLOB_LEVEL - 1)));
	daemon.note(Note::Request(3, hello(wire::IMAGE_LEVEL - 1)));
	daemon.note(Note::Request(1, Request::Surfaces {
		enabled:       true,
		dark:          false,
		reduce_motion: false,
		lenses:        false,
		complete:      false,
		hour12:        false,
		fold_lines:    None,
		no_tray:       false,
		keep_commands: false,
	}));
	heard(&new);
	heard(&old);
	heard(&blobbed);
	// A program printing its blob folder around an image it sends inline,
	// and a kitty graphics image in two chunks.
	let image = b"\x89PNG\r\n\x1a\nnot really a picture".to_vec();
	let id = hex::encode(&Sha256::digest(&image));
	let b64 = STANDARD.encode(&image);
	let blob = format!("\x1b_tsp;b;mime=image/png;{b64}\x1b\\");
	let rgb = STANDARD.encode([255, 0, 0, 0, 0, 255]);
	let (first, rest) = rgb.split_at(4);
	let kitty = format!("\x1b_Ga=T,f=24,s=2,v=1,i=9,q=2,m=1;{first}\x1b\\\x1b_Gm=0;{rest}\x1b\\");
	let pane = 5;
	let script = r#"printf 'dir=[%s] %s%s done' "$TERN_BLOB_DIR" "$1" "$2"; sleep 30"#;
	let spawn = Spawn {
		pane,
		cwd: run.path().to_string_lossy().into_owned(),
		program: String::from("/bin/sh"),
		args: ["-c", script, "sh", &blob, &kitty]
			.map(String::from)
			.to_vec(),
		cols: 80,
		rows: 24,
		theme: None,
		keep_open: false,
		prompt: None,
		plugin: None,
		limits: None,
		reopens: None,
	};
	daemon.note(Note::Request(1, Request::Spawn(spawn)));
	let has = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
	let output = |replies: &[Reply]| -> Vec<u8> {
		replies
			.iter()
			.filter_map(|r| match r {
				Reply::Output { pane: p, bytes, .. } if *p == pane => Some(bytes.to_vec()),
				_ => None,
			})
			.flatten()
			.collect()
	};
	let seen = run_until(&mut daemon, &wakeup, &[&new, &old, &blobbed], |_, seen| {
		seen.iter().all(|replies| has(&output(replies), b" done"))
	});
	let (dir_env, dir) = profile::blob_dir_var();
	assert_eq!(dir_env, "TERN_BLOB_DIR");
	assert!(dir.is_empty() || Path::new(&dir).is_dir(), "the folder is made: {dir}");
	let printed = format!("dir=[{dir}] ");
	let blobs = |replies: &[Reply]| -> Vec<usize> {
		replies
			.iter()
			.enumerate()
			.filter(|(_, r)| matches!(r, Reply::Blob { .. }))
			.map(|(at, _)| at)
			.collect()
	};

	// A current window gets the images once, before the output they were
	// left out of.
	let (current, older, blob_level) = (&seen[0], &seen[1], &seen[2]);
	let [at] = blobs(current)[..] else {
		panic!("one blob: {current:?}");
	};
	let sent = Reply::Blob {
		pane,
		id: id.clone(),
		mime: String::from("image/png"),
		bytes: Bytes::from(image),
	};
	assert_eq!(current[at], sent);
	let done = current
		.iter()
		.position(|r| matches!(r, Reply::Output { bytes, .. } if has(bytes, b" done")))
		.expect("the end");
	assert!(at < done, "{current:?}");
	let text = output(current);
	assert!(has(&text, printed.as_bytes()), "{}", String::from_utf8_lossy(&text));
	assert!(!has(&text, b"tsp;b;"), "{}", String::from_utf8_lossy(&text));
	let images: Vec<(usize, &Reply)> = current
		.iter()
		.enumerate()
		.filter(|(_, r)| matches!(r, Reply::Image { .. }))
		.collect();
	let [(at, image)] = images[..] else {
		panic!("one image: {current:?}");
	};
	assert_eq!(*image, Reply::Image {
		pane,
		serial: 0,
		command: Bytes::from_static(b"a=T,f=24,s=2,v=1,i=9,q=2,m=1"),
		width: 2,
		height: 1,
		opaque: true,
		pixels: Bytes::from_static(&[255, 0, 0, 255, 0, 0, 255, 255]),
	});
	assert!(at < done, "{current:?}");
	let reference = format!("{printed}\x1b_tern;img;0\x1b\\ done");
	assert!(has(&text, reference.as_bytes()), "{}", String::from_utf8_lossy(&text));

	// A window at the blob level gets the blob alone, the kitty image in
	// its output.
	assert_eq!(blobs(blob_level).len(), 1, "{blob_level:?}");
	assert!(!blob_level.iter().any(|r| matches!(r, Reply::Image { .. })), "{blob_level:?}");
	let text = output(blob_level);
	assert!(has(&text, format!("{printed}{kitty} done").as_bytes()), "{text:?}");

	// An older window gets neither, the output as the program wrote it.
	assert!(blobs(older).is_empty(), "{older:?}");
	assert!(!older.iter().any(|r| matches!(r, Reply::Image { .. })), "{older:?}");
	let text = output(older);
	assert!(has(&text, format!("{printed}{blob}{kitty} done").as_bytes()), "{text:?}");

	// A window whose mirror lacks a blob the pane's documents name asks
	// for it: it alone gets what the pane holds, nothing for the rest.
	let unknown = "0".repeat(64);
	daemon.note(Note::Request(1, Request::Blobs { pane, ids: vec![id, unknown] }));
	let blobs_of = |rx: &Frames| -> Vec<Reply> {
		heard(rx)
			.into_iter()
			.filter(|r| matches!(r, Reply::Blob { .. }))
			.collect()
	};
	assert_eq!(blobs_of(&new), [sent]);
	assert!(blobs_of(&old).is_empty() && blobs_of(&blobbed).is_empty());
	daemon.note(Note::Request(1, Request::Blobs { pane: pane + 1, ids: Vec::new() }));
	assert!(blobs_of(&new).is_empty(), "no such pane");

	daemon.note(Note::Request(1, Request::Kill { pane }));
}

#[cfg(unix)]
#[test]
fn a_password_prompt_at_the_end_of_a_long_burst_reaches_the_windows() {
	let run = tempfile::tempdir().expect("run dir");
	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(&run.path().join("daemon.sock"), Store::new(None), notes);
	let window = join(&mut daemon, 1);
	daemon.note(Note::Request(1, Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	}));
	heard(&window);
	// Two queues' worth of output, then a password prompt.
	let script = "head -c 2097152 /dev/zero | tr '\\0' x; stty -echo; printf PW; read l";
	let pane = 5;
	let spawn = Spawn {
		pane,
		cwd: run.path().to_string_lossy().into_owned(),
		program: String::from("/bin/sh"),
		args: ["-c", script].map(String::from).to_vec(),
		cols: 80,
		rows: 24,
		theme: None,
		keep_open: false,
		prompt: None,
		plugin: None,
		limits: None,
		reopens: None,
	};
	daemon.note(Note::Request(1, Request::Spawn(spawn)));
	// `run_until` skips the loop's periodic poll: only the batch that
	// ended the output can have asked.
	run_until(&mut daemon, &wakeup, &[&window], |_, seen| {
		seen[0].contains(&Reply::PasswordInput { pane, on: true })
	});
	daemon.note(Note::Request(1, Request::Kill { pane }));
}

#[cfg(unix)]
#[test]
fn a_window_attaching_gets_a_quiet_programs_timers_as_they_are_now() {
	use serde_json::Value;
	use stencil_term::{Config, Screen};

	let run = tempfile::tempdir().expect("run dir");
	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(&run.path().join("daemon.sock"), Store::new(None), notes);
	let hello = || Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	};
	let first = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello()));
	daemon.note(Note::Request(1, Request::Surfaces {
		enabled:       true,
		dark:          false,
		reduce_motion: false,
		lenses:        false,
		complete:      false,
		hour12:        false,
		fold_lines:    None,
		no_tray:       false,
		keep_commands: false,
	}));
	heard(&first);
	// A program starts a timer, then prints nothing more.
	let open = "\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\"}\x1b\\";
	let frame = concat!(
		"\x1b_tsp;f;{\"sf\":\"s1\",\"s\":1,\"ops\":[",
		"[\"add\",\"main\",\"s1\",null,{\"id\":\"main\",\"k\":\"col\"}],",
		"[\"add\",\"t\",\"main\",null,{\"id\":\"t\",\"k\":\"elapsed\",\"p\":{\"age\":0}}]",
		"]}\x1b\\",
	);
	let pane = 5;
	let spawn = Spawn {
		pane,
		cwd: run.path().to_string_lossy().into_owned(),
		program: String::from("/bin/sh"),
		args: ["-c", r#"printf '%s%s done' "$1" "$2"; sleep 30"#, "sh", open, frame]
			.map(String::from)
			.to_vec(),
		cols: 80,
		rows: 24,
		theme: None,
		keep_open: false,
		prompt: None,
		plugin: None,
		limits: None,
		reopens: None,
	};
	daemon.note(Note::Request(1, Request::Spawn(spawn)));
	run_until(&mut daemon, &wakeup, &[&first], |_, seen| {
		seen[0].iter().any(|r| {
			matches!(r, Reply::Output { pane: p, bytes, .. } if *p == pane
				&& bytes.array_windows().any(|w| w == b" done"))
		})
	});
	thread::sleep(Duration::from_millis(400));
	// A window attaching now (Tern relaunched) gets the timer 400 ms on,
	// not as it stood at the program's last output.
	let second = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello()));
	daemon.note(Note::Request(2, Request::Sync { pane, epoch: 0, have: None }));
	let bytes = heard(&second)
		.into_iter()
		.find_map(|r| match r {
			Reply::Snapshot { pane: p, screen, .. } if p == pane => Some(screen),
			_ => None,
		})
		.expect("the pane's screen");
	let screen = Screen::restore(&bytes, Config::default()).expect("restores");
	let age = screen
		.surfaces()
		.iter()
		.find(|s| s.id() == "s1")
		.and_then(|s| s.doc().get("t"))
		.and_then(|t| t.props().get("age").and_then(Value::as_f64))
		.expect("the timer's age");
	assert!(age >= 400.0, "the timer restarted at {age} ms");
	daemon.note(Note::Request(1, Request::Kill { pane }));
}

#[cfg(unix)]
#[test]
fn an_older_network_window_gets_a_large_screen_bare_first_then_whole() {
	use stencil_term::{Config, Screen};

	let run = tempfile::tempdir().expect("run dir");
	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(&run.path().join("daemon.sock"), Store::new(None), notes);
	let chain = Identity::chain(
		Vec::new(),
		Hop::new("SHA256:k", Method::SshKey, "100.64.0.2", "server", "me"),
	);
	let hello = |version| Request::Hello {
		version,
		identity: Some(chain.clone()),
		kind: ClientKind::Window,
		window: String::new(),
		fresh: false,
		every: false,
	};
	let first = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello(wire::VERSION)));
	daemon.note(Note::Request(1, Request::Surfaces {
		enabled:       true,
		dark:          false,
		reduce_motion: false,
		lenses:        false,
		complete:      false,
		hour12:        false,
		fold_lines:    None,
		no_tray:       false,
		keep_commands: false,
	}));
	heard(&first);
	// A surface holding more than a grid ever does (an omp chat).
	let open = "\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"screen\"}\x1b\\";
	let text = "x".repeat(BARE_OVER * 2);
	let frame = format!(
		"\x1b_tsp;f;{{\"sf\":\"s1\",\"s\":1,\"ops\":[[\"add\",\"main\",\"s1\",null,{{\"id\":\"main\"\
		 ,\"k\":\"text\",\"p\":{{\"text\":\"{text}\"}}}}]]}}\x1b\\"
	);
	// From a file: Linux caps one argument at 128 KiB (`MAX_ARG_STRLEN`).
	let output = run.path().join("output").to_string_lossy().into_owned();
	std::fs::write(&output, format!("{open}{frame}")).expect("output");
	let pane = 5;
	let spawn = Spawn {
		pane,
		cwd: run.path().to_string_lossy().into_owned(),
		program: String::from("/bin/sh"),
		args: ["-c", r#"cat "$1"; sleep 30"#, "sh", &output]
			.map(String::from)
			.to_vec(),
		cols: 80,
		rows: 24,
		theme: None,
		keep_open: false,
		prompt: None,
		plugin: None,
		limits: None,
		reopens: None,
	};
	daemon.note(Note::Request(1, Request::Spawn(spawn)));
	run_until(&mut daemon, &wakeup, &[], |daemon, _| {
		let screen = daemon.panes[&pane].term.screen();
		screen
			.surfaces()
			.iter()
			.any(|s| s.id() == "s1" && s.doc().get("main").is_some())
	});
	let surfaced = |bytes: &Bytes| {
		let screen = Screen::restore(bytes, Config::default()).expect("restores");
		screen.surfaces().iter().any(|s| s.id() == "s1")
	};
	// What each frame is and how big, for a failure to show.
	let sizes = |frames: &[Reply]| -> Vec<(&'static str, usize)> {
		frames
			.iter()
			.map(|r| match r {
				Reply::Snapshot { screen, .. } => ("snapshot", screen.len()),
				Reply::History { bytes, .. } => ("history", bytes.len()),
				_ => ("other", 0),
			})
			.collect()
	};
	// The pane's frames, in the order they go out (one stream per pane).
	let mine = |replies: Vec<Reply>| -> Vec<Reply> {
		replies
			.into_iter()
			.filter(
				|r| matches!(r, Reply::Snapshot { pane: p, .. } | Reply::History { pane: p, .. } if *p == pane),
			)
			.collect()
	};

	// An older one waits for every screen: it gets this one small first,
	// then whole, its scrollback behind both.
	let older = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello(wire::LATE_SNAPSHOTS - 1)));
	let frames = mine(heard(&older));
	let [
		Reply::Snapshot { screen: bare, .. },
		Reply::Snapshot { screen: whole, .. },
		Reply::History { .. },
	] = &frames[..]
	else {
		panic!("bare, whole, then scrollback: {:?}", sizes(&frames));
	};
	assert!(bare.len() < BARE_OVER && !surfaced(bare), "bare: {} B", bare.len());
	assert!(surfaced(whole), "the whole screen carries the surface");

	// A later one still pushed screens takes them as they come: only the
	// whole one.
	let current = join(&mut daemon, 3);
	daemon.note(Note::Request(3, hello(wire::PULL_LEVEL - 1)));
	let frames = mine(heard(&current));
	let [Reply::Snapshot { screen, .. }, Reply::History { .. }] = &frames[..] else {
		panic!("one screen, then scrollback: {:?}", sizes(&frames));
	};
	assert!(surfaced(screen));
	daemon.note(Note::Request(1, Request::Kill { pane }));
}

#[cfg(unix)]
#[test]
fn a_preset_panes_bar_is_computed_by_the_daemon_and_reaches_every_window_and_new_configs() {
	use stencil_term::{Layout, PromptConfig};

	let tmp = tempfile::tempdir().expect("tmp");
	let git = |args: &[&str]| {
		let out = std::process::Command::new("git")
			.args(args)
			.current_dir(tmp.path())
			.output()
			.expect("git runs");
		assert!(out.status.success(), "git {args:?}");
	};
	git(&["init", "-q", "-b", "trunk"]);
	let root = std::fs::canonicalize(tmp.path()).expect("canonical");

	let run = tempfile::tempdir().expect("run dir");
	let socket = run.path().join("daemon.sock");
	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(&socket, Store::new(None), notes);
	let hello = Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	};
	let (spawner, mirror) = (join(&mut daemon, 1), join(&mut daemon, 2));
	daemon.note(Note::Request(1, hello.clone()));
	daemon.note(Note::Request(2, hello));
	let lean = PromptConfig { style: PromptStyle::Lean, ..PromptConfig::default() };
	daemon.note(Note::Request(1, Request::PromptConfig(lean.clone())));
	heard(&spawner);
	heard(&mirror);
	// A "shell" reporting its state at its prompt, as a preset's does.
	let state = stencil_term::ShellState {
		env: [
			(String::from("PATH"), std::env::var("PATH").unwrap_or_default()),
			(String::from("HOME"), String::from("/nonexistent-home")),
		]
		.into(),
		..Default::default()
	};
	let json = serde_json::to_string(&state).expect("state JSON");
	let prompt = format!("\x1b_npp;s;{json}\x1b\\\x1b]133;A\x07");
	let pane = 5;
	let spawn = Spawn {
		pane,
		cwd: root.to_string_lossy().into_owned(),
		program: String::from("/bin/sh"),
		args: ["-c", r#"printf '%s' "$1"; sleep 30"#, "sh", &prompt]
			.map(String::from)
			.to_vec(),
		cols: 80,
		rows: 24,
		theme: None,
		keep_open: false,
		prompt: Some(PromptStyle::Lean),
		plugin: None,
		limits: None,
		reopens: None,
	};
	daemon.note(Note::Request(1, Request::Spawn(spawn)));
	assert!(daemon.prompts.tracks(pane), "a preset's pane is computed");
	assert_eq!(daemon.panes[&pane].term.screen().prompt_config().style, PromptStyle::Lean);
	// Its shell follows its control file.
	let control = prompt::control_dir(&socket).join(pane.to_string());
	let says = || std::fs::read_to_string(&control).unwrap_or_default();
	let line = crate::session::prompt::control_line;
	assert_eq!(says(), line(&lean));

	// The branch, computed off the loop, reaches both windows and the
	// daemon's own screen, whose live bar draws from it.
	let on_trunk =
		|v: &stencil_term::Values| v.core.vcs.as_ref().is_some_and(|vcs| vcs.branch == "trunk");
	let seen = run_until(&mut daemon, &wakeup, &[&spawner, &mirror], |daemon, seen| {
		let bar_on_trunk = daemon.panes[&pane]
			.term
			.screen()
			.prompt_bars()
			.iter()
			.any(|(_, bar)| bar.live() && bar.bar.json().contains("\"trunk\""));
		bar_on_trunk
			&& seen
				.iter()
				.all(|replies| values_of(replies, pane).iter().any(|v| on_trunk(v)))
	});
	// Computed for the pane's directory.
	let computed = values_of(&seen[0], pane);
	assert!(
		computed
			.iter()
			.filter(|v| on_trunk(v))
			.all(|v| v.cwd == root.to_string_lossy()),
		"{computed:?}"
	);

	// A new layout reaches the existing pane: its screen, the engine
	// (which computes the time now) and every window.
	let layout = Layout { left: vec![String::from("dir")], right: vec![String::from("time")] };
	let mut config = lean;
	config.parts.layout = Some(layout);
	daemon.note(Note::Request(1, Request::PromptConfig(config.clone())));
	assert_eq!(*daemon.panes[&pane].term.screen().prompt_config(), config);
	let seen = run_until(&mut daemon, &wakeup, &[&spawner, &mirror], |_, seen| {
		seen.iter().all(|replies| {
			values_of(replies, pane)
				.iter()
				.any(|v| !v.core.time.is_empty())
		})
	});
	for replies in &seen {
		assert!(
			replies.contains(&Reply::PromptConfig { pane, config: config.clone() }),
			"{replies:?}"
		);
	}
	// The same config again changes nothing.
	daemon.note(Note::Request(1, Request::PromptConfig(config.clone())));
	assert!(
		!heard(&mirror)
			.iter()
			.any(|r| matches!(r, Reply::PromptConfig { .. }))
	);

	// A preview shows on the pane (any style, whatever its shell started
	// with) and every window until it ends, without becoming the config.
	for style in [PromptStyle::Rainbow, PromptStyle::Imported] {
		let preview = PromptConfig { style, ..config.clone() };
		daemon.note(Note::Request(1, Request::PromptPreview(Some(preview.clone()))));
		assert_eq!(*daemon.panes[&pane].term.screen().prompt_config(), preview);
		assert_eq!(says(), line(&preview));
		assert!(heard(&mirror).contains(&Reply::PromptConfig { pane, config: preview }));
	}
	daemon.note(Note::Request(1, Request::PromptPreview(None)));
	assert_eq!(*daemon.panes[&pane].term.screen().prompt_config(), config);
	assert_eq!(says(), line(&config));
	assert!(heard(&mirror).contains(&Reply::PromptConfig { pane, config: config.clone() }));
	// A part that widens the prompt reaches the shell's next prompt.
	let mut wide = config.clone();
	wide.parts.char =
		Some(stencil_term::prompt_bar::design::PromptChar::custom("λλ").expect("two columns"));
	daemon.note(Note::Request(1, Request::PromptPreview(Some(wide.clone()))));
	assert_eq!(says(), format!("lean\t{}\n", wide.prompt_columns()));
	daemon.note(Note::Request(1, Request::PromptPreview(None)));
	// A commit ends a preview and is what the pane restarts with.
	let rainbow = PromptConfig { style: PromptStyle::Rainbow, ..config };
	daemon.note(Note::Request(1, Request::PromptPreview(Some(rainbow.clone()))));
	daemon.note(Note::Request(1, Request::PromptConfig(rainbow.clone())));
	assert!(daemon.defaults.looks.preview.is_none());
	assert_eq!(daemon.panes[&pane].prompt, Some(PromptStyle::Rainbow));
	assert_eq!(says(), line(&rainbow));

	// A pane that ends stops being computed, and its control file goes.
	daemon.note(Note::Request(1, Request::Kill { pane }));
	assert!(!daemon.prompts.tracks(pane));
	assert!(!control.exists());
}

#[test]
fn a_network_window_leaves_the_looks_to_this_machines_window() {
	use stencil_term::PromptConfig;

	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let chain = Identity::chain(
		Vec::new(),
		Hop::new("SHA256:k", Method::SshKey, "100.64.0.2", "server", "me"),
	);
	let hello = |identity| Request::Hello {
		version: wire::VERSION,
		identity,
		kind: ClientKind::Window,
		window: String::new(),
		fresh: false,
		every: false,
	};
	let (_local, _phone) = (join(&mut daemon, 1), join(&mut daemon, 2));
	daemon.note(Note::Request(1, hello(None)));
	daemon.note(Note::Request(2, hello(Some(chain))));
	let lean = PromptConfig { style: PromptStyle::Lean, ..PromptConfig::default() };
	daemon.note(Note::Request(1, Request::PromptConfig(lean.clone())));
	daemon.note(Note::Request(1, Request::Scrollback { lines: 5_000 }));

	// The phone attaching says its own (the defaults): this machine's
	// window's stay.
	daemon.note(Note::Request(2, Request::PromptConfig(PromptConfig::default())));
	daemon.note(Note::Request(2, Request::PromptPreview(Some(PromptConfig::default()))));
	daemon.note(Note::Request(2, Request::Scrollback { lines: 100 }));
	assert_eq!(daemon.defaults.looks.prompt, lean);
	assert!(daemon.defaults.looks.preview.is_none());
	assert_eq!(daemon.defaults.looks.scrollback, 5_000);

	// Once no window of this machine is attached, the phone's apply.
	daemon.note(Note::Gone(1));
	daemon.note(Note::Request(2, Request::PromptConfig(PromptConfig::default())));
	daemon.note(Note::Request(2, Request::Scrollback { lines: 100 }));
	assert_eq!(daemon.defaults.looks.prompt, PromptConfig::default());
	assert_eq!(daemon.defaults.looks.scrollback, 100);
}

#[cfg(unix)]
#[test]
fn terminal_color_replies_follow_the_active_viewer_and_survive_its_departure() {
	use stencil_color::Rgb8;

	let run = tempfile::tempdir().expect("run dir");
	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(&run.path().join("daemon.sock"), Store::new(None), notes);
	let _dark = welcomed(&mut daemon, 1);
	let dark = stencil_term::Theme {
		foreground: Rgb8::new(0xe8, 0xec, 0xf4),
		background: Rgb8::new(0x15, 0x18, 0x20),
		..stencil_term::Theme::default()
	};
	let light = stencil_term::Theme {
		foreground: Rgb8::new(0x3b, 0x3b, 0x3b),
		background: Rgb8::new(0xf8, 0xf8, 0xf8),
		..dark
	};
	let heard_at = run.path().join("heard");
	let pane = 7;
	daemon.request(1, Request::Theme(Box::new(dark)));
	daemon.request(
		1,
		Request::Spawn(Spawn {
			pane,
			cwd: run.path().display().to_string(),
			program: String::from("/bin/sh"),
			args: [
				"-c",
				r#"stty raw -echo; : > "$1"; exec cat > "$1""#,
				"sh",
				heard_at.to_str().unwrap(),
			]
			.map(String::from)
			.to_vec(),
			cols: 80,
			rows: 24,
			theme: None,
			keep_open: false,
			prompt: None,
			plugin: None,
			limits: None,
			reopens: None,
		}),
	);
	run_until(&mut daemon, &wakeup, &[], |_, _| heard_at.exists());
	let _light = welcomed(&mut daemon, 2);
	for id in [1, 2] {
		daemon.request(id, Request::Shown { panes: vec![pane] });
	}
	daemon
		.panes
		.get_mut(&pane)
		.unwrap()
		.term
		.respond(|s| s.feed(b"\x1b[?2031h"));
	let query = |daemon: &mut Daemon| {
		let term = &mut daemon.panes.get_mut(&pane).unwrap().term;
		term.respond(|s| s.feed(b"\x1b[?996n\x1b]10;?\x07\x1b]11;?\x07"));
		term.write(b"\n");
	};
	daemon.request(1, Request::Focus);
	daemon.request(2, Request::Theme(Box::new(light)));
	query(&mut daemon); // Attaching in the background does not take over.
	daemon.request(2, Request::Focus);
	query(&mut daemon);
	daemon.request(1, Request::Focus);
	query(&mut daemon);
	daemon.request(2, Request::Focus);
	query(&mut daemon);
	daemon.note(Note::Gone(2));
	query(&mut daemon);

	let _light = welcomed(&mut daemon, 3);
	daemon.request(3, Request::Shown { panes: vec![pane] });
	daemon.request(3, Request::Theme(Box::new(light)));
	daemon.request(3, Request::Focus);
	query(&mut daemon);
	daemon.request(3, Request::CloseWindow);
	query(&mut daemon);

	// The viewer's own appearance change drops the program's colors, as its
	// screen does.
	daemon
		.panes
		.get_mut(&pane)
		.unwrap()
		.term
		.respond(|s| s.feed(b"\x1b]11;#101010\x07"));
	daemon.request(1, Request::Theme(Box::new(light)));
	query(&mut daemon);

	let mut received = String::new();
	run_until(&mut daemon, &wakeup, &[], |_, _| {
		received = std::fs::read_to_string(&heard_at).unwrap_or_default();
		received.lines().count() == 8 && received.ends_with('\n')
	});
	let dark_query = "\x1b[?997;1n\x1b]10;rgb:e8e8/ecec/f4f4\x07\x1b]11;rgb:1515/1818/2020\x07";
	let light_query = "\x1b[?997;2n\x1b]10;rgb:3b3b/3b3b/3b3b\x07\x1b]11;rgb:f8f8/f8f8/f8f8\x07";
	let dark = format!("\x1b[?997;1n{dark_query}");
	let light = format!("\x1b[?997;2n{light_query}");
	assert_eq!(received.lines().collect::<Vec<_>>(), [
		dark_query, &light, &dark, &light, &dark, &light, &dark, &light
	],);
}

#[cfg(unix)]
#[test]
fn a_pane_two_windows_show_takes_one_windows_size_and_its_surface_hears_only_that() {
	let run = tempfile::tempdir().expect("run dir");
	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(&run.path().join("daemon.sock"), Store::new(None), notes);
	let hello = Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	};
	let (_one, _two) = (join(&mut daemon, 1), join(&mut daemon, 2));
	daemon.note(Note::Request(1, hello.clone()));
	daemon.note(Note::Request(2, hello));
	// A program with a surface open that keeps what it reads.
	let heard_at = run.path().join("heard");
	let open = "\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"screen\"}\x1b\\";
	let pane = 5;
	let spawn = Spawn {
		pane,
		cwd: run.path().to_string_lossy().into_owned(),
		program: String::from("/bin/sh"),
		args: [
			"-c",
			r#"stty raw -echo; printf '%s' "$1"; exec cat > "$2""#,
			"sh",
			open,
			&heard_at.to_string_lossy(),
		]
		.map(String::from)
		.to_vec(),
		cols: 80,
		rows: 24,
		theme: None,
		keep_open: false,
		prompt: None,
		plugin: None,
		limits: None,
		reopens: None,
	};
	daemon.note(Note::Request(1, Request::Spawn(spawn)));
	run_until(&mut daemon, &wakeup, &[], |daemon, _| {
		daemon.panes[&pane]
			.term
			.screen()
			.surfaces()
			.live()
			.is_some()
	});
	let resize = |daemon: &mut Daemon, from: u64, cols: u16| {
		let (rows, width, height) = (24, cols * 8, 24 * 16);
		daemon.note(Note::Request(from, Request::Resize { pane, cols, rows, width, height }));
	};
	let cols = |daemon: &Daemon| daemon.panes[&pane].term.screen().cols();

	// The first window to size the pane holds its sizes; the other's
	// wait instead of mixing in.
	resize(&mut daemon, 1, 120);
	resize(&mut daemon, 2, 60);
	assert_eq!(cols(&daemon), 120);
	// Focus (or typing) hands them over, at the size that window asked.
	daemon.note(Note::Request(2, Request::Focus));
	assert_eq!(cols(&daemon), 60);
	resize(&mut daemon, 1, 130);
	assert_eq!(cols(&daemon), 60, "the other window's size waits");
	daemon.note(Note::Request(1, Request::Focus));
	assert_eq!(cols(&daemon), 130);
	// The holder leaving hands them back.
	daemon.note(Note::Request(2, Request::Focus));
	assert_eq!(cols(&daemon), 60);
	daemon.note(Note::Gone(2));
	assert_eq!(cols(&daemon), 130);

	// The program's surface heard each width the pane took, in order.
	let deadline = Instant::now() + Duration::from_secs(10);
	let widths = loop {
		let text = std::fs::read_to_string(&heard_at).unwrap_or_default();
		let widths: Vec<u64> = text
			.split("\x1b_tsp;e;")
			.skip(1)
			.filter_map(|event| event.split("\x1b\\").next())
			.filter_map(|json| serde_json::from_str::<serde_json::Value>(json).ok())
			.filter(|event| event["ev"] == "resize")
			.filter_map(|event| event["cols"].as_u64())
			.collect();
		if widths.len() >= 5 || Instant::now() >= deadline {
			break widths;
		}
		thread::sleep(Duration::from_millis(20));
	};
	assert_eq!(widths, [120, 60, 130, 60, 130]);
	daemon.note(Note::Request(1, Request::Kill { pane }));
}

/// A link to no program, for panes whose output a test writes.
struct Quiet;

impl stencil_term::Link for Quiet {
	fn write(&mut self, _: &[u8]) {}

	fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

	fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}
}

/// Pane `pane` of window key `window`, 20×4, whose program's output the
/// test writes ([`written`]).
pub(super) fn fed_pane(daemon: &mut Daemon, pane: u64, window: &str) {
	let inbox = Inbox::new();
	let term = Terminal::remote(stencil_term::Screen::new(20, 4), Quiet, &inbox);
	daemon.panes.insert(pane, Pane {
		term,
		open: true,
		exited: None,
		identity: daemon.local.clone(),
		cwd: PathBuf::new(),
		program: String::from("test"),
		pixels: (0, 0),
		args: Vec::new(),
		keep_open: false,
		prompt: None,
		wrote_at: Instant::now(),
		last_input_at: Instant::now(),
		window: window.to_owned(),
		handles: HandleTracker::new(),
		resume: Vec::new(),
		resume_file: None,
		typed: None,
		plugin: None,
		inbox: Some(inbox),
		running: None,
		cut_off: None,
		moved_to: None,
		tmux: FollowedTmux::default(),
		password: None,
		shadow: None,
		cc: None,
		limits: None,
		seq: 0,
		sent: Replay::default(),
		state_dirty: true,
		persisted: false,
		attention: Attention::new(),
		sleep: Sleep::Awake,
		keep_awake: false,
		instance: 1,
		last_cpu: None,
	});
}

/// Pane `pane`'s program writes `bytes`, which the daemon tees.
pub(super) fn written(daemon: &mut Daemon, pane: u64, bytes: &[u8]) {
	if let Some(inbox) = &daemon.panes[&pane].inbox {
		inbox.push(bytes);
	}
	daemon.output(pane);
}

/// A link handing what a pane's program is written to the receiver.
struct Typed(flume::Sender<Vec<u8>>);

impl stencil_term::Link for Typed {
	fn write(&mut self, bytes: &[u8]) {
		let _ = self.0.send(bytes.to_vec());
	}

	fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

	fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}
}

/// The TSP events named `ev` written to a program since the last call
/// (the others written meanwhile are dropped).
fn events_told(typed: &flume::Receiver<Vec<u8>>, ev: &str) -> Vec<serde_json::Value> {
	let written: Vec<u8> = typed.try_iter().flatten().collect();
	String::from_utf8_lossy(&written)
		.split("\x1b_tsp;e;")
		.skip(1)
		.filter_map(|event| event.split("\x1b\\").next())
		.filter_map(|json| serde_json::from_str::<serde_json::Value>(json).ok())
		.filter(|event| event["ev"] == ev)
		.collect()
}

/// The feature lists of the `features` events written to a program
/// since the last call.
fn features_told(typed: &flume::Receiver<Vec<u8>>) -> Vec<Vec<String>> {
	events_told(typed, "features")
		.into_iter()
		.map(|event| {
			event["features"]
				.as_array()
				.into_iter()
				.flatten()
				.filter_map(|f| f.as_str().map(str::to_owned))
				.collect()
		})
		.collect()
}

#[test]
fn a_window_too_old_for_the_agents_tray_takes_it_from_programs_while_attached() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let (tx, typed) = flume::unbounded();
	let p = daemon.panes.get_mut(&7).expect("the pane");
	let inbox = p.inbox.clone().expect("its inbox");
	let config = stencil_term::Config { surfaces: true, ..stencil_term::Config::default() };
	let screen = stencil_term::Screen::with_config(80, 24, config);
	p.term = Terminal::remote(screen, Typed(tx), &inbox);
	let window = hello_at(&mut daemon, 1, wire::VERSION);
	daemon.note(Note::Request(1, Request::Surfaces {
		enabled:       true,
		dark:          false,
		reduce_motion: false,
		lenses:        false,
		complete:      false,
		hour12:        false,
		fold_lines:    None,
		no_tray:       false,
		keep_commands: false,
	}));
	heard(&window);
	// omp opens its session's surface: it listens.
	written(&mut daemon, 7, b"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\"}\x1b\\");
	let tray = |daemon: &Daemon| {
		daemon.panes[&7]
			.term
			.screen()
			.surface_features()
			.contains(&"tray")
	};
	assert!(tray(&daemon));
	assert!(features_told(&typed).is_empty());
	// A phone whose Tern predates the tray attaches through the network
	// service: programs show their running work themselves while it
	// does, as it would draw every tray card as a plain list.
	let phone = join(&mut daemon, 2);
	daemon.note(Note::Request(2, Request::Hello {
		version:  wire::AGENTS_TRAY_LEVEL - 1,
		identity: Some(Identity::chain(
			Vec::new(),
			Hop::new("SHA256:k", Method::Tailscale, "phone", "desk", "me"),
		)),
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	}));
	heard(&phone);
	assert!(!tray(&daemon), "an old window is attached");
	let told = features_told(&typed);
	assert_eq!(told.len(), 1, "{told:?}");
	assert!(!told[0].iter().any(|f| f == "tray"), "{told:?}");
	assert!(told[0].iter().any(|f| f == "pace"), "only the tray goes: {told:?}");
	// The window saying its settings again changes nothing while it is.
	daemon.note(Note::Request(1, Request::Surfaces {
		enabled:       true,
		dark:          true,
		reduce_motion: false,
		lenses:        false,
		complete:      false,
		hour12:        false,
		fold_lines:    None,
		no_tray:       false,
		keep_commands: false,
	}));
	assert!(!tray(&daemon));
	assert!(features_told(&typed).is_empty());
	// It leaves: the tray comes back.
	daemon.note(Note::Gone(2));
	assert!(tray(&daemon));
	let told = features_told(&typed);
	assert_eq!(told.len(), 1, "{told:?}");
	assert!(told[0].iter().any(|f| f == "tray"), "{told:?}");
	// The window turning the Agents tray off is told by the daemon.
	daemon.note(Note::Request(1, Request::Surfaces {
		enabled:       true,
		dark:          true,
		reduce_motion: false,
		lenses:        false,
		complete:      false,
		hour12:        false,
		fold_lines:    None,
		no_tray:       true,
		keep_commands: false,
	}));
	assert!(!tray(&daemon));
	let told = features_told(&typed);
	assert_eq!(told.len(), 1, "{told:?}");
	assert!(!told[0].iter().any(|f| f == "tray"), "{told:?}");
}

#[test]
fn a_window_too_old_for_a_feature_takes_it_from_programs_while_attached() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let (tx, typed) = flume::unbounded();
	let p = daemon.panes.get_mut(&7).expect("the pane");
	let inbox = p.inbox.clone().expect("its inbox");
	let config = stencil_term::Config { surfaces: true, ..stencil_term::Config::default() };
	let screen = stencil_term::Screen::with_config(80, 24, config);
	p.term = Terminal::remote(screen, Typed(tx), &inbox);
	let window = hello_at(&mut daemon, 1, wire::VERSION);
	daemon.note(Note::Request(1, Request::Surfaces {
		enabled:       true,
		dark:          false,
		reduce_motion: false,
		lenses:        false,
		complete:      false,
		hour12:        false,
		fold_lines:    None,
		no_tray:       false,
		keep_commands: false,
	}));
	heard(&window);
	written(&mut daemon, 7, b"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\"}\x1b\\");
	let features = |daemon: &Daemon| daemon.panes[&7].term.screen().surface_features();
	assert!(features(&daemon).contains(&"jobs"));
	assert!(features_told(&typed).is_empty());
	// A phone whose Tern draws the tray but predates the job lines
	// attaches: omp sends none while it does, and keeps its tray.
	let phone = join(&mut daemon, 2);
	daemon.note(Note::Request(2, Request::Hello {
		version:  wire::JOB_LINES_LEVEL - 1,
		identity: Some(Identity::chain(
			Vec::new(),
			Hop::new("SHA256:k", Method::Tailscale, "phone", "desk", "me"),
		)),
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	}));
	heard(&phone);
	assert!(!features(&daemon).contains(&"jobs"), "an old window is attached");
	assert!(!features(&daemon).contains(&"inline"), "it predates stand-ins too");
	assert!(features(&daemon).contains(&"tray"), "it draws the tray");
	let told = features_told(&typed);
	assert_eq!(told.len(), 1, "{told:?}");
	assert!(!told[0].iter().any(|f| f == "jobs"), "{told:?}");
	assert!(told[0].iter().any(|f| f == "tray"), "only what it can't draw goes: {told:?}");
	// It leaves: the job lines come back.
	daemon.note(Note::Gone(2));
	assert!(features(&daemon).contains(&"jobs"));
	let told = features_told(&typed);
	assert_eq!(told.len(), 1, "{told:?}");
	assert!(told[0].iter().any(|f| f == "jobs"), "{told:?}");
	// One that draws job lines but a screen surface in place of the inline
	// one only as a page: omp shows its subagents inline while it is there.
	let phone = join(&mut daemon, 3);
	daemon.note(Note::Request(3, Request::Hello {
		version:  wire::INLINE_SCREEN_LEVEL - 1,
		identity: Some(Identity::chain(
			Vec::new(),
			Hop::new("SHA256:k", Method::Tailscale, "phone", "desk", "me"),
		)),
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	}));
	heard(&phone);
	let told = features_told(&typed);
	assert_eq!(told.len(), 1, "{told:?}");
	assert!(!told[0].iter().any(|f| f == "inline"), "{told:?}");
	assert!(told[0].iter().any(|f| f == "jobs"), "{told:?}");
	daemon.note(Note::Gone(3));
	let told = features_told(&typed);
	assert_eq!(told.len(), 1, "{told:?}");
	assert!(told[0].iter().any(|f| f == "inline"), "{told:?}");
	// One that sends a held key's auto-repeat: omp tells holds from the
	// repeats itself while it is there.
	let phone = join(&mut daemon, 4);
	daemon.note(Note::Request(4, Request::Hello {
		version:  wire::HOLD_LEVEL - 1,
		identity: Some(Identity::chain(
			Vec::new(),
			Hop::new("SHA256:k", Method::Tailscale, "phone", "desk", "me"),
		)),
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
	}));
	heard(&phone);
	let told = features_told(&typed);
	assert_eq!(told.len(), 1, "{told:?}");
	assert!(!told[0].iter().any(|f| f == "hold"), "{told:?}");
	assert!(told[0].iter().any(|f| f == "inline"), "{told:?}");
	daemon.note(Note::Gone(4));
	let told = features_told(&typed);
	assert_eq!(told.len(), 1, "{told:?}");
	assert!(told[0].iter().any(|f| f == "hold"), "{told:?}");
	// A phone that still activates every picker row on the first tap.
	let phone = hello_at(&mut daemon, 5, wire::PICKER_TAP_LEVEL - 1);
	heard(&phone);
	let told = features_told(&typed);
	assert_eq!(told.len(), 1, "{told:?}");
	assert!(!told[0].iter().any(|f| f == "picker-tap"), "{told:?}");
	assert!(told[0].iter().any(|f| f == "links"), "{told:?}");
	daemon.note(Note::Gone(5));
	let told = features_told(&typed);
	assert_eq!(told.len(), 1, "{told:?}");
	assert!(told[0].iter().any(|f| f == "picker-tap"), "{told:?}");
}

/// The `visible` of each `visible` event written to a program since the
/// last call.
fn sight_told(typed: &flume::Receiver<Vec<u8>>) -> Vec<bool> {
	events_told(typed, "visible")
		.iter()
		.filter_map(|event| event["visible"].as_bool())
		.collect()
}

/// The `shown` of each `checkout` event written to a program since the
/// last call.
fn checkout_told(typed: &flume::Receiver<Vec<u8>>) -> Vec<bool> {
	events_told(typed, "checkout")
		.iter()
		.filter_map(|event| event["shown"].as_bool())
		.collect()
}

#[test]
fn a_program_hears_the_checkout_word_of_the_window_its_sizes_come_from() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let (tx, typed) = flume::unbounded();
	let p = daemon.panes.get_mut(&7).expect("the pane");
	let inbox = p.inbox.clone().expect("its inbox");
	let config = stencil_term::Config { surfaces: true, ..stencil_term::Config::default() };
	let screen = stencil_term::Screen::with_config(80, 24, config);
	p.term = Terminal::remote(screen, Typed(tx), &inbox);
	let _desk = welcomed(&mut daemon, 1);
	let _phone = welcomed(&mut daemon, 2);
	written(&mut daemon, 7, b"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\"}\x1b\\");
	let size = |daemon: &mut Daemon, id: u64| {
		daemon.note(Note::Request(id, Request::Resize {
			pane:   7,
			cols:   80,
			rows:   24,
			width:  800,
			height: 480,
		}));
	};
	let say = |daemon: &mut Daemon, id: u64, shown: bool| {
		daemon.note(Note::Request(id, Request::Checkout { pane: 7, shown }));
	};
	// The desk sized the pane first: its word goes, not the phone's.
	size(&mut daemon, 1);
	size(&mut daemon, 2);
	say(&mut daemon, 1, true);
	say(&mut daemon, 2, false);
	assert_eq!(checkout_told(&typed), [true]);
	say(&mut daemon, 1, true);
	assert!(checkout_told(&typed).is_empty(), "told once");
	// The user works on the phone: its sizes and its word apply.
	daemon.note(Note::Request(2, Request::Focus));
	assert_eq!(checkout_told(&typed), [false], "the phone took the sizes");
	// The phone leaves: the desk takes the sizes back, and the program hears
	// its word without the desk saying it again.
	daemon.note(Note::Gone(2));
	assert_eq!(checkout_told(&typed), [true], "the phone left");
	// omp starts again: its new surface hears it.
	written(
		&mut daemon,
		7,
		b"\x1b_tsp;x;{\"id\":\"s1\"}\x1b\\\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\"}\x1b\\",
	);
	assert_eq!(checkout_told(&typed), [true], "a new surface");
	written(&mut daemon, 7, b"\x1b_tsp;f;{\"sf\":\"s1\",\"s\":1,\"ops\":[]}\x1b\\");
	assert!(checkout_told(&typed).is_empty(), "a frame changes nothing");
	// A window below the checkout level tells its programs itself: holding
	// the sizes, it has no say here.
	let _old = hello_at(&mut daemon, 3, wire::CHECKOUT_LEVEL - 1);
	size(&mut daemon, 3);
	say(&mut daemon, 3, false);
	daemon.note(Note::Request(3, Request::Focus));
	assert!(checkout_told(&typed).is_empty(), "an old window holds the sizes");
}

#[test]
fn a_program_hears_its_pane_hidden_once_no_window_shows_it() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let (tx, typed) = flume::unbounded();
	let p = daemon.panes.get_mut(&7).expect("the pane");
	let inbox = p.inbox.clone().expect("its inbox");
	let config = stencil_term::Config { surfaces: true, ..stencil_term::Config::default() };
	let screen = stencil_term::Screen::with_config(80, 24, config);
	p.term = Terminal::remote(screen, Typed(tx), &inbox);
	let _desk = welcomed(&mut daemon, 1);
	let _laptop = welcomed(&mut daemon, 2);
	written(&mut daemon, 7, b"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\"}\x1b\\");
	let show = |daemon: &mut Daemon, id: u64, panes: Vec<u64>| {
		daemon.note(Note::Request(id, Request::Shown { panes }));
	};
	show(&mut daemon, 1, vec![7]);
	show(&mut daemon, 2, vec![7]);
	assert!(sight_told(&typed).is_empty(), "shown");
	// One window goes out of sight while the other still shows the pane.
	show(&mut daemon, 1, Vec::new());
	assert!(sight_told(&typed).is_empty(), "the other shows it");
	show(&mut daemon, 2, Vec::new());
	assert_eq!(sight_told(&typed), [false], "no window shows it");
	show(&mut daemon, 2, Vec::new());
	assert!(sight_told(&typed).is_empty(), "told once");
	show(&mut daemon, 1, vec![7]);
	assert_eq!(sight_told(&typed), [true], "back in sight");
	// A window below the sight level tells its programs itself: while it
	// is attached every pane counts as shown.
	show(&mut daemon, 1, Vec::new());
	assert_eq!(sight_told(&typed), [false]);
	let _old = hello_at(&mut daemon, 3, wire::SURFACE_SIGHT_LEVEL - 1);
	assert_eq!(sight_told(&typed), [true], "an old window attached");
	show(&mut daemon, 3, Vec::new());
	assert!(sight_told(&typed).is_empty(), "an old window shows every pane");
}

#[test]
fn a_daemon_acknowledges_hidden_and_detached_pane_frames_so_programs_never_stall() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let (tx, typed) = flume::unbounded();
	let p = daemon.panes.get_mut(&7).expect("the pane");
	let inbox = p.inbox.clone().expect("its inbox");
	let config = stencil_term::Config { surfaces: true, ..stencil_term::Config::default() };
	let screen = stencil_term::Screen::with_config(80, 24, config);
	p.term = Terminal::remote(screen, Typed(tx), &inbox);
	let _desk = welcomed(&mut daemon, 1);
	let _laptop = welcomed(&mut daemon, 2);
	let take_events = || -> Vec<serde_json::Value> {
		let written: Vec<u8> = typed.try_iter().flatten().collect();
		String::from_utf8_lossy(&written)
			.split("\x1b_tsp;e;")
			.skip(1)
			.filter_map(|event| event.split("\x1b\\").next())
			.filter_map(|json| serde_json::from_str::<serde_json::Value>(json).ok())
			.collect()
	};
	let acks_in = |events: &[serde_json::Value]| -> Vec<u64> {
		events
			.iter()
			.filter(|e| e["ev"] == "ack")
			.filter_map(|e| e["s"].as_u64())
			.collect()
	};
	let visible_in = |events: &[serde_json::Value]| -> Vec<bool> {
		events
			.iter()
			.filter(|e| e["ev"] == "visible")
			.filter_map(|e| e["visible"].as_bool())
			.collect()
	};
	let show = |daemon: &mut Daemon, id: u64, panes: Vec<u64>| {
		daemon.note(Note::Request(id, Request::Shown { panes }));
	};
	written(&mut daemon, 7, b"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\"}\x1b\\");
	show(&mut daemon, 1, vec![7]);
	show(&mut daemon, 2, vec![7]);
	// While shown, the daemon waits for windows to draw and acknowledge frames.
	written(&mut daemon, 7, b"\x1b_tsp;f;{\"sf\":\"s1\",\"s\":1,\"ops\":[]}\x1b\\");
	written(&mut daemon, 7, b"\x1b_tsp;f;{\"sf\":\"s1\",\"s\":2,\"ops\":[]}\x1b\\");
	assert!(take_events().is_empty(), "shown frames wait for a window draw");
	// One window hides it while the other still shows it.
	show(&mut daemon, 1, Vec::new());
	assert!(take_events().is_empty(), "still shown by the other window");
	// Once no window shows it, the daemon acknowledges already-applied frames
	// immediately and tells the program it is hidden.
	show(&mut daemon, 2, Vec::new());
	let events = take_events();
	assert_eq!(acks_in(&events), [2], "unacked frames applied before hide are acked now");
	assert_eq!(visible_in(&events), [false]);
	// Further frames while hidden are acknowledged as they apply.
	for seq in 3..=5 {
		let msg = format!("\x1b_tsp;f;{{\"sf\":\"s1\",\"s\":{seq},\"ops\":[]}}\x1b\\");
		written(&mut daemon, 7, msg.as_bytes());
		assert_eq!(acks_in(&take_events()), [seq], "hidden frame {seq}");
	}
	// A new surface opened while the pane is already unseen hears visible:false
	// and has its frames acknowledged immediately.
	written(
		&mut daemon,
		7,
		b"\x1b_tsp;x;{\"id\":\"s1\"}\x1b\\\x1b_tsp;o;{\"id\":\"s2\",\"mode\":\"inline\"}\x1b\\",
	);
	assert_eq!(visible_in(&take_events()), [false], "new surface on unseen pane");
	written(&mut daemon, 7, b"\x1b_tsp;f;{\"sf\":\"s2\",\"s\":1,\"ops\":[]}\x1b\\");
	assert_eq!(acks_in(&take_events()), [1], "new surface frame acked while unseen");
	// Returning to sight stops daemon auto-acking so windows own backpressure.
	show(&mut daemon, 1, vec![7]);
	assert_eq!(visible_in(&take_events()), [true]);
	daemon.note(Note::Gone(2));
	assert!(take_events().is_empty(), "window 1 still shows pane 7");
	written(&mut daemon, 7, b"\x1b_tsp;f;{\"sf\":\"s2\",\"s\":2,\"ops\":[]}\x1b\\");
	assert!(take_events().is_empty(), "shown again: waits for window draw");
	// Once the last window disconnects, the pane becomes unseen and frames are
	// acknowledged on the daemon so detached programs never stall.
	daemon.note(Note::Gone(1));
	let events = take_events();
	assert_eq!(acks_in(&events), [2], "detaching the last window acks applied frames");
	assert_eq!(visible_in(&events), [false]);
	written(&mut daemon, 7, b"\x1b_tsp;f;{\"sf\":\"s2\",\"s\":3,\"ops\":[]}\x1b\\");
	assert_eq!(acks_in(&take_events()), [3], "detached frame acked immediately");
}

#[test]
fn a_window_ack_for_a_surface_its_program_closed_meanwhile_never_reaches_the_shell() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let (tx, typed) = flume::unbounded();
	let p = daemon.panes.get_mut(&7).expect("the pane");
	let inbox = p.inbox.clone().expect("its inbox");
	let config = stencil_term::Config { surfaces: true, ..stencil_term::Config::default() };
	let screen = stencil_term::Screen::with_config(80, 24, config);
	p.term = Terminal::remote(screen, Typed(tx), &inbox);
	let _window = welcomed(&mut daemon, 1);
	daemon.note(Note::Request(1, Request::Shown { panes: vec![7] }));
	let take = || -> Vec<u8> { typed.try_iter().flatten().collect() };
	let input = |daemon: &mut Daemon, bytes: &'static [u8]| {
		daemon.note(Note::Request(1, Request::Input { pane: 7, bytes: Bytes::from_static(bytes) }));
	};
	let ack = |s: u64| format!("\x1b_tsp;e;{{\"ev\":\"ack\",\"sf\":\"s:1\",\"s\":{s}}}\x1b\\");
	written(&mut daemon, 7, b"\x1b_tsp;o;{\"id\":\"s:1\",\"mode\":\"flow\"}\x1b\\");
	written(&mut daemon, 7, b"\x1b_tsp;f;{\"sf\":\"s:1\",\"s\":1,\"ops\":[]}\x1b\\");
	written(&mut daemon, 7, b"\x1b_tsp;f;{\"sf\":\"s:1\",\"s\":2,\"ops\":[]}\x1b\\");
	take();
	// The window drew frame 1 while the surface was open: omp reads it.
	input(&mut daemon, b"\x1b_tsp;e;{\"ev\":\"ack\",\"sf\":\"s:1\",\"s\":1}\x1b\\");
	assert_eq!(String::from_utf8_lossy(&take()), ack(1));
	// omp closes its surface and exits; the window, a network trip behind,
	// draws frame 2 and acks it. The shell would read that as typed text.
	written(&mut daemon, 7, b"\x1b_tsp;x;{\"id\":\"s:1\",\"keep\":true}\x1b\\");
	take();
	input(&mut daemon, b"\x1b_tsp;e;{\"ev\":\"ack\",\"sf\":\"s:1\",\"s\":2}\x1b\\");
	assert_eq!(take(), b"", "the ack for the closed surface is dropped");
	// What the user types around such an event still reaches the shell.
	input(&mut daemon, b"ls\x1b_tsp;e;{\"ev\":\"resize\",\"cols\":80}\x1b\\\r");
	assert_eq!(take(), b"ls\r");
}

/// Window `id` of the first key saying hello at protocol level
/// `version`; its welcome waits on the receiver.
fn hello_at(daemon: &mut Daemon, id: u64, version: u32) -> Frames {
	let rx = join(daemon, id);
	daemon.note(Note::Request(id, Request::Hello {
		version,
		identity: None,
		kind: ClientKind::Window,
		window: String::new(),
		fresh: false,
		every: false,
	}));
	rx
}

/// Client `id` asks to sync pane `pane` from output `have` of run
/// `epoch`; what it hears.
fn synced(
	daemon: &mut Daemon,
	rx: &Frames,
	id: u64,
	pane: u64,
	epoch: u64,
	have: Option<u64>,
) -> Vec<Reply> {
	daemon.note(Note::Request(id, Request::Sync { pane, epoch, have }));
	applied(daemon, rx, id)
}

/// Reads replies as a viewer that immediately applies its pane frames.
fn applied(daemon: &mut Daemon, rx: &Frames, id: u64) -> Vec<Reply> {
	let mut replies = Vec::new();
	for reply in received(rx) {
		match reply {
			Reply::PaneReceipt { pane, bytes } => daemon.pane_credit(id, pane, bytes),
			Reply::Output { pane, bytes, seq, credit } if credit != 0 => {
				daemon.pane_credit(id, pane, credit);
				replies.push(Reply::Output { pane, bytes, seq, credit: 0 });
			},
			reply => replies.push(reply),
		}
	}
	replies
}

/// The replies on pane `pane`'s stream among `replies`.
fn of_pane(replies: Vec<Reply>, pane: u64) -> Vec<Reply> {
	replies
		.into_iter()
		.filter(|r| r.route() == Some(Route::Pane(pane)))
		.collect()
}

/// The output counts and bytes among `replies`.
fn outputs(replies: &[Reply]) -> Vec<(u64, Bytes)> {
	replies
		.iter()
		.filter_map(|r| match r {
			Reply::Output { seq, bytes, .. } => Some((*seq, bytes.clone())),
			_ => None,
		})
		.collect()
}

#[test]
fn a_pulling_window_is_welcomed_with_the_panes_and_an_older_one_with_their_screens() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	fed_pane(&mut daemon, 8, "");
	fed_pane(&mut daemon, 9, "other");
	let new = hello_at(&mut daemon, 1, wire::VERSION);
	let replies = heard(&new);
	let [Reply::Welcome { panes: 0, .. }, Reply::Panes { epoch, panes }] = &replies[..] else {
		panic!("welcome, then the panes: {replies:?}");
	};
	assert_eq!((*epoch, &panes[..]), (daemon.epoch, &[7, 8][..]));
	let old = hello_at(&mut daemon, 2, wire::PULL_LEVEL - 1);
	let kinds: Vec<String> = heard(&old)
		.iter()
		.map(|r| match r {
			Reply::Welcome { panes, .. } => format!("welcome {panes}"),
			Reply::Snapshot { pane, .. } => format!("snapshot {pane}"),
			Reply::History { pane, .. } => format!("history {pane}"),
			Reply::PasswordInput { pane, .. } => format!("password {pane}"),
			other => format!("{other:?}"),
		})
		.collect();
	assert_eq!(kinds, [
		"welcome 2",
		"snapshot 7",
		"snapshot 8",
		"history 7",
		"history 8",
		"password 7",
		"password 8"
	]);
	// The older window hears the output, counted; the one that has not
	// synced the pane does not.
	written(&mut daemon, 7, b"hi");
	assert!(heard(&new).is_empty());
	assert_eq!(outputs(&heard(&old)), [(1, Bytes::from_static(b"hi"))]);
}

#[test]
fn a_copy_in_a_pane_reaches_the_clipboard_of_the_window_showing_it() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let window = hello_at(&mut daemon, 1, wire::VERSION);
	heard(&window);
	let epoch = daemon.epoch;
	synced(&mut daemon, &window, 1, 7, epoch, None);
	// What `tern copy`, and `pbcopy` in a pane opened from another
	// machine, writes; the window's mirror of the pane (wherever the
	// window runs) takes it from the output it is sent.
	let text = "naïve\ttext\nfrom the host";
	written(&mut daemon, 7, &crate::daemon::copy::osc52(text.as_bytes()));
	let inbox = Inbox::new();
	for (_, bytes) in outputs(&heard(&window)) {
		inbox.push(&bytes);
	}
	let mut mirror = Terminal::remote(stencil_term::Screen::new(20, 4), Quiet, &inbox);
	mirror.pump();
	let copies: Vec<_> = mirror
		.events()
		.into_iter()
		.filter_map(|event| match event {
			stencil_term::Event::ClipboardWrite { target, data } => Some((target, data)),
			_ => None,
		})
		.collect();
	let [(stencil_term::ClipboardTarget::Clipboard, data)] = &copies[..] else {
		panic!("one clipboard write: {copies:?}");
	};
	let plain = data.iter().find(|(mime, _)| mime.starts_with("text/plain"));
	assert_eq!(plain.map(|(_, bytes)| &bytes[..]), Some(text.as_bytes()));
}

#[test]
fn a_pulling_window_hears_a_pane_once_synced_and_every_output_counted() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let new = welcomed(&mut daemon, 1);
	let old = hello_at(&mut daemon, 2, wire::PULL_LEVEL - 1);
	heard(&old);
	written(&mut daemon, 7, b"one\r\n");
	assert!(heard(&new).is_empty());
	let epoch = daemon.epoch;
	let replies = synced(&mut daemon, &new, 1, 7, epoch, None);
	let [
		Reply::Snapshot { pane: 7, screen, .. },
		Reply::PasswordInput { pane: 7, on: false },
		Reply::Synced { pane: 7, seq: 1, lines: 0, replayed: false, gone: false, .. },
	] = &replies[..]
	else {
		panic!("the screen, then in sync after output 1: {replies:?}");
	};
	let screen =
		stencil_term::Screen::restore(screen, stencil_term::Config::default()).expect("restores");
	assert!(screen.scrollback_text().starts_with("one\n"), "{:?}", screen.scrollback_text());
	// An output still inside an APC string tees no bytes yet: a window
	// that pulls hears its count all the same, an older one nothing.
	written(&mut daemon, 7, b"\x1b_X");
	written(&mut daemon, 7, b"\x1b\\two");
	let seen = outputs(&heard(&new));
	assert_eq!(seen.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(), [2, 3]);
	assert!(seen[0].1.is_empty() && seen[1].1.ends_with(b"two"), "{seen:?}");
	let older = outputs(&heard(&old));
	assert_eq!(older.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(), [1, 3]);
}

#[test]
fn a_window_resuming_a_pane_gets_again_only_the_output_it_missed() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let epoch = daemon.epoch;
	fed_pane(&mut daemon, 7, "");
	let first = welcomed(&mut daemon, 1);
	synced(&mut daemon, &first, 1, 7, epoch, None);
	written(&mut daemon, 7, b"one\r\n");
	written(&mut daemon, 7, b"two\r\n");
	let have = outputs(&heard(&first)).last().map(|(seq, _)| *seq);
	assert_eq!(have, Some(2));
	daemon.note(Note::Gone(1));
	written(&mut daemon, 7, b"three\r\n");
	written(&mut daemon, 7, b"four\r\n");
	let again = welcomed(&mut daemon, 2);
	let replies = synced(&mut daemon, &again, 2, 7, epoch, have);
	let [
		Reply::Output { seq: 3, bytes: three, .. },
		Reply::Output { seq: 4, bytes: four, .. },
		Reply::Synced {
			pane: 7, seq: 4, lines: 0, replayed: true, gone: false, generation: 0, ..
		},
	] = &replies[..]
	else {
		panic!("outputs 3 and 4 again, then in sync: {replies:?}");
	};
	assert_eq!((&three[..], &four[..]), (&b"three\r\n"[..], &b"four\r\n"[..]));
	// Nothing missed: in sync at once.
	let replies = synced(&mut daemon, &again, 2, 7, epoch, Some(4));
	assert!(matches!(&replies[..], [Reply::Synced { seq: 4, replayed: true, .. }]), "{replies:?}");
	// From then on its output comes live.
	written(&mut daemon, 7, b"five");
	assert_eq!(outputs(&heard(&again)), [(5, Bytes::from_static(b"five"))]);
}

#[test]
fn a_resume_takes_the_screen_from_another_run_past_the_count_dropped_or_dearer() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let epoch = daemon.epoch;
	fed_pane(&mut daemon, 7, "");
	let window = welcomed(&mut daemon, 1);
	written(&mut daemon, 7, b"one\r\n");
	let fresh = |replies: &[Reply]| {
		matches!(replies, [
			Reply::Snapshot { pane: 7, .. },
			Reply::PasswordInput { pane: 7, .. },
			Reply::Synced { pane: 7, replayed: false, gone: false, .. },
		])
	};
	// Another run's count, or one past the pane's.
	for (epoch, have) in [(epoch ^ 1, Some(1)), (epoch, Some(2))] {
		let replies = synced(&mut daemon, &window, 1, 7, epoch, have);
		assert!(fresh(&replies), "{replies:?}");
	}
	// Output the window missed costing more than the screen, which a 20×4
	// grid keeps small.
	let long = |n: usize| format!("{n:04} {}\r\n", "x".repeat(2000));
	for n in 0..64 {
		written(&mut daemon, 7, long(n).as_bytes());
	}
	applied(&mut daemon, &window, 1);
	let kept = daemon.panes[&7].sent.since(1).expect("all kept");
	assert!(kept.iter().map(SharedFrame::len).sum::<usize>() > CHEAP_REPLAY);
	let replies = synced(&mut daemon, &window, 1, 7, epoch, Some(1));
	assert!(fresh(&replies), "{:?}", replies.len());
	// More output than a pane keeps.
	for n in 0..600 {
		written(&mut daemon, 7, long(n).as_bytes());
	}
	applied(&mut daemon, &window, 1);
	assert!(daemon.panes[&7].sent.since(65).is_none(), "the oldest went");
	let replies = synced(&mut daemon, &window, 1, 7, epoch, Some(65));
	assert!(fresh(&replies), "{:?}", replies.len());
}

#[test]
fn image_references_spend_one_reservation_without_blocking_ordinary_traffic() {
	use stencil_encoding::base64::{Engine as _, STANDARD};

	let (_, notes) = channel().unwrap();
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	fed_pane(&mut daemon, 8, "");
	let slow = hello_at(&mut daemon, 1, wire::CREDIT_LEVEL);
	let fast = hello_at(&mut daemon, 2, wire::OUTPUT_CREDIT_LEVEL);
	let epoch = daemon.epoch;
	for (id, rx) in [(1, &slow), (2, &fast)] {
		heard(rx);
		synced(&mut daemon, rx, id, 7, epoch, None);
	}
	synced(&mut daemon, &slow, 1, 8, epoch, None);
	written(&mut daemon, 7, b"before");
	heard(&slow);
	heard(&fast);
	let before = daemon.clients[&1].view.in_flight(7);
	assert!(before > 0, "leave the preceding ordinary output unacknowledged");

	const SMALL: &str = "\x1b_Ga=t,i=1,q=2,f=32,s=1,v=1;AAAAAA==\x1b\\";
	const PIXELS: usize = 1024 * 1024 * 4;
	let payload = STANDARD.encode(miniz_oxide::deflate::compress_to_vec_zlib(&vec![0; PIXELS], 6));
	let group = format!("{SMALL}\x1b_Ga=t,i=2,q=2,f=32,s=1024,v=1024,o=z;{payload}\x1b\\");
	let read_group = |rx: &Frames, seq, first, inline| {
		let mut frames = received(rx);
		for (serial, size) in [(first, 4), (first + 1, PIXELS)] {
			assert!(matches!(frames.next(), Some(Reply::Image { serial: n, pixels, .. })
				if n == serial && pixels.len() == size));
		}
		let Some(Reply::Output { seq: n, bytes, credit, .. }) = frames.next() else {
			panic!("the images must be followed immediately by their references");
		};
		assert_eq!(n, seq);
		let refs = format!("\x1b_tern;img;{first}\x1b\\\x1b_tern;img;{}\x1b\\", first + 1);
		assert_eq!(bytes.as_ref(), refs.as_bytes());
		let charge = if inline {
			credit
		} else {
			assert_eq!(credit, 0);
			let Some(Reply::PaneReceipt { pane: 7, bytes }) = frames.next() else {
				panic!("one legacy receipt after the group's output");
			};
			bytes
		};
		assert!(charge > PIXELS as u64 && frames.next().is_none());
		charge
	};
	written(&mut daemon, 7, group.as_bytes());
	let bulk = read_group(&slow, 2, 0, false);
	assert_eq!(read_group(&fast, 2, 0, true), bulk);
	assert_eq!(daemon.clients[&1].view.in_flight(7), before + bulk);

	// Ordinary deliveries can also *follow* the bulk in the same stream.
	written(&mut daemon, 7, SMALL.as_bytes());
	let trailing = daemon.clients[&1].view.in_flight(7) - before - bulk;
	assert!(trailing > 0);
	heard(&slow);
	heard(&fast);
	// A reconnect exactly at the large group's output needs only the
	// next group's image and plain output, never the prior pixels/credit.
	let again = hello_at(&mut daemon, 3, wire::OUTPUT_CREDIT_LEVEL);
	heard(&again);
	daemon.sync(3, 7, epoch, Some(2));
	let replay: Vec<_> = received(&again).collect();
	assert!(matches!(replay.as_slice(), [
		Reply::Image { serial: 2, .. },
		Reply::Output { seq: 3, credit: 0, .. },
		Reply::Synced { seq: 3, replayed: true, .. },
		Reply::PaneReceipt { .. },
	]));
	daemon.note(Note::Gone(3));

	// Only the fast viewer has paid for the first bulk. One byte still
	// outstanding must prevent *even the small first image* of group two.
	daemon.pane_credit(2, 7, before + bulk);
	daemon.pane_credit(1, 7, before + bulk - 1);
	written(&mut daemon, 7, group.as_bytes());
	read_group(&fast, 4, 3, true);
	assert!(received(&slow).next().is_none());
	assert_eq!(daemon.clients[&1].view.in_flight(7), 1 + trailing);
	assert!(daemon.clients[&1].pane_paused(7));
	written(&mut daemon, 8, b"other pane");
	daemon.request(1, Request::Inspect { id: 9 });
	assert!(matches!(applied(&mut daemon, &slow, 1).as_slice(), [
		Reply::Output { pane: 8, .. },
		Reply::Inspect { id: 9, .. },
	]));
	daemon.pane_credit(1, 7, 1);
	assert!(received(&slow).next().is_none(), "wait for the whole old inbox");
	daemon.pane_credit(1, 7, trailing);
	assert!(
		applied(&mut daemon, &slow, 1)
			.iter()
			.any(|r| matches!(r, Reply::Synced { pane: 7, seq: 4, replayed: false, .. }))
	);
}

#[test]
fn ordinary_relay_frames_in_a_bulk_still_leave_room_for_other_panes_and_control() {
	let (_, notes) = channel().unwrap();
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let rx = hello_at(&mut daemon, 1, wire::CREDIT_LEVEL);
	heard(&rx);
	let client = daemon.clients.get_mut(&1).unwrap();
	let pixels = Bytes::from(vec![0; 5 << 20]);
	let image = SharedFrame::split(Bytes::from_static(b"head"), pixels.clone());
	let output = SharedFrame::split(Bytes::from_static(b"head"), pixels.slice(..7 << 19));
	let small = SharedFrame::from(Bytes::from_static(b"headsmall"));
	let group = [&image, &image, &small];
	let bulk = group.iter().copied().map(pane_charge).sum();
	let ordinary = pane_charge(&output);
	assert!(client.send_pane_batch(7, bulk, group.iter().copied()));
	rx.try_iter().for_each(drop); // daemon socket drained; remote writers haven't
	assert!(!client.send_pane_batch(8, ordinary, std::iter::once(&output)));
	assert!(client.send_pane_batch(8, pane_charge(&small), std::iter::once(&small)));
	assert!(client.send_pane_batch(9, pane_charge(&small), std::iter::once(&small)));
	assert!(client.conn.tx.send(Bytes::from_static(b"control")).is_ok());

	client.credit_pane(7, bulk);
	for pane in [8, 9] {
		assert!(client.send_pane_batch(pane, ordinary, std::iter::once(&output)));
	}
	rx.try_iter().for_each(drop);
	assert!(
		!client.send_pane_batch(7, bulk, group.iter().copied()),
		"also account for ordinary traffic sent before the group"
	);
	assert!(rx.is_empty(), "admit none of a group that would overflow the relay");
}

#[test]
fn a_checkpoint_can_restore_an_image_larger_than_one_wire_frame() {
	use stencil_encoding::base64::{Engine as _, STANDARD};

	const FRAME: usize = 128;
	let mut screen = stencil_term::Screen::new(20, 4);
	let pixels: Vec<u8> = (0..32 * 32 * 4).map(|n| (n % 251) as u8).collect();
	let image = format!("\x1b_Ga=t,i=1,q=2,f=32,s=32,v=32;{}\x1b\\", STANDARD.encode(&pixels));
	screen.feed(image.as_bytes());
	let checkpoint = Bytes::from(screen.save_live());
	assert!(checkpoint.len() > FRAME);
	let mut parts = Vec::new();
	assert!(
		checkpoint_body(&mut parts, 7, checkpoint.clone(), FRAME, checkpoint.len() - 1).is_none()
	);
	assert!(parts.is_empty(), "check the aggregate limit before framing the first part");
	let body = checkpoint_body(&mut parts, 7, checkpoint.clone(), FRAME, checkpoint.len()).unwrap();
	assert!(body.is_empty() && parts.len() > 1);
	let (tx, rx) = Budget::default().channel();
	assert!(parts.iter().all(|part| part.len() <= FRAME));
	tx.try_send_pane_batch(&parts, 0).unwrap();
	let mut saved = Vec::new();
	for reply in received(&rx) {
		let Reply::CheckpointPart { pane: 7, bytes } = reply else {
			panic!("split checkpoint")
		};
		saved.extend_from_slice(&bytes);
	}
	assert_eq!(saved.as_slice(), checkpoint.as_ref());
	let restored = stencil_term::Screen::restore(&saved, Default::default()).unwrap();
	assert_eq!(restored.graphics_images()[0].pixels, screen.graphics_images()[0].pixels);
}

#[tokio::test]
async fn an_unencodable_image_disconnects_pre_credit_viewers_before_its_reference() {
	let budget = Budget::default();
	let (tx, rx) = budget.channel();
	// Exercise the wire size check with a small ceiling rather than
	// allocating 256 MiB just for an over-limit image.
	let image = Reply::Image {
		pane:    1,
		serial:  2,
		command: Bytes::new(),
		width:   8,
		height:  8,
		opaque:  false,
		pixels:  Bytes::from(vec![0; 8 * 8 * 4]),
	};
	let missing = shared_frame(&image, 256);
	assert!(missing.is_none());
	let output = shared_frame(
		&Reply::Output {
			pane:   1,
			seq:    3,
			bytes:  Bytes::from_static(b"\x1b_tern;img;2\x1b\\"),
			credit: 0,
		},
		256,
	);
	assert!(output.is_some());
	let prefix = shared_frame(&image, 1024);
	assert!(prefix.is_some());
	send_unmetered_assets(&tx, &[prefix, missing], Some(&output));
	assert!(rx.is_empty(), "neither a partial prefix nor its reference is queued");
	assert!(tx.send(Bytes::new()).is_err(), "no later output on the damaged stream");
	budget.overflowed().await;
}

#[test]
fn an_oversized_image_missed_while_unsynced_requires_a_snapshot() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let epoch = daemon.epoch;
	fed_pane(&mut daemon, 7, "");
	let window = hello_at(&mut daemon, 1, wire::VERSION);
	heard(&window);
	written(&mut daemon, 7, b"before");
	let image = Reply::Image {
		pane:    7,
		serial:  1,
		command: Bytes::new(),
		width:   512,
		height:  512,
		opaque:  false,
		pixels:  Bytes::from(vec![0; replay::REPLAY_CAP]),
	};
	daemon.tell_pane(7, &image);
	written(&mut daemon, 7, b"after");
	assert!(of_pane(heard(&window), 7).is_empty());
	let replies = synced(&mut daemon, &window, 1, 7, epoch, Some(1));
	assert!(matches!(replies.last(), Some(Reply::Synced { seq: 2, replayed: false, .. })));
	// Too large to replay is not too large to send live.
	daemon.tell_pane(7, &image);
	assert_eq!(heard(&window), [image]);
	assert!(daemon.panes[&7].sent.since(2).is_none());
}

#[test]
fn syncing_a_pane_the_window_may_not_show_finds_it_gone() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let epoch = daemon.epoch;
	fed_pane(&mut daemon, 7, "other");
	let window = welcomed(&mut daemon, 1);
	for pane in [7, 8] {
		assert_eq!(synced(&mut daemon, &window, 1, pane, epoch, None), [Reply::Synced {
			pane,
			seq: 0,
			lines: 0,
			replayed: false,
			gone: true,
			generation: 0,
			child_pid: None,
		}]);
	}
	written(&mut daemon, 7, b"hi");
	assert!(heard(&window).is_empty());
}

/// A structure naming a pane another window key runs takes it over, as
/// one window of a process hands a pane to another: the taking key's
/// windows have it listed and sync its screen, output and all; the
/// giving key's have it listed no more, find it gone and hear none of
/// its output; its program runs on.
#[test]
fn a_structure_naming_another_keys_pane_takes_it_with_its_screen() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let epoch = daemon.epoch;
	let hello = |window: &str| Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   window.to_owned(),
		fresh:    false,
		every:    false,
	};
	let listed = |replies: Vec<Reply>| -> Vec<Vec<u64>> {
		replies
			.into_iter()
			.filter_map(|r| match r {
				Reply::Panes { epoch: run, panes } if run == epoch => Some(panes),
				_ => None,
			})
			.collect()
	};
	fed_pane(&mut daemon, 7, "quick");
	fed_pane(&mut daemon, 8, "main");
	let giver = join(&mut daemon, 1);
	daemon.note(Note::Request(1, hello("quick")));
	let taker = join(&mut daemon, 2);
	daemon.note(Note::Request(2, hello("main")));
	assert_eq!(listed(heard(&giver)), [vec![7]]);
	assert_eq!(listed(heard(&taker)), [vec![8]]);
	synced(&mut daemon, &giver, 1, 7, epoch, None);
	written(&mut daemon, 7, b"kept\r\n");
	assert_eq!(outputs(&heard(&giver)).len(), 1);
	// The giving window publishes itself without the pane (nothing
	// changes hands yet), then the taking one names it.
	daemon.note(Note::Request(1, Request::Layout(String::from(r#"{"panes":[]}"#))));
	assert!(heard(&taker).is_empty());
	assert!(listed(heard(&giver)).is_empty());
	let taking = String::from(r#"{"panes":[{"id":8},{"id":7}]}"#);
	daemon.note(Note::Request(2, Request::Layout(taking)));
	assert_eq!(listed(heard(&taker)), [vec![7, 8]]);
	assert_eq!(listed(heard(&giver)), [Vec::<u64>::new()]);
	let replies = synced(&mut daemon, &taker, 2, 7, epoch, None);
	let [
		Reply::Snapshot { pane: 7, screen, .. },
		Reply::PasswordInput { pane: 7, .. },
		Reply::Synced { pane: 7, seq: 1, replayed: false, gone: false, .. },
	] = &replies[..]
	else {
		panic!("the pane's screen, in sync after output 1: {replies:?}");
	};
	let screen =
		stencil_term::Screen::restore(screen, stencil_term::Config::default()).expect("restores");
	assert!(screen.scrollback_text().starts_with("kept\n"), "{:?}", screen.scrollback_text());
	assert_eq!(synced(&mut daemon, &giver, 1, 7, epoch, Some(1)), [Reply::Synced {
		pane:       7,
		seq:        0,
		lines:      0,
		replayed:   false,
		gone:       true,
		generation: 0,
		child_pid:  None,
	}]);
	written(&mut daemon, 7, b"on");
	assert!(heard(&giver).is_empty(), "the giving window hears it no more");
	assert_eq!(outputs(&heard(&taker)), [(2, Bytes::from_static(b"on"))]);
	assert!(daemon.panes.contains_key(&7), "its program runs on");
	// Handed back, it reaches the window that had it in sync before only
	// once that window syncs it again, from its screen.
	daemon.note(Note::Request(1, Request::Layout(String::from(r#"{"panes":[{"id":7}]}"#))));
	assert_eq!(listed(heard(&giver)), [vec![7]]);
	assert_eq!(listed(heard(&taker)), [vec![8]]);
	written(&mut daemon, 7, b"back");
	assert!(heard(&giver).is_empty(), "nothing before its screen");
	let replies = synced(&mut daemon, &giver, 1, 7, epoch, None);
	assert!(
		matches!(&replies[..], [
			Reply::Snapshot { pane: 7, .. },
			Reply::PasswordInput { pane: 7, .. },
			Reply::Synced { pane: 7, seq: 3, gone: false, .. },
		]),
		"{replies:?}"
	);
}

#[test]
fn history_pages_tile_the_scrollback_from_where_the_sync_left_it() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let epoch = daemon.epoch;
	fed_pane(&mut daemon, 7, "");
	let lines = |range: std::ops::Range<u64>| -> String {
		range.fold(String::new(), |mut text, n| {
			let _ = std::fmt::Write::write_fmt(&mut text, format_args!("line {n}\r\n"));
			text
		})
	};
	written(&mut daemon, 7, lines(0..1000).as_bytes());
	let (window, other) = (welcomed(&mut daemon, 1), welcomed(&mut daemon, 2));
	synced(&mut daemon, &other, 2, 7, epoch, None);
	let (end, mut generation) = match synced(&mut daemon, &window, 1, 7, epoch, None).last() {
		Some(&Reply::Synced { lines, generation, .. }) => (lines, generation),
		other => panic!("not in sync: {other:?}"),
	};
	assert_eq!(end, daemon.panes[&7].term.screen().lines_pushed());
	let mut mirror = stencil_term::Screen::new(20, 4);
	let (mut before, mut next, mut pages) = (end, 1000, 0);
	loop {
		let max = 1 << 10;
		let request = pages + 1;
		let page = Request::HistoryPage { pane: 7, before, max, generation, request };
		daemon.note(Note::Request(1, page));
		let replies = heard(&window);
		let [
			Reply::History {
				pane: 7,
				cols: 20,
				bytes,
				top,
				more,
				generation: numbering,
				request: answered,
			},
		] = &replies[..]
		else {
			panic!("one page: {replies:?}");
		};
		assert_eq!(*answered, request, "a page names the request it answers");
		generation = *numbering;
		mirror.restore_history(bytes).expect("restores");
		pages += 1;
		if !more {
			break;
		}
		assert!(*top < before, "a page moves up");
		before = *top;
		// Output scrolls more lines in meanwhile.
		written(&mut daemon, 7, lines(next..next + 50).as_bytes());
		next += 50;
		heard(&window);
	}
	assert!(pages > 1, "one page held it all");
	assert!(
		heard(&other)
			.iter()
			.all(|r| !matches!(r, Reply::History { .. })),
		"pages go to the window that asked"
	);
	let numbers: Vec<u64> = mirror
		.scrollback_text()
		.lines()
		.filter_map(|line| line.strip_prefix("line "))
		.map(|n| n.parse().expect("a line number"))
		.collect();
	assert_eq!(numbers, (0..end).collect::<Vec<_>>());
	// No such pane: an empty last page.
	let missing = Request::HistoryPage {
		pane:       8,
		before:     5,
		max:        1 << 10,
		generation: 2,
		request:    90,
	};
	daemon.note(Note::Request(1, missing));
	assert_eq!(heard(&window), [Reply::History {
		pane:       8,
		cols:       0,
		bytes:      Bytes::new(),
		top:        5,
		more:       false,
		generation: 2,
		request:    90,
	}]);
}

/// The `lines` and `generation` of a fresh sync ending `replies`.
fn synced_afresh(replies: &[Reply]) -> (u64, u64) {
	match replies.last() {
		Some(&Reply::Synced { lines, generation, replayed: false, gone: false, .. }) => {
			(lines, generation)
		},
		_ => panic!("not in sync afresh: {replies:?}"),
	}
}

/// Client `id` asks for pane `pane`'s scrollback page before `before`
/// in numbering `generation`; what it hears.
fn paged(
	daemon: &mut Daemon,
	rx: &Frames,
	id: u64,
	pane: u64,
	(before, generation): (u64, u64),
) -> Vec<Reply> {
	let page = Request::HistoryPage { pane, before, max: 1 << 10, generation, request: 1 };
	daemon.note(Note::Request(id, page));
	applied(daemon, rx, id)
}

/// Whether `replies` bring pane `pane` into sync afresh at width `cols`
/// in place of a page.
fn afresh(replies: &[Reply], pane: u64, cols: u16) -> bool {
	matches!(replies, [
		Reply::Snapshot { pane: p, cols: c, .. },
		Reply::PasswordInput { .. },
		Reply::Synced { pane: s, replayed: false, gone: false, .. },
	] if *p == pane && *s == pane && *c == cols)
}

#[test]
fn a_rewrapped_scrollback_brings_a_paging_mirror_into_sync_afresh() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let epoch = daemon.epoch;
	fed_pane(&mut daemon, 7, "");
	let text = (0..1000).fold(String::new(), |mut text, n| {
		let _ = std::fmt::Write::write_fmt(&mut text, format_args!("line {n} of the past\r\n"));
		text
	});
	written(&mut daemon, 7, text.as_bytes());
	let window = welcomed(&mut daemon, 1);
	let anchor = synced_afresh(&synced(&mut daemon, &window, 1, 7, epoch, None));
	let next = match &paged(&mut daemon, &window, 1, 7, anchor)[..] {
		[Reply::History { top, more: true, generation, .. }] => (*top, *generation),
		other => panic!("a page: {other:?}"),
	};
	assert_eq!(next.1, anchor.1, "appends keep the numbering");
	// The window takes the pane narrower: its lines rewrap, so the line
	// the next page ends before is another one now.
	let have = daemon.panes[&7].seq;
	daemon.resize_pane(7, (10, 4, 0, 0));
	let replies = paged(&mut daemon, &window, 1, 7, next);
	assert!(afresh(&replies, 7, 10), "{replies:?}");
	let anchor = synced_afresh(&replies);
	assert_eq!(anchor.0, daemon.panes[&7].term.screen().lines_pushed());
	assert_ne!(anchor.1, next.1, "another numbering");
	// Paging starts over from there, in the numbering it has now.
	let replies = paged(&mut daemon, &window, 1, 7, anchor);
	assert!(matches!(&replies[..], [Reply::History { cols: 10, .. }]), "{replies:?}");
	// Nor does a window coming back resume across the rewrap: its pages
	// would go on in the old numbering.
	daemon.note(Note::Gone(1));
	let again = welcomed(&mut daemon, 2);
	synced_afresh(&synced(&mut daemon, &again, 2, 7, epoch, Some(have)));
}

#[test]
fn a_page_asked_in_a_numbering_gone_brings_a_new_connection_into_sync_afresh() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	let epoch = daemon.epoch;
	fed_pane(&mut daemon, 7, "");
	let text = (0..1000).fold(String::new(), |mut text, n| {
		let _ = std::fmt::Write::write_fmt(&mut text, format_args!("line {n} of the past\r\n"));
		text
	});
	written(&mut daemon, 7, text.as_bytes());
	// A window paged part of the scrollback, then went away.
	let first = welcomed(&mut daemon, 1);
	let anchor = synced_afresh(&synced(&mut daemon, &first, 1, 7, epoch, None));
	let next = match &paged(&mut daemon, &first, 1, 7, anchor)[..] {
		[Reply::History { top, more: true, generation, .. }] => (*top, *generation),
		other => panic!("a page: {other:?}"),
	};
	// The scrollback rewraps (the window took the pane narrower), more
	// output comes, and the window goes before asking another page.
	daemon.resize_pane(7, (10, 4, 0, 0));
	written(&mut daemon, 7, b"more\r\n");
	let have = outputs(&heard(&first)).last().map(|(seq, _)| *seq);
	daemon.note(Note::Gone(1));
	// It comes back on a new connection, which the daemon knows nothing
	// of, and resumes by replay: nothing it missed spans the rewrap…
	let again = welcomed(&mut daemon, 2);
	let replies = synced(&mut daemon, &again, 2, 7, epoch, have);
	assert!(matches!(&replies[..], [Reply::Synced { replayed: true, .. }]), "{replies:?}");
	// …but a page it asks in the numbering it kept finds that gone.
	let replies = paged(&mut daemon, &again, 2, 7, next);
	assert!(afresh(&replies, 7, 10), "{replies:?}");
	// In the numbering of now, pages come.
	let anchor = synced_afresh(&replies);
	let replies = paged(&mut daemon, &again, 2, 7, anchor);
	assert!(matches!(&replies[..], [Reply::History { .. }]), "{replies:?}");
}

#[cfg(unix)]
#[test]
fn a_pane_a_pulling_window_starts_is_in_sync_there_and_reaches_the_others_blank() {
	let run = tempfile::tempdir().expect("run dir");
	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(&run.path().join("daemon.sock"), Store::new(None), notes);
	let (spawner, other) = (welcomed(&mut daemon, 1), welcomed(&mut daemon, 2));
	let old = hello_at(&mut daemon, 3, wire::PULL_LEVEL - 1);
	heard(&old);
	let pane = 5;
	let spawn = Spawn {
		pane,
		cwd: run.path().to_string_lossy().into_owned(),
		program: String::from("/bin/sh"),
		args: ["-c", "printf hi; read answer"].map(String::from).to_vec(),
		cols: 80,
		rows: 24,
		theme: None,
		keep_open: true,
		prompt: None,
		plugin: None,
		limits: None,
		reopens: None,
	};
	let (window, _) = crate::daemon::client::recording(wire::VERSION, None);
	let mirror = window.spawn(spawn.clone(), stencil_term::Config::default());
	assert_eq!(window.local_child_pid(pane), None, "it hasn't started");
	daemon.note(Note::Request(1, Request::Spawn(spawn)));
	let pid = daemon.panes[&pane].term.child_pid().expect("a live PTY");
	let ours = of_pane(heard(&spawner), pane);
	assert!(
		matches!(&ours[..], [Reply::Synced { seq: 0, child_pid: Some(child), .. }] if *child == pid),
		"the spawner learns its PID without a redundant screen checkpoint: {ours:?}"
	);
	for reply in ours {
		window.hear(reply);
	}
	assert_eq!(window.local_child_pid(pane), Some(pid));
	assert_eq!(mirror.child_pid(), None, "the terminal is still a proxy");
	let theirs = of_pane(heard(&other), pane);
	assert!(
		matches!(&theirs[..], [Reply::Snapshot { .. }, Reply::Synced {
			seq: 0,
			replayed: false,
			gone: false,
			child_pid: Some(child),
			..
		}] if *child == pid),
		"{theirs:?}"
	);
	let older = of_pane(heard(&old), pane);
	assert!(matches!(&older[..], [Reply::Snapshot { .. }]), "{older:?}");
	let said_hi = |replies: &[Reply]| {
		outputs(replies)
			.iter()
			.any(|(_, bytes)| bytes.windows(2).any(|w| w == b"hi"))
	};
	let seen = run_until(&mut daemon, &wakeup, &[&spawner, &other, &old], |_, seen| {
		seen.iter().all(|replies| said_hi(replies))
	});
	for replies in &seen[..2] {
		let seqs: Vec<u64> = outputs(replies).iter().map(|(seq, _)| *seq).collect();
		assert_eq!(seqs, (1..).take(seqs.len()).collect::<Vec<u64>>());
	}

	let epoch = daemon.epoch;
	let resumed = welcomed(&mut daemon, 4);
	assert!(
		synced(&mut daemon, &resumed, 4, pane, epoch, None)
			.iter()
			.any(
				|reply| matches!(reply, Reply::Synced { child_pid: Some(child), .. } if *child == pid)
			)
	);
	let remote = join(&mut daemon, 5);
	daemon.note(Note::Request(5, remote_hello(wire::VERSION, "")));
	heard(&remote);
	assert!(
		synced(&mut daemon, &remote, 5, pane, epoch, None)
			.iter()
			.any(|reply| matches!(reply, Reply::Synced { gone: false, child_pid: None, .. }))
	);

	daemon.request(1, Request::Input { pane, bytes: Bytes::from_static(b"\r") });
	let deadline = Instant::now() + Duration::from_secs(3);
	while daemon.panes[&pane].exited.is_none() {
		assert!(Instant::now() < deadline, "the program did not exit");
		if let Ok(note) = wakeup.rx.recv_timeout(Duration::from_millis(20)) {
			daemon.note(note);
		}
		daemon.reap();
	}
	for reply in applied(&mut daemon, &spawner, 1) {
		window.hear(reply);
	}
	assert_eq!(window.local_child_pid(pane), None, "the PTY child exited");
	let later = welcomed(&mut daemon, 6);
	assert!(
		synced(&mut daemon, &later, 6, pane, epoch, None)
			.iter()
			.any(|reply| matches!(reply, Reply::Synced { gone: false, child_pid: None, .. }))
	);
	daemon.note(Note::Request(1, Request::Kill { pane }));
}

/// The attention summaries among the replies waiting on `rx`.
fn summaries(rx: &Frames) -> Vec<wire::Summary> {
	heard(rx)
		.into_iter()
		.filter_map(|reply| match reply {
			Reply::Attention(summary) => Some(summary),
			_ => None,
		})
		.collect()
}

/// Window `id`, welcomed, follows the panes' attention; the summary it
/// hears at once, and when it asked.
fn follower(daemon: &mut Daemon, id: u64) -> (Frames, wire::Summary, Instant) {
	let rx = welcomed(daemon, id);
	daemon.note(Note::Request(id, Request::Attention { on: true }));
	let at = Instant::now();
	let mut first = summaries(&rx);
	assert_eq!(first.len(), 1, "one summary as it asks");
	(rx, first.remove(0), at)
}

/// What follower `rx` hears once the loop turns [`attention::SUMMARY_EVERY`]
/// after `at`, which moves there.
fn told(daemon: &mut Daemon, rx: &Frames, at: &mut Instant) -> Vec<wire::Summary> {
	*at += attention::SUMMARY_EVERY;
	daemon.attention_due(*at);
	summaries(rx)
}

/// The one summary follower `rx` hears of a change ([`told`]).
fn told_once(daemon: &mut Daemon, rx: &Frames, at: &mut Instant) -> wire::Summary {
	let mut heard = told(daemon, rx, at);
	assert_eq!(heard.len(), 1, "the changes of a stretch in one summary");
	heard.remove(0)
}

/// Pane `pane`'s state and message in `summary`.
fn stands(summary: &wire::Summary, pane: u64) -> (AttentionState, &str) {
	let pane = summary
		.panes
		.iter()
		.find(|p| p.pane == pane)
		.expect("the pane");
	(pane.state, pane.message.as_str())
}

#[test]
fn a_panes_status_reports_say_how_it_stands_and_what_it_waits_with() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let (rx, first, mut at) = follower(&mut daemon, 1);
	assert_eq!(stands(&first, 7), (AttentionState::Idle, ""));
	assert_eq!((first.running, first.working, first.waiting), (1, 0, 0));

	written(&mut daemon, 7, b"\x1b]7501;state=working:app=omp\x07");
	let working = told_once(&mut daemon, &rx, &mut at);
	assert_eq!(stands(&working, 7), (AttentionState::Working, ""));
	assert_eq!((working.working, working.waiting), (1, 0));

	let blocked = b"\x1b]7501;state=blocked:kind=permission:app=omp:msg=QWxsb3cgZWRpdD8=\x07";
	written(&mut daemon, 7, blocked);
	let waiting = told_once(&mut daemon, &rx, &mut at);
	assert_eq!(stands(&waiting, 7), (AttentionState::Waiting, "Allow edit?"));
	assert_eq!((waiting.working, waiting.waiting), (0, 1));
	assert_eq!(waiting.panes[0].approval, None, "it shows no approval to answer");
	// It has waited since it blocked, whatever it wrote after.
	written(&mut daemon, 7, b"still here");
	at += Duration::from_secs(60);
	daemon.note(Note::Request(1, Request::Shown { panes: vec![7] }));
	let later = told_once(&mut daemon, &rx, &mut at);
	assert_eq!(stands(&later, 7), (AttentionState::Waiting, "Allow edit?"));
	assert!(later.panes[0].state_ms >= 60_000, "{}", later.panes[0].state_ms);

	written(&mut daemon, 7, b"\x1b]7501;state=blocked:msg=QWxsb3cgcnVuPw==\x07");
	let updated = told_once(&mut daemon, &rx, &mut at);
	assert_eq!(stands(&updated, 7), (AttentionState::Waiting, "Allow run?"));
	assert!(updated.panes[0].state_ms >= 60_000, "a message edit does not restart waiting");
	written(
		&mut daemon,
		7,
		b"\x1b]7501;state=blocked:id=build/test:title=VGVzdHM=:msg=UmV0cnk/\x07",
	);
	let child = told_once(&mut daemon, &rx, &mut at);
	assert_eq!(stands(&child, 7), (AttentionState::Waiting, "Tests: Retry?"));
	written(&mut daemon, 7, b"\x1b]7501;state=clear:id=build\x07");
	let parent = told_once(&mut daemon, &rx, &mut at);
	assert_eq!(stands(&parent, 7), (AttentionState::Waiting, "Allow run?"));

	written(&mut daemon, 7, b"\x1b]7501;state=done:app=omp\x07");
	let done = told_once(&mut daemon, &rx, &mut at);
	assert_eq!(stands(&done, 7), (AttentionState::Finished, ""));
	assert_eq!((done.running, done.working, done.waiting), (1, 0, 0));
}

#[test]
fn subscribers_hear_each_change_of_a_panes_reported_status_once() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let rx = hello_at(&mut daemon, 1, wire::VERSION);
	heard(&rx);
	let events = || -> Vec<String> {
		heard(&rx)
			.into_iter()
			.filter_map(|reply| match reply {
				Reply::Event(event) => {
					let event = serde_json::to_value(event).expect("serializes");
					assert_eq!(event["event"], "status_changed");
					assert_eq!(event["pane"], 7);
					let state = event["state"].as_str().expect("a state");
					Some(match event.get("outcome") {
						Some(outcome) => format!("{state} {}", outcome.as_str().expect("an outcome")),
						None => state.to_owned(),
					})
				},
				_ => None,
			})
			.collect()
	};
	// How the pane stood before it subscribed comes first.
	written(&mut daemon, 7, b"\x1b]9;4;4;50\x07");
	assert!(events().is_empty());
	daemon.note(Note::Request(1, Request::Subscribe { events: wire::Events::STATUS_CHANGED }));
	assert_eq!(events(), ["waiting_input"]);
	let mut told = |bytes: &[u8]| {
		written(&mut daemon, 7, bytes);
		events()
	};
	// Progress stands in for reports; a notification between them is none.
	assert_eq!(told(b"\x1b]9;4;3\x07"), ["working"]);
	assert!(told(b"\x1b]777;notify;Claude;Needs your approval\x07").is_empty());
	assert!(told(b"\x1b]9;4;1;50\x07").is_empty());
	assert_eq!(told(b"\x1b]9;4;0\x07"), ["idle"]);

	// A whole turn in one stretch of output.
	let turn = b"\x1b]7501;state=working\x07\x1b]7501;state=blocked\x07\x1b]7501;state=done\x07";
	assert_eq!(told(turn), ["working", "waiting_input", "idle done"]);
	// Another task or message in the same state is no change.
	assert_eq!(told(b"\x1b]7501;state=working:id=a\x07"), ["working"]);
	assert!(told(b"\x1b]7501;state=working:id=b:progress=40\x07").is_empty());
	assert_eq!(told(b"\x1b]7501;state=error:id=b\x07"), ["idle error"]);
}

#[test]
fn a_question_is_settled_from_its_answer_until_the_next_or_while_it_stays_open() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let _rx = hello_at(&mut daemon, 1, wire::VERSION);
	let settled = |daemon: &Daemon, later: Duration| {
		let pane = &daemon.panes[&7];
		pane
			.attention
			.settled(pane.term.screen(), Instant::now() + later)
	};
	let sent = |daemon: &mut Daemon, bytes: &'static [u8]| {
		let bytes = Bytes::from_static(bytes);
		daemon.note(Note::Request(1, Request::Input { pane: 7, bytes }));
	};
	let now = Duration::ZERO;
	assert!(settled(&daemon, now), "it asks nothing");

	written(&mut daemon, 7, b"\x1b]7501;state=blocked:msg=T25lPw==\x07");
	assert!(!settled(&daemon, now));
	// What a view says on its own, the pointer and the wheel answer nothing.
	for bytes in [
		&b"\x1b_tsp;e;{\"ev\":\"ack\",\"s\":3}\x1b\\"[..],
		b"\x1b[I",
		b"\x1b[<35;4;2M",
		b"\x1b[<64;4;2M",
	] {
		sent(&mut daemon, bytes);
		assert!(!settled(&daemon, now), "{}", bytes.escape_ascii());
	}

	sent(&mut daemon, b"y\r");
	assert!(settled(&daemon, now));
	written(&mut daemon, 7, b"\x1b]7501;state=blocked:msg=T25lPw==:progress=40\x07");
	assert!(settled(&daemon, now), "the same question again");
	assert!(!settled(&daemon, attention::ANSWER_SETTLES), "it is still open");

	// Another message, and another task's question.
	written(&mut daemon, 7, b"\x1b]7501;state=blocked:msg=VHdvPw==\x07");
	assert!(!settled(&daemon, now));
	sent(&mut daemon, b"\x1b_tsp;e;{\"act\":\"allow\",\"ev\":\"action\",\"id\":\"a\"}\x1b\\");
	assert!(settled(&daemon, now));
	written(&mut daemon, 7, b"\x1b]7501;state=blocked:id=b:msg=VHdvPw==\x07");
	assert!(!settled(&daemon, now));
	sent(&mut daemon, b"\x1b[<0;4;2M");
	assert!(settled(&daemon, now));

	// The same question once it worked again is a new one.
	written(&mut daemon, 7, b"\x1b]7501;state=working:id=b\x07\x1b]7501;state=clear\x07");
	assert!(settled(&daemon, now));
	written(&mut daemon, 7, b"\x1b]7501;state=blocked:id=b:msg=VHdvPw==\x07");
	assert!(!settled(&daemon, now));
}

#[test]
fn a_notification_waits_only_from_a_program_that_reports_no_status_until_it_is_typed_at() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	fed_pane(&mut daemon, 8, "");
	let (rx, _, mut at) = follower(&mut daemon, 1);
	written(&mut daemon, 8, b"\x1b]7501;state=working:app=omp\x07");
	for pane in [7, 8] {
		written(&mut daemon, pane, b"\x1b]777;notify;Claude;Needs your approval\x07");
	}
	let noticed = told_once(&mut daemon, &rx, &mut at);
	assert_eq!(stands(&noticed, 7), (AttentionState::Waiting, "Claude: Needs your approval"));
	assert_eq!(stands(&noticed, 8), (AttentionState::Working, ""), "its reports say when");
	assert_eq!((noticed.working, noticed.waiting), (1, 1));
	// The user answers it.
	let typed = Request::Input { pane: 7, bytes: Bytes::from_static(b"y\r") };
	daemon.note(Note::Request(1, typed));
	let answered = told_once(&mut daemon, &rx, &mut at);
	assert_eq!(stands(&answered, 7), (AttentionState::Idle, ""));
	assert_eq!(answered.waiting, 0);
}

#[test]
fn only_a_follower_hears_how_the_panes_stand_as_it_asks_and_after_each_change() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	fed_pane(&mut daemon, 9, "2");
	let other = welcomed(&mut daemon, 2);
	let (rx, first, mut at) = follower(&mut daemon, 1);
	let pane = |pane: u64, window: &str, shown: bool| wire::PaneSummary {
		pane,
		window: window.to_owned(),
		label: String::from("test"),
		program: String::from("test"),
		cwd: String::new(),
		state: AttentionState::Idle,
		message: String::new(),
		state_ms: 0,
		approval: None,
		shown,
	};
	let window = |conn: u64, focused: bool| wire::ClientSummary {
		conn,
		kind: ClientKind::Window,
		window: String::new(),
		focused,
		label: None,
	};
	let expected = wire::Summary {
		panes:    vec![pane(7, "", false), pane(9, "2", false)],
		running:  2,
		working:  0,
		waiting:  0,
		attached: vec![String::new()],
		kept:     Vec::new(),
		clients:  vec![window(1, false), window(2, false)],
		outdated: false,
	};
	let ageless = |mut summary: wire::Summary| {
		for pane in &mut summary.panes {
			pane.state_ms = 0;
		}
		summary
	};
	assert_eq!(ageless(first), expected);
	assert!(told(&mut daemon, &rx, &mut at).is_empty(), "nothing changed");

	// What a window shows, the window in front and a title are changes.
	daemon.note(Note::Request(2, Request::Shown { panes: vec![9, 7] }));
	daemon.note(Note::Request(2, Request::Focus));
	written(&mut daemon, 7, b"\x1b]2;build\x07");
	let heard_of = told_once(&mut daemon, &rx, &mut at);
	let changed = wire::Summary {
		panes: vec![
			wire::PaneSummary { label: String::from("build"), ..pane(7, "", true) },
			pane(9, "2", true),
		],
		clients: vec![window(1, false), window(2, true)],
		..expected
	};
	assert_eq!(ageless(heard_of), changed);

	// One that stops hears no more; the other window never heard any.
	daemon.note(Note::Request(1, Request::Attention { on: false }));
	daemon.note(Note::Gone(2));
	assert!(told(&mut daemon, &rx, &mut at).is_empty());
	assert!(summaries(&other).is_empty());
}

#[test]
fn a_pane_changing_state_faster_than_summaries_go_is_told_as_it_stands_last() {
	let (_wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let rx = welcomed(&mut daemon, 1);
	let at = Instant::now();
	daemon.follow_attention(1, true, at);
	assert_eq!(summaries(&rx).len(), 1);
	let turn = |daemon: &mut Daemon, report: &[u8], ms: u64| {
		written(daemon, 7, report);
		daemon.attention_due(at + Duration::from_millis(ms));
	};
	turn(&mut daemon, b"\x1b]7501;state=working\x07", 10);
	turn(&mut daemon, b"\x1b]7501;state=blocked:msg=QWxsb3cgZWRpdD8=\x07", 100);
	turn(&mut daemon, b"\x1b]7501;state=working\x07", 200);
	turn(&mut daemon, b"\x1b]7501;state=done\x07", 240);
	assert!(summaries(&rx).is_empty(), "too soon after the last");
	// The loop wakes for it when the stretch ends.
	assert_eq!(daemon.attention_wait(at + Duration::from_millis(240)), Some(10));
	daemon.attention_due(at + attention::SUMMARY_EVERY);
	let last = summaries(&rx);
	assert_eq!(last.len(), 1, "one summary of the stretch");
	assert_eq!(stands(&last[0], 7), (AttentionState::Finished, ""));
	assert_eq!(daemon.attention_wait(at + attention::SUMMARY_EVERY), None);
}

#[test]
fn a_recorded_pane_gives_a_v2_clip_without_what_it_wrote_while_paused() {
	use std::io::Read as _;

	use stencil_encoding::base64::{Engine as _, STANDARD};
	use wire::{RecordAction, RecordPhase};

	let (_, notes) = channel().unwrap();
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let rx = hello_at(&mut daemon, 1, wire::VERSION);
	heard(&rx);
	let record = |daemon: &mut Daemon, action| {
		daemon.note(Note::Request(1, Request::Record { pane: 7, action }));
	};
	record(&mut daemon, RecordAction::Start { title: String::from("demo") });
	written(&mut daemon, 7, b"before \xc3");
	written(&mut daemon, 7, b"\xa9");
	record(&mut daemon, RecordAction::Pause);
	written(&mut daemon, 7, b"unseen");
	record(&mut daemon, RecordAction::Resume);
	daemon.resize_pane(7, (30, 5, 0, 0));
	written(&mut daemon, 7, b"after");
	let phases: Vec<_> = heard(&rx)
		.into_iter()
		.filter_map(|reply| match reply {
			Reply::Recording { pane: 7, state } => Some(state.map(|state| state.phase)),
			_ => None,
		})
		.collect();
	assert_eq!(phases, [
		Some(RecordPhase::Recording),
		Some(RecordPhase::Paused),
		Some(RecordPhase::Recording)
	]);
	record(&mut daemon, RecordAction::Stop);
	// The windows hear it ended; the recorder thread hands the clip over.
	let mut ended = false;
	let cast = loop {
		let frame = rx
			.recv_timeout(Duration::from_secs(10))
			.expect("the clip in time");
		let bytes = frame.into_bytes();
		let mut stream = bytes.as_ref();
		let payload = wire::read_frame(&mut stream).expect("one whole frame");
		match Reply::decode(Bytes::from(payload)).expect("decodes") {
			Reply::Recording { pane: 7, state: None } => ended = true,
			Reply::Recorded { pane: 7, cast, error: None } => break cast,
			other => assert!(!matches!(other, Reply::Recorded { .. }), "{other:?}"),
		}
	};
	assert!(ended, "the windows heard it ended");

	let mut text = String::new();
	flate2::read::GzDecoder::new(cast.as_ref())
		.read_to_string(&mut text)
		.expect("gzipped UTF-8");
	let lines: Vec<serde_json::Value> = text
		.lines()
		.map(|line| serde_json::from_str(line).expect("JSON lines"))
		.collect();
	let header = &lines[0];
	assert_eq!(header["ompcast"], 2);
	assert_eq!((header["cols"].as_u64(), header["rows"].as_u64()), (Some(20), Some(4)));
	assert_eq!(header["title"], "demo");
	assert!(
		header["createdAt"]
			.as_str()
			.is_some_and(|at| at.ends_with('Z'))
	);
	let events = &lines[1..];
	let kinds: Vec<_> = events
		.iter()
		.map(|event| event[1].as_str().expect("kind"))
		.collect();
	assert_eq!(kinds, ["k", "o", "o", "k", "r", "o"], "{events:?}");
	assert_eq!(events[0][0], 0, "the first keyframe is at the start");
	assert_eq!(events[1][2], "before ");
	assert_eq!(events[2][2], "é", "carried across outputs");
	assert_eq!((events[4][2].as_u64(), events[4][3].as_u64()), (Some(30), Some(5)));
	assert_eq!(events[5][2], "after");
	let times: Vec<u64> = events
		.iter()
		.map(|event| event[0].as_u64().expect("ms"))
		.collect();
	assert!(times.is_sorted(), "{times:?}");
	// The resumed keyframe holds what came meanwhile.
	let snapshot = STANDARD
		.decode(events[3][2].as_str().expect("base64"))
		.expect("standard base64");
	let screen =
		stencil_term::Screen::restore(&snapshot, stencil_term::Config::default()).expect("a screen");
	let shown = screen.capture(stencil_term::CaptureFormat::Text, stencil_term::Capture {
		scrollback: false,
		surfaces:   false,
	});
	assert!(shown.contains("before éunseen"), "{shown:?}");
}

/// A screen that takes TSP surfaces.
fn surface_config() -> stencil_term::Config {
	stencil_term::Config { surfaces: true, ..stencil_term::Config::default() }
}

/// What an omp writes to open its chat surface of `turns` turns, each a
/// prompt and three answers saying "Needle", its composer holding "draft".
fn chat_surface(turns: usize) -> Vec<u8> {
	let mut ops = vec![
		serde_json::json!(["add", "main", "s1", null, {"id": "main", "k": "col"}]),
		serde_json::json!(["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "draft"}},
			]},
		]}]),
	];
	for turn in 0..turns {
		let prompt = format!("p{turn}");
		ops.push(serde_json::json!(["add", prompt, "main", null, {
			"id": prompt, "k": "text", "p": {"chatPart": "prompt", "text": format!("Question {turn}")},
		}]));
		for work in 0..3 {
			let id = format!("w{turn}.{work}");
			ops.push(serde_json::json!(["add", id, "main", null, {"id": id, "k": "col", "c": [
				{"id": format!("{id}.t"), "k": "text", "p": {"text": format!("Answer {turn} part {work} Needle")}},
			]}]));
		}
	}
	let open = serde_json::json!({"id": "s1", "mode": "inline", "chat": true});
	let frame = serde_json::json!({"sf": "s1", "s": 1, "ops": ops});
	format!("\x1b_tsp;o;{open}\x1b\\\x1b_tsp;f;{frame}\x1b\\").into_bytes()
}

#[test]
fn a_cold_snapshot_reads_back_whole_or_by_the_chunk_and_orphans_go() {
	let dir = tempfile::tempdir().expect("tmp");
	let mut screen = stencil_term::Screen::with_config(80, 24, surface_config());
	screen.feed(&chat_surface(40));
	let freezing = freeze(&screen).expect("freezes chat surface");
	let archive = freezing
		.archive
		.as_ref()
		.expect("the chat surface, chunked");
	let meta = ColdMeta {
		snapshot:         4,
		resume_recipe:    ResumeRecipe::OmpSession(String::from("/s.jsonl")),
		title:            String::from("omp"),
		cwd:              String::from("/"),
		program:          String::from("/bin/sh"),
		args:             vec![String::from("-c"), String::from("omp")],
		cols:             80,
		rows:             24,
		pixels:           (0, 0),
		omp_session_file: Some(String::from("/s.jsonl")),
		omp_file_stat:    Some((1, 2)),
		acp_session:      None,
		keep_open:        false,
		keep_awake:       false,
		command:          None,
		draft:            Some(String::from("draft")),
		has_surface:      true,
		has_dock:         true,
		alt_screen:       false,
		history_lines:    0,
		wake_on_show:     false,
		hibernated_at_ms: 7,
	};
	let path = dir.path().join(snapshot_name(3, 4));
	ColdSnapshot::save(&path, &meta, &freezing.screen, &freezing.history, &archive.encode())
		.expect("saved");
	assert_eq!(ColdSnapshot::load_meta(&path).expect("its metadata"), meta);
	let (read, saved_screen, saved_history, whole) = ColdSnapshot::load_full(&path).expect("whole");
	assert_eq!(read, meta);
	assert_eq!(saved_screen, freezing.screen);
	assert_eq!(saved_history, freezing.history);
	assert_eq!(whole.expect("its archive").encode_header(), archive.encode_header());
	// The archive alone, the screen and scrollback skipped.
	for chunk in &archive.header.chunks {
		let paged = ColdSnapshot::chunk(&path, chunk.index).expect("indexed read");
		assert_eq!(paged.as_deref(), archive.raw_chunk(chunk.index));
	}
	assert!(!archive.search_text("needle", false, &[]).is_empty());
	assert!(archive.search_text("needle", true, &[]).is_empty(), "case counts when asked");
	// Windows get the screen with the newest chunks.
	let frozen = tail(&freezing.screen, Some(archive), surface_config());
	assert_eq!(frozen.tail_chunks as usize, archive.header.chunks.len());
	assert!((1..=2).contains(&frozen.loaded_chunks.len()), "{}", frozen.loaded_chunks.len());
	assert_eq!(frozen.loaded_chunks.last().copied(), archive.header.chunks.last().map(|c| c.index));
	// Anything else is no snapshot; snapshots no pane keeps go.
	let junk = dir.path().join(snapshot_name(4, 1));
	std::fs::write(&junk, b"not a snapshot").expect("writes");
	assert!(ColdSnapshot::load_meta(&junk).is_err());
	ColdSnapshot::gc_orphans(dir.path(), &std::iter::once(snapshot_name(3, 4)).collect());
	assert!(path.is_file());
	assert!(!junk.exists());
}

/// Run this binary as the foreground chat. It owns the terminal and
/// reports the session itself, unlike a wrapper around an unrelated job.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const CHAT_PROGRAM: &str =
	"./omp --exact \
	 daemon::server::tests::a_sleeping_pane_answers_asleep_and_wakes_with_what_was_typed \
	 --nocapture";

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn chat_program() {
	use stencil_encoding::base64::{Engine as _, STANDARD};
	let session = std::env::current_dir().unwrap().join("session.jsonl");
	let encoded = STANDARD.encode(session.as_os_str().as_encoded_bytes());
	let resumed = std::env::var_os("TERN_HIBERNATE_RESUME").is_some();
	let mut output = std::io::stdout().lock();
	output
		.write_all(&std::fs::read("chat.tsp").unwrap())
		.unwrap();
	// Asked to stop, an omp gives its surface back at once, then saves.
	let lingers = Path::new("linger").exists();
	if lingers {
		stencil_os::signal::catch(&[libc::SIGTERM]).unwrap();
	}
	write!(output, "\x1b]1337;SetUserVar=omp_session_file={encoded}\x07").unwrap();
	output.flush().unwrap();
	if lingers {
		stencil_os::signal::wait(None);
		write!(output, "\x1b_tsp;x;{{\"id\":\"s1\",\"keep\":true}}\x1b\\").unwrap();
		output.flush().unwrap();
		while !Path::new("save").exists() {
			stencil_os::signal::wait(Some(Duration::from_millis(10)));
		}
		std::fs::write("saved", "").unwrap();
		return;
	}
	let mut line = String::new();
	while std::io::stdin().read_line(&mut line).unwrap() > 0 {
		std::fs::write("received", &line).unwrap();
		if resumed {
			std::fs::write("delivered", &line).unwrap();
			write!(output, "got {line}").unwrap();
			output.flush().unwrap();
		}
	}
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn install_chat(dir: &Path) -> PathBuf {
	let session = dir.join("session.jsonl");
	std::fs::write(&session, b"{}\n").unwrap();
	std::fs::write(dir.join("chat.tsp"), chat_surface(40)).unwrap();
	std::os::unix::fs::symlink(std::env::current_exe().unwrap(), dir.join("omp")).unwrap();
	session
}

/// A daemon with hibernation turned on, which is off by default.
fn hibernating(socket: &Path, store: Store, notes: Notes) -> Daemon {
	let mut daemon = Daemon::new(socket, store, notes);
	daemon.defaults.hibernate.enabled = true;
	daemon
}

/// A real terminal program displays a saved conversation, then waits
/// for input. On resume it runs `command` instead.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn sleepy_daemon(dir: &Path, command: &str) -> (Wakeup, Daemon, Frames, PathBuf) {
	let (wakeup, notes) = channel().expect("channel");
	let store = Store::new(Some(dir.join("daemon.state")));
	let mut daemon = hibernating(&dir.join("daemon.sock"), store, notes);
	let session = install_chat(dir);
	std::fs::write(
		dir.join("chat.sh"),
		format!(
			"if [ -n \"$TERN_HIBERNATE_RESUME\" ]; then\n{command}\nexit\nfi\nif [ -f ignore-term ]; \
			 then trap '' TERM; fi\nexec {CHAT_PROGRAM}\n"
		),
	)
	.unwrap();
	let window = hello_at(&mut daemon, 1, wire::VERSION);
	daemon.note(Note::Request(1, Request::Surfaces {
		enabled:       true,
		dark:          false,
		reduce_motion: false,
		lenses:        false,
		complete:      false,
		hour12:        false,
		fold_lines:    None,
		no_tray:       false,
		keep_commands: false,
	}));
	daemon.request(
		1,
		Request::Spawn(Spawn {
			pane:      7,
			cwd:       dir.to_string_lossy().into_owned(),
			program:   "/bin/sh".into(),
			args:      vec!["-c".into(), "exec /bin/sh chat.sh".into()],
			cols:      80,
			rows:      24,
			theme:     None,
			keep_open: false,
			prompt:    None,
			plugin:    None,
			limits:    None,
			reopens:   None,
		}),
	);
	run_until(&mut daemon, &wakeup, &[], |daemon, _| {
		let p = &daemon.panes[&7];
		p.term.screen().surfaces().active_inline().is_some() && p.handles.handle.is_some()
	});
	let epoch = daemon.epoch;
	synced(&mut daemon, &window, 1, 7, epoch, None);
	(wakeup, daemon, window, session)
}

/// Drives the same terminal and timer notes as the daemon loop.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn settle_sleep(daemon: &mut Daemon, wakeup: &Wakeup) {
	let deadline = Instant::now() + Duration::from_secs(8);
	while daemon.sleep_changing() {
		assert!(Instant::now() < deadline, "pane did not settle");
		if let Ok(note) = wakeup.rx.recv_timeout(Duration::from_millis(20)) {
			daemon.note(note);
		}
		daemon.poll_sleepers();
	}
}

/// A program put to sleep while it works is heard working again once it
/// woke.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_pane_put_to_sleep_working_is_heard_working_once_it_wakes() {
	let dir = tempfile::tempdir().expect("tmp");
	let command = format!("printf '\\033]7501;state=working\\007'\nexec {CHAT_PROGRAM}");
	let (wakeup, mut daemon, window, _session) = sleepy_daemon(dir.path(), &command);
	let events = wire::Events::STATUS_CHANGED.with(wire::Events::PANE_HIBERNATED);
	daemon.note(Note::Request(1, Request::Subscribe { events }));
	// How the pane stands as the window subscribes.
	heard(&window);
	let told = || -> Vec<Event> {
		heard(&window)
			.into_iter()
			.filter_map(|reply| match reply {
				Reply::Event(event) => Some(event),
				_ => None,
			})
			.collect()
	};
	let working = [Event::StatusChanged { pane: 7, state: AttentionState::Working }];
	let pane = daemon.panes.get_mut(&7).expect("the pane");
	pane.term.screen_mut().feed(b"\x1b]7501;state=working\x07");
	assert_eq!(answer(7, pane).0, working);

	daemon.request(1, Request::Hibernate { id: 1, pane: 7 });
	settle_sleep(&mut daemon, &wakeup);
	assert_eq!(told(), [Event::PaneHibernated { pane: 7 }]);

	daemon.request(1, Request::Wake { id: 2, pane: 7 });
	let mut woken = Vec::new();
	run_until(&mut daemon, &wakeup, &[], |_, _| {
		woken.extend(told());
		!woken.is_empty()
	});
	assert_eq!(woken, working);
}

/// A sleeping pane resizes, pages its surface, is searched and captured
/// without waking; typing wakes it, and its program gets what was typed.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_sleeping_pane_answers_asleep_and_wakes_with_what_was_typed() {
	if std::env::args_os()
		.next()
		.is_some_and(|name| Path::new(&name).ends_with("omp"))
	{
		chat_program();
		return;
	}
	let dir = tempfile::tempdir().expect("tmp");
	let command = format!("exec {CHAT_PROGRAM}");
	let (wakeup, mut daemon, window, _session) = sleepy_daemon(dir.path(), &command);
	daemon.note(Note::Request(1, Request::Hibernate { id: 1, pane: 7 }));
	settle_sleep(&mut daemon, &wakeup);
	let info = daemon.panes[&7].info(7, daemon.can_sleep(7));
	assert!(info.hibernated && info.exited.is_none(), "{info:?}");
	let generation = daemon.panes[&7].frozen().unwrap().meta.snapshot;
	let snapshot = dir
		.path()
		.join("hibernated")
		.join(snapshot_name(7, generation));
	assert!(snapshot.is_file(), "{}", snapshot.display());
	let replies = heard(&window);
	let told = replies.iter().find_map(|reply| match reply {
		Reply::Hibernated { pane: 7, tail_chunks, loaded_chunks, omp_session_file, .. } => {
			Some((*tail_chunks, loaded_chunks.len(), omp_session_file.is_some()))
		},
		_ => None,
	});
	let Some((tail_chunks, loaded, omp)) = told else {
		panic!("no sleep told: {replies:?}");
	};
	assert!(tail_chunks >= 1 && loaded >= 1 && omp);
	daemon.note(Note::Request(1, Request::Resize {
		pane:   7,
		cols:   100,
		rows:   30,
		width:  0,
		height: 0,
	}));
	let info = daemon.panes[&7].info(7, daemon.can_sleep(7));
	assert_eq!((info.cols, info.rows), (100, 30));
	for snapshot in [generation.wrapping_add(1), generation] {
		daemon.request(1, Request::SurfaceChunk { pane: 7, snapshot, chunk: 0 });
	}
	daemon.note(Note::Request(1, Request::SurfaceSearch {
		id:             9,
		pane:           7,
		snapshot:       generation,
		loaded:         vec![],
		query:          String::from("Needle"),
		case_sensitive: true,
	}));
	daemon.note(Note::Request(1, Request::Capture {
		id:         4,
		pane:       7,
		format:     stencil_term::CaptureFormat::Text,
		scrollback: true,
		surfaces:   true,
	}));
	let replies = run_until(&mut daemon, &wakeup, &[&window], |_, seen| {
		seen[0]
			.iter()
			.any(|reply| matches!(reply, Reply::SurfaceSearch { id: 9, .. }))
	})
	.remove(0);
	assert!(
		replies
			.iter()
			.any(|r| matches!(r, Reply::SurfaceChunk { snapshot, bytes, .. }
		if *snapshot != generation && bytes.is_empty()))
	);
	assert!(
		replies
			.iter()
			.any(|r| matches!(r, Reply::SurfaceChunk { pane: 7, chunk: 0, snapshot, bytes }
				if *snapshot == generation && !bytes.is_empty())),
		"{replies:?}"
	);
	assert!(
		replies
			.iter()
			.any(|r| matches!(r, Reply::SurfaceSearch { id: 9, hits, .. } if !hits.is_empty())),
		"{replies:?}"
	);
	assert!(
		replies
			.iter()
			.any(|r| matches!(r, Reply::Capture { id: 4, text } if text.contains("Needle"))),
		"{replies:?}"
	);
	assert!(daemon.panes[&7].is_hibernated(), "nothing above wakes it");
	daemon
		.note(Note::Request(1, Request::Input { pane: 7, bytes: Bytes::from_static(b"hello\r") }));
	assert!(daemon.panes[&7].is_waking());
	let text = |daemon: &Daemon| {
		daemon.panes[&7].term.screen().capture(
			stencil_term::CaptureFormat::Text,
			stencil_term::Capture { scrollback: true, surfaces: false },
		)
	};
	let deadline = Instant::now() + Duration::from_secs(20);
	while !(daemon.panes[&7].sleep.is_awake() && text(&daemon).contains("got hello")) {
		assert!(Instant::now() < deadline, "not awake: {:?}", text(&daemon));
		if let Ok(note) = wakeup.rx.recv_timeout(Duration::from_millis(50)) {
			daemon.note(note);
		}
		daemon.poll_sleepers();
	}
	assert!(!snapshot.exists(), "its snapshot goes once it is awake");
	assert!(!daemon.panes[&7].info(7, daemon.can_sleep(7)).hibernated);
	assert!(
		heard(&window)
			.iter()
			.any(|r| matches!(r, Reply::Waking { pane: 7, .. }))
	);
}

#[test]
fn a_pane_nothing_resumes_stays_awake_and_a_pinned_one_never_idles_to_sleep() {
	let dir = tempfile::tempdir().expect("tmp");
	let (_wakeup, notes) = channel().expect("channel");
	let store = Store::new(Some(dir.path().join("daemon.state")));
	let mut daemon = hibernating(&dir.path().join("daemon.sock"), store, notes);
	fed_pane(&mut daemon, 7, "");
	let _window = hello_at(&mut daemon, 1, wire::VERSION);
	daemon.note(Note::Request(1, Request::Hibernate { id: 1, pane: 7 }));
	assert!(daemon.panes[&7].sleep.is_awake(), "nothing would run its program again");
	assert!(
		std::fs::read_dir(dir.path().join("hibernated"))
			.map_or(true, |mut entries| entries.next().is_none())
	);
	daemon.note(Note::Request(1, Request::SetKeepAwake { id: 2, pane: 7, on: true }));
	assert!(daemon.panes[&7].info(7, daemon.can_sleep(7)).keep_awake);
	assert_eq!(daemon.sleep_blocker(7, false), Some("it is pinned awake"));
	assert_eq!(daemon.sleep_blocker(7, true), None, "its user may still put it to sleep");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_sleeping_pane_whose_session_file_went_stays_asleep_and_says_why() {
	let dir = tempfile::tempdir().expect("tmp");
	let command = format!("exec {CHAT_PROGRAM}");
	let (wakeup, mut daemon, window, session) = sleepy_daemon(dir.path(), &command);
	daemon.note(Note::Request(1, Request::Hibernate { id: 1, pane: 7 }));
	settle_sleep(&mut daemon, &wakeup);
	assert!(daemon.panes[&7].is_hibernated());
	heard(&window);
	std::fs::remove_file(&session).expect("removes");
	daemon.note(Note::Request(1, Request::Input { pane: 7, bytes: Bytes::from_static(b"x") }));
	assert!(daemon.panes[&7].is_hibernated(), "it sleeps on");
	let replies = heard(&window);
	assert!(
		replies.iter().any(|r| matches!(
			r,
			Reply::Hibernated { wake_error: Some(error), .. } if error.contains("moved or deleted")
		)),
		"{replies:?}"
	);
	let snapshot = daemon.panes[&7].sleep.snapshot_path().unwrap().to_owned();
	assert!(snapshot.is_file(), "the frozen transcript stays");
	assert!(
		replies
			.iter()
			.any(|reply| matches!(reply, Reply::SleepAnswer {
				pane: 7,
				error: Some(_),
				input: true,
				..
			}))
	);
	// The rejected "x" must not be prepended to the sender's retry.
	std::fs::write(&session, b"{}\n").unwrap();
	daemon.request(1, Request::Input { pane: 7, bytes: Bytes::from_static(b"x\r") });
	settle_sleep(&mut daemon, &wakeup);
	let delivered = dir.path().join("delivered");
	run_until(&mut daemon, &wakeup, &[], |_, _| {
		std::fs::metadata(&delivered).is_ok_and(|file| file.len() > 0)
	});
	assert_eq!(std::fs::read(delivered).unwrap(), b"x\n");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod hibernation {
	use super::*;

	fn shell(dir: &Path, args: &[&str]) -> Spawn {
		Spawn {
			pane:      7,
			cwd:       dir.to_string_lossy().into_owned(),
			program:   "/bin/sh".into(),
			args:      args.iter().map(|s| (*s).to_owned()).collect(),
			cols:      80,
			rows:      24,
			theme:     None,
			keep_open: false,
			prompt:    None,
			plugin:    None,
			limits:    None,
			reopens:   None,
		}
	}

	#[test]
	fn a_chat_handle_does_not_authorize_stopping_an_unrelated_foreground_program() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, notes) = channel().unwrap();
		let store = Store::new(Some(dir.path().join("daemon.state")));
		let mut daemon = hibernating(&dir.path().join("daemon.sock"), store, notes);
		let _window = hello_at(&mut daemon, 1, wire::VERSION);
		daemon.request(1, Request::Spawn(shell(dir.path(), &["-c", "exec /bin/cat"])));
		let pid = daemon.panes[&7].term.child_pid().unwrap();
		run_until(&mut daemon, &wakeup, &[], |_, _| process::name(pid).as_deref() == Some("cat"));
		let session = dir.path().join("session.jsonl");
		std::fs::write(&session, b"{}\n").unwrap();
		for handle in
			[Handle::Omp(session.to_string_lossy().into_owned()), Handle::Acp("agent:session".into())]
		{
			daemon.panes.get_mut(&7).unwrap().handles.handle = Some(handle);
			assert!(!daemon.can_sleep(7));
			assert!(daemon.begin_hibernate(7).is_err());
			assert!(process::same_alive(pid, None));
		}
	}

	#[test]
	fn lazy_wake_verifies_the_selected_record_not_the_first_record() {
		if stencil_os::user::is_elevated() {
			return; // OSC resume is disabled for an elevated daemon.
		}
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, notes) = channel().unwrap();
		let store = Store::new(Some(dir.path().join("daemon.state")));
		let mut daemon = hibernating(&dir.path().join("daemon.sock"), store, notes);
		fed_pane(&mut daemon, 7, "");
		let mut saved = Daemon::snapshot_pane(7, &daemon.panes[&7], 0);
		daemon.drop_pane(7);
		saved.program = "/bin/sh".into();
		saved.args = vec!["-c".into(), "cat".into()];
		saved.cwd = dir.path().to_string_lossy().into_owned();
		let record = |pid, program: &str| ResumeRecord {
			pid,
			argv: vec![program.to_owned()],
			cwd: None,
			process_cwd: None,
			first_process: pid == 2,
			ancestors: if pid == 2 { Vec::new() } else { vec![2] },
			user: stencil_os::user::current_id().unwrap(),
			started: Some(1),
			exited_at_ms: None,
		};
		saved.resume = vec![record(3, "/bin/false"), record(2, "/bin/cat")];
		assert!(daemon.restore_lazily(&saved, ""));
		daemon.wake(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		assert!(daemon.panes[&7].sleep.is_awake());
		assert_eq!(
			daemon.panes[&7]
				.term
				.child_pid()
				.and_then(process::name)
				.as_deref(),
			Some("cat")
		);
	}

	#[test]
	fn the_quick_terminal_never_sleeps_idle_asked_or_restored() {
		if stencil_os::user::is_elevated() {
			return; // OSC resume is disabled for an elevated daemon.
		}
		let dir = tempfile::tempdir().unwrap();
		let (_wakeup, notes) = channel().unwrap();
		let store = Store::new(Some(dir.path().join("daemon.state")));
		let mut daemon = hibernating(&dir.path().join("daemon.sock"), store, notes);
		fed_pane(&mut daemon, 7, QUICK_WINDOW);
		for manual in [false, true] {
			assert_eq!(
				daemon.sleep_blocker(7, manual),
				Some("it is in the quick terminal"),
				"manual: {manual}"
			);
		}
		let mut saved = Daemon::snapshot_pane(7, &daemon.panes[&7], 0);
		daemon.drop_pane(7);
		saved.program = "/bin/sh".into();
		saved.args = vec!["-c".into(), "cat".into()];
		saved.cwd = dir.path().to_string_lossy().into_owned();
		saved.resume = vec![ResumeRecord {
			pid:           2,
			argv:          vec!["/bin/cat".into()],
			cwd:           None,
			process_cwd:   None,
			first_process: true,
			ancestors:     Vec::new(),
			user:          stencil_os::user::current_id().unwrap(),
			started:       Some(1),
			exited_at_ms:  None,
		}];
		assert!(!daemon.restore_lazily(&saved, QUICK_WINDOW), "its hidden tabs start awake");
		assert!(daemon.restore_lazily(&saved, ""), "another window's hidden tab restores asleep");
	}

	#[test]
	fn automatic_sleep_timeout_returns_queued_input_to_the_original_program() {
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(dir.path().join("ignore-term"), "").unwrap();
		let (wakeup, mut daemon, window, _) = sleepy_daemon(dir.path(), "exit 0");
		let (recipe, job) = daemon.sleep_candidate(7, false).unwrap();
		daemon.put_to_sleep(7, false, recipe, job).unwrap();
		let path = daemon.panes[&7].sleep.snapshot_path().unwrap().to_owned();
		for bytes in ["first", " second\r"] {
			daemon
				.request(1, Request::Input { pane: 7, bytes: Bytes::from_static(bytes.as_bytes()) });
		}
		let Sleep::Hibernating(h) = &mut daemon.panes.get_mut(&7).unwrap().sleep else {
			unreachable!()
		};
		h.deadline = Instant::now();
		daemon.poll_sleepers();
		assert!(daemon.panes[&7].sleep.is_awake() && job.alive());
		assert!(!path.exists());
		let mut replies = applied(&mut daemon, &window, 1);
		replies.extend(applied(&mut daemon, &window, 1));
		assert!(
			replies
				.iter()
				.any(|r| matches!(r, Reply::Snapshot { pane: 7, .. }))
		);
		run_until(&mut daemon, &wakeup, &[], |_, _| {
			std::fs::read(dir.path().join("received")).is_ok_and(|text| text == b"first second\n")
		});
	}

	/// A chat that closed its surface but still saves is neither given back
	/// nor killed when its time runs out: its pane sleeps once it left.
	#[test]
	fn a_chat_still_saving_after_it_closed_its_surface_is_waited_for() {
		for manual in [false, true] {
			let dir = tempfile::tempdir().unwrap();
			std::fs::write(dir.path().join("linger"), "").unwrap();
			let (wakeup, mut daemon, _window, _) = sleepy_daemon(dir.path(), "exit 0");
			let (recipe, job) = daemon.sleep_candidate(7, manual).unwrap();
			daemon.put_to_sleep(7, manual, recipe, job).unwrap();
			run_until(&mut daemon, &wakeup, &[], |daemon, _| {
				daemon.panes[&7].term.screen().surfaces().live().is_none()
			});
			let Sleep::Hibernating(h) = &mut daemon.panes.get_mut(&7).unwrap().sleep else {
				unreachable!()
			};
			h.deadline = Instant::now();
			daemon.poll_sleepers();
			assert!(daemon.sleep_changing(), "still going to sleep (manual: {manual})");
			std::fs::write(dir.path().join("save"), "").unwrap();
			settle_sleep(&mut daemon, &wakeup);
			assert!(daemon.panes[&7].frozen().is_some(), "asleep (manual: {manual})");
			assert!(dir.path().join("saved").exists(), "it finished (manual: {manual})");
		}
	}

	/// Off, its default, hibernation leaves every pane awake: windows hear
	/// none can sleep and a request is refused saying why; on, it can again.
	#[test]
	fn hibernation_off_refuses_sleep_and_windows_hear_it() {
		let dir = tempfile::tempdir().unwrap();
		let (_wakeup, mut daemon, window, _) = sleepy_daemon(dir.path(), "exit 0");
		daemon.refresh_sleep_states();
		heard(&window);
		daemon.defaults.hibernate.enabled = false;
		daemon.refresh_sleep_states();
		assert!(
			heard(&window)
				.iter()
				.any(|r| matches!(r, Reply::SleepState { pane: 7, can_sleep: false, .. }))
		);
		daemon.note(Note::Request(1, Request::Hibernate { id: 1, pane: 7 }));
		assert!(daemon.panes[&7].sleep.is_awake());
		assert!(heard(&window).iter().any(|r| matches!(
			r,
			Reply::SleepAnswer { pane: 7, error: Some(error), .. } if error.contains("hibernation is off")
		)));
		daemon.defaults.hibernate.enabled = true;
		assert!(daemon.can_sleep(7));
	}

	#[test]
	fn a_new_mirror_sync_does_not_hide_eligibility_changes_from_an_existing_window() {
		let dir = tempfile::tempdir().unwrap();
		let (_wakeup, mut daemon, first, _) = sleepy_daemon(dir.path(), "exit 0");
		let handle = daemon.panes.get_mut(&7).unwrap().handles.handle.take();
		daemon.refresh_sleep_states();
		heard(&first);
		daemon.panes.get_mut(&7).unwrap().handles.handle = handle;
		let second = hello_at(&mut daemon, 2, wire::VERSION);
		let epoch = daemon.epoch;
		let replies = synced(&mut daemon, &second, 2, 7, epoch, None);
		daemon.refresh_sleep_states();
		for updates in [replies, heard(&first)] {
			assert!(updates.iter().any(|r| matches!(r, Reply::SleepState {
				pane: 7,
				can_sleep: true,
				..
			})));
		}
	}

	#[test]
	fn resume_in_a_kept_shell_uses_the_selected_quoted_directory() {
		let dir = tempfile::tempdir().unwrap();
		let target = dir.path().join("user's files");
		std::fs::create_dir(&target).unwrap();
		let command = state::Flavor::Posix
			.in_dir(target.to_str().unwrap(), "pwd -P")
			.unwrap();
		let output = std::process::Command::new("/bin/sh")
			.current_dir(dir.path())
			.args(["-c", &command])
			.output()
			.unwrap();
		assert!(output.status.success());
		assert_eq!(
			String::from_utf8(output.stdout).unwrap().trim(),
			target.canonicalize().unwrap().to_str().unwrap()
		);
	}

	#[test]
	fn explicit_restart_wins_even_when_wake_already_committed() {
		let dir = tempfile::tempdir().unwrap();
		let command = format!("exec {CHAT_PROGRAM}");
		let (wakeup, mut daemon, window, _) = sleepy_daemon(dir.path(), &command);
		let (mirror, _) = crate::daemon::client::recording(wire::VERSION, None);
		let epoch = daemon.epoch;
		for reply in synced(&mut daemon, &window, 1, 7, epoch, None) {
			mirror.hear(reply);
		}
		assert_eq!(mirror.local_child_pid(7), daemon.panes[&7].term.child_pid());
		daemon.begin_hibernate(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		for reply in applied(&mut daemon, &window, 1) {
			mirror.hear(reply);
		}
		assert_eq!(mirror.local_child_pid(7), None);
		daemon.wake(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		let before = daemon.panes[&7].term.child_pid().unwrap();
		for reply in applied(&mut daemon, &window, 1) {
			mirror.hear(reply);
		}
		assert_eq!(mirror.local_child_pid(7), Some(before));
		daemon.request(1, Request::RestartPane {
			id:    9,
			spawn: shell(dir.path(), &["-c", "exec /bin/cat"]),
		});
		let after = daemon.panes[&7].term.child_pid().unwrap();
		assert_ne!(after, before);
		let replies = heard(&window);
		assert!(
			replies
				.iter()
				.any(|r| matches!(r, Reply::Snapshot { pane: 7, restart_id: 9, .. }))
		);
		assert!(replies.iter().any(
			|r| matches!(r, Reply::Synced { pane: 7, child_pid: Some(pid), .. } if *pid == after)
		));
	}

	#[test]
	fn a_sleeping_pane_restarted_to_go_on_resumes_its_chat() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, mut daemon, _window, session) = sleepy_daemon(dir.path(), "exit 0");
		daemon.begin_hibernate(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		assert!(daemon.panes[&7].is_hibernated());
		let mut spawn = shell(dir.path(), &["-c", "exec /bin/sh chat.sh"]);
		spawn.reopens = Some(7);
		daemon.request(1, Request::RestartPane { id: 9, spawn });
		let p = &daemon.panes[&7];
		assert!(p.sleep.is_awake());
		let session = session.canonicalize().unwrap();
		assert_eq!(p.args[1..], [
			"exec /bin/sh chat.sh --resume \"$1\"",
			"tern",
			session.to_str().unwrap()
		]);
	}

	/// A chat nothing was sent in has no session file yet, and its command
	/// names none: typing wakes it. One whose command names a file that is
	/// gone sleeps on.
	#[test]
	fn a_chat_without_a_saved_session_wakes_when_typed_into() {
		// Root resumes no records.
		if stencil_os::user::is_elevated() {
			return;
		}
		for saved in [false, true] {
			let dir = tempfile::tempdir().unwrap();
			let (wakeup, mut daemon, _window, session) = sleepy_daemon(dir.path(), "exit 0");
			let p = daemon.panes.get_mut(&7).unwrap();
			let Some(Handle::Omp(named)) = p.handles.handle.clone() else {
				panic!("the chat named its session");
			};
			let root = p.term.child_pid().unwrap();
			let owner = process::validate_resume_owner(root, Some(root)).unwrap();
			let mut argv: Vec<String> = CHAT_PROGRAM.split_whitespace().map(str::to_owned).collect();
			argv[0] = dir.path().join("omp").to_string_lossy().into_owned();
			if saved {
				argv.extend(["--restore".to_owned(), named]);
			}
			p.resume.push(ResumeRecord {
				pid: root,
				argv,
				cwd: None,
				process_cwd: owner.cwd,
				first_process: owner.first_process,
				ancestors: owner.ancestors,
				user: stencil_os::user::current_id().unwrap(),
				started: owner.started,
				exited_at_ms: None,
			});
			std::fs::remove_file(&session).unwrap();
			daemon.begin_hibernate(7).unwrap();
			settle_sleep(&mut daemon, &wakeup);
			daemon.request(1, Request::Input { pane: 7, bytes: Bytes::from_static(b"hi\r") });
			settle_sleep(&mut daemon, &wakeup);
			assert_eq!(daemon.panes[&7].sleep.is_awake(), !saved, "saved: {saved}");
			if !saved {
				let delivered = dir.path().join("delivered");
				run_until(&mut daemon, &wakeup, &[], |_, _| {
					std::fs::read(&delivered).is_ok_and(|text| text == b"hi\n")
				});
			}
		}
	}

	#[test]
	fn an_osc_helper_cannot_put_a_sibling_job_to_sleep() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, notes) = channel().unwrap();
		let store = Store::new(Some(dir.path().join("daemon.state")));
		let mut daemon = hibernating(&dir.path().join("daemon.sock"), store, notes);
		let window = hello_at(&mut daemon, 1, wire::VERSION);
		daemon.request(1, Request::Spawn(shell(dir.path(), &["-c", "sleep 60 & sleep 60; wait"])));
		let root = daemon.panes[&7].term.child_pid().unwrap();
		run_until(&mut daemon, &wakeup, &[], |_, _| process::descendants(root).len() == 2);
		let jobs = process::descendants(root);
		let pid = jobs[0];
		let owner = process::validate_resume_owner(pid, Some(root)).unwrap();
		daemon.panes.get_mut(&7).unwrap().resume.push(ResumeRecord {
			pid,
			argv: vec!["sleep".into(), "60".into()],
			cwd: None,
			process_cwd: owner.cwd,
			first_process: owner.first_process,
			ancestors: owner.ancestors,
			user: stencil_os::user::current_id().unwrap(),
			started: owner.started,
			exited_at_ms: None,
		});
		daemon.request(1, Request::Hibernate { id: 1, pane: 7 });
		assert!(
			heard(&window)
				.iter()
				.any(|reply| matches!(reply, Reply::SleepAnswer {
					id:    1,
					pane:  7,
					error: Some(_),
					input: false,
				}))
		);
		assert!(daemon.panes[&7].sleep.is_awake());
		assert!(jobs.iter().all(|pid| process::same_alive(*pid, None)));
	}

	fn script(daemon: &mut Daemon) -> Frames {
		let frames = join(daemon, 2);
		daemon.request(2, Request::Hello {
			version:  wire::VERSION,
			identity: None,
			kind:     ClientKind::Cli,
			window:   String::new(),
			fresh:    false,
			every:    false,
		});
		heard(&frames);
		frames
	}

	fn assert_refused_before_fence(frames: &Frames) {
		let replies = heard(frames);
		let refusal = replies
			.iter()
			.position(|r| matches!(r, Reply::SleepAnswer { pane: 7, error: Some(_), input: true, .. }))
			.expect("the script was told its input was rejected");
		let fence = replies
			.iter()
			.position(|r| matches!(r, Reply::Inspect { id: 42, .. }))
			.expect("the script's inspection was released");
		assert!(refusal < fence);
	}

	#[test]
	fn script_input_fence_waits_for_delivery_and_is_released_on_close() {
		for close in [false, true] {
			let dir = tempfile::tempdir().unwrap();
			let command = format!("exec {CHAT_PROGRAM}");
			let (wakeup, mut daemon, _window, _) = sleepy_daemon(dir.path(), &command);
			let cli = script(&mut daemon);
			daemon.begin_hibernate(7).unwrap();
			settle_sleep(&mut daemon, &wakeup);
			daemon.request(2, Request::Input { pane: 7, bytes: Bytes::from_static(b"sent\r") });
			daemon.request(2, Request::Inspect { id: 42 });
			assert!(
				!heard(&cli)
					.iter()
					.any(|r| matches!(r, Reply::Inspect { .. }))
			);
			if close {
				daemon.request(1, Request::Kill { pane: 7 });
				assert_refused_before_fence(&cli);
			} else {
				settle_sleep(&mut daemon, &wakeup);
				let replies = heard(&cli);
				assert!(
					replies
						.iter()
						.any(|r| matches!(r, Reply::Inspect { id: 42, .. }))
				);
				assert!(
					!replies
						.iter()
						.any(|r| matches!(r, Reply::SleepAnswer { error: Some(_), .. }))
				);
				daemon.note(Note::Gone(2));
				run_until(&mut daemon, &wakeup, &[], |_, _| {
					std::fs::read(dir.path().join("delivered")).is_ok_and(|text| text == b"sent\n")
				});
			}
		}
	}

	#[test]
	fn failed_plugin_restart_retires_the_block_in_every_viewer() {
		let dir = tempfile::tempdir().unwrap();
		let (_wakeup, notes) = channel().unwrap();
		let mut daemon = hibernating(&dir.path().join("daemon.sock"), Store::new(None), notes);
		fed_pane(&mut daemon, 7, "");
		let launch = PluginLaunch { kind: "removed.block".into(), ..PluginLaunch::default() };
		daemon.panes.get_mut(&7).unwrap().plugin = Some(launch.clone());
		let first = hello_at(&mut daemon, 1, wire::VERSION);
		let second = hello_at(&mut daemon, 2, wire::VERSION);
		let epoch = daemon.epoch;
		synced(&mut daemon, &first, 1, 7, epoch, None);
		synced(&mut daemon, &second, 2, 7, epoch, None);
		let mut spawn = shell(dir.path(), &[]);
		spawn.plugin = Some(launch);
		daemon.request(1, Request::RestartPane { id: 10, spawn });
		assert!(!daemon.panes.contains_key(&7));
		for window in [&first, &second] {
			let replies = heard(window);
			assert!(replies.iter().any(|r| matches!(r, Reply::Failed {
				pane: 7,
				terminal: true,
				..
			})));
			assert!(
				!replies
					.iter()
					.any(|r| matches!(r, Reply::Snapshot { pane: 7, .. }))
			);
		}
	}

	#[test]
	fn a_replacement_foreground_job_stays_live_without_inheriting_queued_chat_input() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, notes) = channel().unwrap();
		let store = Store::new(Some(dir.path().join("daemon.state")));
		let mut daemon = hibernating(&dir.path().join("daemon.sock"), store, notes);
		let window = hello_at(&mut daemon, 1, wire::VERSION);
		install_chat(dir.path());
		daemon.request(1, Request::Spawn(shell(dir.path(), &["-i"])));
		daemon.request(1, Request::Input {
			pane:  7,
			bytes: Bytes::from(format!("set -m; {CHAT_PROGRAM}; /bin/cat > replacement\r")),
		});
		run_until(&mut daemon, &wakeup, &[], |daemon, _| daemon.panes[&7].handles.handle.is_some());
		let term = &daemon.panes[&7].term;
		let shell = term.child_pid().unwrap();
		let chat = term.foreground_pgid().unwrap() as u32;
		applied(&mut daemon, &window, 1);
		let cli = script(&mut daemon);
		daemon.begin_hibernate(7).unwrap();
		daemon.request(1, Request::Input { pane: 7, bytes: Bytes::from_static(b"private") });
		daemon.request(2, Request::Input { pane: 7, bytes: Bytes::from_static(b"script") });
		daemon.request(2, Request::Inspect { id: 42 });
		daemon.request(1, Request::Inspect { id: 43 });
		assert!(
			!heard(&cli)
				.iter()
				.any(|r| matches!(r, Reply::Inspect { .. }))
		);
		assert!(
			applied(&mut daemon, &window, 1)
				.iter()
				.any(|r| matches!(r, Reply::Inspect { id: 43, .. }))
		);
		daemon.request(1, Request::Wake { id: 1, pane: 7 });
		let replacement = dir.path().join("replacement");
		run_until(&mut daemon, &wakeup, &[], |daemon, _| {
			replacement.exists()
				&& daemon.panes[&7]
					.term
					.foreground_pgid()
					.is_some_and(|group| {
						let pid = group as u32;
						pid != shell && pid != chat && process::name(pid).as_deref() == Some("cat")
					})
		});
		settle_sleep(&mut daemon, &wakeup);
		assert!(daemon.panes[&7].sleep.is_awake());
		assert_refused_before_fence(&cli);
		let mut replies = applied(&mut daemon, &window, 1);
		replies.extend(applied(&mut daemon, &window, 1));
		assert!(replies.iter().any(|r| matches!(r, Reply::SleepAnswer {
			pane: 7,
			error: Some(_),
			input: true,
			..
		})));
		assert!(
			replies
				.iter()
				.any(|r| matches!(r, Reply::Snapshot { pane: 7, .. }))
		);
		daemon.request(1, Request::Input { pane: 7, bytes: Bytes::from_static(b"new\r") });
		run_until(&mut daemon, &wakeup, &[], |_, _| {
			std::fs::metadata(&replacement).is_ok_and(|file| file.len() > 0)
		});
		assert_eq!(std::fs::read(replacement).unwrap(), b"new\n");
	}

	#[test]
	fn failed_restart_resyncs_the_surviving_live_cold_or_waking_pane() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, mut daemon, window, _) = sleepy_daemon(dir.path(), "exit 0");
		let mut spawn = shell(dir.path(), &[]);
		spawn.program = dir
			.path()
			.join("no-such-program")
			.to_string_lossy()
			.into_owned();
		for phase in 0..3 {
			match phase {
				1 => {
					daemon.begin_hibernate(7).unwrap();
					settle_sleep(&mut daemon, &wakeup);
				},
				2 => daemon.wake(7).unwrap(),
				_ => {},
			}
			applied(&mut daemon, &window, 1);
			daemon.request(1, Request::RestartPane { id: 11, spawn: spawn.clone() });
			let replies = applied(&mut daemon, &window, 1);
			assert!(matches!(replies.first(), Some(Reply::Failed { pane: 7, restart_id: 11, .. })));
			assert!(replies.iter().any(|r| matches!(r, Reply::Synced {
				pane: 7,
				replayed: false,
				..
			})));
			if phase == 0 {
				assert!(
					replies
						.iter()
						.any(|r| matches!(r, Reply::Snapshot { pane: 7, .. }))
				);
			} else {
				assert!(
					replies
						.iter()
						.any(|r| matches!(r, Reply::Hibernated { pane: 7, .. }))
				);
			}
			assert_eq!(
				replies
					.iter()
					.any(|r| matches!(r, Reply::Waking { pane: 7, .. })),
				phase == 2
			);
		}
	}

	#[test]
	fn hibernating_a_foreground_job_keeps_its_integrated_job_control_shell() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, notes) = channel().unwrap();
		let store = Store::new(Some(dir.path().join("daemon.state")));
		let mut daemon = hibernating(&dir.path().join("daemon.sock"), store, notes);
		let _window = hello_at(&mut daemon, 1, wire::VERSION);
		// bash takes the integration whatever the home holds; zsh only when
		// the home has startup files to keep (a CI runner's has none).
		let mut spawn = shell(dir.path(), &[]);
		spawn.program = "/bin/bash".into();
		daemon.request(1, Request::Spawn(spawn));
		assert!(daemon.panes[&7].term.integrated());
		run_until(&mut daemon, &wakeup, &[], |daemon, _| {
			state::at_prompt(daemon.panes[&7].term.screen())
		});
		let shell_pid = daemon.panes[&7].term.child_pid().unwrap();
		install_chat(dir.path());
		let token = stencil_term::resume::Token::generate().unwrap();
		daemon
			.panes
			.get_mut(&7)
			.unwrap()
			.term
			.set_resume_token(token.clone());
		daemon
			.request(1, Request::Input { pane: 7, bytes: Bytes::from(format!("{CHAT_PROGRAM}\r")) });
		run_until(&mut daemon, &wakeup, &[], |daemon, _| daemon.panes[&7].handles.handle.is_some());
		let group = daemon.panes[&7].term.foreground_pgid().unwrap() as u32;
		daemon.begin_hibernate(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		let kept = daemon.panes[&7]
			.frozen()
			.unwrap()
			.kept_shell
			.as_ref()
			.unwrap();
		assert_eq!(kept.child_pid(), Some(shell_pid));
		assert_eq!(kept.resume_token(), Some(&token));
		assert!(state::at_prompt(kept.screen()));
		assert!(process::same_alive(shell_pid, None));
		assert!(!process::same_alive(group, None));
	}

	/// A job that takes the terminal as the chat leaves is a prompt hook
	/// (atuin's) when the prompt follows, and the pane sleeps; one that stays
	/// is the line's next job, and the pane goes live with it.
	#[test]
	fn a_prompt_hook_after_the_chat_does_not_cancel_its_sleep() {
		for returns in [true, false] {
			let dir = tempfile::tempdir().unwrap();
			let (wakeup, notes) = channel().unwrap();
			let store = Store::new(Some(dir.path().join("daemon.state")));
			let mut daemon = hibernating(&dir.path().join("daemon.sock"), store, notes);
			let _window = hello_at(&mut daemon, 1, wire::VERSION);
			let mut spawn = shell(dir.path(), &[]);
			spawn.program = "/bin/bash".into();
			daemon.request(1, Request::Spawn(spawn));
			run_until(&mut daemon, &wakeup, &[], |daemon, _| {
				state::at_prompt(daemon.panes[&7].term.screen())
			});
			let shell_pid = daemon.panes[&7].term.child_pid().unwrap();
			install_chat(dir.path());
			std::fs::write(
				dir.path().join("hook.sh"),
				"touch hooked\nuntil [ -e prompt ]; do /bin/sleep 0.02; done\n",
			)
			.unwrap();
			daemon.request(1, Request::Input {
				pane:  7,
				bytes: Bytes::from(format!(
					"PROMPT_COMMAND=\"/bin/sh hook.sh;$PROMPT_COMMAND\"; {CHAT_PROGRAM}\r"
				)),
			});
			run_until(&mut daemon, &wakeup, &[], |daemon, _| {
				daemon.panes[&7].handles.handle.is_some()
			});
			let chat = daemon.panes[&7].term.foreground_pgid().unwrap() as u32;
			daemon.begin_hibernate(7).unwrap();
			let hooked = dir.path().join("hooked");
			run_until(&mut daemon, &wakeup, &[], |daemon, _| {
				hooked.exists()
					&& daemon.panes[&7]
						.term
						.foreground_pgid()
						.is_some_and(|group| ![shell_pid, chat].contains(&(group as u32)))
			});
			daemon.poll_sleepers();
			let Sleep::Hibernating(h) = &mut daemon.panes.get_mut(&7).unwrap().sleep else {
				panic!("the hook canceled the sleep");
			};
			if returns {
				std::fs::write(dir.path().join("prompt"), "").unwrap();
				settle_sleep(&mut daemon, &wakeup);
				let kept = daemon.panes[&7]
					.frozen()
					.expect("asleep")
					.kept_shell
					.as_ref();
				assert_eq!(kept.and_then(Terminal::child_pid), Some(shell_pid));
			} else {
				h.deadline = Instant::now();
				daemon.poll_sleepers();
				assert!(daemon.panes[&7].sleep.is_awake());
				std::fs::write(dir.path().join("prompt"), "").unwrap();
			}
		}
	}

	#[test]
	fn non_integrated_shell_is_not_retained_without_osc_133_proof() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, notes) = channel().unwrap();
		let store = Store::new(Some(dir.path().join("daemon.state")));
		let mut daemon = hibernating(&dir.path().join("daemon.sock"), store, notes);
		let _window = hello_at(&mut daemon, 1, wire::VERSION);
		daemon.request(1, Request::Spawn(shell(dir.path(), &["-i"])));
		assert!(!daemon.panes[&7].term.integrated());
		install_chat(dir.path());
		daemon.request(1, Request::Input {
			pane:  7,
			bytes: Bytes::from(format!("set -m; {CHAT_PROGRAM}\r")),
		});
		run_until(&mut daemon, &wakeup, &[], |daemon, _| daemon.panes[&7].handles.handle.is_some());
		daemon.begin_hibernate(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		assert!(daemon.panes[&7].frozen().unwrap().kept_shell.is_none());
	}

	#[test]
	fn repeated_wakes_restore_a_draft_only_if_the_program_did_not() {
		let dir = tempfile::tempdir().unwrap();
		let command = format!("stty raw -echo; exec {CHAT_PROGRAM}");
		let (wakeup, mut daemon, _window, _) = sleepy_daemon(dir.path(), &command);
		let frame = |seq, text: &str, sendable| {
			let frame = serde_json::json!({"sf":"s1", "s":seq, "ops":[
				["set", "ed", {"text":text, "sendable":sendable}], ["focus", "ed"]
			]});
			format!("\x1b_tsp;f;{frame}\x1b\\")
		};
		// On each resume the program first shows an empty, editable prompt.
		let mut startup = chat_surface(1);
		startup.extend_from_slice(
			b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"features\":[\"send\"]}\x1b\\",
		);
		startup.extend_from_slice(frame(2, "", false).as_bytes());
		std::fs::write(dir.path().join("chat.tsp"), startup).unwrap();
		let delivered = dir.path().join("delivered");
		for restored in ["draft", "draft", "draft", ""] {
			daemon.begin_hibernate(7).unwrap();
			settle_sleep(&mut daemon, &wakeup);
			daemon.wake(7).unwrap();
			run_until(&mut daemon, &wakeup, &[], |daemon, _| {
				let Sleep::Waking(w) = &daemon.panes[&7].sleep else {
					panic!("wake finished before the composer was ready");
				};
				w.staging
					.screen()
					.user_vars()
					.iter()
					.any(|(name, _)| name == "omp_session_file")
			});
			daemon.poll_sleepers();
			let Sleep::Waking(w) = &mut daemon.panes.get_mut(&7).unwrap().sleep else {
				panic!("wake finished before the composer was ready");
			};
			w.staging
				.screen_mut()
				.feed(frame(3, restored, true).as_bytes());
			daemon.poll_sleepers();
			if restored.is_empty() {
				// The fallback paste must reach the composer before wake finishes.
				let Sleep::Waking(w) = &mut daemon.panes.get_mut(&7).unwrap().sleep else {
					panic!("wake finished before the program echoed the draft");
				};
				w.staging
					.screen_mut()
					.feed(frame(4, "draft", true).as_bytes());
			}
			settle_sleep(&mut daemon, &wakeup);
			daemon.request(1, Request::Input { pane: 7, bytes: Bytes::from_static(b"!\n") });
			run_until(&mut daemon, &wakeup, &[], |_, _| {
				std::fs::read(&delivered).is_ok_and(|bytes| bytes.ends_with(b"!\n"))
			});
			let input = std::fs::read_to_string(&delivered).unwrap();
			std::fs::remove_file(&delivered).unwrap();
			assert_eq!(input.matches("draft").count(), usize::from(restored.is_empty()), "{input:?}");
		}
	}

	#[test]
	fn sleep_then_immediate_wake_keeps_input_from_a_departed_sender_in_order() {
		let dir = tempfile::tempdir().unwrap();
		let command = format!("exec {CHAT_PROGRAM}");
		let (wakeup, mut daemon, window, _) = sleepy_daemon(dir.path(), &command);
		daemon.request(1, Request::Hibernate { id: 1, pane: 7 });
		daemon.request(1, Request::Input { pane: 7, bytes: Bytes::from_static(b"first") });
		daemon.request(1, Request::Wake { id: 2, pane: 7 });
		assert!(Daemon::snapshot_pane(7, &daemon.panes[&7], 0).hibernated);
		assert!(daemon.pack(-1, -1).is_err(), "no handoff in the middle of a stop");
		daemon.request(1, Request::Paste {
			pane:    7,
			text:    "too large".into(),
			flavors: vec![("image/png".into(), Bytes::from(vec![0; HELD_LIMIT]))],
		});
		assert!(
			heard(&window)
				.iter()
				.any(|reply| matches!(reply, Reply::SleepAnswer {
					pane: 7,
					error: Some(_),
					input: true,
					..
				}))
		);
		daemon.request(1, Request::Input { pane: 7, bytes: Bytes::from_static(b" second\r") });
		daemon.note(Note::Gone(1));
		settle_sleep(&mut daemon, &wakeup);
		run_until(&mut daemon, &wakeup, &[], |_, _| {
			std::fs::read(dir.path().join("delivered")).is_ok_and(|text| text == b"first second\n")
		});
	}

	#[test]
	fn clean_exit_before_drawing_preserves_the_snapshot_and_held_input_for_retry() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, mut daemon, window, _) = sleepy_daemon(dir.path(), "exit 0");
		daemon.begin_hibernate(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		let path = daemon.panes[&7].sleep.snapshot_path().unwrap().to_owned();
		let cli = script(&mut daemon);
		daemon.request(1, Request::Input { pane: 7, bytes: Bytes::from_static(b"saved\r") });
		daemon.request(2, Request::Input { pane: 7, bytes: Bytes::from_static(b"rejected\r") });
		daemon.request(2, Request::Inspect { id: 42 });
		assert!(daemon.pack(-1, -1).is_err(), "no handoff in the middle of a wake");
		settle_sleep(&mut daemon, &wakeup);
		assert_refused_before_fence(&cli);
		assert!(path.is_file() && daemon.panes[&7].is_hibernated());
		assert!(
			heard(&window)
				.iter()
				.any(|reply| matches!(reply, Reply::Hibernated { pane: 7, wake_error: Some(_), .. }))
		);
		std::fs::write(dir.path().join("chat.sh"), format!("exec {CHAT_PROGRAM}\n")).unwrap();
		daemon.wake(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		run_until(&mut daemon, &wakeup, &[], |_, _| {
			std::fs::read(dir.path().join("delivered")).is_ok_and(|text| text == b"saved\n")
		});
		assert!(!path.exists());
	}

	#[test]
	fn an_unrelated_program_cannot_steal_queued_input_on_wake() {
		let dir = tempfile::tempdir().unwrap();
		let stolen = dir.path().join("stolen");
		let command = "cat chat.tsp; exec /bin/cat > stolen";
		let (wakeup, mut daemon, _window, _) = sleepy_daemon(dir.path(), command);
		daemon.begin_hibernate(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		daemon.request(1, Request::Input { pane: 7, bytes: Bytes::from_static(b"secret\r") });
		assert!(daemon.panes[&7].is_waking());
		run_until(&mut daemon, &wakeup, &[], |daemon, _| {
			let Sleep::Waking(w) = &daemon.panes[&7].sleep else {
				return false;
			};
			w.staging.screen().surfaces().live().is_some()
				&& w.staging.child_pid().and_then(process::name).as_deref() == Some("cat")
		});
		daemon.poll_sleepers();
		assert!(daemon.panes[&7].is_waking(), "cat must not satisfy omp wake identity");
		assert!(
			std::fs::metadata(&stolen).map_or(true, |m| m.len() == 0),
			"unrelated process must not receive queued input"
		);
		if let Sleep::Waking(w) = &mut daemon.panes.get_mut(&7).unwrap().sleep {
			w.started = Instant::now() - Duration::from_secs(60);
		}
		daemon.poll_sleepers();
		assert!(daemon.panes[&7].is_hibernated(), "wake fails back to hibernated on timeout");
		assert!(std::fs::metadata(&stolen).map_or(true, |m| m.len() == 0));
	}

	#[test]
	fn osc7577_program_matching_rejects_arbitrary_argv1_and_allows_interpreters() {
		let s = |words: &[&str]| words.iter().map(|&w| w.to_owned()).collect::<Vec<_>>();
		assert!(matches_osc7577_program(&s(&["/usr/local/bin/myprog"]), &s(&["myprog", "--flag"])));
		assert!(matches_osc7577_program(
			&s(&["/usr/local/bin/myprog"]),
			&s(&["/usr/bin/python3", "/usr/local/bin/myprog"]),
		));
		assert!(
			matches_osc7577_program(&s(&["/usr/local/bin/myprog"]), &s(&["bun", "/tmp/myprog"]),)
		);
		assert!(!matches_osc7577_program(
			&s(&["/usr/local/bin/myprog"]),
			&s(&["/bin/cat", "/tmp/myprog"]),
		));
		assert!(!matches_osc7577_program(&s(&["python3", "app.py"]), &s(&["python3", "other.py"]),));
		assert!(matches_osc7577_program(
			&s(&["python3", "app.py"]),
			&s(&["python3", "/path/to/app.py"]),
		));
	}

	#[test]
	fn cpu_delta_treats_disappeared_process_as_discontinuous_and_counts_new_children() {
		assert_eq!(cpu_delta(&[(10, 100, 50)], &[(10, 100, 80)]), Some(30));
		assert_eq!(cpu_delta(&[(10, 100, 50)], &[(10, 100, 60), (20, 200, 40)]), Some(50));
		assert_eq!(cpu_delta(&[(10, 100, 50), (20, 200, 40)], &[(10, 100, 60)]), None);
		assert_eq!(cpu_delta(&[(10, 100, 50)], &[(10, 101, 60)]), None);
	}

	#[test]
	fn disconnected_cli_input_is_retired_on_wake_error() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, mut daemon, _window, _) = sleepy_daemon(dir.path(), "exit 0");
		daemon.begin_hibernate(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		let _cli = script(&mut daemon);
		daemon.request(1, Request::Input { pane: 7, bytes: Bytes::from_static(b"window\r") });
		daemon.request(2, Request::Input { pane: 7, bytes: Bytes::from_static(b"cli-stale\r") });
		daemon.note(Note::Gone(2));
		settle_sleep(&mut daemon, &wakeup);
		assert!(daemon.panes[&7].is_hibernated());
		std::fs::write(dir.path().join("chat.sh"), format!("exec {CHAT_PROGRAM}\n")).unwrap();
		daemon.wake(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		run_until(&mut daemon, &wakeup, &[], |_, _| {
			std::fs::read(dir.path().join("delivered")).is_ok_and(|text| text == b"window\n")
		});
	}

	#[test]
	fn lazy_restore_wakes_on_shown_while_manual_hibernation_does_not() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, mut daemon, _window, _) = sleepy_daemon(dir.path(), "exit 0");
		// Ordinary hibernated pane does NOT wake on Shown.
		daemon.begin_hibernate(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		assert!(!daemon.panes[&7].frozen().unwrap().wake_on_show);
		daemon.request(1, Request::Shown { panes: vec![7] });
		assert!(daemon.panes[&7].is_hibernated(), "ordinary hibernate does not wake on tab show");
		// Lazily restored pane wakes when first shown.
		let saved = Daemon::snapshot_pane(7, &daemon.panes[&7], usize::MAX);
		daemon.drop_pane(7);
		let mut live_saved = saved;
		live_saved.hibernated = false;
		assert!(daemon.restore_lazily(&live_saved, ""));
		assert!(daemon.panes[&7].frozen().unwrap().wake_on_show);
		daemon.request(1, Request::Shown { panes: vec![7] });
		assert!(daemon.panes[&7].is_waking(), "lazy restore wakes when first shown");
	}

	#[test]
	fn cold_handoff_retains_a_pane_without_a_descriptor_and_its_snapshot_identity() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, mut daemon, _window, _) = sleepy_daemon(dir.path(), "exit 0");
		daemon.begin_hibernate(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		let snapshot = daemon.panes[&7].frozen().unwrap().meta.snapshot;
		let packed = daemon.pack(-1, -1).unwrap();
		let (_, notes) = channel().unwrap();
		let store = Store::new(Some(dir.path().join("daemon.state")));
		let mut next = hibernating(&dir.path().join("daemon.sock"), store, notes);
		next.take_over(packed.handoff);
		assert_eq!(next.panes[&7].frozen().unwrap().meta.snapshot, snapshot);
		let screen = next.cold_screen(7, true, true).unwrap();
		assert!(
			screen
				.capture(stencil_term::CaptureFormat::Text, stencil_term::Capture {
					scrollback: true,
					surfaces:   true,
				})
				.contains("Needle")
		);
	}

	#[test]
	fn pinned_live_pane_survives_ordinary_restart() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, mut daemon, window, _) = sleepy_daemon(dir.path(), "exit 0");
		daemon.request(1, Request::SetKeepAwake { id: 1, pane: 7, on: true });
		assert!(
			heard(&window)
				.iter()
				.any(|reply| matches!(reply, Reply::SleepState { pane: 7, keep_awake: true, .. }))
		);
		let state = daemon.snapshot(usize::MAX);
		drop(daemon);
		drop(wakeup);
		let (_, notes) = channel().unwrap();
		let store = Store::new(Some(dir.path().join("daemon.state")));
		let mut next = hibernating(&dir.path().join("daemon.sock"), store, notes);
		next.restore(state);
		assert!(next.panes[&7].keep_awake && next.panes[&7].sleep.is_awake());
		assert!(next.sleep_blocker(7, false).is_some());
	}

	#[test]
	fn legacy_window_blocks_sleep_and_attaching_wakes_a_cold_pane() {
		let dir = tempfile::tempdir().unwrap();
		let command = format!("exec {CHAT_PROGRAM}");
		let (wakeup, mut daemon, _window, _) = sleepy_daemon(dir.path(), &command);
		let _legacy = hello_at(&mut daemon, 2, wire::HIBERNATE_LEVEL - 1);
		assert!(daemon.sleep_blocker(7, false).is_some());
		assert!(daemon.begin_hibernate(7).is_err());
		daemon.note(Note::Gone(2));
		daemon.begin_hibernate(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		let legacy = hello_at(&mut daemon, 3, wire::HIBERNATE_LEVEL - 1);
		settle_sleep(&mut daemon, &wakeup);
		assert!(daemon.panes[&7].sleep.is_awake());
		assert!(
			heard(&legacy)
				.iter()
				.any(|reply| matches!(reply, Reply::Snapshot { pane: 7, .. }))
		);
	}

	#[test]
	fn a_paused_cold_checkpoint_is_retried_when_bulk_credit_returns() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, mut daemon, _window, _) = sleepy_daemon(dir.path(), "exit 0");
		daemon.begin_hibernate(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		let Sleep::Hibernated(h) = &mut daemon.panes.get_mut(&7).unwrap().sleep else {
			unreachable!()
		};
		h.frozen.tail_screen = Bytes::from(vec![0; PANE_CREDIT as usize + 1]);
		let mirror = hello_at(&mut daemon, 2, wire::VERSION);
		heard(&mirror);
		daemon
			.clients
			.get_mut(&2)
			.unwrap()
			.view
			.charge(8, PANE_CREDIT + 1, 0);
		daemon.sync(2, 7, daemon.epoch, None);
		assert!(daemon.clients[&2].pane_paused(7));
		daemon.pane_credit(2, 8, PANE_CREDIT + 1);
		let replies = heard(&mirror);
		assert!(
			replies
				.iter()
				.any(|reply| matches!(reply, Reply::Hibernated { pane: 7, .. }))
		);
		assert!(
			replies
				.iter()
				.any(|reply| matches!(reply, Reply::Synced { pane: 7, .. }))
		);
	}

	#[test]
	fn restart_while_waking_replaces_the_snapshot_even_for_the_requester() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, mut daemon, window, _) = sleepy_daemon(dir.path(), "exit 0");
		daemon.begin_hibernate(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		let path = daemon.panes[&7].sleep.snapshot_path().unwrap().to_owned();
		daemon.wake(7).unwrap();
		heard(&window);
		daemon.request(1, Request::RestartPane {
			id:    12,
			spawn: shell(dir.path(), &["-c", "exec /bin/cat"]),
		});
		assert!(daemon.panes[&7].sleep.is_awake());
		assert!(!path.exists());
		assert!(
			heard(&window)
				.iter()
				.any(|reply| matches!(reply, Reply::Snapshot { pane: 7, restart_id: 12, .. }))
		);
	}

	#[test]
	fn cold_scrollback_pages_while_hibernated() {
		let dir = tempfile::tempdir().unwrap();
		let (wakeup, mut daemon, window, _) = sleepy_daemon(dir.path(), "exit 0");
		{
			let screen = daemon.panes.get_mut(&7).unwrap().term.screen_mut();
			for i in 0..40 {
				screen.feed(format!("cold-history-line-{i}\r\n").as_bytes());
			}
		}
		daemon.begin_hibernate(7).unwrap();
		settle_sleep(&mut daemon, &wakeup);
		let snapshot = daemon.panes[&7].frozen().unwrap().meta.snapshot;
		let history_lines = daemon.panes[&7].frozen().unwrap().meta.history_lines;
		assert!(history_lines > 0, "scrollback lines recorded in ColdMeta");
		applied(&mut daemon, &window, 1);
		let epoch = daemon.epoch;
		let replies = synced(&mut daemon, &window, 1, 7, epoch, None);
		assert!(replies.iter().any(|r| matches!(
			r,
			Reply::Synced { pane: 7, lines, generation, .. }
			if *lines == history_lines && *generation == snapshot
		)));
		daemon.request(1, Request::HistoryPage {
			pane:       7,
			before:     history_lines,
			max:        64 * 1024,
			generation: snapshot,
			request:    4,
		});
		let page = heard(&window);
		assert!(
			page.iter().any(|r| matches!(
				r,
				Reply::History { pane: 7, bytes, generation, request: 4, .. }
				if !bytes.is_empty() && *generation == snapshot
			)),
			"expected non-empty cold scrollback page: {page:?}"
		);
		// Generation mismatch resyncs instead of returning stale lines.
		daemon.request(1, Request::HistoryPage {
			pane:       7,
			before:     history_lines,
			max:        64 * 1024,
			generation: snapshot.wrapping_add(1),
			request:    5,
		});
		let resync = applied(&mut daemon, &window, 1);
		assert!(
			resync
				.iter()
				.any(|r| matches!(r, Reply::Hibernated { pane: 7, .. })),
			"generation mismatch should resync cold pane: {resync:?}"
		);
	}
}

/// A window from before the larger UI entry limit hears a plugin with a
/// larger entry failed and the others whole, instead of a catalog it would
/// refuse; a current window hears it as it is.
#[test]
fn an_older_window_hears_a_large_ui_entry_failed() {
	use tern_plugins::catalog::{Catalog, Entry, LARGER_HOST_UI, OLD_ENTRY_LIMIT, Status, UiBundle};
	let large = UiBundle {
		name: String::from("main"),
		source: "-".repeat(OLD_ENTRY_LIMIT + 1),
		..UiBundle::default()
	}
	.sealed();
	let small = UiBundle {
		name: String::from("main"),
		source: String::from("return {}"),
		..UiBundle::default()
	}
	.sealed();
	let catalog = Catalog {
		plugins: vec![
			Entry { id: String::from("large"), ui: vec![large], ..Entry::default() },
			Entry { id: String::from("small"), ui: vec![small], ..Entry::default() },
		],
		..Catalog::default()
	}
	.to_json();
	assert_eq!(super::plugins::catalog_for(catalog.clone(), wire::VERSION), catalog);
	for version in [wire::LARGE_UI_LEVEL - 1, wire::NAMED_UI_LEVEL] {
		let old = Catalog::from_json(&super::plugins::catalog_for(catalog.clone(), version)).unwrap();
		assert_eq!(old.plugins[0].status, Status::Failed(String::from(LARGER_HOST_UI)));
		assert!(old.plugins[0].ui.is_empty());
		assert_eq!(old.plugins[1].status, Status::Ready);
		assert_eq!(old.plugins[1].ui.len(), 1);
	}
}
