//! Hardware or system software AVC decoding on the portable video worker.
//! A YUV image reader exposes the actual row and pixel strides, unlike raw
//! codec output buffers whose chroma layout can be vendor-specific.

use std::{
	collections::VecDeque,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	time::Duration,
};

use ndk::{
	media::{
		image_reader::{AcquireResult, Image, ImageFormat, ImageReader},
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
	units::Timestamp,
};

use super::{
	AvError, FrameRequest, MediaSource, Mutex, Result, RgbaFrame, SeekMode, SeekTo,
	SymphoniaVideoCodec, SymphoniaVideoStream, admit_dimensions, avc, yuv420_8bit_to_rgba8,
};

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
	pub stopping: Arc<AtomicBool>,
	source:       MediaSource,
	params:       VideoCodecParameters,
	decoder:      Option<Decoder>,
	keyframes:    [Option<(f64, Timestamp)>; 2],
}

impl Avc {
	pub fn new(params: &VideoCodecParameters, source: &MediaSource) -> Self {
		Self {
			stopping:  Arc::default(),
			source:    source.clone(),
			params:    params.clone(),
			decoder:   None,
			keyframes: [None; 2],
		}
	}

	pub fn check_running(&self) -> Result<()> {
		if self.stopping.load(Ordering::Relaxed) {
			return Err(error("playback stopped"));
		}
		Ok(())
	}

	pub fn decoder(&mut self) -> Result<&mut Decoder> {
		Ok(match &mut self.decoder {
			Some(decoder) => decoder,
			slot => slot.insert(Decoder::new(&self.params, Arc::clone(&self.stopping))?),
		})
	}

	pub fn decode_packet(&mut self, packet: &Packet, pts: f64) -> Result<Option<RgbaFrame>> {
		if avc::is_idr(&packet.data, self.decoder()?.length_size) {
			self.keyframes = [Some((pts, packet.dts)), self.keyframes[0]];
		}
		self.decoder()?.decode_packet(&packet.data, pts)
	}

	pub fn restart_at(&self, target: f64) -> Timestamp {
		self
			.keyframes
			.iter()
			.flatten()
			.find(|(pts, _)| *pts <= target + 0.000001)
			.map_or(Timestamp::ZERO, |&(_, ts)| ts)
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
		let Some(avc) = self.avc() else {
			return self.decode_once(request);
		};
		let poster = matches!(request, FrameRequest::Next { after: None, .. });
		let _guard = poster.then(|| POSTER.lock());
		let after = match request {
			FrameRequest::Next { after, .. } => after,
			FrameRequest::Step { delta, current_pts } if delta > 0 => Some(current_pts),
			_ => None,
		};
		let idle = avc.decoder.is_none();
		let restart = after.map_or(Timestamp::ZERO, |last| avc.restart_at(last));
		let result = avc::retry_reclaimed(|retry| {
			if retry {
				self.release_decoder();
				if poster {
					return self.rewind_avc(Timestamp::ZERO, 0.0);
				}
			}
			if (idle || retry)
				&& let Some(last) = after
				&& let Some(first) = self.rewind_avc(restart, last)?
				&& first.pts_secs > last
			{
				if let FrameRequest::Step { delta, .. } = request
					&& delta > 1
				{
					return Ok(self.step_frame(delta - 1, first.pts_secs)?.or(Some(first)));
				}
				return Ok(Some(first));
			}
			self.decode_once(request)
		});
		if poster || result.is_err() {
			self.release_decoder();
		}
		result
	}

	pub(super) fn rewind_avc(&mut self, ts: Timestamp, target: f64) -> Result<Option<RgbaFrame>> {
		let SymphoniaVideoCodec::Avc(avc) = &mut self.video_codec else {
			return Err(AvError::NoVideoTrack);
		};
		avc.check_running()?;
		avc.decoder = None;
		if ts == Timestamp::ZERO
			|| !self
				.format
				.seek(SeekMode::Coarse, SeekTo::Timestamp { ts, track_id: self.video_track })
				.is_ok_and(|pos| pos.actual_ts == ts)
		{
			self.format = Self::open_format(&avc.source)?;
		}
		if let Some(dec) = self.audio_decoder.as_mut() {
			dec.reset();
		}
		if let Some(sink) = self.audio_sink.as_mut() {
			sink.flush();
		}
		self.frame_index = 0;
		avc::replay_until(target, || self.next_video_frame(false, 0.0))
	}
}

enum Output {
	Format(Option<i32>, Option<i32>),
	Buffer(usize, BufferInfo),
}

pub(super) struct Decoder {
	// Release the codec before its output surface.
	codec:       MediaCodec,
	reader:      ImageReader,
	ready:       flume::Receiver<()>,
	inputs:      flume::Receiver<usize>,
	outputs:     flume::Receiver<Output>,
	errors:      flume::Receiver<MediaError>,
	stopping:    Arc<AtomicBool>,
	length_size: usize,
	bt709:       bool,
	full_range:  bool,
	finishing:   bool,
	ended:       bool,
	frames:      VecDeque<RgbaFrame>,
}

impl Decoder {
	fn new(params: &VideoCodecParameters, stopping: Arc<AtomicBool>) -> Result<Self> {
		let width = u32::from(params.width.unwrap_or_default());
		let height = u32::from(params.height.unwrap_or_default());
		admit_dimensions(width, height)?;
		let config = params
			.extra_data
			.iter()
			.find(|entry| entry.id == VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG)
			.and_then(|entry| avc::Config::parse(&entry.data))
			.ok_or_else(|| error("missing or malformed AVC configuration"))?;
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
		let mut reader = ImageReader::new(width as i32, height as i32, ImageFormat::YUV_420_888, 2)
			.map_err(error)?;
		let (tx, ready) = flume::bounded(1);
		reader
			.set_image_listener(Box::new(move |_: &ImageReader| {
				let _ = tx.try_send(());
			}))
			.map_err(error)?;
		let window = reader.window().map_err(error)?;
		let mut codec = MediaCodec::from_decoder_type("video/avc")
			.ok_or_else(|| error("no AVC decoder installed"))?;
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
			ready,
			inputs,
			outputs,
			errors,
			stopping,
			length_size: config.length_size,
			bt709: height >= 720,
			full_range: false,
			finishing: false,
			ended: false,
			frames: VecDeque::new(),
		})
	}

	fn wait<T>(&self, rx: &flume::Receiver<T>, timeout: Duration) -> Result<Option<T>> {
		let start = std::time::Instant::now();
		loop {
			if self.stopping.load(Ordering::Relaxed) {
				return Err(error("playback stopped"));
			}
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
			if let Some(index) = self.wait(&self.inputs, Duration::from_millis(1))? {
				let buffer = self.codec.input_buffer(index).ok_or_else(|| {
					self
						.errors
						.recv_timeout(Duration::from_millis(50))
						.map_or_else(|_| error("input buffer unavailable"), codec_error)
				})?;
				let len = avc::write_sample(data, self.length_size, buffer)
					.ok_or_else(|| error("invalid or oversized AVC sample"))?;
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
						self
							.wait(&self.ready, WAIT)?
							.ok_or_else(|| error("decoder stalled waiting for image"))?;
						let AcquireResult::Image(image) =
							self.reader.acquire_next_image().map_err(error)?
						else {
							return Err(error("decoder output image unavailable"));
						};
						let pts = info.presentation_time_us() as f64 / 1e6;
						self
							.frames
							.push_back(frame(&image, pts, self.bt709, self.full_range)?);
					}
					return Ok(());
				},
			}
		}
	}
}

fn frame(image: &Image, pts_secs: f64, bt709: bool, full: bool) -> Result<RgbaFrame> {
	let crop = image.crop_rect().map_err(error)?;
	let width = (crop.right - crop.left) as u32;
	let height = (crop.bottom - crop.top) as u32;
	admit_dimensions(width, height)?;
	let uv_pixel = image.plane_pixel_stride(1).map_err(error)? as usize;
	let origin = (crop.left as usize, crop.top as usize);
	let (y, ys) = plane(image, 0, origin, 1, 1)?;
	let (u, us) = plane(image, 1, origin, 2, uv_pixel)?;
	let (v, vs) = plane(image, 2, origin, 2, uv_pixel)?;
	let pixels = yuv420_8bit_to_rgba8(
		width as usize,
		height as usize,
		uv_pixel,
		bt709,
		full,
		y,
		ys,
		u,
		us,
		v,
		vs,
	)?;
	Ok(RgbaFrame { width, height, pixels: pixels.into(), pts_secs })
}

/// Plane `index` of `image` from the crop's `origin` (`sub`: its chroma
/// subsampling, `pixel`: bytes between its samples), and its row stride.
fn plane(
	image: &Image,
	index: i32,
	(left, top): (usize, usize),
	sub: usize,
	pixel: usize,
) -> Result<(&[u8], usize)> {
	let stride = image.plane_row_stride(index).map_err(error)? as usize;
	let start = (top / sub) * stride + (left / sub) * pixel;
	let bytes = image
		.plane_data(index)
		.map_err(error)?
		.get(start..)
		.ok_or_else(|| error("invalid crop"))?;
	Ok((bytes, stride))
}
