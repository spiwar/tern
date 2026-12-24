//! Scroll physics shared by every scrolling view (terminal grids, file
//! blocks): the rubber band past an end, its spring-back delay and the
//! selection auto-scroll tick.
//!
//! Trackpad deltas past an end move the content by [`RESIST`] of the
//! fingers' travel, up to [`OVER_MAX`] px ([`rubber`]); the view springs
//! back (its `settle` transition) when the fingers lift, or [`SETTLE_MS`]
//! after the last event while they rest. Momentum reaching an end bounces
//! once: it springs back [`SETTLE_MS`] after it first stretched the band,
//! and the rest of the coast leaves the band alone ([`Band`]). Views
//! rubber-band only when [`bounces`] says the document allows it.
//!
//! A view that scrolls itself (no CSS scroll container for the engine's
//! touch pan) follows a finger with [`Pan`]: past the document's touch slop
//! ([`InputTuning::touch_slop`](stencil_ui::InputTuning::touch_slop)) its
//! moves are scroll travel, and a quick lift leaves a [`Flick`] the view
//! steps every frame, decaying as the document's momentum does.

use std::{cell::Cell, rc::Rc};

use stencil_math::{DVec2, Vec2};
use stencil_ui::{Document, EventKind, NodeId, ScrollBehavior, ScrollPhase};

/// Interval of the selection auto-scroll while a drag is held past an edge
/// (ms).
pub const AUTO_MS: f64 = 50.0;
/// Quiet time after the last trackpad event before an overscroll springs
/// back (ms).
pub const SETTLE_MS: f64 = 110.0;
/// How long a finger may rest before lifting and still flick (ms).
const FLICK_REST_MS: f64 = 60.0;
/// Farthest a view rubber-bands past an end (px).
pub const OVER_MAX: f32 = 64.0;
/// Share of the fingers' travel past an end the view follows.
pub const RESIST: f32 = 0.38;
/// How many times its horizontal travel the vertical travel of a wheel tick or
/// a trackpad gesture must exceed to scroll a strip sideways in its place
/// ([`wheel_sideways`]).
const STEEP: f32 = 3.0;
/// Travel after which a trackpad gesture over a strip chooses its axis (px):
/// enough to outweigh the drift an upright swipe starts with.
const CHOOSE: f32 = 6.0;

/// The overscroll after a scroll `delta` (px, positive scrolls toward the
/// end) lands past an end with `over` px already stretched: the view
/// follows [`RESIST`] of it against the delta, within ±[`OVER_MAX`].
#[must_use]
pub fn rubber(over: f32, delta: f32) -> f32 {
	delta.mul_add(-RESIST, over).clamp(-OVER_MAX, OVER_MAX)
}

/// A view's rubber band past its ends: how far it is stretched and whether
/// the scroll gesture's momentum may still stretch it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Band {
	/// The stretch (px, the content's `translateY`).
	pub over: f32,
	/// The band sprang back during this gesture: its momentum, which AppKit
	/// keeps sending in ever smaller steps long after the fingers lifted,
	/// no longer stretches it.
	spent:    bool,
}

/// What a view does with its rubber band after [`Band::pull`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pull {
	/// Nothing changed.
	Keep,
	/// The fingers (or a wheel without phases) stretched the band to
	/// [`Band::over`]: show it and spring back [`SETTLE_MS`] after this step.
	Stretch,
	/// Momentum stretched the band to [`Band::over`]: show it and spring back
	/// [`SETTLE_MS`] after the momentum first stretched it (a spring back
	/// already scheduled stands).
	Coast,
	/// The fingers lifted off a stretched band: spring back now.
	Release,
}

impl Band {
	/// Follows a precise scroll step of `delta` px (positive toward the end)
	/// with gesture `phase` and `momentum` phase; `past` is whether the view
	/// had nothing left to scroll that way, so the travel goes to the band.
	pub fn pull(
		&mut self,
		delta: f32,
		past: bool,
		phase: ScrollPhase,
		momentum: ScrollPhase,
	) -> Pull {
		let coasting = momentum != ScrollPhase::None;
		if phase == ScrollPhase::Began || (phase == ScrollPhase::None && !coasting) {
			self.spent = false;
		}
		if !coasting && matches!(phase, ScrollPhase::Ended | ScrollPhase::Canceled) {
			if self.over == 0.0 {
				return Pull::Keep;
			}
			self.release();
			return Pull::Release;
		}
		if !past || delta == 0.0 || (coasting && self.spent) {
			return Pull::Keep;
		}
		self.over = rubber(self.over, delta);
		if coasting { Pull::Coast } else { Pull::Stretch }
	}

	/// The band springs back to rest; the rest of the gesture's momentum
	/// leaves it there.
	pub const fn release(&mut self) {
		self.over = 0.0;
		self.spent = true;
	}
}

/// A finger on a view that scrolls itself: its travel past the document's
/// touch slop scrolls the view (a pan, never a selection), and a lift while
/// it still moves flicks ([`Pan::lift`]).
#[derive(Clone, Copy, Debug)]
pub struct Pan {
	/// Where it touched down (viewport px).
	start:  Vec2,
	/// Where it last was (viewport px).
	at:     Vec2,
	/// It moved past the slop: a pan, not a tap.
	panned: bool,
	/// When it last moved (document ms).
	last:   f64,
	/// Its velocity (px per ms, scroll-delta convention), smoothed over its
	/// moves.
	speed:  DVec2,
}

impl Pan {
	/// A finger touching down at viewport (`x`, `y`) at `time` (ms).
	#[must_use]
	pub const fn new(x: f32, y: f32, time: f64) -> Self {
		Self {
			start:  Vec2::new(x, y),
			at:     Vec2::new(x, y),
			panned: false,
			last:   time,
			speed:  DVec2::ZERO,
		}
	}

	/// The finger moved to (`x`, `y`) at `time`: the scroll travel since its
	/// last move (px per axis, positive toward the end) once it panned past
	/// `doc`'s touch slop, `None` while it may still tap.
	pub fn to(&mut self, doc: &Document, x: f32, y: f32, time: f64) -> Option<DVec2> {
		let at = Vec2::new(x, y);
		let delta = DVec2::from(self.at - at);
		self.at = at;
		let dt = time - self.last;
		if dt > 0.0 {
			self.speed = self.speed.mul_add(DVec2::splat(0.4), delta / dt * 0.6);
			self.last = time;
		}
		let slop = doc.host_config().tuning.touch_slop;
		self.panned |= at.distance(self.start) > slop;
		self.panned.then_some(delta)
	}

	/// The finger lifted at `time`: the flick it leaves on `doc`'s clock
	/// when it panned and still moved faster than `doc`'s
	/// [`InputTuning::fling_min`](stencil_ui::InputTuning::fling_min).
	#[must_use]
	pub fn lift(&self, doc: &Document, time: f64) -> Option<Flick> {
		let tuning = &doc.host_config().tuning;
		let fast = self.speed.length() >= f64::from(tuning.fling_min);
		(self.panned && fast && time - self.last <= FLICK_REST_MS).then_some(Flick {
			speed: self.speed,
			last:  doc.now,
			decay: f64::from(tuning.fling_decay),
			stop:  f64::from(tuning.fling_stop),
		})
	}
}

/// A finger's flick coasting on after it lifted ([`Pan::lift`]).
///
/// It slows by the document's
/// [`InputTuning::fling_decay`](stencil_ui::InputTuning::fling_decay) per ms
/// as a scroll container's momentum does, until slower than its
/// [`InputTuning::fling_stop`](stencil_ui::InputTuning::fling_stop) (both as
/// at the lift); the view also stops it at an end, a press or the wheel.
#[derive(Clone, Copy, Debug)]
pub struct Flick {
	/// Velocity (px per ms, scroll-delta convention).
	speed: DVec2,
	/// When it last stepped (document ms).
	last:  f64,
	/// Velocity factor per ms.
	decay: f64,
	/// Speed (px per ms) at which it stops.
	stop:  f64,
}

impl Flick {
	/// Steps to `now`: the travel its decaying velocity covers since the last
	/// step (px per axis, positive toward the end), and whether it goes on.
	pub fn step(&mut self, now: f64) -> (DVec2, bool) {
		let dt = (now - self.last).max(0.0);
		self.last = now;
		let rate = self.decay;
		// Exponential decay: the distance is the velocity's integral over `dt`.
		let decay = rate.powf(dt);
		let travel = self.speed * ((1.0 - decay) / -rate.ln());
		self.speed *= decay;
		(travel, self.speed.length() >= self.stop)
	}
}

/// Whether views of `doc` rubber-band past their ends: the document allows
/// it ([`HostPrefs::rubber_band`](stencil_ui::HostPrefs::rubber_band)).
#[must_use]
pub const fn bounces(doc: &Document) -> bool {
	doc.host_config().prefs.rubber_band
}

/// Whether `travel` scrolls a strip by its vertical part ([`STEEP`]).
fn upright(travel: Vec2) -> bool {
	travel.y.abs() > STEEP * travel.x.abs()
}

/// The part of `travel` along the chosen axis.
const fn along(travel: Vec2, upright: bool) -> f32 {
	if upright { travel.y } else { travel.x }
}

/// A trackpad gesture over a strip, which scrolls it along one axis.
#[derive(Clone, Copy)]
enum Gesture {
	/// Its travel so far, held back until it reaches [`CHOOSE`].
	Held(Vec2),
	/// The axis it chose, for good: whether [`upright`].
	Chosen(bool),
}

impl Default for Gesture {
	fn default() -> Self {
		Self::Held(Vec2::ZERO)
	}
}

impl Gesture {
	/// The strip's horizontal travel for a step by `delta`; the step that
	/// chooses the axis brings what was held back along it.
	fn step(&mut self, delta: Vec2) -> f32 {
		match *self {
			Self::Chosen(upright) => along(delta, upright),
			Self::Held(held) => {
				let travel = held + delta;
				if travel.length() < CHOOSE {
					*self = Self::Held(travel);
					return 0.0;
				}
				let upright = upright(travel);
				*self = Self::Chosen(upright);
				along(travel, upright)
			},
		}
	}

	/// The strip's horizontal travel still held back when the gesture ends.
	fn rest(self) -> f32 {
		match self {
			Self::Held(held) => along(held, upright(held)),
			Self::Chosen(_) => 0.0,
		}
	}
}

/// Lets a wheel over `strip` scroll it sideways with vertical travel too, as
/// browsers' tab strips do.
///
/// Only while the strip's content overflows it and `enabled` holds. A mouse
/// wheel's tick scrolls by its horizontal travel, or by its vertical travel
/// where that is more than [`STEEP`] times as far. A trackpad gesture chooses
/// between them once, after [`CHOOSE`] px, and keeps to that axis through its
/// momentum, so the other axis never pulls the strip back; one that ends
/// sooner scrolls nothing. Steps without phases may be a mouse's slow notches
/// (a browser reports them so): a pause ends their gesture and scrolls by
/// what it held back.
pub fn wheel_sideways(
	doc: &mut Document,
	strip: NodeId,
	enabled: impl Fn(&Document, NodeId) -> bool + 'static,
) {
	let gesture = Rc::new(Cell::new(Gesture::default()));
	let pause = Cell::new(None);
	doc.on_event(strip, EventKind::Wheel, move |doc, ev| {
		if !ev.precise || ev.phase == ScrollPhase::Began {
			gesture.take();
		}
		if !doc.user_scrollable(strip)[0] || !enabled(doc, strip) {
			return;
		}
		if !ev.precise {
			ev.delta = Vec2::new(along(ev.delta, upright(ev.delta)), 0.0);
			return;
		}
		let mut now = gesture.get();
		ev.delta = Vec2::new(now.step(ev.delta), 0.0);
		gesture.set(now);
		if let Some(timer) = pause.take() {
			doc.cancel_timer_for(strip, timer);
		}
		if ev.phase == ScrollPhase::None && ev.momentum == ScrollPhase::None {
			let gesture = Rc::clone(&gesture);
			let fast = if ev.mods.alt {
				doc.host_config().tuning.fast_wheel
			} else {
				1.0
			};
			pause.set(Some(doc.after_for(strip, SETTLE_MS, move |doc| {
				let by = gesture.take().rest() * fast;
				if by != 0.0 {
					let at = doc.node(strip).scroll;
					doc.scroll_to(strip, at.x + by, at.y, ScrollBehavior::Instant);
				}
			})));
		}
	});
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The strip's travel for each step of one gesture.
	fn travel(steps: &[(f32, f32)]) -> Vec<f32> {
		let mut gesture = Gesture::default();
		steps
			.iter()
			.map(|&(x, y)| gesture.step(Vec2::new(x, y)))
			.collect()
	}

	#[test]
	fn steps_around_the_steep_ratio_never_pull_a_strip_back() {
		let steps = [(4.0, -10.0), (3.0, -10.0)].repeat(3);
		assert_eq!(travel(&steps), [4.0, 3.0, 4.0, 3.0, 4.0, 3.0]);
		let slow = [(1.0, -1.0), (0.0, -1.0)].repeat(4);
		assert_eq!(travel(&slow), [0.0, 0.0, 0.0, 0.0, 0.0, 3.0, 1.0, 0.0]);
	}

	#[test]
	fn an_upright_gesture_keeps_its_pace_through_sideways_drift() {
		let steps = [(1.0, 2.0), (1.0, 3.0), (0.0, 12.0), (-2.0, 1.0), (3.0, 0.0), (1.0, 20.0)];
		assert_eq!(travel(&steps), [0.0, 0.0, 17.0, 1.0, 0.0, 20.0]);
		let hook = [(2.0, 2.0), (1.0, 1.0), (0.0, 12.0), (0.0, 20.0)];
		assert_eq!(travel(&hook), [0.0, 0.0, 15.0, 20.0]);
	}

	#[test]
	fn a_gesture_that_turns_midway_keeps_its_first_axis() {
		assert_eq!(travel(&[(0.0, 20.0), (25.0, 10.0), (30.0, 0.0)]), [20.0, 10.0, 0.0]);
		assert_eq!(travel(&[(40.0, -40.0), (4.0, -40.0), (0.0, -30.0)]), [40.0, 4.0, 0.0]);
	}

	#[test]
	fn rubber_band_resists_and_saturates() {
		assert!((rubber(0.0, 10.0) + 3.8).abs() < 1e-5);
		assert!((rubber(-3.8, -10.0)).abs() < 1e-5);
		assert_eq!(rubber(0.0, 1e6), -OVER_MAX);
		assert_eq!(rubber(0.0, -1e6), OVER_MAX);
	}

	/// AppKit's momentum after a lift: a geometric decay that keeps sending
	/// sub-pixel steps for seconds.
	fn coast(band: &mut Band, from: f32) -> Vec<Pull> {
		let mut steps = vec![band.pull(0.0, true, ScrollPhase::None, ScrollPhase::Began)];
		let decay = std::iter::successors(Some(from), |d| Some(d * 0.95)).take_while(|&d| d > 0.01);
		for d in decay {
			steps.push(band.pull(d, true, ScrollPhase::None, ScrollPhase::Changed));
		}
		steps.push(band.pull(0.0, true, ScrollPhase::None, ScrollPhase::Ended));
		steps
	}

	#[test]
	fn lifting_off_a_stretch_springs_back_and_momentum_leaves_it_at_rest() {
		let mut band = Band::default();
		assert_eq!(band.pull(0.0, false, ScrollPhase::Began, ScrollPhase::None), Pull::Keep);
		assert_eq!(band.pull(20.0, true, ScrollPhase::Changed, ScrollPhase::None), Pull::Stretch);
		assert!(band.over < 0.0);
		assert_eq!(band.pull(0.0, true, ScrollPhase::Ended, ScrollPhase::None), Pull::Release);
		assert_eq!(band.over, 0.0);
		assert!(coast(&mut band, 30.0).iter().all(|&p| p == Pull::Keep));
		assert_eq!(band.over, 0.0);
	}

	#[test]
	fn momentum_into_an_end_bounces_once() {
		let mut band = Band::default();
		band.pull(0.0, false, ScrollPhase::Began, ScrollPhase::None);
		band.pull(0.0, false, ScrollPhase::Ended, ScrollPhase::None);
		let mut steps = vec![band.pull(0.0, true, ScrollPhase::None, ScrollPhase::Began)];
		steps.push(band.pull(8.0, true, ScrollPhase::None, ScrollPhase::Changed));
		steps.push(band.pull(6.0, true, ScrollPhase::None, ScrollPhase::Changed));
		assert_eq!(steps, [Pull::Keep, Pull::Coast, Pull::Coast]);
		// The view springs back SETTLE_MS after the first Coast, whatever
		// still trickles in.
		band.release();
		assert!(coast(&mut band, 4.0).iter().all(|&p| p == Pull::Keep));
		assert_eq!(band.over, 0.0);
		// The next gesture stretches again.
		band.pull(0.0, false, ScrollPhase::Began, ScrollPhase::None);
		assert_eq!(band.pull(5.0, true, ScrollPhase::Changed, ScrollPhase::None), Pull::Stretch);
	}

	#[test]
	fn wheels_without_phases_stretch_after_a_spring_back() {
		let mut band = Band::default();
		assert_eq!(band.pull(5.0, true, ScrollPhase::None, ScrollPhase::None), Pull::Stretch);
		band.release();
		assert_eq!(band.pull(5.0, true, ScrollPhase::None, ScrollPhase::None), Pull::Stretch);
	}
}
