//! Metadata-card and External `ⓘ` fact providers (`Kind::Unsupported` cards
//! and `Kind::External` info popovers).
//!
//! Each format registers a [`FactProvider`] row in [`PROVIDERS`]. When a file
//! opens as a metadata card or in External mode, [`FileView`](crate::FileView)
//! runs [`extract`] off the UI thread (decoding any embedded cover art via
//! `stencil-image`) and appends the returned [`FactSheet`] rows, optional
//! cover art and optional monospace text preview.

use std::{
	path::{Path, PathBuf},
	sync::Arc,
};

use stencil_code::work;
use stencil_i18n::tr;
use stencil_math::Size;
use stencil_thread::Wake;
use stencil_ui::{ImageKey, PaintCx, Painted, gfx};

use crate::hex::ByteSource;

/// Whole-file read cap when sampling a `ByteSource` or local file (8 MiB).
const FULL_READ_MAX: u64 = 8 * 1024 * 1024;
/// Leading bytes sampled when a file exceeds [`FULL_READ_MAX`] (2 MiB).
const HEAD_READ: usize = 2 * 1024 * 1024;
/// Trailing bytes sampled when a file exceeds [`FULL_READ_MAX`] (256 KiB).
const TAIL_READ: usize = 256 * 1024;
/// Maximum cover-art dimension in pixels after downscaling on the worker.
const COVER_MAX_PX: u32 = 512;

/// One label/value row shown on a metadata card or External `ⓘ` popover.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactRow {
	/// Human-readable label (e.g. `"Duration"`, `"Artist"`).
	pub label: String,
	/// Human-readable value (e.g. `"3:42"`, `"H.264"`).
	pub value: String,
}

/// Structured facts extracted from a file for a metadata card or External `ⓘ`
/// popover.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FactSheet {
	/// Optional format/kind label replacing the extension-based Kind row.
	pub kind:         Option<String>,
	/// Optional note replacing the default card note.
	pub note:         Option<String>,
	/// Extra rows appended after Kind, Size and Modified (and listed in the
	/// External `ⓘ` popover).
	pub rows:         Vec<FactRow>,
	/// Optional embedded cover-art image bytes (decoded off the UI thread via
	/// `stencil-image`).
	pub cover:        Option<Arc<[u8]>>,
	/// Optional monospace text preview shown below the rows on a metadata card
	/// (e.g. decoded binary plist or provisioning profile XML).
	pub text_preview: Option<String>,
	/// Whether the file was recognized as an executable/object binary by the
	/// executable fact provider.
	pub executable:   bool,
}

/// One row of [`PROVIDERS`]: extracts a [`FactSheet`] when it recognizes a
/// file's format.
#[derive(Clone, Copy)]
pub struct FactProvider {
	/// Short provider name for diagnostics and tests.
	pub name:    &'static str,
	/// Extracts structured facts if `bytes` at `path` match this provider.
	pub extract: fn(&Path, &[u8]) -> Option<FactSheet>,
}

/// Registered metadata-card and External `ⓘ` fact providers, tried in order.
///
/// Phase 1 slots (media containers, audio tags, calendar/contact cards,
/// certificates/keys, binary plists, …) register rows here.
pub const PROVIDERS: &[FactProvider] = &[
	crate::facts_exec::PROVIDER,
	crate::facts_ml::PROVIDER,
	crate::facts_lnk::PROVIDER,
	crate::facts_torrent::PROVIDER,
	crate::facts_midi::PROVIDER,
	crate::facts_openpgp::PROVIDER,
	crate::facts_calendar_contact::PROVIDER,
	crate::facts_video::PROVIDER,
	crate::facts_audio::PROVIDER,
	crate::facts_crypto_plist::PROVIDER,
];

/// Extracts structured facts from `bytes` at `path`, returning the first
/// matching provider's [`FactSheet`].
pub fn extract(path: &Path, bytes: &[u8]) -> Option<FactSheet> {
	extract_with(PROVIDERS, path, bytes)
}

/// Extracts structured facts using an explicit provider slice (used by
/// [`extract`] and unit tests).
fn extract_with(providers: &[FactProvider], path: &Path, bytes: &[u8]) -> Option<FactSheet> {
	for provider in providers {
		if let Some(mut sheet) = (provider.extract)(path, bytes) {
			if provider.name == "executable" {
				sheet.executable = true;
			}
			return Some(sheet);
		}
	}
	None
}

/// Builds the default Kind label and base metadata-card rows (`Kind`, `Size`,
/// `Modified`).
pub fn default_rows(
	path: &Path,
	size: Option<u64>,
	modified: Option<&str>,
) -> (String, Vec<FactRow>) {
	// A version's last number (`tool-1.2.3`) names no format.
	let extension = path
		.extension()
		.filter(|e| !e.as_encoded_bytes().iter().all(u8::is_ascii_digit));
	let kind = extension.map_or_else(
		|| tr!("file_toolbar.file").into_owned(),
		|e| tr!("file_metadata.extension_kind", extension = e.to_string_lossy().to_uppercase()),
	);
	let rows = vec![
		FactRow { label: tr!("file_metadata.kind").into_owned(), value: kind.clone() },
		FactRow {
			label: tr!("file_metadata.size").into_owned(),
			value: size.map_or_default(crate::human_size),
		},
		FactRow {
			label: tr!("file_metadata.modified").into_owned(),
			value: modified.unwrap_or_default().to_owned(),
		},
	];
	(kind, rows)
}

/// Premultiplied cover-art bitmap decoded on a worker, ready for GPU upload.
pub(crate) struct CoverBitmap {
	/// Width in pixels.
	pub(crate) width:  u32,
	/// Height in pixels.
	pub(crate) height: u32,
	/// Premultiplied RGBA8 pixels.
	pub(crate) pixels: Vec<u8>,
}

/// Result of running a background facts extraction task.
pub(crate) struct FactsOutput {
	/// Extracted facts.
	pub(crate) sheet: FactSheet,
	/// Decoded cover art, if `sheet.cover` decoded cleanly.
	pub(crate) cover: Option<CoverBitmap>,
}

/// Painter for cover art inside `.ed-meta-cover`.
pub(crate) struct CoverPaint {
	/// Uploaded image key owned by the hosting [`FileView`](crate::FileView).
	pub(crate) key:  ImageKey,
	/// Natural image size in CSS px.
	pub(crate) size: Size,
}

impl Painted for CoverPaint {
	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		let radii = gfx::Radii::all(6.0 * cx.style.zoom());
		let rect = cx.object_rect(self.size).raw();
		if let Some(image) = cx.image(self.key) {
			cx.scene.image(rect, radii, image, 1.0, cx.image_sampling());
		}
	}
}

/// Where the background facts worker reads its bytes from.
enum TaskInput {
	/// Already in memory.
	Bytes(Arc<[u8]>),
	/// Paged source on disk.
	Pages(Arc<dyn ByteSource>),
	/// Local file path (native targets only).
	#[cfg(not(target_arch = "wasm32"))]
	Local(PathBuf),
}

/// Background worker task running [`extract`] and cover-art decoding.
struct FactsTask {
	/// File path for extension/format matching.
	path:   PathBuf,
	/// Source of file bytes.
	input:  TaskInput,
	/// Locale active when the task was spawned.
	locale: stencil_i18n::Locale,
	/// Published.
	done:   bool,
}

impl work::Task for FactsTask {
	type Out = Option<FactsOutput>;

	fn run(&mut self, _budget: &work::Budget, out: &mut Vec<Self::Out>) -> bool {
		if !self.done {
			self.done = true;
			let bytes: Option<std::borrow::Cow<'_, [u8]>> = match &self.input {
				TaskInput::Bytes(b) => Some(std::borrow::Cow::Borrowed(b)),
				TaskInput::Pages(src) => {
					Some(std::borrow::Cow::Owned(read_source_sample(src.as_ref())))
				},
				#[cfg(not(target_arch = "wasm32"))]
				TaskInput::Local(path) => read_file_sample(path).map(std::borrow::Cow::Owned),
			};
			let result = bytes.and_then(|bytes| {
				stencil_i18n::with_locale(self.locale.clone(), || {
					let sheet = extract(&self.path, &bytes)?;
					let cover = sheet.cover.as_deref().and_then(decode_cover);
					Some(FactsOutput { sheet, cover })
				})
			});
			out.push(result);
		}
		true
	}
}

/// Spawns a facts extraction worker over in-memory `bytes`.
pub(crate) fn spawn_bytes(
	path: PathBuf,
	bytes: Arc<[u8]>,
	waker: Wake,
) -> work::Handle<Option<FactsOutput>> {
	work::spawn(
		FactsTask {
			path,
			input: TaskInput::Bytes(bytes),
			locale: stencil_i18n::active_locale(),
			done: false,
		},
		waker,
	)
}

/// Spawns a facts extraction worker over a paged [`ByteSource`].
pub(crate) fn spawn_pages(
	path: PathBuf,
	source: Arc<dyn ByteSource>,
	waker: Wake,
) -> work::Handle<Option<FactsOutput>> {
	work::spawn(
		FactsTask {
			path,
			input: TaskInput::Pages(source),
			locale: stencil_i18n::active_locale(),
			done: false,
		},
		waker,
	)
}

/// Spawns a facts extraction worker reading a local file (native targets only).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn spawn_local(path: PathBuf, waker: Wake) -> work::Handle<Option<FactsOutput>> {
	work::spawn(
		FactsTask {
			path:   path.clone(),
			input:  TaskInput::Local(path),
			locale: stencil_i18n::active_locale(),
			done:   false,
		},
		waker,
	)
}

/// Reads the whole `source` if it is at most [`FULL_READ_MAX`], else its
/// leading [`HEAD_READ`] and trailing [`TAIL_READ`] bytes concatenated.
fn read_source_sample(source: &dyn ByteSource) -> Vec<u8> {
	let len = source.len();
	if len == 0 {
		return Vec::new();
	}
	if len <= FULL_READ_MAX {
		let cap = usize::try_from(len).unwrap_or(HEAD_READ);
		let mut buf = vec![0u8; cap];
		let n = source.read_at(0, &mut buf).unwrap_or(0);
		buf.truncate(n);
		return buf;
	}
	let mut head = vec![0u8; HEAD_READ];
	let head_n = source.read_at(0, &mut head).unwrap_or(0);
	head.truncate(head_n);
	let tail_start = len.saturating_sub(TAIL_READ as u64);
	let mut tail = vec![0u8; TAIL_READ];
	let tail_n = source.read_at(tail_start, &mut tail).unwrap_or(0);
	tail.truncate(tail_n);
	head.extend_from_slice(&tail);
	head
}

/// Reads the whole file at `path` if at most [`FULL_READ_MAX`], else its
/// leading [`HEAD_READ`] and trailing [`TAIL_READ`] bytes concatenated.
#[cfg(not(target_arch = "wasm32"))]
fn read_file_sample(path: &Path) -> Option<Vec<u8>> {
	use std::io::{Read as _, Seek as _, SeekFrom};

	let mut file = std::fs::File::open(path).ok()?;
	let len = file.metadata().ok()?.len();
	if len == 0 {
		return Some(Vec::new());
	}
	if len <= FULL_READ_MAX {
		let cap = usize::try_from(len).unwrap_or(HEAD_READ);
		let mut buf = Vec::with_capacity(cap);
		file.read_to_end(&mut buf).ok()?;
		return Some(buf);
	}
	let mut head = vec![0u8; HEAD_READ];
	let mut read_head = 0;
	while read_head < head.len() {
		match file.read(&mut head[read_head..]) {
			Ok(0) => break,
			Ok(n) => read_head += n,
			Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {},
			Err(_) => return None,
		}
	}
	head.truncate(read_head);
	let tail_start = len.saturating_sub(TAIL_READ as u64);
	if file.seek(SeekFrom::Start(tail_start)).is_ok() {
		let mut tail = Vec::with_capacity(TAIL_READ);
		if file.read_to_end(&mut tail).is_ok() {
			head.extend_from_slice(&tail);
		}
	}
	Some(head)
}

/// Decodes cover-art image `bytes` to a premultiplied bitmap capped at
/// [`COVER_MAX_PX`] on either edge.
fn decode_cover(bytes: &[u8]) -> Option<CoverBitmap> {
	let format = stencil_image::Format::sniff(bytes)?;
	let limits = stencil_image::Limits { side: 4096, pixels: 16_000_000 };
	let bitmap = stencil_image::decode(format, bytes, limits).ok()?;
	let mut bitmap = bitmap.premultiply();
	while (bitmap.width > COVER_MAX_PX || bitmap.height > COVER_MAX_PX)
		&& bitmap.width > 1
		&& bitmap.height > 1
	{
		bitmap = stencil_image::halve(&bitmap);
	}
	Some(CoverBitmap {
		width:  bitmap.width,
		height: bitmap.height,
		pixels: bytemuck::allocation::cast_vec(bitmap.pixels),
	})
}

#[cfg(test)]
mod tests {
	use std::io;

	use super::*;

	struct MemSource(Vec<u8>);

	impl ByteSource for MemSource {
		fn len(&self) -> u64 {
			self.0.len() as u64
		}

		fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
			let start = usize::try_from(offset)
				.unwrap_or(self.0.len())
				.min(self.0.len());
			let avail = &self.0[start..];
			let n = avail.len().min(buf.len());
			buf[..n].copy_from_slice(&avail[..n]);
			Ok(n)
		}
	}

	#[test]
	fn default_rows_formats_kind_size_and_modified() {
		let (kind, rows) = default_rows(Path::new("clip.mkv"), Some(2_400), Some("Today"));
		assert_eq!(kind, "MKV file");
		assert_eq!(rows.len(), 3);
		assert_eq!(rows[0], FactRow { label: String::from("Kind"), value: String::from("MKV file") });
		assert_eq!(rows[1], FactRow { label: String::from("Size"), value: String::from("2.4 KB") });
		assert_eq!(rows[2], FactRow {
			label: String::from("Modified"),
			value: String::from("Today"),
		});

		let (no_ext, rows) = default_rows(Path::new("README"), None, None);
		assert_eq!(no_ext, "File");
		assert_eq!(rows[1].value, "");
		assert_eq!(rows[2].value, "");

		let kind = |name| default_rows(Path::new(name), None, None).0;
		assert_eq!(kind("versions/19.9.1"), "File");
		assert_eq!(kind("backup.7z"), "7Z file");
	}

	#[test]
	fn extract_dispatches_first_matching_provider() {
		assert_eq!(extract(Path::new("file.bin"), b"data"), None);

		let providers = [
			FactProvider {
				name:    "first",
				extract: |_path, bytes| {
					bytes.starts_with(b"AAA").then(|| FactSheet {
						kind: Some(String::from("First")),
						rows: vec![FactRow { label: String::from("Tag"), value: String::from("A") }],
						..FactSheet::default()
					})
				},
			},
			FactProvider {
				name:    "second",
				extract: |_path, _bytes| {
					Some(FactSheet { kind: Some(String::from("Second")), ..FactSheet::default() })
				},
			},
		];
		let hit = extract_with(&providers, Path::new("x.bin"), b"AAA123").expect("first matches");
		assert_eq!(hit.kind.as_deref(), Some("First"));
		assert_eq!(hit.rows.len(), 1);

		let fallback = extract_with(&providers, Path::new("x.bin"), b"BBB").expect("second matches");
		assert_eq!(fallback.kind.as_deref(), Some("Second"));
	}

	#[test]
	fn read_source_sample_reads_whole_small_source() {
		let src = MemSource(b"hello world".to_vec());
		assert_eq!(read_source_sample(&src), b"hello world");
	}
}
