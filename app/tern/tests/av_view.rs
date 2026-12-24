//! Opening audio and video files in Tern mounts the native GPU audio view
//! (`.ed-audio`) in `Mode::Audio` and native GPU video view (`.ed-video`) in
//! `Mode::Video` without touching a platform webview (`.ed-ext-page`), renders
//! them cleanly, and switches to hex and back.

use stencil_harness::{Session, Viewport};
use stencil_image::{Format, Limits, decode};
use stencil_window::Json;
use tern::view::Tern;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

/// How many elements `selector` matches.
fn count(session: &mut Session<Tern>, selector: &str) -> usize {
	let dump = run(session, &format!("dump {selector}")).expect("dump");
	dump["elements"].as_array().map_or(0, Vec::len)
}

/// Builds a valid 1-second 440 Hz 16-bit mono PCM WAV at 44 100 Hz.
fn sine_wav_440hz() -> Vec<u8> {
	let sample_rate = 44_100u32;
	let num_samples = sample_rate as usize;
	let data_len = (num_samples * 2) as u32;
	let mut wav = Vec::with_capacity(44 + data_len as usize);
	wav.extend_from_slice(b"RIFF");
	wav.extend_from_slice(&(36 + data_len).to_le_bytes());
	wav.extend_from_slice(b"WAVEfmt ");
	wav.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
	wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
	wav.extend_from_slice(&1u16.to_le_bytes()); // 1 channel (mono)
	wav.extend_from_slice(&sample_rate.to_le_bytes());
	wav.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
	wav.extend_from_slice(&2u16.to_le_bytes()); // block align
	wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
	wav.extend_from_slice(b"data");
	wav.extend_from_slice(&data_len.to_le_bytes());
	for i in 0..num_samples {
		let t = i as f32 / sample_rate as f32;
		let s = (2.0 * std::f32::consts::PI * 440.0 * t).sin();
		let sample = (s * 24_000.0) as i16;
		wav.extend_from_slice(&sample.to_le_bytes());
	}
	wav
}

/// Builds a valid 3-frame 64×48 uncompressed 24-bit BGR DIB RIFF AVI with
/// solid vivid green and vivid blue frames.
fn three_frame_avi() -> Vec<u8> {
	let width = 64u32;
	let height = 48u32;
	let fps = 1u32;
	let colors_rgb: [[u8; 3]; 3] = [[30, 220, 60], [30, 80, 230], [30, 220, 60]];
	let frame_bytes = (width * height * 3) as usize;

	let mut movi_body = Vec::with_capacity(4 + colors_rgb.len() * (8 + frame_bytes));
	movi_body.extend_from_slice(b"movi");
	for [r, g, b] in colors_rgb {
		movi_body.extend_from_slice(b"00db");
		movi_body.extend_from_slice(&(frame_bytes as u32).to_le_bytes());
		for _ in 0..(width * height) {
			movi_body.extend_from_slice(&[b, g, r]);
		}
	}

	// avih (56 bytes).
	let us_per_frame = 1_000_000u32 / fps;
	let mut avih = vec![0u8; 56];
	avih[0..4].copy_from_slice(&us_per_frame.to_le_bytes());
	avih[16..20].copy_from_slice(&(colors_rgb.len() as u32).to_le_bytes());
	avih[24..28].copy_from_slice(&1u32.to_le_bytes()); // dwStreams = 1
	avih[32..36].copy_from_slice(&width.to_le_bytes());
	avih[36..40].copy_from_slice(&height.to_le_bytes());

	// strh (56 bytes) for video stream 0.
	let mut strh = vec![0u8; 56];
	strh[0..4].copy_from_slice(b"vids");
	strh[4..8].copy_from_slice(b"DIB ");
	strh[20..24].copy_from_slice(&1u32.to_le_bytes()); // dwScale
	strh[24..28].copy_from_slice(&fps.to_le_bytes()); // dwRate
	strh[32..36].copy_from_slice(&(colors_rgb.len() as u32).to_le_bytes()); // dwLength

	// strf (BITMAPINFOHEADER, 40 bytes): uncompressed 24-bit BGR (BI_RGB = 0).
	let mut strf = vec![0u8; 40];
	strf[0..4].copy_from_slice(&40u32.to_le_bytes());
	strf[4..8].copy_from_slice(&width.to_le_bytes());
	strf[8..12].copy_from_slice(&(height as i32).to_le_bytes());
	strf[12..14].copy_from_slice(&1u16.to_le_bytes()); // biPlanes
	strf[14..16].copy_from_slice(&24u16.to_le_bytes()); // biBitCount
	strf[20..24].copy_from_slice(&(frame_bytes as u32).to_le_bytes()); // biSizeImage

	// LIST strl.
	let mut strl_body = Vec::new();
	strl_body.extend_from_slice(b"strl");
	strl_body.extend_from_slice(b"strh");
	strl_body.extend_from_slice(&(strh.len() as u32).to_le_bytes());
	strl_body.extend_from_slice(&strh);
	strl_body.extend_from_slice(b"strf");
	strl_body.extend_from_slice(&(strf.len() as u32).to_le_bytes());
	strl_body.extend_from_slice(&strf);

	// LIST hdrl.
	let mut hdrl_body = Vec::new();
	hdrl_body.extend_from_slice(b"hdrl");
	hdrl_body.extend_from_slice(b"avih");
	hdrl_body.extend_from_slice(&(avih.len() as u32).to_le_bytes());
	hdrl_body.extend_from_slice(&avih);
	hdrl_body.extend_from_slice(b"LIST");
	hdrl_body.extend_from_slice(&(strl_body.len() as u32).to_le_bytes());
	hdrl_body.extend_from_slice(&strl_body);

	// Top-level RIFF AVI container.
	let mut avi = Vec::new();
	avi.extend_from_slice(b"RIFF");
	let riff_size = 4 + 8 + hdrl_body.len() + 8 + movi_body.len();
	avi.extend_from_slice(&(riff_size as u32).to_le_bytes());
	avi.extend_from_slice(b"AVI ");
	avi.extend_from_slice(b"LIST");
	avi.extend_from_slice(&(hdrl_body.len() as u32).to_le_bytes());
	avi.extend_from_slice(&hdrl_body);
	avi.extend_from_slice(b"LIST");
	avi.extend_from_slice(&(movi_body.len() as u32).to_le_bytes());
	avi.extend_from_slice(&movi_body);
	avi
}

#[test]
fn audio_opens_natively_and_renders_waveform_without_webview() {
	let dir = tempfile::tempdir().expect("tempdir");
	let wav_path = dir.path().join("tone-440hz.wav");
	std::fs::write(&wav_path, sine_wav_440hz()).expect("write wav");
	let out_dir = dir.path().join("shots");

	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 1100.0, height: 800.0, scale: 1.0 };
	session
		.open("audio-view", out_dir, viewport, false, "")
		.expect("tern boots");

	let wav_str = wav_path.to_string_lossy();
	let open_cmd = format!("file open {wav_str:?}");
	for line in ["ready", &open_cmd, "file wait", "wait 200"] {
		run(&mut session, line);
	}

	let state = run(&mut session, "state").expect("state replies");
	let blocks = state["file_blocks"].as_array().expect("file_blocks array");
	assert_eq!(blocks.len(), 1, "one file block open: {blocks:?}");
	assert_eq!(blocks[0]["kind"], "audio", "kind is audio: {blocks:?}");
	assert_eq!(blocks[0]["mode"], "audio", "mode is audio: {blocks:?}");
	assert_eq!(blocks[0]["load"], "ready", "audio loaded: {blocks:?}");

	let audio_dump = run(&mut session, "dump .ed-audio").expect("dump .ed-audio");
	let audio_els = audio_dump["elements"].as_array().expect("elements");
	assert_eq!(audio_els.len(), 1, "native .ed-audio view mounted: {audio_dump}");
	let rect = audio_els[0]["rect"].as_array().expect("rect");
	let rw = rect[2].as_f64().expect("w") as u32;
	let rh = rect[3].as_f64().expect("h") as u32;
	assert!(rw > 200 && rh > 100, "audio view has layout size: {rect:?}");
	assert_eq!(count(&mut session, ".ed-ext-page"), 0, "no platform webview mounted for audio");

	// Render a GPU frame and verify a valid PNG was captured.
	let shot = run(&mut session, "shot audio-native").expect("shot replies");
	let png_path = shot["png"].as_str().expect("png path");
	let png_bytes = std::fs::read(png_path).expect("read shot png");
	let bitmap = decode(Format::Png, &png_bytes, Limits::NONE).expect("decode shot png");
	assert!(bitmap.width > 0 && bitmap.height > 0, "decoded audio shot has pixels");

	// Switching to hex mode and back to native audio mode works cleanly.
	for line in ["file mode hex", "file wait", "wait 100"] {
		run(&mut session, line);
	}
	let hex_state = run(&mut session, "state").expect("state replies");
	assert_eq!(hex_state["file_blocks"][0]["mode"], "hex");

	for line in ["file mode audio", "file wait", "wait 100"] {
		run(&mut session, line);
	}
	let back_state = run(&mut session, "state").expect("state replies");
	assert_eq!(back_state["file_blocks"][0]["mode"], "audio");
	assert_eq!(
		count(&mut session, ".ed-ext-page"),
		0,
		"still no platform webview after audio mode switch"
	);
}

#[test]
fn video_opens_natively_and_renders_frame_without_webview() {
	let dir = tempfile::tempdir().expect("tempdir");
	let avi_path = dir.path().join("color-frames.avi");
	std::fs::write(&avi_path, three_frame_avi()).expect("write avi");
	let out_dir = dir.path().join("shots");

	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 1100.0, height: 800.0, scale: 1.0 };
	session
		.open("video-view", out_dir, viewport, false, "")
		.expect("tern boots");

	let avi_str = avi_path.to_string_lossy();
	let open_cmd = format!("file open {avi_str:?}");
	for line in ["ready", &open_cmd, "file wait", "wait 200"] {
		run(&mut session, line);
	}

	let state = run(&mut session, "state").expect("state replies");
	let blocks = state["file_blocks"].as_array().expect("file_blocks array");
	assert_eq!(blocks.len(), 1, "one file block open: {blocks:?}");
	assert_eq!(blocks[0]["kind"], "video", "kind is video: {blocks:?}");
	assert_eq!(blocks[0]["mode"], "video", "mode is video: {blocks:?}");
	assert_eq!(blocks[0]["load"], "ready", "video loaded: {blocks:?}");

	let video_dump = run(&mut session, "dump .ed-video").expect("dump .ed-video");
	let video_els = video_dump["elements"].as_array().expect("elements");
	assert_eq!(video_els.len(), 1, "native .ed-video view mounted: {video_dump}");
	let rect = video_els[0]["rect"].as_array().expect("rect");
	let rx = rect[0].as_f64().expect("x").max(0.0) as u32;
	let ry = rect[1].as_f64().expect("y").max(0.0) as u32;
	let rw = rect[2].as_f64().expect("w") as u32;
	let rh = rect[3].as_f64().expect("h") as u32;
	assert!(rw > 200 && rh > 150, "video view has layout size: {rect:?}");
	assert_eq!(count(&mut session, ".ed-ext-page"), 0, "no platform webview mounted for video");

	// Render a GPU frame and verify colored video pixels are drawn inside
	// `.ed-video`.
	let shot = run(&mut session, "shot video-native").expect("shot replies");
	let png_path = shot["png"].as_str().expect("png path");
	let png_bytes = std::fs::read(png_path).expect("read shot png");
	let bitmap = decode(Format::Png, &png_bytes, Limits::NONE).expect("decode shot png");

	let x0 = rx.min(bitmap.width);
	let y0 = ry.min(bitmap.height);
	let x1 = (rx + rw).min(bitmap.width);
	let y1 = (ry + rh).min(bitmap.height);
	let mut colored_pixels = 0usize;
	for y in y0..y1 {
		for x in x0..x1 {
			let [r, g, b, _] = bitmap.pixel(x, y).0;
			let is_green = g > 150 && r < 100 && b < 120;
			let is_blue = b > 150 && r < 100 && g < 140;
			if is_green || is_blue {
				colored_pixels += 1;
			}
		}
	}
	assert!(
		colored_pixels > 500,
		"expected rendered green/blue video frame inside .ed-video ({x0}..{x1}, {y0}..{y1}), saw \
		 {colored_pixels} colored pixels"
	);

	// Switching to hex mode and back to native video mode works cleanly.
	for line in ["file mode hex", "file wait", "wait 100"] {
		run(&mut session, line);
	}
	let hex_state = run(&mut session, "state").expect("state replies");
	assert_eq!(hex_state["file_blocks"][0]["mode"], "hex");

	for line in ["file mode video", "file wait", "wait 100"] {
		run(&mut session, line);
	}
	let back_state = run(&mut session, "state").expect("state replies");
	assert_eq!(back_state["file_blocks"][0]["mode"], "video");
	assert_eq!(
		count(&mut session, ".ed-ext-page"),
		0,
		"still no platform webview after video mode switch"
	);

	for line in ["size 384 832 1", "phone", "home-indicator 34", "wait 300"] {
		run(&mut session, line);
	}
	let tap = |session: &mut Session<Tern>, selector: &str| {
		let ui = &session.app().ui;
		let nodes = ui.query_all(selector).expect("selector");
		assert_eq!(nodes.len(), 1, "expected one {selector}");
		let node = nodes[0];
		let at = ui.rect_now(node).raw().center();
		assert!(
			ui.hit_test(at.x, at.y)
				.is_some_and(|hit| ui.inclusive_ancestors(hit).any(|n| n == node)),
			"{selector} covered at {at:?}"
		);
		run(session, &format!("touch tap 1 {} {}", at.x, at.y));
	};
	assert_eq!(count(&mut session, ".ed-video.hud"), 0);
	tap(&mut session, ".ed.touch .ed-video-stage");
	run(&mut session, "wait 200");
	assert_eq!(count(&mut session, ".ed-video.hud:not(.playing)"), 1);
	tap(&mut session, ".ed-video .ed-av-play");
	run(&mut session, "wait 100");
	assert_eq!(count(&mut session, ".ed-video.playing"), 1);
	tap(&mut session, ".ed-info-btn:not(.ed-off)");
	assert_eq!(count(&mut session, ".ed-facts-info"), 1);
}
