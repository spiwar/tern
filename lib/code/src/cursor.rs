//! The host's [`CursorStyle`] applied to painted editor carets.
//!
//! Shared by the code view and Markdown editor: the box a shape takes of a
//! caret's cell ([`shaped`]), its corners ([`radii`]), how opaque it fills it
//! ([`fill_alpha`]) and how far its blink has hidden it ([`blink`]). Glides,
//! trails and pulses are `stencil_kit::caret`'s [`stencil_kit::caret::Motion`],
//! kept by each view for its primary caret.

use stencil_kit::caret::{CaretShape, CursorStyle};
use stencil_ui::{
	CARET_BLINK_TIMEOUT_MS,
	gfx::{self, Rect},
};

/// A bar's width and an underline's height (px).
pub const THIN: f32 = 2.0;
/// Caret blink half-period (ms), the terminal's.
pub const BLINK_MS: f64 = 530.0;
/// How long a smooth blink fades the caret out (ms), the terminal's.
const FADE_OUT_MS: f64 = 250.0;
/// How long a smooth blink fades it back in (ms), the terminal's.
const FADE_IN_MS: f64 = 100.0;
/// The steps a smooth blink's fade out takes (about 30 a second, not the
/// display's rate), the terminal's (`termview.css` `tv-cursor-out … steps(8)`).
const FADE_OUT_STEPS: f64 = 8.0;
/// The steps its fade in takes, the terminal's (`tv-cursor-in … steps(3)`).
const FADE_IN_STEPS: f64 = 3.0;
/// A block's opacity: the character under it shows through.
const BLOCK_ALPHA: f32 = 0.5;

/// The box a caret of `shape` takes of `cell`.
///
/// The cell is the character after the caret, at its left edge. This uses the
/// editors' own [`THIN`] beam centered on that edge
/// for `None` and [`CaretShape::Bar`], the whole cell for a block, a
/// [`THIN`] line along its bottom for an underline.
pub fn shaped(shape: Option<CaretShape>, cell: Rect) -> Rect {
	match shape {
		None | Some(CaretShape::Bar) => Rect::new(cell.x - THIN * 0.5, cell.y, THIN, cell.h),
		Some(shape) => shape.of(cell, THIN),
	}
}

/// The corners of a caret of `shape` filling box `b`: the editors' own
/// beam's barely rounded ones for `None`, else the shape's.
pub fn radii(shape: Option<CaretShape>, b: Rect) -> gfx::Radii {
	shape.map_or_else(|| gfx::Radii::all(1.0), |s| s.radii(b))
}

/// Fill opacity after focus and blink are applied. An unfocused block
/// keeps its outline (`None`); an unfocused thin caret stays dimly filled
/// like the terminal's bar and underline.
pub fn fill_alpha(shape: Option<CaretShape>, focused: bool, blink: f32) -> Option<f32> {
	match (focused, shape.is_some_and(CaretShape::covers)) {
		(true, false) => Some(1.0 - blink),
		(true, true) => Some((1.0 - blink) * BLOCK_ALPHA),
		(false, false) => Some(0.4),
		(false, true) => None,
	}
}

/// The caret's blink visibility and next change at `now`.
///
/// Visibility is 0 when shown and 1 when hidden; the blink started at `epoch`.
/// The next change is the next ~30 Hz step while a smooth blink fades, or
/// `None` once it holds. Idle
/// [`CARET_BLINK_TIMEOUT_MS`] past `epoch` no off phase starts: it holds
/// shown. It shows steady unless `live` (focused) and `style` blinks;
/// switching, it is shown for a phase, hidden
/// for the next; fading, each off phase fades it out and each later on
/// phase back in, as the terminal's cursor does.
pub fn blink(style: CursorStyle, live: bool, epoch: f64, now: f64) -> (f32, Option<f64>) {
	if !live || !style.blink {
		return (0.0, None);
	}
	// Idle this long, no off phase starts: the caret holds on until the next
	// input.
	let stop = epoch + CARET_BLINK_TIMEOUT_MS;
	let phases = ((now - epoch).max(0.0) / BLINK_MS).floor();
	let start = phases.mul_add(BLINK_MS, epoch);
	let end = start + BLINK_MS;
	let odd = phases as u64 % 2 == 1;
	let off = odd && start < stop;
	// It next changes at the phase's end while it blinks: back on after an off
	// phase, off when the next phase starts before the stop.
	let next = (off || end < stop).then_some(end);
	if !style.smooth_blink {
		return (if off { 1.0 } else { 0.0 }, next);
	}
	// An off phase fades out, the on phase after it back in; right after a
	// keystroke (phase 0) and once it stopped the caret is simply shown.
	let (ramp, steps) = if off {
		(FADE_OUT_MS, FADE_OUT_STEPS)
	} else if !odd && phases > 0.0 && start - BLINK_MS < stop {
		(FADE_IN_MS, FADE_IN_STEPS)
	} else {
		return (0.0, next);
	};
	let step = ramp / steps;
	let k = ((now - start).max(0.0) / step).floor().min(steps);
	let t = k / steps;
	let eased = t * t * 2.0f64.mul_add(-t, 3.0);
	let hidden = if off { eased } else { 1.0 - eased };
	(
		hidden as f32,
		if k < steps {
			Some(k.mul_add(step, start) + step)
		} else {
			next
		},
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn blinks_stop_holding_shown_once_idle_past_the_timeout() {
		let plain = CursorStyle::PLAIN;
		let t = CARET_BLINK_TIMEOUT_MS;
		// Phase 17 (9010 ms) is the last off phase to start before the stop;
		// phase 18 turns it on for good.
		assert_eq!(blink(plain, true, 0.0, 17.0 * BLINK_MS + 10.0), (1.0, Some(18.0 * BLINK_MS)));
		assert_eq!(blink(plain, true, 0.0, 18.0 * BLINK_MS + 10.0), (0.0, None));
		assert_eq!(
			blink(plain, true, 0.0, 19.0 * BLINK_MS + 10.0),
			(0.0, None),
			"no off phase past it"
		);
		assert_eq!(
			blink(plain, true, 5000.0, 5000.0 + t + 3.0 * BLINK_MS),
			(0.0, None),
			"from the epoch"
		);
		let fade = CursorStyle { smooth_blink: true, ..plain };
		let (hidden, wake) = blink(fade, true, 0.0, 18.0 * BLINK_MS + 40.0);
		assert!(hidden > 0.0 && wake.is_some(), "the last fade in still steps");
		assert_eq!(blink(fade, true, 0.0, 18.0 * BLINK_MS + 200.0), (0.0, None));
		assert_eq!(blink(fade, true, 0.0, 3_600_000.0), (0.0, None));
	}

	#[test]
	fn a_fade_steps_about_thirty_times_a_second() {
		let fade = CursorStyle { smooth_blink: true, ..CursorStyle::PLAIN };
		let mut at = BLINK_MS;
		let mut wakes = Vec::new();
		while let (_, Some(wake)) = blink(fade, true, 0.0, at) {
			if wake > BLINK_MS + FADE_OUT_MS + 1e-6 {
				break;
			}
			wakes.push(wake);
			at = wake;
		}
		assert_eq!(wakes.len(), FADE_OUT_STEPS as usize, "{wakes:?}");
		assert!(wakes.windows(2).all(|w| w[1] - w[0] >= 30.0), "{wakes:?}");
	}

	#[test]
	fn shapes_take_the_cell_the_editor_bar_straddles_its_edge() {
		let cell = Rect::new(10.0, 20.0, 8.0, 16.0);
		assert_eq!(shaped(None, cell), Rect::new(9.0, 20.0, THIN, 16.0));
		assert_eq!(shaped(Some(CaretShape::Bar), cell), shaped(None, cell));
		assert_eq!(shaped(Some(CaretShape::Block), cell), cell);
		assert_eq!(shaped(Some(CaretShape::Underline), cell), Rect::new(10.0, 34.0, 8.0, THIN));
	}

	#[test]
	fn thin_carets_stay_visible_after_focus_leaves_during_a_blink() {
		for shape in [None, Some(CaretShape::Bar), Some(CaretShape::Underline)] {
			let focused = fill_alpha(shape, true, 0.0).unwrap();
			let unfocused = fill_alpha(shape, false, 1.0).unwrap();
			assert_eq!(fill_alpha(shape, true, 1.0), Some(0.0));
			assert!(0.0 < unfocused && unfocused < focused);
			assert_eq!(fill_alpha(shape, false, 0.0), Some(unfocused));
		}
		for shape in [Some(CaretShape::Block), Some(CaretShape::Soft)] {
			assert!(fill_alpha(shape, true, 0.0).is_some_and(|alpha| alpha > 0.0));
			assert_eq!(fill_alpha(shape, false, 0.0), None, "outline instead of fill");
		}
	}

	#[test]
	fn blinks_switch_or_fade_and_hold_steady_when_off_or_still() {
		let plain = CursorStyle::PLAIN;
		assert_eq!(blink(plain, true, 0.0, 100.0), (0.0, Some(BLINK_MS)));
		assert_eq!(blink(plain, true, 0.0, 600.0), (1.0, Some(2.0 * BLINK_MS)));
		assert_eq!(blink(plain, false, 0.0, 600.0), (0.0, None));
		let steady = CursorStyle { blink: false, ..plain };
		assert_eq!(blink(steady, true, 0.0, 600.0), (0.0, None));
		let fade = CursorStyle { smooth_blink: true, ..plain };
		let (mid, wake) = blink(fade, true, 0.0, BLINK_MS + FADE_OUT_MS * 0.5);
		let step = FADE_OUT_MS / FADE_OUT_STEPS;
		let next = BLINK_MS + 5.0 * step;
		assert!((mid - 0.5).abs() < 1e-6 && wake == Some(next), "{mid} {wake:?}");
		assert_eq!(blink(fade, true, 0.0, BLINK_MS + 300.0), (1.0, Some(2.0 * BLINK_MS)));
		assert_eq!(blink(fade, true, 0.0, 2.0 * BLINK_MS + 200.0), (0.0, Some(3.0 * BLINK_MS)));
		assert_eq!(blink(fade, true, 0.0, 10.0), (0.0, Some(BLINK_MS)));
	}
}
