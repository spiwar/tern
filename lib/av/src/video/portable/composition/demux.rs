use symphonia::core::{
	codecs::{
		CodecParameters, video::well_known::extra_data::VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG,
	},
	formats::{FormatOptions, TrackType},
	meta::MetadataOptions,
};

use super::{
	super::{super::avc, Composition},
	atom, full, table, w,
};
use crate::{MediaSource, audio::open_media_source_stream};

const TS: u32 = 1000;
const DELTA: u32 = 40;
const N: u32 = 12;
const CTTS: &[(u32, u32)] = &[
	(1, 0),
	(1, 80),
	(2, (-40i32) as u32),
	(1, 40),
	(1, (-40i32) as u32),
	(1, 0),
	(1, 80),
	(2, (-40i32) as u32),
	(1, 40),
	(1, (-40i32) as u32),
];
const PTS: &[i64] = &[0, 120, 40, 80, 200, 160, 240, 360, 280, 320, 440, 400];

fn synth() -> (MediaSource, Vec<[u8; 6]>) {
	let samples: Vec<[u8; 6]> = (0..N as u8)
		.map(|i| [0, 0, 0, 2, if i == 0 || i == 6 { 0x65 } else { 0x41 }, i])
		.collect();
	let dur = N * DELTA;
	let ftyp = atom(b"ftyp", &[b"isom".as_slice(), &[0; 4], b"isom", b"avc1", b"mp42"].concat());
	let mdat = atom(b"mdat", &samples.concat());
	let stco = (ftyp.len() + 8) as u32;
	let avcc = [1, 100, 0, 31, 0xff, 0xe1, 0, 4, 0x67, 0x42, 0, 0x1f, 1, 0, 4, 0x68, 0xce, 6, 0xe2];
	let mut e = vec![0; 78];
	e[6..8].copy_from_slice(&1u16.to_be_bytes());
	e[24..28].copy_from_slice(&[0, 16, 0, 16]);
	e[28..32].copy_from_slice(&0x48_0000u32.to_be_bytes());
	e[32..36].copy_from_slice(&0x48_0000u32.to_be_bytes());
	e[40..42].copy_from_slice(&[0, 1]);
	e[74..78].copy_from_slice(&[0, 0x18, 0xff, 0xff]);
	e.extend_from_slice(&atom(b"avcC", &avcc));
	let stbl = [
		full(b"stsd", 0, &[w(&[1]), atom(b"avc1", &e)].concat()),
		table(b"stts", 0, &[(N, DELTA)]),
		table(b"ctts", 1, CTTS),
		full(b"stsc", 0, &w(&[1, 1, N, 1])),
		full(b"stsz", 0, &w(&[6, N])),
		full(b"stco", 0, &w(&[1, stco])),
	]
	.concat();
	let mdia = atom(
		b"mdia",
		&[
			full(b"mdhd", 0, &[w(&[0, 0, TS, dur]), vec![0; 4]].concat()),
			full(b"hdlr", 0, &[w(&[0, 0x76696465]), vec![0; 12]].concat()),
			atom(b"minf", &atom(b"stbl", &stbl)),
		]
		.concat(),
	);
	let trak = atom(
		b"trak",
		&[full(b"tkhd", 0, &[w(&[0, 0, 1, 0, dur]), vec![0; 14]].concat()), mdia].concat(),
	);
	let moov = atom(
		b"moov",
		&[
			full(
				b"mvhd",
				0,
				&[w(&[0, 0, TS, dur, 0x10000]), 0x100u16.to_be_bytes().to_vec()].concat(),
			),
			trak,
		]
		.concat(),
	);
	(MediaSource::bytes([ftyp, mdat, moov].concat(), Some("mp4".to_string())), samples)
}

#[test]
fn demux_and_seek() {
	let (source, samples) = synth();
	let comp = Composition::read(&source, 1).expect("composition");
	let probe = || {
		let (mss, hint) = open_media_source_stream(&source).expect("open");
		symphonia::default::get_probe()
			.probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
			.expect("probe")
	};
	let mut fmt = probe();
	let track = fmt.default_track(TrackType::Video).expect("track").clone();
	assert_eq!(track.id, 1);
	for (i, &pts) in PTS.iter().enumerate() {
		let pkt = fmt.next_packet().expect("packet").expect("some");
		assert_eq!(pkt.track_id, 1);
		let dts = pkt.pts.get();
		assert_eq!(dts, i as i64 * i64::from(DELTA));
		assert_eq!(comp.pts(dts), Some(pts));
		assert_eq!(pkt.data.as_ref(), samples[i].as_slice());
	}
	assert!(fmt.next_packet().expect("eof").is_none());
	let mut fmt = probe();
	let vp = track
		.codec_params
		.as_ref()
		.and_then(CodecParameters::video)
		.expect("params");
	let cfg = vp
		.extra_data
		.iter()
		.find(|e| e.id == VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG)
		.and_then(|e| avc::Config::parse(&e.data))
		.expect("config");
	for (secs, want_seek, want_dts, idx) in [(0.1, 40, 0, 0usize), (0.3, 360, 240, 6usize)] {
		let exact = comp.seek_dts(secs);
		assert_eq!(exact, Some(want_seek));
		avc::mp4_seek(fmt.as_mut(), track.id, track.time_base, secs, exact, cfg.length_size)
			.expect("seek");
		let pkt = fmt.next_packet().expect("packet").expect("some");
		assert_eq!(pkt.pts.get(), want_dts);
		assert_eq!(pkt.data.as_ref(), samples[idx].as_slice());
	}
}
