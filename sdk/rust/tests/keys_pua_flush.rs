//! Regression tests for modifyOtherKeys and kitty private-use symbols, shared
//! case folding and Alt+Escape flush.

use tern_sdk::keys::{Decoder, Key};

fn decode_all(bytes: &[u8]) -> Vec<Key> {
	let mut d = Decoder::new();
	let mut out = d.feed(bytes);
	out.extend(d.flush());
	out
}

fn assert_splits(bytes: &[u8], want: &[Key]) {
	assert_eq!(decode_all(bytes), want, "whole buffer {bytes:?}");
	for split in 1..bytes.len() {
		let mut d = Decoder::new();
		let mut got = d.feed(&bytes[..split]);
		got.extend(d.feed(&bytes[split..]));
		got.extend(d.flush());
		assert_eq!(got, want, "split {split} of {bytes:?}");
	}
}

#[test]
fn modify_other_keys_decodes_private_use_symbols() {
	for code in [57455u32, 57504, 57523, 63743] {
		for m in [5u32, 3, 9] {
			let seq = format!("\x1b[27;{m};{code}~");
			let keys = decode_all(seq.as_bytes());
			assert_eq!(keys.len(), 1, "{seq:?}");
			let k = &keys[0];
			assert_eq!(k.name, char::from_u32(code).unwrap().to_string());
			assert_eq!(k.text, None);
			assert_eq!((k.ctrl, k.alt, k.meta, k.shift), (m == 5, m == 3, m == 9, false), "{seq:?}");
			assert_splits(seq.as_bytes(), &keys);
		}
	}
}

#[test]
fn modify_other_keys_keeps_functional_and_invalid_codes_dropped() {
	for code in [57344u32, 57400, 57414, 57454, 31, 128, 55296, 1114112] {
		let seq = format!("\x1b[27;5;{code}~");
		assert!(decode_all(seq.as_bytes()).is_empty(), "{seq:?}");
	}
}

#[test]
fn modify_other_keys_lowercase_that_expands_keeps_character_name() {
	let ctrl_i_dot = decode_all(b"\x1b[27;5;304~");
	assert_eq!(ctrl_i_dot.len(), 1);
	assert_eq!(ctrl_i_dot[0].name, "İ");
	assert!(ctrl_i_dot[0].ctrl && !ctrl_i_dot[0].shift);
	assert_eq!(ctrl_i_dot[0].text, None);

	let alt_i_dot = decode_all(b"\x1b[27;3;304~");
	assert_eq!(alt_i_dot.len(), 1);
	assert_eq!(alt_i_dot[0].name, "İ");
	assert!(alt_i_dot[0].alt && !alt_i_dot[0].shift);

	assert_eq!(decode_all(b"\x1b[27;5;65~")[0].name, "a");
	assert!(decode_all(b"\x1b[27;5;65~")[0].shift);
}

#[test]
fn flush_of_alt_escape_then_unfinished_sequence_keeps_alt_escape() {
	for (bytes, name, text, shift) in
		[(b"\x1b\x1b[".as_slice(), "[", "[", false), (b"\x1b\x1bO".as_slice(), "o", "O", true)]
	{
		let mut d = Decoder::new();
		assert!(d.feed(bytes).is_empty(), "held until flush");
		let flushed = d.flush();
		assert_eq!(flushed.len(), 2, "{bytes:?} -> {flushed:?}");
		assert_eq!(flushed[0].name, "escape");
		assert!(flushed[0].alt && !flushed[0].ctrl);
		assert_eq!(flushed[1].name, name);
		assert_eq!(flushed[1].text.as_deref(), Some(text));
		assert!(!flushed[1].alt);
		assert_eq!(flushed[1].shift, shift);
		assert!(d.flush().is_empty());
	}
}

#[test]
fn complete_alt_sequence_after_escape_still_decodes_as_alt() {
	let up = decode_all(b"\x1b\x1b[A");
	assert_eq!(up.len(), 1);
	assert_eq!(up[0].name, "up");
	assert!(up[0].alt);

	let a = decode_all(b"\x1b\x1ba");
	assert_eq!(a.len(), 2);
	assert_eq!(a[0].name, "escape");
	assert!(a[0].alt);
	assert_eq!(a[1].name, "a");
}

#[test]
fn flush_drops_parameters_after_alt_escape_introducer() {
	let seq = b"\x1b\x1b[1;5";
	for split in 0..=seq.len() {
		let mut d = Decoder::new();
		assert!(d.feed(&seq[..split]).is_empty(), "first part {split}");
		assert!(d.feed(&seq[split..]).is_empty(), "second part {split}");
		assert!(d.flush().is_empty(), "flush {split}");
		assert!(!d.pending(), "nothing left held {split}");
		assert!(d.feed(b"x")[0].is("x"));
	}
}

#[test]
fn kitty_private_use_symbols_above_functional_range_decode() {
	let glyph = char::from_u32(57504).unwrap();
	assert_splits(b"\x1b[57504;5u", &[Key { ctrl: true, ..Key::named(glyph.to_string()) }]);
	let alt_glyph = decode_all(b"\x1b[57504;3u");
	assert_eq!(alt_glyph.len(), 1);
	assert_eq!(alt_glyph[0].name, glyph.to_string());
	assert!(alt_glyph[0].alt && !alt_glyph[0].ctrl && !alt_glyph[0].shift);
	assert!(decode_all(b"\x1b[57344u").is_empty());
	assert!(decode_all(b"\x1b[57454u").is_empty());
}

#[test]
fn i_dot_uses_one_name_across_typed_modify_other_keys_and_kitty() {
	let typed = decode_all("İ".as_bytes());
	assert_eq!(typed, vec![Key { text: Some("İ".into()), ..Key::named("İ") }]);
	assert!(typed[0].is("İ"));
	assert_splits(b"\x1b[27;1;304~", &typed);
	assert_splits(b"\x1b[304u", &typed);

	let ctrl = decode_all(b"\x1b[27;5;304~");
	assert_eq!(ctrl.len(), 1);
	assert!(ctrl[0].is("ctrl+İ"));
	assert_splits(b"\x1b[304;5u", &ctrl);
}
