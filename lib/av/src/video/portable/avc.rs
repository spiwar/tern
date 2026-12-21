//! MP4 AVC samples use sized NAL units. Android's decoder expects start codes,
//! including on each parameter set in the two codec initialization buffers.

use std::mem::MaybeUninit;

use super::{AvError, Result, RgbaFrame};

const START: [u8; 4] = [0, 0, 0, 1];

pub(super) fn retry_reclaimed<T>(mut attempt: impl FnMut(bool) -> Result<T>) -> Result<T> {
	match attempt(false) {
		Err(AvError::CodecErrorReclaimed) => attempt(true),
		result => result,
	}
}

pub(super) fn replay_until(
	target: f64,
	mut next: impl FnMut() -> Result<Option<RgbaFrame>>,
) -> Result<Option<RgbaFrame>> {
	while let Some(frame) = next()? {
		if frame.pts_secs >= target {
			return Ok(Some(frame));
		}
	}
	Ok(None)
}

#[cfg(target_os = "android")]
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
			let next = replay_until(last, || {
				Ok(frames.next().map(|pts_secs| RgbaFrame {
					width: 1,
					height: 1,
					pixels: [0; 4].into(),
					pts_secs,
				}))
			})
			.unwrap();
			assert_eq!(next.map(|frame| frame.pts_secs), Some(1.0));
			assert_eq!(frames.next(), Some(2.0));
		}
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
	fn android_interleaved_chroma_reads_only_the_requested_component() {
		let y = [128; 4];
		let uv = [16, 240, 240, 16];
		let convert = super::super::yuv420_8bit_to_rgba8;
		let image = convert(4, 1, 2, true, false, &y, 4, &uv, 4, &uv[1..], 4).unwrap();
		assert!(image[0] > image[2]);
		assert!(image[8] < image[10]);
	}
}
