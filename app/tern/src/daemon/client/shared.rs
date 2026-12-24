//! What a connection shares between its [`Client`], the reader feeding it
//! replies and every session on it ([`Shared`]): lock-free facts about the
//! connection ([`ConnMeta`]), what it keeps per pane ([`Panes`]), the
//! session's queues and settings ([`SessionState`]) and the sessions of
//! each subsystem ([`Subsystems`]), each domain behind one lock.

use stencil_hash::HashMap;
use stencil_thread::PriorityMutex;
use web_time::Instant;

use super::*;

/// A pane's screen that arrived before the session built its terminal.
pub(super) struct Pending {
	/// [`Screen::save`] bytes.
	pub(super) screen:     Bytes,
	/// The screen's size.
	pub(super) size:       (u16, u16),
	/// Where its output queues meanwhile.
	pub(super) inbox:      Inbox,
	/// Monotonic per-pane lifecycle instance.
	pub(super) instance:   u64,
	/// Correlation id for an atomic [`Request::RestartPane`].
	pub(super) restart_id: u64,
	/// Owned by this snapshot, not by the pane id. A newer snapshot or a
	/// forgotten pane disconnects the old decoder, including on id reuse.
	#[cfg(native)]
	pub(super) restoring:  Option<Receiver<Box<Screen>>>,
}

/// A headless consumer drains every queue; a window subscribes by service.
#[derive(Clone)]
pub(super) enum Delivery {
	Headless(stencil_thread::Wake),
	Window(CapabilityBus),
}

/// Parsed pane bytes accumulated before sending a [`Request::PaneCredit`]
/// batch back to the daemon (256 KiB gives ~16 round trips per 4 MiB credit
/// window without per-frame chatter).
const CREDIT_RETURN_STEP: u64 = 256 << 10;

/// Sessions of one kind on a connection, by the id the wire carries (from 1).
pub(super) struct Registry<T> {
	/// The id the next session gets (ids are never reused on a connection).
	next: u64,
	/// The sessions by id.
	map:  HashMap<u64, T>,
}

impl<T> Default for Registry<T> {
	fn default() -> Self {
		Self { next: 1, map: HashMap::default() }
	}
}

impl<T> Registry<T> {
	/// Allocates an id without inserting anything under it.
	pub(super) const fn next_id(&mut self) -> u64 {
		let id = self.next;
		self.next += 1;
		id
	}

	/// Keeps `value` under a fresh id, which it returns.
	pub(super) fn insert(&mut self, value: T) -> u64 {
		let id = self.next_id();
		self.map.insert(id, value);
		id
	}

	/// The session of id `id`.
	pub(super) fn get(&self, id: u64) -> Option<&T> {
		self.map.get(&id)
	}

	/// Forgets the session of id `id`, returning it.
	pub(super) fn remove(&mut self, id: u64) -> Option<T> {
		self.map.remove(&id)
	}

	/// Takes every session out, with its id.
	pub(super) fn drain(&mut self) -> impl Iterator<Item = (u64, T)> + '_ {
		self.map.drain()
	}

	/// Forgets every session.
	pub(super) fn clear(&mut self) {
		self.map.clear();
	}

	/// Every session with its id, cloned out so the lock can go before they
	/// act.
	#[cfg(native)]
	fn cloned(&self) -> Vec<(u64, T)>
	where
		T: Clone,
	{
		self
			.map
			.iter()
			.map(|(&id, value)| (id, value.clone()))
			.collect()
	}
}

/// Every session registry of a connection.
pub(super) struct Subsystems {
	/// Listings in flight.
	pub(super) listings:    Registry<Arc<Mutex<Listed>>>,
	/// Where the answers to questions in flight go, by request id (also
	/// the ids of requests whose answers come among the updates).
	pub(super) answers:     Registry<Sender<Reply>>,
	/// Scripts waiting for a sleep command's answer, keyed by pane.
	pub(super) sleep:       HashMap<u64, Sender<Option<String>>>,
	/// Files tree sessions.
	pub(super) trees:       Registry<Arc<Tree>>,
	/// Screen sharing sessions.
	pub(super) screens:     Registry<Arc<Shown>>,
	/// Process sessions.
	pub(super) procs:       Registry<Arc<Sampled>>,
	/// Profile sessions.
	pub(super) profiles:    Registry<Arc<Followed>>,
	/// omp sessions.
	pub(super) omps:        Registry<Arc<OmpInbox>>,
	/// Notebook sessions.
	pub(super) notebooks:   Registry<Arc<NotebookTrack>>,
	/// SQLite sessions.
	pub(super) sqlites:     Registry<Arc<SqliteTrack>>,
	/// The window's git sessions with this daemon (a line a
	/// [`GitLink::reattach`] moved here from an earlier connection).
	pub(super) git:         Arc<GitLine>,
	/// The link is down: SQLite ops fail at once until
	/// [`Shared::reconnected`].
	pub(super) sqlite_down: bool,
}

impl Default for Subsystems {
	fn default() -> Self {
		Self {
			listings:    Registry::default(),
			answers:     Registry::default(),
			sleep:       HashMap::default(),
			trees:       Registry::default(),
			screens:     Registry::default(),
			procs:       Registry::default(),
			profiles:    Registry::default(),
			omps:        Registry::default(),
			notebooks:   Registry::default(),
			sqlites:     Registry::default(),
			git:         Arc::new(GitLine::new()),
			sqlite_down: false,
		}
	}
}

/// What any thread reads of the connection without taking a lock.
pub(super) struct ConnMeta {
	/// The connection's id at the daemon, from the last welcome.
	pub(super) conn:     AtomicU64,
	/// The daemon's protocol level as its last welcome said.
	pub(super) level:    AtomicU32,
	/// The window has focus (its sizes apply).
	pub(super) focused:  AtomicBool,
	/// The daemon said [`Reply::Quit`], or a local connection to it ended
	/// ([`Client::quit_requested`]).
	pub(super) quit:     AtomicBool,
	/// The link said [`LinkState::Stalled`] last: its next
	/// [`LinkState::Connected`] is the same connection answering again, not
	/// one the file link must resume on.
	pub(super) stalled:  AtomicBool,
	/// This phone's app left the front ([`Client::presence`]): said again
	/// to each connection a reconnected link reaches, which would take it
	/// for active.
	#[cfg(native)]
	pub(super) away:     AtomicBool,
	/// What the window offered the daemon ([`Offer`] bits): said again to
	/// each connection a reconnected link reaches, which keeps none of it.
	pub(super) offers:   AtomicU8,
	/// [`Panes::pull`]'s generation, stored under the panes lock whenever it
	/// can change, so pane credit and the link's queue check it without
	/// that lock.
	pub(super) pull_gen: AtomicU64,
}

/// What a window offers to do for the daemon after its hello, or tells it
/// of itself, which the daemon keeps for that connection only
/// ([`Shared::offer`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Offer {
	/// Runs browser ops ([`Request::Browsers`]).
	Browsers   = 1,
	/// Runs relayed control lines ([`Request::Controls`]).
	Controls   = 1 << 1,
	/// Starts Tern again when a restart asks ([`Request::Relaunches`]).
	Relaunches = 1 << 2,
	/// Hosts the live audio of the panes it shows ([`Request::LiveAudio`]).
	LiveAudio  = 1 << 3,
	/// Takes relayed opens ([`Request::Opens`]).
	Opens      = 1 << 4,
	/// Hears who else views its sessions ([`Request::FollowViewers`]).
	Viewers    = 1 << 5,
	/// Its user viewed it ([`Request::Viewed`]).
	Viewed     = 1 << 6,
}

impl Offer {
	/// Every offer, in the order a reconnected link says them again.
	#[cfg(native)]
	const ALL: [Self; 7] = [
		Self::Browsers,
		Self::Controls,
		Self::Relaunches,
		Self::LiveAudio,
		Self::Opens,
		Self::Viewers,
		Self::Viewed,
	];

	/// The request that makes it.
	const fn request(self) -> Request {
		match self {
			Self::Browsers => Request::Browsers,
			Self::Controls => Request::Controls,
			Self::Relaunches => Request::Relaunches,
			Self::LiveAudio => Request::LiveAudio,
			Self::Opens => Request::Opens,
			Self::Viewers => Request::FollowViewers,
			Self::Viewed => Request::Viewed,
		}
	}

	/// The offers set in `bits` ([`ConnMeta::offers`]), in [`Offer::ALL`]'s
	/// order.
	#[cfg(native)]
	fn of(bits: u8) -> impl Iterator<Item = Self> {
		Self::ALL
			.into_iter()
			.filter(move |&offer| bits & offer as u8 != 0)
	}
}

/// What the connection keeps of one pane.
#[derive(Default)]
pub(super) struct PaneState {
	/// Where its output queues.
	pub(super) inbox:           Option<Inbox>,
	/// Where [`Reply::Blob`]s queue while the pane is hibernated.
	pub(super) cold_inbox:      Option<Inbox>,
	/// Highest lifecycle instance accepted for this pane.
	pub(super) last_instance:   u64,
	/// Lifecycle instance of the latest screen (`Reply::Snapshot` or
	/// `Reply::Hibernated`), used to tag incoming [`Reply::History`] pages so a
	/// late cold page arriving after [`Reply::Waking`] is not attributed to the
	/// incoming live instance.
	pub(super) screen_instance: u64,
	/// In-flight atomic [`Request::RestartPane`] id, if any.
	pub(super) pending_restart: Option<u64>,
	/// Receipts received but not yet returned for this particular mirror.
	credit:                     Option<MirrorCredit>,
	/// Its screen, waiting for a terminal.
	pub(super) pending:         Option<Pending>,
	/// A restart retired a waiting screen: its successor still replaces
	/// the window's mirror, even if the original program survived.
	pub(super) resync:          bool,
	/// Its program's exit status.
	pub(super) exit:            Option<i32>,
	/// Live PTY child as last confirmed on a local daemon connection.
	pub(super) child_pid:       Option<u32>,
	/// The last size it asked for: cols, rows, pixel width and height.
	pub(super) size:            Option<(u16, u16, u16, u16)>,
	/// The columns and rows the daemon has for it, as far as this window
	/// knows: its last screen's, or the last this window told it.
	pub(super) told:            Option<(u16, u16)>,
	/// Its mirror fitted a full-screen program to a size the daemon was not
	/// told, so cells the daemon still has may be missing from it
	/// ([`PaneState::sized`]).
	pub(super) strayed:         bool,
	/// Whether this window reads its checkout and shows it itself, as it
	/// last said ([`PaneLink::tell_checkout`]).
	pub(super) checkout:        Option<bool>,
	/// What the daemon's prompt engine sent for it since the session last
	/// took it ([`Client::take_prompt`]) or its screen came.
	pub(super) prompt:          Option<PromptNews>,
	/// It stays after its program exits.
	pub(super) kept:            bool,
	/// Its program waits for a password.
	pub(super) password:        bool,
	/// Its recording as the daemon last said, and when that came
	/// ([`Client::recording`]).
	pub(super) record:          Option<(wire::RecordState, Instant)>,
}

impl PaneState {
	/// Notes that the mirror is `cols`×`rows`, which the daemon hears now
	/// when `sent`. True when the mirror strayed and is back at the size the
	/// daemon has: the program hears of no change and repaints nothing, so
	/// only a fresh screen brings back what the mirror lost.
	const fn sized(&mut self, cols: u16, rows: u16, sent: bool) -> bool {
		if let Some((told_cols, told_rows)) = self.told
			&& told_cols == cols
			&& told_rows == rows
		{
			return self.strayed;
		}
		if sent {
			// Told a new size, the program repaints for it.
			self.told = Some((cols, rows));
			self.strayed = false;
		}
		false
	}
}

/// Only the callback of the current inbox may return credit for this pane.
struct MirrorCredit {
	instance:    u64,
	/// The connection whose receipts it owes: a resumed mirror moves to the
	/// connection resuming it ([`Shared::rebase_credit`]).
	generation:  u64,
	outstanding: u64,
	/// Shared with the inbox's callback, which counts parsed credit there.
	ledger:      Arc<Mutex<Ledger>>,
}

/// What a pane inbox's callback counts between a receipt and its return.
#[derive(Default)]
struct Ledger {
	/// Credit pushed into the inbox that its parser has not reported yet.
	unparsed: u64,
	/// Credit of a lost connection the parser took before the mirror was
	/// resumed: reported first, and never returned.
	forfeit:  u64,
	/// Parsed credit batched until [`CREDIT_RETURN_STEP`] or a flush.
	pending:  u64,
}

/// What the connection keeps per pane, and which screens to pull next.
#[derive(Default)]
pub(super) struct Panes {
	/// Each pane's state.
	pub(super) map:        HashMap<u64, PaneState>,
	next_inbox:            u64,
	/// Snapshot decoders currently running for this connection.
	#[cfg(native)]
	pub(super) restoring:  usize,
	/// The split checkpoint awaiting the snapshot that seals it: its pane,
	/// its size so far and its parts.
	pub(super) checkpoint: Option<(u64, usize, Vec<Bytes>)>,
	/// Which pane screens and scrollback pages to pull next
	/// ([`wire::PULL_LEVEL`]).
	pub(super) pull:       pull::Pull,
}

impl Panes {
	/// Detaches a pane's screen, partial checkpoint and sync cursor together.
	pub(super) fn forget(&mut self, pane: u64) {
		self.map.remove(&pane);
		self.checkpoint.take_if(|(of, ..)| *of == pane);
		self.pull.forget(pane);
	}

	/// Pane `pane`'s output queue.
	fn inbox(&self, pane: u64) -> Option<Inbox> {
		self.map.get(&pane).and_then(|state| state.inbox.clone())
	}

	/// Pane `pane`'s blob queue: live inbox if present, else cold inbox.
	fn blob_inbox(&self, pane: u64) -> Option<Inbox> {
		self
			.map
			.get(&pane)
			.and_then(|state| state.inbox.clone().or_else(|| state.cold_inbox.clone()))
	}

	/// Whether pane `pane`'s screen came and waits for a terminal.
	pub(super) fn waits(&self, pane: u64) -> bool {
		self
			.map
			.get(&pane)
			.is_some_and(|state| state.pending.is_some())
	}
}

/// The session's queues, feeds and the settings the window last gave.
#[derive(Default)]
pub(super) struct SessionState {
	/// Updates for the session.
	pub(super) updates:   Vec<Update>,
	/// What panes' programs were typed while the session holds input
	/// ([`Client::hold_input`]): kept here, counted, until the link is back.
	pub(super) held:      Held,
	/// The look the window last told the daemon ([`Client::theme`] and
	/// the rest): the screens this connection hands out take its surfaces
	/// and shown prompt ([`Client::spawn`], [`Client::take_terminal`]).
	pub(super) looks:     Looks,
	/// The daemon's machine as its last welcome said: the most a tab's
	/// resource ceilings can be there.
	pub(super) room:      Option<Room>,
	/// What the remote host's Tern service said it is at the link's last
	/// login ([`Client::service`]); unset over a local socket.
	pub(super) service:   Option<crate::daemon::remote::Service>,
	/// The events subscribed to and where they go.
	pub(super) feed:      Option<(Events, Sender<Event>)>,
	/// Where the panes' attention summaries go while they are followed
	/// ([`Client::attend`]).
	pub(super) attention: Option<Sender<Summary>>,
	/// Who else views the window's sessions, as this connection's daemon
	/// last said ([`Client::viewers`]).
	pub(super) viewers:   wire::Viewers,
	/// Where file hub replies and link news go (`crate::files::client`).
	pub(super) files:     Option<crate::files::client::LinkSink>,
	/// Where canvas hub replies and link news go (`crate::canvas::client`).
	pub(super) canvases:  Option<crate::canvas::client::LinkSink>,
	/// The recordings that ended for the window ([`Client::take_recorded`]).
	pub(super) recorded:  Vec<Recorded>,
	/// The remote host as its new key names it, when connecting moved it
	/// there ([`Client::moved_to`]).
	#[cfg(native)]
	pub(super) moved:     Option<crate::daemon::remote::HostSpec>,
}

/// State shared by the client, its reader and every link.
pub(in crate::daemon) struct Shared {
	/// Where requests go.
	pub(super) transport:        Box<dyn Transport>,
	/// Its number in a `tern record` recording ([`crate::record`]), kept
	/// across reconnects.
	pub(super) recording:        u64,
	/// The daemon's process, as the local socket's peer said at the
	/// handshake (unset over a network link), for
	/// [`Client::moves_to_agent`].
	#[cfg(target_os = "macos")]
	pub(super) daemon_pid:       std::sync::OnceLock<u32>,
	/// Consumer of replies from this connection.
	pub(super) delivery:         Mutex<Delivery>,
	/// What any thread reads without a lock.
	pub(super) meta:             ConnMeta,
	/// What the connection keeps per pane. This lock inherits priority so
	/// the UI thread, which takes it every frame, can lend priority to the
	/// lower-QoS reader and parser threads that share it.
	pub(super) panes:            PriorityMutex<Panes>,
	/// The session's queues, feeds and settings.
	pub(super) session:          Mutex<SessionState>,
	/// Every session registry ([`Shared::subsystems`]).
	subsystems:                  Mutex<Subsystems>,
	/// Its hellos ask to show every window's sessions at once
	/// ([`Client::shows_every`]): a phone's link to its host.
	pub(in crate::daemon) every: bool,
}

impl std::fmt::Debug for Shared {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Shared").finish_non_exhaustive()
	}
}

impl Shared {
	/// State for a connection whose requests go through `transport`.
	pub(in crate::daemon) fn new(transport: impl Transport + 'static) -> Self {
		let panes = Panes::default();
		let pull_gen = AtomicU64::new(panes.pull.generation());
		Self {
			recording: crate::record::client_number(),
			transport: Box::new(transport),
			#[cfg(target_os = "macos")]
			daemon_pid: std::sync::OnceLock::new(),
			delivery: Mutex::new(Delivery::Headless(stencil_thread::Wake::Noop)),
			meta: ConnMeta {
				conn: AtomicU64::new(0),
				level: AtomicU32::new(0),
				focused: AtomicBool::new(true),
				quit: AtomicBool::new(false),
				stalled: AtomicBool::new(false),
				#[cfg(native)]
				away: AtomicBool::new(false),
				offers: AtomicU8::new(0),
				pull_gen,
			},
			panes: PriorityMutex::new(panes),
			session: Mutex::default(),
			subsystems: Mutex::default(),
			every: false,
		}
	}

	/// The connection's session registries, locked (never held while a
	/// track acts, a request goes out or a callback runs).
	pub(super) fn subsystems(&self) -> parking_lot::MutexGuard<'_, Subsystems> {
		self.subsystems.lock()
	}

	/// The daemon's protocol level as its last welcome said.
	pub(super) fn level(&self) -> u32 {
		self.meta.level.load(Ordering::Relaxed)
	}

	/// Notes that connecting moved the remote host to its new key, which
	/// `spec` names ([`Client::moved_to`]).
	#[cfg(native)]
	pub(in crate::daemon) fn moved(&self, spec: crate::daemon::remote::HostSpec) {
		self.session.lock().moved = Some(spec);
	}

	/// Notes what the remote host's service said it is at a login (each
	/// reconnect may reach another build).
	#[cfg(native)]
	pub(in crate::daemon) fn serviced(&self, service: crate::daemon::remote::Service) {
		self.session.lock().service = Some(service);
		self.notify(Capability::Session);
	}

	/// Notes the connection id, the daemon's protocol level and its
	/// machine's room a welcome gave (a reconnected link gets a new id, and
	/// may reach another build), and says again what the window said of its
	/// panes' checkouts.
	pub(in crate::daemon) fn welcomed(&self, conn: u64, version: u32, room: Option<Room>) {
		self.meta.conn.store(conn, Ordering::Relaxed);
		self.meta.level.store(version, Ordering::Relaxed);
		{
			let mut session = self.session.lock();
			session.room = room;
			session.viewers = wire::Viewers::default();
		}
		if version < wire::HIBERNATE_LEVEL {
			self.subsystems().sleep.clear();
			let failed: Vec<(u64, u64)> = {
				let mut panes = self.panes.lock();
				panes
					.map
					.iter_mut()
					.filter_map(|(&pane, state)| Some((pane, state.pending_restart.take()?)))
					.collect()
			};
			for (pane, restart_id) in failed {
				self.push(Update::Failed {
					pane,
					error: "the session daemon predates hibernation".to_owned(),
					terminal: false,
					restart_id,
				});
			}
		}
		self.schedule(|panes, out| panes.pull.welcomed(version, out));
		self.tell_checkouts();
		self.notify(Capability::Session);
	}

	/// Says again what this window said of its panes' checkouts
	/// ([`PaneLink::tell_checkout`]) to a daemon that tells their programs
	/// ([`wire::CHECKOUT_LEVEL`]): a reconnected link's knows none of it.
	fn tell_checkouts(&self) {
		if self.level() < wire::CHECKOUT_LEVEL {
			return;
		}
		let said: Vec<(u64, bool)> = self
			.panes
			.lock()
			.map
			.iter()
			.filter_map(|(&pane, state)| Some((pane, state.checkout?)))
			.collect();
		for (pane, shown) in said {
			self.send(&Request::Checkout { pane, shown });
		}
	}

	/// Sends a request.
	pub(in crate::daemon) fn send(&self, request: &Request) {
		crate::record::request(self.recording, request);
		self.transport.send(request);
	}

	/// Sends a request bound to connection `generation` so a reconnect drops
	/// it instead of replaying it onto a different daemon.
	pub(super) fn send_gen(&self, request: &Request, generation: u64) {
		crate::record::request(self.recording, request);
		self.transport.send_pull(request, generation);
	}

	/// Forwards the text and all clipboard representations to the daemon.
	pub(super) fn paste(&self, pane: u64, text: &str, flavors: Vec<(String, Vec<u8>)>) {
		let flavors = flavors
			.into_iter()
			.map(|(mime, data)| (mime, Bytes::from(data)))
			.collect();
		self.send(&Request::Paste { pane, text: text.to_owned(), flavors });
	}

	/// Sends git `request`, made in git epoch `epoch`
	/// ([`Transport::send_git`]).
	pub(super) fn send_git(&self, request: &Request, epoch: u64) {
		crate::record::request(self.recording, request);
		self.transport.send_git(request, epoch);
	}

	/// Creates a pane [`Inbox`] that returns [`Request::PaneCredit`] batches
	/// once output bytes are actually parsed into the mirror's screen.
	pub(super) fn pane_inbox(self: &Arc<Self>, panes: &mut Panes, pane: u64) -> Inbox {
		if self.level() < wire::CREDIT_LEVEL {
			return Inbox::new();
		}
		let shared = Arc::downgrade(self);
		let generation = panes.pull.generation();
		panes.next_inbox += 1;
		let instance = panes.next_inbox;
		let ledger = Arc::new(Mutex::new(Ledger::default()));
		panes.map.entry(pane).or_default().credit =
			Some(MirrorCredit { instance, generation, outstanding: 0, ledger: Arc::clone(&ledger) });
		Inbox::with_on_consumed(move |bytes, flush| {
			{
				let mut ledger = ledger.lock();
				ledger.unparsed = ledger.unparsed.saturating_sub(bytes);
				let forfeit = ledger.forfeit.min(bytes);
				ledger.forfeit -= forfeit;
				ledger.pending = ledger.pending.saturating_add(bytes - forfeit);
				if ledger.pending == 0 || (!flush && ledger.pending < CREDIT_RETURN_STEP) {
					return;
				}
			}
			let Some(shared) = shared.upgrade() else {
				return;
			};
			let mut panes = shared.panes.lock();
			let generation = panes.pull.generation();
			let Some(account) = panes.map.get_mut(&pane).and_then(|s| s.credit.as_mut()) else {
				return;
			};
			if account.instance != instance || account.generation != generation {
				return;
			}
			let bytes = std::mem::take(&mut account.ledger.lock().pending).min(account.outstanding);
			account.outstanding -= bytes;
			// Ordered before forgetting, killing or respawning this pane. A
			// worker holding an older inbox must never pay for its replacement.
			shared.return_credit(pane, bytes, generation);
		})
	}

	fn return_credit(&self, pane: u64, bytes: u64, generation: u64) {
		if bytes != 0 {
			self
				.transport
				.send_pull(&Request::PaneCredit { pane, bytes }, generation);
		}
	}

	/// Routes a receipt under the same lock that retires its inbox. Dropped
	/// panes return credit instead of keeping the viewer's bulk slot occupied.
	fn credited_inbox(&self, panes: &mut Panes, pane: u64, bytes: u64) -> Option<Inbox> {
		let generation = panes.pull.generation();
		if let Some(state) = panes.map.get_mut(&pane)
			&& let Some(inbox) = &state.inbox
		{
			if let Some(account) = &mut state.credit {
				let mut ledger = account.ledger.lock();
				ledger.unparsed = ledger.unparsed.saturating_add(bytes);
				drop(ledger);
				if account.generation == generation {
					account.outstanding = account.outstanding.saturating_add(bytes);
				}
			}
			return Some(inbox.clone());
		}
		self.return_credit(pane, bytes, generation);
		None
	}

	/// Moves pane `pane`'s credit account to the current connection as the
	/// scheduler asks to resume its mirror there: the replay's receipts are
	/// returned on it, those of the lost connection never are.
	fn rebase_credit(panes: &mut Panes, pane: u64) {
		let generation = panes.pull.generation();
		let Some(state) = panes.map.get_mut(&pane) else {
			return;
		};
		let (Some(account), Some(inbox)) = (&mut state.credit, &state.inbox) else {
			return;
		};
		let mut ledger = account.ledger.lock();
		// Receipts still queued are never reported; the rest the parser
		// took already and reports ahead of anything the replay brings.
		let queued = inbox.forfeit_credit();
		ledger.unparsed = ledger.unparsed.saturating_sub(queued);
		ledger.forfeit = ledger.unparsed;
		ledger.pending = 0;
		drop(ledger);
		account.generation = generation;
		account.outstanding = 0;
	}

	/// Drops an inbox that will not be parsed further. The caller still
	/// holds the pane lock, so no late worker can return its reservation twice.
	pub(super) fn discard_inbox(&self, panes: &mut Panes, pane: u64) {
		let Some(state) = panes.map.get_mut(&pane) else {
			return;
		};
		state.pending = None;
		state.inbox = None;
		state.prompt = None;
		if let Some(account) = state.credit.take()
			&& panes.pull.generation() == account.generation
		{
			self.return_credit(pane, account.outstanding, account.generation);
		}
	}

	/// Updates the mirrors and their sync scheduler together, then sends
	/// what the scheduler asked for without holding the pane lock.
	pub(super) fn schedule(&self, step: impl FnOnce(&mut Panes, &mut Vec<Request>)) {
		let mut out = Vec::new();
		let generation = {
			let mut panes = self.panes.lock();
			step(&mut panes, &mut out);
			let generation = panes.pull.generation();
			self.meta.pull_gen.store(generation, Ordering::Relaxed);
			for request in &out {
				if let &Request::Sync { pane, have: Some(_), .. } = request {
					Self::rebase_credit(&mut panes, pane);
				}
			}
			generation
		};
		for request in &out {
			crate::record::request(self.recording, request);
			self.transport.send_pull(request, generation);
		}
	}

	/// Whether a sync request made for connection `generation` may still go
	/// out: the link has not dropped since.
	#[cfg(native)]
	pub(in crate::daemon) fn pull_current(&self, generation: u64) -> bool {
		self.meta.pull_gen.load(Ordering::Relaxed) == generation
	}

	/// Queue readiness after publishing the payload, before the batch wake.
	pub(super) fn notify(&self, capability: Capability) {
		if let Delivery::Window(bus) = &*self.delivery.lock() {
			bus.notify(capability);
		}
	}

	/// A connection transition changes every session on this link.
	fn notify_all(&self) {
		if let Delivery::Window(bus) = &*self.delivery.lock() {
			bus.notify_all();
		}
	}

	/// Signal once after the batch, without holding the lock across callbacks.
	pub(in crate::daemon) fn wake(&self) {
		let delivery = self.delivery.lock().clone();
		match delivery {
			Delivery::Headless(wake) => wake.wake(),
			Delivery::Window(bus) => bus.signal(),
		}
	}

	/// Queues an update for the session (the file link hears when the
	/// connection is back or gone for good).
	pub(in crate::daemon) fn push(&self, update: Update) {
		let open = matches!(update, Update::OpenCall { .. });
		match update {
			Update::Link(LinkState::Stalled) => self.meta.stalled.store(true, Ordering::Relaxed),
			Update::Link(LinkState::Reconnecting { .. }) => {
				self.meta.stalled.store(false, Ordering::Relaxed);
			},
			Update::Link(LinkState::Connected)
				if !self.meta.stalled.swap(false, Ordering::Relaxed) =>
			{
				self.link_news(crate::files::client::Inbound::Up, crate::canvas::client::Inbound::Up);
			},
			Update::Lost => {
				self.link_news(
					crate::files::client::Inbound::Lost,
					crate::canvas::client::Inbound::Lost,
				);
			},
			_ => {},
		}
		self.session.lock().updates.push(update);
		self.notify(Capability::Session);
		if open {
			self.notify(Capability::Open);
		}
	}

	/// Hands `inbound` to the file link, if one listens.
	fn file(&self, inbound: crate::files::client::Inbound) {
		let sink = self.session.lock().files.clone();
		if let Some(sink) = sink {
			sink(inbound);
		}
	}

	/// Hands `inbound` to the canvas link, if one listens.
	fn canvas(&self, inbound: crate::canvas::client::Inbound) {
		let sink = self.session.lock().canvases.clone();
		if let Some(sink) = sink {
			sink(inbound);
		}
	}

	/// Tells the file link `files` and the canvas link `canvases` of the
	/// connection, those that listen.
	fn link_news(
		&self,
		files: crate::files::client::Inbound,
		canvases: crate::canvas::client::Inbound,
	) {
		let (file, canvas) = {
			let session = self.session.lock();
			(session.files.clone(), session.canvases.clone())
		};
		if let Some(sink) = file {
			sink(files);
			self.notify(Capability::Files);
		}
		if let Some(sink) = canvas {
			sink(canvases);
			self.notify(Capability::Canvases);
		}
	}

	/// Pane `pane`'s output queue.
	fn inbox(&self, pane: u64) -> Option<Inbox> {
		self.panes.lock().inbox(pane)
	}

	/// Sets pane `pane`'s flag `flag` picks when `on`, else clears it
	/// (clearing adds no entry for a pane the connection does not know).
	fn set_flag(&self, pane: u64, on: bool, flag: impl FnOnce(&mut PaneState) -> &mut bool) {
		let mut panes = self.panes.lock();
		if on {
			*flag(panes.map.entry(pane).or_default()) = true;
		} else if let Some(state) = panes.map.get_mut(&pane) {
			*flag(state) = false;
		}
	}

	/// Files a snapshot (from the handshake, a pane another window started,
	/// or a reconnect re-sending a pane the window already shows, which
	/// becomes an [`Update::Resync`]).
	fn snapshot(
		self: &Arc<Self>,
		pane: u64,
		(cols, rows): (u16, u16),
		exited: Option<i32>,
		keep_open: bool,
		screen: Bytes,
		instance: u64,
		restart_id: u64,
	) {
		let (known, previous) = {
			let mut panes = self.panes.lock();
			let state = panes.map.entry(pane).or_default();
			if instance != 0 && instance < state.last_instance {
				return;
			}
			if instance > state.last_instance {
				state.last_instance = instance;
			}
			state.screen_instance = instance;
			if restart_id != 0 && state.pending_restart == Some(restart_id) {
				state.pending_restart = None;
			}
			let inbox = self.pane_inbox(&mut panes, pane);
			panes.pull.snapshot(pane);
			let state = panes.map.entry(pane).or_default();
			let known = state.inbox.replace(inbox.clone()).is_some() || state.resync;
			state.cold_inbox = None;
			state.resync = false;
			state.told = Some((cols, rows));
			state.strayed = false;
			// The screen carries what the engine sent before it.
			state.prompt = None;
			state.child_pid = None;
			if let Some(status) = exited {
				state.exit = Some(status);
			}
			state.kept = keep_open;
			let pending = Pending {
				screen,
				size: (cols, rows),
				inbox,
				instance,
				restart_id,
				#[cfg(native)]
				restoring: None,
			};
			(known, state.pending.replace(pending))
		};
		// The previous snapshot may own a decoded document. Do not free it
		// under the lock every terminal uses. Its queued history is obsolete
		// even if the window hadn't installed that snapshot yet.
		drop(previous);
		if known {
			self.push(Update::Resync { pane });
		}
	}

	/// Applies one message from the daemon.
	pub(in crate::daemon) fn apply(self: &Arc<Self>, reply: Reply) {
		crate::record::reply(self.recording, &reply);
		let _span = tracing::trace_span!(
			"daemon_reply",
			kind = ?std::mem::discriminant(&reply)
		)
		.entered();
		match reply {
			Reply::Output { pane, bytes, seq, credit } => {
				let inbox = {
					let mut panes = self.panes.lock();
					// A daemon before the pull level counts nothing.
					if seq != 0 {
						panes.pull.output(pane, seq);
					}
					self.credited_inbox(&mut panes, pane, credit)
				};
				if let Some(inbox) = inbox {
					inbox.push_output(bytes, credit);
					// Its terminal's job wakes the window once it parsed it.
					if inbox.parses_in_background() {
						return;
					}
				}
				self.notify(Capability::Session);
			},
			Reply::PaneReceipt { pane, bytes } => {
				let inbox = self.credited_inbox(&mut self.panes.lock(), pane, bytes);
				if let Some(inbox) = inbox {
					inbox.push_credit(bytes);
					if inbox.parses_in_background() {
						return;
					}
				}
				self.notify(Capability::Session);
			},
			Reply::Blob { pane, id, mime, bytes } => {
				if let Some(inbox) = self.panes.lock().blob_inbox(pane) {
					inbox.push_blob(RelayedBlob { id, mime, bytes: Arc::from(&*bytes) });
					self.notify(Capability::Session);
				}
			},
			Reply::Image { pane, serial, command, width, height, opaque, pixels } => {
				if let Some(inbox) = self.inbox(pane) {
					inbox.push_image(RelayedImage {
						serial,
						command: Vec::from(command),
						width,
						height,
						opaque,
						// The frame's pixels: at most one copy, out of the frame
						// the reply was decoded from.
						pixels: Arc::new(Vec::from(pixels)),
					});
					self.notify(Capability::Session);
				}
			},
			Reply::CheckpointPart { pane, bytes } => {
				let mut panes = self.panes.lock();
				// At most one split checkpoint can spend bulk credit on a
				// connection. A partial transfer never replaces the mirror.
				let (of, size, parts) = panes
					.checkpoint
					.get_or_insert_with(|| (pane, 0, Vec::new()));
				if *of == pane {
					if bytes.len() <= wire::MAX_CHECKPOINT.saturating_sub(*size) {
						*size += bytes.len();
						parts.push(bytes);
					} else {
						*size = wire::MAX_CHECKPOINT;
						parts.clear();
						tracing::warn!(pane, "oversized terminal checkpoint");
					}
				}
			},
			Reply::Snapshot {
				pane,
				cols,
				rows,
				exited,
				keep_open,
				mut screen,
				instance,
				restart_id,
			} => {
				let checkpoint = self.panes.lock().checkpoint.take_if(|(of, ..)| *of == pane);
				if let Some((_, size, parts)) = checkpoint
					&& screen.is_empty()
				{
					if parts.is_empty() {
						return;
					}
					let mut joined = Vec::with_capacity(size);
					for part in parts {
						joined.extend_from_slice(&part);
					}
					screen = Bytes::from(joined);
				}
				self.snapshot(pane, (cols, rows), exited, keep_open, screen, instance, restart_id);
				self.notify(Capability::Session);
			},
			Reply::History { pane, bytes, top, more, generation, request, .. } => {
				let mut instance = None;
				self.schedule(|panes, out| {
					if panes
						.pull
						.paged(pane, request, (top, generation), more, out)
					{
						let state = panes.map.get(&pane);
						instance = Some(state.map_or(0, |state| state.screen_instance));
					}
				});
				let Some(instance) = instance else {
					tracing::debug!(pane, request, "scrollback page of an earlier screen dropped");
					return;
				};
				self.push(Update::History { pane, bytes, instance });
			},
			Reply::Exited { pane, status } => {
				{
					let mut panes = self.panes.lock();
					let state = panes.map.entry(pane).or_default();
					state.exit = Some(status);
					state.child_pid = None;
				}
				self.notify(Capability::Session);
			},
			Reply::Layout { json, revision } => self.push(Update::Layout { json, revision }),
			Reply::Failed { pane, error, terminal, restart_id } => {
				if restart_id != 0
					&& let Some(state) = self.panes.lock().map.get_mut(&pane)
					&& state.pending_restart == Some(restart_id)
				{
					state.pending_restart = None;
				}
				if terminal {
					// Failed and Snapshot share the pane stream. Discard earlier
					// screens here, not when the window drains the failure: a
					// newer instance may have started by then. The daemon
					// already retired the old instance's credit account.
					self.schedule(|panes, out| {
						panes.forget(pane);
						panes.pull.pump(out);
					});
				}
				self.push(Update::Failed { pane, error, terminal, restart_id });
			},
			Reply::Dir { id, root, entries, done, error } => {
				let listing = self.subsystems().listings.get(id).cloned();
				if let Some(listing) = listing {
					listing.lock().receive(entries, root, done, error);
					if done {
						self.subsystems().listings.remove(id);
					}
					self.notify(Capability::Browse);
				}
			},
			Reply::KeepOpen { pane, on } => {
				self.set_flag(pane, on, |state| &mut state.kept);
				self.notify(Capability::Session);
			},
			Reply::PasswordInput { pane, on } => {
				self.set_flag(pane, on, |state| &mut state.password);
				self.notify(Capability::Session);
			},
			Reply::Recording { pane, state } => {
				let mut panes = self.panes.lock();
				match state {
					Some(state) => {
						panes.map.entry(pane).or_default().record = Some((state, Instant::now()));
					},
					None => {
						if let Some(known) = panes.map.get_mut(&pane) {
							known.record = None;
						}
					},
				}
				drop(panes);
				self.notify(Capability::Session);
			},
			Reply::Recorded { pane, cast, error } => {
				let cast = match error {
					Some(error) => Err(error),
					None => Ok(cast),
				};
				self.session.lock().recorded.push(Recorded { pane, cast });
				self.notify(Capability::Session);
			},
			Reply::Tmux { pane, view } => self.push(Update::Tmux { pane, view }),
			Reply::TmuxCc { pane, view } => {
				let view = (!view.is_empty())
					.then(|| serde_json::from_str(&view))
					.transpose()
					.inspect_err(|error| tracing::warn!(pane, %error, "invalid tmux -CC view"));
				if let Ok(view) = view {
					self.push(Update::TmuxCc { pane, view });
				}
			},
			// The answer to a sync of a sleeping pane (its [`Reply::Synced`]
			// follows), or news that a pane the window shows fell asleep.
			Reply::Hibernated {
				pane,
				snapshot,
				title,
				cwd,
				cols,
				rows,
				omp_session_file,
				keep_awake,
				header,
				tail_screen,
				tail_chunks,
				loaded_chunks,
				wake_error,
				instance,
				history_lines,
			} => {
				let mut accepted = true;
				// Retire only what preceded this snapshot. Waiting for the
				// window to evict it could discard a subsequent wake instead.
				self.schedule(|panes, out| {
					let state = panes.map.entry(pane).or_default();
					if instance != 0 && instance < state.last_instance {
						accepted = false;
						return;
					}
					if instance > state.last_instance {
						state.last_instance = instance;
					}
					state.screen_instance = instance;
					state.child_pid = None;
					self.discard_inbox(panes, pane);
					panes.checkpoint.take_if(|(of, ..)| *of == pane);
					panes.pull.hibernated(pane, out);
				});
				if !accepted {
					return;
				}
				self.push(Update::Hibernated {
					pane,
					snapshot,
					title,
					cwd,
					cols,
					rows,
					omp_session_file,
					keep_awake,
					header,
					tail_screen,
					tail_chunks,
					loaded_chunks,
					wake_error,
					instance,
					history_lines,
				});
			},
			Reply::Waking { pane, instance } => {
				{
					let mut panes = self.panes.lock();
					let state = panes.map.entry(pane).or_default();
					if instance != 0 && instance < state.last_instance {
						return;
					}
					if instance > state.last_instance {
						state.last_instance = instance;
					}
				}
				self.push(Update::Waking { pane, instance });
			},
			Reply::SurfaceChunk { pane, snapshot, chunk, bytes } => {
				self.push(Update::SurfaceChunk { pane, snapshot, chunk, bytes });
			},
			Reply::SurfaceSearch { id, pane, snapshot, hits } => {
				self.push(Update::SurfaceSearch { id, pane, snapshot, hits });
			},
			Reply::SleepAnswer { id, pane, error, input } => {
				if !input
					&& id != 0
					&& let Some(waiter) = self.subsystems().sleep.remove(&id)
				{
					let _ = waiter.send(error);
				} else {
					self.push(Update::SleepAnswer { pane, error, input });
				}
			},
			Reply::SleepState { pane, can_sleep, keep_awake } => {
				self.push(Update::SleepState { pane, can_sleep, keep_awake });
			},
			Reply::PromptValues { pane, values } => {
				let mut panes = self.panes.lock();
				panes
					.map
					.entry(pane)
					.or_default()
					.prompt
					.get_or_insert_default()
					.values = Some(values);
				drop(panes);
				self.push(Update::Prompt { pane });
			},
			Reply::PromptConfig { pane, config } => {
				let mut panes = self.panes.lock();
				panes
					.map
					.entry(pane)
					.or_default()
					.prompt
					.get_or_insert_default()
					.config = Some(config);
				drop(panes);
				self.push(Update::Prompt { pane });
			},
			Reply::Plugins { id: 0, catalog, plugin } => {
				self.push(Update::Plugins { catalog, plugin });
			},
			Reply::HostSettings { settings, error } => {
				self.push(Update::HostSettings { settings, error });
			},
			Reply::SharedHosts(hosts) => self.push(Update::SharedHosts(hosts)),
			// A script waits for its answer (`Client::swap_layout`); a
			// window hears it among its updates (`Client::publish_over`).
			Reply::LayoutSwapped { id, swapped, revision } => {
				let waiting = self.subsystems().answers.remove(id);
				match waiting {
					Some(answer) => {
						let _ = answer.send(Reply::LayoutSwapped { id, swapped, revision });
					},
					None => self.push(Update::LayoutSwapped { id, swapped, revision }),
				}
			},
			Reply::Inspect { id, .. }
			| Reply::Process { id, .. }
			| Reply::Put { id, .. }
			| Reply::Capture { id, .. }
			| Reply::PaneSaved { id, .. }
			| Reply::Waited { id, .. }
			| Reply::Error { id, .. }
			| Reply::Browser { id, .. }
			| Reply::Control { id, .. }
			| Reply::Shutdown { id, .. }
			| Reply::Shown { id, .. }
			| Reply::PushGrant { id, .. }
			| Reply::Plugins { id, .. } => {
				let answer = self.subsystems().answers.remove(id);
				if let Some(answer) = answer {
					let _ = answer.send(reply);
				}
			},
			// Syncs of panes the window holds no mirror of wait for its
			// first order ([`Client::prioritize`]): this comes before it
			// adopted the layout the welcome carried.
			Reply::Panes { epoch, panes } => {
				self.schedule(|state, out| state.pull.listed(epoch, panes, out));
				self.notify(Capability::Session);
			},
			Reply::Synced { pane, seq, lines, replayed, gone, generation, child_pid } => {
				self.schedule(|panes, out| {
					if let Some(state) = panes.map.get_mut(&pane) {
						state.child_pid = child_pid;
					}
					panes
						.pull
						.synced(pane, (seq, lines, generation), replayed, gone, out);
				});
				self.notify(Capability::Session);
			},
			// A restart answers at once, then (as [`Reply::Error`]) when the
			// daemon could not hand itself over: [`Client::restart`] forgets it.
			Reply::Restart { id, .. } => {
				let answer = self.subsystems().answers.get(id).cloned();
				if let Some(answer) = answer {
					let _ = answer.send(reply);
				}
			},
			// A relayed open answers more than once: its [`RelayedOpen`]
			// forgets the call.
			Reply::Open { id, .. } => {
				let answer = self.subsystems().answers.get(id).cloned();
				if answer.is_some_and(|answer| answer.send(reply).is_err()) {
					self.subsystems().answers.remove(id);
				}
				self.notify(Capability::Open);
			},
			Reply::Attention(summary) => {
				let feed = self.session.lock().attention.clone();
				// Nobody reads the feed any more: stop the daemon sending it
				// (unless a newer feed took its place meanwhile).
				if let Some(tx) = feed
					&& tx.send(summary).is_err()
				{
					let mut session = self.session.lock();
					let ours = session
						.attention
						.as_ref()
						.is_some_and(|now| now.same_channel(&tx));
					if ours {
						session.attention = None;
					}
					drop(session);
					if ours {
						self.send(&Request::Attention { on: false });
					}
				} else {
					// A window's picker lists the host's windows from it.
					self.notify(Capability::Picker);
				}
			},
			Reply::Event(event) => {
				let feed = self.session.lock().feed.as_ref().map(|(_, tx)| tx.clone());
				// Nobody reads the feed any more: stop the daemon sending it
				// (unless a newer feed took its place meanwhile).
				if let Some(tx) = feed
					&& tx.send(event).is_err()
				{
					let mut session = self.session.lock();
					let ours = session
						.feed
						.as_ref()
						.is_some_and(|(_, now)| now.same_channel(&tx));
					if ours {
						session.feed = None;
					}
					drop(session);
					if ours {
						self.send(&Request::Subscribe { events: Events::NONE });
					}
				}
			},
			Reply::Fs { id, event } => {
				let tree = self.subsystems().trees.get(id).cloned();
				if let Some(tree) = tree {
					tree.file(event);
					self.notify(Capability::FileTree);
				}
			},
			Reply::Git { id, json } => {
				self.git_line().reply(id, &json);
				self.notify(Capability::Git);
			},
			Reply::Procs { id, json } => {
				let sampled = self.subsystems().procs.get(id).cloned();
				if let Some(sampled) = sampled {
					sampled.file(id, &json);
					self.notify(Capability::Procs);
				}
			},
			Reply::Profile { id, json } => {
				let followed = self.subsystems().profiles.get(id).cloned();
				if let Some(followed) = followed {
					followed.file(id, &json);
					self.notify(Capability::Profiles);
				}
			},
			Reply::Omp { id, json } => {
				let inbox = self.subsystems().omps.get(id).cloned();
				if let Some(inbox) = inbox {
					inbox.file(id, &json);
					self.notify(if inbox.widgets {
						Capability::Widgets
					} else {
						Capability::Carly
					});
				}
			},
			Reply::Notebook { id, json } => {
				let track = self.subsystems().notebooks.get(id).cloned();
				if let Some(track) = track {
					track.file(self, id, &json);
					self.notify(Capability::Notebooks);
				}
			},
			Reply::Sqlite { id, json } => {
				let track = self.subsystems().sqlites.get(id).cloned();
				if let Some(track) = track {
					track.file(self, id, &json);
					self.notify(Capability::Sqlite);
				}
			},
			Reply::Screen { id, event } => {
				let audio = matches!(&event, screen::Event::Audio { .. });
				let shown = self.subsystems().screens.get(id).cloned();
				if let Some(shown) = shown {
					shown.file(event);
				}
				// Sound plays locally without changing anything the window draws.
				if !audio {
					self.notify(Capability::Screen);
				}
			},
			Reply::File(reply) => {
				self.file(crate::files::client::Inbound::Reply(reply));
				self.notify(Capability::Files);
			},
			Reply::Canvas(reply) => {
				self.canvas(crate::canvas::client::Inbound::Reply(reply));
				self.notify(Capability::Canvases);
			},
			Reply::BrowserCall { call, json } => {
				let conn = self.meta.conn.load(Ordering::Relaxed);
				self.push(Update::BrowserCall { call, json, conn });
			},
			Reply::ControlCall { call, line } => {
				let conn = self.meta.conn.load(Ordering::Relaxed);
				self.push(Update::ControlCall { call, line, conn });
			},
			Reply::Viewers(viewers) => self.session.lock().viewers = viewers,
			Reply::LiveCall { pane, call, ask } => {
				let conn = self.meta.conn.load(Ordering::Relaxed);
				self.push(Update::LiveCall { pane, call, ask, conn });
			},
			Reply::Relaunch => self.push(Update::Relaunch),
			Reply::RestartFailed { error } => self.push(Update::RestartFailed(error)),
			// A tray reading its summaries hears through their feed ending,
			// as when the connection does.
			Reply::Quit => {
				self.meta.quit.store(true, Ordering::Relaxed);
				self.session.lock().attention = None;
				self.push(Update::Quit);
			},
			Reply::Show(what) => self.push(Update::Show(what)),
			Reply::UiFrame { pane, packet } => self.push(Update::UiFrame { pane, packet }),
			Reply::BundledFrame { view, packet } => self.push(Update::BundledFrame { view, packet }),
			Reply::CapAnswer { ticket, ok, value } => {
				self
					.push(Update::CapAnswer { ticket, result: if ok { Ok(value) } else { Err(value) } });
			},
			Reply::PluginAnswer { ticket, ok, value } => {
				self.push(Update::PluginAnswer {
					ticket,
					result: if ok { Ok(value) } else { Err(value) },
				});
			},
			Reply::LensView { pane, block, view } => self.push(Update::LensView { pane, block, view }),
			Reply::Effects { effects } => self.push(Update::Effects(effects)),
			Reply::Widgets { widgets } => self.push(Update::Widgets(widgets)),
			Reply::OpenCall { call, request } => self.push(Update::OpenCall { call, request }),
			Reply::Welcome { .. } | Reply::Identity(_) => {},
		}
	}

	/// Ends every listing and question in flight with `error` (the
	/// connection dropped; the daemon forgot them), and forgets which panes
	/// waited for a password or were recorded: that comes again with the
	/// next welcome.
	pub(in crate::daemon) fn end_pending(&self, error: &str) {
		let failed_restarts: Vec<(u64, u64)> = {
			let mut panes = self.panes.lock();
			panes.checkpoint = None;
			let mut failed = Vec::new();
			for (&pane, state) in &mut panes.map {
				state.password = false;
				state.record = None;
				state.child_pid = None;
				if let Some(restart_id) = state.pending_restart.take() {
					failed.push((pane, restart_id));
				}
			}
			panes.pull.lost();
			let generation = panes.pull.generation();
			self.meta.pull_gen.store(generation, Ordering::Relaxed);
			failed
		};
		for (pane, restart_id) in failed_restarts {
			self.push(Update::Failed { pane, error: error.to_owned(), terminal: false, restart_id });
		}
		let (listings, git) = {
			let mut subsystems = self.subsystems();
			let listings: Vec<_> = subsystems
				.listings
				.drain()
				.map(|(_, listing)| listing)
				.collect();
			// Dropping the senders wakes the askers.
			subsystems.answers.clear();
			subsystems.sleep.clear();
			subsystems.sqlite_down = true;
			(listings, Arc::clone(&subsystems.git))
		};
		for listing in listings {
			listing.lock().fail(error);
		}
		// Edits queue until the link is back.
		self.link_news(crate::files::client::Inbound::Down, crate::canvas::client::Inbound::Down);
		git.end();
		self.notify_all();
	}

	/// The window's git sessions on this connection.
	pub(super) fn git_line(&self) -> Arc<GitLine> {
		Arc::clone(&self.subsystems().git)
	}

	/// Whether SQLite ops fail at once: the link is down until
	/// [`Shared::reconnected`].
	pub(super) fn sqlite_down(&self) -> bool {
		self.subsystems().sqlite_down
	}

	/// Whether a git request sent in `epoch` may still go out: the link has
	/// not dropped since.
	#[cfg(native)]
	pub(in crate::daemon) fn git_current(&self, epoch: u64) -> bool {
		self.git_line().current(epoch)
	}

	/// Whether the daemon runs git sessions.
	pub(in crate::daemon) fn runs_git(&self) -> bool {
		self.level() >= wire::GIT_LEVEL
	}

	/// Whether the daemon creates repositories, fetches avatars and reads
	/// AI staging units for git sessions.
	pub(in crate::daemon) fn runs_git_host(&self) -> bool {
		self.level() >= wire::GIT_HOST_LEVEL
	}

	/// Whether the daemon reads stored files for git sessions' media
	/// viewers.
	pub(in crate::daemon) fn runs_git_blob(&self) -> bool {
		self.level() >= wire::GIT_BLOB_LEVEL
	}

	/// Whether the daemon reads diff previews for git sessions.
	pub(in crate::daemon) fn runs_git_peek(&self) -> bool {
		self.level() >= wire::GIT_PEEK_LEVEL
	}

	/// Whether the daemon reads review sources (a branch against its base,
	/// commits) for git sessions.
	pub(in crate::daemon) fn runs_git_review(&self) -> bool {
		self.level() >= wire::GIT_REVIEW_LEVEL
	}

	/// Ends the event feed (the connection is gone): git finds fail, but a
	/// browser tab's wait for the redial's [`GitLink::reattach`], which
	/// always follows.
	pub(in crate::daemon) fn end_feed(&self) {
		{
			let mut session = self.session.lock();
			session.feed = None;
			session.attention = None;
		}
		let line = self.git_line();
		if cfg!(wasm) {
			line.end();
		} else {
			line.lose();
		}
		self.notify_all();
	}

	/// Picks everything up again on the daemon connection a reconnected
	/// link reached, which knows none of it: subscribes again to the events
	/// and summaries followed before (and says the app is away when it is),
	/// lets SQLite ops through again, then has every session reconnect in
	/// turn (Files trees, git, screens, processes, profiles, omp, notebooks,
	/// SQLite: each track re-sends what its engine needs).
	#[cfg(native)]
	pub(in crate::daemon) fn reconnected(&self) {
		let (events, attending) = {
			let session = self.session.lock();
			(session.feed.as_ref().map(|(events, _)| *events), session.attention.is_some())
		};
		if let Some(events) = events {
			self.send(&Request::Subscribe { events });
		}
		if attending {
			self.send(&Request::Attention { on: true });
		}
		if self.level() >= wire::PUSH_LEVEL && self.meta.away.load(Ordering::Relaxed) {
			self.send(&Request::Presence { active: false });
		}
		// Browser ops, relayed control lines and opens, restarts, a remote
		// pane's live audio: the new connection hears none of them otherwise.
		for offer in Offer::of(self.meta.offers.load(Ordering::Relaxed)) {
			self.send(&offer.request());
		}
		let (trees, git, screens, procs, profiles, omps, notebooks, sqlites) = {
			let mut subsystems = self.subsystems();
			subsystems.sqlite_down = false;
			(
				subsystems.trees.cloned(),
				Arc::clone(&subsystems.git),
				subsystems.screens.cloned(),
				subsystems.procs.cloned(),
				subsystems.profiles.cloned(),
				subsystems.omps.cloned(),
				subsystems.notebooks.cloned(),
				subsystems.sqlites.cloned(),
			)
		};
		for (id, tree) in trees {
			tree.reconnect(self, id);
		}
		git.reopen(self);
		for (id, shown) in screens {
			shown.reconnect(self, id);
		}
		for (id, sampled) in procs {
			sampled.reconnect(self, id);
		}
		for (id, followed) in profiles {
			followed.reconnect(self, id);
		}
		for (id, inbox) in omps {
			inbox.reconnect(self, id);
		}
		for (id, track) in notebooks {
			track.reconnect(self, id);
		}
		for (id, track) in sqlites {
			track.reconnect(self, id);
		}
		self.notify_all();
	}

	/// Offers `offer` to the daemon, and again to each connection a
	/// reconnected link reaches ([`Shared::reconnected`]).
	pub(super) fn offer(&self, offer: Offer) {
		self.meta.offers.fetch_or(offer as u8, Ordering::Relaxed);
		self.send(&offer.request());
	}

	/// Tells the daemon this window is focused and resends its sizes, which
	/// then apply (on focus, and after a reconnect). Mirrors that strayed
	/// from the daemon's screen meanwhile are synced afresh.
	pub(in crate::daemon) fn claim_sizes(&self) {
		self.send(&Request::Focus);
		let mut stale = Vec::new();
		let sizes: Vec<_> = self
			.panes
			.lock()
			.map
			.iter_mut()
			.filter_map(|(&pane, state)| {
				let size = state.size?;
				if state.sized(size.0, size.1, true) {
					stale.push(pane);
				}
				Some((pane, size))
			})
			.collect();
		for (pane, (cols, rows, width, height)) in sizes {
			self.send(&Request::Resize { pane, cols, rows, width, height });
		}
		if !stale.is_empty() {
			self.schedule(|panes, out| panes.pull.refresh(&stale, out));
		}
	}

	/// Whether the window has focus.
	pub(in crate::daemon) fn focused(&self) -> bool {
		self.meta.focused.load(Ordering::Relaxed)
	}
}

/// Input held while a link is lost ([`Client::hold_input`]).
#[derive(Debug, Default)]
pub(super) struct Held {
	/// Holding.
	pub(super) on:    bool,
	/// Each pane typed into meanwhile, in the order it first was: the bytes
	/// and how many writes (keys, pastes) made them.
	pub(super) panes: Vec<(u64, Vec<u8>, u32)>,
}

impl Held {
	/// Keeps `bytes` written to pane `pane`.
	pub(super) fn keep(&mut self, pane: u64, bytes: &[u8]) {
		match self.panes.iter_mut().find(|(p, ..)| *p == pane) {
			Some((_, kept, keys)) => {
				kept.extend_from_slice(bytes);
				*keys += 1;
			},
			None => self.panes.push((pane, bytes.to_vec(), 1)),
		}
	}
}

/// A remote pane's link: input and sizes go to the daemon, the exit status
/// comes from it.
pub(super) struct PaneLink {
	/// The pane.
	pub(super) pane:   u64,
	/// The connection.
	pub(super) shared: Arc<Shared>,
}

impl Link for PaneLink {
	fn write(&mut self, bytes: &[u8]) {
		{
			let mut session = self.shared.session.lock();
			if session.held.on {
				session.held.keep(self.pane, bytes);
				return;
			}
		}
		self
			.shared
			.send(&Request::Input { pane: self.pane, bytes: Bytes::copy_from_slice(bytes) });
	}

	fn holds_input(&self) -> bool {
		self.shared.session.lock().held.on
	}

	fn refitted(&mut self) {
		self
			.shared
			.panes
			.lock()
			.map
			.entry(self.pane)
			.or_default()
			.strayed = true;
	}

	fn resize(&mut self, cols: u16, rows: u16, width: u16, height: u16) {
		let focused = self.shared.focused();
		let stale = {
			let mut panes = self.shared.panes.lock();
			let state = panes.map.entry(self.pane).or_default();
			state.size = Some((cols, rows, width, height));
			state.sized(cols, rows, focused)
		};
		if focused {
			self
				.shared
				.send(&Request::Resize { pane: self.pane, cols, rows, width, height });
		}
		if stale {
			self
				.shared
				.schedule(|panes, out| panes.pull.refresh(&[self.pane], out));
		}
	}

	fn paste(&mut self, text: &str, flavors: Vec<(String, Vec<u8>)>) {
		self.shared.paste(self.pane, text, flavors);
	}

	fn exit_status(&mut self) -> Option<i32> {
		self
			.shared
			.panes
			.lock()
			.map
			.get(&self.pane)
			.filter(|state| state.pending.is_none())
			.and_then(|state| state.exit)
	}

	fn clear(&mut self) {
		self.shared.send(&Request::Clear { pane: self.pane });
	}

	fn password_input(&self) -> bool {
		self
			.shared
			.panes
			.lock()
			.map
			.get(&self.pane)
			.is_some_and(|state| state.password)
	}

	/// Asks the daemon, which answers with [`Reply::Blob`]s; an older one
	/// would ignore the request, so it is not sent.
	fn want_blobs(&mut self, ids: Vec<String>) {
		if self.shared.level() >= wire::BLOBS_LEVEL {
			tracing::debug!(pane = self.pane, ids = ids.len(), "asking the daemon for blobs");
			self.shared.send(&Request::Blobs { pane: self.pane, ids });
		}
	}

	/// A daemon at [`wire::SURFACE_SIZE_LEVEL`] tells the program's surfaces
	/// the size it gives the program, whichever window's that is.
	fn sizes_surfaces(&self) -> bool {
		self.shared.level() >= wire::SURFACE_SIZE_LEVEL
	}

	/// A daemon at [`wire::CHECKOUT_LEVEL`] tells the program what the
	/// window whose sizes apply says of its checkout: this one's word goes
	/// to it when it changed, and again after a reconnect
	/// ([`Shared::welcomed`]).
	fn tell_checkout(&mut self, shown: bool) -> bool {
		let said = self
			.shared
			.panes
			.lock()
			.map
			.entry(self.pane)
			.or_default()
			.checkout
			.replace(shown);
		if self.shared.level() < wire::CHECKOUT_LEVEL {
			return false;
		}
		if said != Some(shown) {
			self
				.shared
				.send(&Request::Checkout { pane: self.pane, shown });
		}
		true
	}

	/// A daemon at [`wire::SURFACE_SIGHT_LEVEL`] tells the program whether
	/// any window shows its pane; an older one tells nothing, and other
	/// windows may show the pane through it.
	fn sight(&self) -> Sight {
		if self.shared.level() >= wire::SURFACE_SIGHT_LEVEL {
			Sight::FarEnd
		} else {
			Sight::Shared
		}
	}
}
