use std::sync::atomic::AtomicUsize;

use stencil_git::{
	GitConfig,
	ops::Op,
	repos::Link as _,
	worker::{Event, Job},
};

use super::{
	git_link::{GIT_AVATARS_ID, GIT_LOST},
	sqlite_session::SQLITE_UNREACHABLE,
	*,
};

/// Requests within the byte budget arrive in the order sent, and `close`
/// finishes the connection cleanly after them.
#[cfg(unix)]
#[test]
fn the_socket_writes_in_order_without_holding_up_senders() {
	let (ours, mut daemons) = std::os::unix::net::UnixStream::pair().expect("pair");
	let socket = Socket::open(ours, 64 << 10).expect("writer");
	let input = |pane, len| Request::Input { pane, bytes: Bytes::from(vec![b'x'; len]) };
	socket.send(&input(1, 512));
	socket.send(&input(2, 512));
	socket.send(&input(3, 512));
	for expected in 1..=3 {
		let frame = wire::read_frame(&mut daemons).expect("a frame");
		match Request::decode(Bytes::from(frame)).expect("a request") {
			Request::Input { pane, .. } => assert_eq!(pane, expected),
			other => panic!("unexpected request {other:?}"),
		}
	}
	socket.close();
	let end = wire::read_frame(&mut daemons).expect_err("the connection ends");
	assert_eq!(end.kind(), io::ErrorKind::UnexpectedEof);
}

/// `BoundedQueue` admits a single oversized frame when empty, tracks
/// waiting bytes, and rejects overflow immediately without blocking.
#[test]
fn bounded_queue_rejects_overflow_without_blocking() {
	let queue = BoundedQueue::new(1024);
	let mut sent = 0usize;
	// Empty queue accepts even a single oversized frame (large paste).
	assert_eq!(
		queue.push(4096, || {
			sent += 1;
			true
		}),
		PushOutcome::Queued
	);
	assert_eq!(queue.waiting(), Some(4096));
	queue.took(4096);
	assert_eq!(queue.waiting(), Some(0));

	// Within budget succeeds and accounts for queued bytes.
	assert_eq!(
		queue.push(600, || {
			sent += 1;
			true
		}),
		PushOutcome::Queued
	);
	assert_eq!(queue.waiting(), Some(600));
	assert_eq!(
		queue.push(400, || {
			sent += 1;
			true
		}),
		PushOutcome::Queued
	);
	assert_eq!(queue.waiting(), Some(1000));

	// Exceeding budget while frames wait immediately closes without blocking.
	assert_eq!(
		queue.push(100, || {
			sent += 1;
			true
		}),
		PushOutcome::Overflow { waiting: 1000 }
	);
	assert!(queue.is_closed());
	assert_eq!(sent, 3);

	// Subsequent pushes return `Closed` immediately and do not invoke `send`.
	assert_eq!(
		queue.push(1, || {
			sent += 1;
			true
		}),
		PushOutcome::Closed
	);
	assert_eq!(sent, 3);

	// Reopening (for remote reconnect) restores empty open state.
	queue.reopen();
	assert_eq!(queue.waiting(), Some(0));
	assert_eq!(
		queue.push(10, || {
			sent += 1;
			true
		}),
		PushOutcome::Queued
	);
	assert_eq!(sent, 4);
}

/// When the daemon stops reading and the send queue exceeds its budget,
/// `Socket::send` returns immediately (never blocking on a condvar) and
/// closes the stalled connection.
#[cfg(unix)]
#[test]
fn socket_overflow_returns_immediately_and_closes_connection() {
	let (ours, _daemons) = std::os::unix::net::UnixStream::pair().expect("pair");
	let socket = Socket::open(ours, 1024).expect("writer");
	let input = |pane, len| Request::Input { pane, bytes: Bytes::from(vec![b'x'; len]) };
	// Frame 1 stalls the writer thread in the kernel socket buffer.
	socket.send(&input(1, 8 << 20));
	// Wait briefly for the writer thread to pop frame 1 and block in write.
	let deadline = Instant::now() + Duration::from_secs(2);
	while socket.queued.waiting() != Some(0) && Instant::now() < deadline {
		std::thread::sleep(Duration::from_millis(2));
	}
	// Frame 2 queues within the 1024-byte budget while writer is stalled.
	socket.send(&input(2, 600));
	assert!(!socket.queued.is_closed());
	// Frame 3 overflows the budget: must return immediately and close queue.
	let start = Instant::now();
	socket.send(&input(3, 600));
	assert!(start.elapsed() < Duration::from_millis(500), "send must not block");
	assert!(socket.queued.is_closed(), "overflow transitions queue to closed");
}

/// A batch signals once, with ordered payloads. Draining readiness must
/// allow another reply to schedule the same consumer immediately.
#[test]
fn daemon_batches_wake_only_their_consumers() {
	let (client, _) = recording(wire::SQLITE_LEVEL, None);
	let bus = CapabilityBus::default();
	client.set_bus(bus.clone());
	let session = bus.listen(&[Capability::Session]);
	let open = bus.listen(&[Capability::Open]);
	let sqlite = bus.listen(&[Capability::Sqlite]);
	let signals = Arc::new(AtomicUsize::new(0));
	let counted = Arc::clone(&signals);
	bus.set_wake(stencil_thread::Wake::new(move || {
		counted.fetch_add(1, Ordering::Relaxed);
	}));
	let before = signals.load(Ordering::Relaxed);
	for call in [1, 2] {
		client
			.shared
			.apply(Reply::OpenCall { call, request: String::new() });
	}
	assert_eq!(signals.load(Ordering::Relaxed), before);
	client.shared.wake();
	assert_eq!(signals.load(Ordering::Relaxed), before + 1);
	session.try_recv().unwrap();
	open.try_recv().unwrap();
	assert!(sqlite.is_empty());
	assert!(matches!(client.updates().as_slice(), [
		Update::OpenCall { call: 1, .. },
		Update::OpenCall { call: 2, .. }
	]));

	client.replay(Reply::Layout { json: String::new(), revision: 3 });
	session.try_recv().unwrap();
	assert!(matches!(client.updates().as_slice(), [Update::Layout { revision: 3, .. }]));
	assert!(open.is_empty() && sqlite.is_empty());
	assert_eq!(signals.load(Ordering::Relaxed), before + 2);
}

/// A replacement window picks up news queued while it was disconnected.
#[test]
fn attaching_a_window_delivers_queued_news() {
	let (client, _) = recording(wire::SQLITE_LEVEL, None);
	let old = CapabilityBus::default();
	client.set_bus(old.clone());
	let detached = old.listen(&[Capability::Session]);
	let (tx, rx) = flume::unbounded();
	client.set_wake(stencil_thread::Wake::new(move || {
		tx.send(()).unwrap();
	}));
	rx.try_recv().unwrap();
	client.shared.end_pending("lost");
	client.shared.push(Update::Lost);
	client.shared.wake();
	rx.try_recv().unwrap();
	assert!(detached.is_empty());

	let bus = CapabilityBus::default();
	let session = bus.listen(&[Capability::Session]);
	client.set_bus(bus);
	session.try_recv().unwrap();
	assert!(matches!(client.updates().as_slice(), [Update::Lost]));
	assert!(rx.is_empty());
}

/// Synthetic answers reach just the engine whose queue changed.
#[test]
fn synthetic_engine_wakes_reach_their_consumers() {
	use stencil_db::sqlite::ops::{Engine, Event};

	let (client, _) = sqlite_client();
	let bus = CapabilityBus::default();
	client.set_bus(bus.clone());
	let notebooks = bus.listen(&[Capability::Notebooks]);
	let sqlite = bus.listen(&[Capability::Sqlite]);
	let session = bus.listen(&[Capability::Session]);
	client.notebook_session(1).wake();
	notebooks.try_recv().unwrap();
	assert!(sqlite.is_empty() && session.is_empty());

	client.shared.subsystems().sqlite_down = true;
	let engine = client.sqlite_session(2);
	let ticket = engine.submit(sqlite_open());
	sqlite.try_recv().unwrap();
	assert!(matches!(engine.drain().as_slice(), [(id, Event::Done(_))] if *id == ticket));
	assert!(notebooks.is_empty() && session.is_empty());
}

/// Two launches that each found no daemon and started one open windows
/// of their own once it listens, not one window twice.
#[test]
fn launches_racing_the_daemons_start_open_windows_of_their_own() {
	let dir = tempfile::tempdir().expect("tmp");
	let socket = super::super::private_socket(dir.path());
	let launches = [(); 2].map(|()| {
		let socket = socket.clone();
		stencil_thread::Builder::new("test-launch", stencil_thread::Qos::User)
			.spawn(move || Client::await_daemon(&socket, "", Duration::from_secs(10), Attach::Fresh))
			.expect("spawn")
	});
	stencil_thread::Builder::new("test-daemon", stencil_thread::Qos::User)
		.spawn(move || super::super::serve(&socket))
		.expect("spawn");
	let attached: Vec<(Client, Welcome)> = launches
		.into_iter()
		.map(|launch| launch.join().expect("launch").expect("attached"))
		.collect();
	let mut keys: Vec<Option<&str>> = attached.iter().map(|(_, w)| w.window.as_deref()).collect();
	keys.sort_unstable();
	assert_eq!(keys, [Some(""), Some("2")]);
}

/// The wait for a welcome the hand-over tests give a hello, briefer than
/// [`HANDSHAKE`].
const BRIEF_HANDSHAKE: Duration = Duration::from_millis(100);

/// A window that `tern restart` relaunched says hello while the daemon
/// becomes the installed build in place: the old image drops it
/// unwelcomed, the new one answers past a handshake's wait. The window
/// attaches instead of taking the daemon for an older build's.
#[cfg(unix)]
#[test]
fn a_window_attaches_through_a_daemon_handing_itself_over() {
	let dir = tempfile::tempdir().expect("tmp");
	let socket = super::super::private_socket(dir.path());
	let listener = std::os::unix::net::UnixListener::bind(&socket).expect("listens");
	let daemon = stencil_thread::Builder::new("test-hand-over", stencil_thread::Qos::User)
		.spawn(move || {
			let (mut old, _) = listener.accept().expect("the old image accepts");
			wire::read_frame(&mut old).expect("the hello");
			drop(old);
			thread::sleep(BRIEF_HANDSHAKE + Duration::from_millis(150));
			let (mut new, _) = listener.accept().expect("the new image accepts");
			wire::read_frame(&mut new).expect("the hello again");
			let welcome = Reply::Welcome {
				ids:      1 << 20,
				layout:   None,
				panes:    0,
				identity: Identity::local(),
				conn:     7,
				build:    None,
				version:  wire::VERSION,
				plugins:  None,
				window:   Some(String::new()),
				room:     None,
			};
			wire::write_frame(&mut new, &welcome.frame().expect("encodes")).expect("welcomes");
			new
		})
		.expect("spawn");
	let (_client, welcome) =
		Client::connect_window_within(&socket, "", Attach::Restore, BRIEF_HANDSHAKE)
			.expect("the window attaches");
	assert_eq!(welcome.conn, 7);
	drop(daemon.join());
}

/// A daemon that holds the socket but takes no connection (it is
/// becoming another build in place) is silent, not missing: the window
/// waits for it instead of starting another or running its programs
/// itself.
#[test]
fn a_hello_nobody_takes_is_silent() {
	let dir = tempfile::tempdir().expect("tmp");
	let socket = super::super::private_socket(dir.path());
	let (_claim, _listener) = transport::bind(&socket)
		.expect("listens")
		.expect("private socket");
	let error = Client::connect_window_within(&socket, "", Attach::Fresh, BRIEF_HANDSHAKE)
		.map(drop)
		.expect_err("nobody answers");
	assert!(matches!(ConnectError::from(error), ConnectError::Silent));
}

/// Why [`Refusing`] cannot become another build in place.
#[cfg(unix)]
const NO_HANDOFF: &str = "cannot write the handoff file";

/// A daemon that answers an upgrade in place with why it cannot
/// ([`NO_HANDOFF`]) and keeps every request it gets.
#[cfg(unix)]
struct Refusing {
	/// What it got.
	sent:   Arc<Mutex<Vec<Request>>>,
	/// The client's side it answers.
	shared: Weak<Shared>,
}

#[cfg(unix)]
impl Transport for Refusing {
	fn send(&self, request: &Request) {
		self.sent.lock().push(request.clone());
		if let (Request::Upgrade { id, .. }, Some(shared)) = (request, self.shared.upgrade()) {
			shared.apply(Reply::Error { id: *id, error: String::from(NO_HANDOFF) });
		}
	}

	fn close(&self) {}

	fn rtt(&self) -> Option<Duration> {
		None
	}
}

/// A restart that may only keep the daemon's programs running leaves a
/// daemon that cannot become this build in place running unchanged,
/// saying why: it is never asked to stop.
#[cfg(unix)]
#[test]
fn a_restart_keeping_programs_never_stops_a_daemon_that_cannot_hand_over() {
	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new_cyclic(|this| {
		Shared::new(Refusing { sent: Arc::clone(&sent), shared: this.clone() })
	});
	shared.welcomed(0, wire::VERSION, None);
	let client = Client::from_shared(shared);

	let refused = client.restart_unattached(wire::HANDOFF, Programs::Keep);
	assert_eq!(refused, Err(RestartError::Kept(String::from(NO_HANDOFF))));
	let requests = std::mem::take(&mut *sent.lock());
	assert!(matches!(requests.as_slice(), [Request::Upgrade { .. }]), "{requests:?}");

	let too_old = client.restart_unattached(wire::HANDOFF - 1, Programs::Keep);
	assert!(matches!(too_old, Err(RestartError::Kept(_))), "{too_old:?}");
	let requests = std::mem::take(&mut *sent.lock());
	assert!(requests.is_empty(), "nothing asked of a daemon too old: {requests:?}");
}

/// A daemon that predates relayed controls never receives the unknown
/// request.
#[cfg(unix)]
#[test]
fn a_control_line_is_not_sent_to_a_daemon_below_control_level() {
	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new_cyclic(|this| {
		Shared::new(Refusing { sent: Arc::clone(&sent), shared: this.clone() })
	});
	shared.welcomed(0, wire::CONTROL_LEVEL - 1, None);
	let client = Client::from_shared(shared);

	let error = client
		.control("agents list", Some(Duration::from_millis(50)))
		.expect_err("the daemon predates control");
	assert_eq!(error.kind(), io::ErrorKind::Unsupported);
	assert!(sent.lock().is_empty(), "nothing was sent to the old daemon");
}

/// On macOS a daemon that hands its programs on is asked to first, and
/// only an upgrade that may stay in the same process goes in place when
/// that fails.
#[cfg(target_os = "macos")]
#[test]
fn a_macos_restart_hands_the_programs_to_a_new_process_first() {
	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new_cyclic(|this| {
		Shared::new(Refusing { sent: Arc::clone(&sent), shared: this.clone() })
	});
	shared.welcomed(0, wire::VERSION, None);
	let client = Client::from_shared(shared);
	let handovers = |sent: &Mutex<Vec<Request>>| -> Vec<Handover> {
		std::mem::take(&mut *sent.lock())
			.into_iter()
			.filter_map(|request| match request {
				Request::Upgrade { handover, .. } => Some(handover),
				_ => None,
			})
			.collect()
	};

	let kept = client.restart_unattached(wire::SUCCESSOR, Programs::Keep);
	assert_eq!(kept, Err(RestartError::Kept(String::from(NO_HANDOFF))));
	assert_eq!(handovers(&sent), [Handover::Successor, Handover::InPlace]);

	let older = client.restart_unattached(wire::SUCCESSOR - 1, Programs::Keep);
	assert!(matches!(older, Err(RestartError::Kept(_))), "{older:?}");
	assert_eq!(handovers(&sent), [Handover::InPlace], "a daemon before it goes in place");
}

/// An omp session's answers come by ticket; a cancelled post's and
/// unknown ones are dropped; moving to a new connection fails the posts
/// in flight as lost, and only new posts are answered there.
#[test]
fn omp_posts_answer_by_ticket_and_a_reattach_fails_those_in_flight_as_lost() {
	use crate::daemon::omp::{OmpReply, OmpRequest};

	let posted = |ticket, result| Reply::Omp {
		id:   1,
		json: serde_json::to_string(&OmpReply::Posted { ticket, result }).unwrap(),
	};
	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	let client = Client::from_shared(Arc::clone(&shared));
	let mut session = client.omp_session();
	let body = serde_json::json!({ "model": "@smol" });
	for ticket in 1..=4 {
		session.post(ticket, "/v1/chat/completions", &body, Duration::from_secs(60));
	}
	let Some(Request::Omp { id: 1, json }) = sent.lock().first().cloned() else {
		panic!("no post sent: {:?}", sent.lock());
	};
	assert_eq!(serde_json::from_str::<OmpRequest>(&json).unwrap(), OmpRequest::Post {
		ticket:     1,
		path:       String::from("/v1/chat/completions"),
		body:       body.clone(),
		timeout_ms: 60_000,
	});
	session.cancel(3);
	shared.apply(posted(2, Ok(serde_json::json!("two"))));
	shared.apply(posted(3, Ok(serde_json::json!("cancelled"))));
	shared.apply(posted(9, Ok(serde_json::json!("never posted"))));
	assert_eq!(session.drain(), [(2, Ok(serde_json::json!("two")))]);

	// A redial: tickets 1 and 4 were in flight on the old connection.
	let moved = Arc::new(Mutex::new(Vec::new()));
	let next = Client::from_shared(Arc::new(Shared::new(Recorder(Arc::clone(&moved)))));
	session.reattach(&next);
	let mut lost = session.drain();
	lost.sort_by_key(|(ticket, _)| *ticket);
	assert_eq!(lost, [(1, Err(OmpFailure::Lost)), (4, Err(OmpFailure::Lost))]);
	assert!(moved.lock().is_empty(), "nothing is asked again");
	// A late answer on the old connection reaches nobody.
	shared.apply(posted(1, Ok(serde_json::json!("late"))));
	session.post(5, "/v1/chat/completions", &body, Duration::from_secs(60));
	next.shared.apply(posted(5, Ok(serde_json::json!("five"))));
	assert_eq!(session.drain(), [(5, Ok(serde_json::json!("five")))]);
	// Dropping it closes it on the host.
	drop(session);
	let Some(Request::Omp { id: 1, json }) = moved.lock().last().cloned() else {
		panic!("no close sent");
	};
	assert_eq!(serde_json::from_str::<OmpRequest>(&json).unwrap(), OmpRequest::Close);
}

/// Only a daemon at [`wire::CARLY_LEVEL`] hosts Carly.
#[test]
fn runs_carly_only_from_its_level() {
	let shared = Arc::new(Shared::new(Recorder(Arc::default())));
	let client = Client::from_shared(Arc::clone(&shared));
	shared
		.meta
		.level
		.store(wire::CARLY_LEVEL - 1, Ordering::Relaxed);
	assert!(client.runs_omp());
	assert!(!client.runs_carly());
	shared
		.meta
		.level
		.store(wire::CARLY_LEVEL, Ordering::Relaxed);
	assert!(client.runs_carly());
}

/// The notebook requests `sent` holds, by session.
fn notebook_sent(
	sent: &Mutex<Vec<Request>>,
) -> Vec<(u64, crate::daemon::notebook::NotebookRequest)> {
	sent
		.lock()
		.iter()
		.filter_map(|request| match request {
			Request::Notebook { id, json } => Some((*id, serde_json::from_str(json).unwrap())),
			_ => None,
		})
		.collect()
}

/// A notebook session's reconnect attaches again after the last event
/// applied, a replay of one applied is dropped, and once the daemon says
/// which requests its kernel saw, the queued ones above that go again,
/// in order.
#[test]
fn a_reconnect_attaches_after_the_last_event_and_sends_the_unseen_requests() {
	use stencil_notebook::kernel::{Event, Execute, Kind, Request as KernelRequest};

	use crate::daemon::notebook::{NotebookReply, NotebookRequest, Running};

	let reply = |reply: &NotebookReply| Reply::Notebook {
		id:   1,
		json: serde_json::to_string(reply).unwrap(),
	};
	let execute =
		|id| KernelRequest::Execute { id, code: format!("x = {id}"), options: Execute::default() };
	let running = |seen, seq| Running {
		python: String::from("/usr/bin/python3"),
		info: None,
		seen,
		outstanding: vec![(seen, Kind::Execute)],
		seq,
	};
	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	shared
		.meta
		.level
		.store(wire::NOTEBOOK_LEVEL, Ordering::Relaxed);
	let client = Client::from_shared(Arc::clone(&shared));
	assert!(client.runs_notebooks());
	let session = client.notebook_session(7);
	session.send(&NotebookRequest::Start {
		block:         7,
		nonce:         client.nonce(),
		python:        None,
		dir:           String::from("/srv"),
		figure_format: stencil_notebook::kernel::FigureFormat::Png,
	});
	shared.apply(reply(&NotebookReply::Started(Ok(running(0, 0)))));
	for id in 1..=3 {
		session.send(&NotebookRequest::Kernel(execute(id)));
	}
	let done =
		|request| Event::Done { request, status: stencil_notebook::kernel::Done::Ok, count: Some(1) };
	shared.apply(reply(&NotebookReply::Event { seq: 1, event: done(1) }));
	shared.apply(reply(&NotebookReply::Event { seq: 1, event: done(1) }));
	assert_eq!(session.take_events(), [done(1)]);
	assert!(matches!(&session.take()[..], [NotebookReply::Started(Ok(_))]));

	// The link drops; one more request is made meanwhile.
	session.send(&NotebookRequest::Kernel(execute(4)));
	let moved = Arc::new(Mutex::new(Vec::new()));
	let next = Client::from_shared(Arc::new(Shared::new(Recorder(Arc::clone(&moved)))));
	next
		.shared
		.meta
		.level
		.store(wire::NOTEBOOK_LEVEL, Ordering::Relaxed);
	session.reattach(&next);
	assert_eq!(notebook_sent(&moved), [(1, NotebookRequest::Attach {
		block: 7,
		nonce: client.nonce(),
		seq:   Some(1),
	})]);
	// The parked kernel had forwarded request 2: 3 and 4 go again.
	next.shared.apply(Reply::Notebook {
		id:   1,
		json: serde_json::to_string(&NotebookReply::Attached { running: Some(running(2, 3)) })
			.unwrap(),
	});
	let again: Vec<NotebookRequest> = notebook_sent(&moved)
		.into_iter()
		.skip(1)
		.map(|(_, r)| r)
		.collect();
	assert_eq!(again, [NotebookRequest::Kernel(execute(3)), NotebookRequest::Kernel(execute(4))]);

	// The host's Tern restarted: the next attach finds nothing, and the
	// kernel is reported lost once.
	next.shared.reconnected();
	next.shared.apply(Reply::Notebook {
		id:   1,
		json: serde_json::to_string(&NotebookReply::Attached { running: None }).unwrap(),
	});
	assert!(session.take_lost());
	assert!(!session.take_lost());
	drop(session);
	assert_eq!(notebook_sent(&moved).last().map(|(_, r)| r.clone()), Some(NotebookRequest::Close));
}

/// Below [`wire::NOTEBOOK_LEVEL`] a daemon runs no kernels and hears
/// nothing of a notebook session.
#[test]
fn below_the_notebook_level_nothing_is_sent() {
	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	shared
		.meta
		.level
		.store(wire::NOTEBOOK_LEVEL - 1, Ordering::Relaxed);
	let client = Client::from_shared(Arc::clone(&shared));
	assert!(!client.runs_notebooks());
	let session = client.notebook_session(7);
	session.send(&crate::daemon::notebook::NotebookRequest::Attach {
		block: 7,
		nonce: client.nonce(),
		seq:   None,
	});
	drop(session);
	assert!(notebook_sent(&sent).is_empty());
}

/// The SQLite session requests among `sent`, with their session ids.
fn sqlite_sent(
	sent: &Arc<Mutex<Vec<Request>>>,
) -> Vec<(u64, crate::daemon::sqlite::SqliteRequest)> {
	sent
		.lock()
		.iter()
		.filter_map(|request| match request {
			Request::Sqlite { id, json } => Some((*id, serde_json::from_str(json).unwrap())),
			_ => None,
		})
		.collect()
}

/// A SQLite reply for session 1.
fn sqlite_reply(reply: &crate::daemon::sqlite::SqliteReply) -> Reply {
	Reply::Sqlite { id: 1, json: serde_json::to_string(reply).unwrap() }
}

/// A client at the SQLite level recording what it sends.
fn sqlite_client() -> (Client, Arc<Mutex<Vec<Request>>>) {
	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	shared
		.meta
		.level
		.store(wire::SQLITE_LEVEL, Ordering::Relaxed);
	(Client::from_shared(shared), sent)
}

/// An open of `/srv/a.db`.
fn sqlite_open() -> stencil_db::sqlite::ops::Op {
	stencil_db::sqlite::ops::Op::Open {
		target:  stencil_db::sqlite::conn::Target::file("/srv/a.db"),
		options: stencil_db::sqlite::conn::OpenOptions::default(),
		quotes:  stencil_db::sqlite::ident::Quotes::default(),
		project: None,
	}
}

/// After an open, a reattach resumes the engine after the last event
/// applied, and `Resumed` sends the ops after the last one it got again,
/// in order.
#[test]
fn a_sqlite_reattach_resumes_after_the_last_event_and_resends_the_unseen_ops() {
	use stencil_db::sqlite::ops::{Engine, Event, Landed, Op, Reply as OpReply, Status};

	use crate::daemon::sqlite::{SqliteReply, SqliteRequest};

	let (client, sent) = sqlite_client();
	assert!(client.runs_sqlite());
	let session = client.sqlite_session(7);
	let open = session.submit(sqlite_open());
	assert!(
		matches!(&sqlite_sent(&sent)[..], [(1, SqliteRequest::Open { ticket, block: 7, caps, .. })]
		if *ticket == open && caps.bytes == Some(crate::daemon::sqlite::REMOTE_PAGE_BYTES))
	);
	let write = session.submit(Op::Write);
	let undo = session.submit(Op::Undo);
	let landed = OpReply::Landed(Landed {
		result: Ok(String::new()),
		status: Status { dirty: true, ..Status::default() },
		schema: None,
	});
	client.shared.apply(sqlite_reply(&SqliteReply::Event {
		seq:    1,
		ticket: write,
		event:  Event::Done(Box::new(landed)),
	}));
	assert!(session.busy());

	let (next, moved) = sqlite_client();
	session.reattach(&next);
	assert!(
		matches!(&sqlite_sent(&moved)[..], [(1, SqliteRequest::Resume { nonce, block: 7, seen: 1 })]
		if *nonce == client.nonce())
	);
	// The parked engine got the write but not the undo: it goes again.
	next
		.shared
		.apply(sqlite_reply(&SqliteReply::Resumed { ticket: write }));
	let again = sqlite_sent(&moved);
	assert!(matches!(&again[1..], [(1, SqliteRequest::Op { ticket, op })]
		if *ticket == undo && matches!(**op, Op::Undo)));
	drop(session);
	assert!(matches!(sqlite_sent(&moved).last(), Some((1, SqliteRequest::Close))));
}

/// A lost engine fails its outstanding ops with the reason, reported
/// once; so does a dropped link for ops submitted while it is down.
#[test]
fn a_lost_sqlite_engine_fails_its_outstanding_ops() {
	use stencil_db::sqlite::ops::{Engine, Event, Op, Reply as OpReply};

	use crate::daemon::sqlite::SqliteReply;

	let (client, _sent) = sqlite_client();
	let session = client.sqlite_session(7);
	session.submit(sqlite_open());
	let write = session.submit(Op::Write);
	client
		.shared
		.apply(sqlite_reply(&SqliteReply::Lost(String::from("expired"))));
	let drained = session.drain();
	assert_eq!(drained.len(), 2);
	assert!(matches!(&drained[1], (ticket, Event::Done(reply))
		if *ticket == write && matches!(&**reply, OpReply::Landed(l) if l.result.as_ref().err().map(String::as_str) == Some("expired"))));
	assert!(!session.busy());
	assert_eq!(session.take_lost().as_deref(), Some("expired"));
	assert_eq!(session.take_lost(), None);

	client.shared.end_pending("the connection dropped");
	let undo = session.submit(Op::Undo);
	assert!(matches!(&session.drain()[..], [(ticket, Event::Done(reply))]
		if *ticket == undo && matches!(&**reply, OpReply::Landed(l) if l.result.as_ref().err().map(String::as_str) == Some(SQLITE_UNREACHABLE))));
}

/// Events reach `drain` under their tickets once (a replay is dropped),
/// and log entries reach the mirror.
#[test]
fn sqlite_events_drain_by_ticket_and_the_log_is_mirrored() {
	use stencil_db::sqlite::{
		conn::{Entry, Source},
		ops::{Engine, Event, Op},
	};

	use crate::daemon::sqlite::SqliteReply;

	let (client, _sent) = sqlite_client();
	let session = client.sqlite_session(7);
	session.submit(sqlite_open());
	let count = session.submit(Op::Write);
	let progress = || Event::Progress { done: 1, total: Some(2) };
	for _ in 0..2 {
		client.shared.apply(sqlite_reply(&SqliteReply::Event {
			seq:    1,
			ticket: count,
			event:  progress(),
		}));
	}
	client
		.shared
		.apply(sqlite_reply(&SqliteReply::Log(vec![Entry {
			source: Source::App,
			sql:    String::from("SELECT 1;"),
		}])));
	assert!(matches!(
		&session.drain()[..],
		[(ticket, Event::Progress { done: 1, total: Some(2) })] if *ticket == count
	));
	let logged = session.log().entries(Source::App);
	assert_eq!(logged.len(), 1);
	assert_eq!(logged[0].sql, "SELECT 1;");
	assert_eq!(session.chunk(5000), crate::daemon::sqlite::REMOTE_CHUNK);
}

/// Below [`wire::SQLITE_LEVEL`] a daemon runs no SQLite sessions and
/// hears nothing of one.
#[test]
fn below_the_sqlite_level_nothing_is_sent() {
	use stencil_db::sqlite::ops::Engine;

	let (client, sent) = sqlite_client();
	client
		.shared
		.meta
		.level
		.store(wire::SQLITE_LEVEL - 1, Ordering::Relaxed);
	assert!(!client.runs_sqlite());
	let session = client.sqlite_session(7);
	session.submit(sqlite_open());
	drop(session);
	assert!(sqlite_sent(&sent).is_empty());
}

/// A hosted Carly's replies are taken in order, a replay of one seen is
/// dropped, and a reattach opens her again without taking her, after
/// the last reply seen.
#[test]
fn a_reattach_opens_the_hosted_carly_again_after_what_was_seen() {
	use tern_carly::remote::{Open, Reply as CarlyReply, Request as CarlyRequest, State};

	use crate::daemon::omp::{OmpReply, OmpRequest};

	let reply =
		|reply| Reply::Omp { id: 1, json: serde_json::to_string(&OmpReply::Agent(reply)).unwrap() };
	let events = |seq| CarlyReply::Events { seq, events: Vec::new(), state: State::default() };
	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	let client = Client::from_shared(Arc::clone(&shared));
	let mut session = client.omp_session();
	let open = Open {
		take:      true,
		seen:      None,
		model:     String::from("@smol"),
		host:      tern_carly::prompt::Host::default(),
		tools:     Vec::new(),
		heartbeat: None,
	};
	session.agent(CarlyRequest::Open(open.clone()));
	session.agent(CarlyRequest::SetModel(String::from("@Carly")));
	shared.apply(reply(events(1)));
	shared.apply(reply(events(2)));
	shared.apply(reply(events(2)));
	assert_eq!(session.take_agent(), [events(1), events(2)]);

	let moved = Arc::new(Mutex::new(Vec::new()));
	let next = Client::from_shared(Arc::new(Shared::new(Recorder(Arc::clone(&moved)))));
	session.reattach(&next);
	let Some(Request::Omp { json, .. }) = moved.lock().first().cloned() else {
		panic!("no open sent again");
	};
	let again = Open { take: false, seen: Some(2), model: String::from("@Carly"), ..open };
	assert_eq!(
		serde_json::from_str::<OmpRequest>(&json).unwrap(),
		OmpRequest::Agent(CarlyRequest::Open(again))
	);
}

#[test]
fn hibernation_supersedes_only_live_screens_that_precede_it() {
	let (client, _) = recording(wire::HIBERNATE_LEVEL, None);
	let live = |pane| Reply::Snapshot {
		pane,
		cols: 20,
		rows: 4,
		exited: None,
		keep_open: false,
		screen: Bytes::from(Screen::new(20, 4).save()),
		instance: 0,
		restart_id: 0,
	};
	client.replay(live(4));
	client.replay(live(5));
	client.replay(Reply::Hibernated {
		pane:             4,
		snapshot:         17,
		title:            String::new(),
		cwd:              String::new(),
		cols:             20,
		rows:             4,
		omp_session_file: None,
		keep_awake:       false,
		header:           Bytes::new(),
		tail_screen:      Bytes::new(),
		tail_chunks:      0,
		loaded_chunks:    Vec::new(),
		wake_error:       None,
		instance:         0,
		history_lines:    0,
	});
	assert!(matches!(client.updates().as_slice(), [Update::Hibernated {
		pane: 4,
		snapshot: 17,
		..
	}]));
	assert!(client.take_terminal(4, Config::default()).is_none());
	assert!(client.take_terminal(5, Config::default()).is_some());

	// A live snapshot can also arrive just before the window processes
	// an off-screen eviction triggered by the earlier hibernation.
	client.replay(live(4));
	client.drop_hibernated_mirror(4);
	assert!(client.take_terminal(4, Config::default()).is_some());
}

#[test]
fn overlapping_cold_searches_deliver_out_of_order_without_waiting_for_answers() {
	let (client, _) = recording(wire::HIBERNATE_LEVEL, None);
	assert!(client.surface_search(1, 4, 17, "first", false, vec![2]));
	assert!(client.surface_search(2, 4, 18, "second", true, vec![]));
	client.replay(Reply::SurfaceSearch {
		id:       2,
		pane:     4,
		snapshot: 18,
		hits:     Vec::new(),
	});
	client.replay(Reply::SurfaceChunk {
		pane:     4,
		snapshot: 17,
		chunk:    2,
		bytes:    Bytes::new(),
	});
	client.replay(Reply::SurfaceSearch {
		id:       1,
		pane:     4,
		snapshot: 17,
		hits:     vec![wire::SurfaceSearchHit { chunk: 3, block_id: "b".into(), count: 1 }],
	});
	assert!(matches!(client.updates().as_slice(), [
		Update::SurfaceSearch { id: 2, pane: 4, snapshot: 18, hits: empty },
		Update::SurfaceChunk { pane: 4, snapshot: 17, chunk: 2, .. },
		Update::SurfaceSearch { id: 1, pane: 4, snapshot: 17, hits },
	] if empty.is_empty() && hits[0].chunk == 3));
}

#[test]
fn unsupported_daemons_never_receive_sleep_commands() {
	let (client, sent) = recording(wire::HIBERNATE_LEVEL - 1, None);
	assert!(!client.hibernates());
	assert!(!client.set_keep_awake(4, true));
	assert!(!client.wake(4));
	assert!(!client.surface_chunk(4, 7, 0));
	assert!(!client.surface_search(1, 4, 7, "match", false, vec![]));
	let err = client
		.sleep_command(|id| Request::Hibernate { id, pane: 4 })
		.unwrap_err();
	assert_eq!(err.kind(), io::ErrorKind::Unsupported);
	assert!(sent.lock().is_empty());
}

#[test]
fn sleep_commands_correlate_by_id_and_ignore_input_rejections() {
	let (client, _) = recording(wire::HIBERNATE_LEVEL, None);
	let result = client.sleep_command(|id| {
		// Unsolicited input rejection for the same pane must not consume the
		// pending sleep_command waiter.
		client.replay(Reply::SleepAnswer {
			id,
			pane: 4,
			error: Some("input queue full".into()),
			input: true,
		});
		// Unrelated command answer with a different id goes to updates.
		client.replay(Reply::SleepAnswer { id: id + 99, pane: 5, error: None, input: false });
		// Matching command answer resolves this waiter.
		client.replay(Reply::SleepAnswer {
			id,
			pane: 4,
			error: Some("no recipe".into()),
			input: false,
		});
		Request::Hibernate { id, pane: 4 }
	});
	assert_eq!(result.unwrap_err().to_string(), "no recipe");
	assert!(matches!(client.updates().as_slice(), [
		Update::SleepAnswer { pane: 4, error: Some(err), input: true },
		Update::SleepAnswer { pane: 5, error: None, input: false },
	] if err == "input queue full"));
}

#[test]
fn a_rejected_send_reports_one_failure_for_the_whole_batch_only() {
	let (client, _) = recording(wire::HIBERNATE_LEVEL, None);
	for (pane, reason) in [(5, "wake failed"), (4, "queue full"), (4, "still full")] {
		client.replay(Reply::SleepAnswer { id: 0, pane, error: Some(reason.into()), input: true });
	}
	assert_eq!(client.input_result(4).unwrap_err().to_string(), "queue full");
	assert!(client.input_result(4).is_ok());
	assert_eq!(client.input_result(5).unwrap_err().to_string(), "wake failed");
}

#[test]
fn stale_instance_hibernated_and_waking_are_dropped_after_newer_snapshot() {
	let (client, _) = recording(wire::HIBERNATE_LEVEL, None);
	client.replay(Reply::Snapshot {
		pane:       4,
		cols:       20,
		rows:       4,
		exited:     None,
		keep_open:  false,
		screen:     Bytes::from(Screen::new(20, 4).save()),
		instance:   10,
		restart_id: 0,
	});
	// Out-of-order Hibernated and Waking with older instance numbers must be
	// dropped.
	client.replay(Reply::Hibernated {
		pane:             4,
		snapshot:         1,
		title:            String::new(),
		cwd:              String::new(),
		cols:             20,
		rows:             4,
		omp_session_file: None,
		keep_awake:       false,
		header:           Bytes::new(),
		tail_screen:      Bytes::new(),
		tail_chunks:      0,
		loaded_chunks:    Vec::new(),
		wake_error:       None,
		instance:         9,
		history_lines:    0,
	});
	client.replay(Reply::Waking { pane: 4, instance: 9 });
	assert!(client.updates().is_empty());
	assert!(
		client
			.take_terminal_meta(4, Config::default())
			.is_some_and(|t| t.instance == 10)
	);
}

#[test]
fn pane_restart_replaces_a_late_wake_atomically_and_supports_older_daemons() {
	let spawn = Spawn {
		pane:      4,
		cwd:       "/tmp".into(),
		program:   "/bin/sh".into(),
		args:      vec!["-l".into()],
		cols:      80,
		rows:      24,
		theme:     None,
		keep_open: true,
		prompt:    None,
		plugin:    None,
		limits:    None,
		reopens:   None,
	};
	let (client, sent) = recording(wire::HIBERNATE_LEVEL, None);
	let snapshot = |instance, restart_id| Reply::Snapshot {
		pane: 4,
		cols: 20,
		rows: 4,
		exited: None,
		keep_open: false,
		screen: Bytes::from(Screen::new(20, 4).save()),
		instance,
		restart_id,
	};
	client.replay(snapshot(1, 0));
	client.replay(Reply::PaneReceipt { pane: 4, bytes: 600 });
	let RestartOutcome::Atomic(restart_id) = client.restart_pane(spawn.clone(), Config::default())
	else {
		panic!("expected atomic restart on level-81 daemon");
	};
	assert!(client.take_terminal(4, Config::default()).is_none());
	let requests = drain(&sent);
	let [Request::PaneCredit { pane: 4, bytes: 600 }, restart] = requests.as_slice() else {
		panic!("expected the old screen paid for before a single atomic restart, got {requests:?}");
	};
	assert_eq!(
		Request::decode(restart.encode().into()),
		Ok(Request::RestartPane { id: restart_id, spawn: spawn.clone() })
	);

	// An in-flight wake snapshot arriving after restart_pane has a different
	// restart_id (0) so callers can distinguish it from the restart's own reply.
	client.replay(snapshot(2, 0));
	let wake_meta = client.take_terminal_meta(4, Config::default()).unwrap();
	assert_eq!(wake_meta.restart_id, 0);
	assert_ne!(wake_meta.restart_id, restart_id);
	let _ = client.updates();

	// Even a receipt still in transit must not stick to an orphaned inbox.
	client.replay(Reply::PaneReceipt { pane: 4, bytes: 50 });
	let _ = drain(&sent);
	client.replay(Reply::Failed {
		pane: 4,
		error: "launch refused".into(),
		terminal: false,
		restart_id,
	});
	client.replay(snapshot(3, 0));
	assert!(matches!(client.updates().as_slice(), [
		Update::Failed { pane: 4, terminal: false, restart_id: id, .. },
		Update::Resync { pane: 4 }
	] if *id == restart_id));
	let mut original = client.take_terminal(4, Config::default()).unwrap();
	// A retry with an installed terminal must leave that parser in charge.
	client.replay(Reply::PaneReceipt { pane: 4, bytes: 300 });
	let RestartOutcome::Atomic(_) = client.restart_pane(spawn.clone(), Config::default()) else {
		panic!("expected atomic retry");
	};
	assert!(matches!(drain(&sent).as_slice(), [Request::RestartPane { .. }]));
	original.pump();
	assert_eq!(drain(&sent), [Request::PaneCredit { pane: 4, bytes: 300 }]);

	let (legacy, legacy_sent) = recording(wire::HIBERNATE_LEVEL - 1, None);
	assert!(matches!(
		legacy.restart_pane(spawn.clone(), Config::default()),
		RestartOutcome::Legacy(_)
	));
	assert_eq!(*legacy_sent.lock(), [Request::Kill { pane: 4 }, Request::Spawn(spawn)]);
}

#[test]
fn terminal_plugin_failure_retires_only_the_preceding_screen_in_another_viewer() {
	let (client, _) = recording(wire::HIBERNATE_LEVEL, None);
	let snapshot = |pane, cols| Reply::Snapshot {
		pane,
		cols,
		rows: 4,
		exited: None,
		keep_open: false,
		screen: Bytes::from(Screen::new(cols, 4).save()),
		instance: 0,
		restart_id: 0,
	};

	// This window did not request either restart. Both old screens are
	// waiting for the window to install them when the failures arrive.
	client.replay(snapshot(4, 20));
	client.replay(snapshot(5, 30));
	client.replay(Reply::Failed {
		pane:       4,
		error:      "block unavailable".into(),
		terminal:   true,
		restart_id: 0,
	});
	client.replay(Reply::Failed {
		pane:       5,
		error:      "program retained".into(),
		terminal:   false,
		restart_id: 0,
	});
	assert!(!client.screen_waits(4));
	assert!(client.screen_waits(5));

	// A successful retry can arrive before the window drains either failure.
	client.replay(snapshot(4, 40));
	assert!(matches!(client.updates().as_slice(), [
		Update::Failed { pane: 4, .. },
		Update::Failed { pane: 5, .. }
	]));
	let replacement = client.take_terminal(4, Config::default()).unwrap();
	assert_eq!(replacement.screen().cols(), 40);
	let surviving = client.take_terminal(5, Config::default()).unwrap();
	assert_eq!(surviving.screen().cols(), 30);
}

#[test]
fn sleeping_paste_preserves_non_text_clipboard_data() {
	let (client, sent) = recording(wire::HIBERNATE_LEVEL, None);
	client.paste(4, "preview", vec![("image/png".into(), vec![0, 255, 1])]);
	let encoded = sent.lock().last().unwrap().encode();
	assert_eq!(
		Request::decode(encoded.into()),
		Ok(Request::Paste {
			pane:    4,
			text:    "preview".into(),
			flavors: vec![("image/png".into(), Bytes::from_static(&[0, 255, 1]))],
		})
	);
}

/// A mirror takes what the daemon's prompt engine sends: a pane whose
/// screen came takes it when the session applies the update, one whose
/// screen is still on its way with that screen — but not what came
/// before the screen, which carries it already. The config a window
/// gives goes to the daemon and to the panes it starts.
#[test]
fn mirrors_take_the_daemons_prompt_values_and_config_in_order_with_their_screens() {
	use stencil_term::{Layout, PromptStyle, Values};

	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	let client = Client::from_shared(Arc::clone(&shared));
	let mut config = PromptConfig { style: PromptStyle::Lean, ..PromptConfig::default() };
	config.parts.layout = Some(Layout { left: vec![String::from("vcs")], right: vec![] });
	client.prompt_config(config.clone());
	assert_eq!(sent.lock().last(), Some(&Request::PromptConfig(config.clone())));
	let values = |cwd: &str| Arc::new(Values { cwd: cwd.to_owned(), ..Values::default() });

	// A pane this window starts takes the config at once.
	let spawn = Spawn {
		pane:      3,
		cwd:       String::from("/"),
		program:   String::new(),
		args:      Vec::new(),
		cols:      20,
		rows:      4,
		theme:     None,
		keep_open: false,
		prompt:    Some(PromptStyle::Lean),
		plugin:    None,
		limits:    None,
		reopens:   None,
	};
	// While a preview shows, a new pane takes it; a commit ends it.
	let rainbow = PromptConfig { style: PromptStyle::Rainbow, ..config.clone() };
	client.prompt_preview(Some(rainbow.clone()));
	assert_eq!(sent.lock().last(), Some(&Request::PromptPreview(Some(rainbow.clone()))));
	let previewed = client.spawn(Spawn { pane: 9, ..spawn.clone() }, Config::default());
	assert_eq!(*previewed.screen().prompt_config(), rainbow);
	client.prompt_config(config.clone());
	let mut term = client.spawn(spawn, Config::default());
	assert_eq!(*term.screen().prompt_config(), config);
	shared.apply(Reply::PromptValues { pane: 3, values: values("/a") });
	assert_eq!(shared.session.lock().updates.last(), Some(&Update::Prompt { pane: 3 }));
	let news = client.take_prompt(3).expect("news");
	assert_eq!(news.values, Some(values("/a")));
	news.apply(term.screen_mut());
	assert_eq!(client.take_prompt(3), None, "taken");

	// Another pane: what came before its screen is dropped, what came
	// after reaches it with the screen.
	shared.apply(Reply::PromptValues { pane: 4, values: values("/old") });
	let screen = stencil_term::Screen::new(20, 4);
	shared.apply(Reply::Snapshot {
		pane:       4,
		cols:       20,
		rows:       4,
		exited:     None,
		keep_open:  false,
		screen:     Bytes::from(screen.save()),
		instance:   0,
		restart_id: 0,
	});
	assert_eq!(client.take_prompt(4), None, "the screen carries it");
	let other = PromptConfig { style: PromptStyle::Lean, ..PromptConfig::default() };
	shared.apply(Reply::PromptConfig { pane: 4, config: other.clone() });
	let term = client.take_terminal(4, Config::default()).expect("screen");
	assert_eq!(*term.screen().prompt_config(), other);
	assert_eq!(client.take_prompt(4), None, "taken with the screen");
}

/// The git requests sent, decoded.
fn git_sent(sent: &Mutex<Vec<Request>>) -> Vec<super::super::git::GitRequest> {
	sent
		.lock()
		.iter()
		.filter_map(|r| match r {
			Request::Git { json, .. } => serde_json::from_str(json).ok(),
			_ => None,
		})
		.collect()
}

#[test]
fn remote_git_summaries_ignore_late_answers_and_resume_after_reconnect() {
	use super::super::git::{GitReply, GitRequest};

	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	shared.welcomed(0, wire::GIT_SUMMARY_LEVEL, None);
	let mut link = Client::from_shared(Arc::clone(&shared)).git_link("box");
	let watch = |link: &mut GitLink, dir: &str| {
		link.watch(vec![dir.into()]);
		let requests = sent.lock();
		let Some(Request::Git { id, .. }) = requests.last() else {
			panic!("no request")
		};
		*id
	};
	let answer = |id, branch: &str| {
		let summary =
			stencil_vcs::WorktreeSummary { branch: Some(branch.to_owned()), ..Default::default() };
		let reply = GitReply::Summaries(vec![Some(summary)]);
		shared.apply(Reply::Git { id, json: serde_json::to_string(&reply).unwrap() });
	};
	let old = watch(&mut link, "/old");
	let current = watch(&mut link, "/new");
	answer(current, "feature");
	answer(old, "main");
	assert!(link.poll_summaries());
	assert_eq!(link.summary(Path::new("/new")).unwrap().branch.as_deref(), Some("feature"));
	assert!(link.summary(Path::new("/old")).is_none());
	shared.end_pending("gone");
	sent.lock().clear();
	shared.reconnected();
	assert_eq!(git_sent(&sent), [GitRequest::Watch(vec![String::from("/new")])]);
	link.watch(Vec::new());
	answer(current, "stale");
	assert!(!link.poll_summaries());
	assert!(link.summary(Path::new("/new")).is_none());
}

#[test]
fn remote_git_summaries_do_not_ask_an_older_daemon() {
	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	shared.welcomed(0, wire::GIT_SUMMARY_LEVEL - 1, None);
	let mut link = Client::from_shared(Arc::clone(&shared)).git_link("box");
	link.watch(vec!["/project".into()]);
	shared.end_pending("gone");
	shared.reconnected();
	assert!(git_sent(&sent).is_empty());
	assert!(link.summary(Path::new("/project")).is_none());
}

/// A dropped link fails the operations in flight and any asked while
/// it is down (their answers could never come), sends nothing until the
/// reconnect, then reopens each engine before anything else reaches it
/// and asks again the reads and finds that were unanswered; only a link
/// gone for good fails finds.
#[test]
fn a_reconnect_reopens_git_engines_before_their_reads_and_finds() {
	use super::super::git::GitRequest;

	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	shared.welcomed(0, super::super::wire::GIT_LEVEL, None);
	let link = Client::from_shared(Arc::clone(&shared)).git_link("box");
	let found = Arc::new(Mutex::new(None));
	let into = Arc::clone(&found);
	let done = Box::new(move |root| *into.lock() = Some(root));
	link.find(Path::new("/srv/x"), &GitConfig::default(), done);
	let engine = link.open(Path::new("/srv/x"), GitConfig::default());
	let open = engine.submit(Job::Open);
	let op = engine.submit(Job::Op(Op::StageAll));
	let detail = engine.submit(Job::RepoPrefs);
	assert!(open < op && op < detail);
	assert_eq!(git_sent(&sent).len(), 4, "find, open, op, read");
	sent.lock().clear();

	shared.end_pending("gone");
	assert_eq!(*found.lock(), None, "a find waits for the reconnect");
	let lost = |op| Event::Done { op, result: Err(String::from(GIT_LOST)) };
	assert_eq!(engine.drain(), vec![(op, lost(Op::StageAll))]);
	// Asked while down: an operation fails at once, a read waits.
	let late_op = engine.submit(Job::Op(Op::StageAll));
	let late_read = engine.submit(Job::HeadMessage);
	assert_eq!(engine.drain(), vec![(late_op, lost(Op::StageAll))]);
	assert!(git_sent(&sent).is_empty(), "nothing goes out while the link is down");

	shared.reconnected();
	let again = git_sent(&sent);
	assert!(matches!(again[0], GitRequest::Open { ticket, .. } if ticket == open), "{again:?}");
	let jobs: Vec<u64> = again
		.iter()
		.filter_map(|r| match r {
			GitRequest::Job { ticket, .. } => Some(*ticket),
			_ => None,
		})
		.collect();
	assert_eq!(jobs, vec![detail, late_read], "unanswered reads, after the open");
	assert!(matches!(again.last(), Some(GitRequest::Find { .. })), "{again:?}");

	// An answered read is not asked again.
	let prefs = Event::Failed { what: "repository preferences".into(), error: String::new() };
	let reply = super::super::git::GitReply::Event { ticket: detail, event: prefs };
	let id = *shared
		.git_line()
		.state
		.lock()
		.tracks
		.keys()
		.next()
		.expect("a session");
	shared
		.git_line()
		.reply(id, &serde_json::to_string(&reply).expect("json"));
	sent.lock().clear();
	shared.end_pending("gone");
	shared.reconnected();
	let tickets: Vec<u64> = git_sent(&sent)
		.iter()
		.filter_map(|r| match r {
			GitRequest::Job { ticket, .. } => Some(*ticket),
			_ => None,
		})
		.collect();
	assert_eq!(tickets, vec![late_read]);

	shared.end_feed();
	assert_eq!(*found.lock(), Some(Err(String::from(GIT_LOST))), "gone for good");
	drop(engine);
	assert!(shared.git_line().state.lock().tracks.is_empty());
}

/// Refreshes the engine coalesces leave no ticket behind, and a
/// reconnect reopens the engine at the history its view paged in (an
/// answered `Job::Snapshot`'s limit), asking again neither snapshots
/// nor refreshes (the reopen reads a snapshot).
#[test]
fn a_reconnect_keeps_the_paged_history_and_reads_one_snapshot() {
	use super::super::git::{GitReply, GitRequest};

	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	shared.welcomed(0, super::super::wire::GIT_LEVEL, None);
	let link = Client::from_shared(Arc::clone(&shared)).git_link("box");
	let engine = link.open(Path::new("/srv/x"), GitConfig::default());
	let open = engine.submit(Job::Open);
	let id = *shared
		.git_line()
		.state
		.lock()
		.tracks
		.keys()
		.next()
		.expect("a session");
	let track = Arc::clone(&shared.git_line().state.lock().tracks[&id]);
	assert!(matches!(
		track.open(&track.state.lock()),
		Some(GitRequest::Open { limit: stencil_git::worker::DEFAULT_LIMIT, .. })
	));

	let paged = engine.submit(Job::Snapshot { limit: 800 });
	let answer = Event::Failed { what: "snapshot".into(), error: String::new() };
	let reply = GitReply::Event { ticket: paged, event: answer };
	shared
		.git_line()
		.reply(id, &serde_json::to_string(&reply).expect("json"));
	let refreshes: Vec<u64> = (0..3).map(|_| engine.submit(Job::Refresh)).collect();
	let pending: Vec<u64> = track.state.lock().reads.keys().copied().collect();
	assert_eq!(pending, refreshes[2..], "only the newest refresh waits");

	sent.lock().clear();
	shared.end_pending("gone");
	shared.reconnected();
	let again = git_sent(&sent);
	assert_eq!(again.len(), 1, "{again:?}");
	assert!(
		matches!(again[0], GitRequest::Open { ticket, limit: 800, .. } if ticket == open),
		"{again:?}"
	);
	assert!(track.state.lock().reads.is_empty());
}

/// A daemon reached again that runs no git (an older build) gets no
/// git requests.
#[test]
fn a_reconnect_to_a_daemon_without_git_sends_it_none() {
	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	shared.welcomed(0, super::super::wire::GIT_LEVEL, None);
	let link = Client::from_shared(Arc::clone(&shared)).git_link("box");
	let engine = link.open(Path::new("/srv/x"), GitConfig::default());
	engine.submit(Job::Open);
	shared.end_pending("gone");
	sent.lock().clear();
	shared.welcomed(0, super::super::wire::GIT_LEVEL - 1, None);
	shared.reconnected();
	assert!(!shared.runs_git());
	assert!(git_sent(&sent).is_empty());
}

/// Below [`super::super::wire::GIT_HOST_LEVEL`] a create, a staging
/// units read and an avatar ask are answered here ("too old", or the
/// initials) without sending anything.
#[test]
fn a_daemon_too_old_to_host_git_gets_no_create_staging_or_avatar_asks() {
	use stencil_git::repos::Create;

	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	shared.welcomed(0, super::super::wire::GIT_HOST_LEVEL - 1, None);
	let link = Client::from_shared(Arc::clone(&shared)).git_link("box");
	let created = Arc::new(Mutex::new(None));
	let into = Arc::clone(&created);
	let how = Create::Init { dir: "/srv/new".into(), branch: String::from("main") };
	link.create(how, &GitConfig::default(), Box::new(move |root| *into.lock() = Some(root)));
	let why = created
		.lock()
		.take()
		.expect("answered at once")
		.expect_err("too old");
	assert!(why.starts_with("box runs an older Tern"), "{why}");
	assert!(why.ends_with("to create repositories there."), "{why}");

	let engine = link.open(Path::new("/srv/x"), GitConfig::default());
	engine.submit(Job::Open);
	sent.lock().clear();
	let units = engine.submit(Job::StageUnits { tracked: Vec::new(), untracked: Vec::new() });
	let drained = engine.drain();
	assert!(
		matches!(&drained[..], [(t, Event::StageUnits(Err(why)))]
			if *t == units && why.ends_with("to use AI staging there.")),
		"{drained:?}"
	);
	link.avatar("a@example.com", None);
	assert!(link.avatars().is_empty());
	assert!(git_sent(&sent).is_empty(), "nothing goes out");
}

/// Below [`super::super::wire::GIT_BLOB_LEVEL`] a stored file read is
/// answered here ("too old") without sending anything; from it on it
/// goes out.
#[test]
fn a_daemon_too_old_to_read_blobs_gets_no_blob_reads() {
	use stencil_git::asset::Blob;

	use super::super::git::GitRequest;

	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	shared.welcomed(0, super::super::wire::GIT_BLOB_LEVEL - 1, None);
	let link = Client::from_shared(Arc::clone(&shared)).git_link("box");
	let engine = link.open(Path::new("/srv/x"), GitConfig::default());
	engine.submit(Job::Open);
	sent.lock().clear();
	let spec = String::from("HEAD:m.glb");
	let read = engine.submit(Job::Blob { spec: spec.clone() });
	let drained = engine.drain();
	assert!(
		matches!(&drained[..], [(t, Event::Blob { spec: s, blob: Blob::Failed(why) })]
			if *t == read && *s == spec && why.ends_with("to show stored files there.")),
		"{drained:?}"
	);
	assert!(git_sent(&sent).is_empty(), "nothing goes out");

	shared.welcomed(0, super::super::wire::GIT_BLOB_LEVEL, None);
	let read = engine.submit(Job::Blob { spec: spec.clone() });
	assert!(
		git_sent(&sent).iter().any(|r| matches!(
			r,
			GitRequest::Job { ticket, job: Job::Blob { spec: s } } if *ticket == read && *s == spec
		)),
		"{:?}",
		git_sent(&sent)
	);
}

/// Below [`super::super::wire::GIT_PEEK_LEVEL`] a diff preview (which
/// such a daemon drops unanswered) is answered here as unsupported, with
/// no error and nothing sent; from it on it goes out.
#[test]
fn a_daemon_too_old_to_read_previews_gets_none_and_the_preview_falls_back() {
	use stencil_git::{
		model::{DiffRequest, Scope},
		worker::Peeked,
	};

	use super::super::git::GitRequest;

	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	shared.welcomed(0, super::super::wire::GIT_PEEK_LEVEL - 1, None);
	let link = Client::from_shared(Arc::clone(&shared)).git_link("box");
	let engine = link.open(Path::new("/srv/x"), GitConfig::default());
	engine.submit(Job::Open);
	sent.lock().clear();
	let request = DiffRequest {
		path:       String::from("a.rs"),
		old_path:   None,
		scope:      Scope::Unstaged,
		whitespace: Default::default(),
	};
	let peek = engine.submit(Job::Peek(request.clone()));
	let drained = engine.drain();
	assert!(
		matches!(&drained[..], [(t, Event::Peek(Peeked::Unsupported))] if *t == peek),
		"{drained:?}"
	);
	assert!(git_sent(&sent).is_empty(), "nothing goes out");

	shared.welcomed(0, super::super::wire::GIT_PEEK_LEVEL, None);
	let peek = engine.submit(Job::Peek(request.clone()));
	assert!(
		git_sent(&sent).iter().any(|r| matches!(
			r,
			GitRequest::Job { ticket, job: Job::Peek(asked) } if *ticket == peek && *asked == request
		)),
		"{:?}",
		git_sent(&sent)
	);
	assert!(engine.drain().is_empty(), "the daemon answers it");
}

/// Avatar asks go out once each, are asked again after a reconnect
/// until their picture arrived, and a create in flight fails when the
/// link drops (it is never asked again).
#[test]
fn a_reconnect_asks_again_for_avatars_not_received_and_fails_creates() {
	use stencil_git::repos::Create;

	use super::super::git::{GitReply, GitRequest};

	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	shared.welcomed(0, super::super::wire::GIT_HOST_LEVEL, None);
	let link = Client::from_shared(Arc::clone(&shared)).git_link("box");
	link.avatar("a@example.com", None);
	link.avatar("a@example.com", None);
	link.avatar("b@example.com", Some((String::from("o"), String::from("r"))));
	let asks = |sent: &Mutex<Vec<Request>>| -> Vec<String> {
		let mut emails: Vec<String> = git_sent(sent)
			.into_iter()
			.filter_map(|r| match r {
				GitRequest::Avatar { email, .. } => Some(email),
				_ => None,
			})
			.collect();
		emails.sort();
		emails
	};
	assert_eq!(asks(&sent), ["a@example.com", "b@example.com"], "each asked once");
	let created = Arc::new(Mutex::new(None));
	let into = Arc::clone(&created);
	let how = Create::Init { dir: "/srv/new".into(), branch: String::new() };
	link.create(how, &GitConfig::default(), Box::new(move |root| *into.lock() = Some(root)));
	assert!(
		git_sent(&sent)
			.iter()
			.any(|r| matches!(r, GitRequest::Create { .. }))
	);

	let avatar = stencil_git::avatars::Avatar {
		width:  1,
		height: 1,
		pixels: vec![stencil_color::PremulRgba8([0, 0, 0, 255])],
	};
	let reply = GitReply::Avatar { email: String::from("a@example.com"), avatar };
	shared
		.git_line()
		.reply(GIT_AVATARS_ID, &serde_json::to_string(&reply).expect("json"));
	assert_eq!(link.avatars().len(), 1);

	sent.lock().clear();
	shared.end_pending("gone");
	assert_eq!(*created.lock(), Some(Err(String::from(GIT_LOST))), "a create fails");
	shared.reconnected();
	assert_eq!(asks(&sent), ["b@example.com"], "only the one not received");
	assert!(
		!git_sent(&sent)
			.iter()
			.any(|r| matches!(r, GitRequest::Create { .. }))
	);
}

/// A git link reattached to a second connection (a browser tab's
/// redial) re-sends the open and the unanswered reads there, fails the
/// operations in flight, and the new connection's replies reach the same
/// session; the old connection's no longer do.
#[test]
fn a_reattached_git_link_reopens_its_sessions_on_the_new_connection() {
	use super::super::git::{GitReply, GitRequest};

	let old_sent = Arc::new(Mutex::new(Vec::new()));
	let old = Arc::new(Shared::new(Recorder(Arc::clone(&old_sent))));
	old.welcomed(0, super::super::wire::GIT_HOST_LEVEL, None);
	let link = Client::from_shared(Arc::clone(&old)).git_link("box");
	let engine = link.open(Path::new("/srv/x"), GitConfig::default());
	let open = engine.submit(Job::Open);
	let op = engine.submit(Job::Op(Op::StageAll));
	let read = engine.submit(Job::HeadMessage);
	old.end_feed();
	let lost = Event::Done { op: Op::StageAll, result: Err(String::from(GIT_LOST)) };
	assert_eq!(engine.drain(), vec![(op, lost)]);

	let sent = Arc::new(Mutex::new(Vec::new()));
	let new = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	new.welcomed(0, super::super::wire::GIT_HOST_LEVEL, None);
	assert!(link.reattach(&Client::from_shared(Arc::clone(&new))));
	let again = git_sent(&sent);
	assert!(matches!(again[0], GitRequest::Open { ticket, .. } if ticket == open), "{again:?}");
	assert!(matches!(&again[1..], [GitRequest::Job { ticket, .. }] if *ticket == read), "{again:?}");
	assert!(link.reattach(&Client::from_shared(Arc::clone(&new))), "already there: nothing moves");
	assert_eq!(git_sent(&sent).len(), 2);

	let id = *new
		.git_line()
		.state
		.lock()
		.tracks
		.keys()
		.next()
		.expect("a session");
	let message = || Event::HeadMessage { subject: String::from("s"), body: String::new() };
	let reply = GitReply::Event { ticket: read, event: message() };
	let json = serde_json::to_string(&reply).expect("json");
	old.git_line().reply(id, &json);
	assert!(engine.drain().is_empty(), "the old connection reaches nothing");
	new.git_line().reply(id, &json);
	assert_eq!(engine.drain(), vec![(read, message())]);
	let next = engine.submit(Job::RepoPrefs);
	let asked = |sent: &Mutex<Vec<Request>>| {
		git_sent(sent)
			.iter()
			.any(|r| matches!(r, GitRequest::Job { ticket, .. } if *ticket == next))
	};
	assert!(asked(&sent));
	assert!(!asked(&old_sent));
}

/// A link that reconnects asks a Files engine again for what its new
/// engine there never heard: its root, and a project resolution whose
/// answer was lost with the old one (the pane waited for it and followed
/// nothing on that host). An answered resolution is not asked again.
#[test]
fn a_reconnect_asks_a_files_engine_again_for_its_root_and_an_unanswered_resolution() {
	use std::path::PathBuf;

	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	let tree = Client::from_shared(Arc::clone(&shared)).fs_session();
	let sent_fs = || -> Vec<fs::Request> {
		let mut sent = sent.lock();
		let taken = sent
			.iter()
			.filter_map(|r| match r {
				Request::Fs { request, .. } => Some(request.clone()),
				_ => None,
			})
			.collect();
		sent.clear();
		taken
	};
	let open = fs::Request::Open { root: PathBuf::from("/h"), opts: fs::Opts::default() };
	let resolve = fs::Request::Resolve { dir: PathBuf::from("/h/src") };
	tree.send(open.clone());
	tree.send(resolve.clone());
	sent_fs();

	shared.reconnected();
	assert_eq!(sent_fs(), [open.clone(), resolve]);
	let resolved = fs::Event::Resolved { dir: PathBuf::from("/h/src"), root: PathBuf::from("/h") };
	shared.apply(Reply::Fs { id: tree.id, event: resolved });
	shared.reconnected();
	assert_eq!(sent_fs(), [open], "the answered resolution stays answered");
}

/// A daemon keeps what a window offered per connection: a reconnected
/// link says the window's offers again (a remote viewer's live audio
/// among them, else the host's programs hear no audio endpoint), each
/// once, and nothing it never offered.
#[test]
fn a_reconnect_offers_the_daemon_again_what_the_window_offered() {
	let sent = Arc::new(Mutex::new(Vec::new()));
	let shared = Arc::new(Shared::new(Recorder(Arc::clone(&sent))));
	let client = Client::from_shared(Arc::clone(&shared));
	let offered = |sent: &Mutex<Vec<Request>>| -> Vec<Request> {
		drain(sent)
			.into_iter()
			.filter(|r| {
				matches!(
					r,
					Request::Browsers
						| Request::Controls
						| Request::Relaunches
						| Request::LiveAudio
						| Request::Opens
				)
			})
			.collect()
	};
	client.offer_live_audio();
	client.take_opens();
	client.offer_live_audio();
	assert_eq!(offered(&sent), [Request::LiveAudio, Request::Opens, Request::LiveAudio]);
	shared.reconnected();
	assert_eq!(offered(&sent), [Request::LiveAudio, Request::Opens]);
	shared.reconnected();
	assert_eq!(offered(&sent), [Request::LiveAudio, Request::Opens], "every connection anew");
}

/// A window says once on each connection that its user viewed it, however
/// often it is: a reconnected link's daemon else took it for a mirror
/// nobody looked at. Who the last daemon named is forgotten with it.
#[test]
fn a_viewed_window_says_so_once_on_each_connection() {
	let (client, sent) = recording(wire::VERSION, None);
	drain(&sent);
	client.follow_viewers();
	client.viewed();
	client.viewed();
	assert_eq!(drain(&sent), [Request::FollowViewers, Request::Viewed]);
	let viewers = wire::Viewers { keeping: vec![String::from("can@laptop")], losing: Vec::new() };
	client.hear(Reply::Viewers(viewers.clone()));
	assert_eq!(client.viewers(), viewers);
	client.shared.welcomed(1, wire::VERSION, None);
	assert_eq!(client.viewers(), wire::Viewers::default());
	drain(&sent);
	client.shared.reconnected();
	assert_eq!(drain(&sent), [Request::FollowViewers, Request::Viewed]);
}

/// Takes what a recording client sent since the last call.
fn drain(sent: &Mutex<Vec<Request>>) -> Vec<Request> {
	std::mem::take(&mut *sent.lock())
}

/// Nothing sent.
const fn none() -> Vec<Request> {
	Vec::new()
}

const fn sync(pane: u64, epoch: u64, have: Option<u64>) -> Request {
	Request::Sync { pane, epoch, have }
}

const fn synced(pane: u64, seq: u64, lines: u64) -> Reply {
	Reply::Synced { pane, seq, lines, replayed: false, gone: false, generation: 0, child_pid: None }
}

const fn page(pane: u64, before: u64, request: u64) -> Request {
	Request::HistoryPage { pane, before, max: pull::PAGE, generation: 0, request }
}

/// A page from a daemon that names no request.
const fn history(pane: u64, top: u64, more: bool) -> Reply {
	answer(pane, top, more, 0)
}

/// The page answering `request`.
const fn answer(pane: u64, top: u64, more: bool, request: u64) -> Reply {
	Reply::History { pane, cols: 80, bytes: Bytes::new(), top, more, generation: 0, request }
}

/// The window's screens come in its order, two in flight: nothing
/// before it said its order, then each `Synced` lets the next one go.
#[test]
fn panes_sync_in_the_windows_order_two_at_a_time() {
	let (client, sent) = recording(wire::PULL_LEVEL, None);
	client
		.shared
		.apply(Reply::Panes { epoch: 7, panes: vec![1, 2, 3, 4] });
	assert_eq!(drain(&sent), none(), "the screens wait for the window's order");
	client.prioritize(&[3, 1], 1);
	assert_eq!(drain(&sent), [
		Request::Shown { panes: vec![3] },
		sync(3, 7, None),
		sync(1, 7, None),
	]);
	client.prioritize(&[3, 1], 1);
	assert_eq!(drain(&sent), none(), "the same order again asks nothing");
	assert!(!client.in_sync(3));
	client.shared.apply(synced(3, 0, 0));
	assert!(client.in_sync(3));
	assert_eq!(drain(&sent), none(), "unplaced panes have no consumer");
	// The window adopts two more panes, with pane 4 on screen.
	client.prioritize(&[4, 3, 1, 2], 1);
	assert_eq!(drain(&sent), [Request::Shown { panes: vec![4] }, sync(4, 7, None)]);
	client.shared.apply(synced(1, 0, 0));
	assert_eq!(drain(&sent), [sync(2, 7, None)]);
	client.shared.apply(Reply::Synced {
		pane:       2,
		seq:        0,
		lines:      0,
		replayed:   false,
		gone:       true,
		generation: 0,
		child_pid:  None,
	});
	client.shared.apply(synced(4, 0, 0));
	assert_eq!(drain(&sent), none());
	assert!(!client.in_sync(2), "a pane the daemon no longer has is dropped");
}

/// `Shown` goes when the panes on screen change, again after each
/// welcome, and never to a daemon that pushes its screens, which gets
/// no `Sync` either.
#[test]
fn shown_goes_on_change_and_only_to_daemons_that_pull() {
	let (client, sent) = recording(wire::PULL_LEVEL, None);
	client.prioritize(&[1, 2, 3], 2);
	assert_eq!(drain(&sent), [Request::Shown { panes: vec![1, 2] }]);
	client.prioritize(&[1, 2, 4, 3], 2);
	assert_eq!(drain(&sent), none(), "only the order of panes out of sight changed");
	client.prioritize(&[2, 1, 4, 3], 2);
	assert_eq!(drain(&sent), [Request::Shown { panes: vec![2, 1] }], "focus moved");
	client.shared.end_pending("the connection dropped");
	client.shared.welcomed(2, wire::PULL_LEVEL, None);
	assert_eq!(drain(&sent), [Request::Shown { panes: vec![2, 1] }]);

	let (client, sent) = recording(wire::PULL_LEVEL - 1, None);
	client.prioritize(&[1, 2], 1);
	client
		.shared
		.apply(Reply::Panes { epoch: 7, panes: vec![1, 2] });
	client.want_history(1);
	assert_eq!(drain(&sent), none());
	// Its screens make its panes current.
	assert!(!client.in_sync(1));
	client.shared.apply(Reply::Snapshot {
		pane:       1,
		cols:       20,
		rows:       4,
		exited:     None,
		keep_open:  false,
		screen:     Bytes::new(),
		instance:   0,
		restart_id: 0,
	});
	assert!(client.in_sync(1));
	// A reconnect to a daemon that pulls asks it.
	client.shared.end_pending("the connection dropped");
	assert!(!client.in_sync(1));
	client.shared.welcomed(2, wire::PULL_LEVEL, None);
	assert_eq!(drain(&sent), [Request::Shown { panes: vec![1] }]);
}

#[cfg(native)]
#[test]
fn restoring_a_window_snapshot_keeps_its_own_output_prompt_and_exit() {
	use stencil_term::PromptStyle;

	let (client, sent) = recording(wire::OUTPUT_CREDIT_LEVEL, None);
	let bus = CapabilityBus::default();
	client.set_bus(bus.clone());
	let session = bus.listen(&[Capability::Session]);
	bus.set_wake(stencil_thread::Wake::new(|| {}));

	let snapshot = |title: &[u8]| {
		let mut screen = Screen::new(20, 4);
		screen.feed(title);
		Reply::Snapshot {
			pane:       1,
			cols:       20,
			rows:       4,
			exited:     None,
			keep_open:  true,
			screen:     Bytes::from(screen.save()),
			instance:   0,
			restart_id: 0,
		}
	};
	client.shared.apply(snapshot(b"\x1b]2;old\x07"));
	session.try_recv().unwrap();
	assert!(client.take_terminal(1, Config::default()).is_none());
	assert!(client.screen_due(1), "a restore in flight must not trigger another spawn");
	// Replace the screen before the window takes it. The first job may
	// have finished already or may still be running.
	client.shared.apply(snapshot(b"\x1b]2;new\x07"));
	assert!(client.take_terminal(1, Config::default()).is_none());
	let prompt = PromptConfig { style: PromptStyle::Lean, ..PromptConfig::default() };
	client
		.shared
		.apply(Reply::PromptConfig { pane: 1, config: prompt.clone() });
	assert!(client.take_prompt(1).is_none(), "not for the old mirror");
	client.shared.apply(Reply::Output {
		pane:   1,
		seq:    1,
		bytes:  Bytes::from_static(b"\x1b]2;last\x07"),
		credit: 23,
	});
	client.shared.apply(Reply::Exited { pane: 1, status: 7 });

	let mut term = loop {
		session
			.recv_timeout(Duration::from_secs(2))
			.expect("restore wakes the session");
		if let Some(term) = client.take_terminal(1, Config::default()) {
			break term;
		}
	};
	assert_eq!(term.title(), "new");
	assert_eq!(term.screen().prompt_config(), &prompt);
	assert_eq!(term.exit_status(), None, "the final output precedes exit");
	assert!(drain(&sent).is_empty());
	assert!(term.pump());
	assert_eq!(term.title(), "last");
	assert_eq!(term.exit_status(), Some(7));
	assert_eq!(drain(&sent), [Request::PaneCredit { pane: 1, bytes: 23 }]);
	assert!(!client.screen_waits(1));
}

#[test]
fn discarding_a_mirror_returns_its_credit_and_fences_the_old_parser() {
	let (client, sent) = recording(wire::OUTPUT_CREDIT_LEVEL, None);
	let snapshot = || Reply::Snapshot {
		pane:       1,
		cols:       20,
		rows:       4,
		exited:     None,
		keep_open:  true,
		screen:     Bytes::new(),
		instance:   0,
		restart_id: 0,
	};
	client.shared.apply(snapshot());
	let mut old = client.take_terminal(1, Config::default()).unwrap();
	let output = |credit| Reply::Output { pane: 1, seq: 1, bytes: Bytes::from_static(b"x"), credit };
	client.shared.apply(output(512));
	client
		.shared
		.apply(Reply::PaneReceipt { pane: 1, bytes: 200 });
	client.forget(1);
	assert_eq!(drain(&sent), [Request::PaneCredit { pane: 1, bytes: 712 }]);

	client.shared.apply(snapshot());
	let mut new = client.take_terminal(1, Config::default()).unwrap();
	client.shared.apply(output(1000));
	old.pump();
	assert!(drain(&sent).is_empty(), "a retired parser cannot pay for the new pane");
	new.pump();
	assert_eq!(drain(&sent), [Request::PaneCredit { pane: 1, bytes: 1000 }]);
}

/// After a reconnect every pane is synced again, resuming from the last
/// output its mirror applied only within the same daemon run; a pane
/// the window started itself resumes from its start. The replay flows
/// into the mirror's inbox without a resync.
#[test]
fn a_reconnect_resumes_mirrors_within_the_same_daemon_run() {
	let (client, sent) = recording(wire::PULL_LEVEL, None);
	client.prioritize(&[], 0);
	client
		.shared
		.apply(Reply::Panes { epoch: 7, panes: vec![1, 2] });
	assert_eq!(drain(&sent), [sync(1, 7, None), sync(2, 7, None)]);
	client.shared.apply(Reply::Snapshot {
		pane:       1,
		cols:       20,
		rows:       4,
		exited:     None,
		keep_open:  false,
		screen:     Bytes::new(),
		instance:   0,
		restart_id: 0,
	});
	client.shared.apply(synced(1, 4, 0));
	let output = |seq| Reply::Output { pane: 1, bytes: Bytes::from_static(b"x"), seq, credit: 0 };
	client.shared.apply(output(5));
	client.shared.apply(output(6));
	client.shared.panes.lock().pull.spawned(3);
	assert!(client.in_sync(3), "a pane the window started is current at once");
	let _term = client
		.take_terminal(1, Config::default())
		.expect("pane 1's screen");
	drain(&sent);
	let _ = client.updates();

	client.shared.end_pending("the connection dropped");
	assert!(!client.in_sync(1) && !client.in_sync(3));
	client.prioritize(&[2, 1], 1);
	assert_eq!(drain(&sent), none(), "nothing goes before the next welcome");
	client.shared.welcomed(2, wire::PULL_LEVEL, None);
	client
		.shared
		.apply(Reply::Panes { epoch: 7, panes: vec![1, 2, 3] });
	assert_eq!(drain(&sent), [
		Request::Shown { panes: vec![2] },
		sync(2, 7, None),
		sync(1, 7, Some(6)),
	]);
	// The output pane 1 missed, then its `Synced`.
	client.shared.apply(output(7));
	client.shared.apply(Reply::Synced {
		pane:       1,
		seq:        7,
		lines:      0,
		replayed:   true,
		gone:       false,
		generation: 0,
		child_pid:  None,
	});
	assert!(client.in_sync(1));
	assert_eq!(drain(&sent), [sync(3, 7, Some(0))]);
	assert!(
		!client
			.updates()
			.iter()
			.any(|u| matches!(u, Update::Resync { .. })),
		"the replay fed the mirror the window shows"
	);

	// Another daemon run: nothing to resume from.
	client.shared.end_pending("the connection dropped");
	client.shared.welcomed(3, wire::PULL_LEVEL, None);
	drain(&sent);
	client
		.shared
		.apply(Reply::Panes { epoch: 8, panes: vec![1, 2, 3] });
	assert_eq!(drain(&sent), [sync(2, 8, None), sync(1, 8, None)]);
	// Its fresh screen of a pane the window shows replaces the mirror.
	client.shared.apply(Reply::Snapshot {
		pane:       1,
		cols:       20,
		rows:       4,
		exited:     None,
		keep_open:  false,
		screen:     Bytes::new(),
		instance:   0,
		restart_id: 0,
	});
	assert!(
		client
			.updates()
			.iter()
			.any(|u| matches!(u, Update::Resync { pane: 1 }))
	);
}

/// A client whose panes 1 to `count` are in sync at 20 columns by 8 rows,
/// each showing `bottom` on its last row of the alternate screen, with
/// their terminals.
fn full_screen_panes(count: u64) -> (Client, Arc<Mutex<Vec<Request>>>, Vec<Terminal>) {
	let (client, sent) = recording(wire::PULL_LEVEL, None);
	let ids: Vec<u64> = (1..=count).collect();
	client.prioritize(&ids, ids.len());
	client
		.shared
		.apply(Reply::Panes { epoch: 7, panes: ids.clone() });
	let terms = ids
		.iter()
		.map(|&pane| {
			client.shared.apply(full_screen(pane));
			client.shared.apply(synced(pane, 4, 0));
			client
				.take_terminal(pane, Config::default())
				.expect("the pane's screen")
		})
		.collect();
	drain(&sent);
	let _ = client.updates();
	(client, sent, terms)
}

/// The daemon's screen of `pane` as [`full_screen_panes`] shows it.
fn full_screen(pane: u64) -> Reply {
	let mut screen = Screen::with_config(20, 8, Config::default());
	screen.feed(b"\x1b[?1049h\x1b[8;1Hbottom");
	Reply::Snapshot {
		pane,
		cols: 20,
		rows: 8,
		exited: None,
		keep_open: false,
		screen: Bytes::from(screen.save()),
		instance: 0,
		restart_id: 0,
	}
}

/// Whether `term` shows [`full_screen`]'s last row.
fn shows_bottom(term: &Terminal) -> bool {
	let row: String = term
		.screen()
		.shown()
		.runs(7)
		.into_iter()
		.map(|run| run.text)
		.collect();
	row.starts_with("bottom")
}

/// The syncs among `requests`.
fn syncs(requests: Vec<Request>) -> Vec<Request> {
	requests
		.into_iter()
		.filter(|r| matches!(r, Request::Sync { .. }))
		.collect()
}

/// A window without focus keeps its sizes to itself: one that shrank and
/// grew back cut rows off its mirror that the program, told of no size,
/// never paints again. The daemon's screen brings them back, as the
/// mirror is its size again and, were that lost, on focus.
#[test]
fn a_mirror_resized_there_and_back_without_focus_takes_the_daemons_screen() {
	let (client, sent, mut terms) = full_screen_panes(1);
	client.focus(false);
	terms[0].resize(20, 3);
	assert_eq!(drain(&sent), none(), "the size waits for focus");
	terms[0].resize(20, 8);
	assert!(!shows_bottom(&terms[0]));
	assert_eq!(drain(&sent), [sync(1, 7, None)], "a fresh screen, not the output missed");
	client.focus(true);
	assert_eq!(syncs(drain(&sent)), none(), "one is on its way");

	client.shared.apply(full_screen(1));
	client.shared.apply(synced(1, 4, 0));
	assert!(
		client
			.updates()
			.iter()
			.any(|u| matches!(u, Update::Resync { pane: 1 }))
	);
	let term = client
		.take_terminal(1, Config::default())
		.expect("the daemon's screen");
	assert!(shows_bottom(&term));
	client.focus(false);
	client.focus(true);
	assert_eq!(syncs(drain(&sent)), none(), "the fresh mirror lost nothing");
}

/// The main screen rewraps instead of cutting rows: a shell's mirror, with
/// the reader's place in its scrollback, stays.
#[test]
fn a_main_screen_resized_there_and_back_without_focus_keeps_its_mirror() {
	let (client, sent, mut terms) = full_screen_panes(1);
	client.shared.apply(Reply::Output {
		pane:   1,
		bytes:  Bytes::from_static(b"\x1b[?1049l"),
		seq:    5,
		credit: 0,
	});
	terms[0].pump();
	assert!(!terms[0].screen().alt_screen());
	client.focus(false);
	terms[0].resize(20, 3);
	terms[0].resize(20, 8);
	client.focus(true);
	assert_eq!(syncs(drain(&sent)), none());
}

/// A size the daemon did not have reaches the program, which repaints:
/// its output is enough.
#[test]
fn a_mirror_focused_at_another_size_waits_for_the_programs_repaint() {
	let (client, sent, mut terms) = full_screen_panes(1);
	client.focus(false);
	terms[0].resize(20, 3);
	client.focus(true);
	terms[0].resize(20, 8);
	let resize = |rows| Request::Resize { pane: 1, cols: 20, rows, width: 0, height: 0 };
	let sizes: Vec<_> = drain(&sent)
		.into_iter()
		.map(|r| match r {
			Request::Resize { pane, cols, rows, .. } => {
				Request::Resize { pane, cols, rows, width: 0, height: 0 }
			},
			other => other,
		})
		.collect();
	assert_eq!(sizes, [Request::Focus, resize(3), resize(8)]);
}

/// Two syncs go at a time. Output that reaches a strayed mirror waiting
/// its turn does not make it one to resume.
#[test]
fn a_strayed_mirror_waiting_its_turn_still_takes_a_fresh_screen() {
	let (client, sent, mut terms) = full_screen_panes(3);
	client.focus(false);
	for rows in [3, 8] {
		for term in &mut terms {
			term.resize(20, rows);
		}
	}
	assert_eq!(drain(&sent), [sync(1, 7, None), sync(2, 7, None)]);
	client.shared.apply(Reply::Output {
		pane:   3,
		bytes:  Bytes::from_static(b"x"),
		seq:    5,
		credit: 0,
	});
	client.shared.apply(full_screen(1));
	client.shared.apply(synced(1, 4, 0));
	assert_eq!(drain(&sent), [sync(3, 7, None)]);
}

/// On a metered link a reconnect within the same daemon run still
/// resumes the mirror, and the credit for its replay is returned on the
/// new connection, so the daemon's in-flight count for the pane falls
/// back instead of pausing it for good.
#[test]
fn a_metered_reconnect_resumes_mirrors_and_returns_the_replays_credit() {
	let level = wire::CREDIT_LEVEL.max(wire::PULL_LEVEL);
	let (client, sent) = recording(level, None);
	client.prioritize(&[1], 1);
	client
		.shared
		.apply(Reply::Panes { epoch: 7, panes: vec![1] });
	client.shared.apply(Reply::Snapshot {
		pane:       1,
		cols:       20,
		rows:       4,
		exited:     None,
		keep_open:  false,
		screen:     Bytes::new(),
		instance:   0,
		restart_id: 0,
	});
	client.shared.apply(synced(1, 4, 0));
	let mut term = client
		.take_terminal(1, Config::default())
		.expect("pane 1's screen");
	let output =
		|seq, credit| Reply::Output { pane: 1, bytes: Bytes::from_static(b"x"), seq, credit };
	client.shared.apply(output(5, 300));
	client.shared.apply(output(6, 300));
	term.pump();
	assert!(
		drain(&sent).contains(&Request::PaneCredit { pane: 1, bytes: 600 }),
		"live output is paid for"
	);
	let _ = client.updates();

	client.shared.end_pending("the connection dropped");
	client.shared.welcomed(2, level, None);
	client
		.shared
		.apply(Reply::Panes { epoch: 7, panes: vec![1] });
	assert!(
		drain(&sent).contains(&sync(1, 7, Some(6))),
		"the mirror resumes rather than taking a fresh screen"
	);
	// The replay comes uncharged, then one receipt for its total.
	client.shared.apply(output(7, 0));
	client.shared.apply(output(8, 0));
	client
		.shared
		.apply(Reply::PaneReceipt { pane: 1, bytes: 500 });
	client.shared.apply(Reply::Synced {
		pane:       1,
		seq:        8,
		lines:      0,
		replayed:   true,
		gone:       false,
		generation: 0,
		child_pid:  None,
	});
	assert!(client.in_sync(1));
	term.pump();
	assert!(
		drain(&sent).contains(&Request::PaneCredit { pane: 1, bytes: 500 }),
		"the replay's credit goes back on the new connection"
	);
	assert!(
		!client
			.updates()
			.iter()
			.any(|u| matches!(u, Update::Resync { pane: 1 })),
		"the replay fed the mirror the window shows"
	);
}

/// Scrollback comes a page at a time: a shown pane's first page right
/// after its screen, the others' once every screen came, older pages
/// only as the view scrolls up, until none remain.
#[test]
fn scrollback_pages_come_as_the_window_needs_them() {
	let (client, sent) = recording(wire::PULL_LEVEL, None);
	client.prioritize(&[1, 2, 3], 1);
	client
		.shared
		.apply(Reply::Panes { epoch: 7, panes: vec![1, 2, 3] });
	assert_eq!(drain(&sent), [
		Request::Shown { panes: vec![1] },
		sync(1, 7, None),
		sync(2, 7, None),
	]);
	client.shared.apply(synced(2, 0, 500));
	assert_eq!(drain(&sent), [sync(3, 7, None)], "pane 2 is out of sight: its page waits");
	client.shared.apply(synced(1, 0, 1000));
	assert_eq!(drain(&sent), [page(1, 1000, 1)], "the shown pane's first page at once");
	client.shared.apply(synced(3, 0, 0));
	assert_eq!(drain(&sent), none(), "one page at a time");
	client.shared.apply(history(1, 900, true));
	assert!(
		client
			.updates()
			.iter()
			.any(|u| matches!(u, Update::History { pane: 1, .. }))
	);
	assert_eq!(drain(&sent), [page(2, 500, 2)], "every screen came: the others' first pages");
	client.shared.apply(history(2, 0, false));
	assert_eq!(drain(&sent), none(), "pane 3 has no scrollback, pane 1's older pages wait");
	client.want_history(1);
	client.want_history(1);
	assert_eq!(drain(&sent), [page(1, 900, 3)], "from where the last page started");
	client.shared.apply(history(1, 800, false));
	client.want_history(1);
	client.want_history(2);
	assert_eq!(drain(&sent), none(), "nothing older remains");
}

/// Scrollback travels on its own stream to a remote window, so a page can
/// come after a screen the daemon sent later: a restarted pane's, or the
/// same program's again. It must neither reach that screen nor pass for
/// the page asked of it.
#[test]
fn a_page_asked_before_the_latest_screen_is_dropped() {
	let (client, sent) = recording(wire::VERSION, None);
	client.prioritize(&[1], 1);
	client
		.shared
		.apply(Reply::Panes { epoch: 7, panes: vec![1] });
	let screen = |instance| Reply::Snapshot {
		pane: 1,
		cols: 80,
		rows: 24,
		exited: None,
		keep_open: false,
		screen: Bytes::new(),
		instance,
		restart_id: 0,
	};
	let pages = || -> Vec<u64> {
		client
			.updates()
			.into_iter()
			.filter_map(|u| match u {
				Update::History { pane: 1, instance, .. } => Some(instance),
				_ => None,
			})
			.collect()
	};
	client.shared.apply(screen(1));
	client.shared.apply(synced(1, 0, 1000));
	assert_eq!(drain(&sent).last(), Some(&page(1, 1000, 1)));
	// Pane 1 restarts (instance 2), then its screen comes once more.
	for (late, instance) in [(1, 2), (2, 2)] {
		client.shared.apply(screen(instance));
		client.shared.apply(answer(1, 900, true, late));
		assert_eq!(pages(), [0; 0], "before the screen's `Synced`");
		client.shared.apply(synced(1, 0, 500));
		assert_eq!(drain(&sent), [page(1, 500, late + 1)]);
		client.shared.apply(answer(1, 900, true, late));
		assert_eq!(pages(), [0; 0], "while the screen's own page is in flight");
	}
	client.shared.apply(answer(1, 400, true, 3));
	assert_eq!(pages(), [2], "the screen's own page");
	client.want_history(1);
	assert_eq!(drain(&sent), [page(1, 400, 4)], "paging goes on from it");
}

#[test]
fn a_reconnected_daemon_hears_each_checkout_word_again_and_an_old_one_none() {
	let checkouts = |sent: &Mutex<Vec<Request>>| -> Vec<Request> {
		drain(sent)
			.into_iter()
			.filter(|request| matches!(request, Request::Checkout { .. }))
			.collect()
	};
	let said = |shown| Request::Checkout { pane: 7, shown };
	let (client, sent) = recording(wire::CHECKOUT_LEVEL, None);
	let mut link = PaneLink { pane: 7, shared: Arc::clone(&client.shared) };
	assert!(link.tell_checkout(true));
	assert!(link.tell_checkout(true));
	assert_eq!(checkouts(&sent), [said(true)], "once per change");
	assert!(link.tell_checkout(false));
	client.shared.welcomed(2, wire::CHECKOUT_LEVEL, None);
	assert_eq!(checkouts(&sent), [said(false), said(false)], "again after a reconnect");

	// An old daemon hears none: the window tells the program itself, until
	// the link reaches an upgraded daemon.
	let (old, sent) = recording(wire::CHECKOUT_LEVEL - 1, None);
	let mut link = PaneLink { pane: 7, shared: Arc::clone(&old.shared) };
	assert!(!link.tell_checkout(true));
	assert_eq!(checkouts(&sent), none());
	old.shared.welcomed(2, wire::CHECKOUT_LEVEL, None);
	assert_eq!(checkouts(&sent), [said(true)]);
}

#[test]
fn a_daemon_before_pushes_is_asked_nothing_and_a_reconnected_link_says_again_it_is_away() {
	let grant = PushGrant {
		gateway:  String::from("https://push.stencil.so"),
		grant:    String::from("EBESExQVFhcYGRobHB0eHw"),
		secret:   String::from("ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8"),
		key:      [7; 32],
		device:   String::from("phone"),
		needs:    true,
		turns:    false,
		activity: true,
	};
	let (old, sent) = recording(wire::PUSH_LEVEL - 1, None);
	drain(&sent);
	assert!(!old.pushes());
	assert!(old.push_grant(grant).is_err(), "at once: nothing would answer");
	old.push_revoke("EBESExQVFhcYGRobHB0eHw");
	old.presence(false);
	old.shared.reconnected();
	assert_eq!(drain(&sent), none());

	let (client, sent) = recording(wire::PUSH_LEVEL, None);
	drain(&sent);
	assert!(client.pushes());
	client.push_revoke("EBESExQVFhcYGRobHB0eHw");
	client.shared.reconnected();
	client.presence(false);
	client.shared.reconnected();
	client.presence(true);
	client.shared.reconnected();
	assert_eq!(drain(&sent), [
		Request::PushRevoke { grant: String::from("EBESExQVFhcYGRobHB0eHw") },
		Request::Presence { active: false },
		Request::Presence { active: false },
		Request::Presence { active: true },
	]);
}

#[test]
fn history_updates_carry_the_latest_screen_instance() {
	let (client, _sent) = recording(wire::VERSION, None);
	client.shared.apply(Reply::Snapshot {
		pane:       7,
		cols:       80,
		rows:       24,
		exited:     None,
		keep_open:  false,
		screen:     Bytes::new(),
		instance:   3,
		restart_id: 0,
	});
	client.shared.apply(history(7, 0, false));
	assert!(
		client
			.updates()
			.iter()
			.any(|update| matches!(update, Update::History { pane: 7, instance: 3, .. }))
	);

	// A late cold history page arriving after `Reply::Waking` must keep the
	// hibernated screen's instance rather than being attributed to the
	// incoming live wake instance.
	client.shared.apply(Reply::Hibernated {
		pane:             7,
		snapshot:         1,
		title:            String::new(),
		cwd:              String::new(),
		cols:             80,
		rows:             24,
		omp_session_file: None,
		keep_awake:       false,
		header:           Bytes::new(),
		tail_screen:      Bytes::new(),
		tail_chunks:      0,
		loaded_chunks:    Vec::new(),
		wake_error:       None,
		instance:         4,
		history_lines:    10,
	});
	client.shared.apply(Reply::Waking { pane: 7, instance: 5 });
	client.shared.apply(history(7, 0, false));
	assert!(
		client
			.updates()
			.iter()
			.any(|update| matches!(update, Update::History { pane: 7, instance: 4, .. }))
	);

	// Once the woken live snapshot arrives, subsequent history pages carry
	// the live instance.
	client.shared.apply(Reply::Snapshot {
		pane:       7,
		cols:       80,
		rows:       24,
		exited:     None,
		keep_open:  false,
		screen:     Bytes::new(),
		instance:   5,
		restart_id: 0,
	});
	client.shared.apply(history(7, 0, false));
	assert!(
		client
			.updates()
			.iter()
			.any(|update| matches!(update, Update::History { pane: 7, instance: 5, .. }))
	);
}
