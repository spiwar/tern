//! Hardware or system software AVC decoding on the portable video worker.
//! A YUV image reader exposes the actual row and pixel strides, unlike raw
//! codec output buffers whose chroma layout can be vendor-specific.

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

mod image;
mod mp4;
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
	pub resumed:    bool,
	pub exhausted:  bool,
	params:         VideoCodecParameters,
	config:         avc::Config,
	decoder:        Option<Decoder>,
	software:       bool,
	mp4:            Option<mp4::Extractor>,
	start_at:       Option<Timestamp>,
}

impl Avc {
	pub fn new(params: &VideoCodecParameters, audio_tb: Option<TimeBase>) -> Result<Self> {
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
			mp4: None,
			start_at: None,
		})
	}

	pub fn open_mp4(
		&mut self,
		file: Result<std::fs::File>,
		video_id: u32,
		audio_id: Option<u32>,
		format: Box<dyn symphonia::core::formats::FormatReader>,
	) -> Option<Box<dyn symphonia::core::formats::FormatReader>> {
		let mut mp4 = match file.and_then(|file| mp4::Extractor::open(file, video_id)) {
			Ok(mp4) => mp4,
			Err(err) => {
				tracing::debug!(%err, "native MP4 demux unavailable; using Symphonia");
				return Some(format);
			},
		};
		if let Some(id) = audio_id
			&& mp4.open_audio(id, format)
		{
			self.audio_tb = TimeBase::try_from_recip(1_000_000);
		}
		self.mp4 = Some(mp4);
		None
	}

	fn decoder(&mut self) -> Result<(&mut Decoder, Option<&mut mp4::Extractor>)> {
		let decoder = match &mut self.decoder {
			Some(decoder) => decoder,
			slot => slot.insert(Decoder::new(
				&self.params,
				&self.config,
				Arc::clone(&self.control),
				self.software,
			)?),
		};
		Ok((decoder, self.mp4.as_mut()))
	}

	pub fn drain(&mut self) -> Result<Option<RgbaFrame>> {
		self.exhausted = true;
		self.decoder()?.0.drain()
	}

	pub fn next_mp4(&mut self, play_audio: bool) -> Result<Demux> {
		self.control.check()?;
		let audio_from = self.audio_from;
		let (decoder, mp4) = self.decoder()?;
		let mp4 = mp4.ok_or(AvError::NoVideoTrack)?;
		loop {
			decoder.control.check()?;
			let current = mp4.current();
			if play_audio
				&& let Some(packet) =
					mp4.separate_audio(current.map(|(_, pts)| pts), audio_from, &decoder.control)?
			{
				return Ok(Demux::Audio(packet));
			}
			let Some((video, pts)) = current else {
				return decoder.drain().map(Demux::Frame);
			};
			if video {
				let frame = decoder.decode_packet(Input::Mp4(mp4), pts.max(0) as u64)?;
				mp4.advance();
				if frame.is_some() {
					return Ok(Demux::Frame(frame));
				}
			} else {
				let packet = if play_audio { mp4.audio(pts) } else { None };
				mp4.advance();
				if let Some(packet) = packet {
					return Ok(Demux::Audio(packet));
				}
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
		self
			.decoder()?
			.0
			.decode_packet(Input::Sized(&packet.data), (pts * 1e6).round() as u64)
	}
}

pub(super) enum Demux {
	Frame(Option<RgbaFrame>),
	Audio(Packet),
}

enum Input<'a> {
	Sized(&'a [u8]),
	Mp4(&'a mut mp4::Extractor),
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
		avc.control.begin_request(request);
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
			&& !avc.software
			&& avc.decoder.as_ref().is_some_and(|d| d.invalid_image)
		{
			tracing::warn!(%reason, "unreadable Android AVC frame, switching to software decoding");
			avc.software = true;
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
		avc.control.check()?;
		if let Some(mp4) = &mut avc.mp4 {
			let start = request.seek_from();
			mp4.seek(start)?;
			if start > 0.0
				&& let Some(earlier) = request.previous_preroll(|| mp4.current().map(|(_, pts)| pts))
			{
				avc.control.check()?;
				mp4.seek(earlier)?;
			}
		} else {
			if avc.exhausted {
				avc::reprobe(&mut self.format)?;
				avc.exhausted = false;
			}
			avc.start_at = avc::seek_idr(
				&mut self.format,
				self.video_track,
				self.video_tb,
				request.seek_from(),
				avc.config.length_size,
				&avc.control,
			)?;
		}
		avc.control.check()?;
		avc.audio_from = request.target();
		avc.resumed = matches!(request, avc::Replay::Resume(_));
		if let Some(dec) = self.audio_decoder.as_mut() {
			dec.reset();
		}
		if let Some(sink) = self.audio_sink.as_mut() {
			sink.flush();
			if play_audio {
				avc.control.check()?;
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

struct Decoder {
	// Release the codec before its output surface.
	codec:         MediaCodec,
	reader:        Reader,
	invalid_image: bool,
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
	fn new(
		params: &VideoCodecParameters,
		config: &avc::Config,
		control: Arc<avc::Control>,
		software: bool,
	) -> Result<Self> {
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
		let reader = Reader::new(width, height)?;
		let window = reader.window()?;
		let mut codec = if software {
			MediaCodec::from_codec_name("c2.android.avc.decoder")
				.or_else(|| MediaCodec::from_codec_name("OMX.google.h264.decoder"))
		} else {
			MediaCodec::from_decoder_type("video/avc")
		}
		.ok_or_else(|| error("no matching AVC decoder installed"))?;
		tracing::info!(codec = ?codec.name(), width, height, software, "Android AVC decoder");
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
			invalid_image: false,
			inputs,
			outputs,
			errors,
			control,
			length_size: config.length_size,
			bt709: height >= 720,
			full_range: false,
			finishing: false,
			ended: false,
			frames: VecDeque::new(),
			clock: avc::DisplayClock::default(),
		})
	}

	fn wait<T>(&self, rx: &flume::Receiver<T>, timeout: Duration) -> Result<Option<T>> {
		let start = std::time::Instant::now();
		loop {
			self.control.check()?;
			if let Ok(err) = self.errors.try_recv() {
				return Err(codec_error(err));
			}
			if let Ok(value) = rx.try_recv() {
				return Ok(Some(value));
			}
			let remaining = timeout.saturating_sub(start.elapsed());
			if remaining.is_zero() {
				return Ok(None);
			}
			if let Ok(result) = flume::Selector::new()
				.recv(rx, |value| value.map_err(error))
				.recv(&self.errors, |err| Err(err.map_or_else(error, codec_error)))
				.wait_timeout(remaining.min(Duration::from_millis(20)))
			{
				return result.map(Some);
			}
		}
	}

	fn decode_packet(&mut self, input: Input<'_>, pts: u64) -> Result<Option<RgbaFrame>> {
		self.queue(input, pts, 0)?;
		if self.frames.is_empty() {
			self.receive(Duration::ZERO)?;
		}
		Ok(self.frames.pop_front())
	}

	pub fn drain(&mut self) -> Result<Option<RgbaFrame>> {
		if !self.finishing {
			self.queue(Input::Sized(&[]), 0, EOS)?;
			self.finishing = true;
		}
		while !self.ended && self.frames.is_empty() {
			self.receive(WAIT)?;
		}
		Ok(self.frames.pop_front())
	}

	fn queue(&mut self, input: Input<'_>, pts: u64, flags: u32) -> Result<()> {
		// An output buffer may need releasing before another input is available.
		let start = std::time::Instant::now();
		loop {
			if let Some(index) = self.wait(&self.inputs, Duration::from_millis(1))? {
				let buffer = self.codec.input_buffer(index).ok_or_else(|| {
					self
						.errors
						.recv_timeout(Duration::from_millis(50))
						.map_or_else(|_| error("input buffer unavailable"), codec_error)
				})?;
				let len = match input {
					Input::Sized(data) => avc::write_sample(data, self.length_size, buffer)
						.ok_or_else(|| error("invalid or oversized AVC sample"))?,
					Input::Mp4(mp4) => mp4.read(buffer)?,
				};
				return self
					.codec
					.queue_input_buffer_by_index(index, 0, len, pts, flags)
					.map_err(codec_error);
			}
			if start.elapsed() >= WAIT {
				return Err(error("decoder stalled waiting for input space"));
			}
			self.receive(Duration::ZERO)?;
		}
	}

	fn receive(&mut self, timeout: Duration) -> Result<()> {
		loop {
			match self.wait(&self.outputs, timeout)? {
				None if timeout.is_zero() => return Ok(()),
				None => return Err(error("decoder stalled draining output")),
				Some(Output::Format(range, standard)) => {
					self.full_range = range == Some(1);
					if let Some(standard) = standard {
						self.bt709 = standard == 1;
					}
				},
				Some(Output::Buffer(index, info)) => {
					self.ended = info.flags() & EOS != 0;
					let render = info.size() > 0;
					self
						.codec
						.release_output_buffer_by_index(index, render)
						.map_err(codec_error)?;
					if render {
						let position = self.clock.present(info.presentation_time_us());
						let start = std::time::Instant::now();
						loop {
							let remaining = WAIT.saturating_sub(start.elapsed());
							if remaining.is_zero() || self.wait(&self.reader.ready, remaining)?.is_none() {
								return Err(error("decoder stalled waiting for image"));
							}
							match self.reader.frame(position, self.bt709, self.full_range) {
								Ok(Some(frame)) => {
									self.frames.push_back(frame);
									break;
								},
								Ok(None) => {},
								Err(err) => {
									self.invalid_image = true;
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
