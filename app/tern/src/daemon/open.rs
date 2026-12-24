//! `tern open [--wait] PATH[:LINE[:COL]]…`: files in file blocks of the
//! running Tern, so `EDITOR='tern open --wait'` edits a `git commit`
//! message in a block beside the shell that asked.
//!
//! Where a request goes: a pane of a window that runs its programs itself
//! (a headless `tern serve`, a window whose daemon is unavailable) has
//! [`WINDOW_SOCKET_ENV`], that window's own socket ([`Listener`]), which the
//! window answers (`crate::view::open`). Everything else goes to the
//! session daemon: the daemon of the pane it runs in, else the user's,
//! started when none runs. The daemon relays the request to a window that
//! takes opens (`Request::Open`), which answers as through its socket, so
//! its plugins' `tern.route.open` handlers see it. With no such window it
//! is a structure edit in the daemon ([`Script::open`]) that every attached
//! window adopts; a daemon no window shows gets one started for it.
//!
//! The files open beside the block `tern open` runs in (else the focused
//! block of the tab shown): the first to its right (`--split down`: below
//! it) and the rest stacked after it, or in a tab of their own (`--tab`);
//! a file already open is focused there instead, unless a split or tab is
//! asked for. `--preview` puts one file in the tab's preview block and
//! leaves the focus alone. `:LINE[:COL]` puts the caret there. A file a
//! window plugin's route handled itself (`handled = true`, or a URL it
//! sent elsewhere) opens no block: the command succeeds with the blocks
//! the other files opened.
//!
//! With `--wait` the command returns once every block it opened closed (or
//! went on to show another file): 0 when each was saved or clean, 1 when
//! one closed with its unsaved changes discarded ([`Watch`] tells a save
//! from a discard). The last window closing ends the wait as well; the
//! daemon's blocks it opened close then, so they do not come back with the
//! next window.
//!
//! The window socket speaks JSON lines: one [`Request`], then the window's
//! [`Reply`]s (the blocks, their dirty state as it changes, the close).
//! Accepting, reading requests and writing queued replies run as tasks on
//! the shared IO runtime; a slow client never holds up the window thread.
//!
//! Databases and DB4S projects (by extension, the Databases preference's
//! file types or SQLite's header) open in SQLite blocks either way.
//! `tern db PATH …` ([`open_database`]) opens one with DB4S's command-line
//! options — read-only, SQL files to run, a table to browse, CSV files to
//! import — carried to the window in the block ([`Startup`]) and done
//! there once the database opened.
//!
//! A program that launches `tern open` passes its `xdg_activation` token in
//! `XDG_ACTIVATION_TOKEN`. The request carries it, and the window that takes
//! the request raises itself with it once a file opened (never for
//! `--preview`). A request without one moves no focus between windows.
//!
//! `tern download PATH…` and `tern upload [DIR]` ([`transfer`]) ride the
//! same routes, as iTerm2's `it2dl` and `it2ul` do: run in a pane of a
//! remote host, they have the window showing that pane download the files
//! and folders to its own machine's Downloads folder, or ask its user for
//! files of that machine and upload them into DIR (`crate::view::transfer`).
//! The window answers where they went ([`Reply::Transferred`]); a window
//! from before transfers answers as to an open of no files, which the
//! command reports as a window too old for them.

use std::{
	io::{self, BufRead as _, BufReader, Write as _},
	path::{Path, PathBuf},
	sync::Arc,
	thread,
	time::{Duration, Instant, SystemTime},
};

use flume::Receiver;
use serde::{Deserialize, Serialize};
use stencil_thread::Wake;

use super::{
	client::Client,
	identity::PANE_SOCKET_ENV,
	script::{self, Script},
	transport::{self, Claim},
};
use crate::session::sqlite::Startup;

/// Pane environment variable naming the socket of the window that runs
/// the pane's program itself (empty in the daemon's panes).
pub const WINDOW_SOCKET_ENV: &str = "TERN_WINDOW_SOCKET";
/// Pane environment variable holding the pane's id in that window.
pub const WINDOW_PANE_ENV: &str = "TERN_WINDOW_PANE";

/// How long a daemon `tern open` started gets to open its socket.
const DAEMON_STARTUP: Duration = Duration::from_secs(5);
/// How long a window `tern open --wait` started gets to attach before the
/// wait gives up on it.
pub const WINDOW_STARTUP: Duration = Duration::from_secs(30);
/// Longest request line a window reads.
const MAX_REQUEST: u64 = 1 << 20;
/// Most replies queued for one client before its slow connection is dropped.
const MAX_REPLIES: usize = 64;

/// A file to open and where to put the caret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
	/// Its absolute path.
	pub path: String,
	/// The line (1-based).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub line: Option<u32>,
	/// The column on that line (1-based, in characters).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub col:  Option<u32>,
}

impl Target {
	/// `word` (`PATH[:LINE[:COL]]`, relative to `cwd`): a file literally
	/// called `a.rs:3` is that file; otherwise numeric suffixes are the line
	/// and column. The path is made absolute and, when it exists,
	/// canonical (a new file's directory is).
	pub fn parse(word: &str, cwd: &Path) -> Self {
		let absolute = |p: &str| {
			let path = cwd.join(p);
			let canonical = dunce::canonicalize(&path).ok().or_else(|| {
				let dir = dunce::canonicalize(path.parent()?).ok()?;
				Some(dir.join(path.file_name()?))
			});
			canonical.unwrap_or(path).to_string_lossy().into_owned()
		};
		let number = |s: &str| -> Option<u32> {
			(!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
				.then(|| s.parse().ok())
				.flatten()
		};
		if !cwd.join(word).exists() {
			let mut parts = word.rsplitn(3, ':');
			let (last, middle, first) = (parts.next(), parts.next(), parts.next());
			match (first, middle.and_then(number), last.and_then(number)) {
				(Some(path), Some(line), Some(col)) if !path.is_empty() => {
					return Self { path: absolute(path), line: Some(line), col: Some(col) };
				},
				_ => {},
			}
			if let Some((path, line)) = word.rsplit_once(':')
				&& let Some(line) = number(line)
				&& !path.is_empty()
			{
				return Self { path: absolute(path), line: Some(line), col: None };
			}
		}
		Self { path: absolute(word), line: None, col: None }
	}

	/// The caret target, 0-based.
	pub fn goto(&self) -> Option<(u32, u32)> {
		self
			.line
			.map(|l| (l.saturating_sub(1), self.col.unwrap_or(1).saturating_sub(1)))
	}
}

/// Where the files open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
	/// A block already showing the file, else a split on the right.
	#[default]
	Default,
	/// A new split on the right (`--split right`).
	Right,
	/// A new split below (`--split down`).
	Down,
	/// A new tab (`--tab`).
	Tab,
	/// The tab's preview block, the focus left alone (`--preview`).
	Preview,
}

/// What `tern open` asks a window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
	/// The files.
	pub files:            Vec<Target>,
	/// Where they open.
	#[serde(default)]
	pub place:            Place,
	/// The pane `tern open` runs in (they open beside it).
	#[serde(default)]
	pub pane:             Option<u64>,
	/// Answer again once every block closed.
	#[serde(default)]
	pub wait:             bool,
	/// A database `tern db` opens (`files` is empty then).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub database:         Option<Database>,
	/// A developer crash of `pane`'s surface view (`files` is empty then).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub crash:            Option<String>,
	/// A transfer between the window's machine and `pane`'s host (`files`
	/// is empty then).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub transfer:         Option<Transfer>,
	/// The launcher's `xdg_activation` token (`XDG_ACTIVATION_TOKEN`), with
	/// which the window may raise itself.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub activation_token: Option<String>,
}

/// What `tern download` or `tern upload` asks the window showing its pane.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Transfer {
	/// Download these files and folders of the pane's host into the
	/// Downloads folder of the window's machine.
	Download {
		/// What to download.
		files: Vec<Remote>,
	},
	/// Ask the window's user for files and folders of its machine and
	/// upload them into this folder of the pane's host.
	Upload {
		/// The folder, absolute.
		dir: String,
	},
}

/// A file or folder on a remote host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
	/// Its absolute path there.
	pub path: String,
	/// A folder.
	#[serde(default)]
	pub dir:  bool,
}

/// A database `tern db` opens, with what to do once it opened.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Database {
	/// The database or `.sqbpro` project file, absolute.
	pub path:      String,
	/// Open it read-only (DB4S `-R`).
	#[serde(default)]
	pub read_only: bool,
	/// SQL files, a table, CSV imports (DB4S `-s`, `-t`, `--import-csv`).
	#[serde(default)]
	pub startup:   Startup,
}

/// What a window answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
	/// The blocks showing the files, in order.
	Opened {
		/// Their ids.
		blocks: Vec<u64>,
	},
	/// Nothing opened.
	Failed {
		/// Why.
		error: String,
	},
	/// Whether one of the blocks has unsaved changes now.
	Dirty {
		/// It does.
		dirty: bool,
	},
	/// Every block closed.
	Closed {
		/// One closed with its unsaved changes discarded.
		discarded: bool,
	},
	/// A transfer put everything in place: the files and folders picked,
	/// as their copies are called (on the window's machine for a download,
	/// on the pane's host for an upload).
	Transferred {
		/// Their absolute paths.
		paths: Vec<String>,
	},
}

/// What `tern open` did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Opened {
	/// The blocks showing the files, in order.
	pub blocks:    Vec<u64>,
	/// With `--wait`: one closed with its unsaved changes discarded.
	pub discarded: bool,
}

/// A file's size and modification time: a save changes it.
type Stamp = Option<(u64, SystemTime)>;

/// The stamp of the file at `path` now (`None`: none there).
fn stamp(path: &Path) -> Stamp {
	let meta = std::fs::metadata(path).ok()?;
	Some((meta.len(), meta.modified().ok()?))
}

/// A block `--wait` waits on, and what tells a discard from a save.
///
/// Holds the block's dirty state as last seen, and the file's stamp when it
/// last turned dirty. A block that closes while it was dirty discarded its
/// changes unless the file changed since (a Save and a close land
/// together).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watch {
	/// The block.
	pub block: u64,
	/// The file it shows.
	pub path:  PathBuf,
	/// It had unsaved changes when last seen.
	dirty:     bool,
	/// The file's stamp when it turned dirty.
	stamp:     Stamp,
}

impl Watch {
	/// Block `block` showing `path`, clean so far.
	pub fn new(block: u64, path: impl Into<PathBuf>) -> Self {
		Self { block, path: path.into(), dirty: false, stamp: None }
	}

	/// The block is seen `dirty` (or clean).
	pub fn saw(&mut self, dirty: bool) {
		if dirty && !self.dirty {
			self.stamp = stamp(&self.path);
		}
		self.dirty = dirty;
	}

	/// It had unsaved changes when last seen.
	pub const fn dirty(&self) -> bool {
		self.dirty
	}

	/// Now that it closed: whether its unsaved changes went unwritten.
	pub fn discarded(&self) -> bool {
		self.dirty && stamp(&self.path) == self.stamp
	}

	/// Whether `path` is the file it shows (the same file by another
	/// spelling too).
	pub fn shows(&self, path: &Path) -> bool {
		path == self.path
			|| std::fs::canonicalize(path)
				.is_ok_and(|p| std::fs::canonicalize(&self.path).is_ok_and(|q| p == q))
	}
}

/// A window's socket for `tern open` in the panes it runs itself: its
/// requests arrive on [`Listener::take`], and the window wakes for them.
pub struct Listener {
	/// The socket.
	socket:   PathBuf,
	/// The private directory holding it.
	dir:      PathBuf,
	/// Requests as they arrive.
	incoming: Receiver<Incoming>,
	/// The hold on the socket.
	_claim:   Claim,
}

/// A request and the connection to answer it on.
pub struct Incoming {
	/// What `tern open` asks.
	pub request: Request,
	/// Its connection.
	pub reply:   Replier,
}

/// Answers one `tern open`; every call says whether its reply could be queued.
pub struct Replier(Answer);

/// Where a [`Replier`]'s answers go.
enum Answer {
	/// Encoded replies for the window socket's writer task.
	Socket {
		/// The bounded reply queue, removed once the connection is too slow.
		queue:  Option<flume::Sender<Vec<u8>>>,
		/// Cancels a pending write when the queue fills.
		closed: Arc<tokio::sync::Notify>,
	},
	/// The session daemon's open relay, as answers to call `call`.
	Relay {
		/// The window's connection to the daemon.
		client: Client,
		/// The daemon's call id.
		call:   u64,
	},
}

impl Replier {
	/// Answers the open the daemon relayed through `client` as call `call`
	/// (`Update::OpenCall`).
	pub const fn relayed(client: Client, call: u64) -> Self {
		Self(Answer::Relay { client, call })
	}

	/// Encodes and queues `reply` without waiting; false once its writer ends
	/// or its full queue forces the connection closed. Block ids go out as the
	/// daemon knows them.
	pub fn send(&mut self, reply: &Reply) -> bool {
		match &mut self.0 {
			Answer::Socket { queue, closed } => {
				let Some(sender) = queue.as_ref() else {
					return false;
				};
				let Ok(mut line) = serde_json::to_vec(reply) else {
					return false;
				};
				line.push(b'\n');
				match sender.try_send(line) {
					Ok(()) => true,
					Err(flume::TrySendError::Full(_)) => {
						*queue = None;
						closed.notify_one();
						tracing::debug!("open reply queue full; dropping slow client");
						false
					},
					Err(flume::TrySendError::Disconnected(_)) => {
						*queue = None;
						false
					},
				}
			},
			Answer::Relay { client, call } => {
				let native = match reply {
					Reply::Opened { blocks } => Reply::Opened {
						blocks: blocks
							.iter()
							.map(|&b| crate::session::hosts::native(b))
							.collect(),
					},
					reply => reply.clone(),
				};
				let Ok(json) = serde_json::to_string(&native) else {
					return false;
				};
				client.answer_open(*call, json);
				true
			},
		}
	}
}

impl Listener {
	/// Listens on a socket of this process's own, in a private directory
	/// under the temporary directory; `wake` wakes the window per request.
	///
	/// # Errors
	/// When the directory or socket cannot be made, or IO registration fails.
	pub fn start(wake: Wake) -> io::Result<Self> {
		let nonce = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.map_or_default(|d| d.subsec_nanos());
		let dir = std::env::temp_dir().join(format!("tern-{}-{nonce:08x}", std::process::id()));
		// Pipes live apart from the filesystem on Windows.
		let socket = if cfg!(windows) {
			super::private_socket(&dir)
		} else {
			dir.join("open.sock")
		};
		let (claim, listener) = transport::bind(&socket)?.ok_or_else(|| {
			io::Error::new(
				io::ErrorKind::AddrInUse,
				stencil_i18n::tr!("daemon.open.window_s_socket_taken",).into_owned(),
			)
		})?;
		let mut listener = listener.into_async()?;
		let (tx, incoming) = flume::unbounded();
		stencil_os::io(stencil_thread::Qos::User).spawn(async move {
			loop {
				let stream = match listener.accept().await {
					Ok(Some(stream)) => stream,
					Ok(None) => break,
					Err(_) => continue,
				};
				let (tx, wake) = (tx.clone(), wake.clone());
				tokio::spawn(async move {
					use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};

					let mut stream = stream;
					let read = async {
						let mut line = String::new();
						tokio::io::BufReader::new((&mut stream).take(MAX_REQUEST))
							.read_line(&mut line)
							.await?;
						Ok::<_, io::Error>(line)
					};
					let Ok(Ok(line)) = tokio::time::timeout(Duration::from_secs(10), read).await else {
						return;
					};
					let (answers, queue) = flume::bounded(MAX_REPLIES);
					let closed = Arc::new(tokio::sync::Notify::new());
					let mut reply =
						Replier(Answer::Socket { queue: Some(answers), closed: Arc::clone(&closed) });
					let request = {
						let _span = tracing::debug_span!("open_request").entered();
						serde_json::from_str::<Request>(&line)
					};
					match request {
						Ok(request) => {
							if tx.send(Incoming { request, reply }).is_ok() {
								wake.wake();
							}
						},
						Err(error) => {
							reply.send(&Reply::Failed { error: format!("not a request: {error}") });
							drop(reply);
							tracing::warn!(
								line = error.line(),
								column = error.column(),
								"malformed open request"
							);
						},
					}
					loop {
						let line = tokio::select! {
							biased;
							() = closed.notified() => break,
							line = queue.recv_async() => match line {
								Ok(line) => line,
								Err(_) => break,
							},
						};
						let write = async {
							stream.write_all(&line).await?;
							stream.flush().await
						};
						tokio::select! {
							biased;
							() = closed.notified() => break,
							result = tokio::time::timeout(Duration::from_secs(10), write) => {
								if !matches!(result, Ok(Ok(()))) {
									break;
								}
							},
						}
					}
					let _ = stream.shutdown().await;
				});
			}
		});
		Ok(Self { socket, dir, incoming, _claim: claim })
	}

	/// The socket, for the panes' [`WINDOW_SOCKET_ENV`].
	pub fn socket(&self) -> &Path {
		&self.socket
	}

	/// The requests that arrived since the last call.
	pub fn take(&self) -> Vec<Incoming> {
		let mut taken = Vec::new();
		while let Ok(incoming) = self.incoming.try_recv() {
			taken.push(incoming);
		}
		taken
	}
}

impl Drop for Listener {
	fn drop(&mut self) {
		// The claim takes the socket; its lock file and directory go here.
		let _ = std::fs::remove_file(&self.socket);
		let _ = std::fs::remove_dir_all(&self.dir);
	}
}

/// The token of whoever launched this process to raise a window with.
fn activation_token() -> Option<String> {
	std::env::var("XDG_ACTIVATION_TOKEN")
		.ok()
		.filter(|t| !t.is_empty())
}

/// Opens `files` as `place` says in the Tern this process runs under
/// (see the [module docs](self)); with `wait`, returns once every block
/// closed.
///
/// # Errors
/// When no Tern answers and none can be started, or it cannot open them.
pub fn open(
	files: &[Target],
	place: Place,
	wait: bool,
	window: Option<&str>,
) -> io::Result<Opened> {
	let _span = tracing::debug_span!("open_files", count = files.len(), wait).entered();
	let set = |key: &str| std::env::var_os(key).filter(|v| !v.is_empty());
	if let Some(socket) = set(WINDOW_SOCKET_ENV) {
		let pane = set(WINDOW_PANE_ENV).and_then(|p| p.to_str()?.parse().ok());
		let request = Request {
			files: files.to_vec(),
			place,
			pane,
			wait,
			database: None,
			crash: None,
			transfer: None,
			activation_token: activation_token(),
		};
		return in_window(Path::new(&socket), &request);
	}
	let (script, near) = daemon(window)?;
	let request = Request {
		files: files.to_vec(),
		place,
		pane: near,
		wait,
		database: None,
		crash: None,
		transfer: None,
		activation_token: activation_token(),
	};
	if let Some(opened) = relayed(&script, &request)? {
		return Ok(opened);
	}
	in_daemon(script, near, files, place, wait)
}

/// Crashes the surface view of the pane this process runs in.
///
/// Uses the same window socket or daemon relay as [`open`], including remote
/// hosts; never starts a daemon or chooses another pane when no pane is named.
///
/// # Errors
/// Outside a Tern pane, with no window taking requests, or if the pane
/// cannot mount a surface view.
pub fn crash_pane() -> io::Result<()> {
	let _span = tracing::debug_span!("crash_pane").entered();
	let set = |key: &str| std::env::var_os(key).filter(|v| !v.is_empty());
	let window = set(WINDOW_SOCKET_ENV);
	let (script, pane) = if window.is_some() {
		(None, set(WINDOW_PANE_ENV).and_then(|p| p.to_str()?.parse().ok()))
	} else {
		let socket = script::socket().ok_or_else(|| {
			io::Error::new(
				io::ErrorKind::NotFound,
				stencil_i18n::tr!("daemon.open.no_directory_s_socket",).into_owned(),
			)
		})?;
		let pane = script::pane_here(&socket);
		if pane.is_none() {
			return Err(io::Error::other(
				stencil_i18n::tr!("daemon.open.crash_pane_must_run_inside_pane",).into_owned(),
			));
		}
		(Some(Script::connect_here_in(&socket)?), pane)
	};
	let pane = pane.ok_or_else(|| {
		io::Error::other(
			stencil_i18n::tr!("daemon.open.crash_pane_must_run_inside_pane",).into_owned(),
		)
	})?;
	let request = Request {
		files:            Vec::new(),
		place:            Place::Default,
		pane:             Some(pane),
		wait:             false,
		database:         None,
		crash:            Some(
			stencil_i18n::tr!("daemon.open.developer_triggered_pane_crash").into_owned(),
		),
		transfer:         None,
		activation_token: None,
	};
	let opened = if let Some(socket) = window {
		in_window(Path::new(&socket), &request)?
	} else {
		let script = script.ok_or_else(|| {
			io::Error::other(stencil_i18n::tr!("daemon.open.no_pane_connection",).into_owned())
		})?;
		relayed(&script, &request)?.ok_or_else(|| {
			io::Error::other(
				stencil_i18n::tr!("daemon.open.no_window_takes_pane_crash_requests",).into_owned(),
			)
		})?
	};
	if opened.blocks.len() != 1 {
		return Err(io::Error::other(
			stencil_i18n::tr!("daemon.open.window_did_crash_invoking_pane",).into_owned(),
		));
	}
	Ok(())
}

/// Asks a window the daemon relays opens to (`Request::Open`), so its
/// plugins' routes see them; `None` when no window takes them (or the
/// daemon does not relay).
fn relayed(script: &Script, request: &Request) -> io::Result<Option<Opened>> {
	let Some(next) = relay(script, request)? else {
		return Ok(None);
	};
	follow(request.wait, next).map(Some)
}

/// Has the daemon relay `request` to a window that takes opens: its
/// answers, one per call (`None` once the window or the connection went);
/// `None` when no window takes them.
fn relay(
	script: &Script,
	request: &Request,
) -> io::Result<Option<impl FnMut() -> io::Result<Option<Reply>> + use<>>> {
	let json = serde_json::to_string(request).map_err(io::Error::other)?;
	let call = script.relay_open(json);
	let Some(first) = call.recv() else {
		return Ok(None);
	};
	let unrouted = serde_json::from_str::<serde_json::Value>(&first)
		.is_ok_and(|v| v.get("unrouted").and_then(serde_json::Value::as_bool) == Some(true));
	if unrouted {
		return Ok(None);
	}
	let mut first = Some(first);
	Ok(Some(move || -> io::Result<Option<Reply>> {
		match first.take().or_else(|| call.recv()) {
			Some(line) => serde_json::from_str(&line)
				.map(Some)
				.map_err(io::Error::other),
			None => Ok(None),
		}
	}))
}

/// Has the window showing the pane this process runs in do `transfer`
/// (`tern download`, `tern upload`; see the [module docs](self)), through
/// its own socket or the pane's daemon; where the files went.
///
/// # Errors
/// Outside a Tern pane, with no window showing it, when the window is too
/// old for transfers, or when the transfer fails (why, as the window says).
pub fn transfer(transfer: Transfer) -> io::Result<Vec<String>> {
	let _span = tracing::debug_span!("transfer").entered();
	let set = |key: &str| std::env::var_os(key).filter(|v| !v.is_empty());
	let request = |pane| Request {
		files: Vec::new(),
		place: Place::Default,
		pane,
		wait: false,
		database: None,
		crash: None,
		transfer: Some(transfer.clone()),
		activation_token: None,
	};
	if let Some(socket) = set(WINDOW_SOCKET_ENV) {
		let pane = set(WINDOW_PANE_ENV).and_then(|p| p.to_str()?.parse().ok());
		return transferred(window_replies(Path::new(&socket), &request(pane))?);
	}
	let outside = || io::Error::other(stencil_i18n::tr!("daemon.open.runs_pane_only").into_owned());
	let socket = script::socket().ok_or_else(outside)?;
	let pane = script::pane_here(&socket).ok_or_else(outside)?;
	let script = Script::connect_here_in(&socket)?;
	let next = relay(&script, &request(Some(pane)))?.ok_or_else(|| {
		io::Error::other(stencil_i18n::tr!("daemon.open.no_window_shows_pane",).into_owned())
	})?;
	transferred(next)
}

/// Reads a window's answers to a transfer from `next` (`None`: the window
/// went away): where the files went, else why not.
fn transferred(mut next: impl FnMut() -> io::Result<Option<Reply>>) -> io::Result<Vec<String>> {
	loop {
		match next()? {
			Some(Reply::Transferred { paths }) => return Ok(paths),
			Some(Reply::Failed { error }) => return Err(io::Error::other(error)),
			// A window from before transfers opened the request's no files.
			Some(Reply::Opened { .. }) => {
				return Err(io::Error::new(
					io::ErrorKind::Unsupported,
					stencil_i18n::tr!("daemon.open.window_showing_pane_too_old_transfer",).into_owned(),
				));
			},
			Some(Reply::Dirty { .. } | Reply::Closed { .. }) => {},
			None => {
				return Err(io::Error::other(
					stencil_i18n::tr!("daemon.open.window_left_before_transfer_finished",).into_owned(),
				));
			},
		}
	}
}

/// Opens database `db` in a SQLite block as `place` says, in the Tern
/// this process runs under (as [`open`] routes files); its startup runs
/// in the window once the database opened.
///
/// # Errors
/// When no Tern answers and none can be started, or `db` can't open (a
/// project that doesn't read).
pub fn open_database(db: &Database, place: Place, window: Option<&str>) -> io::Result<Opened> {
	let _span = tracing::debug_span!("open_database", read_only = db.read_only).entered();
	let set = |key: &str| std::env::var_os(key).filter(|v| !v.is_empty());
	if let Some(socket) = set(WINDOW_SOCKET_ENV) {
		let pane = set(WINDOW_PANE_ENV).and_then(|p| p.to_str()?.parse().ok());
		let request = Request {
			files: Vec::new(),
			place,
			pane,
			wait: false,
			database: Some(db.clone()),
			crash: None,
			transfer: None,
			activation_token: activation_token(),
		};
		return in_window(Path::new(&socket), &request);
	}
	let (mut script, near) = daemon(window)?;
	let block = script.open_database(db, place, near)?;
	let dir = Path::new(&db.path)
		.parent()
		.map_or_else(crate::session::home_dir, Path::to_path_buf);
	if !script.viewed() {
		launch_window(&dir)
			.map_err(|e| io::Error::new(e.kind(), format!("could not open a window: {e}")))?;
	}
	Ok(Opened { blocks: vec![block], discarded: false })
}

/// The session daemon for window key `window` (`None`: the window of the
/// pane this runs in, [`Script::connect_here_in`]; started when the user's
/// isn't running), and the pane this process runs in when it is one of
/// that daemon's (what opens goes beside it).
fn daemon(window: Option<&str>) -> io::Result<(Script, Option<u64>)> {
	let socket = script::socket().ok_or_else(|| {
		io::Error::new(
			io::ErrorKind::NotFound,
			stencil_i18n::tr!("daemon.open.no_directory_s_socket",).into_owned(),
		)
	})?;
	let connected = match window {
		Some(key) => Script::connect_in(&socket, key),
		None => Script::connect_here_in(&socket),
	};
	let script = match connected {
		Ok(script) => script,
		// The user's daemon is not running: start it (a pane's daemon, or
		// one named on purpose, is not ours to start).
		Err(error)
			if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused)
				&& std::env::var_os(super::SOCKET_ENV).is_none_or(|v| v.is_empty())
				&& std::env::var_os(PANE_SOCKET_ENV).is_none_or(|v| v.is_empty()) =>
		{
			// A daemon just started runs no pane: no window to follow.
			start_daemon(&socket, &window.map_or_else(script::window, str::to_owned))?
		},
		Err(error) => return Err(error),
	};
	Ok((script, script::pane_here(&socket)))
}

/// Asks the window listening on `socket`.
pub(crate) fn in_window(socket: &Path, request: &Request) -> io::Result<Opened> {
	follow(request.wait, window_replies(socket, request)?)
}

/// Sends `request` to the window listening on `socket`: its answers, one
/// per call (`None` once it hung up).
fn window_replies(
	socket: &Path,
	request: &Request,
) -> io::Result<impl FnMut() -> io::Result<Option<Reply>> + use<>> {
	let mut stream = transport::connect(socket).map_err(|e| {
		io::Error::new(e.kind(), format!("no window answers on {}: {e}", socket.display()))
	})?;
	let mut line = serde_json::to_vec(request).map_err(io::Error::other)?;
	line.push(b'\n');
	stream.write_all(&line)?;
	stream.flush()?;
	let mut replies = BufReader::new(stream).lines();
	Ok(move || -> io::Result<Option<Reply>> {
		match replies.next().transpose()? {
			Some(line) => serde_json::from_str(&line)
				.map(Some)
				.map_err(io::Error::other),
			None => Ok(None),
		}
	})
}

/// Reads a window's answers from `next` (`None`: the window went away):
/// the blocks, then with `wait` their dirty state until they all closed.
fn follow(wait: bool, mut next: impl FnMut() -> io::Result<Option<Reply>>) -> io::Result<Opened> {
	let blocks = match next()? {
		Some(Reply::Opened { blocks }) => blocks,
		Some(Reply::Failed { error }) => return Err(io::Error::other(error)),
		_ => {
			return Err(io::Error::new(
				io::ErrorKind::InvalidData,
				stencil_i18n::tr!("daemon.open.window_answered_no_blocks",).into_owned(),
			));
		},
	};
	if !wait {
		return Ok(Opened { blocks, discarded: false });
	}
	let mut dirty = false;
	loop {
		match next()? {
			Some(Reply::Dirty { dirty: now }) => dirty = now,
			Some(Reply::Closed { discarded }) => return Ok(Opened { blocks, discarded }),
			Some(Reply::Opened { .. } | Reply::Transferred { .. }) => {},
			// The window closed (the relay says it left): changes still
			// unsaved went unwritten.
			Some(Reply::Failed { .. }) | None => return Ok(Opened { blocks, discarded: dirty }),
		}
	}
}

/// Opens the files through the session daemon `script` connects to, in its
/// window key's structure, beside pane `near` (the one this runs in).
fn in_daemon(
	mut script: Script,
	near: Option<u64>,
	files: &[Target],
	place: Place,
	wait: bool,
) -> io::Result<Opened> {
	let blocks = script.open(files, place, near)?;
	let launched = !script.viewed();
	if launched {
		let dir = files
			.first()
			.and_then(|f| Path::new(&f.path).parent().map(Path::to_path_buf))
			.unwrap_or_else(crate::session::home_dir);
		launch_window(&dir)
			.map_err(|e| io::Error::new(e.kind(), format!("could not open a window: {e}")))?;
	}
	if !wait {
		return Ok(Opened { blocks, discarded: false });
	}
	let mut watches: Vec<Watch> = blocks
		.iter()
		.zip(files)
		.map(|(&block, file)| Watch::new(block, &file.path))
		.collect();
	let discarded = script.wait_closed(&mut watches, launched)?;
	Ok(Opened { blocks, discarded })
}

/// Starts the user's daemon on `socket` and connects for window key
/// `window` once it listens.
fn start_daemon(socket: &Path, window: &str) -> io::Result<Script> {
	super::client::start_daemon(&std::env::current_exe()?, socket)?;
	let deadline = Instant::now() + DAEMON_STARTUP;
	loop {
		match Script::connect_in(socket, window) {
			Ok(script) => return Ok(script),
			Err(error) if Instant::now() >= deadline => return Err(error),
			Err(_) => thread::sleep(Duration::from_millis(10)),
		}
	}
}

/// Starts a Tern window in `dir`, detached from this process (on macOS
/// responsible for itself, `stencil_os::responsibility`, as Tern opened
/// from the Dock is): it attaches to the daemon and shows what it keeps.
fn launch_window(dir: &Path) -> io::Result<()> {
	let mut command = std::process::Command::new(std::env::current_exe()?);
	command
		.arg("--dir")
		.arg(dir)
		.stdin(std::process::Stdio::null())
		.stdout(std::process::Stdio::null())
		.stderr(std::process::Stdio::null());
	#[cfg(unix)]
	{
		use std::os::unix::process::CommandExt as _;
		command.process_group(0);
		// SAFETY: `restore` is async-signal-safe. The window's shells get
		// the user's open-file limit, not one this process raised to.
		unsafe { command.pre_exec(stencil_os::open_files::restore) };
	}
	#[cfg(target_os = "macos")]
	stencil_os::responsibility::disclaim(&mut command)?;
	command
		.spawn()
		.map(|child| {
			tracing::debug!(program = "tern", pid = child.id(), "window process spawned");
		})
		.inspect_err(|error| {
			tracing::error!(error = %error, "cannot spawn window process");
		})
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The answers `replies` (JSON lines), one per call, then none.
	fn answers(replies: &[&str]) -> impl FnMut() -> io::Result<Option<Reply>> {
		let mut replies: Vec<Reply> = replies
			.iter()
			.map(|r| serde_json::from_str(r).expect("a reply"))
			.collect();
		replies.reverse();
		move || Ok(replies.pop())
	}

	#[test]
	fn a_transfer_hears_where_files_went_and_an_old_window_is_told_apart() {
		let paths = transferred(answers(&[r#"{"reply":"transferred","paths":["/d/a (1).txt"]}"#]));
		assert_eq!(paths.expect("transferred"), ["/d/a (1).txt"]);
		let failed = transferred(answers(&[r#"{"reply":"failed","error":"a.txt: denied"}"#]));
		assert_eq!(failed.expect_err("failed").to_string(), "a.txt: denied");
		// A window from before transfers opens no files and says so.
		let old = transferred(answers(&[r#"{"reply":"opened","blocks":[]}"#]));
		assert_eq!(old.expect_err("too old").kind(), io::ErrorKind::Unsupported);
		assert!(transferred(answers(&[])).is_err(), "the window left");
	}

	#[test]
	fn a_transfer_request_round_trips_as_json() {
		let request = Request {
			files:            Vec::new(),
			place:            Place::Default,
			pane:             Some(4),
			wait:             false,
			database:         None,
			crash:            None,
			transfer:         Some(Transfer::Download {
				files: vec![Remote { path: String::from("/srv/logs"), dir: true }],
			}),
			activation_token: None,
		};
		let json = serde_json::to_value(&request).expect("encoded");
		assert_eq!(
			json["transfer"],
			serde_json::json!({"kind": "download", "files": [{"path": "/srv/logs", "dir": true}]})
		);
		assert_eq!(serde_json::from_value::<Request>(json).expect("decoded"), request);
		let upload = serde_json::json!({"files": [], "transfer": {"kind": "upload", "dir": "/srv"}});
		let upload = serde_json::from_value::<Request>(upload).expect("decoded");
		assert_eq!(upload.transfer, Some(Transfer::Upload { dir: String::from("/srv") }));
		assert!(upload.files.is_empty());
		assert_eq!(upload.activation_token, None, "a request without a token is accepted");

		let request = Request { activation_token: Some(String::from("kwin-1")), ..request };
		let json = serde_json::to_string(&request).expect("encoded");
		assert_eq!(serde_json::from_str::<Request>(&json).expect("decoded"), request);
	}

	#[tokio::test]
	async fn a_full_reply_queue_closes_the_connection_without_waiting() {
		let (answers, queue) = flume::bounded(1);
		let closed = Arc::new(tokio::sync::Notify::new());
		let mut reply =
			Replier(Answer::Socket { queue: Some(answers), closed: Arc::clone(&closed) });
		assert!(reply.send(&Reply::Dirty { dirty: true }));
		assert!(!reply.send(&Reply::Dirty { dirty: false }));
		tokio::time::timeout(Duration::from_secs(1), closed.notified())
			.await
			.expect("writer cancelled");
		let line = queue.try_recv().expect("first reply queued");
		assert_eq!(serde_json::from_slice::<Reply>(&line).expect("encoded reply"), Reply::Dirty {
			dirty: true,
		},);
		assert!(!reply.send(&Reply::Closed { discarded: false }), "the connection stays closed");
	}

	#[test]
	fn a_disconnected_reply_writer_is_reported_without_waiting() {
		let (answers, queue) = flume::bounded(1);
		drop(queue);
		let mut reply = Replier(Answer::Socket {
			queue:  Some(answers),
			closed: Arc::new(tokio::sync::Notify::new()),
		});
		assert!(!reply.send(&Reply::Dirty { dirty: true }));
		assert!(!reply.send(&Reply::Closed { discarded: false }));
	}

	#[test]
	fn a_target_takes_its_line_and_column_unless_the_file_is_called_so() {
		let tmp = tempfile::tempdir().expect("tmp");
		let dir = std::fs::canonicalize(tmp.path()).expect("canonical");
		let at = |p: &str| dir.join(p).to_string_lossy().into_owned();
		std::fs::write(dir.join("a.rs"), "").expect("write");
		assert_eq!(Target::parse("a.rs:12:3", &dir), Target {
			path: at("a.rs"),
			line: Some(12),
			col:  Some(3),
		});
		assert_eq!(Target::parse("a.rs:12", &dir), Target {
			path: at("a.rs"),
			line: Some(12),
			col:  None,
		});
		assert_eq!(Target::parse("a.rs:12", &dir).goto(), Some((11, 0)));
		// A new file, and one whose name ends in a number.
		assert_eq!(Target::parse("new.txt", &dir), Target {
			path: at("new.txt"),
			line: None,
			col:  None,
		});
		std::fs::write(dir.join("b:7"), "").expect("write");
		assert_eq!(Target::parse("b:7", &dir), Target { path: at("b:7"), line: None, col: None });
		assert_eq!(Target::parse("c:x", &dir).path, at("c:x"));
	}

	#[test]
	fn a_dirty_block_that_closes_discarded_its_changes_unless_the_file_was_written() {
		let tmp = tempfile::tempdir().expect("tmp");
		let file = tmp.path().join("msg");
		std::fs::write(&file, "old").expect("write");
		let mut discard = Watch::new(1, &file);
		discard.saw(true);
		assert!(discard.discarded());
		let mut clean = Watch::new(2, &file);
		clean.saw(true);
		clean.saw(false);
		assert!(!clean.discarded());
		// Saved and closed together: last seen dirty, but the file changed.
		let mut saved = Watch::new(3, &file);
		saved.saw(true);
		std::fs::write(&file, "new message").expect("write");
		assert!(!saved.discarded());
	}
}
