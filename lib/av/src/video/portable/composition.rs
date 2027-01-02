use std::{
	fs::File,
	io::{BufReader, Cursor, Read, Seek, SeekFrom},
};

use crate::MediaSource;

const MAX_BOXES: u32 = 4096;
const MAX_TIMING_ROWS: u32 = 1 << 20;

pub(super) struct Composition {
	runs:           Vec<(i64, i64, i64)>,
	end_dts:        i64,
	min_pts:        i64,
	duration_ticks: i64,
	timescale:      u32,
	constant_delta: Option<u32>,
}

impl Composition {
	pub(super) fn read(source: &MediaSource, track_id: u32) -> Option<Self> {
		match source {
			MediaSource::Path(path) => {
				read_from(&mut BufReader::new(File::open(path).ok()?), track_id)
			},
			MediaSource::Bytes { data, .. } => read_from(&mut Cursor::new(data.as_ref()), track_id),
		}
	}

	pub(super) fn pts(&self, dts: i64) -> Option<i64> {
		let idx = self.runs.partition_point(|&(start, ..)| start <= dts);
		if idx == 0 {
			return None;
		}
		let &(start, delta, offset) = self.runs.get(idx - 1)?;
		let end = if idx < self.runs.len() {
			self.runs[idx].0
		} else {
			self.end_dts
		};
		if dts >= end || delta <= 0 || (dts - start) % delta != 0 {
			return None;
		}
		dts.checked_add(offset)?.checked_sub(self.min_pts)
	}

	pub(super) fn fps(&self) -> Option<f32> {
		let delta = self.constant_delta?;
		if delta == 0 || self.timescale == 0 {
			return None;
		}
		let fps = self.timescale as f32 / delta as f32;
		(fps.is_finite() && fps > 0.0).then_some(fps)
	}

	pub(super) fn previous(&self, seconds: f64) -> Option<f64> {
		if !seconds.is_finite() || self.timescale == 0 {
			return None;
		}
		if seconds <= 0.0 {
			return Some(0.0);
		}
		let ts = i64::from(self.timescale);
		let target_us = (seconds * 1_000_000.0).round() as i64;
		if target_us <= 0 {
			return Some(0.0);
		}
		let cutoff = ((2 * i128::from(target_us) - 1) * i128::from(ts) + 1_999_999) / 2_000_000;
		let target = i64::try_from(cutoff).ok()?;
		let mut best = 0i64;
		for i in 0..self.runs.len() {
			let (start, delta, offset) = self.runs[i];
			if delta <= 0 {
				continue;
			}
			let first_pts = start.checked_add(offset)?.checked_sub(self.min_pts)?;
			if first_pts >= target {
				continue;
			}
			let run_end = if i + 1 < self.runs.len() {
				self.runs[i + 1].0
			} else {
				self.end_dts
			};
			let last_dts = run_end.checked_sub(delta)?;
			let numer = target.checked_sub(1)?.checked_sub(first_pts)?;
			if numer < 0 {
				continue;
			}
			let k = numer.checked_div(delta)?;
			let candidate = start.checked_add(k.checked_mul(delta)?)?.min(last_dts);
			if candidate < start {
				continue;
			}
			let pts = candidate.checked_add(offset)?.checked_sub(self.min_pts)?;
			if pts < target && pts > best {
				best = pts;
			}
		}
		Some(best as f64 / ts as f64)
	}

	pub(super) fn duration(&self) -> f64 {
		self.duration_ticks as f64 / f64::from(self.timescale)
	}

	pub(super) fn seek_dts(&self, seconds: f64) -> Option<i64> {
		if !seconds.is_finite() || seconds < 0.0 || self.timescale == 0 {
			return None;
		}
		let ts = i64::from(self.timescale);
		let target_us = (seconds * 1_000_000.0).round() as i64;
		let numer = (2 * i128::from(target_us) - 3) * i128::from(ts);
		let target = if numer <= 0 {
			0
		} else {
			i64::try_from((numer + 1_999_999) / 2_000_000).ok()?
		};
		let mut best: Option<(i64, i64)> = None;
		let mut last: Option<(i64, i64)> = None;
		for i in 0..self.runs.len() {
			let (start, delta, offset) = self.runs[i];
			if delta <= 0 {
				continue;
			}
			let first_pts = start.checked_add(offset)?.checked_sub(self.min_pts)?;
			let run_end = if i + 1 < self.runs.len() {
				self.runs[i + 1].0
			} else {
				self.end_dts
			};
			let last_dts = run_end.checked_sub(delta)?;
			let last_pts = last_dts.checked_add(offset)?.checked_sub(self.min_pts)?;
			if last.map_or(true, |(p, d)| last_pts > p || (last_pts == p && last_dts < d)) {
				last = Some((last_pts, last_dts));
			}
			if last_pts < target {
				continue;
			}
			let candidate_dts = if first_pts >= target {
				start
			} else {
				let n = target.checked_sub(first_pts)?;
				let k = n.checked_add(delta - 1)?.checked_div(delta)?;
				start.checked_add(k.checked_mul(delta)?)?.min(last_dts)
			};
			let candidate_pts = candidate_dts
				.checked_add(offset)?
				.checked_sub(self.min_pts)?;
			if best
				.map_or(true, |(p, d)| candidate_pts < p || (candidate_pts == p && candidate_dts < d))
			{
				best = Some((candidate_pts, candidate_dts));
			}
		}
		let (_, dts) = best.or(last)?;
		Some(dts)
	}
}

#[derive(Clone, Copy)]
struct Atom {
	kind:  [u8; 4],
	start: u64,
	end:   u64,
}

#[derive(Clone, Copy)]
struct EditEntry {
	segment_duration: u64,
	media_time:       i64,
	rate_integer:     u16,
	rate_fraction:    u16,
}

fn read_from<R: Read + Seek>(r: &mut R, track_id: u32) -> Option<Composition> {
	let len = r.seek(SeekFrom::End(0)).ok()?;
	r.seek(SeekFrom::Start(0)).ok()?;
	let mut boxes = 0u32;

	let mut moov = None;
	scan(r, &mut boxes, 0, len, |_, _, a| {
		if &a.kind == b"moof" {
			return None;
		}
		if &a.kind == b"moov" {
			if moov.is_some() {
				return None;
			}
			moov = Some(a);
		}
		Some(())
	})?;
	let moov = moov?;

	let mut trak = None;
	scan(r, &mut boxes, moov.start, moov.end, |r, boxes, a| {
		match &a.kind {
			b"mvex" => return None,
			b"trak" => {
				let tkhd = find_opt(r, boxes, a.start, a.end, b"tkhd")??;
				if read_versioned_u32(r, tkhd)? == track_id {
					if trak.is_some() {
						return None;
					}
					trak = Some(a);
				}
			},
			_ => {},
		}
		Some(())
	})?;
	let trak = trak?;

	let elst = match find_opt(r, &mut boxes, trak.start, trak.end, b"edts")? {
		Some(edts) => match find_opt(r, &mut boxes, edts.start, edts.end, b"elst")? {
			Some(elst_atom) => {
				let entry = read_elst(r, elst_atom)?;
				let mvhd = find_opt(r, &mut boxes, moov.start, moov.end, b"mvhd")??;
				let movie_timescale = read_versioned_u32(r, mvhd)?;
				if movie_timescale == 0 {
					return None;
				}
				Some((entry, movie_timescale))
			},
			None => None,
		},
		None => None,
	};

	let mdia = find_opt(r, &mut boxes, trak.start, trak.end, b"mdia")??;
	let mdhd = find_opt(r, &mut boxes, mdia.start, mdia.end, b"mdhd")??;
	let timescale = read_versioned_u32(r, mdhd)?;
	if timescale == 0 {
		return None;
	}
	let minf = find_opt(r, &mut boxes, mdia.start, mdia.end, b"minf")??;
	let stbl = find_opt(r, &mut boxes, minf.start, minf.end, b"stbl")??;
	let stts_atom = find_opt(r, &mut boxes, stbl.start, stbl.end, b"stts")??;
	let (stts_v, stts) = read_table(r, stts_atom)?;
	if stts_v != 0 {
		return None;
	}
	let ctts_atom = find_opt(r, &mut boxes, stbl.start, stbl.end, b"ctts")??;
	let (ctts_v, ctts) = read_table(r, ctts_atom)?;
	if ctts_v > 1 {
		return None;
	}
	if ctts_v == 0 && ctts.iter().any(|&(_, val)| val > i32::MAX as u32) {
		return None;
	}
	let stsz_atom = find_opt(r, &mut boxes, stbl.start, stbl.end, b"stsz")??;
	let stsz_count = read_stsz(r, stsz_atom)?;
	let (mut composition, last_pts) = build(&stts, &ctts, ctts_v, stsz_count, timescale)?;
	if let Some((entry, movie_timescale)) = elst {
		composition.duration_ticks = validate_elst(&entry, &composition, movie_timescale, last_pts)?;
	}
	Some(composition)
}

fn scan<R: Read + Seek>(
	r: &mut R,
	boxes: &mut u32,
	start: u64,
	end: u64,
	mut visit: impl FnMut(&mut R, &mut u32, Atom) -> Option<()>,
) -> Option<()> {
	let mut pos = start;
	while pos < end {
		let atom = read_atom(&mut *r, &mut *boxes, pos, end)?;
		if atom.end <= pos {
			return None;
		}
		visit(&mut *r, &mut *boxes, atom)?;
		pos = atom.end;
	}
	Some(())
}

fn find_opt<R: Read + Seek>(
	r: &mut R,
	boxes: &mut u32,
	start: u64,
	end: u64,
	kind: &[u8; 4],
) -> Option<Option<Atom>> {
	let mut found = None;
	scan(r, boxes, start, end, |_, _, a| {
		if &a.kind == kind {
			if found.is_some() {
				return None;
			}
			found = Some(a);
		}
		Some(())
	})?;
	Some(found)
}

fn read_atom<R: Read + Seek>(
	r: &mut R,
	boxes: &mut u32,
	pos: u64,
	parent_end: u64,
) -> Option<Atom> {
	*boxes += 1;
	if *boxes > MAX_BOXES || pos.checked_add(8)? > parent_end {
		return None;
	}
	r.seek(SeekFrom::Start(pos)).ok()?;
	let mut h = [0u8; 8];
	r.read_exact(&mut h).ok()?;
	let size = u32::from_be_bytes(h[..4].try_into().ok()?);
	let kind: [u8; 4] = h[4..].try_into().ok()?;
	let (start, end) = match size {
		0 => (pos + 8, parent_end),
		1 => {
			if pos.checked_add(16)? > parent_end {
				return None;
			}
			let mut ext = [0u8; 8];
			r.read_exact(&mut ext).ok()?;
			let box_end = pos.checked_add(u64::from_be_bytes(ext))?;
			if box_end > parent_end || box_end < pos + 16 {
				return None;
			}
			(pos + 16, box_end)
		},
		s if s < 8 => return None,
		s => {
			let box_end = pos.checked_add(u64::from(s))?;
			if box_end > parent_end {
				return None;
			}
			(pos + 8, box_end)
		},
	};
	Some(Atom { kind, start, end })
}

fn read_versioned_u32<R: Read + Seek>(r: &mut R, atom: Atom) -> Option<u32> {
	if atom.start.checked_add(1)? > atom.end {
		return None;
	}
	r.seek(SeekFrom::Start(atom.start)).ok()?;
	let mut byte = [0u8; 1];
	r.read_exact(&mut byte).ok()?;
	let offset = match byte[0] {
		0 => 12u64,
		1 => 20u64,
		_ => return None,
	};
	let at = atom.start.checked_add(offset)?;
	if at.checked_add(4)? > atom.end {
		return None;
	}
	r.seek(SeekFrom::Start(at)).ok()?;
	let mut bytes = [0u8; 4];
	r.read_exact(&mut bytes).ok()?;
	Some(u32::from_be_bytes(bytes))
}

fn read_table<R: Read + Seek>(r: &mut R, atom: Atom) -> Option<(u8, Vec<(u32, u32)>)> {
	if atom.start.checked_add(8)? > atom.end {
		return None;
	}
	r.seek(SeekFrom::Start(atom.start)).ok()?;
	let mut h = [0u8; 8];
	r.read_exact(&mut h).ok()?;
	let count = u32::from_be_bytes(h[4..].try_into().ok()?);
	if count == 0 || count > MAX_TIMING_ROWS {
		return None;
	}
	let bytes = u64::from(count).checked_mul(8)?;
	if atom.start.checked_add(8)?.checked_add(bytes)? > atom.end {
		return None;
	}
	let mut rows = Vec::with_capacity(count as usize);
	for _ in 0..count {
		let mut e = [0u8; 8];
		r.read_exact(&mut e).ok()?;
		rows.push((
			u32::from_be_bytes(e[..4].try_into().ok()?),
			u32::from_be_bytes(e[4..].try_into().ok()?),
		));
	}
	Some((h[0], rows))
}

fn read_stsz<R: Read + Seek>(r: &mut R, atom: Atom) -> Option<u32> {
	if atom.start.checked_add(12)? > atom.end {
		return None;
	}
	r.seek(SeekFrom::Start(atom.start)).ok()?;
	let mut h = [0u8; 12];
	r.read_exact(&mut h).ok()?;
	if h[0] != 0 {
		return None;
	}
	let sample_size = u32::from_be_bytes(h[4..8].try_into().ok()?);
	let count = u32::from_be_bytes(h[8..].try_into().ok()?);
	if count == 0 {
		return None;
	}
	if sample_size == 0 {
		let bytes = u64::from(count).checked_mul(4)?;
		if atom.start.checked_add(12)?.checked_add(bytes)? > atom.end {
			return None;
		}
	}
	Some(count)
}

fn read_elst<R: Read + Seek>(r: &mut R, atom: Atom) -> Option<EditEntry> {
	if atom.start.checked_add(8)? > atom.end {
		return None;
	}
	r.seek(SeekFrom::Start(atom.start)).ok()?;
	let mut h = [0u8; 8];
	r.read_exact(&mut h).ok()?;
	let version = h[0];
	if version > 1 {
		return None;
	}
	let count = u32::from_be_bytes(h[4..8].try_into().ok()?);
	if count != 1 {
		return None;
	}
	let entry_size = if version == 0 { 12u64 } else { 20u64 };
	if atom.end.checked_sub(atom.start)? != 8 + entry_size {
		return None;
	}
	let segment_duration = if version == 0 {
		let mut b = [0u8; 4];
		r.read_exact(&mut b).ok()?;
		u64::from(u32::from_be_bytes(b))
	} else {
		let mut b = [0u8; 8];
		r.read_exact(&mut b).ok()?;
		u64::from_be_bytes(b)
	};
	let media_time = if version == 0 {
		let mut b = [0u8; 4];
		r.read_exact(&mut b).ok()?;
		i64::from(i32::from_be_bytes(b))
	} else {
		let mut b = [0u8; 8];
		r.read_exact(&mut b).ok()?;
		i64::from_be_bytes(b)
	};
	let mut rate = [0u8; 4];
	r.read_exact(&mut rate).ok()?;
	let rate_integer = u16::from_be_bytes(rate[..2].try_into().ok()?);
	let rate_fraction = u16::from_be_bytes(rate[2..].try_into().ok()?);
	Some(EditEntry { segment_duration, media_time, rate_integer, rate_fraction })
}

fn validate_elst(
	entry: &EditEntry,
	composition: &Composition,
	movie_timescale: u32,
	last_pts: i64,
) -> Option<i64> {
	if entry.rate_integer != 1 || entry.rate_fraction != 0 {
		return None;
	}
	if entry.media_time < 0 || entry.media_time != composition.min_pts {
		return None;
	}
	let denom = i128::from(composition.timescale);
	let segment = i128::from(entry.segment_duration);
	let matches_duration = |ticks: i64| {
		let numer = i128::from(ticks) * i128::from(movie_timescale);
		let ceil = (numer + denom - 1) / denom;
		let nearest = (numer + denom / 2) / denom;
		segment == ceil || segment == nearest
	};
	if matches_duration(composition.duration_ticks) {
		return Some(composition.duration_ticks);
	}
	let final_delta = composition.runs.last()?.1;
	(last_pts.checked_add(final_delta)? == composition.end_dts
		&& segment * denom > i128::from(last_pts) * i128::from(movie_timescale)
		&& matches_duration(composition.end_dts))
	.then_some(composition.end_dts)
}

fn build(
	stts: &[(u32, u32)],
	ctts: &[(u32, u32)],
	ctts_version: u8,
	stsz_count: u32,
	timescale: u32,
) -> Option<(Composition, i64)> {
	if stts.is_empty() || timescale == 0 {
		return None;
	}
	let mut total = 0u64;
	let first_delta = stts[0].1;
	let mut uniform = true;
	for &(count, delta) in stts {
		if count == 0 || delta == 0 {
			return None;
		}
		total = total.checked_add(u64::from(count))?;
		if delta != first_delta {
			uniform = false;
		}
	}
	if total != u64::from(stsz_count) {
		return None;
	}
	let constant_delta = uniform.then_some(first_delta);
	if ctts.is_empty() {
		return None;
	}
	let sum = ctts.iter().try_fold(0u64, |acc, &(c, _)| {
		if c == 0 {
			None
		} else {
			acc.checked_add(u64::from(c))
		}
	})?;
	if sum != total {
		return None;
	}
	let (runs, end_dts, min_pts, duration_ticks, last_pts) = build_runs(stts, ctts, ctts_version)?;
	let composition =
		Composition { runs, end_dts, min_pts, duration_ticks, timescale, constant_delta };
	Some((composition, last_pts))
}

fn build_runs(
	stts: &[(u32, u32)],
	ctts: &[(u32, u32)],
	ctts_version: u8,
) -> Option<(Vec<(i64, i64, i64)>, i64, i64, i64, i64)> {
	let mut runs = Vec::new();
	let mut min_pts = i64::MAX;
	let mut max_final_pts = i64::MIN;
	let mut max_final_delta = 0i64;
	let mut max_final_dts = 0i64;
	let mut dts = 0i64;
	let (mut si, mut ci) = (0usize, 0usize);
	let mut sr = u64::from(stts[0].0);
	let mut cr = u64::from(ctts[0].0);
	loop {
		let step = sr.min(cr);
		if step == 0 {
			return None;
		}
		let delta = i64::from(stts[si].1);
		let val = ctts[ci].1;
		let offset = if ctts_version == 0 {
			i64::from(val)
		} else {
			i64::from(val as i32)
		};
		if !runs
			.last()
			.is_some_and(|&(_, d, o)| d == delta && o == offset)
		{
			runs.push((dts, delta, offset));
		}
		let seg_min = dts.checked_add(offset)?;
		if seg_min < min_pts {
			min_pts = seg_min;
		}
		let last_sample_dts = dts.checked_add((step as i64 - 1).checked_mul(delta)?)?;
		let last_sample_pts = last_sample_dts.checked_add(offset)?;
		if last_sample_pts > max_final_pts
			|| (last_sample_pts == max_final_pts && last_sample_dts < max_final_dts)
		{
			max_final_pts = last_sample_pts;
			max_final_delta = delta;
			max_final_dts = last_sample_dts;
		}
		dts = dts.checked_add(delta.checked_mul(step as i64)?)?;
		sr -= step;
		cr = cr.saturating_sub(step);
		if sr == 0 {
			si += 1;
			if si >= stts.len() {
				break;
			}
			sr = u64::from(stts[si].0);
		}
		if cr == 0 {
			ci += 1;
			if ci >= ctts.len() {
				break;
			}
			cr = u64::from(ctts[ci].0);
		}
	}
	if runs.is_empty() || min_pts == i64::MAX {
		return None;
	}
	let duration_ticks = max_final_pts
		.checked_add(max_final_delta)?
		.checked_sub(min_pts)?;
	Some((runs, dts, min_pts, duration_ticks, max_final_pts - min_pts))
}

#[cfg(test)]
mod tests;
