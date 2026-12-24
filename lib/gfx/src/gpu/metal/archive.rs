//! Compiled pipelines kept between launches in a Metal binary archive
//! ([`Archive`]), in the shared store ([`crate::gpu::cache`]): a launch
//! looks its pipelines up in what the last one compiled before compiling
//! them, which spares the GPU compiler before a window's first frame when
//! the system's own shader cache dropped them.
//!
//! The archive is a file Metal reads and writes itself, at the place its
//! key names ([`Key::path`]). The key holds what decides whether Metal
//! takes it back (the device, the OS version and build, the MSL version
//! and [`FORMAT`]); Metal checks the rest, and a file it refuses is
//! started over empty and replaced at the next save.
//!
//! A pipeline is looked up first and compiled only on a miss
//! (`MTLPipelineOptionFailOnBinaryArchiveMiss`), then queued for addition on
//! a background worker. Lookups use `try_read` so a pipeline built on a
//! frame never blocks behind a background addition or archive write
//! (`serializeToURL:error:` can take seconds on a cold or busy GPU). The
//! archive is written off the frame path ([`Archive::tick`]) once the
//! pipelines built stayed as many for [`STABLE_SUBMITS`] submissions, and as
//! the device drops; never when nothing was added since the last write.
//! Nothing is kept without a folder ([`cache::dir`]), which an app leaves
//! unnamed on iOS: Metal crashed adding to and saving the archive on iOS 18
//! and 26.
//!
//! A write marks the archive while Metal writes it ([`Archive::mark`]).
//! Metal crashed in `serializeToURL:error:` on macOS 15 too, and that launch
//! never wrote the archive, so each next one compiled the same pipelines and
//! crashed writing them again: a launch that finds a mark left behind
//! builds its pipelines without the archive until its key changes (an OS
//! update). The mark sits above the app version's folder ([`Key::mark`]),
//! so an app update, which starts a new folder, does not crash once more.

use std::{
	fmt,
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicU64, Ordering},
	},
	time::{Duration, Instant},
};

use objc2::{
	available,
	rc::{Retained, autoreleasepool},
	runtime::ProtocolObject,
};
use objc2_foundation::{NSArray, NSError, NSProcessInfo, NSURL};
use objc2_metal::{
	MTLBinaryArchive, MTLBinaryArchiveDescriptor, MTLDevice, MTLLanguageVersion, MTLPipelineOption,
	MTLRenderPipelineDescriptor, MTLRenderPipelineState,
};
use parking_lot::{Mutex, RwLock};

use super::Obj;
use crate::gpu::cache::{self, Key};

/// Bumped when what the backend puts in an archive changes in a way Metal
/// would not notice.
const FORMAT: u32 = 1;

/// Most bytes an archive file may have to be opened, or to be kept after a
/// write: the renderer's pipelines take a few megabytes, and a larger file
/// is an archive grown with every pipeline any launch built.
pub const MAX_BYTES: u64 = 64 << 20;

/// Submissions the count of pipelines built must stay the same for before
/// the archive is written: about a second of frames, after setup's burst.
pub const STABLE_SUBMITS: u32 = 60;

/// What decides whether Metal takes an archive back, besides what it
/// checks itself.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Identity {
	/// The device's name ("Apple A17 Pro"): the GPU the code was compiled
	/// for.
	device: String,
	/// The OS version and build: an update brings another GPU compiler.
	os:     String,
	/// The MSL version the functions are written in.
	msl:    usize,
}

impl Identity {
	/// Its file in the store.
	fn key(&self) -> Key {
		Key::new("mtlar", &(self, FORMAT))
	}

	/// On the M4 with macOS 15.2 (24C101) Metal can segfault serializing
	/// even the first archive. Match the build, not the localized OS name.
	fn can_save(&self) -> bool {
		!(self.device == "Apple M4" && self.os.contains("24C101"))
	}
}

/// The size of the archive file at `path` when it is one to open: there,
/// not empty, and at most `max` bytes.
fn kept(path: &Path, max: u64) -> Option<u64> {
	let len = std::fs::metadata(path).ok()?.len();
	(len > 0 && len <= max).then_some(len)
}

/// When to log and write, from the count of pipelines built and added.
#[derive(Debug, Default, PartialEq, Eq)]
struct Settle {
	/// Pipelines built at the last tick.
	seen:   u64,
	/// Ticks since that count changed.
	stable: u32,
	/// Pipelines added as the last write was decided.
	saved:  u64,
	/// The build time was logged for this count.
	logged: u64,
}

/// What a tick decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Due {
	/// Log the pipelines built so far.
	log:  bool,
	/// Write the archive: pipelines were added since the last write.
	save: bool,
}

impl Settle {
	/// After a submission, with `built` pipelines built so far and `added`
	/// of them added to the archive: what is due once the count stayed for
	/// [`STABLE_SUBMITS`] submissions (once per count). A save it decides
	/// counts as done only through [`Self::saving`].
	const fn tick(&mut self, built: u64, added: u64) -> Due {
		let idle = Due { log: false, save: false };
		if built != self.seen {
			self.seen = built;
			self.stable = 0;
			return idle;
		}
		if self.stable >= STABLE_SUBMITS {
			return idle;
		}
		self.stable += 1;
		if self.stable < STABLE_SUBMITS {
			return idle;
		}
		let log = self.logged != built;
		self.logged = built;
		Due { log, save: added != self.saved }
	}

	/// A write of the archive holding `added` pipelines starts.
	const fn saving(&mut self, added: u64) {
		self.saved = added;
	}
}

/// A device's binary archive: where its pipelines are looked up and added.
pub(super) struct Archive {
	raw:     Obj<ProtocolObject<dyn MTLBinaryArchive>>,
	/// Held to read while pipelines look themselves up (`try_read` only, so
	/// frame-path compiles never park behind a background add or save), to
	/// write while one is added or the archive is written: Metal does not
	/// promise that an archive takes additions while it is read or written.
	lock:    RwLock<()>,
	/// Compiled descriptors waiting to be added to [`Self::raw`] on a
	/// background worker, drained before any [`Self::save`].
	pending: Mutex<Vec<Obj<MTLRenderPipelineDescriptor>>>,
	/// A background worker is draining [`Self::pending`].
	adding:  AtomicBool,
	path:    PathBuf,
	/// What [`Self::save`] leaves while Metal writes the archive: one found
	/// at open names a launch that died there.
	mark:    PathBuf,
	/// Metal can safely serialize on this device and OS build.
	writes:  bool,
	/// Bytes of the file the launch started from (0: none).
	loaded:  u64,
	/// Pipelines found in the archive.
	hits:    AtomicU64,
	/// Pipelines compiled on a miss (queued for addition when writable).
	missed:  AtomicU64,
	/// Pipelines added to the archive.
	added:   AtomicU64,
	/// Nanoseconds pipeline creation took, summed across the threads that
	/// built at once.
	nanos:   AtomicU64,
	/// A write runs.
	saving:  AtomicBool,
	settle:  Mutex<Settle>,
}

impl fmt::Debug for Archive {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Archive")
			.field("path", &self.path)
			.field("loaded", &self.loaded)
			.field("hits", &self.hits)
			.field("added", &self.added)
			.finish_non_exhaustive()
	}
}

impl Archive {
	/// The archive of `device` for pipelines in MSL `msl`, from the file the
	/// last launch wrote where Metal takes it, else empty; `None` when the
	/// app named no folder, Metal has no archives (before macOS 11 and
	/// iOS 14), the device is the iOS simulator's, whose Metal aborts
	/// writing one, or a launch died while Metal wrote this one.
	pub(super) fn open(
		device: &ProtocolObject<dyn MTLDevice>,
		msl: MTLLanguageVersion,
	) -> Option<Arc<Self>> {
		Self::open_in(device, msl, cache::dir()?)
	}

	/// [`Self::open`] in the store at `dir`.
	fn open_in(
		device: &ProtocolObject<dyn MTLDevice>,
		msl: MTLLanguageVersion,
		dir: &Path,
	) -> Option<Arc<Self>> {
		if cfg!(target_abi = "sim") || !available!(macos = 11.0, ios = 14.0) {
			return None;
		}
		let _span = tracing::debug_span!("metal_binary_archive_load").entered();
		let identity = Identity {
			device: device.name().to_string(),
			os:     NSProcessInfo::processInfo()
				.operatingSystemVersionString()
				.to_string(),
			msl:    msl.0,
		};
		let key = identity.key();
		let path = key.path(dir);
		let mark = key.mark(dir);
		if mark.exists() {
			tracing::warn!(
				path = %path.display(),
				"a launch died writing the metal binary archive: building pipelines without it"
			);
			return None;
		}
		let writes = identity.can_save();
		if !writes {
			tracing::warn!(
				device = %identity.device,
				os = %identity.os,
				"skipping unsafe metal binary archive writes"
			);
		}
		let mut loaded = kept(&path, MAX_BYTES).unwrap_or(0);
		let desc = MTLBinaryArchiveDescriptor::new();
		if loaded > 0 {
			desc.setUrl(NSURL::from_file_path(&path).as_deref());
		}
		let raw = match device.newBinaryArchiveWithDescriptor_error(&desc) {
			Ok(raw) => raw,
			Err(error) if loaded > 0 => {
				tracing::warn!(
					path = %path.display(),
					error = %error.localizedDescription(),
					"Metal refused the kept binary archive: starting it over"
				);
				loaded = 0;
				desc.setUrl(None);
				device
					.newBinaryArchiveWithDescriptor_error(&desc)
					.inspect_err(|error| refused(error))
					.ok()?
			},
			Err(error) => {
				refused(&error);
				return None;
			},
		};
		if loaded > 0 {
			tracing::info!(bytes = loaded, path = %path.display(), "metal binary archive loaded");
		} else {
			tracing::debug!(path = %path.display(), "no metal binary archive kept for this device");
		}
		Some(Arc::new(Self {
			raw: Obj(raw),
			lock: RwLock::new(()),
			pending: Mutex::default(),
			adding: AtomicBool::new(false),
			path,
			mark,
			writes,
			loaded,
			hits: AtomicU64::new(0),
			missed: AtomicU64::new(0),
			added: AtomicU64::new(0),
			nanos: AtomicU64::new(0),
			saving: AtomicBool::new(false),
			settle: Mutex::default(),
		}))
	}

	/// The pipeline `desc` describes: from the archive where it holds it and
	/// is not busy adding or saving, else compiled directly and queued to be
	/// added to the archive on a background worker.
	///
	/// Never blocks on [`Self::lock`]: `serializeToURL:error:` and
	/// `addRenderPipelineFunctionsWithDescriptor:error:` run on a background
	/// worker and can take seconds on a cold or busy GPU, which would stall a
	/// frame building a lazy pipeline (`glass`, `graph_filter`, custom
	/// filters) on the UI thread.
	pub(super) fn build(
		self: &Arc<Self>,
		device: &ProtocolObject<dyn MTLDevice>,
		desc: Retained<MTLRenderPipelineDescriptor>,
	) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, Retained<NSError>> {
		let start = Instant::now();
		if let Some(_read) = self.lock.try_read() {
			let archives = NSArray::from_slice(&[&*self.raw]);
			desc.setBinaryArchives(Some(&archives));
			let found = device.newRenderPipelineStateWithDescriptor_options_reflection_error(
				&desc,
				MTLPipelineOption::FailOnBinaryArchiveMiss,
				None,
			);
			desc.setBinaryArchives(None);
			if let Ok(state) = found {
				self.hits.fetch_add(1, Ordering::Relaxed);
				self.took(start.elapsed());
				return Ok(state);
			}
		}
		let state = device.newRenderPipelineStateWithDescriptor_error(&desc);
		self.took(start.elapsed());
		let state = state?;
		self.missed.fetch_add(1, Ordering::Relaxed);
		if self.writes {
			self.enqueue_add(desc);
		}
		Ok(state)
	}

	/// Moves `desc` onto the background queue to be added to the archive off
	/// the calling thread.
	fn enqueue_add(self: &Arc<Self>, desc: Retained<MTLRenderPipelineDescriptor>) {
		self.pending.lock().push(Obj(desc));
		if self.adding.swap(true, Ordering::AcqRel) {
			return;
		}
		let archive = Arc::clone(self);
		if let Err(error) = stencil_thread::blocking::run(stencil_thread::Qos::Utility, move || {
			autoreleasepool(|_| archive.drain_pending());
		}) {
			self.adding.store(false, Ordering::Release);
			tracing::debug!(%error, "cannot start metal binary archive writer");
		}
	}

	/// Adds every queued descriptor to [`Self::raw`]. Loops after clearing
	/// [`Self::adding`] so a descriptor queued just before the clear is never
	/// stranded.
	fn drain_pending(&self) {
		loop {
			let batch = std::mem::take(&mut *self.pending.lock());
			if batch.is_empty() {
				self.adding.store(false, Ordering::Release);
				if self.pending.lock().is_empty() || self.adding.swap(true, Ordering::AcqRel) {
					return;
				}
				continue;
			}
			self.add_batch(&batch);
		}
	}

	/// Adds `batch` to [`Self::raw`] under the write lock.
	fn add_batch(&self, batch: &[Obj<MTLRenderPipelineDescriptor>]) {
		let _write = self.lock.write();
		self.add_locked(batch);
	}

	/// Adds `batch` to [`Self::raw`] while the caller holds [`Self::lock`] for
	/// writing.
	fn add_locked(&self, batch: &[Obj<MTLRenderPipelineDescriptor>]) {
		for desc in batch {
			match self
				.raw
				.addRenderPipelineFunctionsWithDescriptor_error(desc)
			{
				Ok(()) => {
					self.added.fetch_add(1, Ordering::Relaxed);
				},
				Err(error) => tracing::debug!(
					error = %error.localizedDescription(),
					"a pipeline went into no metal binary archive"
				),
			}
		}
	}

	/// Counts the time a pipeline took.
	fn took(&self, took: Duration) {
		self
			.nanos
			.fetch_add(took.as_nanos().try_into().unwrap_or(u64::MAX), Ordering::Relaxed);
	}

	/// Pipelines built so far: found and compiled.
	fn built(&self) -> u64 {
		self.hits.load(Ordering::Relaxed) + self.missed.load(Ordering::Relaxed)
	}

	/// After a frame's submission: once the pipelines built stayed as many
	/// for [`STABLE_SUBMITS`] submissions, logs them and writes the archive
	/// on a background thread if pipelines were compiled since the last write.
	pub(super) fn tick(self: &Arc<Self>) {
		let missed = self.missed.load(Ordering::Relaxed);
		let mut settle = self.settle.lock();
		let due = settle.tick(self.built(), missed);
		if due.log {
			self.log();
		}
		if !due.save || !self.writes || self.saving.swap(true, Ordering::AcqRel) {
			return;
		}
		settle.saving(missed);
		drop(settle);
		let archive = Arc::clone(self);
		if let Err(error) = stencil_thread::blocking::run(stencil_thread::Qos::Utility, move || {
			autoreleasepool(|_| archive.save());
			archive.saving.store(false, Ordering::Release);
		}) {
			self.saving.store(false, Ordering::Release);
			tracing::debug!(%error, "cannot start metal binary archive save");
		}
	}

	/// Logs the pipelines built so far and how long they took, summed
	/// across the threads that built them at once (not wall time).
	fn log(&self) {
		tracing::info!(
			pipelines = self.built(),
			hits = self.hits.load(Ordering::Relaxed),
			added = self.added.load(Ordering::Relaxed),
			summed_ms = self.nanos.load(Ordering::Relaxed) as f64 / 1.0e6,
			archive_bytes = self.loaded,
			"metal pipelines built"
		);
	}

	/// Writes the archive through a temporary file renamed over its own, so
	/// a launch never opens half of one, marked while Metal writes it
	/// ([`Self::mark`]); a failure is logged and the pipelines are compiled
	/// again next launch.
	fn save(&self) {
		if !self.writes {
			return;
		}
		let _span = tracing::debug_span!("metal_binary_archive_save").entered();
		let tmp = self
			.path
			.with_extension(format!("{}.tmp", std::process::id()));
		let write = || -> Result<u64, String> {
			if let Some(dir) = self.path.parent() {
				std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
			}
			let _ = std::fs::remove_file(&tmp);
			let url =
				NSURL::from_file_path(&tmp).ok_or_else(|| "no file URL for the archive".to_owned())?;
			std::fs::write(&self.mark, []).map_err(|error| error.to_string())?;
			// Flush any descriptors queued by recent compiles before writing,
			// keeping a single write-lock acquisition through serialization.
			let serialized = {
				let _write = self.lock.write();
				loop {
					let batch = std::mem::take(&mut *self.pending.lock());
					if batch.is_empty() {
						break;
					}
					self.add_locked(&batch);
				}
				self.raw.serializeToURL_error(&url)
			};
			// Metal returned: the next launch may write again.
			std::fs::remove_file(&self.mark).map_err(|error| error.to_string())?;
			serialized.map_err(|error| error.localizedDescription().to_string())?;
			let bytes = std::fs::metadata(&tmp)
				.map_err(|error| error.to_string())?
				.len();
			if bytes > MAX_BYTES {
				return Err(format!("{bytes} bytes, past the {MAX_BYTES} kept"));
			}
			std::fs::rename(&tmp, &self.path).map_err(|error| error.to_string())?;
			Ok(bytes)
		};
		match write() {
			Ok(bytes) => tracing::info!(
				bytes,
				added = self.added.load(Ordering::Relaxed),
				path = %self.path.display(),
				"metal binary archive kept"
			),
			Err(error) => {
				let _ = std::fs::remove_file(&tmp);
				tracing::warn!(
					path = %self.path.display(),
					%error,
					"cannot keep the metal binary archive"
				);
			},
		}
	}
}

impl Drop for Archive {
	/// Writes the archive as its device drops, if pipelines were compiled
	/// since the last write. A write in flight holds the archive, so this
	/// follows it.
	fn drop(&mut self) {
		let (built, missed) = (self.built(), *self.missed.get_mut());
		let settle = self.settle.get_mut();
		let (log, unsaved) = (settle.logged != built, missed != settle.saved);
		if log {
			self.log();
		}
		if !unsaved {
			tracing::debug!(
				added = *self.added.get_mut(),
				"no pipelines added to the metal binary archive since it was kept"
			);
			return;
		}
		autoreleasepool(|_| self.save());
	}
}

/// Logs that Metal made no binary archive: pipelines are compiled as ever.
fn refused(error: &NSError) {
	tracing::warn!(error = %error.localizedDescription(), "Metal made no binary archive");
}

#[cfg(test)]
mod tests {
	use std::{sync::atomic::Ordering, time::Duration};

	use objc2::{
		rc::{Retained, autoreleasepool},
		runtime::ProtocolObject,
	};
	use objc2_foundation::NSString;
	use objc2_metal::{
		MTLCreateSystemDefaultDevice, MTLDevice, MTLLanguageVersion, MTLLibrary, MTLPixelFormat,
		MTLRenderPipelineDescriptor,
	};
	use stencil_thread::{Builder, Qos};

	use super::{Archive, Due, Identity, Obj, STABLE_SUBMITS, Settle, kept};

	const IDLE: Due = Due { log: false, save: false };

	/// A pipeline of the test's own MSL.
	fn test_pipeline(
		device: &ProtocolObject<dyn MTLDevice>,
	) -> Retained<MTLRenderPipelineDescriptor> {
		let source = NSString::from_str(
			"#include <metal_stdlib>
			using namespace metal;
			vertex float4 vs(uint id [[vertex_id]]) {
				return float4(float(id), 0.0, 0.0, 1.0);
			}
			fragment float4 fs() { return float4(1.0); }",
		);
		let library = device
			.newLibraryWithSource_options_error(&source, None)
			.expect("the test's MSL compiles");
		let function = |name| library.newFunctionWithName(&NSString::from_str(name));
		let desc = MTLRenderPipelineDescriptor::new();
		desc.setVertexFunction(function("vs").as_deref());
		desc.setFragmentFunction(function("fs").as_deref());
		// SAFETY: attachment 0 exists on every device.
		unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) }
			.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
		desc
	}

	/// Ticks `settle` `n` times with the same counts; the last decision.
	fn ticks(settle: &mut Settle, n: u32, built: u64, added: u64) -> Due {
		let mut due = IDLE;
		for _ in 0..n {
			due = settle.tick(built, added);
		}
		due
	}

	#[test]
	fn a_write_waits_until_pipeline_creation_settles() {
		let mut settle = Settle::default();
		// Setup builds 30 pipelines, 30 of them added.
		assert_eq!(settle.tick(30, 30), IDLE);
		assert_eq!(ticks(&mut settle, STABLE_SUBMITS - 1, 30, 30), IDLE);
		assert_eq!(settle.tick(30, 30), Due { log: true, save: true });
		settle.saving(30);
		// Once decided, nothing more for that count.
		assert_eq!(ticks(&mut settle, 3 * STABLE_SUBMITS, 30, 30), IDLE);
		// A later burst counts again from zero.
		assert_eq!(settle.tick(34, 34), IDLE);
		assert_eq!(ticks(&mut settle, STABLE_SUBMITS, 34, 34), Due { log: true, save: true });
	}

	#[test]
	fn pipelines_found_in_the_archive_write_nothing() {
		let mut settle = Settle::default();
		// Every pipeline was a hit: built, none added.
		assert_eq!(settle.tick(30, 0), IDLE);
		assert_eq!(ticks(&mut settle, STABLE_SUBMITS, 30, 0), Due { log: true, save: false });
	}

	#[test]
	fn a_save_not_started_is_decided_again_with_the_next_burst() {
		let mut settle = Settle::default();
		settle.tick(30, 30);
		assert!(ticks(&mut settle, STABLE_SUBMITS, 30, 30).save);
		// A write was running: this one was not started (`saving` not called).
		settle.tick(31, 31);
		assert!(ticks(&mut settle, STABLE_SUBMITS, 31, 31).save);
	}

	#[test]
	fn the_key_changes_with_the_device_the_os_and_the_msl_version() {
		let base = Identity {
			device: "Apple A17 Pro".into(),
			os:     "Version 18.1 (Build 22B83)".into(),
			msl:    0x30002,
		};
		let key = base.key();
		assert_eq!(key, base.key());
		for other in [
			Identity { device: "Apple A18".into(), ..base.clone() },
			Identity { os: "Version 18.1 (Build 22B91)".into(), ..base.clone() },
			Identity { msl: 0x30001, ..base },
		] {
			assert_ne!(key, other.key());
		}
	}

	#[test]
	fn the_m4_skips_serialization_only_on_the_affected_build() {
		let mut identity = Identity {
			device: "Apple M4".into(),
			os:     "Version 15.2 (Build 24C101)".into(),
			msl:    0x30002,
		};
		assert!(!identity.can_save());
		identity.device = "Apple M3".into();
		assert!(identity.can_save());
		identity.device = "Apple M4".into();
		identity.os = "Version 15.3 (Build 24D60)".into();
		assert!(identity.can_save());
	}

	/// A frame that builds a pipeline while a background addition or write
	/// holds the archive (`serializeToURL:` takes seconds on a busy GPU)
	/// compiles it directly instead of waiting for the archive.
	#[test]
	fn a_pipeline_built_while_the_archive_is_written_never_waits_for_it() {
		autoreleasepool(|_| {
			let device = MTLCreateSystemDefaultDevice().expect("a Metal device");
			// The crash mark goes beside the store: in a folder of its own, one
			// left by this process exiting mid-write reaches no later run.
			let root = tempfile::tempdir().unwrap();
			let dir = root.path().join("1.0.0");
			let archive = Archive::open_in(&device, MTLLanguageVersion::Version2_1, &dir)
				.expect("Metal makes binary archives");
			let (sent, built) = flume::bounded(1);
			std::thread::scope(|scope| {
				// What an addition or a save holds while Metal writes the archive.
				let writing = archive.lock.write();
				Builder::new("metal-archive-test", Qos::User)
					.spawn_scoped(scope, || {
						autoreleasepool(|_| {
							let _ = sent.send(archive.build(&device, test_pipeline(&device)).is_ok());
						});
					})
					.unwrap();
				let built = built.recv_timeout(Duration::from_secs(10));
				drop(writing);
				assert_eq!(built, Ok(true), "the build waited for the archive's writer");
			});
			assert_eq!(archive.hits.load(Ordering::Relaxed), 0);
			assert_eq!(archive.missed.load(Ordering::Relaxed), 1, "compiled directly, queued to add");
		});
	}

	/// Metal crashed in `serializeToURL:error:` on macOS 15, leaving no
	/// archive behind, so every launch compiled the same pipelines and
	/// crashed writing them again. A launch that died writing the archive
	/// leaves its mark, and the next keeps no archive, in this app version's
	/// folder or the next one's; a write that returned leaves none.
	#[test]
	fn a_launch_that_died_writing_the_archive_keeps_none_after() {
		autoreleasepool(|_| {
			let device = MTLCreateSystemDefaultDevice().expect("a Metal device");
			let root =
				std::env::temp_dir().join(format!("stencil-metal-archive-died-{}", std::process::id()));
			let _ = std::fs::remove_dir_all(&root);
			let dir = root.join("1.0.0");
			let open = || Archive::open_in(&device, MTLLanguageVersion::Version2_1, &dir);
			let archive = open().expect("Metal makes binary archives");
			if archive.writes {
				archive.add_batch(&[Obj(test_pipeline(&device))]);
			} else {
				std::fs::create_dir_all(&dir).unwrap();
			}
			archive.save();
			let next = open().expect("a write that returned keeps the archive");
			assert_eq!(next.loaded > 0, archive.writes);
			drop(next);
			// What a launch that died inside the write leaves.
			std::fs::write(&archive.mark, []).unwrap();
			assert!(open().is_none(), "the next launch builds its pipelines without the archive");
			assert!(
				Archive::open_in(&device, MTLLanguageVersion::Version2_1, &root.join("1.0.1"))
					.is_none(),
				"an app update keeps the mark"
			);
			drop(archive);
			let _ = std::fs::remove_dir_all(&root);
		});
	}

	#[test]
	fn only_a_file_of_a_sensible_size_is_opened() {
		let dir = std::env::temp_dir().join(format!("stencil-metal-archive-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("archive.mtlar");
		assert_eq!(kept(&path, 16), None, "missing");
		std::fs::write(&path, []).unwrap();
		assert_eq!(kept(&path, 16), None, "empty");
		std::fs::write(&path, [7; 16]).unwrap();
		assert_eq!(kept(&path, 16), Some(16));
		std::fs::write(&path, [7; 17]).unwrap();
		assert_eq!(kept(&path, 16), None, "too large");
		let _ = std::fs::remove_dir_all(&dir);
	}
}
