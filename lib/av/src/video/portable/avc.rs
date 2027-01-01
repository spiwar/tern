//! MP4 AVC samples use sized NAL units. Android's decoder expects start codes,
//! including on each parameter set in the two codec initialization buffers.

use std::mem::MaybeUninit;

use symphonia::core::{
	errors::{Error, SeekErrorKind},
	formats::{FormatReader, SeekMode, SeekTo},
	packet::Packet,
	units::{Time, TimeBase, Timestamp},
};

use crate::AvError;

const START: [u8; 4] = [0, 0, 0, 1];

pub(super) const YUV_420_888: i32 = 35;
pub(super) const YV12: i32 = i32::from_le_bytes(*b"YV12");
pub(super) const MAX_RECOVERY_PACKETS: usize = 32;
pub(super) const MAX_RECOVERY_BYTES: usize = 8 << 20;

/// Covers a 250-frame GOP (x264's default).
pub(super) const MAX_SEEK_SAMPLES: usize = 300;
/// [`MAX_SEEK_SAMPLES`] plus the audio packets between them.
const MAX_SEEK_PACKETS: usize = 1024;
const MAX_SEEK_ATTEMPTS: usize = 4;

pub(super) struct Initial {
	samples: Option<Vec<(Vec<u8>, u64)>>,
	bytes:   usize,
}

impl Initial {
	pub(super) fn new() -> Self {
		Self { samples: Some(Vec::new()), bytes: 0 }
	}

	pub(super) fn push(&mut self, data: &[u8], pts: u64) {
		let bytes = self.bytes.saturating_add(data.len());
		let overflow = match &self.samples {
			Some(samples) => samples.len() >= MAX_RECOVERY_PACKETS || bytes > MAX_RECOVERY_BYTES,
			None => return,
		};
		if overflow {
			self.disable();
			return;
		}
		if let Some(samples) = &mut self.samples {
			samples.push((data.to_vec(), pts));
		}
		self.bytes = bytes;
	}

	pub(super) fn can_replay(&self) -> bool {
		self
			.samples
			.as_ref()
			.is_some_and(|samples| !samples.is_empty())
	}

	pub(super) fn is_active(&self) -> bool {
		self.samples.is_some()
	}

	pub(super) fn take(&mut self) -> Option<Vec<(Vec<u8>, u64)>> {
		self.bytes = 0;
		self.samples.take()
	}

	pub(super) fn disable(&mut self) {
		self.samples = None;
		self.bytes = 0;
	}
}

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

pub(super) fn yuv420_geometry(
	format: i32,
	planes: i32,
	(left, top, right, bottom): (i32, i32, i32, i32),
	y_pixel: i32,
	u_pixel: i32,
	v_pixel: i32,
) -> Option<(u32, u32, usize)> {
	if !matches!(format, YUV_420_888 | YV12)
		|| planes != 3
		|| left < 0
		|| top < 0
		|| right <= left
		|| bottom <= top
		|| y_pixel != 1
		|| !matches!(u_pixel, 1 | 2)
		|| u_pixel != v_pixel
		|| (format == YV12 && u_pixel != 1)
	{
		return None;
	}
	Some(((right - left) as u32, (bottom - top) as u32, u_pixel as usize))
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

#[cfg_attr(
	not(target_os = "android"),
	allow(dead_code, reason = "only the Android decoder seeks AVC")
)]
pub(super) fn mp4_seek(
	format: &mut dyn FormatReader,
	track: u32,
	base: Option<TimeBase>,
	target: f64,
	exact_dts: Option<i64>,
	length_size: usize,
) -> super::Result<()> {
	let mut time = exact_dts
		.and_then(|dts| base.and_then(|tb| tb.calc_time(Timestamp::from(dts))))
		.unwrap_or_else(|| Time::try_from_secs_f64(target.max(0.0)).unwrap_or_default());
	let mut error = None;
	for attempt in 0..MAX_SEEK_ATTEMPTS {
		let result = if attempt == 0
			&& let Some(dts) = exact_dts
		{
			seek_ts(format, track, Timestamp::from(dts))
		} else {
			seek_time(format, track, base, time)
		};
		match result {
			Ok(()) => {
				error = None;
				break;
			},
			Err(err)
				if attempt + 1 < MAX_SEEK_ATTEMPTS
					&& matches!(&err, Error::SeekError(SeekErrorKind::OutOfRange)) =>
			{
				match earlier_seek_time(&*format, time) {
					Some(earlier) => time = earlier,
					None => {
						error = Some(err);
						break;
					},
				}
			},
			Err(err) => {
				error = Some(err);
				break;
			},
		}
	}
	if let Some(err) = error {
		return Err(seek_error(err));
	}

	let mut fallback = time;
	let mut packets = 0;
	let mut candidate = None;
	let mut previous = None;
	for _ in 0..MAX_SEEK_SAMPLES {
		let Some(packet) = next_video_packet(format, track, &mut packets)? else {
			break;
		};
		let pts = packet.pts;
		if is_idr(&packet.data, length_size) {
			candidate = Some(pts);
			break;
		}
		if pts <= Timestamp::ZERO {
			fallback = Time::ZERO;
			break;
		}
		if previous.is_some_and(|prev| pts >= prev) {
			break;
		}
		previous = Some(pts);
		seek_ts(format, track, Timestamp::from(pts.get() - 1)).map_err(seek_error)?;
	}

	match candidate {
		Some(ts) => seek_ts(format, track, ts),
		None => seek_time(format, track, base, fallback),
	}
	.map_err(seek_error)?;
	Ok(())
}

fn seek_time(
	format: &mut dyn FormatReader,
	track: u32,
	base: Option<TimeBase>,
	time: Time,
) -> std::result::Result<(), Error> {
	match base.and_then(|tb| tb.calc_timestamp(time)) {
		Some(ts) => seek_ts(format, track, ts),
		None => format
			.seek(SeekMode::Coarse, SeekTo::Time { time, track_id: Some(track) })
			.map(|_| ()),
	}
}

fn seek_ts(
	format: &mut dyn FormatReader,
	track: u32,
	ts: Timestamp,
) -> std::result::Result<(), Error> {
	format
		.seek(SeekMode::Coarse, SeekTo::Timestamp { ts, track_id: track })
		.map(|_| ())
}

fn seek_error(err: Error) -> AvError {
	AvError::Decode(format!("Android AVC MP4 seek: {err}"))
}

fn seekable_limit(format: &dyn FormatReader) -> Option<Time> {
	let end = format
		.tracks()
		.iter()
		.filter_map(|track| {
			let tb = track.time_base?;
			let duration = track.duration?;
			if duration.is_zero() {
				return None;
			}
			tb.calc_duration(duration)
		})
		.min()?;
	Time::try_from_nanos_i128(end.as_nanos().saturating_sub(1).max(0))
}

fn earlier_seek_time(format: &dyn FormatReader, time: Time) -> Option<Time> {
	if let Some(limit) = seekable_limit(format)
		&& limit < time
	{
		return Some(limit);
	}
	let nanos = time.as_nanos();
	if nanos <= 0 {
		return None;
	}
	let step = 1_000_000_000i128.min(nanos);
	Time::try_from_nanos_i128(nanos - step)
}

fn next_video_packet(
	format: &mut dyn FormatReader,
	track: u32,
	packets: &mut usize,
) -> super::Result<Option<Packet>> {
	while *packets < MAX_SEEK_PACKETS {
		*packets += 1;
		match format.next_packet() {
			Ok(Some(packet)) if packet.track_id == track => return Ok(Some(packet)),
			Ok(Some(_)) => {},
			Ok(None) => return Ok(None),
			Err(err) => return Err(seek_error(err)),
		}
	}
	Ok(None)
}

fn is_idr(mut data: &[u8], length_size: usize) -> bool {
	while let Some(nal) = unit(&mut data, length_size) {
		if nal[0] & 0x1f == 5 {
			return true;
		}
	}
	false
}

#[cfg(test)]
mod tests {
	use super::*;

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
	fn android_interleaved_chroma_reads_only_the_requested_component() {
		let y = [128; 4];
		let uv = [16, 240, 240, 16];
		let convert = super::super::yuv420_8bit_to_rgba8;
		let image = convert(4, 1, 2, true, false, &y, 4, &uv, 4, &uv[1..], 4).unwrap();
		assert!(image[0] > image[2]);
		assert!(image[8] < image[10]);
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

	#[test]
	fn android_accepts_requested_yuv_with_vendor_yv12_and_rejects_invalid_chroma() {
		let crop = (0, 0, 16, 8);
		assert_eq!(yuv420_geometry(35, 3, crop, 1, 2, 2), Some((16, 8, 2)));
		assert_eq!(yuv420_geometry(842094169, 3, crop, 1, 1, 1), Some((16, 8, 1)));
		assert_eq!(yuv420_geometry(842094169, 3, crop, 1, 2, 2), None);
		assert_eq!(yuv420_geometry(35, 3, crop, 1, 1, 2), None);
		assert_eq!(yuv420_geometry(35, 3, crop, 2, 2, 2), None);
		assert_eq!(yuv420_geometry(35, 3, crop, 1, 0, 0), None);
		assert_eq!(yuv420_geometry(36, 3, crop, 1, 2, 2), None);
		assert_eq!(yuv420_geometry(35, 2, crop, 1, 2, 2), None);
		assert_eq!(yuv420_geometry(35, 3, (-1, 0, 16, 8), 1, 2, 2), None);
		assert_eq!(yuv420_geometry(35, 3, (0, 0, 0, 8), 1, 2, 2), None);
	}

	#[test]
	fn android_initial_samples_replay_once_with_pts() {
		let mut initial = Initial::new();
		assert!(!initial.can_replay());
		assert!(initial.is_active());
		let sample = [0, 0, 0, 2, 0x41, 0x9a];
		initial.push(&sample, 7);
		assert!(initial.can_replay());
		assert!(initial.is_active());
		assert_eq!(initial.take(), Some(vec![(sample.to_vec(), 7)]));
		assert!(!initial.can_replay());
		assert!(!initial.is_active());
		assert_eq!(initial.take(), None);
	}

	#[test]
	fn android_initial_samples_are_bounded() {
		let mut initial = Initial::new();
		for pts in 0..MAX_RECOVERY_PACKETS as u64 {
			initial.push(&[1], pts);
		}
		assert!(initial.can_replay());
		initial.push(&[2], 99);
		assert!(!initial.can_replay());
		assert!(!initial.is_active());
		assert_eq!(initial.take(), None);
		let mut taken = Initial::new();
		taken.push(&[3], 1);
		assert_eq!(taken.take().unwrap().len(), 1);
		assert!(!taken.can_replay());
		assert!(!taken.is_active());
	}

	#[test]
	fn android_initial_samples_disabled_stream_needs_fresh_initial() {
		let mut initial = Initial::new();
		initial.push(&[1], 8);
		initial.disable();
		assert!(!initial.can_replay());
		assert!(!initial.is_active());
		initial.push(&[2], 9);
		assert!(!initial.can_replay());
		assert!(!initial.is_active());
		assert_eq!(initial.take(), None);
		let mut fresh = Initial::new();
		assert!(!fresh.can_replay());
		assert!(fresh.is_active());
		fresh.push(&[3], 10);
		assert!(fresh.can_replay());
		assert_eq!(fresh.take(), Some(vec![(vec![3], 10)]));
		assert!(!fresh.can_replay());
	}

	#[test]
	fn android_mp4_seek_detects_only_idr_units() {
		let sample = |nal: &[u8]| {
			let mut data = (nal.len() as u32).to_be_bytes().to_vec();
			data.extend_from_slice(nal);
			data
		};
		assert!(is_idr(&sample(&[0x65, 0x88]), 4));
		assert!(!is_idr(&sample(&[0x41, 0xb0]), 4));
		assert!(!is_idr(&sample(&[0x41, 0x4c]), 4));
		assert!(!is_idr(&sample(&[0x41, 0xc0]), 4));
		assert!(!is_idr(&sample(&[0x41, 0xa0]), 4));
		assert!(!is_idr(&sample(&[0x67, 0x42]), 4));
		let mut idr = sample(&[0x67, 0x42]);
		idr.extend_from_slice(&sample(&[0x68, 0xce]));
		idr.extend_from_slice(&sample(&[0x65, 0x88]));
		assert!(is_idr(&idr, 4));
		assert!(!is_idr(&[], 4));
		assert!(!is_idr(&[0, 0, 0, 2, 0x41], 4));
	}
}
