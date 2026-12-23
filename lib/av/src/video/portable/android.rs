//! Hardware or system software AVC decoding on the portable video worker.
//! Sample opaque Qualcomm and MediaTek surfaces on the GPU; use validated YUV
//! planes elsewhere.

use std::{collections::VecDeque, sync::Arc, time::Duration};

use ndk::{
	media::{
		media_codec::{AsyncNotifyCallback, BufferInfo, MediaCodec, MediaCodecDirection},
		media_format::MediaFormat,
	},
	media_error::MediaError,
};
use symphonia::core::{
	codecs::video::{
		VideoCodecParameters, well_known::extra_data::VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG,
	},
	packet::Packet,
	units::{TimeBase, Timestamp},
};

use super::{
	AvError, FrameRequest, Mutex, Result, RgbaFrame, SymphoniaVideoCodec, SymphoniaVideoStream,
	admit_dimensions, avc, yuv420_8bit_to_rgba8,
};

mod egl;
mod gpu;
mod image;
use image::Reader;

const EOS: u32 = 4; // AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM
const WAIT: Duration = Duration::from_secs(2);

fn error(e: impl std::fmt::Display) -> AvError {
	AvError::Decode(format!("Android AVC: {e}"))
}

fn codec_error(e: MediaError) -> AvError {
	match e {
		MediaError::CodecErrorReclaimed => AvError::CodecErrorReclaimed,
		other => error(other),
	}
}

pub(super) struct Avc {
	pub control:    Arc<avc::Control>,
	pub audio_tb:   Option<TimeBase>,
	pub audio_from: f64,
	pub exhausted:  bool,
	pub resumed:    bool,
	params:         VideoCodecParameters,
	config:         avc::Config,
	decoder:        Option<Decoder>,
	software:       bool,
	mp4:            bool,
	start_at:       Option<Timestamp>,
}

impl Avc {
	pub fn new(
		params: &VideoCodecParameters,
		audio_tb: Option<TimeBase>,
		mp4: bool,
	) -> Result<Self> {
		let config = params
			.extra_data
			.iter()
			.find(|entry| entry.id == VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG)
			.and_then(|entry| avc::Config::parse(&entry.data))
			.ok_or_else(|| error("missing or malformed AVC configuration"))?;
		Ok(Self {
			control: Arc::default(),
			audio_tb,
			audio_from: 0.0,
			exhausted: false,
			resumed: false,
			params: params.clone(),
			config,
			decoder: None,
			software: false,
			mp4,
			start_at: None,
		})
	}

	pub fn decoder(&mut self) -> Result<&mut Decoder> {
		if self.decoder.is_none() {
			self.decoder = Some(self.open_decoder()?);
		}
		Ok(self.decoder.as_mut().unwrap())
	}

	fn open_decoder(&mut self) -> Result<Decoder> {
		loop {
			self.control.check()?;
			let codec = if self.software {
				MediaCodec::from_codec_name("c2.android.avc.decoder")
					.or_else(|| MediaCodec::from_codec_name("OMX.google.h264.decoder"))
			} else {
				MediaCodec::from_decoder_type("video/avc")
			}
			.ok_or_else(|| error("no matching AVC decoder installed"))?;
			let name = match codec.name().map_err(codec_error) {
				Ok(name) => Some(name),
				Err(AvError::CodecErrorReclaimed) => return Err(AvError::CodecErrorReclaimed),
				Err(_) if self.software => None,
				Err(reason) if self.control.fallback(&mut self.software, &reason) => {
					tracing::warn!(%reason, "unknown Android AVC decoder, switching to software");
					continue;
				},
				Err(err) => return Err(err),
			};
			let name = name.as_deref().unwrap_or("unknown");
			let private = !self.software && avc::private_reader(name);
			match Decoder::new(self, codec, private) {
				Err(reason) if private && self.control.fallback(&mut self.software, &reason) => {
					// No packet has been queued yet, so retry without rewinding.
					tracing::warn!(
						codec = %name, %reason, "Android AVC GPU setup failed, switching to software"
					);
				},
				Ok(decoder) => {
					let path = if private { "private-gpu" } else { "yuv-cpu" };
					tracing::info!(
						codec = %name, path, software = self.software,
						width = ?self.params.width, height = ?self.params.height, "Android AVC decoder"
					);
					return Ok(decoder);
				},
				Err(err) => return Err(err),
			}
		}
	}

	pub fn decode_packet(&mut self, packet: &Packet, pts: f64) -> Result<Option<RgbaFrame>> {
		if let Some(ts) = self.start_at {
			if packet.dts < ts {
				return Ok(None);
			}
			if packet.dts != ts || !avc::is_idr(&packet.data, self.config.length_size) {
				return Err(error("demuxer missed AVC keyframe"));
			}
			self.start_at = None;
		}
		self.decoder()?.decode_packet(&packet.data, pts)
	}
}

impl SymphoniaVideoStream {
	pub(super) fn avc(&self) -> Option<&Avc> {
		match &self.video_codec {
			SymphoniaVideoCodec::Avc(avc) => Some(avc),
			_ => None,
		}
	}

	pub(super) fn release_decoder(&mut self) {
		if let SymphoniaVideoCodec::Avc(avc) = &mut self.video_codec {
			avc.decoder = None;
		}
	}

	pub(super) fn decode(&mut self, request: FrameRequest) -> Result<Option<RgbaFrame>> {
		static POSTER: Mutex<()> = Mutex::new(());
		let SymphoniaVideoCodec::Avc(avc) = &mut self.video_codec else {
			return self.decode_once(request);
		};
		avc.resumed = false;
		avc.control
			.set_playback(matches!(request, FrameRequest::Next { after: Some(_), .. }));
		let poster = matches!(request, FrameRequest::Next { after: None, .. });
		let _guard = poster.then(|| POSTER.lock());
		let after = match request {
			FrameRequest::Next { after, .. } => after,
			FrameRequest::Step { delta, current_pts } if delta > 0 => Some(current_pts),
			_ => None,
		};
		let idle = avc.decoder.is_none();
		let play_audio = matches!(request, FrameRequest::Next { play_audio: true, .. });
		let attempt = |stream: &mut Self, retry| {
			if retry {
				stream.release_decoder();
				if poster {
					return stream.rewind_avc(avc::Replay::Seek(0.0), false);
				}
			}
			if (idle || retry)
				&& let Some(last) = after
			{
				let Some(first) = stream.rewind_avc(avc::Replay::Resume(last), play_audio)? else {
					return Ok(None);
				};
				if let FrameRequest::Step { delta, .. } = request
					&& delta > 1
				{
					return Ok(stream
						.step_frame(delta - 1, first.position)?
						.or(Some(first)));
				}
				return Ok(Some(first));
			}
			match request {
				FrameRequest::Next { play_audio, .. } => stream.next_video_frame(play_audio, 1.0),
				_ => stream.decode_once(request),
			}
		};
		let mut result = avc::retry_reclaimed(|retry| attempt(self, retry));
		if let Err(reason) = &result
			&& let SymphoniaVideoCodec::Avc(avc) = &mut self.video_codec
			&& avc.decoder.as_ref().is_some_and(|d| d.output_failed)
			&& avc.control.fallback(&mut avc.software, reason)
		{
			tracing::warn!(%reason, "unreadable Android AVC frame, switching to software decoding");
			result = attempt(self, true);
		}
		if poster || result.is_err() {
			self.release_decoder();
		}
		result
	}

	pub(super) fn rewind_avc(
		&mut self,
		request: avc::Replay,
		play_audio: bool,
	) -> Result<Option<RgbaFrame>> {
		let SymphoniaVideoCodec::Avc(avc) = &mut self.video_codec else {
			return Err(AvError::NoVideoTrack);
		};
		avc.control.check()?;
		avc.decoder = None;
		if avc.exhausted {
			avc::reprobe(&mut self.format)?;
			avc.exhausted = false;
		}
		avc.start_at = avc::seek_idr(
			&mut self.format,
			self.video_track,
			self.video_tb,
			request.target(),
			avc.config.length_size,
			&avc.control,
		)?;
		avc.audio_from = request.target();
		avc.resumed = matches!(request, avc::Replay::Resume(_));
		if let Some(dec) = self.audio_decoder.as_mut() {
			dec.reset();
		}
		if let Some(sink) = self.audio_sink.as_mut() {
			sink.flush();
			if play_audio {
				sink.resume();
			}
		}
		self.frame_index = 0;
		avc::replay_until(request, || self.next_video_frame(play_audio, 1.0))
	}
}

enum Output {
	Format(Option<i32>, Option<i32>),
	Buffer(usize, BufferInfo),
}

pub(super) struct Decoder {
	// Release the codec before its output surface.
	codec:         MediaCodec,
	reader:        Reader,
	output_failed: bool,
	inputs:        flume::Receiver<usize>,
	outputs:       flume::Receiver<Output>,
	errors:        flume::Receiver<MediaError>,
	control:       Arc<avc::Control>,
	length_size:   usize,
	bt709:         bool,
	full_range:    bool,
	finishing:     bool,
	ended:         bool,
	frames:        VecDeque<RgbaFrame>,
	clock:         avc::DisplayClock,
}

impl Decoder {
	fn new(avc: &Avc, codec: MediaCodec, private: bool) -> Result<Self> {
		let params = &avc.params;
		let config = &avc.config;
		let width = u32::from(params.width.unwrap_or_default());
		let height = u32::from(params.height.unwrap_or_default());
		admit_dimensions(width, height)?;
		let mut format = MediaFormat::new();
		format.set_str("mime", "video/avc");
		format.set_i32("width", width as i32);
		format.set_i32("height", height as i32);
		if !config.sps.is_empty() {
			format.set_buffer("csd-0", &config.sps);
		}
		if !config.pps.is_empty() {
			format.set_buffer("csd-1", &config.pps);
		}
		let reader = Reader::new(width, height, private)?;
		let window = reader.window()?;
		// Drop the codec before its surface even if configure or start fails.
		let mut codec = codec;
		let (input, inputs) = flume::unbounded();
		let (output, outputs) = flume::unbounded();
		let changed = output.clone();
		let (failed, errors) = flume::bounded(1);
		codec
			.set_async_notify_callback(Some(AsyncNotifyCallback {
				on_input_available:  Some(Box::new(move |index| {
					let _ = input.send(index);
				})),
				on_output_available: Some(Box::new(move |index, info| {
					let _ = output.send(Output::Buffer(index, *info));
				})),
				on_format_changed:   Some(Box::new(move |format| {
					let _ = changed
						.send(Output::Format(format.i32("color-range"), format.i32("color-standard")));
				})),
				on_error:            Some(Box::new(move |err, _, _| {
					let _ = failed.try_send(err);
				})),
			}))
			.map_err(codec_error)?;
		codec
			.configure(&format, Some(&window), MediaCodecDirection::Decoder)
			.map_err(codec_error)?;
		codec.start().map_err(codec_error)?;
		Ok(Self {
			codec,
			reader,
			output_failed: false,
			inputs,
			outputs,
			errors,
			control: Arc::clone(&avc.control),
			length_size: config.length_size,
			bt709: height >= 720,
			full_range: false,
			finishing: false,
			ended: false,
			frames: VecDeque::new(),
			clock: avc::DisplayClock::new(avc.mp4),
		})
	}

	fn wait<T>(&self, rx: &flume::Receiver<T>, timeout: Duration) -> Result<Option<T>> {
		let start = std::time::Instant::now();
		loop {
			self.control.check()?;
			if let Ok(err) = self.errors.try_recv() {
				return Err(codec_error(err));
			}
			let remaining = timeout.saturating_sub(start.elapsed());
			if remaining.is_zero() {
				return Ok(rx.try_recv().ok());
			}
			match rx.recv_timeout(remaining.min(Duration::from_millis(20))) {
				Ok(value) => return Ok(Some(value)),
				Err(flume::RecvTimeoutError::Timeout) => {},
				Err(err) => return Err(error(err)),
			}
		}
	}

	pub fn decode_packet(&mut self, data: &[u8], pts_secs: f64) -> Result<Option<RgbaFrame>> {
		self.queue(data, (pts_secs * 1e6).round() as u64, 0)?;
		self.clock.submit(pts_secs)?;
		if self.frames.is_empty() {
			self.receive(Duration::ZERO)?;
		}
		Ok(self.frames.pop_front())
	}

	pub fn drain(&mut self) -> Result<Option<RgbaFrame>> {
		if !self.finishing {
			self.queue(&[], 0, EOS)?;
			self.finishing = true;
		}
		while !self.ended && self.frames.is_empty() {
			self.receive(WAIT)?;
		}
		Ok(self.frames.pop_front())
	}

	fn queue(&mut self, data: &[u8], pts: u64, flags: u32) -> Result<()> {
		// An output buffer may need releasing before another input is available.
		let start = std::time::Instant::now();
		loop {
			let input = self.wait(&self.inputs, Duration::from_millis(1));
			if let Some(index) = self.check_output(input)? {
				let Some(buffer) = self.codec.input_buffer(index) else {
					let err = self
						.errors
						.recv_timeout(Duration::from_millis(50))
						.map_or_else(|_| error("input buffer unavailable"), codec_error);
					return self.check_output(Err(err));
				};
				let len = avc::write_sample(data, self.length_size, buffer)
					.ok_or_else(|| error("invalid or oversized AVC sample"))?;
				let queued = self
					.codec
					.queue_input_buffer_by_index(index, 0, len, pts, flags);
				return self.check_output(queued.map_err(codec_error));
			}
			if start.elapsed() >= WAIT {
				return self.check_output(Err(error("decoder stalled waiting for input space")));
			}
			self.receive(Duration::ZERO)?;
		}
	}

	// A PRIVATE surface can fail asynchronously, even while waiting for input.
	fn check_output<T>(&mut self, result: Result<T>) -> Result<T> {
		if result.is_err() && self.reader.is_private() {
			self.output_failed = true;
		}
		result
	}

	fn receive(&mut self, timeout: Duration) -> Result<()> {
		loop {
			let output = self.wait(&self.outputs, timeout);
			match self.check_output(output)? {
				None if timeout.is_zero() => return Ok(()),
				None => return self.check_output(Err(error("decoder stalled draining output"))),
				Some(Output::Format(range, standard)) => {
					self.full_range = range == Some(1);
					if let Some(standard) = standard {
						self.bt709 = standard == 1;
					}
				},
				Some(Output::Buffer(index, info)) => {
					self.ended = info.flags() & EOS != 0;
					let render = info.size() > 0;
					let released = self.codec.release_output_buffer_by_index(index, render);
					self.check_output(released.map_err(codec_error))?;
					if render {
						let position = self.clock.present(info.presentation_time_us() as f64 / 1e6);
						let start = std::time::Instant::now();
						loop {
							match self.reader.frame(position, self.bt709, self.full_range) {
								Ok(Some(frame)) => {
									self.frames.push_back(frame);
									break;
								},
								Ok(None) if start.elapsed() < WAIT => {
									self.control.check()?;
									if let Ok(err) = self.errors.recv_timeout(Duration::from_millis(1)) {
										return self.check_output(Err(codec_error(err)));
									}
								},
								Ok(None) => {
									self.output_failed = true;
									return Err(error("decoder stalled waiting for image"));
								},
								Err(err) => {
									self.output_failed = true;
									return Err(err);
								},
							}
						}
					}
					return Ok(());
				},
			}
		}
	}
}
