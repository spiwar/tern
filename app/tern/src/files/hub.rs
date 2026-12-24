//! The file hub: the one authority over the files open on a host.
//!
//! It runs inside the daemon of the host that owns the files (the local
//! daemon, `tern remote serve`, the daemon behind `tern web serve`), or in
//! process behind a direct-call link when a window has no daemon. Windows
//! talk to it in [`wire`] messages; a daemon connection gets them as frames
//! on its writer queue ([`Sink::Frames`], as `ListDir` batches go), an
//! in-process window as values ([`Sink::Values`]).
//!
//! # Threads
//!
//! [`Hub`] is a handle on the hub thread, which owns every buffer and
//! sequences their changes. Everything that touches the disk runs on a
//! small pool of workers (opens, reads by range, stats, saves, reloads,
//! journals), from O(1) snapshots of the ropes, and reports back to the hub
//! thread; so neither the daemon's poll loop nor the hub thread ever waits
//! on a disk, and typing in one file never waits on saving another.
//!
//! # Buffers
//!
//! A file's identity is its canonical path. Each open file has one
//! authoritative rope and an OT [`Server`] that transforms every window's
//! change over the changes sequenced since the version it was made
//! against, applies it, and relays it to every window holding the file
//! (its origin takes it as the acknowledgement). A log of the recent
//! changes with their origins lets a window whose link dropped catch up
//! ([`Request::Resume`]).
//!
//! Opening decodes on a worker (`stencil_textbuf::encoding`): binary
//! content is refused as [`Error::Binary`] (it is read by range), text is
//! streamed to the window that opened it in 1 MiB chunks as it decodes, so
//! the view paints before a large file has loaded. A window opening a file
//! the hub already holds gets the buffer as it is (with unsaved edits),
//! streamed from a snapshot, then the changes made meanwhile.
//!
//! # The disk
//!
//! Saves encode the snapshot as they write it ([`disk::save`]: atomic
//! replacement where it loses nothing, else in place). The hub remembers
//! the disk state (stat and content hash) each buffer last matched, so its
//! own writes are not mistaken for outside changes. Every open file is
//! watched (`stencil_os::watch::files`, 50 ms coalescing); once the file
//! has rested ([`WATCH_SETTLE`] with no further event, so a program writing
//! it in steps is read once, written; a file written without pause is
//! looked at every 2 s all the same) it is statted, and only a changed stat
//! reads and hashes it. A clean buffer then follows the disk *as an edit*
//! ([`diff::line_changes`], origin [`DISK`]); a dirty one reports
//! [`DiskChange::Modified`] once per disk state it rested at, unless the
//! change is no conflict: a disk that now holds the buffer's text makes it
//! clean, and a buffer holding the text it last matched (its edits undone)
//! follows the disk as a clean one. A save meets a changed file the same
//! way: content equal to what it writes is no conflict. A removed
//! file [`DiskChange::Deleted`]. A file that now holds
//! binary content is not decoded: the hub lets go of the buffer and its
//! windows read the file by range ([`DiskChange::Binary`]). A file with no
//! buffer (a binary a window shows from disk or reads by range) is followed
//! with [`Request::Watch`]: the watching window gets the file's stat, then
//! a fresh one after every event on it, and reads it again itself.
//!
//! # Git
//!
//! A loaded file in a git checkout gets its stored versions (index and
//! `HEAD`, [`Reply::Git`]) read on a worker (`super::git`); the index,
//! `HEAD`, the branch's ref and the packed refs are watched with the same
//! watch, and any change re-reads them for every buffer of that
//! repository in one job (one load of its index and `HEAD`; a buffer
//! whose read is running reads once more after it, covering every change
//! meanwhile). Windows attaching later get the last read. A window's
//! [`Request::Stage`] applies one hunk to the index on a worker; the
//! stager learns how it went with the fresh versions.
//!
//! # Search
//!
//! [`Request::Search`] runs `stencil_files::search` over the project holding
//! the folder named (its repository's root, else the folder) on a thread of
//! its own, so the workers stay free for opens and saves; its finds go
//! straight to the asking connection as [`Reply::Found`] pieces. A
//! connection has one search at a time: a newer one, [`Request::EndSearch`]
//! or the connection leaving stops it.
//!
//! # Hot exit
//!
//! A dirty buffer is journaled ([`journal`]) a second after its last edit;
//! the journal goes when the buffer is saved, reverted or dropped. A hub
//! starting over a journal directory takes every journal as a dirty,
//! restored buffer (clean again if the disk already holds its text; in
//! conflict if the disk changed since the journal's base). Buffers nobody
//! shows linger: a clean one for [`LINGER`] (a window reconnecting picks it
//! up), a dirty one until it is closed.
//!
//! # Notes
//!
//! A note is a Markdown file the user never names: its path is
//! `note:<id>` ([`NOTE_PREFIX`]), which the hub keeps as
//! `<notes dir>/<id>.md` ([`notes_dir`]: beside the journals, in the host's
//! state directory) and creates on first open. Windows only ever see the
//! `note:` path. The hub saves a note itself, [`AUTOSAVE`] after its last
//! edit (and when its last window closes it, and before it stops), with
//! no check against the disk and no journal (the save is as frequent and
//! as atomic): a note is never dirty. [`Request::DeleteNote`] removes one;
//! Save As turns one into an ordinary file (the note file goes). A note
//! whose deletion never arrived (its window's link was down and the window
//! went away) is found once per hub lifetime by [`Hub::reconcile_notes`]:
//! the daemon hands it the notes its first structure names, and note files
//! nothing names, that are not open and were not written in the last
//! [`ORPHAN_AGE`], go.

use std::{
	collections::{HashMap, VecDeque},
	io,
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicU64, Ordering},
	},
	thread::JoinHandle,
	time::{Duration, Instant},
};

use bytes::Bytes;
use flume::{Receiver, Sender};
use stencil_textbuf::{
	Builder, ChangeSet, Rope,
	encoding::{self, Decoder, Encoding, Meta as TextMeta},
	ot::Server,
};

use super::{
	diff,
	disk::{self, Blocks},
	journal,
	wire::{
		CHUNK, DISK, Disk, DiskChange, EntryKind, Error, GitBases, Meta, NOTE_PREFIX, REPLACE,
		ReplaceError, ReplaceTarget, Reply, Request, SaveFailure, note_id,
	},
};
use crate::{daemon::outbox::Outbox, pb};

/// How long a clean buffer nobody shows is kept for a window reconnecting.
pub const LINGER: Duration = Duration::from_secs(120);

/// The largest file opened as text (larger ones are read by range).
pub const MAX_TEXT: u64 = stencil_code::limits::TEXT;

/// The largest text file opened for editing: larger ones stream to the
/// window read-only ([`stencil_code::limits::Tier::Paged`]).
const MAX_EDITABLE: u64 = stencil_code::limits::EDITABLE;

/// How long after its last edit a dirty buffer is journaled.
const JOURNAL_AFTER: Duration = Duration::from_secs(1);

/// How long after its last edit a note is saved.
pub const AUTOSAVE: Duration = Duration::from_secs(1);

/// How long a note file nothing names must have been left alone before
/// [`Hub::reconcile_notes`] deletes it (a note just created may not be in
/// the structure yet).
pub const ORPHAN_AGE: Duration = Duration::from_secs(600);

/// How long [`Hub::flush`] waits for the hub at most.
const FLUSH_WAIT: Duration = Duration::from_secs(3);

/// How the watcher coalesces a file's events.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
const WATCH_LATENCY: Duration = Duration::from_millis(50);

/// How long an open text file must rest after a change before its buffer
/// is compared with it (a binary's blocks wait as long before they read
/// theirs again).
pub const WATCH_SETTLE: Duration = Duration::from_millis(400);

/// How long a file that never rests keeps its buffer waiting at most.
const WATCH_SETTLE_MAX: Duration = Duration::from_secs(2);

/// Changes kept per buffer for transforming late edits and resuming
/// windows.
const KEEP: usize = 4096;

/// Worker threads for disk work.
const WORKERS: usize = 4;

/// The first connection id [`Hub::attach`] hands out (daemon connections
/// count up from 1).
const IN_PROCESS: u64 = 1 << 62;

/// How a hub reaches one window.
#[derive(Clone)]
pub(crate) enum Sink {
	/// A daemon connection's writer queue: replies go as frames.
	Frames(Outbox),
	/// An in-process window: replies go as values.
	Values(Arc<dyn Fn(Reply) + Send + Sync>),
}

impl Sink {
	/// Sends `reply`.
	pub(crate) fn send(&self, reply: Reply) {
		match self {
			Self::Frames(tx) => {
				if let Some(frame) = frame(&reply) {
					let _ = tx.send(frame);
				}
			},
			Self::Values(put) => put(reply),
		}
	}
}

impl std::fmt::Debug for Sink {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(match self {
			Self::Frames(_) => "Sink::Frames",
			Self::Values(_) => "Sink::Values",
		})
	}
}

/// `reply` as a whole daemon frame (`None`, logged, when it cannot be one).
fn frame(reply: &Reply) -> Option<Bytes> {
	let kind = pb::daemon::reply::Kind::File(pb::files::Reply::from(reply));
	crate::daemon::wire::encode_frame(&pb::daemon::Reply { kind: Some(kind) })
		.map_err(|error| tracing::warn!(%error, "cannot frame a file reply"))
		.ok()
}

/// Sends `reply` to every sink, encoding it once for all frame sinks.
fn broadcast<'a>(sinks: impl IntoIterator<Item = &'a Sink>, reply: &Reply) {
	let mut encoded = None;
	for sink in sinks {
		match sink {
			Sink::Frames(tx) => {
				if let Some(frame) = encoded.get_or_insert_with(|| frame(reply)) {
					let _ = tx.send(frame.clone());
				}
			},
			Sink::Values(put) => put(reply.clone()),
		}
	}
}

/// What a connection may do with files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
	/// Read and write, as its user could in a shell on the host.
	Edit,
	/// Only read: edits and saves are [`Reply::Refused`].
	View,
}

/// `path` on this machine: `~` and `~/…` under the user's home, relative
/// paths from it too; on Windows a Linux path a program in WSL wrote where
/// Windows reaches it ([`crate::pathlink::host_path`]), not on the
/// daemon's drive.
pub(crate) fn expand_home(path: &str) -> PathBuf {
	let home = crate::session::home_dir();
	match path.strip_prefix('~') {
		Some("") => home,
		Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
		_ => crate::pathlink::host_path(Path::new(path)).unwrap_or_else(|| home.join(path)),
	}
}

/// Sends only the generated PNG, with offsets and size relative to it.
fn thumbnail(sink: &Sink, id: u64, path: &Path) -> Result<(), Error> {
	let bitmap = stencil_av::thumbnail::file(path)
		.ok_or_else(|| Error::Io(String::from("no thumbnail available")))?
		.unpremultiply();
	let mut png = Vec::new();
	stencil_image::encode_png(bitmap.width, bitmap.height, &bitmap.pixels, &mut png)?;
	let png = Bytes::from(png);
	for offset in (0..png.len()).step_by(CHUNK) {
		let end = (offset + CHUNK).min(png.len());
		sink.send(Reply::Bytes {
			id,
			offset: offset as u64,
			bytes: png.slice(offset..end),
			size: png.len() as u64,
			last: end == png.len(),
		});
	}
	Ok(())
}

/// The folder a search or replace from `dir` covers: the project holding
/// it, or `dir` alone when `options` ask for that folder only.
fn search_root(dir: &str, options: &stencil_files::search::SearchOptions) -> PathBuf {
	let dir = expand_home(dir);
	if options.folder_only {
		dir
	} else {
		stencil_files::search::project_root(&dir)
	}
}

/// Runs [`Request::Search`] `id` (on its own thread): `query` in the
/// project holding `dir` (or `dir` alone), its finds to `sink` as they
/// come, until `stop`.
fn search(
	sink: &Sink,
	id: u64,
	dir: &str,
	query: &str,
	options: &stencil_files::search::SearchOptions,
	stop: &AtomicBool,
) {
	use stencil_files::search::{self, End, SearchError};

	let root = search_root(dir, options);
	let public = stencil_files::proto::path_string(&root);
	let result =
		search::run_with_options(&root, query, options, stop, &mut |files: Vec<search::File>| {
			sink.send(Reply::Found { id, root: public.clone(), files, done: false, capped: false });
		});
	match result {
		Ok(End::Canceled) => {},
		Ok(end) => sink.send(Reply::Found {
			id,
			root: public,
			files: Vec::new(),
			done: true,
			capped: end == End::Capped,
		}),
		Err(SearchError::Io(error)) => {
			tracing::debug!(root = %root.display(), error = %error, "cannot search project");
			sink.send(Reply::Failed { id, error: error.into() });
		},
		Err(SearchError::InvalidRegex(error)) => {
			sink.send(Reply::Failed { id, error: Error::Io(format!("invalid regex: {error}")) });
		},
	}
}

/// Runs [`Request::WorkspaceSymbols`] `id` on its own thread.
fn workspace_symbols(sink: &Sink, id: u64, dir: &str, query: &str, limit: u32, stop: &AtomicBool) {
	let root = stencil_files::search::project_root(&expand_home(dir));
	let public = stencil_files::proto::path_string(&root);
	match stencil_files::symbols::index_workspace(&root, query, limit as usize, stop) {
		Ok(symbols) => {
			if !stop.load(Ordering::Relaxed) {
				sink.send(Reply::WorkspaceSymbols { id, root: public, symbols, done: true });
			}
		},
		Err(error) => {
			if !stop.load(Ordering::Relaxed) {
				sink.send(Reply::Failed { id, error: error.into() });
			}
		},
	}
}

/// Replaces unopened files on disk safely (decoding with encoding/EOL
/// preservation, checking stat before atomic write).
#[allow(clippy::too_many_arguments, reason = "worker job for project replace")]
fn replace_on_disk(
	sink: &Sink,
	id: u64,
	root: PathBuf,
	query: String,
	replacement: String,
	options: stencil_files::search::SearchOptions,
	targets: Vec<ReplaceTarget>,
	skip_open: stencil_hash::HashSet<PathBuf>,
	mut files_changed: u32,
	mut replacements: u32,
	open_buffers_updated: u32,
	mut errors: Vec<ReplaceError>,
) {
	use stencil_files::search::{self, ReplaceFilter};

	let work: Vec<(String, ReplaceFilter)> = if targets.is_empty() {
		let mut discovered = Vec::new();
		let cancel = AtomicBool::new(false);
		let res = search::run_with_options(&root, &query, &options, &cancel, &mut |batch| {
			for f in batch {
				discovered.push((f.path, ReplaceFilter::All));
			}
		});
		if let Err(err) = res {
			errors.push(ReplaceError { path: String::new(), message: err.to_string() });
			sink.send(Reply::Replaced {
				id,
				files_changed,
				replacements,
				open_buffers_updated,
				errors,
			});
			return;
		}
		discovered
	} else {
		targets.into_iter().map(|t| (t.path, t.filter)).collect()
	};

	for (rel, filter) in work {
		let full = stencil_files::proto::join(&root, rel.as_bytes());
		let canonical = dunce::canonicalize(&full).unwrap_or_else(|_| full.clone());
		if skip_open.contains(&canonical) {
			continue;
		}
		match replace_one_disk_file(&canonical, &query, &replacement, &options, &filter) {
			Ok(0) => {},
			Ok(count) => {
				files_changed += 1;
				replacements += count as u32;
			},
			Err(message) => {
				errors.push(ReplaceError { path: rel, message });
			},
		}
	}

	sink.send(Reply::Replaced { id, files_changed, replacements, open_buffers_updated, errors });
}

/// Reads, replaces and atomically writes one unopened file on disk with a
/// stat/hash safety check against concurrent external changes.
fn replace_one_disk_file(
	path: &Path,
	query: &str,
	replacement: &str,
	options: &stencil_files::search::SearchOptions,
	filter: &stencil_files::search::ReplaceFilter,
) -> Result<usize, String> {
	let (mut blocks, stat) = Blocks::open(path).map_err(|e| e.to_string())?;
	if stat.kind != EntryKind::File {
		return Ok(0);
	}
	if stat.read_only {
		return Err(String::from("file is read-only"));
	}
	if stat.size > MAX_EDITABLE {
		return Err(String::from("file is too large to replace"));
	}
	let mut decoder = Decoder::new();
	let mut text = String::new();
	let mut first = true;
	loop {
		let (block, last) = blocks.next().map_err(|e| e.to_string())?;
		if first && stencil_filetype::sniff_binary(&block) {
			return Ok(0);
		}
		first = false;
		let Ok(chunk) = decoder.feed(block, last) else {
			decoder = Decoder::with_encoding(encoding::WINDOWS_1252);
			text.clear();
			blocks.rewind().map_err(|e| e.to_string())?;
			continue;
		};
		text.push_str(&chunk);
		if last {
			break;
		}
	}
	let text_meta = decoder.finish();
	let base_disk = stat.disk(blocks.finish());

	let Some(computed) =
		stencil_files::search::compute_replacements(&text, query, replacement, options, filter)
			.map_err(|e| e.to_string())?
	else {
		return Ok(0);
	};

	// Disk safety check: verify the file did not change between read and write.
	let now_stat = disk::stat(path).map_err(|e| e.to_string())?;
	if !now_stat.same(&base_disk) {
		let (_, now_hash) = disk::hash(path).map_err(|e| e.to_string())?;
		if now_hash != base_disk.hash {
			return Err(String::from("file changed on disk during replace"));
		}
	}

	let new_rope = Rope::from(computed.new_text.as_str());
	let target = disk::target(path).map_err(|e| e.to_string())?;
	disk::save(&target, encoding::encode(&new_rope, &text_meta)).map_err(|e| e.to_string())?;
	Ok(computed.count)
}

/// Where a hub journaling into `journals` keeps its notes.
///
/// Beside them,
/// `buffers` → `notes` (the daemon's state directory), `window-buffers` →
/// `window-notes` (a window without a daemon), else `<journals>-notes`.
/// A hub without journals keeps its notes in a temporary directory of its
/// own, removed when it stops.
pub fn notes_dir(journals: &Path) -> PathBuf {
	let name = journals
		.file_name()
		.map_or_default(|n| n.to_string_lossy().into_owned());
	let notes = if name.contains("buffers") {
		name.replacen("buffers", "notes", 1)
	} else {
		format!("{name}-notes")
	};
	journals.with_file_name(notes)
}

/// Where a hub keeps its notes.
struct Notes {
	/// The directory.
	dir:       PathBuf,
	/// It is the hub's own temporary directory (removed when it stops).
	temporary: bool,
}

impl Notes {
	/// The notes of a hub journaling into `journals` ([`notes_dir`]).
	fn new(journals: Option<&Path>) -> Self {
		/// Tells temporary directories of one process apart.
		static NEXT: AtomicU64 = AtomicU64::new(0);
		if let Some(journals) = journals {
			Self { dir: notes_dir(journals), temporary: false }
		} else {
			let n = NEXT.fetch_add(1, Ordering::Relaxed);
			let name = format!("tern-notes-{}-{n}", std::process::id());
			Self { dir: std::env::temp_dir().join(name), temporary: true }
		}
	}

	/// The file of note `id`.
	fn file(&self, id: &str) -> PathBuf {
		self.dir.join(format!("{id}.md"))
	}
}

/// Removes the note files (`<id>.md`) in `dir` whose id is not in `keep`
/// and that were not written for `age`.
fn remove_orphans(dir: &Path, keep: &[String], age: Duration) {
	let entries = match std::fs::read_dir(dir) {
		Ok(entries) => entries,
		Err(error) => {
			if error.kind() != io::ErrorKind::NotFound {
				tracing::warn!(path = %dir.display(), error = %error, "cannot list orphan notes");
			}
			return;
		},
	};
	let now = std::time::SystemTime::now();
	for entry in entries.filter_map(|entry| {
		entry
			.inspect_err(|error| {
				tracing::warn!(path = %dir.display(), error = %error, "cannot inspect orphan note");
			})
			.ok()
	}) {
		let path = entry.path();
		let Some(id) = path
			.file_name()
			.and_then(|n| n.to_str())
			.and_then(|n| n.strip_suffix(".md"))
		else {
			continue;
		};
		if keep.iter().any(|k| k == id) {
			continue;
		}
		let old = entry
			.metadata()
			.and_then(|m| m.modified())
			.inspect_err(|error| {
				tracing::warn!(path = %path.display(), error = %error,
					"cannot read orphan note metadata");
			})
			.is_ok_and(|at| now.duration_since(at).is_ok_and(|d| d >= age));
		if old && let Err(error) = std::fs::remove_file(&path) {
			tracing::warn!(path = %path.display(), error = %error, "cannot remove orphan note");
		}
	}
}

/// The ids of every note path (`"note:<id>"`, quoted) in `text`: the
/// notes a published structure names.
pub fn note_ids_in(text: &str) -> Vec<String> {
	let quoted = format!("\"{NOTE_PREFIX}");
	let mut ids = Vec::new();
	let mut rest = text;
	while let Some(at) = rest.find(&quoted) {
		rest = &rest[at + 1..];
		let end = rest.find('"').unwrap_or(rest.len());
		if let Some(id) = note_id(&rest[..end]) {
			ids.push(id.to_owned());
		}
		rest = &rest[end..];
	}
	ids
}

/// Creates note file `path` (and its private directory) when missing.
fn create_note(path: &Path) -> io::Result<()> {
	if let Some(dir) = path.parent() {
		stencil_os::fs::private_dirs().recursive(true).create(dir)?;
	}
	match std::fs::File::create_new(path) {
		Ok(_) => Ok(()),
		Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
		Err(e) => Err(e),
	}
}

/// The path the file at `path` opens as, and whether it exists: its
/// canonical path. A missing one fails unless `create`: then it is where
/// its first save writes it, and when its folder is missing too the plain
/// absolute path, whose save creates the folders (a notebook's first
/// checkpoint, in a `.ipynb_checkpoints/` not made yet).
fn resolve(path: &Path, create: bool) -> io::Result<(PathBuf, bool)> {
	match dunce::canonicalize(path) {
		Ok(canonical) => Ok((canonical, true)),
		Err(e) if e.kind() == io::ErrorKind::NotFound && create => match disk::target(path) {
			Ok(target) => Ok((target, false)),
			Err(e) if e.kind() == io::ErrorKind::NotFound => {
				std::path::absolute(path).map(|p| (p, false))
			},
			Err(e) => Err(e),
		},
		Err(e) => Err(e),
	}
}

/// Whether this user may create a file at missing `path`: its nearest
/// folder that exists is writable (the save creates the ones between).
fn creatable(path: &Path) -> bool {
	path
		.ancestors()
		.skip(1)
		.find(|dir| !dir.as_os_str().is_empty() && dir.exists())
		.is_some_and(disk::dir_writable)
}

/// A handle on a running hub; dropping it stops the hub (journaling every
/// dirty buffer first).
pub struct Hub {
	/// The hub thread's inbox.
	tx:        Sender<Msg>,
	/// The hub thread.
	thread:    Option<JoinHandle<()>>,
	/// The next in-process connection id ([`Hub::attach`]).
	next_conn: AtomicU64,
}

impl std::fmt::Debug for Hub {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Hub").finish_non_exhaustive()
	}
}

impl Hub {
	/// Starts a hub journaling into `journals` (`None`: no hot exit) and
	/// restoring the journals found there; its notes live in the
	/// [`notes_dir`] of `journals`.
	///
	/// # Errors
	/// When its threads cannot start.
	pub fn start(journals: Option<PathBuf>) -> io::Result<Self> {
		let (tx, rx) = flume::unbounded();
		let pool = Pool::start(WORKERS)?;
		let watch = watcher(&tx);
		let back = tx.clone();
		let notes = Notes::new(journals.as_deref());
		let thread = stencil_thread::Builder::new("tern-files-hub", stencil_thread::Qos::User)
			.spawn(move || {
				tracing::info!("file hub started");
				let mut state = State::new(back, pool, watch, journals, notes);
				state.restore();
				state.run(&rx);
				tracing::info!("file hub stopped");
			})?;
		Ok(Self { tx, thread: Some(thread), next_conn: AtomicU64::new(IN_PROCESS) })
	}

	/// Writes what is not on disk yet (notes saved, other unsaved buffers
	/// journaled) and returns once written, or after a few seconds: a
	/// process quitting calls it so the last second of typing survives.
	pub fn flush(&self) {
		let (done, wait) = flume::unbounded();
		if self.tx.send(Msg::Flush(done)).is_ok()
			&& let Err(error) = wait.recv_timeout(FLUSH_WAIT)
		{
			tracing::error!(error = %error, "file hub flush did not finish");
		}
	}

	/// Deletes the note files no block names any more, once per hub
	/// lifetime (later calls do nothing): every note not in `keep` (their
	/// ids), not open and not written for [`ORPHAN_AGE`].
	pub fn reconcile_notes(&self, keep: Vec<String>) {
		let _ = self.tx.send(Msg::Reconcile(keep));
	}

	/// An in-process window joins with `access`, its replies going to
	/// `sink`: its connection id (apart from any daemon connection's).
	pub(crate) fn attach(&self, access: Access, sink: Sink) -> u64 {
		let conn = self.next_conn.fetch_add(1, Ordering::Relaxed);
		self.join(conn, access, sink);
		conn
	}

	/// Connection `conn` joins with `access`; replies to it go to `sink`.
	pub(crate) fn join(&self, conn: u64, access: Access, sink: Sink) {
		let _ = self.tx.send(Msg::Join(conn, access, sink));
	}

	/// Connection `conn` is gone: the buffers it showed stay for it to
	/// resume (a clean one for [`LINGER`]).
	pub fn leave(&self, conn: u64) {
		let _ = self.tx.send(Msg::Leave(conn));
	}

	/// Connection `conn` asks `request`.
	pub fn request(&self, conn: u64, request: Request) {
		let _ = self.tx.send(Msg::Request(conn, request));
	}
}

impl Drop for Hub {
	fn drop(&mut self) {
		let _ = self.tx.send(Msg::Stop);
		if let Some(thread) = self.thread.take() {
			let _ = thread.join();
		}
	}
}

/// The per-file watch, reporting to the hub thread (`None` where the
/// platform has no watching, or it could not start: buffers then follow
/// the disk only when saved or reverted).
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn watcher(tx: &Sender<Msg>) -> Option<stencil_os::watch::FileWatch> {
	use stencil_os::watch::{self, Event};
	let tx = tx.clone();
	let sink = move |events: Vec<Event>| {
		let paths = events
			.into_iter()
			.filter_map(|event| match event {
				Event::File(path) | Event::Removed(path) | Event::Rescan(path) => Some(path),
				Event::Dir(_) => None,
			})
			.collect();
		let _ = tx.send(Msg::Watch(paths));
	};
	watch::files(WATCH_LATENCY, sink)
		.inspect_err(|error| {
			tracing::warn!(error = %error, "cannot watch open files");
		})
		.ok()
}

/// No per-file watching on this platform (iOS hosts no daemon).
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
const fn watcher(_: &Sender<Msg>) -> Option<NoWatch> {
	None
}

/// Stands in for the watch where there is none.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
struct NoWatch;

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
impl NoWatch {
	/// Nothing to watch with.
	#[expect(clippy::unused_self, reason = "the platform watch's signature")]
	const fn add(&self, _: &Path) {}

	/// Nothing to stop.
	#[expect(clippy::unused_self, reason = "the platform watch's signature")]
	const fn remove(&self, _: &Path) {}
}

/// The watch type of this platform.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
type Watch = stencil_os::watch::FileWatch;
/// The watch type of this platform.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
type Watch = NoWatch;

/// A job for a worker.
type Job = Box<dyn FnOnce() + Send>;

/// The disk workers.
struct Pool {
	/// Their queue.
	tx:      Option<Sender<Job>>,
	/// The threads.
	threads: Vec<JoinHandle<()>>,
}

impl Pool {
	/// Starts `n` workers.
	fn start(n: usize) -> io::Result<Self> {
		let (tx, rx) = flume::unbounded::<Job>();
		let threads = (0..n)
			.map(|_| {
				let rx = rx.clone();
				stencil_thread::Builder::new("tern-files-disk", stencil_thread::Qos::User).spawn(
					move || {
						tracing::debug!("file disk worker started");
						while let Ok(job) = rx.recv() {
							job();
						}
						tracing::debug!("file disk worker stopped");
					},
				)
			})
			.collect::<io::Result<_>>()?;
		Ok(Self { tx: Some(tx), threads })
	}

	/// Runs `job` on a worker.
	fn run(&self, job: impl FnOnce() + Send + 'static) {
		if let Some(tx) = &self.tx
			&& let Err(error) = tx.send(Box::new(job))
		{
			tracing::error!(error = %error, "file disk worker queue closed");
		}
	}

	/// Finishes the queued jobs and stops the workers.
	fn finish(&mut self) {
		self.tx = None;
		for thread in self.threads.drain(..) {
			if thread.join().is_err() {
				tracing::error!("file disk worker panicked");
			}
		}
	}
}

/// What the hub thread hears.
enum Msg {
	/// A connection joined.
	Join(u64, Access, Sink),
	/// A connection left.
	Leave(u64),
	/// A connection's request.
	Request(u64, Request),
	/// A query worker resolved an alias to a different hub key.
	QuerySnapshot(PathBuf, Sender<Option<Rope>>),
	/// An open's path was resolved.
	Resolved {
		/// The connection.
		conn:   u64,
		/// Its request id.
		id:     u64,
		/// The canonical path, and whether the file exists.
		result: Result<(PathBuf, bool), Error>,
		/// The note it is (its id), for a `note:` path.
		note:   Option<String>,
	},
	/// Write what is not on disk yet, then say so.
	Flush(Sender<()>),
	/// Delete orphaned notes: every one but these ids.
	Reconcile(Vec<String>),
	/// A file finished loading (or failed to).
	Loaded {
		/// The buffer.
		handle: u64,
		/// What was read.
		result: Result<Loaded, Error>,
	},
	/// A window has the snapshot of `handle` at `version`.
	Attached {
		/// The buffer.
		handle:  u64,
		/// The connection.
		conn:    u64,
		/// Its replica.
		replica: u64,
		/// The snapshot's version.
		version: u64,
	},
	/// A save finished.
	Saved {
		/// The buffer.
		handle:  u64,
		/// The version written.
		version: u64,
		/// The connection that saved.
		conn:    u64,
		/// Save As: the new path.
		to:      Option<PathBuf>,
		/// What happened.
		result:  Result<disk::Written, SaveFailure>,
	},
	/// Watched files changed.
	#[cfg_attr(
		not(any(target_os = "macos", target_os = "linux", windows)),
		expect(dead_code, reason = "no watcher sends it here")
	)]
	Watch(Vec<PathBuf>),
	/// A [`Request::Watch`]'s path was resolved.
	Watching {
		/// The connection.
		conn: u64,
		/// Its watch id.
		id:   u64,
		/// The canonical path (the absolute one of a missing file).
		path: PathBuf,
	},
	/// Buffers' stored versions were read: each buffer and what was read.
	Git(Vec<(u64, super::git::Read)>),
	/// A hunk was staged into a buffer's file's index and its stored
	/// versions read again.
	Staged {
		/// The buffer.
		handle: u64,
		/// What was read.
		read:   super::git::Read,
		/// The connection that staged.
		conn:   u64,
		/// How it went.
		result: Result<(), String>,
	},
	/// A buffer was compared with its file.
	Checked {
		/// The buffer.
		handle:  u64,
		/// The version compared.
		version: u64,
		/// What was found.
		check:   Check,
	},
	/// A journal was written (or failed to be).
	Journaled {
		/// The buffer.
		handle:  u64,
		/// The path it was written for.
		path:    PathBuf,
		/// The version written; `None` when writing failed.
		version: Option<u64>,
	},
	/// Stop (journal what is dirty).
	Stop,
}

/// A loaded file.
struct Loaded {
	/// Its text.
	rope:      Rope,
	/// How it decoded.
	text:      TextMeta,
	/// With replacements.
	lossy:     bool,
	/// The file as read.
	disk:      Disk,
	/// This user may not write it.
	read_only: bool,
	/// The last chunk, for the opener (sent by the hub thread so it
	/// precedes any change to the buffer).
	last:      Option<Reply>,
}

/// What comparing a buffer with its file found.
enum Check {
	/// Nothing changed.
	Unchanged,
	/// Touched: same content, new stat.
	Touched(Disk),
	/// The disk holds the buffer's text (a restored journal already saved,
	/// another program wrote what a dirty buffer holds).
	Holds(Disk),
	/// The file is gone.
	Deleted,
	/// The content to follow is binary: there is no text to follow.
	Binary,
	/// Different content under unsaved edits (or a restored journal's).
	Modified(Disk),
	/// The content to follow: the change from the compared version, the
	/// file and how it decoded.
	Reload {
		/// From the compared version to the file's content.
		changes: ChangeSet,
		/// The file.
		disk:    Disk,
		/// How it decoded.
		text:    TextMeta,
		/// With replacements.
		lossy:   bool,
	},
	/// The file could not be read.
	Failed(Error),
}

/// A change of a buffer's file on disk its windows were told of and that
/// is not resolved yet (told again to windows that open it later).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outside {
	/// Its content changed under a dirty buffer.
	Modified(Disk),
	/// It was removed.
	Deleted,
}

impl Outside {
	/// The reply telling it, at buffer version `version`.
	const fn reply(self, handle: u64, version: u64) -> Reply {
		match self {
			Self::Modified(disk) => {
				Reply::Changed { handle, version, disk: Some(disk), kind: DiskChange::Modified }
			},
			Self::Deleted => Reply::Changed { handle, version, disk: None, kind: DiskChange::Deleted },
		}
	}
}

/// A window's copy of a buffer.
struct Replica {
	/// Its id: the origin of its changes.
	id:   u64,
	/// The connection showing it (`None` while it is away).
	conn: Option<u64>,
	/// The last sequence number applied.
	seq:  u64,
}

/// A logged change.
struct Logged {
	/// The version it made.
	version: u64,
	/// Its origin.
	origin:  u64,
	/// The origin's sequence number.
	seq:     u64,
	/// The change.
	changes: ChangeSet,
}

/// A window waiting for a buffer that is loading.
struct Waiter {
	/// The connection.
	conn:    u64,
	/// Its request id.
	id:      u64,
	/// Its replica.
	replica: u64,
	/// The load streams to it (the others get a snapshot once it is done).
	opener:  bool,
}

/// A save to run after the one running.
struct SaveRequest {
	/// The connection saving ([`AUTO`]: the hub itself, saving a note).
	conn:        u64,
	/// Save As.
	to:          Option<String>,
	/// Overwrite this disk content.
	over:        Option<u64>,
	/// Create missing parent directories.
	create_dirs: bool,
}

/// The connection a note's own saves run as (failures go to every window
/// showing it).
const AUTO: u64 = 0;

impl SaveRequest {
	/// A note's own save.
	const fn auto() -> Self {
		Self { conn: AUTO, to: None, over: None, create_dirs: true }
	}
}

/// One open file.
struct Entry {
	/// Its canonical path.
	path:       PathBuf,
	/// It is a note: its id (windows know it as `note:<id>`).
	note:       Option<String>,
	/// When a note's own save is due.
	save_at:    Option<Instant>,
	/// Its last window closed it: it goes once its save is written.
	closing:    bool,
	/// A note deleted while loading or saving: it goes (with its file)
	/// once that is done.
	delete:     bool,
	/// Still loading (the windows waiting, besides the one it streams to).
	loading:    Option<Vec<Waiter>>,
	/// The text.
	rope:       Rope,
	/// Sequences changes.
	server:     Server,
	/// The recent changes.
	log:        VecDeque<Logged>,
	/// How the file decodes.
	text:       TextMeta,
	/// It decoded with replacements.
	lossy:      bool,
	/// The disk the buffer last matched (`None`: a new file).
	disk:       Option<Disk>,
	/// The version that matched it (`None`: dirty since opened).
	clean:      Option<u64>,
	/// Its text came from a journal.
	restored:   bool,
	/// This user may not write the file.
	read_only:  bool,
	/// The disk change last reported and not resolved.
	seen:       Option<Outside>,
	/// The windows' copies.
	replicas:   Vec<Replica>,
	/// A save runs.
	saving:     bool,
	/// A save to run after it.
	save_next:  Option<SaveRequest>,
	/// A comparison with the disk runs.
	checking:   bool,
	/// The disk changed again meanwhile.
	recheck:    bool,
	/// The watcher saw the file change and the buffer is not compared with
	/// it yet: when the first such batch came, and the last.
	settling:   Option<(Instant, Instant)>,
	/// When the journal is due.
	journal_at: Option<Instant>,
	/// A journal is being written.
	journaling: bool,
	/// The version the journal on disk holds.
	journaled:  Option<u64>,
	/// Since when nobody shows it.
	idle_since: Option<Instant>,
	/// Its stored versions as last read (`None`: in no repository, or not
	/// read yet).
	git:        Option<GitBases>,
	/// They were read once (windows are told the first read, whatever it
	/// found, so they know when it is done).
	git_known:  bool,
	/// The repository files watched for it ([`super::git::Read::files`]).
	probes:     Vec<PathBuf>,
	/// A read of its stored versions runs.
	git_busy:   bool,
	/// Another read is due when it lands.
	git_again:  bool,
}

impl Entry {
	/// A buffer of `rope`.
	const fn new(path: PathBuf, rope: Rope, text: TextMeta) -> Self {
		let server = Server::new(rope.len());
		Self {
			path,
			note: None,
			save_at: None,
			closing: false,
			delete: false,
			loading: None,
			rope,
			server,
			log: VecDeque::new(),
			text,
			lossy: false,
			disk: None,
			clean: Some(0),
			restored: false,
			read_only: false,
			seen: None,
			replicas: Vec::new(),
			saving: false,
			save_next: None,
			checking: false,
			recheck: false,
			settling: None,
			journal_at: None,
			journaling: false,
			journaled: None,
			idle_since: None,
			git: None,
			git_known: false,
			probes: Vec::new(),
			git_busy: false,
			git_again: false,
		}
	}

	/// The current version.
	const fn version(&self) -> u64 {
		self.server.version()
	}

	/// The buffer matches the disk.
	fn is_clean(&self) -> bool {
		self.clean == Some(self.version())
	}

	/// When its changed file counts as rested and the buffer is compared
	/// with it: [`WATCH_SETTLE`] after the watcher's last batch, and no
	/// later than [`WATCH_SETTLE_MAX`] after the first (a file written
	/// without pause).
	fn settled_at(&self) -> Option<Instant> {
		self
			.settling
			.map(|(first, last)| (last + WATCH_SETTLE).min(first + WATCH_SETTLE_MAX))
	}

	/// The oldest version the log reaches back to.
	fn log_base(&self) -> u64 {
		self
			.log
			.front()
			.map_or_else(|| self.version(), |l| l.version - 1)
	}

	/// Its path as windows know it: `note:<id>` for a note, else the
	/// canonical path.
	fn public(&self) -> String {
		match &self.note {
			Some(id) => format!("{NOTE_PREFIX}{id}"),
			None => self.path.to_string_lossy().into_owned(),
		}
	}

	/// What a window with `access` is told about it.
	fn meta(&self, access: Access) -> Meta {
		Meta {
			path:      self.public(),
			text:      self.text,
			lossy:     self.lossy,
			read_only: self.read_only || access == Access::View,
			clean:     self.is_clean(),
			restored:  self.restored,
			disk:      self.disk,
		}
	}

	/// The replica connection `conn` shows.
	fn replica_of(&mut self, conn: u64) -> Option<&mut Replica> {
		self.replicas.iter_mut().find(|r| r.conn == Some(conn))
	}

	/// Whether a window shows it.
	fn shown(&self) -> bool {
		self.replicas.iter().any(|r| r.conn.is_some())
	}

	/// Applies and logs the sequenced edit, keeping the language server in
	/// step regardless of which editor, disk watcher or bulk replace made it.
	fn apply(
		&mut self,
		lsp: &super::lsp::HubLsp,
		version: u64,
		origin: u64,
		seq: u64,
		changes: ChangeSet,
	) {
		let before = self.note.is_none().then(|| self.rope.snapshot());
		changes.apply(&mut self.rope);
		if let Some(before) = before {
			lsp.did_change(&self.path, version, &before, &changes, self.rope.snapshot());
		}
		self.log.push_back(Logged { version, origin, seq, changes });
		if self.log.len() > KEEP {
			self.log.pop_front();
			let base = self.log_base();
			self.server.trim(base);
		}
	}
}

/// A connection.
struct Conn {
	/// What it may do.
	access: Access,
	/// Where its replies go.
	sink:   Sink,
}

/// The hub thread's state.
struct State {
	/// Its own inbox, for workers to report to.
	tx:             Sender<Msg>,
	/// The workers.
	pool:           Pool,
	/// The file watch.
	watch:          Option<Watch>,
	/// Where journals go.
	journals:       Option<PathBuf>,
	/// Where notes live.
	notes:          Notes,
	/// Connections by id.
	conns:          HashMap<u64, Conn>,
	/// Buffers by handle.
	files:          HashMap<u64, Entry>,
	/// Handles by canonical path.
	paths:          HashMap<PathBuf, u64>,
	/// The next handle.
	next_handle:    u64,
	/// The next replica id.
	next_replica:   u64,
	/// Orphaned notes were looked for.
	reconciled:     bool,
	/// Repository files watched for buffers' stored versions, and how many
	/// buffers watch each.
	git_watch:      HashMap<PathBuf, usize>,
	/// Files followed without a buffer ([`Request::Watch`]) by connection
	/// and watch id.
	watched:        HashMap<(u64, u64), PathBuf>,
	/// Each connection's running search ([`Request::Search`]): its id and
	/// the flag that stops it.
	searches:       HashMap<u64, (u64, Arc<AtomicBool>)>,
	/// Each connection's running workspace symbol query.
	symbol_queries: HashMap<u64, (u64, Arc<AtomicBool>)>,
	/// Daemon-side language server manager (default disabled).
	lsp:            super::lsp::HubLsp,
}

/// Only the hub can see ready buffers, including a new file with no disk copy.
pub(super) struct QueryInput {
	path: PathBuf,
	open: Option<Rope>,
	hub:  Sender<Msg>,
}

impl QueryInput {
	/// Runs on the query worker. Most requests already use the hub's key.
	pub(super) fn resolve(
		self,
		stop: &flume::Receiver<()>,
	) -> Result<(PathBuf, Option<Rope>), String> {
		if self.open.is_some() {
			return Ok((self.path, self.open));
		}
		let (path, _) = resolve(&self.path, true)
			.map_err(|e| super::lsp::query_file_error(&self.path, e.into()))?;
		if path == self.path {
			return Ok((path, None));
		}
		let (tx, rx) = flume::bounded(1);
		let closed = || String::from("closed: file hub stopped");
		self
			.hub
			.send(Msg::QuerySnapshot(path.clone(), tx))
			.map_err(|_| closed())?;
		let open = flume::Selector::new()
			// The selector can miss a reply sent as it looked, and see only that
			// its sender hung up after.
			.recv(&rx, |reply| reply.ok().or_else(|| rx.try_recv().ok()).ok_or_else(closed))
			.recv(stop, |_| Err(String::from("canceled: query canceled")))
			.wait()?;
		Ok((path, open))
	}
}

impl State {
	/// A hub with no buffers.
	fn new(
		tx: Sender<Msg>,
		pool: Pool,
		watch: Option<Watch>,
		journals: Option<PathBuf>,
		notes: Notes,
	) -> Self {
		Self {
			tx,
			pool,
			watch,
			journals,
			notes,
			conns: HashMap::new(),
			files: HashMap::new(),
			paths: HashMap::new(),
			next_handle: 1,
			next_replica: 1,
			reconciled: false,
			git_watch: HashMap::new(),
			watched: HashMap::new(),
			searches: HashMap::new(),
			symbol_queries: HashMap::new(),
			lsp: super::lsp::HubLsp::new(),
		}
	}

	/// Takes every journal as a dirty buffer, then compares each with its
	/// file.
	fn restore(&mut self) {
		let _span = tracing::debug_span!("file_hub_restore").entered();
		let Some(dir) = &self.journals else {
			return;
		};
		for journal::Journal { meta, rope } in journal::load(dir) {
			let path = PathBuf::from(&meta.path);
			if self.paths.contains_key(&path) {
				continue;
			}
			let handle = self.next_handle;
			self.next_handle += 1;
			let mut entry = Entry::new(path.clone(), rope, meta.text);
			entry.lossy = meta.lossy;
			entry.disk = meta.disk;
			entry.clean = None;
			entry.restored = true;
			entry.journaled = Some(0);
			entry.idle_since = Some(Instant::now());
			if let Some(watch) = &self.watch {
				watch.add(&path);
			}
			self.paths.insert(path, handle);
			self.files.insert(handle, entry);
			self.check(handle, CheckKind::Restore);
		}
	}

	/// The loop: messages, LSP events, then files that rested, due journals and
	/// lingering buffers.
	fn run(&mut self, rx: &Receiver<Msg>) {
		enum Wake {
			Msg(Result<Msg, flume::RecvError>),
			Lsp(Result<stencil_lsp::ManagerEvent, flume::RecvError>),
		}
		loop {
			let lsp_rx = self.lsp.events().clone();
			let deadline = self
				.next_deadline()
				.unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
			let woke = flume::Selector::new()
				.recv(rx, Wake::Msg)
				.recv(&lsp_rx, Wake::Lsp)
				.wait_deadline(deadline);
			match woke {
				Ok(Wake::Msg(Ok(Msg::Stop) | Err(_))) => break,
				Ok(Wake::Msg(Ok(msg))) => self.handle(msg),
				Ok(Wake::Lsp(Ok(ev))) => self.handle_lsp_event(ev),
				Ok(Wake::Lsp(Err(_))) => {},
				Err(flume::select::SelectError::Timeout) => {},
			}
			self.timers();
		}
		self.stop(rx);
	}

	/// Forwards an LSP manager event (diagnostics or server status) to windows.
	fn handle_lsp_event(&mut self, ev: stencil_lsp::ManagerEvent) {
		match ev {
			stencil_lsp::ManagerEvent::Diagnostics { path, diagnostics } => {
				let canonical = dunce::canonicalize(&path).unwrap_or(path);
				let Some(&handle) = self.paths.get(&canonical) else {
					return;
				};
				let Some(entry) = self.files.get(&handle) else {
					return;
				};
				let converted = super::lsp::convert_diagnostics(&entry.rope, diagnostics);
				self.broadcast(handle, &Reply::LspDiagnostics { handle, diagnostics: converted });
			},
			stencil_lsp::ManagerEvent::Status { path, info } => {
				if let Some(&handle) = self.paths.get(&path) {
					self.broadcast(handle, &super::lsp::status_reply(handle, info));
				}
			},
		}
	}

	/// When a changed file has rested, a journal or a note's save is due,
	/// or a lingering buffer expires.
	fn next_deadline(&self) -> Option<Instant> {
		self
			.files
			.values()
			.flat_map(|e| {
				let linger = e.idle_since.filter(|_| e.is_clean()).map(|at| at + LINGER);
				[
					e.settled_at(),
					e.journal_at.filter(|_| !e.journaling),
					e.save_at.filter(|_| !e.saving),
					linger,
				]
			})
			.flatten()
			.min()
	}

	/// Compares the buffers whose changed file has rested, writes due
	/// journals and notes, and drops expired buffers.
	fn timers(&mut self) {
		let now = Instant::now();
		let settled: Vec<u64> = self
			.files
			.iter()
			.filter(|(_, e)| e.settled_at().is_some_and(|at| at <= now))
			.map(|(&h, _)| h)
			.collect();
		for handle in settled {
			if let Some(entry) = self.files.get_mut(&handle) {
				entry.settling = None;
			}
			self.changed_on_disk(handle);
		}
		let due: Vec<u64> = self
			.files
			.iter()
			.filter(|(_, e)| !e.journaling && e.journal_at.is_some_and(|at| at <= now))
			.map(|(&h, _)| h)
			.collect();
		for handle in due {
			self.write_journal(handle);
		}
		let notes: Vec<u64> = self
			.files
			.iter()
			.filter(|(_, e)| !e.saving && e.save_at.is_some_and(|at| at <= now))
			.map(|(&h, _)| h)
			.collect();
		for handle in notes {
			self.start_save(handle, SaveRequest::auto());
		}
		let expired: Vec<u64> = self
			.files
			.iter()
			.filter(|(_, e)| {
				e.loading.is_none()
					&& !e.saving
					&& !e.journaling
					&& e.is_clean()
					&& e.idle_since.is_some_and(|at| at + LINGER <= now)
			})
			.map(|(&h, _)| h)
			.collect();
		for handle in expired {
			self.drop_entry(handle);
		}
	}

	/// Applies one message.
	fn handle(&mut self, msg: Msg) {
		let _span = tracing::trace_span!("file_hub_message").entered();
		match msg {
			Msg::Join(conn, access, sink) => {
				self.conns.insert(conn, Conn { access, sink });
			},
			Msg::Leave(conn) => self.leave(conn),
			Msg::Request(conn, request) => self.request(conn, request),
			Msg::QuerySnapshot(path, tx) => {
				let _ = tx.send(self.query_snapshot(&path));
			},
			Msg::Resolved { conn, id, result, note } => self.resolved(conn, id, result, note),
			Msg::Reconcile(keep) => self.reconcile(keep),
			Msg::Flush(done) => {
				self.flush();
				let _ = done.send(());
			},
			Msg::Loaded { handle, result } => self.loaded(handle, result),
			Msg::Attached { handle, conn, replica, version } => {
				self.attached(handle, conn, replica, version);
			},
			Msg::Saved { handle, version, conn, to, result } => {
				self.saved(handle, version, conn, to, result);
			},
			Msg::Watch(paths) => {
				tracing::debug!(count = paths.len(), "file watcher batch received");
				let mut git = false;
				let now = Instant::now();
				for path in &paths {
					if let Some(handle) = self.paths.get(path)
						&& let Some(entry) = self.files.get_mut(handle)
					{
						let first = entry.settling.map_or(now, |(first, _)| first);
						entry.settling = Some((first, now));
					}
					git |= self.git_watch.contains_key(path);
				}
				for (&(conn, id), path) in &self.watched {
					if paths.contains(path) {
						self.tell_stat(conn, id, path);
					}
				}
				if git {
					let stale: Vec<u64> = self
						.files
						.iter()
						.filter(|(_, e)| e.probes.iter().any(|f| paths.contains(f)))
						.map(|(&h, _)| h)
						.collect();
					self.read_git(stale);
				}
			},
			Msg::Git(reads) => {
				let again: Vec<u64> = reads
					.into_iter()
					.filter_map(|(handle, read)| self.git_read(handle, read, None).then_some(handle))
					.collect();
				self.read_git(again);
			},
			Msg::Staged { handle, read, conn, result } => {
				if self.git_read(handle, read, Some((conn, result))) {
					self.read_git([handle]);
				}
			},
			Msg::Watching { conn, id, path } => {
				// Unwatched (or its connection gone) while it resolved.
				let Some(watched) = self.watched.get_mut(&(conn, id)) else {
					return;
				};
				watched.clone_from(&path);
				if let Some(watch) = &self.watch {
					watch.add(&path);
				}
				self.tell_stat(conn, id, &path);
			},
			Msg::Checked { handle, version, check } => self.checked(handle, version, check),
			Msg::Journaled { handle, path, version } => self.journaled(handle, &path, version),
			Msg::Stop => {},
		}
	}

	/// Connection `conn` left: its replicas wait for it.
	fn leave(&mut self, conn: u64) {
		self.conns.remove(&conn);
		self.lsp.disconnected(conn);
		if let Some((_, stop)) = self.searches.remove(&conn) {
			stop.store(true, Ordering::Relaxed);
		}
		if let Some((_, stop)) = self.symbol_queries.remove(&conn) {
			stop.store(true, Ordering::Relaxed);
		}
		let gone: Vec<PathBuf> = self
			.watched
			.extract_if(|&(c, _), _| c == conn)
			.map(|(_, path)| path)
			.collect();
		for path in gone {
			self.unwatch(&path);
		}
		let now = Instant::now();
		for entry in self.files.values_mut() {
			for replica in &mut entry.replicas {
				if replica.conn == Some(conn) {
					replica.conn = None;
				}
			}
			if let Some(waiters) = &mut entry.loading {
				waiters.retain(|w| w.conn != conn);
			}
			if !entry.shown() && entry.idle_since.is_none() {
				entry.idle_since = Some(now);
			}
		}
	}

	/// Stops the OS watch on `path` unless a buffer, a repository read or a
	/// window's [`Request::Watch`] still follows it.
	fn unwatch(&self, path: &Path) {
		let needed = self.paths.contains_key(path)
			|| self.git_watch.contains_key(path)
			|| self.watched.values().any(|p| p == path);
		if !needed && let Some(watch) = &self.watch {
			watch.remove(path);
		}
	}

	/// Tells connection `conn` what `path`, the file its watch `id`
	/// follows, is now ([`Reply::Stat`], from a worker).
	fn tell_stat(&self, conn: u64, id: u64, path: &Path) {
		let Some(sink) = self.conns.get(&conn).map(|c| c.sink.clone()) else {
			return;
		};
		let path = path.to_owned();
		self.pool.run(move || {
			let stat = disk::stat(&path).map(|s| s.wire()).map_err(Error::from);
			sink.send(Reply::Stat { id, path: path.to_string_lossy().into_owned(), stat });
		});
	}

	/// Sends `reply` to connection `conn`.
	fn send(&self, conn: u64, reply: Reply) {
		if let Some(c) = self.conns.get(&conn) {
			c.sink.send(reply);
		}
	}

	/// Sends `reply` to every window showing `handle`.
	fn broadcast(&self, handle: u64, reply: &Reply) {
		let Some(entry) = self.files.get(&handle) else {
			return;
		};
		let sinks = entry
			.replicas
			.iter()
			.filter_map(|r| r.conn)
			.filter_map(|conn| self.conns.get(&conn))
			.map(|c| &c.sink);
		broadcast(sinks, reply);
	}

	/// Sends every window showing `handle` its metadata again.
	fn broadcast_meta(&self, handle: u64) {
		let Some(entry) = self.files.get(&handle) else {
			return;
		};
		for replica in &entry.replicas {
			let Some(conn) = replica
				.conn
				.and_then(|c| self.conns.get(&c).map(|x| (c, x)))
			else {
				continue;
			};
			conn.1.sink.send(Reply::Meta {
				id: 0,
				handle,
				replica: replica.id,
				meta: entry.meta(conn.1.access),
				version: entry.version(),
				size: entry.rope.len() as u64,
			});
		}
	}

	/// Whether `conn` may change files; tells it no when not.
	fn may_edit(&self, conn: u64, handle: u64) -> bool {
		let Some(c) = self.conns.get(&conn) else {
			return false;
		};
		if c.access == Access::Edit {
			return true;
		}
		c.sink.send(Reply::Refused {
			handle,
			reason: stencil_i18n::tr!("cli.files_hub.this_host_lets_you_only_view_files").into_owned(),
		});
		false
	}

	fn query_snapshot(&self, path: &Path) -> Option<Rope> {
		let entry = self.files.get(self.paths.get(path)?)?;
		entry.loading.is_none().then(|| entry.rope.snapshot())
	}

	/// Applies connection `conn`'s request.
	fn request(&mut self, conn: u64, request: Request) {
		let Some(sink) = self.conns.get(&conn).map(|c| c.sink.clone()) else {
			return;
		};
		match request {
			Request::Open { id, path, create } => self.open(conn, id, &path, create),
			Request::Resume { id, path, handle, replica, version } => {
				self.resume(conn, id, &path, handle, replica, version);
			},
			Request::Bytes { id, path, offset, len } => {
				self.pool.run(move || {
					let path = expand_home(&path);
					let result =
						disk::read_range(&path, offset, len, CHUNK, |offset, bytes, size, last| {
							sink.send(Reply::Bytes { id, offset, bytes: bytes.into(), size, last });
							true
						});
					if let Err(error) = result {
						tracing::warn!(path = %path.display(), error = %error, "cannot read file range");
						sink.send(Reply::Failed { id, error: error.into() });
					}
				});
			},
			Request::Thumbnail { id, path } => {
				self.pool.run(move || {
					if let Err(error) = thumbnail(&sink, id, &expand_home(&path)) {
						sink.send(Reply::Failed { id, error });
					}
				});
			},
			Request::Stat { id, path } => {
				self.pool.run(move || {
					let full = expand_home(&path);
					let (path, stat) = match dunce::canonicalize(&full) {
						Ok(canonical) => {
							let stat = disk::stat(&canonical)
								.map(|s| s.wire())
								.map_err(Error::from);
							(canonical.to_string_lossy().into_owned(), stat)
						},
						Err(error) => (full.to_string_lossy().into_owned(), Err(error.into())),
					};
					sink.send(Reply::Stat { id, path, stat });
				});
			},
			Request::Edit { handle, base, seq, changes } => {
				self.edit(conn, handle, base, seq, changes);
			},
			Request::Save { handle, version: _, to, over, create_dirs } => {
				if !self.may_edit(conn, handle) {
					return;
				}
				let Some(entry) = self.files.get_mut(&handle) else {
					return;
				};
				let save = SaveRequest { conn, to, over, create_dirs };
				if entry.saving || entry.loading.is_some() {
					entry.save_next = Some(save);
				} else {
					self.start_save(handle, save);
				}
			},
			Request::Revert { handle } => {
				if self.may_edit(conn, handle) {
					self.check(handle, CheckKind::Revert(None));
				}
			},
			Request::Reopen { handle, encoding } => {
				if !self.may_edit(conn, handle) {
					return;
				}
				match Encoding::for_label(encoding.as_bytes()) {
					Some(encoding) => self.check(handle, CheckKind::Revert(Some(encoding))),
					None => sink.send(Reply::Refused {
						handle,
						reason: stencil_i18n::tr!(
							"cli.files_hub.unknown_encoding",
							encoding_formatted = format!("{:?}", encoding),
						),
					}),
				}
			},
			Request::Close { handle } => self.close(conn, handle),
			Request::Stage { handle, hunk } => {
				if !self.may_edit(conn, handle) {
					return;
				}
				let Some(entry) = self.files.get_mut(&handle) else {
					return;
				};
				entry.git_busy = true;
				let (path, text, tx) = (entry.path.clone(), entry.text, self.tx.clone());
				self.pool.run(move || {
					let result = super::git::stage(&path, &hunk);
					if let Err(error) = &result {
						tracing::warn!(path = %path.display(), error = %error, "cannot stage file hunk");
					}
					let read = super::git::read(&[(path, text)]).pop().unwrap_or_default();
					let _ = tx.send(Msg::Staged { handle, read, conn, result });
				});
			},
			Request::Watch { id, path } => {
				// Taken at once, so an Unwatch overtaking the resolve finds
				// it; the OS watch starts once the path is canonical.
				let full = expand_home(&path);
				self.watched.insert((conn, id), full.clone());
				let tx = self.tx.clone();
				self.pool.run(move || {
					// A missing file is watched for its creation.
					let path = dunce::canonicalize(&full).unwrap_or(full);
					let _ = tx.send(Msg::Watching { conn, id, path });
				});
			},
			Request::Unwatch { id } => {
				if let Some(path) = self.watched.remove(&(conn, id)) {
					self.unwatch(&path);
				}
			},
			Request::Search { id, dir, query, options } => {
				let stop = Arc::new(AtomicBool::new(false));
				if let Some((_, before)) = self.searches.insert(conn, (id, Arc::clone(&stop))) {
					before.store(true, Ordering::Relaxed);
				}
				let to = sink.clone();
				let worker = stencil_thread::Builder::new("files-search", stencil_thread::Qos::User)
					.spawn(move || search(&to, id, &dir, &query, &options, &stop));
				if let Err(error) = worker {
					tracing::error!(error = %error, "cannot start a project search");
					sink.send(Reply::Failed { id, error: error.into() });
				}
			},
			Request::EndSearch { id } => {
				if self
					.searches
					.get(&conn)
					.is_some_and(|(running, _)| *running == id)
					&& let Some((_, stop)) = self.searches.remove(&conn)
				{
					stop.store(true, Ordering::Relaxed);
				}
			},
			Request::Replace { id, dir, query, replacement, options, targets } => {
				if !self
					.conns
					.get(&conn)
					.is_some_and(|c| c.access == Access::Edit)
				{
					sink.send(Reply::Failed { id, error: Error::Denied });
					return;
				}
				let root = search_root(&dir, &options);
				let canonical_root = dunce::canonicalize(&root).unwrap_or_else(|_| root.clone());
				let globs = match stencil_files::search::GlobFilter::compile(
					&options.include_globs,
					&options.exclude_globs,
				) {
					Ok(g) => g,
					Err(err) => {
						sink.send(Reply::Failed { id, error: Error::Io(err.to_string()) });
						return;
					},
				};

				let mut skip_open = stencil_hash::HashSet::default();
				let mut files_changed = 0u32;
				let mut replacements = 0u32;
				let mut open_buffers_updated = 0u32;
				let mut errors = Vec::new();

				// Step 1: update any matching open buffers directly through OT.
				let open_targets: Vec<(u64, PathBuf, String, stencil_files::search::ReplaceFilter)> =
					if targets.is_empty() {
						self
							.files
							.iter()
							.filter_map(|(&handle, entry)| {
								if entry.note.is_some() || entry.loading.is_some() {
									return None;
								}
								let rel = entry
									.path
									.strip_prefix(&canonical_root)
									.or_else(|_| entry.path.strip_prefix(&root))
									.ok()?;
								let rel_str = stencil_files::proto::path_string(rel);
								if !globs.is_empty() && !globs.matches(&rel_str) {
									return None;
								}
								Some((
									handle,
									entry.path.clone(),
									rel_str,
									stencil_files::search::ReplaceFilter::All,
								))
							})
							.collect()
					} else {
						targets
							.iter()
							.filter_map(|t| {
								let full = stencil_files::proto::join(&root, t.path.as_bytes());
								let canon = dunce::canonicalize(&full).unwrap_or(full);
								let &handle = self.paths.get(&canon)?;
								let entry = self.files.get(&handle)?;
								if entry.loading.is_some() {
									return None;
								}
								Some((handle, canon, t.path.clone(), t.filter.clone()))
							})
							.collect()
					};

				for (handle, canon, rel, filter) in open_targets {
					skip_open.insert(canon);
					let Some(entry) = self.files.get(&handle) else {
						continue;
					};
					if entry.read_only {
						errors.push(ReplaceError {
							path:    rel,
							message: String::from("file is read-only"),
						});
						continue;
					}
					let content = entry.rope.to_string();
					match stencil_files::search::compute_replacements(
						&content,
						&query,
						&replacement,
						&options,
						&filter,
					) {
						Ok(Some(computed)) => {
							let edits: Vec<(std::ops::Range<usize>, Arc<str>)> = computed
								.edits
								.into_iter()
								.map(|e| (e.start..e.end, Arc::from(e.text)))
								.collect();
							let base_len = content.len();
							match ChangeSet::from_edits(base_len, edits) {
								Ok(changes) if !changes.is_empty() => {
									let Some(entry) = self.files.get_mut(&handle) else {
										continue;
									};
									let version = entry.server.commit(changes.clone());
									entry.apply(&self.lsp, version, REPLACE, 0, changes.clone());
									self.after_edit(handle);
									self.broadcast(handle, &Reply::Edited {
										handle,
										version,
										origin: REPLACE,
										seq: 0,
										changes,
									});
									files_changed += 1;
									replacements += computed.count as u32;
									open_buffers_updated += 1;
								},
								Ok(_) => {},
								Err(err) => {
									errors.push(ReplaceError { path: rel, message: err.to_string() });
								},
							}
						},
						Ok(None) => {},
						Err(err) => {
							errors.push(ReplaceError { path: rel, message: err.to_string() });
						},
					}
				}

				// Step 2: update remaining unopened files on disk in a worker
				// thread.
				let to = sink.clone();
				let worker = stencil_thread::Builder::new("files-replace", stencil_thread::Qos::User)
					.spawn(move || {
						replace_on_disk(
							&to,
							id,
							root,
							query,
							replacement,
							options,
							targets,
							skip_open,
							files_changed,
							replacements,
							open_buffers_updated,
							errors,
						);
					});
				if let Err(error) = worker {
					tracing::error!(error = %error, "cannot start project replace");
					sink.send(Reply::Failed { id, error: error.into() });
				}
			},
			Request::Format { id, path, text, selection, command } => {
				let to = sink.clone();
				self.pool.run(move || {
					let full = expand_home(&path);
					match super::format::format_text(
						&full,
						&text,
						selection,
						command.as_deref(),
						super::format::DEFAULT_TIMEOUT,
					) {
						Ok(res) => to.send(Reply::Formatted {
							id,
							text: Some(res.text),
							formatter: res.formatter,
							error: None,
						}),
						Err(err) => to.send(Reply::Formatted {
							id,
							text: None,
							formatter: String::new(),
							error: Some(err.to_string()),
						}),
					}
				});
			},
			Request::WorkspaceSymbols { id, dir, query, limit } => {
				let stop = Arc::new(AtomicBool::new(false));
				if let Some((_, before)) = self.symbol_queries.insert(conn, (id, Arc::clone(&stop))) {
					before.store(true, Ordering::Relaxed);
				}
				let to = sink.clone();
				let worker = stencil_thread::Builder::new("files-symbols", stencil_thread::Qos::User)
					.spawn(move || workspace_symbols(&to, id, &dir, &query, limit, &stop));
				if let Err(error) = worker {
					tracing::error!(error = %error, "cannot start workspace symbol query");
					sink.send(Reply::Failed { id, error: error.into() });
				}
			},
			Request::EndWorkspaceSymbols { id } => {
				if self
					.symbol_queries
					.get(&conn)
					.is_some_and(|(running, _)| *running == id)
					&& let Some((_, stop)) = self.symbol_queries.remove(&conn)
				{
					stop.store(true, Ordering::Relaxed);
				}
			},
			Request::DeleteNote { path } => {
				// A viewer may not delete what it cannot change.
				if self
					.conns
					.get(&conn)
					.is_some_and(|c| c.access == Access::Edit)
				{
					self.delete_note(&path);
				}
			},
			Request::LspConfig { config } => {
				// Launch settings can name an executable: read-only clients
				// may query a server, never configure one on this host.
				if self.may_edit(conn, 0) {
					self.lsp.set_config(config);
				}
			},
			Request::LspRequest { id, handle, path, method, params_json } => {
				if handle == 0
					&& let Some(path) = path
				{
					self.lsp.dispatch_query(
						conn,
						id,
						|| QueryInput {
							open: self.query_snapshot(Path::new(&path)),
							path: PathBuf::from(path),
							hub:  self.tx.clone(),
						},
						method,
						params_json,
						sink,
					);
					return;
				}
				if method == "applyWorkspaceEdit" {
					self.apply_workspace_edit(conn, id, &params_json, sink);
					return;
				}
				if method == "restart" && self.conns[&conn].access != Access::Edit {
					sink.send(Reply::LspResponse {
						id,
						ok: false,
						payload_json: "\"read-only\"".to_owned(),
					});
					return;
				}
				if method == "restart" && handle == 0 {
					self.lsp.dispatch_request(
						conn,
						id,
						PathBuf::new(),
						Rope::new(),
						method,
						params_json,
						sink,
					);
					return;
				}
				let Some(entry) = self.files.get(&handle) else {
					sink.send(Reply::LspResponse {
						id,
						ok: false,
						payload_json: "\"file not open\"".to_owned(),
					});
					return;
				};
				self.lsp.dispatch_request(
					conn,
					id,
					entry.path.clone(),
					entry.rope.snapshot(),
					method,
					params_json,
					sink,
				);
			},
			Request::LspCancel { id } => {
				self.lsp.cancel(conn, id);
			},
		}
	}

	/// Applies a multi-file LSP `WorkspaceEdit`: open buffers are edited
	/// through the hub's OT server (broadcasting `Reply::Edited` to every
	/// attached window); closed files are updated atomically on disk.
	fn apply_workspace_edit(&mut self, conn: u64, id: u64, params_json: &str, sink: Sink) {
		if !self
			.conns
			.get(&conn)
			.is_some_and(|c| c.access == Access::Edit)
		{
			sink.send(Reply::LspResponse { id, ok: false, payload_json: "\"read-only\"".to_owned() });
			return;
		}
		let edit = match super::lsp::parse_workspace_edit(params_json) {
			Ok(e) => e,
			Err(err) => {
				sink.send(Reply::LspResponse {
					id,
					ok: false,
					payload_json: serde_json::to_string(&err)
						.unwrap_or_else(|_| "\"invalid edit\"".to_owned()),
				});
				return;
			},
		};
		let file_edits = edit.file_edits();
		let mut open_applied = 0usize;
		let mut closed = Vec::new();
		for (uri, edits) in file_edits {
			if edits.is_empty() {
				continue;
			}
			let path = match super::lsp::resolve_uri_path(&uri) {
				Ok(p) => p,
				Err(err) => {
					sink.send(Reply::LspResponse {
						id,
						ok: false,
						payload_json: serde_json::to_string(&err)
							.unwrap_or_else(|_| "\"invalid uri\"".to_owned()),
					});
					return;
				},
			};
			if let Some(&handle) = self.paths.get(&path)
				&& let Some(entry) = self.files.get_mut(&handle)
				&& entry.loading.is_none()
			{
				let changes = stencil_lsp::position::text_edits_to_changeset(&entry.rope, &edits);
				if !changes.is_empty() {
					let version = entry.server.commit(changes.clone());
					entry.apply(&self.lsp, version, DISK, 0, changes.clone());
					self.after_edit(handle);
					self.broadcast(handle, &Reply::Edited {
						handle,
						version,
						origin: DISK,
						seq: 0,
						changes,
					});
				}
				open_applied += 1;
			} else {
				closed.push((path, edits));
			}
		}
		super::lsp::apply_closed_edits_async(id, open_applied, closed, sink);
	}

	/// Resolves `path` on a worker (a note's file is created on its first
	/// open), then opens it for `conn`.
	fn open(&self, conn: u64, id: u64, path: &str, create: bool) {
		let tx = self.tx.clone();
		if path.starts_with(NOTE_PREFIX) {
			let Some(note) = note_id(path).map(str::to_owned) else {
				let error = Error::Io(stencil_i18n::tr!(
					"cli.files_hub.does_not_name_a_note",
					path_formatted = format!("{:?}", path),
				));
				return self.send(conn, Reply::Failed { id, error });
			};
			let file = self.notes.file(&note);
			self.pool.run(move || {
				let result = create_note(&file)
					.and_then(|()| dunce::canonicalize(&file))
					.map(|canonical| (canonical, true))
					.map_err(Error::from);
				if let Err(error) = &result {
					tracing::warn!(id, path = %file.display(), error = %error, "cannot resolve file to open");
				}
				let _ = tx.send(Msg::Resolved { conn, id, result, note: Some(note) });
			});
			return;
		}
		let path = expand_home(path);
		self.pool.run(move || {
			let result = resolve(&path, create).map_err(Error::from);
			if let Err(error) = &result {
				tracing::warn!(id, path = %path.display(), error = %error, "cannot resolve file to open");
			}
			let _ = tx.send(Msg::Resolved { conn, id, result, note: None });
		});
	}

	/// A new replica id.
	const fn replica(&mut self) -> u64 {
		let id = self.next_replica;
		self.next_replica += 1;
		id
	}

	/// Opens the resolved path for `conn`: the buffer it has, a new file,
	/// or a load.
	fn resolved(
		&mut self,
		conn: u64,
		id: u64,
		result: Result<(PathBuf, bool), Error>,
		note: Option<String>,
	) {
		let Some(access) = self.conns.get(&conn).map(|c| c.access) else {
			return;
		};
		let (path, exists) = match result {
			Ok(resolved) => resolved,
			Err(error) => {
				return self.send(conn, Reply::Failed { id, error });
			},
		};
		let replica = self.replica();
		if let Some(&handle) = self.paths.get(&path) {
			let entry = self.files.get_mut(&handle).expect("paths name open files");
			entry
				.replicas
				.push(Replica { id: replica, conn: None, seq: 0 });
			entry.idle_since = None;
			// Reopened (Undo) before its deletion ran: it stays.
			entry.delete = false;
			entry.closing = false;
			if let Some(waiters) = &mut entry.loading {
				waiters.push(Waiter { conn, id, replica, opener: false });
			} else {
				self.attach(handle, conn, id, replica);
			}
			return;
		}
		let handle = self.next_handle;
		self.next_handle += 1;
		if let Some(watch) = &self.watch {
			watch.add(&path);
		}
		self.paths.insert(path.clone(), handle);
		if !exists {
			// A new file: an empty buffer that matches the missing file.
			let mut entry = Entry::new(path.clone(), Rope::new(), TextMeta::default());
			entry.read_only = !creatable(&path);
			entry
				.replicas
				.push(Replica { id: replica, conn: Some(conn), seq: 0 });
			let meta = entry.meta(access);
			self.files.insert(handle, entry);
			self.send(conn, Reply::Meta { id, handle, replica, meta, version: 0, size: 0 });
			self.send(conn, Reply::Chunk {
				handle,
				offset: 0,
				text: Rope::new(),
				done: 0,
				last: true,
			});
			// Untracked, but `git add` after its first save changes that.
			self.read_git([handle]);
			return;
		}
		let mut entry = Entry::new(path.clone(), Rope::new(), TextMeta::default());
		entry.note = note;
		entry.loading = Some(vec![Waiter { conn, id, replica, opener: true }]);
		entry
			.replicas
			.push(Replica { id: replica, conn: Some(conn), seq: 0 });
		let public = entry.public();
		self.files.insert(handle, entry);
		let Some(sink) = self.conns.get(&conn).map(|c| c.sink.clone()) else {
			return;
		};
		let tx = self.tx.clone();
		let opener = Opener { sink, id, replica, access };
		self.pool.run(move || {
			let result = load(&path, &public, handle, &opener);
			let _ = tx.send(Msg::Loaded { handle, result });
		});
	}

	/// A load finished: the buffer is ready, or the windows waiting learn
	/// why not.
	fn loaded(&mut self, handle: u64, result: Result<Loaded, Error>) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		let waiters = entry.loading.take().unwrap_or_default();
		let loaded = match result {
			Ok(loaded) => loaded,
			Err(error) => {
				// A binary is no text to hold: the routine answer that sends
				// its windows to its bytes (images, binary data, hex).
				if matches!(error, Error::Binary(_)) {
					tracing::debug!(id = handle, path = %entry.path.display(), "binary file: no text");
				} else {
					tracing::warn!(id = handle, path = %entry.path.display(), error = %error,
						"cannot load file");
				}
				self.forget(handle);
				for waiter in waiters {
					self.send(waiter.conn, Reply::Failed { id: waiter.id, error: error.clone() });
				}
				return;
			},
		};
		tracing::debug!(id = handle, path = %entry.path.display(), bytes = loaded.disk.size,
			"file loaded");
		entry.server = Server::new(loaded.rope.len());
		entry.rope = loaded.rope;
		entry.text = loaded.text;
		entry.lossy = loaded.lossy;
		entry.disk = Some(loaded.disk);
		entry.read_only = loaded.read_only;
		entry.clean = Some(0);
		let recheck = std::mem::take(&mut entry.recheck);
		for waiter in waiters {
			if waiter.opener {
				if let Some(last) = &loaded.last {
					self.send(waiter.conn, last.clone());
				}
			} else {
				self.attach(handle, waiter.conn, waiter.id, waiter.replica);
			}
		}
		if self.files.get(&handle).is_some_and(|e| e.delete) {
			return self.delete_now(handle);
		}
		if let Some(save) = self.files.get_mut(&handle).and_then(|e| e.save_next.take()) {
			self.start_save(handle, save);
		}
		if recheck {
			self.changed_on_disk(handle);
		}
		if let Some(entry) = self.files.get(&handle)
			&& entry.note.is_none()
		{
			self
				.lsp
				.did_open(entry.path.clone(), entry.version(), entry.rope.snapshot());
		}
		self.read_git([handle]);
	}

	/// Reads `handles`' stored versions on workers, one job per repository
	/// they were last read in (a buffer whose read runs reads again after
	/// it). Notes are in no repository.
	fn read_git(&mut self, handles: impl IntoIterator<Item = u64>) {
		// Handles and what to read for them, keyed by the repository's index
		// file (`Read::files` names it first); buffers not read yet share
		// one job, which finds theirs.
		type Job = (Vec<u64>, Vec<(PathBuf, TextMeta)>);
		let mut jobs: HashMap<Option<PathBuf>, Job> = HashMap::new();
		for handle in handles {
			let Some(entry) = self.files.get_mut(&handle) else {
				continue;
			};
			if entry.note.is_some() || entry.loading.is_some() {
				continue;
			}
			if entry.git_busy {
				entry.git_again = true;
				continue;
			}
			entry.git_busy = true;
			let (handles, files) = jobs.entry(entry.probes.first().cloned()).or_default();
			handles.push(handle);
			files.push((entry.path.clone(), entry.text));
		}
		for (handles, files) in jobs.into_values() {
			let tx = self.tx.clone();
			self.pool.run(move || {
				let reads = super::git::read(&files);
				let _ = tx.send(Msg::Git(handles.into_iter().zip(reads).collect()));
			});
		}
	}

	/// `handle`'s stored versions were read: watch its repository's files,
	/// tell its windows when the versions changed (the stager always, with
	/// how its stage went); whether to read again, as asked meanwhile.
	#[must_use]
	fn git_read(
		&mut self,
		handle: u64,
		read: super::git::Read,
		staged: Option<(u64, Result<(), String>)>,
	) -> bool {
		let Some(entry) = self.files.get_mut(&handle) else {
			return false;
		};
		entry.git_busy = false;
		let again = std::mem::take(&mut entry.git_again);
		let old = std::mem::replace(&mut entry.probes, read.files);
		let changed = !entry.git_known || entry.git != read.bases;
		entry.git = read.bases;
		entry.git_known = true;
		let new = self.files[&handle].probes.clone();
		self.watch_git(&new, &old);
		let entry = &self.files[&handle];
		let (stager, mut result) = staged.map_or_default(|(conn, result)| (Some(conn), Some(result)));
		for conn in entry.replicas.iter().filter_map(|r| r.conn) {
			if Some(conn) == stager {
				self.send(conn, Reply::Git { handle, bases: entry.git.clone(), staged: result.take() });
			} else if changed {
				self.send(conn, Reply::Git { handle, bases: entry.git.clone(), staged: None });
			}
		}
		// A stager that no longer shows the file still hears how it went.
		if let (Some(conn), Some(result)) = (stager, result) {
			self.send(conn, Reply::Git { handle, bases: entry.git.clone(), staged: Some(result) });
		}
		again
	}

	/// Starts watching repository files `add` and stops watching `remove`
	/// (each counted per buffer: a file stays watched while any buffer
	/// needs it).
	fn watch_git(&mut self, add: &[PathBuf], remove: &[PathBuf]) {
		for path in add {
			let n = self.git_watch.entry(path.clone()).or_insert(0);
			*n += 1;
			if *n == 1
				&& let Some(watch) = &self.watch
			{
				watch.add(path);
			}
		}
		for path in remove {
			if let Some(n) = self.git_watch.get_mut(path) {
				*n -= 1;
				if *n == 0 {
					self.git_watch.remove(path);
					self.unwatch(path);
				}
			}
		}
	}

	/// Streams `handle`'s buffer to `conn` from a snapshot on a worker;
	/// `Attached` then catches it up.
	fn attach(&self, handle: u64, conn: u64, id: u64, replica: u64) {
		let (Some(entry), Some(c)) = (self.files.get(&handle), self.conns.get(&conn)) else {
			return;
		};
		let meta = entry.meta(c.access);
		let (rope, version, sink, tx) =
			(entry.rope.snapshot(), entry.version(), c.sink.clone(), self.tx.clone());
		self.pool.run(move || {
			let size = rope.len() as u64;
			sink.send(Reply::Meta { id, handle, replica, meta, version, size });
			stream(&rope, handle, &sink);
			let _ = tx.send(Msg::Attached { handle, conn, replica, version });
		});
	}

	/// Connection `conn` has the snapshot at `version`: the changes since,
	/// then it is live.
	fn attached(&mut self, handle: u64, conn: u64, replica: u64, version: u64) {
		if !self.conns.contains_key(&conn) {
			// It left meanwhile: the replica waits for it detached.
			return;
		}
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		if version < entry.log_base() {
			// Too much changed meanwhile: stream a newer snapshot.
			self.attach(handle, conn, 0, replica);
			return;
		}
		if let Some(r) = entry.replicas.iter_mut().find(|r| r.id == replica) {
			r.conn = Some(conn);
		} else {
			return;
		}
		let entry = &self.files[&handle];
		for logged in entry.log.iter().filter(|l| l.version > version) {
			self.send(conn, edited(handle, logged));
		}
		if let Some(outside) = entry.seen {
			self.send(conn, outside.reply(handle, entry.version()));
		}
		if entry.git_known {
			self.send(conn, Reply::Git { handle, bases: entry.git.clone(), staged: None });
		}
		if entry.note.is_none() {
			let diags = self.lsp.diagnostics_for(&entry.path, &entry.rope);
			if !diags.is_empty() {
				self.send(conn, Reply::LspDiagnostics { handle, diagnostics: diags });
			}
			if let Some(reply) = self.lsp.status_for(handle, &entry.path) {
				self.send(conn, reply);
			}
		}
	}

	/// Picks up `handle` for `conn` from `version`, or opens `path` afresh
	/// when that history is gone.
	fn resume(&mut self, conn: u64, id: u64, path: &str, handle: u64, replica: u64, version: u64) {
		let live = self.files.get(&handle).is_some_and(|e| {
			e.loading.is_none()
				&& e.path.as_os_str() == path
				&& version >= e.log_base()
				&& version <= e.version()
				&& e
					.replicas
					.iter()
					.any(|r| r.id == replica && r.conn.is_none())
		});
		if !live {
			self.open(conn, id, path, true);
			return;
		}
		let entry = self.files.get_mut(&handle).expect("checked above");
		entry.idle_since = None;
		if let Some(r) = entry.replicas.iter_mut().find(|r| r.id == replica) {
			r.conn = Some(conn);
		}
		let entry = &self.files[&handle];
		for logged in entry.log.iter().filter(|l| l.version > version) {
			self.send(conn, edited(handle, logged));
		}
		self.send(conn, Reply::Resumed { id, handle, version: entry.version() });
		if let Some(outside) = entry.seen {
			self.send(conn, outside.reply(handle, entry.version()));
		}
		if entry.git_known {
			self.send(conn, Reply::Git { handle, bases: entry.git.clone(), staged: None });
		}
		if entry.note.is_none() {
			let diags = self.lsp.diagnostics_for(&entry.path, &entry.rope);
			if !diags.is_empty() {
				self.send(conn, Reply::LspDiagnostics { handle, diagnostics: diags });
			}
			if let Some(reply) = self.lsp.status_for(handle, &entry.path) {
				self.send(conn, reply);
			}
		}
	}

	/// Sequences connection `conn`'s change and relays it.
	fn edit(&mut self, conn: u64, handle: u64, base: u64, seq: u64, changes: ChangeSet) {
		let _span = tracing::trace_span!("file_edit", id = handle, base, seq).entered();
		if !self.may_edit(conn, handle) {
			return;
		}
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		let Some(replica) = entry.replica_of(conn) else {
			return;
		};
		// A change re-sent after a reconnect that was applied before.
		if seq <= replica.seq {
			return;
		}
		replica.seq = seq;
		let origin = replica.id;
		let transformed = entry
			.server
			.transform(base, &changes)
			.map_err(|e| e.to_string())
			.and_then(|c| c.check(&entry.rope).map(|()| c).map_err(|e| e.to_string()));
		let changes = match transformed {
			Ok(changes) => changes,
			Err(error) => {
				tracing::warn!(id = handle, error = %error, "file change is out of step");
				let reason = stencil_i18n::tr!(
					"cli.files_hub.change_out_of_step_with_the_file",
					error = stencil_i18n::Arg::display(&error),
				);
				return self.send(conn, Reply::Refused { handle, reason });
			},
		};
		let version = entry.server.commit(changes.clone());
		entry.apply(&self.lsp, version, origin, seq, changes.clone());
		self.after_edit(handle);
		self.broadcast(handle, &Reply::Edited { handle, version, origin, seq, changes });
	}

	/// Schedules the save of a note that changed, or the journal of
	/// another buffer.
	fn after_edit(&mut self, handle: u64) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		if entry.note.is_some() {
			entry.save_at = (!entry.is_clean()).then(|| Instant::now() + AUTOSAVE);
			return;
		}
		entry.journal_at = if entry.is_clean() || self.journals.is_none() {
			None
		} else {
			Some(Instant::now() + JOURNAL_AFTER)
		};
	}

	/// Writes `handle`'s journal on a worker.
	fn write_journal(&mut self, handle: u64) {
		let Some(dir) = self.journals.clone() else {
			return;
		};
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		entry.journal_at = None;
		if entry.is_clean() || entry.journaled == Some(entry.version()) {
			return;
		}
		entry.journaling = true;
		let (meta, rope, version) =
			(entry.meta(Access::Edit), entry.rope.snapshot(), entry.version());
		let (tx, path) = (self.tx.clone(), entry.path.clone());
		self.pool.run(move || {
			// A journal that cannot be written is retried after the next
			// edit; the buffer itself is unaffected.
			tracing::debug!(id = handle, bytes = rope.len(), "hot-exit journal scheduled");
			let version = journal::write(&dir, &meta, &rope)
				.is_ok()
				.then_some(version);
			let _ = tx.send(Msg::Journaled { handle, path, version });
		});
	}

	/// A journal of `handle` as `path` was written (`None`: it failed).
	fn journaled(&mut self, handle: u64, path: &Path, version: Option<u64>) {
		let Some(dir) = self.journals.clone() else {
			return;
		};
		let current = self.files.get_mut(&handle).filter(|e| e.path == path);
		let Some(entry) = current else {
			// Dropped or moved (Save As) meanwhile: that journal is stale.
			journal::remove(&dir, path);
			if let Some(entry) = self.files.get_mut(&handle) {
				entry.journaling = false;
			}
			return;
		};
		entry.journaling = false;
		if version.is_some() {
			entry.journaled = version;
		}
		if entry.is_clean() {
			journal::remove(&dir, &entry.path);
			entry.journaled = None;
		}
	}

	/// Starts saving `handle` on a worker.
	fn start_save(&mut self, handle: u64, save: SaveRequest) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		entry.saving = true;
		entry.save_at = None;
		let job = SaveJob {
			path:        save
				.to
				.as_deref()
				.map_or_else(|| entry.path.clone(), expand_home),
			same:        save.to.is_none(),
			// A note's file is the hub's alone: nothing to guard against.
			check:       save.to.is_none() && entry.note.is_none(),
			rope:        entry.rope.snapshot(),
			text:        entry.text,
			base:        entry.disk,
			over:        save.over,
			create_dirs: save.create_dirs,
		};
		let (version, conn, tx) = (entry.version(), save.conn, self.tx.clone());
		self.pool.run(move || {
			let (to, result) = match job.run() {
				Ok((target, written)) => ((!job.same).then_some(target), Ok(written)),
				Err(error) => {
					match &error {
						SaveFailure::Changed(disk) => {
							tracing::debug!(id = handle, path = %job.path.display(),
								bytes = disk.size, "file save blocked by outside change");
						},
						SaveFailure::Error(error) => {
							tracing::error!(id = handle, path = %job.path.display(),
								error = %error, "cannot save file");
						},
					}
					(None, Err(error))
				},
			};
			let _ = tx.send(Msg::Saved { handle, version, conn, to, result });
		});
	}

	/// A save finished: the buffer is clean at `version` (moved to `to`
	/// for Save As), or the saving window learns why not.
	fn saved(
		&mut self,
		handle: u64,
		version: u64,
		conn: u64,
		to: Option<PathBuf>,
		result: Result<disk::Written, SaveFailure>,
	) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		entry.saving = false;
		match result {
			Ok(written) => {
				tracing::debug!(id = handle, path = %to.as_ref().unwrap_or(&entry.path).display(),
					bytes = written.disk.size, "file saved");
				entry.disk = Some(written.disk);
				entry.clean = Some(version);
				entry.restored = false;
				entry.seen = None;
				if entry.is_clean() {
					entry.journal_at = None;
					if let Some(dir) = &self.journals {
						journal::remove(dir, &entry.path);
					}
					entry.journaled = None;
				}
				let moved = to.filter(|to| *to != entry.path);
				if let Some(to) = moved {
					let from = std::mem::replace(&mut entry.path, to.clone());
					if entry.note.take().is_some() {
						// Saved As a file of its own: the note is gone.
						entry.save_at = None;
						let note = from.clone();
						self.pool.run(move || {
							if let Err(error) = std::fs::remove_file(&note)
								&& error.kind() != io::ErrorKind::NotFound
							{
								tracing::warn!(path = %note.display(), error = %error,
									"cannot remove exported note");
							}
						});
					}
					if let Some(dir) = &self.journals
						&& entry.journaled.is_some()
					{
						journal::remove(dir, &from);
						entry.journaled = None;
						entry.journal_at = Some(Instant::now());
					}
					self.paths.remove(&from);
					self.unwatch(&from);
					if let Some(watch) = &self.watch {
						watch.add(&to);
					}
					// Another buffer of the new path follows the disk as its
					// watch tells it.
					self.paths.insert(to, handle);
					self.broadcast_meta(handle);
					// Another path: maybe another repository.
					self.read_git([handle]);
				}
				self.broadcast(handle, &Reply::Saved { handle, version, disk: written.disk });
				if let Some(entry) = self.files.get(&handle)
					&& entry.note.is_none()
				{
					let snap = entry.rope.snapshot();
					self.lsp.did_save(&entry.path, Some(&snap));
				}
			},
			Err(failure) if conn == AUTO => {
				self.broadcast(handle, &Reply::SaveFailed { handle, failure });
			},
			Err(failure) => self.send(conn, Reply::SaveFailed { handle, failure }),
		}
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		if entry.delete {
			return self.delete_now(handle);
		}
		if entry.closing && entry.replicas.is_empty() && entry.save_next.is_none() {
			return self.drop_entry(handle);
		}
		if entry.recheck && !entry.checking {
			entry.recheck = false;
			self.check(handle, CheckKind::Watch);
		}
		if let Some(save) = self.files.get_mut(&handle).and_then(|e| e.save_next.take()) {
			self.start_save(handle, save);
		}
	}

	/// `handle`'s file changed on disk and has rested
	/// ([`Entry::settled_at`]).
	fn changed_on_disk(&mut self, handle: u64) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		if entry.loading.is_some() || entry.saving || entry.checking {
			// Looked at once the load, the save or the comparison is done.
			entry.recheck = true;
			return;
		}
		self.check(handle, CheckKind::Watch);
	}

	/// Compares `handle` with its file on a worker.
	fn check(&mut self, handle: u64, kind: CheckKind) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		if entry.loading.is_some() {
			return;
		}
		entry.checking = true;
		let job = CheckJob {
			path: entry.path.clone(),
			rope: entry.rope.snapshot(),
			text: entry.text,
			base: entry.disk,
			clean: entry.is_clean(),
			kind,
		};
		let (version, tx) = (entry.version(), self.tx.clone());
		self.pool.run(move || {
			let check = job.run();
			let _ = tx.send(Msg::Checked { handle, version, check });
		});
	}

	/// What the comparison of `handle` at `version` with its file found.
	fn checked(&mut self, handle: u64, version: u64, check: Check) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		entry.checking = false;
		match check {
			Check::Unchanged => {},
			Check::Touched(disk) => {
				if entry.disk.is_some_and(|d| d.hash == disk.hash) {
					entry.disk = Some(disk);
				}
			},
			Check::Holds(disk) => {
				// A restored journal already saved, or another program wrote
				// what the buffer holds: its windows learn it is clean.
				entry.disk = Some(disk);
				if entry.version() == version {
					entry.clean = Some(version);
					entry.restored = false;
					entry.seen = None;
					entry.journal_at = None;
					if entry.journaled.take().is_some()
						&& let Some(dir) = &self.journals
					{
						journal::remove(dir, &entry.path);
					}
					self.broadcast_meta(handle);
				}
			},
			Check::Deleted => self.report(handle, Outside::Deleted),
			Check::Binary => {
				if entry.version() == version {
					self.let_go_binary(handle);
				} else {
					// Typed meanwhile: compared again as the dirty buffer it is
					// now (a conflict).
					entry.recheck = true;
				}
			},
			Check::Modified(disk) => self.report(handle, Outside::Modified(disk)),
			Check::Reload { changes, disk, text, lossy } => {
				if entry.version() == version {
					self.follow(handle, changes, disk, text, lossy);
				} else {
					// Typed meanwhile: now it is a conflict.
					self.report(handle, Outside::Modified(disk));
				}
			},
			Check::Failed(error) => {
				tracing::warn!(id = handle, path = %entry.path.display(), error = %error,
					"cannot check file changes");
				let failure = SaveFailure::Error(error);
				self.broadcast(handle, &Reply::SaveFailed { handle, failure });
			},
		}
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		if entry.recheck {
			entry.recheck = false;
			self.check(handle, CheckKind::Watch);
		}
	}

	/// Tells the windows of `handle` its file changed, once per disk state.
	fn report(&mut self, handle: u64, outside: Outside) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		if entry.seen == Some(outside) {
			return;
		}
		tracing::debug!(id = handle, path = %entry.path.display(), "file has an outside conflict");
		entry.seen = Some(outside);
		let reply = outside.reply(handle, entry.version());
		self.broadcast(handle, &reply);
	}

	/// `handle`'s file holds binary content now: its windows are told, and
	/// the buffer goes (they read the file by range, as a binary opens).
	fn let_go_binary(&mut self, handle: u64) {
		let Some(entry) = self.files.get(&handle) else {
			return;
		};
		tracing::debug!(id = handle, path = %entry.path.display(), "file turned binary");
		let reply =
			Reply::Changed { handle, version: entry.version(), disk: None, kind: DiskChange::Binary };
		self.broadcast(handle, &reply);
		self.drop_entry(handle);
	}

	/// The buffer takes the disk's content as an edit from [`DISK`] and is
	/// clean again.
	fn follow(&mut self, handle: u64, changes: ChangeSet, disk: Disk, text: TextMeta, lossy: bool) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		let version = entry.server.commit(changes.clone());
		let meta_changed = entry.text != text || entry.lossy != lossy;
		entry.text = text;
		entry.lossy = lossy;
		entry.apply(&self.lsp, version, DISK, 0, changes.clone());
		entry.disk = Some(disk);
		entry.clean = Some(version);
		entry.restored = false;
		entry.seen = None;
		entry.journal_at = None;
		if entry.journaled.take().is_some()
			&& let Some(dir) = &self.journals
		{
			journal::remove(dir, &entry.path);
		}
		if meta_changed {
			self.broadcast_meta(handle);
			// The stored versions decode like the buffer.
			self.read_git([handle]);
		}
		self.broadcast(handle, &Reply::Edited { handle, version, origin: DISK, seq: 0, changes });
		self.broadcast(handle, &Reply::Changed {
			handle,
			version,
			disk: Some(disk),
			kind: DiskChange::Reloaded,
		});
	}

	/// Connection `conn` closed `handle`: the last window closing it drops
	/// the buffer.
	fn close(&mut self, conn: u64, handle: u64) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		entry.replicas.retain(|r| r.conn != Some(conn));
		if let Some(waiters) = &mut entry.loading {
			waiters.retain(|w| w.conn != conn);
		}
		let last = entry.replicas.is_empty() && entry.loading.is_none();
		if last && entry.note.is_some() && (entry.saving || !entry.is_clean()) {
			// A note keeps its last words: saved now, dropped once written.
			entry.closing = true;
			if !entry.saving {
				self.start_save(handle, SaveRequest::auto());
			}
		} else if last && !entry.saving {
			self.drop_entry(handle);
		} else if !entry.shown() && entry.idle_since.is_none() {
			entry.idle_since = Some(Instant::now());
		}
	}

	/// Deletes note `path` (`note:<id>`): its buffer and its file, once a
	/// load or save of it is done.
	fn delete_note(&mut self, path: &str) {
		let Some(id) = note_id(path) else {
			return;
		};
		let open = self
			.files
			.iter()
			.find(|(_, e)| e.note.as_deref() == Some(id))
			.map(|(&handle, e)| (handle, e.loading.is_some() || e.saving));
		match open {
			Some((handle, true)) => {
				if let Some(entry) = self.files.get_mut(&handle) {
					entry.delete = true;
				}
			},
			Some((handle, false)) => self.delete_now(handle),
			None => {
				let file = self.notes.file(id);
				self.pool.run(move || {
					if let Err(error) = std::fs::remove_file(&file)
						&& error.kind() != io::ErrorKind::NotFound
					{
						tracing::warn!(path = %file.display(), error = %error, "cannot delete note");
					}
				});
			},
		}
	}

	/// Deletes, on a worker, the note files not in `keep`, not open and
	/// left alone for [`ORPHAN_AGE`] (the first call only).
	fn reconcile(&mut self, mut keep: Vec<String>) {
		if std::mem::replace(&mut self.reconciled, true) {
			return;
		}
		keep.extend(self.files.values().filter_map(|e| e.note.clone()));
		let dir = self.notes.dir.clone();
		self
			.pool
			.run(move || remove_orphans(&dir, &keep, ORPHAN_AGE));
	}

	/// Forgets note `handle` and removes its file.
	fn delete_now(&mut self, handle: u64) {
		let Some(entry) = self.files.get(&handle) else {
			return;
		};
		let file = entry.path.clone();
		let reply = Outside::Deleted.reply(handle, entry.version());
		self.broadcast(handle, &reply);
		self.forget(handle);
		self.pool.run(move || {
			if let Err(error) = std::fs::remove_file(&file)
				&& error.kind() != io::ErrorKind::NotFound
			{
				tracing::warn!(path = %file.display(), error = %error, "cannot delete open note");
			}
		});
	}

	/// Forgets `handle` and its journal.
	fn drop_entry(&mut self, handle: u64) {
		if let Some(entry) = self.files.get(&handle)
			&& let Some(dir) = &self.journals
			&& (entry.journaled.is_some() || entry.journaling)
		{
			journal::remove(dir, &entry.path);
		}
		self.forget(handle);
	}

	/// Forgets `handle` (not its journal).
	fn forget(&mut self, handle: u64) {
		if let Some(entry) = self.files.remove(&handle) {
			if self.paths.get(&entry.path) == Some(&handle) {
				self.paths.remove(&entry.path);
			}
			self.unwatch(&entry.path);
			self.watch_git(&[], &entry.probes);
			if entry.note.is_none() {
				self.lsp.did_close(&entry.path);
			}
		}
	}

	/// Stops: finishes the disk work, applies what it reported, and
	/// journals every dirty buffer whose journal is behind.
	fn stop(&mut self, rx: &Receiver<Msg>) {
		self.lsp.shutdown();
		self.watch = None;
		self.pool.finish();
		while let Ok(msg) = rx.try_recv() {
			match msg {
				Msg::Saved { .. } | Msg::Journaled { .. } | Msg::Loaded { .. } => self.handle(msg),
				_ => {},
			}
		}
		self.flush();
		if self.notes.temporary
			&& let Err(error) = std::fs::remove_dir_all(&self.notes.dir)
			&& error.kind() != io::ErrorKind::NotFound
		{
			tracing::warn!(path = %self.notes.dir.display(), error = %error,
				"cannot remove temporary note directory");
		}
	}

	/// Writes, here and now, what is not on disk yet: notes with changes
	/// are saved, other unsaved buffers journaled (a process quitting, the
	/// hub stopping).
	fn flush(&mut self) {
		let _span = tracing::debug_span!("file_hub_flush", count = self.files.len()).entered();
		let handles: Vec<u64> = self
			.files
			.iter()
			.filter(|(_, e)| e.loading.is_none() && !e.is_clean())
			.map(|(&h, _)| h)
			.collect();
		for handle in handles {
			let entry = &self.files[&handle];
			if entry.note.is_some() {
				let version = entry.version();
				let written = disk::save(&entry.path, encoding::encode(&entry.rope, &entry.text))
					.inspect_err(|error| {
						tracing::error!(path = %entry.path.display(), error = %error,
							"cannot flush note");
					});
				if let (Ok(written), Some(entry)) = (written, self.files.get_mut(&handle)) {
					entry.disk = Some(written.disk);
					entry.clean = Some(version);
					entry.save_at = None;
					self.broadcast(handle, &Reply::Saved { handle, version, disk: written.disk });
					if let Some(entry) = self.files.get(&handle)
						&& entry.note.is_none()
					{
						let snap = entry.rope.snapshot();
						self.lsp.did_save(&entry.path, Some(&snap));
					}
				}
			} else if let Some(dir) = &self.journals
				&& entry.journaled != Some(entry.version())
				&& journal::write(dir, &entry.meta(Access::Edit), &entry.rope).is_ok()
				&& let Some(entry) = self.files.get_mut(&handle)
			{
				entry.journaled = Some(entry.version());
				entry.journal_at = None;
			}
		}
	}
}

/// `logged` as the reply that relays it.
fn edited(handle: u64, logged: &Logged) -> Reply {
	Reply::Edited {
		handle,
		version: logged.version,
		origin: logged.origin,
		seq: logged.seq,
		changes: logged.changes.clone(),
	}
}

/// Streams `rope` to `sink` in [`CHUNK`]s, the last marked: slices that
/// share the buffer's leaves (no copy for in-process windows).
fn stream(rope: &Rope, handle: u64, sink: &Sink) {
	let size = rope.len();
	let mut offset = 0;
	loop {
		let end = rope.floor_char((offset + CHUNK).min(size));
		let end = if end > offset {
			end
		} else {
			rope.ceil_char((offset + 1).min(size))
		};
		let last = end >= size;
		let text = rope.slice(offset..end);
		sink.send(Reply::Chunk { handle, offset: offset as u64, text, done: end as u64, last });
		if last {
			return;
		}
		offset = end;
	}
}

/// The window a load streams to.
struct Opener {
	/// Its sink.
	sink:    Sink,
	/// Its request id.
	id:      u64,
	/// Its replica.
	replica: u64,
	/// What it may do.
	access:  Access,
}

/// Loads `path` as `handle`, streaming it to `opener` as it decodes (the
/// last chunk is left for the hub thread to send).
fn load(path: &Path, public: &str, handle: u64, opener: &Opener) -> Result<Loaded, Error> {
	let open = tracing::debug_span!("file_open", path = %path.display()).entered();
	let (mut blocks, stat) = Blocks::open(path)?;
	drop(open);
	let _span =
		tracing::debug_span!("file_load", path = %path.display(), bytes = stat.size).entered();
	match stat.kind {
		EntryKind::File => {},
		EntryKind::Dir => return Err(Error::Directory),
		EntryKind::Other => return Err(Error::NotFile),
	}
	if stat.size > MAX_TEXT {
		return Err(Error::TooLarge(stat.size));
	}
	let sink = &opener.sink;
	let meta = |text: TextMeta, lossy: bool, disk: Disk| Meta {
		path: public.to_owned(),
		text,
		lossy,
		read_only: stat.read_only || stat.size > MAX_EDITABLE || opener.access == Access::View,
		clean: true,
		restored: false,
		disk: Some(disk),
	};
	let mut decoder = Decoder::new();
	// The buffer is the pieces sent to the opener, appended: an in-process
	// window's document shares their leaves, so the process holds the text
	// once.
	let mut rope = Rope::new();
	let (mut offset, mut read, mut first, mut announced) = (0u64, 0u64, true, false);
	loop {
		let (block, last) = blocks.next()?;
		if first && super::requires_bytes(path, block) {
			return Err(Error::Binary(stat.size));
		}
		first = false;
		read += block.len() as u64;
		let Ok(text) = decoder.feed(block, last) else {
			// Not UTF-8 after all: start over as Windows-1252.
			decoder = Decoder::with_encoding(encoding::WINDOWS_1252);
			rope = Rope::new();
			blocks.rewind()?;
			(offset, read) = (0, 0);
			if announced {
				let text = TextMeta { encoding: encoding::WINDOWS_1252, ..TextMeta::default() };
				sink.send(Reply::Meta {
					id: 0,
					handle,
					replica: opener.replica,
					meta: meta(text, true, stat.disk(0)),
					version: 0,
					size: stat.size,
				});
			}
			continue;
		};
		let text = Rope::from(text);
		rope.append(text.clone());
		if !announced {
			announced = true;
			let text =
				TextMeta { encoding: decoder.encoding(), bom: decoder.bom(), ..TextMeta::default() };
			sink.send(Reply::Meta {
				id: opener.id,
				handle,
				replica: opener.replica,
				meta: meta(text, false, stat.disk(0)),
				version: 0,
				size: stat.size,
			});
		}
		let len = text.len() as u64;
		let chunk = Reply::Chunk { handle, offset, text, done: read, last };
		offset += len;
		if last {
			let lossy = decoder.lossy();
			let text = decoder.finish();
			let disk = stat.disk(blocks.finish());
			sink.send(Reply::Meta {
				id: 0,
				handle,
				replica: opener.replica,
				meta: meta(text, lossy, disk),
				version: 0,
				size: stat.size,
			});
			return Ok(Loaded {
				rope,
				text,
				lossy,
				disk,
				read_only: stat.read_only || stat.size > MAX_EDITABLE,
				last: Some(chunk),
			});
		}
		sink.send(chunk);
	}
}

/// A save to run on a worker.
struct SaveJob {
	/// Where to write.
	path:        PathBuf,
	/// It is the buffer's own file (not Save As).
	same:        bool,
	/// The text.
	rope:        Rope,
	/// How to encode it.
	text:        TextMeta,
	/// The disk the buffer last matched.
	base:        Option<Disk>,
	/// Overwrite this content even though it changed.
	over:        Option<u64>,
	/// Create missing parent directories.
	create_dirs: bool,
	/// Check the file did not change since the buffer last matched it.
	check:       bool,
}

impl SaveJob {
	/// Checks the disk did not change unseen, then writes: the file
	/// written and how.
	fn run(&self) -> Result<(PathBuf, disk::Written), SaveFailure> {
		let _span = tracing::debug_span!("file_save", path = %self.path.display(),
			bytes = self.rope.len())
		.entered();
		let failed = |error: io::Error| SaveFailure::Error(error.into());
		if let Some(dir) = self.path.parent().filter(|d| !d.is_empty())
			&& !dir.exists()
		{
			if !self.create_dirs {
				return Err(SaveFailure::Error(Error::MissingParent));
			}
			std::fs::create_dir_all(dir).map_err(failed)?;
		}
		if self.check {
			match disk::stat(&self.path) {
				Ok(stat) if !self.base.is_some_and(|b| stat.same(&b)) => {
					let (stat, hash) = disk::hash(&self.path).map_err(failed)?;
					let expected = self.base.map(|b| b.hash);
					// Content equal to what this save writes overwrites nothing.
					if Some(hash) != expected
						&& Some(hash) != self.over
						&& hash != content_hash(&self.rope, &self.text)
					{
						return Err(SaveFailure::Changed(stat.disk(hash)));
					}
				},
				// Removed since: saving recreates it.
				Ok(_) => {},
				Err(e) if e.kind() == io::ErrorKind::NotFound => {},
				Err(e) => return Err(failed(e)),
			}
		}
		let target = disk::target(&self.path).map_err(failed)?;
		let written =
			disk::save(&target, encoding::encode(&self.rope, &self.text)).map_err(failed)?;
		Ok((target, written))
	}
}

/// Why a buffer is compared with its file.
#[derive(Clone, Copy)]
enum CheckKind {
	/// The watcher saw a change.
	Watch,
	/// A journal was restored: is its text on disk already?
	Restore,
	/// Revert (or reopen in this encoding): follow the file whatever the
	/// buffer holds.
	Revert(Option<&'static Encoding>),
}

/// A comparison to run on a worker.
struct CheckJob {
	/// The file.
	path:  PathBuf,
	/// The buffer's text at the compared version.
	rope:  Rope,
	/// How the file decodes.
	text:  TextMeta,
	/// The disk the buffer last matched.
	base:  Option<Disk>,
	/// The buffer matches `base`.
	clean: bool,
	/// Why.
	kind:  CheckKind,
}

impl CheckJob {
	/// Compares.
	fn run(&self) -> Check {
		let _span = tracing::trace_span!("file_check", path = %self.path.display(),
			bytes = self.rope.len())
		.entered();
		let stat = match disk::stat(&self.path) {
			Ok(stat) => stat,
			Err(e) if e.kind() == io::ErrorKind::NotFound => return Check::Deleted,
			Err(e) => return Check::Failed(e.into()),
		};
		match self.kind {
			CheckKind::Revert(encoding) => self.reload(encoding.unwrap_or(self.text.encoding)),
			CheckKind::Restore => {
				let (stat, hash) = match disk::hash(&self.path) {
					Ok(value) => value,
					Err(error) => {
						tracing::warn!(path = %self.path.display(), error = %error,
							"cannot compare recovered journal with file");
						return Check::Unchanged;
					},
				};
				if content_hash(&self.rope, &self.text) == hash {
					Check::Holds(stat.disk(hash))
				} else if self.base.is_some_and(|b| b.hash != hash) {
					Check::Modified(stat.disk(hash))
				} else {
					Check::Unchanged
				}
			},
			CheckKind::Watch => {
				if self.base.is_some_and(|b| stat.same(&b)) {
					return Check::Unchanged;
				}
				if self.clean {
					return self.reload(self.text.encoding);
				}
				let (stat, hash) = match disk::hash(&self.path) {
					Ok(read) => read,
					Err(e) if e.kind() == io::ErrorKind::NotFound => return Check::Deleted,
					Err(e) => return Check::Failed(e.into()),
				};
				if self.base.is_some_and(|b| b.hash == hash) {
					return Check::Touched(stat.disk(hash));
				}
				// A conflict needs both sides changed.
				let ours = content_hash(&self.rope, &self.text);
				if ours == hash {
					Check::Holds(stat.disk(hash))
				} else if self.base.is_some_and(|b| b.hash == ours) {
					self.reload(self.text.encoding)
				} else {
					Check::Modified(stat.disk(hash))
				}
			},
		}
	}

	/// Reads the file in `encoding` and diffs the buffer against it.
	fn reload(&self, encoding: &'static Encoding) -> Check {
		match read_text(&self.path, encoding) {
			Ok((rope, text, lossy, disk)) => {
				let same = self.base.is_some_and(|b| b.hash == disk.hash) && text == self.text;
				if same && matches!(self.kind, CheckKind::Watch) {
					return Check::Touched(disk);
				}
				Check::Reload { changes: diff::line_changes(&self.rope, &rope), disk, text, lossy }
			},
			Err(Error::NotFound) => Check::Deleted,
			Err(Error::Binary(_)) => Check::Binary,
			Err(error) => Check::Failed(error),
		}
	}
}

/// The content hash of `rope` as a save in `text`'s encoding writes it,
/// comparable with a [`Disk::hash`].
fn content_hash(rope: &Rope, text: &TextMeta) -> u64 {
	disk::hash_pieces(encoding::encode(rope, text)).1
}

/// `path`'s text in `encoding`: the rope, how it decoded, whether with
/// replacements, and the file as read; [`Error::Binary`] when its first
/// bytes look binary, as for an open.
pub(super) fn read_text(
	path: &Path,
	encoding: &'static Encoding,
) -> Result<(Rope, TextMeta, bool, Disk), Error> {
	let open = tracing::trace_span!("file_reload_open", path = %path.display()).entered();
	let (mut blocks, stat) = Blocks::open(path)?;
	drop(open);
	let _span =
		tracing::trace_span!("file_reload", path = %path.display(), bytes = stat.size).entered();
	if stat.kind != EntryKind::File {
		return Err(if stat.kind == EntryKind::Dir {
			Error::Directory
		} else {
			Error::NotFile
		});
	}
	if stat.size > MAX_TEXT {
		return Err(Error::TooLarge(stat.size));
	}
	let mut decoder = Decoder::with_encoding(encoding);
	let mut builder = Builder::new();
	let mut first = true;
	loop {
		let (block, last) = blocks.next()?;
		if std::mem::take(&mut first) && super::requires_bytes(path, block) {
			return Err(Error::Binary(stat.size));
		}
		// An explicit encoding never asks to restart.
		if let Ok(text) = decoder.feed(block, last) {
			builder.push(text);
		}
		if last {
			let lossy = decoder.lossy();
			let text = decoder.finish();
			return Ok((builder.finish(), text, lossy, stat.disk(blocks.finish())));
		}
	}
}

#[cfg(test)]
mod tests {
	use super::{creatable, resolve, search_root};

	#[test]
	fn path_queries_read_disk_while_the_buffer_is_loading() {
		use super::{Access, Entry, Msg, Notes, Pool, Reply, Request, Rope, Sink, State, TextMeta};
		let dir = tempfile::tempdir().unwrap();
		let root = dunce::canonicalize(dir.path()).unwrap();
		let path = root.join("loading.rs");
		std::fs::write(root.join("Cargo.toml"), "").unwrap();
		std::fs::write(&path, "abcde").unwrap();
		let mut state =
			State::new(flume::unbounded().0, Pool::start(1).unwrap(), None, None, Notes::new(None));
		let (tx, replies) = flume::unbounded();
		state.handle(Msg::Join(
			1,
			Access::Edit,
			Sink::Values(std::sync::Arc::new(move |r| tx.send(r).unwrap())),
		));
		let mut entry = Entry::new(path.clone(), Rope::new(), TextMeta::default());
		entry.loading = Some(Vec::new());
		state.files.insert(42, entry);
		state.paths.insert(path.clone(), 42);
		state.lsp.set_config(crate::files::tests::mock_lsp());
		state.request(1, Request::LspRequest {
			id:          9,
			handle:      0,
			path:        Some(path.display().to_string()),
			method:      "definition".into(),
			params_json: r#"{"line":1,"col":3}"#.into(),
		});
		let reply = replies
			.recv_timeout(std::time::Duration::from_secs(5))
			.unwrap();
		let Reply::LspResponse { ok: true, payload_json, .. } = reply else {
			panic!("{reply:?}")
		};
		assert_eq!(serde_json::from_str::<serde_json::Value>(&payload_json).unwrap()[0]["col"], 3);
	}

	#[test]
	fn a_folder_only_search_stays_in_its_folder_inside_a_repository() {
		let dir = tempfile::tempdir().expect("temp dir");
		let root = dunce::canonicalize(dir.path()).expect("canonical");
		let folder = root.join("crates").join("a");
		std::fs::create_dir_all(&folder).expect("mkdir");
		let git = std::process::Command::new("git")
			.args(["init", "-q"])
			.current_dir(&root)
			.status();
		assert!(git.expect("git").success());
		let asked = folder.to_str().expect("utf-8 path");
		let mut options = stencil_files::search::SearchOptions::default();
		let project = search_root(asked, &options);
		assert_eq!(dunce::canonicalize(project).expect("canonical"), root);
		options.folder_only = true;
		assert_eq!(search_root(asked, &options), folder);
	}

	#[test]
	fn a_create_open_in_a_missing_folder_resolves_to_its_absolute_path() {
		let dir = tempfile::tempdir().expect("temp dir");
		let root = dunce::canonicalize(dir.path()).expect("canonical");
		let cp = root
			.join(".ipynb_checkpoints")
			.join("tour-checkpoint.ipynb");
		assert_eq!(resolve(&cp, true).expect("resolves"), (cp.clone(), false));
		assert!(creatable(&cp), "the save makes the folder in a writable one");
		let here = root.join("new.txt");
		assert_eq!(resolve(&here, true).expect("resolves"), (here, false));
		let file = root.join("a.txt");
		std::fs::write(&file, "x").expect("write");
		assert_eq!(resolve(&file, false).expect("resolves"), (file, true));
	}

	#[test]
	fn an_open_without_create_of_a_missing_path_fails() {
		let dir = tempfile::tempdir().expect("temp dir");
		let missing = dir.path().join("gone").join("a.txt");
		let error = resolve(&missing, false).expect_err("missing");
		assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
		let missing = dir.path().join("b.txt");
		assert_eq!(
			resolve(&missing, false).expect_err("missing").kind(),
			std::io::ErrorKind::NotFound
		);
	}
}
