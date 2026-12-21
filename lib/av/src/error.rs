//! Error types for native audio and video decoding and playback.

use thiserror::Error;

/// Errors returned by `stencil-av` audio and video operations.
#[derive(Debug, Error)]
pub enum AvError {
	/// The media container or codec is unsupported or invalid.
	#[error("unsupported media format: {0}")]
	UnsupportedFormat(String),

	/// The source contains no playable audio track.
	#[error("no playable audio track found")]
	NoAudioTrack,

	/// The source contains no playable video track.
	#[error("no playable video track found")]
	NoVideoTrack,

	/// A container demuxer or codec failed while decoding frames.
	#[error("media decode error: {0}")]
	Decode(String),

	#[cfg(any(target_os = "android", test))]
	#[doc(hidden)]
	#[error("Android AVC: CodecErrorReclaimed (1101)")]
	CodecErrorReclaimed,

	/// A platform media backend failed to initialize or play.
	#[error("media backend error: {0}")]
	Backend(String),

	/// An I/O error occurred while reading the media file.
	#[error("I/O error: {0}")]
	Io(#[from] std::io::Error),
}

impl From<stencil_platform::audio::AudioError> for AvError {
	fn from(error: stencil_platform::audio::AudioError) -> Self {
		Self::Backend(error.to_string())
	}
}

/// Convenience result alias for `stencil-av`.
pub type Result<T> = std::result::Result<T, AvError>;
