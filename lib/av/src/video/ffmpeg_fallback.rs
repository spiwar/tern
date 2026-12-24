//! Optional ABI-safe runtime fallback to `ffprobe` / `ffmpeg` on `PATH`.
//!
//! Only attempted when both OS-native (`AVFoundation` / Media Foundation) and
//! pure-Rust portable (AV1 / MJPEG / AVI) backends cannot decode a container or
//! codec — for example H.264/HEVC/VP9 on Linux or VP9 `.webm`/`.mkv` on macOS.

use std::{
	io,
	path::{Path, PathBuf},
	process::{ExitStatus, Stdio},
	sync::{
		Arc,
		atomic::{AtomicU32, Ordering},
	},
	thread::JoinHandle,
	time::{Duration, Instant},
};

use parking_lot::Mutex;
use stencil_image::Bitmap;
use stencil_os::block_on;
use stencil_platform::audio::open_sink;
use stencil_thread::{Builder, Qos, Wake};
use tokio::{
	io::AsyncReadExt as _,
	process::{Child, ChildStdout, Command},
};

use super::{
	VideoBackend, VideoFrame, VideoInfo, VideoState, materialize_path, notify_wake,
	premul_rgba_bytes_to_bitmap,
};
use crate::{AvError, MediaSource, Result};

/// Maximum frame dimension accepted from `ffprobe`.
const MAX_VIDEO_DIM: u32 = 8192;
/// Maximum total pixels per frame accepted from `ffprobe`.
const MAX_VIDEO_PIXELS: u64 = 7680 * 4320;

#[cfg(any(target_os = "android", all(test, unix)))]
pub(super) fn available_on_path(path: &std::ffi::OsStr) -> bool {
	["ffprobe", "ffmpeg"]
		.into_iter()
		.all(|program| stencil_os::path::which(program, path, Some(Path::new("."))).is_some())
}

/// Probed metadata from `ffprobe`.
#[derive(Clone, Debug)]
struct ProbedStream {
	info:        VideoInfo,
	sample_rate: u32,
	channels:    u16,
}

/// Decoded RGBA8 frame held in shared state.
struct RgbaFrame {
	width:    u32,
	height:   u32,
	pixels:   Arc<[u8]>,
	pts_secs: f64,
}

/// Shared state synchronized between [`FfmpegVideoBackend`] and its worker
/// thread.
struct SharedState {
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

/// Commands sent to the `FFmpeg` controller thread.
enum Cmd {
	Play,
	Pause,
	Seek(f64),
	StepFrame(i32),
	SetVolume(f32),
	SetMuted(bool),
	SetRate(f32),
	SetLooping(bool),
}

enum Event {
	Command(Cmd),
	Frame(Arc<[u8]>),
	Eof,
}

/// Optional `ffmpeg` / `ffprobe` runtime fallback video backend.
pub struct FfmpegVideoBackend {
	// Closing these channels wakes both an in-flight seek and the playback
	// loop. Shutdown must not queue behind commands or join on the UI thread.
	_shutdown: flume::Sender<()>,
	cmd_tx:    flume::Sender<Cmd>,
	shared:    Arc<Mutex<SharedState>>,
}

impl FfmpegVideoBackend {
	/// Probes `source` via `ffprobe`, grabs frame 0 via `ffmpeg`, and starts the
	/// controller thread.
	pub fn open(source: &MediaSource, headless: bool, wake: Option<Wake>) -> Result<Self> {
		let (path, temp_file) = materialize_path(source)?;
		let (shutdown, stopping) = flume::bounded(0);
		let probed = probe_with_ffprobe(&path, &stopping)?;
		let first_frame = grab_single_frame(&path, 0.0, &probed.info, &stopping)?;

		let shared = Arc::new(Mutex::new(SharedState {
			playing:       false,
			position_secs: 0.0,
			duration_secs: probed.info.duration_secs,
			volume:        1.0,
			muted:         headless,
			rate:          1.0,
			looping:       false,
			ended:         false,
			ready:         true,
			info:          probed.info.clone(),
			frame_seq:     1,
			latest_frame:  Some(first_frame),
		}));

		let (cmd_tx, cmd_rx) = flume::unbounded::<Cmd>();
		let shared_worker = Arc::clone(&shared);
		Builder::new("av-ffmpeg-video", Qos::User)
			.spawn(move || {
				run_worker(path, probed, headless, shared_worker, wake, cmd_rx, stopping);
				// Keep the materialized source until the last child has been
				// reaped.
				drop(temp_file);
			})
			.map_err(|err| AvError::Backend(format!("failed to spawn FFmpeg video thread: {err}")))?;

		Ok(Self { _shutdown: shutdown, cmd_tx, shared })
	}
}

impl VideoBackend for FfmpegVideoBackend {
	fn play(&self) {
		let _ = self.cmd_tx.send(Cmd::Play);
	}

	fn pause(&self) {
		let _ = self.cmd_tx.send(Cmd::Pause);
	}

	fn seek(&self, secs: f64) {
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
			pts_secs: frame.pts_secs,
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

/// All process waits run on the opener or controller, never on the owner of
/// the player. A partial setup, interrupted read or failed reader launch must
/// still terminate and reap the child.
struct Decoder(Child);

impl Decoder {
	fn spawn(command: &mut Command) -> io::Result<(Self, ChildStdout)> {
		let mut child = Self(block_on(async {
			command
				.stdin(Stdio::null())
				.stdout(Stdio::piped())
				.stderr(Stdio::null())
				.spawn()
		})?);
		let stdout = child
			.0
			.stdout
			.take()
			.ok_or_else(|| io::Error::other("missing media output pipe"))?;
		Ok((child, stdout))
	}

	/// Read and wait together under the same cancellation policy. EOF alone
	/// doesn't guarantee the decoder has exited, or vice versa.
	fn capture(
		command: &mut Command,
		limit: usize,
		stopping: &flume::Receiver<()>,
	) -> io::Result<(ExitStatus, Vec<u8>)> {
		let (mut child, stdout) = Self::spawn(command)?;
		let mut bytes = Vec::new();
		let status = block_on(async {
			tokio::select! {
				biased;
				_ = stopping.recv_async() => Err(io::ErrorKind::Interrupted.into()),
				() = tokio::time::sleep(Duration::from_secs(30)) => Err(io::ErrorKind::TimedOut.into()),
				result = async {
					stdout.take(limit as u64 + 1).read_to_end(&mut bytes).await?;
					if bytes.len() > limit {
						return Err(io::Error::other("media output exceeded limit"));
					}
					child.0.wait().await
				} => result,
			}
		})?;
		Ok((status, bytes))
	}
}

impl Drop for Decoder {
	fn drop(&mut self) {
		if !matches!(self.0.try_wait(), Ok(Some(_))) {
			let _ = self.0.start_kill();
			let _ = block_on(self.0.wait());
		}
	}
}

fn ffmpeg(path: &Path, start_secs: f64) -> Command {
	let mut command = Command::new("ffmpeg");
	command
		.args(["-v", "error", "-nostdin", "-ss"])
		.arg(format!("{:.3}", start_secs.max(0.0)))
		.arg("-i")
		.arg(path);
	command
}

fn frame_bytes(info: &VideoInfo) -> Result<usize> {
	(info.width as usize)
		.checked_mul(info.height as usize)
		.and_then(|n| n.checked_mul(4))
		.ok_or_else(|| AvError::Decode("video frame byte size overflow".to_string()))
}

/// The controller reads the video pipe directly. The pipe itself provides
/// backpressure, without a second thread blocked sending a decoded frame.
struct ActivePipes {
	_video: Decoder,
	stdout: ChildStdout,
	frame:  Vec<u8>,
	filled: usize,
	_audio: Option<AudioPipe>,
}

impl ActivePipes {
	fn spawn(
		path: &Path,
		start_secs: f64,
		probed: &ProbedStream,
		headless: bool,
		audio_gain_bits: Arc<AtomicU32>,
		rate: f32,
	) -> Result<Self> {
		let size = frame_bytes(&probed.info)?;
		let (video, stdout) = Decoder::spawn(
			ffmpeg(path, start_secs).args(["-an", "-f", "rawvideo", "-pix_fmt", "rgba", "-"]),
		)
		.map_err(|err| AvError::Backend(format!("failed to spawn ffmpeg video pipe: {err}")))?;

		let audio = if !headless && probed.info.has_audio && (rate - 1.0).abs() < 0.05 {
			AudioPipe::spawn(path, start_secs, probed, audio_gain_bits).ok()
		} else {
			None
		};
		Ok(Self { _video: video, stdout, frame: vec![0; size], filled: 0, _audio: audio })
	}

	fn next(&mut self, commands: &flume::Receiver<Cmd>) -> Option<Event> {
		block_on(async {
			tokio::select! {
				biased;
				cmd = commands.recv_async() => cmd.ok().map(Event::Command),
				frame = self.read_frame() => Some(frame),
			}
		})
	}

	async fn read_frame(&mut self) -> Event {
		// A volume or loop command can arrive mid-frame. `read` is
		// cancellation safe; retain the bytes already consumed.
		while self.filled < self.frame.len() {
			match self.stdout.read(&mut self.frame[self.filled..]).await {
				Ok(0) | Err(_) => return Event::Eof,
				Ok(n) => self.filled += n,
			}
		}
		self.filled = 0;
		Event::Frame(Arc::from(self.frame.as_slice()))
	}
}

/// The device's blocking writes stay on a dedicated thread.
struct AudioPipe {
	stop:   flume::Sender<()>,
	child:  Option<Decoder>,
	reader: Option<JoinHandle<()>>,
}

impl AudioPipe {
	fn spawn(
		path: &Path,
		start_secs: f64,
		probed: &ProbedStream,
		gain_bits: Arc<AtomicU32>,
	) -> io::Result<Self> {
		let sr = probed.sample_rate.max(8_000);
		let ch = probed.channels.clamp(1, 2);
		let (child, mut stdout) = Decoder::spawn(
			ffmpeg(path, start_secs)
				.args(["-vn", "-f", "f32le", "-ac"])
				.arg(ch.to_string())
				.arg("-ar")
				.arg(sr.to_string())
				.arg("-"),
		)?;
		let (stop, stopped) = flume::bounded(1);
		let reader = Builder::new("av-ffmpeg-aread", Qos::User).spawn(move || {
			let mut sink = open_sink(sr, ch, false);
			let mut raw = [0u8; 4096];
			let mut samples = Vec::with_capacity(1024);
			block_on(async {
				loop {
					let n = tokio::select! {
						biased;
						_ = stopped.recv_async() => break,
						read = stdout.read(&mut raw) => match read {
							Ok(0) | Err(_) => break,
							Ok(n) => n,
						},
					};
					let gain = f32::from_bits(gain_bits.load(Ordering::Relaxed));
					samples.clear();
					for c in raw[..n].as_chunks::<4>().0 {
						samples.push(f32::from_le_bytes(*c) * gain);
					}
					if !samples.is_empty() && sink.write_f32(&samples).is_err() {
						break;
					}
				}
			});
			// Closing the sink discards queued samples; don't synchronously
			// flush an output device that is about to be closed.
		})?;
		Ok(Self { stop, child: Some(child), reader: Some(reader) })
	}
}

impl Drop for AudioPipe {
	fn drop(&mut self) {
		let _ = self.stop.try_send(());
		drop(self.child.take());
		if let Some(reader) = self.reader.take() {
			let _ = reader.join();
		}
	}
}

/// Controller worker driving `ffmpeg` pipes, frame pacing, seeking, and
/// stepping.
fn run_worker(
	path: PathBuf,
	probed: ProbedStream,
	headless: bool,
	shared: Arc<Mutex<SharedState>>,
	wake: Option<Wake>,
	cmd_rx: flume::Receiver<Cmd>,
	stopping: flume::Receiver<()>,
) {
	notify_wake(wake.as_ref());

	let mut volume = 1.0f32;
	let mut muted = headless;
	let mut rate = 1.0f32;
	let mut looping = false;
	let mut position_secs = 0.0f64;
	let mut pipes: Option<ActivePipes> = None;
	let mut stream_start_pts = 0.0f64;
	let mut stream_frame_idx = 0u64;
	let mut wall_origin = Instant::now();
	let audio_gain_bits = Arc::new(AtomicU32::new(if muted {
		0.0f32.to_bits()
	} else {
		1.0f32.to_bits()
	}));

	let frame_dur_secs = 1.0 / f64::from(probed.info.fps.max(1.0));
	let mut pending_cmd: Option<Cmd> = None;

	while !stopping.is_disconnected() {
		let event = if let Some(cmd) = pending_cmd.take() {
			Event::Command(cmd)
		} else if let Some(p) = pipes.as_mut() {
			let Some(event) = p.next(&cmd_rx) else { break };
			event
		} else {
			let Ok(cmd) = cmd_rx.recv() else { break };
			Event::Command(cmd)
		};

		match event {
			Event::Command(cmd) => match cmd {
				Cmd::Play => {
					if shared.lock().ended {
						position_secs = 0.0;
					}
					drop(pipes.take());
					match ActivePipes::spawn(
						&path,
						position_secs,
						&probed,
						headless,
						Arc::clone(&audio_gain_bits),
						rate,
					) {
						Ok(p) => {
							pipes = Some(p);
							stream_start_pts = position_secs;
							stream_frame_idx = 0;
							wall_origin = Instant::now();
							let mut s = shared.lock();
							s.playing = true;
							s.ended = false;
							drop(s);
							notify_wake(wake.as_ref());
						},
						Err(err) => {
							tracing::debug!(%err, "failed to start ffmpeg playback");
							shared.lock().playing = false;
							notify_wake(wake.as_ref());
						},
					}
				},
				Cmd::Pause => {
					drop(pipes.take());
					shared.lock().playing = false;
					notify_wake(wake.as_ref());
				},
				Cmd::Seek(secs) => {
					let target = probed
						.info
						.duration_secs
						.map_or_else(|| secs.max(0.0), |dur| secs.clamp(0.0, dur));
					let was_playing = pipes.is_some();
					drop(pipes.take());
					position_secs = target;
					let frame = grab_single_frame(&path, target, &probed.info, &stopping);
					if stopping.is_disconnected() {
						break;
					}
					if let Ok(frame) = frame {
						publish_frame(&shared, frame, wake.as_ref());
					} else {
						shared.lock().position_secs = target;
						notify_wake(wake.as_ref());
					}
					shared.lock().ended = false;
					if was_playing {
						if let Ok(p) = ActivePipes::spawn(
							&path,
							target,
							&probed,
							headless,
							Arc::clone(&audio_gain_bits),
							rate,
						) {
							pipes = Some(p);
							stream_start_pts = target;
							stream_frame_idx = 0;
							wall_origin = Instant::now();
						} else {
							shared.lock().playing = false;
						}
					}
				},
				Cmd::StepFrame(delta) => {
					if pipes.take().is_some() {
						shared.lock().playing = false;
					}
					let raw_target = (position_secs + f64::from(delta) * frame_dur_secs).max(0.0);
					let target = probed
						.info
						.duration_secs
						.map_or(raw_target, |dur| raw_target.min(dur));
					position_secs = target;
					let frame = grab_single_frame(&path, target, &probed.info, &stopping);
					if stopping.is_disconnected() {
						break;
					}
					if let Ok(frame) = frame {
						shared.lock().ended = false;
						publish_frame(&shared, frame, wake.as_ref());
					}
				},
				Cmd::SetVolume(v) => {
					volume = v;
					let g = if muted { 0.0 } else { volume };
					audio_gain_bits.store(g.to_bits(), Ordering::Relaxed);
					shared.lock().volume = v;
					notify_wake(wake.as_ref());
				},
				Cmd::SetMuted(m) => {
					muted = headless || m;
					let g = if muted { 0.0 } else { volume };
					audio_gain_bits.store(g.to_bits(), Ordering::Relaxed);
					shared.lock().muted = muted;
					notify_wake(wake.as_ref());
				},
				Cmd::SetRate(r) => {
					rate = r;
					shared.lock().rate = r;
					if pipes.take().is_some() {
						if let Ok(p) = ActivePipes::spawn(
							&path,
							position_secs,
							&probed,
							headless,
							Arc::clone(&audio_gain_bits),
							rate,
						) {
							pipes = Some(p);
							stream_start_pts = position_secs;
							stream_frame_idx = 0;
							wall_origin = Instant::now();
						} else {
							shared.lock().playing = false;
						}
					}
					notify_wake(wake.as_ref());
				},
				Cmd::SetLooping(enabled) => {
					looping = enabled;
					shared.lock().looping = enabled;
				},
			},
			Event::Frame(pixels) => {
				let pts_secs = stream_start_pts + (stream_frame_idx as f64) * frame_dur_secs;
				let target_wall = ((pts_secs - stream_start_pts) / f64::from(rate)).max(0.0);
				let elapsed = wall_origin.elapsed().as_secs_f64();
				if target_wall > elapsed {
					let wait = Duration::from_secs_f64((target_wall - elapsed).min(0.25));
					match cmd_rx.recv_timeout(wait) {
						Ok(early) => {
							pending_cmd = Some(early);
							if matches!(pending_cmd, Some(Cmd::Pause | Cmd::Seek(_) | Cmd::StepFrame(_))) {
								continue;
							}
						},
						Err(flume::RecvTimeoutError::Disconnected) => break,
						Err(flume::RecvTimeoutError::Timeout) => {},
					}
				}
				stream_frame_idx += 1;
				position_secs = pts_secs;
				publish_frame(
					&shared,
					RgbaFrame { width: probed.info.width, height: probed.info.height, pixels, pts_secs },
					wake.as_ref(),
				);
			},
			Event::Eof => {
				drop(pipes.take());
				if stopping.is_disconnected() {
					break;
				}
				// A seek to the end can yield no frames. Restart from zero
				// once, but don't respawn forever if that also yields nothing.
				if looping && (stream_frame_idx != 0 || stream_start_pts > 0.0) {
					position_secs = 0.0;
					if let Ok(p) = ActivePipes::spawn(
						&path,
						0.0,
						&probed,
						headless,
						Arc::clone(&audio_gain_bits),
						rate,
					) {
						pipes = Some(p);
						stream_start_pts = 0.0;
						stream_frame_idx = 0;
						wall_origin = Instant::now();
					} else {
						shared.lock().playing = false;
						notify_wake(wake.as_ref());
					}
				} else {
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
		}
	}
}

fn publish_frame(shared: &Arc<Mutex<SharedState>>, frame: RgbaFrame, wake: Option<&Wake>) {
	let mut s = shared.lock();
	s.position_secs = frame.pts_secs;
	s.frame_seq = s.frame_seq.saturating_add(1);
	s.latest_frame = Some(frame);
	drop(s);
	notify_wake(wake);
}

/// Probes stream dimensions, FPS, duration, and codecs via `ffprobe` on `PATH`.
fn probe_with_ffprobe(path: &Path, stopping: &flume::Receiver<()>) -> Result<ProbedStream> {
	let mut command = Command::new("ffprobe");
	command
		.args([
			"-v",
			"error",
			"-show_entries",
			"format=duration:stream=codec_type,codec_name,width,height,avg_frame_rate,r_frame_rate,\
			 sample_rate,channels",
			"-of",
			"default=noprint_wrappers=0",
		])
		.arg(path);
	let (status, output) = Decoder::capture(&mut command, 4 << 20, stopping)
		.map_err(|err| AvError::Backend(format!("ffprobe unavailable: {err}")))?;

	if !status.success() {
		return Err(AvError::Backend("ffprobe failed to inspect media".to_string()));
	}

	let text = String::from_utf8_lossy(&output);
	let mut in_stream = false;
	let mut in_format = false;

	let mut cur_type = String::new();
	let mut cur_codec = String::new();
	let mut cur_w = 0u32;
	let mut cur_h = 0u32;
	let mut cur_avg_fps = 0.0f32;
	let mut cur_r_fps = 0.0f32;
	let mut cur_sr = 0u32;
	let mut cur_ch = 0u16;

	let mut video_found = false;
	let mut width = 0u32;
	let mut height = 0u32;
	let mut fps = 30.0f32;
	let mut video_codec = String::new();
	let mut has_audio = false;
	let mut audio_codec = None;
	let mut sample_rate = 48_000u32;
	let mut channels = 2u16;
	let mut duration_secs = None;

	for raw_line in text.lines() {
		let line = raw_line.trim();
		match line {
			"[STREAM]" => {
				in_stream = true;
				cur_type.clear();
				cur_codec.clear();
				cur_w = 0;
				cur_h = 0;
				cur_avg_fps = 0.0;
				cur_r_fps = 0.0;
				cur_sr = 0;
				cur_ch = 0;
			},
			"[/STREAM]" => {
				in_stream = false;
				if cur_type == "video" && !video_found && cur_w > 0 && cur_h > 0 {
					video_found = true;
					width = cur_w;
					height = cur_h;
					fps = if cur_avg_fps > 0.0 {
						cur_avg_fps
					} else if cur_r_fps > 0.0 {
						cur_r_fps
					} else {
						30.0
					}
					.clamp(1.0, 240.0);
					video_codec = format_ffmpeg_codec(&cur_codec);
				} else if cur_type == "audio" && !has_audio {
					has_audio = true;
					audio_codec = (!cur_codec.is_empty()).then(|| format_ffmpeg_codec(&cur_codec));
					if cur_sr > 0 {
						sample_rate = cur_sr;
					}
					if cur_ch > 0 {
						channels = cur_ch;
					}
				}
			},
			"[FORMAT]" => in_format = true,
			"[/FORMAT]" => in_format = false,
			_ => {
				let Some((key, val)) = line.split_once('=') else {
					continue;
				};
				if in_stream {
					match key {
						"codec_type" => cur_type = val.to_string(),
						"codec_name" => cur_codec = val.to_string(),
						"width" => cur_w = val.parse().unwrap_or(0),
						"height" => cur_h = val.parse().unwrap_or(0),
						"avg_frame_rate" => cur_avg_fps = parse_rational_fps(val),
						"r_frame_rate" => cur_r_fps = parse_rational_fps(val),
						"sample_rate" => cur_sr = val.parse().unwrap_or(0),
						"channels" => cur_ch = val.parse().unwrap_or(0),
						_ => {},
					}
				} else if in_format
					&& key == "duration"
					&& let Ok(d) = val.parse::<f64>()
					&& d.is_finite()
					&& d > 0.0
				{
					duration_secs = Some(d);
				}
			},
		}
	}

	if !video_found {
		return Err(AvError::NoVideoTrack);
	}
	if width > MAX_VIDEO_DIM
		|| height > MAX_VIDEO_DIM
		|| u64::from(width) * u64::from(height) > MAX_VIDEO_PIXELS
	{
		return Err(AvError::Decode(format!(
			"FFmpeg video dimensions {width}x{height} exceed safety limits"
		)));
	}

	Ok(ProbedStream {
		info: VideoInfo {
			width,
			height,
			fps,
			duration_secs,
			codec: video_codec,
			audio_codec,
			has_audio,
			backend: "FFmpeg",
		},
		sample_rate,
		channels,
	})
}

/// Decodes a single RGBA8 frame at `pts_secs` by invoking `ffmpeg -frames:v 1`.
fn grab_single_frame(
	path: &Path,
	pts_secs: f64,
	info: &VideoInfo,
	stopping: &flume::Receiver<()>,
) -> Result<RgbaFrame> {
	let expected = frame_bytes(info)?;
	let (status, output) = Decoder::capture(
		ffmpeg(path, pts_secs).args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "-"]),
		expected,
		stopping,
	)
	.map_err(|err| AvError::Backend(format!("ffmpeg unavailable: {err}")))?;

	if !status.success() || output.len() != expected {
		return Err(AvError::Decode("ffmpeg failed to decode video frame".to_string()));
	}
	Ok(RgbaFrame { width: info.width, height: info.height, pixels: Arc::from(output), pts_secs })
}

fn parse_rational_fps(s: &str) -> f32 {
	if let Some((num, den)) = s.split_once('/') {
		let n: f32 = num.parse().unwrap_or(0.0);
		let d: f32 = den.parse().unwrap_or(0.0);
		if n > 0.0 && d > 0.0 {
			return n / d;
		}
	}
	s.parse::<f32>().unwrap_or(0.0)
}

fn format_ffmpeg_codec(name: &str) -> String {
	match name.to_ascii_lowercase().as_str() {
		"h264" => "H.264".to_string(),
		"hevc" | "h265" => "HEVC".to_string(),
		"vp9" => "VP9".to_string(),
		"vp8" => "VP8".to_string(),
		"av1" => "AV1".to_string(),
		"mjpeg" => "MJPEG".to_string(),
		"mpeg4" => "MPEG-4".to_string(),
		"prores" => "ProRes".to_string(),
		"aac" => "AAC".to_string(),
		"opus" => "Opus".to_string(),
		"vorbis" => "Vorbis".to_string(),
		"mp3" => "MP3".to_string(),
		"flac" => "FLAC".to_string(),
		"alac" => "ALAC".to_string(),
		s if s.starts_with("pcm_") => "PCM".to_string(),
		other => other.to_ascii_uppercase(),
	}
}

#[cfg(all(test, unix))]
mod tests {
	use super::*;

	const TIMEOUT: Duration = Duration::from_secs(3);

	#[test]
	fn fallback_requires_both_executables() {
		let dir = std::env::temp_dir().join(format!("stencil-av-tools-{}", std::process::id()));
		std::fs::create_dir(&dir).unwrap();
		let exe = std::env::current_exe().unwrap();
		let path = dir.as_os_str();
		assert!(!available_on_path(path));
		std::os::unix::fs::symlink(&exe, dir.join("ffprobe")).unwrap();
		assert!(!available_on_path(path));
		std::os::unix::fs::symlink(&exe, dir.join("ffmpeg")).unwrap();
		assert!(available_on_path(path));
		std::fs::remove_file(dir.join("ffprobe")).unwrap();
		assert!(!available_on_path(path));
		std::fs::remove_dir_all(dir).unwrap();
	}

	#[test]
	fn closing_does_not_wait_for_the_controller() {
		for program in ["ffprobe", "ffmpeg"] {
			if std::process::Command::new(program)
				.arg("-version")
				.stdout(Stdio::null())
				.stderr(Stdio::null())
				.status()
				.is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
			{
				return;
			}
		}

		// Hold the controller inside its wake callback until after drop returns.
		let (entered, busy) = flume::bounded(1);
		let (release, gate) = flume::bounded::<()>(0);
		let wake = Wake::new(move || {
			let _ = entered.try_send(());
			let _ = gate.recv_timeout(Duration::from_secs(10));
		});
		let source = MediaSource::bytes(&b"P6\n2 2\n255\nabcdefghijkl"[..], Some("ppm".into()));
		let player = FfmpegVideoBackend::open(&source, true, Some(wake)).unwrap();
		busy.recv_timeout(TIMEOUT).unwrap();
		let (closed, done) = flume::bounded(1);
		let closer = Builder::new("av-test-close", Qos::User)
			.spawn(move || {
				drop(player);
				let _ = closed.send(());
			})
			.unwrap();
		let result = done.recv_timeout(TIMEOUT);
		drop(release);
		closer.join().unwrap();
		result.expect("closing waited for the video controller");
	}

	#[test]
	fn closing_interrupts_a_partial_frame_read() {
		// The decoder writes an incomplete frame, then holds the pipe open.
		let (child, mut stdout) =
			Decoder::spawn(Command::new("sh").args(["-c", "printf x; exec sleep 30"])).unwrap();
		let mut frame = vec![0; 4];
		block_on(stdout.read_exact(&mut frame[..1])).unwrap();
		let mut pipes = ActivePipes { _video: child, stdout, frame, filled: 1, _audio: None };
		let (commands, rx) = flume::unbounded();
		let (finished, done) = flume::bounded(1);
		let reader = Builder::new("av-test-video", Qos::User)
			.spawn(move || {
				let closed = pipes.next(&rx).is_none();
				drop(pipes);
				let _ = finished.send(closed);
			})
			.unwrap();
		drop(commands);
		assert!(done.recv_timeout(TIMEOUT).unwrap());
		reader.join().unwrap();
	}

	#[test]
	fn truncated_tail_is_not_a_frame() {
		let (child, stdout) =
			Decoder::spawn(Command::new("sh").args(["-c", "printf abcdef"])).unwrap();
		let mut pipes =
			ActivePipes { _video: child, stdout, frame: vec![0; 4], filled: 0, _audio: None };
		let (_commands, rx) = flume::unbounded();
		assert!(matches!(pipes.next(&rx), Some(Event::Frame(pixels)) if &*pixels == b"abcd"));
		assert!(matches!(pipes.next(&rx), Some(Event::Eof)));
	}
}
