//! The hub's disk access: stats, block reads and writes that hash what they
//! move, and how a save replaces a file (board blocks save through
//! [`save`] too).
//!
//! # Content identity
//!
//! A file's [`Disk::hash`] is XXH3-64 over its bytes in fixed [`BLOCK`]s (and
//! its length), so a read and a write of the same bytes agree however the
//! bytes arrived: [`Blocks`] reads whole blocks, [`BlockWriter`] writes
//! them.
//!
//! # Saving
//!
//! [`save`] follows symlinks and writes their target. A regular file with
//! one link in a directory this user may write, whose owner, mode, extended
//! attributes and ACL the new file can carry over, is **replaced**: the
//! bytes go to a temporary file beside it, which is synced and renamed over
//! it, so a crash leaves the old or the new file, never half of one. Any
//! other file is **written in place** (truncated and rewritten): hard links
//! keep sharing it and ownership stays, at the price of atomicity. A missing
//! file is **created** the atomic way (its directory must exist).

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::{
	borrow::Cow,
	fs::{self, File, OpenOptions},
	io::{self, Read as _, Seek as _, SeekFrom, Write as _},
	path::{Path, PathBuf},
	sync::atomic::{AtomicU64, Ordering},
	time::UNIX_EPOCH,
};

use stencil_hash::StableHasher;

use super::wire::{Disk, EntryKind, Stat as WireStat};

/// Bytes per hashed block, per read and per write.
pub const BLOCK: usize = 1 << 20;

/// Most symlinks followed to a save's target.
const MAX_LINKS: usize = 40;

/// A file's metadata as the hub compares it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
	/// Modification time, nanoseconds since the Unix epoch.
	pub mtime:     i64,
	/// Size in bytes.
	pub size:      u64,
	/// Inode (0 where the platform has none).
	pub inode:     u64,
	/// What it is.
	pub kind:      EntryKind,
	/// This user may not write it.
	pub read_only: bool,
}

impl Stat {
	/// Whether `disk` was taken of the same file state (same inode, size
	/// and modification time): its content need not be read again.
	pub const fn same(&self, disk: &Disk) -> bool {
		self.mtime == disk.mtime && self.size == disk.size && self.inode == disk.inode
	}

	/// The disk state with content hash `hash`.
	pub const fn disk(&self, hash: u64) -> Disk {
		Disk { mtime: self.mtime, size: self.size, inode: self.inode, hash }
	}

	/// The wire's view of it.
	pub const fn wire(&self) -> WireStat {
		WireStat {
			kind:      self.kind,
			size:      self.size,
			mtime:     self.mtime,
			read_only: self.read_only,
		}
	}

	/// The stat of `meta`, the metadata of `path`.
	fn of(path: &Path, meta: &fs::Metadata) -> Self {
		let kind = if meta.is_file() {
			EntryKind::File
		} else if meta.is_dir() {
			EntryKind::Dir
		} else {
			EntryKind::Other
		};
		let mtime = meta
			.modified()
			.inspect_err(|error| {
				tracing::debug!(path = %path.display(), error = %error,
					"file modification time unavailable");
			})
			.ok()
			.map_or_default(|t| match t.duration_since(UNIX_EPOCH) {
				Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
				Err(e) => -i64::try_from(e.duration().as_nanos()).unwrap_or(i64::MAX),
			});
		Self { mtime, size: meta.len(), inode: inode(meta), kind, read_only: !writable(path, meta) }
	}
}

/// The inode of `meta`'s file.
#[cfg(unix)]
fn inode(meta: &fs::Metadata) -> u64 {
	meta.ino()
}

/// The inode of `meta`'s file (Windows has none std exposes).
#[cfg(not(unix))]
const fn inode(_: &fs::Metadata) -> u64 {
	0
}

/// Whether this user may write `path`.
#[cfg(unix)]
fn writable(path: &Path, _: &fs::Metadata) -> bool {
	access(path, libc::W_OK)
}

/// Whether this user may write `path` (its read-only attribute).
#[cfg(not(unix))]
fn writable(_: &Path, meta: &fs::Metadata) -> bool {
	!meta.permissions().readonly()
}

/// `access(2)`: whether this user may use `path` as `mode` says.
#[cfg(unix)]
fn access(path: &Path, mode: libc::c_int) -> bool {
	use std::os::unix::ffi::OsStrExt as _;
	let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
		return false;
	};
	// SAFETY: `path` is a valid NUL-terminated string for the call.
	unsafe { libc::access(path.as_ptr(), mode) == 0 }
}

/// The stat of `path`, following symlinks.
pub fn stat(path: &Path) -> io::Result<Stat> {
	fs::metadata(path).map(|meta| Stat::of(path, &meta))
}

/// Whether this user may create files in `dir`.
pub fn dir_writable(dir: &Path) -> bool {
	#[cfg(unix)]
	{
		access(dir, libc::W_OK | libc::X_OK)
	}
	#[cfg(not(unix))]
	{
		fs::metadata(dir).is_ok_and(|m| m.is_dir())
	}
}

/// Content identity over [`BLOCK`]s: every block but the last must be
/// whole.
pub struct ContentHash {
	/// The running hash.
	hasher: StableHasher,
	/// Bytes hashed.
	len:    u64,
}

impl ContentHash {
	/// A hash of nothing yet.
	pub const fn new() -> Self {
		Self { hasher: StableHasher::new(), len: 0 }
	}

	/// Hashes the next block.
	pub fn block(&mut self, bytes: &[u8]) {
		self.hasher.update(bytes);
		self.len += bytes.len() as u64;
	}

	/// The hash of everything hashed.
	pub fn finish(mut self) -> u64 {
		self.hasher.update(&self.len.to_le_bytes());
		self.hasher.digest()
	}
}

/// A file read in whole [`BLOCK`]s, hashed as it goes.
pub struct Blocks {
	/// The file.
	file: File,
	/// The current block.
	buf:  Vec<u8>,
	/// What was read so far.
	hash: ContentHash,
	/// The end was reached.
	done: bool,
}

/// Opening a FIFO for inspection must never wait for a writer. Check the open
/// descriptor (not a preceding path stat, which races a rename).
pub(crate) fn open_read(path: &Path) -> io::Result<File> {
	let mut options = OpenOptions::new();
	options.read(true);
	#[cfg(unix)]
	options.custom_flags(libc::O_NONBLOCK);
	options.open(path)
}

impl Blocks {
	/// Opens `path` for reading; its stat is the open file's.
	pub fn open(path: &Path) -> io::Result<(Self, Stat)> {
		let file = open_read(path)?;
		let stat = Stat::of(path, &file.metadata()?);
		let blocks = Self { file, buf: Vec::new(), hash: ContentHash::new(), done: false };
		Ok((blocks, stat))
	}

	/// The next block and whether it is the last (a file whose size is a
	/// multiple of [`BLOCK`] ends with an empty last block).
	pub fn next(&mut self) -> io::Result<(&[u8], bool)> {
		if self.done {
			return Ok((&[], true));
		}
		self.buf.resize(BLOCK, 0);
		let mut filled = 0;
		while filled < BLOCK {
			match self.file.read(&mut self.buf[filled..]) {
				Ok(0) => break,
				Ok(n) => filled += n,
				Err(e) if e.kind() == io::ErrorKind::Interrupted => {},
				Err(e) => return Err(e),
			}
		}
		self.buf.truncate(filled);
		self.done = filled < BLOCK;
		self.hash.block(&self.buf);
		Ok((&self.buf, self.done))
	}

	/// Starts over from the first byte.
	pub fn rewind(&mut self) -> io::Result<()> {
		self.file.seek(SeekFrom::Start(0))?;
		self.hash = ContentHash::new();
		self.done = false;
		Ok(())
	}

	/// The content hash of everything read.
	pub fn finish(self) -> u64 {
		self.hash.finish()
	}
}

/// The stat and content hash of `path`.
pub fn hash(path: &Path) -> io::Result<(Stat, u64)> {
	let _span = tracing::trace_span!("file_hash", path = %path.display()).entered();
	let (mut blocks, stat) = Blocks::open(path)?;
	while !blocks.next()?.1 {}
	Ok((stat, blocks.finish()))
}

/// Bytes `offset..offset + len` of `path`, clamped to the file, in pieces
/// of at most `piece` bytes handed to `each` with their offset, the file's
/// size and whether they are the last; stops early when `each` says so.
pub fn read_range(
	path: &Path,
	offset: u64,
	len: u64,
	piece: usize,
	mut each: impl FnMut(u64, Vec<u8>, u64, bool) -> bool,
) -> io::Result<()> {
	let _span =
		tracing::debug_span!("file_read_range", path = %path.display(), bytes = len).entered();
	let mut file = open_read(path)?;
	let meta = file.metadata()?;
	if !meta.is_file() {
		return Err(io::Error::from(if meta.is_dir() {
			io::ErrorKind::IsADirectory
		} else {
			io::ErrorKind::InvalidInput
		}));
	}
	let size = meta.len();
	let start = offset.min(size);
	let end = start.saturating_add(len).min(size);
	file.seek(SeekFrom::Start(start))?;
	let mut at = start;
	loop {
		let want = usize::try_from(end - at).unwrap_or(usize::MAX).min(piece);
		let mut bytes = vec![0; want];
		file.read_exact(&mut bytes)?;
		let next = at + want as u64;
		if !each(at, bytes, size, next >= end) || next >= end {
			return Ok(());
		}
		at = next;
	}
}

/// Writes whole [`BLOCK`]s to a file, hashing them.
struct BlockWriter<'a> {
	/// The file.
	file:    &'a File,
	/// The block being filled.
	buf:     Vec<u8>,
	/// What was written.
	hash:    ContentHash,
	/// Bytes written.
	written: u64,
}

impl<'a> BlockWriter<'a> {
	/// A writer to `file` from its current position.
	fn new(file: &'a File) -> Self {
		Self { file, buf: Vec::with_capacity(BLOCK), hash: ContentHash::new(), written: 0 }
	}

	/// Queues `bytes`, writing each block as it fills.
	fn write(&mut self, mut bytes: &[u8]) -> io::Result<()> {
		while !bytes.is_empty() {
			let take = (BLOCK - self.buf.len()).min(bytes.len());
			self.buf.extend_from_slice(&bytes[..take]);
			bytes = &bytes[take..];
			if self.buf.len() == BLOCK {
				self.flush_block()?;
			}
		}
		Ok(())
	}

	/// Writes and hashes the block filled so far.
	fn flush_block(&mut self) -> io::Result<()> {
		self.hash.block(&self.buf);
		(&*self.file).write_all(&self.buf)?;
		self.written += self.buf.len() as u64;
		self.buf.clear();
		Ok(())
	}

	/// Writes the last block; the bytes written and their content hash.
	fn finish(mut self) -> io::Result<(u64, u64)> {
		self.flush_block()?;
		Ok((self.written, self.hash.finish()))
	}
}

/// How a save put the bytes on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
	/// A temporary file renamed over the old one.
	Replaced,
	/// The file itself truncated and rewritten.
	InPlace,
	/// A new file (a temporary file renamed into place).
	Created,
}

/// What a save wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Written {
	/// The file as written.
	pub disk: Disk,
	/// How.
	pub how:  How,
}

/// The file a save of `path` writes: symlinks followed (a dangling one to
/// the file it names), the directory canonical.
pub fn target(path: &Path) -> io::Result<PathBuf> {
	let mut path = path.to_path_buf();
	for _ in 0..MAX_LINKS {
		match fs::symlink_metadata(&path) {
			Ok(meta) if meta.file_type().is_symlink() => {
				let link = fs::read_link(&path)?;
				path = match path.parent() {
					Some(dir) if link.is_relative() => dir.join(link),
					_ => link,
				};
			},
			Ok(_) => return dunce::canonicalize(&path),
			Err(e) if e.kind() == io::ErrorKind::NotFound => {
				let name = path
					.file_name()
					.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
				let dir = path
					.parent()
					.filter(|d| !d.is_empty())
					.unwrap_or_else(|| Path::new("."));
				return Ok(dunce::canonicalize(dir)?.join(name));
			},
			Err(e) => return Err(e),
		}
	}
	Err(io::Error::other(
		stencil_i18n::tr!("cli.files_disk.too_many_levels_of_symbolic_links").into_owned(),
	))
}

/// How a save of `target` (from [`target`]) will write it.
pub fn how(target: &Path) -> io::Result<How> {
	match fs::metadata(target) {
		Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(How::Created),
		Err(e) => Err(e),
		Ok(meta) if meta.is_dir() => Err(io::Error::from(io::ErrorKind::IsADirectory)),
		Ok(meta) if !meta.is_file() => {
			Err(io::Error::other(stencil_i18n::tr!("cli.files_disk.not_a_regular_file").into_owned()))
		},
		Ok(meta) => Ok(if replaceable(target, &meta) {
			How::Replaced
		} else {
			How::InPlace
		}),
	}
}

/// Whether a new file can take `target`'s place without losing its links
/// or its owner.
#[cfg(unix)]
fn replaceable(target: &Path, meta: &fs::Metadata) -> bool {
	let euid = stencil_os::user::uid();
	meta.nlink() == 1
		&& (euid == 0 || meta.uid() == euid)
		&& target.parent().is_some_and(dir_writable)
}

/// Whether a new file can take `target`'s place without losing its links
/// (Windows: `ReplaceFileW` keeps its attributes and ACL).
#[cfg(windows)]
fn replaceable(target: &Path, meta: &fs::Metadata) -> bool {
	!meta.permissions().readonly()
		&& File::open(target)
			.and_then(|file| stencil_os::fs::links(&file))
			.is_ok_and(|n| n == 1)
}

/// Writes `pieces` to `path` (see the [module docs](self)) and syncs it.
pub fn save<'a>(
	path: &Path,
	pieces: impl IntoIterator<Item = Cow<'a, [u8]>>,
) -> io::Result<Written> {
	let _span = tracing::debug_span!("disk_save", path = %path.display()).entered();
	let target = target(path)?;
	let how = how(&target)?;
	let dir = target.parent().ok_or_else(|| {
		io::Error::other(stencil_i18n::tr!("cli.files_disk.no_directory").into_owned())
	})?;
	if how == How::InPlace {
		return in_place(&target, pieces);
	}
	let (temp, file) = temp_file(dir, how)?;
	if how == How::Replaced && !carry_over(&target, &file) {
		// The old file's owner, mode or attributes would not survive a
		// replacement.
		tracing::warn!(path = %target.display(), "cannot preserve file metadata; saving in place");
		drop(file);
		if let Err(error) = fs::remove_file(&temp) {
			tracing::warn!(path = %temp.display(), error = %error, "cannot remove temporary save file");
		}
		return in_place(&target, pieces);
	}
	let written = (|| {
		let (_, hash) = write_blocks(&file, pieces)?;
		stencil_os::fs::sync(&file)?;
		drop(file);
		replace(&temp, &target, how)?;
		Ok(hash)
	})();
	match written {
		Ok(hash) => {
			sync_dir(dir);
			Ok(Written { disk: stat(&target)?.disk(hash), how })
		},
		Err(e) => {
			if let Err(error) = fs::remove_file(&temp)
				&& error.kind() != io::ErrorKind::NotFound
			{
				tracing::warn!(path = %temp.display(), error = %error,
					"cannot remove failed save file");
			}
			Err(e)
		},
	}
}

/// Writes `pieces` to `file` from its current position: the bytes written
/// and their content hash.
fn write_blocks<'a>(
	file: &File,
	pieces: impl IntoIterator<Item = Cow<'a, [u8]>>,
) -> io::Result<(u64, u64)> {
	let mut writer = BlockWriter::new(file);
	for piece in pieces {
		writer.write(&piece)?;
	}
	writer.finish()
}

/// Rewrites `target` itself with `pieces`: truncated to what was written,
/// then synced.
fn in_place<'a>(
	target: &Path,
	pieces: impl IntoIterator<Item = Cow<'a, [u8]>>,
) -> io::Result<Written> {
	let file = OpenOptions::new().write(true).open(target)?;
	let (len, hash) = write_blocks(&file, pieces)?;
	file.set_len(len)?;
	stencil_os::fs::sync(&file)?;
	Ok(Written { disk: stat(target)?.disk(hash), how: How::InPlace })
}

/// A new temporary file in `dir`: for a replacement only this user may read
/// it until the old file's metadata is set; a new file gets the usual mode
/// (the umask applies).
fn temp_file(dir: &Path, how: How) -> io::Result<(PathBuf, File)> {
	/// Tells temporary files of one process apart.
	static NEXT: AtomicU64 = AtomicU64::new(0);
	loop {
		let n = NEXT.fetch_add(1, Ordering::Relaxed);
		let path = dir.join(format!(".tern-save-{}-{n}.tmp", std::process::id()));
		let mut options = OpenOptions::new();
		options.write(true).create_new(true);
		#[cfg(unix)]
		options.mode(if how == How::Created { 0o666 } else { 0o600 });
		#[cfg(not(unix))]
		let _ = how;
		match options.open(&path) {
			Ok(file) => return Ok((path, file)),
			Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {},
			Err(e) => return Err(e),
		}
	}
}

/// Gives the temporary `file` `target`'s owner, mode, extended attributes
/// and ACL; false when any of them cannot be carried over.
#[cfg(unix)]
fn carry_over(target: &Path, file: &File) -> bool {
	use std::os::fd::AsRawFd as _;
	let (Ok(meta), Ok(source)) = (fs::metadata(target), File::open(target)) else {
		return false;
	};
	let fd = file.as_raw_fd();
	// SAFETY: `fd` is an open descriptor for the duration of the calls.
	let owned = unsafe {
		libc::fchown(fd, meta.uid(), meta.gid()) == 0
			&& libc::fchmod(fd, (meta.mode() & 0o7777) as libc::mode_t) == 0
	};
	owned && attributes(&source, file)
}

/// Gives the temporary `file` `target`'s ACL (`ReplaceFileW` carries the
/// rest over).
#[cfg(windows)]
const fn carry_over(_: &Path, _: &File) -> bool {
	true
}

/// Copies `source`'s extended attributes and ACL to `dest` (macOS:
/// `fcopyfile`).
#[cfg(target_vendor = "apple")]
fn attributes(source: &File, dest: &File) -> bool {
	use std::os::fd::AsRawFd as _;
	// SAFETY: both descriptors are open for the call; a null state is
	// allowed.
	unsafe {
		libc::fcopyfile(
			source.as_raw_fd(),
			dest.as_raw_fd(),
			std::ptr::null_mut(),
			libc::COPYFILE_ACL | libc::COPYFILE_XATTR,
		) == 0
	}
}

/// Copies `source`'s extended attributes (a POSIX ACL is one) to `dest`.
#[cfg(all(unix, not(target_vendor = "apple")))]
fn attributes(source: &File, dest: &File) -> bool {
	use std::os::fd::AsRawFd as _;
	let (from, to) = (source.as_raw_fd(), dest.as_raw_fd());
	// SAFETY: a null buffer of size 0 asks for the list's size.
	let size = unsafe { libc::flistxattr(from, std::ptr::null_mut(), 0) };
	let Ok(size) = usize::try_from(size) else {
		// No extended attributes on this filesystem: nothing to lose.
		return io::Error::last_os_error().raw_os_error() == Some(libc::ENOTSUP);
	};
	if size == 0 {
		return true;
	}
	let mut names = vec![0u8; size];
	// SAFETY: `names` has room for `size` bytes.
	let size = unsafe { libc::flistxattr(from, names.as_mut_ptr().cast(), names.len()) };
	let Ok(size) = usize::try_from(size) else {
		return false;
	};
	let mut value = Vec::new();
	names[..size]
		.split(|&b| b == 0)
		.filter(|n| !n.is_empty())
		.all(|name| {
			let Ok(name) = std::ffi::CString::new(name) else {
				return false;
			};
			// SAFETY: a null buffer of size 0 asks for the value's size.
			let len = unsafe { libc::fgetxattr(from, name.as_ptr(), std::ptr::null_mut(), 0) };
			let Ok(len) = usize::try_from(len) else {
				return false;
			};
			value.resize(len, 0);
			// SAFETY: `value` has room for `len` bytes; `name` is NUL-terminated.
			let got = unsafe { libc::fgetxattr(from, name.as_ptr(), value.as_mut_ptr().cast(), len) };
			let Ok(got) = usize::try_from(got) else {
				return false;
			};
			// SAFETY: `value` holds `got` bytes; `name` is NUL-terminated.
			unsafe { libc::fsetxattr(to, name.as_ptr(), value.as_ptr().cast(), got, 0) == 0 }
		})
}

/// Puts the finished temporary file `temp` at `target`.
#[cfg(unix)]
fn replace(temp: &Path, target: &Path, _: How) -> io::Result<()> {
	fs::rename(temp, target)
}

/// Puts the finished temporary file `temp` at `target`: `ReplaceFileW` over
/// an existing file (keeping its attributes, ACL and streams), a rename for
/// a new one.
#[cfg(windows)]
fn replace(temp: &Path, target: &Path, how: How) -> io::Result<()> {
	use std::os::windows::ffi::OsStrExt as _;

	use windows_sys::Win32::Storage::FileSystem::{REPLACEFILE_WRITE_THROUGH, ReplaceFileW};
	if how == How::Created {
		return fs::rename(temp, target);
	}
	let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
	let (to, from) = (wide(target), wide(temp));
	// SAFETY: both strings are NUL-terminated and outlive the call; the
	// optional arguments are null.
	let ok = unsafe {
		ReplaceFileW(
			to.as_ptr(),
			from.as_ptr(),
			std::ptr::null(),
			REPLACEFILE_WRITE_THROUGH,
			std::ptr::null(),
			std::ptr::null(),
		)
	};
	if ok != 0 {
		return Ok(());
	}
	let error = io::Error::last_os_error();
	// Shares without Windows security, such as WSL's `\\wsl.localhost`,
	// refuse `ReplaceFileW` (ERROR_NOT_SUPPORTED) but take a replacing
	// rename; they have no ACL or streams to keep.
	if error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_NOT_SUPPORTED as i32) {
		tracing::debug!(path = %target.display(), "file system cannot replace files; renaming over");
		return fs::rename(temp, target);
	}
	Err(error)
}

/// Makes a rename in `dir` durable (best effort: some filesystems cannot
/// sync a directory).
#[cfg(unix)]
fn sync_dir(dir: &Path) {
	match File::open(dir) {
		Ok(file) => {
			if let Err(error) = stencil_os::fs::sync(&file) {
				tracing::debug!(path = %dir.display(), error = %error,
					"cannot sync saved file directory");
			}
		},
		Err(error) => {
			tracing::warn!(path = %dir.display(), error = %error,
				"cannot open saved file directory for syncing");
		},
	}
}

/// Makes a rename in `dir` durable (`ReplaceFileW` wrote through already).
#[cfg(not(unix))]
const fn sync_dir(_: &Path) {}

/// The content hash of `pieces` as [`save`] would write them: the bytes
/// and their hash.
pub fn hash_pieces<'a>(pieces: impl IntoIterator<Item = Cow<'a, [u8]>>) -> (u64, u64) {
	let mut hash = ContentHash::new();
	let mut block = Vec::with_capacity(BLOCK);
	let mut len = 0u64;
	for piece in pieces {
		let mut bytes: &[u8] = &piece;
		while !bytes.is_empty() {
			let take = (BLOCK - block.len()).min(bytes.len());
			block.extend_from_slice(&bytes[..take]);
			bytes = &bytes[take..];
			if block.len() == BLOCK {
				hash.block(&block);
				len += BLOCK as u64;
				block.clear();
			}
		}
	}
	hash.block(&block);
	(len + block.len() as u64, hash.finish())
}

#[cfg(test)]
mod tests {
	use super::*;

	/// `text` as one piece.
	fn pieces(text: &str) -> [Cow<'_, [u8]>; 1] {
		[Cow::Borrowed(text.as_bytes())]
	}

	#[test]
	fn written_and_read_hashes_agree_across_block_seams() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("big");
		let text = "0123456789abcdef".repeat(BLOCK / 16 * 2 + 3);
		// Pieces of an awkward size, as an encoder hands them out.
		let chunks: Vec<Cow<'_, [u8]>> = text.as_bytes().chunks(4093).map(Cow::Borrowed).collect();
		let written = save(&path, chunks.clone()).unwrap();
		let (stat, read) = hash(&path).unwrap();
		assert_eq!(written.disk.hash, read);
		assert_eq!(hash_pieces(chunks).1, read);
		assert!(stat.same(&written.disk));
		assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
		// One byte more is another content.
		save(&path, pieces(&format!("{text}!"))).unwrap();
		assert_ne!(hash(&path).unwrap().1, read);
	}

	#[test]
	fn a_lone_file_is_replaced_and_keeps_its_mode() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("f.txt");
		std::fs::write(&path, "old").unwrap();
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt as _;
			std::fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
		}
		#[cfg(unix)]
		let before = stat(&path).unwrap();
		let written = save(&path, pieces("new text")).unwrap();
		assert_eq!(written.how, How::Replaced);
		assert_eq!(std::fs::read_to_string(&path).unwrap(), "new text");
		#[cfg(unix)]
		{
			let mode = fs::metadata(&path).unwrap().mode() & 0o7777;
			assert_eq!(mode, 0o640);
			assert_ne!(written.disk.inode, before.inode, "a new file took its place");
		}
		let temps = fs::read_dir(dir.path()).unwrap().count();
		assert_eq!(temps, 1, "no temporary file left");
	}

	#[cfg(unix)]
	#[test]
	fn a_hard_linked_file_is_written_in_place_so_both_names_see_it() {
		let dir = tempfile::tempdir().unwrap();
		let (path, other) = (dir.path().join("a"), dir.path().join("b"));
		std::fs::write(&path, "shared, and longer than what replaces it").unwrap();
		fs::hard_link(&path, &other).unwrap();
		let written = save(&path, pieces("new")).unwrap();
		assert_eq!(written.how, How::InPlace);
		assert_eq!(std::fs::read_to_string(&other).unwrap(), "new");
		assert_eq!(fs::metadata(&path).unwrap().ino(), fs::metadata(&other).unwrap().ino());
	}

	#[cfg(unix)]
	#[test]
	fn a_symlink_is_followed_and_stays_a_symlink() {
		let dir = tempfile::tempdir().unwrap();
		std::fs::create_dir(dir.path().join("real")).unwrap();
		let target = dir.path().join("real/file.txt");
		std::fs::write(&target, "old").unwrap();
		let link = dir.path().join("link.txt");
		std::os::unix::fs::symlink("real/file.txt", &link).unwrap();
		let written = save(&link, pieces("through the link")).unwrap();
		assert_eq!(written.how, How::Replaced);
		assert!(
			fs::symlink_metadata(&link)
				.unwrap()
				.file_type()
				.is_symlink()
		);
		assert_eq!(std::fs::read_to_string(&target).unwrap(), "through the link");
		// A dangling link creates the file it names.
		let dangling = dir.path().join("dangling.txt");
		std::os::unix::fs::symlink("real/new.txt", &dangling).unwrap();
		assert_eq!(save(&dangling, pieces("born")).unwrap().how, How::Created);
		assert_eq!(std::fs::read_to_string(dir.path().join("real/new.txt")).unwrap(), "born");
	}

	#[cfg(unix)]
	#[test]
	fn a_file_in_a_read_only_directory_is_written_in_place() {
		use std::os::unix::fs::PermissionsExt as _;
		let dir = tempfile::tempdir().unwrap();
		let locked = dir.path().join("locked");
		std::fs::create_dir(&locked).unwrap();
		let path = locked.join("f.txt");
		std::fs::write(&path, "old").unwrap();
		fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
		let written = save(&path, pieces("new"));
		fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
		// Root may create files anywhere, so it still replaces.
		let root = stencil_os::user::is_root();
		assert_eq!(written.unwrap().how, if root { How::Replaced } else { How::InPlace });
		assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
	}
}
