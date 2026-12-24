//! Threaded streaming audio player with seek, volume/mute, looping, and
//! variable-rate linear resampling.

use std::{
	sync::Arc,
	thread::JoinHandle,
	time::{Duration, Instant},
};

use parking_lot::Mutex;
use stencil_platform::audio::{AudioSink, open_sink};
use stencil_thread::{Builder, Qos, Wake};
use symphonia::core::{
	codecs::{
		CodecParameters,
		audio::{AudioDecoder, AudioDecoderOptions},
		registry::CodecRegistry,
	},
	errors::Error as SymphoniaError,
	formats::{
		FormatOptions, FormatReader, SeekMode, SeekTo, TrackType, well_known::FORMAT_ID_ISOMP4,
	},
	meta::MetadataOptions,
	units::{Time, TimeBase},
};

use super::{
	make_codec_registry, map_symphonia_error, open_media_source_stream,
	probe::{AudioInfo, inspect_audio_track},
	source_byte_len,
};
use crate::{
	error::{AvError, Result},
	source::MediaSource,
};

/// Minimum allowed playback speed multiplier.
const MIN_RATE: f32 = 0.25;
/// Maximum allowed playback speed multiplier.
const MAX_RATE: f32 = 4.0;
/// Maximum frames discarded after an accurate seek to align to `required_ts`
/// (5 seconds at 48 kHz) so corrupt containers cannot stall seeking.
const MAX_SEEK_PREROLL_FRAMES: u64 = 48_000 * 5;

/// Snapshot of an [`AudioPlayer`]'s current playback state and probed metadata.
#[derive(Clone, Debug)]
pub struct AudioState {
	/// Whether playback is currently active.
	pub playing:       bool,
	/// Current playhead position in seconds.
	pub position_secs: f64,
	/// Total track duration in seconds, if known.
	pub duration_secs: Option<f64>,
	/// Volume gain in `0.0..=1.0`.
	pub volume:        f32,
	/// Whether audio output is muted.
	pub muted:         bool,
	/// Playback rate multiplier in `0.25..=4.0`.
	pub rate:          f32,
	/// Whether playback loops back to the start upon reaching the end.
	pub looping:       bool,
	/// Whether playback reached the end of the track (cleared on seek or
	/// replay).
	pub ended:         bool,
	/// Probed stream parameters and metadata tags.
	pub info:          AudioInfo,
}

/// Control commands sent from [`AudioPlayer`] handles to the playback worker.
enum Command {
	Play,
	Pause,
	Toggle,
	Seek(f64),
	SetVolume(f32),
	SetMuted(bool),
	SetRate(f32),
	SetLooping(bool),
	Stop,
}

/// Native streaming audio player backed by a dedicated [`Qos::User`] worker
/// thread, `symphonia` + `symphonia-opus` decoding, and a platform
/// [`AudioSink`].
///
/// Dropping an [`AudioPlayer`] stops playback cleanly and joins its worker
/// thread.
pub struct AudioPlayer {
	cmd_tx: flume::Sender<Command>,
	state:  Arc<Mutex<AudioState>>,
	worker: Mutex<Option<JoinHandle<()>>>,
}

impl AudioPlayer {
	/// Opens `source`, probes its audio track, initializes the decoder and
	/// output sink, and spawns the background playback worker.
	///
	/// Pass `headless = true` in headless sessions or tests to use a
	/// deterministic silent sink instead of opening OS audio hardware. When
	/// `wake` is provided, [`Wake::wake`] is called whenever playback state or
	/// the playhead advances.
	///
	/// # Errors
	///
	/// Returns an [`AvError`] if `source` cannot be opened, contains no
	/// supported audio track, or the worker thread cannot be spawned.
	pub fn open(source: MediaSource, headless: bool, wake: Option<Wake>) -> Result<Self> {
		let codecs = make_codec_registry();
		let OpenedAudioStream { format, track_id, time_base, decoder, info } =
			open_stream(&source, &codecs)?;

		let initial_state = AudioState {
			playing:       false,
			position_secs: 0.0,
			duration_secs: info.duration_secs,
			volume:        1.0,
			muted:         false,
			rate:          1.0,
			looping:       false,
			ended:         false,
			info:          info.clone(),
		};

		let state = Arc::new(Mutex::new(initial_state));
		let worker_state = Arc::clone(&state);
		let (cmd_tx, cmd_rx) = flume::unbounded();

		let sink = open_sink(info.sample_rate, info.channels, headless);
		let worker_wake = wake.unwrap_or_default();

		let handle = Builder::new("av-audio", Qos::User)
			.spawn(move || {
				let mut worker = AudioWorker {
					source,
					codecs,
					format,
					track_id,
					time_base,
					decoder,
					sink,
					cmd_rx,
					state: worker_state,
					wake: worker_wake,
					sample_rate: info.sample_rate.max(1),
					channels: usize::from(info.channels.max(1)),
					duration_secs: info.duration_secs,
					playing: false,
					volume: 1.0,
					muted: false,
					rate: 1.0,
					looping: false,
					ended: false,
					base_position_secs: 0.0,
					base_sink_frames: 0,
					written_since_flush: 0,
					stream_eof: false,
					skip_decoded_frames: 0,
					decode_scratch: Vec::new(),
					resample_buf: Vec::new(),
					resample_phase: 0.0,
					out_chunk: Vec::new(),
				};
				worker.run();
			})
			.map_err(|err| AvError::Backend(format!("failed to spawn audio thread: {err}")))?;

		Ok(Self { cmd_tx, state, worker: Mutex::new(Some(handle)) })
	}

	/// Starts or resumes playback. If playback had ended, replays from `0.0`.
	pub fn play(&self) {
		let _ = self.cmd_tx.send(Command::Play);
	}

	/// Pauses playback without losing the current playhead position.
	pub fn pause(&self) {
		let _ = self.cmd_tx.send(Command::Pause);
	}

	/// Toggles between playing and paused states.
	pub fn toggle(&self) {
		let _ = self.cmd_tx.send(Command::Toggle);
	}

	/// Seeks to `secs` seconds from the start of the track and flushes buffered
	/// output immediately.
	pub fn seek(&self, secs: f64) {
		let clamped = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
		let _ = self.cmd_tx.send(Command::Seek(clamped));
	}

	/// Sets playback volume, clamped to `0.0..=1.0`.
	pub fn set_volume(&self, volume: f32) {
		let clamped = if volume.is_finite() {
			volume.clamp(0.0, 1.0)
		} else {
			1.0
		};
		self.state.lock().volume = clamped;
		let _ = self.cmd_tx.send(Command::SetVolume(clamped));
	}

	/// Mutes or unmutes audio output.
	pub fn set_muted(&self, muted: bool) {
		self.state.lock().muted = muted;
		let _ = self.cmd_tx.send(Command::SetMuted(muted));
	}

	/// Sets playback speed multiplier, clamped to `0.25..=4.0`.
	pub fn set_rate(&self, rate: f32) {
		let clamped = if rate.is_finite() {
			rate.clamp(MIN_RATE, MAX_RATE)
		} else {
			1.0
		};
		self.state.lock().rate = clamped;
		let _ = self.cmd_tx.send(Command::SetRate(clamped));
	}

	/// Enables or disables seamless looping at end of track.
	pub fn set_looping(&self, looping: bool) {
		self.state.lock().looping = looping;
		let _ = self.cmd_tx.send(Command::SetLooping(looping));
	}

	/// Returns a snapshot of the current playback state.
	pub fn state(&self) -> AudioState {
		self.state.lock().clone()
	}
}

impl Drop for AudioPlayer {
	fn drop(&mut self) {
		let _ = self.cmd_tx.send(Command::Stop);
		let worker = self.worker.lock().take();
		if let Some(handle) = worker {
			let _ = handle.join();
		}
	}
}

/// Decoded track handles returned by [`open_stream`].
struct OpenedAudioStream {
	format:    Box<dyn FormatReader>,
	track_id:  u32,
	time_base: Option<TimeBase>,
	decoder:   Box<dyn AudioDecoder>,
	info:      AudioInfo,
}

/// Opens and probes `source`, creating a [`FormatReader`] and [`AudioDecoder`]
/// for its default audio track.
fn open_stream(source: &MediaSource, codecs: &CodecRegistry) -> Result<OpenedAudioStream> {
	let (mss, hint) = open_media_source_stream(source)?;
	let mut format = symphonia::default::get_probe()
		.probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
		.map_err(map_symphonia_error)?;
	let probed = inspect_audio_track(format.as_mut(), codecs, source_byte_len(source))?;
	let decoder = codecs
		.make_audio_decoder(&probed.codec_params, &AudioDecoderOptions::default())
		.map_err(map_symphonia_error)?;
	Ok(OpenedAudioStream {
		format,
		track_id: probed.track_id,
		time_base: probed.time_base,
		decoder,
		info: probed.info,
	})
}

/// Worker-thread state machine driving decoding, resampling, and sink writes.
struct AudioWorker {
	source:              MediaSource,
	codecs:              CodecRegistry,
	format:              Box<dyn FormatReader>,
	track_id:            u32,
	time_base:           Option<TimeBase>,
	decoder:             Box<dyn AudioDecoder>,
	sink:                Box<dyn AudioSink>,
	cmd_rx:              flume::Receiver<Command>,
	state:               Arc<Mutex<AudioState>>,
	wake:                Wake,
	sample_rate:         u32,
	channels:            usize,
	duration_secs:       Option<f64>,
	playing:             bool,
	volume:              f32,
	muted:               bool,
	rate:                f32,
	looping:             bool,
	ended:               bool,
	base_position_secs:  f64,
	base_sink_frames:    u64,
	written_since_flush: u64,
	stream_eof:          bool,
	skip_decoded_frames: u64,
	decode_scratch:      Vec<f32>,
	resample_buf:        Vec<f32>,
	resample_phase:      f64,
	out_chunk:           Vec<f32>,
}

impl AudioWorker {
	fn run(&mut self) {
		// ~20ms chunks keep pause/seek/stop latency under 20ms while avoiding
		// excessive per-write overhead.
		let chunk_frames = (self.sample_rate as usize / 50).max(128);

		loop {
			if !self.playing {
				let Ok(cmd) = self.cmd_rx.recv() else {
					break;
				};
				if !self.handle_command(cmd) {
					break;
				}
				// Drain any additional commands queued right behind it.
				if !self.drain_commands() {
					break;
				}
				continue;
			}

			if !self.drain_commands() {
				break;
			}
			if !self.playing {
				continue;
			}

			// Ensure enough decoded frames are buffered to emit one ~20ms output
			// chunk at the active playback rate.
			let needed_in_frames = ((chunk_frames as f64 * f64::from(self.rate)).ceil() as usize) + 2;
			while self.buffered_in_frames() < needed_in_frames && !self.stream_eof {
				self.decode_next_packet();
			}

			self.produce_output_chunk(chunk_frames);

			if !self.out_chunk.is_empty() {
				if self.muted {
					self.out_chunk.fill(0.0);
				}
				let out_frames = (self.out_chunk.len() / self.channels) as u64;
				if let Err(err) = self.sink.write_f32(&self.out_chunk) {
					tracing::warn!(%err, "audio sink write failed; pausing playback");
					self.pause_internal();
					continue;
				}
				self.written_since_flush = self.written_since_flush.saturating_add(out_frames);
				self.publish_state();
			} else if self.stream_eof {
				if self.looping {
					self.seek_internal(0.0, false);
					self.publish_state();
				} else if !self.finish_track() {
					break;
				}
			}
		}

		self.sink.flush();
		self.sink.pause();
	}

	/// Drains all currently queued commands without blocking. Returns `false`
	/// when `Command::Stop` is received or the channel disconnects.
	fn drain_commands(&mut self) -> bool {
		loop {
			match self.cmd_rx.try_recv() {
				Ok(cmd) => {
					if !self.handle_command(cmd) {
						return false;
					}
				},
				Err(flume::TryRecvError::Empty) => return true,
				Err(flume::TryRecvError::Disconnected) => return false,
			}
		}
	}

	/// Applies one control command. Returns `false` if the worker should exit.
	fn handle_command(&mut self, cmd: Command) -> bool {
		match cmd {
			Command::Play => self.play_internal(),
			Command::Pause => self.pause_internal(),
			Command::Toggle => {
				if self.playing {
					self.pause_internal();
				} else {
					self.play_internal();
				}
			},
			Command::Seek(secs) => {
				self.seek_internal(secs, true);
				self.publish_state();
			},
			Command::SetVolume(vol) => {
				self.volume = vol.clamp(0.0, 1.0);
				self.apply_sink_gain();
				self.publish_state();
			},
			Command::SetMuted(muted) => {
				self.muted = muted;
				self.apply_sink_gain();
				self.publish_state();
			},
			Command::SetRate(rate) => {
				let clamped = rate.clamp(MIN_RATE, MAX_RATE);
				self.snapshot_playhead();
				self.rate = clamped;
				self.publish_state();
			},
			Command::SetLooping(looping) => {
				self.looping = looping;
				self.publish_state();
			},
			Command::Stop => return false,
		}
		true
	}

	fn play_internal(&mut self) {
		if self.ended {
			self.seek_internal(0.0, true);
		}
		if !self.playing && !self.ended {
			self.playing = true;
			self.apply_sink_gain();
			self.sink.resume();
			self.publish_state();
		}
	}

	fn pause_internal(&mut self) {
		if self.playing {
			self.snapshot_playhead();
			self.playing = false;
			self.sink.pause();
			self.publish_state();
		}
	}

	fn apply_sink_gain(&mut self) {
		let gain = if self.muted { 0.0 } else { self.volume };
		self.sink.set_volume(gain);
	}

	/// Anchors `base_position_secs` to the sink's current `played_frames()` so
	/// subsequent rate changes or pauses preserve exact timeline continuity.
	fn snapshot_playhead(&mut self) {
		let cur_pos = self.current_position_secs();
		self.base_position_secs = cur_pos;
		self.base_sink_frames = self.sink.played_frames();
	}

	/// Computes the live playhead position in seconds from the sink's rendered
	/// frame counter and active playback rate.
	fn current_position_secs(&self) -> f64 {
		let played = self.sink.played_frames();
		let delta_frames = played.saturating_sub(self.base_sink_frames);
		let advanced = (delta_frames as f64 / f64::from(self.sample_rate)) * f64::from(self.rate);
		let pos = (self.base_position_secs + advanced).max(0.0);
		if let Some(dur) = self.duration_secs {
			pos.min(dur)
		} else {
			pos
		}
	}

	/// Publishes the worker-owned playback fields to `self.state` and wakes
	/// listeners.
	///
	/// `volume`, `muted`, `rate` and `looping` are written by the
	/// [`AudioPlayer`] setters before their command is queued; publishing the
	/// worker's copy here would let an older in-flight command revert a newer
	/// setting.
	fn publish_state(&self) {
		let position_secs = self.current_position_secs();
		{
			let mut guard = self.state.lock();
			guard.playing = self.playing;
			guard.position_secs = position_secs;
			guard.duration_secs = self.duration_secs;
			guard.ended = self.ended;
		}
		self.wake.wake();
	}

	fn reopen_stream(&mut self) -> Result<()> {
		let opened = open_stream(&self.source, &self.codecs)?;
		self.format = opened.format;
		self.track_id = opened.track_id;
		self.time_base = opened.time_base;
		self.decoder = opened.decoder;
		self.base_position_secs = 0.0;
		Ok(())
	}

	/// Seeks the demuxer to `secs` seconds, resets the decoder and resampling
	/// state, and optionally flushes the audio sink immediately.
	fn seek_internal(&mut self, secs: f64, flush_sink: bool) {
		let target = if let Some(dur) = self.duration_secs {
			secs.clamp(0.0, dur)
		} else {
			secs.max(0.0)
		};

		// Symphonia 0.6.1 consumes the pending MP4 media atom at EOF. A seek
		// still updates the sample index, but the next packet cannot be read.
		let reopen = self.stream_eof && self.format.format_info().format == FORMAT_ID_ISOMP4;
		if reopen && let Err(err) = self.reopen_stream() {
			tracing::warn!(%err, "cannot reopen audio after end of stream");
			self.ended = true;
			self.pause_internal();
			return;
		}

		if flush_sink {
			self.sink.flush();
			self.base_sink_frames = 0;
			self.written_since_flush = 0;
		} else {
			self.base_sink_frames = self.sink.played_frames();
		}

		self.resample_buf.clear();
		self.resample_phase = 0.0;
		self.stream_eof = false;
		self.ended = false;
		self.skip_decoded_frames = 0;
		if reopen && target == 0.0 {
			return;
		}

		let time = Time::try_from_secs_f64(target).unwrap_or(Time::ZERO);
		let seek_result = self
			.format
			.seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(self.track_id) })
			.or_else(|_| {
				self
					.format
					.seek(SeekMode::Coarse, SeekTo::Time { time, track_id: Some(self.track_id) })
			});

		match seek_result {
			Ok(seeked) => {
				self.decoder.reset();
				if let Some(tb) = self.time_base {
					let actual_secs = tb
						.calc_time(seeked.actual_ts)
						.map_or(target, |t| t.as_secs_f64().max(0.0));
					if seeked.actual_ts < seeked.required_ts {
						let diff_secs = (target - actual_secs).max(0.0);
						let preroll = (diff_secs * f64::from(self.sample_rate)).round() as u64;
						self.skip_decoded_frames = preroll.min(MAX_SEEK_PREROLL_FRAMES);
						self.base_position_secs = target;
					} else {
						self.base_position_secs = actual_secs;
					}
				} else {
					self.base_position_secs = target;
				}
			},
			Err(err) => {
				// Fall back to reopening the stream when rewinding to start on
				// containers that do not support seeking.
				if target <= 0.01 && self.reopen_stream().is_ok() {
					return;
				}
				tracing::debug!(%err, target, "audio seek failed");
				self.base_position_secs = target;
				// The reopened stream stands at its start, not at `target`:
				// playing on from here would play the wrong part.
				if reopen {
					self.stream_eof = true;
					self.ended = true;
					self.pause_internal();
				}
			},
		}
	}

	/// Waits briefly for queued audio to finish playing at EOF while remaining
	/// responsive to incoming commands. Returns `false` if `Command::Stop`
	/// arrived during drain.
	fn finish_track(&mut self) -> bool {
		let deadline = Instant::now() + Duration::from_millis(300);
		while self.sink.played_frames() < self.written_since_flush && Instant::now() < deadline {
			match self.cmd_rx.recv_timeout(Duration::from_millis(10)) {
				Ok(cmd) => {
					let was_eof = self.stream_eof;
					if !self.handle_command(cmd) {
						return false;
					}
					// If a seek, pause, or loop toggle arrived, abort EOF drain.
					if !self.playing || !self.stream_eof || self.looping || !was_eof {
						return true;
					}
				},
				Err(flume::RecvTimeoutError::Timeout) => {
					self.publish_state();
				},
				Err(flume::RecvTimeoutError::Disconnected) => return false,
			}
		}

		let final_pos = self
			.duration_secs
			.unwrap_or_else(|| self.current_position_secs());
		self.base_position_secs = final_pos;
		self.base_sink_frames = self.sink.played_frames();
		self.playing = false;
		self.ended = true;
		self.sink.pause();
		self.publish_state();
		true
	}

	/// Decodes the next audio packet from `self.format` and appends adapted
	/// interleaved `f32` samples into `self.resample_buf`.
	fn decode_next_packet(&mut self) {
		loop {
			let packet = match self.format.next_packet() {
				Ok(Some(packet)) => packet,
				Ok(None) => {
					self.stream_eof = true;
					return;
				},
				Err(SymphoniaError::ResetRequired) => {
					if !self.rebind_decoder_after_reset() {
						self.stream_eof = true;
					}
					return;
				},
				Err(SymphoniaError::IoError(err))
					if err.kind() == std::io::ErrorKind::UnexpectedEof =>
				{
					self.stream_eof = true;
					return;
				},
				Err(err) => {
					tracing::debug!(%err, "audio demux error");
					self.stream_eof = true;
					return;
				},
			};

			if packet.track_id != self.track_id {
				continue;
			}

			let buf = match self.decoder.decode(&packet) {
				Ok(buf) => buf,
				Err(SymphoniaError::DecodeError(msg)) => {
					tracing::debug!(msg, "skipping corrupted audio packet");
					continue;
				},
				Err(SymphoniaError::IoError(_)) => continue,
				Err(SymphoniaError::ResetRequired) => {
					if !self.rebind_decoder_after_reset() {
						self.stream_eof = true;
					}
					return;
				},
				Err(err) => {
					tracing::debug!(%err, "unrecoverable audio decode error");
					self.stream_eof = true;
					return;
				},
			};

			let total_samples = buf.samples_interleaved();
			let src_channels = buf.num_planes().max(1);
			if total_samples == 0 {
				continue;
			}

			self.decode_scratch.resize(total_samples, 0.0);
			buf.copy_to_slice_interleaved(&mut self.decode_scratch);

			let mut start_sample = 0usize;
			if self.skip_decoded_frames > 0 {
				let packet_frames = (total_samples / src_channels) as u64;
				if self.skip_decoded_frames >= packet_frames {
					self.skip_decoded_frames -= packet_frames;
					continue;
				}
				start_sample = (self.skip_decoded_frames as usize) * src_channels;
				self.skip_decoded_frames = 0;
			}

			append_adapted_interleaved(
				&self.decode_scratch[start_sample..],
				src_channels,
				&mut self.resample_buf,
				self.channels,
			);
			return;
		}
	}

	/// Re-selects the audio track and recreates the decoder after a chained Ogg
	/// stream emits `Error::ResetRequired`.
	fn rebind_decoder_after_reset(&mut self) -> bool {
		let Some(track) = self.format.default_track(TrackType::Audio).cloned() else {
			return false;
		};
		let Some(params) = track.codec_params.as_ref().and_then(CodecParameters::audio) else {
			return false;
		};
		let Ok(decoder) = self
			.codecs
			.make_audio_decoder(params, &AudioDecoderOptions::default())
		else {
			return false;
		};
		self.track_id = track.id;
		self.time_base = track.time_base;
		self.decoder = decoder;
		true
	}

	const fn buffered_in_frames(&self) -> usize {
		self.resample_buf.len() / self.channels
	}

	/// Generates up to `max_out_frames` interleaved output frames into
	/// `self.out_chunk`, performing linear resampling when `rate != 1.0`.
	fn produce_output_chunk(&mut self, max_out_frames: usize) {
		self.out_chunk.clear();
		let in_frames = self.buffered_in_frames();
		if in_frames == 0 {
			return;
		}

		// Fast path: unity playback rate without fractional phase offset.
		if (self.rate - 1.0).abs() < 1e-4 && self.resample_phase < 1e-4 {
			let take_frames = in_frames.min(max_out_frames);
			let take_samples = take_frames * self.channels;
			self
				.out_chunk
				.extend_from_slice(&self.resample_buf[..take_samples]);
			self.resample_buf.drain(..take_samples);
			self.resample_phase = 0.0;
			return;
		}

		let step = f64::from(self.rate);
		let mut produced = 0usize;

		while produced < max_out_frames {
			let idx0 = self.resample_phase.floor() as usize;
			let idx1 = idx0 + 1;

			if idx1 < in_frames {
				let frac = (self.resample_phase - idx0 as f64) as f32;
				let base0 = idx0 * self.channels;
				let base1 = idx1 * self.channels;
				for ch in 0..self.channels {
					let s0 = self.resample_buf[base0 + ch];
					let s1 = self.resample_buf[base1 + ch];
					self.out_chunk.push(s0 + (s1 - s0) * frac);
				}
				self.resample_phase += step;
				produced += 1;
			} else if self.stream_eof && idx0 < in_frames {
				let base0 = idx0 * self.channels;
				self
					.out_chunk
					.extend_from_slice(&self.resample_buf[base0..base0 + self.channels]);
				self.resample_phase += step;
				produced += 1;
			} else {
				break;
			}
		}

		if self.stream_eof && self.resample_phase >= in_frames as f64 {
			self.resample_buf.clear();
			self.resample_phase = 0.0;
		} else {
			let drop_frames = (self.resample_phase.floor() as usize).min(in_frames.saturating_sub(1));
			if drop_frames > 0 {
				self.resample_buf.drain(..drop_frames * self.channels);
				self.resample_phase -= drop_frames as f64;
			}
		}
	}
}

/// Appends interleaved `f32` samples from `src` (`src_channels`) into `dst`
/// (`dst_channels`), upmixing or downmixing cleanly if channel counts differ.
fn append_adapted_interleaved(
	src: &[f32],
	src_channels: usize,
	dst: &mut Vec<f32>,
	dst_channels: usize,
) {
	if src_channels == dst_channels {
		dst.extend_from_slice(src);
		return;
	}
	let frames = src.len() / src_channels;
	dst.reserve(frames * dst_channels);
	match (src_channels, dst_channels) {
		(1, 2) => {
			for &s in src {
				dst.push(s);
				dst.push(s);
			}
		},
		(2, 1) => {
			for &[l, r] in src.as_chunks::<2>().0 {
				dst.push(f32::midpoint(l, r));
			}
		},
		_ => {
			let copy_ch = src_channels.min(dst_channels);
			for frame in src.chunks_exact(src_channels) {
				dst.extend_from_slice(&frame[..copy_ch]);
				for _ in copy_ch..dst_channels {
					dst.push(0.0);
				}
			}
		},
	}
}

#[cfg(test)]
mod tests {
	use std::time::{Duration, Instant};

	use stencil_thread::Wake;

	use super::*;
	use crate::audio::test_support::synth_wav_pcm16;

	fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
		let deadline = Instant::now() + timeout;
		while Instant::now() < deadline {
			if pred() {
				return true;
			}
			std::thread::sleep(Duration::from_millis(5));
		}
		pred()
	}

	#[test]
	fn headless_play_pause_seek_controls_and_wake() {
		let wav = synth_wav_pcm16(44_100, 2, 440.0, 0.6, 0.5);
		let source = MediaSource::bytes(wav, Some("wav".to_string()));
		let (wake_tx, wake_rx) = flume::bounded(8);
		let player = AudioPlayer::open(source, true, Some(Wake::Channel(wake_tx)))
			.expect("AudioPlayer::open should succeed");

		let s0 = player.state();
		assert!(!s0.playing);
		assert!(!s0.ended);
		assert_eq!(s0.position_secs, 0.0);
		assert_eq!(s0.info.sample_rate, 44_100);
		assert_eq!(s0.info.channels, 2);

		// Volume / mute / rate clamping.
		player.set_volume(1.8);
		assert_eq!(player.state().volume, 1.0);
		player.set_volume(-0.2);
		assert_eq!(player.state().volume, 0.0);
		player.set_volume(0.75);
		assert_eq!(player.state().volume, 0.75);

		player.set_muted(true);
		assert!(player.state().muted);
		player.set_muted(false);
		assert!(!player.state().muted);

		player.set_rate(10.0);
		assert_eq!(player.state().rate, MAX_RATE);
		player.set_rate(0.1);
		assert_eq!(player.state().rate, MIN_RATE);
		player.set_rate(1.0);

		// Play and verify playhead advances + wake fires.
		player.play();
		assert!(
			wait_until(Duration::from_millis(400), || {
				let st = player.state();
				st.playing && st.position_secs > 0.02
			}),
			"playhead did not advance: {:?}",
			player.state()
		);
		assert!(wake_rx.try_recv().is_ok(), "expected at least one wake notification");

		// Pause and verify playhead freezes.
		player.pause();
		assert!(wait_until(Duration::from_millis(250), || !player.state().playing));
		let paused_pos = player.state().position_secs;
		std::thread::sleep(Duration::from_millis(60));
		assert!(
			(player.state().position_secs - paused_pos).abs() < 0.01,
			"playhead moved while paused"
		);

		// Seek while paused.
		player.seek(0.35);
		assert!(
			wait_until(Duration::from_millis(250), || {
				(player.state().position_secs - 0.35).abs() < 0.05
			}),
			"seek position did not update: {:?}",
			player.state()
		);
		assert!(!player.state().playing);

		// Toggle resumes playback.
		player.toggle();
		assert!(wait_until(Duration::from_millis(250), || player.state().playing));
	}

	#[test]
	fn headless_rate_looping_and_end_of_track() {
		let wav = synth_wav_pcm16(22_050, 1, 330.0, 0.25, 0.5);
		let source = MediaSource::bytes(wav, Some("wav".to_string()));
		let player = AudioPlayer::open(source, true, None).expect("open should succeed");

		// Loop at 2x speed past the 0.25s track duration (~0.125s wall time).
		player.set_rate(2.0);
		player.set_looping(true);
		player.play();

		std::thread::sleep(Duration::from_millis(220));
		let looping_state = player.state();
		assert!(looping_state.playing, "looping player should stay playing");
		assert!(!looping_state.ended, "looping player should not end");

		// Disable looping and let it reach EOF cleanly.
		player.set_looping(false);
		assert!(
			wait_until(Duration::from_millis(800), || {
				let st = player.state();
				st.ended && !st.playing
			}),
			"player did not reach ended state: {:?}",
			player.state()
		);
	}
}
