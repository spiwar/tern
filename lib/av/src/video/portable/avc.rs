//! MP4 AVC samples use sized NAL units. Android's decoder expects start codes,
//! including on each parameter set in the two codec initialization buffers.

use std::{
	io::Seek,
	mem::MaybeUninit,
	sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use symphonia::core::{
	formats::{FormatOptions, FormatReader, SeekMode, SeekTo, probe::Hint},
	meta::MetadataOptions,
	units::{Time, TimeBase, Timestamp},
};

use super::{AvError, FramePosition, Result, RgbaFrame};

const START: [u8; 4] = [0, 0, 0, 1];

pub(super) fn plane_span(
	data: *const u8,
	len: i32,
	row: i32,
	pixel: i32,
	(left, top): (usize, usize),
	(width, height): (usize, usize),
) -> Option<std::ops::Range<usize>> {
	if data.is_null() || len <= 0 || row <= 0 || pixel <= 0 {
		return None;
	}
	let row = row as usize;
	let pixel = pixel as usize;
	let x = left.checked_mul(pixel)?;
	let bytes = width.checked_sub(1)?.checked_mul(pixel)?.checked_add(1)?;
	if x.checked_add(bytes)? > row {
		return None;
	}
	let start = top.checked_mul(row)?.checked_add(x)?;
	let end = start
		.checked_add(height.checked_sub(1)?.checked_mul(row)?)?
		.checked_add(bytes)?;
	(end <= len as usize && (data as usize).checked_add(end).is_some()).then_some(start..end)
}

pub(super) fn retry_reclaimed<T>(mut attempt: impl FnMut(bool) -> Result<T>) -> Result<T> {
	match attempt(false) {
		Err(AvError::CodecErrorReclaimed) => attempt(true),
		result => result,
	}
}

#[derive(Default)]
pub(super) struct DisplayClock {
	last: Option<FramePosition>,
}

impl DisplayClock {
	pub fn present(&mut self, pts_us: i64) -> FramePosition {
		let secs = pts_us as f64 / 1e6;
		let occurrence = self
			.last
			.filter(|p| p.secs == secs)
			.map_or(0, |p| p.occurrence + 1);
		let position = FramePosition { secs, occurrence };
		self.last = Some(position);
		position
	}
}

#[derive(Default)]
pub(super) struct Control {
	stopped:  AtomicBool,
	seeks:    AtomicUsize,
	pauses:   AtomicUsize,
	playback: AtomicBool,
}

impl Control {
	pub fn enqueue_pause(&self) {
		self.pauses.fetch_add(1, Ordering::Relaxed);
	}

	pub fn begin_pause(&self) {
		self.pauses.fetch_sub(1, Ordering::Relaxed);
	}

	pub fn begin_request(&self, request: super::FrameRequest) {
		use super::FrameRequest;

		let playback = matches!(
			request,
			FrameRequest::Next { after: Some(_), .. } | FrameRequest::Seek { playing: true, .. }
		);
		self.playback.store(playback, Ordering::Relaxed);
	}

	pub fn enqueue_seek(&self) {
		self.seeks.fetch_add(1, Ordering::Relaxed);
	}

	pub fn begin_seek(&self) -> bool {
		self.seeks.fetch_sub(1, Ordering::Relaxed) == 1
	}

	pub fn stop(&self) {
		self.stopped.store(true, Ordering::Relaxed);
	}

	pub fn interrupted(&self) -> bool {
		self.interrupted_for(self.playback.load(Ordering::Relaxed))
	}

	pub fn playback_interrupted(&self) -> bool {
		self.interrupted_for(true)
	}

	fn interrupted_for(&self, playback: bool) -> bool {
		self.stopped.load(Ordering::Relaxed)
			|| self.seeks.load(Ordering::Relaxed) != 0
			|| (playback && self.pauses.load(Ordering::Relaxed) != 0)
	}

	pub fn check(&self) -> Result<()> {
		if self.interrupted() {
			return Err(AvError::Decode("AVC request interrupted".into()));
		}
		Ok(())
	}
}

#[derive(Clone, Copy)]
pub(super) enum Replay {
	Seek(f64),
	Resume(FramePosition),
	Previous(FramePosition),
}

impl Replay {
	pub fn backward(current: FramePosition, delta: i32, fps: f32) -> Self {
		if delta == -1 {
			return Self::Previous(current);
		}
		let step = (f64::from(delta) - 0.5) / f64::from(fps.max(1.0));
		Self::Seek((current.secs + step).max(0.0))
	}

	pub fn target(self) -> f64 {
		match self {
			Self::Seek(t) => t,
			Self::Resume(p) | Self::Previous(p) => p.secs,
		}
	}

	pub fn seek_from(self) -> f64 {
		(self.target() - 0.000001).max(0.0)
	}

	pub fn previous_preroll(self, first_us: impl FnOnce() -> Option<i64>) -> Option<f64> {
		match self {
			Self::Previous(p) if p.occurrence == 0 => Some((first_us()?.max(1) - 1) as f64 / 1e6),
			_ => None,
		}
	}
}

pub(super) fn replay_until(
	request: Replay,
	mut next: impl FnMut() -> Result<Option<RgbaFrame>>,
) -> Result<Option<RgbaFrame>> {
	let mut last = None;
	while let Some(frame) = next()? {
		match request {
			Replay::Resume(p) if frame.position <= p => continue,
			Replay::Resume(_) => return Ok(Some(frame)),
			Replay::Previous(p) if frame.position >= p => return Ok(last.or(Some(frame))),
			Replay::Seek(t) if frame.position.secs >= t => return Ok(Some(frame)),
			_ => last = Some(frame),
		}
	}
	Ok(last)
}

pub(super) fn audio_skip(target: f64, start: Option<f64>, rate: u32, frames: usize) -> usize {
	let Some(start) = start else { return 0 };
	(((target - start) * f64::from(rate)).round() as usize).min(frames)
}

mod mkv;

type Reader = Option<Box<dyn FormatReader>>;

pub(super) fn read_packet(
	format: &mut Reader,
	control: &Control,
) -> std::result::Result<Option<symphonia::core::packet::Packet>, symphonia::core::errors::Error> {
	use symphonia::core::errors::Error;

	let reader = format
		.as_mut()
		.ok_or(Error::DecodeError("missing demuxer"))?;
	match reader.next_packet() {
		Err(Error::IoError(err))
			if err.kind() == std::io::ErrorKind::UnexpectedEof
				&& reader.format_info().format
					== symphonia::core::formats::well_known::FORMAT_ID_MKV
				&& reader.media_info().duration.is_none() =>
		{
			let mut source = format
				.take()
				.ok_or(Error::DecodeError("missing demuxer"))?
				.into_inner();
			let complete = mkv::at_boundary(&mut source, control);
			source.rewind()?;
			*format = Some(symphonia::default::get_probe().probe(
				&Hint::new(),
				source,
				FormatOptions::default(),
				MetadataOptions::default(),
			)?);
			if complete? {
				Ok(None)
			} else {
				Err(Error::IoError(err))
			}
		},
		result => result,
	}
}

fn position(format: &mut Reader, track_id: u32, ts: Timestamp) -> Result<bool> {
	let reader = format.as_mut().ok_or(AvError::NoVideoTrack)?;
	if reader
		.seek(SeekMode::Coarse, SeekTo::Timestamp { ts, track_id })
		.is_ok_and(|pos| pos.actual_ts <= ts)
	{
		return Ok(true);
	}
	if ts != Timestamp::ZERO {
		return Ok(false);
	}
	reprobe(format)?;
	Ok(true)
}

// Cue-less Matroska cannot rewind, and the MP4 iterator loses its pending
// media atom at EOF. Reprobe the same open handle, never the original path.
pub(super) fn reprobe(format: &mut Reader) -> Result<()> {
	let mut source = format.take().ok_or(AvError::NoVideoTrack)?.into_inner();
	source.rewind()?;
	*format = Some(
		symphonia::default::get_probe()
			.probe(&Hint::new(), source, FormatOptions::default(), MetadataOptions::default())
			.map_err(|e| AvError::Decode(e.to_string()))?,
	);
	Ok(())
}

pub(super) fn seek_idr(
	format: &mut Reader,
	track: u32,
	tb: Option<TimeBase>,
	target: f64,
	length_size: usize,
	control: &Control,
) -> Result<Option<Timestamp>> {
	control.check()?;
	let Some(tb) = tb.filter(|_| target > 0.0) else {
		position(format, track, Timestamp::ZERO)?;
		return Ok(None);
	};
	// MP4 seeks to a sample, not necessarily a sync sample. Search compressed
	// packets in growing windows; only the final GOP goes through MediaCodec.
	let mut window = 2.0;
	loop {
		control.check()?;
		let start = Time::try_from_secs_f64((target - window).max(0.0)).unwrap_or_default();
		let ts = tb.calc_timestamp(start).unwrap_or(Timestamp::ZERO);
		if position(format, track, ts)? {
			let mut idr = None;
			loop {
				control.check()?;
				let Some(packet) =
					read_packet(format, control).map_err(|e| AvError::Decode(e.to_string()))?
				else {
					reprobe(format)?;
					break;
				};
				if packet.track_id != track {
					continue;
				}
				let Some(pts) = tb.calc_time(packet.pts) else {
					continue;
				};
				if pts.as_secs_f64() > target {
					break;
				}
				if is_idr(&packet.data, length_size) {
					idr = Some(packet.dts);
				}
				if pts.as_secs_f64() >= target {
					break;
				}
			}
			if let Some(key) = idr {
				control.check()?;
				if !position(format, track, key)? {
					position(format, track, Timestamp::ZERO)?;
				}
				return Ok(Some(key));
			}
			if ts == Timestamp::ZERO {
				position(format, track, ts)?;
				return Ok(None);
			}
		}
		window *= 2.0;
	}
}

pub(super) fn is_idr(mut data: &[u8], length_size: usize) -> bool {
	while let Some(nal) = unit(&mut data, length_size) {
		if nal[0] & 0x1f == 5 {
			return true;
		}
	}
	false
}

pub(super) struct Config {
	pub length_size: usize,
	pub sps:         Vec<u8>,
	pub pps:         Vec<u8>,
}

fn unit<'a>(data: &mut &'a [u8], length_size: usize) -> Option<&'a [u8]> {
	let (size, payload) = data.split_at_checked(length_size)?;
	let len = size.iter().fold(0usize, |n, &b| (n << 8) | usize::from(b));
	let (nal, rest) = payload.split_at_checked(len)?;
	*data = rest;
	(!nal.is_empty()).then_some(nal)
}

fn parameter_sets(data: &mut &[u8], count: u8) -> Option<Vec<u8>> {
	let mut out = Vec::new();
	for _ in 0..count {
		out.extend_from_slice(&START);
		out.extend_from_slice(unit(data, 2)?);
	}
	Some(out)
}

impl Config {
	pub fn parse(data: &[u8]) -> Option<Self> {
		let [1, _, _, _, lengths, sequences, rest @ ..] = data else {
			return None;
		};
		let length_size = usize::from(lengths & 3) + 1;
		let mut data = rest;
		let sps = parameter_sets(&mut data, sequences & 31)?;
		let (&pictures, mut data) = data.split_first()?;
		let pps = parameter_sets(&mut data, pictures)?;
		Some(Self { length_size, sps, pps })
	}
}

/// Write directly into a dequeued codec buffer, without a frame-sized
/// temporary.
pub(super) fn write_sample(
	mut data: &[u8],
	length_size: usize,
	out: &mut [MaybeUninit<u8>],
) -> Option<usize> {
	let mut written = 0;
	while !data.is_empty() {
		let nal = unit(&mut data, length_size)?;
		for bytes in [&START[..], nal] {
			let (dst, _) = out[written..].split_at_mut_checked(bytes.len())?;
			dst.write_copy_of_slice(bytes);
			written += bytes.len();
		}
	}
	Some(written)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn replay_keeps_the_first_frame_past_the_displayed_timestamp() {
		for last in [0.5, 1.0] {
			let mut frames = [0.0, 1.0, 2.0].into_iter();
			let next = replay_until(Replay::Seek(last), || {
				Ok(frames.next().map(|pts_secs| RgbaFrame {
					width:    1,
					height:   1,
					pixels:   [0; 4].into(),
					position: FramePosition::from(pts_secs),
				}))
			})
			.unwrap();
			assert_eq!(next.map(|frame| frame.position.secs), Some(1.0));
			assert_eq!(frames.next(), Some(2.0));
		}
	}

	#[test]
	fn missing_picture_does_not_shift_later_presentation_times() {
		let mut clock = DisplayClock::default();
		let input = [0, 40_000, 80_000];
		assert_eq!(clock.present(input[0]).secs, 0.0);
		assert_eq!(clock.present(input[2]).secs, 0.080);
	}

	#[test]
	fn resume_follows_codec_presentation_times_across_reordered_samples() {
		let mut clock = DisplayClock::default();
		let input = [0, 120_000, 40_000, 80_000];
		let mut output = [0, 2, 3, 1].into_iter();
		let next = replay_until(Replay::Resume(0.080.into()), || {
			Ok(output.next().map(|id| RgbaFrame {
				width:    1,
				height:   1,
				pixels:   [id; 4].into(),
				position: clock.present(input[usize::from(id)]),
			}))
		})
		.unwrap()
		.unwrap();
		assert_eq!((next.position.secs, next.pixels[0]), (0.120, 1));
	}

	#[test]
	fn end_seek_resume_and_previous_use_presentation_times() {
		let pick = |request| {
			let mut pts = [0.0, 0.033333, 0.066667].into_iter();
			replay_until(request, || {
				Ok(pts.next().map(|pts_secs| RgbaFrame {
					width:    1,
					height:   1,
					pixels:   [0; 4].into(),
					position: FramePosition::from(pts_secs),
				}))
			})
			.unwrap()
			.map(|f| f.position.secs)
		};
		assert_eq!(pick(Replay::Seek(0.1)), Some(0.066667));
		assert_eq!(pick(Replay::Resume(0.066667.into())), None);
		assert_eq!(pick(Replay::Resume(0.033333.into())), Some(0.066667));
		assert_eq!(pick(Replay::Previous(0.066667.into())), Some(0.033333));
		assert_eq!(pick(Replay::Previous(0.033333.into())), Some(0.0));
		assert_eq!(Replay::Previous(0.0.into()).target(), 0.0);
		assert_eq!(pick(Replay::backward(0.1.into(), -2, 30.0)), Some(0.033333));
		assert_eq!(pick(Replay::backward(0.033333.into(), -2, 30.0)), Some(0.0));
	}

	#[test]
	fn replay_steps_through_distinct_pictures_with_the_same_timestamp() {
		let pick = |request: Replay| {
			let mut clock = DisplayClock::default();
			let times = [0, 0, 1_000_000, 1_000_000, 1_000_000, 2_000_000];
			let seek = |secs: f64| {
				if secs <= 0.0 {
					return 0;
				}
				let us = (secs * 1e6).round() as i64;
				times.iter().rposition(|&pts| pts <= us).unwrap()
			};
			let mut start = seek(request.seek_from());
			if let Some(earlier) = request.previous_preroll(|| Some(times[start])) {
				start = seek(earlier);
			}
			let mut frames = times.into_iter().enumerate().skip(start);
			replay_until(request, || {
				Ok(frames.next().map(|(id, pts_us)| RgbaFrame {
					width:    1,
					height:   1,
					pixels:   [id as u8; 4].into(),
					position: clock.present(pts_us),
				}))
			})
			.unwrap()
			.unwrap()
		};
		let zero = pick(Replay::Resume(0.0.into()));
		assert_eq!(zero.pixels[0], 1);
		assert_eq!(pick(Replay::Previous(zero.position)).pixels[0], 0);
		let first = pick(Replay::Seek(1.0));
		assert_eq!(Replay::Resume(first.position).target(), 1.0);
		let second = pick(Replay::Resume(first.position));
		let third = pick(Replay::Resume(second.position));
		assert_eq!([first.pixels[0], second.pixels[0], third.pixels[0]], [2, 3, 4]);
		assert_eq!(pick(Replay::Previous(third.position)).pixels[0], 3);
		let last = pick(Replay::Resume(third.position));
		assert_eq!(last.pixels[0], 5);
		let previous = pick(Replay::Previous(last.position));
		assert!(previous.position == third.position);
		assert_eq!(pick(Replay::Resume(previous.position)).pixels[0], 5);
	}

	#[test]
	fn pause_interrupts_playback_and_playing_seeks_but_not_paused_scrubs() {
		use super::super::FrameRequest;

		let control = Control::default();
		let next =
			FrameRequest::Next { after: Some(1.0.into()), play_audio: true, gain: 1.0 };
		for request in [
			next,
			FrameRequest::Seek { secs: 30.0, playing: true, play_audio: true },
			FrameRequest::Seek { secs: 30.0, playing: true, play_audio: false },
		] {
			control.begin_request(request);
			let mut decoded = 0;
			let mut frame = || {
				control.check()?;
				decoded += 1;
				if decoded == 5 {
					control.enqueue_pause();
				}
				Ok(Some(RgbaFrame {
					width:    1,
					height:   1,
					pixels:   [0; 4].into(),
					position: (f64::from(decoded) / 30.0).into(),
				}))
			};
			let replay = match request {
				FrameRequest::Next { .. } => Replay::Resume(1.0.into()),
				_ => Replay::Seek(30.0),
			};
			assert!(replay_until(replay, &mut frame).is_err());
			control.begin_request(FrameRequest::Seek {
				secs:       1.0,
				playing:    false,
				play_audio: false,
			});
			let scrub = replay_until(Replay::Seek(1.0), frame).unwrap().unwrap();
			assert_eq!(scrub.position.secs, 1.0);
			assert!(control.playback_interrupted());
			control.begin_pause();
			assert!(!control.playback_interrupted());
		}
	}

	#[test]
	fn restart_observes_pending_pause_and_newer_seek() {
		use super::super::FrameRequest;

		let control = Control::default();
		control.enqueue_pause();
		control.begin_request(FrameRequest::Seek {
			secs:       0.0,
			playing:    true,
			play_audio: false,
		});
		assert!(control.check().is_err());
		control.enqueue_seek();
		control.begin_pause();
		assert!(control.check().is_err());
		assert!(control.begin_seek());
		control.begin_request(FrameRequest::Seek {
			secs:       2.0,
			playing:    false,
			play_audio: false,
		});
		control.enqueue_pause();
		assert!(control.check().is_ok());
		control.enqueue_seek();
		assert!(control.check().is_err());
	}

	#[test]
	fn resume_preserves_the_tail_of_an_overlapping_audio_packet() {
		assert_eq!(audio_skip(2.0, Some(1.9), 48000, 1024), 1024);
		assert_eq!(audio_skip(2.0, Some(1.99), 48000, 1024), 480);
		assert_eq!(audio_skip(2.0, Some(2.01), 48000, 1024), 0);
	}

	#[test]
	fn seek_skips_obsolete_requests_and_finds_a_nearby_idr_after_rename() {
		use std::{fs, process::Command};

		use super::super::{MediaSource, SymphoniaVideoStream, TrackType};

		let control = Control::default();
		control.enqueue_seek();
		control.enqueue_seek();
		assert!(!control.begin_seek());
		assert!(control.check().is_err());
		assert!(control.begin_seek());

		let Ok(encoders) = Command::new("ffmpeg")
			.args(["-hide_banner", "-encoders"])
			.output()
		else {
			return;
		};
		if !String::from_utf8_lossy(&encoders.stdout)
			.split_whitespace()
			.any(|s| s == "libx264")
		{
			return;
		}
		let path = std::env::temp_dir().join(format!("stencil-avc-{}.mp4", std::process::id()));
		let moved = path.with_extension("moved");
		let status = Command::new("ffmpeg")
			.args([
				"-loglevel",
				"error",
				"-y",
				"-f",
				"lavfi",
				"-i",
				"color=s=32x32:r=10:d=12",
				"-c:v",
				"libx264",
				"-g",
				"30",
				"-bf",
				"0",
			])
			.arg(&path)
			.status()
			.unwrap();
		assert!(status.success());
		let reader = SymphoniaVideoStream::open_format(&MediaSource::Path(path.clone())).unwrap();
		let track = reader.default_track(TrackType::Video).unwrap();
		let (id, tb) = (track.id, track.time_base.unwrap());
		let mut format = Some(reader);
		fs::rename(&path, &moved).unwrap();
		let key = seek_idr(&mut format, id, Some(tb), 11.9, 4, &control)
			.unwrap()
			.unwrap();
		assert_eq!(tb.calc_time(key).unwrap().as_secs_f64(), 9.0);
		let packet = format.as_mut().unwrap().next_packet().unwrap().unwrap();
		assert!(is_idr(&packet.data, 4));
		assert_eq!(packet.dts, key);
		let end_key = seek_idr(&mut format, id, Some(tb), 12.0, 4, &control).unwrap();
		assert_eq!(end_key, Some(key));
		assert_eq!(format.as_mut().unwrap().next_packet().unwrap().unwrap().dts, key);
		control.stop();
		assert!(seek_idr(&mut format, id, Some(tb), 1.0, 4, &control).is_err());
		drop(format);
		let mkv = Command::new("ffmpeg")
			.args(["-loglevel", "error", "-i"])
			.arg(&moved)
			.args([
				"-c",
				"copy",
				"-metadata",
				"title=duration",
				"-f",
				"matroska",
				"-write_crc32",
				"0",
				"pipe:1",
			])
			.output()
			.unwrap();
		fs::remove_file(moved).unwrap();
		assert!(mkv.status.success());
		let mut bytes = mkv.stdout;
		fs::write(&path, &bytes).unwrap();
		let mut reader = SymphoniaVideoStream::open_format(&MediaSource::path(&path)).unwrap();
		let track = reader.default_track(TrackType::Video).unwrap();
		let (id, tb) = (track.id, track.time_base);
		let first = reader.next_packet().unwrap().unwrap();
		let mut format = Some(reader);
		let mut count = 1;
		let control = Control::default();
		while read_packet(&mut format, &control).unwrap().is_some() {
			count += 1;
		}
		assert_eq!(count, 120);
		fs::remove_file(&path).unwrap();
		seek_idr(&mut format, id, tb, 0.0, 4, &Control::default()).unwrap();
		assert_eq!(format.unwrap().next_packet().unwrap().unwrap().data, first.data);

		let expect_short_read = |bytes: Vec<u8>, declared| {
			let source = MediaSource::bytes(bytes, Some("mkv".to_owned()));
			let reader = SymphoniaVideoStream::open_format(&source).unwrap();
			assert_eq!(reader.media_info().duration.is_some(), declared);
			let mut format = Some(reader);
			for _ in 0..if declared { 120 } else { 119 } {
				assert!(read_packet(&mut format, &control).unwrap().is_some());
			}
			assert!(matches!(
				read_packet(&mut format, &control),
				Err(symphonia::core::errors::Error::IoError(err))
					if err.kind() == std::io::ErrorKind::UnexpectedEof
			));
			reprobe(&mut format).unwrap();
			assert!(seek_idr(&mut format, id, tb, 12.0, 4, &Control::default()).is_err());
		};
		expect_short_read(bytes[..bytes.len() - 1].to_vec(), false);

		let title = bytes
			.windows(11)
			.position(|w| w == b"\x7b\xa9\x88duration")
			.unwrap();
		bytes[title..title + 2].copy_from_slice(&[0x44, 0x89]);
		bytes[title + 3..title + 11].copy_from_slice(&12_000_f64.to_be_bytes());
		expect_short_read(bytes, true);
	}

	#[test]
	fn retries_only_reclaimed_decoders_once() {
		let reclaimed = || Err(AvError::CodecErrorReclaimed);
		let result = retry_reclaimed(|retry| if retry { Ok(42) } else { reclaimed() });
		assert_eq!(result.unwrap(), 42);

		let mut results = [reclaimed(), reclaimed(), Ok(42)].into_iter();
		let result = retry_reclaimed(|_| results.next().unwrap());
		assert!(matches!(result, Err(AvError::CodecErrorReclaimed)));
		assert_eq!(results.len(), 1);

		let mut results = [Err(AvError::Decode("bad sample".into())), Ok(42)].into_iter();
		let result = retry_reclaimed(|_| results.next().unwrap());
		assert!(matches!(result, Err(AvError::Decode(_))));
	}

	#[test]
	fn avc_converts_parameter_sets_and_multiple_short_prefixed_units() {
		let config = Config::parse(&[1, 100, 0, 31, 0xfd, 0xe1, 0, 2, 103, 1, 1, 0, 1, 104]).unwrap();
		assert_eq!(config.sps, [0, 0, 0, 1, 103, 1]);
		assert_eq!(config.pps, [0, 0, 0, 1, 104]);
		let mut dst = [MaybeUninit::uninit(); 11];
		let packet = [0, 1, 6, 0, 2, 101, 42];
		assert_eq!(write_sample(&packet, config.length_size, &mut dst), Some(11));
		// SAFETY: the conversion just initialized all eleven bytes.
		let bytes = dst.map(|b| unsafe { b.assume_init() });
		assert_eq!(bytes, [0, 0, 0, 1, 6, 0, 0, 0, 1, 101, 42]);
		assert!(write_sample(&packet[..6], config.length_size, &mut dst).is_none());
		assert!(write_sample(&packet, config.length_size, &mut dst[..10]).is_none());
	}

	#[test]
	fn android_rejects_unreadable_planes_before_borrowing() {
		let data = [0u8; 15];
		let span = |ptr, len, row| plane_span(ptr, len, row, 2, (1, 0), (3, 2));
		assert_eq!(span(data.as_ptr(), 15, 8), Some(2..15));
		assert_eq!(span(std::ptr::null(), 15, 8), None);
		for len in [-1, 0, 14] {
			assert_eq!(span(data.as_ptr(), len, 8), None);
		}
		for row in [-1, 0, 6] {
			assert_eq!(span(data.as_ptr(), 15, row), None);
		}
	}

	#[test]
	fn android_interleaved_chroma_reads_only_the_requested_component() {
		let y = [128; 4];
		let uv = [16, 240, 240, 16];
		let convert = super::super::yuv420_8bit_to_rgba8;
		let image = convert(4, 1, 2, true, false, &y, 4, &uv, 4, &uv[1..], 4).unwrap();
		assert!(image[0] > image[2]);
		assert!(image[8] < image[10]);
	}

	#[test]
	fn android_planar_yv12_reads_padded_rows_in_logical_channel_order() {
		let yv12 = [
			81, 81, 81, 81, 81, 81, 0, 0, 81, 81, 81, 81, 81, 81, 0, 0, 41, 41, 41, 41, 41, 41, 0, 0,
			41, 41, 41, 41, 41, 41, 0, 0, 240, 240, 240, 0, 110, 110, 110, 0, 90, 90, 90, 0, 240, 240,
			240, 0,
		];
		let plane = |offset: usize, row, size, len| {
			let data = &yv12[offset..];
			let span = |n| plane_span(data.as_ptr(), n, row, 1, (0, 0), size);
			assert_eq!(span(len - 1), None);
			&data[span(len).unwrap()]
		};
		let y = plane(0, 8, (6, 4), 30);
		let v = plane(32, 4, (3, 2), 7);
		let u = plane(40, 4, (3, 2), 7);
		let convert = super::super::yuv420_8bit_to_rgba8;
		let decode = |y, u, v| convert(6, 4, 1, false, false, y, 8, u, 4, v, 4);
		assert!(decode(&y[..29], u, v).is_err());
		assert!(decode(y, &u[..6], v).is_err());
		assert!(decode(y, u, &v[..6]).is_err());
		let image = decode(y, u, v).unwrap();
		let (top, bottom) = image.split_at(6 * 2 * 4);
		assert!(top.chunks_exact(4).all(|p| p == [254, 0, 0, 255]));
		assert!(bottom.chunks_exact(4).all(|p| p == [0, 0, 255, 255]));
	}
}
