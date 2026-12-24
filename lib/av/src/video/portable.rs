//! Portable video engine (all platforms), with MediaCodec for AVC on Android.
//!
//! Decodes:
//! - **MP4 / MOV / MKV / `WebM`** via `symphonia` 0.6 (`isomp4`, `mkv`),
//!   supporting:
//!   - **AV1** (`CODEC_ID_AV1`) via `rav1d` (`sqzer-rav1d`) with fast
//!     YUV420/422/444/400 (8-bit, 10-bit, 12-bit; BT.709, BT.601, BT.2020,
//!     Identity; limited & full range) → RGBA8 conversion.
//!   - **MJPEG** (`CODEC_ID_MJPEG`) via `zune-jpeg`.
//!   - Synchronized **Symphonia + Opus** audio pushed into
//!     [`stencil_platform::audio::AudioSink`].
//! - **RIFF AVI (`RIFF....AVI `)** directly via a lightweight chunk indexer,
//!   supporting:
//!   - **MJPEG** (`MJPG` / JPEG frames in `00dc`/`00db` chunks) via
//!     `zune-jpeg`.
//!   - **Uncompressed BGR/BGRA DIB** frames (`00db`/`00dc`, 24-bit or 32-bit).
//!   - **Uncompressed PCM audio** (`01wb` chunks, 8-bit, 16-bit, or 32-bit
//!     float).

#[cfg(target_os = "android")]
mod android;
#[cfg(any(target_os = "android", test))]
mod avc;

use std::{
	fs::File,
	io::{Cursor, Read, Seek, SeekFrom},
	mem::ManuallyDrop,
	panic::{AssertUnwindSafe, catch_unwind},
	sync::Arc,
	thread::JoinHandle,
	time::{Duration, Instant},
};

use parking_lot::Mutex;
use rav1d::{PixelLayout, PlanarImageComponent, Settings};
use stencil_image::Bitmap;
use stencil_platform::audio::{AudioSink, open_sink};
use stencil_thread::{Builder, Qos, Wake};
use symphonia::core::{
	audio::sample::Sample,
	codecs::{
		CodecParameters,
		audio::{AudioCodecId, AudioDecoder, AudioDecoderOptions, well_known as audio_id},
		video::{
			VideoCodecId,
			well_known::{CODEC_ID_AV1, CODEC_ID_MJPEG},
		},
	},
	errors::Error as SymphoniaError,
	formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType},
	meta::MetadataOptions,
	units::{Time, TimeBase},
};
use zune_jpeg::{
	JpegDecoder,
	zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

use super::{
	VideoBackend, VideoFrame, VideoInfo, VideoState, notify_wake, premul_rgba_bytes_to_bitmap,
};
use crate::{
	AvError, MediaSource, Result,
	audio::{make_codec_registry, open_media_source_stream},
};

/// Maximum decoded video frame dimension admitted by the portable engine.
const MAX_VIDEO_DIM: u32 = 8192;
/// Maximum total pixels admitted per frame (8K UHD).
const MAX_VIDEO_PIXELS: u64 = 7680 * 4320;
/// `rav1d`'s error message indicating the decoder needs more input or output
/// draining.
const RAV1D_AGAIN: &str = "Try again";

#[derive(Clone, Copy, PartialEq, PartialOrd)]
struct FramePosition {
	secs:       f64,
	#[cfg(any(target_os = "android", test))]
	occurrence: usize,
}

impl From<f64> for FramePosition {
	fn from(secs: f64) -> Self {
		Self {
			secs,
			#[cfg(any(target_os = "android", test))]
			occurrence: 0,
		}
	}
}

/// Decoded premultiplied RGBA8 frame held in shared player state.
struct RgbaFrame {
	width:    u32,
	height:   u32,
	pixels:   Arc<[u8]>,
	position: FramePosition,
}

/// Shared state synchronized between [`PortableVideoBackend`] and its worker
/// thread.
struct SharedState {
	#[cfg(target_os = "android")]
	control:       Option<Arc<avc::Control>>,
	playing:       bool,
	position_secs: f64,
	duration_secs: Option<f64>,
	volume:        f32,
	muted:         bool,
	rate:          f32,
	looping:       bool,
	ended:         bool,
	ready:         bool,
	info:          VideoInfo,
	frame_seq:     u64,
	latest_frame:  Option<RgbaFrame>,
}

/// Control commands sent to the portable video worker.
enum Cmd {
	Play,
	Pause,
	Seek(f64),
	StepFrame(i32),
	SetVolume(f32),
	SetMuted(bool),
	SetRate(f32),
	SetLooping(bool),
	Stop,
}

/// Portable video backend.
pub struct PortableVideoBackend {
	shared: Arc<Mutex<SharedState>>,
	cmd_tx: flume::Sender<Cmd>,
	worker: Mutex<Option<JoinHandle<()>>>,
}

impl PortableVideoBackend {
	/// Opens `source` with the RIFF AVI demuxer or Symphonia, decoding
	/// frame 0 synchronously before returning.
	pub fn open(source: &MediaSource, headless: bool, wake: Option<Wake>) -> Result<Self> {
		// Android's codec and image reader belong to the decoder thread.
		// Elsewhere decline unsupported codecs before starting a worker.
		#[cfg(target_os = "android")]
		let source = source.clone();
		#[cfg(not(target_os = "android"))]
		let stream = open_portable_stream(source, headless)?;
		let (init_tx, init_rx) = flume::bounded::<Result<Arc<Mutex<SharedState>>>>(1);
		let (cmd_tx, cmd_rx) = flume::unbounded::<Cmd>();

		let worker = Builder::new("av-portable-video", Qos::User)
			.spawn(move || {
				#[cfg(target_os = "android")]
				let stream = match open_portable_stream(&source, headless) {
					Ok(stream) => stream,
					Err(err) => {
						let _ = init_tx.send(Err(err));
						return;
					},
				};
				run_worker(stream, headless, wake, init_tx, cmd_rx);
			})
			.map_err(|err| {
				AvError::Backend(format!("failed to spawn portable video thread: {err}"))
			})?;

		match init_rx.recv() {
			Ok(Ok(shared)) => Ok(Self { shared, cmd_tx, worker: Mutex::new(Some(worker)) }),
			Ok(Err(err)) => {
				let _ = worker.join();
				Err(err)
			},
			Err(_) => {
				let _ = worker.join();
				Err(AvError::Backend("portable video worker terminated during open".to_string()))
			},
		}
	}
}

impl Drop for PortableVideoBackend {
	fn drop(&mut self) {
		#[cfg(target_os = "android")]
		if let Some(control) = &self.shared.lock().control {
			control.stop();
		}
		let _ = self.cmd_tx.send(Cmd::Stop);
		let worker = self.worker.lock().take();
		if let Some(handle) = worker {
			let _ = handle.join();
		}
	}
}

impl VideoBackend for PortableVideoBackend {
	fn play(&self) {
		let _ = self.cmd_tx.send(Cmd::Play);
	}

	fn pause(&self) {
		#[cfg(target_os = "android")]
		if let Some(control) = &self.shared.lock().control {
			control.enqueue_pause();
		}
		let _ = self.cmd_tx.send(Cmd::Pause);
	}

	fn seek(&self, secs: f64) {
		#[cfg(target_os = "android")]
		if let Some(control) = &self.shared.lock().control {
			control.enqueue_seek();
		}
		let _ = self.cmd_tx.send(Cmd::Seek(secs));
	}

	fn step_frame(&self, delta: i32) {
		let _ = self.cmd_tx.send(Cmd::StepFrame(delta));
	}

	fn set_volume(&self, volume: f32) {
		let _ = self.cmd_tx.send(Cmd::SetVolume(volume));
	}

	fn set_muted(&self, muted: bool) {
		let _ = self.cmd_tx.send(Cmd::SetMuted(muted));
	}

	fn set_rate(&self, rate: f32) {
		let _ = self.cmd_tx.send(Cmd::SetRate(rate));
	}

	fn set_looping(&self, looping: bool) {
		let _ = self.cmd_tx.send(Cmd::SetLooping(looping));
	}

	fn state(&self) -> VideoState {
		let s = self.shared.lock();
		VideoState {
			playing:       s.playing,
			position_secs: s.position_secs,
			duration_secs: s.duration_secs,
			volume:        s.volume,
			muted:         s.muted,
			rate:          s.rate,
			looping:       s.looping,
			ended:         s.ended,
			ready:         s.ready,
			info:          s.info.clone(),
		}
	}

	fn latest_frame(&self) -> Option<(u64, VideoFrame)> {
		let s = self.shared.lock();
		let frame = s.latest_frame.as_ref()?;
		Some((s.frame_seq, VideoFrame::Rgba {
			width:    frame.width,
			height:   frame.height,
			pixels:   Arc::clone(&frame.pixels),
			pts_secs: frame.position.secs,
		}))
	}

	fn copy_frame_rgba(&self) -> Option<Bitmap> {
		let (w, h, pixels) = {
			let s = self.shared.lock();
			let f = s.latest_frame.as_ref()?;
			(f.width, f.height, Arc::clone(&f.pixels))
		};
		premul_rgba_bytes_to_bitmap(w, h, &pixels)
	}
}

/// Unified stream abstraction implemented by both the RIFF AVI reader and
/// Symphonia demuxer.
enum PortableStream {
	Avi(Box<AviStream>),
	Symphonia(Box<SymphoniaVideoStream>),
}

impl PortableStream {
	fn info(&self) -> VideoInfo {
		match self {
			Self::Avi(s) => s.info.clone(),
			Self::Symphonia(s) => s.info.clone(),
		}
	}

	fn next_video_frame(
		&mut self,
		after: Option<FramePosition>,
		play_audio: bool,
		gain: f32,
	) -> Result<Option<RgbaFrame>> {
		match self {
			Self::Avi(s) => s.next_video_frame(play_audio, gain),
			Self::Symphonia(s) => s.decode(FrameRequest::Next { after, play_audio, gain }),
		}
	}

	fn seek(&mut self, secs: f64, playing: bool, play_audio: bool) -> Result<Option<RgbaFrame>> {
		match self {
			Self::Avi(s) => s.seek(secs),
			Self::Symphonia(s) => s.decode(FrameRequest::Seek { secs, playing, play_audio }),
		}
	}

	fn step_frame(&mut self, delta: i32, current_pts: FramePosition) -> Result<Option<RgbaFrame>> {
		match self {
			Self::Avi(s) => s.step_frame(delta),
			Self::Symphonia(s) => s.decode(FrameRequest::Step { delta, current_pts }),
		}
	}

	fn set_audio_volume(&mut self, volume: f32) {
		match self {
			Self::Avi(s) => {
				if let Some(sink) = s.audio_sink.as_mut() {
					sink.set_volume(volume);
				}
			},
			Self::Symphonia(s) => {
				if let Some(sink) = s.audio_sink.as_mut() {
					sink.set_volume(volume);
				}
			},
		}
	}

	fn flush_audio(&mut self) {
		match self {
			Self::Avi(s) => {
				if let Some(sink) = s.audio_sink.as_mut() {
					sink.flush();
				}
			},
			Self::Symphonia(s) => {
				if let Some(sink) = s.audio_sink.as_mut() {
					sink.flush();
				}
			},
		}
	}

	fn pause_audio(&mut self) {
		match self {
			Self::Avi(s) => {
				if let Some(sink) = s.audio_sink.as_mut() {
					sink.pause();
				}
			},
			Self::Symphonia(s) => {
				if let Some(sink) = s.audio_sink.as_mut() {
					sink.pause();
				}
			},
		}
	}

	fn resume_audio(&mut self) {
		match self {
			Self::Avi(s) => {
				if let Some(sink) = s.audio_sink.as_mut() {
					sink.resume();
				}
			},
			Self::Symphonia(s) => {
				if let Some(sink) = s.audio_sink.as_mut() {
					sink.resume();
				}
			},
		}
	}
}

/// Opens `source` as either a RIFF AVI or a Symphonia video stream.
fn open_portable_stream(source: &MediaSource, headless: bool) -> Result<PortableStream> {
	if is_riff_avi(source) {
		return AviStream::open(source, headless).map(|s| PortableStream::Avi(Box::new(s)));
	}
	SymphoniaVideoStream::open(source, headless).map(|s| PortableStream::Symphonia(Box::new(s)))
}

/// Checks whether `source` starts with a `RIFF....AVI ` header.
fn is_riff_avi(source: &MediaSource) -> bool {
	let mut header = [0u8; 12];
	match source {
		MediaSource::Bytes { data, .. } => {
			if data.len() < 12 {
				return false;
			}
			header.copy_from_slice(&data[..12]);
		},
		MediaSource::Path(path) => {
			let Ok(mut file) = File::open(path) else {
				return false;
			};
			if file.read_exact(&mut header).is_err() {
				return false;
			}
		},
	}
	&header[0..4] == b"RIFF" && &header[8..12] == b"AVI "
}

/// Worker loop running decoding, PTS pacing, audio sync, seeking, and frame
/// stepping.
fn run_worker(
	mut stream: PortableStream,
	headless: bool,
	wake: Option<Wake>,
	init_tx: flume::Sender<Result<Arc<Mutex<SharedState>>>>,
	cmd_rx: flume::Receiver<Cmd>,
) {
	// Decode frame 0 immediately so the UI shows a poster frame while paused.
	let first_frame = match stream.next_video_frame(None, false, 0.0) {
		Ok(Some(frame)) => frame,
		Ok(None) => {
			let _ = init_tx.send(Err(AvError::Decode("video stream contains no frames".to_string())));
			return;
		},
		Err(err) => {
			let _ = init_tx.send(Err(err));
			return;
		},
	};

	let mut info = stream.info();
	if first_frame.width > 0 && first_frame.height > 0 {
		info.width = first_frame.width;
		info.height = first_frame.height;
	}
	let mut last = first_frame.position;
	let shared = Arc::new(Mutex::new(SharedState {
		#[cfg(target_os = "android")]
		control: match &stream {
			PortableStream::Symphonia(s) => s.avc().map(|avc| Arc::clone(&avc.control)),
			PortableStream::Avi(_) => None,
		},
		playing: false,
		position_secs: last.secs,
		duration_secs: info.duration_secs,
		volume: 1.0,
		muted: headless,
		rate: 1.0,
		looping: false,
		ended: false,
		ready: true,
		info,
		frame_seq: 1,
		latest_frame: Some(first_frame),
	}));

	// Wake before `open` can return, so a caller sees frame 0's wake as
	// soon as it holds the player.
	notify_wake(wake.as_ref());
	if init_tx.send(Ok(Arc::clone(&shared))).is_err() {
		return;
	}

	let mut playing = false;
	let mut volume = 1.0f32;
	let mut muted = headless;
	let mut rate = 1.0f32;
	let mut looping = false;
	let mut pts_origin = last.secs;
	let mut wall_origin = Instant::now();
	let mut pending_cmd: Option<Cmd> = None;
	let audio_enabled = |muted: bool, rate: f32| !muted && (rate - 1.0).abs() < 0.05;

	loop {
		#[cfg(target_os = "android")]
		if !playing && let PortableStream::Symphonia(s) = &mut stream {
			s.release_decoder();
		}
		let cmd = if let Some(c) = pending_cmd.take() {
			Some(c)
		} else if playing {
			cmd_rx.try_recv().ok()
		} else {
			match cmd_rx.recv() {
				Ok(c) => Some(c),
				Err(_) => Some(Cmd::Stop),
			}
		};

		let play_audio = audio_enabled(muted, rate);
		if let Some(cmd) = cmd {
			match cmd {
				Cmd::Play => {
					playing = true;
					let was_ended = shared.lock().ended;
					if was_ended {
						stream.flush_audio();
						let restart = stream.seek(0.0, playing, play_audio);
						#[cfg(target_os = "android")]
						if shared
							.lock()
							.control
							.as_ref()
							.is_some_and(|c| c.interrupted())
						{
							continue;
						}
						if let Ok(Some(frame)) = restart {
							last = frame.position;
							publish_frame(&shared, frame, wake.as_ref());
						} else {
							last = 0.0.into();
						}
					}
					pts_origin = last.secs;
					wall_origin = Instant::now();
					stream.set_audio_volume(if muted { 0.0 } else { volume });
					#[cfg(target_os = "android")]
					if shared
						.lock()
						.control
						.as_ref()
						.is_some_and(|c| c.playback_interrupted())
					{
						continue;
					}
					stream.resume_audio();
					{
						let mut s = shared.lock();
						s.playing = true;
						s.ended = false;
					}
					notify_wake(wake.as_ref());
				},
				Cmd::Pause => {
					#[cfg(target_os = "android")]
					if let Some(control) = &shared.lock().control {
						control.begin_pause();
					}
					playing = false;
					stream.pause_audio();
					shared.lock().playing = false;
					notify_wake(wake.as_ref());
				},
				Cmd::Seek(secs) => {
					#[cfg(target_os = "android")]
					if let Some(control) = &shared.lock().control
						&& !control.begin_seek()
					{
						continue;
					}
					let target = shared
						.lock()
						.duration_secs
						.map_or_else(|| secs.max(0.0), |dur| secs.clamp(0.0, dur));
					stream.flush_audio();
					let result = stream.seek(target, playing, play_audio);
					#[cfg(target_os = "android")]
					if shared
						.lock()
						.control
						.as_ref()
						.is_some_and(|c| c.interrupted())
					{
						continue;
					}
					match result {
						Ok(Some(frame)) => {
							last = frame.position;
							publish_frame(&shared, frame, wake.as_ref());
						},
						Ok(None) => {
							last = target.into();
							shared.lock().position_secs = target;
							notify_wake(wake.as_ref());
						},
						Err(err) => {
							tracing::debug!(%err, target, "portable video seek failed");
						},
					}
					{
						let mut s = shared.lock();
						s.playing = playing;
						s.ended = false;
					}
					pts_origin = last.secs;
					wall_origin = Instant::now();
				},
				Cmd::StepFrame(delta) => {
					if playing {
						playing = false;
						stream.pause_audio();
						shared.lock().playing = false;
					}
					stream.flush_audio();
					match stream.step_frame(delta, last) {
						Ok(Some(frame)) => {
							last = frame.position;
							shared.lock().ended = false;
							publish_frame(&shared, frame, wake.as_ref());
						},
						Ok(None) => {
							notify_wake(wake.as_ref());
						},
						Err(err) => {
							tracing::debug!(%err, delta, "portable video step_frame failed");
						},
					}
				},
				Cmd::SetVolume(v) => {
					volume = v;
					stream.set_audio_volume(if muted { 0.0 } else { volume });
					shared.lock().volume = v;
					notify_wake(wake.as_ref());
				},
				Cmd::SetMuted(m) => {
					muted = headless || m;
					stream.set_audio_volume(if muted { 0.0 } else { volume });
					shared.lock().muted = muted;
					notify_wake(wake.as_ref());
				},
				Cmd::SetRate(r) => {
					pts_origin = last.secs;
					wall_origin = Instant::now();
					rate = r;
					shared.lock().rate = r;
					notify_wake(wake.as_ref());
				},
				Cmd::SetLooping(enabled) => {
					looping = enabled;
					shared.lock().looping = enabled;
				},
				Cmd::Stop => {
					stream.flush_audio();
					break;
				},
			}
			#[cfg(target_os = "android")]
			if playing
				&& !play_audio
				&& audio_enabled(muted, rate)
				&& let PortableStream::Symphonia(s) = &stream
				&& s
					.avc()
					.is_some_and(|avc| !avc.control.playback_interrupted())
			{
				stream.resume_audio();
			}
			continue;
		}

		if !playing {
			continue;
		}

		let gain = if play_audio { volume } else { 0.0 };
		let result = stream.next_video_frame(Some(last), play_audio, gain);
		#[cfg(target_os = "android")]
		if shared
			.lock()
			.control
			.as_ref()
			.is_some_and(|c| c.interrupted())
		{
			continue;
		}
		match result {
			Ok(Some(frame)) => {
				#[cfg(target_os = "android")]
				if let PortableStream::Symphonia(s) = &stream
					&& s.avc().is_some_and(|avc| avc.resumed)
				{
					pts_origin = last.secs;
					wall_origin = Instant::now();
				}
				let target_wall = ((frame.position.secs - pts_origin) / f64::from(rate)).max(0.0);
				let elapsed = wall_origin.elapsed().as_secs_f64();
				if target_wall > elapsed {
					let wait = Duration::from_secs_f64((target_wall - elapsed).min(0.5));
					if let Ok(early) = cmd_rx.recv_timeout(wait) {
						pending_cmd = Some(early);
						// Still publish or wait? If Stop/Pause/Seek arrived, handle
						// command next.
						if matches!(
							pending_cmd,
							Some(Cmd::Stop | Cmd::Pause | Cmd::Seek(_) | Cmd::StepFrame(_))
						) {
							continue;
						}
					}
				}
				last = frame.position;
				publish_frame(&shared, frame, wake.as_ref());
			},
			Ok(None) => {
				if looping {
					stream.flush_audio();
					let restart = stream.seek(0.0, playing, play_audio);
					#[cfg(target_os = "android")]
					if shared
						.lock()
						.control
						.as_ref()
						.is_some_and(|c| c.interrupted())
					{
						continue;
					}
					if let Ok(Some(frame)) = restart {
						last = frame.position;
						pts_origin = last.secs;
						wall_origin = Instant::now();
						publish_frame(&shared, frame, wake.as_ref());
					} else {
						playing = false;
						shared.lock().playing = false;
						notify_wake(wake.as_ref());
					}
				} else {
					playing = false;
					let mut s = shared.lock();
					s.playing = false;
					s.ended = true;
					if let Some(dur) = s.duration_secs {
						s.position_secs = dur;
					}
					drop(s);
					notify_wake(wake.as_ref());
				}
			},
			Err(err) => {
				tracing::debug!(%err, "portable video decode error");
				playing = false;
				shared.lock().playing = false;
				notify_wake(wake.as_ref());
			},
		}
	}
}

fn publish_frame(shared: &Arc<Mutex<SharedState>>, frame: RgbaFrame, wake: Option<&Wake>) {
	let mut s = shared.lock();
	s.position_secs = frame.position.secs;
	if frame.width > 0 && frame.height > 0 {
		s.info.width = frame.width;
		s.info.height = frame.height;
	}
	s.frame_seq = s.frame_seq.saturating_add(1);
	s.latest_frame = Some(frame);
	drop(s);
	notify_wake(wake);
}

// =================================================================================================
// Symphonia MP4 / MOV / MKV / WebM + rav1d (AV1) / zune-jpeg (MJPEG) + synced
// audio
// =================================================================================================

#[derive(Clone, Copy)]
enum FrameRequest {
	Next { after: Option<FramePosition>, play_audio: bool, gain: f32 },
	Seek { secs: f64, playing: bool, play_audio: bool },
	Step { delta: i32, current_pts: FramePosition },
}

/// Active video codec decoder for Symphonia packets.
enum SymphoniaVideoCodec {
	#[cfg(target_os = "android")]
	Avc(android::Avc),
	Av1(Av1StreamDecoder),
	Mjpeg,
}

/// Persistent `rav1d` decoder for sequential AV1 video streams.
struct Av1StreamDecoder {
	decoder: Option<ManuallyDrop<rav1d::Decoder>>,
}

impl Av1StreamDecoder {
	fn new() -> Result<Self> {
		let mut settings = Settings::new();
		let threads = std::thread::available_parallelism().map_or(1, |n| n.get().clamp(1, 4)) as u32;
		settings.set_n_threads(threads);
		settings.set_max_frame_delay(1);
		settings.set_apply_grain(true);
		settings.set_all_layers(false);
		settings.set_frame_size_limit(MAX_VIDEO_PIXELS as u32);
		let decoder = rav1d::Decoder::with_settings(&settings)
			.map_err(|e| AvError::Decode(format!("rav1d init failed: {}", e.as_str())))?;
		Ok(Self { decoder: Some(ManuallyDrop::new(decoder)) })
	}

	fn reset(&mut self) -> Result<()> {
		// Drop cleanly and re-create so reference frames from before a seek are
		// discarded.
		if let Some(dec) = self.decoder.take() {
			drop(ManuallyDrop::into_inner(dec));
		}
		*self = Self::new()?;
		Ok(())
	}

	/// Feeds one temporal unit `data` and returns the next decoded RGBA8 frame,
	/// if ready.
	fn decode_packet(&mut self, data: &[u8], pts_secs: f64) -> Result<Option<RgbaFrame>> {
		if data.is_empty() {
			return Ok(None);
		}
		let Some(mut dec) = self.decoder.take() else {
			return Err(AvError::Decode("AV1 decoder poisoned after earlier panic".to_string()));
		};
		let result = catch_unwind(AssertUnwindSafe(|| {
			let frame = decode_av1_packet(&mut dec, data, pts_secs);
			(dec, frame)
		}));
		match result {
			Ok((dec, frame)) => {
				self.decoder = Some(dec);
				frame
			},
			Err(_) => {
				// Leak the panicked decoder (via ManuallyDrop) rather than
				// unwinding through it.
				Err(AvError::Decode("AV1 decoder panicked on bitstream".to_string()))
			},
		}
	}

	/// Drains any buffered frame at end-of-stream.
	fn drain(&mut self, fallback_pts: f64) -> Result<Option<RgbaFrame>> {
		let Some(mut dec) = self.decoder.take() else {
			return Ok(None);
		};
		let result = catch_unwind(AssertUnwindSafe(|| {
			let frame = match dec.get_picture() {
				Ok(pic) => picture_to_rgba_frame(&pic, fallback_pts).map(Some),
				Err(e) if e.as_str() == RAV1D_AGAIN => Ok(None),
				Err(e) => Err(AvError::Decode(format!("rav1d drain error: {}", e.as_str()))),
			};
			(dec, frame)
		}));
		match result {
			Ok((dec, frame)) => {
				self.decoder = Some(dec);
				frame
			},
			Err(_) => Ok(None),
		}
	}
}

impl Drop for Av1StreamDecoder {
	fn drop(&mut self) {
		if let Some(dec) = self.decoder.take() {
			drop(ManuallyDrop::into_inner(dec));
		}
	}
}

fn decode_av1_packet(
	decoder: &mut rav1d::Decoder,
	data: &[u8],
	pts_secs: f64,
) -> Result<Option<RgbaFrame>> {
	let mut sent = false;
	let mut box_data = Some(Box::<[u8]>::from(data));
	for _ in 0..64 {
		if !sent {
			if let Some(payload) = box_data.take() {
				match decoder.send_data(payload, None, None, None) {
					Ok(()) => sent = true,
					Err(e) if e.as_str() == RAV1D_AGAIN => {
						// Pending data stays buffered inside rav1d; drain a picture
						// first.
					},
					Err(e) => {
						return Err(AvError::Decode(format!("rav1d send_data failed: {}", e.as_str())));
					},
				}
			} else {
				match decoder.send_pending_data() {
					Ok(()) => sent = true,
					Err(e) if e.as_str() == RAV1D_AGAIN => {},
					Err(e) => {
						return Err(AvError::Decode(format!(
							"rav1d send_pending_data failed: {}",
							e.as_str()
						)));
					},
				}
			}
		}

		match decoder.get_picture() {
			Ok(picture) => return picture_to_rgba_frame(&picture, pts_secs).map(Some),
			Err(e) if e.as_str() == RAV1D_AGAIN => {
				if sent {
					return Ok(None);
				}
			},
			Err(e) => {
				return Err(AvError::Decode(format!("rav1d get_picture failed: {}", e.as_str())));
			},
		}
	}
	Ok(None)
}

fn picture_to_rgba_frame(picture: &rav1d::Picture, pts_secs: f64) -> Result<RgbaFrame> {
	let width = picture.width();
	let height = picture.height();
	admit_dimensions(width, height)?;
	let depth = picture.bits_per_component().map_or(8, |b| b.0);
	let layout = match picture.pixel_layout() {
		PixelLayout::I400 => YuvLayout::I400,
		PixelLayout::I420 => YuvLayout::I420,
		PixelLayout::I422 => YuvLayout::I422,
		PixelLayout::I444 => YuvLayout::I444,
	};
	let matrix = picture.matrix_coefficients() as u16;
	let full_range = picture.color_range() == rav1d::pixel::YUVRange::Full;
	let wide = picture.bit_depth() > 8;

	let y_plane = picture.plane(PlanarImageComponent::Y);
	let y_stride = picture.stride(PlanarImageComponent::Y) as usize;
	let (u_plane, u_stride, v_plane, v_stride) = if layout == YuvLayout::I400 {
		(&[][..], 0, &[][..], 0)
	} else {
		(
			picture.plane(PlanarImageComponent::U),
			picture.stride(PlanarImageComponent::U) as usize,
			picture.plane(PlanarImageComponent::V),
			picture.stride(PlanarImageComponent::V) as usize,
		)
	};

	let rgba = yuv_planes_to_rgba8(
		width, height, layout, depth, wide, matrix, full_range, y_plane, y_stride, u_plane, u_stride,
		v_plane, v_stride,
	)?;
	Ok(RgbaFrame { width, height, pixels: Arc::from(rgba), position: pts_secs.into() })
}

/// Symphonia-backed video + optional audio demuxer and decoder.
struct SymphoniaVideoStream {
	format:        Option<Box<dyn FormatReader>>,
	video_track:   u32,
	video_tb:      Option<TimeBase>,
	video_codec:   SymphoniaVideoCodec,
	audio_track:   Option<u32>,
	audio_decoder: Option<Box<dyn AudioDecoder>>,
	audio_sink:    Option<Box<dyn AudioSink>>,
	audio_scratch: Vec<f32>,
	info:          VideoInfo,
	frame_index:   u64,
}

impl SymphoniaVideoStream {
	fn open_format(source: &MediaSource) -> Result<Box<dyn FormatReader>> {
		Self::probe_format(open_media_source_stream(source)?)
	}

	fn probe_format(
		(mss, hint): (
			symphonia::core::io::MediaSourceStream<'static>,
			symphonia::core::formats::probe::Hint,
		),
	) -> Result<Box<dyn FormatReader>> {
		symphonia::default::get_probe()
			.probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
			.map_err(|e| AvError::UnsupportedFormat(format!("symphonia probe failed: {e}")))
	}

	fn open(source: &MediaSource, headless: bool) -> Result<Self> {
		#[cfg(not(target_os = "android"))]
		let format = Self::open_format(source)?;
		#[cfg(target_os = "android")]
		let (format, file) = match source {
			MediaSource::Path(path) => {
				let file = File::open(path)?;
				let fd = file.try_clone();
				let stream = crate::audio::video_file_stream(source, file);
				(Self::probe_format(stream)?, Some(fd))
			},
			MediaSource::Bytes { .. } => (Self::open_format(source)?, None),
		};
		let video_track = format
			.default_track(TrackType::Video)
			.or_else(|| {
				format.tracks().iter().find(|t| {
					t.codec_params
						.as_ref()
						.and_then(CodecParameters::video)
						.is_some()
				})
			})
			.ok_or(AvError::NoVideoTrack)?
			.clone();

		let vparams = video_track
			.codec_params
			.as_ref()
			.and_then(CodecParameters::video)
			.ok_or(AvError::NoVideoTrack)?;

		let (video_codec, codec_name) = match vparams.codec {
			CODEC_ID_AV1 => (SymphoniaVideoCodec::Av1(Av1StreamDecoder::new()?), "AV1"),
			CODEC_ID_MJPEG => (SymphoniaVideoCodec::Mjpeg, "MJPEG"),
			#[cfg(target_os = "android")]
			symphonia::core::codecs::video::well_known::CODEC_ID_H264 => {
				let audio_tb = format
					.default_track(TrackType::Audio)
					.and_then(|t| t.time_base);
				(SymphoniaVideoCodec::Avc(android::Avc::new(vparams, audio_tb)?), "H.264")
			},
			other => {
				return Err(AvError::UnsupportedFormat(format!(
					"portable video engine does not decode codec {}",
					video_codec_label(other)
				)));
			},
		};

		let width = u32::from(vparams.width.unwrap_or(0));
		let height = u32::from(vparams.height.unwrap_or(0));
		let duration_secs = video_track
			.duration
			.and_then(|dur| video_track.time_base.and_then(|tb| tb.calc_duration(dur)))
			.map(|t| t.as_secs_f64())
			.filter(|d| d.is_finite() && *d > 0.0);

		let fps = match (video_track.num_frames, duration_secs) {
			(Some(n), Some(dur)) if n > 0 && dur > 0.0 => (n as f64 / dur).clamp(1.0, 240.0) as f32,
			_ => 30.0,
		};

		// Optional audio track decoded with Symphonia + Opus.
		let mut audio_track_id = None;
		let mut audio_decoder = None;
		let mut audio_sink = None;
		let mut audio_codec_name = None;
		if let Some(atrack) = format.default_track(TrackType::Audio).cloned()
			&& let Some(aparams) = atrack
				.codec_params
				.as_ref()
				.and_then(CodecParameters::audio)
		{
			let registry = make_codec_registry();
			if let Ok(dec) = registry.make_audio_decoder(aparams, &AudioDecoderOptions::default()) {
				let sr = aparams.sample_rate.unwrap_or(48_000).max(1);
				let ch = aparams
					.channels
					.as_ref()
					.map_or(2, |c| c.count())
					.clamp(1, 8) as u16;
				audio_codec_name = Some(audio_codec_label(aparams.codec));
				audio_track_id = Some(atrack.id);
				audio_decoder = Some(dec);
				audio_sink = Some(open_sink(sr, ch, headless));
			}
		}

		let info = VideoInfo {
			width,
			height,
			fps,
			duration_secs,
			codec: codec_name.to_string(),
			audio_codec: audio_codec_name,
			has_audio: audio_track_id.is_some(),
			backend: "Portable",
		};

		#[cfg(target_os = "android")]
		let mut video_codec = video_codec;
		#[cfg(target_os = "android")]
		let format = if let SymphoniaVideoCodec::Avc(avc) = &mut video_codec
			&& format.format_info().format == symphonia::core::formats::well_known::FORMAT_ID_ISOMP4
		{
			let fd = match (file, source) {
				(Some(fd), _) => fd.map_err(AvError::Io),
				(None, MediaSource::Bytes { data, hint_ext }) => {
					super::materialize_bytes(data, hint_ext.as_deref()).map(|(file, _temp)| file)
				},
				(None, MediaSource::Path(_)) => unreachable!(),
			};
			avc.open_mp4(fd, video_track.id, audio_track_id, format)
		} else {
			Some(format)
		};
		#[cfg(not(target_os = "android"))]
		let format = Some(format);
		Ok(Self {
			format,
			video_track: video_track.id,
			video_tb: video_track.time_base,
			video_codec,
			audio_track: audio_track_id,
			audio_decoder,
			audio_sink,
			audio_scratch: Vec::new(),
			info,
			frame_index: 0,
		})
	}

	#[cfg(not(target_os = "android"))]
	fn decode(&mut self, request: FrameRequest) -> Result<Option<RgbaFrame>> {
		self.decode_once(request)
	}

	fn decode_once(&mut self, request: FrameRequest) -> Result<Option<RgbaFrame>> {
		match request {
			FrameRequest::Next { play_audio, gain, .. } => self.next_video_frame(play_audio, gain),
			FrameRequest::Seek { secs, playing, play_audio } => self.seek(secs, playing && play_audio),
			FrameRequest::Step { delta, current_pts } => self.step_frame(delta, current_pts),
		}
	}

	fn next_video_frame(&mut self, play_audio: bool, gain: f32) -> Result<Option<RgbaFrame>> {
		loop {
			let packet = match (&mut self.video_codec, self.format.as_mut()) {
				#[cfg(target_os = "android")]
				(SymphoniaVideoCodec::Avc(avc), None) => match avc.next_mp4(play_audio)? {
					android::Demux::Frame(frame) => return Ok(frame),
					android::Demux::Audio(packet) => Ok(Some(packet)),
				},
				#[cfg(target_os = "android")]
				(SymphoniaVideoCodec::Avc(avc), Some(_)) => {
					avc.control.check()?;
					if avc.exhausted {
						return avc.drain();
					}
					avc::read_packet(&mut self.format, &avc.control)
				},
				(_, Some(format)) => format.next_packet(),
				(_, None) => return Err(AvError::NoVideoTrack),
			};
			let packet = match packet {
				Ok(Some(pkt)) => pkt,
				Ok(None) => {
					#[cfg(target_os = "android")]
					if let SymphoniaVideoCodec::Avc(avc) = &mut self.video_codec {
						return avc.drain();
					}
					if let SymphoniaVideoCodec::Av1(av1) = &mut self.video_codec {
						let pts = self.frame_index as f64 / f64::from(self.info.fps.max(1.0));
						if let Some(frame) = av1.drain(pts)? {
							self.frame_index += 1;
							return Ok(Some(frame));
						}
					}
					return Ok(None);
				},
				Err(SymphoniaError::ResetRequired) => return Ok(None),
				Err(err) => return Err(AvError::Decode(err.to_string())),
			};

			if Some(packet.track_id) == self.audio_track {
				if play_audio
					&& let (Some(dec), Some(sink)) =
						(self.audio_decoder.as_mut(), self.audio_sink.as_mut())
					&& let Ok(audio_buf) = dec.decode(&packet)
				{
					#[cfg(target_os = "android")]
					let skip = match &self.video_codec {
						SymphoniaVideoCodec::Avc(avc) => {
							let start = avc.audio_tb.and_then(|tb| tb.calc_time(packet.pts));
							avc::audio_skip(
								avc.audio_from,
								start.map(|t| t.as_secs_f64()),
								audio_buf.spec().rate(),
								audio_buf.frames(),
							) * audio_buf.spec().channels().count()
						},
						_ => 0,
					};
					#[cfg(not(target_os = "android"))]
					let skip = 0;
					let needed = audio_buf.samples_interleaved();
					if skip >= needed {
						continue;
					}
					self.audio_scratch.resize(needed, f32::MID);
					audio_buf.copy_to_slice_interleaved(self.audio_scratch.as_mut_slice());
					#[cfg(target_os = "android")]
					if let SymphoniaVideoCodec::Avc(avc) = &self.video_codec {
						avc.control.check()?;
					}
					if (gain - 1.0).abs() > f32::EPSILON {
						for sample in &mut self.audio_scratch[skip..] {
							*sample *= gain;
						}
					}
					let _ = sink.write_f32(&self.audio_scratch[skip..]);
				}
				continue;
			}

			if packet.track_id != self.video_track {
				continue;
			}

			let pts_secs = self
				.video_tb
				.and_then(|tb| tb.calc_time(packet.pts))
				.map(|t| t.as_secs_f64())
				.filter(|t| t.is_finite() && *t >= 0.0)
				.unwrap_or_else(|| self.frame_index as f64 / f64::from(self.info.fps.max(1.0)));

			let decoded = match &mut self.video_codec {
				SymphoniaVideoCodec::Av1(av1) => av1.decode_packet(&packet.data, pts_secs)?,
				#[cfg(target_os = "android")]
				SymphoniaVideoCodec::Avc(avc) => avc.decode_packet(&packet, pts_secs)?,
				SymphoniaVideoCodec::Mjpeg => Some(decode_jpeg_rgba(&packet.data, pts_secs)?),
			};

			if let Some(frame) = decoded {
				self.frame_index += 1;
				return Ok(Some(frame));
			}
		}
	}

	fn seek(&mut self, secs: f64, _play_audio: bool) -> Result<Option<RgbaFrame>> {
		#[cfg(target_os = "android")]
		if self.avc().is_some() {
			return self.rewind_avc(avc::Replay::Seek(secs), _play_audio);
		}
		let target_time = Time::try_from_secs_f64(secs.max(0.0)).unwrap_or_default();
		let _ =
			self
				.format
				.as_mut()
				.ok_or(AvError::NoVideoTrack)?
				.seek(SeekMode::Coarse, SeekTo::Time {
					time:     target_time,
					track_id: Some(self.video_track),
				});
		if let SymphoniaVideoCodec::Av1(av1) = &mut self.video_codec {
			av1.reset()?;
		}
		if let Some(dec) = self.audio_decoder.as_mut() {
			dec.reset();
		}
		self.frame_index = (secs.max(0.0) * f64::from(self.info.fps.max(1.0))).round() as u64;
		// Decode forward until we reach at least `secs` (bounded to avoid slow
		// stalls on huge GOPs).
		let mut latest = None;
		for _ in 0..120 {
			match self.next_video_frame(false, 0.0)? {
				Some(frame) => {
					let reached =
						frame.position.secs + (0.5 / f64::from(self.info.fps.max(1.0))) >= secs;
					latest = Some(frame);
					if reached {
						break;
					}
				},
				None => break,
			}
		}
		Ok(latest)
	}

	fn step_frame(&mut self, delta: i32, current_pts: FramePosition) -> Result<Option<RgbaFrame>> {
		if delta > 0 {
			let mut last = None;
			for _ in 0..delta {
				match self.next_video_frame(false, 0.0)? {
					Some(frame) => last = Some(frame),
					None => break,
				}
			}
			Ok(last)
		} else {
			#[cfg(target_os = "android")]
			if delta < 0 && self.avc().is_some() {
				return self
					.rewind_avc(avc::Replay::backward(current_pts, delta, self.info.fps), false);
			}
			let step = f64::from(delta) / f64::from(self.info.fps.max(1.0));
			let target = (current_pts.secs + step).max(0.0);
			self.seek(target, false)
		}
	}
}

// =================================================================================================
// Pure-Rust RIFF AVI demuxer (MJPEG + Uncompressed RGB/BGRA + PCM audio)
// =================================================================================================

/// Seekable reader over either a disk `File` or in-memory `Arc<[u8]>`.
trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

/// Video pixel encoding inside a RIFF AVI stream.
#[derive(Clone, Copy, Debug)]
enum AviVideoCodec {
	Mjpeg,
	UncompressedRgb { width: u32, height: u32, bit_count: u16, top_down: bool },
}

/// PCM audio parameters inside a RIFF AVI stream.
#[derive(Clone, Copy, Debug)]
struct AviAudioFormat {
	format_tag:      u16,
	channels:        u16,
	sample_rate:     u32,
	bits_per_sample: u16,
}

/// Indexed RIFF AVI stream supporting O(1) random frame access and synced PCM
/// audio.
struct AviStream {
	reader:           Box<dyn ReadSeek>,
	video_codec:      AviVideoCodec,
	video_chunks:     Vec<(u64, u32)>,
	audio_chunks:     Vec<(u64, u32)>,
	audio_format:     Option<AviAudioFormat>,
	audio_sink:       Option<Box<dyn AudioSink>>,
	next_video_index: usize,
	next_audio_index: usize,
	info:             VideoInfo,
}

impl AviStream {
	fn open(source: &MediaSource, headless: bool) -> Result<Self> {
		let mut reader: Box<dyn ReadSeek> = match source {
			MediaSource::Path(path) => Box::new(File::open(path)?),
			MediaSource::Bytes { data, .. } => Box::new(Cursor::new(Arc::clone(data))),
		};

		let file_len = reader.seek(SeekFrom::End(0))?;
		reader.seek(SeekFrom::Start(0))?;
		let mut riff_hdr = [0u8; 12];
		reader.read_exact(&mut riff_hdr)?;
		if &riff_hdr[0..4] != b"RIFF" || &riff_hdr[8..12] != b"AVI " {
			return Err(AvError::UnsupportedFormat("not a RIFF AVI container".to_string()));
		}
		let riff_end = (8u64
			+ u64::from(u32::from_le_bytes([riff_hdr[4], riff_hdr[5], riff_hdr[6], riff_hdr[7]])))
		.min(file_len);

		let mut avih_us_per_frame = 0u32;
		let mut avih_width = 0u32;
		let mut avih_height = 0u32;

		let mut stream_idx = 0usize;
		let mut video_stream_idx: Option<usize> = None;
		let mut audio_stream_idx: Option<usize> = None;
		let mut video_fps: Option<f32> = None;
		let mut video_handler = [0u8; 4];
		let mut video_bih: Option<(u32, i32, u16, [u8; 4])> = None;
		let mut audio_format: Option<AviAudioFormat> = None;

		let mut video_chunks = Vec::new();
		let mut audio_chunks = Vec::new();

		let mut pos = 12u64;
		while pos + 8 <= riff_end {
			reader.seek(SeekFrom::Start(pos))?;
			let Some((fourcc, size)) = read_chunk_header(&mut reader)? else {
				break;
			};
			let data_start = pos + 8;
			let data_end = (data_start + u64::from(size)).min(riff_end);

			if &fourcc == b"LIST" && size >= 4 {
				let mut list_type = [0u8; 4];
				reader.read_exact(&mut list_type)?;
				if &list_type == b"hdrl" {
					parse_avi_hdrl(
						&mut reader,
						data_start + 4,
						data_end,
						&mut avih_us_per_frame,
						&mut avih_width,
						&mut avih_height,
						&mut stream_idx,
						&mut video_stream_idx,
						&mut audio_stream_idx,
						&mut video_fps,
						&mut video_handler,
						&mut video_bih,
						&mut audio_format,
					)?;
				} else if &list_type == b"movi" {
					index_avi_movi(
						&mut reader,
						data_start + 4,
						data_end,
						video_stream_idx.unwrap_or(0),
						audio_stream_idx,
						&mut video_chunks,
						&mut audio_chunks,
					)?;
				}
			}

			// RIFF chunks are word-aligned (padded to even byte boundary).
			pos = data_start + u64::from(size) + u64::from(size & 1);
		}

		if video_chunks.is_empty() {
			return Err(AvError::NoVideoTrack);
		}

		let (bih_w, bih_h, bih_bpp, bih_comp) =
			video_bih.unwrap_or((avih_width, avih_height as i32, 24, video_handler));
		let width = if bih_w > 0 { bih_w } else { avih_width };
		let height = if bih_h != 0 {
			bih_h.unsigned_abs()
		} else {
			avih_height
		};
		let is_mjpeg = matches!(&bih_comp, b"MJPG" | b"mjpg" | b"JPEG" | b"jpeg" | b"dmb1" | b"MJPX")
			|| matches!(&video_handler, b"MJPG" | b"mjpg" | b"JPEG" | b"jpeg");
		let is_uncompressed =
			bih_comp == [0, 0, 0, 0] || &bih_comp == b"DIB " || &video_handler == b"DIB ";

		let (video_codec, codec_label) = if is_mjpeg {
			(AviVideoCodec::Mjpeg, "MJPEG")
		} else if is_uncompressed && matches!(bih_bpp, 24 | 32) && width > 0 && height > 0 {
			admit_dimensions(width, height)?;
			(
				AviVideoCodec::UncompressedRgb {
					width,
					height,
					bit_count: bih_bpp,
					top_down: bih_h < 0,
				},
				"Raw RGB",
			)
		} else {
			// Sniff the first chunk for JPEG SOI (0xFF 0xD8) in case handler
			// wasn't set.
			let (off, sz) = video_chunks[0];
			let mut magic = [0u8; 2];
			if sz >= 2 {
				reader.seek(SeekFrom::Start(off))?;
				if reader.read_exact(&mut magic).is_ok() && magic == [0xff, 0xd8] {
					(AviVideoCodec::Mjpeg, "MJPEG")
				} else {
					return Err(AvError::UnsupportedFormat(format!(
						"unsupported AVI video codec {:?}",
						String::from_utf8_lossy(&bih_comp)
					)));
				}
			} else {
				return Err(AvError::UnsupportedFormat("unsupported AVI video codec".to_string()));
			}
		};

		let fps = video_fps
			.filter(|f| f.is_finite() && *f > 0.0)
			.or_else(|| (avih_us_per_frame > 0).then_some(1_000_000.0 / avih_us_per_frame as f32))
			.unwrap_or(30.0)
			.clamp(1.0, 240.0);

		let duration_secs = Some(video_chunks.len() as f64 / f64::from(fps));

		let (audio_sink, has_audio, audio_codec) = if let Some(af) = audio_format
			&& !audio_chunks.is_empty()
			&& (af.format_tag == 1 || af.format_tag == 3)
			&& af.sample_rate > 0
			&& af.channels > 0
		{
			let sink = open_sink(af.sample_rate, af.channels.min(8), headless);
			(Some(sink), true, Some("PCM".to_string()))
		} else {
			(None, false, None)
		};

		let info = VideoInfo {
			width,
			height,
			fps,
			duration_secs,
			codec: codec_label.to_string(),
			audio_codec,
			has_audio,
			backend: "Portable",
		};

		Ok(Self {
			reader,
			video_codec,
			video_chunks,
			audio_chunks,
			audio_format,
			audio_sink,
			next_video_index: 0,
			next_audio_index: 0,
			info,
		})
	}

	fn decode_frame_at(&mut self, index: usize) -> Result<RgbaFrame> {
		let &(offset, size) = self
			.video_chunks
			.get(index)
			.ok_or_else(|| AvError::Decode("AVI frame index out of range".to_string()))?;
		self.reader.seek(SeekFrom::Start(offset))?;
		let mut buf = vec![0u8; size as usize];
		self.reader.read_exact(&mut buf)?;
		let pts_secs = index as f64 / f64::from(self.info.fps.max(1.0));
		match self.video_codec {
			AviVideoCodec::Mjpeg => decode_jpeg_rgba(&buf, pts_secs),
			AviVideoCodec::UncompressedRgb { width, height, bit_count, top_down } => {
				decode_dib_rgba(&buf, width, height, bit_count, top_down, pts_secs)
			},
		}
	}

	fn next_video_frame(&mut self, play_audio: bool, gain: f32) -> Result<Option<RgbaFrame>> {
		if self.next_video_index >= self.video_chunks.len() {
			return Ok(None);
		}
		let idx = self.next_video_index;
		let frame = self.decode_frame_at(idx)?;
		self.next_video_index += 1;

		if play_audio && !self.audio_chunks.is_empty() {
			let target_audio = ((self.next_video_index * self.audio_chunks.len())
				/ self.video_chunks.len().max(1))
			.min(self.audio_chunks.len());
			while self.next_audio_index < target_audio {
				self.push_audio_chunk(self.next_audio_index, gain);
				self.next_audio_index += 1;
			}
		}
		Ok(Some(frame))
	}

	fn push_audio_chunk(&mut self, idx: usize, gain: f32) {
		let (Some(af), Some(sink)) = (self.audio_format, self.audio_sink.as_mut()) else {
			return;
		};
		let Some(&(offset, size)) = self.audio_chunks.get(idx) else {
			return;
		};
		if self.reader.seek(SeekFrom::Start(offset)).is_err() {
			return;
		}
		let mut raw = vec![0u8; size as usize];
		if self.reader.read_exact(&mut raw).is_err() {
			return;
		}
		let samples: Vec<f32> = match (af.format_tag, af.bits_per_sample) {
			(1, 8) => raw
				.iter()
				.map(|&b| ((f32::from(b) - 128.0) / 128.0) * gain)
				.collect(),
			(1, 16) => raw
				.as_chunks::<2>()
				.0
				.iter()
				.map(|&c| (f32::from(i16::from_le_bytes(c)) / 32_768.0) * gain)
				.collect(),
			(3, 32) => raw
				.as_chunks::<4>()
				.0
				.iter()
				.map(|&c| f32::from_le_bytes(c) * gain)
				.collect(),
			_ => return,
		};
		if !samples.is_empty() {
			let _ = sink.write_f32(&samples);
		}
	}

	fn seek(&mut self, secs: f64) -> Result<Option<RgbaFrame>> {
		if self.video_chunks.is_empty() {
			return Ok(None);
		}
		let target_idx = ((secs.max(0.0) * f64::from(self.info.fps.max(1.0))).round() as usize)
			.min(self.video_chunks.len() - 1);
		let frame = self.decode_frame_at(target_idx)?;
		self.next_video_index = target_idx + 1;
		self.next_audio_index =
			(self.next_video_index * self.audio_chunks.len()) / self.video_chunks.len().max(1);
		Ok(Some(frame))
	}

	fn step_frame(&mut self, delta: i32) -> Result<Option<RgbaFrame>> {
		if self.video_chunks.is_empty() {
			return Ok(None);
		}
		let current_idx = self.next_video_index.saturating_sub(1) as isize;
		let target_idx =
			(current_idx + delta as isize).clamp(0, (self.video_chunks.len() - 1) as isize) as usize;
		let frame = self.decode_frame_at(target_idx)?;
		self.next_video_index = target_idx + 1;
		self.next_audio_index =
			(self.next_video_index * self.audio_chunks.len()) / self.video_chunks.len().max(1);
		Ok(Some(frame))
	}
}

fn read_chunk_header(reader: &mut dyn ReadSeek) -> Result<Option<([u8; 4], u32)>> {
	let mut hdr = [0u8; 8];
	match reader.read_exact(&mut hdr) {
		Ok(()) => Ok(Some((
			[hdr[0], hdr[1], hdr[2], hdr[3]],
			u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]),
		))),
		Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
		Err(err) => Err(AvError::Io(err)),
	}
}

fn parse_avi_hdrl(
	reader: &mut dyn ReadSeek,
	start: u64,
	end: u64,
	us_per_frame: &mut u32,
	width: &mut u32,
	height: &mut u32,
	stream_idx: &mut usize,
	video_stream_idx: &mut Option<usize>,
	audio_stream_idx: &mut Option<usize>,
	video_fps: &mut Option<f32>,
	video_handler: &mut [u8; 4],
	video_bih: &mut Option<(u32, i32, u16, [u8; 4])>,
	audio_format: &mut Option<AviAudioFormat>,
) -> Result<()> {
	let mut pos = start;
	while pos + 8 <= end {
		reader.seek(SeekFrom::Start(pos))?;
		let Some((fourcc, size)) = read_chunk_header(reader)? else {
			break;
		};
		let data_start = pos + 8;
		let data_end = (data_start + u64::from(size)).min(end);
		if &fourcc == b"avih" && size >= 40 {
			let mut avih = [0u8; 40];
			reader.read_exact(&mut avih)?;
			*us_per_frame = u32::from_le_bytes([avih[0], avih[1], avih[2], avih[3]]);
			*width = u32::from_le_bytes([avih[32], avih[33], avih[34], avih[35]]);
			*height = u32::from_le_bytes([avih[36], avih[37], avih[38], avih[39]]);
		} else if &fourcc == b"LIST" && size >= 4 {
			let mut list_type = [0u8; 4];
			reader.read_exact(&mut list_type)?;
			if &list_type == b"strl" {
				parse_avi_strl(
					reader,
					data_start + 4,
					data_end,
					*stream_idx,
					video_stream_idx,
					audio_stream_idx,
					video_fps,
					video_handler,
					video_bih,
					audio_format,
				)?;
				*stream_idx += 1;
			}
		}
		pos = data_start + u64::from(size) + u64::from(size & 1);
	}
	Ok(())
}

fn parse_avi_strl(
	reader: &mut dyn ReadSeek,
	start: u64,
	end: u64,
	current_stream: usize,
	video_stream_idx: &mut Option<usize>,
	audio_stream_idx: &mut Option<usize>,
	video_fps: &mut Option<f32>,
	video_handler: &mut [u8; 4],
	video_bih: &mut Option<(u32, i32, u16, [u8; 4])>,
	audio_format: &mut Option<AviAudioFormat>,
) -> Result<()> {
	let mut kind = [0u8; 4];
	let mut pos = start;
	while pos + 8 <= end {
		reader.seek(SeekFrom::Start(pos))?;
		let Some((fourcc, size)) = read_chunk_header(reader)? else {
			break;
		};
		let data_start = pos + 8;
		if &fourcc == b"strh" && size >= 28 {
			let mut strh = [0u8; 28];
			reader.read_exact(&mut strh)?;
			kind.copy_from_slice(&strh[0..4]);
			let handler = [strh[4], strh[5], strh[6], strh[7]];
			let scale = u32::from_le_bytes([strh[20], strh[21], strh[22], strh[23]]);
			let rate = u32::from_le_bytes([strh[24], strh[25], strh[26], strh[27]]);
			if &kind == b"vids" && video_stream_idx.is_none() {
				*video_stream_idx = Some(current_stream);
				*video_handler = handler;
				if scale > 0 && rate > 0 {
					*video_fps = Some(rate as f32 / scale as f32);
				}
			} else if &kind == b"auds" && audio_stream_idx.is_none() {
				*audio_stream_idx = Some(current_stream);
			}
		} else if &fourcc == b"strf" {
			if &kind == b"vids" && size >= 40 && video_bih.is_none() {
				let mut bih = [0u8; 40];
				reader.read_exact(&mut bih)?;
				let w = u32::from_le_bytes([bih[4], bih[5], bih[6], bih[7]]);
				let h = i32::from_le_bytes([bih[8], bih[9], bih[10], bih[11]]);
				let bpp = u16::from_le_bytes([bih[14], bih[15]]);
				let comp = [bih[16], bih[17], bih[18], bih[19]];
				*video_bih = Some((w, h, bpp, comp));
			} else if &kind == b"auds" && size >= 16 && audio_format.is_none() {
				let mut wf = [0u8; 16];
				reader.read_exact(&mut wf)?;
				*audio_format = Some(AviAudioFormat {
					format_tag:      u16::from_le_bytes([wf[0], wf[1]]),
					channels:        u16::from_le_bytes([wf[2], wf[3]]),
					sample_rate:     u32::from_le_bytes([wf[4], wf[5], wf[6], wf[7]]),
					bits_per_sample: u16::from_le_bytes([wf[14], wf[15]]),
				});
			}
		}
		pos = data_start + u64::from(size) + u64::from(size & 1);
	}
	Ok(())
}

fn index_avi_movi(
	reader: &mut dyn ReadSeek,
	start: u64,
	end: u64,
	video_stream: usize,
	audio_stream: Option<usize>,
	video_chunks: &mut Vec<(u64, u32)>,
	audio_chunks: &mut Vec<(u64, u32)>,
) -> Result<()> {
	let mut pos = start;
	while pos + 8 <= end {
		reader.seek(SeekFrom::Start(pos))?;
		let Some((fourcc, size)) = read_chunk_header(reader)? else {
			break;
		};
		let data_start = pos + 8;
		let data_end = (data_start + u64::from(size)).min(end);
		if &fourcc == b"LIST" && size >= 4 {
			let mut list_type = [0u8; 4];
			reader.read_exact(&mut list_type)?;
			if &list_type == b"rec " {
				index_avi_movi(
					reader,
					data_start + 4,
					data_end,
					video_stream,
					audio_stream,
					video_chunks,
					audio_chunks,
				)?;
			}
		} else if size > 0 && fourcc[0].is_ascii_digit() && fourcc[1].is_ascii_digit() {
			let sid = usize::from(fourcc[0] - b'0') * 10 + usize::from(fourcc[1] - b'0');
			let tag = &fourcc[2..4];
			if sid == video_stream && (tag == b"dc" || tag == b"db") {
				video_chunks.push((data_start, size));
			} else if audio_stream == Some(sid) && tag == b"wb" {
				audio_chunks.push((data_start, size));
			}
		}
		pos = data_start + u64::from(size) + u64::from(size & 1);
	}
	Ok(())
}

// =================================================================================================
// Image & Color Conversion Helpers (JPEG, DIB, YUV → Premul RGBA8)
// =================================================================================================

fn admit_dimensions(width: u32, height: u32) -> Result<()> {
	if width == 0 || height == 0 {
		return Err(AvError::Decode("video frame has zero dimensions".to_string()));
	}
	if width > MAX_VIDEO_DIM
		|| height > MAX_VIDEO_DIM
		|| u64::from(width) * u64::from(height) > MAX_VIDEO_PIXELS
	{
		return Err(AvError::Decode(format!(
			"video frame dimensions {width}x{height} exceed safety limits"
		)));
	}
	Ok(())
}

/// Decodes one MJPEG / JPEG frame to opaque RGBA8 using `zune-jpeg`.
fn decode_jpeg_rgba(bytes: &[u8], pts_secs: f64) -> Result<RgbaFrame> {
	let options = DecoderOptions::default()
		.set_max_width(MAX_VIDEO_DIM as usize)
		.set_max_height(MAX_VIDEO_DIM as usize)
		.jpeg_set_out_colorspace(ColorSpace::RGBA);
	let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
	decoder
		.decode_headers()
		.map_err(|e| AvError::Decode(format!("MJPEG header decode failed: {e}")))?;
	let (w, h) = decoder
		.dimensions()
		.ok_or_else(|| AvError::Decode("MJPEG frame missing dimensions".to_string()))?;
	let width = u32::try_from(w).map_err(|_| AvError::Decode("MJPEG width overflow".to_string()))?;
	let height =
		u32::try_from(h).map_err(|_| AvError::Decode("MJPEG height overflow".to_string()))?;
	admit_dimensions(width, height)?;
	let pixels = decoder
		.decode()
		.map_err(|e| AvError::Decode(format!("MJPEG decode failed: {e}")))?;
	let expected = w * h * 4;
	if pixels.len() < expected {
		return Err(AvError::Decode("MJPEG decoded buffer shorter than dimensions".to_string()));
	}
	Ok(RgbaFrame {
		width,
		height,
		pixels: Arc::from(&pixels[..expected]),
		position: pts_secs.into(),
	})
}

/// Decodes uncompressed 24-bit BGR or 32-bit BGRA AVI DIB rows into top-down
/// opaque RGBA8.
fn decode_dib_rgba(
	bytes: &[u8],
	width: u32,
	height: u32,
	bit_count: u16,
	top_down: bool,
	pts_secs: f64,
) -> Result<RgbaFrame> {
	admit_dimensions(width, height)?;
	let w = width as usize;
	let h = height as usize;
	let bpp = usize::from(bit_count / 8);
	let src_stride = (w * bpp + 3) & !3;
	let mut out = vec![0u8; w * h * 4];
	for y in 0..h {
		let src_y = if top_down { y } else { h - 1 - y };
		let row_start = src_y * src_stride;
		let Some(src_row) = bytes.get(row_start..row_start + w * bpp) else {
			break;
		};
		let dst_row = &mut out[y * w * 4..(y + 1) * w * 4];
		if bpp == 3 {
			for (s, d) in src_row
				.as_chunks::<3>()
				.0
				.iter()
				.zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
			{
				d[0] = s[2];
				d[1] = s[1];
				d[2] = s[0];
				d[3] = 255;
			}
		} else {
			for (s, d) in src_row
				.as_chunks::<4>()
				.0
				.iter()
				.zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
			{
				d[0] = s[2];
				d[1] = s[1];
				d[2] = s[0];
				d[3] = 255;
			}
		}
	}
	Ok(RgbaFrame { width, height, pixels: Arc::from(out), position: pts_secs.into() })
}

/// Chroma subsampling layout for planar YUV conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YuvLayout {
	I400,
	I420,
	I422,
	I444,
}

/// Converts planar YUV (`I400` / `I420` / `I422` / `I444`, 8-bit or 10/12-bit)
/// to opaque RGBA8.
///
/// Uses a fast integer path for 8-bit `I420` BT.709 / BT.601 frames and a
/// general floating-point path for 10/12-bit, BT.2020, Identity (GBR), `I400`,
/// `I422`, and `I444`.
pub fn yuv_planes_to_rgba8(
	width: u32,
	height: u32,
	layout: YuvLayout,
	depth: u8,
	wide: bool,
	matrix: u16,
	full_range: bool,
	y_plane: &[u8],
	y_stride: usize,
	u_plane: &[u8],
	u_stride: usize,
	v_plane: &[u8],
	v_stride: usize,
) -> Result<Vec<u8>> {
	admit_dimensions(width, height)?;
	let w = width as usize;
	let h = height as usize;

	// Fast integer path for standard 8-bit 4:2:0 video (BT.709 / BT.601).
	if !wide && depth == 8 && layout == YuvLayout::I420 && matches!(matrix, 1 | 2 | 5 | 6) {
		return yuv420_8bit_to_rgba8(
			w,
			h,
			1,
			matrix == 1,
			full_range,
			y_plane,
			y_stride,
			u_plane,
			u_stride,
			v_plane,
			v_stride,
		);
	}

	let (sx, sy) = match layout {
		YuvLayout::I400 | YuvLayout::I420 => (1usize, 1usize),
		YuvLayout::I422 => (1, 0),
		YuvLayout::I444 => (0, 0),
	};
	let cw = (w + sx) >> sx;
	let ch = (h + sy) >> sy;

	let sample = |plane: &[u8], stride: usize, x: usize, y: usize| -> f32 {
		if wide {
			let off = y * stride + x * 2;
			if let Some(pair) = plane.get(off..off + 2) {
				f32::from(u16::from_ne_bytes([pair[0], pair[1]]))
			} else {
				0.0
			}
		} else {
			f32::from(plane.get(y * stride + x).copied().unwrap_or(0))
		}
	};

	let depth_clamped = depth.clamp(8, 12);
	let unit = f32::from(1u16 << (depth_clamped - 8));
	let max_val = ((1u32 << depth_clamped) - 1) as f32;
	let (y_bias, y_scale, c_bias, c_scale) = if full_range {
		(0.0, 1.0 / max_val, 128.0 * unit, 1.0 / max_val)
	} else {
		(16.0 * unit, 1.0 / (219.0 * unit), 128.0 * unit, 1.0 / (224.0 * unit))
	};

	// (Kr, Kb) from H.273 matrix coefficients.
	let (kr, kb) = match matrix {
		1 => (0.2126f32, 0.0722f32), // BT.709
		9 | 10 => (0.2627, 0.0593),  // BT.2020
		_ => (0.299, 0.114),         // BT.601 / unspecified
	};
	let kg = 1.0 - kr - kb;
	let r_cr = 2.0 * (1.0 - kr);
	let g_cb = 2.0 * kb * (1.0 - kb) / kg;
	let g_cr = 2.0 * kr * (1.0 - kr) / kg;
	let b_cb = 2.0 * (1.0 - kb);

	let mut out = vec![0u8; w * h * 4];
	for y in 0..h {
		let cy = (y >> sy).min(ch.saturating_sub(1));
		let row_off = y * w * 4;
		for x in 0..w {
			let luma = (sample(y_plane, y_stride, x, y) - y_bias) * y_scale;
			let (r, g, b) = if layout == YuvLayout::I400 {
				(luma, luma, luma)
			} else {
				let cx = (x >> sx).min(cw.saturating_sub(1));
				let u_raw = sample(u_plane, u_stride, cx, cy);
				let v_raw = sample(v_plane, v_stride, cx, cy);
				if matrix == 0 {
					// Identity (GBR).
					((v_raw - y_bias) * y_scale, luma, (u_raw - y_bias) * y_scale)
				} else {
					let cb = (u_raw - c_bias) * c_scale;
					let cr = (v_raw - c_bias) * c_scale;
					(luma + r_cr * cr, luma - g_cb * cb - g_cr * cr, luma + b_cb * cb)
				}
			};
			let px = row_off + x * 4;
			out[px] = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
			out[px + 1] = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
			out[px + 2] = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
			out[px + 3] = 255;
		}
	}
	Ok(out)
}

/// Fixed-point 8-bit YUV420 → RGBA8 converter (Q10 coefficients).
fn yuv420_8bit_to_rgba8(
	w: usize,
	h: usize,
	uv_pixel: usize,
	bt709: bool,
	full_range: bool,
	y_plane: &[u8],
	y_stride: usize,
	u_plane: &[u8],
	u_stride: usize,
	v_plane: &[u8],
	v_stride: usize,
) -> Result<Vec<u8>> {
	let cw = (w.div_ceil(2) - 1) * uv_pixel + 1;
	let ch = h.div_ceil(2);
	if y_stride < w || u_stride < cw || v_stride < cw {
		return Err(AvError::Decode("YUV plane stride smaller than frame width".to_string()));
	}
	if y_plane.len() < (h - 1) * y_stride + w
		|| u_plane.len() < (ch - 1) * u_stride + cw
		|| v_plane.len() < (ch - 1) * v_stride + cw
	{
		return Err(AvError::Decode("YUV plane buffer truncated".to_string()));
	}

	// Q10 fixed-point coefficients.
	let (y_bias, y_mul, r_cr, g_cb, g_cr, b_cb): (i32, i32, i32, i32, i32, i32) =
		match (bt709, full_range) {
			// BT.709 limited: Y in 16..235, Cb/Cr in 16..240
			(true, false) => (16, 1192, 1836, 218, 546, 2163),
			// BT.709 full: Y/Cb/Cr in 0..255
			(true, true) => (0, 1024, 1613, 192, 479, 1900),
			// BT.601 limited: Y in 16..235, Cb/Cr in 16..240
			(false, false) => (16, 1192, 1634, 401, 832, 2066),
			// BT.601 full: Y/Cb/Cr in 0..255
			(false, true) => (0, 1024, 1436, 352, 731, 1815),
		};

	let mut out = vec![0u8; w * h * 4];
	for y in 0..h {
		let y_row = &y_plane[y * y_stride..y * y_stride + w];
		let cy = y >> 1;
		let u_row = &u_plane[cy * u_stride..cy * u_stride + cw];
		let v_row = &v_plane[cy * v_stride..cy * v_stride + cw];
		let dst_row = &mut out[y * w * 4..(y + 1) * w * 4];
		for (x, (&y_sample, dst_px)) in y_row
			.iter()
			.zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
			.enumerate()
		{
			let cx = (x >> 1) * uv_pixel;
			let yv = (i32::from(y_sample) - y_bias) * y_mul;
			let cb = i32::from(u_row[cx]) - 128;
			let cr = i32::from(v_row[cx]) - 128;
			let r = ((yv + r_cr * cr + 512) >> 10).clamp(0, 255) as u8;
			let g = ((yv - g_cb * cb - g_cr * cr + 512) >> 10).clamp(0, 255) as u8;
			let b = ((yv + b_cb * cb + 512) >> 10).clamp(0, 255) as u8;
			*dst_px = [r, g, b, 255];
		}
	}
	Ok(out)
}

fn video_codec_label(codec: VideoCodecId) -> String {
	use symphonia::core::codecs::video::well_known as v;
	match codec {
		v::CODEC_ID_AV1 => "AV1".to_string(),
		v::CODEC_ID_MJPEG => "MJPEG".to_string(),
		v::CODEC_ID_H264 => "H.264".to_string(),
		v::CODEC_ID_HEVC => "HEVC".to_string(),
		v::CODEC_ID_VP9 => "VP9".to_string(),
		v::CODEC_ID_VP8 => "VP8".to_string(),
		v::CODEC_ID_MPEG4 => "MPEG-4".to_string(),
		other => format!("{other}"),
	}
}

fn audio_codec_label(codec: AudioCodecId) -> String {
	match codec {
		audio_id::CODEC_ID_AAC => "AAC".to_string(),
		audio_id::CODEC_ID_OPUS => "Opus".to_string(),
		audio_id::CODEC_ID_VORBIS => "Vorbis".to_string(),
		audio_id::CODEC_ID_FLAC => "FLAC".to_string(),
		audio_id::CODEC_ID_ALAC => "ALAC".to_string(),
		audio_id::CODEC_ID_MP3 => "MP3".to_string(),
		audio_id::CODEC_ID_PCM_S16LE
		| audio_id::CODEC_ID_PCM_S24LE
		| audio_id::CODEC_ID_PCM_S32LE
		| audio_id::CODEC_ID_PCM_F32LE => "PCM".to_string(),
		other => format!("{other}"),
	}
}

#[cfg(test)]
mod tests {
	use std::time::{Duration, Instant};

	use stencil_color::Rgba8;
	use stencil_image::encode_jpeg;
	use stencil_thread::Wake;

	use super::*;
	use crate::{MediaSource, VideoFrame, VideoPlayer};

	/// Synthesizes a minimal valid MJPEG RIFF AVI container in memory from
	/// JPEG-encoded frames.
	fn synth_mjpeg_avi(width: u32, height: u32, fps: u32, jpeg_frames: &[Vec<u8>]) -> Arc<[u8]> {
		let mut movi_body = Vec::new();
		movi_body.extend_from_slice(b"movi");
		for frame in jpeg_frames {
			movi_body.extend_from_slice(b"00dc");
			movi_body.extend_from_slice(&(frame.len() as u32).to_le_bytes());
			movi_body.extend_from_slice(frame);
			if !frame.len().is_multiple_of(2) {
				movi_body.push(0);
			}
		}

		// avih (56 bytes).
		let us_per_frame = 1_000_000u32 / fps.max(1);
		let mut avih = vec![0u8; 56];
		avih[0..4].copy_from_slice(&us_per_frame.to_le_bytes());
		avih[16..20].copy_from_slice(&(jpeg_frames.len() as u32).to_le_bytes());
		avih[24..28].copy_from_slice(&1u32.to_le_bytes()); // dwStreams = 1
		avih[32..36].copy_from_slice(&width.to_le_bytes());
		avih[36..40].copy_from_slice(&height.to_le_bytes());

		// strh (56 bytes) for video stream 0.
		let mut strh = vec![0u8; 56];
		strh[0..4].copy_from_slice(b"vids");
		strh[4..8].copy_from_slice(b"MJPG");
		strh[20..24].copy_from_slice(&1u32.to_le_bytes()); // dwScale
		strh[24..28].copy_from_slice(&fps.max(1).to_le_bytes()); // dwRate
		strh[32..36].copy_from_slice(&(jpeg_frames.len() as u32).to_le_bytes()); // dwLength

		// strf (BITMAPINFOHEADER, 40 bytes).
		let mut strf = vec![0u8; 40];
		strf[0..4].copy_from_slice(&40u32.to_le_bytes());
		strf[4..8].copy_from_slice(&width.to_le_bytes());
		strf[8..12].copy_from_slice(&(height as i32).to_le_bytes());
		strf[12..14].copy_from_slice(&1u16.to_le_bytes()); // planes
		strf[14..16].copy_from_slice(&24u16.to_le_bytes()); // bitCount
		strf[16..20].copy_from_slice(b"MJPG");

		// LIST strl.
		let mut strl_body = Vec::new();
		strl_body.extend_from_slice(b"strl");
		strl_body.extend_from_slice(b"strh");
		strl_body.extend_from_slice(&(strh.len() as u32).to_le_bytes());
		strl_body.extend_from_slice(&strh);
		strl_body.extend_from_slice(b"strf");
		strl_body.extend_from_slice(&(strf.len() as u32).to_le_bytes());
		strl_body.extend_from_slice(&strf);

		// LIST hdrl.
		let mut hdrl_body = Vec::new();
		hdrl_body.extend_from_slice(b"hdrl");
		hdrl_body.extend_from_slice(b"avih");
		hdrl_body.extend_from_slice(&(avih.len() as u32).to_le_bytes());
		hdrl_body.extend_from_slice(&avih);
		hdrl_body.extend_from_slice(b"LIST");
		hdrl_body.extend_from_slice(&(strl_body.len() as u32).to_le_bytes());
		hdrl_body.extend_from_slice(&strl_body);

		// Top-level RIFF AVI container.
		let mut avi = Vec::new();
		avi.extend_from_slice(b"RIFF");
		let riff_size = 4 + 8 + hdrl_body.len() + 8 + movi_body.len();
		avi.extend_from_slice(&(riff_size as u32).to_le_bytes());
		avi.extend_from_slice(b"AVI ");
		avi.extend_from_slice(b"LIST");
		avi.extend_from_slice(&(hdrl_body.len() as u32).to_le_bytes());
		avi.extend_from_slice(&hdrl_body);
		avi.extend_from_slice(b"LIST");
		avi.extend_from_slice(&(movi_body.len() as u32).to_le_bytes());
		avi.extend_from_slice(&movi_body);
		Arc::from(avi)
	}

	fn solid_jpeg(width: u32, height: u32, color: Rgba8) -> Vec<u8> {
		let pixels = vec![color; (width * height) as usize];
		let mut out = Vec::new();
		encode_jpeg(width, height, &pixels, 95, &mut out).unwrap();
		out
	}

	fn wait_for_seq(player: &VideoPlayer, min_seq: u64) -> (u64, VideoFrame) {
		let deadline = Instant::now() + Duration::from_secs(2);
		loop {
			if let Some((seq, frame)) = player.latest_frame()
				&& seq >= min_seq
			{
				return (seq, frame);
			}
			assert!(Instant::now() < deadline, "timed out waiting for video frame seq >= {min_seq}");
			std::thread::sleep(Duration::from_millis(5));
		}
	}

	fn sample_center_rgb(frame: &VideoFrame) -> [u8; 3] {
		match frame {
			VideoFrame::Rgba { width, height, pixels, .. } => {
				let idx = ((*height as usize / 2) * (*width as usize) + (*width as usize / 2)) * 4;
				[pixels[idx], pixels[idx + 1], pixels[idx + 2]]
			},
			#[cfg(target_os = "macos")]
			VideoFrame::External { .. } => panic!("expected Rgba frame from portable backend"),
		}
	}

	#[test]
	fn yuv420_8bit_and_10bit_conversion_matches_bt601_and_bt709() {
		// 2x2 limited-range BT.601 black, white, and red.
		let black = yuv_planes_to_rgba8(
			2,
			2,
			YuvLayout::I420,
			8,
			false,
			6,
			false,
			&[16; 4],
			2,
			&[128],
			1,
			&[128],
			1,
		)
		.unwrap();
		assert_eq!(&black[0..4], &[0, 0, 0, 255]);

		let white = yuv_planes_to_rgba8(
			2,
			2,
			YuvLayout::I420,
			8,
			false,
			6,
			false,
			&[235; 4],
			2,
			&[128],
			1,
			&[128],
			1,
		)
		.unwrap();
		assert_eq!(&white[0..4], &[255, 255, 255, 255]);

		// Studio BT.601 red: Y=81, Cb=90, Cr=240.
		let red = yuv_planes_to_rgba8(
			2,
			2,
			YuvLayout::I420,
			8,
			false,
			6,
			false,
			&[81; 4],
			2,
			&[90],
			1,
			&[240],
			1,
		)
		.unwrap();
		assert!(red[0] >= 250 && red[1] <= 4 && red[2] <= 4 && red[3] == 255, "{:?}", &red[0..4]);

		// Full-range BT.709 neutral gray (Y=128, Cb=128, Cr=128).
		let gray = yuv_planes_to_rgba8(
			2,
			2,
			YuvLayout::I420,
			8,
			false,
			1,
			true,
			&[128; 4],
			2,
			&[128],
			1,
			&[128],
			1,
		)
		.unwrap();
		assert_eq!(&gray[0..4], &[128, 128, 128, 255]);

		// 10-bit limited-range BT.709 black (64/512/512) and white (940/512/512).
		let y_black_10: Vec<u8> = [64u16; 4].into_iter().flat_map(u16::to_ne_bytes).collect();
		let uv_mid_10: Vec<u8> = std::iter::once(512u16).flat_map(u16::to_ne_bytes).collect();
		let black10 = yuv_planes_to_rgba8(
			2,
			2,
			YuvLayout::I420,
			10,
			true,
			1,
			false,
			&y_black_10,
			4,
			&uv_mid_10,
			2,
			&uv_mid_10,
			2,
		)
		.unwrap();
		assert_eq!(&black10[0..4], &[0, 0, 0, 255]);

		let y_white_10: Vec<u8> = [940u16; 4].into_iter().flat_map(u16::to_ne_bytes).collect();
		let white10 = yuv_planes_to_rgba8(
			2,
			2,
			YuvLayout::I420,
			10,
			true,
			1,
			false,
			&y_white_10,
			4,
			&uv_mid_10,
			2,
			&uv_mid_10,
			2,
		)
		.unwrap();
		assert_eq!(&white10[0..4], &[255, 255, 255, 255]);
	}

	#[test]
	fn mjpeg_avi_open_step_seek_play_and_copy_frame() {
		let frames = vec![
			solid_jpeg(16, 16, Rgba8::new(240, 20, 20, 255)), // Frame 0: red
			solid_jpeg(16, 16, Rgba8::new(20, 230, 20, 255)), // Frame 1: green
			solid_jpeg(16, 16, Rgba8::new(20, 20, 240, 255)), // Frame 2: blue
		];
		let avi = synth_mjpeg_avi(16, 16, 30, &frames);
		let (wake_tx, wake_rx) = flume::bounded(8);
		let player = VideoPlayer::open(
			MediaSource::bytes(avi, Some("avi".to_string())),
			true,
			Some(Wake::Channel(wake_tx)),
		)
		.expect("portable AVI player should open");

		// Frame 0 is immediately ready on open while paused.
		let st = player.state();
		assert!(st.ready);
		assert!(!st.playing);
		assert_eq!(st.info.width, 16);
		assert_eq!(st.info.height, 16);
		assert_eq!(st.info.codec, "MJPEG");
		assert_eq!(st.info.backend, "Portable");
		assert!(wake_rx.try_recv().is_ok());

		let (seq0, f0) = player.latest_frame().expect("frame 0 ready");
		assert!(seq0 >= 1);
		let [r, g, b] = sample_center_rgb(&f0);
		assert!(r > 200 && g < 60 && b < 60, "expected red frame 0, got [{r}, {g}, {b}]");

		let copied = player
			.copy_frame_rgba()
			.expect("copy_frame_rgba returns bitmap");
		assert_eq!((copied.width, copied.height), (16, 16));
		let px = copied.pixel(8, 8).0;
		assert!(px[0] > 200 && px[1] < 60 && px[2] < 60 && px[3] == 255);

		// Step forward to Frame 1 (green).
		player.step_frame(1);
		let (seq1, f1) = wait_for_seq(&player, seq0 + 1);
		let [r, g, b] = sample_center_rgb(&f1);
		assert!(g > 190 && r < 60 && b < 60, "expected green frame 1, got [{r}, {g}, {b}]");

		// Step forward to Frame 2 (blue).
		player.step_frame(1);
		let (seq2, f2) = wait_for_seq(&player, seq1 + 1);
		let [r, g, b] = sample_center_rgb(&f2);
		assert!(b > 200 && r < 60 && g < 60, "expected blue frame 2, got [{r}, {g}, {b}]");

		// Step backward to Frame 1 (green).
		player.step_frame(-1);
		let (seq3, f3) = wait_for_seq(&player, seq2 + 1);
		let [r, g, b] = sample_center_rgb(&f3);
		assert!(g > 190 && r < 60 && b < 60, "expected green after step -1, got [{r}, {g}, {b}]");

		// Seek back to 0.0 -> Frame 0 (red).
		player.seek(0.0);
		let (seq4, f4) = wait_for_seq(&player, seq3 + 1);
		let [r, g, b] = sample_center_rgb(&f4);
		assert!(r > 200 && g < 60 && b < 60, "expected red after seek(0.0), got [{r}, {g}, {b}]");

		// Play through to the end (3 frames at 30 fps = ~100 ms).
		player.play();
		let deadline = Instant::now() + Duration::from_secs(2);
		while !player.state().ended {
			assert!(Instant::now() < deadline, "timed out waiting for AVI playback to finish");
			std::thread::sleep(Duration::from_millis(10));
		}
		assert!(!player.state().playing);
		assert!(player.latest_frame().unwrap().0 > seq4);

		// Pause & drop cleanly.
		player.pause();
		drop(player);
	}
}
