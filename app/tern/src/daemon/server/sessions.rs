//! Clients' sessions on the daemon's machine: Files trees, screen sharing,
//! git engines, process samplers, profile followers, omp gateway posts and
//! directory listings, each started, fed and ended on a client's behalf.

#[cfg(hosts)]
use std::sync::atomic::AtomicUsize;

use super::*;

/// A connection's sessions on this machine, by session id.
#[derive(Default)]
pub(super) struct Sessions {
	/// Its Files tree sessions by session id.
	pub(super) fs:        HashMap<u64, Tree>,
	/// Its screen sharing sessions by session id.
	#[cfg_attr(
		not(hosts),
		expect(clippy::zero_sized_map_values, reason = "no such session exists in this build")
	)]
	pub(super) screens:   HashMap<u64, Screen>,
	/// Its git sessions' engines by session id.
	#[cfg_attr(
		not(hosts),
		expect(clippy::zero_sized_map_values, reason = "no such session exists in this build")
	)]
	pub(super) gits:      HashMap<u64, GitWorker>,
	/// One checkout reader for the window's visible panes, not a repository
	/// engine (history, refs and diffs) per terminal.
	#[cfg(hosts)]
	summaries:            Option<Box<SummaryWatch>>,
	/// Its process sessions by session id.
	#[cfg_attr(
		not(hosts),
		expect(clippy::zero_sized_map_values, reason = "no such session exists in this build")
	)]
	pub(super) procs:     HashMap<u64, ProcsFeed>,
	/// The recording each of its profile sessions follows, by session id
	/// ([`MAX_PROFILES`] at most).
	pub(super) profiles:  HashMap<u64, crate::daemon::profile::Key>,
	/// Its errands running on threads of their own.
	#[cfg(hosts)]
	pub(super) errands:   Arc<Errands>,
	/// Its git sessions' avatar fetcher, once one asked.
	#[cfg(hosts)]
	pub(super) avatars:   Option<GitAvatars>,
	/// Its omp sessions' posts by session id.
	#[cfg(hosts)]
	pub(super) omps:      HashMap<u64, Arc<OmpPosts>>,
	/// Its notebook sessions by session id.
	#[cfg(hosts)]
	pub(super) notebooks: HashMap<u64, notebooks::Session>,
	/// Its SQLite sessions' feeds ([`sqlite::Feeds`]) by session id.
	pub(super) sqlites:   HashMap<u64, u64>,
	/// Its directory listings' stop flags by listing id ([`Daemon::list`]).
	listings:             HashMap<u64, Arc<AtomicBool>>,
}

impl Sessions {
	/// Ends what the leaving connection's sessions run on this machine:
	/// engines retire, errands and omp posts answer nobody, listings stop.
	pub(super) fn end(&mut self) {
		retire(self.fs.drain().map(|(_, tree)| tree.worker).collect());
		retire(self.screens.drain().map(|(_, screen)| screen).collect());
		retire(self.gits.drain().map(|(_, worker)| worker).collect());
		retire(self.procs.drain().map(|(_, feed)| feed).collect());
		#[cfg(hosts)]
		{
			self.errands.leave();
			self.summaries = None;
			retire(self.avatars.take().into_iter().collect());
			for (_, posts) in self.omps.drain() {
				posts.close();
			}
		}
		for (_, stop) in self.listings.drain() {
			stop.store(true, Ordering::Relaxed);
		}
	}

	/// Stops directory listing `id` ([`Request::CancelList`]).
	pub(super) fn cancel_listing(&mut self, id: u64) {
		if let Some(stop) = self.listings.remove(&id) {
			stop.store(true, Ordering::Relaxed);
		}
	}

	/// Registers directory listing `id`, returning the flag that stops its
	/// thread; finished listings' flags go.
	fn listing(&mut self, id: u64) -> Arc<AtomicBool> {
		// Listings that finished drop their thread's flag.
		self.listings.retain(|_, stop| Arc::strong_count(stop) > 1);
		let stop = Arc::new(AtomicBool::new(false));
		self.listings.insert(id, Arc::clone(&stop));
		stop
	}
}

#[cfg(hosts)]
#[derive(Default)]
struct SummaryWatch {
	id:   u64,
	dirs: Vec<PathBuf>,
	info: crate::gitinfo::GitInfo,
}

#[cfg(hosts)]
impl SummaryWatch {
	fn publish(&self, tx: &Outbox) {
		let summaries = self
			.dirs
			.iter()
			.map(|dir| self.info.get(dir).map(|c| c.summary.clone()))
			.collect();
		send_git(tx, self.id, &crate::daemon::git::GitReply::Summaries(summaries));
	}
}

/// A Files tree session: its engine, and the folders its client named
/// otherwise than this machine does.
pub(super) struct Tree {
	/// The engine.
	worker: Worker,
	/// How the client named them.
	names:  Names,
}

/// The folders a Files tree's client named otherwise than this machine
/// does ([`crate::pathlink::host_path`]: a WSL program's Linux path on
/// Windows, as a Mac showing a WSL pane asks to resolve `/home/me/repo`),
/// each as the client named it by the name this machine gives it. The
/// engine works on this machine's names; its answers about those folders
/// name them as the client did, which is how it matches them to what it
/// asked ([`fs::Event::Resolved`]'s directory, [`fs::Event::Opened`]'s
/// root).
#[derive(Default)]
pub(super) struct Names(HashMap<PathBuf, PathBuf>);

impl Names {
	/// `request` for the engine: the folder a [`fs::Request::Resolve`] or
	/// [`fs::Request::Open`] names by this machine's name for it
	/// (`native`, `None` when the client's is this machine's).
	pub(super) fn ask(
		&mut self,
		request: fs::Request,
		native: impl Fn(&Path) -> Option<PathBuf>,
	) -> fs::Request {
		let mut here = |path: PathBuf| {
			if let Some(native) = native(&path) {
				self.0.insert(native.clone(), path);
				native
			} else {
				// Asked by this machine's name now.
				self.0.remove(&path);
				path
			}
		};
		match request {
			fs::Request::Resolve { dir } => fs::Request::Resolve { dir: here(dir) },
			fs::Request::Open { root, opts } => fs::Request::Open { root: here(root), opts },
			other => other,
		}
	}

	/// `event` as the client reads it: a folder it asked about by another
	/// name, by its name.
	pub(super) fn answer(&mut self, mut event: fs::Event) -> fs::Event {
		if let fs::Event::Resolved { dir: path, .. } | fs::Event::Opened { root: path, .. } =
			&mut event
			&& let Some(asked) = self.0.remove(path)
		{
			*path = asked;
		}
		event
	}
}

/// Whether a session table capped at `max` has room for session `id`: it is
/// open already, or fewer than `max` are.
fn room<V>(sessions: &HashMap<u64, V>, id: u64, max: usize) -> bool {
	sessions.len() < max || sessions.contains_key(&id)
}

#[cfg(not(hosts))]
pub(super) use mobile::{GitWorker, ProcsFeed, Screen};

/// Most Files tree sessions one client may keep open.
pub(super) const MAX_TREES: usize = 8;

/// Most screen sharing sessions one client may keep open.
pub(super) const MAX_SCREENS: usize = 4;

/// Most git sessions (repository engines) one client may keep open.
#[cfg(hosts)]
pub(super) const MAX_GITS: usize = 32;

/// Most profile sessions (recordings followed) one client may keep open.
pub(super) const MAX_PROFILES: usize = 16;

/// Most process sessions (samplers) one client may keep open.
#[cfg(hosts)]
pub(super) const MAX_PROCS: usize = 4;

/// Most omp gateway posts one client may have in flight, across its omp
/// sessions (AI staging fans out 16 at once).
#[cfg(hosts)]
pub(super) const MAX_OMP_POSTS: usize = 64;

/// Most `omp usage` runs one client may have going: each is a process.
#[cfg(hosts)]
pub(super) const MAX_OMP_USAGES: usize = 2;

/// A client's process session: the sampler, and the last sample sent.
#[cfg(hosts)]
pub(super) struct ProcsFeed {
	/// The sampler thread.
	pub(super) sampler: Sampler,
	/// The number of the last sample the client got.
	pub(super) sent:    u64,
}

/// What a process session samples: the machine's processes
/// ([`crate::daemon::procs::ProcsRequest::Run`]), its vital signs
/// ([`crate::daemon::procs::ProcsRequest::Vitals`]) or what panes' processes
/// use ([`crate::daemon::procs::ProcsRequest::Load`]).
///
/// The process table comes from the daemon's one sampler of this machine
/// ([`stencil_procs::Hub::shared`]), which its browser views of task-manager
/// blocks lease too: each session holds a lease, and the sampler runs at the
/// shortest interval a lease in sight asks for.
#[cfg(hosts)]
pub(super) enum Sampler {
	/// The process table.
	Procs(stencil_procs::Lease),
	/// The meters.
	Vitals(stencil_procs::VitalsMonitor),
	/// The process table, summed per pane.
	Load {
		/// The process table.
		lease: stencil_procs::Lease,
		/// The panes measured.
		panes: Vec<u64>,
	},
}

#[cfg(hosts)]
impl Sampler {
	/// Samples every `every` while `on`, else pauses.
	pub(super) fn run(&self, on: bool, every: Duration) {
		match self {
			Self::Procs(lease) | Self::Load { lease, .. } => {
				if let Err(error) = lease.run(on, every) {
					tracing::warn!(%error, "cannot start the process sampler");
				}
			},
			Self::Vitals(monitor) => {
				monitor.set_interval(every);
				monitor.set_paused(!on);
			},
		}
	}

	/// Samples at once, also while paused.
	pub(super) fn refresh(&self) {
		match self {
			Self::Procs(lease) | Self::Load { lease, .. } => lease.refresh(),
			Self::Vitals(monitor) => monitor.refresh(),
		}
	}
}

/// A git session's engine (one repository's git thread).
#[cfg(hosts)]
pub(super) type GitWorker = stencil_git::worker::Worker;

/// A screen sharing session the daemon hosts.
#[cfg(hosts)]
pub(super) type Screen = stencil_screen::Server;

/// Entries per [`Reply::Dir`] of a children listing.
pub(super) const DIR_BATCH: usize = 1024;

/// The listing thread: `root`'s children or tree to `tx` as
/// [`Reply::Dir`] batches, until done or `stop`.
pub(super) fn list(
	id: u64,
	root: &Path,
	depth: Depth,
	dirs_only: bool,
	stop: &AtomicBool,
	tx: &Outbox,
) {
	let name = root.to_string_lossy().into_owned();
	let send = |entries: Vec<browse::Entry>, done: bool, error: Option<String>| {
		queue(tx, &Reply::Dir { id, root: name.clone(), entries, done, error })
	};
	match std::fs::metadata(root) {
		Ok(meta) if meta.is_dir() => {},
		Ok(_) => {
			send(Vec::new(), true, Some(String::from("not a directory")));
			return;
		},
		Err(error) => {
			send(Vec::new(), true, Some(error.to_string()));
			return;
		},
	}
	match depth {
		Depth::Children { hidden } => {
			let mut entries = browse::children(root, dirs_only, hidden);
			while entries.len() > DIR_BATCH {
				let rest = entries.split_off(DIR_BATCH);
				if stop.load(Ordering::Relaxed) || !send(entries, false, None) {
					return;
				}
				entries = rest;
			}
			send(entries, true, None);
		},
		Depth::Tree => {
			let walk = Walk::start(root.to_path_buf(), dirs_only, stencil_thread::Wake::Noop);
			while let Some(batch) = walk.recv() {
				if stop.load(Ordering::Relaxed) {
					return;
				}
				let sent = match batch {
					Batch::Entries(entries) => send(entries, false, None),
					Batch::Done => {
						send(Vec::new(), true, None);
						return;
					},
				};
				if !sent {
					return;
				}
			}
		},
	}
}

/// Sends process session `id`'s reply (`crate::daemon::procs::ProcsReply` JSON)
/// on a client's frame queue.
pub(super) fn send_procs(tx: &Outbox, id: u64, json: serde_json::Result<String>) {
	match json {
		Ok(json) => {
			queue(tx, &Reply::Procs { id, json });
		},
		Err(error) => tracing::warn!(id, %error, "cannot encode a process reply"),
	}
}

/// Sends profile session `id`'s `reply` on a client's frame queue.
pub(super) fn send_profile(tx: &Outbox, id: u64, reply: &crate::daemon::profile::ProfileReply) {
	match serde_json::to_string(reply) {
		Ok(json) => {
			queue(tx, &Reply::Profile { id, json });
		},
		Err(error) => tracing::warn!(id, %error, "cannot encode a profile reply"),
	}
}

/// Sends omp session `id`'s `reply` on a client's frame queue (from the
/// loop or a post's thread).
pub(super) fn send_omp(tx: &Outbox, id: u64, reply: &crate::daemon::omp::OmpReply) {
	match serde_json::to_string(reply) {
		Ok(json) => {
			queue(tx, &Reply::Omp { id, json });
		},
		Err(error) => tracing::warn!(id, %error, "cannot encode an omp reply"),
	}
}

/// Sends git session `id`'s `reply` on a client's frame queue (from the
/// loop or a thread of its own).
#[cfg(hosts)]
pub(super) fn send_git(tx: &Outbox, id: u64, reply: &crate::daemon::git::GitReply) {
	if let Some(json) = git_json(id, reply, GIT_REPLY_MAX) {
		queue(tx, &Reply::Git { id, json });
	}
}

/// The most JSON one git reply carries: well inside a frame
/// ([`wire::MAX_FRAME`]), which a remote link refuses to pass whole.
#[cfg(hosts)]
pub(super) const GIT_REPLY_MAX: usize = wire::MAX_FRAME / 4;

/// `reply` as JSON of at most `max` bytes: a larger event is answered in
/// its place with a failure under its ticket (`Event::Done` failing for an
/// operation), so its asker stops waiting and the link stays up.
#[cfg(hosts)]
pub(super) fn git_json(
	id: u64,
	reply: &crate::daemon::git::GitReply,
	max: usize,
) -> Option<String> {
	use stencil_git::worker::Event;

	use crate::daemon::git::GitReply;

	let json = serde_json::to_string(reply)
		.inspect_err(|error| tracing::warn!(id, %error, "cannot encode a git reply"))
		.ok()?;
	if json.len() <= max {
		return Some(json);
	}
	let GitReply::Event { ticket, event } = reply else {
		tracing::warn!(id, bytes = json.len(), "git reply too large to send");
		return None;
	};
	tracing::warn!(id, ticket, bytes = json.len(), "git result too large to send");
	let error = String::from("The result is too large to send from the host");
	let event = match event {
		Event::Done { op, .. } => Event::Done { op: op.clone(), result: Err(error) },
		Event::Diff(_) | Event::DiffStream(_) => Event::Failed { what: "diff".into(), error },
		Event::File(_) => Event::Failed { what: "file".into(), error },
		Event::WholeSides(_) => Event::Failed { what: "whole sides".into(), error },
		Event::Snapshot(_) => Event::Failed { what: "snapshot".into(), error },
		Event::StageUnits(_) => {
			Event::StageUnits(Err(String::from("Too many changes to judge at once")))
		},
		Event::Blob { spec, .. } => {
			Event::Blob { spec: spec.clone(), blob: stencil_git::asset::Blob::Failed(error) }
		},
		_ => Event::Failed { what: "result".into(), error },
	};
	serde_json::to_string(&GitReply::Event { ticket: *ticket, event }).ok()
}

/// A connection's errands on threads of their own (repository finds,
/// clones and inits, omp posts): capped per kind, and answering nobody once
/// the connection went.
#[cfg(hosts)]
#[derive(Debug, Default)]
pub(super) struct Errands {
	/// Repository finds running ([`MAX_GIT_FINDS`] at most).
	finds:   AtomicUsize,
	/// Clones and inits running ([`MAX_GIT_CREATES`] at most).
	creates: AtomicUsize,
	/// Omp posts in flight, across its omp sessions ([`MAX_OMP_POSTS`] at
	/// most).
	posts:   AtomicUsize,
	/// `omp usage` runs ([`MAX_OMP_USAGES`] at most).
	usages:  AtomicUsize,
	/// The connection went: errands still running answer nobody.
	gone:    AtomicBool,
}

/// A kind of errand, each capped on its own.
#[cfg(hosts)]
#[derive(Clone, Copy, Debug)]
pub(super) enum Errand {
	/// A repository find.
	Find,
	/// A clone or init.
	Create,
	/// An omp post.
	Post,
	/// An `omp usage` run.
	Usage,
}

#[cfg(hosts)]
impl Errands {
	/// The count of `errand`s running and the most that may.
	const fn count(&self, errand: Errand) -> (&AtomicUsize, usize) {
		match errand {
			Errand::Find => (&self.finds, MAX_GIT_FINDS),
			Errand::Create => (&self.creates, MAX_GIT_CREATES),
			Errand::Post => (&self.posts, MAX_OMP_POSTS),
			Errand::Usage => (&self.usages, MAX_OMP_USAGES),
		}
	}

	/// Starts an `errand`, unless as many as its kind allows run already.
	pub(super) fn start(self: &Arc<Self>, errand: Errand) -> Option<Running> {
		let (count, max) = self.count(errand);
		if count.fetch_add(1, Ordering::AcqRel) >= max {
			count.fetch_sub(1, Ordering::AcqRel);
			return None;
		}
		Some(Running { errands: Arc::clone(self), errand })
	}

	/// The connection went: errands still running answer nobody.
	fn leave(&self) {
		self.gone.store(true, Ordering::Relaxed);
	}
}

/// An errand running, counted against its connection's cap until dropped.
#[cfg(hosts)]
pub(super) struct Running {
	/// Its connection's errands.
	errands: Arc<Errands>,
	/// Its kind.
	errand:  Errand,
}

#[cfg(hosts)]
impl Running {
	/// Ends the errand: whether its connection is still there to answer.
	fn end(self) -> bool {
		let answers = !self.errands.gone.load(Ordering::Relaxed);
		drop(self);
		answers
	}
}

#[cfg(hosts)]
impl Drop for Running {
	/// Frees the errand's place under its kind's cap.
	fn drop(&mut self) {
		self
			.errands
			.count(self.errand)
			.0
			.fetch_sub(1, Ordering::AcqRel);
	}
}

/// Most repository finds one client may have running at once.
#[cfg(hosts)]
pub(super) const MAX_GIT_FINDS: usize = 8;

/// Most clones and inits one client may have running at once.
#[cfg(hosts)]
pub(super) const MAX_GIT_CREATES: usize = 2;

/// Most distinct avatars one client may ask for; more are dropped.
#[cfg(hosts)]
pub(super) const MAX_GIT_AVATARS: usize = 4096;

/// Creates the repository `how` says for client `client`'s git session `id`
/// on a thread of its own (at most [`MAX_GIT_CREATES`] at once), then
/// answers the new worktree's root ([`crate::daemon::git::GitReply::Created`]).
#[cfg(hosts)]
pub(super) fn git_create(
	client: &Client,
	id: u64,
	how: crate::daemon::git::Create,
	config: stencil_git::GitConfig,
) {
	use stencil_files::proto::path_string;

	use crate::daemon::git::{Create, GitReply};

	let Some(running) = client.sessions.errands.start(Errand::Create) else {
		let reply =
			GitReply::Created(Err(String::from("Too many repositories being created at once")));
		send_git(&client.conn.tx, id, &reply);
		return;
	};
	// Paths are the host's: `~` is its user's home.
	let home = |path: &str| path_string(&crate::files::hub::expand_home(path));
	let how = match how {
		Create::Init { dir, branch } => Create::Init { dir: home(&dir), branch },
		Create::Clone { url, dest } => Create::Clone { url, dest: home(&dest) },
	};
	let tx = client.conn.tx.clone();
	let made = stencil_thread::Builder::new("tern-daemon-git-create", stencil_thread::Qos::User)
		.spawn(move || {
			let created = stencil_git::repos::Create::from(how)
				.run(&config)
				.map(|root| path_string(&root));
			tracing::info!(id, created = created.is_ok(), "repository creation finished");
			if running.end() {
				send_git(&tx, id, &GitReply::Created(created));
			}
		});
	// A thread that never started dropped its errand.
	if let Err(error) = made {
		send_git(&client.conn.tx, id, &GitReply::Created(Err(error.to_string())));
	}
}

/// A client's avatar fetcher ([`crate::daemon::git::GitRequest::Avatar`]):
/// cached under Tern's cache directory, as the engines' snapshots are; each
/// resolved picture nudges the loop ([`Note::GitAvatars`]).
#[cfg(hosts)]
pub(super) struct GitAvatars {
	/// The fetcher.
	pub(super) fetcher: stencil_git::avatars::Avatars,
	/// The git session that last asked for each email (its answer goes
	/// there), at most [`MAX_GIT_AVATARS`] emails.
	pub(super) asked:   HashMap<String, u64>,
}

#[cfg(hosts)]
impl GitAvatars {
	/// Starts client `client`'s fetcher, nudging the loop through `notes`.
	pub(super) fn new(client: u64, notes: Arc<Notes>) -> Self {
		let cache = stencil_os::user::Env::current()
			.cache_dir("Tern")
			.map(|dir| dir.join("git"));
		let wake = stencil_thread::Wake::new(move || {
			notes.send(Note::GitAvatars { client });
		});
		Self { fetcher: stencil_git::avatars::Avatars::new(cache, wake), asked: HashMap::new() }
	}

	/// Asks for `email`'s avatar for git session `id`, unless the client
	/// asked for too many already.
	pub(super) fn ask(&mut self, id: u64, email: String, github: Option<(String, String)>) {
		if !self.asked.contains_key(&email) && self.asked.len() >= MAX_GIT_AVATARS {
			tracing::debug!(id, "too many avatars asked for: one dropped");
			return;
		}
		self.fetcher.request(&email, github);
		self.asked.insert(email, id);
	}
}

/// An omp session's posts in flight ([`Daemon::omp_request`]).
#[cfg(hosts)]
#[derive(Debug, Default)]
pub(super) struct OmpPosts {
	/// Tickets in flight, each with whether it was cancelled (its answer is
	/// dropped).
	pub(super) tickets: parking_lot::Mutex<HashMap<u64, bool>>,
	/// The session closed or its client went: answers go nowhere.
	closed:             AtomicBool,
}

#[cfg(hosts)]
impl OmpPosts {
	/// Ends post `ticket`: whether its answer goes out (it was not
	/// cancelled and the session is open).
	fn answers(&self, ticket: u64) -> bool {
		let cancelled = self.tickets.lock().remove(&ticket) != Some(false);
		!cancelled && !self.closed.load(Ordering::Relaxed)
	}

	/// Closes the session: answers still in flight go nowhere.
	fn close(&self) {
		self.closed.store(true, Ordering::Relaxed);
	}
}

/// Drops session engines (Files tree workers, screen sharing sessions) on
/// a thread of their own: each joins its threads, and a folder read or a
/// capture stopping must not hold up the loop (whose notes the engines'
/// wakes feed).
pub(super) fn retire<T: Send + 'static>(engines: Vec<T>) {
	if engines.is_empty() {
		return;
	}
	let _ = stencil_thread::Builder::new("tern-daemon-close", stencil_thread::Qos::Background)
		.spawn(move || drop(engines));
}

impl Daemon {
	/// Hands client `from`'s Files tree session `id` a request, starting the
	/// session's engine on the first (at most [`MAX_TREES`] per client: more
	/// are refused as a failed open); [`fs::Request::Close`] ends it.
	pub(super) fn fs_request(&mut self, from: u64, id: u64, request: fs::Request) {
		let Some(client) = self.clients.get_mut(&from) else {
			return;
		};
		if request == fs::Request::Close {
			retire(client.sessions.fs.remove(&id).into_iter().collect());
			return;
		}
		if !client.sessions.fs.contains_key(&id) {
			let started = if room(&client.sessions.fs, id, MAX_TREES) {
				// The engine's threads only nudge the loop, which forwards
				// what they queued ([`Daemon::fs_events`]).
				let notes = Arc::clone(&self.notes);
				let wake = stencil_thread::Wake::new(move || {
					let _ = notes.send(Note::Fs { client: from, id });
				});
				let config = stencil_files::worker::Config {
					quiet: crate::filetree::quiet_dirs(),
					..Default::default()
				};
				Worker::start(config, wake).map_err(|e| e.to_string())
			} else {
				Err(String::from("Too many file trees open"))
			};
			match started {
				Ok(worker) => {
					client
						.sessions
						.fs
						.insert(id, Tree { worker, names: Names::default() });
				},
				Err(error) => {
					let root = match request {
						fs::Request::Open { root, .. } => root,
						_ => PathBuf::new(),
					};
					let event = fs::Event::Opened { root, repo: None, error: Some(error) };
					queue(&client.conn.tx, &Reply::Fs { id, event });
					return;
				},
			}
		}
		if let Some(tree) = client.sessions.fs.get_mut(&id) {
			let request = tree.names.ask(request, crate::pathlink::host_path);
			tree.worker.send(request);
		}
	}

	/// Sends client `client` what its Files tree session `id` queued.
	pub(super) fn fs_events(&mut self, client: u64, id: u64) {
		let Some(c) = self.clients.get_mut(&client) else {
			return;
		};
		let Some(tree) = c.sessions.fs.get_mut(&id) else {
			return;
		};
		while let Some(event) = tree.worker.try_recv() {
			queue(&c.conn.tx, &Reply::Fs { id, event: tree.names.answer(event) });
		}
	}

	/// Hands client `from`'s profile session `id` a request
	/// ([`crate::daemon::profile::ProfileRequest`] JSON): `Record` starts a
	/// recording in the daemon's table (or follows the one under its key),
	/// `Watch` follows one, `Stop` and `Cancel` act on the one the session
	/// follows, `Close` stops following it. At most [`MAX_PROFILES`]
	/// sessions per client.
	pub(super) fn profile_request(&mut self, from: u64, id: u64, json: &str) {
		use crate::daemon::profile::{ProfileReply, ProfileRequest};

		let request = match serde_json::from_str::<ProfileRequest>(json) {
			Ok(request) => request,
			Err(error) => {
				tracing::warn!(from, id, %error, "malformed profile request");
				return;
			},
		};
		let Some(client) = self.clients.get_mut(&from) else {
			return;
		};
		let watcher = (from, id);
		let sends = match request {
			ProfileRequest::Record { key, .. } | ProfileRequest::Watch { key } => {
				if !room(&client.sessions.profiles, id, MAX_PROFILES) {
					let why = String::from("Too many profiles followed at once");
					send_profile(&client.conn.tx, id, &ProfileReply::Refused(why));
					return;
				}
				if let Some(old) = client.sessions.profiles.insert(id, key)
					&& old != key
				{
					self.recordings.close(watcher, old);
				}
				let sends = match request {
					ProfileRequest::Record { key, pid, process, secs, forget } => {
						let notes = Arc::clone(&self.notes);
						let wake = stencil_thread::Wake::new(move || {
							let _ = notes.send(Note::Profile(key));
						});
						self
							.recordings
							.record(watcher, key, pid, &process, secs, forget.as_deref(), wake)
					},
					_ => self.recordings.watch(watcher, key),
				};
				// A session the daemon follows nothing for keeps no entry.
				if sends.iter().any(|(w, reply)| {
					*w == watcher && matches!(reply, ProfileReply::Unknown | ProfileReply::Refused(_))
				}) {
					client.sessions.profiles.remove(&id);
				}
				sends
			},
			ProfileRequest::Stop => match client.sessions.profiles.get(&id) {
				Some(&key) => self.recordings.stop(key),
				None => Vec::new(),
			},
			ProfileRequest::Cancel => match client.sessions.profiles.remove(&id) {
				Some(key) => self.recordings.cancel(key),
				None => Vec::new(),
			},
			ProfileRequest::Close => {
				if let Some(key) = client.sessions.profiles.remove(&id) {
					self.recordings.close(watcher, key);
				}
				Vec::new()
			},
		};
		self.send_profiles(sends);
	}

	/// Sends each profile session its reply.
	pub(super) fn send_profiles(&self, sends: recordings::Sends) {
		for ((client, id), reply) in sends {
			if let Some(c) = self.clients.get(&client) {
				send_profile(&c.conn.tx, id, &reply);
			}
		}
	}

	/// Hands client `from`'s screen sharing session `id` a request:
	/// [`screen::Request::Open`] starts the session where this machine can
	/// host one (at most [`MAX_SCREENS`] per client: more are refused with
	/// [`screen::Event::Failed`]), [`screen::Request::Close`] ends it, and
	/// anything else for a session that is not open is dropped. The session
	/// shares the graphical session a window on this machine named
	/// ([`Daemon::screen_ask`]), else the daemon's own.
	pub(super) fn screen_request(&mut self, from: u64, id: u64, request: screen::Request) {
		let Some(client) = self.clients.get_mut(&from) else {
			return;
		};
		let request = Self::screen_ask(client.conn.kind, request);
		if matches!(request, screen::Request::Close) {
			retire(client.sessions.screens.remove(&id).into_iter().collect());
			return;
		}
		if !client.sessions.screens.contains_key(&id) {
			if !matches!(request, screen::Request::Open(_)) {
				return;
			}
			let started = if !room(&client.sessions.screens, id, MAX_SCREENS) {
				Err(Failure::new(FailureKind::Other, "Too many screens open"))
			} else if stencil_screen::SUPPORTED {
				// The session's threads only nudge the loop, which forwards
				// what they queued ([`Daemon::screen_events`]).
				let notes = Arc::clone(&self.notes);
				let wake = stencil_thread::Wake::new(move || {
					let _ = notes.send(Note::Screen { client: from, id });
				});
				Screen::start(wake).map_err(|e| Failure::new(FailureKind::Other, e.to_string()))
			} else {
				Err(Failure::new(FailureKind::Unsupported, "This machine cannot share its screen"))
			};
			match started {
				Ok(session) => {
					tracing::debug!(client = from, "daemon screen session opened");
					client.sessions.screens.insert(id, session);
				},
				Err(failure) => {
					let event = screen::Event::Failed(failure);
					queue(&client.conn.tx, &Reply::Screen { id, event });
					return;
				},
			}
		}
		if let Some(session) = client.sessions.screens.get(&id) {
			session.send(request);
		}
	}

	/// `request` as a client of `kind` may ask it. A client on this machine
	/// names the graphical session to share ([`screen::Open::session`]: the
	/// daemon's own environment has none when it started before the
	/// compositor); one on another machine ([`ClientKind::Remote`]) is in no
	/// session here, so what it names is dropped.
	pub(super) fn screen_ask(kind: ClientKind, request: screen::Request) -> screen::Request {
		match request {
			screen::Request::Open(open) if kind == ClientKind::Remote => {
				screen::Request::Open(screen::Open { session: None, ..open })
			},
			request => request,
		}
	}

	/// Sends client `client` what its screen sharing session `id` queued.
	pub(super) fn screen_events(&self, client: u64, id: u64) {
		let Some(c) = self.clients.get(&client) else {
			return;
		};
		let Some(session) = c.sessions.screens.get(&id) else {
			return;
		};
		while let Some(event) = session.try_recv() {
			queue(&c.conn.tx, &Reply::Screen { id, event });
		}
	}

	/// Lists `path` for window `from` on a thread of its own, the batches
	/// going straight to the window's writer.
	pub(super) fn list(&mut self, from: u64, id: u64, path: &str, depth: Depth, dirs_only: bool) {
		let Some(client) = self.clients.get_mut(&from) else {
			return;
		};
		let stop = client.sessions.listing(id);
		let tx = client.conn.tx.clone();
		let root = expand_home(path);
		if let Err(error) =
			stencil_thread::Builder::new("tern-daemon-list", stencil_thread::Qos::User)
				.spawn(move || list(id, &root, depth, dirs_only, &stop, &tx))
		{
			tracing::error!(id, error = %error, "cannot start daemon directory listing");
		}
	}
}

#[cfg(hosts)]
impl Daemon {
	/// Hands client `from`'s git session `id` a request
	/// ([`crate::daemon::git::GitRequest`] JSON): `Find` answers from a thread
	/// of its own, `Open` starts (or replaces) the session's engine (at most
	/// [`MAX_GITS`] per client: more fail under the open's ticket), `Job`
	/// goes to the engine and `Close` ends it; `Create` makes a repository
	/// on a thread of its own ([`git_create`]) and `Avatar` asks the
	/// client's avatar fetcher ([`GitAvatars`]).
	pub(super) fn git_request(&mut self, from: u64, id: u64, json: &str) {
		use stencil_files::proto::path_string;
		use stencil_git::{
			Repo,
			worker::{Event as GitEvent, Job},
		};

		use crate::daemon::git::{GitReply, GitRequest};

		let request = match serde_json::from_str::<GitRequest>(json) {
			Ok(request) => request,
			Err(error) => {
				tracing::warn!(from, id, %error, "malformed git request");
				return;
			},
		};
		let Some(client) = self.clients.get_mut(&from) else {
			return;
		};
		match request {
			GitRequest::Watch(dirs) => {
				if client.conn.version < wire::GIT_SUMMARY_LEVEL {
					return;
				}
				if dirs.is_empty() {
					client.sessions.summaries = None;
					return;
				}
				let watch = client.sessions.summaries.get_or_insert_with(|| {
					let mut watch = Box::<SummaryWatch>::default();
					let notes = Arc::clone(&self.notes);
					watch.info.start(stencil_thread::Wake::new(move || {
						// Engine ids start at one. The watch spans changes of request
						// id.
						notes.send(Note::Git { client: from, id: 0 });
					}));
					watch
				});
				watch.id = id;
				watch.dirs = dirs
					.into_iter()
					.map(|dir| {
						crate::pathlink::host_path(Path::new(&dir)).unwrap_or_else(|| PathBuf::from(dir))
					})
					.collect();
				watch.info.watch(watch.dirs.clone());
				// A recently hidden directory may already be cached; the
				// worker only wakes us for new results.
				if watch.dirs.iter().any(|dir| watch.info.has_read(dir)) {
					watch.publish(&client.conn.tx);
				}
			},
			GitRequest::Find { dir, config } => {
				let Some(running) = client.sessions.errands.start(Errand::Find) else {
					let reply =
						GitReply::Found(Err(String::from("Too many repository lookups at once")));
					send_git(&client.conn.tx, id, &reply);
					return;
				};
				let tx = client.conn.tx.clone();
				let found =
					stencil_thread::Builder::new("tern-daemon-git-find", stencil_thread::Qos::User)
						.spawn(move || {
							let dir = crate::pathlink::host_path(Path::new(&dir))
								.unwrap_or_else(|| PathBuf::from(dir));
							let found =
								stencil_git::discover(&dir, &config).map(|root| path_string(&root));
							if running.end() {
								send_git(&tx, id, &GitReply::Found(found));
							}
						});
				// A thread that never started dropped its errand.
				if let Err(error) = found {
					let reply = GitReply::Found(Err(error.to_string()));
					send_git(&client.conn.tx, id, &reply);
				}
			},
			GitRequest::Open { root, config, ticket, limit } => {
				if !room(&client.sessions.gits, id, MAX_GITS) {
					let event = GitEvent::Failed {
						what:  "repository".into(),
						error: String::from("Too many repositories open"),
					};
					send_git(&client.conn.tx, id, &GitReply::Event { ticket, event });
					return;
				}
				// The engine's thread only nudges the loop, which forwards
				// what it queued ([`Daemon::git_events`]).
				let notes = Arc::clone(&self.notes);
				let wake = stencil_thread::Wake::new(move || {
					notes.send(Note::Git { client: from, id });
				});
				let cache = stencil_os::user::Env::current()
					.cache_dir("Tern")
					.map(|dir| dir.join("git"));
				let repo = Repo { root: PathBuf::from(root), config };
				let worker = GitWorker::spawn(repo, cache, limit, wake);
				worker.submit_with(ticket, Job::Open);
				retire(
					client
						.sessions
						.gits
						.insert(id, worker)
						.into_iter()
						.collect(),
				);
			},
			GitRequest::Job { ticket, job } => {
				if let Some(worker) = client.sessions.gits.get(&id) {
					worker.submit_with(ticket, job);
				}
			},
			GitRequest::Close => retire(client.sessions.gits.remove(&id).into_iter().collect()),
			GitRequest::Create { how, config } => git_create(client, id, how, config),
			GitRequest::Avatar { email, github } => {
				let notes = Arc::clone(&self.notes);
				client
					.sessions
					.avatars
					.get_or_insert_with(|| GitAvatars::new(from, notes))
					.ask(id, email, github);
			},
		}
	}

	/// Sends client `client` the avatars its fetcher resolved, each under
	/// the git session that last asked for it.
	pub(super) fn git_avatars(&self, client: u64) {
		let Some(c) = self.clients.get(&client) else {
			return;
		};
		let Some(avatars) = &c.sessions.avatars else {
			return;
		};
		for (email, avatar) in avatars.fetcher.drain() {
			let id = avatars.asked.get(&email).copied().unwrap_or_default();
			send_git(&c.conn.tx, id, &crate::daemon::git::GitReply::Avatar { email, avatar });
		}
	}

	/// Sends client `client` what its git session `id` queued.
	pub(super) fn git_events(&mut self, client: u64, id: u64) {
		let Some(c) = self.clients.get_mut(&client) else {
			return;
		};
		if id == 0
			&& let Some(watch) = &mut c.sessions.summaries
			&& watch.info.poll()
		{
			watch.publish(&c.conn.tx);
		}
		let Some(worker) = c.sessions.gits.get(&id) else {
			return;
		};
		for (ticket, event) in worker.drain() {
			send_git(&c.conn.tx, id, &crate::daemon::git::GitReply::Event { ticket, event });
		}
	}

	/// Hands client `from`'s process session `id` a request
	/// ([`crate::daemon::procs::ProcsRequest`] JSON): the first `Run`
	/// (processes), `Vitals` (meters) or `Load` (panes' processes) that
	/// samples starts the session's sampler (at most [`MAX_PROCS`] per client:
	/// more fail), later ones set its interval or pause it (and a `Load` its
	/// panes), `Refresh` samples at once, `Signal` signals processes on this
	/// machine and answers how it went, and `Close` ends the session.
	pub(super) fn procs_request(&mut self, from: u64, id: u64, json: &str) {
		use crate::daemon::procs::{ProcsReply, ProcsRequest, Refusal};

		let request = match serde_json::from_str::<ProcsRequest>(json) {
			Ok(request) => request,
			Err(error) => {
				tracing::warn!(from, id, %error, "malformed process request");
				return;
			},
		};
		let Some(client) = self.clients.get_mut(&from) else {
			return;
		};
		match request {
			ProcsRequest::Run { on, every_ms }
			| ProcsRequest::Vitals { on, every_ms }
			| ProcsRequest::Load { on, every_ms, .. } => {
				let every = Duration::from_millis(every_ms.max(100));
				if let Some(feed) = client.sessions.procs.get_mut(&id) {
					if let (Sampler::Load { panes, .. }, ProcsRequest::Load { panes: asked, .. }) =
						(&mut feed.sampler, request)
					{
						*panes = asked;
					}
					feed.sampler.run(on, every);
					return;
				}
				if !on {
					return;
				}
				if !room(&client.sessions.procs, id, MAX_PROCS) {
					let reply = ProcsReply::Failed(String::from("Too many process lists open"));
					send_procs(&client.conn.tx, id, serde_json::to_string(&reply));
					return;
				}
				// The sampler only nudges the loop, which sends its newest
				// sample ([`Daemon::procs_events`]).
				let notes = Arc::clone(&self.notes);
				let wake = stencil_thread::Wake::new(move || {
					notes.send(Note::Procs { client: from, id });
				});
				let lease = |wake| {
					let lease = stencil_procs::Hub::shared().lease(wake);
					lease.run(true, every).map(|()| lease)
				};
				let started = match request {
					ProcsRequest::Vitals { .. } => {
						stencil_procs::VitalsMonitor::start(every, wake).map(Sampler::Vitals)
					},
					ProcsRequest::Load { panes, .. } => {
						lease(wake).map(|lease| Sampler::Load { lease, panes })
					},
					_ => lease(wake).map(Sampler::Procs),
				};
				let sampler = match started {
					Ok(sampler) => sampler,
					Err(error) => {
						tracing::warn!(client = from, id, %error, "cannot start a process sampler");
						let reply =
							ProcsReply::Failed(format!("Cannot start the process sampler: {error}"));
						send_procs(&client.conn.tx, id, serde_json::to_string(&reply));
						return;
					},
				};
				tracing::debug!(client = from, id, every_ms, "daemon process session opened");
				client
					.sessions
					.procs
					.insert(id, ProcsFeed { sampler, sent: 0 });
			},
			ProcsRequest::Refresh => {
				if let Some(feed) = client.sessions.procs.get(&id) {
					feed.sampler.refresh();
				}
			},
			ProcsRequest::Signal { signal, targets, born } => {
				let results = targets
					.into_iter()
					.enumerate()
					.map(|(i, (pid, name))| {
						let who = stencil_procs::Identity {
							pid,
							born: born.get(i).copied().unwrap_or_default(),
						};
						let refusal = stencil_procs::signal_exact(who, signal)
							.err()
							.map(|error| Refusal::from(&error));
						(pid, name, refusal)
					})
					.collect();
				let reply = ProcsReply::Signaled { signal, results };
				send_procs(&client.conn.tx, id, serde_json::to_string(&reply));
				if let Some(feed) = client.sessions.procs.get(&id) {
					feed.sampler.refresh();
				}
			},
			ProcsRequest::Close => retire(client.sessions.procs.remove(&id).into_iter().collect()),
		}
	}

	/// Sends client `client` the newest sample of its process session `id`
	/// when it has not had it yet (a `Load` session's summed per pane, by
	/// each pane's program: [`crate::daemon::procs::load`]).
	pub(super) fn procs_events(&mut self, client: u64, id: u64) {
		let Some(c) = self.clients.get_mut(&client) else {
			return;
		};
		let Some(feed) = c.sessions.procs.get_mut(&id) else {
			return;
		};
		let json = match &feed.sampler {
			Sampler::Procs(lease) => {
				let Some(snapshot) = lease.latest().filter(|s| s.seq > feed.sent) else {
					return;
				};
				feed.sent = snapshot.seq;
				crate::daemon::procs::sample_json(&snapshot)
			},
			Sampler::Vitals(monitor) => {
				let Some(vitals) = monitor.latest().filter(|v| v.seq > feed.sent) else {
					return;
				};
				feed.sent = vitals.seq;
				serde_json::to_string(&crate::daemon::procs::ProcsReply::Vitals(vitals))
			},
			Sampler::Load { lease, panes } => {
				let Some(snapshot) = lease.latest().filter(|s| s.seq > feed.sent) else {
					return;
				};
				feed.sent = snapshot.seq;
				let roots: Vec<(u64, u32)> = panes
					.iter()
					.filter_map(|&pane| {
						let p = self.panes.get(&pane).filter(|p| p.exited.is_none())?;
						Some((pane, p.term.child_pid()?))
					})
					.collect();
				let load = crate::daemon::procs::load(&snapshot, &roots);
				serde_json::to_string(&crate::daemon::procs::ProcsReply::Load(load))
			},
		};
		send_procs(&c.conn.tx, id, json);
	}

	/// Hands client `from`'s omp session `id` a request
	/// ([`crate::daemon::omp::OmpRequest`] JSON): `Post` goes to the daemon's
	/// shared omp gateway on a thread of its own, which answers under its ticket
	/// (at most [`MAX_OMP_POSTS`] in flight per client: more are refused),
	/// `Usage` runs `omp usage --json` the same way ([`MAX_OMP_USAGES`]),
	/// `Cancel` drops a ticket's answer and `Close` drops every answer the
	/// session has in flight.
	pub(super) fn omp_request(&mut self, from: u64, id: u64, json: &str) {
		use crate::daemon::omp::{OmpFailure, OmpRequest};

		let request = match serde_json::from_str::<OmpRequest>(json) {
			Ok(request) => request,
			Err(error) => {
				tracing::warn!(from, id, %error, "malformed omp request");
				return;
			},
		};
		if !self.clients.contains_key(&from) {
			return;
		}
		match request {
			OmpRequest::Post { ticket, path, body, timeout_ms } => {
				let launcher = self.agents.omp_launcher;
				let omp = self
					.agents
					.omp
					.get_or_insert_with(|| stencil_git::omp::Omp::new(launcher))
					.clone();
				self.omp_errand(from, id, ticket, Errand::Post, move || {
					omp.post(&path, &body, Duration::from_millis(timeout_ms))
						.map_err(OmpFailure::from)
				});
			},
			OmpRequest::Usage { ticket, fresh } => {
				let launcher = self.agents.omp_launcher;
				let version = self.clients.get(&from).map_or(0, |c| c.conn.version);
				self.omp_errand(from, id, ticket, Errand::Usage, move || {
					crate::usage::report(launcher, fresh).map_err(|failure| failure.for_level(version))
				});
			},
			OmpRequest::Cancel { ticket } => {
				let Some(client) = self.clients.get(&from) else {
					return;
				};
				if let Some(posts) = client.sessions.omps.get(&id)
					&& let Some(cancelled) = posts.tickets.lock().get_mut(&ticket)
				{
					*cancelled = true;
				}
			},
			OmpRequest::Close => {
				let Some(client) = self.clients.get_mut(&from) else {
					return;
				};
				if let Some(posts) = client.sessions.omps.remove(&id) {
					posts.close();
				}
				self.carly_release(|holder| holder == (from, id), true);
			},
			OmpRequest::Agent(request) => self.carly_request(from, id, request),
		}
	}

	/// Runs `work` on a thread of its own, its result answering `ticket` of
	/// client `from`'s omp session `id`; refused past `errand`'s cap.
	fn omp_errand(
		&mut self,
		from: u64,
		id: u64,
		ticket: u64,
		errand: Errand,
		work: impl FnOnce() -> Result<serde_json::Value, crate::daemon::omp::OmpFailure> + Send + 'static,
	) {
		use crate::daemon::omp::{OmpFailure, OmpReply};

		let Some(client) = self.clients.get_mut(&from) else {
			return;
		};
		let Some(running) = client.sessions.errands.start(errand) else {
			let result = Err(OmpFailure::Refused(String::from("Too many omp requests at once")));
			send_omp(&client.conn.tx, id, &OmpReply::Posted { ticket, result });
			return;
		};
		let posts = Arc::clone(client.sessions.omps.entry(id).or_default());
		posts.tickets.lock().insert(ticket, false);
		let tx = client.conn.tx.clone();
		let thread_posts = Arc::clone(&posts);
		let started = stencil_thread::Builder::new("tern-daemon-omp-post", stencil_thread::Qos::User)
			.spawn(move || {
				let result = work();
				let connected = running.end();
				if thread_posts.answers(ticket) && connected {
					send_omp(&tx, id, &OmpReply::Posted { ticket, result });
				}
			});
		// A thread that never started dropped its errand.
		if let Err(error) = started {
			posts.tickets.lock().remove(&ticket);
			let result = Err(OmpFailure::Start(error.to_string()));
			send_omp(&client.conn.tx, id, &OmpReply::Posted { ticket, result });
		}
	}
}

/// The session stand-ins of a build that hosts none (iOS and Android):
/// sessions that never start, requests refused or dropped.
#[cfg(not(hosts))]
mod mobile {
	use super::*;

	/// A client's process session: never one where processes cannot be read.
	#[expect(clippy::empty_enums, reason = "uninhabited: this build never has one")]
	pub(in crate::daemon::server) enum ProcsFeed {}

	/// A git session's engine: never one where the git client core is not
	/// built.
	#[expect(clippy::empty_enums, reason = "uninhabited: this build never has one")]
	pub(in crate::daemon::server) enum GitWorker {}

	/// A screen sharing session the daemon hosts: never one on a target that
	/// cannot host ([`stencil_screen::SUPPORTED`]).
	#[expect(clippy::empty_enums, reason = "uninhabited: this build never has one")]
	pub(in crate::daemon::server) enum Screen {}

	impl Screen {
		/// Never starts.
		pub(in crate::daemon::server) fn start(_: stencil_thread::Wake) -> io::Result<Self> {
			Err(io::ErrorKind::Unsupported.into())
		}

		/// Never called: there is no session.
		#[expect(clippy::uninhabited_references, reason = "never called: `Self` is uninhabited")]
		pub(in crate::daemon::server) const fn send(&self, _: screen::Request) {
			match *self {}
		}

		/// Never called: there is no session.
		#[expect(clippy::uninhabited_references, reason = "never called: `Self` is uninhabited")]
		pub(in crate::daemon::server) const fn try_recv(&self) -> Option<screen::Event> {
			match *self {}
		}
	}

	impl Daemon {
		/// Drops git requests: this build has no git client core.
		#[expect(clippy::unused_self, reason = "the desktop build's signature")]
		pub(in crate::daemon::server) fn git_request(&self, from: u64, id: u64, _: &str) {
			tracing::warn!(from, id, "git request on a daemon without git");
		}

		/// Never called: there is no git session.
		#[allow(clippy::unused_self, reason = "the desktop build's signature")]
		pub(in crate::daemon::server) const fn git_events(&self, _: u64, _: u64) {}

		/// Answers process requests: this machine cannot read its processes.
		pub(in crate::daemon::server) fn procs_request(&self, from: u64, id: u64, _: &str) {
			if let Some(client) = self.clients.get(&from) {
				let reply = crate::daemon::procs::ProcsReply::Failed(String::from(
					"This machine can't read its processes",
				));
				send_procs(&client.conn.tx, id, serde_json::to_string(&reply));
			}
		}

		/// Never called: there is no process session.
		#[allow(clippy::unused_self, reason = "the desktop build's signature")]
		pub(in crate::daemon::server) const fn procs_events(&self, _: u64, _: u64) {}

		/// Refuses omp requests: this build cannot run omp.
		pub(in crate::daemon::server) fn omp_request(&self, from: u64, id: u64, json: &str) {
			use crate::daemon::omp::{OmpFailure, OmpReply, OmpRequest};

			let Some(client) = self.clients.get(&from) else {
				return;
			};
			let why = String::from("This machine can't run omp");
			match serde_json::from_str::<OmpRequest>(json) {
				Ok(OmpRequest::Post { ticket, .. }) => {
					send_omp(&client.conn.tx, id, &OmpReply::Posted {
						ticket,
						result: Err(OmpFailure::Refused(why)),
					});
				},
				Ok(OmpRequest::Agent(tern_carly::remote::Request::Open(_))) => {
					let failed = tern_carly::remote::Reply::Failed(why);
					send_omp(&client.conn.tx, id, &OmpReply::Agent(failed));
				},
				_ => {},
			}
		}
	}
}
