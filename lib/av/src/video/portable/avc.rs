//! MP4 AVC samples use sized NAL units. Android's decoder expects start codes,
//! including on each parameter set in the two codec initialization buffers.

use std::{
	collections::VecDeque,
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

// MediaCodec may return the canonical component or an OMX alias. Qualcomm
// and MediaTek can return opaque AVC surfaces even when YUV was requested.
pub(super) fn private_reader(name: &str) -> bool {
	let mut parts = name.split('.');
	let (Some(api), Some(vendor)) = (parts.next(), parts.next()) else {
		return false;
	};
	if !(api.eq_ignore_ascii_case("c2") || api.eq_ignore_ascii_case("omx"))
		|| !["qti", "qcom", "mtk"]
			.iter()
			.any(|v| vendor.eq_ignore_ascii_case(v))
	{
		return false;
	}
	let mut avc = false;
	let mut decoder = false;
	for part in parts {
		if part.eq_ignore_ascii_case("sw") || part.eq_ignore_ascii_case("software") {
			return false;
		}
		avc |= part.eq_ignore_ascii_case("avc")
			|| part.eq_ignore_ascii_case("h264")
			|| part.eq_ignore_ascii_case("avcsmooth");
		decoder |= part.eq_ignore_ascii_case("decoder");
	}
	avc && decoder
}

pub(super) fn retry_reclaimed<T>(mut attempt: impl FnMut(bool) -> Result<T>) -> Result<T> {
	match attempt(false) {
		Err(AvError::CodecErrorReclaimed) => attempt(true),
		result => result,
	}
}

// Symphonia's MP4 demuxer supplies decode times, not composition offsets.
// Assign those time slots in MediaCodec's display order, not input order.
pub(super) struct DisplayClock {
	times: Option<VecDeque<f64>>,
	last:  Option<FramePosition>,
}

impl DisplayClock {
	pub fn new(mp4: bool) -> Self {
		Self { times: mp4.then(VecDeque::new), last: None }
	}

	pub fn submit(&mut self, time: f64) -> Result<()> {
		if let Some(times) = &mut self.times {
			if times.len() >= 256 {
				return Err(AvError::Decode("AVC decoder stopped returning frames".into()));
			}
			times.push_back(time);
		}
		Ok(())
	}

	pub fn present(&mut self, codec_time: f64) -> FramePosition {
		let secs = self
			.times
			.as_mut()
			.and_then(VecDeque::pop_front)
			.unwrap_or(codec_time);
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

	pub fn set_playback(&self, playback: bool) {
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
		self.stopped.load(Ordering::Relaxed)
			|| self.seeks.load(Ordering::Relaxed) != 0
			|| (self.playback.load(Ordering::Relaxed) && self.pauses.load(Ordering::Relaxed) != 0)
	}

	pub fn fallback(&self, software: &mut bool, reason: &AvError) -> bool {
		if *software || self.interrupted() || matches!(reason, AvError::CodecErrorReclaimed) {
			return false;
		}
		*software = true;
		true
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
			Self::Resume(p) => p.secs,
			Self::Previous(p) => (p.secs - 0.000001).max(0.0),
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

pub(super) fn read_packet(
	format: &mut dyn FormatReader,
) -> std::result::Result<Option<symphonia::core::packet::Packet>, symphonia::core::errors::Error> {
	match format.next_packet() {
		// A live Matroska segment has no declared end. The EBML reader
		// reaches physical EOF looking for the next element header.
		Err(symphonia::core::errors::Error::IoError(err))
			if err.kind() == std::io::ErrorKind::UnexpectedEof
				&& format.format_info().format
					== symphonia::core::formats::well_known::FORMAT_ID_MKV
				&& format
					.default_track(super::TrackType::Video)
					.is_some_and(|t| t.duration.is_none()) =>
		{
			Ok(None)
		},
		result => result,
	}
}

type Reader = Option<Box<dyn FormatReader>>;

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
			let reader = format.as_mut().ok_or(AvError::NoVideoTrack)?;
			let mut idr = None;
			loop {
				control.check()?;
				let Some(packet) =
					read_packet(reader.as_mut()).map_err(|e| AvError::Decode(e.to_string()))?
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
	fn mp4_resume_follows_display_order_across_reordered_samples() {
		let mut clock = DisplayClock::new(true);
		for time in [0.0, 1.0, 2.0, 3.0] {
			clock.submit(time).unwrap();
		}
		let mut output = [0, 2, 3, 1].into_iter();
		let next = replay_until(Replay::Resume(2.0.into()), || {
			Ok(output.next().map(|id| RgbaFrame {
				width:    1,
				height:   1,
				pixels:   [id; 4].into(),
				position: clock.present(f64::from(id)),
			}))
		})
		.unwrap()
		.unwrap();
		assert_eq!((next.position.secs, next.pixels[0]), (3.0, 1));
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
		let pick = |request| {
			let mut clock = DisplayClock::new(false);
			let mut frames = [0.0, 1.0, 1.0, 1.0, 2.0].into_iter().enumerate();
			replay_until(request, || {
				Ok(frames.next().map(|(id, secs)| RgbaFrame {
					width:    1,
					height:   1,
					pixels:   [id as u8; 4].into(),
					position: clock.present(secs),
				}))
			})
			.unwrap()
			.unwrap()
		};
		let first = pick(Replay::Seek(1.0));
		let second = pick(Replay::Resume(first.position));
		let third = pick(Replay::Resume(second.position));
		assert_eq!([first.pixels[0], second.pixels[0], third.pixels[0]], [1, 2, 3]);
		assert_eq!(pick(Replay::Previous(third.position)).pixels[0], 2);
		assert_eq!(pick(Replay::Resume(third.position)).pixels[0], 4);
	}

	#[test]
	fn pause_interrupts_preroll_but_not_an_explicit_seek() {
		let control = Control::default();
		control.set_playback(true);
		let mut frames = [0.0, 1.0, 2.0].into_iter();
		let mut next = || {
			control.check()?;
			Ok(frames.next().map(|secs| RgbaFrame {
				width:    1,
				height:   1,
				pixels:   [0; 4].into(),
				position: secs.into(),
			}))
		};
		let result = replay_until(Replay::Resume(1.0.into()), || {
			let frame = next()?;
			control.enqueue_pause();
			Ok(frame)
		});
		assert!(result.is_err());
		control.set_playback(false);
		assert_eq!(
			replay_until(Replay::Seek(1.0), &mut next)
				.unwrap()
				.unwrap()
				.position
				.secs,
			1.0
		);
		control.begin_pause();
		control.set_playback(true);
		assert_eq!(next().unwrap().unwrap().position.secs, 2.0);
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
			.args(["-c", "copy", "-f", "matroska", "pipe:1"])
			.output()
			.unwrap();
		fs::remove_file(moved).unwrap();
		assert!(mkv.status.success());
		fs::write(&path, mkv.stdout).unwrap();
		let mut reader = SymphoniaVideoStream::open_format(&MediaSource::path(&path)).unwrap();
		let track = reader.default_track(TrackType::Video).unwrap();
		let (id, tb) = (track.id, track.time_base);
		let first = reader.next_packet().unwrap().unwrap();
		let mut count = 1;
		while read_packet(reader.as_mut()).unwrap().is_some() {
			count += 1;
		}
		assert_eq!(count, 120);
		fs::remove_file(&path).unwrap();
		let mut format = Some(reader);
		seek_idr(&mut format, id, tb, 0.0, 4, &Control::default()).unwrap();
		assert_eq!(format.unwrap().next_packet().unwrap().unwrap().data, first.data);
	}

	#[test]
	fn qualcomm_and_mediatek_hardware_and_omx_aliases_need_private_images() {
		for name in [
			"c2.qti.avc.decoder",
			"c2.qcom.avc.decoder.low_latency",
			"OMX.qcom.video.decoder.avc",
			"omx.QTI.video.decoder.h264",
			"c2.mtk.avc.decoder",
			"OMX.MTK.VIDEO.DECODER.AVC",
		] {
			assert!(private_reader(name), "{name}");
		}
		for name in [
			"c2.android.avc.decoder",
			"OMX.google.h264.decoder",
			"OMX.qcom.video.decoder.avc.sw",
			"c2.qti.sw.avc.decoder",
			"c2.mtk.avc.decoder.software",
			"OMX.MTK.VIDEO.ENCODER.AVC",
			"c2.mtk.hevc.decoder",
			"c2.mtkx.avc.decoder",
			"c2.exynos.avc.decoder",
			"c2.qti.hevc.decoder",
			"OMX.qcom.video.encoder.avc",
			"c2.qtip.avc.decoder",
			"",
		] {
			assert!(!private_reader(name), "{name}");
		}
	}

	#[test]
	fn image_fallback_is_sticky_but_not_for_reclamation_or_interruption() {
		let control = Control::default();
		let mut software = false;
		let failure = AvError::Decode("private image unavailable".into());
		assert!(!control.fallback(&mut software, &AvError::CodecErrorReclaimed));
		control.set_playback(true);
		control.enqueue_pause();
		assert!(!control.fallback(&mut software, &failure));
		control.begin_pause();
		control.enqueue_seek();
		assert!(!control.fallback(&mut software, &failure));
		assert!(control.begin_seek());
		assert!(control.fallback(&mut software, &failure));
		assert!(software);
		assert!(!control.fallback(&mut software, &failure));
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
}
