use std::{fs::File, mem::MaybeUninit, os::fd::AsRawFd, ptr::NonNull};

use ndk::media::media_format::MediaFormat;
use ndk_sys as ffi;
use symphonia::core::{
	codecs::{CodecParameters, audio::well_known as audio_id},
	formats::{FormatReader, SeekMode, SeekTo},
	packet::Packet,
	units::{Time, Timestamp},
};

use super::{Result, avc, error};

pub(super) struct Extractor {
	raw:      NonNull<ffi::AMediaExtractor>,
	file:     File,
	video_id: u32,
	video:    usize,
	audio:    Option<(u32, &'static str)>,
	separate: Option<Box<SeparateAudio>>,
}

impl Drop for Extractor {
	fn drop(&mut self) {
		// SAFETY: we uniquely own the extractor.
		unsafe { ffi::AMediaExtractor_delete(self.raw.as_ptr()) };
	}
}

fn check(status: ffi::media_status_t, operation: impl std::fmt::Display) -> Result<()> {
	if status != ffi::media_status_t::AMEDIA_OK {
		return Err(error(format_args!("MP4 extractor: {operation}: {status:?}")));
	}
	Ok(())
}

impl Extractor {
	pub fn open(file: File, video_id: u32) -> Result<Self> {
		let len = i64::try_from(file.metadata()?.len()).map_err(error)?;
		// SAFETY: the returned extractor is uniquely owned by Self.
		let raw = NonNull::new(unsafe { ffi::AMediaExtractor_new() })
			.ok_or_else(|| error("could not create MP4 extractor"))?;
		let mut this = Self { raw, file, video_id, video: 0, audio: None, separate: None };
		// SAFETY: the extractor duplicates the live fd and reads within its
		// length.
		let status = unsafe {
			ffi::AMediaExtractor_setDataSourceFd(raw.as_ptr(), this.file.as_raw_fd(), 0, len)
		};
		check(status, format_args!("setDataSourceFd ({len} bytes)"))?;
		this.video = this.select(video_id, "video/avc")?;
		Ok(this)
	}

	pub fn open_audio(&mut self, id: u32, format: Box<dyn FormatReader>) -> bool {
		let track = format.tracks().iter().find(|t| t.id == id);
		let params = track
			.and_then(|t| t.codec_params.as_ref())
			.and_then(CodecParameters::audio);
		let mime = params.and_then(|p| match p.codec {
			audio_id::CODEC_ID_AAC => Some("audio/mp4a-latm"),
			audio_id::CODEC_ID_MP3 => Some("audio/mpeg"),
			audio_id::CODEC_ID_OPUS => Some("audio/opus"),
			audio_id::CODEC_ID_ALAC => Some("audio/alac"),
			audio_id::CODEC_ID_FLAC => Some("audio/flac"),
			audio_id::CODEC_ID_VORBIS => Some("audio/vorbis"),
			_ => None,
		});
		if let Some(mime) = mime {
			match self.select(id, mime) {
				Ok(_) => {
					self.audio = Some((id, mime));
					return true;
				},
				Err(err) => tracing::debug!(%err, "using Symphonia for MP4 audio"),
			}
		}
		let duration = |id| {
			let t = format.tracks().iter().find(|t| t.id == id)?;
			let secs = t.time_base?.calc_duration(t.duration?)?.as_secs_f64();
			(secs > 0.0).then_some(secs)
		};
		self.separate = Some(Box::new(SeparateAudio {
			id,
			end: duration(id),
			video_end: duration(self.video_id),
			reader: Some(format),
			seek: false,
			through: 0.0,
			exhausted: false,
		}));
		false
	}

	pub fn separate_audio(
		&mut self,
		pts: Option<i64>,
		target: f64,
		control: &avc::Control,
	) -> Result<Option<Packet>> {
		let Some(audio) = &mut self.separate else {
			return Ok(None);
		};
		let Some(secs) = pts.map(|p| p as f64 / 1e6).or(audio.video_end) else {
			return Ok(None);
		};
		audio.next(secs, target, control)
	}

	fn select(&self, id: u32, mime: &str) -> Result<usize> {
		let ex = self.raw.as_ptr();
		// SAFETY: ex is live, indices are in range, and each returned format is
		// caller-owned.
		unsafe {
			for index in 0..ffi::AMediaExtractor_getTrackCount(ex) {
				let Some(ptr) = NonNull::new(ffi::AMediaExtractor_getTrackFormat(ex, index)) else {
					tracing::debug!(index, "missing MP4 track format");
					continue;
				};
				let mut format = MediaFormat::from_ptr(ptr);
				if format.i32("track-id") == Some(id as i32) && format.str("mime") == Some(mime) {
					check(
						ffi::AMediaExtractor_selectTrack(ex, index),
						format_args!("selectTrack (id {id}, index {index})"),
					)?;
					return Ok(index);
				}
			}
		}
		Err(error(format!("missing MP4 track {id} ({mime})")))
	}

	pub fn seek(&mut self, secs: f64) -> Result<()> {
		if let Some(audio) = &mut self.separate {
			audio.seek = true;
		}
		if secs <= 0.0 {
			let mut fresh = Self::open(self.file.try_clone()?, self.video_id)?;
			if let Some((id, mime)) = self.audio {
				match fresh.select(id, mime) {
					Ok(_) => fresh.audio = self.audio,
					Err(err) => tracing::warn!(%err, "cannot restart MP4 audio; continuing video only"),
				}
			}
			fresh.separate = self.separate.take();
			*self = fresh;
			return Ok(());
		}
		// SAFETY: the worker exclusively owns the configured extractor.
		let status = unsafe {
			ffi::AMediaExtractor_seekTo(
				self.raw.as_ptr(),
				(secs * 1e6).round() as i64,
				ffi::SeekMode::AMEDIAEXTRACTOR_SEEK_PREVIOUS_SYNC,
			)
		};
		check(status, format_args!("seekTo ({secs}s, previous sync)"))
	}

	pub fn current(&self) -> Option<(bool, i64)> {
		// SAFETY: only this worker can advance the configured extractor.
		unsafe {
			let index =
				usize::try_from(ffi::AMediaExtractor_getSampleTrackIndex(self.raw.as_ptr())).ok()?;
			Some((index == self.video, ffi::AMediaExtractor_getSampleTime(self.raw.as_ptr())))
		}
	}

	pub fn advance(&mut self) {
		// SAFETY: the worker exclusively owns the configured extractor.
		unsafe { ffi::AMediaExtractor_advance(self.raw.as_ptr()) };
	}

	pub fn read(&mut self, out: &mut [MaybeUninit<u8>]) -> Result<usize> {
		// SAFETY: out is writable up to capacity; the extractor does not retain
		// the buffer.
		let n = unsafe {
			ffi::AMediaExtractor_readSampleData(self.raw.as_ptr(), out.as_mut_ptr().cast(), out.len())
		};
		usize::try_from(n).map_err(|_| error("invalid or oversized MP4 sample"))
	}

	pub fn audio(&mut self, pts: i64) -> Option<Packet> {
		let (id, _) = self.audio?;
		match self.read_audio(id, pts) {
			Ok(packet) => Some(packet),
			Err(err) => {
				tracing::warn!(%err, pts, "native MP4 audio read failed; continuing video only");
				self.audio = None;
				None
			},
		}
	}

	fn read_audio(&mut self, id: u32, pts: i64) -> Result<Packet> {
		// SAFETY: the current audio sample remains selected until advance.
		let len = unsafe { ffi::AMediaExtractor_getSampleSize(self.raw.as_ptr()) };
		if !(1..=1024 * 1024).contains(&len) {
			return Err(error("invalid MP4 audio sample size"));
		}
		let mut data = Box::new_uninit_slice(len as usize);
		if self.read(&mut data)? != data.len() {
			return Err(error("short MP4 audio sample"));
		}
		// SAFETY: read initialized exactly data.len() bytes.
		let data = unsafe { data.assume_init() };
		Ok(Packet::new(id, Timestamp::new(pts), symphonia::core::units::Duration::ZERO, data))
	}
}

struct SeparateAudio {
	id:        u32,
	end:       Option<f64>,
	video_end: Option<f64>,
	reader:    Option<Box<dyn FormatReader>>,
	seek:      bool,
	through:   f64,
	exhausted: bool,
}

impl SeparateAudio {
	fn next(&mut self, secs: f64, target: f64, control: &avc::Control) -> Result<Option<Packet>> {
		if self.seek {
			if secs < target {
				return Ok(None);
			}
			self.seek = false;
			self.through = target;
			if self.end.is_some_and(|end| target >= end) {
				self.through = f64::INFINITY;
				return Ok(None);
			}
			if self.exhausted {
				if let Err(err) = avc::reprobe(&mut self.reader) {
					tracing::warn!(%err, "cannot reopen MP4 audio; continuing video only");
					return Ok(None);
				}
				self.exhausted = false;
			}
			let reader = self
				.reader
				.as_mut()
				.ok_or_else(|| error("missing MP4 audio reader"))?;
			let time = Time::try_from_secs_f64(target).ok_or_else(|| error("invalid audio seek"))?;
			let to = SeekTo::Time { time, track_id: Some(self.id) };
			if let Err(err) = reader.seek(SeekMode::Accurate, to) {
				tracing::debug!(%err, target, "MP4 audio unavailable at seek position");
				self.exhausted = true;
			}
		}
		while !self.exhausted && self.through <= secs && self.end.is_none_or(|end| self.through < end)
		{
			control.check()?;
			let reader = self
				.reader
				.as_mut()
				.ok_or_else(|| error("missing MP4 audio reader"))?;
			let packet = match reader.next_packet() {
				Ok(Some(packet)) => packet,
				Ok(None) => {
					self.exhausted = true;
					break;
				},
				Err(err) => {
					tracing::warn!(%err, at = self.through, "MP4 audio read failed; continuing video only");
					self.exhausted = true;
					break;
				},
			};
			let audio = packet.track_id == self.id;
			let ts = if audio {
				packet.pts.saturating_add(packet.dur)
			} else {
				packet.pts
			};
			if let Some(time) = reader
				.tracks()
				.iter()
				.find(|t| t.id == packet.track_id)
				.and_then(|t| t.time_base?.calc_time(ts))
			{
				self.through = self.through.max(time.as_secs_f64());
			}
			if audio {
				return Ok(Some(packet));
			}
		}
		Ok(None)
	}
}
