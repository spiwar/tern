use super::Composition;
use crate::MediaSource;

fn w(words: &[u32]) -> Vec<u8> {
	words.iter().flat_map(|v| v.to_be_bytes()).collect()
}

fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
	let mut out = w(&[(body.len() + 8) as u32]);
	out.extend_from_slice(kind);
	out.extend_from_slice(body);
	out
}

fn full(kind: &[u8; 4], version: u8, body: &[u8]) -> Vec<u8> {
	let mut out = w(&[u32::from(version) << 24]);
	out.extend_from_slice(body);
	atom(kind, &out)
}

fn table(kind: &[u8; 4], version: u8, entries: &[(u32, u32)]) -> Vec<u8> {
	let mut body = w(&[entries.len() as u32]);
	for &(n, v) in entries {
		body.extend(w(&[n, v]));
	}
	full(kind, version, &body)
}

fn elst(version: u8, entries: &[(u64, i64, u16, u16)]) -> Vec<u8> {
	let mut body = w(&[entries.len() as u32]);
	for &(segment_duration, media_time, rate_integer, rate_fraction) in entries {
		if version == 0 {
			body.extend(w(&[segment_duration as u32, media_time as u32]));
		} else {
			body.extend(segment_duration.to_be_bytes());
			body.extend(media_time.to_be_bytes());
		}
		body.extend(rate_integer.to_be_bytes());
		body.extend(rate_fraction.to_be_bytes());
	}
	full(b"elst", version, &body)
}

fn mvhd(version: u8, timescale: u32) -> Vec<u8> {
	let body = if version == 0 {
		w(&[0, 0, timescale, 0, 0])
	} else {
		w(&[0, 0, 0, 0, timescale, 0, 0])
	};
	full(b"mvhd", version, &body)
}

fn mdia(timescale: u32, stbl: Vec<u8>) -> Vec<u8> {
	atom(
		b"mdia",
		&[
			full(b"mdhd", 0, &w(&[0, 0, timescale, 0, 0])),
			full(b"hdlr", 0, &w(&[0, 0x76696465, 0, 0, 0])),
			atom(b"minf", &atom(b"stbl", &stbl)),
		]
		.concat(),
	)
}

fn bare_trak(id: u32, timescale: u32, stbl: Vec<u8>) -> Vec<u8> {
	atom(b"trak", &[full(b"tkhd", 0, &w(&[0, 0, id, 0, 0])), mdia(timescale, stbl)].concat())
}

fn trak(id: u32, timescale: u32, stts: Vec<u8>, ctts: Option<Vec<u8>>, count: u32) -> Vec<u8> {
	let mut stbl = stts;
	stbl.extend(ctts.unwrap_or_default());
	stbl.extend(full(b"stsz", 0, &w(&[100, count])));
	bare_trak(id, timescale, stbl)
}

fn edit_track(id: u32, middle: Vec<u8>) -> Vec<u8> {
	let mut stbl = table(b"stts", 0, &[(4, 40)]);
	stbl.extend(table(b"ctts", 1, &[(1, 40), (1, 80), (1, 0), (1, 120)]));
	stbl.extend(full(b"stsz", 0, &w(&[100, 4])));
	atom(b"trak", &[full(b"tkhd", 0, &w(&[0, 0, id, 0, 0])), middle, mdia(1000, stbl)].concat())
}

fn edited(id: u32, movie: Option<(u8, u32)>, middle: Vec<u8>) -> MediaSource {
	let mut moov = movie.map_or(Vec::new(), |(version, timescale)| mvhd(version, timescale));
	moov.extend(edit_track(id, middle));
	MediaSource::bytes(atom(b"moov", &moov), Some("mp4".to_string()))
}

fn mp4(traks: &[Vec<u8>]) -> MediaSource {
	MediaSource::bytes(atom(b"moov", &traks.concat()), Some("mp4".to_string()))
}

fn read(source: &MediaSource, track_id: u32) -> Composition {
	Composition::read(source, track_id).expect("parse")
}

#[test]
fn selects_track() {
	let source = mp4(&[
		trak(1, 1000, table(b"stts", 0, &[(4, 10)]), Some(table(b"ctts", 1, &[(4, 0)])), 4),
		trak(2, 2000, table(b"stts", 0, &[(2, 20)]), Some(table(b"ctts", 1, &[(2, 5)])), 2),
	]);
	let a = read(&source, 1);
	assert_eq!([a.pts(0), a.pts(30)], [Some(0), Some(30)]);
	assert_eq!(a.fps(), Some(100.0));
	let b = read(&source, 2);
	assert_eq!([b.pts(0), b.pts(20)], [Some(0), Some(20)]);
	assert_eq!(b.fps(), Some(100.0));
	assert!(Composition::read(&source, 99).is_none());
}

#[test]
fn b_frame_reorder() {
	for (version, entries) in [
		(1, vec![(1, 0), (1, 20), (1, (-10i32) as u32), (1, (-10i32) as u32)]),
		(0, vec![(1, 10), (1, 30), (1, 0), (1, 0)]),
	] {
		let source = mp4(&[trak(
			1,
			1000,
			table(b"stts", 0, &[(4, 10)]),
			Some(table(b"ctts", version, &entries)),
			4,
		)]);
		let c = read(&source, 1);
		assert_eq!([c.pts(0), c.pts(10), c.pts(20), c.pts(30)], [
			Some(0),
			Some(30),
			Some(10),
			Some(20)
		]);
	}
}

#[test]
fn out_of_order_repeat_calls() {
	let source = mp4(&[trak(
		1,
		1000,
		table(b"stts", 0, &[(4, 10)]),
		Some(table(b"ctts", 1, &[(1, 0), (1, 20), (1, (-10i32) as u32), (1, (-10i32) as u32)])),
		4,
	)]);
	let c = read(&source, 1);
	for &(dts, want) in &[(20, 10), (0, 0), (30, 20), (10, 30), (0, 0), (20, 10)] {
		assert_eq!(c.pts(dts), Some(want), "dts {dts}");
	}
	assert_eq!([c.pts(-1), c.pts(40), c.pts(5)], [None, None, None]);
}

#[test]
fn missing_ctts_rejected() {
	let source = mp4(&[trak(1, 1000, table(b"stts", 0, &[(4, 10)]), None, 4)]);
	assert!(Composition::read(&source, 1).is_none());
}

#[test]
fn variable_delta_with_zero_ctts() {
	let c = read(
		&mp4(&[trak(
			1,
			1000,
			table(b"stts", 0, &[(2, 10), (2, 20)]),
			Some(table(b"ctts", 1, &[(4, 0)])),
			4,
		)]),
		1,
	);
	assert_eq!(c.fps(), None);
	assert_eq!([c.pts(0), c.pts(20), c.pts(40)], [Some(0), Some(20), Some(40)]);
}

#[test]
fn constant_delta_fps() {
	assert_eq!(
		read(
			&mp4(&[trak(
				1,
				90000,
				table(b"stts", 0, &[(3, 3000)]),
				Some(table(b"ctts", 1, &[(3, 0)])),
				3
			)]),
			1
		)
		.fps(),
		Some(30.0)
	);
	assert_eq!(
		read(
			&mp4(&[trak(
				1,
				1000,
				table(b"stts", 0, &[(5, 40)]),
				Some(table(b"ctts", 1, &[(5, 0)])),
				5
			)]),
			1
		)
		.fps(),
		Some(25.0)
	);
}

#[test]
fn multi_entry_stts_ctts() {
	let source = mp4(&[trak(
		1,
		1000,
		table(b"stts", 0, &[(2, 10), (2, 20)]),
		Some(table(b"ctts", 1, &[(2, 5), (2, (-5i32) as u32)])),
		4,
	)]);
	let c = read(&source, 1);
	assert_eq!([c.pts(0), c.pts(10), c.pts(20), c.pts(40)], [Some(0), Some(10), Some(10), Some(30)]);
	assert_eq!(c.fps(), None);
}

#[test]
fn signed_earliest_pts_not_first() {
	let source = mp4(&[trak(
		1,
		1000,
		table(b"stts", 0, &[(3, 10)]),
		Some(table(b"ctts", 1, &[(1, 20), (1, (-5i32) as u32), (1, 0)])),
		3,
	)]);
	let c = read(&source, 1);
	assert_eq!([c.pts(0), c.pts(10), c.pts(20)], [Some(15), Some(0), Some(15)]);
}

#[test]
fn huge_single_run_no_expansion() {
	let source = mp4(&[trak(
		1,
		1000,
		table(b"stts", 0, &[(0x10000000, 1)]),
		Some(table(b"ctts", 1, &[(0x10000000, 0)])),
		0x10000000,
	)]);
	let c = read(&source, 1);
	assert_eq!([c.pts(0), c.pts(999)], [Some(0), Some(999)]);
	assert_eq!(c.fps(), Some(1000.0));
}

#[test]
fn previous_greatest_earlier_pts_vfr_reordered() {
	let source = mp4(&[trak(
		1,
		1000,
		table(b"stts", 0, &[(2, 100), (2, 200)]),
		Some(table(b"ctts", 1, &[(1, 0), (1, 200), (1, (-250i32) as u32), (1, 0)])),
		4,
	)]);
	let c = read(&source, 1);
	let close = |got: Option<f64>, want: f64| {
		assert!(got.is_some_and(|v| (v - want).abs() < 1e-9), "want {want}, got {got:?}");
	};
	close(c.previous(0.5), 0.45);
	close(c.previous(0.45), 0.35);
	close(c.previous(0.35), 0.05);
	close(c.previous(0.05), 0.0);
	close(c.previous(0.0), 0.0);
	close(c.previous(-0.1), 0.0);
}

#[test]
fn previous_does_not_round_up_to_same_frame() {
	let source = mp4(&[trak(
		1,
		60000,
		table(b"stts", 0, &[(200, 1000)]),
		Some(table(b"ctts", 1, &[(200, 0)])),
		200,
	)]);
	let c = read(&source, 1);
	assert_eq!(c.previous(1.516667), Some(1.5));
	assert!(
		c.previous(1.533333)
			.is_some_and(|v| (v - 91.0 / 60.0).abs() < 1e-9)
	);
}

#[test]
fn seek_dts_maps_pts_to_decode_time() {
	let source = mp4(&[trak(
		1,
		1000,
		table(b"stts", 0, &[(4, 40)]),
		Some(table(b"ctts", 0, &[(1, 40), (1, 140), (1, 0), (1, 100)])),
		4,
	)]);
	let c = read(&source, 1);
	assert_eq!(c.previous(0.18), Some(0.14));
	assert_eq!(c.seek_dts(0.14), Some(40));
	assert_eq!(c.seek_dts(0.11), Some(40));
}

#[test]
fn duration_and_seek_past_end() {
	let source = mp4(&[trak(
		1,
		1000,
		table(b"stts", 0, &[(4, 40)]),
		Some(table(b"ctts", 0, &[(1, 40), (1, 200), (1, 0), (1, 0)])),
		4,
	)]);
	let c = read(&source, 1);
	assert_eq!(c.duration(), 0.24);
	assert_eq!(c.seek_dts(0.24), Some(40));
}

#[test]
fn duration_uses_decode_time_not_presentation() {
	let source = mp4(&[trak(
		1,
		1000,
		table(b"stts", 0, &[(1, 40), (1, 1000), (1, 40), (1, 40)]),
		Some(table(b"ctts", 0, &[(1, 1000), (1, 2000), (1, 0), (1, 1000)])),
		4,
	)]);
	let c = read(&source, 1);
	assert_eq!(c.duration(), 1.12);
}

#[test]
fn seek_dts_exact_ticks_at_90khz() {
	let source = mp4(&[trak(
		1,
		90000,
		table(b"stts", 0, &[(303, 3000)]),
		Some(table(b"ctts", 1, &[(303, 0)])),
		303,
	)]);
	let c = read(&source, 1);
	assert_eq!(c.seek_dts(301.0 / 30.0), Some(903000));
}

#[test]
fn malformed_rejected() {
	let good =
		mp4(&[trak(1, 1000, table(b"stts", 0, &[(4, 10)]), Some(table(b"ctts", 1, &[(4, 0)])), 4)]);
	let bytes = match &good {
		MediaSource::Bytes { data, .. } => data.to_vec(),
		MediaSource::Path(_) => unreachable!(),
	};
	for len in 0..bytes.len() {
		let truncated = MediaSource::bytes(bytes[..len].to_vec(), Some("mp4".to_string()));
		assert!(Composition::read(&truncated, 1).is_none(), "prefix {len}");
	}
	for bad in [Vec::new(), atom(b"free", &[])] {
		assert!(Composition::read(&MediaSource::bytes(bad, Some("mp4".to_string())), 1).is_none());
	}
	let zero_delta =
		mp4(&[trak(1, 1000, table(b"stts", 0, &[(4, 0)]), Some(table(b"ctts", 1, &[(4, 0)])), 4)]);
	assert!(Composition::read(&zero_delta, 1).is_none());
	let bad_stts_count = {
		let mut stbl = full(b"stts", 0, &w(&[99, 4, 10]));
		stbl.extend(table(b"ctts", 1, &[(4, 0)]));
		stbl.extend(full(b"stsz", 0, &w(&[100, 4])));
		mp4(&[bare_trak(1, 1000, stbl)])
	};
	assert!(Composition::read(&bad_stts_count, 1).is_none());
	let ctts_count_mismatch =
		mp4(&[trak(1, 1000, table(b"stts", 0, &[(4, 10)]), Some(table(b"ctts", 1, &[(2, 0)])), 4)]);
	assert!(Composition::read(&ctts_count_mismatch, 1).is_none());
	let stsz_count_mismatch =
		mp4(&[trak(1, 1000, table(b"stts", 0, &[(4, 10)]), Some(table(b"ctts", 1, &[(4, 0)])), 2)]);
	assert!(Composition::read(&stsz_count_mismatch, 1).is_none());
	let ctts_overrun = {
		let mut stbl = table(b"stts", 0, &[(4, 10)]);
		stbl.extend(full(b"ctts", 1, &w(&[2, 4, 0])));
		stbl.extend(full(b"stsz", 0, &w(&[100, 4])));
		mp4(&[bare_trak(1, 1000, stbl)])
	};
	assert!(Composition::read(&ctts_overrun, 1).is_none());
	let ext_len_zero = {
		let mut body =
			trak(1, 1000, table(b"stts", 0, &[(4, 10)]), Some(table(b"ctts", 1, &[(4, 0)])), 4);
		body.extend(w(&[1]));
		body.extend_from_slice(b"free");
		body.extend_from_slice(&0u64.to_be_bytes());
		MediaSource::bytes(atom(b"moov", &body), Some("mp4".to_string()))
	};
	assert!(Composition::read(&ext_len_zero, 1).is_none());
	let stsz_short_body = {
		let mut stbl = table(b"stts", 0, &[(4, 10)]);
		stbl.extend(table(b"ctts", 1, &[(4, 0)]));
		stbl.extend(full(b"stsz", 0, &w(&[100])));
		stbl.extend(atom(b"free", &w(&[0, 0])));
		mp4(&[bare_trak(1, 1000, stbl)])
	};
	assert!(Composition::read(&stsz_short_body, 1).is_none());
	let v0_negative_offset = mp4(&[trak(
		1,
		1000,
		table(b"stts", 0, &[(4, 40)]),
		Some(table(b"ctts", 0, &[(4, 4294964296)])),
		4,
	)]);
	assert!(Composition::read(&v0_negative_offset, 1).is_none());
}

#[test]
fn ffmpeg_v0_edit_accepted() {
	let source = edited(1, Some((0, 1000)), atom(b"edts", &elst(0, &[(240, 40, 1, 0)])));
	let c = read(&source, 1);
	assert_eq!([c.pts(0), c.pts(40), c.pts(80), c.pts(120)], [
		Some(0),
		Some(80),
		Some(40),
		Some(200)
	]);
	assert_eq!(c.duration(), 0.24);
	assert_eq!(c.fps(), Some(25.0));
}

#[test]
fn reordered_vfr_full_span_edit() {
	let source = |segment, movie_timescale| {
		let mut stbl = table(b"stts", 0, &[(3, 40), (1, 80), (1, 40)]);
		stbl.extend(table(b"ctts", 0, &[(1, 40), (1, 80), (1, 0), (1, 120), (1, 0)]));
		stbl.extend(full(b"stsz", 0, &w(&[100, 5])));
		let mut track = full(b"tkhd", 0, &w(&[0, 0, 1, 0, 0]));
		track.extend(atom(b"edts", &elst(0, &[(segment, 40, 1, 0)])));
		track.extend(mdia(1000, stbl));
		mp4(&[mvhd(0, movie_timescale), atom(b"trak", &track)])
	};
	let c = read(&source(240, 1000), 1);
	assert_eq!([0, 40, 80, 120, 200].map(|dts| c.pts(dts)), [0, 80, 40, 200, 160].map(Some));
	assert_eq!(c.duration(), 0.24);
	assert_eq!(read(&source(280, 1000), 1).duration(), 0.28);
	assert_eq!(read(&source(719, 2997), 1).duration(), 0.24);
	assert!(Composition::read(&source(200, 1000), 1).is_none());
	assert!(Composition::read(&source(2, 10), 1).is_none());
}

#[test]
fn ffmpeg_v1_edit_movie_timescale_rounding() {
	for (segment, want) in [(719u64, true), (720, true), (718, false), (721, false)] {
		let source = edited(1, Some((1, 2997)), atom(b"edts", &elst(1, &[(segment, 40, 1, 0)])));
		let got = Composition::read(&source, 1);
		assert_eq!(got.is_some(), want, "segment {segment}");
		if let Some(c) = got {
			assert_eq!([c.pts(0), c.pts(120)], [Some(0), Some(200)]);
			assert_eq!(c.duration(), 0.24);
		}
	}
}

#[test]
fn elst_selected_track_only() {
	let tracks = [
		edit_track(1, atom(b"edts", &elst(0, &[(240, 40, 1, 0)]))),
		edit_track(2, atom(b"edts", &elst(0, &[(240, -1, 1, 0)]))),
	];
	let mut moov = mvhd(0, 1000);
	moov.extend(tracks.concat());
	let source = MediaSource::bytes(atom(b"moov", &moov), Some("mp4".to_string()));
	assert!(Composition::read(&source, 1).is_some());
	assert!(Composition::read(&source, 2).is_none());
}

#[test]
fn elst_malformed_rejected() {
	let valid = elst(0, &[(240, 40, 1, 0)]);
	let mut trailing = w(&[1, 240, 40]);
	trailing.extend(1u16.to_be_bytes());
	trailing.extend(0u16.to_be_bytes());
	trailing.extend(w(&[0]));
	let cases = [
		atom(b"edts", &elst(0, &[(160, 40, 1, 0)])),
		atom(b"edts", &elst(0, &[(240, 80, 1, 0)])),
		atom(b"edts", &elst(0, &[(240, -1, 1, 0)])),
		atom(b"edts", &elst(0, &[(120, 40, 1, 0), (120, 160, 1, 0)])),
		atom(b"edts", &elst(0, &[(240, 40, 2, 0)])),
		atom(b"edts", &elst(0, &[(240, 40, 1, 1)])),
		atom(b"edts", &elst(0, &[(240, 40, 0, 0)])),
		atom(b"edts", &elst(2, &[(240, 40, 1, 0)])),
		atom(b"edts", &elst(255, &[(240, 40, 1, 0)])),
		atom(b"edts", &[valid.clone(), valid.clone()].concat()),
		[atom(b"edts", &valid.clone()), atom(b"edts", &valid)].concat(),
		atom(b"edts", &full(b"elst", 0, &w(&[1, 240, 40]))),
		atom(b"edts", &atom(b"elst", &w(&[1]))),
		atom(b"edts", &full(b"elst", 0, &trailing)),
	];
	for middle in cases {
		assert!(Composition::read(&edited(1, Some((0, 1000)), middle), 1).is_none());
	}
}

#[test]
fn elst_missing_mvhd_rejected() {
	let source = edited(1, None, atom(b"edts", &elst(0, &[(240, 40, 1, 0)])));
	assert!(Composition::read(&source, 1).is_none());
}

#[path = "demux.rs"]
mod demux;
