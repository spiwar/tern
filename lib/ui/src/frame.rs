//! The per-frame pipeline and the renderer bridge.

use std::rc::Rc;

use web_time::Instant;

use crate::{Document, NodeId, anim, css, gfx, input, layout, paint, style, text};

/// The appearance and accessibility preferences a document follows
/// ([`Document::set_preferences`]): the system's, unless the app keeps
/// settings of its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Preferences {
	/// Dark appearance (`prefers-color-scheme: dark`).
	pub dark: bool,
	/// Reduce Motion (`prefers-reduced-motion: reduce`).
	pub reduce_motion: bool,
	/// Reduce Transparency (`prefers-reduced-transparency: reduce`); requires
	/// `reduce-transparency`.
	#[cfg(feature = "reduce-transparency")]
	pub reduce_transparency: bool,
	/// Increase Contrast (`prefers-contrast: more`).
	pub increase_contrast: bool,
	/// Differentiate Without Color.
	pub differentiate_without_color: bool,
}

/// Post-layout fit rounds per frame at most while staged measurements,
/// virtual row windows and host fits converge ([`finish_layout_with`]). A
/// frame that runs out paints a layout still moving, which shows as a flash:
/// a long wrapped list resized to another width takes up to 13.
const FINISH_ROUNDS: u32 = 16;

/// Finishes a host's open layout batch and refits committed measurements.
///
/// Each round lays out pending writes, tells size observers whose node's border
/// box changed ([`Document::observe_size`]), runs the post-layout effects
/// registered before it ([`Document::after_layout`]) and delivers the actions
/// they emitted, then runs `fit`, then commits the batch; it ends once
/// layout, virtual row demand and observed sizes have settled. An oscillating
/// fit yields after [`FINISH_ROUNDS`] and requests another frame. Returns
/// whether any size observer ran.
///
/// # Panics
/// Panics when the host has not called [`Document::begin_layout_batch`].
pub fn finish_layout_with<H>(
	host: &mut H,
	mut doc: impl FnMut(&mut H) -> &mut Document,
	mut fit: impl FnMut(&mut H),
) -> bool {
	let mut observed = false;
	for round in 0..FINISH_ROUNDS {
		// The first round includes writes from the frame's callbacks. Even
		// without size observers, effects and fit read that layout.
		let d = doc(host);
		d.flush_layout();
		// A geometry read during effects or fit lays out the writes made
		// before it in this round.
		let flushes = d.flush_times.flushes;
		// A reveal during fit may publish a new virtual window on a forced
		// geometry read or at commit, without moving an observed box.
		let demand = d.visibility.demand;
		observed |= d.notify_sizes();
		d.run_layout_effects();
		crate::component::deliver_actions(d);
		fit(host);
		let d = doc(host);
		// A staged fit may need the result of a style write even when it
		// leaves the size unchanged, also once a later fit's geometry read
		// has laid that write out: the next round reads it before paint.
		let refit = d.needs_flush() || d.flush_times.flushes != flushes;
		if !d.end_layout_batch() && !refit && d.visibility.demand == demand && !d.sizes_moved() {
			break;
		}
		if round + 1 == FINISH_ROUNDS {
			let d = doc(host);
			let now = d.now;
			d.wake_at(now);
			break;
		}
		let d = doc(host);
		d.begin_layout_batch();
		d.settle_items();
	}
	observed
}

/// A size observer ([`Document::observe_size`]), held by its node so removal
/// releases it.
struct DocumentSize {
	f:    Rc<dyn Fn(&mut Document, NodeId, gfx::Size)>,
	told: Option<gfx::Size>,
}

impl Document {
	/// Finishes an open layout batch and refits committed measurements.
	///
	/// See [`finish_layout_with`] for details.
	///
	/// # Panics
	/// Panics when [`Document::begin_layout_batch`] has not been called.
	pub fn finish_layout(&mut self, mut fit: impl FnMut(&mut Document)) -> bool {
		finish_layout_with(self, |doc| doc, |doc| fit(doc))
	}

	/// Calls `f` with `node`'s border-box size (window px, before
	/// transforms, as [`Document::box_size`]) inside [`Self::finish_layout`]:
	/// after the first layout that follows, then after every layout that changed
	/// it. Observing an observed node replaces its function and tells it again.
	/// A removed node's observer goes with it.
	pub fn observe_size(
		&mut self,
		node: NodeId,
		f: impl Fn(&mut Document, NodeId, gfx::Size) + 'static,
	) {
		if !self.contains(node) {
			return;
		}
		if self.state::<DocumentSize>(node).is_none() {
			self.states.sizes.push(node);
		}
		self.set_state(node, DocumentSize { f: Rc::new(f), told: None });
		let now = self.now;
		self.wake_at(now);
	}

	/// Stops telling `node`'s size ([`Self::observe_size`]).
	pub fn unobserve_size(&mut self, node: NodeId) {
		self.states.sizes.retain(|&n| n != node);
		self.take_state::<DocumentSize>(node);
	}

	/// Tells every size observer again after the next layout, whatever its
	/// size: for observers reading more than the size (a zoom that leaves
	/// the box as it was).
	pub fn renotify_sizes(&mut self) {
		let observed = std::mem::take(&mut self.states.sizes);
		for &node in &observed {
			self.renotify_document_size(node);
		}
		let empty = observed.is_empty();
		self.states.sizes = observed;
		if !empty {
			let now = self.now;
			self.wake_at(now);
		}
	}

	/// Tells `node`'s size observer again after the next layout, whatever
	/// its size ([`Self::renotify_sizes`] for one node): its view changed
	/// something it fits by besides the size.
	pub fn renotify_size(&mut self, node: NodeId) {
		if self.renotify_document_size(node) {
			let now = self.now;
			self.wake_at(now);
		}
	}

	fn renotify_document_size(&mut self, node: NodeId) -> bool {
		self
			.state_mut::<DocumentSize>(node)
			.map(|o| o.told = None)
			.is_some()
	}

	fn sizes_moved(&self) -> bool {
		self.states.sizes.iter().any(|&node| {
			self
				.state::<DocumentSize>(node)
				.is_some_and(|o| o.told != Some(self.box_size(node)))
		})
	}

	/// Tells the size observers whose border box changed, in registration
	/// order, dropping removed ones. The host has laid out this round.
	fn notify_sizes(&mut self) -> bool {
		let mut observed = false;
		let mut i = 0;
		while let Some(&node) = self.states.sizes.get(i) {
			if !self.contains(node) || self.state::<DocumentSize>(node).is_none() {
				self.states.sizes.remove(i);
				continue;
			}
			i += 1;
			let size = self.box_size(node);
			let Some(o) = self.state_mut::<DocumentSize>(node) else {
				continue;
			};
			if o.told == Some(size) {
				continue;
			}
			o.told = Some(size);
			let f = o.f.clone();
			observed = true;
			f(self, node, size);
		}
		observed
	}
}

/// Wall time the document spent on style and layout and how many
/// elements and boxes it touched, accumulated until a driver takes it with
/// [`Document::take_flush_times`].
///
/// The counts show whether a change stayed local: an
/// edit in one subtree restyles and lays out that subtree and its ancestor
/// chain, not its clean siblings.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FlushTimes {
	/// Restyle (cascade, transitions) in ms.
	pub style_ms:  f64,
	/// Layout in ms.
	pub layout_ms: f64,
	/// Elements whose selectors were matched or cascade re-run.
	pub restyled:  u64,
	/// Boxes whose layout algorithm ran (layout cache misses), anonymous
	/// text boxes included.
	pub laid_out:  u64,
	/// Boxes whose layout output was written.
	pub emitted:   u64,
	/// Flushes that ran a style or layout pass: one per frame when nothing
	/// reads sizes between writes.
	pub flushes:   u64,
	/// Layouts run again within a flush because `content-visibility`
	/// relevance or a virtual container's window changed after the one
	/// before ([`crate::visibility`]).
	pub rounds:    u64,
}

/// The elements behind [`FlushTimes`]' counts, recorded while
/// [`Document::set_work_trace`] turned recording on (a diagnostic: which
/// elements a change restyled and laid out). Anonymous text boxes are left out.
#[cfg(feature = "inspect")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkTrace {
	/// Elements restyled ([`FlushTimes::restyled`]).
	pub restyled: Vec<NodeId>,
	/// Elements laid out ([`FlushTimes::laid_out`]).
	pub laid_out: Vec<NodeId>,
	/// Elements whose layout was written ([`FlushTimes::emitted`]).
	pub emitted:  Vec<NodeId>,
}

/// Without the `capture` feature no screenshot is ever requested.
#[cfg(not(feature = "capture"))]
impl Document {
	/// Whether a screenshot waits for the next paint: never.
	const fn screenshot_pending(&self) -> bool {
		false
	}
}

/// Style-and-layout rounds per pass at most while
/// relevance and virtual windows settle.
const FLUSH_ROUNDS: u32 = 4;

/// Inputs a clean forced layout may still observe (notably a scroll without
/// any virtuals, or an extension sampling the clock with no layout damage).
#[derive(Clone, Copy, PartialEq)]
pub struct FlushStamp {
	generation:  u64,
	frame:       u64,
	now:         f64,
	viewport:    gfx::Size,
	scale:       f32,
	preferences: Preferences,
}

/// Milliseconds since `start`.
fn ms_since(start: Instant) -> f64 {
	start.elapsed().as_secs_f64() * 1000.0
}

impl Document {
	/// Sets the viewport (CSS px) and device scale; re-evaluates `@media` and
	/// viewport units ([`style::viewport_changed`]; style never reads the
	/// scale).
	pub fn set_viewport(&mut self, width: f32, height: f32, scale: f32) {
		let size = gfx::Size::new(
			if width.is_finite() {
				width.max(0.0)
			} else {
				self.viewport.w
			},
			if height.is_finite() {
				height.max(0.0)
			} else {
				self.viewport.h
			},
		);
		let scale = if scale.is_finite() && scale > 0.0 {
			scale
		} else {
			self.scale
		};
		if self.viewport != size || self.scale != scale {
			let old = std::mem::replace(&mut self.viewport, size);
			self.scale = scale;
			if old != self.viewport {
				style::viewport_changed(self, old);
				self.input.viewport_resized();
			}
			let root = self.root();
			self.mark_layout(root);
			if self.fonts.device_scale() != scale {
				// Layout is in the display's device px (zoom-for-DSF): every
				// box quantizes to its layout unit again, and the new scale
				// moves the cascade generation, laying all text out again.
				self.fonts.set_device_scale(scale);
				let ids: Vec<NodeId> = self.nodes.keys().collect();
				for id in ids {
					self.relayout(id);
				}
			}
			self.visibility.dirty = true;
		}
	}

	/// Sets the host refresh timestamp before input/app work or layout settles.
	/// Updates belonging to the same refresh share this time. Unlike the
	/// document timeline it keeps advancing when animation time is frozen.
	/// Without a separate refresh clock, each [`Self::advance_frame`] is
	/// one refresh, including when document time stands still.
	pub fn set_refresh_time(&mut self, host_ms: f64) -> f64 {
		if host_ms.is_finite() {
			self.refresh_time = Some(host_ms);
		}
		self.refresh_time.unwrap_or(self.now)
	}

	/// Identity shared by every layout and callback in the current host
	/// refresh, including every fit round of [`Self::finish_layout`]: work
	/// paced per refresh compares it rather than counting layouts.
	pub fn refresh_stamp(&self) -> u64 {
		self
			.refresh_time
			.map_or_else(|| self.frame_count(), f64::to_bits)
	}

	/// Moves the document clock without acknowledging an app wake. Only the
	/// start of a display frame may do that, before its app callback.
	pub fn set_time(&mut self, now_ms: f64) {
		if !now_ms.is_finite() {
			return;
		}
		self.now = now_ms;
	}

	/// Asks the driver for a frame at document time `at_ms` (each request
	/// stays until its time; [`Document::next_timer_due`] reports the
	/// earliest): a periodic
	/// change, like a cursor blink, without a frame on every refresh. A
	/// request at or before [`Self::now`] is due at once, also from the app's
	/// tick: how a step of motion it drives (a glide) asks for the next frame.
	pub fn wake_at(&mut self, at_ms: f64) {
		if !at_ms.is_finite() {
			return;
		}
		if !self.app_wakes.contains(&at_ms) {
			self.app_wakes.push(at_ms);
		}
		self.wake_for_motion(at_ms);
	}

	/// The earliest pending [`Self::wake_at`] request; drivers read it after
	/// the app's tick for the requests it made at the frame's own time.
	pub fn app_wake(&self) -> Option<f64> {
		self.app_wakes.iter().copied().reduce(f64::min)
	}

	/// Requests an internal paint or animation sample without waking app logic.
	pub(crate) fn wake_for_motion(&mut self, at_ms: f64) {
		if at_ms.is_finite() {
			self.wake = Some(self.wake.map_or(at_ms, |at| at.min(at_ms)));
		}
	}

	/// Marks the document out of sight (its window covered or minimized):
	/// animation steps, timed painters ([`paint::PaintCx::request_frame_at`])
	/// and the caret blink stop asking for frames. Their clocks run on, so the
	/// first frame back in view shows them where they are. The app's timers
	/// ([`Document::after_for`]) and [`Self::wake_at`] requests are unaffected.
	/// Extensions hear it ([`crate::ElementExtension::hidden`]): a frame
	/// capture they wait for would never come.
	pub fn set_occluded(&mut self, on: bool) {
		let hiding = on && !self.occluded;
		self.occluded = on;
		if hiding {
			self.pause_rasters();
			crate::extension::hidden(self);
		}
	}

	/// Whether the document is out of sight ([`Self::set_occluded`]): its window
	/// covered, minimized or on another Space; apps pause work nobody can
	/// see.
	pub const fn occluded(&self) -> bool {
		self.occluded
	}

	/// Sets `prefers-color-scheme`.
	pub fn set_color_scheme(&mut self, scheme: css::Scheme) {
		if self.color_scheme != scheme {
			self.color_scheme = scheme;
			style::environment_changed(self);
		}
	}

	/// The appearance and accessibility preferences the document follows.
	pub const fn preferences(&self) -> Preferences {
		Preferences {
			dark: matches!(self.color_scheme, css::Scheme::Dark),
			reduce_motion: self.reduced_motion,
			#[cfg(feature = "reduce-transparency")]
			reduce_transparency: self.reduced_transparency,
			increase_contrast: self.increased_contrast,
			differentiate_without_color: self.differentiate_without_color,
		}
	}

	/// Follows `preferences` (`prefers-color-scheme`, `prefers-reduced-motion`,
	/// …), re-evaluating `@media` once when any changed.
	pub fn set_preferences(&mut self, preferences: Preferences) {
		if self.preferences() == preferences {
			return;
		}
		self.color_scheme = if preferences.dark {
			css::Scheme::Dark
		} else {
			css::Scheme::Light
		};
		self.reduced_motion = preferences.reduce_motion;
		#[cfg(feature = "reduce-transparency")]
		{
			self.reduced_transparency = preferences.reduce_transparency;
		}
		self.increased_contrast = preferences.increase_contrast;
		self.differentiate_without_color = preferences.differentiate_without_color;
		style::environment_changed(self);
	}

	/// What `@media` conditions match against now: the viewport and the
	/// preferences.
	pub const fn media_env(&self) -> css::MediaEnv {
		css::MediaEnv {
			width: self.viewport.w,
			height: self.viewport.h,
			reduced_motion: self.reduced_motion,
			#[cfg(feature = "reduce-transparency")]
			reduced_transparency: self.reduced_transparency,
			increased_contrast: self.increased_contrast,
			color_scheme: self.color_scheme,
		}
	}

	/// Sets `prefers-reduced-motion`.
	pub fn set_reduced_motion(&mut self, on: bool) {
		if self.reduced_motion != on {
			self.reduced_motion = on;
			if on {
				crate::layout_motion::stop_travel(self);
			}
			style::environment_changed(self);
		}
	}

	/// Selects opaque material fallbacks and re-evaluates transparency media
	/// queries; requires `reduce-transparency`.
	#[cfg(feature = "reduce-transparency")]
	pub fn set_reduced_transparency(&mut self, on: bool) {
		if self.reduced_transparency != on {
			self.reduced_transparency = on;
			style::environment_changed(self);
		}
	}

	/// Whether Reduce Transparency is on ([`Self::set_reduced_transparency`]);
	/// never without `reduce-transparency`. For what an app draws from code
	/// rather than from a `prefers-reduced-transparency` rule.
	pub const fn reduces_transparency(&self) -> bool {
		#[cfg(feature = "reduce-transparency")]
		let on = self.reduced_transparency;
		#[cfg(not(feature = "reduce-transparency"))]
		let on = false;
		on
	}

	/// Re-evaluates contrast media queries when the platform preference changes.
	pub fn set_increased_contrast(&mut self, on: bool) {
		if self.increased_contrast != on {
			self.increased_contrast = on;
			style::environment_changed(self);
		}
	}

	/// Exposes the platform's request for non-color state cues to controls and
	/// painters.
	pub fn set_differentiate_without_color(&mut self, on: bool) {
		if self.differentiate_without_color != on {
			self.differentiate_without_color = on;
			style::environment_changed(self);
		}
	}

	/// Advances the document to `now_ms`, renders invalidated components
	/// and brings style and layout up to date.
	/// Returns whether another frame is needed (animated values changing, or
	/// the last paint asked for one: settling layer rasters, scrollbar fades,
	/// [`paint::PaintCx::request_frame`]). Running animations that hold still
	/// until a later time ask for a frame then ([`Self::wake_at`]).
	pub fn update(&mut self, now_ms: f64) -> bool {
		let frame = self.begin_frame(now_ms);
		self.finish_update(frame)
	}

	/// Refreshes the document without consuming the app's next tick (for
	/// a forced layout/paint or control request between display frames).
	pub fn update_document(&mut self, now_ms: f64) -> bool {
		let frame = self.frames.start();
		self.set_time(now_ms);
		self.prepare_wake();
		self.finish_update(frame)
	}

	fn finish_update(&mut self, frame: StartedFrame) -> bool {
		let scrolling = self.advance_frame(frame);
		self.finish_frame_time(scrolling)
	}

	/// Consumes old deadlines exactly once, before the frame's app tick.
	pub fn begin_frame(&mut self, now_ms: f64) -> StartedFrame {
		let frame = self.frames.start();
		self.set_time(now_ms);
		let now = self.now;
		self.app_wakes.retain(|at| *at > now);
		self.prepare_wake();
		frame
	}

	fn prepare_wake(&mut self) {
		self.wake = self.wake.filter(|at| *at > self.now);
		if let Some(at) = self.app_wake() {
			self.wake_for_motion(at);
		}
	}

	/// Advances animations, element extensions and input. Pass the returned
	/// scroll activity to [`Self::finish_frame_time`] for a document update
	/// or [`Self::finish_idle_frame`] for a host's motion-only frame.
	pub fn advance_frame(&mut self, frame: StartedFrame) -> bool {
		self.frames.advance(frame);
		crate::visibility::advance_measurements(self);
		crate::sense::update(self);
		crate::paint::wake_due(self);
		anim::tick(self);
		crate::extension::tick(self);
		let scrolling = input::tick(self);
		crate::sense::pace(self, scrolling);
		scrolling
	}

	/// Frames the document has advanced ([`Self::advance_frame`]), one per
	/// frame whether or not its timeline moved: what tells frames apart while
	/// [`Self::now`] stands still (`freeze-anims`). App work a host runs
	/// before a frame's update (a view's sync) reads the count of the frame
	/// before; work after it (a fit), the new one.
	pub const fn frame_count(&self) -> u64 {
		match self.frames {
			FrameSequence::Advanced(n) => n,
			FrameSequence::Started(n) => n - 1,
		}
	}

	/// Completes a document update after [`Self::advance_frame`]: render
	/// components, lay out the frame, sample extensions, and schedule future
	/// motion. Returns whether another frame is needed.
	pub fn finish_frame_time(&mut self, scrolling: bool) -> bool {
		self.flush();
		self.schedule_motion() || scrolling
	}

	/// Closes a motion-only frame's empty layout batch and schedules its
	/// next samples without running document callbacks or layout.
	///
	/// # Panics
	/// Panics if there is no batch or [`Self::frame_layout_pending`] is true.
	pub fn finish_idle_frame(&mut self, scrolling: bool) -> bool {
		self.end_idle_layout_batch();
		self.schedule_motion() || scrolling
	}

	/// Re-samples motion demand without advancing time or flushing layout.
	/// Drivers call this again after callbacks, fitting and paint: any of them
	/// may start motion after the frame's initial sample. Returns whether to
	/// request the next refresh; delayed samples go into
	/// [`Self::next_timer_due`]. Keep any scroll request from
	/// [`Self::advance_frame`] separately.
	pub fn schedule_motion(&mut self) -> bool {
		let animating = self.animating();
		if !animating
			&& !self.occluded
			&& let Some(at) = self.anim.next_change()
		{
			self.wake_for_motion(at);
		}
		if !self.occluded
			&& let Some(at) = self.extensions_due()
		{
			self.wake_for_motion(at);
		}
		animating || input::caret_fading(self) || self.paint.animating || self.capture_pending()
	}

	/// Starts a host layout transaction: forced layouts remain readable, but
	/// provisional item sizes are not published until
	/// [`Self::end_layout_batch`]. Batches nest; hosts must finish each one
	/// before presenting the frame.
	pub const fn begin_layout_batch(&mut self) {
		self.layout_batch += 1;
	}

	/// Ends a host layout transaction in which no layout work was queued.
	///
	/// # Panics
	/// Panics if there is no batch or [`Self::frame_layout_pending`] is true.
	pub fn end_idle_layout_batch(&mut self) {
		assert!(self.layout_batch > 0 && !self.frame_layout_pending());
		self.layout_batch -= 1;
	}

	/// Checks for deferred font invalidation before testing for layout work.
	pub fn check_frame_fonts(&mut self) {
		layout::sync_fonts(self);
	}

	/// Whether the frame has style/layout, visibility or measurement work.
	pub fn frame_layout_pending(&self) -> bool {
		self.needs_flush()
			|| self.visibility.pending()
			|| self.visibility.deferring()
			|| !self.item_measurements.is_empty()
	}

	/// Commits the outermost host layout transaction and measures its final
	/// item geometry before the frame is presented. Returns whether that
	/// commit changed layout, so the host can refit before painting.
	///
	/// # Panics
	/// Panics when no layout batch is open.
	pub fn end_layout_batch(&mut self) -> bool {
		assert!(self.layout_batch > 0, "no layout batch is open");
		self.layout_batch -= 1;
		if self.layout_batch != 0 {
			return false;
		}
		for container in self.item_measurements.drain() {
			self.visibility.touch(container);
		}
		let before = self.generation();
		self.flush_layout();
		crate::visibility::commit_batch(self);
		self.flush_layout();
		if crate::anchor::adjust(self) {
			self.flush_stamp = None;
		}
		self.generation() != before
	}

	/// Brings style and layout up to date without advancing time (forced
	/// layout, like reading `offsetHeight` in the DOM).
	///
	/// After each layout (or a scroll), `content-visibility` relevance and
	/// virtual container windows are checked against it, and scroll anchors
	/// keep what the user reads in place ([`crate::anchor`]); a check that
	/// changed what lays out runs style and layout again, up to
	/// [`FLUSH_ROUNDS`] times (an unsettled flush asks for the next frame).
	pub(crate) fn flush(&mut self) {
		self.flush_geometry();
		// An explicit flush is also a notification, even with no layout work.
		crate::extension::flushed(self);
	}

	/// Makes geometry current for a reader. Unlike an explicit [`Self::flush`],
	/// repeated reads of the same snapshot need not notify extensions again.
	/// A batch's held measurements and skips wait for its commit, not a read.
	pub(crate) fn flush_layout(&mut self) {
		if self.flush_geometry() {
			crate::extension::flushed(self);
		}
	}

	/// The mutation and clock inputs not fully represented by layout damage.
	const fn flush_stamp(&self) -> FlushStamp {
		FlushStamp {
			generation:  self.generation(),
			frame:       self.frame_count(),
			now:         self.now,
			viewport:    self.viewport,
			scale:       self.scale,
			preferences: self.preferences(),
		}
	}

	/// Runs the forced layout pipeline unless this exact geometry is already
	/// published. Returns whether to publish a new sample to extensions.
	fn flush_geometry(&mut self) -> bool {
		// Invalidated components patch the tree before anything reads it.
		self.render_components();
		layout::sync_fonts(self);
		if !self.needs_flush()
			&& !self.visibility.pending()
			&& self.memos.pending.is_empty()
			&& let Some(last) = self.flush_stamp
			&& last.generation == self.generation()
			&& last.viewport == self.viewport
			&& last.scale == self.scale
			&& last.preferences == self.preferences()
		{
			// A clock tick alone can move an extension, not a scroll anchor
			// or a scroll-driven timeline. Sample just the hooks in that case.
			let stamp = self.flush_stamp();
			self.flush_stamp = Some(stamp);
			return last != stamp;
		}
		if self.needs_flush() {
			self.flush_times.flushes += 1;
		}
		let mut reselect = false;
		let mut layout_changed = false;
		for round in 0..FLUSH_ROUNDS {
			if self.styles.dirty {
				self.flush_styles();
			}
			// Remounted items take back what they measured before laying out.
			crate::memo::restore(self);
			// Anchors for lines that moved are chosen on the layout as it
			// stands, whether or not one follows: what lies on them may be
			// gone before the next.
			crate::anchor::select(self);
			reselect = false;
			if self.layout.dirty {
				let mut repeated = round > 0;
				loop {
					let start = Instant::now();
					let span =
						tracing::trace_span!("layout", laid_out = tracing::field::Empty).entered();
					let before = self.flush_times.laid_out;
					layout::layout(self);
					self.unplaced.clear();
					span.record("laid_out", self.flush_times.laid_out - before);
					drop(span);
					self.flush_times.layout_ms += ms_since(start);
					self.flush_times.rounds += u64::from(repeated);
					repeated = true;
					// Size containment makes these dependencies run down the
					// tree, so nested queries can settle before any consumer
					// observes the new geometry.
					if !self.invalidate_container_sizes() {
						break;
					}
					self.flush_styles();
					if !self.layout.dirty {
						break;
					}
				}
				layout_changed = true;
				crate::extension::laid_out(self);
				reselect = crate::anchor::adjust(self);
			}
			// Scroll-driven animations follow the scroll positions and the
			// scroll ranges as laid out; what they moved restyles this round.
			let linked = anim::scroll_timeline::sync(self) && self.styles.dirty;
			if !self.visibility.pending() {
				if !linked {
					break;
				}
				if round + 1 == FLUSH_ROUNDS {
					let now = self.now;
					self.wake_at(now);
				}
				continue;
			}
			let changed = crate::visibility::check(self);
			// Recording a measured extent can move a keyed anchor without
			// changing padding or requiring another layout.
			reselect = crate::anchor::adjust(self);
			if !changed && !linked && !self.anim.scroll_due && !self.visibility.pending() {
				break;
			}
			if round + 1 == FLUSH_ROUNDS {
				let now = self.now;
				self.wake_at(now);
			}
		}
		layout::place_layer_anchors(self);
		self.sync_layer_visibility();
		if layout_changed {
			crate::layout_motion::laid_out(self);
		}
		self.flush_stamp = (!reselect).then(|| self.flush_stamp());
		true
	}

	fn flush_styles(&mut self) {
		let start = Instant::now();
		let span = tracing::trace_span!("style", restyled = tracing::field::Empty).entered();
		let before = self.flush_times.restyled;
		style::restyle(self);
		span.record("restyled", self.flush_times.restyled - before);
		self.flush_times.style_ms += ms_since(start);
	}

	/// Whether style or layout work is pending: reading sizes or positions
	/// now sees the last published geometry, and the next update runs a pass.
	/// A pending relevance or window check ([`crate::visibility`]) does not
	/// count: positions read now are current, and the next flush checks.
	pub const fn needs_flush(&self) -> bool {
		self.styles.dirty || self.layout.dirty || self.anim.scroll_due || self.states.components.due
	}

	/// Completed display-list builds; content preparers use this to defer
	/// invisible work.
	pub const fn painted_frames(&self) -> u64 {
		self.paint.frame
	}

	/// Asks for a new [`Self::scene`] though no node changed: what an
	/// extension draws over it moved on ([`Self::needs_paint`] turns true).
	pub const fn request_scene(&mut self) {
		self.paint.dirty = true;
	}

	/// Whether the display list [`Self::scene`] built last no longer shows
	/// the document: paint, style or layout work is pending, an extension
	/// asked for a scene ([`Self::request_scene`]: a screen transition draws
	/// its next step) or a capture waits for the next paint. Drivers keep
	/// presenting the last frame while it is false.
	pub fn needs_paint(&self) -> bool {
		self.states.components.due
			|| self.paint.dirty
			|| self.anim.value_slots.pending()
			|| self.styles.dirty
			|| self.layout.dirty
			|| self.capture_pending()
			|| self.fragment_record_pending()
	}

	/// Whether the next paint captures the frame: for retained subtrees
	/// ([`Self::subtree_capture_pending`]), an extension
	/// ([`crate::ElementExtension::capture_pending`]: a screen transition), a
	/// screenshot or a picture ([`crate::picture`]). Drivers that do not
	/// paint every frame (headless ones) paint then.
	pub fn capture_pending(&self) -> bool {
		self.subtree_capture_pending()
			|| crate::extension::capture_pending(self)
			|| self.screenshot_pending()
			|| self.picture_pending()
	}

	/// Uploads pending images, brings the display list up to date and returns
	/// it. SVG geometry remains vector; procedural bitmaps and raster URL
	/// images may upload on first use. Then retained subtrees requested are
	/// captured ([`crate::snapshot`]), the extensions end the scene
	/// ([`crate::ElementExtension::end_scene`],
	/// [`crate::ExtensionDesc::finish`]: a screen transition draws over it or
	/// captures it) and a requested screenshot is taken. Pictures queued
	/// since the last paint ([`crate::picture`]) render whether or not the
	/// scene changed.
	///
	/// The staged image writes this made are submitted before it returns, so
	/// a driver that paints without drawing (a headless session reading the
	/// display list) never holds staging memory until a later draw. A driver
	/// that draws the result takes [`Self::frame`], whose draw submits them.
	pub fn scene(&mut self, gpu: &gfx::Gpu, renderer: &mut gfx::Renderer) -> &gfx::Scene {
		self.build_scene(gpu, renderer);
		gpu.flush();
		&self.paint.scene
	}

	/// [`Self::scene`] without the staging submission: for a caller that
	/// draws the scene next.
	fn build_scene(&mut self, gpu: &gfx::Gpu, renderer: &mut gfx::Renderer) {
		self.prepare_scene(gpu, renderer);
		#[cfg(native)]
		self.render_pictures(gpu, renderer);
	}

	/// Builds the screen scene as in [`Self::scene`], leaving queued picture
	/// exports to the window after it presents.
	pub fn prepare_scene(&mut self, gpu: &gfx::Gpu, renderer: &mut gfx::Renderer) {
		// A shot can follow a worker result or host write between frames.
		// Publish those changes without resampling time or firing timers.
		if self.needs_flush() {
			self.flush_layout();
		}
		self.prepare_images(renderer, gpu);
		// A frame that only pushed value slots keeps the scene as it was:
		// what appends to it must not run twice.
		if paint::build(self, gpu, renderer) {
			crate::snapshot::end_scene(self, gpu, renderer);
			crate::extension::end_scene(self, gpu, renderer);
			#[cfg(feature = "capture")]
			crate::screenshot::end_scene(self, gpu, renderer);
		}
	}

	/// Uploads newly registered images (imports an engine's buffers, on
	/// macOS), writes the regions [`Self::update_image`] rewrote into
	/// uploaded ones and releases removed ones.
	pub fn prepare_images(&mut self, renderer: &mut gfx::Renderer, gpu: &gfx::Gpu) {
		self.images.retain(|_, entry| {
			if entry.size == [0, 0] {
				if let Some(id) = entry.uploaded.take() {
					renderer.remove_image(id);
				}
				return false;
			}
			if let Some(data) = entry.pending.take() {
				entry.uploaded = Some(if entry.mipmapped {
					renderer.upload_mipmapped_image(gpu, &data)
				} else {
					renderer.upload_image(gpu, &data)
				});
			}
			#[cfg(target_os = "macos")]
			if let Some(image) = entry.external.take() {
				entry.uploaded = Some(renderer.import_image(gpu, image));
			}
			if let Some(id) = entry.uploaded {
				entry
					.patches
					.apply(renderer, gpu, id, entry.format.bytes_per_pixel());
			}
			true
		});
	}

	/// [`Self::scene`] together with the document's fonts, the glyph source
	/// of [`gfx::Renderer::draw`] / [`gfx::Renderer::render_to_image`],
	/// borrowed side by side. The staged image writes go out with that draw.
	pub fn frame(
		&mut self,
		gpu: &gfx::Gpu,
		renderer: &mut gfx::Renderer,
	) -> (&gfx::Scene, &mut text::FontSystem) {
		self.build_scene(gpu, renderer);
		(&self.paint.scene, &mut self.fonts)
	}

	/// The display list [`Self::scene`] built last with the document's fonts
	/// (the glyph source), without building it again (for work between
	/// painting and rendering, like placing native web views).
	pub const fn last_frame(&mut self) -> (&gfx::Scene, &mut text::FontSystem) {
		(&self.paint.scene, &mut self.fonts)
	}

	/// The node's border box in viewport CSS px after transforms
	/// (`getBoundingClientRect`), laying out pending changes first.
	pub fn rect(&mut self, node: NodeId) -> crate::PxRect<crate::WindowPx> {
		self.flush_layout();
		self.rect_now(node)
	}

	/// [`Self::rect`] read from the last layout and paint state without
	/// flushing pending changes (for painters, hit tests and other readers
	/// holding only `&Document`).
	pub fn rect_now(&self, node: NodeId) -> crate::PxRect<crate::WindowPx> {
		crate::PxRect::new(paint::client_rect(self, node))
	}

	/// The node's effective `zoom`, the product of every declared `zoom`
	/// from the root down (`Element.currentCSSZoom`). Rects and box sizes are
	/// window px; a px length written into the node's style is multiplied by
	/// this, so writers convert window px with it ([`Self::zoom_of`],
	/// [`Self::local_rect`], [`Self::set_uniform_items_css`]).
	pub fn current_zoom(&mut self, node: NodeId) -> f32 {
		self.flush_layout();
		style::resolve_deferred(self, node);
		self.nodes[node].style.computed.zoom()
	}

	/// The node's [`Self::current_zoom`] as the conversion between window px
	/// and its own CSS px. Read it once for every number a writer converts:
	/// each read requires current style and layout.
	pub fn zoom_of(&mut self, node: NodeId) -> Zoom {
		Zoom(self.current_zoom(node))
	}

	/// [`Self::rect`] in the node's own CSS px: each component over its
	/// [`Self::current_zoom`], as a px length written into its style
	/// measures.
	pub fn local_rect(&mut self, node: NodeId) -> crate::PxRect<crate::LocalPx> {
		let r = self.rect(node);
		self.zoom_of(node).local_rect(r)
	}
}

/// An element's effective `zoom` ([`Document::zoom_of`]).
///
/// Converts window px
/// (rects, box sizes, scroll offsets, pointers) to the element's own CSS px
/// (px lengths written into its style, which the zoom multiplies) and back
/// (a sheet's px mirrored in code, compared with measured lengths).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zoom(f32);

/// A frame whose due wake requests were consumed before app callbacks ran.
#[must_use]
pub struct StartedFrame(u64);

pub(crate) enum FrameSequence {
	Advanced(u64),
	Started(u64),
}

impl FrameSequence {
	fn start(&mut self) -> StartedFrame {
		let Self::Advanced(n) = self else {
			panic!("frame started before its predecessor advanced")
		};
		let next = *n + 1;
		*self = Self::Started(next);
		StartedFrame(next)
	}

	fn advance(&mut self, frame: StartedFrame) {
		assert!(matches!(*self, Self::Started(n) if n == frame.0), "frame advanced out of sequence");
		*self = Self::Advanced(frame.0);
	}
}

impl Zoom {
	/// No zoom: own px are window px.
	pub const NONE: Self = Self(1.0);

	/// A zoom of `factor` known without reading the document (one a sheet
	/// is known to declare, a test's).
	pub const fn new(factor: f32) -> Self {
		Self(factor)
	}

	/// Window px per own px.
	pub const fn factor(self) -> f32 {
		self.0
	}

	/// This zoom, or `min` when smaller (a guard before dividing by it).
	pub const fn at_least(self, min: f32) -> Self {
		Self(self.0.max(min))
	}

	/// Window px `px` in own px.
	pub const fn local(self, px: f32) -> f32 {
		px / self.0
	}

	/// [`Self::local`] for `f64` px.
	pub const fn local_f64(self, px: f64) -> f64 {
		px / self.0 as f64
	}

	/// Own px `px` in window px.
	pub const fn window(self, px: f32) -> f32 {
		px * self.0
	}

	/// Window-px rect `r` in own px, component by component.
	pub const fn local_rect(
		self,
		r: crate::PxRect<crate::WindowPx>,
	) -> crate::PxRect<crate::LocalPx> {
		let r = r.raw();
		crate::PxRect::new(gfx::Rect {
			x: self.local(r.x),
			y: self.local(r.y),
			w: self.local(r.w),
			h: self.local(r.h),
		})
	}

	/// Window-px size `s` in own px.
	pub const fn local_size(self, s: gfx::Size) -> gfx::Size {
		gfx::Size { w: self.local(s.w), h: self.local(s.h) }
	}
}
