use symphonia::core::io::{BitReaderLtr, ReadBitsLtr};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Crop {
	pub coded:   (u32, u32),
	pub visible: (i32, i32),
	pub origin:  (i32, i32),
}

fn ue(bits: &mut BitReaderLtr<'_>) -> Option<u32> {
	let zeros = bits.read_unary_zeros_capped(32).ok()?;
	let base = 1u32.checked_shl(zeros)? - 1;
	Some(base + bits.read_bits_leq32(zeros).ok()?)
}

fn scaling_list(bits: &mut BitReaderLtr<'_>, size: usize) -> Option<()> {
	let mut scale = 8;
	for _ in 0..size {
		let code = ue(bits)?;
		let delta = match code {
			0..=256 if code.is_multiple_of(2) => -(code as i32 / 2),
			1..=253 => code.div_ceil(2) as i32,
			_ => return None,
		};
		scale = (scale + delta) & 255;
		if scale == 0 {
			break;
		}
	}
	Some(())
}

fn prefix<'a>(payload: &[u8], rbsp: &'a mut [u8]) -> Option<&'a [u8]> {
	let mut bytes = payload.iter().copied();
	let mut zeros = 0;
	let mut len = 0;
	for dst in rbsp.iter_mut() {
		let Some(mut byte) = bytes.next() else { break };
		if zeros == 2 {
			if byte < 3 {
				return None;
			}
			if byte == 3 {
				byte = bytes.next().filter(|&b| b <= 3)?;
				zeros = 0;
			}
		}
		zeros = if byte == 0 { zeros + 1 } else { 0 };
		*dst = byte;
		len += 1;
	}
	Some(&rbsp[..len])
}

pub(super) fn picture_ids(nal: &[u8]) -> Option<(u8, u8)> {
	let mut buf = [0; 4];
	let mut bits = BitReaderLtr::new(prefix(nal.get(1..)?, &mut buf)?);
	let picture = ue(&mut bits)?.try_into().ok()?;
	let sequence = ue(&mut bits)?;
	(sequence < 32).then_some((picture, sequence as u8))
}

pub(super) fn slice_picture(nal: &[u8]) -> Option<u8> {
	let mut buf = [0; 12];
	let mut bits = BitReaderLtr::new(prefix(nal.get(1..)?, &mut buf)?);
	ue(&mut bits)?; // first_mb_in_slice
	let slice_type = ue(&mut bits)?;
	if slice_type > 9 || (nal[0] & 0x1f == 5 && !matches!(slice_type, 2 | 4 | 7 | 9)) {
		return None;
	}
	ue(&mut bits)?.try_into().ok()
}

pub(super) fn sequence(nal: &[u8]) -> Option<(u8, Option<Crop>)> {
	let (&header, payload) = nal.split_first()?;
	if header & 0x9f != 7 || header & 0x60 == 0 {
		return None;
	}
	let mut rbsp = [0u8; 4096];
	let [profile, constraints, _, data @ ..] = prefix(payload, &mut rbsp)? else {
		return None;
	};
	let mut bits = BitReaderLtr::new(data);
	let id = ue(&mut bits)?;
	if constraints & 3 != 0 || id > 31 {
		return None;
	}
	Some((id as u8, crop(*profile, bits)))
}

fn crop(profile: u8, mut bits: BitReaderLtr<'_>) -> Option<Crop> {
	let chroma = match profile {
		66 | 77 | 88 => 1,
		44 | 83 | 86 | 100 | 110 | 118 | 122 | 128 | 134 | 135 | 138 | 139 | 244 => {
			let chroma = ue(&mut bits)?;
			if chroma == 3 {
				bits.ignore_bits(1).ok()?; // separate_colour_plane_flag
			}
			if chroma > 3 || ue(&mut bits)? > 6 || ue(&mut bits)? > 6 {
				return None;
			}
			bits.ignore_bits(1).ok()?;
			if bits.read_bool().ok()? {
				let count = if chroma == 3 { 12 } else { 8 };
				for i in 0..count {
					if bits.read_bool().ok()? {
						scaling_list(&mut bits, if i < 6 { 16 } else { 64 })?;
					}
				}
			}
			chroma
		},
		_ => return None,
	};
	if ue(&mut bits)? > 12 {
		return None;
	}
	let pic_order_cnt_type = ue(&mut bits)?;
	match pic_order_cnt_type {
		0 if ue(&mut bits)? <= 12 => {},
		1 => {
			bits.ignore_bits(1).ok()?;
			ue(&mut bits)?;
			ue(&mut bits)?;
			let cycle = u8::try_from(ue(&mut bits)?).ok()?;
			for _ in 0..cycle {
				ue(&mut bits)?;
			}
		},
		2 => {},
		_ => return None,
	}
	ue(&mut bits)?; // max_num_ref_frames
	bits.ignore_bits(1).ok()?;
	let width = ue(&mut bits)?.checked_add(1)?.checked_mul(16)?;
	let rows = ue(&mut bits)?.checked_add(1)?;
	let fields = if bits.read_bool().ok()? {
		1
	} else {
		bits.ignore_bits(1).ok()?;
		2
	};
	let height = rows.checked_mul(16 * fields)?;
	bits.ignore_bits(1).ok()?;
	let (left, right, top, bottom) = if bits.read_bool().ok()? {
		let dx = if matches!(chroma, 1 | 2) { 2 } else { 1 };
		let dy = if chroma == 1 { 2 * fields } else { fields };
		(
			ue(&mut bits)?.checked_mul(dx)?,
			ue(&mut bits)?.checked_mul(dx)?,
			ue(&mut bits)?.checked_mul(dy)?,
			ue(&mut bits)?.checked_mul(dy)?,
		)
	} else {
		(0, 0, 0, 0)
	};
	bits.read_bool().ok()?; // vui_parameters_present_flag
	let w = width.checked_sub(left)?.checked_sub(right)?;
	let h = height.checked_sub(top)?.checked_sub(bottom)?;
	if w == 0 || h == 0 {
		return None;
	}
	Some(Crop {
		coded:   (width, height),
		visible: (w.try_into().ok()?, h.try_into().ok()?),
		origin:  (left.try_into().ok()?, top.try_into().ok()?),
	})
}

#[cfg(test)]
mod tests {
	use std::mem::MaybeUninit;

	use super::super::{Config, START, write_sample};

	#[test]
	fn replacement_keeps_other_picture_sets_on_the_updated_sequence() {
		let pps0: &[u8] = &[0, 6, 0x68, 0xeb, 0xc0, 0xec, 0xb2, 0x2c];
		let pps1: &[u8] = &[0, 6, 0x68, 0x5a, 0xf0, 0x3b, 0x2c, 0x8b];
		let header: &[u8] = &[
			1, 100, 0, 22, 0xfd, 0xe1, 0, 12, 0x67, 0x64, 0, 0x16, 0xac, 0xb2, 0x01, 0x20, 0x7f, 0xc7,
			0x44, 0xa0, 2,
		];
		let mut avcc = Vec::<u8>::with_capacity(header.len() + pps0.len() + pps1.len());
		avcc.extend_from_slice(header);
		avcc.extend_from_slice(pps0);
		avcc.extend_from_slice(pps1);
		let config = Config::parse(&avcc).unwrap();
		let replacement_tracker = config.crop_tracker();
		let sps: &[u8] = &[
			0, 28, 0x67, 0x64, 0, 0x16, 0xac, 0xb2, 0x01, 0x20, 0x7f, 0x89, 0x31, 0x4b, 0x80, 0x88, 0,
			0, 3, 0, 8, 0, 0, 3, 1, 0, 0x78, 0xb1, 0x72, 0x40,
		];
		let mut packet = Vec::<u8>::with_capacity(sps.len() + pps0.len() + 4);
		packet.extend_from_slice(sps);
		packet.extend_from_slice(pps0);
		packet.extend_from_slice(&[0, 2, 0x65, 0xb8]);
		let next = config
			.replacement_tracked(&packet, &replacement_tracker)
			.unwrap();
		assert_eq!(next.sps.strip_prefix(&START), Some(&sps[2..]));
		assert_eq!(next.pps.len(), config.pps.len());
		let mut unit = Vec::<u8>::with_capacity(START.len() + pps0.len() - 2);
		unit.extend_from_slice(&START);
		for pps in [pps0, pps1] {
			unit.truncate(START.len());
			unit.extend_from_slice(&pps[2..]);
			assert!(next.pps.starts_with(&unit) || next.pps.ends_with(&unit));
		}

		let mut tracker = next.crop_tracker();
		let mut dst = [MaybeUninit::uninit(); 6];
		let slice = [0, 2, 0x41, 0xd0];
		let sample = write_sample(&slice, next.length_size, &mut dst, Some(&mut tracker)).unwrap();
		assert_eq!(sample.sequence.unwrap().origin, (16, 8));
	}
}
