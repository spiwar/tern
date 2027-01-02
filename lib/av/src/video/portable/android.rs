//! Hardware or system software AVC decoding on the portable video worker.
//! Sample opaque vendor surfaces on the GPU; use validated YUV planes
//! elsewhere.

use std::{
	cell::{Cell, RefCell},
	collections::VecDeque,
	rc::Rc,
	time::Duration,
};

use ndk::{
	media::{
		media_codec::{AsyncNotifyCallback, BufferInfo, MediaCodec, MediaCodecDirection},
		media_format::MediaFormat,
	},
	media_error::MediaError,
};
use symphonia::core::codecs::video::{
	VideoCodecParameters, well_known::extra_data::VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG,
};

use super::{AvError, Result, RgbaFrame, admit_dimensions, avc, yuv420_8bit_to_rgba8};

mod egl;
mod gpu;
mod image;
use image::Reader;

const EOS: u32 = 4; // AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM
const WAIT: Duration = Duration::from_secs(2);
const MAX_STARTUP_RETRIES: usize = 1;

fn error(e: impl std::fmt::Display) -> AvError {
	AvError::Decode(format!("Android AVC: {e}"))
}

struct OpenError {
	error:     AvError,
	reclaimed: bool,
}

impl OpenError {
	fn codec(e: MediaError) -> Self {
		Self { error: error(e), reclaimed: matches!(e, MediaError::CodecErrorReclaimed) }
	}
}

impl From<AvError> for OpenError {
	fn from(error: AvError) -> Self {
		Self { error, reclaimed: false }
	}
}

fn open_software(
	width: u32,
	height: u32,
	config: &avc::Config,
	gpu_cache: &mut Option<Rc<RefCell<gpu::Gpu>>>,
) -> Result<Session> {
	let mut retried = false;
	loop {
		match Session::open(width, height, config, true, gpu_cache) {
			Ok(session) => return Ok(session),
			Err(err) if err.reclaimed && !retried => {
				retried = true;
				tracing::warn!(error = %err.error, "Android AVC software decoder reclaimed, retrying");
			},
			Err(err) => return Err(err.error),
		}
	}
}

fn open_with_fallback(
	width: u32,
	height: u32,
	config: &avc::Config,
	gpu_cache: &mut Option<Rc<RefCell<gpu::Gpu>>>,
) -> Result<(Session, bool)> {
	match Session::open(width, height, config, false, gpu_cache) {
		Ok(session) => return Ok((session, false)),
		Err(err) => {
			tracing::warn!(
				error = %err.error,
				"Android AVC hardware decoder unavailable, switching to software"
			);
		},
	}
	Ok((open_software(width, height, config, gpu_cache)?, true))
}

struct Parked {
	config: avc::Config,
	data:   Box<[u8]>,
	pts:    u64,
}

pub(super) struct Decoder {
	width:           u32,
	height:          u32,
	config:          avc::Config,
	software:        bool,
	initial:         avc::Initial,
	session:         Option<Session>,
	override_config: Option<avc::Config>,
	parked:          Option<Box<Parked>>,
	gpu_cache:       Option<Rc<RefCell<gpu::Gpu>>>,
}

impl Decoder {
	pub fn new(params: &VideoCodecParameters) -> Result<Self> {
		let width = u32::from(params.width.unwrap_or_default());
		let height = u32::from(params.height.unwrap_or_default());
		admit_dimensions(width, height)?;
		let config = params
			.extra_data
			.iter()
			.find(|entry| entry.id == VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG)
			.and_then(|entry| avc::Config::parse(&entry.data))
			.ok_or_else(|| error("missing or malformed AVC configuration"))?;
		let mut decoder = Self {
			width,
			height,
			config,
			software: false,
			initial: avc::Initial::new(),
			session: None,
			override_config: None,
			parked: None,
			gpu_cache: None,
		};
		decoder.open_session()?;
		Ok(decoder)
	}

	pub fn reset(&mut self) -> Result<()> {
		self.initial = avc::Initial::new();
		self.parked = None;
		self.open_session()
	}

	pub(super) fn length_size(&self) -> usize {
		self.config.length_size
	}

	fn open_session(&mut self) -> Result<()> {
		self.session = None;
		let (session, software) = if self.software {
			(open_software(self.width, self.height, &self.config, &mut self.gpu_cache)?, true)
		} else {
			open_with_fallback(self.width, self.height, &self.config, &mut self.gpu_cache)?
		};
		self.software = software;
		if software {
			self.gpu_cache = None;
		}
		self.override_config = None;
		self.session = Some(session);
		Ok(())
	}

	fn dimensions(&self, config: &avc::Config) -> Result<(u32, u32)> {
		match config.active_dimensions() {
			Some((width, height)) => {
				admit_dimensions(width, height)?;
				Ok((width, height))
			},
			None => Ok((self.width, self.height)),
		}
	}

	// Some PRIVATE surfaces keep the first SPS's allocation across crop
	// changes.
	fn replacement(&self, data: &[u8]) -> Option<avc::Config> {
		let session = self.session.as_ref()?;
		if !session.reader.is_private() {
			return None;
		}
		let crops = session.crops.as_ref()?;
		let base = self.override_config.as_ref().unwrap_or(&self.config);
		base.replacement_tracked(data, crops)
	}

	pub fn decode_packet(&mut self, data: Box<[u8]>, pts_secs: f64) -> Result<Option<RgbaFrame>> {
		let pts = (pts_secs * 1e6).round() as u64;
		if let Some(config) = self.replacement(&data) {
			self.dimensions(&config)?;
			self.parked = Some(Box::new(Parked { config, data, pts }));
			return self.resume_pending();
		}
		self.submit(&data, pts)
	}

	fn submit(&mut self, data: &[u8], pts: u64) -> Result<Option<RgbaFrame>> {
		self.initial.push(data, pts);
		let result = self
			.session_mut()
			.and_then(|session| session.decode_packet(data, pts));
		match result {
			Ok(frame) => Ok(self.remember_frame(frame)),
			Err(err) if self.can_recover() || self.can_retry_software() => {
				let frame = self.recover_software(&err)?;
				Ok(self.remember_frame(frame))
			},
			Err(err) => Err(err),
		}
	}

	pub(super) fn resume_pending(&mut self) -> Result<Option<RgbaFrame>> {
		let Some(parked) = self.parked.take() else {
			return Ok(None);
		};
		let drained = match self.session.as_mut() {
			Some(session) => session.drain(),
			None => Ok(None),
		};
		match drained {
			Ok(Some(frame)) => {
				self.parked = Some(parked);
				Ok(self.remember_frame(Some(frame)))
			},
			Ok(None) => self.process_parked(parked),
			Err(err) => {
				if !self.can_recover() && !self.can_retry_software() {
					return Err(err);
				}
				let frame = self.recover_software(&err)?;
				if frame.is_some() {
					self.parked = Some(parked);
					return Ok(self.remember_frame(frame));
				}
				let drained = self.session_mut().and_then(|session| session.drain());
				match drained {
					Ok(Some(frame)) => {
						self.parked = Some(parked);
						Ok(self.remember_frame(Some(frame)))
					},
					Ok(None) => self.process_parked(parked),
					Err(err) => Err(err),
				}
			},
		}
	}

	fn process_parked(&mut self, parked: Box<Parked>) -> Result<Option<RgbaFrame>> {
		let Parked { config, data, pts } = *parked;
		let (width, height) = self.dimensions(&config)?;
		drop(self.session.take());
		let (next, software) = if self.software {
			(open_software(width, height, &config, &mut self.gpu_cache)?, true)
		} else {
			open_with_fallback(width, height, &config, &mut self.gpu_cache)?
		};
		self.software = software;
		if software {
			self.gpu_cache = None;
		}
		self.session = Some(next);
		self.override_config = Some(config);
		self.initial = avc::Initial::new();
		self.submit(&data, pts)
	}

	pub(super) fn needs_reopen(&self) -> bool {
		!self.initial.is_active()
			&& self
				.session
				.as_ref()
				.is_some_and(|session| session.reclaimed.get())
	}

	pub fn drain(&mut self) -> Result<Option<RgbaFrame>> {
		let result = self.session_mut().and_then(|session| session.drain());
		match result {
			Ok(frame) => Ok(self.remember_frame(frame)),
			Err(err) if self.can_recover() || self.can_retry_software() => {
				let frame = self.recover_software(&err)?;
				if frame.is_some() {
					return Ok(self.remember_frame(frame));
				}
				let result = self.session_mut().and_then(|session| session.drain());
				match result {
					Ok(frame) => Ok(self.remember_frame(frame)),
					Err(err) => Err(err),
				}
			},
			Err(err) => Err(err),
		}
	}

	fn session_mut(&mut self) -> Result<&mut Session> {
		self
			.session
			.as_mut()
			.ok_or_else(|| error("decoder session unavailable"))
	}

	fn can_recover(&self) -> bool {
		!self.software && self.initial.can_replay()
	}

	fn can_retry_software(&self) -> bool {
		self.software
			&& self.initial.is_active()
			&& self
				.session
				.as_ref()
				.is_some_and(|session| session.no_input)
	}

	fn remember_frame(&mut self, frame: Option<RgbaFrame>) -> Option<RgbaFrame> {
		if frame.is_some() {
			self.initial.disable();
		}
		frame
	}

	fn recover_software(&mut self, err: &AvError) -> Result<Option<RgbaFrame>> {
		if self.software {
			tracing::warn!(%err, "Android AVC software decoder received no input, retrying");
		} else {
			tracing::warn!(%err, "Android AVC hardware decode failed, switching to software decoding");
		}
		let samples = self
			.initial
			.take()
			.ok_or_else(|| error("missing startup samples"))?;
		self.session = None;
		self.software = true;
		self.gpu_cache = None;
		let (config, width, height) = match &self.override_config {
			Some(config) => {
				let (width, height) = self.dimensions(config)?;
				(config, width, height)
			},
			None => (&self.config, self.width, self.height),
		};
		let mut retries = 0;
		let mut next = loop {
			let mut session = open_software(width, height, config, &mut self.gpu_cache)?;
			match replay_initial(&mut session, &samples) {
				Ok(()) => break session,
				Err(err) if session.no_input && retries < MAX_STARTUP_RETRIES => {
					drop(session);
					retries += 1;
					tracing::warn!(
						%err,
						retry = retries,
						"Android AVC software decoder received no input, retrying"
					);
				},
				Err(err) => return Err(err),
			}
		};
		let frame = next.frames.pop_front();
		self.session = Some(next);
		Ok(frame)
	}
}

fn replay_initial(session: &mut Session, samples: &[(Vec<u8>, u64)]) -> Result<()> {
	for (data, pts) in samples {
		session.queue(data, *pts, 0)?;
		if session.frames.is_empty() {
			session.receive(Duration::ZERO)?;
		}
	}
	Ok(())
}

enum Output {
	Format(Option<i32>, Option<i32>, [Option<i32>; 4]),
	Buffer(usize, BufferInfo),
}

struct Session {
	// Release the codec before its output surface.
	codec:       MediaCodec,
	reader:      Reader,
	inputs:      flume::Receiver<usize>,
	outputs:     flume::Receiver<Output>,
	errors:      flume::Receiver<MediaError>,
	length_size: usize,
	bt709:       bool,
	full_range:  bool,
	finishing:   bool,
	ended:       bool,
	input_seen:  bool,
	no_input:    bool,
	reclaimed:   Cell<bool>,
	frames:      VecDeque<RgbaFrame>,
	crops:       Option<avc::CropTracker>,
}

impl Session {
	fn open(
		width: u32,
		height: u32,
		config: &avc::Config,
		software: bool,
		gpu_cache: &mut Option<Rc<RefCell<gpu::Gpu>>>,
	) -> std::result::Result<Self, OpenError> {
		let codec = if software {
			MediaCodec::from_codec_name("c2.android.avc.decoder")
				.or_else(|| MediaCodec::from_codec_name("OMX.google.h264.decoder"))
		} else {
			MediaCodec::from_decoder_type("video/avc")
		}
		.ok_or_else(|| OpenError::from(error("no matching AVC decoder installed")))?;
		let name = match codec.name() {
			Ok(name) => name,
			Err(err) if !software => return Err(OpenError::codec(err)),
			Err(_) => String::from("unknown"),
		};
		let private = !software && avc::private_reader(&name);
		let (surface_width, surface_height) = if private {
			config.private_extent(width, height)?
		} else {
			(width, height)
		};
		let mut format = MediaFormat::new();
		format.set_str("mime", "video/avc");
		format.set_i32("width", surface_width as i32);
		format.set_i32("height", surface_height as i32);
		if !config.sps.is_empty() {
			format.set_buffer("csd-0", &config.sps);
		}
		if !config.pps.is_empty() {
			format.set_buffer("csd-1", &config.pps);
		}
		let reader = Reader::new(surface_width, surface_height, private, gpu_cache)?;
		let window = reader.window()?;
		// Drop the codec before its surface even if configure or start fails.
		let mut codec = codec;
		let path = if private {
			"private-gpu"
		} else if software {
			"software"
		} else {
			"yuv-cpu"
		};
		tracing::info!(codec = %name, path, width, height, software, "Android AVC decoder");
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
					// API 28 exposes the native "crop" rectangle. Some codecs
					// expose its four inclusive edges as individual integers.
					let crop = if !private {
						[None; 4]
					} else if let Some((l, t, r, b)) = format.rect("crop") {
						[l, t, r, b].map(Some)
					} else {
						["crop-left", "crop-top", "crop-right", "crop-bottom"].map(|key| format.i32(key))
					};
					let _ = changed.send(Output::Format(
						format.i32("color-range"),
						format.i32("color-standard"),
						crop,
					));
				})),
				on_error:            Some(Box::new(move |err, _, _| {
					let _ = failed.try_send(err);
				})),
			}))
			.map_err(OpenError::codec)?;
		codec
			.configure(&format, Some(&window), MediaCodecDirection::Decoder)
			.map_err(OpenError::codec)?;
		codec.start().map_err(OpenError::codec)?;
		Ok(Self {
			codec,
			reader,
			inputs,
			outputs,
			errors,
			length_size: config.length_size,
			bt709: height >= 720,
			full_range: false,
			finishing: false,
			ended: false,
			input_seen: false,
			no_input: false,
			reclaimed: Cell::new(false),
			frames: VecDeque::new(),
			crops: private.then(|| config.crop_tracker()),
		})
	}

	fn decode_packet(&mut self, data: &[u8], pts: u64) -> Result<Option<RgbaFrame>> {
		self.queue(data, pts, 0)?;
		if self.frames.is_empty() {
			self.receive(Duration::ZERO)?;
		}
		Ok(self.frames.pop_front())
	}

	fn finish(&mut self) -> Result<()> {
		if !self.finishing {
			self.queue(&[], 0, EOS)?;
			self.finishing = true;
		}
		Ok(())
	}

	fn drain(&mut self) -> Result<Option<RgbaFrame>> {
		if !self.input_seen {
			return Ok(None);
		}
		self.finish()?;
		while !self.ended && self.frames.is_empty() {
			self.receive(WAIT)?;
		}
		Ok(self.frames.pop_front())
	}

	fn codec_error(&self, err: MediaError) -> AvError {
		if matches!(err, MediaError::CodecErrorReclaimed) {
			self.reclaimed.set(true);
		}
		error(err)
	}

	fn wait<T>(&self, rx: &flume::Receiver<T>, timeout: Duration) -> Result<Option<T>> {
		let start = std::time::Instant::now();
		loop {
			if let Ok(err) = self.errors.try_recv() {
				return Err(self.codec_error(err));
			}
			if let Ok(value) = rx.try_recv() {
				return Ok(Some(value));
			}
			let remaining = timeout.saturating_sub(start.elapsed());
			if remaining.is_zero() {
				return Ok(None);
			}
			match rx.recv_timeout(remaining.min(Duration::from_millis(20))) {
				Ok(value) => return Ok(Some(value)),
				Err(flume::RecvTimeoutError::Timeout) => {},
				Err(err) => return Err(error(err)),
			}
		}
	}

	fn queue(&mut self, data: &[u8], pts: u64, flags: u32) -> Result<()> {
		// An output buffer may need releasing before another input is available.
		let start = std::time::Instant::now();
		loop {
			if let Some(index) = self.wait(&self.inputs, Duration::from_millis(1))? {
				self.input_seen = true;
				let Some(buffer) = self.codec.input_buffer(index) else {
					let err = self
						.errors
						.recv_timeout(Duration::from_millis(50))
						.map_or_else(|_| error("input buffer unavailable"), |e| self.codec_error(e));
					return Err(err);
				};
				let sample = avc::write_sample(data, self.length_size, buffer, self.crops.as_mut())
					.ok_or_else(|| error("invalid or oversized AVC sample"))?;
				let pts = if let Some(crops) = &mut self.crops {
					crops.submit(&sample, pts)?
				} else {
					pts
				};
				return self
					.codec
					.queue_input_buffer_by_index(index, 0, sample.len, pts, flags)
					.map_err(|e| self.codec_error(e));
			}
			if start.elapsed() >= WAIT {
				if !self.input_seen {
					self.no_input = true;
				}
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
				Some(Output::Format(range, standard, crop)) => {
					self.reader.codec_crop.edges = crop;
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
						.map_err(|e| self.codec_error(e))?;
					if render {
						if self.frames.len() >= 32
							|| self
								.frames
								.iter()
								.map(|frame| frame.pixels.len())
								.sum::<usize>()
								>= 256 << 20
						{
							return Err(error("too many pending AVC frames"));
						}
						let timestamp = info.presentation_time_us();
						let pts = if let Some(crops) = &mut self.crops {
							crops.present(timestamp as u64, &mut self.reader.codec_crop)? as f64
						} else {
							timestamp as f64
						};
						let pts_secs = pts / 1e6;
						let start = std::time::Instant::now();
						loop {
							let remaining = WAIT.saturating_sub(start.elapsed());
							if remaining.is_zero() || self.wait(&self.reader.ready, remaining)?.is_none() {
								return Err(error("decoder stalled waiting for image"));
							}
							match self.reader.frame(pts_secs, self.bt709, self.full_range) {
								Ok(Some(frame)) => {
									self.frames.push_back(frame);
									break;
								},
								Ok(None) => {},
								Err(err) => return Err(err),
							}
						}
					}
					return Ok(());
				},
			}
		}
	}
}
