//! A tall omp ask stays inside its pane. In a pane shorter than the window
//! (the lower half of a split) the ask used to grow to the window's 60vh cap
//! and run off the pane's top, its tabs and question out of sight; now the
//! dock never outgrows the pane, the ask's options (and its Review tab's
//! answers) scroll, and its actions stay at its foot.
//!
//! Headless: omp's three-question ask (`omp-panel-ask-multi.jsonl`) in the
//! lower pane of a 760×600 window split down, then an ask whose question
//! runs to several paragraphs (`omp-panel-ask-tall.jsonl`), which used to
//! push Submit and Skip off the ask's foot, in the composer's place: the
//! question scrolls instead, and the composer's model and effort chips, which
//! went with the composer, stay in sight in the ask's footer.
//!
//! An ask written as an HTML form (`omp-panel-ask-form.jsonl`: six tabs,
//! sentence-long question labels) keeps what the user is on in sight: the
//! form scrolls to the text field it focuses, which used to stay below the
//! fold, the tab strip scrolls to the active tab, which used to stay clipped
//! past the strip's end, and Review's answers keep their room, which the
//! labels used to take whole.

use stencil_harness::{Session, Viewport};
use stencil_math::DRect;
use stencil_window::Json;
use tern::view::Tern;

use crate::checkout;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

/// The box (`[left, top, width, height]`, px) of every element `selector`
/// matches.
fn rects(session: &mut Session<Tern>, selector: &str) -> Vec<DRect> {
	let dump = run(session, &format!("dump {selector}")).expect("dump");
	let rects: Vec<DRect> = dump["elements"]
		.as_array()
		.into_iter()
		.flatten()
		.filter_map(|e| {
			let rect = &e["rect"];
			Some(DRect::new(
				rect[0].as_f64()?,
				rect[1].as_f64()?,
				rect[2].as_f64()?,
				rect[3].as_f64()?,
			))
		})
		.collect();
	assert!(!rects.is_empty(), "no {selector} box: {dump}");
	rects
}

/// The top and bottom (px) of every element `selector` matches.
fn spans(session: &mut Session<Tern>, selector: &str) -> Vec<(f64, f64)> {
	rects(session, selector)
		.into_iter()
		.map(|r| (r.y, r.y + r.h))
		.collect()
}

/// A headless 760×600 Tern named `name`.
fn boot(name: &str) -> Session<Tern> {
	let args = vec![String::from("--dir"), std::env::temp_dir().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 760.0, height: 600.0, scale: 1.0 };
	session
		.open(name, std::env::temp_dir().join(format!("stencil-{name}")), viewport, false, "")
		.expect("tern boots");
	session
}

/// The control line that plays recording `fixture` (of `goldens/fixtures`)
/// up to frame `until`.
fn play(fixture: &str, until: u32) -> String {
	let path = checkout::crate_dir().join("goldens/fixtures").join(fixture);
	format!("surface-play {:?} until {until}", path.display().to_string())
}

/// The control line that plays recording `fixture` on from after frame
/// `from` up to frame `until`, in the pane already playing it.
fn resume(fixture: &str, from: u32, until: u32) -> String {
	let path = checkout::crate_dir().join("goldens/fixtures").join(fixture);
	format!("surface-play {:?} from {from} until {until}", path.display().to_string())
}

/// Asserts the ask lies inside the lower pane with its actions at its foot.
fn assert_inside(session: &mut Session<Tern>, tab: &str) {
	const ASK: &str = ".sf-col[data-role='omp.editor.ask']";
	let pane = spans(session, ".tv")
		.into_iter()
		.max_by(|a, b| a.0.total_cmp(&b.0))
		.expect("the lower pane");
	let ask = spans(session, ASK)[0];
	let actions = spans(session, &format!("{ASK} > [data-role='omp.actions']"))[0];
	assert!(
		ask.0 >= pane.0 && ask.1 <= pane.1 + 0.5,
		"{tab}: the ask spans {ask:?}, outside its pane at {pane:?}"
	);
	assert!(
		actions.1 <= ask.1 + 0.5,
		"{tab}: the ask's actions end at {}, below the ask's foot at {}",
		actions.1,
		ask.1
	);
}

#[test]
fn long_permission_choices_keep_the_enter_default_in_view() {
	const SHEET: &str = "[data-role='omp.overlay.permission']";
	let mut session = boot("dock-permission");
	for line in ["ready", &play("acp-permission.jsonl", 1), "wait 500"] {
		run(&mut session, line);
	}
	for (width, style) in [(760, "Reader"), (420, "Console")] {
		run(&mut session, &format!("size {width} 600"));
		run(&mut session, &format!("palette \"Chat style: {style}\""));
		run(&mut session, "key Enter");
		run(&mut session, "wait 500");
		let sheet = rects(&mut session, SHEET)[0];
		assert!(sheet.x >= 0.0 && sheet.x + sheet.w <= f64::from(width), "{style}: {sheet:?}");
		let buttons = format!("{SHEET} [data-role='omp.btn']");
		let options = rects(&mut session, &buttons);
		let labels = rects(&mut session, &format!("{buttons} > .sf-text"));
		let primary = rects(&mut session, &format!("{buttons}[data-tone='accent']"))[0];
		assert_eq!(options.len(), 3);
		assert_eq!(labels.len(), options.len());
		assert_eq!(primary, options[2]);
		for pair in options.windows(2) {
			let [a, b] = [pair[0], pair[1]];
			assert!(a.x + a.w <= b.x || a.y + a.h <= b.y, "{style}: {a:?} overlaps {b:?}");
		}
		for (button, label) in options.iter().zip(labels) {
			for (outer, inner) in [(sheet, *button), (*button, label)] {
				assert!(
					inner.w > 0.0
						&& inner.h > 0.0
						&& inner.x >= outer.x - 0.5
						&& inner.y >= outer.y - 0.5
						&& inner.x + inner.w <= outer.x + outer.w + 0.5
						&& inner.y + inner.h <= outer.y + outer.h + 0.5,
					"{width}px: {inner:?} outside {outer:?}"
				);
			}
		}
	}
}

#[test]
fn a_tall_ask_stays_inside_a_split_pane() {
	const FIXTURE: &str = "omp-panel-ask-multi.jsonl";
	let mut session = boot("dock-ask");

	for line in ["ready", "split down", &play(FIXTURE, 8), "wait 500"] {
		run(&mut session, line);
	}
	assert_inside(&mut session, "the Tests question");

	for line in [&play(FIXTURE, 9), "wait 500"] {
		run(&mut session, line);
	}
	assert_inside(&mut session, "Review");

	// The composer, its bar, then an ask with a long question in its place,
	// in a fresh window.
	const TALL: &str = "omp-panel-ask-tall.jsonl";
	const ASK: &str = ".sf-col[data-role='omp.editor.ask']";
	drop(session);
	let mut session = boot("dock-ask-tall");
	for line in ["ready", "split down", &play(TALL, 1), "wait 500", &resume(TALL, 1, 2), "wait 500"]
	{
		run(&mut session, line);
	}
	assert_inside(&mut session, "a long question");
	let ask = spans(&mut session, ASK)[0];
	let question = spans(&mut session, &format!("{ASK} > [data-role='omp.ask.question']"))[0];
	assert!(
		question.1 - question.0 >= 20.0 && question.0 >= ask.0,
		"the question spans {question:?} in an ask at {ask:?}"
	);
	const FOOT: &str = "> [data-role='omp.actions']";
	let actions = spans(&mut session, &format!("{ASK} {FOOT}"))[0];
	let model = rects(&mut session, &format!("{ASK} {FOOT} > .sf-ask-bar .sf-ask-model"))[0];
	let (top, width, height) = (model.y, model.w, model.h);
	assert!(
		width > 0.0 && height > 0.0 && top >= actions.0 && top + height <= actions.1 + 0.5,
		"the model chip is {width}×{height} at {top}, outside the ask's actions at {actions:?}"
	);
}

#[test]
fn a_form_ask_keeps_what_the_user_is_on_in_sight() {
	const FIXTURE: &str = "omp-panel-ask-form.jsonl";
	const FORM: &str = ".sf-col[data-role='omp.editor.ask'] > .sf-list";
	const TABS: &str = ".sf-tabs[data-role='omp.ask.questions']";
	const ANSWERS: &str = ".sf-kv[data-role='omp.ask.answers']";
	let mut session = boot("dock-ask-form");

	// The form opens with the caret in its text field, under more context
	// than the ask's height shows.
	for line in ["ready", &play(FIXTURE, 1), "wait 500"] {
		run(&mut session, line);
	}
	let view = spans(&mut session, FORM)[0];
	let field = spans(&mut session, &format!("{FORM} .sf-editor"))[0];
	assert!(
		field.0 >= view.0 && field.1 <= view.1 + 0.5,
		"the focused field spans {field:?}, outside the form's view at {view:?}"
	);

	// The fifth question's tab lies past the strip's width.
	for line in [&play(FIXTURE, 9), "wait 500"] {
		run(&mut session, line);
	}
	let strip = rects(&mut session, TABS)[0];
	let (left, width) = (strip.x, strip.w);
	let active = rects(&mut session, &format!("{TABS} > .sf-tab.on"))[0];
	let (tab, tab_width) = (active.x, active.w);
	assert!(
		tab >= left && tab + tab_width <= left + width + 0.5,
		"the active tab spans {tab}..{}, outside its strip at {left}..{}",
		tab + tab_width,
		left + width
	);

	for line in [&play(FIXTURE, 10), "wait 500"] {
		run(&mut session, line);
	}
	let room = rects(&mut session, ANSWERS)[0].w;
	for r in rects(&mut session, &format!("{ANSWERS} .sf-kv-v")) {
		let answer = r.w;
		assert!(answer >= room / 2.0, "an answer is {answer} px wide in a review {room} px wide");
	}
}
