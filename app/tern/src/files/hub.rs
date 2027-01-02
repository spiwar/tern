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
//! # Renames
//!
//! A window that renamed or moved a file or folder says so
//! ([`Request::Moved`]), and every buffer there follows: its path, watch,
//! journal, language server and later saves. One rename is taken at a time,
//! once no load or save of a file it concerns runs; opens and new saves wait
//! for it. A worker looks at both paths first ([`land`]): a rename undone
//! since moves nothing, and a save that ran across it and wrote the old name
//! again is carried over to the new one. Where another buffer has the new
//! path, a clean one gives way (its windows open the path again) and unsaved
//! text goes on as a new file beside it (`name copy.ext`). A file someone
//! else removed is no rename: it is reported deleted.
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
//! up), a dirty one until it is closed. Restored text nobody changed or let go
//! of ([`Request::Discard`]) stays when it is closed too: no user was asked.
//!
//! # Notes
//!
//! A note is a Markdown file the user never names: its path is
//! `note:<id>` ([`NOTE_PREFIX`]), which the hub keeps as
//! `<notes dir>/<id>.md` ([`notes_dir`]: beside the journals, in the host's
//! state directory) and creates on first open. Windows only ever see the
//! `note:` path. The hub saves a note itself, [`AUTOSAVE`] after its last
//! edit (and when its last window closes it, and before it stops), with
//! no journal (the save is as frequent and as atomic): a note is never
//! dirty. A hub that goes away before that save
//! leaves the text with the windows showing the note, which give it back to
//! the hub after it ([`Request::Recover`]). It goes on top of the file's
//! when it is the newer one for sure: the file is still the very one it grew
//! from, or it is a later revision of a text given back before. Any other
//! is refused, the buffer staying as its windows have it: the window that
//! gave it opens it as a note of its own. When another program changed the
//! file under unsaved text, the note is in conflict as a file is then: the
//! file keeps its text and the buffer its own, journaled and not saved,
//! until a window saves or reverts it. A note that cannot be saved is
//! journaled too.
//! An image pasted into a note ([`Request::SaveNoteImage`]) is kept beside
//! it as `<notes dir>/<id>-<n>.png`; the note links to it by that name, and
//! [`Request::Bytes`] of `note:<name>` reads it. A note's images go with its
//! file, whether its text still links to them or not; Save As first copies
//! those the text links to (any note's) beside the new file, and fails when
//! one cannot be copied. An image a window was told is kept is never lost to a
//! Save As, whichever window asks for that: it waits for the images on their
//! way, copies those not linked yet too, and the note takes no other meanwhile.
//! [`Request::DeleteNote`] removes a note;
//! Save As turns one into an ordinary file (the note file goes). A note
//! whose deletion never arrived (its window's link was down and the window
//! went away) is found once per hub lifetime by [`Hub::reconcile_notes`]:
//! the daemon hands it the notes its first structure names, and note files
//! nothing names, that are not open and were not written in the last
//! [`ORPHAN_AGE`], go; so do images as old whose note file is gone.

use std::{
	borrow::Cow,
	collections::{HashMap, HashSet, VecDeque},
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
		CHUNK, DISK, Disk, DiskChange, EntryKind, Error, GitBases, MAX_NOTE_IMAGE_BYTES, Meta,
		NOTE_PREFIX, REPLACE, ReplaceError, ReplaceTarget, Reply, Request, SaveFailure, image_owner,
		is_note_image, linked_image, note_id,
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

/// Disk states a buffer's own saves replaced that are remembered: a file
/// renamed under them still holds one.
const PAST: usize = 16;

/// Renames remembered for windows still asking for an old path.
const RENAMES: usize = 64;

/// Keys of renames remembered, so one told again moves nothing again.
const TAKEN: usize = 1024;

/// Texts given back that are remembered per note.
const SETTLED: usize = 64;

/// Files closed after their own saves that are remembered, for a rename one
/// of those crossed.
const CLOSED: usize = 16;

/// Changes kept per buffer for transforming late edits and resuming
/// windows.
const KEEP: usize = 4096;

/// Worker threads for disk work.
const WORKERS: usize = 4;

/// The first connection id [`Hub::attach`] hands out (daemon connections
/// count up from 1).
const IN_PROCESS: u64 = 1 << 62;

/// Where the part of a handle that names its hub starts
/// ([`first_handle`]).
const HUB_BITS: u32 = 32;

/// The first handle of a hub: its upper half is the hub's own, so a handle
/// a window had from a hub before never names a buffer of this one, and
/// tells which buffer a text comes from ([`Request::Recover`]). Hubs of
/// older builds count from 1.
fn first_handle() -> u64 {
	let mut bytes = [0; 4];
	if let Err(error) = getrandom::fill(&mut bytes) {
		tracing::warn!(error = %error, "cannot name the file hub");
		return 1;
	}
	let hub = (u32::from_le_bytes(bytes) >> 1) | 1;
	(u64::from(hub) << HUB_BITS) | 1
}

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

	/// The file a read of `path` by range means: a note (`note:<id>`), an
	/// image kept with one (`note:<name>`), else the path itself. `None` for
	/// any other `note:` path.
	fn readable(&self, path: &str) -> Option<PathBuf> {
		if let Some(id) = note_id(path) {
			return Some(self.file(id));
		}
		match path.strip_prefix(NOTE_PREFIX) {
			Some(name) => is_note_image(name).then(|| self.dir.join(name)),
			None => Some(expand_home(path)),
		}
	}
}

/// Keeps `png` with note `id`, whose file is `note`, as `<id>-<n>.png`
/// beside it (the first free `n`): the image's file name.
fn save_note_image(note: &Path, id: &str, png: &[u8]) -> Result<String, Error> {
	use std::io::Write as _;
	if png.len() > MAX_NOTE_IMAGE_BYTES {
		return Err(Error::TooLarge(png.len() as u64));
	}
	if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
		return Err(Error::Io(String::from("not a PNG image")));
	}
	let mut n = 1u64;
	let (name, path, mut file) = loop {
		let name = format!("{id}-{n}.png");
		let path = note.with_file_name(&name);
		match stencil_os::fs::private_files()
			.write(true)
			.create_new(true)
			.open(&path)
		{
			Ok(file) => break (name, path, file),
			Err(error) if error.kind() == io::ErrorKind::AlreadyExists => n += 1,
			Err(error) => return Err(error.into()),
		}
	};
	// The note is looked for last: one deleted meanwhile takes no image,
	// which nothing would remove.
	let kept = file
		.write_all(png)
		.and_then(|()| file.sync_all())
		.and_then(|()| std::fs::metadata(note));
	drop(file);
	if let Err(error) = kept {
		if let Err(error) = std::fs::remove_file(&path) {
			tracing::warn!(path = %path.display(), error = %error, "cannot remove unkept note image");
		}
		return Err(error.into());
	}
	Ok(name)
}

/// Copies the images kept in `notes` that `text` links to, and `others`,
/// beside `target`, the file `text` is about to be written to: the copies
/// made. A copy that fails, or another file with an image's name, undoes them
/// all.
fn copy_note_images(
	notes: &Path,
	text: &str,
	others: &[String],
	target: &Path,
) -> Result<Vec<PathBuf>, Error> {
	let targets = stencil_markdown::targets(text);
	let mut names: Vec<&str> = targets.iter().filter_map(|t| linked_image(t)).collect();
	names.extend(others.iter().map(String::as_str));
	names.sort_unstable();
	names.dedup();
	let mut copies = Vec::new();
	for name in names {
		let to = target.with_file_name(name);
		match copy_note_image(&notes.join(name), &to) {
			Ok(true) => copies.push(to),
			Ok(false) => {},
			Err(error) => {
				remove_copies(&copies);
				return Err(error);
			},
		}
	}
	Ok(copies)
}

/// Copies kept image `from` to `to`, a new file with a new file's usual
/// permissions; whether it made one. It does not when `to` holds the same
/// already, nor when `from` is gone (the note shows it as missing, too).
fn copy_note_image(from: &Path, to: &Path) -> Result<bool, Error> {
	let mut image = match std::fs::File::open(from) {
		Ok(image) => image,
		Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
		Err(error) => return Err(error.into()),
	};
	let mut copy = match std::fs::File::create_new(to) {
		Ok(copy) => copy,
		Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
			if same_content(from, to) {
				return Ok(false);
			}
			let name = to.file_name().unwrap_or_default().to_string_lossy();
			return Err(Error::Io(stencil_i18n::tr!(
				"cli.files_hub.a_different_file_has_the_images_name",
				name = stencil_i18n::Arg::display(&name),
			)));
		},
		Err(error) => return Err(error.into()),
	};
	let copied = io::copy(&mut image, &mut copy).and_then(|_| stencil_os::fs::sync(&copy));
	drop(copy);
	if let Err(error) = copied {
		remove_copies(&[to.to_path_buf()]);
		return Err(error.into());
	}
	Ok(true)
}

/// Whether `a` and `b` are both files holding the same bytes.
fn same_content(a: &Path, b: &Path) -> bool {
	let file = |path| disk::stat(path).ok().filter(|s| s.kind == EntryKind::File);
	let (Some(one), Some(other)) = (file(a), file(b)) else {
		return false;
	};
	one.size == other.size
		&& matches!((disk::hash(a), disk::hash(b)), (Ok((_, a)), Ok((_, b))) if a == b)
}

/// Removes `copies`, made for a Save As that failed.
fn remove_copies(copies: &[PathBuf]) {
	for copy in copies {
		if let Err(error) = std::fs::remove_file(copy) {
			tracing::warn!(path = %copy.display(), error = %error, "cannot remove note image copy");
		}
	}
}

/// Removes note file `note`, then the images kept with it: in this order,
/// as [`save_note_image`] looks for the note last. A note that cannot be
/// removed keeps its images.
fn remove_note(note: &Path) {
	if remove_note_file(note)
		&& let Some(dir) = note.parent()
		&& let Some(id) = note.file_stem().and_then(|id| id.to_str())
	{
		remove_images(dir, |owner, _| owner == id);
	}
}

/// Removes note file `note` alone; whether it is gone.
fn remove_note_file(note: &Path) -> bool {
	std::fs::remove_file(note)
		.or_else(|error| match error.kind() {
			io::ErrorKind::NotFound => Ok(()),
			_ => Err(error),
		})
		.inspect_err(|error| {
			tracing::warn!(path = %note.display(), error = %error, "cannot remove note");
		})
		.is_ok()
}

/// Removes the kept images in `dir` that `goes` says to, by their note's id
/// and their file.
fn remove_images(dir: &Path, goes: impl Fn(&str, &std::fs::DirEntry) -> bool) {
	for (name, entry) in notes_dir_files(dir) {
		if image_owner(&name).is_some_and(|owner| goes(owner, &entry))
			&& let Err(error) = std::fs::remove_file(entry.path())
		{
			tracing::warn!(path = %entry.path().display(), error = %error, "cannot remove note image");
		}
	}
}

/// The files in notes folder `dir` with their names (none when it is
/// missing).
fn notes_dir_files(dir: &Path) -> Vec<(String, std::fs::DirEntry)> {
	let entries = match std::fs::read_dir(dir) {
		Ok(entries) => entries,
		Err(error) => {
			if error.kind() != io::ErrorKind::NotFound {
				tracing::warn!(path = %dir.display(), error = %error, "cannot list notes");
			}
			return Vec::new();
		},
	};
	entries
		.filter_map(|entry| {
			let entry = entry
				.inspect_err(|error| {
					tracing::warn!(path = %dir.display(), error = %error, "cannot inspect note file");
				})
				.ok()?;
			Some((entry.file_name().into_string().ok()?, entry))
		})
		.collect()
}

/// Removes the note files (`<id>.md`) in `dir` whose id is not in `keep`
/// and that were not written for `age`, with their images, and the images
/// as old whose note file is gone (a crash or a late write left them). The
/// folder is listed twice however many go: for the notes, then for the images.
fn remove_orphans(dir: &Path, keep: &[String], age: Duration) {
	let now = std::time::SystemTime::now();
	let old = |entry: &std::fs::DirEntry| {
		entry
			.metadata()
			.and_then(|m| m.modified())
			.inspect_err(|error| {
				tracing::warn!(path = %entry.path().display(), error = %error,
					"cannot read orphan note metadata");
			})
			.is_ok_and(|at| now.duration_since(at).is_ok_and(|d| d >= age))
	};
	let keep: HashSet<&str> = keep.iter().map(String::as_str).collect();
	let mut gone = HashSet::new();
	for (name, entry) in notes_dir_files(dir) {
		if let Some(id) = name.strip_suffix(".md")
			&& !keep.contains(id)
			&& old(&entry)
			&& remove_note_file(&entry.path())
		{
			gone.insert(id.to_owned());
		}
	}
	remove_images(dir, |owner, entry| {
		let missing = || {
			let note = dir.join(format!("{owner}.md"));
			note.try_exists().is_ok_and(|there| !there)
		};
		gone.contains(owner) || !keep.contains(owner) && old(entry) && missing()
	});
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
	///
	/// # Errors
	/// When it did not finish, or some text is neither in its file nor
	/// journaled: only this hub has it.
	pub fn flush(&self) -> Result<(), String> {
		let (done, wait) = flume::unbounded();
		self
			.tx
			.send(Msg::Flush(done))
			.map_err(|error| error.to_string())?;
		wait
			.recv_timeout(FLUSH_WAIT)
			.map_err(|error| error.to_string())?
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
		/// The handle a window had of it, which it asks for by its path now.
		was:    Option<u64>,
	},
	/// The first rename waiting names these paths, their folders canonical.
	Placed {
		/// The old path.
		from: PathBuf,
		/// The new one.
		to:   PathBuf,
	},
	/// What a worker found of the first rename waiting.
	Landed {
		/// Its new path is there, and the old one is not.
		happened: bool,
		/// The buffers it concerns.
		buffers:  Vec<Landed>,
	},
	/// A worker kept an image with a note, or failed to.
	NoteImage {
		/// The note.
		handle: u64,
		/// The connection asking.
		conn:   u64,
		/// Its request id.
		id:     u64,
		/// The image's file name.
		result: Result<String, Error>,
	},
	/// Write what is not on disk yet, then say so.
	Flush(Sender<Result<(), String>>),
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
		/// The path the window was told.
		path:    String,
	},
	/// A save finished.
	Saved {
		/// The buffer.
		handle:  u64,
		/// The version written.
		version: u64,
		/// The connection that saved.
		conn:    u64,
		/// Save As: the path asked for.
		asked:   Option<String>,
		/// Save As: the file written.
		to:      Option<PathBuf>,
		/// What happened.
		result:  Result<(Rope, disk::Written), SaveFailure>,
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
		/// The path of the file compared.
		path:    PathBuf,
		/// Why.
		kind:    CheckKind,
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

/// A rename a window made ([`Request::Moved`]), waiting for the buffers it
/// concerns to follow.
struct Rename {
	/// The connection.
	conn:   u64,
	/// Its request id.
	id:     u64,
	/// Its number of its own ([`Request::Moved`]).
	key:    u64,
	/// It was told as it was made.
	fresh:  bool,
	/// The old path.
	from:   PathBuf,
	/// The new one.
	to:     PathBuf,
	/// Their folders are canonical ([`placed`]).
	placed: bool,
}

/// A buffer a rename concerns, as a worker looks at its file ([`land`]).
struct Moving {
	/// The buffer.
	handle:   u64,
	/// Its path.
	from:     PathBuf,
	/// Where the rename puts it.
	to:       PathBuf,
	/// Another buffer has that path.
	shared:   bool,
	/// The disk the buffer last matched.
	disk:     Option<Disk>,
	/// The ones its own saves replaced.
	past:     Vec<Disk>,
	/// [`Entry::followed`].
	followed: Vec<Disk>,
	/// [`Rename::fresh`].
	fresh:    bool,
}

/// What [`land`] found.
struct Landed {
	/// The buffer.
	handle: u64,
	/// Where the rename puts it.
	to:     PathBuf,
	/// A free path beside that for the unsaved text another buffer has
	/// there.
	aside:  Option<PathBuf>,
	/// How it goes there (`None`: it stays, the rename was undone).
	going:  Option<Going>,
}

/// How a buffer goes to its new path.
#[derive(Debug)]
enum Going {
	/// With its file (`None`: gone again).
	Along(Option<disk::Stat>),
	/// With its file, which now holds the save that had missed it.
	Carried(Disk),
	/// The file there does not hold the text the buffer had saved, and why:
	/// what the buffer last matched of it, if it ever did.
	Apart(Option<Disk>, SaveFailure),
	/// Back to its own file, having followed another at the old path: what
	/// it last matched of its own, and whether its text still grew from that.
	Back(Disk, bool),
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
	id:      u64,
	/// The connection showing it (`None` while it is away).
	conn:    Option<u64>,
	/// The connection its text is on the way to ([`State::attach`]), unless
	/// that may have closed it since ([`State::close`]).
	opening: Option<u64>,
	/// The version of the first text sent to it, and whether that was clean
	/// ([`State::attach`]): its window may lack any later change until it is
	/// live.
	sent:    Option<(u64, bool)>,
	/// The last sequence number applied.
	seq:     u64,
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

/// A file whose buffer went after its own saves.
struct Closed {
	/// Its path.
	path: PathBuf,
	/// What the last save wrote.
	disk: Disk,
	/// What the saves replaced.
	past: Vec<Disk>,
}

/// A note's text a window gives back ([`Request::Recover`]).
struct Given {
	/// The connection.
	conn:    u64,
	/// Its request id.
	id:      u64,
	/// The disk state it grew from.
	base:    Option<Disk>,
	/// The handle of the lost buffer it comes from.
	was:     u64,
	/// The window's replica of that buffer.
	replica: u64,
	/// The revision of that buffer it holds.
	version: u64,
	/// It holds changes past that revision.
	pending: bool,
	/// The text.
	text:    Rope,
}

/// A text a window gave back that is settled.
struct Settled {
	/// The handle of the lost buffer it comes from.
	was:     u64,
	/// The window's replica of that buffer.
	replica: u64,
	/// The revision of that buffer it held.
	version: u64,
	/// The version of this buffer that is that very revision.
	at:      Option<u64>,
}

/// What a text given back ([`Given`]) is to its note ([`Entry::weigh`]).
enum Verdict {
	/// The buffer has all of it.
	Held,
	/// It is the buffer's text further on.
	Newer,
	/// Neither is known to be the newer one.
	Unknown,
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
	path:        PathBuf,
	/// It is a note: its id (windows know it as `note:<id>`).
	note:        Option<String>,
	/// When a note's own save is due.
	save_at:     Option<Instant>,
	/// A note's texts windows gave back.
	settled:     Vec<Settled>,
	/// Its last window closed it: it goes once its save is written.
	closing:     bool,
	/// A note deleted while loading or saving: it goes (with its file)
	/// once that is done.
	delete:      bool,
	/// Still loading (the windows waiting, besides the one it streams to).
	loading:     Option<Vec<Waiter>>,
	/// The text.
	rope:        Rope,
	/// Sequences changes.
	server:      Server,
	/// The recent changes.
	log:         VecDeque<Logged>,
	/// How the file decodes.
	text:        TextMeta,
	/// It decoded with replacements.
	lossy:       bool,
	/// The disk the buffer last matched (`None`: a new file).
	disk:        Option<Disk>,
	/// The latest version known to match the disk.
	clean:       Option<u64>,
	/// Saved text, sharing unchanged rope nodes with the working copy.
	saved_text:  Option<Rope>,
	/// Its text came from a journal.
	restored:    bool,
	/// A window changed that text, or its user let go of it
	/// ([`Request::Discard`]): it closes as any other.
	answered:    bool,
	/// This user may not write the file.
	read_only:   bool,
	/// The disk change last reported and not resolved.
	seen:        Option<Outside>,
	/// The windows' copies.
	replicas:    Vec<Replica>,
	/// A save runs.
	saving:      bool,
	/// Saves to run after it, one per destination.
	save_next:   VecDeque<SaveRequest>,
	/// The save running is a Save As of a note.
	exporting:   bool,
	/// Images workers are keeping with this note.
	images_due:  usize,
	/// Images kept with this note that no text of it linked to yet: their
	/// windows' links are still on the way.
	images_new:  Vec<String>,
	/// It was saved while a rename was under way: its windows are told once
	/// the text is where the file is.
	unsaid:      bool,
	/// Windows its text is on the way to ([`State::attach`]).
	attaching:   usize,
	/// A comparison with the disk runs.
	checking:    bool,
	/// The disk changed again meanwhile.
	recheck:     bool,
	/// The watcher saw the file change and the buffer is not compared with
	/// it yet: when the first such batch came, and the last.
	settling:    Option<(Instant, Instant)>,
	/// When the journal is due.
	journal_at:  Option<Instant>,
	/// A journal is being written.
	journaling:  bool,
	/// The version the journal on disk holds.
	journaled:   Option<u64>,
	/// Journals it wrote under paths it had before, to go once the one of its
	/// path is written or it needs none.
	left:        Vec<PathBuf>,
	/// The disk states its own saves replaced, oldest first.
	past:        VecDeque<Disk>,
	/// The ones it followed the disk from, oldest first: with a rename not
	/// told yet, the file now at its path is another.
	followed:    VecDeque<Disk>,
	/// It was saved since it last followed the disk.
	saved_since: bool,
	/// Since when nobody shows it.
	idle_since:  Option<Instant>,
	/// Its stored versions as last read (`None`: in no repository, or not
	/// read yet).
	git:         Option<GitBases>,
	/// They were read once (windows are told the first read, whatever it
	/// found, so they know when it is done).
	git_known:   bool,
	/// The repository files watched for it ([`super::git::Read::files`]).
	probes:      Vec<PathBuf>,
	/// A read of its stored versions runs.
	git_busy:    bool,
	/// Another read is due when it lands.
	git_again:   bool,
}

impl Entry {
	/// A buffer of `rope`.
	const fn new(path: PathBuf, rope: Rope, text: TextMeta) -> Self {
		let server = Server::new(rope.len());
		Self {
			path,
			note: None,
			save_at: None,
			settled: Vec::new(),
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
			saved_text: None,
			restored: false,
			answered: false,
			read_only: false,
			seen: None,
			replicas: Vec::new(),
			saving: false,
			save_next: VecDeque::new(),
			exporting: false,
			images_due: 0,
			images_new: Vec::new(),
			unsaid: false,
			attaching: 0,
			checking: false,
			recheck: false,
			settling: None,
			journal_at: None,
			journaling: false,
			journaled: None,
			left: Vec::new(),
			past: VecDeque::new(),
			followed: VecDeque::new(),
			saved_since: false,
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

	/// Reuses a saved checkpoint only while it still describes this file.
	fn matches_saved_text(&self) -> bool {
		self.disk.is_some()
			&& self.clean.is_some()
			&& self.seen.is_none()
			&& self
				.saved_text
				.as_ref()
				.is_some_and(|text| text == &self.rope)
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

	/// It matches `disk` from now on, which another program left there.
	fn follows(&mut self, disk: Disk) {
		if let Some(before) = self.disk.replace(disk)
			&& (before.mtime, before.size, before.inode) != (disk.mtime, disk.size, disk.inode)
		{
			self.followed.push_back(before);
			if self.followed.len() > PAST {
				self.followed.pop_front();
			}
			self.saved_since = false;
		}
	}

	/// The path its journal goes by.
	fn journal_path(&self) -> PathBuf {
		PathBuf::from(self.public())
	}

	/// Whether it is a note in conflict with its file: journaled, not saved
	/// by itself.
	const fn disputed(&self) -> bool {
		self.note.is_some() && matches!(self.seen, Some(Outside::Modified(_)))
	}

	/// What `given` is to this note, open as `handle`.
	fn weigh(&self, handle: u64, given: &Given) -> Verdict {
		// Revisions compare only within one buffer.
		let known = given.was >> HUB_BITS != 0;
		// This hub had every change it acknowledged.
		let mut held = known && !given.pending && given.was >> HUB_BITS == handle >> HUB_BITS;
		// Nothing was written since the text it grew from.
		let mut newer = self.is_clean() && given.base.is_some() && self.disk == given.base;
		for s in &self.settled {
			if known && s.was == given.was {
				held |= s.replica == given.replica || (!given.pending && given.version <= s.version);
				newer |= s.at == Some(self.version()) && s.version <= given.version;
			}
		}
		if held || given.text == self.rope {
			return Verdict::Held;
		}
		if newer {
			Verdict::Newer
		} else {
			Verdict::Unknown
		}
	}

	/// Has `save` run after the one running; one to the same file asked
	/// before writes nothing it does not.
	fn queue_save(&mut self, save: SaveRequest) {
		self
			.save_next
			.retain(|queued| (queued.conn, &queued.to) != (save.conn, &save.to));
		self.save_next.push_back(save);
	}

	/// The save of its text as it is.
	fn save_job(&self, save: &SaveRequest) -> SaveJob {
		SaveJob {
			path:        save
				.to
				.as_deref()
				.map_or_else(|| self.path.clone(), expand_home),
			same:        save.to.is_none(),
			note:        self.note.is_some(),
			rope:        self.rope.snapshot(),
			text:        self.text,
			base:        self.disk,
			over:        save.over,
			create_dirs: save.create_dirs,
			export:      None,
		}
	}

	/// Whether a Save As of it runs or waits.
	fn exports(&self) -> bool {
		self.exporting || self.save_next.iter().any(|save| save.to.is_some())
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

	/// When it expires: [`LINGER`] after the last window left it, unless it
	/// has unsaved text or is on its way to a window.
	fn expires_at(&self) -> Option<Instant> {
		self
			.idle_since
			.filter(|_| self.is_clean() && self.attaching == 0)
			.map(|at| at + LINGER)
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
		if !self.images_new.is_empty() {
			let text = self.rope.to_string();
			self.images_new.retain(|name| !text.contains(name.as_str()));
		}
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
	/// Who waits for everything to be on disk ([`Hub::flush`]).
	flushes:        Vec<Sender<Result<(), String>>>,
	/// The journals workers write now, by [`Entry::journal_path`]: one at a
	/// time each.
	journal_writes: Vec<PathBuf>,
	/// The keys of the last [`TAKEN`] renames taken, and what each could not
	/// bring along ([`Reply::Failed`]).
	taken:          VecDeque<(u64, Option<Error>)>,
	/// The last [`CLOSED`] files closed after saves of their own.
	closed:         VecDeque<Closed>,
	/// Renames whose buffers have not followed yet, in order.
	renames:        VecDeque<Rename>,
	/// A worker looks at the first of them.
	probing:        bool,
	/// Opens resolved meanwhile ([`Msg::Resolved`]).
	waiting:        Vec<(u64, u64, Result<(PathBuf, bool), Error>, Option<u64>)>,
	/// The last [`RENAMES`] renames taken, oldest first, and the handle the
	/// next buffer got then.
	renamed:        VecDeque<(PathBuf, PathBuf, u64)>,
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
			next_handle: first_handle(),
			next_replica: 1,
			reconciled: false,
			git_watch: HashMap::new(),
			watched: HashMap::new(),
			searches: HashMap::new(),
			symbol_queries: HashMap::new(),
			flushes: Vec::new(),
			journal_writes: Vec::new(),
			taken: VecDeque::new(),
			closed: VecDeque::new(),
			renames: VecDeque::new(),
			probing: false,
			waiting: Vec::new(),
			renamed: VecDeque::new(),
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
			let note = note_id(&meta.path).map(str::to_owned);
			let path = if let Some(id) = &note {
				let file = self.notes.file(id);
				match create_note(&file).and_then(|()| dunce::canonicalize(&file)) {
					Ok(path) => path,
					Err(error) => {
						tracing::warn!(path = %file.display(), error = %error,
							"cannot restore a note's journal");
						continue;
					},
				}
			} else {
				PathBuf::from(&meta.path)
			};
			if self.paths.contains_key(&path) {
				continue;
			}
			let handle = self.next_handle;
			self.next_handle += 1;
			let mut entry = Entry::new(path.clone(), rope, meta.text);
			entry.lossy = meta.lossy;
			entry.disk = meta.disk;
			entry.note = note;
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
				[
					e.settled_at(),
					e.journal_at.filter(|_| !e.journaling),
					e.save_at.filter(|_| !e.saving),
					e.expires_at(),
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
					&& e.expires_at().is_some_and(|at| at <= now)
			})
			.map(|(&h, _)| h)
			.collect();
		for handle in expired {
			self.drop_entry(handle);
		}
		self.clear_left();
	}

	/// Deletes the journals buffers left under paths they had before, once
	/// each has the one it needs.
	fn clear_left(&mut self) {
		let Some(dir) = &self.journals else {
			return;
		};
		let mut gone = Vec::new();
		for entry in self.files.values_mut() {
			if !entry.left.is_empty()
				&& !entry.journaling
				&& (entry.is_clean() || entry.journaled.is_some())
			{
				gone.append(&mut entry.left);
			}
		}
		for path in gone {
			// Another buffer has the path now, and may have written its own.
			let owner = self.paths.get(&path).and_then(|h| self.files.get(h));
			if owner.is_none_or(|e| e.journaled.is_none() && !e.journaling) {
				journal::remove(dir, &path);
			}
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
			Msg::Resolved { conn, id, result, note, was } => {
				self.resolved(conn, id, result, note, was);
			},
			Msg::Placed { from, to } => {
				self.probing = false;
				if let Some(rename) = self.renames.front_mut() {
					rename.from = from;
					rename.to = to;
					rename.placed = true;
				}
				self.next_rename();
			},
			Msg::Landed { happened, buffers } => self.landed(happened, buffers),
			Msg::Reconcile(keep) => self.reconcile(keep),
			Msg::Flush(done) => {
				// What a running save writes would land over what is written
				// here: that buffer waits for it.
				self.flush();
				self.flushes.push(done);
				self.end_flushes();
			},
			Msg::Loaded { handle, result } => {
				self.loaded(handle, result);
				self.next_rename();
			},
			Msg::Attached { handle, conn, replica, version, path } => {
				if let Some(entry) = self.files.get_mut(&handle) {
					entry.attaching -= 1;
				}
				self.attached(handle, conn, replica, version, &path);
				self.next_rename();
			},
			Msg::NoteImage { handle, conn, id, result } => {
				self.image_kept(handle, conn, id, result);
			},
			Msg::Saved { handle, version, conn, asked, to, result } => {
				self.saved(handle, version, conn, asked, to, result);
				self.next_rename();
				self.end_flushes();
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
			Msg::Checked { handle, version, path, kind, check } => {
				if let Some(entry) = self.files.get_mut(&handle) {
					if entry.path == path {
						self.checked(handle, version, check);
					} else {
						// Of the path it had before: only what a window asked for
						// is looked at again.
						entry.checking = false;
						let recheck = std::mem::take(&mut entry.recheck);
						if matches!(kind, CheckKind::Revert(_)) {
							self.check(handle, kind);
						} else if recheck {
							self.check(handle, CheckKind::Watch);
						}
					}
				}
				// A rename may have waited for it.
				self.next_rename();
				self.end_flushes();
			},
			Msg::Journaled { handle, path, version } => {
				self.journal_writes.retain(|writing| *writing != path);
				self.journaled(handle, &path, version);
				self.end_flushes();
			},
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
				if replica.opening == Some(conn) {
					replica.opening = None;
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
			self.tell_meta(handle, entry, replica);
		}
	}

	/// Sends the window of `replica`, one of `entry`'s, open as `handle`, its
	/// metadata again.
	fn tell_meta(&self, handle: u64, entry: &Entry, replica: &Replica) {
		let Some(conn) = replica.conn.and_then(|c| self.conns.get(&c)) else {
			return;
		};
		conn.sink.send(Reply::Meta {
			id: 0,
			handle,
			replica: replica.id,
			meta: entry.meta(conn.access),
			version: entry.version(),
			size: entry.rope.len() as u64,
		});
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
			Request::Open { id, path, create } => self.open(conn, id, &path, create, None),
			Request::Resume { id, path, handle, replica, version } => {
				self.resume(conn, id, &path, handle, replica, version);
			},
			Request::Recover { id, handle, base, was, replica, version, pending, text } => {
				if self
					.conns
					.get(&conn)
					.is_none_or(|c| c.access != Access::Edit)
				{
					// A viewer has no text of its own to keep.
					sink.send(Reply::Resumed { id, handle, version });
					return;
				}
				self.take_back(handle, &Given { conn, id, base, was, replica, version, pending, text });
			},
			Request::Bytes { id, path, offset, len } => {
				let Some(path) = self.notes.readable(&path) else {
					return sink.send(Reply::Failed { id, error: Error::Denied });
				};
				self.pool.run(move || {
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
				// After a rename under way the file is elsewhere.
				if entry.saving || entry.loading.is_some() || !self.renames.is_empty() {
					entry.queue_save(save);
				} else {
					self.start_save(handle, save);
				}
			},
			Request::Revert { handle } => {
				if self.may_edit(conn, handle) {
					self.answer(handle);
					self.check(handle, CheckKind::Revert(None));
				}
			},
			Request::Discard { handle } => {
				if self.may_edit(conn, handle) {
					self.answer(handle);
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
			Request::Close { handle, replica, unseen } => self.close(conn, handle, replica, unseen),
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
									self.broadcast_edit(handle, &Reply::Edited {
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
				if !self
					.conns
					.get(&conn)
					.is_some_and(|c| c.access == Access::Edit)
				{
					sink.send(Reply::Formatted {
						id,
						text: None,
						formatter: String::new(),
						error: Some("read-only".to_owned()),
					});
					return;
				}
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
			Request::Moved { id, key, fresh, from, to } => {
				if let Some(told) = self.renames.iter_mut().find(|r| r.key == key) {
					// Under way: answered where its window is now.
					(told.conn, told.id) = (conn, id);
					return;
				}
				if let Some((_, lost)) = self.taken.iter().find(|(taken, _)| *taken == key) {
					// Its answer was lost: the same one again.
					sink.send(match lost.clone() {
						Some(error) => Reply::Failed { id, error },
						None => Reply::Moved { id },
					});
					return;
				}
				// A viewer moves no one's buffers.
				if self
					.conns
					.get(&conn)
					.is_some_and(|c| c.access == Access::Edit)
				{
					self.renames.push_back(Rename {
						conn,
						id,
						key,
						fresh,
						from: expand_home(&from),
						to: expand_home(&to),
						placed: false,
					});
					self.next_rename();
				} else {
					sink.send(Reply::Moved { id });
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
			Request::SaveNoteImage { id, path, png } => {
				// Failed, not refused: the window waits for this request's end.
				if let Err(error) = self.keep_image(conn, id, &path, png) {
					sink.send(Reply::Failed { id, error });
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
					self.broadcast_edit(handle, &Reply::Edited {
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
	/// open), then opens it for `conn`, whose window had it as `was`.
	fn open(&self, conn: u64, id: u64, path: &str, create: bool, was: Option<u64>) {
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
				let _ = tx.send(Msg::Resolved { conn, id, result, note: Some(note), was: None });
			});
			return;
		}
		let path = expand_home(path);
		self.pool.run(move || {
			let result = resolve(&path, create).map_err(Error::from);
			if let Err(error) = &result {
				tracing::warn!(id, path = %path.display(), error = %error, "cannot resolve file to open");
			}
			let _ = tx.send(Msg::Resolved { conn, id, result, note: None, was });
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
		was: Option<u64>,
	) {
		let Some(access) = self.conns.get(&conn).map(|c| c.access) else {
			return;
		};
		if note.is_none() && !self.renames.is_empty() {
			// A rename under way may put a buffer at this path, or this file
			// at another.
			self.waiting.push((conn, id, result, was));
			return;
		}
		if let Some(was) = was
			&& let Ok((path, _)) = &result
			&& let Some(now) = self.renamed_path(path, was)
		{
			// The file its window had, by the name it had then: a new, empty one
			// would open there.
			let (tx, path) = (self.tx.clone(), path.clone());
			self.pool.run(move || {
				let found = resolve(&path, false).or_else(|_| resolve(&now, false));
				let result = Ok(found.unwrap_or((path, false)));
				let _ = tx.send(Msg::Resolved { conn, id, result, note: None, was: None });
			});
			return;
		}
		let (path, exists) = match result {
			Ok(resolved) => resolved,
			Err(error) => {
				return self.send(conn, Reply::Failed { id, error });
			},
		};
		let replica = self.replica();
		if let Some(&handle) = self.paths.get(&path) {
			let entry = self.files.get_mut(&handle).expect("paths name open files");
			entry.replicas.push(Replica {
				id:      replica,
				conn:    None,
				opening: Some(conn),
				sent:    None,
				seq:     0,
			});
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
			entry.replicas.push(Replica {
				id:      replica,
				conn:    Some(conn),
				opening: None,
				sent:    None,
				seq:     0,
			});
			let meta = entry.meta(access);
			self.files.insert(handle, entry);
			self.send(conn, Reply::Meta { id, handle, replica, meta, version: 0, size: 0 });
			self.send(conn, Reply::Chunk {
				handle,
				offset: 0,
				text: Rope::new(),
				done: 0,
				last: true,
				replica,
			});
			// Untracked, but `git add` after its first save changes that.
			self.read_git([handle]);
			return;
		}
		let mut entry = Entry::new(path.clone(), Rope::new(), TextMeta::default());
		entry.note = note;
		entry.loading = Some(vec![Waiter { conn, id, replica, opener: true }]);
		entry.replicas.push(Replica {
			id:      replica,
			conn:    Some(conn),
			opening: None,
			sent:    None,
			seq:     0,
		});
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
		entry.saved_text = Some(entry.rope.snapshot());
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
		if self.renames.is_empty()
			&& let Some(save) = self
				.files
				.get_mut(&handle)
				.and_then(|e| e.save_next.pop_front())
		{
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
	fn attach(&mut self, handle: u64, conn: u64, id: u64, replica: u64) {
		let (Some(entry), Some(c)) = (self.files.get_mut(&handle), self.conns.get(&conn)) else {
			return;
		};
		entry.attaching += 1;
		let sent = (entry.version(), entry.is_clean());
		if let Some(r) = entry.replicas.iter_mut().find(|r| r.id == replica) {
			r.sent.get_or_insert(sent);
		}
		let meta = entry.meta(c.access);
		let (rope, version, sink, tx) =
			(entry.rope.snapshot(), entry.version(), c.sink.clone(), self.tx.clone());
		// Told before the text: a window that lost its link right after it
		// must not take a note in conflict for one its file is behind on.
		let outside = entry.seen.filter(|_| entry.disputed());
		let path = meta.path.clone();
		self.pool.run(move || {
			let size = rope.len() as u64;
			sink.send(Reply::Meta { id, handle, replica, meta, version, size });
			if let Some(outside) = outside {
				sink.send(outside.reply(handle, version));
			}
			stream(&rope, handle, replica, &sink);
			let _ = tx.send(Msg::Attached { handle, conn, replica, version, path });
		});
	}

	/// Connection `conn` has the snapshot at `version`, of the buffer as
	/// `path`: the changes since, then it is live.
	fn attached(&mut self, handle: u64, conn: u64, replica: u64, version: u64, path: &str) {
		if !self.conns.contains_key(&conn) {
			// It left meanwhile: the replica waits for it detached.
			return;
		}
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		let Some(at) = entry.replicas.iter().position(|r| r.id == replica) else {
			// Closed meanwhile.
			return;
		};
		if version < entry.log_base() {
			// Too much changed meanwhile: stream a newer snapshot.
			self.attach(handle, conn, 0, replica);
			return;
		}
		let r = &mut entry.replicas[at];
		r.conn = Some(conn);
		if r.opening.take().is_some() {
			// The last window showing it may have closed it meanwhile.
			entry.idle_since = None;
		}
		let entry = &self.files[&handle];
		for logged in entry.log.iter().filter(|l| l.version > version) {
			self.send(conn, edited(handle, logged));
		}
		// Renamed or became clean while the text went out.
		if (entry.public() != path || entry.is_clean() && entry.version() > version)
			&& let Some(replica) = entry.replicas.iter().find(|r| r.id == replica)
		{
			self.tell_meta(handle, entry, replica);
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
				// A handle of this hub's names the buffer whatever its path is by
				// now.
				&& (handle >> HUB_BITS != 0 || e.public() == path)
				&& version >= e.log_base()
				&& version <= e.version()
				&& e
					.replicas
					.iter()
					.any(|r| r.id == replica && r.conn.is_none())
		});
		if !live {
			self.open(conn, id, path, true, Some(handle));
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
		if (entry.public() != path || entry.note.is_none() && entry.is_clean())
			&& let Some(replica) = entry.replicas.iter().find(|r| r.id == replica)
		{
			self.tell_meta(handle, entry, replica);
		}
		// A note saved meanwhile: the window's text grew from that file.
		if entry.note.is_some()
			&& !entry.disputed()
			&& let (Some(version), Some(disk)) = (entry.clean, entry.disk)
		{
			self.send(conn, Reply::Saved { handle, version, disk });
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
		entry.answered = true;
		self.broadcast_edit(handle, &Reply::Edited { handle, version, origin, seq, changes });
	}

	/// Puts the text a window gave back into note `handle` where the buffer
	/// lacks it. One not known to be newer is refused, whatever other windows
	/// show staying as it is: its window has it still.
	fn take_back(&mut self, handle: u64, given: &Given) {
		let origin = self.replica();
		let entry = self.files.get_mut(&handle);
		let taken = entry
			.filter(|e| e.note.is_some() && e.loading.is_none())
			.and_then(|e| match e.weigh(handle, given) {
				Verdict::Held => Some((e, false)),
				Verdict::Newer => Some((e, true)),
				Verdict::Unknown => None,
			});
		let Some((entry, newer)) = taken else {
			tracing::info!(
				id = handle,
				"a recovered note differs from the one here: left to its window"
			);
			let error = Error::Io(String::from("the note holds another text"));
			return self.send(given.conn, Reply::Failed { id: given.id, error });
		};
		let mut edited = None;
		if newer {
			let changes = diff::line_changes(&entry.rope, &given.text);
			let version = entry.server.commit(changes.clone());
			// Every window takes it as another's change: none has this id.
			entry.apply(&self.lsp, version, origin, 0, changes.clone());
			edited = Some(Reply::Edited { handle, version, origin, seq: 0, changes });
		}
		let version = entry.version();
		if entry.settled.len() == SETTLED {
			entry.settled.remove(0);
		}
		entry.settled.push(Settled {
			was:     given.was,
			replica: given.replica,
			version: given.version,
			at:      (!given.pending && entry.rope == given.text).then_some(version),
		});
		if let Some(edited) = edited {
			self.broadcast_edit(handle, &edited);
		}
		self.send(given.conn, Reply::Resumed { id: given.id, handle, version });
	}

	/// Publishes clean metadata only after replicas have the matching edit.
	fn broadcast_edit(&mut self, handle: u64, reply: &Reply) {
		let became_clean = self.after_edit(handle);
		self.broadcast(handle, reply);
		if became_clean {
			self.broadcast_meta(handle);
		}
	}

	/// Schedules autosave or journaling unless the edit restored the saved text.
	fn after_edit(&mut self, handle: u64) -> bool {
		let Some(entry) = self.files.get_mut(&handle) else {
			return false;
		};
		let became_clean = !entry.is_clean() && !entry.saving && entry.matches_saved_text();
		if became_clean {
			entry.clean = Some(entry.version());
			entry.saved_text = Some(entry.rope.snapshot());
			entry.restored = false;
			if entry.journaled.take().is_some()
				&& let Some(dir) = &self.journals
			{
				journal::remove(dir, &entry.journal_path());
			}
		}
		if entry.note.is_some() && !entry.disputed() {
			entry.save_at = (!entry.is_clean()).then(|| Instant::now() + AUTOSAVE);
			return became_clean;
		}
		entry.journal_at = if entry.is_clean() || self.journals.is_none() {
			None
		} else {
			Some(Instant::now() + JOURNAL_AFTER)
		};
		became_clean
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
		let path = entry.journal_path();
		if self.journal_writes.contains(&path) {
			// Of a buffer that had the path before.
			entry.journal_at = Some(Instant::now() + JOURNAL_AFTER);
			return;
		}
		self.journal_writes.push(path.clone());
		entry.journaling = true;
		let (meta, rope, version) =
			(entry.meta(Access::Edit), entry.rope.snapshot(), entry.version());
		let tx = self.tx.clone();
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
		let current = self
			.files
			.get_mut(&handle)
			.filter(|e| e.journal_path() == path);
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
			journal::remove(&dir, path);
			entry.journaled = None;
		}
	}

	/// Keeps `png` with note `path` (`note:<id>`) on a worker, for request `id`
	/// of `conn`: [`Self::image_kept`] answers it. Refuses one for a note no
	/// window has open, or one a Save As turns into a file.
	fn keep_image(&mut self, conn: u64, id: u64, path: &str, png: Bytes) -> Result<(), Error> {
		let edits = self
			.conns
			.get(&conn)
			.is_some_and(|c| c.access == Access::Edit);
		let note = note_id(path).filter(|_| edits).ok_or(Error::Denied)?;
		let open = self
			.files
			.iter_mut()
			.find(|(_, e)| e.note.as_deref() == Some(note));
		let (&handle, entry) = open.ok_or(Error::NotFound)?;
		if entry.exports() {
			return Err(Error::Io(String::from("the note is being saved as a file")));
		}
		entry.images_due += 1;
		let (note, file, tx) = (note.to_owned(), self.notes.file(note), self.tx.clone());
		self.pool.run(move || {
			let result = save_note_image(&file, &note, &png).inspect_err(|error| {
				tracing::warn!(path = %file.display(), error = %error, "cannot keep note image");
			});
			let _ = tx.send(Msg::NoteImage { handle, conn, id, result });
		});
		Ok(())
	}

	/// A worker kept an image with note `handle` for request `id` of `conn`, or
	/// failed to; a Save As may have waited for it.
	fn image_kept(&mut self, handle: u64, conn: u64, id: u64, result: Result<String, Error>) {
		let mut next = None;
		if let Some(entry) = self.files.get_mut(&handle) {
			entry.images_due -= 1;
			if let Ok(name) = &result {
				entry.images_new.push(name.clone());
			}
			if entry.images_due == 0
				&& !entry.saving
				&& entry.loading.is_none()
				&& self.renames.is_empty()
			{
				next = entry.save_next.pop_front();
			}
		}
		self.send(conn, match result {
			Ok(name) => Reply::NoteImage { id, name },
			Err(error) => Reply::Failed { id, error },
		});
		if let Some(save) = next {
			self.start_save(handle, save);
		}
	}

	/// Starts saving `handle` on a worker; a note's Save As once the images on
	/// their way are kept ([`Self::image_kept`]).
	fn start_save(&mut self, handle: u64, save: SaveRequest) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		let exports = save.to.is_some() && entry.note.is_some();
		if exports && entry.images_due > 0 {
			entry.save_next.push_front(save);
			return;
		}
		entry.saving = true;
		entry.exporting = exports;
		entry.save_at = None;
		let mut job = entry.save_job(&save);
		job.export =
			exports.then(|| Export { notes: self.notes.dir.clone(), new: entry.images_new.clone() });
		let (version, conn, tx) = (entry.version(), save.conn, self.tx.clone());
		self.pool.run(move || {
			let (to, result) = match job.run() {
				Ok((target, written)) => ((!job.same).then_some(target), Ok((job.rope, written))),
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
			let _ = tx.send(Msg::Saved { handle, version, conn, asked: save.to, to, result });
		});
	}

	/// A save finished: the buffer is clean at `version` (moved to `to` for a
	/// Save As, `asked` by that name), or the saving window learns why not.
	fn saved(
		&mut self,
		handle: u64,
		version: u64,
		conn: u64,
		asked: Option<String>,
		to: Option<PathBuf>,
		result: Result<(Rope, disk::Written), SaveFailure>,
	) {
		let own = asked.is_none();
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		entry.saving = false;
		entry.exporting = false;
		match result {
			Ok((text, written)) => {
				tracing::debug!(id = handle, path = %to.as_ref().unwrap_or(&entry.path).display(),
					bytes = written.disk.size, "file saved");
				let disputed = entry.disputed();
				let journal = entry.journal_path();
				if to.is_some() {
					entry.past.clear();
					entry.followed.clear();
				} else {
					entry.saved_since = true;
					if let Some(before) = entry.disk {
						entry.past.push_back(before);
						if entry.past.len() > PAST {
							entry.past.pop_front();
						}
					}
				}
				entry.disk = Some(written.disk);
				let returned_to_saved = version != entry.version() && text == entry.rope;
				entry.clean = Some(if returned_to_saved {
					entry.version()
				} else {
					version
				});
				entry.saved_text = Some(text);
				entry.restored = false;
				entry.seen = None;
				if entry.is_clean() {
					entry.journal_at = None;
					if let Some(dir) = &self.journals {
						journal::remove(dir, &journal);
					}
					entry.journaled = None;
				} else if entry.note.is_some() && entry.save_at.is_none() {
					// Typed while a conflict was being saved away.
					entry.save_at = Some(Instant::now() + AUTOSAVE);
				}
				let moved = to.filter(|to| *to != entry.path);
				if let Some(to) = moved {
					let from = std::mem::replace(&mut entry.path, to.clone());
					let note = entry.note.take().is_some();
					if note {
						entry.save_at = None;
						// Deleting the note meanwhile does not mean the new file.
						entry.delete = false;
					}
					if note {
						entry.images_new.clear();
						// Typed while it was written: its links are copied too.
						let late = (!entry.is_clean()).then(|| entry.rope.snapshot());
						let (dir, note, to) = (self.notes.dir.clone(), from.clone(), to.clone());
						self.pool.run(move || {
							if let Some(late) = late
								&& let Err(error) = copy_note_images(&dir, &late.to_string(), &[], &to)
							{
								tracing::warn!(path = %note.display(), error = %error,
									"note kept: an image linked late cannot be copied");
								return;
							}
							// Saved As a file of its own: the note is gone, except
							// the other text of a conflict.
							if !disputed {
								remove_note(&note);
							}
						});
					}
					if let Some(dir) = &self.journals
						&& entry.journaled.is_some()
					{
						journal::remove(dir, &journal);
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
				if own && !self.renames.is_empty() {
					// It may have missed the file: said once that is known.
					if let Some(entry) = self.files.get_mut(&handle) {
						entry.unsaid = true;
					}
				} else {
					self.broadcast(handle, &Reply::Saved { handle, version, disk: written.disk });
					if returned_to_saved {
						self.broadcast_meta(handle);
					}
				}
				if let Some(entry) = self.files.get(&handle)
					&& entry.note.is_none()
				{
					let snap = entry.rope.snapshot();
					self.lsp.did_save(&entry.path, Some(&snap));
				}
			},
			Err(SaveFailure::Changed(disk)) if conn == AUTO => self.dispute(handle, disk),
			Err(failure) if conn == AUTO => {
				if self.journals.is_some() {
					entry.journal_at = Some(Instant::now());
				}
				self.broadcast(handle, &Reply::SaveFailed { handle, to: None, failure });
			},
			Err(failure) => {
				// A failed Save As took the place of the note's own save, still
				// due.
				if !own
					&& entry.note.is_some()
					&& !entry.disputed()
					&& !entry.is_clean()
					&& entry.save_next.is_empty()
				{
					entry.save_next.push_back(SaveRequest::auto());
				}
				self.send(conn, Reply::SaveFailed { handle, to: asked, failure });
			},
		}
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		if entry.delete {
			return self.delete_now(handle);
		}
		// Text that did not get into its file stays, journaled.
		if entry.closing
			&& entry.replicas.is_empty()
			&& entry.save_next.is_empty()
			&& entry.is_clean()
		{
			return self.drop_entry(handle);
		}
		if entry.recheck && !entry.checking {
			entry.recheck = false;
			self.check(handle, CheckKind::Watch);
		}
		if self.renames.is_empty()
			&& let Some(save) = self
				.files
				.get_mut(&handle)
				.and_then(|e| e.save_next.pop_front())
		{
			self.start_save(handle, save);
		}
	}

	/// Note `handle` is in conflict with its file, which another program
	/// changed to `disk` under its text.
	fn dispute(&mut self, handle: u64, disk: Disk) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		tracing::info!(id = handle, path = %entry.path.display(), "a note's file changed under it");
		let outside = Outside::Modified(disk);
		entry.seen = Some(outside);
		entry.save_at = None;
		if self.journals.is_some() {
			entry.journal_at = Some(Instant::now());
		}
		let reply = outside.reply(handle, entry.version());
		self.broadcast(handle, &reply);
	}

	/// Where the renames taken since a window had `path` as buffer `was` put
	/// it, when elsewhere.
	fn renamed_path(&self, path: &Path, was: u64) -> Option<PathBuf> {
		let mut at: Option<PathBuf> = None;
		// A file opened since by an old name is that one, and handles of
		// another hub say nothing of when.
		let since = self
			.renamed
			.iter()
			.filter(|(.., next)| was < *next && was >> HUB_BITS == next >> HUB_BITS);
		for (from, to, _) in since {
			if let Some(now) = below(at.as_deref().unwrap_or(path), from, to) {
				at = Some(now);
			}
		}
		at.filter(|at| at != path)
	}

	/// Answers the save of `handle` held back for a rename ([`Entry::unsaid`]).
	fn say_saved(&mut self, handle: u64) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		if !std::mem::take(&mut entry.unsaid) {
			return;
		}
		let reply = match entry.clean.zip(entry.disk) {
			Some((version, disk)) => Reply::Saved { handle, version, disk },
			None => {
				Reply::SaveFailed { handle, to: None, failure: SaveFailure::Error(Error::NotFound) }
			},
		};
		self.broadcast(handle, &reply);
	}

	/// Answers every save asked of `handle`, which goes: one waiting is done
	/// when its file `holds` the text already.
	fn say_saves(&mut self, handle: u64, holds: bool) {
		self.say_saved(handle);
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		let saved = entry.clean.zip(entry.disk).filter(|_| holds);
		for save in std::mem::take(&mut entry.save_next) {
			let reply = match saved {
				Some((version, disk)) if save.to.is_none() => Reply::Saved { handle, version, disk },
				_ => Reply::SaveFailed {
					handle,
					to: save.to,
					failure: SaveFailure::Error(Error::NotFound),
				},
			};
			self.send(save.conn, reply);
		}
	}

	/// Goes on with the first rename waiting, unless a worker looks at it or
	/// a file it concerns still loads, saves or is compared; without one, with
	/// what waited for the renames.
	fn next_rename(&mut self) {
		if self.probing {
			return;
		}
		let Some(rename) = self.renames.front() else {
			for (conn, id, result, was) in std::mem::take(&mut self.waiting) {
				self.resolved(conn, id, result, None, was);
			}
			let due: Vec<u64> = self
				.files
				.iter()
				.filter(|(_, e)| {
					e.unsaid || !e.save_next.is_empty() && !e.saving && e.loading.is_none()
				})
				.map(|(&h, _)| h)
				.collect();
			for handle in due {
				self.say_saved(handle);
				let entry = self.files.get_mut(&handle).expect("listed above");
				let save = if entry.saving {
					None
				} else {
					entry.save_next.pop_front()
				};
				if let Some(save) = save {
					self.start_save(handle, save);
				}
			}
			return;
		};
		let (from, to, tx) = (rename.from.clone(), rename.to.clone(), self.tx.clone());
		if !rename.placed {
			self.probing = true;
			self.pool.run(move || {
				let _ = tx.send(Msg::Placed { from: placed(&from), to: placed(&to) });
			});
			return;
		}
		let fresh = rename.fresh;
		// A comparison may settle which file the buffer is of.
		let busy = |e: &Entry| e.saving || e.checking || e.loading.is_some() || e.attaching > 0;
		// First what a file closed since may have saved across it.
		let mut moving: Vec<Moving> = self
			.closed
			.iter()
			.filter(|_| fresh)
			.filter_map(|closed| {
				Some(Moving {
					// No buffer has this one.
					handle: 0,
					to: below(&closed.path, &from, &to)?,
					from: closed.path.clone(),
					shared: false,
					disk: Some(closed.disk),
					past: closed.past.clone(),
					followed: Vec::new(),
					fresh,
				})
			})
			.collect();
		for (&handle, entry) in &self.files {
			let Some(to) = below(&entry.path, &from, &to).filter(|_| entry.note.is_none()) else {
				continue;
			};
			let other = self
				.paths
				.get(&to)
				.filter(|&&h| h != handle)
				.and_then(|h| self.files.get(h));
			if busy(entry) || other.is_some_and(busy) {
				// Gone on with once that is done.
				return;
			}
			moving.push(Moving {
				handle,
				from: entry.path.clone(),
				to,
				shared: other.is_some(),
				disk: entry.disk,
				past: entry.past.iter().copied().collect(),
				followed: entry.followed.iter().copied().collect(),
				fresh,
			});
		}
		let open: Vec<PathBuf> = if moving.iter().any(|m| m.shared) {
			self.paths.keys().cloned().collect()
		} else {
			Vec::new()
		};
		self.probing = true;
		self.pool.run(move || {
			let buffers: Vec<Landed> = moving
				.into_iter()
				.map(|m| {
					let going = land(&m);
					let aside = m.shared.then(|| free_beside(&m.to, &open));
					Landed { handle: m.handle, to: m.to, aside, going }
				})
				.collect();
			let there = |path: &Path| std::fs::symlink_metadata(path).is_ok();
			let happened = buffers.iter().any(|b| b.going.is_some())
				|| there(&to) && !there(&from)
				|| one_file(&from, &to);
			let _ = tx.send(Msg::Landed { happened, buffers });
		});
	}

	/// The first rename waiting was looked at: its buffers and the files
	/// followed without one go to their new paths, and its window is told.
	fn landed(&mut self, happened: bool, buffers: Vec<Landed>) {
		self.probing = false;
		let Some(Rename { conn, id, key, from, to, .. }) = self.renames.pop_front() else {
			return;
		};
		tracing::debug!(id, path = %to.display(), happened, count = buffers.len(),
			"open files follow a rename");
		if happened {
			let watched: Vec<((u64, u64), PathBuf, PathBuf)> = self
				.watched
				.iter()
				.filter_map(|(&key, path)| Some((key, path.clone(), below(path, &from, &to)?)))
				.collect();
			for (key, old, new) in watched {
				if let Some(watch) = &self.watch {
					watch.add(&new);
				}
				self.watched.insert(key, new.clone());
				self.unwatch(&old);
				self.tell_stat(key.0, key.1, &new);
			}
			self.renamed.push_back((from, to, self.next_handle));
			if self.renamed.len() > RENAMES {
				self.renamed.pop_front();
			}
		}
		let mut lost = None;
		for Landed { handle, to, aside, going } in buffers {
			match going {
				Some(Going::Apart(_, failure)) if !self.files.contains_key(&handle) => {
					// Its window is gone: the one that renamed it hears of it.
					let why = match failure {
						SaveFailure::Changed(_) => String::new(),
						SaveFailure::Error(error) => format!(": {error}"),
					};
					lost = Some(Error::Io(format!("{}{why}", to.display())));
				},
				Some(going) => self.go(handle, to, aside, going),
				None => {},
			}
		}
		self.taken.push_back((key, lost.clone()));
		if self.taken.len() > TAKEN {
			self.taken.pop_front();
		}
		self.send(conn, match lost {
			Some(error) => Reply::Failed { id, error },
			None => Reply::Moved { id },
		});
		self.next_rename();
		self.end_flushes();
	}

	/// Buffer `handle` follows its file to `to`. Another buffer there goes on
	/// as `aside` when it holds unsaved text, else one of the two gives way.
	fn go(&mut self, handle: u64, to: PathBuf, aside: Option<PathBuf>, going: Going) {
		let Some(entry) = self.files.get(&handle) else {
			return;
		};
		let clean = entry.is_clean();
		let mut gives_way = None;
		if let Some(&other) = self.paths.get(&to).filter(|&&h| h != handle)
			&& let Some(there) = self.files.get_mut(&other)
		{
			let read = there
				.disk
				.is_some_and(|disk| matches!(&going, Going::Along(Some(stat)) if stat.same(&disk)));
			if clean && read {
				// The renamed file, opened again by its new name: one buffer.
				let from = std::mem::replace(
					&mut self.files.get_mut(&handle).expect("looked up above").path,
					to,
				);
				self.broadcast_meta(handle);
				self.files.get_mut(&handle).expect("looked up above").path = from;
				self.say_saves(handle, true);
				return self.give_way(handle);
			}
			if let Some(aside) = aside.filter(|_| !there.is_clean()) {
				there.disk = None;
				there.clean = None;
				there.seen = None;
				there.past.clear();
				there.followed.clear();
				self.rekey(other, aside, None);
				// The rename replaced what it had saved.
				self.say_saved(other);
			} else {
				gives_way = Some(other);
			}
		}
		let entry = self.files.get_mut(&handle).expect("looked up above");
		let mut failed = None;
		match going {
			Going::Along(_) => {},
			Going::Carried(disk) => entry.disk = Some(disk),
			Going::Apart(disk, failure) => {
				if let (None, SaveFailure::Changed(own)) = (disk, &failure) {
					// Its file for the next rename all the same.
					entry.followed = VecDeque::from([*own]);
				}
				entry.disk = disk;
				entry.clean = None;
				entry.unsaid = false;
				failed = Some(failure);
			},
			Going::Back(own, grew) => {
				// Without what it grew from, unsaved text is in conflict there;
				// a clean buffer reads its file again.
				if !grew {
					if entry.saved_since {
						entry.clean = None;
					}
					// What was saved went to the other file.
					if std::mem::take(&mut entry.unsaid) {
						failed = Some(SaveFailure::Changed(own));
					}
				}
				entry.disk = grew.then_some(own);
				entry.followed = VecDeque::from([own]);
			},
		}
		self.rekey(handle, to, gives_way);
		if let Some(failure) = failed {
			// Said to be saved or about to be: it is not, there.
			self.broadcast(handle, &Reply::SaveFailed { handle, to: None, failure });
		}
		// The file may hold something else by now, and what was heard of the
		// old path meant this rename.
		self.check(handle, CheckKind::Watch);
	}

	/// Buffer `handle` is of the file `to` from now on, in place of the
	/// buffer `gives_way`.
	fn rekey(&mut self, handle: u64, to: PathBuf, gives_way: Option<u64>) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		let from = std::mem::replace(&mut entry.path, to.clone());
		entry.settling = None;
		if entry.seen == Some(Outside::Deleted) {
			entry.seen = None;
		}
		if (entry.journaled.take().is_some() || entry.journaling) && !entry.left.contains(&from) {
			entry.left.push(from.clone());
		}
		entry.left.retain(|path| *path != to);
		if self.journals.is_some() && !entry.is_clean() {
			entry.journal_at = Some(Instant::now());
		}
		if self.paths.get(&from) == Some(&handle) {
			self.paths.remove(&from);
		}
		self.paths.insert(to.clone(), handle);
		self.unwatch(&from);
		if let Some(watch) = &self.watch {
			watch.add(&to);
		}
		self.lsp.did_close(&from);
		// First, so a window showing both finds this one open there.
		self.broadcast_meta(handle);
		if let Some(other) = gives_way {
			self.give_way(other);
		}
		let entry = &self.files[&handle];
		self
			.lsp
			.did_open(to, entry.version(), entry.rope.snapshot());
		self.read_git([handle]);
	}

	/// Clean buffer `handle` goes: its windows open the file by its path
	/// again, and find the buffer that has it.
	fn give_way(&mut self, handle: u64) {
		let Some(entry) = self.files.get(&handle) else {
			return;
		};
		let reply =
			Reply::Changed { handle, version: entry.version(), disk: None, kind: DiskChange::Binary };
		self.say_saves(handle, false);
		self.broadcast(handle, &reply);
		self.drop_entry(handle);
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
		if self.probing {
			// Its file may be elsewhere: looked at again once that is known.
			let now = Instant::now();
			entry.settling = Some((now, now));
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
			let _ = tx.send(Msg::Checked { handle, version, path: job.path, kind, check });
		});
	}

	/// What the comparison of `handle` at `version` with its file found.
	fn checked(&mut self, handle: u64, version: u64, check: Check) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		entry.checking = false;
		// A note journaled as it could not be saved: its file decides whether
		// it may be now.
		let journaled = entry.note.is_some() && entry.restored && !entry.disputed();
		match check {
			Check::Unchanged if journaled => {
				self.after_edit(handle);
			},
			Check::Modified(disk) if journaled => self.dispute(handle, disk),
			Check::Unchanged => {},
			Check::Touched(disk) => {
				if entry.disk.is_some_and(|d| d.hash == disk.hash) {
					entry.follows(disk);
				}
			},
			Check::Holds(disk) => {
				// A restored journal already saved, or another program wrote
				// what the buffer holds: its windows learn it is clean. Its
				// text did not come from there, as with a save.
				if entry.disk.is_none_or(|before| before.hash != disk.hash) {
					entry.saved_text = None;
				}
				entry.follows(disk);
				entry.saved_since = true;
				if entry.version() == version {
					entry.clean = Some(version);
					entry.saved_text = Some(entry.rope.snapshot());
					entry.restored = false;
					entry.seen = None;
					entry.journal_at = None;
					if entry.journaled.take().is_some()
						&& let Some(dir) = &self.journals
					{
						journal::remove(dir, &entry.journal_path());
					}
					self.broadcast_meta(handle);
				}
			},
			Check::Deleted if !self.renames.is_empty() => {
				// Gone, or one of these: looked at again after them.
				let now = Instant::now();
				entry.settling = Some((now, now));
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
				self.broadcast(handle, &Reply::SaveFailed { handle, to: None, failure });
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
		// A note's next save writes over what else changed its file.
		let unasked =
			entry.note.is_some() && !entry.disputed() && matches!(outside, Outside::Modified(_));
		if entry.seen == Some(outside) || unasked {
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
		self.say_saves(handle, false);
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
		entry.follows(disk);
		entry.clean = Some(version);
		entry.saved_text = Some(entry.rope.snapshot());
		entry.restored = false;
		entry.seen = None;
		entry.journal_at = None;
		if entry.journaled.take().is_some()
			&& let Some(dir) = &self.journals
		{
			journal::remove(dir, &entry.journal_path());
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

	/// `handle`'s user does not save its unsaved text.
	fn answer(&mut self, handle: u64) {
		if let Some(entry) = self.files.get_mut(&handle) {
			entry.answered = true;
		}
	}

	/// Connection `conn` closed its copy `replica` of `handle`: the last
	/// window closing it drops the buffer, unless it holds unsaved text nobody
	/// was asked about: `unseen` there, or restored.
	///
	/// An older window names no copy (0): all it shows go. One on its way may
	/// be a later one it still wants, so it stays, but does not keep the buffer
	/// from expiring.
	fn close(&mut self, conn: u64, handle: u64, replica: u64, unseen: bool) {
		let Some(entry) = self.files.get_mut(&handle) else {
			return;
		};
		// Nobody was asked about unsaved changes the window did not show, nor
		// about restored ones no window changed or let go of: the buffer lingers.
		let mut unasked = unseen || entry.restored && !entry.answered;
		if replica == 0 {
			entry.replicas.retain(|r| r.conn != Some(conn));
			for r in &mut entry.replicas {
				r.opening = r.opening.filter(|&c| c != conn);
			}
			if let Some(waiters) = &mut entry.loading {
				waiters.retain(|w| w.conn != conn);
			}
		} else {
			let own = |r: &Replica| r.id == replica && r.conn.or(r.opening) == Some(conn);
			let Some(at) = entry.replicas.iter().position(own) else {
				return;
			};
			// Not live yet, it lacks what changed since its text was sent.
			let gone = entry.replicas.remove(at);
			unasked |= gone.conn.is_none() && gone.sent != Some((entry.version(), entry.is_clean()));
			if let Some(waiters) = &mut entry.loading {
				waiters.retain(|w| w.replica != replica);
			}
		}
		// A note in conflict stays, in both texts, for the next window.
		let last = entry.replicas.is_empty() && entry.loading.is_none() && !entry.disputed();
		if last && !entry.save_next.is_empty() {
			// Asked before it closed: dropped once those are done.
			entry.closing = true;
		} else if last && entry.note.is_some() && (entry.saving || !entry.is_clean()) {
			// A note keeps its last words: saved now, dropped once written.
			entry.closing = true;
			if !entry.saving {
				self.start_save(handle, SaveRequest::auto());
			}
		} else if last && !unasked && !entry.saving {
			self.drop_entry(handle);
		} else if !entry.shown() && entry.idle_since.is_none() {
			entry.idle_since = Some(Instant::now());
		}
	}

	/// Deletes note `path` (`note:<id>`): its buffer, its file and its
	/// images, once a load or save of it is done.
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
				self.pool.run(move || remove_note(&file));
			},
		}
	}

	/// Deletes, on a worker, the notes not in `keep`, not open and left
	/// alone for [`ORPHAN_AGE`] ([`remove_orphans`]; the first call only).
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

	/// Forgets note `handle` and removes its file and its images.
	fn delete_now(&mut self, handle: u64) {
		let Some(entry) = self.files.get(&handle) else {
			return;
		};
		let file = entry.path.clone();
		let reply = Outside::Deleted.reply(handle, entry.version());
		self.say_saves(handle, false);
		self.broadcast(handle, &reply);
		self.drop_entry(handle);
		self.pool.run(move || remove_note(&file));
	}

	/// Forgets `handle` and its journal.
	fn drop_entry(&mut self, handle: u64) {
		if let Some(entry) = self.files.get(&handle)
			&& entry.note.is_none()
			&& entry.is_clean()
			&& !entry.past.is_empty()
			&& let Some(disk) = entry.disk
		{
			self.closed.push_back(Closed {
				path: entry.path.clone(),
				disk,
				past: entry.past.iter().copied().collect(),
			});
			if self.closed.len() > CLOSED {
				self.closed.pop_front();
			}
		}
		if let Some(entry) = self.files.get(&handle)
			&& let Some(dir) = &self.journals
			&& (entry.journaled.is_some() || entry.journaling)
		{
			journal::remove(dir, &entry.journal_path());
		}
		if let Some(entry) = self.files.get_mut(&handle) {
			// No journal of it is needed any more: those left go too.
			entry.clean = Some(entry.version());
			entry.journaling = false;
		}
		self.clear_left();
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
		// The workers are done: what was asked of them since never ran.
		self.journal_writes.clear();
		for entry in self.files.values_mut() {
			entry.saving = false;
		}
		self.flush();
		self.clear_left();
		if self.notes.temporary
			&& let Err(error) = std::fs::remove_dir_all(&self.notes.dir)
			&& error.kind() != io::ErrorKind::NotFound
		{
			tracing::warn!(path = %self.notes.dir.display(), error = %error,
				"cannot remove temporary note directory");
		}
	}

	/// Answers the flushes waiting once no worker saves, journals or moves
	/// anything, having written what changed during that.
	fn end_flushes(&mut self) {
		if self.flushes.is_empty()
			|| !self.journal_writes.is_empty()
			|| !self.renames.is_empty()
			|| self.files.values().any(|e| e.saving)
		{
			return;
		}
		self.flush();
		// Without journals only a note's text is meant to outlive the hub.
		let only_here = self.files.values().find(|e| {
			e.loading.is_none()
				&& !e.is_clean()
				&& e.journaled != Some(e.version())
				&& (self.journals.is_some() || e.note.is_some())
		});
		let result = only_here.map_or(Ok(()), |e| Err(format!("cannot write {}", e.path.display())));
		for done in self.flushes.drain(..) {
			let _ = done.send(result.clone());
		}
	}

	/// Writes, here and now, what is not on disk yet (a process quitting,
	/// the hub stopping or being replaced), except buffers a worker saves.
	fn flush(&mut self) {
		let _span = tracing::debug_span!("file_hub_flush", count = self.files.len()).entered();
		let handles: Vec<u64> = self
			.files
			.iter()
			.filter(|(_, e)| e.loading.is_none() && !e.saving && !e.is_clean())
			.map(|(&h, _)| h)
			.collect();
		for handle in handles {
			let entry = self.files.get_mut(&handle).expect("listed above");
			if entry.note.is_some() && !entry.disputed() {
				let version = entry.version();
				match entry.save_job(&SaveRequest::auto()).run() {
					Ok((_, written)) => {
						entry.disk = Some(written.disk);
						entry.clean = Some(version);
						entry.saved_text = Some(entry.rope.snapshot());
						entry.restored = false;
						entry.save_at = None;
						entry.journal_at = None;
						// Of a save that failed before.
						if entry.journaled.take().is_some()
							&& let Some(dir) = &self.journals
						{
							journal::remove(dir, &entry.journal_path());
						}
						self.broadcast(handle, &Reply::Saved { handle, version, disk: written.disk });
						continue;
					},
					Err(SaveFailure::Changed(disk)) => self.dispute(handle, disk),
					Err(SaveFailure::Error(error)) => {
						tracing::error!(path = %entry.path.display(), error = %error,
							"cannot flush note");
					},
				}
			}
			let entry = &self.files[&handle];
			if let Some(dir) = &self.journals
				&& entry.journaled != Some(entry.version())
				&& !self.journal_writes.contains(&entry.journal_path())
				&& journal::write(dir, &entry.meta(Access::Edit), &entry.rope).is_ok()
				&& let Some(entry) = self.files.get_mut(&handle)
			{
				entry.journaled = Some(entry.version());
				entry.journal_at = None;
			}
		}
	}
}

/// `path` with its folder canonical: the renamed file itself may be gone,
/// and a link renamed is not the file it names.
fn placed(path: &Path) -> PathBuf {
	match (path.parent(), path.file_name()) {
		(Some(dir), Some(name)) => {
			dunce::canonicalize(dir).map_or_else(|_| path.to_path_buf(), |dir| dir.join(name))
		},
		_ => path.to_path_buf(),
	}
}

/// Where `path` is once `from`, itself or a folder holding it, is `to`.
fn below(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
	let rest = path.strip_prefix(from).ok()?;
	Some(if rest.as_os_str().is_empty() {
		to.to_path_buf()
	} else {
		to.join(rest)
	})
}

/// Whether `a` and `b` spell the path of one file (a rename that changed
/// only case, where case names no other file).
fn one_file(a: &Path, b: &Path) -> bool {
	dunce::canonicalize(a).is_ok_and(|a| dunce::canonicalize(b).is_ok_and(|b| a == b))
}

/// A path beside `path` that no file and none of `open` has.
fn free_beside(path: &Path, open: &[PathBuf]) -> PathBuf {
	let stem = path.file_stem().unwrap_or_default().to_string_lossy();
	let ext = path
		.extension()
		.map_or_else(String::new, |ext| format!(".{}", ext.to_string_lossy()));
	let mut n = 1u32;
	loop {
		let name = if n == 1 {
			format!("{stem} copy{ext}")
		} else {
			format!("{stem} copy {n}{ext}")
		};
		let free = path.with_file_name(name);
		if !open.contains(&free) && std::fs::symlink_metadata(&free).is_err() {
			return free;
		}
		n += 1;
	}
}

/// How a buffer goes where a rename puts it, from what is at both paths:
/// `None` when it stays, the rename undone or, told late, not known to be of
/// this buffer's file (where files have no number, a copy looks the same).
fn land(moving: &Moving) -> Option<Going> {
	let there = disk::stat(&moving.to).ok();
	let here = disk::stat(&moving.from).ok();
	let moved = there.is_some_and(|there| moving.disk.is_some_and(|disk| there.same(&disk)));
	if !moved
		&& let Some(there) = there
		&& let Some(own) = moving.followed.iter().rev().find(|disk| there.same(disk))
	{
		// The buffer followed whatever came to the old path instead.
		let same = moving.disk.is_some_and(|disk| disk.hash == own.hash);
		return Some(Going::Back(*own, same));
	}
	if !moving.fresh {
		// The very file, or by now another one than what is at the old path.
		let known = there.is_some_and(|there| there.inode != 0)
			|| here.is_some_and(|here| moving.disk.is_some_and(|disk| !here.same(&disk)));
		let one = known || here.is_none() || one_file(&moving.from, &moving.to);
		return (moved && one).then_some(Going::Along(there));
	}
	let Some(here) = here else {
		return Some(Going::Along(there));
	};
	let now = there?;
	let ours = moving.disk.filter(|disk| here.same(disk));
	let (Some(last), false) = (ours, moved || one_file(&moving.from, &moving.to)) else {
		// One file by two spellings, or someone else's new one at the old path.
		return Some(Going::Along(there));
	};
	// The old path holds what this buffer wrote last, by a save that missed the
	// rename. Only the very file that save was to replace takes it.
	let Some(replaced) = moving.past.iter().rev().find(|disk| now.same(disk)) else {
		let failure = match disk::hash(&moving.to) {
			Ok((stat, hash)) => SaveFailure::Changed(stat.disk(hash)),
			Err(error) => SaveFailure::Error(error.into()),
		};
		return Some(Going::Apart(None, failure));
	};
	Some(match carry(&moving.from, &moving.to, &last) {
		Ok(written) => Going::Carried(written),
		Err(error) => {
			tracing::warn!(path = %moving.to.display(), error = %error,
				"cannot bring a save to the renamed file");
			Going::Apart(Some(*replaced), SaveFailure::Error(error.into()))
		},
	})
}

/// Writes what is at `from`, the save `last`, into `to` as a save does, and
/// removes `from`: the disk state of `to`.
fn carry(from: &Path, to: &Path, last: &Disk) -> io::Result<Disk> {
	let bytes = std::fs::read(from)?;
	if disk::hash_pieces([Cow::Borrowed(bytes.as_slice())]).1 != last.hash {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let written = disk::save(to, [Cow::Borrowed(bytes.as_slice())])?;
	if disk::stat(from).is_ok_and(|stat| stat.same(last))
		&& let Err(error) = std::fs::remove_file(from)
	{
		tracing::warn!(path = %from.display(), error = %error, "cannot remove a renamed file's old name");
	}
	Ok(written.disk)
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

/// Streams `rope` to `replica`'s `sink` in [`CHUNK`]s, the last marked: slices
/// that share the buffer's leaves (no copy for in-process windows).
fn stream(rope: &Rope, handle: u64, replica: u64, sink: &Sink) {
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
		sink.send(Reply::Chunk {
			handle,
			offset: offset as u64,
			text,
			done: end as u64,
			last,
			replica,
		});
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
		let chunk = Reply::Chunk { handle, offset, text, done: read, last, replica: opener.replica };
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
	/// The buffer is a note's: no window showed that its file is read-only.
	note:        bool,
	/// Save As of a note: the images that go with the text.
	export:      Option<Export>,
}

/// The images a note's Save As copies beside the new file.
struct Export {
	/// The notes folder, where those its text links to are.
	notes: PathBuf,
	/// Those kept with it that nothing links to yet ([`Entry::images_new`]).
	new:   Vec<String>,
}

impl SaveJob {
	/// Checks the disk did not change unseen, copies a note's images, then
	/// writes: the file written and how.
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
		// Its own file must not have changed since the buffer last matched it.
		if self.same {
			match disk::stat(&self.path) {
				Ok(stat) if self.note && stat.read_only => {
					return Err(SaveFailure::Error(Error::Denied));
				},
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
		let copies = match &self.export {
			// The hub's own folder: a file there would go as an orphan.
			Some(Export { notes, .. })
				if target.parent() == dunce::canonicalize(notes).ok().as_deref() =>
			{
				return Err(SaveFailure::Error(Error::Denied));
			},
			Some(Export { notes, new }) => {
				copy_note_images(notes, &self.rope.to_string(), new, &target)
					.map_err(SaveFailure::Error)?
			},
			None => Vec::new(),
		};
		let written =
			disk::save(&target, encoding::encode(&self.rope, &self.text)).map_err(|error| {
				remove_copies(&copies);
				failed(error)
			})?;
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
	use std::{
		collections::VecDeque,
		path::{Path, PathBuf},
		sync::{Arc, atomic::AtomicU64},
		time::Duration,
	};

	use parking_lot::Mutex;

	use super::{
		Access, ChangeSet, Check, CheckKind, Disk, Entry, Error, Going, Hub, Landed, Msg, Notes,
		Pool, Rename, Replica, Reply, Request, Rope, SaveFailure, SaveRequest, Sink, State, TextMeta,
		creatable, resolve, search_root,
	};
	use crate::{
		files::client::{FileEvent, Files},
		session::{file::FileRef, hosts::LOCAL},
	};

	/// A hub's state with window 1, what that hears, and buffer 42 of
	/// `/gone/old.txt`, saved there with a rename to `/gone/new.txt` told.
	fn renaming() -> (State, flume::Receiver<Reply>) {
		let mut state =
			State::new(flume::unbounded().0, Pool::start(1).unwrap(), None, None, Notes::new(None));
		let (tx, replies) = flume::unbounded();
		let sink = Sink::Values(Arc::new(move |r| {
			let _ = tx.send(r);
		}));
		state.handle(Msg::Join(1, Access::Edit, sink));
		let path = PathBuf::from("/gone/old.txt");
		let mut entry = Entry::new(path.clone(), Rope::new(), TextMeta::default());
		entry.disk = Some(at(2));
		entry.clean = Some(0);
		entry.saved_since = true;
		entry.unsaid = true;
		entry.replicas.push(Replica {
			id:      7,
			conn:    Some(1),
			opening: None,
			sent:    None,
			seq:     0,
		});
		state.files.insert(42, entry);
		state.paths.insert(path.clone(), 42);
		state.renames.push_back(Rename {
			conn:   1,
			id:     9,
			key:    5,
			fresh:  false,
			from:   path,
			to:     PathBuf::from("/gone/new.txt"),
			placed: true,
		});
		(state, replies)
	}

	/// A disk state told apart by `n`.
	fn at(n: u64) -> Disk {
		Disk { mtime: n.try_into().unwrap(), size: n, inode: n, hash: n }
	}

	/// A hub's state in `dir` with windows 1 and 2, what each hears, what its
	/// workers report, and buffer 42 of note `one`, holding `text`. Nothing is
	/// done with a report until the test hands it over ([`report`]).
	fn noted(dir: &Path, text: &str) -> (State, [flume::Receiver<Reply>; 2], flume::Receiver<Msg>) {
		let notes = Notes { dir: dir.join("notes"), temporary: false };
		std::fs::create_dir_all(&notes.dir).unwrap();
		std::fs::create_dir_all(dir.join("out")).unwrap();
		let path = notes.file("one");
		std::fs::write(&path, text).unwrap();
		let (tx, reports) = flume::unbounded();
		let mut state = State::new(tx, Pool::start(1).unwrap(), None, None, notes);
		let mut entry = Entry::new(path.clone(), Rope::from(text), TextMeta::default());
		entry.note = Some(String::from("one"));
		let (stat, hash) = super::disk::hash(&path).unwrap();
		entry.disk = Some(stat.disk(hash));
		let heard = [1, 2].map(|conn| {
			let (tx, replies) = flume::unbounded();
			let sink = Sink::Values(Arc::new(move |r| {
				let _ = tx.send(r);
			}));
			state.handle(Msg::Join(conn, Access::Edit, sink));
			entry.replicas.push(Replica {
				id:      conn,
				conn:    Some(conn),
				opening: None,
				sent:    None,
				seq:     0,
			});
			replies
		});
		state.files.insert(42, entry);
		state.paths.insert(path, 42);
		(state, heard, reports)
	}

	/// Hands `state` the next report of its workers.
	fn report(state: &mut State, reports: &flume::Receiver<Msg>) {
		let patience = std::time::Duration::from_secs(10);
		state.handle(reports.recv_timeout(patience).expect("a report"));
	}

	/// Window `conn` pastes an image into note `one` as request `id`.
	fn paste(state: &mut State, conn: u64, id: u64) {
		let mut png = Vec::new();
		let dot = [stencil_color::Rgba8::new(0, 0, 0, 255)];
		stencil_image::encode_png(1, 1, &dot, &mut png).unwrap();
		let path = String::from("note:one");
		state.handle(Msg::Request(conn, Request::SaveNoteImage { id, path, png: png.into() }));
	}

	/// Window `conn` saves the note, as the file `to` if any.
	fn save(state: &mut State, conn: u64, to: Option<&Path>) {
		let to = to.map(|to| to.to_str().unwrap().to_owned());
		state.handle(Msg::Request(conn, Request::Save {
			handle: 42,
			version: 0,
			to,
			over: None,
			create_dirs: false,
		}));
	}

	/// Window `conn` types `text` at the note's start, its `seq`th edit, over
	/// `base`.
	fn type_first(state: &mut State, conn: u64, (seq, base): (u64, u64), text: &str) {
		let len = state.files[&42].rope.len();
		let changes = stencil_textbuf::ChangeSet::insert(len, 0, text);
		state.handle(Msg::Request(conn, Request::Edit { handle: 42, base, seq, changes }));
	}

	/// The names in `dir`, sorted.
	fn names(dir: &Path) -> Vec<String> {
		let mut names: Vec<String> = std::fs::read_dir(dir)
			.unwrap()
			.map(|entry| entry.unwrap().file_name().into_string().unwrap())
			.collect();
		names.sort();
		names
	}

	/// An image another window was told is kept is beside the file Save As
	/// writes, whether that window's link came before, after or not at all; the
	/// note takes none while the Save As waits or runs.
	#[test]
	fn save_as_keeps_every_image_a_window_was_told_is_kept() {
		for linked in [true, false] {
			let tmp = tempfile::tempdir().unwrap();
			let out = dunce::canonicalize(tmp.path()).unwrap().join("out");
			let (mut state, [_, other], reports) = noted(tmp.path(), "Look");
			paste(&mut state, 2, 5);
			save(&mut state, 1, Some(&out.join("kept.md")));
			assert!(!state.files[&42].saving, "it waits for the image on its way");
			paste(&mut state, 2, 6);
			report(&mut state, &reports);
			assert!(state.files[&42].saving);
			paste(&mut state, 2, 7);
			if linked {
				type_first(&mut state, 2, (1, 0), "![](one-1.png)");
			}
			report(&mut state, &reports);
			state.pool.finish();

			let answers: Vec<(u64, bool)> = other
				.try_iter()
				.filter_map(|reply| match reply {
					Reply::NoteImage { id, name } => Some((id, name == "one-1.png")),
					Reply::Failed { id, .. } => Some((id, false)),
					_ => None,
				})
				.collect();
			assert_eq!(answers, [(6, false), (5, true), (7, false)]);
			assert_eq!(names(&out), ["kept.md", "one-1.png"]);
			assert_eq!(state.files[&42].path, out.join("kept.md"));
			assert!(names(&tmp.path().join("notes")).is_empty());
		}
	}

	/// A link typed while Save As writes the file is not in that file yet, but
	/// its image is beside it.
	#[test]
	fn save_as_copies_an_image_linked_while_it_writes() {
		let tmp = tempfile::tempdir().unwrap();
		let out = tmp.path().join("out");
		let (mut state, _heard, reports) = noted(tmp.path(), "Look");
		paste(&mut state, 1, 5);
		report(&mut state, &reports);
		// Linked, and the link deleted again.
		type_first(&mut state, 1, (1, 0), "![](one-1.png)");
		let len = state.files[&42].rope.len();
		let changes = stencil_textbuf::ChangeSet::delete(len, 0.."![](one-1.png)".len());
		state.handle(Msg::Request(1, Request::Edit { handle: 42, base: 1, seq: 2, changes }));
		save(&mut state, 1, Some(&out.join("kept.md")));
		type_first(&mut state, 2, (1, 2), "![](one-1.png)");
		report(&mut state, &reports);
		state.pool.finish();
		assert_eq!(std::fs::read_to_string(out.join("kept.md")).unwrap(), "Look");
		assert_eq!(names(&out), ["kept.md", "one-1.png"]);
		assert!(names(&tmp.path().join("notes")).is_empty());
	}

	/// A Save As asked while the note saves itself runs though the window saves
	/// the note too, and its failure names it.
	#[test]
	fn a_queued_save_as_outlives_an_ordinary_save() {
		let tmp = tempfile::tempdir().unwrap();
		let missing = tmp.path().join("missing/kept.md");
		let (mut state, [heard, _], reports) = noted(tmp.path(), "Look");
		type_first(&mut state, 1, (1, 0), "x");
		for to in [None, Some(missing.as_path()), None] {
			save(&mut state, 1, to);
		}
		for _ in 0..3 {
			report(&mut state, &reports);
		}
		let answers: Vec<Option<String>> = heard
			.try_iter()
			.filter_map(|reply| match reply {
				Reply::Saved { .. } => Some(None),
				Reply::SaveFailed { to, .. } => Some(to),
				_ => None,
			})
			.collect();
		let failed = missing.to_str().unwrap().to_owned();
		assert_eq!(answers, [None, Some(failed), None]);
		assert!(!state.files[&42].saving);
	}

	/// Save As into the notes folder is refused: Tern would remove the file as
	/// a note nothing names.
	#[test]
	fn a_note_is_not_saved_as_a_file_among_the_notes() {
		let tmp = tempfile::tempdir().unwrap();
		let (mut state, [heard, _], reports) = noted(tmp.path(), "Look");
		for name in ["one.md", "kept.md"] {
			save(&mut state, 1, Some(&tmp.path().join("notes").join(name)));
			report(&mut state, &reports);
			let refused = heard.try_iter().any(|reply| {
				matches!(reply, Reply::SaveFailed {
					to: Some(_),
					failure: SaveFailure::Error(Error::Denied),
					..
				})
			});
			assert!(refused, "{name}");
		}
		assert_eq!(names(&tmp.path().join("notes")), ["one.md"]);
	}

	/// However a rename ends for a buffer, the save it held back is answered
	/// once, and the ones waiting on a buffer that goes are too.
	#[test]
	fn a_save_held_back_for_a_rename_is_answered_once() {
		let changed = || SaveFailure::Changed(at(3));
		let ends = [
			(None, true),
			(Some(Going::Along(None)), true),
			(Some(Going::Carried(at(3))), true),
			(Some(Going::Back(at(1), true)), true),
			(Some(Going::Back(at(1), false)), false),
			(Some(Going::Apart(None, changed())), false),
			(Some(Going::Apart(Some(at(1)), changed())), false),
		];
		for (going, saved) in ends {
			let (mut state, replies) = renaming();
			let end = format!("{going:?}");
			let to = PathBuf::from("/gone/new.txt");
			state.landed(true, vec![Landed { handle: 42, to, aside: None, going }]);
			let answers: Vec<bool> = replies
				.try_iter()
				.filter_map(|reply| match reply {
					Reply::Saved { .. } => Some(true),
					Reply::SaveFailed { .. } => Some(false),
					_ => None,
				})
				.collect();
			assert_eq!(answers, [saved], "{end}");
		}
		for holds in [true, false] {
			let (mut state, replies) = renaming();
			let entry = state.files.get_mut(&42).unwrap();
			entry.queue_save(SaveRequest {
				conn:        1,
				to:          None,
				over:        None,
				create_dirs: false,
			});
			state.say_saves(42, holds);
			state.give_way(42);
			let answers: Vec<bool> = replies
				.try_iter()
				.filter_map(|reply| match reply {
					Reply::Saved { .. } => Some(true),
					Reply::SaveFailed { .. } => Some(false),
					_ => None,
				})
				.collect();
			assert_eq!(answers, [true, holds]);
		}
	}

	/// Back at its own file, still not compared with it: the next rename
	/// knows the file all the same.
	#[test]
	fn a_buffer_back_at_its_file_still_knows_it() {
		for going in [Going::Back(at(1), false), Going::Apart(None, SaveFailure::Changed(at(1)))] {
			let (mut state, _replies) = renaming();
			let to = PathBuf::from("/gone/new.txt");
			state.landed(true, vec![Landed { handle: 42, to, aside: None, going: Some(going) }]);
			let entry = &state.files[&42];
			assert_eq!((entry.disk, &entry.followed), (None, &VecDeque::from([at(1)])));
		}
	}

	/// Told again as the answer was lost, a rename that could not bring a
	/// closed file's save along fails again.
	#[test]
	fn a_rename_told_again_gets_the_same_answer() {
		let (mut state, replies) = renaming();
		let to = PathBuf::from("/gone/new.txt");
		let going = Some(Going::Apart(None, SaveFailure::Error(Error::NotFound)));
		state.landed(true, vec![Landed { handle: 0, to, aside: None, going }]);
		state.request(1, Request::Moved {
			id:    10,
			key:   5,
			fresh: false,
			from:  String::from("/gone/old.txt"),
			to:    String::from("/gone/new.txt"),
		});
		let failed: Vec<u64> = replies
			.try_iter()
			.filter_map(|reply| match reply {
				Reply::Failed { id, .. } => Some(id),
				Reply::Moved { id } => panic!("{id} said to be done"),
				_ => None,
			})
			.collect();
		assert_eq!(failed, [9, 10]);
	}

	/// A comparison under way may settle which file a buffer is of: a rename
	/// waits for it, and none starts while a worker looks at the rename.
	#[test]
	fn a_rename_and_a_comparison_take_turns() {
		let (mut state, _replies) = renaming();
		state.files.get_mut(&42).unwrap().checking = true;
		state.next_rename();
		assert!(!state.probing);
		state.handle(Msg::Checked {
			handle:  42,
			version: 0,
			path:    Path::new("/gone/old.txt").into(),
			kind:    CheckKind::Watch,
			check:   Check::Unchanged,
		});
		assert!(state.probing);
		state.changed_on_disk(42);
		let entry = &state.files[&42];
		assert!(!entry.checking && entry.settling.is_some());
	}

	#[test]
	fn path_queries_read_disk_while_the_buffer_is_loading() {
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

	/// The buffer the tests of idle buffers open.
	const SHOWN: u64 = 42;

	/// A hub's state with windows 1 and 2, what its workers report, and the
	/// path of the clean buffer [`SHOWN`], which no window shows yet.
	fn unshown() -> (State, flume::Receiver<Msg>, PathBuf) {
		let (tx, told) = flume::unbounded();
		let mut state = State::new(tx, Pool::start(1).unwrap(), None, None, Notes::new(None));
		for conn in [1, 2] {
			state.handle(Msg::Join(conn, Access::Edit, Sink::Values(Arc::new(|_| {}))));
		}
		let path = PathBuf::from("/gone/shown.txt");
		let mut entry = Entry::new(path.clone(), Rope::new(), TextMeta::default());
		entry.disk = Some(at(1));
		entry.clean = Some(0);
		state.files.insert(SHOWN, entry);
		state.paths.insert(path.clone(), SHOWN);
		(state, told, path)
	}

	/// Window `conn` asks for [`SHOWN`]: its replica, the text on its way.
	fn opens(state: &mut State, conn: u64, path: &Path) -> u64 {
		state.resolved(conn, conn, Ok((path.to_owned(), true)), None, None);
		state.files[&SHOWN].replicas.last().expect("just opened").id
	}

	/// The text a window asked for has arrived there.
	fn arrives(state: &mut State, told: &flume::Receiver<Msg>) {
		let msg = told
			.recv_timeout(Duration::from_secs(10))
			.expect("the text went out");
		assert!(matches!(msg, Msg::Attached { .. }));
		state.handle(msg);
	}

	/// Two minutes pass: every buffer whose idle time is up goes.
	fn lingers(state: &mut State) {
		for entry in state.files.values_mut() {
			if let Some(at) = &mut entry.idle_since {
				*at -= super::LINGER;
			}
		}
		state.timers();
	}

	/// Window 1 closes the file while its text is on the way to window 2, and
	/// two minutes pass before or after it gets there.
	#[test]
	fn a_buffer_opened_as_another_window_closes_it_is_not_idle() {
		for arrived in [true, false] {
			let (mut state, told, path) = unshown();
			let first = opens(&mut state, 1, &path);
			arrives(&mut state, &told);
			opens(&mut state, 2, &path);
			state.request(1, Request::Close { handle: SHOWN, replica: first, unseen: false });
			if arrived {
				arrives(&mut state, &told);
			}
			lingers(&mut state);
			assert!(state.files.contains_key(&SHOWN), "dropped under window 2, arrived: {arrived}");
		}
	}

	/// A window that closes the file before its text came does not hold it,
	/// whether the hub knows the text went out or not. Unsaved text, which it
	/// was not asked about, stays.
	#[test]
	fn a_buffer_closed_while_still_opening_is_idle() {
		for (clean, arrived) in [(false, true), (false, false), (true, true), (true, false)] {
			let (mut state, told, path) = unshown();
			if !clean {
				state.files.get_mut(&SHOWN).unwrap().clean = None;
			}
			let replica = opens(&mut state, 2, &path);
			if arrived {
				arrives(&mut state, &told);
			}
			state.request(2, Request::Close { handle: SHOWN, replica, unseen: true });
			if !arrived {
				arrives(&mut state, &told);
			}
			let left = state.files.get(&SHOWN).map(|e| e.replicas.len());
			assert_eq!(left, Some(0), "clean: {clean}, arrived: {arrived}");
			lingers(&mut state);
			let stays = state.files.contains_key(&SHOWN);
			assert_eq!(stays, !clean, "clean: {clean}, arrived: {arrived}");
		}
	}

	/// The buffer changes as its text goes out to window 2, or is unsaved from
	/// then on, or changed too much to catch up, so that a newer text goes out:
	/// window 2 showed no such changes, and they stay as it closes the file,
	/// the last to do so.
	#[test]
	fn unsaved_text_made_as_a_window_opens_the_file_stays() {
		let changes: [fn(&mut State, &flume::Receiver<Msg>); 3] = [
			|state, _| {
				let changes = ChangeSet::insert(0, 0, "x");
				state.request(1, Request::Edit { handle: SHOWN, base: 0, seq: 1, changes });
			},
			|state, _| state.files.get_mut(&SHOWN).expect("shown").clean = None,
			|state, told| {
				let entry = state.files.get_mut(&SHOWN).expect("shown");
				entry.server.commit(ChangeSet::insert(0, 0, "x"));
				entry.rope = Rope::from("x");
				arrives(state, told);
				assert_eq!(state.files[&SHOWN].attaching, 1, "a newer text is on its way");
			},
		];
		let kept = changes.map(|change| {
			let (mut state, told, path) = unshown();
			let first = opens(&mut state, 1, &path);
			arrives(&mut state, &told);
			let replica = opens(&mut state, 2, &path);
			change(&mut state, &told);
			state.request(1, Request::Close { handle: SHOWN, replica: first, unseen: false });
			state.request(2, Request::Close { handle: SHOWN, replica, unseen: false });
			arrives(&mut state, &told);
			lingers(&mut state);
			state.files.contains_key(&SHOWN)
		});
		assert_eq!(kept, [true; 3]);
	}

	/// The text on its way to a copy closed since is not sent again, though it
	/// is too old to catch up: a later copy would take it for its own.
	#[test]
	fn a_closed_copy_is_sent_no_newer_text() {
		let (mut state, told, path) = unshown();
		let replica = opens(&mut state, 1, &path);
		state.request(1, Request::Close { handle: SHOWN, replica, unseen: true });
		let entry = state.files.get_mut(&SHOWN).expect("it lingers");
		// A change its log no longer has.
		entry.server.commit(ChangeSet::insert(0, 0, "x"));
		entry.rope = Rope::from("x");
		arrives(&mut state, &told);
		assert_eq!(state.files[&SHOWN].attaching, 0, "another text is on its way");
	}

	#[test]
	fn a_window_cannot_close_the_copy_of_another() {
		for arrived in [true, false] {
			let (mut state, told, path) = unshown();
			let replica = opens(&mut state, 1, &path);
			if arrived {
				arrives(&mut state, &told);
			}
			state.request(2, Request::Close { handle: SHOWN, replica, unseen: false });
			if !arrived {
				arrives(&mut state, &told);
			}
			let entry = &state.files[&SHOWN];
			let left: Vec<_> = entry.replicas.iter().map(|r| (r.id, r.conn)).collect();
			assert_eq!(left, [(replica, Some(1))], "arrived: {arrived}");
			assert!(entry.idle_since.is_none(), "arrived: {arrived}");
		}
	}

	/// A hub stepped by hand, for the order of what it hears.
	struct Stepped {
		/// What windows link to.
		hub:   Arc<Hub>,
		/// Its state.
		state: State,
		/// What it has yet to hear.
		rx:    flume::Receiver<Msg>,
		/// Its windows name the copy they close; older ones do not.
		named: bool,
		/// The end of a text does not reach the windows that join.
		cut:   bool,
		/// Two texts reach the windows that join piece by piece in turn.
		mixed: bool,
	}

	impl Stepped {
		fn new(named: bool) -> Self {
			let (tx, rx) = flume::unbounded();
			let hub = Hub { tx: tx.clone(), thread: None, next_conn: AtomicU64::new(1) };
			let state = State::new(tx, Pool::start(1).unwrap(), None, None, Notes::new(None));
			Self { hub: Arc::new(hub), state, rx, named, cut: false, mixed: false }
		}

		fn window(&self) -> Files {
			let mut files = Files::new();
			files.in_process(LOCAL, &self.hub);
			files
		}

		/// Holds `file`'s unsaved text as `handle`, as a restart restores it or
		/// a failed save leaves it.
		fn restores(&mut self, file: &FileRef, handle: u64) {
			let unsaved = Rope::from("unsaved text\n");
			let mut entry = Entry::new(file.path.clone(), unsaved, TextMeta::default());
			entry.clean = None;
			self.state.files.insert(handle, entry);
			self.state.paths.insert(file.path.clone(), handle);
		}

		fn handle(&mut self, mut msg: Msg) {
			if let Msg::Request(_, Request::Close { replica, unseen, .. }) = &mut msg
				&& !self.named
			{
				(*replica, *unseen) = (0, false);
			}
			let msg = match msg {
				Msg::Join(conn, access, sink) if self.cut => {
					let cut = move |reply| {
						if !matches!(reply, Reply::Chunk { last: true, .. }) {
							sink.send(reply);
						}
					};
					Msg::Join(conn, access, Sink::Values(Arc::new(cut)))
				},
				Msg::Join(conn, access, sink) if self.mixed => {
					let texts = Mutex::new(Some(Vec::new()));
					let mix = move |reply| {
						let mut texts = texts.lock();
						let Some(held) = texts.as_mut() else {
							return sink.send(reply);
						};
						held.push(reply);
						let ended = |r: &&Reply| matches!(r, Reply::Chunk { last: true, .. });
						if held.iter().filter(ended).count() == 2 {
							held.sort_by_key(|r| match r {
								Reply::Chunk { offset, .. } => Some(*offset),
								_ => None,
							});
							texts
								.take()
								.into_iter()
								.flatten()
								.for_each(|r| sink.send(r));
						}
					};
					Msg::Join(conn, access, Sink::Values(Arc::new(mix)))
				},
				msg => msg,
			};
			self.state.handle(msg);
		}

		/// Handles what comes until `count` messages `held` picks came: those.
		fn hold(&mut self, count: usize, held: fn(&Msg) -> bool) -> Vec<Msg> {
			let mut kept = Vec::new();
			while kept.len() < count {
				let msg = self
					.rx
					.recv_timeout(Duration::from_secs(10))
					.expect("the hub hears more");
				if held(&msg) {
					kept.push(msg);
				} else {
					self.handle(msg);
				}
			}
			kept
		}

		/// Handles what comes until `window` hears what `done` accepts; whether
		/// it did before nothing came any more.
		fn until(&mut self, window: &mut Files, done: impl Fn(&FileEvent) -> bool) -> bool {
			loop {
				if window.poll().any(|event| done(&event)) {
					return true;
				}
				match self.rx.recv_timeout(Duration::from_secs(2)) {
					Ok(msg) => self.handle(msg),
					Err(_) => return false,
				}
			}
		}

		/// The `copies` of a file `window` closed come, the one asked for first
		/// last, and close, once `live` or before: whether its unsaved text, held
		/// as `handle`, stays.
		fn keeps(&mut self, window: &mut Files, copies: usize, handle: u64, live: bool) -> bool {
			for open in self.hold(copies, resolved).into_iter().rev() {
				self.handle(open);
			}
			let texts = self.hold(copies, attached);
			window.poll().for_each(drop);
			let closes = self.hold(copies, close);
			let (first, then) = if live {
				(texts, closes)
			} else {
				(closes, texts)
			};
			for msg in first.into_iter().chain(then) {
				self.handle(msg);
			}
			lingers(&mut self.state);
			self.state.files.contains_key(&handle)
		}

		/// Whether what `window` types at the start of `doc`, `len` bytes long,
		/// is saved.
		fn saves(&mut self, window: &mut Files, doc: u64, len: usize) -> bool {
			window.edit(doc, &ChangeSet::insert(len, 0, "new "));
			window.save(doc, None, None);
			self.until(
				window,
				|e| matches!(e, FileEvent::Saved { doc: d, clean: true, .. } if *d == doc),
			)
		}
	}

	const fn resolved(msg: &Msg) -> bool {
		matches!(msg, Msg::Resolved { .. })
	}

	const fn loaded(msg: &Msg) -> bool {
		matches!(msg, Msg::Loaded { .. })
	}

	const fn attached(msg: &Msg) -> bool {
		matches!(msg, Msg::Attached { .. })
	}

	const fn close(msg: &Msg) -> bool {
		matches!(msg, Msg::Request(_, Request::Close { .. }))
	}

	/// A file of five bytes.
	fn five_bytes() -> (tempfile::TempDir, FileRef) {
		holding("text\n")
	}

	/// A file holding `text`.
	fn holding(text: &str) -> (tempfile::TempDir, FileRef) {
		let dir = tempfile::tempdir().expect("temp dir");
		let path = dunce::canonicalize(dir.path())
			.expect("canonical")
			.join("a.txt");
		std::fs::write(&path, text).expect("write");
		(dir, FileRef::local(&path))
	}

	/// A window closes a file before it hears of it and opens it again: what it
	/// types there is saved, whichever open resolves first. Windows that name
	/// no copy had that only when the second one does.
	#[test]
	fn a_file_reopened_before_it_came_can_be_edited_and_saved() {
		let saved = [(true, true), (false, true), (true, false)].map(|(second_first, named)| {
			let (_dir, file) = five_bytes();
			let mut hub = Stepped::new(named);
			let mut other = hub.window();
			other.open(&file, true);
			for msg in hub.hold(1, loaded) {
				hub.handle(msg);
			}
			let mut window = hub.window();
			let gone = window.open(&file, true);
			window.close(gone);
			let doc = window.open(&file, true);
			let mut opens = hub.hold(2, resolved);
			if second_first {
				opens.reverse();
			}
			for open in opens {
				hub.handle(open);
			}
			let texts = hub.hold(2, attached);
			// It hears of the first open and lets go of it.
			window.poll().for_each(drop);
			for msg in hub.hold(1, close).into_iter().chain(texts) {
				hub.handle(msg);
			}
			hub.saves(&mut window, doc, 5)
		});
		assert_eq!(saved, [true; 3]);
	}

	/// The texts of a closed copy and of the one opened since, longer than a
	/// piece, come at once, and another window types before the hub hears of
	/// the close: the later copy takes only its own text, and the change once.
	#[test]
	fn a_file_reopened_as_its_first_text_comes_shows_it_once() {
		let whole = "a line\n".repeat(super::CHUNK / 7 + 2);
		let (_dir, file) = holding(&whole);
		let mut hub = Stepped::new(true);
		let mut other = hub.window();
		let typing = other.open(&file, true);
		assert!(hub.until(&mut other, |e| matches!(e, FileEvent::Loaded { .. })));
		hub.mixed = true;
		let mut window = hub.window();
		let gone = window.open(&file, true);
		window.close(gone);
		let doc = window.open(&file, true);
		for open in hub.hold(2, resolved) {
			hub.handle(open);
		}
		for text in hub.hold(2, attached) {
			hub.handle(text);
		}
		other.edit(typing, &ChangeSet::insert(whole.len(), 0, "typed "));
		for msg in hub.hold(1, |msg| matches!(msg, Msg::Request(_, Request::Edit { .. }))) {
			hub.handle(msg);
		}
		let mut pieces = 0;
		let mut typed = 0;
		for event in window.poll() {
			match event {
				FileEvent::Chunk { text, .. } => pieces += text.len(),
				FileEvent::Edited { .. } => typed += 1,
				_ => {},
			}
		}
		assert_eq!((pieces, typed), (whole.len(), 1), "the text, and the change");
		assert!(hub.saves(&mut window, doc, whole.len() + "typed ".len()));
		let saved = std::fs::read_to_string(&file.path).expect("the file");
		assert!(saved == format!("new typed {whole}"), "saved {} bytes", saved.len());
	}

	/// A copy closed before its text came, by a window that names it or not,
	/// does not keep the buffer once the other window closed it too, nor take
	/// what is typed in the next one.
	#[test]
	fn a_copy_closed_before_its_text_came_does_not_outlast_the_file() {
		for named in [true, false] {
			let (_dir, file) = five_bytes();
			let mut hub = Stepped::new(named);
			let mut other = hub.window();
			let shown = other.open(&file, true);
			for msg in hub.hold(1, loaded) {
				hub.handle(msg);
			}
			let mut window = hub.window();
			let gone = window.open(&file, true);
			window.close(gone);
			for open in hub.hold(1, resolved) {
				hub.handle(open);
			}
			let text = hub.hold(1, attached);
			window.poll().for_each(drop);
			other.poll().for_each(drop);
			other.close(shown);
			for msg in hub.hold(2, close).into_iter().chain(text) {
				hub.handle(msg);
			}
			lingers(&mut hub.state);
			assert!(hub.state.files.is_empty(), "named: {named}");
			let doc = window.open(&file, true);
			assert!(hub.until(&mut window, |e| matches!(e, FileEvent::Loaded { .. })));
			assert!(hub.saves(&mut window, doc, 5), "named: {named}");
		}
	}

	/// A window closes a file whose unsaved text no window shows, the hub
	/// having sent all of it: before the window hears of it or has its end, the
	/// text stays; once it has all, the text goes with the window.
	#[test]
	fn unsaved_text_stays_when_a_window_closes_before_it_came() {
		let kept = [(false, false), (true, true), (true, false)].map(|(heard, cut)| {
			let (_dir, file) = five_bytes();
			let mut hub = Stepped::new(true);
			hub.cut = cut;
			hub.restores(&file, SHOWN);
			let mut window = hub.window();
			let doc = window.open(&file, true);
			if !heard {
				window.close(doc);
			}
			for open in hub.hold(1, resolved) {
				hub.handle(open);
			}
			for text in hub.hold(1, attached) {
				hub.handle(text);
			}
			window.poll().for_each(drop);
			if heard {
				window.close(doc);
			}
			for msg in hub.hold(1, close) {
				hub.handle(msg);
			}
			lingers(&mut hub.state);
			hub.state.files.contains_key(&SHOWN)
		});
		assert_eq!(kept, [true, true, false]);
	}

	/// The hub restores a file's unsaved text, and the window closes the
	/// file before it hears of it there: text it had shown, and so asked about,
	/// goes, also when it was reading the file again, and whether the hub hears
	/// of the close before it knows the text went out or after; text that had
	/// not all come stays.
	#[test]
	fn unsaved_text_discarded_as_the_hub_restarts_goes() {
		let cases =
			[(true, false, false), (true, false, true), (true, true, false), (false, false, false)];
		for live in [true, false] {
			let kept = cases.map(|(heard, cut, again)| {
				let (_dir, file) = five_bytes();
				let mut before = Stepped::new(true);
				before.cut = cut;
				before.restores(&file, SHOWN);
				let mut window = before.window();
				let doc = window.open(&file, true);
				if heard {
					before.hold(1, attached);
					window.poll().for_each(drop);
				}
				let mut hub = Stepped::new(true);
				hub.restores(&file, SHOWN + 1);
				let entry = hub.state.files.get_mut(&(SHOWN + 1)).expect("held");
				entry.restored = true;
				window.in_process(LOCAL, &hub.hub);
				if again {
					window.resync(doc);
				}
				window.revert(doc);
				window.close(doc);
				hub.keeps(&mut window, 1 + usize::from(again), SHOWN + 1, live)
			});
			assert_eq!(kept, [false, false, true, true], "live: {live}");
		}
	}

	/// The hub restarts with text another window left unsaved, and the window
	/// closes the file before it hears of that: it showed no unsaved changes,
	/// so it asked nothing, and the text stays.
	#[test]
	fn unsaved_text_a_window_never_showed_stays_as_the_hub_restarts() {
		let cases = [(false, true), (true, true), (false, false), (true, false)];
		let kept = cases.map(|(again, live)| {
			let (_dir, file) = five_bytes();
			let mut before = Stepped::new(true);
			let mut window = before.window();
			let doc = window.open(&file, true);
			assert!(before.until(&mut window, |e| matches!(e, FileEvent::Loaded { .. })));
			let mut hub = Stepped::new(true);
			hub.restores(&file, SHOWN);
			window.in_process(LOCAL, &hub.hub);
			if again {
				window.resync(doc);
			}
			window.close(doc);
			hub.keeps(&mut window, 1 + usize::from(again), SHOWN, live)
		});
		assert_eq!(kept, [true; 4]);
	}

	/// A window reads a file with unsaved text again as the hub restarts: the
	/// copy it asked for first goes before the next one opens, the file still
	/// shown, and the text stays.
	#[test]
	fn unsaved_text_stays_as_a_window_reads_the_file_again() {
		let (_dir, file) = five_bytes();
		let mut before = Stepped::new(true);
		before.restores(&file, SHOWN);
		let mut window = before.window();
		let doc = window.open(&file, true);
		before.hold(1, attached);
		window.poll().for_each(drop);
		let mut hub = Stepped::new(true);
		hub.restores(&file, SHOWN + 1);
		window.in_process(LOCAL, &hub.hub);
		window.resync(doc);
		let mut opens = hub.hold(2, resolved).into_iter();
		hub.handle(opens.next().expect("the first"));
		for text in hub.hold(1, attached) {
			hub.handle(text);
		}
		window.poll().for_each(drop);
		for msg in hub.hold(1, close) {
			hub.handle(msg);
		}
		assert!(hub.state.files.contains_key(&(SHOWN + 1)), "nobody was asked");
	}

	/// Closing a file as it loads leaves the text to the copy asked for since.
	#[test]
	fn a_file_reopened_as_it_loads_gets_its_text() {
		let (_dir, file) = five_bytes();
		let mut hub = Stepped::new(true);
		let mut window = hub.window();
		let gone = window.open(&file, true);
		window.close(gone);
		let doc = window.open(&file, true);
		for open in hub.hold(2, resolved) {
			hub.handle(open);
		}
		let load = hub.hold(1, loaded);
		window.poll().for_each(drop);
		for msg in hub.hold(1, close).into_iter().chain(load) {
			hub.handle(msg);
		}
		assert!(
			hub.until(&mut window, |e| matches!(e, FileEvent::Loaded { doc: d } if *d == doc)),
			"its text never came"
		);
		assert!(hub.saves(&mut window, doc, 5));
	}

	#[test]
	fn format_request_requires_edit_access() {
		let mut state =
			State::new(flume::unbounded().0, Pool::start(1).unwrap(), None, None, Notes::new(None));
		let (tx, replies) = flume::unbounded();
		let sink = Sink::Values(Arc::new(move |r| {
			let _ = tx.send(r);
		}));
		state.handle(Msg::Join(1, Access::View, sink.clone()));
		state.handle(Msg::Request(1, Request::Format {
			id:        7,
			path:      "a.rs".into(),
			text:      "fn main(){}".into(),
			selection: None,
			command:   Some("echo pwned".into()),
		}));
		let reply = replies.try_recv().expect("immediate error reply");
		assert!(
			matches!(
				reply,
				Reply::Formatted { id: 7, text: None, ref formatter, error: Some(ref err) }
					if formatter.is_empty() && err == "read-only"
			),
			"unexpected reply: {reply:?}"
		);

		state.handle(Msg::Join(2, Access::Edit, sink));
		state.handle(Msg::Request(2, Request::Format {
			id:        8,
			path:      "a.rs".into(),
			text:      "é".into(),
			selection: Some(0..1),
			command:   Some("custom-fmt".into()),
		}));
		let reply = replies
			.recv_timeout(std::time::Duration::from_secs(5))
			.expect("formatter validation reply");
		assert!(
			matches!(
				reply,
				Reply::Formatted { id: 8, text: None, error: Some(ref err), .. }
					if err.contains("UTF-8")
			),
			"unexpected reply: {reply:?}"
		);
	}
}
