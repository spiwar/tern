//! Frame timing: CPU phases of window frames
//! ([`Renderer::draw`](crate::Renderer::draw),
//! [`Renderer::present`](crate::Renderer::present)) and, when enabled, the
//! GPU time of each presented frame from the device's timestamps
//! ([`gpu::Stopwatch`]). The frame starts with a stamp-only pass of its own
//! ([`GpuTimer::start_pass`]), submitted before every other pass of the
//! frame, and the present pass ends the lap (Apple GPUs sample only at pass
//! boundaries).
//!
//! A frame whose passes went to the GPU ahead of its present
//! ([`Renderer::submit_drawn`](crate::Renderer::submit_drawn)) is timed in
//! two laps: its drawing, closed by a pass that only stamps at the end of
//! that submission ([`GpuTimer::split`]), then its present pass. One lap
//! from the start pass to the present would count the GPU idling while the
//! caller's thread did other work between the two submissions (often longer
//! than the frame's GPU work).

use stencil_color::PremulRgba;

use crate::{
	Gpu,
	canvas::Encoding,
	gpu::{self, Format, Lap, Load, PassDesc, Store, TextureDesc, Uses},
};

/// CPU time (ms) and counters of the last render
/// ([`Renderer::frame_timings`](crate::Renderer::frame_timings)).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameTimings {
	/// Waiting for the next drawable (swapchain back-pressure).
	pub acquire_ms:      f64,
	/// Planning the frame (wall time) outside the fragment canvases: the
	/// serial prepass (glyph rasterization, content hashes), then the root
	/// canvas with its instance data upload.
	pub plan_ms:         f64,
	/// Rendering the fragment canvases planned this frame (wall time): each
	/// planned, uploaded and encoded, possibly on planning threads (which
	/// finish a command buffer each).
	pub fragments_ms:    f64,
	/// Recording the root canvas's passes and the drawable pass (wall time).
	/// A frame shown ahead (Android, macOS) is submitted on the renderer's
	/// courier thread, which this leaves out.
	pub encode_ms:       f64,
	/// Submitting the frame's commands and presenting its drawable (includes
	/// the Core Animation commit during live resize). For a frame shown
	/// ahead, which the courier thread submits and presents: handing it
	/// over, and what this thread waited since the last present for the
	/// frame before to be shown (a GPU more than a frame behind).
	pub present_ms:      f64,
	/// Render passes encoded, including the final pass into the drawable.
	pub passes:          u32,
	/// Of [`Self::passes`], those of filters: the blurs of backdrops, layer
	/// filters, filter graphs and generated textures.
	pub filter_passes:   u32,
	/// Of [`Self::passes`], those that gather what backdrops read and shade
	/// glass. The rest draw content, composite layers or present.
	pub backdrop_passes: u32,
	/// Instanced draw calls encoded into the frame's passes (clears and the
	/// blit to the drawable excluded).
	pub draws:           u32,
	/// Offscreen targets created (texture allocations) while planning.
	pub created:         u32,
	/// Backdrop-filter results recomputed (the rest were reused).
	pub backdrops:       u32,
	/// This frame redrew the root canvas in full (resize, scale, caches reset,
	/// ...).
	pub full_redraw:     bool,
	/// Offscreen side renders (`render_to_texture` / `render_to_image`) since
	/// the previous frame.
	pub side_renders:    u32,
	/// Render targets those side renders created.
	pub side_created:    u32,
	/// Fragment canvases rendered this frame: planned again, or replaying
	/// their last plan ([`Self::replayed`]).
	pub canvases:        u32,
	/// Of [`Self::canvases`], those that replayed their last plan, patched
	/// for what they composite or their slots, instead of planning again.
	pub replayed:        u32,
	/// The window did not need a new drawable; the previous frame stays on
	/// screen ([`Renderer::present`](crate::Renderer::present)).
	pub unchanged:       bool,
}

/// Frames timed at once; a frame is skipped when every slot is busy.
const SLOTS: usize = 4;

/// GPU frame timer over a [`gpu::Stopwatch`], a slot per frame in flight
/// with two laps each: the frame's drawing ([`draw_lap`]), and its present
/// pass when that went in a later submission ([`present_lap`]).
#[derive(Debug)]
pub struct GpuTimer {
	watch:   gpu::Stopwatch,
	/// What the stamp-only pass closing a split frame's drawing renders
	/// into ([`Self::split`]): one texel, never read.
	mark:    gpu::Texture,
	/// Per slot: a submitted frame stamped it and its time is not read yet,
	/// with whether its present pass took a lap of its own.
	running: [Option<bool>; SLOTS],
	/// The slot this frame stamps, if one was free.
	cur:     Option<usize>,
	/// This frame's drawing went to the GPU ahead of its present, closed by
	/// a stamp of its own ([`Self::split`]).
	split:   bool,
	/// Completed GPU frame times (ms), oldest first, until taken.
	done:    Vec<f64>,
}

/// The lap of slot `slot` from the frame's start pass to its present pass,
/// or to the end of its drawing when that went to the GPU ahead.
const fn draw_lap(slot: usize) -> u32 {
	2 * slot as u32
}

/// The lap of slot `slot` timing a split frame's present pass.
const fn present_lap(slot: usize) -> u32 {
	2 * slot as u32 + 1
}

/// A frame's GPU time from its laps: the drawing's, plus the present's
/// when it took a lap of its own; running while either runs, lost when
/// either was.
fn frame_time(draw: Lap, present: Option<Lap>) -> Lap {
	match (draw, present) {
		(Lap::Running, _) | (_, Some(Lap::Running)) => Lap::Running,
		(Lap::Done(draw), None) => Lap::Done(draw),
		(Lap::Done(draw), Some(Lap::Done(present))) => Lap::Done(draw + present),
		_ => Lap::Lost,
	}
}

impl GpuTimer {
	/// A timer, or `None` when the device's passes write no timestamps.
	pub fn new(gpu: &Gpu) -> Option<Self> {
		let Some(watch) = gpu.device.stopwatch(2 * SLOTS as u32) else {
			tracing::debug!("the device has no pass timestamps: gpu frame timing unavailable");
			return None;
		};
		let mark = gpu.device.texture(&TextureDesc::new(
			"stencil gpu timer mark",
			Format::Rgba8,
			[1, 1],
			Uses::TARGET,
		));
		Some(Self { watch, mark, running: [None; SLOTS], cur: None, split: false, done: Vec::new() })
	}

	/// Picks this frame's slot (none when all are in flight: the frame goes
	/// untimed).
	pub fn select(&mut self) {
		self.cur = self.running.iter().position(Option::is_none);
		self.split = false;
	}

	/// Ends this frame's drawing lap at the end of `commands`, the last
	/// recorder of a submission that goes to the GPU ahead of the frame's
	/// present (whose pass then takes a lap of its own).
	pub fn split(&mut self, commands: &mut gpu::Commands) {
		let Some(slot) = self.cur.filter(|_| !self.split) else {
			return;
		};
		// A pass drawing nothing: every backend stamps it, Metal with a blit
		// pass after it.
		drop(commands.pass(&PassDesc {
			store: Store::Discard,
			stamp: Some(gpu::Stamp {
				watch: &self.watch,
				lap:   draw_lap(slot),
				begin: false,
				end:   true,
			}),
			..PassDesc::new("stencil gpu timer mark", &self.mark, Load::Clear(PremulRgba([0.0; 4])))
		}));
		self.split = true;
	}

	/// The pass starting this frame's lap, to submit before every other pass
	/// of the frame (`encoding` is the frame's): one texel, never read.
	pub fn start_pass(&self, device: &gpu::Device, encoding: Encoding) -> Option<gpu::Commands> {
		let slot = self.cur?;
		let mut commands = encoding.commands(device);
		drop(commands.pass(&PassDesc {
			store: Store::Discard,
			stamp: Some(gpu::Stamp {
				watch: &self.watch,
				lap:   draw_lap(slot),
				begin: true,
				end:   false,
			}),
			..PassDesc::new("stencil gpu timer start", &self.mark, Load::Clear(PremulRgba([0.0; 4])))
		}));
		Some(commands)
	}

	/// The stamp of the frame's present pass: the end of its lap, or both
	/// ends of a lap of its own when the frame's drawing was [split](Self::split).
	pub fn last_pass(&self) -> Option<gpu::Stamp<'_>> {
		self.cur.map(|slot| gpu::Stamp {
			watch: &self.watch,
			lap:   if self.split {
				present_lap(slot)
			} else {
				draw_lap(slot)
			},
			begin: self.split,
			end:   true,
		})
	}

	/// Ends this frame's lap after submission and collects finished ones.
	pub fn submitted(&mut self) {
		self.map();
		self.collect();
	}

	/// Ends this frame's lap, once its frame was submitted: its time is read
	/// ([`Self::collect`]) when the GPU has finished it.
	pub const fn map(&mut self) {
		if let Some(slot) = self.cur.take() {
			self.running[slot] = Some(self.split);
		}
	}

	/// Reads the times of the frames the GPU finished.
	pub fn collect(&mut self) {
		for (slot, running) in self.running.iter_mut().enumerate() {
			let Some(split) = *running else {
				continue;
			};
			let draw = self.watch.lap(draw_lap(slot));
			let present = split.then(|| self.watch.lap(present_lap(slot)));
			match frame_time(draw, present) {
				Lap::Running => {},
				Lap::Done(ms) => {
					self.done.push(ms);
					*running = None;
				},
				Lap::Lost => *running = None,
			}
		}
	}

	/// Takes the GPU times (ms) of frames that completed since the last call.
	pub fn take(&mut self) -> Vec<f64> {
		std::mem::take(&mut self.done)
	}
}

#[cfg(test)]
mod tests {
	use super::{GpuTimer, frame_time};
	use crate::{
		Gpu,
		canvas::Encoding,
		gpu::{Format, Lap, Load, PassDesc, TextureDesc, Uses},
	};

	#[test]
	fn a_split_frame_adds_its_drawing_and_present_laps() {
		assert_eq!(frame_time(Lap::Done(2.0), None), Lap::Done(2.0));
		assert_eq!(frame_time(Lap::Done(2.0), Some(Lap::Done(0.5))), Lap::Done(2.5));
		assert_eq!(frame_time(Lap::Done(2.0), Some(Lap::Running)), Lap::Running, "the present runs");
		assert_eq!(frame_time(Lap::Running, None), Lap::Running);
		assert_eq!(frame_time(Lap::Done(2.0), Some(Lap::Lost)), Lap::Lost);
		assert_eq!(frame_time(Lap::Lost, None), Lap::Lost);
	}

	/// A frame whose drawing goes to the GPU ahead of its present is timed
	/// without the wait between the two submissions, also where every pass
	/// draws nothing (Apple GPUs sample no such render pass).
	///
	/// Timed with the wait, the frame would last at least as long as the
	/// wait; without it, as long as its two passes, which a software GPU
	/// (lavapipe) runs on CPU threads and stretches past any fixed small
	/// bound under load.
	#[test]
	fn a_frame_presented_after_a_wait_leaves_the_wait_out() {
		let wait = std::time::Duration::from_millis(100);
		let gpu = Gpu::new().unwrap();
		let Some(mut timer) = GpuTimer::new(&gpu) else {
			return;
		};
		let target =
			gpu.device
				.texture(&TextureDesc::new("target", Format::Rgba8, [64, 64], Uses::TARGET));
		let load = Load::Load;
		timer.select();
		let lead = timer.start_pass(&gpu.device, Encoding::Here).unwrap();
		let mut commands = gpu.device.commands();
		drop(commands.pass(&PassDesc::new("drawing", &target, load)));
		timer.split(&mut commands);
		gpu.device.submit([lead, commands], None);
		std::thread::sleep(wait);
		let mut commands = gpu.device.commands();
		drop(
			commands.pass(&PassDesc {
				stamp: timer.last_pass(),
				..PassDesc::new("present", &target, load)
			}),
		);
		gpu.device.submit([commands], None);
		timer.submitted();
		gpu.device.wait();
		timer.collect();
		let times = timer.take();
		assert_eq!(times.len(), 1, "the frame is timed: {times:?}");
		let wait_ms = wait.as_secs_f64() * 1000.0;
		assert!(times[0] < wait_ms, "without the {wait_ms} ms wait: {times:?}");
	}
}
