//! Frame timing shared by the drivers.
//!
//! Every drawn frame records its CPU
//! phases (and GPU time from timestamp queries when on) and how many elements
//! it restyled and boxes it laid out and wrote (`restyled`, `laidOut`,
//! `emitted`: flat while an edit stays local) in how many style and layout
//! passes (`flushes`: one unless something read sizes between writes).
//! `STENCIL_PERF=1`
//! (or `=N` frames) prints p50/p95/max every 120 (N) frames to stderr; the
//! control protocol's `perf` returns the same summary since the last reset
//! as JSON.
//!
//! The window compares callback gaps and CPU/GPU work to the refresh of the
//! screen that frame drew on (`refreshHz`). On Apple hosts `displays` reports
//! what each window's layer actually showed: shown intervals (one, two,
//! three or more refreshes), their new-frame share, glass latency in vsync
//! boundaries and display-dropped drawables.
//! The headless session records the frames the window would draw (after
//! input, a command, a due timer or an animating frame), rendered offscreen
//! exactly like a window frame, on its virtual 120 Hz clock; frames it skips
//! are counted as idle.
//!
//! Launches are timed too ([`launch_mark`]): `main` (the runtime's, or the
//! app's own when it marks it first, as an app may) → app boot (an app may
//! add its own marks inside it, e.g. `instance`, `settings`, `daemon`
//! handshake and `ui`) and, on the device thread meanwhile, `gpu` (the device
//! open) → `gpu_warm` (its built-in pipelines built: the window takes the
//! device only then) → `gpu_joined` (the window took the device: later than
//! `gpu_warm` only when boot won the race), with the platform's milestones in
//! between (macOS: `appkit` → `menus` → `platform` → `launching` → `window`;
//! Windows: `window`, [`stencil_platform::set_launch_marker`]) → the renderer
//! built (`renderer`: its pipelines compiled) → window attached → attach hooks
//! done → first frame submitted (`frame`) → `interactive`: the main thread
//! back in its run loop taking input after presenting that frame
//! ([`Perf::turn`]). The log file gets them once then, as `startup` (ms
//! since `main`, `main`'s wall-clock time and on Windows `before_main`, the
//! time the process ran before it); with `STENCIL_PERF` set the window also
//! prints them as `startup {…}`; the control protocol's `perf` carries them
//! as `launch`.
//! `--exit-after-first-frame` ([`exit_when_interactive`]) prints them to stdout
//! and exits at `interactive`, for launch benchmarks.
//!
//! While a profile records ([`stencil_trace::profile`]), windows time their
//! GPU work and every recorded frame adds its CPU time, GPU times and the
//! interval since the frame before to the profile's counter tracks
//! (`frame cpu_ms`, `frame gpu_ms`, `frame interval_ms`; Apple also records
//! `frame shown_interval_ms` and `frame glass_latency`) and to the frames
//! [`profiled_frames`] summarizes.
//!
//! `perf mark` starts a count of the frames after it (a command's work) and
//! `perf since` reports them: the summary of those frames plus `settled`,
//! the frames up to the first one that asked for no other (the command's
//! result on screen, its animations done) and their work.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;
use stencil_ui::{FlushTimes, PaintCounts, gfx::FrameTimings};
use web_time::Instant;

/// Launch marks: `main`'s instant and wall-clock time (ms since the Unix
/// epoch), how long the process ran before it, then each named mark (ms
/// since `main`) in order.
static LAUNCH: parking_lot::Mutex<Option<Launch>> = parking_lot::Mutex::new(None);

/// `main`'s instant, its wall-clock time (ms since the Unix epoch), the ms
/// the process ran before `main` where the system says (Windows) and the
/// named marks.
type Launch = (Instant, f64, Option<f64>, Vec<(&'static str, f64)>);

/// Records launch mark `name` (the first one, `main`, starts the clock);
/// later marks of the same name are ignored, so a second window's first
/// frame does not move the launch's.
pub fn launch_mark(name: &'static str) {
	let mut launch = LAUNCH.lock();
	let (origin, _, _, marks) = launch.get_or_insert_with(|| {
		let epoch = web_time::SystemTime::now()
			.duration_since(web_time::UNIX_EPOCH)
			.map_or_default(|d| d.as_secs_f64() * 1000.0);
		#[cfg(windows)]
		let before = stencil_os::process::age().map(|age| age.as_secs_f64() * 1000.0);
		#[cfg(not(windows))]
		let before = None;
		(Instant::now(), epoch, before, Vec::new())
	});
	if marks.iter().all(|(n, _)| *n != name) {
		let at = origin.elapsed().as_secs_f64() * 1000.0;
		marks.push((name, at));
		tracing::debug!(mark = name, at_ms = at, "launch mark");
	}
}

/// Whether the launch reached `interactive`: the first window's first frame
/// presented and its main thread took input again.
pub fn interactive() -> bool {
	LAUNCH
		.lock()
		.as_ref()
		.is_some_and(|(_, _, _, marks)| marks.iter().any(|(n, _)| *n == "interactive"))
}
/// Whether the launch marks were logged (the first window's
/// [`Perf::turn`]; later windows' first frames leave them as they are).
static LOGGED: AtomicBool = AtomicBool::new(false);

/// Whether the process exits once the window is interactive.
static EXIT_WHEN_INTERACTIVE: AtomicBool = AtomicBool::new(false);

/// Makes the window print the launch marks (as [`launch`] JSON, one line
/// to stdout) and exit 0 once it is interactive (`--exit-after-first-frame`).
pub fn exit_when_interactive() {
	EXIT_WHEN_INTERACTIVE.store(true, Ordering::Relaxed);
}

/// The launch marks as JSON: `{"main_epoch_ms": …, "main": 0, "boot": …}`;
/// `null` before the first mark.
///
/// On Windows it adds `before_main`: ms from the process's creation to
/// `main` (the loader, antivirus scans of the executable).
pub fn launch() -> serde_json::Value {
	let launch = LAUNCH.lock();
	let Some((_, epoch, before, marks)) = launch.as_ref() else {
		return serde_json::Value::Null;
	};
	let round = |ms: f64| (ms * 100.0).round() / 100.0;
	let mut out = serde_json::Map::new();
	out.insert(String::from("main_epoch_ms"), json!(epoch));
	if let Some(before) = before {
		out.insert(String::from("before_main"), json!(round(*before)));
	}
	for (name, ms) in marks {
		out.insert((*name).to_owned(), json!(round(*ms)));
	}
	serde_json::Value::Object(out)
}

/// Frames per printed report when `STENCIL_PERF` is `1`.
const REPORT_EVERY: usize = 120;
/// One refresh of the headless clock; also the budget on hosts without display
/// timing.
const FALLBACK_REFRESH_MS: f64 = 1000.0 / 120.0;
/// Most expensive frames listed per summary.
const WORST: usize = 5;
/// Frames kept for `perf` between resets (five minutes at 120 Hz); later
/// frames are counted but not kept.
const KEEP: usize = 36_000;

/// CPU time of one frame's phases, in ms, and the style and layout work
/// behind them.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sample {
	/// Input handling since the previous frame (event dispatch, handlers,
	/// forced style/layout).
	pub input:    f64,
	/// App tick (camera flights, agents' clock and frame loop).
	pub tick:     f64,
	/// Document update: animations, callbacks, style and layout.
	pub update:   f64,
	/// Restyle time inside the frame (tick + update).
	pub style:    f64,
	/// Layout time inside the frame (tick + update).
	pub layout:   f64,
	/// Elements restyled inside the frame ([`FlushTimes::restyled`]).
	pub restyled: u32,
	/// Boxes laid out inside the frame ([`FlushTimes::laid_out`]).
	pub laid_out: u32,
	/// Boxes whose layout was written inside the frame
	/// ([`FlushTimes::emitted`]).
	pub emitted:  u32,
	/// Style and layout passes inside the frame ([`FlushTimes::flushes`]):
	/// one when nothing read sizes between its writes.
	pub flushes:  u32,
	/// Fragment roots re-recorded inside the frame ([`PaintCounts::recorded`]).
	pub recorded: u32,
	/// Fragment roots whose previous recording the frame reused
	/// ([`PaintCounts::reused`]).
	pub reused:   u32,
	/// Display-list build (paint).
	pub paint:    f64,
	/// Renderer phases (plan, fragments, encode, acquire, present) and pass
	/// counts.
	pub gfx:      FrameTimings,
	/// The frame committed native web view geometry (its present waited
	/// for the Core Animation transaction where the host has one).
	pub web:      bool,
	/// Thread CPU time of the frame's main-thread work (input since the
	/// previous frame included): the phases above are wall time, which other
	/// processes competing for cores inflate; this is not.
	pub thread:   f64,
	/// What the frame asked the next one for.
	pub why:      Why,
}

/// Why a frame asked for the next one.
///
/// The collector adds what reached the driver since the previous frame
/// ([`Perf::event`], [`Perf::woke`]). The summary counts frames by each, so an
/// idle document that keeps drawing shows what keeps it going.
#[derive(Clone, Copy, Debug, Default)]
pub struct Why {
	/// Input events since the previous frame.
	pub events: u32,
	/// Wakes (program output, daemon messages, background results) since
	/// the previous frame.
	pub wakes:  u32,
	/// The app's tick asked for the next frame.
	pub tick:   bool,
	/// Running animations or transitions did.
	pub anim:   bool,
	/// The paint did (a painter asking for frames, a scrollbar fading).
	pub paint:  bool,
	/// The rest of the update did (a scroll moving, a screen effect, hover).
	pub other:  bool,
}

impl Why {
	/// Why `doc`'s update returned `more` (after it ran), and whether the
	/// tick asked (`tick`).
	pub fn of(doc: &stencil_ui::Document, tick: bool, more: bool) -> Self {
		let anim = doc.animating();
		let paint = doc.paint().animating;
		Self { tick, anim, paint, other: more && !anim && !paint, ..Self::default() }
	}
}

/// CPU time the calling thread has run, in ms (`CLOCK_THREAD_CPUTIME_ID`).
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub fn thread_cpu_ms() -> f64 {
	/// `CLOCK_THREAD_CPUTIME_ID` in `<time.h>`.
	const CLOCK_THREAD_CPUTIME_ID: u32 = 16;
	unsafe extern "C" {
		/// libSystem's `clock_gettime_nsec_np`: nanoseconds on `clock`.
		safe fn clock_gettime_nsec_np(clock: u32) -> u64;
	}
	#[expect(
		clippy::cast_precision_loss,
		reason = "ns of thread CPU time fit an f64 exactly for centuries"
	)]
	let ns = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) as f64;
	ns / 1e6
}

/// CPU time the calling thread has run, in ms (`CLOCK_THREAD_CPUTIME_ID`).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn thread_cpu_ms() -> f64 {
	use std::ffi::{c_int, c_long};
	/// `CLOCK_THREAD_CPUTIME_ID` in `<time.h>`.
	const CLOCK_THREAD_CPUTIME_ID: c_int = 3;
	/// `struct timespec`.
	#[repr(C)]
	struct Timespec {
		/// Seconds.
		sec:  c_long,
		/// Nanoseconds.
		nsec: c_long,
	}
	unsafe extern "C" {
		/// libc's `clock_gettime`.
		fn clock_gettime(clock: c_int, time: *mut Timespec) -> c_int;
	}
	let mut time = Timespec { sec: 0, nsec: 0 };
	// SAFETY: `time` is writable; the thread CPU clock always exists.
	unsafe { clock_gettime(CLOCK_THREAD_CPUTIME_ID, &raw mut time) };
	time.sec as f64 * 1e3 + time.nsec as f64 / 1e6
}

/// Wall time in ms: the web exposes no thread CPU clock (the page's main
/// thread is the one doing the work), and Windows' (`GetThreadTimes`)
/// advances only at scheduler ticks, far coarser than a frame.
#[cfg(any(wasm, windows))]
pub fn thread_cpu_ms() -> f64 {
	thread_local! {
		/// The clock's origin.
		static ORIGIN: Instant = Instant::now();
	}
	ORIGIN.with(|origin| origin.elapsed().as_secs_f64() * 1000.0)
}

impl Sample {
	/// Takes the style and layout time and work of a document's flushes
	/// (`Document::take_flush_times`, taken for the frame).
	pub fn flushed(&mut self, f: FlushTimes) {
		let count = |n: u64| u32::try_from(n).unwrap_or(u32::MAX);
		self.style = f.style_ms;
		self.layout = f.layout_ms;
		self.restyled = count(f.restyled);
		self.laid_out = count(f.laid_out);
		self.emitted = count(f.emitted);
		self.flushes = count(f.flushes);
	}

	/// Takes the fragment recording counts of a document's paints
	/// (`Document::take_paint_counts`, taken for the frame).
	pub const fn painted(&mut self, p: PaintCounts) {
		self.recorded = p.recorded;
		self.reused = p.reused;
	}

	/// The app's main-thread work: input, tick, update and paint (the
	/// renderer's phases excluded).
	fn app(&self) -> f64 {
		self.input + self.tick + self.update + self.paint
	}

	/// Main-thread CPU work, excluding the drawable wait.
	fn cpu(&self) -> f64 {
		self.input
			+ self.tick
			+ self.update
			+ self.paint
			+ self.gfx.plan_ms
			+ self.gfx.fragments_ms
			+ self.gfx.encode_ms
			+ self.gfx.present_ms
	}
}

/// A frame's sample plus the gap since the previous frame when that frame
/// asked for this one (continuous animation), in ms.
#[derive(Clone, Copy, Debug)]
struct Frame {
	/// Phase times.
	sample:     Sample,
	/// Time since the previous frame of the same run (window only).
	gap:        Option<f64>,
	/// Budget at the time this frame drew, including across screen changes.
	refresh_ms: f64,
}

/// Frames since a `perf mark`.
#[derive(Debug)]
struct Mark {
	/// When it was set.
	at:      Instant,
	/// The frames since.
	window:  Window,
	/// Drawn frames up to and including the first one that asked for no
	/// other, and the ms from the mark to it (wall time in a window, whole
	/// refreshes of the virtual clock headless).
	settled: Option<(usize, f64)>,
	/// The elements each frame up to the settled one restyled, laid out and
	/// wrote, while [`Perf::traces_nodes`].
	nodes:   Vec<serde_json::Value>,
}

/// Collected frames for one report.
#[derive(Debug, Default)]
struct Window {
	/// Drawn frames.
	frames:          Vec<Frame>,
	/// GPU frame times (ms).
	gpu:             Vec<f64>,
	/// GPU samples that exceeded the current display's budget.
	gpu_over_budget: usize,
	/// Per-layer presentation measurements. A profile can cover several windows.
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	displays:        Vec<DisplayRun>,
	/// Frames the driver did not draw (nothing changed).
	idle:            u64,
	/// Refreshes that wanted a frame but waited for the display to take the
	/// ones already presented, or for the GPU ([`Perf::deferred`]).
	deferred:        u64,
	/// When collection started.
	since:           Option<Instant>,
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[derive(Debug)]
struct DisplayRun {
	capture: stencil_ui::gfx::presentation::DisplayCapture,
	hz:      f64,
}

impl Window {
	/// Adds one frame (up to [`KEEP`]).
	fn push(&mut self, frame: Frame, gpu: &[f64]) {
		self.since.get_or_insert_with(Instant::now);
		if self.frames.len() < KEEP {
			self.frames.push(frame);
			self.gpu.extend_from_slice(gpu);
			self.gpu_over_budget += gpu.iter().filter(|&&ms| ms > frame.refresh_ms).count();
		}
	}

	/// Start measuring this layer if it hasn't been seen in this reporting
	/// window.
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	fn observe(
		&mut self,
		monitor: &stencil_ui::gfx::presentation::DisplayMonitor,
		hz: f64,
		profile: bool,
	) {
		if let Some(run) = self
			.displays
			.iter_mut()
			.find(|r| r.capture.layer() == monitor.id())
		{
			run.hz = hz;
		} else {
			self
				.displays
				.push(DisplayRun { capture: monitor.capture(profile), hz });
		}
	}

	/// p50/p95/max of `values` in ms.
	fn stats(mut values: Vec<f64>) -> serde_json::Value {
		if values.is_empty() {
			return serde_json::Value::Null;
		}
		values.sort_by(f64::total_cmp);
		let at = |q: f64| {
			#[expect(
				clippy::cast_possible_truncation,
				clippy::cast_sign_loss,
				clippy::cast_precision_loss,
				reason = "a quantile index into a short list"
			)]
			let i = ((values.len() - 1) as f64 * q).round() as usize;
			(values[i] * 1000.0).round() / 1000.0
		};
		json!({ "p50": at(0.5), "p95": at(0.95), "max": at(1.0) })
	}

	/// The summary as JSON.
	fn summary(&self) -> serde_json::Value {
		let of =
			|f: fn(&Sample) -> f64| Self::stats(self.frames.iter().map(|x| f(&x.sample)).collect());
		let gaps: Vec<f64> = self.frames.iter().filter_map(|f| f.gap).collect();
		let secs = self.since.map_or_default(|s| s.elapsed().as_secs_f64());
		#[expect(clippy::cast_precision_loss, reason = "frame counts are small")]
		let (drawn, idle) = (self.frames.len() as f64, self.idle as f64);
		let mut worst: Vec<&Frame> = self.frames.iter().collect();
		worst.sort_by(|a, b| b.sample.cpu().total_cmp(&a.sample.cpu()));
		let round = |v: f64| (v * 100.0).round() / 100.0;
		let worst: Vec<serde_json::Value> = worst
			.iter()
			.take(WORST)
			.map(|f| {
				let s = &f.sample;
				json!({
					"cpu": round(s.cpu()), "thread": round(s.thread), "input": round(s.input), "tick": round(s.tick),
					"update": round(s.update), "style": round(s.style), "layout": round(s.layout),
					"paint": round(s.paint), "plan": round(s.gfx.plan_ms), "fragments": round(s.gfx.fragments_ms),
					"encode": round(s.gfx.encode_ms),
				})
			})
			.collect();
		#[cfg(any(target_os = "macos", target_os = "ios"))]
		let displays: Vec<_> = self
			.displays
			.iter()
			.map(|run| {
				let stats = run.capture.stats();
				let intervals: u64 = stats.shown_intervals.iter().sum();
				let latency: serde_json::Map<_, _> = stats
					.glass_latency
					.iter()
					.map(|(refreshes, frames)| (refreshes.to_string(), json!(frames)))
					.collect();
				json!({
					"layer": run.capture.layer(),
					"refreshHz": run.hz,
					"framesShown": stats.frames_shown,
					"displayDropped": stats.display_dropped,
					"refreshes": stats.refreshes,
					"shownIntervals": stats.shown_intervals,
					"glassLatency": latency,
					"latencyChanges": stats.latency_changes,
					"estimated": stats.estimated,
					"newFrameShare":
						(stats.refreshes != 0).then_some(intervals as f64 / stats.refreshes as f64),
				})
			})
			.collect();
		#[cfg(not(any(target_os = "macos", target_os = "ios")))]
		let displays = serde_json::Value::Null;
		json!({
			"frames": self.frames.len(),
			"refreshHz": self.frames.last().map(|f| round(1000.0 / f.refresh_ms)),
			"displays": displays,
			"idleFrames": self.idle,
			// Refreshes that waited on the display instead of blocking on a
			// drawable, or on a GPU still running older frames: steadily
			// above zero, the display or the GPU takes fewer frames than the
			// display link asks for.
			"deferred": self.deferred,
			// Share of refreshes that drew a frame (the rest cost nothing).
			"drawnShare": if drawn + idle > 0.0 { (drawn / (drawn + idle) * 1000.0).round() / 1000.0 } else { 0.0 },
			"seconds": (secs * 1000.0).round() / 1000.0,
			"cpu": of(Sample::cpu),
			"thread": of(|s| s.thread),
			// The app's share (input, tick, update, paint), without the renderer.
			"app": of(Sample::app),
			"input": of(|s| s.input),
			"tick": of(|s| s.tick),
			"update": of(|s| s.update),
			"style": of(|s| s.style),
			"layout": of(|s| s.layout),
			// Work counts: they stay flat while an edit's work is local.
			"restyled": of(|s| f64::from(s.restyled)),
			"laidOut": of(|s| f64::from(s.laid_out)),
			"emitted": of(|s| f64::from(s.emitted)),
			"flushes": of(|s| f64::from(s.flushes)),
			// Fragment roots re-recorded and reused per frame.
			"fragmentsRecorded": of(|s| f64::from(s.recorded)),
			"fragmentsReused": of(|s| f64::from(s.reused)),
			"paint": of(|s| s.paint),
			"plan": of(|s| s.gfx.plan_ms),
			// Fragment canvases planned, uploaded, encoded and finished
			// (outside `plan`).
			"fragments": of(|s| s.gfx.fragments_ms),
			"encode": of(|s| s.gfx.encode_ms),
			"present": of(|s| s.gfx.present_ms),
			"acquire": of(|s| s.gfx.acquire_ms),
			// Frames that moved native web views, and their present (which
			// includes the transactional wait) against the other frames'.
			"webGeometry": {
				"frames": self.frames.iter().filter(|f| f.sample.web).count(),
				"present": Self::stats(self.frames.iter().filter(|f| f.sample.web).map(|f| f.sample.gfx.present_ms).collect()),
				"presentOther": Self::stats(self.frames.iter().filter(|f| !f.sample.web).map(|f| f.sample.gfx.present_ms).collect()),
			},
			"passes": of(|s| f64::from(s.gfx.passes)),
			// Of `passes`: blurs and other filters, and what gathers backdrops
			// and shades glass. The rest draw, composite or present.
			"filterPasses": of(|s| f64::from(s.gfx.filter_passes)),
			"backdropPasses": of(|s| f64::from(s.gfx.backdrop_passes)),
			// Draw calls and backdrop results recomputed per frame.
			"draws": of(|s| f64::from(s.gfx.draws)),
			"backdrops": of(|s| f64::from(s.gfx.backdrops)),
			"targetsCreated": self.frames.iter().map(|f| f.sample.gfx.created).sum::<u32>(),
			// Frames that redrew the root canvas in full, frames whose present was
			// skipped because the screen already showed them, side renders (and the
			// targets they created) since the previous frame, and fragment
			// canvases replanned per frame.
			"fullRedraws": self.frames.iter().filter(|f| f.sample.gfx.full_redraw).count(),
			"unchangedPresents": self.frames.iter().filter(|f| f.sample.gfx.unchanged).count(),
			"sideRenders": self.frames.iter().map(|f| u64::from(f.sample.gfx.side_renders)).sum::<u64>(),
			"sideTargetsCreated": self.frames.iter().map(|f| u64::from(f.sample.gfx.side_created)).sum::<u64>(),
			"canvases": of(|s| f64::from(s.gfx.canvases)),
			"gpu": Self::stats(self.gpu.clone()),
			"gap": Self::stats(gaps),
			// Callback gaps, distinct from the scanout intervals in `displays`.
			"dropped": self.frames.iter().filter(|f| f.gap.is_some_and(|g| g > f.refresh_ms * 1.5)).count(),
			"cpuOverBudget": self.frames.iter().filter(|f| f.sample.cpu() > f.refresh_ms).count(),
			"gpuOverBudget": self.gpu_over_budget,
			"appOverBudget": self.frames.iter().filter(|f| f.sample.app() > f.refresh_ms).count(),
			"threadOverBudget": self.frames.iter().filter(|f| f.sample.thread > f.refresh_ms).count(),
			// Frames by what drove them: input or a wake since the previous
			// frame, and what asked for the next one.
			"why": {
				"events": self.frames.iter().filter(|f| f.sample.why.events > 0).count(),
				"wakes": self.frames.iter().filter(|f| f.sample.why.wakes > 0).count(),
				"tick": self.frames.iter().filter(|f| f.sample.why.tick).count(),
				"anim": self.frames.iter().filter(|f| f.sample.why.anim).count(),
				"paint": self.frames.iter().filter(|f| f.sample.why.paint).count(),
				"other": self.frames.iter().filter(|f| f.sample.why.other).count(),
			},
			// The most expensive frames by CPU, per phase.
			"worst": worst,
		})
	}
}

/// The frames every window drew while the recording profile (its number)
/// recorded.
#[cfg(native)]
static PROFILED: parking_lot::Mutex<Option<(u64, Window)>> = parking_lot::Mutex::new(None);

/// Adds `frame` and its `gpu` times to profile `profile`'s counter tracks
/// and frames ([`PROFILED`]).
#[cfg(native)]
fn profiled(profile: u64, frame: Frame, gpu: &[f64]) {
	use stencil_trace::profile::counter;

	counter("frame", "cpu_ms", frame.sample.cpu());
	if let Some(gap) = frame.gap {
		counter("frame", "interval_ms", gap);
	}
	for &ms in gpu {
		counter("frame", "gpu_ms", ms);
	}
	let mut profiled = PROFILED.lock();
	match &mut *profiled {
		Some((number, window)) if *number == profile => window.push(frame, gpu),
		slot => {
			let mut window = Window::default();
			window.push(frame, gpu);
			*slot = Some((profile, window));
		},
	}
}

/// The summary of the frames every window drew while the recording profile
/// recorded: what a report of the profile says of them.
///
/// The `perf` summary's shape: phase p50/p95/max, GPU times, gaps, dropped
/// frames, the worst frames. `None` while no profile records or no frame was
/// drawn in it.
#[cfg(native)]
pub fn profiled_frames() -> Option<serde_json::Value> {
	let profile = stencil_trace::profile::number()?;
	PROFILED
		.lock()
		.as_ref()
		.filter(|(number, _)| *number == profile)
		.map(|(_, window)| window.summary())
}

/// Frame-time collector.
#[derive(Debug, Default)]
pub struct Perf {
	/// Latest known display period; absent on headless and unsupported hosts.
	refresh_ms:      Option<f64>,
	/// Source of hardware presentation feedback for this window.
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	monitor:         Option<stencil_ui::gfx::presentation::DisplayMonitor>,
	/// Profile observed by this window on its last refresh.
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	display_profile: Option<u64>,
	/// Frames per stderr report (0: no printing).
	every:           usize,
	/// Since the last printed report.
	print:           Window,
	/// Since the last `perf reset`.
	all:             Window,
	/// Previous frame's clock (s) and whether it asked for another frame.
	last:            Option<(f64, bool)>,
	/// Frames drawn since launch.
	count:           u64,
	/// Whether the launch reached `interactive`.
	interactive:     bool,
	/// The frames since the last `perf mark`.
	mark:            Option<Mark>,
	/// Input events and wakes since the last recorded frame.
	pending:         (u32, u32),
	/// `STENCIL_PERF_NODES` is set: frames name the elements they worked on.
	trace:           bool,
	/// The elements the next recorded frame worked on ([`Perf::nodes`]).
	nodes:           Option<serde_json::Value>,
}

impl Perf {
	/// Reads `STENCIL_PERF` (`1`: report every 120 frames; `N`: every N).
	pub fn from_env() -> Self {
		let every = std::env::var("STENCIL_PERF")
			.ok()
			.map_or_default(|v| match v.trim() {
				"" | "0" => 0,
				"1" => REPORT_EVERY,
				n => n.parse().unwrap_or(REPORT_EVERY),
			});
		let trace = std::env::var_os("STENCIL_PERF_NODES").is_some_and(|v| v != "0");
		Self { every, trace, ..Self::default() }
	}

	/// Observes what the display did with this window's frames, at its
	/// refresh rate `hz`, while a live control/perf collector or a profile
	/// records: `monitor` gives the window's presentation measurements (the
	/// macOS surface's, the iOS layer's), asked for once. One monitor lock
	/// when collection starts, stops or changes display; none on a normal
	/// refresh.
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	pub(crate) fn observe_display(
		&mut self,
		hz: f64,
		monitor: impl FnOnce() -> Option<stencil_ui::gfx::presentation::DisplayMonitor>,
		control: bool,
	) {
		let ms = 1000.0 / hz;
		let changed = self.refresh_ms.replace(ms) != Some(ms);
		let profile = stencil_trace::profile::number();
		let collect = control || self.printing();
		// If the window moves between displays while no collector is active,
		// don't leave an existing monitor with the previous screen's budget.
		if !collect && profile.is_none() && self.display_profile.is_none() {
			if changed && let Some(monitor) = &self.monitor {
				monitor.set_refresh_hz(hz);
			}
			return;
		}
		if self.monitor.is_none() {
			self.monitor = monitor();
			if let Some(monitor) = &self.monitor {
				monitor.set_refresh_hz(hz);
			}
		} else if changed && let Some(monitor) = &self.monitor {
			monitor.set_refresh_hz(hz);
		}
		let Some(monitor) = &self.monitor else { return };
		if collect && (changed || self.all.displays.is_empty()) {
			self.all.observe(monitor, hz, false);
		}
		if self.every > 0 && (changed || self.print.displays.is_empty()) {
			self.print.observe(monitor, hz, false);
		}
		if let Some(mark) = &mut self.mark
			&& (changed || mark.window.displays.is_empty())
		{
			mark.window.observe(monitor, hz, false);
		}
		if profile != self.display_profile || (changed && profile.is_some()) {
			self.display_profile = profile;
			let mut slot = PROFILED.lock();
			if let Some(n) = profile {
				if slot.as_ref().is_none_or(|(id, _)| *id != n) {
					*slot = Some((n, Window::default()));
				}
				if let Some((_, window)) = slot.as_mut() {
					window.observe(monitor, hz, true);
				}
			} else {
				*slot = None;
			}
		}
	}

	/// Sets the display's refresh period in ms on hosts without Apple's
	/// hardware presentation monitor (Linux, Windows, Android). Ignores
	/// non-positive or implausible periods.
	#[cfg(not(any(target_os = "macos", target_os = "ios")))]
	pub(crate) fn set_refresh_ms(&mut self, ms: f64) {
		if ms.is_finite() && (1.0..=100.0).contains(&ms) {
			self.refresh_ms = Some(ms);
		}
	}

	/// Whether frames name the elements they restyled, laid out and wrote
	/// (`STENCIL_PERF_NODES=1`): the driver then keeps
	/// `Document::set_work_trace` on and hands their paths over with
	/// [`Perf::nodes`].
	pub const fn traces_nodes(&self) -> bool {
		self.trace
	}

	/// The elements the frame about to be recorded worked on, by path
	/// (`{"restyled": […], "laidOut": […], "emitted": […]}`); `perf since`
	/// lists them per frame up to the settled one.
	pub fn nodes(&mut self, nodes: serde_json::Value) {
		self.nodes = Some(nodes);
	}

	/// Whether reports are printed (and GPU timing is on).
	pub const fn printing(&self) -> bool {
		self.every > 0
	}

	/// Frames drawn since launch.
	#[cfg(native)]
	pub const fn frames(&self) -> u64 {
		self.count
	}

	/// Records a drawn frame. `clock` is the window's display-link time (s)
	/// for frame gaps (`None` headless); `more` is whether it asked for the
	/// next frame. `gpu` are GPU times that completed meanwhile.
	pub fn record(&mut self, mut sample: Sample, gpu: &[f64], clock: Option<f64>, more: bool) {
		(sample.why.events, sample.why.wakes) = std::mem::take(&mut self.pending);
		let nodes = self.nodes.take();
		self.count += 1;
		if self.count == 1 {
			launch_mark("frame");
		}
		let gap = match (self.last, clock) {
			(Some((prev, true)), Some(now)) => Some((now - prev) * 1000.0),
			_ => None,
		};
		self.last = clock.map(|now| (now, more));
		let frame = Frame { sample, gap, refresh_ms: self.refresh_ms.unwrap_or(FALLBACK_REFRESH_MS) };
		#[cfg(native)]
		if let Some(profile) = stencil_trace::profile::number() {
			profiled(profile, frame, gpu);
		}
		self.all.push(frame, gpu);
		if let Some(mark) = &mut self.mark {
			mark.window.push(frame, gpu);
			if mark.settled.is_none()
				&& let Some(nodes) = nodes
			{
				mark.nodes.push(nodes);
			}
			if !more && mark.settled.is_none() {
				let drawn = mark.window.frames.len();
				#[expect(clippy::cast_precision_loss, reason = "frame counts are small")]
				let ms = if clock.is_some() {
					mark.at.elapsed().as_secs_f64() * 1000.0
				} else {
					(drawn as f64 + mark.window.idle as f64) * FALLBACK_REFRESH_MS
				};
				mark.settled = Some((drawn, ms));
			}
		}
		if self.every == 0 {
			return;
		}
		self.print.push(frame, gpu);
		if self.print.frames.len() >= self.every {
			stencil_trace::errln!("perf {}", self.print.summary());
			self.print = Window::default();
		}
	}

	/// Input events and wakes counted for the next frame's [`Why`] so far.
	pub const fn pending(&self) -> (u32, u32) {
		self.pending
	}

	/// Counts an input event for the next frame's [`Why`].
	pub const fn event(&mut self) {
		self.pending.0 = self.pending.0.saturating_add(1);
	}

	/// Counts a wake for the next frame's [`Why`].
	pub const fn woke(&mut self) {
		self.pending.1 = self.pending.1.saturating_add(1);
	}

	/// Counts a refresh the driver did not draw (nothing to draw, the last
	/// frame still showing the document); `more` is whether it asked for the
	/// next frame: one that did not settles a pending [`Perf::mark`] as a
	/// drawn frame would.
	pub fn idle(&mut self, more: bool, clock: Option<f64>) {
		self.all.idle += 1;
		self.print.idle += 1;
		if let Some(mark) = &mut self.mark {
			mark.window.idle += 1;
			if !more && mark.settled.is_none() {
				let drawn = mark.window.frames.len();
				#[expect(clippy::cast_precision_loss, reason = "frame counts are small")]
				let ms = if clock.is_some() {
					mark.at.elapsed().as_secs_f64() * 1000.0
				} else {
					(drawn as f64 + mark.window.idle as f64) * FALLBACK_REFRESH_MS
				};
				mark.settled = Some((drawn, ms));
			}
		}
	}

	/// Counts a refresh that skipped its frame because the display still
	/// held every drawable, none came in time or the GPU was behind.
	pub fn deferred(&mut self) {
		self.all.deferred += 1;
		self.print.deferred += 1;
		if let Some(mark) = &mut self.mark {
			mark.window.deferred += 1;
		}
		#[cfg(native)]
		if let Some(profile) = stencil_trace::profile::number()
			&& let Some((number, window)) = &mut *PROFILED.lock()
			&& *number == profile
		{
			window.deferred += 1;
		}
	}

	/// The window's main thread took a callback (a frame, an event, a wake):
	/// the first one after the first frame marks the launch `interactive`
	/// (that frame presented, the run loop back to taking input), logs the
	/// marks (`startup`) and writes the log out, prints `startup {…}` with
	/// `STENCIL_PERF` set and, after [`exit_when_interactive`], prints the
	/// marks to stdout and exits.
	/// Returns whether this call made the launch interactive.
	pub fn turn(&mut self) -> bool {
		if self.count == 0 || self.interactive {
			return false;
		}
		self.interactive = true;
		launch_mark("interactive");
		let marks = launch();
		if !LOGGED.swap(true, Ordering::Relaxed) {
			tracing::info!(ms = %marks, "startup");
			// On disk shortly, whatever the process does next: a launch that
			// took long is the one someone looks into.
			#[cfg(native)]
			stencil_trace::flush_soon();
		}
		if self.every > 0 {
			stencil_trace::errln!("startup {marks}");
		}
		if EXIT_WHEN_INTERACTIVE.load(Ordering::Relaxed) {
			stencil_trace::outln!("{marks}");
			std::process::exit(0);
		}
		true
	}

	/// Starts counting the frames after now (`perf mark`).
	pub fn mark(&mut self) {
		let at = Instant::now();
		self.mark = Some(Mark {
			at,
			window: Window { since: Some(at), ..Window::default() },
			settled: None,
			nodes: Vec::new(),
		});
	}

	/// The frames since [`Perf::mark`] (`perf since`): their summary plus
	/// `settled`, `{frames, ms, cpu, restyled, laidOut, emitted, flushes,
	/// fragmentsRecorded, fragmentsReused}`
	/// of the frames up to the first that asked for no other (`null` while
	/// none has), the work summed; with [`Perf::traces_nodes`], `nodes`: per
	/// frame, the paths of the elements it restyled, laid out and wrote.
	///
	/// # Errors
	/// No mark was set.
	pub fn since(&self) -> Result<serde_json::Value, String> {
		let mark = self
			.mark
			.as_ref()
			.ok_or("perf since: no mark (`perf mark` first)")?;
		let mut summary = mark.window.summary();
		let settled = mark.settled.map_or(serde_json::Value::Null, |(drawn, ms)| {
			let frames = &mark.window.frames[..drawn.min(mark.window.frames.len())];
			let sum =
				|f: fn(&Sample) -> u32| frames.iter().map(|x| u64::from(f(&x.sample))).sum::<u64>();
			let ms_of = |f: fn(&Sample) -> f64| {
				(frames.iter().map(|x| f(&x.sample)).sum::<f64>() * 1000.0).round() / 1000.0
			};
			json!({
				"frames": drawn,
				"ms": (ms * 100.0).round() / 100.0,
				"cpu": ms_of(Sample::cpu),
				"thread": ms_of(|s| s.thread),
				"input": ms_of(|s| s.input),
				"tick": ms_of(|s| s.tick),
				"update": ms_of(|s| s.update),
				"style": ms_of(|s| s.style),
				"layout": ms_of(|s| s.layout),
				"paint": ms_of(|s| s.paint),
				"plan": ms_of(|s| s.gfx.plan_ms),
				"fragments": ms_of(|s| s.gfx.fragments_ms),
				"encode": ms_of(|s| s.gfx.encode_ms),
				"restyled": sum(|s| s.restyled),
				"laidOut": sum(|s| s.laid_out),
				"emitted": sum(|s| s.emitted),
				"flushes": sum(|s| s.flushes),
				"fragmentsRecorded": sum(|s| s.recorded),
				"fragmentsReused": sum(|s| s.reused),
			})
		});
		if let Some(map) = summary.as_object_mut() {
			map.insert(String::from("settled"), settled);
			if self.trace {
				map.insert(String::from("nodes"), json!(mark.nodes));
			}
		}
		Ok(summary)
	}

	/// The summary since the last [`Perf::reset`], with the [`launch`]
	/// marks.
	#[cfg(native)]
	pub fn summary(&self) -> serde_json::Value {
		let mut summary = self.all.summary();
		if let Some(map) = summary.as_object_mut() {
			map.insert(String::from("launch"), launch());
		}
		summary
	}

	/// Starts a new collection.
	#[cfg(native)]
	pub fn reset(&mut self) {
		self.all = Window::default();
		self.last = None;
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn budgets_follow_the_screen_each_frame_was_drawn_on() {
		let mut perf = Perf { count: 1, ..Perf::default() };
		let sample = Sample { tick: 7.0, thread: 7.0, ..Default::default() };
		perf.refresh_ms = Some(1000.0 / 165.0);
		perf.record(Sample::default(), &[], Some(1.0), true);
		perf.record(sample, &[7.0], Some(1.01212), true);
		perf.refresh_ms = Some(1000.0 / 60.0);
		perf.record(sample, &[7.0], Some(1.02424), true);
		let summary = perf.all.summary();
		for key in ["dropped", "cpuOverBudget", "appOverBudget", "gpuOverBudget", "threadOverBudget"]
		{
			assert_eq!(summary[key], 1, "{key}");
		}
	}

	#[cfg(not(any(target_os = "macos", target_os = "ios")))]
	#[test]
	fn refresh_period_from_frame_time_avoids_false_drops_on_60hz_displays() {
		let mut perf = Perf { count: 1, ..Perf::default() };
		perf.set_refresh_ms(1000.0 / 60.0);
		perf.record(Sample::default(), &[], Some(1.0), true);
		perf.record(Sample::default(), &[], Some(1.018), true);
		let summary = perf.all.summary();
		assert_eq!(summary["refreshHz"], 60.0);
		assert_eq!(summary["dropped"], 0);
		// Implausible periods are ignored rather than corrupting the budget.
		perf.set_refresh_ms(0.0);
		perf.set_refresh_ms(f64::NAN);
		assert_eq!(perf.refresh_ms, Some(1000.0 / 60.0));
	}
}
