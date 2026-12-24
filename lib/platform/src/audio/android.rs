//! Blocking float PCM output through `AAudio` (Android API 26 and later).

use std::{ffi::c_void, ptr, sync::LazyLock};

use super::{AudioError, AudioSink};
use crate::dl::{Library, api};

const PCM_FLOAT: i32 = 2;
const LOW_LATENCY: i32 = 12;
const PAUSING: i32 = 5;
const PAUSED: i32 = 6;
const FLUSHING: i32 = 7;
const FLUSHED: i32 = 8;
const ERROR_TIMEOUT: i32 = -885;
const TIMEOUT_NS: i64 = 100_000_000;

#[repr(C)]
struct Builder {
	_opaque: [u8; 0],
}

#[repr(C)]
struct Stream {
	_opaque: [u8; 0],
}

api! {
	struct AAudioApi {
		fn AAudio_createStreamBuilder(*mut *mut Builder) -> i32;
		fn AAudioStreamBuilder_delete(*mut Builder) -> i32;
		fn AAudioStreamBuilder_setFormat(*mut Builder, i32);
		fn AAudioStreamBuilder_setSampleRate(*mut Builder, i32);
		fn AAudioStreamBuilder_setChannelCount(*mut Builder, i32);
		fn AAudioStreamBuilder_setPerformanceMode(*mut Builder, i32);
		fn AAudioStreamBuilder_openStream(*mut Builder, *mut *mut Stream) -> i32;
		fn AAudioStream_requestStart(*mut Stream) -> i32;
		fn AAudioStream_requestPause(*mut Stream) -> i32;
		fn AAudioStream_requestFlush(*mut Stream) -> i32;
		fn AAudioStream_requestStop(*mut Stream) -> i32;
		fn AAudioStream_close(*mut Stream) -> i32;
		fn AAudioStream_waitForStateChange(*mut Stream, i32, *mut i32, i64) -> i32;
		fn AAudioStream_write(*mut Stream, *const c_void, i32, i64) -> i32;
		fn AAudioStream_getFramesRead(*mut Stream) -> i64;
	}
}

static AAUDIO: LazyLock<Result<AAudioApi, String>> = LazyLock::new(|| {
	let library = Library::open(&[c"libaaudio.so"])
		.ok_or_else(|| "libaaudio.so unavailable (requires Android API 26)".to_owned())?;
	AAudioApi::load(library)
});

enum Playback {
	Empty,
	Paused,
	Running,
	Pausing { flush: bool },
	Flushing,
	Failed(AudioError),
}

impl Playback {
	fn settle(
		&mut self,
		mut wait: impl FnMut(i32) -> (i32, i32),
		request_flush: impl FnOnce() -> i32,
	) {
		if let Self::Pausing { flush } = *self {
			let (status, state) = wait(PAUSING);
			if status == ERROR_TIMEOUT {
				return;
			}
			if let Err(err) = check_transition("pause", status, state, PAUSED) {
				*self = Self::Failed(err);
				return;
			}
			*self = Self::Paused;
			if flush {
				self.begin_flush(request_flush());
			}
		}
		if matches!(self, Self::Flushing) {
			let (status, state) = wait(FLUSHING);
			if status != ERROR_TIMEOUT {
				*self = match check_transition("flush", status, state, FLUSHED) {
					Ok(()) => Self::Empty,
					Err(err) => Self::Failed(err),
				};
			}
		}
	}

	fn begin_flush(&mut self, status: i32) {
		*self = match check("flush", status) {
			Ok(()) => Self::Flushing,
			Err(err) => Self::Failed(err),
		};
	}

	fn start(&mut self, request: impl FnOnce() -> i32) -> Result<(), AudioError> {
		if matches!(self, Self::Empty | Self::Paused) {
			check("start", request())?;
			*self = Self::Running;
		}
		Ok(())
	}
}

fn check_transition(action: &str, status: i32, state: i32, done: i32) -> Result<(), AudioError> {
	check(action, status)?;
	if state != done {
		return Err(AudioError::Failed(format!("AAudio {action} left stream in state {state}")));
	}
	Ok(())
}

/// An exclusively owned `AAudio` output stream, with no callbacks or input.
pub(super) struct AAudioSink {
	api:                 &'static AAudioApi,
	stream:              *mut Stream,
	sample_rate:         u32,
	channels:            u16,
	volume:              f32,
	playback:            Playback,
	restart_after_flush: bool,
	start_error:         Option<AudioError>,
	base_frames:         u64,
	scaled:              Vec<f32>,
}

// SAFETY: AAudio allows transferring a stream between threads; calls must not
// overlap. The sink owns the stream exclusively and does not implement Sync.
unsafe impl Send for AAudioSink {}

impl AAudioSink {
	/// Opens a paused float PCM stream with the requested format.
	pub(super) fn try_open(sample_rate: u32, channels: u16) -> Result<Self, AudioError> {
		let api = AAUDIO
			.as_ref()
			.map_err(|err| AudioError::Unsupported(err.clone()))?;
		let rate = i32::try_from(sample_rate).map_err(|_| {
			AudioError::Unsupported(format!("unsupported AAudio sample rate: {sample_rate}"))
		})?;
		let mut builder = ptr::null_mut();
		let mut stream = ptr::null_mut();
		// SAFETY: Both out pointers are valid. AAudio initializes the builder
		// on success, and the builder stays live until deleted after opening.
		unsafe {
			check("create stream builder", (api.AAudio_createStreamBuilder)(&raw mut builder))?;
			(api.AAudioStreamBuilder_setFormat)(builder, PCM_FLOAT);
			(api.AAudioStreamBuilder_setSampleRate)(builder, rate);
			(api.AAudioStreamBuilder_setChannelCount)(builder, i32::from(channels));
			(api.AAudioStreamBuilder_setPerformanceMode)(builder, LOW_LATENCY);
			let status = (api.AAudioStreamBuilder_openStream)(builder, &raw mut stream);
			(api.AAudioStreamBuilder_delete)(builder);
			check("open stream", status)?;
		}
		Ok(Self {
			api,
			stream,
			sample_rate,
			channels,
			volume: 1.0,
			playback: Playback::Empty,
			restart_after_flush: false,
			start_error: None,
			base_frames: 0,
			scaled: Vec::new(),
		})
	}

	fn begin_pause(&mut self, flush: bool) {
		// SAFETY: The sink exclusively owns the live stream.
		let status = unsafe { (self.api.AAudioStream_requestPause)(self.stream) };
		self.playback = match check("pause", status) {
			Ok(()) => Playback::Pausing { flush },
			Err(err) => Playback::Failed(err),
		};
	}

	fn settle(&mut self) {
		if !matches!(self.playback, Playback::Pausing { .. } | Playback::Flushing) {
			return;
		}
		self.playback.settle(
			|pending| {
				let mut state = pending;
				// SAFETY: The sink exclusively owns the live stream, and `state`
				// is a valid out pointer for the bounded wait.
				let status = unsafe {
					(self.api.AAudioStream_waitForStateChange)(
						self.stream,
						pending,
						&raw mut state,
						TIMEOUT_NS,
					)
				};
				(status, state)
			},
			// SAFETY: The sink exclusively owns the live stream, now paused.
			|| unsafe { (self.api.AAudioStream_requestFlush)(self.stream) },
		);
		if matches!(self.playback, Playback::Empty) {
			self.base_frames = self.frames_read();
		}
	}

	fn frames_read(&self) -> u64 {
		// SAFETY: The stream stays live until Drop, and the sink is not Sync.
		u64::try_from(unsafe { (self.api.AAudioStream_getFramesRead)(self.stream) }).unwrap_or(0)
	}
}

impl AudioSink for AAudioSink {
	fn sample_rate(&self) -> u32 {
		self.sample_rate
	}

	fn channels(&self) -> u16 {
		self.channels
	}

	fn write_f32(&mut self, interleaved: &[f32]) -> Result<(), AudioError> {
		// A flush that timed out while playing has no later resume to finish it.
		if self.restart_after_flush {
			self.resume();
		}
		match &self.playback {
			Playback::Failed(err) => return Err(err.clone()),
			Playback::Pausing { .. } => return check("pause", ERROR_TIMEOUT),
			Playback::Flushing => return check("flush", ERROR_TIMEOUT),
			Playback::Empty | Playback::Paused => return self.start_error.clone().map_or(Ok(()), Err),
			Playback::Running => {},
		}
		let samples = if self.volume < 1.0 {
			self.scaled.clear();
			self
				.scaled
				.extend(interleaved.iter().map(|sample| sample * self.volume));
			&self.scaled
		} else {
			interleaved
		};
		write_frames(samples, usize::from(self.channels), |remaining, frames| {
			// SAFETY: The stream is live and start was accepted. `remaining`
			// holds `frames` complete frames of interleaved float PCM.
			unsafe {
				(self.api.AAudioStream_write)(
					self.stream,
					remaining.as_ptr().cast(),
					frames,
					TIMEOUT_NS,
				)
			}
		})
	}

	fn set_volume(&mut self, volume: f32) {
		self.volume = volume.clamp(0.0, 1.0);
	}

	fn pause(&mut self) {
		self.restart_after_flush = false;
		if matches!(self.playback, Playback::Running) {
			self.begin_pause(false);
			self.settle();
		}
	}

	fn resume(&mut self) {
		self.settle();
		self.restart_after_flush =
			matches!(self.playback, Playback::Pausing { .. } | Playback::Flushing);
		self.start_error = self
			.playback
			.start(|| {
				// SAFETY: The sink exclusively owns the live stream.
				unsafe { (self.api.AAudioStream_requestStart)(self.stream) }
			})
			.err();
	}

	fn flush(&mut self) {
		match &mut self.playback {
			Playback::Running => {
				self.restart_after_flush = true;
				self.begin_pause(true);
			},
			Playback::Pausing { flush } => *flush = true,
			Playback::Paused => {
				// SAFETY: The sink exclusively owns the paused stream.
				self
					.playback
					.begin_flush(unsafe { (self.api.AAudioStream_requestFlush)(self.stream) });
			},
			Playback::Flushing => {},
			Playback::Empty | Playback::Failed(_) => return,
		}
		self.settle();
		if self.restart_after_flush && matches!(self.playback, Playback::Empty) {
			self.resume();
		}
	}

	fn played_frames(&self) -> u64 {
		// What was flushed counts no more, though its flush is still pending.
		if matches!(self.playback, Playback::Pausing { flush: true } | Playback::Flushing) {
			return 0;
		}
		self.frames_read().saturating_sub(self.base_frames)
	}
}

fn write_frames(
	mut samples: &[f32],
	channels: usize,
	mut write: impl FnMut(&[f32], i32) -> i32,
) -> Result<(), AudioError> {
	let mut frames = i32::try_from(samples.len() / channels)
		.map_err(|_| AudioError::Failed("too many frames for AAudio write".into()))?;
	while frames > 0 {
		let written = write(samples, frames);
		check("write", written)?;
		if written == 0 {
			return Err(AudioError::Failed(format!("AAudio write timed out ({frames} frames left)")));
		}
		samples = &samples[written as usize * channels..];
		frames -= written;
	}
	Ok(())
}

fn check(action: &str, status: i32) -> Result<(), AudioError> {
	if status < 0 {
		return Err(AudioError::Failed(format!("AAudio {action} failed ({status})")));
	}
	Ok(())
}

impl Drop for AAudioSink {
	fn drop(&mut self) {
		// SAFETY: The sink owns the live stream, which is closed exactly once
		// after all writes and state changes have finished.
		unsafe {
			(self.api.AAudioStream_requestStop)(self.stream);
			(self.api.AAudioStream_close)(self.stream);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::{ERROR_TIMEOUT, FLUSHED, FLUSHING, PAUSED, PAUSING, Playback, write_frames};

	#[test]
	fn play_waits_for_delayed_pause_or_flush_before_restarting() {
		for flush in [false, true] {
			let mut playback = Playback::Pausing { flush };
			playback.settle(|pending| (ERROR_TIMEOUT, pending), || unreachable!());
			playback.start(|| panic!("started while pausing")).unwrap();

			playback.settle(
				|pending| match pending {
					PAUSING => (0, PAUSED),
					FLUSHING => (ERROR_TIMEOUT, FLUSHING),
					_ => unreachable!(),
				},
				|| 0,
			);
			if flush {
				playback.start(|| panic!("started while flushing")).unwrap();
				playback.settle(|_| (0, FLUSHED), || panic!("duplicate flush"));
			}
			playback.start(|| 0).unwrap();
			assert!(matches!(playback, Playback::Running));
		}
	}

	#[test]
	fn short_writes_continue_at_the_next_interleaved_frame() {
		let samples = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
		let mut accepted = Vec::new();
		write_frames(&samples, 2, |remaining, frames| {
			assert_eq!(remaining.len(), frames as usize * 2);
			accepted.extend_from_slice(&remaining[..2]);
			1
		})
		.unwrap();
		assert_eq!(accepted, samples);
	}

	#[test]
	fn stalled_or_failed_write_after_progress_is_an_error() {
		for status in [0, -895] {
			let mut results = [1, status].into_iter();
			assert!(write_frames(&[0.0; 4], 2, |_, _| results.next().unwrap()).is_err());
		}
	}
}
