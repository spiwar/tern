//! What [`super::Query`]'s directory requests do, on the machine that has the
//! pane's directory, off the UI thread.
//!
//! The pane's directory is opened once as a directory handle and every path
//! below it is walked one component at a time from that handle (Unix:
//! `openat(…, O_NOFOLLOW)`; Windows: `NtCreateFile` with the folder's handle
//! as `RootDirectory` and `FILE_OPEN_REPARSE_POINT`, in [`os`]): a symbolic
//! link (on Windows any reparse point: a junction, mount point or link)
//! anywhere below the directory, or a component swapped for one while the
//! request runs, fails the request instead of leading elsewhere. Windows
//! also refuses names Win32 reads differently from the name given (`..`, a
//! drive or alternate-stream colon, wildcards, a trailing dot or space, DOS
//! device names like `CON` or `NUL.txt`). Files are read through the handle
//! that was checked, and a write goes to an exclusive, private temporary
//! file created next to the target and renamed over it, all relative to the
//! walked directory handle. SQLite never opens the pane's file by name: the
//! checked handle is read (bounded, unchanged from start to end, no `-wal`
//! or `-journal` beside it, not in WAL mode; on Windows under SQLite's own
//! shared reader lock too) into a private snapshot in a fresh owner-only
//! temporary folder, which SQLite opens read only. Other hosts refuse file
//! and SQLite requests. Git requests hand git
//! repository-relative literal pathspecs and
//! rely on git's own containment (it refuses paths outside the worktree and
//! beyond a symbolic link); they are not bound to a handle.

use std::path::{Component, Path};

use serde_json::{Value as Json, json};

use super::Query;

/// Most entries a listing returns.
const ENTRIES_MAX: usize = 1000;
/// Most changed paths a status returns.
const STATUS_MAX: usize = 500;
/// Longest text cell a `db` page returns.
const CELL_MAX: usize = 4096;
/// Largest SQLite file a snapshot reads.
const DB_MAX: usize = 64 << 20;

/// Runs a directory request in `dir` (the pane's directory).
///
/// # Errors
/// What the request ran into, as the caller reads it.
pub fn run(query: &Query, dir: &Path) -> Result<Json, String> {
	match query {
		Query::GitStatus => git_status(dir),
		Query::GitStage(paths) | Query::GitUnstage(paths) => {
			git_change(dir, paths, matches!(query, Query::GitStage(_)))
		},
		Query::FilesList(rel) => bound::list(dir, rel),
		Query::FilesRead { path, max } => bound::read(dir, path, *max),
		Query::FilesWrite { path, text } => bound::write(dir, path, text),
		Query::DbTables(path) => bound::db(dir, path, db_tables),
		Query::DbRows { path, table, from, rows } => {
			bound::db(dir, path, |db| db_rows(db, table, *from, *rows))
		},
		_ => Err("not a directory request".into()),
	}
}

/// The text of host-selected file `path` (a board block's), at most `max`
/// bytes: its folder opened by name (the host chose it), the file itself
/// opened from that folder's handle without following a link, and read
/// through that handle.
///
/// # Errors
/// A link or a non-file in its place, an unreadable or oversized file.
pub fn read_selected(path: &Path, max: usize) -> Result<String, String> {
	let name = path.file_name().ok_or("no file name")?;
	let folder = path.parent().ok_or("no folder")?;
	let bytes = bound::bytes(folder, name, max)?;
	String::from_utf8(bytes).map_err(|_| format!("{} is not text", path.display()))
}

fn git_status(dir: &Path) -> Result<Json, String> {
	let Some(repo) = stencil_vcs::git::GitRepo::discover(dir).map_err(|e| e.to_string())? else {
		return Ok(json!({ "repo": false }));
	};
	let status = repo.status().map_err(|e| e.to_string())?;
	let s = &status.summary;
	let entries: Vec<Json> = status
		.entries
		.iter()
		.take(STATUS_MAX)
		.map(|e| {
			json!({
				"path": String::from_utf8_lossy(&e.path),
				"status": format!("{:?}", e.status).to_lowercase(),
				"dir": e.dir,
			})
		})
		.collect();
	Ok(json!({
		"repo": true,
		"branch": s.branch, "upstream": s.upstream, "ahead": s.ahead, "behind": s.behind,
		"staged": s.staged, "modified": s.modified, "untracked": s.untracked,
		"entries": entries, "more": status.entries.len().saturating_sub(STATUS_MAX),
	}))
}

/// Whether `path` is a literal, repository-relative pathspec: no pathspec
/// magic (`:(top)`, `:/`) and no glob, so it names exactly one path.
fn literal(path: &str) -> bool {
	!path.starts_with(':')
		&& !path.contains(['*', '?', '[', ']', '\\'])
		&& Path::new(path)
			.components()
			.all(|c| matches!(c, Component::Normal(_)))
}

/// Stages or unstages repository-relative `paths` through the git block's
/// own operations.
#[cfg(desktop)]
fn git_change(dir: &Path, paths: &[String], stage: bool) -> Result<Json, String> {
	if let Some(bad) = paths.iter().find(|p| !literal(p)) {
		return Err(format!("{bad} is not a plain repository path"));
	}
	let repo = stencil_vcs::git::GitRepo::discover(dir)
		.map_err(|e| e.to_string())?
		.ok_or("not in a repository")?;
	let repo = stencil_git::Repo {
		root:   repo.root().to_path_buf(),
		config: stencil_git::GitConfig::default(),
	};
	let op = if stage {
		stencil_git::ops::Op::Stage(paths.to_vec())
	} else {
		stencil_git::ops::Op::Unstage(paths.to_vec())
	};
	stencil_git::ops::execute(&repo, &op).map_err(|e| e.to_string())?;
	Ok(json!(true))
}

#[cfg(not(desktop))]
fn git_change(_: &Path, paths: &[String], _: bool) -> Result<Json, String> {
	let _ = paths.iter().all(|p| literal(p));
	Err("git changes run on desktop hosts".into())
}

fn db_tables(db: &rusqlite::Connection) -> Result<Json, String> {
	let tables: Vec<Json> = names(db)?
		.into_iter()
		.map(|(name, kind)| json!({ "name": name, "kind": kind }))
		.collect();
	Ok(json!({ "tables": tables }))
}

/// The tables and views, by name and kind.
fn names(db: &rusqlite::Connection) -> Result<Vec<(String, String)>, String> {
	let mut stmt = db
		.prepare(
			"SELECT name, type FROM sqlite_schema WHERE type IN ('table', 'view') AND name NOT LIKE \
			 'sqlite_%' ORDER BY name LIMIT 1000",
		)
		.map_err(|e| e.to_string())?;
	stmt
		.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
		.map_err(|e| e.to_string())?
		.collect::<Result<_, _>>()
		.map_err(|e| e.to_string())
}

/// A page of `table`, which must be one of the file's own tables or views:
/// the statement is Tern's, never the caller's.
fn db_rows(
	db: &rusqlite::Connection,
	table: &str,
	from: usize,
	rows: usize,
) -> Result<Json, String> {
	use rusqlite::types::ValueRef;
	if !names(db)?.iter().any(|(name, _)| name == table) {
		return Err(format!("no table {table:?}"));
	}
	let sql = format!("SELECT * FROM \"{}\" LIMIT ?1 OFFSET ?2", table.replace('"', "\"\""));
	let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
	if !stmt.readonly() {
		return Err("not a read".into());
	}
	let columns: Vec<String> = stmt.column_names().into_iter().map(str::to_owned).collect();
	let width = columns.len();
	let limit = i64::try_from(rows).unwrap_or(i64::MAX);
	let offset = i64::try_from(from).unwrap_or(i64::MAX);
	let mut out = Vec::new();
	let mut query = stmt.query([limit, offset]).map_err(|e| e.to_string())?;
	while let Some(row) = query.next().map_err(|e| e.to_string())? {
		let mut cells = Vec::with_capacity(width);
		for i in 0..width {
			cells.push(match row.get_ref(i).map_err(|e| e.to_string())? {
				ValueRef::Null => Json::Null,
				ValueRef::Integer(n) => json!(n),
				ValueRef::Real(x) => json!(x),
				ValueRef::Text(t) => json!(prefix(&String::from_utf8_lossy(t), CELL_MAX)),
				ValueRef::Blob(b) => json!({ "bytes": b.len() }),
			});
		}
		out.push(Json::Array(cells));
	}
	Ok(json!({ "columns": columns, "rows": out, "from": from }))
}

/// The first `max` bytes of `text`, on a character boundary.
fn prefix(text: &str, max: usize) -> &str {
	&text[..text.floor_char_boundary(max)]
}

/// Text from `bytes` read with a `max` cap (`truncated` when more was
/// there): a cut through a character is not binary.
fn text(mut bytes: Vec<u8>, max: usize, rel: &str) -> Result<Json, String> {
	let truncated = bytes.len() > max;
	bytes.truncate(max);
	let text = match String::from_utf8(bytes) {
		Ok(text) => text,
		Err(e) if truncated && e.utf8_error().error_len().is_none() => {
			let valid = e.utf8_error().valid_up_to();
			let mut bytes = e.into_bytes();
			bytes.truncate(valid);
			String::from_utf8(bytes).unwrap_or_default()
		},
		Err(_) => return Err(format!("{rel} is not text")),
	};
	Ok(json!({ "text": text, "truncated": truncated }))
}

/// File and SQLite access over the host's handle-relative backend ([`os`]):
/// the walk, the bounds, the snapshot checks and what is returned are the
/// same on every host.
#[cfg(any(unix, windows))]
mod bound {
	use std::{
		ffi::OsStr,
		fs::File,
		io::{self, Read as _, Write as _},
		path::{Component, Path, PathBuf},
	};

	use serde_json::{Value as Json, json};

	use super::os::{self, Dir};

	/// A fresh name for an exclusively created replacement or snapshot.
	pub(super) fn temp_name() -> io::Result<String> {
		let nonce = crate::random().ok_or_else(|| io::Error::other("no system randomness"))?;
		Ok(format!(".tern-cap-{nonce:032x}.tmp"))
	}

	impl Dir {
		/// Descend only through ordinary children of the open directory.
		pub(super) fn walk(mut self, rel: &Path) -> io::Result<Self> {
			for part in rel.components() {
				match part {
					Component::CurDir => {},
					Component::Normal(name) => self = self.child(name)?,
					_ => return Err(io::ErrorKind::PermissionDenied.into()),
				}
			}
			Ok(self)
		}
	}

	/// `rel`'s folder walked from the pane's directory `root`, and its last
	/// component.
	fn split<'a>(root: &Path, rel: &'a str) -> Result<(Dir, &'a OsStr), String> {
		let rel_path = Path::new(rel);
		let name = rel_path
			.file_name()
			.ok_or_else(|| format!("{rel} names no file"))?;
		let folder = rel_path.parent().unwrap_or(Path::new(""));
		let dir = Dir::root(root)
			.and_then(|d| d.walk(folder))
			.map_err(|e| format!("{rel}: {e}"))?;
		Ok((dir, name))
	}

	/// At most `max + 1` bytes of `file`: one more than `max` says it is
	/// larger.
	fn take(file: &File, max: usize) -> Result<Vec<u8>, String> {
		let mut bytes = Vec::new();
		file
			.take(max as u64 + 1)
			.read_to_end(&mut bytes)
			.map_err(|e| e.to_string())?;
		Ok(bytes)
	}

	pub(super) fn list(root: &Path, rel: &str) -> Result<Json, String> {
		let dir = Dir::root(root)
			.and_then(|d| d.walk(Path::new(rel)))
			.map_err(|e| format!("{rel}: {e}"))?;
		let (mut entries, more) = dir.entries(super::ENTRIES_MAX).map_err(|e| e.to_string())?;
		entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
		Ok(json!({
			"entries": entries
				.into_iter()
				.map(|(name, dir, size)| json!({ "name": name, "dir": dir, "size": size }))
				.collect::<Vec<_>>(),
			"more": more,
		}))
	}

	/// All of regular file `name` in `folder`, if at most `max` bytes.
	pub(super) fn bytes(folder: &Path, name: &OsStr, max: usize) -> Result<Vec<u8>, String> {
		let file = Dir::root(folder)
			.and_then(|d| d.file(name))
			.map_err(|e| format!("{}: {e}", name.to_string_lossy()))?;
		let bytes = take(&file, max)?;
		if bytes.len() > max {
			return Err(format!("{} is larger than {max} bytes", name.to_string_lossy()));
		}
		Ok(bytes)
	}

	pub(super) fn read(root: &Path, rel: &str, max: usize) -> Result<Json, String> {
		let (dir, name) = split(root, rel)?;
		let file = dir.file(name).map_err(|e| format!("{rel}: {e}"))?;
		super::text(take(&file, max)?, max, rel)
	}

	pub(super) fn write(root: &Path, rel: &str, text: &str) -> Result<Json, String> {
		let (dir, name) = split(root, rel)?;
		dir.replace(name, text.as_bytes())
			.map_err(|e| format!("{rel}: {e}"))?;
		Ok(json!(true))
	}

	/// A coherent copy of SQLite file `rel`, read through the handle that
	/// was walked and checked: refused while a `-wal` or `-journal` file
	/// sits beside it, in WAL mode, larger than [`super::DB_MAX`], or when
	/// it changed while read.
	pub(super) fn snapshot(root: &Path, rel: &str) -> Result<Vec<u8>, String> {
		let (dir, name) = split(root, rel)?;
		let file = dir.file(name).map_err(|e| format!("{rel}: {e}"))?;
		// Windows: SQLite's own reader lock keeps a writer from changing the
		// file while it is copied (its write times may only settle when the
		// writer closes it). Unix takes none: POSIX record locks belong to
		// the process, and closing this descriptor would drop SQLite's locks
		// on the same file held elsewhere in Tern; the stamps catch a writer.
		#[cfg(windows)]
		let _reader = os::reader(&file)
			.map_err(|_| format!("{rel} is being written (locked): no consistent snapshot"))?;
		for suffix in ["-wal", "-journal"] {
			let mut side = name.to_os_string();
			side.push(suffix);
			if dir.has(&side) {
				return Err(format!(
					"{rel} is being written ({suffix} beside it): no consistent snapshot"
				));
			}
		}
		let before = os::stamp(&file).map_err(|e| e.to_string())?;
		if before.len > super::DB_MAX as u64 {
			return Err(format!("{rel} is larger than {} bytes", super::DB_MAX));
		}
		let bytes = take(&file, before.len as usize)?;
		let after = os::stamp(&file).map_err(|e| e.to_string())?;
		if before != after || usize::try_from(after.len).ok() != Some(bytes.len()) {
			return Err(format!("{rel} changed while it was read"));
		}
		if !bytes.starts_with(b"SQLite format 3\0") || bytes.len() < 100 {
			return Err(format!("{rel} is not a SQLite database"));
		}
		// Bytes 18 and 19: the write and read format versions, 2 in WAL mode,
		// whose committed pages may live only in the `-wal` file.
		if bytes[18] == 2 || bytes[19] == 2 {
			return Err(format!("{rel} is in WAL mode: no consistent snapshot"));
		}
		Ok(bytes)
	}

	/// Opens SQLite file `rel` as a private snapshot ([`snapshot`]) read
	/// only, and runs `f` on it. The pane's file is never opened by name.
	pub(super) fn db(
		root: &Path,
		rel: &str,
		f: impl FnOnce(&rusqlite::Connection) -> Result<Json, String>,
	) -> Result<Json, String> {
		use rusqlite::OpenFlags;
		let bytes = snapshot(root, rel)?;
		let private = Private::new().map_err(|e| e.to_string())?;
		let copy = private.write(&bytes).map_err(|e| e.to_string())?;
		let db = rusqlite::Connection::open_with_flags(
			&copy,
			OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
		)
		.map_err(|e| e.to_string())?;
		db.pragma_update(None, "query_only", true)
			.map_err(|e| e.to_string())?;
		let result = f(&db);
		drop(db);
		result
	}

	/// A fresh owner-only temporary folder ([`os::private_folder`]), removed
	/// with its contents when dropped.
	struct Private(PathBuf);

	impl Private {
		fn new() -> io::Result<Self> {
			os::private_folder().map(Self)
		}

		/// `bytes` as a new file here, created exclusively, owner-only.
		fn write(&self, bytes: &[u8]) -> io::Result<PathBuf> {
			let path = self.0.join("snapshot.db");
			let mut file = os::private_file(&path)?;
			file.write_all(bytes)?;
			file.sync_all()?;
			Ok(path)
		}
	}

	impl Drop for Private {
		fn drop(&mut self) {
			let _ = std::fs::remove_dir_all(&self.0);
		}
	}
}

/// Windows: `NtCreateFile` relative to the walked folder's handle.
#[cfg(windows)]
#[path = "io/windows.rs"]
mod os;

#[cfg(unix)]
mod os {
	//! Directory-handle-relative access.

	use std::{
		ffi::{CString, OsStr},
		fs::File,
		io::{self, Write as _},
		os::{
			fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
			unix::ffi::OsStrExt,
		},
		path::{Path, PathBuf},
	};

	fn c(name: &OsStr) -> io::Result<CString> {
		CString::new(name.as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
	}

	fn check(fd: libc::c_int) -> io::Result<OwnedFd> {
		if fd < 0 {
			Err(io::Error::last_os_error())
		} else {
			// SAFETY: `fd` was just returned by the kernel and is owned here.
			Ok(unsafe { OwnedFd::from_raw_fd(fd) })
		}
	}

	/// What `fstat` says of `fd`.
	fn stat(fd: RawFd) -> io::Result<libc::stat> {
		// SAFETY: `st` is written by `fstat` before it is read.
		let mut st: libc::stat = unsafe { std::mem::zeroed() };
		// SAFETY: `fd` is open and `st` is a valid out pointer.
		if unsafe { libc::fstat(fd, &raw mut st) } < 0 {
			return Err(io::Error::last_os_error());
		}
		Ok(st)
	}

	fn is(st: &libc::stat, kind: libc::mode_t) -> bool {
		st.st_mode & libc::S_IFMT == kind
	}

	/// An open directory: the authority every path below it is resolved
	/// from.
	pub(super) struct Dir(OwnedFd);

	impl Dir {
		/// The pane's directory itself: the user's own working directory,
		/// whatever links led there.
		pub(super) fn root(path: &Path) -> io::Result<Self> {
			let path = c(path.as_os_str())?;
			// SAFETY: a valid C string and flags.
			let fd = check(unsafe {
				libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC)
			})?;
			Ok(Self(fd))
		}

		pub(super) fn child(&self, name: &OsStr) -> io::Result<Self> {
			let name = c(name)?;
			// SAFETY: an open directory, a valid name and flags.
			let fd = check(unsafe {
				libc::openat(
					self.0.as_raw_fd(),
					name.as_ptr(),
					libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
				)
			})?;
			Ok(Self(fd))
		}

		/// Regular file `name` here, opened read-only without following a
		/// link; anything else is refused.
		pub(super) fn file(&self, name: &OsStr) -> io::Result<File> {
			let cname = c(name)?;
			// SAFETY: an open directory, a valid name and flags. `O_NONBLOCK`
			// keeps a FIFO from blocking the open; it is refused below.
			let fd = check(unsafe {
				libc::openat(
					self.0.as_raw_fd(),
					cname.as_ptr(),
					libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
				)
			})?;
			if !is(&stat(fd.as_raw_fd())?, libc::S_IFREG) {
				return Err(io::Error::other("not a regular file"));
			}
			Ok(File::from(fd))
		}

		/// Whether anything (a link included, unfollowed) is named `name` here.
		pub(super) fn has(&self, name: &OsStr) -> bool {
			let Ok(name) = c(name) else { return true };
			// SAFETY: `st` is written by `fstatat` before it is read.
			let mut st: libc::stat = unsafe { std::mem::zeroed() };
			// SAFETY: an open directory, a valid name, a valid out pointer.
			let status = unsafe {
				libc::fstatat(self.0.as_raw_fd(), name.as_ptr(), &raw mut st, libc::AT_SYMLINK_NOFOLLOW)
			};
			status == 0 || io::Error::last_os_error().kind() != io::ErrorKind::NotFound
		}

		/// Its entries: name, whether a directory, size of a regular file.
		/// Links are listed as what they are, never followed.
		pub(super) fn entries(&self, max: usize) -> io::Result<(Vec<(String, bool, u64)>, usize)> {
			let fd = self.0.try_clone()?;
			// SAFETY: `fdopendir` takes ownership of the duplicate on success.
			let dirp = unsafe { libc::fdopendir(fd.as_raw_fd()) };
			if dirp.is_null() {
				return Err(io::Error::last_os_error());
			}
			std::mem::forget(fd);
			let mut out = Vec::new();
			let mut more = 0;
			loop {
				// SAFETY: `dirp` is an open directory stream.
				let entry = unsafe { libc::readdir(dirp) };
				if entry.is_null() {
					break;
				}
				// SAFETY: `d_name` is a NUL-terminated name inside `entry`.
				let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
				let bytes = name.to_bytes();
				if bytes == b"." || bytes == b".." {
					continue;
				}
				if out.len() >= max {
					more += 1;
					continue;
				}
				// SAFETY: `st` is written by `fstatat` before it is read.
				let mut st: libc::stat = unsafe { std::mem::zeroed() };
				// SAFETY: an open directory, a valid name, a valid out pointer.
				let ok = unsafe {
					libc::fstatat(
						self.0.as_raw_fd(),
						name.as_ptr(),
						&raw mut st,
						libc::AT_SYMLINK_NOFOLLOW,
					)
				} == 0;
				let dir = ok && is(&st, libc::S_IFDIR);
				let size = if ok && is(&st, libc::S_IFREG) {
					u64::try_from(st.st_size).unwrap_or(0)
				} else {
					0
				};
				out.push((String::from_utf8_lossy(bytes).into_owned(), dir, size));
			}
			// SAFETY: closes the stream and its descriptor.
			unsafe { libc::closedir(dirp) };
			Ok((out, more))
		}

		/// Replaces regular file `name` here (or creates it) with `bytes`:
		/// an exclusive private temporary file created next to it, synced,
		/// then renamed over it, all relative to this handle. A link or a
		/// directory in its place is refused, never followed.
		pub(super) fn replace(&self, name: &OsStr, bytes: &[u8]) -> io::Result<()> {
			let target = c(name)?;
			// SAFETY: `st` is written by `fstatat` before it is read.
			let mut st: libc::stat = unsafe { std::mem::zeroed() };
			// SAFETY: an open directory, a valid name, a valid out pointer.
			let exists = unsafe {
				libc::fstatat(
					self.0.as_raw_fd(),
					target.as_ptr(),
					&raw mut st,
					libc::AT_SYMLINK_NOFOLLOW,
				)
			} == 0;
			if exists && !is(&st, libc::S_IFREG) {
				return Err(io::Error::other("not a regular file"));
			}
			let mode = if exists { st.st_mode & 0o777 } else { 0o644 };
			let (temp, file) = self.exclusive()?;
			let written = (|| {
				let mut file = file;
				file.write_all(bytes)?;
				// SAFETY: an open descriptor.
				if unsafe { libc::fchmod(file.as_raw_fd(), mode) } < 0 {
					return Err(io::Error::last_os_error());
				}
				stencil_os::fs::sync(&file)
			})();
			let renamed = written.and_then(|()| {
				// SAFETY: both names are relative to the same open directory.
				if unsafe {
					libc::renameat(
						self.0.as_raw_fd(),
						temp.as_ptr(),
						self.0.as_raw_fd(),
						target.as_ptr(),
					)
				} < 0
				{
					Err(io::Error::last_os_error())
				} else {
					Ok(())
				}
			});
			if renamed.is_err() {
				// SAFETY: removes only the temporary name this call created.
				unsafe { libc::unlinkat(self.0.as_raw_fd(), temp.as_ptr(), 0) };
			}
			renamed
		}

		/// A new file with an unpredictable name, created exclusively
		/// (`O_EXCL | O_NOFOLLOW`, owner-only) in this directory.
		fn exclusive(&self) -> io::Result<(CString, File)> {
			for _ in 0..16 {
				let name = CString::new(super::bound::temp_name()?).expect("no NUL");
				// SAFETY: an open directory, a valid name, flags and mode.
				let fd = unsafe {
					libc::openat(
						self.0.as_raw_fd(),
						name.as_ptr(),
						libc::O_WRONLY
							| libc::O_CREAT
							| libc::O_EXCL
							| libc::O_NOFOLLOW
							| libc::O_CLOEXEC,
						0o600 as libc::c_uint,
					)
				};
				match check(fd) {
					Ok(fd) => return Ok((name, File::from(fd))),
					Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {},
					Err(e) => return Err(e),
				}
			}
			Err(io::Error::from(io::ErrorKind::AlreadyExists))
		}
	}

	/// What says a file changed: inode, length and modification time.
	#[derive(PartialEq, Eq)]
	pub(super) struct Stamp {
		/// Its length in bytes.
		pub(super) len: u64,
		ino:            u64,
		mtime:          (i64, i64),
	}

	pub(super) fn stamp(file: &File) -> io::Result<Stamp> {
		let st = stat(file.as_raw_fd())?;
		#[allow(clippy::useless_conversion, reason = "the field types differ by platform")]
		let stamp = Stamp {
			len:   u64::try_from(st.st_size).unwrap_or(u64::MAX),
			ino:   u64::from(st.st_ino),
			mtime: (i64::from(st.st_mtime), i64::from(st.st_mtime_nsec)),
		};
		Ok(stamp)
	}

	/// A fresh owner-only temporary folder (`mkdtemp`).
	pub(super) fn private_folder() -> io::Result<PathBuf> {
		let template = std::env::temp_dir().join("tern-cap-XXXXXX");
		let mut buf = CString::new(template.as_os_str().as_bytes())
			.map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?
			.into_bytes_with_nul();
		// SAFETY: a writable NUL-terminated template ending in XXXXXX.
		if unsafe { libc::mkdtemp(buf.as_mut_ptr().cast()) }.is_null() {
			return Err(io::Error::last_os_error());
		}
		buf.pop();
		Ok(PathBuf::from(OsStr::from_bytes(&buf)))
	}

	/// New file `path` in a private folder, created exclusively, owner-only,
	/// never through a link.
	pub(super) fn private_file(path: &Path) -> io::Result<File> {
		use std::os::unix::fs::OpenOptionsExt as _;
		std::fs::OpenOptions::new()
			.write(true)
			.create_new(true)
			.mode(0o600)
			.custom_flags(libc::O_NOFOLLOW)
			.open(path)
	}
}

#[cfg(not(any(unix, windows)))]
mod bound {
	//! No handle-relative, no-follow opens here: file and SQLite requests
	//! fail closed.

	use std::path::Path;

	use serde_json::Value as Json;

	const REFUSED: &str = "file and database capabilities need a host with handle-relative opens";

	pub(super) fn list(_: &Path, _: &str) -> Result<Json, String> {
		Err(REFUSED.into())
	}

	pub(super) fn read(_: &Path, _: &str, _: usize) -> Result<Json, String> {
		let _ = super::text;
		Err(REFUSED.into())
	}

	pub(super) fn write(_: &Path, _: &str, _: &str) -> Result<Json, String> {
		Err(REFUSED.into())
	}

	pub(super) fn bytes(_: &Path, _: &std::ffi::OsStr, _: usize) -> Result<Vec<u8>, String> {
		Err(REFUSED.into())
	}

	pub(super) fn db(
		_: &Path,
		_: &str,
		f: impl FnOnce(&rusqlite::Connection) -> Result<Json, String>,
	) -> Result<Json, String> {
		let _ = f;
		Err(REFUSED.into())
	}
}

#[cfg(all(test, unix))]
mod tests {
	use std::{fs, os::unix::fs::symlink};

	use super::*;

	#[test]
	fn directory_requests_resolve_from_the_pane_directory_handle_and_never_follow_links() {
		let tmp = tempfile::tempdir().unwrap();
		let outside = tempfile::tempdir().unwrap();
		let dir = tmp.path();
		fs::write(dir.join("a.txt"), "hello").unwrap();
		fs::create_dir(dir.join("sub")).unwrap();
		fs::write(outside.path().join("secret"), "no").unwrap();
		symlink(outside.path().join("secret"), dir.join("link")).unwrap();
		symlink(outside.path(), dir.join("away")).unwrap();
		let read = |path: &str| run(&Query::FilesRead { path: path.into(), max: 3 }, dir);
		assert_eq!(read("a.txt").unwrap(), json!({ "text": "hel", "truncated": true }));
		assert!(read("link").is_err(), "a link to a file outside is not followed");
		assert!(read("away/secret").is_err(), "nor a link to a folder outside");
		assert!(run(&Query::FilesList("away".into()), dir).is_err());
		let listing = run(&Query::FilesList(String::new()), dir).unwrap();
		let link = listing["entries"]
			.as_array()
			.unwrap()
			.iter()
			.find(|e| e["name"] == "away")
			.unwrap();
		assert_eq!(link["dir"], false, "a link is listed as itself");

		run(&Query::FilesWrite { path: "a.txt".into(), text: "bye".into() }, dir).unwrap();
		assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "bye");
		run(&Query::FilesWrite { path: "sub/new.txt".into(), text: "n".into() }, dir).unwrap();
		assert!(run(&Query::FilesWrite { path: "link".into(), text: "x".into() }, dir).is_err());
		assert!(
			run(&Query::FilesWrite { path: "away/secret".into(), text: "x".into() }, dir).is_err()
		);
		assert_eq!(fs::read_to_string(outside.path().join("secret")).unwrap(), "no");
		let leftovers = fs::read_dir(dir)
			.unwrap()
			.flatten()
			.filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
			.count();
		assert_eq!(leftovers, 0, "no temporary file is left behind");
	}

	#[test]
	fn a_folder_swapped_for_a_link_after_the_walk_does_not_redirect_a_write() {
		let tmp = tempfile::tempdir().unwrap();
		let outside = tempfile::tempdir().unwrap();
		let dir = tmp.path();
		fs::create_dir(dir.join("sub")).unwrap();
		// The authority is the walked handle: renaming the folder away and
		// putting a link in its place leaves the handle on the real folder.
		let (handle, name) = bound_split(dir, "sub/f.txt");
		fs::rename(dir.join("sub"), dir.join("moved")).unwrap();
		symlink(outside.path(), dir.join("sub")).unwrap();
		handle.replace(name.as_ref(), b"x").unwrap();
		assert!(dir.join("moved/f.txt").exists(), "written into the folder that was walked");
		assert!(!outside.path().join("f.txt").exists(), "never through the link");
	}

	fn bound_split(root: &Path, rel: &str) -> (os::Dir, std::ffi::OsString) {
		let rel = Path::new(rel);
		let dir = os::Dir::root(root)
			.unwrap()
			.walk(rel.parent().unwrap())
			.unwrap();
		(dir, rel.file_name().unwrap().to_owned())
	}

	#[test]
	fn sqlite_reads_the_checked_handle_read_only_and_runs_only_terns_statements() {
		let tmp = tempfile::tempdir().unwrap();
		let dir = tmp.path();
		let db = rusqlite::Connection::open(dir.join("t.db")).unwrap();
		db.execute_batch(
			"CREATE TABLE \"we\"\"ird\" (n INTEGER, s TEXT); INSERT INTO \"we\"\"ird\" VALUES (1, \
			 'x'), (2, 'y');",
		)
		.unwrap();
		drop(db);
		symlink(dir.join("t.db"), dir.join("alias.db")).unwrap();
		let tables = run(&Query::DbTables("t.db".into()), dir).unwrap();
		assert_eq!(tables["tables"][0]["name"], "we\"ird");
		let page = run(
			&Query::DbRows { path: "t.db".into(), table: "we\"ird".into(), from: 1, rows: 5 },
			dir,
		)
		.unwrap();
		assert_eq!(page["rows"], json!([[2, "y"]]));
		let injected = "we\"ird\" ; DROP TABLE \"we\"\"ird";
		assert!(
			run(&Query::DbRows { path: "t.db".into(), table: injected.into(), from: 0, rows: 5 }, dir)
				.is_err()
		);
		assert!(run(&Query::DbTables("alias.db".into()), dir).is_err(), "a link is not opened");
		assert_eq!(
			run(&Query::DbTables("t.db".into()), dir).unwrap()["tables"]
				.as_array()
				.unwrap()
				.len(),
			1
		);
	}

	#[test]
	fn sqlite_refuses_files_without_a_coherent_checked_snapshot() {
		let tmp = tempfile::tempdir().unwrap();
		let dir = tmp.path();
		let wal = rusqlite::Connection::open(dir.join("w.db")).unwrap();
		wal.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t (n); INSERT INTO t VALUES (1);")
			.unwrap();
		drop(wal);
		let refused = run(&Query::DbTables("w.db".into()), dir).unwrap_err();
		assert!(refused.contains("WAL") || refused.contains("-wal"), "{refused}");
		let db = rusqlite::Connection::open(dir.join("j.db")).unwrap();
		db.execute_batch("CREATE TABLE t (n);").unwrap();
		drop(db);
		fs::write(dir.join("j.db-journal"), b"hot").unwrap();
		assert!(
			run(&Query::DbTables("j.db".into()), dir)
				.unwrap_err()
				.contains("-journal")
		);
		fs::remove_file(dir.join("j.db-journal")).unwrap();
		assert!(
			run(&Query::DbTables("j.db".into()), dir).is_ok(),
			"a quiet rollback-journal file reads"
		);
	}

	#[test]
	fn git_changes_take_only_literal_paths() {
		assert!(literal("src/a.rs"));
		for path in [":(top)a", ":/", "*.rs", "a/[b]", "../a", "/etc", "a\\b"] {
			assert!(!literal(path), "{path}");
		}
	}
}
