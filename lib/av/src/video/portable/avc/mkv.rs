use std::io::{self, Seek, SeekFrom};

use symphonia::core::io::{MediaSource, MediaSourceStream, ReadBytes, SeekBuffered};

const SEGMENT: u64 = 0x1853_8067;
const CLUSTER: u64 = 0x1f43_b675;
const BLOCK_GROUP: u64 = 0xa0;

fn vint(source: &mut MediaSourceStream<'_>) -> io::Result<(u64, u64)> {
	let first = source.read_byte()?;
	if first == 0 {
		return Err(io::ErrorKind::InvalidData.into());
	}
	let extra = first.leading_zeros();
	let mut value = u64::from(first);
	for _ in 0..extra {
		value = (value << 8) | u64::from(source.read_byte()?);
	}
	Ok((value, 1 << (7 * (extra + 1))))
}

pub(super) fn at_boundary(
	source: &mut MediaSourceStream<'_>,
	control: &super::Control,
) -> io::Result<bool> {
	let end = source.pos();
	if source.byte_len() != Some(end) {
		return Ok(false);
	}
	source.rewind()?;
	let mut open = false;
	while source.pos() < end {
		if control.interrupted() {
			return Err(io::ErrorKind::Interrupted.into());
		}
		let (id, _) = vint(source)?;
		let (raw, marker) = vint(source)?;
		let size = raw - marker;
		if size == marker - 1 {
			if !matches!(id, SEGMENT | CLUSTER) {
				return Ok(false);
			}
			open = true;
			continue;
		}
		if size > end - source.pos() {
			return Ok(false);
		}
		let next = source.pos() + size;
		if next == end && matches!(id, SEGMENT | CLUSTER | BLOCK_GROUP) {
			continue;
		}
		if size <= source.unread_buffer_len() as u64 {
			source.seek_buffered(next);
		} else {
			source.seek(SeekFrom::Start(next))?;
		}
	}
	Ok(open)
}
