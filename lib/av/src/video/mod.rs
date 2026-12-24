//! Hybrid native video decoding and playback.
//!
//! [`VideoPlayer::open`] picks the fastest backend that can decode a given
//! media source:
//!
//! 1. **Apple `AVFoundation`** (`apple`, macOS / iOS): hardware-accelerated
//!    `VideoToolbox` decoding with zero-copy `IOSurface` frames on macOS
//!    (`VideoFrame::External`) and integrated audio.
//! 2. **Windows Media Foundation** (`windows`, Windows): runtime-loaded
//!    `IMFSourceReader` hardware-assisted decoding with synchronized audio
//!    output.
//! 3. **Portable pure-Rust engine** (`portable`, all targets): Symphonia
//!    MP4/MKV/`WebM` and native RIFF AVI demuxing with `rav1d` AV1, `zune-jpeg`
//!    MJPEG, uncompressed RGB AVI, and synchronized Symphonia audio.
//! 4. **Optional `FFmpeg` fallback** (`ffmpeg_fallback`, non-wasm): ABI-safe
//!    runtime fallback to `ffprobe`/`ffmpeg` on `PATH` for codecs the OS and
//!    portable decoders do not handle (such as VP9 `WebM`/MKV on macOS or
//!    H.264/HEVC on Linux).

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod apple;
#[cfg(not(target_arch = "wasm32"))]
mod ffmpeg_fallback;
mod portable;
#[cfg(target_os = "windows")]
mod windows;

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::{
	path::PathBuf,
	sync::atomic::{AtomicU64, Ordering},
};

use stencil_color::{PremulRgba8, Rgba8};
use stencil_image::Bitmap;
use stencil_thread::Wake;

use crate::{AvError, MediaSource, Result};

/// Static metadata describing a loaded video stream.
#[derive(Clone, Debug, Default)]
pub struct VideoInfo {
	/// Decoded frame width in pixels.
	pub width:         u32,
	/// Decoded frame height in pixels.
	pub height:        u32,
	/// Nominal frame rate in frames per second.
	pub fps:           f32,
	/// Total stream duration in seconds, if known.
	pub duration_secs: Option<f64>,
	/// Human-readable video codec name (for example `"H.264"`, `"HEVC"`,
	/// `"AV1"`, `"MJPEG"`).
	pub codec:         String,
	/// Human-readable audio codec name, when an audio track is present.
	pub audio_codec:   Option<String>,
	/// Whether the media source contains a playable audio track.
	pub has_audio:     bool,
	/// Name of the active decoding backend (`"AVFoundation"`, `"Media
	/// Foundation"`, `"Portable"`, or `"FFmpeg"`).
	pub backend:       &'static str,
}

/// A decoded video frame ready for GPU presentation.
///
/// On macOS, `AVFoundation` produces zero-copy [`VideoFrame::External`] frames
/// backed by an `IOSurface`; all other backends produce premultiplied RGBA8
/// [`VideoFrame::Rgba`] buffers ready
/// for `stencil_gfx::ImageFormat::Rgba8Premul` and `Document::update_image`.
#[derive(Debug)]
pub enum VideoFrame {
	/// Zero-copy GPU-backed frame (`IOSurface`, 32-bit premultiplied BGRA) on
	/// macOS.
	#[cfg(target_os = "macos")]
	External {
		/// External GPU image ready for `Document::add_external_image`.
		image:    stencil_gfx::ExternalImage,
		/// Frame width in pixels.
		width:    u32,
		/// Frame height in pixels.
		height:   u32,
		/// Presentation timestamp in seconds.
		pts_secs: f64,
	},
	/// CPU-side premultiplied RGBA8 frame ready for
	/// `stencil_gfx::ImageFormat::Rgba8Premul`.
	Rgba {
		/// Frame width in pixels.
		width:    u32,
		/// Frame height in pixels.
		height:   u32,
		/// Premultiplied RGBA8 bytes (`width * height * 4`), top row first.
		pixels:   Arc<[u8]>,
		/// Presentation timestamp in seconds.
		pts_secs: f64,
	},
}

impl VideoFrame {
	/// Returns the frame width in pixels.
	#[must_use]
	pub const fn width(&self) -> u32 {
		match self {
			#[cfg(target_os = "macos")]
			Self::External { width, .. } => *width,
			Self::Rgba { width, .. } => *width,
		}
	}

	/// Returns the frame height in pixels.
	#[must_use]
	pub const fn height(&self) -> u32 {
		match self {
			#[cfg(target_os = "macos")]
			Self::External { height, .. } => *height,
			Self::Rgba { height, .. } => *height,
		}
	}

	/// Returns the frame presentation timestamp in seconds.
	#[must_use]
	pub const fn pts_secs(&self) -> f64 {
		match self {
			#[cfg(target_os = "macos")]
			Self::External { pts_secs, .. } => *pts_secs,
			Self::Rgba { pts_secs, .. } => *pts_secs,
		}
	}
}

/// Snapshot of a [`VideoPlayer`]'s live playback state.
#[derive(Clone, Debug)]
pub struct VideoState {
	/// Whether playback is currently advancing.
	pub playing:       bool,
	/// Current playback position in seconds.
	pub position_secs: f64,
	/// Total duration in seconds, if known.
	pub duration_secs: Option<f64>,
	/// Linear volume gain in `0.0..=1.0`.
	pub volume:        f32,
	/// Whether audio output is muted.
	pub muted:         bool,
	/// Playback rate multiplier (clamped to positive rates such as
	/// `0.25..=4.0`).
	pub rate:          f32,
	/// Whether playback restarts from `0.0` at the end of the stream.
	pub looping:       bool,
	/// Whether playback reached the end of the stream (when not looping).
	pub ended:         bool,
	/// Whether metadata and the initial frame are ready.
	pub ready:         bool,
	/// Static metadata for the open video stream.
	pub info:          VideoInfo,
}

/// Internal polymorphic backend trait implemented by each video engine.
pub(crate) trait VideoBackend: Send + Sync {
	fn play(&self);
	fn pause(&self);
	fn seek(&self, secs: f64);
	fn step_frame(&self, delta: i32);
	fn set_volume(&self, volume: f32);
	fn set_muted(&self, muted: bool);
	fn set_rate(&self, rate: f32);
	fn set_looping(&self, looping: bool);
	fn state(&self) -> VideoState;
	fn latest_frame(&self) -> Option<(u64, VideoFrame)>;
	fn copy_frame_rgba(&self) -> Option<Bitmap>;
}

/// Thread-safe native video player.
///
/// Dropping a `VideoPlayer` requests shutdown. The `FFmpeg` worker finishes
/// stopping its subprocesses and removes any temporary file off the caller's
/// thread.
pub struct VideoPlayer {
	// Declared before `_temp_file` so the backend closes any file handle before
	// cleanup runs.
	backend:    Box<dyn VideoBackend>,
	_temp_file: Option<TempMediaFile>,
}

impl std::fmt::Debug for VideoPlayer {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("VideoPlayer")
			.field("state", &self.state())
			.finish_non_exhaustive()
	}
}

impl VideoPlayer {
	/// Opens a video source using the best available backend for the current
	/// platform and format.
	///
	/// When `headless` is `true`, audio output is silenced automatically and
	/// silent pacing is used so automated tests never emit audio to speakers.
	/// When `wake` is provided, the player calls [`Wake::wake`] whenever a new
	/// frame or playback state change is ready.
	pub fn open(source: MediaSource, headless: bool, wake: Option<Wake>) -> Result<Self> {
		let mut errors: Vec<String> = Vec::new();

		#[cfg(any(target_os = "macos", target_os = "ios"))]
		if apple::should_try(&source) {
			match apple::AppleVideoBackend::open(&source, headless, wake.clone()) {
				Ok((backend, temp_file)) => {
					return Ok(Self { backend: Box::new(backend), _temp_file: temp_file });
				},
				Err(err) => {
					tracing::debug!(%err, "AVFoundation backend declined video; falling back");
					errors.push(format!("AVFoundation: {err}"));
				},
			}
		}

		#[cfg(target_os = "windows")]
		if windows::should_try(&source) {
			match windows::WindowsVideoBackend::open(&source, headless, wake.clone()) {
				Ok((backend, temp_file)) => {
					return Ok(Self { backend: Box::new(backend), _temp_file: temp_file });
				},
				Err(err) => {
					tracing::debug!(%err, "Media Foundation backend declined video; falling back");
					errors.push(format!("Media Foundation: {err}"));
				},
			}
		}

		let portable = portable::PortableVideoBackend::open(&source, headless, wake.clone())
			.map(|backend| Self { backend: Box::new(backend), _temp_file: None });
		match portable {
			Ok(player) => return Ok(player),
			Err(err) => {
				#[cfg(target_os = "android")]
				if !std::env::var_os("PATH")
					.as_deref()
					.is_some_and(ffmpeg_fallback::available_on_path)
				{
					return Err(err);
				}
				tracing::debug!(%err, "portable video backend declined video; falling back");
				errors.push(format!("Portable: {err}"));
			},
		}

		#[cfg(not(target_arch = "wasm32"))]
		match ffmpeg_fallback::FfmpegVideoBackend::open(&source, headless, wake) {
			Ok(backend) => {
				return Ok(Self { backend: Box::new(backend), _temp_file: None });
			},
			Err(err) => {
				tracing::debug!(%err, "FFmpeg fallback backend declined video");
				errors.push(format!("FFmpeg: {err}"));
			},
		}

		Err(AvError::UnsupportedFormat(if errors.is_empty() {
			"no video backend available for this source".to_string()
		} else {
			errors.join("; ")
		}))
	}

	/// Starts or resumes playback.
	pub fn play(&self) {
		self.backend.play();
	}

	/// Pauses playback at the current frame.
	pub fn pause(&self) {
		self.backend.pause();
	}

	/// Toggles between playing and paused states.
	pub fn toggle(&self) {
		if self.state().playing {
			self.pause();
		} else {
			self.play();
		}
	}

	/// Seeks to `secs` seconds from the start of the stream (clamped to valid
	/// bounds).
	pub fn seek(&self, secs: f64) {
		let clamped = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
		self.backend.seek(clamped);
	}

	/// Steps forward (`delta > 0`) or backward (`delta < 0`) by `delta` frames
	/// while paused.
	pub fn step_frame(&self, delta: i32) {
		if delta != 0 {
			self.backend.step_frame(delta);
		}
	}

	/// Sets the linear playback volume (`0.0..=1.0`).
	pub fn set_volume(&self, volume: f32) {
		let v = if volume.is_finite() {
			volume.clamp(0.0, 1.0)
		} else {
			1.0
		};
		self.backend.set_volume(v);
	}

	/// Enables or disables audio muting.
	pub fn set_muted(&self, muted: bool) {
		self.backend.set_muted(muted);
	}

	/// Sets the playback speed multiplier (clamped to `0.1..=8.0`).
	pub fn set_rate(&self, rate: f32) {
		let r = if rate.is_finite() {
			rate.clamp(0.1, 8.0)
		} else {
			1.0
		};
		self.backend.set_rate(r);
	}

	/// Enables or disables looping at the end of the stream.
	pub fn set_looping(&self, looping: bool) {
		self.backend.set_looping(looping);
	}

	/// Returns a snapshot of the current playback state.
	#[must_use]
	pub fn state(&self) -> VideoState {
		self.backend.state()
	}

	/// Returns `(seq, frame)` for the most recently decoded frame, where `seq`
	/// is a strictly monotonic sequence number that increments only when a new
	/// frame is produced.
	#[must_use]
	pub fn latest_frame(&self) -> Option<(u64, VideoFrame)> {
		self.backend.latest_frame()
	}

	/// Returns a straight-alpha RGBA8 [`Bitmap`] of the current video frame for
	/// clipboard copy or export.
	#[must_use]
	pub fn copy_frame_rgba(&self) -> Option<Bitmap> {
		self.backend.copy_frame_rgba()
	}
}

/// Temporary file materialized on disk for path-only OS/external backends when
/// opened from [`MediaSource::Bytes`]. Removed automatically on [`Drop`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct TempMediaFile {
	path: PathBuf,
}

/// The web plays from memory and writes no temporary file.
#[cfg(target_arch = "wasm32")]
pub(crate) enum TempMediaFile {}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for TempMediaFile {
	fn drop(&mut self) {
		if let Err(err) = std::fs::remove_file(&self.path)
			&& err.kind() != std::io::ErrorKind::NotFound
		{
			tracing::debug!(path = %self.path.display(), %err, "failed to remove temp media file");
		}
	}
}

/// Ensures `source` is accessible as a local filesystem path, materializing a
/// temporary file in `std::env::temp_dir()` when `source` is
/// [`MediaSource::Bytes`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn materialize_path(source: &MediaSource) -> Result<(PathBuf, Option<TempMediaFile>)> {
	match source {
		MediaSource::Path(path) => {
			if !path.exists() {
				return Err(AvError::Io(std::io::Error::new(
					std::io::ErrorKind::NotFound,
					format!("video file not found: {}", path.display()),
				)));
			}
			Ok((path.clone(), None))
		},
		MediaSource::Bytes { data, hint_ext } => {
			let (_, temp) = materialize_bytes(data.as_ref(), hint_ext.as_deref())?;
			Ok((temp.path.clone(), Some(temp)))
		},
	}
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn materialize_bytes(
	data: &[u8],
	hint_ext: Option<&str>,
) -> Result<(std::fs::File, TempMediaFile)> {
	use std::io::{ErrorKind, Seek, Write};

	static COUNTER: AtomicU64 = AtomicU64::new(0);
	let pid = std::process::id();
	let ext = hint_ext
		.map(|e| e.trim_start_matches('.'))
		.filter(|e| !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric()))
		.unwrap_or("bin");
	let dir = std::env::temp_dir();
	loop {
		let id = COUNTER.fetch_add(1, Ordering::Relaxed);
		let path = dir.join(format!("stencil-av-{pid}-{id}.{ext}"));
		let temp;
		let mut file = match std::fs::File::create_new(&path) {
			Ok(file) => file,
			Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
			Err(err) => return Err(err.into()),
		};
		temp = TempMediaFile { path };
		file.write_all(data)?;
		file.rewind()?;
		return Ok((file, temp));
	}
}

/// Converts premultiplied RGBA8 bytes (`width * height * 4`) to a
/// straight-alpha [`Bitmap`].
pub(crate) fn premul_rgba_bytes_to_bitmap(width: u32, height: u32, bytes: &[u8]) -> Option<Bitmap> {
	if width == 0 || height == 0 {
		return None;
	}
	let expected = (width as usize)
		.checked_mul(height as usize)?
		.checked_mul(4)?;
	if bytes.len() < expected {
		return None;
	}
	let pixels = bytes[..expected]
		.as_chunks::<4>()
		.0
		.iter()
		.map(|&px| {
			if px[3] == 255 {
				Rgba8(px)
			} else {
				PremulRgba8(px).unpremultiply()
			}
		})
		.collect();
	Some(Bitmap { width, height, pixels })
}

/// Helper to notify an optional [`Wake`].
pub(crate) fn notify_wake(wake: Option<&Wake>) {
	if let Some(w) = wake {
		w.wake();
	}
}
