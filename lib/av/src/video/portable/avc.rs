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

mod sps;

const START: [u8; 4] = [0, 0, 0, 1];
const MAX_CSD: usize = 64 * 1024;
const REORDER_WINDOW: u64 = 256;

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

#[derive(Debug, Default)]
pub(super) struct CodecCrop {
	pub edges: [Option<i32>; 4],
	sequence:  Option<sps::Crop>,
}

impl CodecCrop {
	// PRIVATE AImages can report the visible extent but reset its origin to
	// zero. MediaCodec's right and bottom are inclusive, unlike AImage's.
	pub fn private_rect(
		&self,
		[x, y, right, bottom]: [i32; 4],
		(width, height): (u32, u32),
	) -> Option<[i32; 4]> {
		if x < 0 || y < 0 || right <= x || bottom <= y {
			return None;
		}
		let visible = (right - x, bottom - y);
		let (left, top, end_x, end_y) = match self.edges {
			[None, None, None, None] => (x, y, right, bottom),
			[Some(l), Some(t), Some(r), Some(b)] => {
				if l < 0 || t < 0 {
					return None;
				}
				(l, t, r.checked_add(1)?, b.checked_add(1)?)
			},
			_ => return None,
		};
		if (end_x.checked_sub(left)?, end_y.checked_sub(top)?) != visible {
			return None;
		}
		let agrees = (x, y) == (0, 0) || (x, y) == (left, top);
		if let Some(sps) = self.sequence {
			let full_surface = width >= sps.coded.0 && height >= sps.coded.1;
			let (l, t) = sps.origin;
			let (w, h) = sps.visible;
			let aliases = [(0, 0), (l, t), (t, l)];
			// At an SPS change MediaTek can transpose the origin but leave
			// the far edges at the zero-origin width and height.
			let truncated = visible != sps.visible
				&& self.edges[0].is_some()
				&& agrees
				&& (left, top) == (t, l)
				&& (end_x, end_y) == sps.visible;
			if truncated && !full_surface {
				return None;
			}
			if full_surface
				&& (truncated
					|| (visible == sps.visible
						&& aliases.contains(&(left, top))
						&& aliases.contains(&(x, y))))
			{
				return Some([l, t, l.checked_add(w)?, t.checked_add(h)?]);
			}
		}
		(agrees && end_x as u32 <= width && end_y as u32 <= height)
			.then_some([left, top, end_x, end_y])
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

#[derive(Clone, Default)]
struct ParameterSets {
	sequences: Vec<Option<sps::Crop>>,
	pictures:  Vec<Option<u8>>,
}

impl ParameterSets {
	fn update(&mut self, nal: &[u8]) -> bool {
		match nal[0] & 0x1f {
			7 => {
				let Some((id, crop)) = sps::sequence(nal) else {
					return false;
				};
				let index = usize::from(id);
				if self.sequences.len() <= index {
					self.sequences.resize(index + 1, None);
				}
				self.sequences[index] = crop;
				crop.is_some()
			},
			8 => {
				let Some((id, sequence)) = sps::picture_ids(nal) else {
					return false;
				};
				let index = usize::from(id);
				if self.pictures.len() <= index {
					self.pictures.resize(index + 1, None);
				}
				self.pictures[index] = Some(sequence);
				true
			},
			_ => false,
		}
	}

	fn slice_crop(&self, nal: &[u8]) -> Option<sps::Crop> {
		let id = sps::slice_picture(nal)?;
		let sequence = (*self.pictures.get(usize::from(id))?)?;
		*self.sequences.get(usize::from(sequence))?
	}
}

pub(super) struct Config {
	pub length_size: usize,
	pub sps:         Vec<u8>,
	pub pps:         Vec<u8>,
	sets:            ParameterSets,
	active:          Option<sps::Crop>,
}

// MediaCodec returns the input timestamp with each picture, even when output
// reorders. Give PRIVATE inputs unique tags so duplicate PTS cannot alias.
pub(super) struct CropTracker {
	sets:          ParameterSets,
	tag:           u64,
	pending:       Vec<(u64, u64, Option<sps::Crop>, u64)>,
	sequence_nals: Vec<Option<Vec<u8>>>,
	picture_nals:  Vec<Option<Vec<u8>>>,
	pictures:      u64,
}

impl CropTracker {
	pub fn submit(&mut self, sample: &Sample, pts: u64) -> super::Result<u64> {
		self.tag += 1;
		if sample.picture {
			self.pictures += 1;
			let pictures = self.pictures;
			self
				.pending
				.retain(|entry| pictures <= entry.3.saturating_add(REORDER_WINDOW));
			self
				.pending
				.push((self.tag, pts, sample.sequence, pictures));
		}
		Ok(self.tag)
	}

	pub fn present(&mut self, tag: u64, crop: &mut CodecCrop) -> super::Result<u64> {
		let index = self
			.pending
			.iter()
			.position(|entry| entry.0 == tag)
			.ok_or_else(|| AvError::Decode("unmatched AVC output timestamp".into()))?;
		let (_, pts, sequence, _) = self.pending.swap_remove(index);
		crop.sequence = sequence;
		Ok(pts)
	}

	fn observe(&mut self, nal: &[u8]) {
		self.sets.update(nal);
		let (nals, id) = match nal[0] & 0x1f {
			7 => (&mut self.sequence_nals, sps::sequence(nal).map(|(id, _)| id)),
			8 => (&mut self.picture_nals, sps::picture_ids(nal).map(|(id, _)| id)),
			_ => return,
		};
		let Some(id) = id else { return };
		let index = usize::from(id);
		if nals.len() <= index {
			nals.resize(index + 1, None);
		}
		if nal.len() <= MAX_CSD {
			nals[index] = Some(nal.to_vec());
		}
	}
}

fn unit<'a>(data: &mut &'a [u8], length_size: usize) -> Option<&'a [u8]> {
	let (size, payload) = data.split_at_checked(length_size)?;
	let len = size.iter().fold(0usize, |n, &b| (n << 8) | usize::from(b));
	let (nal, rest) = payload.split_at_checked(len)?;
	*data = rest;
	(!nal.is_empty()).then_some(nal)
}

fn parameter_sets(data: &mut &[u8], count: u8, sets: &mut ParameterSets) -> Option<Vec<u8>> {
	let mut out = Vec::new();
	for _ in 0..count {
		let nal = unit(data, 2)?;
		sets.update(nal);
		out.extend_from_slice(&START);
		out.extend_from_slice(nal);
	}
	Some(out)
}

// Keep the new sequence first for decoders that allocate from the first SPS.
fn retain_sets<T: Copy>(
	mut old: &[u8],
	out: &mut Vec<u8>,
	previous: &[Option<T>],
	incoming: &mut Vec<Option<T>>,
	id: impl Fn(&[u8]) -> Option<u8>,
) -> Option<()> {
	while !old.is_empty() {
		let payload = old.strip_prefix(&START)?;
		let len = payload
			.windows(START.len())
			.position(|w| w == START)
			.unwrap_or(payload.len());
		let (nal, rest) = payload.split_at(len);
		let replacement = id(nal).and_then(|id| incoming.get(usize::from(id)));
		if !matches!(replacement, Some(Some(_))) {
			if out.len().checked_add(START.len() + nal.len())? > MAX_CSD {
				return None;
			}
			out.extend_from_slice(&START);
			out.extend_from_slice(nal);
		}
		old = rest;
	}
	if incoming.len() < previous.len() {
		incoming.resize(previous.len(), None);
	}
	for (slot, &old) in incoming.iter_mut().zip(previous) {
		if slot.is_none() {
			*slot = old;
		}
	}
	Some(())
}

fn tracked_sets<T: Copy>(
	mut old: &[u8],
	previous: &[Option<T>],
	observed: &[Option<T>],
	observed_nals: &[Option<Vec<u8>>],
	id: impl Fn(&[u8]) -> Option<u8>,
) -> Option<(Vec<u8>, Vec<Option<T>>)> {
	let mut merged = Vec::with_capacity(old.len());
	let mut emitted = vec![false; observed_nals.len()];
	while !old.is_empty() {
		let payload = old.strip_prefix(&START)?;
		let len = payload
			.windows(START.len())
			.position(|w| w == START)
			.unwrap_or(payload.len());
		let (nal, rest) = payload.split_at(len);
		old = rest;
		let index = id(nal).map(usize::from);
		let latest = index
			.and_then(|index| observed_nals.get(index))
			.and_then(|slot| slot.as_ref());
		match (index, latest) {
			(Some(index), Some(latest)) => {
				if !emitted[index] {
					emitted[index] = true;
					merged.extend_from_slice(&START);
					merged.extend_from_slice(latest);
				}
			},
			_ => {
				merged.extend_from_slice(&START);
				merged.extend_from_slice(nal);
			},
		}
	}
	for (index, nal) in observed_nals.iter().enumerate() {
		if emitted[index] {
			continue;
		}
		if let Some(nal) = nal {
			merged.extend_from_slice(&START);
			merged.extend_from_slice(nal);
		}
	}
	let len = previous.len().max(observed.len()).max(observed_nals.len());
	let mut metadata = Vec::with_capacity(len);
	for index in 0..len {
		let slot = if observed_nals.get(index).is_some_and(Option::is_some) {
			observed.get(index).copied().flatten()
		} else {
			previous.get(index).copied().flatten()
		};
		metadata.push(slot);
	}
	Some((merged, metadata))
}

impl Config {
	pub fn parse(data: &[u8]) -> Option<Self> {
		let [1, _, _, _, lengths, sequences, rest @ ..] = data else {
			return None;
		};
		let length_size = usize::from(lengths & 3) + 1;
		let mut data = rest;
		let mut sets = ParameterSets::default();
		let sps = parameter_sets(&mut data, sequences & 31, &mut sets)?;
		let (&pictures, mut data) = data.split_first()?;
		let pps = parameter_sets(&mut data, pictures, &mut sets)?;
		Some(Self { length_size, sps, pps, sets, active: None })
	}

	pub fn replacement(&self, data: &[u8]) -> Option<Self> {
		self.replacement_inner(data, None)
	}

	pub fn replacement_tracked(&self, data: &[u8], tracker: &CropTracker) -> Option<Self> {
		self.replacement_inner(data, Some(tracker))
	}

	fn replacement_inner(&self, data: &[u8], tracker: Option<&CropTracker>) -> Option<Self> {
		let length_size = self.length_size;
		let mut rest = data;
		let mut sets = ParameterSets::default();
		let mut sizes = [0usize; 2];
		let mut picture = None;
		while !rest.is_empty() {
			let nal = unit(&mut rest, length_size)?;
			let kind = nal[0] & 0x1f;
			if nal[0] & 0x80 != 0 || (matches!(kind, 5 | 7 | 8) && nal[0] & 0x60 == 0) {
				return None;
			}
			match kind {
				7 | 8 => {
					let size = &mut sizes[usize::from(kind - 7)];
					*size = size.checked_add(START.len() + nal.len())?;
					if picture.is_some()
						|| *size > MAX_CSD
						|| (kind == 8 && nal.len() < 4)
						|| !sets.update(nal)
					{
						return None;
					}
				},
				5 => {
					if sets.pictures.is_empty() || sets.sequences.is_empty() {
						return None;
					}
					let id = sps::slice_picture(nal)?;
					if picture.replace(id).is_some_and(|previous| previous != id) {
						return None;
					}
				},
				1..=4 | 19..=21 => return None,
				_ => {},
			}
		}
		let id = usize::from(picture?);
		let sequence = (*sets.pictures.get(id)?)?;
		let crop = (*sets.sequences.get(usize::from(sequence))?)?;
		let old = self
			.sets
			.pictures
			.get(id)
			.copied()
			.flatten()
			.unwrap_or(sequence);
		let current = if let Some(current) = self.active {
			current
		} else if let Some(&Some(current)) = self.sets.sequences.get(usize::from(old)) {
			current
		} else {
			let mut known = self.sets.sequences.iter().flatten();
			let first = *known.next()?;
			if known.any(|&other| other != first) {
				return None;
			}
			first
		};
		if crop == current {
			return None;
		}

		let [mut sps, mut pps] = sizes.map(Vec::with_capacity);
		let mut rest = data;
		while !rest.is_empty() {
			let nal = unit(&mut rest, length_size)?;
			let out = match nal[0] & 0x1f {
				7 => &mut sps,
				8 => &mut pps,
				5 => break,
				_ => continue,
			};
			out.extend_from_slice(&START);
			out.extend_from_slice(nal);
		}
		match tracker {
			Some(tracker) => {
				let (old_sps, old_sequences) = tracked_sets(
					&self.sps,
					&self.sets.sequences,
					&tracker.sets.sequences,
					&tracker.sequence_nals,
					|nal| sps::sequence(nal).map(|(id, _)| id),
				)?;
				let (old_pps, old_pictures) = tracked_sets(
					&self.pps,
					&self.sets.pictures,
					&tracker.sets.pictures,
					&tracker.picture_nals,
					|nal| sps::picture_ids(nal).map(|(id, _)| id),
				)?;
				retain_sets(&old_sps, &mut sps, &old_sequences, &mut sets.sequences, |nal| {
					sps::sequence(nal).map(|(id, _)| id)
				})?;
				retain_sets(&old_pps, &mut pps, &old_pictures, &mut sets.pictures, |nal| {
					sps::picture_ids(nal).map(|(id, _)| id)
				})?;
			},
			None => {
				retain_sets(&self.sps, &mut sps, &self.sets.sequences, &mut sets.sequences, |nal| {
					sps::sequence(nal).map(|(id, _)| id)
				})?;
				retain_sets(&self.pps, &mut pps, &self.sets.pictures, &mut sets.pictures, |nal| {
					sps::picture_ids(nal).map(|(id, _)| id)
				})?;
			},
		}
		Some(Self { length_size, sps, pps, sets, active: Some(crop) })
	}

	pub fn private_extent(&self, width: u32, height: u32) -> super::Result<(u32, u32)> {
		let mut extent = (width, height);
		for crop in self.sets.sequences.iter().flatten() {
			if crop.visible == (width as i32, height as i32) {
				extent.0 = extent.0.max(crop.coded.0);
				extent.1 = extent.1.max(crop.coded.1);
			}
		}
		super::admit_dimensions(extent.0, extent.1)?;
		Ok(extent)
	}

	pub fn active_dimensions(&self) -> Option<(u32, u32)> {
		let crop = match self.active {
			Some(crop) => crop,
			None => {
				let mut known = self.sets.sequences.iter().flatten();
				let first = *known.next()?;
				if known.any(|&other| other != first) {
					return None;
				}
				first
			},
		};
		Some((u32::try_from(crop.visible.0).ok()?, u32::try_from(crop.visible.1).ok()?))
	}

	pub fn crop_tracker(&self) -> CropTracker {
		CropTracker {
			sets:          self.sets.clone(),
			tag:           0,
			pending:       Vec::new(),
			sequence_nals: Vec::new(),
			picture_nals:  Vec::new(),
			pictures:      0,
		}
	}
}

pub(super) struct Sample {
	pub len:     usize,
	pub picture: bool,
	sequence:    Option<sps::Crop>,
}

/// Write directly into a dequeued codec buffer, without a frame-sized
/// temporary.
pub(super) fn write_sample(
	mut data: &[u8],
	length_size: usize,
	out: &mut [MaybeUninit<u8>],
	mut tracker: Option<&mut CropTracker>,
) -> Option<Sample> {
	let mut written = 0;
	let mut picture = false;
	let mut sequence = None;
	while !data.is_empty() {
		let nal = unit(&mut data, length_size)?;
		match nal[0] & 0x1f {
			7 | 8 => {
				if let Some(tracker) = &mut tracker {
					tracker.observe(nal);
				}
			},
			1..=5 | 19..=21 if !picture => {
				picture = true;
				if matches!(nal[0] & 0x1f, 1 | 2 | 5 | 19) {
					sequence = tracker.as_ref().and_then(|t| t.sets.slice_crop(nal));
				}
			},
			_ => {},
		}
		for bytes in [&START[..], nal] {
			let (dst, _) = out[written..].split_at_mut_checked(bytes.len())?;
			dst.write_copy_of_slice(bytes);
			written += bytes.len();
		}
	}
	Some(Sample { len: written, picture, sequence })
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
	length_size: usize,
) -> super::Result<()> {
	let mut time = Time::try_from_secs_f64(target.max(0.0)).unwrap_or_default();
	let mut error = None;
	for attempt in 0..MAX_SEEK_ATTEMPTS {
		match seek_time(format, track, base, time) {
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
		let sample = write_sample(&packet, config.length_size, &mut dst, None).unwrap();
		assert_eq!(sample.len, 11);
		assert!(sample.picture);
		// SAFETY: the conversion just initialized all eleven bytes.
		let bytes = dst.map(|b| unsafe { b.assume_init() });
		assert_eq!(bytes, [0, 0, 0, 1, 6, 0, 0, 0, 1, 101, 42]);
		assert!(write_sample(&packet[..6], config.length_size, &mut dst, None).is_none());
		assert!(write_sample(&packet, config.length_size, &mut dst[..10], None).is_none());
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

	#[test]
	fn private_extent_reserves_padding_before_an_origin_change() {
		let config = Config::parse(&[
			1, 100, 0, 22, 0xff, 0xe1, 0, 12, 0x67, 0x64, 0, 0x16, 0xac, 0xb2, 0x01, 0x20, 0x7f, 0xc7,
			0x44, 0xa0, 0,
		])
		.unwrap();
		assert_eq!(config.private_extent(550, 480).unwrap(), (576, 496));
		assert_eq!(config.private_extent(320, 240).unwrap(), (320, 240));
	}

	#[test]
	fn replacement_requires_changed_geometry_and_a_self_contained_idr() {
		let config = Config::parse(&[
			1, 100, 0, 22, 0xfd, 0xe1, 0, 12, 0x67, 0x64, 0, 0x16, 0xac, 0xb2, 0x01, 0x20, 0x7f, 0xc7,
			0x44, 0xa0, 2, 0, 6, 0x68, 0xeb, 0xc0, 0xec, 0xb2, 0x2c, 0, 6, 0x68, 0x5a, 0xf0, 0x3b,
			0x2c, 0x8b,
		])
		.unwrap();
		let sps: &[u8] = &[
			0, 28, 0x67, 0x64, 0, 0x16, 0xac, 0xb2, 0x01, 0x20, 0x7f, 0x89, 0x31, 0x4b, 0x80, 0x88, 0,
			0, 3, 0, 8, 0, 0, 3, 1, 0, 0x78, 0xb1, 0x72, 0x40,
		];
		let pps: &[u8] = &[0, 6, 0x68, 0xeb, 0xc0, 0xec, 0xb2, 0x2c];
		let idr: &[u8] = &[0, 2, 0x65, 0xb8];
		let mut packet: Vec<u8> = Vec::with_capacity(sps.len() + pps.len() + idr.len());
		packet.extend_from_slice(sps);
		packet.extend_from_slice(pps);
		packet.extend_from_slice(idr);
		let next = config.replacement(&packet).unwrap();
		assert_eq!(next.length_size, 2);
		assert_eq!(next.sps.strip_prefix(&START), Some(&sps[2..]));
		assert_eq!(next.pps, config.pps);
		assert_eq!(next.sets.slice_crop(&idr[2..]).unwrap().origin, (16, 8));
		assert_eq!(next.sets.slice_crop(&[0x41, 0xb4]).unwrap().origin, (16, 8));
		assert!(next.replacement(&packet).is_none());
		packet[5] = 23;
		assert!(next.replacement(&packet).is_none());

		let mut without_pps = Vec::with_capacity(sps.len() + idr.len());
		without_pps.extend_from_slice(sps);
		without_pps.extend_from_slice(idr);
		for incomplete in [
			idr,
			&packet[sps.len()..],
			without_pps.as_slice(),
			&packet[..packet.len() - idr.len()],
			&packet[..packet.len() - 1],
		] {
			assert!(config.replacement(incomplete).is_none());
		}
		let slice = sps.len() + pps.len() + 2;
		packet[slice + 1] = 0xb4;
		assert!(config.replacement(&packet).is_none());
		packet[slice..].copy_from_slice(&[0x41, 0xb8]);
		assert!(config.replacement(&packet).is_none());
	}

	#[test]
	fn private_crop_uses_the_sps_only_on_matching_coded_surfaces() {
		let config = Config::parse(&[
			1, 100, 0, 22, 0xff, 0xe1, 0, 28, 0x67, 0x64, 0, 0x16, 0xac, 0xb2, 0x01, 0x20, 0x7f, 0x89,
			0x31, 0x4b, 0x80, 0x88, 0, 0, 3, 0, 8, 0, 0, 3, 1, 0, 0x78, 0xb1, 0x72, 0x40, 1, 0, 6,
			0x68, 0xeb, 0xc0, 0xec, 0xb2, 0x2c,
		])
		.unwrap();
		let mut tracker = config.crop_tracker();
		let mut crop = CodecCrop::default();
		let slice = [0, 0, 0, 2, 0x65, 0xb8];
		let mut dst = [MaybeUninit::uninit(); 32];
		let sample = write_sample(&slice, 4, &mut dst, Some(&mut tracker)).unwrap();
		let first = tracker.submit(&sample, 0).unwrap();
		tracker.present(first, &mut crop).unwrap();
		let image = [0, 0, 550, 480];
		let buffer = (576, 512);
		let rect = [16, 8, 566, 488];
		assert_eq!(crop.private_rect(image, buffer), Some(rect));
		crop.edges = [0, 0, 549, 479].map(Some);
		assert_eq!(crop.private_rect(image, (550, 480)), Some(image));
		assert_eq!(crop.private_rect(image, (576, 496)), Some(rect));
		crop.edges = [16, 8, 565, 487].map(Some);
		assert_eq!(crop.private_rect(rect, buffer), Some(rect));
		crop.edges = [4, 2, 553, 481].map(Some);
		assert_eq!(crop.private_rect(image, buffer), Some([4, 2, 554, 482]));
		crop.edges = [8, 16, 327, 255].map(Some);
		assert_eq!(crop.private_rect([0, 0, 320, 240], buffer), Some([8, 16, 328, 256]));
		crop.edges = [8, 16, 557, 495].map(Some);
		assert_eq!(crop.private_rect(image, buffer), Some(rect));
		assert_eq!(crop.private_rect([8, 16, 558, 496], buffer), Some(rect));
		assert_eq!(crop.private_rect(image, (558, 496)), Some([8, 16, 558, 496]));
		assert_eq!(crop.private_rect(image, (557, 496)), None);

		let mut packet = config.sps;
		packet[..4].copy_from_slice(&28u32.to_be_bytes());
		let old = tracker.submit(&sample, 42).unwrap();
		for left in [0x89, 0x88] {
			packet[13] = left;
			let header = write_sample(&packet, 4, &mut dst, Some(&mut tracker)).unwrap();
			tracker.submit(&header, 42).unwrap();
		}
		let sample = write_sample(&slice, 4, &mut dst, Some(&mut tracker)).unwrap();
		let new = tracker.submit(&sample, 42).unwrap();
		assert_eq!(tracker.present(new, &mut crop).unwrap(), 42);
		crop.edges = [8, 14, 559, 493].map(Some);
		assert_eq!(crop.private_rect([0, 0, 552, 480], buffer), Some([14, 8, 566, 488]));
		assert_eq!(tracker.present(old, &mut crop).unwrap(), 42);
		crop.edges = [8, 16, 557, 495].map(Some);
		assert_eq!(crop.private_rect(image, buffer), Some(rect));
		assert!(tracker.pending.is_empty());

		packet[13] = 0x09;
		write_sample(&packet, 4, &mut dst, Some(&mut tracker)).unwrap();
		let sample = write_sample(&slice, 4, &mut dst, Some(&mut tracker)).unwrap();
		let uncropped = tracker.submit(&sample, 50).unwrap();
		packet[13] = 0x89;
		write_sample(&packet, 4, &mut dst, Some(&mut tracker)).unwrap();
		let sample = write_sample(&slice, 4, &mut dst, Some(&mut tracker)).unwrap();
		let cropped = tracker.submit(&sample, 60).unwrap();
		crop.edges = [None; 4];
		assert_eq!(tracker.present(uncropped, &mut crop).unwrap(), 50);
		assert_eq!(crop.private_rect(image, buffer), Some(image));
		assert_eq!(tracker.present(cropped, &mut crop).unwrap(), 60);
		assert_eq!(crop.private_rect(image, buffer), Some(rect));
	}

	#[test]
	fn private_crop_recovers_transposed_origin_with_zero_origin_far_edges() {
		let mut crop = CodecCrop {
			edges:    [8, 16, 549, 479].map(Some),
			sequence: Some(sps::Crop { coded: (576, 496), visible: (550, 480), origin: (16, 8) }),
		};
		let buffer = (576, 496);
		let truncated = [8, 16, 550, 480];
		let rect = [16, 8, 566, 488];
		assert_eq!(crop.private_rect([0, 0, 542, 464], buffer), Some(rect));
		assert_eq!(crop.private_rect(truncated, buffer), Some(rect));
		assert_eq!(crop.private_rect(truncated, (550, 480)), None);
		assert_eq!(crop.private_rect(truncated, (575, 496)), None);
		assert_eq!(crop.private_rect(truncated, (576, 495)), None);
		assert_eq!(crop.private_rect([2, 4, 544, 468], buffer), None);
		assert_eq!(crop.private_rect([0, 0, 550, 480], buffer), None);
		crop.edges = [8, 16, 548, 479].map(Some);
		let unrelated = [8, 16, 549, 480];
		assert_eq!(crop.private_rect(unrelated, buffer), Some(unrelated));
		crop.edges = [None; 4];
		assert_eq!(crop.private_rect(truncated, buffer), Some(truncated));
	}

	#[test]
	fn malformed_sequences_supply_no_origin() {
		for nal in [
			&[][..],
			&[0x67, 100, 0, 22, 0xac, 0xb2, 1, 0x20, 0x7f, 0x89],
			&[0x67, 66, 0, 22, 0, 0, 3, 0, 0, 3, 0],
			&[0x67, 66, 0, 22, 0, 0, 3, 4],
			&[0x67, 66, 0, 22, 0, 0, 3],
		] {
			assert_eq!(sps::sequence(nal).and_then(|(_, crop)| crop), None);
		}
	}

	#[test]
	fn private_crop_recovers_the_codec_origin_without_double_offsetting() {
		let crop = CodecCrop { edges: [16, 8, 655, 367].map(Some), sequence: None };
		let image = [0, 0, 640, 360];
		let buffer = (656, 368);
		let rect = [16, 8, 656, 368];
		assert_eq!(crop.private_rect(image, buffer), Some(rect));
		assert_eq!(crop.private_rect(rect, buffer), Some(rect));
		assert_eq!(CodecCrop::default().private_rect(image, buffer), Some(image));
		assert_eq!(CodecCrop::default().private_rect(rect, buffer), Some(rect));
		let zero = CodecCrop { edges: [0, 0, 639, 359].map(Some), sequence: None };
		assert_eq!(zero.private_rect(image, buffer), Some(image));
	}

	#[test]
	fn private_crop_rejects_incomplete_inconsistent_or_unbounded_metadata() {
		let image = [0, 0, 640, 360];
		let buffer = (656, 368);
		let crop = CodecCrop { edges: [16, 8, 655, 367].map(Some), sequence: None };
		assert_eq!(crop.private_rect(image, (655, 368)), None);
		assert_eq!(crop.private_rect(image, (656, 367)), None);
		assert_eq!(crop.private_rect([2, 0, 642, 360], buffer), None);
		let partial = CodecCrop { edges: [Some(16), Some(8), None, None], sequence: None };
		assert_eq!(partial.private_rect(image, buffer), None);
		for edges in [
			[-1, 8, 638, 367],
			[16, 8, 654, 367],
			[16, 8, 655, 366],
			[16, 8, 15, 367],
			[16, 8, i32::MAX, 367],
			[16, 8, 655, i32::MIN],
		] {
			let invalid = CodecCrop { edges: edges.map(Some), sequence: None };
			assert_eq!(invalid.private_rect(image, buffer), None);
		}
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
	fn tracked_replacement_retains_latest_in_band_parameter_sets() {
		let sps: &[u8] = &[0x67, 0x64, 0, 0x16, 0xac, 0xb2, 0x01, 0x20, 0x7f, 0xc7, 0x44, 0xa0];
		let pps0: &[u8] = &[0x68, 0xeb, 0xc0, 0xec, 0xb2, 0x2c];
		let pps1: &[u8] = &[0x68, 0x5a, 0xf0, 0x3b, 0x2c, 0x8b];
		let mut avcc = vec![1, 100, 0, 22, 0xfd, 0xe1, 0, 12];
		avcc.extend_from_slice(sps);
		avcc.push(1);
		avcc.extend_from_slice(&[0, 6]);
		avcc.extend_from_slice(pps0);
		let config = Config::parse(&avcc).unwrap();
		let mut tracker = config.crop_tracker();
		let mut dst = [MaybeUninit::uninit(); 64];
		let header = [0, 6, 0x68, 0x5a, 0xf0, 0x3b, 0x2c, 0x8b];
		let sample = write_sample(&header, config.length_size, &mut dst, Some(&mut tracker)).unwrap();
		assert!(!sample.picture);
		let next_sps: &[u8] = &[
			0x67, 0x64, 0, 0x16, 0xac, 0xb2, 0x01, 0x20, 0x7f, 0x89, 0x31, 0x4b, 0x80, 0x88, 0, 0, 3,
			0, 8, 0, 0, 3, 1, 0, 0x78, 0xb1, 0x72, 0x40,
		];
		let idr: &[u8] = &[0x65, 0xb8];
		let mut packet = Vec::new();
		for nal in [next_sps, pps0, idr] {
			packet.extend_from_slice(&(nal.len() as u16).to_be_bytes());
			packet.extend_from_slice(nal);
		}
		let stale = config.replacement(&packet).unwrap();
		assert!(!stale.pps.windows(pps1.len()).any(|window| window == pps1));
		assert!(stale.sets.slice_crop(&[0x41, 0xd0]).is_none());
		let tracked = config.replacement_tracked(&packet, &tracker).unwrap();
		let mut expected_sps = START.to_vec();
		expected_sps.extend_from_slice(next_sps);
		assert_eq!(tracked.sps, expected_sps);
		let mut expected_pps = Vec::new();
		for nal in [pps0, pps1] {
			expected_pps.extend_from_slice(&START);
			expected_pps.extend_from_slice(nal);
		}
		assert_eq!(tracked.pps, expected_pps);
		assert_eq!(tracked.sets.slice_crop(&[0x41, 0xd0]).unwrap().origin, (16, 8));
	}

	#[test]
	fn active_dimensions_follows_the_active_sps_visible_extent() {
		let sps: &[u8] = &[0x67, 0x64, 0, 0x16, 0xac, 0xb2, 0x01, 0x20, 0x7f, 0xc7, 0x44, 0xa0];
		let moved: &[u8] = &[
			0x67, 0x64, 0, 0x16, 0xac, 0xb2, 0x01, 0x20, 0x7f, 0x88, 0x31, 0x4b, 0x80, 0x88, 0, 0, 3,
			0, 8, 0, 0, 3, 1, 0, 0x78, 0xb1, 0x72, 0x40,
		];
		let pps: &[u8] = &[0x68, 0xeb, 0xc0, 0xec, 0xb2, 0x2c];
		let mut avcc = vec![1, 100, 0, 22, 0xfd, 0xe1, 0, 12];
		avcc.extend_from_slice(sps);
		avcc.push(1);
		avcc.extend_from_slice(&[0, 6]);
		avcc.extend_from_slice(pps);
		let config = Config::parse(&avcc).unwrap();
		assert_eq!(config.active_dimensions(), Some((550, 480)));
		assert_eq!(
			Config::parse(&[1, 100, 0, 31, 0xfd, 0xe1, 0, 2, 103, 1, 1, 0, 1, 104])
				.unwrap()
				.active_dimensions(),
			None
		);
		let crop =
			|visible: (i32, i32), origin: (i32, i32)| sps::Crop { coded: (576, 496), visible, origin };
		let ambiguous = Config {
			length_size: 2,
			sps:         Vec::new(),
			pps:         Vec::new(),
			sets:        ParameterSets {
				sequences: vec![Some(crop((550, 480), (0, 0))), Some(crop((552, 480), (14, 8)))],
				pictures:  Vec::new(),
			},
			active:      None,
		};
		assert_eq!(ambiguous.active_dimensions(), None);
		let idr: &[u8] = &[0x65, 0xb8];
		let mut packet = Vec::new();
		for nal in [moved, pps, idr] {
			packet.extend_from_slice(&(nal.len() as u16).to_be_bytes());
			packet.extend_from_slice(nal);
		}
		let next = config.replacement(&packet).unwrap();
		let dimensions = next.active_dimensions().unwrap();
		assert_eq!(dimensions, (552, 480));
		super::super::admit_dimensions(dimensions.0, dimensions.1).unwrap();
	}

	#[test]
	fn crop_tags_retire_beyond_the_picture_reorder_window() {
		let config = Config::parse(&[
			1, 100, 0, 22, 0xff, 0xe1, 0, 28, 0x67, 0x64, 0, 0x16, 0xac, 0xb2, 0x01, 0x20, 0x7f, 0x89,
			0x31, 0x4b, 0x80, 0x88, 0, 0, 3, 0, 8, 0, 0, 3, 1, 0, 0x78, 0xb1, 0x72, 0x40, 1, 0, 6,
			0x68, 0xeb, 0xc0, 0xec, 0xb2, 0x2c,
		])
		.unwrap();
		let mut tracker = config.crop_tracker();
		let mut crop = CodecCrop::default();
		let mut dst = [MaybeUninit::uninit(); 32];
		let slice = [0, 0, 0, 2, 0x65, 0xb8];
		let picture = write_sample(&slice, config.length_size, &mut dst, Some(&mut tracker)).unwrap();
		let first = tracker.submit(&picture, 0).unwrap();
		for pts in 1..300 {
			tracker.submit(&picture, pts).unwrap();
		}
		assert!(tracker.pending.len() <= REORDER_WINDOW as usize + 1);
		assert!(tracker.present(first, &mut crop).is_err());
		let latest = tracker.submit(&picture, 300).unwrap();
		assert_eq!(tracker.present(latest, &mut crop).unwrap(), 300);
		let a = tracker.submit(&picture, 7).unwrap();
		let b = tracker.submit(&picture, 7).unwrap();
		assert_eq!(tracker.present(b, &mut crop).unwrap(), 7);
		assert_eq!(tracker.present(a, &mut crop).unwrap(), 7);
		let header = [0, 0, 0, 6, 0x68, 0xeb, 0xc0, 0xec, 0xb2, 0x2c];
		let head = write_sample(&header, config.length_size, &mut dst, Some(&mut tracker)).unwrap();
		assert!(!head.picture);
		let before = tracker.submit(&picture, 42).unwrap();
		for _ in 0..300 {
			tracker.submit(&head, 0).unwrap();
		}
		assert_eq!(tracker.present(before, &mut crop).unwrap(), 42);
	}
}
