//! Files written onto the daemon's host ([`Request::Put`]): Send to cloud's
//! bundle, manifest and credentials, the files a window attaches from its
//! own machine ([`wire::ATTACHMENTS`]), and the files it uploads into a
//! folder of the host (with their permission bits, `mode`). One thread
//! takes every client's chunks in order (so a file's pieces land as sent)
//! and keeps disk I/O off the loop; each chunk is answered through its
//! client's writer as a listing's batches are.

use std::{
	fs::{self, OpenOptions},
	io::{self, Write as _},
	path::{Path, PathBuf},
};

use bytes::Bytes;

use super::{Daemon, Outbox, Reply, expand_home};
use crate::daemon::wire;

/// A [`Request::Put`]'s piece of its file.
pub(super) struct Chunk {
	/// Where the bytes go.
	pub offset: u64,
	/// The bytes.
	pub bytes:  Bytes,
	/// The file is complete: move it into place.
	pub done:   bool,
	/// The new file's Unix permission bits (offset 0); `None`: 0600.
	pub mode:   Option<u32>,
}

/// One chunk for the writer thread.
pub(super) struct PutJob {
	/// The client's writer.
	tx:     Outbox,
	/// The request to answer.
	id:     u64,
	/// The file, home expanded.
	target: PathBuf,
	/// The chunk.
	chunk:  Chunk,
}

impl Daemon {
	/// Queues a chunk of `path` for the writer thread, starting it on the
	/// first; the thread answers client `from`.
	pub(super) fn put(&mut self, from: u64, id: u64, path: &str, chunk: Chunk) {
		let Some(client) = self.clients.get(&from) else {
			return;
		};
		let tx = client.conn.tx.clone();
		let job = PutJob { tx, id, target: expand_home(path), chunk };
		if self.hubs.puts.is_none() {
			let (jobs, rx) = flume::unbounded::<PutJob>();
			match stencil_thread::Builder::new("tern-daemon-put", stencil_thread::Qos::User).spawn(
				move || {
					while let Ok(job) = rx.recv() {
						job.run();
					}
				},
			) {
				Ok(_) => self.hubs.puts = Some(jobs),
				Err(error) => {
					tracing::error!(id, error = %error, "cannot start daemon put thread");
					answer(&job.tx, Reply::Error { id, error: error.to_string() });
					return;
				},
			}
		}
		if let Some(puts) = &self.hubs.puts
			&& puts.send(job).is_err()
		{
			// The thread is gone; the next put starts another.
			self.hubs.puts = None;
			let error = String::from("the daemon's put thread stopped");
			answer(&self.clients[&from].conn.tx, Reply::Error { id, error });
		}
	}
}

impl PutJob {
	/// Writes the chunk and answers.
	fn run(self) {
		let reply = match self.write() {
			Ok(()) => Reply::Put { id: self.id },
			Err(error) => Reply::Error { id: self.id, error: error.to_string() },
		};
		answer(&self.tx, reply);
	}

	/// Appends the chunk to `<target>.part`, started afresh at offset 0,
	/// and with `done` moves the part into place.
	fn write(&self) -> io::Result<()> {
		write(&self.target, &self.chunk)
	}
}

/// Appends `chunk` to `<target>.part`, a new file at offset 0 (its mode
/// `chunk.mode`, else 0600), and with `done` moves the part into place.
fn write(target: &Path, chunk: &Chunk) -> io::Result<()> {
	let mut part = target.to_path_buf().into_os_string();
	part.push(".part");
	let part = PathBuf::from(part);
	let mut file = if chunk.offset == 0 {
		attachments(target);
		if let Some(parent) = target.parent()
			&& !parent.is_empty()
		{
			fs::create_dir_all(parent)?;
		}
		// A part left behind would keep its own permissions.
		match fs::remove_file(&part) {
			Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
			_ => {},
		}
		created(chunk.mode)
			.write(true)
			.create_new(true)
			.open(&part)?
	} else {
		let file = OpenOptions::new().append(true).open(&part)?;
		let have = file.metadata()?.len();
		if have != chunk.offset {
			return Err(io::Error::other(format!(
				"out of order: have {have} bytes, got offset {}",
				chunk.offset
			)));
		}
		file
	};
	file.write_all(&chunk.bytes)?;
	if chunk.done {
		stencil_os::fs::sync(&file)?;
		drop(file);
		fs::rename(&part, target)?;
	}
	Ok(())
}

/// Open options for a new file of Unix permission bits `mode` (the umask
/// narrows them, as for any new file), else the user's alone.
fn created(mode: Option<u32>) -> OpenOptions {
	let Some(mode) = mode else {
		return stencil_os::fs::private_files();
	};
	#[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix sets a mode"))]
	let mut options = OpenOptions::new();
	#[cfg(unix)]
	std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode & 0o777);
	#[cfg(not(unix))]
	let _ = mode;
	options
}

/// Before an attachment's first chunk (`target` in a folder of
/// [`wire::ATTACHMENTS`]): makes that folder, private to the user, and
/// removes the attachments over a week old, as pasted images are.
fn attachments(target: &Path) {
	let dir = expand_home(wire::ATTACHMENTS);
	if target.parent().and_then(Path::parent) != Some(dir.as_path()) {
		return;
	}
	match stencil_os::fs::private_dirs().recursive(true).create(&dir) {
		Ok(()) => super::paste::prune(&dir),
		Err(error) => tracing::warn!(%error, "cannot make the attachments folder"),
	}
}

/// Sends `reply` to a client's writer.
fn answer(tx: &Outbox, reply: Reply) {
	super::queue(tx, &reply);
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The chunk at `offset` of `bytes`, `done` or not, of mode `mode`.
	fn chunk(offset: u64, bytes: &'static [u8], done: bool, mode: Option<u32>) -> Chunk {
		Chunk { offset, bytes: Bytes::from_static(bytes), done, mode }
	}

	#[test]
	fn a_file_lands_whole_only_when_done_and_pieces_out_of_order_fail() {
		let dir = tempfile::tempdir().expect("a temporary directory");
		let target = dir.path().join("sub/a.txt");
		write(&target, &chunk(0, b"hello ", false, None)).expect("the first piece");
		assert!(!target.exists(), "only the part until done");
		assert!(write(&target, &chunk(3, b"x", false, None)).is_err(), "out of order");
		write(&target, &chunk(6, b"world", true, None)).expect("the last piece");
		assert_eq!(fs::read(&target).expect("the file"), b"hello world");
		assert!(!dir.path().join("sub/a.txt.part").exists());
		// Offset 0 starts afresh over a part left behind.
		write(&target, &chunk(0, b"stale", false, None)).expect("a stale part");
		write(&target, &chunk(0, b"new", true, None)).expect("a fresh file");
		assert_eq!(fs::read(&target).expect("the file"), b"new");
	}

	#[cfg(unix)]
	#[test]
	fn a_mode_gives_the_file_its_bits_and_none_keeps_it_private() {
		use std::os::unix::fs::PermissionsExt as _;

		let dir = tempfile::tempdir().expect("a temporary directory");
		let bits = |p: &Path| fs::metadata(p).expect("the file").permissions().mode() & 0o777;
		let private = dir.path().join("private");
		write(&private, &chunk(0, b"k", true, None)).expect("written");
		assert_eq!(bits(&private), 0o600);
		// The umask only takes bits away; 0o700 survives any usual one.
		let script = dir.path().join("run.sh");
		write(&script, &chunk(0, b"#!/bin/sh", true, Some(0o700))).expect("written");
		assert_eq!(bits(&script), 0o700);
		// A part left behind keeps none of its bits.
		write(&script, &chunk(0, b"a", false, Some(0o600))).expect("a part");
		write(&script, &chunk(0, b"b", true, Some(0o700))).expect("written again");
		assert_eq!(bits(&script), 0o700);
	}
}
