//! Audio probing, waveform extraction, and playback.
//!
//! Uses `symphonia` 0.6 (`WAV`, `AIFF`, `FLAC`, `MP3`, `AAC`, `ALAC`, `Vorbis`,
//! `PCM`/`ADPCM`, `Ogg`, `MP4`, `MKV`/`WebM`, `CAF`) together with pure-Rust
//! `symphonia-opus` for Opus streams, feeding platform-native streaming PCM
//! sinks from [`stencil_platform::audio`].

mod player;
mod probe;

use std::{fs::File, io::Cursor, sync::Arc};

use symphonia::core::{
	codecs::registry::CodecRegistry,
	common::Tier,
	errors::Error as SymphoniaError,
	formats::probe::Hint,
	io::{MediaSource as SymphoniaSource, MediaSourceStream, MediaSourceStreamOptions},
};
use symphonia_opus::OpusDecoder;

pub use self::{
	player::{AudioPlayer, AudioState},
	probe::{AudioInfo, AudioMetadata, extract_waveform, probe_audio},
};
use crate::{
	error::{AvError, Result},
	source::MediaSource,
};

/// Builds a `symphonia` [`CodecRegistry`] with every enabled built-in audio
/// decoder plus [`OpusDecoder`] from `symphonia-opus`.
pub fn make_codec_registry() -> CodecRegistry {
	let mut registry = CodecRegistry::new();
	symphonia::default::register_enabled_codecs(&mut registry);
	registry.register_audio_decoder_at_tier::<OpusDecoder>(Tier::Fallback);
	registry
}

/// Opens `source` as a buffered `symphonia` [`MediaSourceStream`] alongside a
/// format [`Hint`] populated from the source's extension, if known.
///
/// # Errors
///
/// Returns [`AvError::Io`] if a file-backed source cannot be opened.
pub fn open_media_source_stream(
	source: &MediaSource,
) -> Result<(MediaSourceStream<'static>, Hint)> {
	let boxed: Box<dyn SymphoniaSource> = match source {
		MediaSource::Path(path) => Box::new(File::open(path)?),
		MediaSource::Bytes { data, .. } => Box::new(Cursor::new(Arc::clone(data))),
	};
	Ok(media_source_stream(source, boxed))
}

fn media_source_stream(
	source: &MediaSource,
	boxed: Box<dyn SymphoniaSource>,
) -> (MediaSourceStream<'static>, Hint) {
	let mut hint = Hint::new();
	if let Some(ext) = source.extension() {
		hint.with_extension(&ext);
	}
	let stream = MediaSourceStream::new(boxed, MediaSourceStreamOptions::default());
	(stream, hint)
}

#[cfg(target_os = "android")]
pub(crate) fn video_file_stream(
	source: &MediaSource,
	file: File,
) -> (MediaSourceStream<'static>, Hint) {
	use std::{io, os::unix::fs::FileExt};

	struct PositionedFile {
		file: File,
		pos:  u64,
	}

	impl io::Read for PositionedFile {
		fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
			let n = self.file.read_at(buf, self.pos)?;
			self.pos += n as u64;
			Ok(n)
		}
	}

	impl io::Seek for PositionedFile {
		fn seek(&mut self, from: io::SeekFrom) -> io::Result<u64> {
			self.pos = match from {
				io::SeekFrom::Start(pos) => Some(pos),
				io::SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
				io::SeekFrom::End(delta) => self.file.metadata()?.len().checked_add_signed(delta),
			}
			.ok_or(io::ErrorKind::InvalidInput)?;
			Ok(self.pos)
		}
	}

	impl SymphoniaSource for PositionedFile {
		fn is_seekable(&self) -> bool {
			true
		}

		fn byte_len(&self) -> Option<u64> {
			self.file.byte_len()
		}
	}

	if file.is_seekable() {
		media_source_stream(source, Box::new(PositionedFile { file, pos: 0 }))
	} else {
		media_source_stream(source, Box::new(file))
	}
}

/// Returns the total byte length of `source` when cheaply known.
fn source_byte_len(source: &MediaSource) -> Option<u64> {
	match source {
		MediaSource::Path(path) => std::fs::metadata(path).ok().map(|meta| meta.len()),
		MediaSource::Bytes { data, .. } => Some(data.len() as u64),
	}
}

/// Maps a `symphonia` error into an [`AvError`].
fn map_symphonia_error(err: SymphoniaError) -> AvError {
	match err {
		SymphoniaError::IoError(io) => AvError::Io(io),
		SymphoniaError::Unsupported(msg) => AvError::UnsupportedFormat(msg.to_string()),
		SymphoniaError::DecodeError(msg) => AvError::Decode(msg.to_string()),
		SymphoniaError::SeekError(kind) => AvError::Decode(format!("seek failed: {kind:?}")),
		SymphoniaError::LimitError(msg) => AvError::Decode(format!("limit reached: {msg}")),
		SymphoniaError::ResetRequired => AvError::Decode("stream reset required".to_string()),
		other => AvError::Decode(other.to_string()),
	}
}

#[cfg(test)]
pub(crate) mod test_support {
	use std::sync::Arc;

	/// Synthesizes a valid uncompressed 16-bit PCM WAV buffer containing a sine
	/// wave, useful for unit testing probing, waveform extraction, and playback.
	pub fn synth_wav_pcm16(
		sample_rate: u32,
		channels: u16,
		freq_hz: f32,
		duration_secs: f32,
		amplitude: f32,
	) -> Arc<[u8]> {
		synth_wav_pcm16_with_envelope(sample_rate, channels, freq_hz, duration_secs, |_| amplitude)
	}

	/// Synthesizes a 16-bit PCM WAV buffer whose amplitude envelope is evaluated
	/// at normalized time `t in [0.0, 1.0]`.
	pub fn synth_wav_pcm16_with_envelope(
		sample_rate: u32,
		channels: u16,
		freq_hz: f32,
		duration_secs: f32,
		envelope: impl Fn(f32) -> f32,
	) -> Arc<[u8]> {
		let total_frames = ((sample_rate as f32) * duration_secs).round().max(1.0) as usize;
		let bytes_per_sample = 2usize;
		let data_bytes = total_frames * usize::from(channels) * bytes_per_sample;
		let mut out = Vec::with_capacity(44 + data_bytes);

		// RIFF header.
		out.extend_from_slice(b"RIFF");
		out.extend_from_slice(&((36 + data_bytes) as u32).to_le_bytes());
		out.extend_from_slice(b"WAVE");

		// fmt chunk (PCM = 1, 16-bit).
		let block_align = channels * bytes_per_sample as u16;
		let byte_rate = sample_rate * u32::from(block_align);
		out.extend_from_slice(b"fmt ");
		out.extend_from_slice(&16u32.to_le_bytes());
		out.extend_from_slice(&1u16.to_le_bytes());
		out.extend_from_slice(&channels.to_le_bytes());
		out.extend_from_slice(&sample_rate.to_le_bytes());
		out.extend_from_slice(&byte_rate.to_le_bytes());
		out.extend_from_slice(&block_align.to_le_bytes());
		out.extend_from_slice(&16u16.to_le_bytes());

		// data chunk.
		out.extend_from_slice(b"data");
		out.extend_from_slice(&(data_bytes as u32).to_le_bytes());

		let sr = sample_rate as f32;
		let denom = (total_frames.saturating_sub(1)).max(1) as f32;
		for frame in 0..total_frames {
			let t = frame as f32 / denom;
			let amp = envelope(t).clamp(0.0, 1.0);
			let phase = std::f32::consts::TAU * freq_hz * (frame as f32 / sr);
			let sample = (phase.sin() * amp * 32_767.0)
				.round()
				.clamp(-32_768.0, 32_767.0) as i16;
			let bytes = sample.to_le_bytes();
			for _ in 0..channels {
				out.extend_from_slice(&bytes);
			}
		}

		Arc::from(out)
	}
}
