//! The view against real surfaces: documents arrive as TSP bytes through a
//! `stencil-term` screen and are drawn into a `stencil-ui` document.

use std::{
	cell::{Cell, RefCell},
	fmt::Write as _,
	iter,
	rc::Rc,
};

use serde_json::{Value, json};
use stencil_markdown_view::{Answer, OnImage, Picture};
use stencil_math::{Size, Vec2};
use stencil_ui::{
	Document, EditCommand, HostText, InputEvent, Modifiers, NodeId, Pointer, PointerButton,
	PointerType, ScrollBehavior, ScrollPhase, SvgElement, Tag, TextPos,
	a11y::{
		self,
		accesskit::{Action, Role},
	},
	css::{self, FontFamily, GenericFamily, Keyword, Property},
	gfx,
};
use tern_surface::{
	Attachment, AttachmentKind, Chat, ChatWidth, Checkout, CommitCard, EditOp, EditSent, Edited,
	Env, Intro, MessageTimes, OMP_RICHTEXT_FLAVOR, Output, Place, Ran, RunId, Shell, Tags,
	kinds::editing::{EXPECT_MS, HOLD_MS},
	view::{DESIGN_FONT, TAB_WIDTH, View},
};

use crate::support::{Pane, apc, image_blob};

#[test]
fn phone_select_text_closes_on_the_first_outside_touch() {
	let mut pane = Pane::new();
	pane.phone = true;
	let root = pane.app.ui.root();
	pane.app.ui.add_class(root, "tn-phone");
	pane.main(&[json!({"id": "a", "k": "col", "p": {"role": "omp.assistant"}, "c": [
		{"id": "answer", "k": "md", "p": {"text": "Select these words"}},
	]})]);
	let at = pane.app.ui.rect(pane.el("answer").unwrap()).raw().center();
	pane.hold_at(at);
	pane.lift(at);
	pane.sync();
	pane.pass(600.0);
	let row = *all(&pane, ".sf-hold-row").last().expect("Select text…");
	let at = pane.app.ui.rect(row).raw().center();
	pane.tap_at(at);
	pane.sync();
	let text = all(&pane, ".sf-hold-text")[0];
	let at = pane.app.ui.rect(text).raw().center();
	pane.tap_at(at);
	assert_eq!(only_text(&pane, ".sf-hold-text"), "Select these words");
	let scrim = pane.app.ui.rect(all(&pane, ".sf-hold-scrim")[0]).raw();
	let outside = Vec2::new(scrim.x + 4.0, scrim.center().y);
	pane.touch_down(outside);
	assert!(all(&pane, ".sf-hold").is_empty());
	pane.lift(outside);
	assert!(pane.events().is_empty());
}

/// One document drawn by a wide and a narrow viewer: each wraps a row of `ch`
/// bases by its own width and cell size.
#[test]
fn ch_basis_wraps_by_each_viewers_width() {
	let row = json!({"id": "row", "k": "row", "p": {"wrap": true, "gap": "sm"}, "c": [
		{"id": "a", "k": "col", "p": {"basis": "60ch", "grow": 1}, "c": [
			{"id": "at", "k": "text", "p": {"text": "before ".repeat(40)}},
		]},
		{"id": "b", "k": "col", "p": {"basis": "60ch", "grow": 1}, "c": [
			{"id": "bt", "k": "text", "p": {"text": "after"}},
		]},
	]});
	let mut computer = Pane::new();
	computer.app.ui.set_viewport(1440.0, 900.0, 1.0);
	let mut phone = Pane::new();
	phone.app.ui.set_viewport(390.0, 844.0, 1.0);
	phone.cell = Size::new(7.0, 16.0);
	for pane in [&mut computer, &mut phone] {
		pane.main(std::slice::from_ref(&row));
	}
	let rects =
		|pane: &mut Pane| ["row", "a", "b"].map(|id| pane.app.ui.rect(pane.el(id).unwrap()).raw());

	let [row, a, b] = rects(&mut computer);
	assert!(b.x >= a.x + a.w, "side by side: {a:?} {b:?}");
	assert!((a.w - b.w).abs() < 1.0 && a.w >= 60.0 * 7.2, "equal columns: {a:?} {b:?}");
	assert!((b.x + b.w - row.x - row.w).abs() < 1.0, "the line is filled: {b:?} in {row:?}");

	let [row, a, b] = rects(&mut phone);
	assert!(b.y >= a.y + a.h, "stacked: {a:?} {b:?}");
	assert!(row.w < 60.0 * 7.0, "narrower than one basis: {row:?}");
	for item in [a, b] {
		assert!((item.w - row.w).abs() < 1.0, "as wide as there is room: {item:?} in {row:?}");
	}

	// The same viewer made wide unstacks without another frame from the program.
	phone.app.ui.set_viewport(1440.0, 900.0, 1.0);
	phone.sync();
	let [_, a, b] = rects(&mut phone);
	assert!(b.x >= a.x + a.w, "side by side again: {a:?} {b:?}");
}

#[test]
fn basis_takes_extents_and_ignores_the_rest() {
	let mut pane = Pane::new();
	let bases = [json!("20ch"), json!(0.5), json!("-20ch"), json!("20px"), json!(-0.5), Value::Null];
	let rows: Vec<Value> = bases
		.iter()
		.enumerate()
		.map(|(i, basis)| {
			json!({"id": format!("r{i}"), "k": "row", "c": [
				{"id": format!("n{i}"), "k": "text", "p": {"text": "x", "basis": basis}},
			]})
		})
		.collect();
	pane.main(&rows);
	let cell = pane.cell.w;
	let mut width = |id: String| pane.app.ui.rect(pane.el(&id).unwrap()).raw().w;
	assert!((width("n0".into()) - 20.0 * cell).abs() < 1.0);
	assert!((width("n1".into()) - width("r1".into()) / 2.0).abs() < 1.0);
	let own = width("n5".into());
	for (i, basis) in bases.iter().enumerate().take(5).skip(2) {
		assert_eq!(width(format!("n{i}")), own, "{basis} is ignored");
	}
}

#[test]
fn stylesheets_parse() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	for sheet in tern_surface::SHEETS {
		let (_, errors) = stencil_ui::css::parse_stylesheet(sheet.css, sheet.name);
		assert!(errors.is_empty(), "{}: {errors:?}", sheet.name);
	}
}

#[test]
fn reload_remounts_a_crashed_view_and_redraws_the_current_surface() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "before", "k": "text", "p": {"text": "original content"}})]);
	let original = pane.el("before").expect("surface drawn");
	pane.view.crash(&mut pane.app.ui, "test drawing failure");
	assert!(pane.app.ui.parent(original).is_none(), "failed DOM is discarded");
	assert_eq!(all(&pane, ".sf-crash").len(), 1);
	assert!(pane.view.tick(&mut pane.app.ui, 0.0).is_none(), "the game starts idle");

	// The program may update while its view is failed. Reload draws the
	// current document, not a saved copy of the content before the failure.
	pane.frame(json!([["set", "before", {"text": "updated while crashed"}]]));
	pane.sync();
	assert!(pane.el("before").is_none(), "the fault persists until Reload");
	let reload = all(&pane, ".sf-crash-reload")[0];
	pane.click(reload);
	assert!(pane.sync(), "Reload clears the fault and invalidates the old draw");
	assert!(all(&pane, ".sf-crash").is_empty());
	let redrawn = pane.el("before").expect("surface redrawn");
	assert_ne!(original, redrawn, "Reload mounts fresh nodes");
	assert_eq!(pane.app.ui.text_content(redrawn), "updated while crashed");

	pane.view.crash(&mut pane.app.ui, "another failure");
	assert_eq!(all(&pane, ".sf-crash").len(), 1, "a fresh view can fail again");
	assert!(
		pane
			.app
			.ui
			.text_content(all(&pane, ".sf-crash")[0])
			.contains("another failure")
	);
}

#[test]
fn a_text_change_patches_its_node_and_leaves_siblings_alone() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "a", "k": "text", "p": {"text": "first"}},
		{"id": "b", "k": "text", "p": {"text": "second"}},
	]}]]));
	assert!(pane.sync());
	let (a, b) = (pane.el("a").expect("a drawn"), pane.el("b").expect("b drawn"));
	assert!(!pane.sync(), "an unchanged document is not redrawn");
	pane.frame(json!([["text", "b", "append", " line"]]));
	assert!(pane.sync());
	assert_eq!(pane.el("a"), Some(a), "the untouched sibling keeps its element");
	assert_eq!(pane.el("b"), Some(b), "the changed node is patched, not rebuilt");
	assert_eq!(pane.app.ui.text_content(b), "second line");
	pane.frame(json!([["move", "b", "main", "a"], ["del", "a"]]));
	pane.sync();
	assert_eq!(pane.el("a"), None, "a deleted node's element goes");
	assert_eq!(pane.el("b"), Some(b));
}

#[test]
fn an_unchanged_child_list_repairs_out_of_slot_and_replaced_elements() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "box", "k": "col", "c": [
			{"id": "a", "k": "text", "p": {"text": "first"}},
			{"id": "b", "k": "text", "p": {"text": "second"}}
		]}
	]}]]));
	pane.sync();
	let slot = pane.el("box").expect("slot");
	let a = pane.el("a").expect("first child");
	let b = pane.el("b").expect("second child");
	pane.app.ui.lift(a);
	pane.frame(json!([["text", "b", "append", "!"]]));
	pane.sync();
	assert_eq!(pane.app.ui.children(slot), &[a, b]);

	pane.frame(json!([["del", "a"], ["add", "a", "box", "b", {"id":"a","k":"col"}]]));
	pane.sync();
	let replaced = pane.el("a").expect("replacement");
	assert_ne!(replaced, a);
	assert_eq!(pane.app.ui.children(slot), &[replaced, b]);
}

#[test]
fn a_long_card_releases_deleted_children_but_keeps_reordered_and_reparented_ones() {
	let mut pane = Pane::new();
	let kids: Vec<_> = (0..24)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": "line"}}))
		.collect();
	pane.main(&[json!({"id": "card", "k": "card", "c": kids}), json!({"id": "other", "k": "col"})]);
	let moved = pane.el("t6").expect("child moving out");
	let first = pane.el("t23").expect("child moving to front");
	let next = pane.el("t0").expect("previous first child");
	pane
		.frame(json!([["move", "t23", "card", "t0"], ["move", "t6", "other", null], ["del", "t7"],]));
	pane.sync();
	assert!(pane.el("t7").is_none());
	assert_eq!(pane.app.ui.parent(moved), pane.el("other"));
	let body = pane.app.ui.parent(next).expect("card body");
	assert!(
		pane
			.app
			.ui
			.children(body)
			.iter()
			.copied()
			.filter(|&el| el == first || el == next)
			.eq([first, next])
	);
}

#[test]
fn a_card_toggles_locally_and_tells_the_program() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "c", "k": "card", "p": {"head": "Tool", "collapsible": true, "collapsed": true, "key": "call-1"}, "c": [
			{"id": "body", "k": "text", "p": {"text": "output"}},
		]},
	]}]]));
	pane.sync();
	let card = pane.el("c").expect("card drawn");
	assert!(pane.app.ui.has_class(card, "collapsed"));
	let head = pane.app.ui.children(card)[0];
	pane.click(head);
	assert!(!pane.app.ui.has_class(card, "collapsed"));
	let out = pane.view.take();
	assert_eq!(out, [Output::Event(
		json!({"ev": "toggle", "id": "c", "key": "call-1", "collapsed": false, "sf": "s1"})
	)]);
	assert!(pane.sync(), "a local toggle reports a change");
	// A rebuild under a new id keeps the user's choice by key.
	pane.frame(json!([["del", "c"], ["add", "c2", "main", null,
		{"id": "c2", "k": "card", "p": {"head": "Tool", "collapsible": true, "collapsed": true, "key": "call-1"}}]]));
	pane.sync();
	let card = pane.el("c2").expect("rebuilt card");
	assert!(!pane.app.ui.has_class(card, "collapsed"));
	// The program mirrors the toggle, then collapses everything (Ctrl+O):
	// its word wins again.
	pane.frame(json!([["set", "c2", {"collapsed": false}]]));
	pane.sync();
	assert!(!pane.app.ui.has_class(card, "collapsed"));
	pane.frame(json!([["set", "c2", {"collapsed": true}]]));
	pane.sync();
	assert!(pane.app.ui.has_class(card, "collapsed"));
}

#[test]
fn equal_card_keys_under_different_parents_keep_separate_folds() {
	let mut pane = Pane::new();
	let card = |id: &str| {
		json!({"id": id, "k": "card",
			"p": {"key": "fold", "head": id, "collapsible": true, "collapsed": true}})
	};
	pane.main(&[
		json!({"id": "left", "k": "col", "c": [card("a")]}),
		json!({"id": "right", "k": "col", "c": [card("b")]}),
	]);
	let a = pane.el("a").expect("first card");
	let b = pane.el("b").expect("second card");
	assert!(pane.app.ui.has_class(a, "collapsed") && pane.app.ui.has_class(b, "collapsed"));
	pane.click(pane.app.ui.children(a)[0]);
	pane.sync();
	assert_eq!(pane.events(), [
		json!({"ev": "toggle", "id": "a", "key": "fold", "collapsed": false, "sf": "s1"})
	]);
	// Redraw the other card: it must not pick up the first card's local choice.
	pane.frame(json!([["set", "b", {"head": "Other card"}]]));
	pane.sync();
	assert!(!pane.app.ui.has_class(a, "collapsed"));
	assert!(pane.app.ui.has_class(b, "collapsed"));
	// New ids under the same respective parents keep independent choices.
	pane.frame(json!([["del", "a"], ["add", "a2", "left", null, card("a2")], ["del", "b"], [
		"add",
		"b2",
		"right",
		null,
		card("b2")
	],]));
	pane.sync();
	assert!(
		!pane
			.app
			.ui
			.has_class(pane.el("a2").expect("rebuilt first card"), "collapsed")
	);
	assert!(
		pane
			.app
			.ui
			.has_class(pane.el("b2").expect("rebuilt second card"), "collapsed")
	);
}

#[test]
fn a_live_thought_shows_whole_in_every_chat_style() {
	for chat in [Chat::Reader, Chat::Spine, Chat::Console] {
		let mut pane = Pane::new();
		pane.chat = chat;
		// One paragraph of twelve lines: a step of the rail, open as the newest.
		let text = "An opening line that must remain visible.\n".repeat(12);
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "thought", "k": "section", "p": {"role": "omp.thinking.live",
				"head": "Thinking…", "collapsible": true, "collapsed": false}, "c": [
				{"id": "reason", "k": "md", "p": {"text": text, "stream": true}},
			]},
		]}]]));
		pane.sync();
		let thought = pane.el("thought").expect("thought drawn");
		let reason = pane.el("reason").expect("reason drawn");
		let section = pane.app.ui.rect(thought).raw();
		let content = pane.app.ui.rect(reason).raw();
		assert!(content.h > 8.0 * pane.cell.h, "{chat:?}: the thought is long");
		assert!(
			content.y >= section.y && content.y + content.h <= section.y + section.h + 0.1,
			"{chat:?}: the whole streamed thought fits inside its section"
		);
	}
}

#[test]
fn a_thought_reads_shell_dollars_as_text_and_tex_apart_from_words_as_math() {
	let text = "($HOME), so a != b; R=$HOME is shared by $n$ users";
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "a", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "t", "k": "section", "p": {"role": "omp.thinking.live", "head": "Thinking…",
				"collapsible": true, "collapsed": false}, "c": [
				{"id": "reason", "k": "md", "p": {"text": text, "stream": true}},
			]},
			{"id": "answer", "k": "md", "p": {"text": text}},
		]},
	]}]]));
	pane.sync();
	let math = all(&pane, "[data-id='reason'] .math");
	assert_eq!(math, all(&pane, "[data-id='reason'] .math[data-tex='n']"), "only `$n$` typesets");
	assert_eq!(math.len(), 1);
	assert_eq!(
		all(&pane, "[data-id='answer'] .math"),
		all(&pane, "[data-id='answer'] .math[data-tex='n']"),
		"an answer reads pandoc's rules, the words between `$HOME` and `R=$` as text"
	);
	assert_eq!(all(&pane, "[data-id='answer'] .math").len(), 1);
}

#[test]
fn a_thought_counts_a_line_said_again_and_keeps_a_step_opened_by_a_click() {
	let mut pane = Pane::new();
	let still = "Still writing axis module...";
	let text = format!(
		"Next I'm laying out the module.\n\n{still}\n\n{still}\n\nStill writing axis module."
	);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "t", "k": "section", "p": {"role": "omp.thinking", "head": "Thought for 4s",
			"collapsible": true, "collapsed": false}, "c": [
			{"id": "reason", "k": "md", "p": {"text": text}},
		]},
	]}]]));
	pane.sync();
	let steps = all(&pane, "[data-id='reason'] .sf-step");
	assert_eq!(steps.len(), 2, "the repeats are one step");
	assert_eq!(only_text(&pane, "[data-id='reason'] .sf-step-n"), "3");
	assert_eq!(
		only_text(&pane, "[data-id='reason'] .sf-step-open .sf-step-head p"),
		"Writing axis module...",
		"a step reads without its \"Still \""
	);
	let open = |pane: &Pane, step: NodeId| pane.app.ui.has_class(step, "sf-step-open");
	assert!(!open(&pane, steps[0]) && open(&pane, steps[1]), "only the newest is open");
	pane.click(pane.child(steps[0], "sf-step-head"));
	pane.sync();
	assert!(open(&pane, steps[0]), "a click opens a folded step");
	// A newer step folds the one before it, not the one the user opened.
	pane.frame(
		json!([["set", "reason", {"text": format!("{text}\n\nStill writing the view logic.")}]]),
	);
	pane.sync();
	let steps = all(&pane, "[data-id='reason'] .sf-step");
	assert_eq!(steps.len(), 3);
	assert_eq!(steps.iter().map(|&s| open(&pane, s)).collect::<Vec<_>>(), [true, false, true]);
}

#[test]
fn a_streaming_thought_keeps_its_steps_open_so_it_never_shrinks_until_it_ends() {
	let mut pane = Pane::new();
	let long = "I'm checking how the rail folds an older step once a newer one lands. ".repeat(8);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "t", "k": "section", "p": {"role": "omp.thinking.live", "head": "Thinking…",
			"collapsible": true, "collapsed": false}, "c": [
			{"id": "reason", "k": "md", "p": {"text": long.trim_end(), "stream": true}},
		]},
	]}]]));
	pane.sync();
	let reason = pane.el("reason").expect("the thought draws");
	let before = pane.app.ui.rect(reason).raw().h;
	// A new step lands while the first, wrapped over several lines, is open.
	pane.frame(json!([["text", "reason", "append", "\n\nNow I'm reading"]]));
	pane.sync();
	let steps = all(&pane, "[data-id='reason'] .sf-step");
	assert_eq!(steps.len(), 2);
	let open = |pane: &Pane, step: NodeId| pane.app.ui.has_class(step, "sf-step-open");
	assert!(open(&pane, steps[0]), "the step it moved on from stays open while it streams");
	assert!(pane.app.ui.rect(reason).raw().h > before, "a streaming thought only grows");
	pane.frame(json!([["set", "reason", {"stream": null}]]));
	pane.sync();
	pane.pass(SETTLE_MS);
	assert!(!open(&pane, steps[0]) && open(&pane, steps[1]), "done, all but the newest fold");
}

#[test]
fn the_next_tool_or_reply_folds_a_thought_without_waiting_for_its_settle() {
	for (parent, next) in [
		("main", bash("next", "Check the output", "running")),
		("main", answer("next")),
		("r", json!({"id": "next", "k": "md", "p": {"text": "Here is the result.", "stream": true}})),
	] {
		let mut pane = Pane::new();
		pane.main(&[json!({"id": "r", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "t", "k": "section", "p": {"role": "omp.thinking.live",
				"head": "Thinking…", "collapsible": true, "collapsed": false}, "c": [
				{"id": "reason", "k": "md", "p": {"stream": true,
					"text": "**Checking the parser**\n\nLooking for the root cause.\n\n**Checking the fix**\n\nComparing the resulting output."}},
			]},
		]})]);
		pane.frame(json!([["set", "reason", {"stream": null}]]));
		pane.sync();
		assert_eq!(open_steps(&pane, &["reason"]), [true, true]);

		pane.frame(json!([["add", "next", parent, null, next]]));
		pane.sync();
		assert_eq!(open_steps(&pane, &["reason"]), [false, false], "{parent}");

		pane.pass(RAIL_MOTION_MS);
		let head = all(&pane, "[data-id='reason'] .sf-step-head")[1];
		pane.click(head);
		pane.sync();
		pane.pass(SETTLE_MS);
		assert_eq!(open_steps(&pane, &["reason"]), [false, true], "still opens by click");
	}
}

/// How long a finished thought keeps its steps open (`rail::SETTLE_MS`).
const SETTLE_MS: f64 = 800.0;
/// The work fold's motion, which a rail step's fold and opening take too.
const RAIL_MOTION_MS: f64 = 260.0;

/// A pane showing a thought whose two steps each wrap over several lines,
/// still streaming, with `lines` for Tern's "Thought lines".
fn two_step_thought(lines: u8) -> Pane {
	let mut pane = Pane::new();
	pane.thought_lines = lines;
	let long = "I'm checking how the rail folds an older step once a newer one lands. ".repeat(8);
	let next = "Now I'm reading the parser to see where a new step's line begins. ".repeat(8);
	let text = format!("{}\n\n{}", long.trim_end(), next.trim_end());
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "t", "k": "section", "p": {"role": "omp.thinking.live", "head": "Thinking…",
			"collapsible": true, "collapsed": false}, "c": [
			{"id": "reason", "k": "md", "p": {"text": text, "stream": true}},
		]},
	]}]]));
	pane.sync();
	pane
}

#[test]
fn a_finished_thought_keeps_its_steps_open_a_moment_before_they_fold() {
	let mut pane = two_step_thought(1);
	let steps = all(&pane, "[data-id='reason'] .sf-step");
	let open = |pane: &Pane, step: NodeId| pane.app.ui.has_class(step, "sf-step-open");
	pane.frame(json!([["set", "reason", {"stream": null}]]));
	pane.sync();
	assert!(open(&pane, steps[0]), "the stream's end folds nothing at once");
	assert!(pane.view.tick(&mut pane.app.ui, pane.now).is_some(), "the fold asks for a frame");
	pane.pass(SETTLE_MS - 100.0);
	assert!(open(&pane, steps[0]), "nor before the delay is over");
	pane.pass(100.0);
	assert!(!open(&pane, steps[0]) && open(&pane, steps[1]), "then all but the newest fold");
}

#[test]
fn a_folding_thought_step_eases_its_height_down() {
	let mut pane = two_step_thought(1);
	let step = all(&pane, "[data-id='reason'] .sf-step")[0];
	let opened = pane.app.ui.rect(step).raw().h;
	pane.frame(json!([["set", "reason", {"stream": null}]]));
	pane.sync();
	pane.pass(SETTLE_MS);
	pane.pass(RAIL_MOTION_MS / 2.0);
	let half = pane.app.ui.rect(step).raw().h;
	pane.pass(RAIL_MOTION_MS);
	let folded = pane.app.ui.rect(step).raw().h;
	assert!(folded < half && half < opened, "{opened} → {half} → {folded}");
	// A click on its head opens it again, easing up from the fold.
	let head = pane.child(step, "sf-step-head");
	pane.click(head);
	pane.sync();
	pane.pass(RAIL_MOTION_MS / 2.0);
	let half = pane.app.ui.rect(step).raw().h;
	pane.pass(RAIL_MOTION_MS);
	assert!(folded < half && half < pane.app.ui.rect(step).raw().h, "the opening eases too");
}

#[test]
fn a_folded_thought_step_shows_as_many_lines_as_thought_lines_says() {
	let head = |lines: u8| {
		let mut pane = two_step_thought(lines);
		pane.frame(json!([["set", "reason", {"stream": null}]]));
		pane.sync();
		pane.pass(SETTLE_MS);
		pane.pass(RAIL_MOTION_MS);
		let step = all(&pane, "[data-id='reason'] .sf-step")[0];
		assert!(!pane.app.ui.has_class(step, "sf-step-open"));
		let head = pane.child(step, "sf-step-head");
		pane.app.ui.rect(head).raw().h
	};
	let (one, three) = (head(1), head(3));
	assert!((three / one - 3.0).abs() < 0.3, "one line {one}px, three {three}px");
	assert!((head(0) - one).abs() < 0.5, "0 reads as 1");
}

#[test]
fn a_stream_arriving_as_the_view_watches_types_out_and_shows_whole_when_it_ends() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": []}]]));
	pane.sync();
	let count = |pane: &Pane, word: &str| {
		let el = pane.el("m").expect("md drawn");
		pane.app.ui.text_content(el).matches(word).count()
	};
	pane.frame(json!([["add", "m", "main", null,
		{"id": "m", "k": "md", "p": {"text": "word ".repeat(120), "stream": true}}]]));
	pane.sync();
	let first = count(&pane, "word");
	assert!((1..120).contains(&first), "its first step shows at once, not all of it: {first}");
	let mut frames = 0;
	while count(&pane, "word") < 120 {
		assert!(pane.view.tick(&mut pane.app.ui, pane.now).is_some(), "typing asks for frames");
		elapse(&mut pane, 1000.0 / 30.0);
		pane.sync();
		frames += 1;
		assert!(frames < 60, "caught up within two seconds");
	}
	assert!(frames > 10, "it typed rather than jumped: {frames} frames");
	assert_eq!(pane.view.tick(&mut pane.app.ui, pane.now), None, "caught up, it asks for no frames");
	// An append types on; the end of the stream shows the rest at once.
	pane.frame(json!([["text", "m", "append", "more ".repeat(60)]]));
	pane.sync();
	assert!(count(&pane, "more") < 60, "an append types out too");
	pane.frame(json!([["set", "m", {"stream": null}]]));
	pane.sync();
	assert_eq!(count(&pane, "more"), 60, "a finished stream shows whole");
	assert_eq!(pane.view.tick(&mut pane.app.ui, pane.now), None);
}

#[test]
fn a_stream_shows_hidden_text_on_return_and_types_only_the_next_append() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col"}]]));
	pane.sync();
	pane.frame(json!([["add", "m", "main", null,
		{"id": "m", "k": "md", "p": {"text": "first ".repeat(120), "stream": true}}]]));
	pane.sync();
	let drawn = |pane: &Pane| pane.app.ui.text_content(pane.el("m").expect("reply drawn"));
	assert!(drawn(&pane).matches("first").count() < 120, "the reply is still typing");
	pane.away(true);
	pane.frame(json!([["text", "m", "append", "away ".repeat(120)]]));
	pane.now += 5000.0;
	pane.away(false);
	pane.sync();
	assert_eq!(drawn(&pane).matches("away").count(), 120, "all hidden text is already visible");
	pane.frame(json!([["text", "m", "append", "live ".repeat(120)]]));
	pane.now += 16.0;
	pane.sync();
	let text = drawn(&pane);
	assert_eq!(text.matches("away").count(), 120, "no hidden text is replayed");
	assert!((1..120).contains(&text.matches("live").count()), "new text types at the usual pace");
}

#[test]
fn a_settled_stream_grown_while_hidden_and_unmounted_never_replays_its_backlog() {
	let mut pane = Pane::new();
	pane.clip(180.0);
	let mut blocks = vec![json!({"id": "m0", "k": "md", "p": {"text": "intro.", "stream": true}})];
	for i in 0..80 {
		blocks.push(json!({"id": format!("b{i}"), "k": "text", "p": {"text": format!("row {i}")}}));
	}
	pane.main(&blocks);
	// Let m0 catch up completely so its Typing entry has behind == false.
	pane.pass(500.0);
	assert_eq!(pane.app.ui.text_content(pane.el("m0").expect("m0 drawn")), "intro.");
	// Scroll to the end so m0 unmounts while keeping its clocks.typing entry.
	pane.scroll_end();
	pane.sync();
	assert!(pane.el("m0").is_none(), "m0 scrolled out of the mounted window");
	// Switch tabs away, grow m0 while hidden, then return while still at the
	// bottom.
	pane.away(true);
	pane.frame(json!([["text", "m0", "append", " hidden".repeat(120)]]));
	pane.now += 5000.0;
	pane.away(false);
	pane.sync();
	assert!(pane.el("m0").is_none(), "m0 is still unmounted on the return frame");
	// Expire the return frame, append live text, then scroll back to m0.
	pane.now += 16.0;
	pane.sync();
	pane.frame(json!([["text", "m0", "append", " live".repeat(80)]]));
	pane.now += 16.0;
	pane.scroll_to(0.0);
	pane.sync();
	let text = pane
		.app
		.ui
		.text_content(pane.el("m0").expect("m0 remounted"));
	assert_eq!(text.matches("hidden").count(), 120, "all hidden text is settled, never replayed");
	assert!((1..80).contains(&text.matches("live").count()), "only post-return text types out");
}

#[test]
fn a_rate_and_shimmer_changed_while_hidden_settle_without_easing_or_swapping() {
	let mut pane = Pane::new();
	let label = |text: &str| json!({"spans": [{"t": text}], "role": "omp.working.label"});
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "act", "k": "row", "p": {"role": "omp.hud.activity"}, "c": [
				{"id": "w", "k": "row", "p": {"role": "omp.working"}, "c": [
					{"id": "w.label", "k": "shimmer", "p": label("Reading the frame loop")},
					{"id": "r", "k": "rate", "p": {"value": 10.0, "unit": "tok/s"}},
				]},
			]},
		]}],
	]));
	pane.sync();
	assert_eq!(pane.app.ui.text_content(pane.el("r").expect("rate")), "10.0 tok/s");
	pane.away(true);
	pane.frame(json!([
		["set", "r", {"value": 95.0}],
		["set", "w.label", label("Finished the work")],
	]));
	pane.now += 5000.0;
	pane.away(false);
	pane.sync();
	assert_eq!(
		pane.app.ui.text_content(pane.el("r").expect("rate")),
		"95.0 tok/s",
		"rate jumps to its current value on return instead of easing from pre-hide state"
	);
	assert_eq!(pane.view.tick(&mut pane.app.ui, pane.now + 16.0), None, "no ease running");
	assert!(with_class(&pane, "sf-was").is_empty(), "no stale swap-text exit on return");
	assert_eq!(pane.app.ui.text_content(pane.el("w.label").expect("label")), "Finished the work");
}

#[test]
fn a_thought_that_finished_streaming_while_hidden_folds_immediately_on_return() {
	let mut pane = Pane::new();
	let long = "I'm checking how the rail folds an older step once a newer one lands. ".repeat(8);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "t", "k": "section", "p": {"role": "omp.thinking.live", "head": "Thinking…",
			"collapsible": true, "collapsed": false}, "c": [
			{"id": "reason", "k": "md", "p": {"text": format!("{}\n\nNow I'm reading", long.trim_end()), "stream": true}},
		]},
	]}]]));
	pane.sync();
	pane.pass(1000.0);
	assert_eq!(open_steps(&pane, &["reason"]), [true, true], "both open while streaming");
	pane.away(true);
	pane.frame(json!([["set", "reason", {"stream": null}]]));
	pane.now += 5000.0;
	pane.away(false);
	pane.sync();
	assert_eq!(
		open_steps(&pane, &["reason"]),
		[false, true],
		"finished while away: folds immediately on return without waiting SETTLE_MS"
	);
	assert_eq!(pane.view.tick(&mut pane.app.ui, pane.now), None, "no rail settle timer pending");
}

#[test]
fn a_stream_rewritten_before_the_view_syncs_types_on_from_its_new_text() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": []}]]));
	pane.sync();
	let drawn = |pane: &Pane| pane.app.ui.text_content(pane.el("m").expect("md drawn"));
	pane.frame(json!([["add", "m", "main", null,
		{"id": "m", "k": "md", "p": {"text": "用".repeat(200), "stream": true}}]]));
	pane.sync();
	let typed = drawn(&pane).matches('用').count();
	assert!((1..200).contains(&typed), "it types out: {typed}");
	// The program rewrites the text one byte on (every old cut now falls
	// inside a character), and the block's box moves before the view syncs:
	// its fit draws the new text, typed on from what still reads as before.
	let text = format!("a{}", "用".repeat(100));
	pane.frame(json!([["set", "m", {"text": text}]]));
	let el = pane.el("m").expect("md drawn");
	pane.app.ui.set_style(el, "padding-top:4px".to_owned());
	pane.fit();
	assert!(text.starts_with(&drawn(&pane)), "{:?}", drawn(&pane));
	pane.frame(json!([["set", "m", {"stream": null}]]));
	pane.sync();
	assert_eq!(drawn(&pane), text, "a finished stream shows whole");
}

/// Two assistant messages that each hold one finished thought, as omp sends
/// them when a quiet tool call (a displaced `todo`) sits between.
fn two_thoughts(second_role: &str) -> Value {
	let thought = |id: &str, role: &str, took: u32, text: &str| {
		json!({"id": id, "k": "section", "p": {"role": role, "head": format!("{id}/head"),
			"collapsible": true, "collapsed": true, "took": took}, "c": [
			{"id": format!("{id}/head"), "k": "text", "p": {"spans": [{"t": "Thought for 1s", "s": "muted"}]}},
			{"id": format!("{id}/body"), "k": "md", "p": {"text": text}},
		]})
	};
	json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "a", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			thought("a.k0", "omp.thinking", 1200, "Update the todo list."),
		]},
		{"id": "b", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			thought("b.k0", second_role, 1800, "Block the rest as well."),
		]},
		{"id": "c", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "c.t0", "k": "md", "p": {"text": "Done."}},
		]},
	]}]])
}

#[test]
fn consecutive_thoughts_read_as_one_disclosure() {
	for chat in [Chat::Reader, Chat::Spine, Chat::Console] {
		let mut pane = Pane::new();
		pane.chat = chat;
		pane.frame(two_thoughts("omp.thinking"));
		pane.sync();
		let (lead, more, b) = (
			pane.el("a.k0").expect("lead drawn"),
			pane.el("b.k0").expect("follower drawn"),
			pane.el("b").expect("follower's message drawn"),
		);
		let head = pane.child(lead, "sf-section-head");
		assert_eq!(pane.shown_head(lead), "Thought for 3s", "{chat:?}: the lead sums the chain");
		assert!(
			pane.app.ui.rect(b).raw().h < 0.1,
			"{chat:?}: a folded chain hides the follower's message"
		);
		pane.click(head);
		pane.sync();
		let out = pane.view.take();
		for id in ["a.k0", "b.k0"] {
			assert!(
				out.contains(&Output::Event(
					json!({"ev": "toggle", "id": id, "collapsed": false, "sf": "s1"})
				)),
				"{chat:?}: the program hears {id} open: {out:?}"
			);
		}
		let reason = pane.el("b.k0/body").expect("follower's thought drawn");
		assert!(pane.app.ui.rect(reason).raw().h > 0.0, "{chat:?}: the follower opens with its lead");
		let more_head = pane.child(more, "sf-section-head");
		assert!(pane.app.ui.rect(more_head).raw().h < 0.1, "{chat:?}: the follower has no head");
		let first = pane.el("a.k0/body").expect("lead's thought drawn");
		let first = pane.app.ui.rect(first).raw();
		let gap = pane.app.ui.rect(reason).raw().y - (first.y + first.h);
		assert!(gap < 12.0, "{chat:?}: the follower's thought sits under the lead's ({gap}px)");
		pane.click(head);
		pane.sync();
		assert!(pane.app.ui.rect(b).raw().h < 0.1, "{chat:?}: folding the lead folds the chain");
	}
	// A live thought stands alone until it finishes.
	let mut pane = Pane::new();
	pane.frame(two_thoughts("omp.thinking.live"));
	pane.sync();
	let lead = pane.el("a.k0").expect("lead drawn");
	assert_eq!(pane.shown_head(lead), "Thought for 1s");
	let b = pane.el("b").expect("live message");
	assert!(pane.app.ui.rect(b).raw().h > 0.0);
	pane.frame(json!([["set", "b.k0", {"role": "omp.thinking"}]]));
	pane.sync();
	assert_eq!(pane.shown_head(lead), "Thought for 3s");
	// Anything between two thoughts keeps them apart.
	pane.frame(
		json!([["add", "b.t1", "b", "b.k0", {"id": "b.t1", "k": "md", "p": {"text": "Note."}}]]),
	);
	pane.sync();
	assert_eq!(pane.shown_head(lead), "Thought for 1s");
	let second = pane.el("b.k0").expect("second thought");
	assert!(pane.app.ui.rect(second).raw().h > 0.0);
}

#[test]
fn a_thought_chain_hides_only_the_messages_it_fills_and_keeps_its_label_as_it_grows() {
	let thought = |id: &str| {
		json!({"id": id, "k": "section", "p": {"role": "omp.thinking", "head": format!("{id}/head"),
			"collapsible": true, "collapsed": true, "took": 1000}, "c": [
			{"id": format!("{id}/head"), "k": "text", "p": {"text": "Thought for 1s"}},
			{"id": format!("{id}/body"), "k": "md", "p": {"text": "Reasoning."}},
		]})
	};
	let words = |id: &str| json!({"id": id, "k": "md", "p": {"text": "Words."}});
	let reply = |id: &str, kids: Value| json!({"id": id, "k": "col", "p": {"role": "omp.assistant"}, "c": kids});
	let mut pane = Pane::new();
	pane.main(&[
		reply("a", json!([words("a.t"), thought("a.k0"), thought("a.k1")])),
		reply("b", json!([thought("b.k0"), thought("b.k1")])),
		reply("c", json!([thought("c.k0"), words("c.t")])),
	]);
	let marked = |pane: &Pane, class: &str| {
		["a", "b", "c", "d"]
			.into_iter()
			.filter(|id| {
				pane
					.el(id)
					.is_some_and(|el| pane.app.ui.has_class(el, class))
			})
			.collect::<Vec<_>>()
	};
	let lead = pane.el("a.k0").expect("lead drawn");
	assert_eq!(pane.shown_head(lead), "Thought for 5s");
	assert_eq!(marked(&pane, "sf-thought-gone"), ["b"], "only a message of followers alone hides");
	let head = pane.child(lead, "sf-section-head");
	pane.click(head);
	pane.sync();
	assert_eq!(marked(&pane, "sf-thought-tail"), ["b", "c"], "the lead's own message is no tail");
	assert_eq!(marked(&pane, "sf-thought-gone"), [""; 0], "an open chain hides nothing");

	// The chain grows into another message: its label's element stays.
	let sum = all(&pane, ".sf-thought-sum");
	let grown = reply("d", json!([thought("d.k0")]));
	pane.frame(json!([["del", "c.t"], ["add", "d", "main", null, grown]]));
	pane.sync();
	assert_eq!(pane.shown_head(lead), "Thought for 6s");
	assert_eq!(all(&pane, ".sf-thought-sum"), sum, "a lead kept keeps its label");
	assert_eq!(marked(&pane, "sf-thought-tail"), ["b", "c", "d"]);
}

#[test]
fn a_hovered_thought_copies_its_text_without_its_head() {
	for expand in [false, true] {
		let mut pane = Pane::new();
		pane.thoughts = expand;
		pane.frame(two_thoughts("omp.thinking"));
		pane.sync();
		let lead = pane.el("a.k0").expect("thought drawn");
		let copy = pane.child(lead, "sf-thought-copy");
		let r = pane.app.ui.rect(copy).raw();
		let at = r.center();
		pane.move_to(at);
		pane.sync();
		pane.press(at, 1);
		pane.release(at);
		pane.sync();
		let out = pane.view.take();
		assert_eq!(
			out,
			[Output::Copy { text: "Update the todo list.".into(), node: Some("a.k0".into()) }],
			"expand {expand}: the click copies the body alone and folds nothing"
		);
		let body = pane.el("a.k0/body").expect("body drawn");
		let text = pane.app.ui.rect(body).raw();
		assert!(
			!expand || text.x + text.w <= r.x + 0.5,
			"the thought's first line keeps clear of the button: {text:?} vs {r:?}"
		);
	}
	let mut pane = Pane::new();
	pane.phone = true;
	pane.frame(two_thoughts("omp.thinking"));
	pane.sync();
	let lead = pane.el("a.k0").expect("thought drawn");
	let ui = &pane.app.ui;
	assert!(
		!ui.children(lead)
			.iter()
			.any(|&c| ui.has_class(c, "sf-thought-copy")),
		"a phone copies through the long-press menu"
	);
}

#[test]
fn a_thought_chain_scrolled_back_into_the_window_still_reads_as_one() {
	let mut pane = Pane::new();
	let mut ops = two_thoughts("omp.thinking");
	let filler = (0..200)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}")}}));
	ops[0][4]["c"]
		.as_array_mut()
		.expect("main's blocks")
		.extend(filler);
	pane.frame(ops);
	pane.sync_range(0.0, 300.0);
	let lead = pane.el("a.k0").expect("lead drawn");
	assert_eq!(pane.shown_head(lead), "Thought for 3s");
	let height = pane.view.height(&mut pane.app.ui);
	pane.sync_range(height - 300.0, height);
	pane.sync_range(height - 300.0, height);
	assert!(pane.el("a.k0").is_none(), "the chain leaves the window");
	pane.sync_range(0.0, 300.0);
	pane.sync();
	let lead = pane.el("a.k0").expect("lead drawn again");
	assert_eq!(pane.shown_head(lead), "Thought for 3s", "the lead sums the chain again");
	let b = pane.el("b").expect("follower's message drawn again");
	assert!(
		pane.app.ui.rect(b).raw().h < 0.1,
		"the folded chain hides the follower's message again"
	);
}

#[test]
fn expanded_thoughts_stay_open_flush_and_headless_until_turned_off() {
	// The height section `id` gives its thought.
	let shown = |pane: &mut Pane, id: &str| {
		let section = pane.el(id).expect("thought drawn");
		let body = pane.child(section, "sf-section-body");
		pane.app.ui.rect(body).raw().h
	};
	for chat in [Chat::Reader, Chat::Spine, Chat::Console] {
		let mut pane = Pane::new();
		pane.chat = chat;
		pane.thoughts = true;
		pane.frame(two_thoughts("omp.thinking.live"));
		// omp sends a thought open while it streams, unless its thinking is
		// hidden (`expanded_thoughts_leave_a_thought_omp_hides_folded`).
		pane.frame(json!([["set", "b.k0", {"collapsed": false}]]));
		pane.sync();
		elapse(&mut pane, 1000.0);
		let (done, live) =
			(pane.el("a.k0").expect("finished thought"), pane.el("b.k0").expect("live thought"));
		for (id, section) in [("a.k0", done), ("b.k0", live)] {
			assert!(shown(&mut pane, id) > 0.0, "{chat:?}: {id} shows although omp folded it");
			let text = pane.el(&format!("{id}/body")).expect("thought drawn");
			let inset = pane.app.ui.rect(text).raw().x - pane.app.ui.rect(section).raw().x;
			assert!(inset.abs() < 0.5, "{chat:?}: {id} sits flush ({inset}px in)");
		}
		let done_head = pane.child(done, "sf-section-head");
		assert!(
			pane.app.ui.rect(done_head).raw().h < 0.1,
			"{chat:?}: a finished thought has no head"
		);
		// The live head keeps its spinner and timer but folds nothing.
		let live_head = pane.child(live, "sf-section-head");
		assert!(
			pane.app.ui.rect(live_head).raw().h > 0.0,
			"{chat:?}: the live thought keeps its head"
		);
		pane.view.take();
		pane.click(live_head);
		pane.sync();
		assert!(
			!pane
				.view
				.take()
				.iter()
				.any(|o| matches!(o, Output::Event(e) if e["ev"] == "toggle")),
			"{chat:?}: the live head toggles nothing"
		);
		// Finished, it joins the chain and stays open, its message with it.
		pane.frame(json!([["set", "b.k0", {"role": "omp.thinking", "collapsed": true}]]));
		pane.sync();
		elapse(&mut pane, 1000.0);
		assert!(shown(&mut pane, "b.k0") > 0.0, "{chat:?}: a finished thought stays open");
		let b = pane.el("b").expect("second thought's message");
		assert!(pane.app.ui.rect(b).raw().h > 0.0, "{chat:?}: the chain's message shows");
		// Off, omp's word folds them again.
		pane.thoughts = false;
		pane.sync();
		elapse(&mut pane, 1000.0);
		let lead = pane.el("a.k0").expect("lead drawn");
		assert_eq!(pane.shown_head(lead), "Thought for 3s", "{chat:?}: the lead heads the chain");
		assert!(shown(&mut pane, "a.k0") < 0.1, "{chat:?}: the thought folds as omp says");
	}
}

#[test]
fn expanded_thoughts_leave_a_thought_omp_hides_folded() {
	// omp folds a thought while it streams only when its thinking blocks
	// are hidden (Ctrl+T): Expand thoughts must not show it.
	for chat in [Chat::Reader, Chat::Spine, Chat::Console] {
		let mut pane = Pane::new();
		pane.chat = chat;
		pane.thoughts = true;
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "a", "k": "col", "p": {"role": "omp.assistant"}, "c": [
				{"id": "t", "k": "section", "p": {"role": "omp.thinking.live", "head": "t/head",
					"collapsible": true, "collapsed": true}, "c": [
					{"id": "t/head", "k": "text", "p": {"text": "Thinking…"}},
					{"id": "t/body", "k": "md", "p": {"text": "Private reasoning.", "stream": true}},
				]},
			]},
		]}]]));
		pane.sync();
		elapse(&mut pane, 1000.0);
		let section = pane.el("t").expect("thought drawn");
		assert!(
			pane.app.ui.has_class(section, "collapsed"),
			"{chat:?}: the hidden thought stays folded"
		);
		let body = pane.child(section, "sf-section-body");
		assert!(pane.app.ui.rect(body).raw().h < 0.1, "{chat:?}: its text does not show");
		// A thought omp shows while it streams is held open as before.
		pane.frame(json!([["set", "t", {"collapsed": false}]]));
		pane.sync();
		assert!(!pane.app.ui.has_class(section, "collapsed"), "{chat:?}: a shown thought opens");
	}
}

/// `n` one-line text blocks for `main`, `t0` … `t{n-1}`, reading
/// `block 0` … .
fn text_blocks(n: usize) -> Value {
	let blocks: Vec<Value> = (0..n)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}")}}))
		.collect();
	json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]])
}

/// `n` one-line md blocks for `main`, `m0` … `m{n-1}`, reading `para 0` … .
fn md_blocks(n: usize) -> Value {
	let blocks: Vec<Value> = (0..n)
		.map(|i| json!({"id": format!("m{i}"), "k": "md", "p": {"text": format!("para {i}")}}))
		.collect();
	json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]])
}

#[test]
fn a_selection_keeps_its_text_while_the_transcript_scrolls_away() {
	let mut pane = Pane::new();
	pane.frame(text_blocks(400));
	pane.sync_range(0.0, 300.0);
	pane.sync();
	let (first, last) = (pane.el("t1").expect("t1 drawn"), pane.el("t4").expect("t4 drawn"));
	let (a, b) = (pane.app.ui.rect(first).raw(), pane.app.ui.rect(last).raw());
	pane.press(Vec2::new(a.x + 1.0, a.center().y), 1);
	pane.move_to(Vec2::new(b.x + 40.0, b.center().y));
	pane.release(Vec2::new(b.x + 40.0, b.center().y));
	let selected = stencil_ui::input::selection_text(&pane.app.ui);
	assert!(selected.starts_with("block 1\n") && selected.contains("block 3\n"), "{selected:?}");
	// Far down the transcript, only the blocks holding the selection's ends
	// (t1, t4) stay mounted, so the selection keeps its text to copy; a
	// block between them (t2) is not mounted, its text read from the
	// surface document instead.
	let height = pane.view.height(&mut pane.app.ui);
	pane.sync_range(height - 300.0, height);
	pane.sync();
	assert!(pane.el("t399").is_some(), "the end is drawn");
	assert!(pane.el("t1").is_some(), "the block holding the selection's start stays mounted");
	assert!(pane.el("t4").is_some(), "the block holding the selection's end stays mounted");
	assert!(pane.el("t2").is_none(), "a block between the ends is unmounted");
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), selected);
	// Let go, they unmount again.
	pane.app.ui.clear_selection();
	pane.sync_range(height - 300.0, height);
	pane.sync();
	assert!(pane.el("t1").is_none(), "unselected blocks far away unmount");
}

#[test]
fn a_selection_across_md_blocks_keeps_its_text_while_the_transcript_scrolls_away() {
	let mut pane = Pane::new();
	pane.frame(md_blocks(400));
	pane.sync_range(0.0, 300.0);
	pane.sync();
	let (first, last) = (pane.el("m1").expect("m1 drawn"), pane.el("m4").expect("m4 drawn"));
	let (a, b) = (pane.app.ui.rect(first).raw(), pane.app.ui.rect(last).raw());
	pane.press(Vec2::new(a.x + 1.0, a.center().y), 1);
	pane.move_to(Vec2::new(b.x + 40.0, b.center().y));
	pane.release(Vec2::new(b.x + 40.0, b.center().y));
	let selected = stencil_ui::input::selection_text(&pane.app.ui);
	assert!(selected.contains("para 1") && selected.contains("para 3"), "{selected:?}");
	// Scrolled far away, the blocks holding the selection's ends stay
	// mounted and the ones between come from the surface document. An md
	// block copies its source in the DOM, so its text is set apart by a
	// blank line either way and the copy text does not change.
	let height = pane.view.height(&mut pane.app.ui);
	pane.sync_range(height - 300.0, height);
	pane.sync();
	assert!(pane.el("m399").is_some(), "the end is drawn");
	assert!(pane.el("m1").is_some(), "the block holding the selection's start stays mounted");
	assert!(pane.el("m4").is_some(), "the block holding the selection's end stays mounted");
	assert!(pane.el("m2").is_none(), "a block between the ends is unmounted");
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), selected);
}

#[test]
fn code_without_its_own_wrap_follows_the_wrap_code_setting() {
	let long =
		"let value = compute(alpha, beta, gamma, delta, epsilon, zeta, eta, theta); ".repeat(4);
	let fence = format!("```rust\n{long}\n```");
	let blocks = json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "plain", "k": "code", "p": {"lang": "rust", "text": long}},
		{"id": "kept", "k": "code", "p": {"lang": "rust", "text": long, "wrap": false}},
		{"id": "md", "k": "md", "p": {"text": fence}},
	]}]]);
	let white_space = |pane: &Pane, sel: &str| {
		let pre = all(pane, sel)[0];
		pane
			.app
			.ui
			.node(pre)
			.style()
			.computed
			.keyword(Property::WhiteSpace)
	};
	let mut pane = Pane::new();
	pane.frame(blocks);
	pane.sync();
	let plain = pane.el("plain").expect("code drawn");
	let kept = pane.el("kept").expect("code drawn");
	assert!(!pane.app.ui.has_class(plain, "wrap"), "off, code scrolls sideways");
	assert_eq!(white_space(&pane, ".md .code pre"), Some(Keyword::Pre));
	pane.wrap = true;
	pane.sync();
	assert!(pane.app.ui.has_class(plain, "wrap"), "on, code without its own wrap wraps");
	assert!(!pane.app.ui.has_class(kept, "wrap"), "the program's wrap:false wins");
	assert_eq!(white_space(&pane, ".md .code pre"), Some(Keyword::PreWrap), "fences wrap too");
	let body = pane.child(plain, "sf-code-body");
	assert!(pane.app.ui.max_scroll(body)[0] < 0.5, "nothing scrolls sideways");
}

#[test]
fn an_asked_question_is_text_to_select() {
	let mut pane = Pane::new();
	// As the grid's root: the pane selects nothing by default.
	let body = pane.app.ui.body();
	pane.app.ui.set_style(body, "user-select:none");
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ask", "k": "col", "p": {"role": "omp.editor.ask"}, "c": [
				{"id": "q", "k": "md", "p": {"role": "omp.ask.question",
					"text": "Which credits policy should frames follow?"}},
			]},
		]}],
	]));
	pane.sync();
	let q = pane.el("q").expect("question drawn");
	let r = pane.app.ui.rect(q).raw();
	pane.press(Vec2::new(r.x + 1.0, r.center().y), 1);
	pane.move_to(Vec2::new(r.max().x - 1.0, r.center().y));
	pane.release(Vec2::new(r.max().x - 1.0, r.center().y));
	let selected = stencil_ui::input::selection_text(&pane.app.ui);
	assert!(selected.contains("credits policy"), "{selected:?}");
}

/// A pane drawing Markdown `source` as one `md` block, and that block.
fn markdown_pane(source: &str) -> (Pane, NodeId) {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "m", "k": "md", "p": {"text": source}},
	]}]]));
	pane.sync();
	let md = pane.el("m").expect("markdown drawn");
	(pane, md)
}

#[test]
fn markdown_copy_preview_expires_when_its_source_changes() {
	let (mut pane, md) = markdown_pane("First");
	let at = pane.app.ui.rect(md).raw().center();
	let block = pane.view.markdown_at(&pane.app.ui, at).unwrap();
	pane.app.ui.add_class(block.root, "copy-target");
	pane.frame(json!([["set", "m", {"text": "First and second", "stream": true}]]));
	pane.sync();
	let updated = pane.view.markdown_at(&pane.app.ui, at).unwrap();
	assert_eq!(updated.markdown, "First and second");
	assert!(!pane.app.ui.has_class(updated.root, "copy-target"));
}

#[test]
fn hover_only_code_headers_reserve_no_row() {
	let (mut pane, md) = markdown_pane("```sh\npwd\n```");
	let region = pane.app.ui.closest(md, ".sf-region").unwrap();
	let code = all(&pane, ".code")[0];
	let pre = all(&pane, ".code pre")[0];
	let ui = &mut pane.app.ui;
	for class in ["sf-chat-reader", "sf-chat-console", "sf-chat-spine"] {
		ui.remove_class(region, class);
	}
	ui.update(pane.now);
	assert_eq!(ui.rect(pre).raw().y, ui.rect(code).raw().y);

	let outer = ui.parent(region).unwrap();
	ui.add_class(outer, "sf-chat-reader");
	ui.update(pane.now);
	assert!(ui.rect(pre).raw().y > ui.rect(code).raw().y);
	ui.add_class(region, "sf-chat-spine");
	ui.update(pane.now);
	assert_eq!(ui.rect(pre).raw().y, ui.rect(code).raw().y);
}

/// Drags a selection from `from` to `to`.
fn drag_select(pane: &mut Pane, from: Vec2, to: Vec2) {
	pane.press(from, 1);
	pane.move_to(to);
	pane.release(to);
}

#[test]
fn selected_markdown_copies_as_its_source_on_request() {
	let source = "## Plan\n\nSee [the docs](https://x.io) and **run** `cargo test`.\n\n- one\n- \
	              two\n\n```rust\nlet x = 1;\n```";
	let (mut pane, md) = markdown_pane(source);
	let r = pane.app.ui.rect(md).raw();
	drag_select(&mut pane, r.origin() + 1.0, r.max() - 1.0);
	// Copy as Markdown: the source as written, heading marker, link
	// target, list markers and fence with its language included.
	assert_eq!(stencil_ui::input::selection_source(&pane.app.ui), source);
	// Copy: the text as drawn (a heading's drawn `##` annotation too), no
	// Markdown syntax the view does not draw, its blocks set apart by a
	// blank line as the app's Markdown serializer spaces them.
	let plain = stencil_ui::input::selection_text(&pane.app.ui);
	assert_eq!(plain, "## Plan\n\nSee the docs and run cargo test.\n\n• one\n• two\n\nlet x = 1;");
	for syntax in ["**", "](", "`"] {
		assert!(!plain.contains(syntax), "{syntax} in {plain:?}");
	}
}

/// A drag across a diff fence in a chat copies its lines' code: no line
/// numbers, no `+`/`-` signs, each line's indentation kept on its line.
#[test]
fn selected_diff_lines_copy_only_their_code() {
	let source = "```diff a.rs\n@@ -1,4 +1,4 @@\n fn f() {\n-\told();\n+\tnew();\n \n }\n```";
	let (mut pane, md) = markdown_pane(source);
	let unified = pane
		.app
		.ui
		.query_all_in(md, ".md-diff-unified .md-dt")
		.expect("selector parses");
	let (first, last) = (unified[0], unified[unified.len() - 1]);
	let (a, b) = (pane.app.ui.rect(first).raw(), pane.app.ui.rect(last).raw());
	drag_select(
		&mut pane,
		Vec2::new(a.x + 1.0, a.center().y),
		Vec2::new(b.max().x - 1.0, b.center().y),
	);
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), "fn f() {\n\told();\n\tnew();\n\n}");
}

#[test]
fn inline_code_keeps_chip_ink_without_restyling_the_command() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "m", "k": "md", "p": {
		"text": "Pass `Authorization: Bearer lock #1` and run `echo ok`.",
		"marks": [{"t": "lock #1", "s": "warning strong"}],
	}})]);
	pane.sync();

	let marked = all(&pane, ".md code .sf-t-warning.sf-t-strong");
	assert_eq!(marked.len(), 1);
	assert_eq!(pane.app.ui.text_content(marked[0]), "lock #1");
	let code = all(&pane, ".md code");
	assert_eq!(pane.app.ui.text_content(code[0]), "Authorization: Bearer lock #1");
	assert_eq!(pane.app.ui.text_content(code[1]), "echo ok");
}

#[test]
fn double_clicking_inline_code_copies_just_its_text() {
	let (mut pane, _) = markdown_pane("Your build is `26B131` today.");
	let code = all(&pane, ".md code")[0];
	let at = pane.app.ui.rect(code).raw().center();
	pane.press(at, 1);
	pane.release(at);
	pane.press(at, 2);
	pane.release(at);
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), "26B131");
}

#[test]
fn clicking_inline_code_copies_it_but_a_drag_over_it_only_selects() {
	let copies = |pane: &mut Pane| -> Vec<String> {
		pane
			.view
			.take()
			.into_iter()
			.filter_map(|out| match out {
				Output::Copy { text, .. } => Some(text),
				_ => None,
			})
			.collect()
	};
	let (mut pane, _) = markdown_pane("Run `cargo test -p x` now.");
	let code = all(&pane, ".md code")[0];
	let r = pane.app.ui.rect(code).raw();
	drag_select(&mut pane, r.origin() + 1.0, r.max() - 1.0);
	assert!(!stencil_ui::input::selection_text(&pane.app.ui).is_empty());
	assert!(copies(&mut pane).is_empty(), "a drag selects without copying");
	assert!(!pane.app.ui.has_class(code, "copied"));

	pane.click(code);
	assert_eq!(copies(&mut pane), ["cargo test -p x"]);
	assert!(pane.app.ui.has_class(code, "copied"), "the span reads Copied");
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), "", "a click selects nothing");

	pane.click_with(code, Modifiers { shift: true, ..Modifiers::default() });
	assert!(copies(&mut pane).is_empty(), "a modified click is not a copy");
}

#[test]
fn clicking_a_url_as_inline_code_opens_it_instead_of_copying() {
	let click = |code: &str, mods: Modifiers| {
		let mut pane = Pane::new();
		pane.plain = true;
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "m", "k": "md", "p": {"text": format!("Test `{code}` now.")}},
		]}]]));
		pane.sync();
		pane.view.take();
		let el = all(&pane, ".md code")[0];
		pane.click_with(el, mods);
		pane.sync();
		pane.view.take()
	};
	let plain = Modifiers::default();
	let alt = Modifiers { alt: true, ..plain };
	let primary = Modifiers { primary: true, ..plain };
	let page = "http://localhost:4301/tern#sandbox";
	for mods in [plain, alt, primary] {
		assert_eq!(click(page, mods), [Output::Open { target: page.into(), mods }]);
	}
	assert_eq!(click("localhost:4301/tern", plain), [Output::Open {
		target: "http://localhost:4301/tern".into(),
		mods:   plain,
	}]);
	// A command or a pattern around a URL is code to copy.
	for code in ["curl http://localhost:4301", "http://<host>/tern", "https://"] {
		assert_eq!(click(code, plain), [Output::Copy { text: code.into(), node: None }]);
	}
}

#[test]
fn a_double_click_runs_the_dblclick_action_without_selecting_a_word() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "row", "k": "text", "p": {
		"text": "Track outstanding credits",
		"actions": {"click": "select-row", "dblclick": "edit-row"},
	}})]);
	pane.events();
	let row = pane.el("row").expect("row drawn");
	let r = pane.app.ui.rect(row).raw();
	let at = Vec2::new(r.x + 8.0, r.center().y);
	pane.press(at, 1);
	pane.release(at);
	pane.press(at, 2);
	// What a copy on select would take as the second press lifts.
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), "");
	pane.release(at);
	pane.sync();
	let events = pane.events();
	let edits = events.iter().filter(|e| e["act"] == "edit-row").count();
	assert_eq!(edits, 1, "{events:?}");
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), "");
}

#[test]
fn selecting_bold_text_copies_it_without_asterisks() {
	let (mut pane, _) = markdown_pane("Then **run the tests** again.");
	let bold = all(&pane, ".md strong")[0];
	let r = pane.app.ui.rect(bold).raw();
	drag_select(
		&mut pane,
		Vec2::new(r.x + 0.5, r.center().y),
		Vec2::new(r.max().x - 0.5, r.center().y),
	);
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), "run the tests");
}

#[test]
fn part_of_a_list_item_copies_only_that_part() {
	let (mut pane, _) = markdown_pane("- first item here\n- second item here");
	let item = all(&pane, ".md li")[1];
	let r = pane.app.ui.rect(item).raw();
	let y = r.center().y;
	// The item's text, past its marker and the hang the theme gives it.
	let text = pane
		.app
		.ui
		.children(item)
		.iter()
		.copied()
		.find(|&c| pane.app.ui.node(c).pseudo.is_none())
		.expect("item text");
	let x = pane.app.ui.rect(text).raw().x;
	// From inside the item's first word to its end: not the marker, not
	// the first item.
	drag_select(&mut pane, Vec2::new(x + 7.0, y), Vec2::new(r.max().x - 0.5, y));
	let copied = stencil_ui::input::selection_text(&pane.app.ui);
	assert!(copied.ends_with("item here"), "{copied:?}");
	assert!(
		!copied.contains("second") && !copied.contains('-') && !copied.contains("first"),
		"{copied:?}"
	);
}

#[test]
fn console_thinking_stays_whole_then_folds_and_reopens() {
	let mut pane = Pane::new();
	pane.chat = Chat::Console;
	// Distinct paragraphs: a step said again folds into its first.
	let mut text = String::new();
	for i in 1..=8 {
		let _ = write!(text, "Opening paragraph {i}, which must remain visible.\n\n");
	}
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "thought", "k": "section", "p": {"role": "omp.thinking.live",
			"head": "Thinking…", "collapsible": true, "collapsed": false}, "c": [
			{"id": "reason", "k": "md", "p": {"text": text, "stream": true}},
		]},
	]}]]));
	pane.sync();
	let thought = pane.el("thought").expect("thought drawn");
	let head = pane.app.ui.children(thought)[0];
	let body = pane.app.ui.children(thought)[1];
	let reason = pane.el("reason").expect("reason drawn");
	pane.frame(json!([["text", "reason", "append", "The final streamed paragraph."]]));
	pane.now = 400.0;
	pane.sync();
	let full = pane.app.ui.rect(body).raw();
	let content = pane.app.ui.rect(reason).raw();
	assert!(content.h > 4.0 * pane.cell.h, "the thought exceeds the old clamp");
	assert!(
		content.y >= full.y && content.y + content.h <= full.y + full.h + 0.1,
		"the entire streamed thought fits inside its body"
	);
	pane.now = 500.0;
	pane.frame(json!([
		["set", "thought", {"role": "omp.thinking", "head": "Thought for 7s", "collapsed": true}],
		["set", "reason", {"stream": null}],
	]));
	pane.sync();
	pane.app.ui.update(540.0);
	let folding = pane.app.ui.rect(body).raw();
	assert!(folding.h > 0.0 && folding.h < full.h, "completion folds rather than snaps");
	assert!(
		pane
			.app
			.ui
			.node(body)
			.style()
			.computed
			.is(Property::Visibility, Keyword::Visible),
		"the thought keeps painting during its exit"
	);
	pane.app.ui.update(900.0);
	assert!(pane.app.ui.rect(body).raw().h < 0.1, "the completed thought leaves no body space");
	assert!(
		pane
			.app
			.ui
			.node(body)
			.style()
			.computed
			.is(Property::Visibility, Keyword::Hidden),
		"collapsed content is hidden from focus and accessibility"
	);
	pane.now = 900.0;
	pane.click(head);
	pane.sync();
	pane.app.ui.update(1300.0);
	assert!(
		(pane.app.ui.rect(body).raw().h - full.h).abs() < 0.1,
		"reopening restores the full thought"
	);
	assert!(
		pane
			.app
			.ui
			.node(body)
			.style()
			.computed
			.is(Property::Visibility, Keyword::Visible)
	);
}

/// A real PNG with the requested dimensions.
fn image_png(w: u32, h: u32) -> (String, Vec<u8>) {
	let mut bytes = Vec::new();
	stencil_image::encode_png(
		w,
		h,
		&vec![stencil_ui::color::Rgba8::new(80, 120, 160, 255); (w * h) as usize],
		&mut bytes,
	)
	.expect("PNG");
	image_blob(&bytes, "image/png")
}

/// Drives actual UI timer wakeups without another protocol/node change.
fn image_callbacks_until(pane: &mut Pane, done: impl Fn(&Pane) -> bool) {
	let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
	while !done(pane) {
		assert!(std::time::Instant::now() < deadline, "image callback timed out");
		let due = pane
			.app
			.ui
			.next_timer_due()
			.expect("a pending decode wakes the UI");
		pane.now = pane.now.max(due);
		pane.app.ui.update(pane.now);
		pane.app.ui.run_callbacks();
		std::thread::sleep(std::time::Duration::from_millis(1));
	}
}

fn image_is_ready(pane: &Pane, id: &str) -> bool {
	pane
		.el(id)
		.is_some_and(|el| !pane.app.ui.has_class(el, "missing"))
}

#[test]
fn image_previews_scale_both_axes_under_height_and_width_limits() {
	let svg = br#"<svg viewBox="0 0 80 160"><rect width="80" height="160"/></svg>"#;
	for (blob, wire) in [image_png(1, 2), image_blob(svg, "image/svg+xml")] {
		let mut pane = Pane::new();
		pane.screen.feed(&wire);
		pane.frame(json!([["add", "main", "s1", null, {
			"id": "main", "k": "col", "c": [{
				"id": "image", "k": "image",
				"p": {"blob": blob, "w": 80, "h": 160, "max": {"h": "2lines"}}
			}]
		}]]));
		pane.sync();
		image_callbacks_until(&mut pane, |pane| image_is_ready(pane, "image"));
		pane.app.ui.update(pane.now);
		let image = pane.el("image").expect("drawn image");
		let frame = pane.app.ui.children(image)[0];
		assert_eq!(pane.app.ui.box_size(frame), gfx::Size::new(17.0, 34.0));

		pane.frame(json!([["set", "image", {"max": {"h": "2lines", "w": "1ch"}}]]));
		pane.sync();
		let gfx::Size { w, h } = pane.app.ui.box_size(frame);
		assert!((w - 7.2).abs() < 0.02 && (h - 14.4).abs() < 0.02, "{w} × {h}");

		pane.frame(json!([["set", "image", {"max": {"h": "4lines"}}]]));
		pane.sync();
		assert_eq!(pane.app.ui.box_size(frame), gfx::Size::new(34.0, 68.0));
	}
}

// Regression: the sanitizer dropped `font-family`, so figure text took the
// pane's monospace font and overflowed layouts measured in the figure's own
// font (table-chart labels ran off the left edge).
#[test]
fn svg_image_text_draws_in_the_figure_font() {
	let svg = br#"<svg viewBox="0 0 80 20" font-family="Geist, sans-serif"><text y="14">48x less</text></svg>"#;
	let mut pane = Pane::new();
	let (blob, wire) = image_blob(svg, "image/svg+xml");
	pane.screen.feed(&wire);
	pane.frame(json!([["add", "main", "s1", null, {
		"id": "main", "k": "col", "c": [{"id": "chart", "k": "image", "p": {"blob": blob, "w": 80, "h": 20}}]
	}]]));
	pane.sync();
	image_callbacks_until(&mut pane, |pane| image_is_ready(pane, "chart"));
	pane.app.ui.update(pane.now);
	let ui = &pane.app.ui;
	let mut stack = vec![pane.el("chart").expect("drawn image")];
	let text = std::iter::from_fn(|| {
		let node = stack.pop()?;
		stack.extend(ui.node(node).children.iter().copied());
		Some(node)
	})
	.find(|&node| ui.node(node).tag() == Some(Tag::SvgElement(SvgElement::Text)))
	.expect("mounted text");
	let css::Value::FontFamilies(families) =
		ui.node(text).style().computed.get(Property::FontFamily)
	else {
		panic!("text has a family list");
	};
	assert_eq!(families[..], [
		FontFamily::Named("Geist".into()),
		FontFamily::Generic(GenericFamily::SansSerif)
	]);
}

// Regression: zooming an SVG image drawn in its host's colors showed it black:
// the viewer knows no `var(--surface)` or `currentColor`.
#[test]
fn zoomed_svg_images_keep_the_colors_they_show_in() {
	let themed = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 4"><rect width="8" height="4" fill="var(--surface)"/><rect width="2" height="2" fill="currentColor"/></svg>"#;
	let plain = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 4"><rect width="8" height="4" fill="#123456"/></svg>"##;
	let mut pane = Pane::new();
	// A stale raster declaration must not keep the SVG from drawing or
	// from resolving its host colors when zoomed.
	let (themed_blob, wire) = image_blob(themed, stencil_filetype::FileType::Png.mime());
	pane.screen.feed(&wire);
	let (plain_blob, wire) = image_blob(plain, "image/svg+xml");
	pane.screen.feed(&wire);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "row", "c": [
		{"id": "themed", "k": "image", "p": {"blob": themed_blob}},
		{"id": "plain", "k": "image", "p": {"blob": plain_blob}}
	]}]]));
	pane.sync();
	image_callbacks_until(&mut pane, |pane| {
		image_is_ready(pane, "themed") && image_is_ready(pane, "plain")
	});
	let el = pane.el("themed").expect("themed image");
	for (var, color) in
		[("--fig-surface", "#102030"), ("--fig-fg", "#405060"), ("--bg-2", "#708090")]
	{
		pane.app.ui.style(el).var(var, color);
	}
	pane.app.ui.update(pane.now);
	pane.click(el);
	pane.sync();
	let out = pane.view.take();
	let Some(Output::Zoom { images, at: 0 }) =
		out.into_iter().find(|o| matches!(o, Output::Zoom { .. }))
	else {
		panic!("the click zooms the themed image");
	};
	let svg = std::str::from_utf8(&images[0].bytes).expect("SVG text");
	let doc = stencil_xml::Document::parse(svg).expect("SVG parses");
	let fills: Vec<&str> = doc
		.descendants()
		.filter_map(|n| n.attribute("fill"))
		.collect();
	for color in ["#708090", "#102030", "#405060"] {
		assert!(fills.contains(&color), "page, surface and text colors: {fills:?}");
	}
	assert_eq!(&*images[1].bytes, plain, "an SVG in its own colors zooms as sent");
}

#[test]
fn image_children_draw_over_the_picture_and_survive_its_changes() {
	let mut pane = Pane::new();
	let (blob, wire) = image_png(4, 2);
	pane.frame(json!([["add", "main", "s1", null, {
		"id": "main", "k": "col", "c": [{
			"id": "bg", "k": "image", "p": {"blob": blob, "w": 80},
			"c": [{"id": "sprite", "k": "text", "p": {"text": "over"}}]
		}]
	}]]));
	pane.sync();
	let image = pane.el("bg").expect("placeholder drawn");
	let sprite = pane
		.el("sprite")
		.expect("children draw while the blob is missing");
	let over = pane.app.ui.parent(sprite).expect("in the layer");
	assert!(pane.app.ui.has_class(over, "sf-img-over"));
	assert_eq!(pane.app.ui.parent(over), Some(image));

	pane.screen.feed(&wire);
	pane.frame(json!([["set", "bg", {"alt": "arrived"}]]));
	pane.sync();
	image_callbacks_until(&mut pane, |pane| image_is_ready(pane, "bg"));
	pane.app.ui.update(pane.now);
	let kids = pane.app.ui.children(image).to_vec();
	assert_eq!(kids.len(), 2, "the picture, then the layer");
	assert!(pane.app.ui.has_class(kids[0], "sf-img-frame"));
	assert_eq!(
		(kids[1], pane.el("sprite")),
		(over, Some(sprite)),
		"the child outlives the placeholder"
	);
	assert_eq!(
		pane.app.ui.box_size(over),
		gfx::Size::new(pane.app.ui.box_size(image).w, 40.0),
		"over the picture"
	);
}

#[test]
fn raster_images_recover_from_late_blobs_and_update_after_virtualization() {
	let mut pane = Pane::new();
	let (wide, wide_wire) = image_png(2, 1);
	let (tall, tall_wire) = image_png(1, 2);
	let mut blocks = vec![json!({"id": "image", "k": "image", "p": {"blob": wide, "w": 80}})];
	blocks.extend((0..128).map(
		|i| json!({"id": format!("padding{i}"), "k": "text", "p": {"text": format!("padding {i}")}}),
	));
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	pane.sync();
	let image = pane.el("image").expect("placeholder drawn");
	assert!(pane.app.ui.has_class(image, "missing"));

	// The blob comes after the frame (a `blobs` query finding it in the blob
	// cache): the image draws without its node changing again.
	pane.screen.feed(&wide_wire);
	pane.sync();
	assert!(pane.app.ui.has_class(image, "missing"), "the native miss returns before upload");
	assert!(!pane.app.ui.has_class(image, "sf-zoom"), "loading is not a fake drawn image");
	image_callbacks_until(&mut pane, |pane| image_is_ready(pane, "image"));
	assert!(!pane.app.ui.has_class(image, "missing"));
	let frame = pane.app.ui.children(image)[0];
	assert_eq!(pane.app.ui.node(frame).intrinsic, Some(Size::new(80.0, 40.0)));

	let height = pane.view.height(&mut pane.app.ui);
	pane.sync_range(height - 100.0, height);
	assert!(pane.el("image").is_none(), "the image leaves the mounted window");
	pane.screen.feed(&tall_wire);
	pane.frame(json!([["set", "image", {"blob": tall, "alt": "replacement"}]]));
	pane.sync_range(0.0, 300.0);
	let image = pane.el("image").expect("image remounted");
	image_callbacks_until(&mut pane, |pane| image_is_ready(pane, "image"));
	let frame = pane.app.ui.children(image)[0];
	assert!(!pane.app.ui.has_class(image, "missing"));
	assert_eq!(pane.app.ui.node(frame).intrinsic, Some(Size::new(80.0, 160.0)));

	// A reused upload does not freeze sizing or font-dependent max-height.
	pane.frame(json!([["set", "image", {"w": 40, "max": {"h": "2lines"}}]]));
	pane.cell = Size::new(9.0, 22.0);
	pane.sync_range(0.0, 300.0);
	assert_eq!(pane.app.ui.node(frame).intrinsic, Some(Size::new(40.0, 80.0)));
	assert_eq!(
		pane
			.app
			.ui
			.node(frame)
			.style()
			.computed
			.px(Property::MaxHeight, 0.0),
		44.0
	);
}

#[test]
fn a_code_block_scrolled_back_in_shows_its_colors_at_once() {
	let mut pane = Pane::new();
	let mut blocks =
		vec![json!({"id": "c", "k": "code", "p": {"text": rust_lines(3), "lang": "rust"}})];
	blocks.extend((0..128).map(
		|i| json!({"id": format!("padding{i}"), "k": "text", "p": {"text": format!("padding {i}")}}),
	));
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	pane.sync();
	stencil_highlight::settle();
	pane.app.ui.update(pane.now);
	pane.app.ui.run_callbacks();
	assert!(!with_class(&pane, "tk-keyword").is_empty(), "highlighted");

	let height = pane.view.height(&mut pane.app.ui);
	pane.sync_range(height - 100.0, height);
	assert!(pane.el("c").is_none(), "the block leaves the mounted window");
	pane.sync_range(0.0, 300.0);
	assert!(pane.el("c").is_some(), "the block mounts again");
	assert!(!with_class(&pane, "tk-keyword").is_empty(), "colored without highlighting again");
}

#[test]
fn a_long_code_block_highlights_only_what_its_rows_reach_until_scrolled() {
	let mut pane = Pane::new();
	pane.clip(300.0);
	pane.main(&[json!({"id": "c", "k": "code", "p": {"text": rust_lines(3000), "lang": "rust"}})]);
	stencil_highlight::settle();
	pane.app.ui.update(pane.now);
	pane.app.ui.run_callbacks();
	assert!(!with_class(&pane, "tk-keyword").is_empty(), "the top rows are colored");

	let height = pane.view.height(&mut pane.app.ui);
	pane.sync_range(height - 100.0, height);
	assert!(
		with_class(&pane, "tk-keyword").is_empty(),
		"rows past the first lines wait for their highlight"
	);
	for _ in 0..2 {
		stencil_highlight::settle();
		pane.app.ui.update(pane.now);
		pane.app.ui.run_callbacks();
	}
	assert!(!with_class(&pane, "tk-keyword").is_empty(), "colored once the rows reached them");
}

#[test]
fn a_code_line_growing_as_it_streams_keeps_its_colors() {
	// A streamed file (a Write tool's preview) arrives again as its last line
	// grows: what the line showed stays colored until the new highlight lands.
	let line = |n: usize| {
		(0..n)
			.map(|i| format!("let x{i} = {i};"))
			.collect::<Vec<_>>()
			.join(" ")
	};
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "c", "k": "code", "p": {"text": line(3), "lang": "rust"}})]);
	stencil_highlight::settle();
	pane.app.ui.update(pane.now);
	pane.app.ui.run_callbacks();
	assert_eq!(with_class(&pane, "tk-keyword").len(), 3, "highlighted");

	pane.frame(json!([["set", "c", {"text": line(4)}]]));
	pane.sync();
	assert_eq!(with_class(&pane, "tk-keyword").len(), 3, "the line kept its colors");
	stencil_highlight::settle();
	pane.app.ui.update(pane.now);
	pane.app.ui.run_callbacks();
	assert_eq!(with_class(&pane, "tk-keyword").len(), 4, "its new part colored once highlighted");
}

/// Raw/Pseudo fixtures include inspector replay, selection/seek,
/// color off, settled live state and incremental/uncompiled no-history.
fn shell_presentation(frame: usize) -> Value {
	let fixture: Value =
		serde_json::from_str(include_str!("../../../lib/term/tests/fixtures/tsp/shell.json"))
			.expect("shell fixture");
	if frame == 0 {
		fixture["steps"][0]["frame"]["ops"][3][4]["p"]["presentation"].clone()
	} else {
		fixture["steps"][frame]["frame"]["ops"][0][2]["presentation"].clone()
	}
}

/// A shell row's code (`.sf-shell-line > .sf-shell-t`).
fn shell_code(pane: &Pane, row: NodeId) -> NodeId {
	pane.child(pane.child(row, "sf-shell-line"), "sf-shell-t")
}

#[test]
fn shell_ordinary_card_is_one_command_segment_with_only_a_switch() {
	for (frame, view) in [(0, "raw"), (1, "pseudo")] {
		let mut pane = Pane::new();
		pane.main(&[json!({"id":"cmd","k":"shell","p":{"presentation":shell_presentation(frame)}})]);
		pane.sync();
		let root = pane.el("cmd").expect("shell");
		assert_eq!(
			pane
				.app
				.ui
				.attr(root, "data-view")
				.and_then(|value| value.text())
				.as_deref(),
			Some(view)
		);
		assert_eq!(with_class(&pane, "sf-shell-view-toggle").len(), 1);
		for part in [
			"sf-shell-control",
			"sf-shell-replay",
			"sf-shell-seek",
			"sf-shell-message",
			"sf-shell-output",
		] {
			assert!(
				with_class(&pane, part).is_empty(),
				"{part} is inspector-only; the run box draws the output segment"
			);
		}
		let toolbar_id = with_class(&pane, "sf-shell-toolbar")[0];
		let visual_id = with_class(&pane, "sf-shell-visual")[0];
		let first_id = pane.app.ui.children(visual_id)[0];
		let toolbar = pane.app.ui.rect(toolbar_id).raw();
		let first = pane.app.ui.rect(first_id).raw();
		let top = pane.app.ui.rect(root).raw();
		assert!(toolbar.h <= first.h + 0.5, "the controls fit within one code line");
		assert!(
			(toolbar.y - first.y).abs() < 0.5,
			"the controls share the first code line: no header band"
		);
		assert!((first.y - top.y).abs() < 0.5, "code starts at the segment's top edge");
		let toggle = with_class(&pane, "sf-shell-view-toggle")[0];
		assert!(
			pane
				.app
				.ui
				.attr(toggle, "aria-label")
				.and_then(|value| value.text())
				.is_some()
		);
		assert!(
			pane
				.app
				.ui
				.attr(toggle, "title")
				.and_then(|value| value.text())
				.is_some()
		);
		assert!(!with_class(&pane, "sf-shell-annotation").is_empty());
		assert!(with_class(&pane, "sf-shell-watches").is_empty());
		assert!(all(&pane, ".sf-shell-original .sf-shell-annotation").is_empty());
		assert!(!pane.app.ui.text_content(root).contains('✓'));
		if view == "raw" {
			assert!(with_class(&pane, "sf-shell-original").is_empty());
			let lines: Vec<String> = all(&pane, ".sf-shell-visual .sf-shell-row")
				.iter()
				.map(|row| {
					let text = shell_code(&pane, *row);
					pane
						.app
						.ui
						.children(text)
						.iter()
						.filter(|span| pane.app.ui.has_class(**span, "sf-shell-segment"))
						.map(|span| pane.app.ui.text_content(*span))
						.collect()
				})
				.collect();
			assert_eq!(
				lines.join("\n"),
				"ROOT='🌍 café'\nfor f in a b; do\n  curl -fsS \"https://example.test/$f\" | jq \
				 '.ok'\ndone\nfalse | true\nprintf 'ready\\n'\nROOT='finished'\n"
			);
		} else {
			assert!(!with_class(&pane, "sf-shell-original").is_empty());
			assert!(only_text(&pane, ".sf-shell-visual").contains("print("));
		}
	}
}

#[test]
fn shell_dev_null_badge_draws_an_icon_instead_of_the_emoji() {
	let mut presentation = shell_presentation(0);
	presentation["rows"][0]["segments"]
		.as_array_mut()
		.expect("segments")
		.push(json!({"text": " 🔇 err", "node": "0:0:1", "style": "redir badge badge-discard-err"}));
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "cmd", "k": "shell", "p": {"presentation": presentation}})]);
	pane.sync();
	let [badge] = all(&pane, ".sf-shell-visual .sv-badge")[..] else {
		panic!("one badge")
	};
	assert!(!pane.app.ui.text_content(badge).contains('🔇'));
	assert_eq!(all(&pane, ".sv-badge > .ico").len(), 1);
	assert!(pane.app.ui.attr(badge, "aria-label").is_some(), "the icon's stream is named");
}

#[test]
fn shell_running_parts_and_inner_failures_are_distinct_from_parent_scope() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "cmd", "k": "shell", "p": {"presentation": shell_presentation(1)}})]);
	let root = pane.el("cmd").expect("shell");
	assert!(pane.app.ui.has_class(root, "sv-running"));
	let rows = with_class(&pane, "sf-shell-row");
	let loop_head = rows
		.iter()
		.find(|row| pane.app.ui.text_content(shell_code(&pane, **row)) == "for f in [\"a\", \"b\"]:")
		.expect("loop head");
	assert!(
		!pane.app.ui.has_class(*loop_head, "active"),
		"running parent does not brighten its scope"
	);
	let active: Vec<_> = with_class(&pane, "sf-shell-segment")
		.into_iter()
		.filter(|el| pane.app.ui.has_class(*el, "active"))
		.map(|el| pane.app.ui.text_content(el))
		.collect();
	assert!(active.iter().any(|s| s == "jq"));
	assert!(!active.iter().any(|s| s == "curl"));
	assert!(
		!with_class(&pane, "sf-shell-part-g").is_empty(),
		"a failed stage remains visible in an ok pipeline"
	);
	assert_eq!(
		with_class(&pane, "sf-shell-playhead")
			.iter()
			.filter(|el| !pane.app.ui.text_content(**el).is_empty())
			.count(),
		1,
		"one playhead across split panes"
	);
	assert!(
		with_class(&pane, "sf-shell-g")
			.iter()
			.all(|el| !pane.app.ui.text_content(*el).contains('×')),
		"successful governing rows remain unmarked"
	);
}

#[test]
fn shell_ordinary_code_click_and_drag_select_text_without_actions_or_decorations() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "cmd", "k": "shell", "p": {"presentation": shell_presentation(1)}})]);
	pane.sync();
	pane.events();
	let code = all(&pane, ".sf-shell-visual .sf-shell-segment.tk-function[data-node='0:0:31']")[0];
	assert!(pane.app.ui.attr(code, "tabindex").is_none());
	assert!(pane.app.ui.attr(code, "role").is_none());
	pane.click(code);
	assert!(
		pane
			.events()
			.iter()
			.all(|event| event["act"] != "shell-viz"),
		"ordinary code clicks do not select/expand AST nodes"
	);
	let rect = pane.app.ui.rect(code).raw();
	let start = Vec2::new(rect.x + 0.5, rect.center().y);
	let end = Vec2::new(rect.max().x - 0.5, start.y);
	pane.press(start, 1);
	pane.move_to(end);
	pane.release(end);
	assert!(
		!stencil_ui::input::selection_text(&pane.app.ui).is_empty(),
		"ordinary document text selection survives drag"
	);
	assert!(
		pane
			.events()
			.iter()
			.all(|event| event["act"] != "shell-viz")
	);
	assert!(all(&pane, ".sf-shell-segment.selected, .sf-shell-row.selected").is_empty());
	assert_eq!(only_text(&pane, ".sf-shell-details"), "");
}

#[test]
fn shell_replay_stays_in_the_inspector() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "cmd", "k": "shell", "p": {"presentation": shell_presentation(1)}})]);
	pane.sync();
	assert!(
		with_class(&pane, "sf-shell-control").is_empty(),
		"no playback controls in an ordinary card"
	);
	pane.frame(json!([["set", "cmd", {"inspector": true}]]));
	pane.sync();
	assert!(pane.shown(with_class(&pane, "sf-shell-replay")[0]));
	assert!(!with_class(&pane, "sf-shell-control").is_empty());
	pane.frame(json!([["set", "cmd", {"inspector": false}]]));
	pane.sync();
	assert!(
		with_class(&pane, "sf-shell-replay").is_empty()
			&& with_class(&pane, "sf-shell-control").is_empty()
	);
}

#[test]
fn shell_long_command_lines_wrap_inside_the_segment() {
	let mut pane = Pane::new();
	let mut presentation = shell_presentation(1);
	presentation["preferences"]["split"] = json!(false);
	presentation["running"] = json!(false);
	let long = format!("curl -fsS {}", "https://example.test/a/long/path ".repeat(14));
	presentation["rows"] = json!([
		{"id":"long","depth":1,"role":"stmt","segments":[{"text":long,"style":"cmd"}],"effects":[]},
		{"id":"next","depth":0,"role":"stmt","segments":[{"text":"echo done"}],"effects":[]}
	]);
	pane.main(&[json!({"id":"cmd","k":"shell","p":{"presentation":presentation}})]);
	pane.sync();
	let rows = with_class(&pane, "sf-shell-row");
	let visual_id = with_class(&pane, "sf-shell-visual")[0];
	let text_id = shell_code(&pane, rows[0]);
	let visual = pane.app.ui.rect(visual_id).raw();
	let text = pane.app.ui.rect(text_id).raw();
	let next = pane.app.ui.rect(rows[1]).raw();
	assert!(pane.app.ui.rect(rows[0]).raw().h >= next.h * 2.0 - 0.5, "a long line wraps");
	assert!(text.x + text.w <= visual.x + visual.w + 0.5, "no sideways overflow");
}

#[test]
fn shell_first_row_code_notes_and_meta_stop_before_the_controls() {
	for (width, view, short_value) in [
		(800.0, "pseudo", None),
		(440.0, "pseudo", None),
		(440.0, "raw", None),
		(440.0, "pseudo", Some("two")),
	] {
		let mut pane = Pane::new();
		pane.app.ui.set_viewport(width, 600.0, 1.0);
		let mut presentation = shell_presentation(1);
		presentation["preferences"]["split"] = json!(false);
		presentation["preferences"]["view"] = json!(view);
		presentation["running"] = json!(false);
		let recorded = short_value.map_or_else(
			|| format!("/var/folders/06/{}", "v170c6d5gjftkvfr7hzxynw0000gn/".repeat(4)),
			str::to_owned,
		);
		presentation["rows"] = json!([
			{"id":"head","depth":0,"role":"head","node":"0:0:1","segments":[{"text":"for item in [\"one\", \"two\"]:","style":"kw"}],"effects":[],"meta":"↻ 2",
			 "annotations":[{"name":"item","value":recorded,"scope":"global"}]},
			{"id":"body","depth":1,"role":"stmt","segments":[{"text":"print(item)"}],"effects":[],"meta":"↻ 2"}
		]);
		pane.main(&[json!({"id":"cmd","k":"shell","p":{"presentation":presentation}})]);
		pane.sync();
		let toolbar_id = with_class(&pane, "sf-shell-toolbar")[0];
		let rows = with_class(&pane, "sf-shell-row");
		let meta_id = pane.child(rows[0], "sf-shell-m");
		let notes_id = pane.child(pane.child(rows[0], "sf-shell-line"), "sf-shell-annotations");
		let name_id =
			all(&pane, ".sf-shell-row[data-row='visual/head'] [data-watch='item'] .tk-variable")[0];
		let value_id =
			all(&pane, ".sf-shell-row[data-row='visual/head'] [data-watch='item'] .tk-string")[0];
		let text_id = shell_code(&pane, rows[0]);
		let toolbar = pane.app.ui.rect(toolbar_id).raw();
		let row = pane.app.ui.rect(rows[0]).raw();
		let (meta, notes, name, text) = (
			pane.app.ui.rect(meta_id).raw(),
			pane.app.ui.rect(notes_id).raw(),
			pane.app.ui.rect(name_id).raw(),
			pane.app.ui.rect(text_id).raw(),
		);
		assert!((toolbar.y - row.y).abs() < 0.5, "{width}/{view}: the controls sit on the first row");
		let toggle_id = with_class(&pane, "sf-shell-view-toggle")[0];
		let toggle = pane.app.ui.rect(toggle_id).raw();
		assert!(
			toggle.x >= toolbar.x - 0.5,
			"{width}/{view}: the switch fits the room the first row leaves: {toggle:?} in {toolbar:?}"
		);
		for (part, rect) in [("code", text), ("notes", notes), ("meta", meta)] {
			assert!(
				rect.x + rect.w <= toolbar.x + 0.5,
				"{width}/{view}: first-row {part} ends before the controls"
			);
		}
		assert!(meta.w > 0.0, "{width}/{view}: the first row's meta stays visible");
		assert!(
			name.w > 0.0 && name.x + name.w <= notes.x + notes.w + 0.5,
			"{width}/{view}: a crowded note keeps its name"
		);
		let value = pane.app.ui.rect(value_id).raw();
		let visible_value = (value.x + value.w).min(notes.x + notes.w) - value.x;
		assert!(
			visible_value >= name.w / 4.0 - 0.5,
			"{width}/{view}: the setter value retains at least one visible character"
		);
		if short_value.is_some() {
			assert!(
				value.x + value.w <= notes.x + notes.w + 0.5,
				"a short setter value is fully visible: notes={notes:?}, name={name:?}, \
				 value={value:?}, code={text:?}, toolbar={toolbar:?}"
			);
		}
		let below_id = pane.child(rows[1], "sf-shell-m");
		let below = pane.app.ui.rect(below_id).raw();
		assert!(below.x + below.w > toolbar.x, "{width}/{view}: later rows keep the full width");
	}
}

#[test]
fn shell_crowded_phone_row_wraps_its_notes_under_the_code_instead_of_narrowing_it() {
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(390.0, 800.0, 1.0);
	let mut presentation = shell_presentation(1);
	presentation["preferences"]["split"] = json!(false);
	presentation["preferences"]["view"] = json!("pseudo");
	presentation["running"] = json!(false);
	let write = json!({"glyph":"✎","label":"Writes","why":"creates files"});
	let notes: Vec<Value> = (0..3)
		.map(|i| json!({"name":"BENCH_FILE","value":format!("/tmp/zzreal/session-{i}.jsonl"),"scope":"global"}))
		.collect();
	presentation["rows"] = json!([
		{"id":"head","depth":0,"role":"stmt","segments":[{"text":"mkdir -p /tmp/zzreal and cp /Users/can/.omp/agent/sessions/one.jsonl /tmp/zzreal/","style":"cmd"}],
		 "effects":[write.clone(), write.clone(), write],"meta":"1.96s","annotations":notes},
		{"id":"tail","depth":0,"role":"stmt","segments":[{"text":"echo done"}],"effects":[],"meta":"0.01s",
		 "annotations":[{"name":"i","value":"3","scope":"global"}]}
	]);
	pane.main(&[json!({"id":"cmd","k":"shell","p":{"presentation":presentation}})]);
	pane.sync();
	let rows = with_class(&pane, "sf-shell-row");
	let line_of = |row| pane.child(row, "sf-shell-line");
	let parts = |row| (shell_code(&pane, row), pane.child(line_of(row), "sf-shell-annotations"));
	let ((head_code, head_notes), (tail_code, tail_notes)) = (parts(rows[0]), parts(rows[1]));
	let head_line = line_of(rows[0]);
	let first = all(&pane, ".sf-shell-row[data-row='visual/head'] .sf-shell-annotation");
	let first_name =
		all(&pane, ".sf-shell-row[data-row='visual/head'] .sf-shell-annotation .tk-variable")[0];
	let ui = &mut pane.app.ui;
	let (line, code, notes) =
		(ui.rect(head_line).raw(), ui.rect(head_code).raw(), ui.rect(head_notes).raw());
	assert!(code.w >= line.w - 0.5, "the code keeps the whole line: {code:?} in {line:?}");
	assert!(notes.y >= code.y + code.h - 0.5, "the notes wrap under the code");
	let name = ui.rect(first_name).raw();
	assert!(name.x + name.w <= notes.x + notes.w + 0.5, "the first note keeps its name");
	// Notes that don't fit wrap out of the box's one line: those it shows sit
	// side by side, whole, never cut at its edge or over one another.
	let shown: Vec<_> = first
		.iter()
		.map(|&note| ui.rect(note).raw())
		.filter(|note| note.y < notes.y + notes.h - 0.5)
		.collect();
	assert!(
		shown.array_windows().all(|&[a, b]| b.x >= a.x + a.w - 0.5)
			&& shown
				.iter()
				.all(|note| note.x + note.w <= notes.x + notes.w + 0.5),
		"shown notes fit side by side: {shown:?} in {notes:?}"
	);
	let (code, notes) = (ui.rect(tail_code).raw(), ui.rect(tail_notes).raw());
	assert!(
		(notes.y - code.y).abs() < 0.5 && notes.x >= code.x + code.w,
		"notes that fit stay beside their code"
	);
}

#[test]
fn shell_command_preview_clamps_drawn_lines_below_the_controls_and_opens_on_click_and_enter() {
	let line_rows = |n: usize| -> Value {
		Value::Array((0..n).map(|i| json!({"id": format!("r{i}"), "depth": 0, "role": "stmt", "segments": [{"text": format!("echo {i}")}], "effects": []})).collect())
	};
	let mut presentation = shell_presentation(1);
	presentation["preferences"]["split"] = json!(false);
	presentation["running"] = json!(false);
	presentation["rows"] = line_rows(10);
	let mut pane = Pane::new();
	pane.main(&[
		json!({"id":"cmd","k":"shell","p":{"presentation":presentation,"preview":{"lines":6}}}),
	]);
	pane.sync();
	let root = pane.el("cmd").expect("shell");
	let more = with_class(&pane, "sf-shell-more")[0];
	let panes = with_class(&pane, "sf-shell-panes")[0];
	let toolbar = with_class(&pane, "sf-shell-toolbar")[0];
	let first = with_class(&pane, "sf-shell-row")[0];
	assert!(pane.app.ui.has_class(root, "clamped"));
	assert!(pane.shown(more));
	assert_eq!(pane.app.ui.text_content(more), "Expand");
	assert_eq!(
		pane
			.app
			.ui
			.attr(more, "aria-expanded")
			.and_then(|value| value.text())
			.as_deref(),
		Some("false")
	);
	let line = pane.app.ui.rect(first).raw().h;
	let clipped = pane.app.ui.rect(panes).raw().h;
	assert!(clipped > 5.5 * line && clipped < 6.5 * line, "six drawn command lines show");
	let (bar, row) = (pane.app.ui.rect(toolbar).raw(), pane.app.ui.rect(first).raw());
	assert!(
		pane.shown(toolbar) && (bar.y - row.y).abs() < 0.5,
		"the controls stay on the first code line, unclipped"
	);
	pane.click(more);
	pane.sync();
	assert!(!pane.app.ui.has_class(root, "clamped"), "the hidden tail is reachable");
	let open = pane.app.ui.rect(panes).raw().h;
	assert!(open > 9.5 * line, "every line shows once expanded");
	assert_eq!(
		pane
			.app
			.ui
			.attr(more, "aria-expanded")
			.and_then(|value| value.text())
			.as_deref(),
		Some("true")
	);
	pane.app.ui.focus(more);
	pane.app.ui.handle_input(InputEvent::KeyDown {
		key:      stencil_ui::Key::Enter,
		mods:     Modifiers::default(),
		repeat:   false,
		physical: Default::default(),
	});
	pane.sync();
	assert!(pane.app.ui.has_class(root, "clamped"), "Enter folds it again");
	// One long wrapped line counts as the lines it draws.
	let long = format!("curl -fsS {}", "https://example.test/a/long/path ".repeat(40));
	presentation["rows"] =
		json!([{"id":"long","depth":0,"role":"stmt","segments":[{"text":long}],"effects":[]}]);
	pane.frame(json!([["set","cmd",{"presentation":presentation}]]));
	pane.sync();
	assert!(pane.app.ui.has_class(root, "clamped") && pane.shown(more));
	// A short command keeps every line and no button.
	presentation["rows"] = line_rows(3);
	pane.frame(json!([["set","cmd",{"presentation":presentation}]]));
	pane.sync();
	assert!(!pane.app.ui.has_class(root, "clamped") && !pane.shown(more));
	// The inspector is never clamped.
	presentation["rows"] = line_rows(10);
	pane.frame(json!([["set","cmd",{"presentation":presentation,"inspector":true}]]));
	pane.sync();
	assert!(!pane.app.ui.has_class(root, "clamped") && !pane.shown(more));
}

/// One-statement shell rows at `(depth, text)`.
fn shell_rows(rows: &[(u64, &str)]) -> Value {
	rows.iter()
		.enumerate()
		.map(|(i, (depth, text))| {
			json!({"id": format!("r{i}"), "depth": depth, "role": "stmt", "segments": [{"text": text}], "effects": []})
		})
		.collect()
}

/// The code of the visual rows a clamped shell shows (over half of each row
/// inside the panes' clip).
fn shell_visible(pane: &mut Pane) -> Vec<String> {
	let panes = with_class(pane, "sf-shell-panes")[0];
	let clip = pane.app.ui.rect(panes).raw();
	let mut shown = Vec::new();
	for row in all(pane, ".sf-shell-visual > .sf-shell-row") {
		let r = pane.app.ui.rect(row).raw();
		if (r.y + r.h).min(clip.y + clip.h) - r.y.max(clip.y) > r.h / 2.0 {
			let code = shell_code(pane, row);
			shown.push(pane.app.ui.text_content(code));
		}
	}
	shown
}

#[test]
fn shell_streaming_command_keeps_full_ink_and_follows_its_write_head() {
	let mut presentation = shell_presentation(1);
	presentation["preferences"]["split"] = json!(false);
	// An unstarted trace: executing, but no record yet.
	presentation["running"] = json!(false);
	presentation["executing"] = json!(true);
	presentation["timeline"]["length"] = json!(0);
	presentation["timeline"]["cursor"] = json!(0);
	let lines: Vec<String> = (0..12).map(|i| format!("echo {i}")).collect();
	let rows: Vec<(u64, &str)> = lines.iter().map(|l| (0, l.as_str())).collect();
	presentation["rows"] = shell_rows(&rows);
	let mut pane = Pane::new();
	pane.main(&[json!({"id":"cmd","k":"shell","p":{
		"presentation": presentation, "preview": {"lines": 6}, "stream": true
	}})]);
	pane.sync();
	let root = pane.el("cmd").expect("shell");
	assert!(pane.app.ui.has_class(root, "clamped"));
	assert!(!pane.app.ui.has_class(root, "sv-running"), "nothing ran: nothing dims");
	let shown = shell_visible(&mut pane);
	assert_eq!(shown.last().map(String::as_str), Some("echo 11"), "the write head shows: {shown:?}");
	assert!(!shown.iter().any(|l| l == "echo 0"), "the first lines scrolled away: {shown:?}");
	assert_eq!(only_text(&pane, ".sf-shell-more"), "Expand", "no count for a moving window");
	// Arguments complete, not run yet: back to the top (gliding).
	pane.frame(json!([["set", "cmd", {"stream": false}]]));
	pane.sync();
	elapse(&mut pane, 250.0);
	let shown = shell_visible(&mut pane);
	assert_eq!(shown.first().map(String::as_str), Some("echo 0"), "{shown:?}");
}

#[test]
fn shell_streaming_row_splices_preserve_source_spans_and_selection() {
	let mut presentation = shell_presentation(1);
	presentation["preferences"]["split"] = json!(false);
	presentation["running"] = json!(false);
	presentation["rows"] = shell_rows(&[(0, "echo retained"), (0, "obsolete"), (0, "later")]);
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "cmd", "k": "shell", "p": {
		"presentation": presentation, "stream": true
	}})]);
	pane.sync();
	let visual = |pane: &Pane| all(pane, ".sf-shell-visual > .sf-shell-row");
	let rows = visual(&pane);
	let segment = all(&pane, "[data-row='visual/r0'] .sf-shell-segment")[0];
	let rect = pane.app.ui.rect(segment).raw();
	let start = Vec2::new(rect.x + 0.5, rect.center().y);
	let end = Vec2::new(rect.max().x - 0.5, start.y);
	pane.press(start, 1);
	pane.move_to(end);
	pane.release(end);
	let selected = stencil_ui::input::selection_text(&pane.app.ui);
	assert!(!selected.is_empty());

	let values = presentation["rows"].as_array_mut().expect("rows");
	values.push(json!({"id": "r3", "segments": [{"text": "appended"}]}));
	values[0]["annotations"] = json!([{"name": "WATCH", "value": "new"}]);
	values[0]["state"] = json!("ok");
	pane.frame(json!([["set", "cmd", {"presentation": presentation}]]));
	pane.sync();
	let extended = visual(&pane);
	assert_eq!(extended[..3], rows);
	assert_eq!(all(&pane, "[data-row='visual/r0'] .sf-shell-segment"), [segment]);
	assert_eq!(only_text(&pane, "[data-row='visual/r0'] [data-watch='WATCH']"), "WATCH = new");

	let values = presentation["rows"].as_array_mut().expect("rows");
	values.swap(2, 3);
	values.remove(1);
	pane.frame(json!([["set", "cmd", {"presentation": presentation}]]));
	pane.sync();
	assert_eq!(visual(&pane), [rows[0], extended[3], rows[2]]);
	assert!(!pane.app.ui.contains(rows[1]));
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), selected);
}

#[test]
fn shell_running_loop_holds_the_preview_until_the_playhead_leaves_it() {
	let mut presentation = json!({"running": true, "rows": shell_rows(&[
		(0, "echo start"),
		(0, "echo ready"),
		(0, "for i in 1 2 3:"),
		(1, "echo a"),
		(1, "echo b"),
		(1, "echo c"),
		(0, "echo finished"),
		(0, "echo done"),
	])});
	presentation["rows"][3]["active"] = json!(true);
	let mut pane = Pane::new();
	pane.main(&[
		json!({"id":"cmd","k":"shell","p":{"presentation": presentation, "preview": {"lines": 6}}}),
	]);
	pane.sync();
	let initial = shell_visible(&mut pane);
	assert_eq!(initial.last().map(String::as_str), Some("echo c"));
	let mut step = |from: usize, to: usize| {
		presentation["rows"][from]["active"] = json!(false);
		presentation["rows"][to]["active"] = json!(true);
		pane.frame(json!([["set", "cmd", {"presentation": presentation}]]));
		pane.sync();
		elapse(&mut pane, 250.0);
		shell_visible(&mut pane)
	};
	for (from, to) in [(3, 4), (4, 5), (5, 3)] {
		assert_eq!(step(from, to), initial, "loop step {from} → {to} moved the preview");
	}
	assert_eq!(step(3, 7).last().map(String::as_str), Some("echo done"));
	assert_eq!(step(7, 0), initial, "follow the playhead back above the window");
}

/// A pin that shortens the view can push the playhead out of it; the preview
/// then follows it for good instead of ending on another scope's pin.
#[test]
fn shell_running_preview_settles_when_a_pin_hides_the_playhead() {
	let mut presentation = json!({"running": true, "rows": shell_rows(&[
		(0, "r0"),
		(0, "r1"),
		(0, "r2"),
		(0, "for i in 1 2 3:"),
		(1, "r4"),
		(1, "r5"),
		(0, "r6"),
		(0, "r7"),
		(0, "r8"),
		(0, "r9"),
		(0, "r10"),
		(0, "r11"),
	])});
	presentation["rows"][6]["active"] = json!(true);
	let mut pane = Pane::new();
	pane.main(&[
		json!({"id":"cmd","k":"shell","p":{"presentation": presentation, "preview": {"lines": 6}}}),
	]);
	pane.sync();
	assert_eq!(all(&pane, ".sf-shell-pins > .sf-shell-row").len(), 1, "the loop's head pins");
	presentation["rows"][6]["active"] = json!(false);
	presentation["rows"][9]["active"] = json!(true);
	pane.frame(json!([["set", "cmd", {"presentation": presentation}]]));
	pane.sync();
	elapse(&mut pane, 250.0);
	assert_eq!(shell_visible(&mut pane), ["r6", "r7", "r8", "r9", "r10", "r11"]);
	assert!(all(&pane, ".sf-shell-pins > .sf-shell-row").is_empty());
}

#[test]
fn shell_running_command_follows_its_playhead_under_at_most_two_pinned_heads() {
	let mut presentation = shell_presentation(1);
	presentation["preferences"]["split"] = json!(false);
	let mut rows =
		vec![(0, "for a in x:"), (1, "for b in x:"), (2, "for c in x:"), (3, "for d in x:")];
	let leaves: Vec<String> = (0..10).map(|i| format!("leaf {i}")).collect();
	rows.extend(leaves.iter().map(|l| (4, l.as_str())));
	rows.push((0, "echo done"));
	presentation["rows"] = shell_rows(&rows);
	presentation["rows"][11]["active"] = json!(true);
	presentation["rows"][11]["state"] = json!("running");
	let mut pane = Pane::new();
	pane.main(&[
		json!({"id":"cmd","k":"shell","p":{"presentation": presentation, "preview": {"lines": 6}}}),
	]);
	pane.sync();
	let root = pane.el("cmd").expect("shell");
	let shown = shell_visible(&mut pane);
	assert!(shown.iter().any(|l| l == "leaf 7"), "the playhead's row shows: {shown:?}");
	let pins: Vec<String> = all(&pane, ".sf-shell-pins > .sf-shell-row")
		.into_iter()
		.map(|row| pane.app.ui.text_content(shell_code(&pane, row)))
		.collect();
	assert_eq!(pins, ["for c in x:", "for d in x:"], "the innermost two of four heads");
	let [row, pins_el, panes_el, toolbar, first_pin] = [
		with_class(&pane, "sf-shell-row")[0],
		with_class(&pane, "sf-shell-pins")[0],
		with_class(&pane, "sf-shell-panes")[0],
		with_class(&pane, "sf-shell-toolbar")[0],
		all(&pane, ".sf-shell-pins > .sf-shell-row")[0],
	];
	let line = pane.app.ui.rect(row).raw().h;
	let (pinned, panes) = (pane.app.ui.rect(pins_el).raw(), pane.app.ui.rect(panes_el).raw());
	assert!(
		(pinned.h + panes.h - 6.0 * line).abs() < 0.5 * line && shown.len() == 4,
		"pins and window share the six lines, four for the commands: {shown:?}"
	);
	let (bar, first) = (pane.app.ui.rect(toolbar).raw(), pane.app.ui.rect(first_pin).raw());
	assert!((bar.y - first.y).abs() < 0.5, "the controls sit on the first pin");
	assert_eq!(all(&pane, ".sf-shell-pins .sf-shell-tools-gap").len(), 1, "which keeps their room");
	// Ended with a failure: the window parks on it.
	presentation["running"] = json!(false);
	presentation["executing"] = json!(false);
	presentation["rows"][11]["active"] = json!(false);
	presentation["rows"][11]["state"] = json!("ok");
	presentation["rows"][5]["state"] = json!("fail");
	pane.frame(json!([["set", "cmd", {"presentation": presentation}]]));
	pane.sync();
	elapse(&mut pane, 250.0);
	let shown = shell_visible(&mut pane);
	assert!(shown.iter().any(|l| l == "leaf 1"), "the failed row shows: {shown:?}");
	// Ended cleanly: back to the top, nothing pinned.
	presentation["rows"][5]["state"] = json!("ok");
	pane.frame(json!([["set", "cmd", {"presentation": presentation}]]));
	pane.sync();
	elapse(&mut pane, 250.0);
	assert_eq!(shell_visible(&mut pane).first().map(String::as_str), Some("for a in x:"));
	assert!(all(&pane, ".sf-shell-pins > .sf-shell-row").is_empty());
	assert!(pane.app.ui.has_class(root, "sv-below") && !pane.app.ui.has_class(root, "sv-above"));
}

#[test]
fn shell_in_a_run_box_is_the_command_segment_over_one_output_segment() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id":"run","k":"col","p":{"role":"omp.run","gap":"none"},"c":[
		{"id":"cmd","k":"shell","p":{"role":"omp.tool.bash.command","presentation":shell_presentation(8)}},
		{"id":"out","k":"ansi","p":{"role":"omp.tool.bash.output","text":"true\nready\n","follow":true}}
	]})]);
	pane.sync();
	assert!(
		with_class(&pane, "sf-shell-output").is_empty(),
		"the shell never repeats the run's output"
	);
	let (cmd, out) = (pane.el("cmd").expect("shell"), pane.el("out").expect("output"));
	assert_eq!(pane.app.ui.parent(cmd), pane.app.ui.parent(out), "siblings in the one run box");
	assert!(
		pane.app.ui.rect(cmd).raw().y + pane.app.ui.rect(cmd).raw().h
			<= pane.app.ui.rect(out).raw().y + 0.5,
		"command segment, then output segment"
	);
}

#[test]
fn shell_structural_line_endings_do_not_double_source_rows_or_erase_heredoc_lines() {
	let mut pane = Pane::new();
	let mut presentation = shell_presentation(1);
	presentation["preferences"]["split"] = json!(false);
	presentation["running"] = json!(false);
	presentation["rows"] = json!([
		{"id":"line","depth":0,"role":"raw","segments":[{"text":"echo a\n"}],"effects":[]},
		{"id":"blank","depth":0,"role":"raw","segments":[{"text":"\n"}],"effects":[]},
		{"id":"heredoc","depth":0,"role":"document","segments":[{"text":"alpha\nbeta\n","language":"text"}],"effects":[]},
		{"id":"intentional","depth":0,"role":"raw","segments":[{"text":"tail\n\n"}],"effects":[]}
	]);
	pane.main(&[json!({"id":"cmd","k":"shell","p":{"presentation":presentation}})]);
	pane.sync();
	let rows = with_class(&pane, "sf-shell-row");
	let code = |row| pane.app.ui.text_content(shell_code(&pane, row));
	assert_eq!(code(rows[0]), "echo a");
	assert_eq!(code(rows[1]), "");
	assert_eq!(code(rows[2]), "alpha\nbeta");
	assert_eq!(code(rows[3]), "tail\n");
	let first = pane.app.ui.rect(rows[0]).raw();
	let blank = pane.app.ui.rect(rows[1]).raw();
	assert!((blank.y - first.y - first.h).abs() < 0.5, "no injected row gaps");
	assert!((blank.h - first.h).abs() < 0.5, "intentional empty rows still occupy one line");
	let document = pane.app.ui.rect(rows[2]).raw();
	assert!(
		document.h >= first.h * 1.8 && document.h <= first.h * 2.2,
		"heredoc interior newlines are preserved exactly once"
	);
}

#[test]
fn shell_fast_completion_decay_keeps_one_execution_anchor_across_patches_and_settles_at_500ms() {
	let mut pane = Pane::new();
	pane.main(&[
		json!({"id":"cmd","k":"shell","p":{"presentation":shell_presentation(1),"replayEpoch":0}}),
	]);
	pane.sync();
	pane.frame(json!([["set","cmd",{"presentation":shell_presentation(12),"replayEpoch":0}]]));
	pane.sync();
	assert!(
		!with_class(&pane, "sf-shell-trail").is_empty(),
		"fast commands remain visible between producer frames"
	);
	elapse(&mut pane, 200.0);
	pane.app.ui.run_callbacks();
	let mut retokenized = shell_presentation(13);
	for row in retokenized["rows"].as_array_mut().unwrap() {
		if row["id"] != "assignment" {
			continue;
		}
		for segment in row["segments"].as_array_mut().unwrap() {
			if segment["node"].is_string() {
				segment["executionNode"] = segment["node"].clone();
				segment["node"] = json!("0:0:91");
			}
		}
	}
	pane.frame(json!([["set","cmd",{"presentation":retokenized,"replayEpoch":0}]]));
	pane.sync();
	let span =
		all(&pane, ".sf-shell-visual .sf-shell-row[data-row='visual/assignment'] .sf-shell-trail")[0];
	assert_eq!(
		pane
			.app
			.ui
			.node(span)
			.style()
			.computed
			.get(Property::AnimationDelay),
		&css::Value::Times([-0.2].into()),
		"row patches resume, not restart, the same execution"
	);
	elapse(&mut pane, 100.0);
	pane.app.ui.run_callbacks();
	pane.frame(json!([["set","cmd",{"presentation":shell_presentation(14),"replayEpoch":0}]]));
	pane.sync();
	let root = pane.el("cmd").expect("shell");
	assert!(pane.app.ui.has_class(root, "sv-trailing"));
	assert!(!pane.app.ui.has_class(root, "sv-running"));
	elapse(&mut pane, 199.0);
	pane.app.ui.run_callbacks();
	assert!(!with_class(&pane, "sf-shell-trail").is_empty(), "the decay is still active at499ms");
	elapse(&mut pane, 1.0);
	pane.app.ui.run_callbacks();
	pane.app.ui.update(pane.now);
	assert!(with_class(&pane, "sf-shell-trail").is_empty(), "the decay ends exactly at500ms");
	assert!(
		!pane.app.ui.has_class(root, "sv-trailing"),
		"a finished transcript returns to readable settled brightness"
	);
}

#[test]
fn shell_playback_uses_active_leaf_dimming_and_the_same_500ms_completion_identity() {
	let mut pane = Pane::new();
	let mut playing = shell_presentation(1);
	playing["preferences"]["playing"] = json!(true);
	playing["preferences"]["cursor"] = json!(31);
	playing["executing"] = json!(false);
	pane.main(&[
		json!({"id":"cmd","k":"shell","p":{"presentation":playing,"inspector":true,"replayEpoch":0}}),
	]);
	pane.sync();
	let root = pane.el("cmd").expect("shell");
	assert!(pane.app.ui.has_class(root, "sv-running"));
	assert_eq!(
		with_class(&pane, "sf-shell-playhead")
			.iter()
			.filter(|el| !pane.app.ui.text_content(**el).is_empty())
			.count(),
		1
	);
	let mut ended = shell_presentation(14);
	ended["preferences"]["playing"] = json!(true);
	ended["preferences"]["cursor"] = json!(32);
	ended["timeline"]["cursor"] = json!(32);
	pane.frame(json!([["set","cmd",{"presentation":ended,"replayEpoch":0}]]));
	pane.sync();
	assert!(
		!with_class(&pane, "sf-shell-trail").is_empty(),
		"actual playback completion, not just Play pressed state, drives visual feedback"
	);
	assert_eq!(only_text(&pane, ".sf-shell-seek"), "");
}

#[test]
fn shell_trails_skip_ancient_mounts_and_explicit_seek_history() {
	let mut history = Pane::new();
	history.main(&[
		json!({"id":"cmd","k":"shell","p":{"presentation":shell_presentation(14),"replayEpoch":0}}),
	]);
	history.sync();
	assert!(
		with_class(&history, "sf-shell-trail").is_empty(),
		"historical mounts never replay ancient completions"
	);
	let mut fast_live = Pane::new();
	fast_live.main(&[json!({"id":"cmd","k":"shell","p":{"presentation":shell_presentation(14),"replayEpoch":0,"liveOrigin":true}})]);
	fast_live.sync();
	assert!(
		!with_class(&fast_live, "sf-shell-trail").is_empty(),
		"an actual observed live run that completed before its first snapshot still trails"
	);
	let trails = with_class(&fast_live, "sf-shell-trail");
	fast_live.frame(
		json!([["set","cmd",{"presentation":shell_presentation(14),"replayEpoch":0,"liveOrigin":true}]]),
	);
	fast_live.sync();
	assert_eq!(
		with_class(&fast_live, "sf-shell-trail"),
		trails,
		"identical completion snapshots do not restart/remount trails"
	);
	let mut live = Pane::new();
	live.main(&[
		json!({"id":"cmd","k":"shell","p":{"presentation":shell_presentation(1),"replayEpoch":0}}),
	]);
	live.sync();
	live.frame(json!([["set","cmd",{"presentation":shell_presentation(12),"replayEpoch":0}]]));
	live.sync();
	assert!(!with_class(&live, "sf-shell-trail").is_empty());
	live.frame(json!([["set","cmd",{"presentation":shell_presentation(15),"replayEpoch":1}]]));
	live.sync();
	assert!(
		with_class(&live, "sf-shell-trail").is_empty(),
		"seek/reset invalidates retained animation anchors"
	);
	assert!(
		!live
			.app
			.ui
			.has_class(live.el("cmd").expect("shell"), "sv-trailing")
	);
}

#[test]
fn shell_dimming_preserves_syntax_hues_with_one_opacity_layer() {
	let mut pane = Pane::new();
	let mut presentation = shell_presentation(1);
	pane.main(&[json!({"id": "cmd", "k": "shell", "p": {"presentation": presentation}})]);
	pane.sync();
	pane.app.ui.update(pane.now);
	let inactive =
		all(&pane, ".sf-shell-visual .sf-shell-segment.tk-function[data-node='0:0:31']")[0];
	let active = all(&pane, ".sf-shell-visual .sf-shell-segment.tk-function[data-node='0:0:32']")[0];
	let ink = pane
		.app
		.ui
		.node(inactive)
		.style()
		.computed
		.get(Property::Color)
		.clone();
	assert_eq!(
		ink,
		pane
			.app
			.ui
			.node(active)
			.style()
			.computed
			.get(Property::Color)
			.clone(),
		"inactive and active commands retain the same syntax hue"
	);
	let alpha = pane
		.app
		.ui
		.node(inactive)
		.style()
		.computed
		.number(Property::Opacity)
		.unwrap_or(1.0);
	assert!(alpha < 1.0, "inactive syntax uses opacity, not gray ink");
	assert_eq!(
		pane
			.app
			.ui
			.node(active)
			.style()
			.computed
			.number(Property::Opacity)
			.unwrap_or(1.0),
		1.0
	);
	let parent = all(&pane, ".sf-shell-visual .sf-shell-row.active .sf-shell-t")[0];
	assert_eq!(
		pane
			.app
			.ui
			.node(parent)
			.style()
			.computed
			.number(Property::Opacity)
			.unwrap_or(1.0),
		1.0,
		"no second dimming on a parent"
	);
	presentation["running"] = json!(false);
	pane.frame(json!([["set", "cmd", {"presentation": presentation}]]));
	pane.sync();
	pane.app.ui.update(pane.now);
	let inactive =
		all(&pane, ".sf-shell-visual .sf-shell-segment.tk-function[data-node='0:0:31']")[0];
	assert_eq!(
		pane
			.app
			.ui
			.node(inactive)
			.style()
			.computed
			.get(Property::Color)
			.clone(),
		ink
	);
	assert_eq!(
		pane
			.app
			.ui
			.node(inactive)
			.style()
			.computed
			.number(Property::Opacity)
			.unwrap_or(1.0),
		1.0,
		"settled executable code restores full brightness"
	);
	assert!(with_class(&pane, "sf-shell-playhead").is_empty(), "settled execution has no playhead");
}

#[test]
fn shell_rows_keep_identity_while_replay_rewinds_output_and_watches() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "cmd", "k": "shell", "p": {"presentation": shell_presentation(1), "inspector": true}})]);
	let rows = with_class(&pane, "sf-shell-row");
	let controls = with_class(&pane, "sf-shell-control");
	assert_eq!(only_text(&pane, ".sf-shell > .sf-shell-output"), "true\n");
	pane.frame(json!([["set", "cmd", {"presentation": shell_presentation(6)}]]));
	pane.sync();
	assert_eq!(with_class(&pane, "sf-shell-row"), rows);
	assert_eq!(with_class(&pane, "sf-shell-control"), controls);
	assert_eq!(only_text(&pane, ".sf-shell > .sf-shell-output"), "");
	assert_eq!(with_class(&pane, "sf-shell-annotation").len(), 1);
	assert!(
		all(&pane, ".sf-shell-segment.selected, .sf-shell-row.selected").is_empty(),
		"host selection never decorates code text"
	);
	pane.frame(json!([["set", "cmd", {"presentation": shell_presentation(8)}]]));
	pane.sync();
	assert!(
		!pane
			.app
			.ui
			.has_class(pane.el("cmd").expect("shell"), "sv-running")
	);
	assert_eq!(only_text(&pane, ".sf-shell > .sf-shell-output"), "true\nready\n");
}

#[test]
fn shell_variable_annotations_move_between_latest_setters_and_rewind_in_place() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "cmd", "k": "shell", "p": {"presentation": shell_presentation(1)}})]);
	pane.sync();
	let rows = with_class(&pane, "sf-shell-row");
	assert_eq!(all(&pane, ".sf-shell-visual [data-watch='ROOT']").len(), 1);
	assert_eq!(
		only_text(&pane, ".sf-shell-row[data-row='visual/assignment'] [data-watch='ROOT']"),
		"ROOT = 🌍 café"
	);
	assert!(
		all(&pane, ".sf-shell-row[data-row='visual/assignment-final'] [data-watch='ROOT']")
			.is_empty()
	);
	pane.frame(json!([["set", "cmd", {"presentation": shell_presentation(10)}]]));
	pane.sync();
	assert_eq!(
		with_class(&pane, "sf-shell-row"),
		rows,
		"annotation movement does not replace code rows"
	);
	assert!(
		all(&pane, ".sf-shell-row[data-row='visual/assignment'] [data-watch='ROOT']").is_empty()
	);
	assert_eq!(
		only_text(&pane, ".sf-shell-row[data-row='visual/assignment-final'] [data-watch='ROOT']"),
		"ROOT = finished"
	);
	assert_eq!(all(&pane, ".sf-shell-visual [data-watch='ROOT']").len(), 1);
	assert!(all(&pane, ".sf-shell-original .sf-shell-annotation").is_empty());
	let setter = all(&pane, ".sf-shell-visual [data-watch='ROOT']")[0];
	pane.click(setter);
	assert!(only_text(&pane, ".sf-shell-details").contains("Setter event: 40"));
	assert!(
		pane
			.events()
			.iter()
			.any(|event| event["value"] == "select:0:0:7")
	);
	pane.frame(json!([["set", "cmd", {"presentation": shell_presentation(11)}]]));
	pane.sync();
	assert_eq!(with_class(&pane, "sf-shell-row"), rows);
	assert_eq!(
		only_text(&pane, ".sf-shell-row[data-row='visual/assignment'] [data-watch='ROOT']"),
		"ROOT = 🌍 café"
	);
	assert!(
		all(&pane, ".sf-shell-row[data-row='visual/assignment-final'] [data-watch='ROOT']")
			.is_empty()
	);
	assert_eq!(
		all(&pane, ".sf-shell-visual [data-watch='ROOT']").len(),
		1,
		"replay restores exactly one scoped variable note"
	);
}

#[test]
fn shell_setter_annotation_details_expose_full_retained_value_and_scope_on_keyboard() {
	let mut pane = Pane::new();
	let mut presentation = shell_presentation(1);
	let recorded = format!("🌍{}\nsecond line", "value".repeat(20));
	presentation["rows"][0]["annotations"][0]["value"] = json!(recorded);
	presentation["rows"][0]["annotations"][0]["fullLength"] = json!(200);
	pane.main(&[json!({"id": "cmd", "k": "shell", "p": {"presentation": presentation}})]);
	pane.sync();
	let note = all(&pane, ".sf-shell-visual [data-watch='ROOT']")[0];
	let preview = pane.app.ui.text_content(note);
	assert!(preview.ends_with('…'));
	assert!(!preview.contains('\n'));
	pane.app.ui.focus(note);
	pane.app.ui.handle_input(InputEvent::KeyDown {
		key:      stencil_ui::Key::Enter,
		mods:     Modifiers::default(),
		repeat:   false,
		physical: Default::default(),
	});
	let detail = only_text(&pane, ".sf-shell-details");
	assert!(detail.contains(&recorded));
	assert!(detail.contains("Scope: global"));
	assert!(detail.contains("Original length: 200"));
	assert!(
		!detail.contains("Source UTF-16") && !detail.contains("AST node"),
		"no AST decoration: {detail}"
	);
}

#[test]
fn shell_steps_select_execution_nodes_mark_hover_and_focus_without_details() {
	let mut pane = Pane::new();
	let shell = |focus: &[&str]| {
		json!({"id": "cmd", "k": "shell", "p": {
			"presentation": shell_presentation(1), "steps": true, "focus": focus,
		}})
	};
	pane.main(&[shell(&["0:0:32"])]);
	pane.sync();
	pane.events();
	assert!(
		pane
			.app
			.ui
			.has_class(pane.el("cmd").expect("shell"), "sv-steps")
	);
	assert!(with_class(&pane, "sf-shell-node-select").is_empty(), "no gutter inspect button");
	let step =
		|pane: &Pane, exec: &str| all(pane, &format!(".sf-shell-visual [data-exec='{exec}']"));
	let attr = |pane: &Pane, el: NodeId, name: &str| {
		pane
			.app
			.ui
			.attr(el, name)
			.and_then(|value| value.text())
			.map(|text| text.to_string())
	};
	let curl = step(&pane, "0:0:31");
	assert_eq!(curl.len(), 3, "curl, its flags and its URL chip");
	let [name, flags, _] = curl[..] else {
		panic!("curl's segments")
	};
	assert_eq!(attr(&pane, name, "role").as_deref(), Some("button"));
	assert_eq!(attr(&pane, name, "tabindex").as_deref(), Some("0"));
	assert_eq!(attr(&pane, flags, "tabindex").as_deref(), Some("-1"), "one tab stop per step");
	// Every segment of step `exec` is in a run with `class` (`Some(true)`),
	// none is (`Some(false)`), or some are.
	let marked = |pane: &Pane, exec: &str, class: &str| {
		let els = step(pane, exec);
		let on = els
			.iter()
			.filter_map(|el| pane.app.ui.parent(*el))
			.filter(|run| pane.app.ui.has_class(*run, class))
			.count();
		(on == els.len() || on == 0).then_some(on > 0)
	};
	assert_eq!(marked(&pane, "0:0:32", "sv-focus"), Some(true), "the shown step is focused");
	assert_eq!(marked(&pane, "0:0:31", "sv-focus"), Some(false));
	// The pipe operator belongs to the pipeline, the row's command.
	assert!(!step(&pane, "0:0:3").is_empty());

	let rect = pane.app.ui.rect(name).raw();
	pane.move_to(Vec2::new(rect.x + 2.0, rect.center().y));
	assert_eq!(marked(&pane, "0:0:31", "sv-step-hover"), Some(true), "hover marks the step");
	assert_eq!(marked(&pane, "0:0:32", "sv-step-hover"), Some(false));

	pane.click(flags);
	let events = pane.events();
	let values: Vec<_> = events
		.iter()
		.filter(|event| event["act"] == "shell-viz")
		.map(|event| event["value"].as_str().unwrap_or_default().to_owned())
		.collect();
	assert_eq!(values, ["select:0:0:31"], "a segment selects the command running it");
	assert_eq!(only_text(&pane, ".sf-shell-details"), "", "no details panel");

	let chip = all(&pane, ".sf-shell-visual .sv-chip[data-node='0:0:31']")[0];
	pane.click(chip);
	let values: Vec<_> = pane
		.events()
		.iter()
		.filter(|event| event["act"] == "shell-viz")
		.map(|event| event["value"].as_str().unwrap_or_default().to_owned())
		.collect();
	assert_eq!(values, ["expand:0:0:31"], "an expanding chip only expands");
	assert_eq!(only_text(&pane, ".sf-shell-details"), "");
	for el in with_class(&pane, "sf-shell-segment") {
		let title = attr(&pane, el, "title").unwrap_or_default();
		assert!(!title.contains("AST node") && !title.contains("UTF-16"), "{title}");
	}

	// A new focus with the same rows moves the marks.
	pane.frame(json!([["set", "cmd", {"focus": ["0:0:31"]}]]));
	pane.sync();
	assert_eq!(marked(&pane, "0:0:31", "sv-focus"), Some(true));
	assert_eq!(marked(&pane, "0:0:32", "sv-focus"), Some(false));
	assert_eq!(attr(&pane, name, "aria-current").as_deref(), Some("true"));
}

/// The presentation of a script of `lines` lines, each its own command, and
/// the lines.
fn long_shell(lines: usize) -> (Value, Vec<String>) {
	let lines: Vec<String> = (0..lines).map(|i| format!("echo line {i}")).collect();
	let rows: Vec<(u64, &str)> = lines.iter().map(|l| (0, l.as_str())).collect();
	let mut presentation = shell_presentation(1);
	presentation["preferences"]["split"] = json!(false);
	presentation["original"] = json!([]);
	presentation["rows"] = shell_rows(&rows);
	for (i, row) in presentation["rows"]
		.as_array_mut()
		.expect("rows")
		.iter_mut()
		.enumerate()
	{
		row["node"] = json!(format!("n{i}"));
	}
	(presentation, lines)
}

/// A pane 600 px tall whose `main` is a shell command drawing `presentation`
/// in step mode under a 6-line preview.
fn long_shell_pane(presentation: &Value) -> Pane {
	let mut pane = Pane::new();
	pane.clip(600.0);
	pane.main(&[json!({"id": "cmd", "k": "shell", "p": {
		"presentation": presentation, "steps": true, "preview": {"lines": 6},
	}})]);
	pane.sync();
	pane
}

/// Scrolls `pane`'s host to `y` and draws the frame.
fn scroll_host(pane: &mut Pane, y: f32) {
	let host = pane.host;
	pane.app.ui.scroll_to(host, 0.0, y, ScrollBehavior::Instant);
	pane.sync();
}

#[test]
fn a_long_shell_command_expands_and_scrolls_at_the_cost_of_a_screen() {
	// The boxes laid out by expanding, a small scroll and a jump to the end.
	let costs = |lines: usize| {
		let mut pane = long_shell_pane(&long_shell(lines).0);
		let mut laid = Vec::new();
		let _ = pane.app.ui.take_flush_times();
		pane.click(with_class(&pane, "sf-shell-more")[0]);
		pane.sync();
		laid.push(pane.app.ui.take_flush_times().laid_out);
		let root = pane.el("cmd").expect("shell");
		assert!(!pane.app.ui.has_class(root, "clamped"), "expanded");
		let line = pane
			.app
			.ui
			.rect(with_class(&pane, "sf-shell-row")[0])
			.raw()
			.h;
		let height = pane.app.ui.rect(root).raw().h;
		#[expect(clippy::cast_precision_loss, reason = "a small line count")]
		let whole = lines as f32 * line;
		assert!(height >= whole, "the lines not laid out keep their place: {height} < {whole}");
		for y in [40.0, pane.app.ui.max_scroll(pane.host)[1]] {
			scroll_host(&mut pane, y);
			laid.push(pane.app.ui.take_flush_times().laid_out);
		}
		laid
	};
	let (short, long) = (costs(400), costs(4000));
	for (short, long) in short.iter().zip(&long) {
		// A long list of groups costs a little; their lines nothing.
		assert!(*long < short + 400, "grew with the script: {short} to {long}");
	}
}

#[test]
fn a_long_shell_command_copies_and_presses_lines_never_seen() {
	let (presentation, lines) = long_shell(600);
	let mut pane = long_shell_pane(&presentation);
	pane.click(with_class(&pane, "sf-shell-more")[0]);
	pane.sync();
	let rows = with_class(&pane, "sf-shell-row");
	let end = pane.app.ui.max_scroll(pane.host)[1];

	// From the end of the last line up to the first.
	scroll_host(&mut pane, end);
	let rect = pane.app.ui.rect(rows[599]).raw();
	pane.press(Vec2::new(rect.max().x - 1.0, rect.center().y), 1);
	scroll_host(&mut pane, 0.0);
	let first = pane.app.ui.rect(rows[0]).raw();
	let start = Vec2::new(first.x, first.center().y);
	pane.move_to(start);
	pane.release(start);
	let copied = stencil_ui::input::selection_text(&pane.app.ui);
	assert_eq!(copied.trim_end(), lines.join("\n"));
	pane.press(start, 1);
	pane.release(start);

	scroll_host(&mut pane, end);
	pane.events();
	pane.click(all(&pane, "[data-row='visual/r599'] .sv-step")[0]);
	let events = pane.events();
	assert!(
		events
			.iter()
			.any(|e| e["act"] == "shell-viz" && e["value"] == "select:n599"),
		"{events:?}"
	);
}

#[test]
fn a_shell_selection_outlives_the_command_growing_long() {
	let mut pane = long_shell_pane(&long_shell(32).0);
	let segment = all(&pane, "[data-row='visual/r3'] .sf-shell-segment")[0];
	let rect = pane.app.ui.rect(segment).raw();
	drag_select(
		&mut pane,
		Vec2::new(rect.x + 0.5, rect.center().y),
		Vec2::new(rect.max().x - 0.5, rect.center().y),
	);
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), "echo line 3");
	pane.frame(json!([["set", "cmd", {"presentation": long_shell(33).0}]]));
	pane.sync();
	assert_eq!(with_class(&pane, "sf-shell-row").len(), 33);
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), "echo line 3");
}

#[test]
fn a_shell_line_keeps_its_indentation_as_the_command_grows_long() {
	let indented = |lines: usize| {
		let mut presentation = long_shell(lines).0;
		presentation["rows"][3]["depth"] = json!(2);
		presentation
	};
	let mut pane = long_shell_pane(&indented(32));
	let left = |pane: &mut Pane| {
		let segment = all(pane, "[data-row='visual/r3'] .sf-shell-segment")[0];
		pane.app.ui.rect(segment).raw().x
	};
	let short = left(&mut pane);
	pane.frame(json!([["set", "cmd", {"presentation": indented(33)}]]));
	pane.sync();
	assert_eq!(left(&mut pane), short);
}

#[test]
fn a_live_long_shell_command_trails_what_just_completed_in_view_alone() {
	let mut presentation = long_shell(600).0;
	presentation["timeline"]["elapsedNs"] = json!(1e9);
	for i in [1, 500] {
		let row = &mut presentation["rows"][i];
		row["segments"][0]["tip"] = json!("a command");
		row["executionSeq"] = json!(i);
		row["executedAtNs"] = json!(1e9);
	}
	let mut pane = Pane::new();
	pane.clip(600.0);
	pane.main(&[json!({"id": "cmd", "k": "shell", "p": {
		"presentation": presentation, "steps": true, "liveOrigin": true,
	}})]);
	pane.sync();
	assert_eq!(all(&pane, "[data-row='visual/r1'] .sf-shell-trail").len(), 1);

	// Drawn as it scrolls near, a line that completed before is no news.
	elapse(&mut pane, 100.0);
	let line = pane
		.app
		.ui
		.rect(all(&pane, "[data-row='visual/r1']")[0])
		.raw()
		.h;
	scroll_host(&mut pane, 500.0 * line - 200.0);
	let far = "[data-row='visual/r500'] .sf-shell-segment";
	assert_eq!(all(&pane, far).len(), 1, "drawn");
	assert!(all(&pane, "[data-row='visual/r500'] .sf-shell-trail").is_empty());
}

/// What `el` looks like.
fn pixels(pane: &mut Pane, el: NodeId) -> Vec<stencil_ui::color::Rgba8> {
	let gpu = gfx::Gpu::new().expect("GPU");
	let mut renderer = gfx::Renderer::new(&gpu);
	let rect = pane.app.ui.rect(el).raw();
	let size = pane.app.ui.viewport;
	let (scene, fonts) = pane.app.ui.frame(&gpu, &mut renderer);
	let (w, h) = (size.w as u32, size.h as u32);
	let white = stencil_ui::color::Rgba::WHITE;
	let image = renderer.render_to_image(&gpu, scene, fonts, w, h, 1.0, white);
	let (left, right) = (rect.x.round() as u32, rect.max().x.round() as u32);
	(rect.y.round() as u32..rect.max().y.round() as u32)
		.flat_map(|y| (left..right).map(move |x| (x, y)))
		.map(|(x, y)| image.pixel(x, y))
		.collect()
}

/// A line in a long command, one text a step, reads and presses like the same
/// line in a short one, whose tokens are elements.
#[test]
fn a_long_shell_commands_lines_look_and_press_as_a_short_ones() {
	let pipe = json!([
		{"text": "cat", "style": "cmd", "node": "c", "executionNode": "a"},
		{"text": " ", "node": "a"},
		{"text": "x.txt", "style": "path", "node": "p", "executionNode": "a"},
		{"text": " "},
		{"text": "|", "style": "op"},
		{"text": " "},
		{"text": "jq", "style": "cmd", "node": "j", "executionNode": "b"},
		{"text": " ", "node": "b"},
		{"text": "-r", "style": "flag", "node": "r", "executionNode": "b"},
	]);
	// The line's color runs and the steps pressing each of its words emits.
	let line = |lines: usize| {
		let (mut presentation, _) = long_shell(lines);
		presentation["rows"][3]["segments"] = pipe.clone();
		let mut pane = long_shell_pane(&presentation);
		let row = all(&pane, "[data-row='visual/r3']")[0];
		let elements = all(&pane, "[data-row='visual/r3'] *").len();
		let shot = pixels(&mut pane, row);
		pane.events();
		let presses: Vec<_> = ["cat", "|", "jq"]
			.map(|word| {
				let at = pane
					.app
					.ui
					.text_content(row)
					.find(word)
					.expect("a word of it");
				let rect = pane.app.ui.rect(row).raw();
				let cell = pane.cell.w;
				#[expect(clippy::cast_precision_loss, reason = "a column")]
				let x = rect.x + (at as f32 + 0.5) * cell;
				pane.press(Vec2::new(x, rect.center().y), 1);
				pane.release(Vec2::new(x, rect.center().y));
				let event = pane.events().into_iter().find(|e| e["act"] == "shell-viz");
				event.map(|e| e["value"].clone())
			})
			.to_vec();
		(elements, shot, presses)
	};
	let (short, long) = (line(20), line(200));
	assert!(long.0 < short.0, "{} elements in place of {}", long.0, short.0);
	assert_eq!(long.2, short.2, "the same steps");
	assert!(long.1 == short.1, "the same pixels");
}

#[test]
fn a_long_shell_command_draws_a_lines_controls_when_it_comes_near() {
	let (mut presentation, _) = long_shell(600);
	presentation["rows"][500]["segments"] = json!([
		{"text": "curl ", "style": "cmd", "node": "n500"},
		{"text": "https://a.test", "style": "chip str", "node": "n500", "expanded": "https://a.test/x"},
	]);
	let mut pane = long_shell_pane(&presentation);
	pane.click(with_class(&pane, "sf-shell-more")[0]);
	pane.sync();
	assert!(with_class(&pane, "sv-chip").is_empty(), "far from the view");
	let row = all(&pane, "[data-row='visual/r500']")[0];
	assert_eq!(pane.app.ui.text_content(row), "curl https://a.test");
	let line = pane
		.app
		.ui
		.rect(all(&pane, "[data-row='visual/r1']")[0])
		.raw()
		.h;
	scroll_host(&mut pane, 500.0 * line - 200.0);
	let chip = with_class(&pane, "sv-chip")[0];
	pane.events();
	pane.click(chip);
	let events = pane.events();
	assert!(events.iter().any(|e| e["value"] == "expand:n500"), "{events:?}");
}

#[test]
fn a_long_running_shell_command_shows_its_playhead_among_drawn_rows() {
	let (mut presentation, _) = long_shell(600);
	presentation["running"] = json!(true);
	// A script runs as one command: every line of it executes.
	for row in &mut presentation["rows"].as_array_mut().expect("rows")[400..] {
		row["active"] = json!(true);
		row["state"] = json!("running");
	}
	let mut pane = long_shell_pane(&presentation);
	let head = with_class(&pane, "sf-shell-playhead");
	assert_eq!(head.len(), 1, "one playhead, on the first executing line");
	let row = all(&pane, "[data-row='visual/r400']")[0];
	assert!(pane.app.ui.inclusive_ancestors(head[0]).any(|el| el == row));
	let clip = pane
		.app
		.ui
		.rect(with_class(&pane, "sf-shell-panes")[0])
		.raw();
	let mut shown = Vec::new();
	for row in with_class(&pane, "sf-shell-row") {
		if clip.contains(pane.app.ui.rect(row).raw().center()) {
			shown.push(pane.app.ui.text_content(row));
		}
	}
	assert_eq!(shown.len(), 6, "the preview is full of lines: {shown:?}");
	assert!(shown.iter().any(|l| l.contains("echo line 400")), "{shown:?}");
}

/// A script is one step of thousands of segments: crossing its tokens must
/// not restyle them all.
#[test]
fn hovering_a_shell_step_restyles_lines_not_segments() {
	// The elements restyled as the pointer goes onto a token, to the next one,
	// to the next line, and off the code beside it.
	let hover = |lines: usize, tokens: usize, focus: &[&str]| {
		let mut presentation = shell_presentation(1);
		presentation["original"] = json!([]);
		presentation["rows"] = (0..lines)
			.map(|line| {
				let segments = vec![json!({"text": "ab ", "style": "arg", "node": "s"}); tokens];
				json!({"id": format!("r{line}"), "depth": 0, "node": "s", "segments": segments})
			})
			.collect();
		let mut pane = Pane::new();
		pane.main(&[json!({"id": "cmd", "k": "shell", "p": {
			"presentation": presentation, "steps": true, "focus": focus,
		}})]);
		pane.sync();
		let rects: Vec<_> = with_class(&pane, "sf-shell-segment")
			.into_iter()
			.map(|el| pane.app.ui.rect(el).raw())
			.collect();
		assert_eq!(rects.len(), lines * tokens);
		let end = rects[2 * tokens - 1];
		let spots = [
			(rects[0].center(), lines),
			(rects[1].center(), lines),
			(rects[tokens + 1].center(), lines),
			(Vec2::new(end.max().x + 20.0, end.center().y), 0),
		];
		spots.map(|(at, washed)| {
			let _ = pane.app.ui.take_flush_times();
			pane.move_to(at);
			pane.app.ui.update(pane.now);
			assert_eq!(with_class(&pane, "sv-step-hover").len(), washed, "lines washed at {at:?}");
			pane.app.ui.take_flush_times().restyled
		})
	};
	for focus in [&[][..], &["s"]] {
		let few = hover(3, 4, focus);
		assert_eq!(few, hover(3, 20, focus), "grew with the tokens of a line, focus {focus:?}");
		let [_, token, line, _] = hover(30, 4, focus);
		assert_eq!((few[1], few[2]), (token, line), "a move inside the step grew with its lines");
	}
}

#[test]
fn shell_controls_route_to_shell_and_chip_hover_crosslinks_opposite_pane() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "cmd", "k": "shell", "p": {"presentation": shell_presentation(1), "inspector": true}})]);
	pane.sync();
	pane.events();
	let toggle = with_class(&pane, "sf-shell-view-toggle")[0];
	pane.click(toggle);
	assert!(
		pane
			.events()
			.iter()
			.any(|event| event["id"] == "cmd" && event["value"] == "view:raw")
	);
	pane.click(toggle);
	assert!(
		pane
			.events()
			.iter()
			.any(|event| event["id"] == "cmd" && event["value"] == "view:pseudo")
	);
	for value in
		["play", "pause", "step", "reset", "live", "speed:0.5", "speed:1", "speed:2", "speed:4"]
	{
		let button = all(&pane, &format!(".sf-shell-control[data-value='{value}']"))[0];
		pane.click(button);
		assert!(
			pane.events().iter().any(|event| event["ev"] == "action"
				&& event["id"] == "cmd"
				&& event["act"] == "shell-viz"
				&& event["value"] == value),
			"{value} must route on shell id"
		);
	}
	let chip = all(&pane, ".sf-shell-visual .sv-chip[data-node='0:0:31']")[0];
	let rect = pane.app.ui.rect(chip).raw();
	pane.move_to(Vec2::new(rect.x + 2.0, rect.center().y));
	assert!(!all(&pane, ".sf-shell-original .linked").is_empty(), "hover source links locally");
	pane.click(chip);
	assert!(
		all(&pane, ".sf-shell-original .selected").is_empty(),
		"chip activation never adds source selection decoration"
	);
	assert!(only_text(&pane, ".sf-shell-details").contains("https://example.test/$f"));
	let events = pane.events();
	assert!(events.iter().any(|event| event["value"] == "select:0:0:31"));
	assert!(events.iter().any(|event| event["value"] == "expand:0:0:31"));
	// Keyboard activation does not depend on hover; a focused chip also
	// exposes its full original and routes expansion.
	pane.app.ui.focus(chip);
	pane.app.ui.handle_input(InputEvent::KeyDown {
		key:      stencil_ui::Key::Enter,
		mods:     Modifiers::default(),
		repeat:   false,
		physical: Default::default(),
	});
	assert!(
		pane
			.events()
			.iter()
			.any(|event| event["value"] == "expand:0:0:31")
	);
	let seek = with_class(&pane, "sf-shell-seek")[0];
	pane.app.ui.focus(seek);
	pane.app.ui.handle_input(InputEvent::KeyDown {
		key:      stencil_ui::Key::Left,
		mods:     Modifiers::default(),
		repeat:   false,
		physical: Default::default(),
	});
	assert!(
		pane
			.events()
			.iter()
			.any(|event| event["id"] == "cmd" && event["value"] == "seek:30")
	);
	for (key, value) in [(stencil_ui::Key::Home, "reset"), (stencil_ui::Key::End, "live")] {
		pane.app.ui.handle_input(InputEvent::KeyDown {
			key,
			mods: Modifiers::default(),
			repeat: false,
			physical: Default::default(),
		});
		assert!(pane.events().iter().any(|event| event["value"] == value));
	}
	let rect = pane.app.ui.rect(seek).raw();
	let middle = rect.center();
	pane.press(middle, 1);
	pane.release(middle);
	assert!(
		pane
			.events()
			.iter()
			.any(|event| event["value"] == "seek:21")
	);
}

#[test]
fn shell_marks_each_failed_part_once_and_preserves_skipped_status() {
	let mut pane = Pane::new();
	let mut presentation = shell_presentation(1);
	presentation["preferences"]["view"] = json!("raw");
	presentation["preferences"]["split"] = json!(false);
	presentation["rows"] = json!([{
		"id": "failed", "depth": 0, "node": "0:0:50", "state": "fail",
		"segments": [
			{"text": "false", "node": "0:0:52", "executionNode": "0:0:51", "state": "fail", "style": "cmd"},
			{"text": " --arg", "node": "0:0:53", "executionNode": "0:0:51", "state": "fail", "style": "flag"}
		], "effects": [], "meta": "exit 1"
	}]);
	pane.main(&[json!({"id": "cmd", "k": "shell", "p": {"presentation": presentation}})]);
	assert_eq!(with_class(&pane, "sf-shell-part-g").len(), 1);
	assert_eq!(
		only_text(&pane, ".sf-shell-g"),
		"",
		"aggregate status does not add a second failure mark"
	);
	assert!(only_text(&pane, ".sf-shell-m").contains("exit 1"));
	presentation["rows"][0]["state"] = json!("skipped");
	presentation["rows"][0]["segments"][0]["state"] = json!("skipped");
	presentation["rows"][0]["segments"][1]["state"] = json!("skipped");
	presentation["rows"][0]["meta"] = json!("");
	pane.frame(json!([["set", "cmd", {"presentation": presentation}]]));
	pane.sync();
	assert!(with_class(&pane, "sf-shell-part-g").is_empty());
	assert_eq!(all(&pane, ".sf-shell-row.st-skipped .sf-shell-segment.st-skipped").len(), 2);
}

#[test]
fn shell_incremental_presentation_explains_disabled_replay_and_keeps_controls() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "cmd", "k": "shell", "p": {"presentation": shell_presentation(9), "inspector": true}})]);
	pane.sync();
	assert!(only_text(&pane, ".sf-shell-message").contains("no retained execution history"));
	let play = all(&pane, ".sf-shell-control[data-value='play']")[0];
	assert!(pane.app.ui.has_class(play, "disabled"));
	pane.events();
	pane.click(play);
	assert!(pane.events().is_empty(), "no locally simulated playback");
	assert!(
		!with_class(&pane, "sf-shell-row").is_empty(),
		"uncompiled source remains visible without parsing"
	);
	assert_eq!(
		pane.attr("cmd", "data-view").as_deref(),
		Some("pseudo"),
		"Pseudo is the default presentation"
	);
	assert!(
		only_text(&pane, ".sf-shell-view-toggle").starts_with("Pseudo"),
		"the compact toggle visibly starts in Pseudo"
	);
	pane.frame(json!([["set", "cmd", {"presentation": shell_presentation(7)}]]));
	pane.sync();
	assert!(
		all(&pane, ".sf-shell-visual .tk-function").is_empty(),
		"color-off presentation remains uncolored"
	);
	assert!(!all(&pane, ".sf-shell-visual .sv-chip").is_empty(), "chips survive color removal");
}

#[test]
fn a_code_block_given_the_same_text_again_starts_no_highlight() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "c", "k": "code", "p": {"text": rust_lines(4), "lang": "rust"}})]);
	stencil_highlight::settle();
	pane.app.ui.update(pane.now);
	pane.app.ui.run_callbacks();
	assert!(!stencil_highlight::settle(), "no live job");
	pane.frame(json!([["set", "c", {"text": rust_lines(4), "lang": "rust"}]]));
	pane.sync();
	assert!(!stencil_highlight::settle(), "still no live job");
	assert!(!with_class(&pane, "tk-keyword").is_empty(), "the colors stay");
}

#[test]
fn a_code_block_shown_again_in_a_new_pane_shows_its_colors_at_once() {
	let frame = json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "c", "k": "code", "p": {"text": rust_lines(4), "lang": "rust"}}
	]}]]);
	let mut pane = Pane::new();
	pane.frame(frame.clone());
	pane.sync();
	stencil_highlight::settle();
	pane.app.ui.update(pane.now);
	pane.app.ui.run_callbacks();
	assert!(!with_class(&pane, "tk-keyword").is_empty(), "highlighted");
	drop(pane);

	// The session reopened: a new view of the same block, its highlight
	// never settled.
	let mut pane = Pane::new();
	pane.frame(frame);
	pane.sync();
	assert!(!with_class(&pane, "tk-keyword").is_empty(), "colored without highlighting again");
}

#[test]
fn a_long_diff_mounts_only_its_rows_near_view() {
	let mut pane = Pane::new();
	let added = rust_lines(3000).replace('\n', "\n+");
	pane.clip(300.0);
	pane.main(&[json!({"id": "d", "k": "diff",
		"p": {"text": format!("@@ -0,0 +1,3000 @@\n+{added}\n"), "mode": "unified"}})]);
	pane.sync();
	let rows = all(&pane, "[data-id='d'] .sf-dl");
	assert!(!rows.is_empty(), "the rows in view mount");
	assert!(rows.len() < 300, "3000 rows mount only near the viewport: {}", rows.len());
	let first = rows[0];
	assert_eq!(pane.child_text(first, "sf-dg"), "1", "from the first row");
	// Far down, the rows there mount and the first ones leave.
	let d = pane.el("d").expect("diff");
	let top = pane.app.ui.rect(d).raw().h / 2.0;
	pane.scroll_to(top);
	pane.sync();
	let rows = all(&pane, "[data-id='d'] .sf-dl");
	assert!(rows.len() < 300, "still a window: {}", rows.len());
	let num: usize = pane.child_text(rows[0], "sf-dg").parse().expect("a number");
	assert!(num > 1000, "the window followed the scroll to row {num}");
}

const LINE_DIFF: &str = "@@ -10,3 +20,4 @@\n ctx\n-old\n+new1\n+new2\n ctx2\n";

/// A `diff` with `actions.line` drawn in `mode`.
fn line_diff(mode: &str, actions: Value) -> Pane {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "d", "k": "diff",
		"p": {"text": LINE_DIFF, "mode": mode, "actions": actions}})]);
	pane.sync();
	pane
}

/// The events of a click on `el` holding `mods`.
fn line_click(pane: &mut Pane, el: NodeId, mods: Modifiers) -> Vec<Value> {
	pane.click_with(el, mods);
	pane.sync();
	pane.events()
}

/// The `actions.line` event of diff `d` with `fields` (`side`, `old`, …).
fn line_event(fields: Value) -> Value {
	let mut ev = json!({"ev": "action", "id": "d", "act": "line", "sf": "s1"});
	ev.as_object_mut()
		.expect("object")
		.extend(fields.as_object().expect("object").clone());
	ev
}

/// Unified, a click on a line reports its side and 1-based numbers: a
/// removed line its old one, an added line its new one, a context line both.
#[test]
fn a_unified_diff_line_click_sends_its_side_and_numbers() {
	let mut pane = line_diff("unified", json!({"line": "line"}));
	let rows = all(&pane, "[data-id='d'] .sf-dl");
	assert_eq!(rows.len(), 5, "a row per line");
	let none = Modifiers::default();
	let alt = Modifiers { alt: true, ..Modifiers::default() };
	assert_eq!(line_click(&mut pane, rows[0], none), [line_event(
		json!({"side": "new", "old": 10, "new": 20})
	)]);
	assert_eq!(line_click(&mut pane, rows[1], none), [line_event(
		json!({"side": "old", "old": 11})
	)]);
	assert_eq!(line_click(&mut pane, rows[2], none), [line_event(
		json!({"side": "new", "new": 21})
	)]);
	assert_eq!(line_click(&mut pane, rows[3], alt), [line_event(
		json!({"side": "new", "new": 22, "mods": ["alt"]})
	)]);
	assert_eq!(line_click(&mut pane, rows[4], none), [line_event(
		json!({"side": "new", "old": 12, "new": 23})
	)]);
}

/// Split, the half clicked is the side: a change half sends its own number,
/// a context half both, and a blank half nothing.
#[test]
fn a_split_diff_line_click_sends_the_half_clicked() {
	let mut pane = line_diff("split", json!({"line": "line"}));
	let rows = all(&pane, "[data-id='d'] .sf-dr");
	assert_eq!(rows.len(), 4, "a row per aligned pair");
	let halves = |pane: &Pane, row: NodeId| pane.app.ui.children(row).to_vec();
	let none = Modifiers::default();
	let change = halves(&pane, rows[1]);
	assert_eq!(line_click(&mut pane, change[0], none), [line_event(
		json!({"side": "old", "old": 11})
	)]);
	assert_eq!(line_click(&mut pane, change[1], none), [line_event(
		json!({"side": "new", "new": 21})
	)]);
	let added = halves(&pane, rows[2]);
	assert!(pane.app.ui.has_class(added[0], "nil"), "the added line's old half is blank");
	assert_eq!(
		line_click(&mut pane, added[0], none),
		Vec::<Value>::new(),
		"a blank half sends nothing"
	);
	assert_eq!(line_click(&mut pane, added[1], none), [line_event(
		json!({"side": "new", "new": 22})
	)]);
	let context = halves(&pane, rows[0]);
	assert_eq!(line_click(&mut pane, context[0], none), [line_event(
		json!({"side": "old", "old": 10, "new": 20})
	)]);
	assert_eq!(line_click(&mut pane, context[1], none), [line_event(
		json!({"side": "new", "old": 10, "new": 20})
	)]);
}

/// `actions.line` names the act sent (`act=value` sending the value apart);
/// without it the lines send nothing and take no pointer cursor.
#[test]
fn only_a_diff_with_actions_line_sends_line_clicks() {
	let mut pane = line_diff("unified", json!({"line": "pick=3"}));
	let row = all(&pane, "[data-id='d'] .sf-dl")[1];
	assert_eq!(line_click(&mut pane, row, Modifiers::default()), [
		json!({"ev": "action", "id": "d",
		"act": "pick", "value": "3", "side": "old", "old": 11, "sf": "s1"})
	]);
	let mut pane = line_diff("unified", json!({}));
	let d = pane.el("d").expect("diff");
	assert!(!pane.app.ui.has_class(d, "sf-line-act"), "no pointer cursor");
	let row = all(&pane, "[data-id='d'] .sf-dl")[1];
	assert_eq!(line_click(&mut pane, row, Modifiers::default()), Vec::<Value>::new());
}

/// A line's click gives way to the text selection it ends and the link it
/// opens, and fold rows send no line; the diff's own `click` runs only off
/// the lines.
#[test]
fn a_diff_line_click_gives_way_to_selections_links_and_the_diffs_own_click() {
	let text = "@@ -1,2 +1,2 @@\n alpha\n-bravo charlie\n+delta\n@@ -20,1 +20,1 @@\n-x\n+y\n";
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "d", "k": "diff",
		"p": {"text": text, "mode": "unified", "actions": {"line": "line", "click": "body"}}})]);
	pane.sync();
	let row = all(&pane, "[data-id='d'] .sf-dl")[1];
	let words = all(&pane, "[data-id='d'] .sf-dl .sf-dt")[1];
	let r = pane.app.ui.rect(words).raw();
	pane.press(Vec2::new(r.x + 2.0, r.center().y), 1);
	pane.move_to(Vec2::new(r.x + 30.0, r.center().y));
	pane.release(Vec2::new(r.x + 30.0, r.center().y));
	pane.sync();
	assert!(
		pane.events().iter().all(|ev| ev.get("side").is_none()),
		"a selecting drag sends no line"
	);
	assert_eq!(
		line_click(&mut pane, row, Modifiers::default()),
		[line_event(json!({"side": "old", "old": 2}))],
		"a line sends only its line, not the diff's click"
	);
	let fold = all(&pane, "[data-id='d'] .sf-dsep")[0];
	assert_eq!(
		line_click(&mut pane, fold, Modifiers::default()),
		[json!({"ev": "action", "id": "d",
		"act": "body", "sf": "s1"})],
		"a fold row runs the diff's click"
	);
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "d", "k": "diff", "p": {"text": text, "mode": "unified",
		"href": "https://example.com", "actions": {"line": "line"}}})]);
	pane.sync();
	let row = all(&pane, "[data-id='d'] .sf-dl")[1];
	let cmd = Modifiers { primary: true, ..Modifiers::default() };
	assert_eq!(line_click(&mut pane, row, cmd), Vec::<Value>::new(), "⌘-click opens the link");
}

/// A line's action carries the form's values, as of the click.
#[test]
fn a_diff_line_click_in_a_form_sends_its_values() {
	let mut pane = Pane::new();
	pane.main(&[el("f", json!({"tag": "form"}), &[
		input("n", "checkbox", json!({"name": "notify", "checked": true})),
		json!({"id": "d", "k": "diff",
			"p": {"text": LINE_DIFF, "mode": "unified", "actions": {"line": "line"}}}),
	])]);
	pane.sync();
	pane.click_id("n");
	pane.events();
	let row = all(&pane, "[data-id='d'] .sf-dl")[1];
	assert_eq!(line_click(&mut pane, row, Modifiers::default()), [line_event(
		json!({"side": "old", "old": 11, "values": {"notify": false}})
	)]);
}

/// A long diff mounts only some rows: a click on one scrolled to reports
/// that row's own line.
#[test]
fn a_line_click_in_a_scrolled_long_diff_reports_the_row_clicked() {
	let mut pane = Pane::new();
	let added = rust_lines(3000).replace('\n', "\n+");
	pane.clip(300.0);
	pane.main(&[json!({"id": "d", "k": "diff", "p": {
		"text": format!("@@ -0,0 +1,3000 @@\n+{added}\n"), "mode": "unified", "actions": {"line": "line"}}})]);
	pane.sync();
	let d = pane.el("d").expect("diff");
	let top = pane.app.ui.rect(d).raw().h / 2.0;
	pane.scroll_to(top);
	pane.sync();
	let host = pane.app.ui.parent(pane.region()).expect("host");
	let view = pane.app.ui.rect(host).raw();
	let row = all(&pane, "[data-id='d'] .sf-dl")
		.into_iter()
		.find(|&r| {
			let r = pane.app.ui.rect(r).raw();
			r.y >= view.y && r.y + r.h <= view.y + view.h
		})
		.expect("a row in view");
	let num: u64 = pane.child_text(row, "sf-dg").parse().expect("a number");
	assert!(num > 1000, "scrolled far down: {num}");
	assert_eq!(line_click(&mut pane, row, Modifiers::default()), [line_event(
		json!({"side": "new", "new": num})
	)]);
}

/// With Edits on Split, a wide block draws side by side only while each
/// half holds its longest line unwrapped; one that would wrap there draws
/// unified, and side by side again once that line is gone.
#[test]
fn an_auto_diff_splits_only_while_its_lines_fit_a_half() {
	let text = |line: &str| format!("@@ -1,2 +1,2 @@\n-{line}\n+{line};\n ctx\n");
	let long = format!("let x = \"{}\";", "y".repeat(80));
	let mut pane = Pane::new();
	pane.split_diffs = true;
	pane.app.ui.set_viewport(1400.0, 600.0, 1.0);
	pane.main(&[json!({"id": "d", "k": "diff", "p": {"text": text("let x = 1")}})]);
	pane.sync();
	let split = |pane: &Pane| !all(pane, "[data-id='d'] .sf-dr").is_empty();
	let rows = |pane: &Pane| all(pane, "[data-id='d'] .sf-dl").len();
	assert!(split(&pane), "short lines split");
	pane.frame(json!([["set", "d", {"text": text(&long)}]]));
	pane.sync();
	assert!(!split(&pane), "a line too long for a half stays unified");
	assert_eq!(rows(&pane), 3, "a row per line");
	pane.frame(json!([["set", "d", {"text": text("let x = 2")}]]));
	pane.sync();
	assert!(split(&pane), "side by side again");
}

/// A diff still streaming in stays unified whatever its lines so far, and
/// takes side by side once it ends: a long line arriving late cannot flip it.
#[test]
fn a_streaming_diff_settles_its_layout_once_it_ends() {
	let mut pane = Pane::new();
	pane.split_diffs = true;
	pane.app.ui.set_viewport(1400.0, 600.0, 1.0);
	pane.main(&[json!({"id": "d", "k": "diff",
		"p": {"text": "@@ -1,1 +1,1 @@\n-let x = 1\n+let x = 2\n", "stream": true}})]);
	pane.sync();
	let split = |pane: &Pane| !all(pane, "[data-id='d'] .sf-dr").is_empty();
	assert!(!split(&pane), "unified while arriving");
	assert_eq!(all(&pane, "[data-id='d'] .sf-dl").len(), 2, "its rows drawn");
	pane.frame(json!([["set", "d", {"stream": false}]]));
	pane.sync();
	assert!(split(&pane), "side by side once complete");
}

/// A diff's text and wrapping changing in one frame: the new rows' height
/// estimates read the new lines, never the old layout's.
#[test]
fn a_diff_shrinking_as_it_starts_wrapping_draws_its_new_rows() {
	let text = |n: usize| {
		let mut added = String::new();
		for i in 0..n {
			let _ = writeln!(added, "+line {i}");
		}
		format!("@@ -0,0 +1,{n} @@\n{added}")
	};
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "d", "k": "diff",
		"p": {"text": text(6), "mode": "unified", "wrap": false}})]);
	pane.sync();
	assert_eq!(all(&pane, "[data-id='d'] .sf-dl").len(), 6);
	pane.frame(json!([["set", "d", {"text": text(2), "wrap": true}]]));
	pane.sync();
	assert!(!pane.view.crashed(), "the diff draws again");
	assert_eq!(all(&pane, "[data-id='d'] .sf-dl").len(), 2, "the new rows show");
}

#[test]
fn an_unwrapped_diff_scrolls_its_lines_sideways_together() {
	let long = format!("let x = \"{}\";", "y".repeat(400));
	let text = format!("@@ -1,2 +1,2 @@\n-{long}\n+{long}2\n short\n");
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "d", "k": "diff", "p": {"text": text, "mode": "split"}})]);
	pane.sync();
	let height = |pane: &mut Pane| {
		let row = all(pane, "[data-id='d'] .sf-dl.del")[0];
		pane.app.ui.rect(row).raw().h
	};
	let wrapped = height(&mut pane);
	pane.frame(json!([["set", "d", {"wrap": false}]]));
	pane.sync();
	assert!(height(&mut pane) < wrapped / 2.0, "a row per line once unwrapped");

	let rects = |pane: &mut Pane| {
		let dl = all(pane, "[data-id='d'] .sf-dl:not(.nil)");
		let ui = &mut pane.app.ui;
		dl.iter()
			.map(|&l| {
				let kids = ui.children(l).to_vec();
				let text = ui.children(kids[2])[0];
				(ui.rect(kids[0]).raw().x, ui.rect(text).raw().x)
			})
			.collect::<Vec<_>>()
	};
	let before = rects(&mut pane);
	let row = all(&pane, "[data-id='d'] .sf-dl.add")[0];
	let r = pane.app.ui.rect(row).raw();
	let shift = Modifiers { shift: true, ..Modifiers::default() };
	let wheel = |pane: &mut Pane, dy: f32, mods: Modifiers| {
		pane.app.ui.handle_input(InputEvent::Wheel {
			x: r.center().x,
			y: r.center().y,
			dx: 0.0,
			dy,
			precise: true,
			phase: ScrollPhase::Changed,
			momentum: ScrollPhase::None,
			mods,
		});
		pane.app.ui.update(pane.now);
	};
	wheel(&mut pane, 80.0, shift);
	let after = rects(&mut pane);
	for ((num0, text0), (num1, text1)) in before.iter().zip(&after) {
		assert_eq!(num0, num1, "the numbers stay");
		assert!((text0 - text1 - 80.0).abs() < 0.5, "every line's text moved: {text0} → {text1}");
	}
	// Past the start: nothing to take.
	wheel(&mut pane, -1000.0, shift);
	assert_eq!(rects(&mut pane), before, "back at the start, no further");
	// Far past the end: the widest line's end shows, not beyond.
	wheel(&mut pane, 1.0e6, shift);
	let end = rects(&mut pane)[1].1 - before[1].1;
	assert!(end < 0.0 && end > -1.0e5, "stops at the widest line's end: {end}");

	pane.frame(json!([["set", "d", {"wrap": true}]]));
	pane.sync();
	assert_eq!(height(&mut pane), wrapped, "wrapping again restores the rows");
}

#[test]
fn a_line_streaming_into_a_diff_redraws_only_its_row() {
	// omp sends an edit's whole diff again for every line it streams: the
	// work must not grow with the diff, and the lines drawn before keep
	// their colors and show their new numbers.
	let hunks = |n: usize| {
		let lines: Vec<String> = (0..n)
			.map(|i| format!("+let x{i} = {i};"))
			.chain((0..3).map(|i| format!(" let tail{i} = {i};")))
			.collect();
		json!([{"oldStart": 1, "newStart": 1, "lines": lines}])
	};
	let stream = |n: usize| {
		let mut pane = Pane::new();
		pane.main(&[json!({"id": "d", "k": "diff",
			"p": {"lang": "rust", "mode": "unified", "hunks": hunks(n)}})]);
		pane.sync();
		stencil_highlight::settle();
		pane.app.ui.update(pane.now);
		pane.app.ui.run_callbacks();
		pane.app.ui.update(pane.now);
		let colored = with_class(&pane, "tk-keyword").len();
		assert!(colored >= n, "highlighted");
		let _ = pane.app.ui.take_flush_times();
		pane.frame(json!([["set", "d", {"hunks": hunks(n + 1)}]]));
		assert!(pane.sync());
		let work = pane.app.ui.take_flush_times();
		assert_eq!(with_class(&pane, "tk-keyword").len(), colored, "no line lost its colors");
		let rows = all(&pane, "[data-id='d'] .sf-dl");
		assert_eq!(rows.len(), n + 4);
		let last = *rows.last().expect("rows");
		assert_eq!(pane.child_text(last, "sf-dg"), (n + 4).to_string(), "renumbered");
		assert_eq!(pane.child_text(last, "sf-dt"), "let tail2 = 2;");
		(work.restyled, work.laid_out)
	};
	assert_eq!(stream(100), stream(300), "(restyled, laid out) grew with the diff");
}

#[test]
fn raster_completion_uses_latest_props_and_shares_one_upload() {
	let mut pane = Pane::new();
	let (blob, wire) = image_png(2, 1);
	pane.screen.feed(&wire);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "row", "c": [
		{"id": "a", "k": "image", "p": {"blob": blob, "w": 80}},
		{"id": "b", "k": "image", "p": {"blob": blob, "w": 40}}
	]}]]));
	pane.sync();
	assert!(pane.app.ui.images.is_empty(), "both misses only enqueue");
	let a = pane.el("a").expect("loading image");
	let card = pane.app.ui.children(a)[0];
	assert_eq!(
		pane
			.app
			.ui
			.node(card)
			.attr("aria-busy".into())
			.and_then(|v| v.text())
			.as_deref(),
		Some("true")
	);
	assert!(pane.app.ui.has_class(a, "missing"));
	assert!(!pane.app.ui.has_class(a, "sf-zoom"));
	pane.frame(json!([["set", "a", {"w": 120, "alt": "latest name", "max": {"h": "2lines"}}]]));
	pane.sync();
	image_callbacks_until(&mut pane, |pane| image_is_ready(pane, "a") && image_is_ready(pane, "b"));
	assert_eq!(pane.app.ui.images.len(), 1, "one decode/upload serves both subscribers");
	let frame = pane.app.ui.children(a)[0];
	assert_eq!(pane.app.ui.node(frame).intrinsic, Some(Size::new(120.0, 60.0)));
	assert_eq!(
		pane
			.app
			.ui
			.node(frame)
			.attr("alt".into())
			.and_then(|v| v.text())
			.as_deref(),
		Some("latest name")
	);
	pane.app.ui.update(pane.now);
	assert_eq!(
		pane
			.app
			.ui
			.node(frame)
			.style()
			.computed
			.px(Property::MaxHeight, 0.0),
		34.0
	);
	pane.click(a);
	pane.sync();
	assert!(
		pane
			.view
			.take()
			.iter()
			.any(|output| matches!(output, Output::Zoom { at: 0, .. }))
	);

	let key = *pane.app.ui.images.keys().next().expect("shared upload");
	pane.frame(json!([["del", "a"], ["del", "b"]]));
	pane.sync();
	pane.frame(json!([["add", "remount", "main", null,
		{"id": "remount", "k": "image", "p": {"blob": blob, "w": 60}}
	]]));
	pane.sync();
	assert!(image_is_ready(&pane, "remount"), "an idle cache hit draws without waiting");
	let remount = pane.el("remount").expect("cached remount");
	let frame = pane.app.ui.children(remount)[0];
	assert_eq!(pane.app.ui.node(frame).intrinsic, Some(Size::new(60.0, 30.0)));
	assert_eq!(pane.app.ui.images.len(), 1);
	assert_eq!(pane.app.ui.images[&key].size, [2, 1], "the idle upload is reused");
}

/// An image whose click is `annotate` asks the host to annotate its picture
/// rather than zoom it, and shows a pen on hover instead of the zoom-in
/// cursor, also when the action comes after the picture drew (omp's pasted
/// images); without its blob the act is the program's own.
#[test]
fn annotate_hands_the_host_the_picture_or_the_program_the_act() {
	let mut pane = Pane::new();
	let (blob, wire) = image_png(2, 1);
	pane.screen.feed(&wire);
	let annotate = json!({"click": "annotate"});
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "row", "c": [
		{"id": "a", "k": "image", "p": {"blob": blob, "alt": "Image #1"}},
		{"id": "b", "k": "image", "p": {"blob": "0".repeat(64), "actions": annotate}}
	]}]]));
	pane.sync();
	image_callbacks_until(&mut pane, |pane| image_is_ready(pane, "a"));
	let a = pane.el("a").expect("image a");
	assert!(pane.app.ui.has_class(a, "sf-zoom"));
	pane.frame(json!([["set", "a", {"actions": annotate}]]));
	pane.sync();
	assert!(!pane.app.ui.has_class(a, "sf-zoom"), "no zoom-in cursor");
	assert!(pane.app.ui.has_class(a, "sf-annotate"));
	assert_eq!(all(&pane, "[data-id='a'] .sf-img-edit").len(), 1, "the hover pen");
	let b = pane.el("b").expect("image b");
	assert!(!pane.app.ui.has_class(b, "sf-annotate"), "no picture to annotate");
	pane.click(a);
	pane.sync();
	let out = pane.view.take();
	assert!(
		out.contains(&Output::Annotate { node: "a".into(), blob, name: "Image #1".into() }),
		"{out:?}"
	);
	assert!(!out.iter().any(|o| matches!(o, Output::Zoom { .. })), "{out:?}");
	pane.click(b);
	pane.sync();
	let out = pane.view.take();
	assert!(
		out.iter().any(|o| matches!(o, Output::Event(e)
			if e["ev"] == "action" && e["id"] == "b" && e["act"] == "annotate")),
		"{out:?}"
	);
	// The program's own click: the hand, neither zoom nor pen.
	pane.frame(json!([["set", "a", {"actions": {"click": "pick"}}]]));
	pane.sync();
	assert!(!pane.app.ui.has_class(a, "sf-zoom"));
	assert!(!pane.app.ui.has_class(a, "sf-annotate"));
	assert!(all(&pane, "[data-id='a'] .sf-img-edit").is_empty());
}

#[test]
fn raster_errors_become_truthful_placeholders_without_uploads() {
	for (blob, wire) in
		[image_blob(b"\x89PNG\r\n\x1a\nnot a valid PNG", "image/png"), image_png(16_385, 1)]
	{
		let mut pane = Pane::new();
		pane.screen.feed(&wire);
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "image", "k": "image", "p": {"blob": blob, "alt": "bad image"}}
		]}]]));
		pane.sync();
		image_callbacks_until(&mut pane, |pane| {
			let el = pane.el("image").expect("mounted");
			let card = pane.app.ui.children(el)[0];
			pane
				.app
				.ui
				.node(card)
				.attr("aria-busy".into())
				.and_then(|v| v.text())
				.as_deref()
				== Some("false")
		});
		let el = pane.el("image").expect("error card");
		assert!(pane.app.ui.has_class(el, "missing"));
		assert!(!pane.app.ui.has_class(el, "sf-zoom"));
		assert!(pane.app.ui.images.is_empty());
	}
}

#[test]
fn raster_replacement_and_unmount_before_callback_cannot_resurrect_pixels() {
	let mut pane = Pane::new();
	let (wide, wide_wire) = image_png(2, 1);
	let (tall, tall_wire) = image_png(1, 2);
	pane.screen.feed(&wide_wire);
	pane.screen.feed(&tall_wire);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "image", "k": "image", "p": {"blob": wide, "w": 80}},
		{"id": "gone", "k": "image", "p": {"blob": wide}}
	]}]]));
	pane.sync();
	pane.frame(json!([["set", "image", {"blob": tall}], ["del", "gone"]]));
	pane.sync();
	image_callbacks_until(&mut pane, |pane| image_is_ready(pane, "image"));
	assert!(pane.el("gone").is_none());
	let el = pane.el("image").expect("replacement");
	let frame = pane.app.ui.children(el)[0];
	assert_eq!(pane.app.ui.node(frame).intrinsic, Some(Size::new(80.0, 160.0)));
	assert_eq!(pane.app.ui.images.len(), 1, "the abandoned shared decode never uploads");

	// Even a completed worker result must wait for the UI callback: removing
	// its last subscriber before that callback cannot leave a live upload.
	let (another, wire) = image_png(3, 1);
	pane.screen.feed(&wire);
	pane.frame(
		json!([["add", "gone", "main", null, {"id": "gone", "k": "image", "p": {"blob": another}}]]),
	);
	pane.sync();
	pane.frame(json!([["del", "gone"]]));
	pane.sync();
	pane.now += 16.0;
	pane.app.ui.update(pane.now);
	pane.app.ui.run_callbacks();
	assert!(pane.el("gone").is_none());
	assert_eq!(pane.app.ui.images.len(), 1);
}

/// The media outputs the view queued since the last call.
fn media_outputs(pane: &mut Pane) -> Vec<Output> {
	pane
		.view
		.take()
		.into_iter()
		.filter(|out| matches!(out, Output::Media { .. } | Output::Unmedia { .. }))
		.collect()
}

/// An [`Output::Media`] of node `node` in slot `el`.
fn media(node: &str, el: NodeId, path: &str, rev: Option<&str>, link: Option<&str>) -> Output {
	Output::Media {
		node: node.to_owned(),
		el,
		path: path.to_owned(),
		rev: rev.map(str::to_owned),
		link: link.map(str::to_owned),
	}
}

/// An [`Output::Unmedia`] of node `node`.
fn unmedia(node: &str) -> Output {
	Output::Unmedia { node: node.to_owned() }
}

#[test]
fn media_slots_tell_the_host_when_to_mount_and_drop_their_viewer() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "old", "k": "media", "p": {"path": "/repo/a.png", "rev": "HEAD", "link": "cmp"}},
		{"id": "box", "k": "col", "c": [
			{"id": "new", "k": "media", "p": {"path": "/repo/a.png", "link": "cmp"}}
		]}
	]}]]));
	pane.sync();
	let (old, new) = (pane.el("old").expect("old slot"), pane.el("new").expect("new slot"));
	assert!(pane.app.ui.has_class(old, "sf-media"));
	assert!(pane.app.ui.children(old).is_empty(), "the host fills the slot");
	assert_eq!(media_outputs(&mut pane), [
		media("old", old, "/repo/a.png", Some("HEAD"), Some("cmp")),
		media("new", new, "/repo/a.png", None, Some("cmp")),
	]);
	pane.sync();
	assert_eq!(media_outputs(&mut pane), [] as [Output; 0], "told once");

	// Only what it shows tells the host again, into the same slot.
	pane.frame(json!([["set", "old", {"title": "Before"}]]));
	pane.sync();
	assert_eq!(media_outputs(&mut pane), [] as [Output; 0], "a common prop");
	pane.frame(json!([["set", "old", {"rev": ":0"}]]));
	pane.sync();
	assert_eq!(media_outputs(&mut pane), [media(
		"old",
		old,
		"/repo/a.png",
		Some(":0"),
		Some("cmp")
	)]);

	// Removed, alone or with its parent: dropped once.
	pane.frame(json!([["del", "old"]]));
	pane.sync();
	pane.sync();
	assert_eq!(media_outputs(&mut pane), [unmedia("old")]);
	pane.frame(json!([["del", "box"]]));
	pane.sync();
	assert_eq!(media_outputs(&mut pane), [unmedia("new")]);

	// Added again: a new slot, told again.
	pane.frame(json!([["add", "old", "main", null,
		{"id": "old", "k": "media", "p": {"path": "/repo/a.png"}}
	]]));
	pane.sync();
	let again = pane.el("old").expect("slot again");
	assert_eq!(media_outputs(&mut pane), [media("old", again, "/repo/a.png", None, None)]);

	// The kind changing under the same id drops it.
	pane.frame(json!([["del", "old"], ["add", "old", "main", null,
		{"id": "old", "k": "text", "p": {"text": "gone"}}
	]]));
	pane.sync();
	assert_eq!(media_outputs(&mut pane), [unmedia("old")]);
	pane.frame(json!([["del", "old"], ["add", "old", "main", null,
		{"id": "old", "k": "media", "p": {"path": "/repo/b.png"}}
	]]));
	pane.sync();
	let last = pane.el("old").expect("slot");
	assert_eq!(media_outputs(&mut pane), [media("old", last, "/repo/b.png", None, None)]);

	// The view going drops what it still shows, untaken outputs first.
	pane.frame(json!([["add", "late", "main", null,
		{"id": "late", "k": "media", "p": {"path": "c.pdf"}}
	]]));
	pane.sync();
	let late = pane.el("late").expect("late slot");
	let Pane { mut app, view, .. } = pane;
	let mut gone = view.unmount(&mut app.ui);
	assert_eq!(gone.remove(0), media("late", late, "c.pdf", None, None));
	gone.sort_by_key(|out| format!("{out:?}"));
	assert_eq!(gone, [unmedia("late"), unmedia("old")]);
}

#[test]
fn media_slots_leaving_the_mounted_window_drop_their_viewer_and_come_back() {
	let mut pane = Pane::new();
	let mut blocks = vec![json!({"id": "shot", "k": "media", "p": {"path": "a.png"}})];
	blocks.extend((0..200).map(
		|i| json!({"id": format!("padding{i}"), "k": "text", "p": {"text": format!("padding {i}")}}),
	));
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	pane.sync_range(0.0, 300.0);
	let el = pane.el("shot").expect("mounted");
	assert_eq!(media_outputs(&mut pane), [media("shot", el, "a.png", None, None)]);
	let height = pane.view.height(&mut pane.app.ui);
	pane.sync_range(height - 100.0, height);
	assert!(pane.el("shot").is_none(), "virtualized away");
	assert_eq!(media_outputs(&mut pane), [unmedia("shot")]);
	pane.sync_range(0.0, 300.0);
	let el = pane.el("shot").expect("remounted");
	assert_eq!(media_outputs(&mut pane), [media("shot", el, "a.png", None, None)]);
}

#[test]
fn media_slots_take_a_default_height_fill_a_sized_column_and_obey_max() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "flow", "k": "media", "p": {"path": "a.png"}},
		{"id": "capped", "k": "media", "p": {"path": "a.png", "max": {"h": "4lines"}}},
		{"id": "tall", "k": "col", "p": {"min": {"h": "40lines"}}, "c": [
			{"id": "fill", "k": "media", "p": {"path": "a.png"}}
		]}
	]}]]));
	pane.sync();
	pane.app.ui.update(pane.now);
	let h = |id: &str| pane.app.ui.rect_now(pane.el(id).expect("drawn")).raw().h;
	let line = h("capped") / 4.0;
	assert!(line > 10.0, "a line is {line}px");
	assert!((h("flow") - 20.0 * line).abs() < 1.0, "default {}", h("flow"));
	assert!((h("fill") - 40.0 * line).abs() < 1.0, "filled {}", h("fill"));
	assert!(
		pane
			.app
			.ui
			.rect_now(pane.el("flow").expect("drawn"))
			.raw()
			.w
			> 700.0,
		"full width"
	);
}

#[test]
fn a_long_main_mounts_only_the_blocks_near_the_viewport() {
	let mut pane = Pane::new();
	let blocks: Vec<Value> = (0..400)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}")}}))
		.collect();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	pane.sync_range(0.0, 300.0);
	let drawn = |pane: &Pane| {
		(0..400)
			.filter(|i| pane.el(&format!("t{i}")).is_some())
			.count()
	};
	let first = drawn(&pane);
	assert!(first > 0 && first < 200, "mounted {first} of 400");
	assert!(pane.el("t0").is_some() && pane.el("t399").is_none());
	// Scrolling to the end moves the window there.
	let height = pane.view.height(&mut pane.app.ui);
	pane.sync_range(height - 300.0, height);
	pane.sync_range(height - 300.0, height);
	assert!(pane.el("t399").is_some() && pane.el("t0").is_none());
	// Nodes outside the window stay addressable: an op on one applies.
	pane.frame(json!([["text", "t0", "replace", "edited"]]));
	pane.sync_range(0.0, 300.0);
	let t0 = pane.el("t0").expect("t0 back in the window");
	assert_eq!(pane.app.ui.text_content(t0), "edited");
}

#[test]
fn blocks_scrolled_back_into_the_window_skip_their_arrival() {
	let mut pane = Pane::new();
	pane.app.ui.add_sheet(
		"arrival.css",
		"@keyframes arrive{from{opacity:0}}
		 .sf-main>[data-role=probe]{animation:arrive 1s both}",
	);
	let block = |i: usize| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}"), "role": "probe"}});
	let blocks: Vec<Value> = (0..200).map(block).collect();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	let opacity = |pane: &mut Pane, id: &str| {
		pane.app.ui.update(pane.now);
		let el = pane.el(id).expect("mounted");
		pane
			.app
			.ui
			.node(el)
			.style()
			.computed
			.number(Property::Opacity)
	};
	pane.sync_range(0.0, 300.0);
	assert_eq!(opacity(&mut pane, "t0"), Some(0.0), "a first mount arrives");
	let height = pane.view.height(&mut pane.app.ui);
	pane.sync_range(height - 300.0, height);
	pane.sync_range(height - 300.0, height);
	assert!(pane.el("t0").is_none(), "t0 leaves the window");
	pane.sync_range(0.0, 300.0);
	assert_eq!(opacity(&mut pane, "t0"), Some(1.0), "a block scrolled back shows at once");
	// A block added to `main` arrives wherever the window is.
	pane.frame(json!([["add", "t200", "main", null, block(200)]]));
	let height = pane.view.height(&mut pane.app.ui);
	pane.sync_range(height - 300.0, height);
	pane.sync_range(height - 300.0, height);
	assert_eq!(opacity(&mut pane, "t200"), Some(0.0), "a new block arrives");
}

#[test]
fn switching_conversations_shows_the_replayed_reply_on_the_first_frame() {
	let mut pane = Pane::new();
	pane.view.pace(true);
	pane.clip(360.0);
	pane.main(&[json!({"id": "old", "k": "text", "p": {"role": "omp.assistant", "text": "Main"}})]);
	let text = "word ".repeat(3000);
	pane.frame(json!([
		["del", "old"],
		["add", "agent", "main", null, {"id": "agent", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "reply", "k": "md", "p": {"stream": true, "text": text}},
		]}],
	]));
	pane.sync();
	let agent = pane.el("agent").expect("replacement mounted");
	let ui = &pane.app.ui;
	for el in [pane.region(), agent] {
		assert_eq!(ui.node(el).style().computed.number(Property::Opacity), Some(1.0));
	}
	assert_eq!(ui.text_content(agent).matches("word").count(), 3000);
}

#[test]
fn a_moved_node_keeps_its_element_and_its_arrival_does_not_replay() {
	let mut pane = Pane::new();
	pane.app.ui.add_sheet(
		"arrival.css",
		"@keyframes arrive{from{opacity:0}}
		 [data-role=probe]{animation:arrive 1s both}",
	);
	let opacity = |pane: &mut Pane, el: NodeId| {
		pane.app.ui.update(pane.now);
		pane
			.app
			.ui
			.node(el)
			.style()
			.computed
			.number(Property::Opacity)
	};
	// omp's first frame docks its composer bare.
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "ed", "k": "col", "p": {"role": "probe"}, "c": [{"id": "draft", "k": "text", "p": {"text": "draft"}}]},
		{"id": "b", "k": "col", "c": [{"id": "x", "k": "text", "p": {"text": "x", "role": "probe"}}]},
	]}]]));
	pane.sync();
	let (ed, x) = (pane.el("ed").expect("ed drawn"), pane.el("x").expect("x drawn"));
	assert_eq!(opacity(&mut pane, ed), Some(0.0), "a first mount arrives");
	pane.now = 2000.0;
	pane.sync();
	assert_eq!(opacity(&mut pane, ed), Some(1.0));
	// The runtime wraps it in a column of its own: the new parent is drawn
	// inside the old one.
	pane.frame(
		json!([["add", "w", "dock", "ed", {"id": "w", "k": "col"}], ["move", "ed", "w", null]]),
	);
	pane.sync();
	let w = pane.el("w").expect("w drawn");
	assert_eq!(pane.el("ed"), Some(ed), "a move keeps the element");
	assert_eq!(pane.app.ui.parent(ed), Some(w));
	assert_eq!(pane.app.ui.text_content(ed), "draft", "and what it holds");
	pane.now = 2100.0;
	pane.sync();
	assert_eq!(opacity(&mut pane, ed), Some(1.0), "a moved node does not arrive again");
	// Into a parent drawn before the one it leaves.
	pane.frame(json!([["move", "x", "w", null]]));
	pane.sync();
	assert_eq!(pane.el("x"), Some(x), "a node taken by an earlier parent stays");
	assert_eq!(pane.app.ui.parent(x), Some(w));
	// Out of a parent deleted in the same frame.
	pane.frame(json!([["move", "ed", "dock", null], ["move", "x", "dock", null], ["del", "w"]]));
	pane.sync();
	assert_eq!(pane.el("ed"), Some(ed), "a node moved out of a deleted parent stays");
	assert_eq!(pane.el("x"), Some(x));
	assert_eq!(pane.el("w"), None);
	pane.now = 2200.0;
	pane.sync();
	assert_eq!(opacity(&mut pane, ed), Some(1.0));
	assert_eq!(opacity(&mut pane, x), Some(1.0));
}

#[test]
fn a_few_huge_blocks_mount_only_those_in_view() {
	let body = "a line\n".repeat(120);
	let mut huge = Pane::new();
	let blocks: Vec<Value> = (0..12)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": body}}))
		.collect();
	huge.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	huge.sync_range(0.0, 300.0);
	let main = huge.region();
	assert!(huge.app.ui.mounted_items(main).len() < 12);
	assert!(huge.el("t0").is_some() && huge.el("t11").is_none());
	let height = huge.view.height(&mut huge.app.ui);
	huge.sync_range(height - 300.0, height);
	huge.sync_range(height - 300.0, height);
	assert!(huge.el("t11").is_some() && huge.el("t0").is_none());
}

/// A paced view ([`View::pace`], a host pane) fills an empty transcript's
/// first window a few blocks a frame, unseen until the window is whole; it
/// then shows what an unpaced view shows at once, where that shows it.
#[test]
fn a_paced_view_fills_its_first_window_a_few_blocks_a_frame_unseen() {
	let open = |paced: bool| {
		let mut pane = Pane::new();
		pane.view.pace(paced);
		let blocks: Vec<Value> = (0..1000)
			.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}")}}))
			.collect();
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
		pane.clip(300.0);
		pane
	};
	// The blocks in sight (300 px from the host's top), with where they show.
	let shown = |pane: &Pane| -> Vec<(String, f32)> {
		let main = pane.region();
		let ui = &pane.app.ui;
		ui.children(main)
			.iter()
			.filter_map(|&el| {
				let y = ui.offset_in(el, pane.host)[1] - pane.scroll_top();
				let h = ui.node(el).layout().height;
				(y + h > 0.0 && y < 300.0).then(|| (ui.text_content(el), y))
			})
			.collect()
	};
	let opacity = |pane: &mut Pane| {
		pane.app.ui.update(pane.now);
		let main = pane.region();
		pane
			.app
			.ui
			.node(main)
			.style()
			.computed
			.number(Property::Opacity)
	};
	// Compared once the chat style's padding has eased in (~500 ms).
	let settle = |pane: &mut Pane| {
		pane.now = 2000.0;
		pane.sync();
		shown(pane)
	};
	let mut whole = open(false);
	whole.sync();
	let want = settle(&mut whole);
	assert!(want.len() > 3, "a screenful: {want:?}");
	let mut paced = open(true);
	let main = paced.region();
	let eager = whole.app.ui.mounted_items(whole.region()).len();
	paced.now += 8.0;
	paced.sync();
	let first_mounted = paced.app.ui.mounted_items(main).len();
	assert!(
		first_mounted >= want.len() && first_mounted < eager,
		"first frame mounts visible blocks immediately ({first_mounted}) without eager lookahead \
		 ({eager})"
	);
	assert!(
		!paced.app.ui.has_class(main, "sf-filling"),
		"a screenful of visible blocks shows immediately without hiding"
	);
	assert_eq!(opacity(&mut paced), Some(1.0), "visible immediately");
	// Remaining off-screen lookahead paces in at most 3 blocks per frame.
	let mut frames = 0;
	while paced.app.ui.items_pending(main) {
		paced.now += 8.0;
		let before = paced.app.ui.mounted_items(main).len();
		paced.sync();
		let mounted = paced.app.ui.mounted_items(main).len();
		assert!(
			mounted <= before + 3,
			"lookahead frame {frames} mounted {before} → {mounted} blocks"
		);
		frames += 1;
		assert!(frames < 40, "lookahead settles");
	}
	assert_eq!(settle(&mut paced), want);
}

#[test]
fn a_hidden_warmup_paces_even_visible_rows_but_a_capture_finishes_the_window() {
	let mut pane = Pane::new();
	pane.unseen = true;
	pane.view.pace_hidden(true);
	let blocks: Vec<_> = (0..10)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("line {i}")}}))
		.collect();
	pane.frame(json!([["add", "main", "s1", null, {"id":"main","k":"col","c":blocks}]]));
	pane.clip(500.0);
	let main = pane.region();
	// The first fit can establish the viewport without mounting rows.
	// Require progress on successive warm frames before a capture takes over.
	let mut previous = 0;
	for _ in 0..4 {
		pane.sync();
		let mounted = pane.app.ui.mounted_items(main).len();
		assert!(mounted <= previous + 3, "warm-up mounted {previous} → {mounted}");
		assert!(pane.view.window_pending(&pane.app.ui));
		if previous > 0 && mounted > previous {
			previous = mounted;
			break;
		}
		previous = mounted;
	}
	assert!((4..=6).contains(&previous), "warm-up reached {previous} rows");
	pane.view.pace_hidden(false);
	pane.sync();
	assert_eq!(pane.app.ui.mounted_items(main), 0..10);
	assert!(!pane.app.ui.has_class(main, "sf-filling"));
}

#[test]
fn short_rendered_replies_with_large_sources_do_not_burst_through_a_paced_fit() {
	let mut pane = Pane::new();
	pane.view.pace(true);
	// The sources take work to parse but definitions occupy no lines in
	// the result. Measuring one reply brings another into the viewport in
	// the same fit; that must not replenish the frame's mount budget.
	let defs = (0..256).fold(String::new(), |mut s, i| {
		writeln!(s, "[reference-{i}]: https://example.com/{i}").expect("write string");
		s
	});
	let blocks: Vec<_> = (0..6)
		.map(|i| json!({"id":format!("m{i}"),"k":"md","p":{"text":format!("Reply {i}\n\n{defs}")}}))
		.collect();
	pane.frame(json!([["add", "main", "s1", null, {"id":"main","k":"col","c":blocks}]]));
	pane.clip(400.0);
	let main = pane.region();
	let mut previous = 0;
	for _ in 0..16 {
		pane.sync();
		let count = pane.app.ui.mounted_items(main).len();
		assert!(count <= previous + 1, "one frame mounted {previous} → {count} heavy replies");
		previous = count;
		if count == 6 && !pane.app.ui.has_class(main, "sf-filling") {
			return;
		}
	}
	panic!("all six visible replies must eventually show");
}

/// Frames go on while the timeline stands still (`freeze-anims`): a paced
/// fill still mounts a few blocks a frame, and ends.
#[test]
fn a_paced_fill_ends_while_the_timeline_stands_still() {
	let mut pane = Pane::new();
	pane.view.pace(true);
	let blocks: Vec<Value> = (0..1000)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}")}}))
		.collect();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	// Tall enough to exceed the immediate visible threshold so a hidden paced
	// fill starts.
	pane.app.ui.set_viewport(800.0, 2000.0, 1.0);
	pane.clip(2000.0);
	let main = pane.region();
	pane.sync();
	assert!(pane.app.ui.has_class(main, "sf-filling"), "a paced fill starts");
	for _ in 0..60 {
		pane.sync();
		if !pane.app.ui.has_class(main, "sf-filling") {
			return;
		}
	}
	panic!("the fill never ends while `now` stands at {}", pane.now);
}

#[test]
fn replacing_user_cards_with_folded_calls_does_not_show_the_old_messages() {
	for (ids, separate) in [(["u1", "u2"], false), (["t1", "t2"], false), (["u1", "u2"], true)] {
		let mut pane = Pane::new();
		pane.work = true;
		pane.app.ui.set_reduced_motion(true);
		pane.main(&[
			json!({"id": "u1", "k": "card", "p": {"role": "omp.user"}, "c": [
				{"id": "u1.body", "k": "md", "p": {"text": "Earlier message one"}}
			]}),
			json!({"id": "u2", "k": "card", "p": {"role": "omp.user"}, "c": [
				{"id": "u2.body", "k": "md", "p": {"text": "Earlier message two"}}
			]}),
			answer("answer"),
		]);
		pane.pass(500.0);
		let old = [pane.el("u1").unwrap(), pane.el("u2").unwrap()];
		assert!(old.iter().all(|&el| pane.app.ui.node(el).layout().has_box));

		let mut ops = vec![json!(["del", "u1"]), json!(["del", "u2"])];
		if separate {
			pane.frame(json!(std::mem::take(&mut ops)));
			pane.sync();
		}
		ops.extend([
			json!(["add", ids[0], "main", "answer", ran(ids[0], "First step", "done")]),
			json!(["add", ids[1], "main", "answer", ran(ids[1], "Second step", "done")]),
		]);
		pane.frame(json!(ops));
		pane.sync();

		let ui = &pane.app.ui;
		assert!(
			!old
				.iter()
				.any(|&el| ui.contains(el) && ui.node(el).layout().has_box),
			"deleted user cards must not be visible (ids: {ids:?}, separate frame: {separate})"
		);
		assert_eq!(work_lines(&pane), ["First step", "Second step"]);
		for (id, step) in ids.into_iter().zip(["First step", "Second step"]) {
			let output = format!("{id}.output");
			assert!(
				pane
					.el(&output)
					.is_none_or(|el| !pane.app.ui.node(el).layout().has_box)
			);
			pane.click(work_line(&pane, step));
			pane.sync();
			assert!(pane.app.ui.node(pane.el(&output).unwrap()).layout().has_box);
		}
	}
}

#[test]
fn folded_work_blocks_mount_as_stubs_or_not_at_all_and_do_not_delay_the_bottom_answer() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.view.pace(true);
	let mut blocks: Vec<Value> = vec![json!({"id": "q", "k": "md", "p": {"text": "Fix it"}})];
	for i in 0..80 {
		let mut call = bash(&format!("t{i}"), &format!("Step {i}"), "done");
		call["c"] =
			json!([{"id": format!("t{i}.out"), "k": "text", "p": {"text": format!("output {i}")}}]);
		blocks.push(call);
	}
	blocks.push(answer("a"));
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	pane.clip(300.0);
	pane.sync();
	let main = pane.region();
	assert!(
		!pane.app.ui.has_class(main, "sf-filling"),
		"folded work blocks cost no pacing budget so the answer shows immediately"
	);
	assert!(pane.el("a").is_some(), "bottom answer is mounted on the first frame");
	assert!(
		pane.el("t0.out").is_none(),
		"folded tool children are not eagerly mounted before expansion"
	);
	assert!(pane.el("t1").is_none(), "a step the head holds joins its first and mounts nothing");
	pane.click(with_class(&pane, "sf-work-head")[0]);
	pane.sync();
	pane.pass(FOLDED_MS);
	pane.click(work_line(&pane, "Step 0"));
	pane.sync();
	assert!(
		pane.el("t0.out").is_some(),
		"opening a folded step hydrates its tool and body on demand"
	);
}

/// A run holding far more steps under its "+N" than the engine mounts live
/// rows: the steps it holds take no room and are no items of their own, so
/// the window reaches the blocks after the run on the same screen.
#[test]
fn a_run_holding_hundreds_of_steps_leaves_the_blocks_after_it_mounted() {
	let mut pane = Pane::new();
	pane.work = true;
	let mut blocks: Vec<Value> = vec![json!({"id": "q", "k": "md", "p": {"text": "Fix it"}})];
	blocks.extend((0..700).map(|i| bash(&format!("t{i}"), &format!("Step {i}"), "done")));
	blocks.extend([
		answer("a"),
		json!({"id": "q2", "k": "md", "p": {"text": "Thanks"}}),
		answer("a2"),
	]);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	pane.clip(2000.0);
	pane.sync();
	assert_eq!(pane.child_text(with_class(&pane, "sf-work-more")[0], "sf-work-more-count"), "+695");
	for id in ["q", "a", "q2", "a2"] {
		assert!(pane.el(id).is_some(), "{id} past the run mounts");
	}
	assert!(pane.el("t300").is_none(), "a step the head holds mounts nothing");
	let main = pane.region();
	assert!(
		pane.app.ui.items_len(main) < 20,
		"the held steps join the run's first: {} items",
		pane.app.ui.items_len(main)
	);
	assert!(
		pane.app.ui.children(main).len() < 40,
		"main holds no element per folded step: {}",
		pane.app.ui.children(main).len()
	);
}

/// A paced view shown again ([`View::returned`]) whose window output moved
/// off everything it held fills that window in a few blocks a frame,
/// unseen, ending where an unpaced view shows it. A jump while shown draws
/// the same destination immediately without mounting the whole lookahead.
#[test]
fn a_returning_view_fills_a_window_it_holds_nothing_of_a_few_blocks_a_frame() {
	let block =
		|i: usize| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}")}});
	let open = |paced: bool| {
		let mut pane = Pane::new();
		pane.view.pace(paced);
		let blocks: Vec<Value> = (0..400).map(block).collect();
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
		pane.clip(300.0);
		for _ in 0..20 {
			pane.now += 8.0;
			pane.sync();
		}
		pane
	};
	let shown = |pane: &Pane| -> Vec<(String, f32)> {
		let main = pane.region();
		let ui = &pane.app.ui;
		ui.children(main)
			.iter()
			.filter_map(|&el| {
				let y = ui.offset_in(el, pane.host)[1] - pane.scroll_top();
				let h = ui.node(el).layout().height;
				(y + h > 0.0 && y < 300.0).then(|| (ui.text_content(el), y))
			})
			.collect()
	};
	// Shown, a jump to the end draws its visible blocks at once; hidden,
	// 400 more blocks arrive; shown again, the host takes the view to the
	// new end in the fit it comes back in (Tern's grid holds the end).
	let jump_and_return = |pane: &mut Pane, stream: bool| {
		pane.scroll_end();
		let main = pane.region();
		pane.now += 8.0;
		pane.sync();
		let jumped = (shown(pane), pane.app.ui.mounted_items(main).len());
		assert!(jumped.0.iter().any(|(text, _)| text == "block 399"), "jump reached the end");
		assert!(!pane.app.ui.has_class(main, "sf-filling"), "scrolling never hides the chat");
		for _ in 0..20 {
			if !pane.app.ui.items_pending(main) {
				break;
			}
			pane.now += 8.0;
			pane.sync();
		}
		assert!(!pane.app.ui.items_pending(main), "the jump's lookahead filled");
		pane.view.away();
		pane.hide(true);
		let ops: Vec<Value> = (400..800)
			.map(|i| {
				let mut node = block(i);
				if stream {
					node["k"] = json!("md");
					node["p"]["stream"] = json!(true);
				}
				json!(["add", format!("t{i}"), "main", null, node])
			})
			.collect();
		pane.frame(Value::Array(ops));
		pane.hide(false);
		pane.sync();
		pane.scroll_end();
		pane.view.returned();
		jumped
	};
	let mut whole = open(false);
	let (visible, eager) = jump_and_return(&mut whole, false);
	whole.now = 4000.0;
	whole.sync();
	let want = shown(&whole);
	assert!(want.iter().any(|(text, _)| text == "block 799"), "the new end: {want:?}");
	let mut paced = open(true);
	let (jumped, on_jump) = jump_and_return(&mut paced, false);
	assert_eq!(jumped, visible, "the first frame shows the same blocks at the same positions");
	assert!(on_jump < eager, "the jump mounted {on_jump} blocks; the full window holds {eager}");
	let main = paced.region();
	paced.now += 8.0;
	paced.sync();
	let first = paced.app.ui.mounted_items(main);
	assert_eq!(first.end, 800, "returning at the bottom anchors at the last block first: {first:?}");
	assert!(
		!paced.app.ui.has_class(main, "sf-filling"),
		"returning mounts the visible bottom blocks immediately without hiding"
	);
	assert!(
		shown(&paced).iter().any(|(text, _)| text == "block 799"),
		"bottom block shows on the very first frame after return"
	);
	// Off-screen lookahead above grows upward at most 3 blocks per frame.
	let mut frames = 0;
	while paced.app.ui.items_pending(main) {
		paced.now += 8.0;
		let held = paced.app.ui.mounted_items(main);
		paced.sync();
		let mounted = paced.app.ui.mounted_items(main);
		assert!(
			mounted.start <= held.start,
			"lookahead grows upward from bottom: {held:?} → {mounted:?}"
		);
		let new = mounted.clone().filter(|i| !held.contains(i)).count();
		assert!(
			new <= 3,
			"lookahead frame {frames} mounted {new} new blocks: {held:?} → {mounted:?}"
		);
		frames += 1;
		assert!(frames < 40, "lookahead settles");
	}
	paced.now = 4000.0;
	paced.sync();
	assert_eq!(shown(&paced), want);

	// A delayed block can receive another append before its first draw.
	// Even then, none of its old text plays back.
	let mut paced = open(true);
	jump_and_return(&mut paced, true);
	paced.now += 8.0;
	paced.sync();
	let main = paced.region();
	let delayed = paced.app.ui.mounted_items(main).start - 1;
	let id = format!("t{delayed}");
	paced.frame(json!([["text", id, "append", " still streaming"]]));
	let reply = (0..40)
		.find_map(|_| {
			paced.now += 8.0;
			paced.sync();
			paced.el(&id)
		})
		.expect("lookahead drew the deferred reply");
	assert!(paced.app.ui.has_class(reply, "sf-back"), "no entrance for a hidden reply");
	assert_eq!(
		paced.app.ui.text_content(reply),
		format!("block {delayed} still streaming"),
		"the reply first draws whole rather than typing the backlog"
	);
}

#[test]
fn a_thousand_block_transcript_mounts_a_screenful_and_scrolls_back_in_place() {
	let mut pane = Pane::new();
	let blocks: Vec<Value> = (0..1000)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}")}}))
		.collect();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	pane.clip(300.0);
	pane.sync();
	let main = pane.region();
	let mounted = pane.app.ui.mounted_items(main);
	assert!(mounted.start == 0 && mounted.len() < 40, "mounted {mounted:?} of 1000");
	assert_eq!(pane.app.ui.items_len(main), 1000);
	// The middle, then up again into blocks never laid out: they mount
	// above what shows (their estimates replaced by their heights) and what
	// showed moves by the scroll alone.
	let middle = pane.app.ui.max_scroll(pane.host)[1] / 2.0;
	pane.scroll_to(middle);
	pane.sync();
	pane.sync();
	let mounted = pane.app.ui.mounted_items(main);
	assert!(mounted.start > 0 && mounted.len() < 40, "mounted {mounted:?} of 1000");
	let first = pane
		.app
		.ui
		.item_element(main, mounted.start + 1)
		.expect("a block in view");
	let shown = |pane: &Pane| pane.app.ui.offset_in(first, pane.host)[1] - pane.scroll_top();
	let before = shown(&pane);
	let top = pane.scroll_top();
	pane.scroll_to(top - 200.0);
	pane.sync();
	pane.sync();
	assert!(pane.app.ui.mounted_items(main).start < mounted.start, "earlier blocks mount");
	let after = shown(&pane);
	assert!(
		(after - (before + 200.0)).abs() < 1.0,
		"the block shown at {before} moved to {after}, not by the 200 px scrolled"
	);
}

#[test]
fn the_message_read_stays_put_through_structural_edits() {
	let mut pane = Pane::new();
	pane
		.app
		.ui
		.add_sheet("anchor.css", ".sf-main>[data-role=anchor]{height:80px;margin:0}");
	let blocks: Vec<Value> = (0..20)
		.map(|i| {
			json!({
				"id": format!("a{i}"), "k": "text",
				"p": {"text": format!("message {i}"), "role": "anchor"},
			})
		})
		.collect();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	pane.sync();
	pane.sync_range(0.0, 160.0);
	// Read 10 px into a4.
	let shown = |pane: &Pane, id: &str| {
		let el = pane.el(id).expect("mounted");
		pane.app.ui.offset_in(el, pane.host)[1] - pane.scroll_top()
	};
	let top = shown(&pane, "a4") + pane.scroll_top();
	pane.scroll_to(top + 10.0);
	pane.sync();
	assert!((shown(&pane, "a4") + 10.0).abs() < 0.5);
	for ops in [
		json!([["add", "new", "main", "a0", {"id": "new", "k": "text", "p": {"text": "new", "role": "anchor"}}]]),
		json!([["del", "a0"]]),
		json!([["move", "a4", "main", "a2"]]),
	] {
		pane.frame(ops.clone());
		pane.sync();
		pane.sync();
		assert!((shown(&pane, "a4") + 10.0).abs() < 0.5, "{ops}: a4 at {}", shown(&pane, "a4"));
	}
	// The message read deleted: what followed it stays where it showed.
	let next = shown(&pane, "a5");
	pane.frame(json!([["del", "a4"]]));
	pane.sync();
	pane.sync();
	assert!((shown(&pane, "a5") - next).abs() < 0.5, "a5 at {} for {next}", shown(&pane, "a5"));
}

#[test]
fn windowing_preserves_transcript_extent_and_settles_at_the_tail() {
	for chat in Chat::ALL {
		let mut pane = Pane::new();
		pane.chat = chat;
		pane
			.app
			.ui
			.add_sheet("windowing.css", ".sf-main>[data-role=probe]{height:52px;margin:3px 0 5px}");
		let blocks: Vec<Value> = (0..80)
			.map(|i| {
				json!({
					"id": format!("t{i}"), "k": "text",
					"p": {"text": format!("block {i}"), "role": "probe", "hidden": i % 9 == 1},
				})
			})
			.collect();
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
		pane.sync();
		let full = pane.view.height(&mut pane.app.ui);
		for view_h in [200.0, 450.0, 650.0] {
			for top in [0.0, full / 2.0, full - view_h] {
				pane.sync_range(top, top + view_h);
				let windowed = pane.view.height(&mut pane.app.ui);
				assert!(
					(windowed - full).abs() < 0.1,
					"{chat:?}: window at {top} changed transcript height from {full} to {windowed}"
				);
			}
			let drawn: Vec<_> = (0..80).map(|i| pane.el(&format!("t{i}"))).collect();
			assert!(drawn[0].is_none() && drawn[79].is_some());
			for _ in 0..8 {
				let height = pane.view.height(&mut pane.app.ui);
				pane.sync_range(height - view_h, height);
				let next: Vec<_> = (0..80).map(|i| pane.el(&format!("t{i}"))).collect();
				assert_eq!(next, drawn, "{chat:?}: an unchanged tail remounted blocks");
			}
		}
	}
}

#[test]
fn a_followed_tail_streaming_into_its_last_block_unmounts_nothing() {
	// Text streams into the last block of a windowed transcript and the
	// viewport follows it down: every frame moves the viewport and settles
	// the block's height, and every block mounted stays mounted (its
	// element and its arrival kept) until a new block needs the window.
	let mut pane = Pane::new();
	let blocks: Vec<Value> = (0..200)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}")}}))
		.collect();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	let follow = |pane: &mut Pane| {
		let height = pane.view.height(&mut pane.app.ui);
		((height - 450.0).max(0.0), height.max(450.0))
	};
	for _ in 0..16 {
		let end = follow(&mut pane);
		pane.sync_range(end.0, end.1);
	}
	let mounted = |pane: &Pane| -> Vec<(usize, NodeId)> {
		(0..200)
			.filter_map(|i| pane.el(&format!("t{i}")).map(|el| (i, el)))
			.collect()
	};
	let tail = mounted(&pane);
	assert!(!tail.is_empty() && tail.len() < 200 && tail[0].0 > 0, "windowed: {tail:?}");
	for line in 0..20 {
		pane.frame(json!([["text", "t199", "append", format!("\nline {line}")]]));
		let end = follow(&mut pane);
		pane.sync_range(end.0, end.1);
		assert_eq!(mounted(&pane), tail, "line {line}: the followed tail remounted blocks");
	}
	// A new block takes the window again, keeping what is still near.
	pane.frame(
		json!([["add", "t200", "main", null, {"id": "t200", "k": "text", "p": {"text": "new"}}]]),
	);
	// The host syncs the block in before it follows the new end.
	pane.sync();
	let end = follow(&mut pane);
	pane.sync_range(end.0, end.1);
	let last = tail.last().expect("mounted").1;
	assert_eq!(pane.el("t199"), Some(last), "the streamed block keeps its element");
	assert!(pane.el("t200").is_some(), "the new block mounts");
}

#[test]
fn changing_chat_spacing_keeps_a_windowed_tail_stable() {
	let mut pane = Pane::new();
	let blocks: Vec<Value> = (0..80)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": "first\nsecond"}}))
		.collect();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	for chat in Chat::ALL {
		pane.chat = chat;
		for _ in 0..16 {
			let height = pane.view.height(&mut pane.app.ui);
			pane.sync_range((height - 450.0).max(0.0), height.max(450.0));
		}
		let height = pane.view.height(&mut pane.app.ui);
		let drawn: Vec<_> = (0..80).map(|i| pane.el(&format!("t{i}"))).collect();
		assert!(drawn[0].is_none() && drawn[79].is_some());
		assert!(!pane.sync_range(height - 450.0, height), "{chat:?}: tail never settled");
		assert_eq!(
			(0..80)
				.map(|i| pane.el(&format!("t{i}")))
				.collect::<Vec<_>>(),
			drawn,
			"{chat:?}: changing chat style left an unstable window"
		);
	}
}

#[test]
fn an_unmeasured_reply_rewraps_after_a_resize_and_reestimates_on_edit() {
	let mut pane = Pane::new();
	pane.clip(200.0);
	let mut blocks: Vec<_> = (0..80)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": "line"}}))
		.collect();
	blocks[70]["p"]["text"] = json!("word ".repeat(200));
	pane.main(&blocks);
	let main = pane.region();
	let extent = |pane: &Pane| {
		assert!(pane.el("t70").is_none());
		let ui = &pane.app.ui;
		ui.item_top(main, 71) - ui.item_top(main, 70)
	};
	let wide = extent(&pane);
	pane.app.ui.set_viewport(400.0, 600.0, 1.0);
	pane.sync();
	assert!(extent(&pane) > wide);
	pane.frame(json!([["text", "t70", "replace", "short"]]));
	pane.sync();
	assert!(extent(&pane) < wide);
}

#[test]
fn narrowing_keeps_a_windowed_tail_mounted() {
	// A split narrows the pane frame by frame: every width must keep the
	// blocks on screen mounted, or they drop out and replay their arrival.
	let mut pane = Pane::new();
	let blocks: Vec<Value> = (0..80)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": "first\nsecond"}}))
		.collect();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	for _ in 0..16 {
		let height = pane.view.height(&mut pane.app.ui);
		pane.sync_range((height - 450.0).max(0.0), height.max(450.0));
	}
	let tail: Vec<_> = (0..80)
		.filter_map(|index| pane.el(&format!("t{index}")).map(|el| (index, el)))
		.collect();
	assert!(tail.last().is_some_and(|(index, _)| *index == 79));
	for width in [760.0, 720.0, 680.0, 640.0] {
		pane.app.ui.set_viewport(width, 600.0, 1.0);
		let height = pane.view.height(&mut pane.app.ui);
		pane.sync_range(height - 450.0, height);
		for &(index, el) in &tail {
			assert_eq!(
				pane.el(&format!("t{index}")),
				Some(el),
				"at {width}px visible block {index} was remounted"
			);
		}
	}
}

#[test]
fn a_dock_redraw_keeps_a_virtualized_main_at_its_height() {
	// A status line ticking in the dock while the transcript is windowed:
	// `main`'s spacers must stay, or the block shrinks and the pane's
	// scroll position collapses towards the top.
	let mut pane = Pane::new();
	let blocks: Vec<Value> = (0..400)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}")}}))
		.collect();
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "st", "k": "text", "p": {"text": "working 0"}},
		]}],
	]));
	pane.sync_range(0.0, 300.0);
	// Follow the end until what the window measured settles it.
	let mut end = (0.0, 0.0);
	for _ in 0..6 {
		let height = pane.view.height(&mut pane.app.ui);
		end = (height - 300.0, height);
		pane.sync_range(end.0, end.1);
	}
	let height = pane.view.height(&mut pane.app.ui);
	pane.frame(json!([["text", "st", "replace", "working 1"]]));
	assert!(pane.sync_range(end.0, end.1));
	assert_eq!(pane.view.height(&mut pane.app.ui), height);
	assert!(pane.el("t399").is_some() && pane.el("t0").is_none());
}

#[test]
fn a_clamped_tool_counts_the_same_hidden_lines_live_and_reattached() {
	let lines: Vec<String> = (1..=15).map(|i| format!("line {i}")).collect();
	let output = lines.join("\n");
	let (first, rest) = (&lines[0], format!("\n{}", lines[1..].join("\n")));
	for (preview, label) in
		[(json!({"lines": 10}), "5 more lines"), (json!({"tail": 10}), "5 earlier lines")]
	{
		// Live: the output streams into a running tool that then collapses,
		// and a later frame refits it while it is already clamped.
		let mut live = Pane::new();
		live.chat = Chat::Spine;
		live.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "t", "k": "tool", "p": {"name": "bash", "title": "Bash", "status": "running"}, "c": [
				{"id": "t.output", "k": "ansi", "p": {"text": first}},
			]},
		]}]]));
		live.sync();
		live.frame(json!([
			["text", "t.output", "append", rest],
			["set", "t", {"status": "done", "collapsible": true, "collapsed": true, "preview": preview}],
		]));
		live.sync();
		live.frame(json!([["set", "t", {"took": 75}]]));
		live.sync();
		// Reattached: the whole document arrives in one `add`.
		let mut attached = Pane::new();
		attached.chat = Chat::Spine;
		attached.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "t", "k": "tool", "p": {"name": "bash", "title": "Bash", "status": "done", "took": 75,
				"collapsible": true, "collapsed": true, "preview": preview}, "c": [
				{"id": "t.output", "k": "ansi", "p": {"text": output}},
			]},
		]}]]));
		attached.sync();
		for (name, pane) in [("live", &live), ("reattached", &attached)] {
			let tool = pane.el("t").expect("tool drawn");
			let more = pane.child_text(tool, "sf-tool-more");
			assert!(more.starts_with(label), "{name} {preview}: {more:?}");
		}
	}
}

#[test]
fn a_tail_clamped_tool_paints_the_output_lines_it_shows() {
	// A burst of output clamps a running tool to its tail in the same pass
	// that grows the output: the output, fitted first, must paint the lines
	// the clamp leaves in view, not the ones it showed before the clamp.
	for chat in [Chat::Reader, Chat::Spine, Chat::Console] {
		let mut pane = Pane::new();
		pane.chat = chat;
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "t", "k": "tool", "p": {"name": "bash", "title": "Bash", "status": "running",
				"collapsible": true, "collapsed": true, "preview": {"tail": 6}}, "c": [
				{"id": "t.output", "k": "ansi", "p": {"text": "start", "follow": true}},
			]},
		]}]]));
		let follow = |pane: &mut Pane| {
			let height = pane.view.height(&mut pane.app.ui);
			((height - 450.0).max(0.0), height.max(450.0))
		};
		let end = follow(&mut pane);
		pane.sync_range(end.0, end.1);
		let lines: Vec<String> = (1..=120).map(|i| format!("line {i}")).collect();
		let burst = format!("\n{}", lines.join("\n"));
		pane.frame(json!([
			["text", "t.output", "append", burst],
			["set", "t", {"took": 7100}],
		]));
		pane.sync_range(end.0, end.1);
		let end = follow(&mut pane);
		pane.sync_range(end.0, end.1);
		let tool = pane.el("t").expect("tool drawn");
		let ui = &mut pane.app.ui;
		let body = ui
			.children(tool)
			.iter()
			.copied()
			.find(|&c| ui.has_class(c, "sf-tool-body"))
			.expect("body");
		let root = ui.query_all(".tv-mini").expect("selector")[0];
		let rows = ui.query_all(".tv-mini-rows").expect("selector")[0];
		ui.update(ui.now);
		let (b, r, p) = (ui.rect(body).raw(), ui.rect(root).raw(), ui.rect(rows).raw());
		assert!(ui.has_class(tool, "clamped"), "{chat:?}: tool clamped");
		// The output's px the body shows, from the output's top.
		let (lo, hi) = (b.y.max(r.y) - r.y, (b.y + b.h).min(r.y + r.h) - r.y);
		assert!(hi - lo > 50.0, "{chat:?}: body shows {lo:.0}..{hi:.0} px of the output");
		assert!(
			p.y - r.y <= lo && p.y + p.h - r.y >= hi,
			"{chat:?}: body shows {lo:.0}..{hi:.0} px of the output, painted {:.0}..{:.0}",
			p.y - r.y,
			p.y + p.h - r.y,
		);
	}
}

#[test]
fn a_resized_clamped_tool_counts_the_hidden_lines_of_a_fresh_mount() {
	// Several tools, so the fitters' map order cannot happen to put every
	// output before its tool: each tool must measure the rewrapped output.
	let long = "word ".repeat(40);
	let output = [long.trim_end(); 6].join("\n");
	let doc = || {
		let tools: Vec<Value> = (0..8)
			.map(|i| {
				json!({"id": format!("t{i}"), "k": "tool", "p": {"name": "bash", "title": "Bash",
					"status": "done", "collapsible": true, "collapsed": true, "preview": {"lines": 3}}, "c": [
					{"id": format!("t{i}.output"), "k": "ansi", "p": {"text": output}},
				]})
			})
			.collect();
		json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": tools}]])
	};
	let more = |pane: &Pane| -> Vec<String> {
		(0..8)
			.map(|i| pane.child_text(pane.el(&format!("t{i}")).expect("tool drawn"), "sf-tool-more"))
			.collect()
	};
	let mut resized = Pane::new();
	resized.chat = Chat::Spine;
	resized.frame(doc());
	resized.sync();
	let wide = more(&resized);
	resized.app.ui.set_viewport(400.0, 600.0, 1.0);
	resized.sync();
	let mut fresh = Pane::new();
	fresh.chat = Chat::Spine;
	fresh.app.ui.set_viewport(400.0, 600.0, 1.0);
	fresh.frame(doc());
	fresh.sync();
	let narrow = more(&fresh);
	assert_ne!(wide, narrow, "the narrower pane wraps the output into more lines");
	assert_eq!(more(&resized), narrow, "a resize counts what a fresh mount counts");
}

#[test]
fn a_clamped_code_tool_stays_clamped_across_resizes() {
	// A code body clips its own overflow, so as a flex item it may shrink to
	// the clamp; a refit must still measure its full height.
	let text: Vec<String> = (1..=20).map(|i| format!("let x{i} = {i};")).collect();
	let mut pane = Pane::new();
	pane.chat = Chat::Console;
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "t", "k": "tool", "p": {"name": "edit", "title": "Edit", "status": "done",
			"collapsible": true, "collapsed": true, "preview": {"lines": 5}}, "c": [
			{"id": "t.code", "k": "code", "p": {"text": text.join("\n"), "lang": "rust"}},
		]},
	]}]]));
	pane.sync();
	for width in [800.0, 760.0, 720.0, 680.0] {
		pane.app.ui.set_viewport(width, 600.0, 1.0);
		pane.sync();
		let tool = pane.el("t").expect("tool drawn");
		assert!(pane.app.ui.has_class(tool, "clamped"), "unclamped at {width}px");
		let more = pane.child_text(tool, "sf-tool-more");
		assert!(more.contains("more lines"), "at {width}px: {more:?}");
	}
}

/// `n` numbered lines of Rust.
fn rust_lines(n: usize) -> String {
	(1..=n)
		.map(|i| format!("let x{i} = {i};"))
		.collect::<Vec<_>>()
		.join("\n")
}

impl Pane {
	/// Whether `el` is laid out (not `display:none`).
	fn shown(&self, el: NodeId) -> bool {
		self.app.ui.node(el).layout().has_box
	}

	/// Node `id`'s `.sf-code-more` text, `None` while hidden.
	fn code_more(&self, id: &str) -> Option<String> {
		let more = self.child(self.el(id).expect("code drawn"), "sf-code-more");
		self.shown(more).then(|| self.app.ui.text_content(more))
	}

	/// Whether code node `id` is clamped to its preview.
	fn code_clamped(&self, id: &str) -> bool {
		self
			.app
			.ui
			.has_class(self.el(id).expect("code drawn"), "clamped")
	}

	/// Node `id`'s `.sf-ansi-more` text, `None` while hidden.
	fn ansi_more(&self, id: &str) -> Option<String> {
		let more = self.child(self.el(id).expect("ansi drawn"), "sf-ansi-more");
		self.shown(more).then(|| self.app.ui.text_content(more))
	}
}

#[test]
fn a_code_preview_clamps_only_a_block_taller_than_it() {
	let mut pane = Pane::new();
	let code = |id: &str, n: usize| json!({"id": id, "k": "code", "p": {"text": rust_lines(n), "lang": "rust", "preview": {"lines": 6}}});
	pane.main(&[code("six", 6), code("seven", 7), code("forty", 40)]);
	pane.sync();
	assert!(!pane.code_clamped("six") && pane.code_more("six").is_none(), "six lines fit");
	assert!(pane.code_clamped("seven"));
	assert_eq!(pane.code_more("seven").as_deref(), Some("1 more line"));
	assert_eq!(pane.code_more("forty").as_deref(), Some("34 more lines"));
	let body = |pane: &Pane, id: &str| pane.child(pane.el(id).expect("code"), "sf-code-body");
	let (six, forty) = (body(&pane, "six"), body(&pane, "forty"));
	let (six_h, forty_h) = (pane.app.ui.rect(six).raw().h, pane.app.ui.rect(forty).raw().h);
	assert!((forty_h - six_h).abs() < 1.0, "clamped to six lines: {forty_h} vs {six_h}");
	let more = pane.child(pane.el("forty").expect("code"), "sf-code-more");
	assert_eq!(
		pane
			.app
			.ui
			.attr(more, "aria-expanded")
			.and_then(|v| v.text())
			.as_deref(),
		Some("false")
	);
}

#[test]
fn a_clamped_code_preview_mounts_only_its_rows_and_still_scrolls_sideways() {
	let mut pane = Pane::new();
	let wide = format!("let wide = \"{}\";\n", "x".repeat(400));
	pane.clip(600.0);
	pane.main(&[json!({"id": "c", "k": "code",
		"p": {"text": format!("{wide}{}", rust_lines(2000)), "preview": {"lines": 6}}})]);
	pane.sync();
	pane.sync();
	let rows = |pane: &Pane| all(pane, "[data-id='c'] .sf-ln").len();
	let clamped = rows(&pane);
	assert!(pane.code_clamped("c"));
	// Six rows, plus the engine's overscan (320px) below them.
	assert!((6..30).contains(&clamped), "the clamp's rows (and overscan) mount: {clamped}");
	let body = pane.child(pane.el("c").expect("code"), "sf-code-body");
	let ui = &pane.app.ui;
	assert!(ui.scroll_size(body).w > ui.client_size(body).w + 100.0, "a long line scrolls sideways");
	pane.click(pane.child(pane.el("c").expect("code"), "sf-code-more"));
	pane.sync();
	pane.sync();
	assert!(!pane.code_clamped("c"));
	assert!(
		rows(&pane) > clamped,
		"the viewport's rows mount once the clamp lifts: {}",
		rows(&pane)
	);
}

#[test]
fn a_megabyte_line_draws_its_first_bytes_and_counts_the_rest() {
	use tern_surface::kinds::code::LINE_BYTES;
	// A search lens's view of a minified JSON match: one long line, a match
	// every 77 bytes, each a DOM run when drawn.
	let line = format!("{{\"name\":\"needle\",\"desc\":\"{}\"}},", "x".repeat(49)).repeat(16_000);
	let ranges: Vec<[usize; 2]> = line
		.match_indices("needle")
		.map(|(at, m)| [at, at + m.len()])
		.collect();
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "c", "k": "code",
		"p": {"text": line, "numbers": true, "marks": [{"line": 1, "ranges": ranges}]}})]);
	pane.sync();
	let text = all(&pane, "[data-id='c'] .sf-lt");
	assert_eq!(text.len(), 1);
	let drawn = pane.app.ui.text_content(text[0]);
	let left = line.len() - LINE_BYTES;
	assert_eq!(drawn, format!("{}… {left} more characters", &line[..LINE_BYTES]));
	assert_eq!(
		all(&pane, "[data-id='c'] .sf-em").len(),
		line[..LINE_BYTES].matches("needle").count(),
		"only the drawn part's matches are marked"
	);
}

#[test]
fn a_code_preview_button_expands_and_folds_the_block_locally() {
	let mut pane = Pane::new();
	pane.main(&[
		json!({"id": "c", "k": "code", "p": {"text": rust_lines(20), "preview": {"lines": 6}}}),
	]);
	pane.sync();
	let more = pane.child(pane.el("c").expect("code"), "sf-code-more");
	pane.click(more);
	pane.sync();
	assert!(!pane.code_clamped("c"), "the button expands the block");
	assert_eq!(pane.code_more("c").as_deref(), Some("Show less"));
	assert!(pane.events().is_empty(), "a local expansion tells the program nothing");
	pane.click(more);
	pane.sync();
	assert!(pane.code_clamped("c"));
	assert_eq!(pane.code_more("c").as_deref(), Some("14 more lines"));
	// Expanded, then a new preview: clamped again.
	pane.click(more);
	pane.sync();
	pane.frame(json!([["set", "c", {"preview": {"lines": 4}}]]));
	pane.sync();
	assert!(pane.code_clamped("c"));
	assert_eq!(pane.code_more("c").as_deref(), Some("16 more lines"));
}

/// A collapsed run tool whose children clamp themselves: code and output.
fn run_tool(collapsed: bool) -> Value {
	let out: Vec<String> = (1..=12).map(|i| format!("out {i}")).collect();
	json!({"id": "t", "k": "tool", "p": {"name": "bash", "title": "Bash", "status": "done",
		"collapsible": true, "collapsed": collapsed, "preview": "children", "key": "call-1"}, "c": [
		{"id": "t.in", "k": "code", "p": {"text": rust_lines(20), "preview": {"lines": 6}}},
		{"id": "t.out", "k": "ansi", "p": {"text": out.join("\n"), "follow": true, "preview": {"lines": 4}}},
	]})
}

#[test]
fn a_finished_run_mounts_at_its_tail_without_scrolling_through_the_log() {
	let mut pane = Pane::new();
	let mut tool = run_tool(true);
	let mut children = tool["c"].take();
	children[1]["p"]["text"] = json!("output\n".repeat(120));
	tool["c"] = json!([{"id": "run", "k": "col", "p": {"role": "omp.run"}, "c": children}]);
	pane.main(&[tool]);
	let ui = &pane.app.ui;
	let clip = with_class(&pane, "sf-term-clip")[0];
	let root = with_class(&pane, "tv-mini")[0];
	let rows = with_class(&pane, "tv-mini-rows")[0];
	let bottom = |el| ui.offset_in(el, clip)[1] + ui.box_size(el).h;
	assert_eq!(bottom(root), ui.box_size(clip).h, "last line is in the clip");
	assert_eq!(bottom(rows), bottom(root), "last line is painted");
}

#[test]
fn output_follows_a_host_scroll_between_painting_rows_and_recording_the_fit() {
	let mut pane = Pane::new();
	pane.clip(240.0);
	pane.main(&[json!({"id": "out", "k": "ansi", "p": {"text": "starting"}})]);
	let host = pane.host;
	let rows = with_class(&pane, "tv-mini-rows")[0];
	pane
		.app
		.ui
		.observe_size(rows, move |ui: &mut Document, _, _| {
			if ui.box_size(rows).h > 100.0 {
				ui.scroll_to(host, 0.0, ui.max_scroll(host)[1], ScrollBehavior::Instant);
			}
		});
	pane.frame(json!([["text", "out", "append", "\nline".repeat(200)]]));
	pane.sync();
	let ui = &pane.app.ui;
	let root = with_class(&pane, "tv-mini")[0];
	assert!(pane.scroll_top() > 2000.0, "host followed the output");
	assert_eq!(ui.offset_in(rows, root)[1] + ui.box_size(rows).h, ui.box_size(root).h);
}

#[test]
fn a_children_preview_keeps_a_collapsed_tools_body_whole() {
	let mut pane = Pane::new();
	pane.main(&[run_tool(true)]);
	pane.sync();
	let tool = pane.el("t").expect("tool drawn");
	let ui = &pane.app.ui;
	assert!(ui.has_class(tool, "collapsed") && ui.has_class(tool, "clamp-children"));
	assert!(!ui.has_class(tool, "clamped") && !ui.has_class(tool, "nopreview"));
	assert!(pane.shown(pane.child(tool, "sf-tool-body")), "the body shows");
	assert!(!pane.shown(pane.child(tool, "sf-tool-more")), "no Show all");
	assert!(pane.code_clamped("t.in"), "the children clamp instead");
	// Their buttons open the tool, which shows more than their lines.
	assert_eq!(pane.code_more("t.in").as_deref(), Some("Expand"));
	assert_eq!(pane.ansi_more("t.out").as_deref(), Some("Expand"));
	pane.frame(json!([["set", "t", {"preview": {"lines": 3}}]]));
	pane.sync();
	assert!(!pane.app.ui.has_class(tool, "clamp-children"));
}

#[test]
fn a_wait_with_jobs_only_labels_the_row_with_model_intent() {
	let mut wait = json!({"id": "wait", "k": "tool", "p": {
		"name": "wait", "role": "omp.tool.wait", "title": "waiting on 1 job", "status": "done",
		"collapsible": true, "collapsed": true, "preview": "children"
	}, "c": [{"id": "job", "k": "text", "p": {"text": "Whole stencil-surface suite"}}]});
	let mut interrupted = json!({"id": "interrupted", "k": "tool", "p": {
		"name": "wait", "role": "omp.tool.wait", "title": "Wait interrupted by message", "status": "done"
	}});
	let mut pane = Pane::new();
	pane.main(&[wait.clone(), interrupted.clone()]);
	pane.sync();
	let title = |pane: &Pane, id| {
		let head = pane.child(pane.el(id).expect("wait shown"), "sf-tool-head");
		pane.child_text(pane.child(head, "sf-tool-line"), "sf-tool-title")
	};
	assert_eq!(title(&pane, "wait"), "");
	assert!(pane.shown(pane.el("job").expect("job shown without a caption")));
	assert_eq!(title(&pane, "interrupted"), "Wait interrupted by message");

	pane.frame(json!([["set", "wait", {"intent": "Wait for the suite"}]]));
	pane.sync();
	assert_eq!(title(&pane, "wait"), "Wait for the suite");

	let mut pane = Pane::new();
	pane.work = true;
	wait["p"]["title"] = json!("waiting on 2 jobs");
	interrupted["p"]["intent"] = json!("Check for messages");
	pane.main(&[wait, interrupted, answer("reply")]);
	assert_eq!(work_lines(&pane), ["", "Check for messages"]);
	pane.frame(json!([["set", "wait", {"intent": "Wait for the suites"}]]));
	pane.sync();
	assert_eq!(work_lines(&pane), ["Wait for the suites", "Check for messages"]);
}

#[test]
fn a_single_job_wait_discloses_output_directly() {
	let mut wait = json!({"id": "wait", "k": "tool", "p": {
		"name": "wait", "role": "omp.tool.wait", "title": "Whole stencil-surface suite",
		"status": "done", "intent": "Check the results",
		"preview": "none", "collapsible": true, "collapsed": true
	}, "c": [{"id": "run", "k": "col", "p": {"role": "omp.run"}, "c": [
		{"id": "out", "k": "ansi", "p": {"role": "omp.wait.output", "text": "Test result: ok.", "follow": true}}
	]}]});
	let mut pane = Pane::new();
	pane.main(std::slice::from_ref(&wait));
	pane.sync();
	let head = pane.child(pane.el("wait").expect("wait shown"), "sf-tool-head");
	assert_eq!(
		pane.child_text(pane.child(head, "sf-tool-line"), "sf-tool-title"),
		"Whole stencil-surface suite"
	);
	assert!(pane.el("out").is_none(), "collapsed output is not mounted");

	pane.click(head);
	pane.sync();
	assert!(pane.shown(pane.el("out").expect("one click opens the output")));
	pane.click(head);
	pane.sync();
	assert!(!pane.el("out").is_some_and(|out| pane.shown(out)));

	let mut pane = Pane::new();
	pane.work = true;
	wait["p"]["title"] =
		json!([{"t": "Whole stencil-surface suite"}, {"t": " · 2 waits", "s": "muted"}]);
	pane.main(&[wait, answer("reply")]);
	pane.sync();
	let line = work_line(&pane, "Whole stencil-surface suite · 2 waits");
	pane.click(line);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert!(pane.shown(pane.el("out").expect("Fold work also opens the output")));
}

#[test]
fn a_wait_on_the_job_its_call_just_launched_shows_only_under_that_calls_line() {
	let wait = |id: &str, job: &str| {
		json!({"id": id, "k": "tool", "p": {
			"name": "wait", "role": "omp.tool.wait", "title": job, "status": "running",
			"preview": "none", "collapsible": true, "collapsed": true
		}, "c": [{"id": format!("{id}.run"), "k": "col", "p": {"role": "omp.run"}, "c": [
			{"id": format!("{id}.out"), "k": "ansi",
				"p": {"role": "omp.wait.output", "text": "Compiling", "follow": true}}
		]}]})
	};
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[bash("t0", "rebuild the docs", "done"), wait("w0", "rebuild the docs")]);
	pane.sync();
	assert!(
		pane
			.app
			.ui
			.has_class(pane.el("t0").expect("drawn"), "sf-work-now"),
		"the launch shows whole while the agent waits on it"
	);
	assert!(folds(&pane, "w0") && work_lines(&pane).is_empty(), "the wait shows nothing");

	pane.frame(json!([
		["set", "w0", {"status": "done"}],
		["add", "t1", "main", null, bash("t1", "Run the suite", "done")],
		["add", "w1", "main", null, wait("w1", "Build the site")],
		["add", "a", "main", null, answer("a")],
	]));
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(
		work_lines(&pane),
		["Rebuild the docs", "Run the suite", "Build the site"],
		"a wait on another job keeps its line"
	);
	pane.click(work_line(&pane, "Rebuild the docs"));
	pane.sync();
	pane.pass(FOLDED_MS);
	assert!(
		pane.shown(
			pane
				.el("w0.out")
				.expect("opening the call shows the job's output")
		)
	);
}

#[test]
fn previews_give_way_inside_an_open_tool_and_clamp_again_when_it_folds() {
	let mut pane = Pane::new();
	pane.main(&[run_tool(true)]);
	pane.sync();
	let tool = pane.el("t").expect("tool drawn");
	let folded = |pane: &Pane| {
		pane.app.ui.has_class(tool, "collapsed")
			&& pane.code_clamped("t.in")
			&& pane.ansi_more("t.out").is_some()
	};
	let open = |pane: &Pane| {
		!pane.app.ui.has_class(tool, "collapsed")
			&& !pane.code_clamped("t.in")
			&& pane.code_more("t.in").is_none()
			&& pane.ansi_more("t.out").is_none()
	};
	assert!(folded(&pane));
	// The local toggle: the head.
	let head = pane.child(tool, "sf-tool-head");
	pane.click(head);
	pane.sync();
	assert!(open(&pane), "open, the previews give way");
	pane.click(head);
	pane.sync();
	assert!(folded(&pane), "folded, they clamp again");
	pane.events();
	// The program's `collapsed`.
	pane.frame(json!([["set", "t", {"collapsed": false}]]));
	pane.sync();
	assert!(open(&pane), "the program opened it");
	pane.frame(json!([["set", "t", {"collapsed": true}]]));
	pane.sync();
	assert!(folded(&pane), "the program folded it");
}

#[test]
fn output_a_growing_command_pushed_out_of_sight_paints_once_scrolled_back() {
	// Opening the tool unclamps its command, which pushes the output below
	// the pane until the host, following its tail as a terminal grid does
	// once told the size, scrolls it back to where it was.
	let mut presentation = shell_presentation(8);
	let rows: Vec<Value> = (0..30)
		.map(|i| {
			json!({"id": format!("r{i}"), "depth": 0, "role": "stmt", "state": "ok",
				"segments": [{"text": format!("echo {i}"), "style": "cmd"}], "effects": []})
		})
		.collect();
	presentation["rows"] = json!(rows);
	presentation["original"] = json!([]);
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "t", "k": "tool", "p": {"name": "bash", "title": "Bash",
		"status": "running", "collapsible": true, "collapsed": true, "preview": "children",
		"key": "call-1"}, "c": [
		{"id": "t.run", "k": "col", "p": {"role": "omp.run", "gap": "none"}, "c": [
			{"id": "t.in", "k": "shell", "p": {"role": "omp.tool.bash.command",
				"presentation": presentation, "preview": {"lines": 6}}},
			{"id": "t.out", "k": "ansi", "p": {"role": "omp.tool.bash.output",
				"text": "one\ntwo\nthree\nfour", "follow": true, "preview": {"lines": 10}}},
		]},
	]})]);
	pane.clip(300.0);
	pane.sync();
	pane.scroll_end();
	pane.sync();
	let painted = |pane: &mut Pane| {
		let ui = &mut pane.app.ui;
		ui.update(ui.now);
		let root = ui.query_all(".tv-mini").expect("selector")[0];
		let rows = ui.query_all(".tv-mini-rows").expect("selector")[0];
		let (host, r, p) = (ui.rect(pane.host).raw(), ui.rect(root).raw(), ui.rect(rows).raw());
		let (lo, hi) = (host.y.max(r.y), (host.y + host.h).min(r.y + r.h));
		assert!(hi - lo > 50.0, "the output is in sight: {lo:.0}..{hi:.0}");
		(p.y <= lo && p.y + p.h >= hi, (lo, hi), (p.y, p.y + p.h))
	};
	assert!(painted(&mut pane).0, "folded, the output paints");
	let (host, region) = (pane.host, pane.region());
	pane
		.app
		.ui
		.observe_size(region, move |ui: &mut Document, _, _| {
			let end = ui.max_scroll(host)[1];
			ui.scroll_to(host, 0.0, end, ScrollBehavior::Instant);
		});
	let tool = pane.el("t").expect("tool drawn");
	pane.click(pane.child(tool, "sf-tool-head"));
	pane.sync();
	let (covered, shown, rows) = painted(&mut pane);
	assert!(covered, "open, the output paints its lines in sight {shown:?}: {rows:?}");
}

#[test]
fn a_preview_button_inside_a_folded_tool_opens_the_tool() {
	for (child, class) in [("t.in", "sf-code-more"), ("t.out", "sf-ansi-more")] {
		let mut pane = Pane::new();
		pane.main(&[run_tool(true)]);
		pane.sync();
		let more = pane.child(pane.el(child).expect("child drawn"), class);
		pane.click(more);
		let tool = pane.el("t").expect("tool drawn");
		assert!(!pane.app.ui.has_class(tool, "collapsed"), "{child}: the tool opens");
		assert_eq!(pane.events(), [
			json!({"ev": "toggle", "id": "t", "key": "call-1", "collapsed": false, "sf": "s1"})
		]);
		pane.sync();
		assert!(!pane.code_clamped("t.in") && pane.ansi_more("t.out").is_none(), "{child}");
	}
}

#[test]
fn a_tail_preview_names_earlier_lines_above_the_output() {
	let mut pane = Pane::new();
	let ansi = |id: &str, n: usize, follow: bool| {
		let out: Vec<String> = (1..=n).map(|i| format!("out {i}")).collect();
		json!({"id": id, "k": "ansi", "p": {"text": out.join("\n"), "follow": follow, "preview": {"lines": 3}}})
	};
	pane.main(&[ansi("tail", 10, true), ansi("one", 4, true), ansi("head", 10, false)]);
	pane.sync();
	assert_eq!(pane.ansi_more("tail").as_deref(), Some("7 earlier lines"));
	assert_eq!(pane.ansi_more("one").as_deref(), Some("1 earlier line"));
	assert_eq!(pane.ansi_more("head").as_deref(), Some("7 more lines"));
	let order = |pane: &Pane, id: &str| -> Vec<&'static str> {
		let ui = &pane.app.ui;
		ui.children(pane.el(id).expect("ansi drawn"))
			.iter()
			.map(|&k| {
				if ui.has_class(k, "sf-ansi-more") {
					"more"
				} else {
					"clip"
				}
			})
			.collect()
	};
	assert_eq!(order(&pane, "tail"), ["more", "clip"], "a tail preview's button precedes the lines");
	assert_eq!(order(&pane, "head"), ["clip", "more"]);
}

#[test]
fn a_command_prop_feeds_copy_command() {
	let mut pane = Pane::new();
	pane.main(&[
		json!({"id": "t", "k": "tool", "p": {"name": "bash", "title": "Bash", "target": "List files",
			"command": "ls -la"}}),
		json!({"id": "u", "k": "tool", "p": {"name": "bash", "title": "Bash", "target": "List files"}}),
	]);
	let copy = |pane: &Pane, id: &str| {
		let head = pane.child(pane.el(id).expect("tool drawn"), "sf-tool-head");
		pane.child(head, "sf-tool-copy")
	};
	assert!(pane.app.ui.has_class(copy(&pane, "u"), "sf-hidden"), "nothing to copy");
	let button = copy(&pane, "t");
	assert!(!pane.app.ui.has_class(button, "sf-hidden"));
	pane.click(button);
	assert_eq!(pane.view.take(), [Output::Copy { text: "ls -la".into(), node: Some("t".into()) }]);
}

/// omp's read takes a question after the path (`?q=`), and names the file
/// itself (`href`) only once it has read it.
#[test]
fn a_running_reads_path_opens_the_file_without_its_question() {
	let opens = |props: Value| {
		let mut pane = Pane::new();
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "t", "k": "tool", "p": props},
		]}]]));
		pane.sync();
		let head = pane.child(pane.el("t").expect("tool drawn"), "sf-tool-head");
		let target = pane.child(pane.child(head, "sf-tool-line"), "sf-tool-target");
		let shown = pane.app.ui.text_content(target);
		pane.view.take();
		pane.click(target);
		let opened = pane.view.take().into_iter().find_map(|out| match out {
			Output::Open { target, .. } => Some(target),
			_ => None,
		});
		(shown, opened.expect("the path opens"))
	};
	let running = |name: &str, target: &str| {
		opens(json!({"name": name, "target": target, "targetKind": "path", "status": "running"}))
	};
	for (target, file) in [
		("work/shot.png", "work/shot.png"),
		("work/shot.png?q=Describe a/b, at 10:30", "work/shot.png"),
		("data.json?q=.a[0]#L3", "data.json"),
		("src/a.rs:3-9?q=why", "src/a.rs#L3-L9"),
		("src/a.rs:5-16,90", "src/a.rs#L5-L16"),
		("src/a.rs:19,59", "src/a.rs#L19"),
	] {
		assert_eq!(running("read", target), (target.to_owned(), file.to_owned()));
	}
	assert_eq!(running("write", "a?q=b.txt").1, "a?q=b.txt");
	let read = json!({"name": "read", "target": "shot.png?q=at 10:30", "targetKind": "path",
		"status": "done", "href": "file:///w/shot.png"});
	assert_eq!(opens(read).1, "file:///w/shot.png");
}

#[test]
fn selecting_an_open_tools_command_keeps_it_open_and_a_click_still_folds() {
	// An agent's heredoc command: open, the head shows it whole to read and
	// copy.
	let cmd = format!("cd crates/x && cat <<EOF\n{}EOF", "a long heredoc line\n".repeat(30));
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "t", "k": "tool", "p": {"name": "bash", "title": "Bash", "target": cmd,
			"targetKind": "command", "status": "done", "collapsible": true, "collapsed": true,
			"preview": {"tail": 3}, "key": "call-1", "tools": [{"id": "copy", "label": "Copy"}]}, "c": [
			{"id": "t.out", "k": "text", "p": {"text": "ok"}},
		]},
	]}]]));
	pane.sync();
	let tool = pane.el("t").expect("tool drawn");
	let head = pane.child(tool, "sf-tool-head");
	pane.click(head);
	pane.sync();
	assert!(!pane.app.ui.has_class(tool, "collapsed"), "a click opens the tool");
	pane.view.take();
	let target = pane.child(pane.child(head, "sf-tool-line"), "sf-tool-target");
	let r = pane.app.ui.rect(target).raw();
	assert!(r.h > 17.0 * 20.0, "the open head shows the whole command: {r:?}");
	let pointer = Pointer::default();
	let mods = Modifiers::default();
	let press = |pane: &mut Pane, at: Vec2| {
		pane.app.ui.handle_input(InputEvent::PointerDown {
			x: at.x,
			y: at.y,
			button: PointerButton::Primary,
			clicks: 1,
			pointer,
			mods,
		});
	};
	let release = |pane: &mut Pane, at: Vec2| {
		pane.app.ui.handle_input(InputEvent::PointerUp {
			x: at.x,
			y: at.y,
			button: PointerButton::Primary,
			pointer,
			mods,
		});
	};
	// Drag down the command, selecting lines of it.
	let (from, to) = (r.origin() + Vec2::new(2.0, 30.0), r.origin() + Vec2::new(60.0, 120.0));
	press(&mut pane, from);
	pane
		.app
		.ui
		.handle_input(InputEvent::PointerMove { x: to.x, y: to.y, pointer, mods });
	release(&mut pane, to);
	let selected = stencil_ui::input::selection_text(&pane.app.ui);
	assert!(selected.contains("a long heredoc line\n"), "{selected:?}");
	assert!(!pane.app.ui.has_class(tool, "collapsed"), "selecting leaves the tool open");
	assert!(pane.view.take().is_empty(), "no toggle for the program");
	pane.sync();
	assert!(!pane.app.ui.has_class(tool, "collapsed"));
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), selected, "the selection holds");
	// A plain click on the command still folds it.
	press(&mut pane, from);
	release(&mut pane, from);
	assert!(stencil_ui::input::selection_text(&pane.app.ui).is_empty());
	assert!(pane.app.ui.has_class(tool, "collapsed"), "a plain click folds");
	assert_eq!(pane.view.take(), [Output::Event(
		json!({"ev": "toggle", "id": "t", "key": "call-1", "collapsed": true, "sf": "s1"})
	)]);
	pane.sync();
	// One copy control: the head's own Copy action, the Copy command icon
	// stepping aside for it (a head without actions keeps the icon:
	// `a_command_prop_feeds_copy_command`).
	let copy = pane.child(head, "sf-tool-copy");
	let acts = pane.child(head, "sf-tool-acts");
	assert!(!pane.app.ui.has_class(acts, "sf-hidden"));
	assert_eq!(pane.app.ui.text_content(acts), "Copy");
	let r = pane.app.ui.rect(copy).raw();
	assert!(r.w == 0.0 && r.h == 0.0, "the Copy command icon steps aside: {r:?}");
	assert!(pane.app.ui.has_class(tool, "collapsed"));
}

#[test]
fn typing_in_the_dock_leaves_the_transcript_alone() {
	// One keystroke in the composer: the work must not grow with `main`.
	let keystroke = |blocks: usize| {
		let mut pane = Pane::new();
		let main: Vec<Value> = (0..blocks)
			.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}")}}))
			.collect();
		pane.frame(json!([
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": main}],
			["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
				{"id": "ed", "k": "editor", "p": {"text": "hel", "cursor": 3, "maxLines": 8}},
			]}],
		]));
		pane.sync();
		pane.sync();
		let _ = pane.app.ui.take_flush_times();
		pane.frame(json!([["set", "ed", {"text": "hell", "cursor": 4}]]));
		assert!(pane.sync());
		let t = pane.app.ui.take_flush_times();
		(t.restyled, t.laid_out, t.emitted)
	};
	assert_eq!(keystroke(3), keystroke(60), "(restyled, laid out, emitted) grew with main");
}

#[test]
fn composer_focus_reverses_height_motion_and_releases_the_draft_cap() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
					{"id": "ed", "k": "editor", "p": {"text": "first\nsecond", "maxLines": 8}},
				]},
				{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
					{"id": "model", "k": "text", "p": {"text": "Opus"}},
				]},
			]},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	pane.now = 1000.0;
	pane.app.ui.update(pane.now);
	pane.sync();
	let line = pane.el("line").expect("composer line");
	let full = pane.app.ui.box_size(line).h;
	assert!(full >= 34.0, "both draft lines fit while focused");

	pane.focused = false;
	pane.sync();
	pane.now = 1120.0;
	pane.app.ui.update(pane.now);
	pane.sync();
	let closing = pane.app.ui.box_size(line).h;
	assert!(closing > 0.0 && closing < full, "focus loss glides closed");

	pane.focused = true;
	pane.sync();
	let reversed = pane.app.ui.box_size(line).h;
	assert!((reversed - closing).abs() < 0.5, "reversal starts at the drawn height");
	pane.now = 1600.0;
	pane.app.ui.update(pane.now);
	pane.sync();
	assert!(
		(pane.app.ui.box_size(line).h - full).abs() < 0.5,
		"refocusing restores the entire draft"
	);
	pane.frame(json!([["set", "ed", {"text": "first\nsecond\nthird\nfourth"}]]));
	pane.sync();
	assert!(
		pane.app.ui.box_size(line).h > full + 20.0,
		"the landed animation does not cap later typing"
	);
}

#[test]
fn an_ask_note_grows_with_its_lines_then_scrolls() {
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(420.0, 600.0, 1.0);
	pane.main(&[json!({"id": "ask", "k": "col", "p": {"role": "omp.ask.card"}, "c": [
		{"id": "options", "k": "list", "p": {"role": "omp.ask.options"}, "c": [
			{"id": "opt", "k": "item", "p": {"role": "omp.ask.check", "label": "Copy in the background"}},
			{"id": "field", "k": "col", "p": {"role": "omp.field"}, "c": [
				{"id": "note", "k": "editor", "p": {"role": "omp.ask.note.editor", "maxLines": 4}},
			]},
		]},
	]})]);
	for chat in [Chat::Console, Chat::Spine, Chat::Reader] {
		pane.chat = chat;
		pane.sync();
		let label = pane.child(pane.el("opt").unwrap(), "sf-item-label");
		let note = pane.el("note").unwrap();
		let label = pane.app.ui.rect(label).raw();
		let field = pane.app.ui.rect(note).raw();
		assert!(
			(field.x - label.x).abs() <= 1.0 && field.y >= label.y + label.h,
			"{chat:?}: the field {field:?} should start under the label {label:?}"
		);
	}
	let mut measure = |text: &str| {
		pane.frame(json!([["set", "note", {"text": text, "cursor": text.len()}]]));
		pane.sync();
		let note = pane.el("note").expect("note field");
		let ui = &mut pane.app.ui;
		let scroll = ui.query_all(".sf-ed-scroll").unwrap()[0];
		let flow = ui.query_all(".sf-ed-text").unwrap()[0];
		let field = ui.rect(note).raw();
		let visible = ui.rect(scroll).raw();
		let top = visible.y - field.y;
		let bottom = field.y + field.h - visible.y - visible.h;
		assert!(top >= 6.0 && (top - bottom).abs() <= 1.0, "insets: {top}, {bottom}");
		(field.h, visible.h, ui.rect(flow).raw().h)
	};
	let (one, ..) = measure("short");
	let (two, ..) = measure("first\nsecond");
	assert!(two > one, "a newline should grow the field: {one} → {two}");
	assert!(measure(&"a wrapped note ".repeat(6)).0 > one, "soft wraps should grow it too");
	let (four, ..) = measure("one\ntwo\nthree\nfour");
	let (five, visible, content) = measure("one\ntwo\nthree\nfour\nfive");
	assert!(four > two && five == four && content > visible, "overflow stays inside the field");
	assert_eq!(measure("short").0, one, "deleting lines releases the extra space");
}

/// A folded question's long note is cut inside the card, beside option pills
/// (a wrapping row) and beside a typed answer, which stays whole.
#[test]
fn a_folded_questions_long_note_is_cut_inside_the_card() {
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(420.0, 600.0, 1.0);
	let long = "keep the old rows until the migration is done ".repeat(8);
	let note = |id: &str| {
		json!({"id": id, "k": "text", "p": {"role": "omp.ask.fold.note", "truncate": "end", "lines": 1,
			"spans": [{"s": "dim", "t": "✎ "}, {"s": "em", "t": long}]}})
	};
	pane.main(&[json!({"id": "ask", "k": "col", "p": {"role": "omp.ask.card"}, "c": [
		{"id": "picked", "k": "col", "p": {"role": "omp.ask.fold"}, "c": [
			{"id": "pills", "k": "row", "p": {"role": "omp.ask.pills", "align": "center", "wrap": true}, "c": [
				{"id": "pill", "k": "button", "p": {"role": "omp.ask.pill", "text": "Option A", "on": true}},
				note("picked-note"),
			]},
		]},
		{"id": "typed", "k": "col", "p": {"role": "omp.ask.fold"}, "c": [
			{"id": "answered", "k": "row", "p": {"role": "omp.ask.pills", "align": "center"}, "c": [
				{"id": "answer", "k": "text", "p": {"role": "omp.ask.fold.answer", "truncate": "end",
					"lines": 1, "text": "SQLite"}},
				note("typed-note"),
			]},
		]},
	]})]);
	for (fold, row, note) in
		[("picked", "pills", "picked-note"), ("typed", "answered", "typed-note")]
	{
		let [fold, row, note] = [fold, row, note].map(|id| pane.el(id).expect(id));
		let [outer, track, cut] = [fold, row, note].map(|el| pane.app.ui.rect(el).raw());
		let edge = outer.x + outer.w;
		assert!(track.x + track.w <= edge, "the row {track:?} leaves the question {outer:?}");
		assert!(cut.x + cut.w <= edge, "the note {cut:?} leaves the question {outer:?}");
		let text = pane.app.ui.text_content(note);
		assert!(text.ends_with('…'), "the note is not cut: {text}");
	}
	let answer = pane.el("answer").expect("answer");
	assert_eq!(pane.app.ui.text_content(answer), "SQLite", "the note gives way first");
}

#[test]
fn the_composer_grows_to_contain_wrapped_drafts() {
	for in_row in [false, true] {
		let mut pane = Pane::new();
		let dock = pane.app.ui.children(pane.app.ui.body())[1];
		pane
			.app
			.ui
			.set_style(dock, "position:absolute;left:0;right:0;bottom:0");
		let editor = json!({"id": "ed", "k": "editor", "p": {"maxLines": 8}});
		let line = if in_row {
			json!({"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [editor]})
		} else {
			editor
		};
		pane.frame(json!([
			["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
				{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
					line,
					{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
						{"id": "model", "k": "text", "p": {"text": "Opus"}},
					]},
				]},
			]}],
			["focus", "ed"],
		]));
		// Typing, narrowing the pane and deleting back to one line must all
		// keep the complete text above the toolbar, not behind its clip.
		for width in [1280.0, 350.0, 1280.0] {
			pane.app.ui.set_viewport(width, 600.0, 1.0);
			for text in ["draft".to_owned(), "abcdefghij".repeat(15), "first\nsecond".to_owned()] {
				pane.frame(json!([["set", "ed", {"text": text, "cursor": text.len()}]]));
				pane.sync();
				let ed = pane.el("ed").expect("editor drawn");
				let bar = pane.el("bar").expect("toolbar drawn");
				let line = pane
					.el(if in_row { "line" } else { "ed" })
					.expect("text row drawn");
				let ui = &mut pane.app.ui;
				let scroll = ui.children(ed)[0];
				let flow = ui.children(scroll)[0];
				let text_box = ui.rect(flow).raw();
				let field = ui.rect(ed).raw();
				let row = ui.rect(line).raw();
				let toolbar = ui.rect(bar).raw();
				assert!(
					text_box.y + text_box.h <= field.y + field.h + 0.5,
					"draft clipped at {width}px (row={in_row}): {text_box:?} in {field:?}"
				);
				assert!(
					text_box.y + text_box.h <= row.y + row.h + 0.5,
					"draft clipped by row at {width}px (row={in_row}): {text_box:?} in {row:?}"
				);
				assert!(
					text_box.y + text_box.h <= toolbar.y + 0.5,
					"draft overlaps toolbar at {width}px (row={in_row}): {text_box:?}, {toolbar:?}"
				);
			}
		}
	}
}

/// `?` in an empty draft starts a /btw ask: omp's mode chip buds from the
/// composer's rim, above it, and the caret stays where typing starts, at the
/// draft's own edge.
#[test]
fn a_mode_chip_coming_into_an_empty_draft_buds_above_it_and_leaves_the_caret() {
	let mut pane = Pane::new();
	let dock = pane.app.ui.children(pane.app.ui.body())[1];
	pane
		.app
		.ui
		.set_style(dock, "position:absolute;left:0;right:0;bottom:0");
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "k", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "k.line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
					{"id": "k.input", "k": "editor", "p": {"text": "", "cursor": 0, "maxLines": 18}},
				]},
			]},
		]}],
		["focus", "k.input"],
	]));
	pane.sync();
	pane.app.ui.update(pane.now);
	let caret_at = |pane: &Pane| {
		pane
			.app
			.ui
			.rect_now(classed_under(pane, "k.input", "sf-caret"))
			.raw()
	};
	let before = caret_at(&pane);
	pane.frame(json!([
		["set", "k", {"role": "omp.editor.btw-ask"}],
		["add", "k.line/mode", "k.line", "k.input", {"id": "k.line/mode", "k": "row",
			"p": {"role": "omp.composer.mode", "align": "center"},
			"c": [{"id": "k.line/mode/icon", "k": "icon", "p": {"name": "help"}}]}],
	]));
	pane.sync();
	pane.app.ui.update(pane.now);
	let ui = &pane.app.ui;
	let chip = ui.rect_now(pane.el("k.line/mode").unwrap()).raw();
	let composer = ui.rect_now(pane.el("k").unwrap()).raw();
	assert!(
		chip.y + chip.h <= composer.y + 0.5,
		"the chip {chip:?} stands on the composer's top edge {composer:?}"
	);
	let caret = caret_at(&pane);
	assert!((caret.x - before.x).abs() < 0.5, "the caret stayed at {before:?}, not {caret:?}");
}

#[test]
fn the_composer_rim_and_context_label_still_clear_a_mode_chip_after_a_dock_update() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "group", "k": "col", "c": [
				{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
					{"id": "ctx", "k": "meter", "p": {"role": "omp.composer.context",
						"style": "bar", "value": 0.01, "label": "1%"}},
					{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
						{"id": "mode", "k": "row", "p": {"role": "omp.composer.mode"}, "c": [
							{"id": "label", "k": "text", "p": {"text": "Spotlight <64k"}},
						]},
						{"id": "ed", "k": "editor", "p": {"text": "draft", "cursor": 5}},
					]},
				]},
			]},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	elapse(&mut pane, 500.0);
	// Only the group redraws while folded. The chip keeps its width.
	pane.focused = false;
	pane.sync();
	elapse(&mut pane, 500.0);
	pane.frame(json!([["set", "group", {"gap": "sm"}]]));
	pane.sync();
	pane.focused = true;
	pane.sync();
	elapse(&mut pane, 500.0);
	let ui = &pane.app.ui;
	let chip = ui.rect_now(pane.el("mode").unwrap()).raw();
	let label = ui.rect_now(classed_under(&pane, "ctx", "sf-mt-lbl")).raw();
	assert!(label.x >= chip.x + chip.w - 0.5, "{label:?} overlaps {chip:?}");
	let rim = ui
		.children(pane.el("composer").unwrap())
		.iter()
		.map(|&el| ui.node(el))
		.find(|node| node.pseudo == Some(css::PseudoElement::After))
		.expect("composer rim");
	assert!(
		stencil_effects::shape::union(&rim.style().computed).is_some(),
		"an unclipped rim paints over the entire draft"
	);
}

/// A mode chip budding from the composer's rim takes room over the
/// composer: a row above it in the dock glides up into place instead of
/// jumping there, and back down once the chip has gone.
#[test]
fn a_row_over_the_composer_glides_into_and_out_of_a_mode_chips_room() {
	let mut pane = Pane::new();
	let dock = pane.app.ui.children(pane.app.ui.body())[1];
	pane
		.app
		.ui
		.set_style(dock, "position:absolute;left:0;right:0;bottom:0");
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "q", "k": "row", "p": {"role": "omp.queue.item"}, "c": [
				{"id": "q.t", "k": "text", "p": {"text": "Also update the flow-control section"}},
			]},
			{"id": "k", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "k.line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
					{"id": "k.input", "k": "editor", "p": {"text": "", "cursor": 0, "maxLines": 18}},
				]},
			]},
		]}],
		["focus", "k.input"],
	]));
	pane.sync();
	elapse(&mut pane, 600.0);
	let row = pane.el("q").expect("queued row drawn");
	let at = |pane: &Pane| pane.app.ui.rect_now(row).raw().y;
	let low = at(&pane);

	pane.frame(json!([
		["set", "k", {"role": "omp.editor.bash"}],
		["add", "k.line/mode", "k.line", "k.input", {"id": "k.line/mode", "k": "row",
			"p": {"role": "omp.composer.mode", "align": "center"},
			"c": [{"id": "k.line/mode/icon", "k": "icon", "p": {"name": "terminal"}}]}],
	]));
	pane.sync();
	let shown = at(&pane);
	assert!((shown - low).abs() < 1.0, "the row still shows where it was ({low} → {shown})");
	elapse(&mut pane, 600.0);
	let high = at(&pane);
	assert!(low - high > 10.0, "it rose over the chip's room ({low} → {high})");

	pane.frame(json!([["set", "k", {"role": "omp.editor"}], ["del", "k.line/mode"]]));
	pane.sync();
	assert!((at(&pane) - high).abs() < 1.0, "the room holds while the chip sinks");
	elapse(&mut pane, 200.0);
	pane.fit();
	let shown = at(&pane);
	assert!(low - shown > 5.0, "once the chip is gone the row glides down, not drops ({shown})");
	elapse(&mut pane, 600.0);
	assert!((at(&pane) - low).abs() < 1.0, "it settles where it started");
}

#[test]
fn a_long_draft_scrolls_within_its_share_of_the_pane() {
	let mut pane = Pane::new();
	let dock = pane.app.ui.children(pane.app.ui.body())[1];
	let text = (1..=30)
		.map(|i| format!("line {i}"))
		.collect::<Vec<_>>()
		.join("\n");
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
					{"id": "ed", "k": "editor", "p": {"text": text, "cursor": 0, "maxLines": 18}},
				]},
				{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
					{"id": "model", "k": "text", "p": {"text": "Opus"}},
				]},
			]},
		]}],
		["focus", "ed"],
	]));
	// The draft's box and one line's height in a pane `h` px tall (termview's
	// `--tv-h` on its dock).
	let shown = |pane: &mut Pane, h: f32| {
		let dock_style = format!("position:absolute;left:0;right:0;bottom:0;--tv-h:{h}px");
		pane.app.ui.set_style(dock, dock_style);
		pane.sync();
		let ed = pane.el("ed").expect("editor drawn");
		let bar = pane.el("bar").expect("bar drawn");
		let ui = &mut pane.app.ui;
		let scroll = ui.children(ed)[0];
		let flow = ui.children(scroll)[0];
		let field = ui.rect(scroll).raw();
		assert!(
			field.y + field.h <= ui.rect(bar).raw().y + 0.5,
			"the bar stays under the draft in {h} px"
		);
		(field.h, ui.box_size(flow).h / 30.0)
	};
	let (tall, line) = shown(&mut pane, 2000.0);
	assert!((tall - 12.0 * line).abs() < 1.0, "12 lines, not omp's 18: {tall} px at {line} a line");
	let (short, _) = shown(&mut pane, 400.0);
	assert!((short - 160.0).abs() < 1.0, "40% of a short pane: {short} px");
	let ed = pane.el("ed").expect("editor drawn");
	let ui = &mut pane.app.ui;
	let thumb = ui.query_all(".sf-ed-thumb.on").expect("selector");
	let scroll = ui.children(ed)[0];
	let field = ui.rect(scroll).raw();
	let at = thumb
		.first()
		.map(|&t| ui.rect(t).raw())
		.expect("a light thumb says there is more");
	assert!(
		at.x > field.center().x && at.y >= field.y && at.y + at.h <= field.y + field.h + 0.5,
		"along the field's right edge: {at:?} in {field:?}"
	);
	pane.frame(json!([["set", "ed", {"cursor": text.len()}]]));
	pane.sync();
	let followed = pane.app.ui.node(scroll).scroll.y;
	assert!(followed > 20.0);
	pane.app.ui.set_scroll(scroll, 0.0, followed - 20.0);
	pane.app.ui.set_scroll(scroll, 0.0, followed);
	shown(&mut pane, 260.0);
	assert_eq!(
		pane.app.ui.node(scroll).scroll.y,
		followed,
		"keyboard resize does not resume following after the user scrolled back to the same offset"
	);
}

#[test]
fn a_redraft_replaces_the_whole_draft_and_places_the_caret() {
	let composer = json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "📷 #1 look", "cursor": 2}},
			]},
		]}],
	]);
	let mut pane = Pane::new();
	pane.frame(composer.clone());
	pane.sync();
	let surface = pane.screen.surfaces().live().expect("a live surface");
	let draft = pane
		.view
		.draft(&pane.app.ui, surface)
		.expect("the composer's draft");
	assert_eq!(
		(draft.node.as_str(), draft.text.as_str(), draft.cursor),
		("ed", "📷 #1 look", "📷".len()),
		"the caret in bytes"
	);
	let text = "📷 #1 look here\nand there";
	let at = text.find("here").expect("in the text");
	let ev = pane
		.view
		.redraft(&mut pane.app.ui, &draft.node, text, 0, at);
	assert_eq!(
		ev,
		Some(json!({
			"ev": "edit", "id": "ed", "from": 0, "to": 10, "text": text, "cursor": 11, "len": 10,
			"sf": "s1",
		})),
		"UTF-16 on the wire, the whole draft replaced"
	);
	let kept = " here\nand there".len();
	let text = "\u{1f4f7} here\nand there";
	let ev = pane
		.view
		.redraft(&mut pane.app.ui, &draft.node, text, kept, 0);
	assert_eq!(
		ev,
		Some(json!({
			"ev": "edit", "id": "ed", "from": 0, "to": 10, "text": "\u{1f4f7}", "cursor": 0,
			"len": 25, "sf": "s1",
		})),
		"the edit stops ahead of what stays"
	);
	let ev = pane
		.view
		.redraft(&mut pane.app.ui, &draft.node, "all else", 4, 0);
	assert_eq!(
		ev.map(|ev| (ev["to"].clone(), ev["text"].clone())),
		Some((json!(17), json!("all else"))),
		"a draft that ends in something else is replaced whole"
	);

	let mut plain = Pane::for_program(&[]);
	plain.frame(composer);
	plain.sync();
	let surface = plain.screen.surfaces().live().expect("a live surface");
	assert_eq!(
		plain.view.draft(&plain.app.ui, surface),
		None,
		"a program that applies no edits keeps its draft"
	);
}

#[test]
fn a_draft_reads_its_attachments_from_the_chips_row() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "chips", "k": "row", "p": {"role": "omp.composer.chips"}, "c": [
					{"id": "c1", "k": "card", "p": {"role": "omp.composer.chip", "kind": "image",
						"head": [{"s": "strong", "t": "img #1", "href": "file:///tmp/a.png"}]}, "c": [
						{"id": "c1i", "k": "image", "p": {"blob": "b1", "w": 800, "h": 600}},
						{"id": "c1t", "k": "text", "p": {"spans": [{"s": "dim", "t": "800x600"}]}},
					]},
					{"id": "c2", "k": "card", "p": {"role": "omp.composer.chip", "kind": "paste",
						"expansion": "one\ntwo\nthree\nfour\nfive",
						"head": [{"s": "strong", "t": "txt #1"}]}, "c": [
						{"id": "c2p", "k": "text", "p": {"spans": [{"s": "muted", "t": "one\ntwo\nthree\nfour"}]}},
						{"id": "c2t", "k": "text", "p": {"spans": [{"s": "dim", "t": "+5 lines"}]}},
					]},
					// No `kind`: an image child makes it a picture, none pasted text.
					{"id": "c3", "k": "card", "p": {"role": "omp.composer.chip",
						"head": [{"s": "strong", "t": "vid #1"}]}, "c": [
						{"id": "c3i", "k": "image", "p": {"blob": "b3"}},
					]},
					{"id": "c4", "k": "card", "p": {"role": "omp.composer.chip", "head": "txt #2"}, "c": [
						{"id": "c4p", "k": "text", "p": {"text": "hello"}},
						{"id": "c4t", "k": "text", "p": {"text": "5 chars"}},
					]},
					{"id": "c5", "k": "card", "p": {"role": "omp.composer.chip", "kind": "audio",
						"head": [{"s": "strong", "t": "🎵 #1", "href": "file:///tmp/a.mp3"}]}, "c": [
						{"id": "c5w", "k": "meter", "p": {"style": "wave", "value": null, "peaks": [0.0, 0.5, 1.0]}},
						{"id": "c5t", "k": "text", "p": {"spans": [{"s": "dim", "t": "0:12 · MP3"}]}},
					]},
				]},
				// omp sends a paste's text as the `plain` of the range its label
				// owns, not on its card.
				{"id": "ed", "k": "editor", "p": {"text": "img #1 txt #1 vid #1 txt #2 🎵 #1", "cursor": 0,
					"decor": [{"from": 21, "to": 27, "s": "accent strong", "atom": true,
						"richAtom": {"type": "paste", "n": 2}, "plain": "hello\nworld"}]}},
			]},
		]}],
	]));
	pane.sync();
	let surface = pane.screen.surfaces().live().expect("a live surface");
	let draft = pane
		.view
		.draft(&pane.app.ui, surface)
		.expect("the composer's draft");
	let attachment = |label: &str,
	                  kind,
	                  blob: Option<&str>,
	                  peaks: Vec<u8>,
	                  preview: Option<&str>,
	                  caption: Option<&str>,
	                  expansion: Option<&str>| Attachment {
		label: label.into(),
		kind,
		blob: blob.map(Into::into),
		peaks,
		preview: preview.map(Into::into),
		caption: caption.map(Into::into),
		expansion: expansion.map(Into::into),
	};
	assert_eq!(
		draft.attachments,
		vec![
			attachment(
				"img #1",
				AttachmentKind::Image,
				Some("b1"),
				Vec::new(),
				None,
				Some("800x600"),
				None
			),
			attachment(
				"txt #1",
				AttachmentKind::Text,
				None,
				Vec::new(),
				Some("one\ntwo\nthree\nfour"),
				Some("+5 lines"),
				Some("one\ntwo\nthree\nfour\nfive"),
			),
			attachment("vid #1", AttachmentKind::Image, Some("b3"), Vec::new(), None, None, None),
			attachment(
				"txt #2",
				AttachmentKind::Text,
				None,
				Vec::new(),
				Some("hello"),
				Some("5 chars"),
				Some("hello\nworld"),
			),
			attachment(
				"🎵 #1",
				AttachmentKind::Audio,
				None,
				vec![0, 128, 255],
				None,
				Some("0:12 · MP3"),
				None,
			),
		],
		"kind from the prop, else from an image/wave child; preview, peaks, caption and expansion"
	);
}

#[test]
fn the_expand_button_shows_once_the_draft_runs_past_a_line() {
	let mut pane = Pane::new();
	pane.draft_editor = true;
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
					{"id": "ed", "k": "editor", "p": {"text": "one line", "cursor": 0, "maxLines": 18}},
				]},
			]},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let button = |pane: &Pane| {
		pane
			.app
			.ui
			.query_all(".sf-expand")
			.expect("selector")
			.first()
			.copied()
	};
	let shown = |pane: &Pane| button(pane).is_some_and(|b| pane.app.ui.has_class(b, "on"));
	assert!(button(&pane).is_some() && !shown(&pane), "one line: drawn, hidden");

	let wrapped = "a long line ".repeat(200);
	for text in [wrapped.as_str(), "first\nsecond"] {
		pane.frame(json!([["set", "ed", {"text": text}]]));
		pane.sync();
		assert!(shown(&pane), "shown past a line: {text:.20}");
	}
	pane.view.take();
	pane.click(button(&pane).expect("drawn"));
	assert!(
		pane
			.view
			.take()
			.iter()
			.any(|o| matches!(o, Output::EditDraft)),
		"a click asks the host"
	);

	pane.draft_editor = false;
	pane.sync();
	assert!(button(&pane).is_none(), "a host without a draft editor has none");
}

#[test]
fn the_expand_button_tops_the_attachments_while_they_show() {
	let mut pane = Pane::new();
	pane.draft_editor = true;
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "chips", "k": "row", "p": {"role": "omp.composer.chips"}, "c": [
					{"id": "c1", "k": "card", "p": {"role": "omp.composer.chip", "head": "img #1"}},
				]},
				{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
					{"id": "ed", "k": "editor", "p": {"text": "first\nsecond", "cursor": 0}},
				]},
			]},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let tops = |pane: &Pane, row: &str| {
		let ui = &pane.app.ui;
		let button = ui
			.query_all(".sf-expand")
			.expect("selector")
			.first()
			.copied();
		button.is_some() && button.and_then(|b| ui.parent(b)) == pane.el(row)
	};
	assert!(tops(&pane, "chips"), "over the attachments: the composer's top right");

	pane.frame(json!([["set", "chips", {"hidden": true}]]));
	pane.sync();
	assert!(tops(&pane, "line"), "none shown: the draft's row");

	pane.frame(json!([["set", "chips", {"hidden": false}]]));
	pane.sync();
	assert!(tops(&pane, "chips"), "back over them once they show again");

	pane.chat = Chat::Console;
	pane.sync();
	assert!(tops(&pane, "line"), "Console frames the prompt line alone: inside it");
}

#[test]
fn richtext_attachment_chips_take_omp_palettes_colors() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "chips", "k": "row", "p": {"role": "omp.composer.chips"}, "c": [
				{"id": "i1", "k": "card", "p": {"role": "omp.composer.chip", "kind": "image",
					"head": [{"t": "#📷1", "s": "strong"}]}},
				{"id": "v2", "k": "card", "p": {"role": "omp.composer.chip", "kind": "video",
					"head": [{"t": "#🎬2", "s": "strong"}]}},
				{"id": "p3", "k": "card", "p": {"role": "omp.composer.chip", "kind": "paste",
					"head": [{"t": "#📄3", "s": "strong"}]}},
				{"id": "i7", "k": "card", "p": {"role": "omp.composer.chip", "kind": "image",
					"head": [{"t": "\u{f03e} #7", "s": "strong"}]}},
				{"id": "other", "k": "card", "p": {"head": "Not a chip"}},
			]},
		]}],
	]));
	pane.sync();
	let ink = |pane: &Pane, id: &str| {
		let el = pane.el(id).expect("drawn");
		pane
			.app
			.ui
			.node(el)
			.style()
			.computed
			.var("--chip")
			.map(str::to_owned)
	};
	assert_eq!(ink(&pane, "i1").as_deref(), Some("#ffb366"), "image #1: the palette's first");
	assert_eq!(ink(&pane, "v2").as_deref(), Some("#69dc9e"), "video #2: +1");
	assert_eq!(ink(&pane, "p3").as_deref(), Some("#f0df78"), "paste #3: +2");
	assert_eq!(ink(&pane, "i7").as_deref(), Some("#ffb366"), "image #7: wrapped");
	assert_eq!(ink(&pane, "other"), None, "another card takes no chip ink");
}

#[test]
fn a_pasted_texts_preview_keeps_its_lines_when_the_first_overflows() {
	let mut pane = Pane::new();
	let long = "x".repeat(200);
	let text = format!("import {{ Agent }} from \"core\"; // {long}\nconst a = 1;\nconst b = 2;");
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "chips", "k": "row", "p": {"role": "omp.composer.chips"}, "c": [
					{"id": "c1", "k": "card", "p": {"role": "omp.composer.chip", "head": "#1"}, "c": [
						{"id": "c1.preview", "k": "text", "p": {"text": text, "wrap": "none", "lines": 4}},
					]},
				]},
				{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
					{"id": "ed", "k": "editor", "p": {"text": "", "cursor": 0}},
				]},
			]},
		]}],
	]));
	pane.sync();
	let shown = pane
		.app
		.ui
		.text_content(pane.el("c1.preview").expect("preview drawn"));
	assert!(
		shown.ends_with("const a = 1;\nconst b = 2;") && !shown.contains('…'),
		"every line kept, the long one clipped by its box, not cut to one: {shown:?}"
	);
}

#[test]
fn field_carets_fit_their_text_even_when_the_grid_is_taller_or_shorter() {
	let mut pane = Pane::new();
	pane
		.app
		.ui
		.add_sheet("fields.css", ".sf-input, .sf-editor { font: 14px/22px sans-serif }");
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "answer", "k": "input", "p": {"placeholder": "Type here", "cursor": 0}},
			{"id": "draft", "k": "editor", "p": {"text": "first\nsecond\n", "cursor": 13, "maxLines": 2}},
		]}],
		["focus", "answer"],
	]));
	for grid in [14.0, 32.0] {
		pane.cell = Size::new(8.0, grid);
		for text in ["", "filled"] {
			pane.frame(json!([["set", "answer", {"text": text, "cursor": text.len()}]]));
			pane.sync();
			let beam = classed_under(&pane, "answer", "sf-caret");
			// As tall as the 14px font's text, not its 22px line.
			let font = pane
				.app
				.ui
				.font_metrics(beam)
				.expect("caret")
				.metrics
				.extent;
			let ui = &pane.app.ui;
			let field = ui.rect_now(pane.el("answer").unwrap()).raw();
			let caret = ui.rect_now(beam).raw();
			let line = ui
				.rect_now(classed_under(&pane, "answer", "sf-ed-text"))
				.raw();
			assert!((caret.center().y - field.center().y).abs() < 0.6, "{caret:?} in {field:?}");
			assert!((caret.h - font).abs() < 0.6 && caret.h < line.h, "{caret:?} on {line:?}");
		}
		let beam = classed_under(&pane, "draft", "sf-caret");
		let font = pane
			.app
			.ui
			.font_metrics(beam)
			.expect("caret")
			.metrics
			.extent;
		let ui = &pane.app.ui;
		let scroller = ui
			.rect_now(classed_under(&pane, "draft", "sf-ed-scroll"))
			.raw();
		let caret = ui.rect_now(beam).raw();
		let flow = classed_under(&pane, "draft", "sf-ed-text");
		let start = ui.children(flow)[0];
		let first = ui
			.caret_rect(TextPos::new(ui, start, 0))
			.expect("first line");
		assert!((scroller.h - 2.0 * first.h).abs() < 0.6, "two visible lines: {scroller:?}");
		assert!((caret.h - font).abs() < 0.6, "same height on the trailing blank line");
		// Revealing the caret brings its whole line into view, not only the beam.
		assert!(
			(caret.center().y - (scroller.bottom() - first.h * 0.5)).abs() < 0.6,
			"{caret:?} in {scroller:?}"
		);
	}
}

#[test]
fn a_caret_after_a_trailing_newline_draws_on_the_new_line() {
	// ⇧⏎ at the end of a draft: the program's text ends in "\n".
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "asdas", "cursor": 0}},
		]}],
		["focus", "ed"],
	]));
	let caret = |pane: &mut Pane| {
		pane.sync();
		let el = pane.view.caret(&pane.app.ui).expect("caret drawn");
		pane.app.ui.rect(el).raw()
	};
	let first = caret(&mut pane);
	pane.frame(json!([["set", "ed", {"text": "asdas\n", "cursor": 6}]]));
	let next = caret(&mut pane);
	assert!(next.y >= first.center().y, "{next:?} is not below {first:?}");
	assert!((next.x - first.x).abs() < 1.0, "{next:?} does not start its line");
}

/// The text wraps where it would without a caret: the caret, moved through a
/// word a line wraps off, neither breaks the word at it nor moves a line.
#[test]
fn moving_the_caret_through_a_word_leaves_the_lines_where_they_wrap() {
	let text = "another idea without needing to train them to emit special tokens etc: you can ask \
	            the summarizer to summarize + emit rewrites if needed with some replace syntax, \
	            once that rewrite is hit, we can just roll it back, yknow";
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(350.0, 600.0, 1.0);
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": text, "cursor": 0}},
		]}],
		["focus", "ed"],
	]));
	// Where each drawn line starts (text bytes).
	let starts = |pane: &mut Pane, cursor: usize| -> Vec<usize> {
		pane.frame(json!([["set", "ed", {"cursor": cursor}]]));
		pane.sync();
		let host = pane
			.view
			.host_text(&mut pane.app.ui, true)
			.expect("published");
		host.lines.iter().map(|l| l.stops[0].0).collect()
	};
	let lines = starts(&mut pane, 0);
	assert!(lines.len() > 3, "the text wraps: {lines:?}");
	for cursor in 1..=text.len() {
		assert_eq!(starts(&mut pane, cursor), lines, "with the caret at {cursor}");
	}
}

#[test]
fn arrows_move_between_the_lines_the_text_is_drawn_on() {
	// The program wraps its draft at its own cell width; ↑/↓ must follow
	// where the text wraps here. A bare docked editor draws as the composer's
	// sans glass card (omp-composer.css): in a 332px window the first line
	// wraps before "new layout" and the second before "jumps".
	let text = "resizing up|down feels rather _meh_ in the new layout\nspecifically, it goes down \
	            a bit, then it jumps (goes back up)\nwhereas resizing left<-> right is super \
	            smooth\ncan you fix this";
	let at = |s: &str| text.find(s).expect("in the text");
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(332.0, 600.0, 1.0);
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": text, "cursor": 0}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let up = EditOp::Command(EditCommand::MoveUp { extend: false });
	let down = EditOp::Command(EditCommand::MoveDown { extend: false });
	// The caret the key asks the program for, which it then moves to;
	// `None`: the key is the program's.
	let press = |pane: &mut Pane, from: usize, op: EditOp<'_>| {
		pane.frame(json!([["set", "ed", {"cursor": from}]]));
		pane.sync();
		let taken = pane.view.accepts(&pane.app.ui, op);
		let edited = pane.view.edit(&mut pane.app.ui, op);
		assert_eq!(taken, edited.is_some(), "a key taken from the program is applied");
		let to = edited
			.and_then(|e| e.event)
			.map(|e| e["cursor"].as_u64().expect("a caret") as usize);
		if let Some(to) = to {
			pane.frame(json!([["set", "ed", {"cursor": to}]]));
			pane.sync();
		}
		to
	};
	// Past the end of the wrapped-off "layout": its end, not the line above it.
	assert_eq!(press(&mut pane, at("it goes") + 7, up), Some(at("layout") + 6));
	// From a line's start, the start of the drawn line above.
	assert_eq!(press(&mut pane, at("whereas"), up), Some(at("jumps")));
	assert_eq!(press(&mut pane, at("jumps"), down), Some(at("whereas")));
	// A caret at a soft wrap is on the line the wrap starts: ↓ from the
	// text's start reaches it, and ↑/↓ from it leave that line.
	assert_eq!(press(&mut pane, 0, down), Some(at("new layout")));
	assert_eq!(press(&mut pane, at("new layout"), down), Some(at("specifically")));
	assert_eq!(press(&mut pane, at("new layout"), up), Some(0));
	// …and draws there, not after the trailing space above.
	let caret_at = |pane: &mut Pane, cursor: usize| {
		pane.frame(json!([["set", "ed", {"cursor": cursor}]]));
		pane.sync();
		let el = pane.view.caret(&pane.app.ui).expect("caret drawn");
		pane.app.ui.rect(el).raw()
	};
	let (top, wrapped) = (caret_at(&mut pane, 0), caret_at(&mut pane, at("new layout")));
	assert!(
		wrapped.y > top.y && (wrapped.x - top.x).abs() < 1.0,
		"{wrapped:?} starts the line below {top:?}"
	);
	// ⌘←/⌘→ reach the drawn line's ends; the end stops before the soft wrap.
	let start = EditOp::Command(EditCommand::MoveLineStart { extend: false });
	let end = EditOp::Command(EditCommand::MoveLineEnd { extend: false });
	assert_eq!(press(&mut pane, at("goes back"), start), Some(at("jumps")));
	assert_eq!(press(&mut pane, at("it goes"), end), Some(at("jumps") - 1));
	// The first and last drawn lines leave ↑ and ↓ to the program (its history).
	assert_eq!(press(&mut pane, 3, up), None);
	assert_eq!(press(&mut pane, text.len(), down), None);
	// A box over the composer must not redirect keyboard motion.
	let ui = &mut pane.app.ui;
	let cover = ui.create(Tag::Div);
	ui.set_style(cover, "position:fixed;inset:0;z-index:100");
	ui.append(ui.body(), cover);
	assert_eq!(press(&mut pane, at("whereas"), up), Some(at("jumps")));
	assert_eq!(press(&mut pane, at("it goes"), end), Some(at("jumps") - 1));
	pane.app.ui.remove(cover);
	// A list open at the caret takes the arrows (omp's autocomplete walks it).
	pane.frame(json!([["add", "ac", "dock", null, {"id": "ac", "k": "overlay",
		"p": {"anchor": {"caret": "ed"}, "role": "omp.autocomplete"},
		"c": [{"id": "ac.t", "k": "text", "p": {"text": "/model"}}]}]]));
	assert_eq!(press(&mut pane, at("whereas"), up), None);
}

#[test]
fn a_placeholder_given_as_spans_draws_their_styles_and_reads_as_plain_text() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "ed", "k": "editor", "p": {"text": "", "cursor": 0,
			"placeholder": [{"t": "\"Fix login\"", "s": "em"}]}},
	]}]]));
	pane.sync();
	let ui = &pane.app.ui;
	let ed = pane.el("ed").expect("editor drawn");
	let aria = ui.attr(ed, "aria-placeholder").and_then(|v| v.text());
	assert_eq!(aria.as_deref(), Some("\"Fix login\""));
	let em = ui.query_all(".sf-ed-ph .sf-t-em").expect("selector");
	assert_eq!(em.iter().map(|&n| ui.text_content(n)).collect::<Vec<_>>(), ["\"Fix login\""]);
}

#[test]
fn an_ime_composition_draws_at_the_focused_editors_caret() {
	use stencil_ui::input::Preedit;
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "", "cursor": 0, "placeholder": "Ask"}},
			{"id": "other", "k": "editor", "p": {"text": "x", "cursor": 1}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	// The editor's drawn text, the composition bracketed and the caret `|`.
	let drawn = |pane: &Pane, id: &str| {
		let ui = &pane.app.ui;
		let mut out = String::new();
		let mut stack = vec![pane.el(id).expect("editor drawn")];
		while let Some(n) = stack.pop() {
			if ui.has_class(n, "sf-caret") {
				out.push('|');
			} else if ui.has_class(n, "sf-ed-preedit") {
				out.push('[');
				out.push_str(&ui.text_content(n));
				out.push(']');
			} else if ui.children(n).is_empty() {
				out.push_str(&ui.text_content(n));
			} else if !ui.has_class(n, "sf-ed-mode") {
				stack.extend(ui.children(n).iter().rev());
			}
		}
		out
	};
	assert_eq!(drawn(&pane, "ed"), "|Ask");
	let ui = &mut pane.app.ui;
	// Composing in an empty draft: the marked text in place of the
	// placeholder, the caret after it, no other editor touched.
	let hangul = Preedit { text: "가".into(), cursor: None };
	pane.view.compose(ui, Some(&hangul));
	assert_eq!(drawn(&pane, "ed"), "[가]|");
	assert_eq!(drawn(&pane, "other"), "x|");
	// The program echoes the committed syllable while the next composes:
	// the composition follows the new caret.
	pane.frame(json!([["set", "ed", {"text": "가", "cursor": 1}]]));
	pane.sync();
	assert_eq!(drawn(&pane, "ed"), "가[가]|");
	// An IME caret inside the marked text splits it.
	let ui = &mut pane.app.ui;
	let kana = Preedit { text: "にほん".into(), cursor: Some((3, 3)) };
	pane.view.compose(ui, Some(&kana));
	assert_eq!(drawn(&pane, "ed"), "가[に]|[ほん]");
	// Native edits still read the program's text alone.
	let end = EditOp::Command(EditCommand::MoveLineStart { extend: false });
	let edited = pane
		.view
		.edit(&mut pane.app.ui, end)
		.expect("a drawn-line move");
	assert_eq!(edited.event.map(|e| e["cursor"].clone()), Some(json!(0)));
	// The composition ends (committed or cancelled).
	let ui = &mut pane.app.ui;
	pane.view.compose(ui, None);
	pane.sync();
	assert!(!drawn(&pane, "ed").contains('['));
	// A keyboard may start composing the word under the caret again on
	// Backspace.
	pane.frame(json!([["set", "ed", {"text": "a duplicates!", "cursor": 12}]]));
	pane.sync();
	pane
		.view
		.host_select(&mut pane.app.ui, 2, 12)
		.expect("native selection");
	for word in ["duplicates", "duplicate"] {
		let marked = Preedit { text: word.into(), cursor: None };
		pane.view.compose(&mut pane.app.ui, Some(&marked));
		assert_eq!(drawn(&pane, "ed"), format!("a [{word}]|!"));
	}
	pane.view.compose(&mut pane.app.ui, None);
	assert_eq!(drawn(&pane, "ed"), "a duplicates|!");

	let marked = Preedit { text: "duplicate".into(), cursor: None };
	pane.view.compose(&mut pane.app.ui, Some(&marked));
	pane.view.compose(&mut pane.app.ui, None);
	let commit = pane
		.view
		.edit(&mut pane.app.ui, EditOp::Insert("duplicate"))
		.expect("commit over native selection");
	assert_eq!(
		commit.event,
		Some(
			json!({"ev": "edit", "sf": "s1", "id": "ed", "from": 2, "to": 12, "text": "duplicate", "cursor": 11, "len": 13})
		)
	);
	let host = pane
		.view
		.host_text(&mut pane.app.ui, true)
		.expect("published");
	assert_eq!(host.text, "a duplicate!");
}

/// A click on an action commits the composition under way first: a
/// password still composing on a phone keyboard as Submit is tapped goes
/// to the program, through the host's field as the input method's commit,
/// ahead of the action, and the input method drops its own. A secret
/// field draws the composition as dots meanwhile.
#[test]
fn an_action_commits_the_composition_under_way_first() {
	use stencil_ui::HostRequest;
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "pw", "k": "input", "p": {"text": "", "cursor": 0, "secret": true}},
			{"id": "go", "k": "button", "p": {"text": "Submit", "actions": {"click": "submit"}}},
		]}],
		["focus", "pw"],
	]));
	pane.sync();
	// The host's input field holds the composition, which the view draws.
	let ui = &mut pane.app.ui;
	let field = ui.create(Tag::Textarea);
	let body = ui.body();
	ui.append(body, field);
	ui.focus(field);
	pane
		.app
		.ui
		.handle_input(InputEvent::Preedit { text: "hunter2".into(), cursor: Some((4, 4)) });
	let ui = &mut pane.app.ui;
	let marked = ui.node(field).input().preedit().cloned();
	pane.view.compose(ui, marked.as_ref());
	let pw = pane.el("pw").expect("input drawn");
	let ui = &pane.app.ui;
	let drawn: Vec<String> = ui
		.query_all(".sf-ed-preedit")
		.expect("selector")
		.into_iter()
		.filter(|&n| ui.ancestors(n).any(|a| a == pw))
		.map(|n| ui.text_content(n))
		.collect();
	assert_eq!(drawn, ["••••", "•••"], "dots, split at the IME's caret");
	let mut requests = Vec::new();
	pane.app.ui.drain_host_requests(&mut requests);
	// The tap: the field has the word committed before the action goes.
	let go = pane.el("go").expect("button drawn");
	pane.click(go);
	let ui = &mut pane.app.ui;
	assert_eq!(ui.focused(), Some(field), "the press leaves focus in the field");
	assert_eq!(ui.input_value(field), "hunter2");
	assert!(ui.node(field).input().preedit().is_none());
	requests.clear();
	ui.drain_host_requests(&mut requests);
	assert!(requests.contains(&HostRequest::EndComposition), "{requests:?}");
	pane.sync();
	let events: Vec<Value> = pane
		.view
		.take()
		.into_iter()
		.filter_map(|out| match out {
			Output::Event(ev) => Some(ev),
			_ => None,
		})
		.collect();
	assert_eq!(events, [json!({"ev": "action", "id": "go", "act": "submit", "sf": "s1"})]);
}

/// A program that cannot read input yet (`typeahead`) gets the text typed
/// into its focused field as typed once it clears the prop, in typing order
/// with the keys around it; until its text shows it, the field draws it at
/// the caret. Text that went ahead of a key draws at most until the prop
/// clears: that key may have consumed it, as Enter sends the draft.
#[test]
fn typeahead_keeps_typing_until_the_program_reads_input() {
	let mut pane = Pane::for_program(&[]);
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "", "cursor": 0, "placeholder": "Ask", "typeahead": true}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	// The editor's drawn text, what it keeps or sent in braces, the caret `|`.
	let drawn = |pane: &Pane| {
		let ui = &pane.app.ui;
		let mut out = String::new();
		let mut stack = vec![pane.el("ed").expect("editor drawn")];
		while let Some(n) = stack.pop() {
			if ui.has_class(n, "sf-caret") {
				out.push('|');
			} else if ui.has_class(n, "sf-ed-ahead") {
				out.push('{');
				out.push_str(&ui.text_content(n));
				out.push('}');
			} else if ui.children(n).is_empty() {
				out.push_str(&ui.text_content(n));
			} else if !ui.has_class(n, "sf-ed-mode") {
				stack.extend(ui.children(n).iter().rev());
			}
		}
		out
	};
	let keeps = |pane: &Pane, op| pane.view.accepts(&pane.app.ui, op);
	let keep = |pane: &mut Pane, op| pane.view.edit(&mut pane.app.ui, op).is_some();
	let erase = EditOp::Command(EditCommand::DeleteBackward);
	assert!(!keeps(&pane, erase), "nothing kept to erase: the program's key");
	assert!(keep(&mut pane, EditOp::Insert("helo")));
	assert!(keep(&mut pane, erase));
	assert!(keep(&mut pane, EditOp::Insert("lo")));
	assert_eq!(drawn(&pane), "{hello}|", "in place of the placeholder");
	// A line break goes as a paste, another key as a key: after the text
	// kept before them, which draws on until the program shows it.
	assert!(!keeps(&pane, EditOp::Insert("a\nb")));
	assert!(!keeps(&pane, EditOp::Command(EditCommand::MoveLeft { extend: false })));
	assert_eq!(pane.view.send_kept().as_deref(), Some("hello"));
	assert_eq!(pane.view.send_kept(), None);
	assert!(keep(&mut pane, EditOp::Insert(" world")));
	assert_eq!(drawn(&pane), "{hello world}|");
	// The program read `hello` and ←: what it still lacks draws at its caret.
	pane.frame(json!([["set", "ed", {"text": "hello", "cursor": 4}]]));
	pane.sync();
	assert_eq!(drawn(&pane), "hell{ world}|o");
	// It reads input again: the rest goes to it as typed, once.
	pane.frame(json!([["set", "ed", {"typeahead": null}]]));
	pane.sync();
	assert_eq!(pane.view.take(), [Output::Typed(" world".into())]);
	assert_eq!(drawn(&pane), "hell{ world}|o");
	assert!(!keeps(&pane, EditOp::Insert("x")), "typing is the program's again");
	pane.frame(json!([["set", "ed", {"text": "hell worldo", "cursor": 10}]]));
	pane.sync();
	assert_eq!(drawn(&pane), "hell world|o");
	// Enter goes behind the text kept: the program sends the draft, so its
	// text never shows it, and once it reads input again nothing draws.
	pane.frame(json!([["set", "ed", {"text": "", "cursor": 0, "typeahead": true}]]));
	pane.sync();
	assert!(keep(&mut pane, EditOp::Insert("hi")));
	assert_eq!(pane.view.send_kept().as_deref(), Some("hi"));
	pane.frame(json!([["set", "ed", {"maxLines": 5}]]));
	pane.sync();
	assert_eq!(drawn(&pane), "{hi}|", "drawn while the program holds input");
	pane.frame(json!([["set", "ed", {"typeahead": null}]]));
	pane.sync();
	assert!(pane.view.take().is_empty());
	assert!(!drawn(&pane).contains("hi"), "the draft went: {}", drawn(&pane));
	// A field the program edits modally keeps nothing.
	pane.frame(json!([["set", "ed", {"typeahead": true, "mode": "NORMAL"}]]));
	pane.sync();
	assert!(!keeps(&pane, EditOp::Insert("x")));
}

/// Text sent as the program clears `typeahead` waits in the view's output
/// until the host's next draw takes it; a key typed before then still
/// reaches the program behind it (it went ahead of the text, which then
/// landed after the key: typing came out of order).
#[test]
fn typeahead_text_sent_as_the_prop_clears_goes_ahead_of_the_next_key() {
	let mut pane = Pane::for_program(&[]);
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "", "cursor": 0, "typeahead": true}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	assert!(
		pane
			.view
			.edit(&mut pane.app.ui, EditOp::Insert("hello"))
			.is_some()
	);
	pane.frame(json!([["set", "ed", {"typeahead": null}]]));
	pane.sync();
	// A key goes to the program before the host draws again.
	assert_eq!(pane.view.send_kept().as_deref(), Some("hello"));
	assert_eq!(pane.view.send_kept(), None);
	assert!(pane.view.take().is_empty(), "sent once");
}

#[test]
fn a_caret_after_a_wrapping_composition_draws_at_its_end() {
	use stencil_ui::input::Preedit;
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(350.0, 600.0, 1.0);
	let draft = "a draft before it";
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": draft, "cursor": draft.len()}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let caret = pane.view.caret(&pane.app.ui).expect("caret drawn");
	let line = pane.app.ui.rect(caret).raw();
	// A composition running past the line's end: the caret after it, on the
	// line it ends (where the IME's candidates open), not back at the
	// draft's end on the line above.
	let marked = Preedit { text: "한국어 입력 중입니다 ".repeat(4), cursor: None };
	pane.view.compose(&mut pane.app.ui, Some(&marked));
	pane.sync();
	let caret = pane.app.ui.rect(caret).raw();
	assert!(
		caret.y >= line.center().y,
		"the caret ({caret:?}) draws below the draft's line ({line:?})"
	);
}

#[test]
fn a_composer_icon_replaces_one_scalar_without_moving_the_selection_or_copy() {
	let mut pane = Pane::new();
	pane.markdown = true;
	// The preceding run has the same style, and the fallback takes two UTF-16
	// units.
	let text = "ask \u{1f7c0} GPT";
	let decor = |icon: &str| {
		json!([
			{"from": 0, "to": 4, "s": "strong"},
			{"from": 4, "to": 10, "s": "strong", "leadingIcon": icon, "atom": true,
			 "richAtom": {"type": "model", "id": "gpt"}, "plain": "^gpt"},
		])
	};
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "ed", "k": "editor", "p": {
					"text": text, "cursor": 10, "decor": decor("provider:unknown")},
				},
			]},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	assert!(all(&pane, ".sf-leading-icon").is_empty());
	assert_eq!(only_text(&pane, ".sf-ed-text"), text);

	let known = decor("provider:openai");
	pane.frame(json!([["set", "ed", {"decor": known}]]));
	pane.sync();
	assert_eq!(all(&pane, ".sf-leading-icon > .ico").len(), 1);
	assert_eq!(only_text(&pane, ".sf-leading-icon"), "\u{1f7c0}");
	assert_eq!(only_text(&pane, ".sf-ed-text"), text);
	let draft = pane.view.local_draft(&pane.app.ui).expect("composer draft");
	assert_eq!(draft.cursor, text.len());
	assert_eq!(draft.decor, Some(known));

	pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::MoveLineStart { extend: true }))
		.expect("select to start");
	assert_eq!(pane.selected("ed"), text);
	assert_eq!(all(&pane, ".sf-ed-sel .sf-leading-icon > .ico").len(), 1);
	let copied = pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::Copy))
		.and_then(|edit| edit.copy)
		.expect("copy selection");
	assert_eq!(copied.text, text);
	let clip = pane.view.clipboard(copied, pane.screen.surfaces());
	assert_eq!(clip.text.as_deref(), Some("ask ^gpt"));
}

#[test]
fn a_selection_split_does_not_repeat_a_decorations_icon_on_the_label() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {
				"text": "◇ GPT", "anchor": 0, "cursor": 1,
				"decor": [{"from": 0, "to": 5, "s": "strong", "leadingIcon": "provider:openai"}],
			}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	assert_eq!(only_text(&pane, ".sf-leading-icon"), "◇");
	assert_eq!(pane.selected("ed"), "◇");
	assert_eq!(only_text(&pane, ".sf-ed-sel .sf-t-strong"), "◇");
	assert_eq!(only_text(&pane, ".sf-ed-text"), "◇ GPT");
}

#[test]
fn a_hosted_composer_publishes_only_the_edges_of_inline_references() {
	let mut pane = Pane::new();
	let mut config = *pane.app.ui.host_config();
	config.caps.text_interaction = true;
	pane.app.ui.set_host_config(config);
	let chip = "\u{f41b} #200";
	let before = format!("{chip}\niPad, as the recording shows.");
	let text = format!("{before} {chip}");
	let len = text.encode_utf16().count();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": before, "cursor": len - 7,
				"decor": [{"from": 0, "to": 6, "s": "success strong", "atom": true}]}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let publish = |pane: &mut Pane| pane.view.host_text(&mut pane.app.ui, true).expect("hosted");
	publish(&mut pane);
	pane.sync();
	pane.view.sent(&mut pane.app.ui, EditSent::Text(" #200"));
	let query = format!("{before} #200");
	pane.frame(json!([["set", "ed", {"text": query, "cursor": len - 2}]]));
	pane.sync();
	// Arrow Up changes the remote suggestion; Tab accepts it. Both
	// reach the hosted editor as non-typing keys.
	pane.view.sent(&mut pane.app.ui, EditSent::Other);
	pane.sync();
	let pending = publish(&mut pane);
	assert_eq!(pending.selection, (query.len(), query.len()));
	pane.view.sent(&mut pane.app.ui, EditSent::Other);
	let decor = |atom: bool| {
		json!([
			{"from": 0, "to": 6, "s": "success strong", "atom": true},
			{"from": len - 6, "to": len, "s": "success strong", "atom": atom}
		])
	};
	pane.frame(json!([["set", "ed", {"text": text, "cursor": len, "decor": decor(true)}]]));
	pane.sync();
	let host = publish(&mut pane);
	assert_eq!(host.selection, (text.len(), text.len()));
	let [first, last] = host.lines.as_slice() else {
		panic!("expected two lines: {:?}", host.lines);
	};
	assert!(matches!(first.stops.as_slice(), [(0, _), (b, _)] if *b == chip.len()));
	let &[(start, _), (end, x)] = last.stops.last_chunk().expect("reference edges");
	assert_eq!((start, end), (text.len() - chip.len(), text.len()));
	assert!((host.caret.x - x).abs() < 2.0, "host and editor agree on the trailing edge");
	pane.view.sent(&mut pane.app.ui, EditSent::Text(" next"));
	pane.sync();
	let typed = publish(&mut pane);
	assert_eq!(typed.text, format!("{text} next"));
	assert_eq!(typed.selection, (typed.text.len(), typed.text.len()));
	assert!(typed.lines[1].stops.iter().any(|&(b, _)| b == end));

	// Same text and style, but the label is now editable character by character.
	pane.frame(json!([["set", "ed", {"text": typed.text, "cursor": len + 5}]]));
	pane.sync();
	publish(&mut pane);
	pane.frame(json!([["set", "ed", {"decor": decor(false)}]]));
	pane.sync();
	let editable = publish(&mut pane);
	assert!(editable.lines[1].stops.iter().any(|&(b, _)| b == end - 2));
}

#[test]
fn line_ends_reach_past_an_image_chip() {
	// omp's attachment tokens start with a Nerd icon, drawn as an inline
	// block of its own: Home and End still reach the drawn line's ends,
	// whichever side of the chip the caret starts.
	let text = "\u{f03e} #1 compare these \u{f15c} #2 against the render";
	let len = text.encode_utf16().count();
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": text, "cursor": 0,
				"decor": [{"from": 0, "to": 4, "s": "accent strong"}]}},
		]}],
		["focus", "ed"],
	]));
	let press = |pane: &mut Pane, from: usize, op: EditOp<'_>| {
		pane.frame(json!([["set", "ed", {"cursor": from}]]));
		pane.sync();
		pane
			.view
			.edit(&mut pane.app.ui, op)
			.and_then(|e| e.event)
			.map(|e| e["cursor"].as_u64().expect("a caret") as usize)
	};
	let start = EditOp::Command(EditCommand::MoveLineStart { extend: false });
	let end = EditOp::Command(EditCommand::MoveLineEnd { extend: false });
	let shift_end = EditOp::Command(EditCommand::MoveLineEnd { extend: true });
	// UTF-16 offsets: each icon is one unit.
	let at = |s: &str| {
		text[..text.find(s).expect("in the text")]
			.encode_utf16()
			.count()
	};
	assert_eq!(press(&mut pane, 0, end), Some(len), "End from before the chip");
	assert_eq!(press(&mut pane, 1, end), Some(len), "End from right of the icon");
	assert_eq!(press(&mut pane, at("these"), end), Some(len), "End between the chips");
	assert_eq!(press(&mut pane, at(" #2"), end), Some(len), "End right of the second icon");
	assert_eq!(press(&mut pane, len, start), Some(0), "Home from the end");
	// ⇧End selects to the end too (a local selection, no event).
	pane.frame(json!([["set", "ed", {"cursor": 1}]]));
	pane.sync();
	pane
		.view
		.edit(&mut pane.app.ui, shift_end)
		.expect("selecting applies");
	assert_eq!(pane.selected("ed"), text["\u{f03e}".len()..]);
}

#[test]
fn a_ghost_draws_only_at_the_programs_own_caret() {
	// The program suggests the rest of a word at its caret: a native
	// selection's head is not that caret, so the ghost leaves while text
	// is selected and comes back once the caret is the program's again.
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "jit tho", "cursor": 7, "ghost": "ugh"}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let ghost = |pane: &Pane| {
		let shown = with_class(pane, "sf-ed-ghost");
		shown.first().map(|&n| pane.app.ui.text_content(n))
	};
	assert_eq!(ghost(&pane).as_deref(), Some("ugh"));
	let select = |pane: &mut Pane, command| {
		pane
			.view
			.edit(&mut pane.app.ui, EditOp::Command(command))
			.expect("selecting applies");
	};
	select(&mut pane, EditCommand::MoveWordLeft { extend: true });
	assert_eq!(pane.selected("ed"), "tho");
	assert_eq!(ghost(&pane), None, "no ghost at the selection's head");
	select(&mut pane, EditCommand::MoveWordRight { extend: true });
	assert_eq!(pane.selected("ed"), "");
	assert_eq!(ghost(&pane).as_deref(), Some("ugh"), "back at the program's caret");
}

#[test]
fn native_editing_selects_by_layout_and_hands_the_program_one_edit() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "alpha beta\ngamma delta", "cursor": 22}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let up = EditOp::Command(EditCommand::MoveUp { extend: true });
	// ⇧↑ from the end of the second line reaches the first line's end (its
	// x is past it): a local selection, nothing for the program yet.
	let edited = pane
		.view
		.edit(&mut pane.app.ui, up)
		.expect("selecting applies");
	assert_eq!(edited.event, None);
	assert_eq!(pane.selected("ed"), "\ngamma delta");
	// Nothing left above: the text's start.
	pane
		.view
		.edit(&mut pane.app.ui, up)
		.expect("selecting applies");
	assert_eq!(pane.selected("ed"), "alpha beta\ngamma delta");
	// ⌘X: the clipboard gets the text, the program one replacement.
	let cut = pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::Cut))
		.expect("cut applies over a selection");
	assert_eq!(cut.copy.as_ref().map(|c| c.text.as_str()), Some("alpha beta\ngamma delta"));
	assert_eq!(
		cut.event,
		Some(
			json!({"ev": "edit", "sf": "s1", "id": "ed", "from": 0, "to": 22, "text": "", "cursor": 0, "len": 22})
		)
	);
	assert_eq!(pane.selected("ed"), "");
	// Without a selection, deleting is the program's own key.
	assert!(
		!pane
			.view
			.accepts(&pane.app.ui, EditOp::Command(EditCommand::DeleteBackward))
	);
	// In Vim mode the program keeps every key.
	pane.frame(json!([["set", "ed", {"mode": "NORMAL"}]]));
	pane.sync();
	assert!(!pane.view.accepts(&pane.app.ui, up));
}

#[test]
fn prompt_completions_publish_composing_edits_only_at_a_trigger() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"role": "omp.editor"}},
		]}],
		["focus", "ed"],
	]));
	for (text, live) in [
		("/", true),
		("/review", true),
		("/review draft", false),
		("look at @src", true),
		("é ^file", true),
		("#issue", true),
		("a@b", false),
		("see /path", false),
		("hello", false),
	] {
		pane.frame(json!([["set", "ed", {"text": text, "cursor": text.encode_utf16().count()}]]));
		pane.sync();
		let host = pane
			.view
			.host_text(&mut pane.app.ui, true)
			.expect("published");
		assert_eq!(host.live, live, "{text}");
	}
	for (text, marked, live) in [
		("", "/rev", true),
		("look at ", "@src", true),
		("look at @", "src", true),
		("mail", "@src", false),
		("/review", " draft", false),
		("/", "review draft", false),
		("", "hello @src", false),
	] {
		pane.frame(json!([["set", "ed", {"text": text, "cursor": text.len()}]]));
		pane.sync();
		let preedit = stencil_ui::input::Preedit { text: marked.into(), cursor: None };
		pane.view.compose(&mut pane.app.ui, Some(&preedit));
		let host = pane
			.view
			.host_text(&mut pane.app.ui, true)
			.expect("published");
		assert_eq!(host.live, live, "{text}{marked}");
		assert_eq!(host.text, text, "preedit stays out of the committed mirror");
		pane.view.compose(&mut pane.app.ui, None);
	}
	pane.frame(json!([["set", "ed", {"role": "omp.editor.ask", "text": "@src", "cursor": 4}]]));
	pane.sync();
	let host = pane
		.view
		.host_text(&mut pane.app.ui, true)
		.expect("published");
	assert!(!host.live, "ordinary fields keep preedit");
}

/// Typing the program has yet to show: native edits and the host's text
/// system work on the text it will hold, and its frames catch them up.
#[test]
fn native_edits_fit_the_text_the_program_will_hold() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "hello", "cursor": 5}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	// " wörld" went to the program as typed; its frame has not come.
	pane.view.sent(&mut pane.app.ui, EditSent::Text(" wörld"));
	let host = pane
		.view
		.host_text(&mut pane.app.ui, true)
		.expect("published");
	assert_eq!((host.text.as_str(), host.selection), ("hello wörld", (12, 12)));
	assert!(host.lines.is_empty(), "the typing drawn is not laid out yet");
	// The host picks the word (UTF-16 offsets) and types over it.
	let picked = pane
		.view
		.host_select(&mut pane.app.ui, 6, 11)
		.expect("selects");
	assert_eq!(picked.event, None);
	let typed = pane
		.view
		.edit(&mut pane.app.ui, EditOp::Insert("world"))
		.expect("replaces the selection");
	assert_eq!(
		typed.event,
		Some(
			json!({"ev": "edit", "sf": "s1", "id": "ed", "from": 6, "to": 11, "text": "world", "cursor": 11, "len": 11})
		)
	);
	// The program shows the typing first: the edit is still expected.
	pane.frame(json!([["set", "ed", {"text": "hello wörld", "cursor": 11}]]));
	pane.sync();
	let host = pane
		.view
		.host_text(&mut pane.app.ui, true)
		.expect("published");
	assert_eq!(host.text, "hello world");
	// Then the edit: nothing is left expected, and the lines are read off
	// the drawing.
	pane.frame(json!([["set", "ed", {"text": "hello world", "cursor": 11}]]));
	pane.sync();
	let host = pane
		.view
		.host_text(&mut pane.app.ui, true)
		.expect("published");
	assert_eq!((host.text.as_str(), host.selection), ("hello world", (11, 11)));
	assert_eq!(host.lines.len(), 1);
	let stops = &host.lines[0].stops;
	assert_eq!(stops.len(), 12, "a stop per character and the line's end");
	assert!(
		stops
			.array_windows()
			.all(|&[(a, ax), (b, bx)]| a < b && ax <= bx)
	);
	// A caret from the host goes to the program at once.
	let moved = pane
		.view
		.host_select(&mut pane.app.ui, 5, 5)
		.expect("moves the caret");
	assert_eq!(
		moved.event,
		Some(
			json!({"ev": "edit", "sf": "s1", "id": "ed", "from": 5, "to": 5, "text": "", "cursor": 5, "len": 11})
		)
	);
	// Return sends the text: the program's own stands.
	pane.view.sent(&mut pane.app.ui, EditSent::Text("!"));
	pane.view.sent(&mut pane.app.ui, EditSent::Submit);
	let host = pane.view.host_text(&mut pane.app.ui, false);
	assert_eq!(host, None, "not shown to the host");
	let host = pane
		.view
		.host_text(&mut pane.app.ui, true)
		.expect("published");
	assert_eq!(host.text, "hello world");
}

/// Editor `ed` as drawn: its text, the typing drawn at its caret in braces,
/// the caret `|`, the ghost in brackets and the placeholder in parentheses.
fn typing_drawn(pane: &Pane) -> String {
	let ui = &pane.app.ui;
	let mut out = String::new();
	let mut stack = vec![pane.el("ed").expect("editor drawn")];
	while let Some(n) = stack.pop() {
		let marks = [("sf-ed-ahead", '{', '}'), ("sf-ed-ghost", '[', ']'), ("sf-ed-ph", '(', ')')];
		if ui.has_class(n, "sf-caret") {
			out.push('|');
		} else if let Some(&(_, open, close)) = marks.iter().find(|m| ui.has_class(n, m.0)) {
			write!(out, "{open}{}{close}", ui.text_content(n)).expect("a String takes it");
		} else if ui.children(n).is_empty() {
			out.push_str(&ui.text_content(n));
		} else if !ui.has_class(n, "sf-ed-mode") {
			stack.extend(ui.children(n).iter().rev());
		}
	}
	out
}

/// Typing goes to the program as typed and draws at the caret at once: it
/// stays however long the program draws nothing (still starting, or busy),
/// with the program's ghost going on after it while the ghost leads with
/// it, and goes when a frame shows it, or once the program drew on without
/// showing it for the wait. A key of unknown effect (an arrow, a paste)
/// leaves it drawn until the program answers, for a shorter wait; Return
/// leaves the program's own text.
#[test]
fn typing_draws_at_the_caret_until_the_program_shows_it() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "", "cursor": 0, "ghost": "hello"}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let wait = |pane: &mut Pane, ms: f64| {
		pane.now += ms;
		pane.app.ui.update(pane.now);
		pane.app.ui.run_callbacks();
		pane.sync();
	};
	assert_eq!(typing_drawn(&pane), "|[hello]");
	pane.view.sent(&mut pane.app.ui, EditSent::Text("he"));
	assert_eq!(typing_drawn(&pane), "{he}|[llo]");
	pane.view.sent(&mut pane.app.ui, EditSent::Text("y"));
	assert_eq!(typing_drawn(&pane), "{hey}|");
	wait(&mut pane, 10.0 * EXPECT_MS);
	assert_eq!(typing_drawn(&pane), "{hey}|", "a program drawing nothing has not read it");
	pane.frame(
		json!([["set", "ed", {"text": "hey", "cursor": 3, "ghost": null, "placeholder": "Ask"}]]),
	);
	pane.sync();
	assert_eq!(typing_drawn(&pane), "hey|");
	// Typing it never shows, though it draws on.
	pane.view.sent(&mut pane.app.ui, EditSent::Text("!"));
	assert_eq!(typing_drawn(&pane), "hey{!}|");
	pane.frame(json!([["set", "ed", {"placeholder": "Ask anything"}]]));
	pane.sync();
	wait(&mut pane, EXPECT_MS);
	assert_eq!(typing_drawn(&pane), "hey{!}|");
	wait(&mut pane, 2.0);
	assert_eq!(typing_drawn(&pane), "hey|");
	// An arrow after typing: the typing stays until the program answers, and
	// what is typed after it waits for the program to place it.
	pane.view.sent(&mut pane.app.ui, EditSent::Text("?"));
	pane.view.sent(&mut pane.app.ui, EditSent::Other);
	pane.view.sent(&mut pane.app.ui, EditSent::Text("x"));
	assert_eq!(typing_drawn(&pane), "hey{?}|");
	pane.frame(json!([["set", "ed", {"text": "hey?", "cursor": 4}]]));
	pane.sync();
	assert_eq!(typing_drawn(&pane), "hey?|");
	pane.frame(json!([["set", "ed", {"text": "heyx?", "cursor": 4}]]));
	pane.sync();
	assert_eq!(typing_drawn(&pane), "heyx|?");
	// Read in one go, a word typed and deleted leaves the text as it was:
	// the program draws on without a new one, and the short wait ends it.
	pane.frame(json!([["set", "ed", {"text": "hey", "cursor": 3}]]));
	pane.sync();
	pane.view.sent(&mut pane.app.ui, EditSent::Text(" you"));
	pane.view.sent(&mut pane.app.ui, EditSent::Other);
	pane.frame(json!([["set", "ed", {"placeholder": "Ask anything"}]]));
	pane.sync();
	wait(&mut pane, HOLD_MS);
	assert_eq!(typing_drawn(&pane), "hey{ you}|");
	wait(&mut pane, 2.0);
	assert_eq!(typing_drawn(&pane), "hey|");
	// Return after typing: the program's own text until it shows what
	// those did.
	pane.view.sent(&mut pane.app.ui, EditSent::Text("?"));
	pane.view.sent(&mut pane.app.ui, EditSent::Submit);
	assert_eq!(typing_drawn(&pane), "hey|");
	pane.frame(json!([["set", "ed", {"text": "", "cursor": 0}]]));
	pane.sync();
	assert_eq!(typing_drawn(&pane), "|(Ask anything)");
}

/// While the host's text interaction draws the caret (`UIKit`'s), the host
/// reads the lines of the text expected, the typing drawn at the caret
/// among them, and its caret sits after the letters typed until the
/// program's frame shows them. A ⌫ waits for the program, the host's caret
/// on the one drawn.
#[test]
fn a_hosted_field_draws_the_typing_expected_at_its_caret() {
	let mut pane = Pane::new();
	let mut config = *pane.app.ui.host_config();
	config.caps.text_interaction = true;
	pane.app.ui.set_host_config(config);
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "hello", "cursor": 5}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	// A change the host hears of publishes the text; the frame after it lays
	// out what that drew.
	let publish = |pane: &mut Pane| {
		pane
			.view
			.host_text(&mut pane.app.ui, true)
			.expect("published");
		pane.sync();
		pane
			.view
			.host_text(&mut pane.app.ui, true)
			.expect("published")
	};
	let end = |host: &HostText| host.lines.last().and_then(|l| l.stops.last()).map(|s| s.1);
	let before = end(&publish(&mut pane)).expect("a line");
	pane.view.sent(&mut pane.app.ui, EditSent::Text(" wörld"));
	let host = publish(&mut pane);
	assert_eq!(typing_drawn(&pane), "hello{ wörld}|");
	assert_eq!((host.text.as_str(), host.selection), ("hello wörld", (12, 12)));
	assert_eq!(host.lines.len(), 1);
	assert_eq!(host.lines[0].stops.len(), 12, "a stop per character and the line's end");
	let typed = end(&host).expect("a line");
	assert!(typed > before, "the line holds the typing: {typed} after {before}");
	assert!((host.caret.x - typed).abs() < 2.0, "the caret {:?} after the typing", host.caret);
	// The program shows it: drawn as its own, where it was.
	pane.frame(json!([["set", "ed", {"text": "hello wörld", "cursor": 11}]]));
	let host = publish(&mut pane);
	assert_eq!(typing_drawn(&pane), "hello wörld|");
	assert_eq!(end(&host), Some(typed));
	// ⌫ waits for the program's frame: no lines, the host's caret the one
	// drawn.
	pane.view.sent(&mut pane.app.ui, EditSent::Backspace);
	let host = publish(&mut pane);
	assert_eq!(host.text, "hello wörl");
	assert!(host.lines.is_empty(), "the text drawn is not that text yet");
	assert!((host.caret.x - typed).abs() < 2.0, "the caret {:?} as drawn", host.caret);
}

/// A double click selects the whole word under it, though the caret its
/// first click placed splits the word's text in two; dragging on extends the
/// selection by whole words either way.
#[test]
fn a_double_click_selects_the_whole_word_and_drags_by_words() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "alpha beta gamma", "cursor": 8}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let caret = pane.app.ui.query_all(".sf-caret").expect("selector")[0];
	let c = pane.app.ui.rect(caret).raw();
	// Just left of the caret, on the `e` of `be|ta`.
	let on_beta = (c.x - 2.0, c.center().y);
	let ed = pane.el("ed").expect("editor drawn");
	let ed = pane.app.ui.rect(ed).raw();
	let (before, past) = ((ed.x + 1.0, on_beta.1), (ed.x + ed.w - 1.0, on_beta.1));
	let double_click = |pane: &mut Pane| {
		pane.press(Vec2::from(on_beta), 1);
		pane.release(Vec2::from(on_beta));
		pane.press(Vec2::from(on_beta), 2);
	};
	double_click(&mut pane);
	pane.release(Vec2::from(on_beta));
	assert_eq!(pane.selected("ed"), "beta");
	double_click(&mut pane);
	pane.move_to(Vec2::from(past));
	pane.release(Vec2::from(past));
	assert_eq!(pane.selected("ed"), "beta gamma");
	double_click(&mut pane);
	pane.move_to(Vec2::from(before));
	pane.release(Vec2::from(before));
	assert_eq!(pane.selected("ed"), "alpha beta");
}

/// A click places the program's caret, also in a composer that did not
/// hold the keys; the click that brought the window forward (macOS) only
/// focuses, leaving the caret where it was.
#[test]
fn a_click_places_the_caret_but_the_window_activating_click_does_not() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "alpha beta gamma", "cursor": 8}},
			{"id": "other", "k": "editor", "p": {"text": "other", "cursor": 0}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let caret = pane.app.ui.query_all(".sf-caret").expect("selector")[0];
	let c = pane.app.ui.rect(caret).raw();
	let on_beta = (c.x - 2.0, c.center().y);
	pane.frame(json!([["set", "ed", {"cursor": 16}]]));
	pane.sync();
	let click = |pane: &mut Pane, activating: bool| {
		let pointer = Pointer { activating, ..Pointer::MOUSE };
		let (x, y) = on_beta;
		let mods = Modifiers::default();
		let button = PointerButton::Primary;
		pane
			.app
			.ui
			.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		pane
			.app
			.ui
			.handle_input(InputEvent::PointerUp { x, y, button, pointer, mods });
		pane.view.take()
	};
	let placed = |out: &[Output]| {
		matches!(out, [Output::Event(ev)]
			if ev["ev"] == "edit" && ev["from"] == ev["to"] && (ev["cursor"] == 7 || ev["cursor"] == 8))
	};
	assert_eq!(click(&mut pane, true), [], "the activating click leaves the caret");
	assert_eq!(pane.selected("ed"), "");
	let out = click(&mut pane, false);
	assert!(placed(&out));
	// The program applies the edit (an earlier caret would still read as
	// not yet applied), then moves its caret to the end and the keys away.
	let Output::Event(edit) = &out[0] else {
		panic!("an edit event: {out:?}");
	};
	pane.frame(json!([["set", "ed", {"cursor": edit["cursor"]}]]));
	pane.sync();
	// Without the keys: it asks for them and places the caret.
	pane.frame(json!([["set", "ed", {"cursor": 16}], ["focus", "other"]]));
	pane.sync();
	let out = click(&mut pane, false);
	assert_eq!(out[0], Output::Event(json!({"ev": "focus", "sf": "s1", "id": "ed"})));
	assert!(placed(&out[1..]));
	// The activating click only asks for them.
	pane.frame(json!([["focus", "other"]]));
	pane.sync();
	assert_eq!(click(&mut pane, true), [Output::Event(
		json!({"ev": "focus", "sf": "s1", "id": "ed"})
	)]);
}

#[test]
fn a_program_that_does_not_apply_edits_keeps_every_key() {
	// Its `hello` lists no `edit` (omp before native editing): a native
	// selection would turn the next key into an event it drops, so the
	// keys stay the program's and it moves its own caret.
	let mut pane = Pane::for_program(&[]);
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "hello world", "cursor": 11}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let all = EditOp::Command(EditCommand::SelectAll);
	assert!(!pane.view.accepts(&pane.app.ui, all));
	assert!(pane.view.edit(&mut pane.app.ui, all).is_none());
}

#[test]
fn undo_asks_a_program_that_applies_it_even_with_nothing_to_select() {
	let composer = json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "", "cursor": 0}},
		]}],
		["focus", "ed"],
	]);
	let undo = EditOp::Command(EditCommand::Undo);
	// Its `hello` lists `edit` alone (omp before `undo`): the key stays the
	// program's.
	let mut old = Pane::new();
	old.frame(composer.clone());
	old.sync();
	assert!(!old.view.accepts(&old.app.ui, undo));
	assert!(old.view.edit(&mut old.app.ui, undo).is_none());
	// An empty draft (cleared by mistake) still undoes, through the
	// program's own history.
	let mut pane = Pane::for_program(&["edit", "undo"]);
	pane.frame(composer);
	pane.sync();
	assert!(pane.view.accepts(&pane.app.ui, undo));
	let undone = pane
		.view
		.edit(&mut pane.app.ui, undo)
		.expect("undo applies");
	assert_eq!(undone.event, Some(json!({"ev": "undo", "sf": "s1", "id": "ed"})));
	assert_eq!(undone.copy, None);
	// In Vim mode the program keeps it.
	pane.frame(json!([["set", "ed", {"mode": "NORMAL"}]]));
	pane.sync();
	assert!(!pane.view.accepts(&pane.app.ui, undo));
}

#[test]
fn clicks_ask_for_the_keys_between_the_composer_and_a_settings_sheet() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "draft", "cursor": 0}},
			{"id": "ro", "k": "editor", "p": {"text": "shown", "readonly": true}},
		]}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
			{"id": "pf", "k": "prefs", "p": {
				"title": "Settings", "page": "a", "pages": [{"id": "a", "label": "A"}], "sections": [],
			}},
		]}],
	]));
	pane.sync();
	let focus = |id: &str| Output::Event(json!({"ev": "focus", "sf": "s1", "id": id}));
	let sheet = |pane: &Pane| {
		let pf = pane.el("pf").expect("prefs drawn");
		pane.app.ui.children(pf)[0]
	};
	// The sheet has the keys (no field focused): a click in the composer
	// asks for them, one in a read-only field never does, nor one in the
	// sheet itself.
	pane.click(pane.el("ed").expect("editor drawn"));
	pane.click(pane.el("ro").expect("read-only editor drawn"));
	pane.click(sheet(&pane));
	assert_eq!(pane.view.take(), [focus("ed")]);
	// The composer has them: a click in the sheet asks for them back.
	pane.frame(json!([["focus", "ed"]]));
	pane.sync();
	pane.click(sheet(&pane));
	assert_eq!(pane.view.take(), [focus("pf")]);
}

#[test]
fn a_settings_window_reveals_a_focused_section_below_its_pinned_heading() {
	let mut pane = Pane::new();
	pane.window_settings = true;
	// Room for the window's labeled page column (`.pf.sheet.wide`), whose
	// heading sticks.
	pane.app.ui.set_viewport(1200.0, 700.0, 1.0);
	let rows = |section: &str| -> Vec<Value> {
		(0..10)
			.map(|i| {
				json!({"id": format!("{section}.{i}"), "label": format!("{section} {i}"),
				"control": {"k": "switch", "on": false}})
			})
			.collect()
	};
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
		{"id": "pf", "k": "prefs", "p": {
			"title": "Settings", "page": "a", "lead": "What this page sets.",
			"pages": [{"id": "a", "label": "A"}, {"id": "b", "label": "B"}],
			"sections": [
				{"id": "one", "title": "One", "rows": rows("one")},
				{"id": "two", "title": "Two", "rows": rows("two")},
				{"id": "three", "title": "Three", "rows": rows("three")},
			],
			"focus": "one.0",
		}},
	]}]]));
	// The first fit makes the sheet a window; the next measures it wide.
	for _ in 0..3 {
		pane.sync();
	}
	// Its arrival plays out before the page is measured.
	pane.now += 1000.0;
	pane.sync();
	assert!(
		pane
			.app
			.ui
			.has_class(classed_under(&pane, "pf", "pf"), "wide"),
		"a wide window"
	);
	// omp's Tab + ↓: the section rail's focus on a section the page scrolls to
	// (not the last, whose reveal the scroll range would clamp).
	pane.frame(json!([["set", "pf", {"focus": "two"}]]));
	pane.sync();
	pane.now += 1000.0;
	pane.sync();
	let section = classed_under(&pane, "pf", "focus");
	assert_eq!(
		pane
			.app
			.ui
			.attr(section, "data-sec")
			.and_then(|v| v.text())
			.as_deref(),
		Some("two"),
		"the ring on the focused section"
	);
	// The heading sticks to the scroller's top.
	let (head, scroll, title) = (
		classed_under(&pane, "pf", "pf-head"),
		classed_under(&pane, "pf", "pf-scroll"),
		pane.child(section, "pf-sec-t"),
	);
	let head = pane.app.ui.rect(head).raw().h;
	let scroll = pane.app.ui.rect(scroll).raw();
	let title = pane.app.ui.rect(title).raw();
	assert!(
		title.y >= scroll.y + head - 0.5 && title.y + title.h <= scroll.y + scroll.h,
		"the focused section's title ({title:?}) shows in the scroller ({scroll:?}) below its \
		 pinned {head}px heading"
	);
}

#[test]
fn the_markdown_composer_hides_syntax_away_from_the_caret_and_keeps_every_byte() {
	let mut pane = Pane::new();
	pane.markdown = true;
	let text = "# Plan\nsay **hi**";
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": text, "cursor": 7}},
			]},
			{"id": "field", "k": "editor", "p": {"text": "**plain**", "cursor": 0}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	// The text of `id`'s elements with class `class`.
	let classed = |pane: &Pane, id: &str, class: &str| {
		let ui = &pane.app.ui;
		let mut out = String::new();
		let mut stack = vec![pane.el(id).expect("editor drawn")];
		while let Some(n) = stack.pop() {
			if ui.has_class(n, class) {
				out.push_str(&ui.text_content(n));
			} else {
				stack.extend(ui.children(n).iter().rev());
			}
		}
		out
	};
	// The caret starts the second line: the heading's `# ` and the
	// emphasis' `**`s hide.
	assert_eq!(classed(&pane, "ed", "md-hide"), "# ****");
	assert_eq!(classed(&pane, "ed", "md-b"), "hi");
	assert_eq!(classed(&pane, "ed", "md-h1"), "# Plan");
	// A heading raises the line height, without stretching the beam or pinning
	// it to the top.
	pane.frame(json!([["set", "ed", {"cursor": 4}]]));
	pane.sync();
	let host = pane
		.view
		.host_text(&mut pane.app.ui, true)
		.expect("composer");
	let heading = host.lines[0].rect;
	assert!(
		(host.caret.center().y - heading.center().y).abs() < 0.6,
		"{:?} on {heading:?}",
		host.caret
	);
	// The program moves the caret into the emphasis: its syntax shows.
	pane.frame(json!([["set", "ed", {"cursor": 17}]]));
	pane.sync();
	assert_eq!(classed(&pane, "ed", "md-hide"), "# ");
	assert_eq!(classed(&pane, "ed", "md-syn"), "****");
	// Native editing still maps every byte, hidden ones included.
	pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::SelectAll))
		.expect("select all applies");
	let copied = pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::Copy))
		.expect("copy applies over a selection");
	assert_eq!(copied.copy.as_ref().map(|c| c.text.as_str()), Some(text));
	// A field outside the composer keeps its text as typed.
	let field = pane.el("field").expect("field drawn");
	assert!(!pane.app.ui.has_class(field, "markdown"));
	assert_eq!(classed(&pane, "field", "md-hide"), "");
	// Plain text: every character as typed.
	pane.markdown = false;
	pane.sync();
	let ed = pane.el("ed").expect("editor drawn");
	assert!(!pane.app.ui.has_class(ed, "markdown"));
	assert_eq!(classed(&pane, "ed", "md-hide"), "");
	assert_eq!(pane.app.ui.text_content(ed), text);
}

#[test]
fn the_markdown_composer_renders_closed_double_dollar_math_and_reveals_on_caret() {
	let mut pane = Pane::new();
	pane.markdown = true;
	let count_class = |pane: &Pane, id: &str, class: &str| {
		let ui = &pane.app.ui;
		let mut count = 0;
		let mut stack = vec![pane.el(id).expect("editor drawn")];
		while let Some(n) = stack.pop() {
			if ui.has_class(n, class) {
				count += 1;
			}
			stack.extend(ui.children(n).iter().rev());
		}
		count
	};
	let classed = |pane: &Pane, id: &str, class: &str| {
		let ui = &pane.app.ui;
		let mut out = String::new();
		let mut stack = vec![pane.el(id).expect("editor drawn")];
		while let Some(n) = stack.pop() {
			if ui.has_class(n, class) {
				out.push_str(&ui.text_content(n));
			} else {
				stack.extend(ui.children(n).iter().rev());
			}
		}
		out
	};
	// Single `$` stays text.
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "and fix $O(n^2)$", "cursor": 16}},
			]},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	assert_eq!(count_class(&pane, "ed", "sf-ed-math"), 0);

	// Unclosed `$$` stays text.
	pane.frame(json!([["set", "ed", {"text": "and fix $$O(n^2)$", "cursor": 17}]]));
	pane.sync();
	assert_eq!(count_class(&pane, "ed", "sf-ed-math"), 0);

	// Closing `$$` immediately converts to rendered math while keeping every
	// byte for copy/editing.
	let closed = "and fix $$O(n^2)$$";
	pane.frame(json!([["set", "ed", {"text": closed, "cursor": 18}]]));
	pane.sync();
	assert_eq!(count_class(&pane, "ed", "sf-ed-math"), 1);
	assert_eq!(classed(&pane, "ed", "md-hide"), "$$O(n^2)$$");

	// Moving caret back into `$$O(n^2)$$` reveals the raw text.
	pane.frame(json!([["set", "ed", {"cursor": 17}]]));
	pane.sync();
	assert_eq!(count_class(&pane, "ed", "sf-ed-math"), 0);
	assert_eq!(classed(&pane, "ed", "md-syn"), "$$$$");

	// Moving caret back out renders it again, and SelectAll + Copy preserves raw
	// bytes.
	pane.frame(json!([["set", "ed", {"cursor": 0}]]));
	pane.sync();
	assert_eq!(count_class(&pane, "ed", "sf-ed-math"), 1);
	pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::SelectAll))
		.expect("select all applies");
	let copied = pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::Copy))
		.expect("copy applies");
	assert_eq!(copied.copy.as_ref().map(|c| c.text.as_str()), Some(closed));
}

#[test]
fn a_run_of_arrows_keeps_the_caret_x_across_a_short_row() {
	let mut pane = Pane::new();
	// A line soft-wrapping over several rows, its last one short; the caret
	// ends the longer line after it.
	let long = format!("{}end", "wrapping words ".repeat(27));
	let text =
		format!("one\n{long}\nand a last line that runs on well past the end of the row above");
	let n = text.encode_utf16().count();
	let long_at = 4..4 + long.len();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": text, "cursor": n}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let caret = |pane: &mut Pane| {
		let el = pane.view.caret(&pane.app.ui).expect("caret drawn");
		pane.app.ui.rect(el).raw()
	};
	// Tern answers the key with a caret move, which the program echoes.
	let press = |pane: &mut Pane, down: bool| {
		let op = EditOp::Command(if down {
			EditCommand::MoveDown { extend: false }
		} else {
			EditCommand::MoveUp { extend: false }
		});
		let edited = pane.view.edit(&mut pane.app.ui, op)?;
		let cursor = edited.event.expect("a caret move for the program")["cursor"]
			.as_u64()
			.expect("cursor") as usize;
		pane.frame(json!([["set", "ed", {"cursor": cursor}]]));
		pane.sync();
		Some(cursor)
	};
	let start = caret(&mut pane);
	let row = |from: f32, to: f32| ((from - to) / start.h).round();
	// ↑: the wrapped line's last drawn row, one row up, at its end.
	let at = press(&mut pane, false).expect("a row above");
	assert_eq!(at, 4 + long.len(), "the wrapped line's end");
	let one = caret(&mut pane);
	assert_eq!(row(start.y, one.y), 1.0, "one drawn row up");
	assert!(one.x < start.x - 10.0, "the row above is shorter");
	// ↑ again: a full row, back at the caret's x though the last row was short.
	let at = press(&mut pane, false).expect("a row above");
	assert!(long_at.contains(&at));
	let two = caret(&mut pane);
	assert_eq!(row(start.y, two.y), 2.0);
	assert!((two.x - start.x).abs() < 10.0, "x {} kept near {}", two.x, start.x);
	// ↓↓: back where it started.
	press(&mut pane, true).expect("a row below");
	assert_eq!(press(&mut pane, true), Some(n));
}

#[test]
fn a_blurred_window_steadies_the_caret_but_keeps_the_composer_open() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "n.ed", "k": "editor", "p": {"text": "", "cursor": 0, "maxLines": 8}},
		]},
	]}]]));
	pane.sync();
	let dock = pane
		.app
		.ui
		.ancestors(pane.el("n").expect("composer drawn"))
		.find(|&a| pane.app.ui.has_class(a, "sf-dock"))
		.expect("the dock region");
	assert!(!pane.app.ui.has_class(dock, "sf-blurred"));
	pane.window = false;
	pane.sync();
	assert!(pane.app.ui.has_class(dock, "sf-blurred"), "the caret holds steady");
	assert!(!pane.app.ui.has_class(dock, "sf-unfocused"), "the composer stays unfolded");
	pane.window = true;
	pane.sync();
	assert!(!pane.app.ui.has_class(dock, "sf-blurred"), "refocused, the caret blinks again");
}

#[test]
fn the_caption_rides_the_composer_and_follows_its_rebuild() {
	let mut pane = Pane::new();
	let composer = |id: &str| {
		json!({"id": id, "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": format!("{id}.line"), "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": format!("{id}.ed"), "k": "editor", "p": {"text": "", "cursor": 0, "maxLines": 8}},
			]},
			{"id": format!("{id}.bar"), "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": format!("{id}.usage"), "k": "text", "p": {"role": "omp.composer.usage", "text": "9% · $0.13"}},
			]},
		]})
	};
	// Nested under a wrapper column, as omp sends it.
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "g", "k": "col", "c": [composer("n")]},
	]}]]));
	pane.caption = "Ack path refactor".into();
	pane.focused = false;
	pane.sync();
	let caption = |pane: &Pane, id: &str| {
		let ui = &pane.app.ui;
		let bar = pane.el(&format!("{id}.bar")).expect("bar drawn");
		ui.children(bar)
			.iter()
			.copied()
			.find(|&c| ui.has_class(c, "sf-caption"))
	};
	let dock = pane
		.app
		.ui
		.ancestors(pane.el("n").expect("composer drawn"))
		.find(|&a| pane.app.ui.has_class(a, "sf-dock"))
		.expect("the dock region");
	let el = caption(&pane, "n").expect("the caption sits in the composer's bar");
	assert_eq!(pane.app.ui.text_content(el), "Ack path refactor");
	assert!(pane.app.ui.has_class(dock, "sf-unfocused"));
	// New unfocused rows show folded from their first frame: nothing ever
	// showed them open. Their open height is kept for the unfold.
	let line = pane.el("n.line").expect("line drawn");
	assert_eq!(pane.app.ui.box_size(line).h, 0.0, "the line shows folded");
	// Focus back: the element stays (CSS hides it); the name follows OSC 2.
	pane.focused = true;
	pane.caption = "Budget".into();
	pane.sync();
	assert_eq!(pane.app.ui.text_content(el), "Budget");
	assert!(!pane.app.ui.has_class(dock, "sf-unfocused"));
	// Unfolded: the cap lifts once the motion lands, so the line grows with its
	// text again.
	pane.now += 400.0;
	pane.app.ui.update(pane.now);
	pane.sync();
	let back = pane.app.ui.box_size(line).h;
	assert!(back > 0.0, "the line is back");
	pane.frame(json!([["set", "n.ed", {"text": "one\ntwo\nthree", "cursor": 13}]]));
	pane.sync();
	assert!(pane.app.ui.box_size(line).h > back, "three lines are taller than the cap");
	// omp rebuilds its composer under a new id: the caption moves with it,
	// and a program-driven redraw of the bar leaves it in place.
	pane.frame(json!([["del", "n"], ["add", "n2", "g", null, composer("n2")]]));
	pane.sync();
	assert!(pane.el("n").is_none());
	let el = caption(&pane, "n2").expect("the caption follows the new composer");
	pane.frame(json!([["set", "n2.usage", {"text": "10% · $0.14"}]]));
	pane.sync();
	assert_eq!(caption(&pane, "n2"), Some(el));
	// No caption: nothing left behind.
	pane.caption.clear();
	pane.sync();
	assert!(caption(&pane, "n2").is_none());
	assert!(!pane.app.ui.contains(el));
}

#[test]
fn a_long_caption_ends_before_a_wide_usage() {
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(400.0, 600.0, 1.0);
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "n.bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": "n.extras", "k": "status", "p": {"role": "omp.composer.extras", "transparent": true, "grow": 1}},
				{"id": "n.usage", "k": "text", "p": {
					"role": "omp.composer.usage", "text": "$147.38 (+64.43) ★ 134 · 71% of 1M", "wrap": "none",
				}},
			]},
		]},
	]}]]));
	pane.caption = "CUDA: Optimize CUDA kernel for fused MoE decode".into();
	pane.focused = false;
	pane.sync();
	let bar = pane.el("n.bar").expect("bar drawn");
	let usage = pane.el("n.usage").expect("usage drawn");
	let ui = &mut pane.app.ui;
	let caption = ui
		.children(bar)
		.iter()
		.copied()
		.find(|&c| ui.has_class(c, "sf-caption"))
		.expect("the caption sits in the bar");
	let cap = ui.rect(caption).raw();
	let usage = ui.rect(usage).raw();
	assert!(
		usage.w > ui.rect(bar).raw().w * 0.4,
		"the usage ({usage:?}) is wider than the default room"
	);
	assert!(cap.w > 0.0, "the caption ({cap:?}) keeps room");
	assert!(
		cap.x + cap.w <= usage.x + 0.5,
		"the caption ({cap:?}) ends before the usage ({usage:?})"
	);
}

#[test]
fn a_folding_composer_closes_its_bar_up_to_the_end_where_send_stood() {
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(400.0, 600.0, 1.0);
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "n.line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": "n.ed", "k": "editor", "p": {"text": "", "cursor": 0, "maxLines": 8}},
			]},
			{"id": "n.bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": "n.extras", "k": "status", "p": {"role": "omp.composer.extras", "transparent": true, "grow": 1}},
				{"id": "n.usage", "k": "text", "p": {"role": "omp.composer.usage", "text": "$0.13", "wrap": "none"}},
				{"id": "send", "k": "kbd", "p": {"role": "omp.composer.send", "keys": ["enter"]}},
			]},
		]},
	]}]]));
	pane.caption =
		"CUDA: Optimize CUDA kernel for fused MoE decode and the rest of the session".into();
	pane.sync();
	let bar = pane.el("n.bar").expect("bar drawn");
	let usage = pane.el("n.usage").expect("usage drawn");
	let open = pane.app.ui.rect(usage).raw();
	pane.focused = false;
	pane.sync();
	pane.pass(400.0);
	pane.pass(100.0);
	let ui = &mut pane.app.ui;
	let caption = ui
		.children(bar)
		.iter()
		.copied()
		.find(|&c| ui.has_class(c, "sf-caption"))
		.expect("the caption sits in the bar");
	let end = ui.rect(bar).raw();
	let folded = ui.rect(usage).raw();
	let cap = ui.rect(caption).raw();
	assert!(folded.x > open.x + 10.0, "the usage ({folded:?}) left the send slot ({open:?})");
	assert!(
		(folded.x + folded.w - (end.x + end.w)).abs() <= 0.5,
		"the usage ({folded:?}) ends at the bar's end ({end:?})"
	);
	assert!(
		(cap.x + cap.w - folded.x).abs() <= 0.5,
		"the caption ({cap:?}) runs up to the usage ({folded:?})"
	);
}

#[test]
fn an_unfocused_composer_folds_unless_the_host_keeps_it_open() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "n.line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": "n.ed", "k": "editor", "p": {"text": "draft", "cursor": 5, "maxLines": 8}},
			]},
			{"id": "n.bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": "n.usage", "k": "text", "p": {"role": "omp.composer.usage", "text": "9%"}},
			]},
		]},
	]}]]));
	pane.sync();
	let dock = pane
		.app
		.ui
		.ancestors(pane.el("n").expect("composer drawn"))
		.find(|&a| pane.app.ui.has_class(a, "sf-dock"))
		.expect("the dock region");
	let line = pane.el("n.line").expect("line drawn");
	let open = pane.app.ui.box_size(line).h;
	assert!(open > 0.0);
	// Kept open: unfocused, the composer keeps its height; the caret still
	// holds steady.
	pane.fold = false;
	pane.focused = false;
	pane.sync();
	pane.now += 400.0;
	pane.app.ui.update(pane.now);
	pane.sync();
	assert!(pane.app.ui.has_class(dock, "sf-unfocused"));
	assert!(!pane.app.ui.has_class(dock, "sf-folded"));
	assert_eq!(pane.app.ui.box_size(line).h, open, "the line stays open");
	// The default: turning folding back on folds the unfocused composer.
	pane.fold = true;
	pane.sync();
	pane.now += 400.0;
	pane.app.ui.update(pane.now);
	assert!(pane.app.ui.has_class(dock, "sf-folded"));
	assert_eq!(pane.app.ui.box_size(line).h, 0.0, "the line folds to nothing");
	// And keeping it open again unfolds it while still unfocused.
	pane.fold = false;
	pane.sync();
	pane.now += 400.0;
	pane.app.ui.update(pane.now);
	pane.sync();
	assert!(!pane.app.ui.has_class(dock, "sf-folded"));
	assert!(pane.app.ui.box_size(line).h > 0.0, "the line is back");
}

/// A dock with omp's composer: `line` over a bar holding the usage.
fn composer_dock(line: &Value) -> Value {
	json!(["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			line,
			{"id": "n.bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": "n.usage", "k": "text", "p": {"role": "omp.composer.usage", "text": "9%"}},
			]},
		]},
	]}])
}

// Regression: a stream drawn without typing (out of sight, Reduce Motion)
// showed a closing fence still arriving as one more code line, which went
// away once the fence's last backtick came.
#[test]
fn a_stream_drawn_out_of_sight_leaves_out_a_fence_still_arriving() {
	let mut pane = Pane::new();
	pane.unseen = true;
	pane.main(&[
		json!({"id": "a", "k": "md", "p": {"text": "```rust\nfn main() {}\n``", "stream": true}}),
	]);
	let el = pane.el("a").expect("reply drawn");
	let text = pane.app.ui.text_content(el);
	assert!(text.contains("fn main() {}"), "{text}");
	assert!(!text.contains("``"), "no half fence line: {text}");
}

// Regression: a pane shown again after its tab was out of sight rearranged
// in sight. A folded composer row omp drew again meanwhile showed open and
// shut over 320ms, pulling the transcript down with it, and a reply that
// arrived meanwhile played its arrival.
#[test]
fn a_pane_shown_again_shows_what_arrived_meanwhile_settled() {
	let mut pane = Pane::new();
	let line = json!({"id": "n.line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
		{"id": "n.ed", "k": "editor", "p": {"text": "draft", "cursor": 5, "maxLines": 8}},
	]});
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "a", "k": "md", "p": {"text": "First answer."}},
		]}],
		composer_dock(&line),
	]));
	pane.focused = false;
	pane.sync();
	pane.pass(400.0);
	let row = pane.el("n.line").expect("line drawn");
	assert_eq!(pane.app.ui.box_size(row).h, 0.0, "unfocused, the line is folded");
	pane.away(true);
	pane.frame(json!([
		["del", "n.line"],
		["add", "n.line", "n", "n.bar", line],
		["add", "b", "main", null, {"id": "b", "k": "md", "p": {"text": "Second answer."}}],
	]));
	pane.away(false);
	pane.sync();
	let row = pane.el("n.line").expect("line drawn again");
	pane.now += 16.0;
	pane.app.ui.update(pane.now);
	assert_eq!(pane.app.ui.box_size(row).h, 0.0, "the line shows folded, not folding");
	let reply = pane.el("b").expect("reply drawn");
	assert!(
		pane.app.ui.has_class(reply, "sf-back"),
		"the reply that arrived out of sight shows as arrived"
	);
}

// Regression: a composer whose pane gained or lost its tab's keys while the
// tab was out of sight opened or folded in sight once the tab showed.
#[test]
fn a_composer_shows_its_new_fold_at_once_when_its_pane_returns_then_moves_in_sight() {
	let mut pane = Pane::new();
	let line = json!({"id": "n.line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
		{"id": "n.ed", "k": "editor", "p": {"text": "draft", "cursor": 5, "maxLines": 8}},
	]});
	pane.frame(json!([composer_dock(&line)]));
	pane.sync();
	pane.pass(400.0);
	let row = pane.el("n.line").expect("line drawn");
	let open = pane.app.ui.box_size(row).h;
	assert!(open > 0.0);
	pane.away(true);
	pane.focused = false;
	pane.away(false);
	pane.sync();
	assert_eq!(pane.app.ui.box_size(row).h, 0.0, "it returns folded");
	pane.pass(400.0);
	pane.away(true);
	pane.focused = true;
	pane.away(false);
	pane.sync();
	assert_eq!(pane.app.ui.box_size(row).h, open, "it returns open");
	// The catch-up was that frame's alone: in sight, the fold moves again.
	pane.pass(16.0);
	pane.focused = false;
	pane.pass(16.0);
	pane.now += 60.0;
	pane.app.ui.update(pane.now);
	let h = pane.app.ui.box_size(row).h;
	assert!(h > 0.0 && h < open, "folding in sight moves ({h} of {open})");
}

#[test]
fn a_program_folds_its_composer_while_its_keys_are_elsewhere() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "n.line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": "n.ed", "k": "editor", "p": {"text": "", "cursor": 0, "maxLines": 8}},
			]},
			{"id": "n.bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": "n.usage", "k": "text", "p": {"role": "omp.composer.usage", "text": "9%"}},
			]},
		]},
	]}]]));
	pane.caption = "omp".into();
	pane.sync();
	let dock = pane
		.app
		.ui
		.ancestors(pane.el("n").expect("composer drawn"))
		.find(|&a| pane.app.ui.has_class(a, "sf-dock"))
		.expect("the dock region");
	let line = pane.el("n.line").expect("line drawn");
	assert!(pane.app.ui.box_size(line).h > 0.0);
	// The pane keeps the keys, and even with the host keeping unfocused
	// composers open, the program's `folded` folds it.
	pane.fold = false;
	pane.frame(json!([["set", "n", {"folded": true}]]));
	pane.sync();
	pane.now += 400.0;
	pane.app.ui.update(pane.now);
	assert!(!pane.app.ui.has_class(dock, "sf-unfocused"));
	assert!(pane.app.ui.has_class(dock, "sf-folded"));
	assert_eq!(pane.app.ui.box_size(line).h, 0.0, "the line folds to nothing");
	// A click on the folded row asks the program for the keys in its editor.
	let bar = pane.el("n.bar").expect("bar drawn");
	let caption = pane
		.app
		.ui
		.children(bar)
		.iter()
		.copied()
		.find(|&c| pane.app.ui.has_class(c, "sf-caption"))
		.expect("the caption stands in the folded bar");
	pane.view.take();
	pane.click(caption);
	assert_eq!(pane.view.take(), [Output::Event(json!({"ev": "focus", "sf": "s1", "id": "n.ed"}))]);
	// Cleared, it opens again.
	pane.frame(json!([["set", "n", {"folded": false}]]));
	pane.sync();
	pane.now += 400.0;
	pane.app.ui.update(pane.now);
	pane.sync();
	assert!(!pane.app.ui.has_class(dock, "sf-folded"));
	assert!(pane.app.ui.box_size(line).h > 0.0, "the line is back");
}

#[test]
fn spine_lays_a_bare_docked_composer_on_the_paper_omps_column_gets() {
	// omp docks its editor in a column (a question stands over it on the same
	// paper); Hermes docks it bare. Both draw the draft and the bar inset on
	// the paper, never on the pane's edge.
	let editor = json!({"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
		{"id": "n.line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
			{"id": "n.ed", "k": "editor", "p": {"text": "draft", "cursor": 5, "maxLines": 8}},
		]},
		{"id": "n.bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
			{"id": "n.usage", "k": "text", "p": {"role": "omp.composer.usage", "text": "$0.13"}},
		]},
	]});
	let place = |docked: Value| {
		let mut pane = Pane::new();
		pane.chat = Chat::Spine;
		pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [docked]}]]));
		pane.sync();
		["n.ed", "n.usage"].map(|id| {
			let r = pane.app.ui.rect(pane.el(id).expect("drawn")).raw();
			(r.x, r.y, r.w)
		})
	};
	let wrapped = place(json!({"id": "col", "k": "col", "c": [editor.clone()]}));
	let [(x, ..), _] = wrapped;
	assert!(x >= 16.0, "the draft sits inset on the paper ({x}px in)");
	assert_eq!(place(editor), wrapped, "a bare editor is its own paper");
}

#[test]
fn slash_completion_caps_the_viewport_at_whole_suggestions() {
	let mut pane = chat_pane();
	pane.app.ui.set_viewport(1280.0, 800.0, 2.0);
	let items: Vec<_> = (0..12)
		.map(
			|i| json!({"id": format!("cmd{i}"), "k": "item", "p": {"label": format!("command {i}")}}),
		)
		.collect();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "/", "cursor": 1}}
		]}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "ac", "layer", null, {"id": "ac", "k": "overlay",
			"p": {"anchor": {"caret": "ed"}, "role": "omp.autocomplete"},
			"c": [{"id": "list", "k": "list", "p": {"max": {"lines": 8}}, "c": items}]}],
		["focus", "ed"],
	]));
	pane.sync();
	let ui = &pane.app.ui;
	let viewport = ui.query_all(".sf-list-scroll.max").unwrap()[0];
	let row = ui.query_all(".sf-item").unwrap()[0];
	let height = ui.box_size(row).h;
	assert!(height > 0.0);
	assert_eq!(ui.box_size(viewport).h, height * 8.0);
}

#[test]
fn a_completion_waits_out_its_pane_or_window_unfocus() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "@lib", "cursor": 4}},
			]},
		]}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "ac", "layer", null, {"id": "ac", "k": "overlay",
			"p": {"anchor": {"caret": "ed"}, "role": "omp.autocomplete"},
			"c": [{"id": "ac.t", "k": "text", "p": {"text": "libfreeform/"}}]}],
		["focus", "ed"],
	]));
	pane.sync();
	let shown = |pane: &Pane| {
		let ui = &pane.app.ui;
		let ac = pane.el("ac").expect("overlay drawn");
		let card = ui
			.children(ac)
			.iter()
			.copied()
			.find(|&c| ui.has_class(c, "sf-ov-card"))
			.expect("the card");
		ui.node(card)
			.style()
			.computed
			.is(Property::Visibility, Keyword::Visible)
	};
	assert!(shown(&pane), "typed in, the list shows at the caret");
	// Whether or not the composer folds, an unfocused pane's list hides.
	for fold in [true, false] {
		pane.fold = fold;
		pane.focused = false;
		pane.sync();
		assert!(!shown(&pane), "unfocused (fold {fold}), the list hides");
		pane.focused = true;
		pane.sync();
		assert!(shown(&pane), "focused again (fold {fold}), the list is back");
	}
	// Another app in front: the composer stays open, the list hides.
	pane.window = false;
	pane.sync();
	assert!(!shown(&pane), "the window blurred, the list hides");
	pane.window = true;
	pane.sync();
	assert!(shown(&pane), "the window back in front, the list is back");
}

#[test]
fn the_composer_bar_names_the_place_before_omps_facts() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": ""}},
			]},
			{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": "model", "k": "text", "p": {"role": "omp.composer.model", "text": "opus"}},
				{"id": "extras", "k": "status", "p": {"role": "omp.composer.extras"}},
				{"id": "usage", "k": "text", "p": {"role": "omp.composer.usage", "text": "$0.13"}},
			]},
		]},
	]}]]));
	pane.sync();
	let place = |pane: &Pane| {
		let ui = &pane.app.ui;
		let bar = pane.el("bar").expect("bar drawn");
		let kids = ui.children(bar);
		kids
			.iter()
			.position(|&c| ui.has_class(c, "sf-place"))
			.map(|i| (kids[i], kids.get(i + 1).copied()))
	};
	assert!(place(&pane).is_none(), "no place, no chip");
	pane.place = ("stencil/crates".into(), "/work/stencil/crates".into());
	pane.sync();
	let (el, next) = place(&pane).expect("the chip sits in the bar");
	assert_eq!(next, pane.el("extras"), "before omp's facts");
	let ui = &pane.app.ui;
	let part = |class: &str| {
		ui.children(el)
			.iter()
			.find(|&&n| ui.has_class(n, class))
			.map(|&n| ui.text_content(n))
	};
	assert_eq!(part("sf-place-dir").as_deref(), Some("stencil"));
	assert_eq!(part("sf-place-leaf").as_deref(), Some("crates"));
	assert_eq!(ui.text_content(el), "stencil/crates", "the parts read as the path");
	let title = ui.node(el).attr("title".into()).and_then(|v| v.text());
	assert_eq!(title.as_deref(), Some("/work/stencil/crates"), "the whole path in its tooltip");
	pane.click(el);
	assert_eq!(pane.view.take(), [Output::MoveSession], "a click asks to move the session");
	assert_eq!(
		pane.view.move_session("/work/elsewhere"),
		Some(json!({
			"ev": "action", "sf": "s1", "id": "n", "act": "session.move", "value": "/work/elsewhere",
		})),
		"the host's pick reaches omp as the composer's session.move"
	);
	// A redraw of the bar keeps it in place; a new place redraws it.
	pane.frame(json!([["set", "usage", {"text": "$0.14"}]]));
	pane.place = ("~".into(), "~".into());
	pane.sync();
	let (same, _) = place(&pane).expect("still there");
	assert_eq!(same, el);
	assert_eq!(pane.app.ui.text_content(el), "~");
	pane.place.0.clear();
	pane.sync();
	assert!(place(&pane).is_none(), "gone with the place");
}

#[test]
fn the_composer_bar_tags_the_profile_and_opens_the_pull_request() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": ""}},
			]},
			{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": "model", "k": "text", "p": {"role": "omp.composer.model", "text": "opus"}},
				{"id": "extras", "k": "status", "p": {"role": "omp.composer.extras"}},
			]},
		]},
	]}]]));
	pane.place = ("stencil".into(), "/work/stencil".into());
	pane.sync();
	let tags = |pane: &Pane| {
		let ui = &pane.app.ui;
		let kids = ui.children(pane.el("bar").expect("bar drawn"));
		kids
			.iter()
			.position(|&c| ui.has_class(c, "sf-tags"))
			.map(|i| (kids[i], kids[i - 1]))
	};
	assert!(tags(&pane).is_none(), "the default profile and no pull request: no chip");
	pane.tags = ("work".into(), Some((4821, "https://github.com/o/r/pull/4821".into())));
	pane.sync();
	let (el, before) = tags(&pane).expect("the tags sit in the bar");
	assert!(pane.app.ui.has_class(before, "sf-place"), "right after the place");
	assert_eq!(pane.app.ui.text_content(el), "work#4821");
	let pull = pane
		.app
		.ui
		.children(el)
		.iter()
		.copied()
		.find(|&c| pane.app.ui.has_class(c, "sf-pull"))
		.expect("the pull request");
	pane.click(pull);
	assert_eq!(pane.view.take(), [Output::Open {
		target: "https://github.com/o/r/pull/4821".into(),
		mods:   Modifiers::default(),
	}]);
	pane.tags = (String::new(), None);
	pane.sync();
	assert!(tags(&pane).is_none(), "gone with the tags");
}

#[test]
fn the_composer_bar_shows_the_checkout_and_reviews_it() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": ""}},
			]},
			{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": "extras", "k": "status", "p": {"role": "omp.composer.extras"}},
			]},
		]},
	]}]]));
	let chip = |pane: &Pane| {
		let ui = &pane.app.ui;
		let tags = ui
			.children(pane.el("bar").expect("bar drawn"))
			.iter()
			.copied()
			.find(|&c| ui.has_class(c, "sf-tags"))?;
		ui.children(tags)
			.iter()
			.copied()
			.find(|&c| ui.has_class(c, "sf-git"))
	};
	let part = |pane: &Pane, class: &str| -> Option<NodeId> {
		let el = chip(pane)?;
		pane
			.app
			.ui
			.children(el)
			.iter()
			.copied()
			.find(|&c| pane.app.ui.has_class(c, class))
	};
	pane.sync();
	assert!(chip(&pane).is_none(), "no checkout: no chip");
	pane.git = Some(Checkout {
		branch: Some("feat/x".into()),
		commit: Some("0123456789abcdef".into()),
		upstream: Some("origin/feat/x".into()),
		ahead: 2,
		staged: 2,
		modified: 3,
		..Checkout::default()
	});
	pane.sync();
	let el = chip(&pane).expect("the checkout chip");
	let br = part(&pane, "sf-git-br").expect("the branch span");
	assert_eq!(pane.app.ui.text_content(br), "feat/x");
	let text = |class: &str| part(&pane, class).map(|c| pane.app.ui.text_content(c));
	assert_eq!(text("mod").as_deref(), Some("3"), "the modified count");
	assert_eq!(text("stg").as_deref(), Some("2"), "the staged count");
	assert_eq!(text("up").as_deref(), Some("2"), "ahead of the upstream");
	let title = pane
		.app
		.ui
		.node(el)
		.attr("title".into())
		.and_then(|v| v.text());
	assert_eq!(
		title.as_deref(),
		Some("feat/x · 3 modified, 2 staged · 2 ahead of origin/feat/x"),
		"the whole story in the tooltip"
	);
	pane.click(el);
	assert_eq!(pane.view.take(), [Output::ReviewChanges], "a click reviews the changes");
	pane.git = None;
	pane.sync();
	assert!(chip(&pane).is_none(), "gone with the checkout");
}
/// A bar naming its host chips (`hostChips`, omp's Composer Bar setting)
/// keeps only those: the folder, the checkout and the pull request each go
/// when it leaves them out, and come back when it lists them again.
#[test]
fn the_composer_bar_shows_only_the_host_chips_it_takes() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": ""}},
			]},
			{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar", "hostChips": ["git"]}, "c": [
				{"id": "extras", "k": "status", "p": {"role": "omp.composer.extras"}},
			]},
		]},
	]}]]));
	pane.place = ("stencil".into(), "/work/stencil".into());
	pane.tags = (String::new(), Some((4821, "https://github.com/o/r/pull/4821".into())));
	pane.git = Some(Checkout { branch: Some("main".into()), ..Checkout::default() });
	pane.sync();
	let shown = |pane: &Pane| {
		let ui = &pane.app.ui;
		let bar = pane.el("bar").expect("bar drawn");
		let has = |class: &str| {
			ui.children(bar).iter().any(|&c| {
				ui.has_class(c, class) || ui.children(c).iter().any(|&k| ui.has_class(k, class))
			})
		};
		[has("sf-place"), has("sf-git"), has("sf-pull")]
	};
	assert_eq!(shown(&pane), [false, true, false], "only the branch");
	pane.frame(json!([["set", "bar", {"hostChips": []}]]));
	pane.sync();
	assert_eq!(shown(&pane), [false, false, false], "none");
	pane.frame(json!([["set", "bar", {"hostChips": null}]]));
	pane.sync();
	assert_eq!(shown(&pane), [true, true, true], "a bar naming none takes them all");
}

#[test]
fn a_hibernated_composer_shows_its_last_generation_rate_on_first_paint() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": "rate", "k": "rate", "p": {"role": "omp.composer.rate", "value": 29.4, "unit": "tok/s"}},
			]},
		]},
	]}]]));
	assert!(pane.screen.hibernate_live_surfaces());
	pane.sync();

	let ui = &pane.app.ui;
	let rate = pane.el("rate").expect("the last generation rate");
	assert!(pane.shown(rate));
	assert_eq!(ui.node(rate).style().computed.number(Property::Opacity), Some(1.0));
}

#[test]
fn a_narrow_composer_bar_drops_whole_items_in_order() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": ""}},
			]},
			{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": "model", "k": "row", "p": {"role": "omp.composer.model", "actions": {"click": "status.model"}}, "c": [
					{"id": "model.i", "k": "icon", "p": {"name": "model"}},
					{"id": "model.t", "k": "text", "p": {"text": "Opus 5.5", "wrap": "none"}},
					{"id": "model.c", "k": "icon", "p": {"name": "chev"}},
				]},
				{"id": "effort", "k": "row", "p": {"role": "omp.composer.effort", "actions": {"click": "thinking.cycle"}}, "c": [
					{"id": "effort.m", "k": "effort", "p": {"level": "high"}},
					{"id": "effort.t", "k": "text", "p": {"text": "high", "wrap": "none"}},
				]},
				{"id": "rate", "k": "rate", "p": {"role": "omp.composer.rate", "value": 29.4, "unit": "tok/s"}},
				{"id": "extras", "k": "status", "p": {"role": "omp.composer.extras", "transparent": true, "grow": 1}, "c": [
					{"id": "fact", "k": "seg", "p": {"spans": [{"t": "87% cached"}]}},
				]},
				{"id": "usage", "k": "text", "p": {"role": "omp.composer.usage", "text": "$165.51 (+44.42)", "wrap": "none"}},
				{"id": "send", "k": "kbd", "p": {"role": "omp.composer.send", "keys": ["enter"]}},
			]},
		]},
	]}]]));
	pane.place = ("work/stencil".into(), "/work/stencil".into());
	let glyph = |pane: &Pane| {
		let ui = &pane.app.ui;
		let model = pane.el("model").expect("model drawn");
		ui.children(model)
			.iter()
			.copied()
			.find(|&c| ui.has_class(c, "sf-effort") && !ui.has_class(c, "sf-cut"))
	};
	// How many of folder · tok/s · effort · usage · facts are gone at `width`.
	let cut = |pane: &mut Pane, width: f32| -> usize {
		pane.app.ui.set_viewport(width, 600.0, 1.0);
		pane.sync();
		let ui = &pane.app.ui;
		let bar = pane.el("bar").expect("bar drawn");
		let place = ui
			.children(bar)
			.iter()
			.copied()
			.find(|&c| ui.has_class(c, "sf-place"));
		let items = [place, pane.el("rate"), pane.el("effort"), pane.el("usage"), pane.el("extras")];
		let gone = items.map(|el| ui.has_class(el.expect("item drawn"), "sf-cut"));
		let n = gone.iter().take_while(|&&g| g).count();
		assert!(gone[n..].iter().all(|&g| !g), "{width}px: items go in order: {gone:?}");
		let send = pane.el("send").expect("send drawn");
		let (b, send) = (pane.app.ui.rect(bar).raw(), pane.app.ui.rect(send).raw());
		assert!(send.x + send.w <= b.x + b.w + 0.5, "{width}px: send stays in the bar");
		assert_eq!(glyph(pane).is_some(), n >= 3, "{width}px: the level leads the model chip");
		n
	};
	let widths: Vec<f32> = (0..=30).map(|i| 800.0 - 20.0 * i as f32).collect();
	let gone: Vec<usize> = widths.iter().map(|&w| cut(&mut pane, w)).collect();
	assert_eq!(gone.first(), Some(&0), "room for everything");
	assert_eq!(gone.last(), Some(&5), "only the model and send are left");
	assert!(gone.is_sorted(), "narrower never brings an item back: {gone:?}");
	// The level in the model chip still cycles; the rest of the chip opens the
	// picker.
	pane.view.take();
	pane.click(glyph(&pane).expect("merged glyph"));
	pane.sync();
	let out = pane.view.take();
	assert_eq!(out, [Output::Event(
		json!({"ev": "action", "id": "effort", "act": "thinking.cycle", "sf": "s1"})
	)]);
	assert_eq!(cut(&mut pane, 800.0), 0, "widening brings everything back");
}

#[test]
fn a_narrow_composer_bar_drops_facts_before_the_folder_and_the_cost() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": ""}},
			]},
			{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": "model", "k": "row", "p": {"role": "omp.composer.model"}, "c": [
					{"id": "model.t", "k": "text", "p": {"text": "GPT-6.1 Terra", "wrap": "none"}},
				]},
				{"id": "extras", "k": "status", "p": {"role": "omp.composer.extras", "transparent": true, "grow": 1}, "c": [
					{"id": "quota", "k": "seg", "p": {"priority": 4, "spans": [{"t": "5h 42% · 7d 18%"}]}},
					{"id": "cache", "k": "seg", "p": {"priority": 3, "spans": [{"t": "87% cached"}]}},
					{"id": "tokens", "k": "seg", "p": {"priority": 2, "spans": [{"t": "↑12.4M ↓380K"}]}},
					{"id": "time", "k": "seg", "p": {"priority": 1, "spans": [{"t": "1h 12m"}]}},
				]},
				{"id": "usage", "k": "text", "p": {"role": "omp.composer.usage", "text": "$12.34", "wrap": "none"}},
				{"id": "send", "k": "kbd", "p": {"role": "omp.composer.send", "keys": ["enter"]}},
			]},
		]},
	]}]]));
	pane.place = ("work/stencil".into(), "/work/stencil".into());
	// At `width`: whether the folder and the cost show, and how many facts.
	let at = |pane: &mut Pane, width: f32| -> (bool, bool, usize) {
		pane.app.ui.set_viewport(width, 600.0, 1.0);
		pane.sync();
		let bar = pane.el("bar").expect("bar drawn");
		let ui = &mut pane.app.ui;
		let place = ui
			.children(bar)
			.iter()
			.copied()
			.find(|&c| ui.has_class(c, "sf-place"))
			.expect("folder drawn");
		let folder = !ui.has_class(place, "sf-cut");
		if folder {
			let leaf = ui
				.children(place)
				.iter()
				.copied()
				.find(|&c| ui.has_class(c, "sf-place-leaf"))
				.expect("last directory drawn");
			let (leaf, place) = (ui.rect(leaf).raw(), ui.rect(place).raw());
			assert!(
				leaf.x + leaf.w <= place.x + place.w + 0.5,
				"{width}px: the last directory shows whole"
			);
		}
		let ui = &pane.app.ui;
		let cost = !ui.has_class(pane.el("usage").expect("usage drawn"), "sf-cut");
		let facts = if ui.has_class(pane.el("extras").expect("extras drawn"), "sf-cut") {
			0
		} else {
			["quota", "cache", "tokens", "time"]
				.into_iter()
				.filter(|id| !ui.has_class(pane.el(id).expect("fact drawn"), "sf-drop"))
				.count()
		};
		(folder, cost, facts)
	};
	let seen: Vec<(f32, (bool, bool, usize))> = (0..=60)
		.map(|i| 800.0 - 10.0 * i as f32)
		.map(|w| (w, at(&mut pane, w)))
		.collect();
	assert!(
		seen
			.iter()
			.any(|&(_, (folder, cost, facts))| folder && cost && (1..4).contains(&facts)),
		"short of room for every fact, the low ones drop while the folder and the cost stay: \
		 {seen:?}"
	);
}

#[test]
fn a_working_sessions_bar_keeps_its_cut_folder_out_of_layout() {
	// A turn changes what the bar says many times (tok/s, the cost, the
	// checkout's counts, the draft its caption previews). None of it lays the
	// folder that gave way out again: measuring the row would, for a frame
	// the host can end on and paint.
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "", "cursor": 0}},
			]},
			{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": "model", "k": "row", "p": {"role": "omp.composer.model"}, "c": [
					{"id": "model.t", "k": "text", "p": {"text": "GPT-6.3 Astra", "wrap": "none"}},
				]},
				{"id": "rate", "k": "rate", "p": {"role": "omp.composer.rate", "value": 39.4, "unit": "tok/s"}},
				{"id": "extras", "k": "status", "p": {"role": "omp.composer.extras", "transparent": true, "grow": 1}},
				{"id": "usage", "k": "text", "p": {"role": "omp.composer.usage", "text": "$141.41 (+105.52)", "wrap": "none"}},
				{"id": "send", "k": "kbd", "p": {"role": "omp.composer.send", "keys": ["enter"]}},
			]},
		]},
	]}]]));
	pane.place = ("work/tern-x2ui".into(), "/work/tern-x2ui".into());
	let git =
		Checkout { branch: Some("main".into()), ahead: 55, modified: 65, ..Checkout::default() };
	pane.git = Some(git.clone());
	let folder = |pane: &Pane| {
		let ui = &pane.app.ui;
		ui.children(pane.el("bar").expect("bar drawn"))
			.iter()
			.copied()
			.find(|&c| ui.has_class(c, "sf-place"))
			.expect("folder drawn")
	};
	let cut = |pane: &Pane| pane.app.ui.has_class(folder(pane), "sf-cut");
	let width = (300..=800)
		.step_by(20)
		.map(|w| w as f32)
		.find(|&w| {
			pane.app.ui.set_viewport(w, 600.0, 1.0);
			for _ in 0..3 {
				pane.sync();
			}
			!cut(&pane)
		})
		.expect("room for the folder");
	pane.app.ui.set_viewport(width - 20.0, 600.0, 1.0);
	for _ in 0..3 {
		pane.sync();
	}
	assert!(cut(&pane), "{}px: the folder gave way", width - 20.0);
	// Every layout from here on: whether the folder has a box in it.
	fn watch(ui: &mut Document, el: NodeId, laid: Rc<Cell<u32>>) {
		ui.after_layout(el, move |ui| {
			if ui.node(el).layout().has_box {
				laid.update(|n| n + 1);
			}
			watch(ui, el, laid);
		});
	}
	let laid = Rc::new(Cell::new(0));
	let el = folder(&pane);
	watch(&mut pane.app.ui, el, Rc::clone(&laid));
	for i in 0..6 {
		pane.frame(json!([
			["set", "rate", {"value": 39.4 + f64::from(i)}],
			["set", "usage", {"text": format!("$141.{} (+105.52)", 41 + i)}],
			["set", "ed", {"text": format!("rebase o{}", "n".repeat(i as usize)), "cursor": 8 + i}],
		]));
		pane.git = Some(Checkout { modified: 65 + i, ..git.clone() });
		pane.sync();
		assert_eq!(laid.get(), 0, "frame {i}: the folder never laid out");
		assert!(cut(&pane), "frame {i}: the folder stays cut");
	}
	// Room for it, once there is, brings it back.
	pane.app.ui.set_viewport(width, 600.0, 1.0);
	for _ in 0..3 {
		pane.sync();
	}
	assert!(!cut(&pane), "{width}px: the folder is back");
}

#[test]
fn ticking_facts_keep_the_bars_fit() {
	// omp's clock says something new every second, as its counters do
	// through a turn. Measuring the row again for each laid every item out
	// at its natural width, past the composer's edge, for frames the host
	// ended on and painted: the bar flashed once a second.
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": ""}},
			]},
			{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar", "hostChips": []}, "c": [
				{"id": "model", "k": "row", "p": {"role": "omp.composer.model"}, "c": [
					{"id": "model.t", "k": "text", "p": {"text": "DeepSeek V4.1 Flash", "wrap": "none"}},
				]},
				{"id": "extras", "k": "status", "p": {"role": "omp.composer.extras", "transparent": true, "grow": 1}, "c": [
					{"id": "host", "k": "seg", "p": {"priority": 4, "spans": [{"t": "msb-0e91a87c"}]}},
					{"id": "session", "k": "seg", "p": {"priority": 3, "spans": [{"t": "01a278b1-b94b"}]}},
					{"id": "tokens", "k": "seg", "p": {"priority": 2, "spans": [{"t": "↓156K ↑29K"}]}},
					{"id": "clock", "k": "seg", "p": {"priority": 5, "spans": [{"t": "3:13:40"}]}},
				]},
				{"id": "usage", "k": "text", "p": {"role": "omp.composer.usage", "text": "$0.03", "wrap": "none"}},
				{"id": "send", "k": "kbd", "p": {"role": "omp.composer.send", "keys": ["enter"]}},
			]},
		]},
	]}]]));
	let shown = |pane: &Pane, id: &str| {
		!pane
			.app
			.ui
			.has_class(pane.el(id).expect("fact drawn"), "sf-drop")
	};
	let cost = |pane: &Pane| {
		!pane
			.app
			.ui
			.has_class(pane.el("usage").expect("usage drawn"), "sf-cut")
	};
	// A width that drops the session and the tokens, keeping the clock, the
	// host and the cost.
	let width = (300..=900)
		.rev()
		.step_by(10)
		.map(|w| w as f32)
		.find(|&w| {
			pane.app.ui.set_viewport(w, 600.0, 1.0);
			for _ in 0..3 {
				pane.sync();
			}
			shown(&pane, "clock")
				&& shown(&pane, "host")
				&& !shown(&pane, "session")
				&& !shown(&pane, "tokens")
				&& cost(&pane)
		})
		.expect("a width dropping only the low facts");
	let bar = pane.el("bar").expect("bar drawn");
	// Every layout from here on: whether it measured the row.
	fn watch(ui: &mut Document, el: NodeId, measured: Rc<Cell<u32>>) {
		ui.after_layout(el, move |ui| {
			if ui.has_class(el, "sf-measure") {
				measured.update(|n| n + 1);
			}
			watch(ui, el, measured);
		});
	}
	let measured = Rc::new(Cell::new(0));
	watch(&mut pane.app.ui, bar, Rc::clone(&measured));
	for i in 0..6 {
		pane.frame(json!([
			["set", "clock", {"spans": [{"t": format!("3:13:4{}", i + 1)}]}],
			["set", "tokens", {"spans": [{"t": format!("↓15{i}K ↑29K")}]}],
		]));
		pane.sync();
		assert_eq!(measured.get(), 0, "{width}px, tick {i}: the row was not measured again");
		assert!(
			shown(&pane, "clock") && shown(&pane, "host") && !shown(&pane, "tokens") && cost(&pane),
			"{width}px, tick {i}: the same facts show"
		);
	}
	// A fact that grows gives way in place: the host, thrice as wide, no
	// longer fits beside the clock (the session, as wide, found no room
	// there).
	pane.frame(
		json!([["set", "host", {"spans": [{"t": "msb-0e91a87c msb-0e91a87c msb-0e91a87c"}]}]]),
	);
	pane.sync();
	assert_eq!(measured.get(), 0, "{width}px: a grown fact refits only the facts");
	assert!(shown(&pane, "clock") && !shown(&pane, "host"), "{width}px: the grown host gives way");
	// Once not even the narrowest fact fits, the items before the facts give
	// way again.
	let long = "a fact far wider than the room any bar leaves for its facts";
	pane.frame(json!([
		["set", "host", {"spans": [{"t": long}]}],
		["set", "session", {"spans": [{"t": long}]}],
		["set", "tokens", {"spans": [{"t": long}]}],
		["set", "clock", {"spans": [{"t": long}]}],
	]));
	for _ in 0..3 {
		pane.sync();
	}
	assert!(!cost(&pane), "{width}px: the cost gave way to a fact");
}

#[test]
fn the_programs_hello_brands_its_regions_and_composer() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": ""}},
			]},
			{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}},
		]},
	]}]]));
	let apps = |pane: &Pane| -> Vec<String> {
		let ui = &pane.app.ui;
		ui.nodes
			.iter()
			.filter(|&(nid, _)| ui.is_attached(nid) && ui.has_class(nid, "sf-region"))
			.filter_map(|(nid, _)| {
				ui.attr(nid, "data-app")
					.and_then(|v| v.text())
					.map(|v| v.into_owned())
			})
			.collect()
	};
	let brand = |pane: &Pane| {
		let ui = &pane.app.ui;
		let bar = pane.el("bar").expect("bar drawn");
		ui.children(bar)
			.iter()
			.copied()
			.find(|&c| ui.has_class(c, "sf-brand"))
			.and_then(|el| {
				ui.attr(el, "title")
					.and_then(|v| v.text())
					.map(|v| v.into_owned())
			})
	};
	pane.sync();
	assert_eq!(apps(&pane), ["omp"; 3]);
	assert_eq!(brand(&pane).as_deref(), Some("omp"));
	// Another agent's hello renames the regions and redraws the mark for it.
	pane
		.screen
		.feed(&apc("q", &json!({"q": "hello", "v": [1], "app": "hermes", "features": ["edit"]})));
	pane.sync();
	assert_eq!(apps(&pane), ["hermes"; 3]);
	assert_eq!(brand(&pane).as_deref(), Some("hermes"));
	// An app without an icon gets no mark.
	pane
		.screen
		.feed(&apc("q", &json!({"q": "hello", "v": [1], "app": "frobnicate"})));
	pane.sync();
	assert_eq!(apps(&pane), ["frobnicate"; 3]);
	assert_eq!(brand(&pane), None);
}

#[test]
fn the_folded_caption_previews_an_unsent_draft() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "chips", "k": "row", "p": {"role": "omp.composer.chips", "hidden": true}},
			{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "", "cursor": 0, "placeholder": "Ask omp"}},
			]},
			{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}},
		]},
	]}]]));
	pane.focused = false;
	pane.sync();
	let caption = |pane: &Pane| {
		let ui = &pane.app.ui;
		let bar = pane.el("bar").expect("bar drawn");
		ui.children(bar)
			.iter()
			.copied()
			.find(|&c| ui.has_class(c, "sf-caption"))
			.map(|el| ui.text_content(el))
	};
	// No name, nothing typed (the placeholder isn't a draft): no caption.
	assert_eq!(caption(&pane), None);
	// A draft alone is enough, on one line with its whitespace collapsed.
	pane.frame(json!([["set", "ed", {"text": "  keep this\n\n  for later ", "cursor": 24}]]));
	pane.sync();
	assert_eq!(caption(&pane).as_deref(), Some("keep this for later"));
	// The name leads it.
	pane.caption = "Budget".into();
	pane.sync();
	assert_eq!(caption(&pane).as_deref(), Some("Budgetkeep this for later"));
	// A long draft is cut to a bounded preview.
	let long = "word ".repeat(100);
	pane.frame(json!([["set", "ed", {"text": long, "cursor": 500}]]));
	pane.sync();
	assert_eq!(caption(&pane).map(|t| t.chars().count()), Some("Budget".len() + 160));
	// Only attachments wait: their count.
	pane.frame(json!([
		["set", "ed", {"text": "", "cursor": 0}],
		["set", "chips", {"hidden": false}],
		["add", "c1", "chips", null, {"id": "c1", "k": "card", "p": {"role": "omp.composer.chip"}}],
		["add", "c2", "chips", null, {"id": "c2", "k": "card", "p": {"role": "omp.composer.chip"}}],
	]));
	pane.sync();
	assert_eq!(caption(&pane).as_deref(), Some("Budget2 attachments"));
	// Sent: the name alone again.
	pane.frame(json!([["del", "c1"], ["del", "c2"], ["set", "chips", {"hidden": true}]]));
	pane.sync();
	assert_eq!(caption(&pane).as_deref(), Some("Budget"));
}

#[test]
fn a_block_shows_its_native_view_and_switches_to_raw_locally() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "b", "k": "block", "p": {"cmd": "ll", "line": "ls -la", "lens": "files.ls", "state": "done", "exit": 2, "took": 1500}, "c": [
			{"id": "native", "k": "text", "p": {"text": "native view"}},
			{"id": "raw", "k": "ansi", "p": {"text": "\u{1b}[1mraw\u{1b}[0m output"}},
		]},
	]}]]));
	pane.sync();
	let block = pane.el("b").expect("block drawn");
	let ui = &pane.app.ui;
	let attr = |name: &str| {
		ui.attr(block, name)
			.and_then(|v| v.text())
			.map(|v| v.into_owned())
	};
	assert_eq!(attr("data-role").as_deref(), Some("lens.files.ls"));
	assert_eq!(attr("data-view").as_deref(), Some("native"));
	assert!(ui.has_class(block, "failed"), "a non-zero exit tones the block");
	assert!(
		pane.el("native").is_some() && pane.el("raw").is_none(),
		"only the native view is mounted"
	);
	let foot = pane.child_text(block, "sf-block-foot");
	assert!(foot.contains("exit 2") && foot.contains("1.5s"), "{foot}");
	// The same status as a pill in the toolbar, for touch hosts' sheets.
	let fail = pane.child_text(pane.child(block, "sf-block-bar"), "sf-block-fail");
	assert!(fail.contains("2 · 1.5s"), "{fail}");
	let bar = pane.child_text(block, "sf-block-bar");
	assert!(bar.contains("ls") && bar.contains("Native") && bar.contains("Raw"), "{bar}");
	let raw = ui
		.nodes
		.iter()
		.find_map(|(nid, _)| {
			(ui.is_attached(nid) && ui.has_class(nid, "sf-block-opt") && ui.text_content(nid) == "Raw")
				.then_some(nid)
		})
		.expect("raw button");
	// The toolbar sits on the command's prompt row, over the block's top:
	// the pointer brings it up on the block, then goes to it.
	let at = pane.app.ui.rect(block).raw().center();
	pane.move_to(at);
	pane.app.ui.update(0.0);
	let r = pane.app.ui.rect(raw).raw();
	pane.app.ui.handle_input(InputEvent::PointerMove {
		x:       r.x + 4.0,
		y:       r.center().y,
		pointer: Pointer::default(),
		mods:    Modifiers::default(),
	});
	pane.app.ui.update(0.0);
	pane.click(raw);
	assert!(pane.sync(), "the choice redraws the block");
	assert!(pane.el("raw").is_some() && pane.el("native").is_none(), "raw replaces native");
	assert_eq!(
		pane
			.app
			.ui
			.attr(block, "data-view")
			.and_then(|v| v.text())
			.map(|v| v.into_owned())
			.as_deref(),
		Some("raw")
	);
	assert!(pane.view.take().is_empty(), "switching views tells no program anything");
	// New output keeps the user's choice.
	pane.frame(json!([["text", "raw", "append", "\nmore"]]));
	pane.sync();
	assert!(pane.el("raw").is_some() && pane.el("native").is_none());
}

#[test]
fn native_command_output_off_shows_blocks_raw_but_keeps_a_pick() {
	let mut pane = Pane::new();
	let block = |id: &str| {
		json!({"id": id, "k": "block", "p": {"cmd": "ls", "lens": "files.ls", "state": "done"}, "c": [
			{"id": format!("{id}.native"), "k": "text", "p": {"text": "native view"}},
			{"id": format!("{id}.raw"), "k": "ansi", "p": {"text": "raw output"}},
		]})
	};
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		block("a"),
		block("b"),
	]}]]));
	pane.native = false;
	pane.sync();
	let shown = |pane: &Pane, id: &str| {
		let el = pane.el(id).expect("block drawn");
		pane
			.app
			.ui
			.attr(el, "data-view")
			.and_then(|v| v.text())
			.map(|v| v.into_owned())
	};
	assert_eq!(shown(&pane, "a").as_deref(), Some("raw"));
	assert_eq!(shown(&pane, "b").as_deref(), Some("raw"));
	// The user picks Native on b.
	let b = pane.el("b").expect("b drawn");
	let ui = &pane.app.ui;
	let native = ui
		.nodes
		.iter()
		.find_map(|(nid, _)| {
			(ui.is_attached(nid)
				&& ui.has_class(nid, "sf-block-opt")
				&& ui.text_content(nid) == "Native"
				&& ui.ancestors(nid).any(|n| n == b))
			.then_some(nid)
		})
		.expect("b's Native button");
	// The pointer brings b's toolbar up on b, then goes to it.
	let at = pane.app.ui.rect(b).raw().center();
	pane.move_to(at);
	pane.app.ui.update(0.0);
	let r = pane.app.ui.rect(native).raw();
	pane.app.ui.handle_input(InputEvent::PointerMove {
		x:       r.x + 4.0,
		y:       r.center().y,
		pointer: Pointer::default(),
		mods:    Modifiers::default(),
	});
	pane.app.ui.update(0.0);
	pane.click(native);
	pane.sync();
	assert_eq!(shown(&pane, "a").as_deref(), Some("raw"));
	assert_eq!(shown(&pane, "b").as_deref(), Some("native"));
	// On again, every block shows native; off again, b keeps its pick.
	pane.native = true;
	assert!(pane.sync(), "the setting redraws the blocks");
	assert_eq!(shown(&pane, "a").as_deref(), Some("native"));
	assert_eq!(shown(&pane, "b").as_deref(), Some("native"));
	pane.native = false;
	pane.sync();
	assert_eq!(shown(&pane, "a").as_deref(), Some("raw"));
	assert_eq!(shown(&pane, "b").as_deref(), Some("native"));
}

#[test]
fn a_blocks_raw_view_fits_full_grid_width_without_wrapping() {
	let before_of = |pane: &Pane, el: NodeId| {
		pane
			.app
			.ui
			.node(el)
			.children
			.iter()
			.copied()
			.find(|&n| pane.app.ui.node(n).pseudo == Some(css::PseudoElement::Before))
	};
	for ui_font in [DESIGN_FONT, 16.0] {
		let mut pane = Pane::new();
		pane.ui_font = ui_font;
		// Open a non-chat surface as command lens blocks do (no omp chat skin).
		pane.screen.feed(&apc("c", &json!({"sf": "s1"})));
		pane
			.screen
			.feed(&apc("o", &json!({"id": "lens1", "mode": "inline", "role": "lens.view.file"})));
		// Width matching an exact column count exercises the tightest boundary
		// against `grid_size`: any leftover left padding costs at least one col.
		let cols = 100usize;
		let width = cols as f32 * pane.cell.w;
		pane.app.ui.set_viewport(width, 600.0, 1.0);
		let rule = "─".repeat(cols);
		let send = |pane: &mut Pane, ops: Value| {
			pane.seq += 1;
			pane
				.screen
				.feed(&apc("f", &json!({"sf": "lens1", "s": pane.seq, "ops": ops})));
		};
		// Start as `Screen::lens_open` does: running with only an empty raw
		// child.
		send(
			&mut pane,
			json!([["add", "main", "lens1", null, {"id": "main", "k": "col", "c": [
				{"id": "b", "k": "block", "p": {"cmd": "bat host.luau", "lens": "view.file", "state": "running"}, "c": [
					{"id": "raw", "k": "ansi", "p": {"text": ""}},
				]},
			]}]]),
		);
		pane.sync();
		pane.sync();
		let host = pane.app.ui.rect(pane.host).raw();
		let block = pane.el("b").expect("block drawn");
		let cue = before_of(&pane, block).expect("running raw block keeps a visible live cue");
		let cue_r = pane.app.ui.rect(cue).raw();
		assert!(
			(cue_r.w - host.w).abs() < 0.1 && cue_r.h >= 1.5,
			"running cue spans the block top even before output arrives at ui_font={ui_font}: \
			 cue={cue_r:?} host={host:?}",
		);
		// Streaming full-width output while running keeps both the live cue and
		// the full column width without wrapping.
		send(&mut pane, json!([["text", "raw", "append", format!("{rule}\nFile: host.luau")]]));
		pane.sync();
		pane.sync();
		let mini = pane.app.ui.query_all(".tv-mini").expect("selector")[0];
		let r = pane.app.ui.rect(mini).raw();
		assert!(
			(r.x - host.x).abs() < 0.1 && (r.w - host.w).abs() < 0.1,
			"running raw view spans full width at ui_font={ui_font}: mini={r:?} host={host:?}",
		);
		assert!(
			r.y >= cue_r.y + cue_r.h - 0.1,
			"running cue stays above the text at ui_font={ui_font}: cue={cue_r:?} mini={r:?}",
		);
		assert!(
			(r.h - 2.0 * pane.cell.h).abs() < 0.5,
			"a {cols}-column rule must not wrap while running at ui_font={ui_font}: height={} \
			 (expected {})",
			r.h,
			2.0 * pane.cell.h,
		);
		// Once done with a native view, Native keeps its left rail indent.
		send(
			&mut pane,
			json!([
				["add", "native", "b", "raw", {"id": "native", "k": "text", "p": {"text": "native view"}}],
				["set", "b", {"state": "done"}],
			]),
		);
		pane.sync();
		let body = pane.child(block, "sf-block-body");
		let native_body_x = pane.app.ui.rect(body).raw().x;
		assert!(
			native_body_x > host.x + 5.0,
			"native view keeps its left rail indent at ui_font={ui_font}: body.x={native_body_x} \
			 host.x={}",
			host.x,
		);
		assert!(before_of(&pane, block).is_some(), "native view keeps its left rail");
		// Switching to Raw drops the rail and indent so full-width lines fit.
		pane.native = false;
		pane.sync();
		pane.sync();
		assert!(before_of(&pane, block).is_none(), "completed raw view drops the rail");
		let mini = pane.app.ui.query_all(".tv-mini").expect("selector")[0];
		let r = pane.app.ui.rect(mini).raw();
		assert!(
			(r.x - host.x).abs() < 0.1,
			"raw view aligns flush with column 0 at ui_font={ui_font}: mini.x={} host.x={}",
			r.x,
			host.x,
		);
		assert!(
			(r.w - host.w).abs() < 0.1,
			"raw view spans full width at ui_font={ui_font}: mini.w={} host.w={}",
			r.w,
			host.w,
		);
		assert!(
			(r.h - 2.0 * pane.cell.h).abs() < 0.5,
			"a {cols}-column rule must not wrap at ui_font={ui_font}: height={} (expected {})",
			r.h,
			2.0 * pane.cell.h,
		);
		// Sanity check: one column past the grid width does wrap onto a third
		// line.
		let wider = "─".repeat(cols + 1);
		send(&mut pane, json!([["set", "raw", {"text": format!("{wider}\nFile: host.luau")}]]));
		pane.sync();
		pane.sync();
		let r = pane.app.ui.rect(mini).raw();
		assert!(
			(r.h - 3.0 * pane.cell.h).abs() < 0.5,
			"a {}-column rule should wrap to 3 lines at ui_font={ui_font}: height={}",
			cols + 1,
			r.h,
		);
	}
}

#[test]
fn terminal_output_selects_with_the_mouse_like_the_grid() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "out", "k": "ansi", "p": {"text": "first line\nsecond line\nthird"}},
	]}]]));
	pane.sync();
	pane.sync();
	let (w, h) = (pane.cell.w, pane.cell.h);
	let mini = pane.app.ui.query_all(".tv-mini").expect("selector")[0];
	let r = pane.app.ui.rect(mini).raw();
	// The caret position before cell `col`, as in text.
	let at = |col: f32, line: f32| Vec2::new(col.mul_add(w, r.x), (line + 0.5).mul_add(h, r.y));
	let pointer = Pointer::default();
	let mods = Modifiers::default();
	let press = |pane: &mut Pane, at: Vec2, clicks: u32| {
		pane.app.ui.handle_input(InputEvent::PointerDown {
			x: at.x,
			y: at.y,
			button: PointerButton::Primary,
			clicks,
			pointer,
			mods,
		});
	};
	let release = |pane: &mut Pane, at: Vec2| {
		pane.app.ui.handle_input(InputEvent::PointerUp {
			x: at.x,
			y: at.y,
			button: PointerButton::Primary,
			pointer,
			mods,
		});
	};
	// A drag selects between caret positions, lines ending in a line break.
	press(&mut pane, at(6.0, 0.0), 1);
	let moved = at(6.0, 1.0);
	pane
		.app
		.ui
		.handle_input(InputEvent::PointerMove { x: moved.x, y: moved.y, pointer, mods });
	release(&mut pane, moved);
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), "line\nsecond");
	// A double click selects a word.
	press(&mut pane, at(1.0, 2.0), 1);
	release(&mut pane, at(1.0, 2.0));
	press(&mut pane, at(1.0, 2.0), 2);
	release(&mut pane, at(1.0, 2.0));
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), "third");
	// The document selection taking over drops it.
	pane.app.ui.clear_selection();
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), "");
}

#[test]
fn terminal_output_selects_a_tab_as_one_character_at_the_configured_stops() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "out", "k": "ansi", "p": {"text": "\tX  Y\nA\tZ"}},
	]}]]));
	for width in [3, 5] {
		pane.tab_width = width;
		pane.sync();
		pane.sync();
		let root = pane.app.ui.query_all(".tv-mini").expect("selector")[0];
		let r = pane.app.ui.rect(root).raw();
		let cell = pane.cell;
		let stop = f32::from(width);
		let at = |col: f32, row: f32| {
			Vec2::new((col + 0.5).mul_add(cell.w, r.x), (row + 0.5).mul_add(cell.h, r.y))
		};

		// Neither end of the drag touches the first column of the tab.
		drag_select(&mut pane, at(1.0, 0.0), at(stop - 1.0, 0.0));
		assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), "\t");
		let rects = stencil_ui::input::selection_rects(&pane.app.ui);
		let [highlight] = rects.as_slice() else {
			panic!("expected one highlight, got {rects:?}")
		};
		assert!((highlight.x - r.x).abs() < 0.1);
		assert!((highlight.w - stop * cell.w).abs() < 0.1);

		// Backwards from a real space into the tab: only the tab collapses on
		// copy.
		drag_select(&mut pane, at(stop + 2.0, 0.0), at(1.0, 0.0));
		assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), "\tX  ");
		// After A, the tab ends at the same stop rather than adding a fixed
		// width: a press in its last column takes it in.
		drag_select(&mut pane, at(stop - 2.0, 1.0), at(stop, 1.0));
		assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), "\tZ");
	}
}

#[test]
fn ids_and_heads_beside_a_long_command_show_whole() {
	// `ps`: a grid cell snapped under the face's real advance (7.2px), and
	// `%CPU` in the sans head wider than four cells.
	let mut pane = Pane::new();
	pane.cell = Size::new(7.0, 17.0);
	let cmd = "/usr/bin/some-long-command --flag ".repeat(12);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "t", "k": "table", "p": {
			"cols": [
				{"id": "pid", "head": "PID", "align": "end", "priority": 9},
				{"id": "cpu", "head": "%CPU", "align": "end", "priority": 8},
				{"id": "cmd", "head": "COMMAND", "grow": 1, "priority": 10},
			],
			"rows": [
				{"id": "r1", "cells": {"pid": "14512345", "cpu": "3.4", "cmd": cmd}},
				{"id": "r2", "cells": {"pid": "99", "cpu": "42.0", "cmd": "zsh"}},
			],
		}},
	]}]]));
	pane.sync();
	pane.sync();
	let ui = &mut pane.app.ui;
	ui.update(ui.now);
	let cells: Vec<NodeId> = ui
		.nodes
		.iter()
		.filter_map(|(nid, _)| {
			(ui.is_attached(nid)
				&& (ui.has_class(nid, "sf-tbl-c") || ui.has_class(nid, "sf-tbl-h"))
				&& ui.closest(nid, ".sf-tbl-probe").is_none())
			.then_some(nid)
		})
		.collect();
	assert_eq!(cells.len(), 9, "every column shows");
	for (i, &cell) in cells.iter().enumerate() {
		if i % 3 == 2 {
			continue; // the command cuts
		}
		let shown = ui.client_size(cell).w - 14.0;
		let needed = ui
			.node(cell)
			.layout()
			.inline
			.as_ref()
			.map_or_default(|i| i.paragraph.max_content);
		assert!(needed <= shown, "{:?} needs {needed}px in {shown}px", ui.text_content(cell));
	}
}

/// Whether `needle` shows in laid-out text: in the DOM and not inside what
/// `content-visibility` skips.
fn laid_out(pane: &Pane, needle: &str) -> bool {
	let ui = &pane.app.ui;
	ui.nodes.iter().any(|(id, node)| {
		matches!(&node.kind, stencil_ui::NodeKind::Text(t) if t.contains(needle))
			&& ui.is_attached(id)
			&& stencil_ui::layout::inline_layout(ui, id).is_some()
	})
}

/// The text `el` shows: its laid-out text nodes' (what `content-visibility`
/// skips and what a window left unmounted are not).
fn shown_text(pane: &Pane, el: NodeId) -> String {
	let ui = &pane.app.ui;
	let mut out = String::new();
	let mut stack = vec![el];
	while let Some(n) = stack.pop() {
		let node = ui.node(n);
		if let stencil_ui::NodeKind::Text(t) = &node.kind {
			if stencil_ui::layout::inline_layout(ui, n).is_some() {
				out.push_str(t);
			}
			continue;
		}
		stack.extend(node.children.iter().rev());
	}
	out
}

/// The first data window, before any fitter can replace an eager cold DOM.
fn sync_data_cold(pane: &mut Pane) {
	let surface = pane.screen.surfaces().live().expect("live surface");
	let env = Env {
		surfaces:          pane.screen.surfaces(),
		dark:              false,
		reduce_motion:     false,
		font:              DESIGN_FONT,
		ui_font:           DESIGN_FONT,
		cell:              pane.cell,
		advance:           pane.cell.w,
		now:               pane.now,
		visible:           true,
		sized_headings:    false,
		theme_markdown:    false,
		split_diffs:       false,
		plain_ask:         false,
		tab_width:         TAB_WIDTH,
		fold_work:         false,
		fold_finished:     false,
		expand_thoughts:   pane.thoughts,
		thought_lines:     1,
		wrap_code:         pane.wrap,
		chat:              pane.chat,
		focused:           true,
		fold_unfocused:    true,
		window_focused:    true,
		phone:             false,
		compact:           false,
		caption:           Default::default(),
		place:             Place::default(),
		dir:               "",
		tags:              Tags::default(),
		chat_width:        ChatWidth::Standard,
		times:             pane.times,
		intro:             Intro::default(),
		settings_window:   false,
		native_editing:    true,
		markdown_composer: false,
		plain_links:       false,
		run_code:          false,
		native_output:     true,
		images:            None,
		images_version:    0,
		attach:            false,
		draft_editor:      false,
		web:               None,
	};
	pane.view.sync(&mut pane.app.ui, surface, &env);
	pane.app.ui.update(pane.now);
}

fn attached_data_rows(pane: &Pane, class: &str) -> Vec<NodeId> {
	pane
		.app
		.ui
		.nodes
		.iter()
		.filter_map(|(id, _)| {
			(pane.app.ui.is_attached(id)
				&& pane.app.ui.has_class(id, class)
				&& !pane.app.ui.has_class(id, "head"))
			.then_some(id)
		})
		.collect()
}

#[test]
fn cold_nested_transcripts_code_and_markdown_mount_only_visible_content() {
	const ROWS: usize = 768;
	let tail = format!("row-{:05}", ROWS - 1);
	for kind in ["col", "code", "md", "list"] {
		let mut pane = Pane::new();
		let content = match kind {
			"col" => json!({"id":"large","k":"col","c":(0..ROWS)
				.map(|index| json!({"id":format!("row-{index}"),"k":"text","p":{"text":format!("row-{index:05}")}}))
				.collect::<Vec<_>>()}),
			"list" => json!({"id":"large","k":"list","c":(0..ROWS)
				.map(|index| json!({"id":format!("row-{index}"),"k":"item","p":{"label":format!("row-{index:05}")}}))
				.collect::<Vec<_>>()}),
			"code" => json!({"id":"large","k":"code","p":{"text":(0..ROWS)
			.fold(String::new(), |mut s, index| {
				let _ = writeln!(s, "row-{index:05}");
				s
			})}}),
			_ => json!({"id":"large","k":"md","p":{"text":(0..ROWS)
			.fold(String::new(), |mut s, index| {
				let _ = writeln!(s, "- row-{index:05}");
				s
			})}}),
		};
		pane.frame(json!([["add","main","s1",null,{"id":"main","k":"col","c":[content]}]]));
		pane.clip(300.0);
		sync_data_cold(&mut pane);
		// Code lines and list rows are engine windows; a column's children
		// and Markdown's blocks are all drawn, those far away skipped.
		if kind == "code" || kind == "list" {
			assert!(pane.app.ui.nodes.len() < 700, "{kind}: cold mount creates only the visible DOM");
		}
		pane.sync_range(0.0, 300.0);
		assert!(laid_out(&pane, "row-00000"), "{kind}: first visible row is real content");
		assert!(!laid_out(&pane, &tail), "{kind}: invisible tail stays unlaid out");
		if kind == "code" || kind == "md" {
			let query = tern_surface::find::Query::new(&tail).expect("query");
			pane.view.set_hit(
				&mut pane.app.ui,
				Some(tern_surface::find::Hit {
					id:         "large".into(),
					occurrence: Some((query, 0)),
				}),
			);
			pane.sync_range(0.0, 300.0);
			// The pane around `main` is the host's to scroll: it goes where the
			// view measured the match.
			assert_eq!(pane.scroll_top(), 0.0, "{kind}: the host's scroller left alone");
			let (top, _) = pane.view.hit_offset().expect("where the match is");
			assert!(top > 300.0, "{kind}: out of the host's sight: {top}");
			pane.sync_range(top - 100.0, top + 200.0);
			pane.sync_range(top - 100.0, top + 200.0);
			assert!(laid_out(&pane, &tail), "{kind}: find reveals unseen source");
			assert!(pane.view.hit_offset().is_some(), "{kind}: revealed match has actual geometry");
		} else {
			let total = pane.view.height(&mut pane.app.ui);
			pane.sync_range(total - 300.0, total);
			pane.sync_range(total - 300.0, total);
			assert!(laid_out(&pane, &tail), "{kind}: scrolling reveals the real tail");
		}
	}
}

#[test]
fn scaled_surface_ancestors_preserve_virtual_windows_and_nested_scroll() {
	for kind in ["md", "code", "col"] {
		let mut pane = Pane::new();
		let content = match kind {
			"col" => json!({"id":"large","k":"col","c":(0..400)
				.map(|i| json!({"id":format!("row-{i}"),"k":"text","p":{"text":format!("row-{i:05}")}}))
				.collect::<Vec<_>>()}),
			"code" => json!({"id":"large","k":"code","p":{"text":(0..400)
			.fold(String::new(), |mut s, i| {
				let _ = writeln!(s, "row-{i:05}");
				s
			})}}),
			_ => json!({"id":"large","k":"md","p":{"text":(0..400)
			.fold(String::new(), |mut s, i| {
				let _ = writeln!(s, "Paragraph row-{i:05}.\n");
				s
			})}}),
		};
		pane.frame(json!([["add","main","s1",null,{"id":"main","k":"col","c":[
			{"id":"nested","k":"col","c":[
				{"id":"lead","k":"text","p":{"text":"Before the window"}},
				content
			]}
		]}]]));
		pane.app.ui.add_sheet(
			"window-regression.css",
			"
			[data-id=nested] { height: 500px; overflow-y: auto; }
			[data-id=lead] { height: 120px; min-height: 120px; }
			body.scaled { transform: scale(0.25); transform-origin: top left; }
		",
		);
		let sight = (150.0, 450.0);
		for _ in 0..4 {
			pane.sync_range(sight.0, sight.1);
		}
		let large = pane.el("large").expect("virtual content");
		let before = shown_text(&pane, large);
		assert!(before.contains("row-"), "{kind}: real content is mounted");
		assert!(!before.contains("row-00399"), "{kind}: tail is virtualized");
		let body = pane.app.ui.body();
		pane.app.ui.add_class(body, "scaled");
		for _ in 0..4 {
			pane.sync_range(sight.0, sight.1);
		}
		assert_eq!(shown_text(&pane, large), before, "{kind}: scaling preserves chunks");

		let nested = pane.el("nested").expect("nested scroll container");
		pane.app.ui.set_scroll(nested, 0.0, 600.0);
		assert!(pane.app.ui.node(nested).scroll[1] > 0.0, "{kind}: nested container scrolls");
		for _ in 0..4 {
			pane.sync_range(sight.0, sight.1);
		}
		let scrolled = shown_text(&pane, large);
		assert!(scrolled.contains("row-"), "{kind}: scrolled content is real");
		assert_ne!(scrolled, before, "{kind}: nested scrolling changes the window");
		pane.app.ui.remove_class(body, "scaled");
		for _ in 0..4 {
			pane.sync_range(sight.0, sight.1);
		}
		assert_eq!(
			shown_text(&pane, large),
			scrolled,
			"{kind}: returning to full scale preserves the scrolled window"
		);
	}
}

#[test]
fn a_long_code_block_mounts_only_the_lines_its_scroller_shows() {
	let mut pane = Pane::new();
	let text = (0..10_000).fold(String::new(), |mut s, i| {
		let _ = writeln!(s, "line-{i:05}");
		s
	});
	pane.frame(json!([["add","main","s1",null,{"id":"main","k":"col","c":[
		{"id":"box","k":"col","c":[{"id":"big","k":"code","p":{"text":text}}]}
	]}]]));
	pane
		.app
		.ui
		.add_sheet("code-lines.css", "[data-id=box] { height: 300px; overflow-y: auto; }");
	pane.app.ui.set_lazy(true);
	for _ in 0..4 {
		pane.sync();
	}
	let big = pane.el("big").expect("code drawn");
	let text = pane.app.ui.text_content(big);
	assert!(text.contains("line-00000"), "the top lines are real");
	assert!(!text.contains("line-09999"), "the tail stays unmounted");
	assert!(attached_data_rows(&pane, "sf-ln").len() < 100, "only the shown lines mount");

	let scroller = pane.el("box").expect("scroller");
	let lines = classed_under(&pane, "big", "sf-code-lines");
	let y = pane.app.ui.offset_in(lines, scroller)[1] + pane.app.ui.item_top(lines, 5000);
	pane.app.ui.set_scroll(scroller, 0.0, y);
	for _ in 0..4 {
		pane.sync();
	}
	let text = pane.app.ui.text_content(big);
	assert!(text.contains("line-05000"), "scrolling mounts the lines it reaches");
	assert!(!text.contains("line-00000"), "lines scrolled away are released");
	assert!(attached_data_rows(&pane, "sf-ln").len() < 100, "the window stays bounded");
}

#[test]
fn an_unknown_cold_tail_never_means_render_everything() {
	let mut pane = Pane::new();
	pane.frame(json!([["add","main","s1",null,{"id":"main","k":"col","c":(0..10_050)
		.map(|index|json!({"id":format!("row-{index}"),"k":"text","p":{"text":format!("tail-{index:05}")}}))
		.collect::<Vec<_>>()}]]));
	pane.clip(300.0);
	sync_data_cold(&mut pane);
	pane.scroll_end();
	pane.sync();
	pane.sync();
	assert!(pane.app.ui.nodes.len() < 300, "a first-layout tail mounts a finite window");
	let text = pane.app.ui.text_content(pane.app.ui.body());
	assert!(text.contains("tail-10049"));
	assert!(!text.contains("tail-00000"));
	pane.hide(true);
	pane.sync();
	assert!(pane.app.ui.nodes.len() < 300, "hidden, it keeps its window and mounts nothing");
	pane.hide(false);
	assert!(
		pane.view.height(&mut pane.app.ui) > 100_000.0,
		"what is not mounted keeps its scroll extents"
	);
}

#[test]
fn selected_table_text_survives_recycling_intervening_rows() {
	let mut pane = Pane::new();
	let rows: Vec<_> = (0..400)
		.map(|i| json!({"id":format!("r{i}"),"cells":{"name":format!("item {i}")}}))
		.collect();
	pane.frame(json!([["add","main","s1",null,{"id":"main","k":"col","c":[
		{"id":"table","k":"table","p":{"cols":[{"id":"name","grow":1}],"rows":rows}}
	]}]]));
	pane.sync_range(0.0, 300.0);
	pane.sync();
	let mut cell = |i| {
		let selector = format!(".sf-tbl-row[data-key=\"r{i}\"] .sf-tbl-c");
		let cell = pane.app.ui.query_all(&selector).unwrap()[0];
		pane.app.ui.rect(cell).raw()
	};
	let a = cell(1);
	let b = cell(4);
	pane.press(Vec2::new(a.x + 4.0, a.center().y), 1);
	pane.move_to(Vec2::new(b.x + 43.0, b.center().y));
	pane.release(Vec2::new(b.x + 43.0, b.center().y));
	let before = stencil_ui::input::selection_text(&pane.app.ui);
	assert!(before.contains("item 2") && before.contains("item 3"), "{before:?}");
	pane.scroll_end();
	pane.sync();
	pane.sync();
	assert!(
		pane
			.app
			.ui
			.query_all(".sf-tbl-row[data-key=\"r2\"]")
			.unwrap()
			.is_empty()
	);
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), before);
}

#[test]
fn a_long_table_mounts_only_its_window_and_scrolls_to_real_late_cells() {
	let mut pane = Pane::new();
	let rows: Vec<_> = (0..10_050)
		.map(|i| {
			json!({
				"id": format!("r{i}"),
				"cells": {"name": format!("row {i}"), "use": {"meter": {"value": 0.5}}},
			})
		})
		.collect();
	let cols = json!([{"id": "name", "head": "Name", "grow": 1}, {"id": "use", "head": "Use"}]);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "table", "k": "table", "p": {"cols": cols, "rows": rows}},
	]}]]));
	pane.sync_range(0.0, 300.0);
	pane.sync();
	let cells = attached_data_rows(&pane, "sf-tbl-c").len();
	assert!(cells > 0 && cells < 100, "a 300px viewport mounts {cells} cells");
	let table = pane.el("table").expect("table");
	pane.scroll_end();
	pane.sync();
	pane.sync();
	let rows = attached_data_rows(&pane, "sf-tbl-row");
	assert!(rows.len() < 50, "{} rows", rows.len());
	let last = rows
		.iter()
		.copied()
		.find(|&row| {
			pane
				.app
				.ui
				.attr(row, "data-key")
				.and_then(|v| v.text())
				.is_some_and(|id| id == "r10049")
		})
		.expect("last raw row becomes a real row");
	assert!(pane.app.ui.text_content(last).contains("row 10049"));
	assert!(
		!pane
			.app
			.ui
			.query_all(".sf-tbl-c .sf-meter[aria-valuenow=\"50\"]")
			.expect("meters")
			.is_empty()
	);
	// A streamed replacement invalidates raw row indices and column widths;
	// a full capture renders the complete replacement, not the old window.
	let replacement: Vec<_> = (0..80)
		.map(|i| json!({"id": format!("new{i}"), "cells": {"name": format!("new {i}")}}))
		.collect();
	pane.frame(json!([["set", "table", {"cols": cols, "rows": replacement}]]));
	pane.app.ui.set_lazy(false);
	pane.sync();
	pane.sync();
	assert_eq!(attached_data_rows(&pane, "sf-tbl-row").len(), 80);
	assert!(pane.app.ui.text_content(table).contains("new 79"));
}

#[test]
fn a_long_tree_expands_a_large_branch_without_mounting_its_invisible_labels() {
	let mut pane = Pane::new();
	let children: Vec<_> = (0..10_050)
		.map(|i| json!({"id": format!("n{i}"), "label": format!("leaf {i}")}))
		.collect();
	let nodes = json!([{"id": "root", "label": "Root", "open": false, "children": children}]);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "tree", "k": "tree", "p": {"nodes": nodes}},
	]}]]));
	pane.sync_range(0.0, 300.0);
	pane.sync();
	assert_eq!(attached_data_rows(&pane, "sf-tree-node").len(), 1, "closed children never mount");
	let root = pane
		.app
		.ui
		.query_all(".sf-tree-tw[data-key=\"root\"]")
		.expect("root disclosure")[0];
	pane.click(root);
	pane.sync();
	pane.sync();
	assert!(attached_data_rows(&pane, "sf-tree-node").len() < 50);
	let tree = pane.el("tree").expect("tree");
	pane.scroll_end();
	pane.sync();
	pane.sync();
	assert!(attached_data_rows(&pane, "sf-tree-node").len() < 50);
	assert!(pane.app.ui.text_content(tree).contains("leaf 10049"));
	let leaf = attached_data_rows(&pane, "sf-tree-node")
		.into_iter()
		.find(|&el| pane.app.ui.text_content(el) == "leaf 10049")
		.expect("late leaf");
	assert_eq!(
		pane
			.app
			.ui
			.attr(leaf, "aria-level")
			.and_then(|v| v.text())
			.as_deref(),
		Some("2")
	);
	assert_eq!(
		pane
			.app
			.ui
			.attr(leaf, "aria-posinset")
			.and_then(|v| v.text())
			.as_deref(),
		Some("10050")
	);
	// Leaving and returning to the disclosure preserves a local expansion.
	pane.scroll_to(0.0);
	pane.sync();
	pane.sync();
	let root = pane
		.app
		.ui
		.query_all(".sf-tree-tw[data-key=\"root\"]")
		.expect("root disclosure")[0];
	let root_item = pane
		.app
		.ui
		.closest(root, ".sf-tree-node")
		.expect("root item");
	assert_eq!(
		pane
			.app
			.ui
			.attr(root_item, "aria-expanded")
			.and_then(|v| v.text())
			.as_deref(),
		Some("true")
	);
	pane.click(root);
	pane.sync();
	pane.sync();
	assert_eq!(attached_data_rows(&pane, "sf-tree-node").len(), 1);
	assert!(pane.view.take().iter().any(
		|out| matches!(out, Output::Event(ev) if ev["ev"] == "toggle" && ev["collapsed"] == true)
	));
	let children: Vec<_> = (0..25)
		.map(|i| json!({"id": format!("full{i}"), "label": format!("full {i}")}))
		.collect();
	pane.frame(json!([["set", "tree", {"nodes": [{"id": "root", "label": "Root", "open": true, "children": children}]}]]));
	pane.app.ui.set_lazy(false);
	pane.sync();
	pane.sync();
	assert_eq!(
		attached_data_rows(&pane, "sf-tree-node").len(),
		26,
		"a full capture mounts every visible row"
	);
}

#[test]
fn a_tree_in_a_host_viewport_opens_and_shuts_on_its_disclosure() {
	let mut pane = Pane::new();
	let nodes = json!([
		{"id": "deps", "label": "deps", "open": true, "children": [
			{"id": "a", "label": "a", "open": false, "children": [
				{"id": "b", "label": "b"},
				{"id": "c", "label": "c"},
			]},
		]},
		{"id": "name", "label": "name"},
	]);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "tree", "k": "tree", "p": {"nodes": nodes}},
	]}]]));
	pane.sync_range(0.0, 600.0);
	pane.sync();
	let labels = |pane: &Pane| {
		pane
			.app
			.ui
			.query_all(".sf-tree-node")
			.expect("tree rows")
			.into_iter()
			.map(|el| pane.app.ui.text_content(el))
			.collect::<Vec<_>>()
	};
	assert_eq!(labels(&pane), ["deps", "a", "name"]);
	let disclosure = |pane: &Pane, key: &str| {
		pane
			.app
			.ui
			.query_all(&format!(".sf-tree-tw[data-key=\"{key}\"]"))
			.expect("disclosure")[0]
	};
	// The host's viewport stays put: the click alone redraws the rows.
	pane.click(disclosure(&pane, "a"));
	pane.sync();
	pane.sync();
	assert_eq!(labels(&pane), ["deps", "a", "b", "c", "name"]);
	pane.click(disclosure(&pane, "deps"));
	pane.sync();
	pane.sync();
	assert_eq!(labels(&pane), ["deps", "name"]);
}

#[test]
fn a_json_value_folds_on_its_rows_locally() {
	let mut pane = Pane::new();
	let span = |name: &str| json!({"name": name, "ts": 62213.5, "args": {"stream": 0, "start": 0, "lines": 70}});
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "j", "k": "json", "p": {"value": {"spans": [span("a"), span("b")], "count": 2}}},
	]}]]));
	pane.sync_range(0.0, 600.0);
	pane.sync();
	let labels = |pane: &Pane| {
		pane
			.app
			.ui
			.query_all(".sf-json .sf-tree-node")
			.expect("json rows")
			.into_iter()
			.map(|el| pane.app.ui.text_content(el))
			.collect::<Vec<_>>()
	};
	let row = |pane: &Pane, key: &str| {
		pane
			.app
			.ui
			.query_all(&format!(".sf-tree-row[data-key=\"{key}\"]"))
			.expect("row")[0]
	};
	assert_eq!(labels(&pane), ["spans: (2) [{…}, {…}]", "count: 2"]);
	pane.click(row(&pane, "/spans"));
	pane.sync();
	pane.sync();
	assert_eq!(labels(&pane), [
		"spans: (2) [{…}, {…}]",
		r#"0: {name: "a", ts: 62213.5, args: {…}}"#,
		r#"1: {name: "b", ts: 62213.5, args: {…}}"#,
		"count: 2"
	]);
	pane.click(row(&pane, "/spans/1"));
	pane.sync();
	pane.sync();
	assert_eq!(labels(&pane)[5], "args: {stream: 0, start: 0, lines: 70}");
	assert_eq!(pane.events(), [] as [Value; 0], "folding tells the program nothing");
	// A new value keeps the folds of the entries it still has.
	pane.frame(json!([["set", "j", {"value": {"spans": [span("a"), span("c")], "count": 2}}]]));
	pane.sync();
	pane.sync();
	assert_eq!(labels(&pane)[2], r#"1: {name: "c", ts: 62213.5, args: {…}}"#);
	assert_eq!(labels(&pane).len(), 7);
}

#[test]
fn a_long_wrapping_kv_keeps_late_values_and_full_capture() {
	let mut pane = Pane::new();
	let items: Vec<_> = (0..10_050)
		.map(|i| json!({"k": format!("key{i}"), "v": format!("value {i}\nsecond line")}))
		.collect();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "kv", "k": "kv", "p": {"items": items}},
	]}]]));
	pane.sync_range(0.0, 300.0);
	pane.sync();
	let kv = pane.el("kv").expect("kv");
	assert!(attached_data_rows(&pane, "sf-kv-item").len() < 40);
	pane.scroll_end();
	pane.sync();
	pane.sync();
	assert!(attached_data_rows(&pane, "sf-kv-item").len() < 40);
	assert!(pane.app.ui.text_content(kv).contains("value 10049"));
	pane.app.ui.set_viewport(220.0, 600.0, 1.0);
	pane.scroll_to(0.0);
	pane.sync();
	pane.sync();
	assert!(attached_data_rows(&pane, "sf-kv-item").len() < 40, "rewrapping stays bounded");
	pane.scroll_end();
	pane.sync();
	pane.sync();
	assert!(pane.app.ui.text_content(kv).contains("value 10049"), "resize retains real late values");
	pane.frame(
		json!([["set", "kv", {"items": [{"k": "one", "v": "a\nb"}, {"k": "two", "v": "c"}]}]]),
	);
	pane.app.ui.set_lazy(false);
	pane.sync();
	pane.sync();
	assert_eq!(attached_data_rows(&pane, "sf-kv-item").len(), 2);
	assert!(pane.app.ui.text_content(kv).contains("a\nb"));
}

#[test]
fn meter_cells_draw_a_bar_sized_to_their_column_and_patch_back_to_text() {
	let mut pane = Pane::new();
	pane.cell = Size::new(7.0, 17.0);
	let table = |use_cell: Value| {
		json!({"id": "t", "k": "table", "p": {
			"cols": [
				{"id": "fs", "head": "Filesystem"},
				{"id": "use", "head": "Use"},
				{"id": "pct", "head": "%", "align": "end"},
			],
			"rows": [
				{"id": "r1", "cells": {"fs": "/dev/disk1", "use": use_cell, "pct": "95%"}},
				{"id": "r2", "cells": {"fs": "/dev/disk2", "use": {"meter": {
					"parts": [{"value": 0.25, "token": "toolDiffAdded"}, {"value": 0.5, "token": "toolDiffRemoved"}],
				}}, "pct": "75%"}},
			],
		}})
	};
	let full = json!({"meter": {"value": 0.95, "thresholds": {"warn": 0.8, "bad": 0.9}}});
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [table(full)]}]]));
	pane.sync();
	pane.sync();
	let meters = |ui: &Document| -> Vec<NodeId> {
		ui.nodes
			.iter()
			.filter_map(|(nid, _)| {
				(ui.is_attached(nid) && ui.has_class(nid, "sf-meter")).then_some(nid)
			})
			.collect()
	};
	let ui = &mut pane.app.ui;
	ui.update(ui.now);
	let bars = meters(ui);
	assert_eq!(bars.len(), 2, "each meter cell draws one bar");
	let attr = |ui: &Document, el: NodeId, name: &str| {
		ui.attr(el, name)
			.and_then(|v| v.text())
			.map(|v| v.into_owned())
	};
	assert_eq!(attr(ui, bars[0], "data-level").as_deref(), Some("bad"), "thresholds tint the fill");
	assert_eq!(attr(ui, bars[0], "aria-valuenow").as_deref(), Some("95"));
	assert_eq!(attr(ui, bars[1], "aria-valuenow").as_deref(), Some("75"), "parts sum to the value");
	assert!(attr(ui, bars[1], "data-level").is_none());
	let cell = ui.parent(bars[0]).expect("cell");
	assert!(ui.has_class(cell, "sf-tbl-c") && ui.has_class(cell, "meter"));
	assert!(ui.client_size(cell).w >= 8.0 * 7.0, "a meter column keeps the bar's floor");
	assert!(ui.client_size(bars[0]).w > 40.0, "the bar spans its cell");
	// Back to text: the cell drops the bar and shows spans.
	pane.frame(json!([["set", "t", table(json!("n/a"))["p"].clone()]]));
	pane.sync();
	let ui = &mut pane.app.ui;
	ui.update(ui.now);
	assert_eq!(meters(ui).len(), 1, "the text cell no longer draws a bar");
	assert!(!ui.has_class(cell, "meter"));
	assert_eq!(ui.text_content(cell), "n/a");
}

/// The drawn table row `id` of the main region, if mounted.
fn table_row(pane: &Pane, id: &str) -> Option<NodeId> {
	pane
		.app
		.ui
		.query_all(&format!(".sf-tbl-row[data-key=\"{id}\"]"))
		.expect("selector")
		.into_iter()
		.find(|&r| pane.app.ui.is_attached(r))
}

/// An interactive table: row `a` with a menu and a button cell, `b`
/// disabled with a reason, `c` plain.
fn interactive_table(selected: Option<&str>) -> Value {
	json!({"id": "t", "k": "table", "p": {
		"selectable": true,
		"selected": selected,
		"cols": [
			{"id": "name", "head": "Name", "grow": 1},
			{"id": "go", "head": ""},
		],
		"rows": [
			{"id": "a", "cells": {
				"name": {"text": "api", "dot": "success"},
				"go": {"button": {"text": "Deploy", "act": "deploy", "variant": "primary"}},
			}, "menu": ["restart"]},
			{"id": "b", "cells": {
				"name": "db",
				"go": {"button": {"text": "Deploy", "act": "deploy"}},
			}, "disabled": "migrating", "menu": ["restart"]},
			{"id": "c", "cells": {"name": "web"}},
		],
	}})
}

#[test]
fn a_bound_marks_only_what_it_cuts() {
	let mut pane = Pane::new();
	let long = (0..30)
		.map(|i| format!("line {i}"))
		.collect::<Vec<_>>()
		.join("\n");
	pane.main(&[
		json!({"id": "cut", "k": "text", "p": {"text": long, "max": {"h": "3lines"}}}),
		json!({"id": "fits", "k": "text", "p": {"text": "one line", "max": {"h": "3lines"}}}),
	]);
	pane.sync();
	let clipped = |pane: &Pane, id: &str| {
		pane
			.app
			.ui
			.has_class(pane.el(id).expect("drawn"), "sf-clipped")
	};
	assert!(clipped(&pane, "cut"), "thirty lines under a three-line bound");
	assert!(!clipped(&pane, "fits"), "one line under it");
	pane.frame(json!([["set", "cut", {"max": null}]]));
	pane.sync();
	assert!(!clipped(&pane, "cut"), "the bound went, and the mark with it");
}

#[test]
fn the_chat_style_reads_omps_surfaces_and_leaves_other_programs_as_drawn() {
	// A program's tabs, tables and blocks look as their kinds draw, whatever
	// chat style the user reads omp in.
	let mut pane = Pane::new();
	pane.chat = Chat::Console;
	pane.main(&[json!({"id": "x", "k": "text", "p": {"text": "omp"}})]);
	pane.sync();
	let main = |pane: &Pane| all(pane, ".sf-main")[0];
	assert!(pane.app.ui.has_class(main(&pane), "sf-chat-console"), "omp's session takes it");
	pane
		.screen
		.feed(&apc("o", &json!({"id": "s2", "mode": "screen", "role": "acme.dash"})));
	pane.screen.feed(&apc(
		"f",
		&json!({"sf": "s2", "s": 1, "ops": [["add", "main", "s2", null, {"id": "main", "k": "col"}]]}),
	));
	pane.sync();
	assert!(
		["sf-chat-reader", "sf-chat-spine", "sf-chat-console"]
			.iter()
			.all(|c| !pane.app.ui.has_class(main(&pane), c)),
		"another program's view draws without a chat style"
	);
}

#[test]
fn a_new_selection_scrolls_a_table_in_sight_and_leaves_one_out_of_sight_alone() {
	// A tab in another panel picking the row (the arena's lane tabs) must
	// not pull the pane back up to the table.
	let mut pane = Pane::new();
	pane
		.app
		.ui
		.add_sheet("screen.css", ".sf-main{height:300px;overflow-y:auto}");
	let table = |selected: &str| {
		let rows: Vec<Value> = (0..40)
			.map(|i| json!({"id": format!("r{i}"), "cells": {"n": format!("row {i}")}}))
			.collect();
		json!({"id": "t", "k": "table", "p": {
			"selectable": true, "selected": selected,
			"cols": [{"id": "n", "head": "Name"}], "rows": rows,
		}})
	};
	let filler: Vec<Value> = (0..60)
		.map(|i| json!({"id": format!("f{i}"), "k": "text", "p": {"text": format!("line {i}")}}))
		.collect();
	let mut nodes = vec![table("r0")];
	nodes.extend(filler);
	pane.main(&nodes);
	pane.sync();
	let main = all(&pane, ".sf-main")[0];
	let scrolled = |pane: &Pane| pane.app.ui.node(main).scroll[1];
	let bottom = pane.app.ui.max_scroll(main)[1];
	assert!(bottom > 600.0, "the filler leaves the table far above: {bottom}");
	pane.app.ui.set_scroll(main, 0.0, bottom);
	pane.sync();
	pane.frame(json!([["set", "t", {"selected": "r39"}]]));
	pane.sync();
	assert!((scrolled(&pane) - bottom).abs() < 1.0, "out of sight: the pane stays put");
	pane.app.ui.set_scroll(main, 0.0, 0.0);
	pane.sync();
	pane.frame(json!([["set", "t", {"selected": "r20"}]]));
	pane.sync();
	assert!(scrolled(&pane) > 0.0, "in sight: the new row comes into view");
}

#[test]
fn a_new_selection_in_an_inline_table_asks_the_host_to_scroll_to_its_row() {
	// An inline surface's pane is the host's to scroll: a view moving the
	// box around `main` hides its content from the host's own scrolling.
	let mut pane = Pane::new();
	let rows: Vec<Value> = (0..300)
		.map(|i| json!({"id": format!("r{i}"), "cells": {"n": format!("row {i}")}}))
		.collect();
	pane.main(&[json!({"id": "t", "k": "table", "p": {
		"selectable": true, "cols": [{"id": "n", "head": "Name"}], "rows": rows,
	}})]);
	pane.clip(300.0);
	pane.sync();
	pane.view.take();
	pane.frame(json!([["set", "t", {"selected": "r250"}]]));
	pane.sync();
	assert_eq!(pane.scroll_top(), 0.0, "the host's scroller left alone");
	let span = pane
		.view
		.take()
		.into_iter()
		.find_map(|out| match out {
			Output::Reveal { id, span, .. } if id == "t" => span,
			_ => None,
		})
		.expect("the host asked to show the row");
	let surface = pane.screen.surfaces().iter().next().expect("a surface");
	let (top, _) = pane
		.view
		.offset(&mut pane.app.ui, surface, "t")
		.expect("the table");
	pane.scroll_to(top + span.0 - 100.0);
	pane.sync();
	let row = table_row(&pane, "r250").expect("mounted where the host scrolled");
	let y = pane.app.ui.offset_in(row, pane.host)[1] - pane.scroll_top();
	assert!((y - 100.0).abs() < 1.0, "the row lands where the span said: {y}");
}

#[test]
fn table_rows_select_activate_and_act_naming_the_row() {
	let mut pane = Pane::new();
	pane.main(&[interactive_table(None)]);
	pane.sync();
	let a = table_row(&pane, "a").expect("row a");
	// A click on a row's text selects it; a double click activates it.
	let cell = pane
		.app
		.ui
		.query_all(".sf-tbl-row[data-key=\"c\"] .sf-tbl-c")
		.expect("cells")[0];
	pane.click(cell);
	pane.sync();
	let r = pane.app.ui.rect(cell).raw();
	let at = (r.x + 4.0, r.center().y);
	pane.press(Vec2::from(at), 2);
	pane.release(Vec2::from(at));
	pane.sync();
	let events = pane.events();
	assert!(
		events
			.iter()
			.any(|e| e["ev"] == "select" && e["id"] == "t" && e["item"] == "c"),
		"{events:?}"
	);
	assert!(
		events
			.iter()
			.any(|e| e["ev"] == "activate" && e["id"] == "t" && e["item"] == "c"),
		"{events:?}"
	);
	// A button cell sends its act for the row and does not select it.
	let btn = pane
		.app
		.ui
		.query_all(".sf-tbl-row[data-key=\"a\"] button.sf-button")
		.expect("button")[0];
	assert_eq!(
		pane
			.app
			.ui
			.attr(btn, "data-size")
			.and_then(|v| v.text())
			.as_deref(),
		Some("sm")
	);
	pane.click(btn);
	pane.sync();
	let events = pane.events();
	assert_eq!(events.len(), 1, "{events:?}");
	assert_eq!(events[0]["ev"], "action");
	assert_eq!(
		(&events[0]["id"], &events[0]["act"], &events[0]["item"]),
		(&json!("t"), &json!("deploy"), &json!("a"))
	);
	// A right-click lists the row's menu, then Copy row; a choice names the row.
	let r = pane.app.ui.rect(a).raw();
	pane.app.ui.handle_input(InputEvent::PointerDown {
		x:       r.x + 4.0,
		y:       r.center().y,
		button:  PointerButton::Secondary,
		clicks:  1,
		pointer: Pointer::default(),
		mods:    Modifiers::default(),
	});
	let menu = pane.view.take().into_iter().find_map(|out| match out {
		Output::Menu { node, item, items, .. } => Some((node, item, items)),
		_ => None,
	});
	let (node, item, items) = menu.expect("a row menu");
	assert_eq!((node.as_str(), item.as_deref()), ("t", Some("a")));
	let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
	assert_eq!(labels, ["Restart", "Copy row"]);
	pane.view.menu_chosen(&node, item.as_deref(), "restart");
	pane.sync();
	let events = pane.events();
	assert!(
		events
			.iter()
			.any(|e| e["ev"] == "action" && e["act"] == "restart" && e["item"] == "a"),
		"{events:?}"
	);
	pane.view.menu_chosen(&node, item.as_deref(), "copy");
	pane.sync();
	let copied = pane.view.take().into_iter().find_map(|out| match out {
		Output::Copy { text, .. } => Some(text),
		_ => None,
	});
	assert_eq!(copied.as_deref(), Some("api\tDeploy"));
}

#[test]
fn a_disabled_table_row_sends_nothing() {
	let mut pane = Pane::new();
	pane.main(&[interactive_table(None)]);
	pane.sync();
	let b = table_row(&pane, "b").expect("row b");
	let ui = &pane.app.ui;
	assert!(ui.has_class(b, "dis"));
	assert_eq!(
		ui.attr(b, "aria-disabled")
			.and_then(|v| v.text())
			.as_deref(),
		Some("true")
	);
	assert_eq!(ui.attr(b, "title").and_then(|v| v.text()).as_deref(), Some("migrating"));
	let cell = ui
		.query_all(".sf-tbl-row[data-key=\"b\"] .sf-tbl-c")
		.expect("cells")[0];
	let btn = ui
		.query_all(".sf-tbl-row[data-key=\"b\"] button.sf-button")
		.expect("button")[0];
	pane.click(cell);
	pane.click(btn);
	let r = pane.app.ui.rect(b).raw();
	pane.app.ui.handle_input(InputEvent::PointerDown {
		x:       r.x + 4.0,
		y:       r.center().y,
		button:  PointerButton::Secondary,
		clicks:  1,
		pointer: Pointer::default(),
		mods:    Modifiers::default(),
	});
	pane.sync();
	let out = pane.view.take();
	assert!(
		!out
			.iter()
			.any(|o| matches!(o, Output::Menu { .. } | Output::Event(_))),
		"{out:?}"
	);
}

#[test]
fn the_selected_table_row_draws_selected_and_empty_text_shows_without_rows() {
	let mut pane = Pane::new();
	pane.main(&[interactive_table(Some("c"))]);
	pane.sync();
	let attr = |pane: &Pane, row: &str, name: &str| {
		let el = table_row(pane, row).expect("row");
		pane
			.app
			.ui
			.attr(el, name)
			.and_then(|v| v.text())
			.map(|v| v.into_owned())
	};
	let c = table_row(&pane, "c").expect("row c");
	assert!(pane.app.ui.has_class(c, "sel"));
	assert_eq!(attr(&pane, "c", "aria-selected").as_deref(), Some("true"));
	assert_eq!(attr(&pane, "a", "aria-selected").as_deref(), Some("false"));
	pane.frame(json!([["set", "t", interactive_table(Some("a"))["p"].clone()]]));
	pane.sync();
	assert!(
		!pane
			.app
			.ui
			.has_class(table_row(&pane, "c").expect("c"), "sel")
	);
	assert!(
		pane
			.app
			.ui
			.has_class(table_row(&pane, "a").expect("a"), "sel")
	);
	// Without rows, `empty` shows; with rows it hides.
	let empty = pane.app.ui.query_all(".sf-tbl-empty").expect("empty")[0];
	assert!(pane.app.ui.has_class(empty, "sf-hidden"));
	pane.frame(json!([["set", "t", {
		"cols": [{"id": "name", "head": "Name"}], "rows": [], "empty": "No services yet",
	}]]));
	pane.sync();
	let ui = &pane.app.ui;
	assert!(!ui.has_class(empty, "sf-hidden"));
	assert_eq!(ui.text_content(empty), "No services yet");
}

#[test]
fn table_cells_draw_their_shapes_and_unknown_ones_degrade_to_text() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "t", "k": "table", "p": {
		"cols": [{"id": "a", "head": "A"}, {"id": "b", "head": "B", "mono": true}],
		"rows": [
			{"id": "r1", "cells": {
				"a": {"badge": {"text": "ok", "tone": "success"}},
				"b": {"spark": {"values": [1, 2, 4], "tone": "warning"}},
			}},
			{"id": "r2", "cells": {
				"a": {"chip": {"text": "future"}},
				"b": 42,
			}},
			{"id": "r3", "cells": {"a": {"text": "x", "icon": "folder"}, "b": {"nope": 1}}},
		],
	}})]);
	pane.sync();
	let ui = &pane.app.ui;
	let cells = |row: &str| {
		ui.query_all(&format!(".sf-tbl-row[data-key=\"{row}\"] .sf-tbl-c"))
			.expect("cells")
	};
	let r1 = cells("r1");
	assert!(ui.has_class(r1[0], "c-badge"));
	assert_eq!(
		ui.text_content(ui.query_all(".sf-tbl-c.c-badge .sf-badge").expect("badge")[0]),
		"ok"
	);
	assert!(ui.has_class(r1[1], "c-spark") && ui.has_class(r1[1], "mono"));
	assert_eq!(
		ui.query_all(".sf-tbl-c.c-spark .sf-chart[data-tone=\"warning\"] .bars .b")
			.expect("bars")
			.len(),
		3
	);
	let r2 = cells("r2");
	assert_eq!(ui.text_content(r2[0]), "future", "an unknown shape reads as its text");
	assert_eq!(ui.text_content(r2[1]), "42");
	let r3 = cells("r3");
	assert!(ui.has_class(r3[0], "c-text"));
	assert_eq!(
		ui.query_all(".sf-tbl-c.c-text .sf-tbl-ic svg")
			.expect("icon")
			.len(),
		1
	);
	assert_eq!(ui.text_content(r3[0]), "x");
	assert_eq!(ui.text_content(r3[1]), "", "an unknown shape without text is empty");
	// A shape patches back to text.
	pane.frame(json!([["set", "t", {
		"cols": [{"id": "a", "head": "A"}],
		"rows": [{"id": "r1", "cells": {"a": "plain"}}],
	}]]));
	pane.sync();
	let ui = &pane.app.ui;
	let cell = ui
		.query_all(".sf-tbl-row[data-key=\"r1\"] .sf-tbl-c")
		.expect("cell")[0];
	assert!(!ui.has_class(cell, "c-badge"));
	assert_eq!(ui.text_content(cell), "plain");
}

#[test]
fn truncated_labels_sharing_a_row_fit_it_and_regrow() {
	let mut pane = Pane::new();
	let a = "alpha bravo charlie delta echo foxtrot golf";
	let b = "hotel india juliet kilo lima mike november";
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "r", "k": "row", "c": [
			{"id": "a", "k": "text", "p": {"text": a, "wrap": "none"}},
			{"id": "b", "k": "text", "p": {"text": b, "wrap": "none"}},
		]},
	]}]]));
	let shown = |pane: &mut Pane, width: f32| {
		pane.app.ui.set_viewport(width, 600.0, 1.0);
		pane.sync();
		let ui = &mut pane.app.ui;
		ui.update(ui.now);
		["a", "b"].map(|id| {
			let el = pane.el(id).expect("label drawn");
			let ui = &pane.app.ui;
			assert!(
				ui.scroll_size(el).w <= ui.client_size(el).w + 0.5,
				"{id} fits its width at {width}px"
			);
			ui.text_content(el)
		})
	};
	assert_eq!(shown(&mut pane, 800.0), [a, b], "room for both");
	let narrow = shown(&mut pane, 260.0);
	assert!(narrow[0] != a && narrow[1] != b, "both cut: {narrow:?}");
	assert_eq!(shown(&mut pane, 800.0), [a, b], "widening shows them whole again");
}

#[test]
fn clicks_resolve_actions_against_the_document() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "l", "k": "list", "c": [{"id": "i1", "k": "item", "p": {"label": "one"}}]},
		{"id": "x", "k": "text", "p": {"text": "copy me", "actions": {"click": "copy"}}},
		{"id": "y", "k": "text", "p": {"text": "run", "actions": {"click": "rerun"}}},
	]}]]));
	pane.sync();
	let (x, y) = (pane.el("x").expect("x"), pane.el("y").expect("y"));
	pane.click(x);
	pane.click(y);
	pane.sync();
	let out = pane.view.take();
	assert!(
		out.contains(&Output::Copy { text: "copy me".into(), node: Some("x".into()) }),
		"{out:?}"
	);
	assert!(
		out.contains(&Output::Event(json!({"ev": "action", "id": "y", "act": "rerun", "sf": "s1"}))),
		"{out:?}"
	);
}

/// A click action keeps a node as wide as its content, but for a list and a
/// folded question, whose rows are pressed anywhere across the column.
#[test]
fn clickable_lists_and_folded_questions_fill_their_column() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "column", "k": "col", "c": [
		{"id": "list", "k": "list", "p": {"actions": {"click": "select"}},
			"c": [{"id": "i", "k": "item", "p": {"label": "short"}}]},
		{"id": "fold", "k": "col", "p": {"role": "omp.ask.fold", "actions": {"click": "open"}},
			"c": [{"id": "f", "k": "text", "p": {"text": "short"}}]},
		{"id": "chip", "k": "row", "p": {"actions": {"click": "go"}},
			"c": [{"id": "c", "k": "text", "p": {"text": "short"}}]},
	]})]);
	let [column, list, fold, chip] = ["column", "list", "fold", "chip"].map(|id| {
		let el = pane.el(id).expect(id);
		pane.app.ui.rect(el).raw().w
	});
	assert!((list - column).abs() < 1.0, "the list: {list} of {column}");
	assert!(fold >= column, "the folded question: {fold} of {column}");
	assert!(chip < column / 2.0, "the chip: {chip} of {column}");
}

/// A row longer than its pane wraps there instead of widening the list past
/// the pane's edge, where its text was cut off.
#[test]
fn a_clickable_list_wraps_a_long_row_in_a_narrow_pane() {
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(420.0, 600.0, 1.0);
	let long = "Old hits are pruned from the front of the window on every call. ".repeat(4);
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "ov", "layer", null, {"id": "ov", "k": "overlay", "p": {
			"size": "full", "modal": true, "role": "omp.overlay.annotateText", "head": "Annotate text",
		}, "c": [{"id": "body", "k": "col", "c": [
			{"id": "pane", "k": "col", "p": {"role": "omp.review.pane", "grow": 1}, "c": [
				{"id": "lines", "k": "list", "p": {"role": "omp.review.text", "actions": {"click": "select"}}, "c": [
					{"id": "short", "k": "item", "p": {"label": "short", "value": "1"}},
					{"id": "long", "k": "item", "p": {"label": long, "value": "2"}},
				]},
			]},
		]}]}]]));
	pane.sync();
	let [column, list, short, long] = ["pane", "lines", "short", "long"].map(|id| {
		let el = pane.el(id).expect(id);
		pane.app.ui.rect(el).raw()
	});
	assert!((list.w - column.w).abs() < 1.0, "the list: {} of {}", list.w, column.w);
	assert!(long.w <= column.w, "the long row: {} of {}", long.w, column.w);
	assert!(long.h > short.h * 1.5, "it wraps: {} over {}", long.h, short.h);
}

#[test]
fn an_items_field_edits_the_row_in_its_labels_place() {
	let mut pane = Pane::new();
	pane.main(&[
		json!({"id": "options", "k": "list", "p": {"role": "omp.ask.options", "selected": "other"},
		"c": [
			{"id": "pick", "k": "item", "p": {"label": "Postgres"}},
			{"id": "other", "k": "item", "p": {"label": "Other: duckdb", "tone": "accent"}}
		]}),
	]);
	let row = pane.el("other").expect("Other row");
	let [label] = all(&pane, "[data-id='other'] .sf-item-label")[..] else {
		panic!("Other's label")
	};
	let drawn = pane.app.ui.rect(label).raw();
	assert!(all(&pane, ".sf-item-field").is_empty(), "rows without children build no field");

	pane.frame(json!([["add", "answer", "other", null,
		{"id": "answer", "k": "editor", "p": {"prompt": "Other: ", "text": "duckdb", "cursor": 6}}],
		["focus", "answer"]]));
	pane.sync();
	let editor = pane.el("answer").expect("the answer's editor");
	let [field] = all(&pane, "[data-id='other'] > .sf-item-field")[..] else {
		panic!("the field inside its own row")
	};
	assert_eq!(pane.app.ui.parent(editor), Some(field));
	assert!(pane.app.ui.has_class(label, "sf-hidden"), "the text shows once, in the field");
	assert!(pane.app.ui.has_class(row, "sel"), "the row stays the list's selection");
	let typed = pane.app.ui.rect(editor).raw();
	assert!((typed.x - drawn.x).abs() < 1.0, "the field starts where the label did");
	assert!((typed.h - drawn.h).abs() < 1.0, "one line, no well around it");

	pane.frame(json!([["del", "answer"]]));
	pane.sync();
	assert!(!pane.app.ui.has_class(label, "sf-hidden"), "the label is back");
	assert!(pane.app.ui.has_class(field, "sf-hidden"));
	assert_eq!(pane.app.ui.text_content(label), "Other: duckdb");
}

#[test]
fn only_an_enabled_other_answer_asks_for_typing() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "options", "k": "list", "p": {"role": "omp.ask.options"}, "c": [
		{"id": "a/option:0", "k": "item", "p": {"role": "omp.ask.option", "label": "Postgres"}},
		{"id": "a/other", "k": "item", "p": {"role": "omp.ask.other", "label": "Other…"}},
		{"id": "b/other", "k": "item", "p": {"role": "omp.ask.option", "label": "Other…"}},
		{"id": "c/other", "k": "item", "p": {"role": "omp.ask.check", "label": "Other…"}},
		{"id": "docs/other", "k": "item", "p": {"label": "other"}}
	]})]);
	let types = |pane: &Pane, id: &str| pane.app.ui.has_class(pane.el(id).expect("row"), "sf-types");
	for (id, typed) in [
		("a/option:0", false),
		("a/other", true),
		("b/other", true),
		("c/other", true),
		("docs/other", false),
	] {
		assert_eq!(types(&pane, id), typed, "{id}");
	}

	pane.frame(json!([["set", "c/other", {"disabled": true}]]));
	pane.sync();
	assert!(!types(&pane, "c/other"), "a disabled row opens no field");
}

#[test]
fn inline_ask_note_edits_the_option_without_choosing_it() {
	let id = "form/questions/3/options/2";
	for virtual_list in [false, true] {
		let mut pane = Pane::new();
		pane.main(&[json!({"id": "options", "k": "list",
		"p": {"role": "omp.ask.options", "virtual": virtual_list},
		"c": [
			{"id": id, "k": "item", "p": {"role": "omp.ask.check", "label": "Include logs"}},
			{"id": "locked", "k": "item", "p": {"role": "omp.ask.option", "label": "Unavailable",
				"disabled": true, "actions": {"menu": ["note"]}}},
			{"id": "unrelated", "k": "item", "p": {"label": "Document", "actions": {"menu": ["note"]}}}
		]})]);
		assert!(all(&pane, ".sf-item-note").is_empty());

		pane.frame(json!([["set", id, {"actions": {"menu": ["note"]}}]]));
		pane.sync();
		let [button] = all(&pane, "button.sf-item-note")[..] else {
			panic!("only the enabled ask option offers a note")
		};
		assert_eq!(pane.app.ui.text_content(button), "＋ Add note");
		let [label] = all(&pane, ".sf-note-row .sf-item-label")[..] else {
			panic!("note's option label")
		};
		let note_box = pane.app.ui.rect(button).raw();
		let label_box = pane.app.ui.rect(label).raw();
		assert!(
			(label_box.x - note_box.x).abs() < 1.0 && note_box.y >= label_box.y + label_box.h - 1.0
		);
		let [detail] = all(&pane, ".sf-note-row .sf-item-detail")[..] else {
			panic!("note's second line")
		};
		assert!(note_box.w < pane.app.ui.rect(detail).raw().w, "the cue does not take the row");
		let send =
			|id: &str| Output::Event(json!({"ev": "action", "id": id, "act": "note", "sf": "s1"}));
		let center = pane.middle(button);
		pane.press(center, 1);
		pane.release(center);
		pane.press(center, 2);
		pane.release(center);
		pane.sync();
		assert_eq!(pane.view.take(), [send(id)]);

		pane.frame(json!([["set", id, {"detail": ["Include ", {"t": "stderr", "s": "strong"}]}]]));
		pane.sync();
		assert_eq!(pane.app.ui.text_content(detail), "Include stderr", "shown exactly once");
		let [rich] = all(&pane, ".sf-item-note .sf-t-strong")[..] else {
			panic!("the saved note keeps its rich spans inside the edit target")
		};
		pane.click(rich);
		pane.sync();
		assert_eq!(pane.view.take(), [send(id)]);

		// The virtual pool repurposes the first row for the newly available
		// option.
		pane.frame(json!([["move", "locked", "options", id], ["set", "locked", {"disabled": false}],
			["set", id, {"actions": {"menu": []}, "detail": []}]]));
		pane.sync();
		let [button] = all(&pane, "button.sf-item-note")[..] else {
			panic!("another option remains editable while this one is editing")
		};
		assert_eq!(pane.app.ui.text_content(button), "＋ Add note");
		pane.app.ui.focus(button);
		pane.key(stencil_ui::Key::Enter);
		pane.sync();
		assert_eq!(pane.view.take(), [send("locked")]);
	}
}

#[test]
fn a_virtual_list_keeps_its_rows_through_a_prop_change() {
	let mut pane = Pane::new();
	let items: Vec<Value> = (0..40)
		.map(|i| json!({"id": format!("i{i}"), "k": "item", "p": {"label": format!("row {i}")}}))
		.collect();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "l", "k": "list", "p": {"virtual": true, "max": {"lines": 5}}, "c": items},
	]}]]));
	pane.sync();
	let rows = |pane: &Pane| pane.app.ui.query_all(".sf-item").expect("selector").len();
	assert!(rows(&pane) > 0, "the wanted rows mount");
	pane.frame(json!([["set", "l", {"selected": "i2"}]]));
	pane.sync();
	assert!(rows(&pane) > 0, "a prop change keeps the drawn rows");
	let sel = pane.app.ui.query_all(".sf-item.sel").expect("selector");
	assert_eq!(sel.len(), 1, "the selected row is drawn selected");
}

#[test]
fn a_virtual_list_grows_its_rows_to_a_second_line_a_sheet_gives_them() {
	let mut pane = Pane::new();
	#[expect(clippy::literal_string_with_formatting_args, reason = "test CSS contains braces")]
	pane.app.ui.add_sheet(
		"rows.css",
		".sf-list .sf-item{display:block}.sf-list .sf-item>span{display:block}",
	);
	let items: Vec<Value> = (0..300)
		.map(|i| {
			json!({"id": format!("i{i}"), "k": "item",
				"p": {"label": format!("row {i}"), "detail": format!("detail {i}")}})
		})
		.collect();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "l", "k": "list", "p": {"max": {"lines": 8}}, "c": items},
	]}]]));
	pane.sync();
	pane.sync();
	assert_eq!(
		pane
			.app
			.ui
			.query_all(".sf-list.virtual")
			.expect("selector")
			.len(),
		1
	);
	let ui = &pane.app.ui;
	let rows: Vec<NodeId> = ui
		.query_all(".sf-item")
		.expect("selector")
		.into_iter()
		.filter(|&r| ui.is_attached(r))
		.collect();
	let pairs: Vec<(NodeId, NodeId)> = rows
		.iter()
		.map(|&r| (r, pane.child(r, "sf-item-detail")))
		.collect();
	let ui = &mut pane.app.ui;
	let mut boxes: Vec<_> = pairs
		.into_iter()
		.map(|(r, d)| (ui.rect(r).raw(), ui.rect(d).raw()))
		.collect();
	boxes.sort_by(|a, b| a.0.y.total_cmp(&b.0.y));
	assert!(boxes.len() > 1, "rows are drawn");
	for (r, detail) in &boxes {
		assert!(
			detail.y + detail.h <= r.y + r.h + 0.5,
			"the second line is inside its row: {r:?} {detail:?}"
		);
	}
	for &[(a, _), (b, _)] in boxes.array_windows() {
		assert!(b.y >= a.y + a.h - 0.5, "rows do not overlap: {a:?} {b:?}");
	}
}

#[test]
fn a_long_list_of_other_kinds_than_items_stays_mounted() {
	let mut pane = Pane::new();
	let mut kids: Vec<Value> = (0..250)
		.map(|i| json!({"id": format!("i{i}"), "k": "item", "p": {"label": format!("row {i}")}}))
		.collect();
	kids.insert(0, json!({"id": "head", "k": "text", "p": {"text": "Today"}}));
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "l", "k": "list", "c": kids},
	]}]]));
	pane.sync();
	assert!(
		pane
			.app
			.ui
			.query_all(".sf-list.virtual")
			.expect("selector")
			.is_empty()
	);
	assert!(pane.el("head").is_some(), "the heading is drawn");
}

#[test]
fn a_cmd_click_on_a_markdown_link_opens_it() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "m", "k": "md", "p": {"text": "see [Google](https://google.com) now"}},
	]}]]));
	pane.sync();
	let a = pane.app.ui.query_all("a[href]").expect("selector");
	let [a] = a[..] else {
		panic!("one link: {a:?}")
	};
	pane.click(a);
	pane.sync();
	assert_eq!(pane.view.take(), [], "a plain click opens nothing");
	let cmd = Modifiers { primary: true, ..Modifiers::default() };
	pane.click_with(a, cmd);
	pane.sync();
	assert_eq!(pane.view.take(), [Output::Open {
		target: "https://google.com".into(),
		mods:   cmd,
	}]);
}

#[test]
fn clicking_spaced_paths_in_markdown_opens_the_whole_path() {
	for path in ["/home/me/My Docs/notes.txt", r"C:\dev\My Docs\notes.txt", r"C:/dev\ notes.txt"] {
		let shown = format!("{path}:3:2");
		let href = format!("{path}#L3C2");
		for text in [format!("Open \"{shown}\" next."), format!("Open `{shown}` next.")] {
			let mut pane = Pane::new();
			pane.plain = true;
			pane.main(&[json!({"id": "m", "k": "md", "p": {"text": text}})]);
			let links = pane.app.ui.query_all(".sf-md .sf-link").expect("selector");
			let [link] = links[..] else {
				panic!("expected one link for {text:?}")
			};
			assert_eq!(pane.app.ui.text_content(link), shown, "{text}");
			pane.view.take();
			pane.click(link);
			pane.sync();
			assert!(
				pane
					.view
					.take()
					.contains(&Output::Open { target: href.clone(), mods: Modifiers::default() }),
				"{text}"
			);
		}
	}
}

#[test]
fn clicking_a_shell_escaped_path_in_markdown_opens_the_unescaped_path() {
	for (shown, target) in [
		(
			r"~/downloads/Google\ Chrome\ for\ Testing.app",
			"~/downloads/Google Chrome for Testing.app",
		),
		(r"My\ Drafts/100%\ final.rs:3:2", "My Drafts/100%25 final.rs#L3C2"),
	] {
		for text in [format!("Open `{shown}` next."), format!("Open {shown} next.")] {
			let mut pane = Pane::new();
			pane.plain = true;
			pane.main(&[json!({"id": "m", "k": "md", "p": {"text": text}})]);
			let link = link_text(&pane, shown);
			pane.view.take();
			pane.click(link);
			pane.sync();
			assert_eq!(
				pane.view.take(),
				[Output::Open { target: target.into(), mods: Modifiers::default() }],
				"{text}"
			);
		}
	}
}

#[test]
fn plain_links_open_inline_links_on_click_but_not_node_links_or_shift_clicks() {
	let mut pane = Pane::new();
	pane.plain = true;
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "m", "k": "md", "p": {"text": "see [Google](https://google.com) now"}},
		{"id": "t", "k": "text", "p": {"text": "card", "href": "https://card.example"}},
	]}]]));
	pane.sync();
	let a = pane.app.ui.query_all("a[href]").expect("selector")[0];
	let shift = Modifiers { shift: true, ..Modifiers::default() };
	pane.click_with(a, shift);
	pane.click(pane.el("t").expect("t"));
	pane.sync();
	assert_eq!(pane.view.take(), [], "⇧-click and a node's href keep to ⌘");
	pane.click(a);
	pane.sync();
	assert_eq!(pane.view.take(), [Output::Open {
		target: "https://google.com".into(),
		mods:   Modifiers::default(),
	}]);
}

#[test]
fn leading_icons_open_single_character_mark_and_skill_links() {
	let mut pane = Pane::new();
	pane.plain = true;
	let url = "https://example.org";
	let path = "/skills/review/SKILL.md";
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "msg", "k": "md", "p": {
				"text": "✦", "marks": [{"t": "✦", "href": url, "leadingIcon": "provider:openai"}],
			}},
		]}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {
				"text": "◇", "cursor": 1, "decor": [{
					"from": 0, "to": 1, "s": "strong", "atom": true, "leadingIcon": "provider:openai",
					"richAtom": {"type": "skill", "name": "review", "path": path},
				}],
			}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	pane.view.take();
	for (label, target) in [("✦", url), ("◇", path)] {
		let link = link_text(&pane, label);
		assert_eq!(attr(&pane, link, "data-href").as_deref(), Some(target));
		let icon = all(&pane, ".sf-link .sf-leading-icon")
			.into_iter()
			.find(|&el| pane.app.ui.text_content(el) == label)
			.expect("the icon belongs to the link");
		pane.click(icon);
		pane.sync();
		assert!(
			pane
				.view
				.take()
				.contains(&Output::Open { target: target.into(), mods: Modifiers::default() })
		);
	}
}

#[test]
fn a_click_on_a_skill_chip_in_the_composer_opens_its_skill_file() {
	let mut pane = Pane::new();
	pane.plain = true;
	let skill = json!({"type": "skill", "name": "review", "path": "/skills/review/SKILL.md"});
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {
				"text": "✦ review fix it", "cursor": 15, "decor": [
					{"from": 0, "to": 8, "s": "customMessageLabel strong", "atom": true,
					 "richAtom": skill, "plain": "/skill:review"},
				],
			}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	pane.view.take();
	pane.click(link_text(&pane, "✦ review"));
	pane.sync();
	let opened: Vec<_> = pane
		.view
		.take()
		.into_iter()
		.filter(|out| matches!(out, Output::Open { .. }))
		.collect();
	assert_eq!(opened, [Output::Open {
		target: "/skills/review/SKILL.md".into(),
		mods:   Modifiers::default(),
	}]);
}

const KNOWN_CHAT: &str = "tern://omp?v=1&pane=7&session=%2Fs%2Fa.jsonl";
const OTHER_CHAT: &str = "tern://omp?v=1&pane=8&session=%2Fs%2Fb.jsonl";

fn composer_with_chats() -> Pane {
	let mention = |label: &str, url: &str, link: Option<&str>| {
		let mut atom = json!({"type": "mention", "url": url, "category": "chat", "label": label});
		if let Some(link) = link {
			atom["link"] = link.into();
		}
		atom
	};
	let mut pane = Pane::new();
	pane.plain = true;
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {
				"text": "knownother plain", "cursor": 16, "decor": [
					{"from": 0, "to": 5, "s": "accent strong", "atom": true,
					 "richAtom": mention("known", "session://a", Some(KNOWN_CHAT)), "plain": "session://a"},
					{"from": 5, "to": 10, "s": "accent strong", "atom": true,
					 "richAtom": mention("other", OTHER_CHAT, None), "plain": OTHER_CHAT},
					{"from": 11, "to": 16, "s": "accent strong", "atom": true,
					 "richAtom": mention("plain", "session://b", None), "plain": "session://b"},
				],
			}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	pane.view.take();
	pane
}

fn chat_chip(pane: &Pane, label: &str) -> NodeId {
	let ui = &pane.app.ui;
	ui.query_all(".sf-ed-text span")
		.expect("selector")
		.into_iter()
		.find(|&id| ui.text_content(id) == label)
		.expect("visible label in the draft")
}

fn opened_chats(pane: &mut Pane) -> Vec<String> {
	pane.sync();
	pane
		.view
		.take()
		.into_iter()
		.filter_map(|out| match out {
			Output::Open { target, .. } => Some(target),
			_ => None,
		})
		.collect()
}

#[test]
fn a_click_on_a_chat_chip_in_the_composer_opens_the_chat() {
	let mut pane = composer_with_chats();
	for (chip, chat) in [("known", KNOWN_CHAT), ("other", OTHER_CHAT)] {
		let el = chat_chip(&pane, chip);
		assert!(pane.app.ui.closest(el, "[title]").is_none());
		pane.click(el);
		assert_eq!(opened_chats(&mut pane), [chat], "{chip}");
	}
	pane.click(chat_chip(&pane, "plain"));
	assert!(opened_chats(&mut pane).is_empty(), "a session:// mention opens nothing in Tern");
}

#[test]
fn a_chat_chip_opens_from_the_keyboard_and_accessibility_tree() {
	use stencil_ui::{
		Key,
		a11y::accesskit::{Action, ActionRequest, Role, TreeId},
	};

	let mut pane = composer_with_chats();
	pane.plain = false;
	pane.sync();
	let known = chat_chip(&pane, "known");
	assert!(pane.app.ui.tab_focus(true));
	assert_eq!(pane.app.ui.focused(), Some(known));
	pane.key(Key::Enter);
	assert_eq!(opened_chats(&mut pane), [KNOWN_CHAT]);
	let tree = pane.app.ui.accessibility_tree(None);
	let (target, _) = tree
		.nodes
		.iter()
		.find(|(_, n)| {
			n.role() == Role::Link && n.label() == Some("other") && n.supports_action(Action::Click)
		})
		.expect("a named, actionable link");
	assert!(pane.app.ui.accessibility_action(&ActionRequest {
		action:      Action::Click,
		target_tree: TreeId::ROOT,
		target_node: *target,
		data:        None,
	}));
	assert_eq!(opened_chats(&mut pane), [OTHER_CHAT]);
}

#[test]
fn a_phone_tap_on_a_chat_chip_opens_the_chat() {
	let mut pane = composer_with_chats();
	pane.phone = true;
	pane.app.ui.set_viewport(390.0, 844.0, 1.0);
	pane.sync();
	let at = pane.app.ui.rect(chat_chip(&pane, "known")).raw().center();
	pane.tap_at(at);
	assert_eq!(opened_chats(&mut pane), [KNOWN_CHAT]);
}

#[test]
fn a_cmd_click_on_a_link_opens_it_over_its_item_or_click_action() {
	let link = |url: &str| json!([{"t": "here", "href": url}, {"t": " and more"}]);
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "l", "k": "list", "c": [{"id": "i1", "k": "item", "p": {"label": link("file:///a.rs")}}]},
		{"id": "y", "k": "text", "p": {"spans": link("https://b.example"), "actions": {"click": "rerun"}}},
	]}]]));
	pane.sync();
	let cmd = Modifiers { primary: true, alt: true, ..Modifiers::default() };
	let (item, y) = (pane.el("i1").expect("item"), pane.el("y").expect("y"));
	let label = pane
		.app
		.ui
		.children(item)
		.iter()
		.copied()
		.find(|&c| pane.app.ui.has_class(c, "sf-item-label"));
	pane.click_with(label.expect("label"), cmd);
	pane.click_with(y, cmd);
	pane.sync();
	let opened: Vec<Output> = pane
		.view
		.take()
		.into_iter()
		.filter(|out| matches!(out, Output::Open { .. }))
		.collect();
	assert_eq!(opened, [Output::Open { target: "file:///a.rs".into(), mods: cmd }, Output::Open {
		target: "https://b.example".into(),
		mods:   cmd,
	},]);
	// Without ⌘ the click runs the action.
	pane.click(y);
	pane.sync();
	assert_eq!(pane.view.take(), [Output::Event(
		json!({"ev": "action", "id": "y", "act": "rerun", "sf": "s1"})
	)]);
}

#[test]
fn back_runs_the_subagent_views_exit_action_only_while_it_is_drawn() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "x", "k": "row", "p": {"role": "omp.composer.exit", "actions": {"click": "focus:Main"}}},
	]}]]));
	pane.sync();
	assert!(pane.view.back(pane.screen.surfaces().live().expect("live")));
	pane.sync();
	assert_eq!(pane.view.take(), [Output::Event(
		json!({"ev": "action", "id": "x", "act": "focus:Main", "sf": "s1"})
	)]);
	pane.frame(json!([["del", "x"]]));
	pane.sync();
	assert!(
		!pane.view.back(pane.screen.surfaces().live().expect("live")),
		"the main session has nothing to go back from"
	);
}

#[test]
fn back_goes_up_to_the_viewed_subagents_parent_and_pop_further() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "focus", "k": "row", "p": {"role": "omp.composer.focus"}, "c": [
			{"id": "c1", "k": "text", "p": {"role": "omp.composer.crumb", "text": "AckAudit", "actions": {"click": "focus:AckAudit"}}},
			{"id": "c2", "k": "text", "p": {"role": "omp.composer.crumb", "text": "Planner", "actions": {"click": "focus:Planner"}}},
			{"id": "a", "k": "text", "p": {"role": "omp.composer.agent", "text": "Scout"}},
			{"id": "x", "k": "row", "p": {"role": "omp.composer.exit", "actions": {"click": "focus:Main"}}},
		]},
	]}]]));
	pane.sync();
	assert_eq!(View::crumbs(pane.screen.surfaces().live().expect("live")), [
		"Main", "AckAudit", "Planner"
	]);
	let act = |pane: &mut Pane| {
		pane.sync();
		pane
			.events()
			.into_iter()
			.map(|ev| ev["act"].as_str().expect("act").to_owned())
			.collect::<Vec<_>>()
	};
	assert!(pane.view.back(pane.screen.surfaces().live().expect("live")));
	assert_eq!(act(&mut pane), ["focus:Planner"], "Back goes to the parent");
	assert!(
		pane
			.view
			.pop(pane.screen.surfaces().live().expect("live"), 2)
	);
	assert_eq!(act(&mut pane), ["focus:AckAudit"]);
	assert!(
		pane
			.view
			.pop(pane.screen.surfaces().live().expect("live"), 9)
	);
	assert_eq!(act(&mut pane), ["focus:Main"], "past the root is the root");
}

/// A list row follows its item's key: an update to another item leaves it
/// (and what it drew) alone, the changed item's row alone redraws, and a
/// reorder moves the row with its item.
#[test]
fn a_picker_row_follows_its_item_and_redraws_only_when_its_item_changes() {
	let mut pane = Pane::new();
	let items = |b: &str| {
		json!([
			{"id": "a", "label": "Alpha"},
			{"id": "b", "label": b},
			{"id": "c", "label": "Gamma"},
		])
	};
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Files", "items": items("Beta"),
	}}]]));
	pane.sync();
	let row = |pane: &Pane, id: &str| all(pane, &format!("#pk-{id}"))[0];
	let drawn = |pane: &Pane, id: &str| pane.app.ui.children(row(pane, id)).to_vec();
	let (a, a_drawn) = (row(&pane, "a"), drawn(&pane, "a"));
	pane.frame(json!([["set", "pk", {"items": items("Bravo")}]]));
	pane.sync();
	assert_eq!(row(&pane, "a"), a);
	assert_eq!(drawn(&pane, "a"), a_drawn, "an unchanged item keeps its drawing");
	// The row's parts are a retained pool, patched in place: the changed
	// item shows its new label.
	let b_text = pane.app.ui.text_content(row(&pane, "b"));
	assert!(
		b_text.contains("Bravo") && !b_text.contains("Beta"),
		"the changed item redraws: {b_text:?}"
	);
	pane.frame(json!([["set", "pk", {"order": ["c", "a", "b"]}]]));
	pane.sync();
	assert_eq!(row(&pane, "a"), a, "a moved row follows its item");
	assert_eq!(drawn(&pane, "a"), a_drawn);
	assert_eq!(
		pane
			.app
			.ui
			.attr(a, "data-v")
			.and_then(|v| v.text().map(|t| t.into_owned()))
			.as_deref(),
		Some("a")
	);
}

#[test]
fn two_taps_on_a_phone_picker_row_dont_activate_it_three_times() {
	let mut pane = Pane::new();
	pane.phone = true;
	open_picker(
		&mut pane,
		json!({
			"title": "Snippets", "items": [{"id":"a","label":"Alpha"}, {"id":"b","label":"Beta"}],
			"selected": "a"
		}),
	);
	pane.pass(600.0);
	pane.events();
	let row = all(&pane, "#pk-b")[0];
	let at = pane.middle(row);
	for clicks in 1..=2 {
		pane.app.ui.handle_input(InputEvent::PointerDown {
			x: at.x,
			y: at.y,
			button: PointerButton::Primary,
			clicks,
			pointer: crate::support::FINGER,
			mods: Modifiers::default(),
		});
		pane.lift(at);
		pane.sync();
		assert_eq!(pane.events(), [
			json!({"ev":"select", "sf":"s1", "id":"pk", "item":"b"}),
			json!({"ev":"activate", "sf":"s1", "id":"pk", "item":"b"}),
		]);
	}
}

#[test]
fn picker_tree_bounds_indent_guides() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
	["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"layout": "tree", "items": [{"id": "a", "label": "Alpha", "depth": 0}],
	}}]]));
	pane.sync();
	assert_eq!(only_text(&pane, "#pk-a .pk-label"), "Alpha");
	assert!(all(&pane, "#pk-a .pk-g").is_empty());

	// Check the first excess depth before u32::MAX so an uncapped renderer
	// fails the assertion without attempting a huge allocation.
	for (depth, guides) in [(2, 2), (32, 32), (33, 32), (u32::MAX, 32), (1, 1)] {
		pane.frame(json!([["set", "pk", {
			"items": [{"id": "a", "label": "Alpha", "depth": depth}],
		}]]));
		pane.sync();
		assert_eq!(all(&pane, "#pk-a .pk-g").len(), guides, "depth {depth}");
	}
}

#[test]
fn a_select_only_phone_picker_commits_by_action_but_desktop_still_activates() {
	let mut pane = Pane::new();
	pane.phone = true;
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
	["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Snippets", "tap": "select", "selected": "a",
		"items": [{"id": "a", "label": "Alpha"}, {"id": "b", "label": "Beta", "disabled": true}],
		"actions": [{"id": "insert", "label": "Insert", "primary": true}]
	}}]]));
	pane.sync();
	pane.pass(600.0);
	pane.events();
	let event = |ev: &str, item: &str| json!({"ev": ev, "sf": "s1", "id": "pk", "item": item});
	let row = all(&pane, "#pk-a")[0];
	let at = pane.middle(row);
	pane.tap_at(at);
	pane.sync();
	assert_eq!(pane.events(), [event("select", "a")]);
	pane.press(at, 1);
	pane.release(at);
	pane.press(at, 2);
	pane.release(at);
	pane.sync();
	let clicks = pane.events();
	assert!(!clicks.is_empty() && clicks.iter().all(|e| *e == event("select", "a")), "{clicks:?}");
	let insert = all(&pane, ".pk-btn.primary")[0];
	let button = pane.middle(insert);
	pane.tap_at(button);
	pane.sync();
	assert_eq!(pane.events(), [json!({"ev":"action","sf":"s1","id":"pk","act":"insert"})]);

	pane.phone = false;
	pane.sync();
	let row = all(&pane, "#pk-a")[0];
	pane.click(row);
	pane.sync();
	assert_eq!(pane.events(), [event("activate", "a")]);

	pane.phone = true;
	pane.frame(json!([["set", "pk", {"tap": "activate"}]]));
	pane.sync();
	pane.pass(600.0);
	for (id, expected) in
		[("a", vec![event("select", "a"), event("activate", "a")]), ("b", vec![event("select", "b")])]
	{
		let row = all(&pane, &format!("#pk-{id}"))[0];
		let at = pane.middle(row);
		pane.tap_at(at);
		pane.sync();
		assert_eq!(pane.events(), expected);
	}
}

/// A picker drawn as the phone's sheet loses its phone parts (the segmented
/// scope control) when the host leaves the phone shell (an iPhone turned to
/// landscape), and gets them back when it returns.
#[test]
fn a_picker_follows_the_device_mode_between_phone_and_desktop() {
	let mut pane = Pane::new();
	pane.phone = true;
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Agents",
		"scopes": [{"id": "all", "label": "All"}, {"id": "running", "label": "Running"}],
		"scope": "all",
		"items": [{"id": "a", "label": "Alpha"}],
	}}]]));
	pane.sync();
	assert_eq!(all(&pane, ".sf-picker.ph").len(), 1, "a phone sheet on the phone");
	assert_eq!(all(&pane, ".pk-seg").len(), 1);

	pane.phone = false;
	pane.sync();
	assert!(all(&pane, ".sf-picker.ph").is_empty(), "the desktop's frame off the phone");
	assert!(all(&pane, ".pk-seg").is_empty(), "no phone scope control left unstyled");
	assert_eq!(all(&pane, "#pk-a").len(), 1, "its rows redrawn");

	pane.phone = true;
	pane.sync();
	assert_eq!(all(&pane, ".sf-picker.ph").len(), 1, "the phone sheet again");
	assert_eq!(all(&pane, ".pk-seg").len(), 1);
}

/// An update keeps the bar's buttons and the scope rows whose action or
/// scope did not change (the focused one stays focused), redraws the
/// changed ones in place, and moves the active scope without new rows.
#[test]
fn a_picker_update_keeps_its_buttons_and_scopes_and_redraws_the_changed_in_place() {
	let mut pane = Pane::new();
	let actions = |label: &str| {
		json!([
			{"id": "copy", "label": "Copy", "keys": ["alt", "enter"]},
			{"id": "open", "label": label, "primary": true, "keys": ["enter"]},
		])
	};
	let scopes = json!([{"id": "all", "label": "All"}, {"id": "mine", "label": "Mine"}]);
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Files", "items": [{"id": "a", "label": "a.rs"}],
		"actions": actions("Open"), "scopes": scopes, "scope": "all",
	}}]]));
	pane.sync();
	let buttons = all(&pane, ".pk-btn");
	let rows = all(&pane, ".pk-scope");
	assert_eq!((buttons.len(), rows.len()), (2, 2));
	let contents: Vec<Vec<NodeId>> = rows
		.iter()
		.map(|r| pane.app.ui.children(*r).to_vec())
		.collect();
	pane.app.ui.focus(buttons[0]);
	pane.frame(json!([["set", "pk", {"actions": actions("Open file"), "scope": "mine"}]]));
	pane.sync();
	assert_eq!(all(&pane, ".pk-btn"), buttons);
	assert_eq!(pane.app.ui.focused(), Some(buttons[0]));
	let labels: Vec<String> = all(&pane, ".pk-btn .lbl")
		.into_iter()
		.map(|l| pane.app.ui.text_content(l))
		.collect();
	assert_eq!(labels, ["Copy", "Open file"]);
	assert_eq!(all(&pane, ".pk-scope"), rows);
	assert_eq!(
		rows
			.iter()
			.map(|r| pane.app.ui.children(*r).to_vec())
			.collect::<Vec<_>>(),
		contents,
		"moving the active scope redraws neither row's content"
	);
	assert!(!pane.app.ui.has_class(rows[0], "on"));
	assert!(pane.app.ui.has_class(rows[1], "on"));
}

/// A locked scope's click still asks the program to sign in — the kit binds
/// no click for a disabled tab — without selecting it: the delegated `scope`
/// action fires and the active mark stays put.
#[test]
fn a_locked_scope_click_asks_the_program_without_selecting_it() {
	let mut pane = Pane::new();
	// At 800px the sheet is 752px wide and folds the column into a menu.
	pane.app.ui.set_viewport(1100.0, 600.0, 1.0);
	let scopes = json!([
		{"id": "all", "label": "All"},
		{"id": "google", "label": "Google", "disabled": "sign in to Google"},
	]);
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Models", "items": [{"id": "m", "label": "Model"}],
		"scopes": scopes, "scope": "all",
	}}]]));
	pane.sync();
	pane.events();
	let rows = all(&pane, ".pk-scope");
	assert_eq!(rows.len(), 2);
	let (open, locked) = (rows[0], rows[1]);
	assert!(pane.app.ui.has_class(open, "on"), "the active scope is chosen");
	assert!(pane.app.ui.has_class(locked, "dis"), "the locked scope is disabled");
	assert!(pane.app.ui.box_size(locked).w > 0.0, "the scope column is visible");
	assert_eq!(pane.app.ui.text_content(locked), "Google");
	pane.click(locked);
	assert!(
		pane.events().iter().any(|e| *e
			== json!({"ev": "action", "id": "pk", "act": "scope", "value": "google", "sf": "s1"})),
		"the locked scope's click still asks the program to sign in"
	);
	assert!(
		pane.app.ui.has_class(open, "on") && !pane.app.ui.has_class(locked, "on"),
		"the locked scope is not selected"
	);
}

/// Switching tabs keeps each tab's element and content, so a focused tab
/// (and every other tab's hover) survives the switch; only the active mark
/// moves.
#[test]
fn a_picker_tab_change_keeps_each_tab_and_its_content() {
	let mut pane = Pane::new();
	let tabs = json!([
		{"id": "all", "label": "All", "count": 3},
		{"id": "mine", "label": "Mine", "count": 7},
	]);
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Files", "items": [{"id": "a", "label": "a.rs"}],
		"tabs": tabs, "tab": "all",
	}}]]));
	pane.sync();
	let drawn = |pane: &Pane| {
		all(pane, ".pk-tab")
			.into_iter()
			.map(|t| (t, pane.app.ui.children(t).to_vec()))
			.collect::<Vec<_>>()
	};
	let before = drawn(&pane);
	assert_eq!(before.len(), 2);
	pane.app.ui.focus(before[0].0);
	pane.frame(json!([["set", "pk", {"tab": "mine"}]]));
	pane.sync();
	let after = drawn(&pane);
	assert_eq!(after, before, "each tab keeps its element and content");
	assert_eq!(pane.app.ui.focused(), Some(before[0].0), "the focused tab keeps focus");
	assert!(pane.app.ui.has_class(after[1].0, "on"), "the active tab is marked");
	assert!(!pane.app.ui.has_class(after[0].0, "on"), "the old active tab is unmarked");
}

/// A picker tab click goes through the kit list's `Select`, turned into the
/// picker's `tab` action.
#[test]
fn a_picker_tab_click_emits_its_action_through_the_kit_list() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Files", "items": [{"id": "a", "label": "a.rs"}],
		"tabs": [{"id": "all", "label": "All"}, {"id": "mine", "label": "Mine"}],
		"tab": "all",
	}}]]));
	pane.sync();
	let tabs = all(&pane, ".pk-tab");
	assert_eq!(tabs.len(), 2);
	pane.click(tabs[1]);
	assert_eq!(pane.events(), [
		json!({"ev": "action", "id": "pk", "act": "tab", "value": "mine", "sf": "s1"})
	]);
}

/// Moving the strip's selection keeps each chip's element and content; only
/// the `sel` class moves.
#[test]
fn a_picker_strip_selection_keeps_each_chip_and_its_content() {
	let mut pane = Pane::new();
	let strip = |sel: &str| {
		json!({
			"label": "Filters", "selected": sel,
			"items": [
				{"id": "notes", "label": "Notes", "on": true},
				{"id": "code", "label": "Code"},
			],
		})
	};
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Files", "items": [{"id": "a", "label": "a.rs"}],
		"strip": strip("notes"),
	}}]]));
	pane.sync();
	let chips = all(&pane, ".pk-schip");
	assert_eq!(chips.len(), 2);
	let contents: Vec<Vec<NodeId>> = chips
		.iter()
		.map(|c| pane.app.ui.children(*c).to_vec())
		.collect();
	pane.frame(json!([["set", "pk", {"strip": strip("code")}]]));
	pane.sync();
	assert_eq!(all(&pane, ".pk-schip"), chips, "each chip keeps its element");
	assert_eq!(
		chips
			.iter()
			.map(|c| pane.app.ui.children(*c).to_vec())
			.collect::<Vec<_>>(),
		contents,
		"each chip keeps its content"
	);
	assert!(pane.app.ui.has_class(chips[1], "sel"), "the selected chip is marked");
	assert!(!pane.app.ui.has_class(chips[0], "sel"), "the old selection is unmarked");
}

/// A tool head line keeps every run and its content when a props pass
/// leaves the line's inputs alone (here the running timer), and redraws the
/// one run whose input changed.
#[test]
fn a_tool_line_keeps_a_run_and_its_content_when_its_data_is_unchanged() {
	let props = |took: f64, title: &str| {
		json!({
			"name": "bash", "status": "done", "title": title, "took": took,
			"target": "ls -la", "targetKind": "command",
			"meta": ["1.2s"], "note": "ok",
		})
	};
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "t", "k": "tool", "p": props(1200.0, "Run")})]);
	pane.sync();
	let head = pane.child(pane.el("t").expect("tool drawn"), "sf-tool-head");
	let line = pane.child(head, "sf-tool-line");
	let runs = pane.app.ui.children(line).to_vec();
	let title = pane.child(line, "sf-tool-title");
	assert!(runs.len() >= 3);
	pane.frame(json!([["set", "t", props(1500.0, "Run")]]));
	pane.sync();
	assert_eq!(pane.app.ui.children(line).to_vec(), runs, "the line keeps its runs");
	assert_eq!(pane.child(line, "sf-tool-title"), title, "a run keeps its element");
	pane.frame(json!([["set", "t", props(1500.0, "Ran")]]));
	pane.sync();
	assert_eq!(pane.app.ui.text_content(pane.child(line, "sf-tool-title")), "Ran");
	assert_eq!(pane.app.ui.children(line).len(), runs.len(), "only the title run is redrawn");
}

#[test]
fn a_picker_update_keeps_a_scrolled_list_where_it_is() {
	let mut pane = Pane::new();
	let items = |cost: f64| -> Vec<Value> {
		(0..60)
			.map(
				|i| json!({"id": format!("a{i}"), "label": format!("Agent {i}"), "facts": {"cost": cost}}),
			)
			.collect()
	};
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Agents", "size": "lg", "layout": "rows",
		"items": items(0.1), "selected": "a0",
	}}]]));
	pane.sync();
	let list = {
		let ui = &pane.app.ui;
		ui.nodes
			.iter()
			.map(|(id, _)| id)
			.find(|id| ui.is_attached(*id) && ui.has_class(*id, "pk-scroll"))
			.expect("the list is drawn")
	};
	pane
		.app
		.ui
		.scroll_to(list, 0.0, 600.0, ScrollBehavior::Instant);
	pane.sync();
	let row_at = |pane: &Pane| {
		pane.app.ui.offset_in(all(pane, "#pk-a17")[0], list)[1] - pane.app.ui.node(list).scroll[1]
	};
	let before = row_at(&pane);
	assert!(before >= 0.0 && before < pane.app.ui.client_size(list).h, "the row is visible");
	pane.frame(json!([["set", "pk", {"items": items(0.2)}]]));
	pane.sync();
	assert_eq!(row_at(&pane), before, "a cost tick keeps the visible row in place");
	pane.frame(json!([["set", "pk", {"itemsAdd": [{"id": "new", "label": "Fresh event"}],
		"order": std::iter::once("new".to_owned()).chain((0..60).map(|i| format!("a{i}"))).collect::<Vec<_>>()}]]));
	pane.sync();
	assert_eq!(row_at(&pane), before, "prepending keeps the visible row in place");
	pane.frame(json!([["set", "pk", {"selected": "a1"}]]));
	pane.sync();
	let selected = all(&pane, "#pk-a1")[0];
	let selected = pane.app.ui.rect(selected).raw();
	let viewport = pane.app.ui.rect(list).raw();
	assert!(
		selected.y >= viewport.y && selected.bottom() <= viewport.bottom(),
		"the new selection is revealed"
	);
}

#[test]
fn a_repeated_picker_id_keeps_its_first_slot_and_latest_label() {
	// omp's /effort can list "off" both before and after "auto".
	let mut pane = Pane::new();
	let items = json!([
		{"id": "off", "label": "Disabled"}, {"id": "auto", "label": "Auto"},
		{"id": "off", "label": "Off"}, {"id": "low", "label": "Low"}
	]);
	open_picker(&mut pane, json!({"items": items, "selected": "off"}));

	assert_eq!(only_text(&pane, ".pk-count"), "3");
	assert_eq!(only_text(&pane, "#pk-off .pk-label"), "Off");
	let [off, auto, low] =
		["#pk-off", "#pk-auto", "#pk-low"].map(|sel| pane.app.ui.rect(all(&pane, sel)[0]).raw());
	assert!(off.bottom() <= auto.y && auto.bottom() <= low.y);
}

#[test]
fn a_picker_keeps_the_first_explicit_position_even_across_groups() {
	for order in [
		json!(["off", "auto", "off", "low"]),
		json!([
			{"group": "first", "label": "First"}, "off", "auto",
			{"group": "second", "label": "Second"}, "off", "low"
		]),
	] {
		let mut pane = Pane::new();
		let items = json!([
			{"id": "low", "label": "Low"}, {"id": "auto", "label": "Auto"},
			{"id": "off", "label": "Off"}
		]);
		open_picker(&mut pane, json!({"items": items, "order": order, "selected": "off"}));

		assert_eq!(only_text(&pane, ".pk-count"), "3");
		let [off, auto, low] =
			["#pk-off", "#pk-auto", "#pk-low"].map(|sel| pane.app.ui.rect(all(&pane, sel)[0]).raw());
		assert!(off.bottom() <= auto.y && auto.bottom() <= low.y);
		if order[0].is_object() {
			assert_eq!(all(&pane, ".pk-gl").len(), 2);
		}
	}
}

#[test]
fn a_picker_filtered_in_place_draws_each_row_at_its_own_slot() {
	// Typing in omp's /history: the rows mounted stay `0..n` while the
	// items under them change, and a row whose item left must not stack
	// on the row after it.
	let mut pane = Pane::new();
	let items = |ids: &[&str]| -> Vec<Value> {
		ids.iter()
			.map(|id| json!({"id": id, "label": format!("Prompt {id}")}))
			.collect()
	};
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "History", "size": "md", "layout": "rows",
		"items": items(&["a", "b", "c", "d"]), "selected": "a",
	}}]]));
	pane.sync();
	pane.frame(json!([["set", "pk", {
		"query": "x", "items": items(&["c", "x", "a", "y"]), "selected": "c",
	}]]));
	pane.sync();
	let ui = &pane.app.ui;
	let rows = all(&pane, ".pk-rows")
		.into_iter()
		.find(|&id| ui.is_attached(id))
		.expect("the rows are drawn");
	let tops: Vec<f32> = ["c", "x", "a", "y"]
		.iter()
		.map(|id| ui.offset_in(all(&pane, &format!("#pk-{id}"))[0], rows)[1])
		.collect();
	assert!(
		tops.array_windows().all(|&[a, b]| b - a >= 20.0),
		"each row sits below the one before: {tops:?}"
	);
}

#[test]
fn a_picker_list_grown_taller_draws_rows_to_its_new_bottom() {
	// omp's /model opened in a pane split in two, then the split closes:
	// only the pane's height changes, and the list under the rows drawn
	// for the short pane must fill in.
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(800.0, 300.0, 1.0);
	let items: Vec<Value> = (0..80)
		.map(|i| json!({"id": format!("m{i}"), "label": format!("Model {i}")}))
		.collect();
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Models", "size": "lg", "layout": "rows", "items": items, "selected": "m0",
	}}]]));
	pane.sync();
	let list = {
		let ui = &pane.app.ui;
		ui.nodes
			.iter()
			.map(|(id, _)| id)
			.find(|id| ui.is_attached(*id) && ui.has_class(*id, "pk-scroll"))
			.expect("the list is drawn")
	};
	// How far down the list the rows shown reach, and the list's height.
	let reach = |pane: &Pane| {
		let ui = &pane.app.ui;
		let bottom = ui
			.nodes
			.iter()
			.map(|(id, _)| id)
			.filter(|&id| {
				ui.is_attached(id) && ui.has_class(id, "pk-row") && !ui.has_class(id, "sf-hidden")
			})
			.map(|row| ui.offset_in(row, list)[1] + ui.box_size(row).h)
			.fold(0.0_f32, f32::max);
		(bottom, ui.client_size(list).h)
	};
	let (short_bottom, short_h) = reach(&pane);
	assert!(short_bottom >= short_h, "the short list is filled: {short_bottom} < {short_h}");
	pane.app.ui.set_viewport(800.0, 900.0, 1.0);
	pane.sync();
	let (bottom, h) = reach(&pane);
	assert!(h > short_h, "the list grew: {h} vs {short_h}");
	assert!(bottom >= h, "rows reach the grown list's bottom: {bottom} < {h}");
}

/// A rows picker's props showing entries `at…at + n` (ids `s<index>`) of a
/// list `size` long.
fn windowed_picker(at: usize, n: usize, size: usize, selected: &str) -> Value {
	let ids: Vec<String> = (at..at + n).map(|i| format!("s{i}")).collect();
	let items: Vec<Value> = ids
		.iter()
		.map(|id| json!({"id": id, "label": format!("Session {id}")}))
		.collect();
	json!({
		"title": "Sessions", "size": "lg", "layout": "rows", "items": items, "order": ids,
		"selected": selected, "window": {"at": at, "size": size},
	})
}

/// Opens picker `pk` with `props`, its rows mounted as a host's window
/// wants them, and returns its list scroller and rows.
fn open_picker(pane: &mut Pane, props: Value) -> (NodeId, NodeId) {
	pane.app.ui.set_lazy(true);
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": props}]]));
	pane.sync();
	let ui = &pane.app.ui;
	let find = |class: &str| {
		ui.nodes
			.iter()
			.map(|(id, _)| id)
			.find(|id| ui.is_attached(*id) && ui.has_class(*id, class))
			.expect("the list is drawn")
	};
	(find("pk-scroll"), find("pk-rows"))
}

/// The `range` events queued since the last take, as `(from, to)`.
fn ranges(pane: &mut Pane) -> Vec<(u64, u64)> {
	pane
		.events()
		.into_iter()
		.filter(|ev| ev["ev"] == "range")
		.map(|ev| {
			assert_eq!(ev["id"], "pk");
			(ev["from"].as_u64().expect("from"), ev["to"].as_u64().expect("to"))
		})
		.collect()
}

#[test]
fn a_windowed_picker_lays_out_the_whole_list_and_reveals_its_selection() {
	let mut pane = Pane::new();
	let (list, rows) = open_picker(&mut pane, windowed_picker(1000, 50, 5000, "s1020"));
	let sel = all(&pane, "#pk-s1020")[0];
	let ui = &mut pane.app.ui;
	let row_h = ui.box_size(sel).h;
	assert!(
		ui.scroll_size(list).h >= 5000.0 * row_h,
		"the list runs 5000 rows long: {} for rows {row_h} tall",
		ui.scroll_size(list).h
	);
	let top = ui.offset_in(sel, rows)[1];
	assert!((top - 1020.0 * row_h).abs() < 1.0, "row 1020 sits at {top}");
	let (selected, viewport) = (ui.rect(sel).raw(), ui.rect(list).raw());
	assert!(
		selected.y >= viewport.y && selected.bottom() <= viewport.bottom() + 0.5,
		"the selection is revealed: {selected:?} in {viewport:?}"
	);
	assert!(ui.has_class(sel, "sel"));
	assert!(
		ranges(&mut pane).iter().all(|&(from, _)| from >= 900),
		"no rows mounted before the reveal are asked for"
	);
}

#[test]
fn scrolling_a_windowed_picker_into_placeholders_asks_once_for_the_mounted_span() {
	let mut pane = Pane::new();
	let (list, _) = open_picker(&mut pane, windowed_picker(0, 50, 5000, "s0"));
	assert_eq!(ranges(&mut pane), [], "the rows in sight are loaded");
	let row_h = pane.app.ui.box_size(all(&pane, "#pk-s0")[0]).h;
	pane
		.app
		.ui
		.scroll_to(list, 0.0, 2000.0 * row_h, ScrollBehavior::Instant);
	pane.sync();
	let asked = ranges(&mut pane);
	let [(from, to)] = asked[..] else {
		panic!("one range asked: {asked:?}")
	};
	assert!(from <= 2000 && to > 2000, "the span reaches the rows in sight: {from}..{to}");
	let pending = all(&pane, ".pk-row.pend");
	assert_eq!(pending.len() as u64, to - from, "the span is the rows mounted");
	assert!(
		pending
			.iter()
			.all(|&row| pane.app.ui.node(row).attr("data-pk".into()).is_none()),
		"placeholders take no clicks"
	);
	pane.sync();
	pane.frame(json!([["set", "pk", {"title": "Sessions again"}]]));
	pane.sync();
	assert_eq!(ranges(&mut pane), [], "the span asked for last is not asked again");
}

#[test]
fn a_windowed_picker_asks_again_after_a_filled_span_leaves_the_window() {
	let mut pane = Pane::new();
	let home = windowed_picker(0, 50, 100_000, "s0");
	let (list, _) = open_picker(&mut pane, home.clone());
	let scroll = |pane: &mut Pane, y| {
		pane.app.ui.scroll_to(list, 0.0, y, ScrollBehavior::Instant);
		pane.sync();
	};
	let end = pane.app.ui.scroll_size(list).h;
	scroll(&mut pane, end);
	let asked = ranges(&mut pane);
	let [(from, to)] = asked[..] else {
		panic!("expected one request at the end: {asked:?}")
	};
	assert_eq!(to, 100_000);
	let fill = |pane: &mut Pane, count| {
		let rows = windowed_picker(from as usize, count, 100_000, "s0");
		pane.frame(json!([["set", "pk", rows]]));
		pane.sync();
	};
	let count = (to - from) as usize;
	fill(&mut pane, count - 1);
	assert!(ranges(&mut pane).is_empty(), "no repeat while a row is outstanding");
	fill(&mut pane, count);
	assert!(all(&pane, ".pk-row.pend").is_empty());
	// Home supplies its own rows in the same frame, before the next layout.
	pane
		.app
		.ui
		.scroll_to(list, 0.0, 0.0, ScrollBehavior::Instant);
	pane.frame(json!([["set", "pk", home]]));
	pane.sync();
	assert!(ranges(&mut pane).is_empty(), "Home was supplied without a request");
	scroll(&mut pane, end);
	assert_eq!(ranges(&mut pane), asked);
	fill(&mut pane, count);
	assert_eq!(all(&pane, "#pk-s99999").len(), 1);
}

#[test]
fn shrinking_a_windowed_picker_retires_a_request_past_its_new_end() {
	let mut pane = Pane::new();
	let home = windowed_picker(0, 50, 5000, "s0");
	let (list, _) = open_picker(&mut pane, home.clone());
	let end = pane.app.ui.scroll_size(list).h;
	let tail = |pane: &mut Pane| {
		pane
			.app
			.ui
			.scroll_to(list, 0.0, end, ScrollBehavior::Instant);
		pane.sync();
		ranges(pane)
	};
	let asked = tail(&mut pane);
	assert!(matches!(asked.as_slice(), [(_, 5000)]));
	// The filter cuts off the unanswered tail. Clearing it restores the
	// original size without asking for any rows in between.
	pane.frame(json!([["set", "pk", windowed_picker(0, 50, 50, "s0")]]));
	pane.sync();
	pane
		.app
		.ui
		.scroll_to(list, 0.0, 0.0, ScrollBehavior::Instant);
	pane.frame(json!([["set", "pk", home]]));
	pane.sync();
	assert!(ranges(&mut pane).is_empty());
	assert_eq!(tail(&mut pane), asked);
}

#[test]
fn a_windowed_picker_moving_its_window_is_no_new_row_set() {
	let mut pane = Pane::new();
	let (list, rows) = open_picker(&mut pane, windowed_picker(0, 50, 5000, "s0"));
	let row_h = pane.app.ui.box_size(all(&pane, "#pk-s0")[0]).h;
	pane
		.app
		.ui
		.scroll_to(list, 0.0, 20.0 * row_h, ScrollBehavior::Instant);
	pane.sync();
	let row_at = |pane: &Pane| {
		let ui = &pane.app.ui;
		ui.offset_in(all(pane, "#pk-s25")[0], rows)[1] - ui.node(list).scroll[1]
	};
	let before = row_at(&pane);
	let arriving = |pane: &Pane| {
		all(pane, ".pk-row")
			.into_iter()
			.filter(|&row| {
				let ui = &pane.app.ui;
				ui.is_attached(row) && (ui.has_class(row, "arr-a") || ui.has_class(row, "arr-b"))
			})
			.count()
	};
	// The selection leaves the window as it moves down the list.
	pane.frame(json!([["set", "pk", windowed_picker(10, 50, 5000, "s0")]]));
	pane.sync();
	assert_eq!(arriving(&pane), 0, "the rows do not arrive again");
	assert_eq!(row_at(&pane), before, "the list stays where it was scrolled");
	assert!(all(&pane, "#pk-s0").is_empty() && all(&pane, ".pk-selbar.sf-hidden").len() == 1);
	// Another list (a query) is a new row set.
	pane.frame(json!([["set", "pk", windowed_picker(10, 50, 4000, "s10")]]));
	pane.sync();
	assert!(arriving(&pane) > 0, "a new list arrives");
}

#[test]
fn a_windowed_pickers_count_reads_the_whole_list() {
	let mut pane = Pane::new();
	open_picker(&mut pane, windowed_picker(0, 50, 5000, "s0"));
	assert_eq!(only_text(&pane, ".pk-count"), "5,000");
	pane.frame(json!([["set", "pk", {"total": 6000}]]));
	pane.sync();
	assert_eq!(only_text(&pane, ".pk-count"), "5,000 of 6,000");
}

#[test]
fn a_reveal_in_a_sheet_scrolls_the_sheet_to_the_node() {
	let mut pane = Pane::new();
	let prose = "A step of the plan, long enough to wrap across the sheet.\n\n".repeat(12);
	let sections: Vec<Value> = (1..=4)
		.map(|i| {
			json!({"id": format!("0.split/body/s{i}"), "k": "md", "p": {"text": format!("## Section {i}\n\n{prose}")}})
		})
		.collect();
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "ov", "layer", null, {"id": "ov", "k": "overlay", "p": {
			"anchor": "center", "size": "lg", "modal": true, "role": "omp.overlay.planReview", "head": "Plan",
		}, "c": [{"id": "0", "k": "col", "p": {"gap": "md"}, "c": [
			{"id": "0.split", "k": "row", "p": {"gap": "lg", "align": "start"}, "c": [
				{"id": "0.split/body", "k": "col", "p": {"role": "omp.plan.body", "grow": 1, "gap": "md"}, "c": sections},
			]},
		]}]}]]));
	pane.sync();
	let body = pane.el("0.split/body").expect("the body is drawn");
	let s3 = pane.el("0.split/body/s3").expect("the section is drawn");
	assert!(pane.app.ui.max_scroll(body)[1] > 0.0, "the plan overflows its body");
	assert_eq!(pane.app.ui.node(body).scroll[1], 0.0);
	pane.frame(json!([["reveal", "0.split/body/s3", "start"]]));
	pane.sync();
	let (top, scroll) = (pane.app.ui.offset_in(s3, body)[1], pane.app.ui.node(body).scroll[1]);
	assert!(
		top > 0.0 && (scroll - top).abs() < 1.0,
		"the section's top at the body's: {scroll} vs {top}"
	);
}

#[test]
fn a_screen_reveal_scrolls_to_a_block_its_window_left_out() {
	// The rewind page (a screen surface) opens on a long session at the turn
	// it picked, far below the first window `main` mounts at its top.
	let mut pane = Pane::new();
	pane
		.app
		.ui
		.add_sheet("screen.css", ".sf-main{height:500px;overflow-y:auto;scroll-padding-top:100px}");
	pane
		.screen
		.feed(&apc("o", &json!({"id": "s2", "mode": "screen"})));
	let blocks: Vec<Value> = (0..200)
		.map(
			|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}\nmore")}}),
		)
		.collect();
	pane.screen.feed(&apc(
		"f",
		&json!({"sf": "s2", "s": 1, "ops": [
			["add", "main", "s2", null, {"id": "main", "k": "col", "c": blocks}],
			["reveal", "t150", "start"],
		]}),
	));
	let main = {
		let ui = &pane.app.ui;
		ui.nodes
			.iter()
			.map(|(id, _)| id)
			.find(|&id| ui.is_attached(id) && ui.has_class(id, "sf-main"))
			.expect("main is drawn")
	};
	// As the host drives a cover: the viewport is `main`'s own scroll.
	pane.app.ui.set_lazy(true);
	for _ in 0..4 {
		pane.sync();
	}
	let el = pane.el("t150").expect("the revealed block is drawn");
	let ui = &pane.app.ui;
	let at = ui.offset_in(el, main)[1] - ui.node(main).scroll[1];
	assert!((at - 100.0).abs() < 1.0, "the block sits at the scroll padding: {at}");
	assert!(pane.el("t0").is_none(), "the window left the top");
}

#[test]
fn rewind_scrolls_to_the_new_pick_without_another_reveal() {
	let mut pane = Pane::new();
	pane
		.app
		.ui
		.add_sheet("screen.css", ".sf-main{height:320px;overflow-y:auto}");
	pane
		.screen
		.feed(&apc("o", &json!({"id":"s2","mode":"screen","role":"omp.rewind"})));
	let blocks: Vec<_> = (0..160)
		.map(|i| {
			json!({"id":format!("r{i}"),"k":"col","c":[
				{"id":format!("t{i}"),"k":"text","p":{"text":format!("Reply {i}\nmore")}}
			]})
		})
		.collect();
	pane.screen.feed(&apc(
		"f",
		&json!({"sf":"s2","s":1,"ops":[
			["add","main","s2",null,{"id":"main","k":"col","c":blocks}],
			["set","t159",{"mark":"pick"}],["reveal","t159","end"]
		]}),
	));
	pane.app.ui.set_lazy(true);
	for (seq, (from, to)) in [(159, 158), (158, 12), (12, 159)].into_iter().enumerate() {
		for _ in 0..4 {
			pane.sync();
		}
		pane.screen.feed(&apc(
			"f",
			&json!({"sf":"s2","s":seq+2,"ops":[
				["set",format!("t{from}"),{"mark":null}],["set",format!("t{to}"),{"mark":"pick"}]
			]}),
		));
		for _ in 0..4 {
			pane.sync();
		}
		let el = pane
			.el(&format!("t{to}"))
			.expect("the outlined part is mounted");
		let main = all(&pane, ".sf-main")[0];
		let ui = &pane.app.ui;
		let top = ui.offset_in(el, main)[1] - ui.node(main).scroll[1];
		assert!(
			top >= -1.0 && top + ui.node(el).layout().height <= ui.node(main).layout().height + 1.0,
			"pick {to} is outside the viewport at {top}"
		);
	}
}

#[test]
fn a_screen_reveal_near_the_end_reaches_a_block_its_neighbours_outgrew() {
	// The rewind page opening on a long session's last turns: by the
	// blocks' estimates the turn sits within the last screenful, but the
	// blocks mounted there measure far taller, and anchoring the line above
	// them pushed the turn out of the window for good.
	let mut pane = Pane::new();
	pane.app.ui.add_sheet(
		"screen.css",
		".sf-main{height:500px;overflow-y:auto}.sf-main>.sf{min-height:300px}",
	);
	pane
		.screen
		.feed(&apc("o", &json!({"id": "s2", "mode": "screen"})));
	let blocks: Vec<Value> = (0..200)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}")}}))
		.collect();
	pane.screen.feed(&apc(
		"f",
		&json!({"sf": "s2", "s": 1, "ops": [
			["add", "main", "s2", null, {"id": "main", "k": "col", "c": blocks}],
			["reveal", "t196", "start"],
		]}),
	));
	let main = {
		let ui = &pane.app.ui;
		ui.nodes
			.iter()
			.map(|(id, _)| id)
			.find(|&id| ui.is_attached(id) && ui.has_class(id, "sf-main"))
			.expect("main is drawn")
	};
	pane.app.ui.set_lazy(true);
	for _ in 0..4 {
		pane.sync();
	}
	let el = pane.el("t196").expect("the revealed block is drawn");
	let ui = &pane.app.ui;
	let at = ui.offset_in(el, main)[1] - ui.node(main).scroll[1];
	assert!(at.abs() < 1.0, "the block sits at the top: {at}");
}

#[test]
fn a_screen_reveal_reaches_a_node_added_with_it_below_a_page_that_fit() {
	// A block's render replacing a page shorter than the pane with a long
	// one, then revealing a post far down it (a forum's redirect to a
	// thread): the fit drawing the long page runs the reveal while `main`'s
	// committed range is still the short page's.
	let mut pane = Pane::new();
	pane
		.app
		.ui
		.add_sheet("screen.css", ".sf-main{height:500px;overflow-y:auto}");
	pane
		.screen
		.feed(&apc("o", &json!({"id": "s2", "mode": "screen"})));
	pane.screen.feed(&apc(
		"f",
		&json!({"sf": "s2", "s": 1, "ops": [
			["add", "main", "s2", null, {"id": "main", "k": "col", "c": [
				{"id": "page", "k": "col", "c": [
					{"id": "thanks", "k": "text", "p": {"text": "Thank you for posting!"}},
				]},
			]}],
		]}),
	));
	let main = {
		let ui = &pane.app.ui;
		ui.nodes
			.iter()
			.map(|(id, _)| id)
			.find(|&id| ui.is_attached(id) && ui.has_class(id, "sf-main"))
			.expect("main is drawn")
	};
	pane.app.ui.set_lazy(true);
	pane.sync();
	assert_eq!(pane.app.ui.max_scroll(main)[1], 0.0, "the short page fits");
	let mut ops = vec![json!(["del", "thanks"])];
	ops.extend((0..40).map(|i| {
		let id = format!("p{i}");
		let text = format!("post {i}\nquote\nreply");
		json!(["add", id, "page", null, {"id": id, "k": "text", "p": {"text": text}}])
	}));
	pane
		.screen
		.feed(&apc("f", &json!({"sf": "s2", "s": 2, "ops": ops})));
	pane
		.screen
		.feed(&apc("f", &json!({"sf": "s2", "s": 3, "ops": [["reveal", "p20", "start"]]})));
	for _ in 0..4 {
		pane.sync();
	}
	let el = pane.el("p20").expect("the revealed post is drawn");
	let ui = &pane.app.ui;
	let at = ui.offset_in(el, main)[1] - ui.node(main).scroll[1];
	assert!(ui.node(main).scroll[1] > 0.0, "main scrolled down the long page");
	assert!(at.abs() < 1.0, "the post sits at the top: {at}");
}

#[test]
fn a_picker_update_does_not_regrow_its_bars() {
	let mut pane = Pane::new();
	let item = |ctx: f64| json!([{"id": "a", "label": "Agent", "facts": {"ctx": ctx}}]);
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Agents", "size": "lg", "layout": "rows",
		"columns": [{"id": "ctx", "head": "Ctx", "format": "bar"}],
		"items": item(0.1),
	}}]]));
	pane.sync();
	let fill = |pane: &Pane| {
		let ui = &pane.app.ui;
		ui.nodes
			.iter()
			.find(|(id, _)| ui.is_attached(*id) && ui.has_class(*id, "pk-meter"))
			.map(|(id, _)| ui.children(id)[0])
			.expect("the bar is drawn")
	};
	assert!(pane.app.ui.has_class(fill(&pane), "grow"), "the first show grows in");
	pane.frame(json!([["set", "pk", {"items": item(0.4)}]]));
	pane.sync();
	assert!(!pane.app.ui.has_class(fill(&pane), "grow"), "an update jumps to the value");
}

#[test]
fn a_picker_preview_follows_the_focused_section() {
	// omp's /copy: → focuses the turn's blocks below its whole message in
	// the preview, ↑/↓ walk them.
	let mut pane = Pane::new();
	let prose = "A line of the answer, long enough to wrap in the preview.\n\n".repeat(30);
	let section = |id: String, text: String| json!({"id": id, "k": "md", "p": {"role": "omp.picker.block", "text": text}});
	let mut sections = vec![section("whole".to_owned(), prose)];
	sections.extend((0..4).map(|i| section(format!("b{i}"), format!("block {i}"))));
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Copy", "size": "lg", "layout": "timeline", "preview": "side",
		"items": [{"id": "t", "label": "Turn"}], "selected": "t", "focus": "list",
	}, "c": sections}]]));
	pane.sync();
	let pv = {
		let ui = &pane.app.ui;
		ui.nodes
			.iter()
			.map(|(id, _)| id)
			.find(|id| ui.is_attached(*id) && ui.has_class(*id, "pk-pv"))
			.expect("the preview is drawn")
	};
	assert!(pane.app.ui.max_scroll(pv)[1] > 0.0, "the whole message overflows the preview");
	assert_eq!(pane.app.ui.node(pv).scroll[1], 0.0);
	let shown = |pane: &Pane, id: &str| {
		let ui = &pane.app.ui;
		let el = pane.el(id).expect("the block is drawn");
		let top = ui.offset_in(el, pv)[1] - ui.node(pv).scroll[1];
		top >= 0.0 && top + ui.box_size(el).h <= ui.client_size(pv).h + 0.5
	};
	assert!(!shown(&pane, "b0"), "the blocks start below the fold");
	pane.frame(json!([["set", "pk", {"focus": "preview"}],
		["set", "b0", {"role": "omp.picker.block.focused"}]]));
	pane.sync();
	assert!(shown(&pane, "b0"), "→ brings the focused block into view");
	pane.app.ui.scroll_to(pv, 0.0, 0.0, ScrollBehavior::Instant);
	pane.frame(json!([["set", "pk", {"subtitle": "Pick a block"}]]));
	pane.sync();
	assert_eq!(pane.app.ui.node(pv).scroll[1], 0.0, "an update keeps a wheel-scrolled preview");
	pane.frame(json!([["set", "b0", {"role": "omp.picker.block"}],
		["set", "b3", {"role": "omp.picker.block.focused"}]]));
	pane.sync();
	assert!(shown(&pane, "b3"), "↓ follows the focus");
}

#[test]
fn a_picker_keeps_the_scope_and_tab_the_keys_move_to_in_sight() {
	// omp's /model: ↓ walks the providers column past its bottom, alt+→
	// the kind chips past the row's end.
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(1100.0, 600.0, 1.0);
	let scopes = |count: u64| -> Vec<Value> {
		(0..40)
			.map(|i| json!({"id": format!("p{i}"), "label": format!("provider {i}"), "group": "Providers", "count": count}))
			.collect()
	};
	let tabs: Vec<Value> = (0..12)
		.map(|i| json!({"id": format!("t{i}"), "label": format!("Category {i}"), "count": 10}))
		.collect();
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Models", "size": "lg", "layout": "rows", "focus": "scopes",
		"scopes": scopes(1), "scope": "p0", "tabs": tabs, "tab": "t0",
		"items": [{"id": "m", "label": "Model"}], "selected": "m",
	}}]]));
	pane.sync();
	let attached = |pane: &Pane, class: &str| {
		let ui = &pane.app.ui;
		ui.nodes
			.iter()
			.map(|(id, _)| id)
			.find(|&id| ui.is_attached(id) && ui.has_class(id, class))
			.expect("drawn")
	};
	let column = attached(&pane, "pk-scopes");
	// Whether the active child of `scroller` shows whole in it.
	let shown = |pane: &Pane, scroller: NodeId| {
		let ui = &pane.app.ui;
		// The active tab is a kit tab button: the tab row's scroller is the list
		// itself, the scope column's scroller holds it.
		let on = ui
			.children(scroller)
			.iter()
			.copied()
			.chain(
				ui.children(scroller)
					.iter()
					.flat_map(|&kid| ui.children(kid).iter().copied()),
			)
			.find(|&c| ui.has_class(c, "on"))
			.expect("an active child");
		let (Vec2 { x, y }, Vec2 { x: left, y: top }) =
			(ui.offset_in(on, scroller), ui.node(scroller).scroll);
		let (size, view) = (ui.box_size(on), ui.client_size(scroller));
		x >= left && x + size.w <= left + view.w + 0.5 && y >= top && y + size.h <= top + view.h + 0.5
	};
	assert!(pane.app.ui.max_scroll(column)[1] > 0.0, "the providers overflow the column");
	let row = attached(&pane, "pk-tabs-in");
	assert!(pane.app.ui.max_scroll(row)[0] > 0.0, "the chips overflow the row");
	pane.frame(json!([["set", "pk", {"scope": "p30", "tab": "t11"}]]));
	pane.sync();
	assert!(shown(&pane, column), "the column follows the scope down");
	assert!(shown(&pane, attached(&pane, "pk-tabs-in")), "the row follows the tab along");
	pane
		.app
		.ui
		.scroll_to(column, 0.0, 0.0, ScrollBehavior::Instant);
	pane.frame(json!([["set", "pk", {"scopes": scopes(2)}]]));
	pane.sync();
	assert_eq!(pane.app.ui.node(column).scroll[1], 0.0, "new counts keep a column scrolled by hand");
}

#[test]
fn every_agent_row_shows_its_model_chip_whatever_its_name() {
	// omp's agent hub beside its status scopes and preview: a row whose
	// name ran a few characters longer dropped its model chip while its
	// neighbours kept theirs. The lowest-priority fact columns give way
	// instead, so every row names its model.
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(1280.0, 800.0, 1.0);
	let item = |id: &str| {
		json!({"id": id, "label": id, "mono": true, "dot": "pending",
			"detail": "Implement managed-profile delta campaign gates and contract tests",
			"badges": [{"text": "TASK", "title": "Model role"}],
			"chips": [{"text": "gpt-6.2-sol", "dot": "thinkingMedium"}],
			"facts": {"cost": "$0.199", "time": 98_000, "req": 11, "tools": 25, "tok": 67_200, "ctx": 0.23}})
	};
	let names = ["Controller", "CampaignFreeze", "GoPolicy", "PairedReport"];
	let scopes: Vec<Value> = ["All", "Running", "Done", "Parked"]
		.into_iter()
		.map(|label| json!({"id": label.to_lowercase(), "label": label, "count": 4}))
		.collect();
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Agents", "size": "lg", "layout": "rows", "preview": "side",
		"scopes": scopes, "scope": "all",
		"columns": [
			{"id": "cost", "head": "Cost", "format": "price", "priority": 6},
			{"id": "time", "head": "Time", "format": "elapsed", "priority": 5},
			{"id": "req", "head": "Req", "format": "num", "priority": 2},
			{"id": "tools", "head": "Tools", "format": "num", "priority": 1},
			{"id": "tok", "head": "Tok", "format": "num", "priority": 3},
			{"id": "ctx", "head": "Ctx", "format": "bar", "priority": 4}],
		"items": names.map(item), "selected": "Controller",
	}}]]));
	pane.sync();
	let ui = &pane.app.ui;
	let one = |selector: &str| {
		let found: Vec<NodeId> = all(&pane, selector)
			.into_iter()
			.filter(|&id| ui.is_attached(id))
			.collect();
		let [el] = found[..] else {
			panic!("one {selector}: {found:?}");
		};
		el
	};
	for name in names {
		let tags = one(&format!("#pk-{name} .pk-tags"));
		let chip = one(&format!("#pk-{name} .pk-chip"));
		let at = ui.offset_in(chip, tags);
		let (x, y) = (at.x, at.y);
		assert!(
			y < 0.5 && x + ui.box_size(chip).w <= ui.box_size(tags).w + 0.5,
			"{name}'s model chip shows on its line (at {x},{y} in a {}px strip)",
			ui.box_size(tags).w
		);
	}
	let sheet = one(".sf-picker");
	assert!(
		!ui.has_class(sheet, "h0") && !ui.has_class(sheet, "h1"),
		"cost and time stay: only lower-priority columns give way"
	);
}

#[test]
fn a_section_focused_while_the_preview_is_hidden_shows_once_it_widens() {
	let mut pane = Pane::new();
	// Too narrow a sheet hides the preview (`pv-hide`).
	pane.app.ui.set_viewport(500.0, 600.0, 1.0);
	let prose = "A line of the answer, long enough to wrap in the preview.\n\n".repeat(30);
	let section = |id: String, text: String| json!({"id": id, "k": "md", "p": {"role": "omp.picker.block", "text": text}});
	let mut sections = vec![section("whole".to_owned(), prose)];
	sections.extend((0..4).map(|i| section(format!("b{i}"), format!("block {i}"))));
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Copy", "size": "lg", "layout": "timeline", "preview": "side",
		"items": [{"id": "t", "label": "Turn"}], "selected": "t", "focus": "list",
	}, "c": sections}]]));
	pane.sync();
	let pv = {
		let ui = &pane.app.ui;
		ui.nodes
			.iter()
			.map(|(id, _)| id)
			.find(|id| ui.is_attached(*id) && ui.has_class(*id, "pk-pv"))
			.expect("the preview is drawn")
	};
	assert!(!pane.app.ui.node(pv).layout().has_box, "the narrow sheet hides its preview");
	pane.frame(json!([["set", "pk", {"focus": "preview"}],
		["set", "b0", {"role": "omp.picker.block.focused"}]]));
	pane.sync();
	// Widened, the preview shows the section focused meanwhile.
	pane.app.ui.set_viewport(800.0, 600.0, 1.0);
	pane.sync();
	let ui = &pane.app.ui;
	let view_h = ui.client_size(pv).h;
	assert!(view_h > 0.0, "the wide sheet shows its preview");
	let el = pane.el("b0").expect("the block is drawn");
	let top = ui.offset_in(el, pv)[1] - ui.node(pv).scroll[1];
	assert!(
		top >= 0.0 && top + ui.box_size(el).h <= view_h + 0.5,
		"the focused block ({top}) is in the preview's view ({view_h})"
	);
}

/// The host find's current match in a view (`tern_surface::find`).
mod find {
	use stencil_ui::{NodeKind, gfx};
	use tern_surface::find::{Hit, Query};

	use super::*;

	/// Occurrence `nth` of `query` in node `id`.
	fn hit(id: &str, query: &str, nth: usize) -> Hit {
		Hit {
			id:         id.to_owned(),
			occurrence: Some((Query::new(query).expect("a query"), nth)),
		}
	}

	/// The viewport rects of the drawn `div.sf-find-mark`s.
	fn marks(pane: &mut Pane) -> Vec<gfx::Rect> {
		let ui = &mut pane.app.ui;
		let els: Vec<NodeId> = ui
			.nodes
			.iter()
			.filter(|&(id, _)| ui.is_attached(id) && ui.has_class(id, "sf-find-mark"))
			.map(|(id, _)| id)
			.collect();
		els.into_iter().map(|el| ui.rect(el).raw()).collect()
	}

	/// The drawn text from the left edge of `r` to the end of its text node.
	fn text_at(pane: &Pane, r: gfx::Rect) -> String {
		let ui = &pane.app.ui;
		let at = ui
			.text_position_at(Vec2::new(r.x + 1.0, r.center().y))
			.expect("text under the mark");
		match &ui.node(at.node).kind {
			NodeKind::Text(text) => text[at.offset..].to_owned(),
			NodeKind::Element(_) => String::new(),
		}
	}

	#[test]
	fn a_match_deep_in_a_long_answer_is_marked_and_measured_where_it_is() {
		let mut pane = Pane::new();
		let mut text = (0..30).fold(String::new(), |mut s, i| {
			let _ = writeln!(s, "Paragraph {i} says nothing.\n");
			s
		});
		text.push_str("The **needle** sits here, and another needle.");
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "a", "k": "md", "p": {"text": text}},
		]}]]));
		pane.sync();
		pane
			.view
			.set_hit(&mut pane.app.ui, Some(hit("a", "NEEDLE", 1)));
		pane.sync();
		let (top, h) = pane.view.hit_offset().expect("measured by the fit");
		let answer = pane.el("a").expect("answer drawn");
		let answer = pane.app.ui.rect(answer).raw();
		assert!(top > answer.h * 0.9 && h < answer.h / 10.0, "{top}+{h} in {answer:?}");
		let marks = marks(&mut pane);
		assert_eq!(marks.len(), 1, "one line");
		assert!(text_at(&pane, marks[0]).starts_with("needle."), "the second occurrence");
	}

	/// The phone's text menu finds a selection by its Markdown source, so a
	/// match crossing markup is marked over its text there; elsewhere its
	/// node is ringed.
	#[test]
	fn a_match_crossing_markup_is_marked_on_the_phone_and_ringed_elsewhere() {
		for phone in [false, true] {
			let mut pane = Pane::new();
			pane.phone = phone;
			pane.main(&[json!({"id": "a", "k": "md", "p": {"text": "Run **both** jobs"}})]);
			pane.sync();
			pane
				.view
				.set_hit(&mut pane.app.ui, Some(hit("a", "**both** jobs", 0)));
			pane.sync();
			let ringed = !all(&pane, ".sf-hit").is_empty();
			assert_eq!((ringed, marks(&mut pane).is_empty()), (!phone, !phone), "phone: {phone}");
		}
	}

	#[test]
	fn a_match_in_a_collapsed_tool_opens_it_once() {
		let mut pane = Pane::new();
		let output = format!("{}the needle", "line\n".repeat(20));
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "t", "k": "tool", "p": {"name": "bash", "title": "Bash", "status": "done",
				"collapsible": true, "collapsed": true, "preview": {"lines": 3}, "key": "call-1"}, "c": [
				{"id": "t.out", "k": "text", "p": {"text": output}},
			]},
		]}]]));
		pane.sync();
		let tool = pane.el("t").expect("tool drawn");
		assert!(pane.app.ui.has_class(tool, "clamped"), "the needle starts clamped away");
		pane
			.view
			.set_hit(&mut pane.app.ui, Some(hit("t.out", "needle", 0)));
		pane.sync();
		assert!(!pane.app.ui.has_class(tool, "collapsed"), "the match opens its tool");
		assert_eq!(pane.view.take(), [Output::Event(
			json!({"ev": "toggle", "id": "t", "key": "call-1", "collapsed": false, "sf": "s1"})
		)]);
		pane.sync();
		let marks = marks(&mut pane);
		assert_eq!(marks.len(), 1);
		assert!(text_at(&pane, marks[0]).starts_with("needle"));
		let shown = pane.app.ui.rect(tool).raw();
		assert!(marks[0].y + marks[0].h <= shown.y + shown.h, "inside the opened tool");
		// Folded again by the user, it stays folded for the same match.
		let head = pane.child(tool, "sf-tool-head");
		pane.click(head);
		pane.sync();
		pane.sync();
		assert!(pane.app.ui.has_class(tool, "collapsed"));
	}

	#[test]
	fn a_match_on_a_folded_thought_step_opens_it_and_a_repeat_marks_its_head() {
		let mut pane = Pane::new();
		let still = "Still writing the needle...";
		let text = format!("The needle is cold.\n\n{still}\n\n{still}\n\nDone.");
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "t", "k": "section", "p": {"role": "omp.thinking", "head": "Thought for 4s",
				"collapsible": true, "collapsed": false}, "c": [
				{"id": "reason", "k": "md", "p": {"text": text}},
			]},
		]}]]));
		pane.sync();
		let steps = all(&pane, "[data-id='reason'] .sf-step");
		let open = |pane: &Pane, step: NodeId| pane.app.ui.has_class(step, "sf-step-open");
		assert!(!open(&pane, steps[0]) && !open(&pane, steps[1]));
		pane
			.view
			.set_hit(&mut pane.app.ui, Some(hit("reason", "needle", 0)));
		pane.sync();
		assert!(open(&pane, steps[0]), "the match opens its step");
		pane.sync();
		let first = marks(&mut pane);
		assert_eq!(first.len(), 1);
		assert!(text_at(&pane, first[0]).starts_with("needle is cold"));
		// The repeat's occurrence shows in the head that says it.
		pane
			.view
			.set_hit(&mut pane.app.ui, Some(hit("reason", "needle", 2)));
		pane.sync();
		assert!(open(&pane, steps[1]));
		pane.sync();
		let repeat = marks(&mut pane);
		assert_eq!(repeat.len(), 1);
		assert!(text_at(&pane, repeat[0]).starts_with("needle..."));
	}

	#[test]
	fn a_match_virtualized_away_is_marked_once_it_mounts() {
		let mut pane = Pane::new();
		let blocks: Vec<Value> = (0..400)
			.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}")}}))
			.collect();
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
		pane.sync_range(0.0, 300.0);
		pane
			.view
			.set_hit(&mut pane.app.ui, Some(hit("t399", "block 399", 0)));
		pane.sync_range(0.0, 300.0);
		assert!(pane.el("t399").is_none());
		assert_eq!(pane.view.hit_offset(), None, "nothing measured while not drawn");
		let height = pane.view.height(&mut pane.app.ui);
		pane.sync_range(height - 300.0, height);
		pane.sync_range(height - 300.0, height);
		let block = pane.el("t399").expect("mounted at the end");
		let block = pane.app.ui.rect(block).raw();
		let marks = marks(&mut pane);
		assert_eq!(marks.len(), 1, "marked once drawn");
		assert!((marks[0].y - block.y).abs() < 1.0, "{marks:?} on {block:?}");
		let rect = pane.view.hit_rect(&mut pane.app.ui).expect("measured");
		assert!((rect.y - marks[0].y).abs() < 0.5, "{rect:?} vs {marks:?}");
	}

	#[test]
	fn a_match_in_a_table_row_out_of_sight_is_placed_for_the_host_and_marked_in_its_row() {
		let mut pane = Pane::new();
		let rows: Vec<Value> = (0..300)
			.map(|i| {
				let name = if i == 250 {
					String::from("needle.rs")
				} else {
					format!("row {i}")
				};
				json!({"id": format!("r{i}"), "cells": {"name": name, "size": "1 KB"}})
			})
			.collect();
		let table = json!({"id": "t", "k": "table", "p": {
			"cols": [{"id": "name", "head": "Name"}, {"id": "size", "head": "Size"}],
			"rows": rows,
		}});
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [table]}]]));
		let doc = pane
			.screen
			.surfaces()
			.iter()
			.next()
			.expect("a surface")
			.doc();
		let text = stencil_term::searchable_text(doc.get("t").expect("the table"));
		assert_eq!(
			Query::new("NEEDLE")
				.expect("a query")
				.find_in(&text)
				.count(),
			1
		);
		assert!(text.starts_with("Name\nSize\nrow 0\n1 KB\n"), "{text:.40}");
		pane.clip(300.0);
		pane.sync();
		pane
			.view
			.set_hit(&mut pane.app.ui, Some(hit("t", "needle", 0)));
		pane.sync();
		// The pane around `main` is the host's to scroll: a view moving it
		// hides its content from the host's own scrolling.
		assert_eq!(pane.scroll_top(), 0.0, "the host's scroller left alone");
		let (top, _) = pane.view.hit_offset().expect("where the row will be");
		assert!(top > 300.0, "out of the host's sight: {top}");
		pane.scroll_to(top - 100.0);
		for _ in 0..3 {
			pane.sync();
		}
		let marks = marks(&mut pane);
		assert_eq!(marks.len(), 1, "{marks:?}");
		assert!(text_at(&pane, marks[0]).starts_with("needle.rs"));
		let rect = pane.view.hit_rect(&mut pane.app.ui).expect("measured");
		assert!((rect.y - marks[0].y).abs() < 0.5, "{rect:?} vs {marks:?}");
	}

	#[test]
	fn a_diff_match_out_of_sight_mounts_its_row_once_the_host_scrolls_there() {
		let mut pane = Pane::new();
		let added = (0..2000).fold(String::new(), |mut s, i| {
			let _ = writeln!(s, "+let x{i} = {i};");
			s
		});
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "d", "k": "diff", "p": {"text": format!("@@ -0,0 +1,2000 @@\n{added}"),
				"mode": "unified"}},
		]}]]));
		pane.clip(300.0);
		pane.sync();
		pane
			.view
			.set_hit(&mut pane.app.ui, Some(hit("d", "x1500 =", 0)));
		pane.sync();
		// Not mounted yet: the row's estimated place stands for the match.
		let (top, _) = pane.view.hit_offset().expect("where the row will be");
		pane.scroll_to(top - 150.0);
		for _ in 0..3 {
			pane.sync();
		}
		let marks = marks(&mut pane);
		assert_eq!(marks.len(), 1, "{marks:?}");
		assert!(text_at(&pane, marks[0]).starts_with("x1500 ="));
	}

	#[test]
	fn a_code_match_out_of_sight_leaves_its_rows_following_the_viewport() {
		let mut pane = Pane::new();
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "src", "k": "code", "p": {"text": rust_lines(400), "numbers": true}},
		]}]]));
		pane.clip(300.0);
		pane.scroll_end();
		pane.sync();
		// Whether the drawn rows cover the part of the lines in the host's
		// viewport.
		let covered = |pane: &mut Pane| {
			let rows = code_rows(pane, "src");
			let (Some(&first), Some(&last)) = (rows.first(), rows.last()) else {
				return false;
			};
			let ui = &mut pane.app.ui;
			let (view, lines) = (ui.rect(pane.host).raw(), ui.parent(first).map(|l| ui.rect(l).raw()));
			let Some(lines) = lines else {
				return false;
			};
			let (first, last) = (ui.rect(first).raw(), ui.rect(last).raw());
			first.y <= view.y.max(lines.y)
				&& last.y + last.h >= (view.y + view.h).min(lines.y + lines.h)
		};
		pane
			.view
			.set_hit(&mut pane.app.ui, Some(hit("src", "x100 =", 0)));
		pane.sync();
		// The host puts the match mid-viewport, rows above it in sight.
		let (top, _) = pane.view.hit_offset().expect("where the row will be");
		pane.scroll_to(top - 150.0);
		for _ in 0..3 {
			pane.sync();
		}
		let marks = marks(&mut pane);
		assert_eq!(marks.len(), 1, "{marks:?}");
		assert!(text_at(&pane, marks[0]).starts_with("x100 ="));
		assert!(covered(&mut pane), "every row in sight draws: {:?}", code_shown(&pane, "src"));
		// Scrolled away with the match still current, the rows follow.
		pane.scroll_to(0.0);
		for _ in 0..3 {
			pane.sync();
		}
		assert!(covered(&mut pane), "the top draws: {:?}", code_shown(&pane, "src"));
	}
}

/// `el` node `id` with `props` and `children`.
fn el(id: &str, props: Value, children: &[Value]) -> Value {
	json!({"id": id, "k": "el", "p": props, "c": children})
}

/// A control (`input`) node.
fn input(id: &str, ty: &str, props: Value) -> Value {
	let mut p = json!({"tag": "input", "type": ty});
	for (k, v) in props.as_object().expect("props") {
		p[k] = v.clone();
	}
	el(id, p, &[])
}

impl Pane {
	/// Attribute `name` of node `id`'s element, as text.
	fn attr(&self, id: &str, name: &str) -> Option<String> {
		let el = self.el(id).expect("drawn");
		self
			.app
			.ui
			.attr(el, name)
			.and_then(|v| v.text())
			.map(|v| v.into_owned())
	}

	/// Whether control `id` is drawn checked.
	fn checked(&self, id: &str) -> bool {
		let on = self.attr(id, "checked").is_some();
		assert_eq!(self.attr(id, "aria-checked").as_deref(), Some(if on { "true" } else { "false" }));
		on
	}

	/// Sends program stylesheet `name` (`css` null removes it).
	fn sheet(&mut self, name: &str, css: Option<&str>) {
		self
			.screen
			.feed(&apc("s", &json!({"sf": "s1", "name": name, "css": css})));
	}
}

#[test]
fn an_el_draws_its_tag_classes_allowed_attrs_and_text_before_its_children() {
	let mut pane = Pane::new();
	pane.main(&[el(
		"p",
		json!({"tag": "p", "class": "lead sf-card wide", "text": "Hello ", "attrs": {
			"data-k": 1, "aria-hidden": true, "role": "note", "colspan": 2,
			"data-id": "x", "data-role": "x", "aria-label": "x", "onclick": "x", "style": "x",
		}}),
		&[el("k", json!({"tag": "em", "text": "world"}), &[])],
	)]);
	let ui = &pane.app.ui;
	let p = pane.el("p").expect("drawn");
	assert_eq!(ui.node(p).tag(), Some(Tag::P));
	assert!(ui.has_class(p, "sf-el") && ui.has_class(p, "lead") && ui.has_class(p, "wide"));
	assert!(!ui.has_class(p, "sf-card"), "the view's classes are not the program's");
	for (name, value) in [
		("data-k", Some("1")),
		("aria-hidden", Some("true")),
		("role", Some("note")),
		("colspan", Some("2")),
	] {
		assert_eq!(pane.attr("p", name).as_deref(), value, "{name}");
	}
	assert_eq!(pane.attr("p", "data-id").as_deref(), Some("p"), "the view's attributes stay");
	for name in ["data-role", "aria-label", "onclick", "style"] {
		assert_eq!(pane.attr("p", name), None, "{name}");
	}
	let kid = pane.el("k").expect("child drawn");
	assert_eq!(ui.node(kid).tag(), Some(Tag::Em));
	assert_eq!(ui.children(p).len(), 2);
	assert_eq!(ui.children(p)[1], kid, "the text comes first");
	assert_eq!(ui.text_content(p), "Hello world");
	// New props patch the element: dropped classes and attributes go.
	pane.frame(json!([["set", "p", {"class": "wide", "attrs": {"role": "note"}, "text": "Hi "}]]));
	pane.sync();
	let ui = &pane.app.ui;
	assert_eq!(pane.el("p"), Some(p));
	assert!(!ui.has_class(p, "lead") && ui.has_class(p, "wide") && ui.has_class(p, "sf-el"));
	assert_eq!(pane.attr("p", "data-k"), None);
	assert_eq!(ui.text_content(p), "Hi world");
	// Another tag is another element.
	pane.frame(json!([["set", "p", {"tag": "section"}]]));
	pane.sync();
	let section = pane.el("p").expect("redrawn");
	assert_ne!(section, p);
	assert_eq!(pane.app.ui.node(section).tag(), Some(Tag::Section));
	assert_eq!(pane.app.ui.text_content(section), "Hi world");
}

#[test]
fn native_el_input_echo_keeps_caret_and_document_identity() {
	let mut pane = Pane::new();
	pane.main(&[input("name", "text", json!({"value":"ab"}))]);
	let el = pane.el("name").unwrap();
	assert_eq!(pane.app.ui.node(el).tag(), Some(Tag::Input));
	pane.app.ui.focus(el);
	pane.app.ui.select_input_range(el, 1, 1);
	pane
		.app
		.ui
		.handle_input(stencil_ui::InputEvent::Text("é".into()));
	let edits = pane.events();
	assert!(
		edits
			.iter()
			.any(|e| e["ev"] == "change" && e["value"] == "aéb" && e["caret"] == 3)
	);
	pane.frame(json!([["set","name",{"value":"aéb"}]]));
	pane.sync();
	assert_eq!(pane.el("name"), Some(el));
	assert_eq!(pane.app.ui.node(el).input().caret(), 3);
}

#[test]
fn an_unknown_el_tag_draws_a_div_reported_once_per_version() {
	let mut pane = Pane::new();
	pane.main(&[el("s", json!({"tag": "script", "text": "x"}), &[]), input("t", "file", json!({}))]);
	assert_eq!(pane.app.ui.node(pane.el("s").expect("drawn")).tag(), Some(Tag::Div));
	assert_eq!(pane.app.ui.node(pane.el("t").expect("drawn")).tag(), Some(Tag::Div));
	assert_eq!(pane.events(), [
		json!({"ev": "error", "id": "s", "msg": "unknown el tag script", "sf": "s1"}),
		json!({"ev": "error", "id": "t", "msg": "unknown el tag input type file", "sf": "s1"}),
	]);
	pane.cell = Size::new(7.5, 18.0);
	pane.sync();
	assert_eq!(pane.events(), [] as [Value; 0], "a redraw of the same version reports nothing");
	pane.frame(json!([["set", "s", {"class": "x"}]]));
	pane.sync();
	assert_eq!(pane.events(), [
		json!({"ev": "error", "id": "s", "msg": "unknown el tag script", "sf": "s1"})
	]);
}

#[test]
fn a_checkbox_click_flips_it_and_reports_a_change() {
	let mut pane = Pane::new();
	pane.main(&[el("f", json!({"tag": "form"}), &[input(
		"c",
		"checkbox",
		json!({"name": "notify", "value": "yes"}),
	)])]);
	let c = pane.el("c").expect("drawn");
	assert_eq!(pane.app.ui.node(c).tag(), Some(Tag::Span), "never a focusable field");
	assert_eq!(pane.attr("c", "role").as_deref(), Some("checkbox"));
	assert!(!pane.checked("c"));
	pane.click(c);
	assert!(pane.checked("c"), "flipped at once");
	pane.sync();
	assert_eq!(pane.events(), [json!({"ev": "change", "id": "c", "name": "notify", "value": "yes",
		"checked": true, "values": {"notify": true}, "sf": "s1"})]);
	pane.click_id("c");
	assert!(!pane.checked("c"));
	assert_eq!(pane.events(), [json!({"ev": "change", "id": "c", "name": "notify", "value": "yes",
		"checked": false, "values": {"notify": false}, "sf": "s1"})]);
}

#[test]
fn a_radio_click_unchecks_its_group_in_its_own_form() {
	let mut pane = Pane::new();
	pane.main(&[
		el("f1", json!({"tag": "form"}), &[
			input("r1", "radio", json!({"name": "size", "value": "s", "checked": true})),
			input("r2", "radio", json!({"name": "size", "value": "l"})),
		]),
		el("f2", json!({"tag": "form"}), &[input(
			"r3",
			"radio",
			json!({"name": "size", "value": "x", "checked": true}),
		)]),
	]);
	assert!(pane.checked("r1") && !pane.checked("r2") && pane.checked("r3"));
	pane.click_id("r2");
	assert!(!pane.checked("r1") && pane.checked("r2"));
	assert!(pane.checked("r3"), "another form's radios are another group");
	assert_eq!(pane.events(), [json!({"ev": "change", "id": "r2", "name": "size", "value": "l",
		"checked": true, "values": {"size": "l"}, "sf": "s1"})]);
	pane.click_id("r2");
	assert!(pane.checked("r2"), "a checked radio stays checked");
	assert_eq!(pane.events(), [] as [Value; 0]);
}

#[test]
fn equal_radio_keys_under_labels_report_the_selected_submit_value() {
	let mut pane = Pane::new();
	let radio = |id: &str, value: &str| {
		input(
			id,
			"radio",
			json!({
				"key": "r", "name": "size", "value": value, "checked": value == "m"
			}),
		)
	};
	pane.main(&[el("form", json!({"tag": "form"}), &[
		el("small", json!({"tag": "label", "key": "s", "text": "Small"}), &[radio("rs", "s")]),
		el("medium", json!({"tag": "label", "key": "m", "text": "Medium"}), &[radio("rm", "m")]),
		el("large", json!({"tag": "label", "key": "l", "text": "Large"}), &[radio("rl", "l")]),
		el(
			"submit",
			json!({"tag": "button", "text": "Continue", "actions": {"click": "submit"}}),
			&[],
		),
	])]);
	assert!(!pane.checked("rs") && pane.checked("rm") && !pane.checked("rl"));
	pane.click_id("rl");
	assert!(!pane.checked("rs") && !pane.checked("rm") && pane.checked("rl"));
	assert_eq!(pane.events(), [json!({
		"ev": "change", "id": "rl", "name": "size", "value": "l",
		"checked": true, "values": {"size": "l"}, "sf": "s1"
	})]);
	pane.click_id("submit");
	assert_eq!(pane.events(), [json!({
		"ev": "action", "id": "submit", "act": "submit", "values": {"size": "l"}, "sf": "s1"
	})]);
	// A control rebuilt under its original label keeps the user's choice.
	pane.frame(json!([["del", "rl"], ["add", "rl2", "large", null, radio("rl2", "l")]]));
	pane.sync();
	assert!(!pane.checked("rs") && !pane.checked("rm") && pane.checked("rl2"));
	pane.click_id("submit");
	assert_eq!(pane.events(), [json!({
		"ev": "action", "id": "submit", "act": "submit", "values": {"size": "l"}, "sf": "s1"
	})]);
	// A program change still resets the whole radio group.
	pane.frame(json!([["set", "rm", {"checked": false}]]));
	pane.sync();
	pane.frame(json!([["set", "rm", {"checked": true}]]));
	pane.sync();
	assert!(!pane.checked("rs") && pane.checked("rm") && !pane.checked("rl2"));
	pane.click_id("submit");
	assert_eq!(pane.events(), [json!({
		"ev": "action", "id": "submit", "act": "submit", "values": {"size": "m"}, "sf": "s1"
	})]);
}

#[test]
fn a_label_click_flips_its_first_control() {
	let mut pane = Pane::new();
	pane.main(&[el("l", json!({"tag": "label", "text": "Large"}), &[
		input("a", "checkbox", json!({})),
		input("b", "checkbox", json!({"aria": "Other"})),
	])]);
	let label_id = pane.attr("l", "id").expect("the label has an id");
	assert_eq!(pane.attr("a", "aria-labelledby"), Some(label_id), "named by its label");
	assert_eq!(pane.attr("b", "aria-labelledby"), None, "named by its aria");
	assert_eq!(pane.attr("b", "aria-label").as_deref(), Some("Other"));
	pane.click_id("l");
	assert!(pane.checked("a") && !pane.checked("b"));
	assert_eq!(pane.events(), [
		json!({"ev": "change", "id": "a", "value": "on", "checked": true, "sf": "s1"})
	]);
	// A click on the second control is that control's alone.
	pane.click_id("b");
	assert!(pane.checked("a") && pane.checked("b"));
}

#[test]
fn a_change_of_checked_replaces_the_local_state() {
	let mut pane = Pane::new();
	pane.main(&[
		input("c", "checkbox", json!({"key": "notify"})),
		input("r1", "radio", json!({"name": "size", "value": "s", "checked": true})),
		input("r2", "radio", json!({"name": "size", "value": "m"})),
		input("r3", "radio", json!({"name": "size", "value": "l"})),
	]);
	pane.click_id("c");
	pane.frame(json!([["set", "c", {"class": "focused"}]]));
	pane.sync();
	assert!(pane.checked("c"), "other props leave the user's flip");
	// The program mirrors the change, then resets it.
	pane.frame(json!([["set", "c", {"checked": true}]]));
	pane.sync();
	pane.frame(json!([["set", "c", {"checked": false}]]));
	pane.sync();
	assert!(!pane.checked("c"), "the program's state wins once it changes");
	pane.click_id("r3");
	assert!(!pane.checked("r1") && !pane.checked("r2") && pane.checked("r3"));
	// The program picks another radio without mirroring the click first.
	pane.frame(json!([["set", "r1", {"checked": false}], ["set", "r2", {"checked": true}]]));
	pane.sync();
	assert!(
		!pane.checked("r1") && pane.checked("r2") && !pane.checked("r3"),
		"a radio set to true resets its group"
	);
}

#[test]
fn a_click_inside_a_form_carries_its_values() {
	let mut pane = Pane::new();
	let click = json!({"click": "submit"});
	pane.main(&[
		el("f", json!({"tag": "form"}), &[
			input("s", "radio", json!({"name": "size", "value": "s"})),
			input("l", "radio", json!({"name": "size", "value": "l"})),
			input("n", "checkbox", json!({"name": "notify", "checked": true})),
			input("ta", "checkbox", json!({"name": "tags", "value": "a", "checked": true})),
			input("tb", "checkbox", json!({"name": "tags", "value": "b"})),
			input("tc", "checkbox", json!({"name": "tags", "value": "c", "checked": true})),
			input("off", "checkbox", json!({"name": "off", "checked": true, "disabled": true})),
			input("anon", "checkbox", json!({"checked": true})),
			el("go", json!({"tag": "button", "text": "Go", "actions": click}), &[]),
		]),
		el("out", json!({"tag": "button", "text": "Out", "actions": click}), &[]),
	]);
	assert!(pane.attr("off", "disabled").is_some());
	pane.click_id("go");
	assert_eq!(pane.events(), [json!({"ev": "action", "id": "go", "act": "submit",
		"values": {"size": null, "notify": true, "tags": ["a", "c"]}, "sf": "s1"})]);
	pane.click_id("off");
	assert!(pane.checked("off"), "a disabled control does not flip");
	pane.click_id("l");
	pane.click_id("tb");
	pane.events();
	pane.click_id("go");
	assert_eq!(pane.events(), [json!({"ev": "action", "id": "go", "act": "submit",
		"values": {"size": "l", "notify": true, "tags": ["a", "b", "c"]}, "sf": "s1"})]);
	pane.click_id("out");
	assert_eq!(pane.events(), [json!({"ev": "action", "id": "out", "act": "submit", "sf": "s1"})]);
}

#[test]
fn a_button_sends_its_act_or_click_with_its_forms_values_and_inert_ones_send_nothing() {
	let mut pane = Pane::new();
	let button = |id: &str, p: Value| json!({"id": id, "k": "button", "p": p});
	pane.main(&[
		button("plain", json!({"text": "Plain"})),
		button("named", json!({"text": "Save", "keys": ["r"], "actions": {"click": "save"}})),
		button("off", json!({"text": "Off", "disabled": "Nothing to save"})),
		button("busy", json!({"text": "Busy", "busy": true, "actions": {"click": "save"}})),
		el("f", json!({"tag": "form"}), &[
			input("n", "checkbox", json!({"name": "notify", "checked": true})),
			button("send", json!({"text": "Send", "variant": "primary"})),
		]),
	]);
	assert_eq!(pane.attr("named", "title").as_deref(), Some("Save  R"), "keycaps tooltip");
	assert_eq!(pane.attr("off", "title").as_deref(), Some("Nothing to save"), "the reason");
	assert_eq!(pane.attr("off", "aria-disabled").as_deref(), Some("true"));
	assert_eq!(pane.attr("send", "data-variant").as_deref(), Some("primary"));
	pane.click_id("plain");
	assert_eq!(pane.events(), [json!({"ev": "action", "id": "plain", "act": "click", "sf": "s1"})]);
	pane.click_id("named");
	assert_eq!(pane.events(), [json!({"ev": "action", "id": "named", "act": "save", "sf": "s1"})]);
	pane.click_id("off");
	pane.click_id("busy");
	assert_eq!(pane.events(), Vec::<Value>::new(), "disabled and busy buttons are inert");
	pane.click_id("send");
	assert_eq!(pane.events(), [json!({"ev": "action", "id": "send", "act": "click",
		"values": {"notify": true}, "sf": "s1"})]);
	// Enabled again, it clicks.
	pane.frame(json!([["set", "off", {"disabled": false}]]));
	pane.sync();
	pane.click_id("off");
	assert_eq!(pane.events(), [json!({"ev": "action", "id": "off", "act": "click", "sf": "s1"})]);
}

#[test]
fn a_cards_end_child_sits_in_its_head_and_never_folds_it() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "c", "k": "card",
	"p": {"head": "Jobs", "meta": "3 running", "end": "tools", "collapsible": true}, "c": [
		{"id": "tools", "k": "row", "c": [
			{"id": "go", "k": "button", "p": {"text": "Go"}},
			{"id": "bd", "k": "badge", "p": {"text": "live"}},
		]},
		{"id": "body", "k": "text", "p": {"text": "output"}},
	]})]);
	let ui = &pane.app.ui;
	let card = pane.el("c").expect("card");
	let head = ui.children(card)[0];
	let end = ui
		.closest(pane.el("tools").expect("drawn"), ".sf-card-end")
		.expect("in the end");
	assert_eq!(ui.parent(end), Some(head), "the end child is in the head");
	assert!(
		ui.closest(pane.el("body").expect("drawn"), ".sf-card-body")
			.is_some()
	);
	assert!(ui.has_class(card, "noic"), "no icon: the body lines up with the head text");
	pane.click_id("bd");
	assert_eq!(pane.events(), Vec::<Value>::new(), "a click in the end does not fold");
	pane.click_id("go");
	assert_eq!(pane.events(), [json!({"ev": "action", "id": "go", "act": "click", "sf": "s1"})]);
	assert!(!pane.app.ui.has_class(card, "collapsed"));
	pane.click(head);
	assert!(pane.app.ui.has_class(card, "collapsed"), "the rest of the head still folds");
}

/// A TSP `tabs` strip is the kit's retained tablist: a click emits the kit's
/// `Select` as the `select` event, the active mark is the kit's, and a change
/// of `active` keeps the tab buttons and their rich label spans.
#[test]
fn a_tabs_strip_selects_through_the_kit_tablist_and_keeps_its_label_spans() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "t", "k": "tabs", "p": {
		"active": "files",
		"items": [
			{"id": "files", "label": "Files"},
			{"id": "commits", "label": [{"t": "Commits "}, {"t": "12", "s": "muted"}]},
		],
	}})]);
	let tabs = all(&pane, ".sf-tab");
	assert_eq!(tabs.len(), 2);
	assert_eq!(
		pane
			.app
			.ui
			.attr(tabs[0], "data-tab")
			.and_then(|v| v.text())
			.as_deref(),
		Some("files")
	);
	assert!(pane.app.ui.has_class(tabs[0], "on"), "the kit list marks the active tab");
	let muted = all(&pane, ".sf-t-muted");
	assert_eq!(muted.len(), 1, "the rich label span is drawn");
	assert_eq!(pane.app.ui.text_content(muted[0]), "12");
	pane.click(tabs[1]);
	assert_eq!(pane.events(), [json!({"ev": "select", "id": "t", "item": "commits", "sf": "s1"})]);
	// The program answers with the new `active`: the tabs keep their elements.
	pane.frame(json!([["set", "t", {"active": "commits"}]]));
	pane.sync();
	assert_eq!(all(&pane, ".sf-tab"), tabs, "the tabs keep their elements");
	assert!(pane.app.ui.has_class(tabs[1], "on"));
	assert_eq!(all(&pane, ".sf-t-muted").len(), 1, "the label spans stay drawn");
}

/// Re-patching a `tabs` strip must not restore the kit's plain fallback text
/// into a `label_slot` whose rich spans are unchanged.
#[test]
fn tabs_strip_with_multispan_labels_does_not_duplicate_on_repatch() {
	let mut pane = Pane::new();
	let items = |count: &str| {
		json!([
			{"id": "changing", "label": [{"t": "Count "}, {"t": count, "s": "muted"}]},
			{"id": "static", "label": [{"t": "Static "}, {"t": "0", "s": "muted"}]},
			{"id": "styled", "label": [{"t": "Styled", "s": "muted"}]},
			{"id": "single", "label": [{"t": "Single"}]},
			{"id": "plain", "label": "Plain"},
		])
	};
	let texts = |pane: &Pane| -> Vec<String> {
		all(pane, ".sf-tab")
			.into_iter()
			.map(|tab| pane.app.ui.text_content(tab))
			.collect()
	};

	pane.main(&[json!({"id": "t", "k": "tabs", "p": {
		"active": "changing",
		"items": items("1"),
	}})]);
	assert_eq!(texts(&pane), ["Count 1", "Static 0", "Styled", "Single", "Plain"]);

	// A second patch with unchanged items must not double any tab's label.
	pane.frame(json!([["set", "t", {"active": "changing", "items": items("1")}]]));
	pane.sync();
	assert_eq!(texts(&pane), ["Count 1", "Static 0", "Styled", "Single", "Plain"]);

	// Updating one multi-span tab leaves the other tabs rendered once.
	pane.frame(json!([["set", "t", {"active": "static", "items": items("2")}]]));
	pane.sync();
	assert_eq!(texts(&pane), ["Count 2", "Static 0", "Styled", "Single", "Plain"]);
}

/// The jobs sheet with more tabs than its strip fits, `active` selected.
fn job_tabs(active: &str) -> (Pane, NodeId, Vec<NodeId>) {
	tabs_strip(active, "omp.jobs.tabs")
}

/// [`job_tabs`] with the strip mounted under `role`.
fn tabs_strip(active: &str, role: &str) -> (Pane, NodeId, Vec<NodeId>) {
	let mut pane = Pane::new();
	let items: Vec<_> = (0..12)
		.map(
			|i| json!({"id": i.to_string(), "label": "Check the release build", "close": "Stop job"}),
		)
		.collect();
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
	["add", "ov", "layer", null, {"id": "ov", "k": "overlay", "p": {
		"role": "omp.overlay.jobs", "size": "lg", "modal": true,
	}, "c": [{"id": "bar", "k": "row", "p": {"role": "omp.jobs.bar"}, "c": [
		{"id": "strip", "k": "tabs", "p": {"role": role, "items": items, "active": active}}
	]}]}]]));
	pane.sync();
	pane.pass(1_000.0);
	let strip = all(&pane, ".sf-tabs")[0];
	let closes = all(&pane, ".kit-tab-close");
	(pane, strip, closes)
}

/// Turns the wheel over `strip` and lets it glide out; returns how far that
/// scrolled the strip. A `precise` one is a trackpad gesture of its own.
fn wheel_strip(pane: &mut Pane, strip: NodeId, (dx, dy): (f32, f32), precise: bool) -> f32 {
	let from = pane.app.ui.node(strip).scroll.x;
	let at = pane.app.ui.rect(strip).raw().center();
	pane.app.ui.handle_input(InputEvent::Wheel {
		x: at.x,
		y: at.y,
		dx,
		dy,
		precise,
		phase: if precise {
			ScrollPhase::Began
		} else {
			ScrollPhase::None
		},
		momentum: ScrollPhase::None,
		mods: Modifiers::default(),
	});
	for _ in 0..40 {
		pane.pass(16.0);
	}
	pane.app.ui.node(strip).scroll.x - from
}

#[test]
fn job_tabs_that_overflow_scroll_by_wheel_and_by_finger() {
	let (mut pane, strip, _) = job_tabs("0");
	wheel_strip(&mut pane, strip, (200.0, 0.0), true);
	for precise in [false, true] {
		for (step, want) in [
			((40.0, 0.0), 40.0),
			((0.0, 80.0), 80.0),
			((0.0, -80.0), -80.0),
			((40.0, -40.0), 40.0),
			((-40.0, 60.0), -40.0),
			((40.0, 40.0), 40.0),
		] {
			let by = wheel_strip(&mut pane, strip, step, precise);
			assert!((by - want).abs() < 1.0, "{step:?}, precise {precise}: scrolled by {by}");
		}
	}
	let from = pane.app.ui.node(strip).scroll.x;
	let mid = pane.app.ui.rect(strip).raw().center();
	pane.touch_down(mid);
	for x in [20.0, 60.0, 120.0] {
		pane.drag_to(mid - Vec2::new(x, 0.0));
		pane.pass(16.0);
	}
	assert!(pane.app.ui.node(strip).scroll.x > from, "a swipe scrolls the strip");
}

#[test]
fn each_trackpad_gesture_over_job_tabs_chooses_its_axis_once() {
	use ScrollPhase::{Began, Changed, Ended, None};
	let (mut pane, strip, _) = job_tabs("0");
	let at = pane.app.ui.rect(strip).raw().center();
	let mut step = |(dx, dy), phase, momentum, ms| {
		pane.app.ui.handle_input(InputEvent::Wheel {
			x: at.x,
			y: at.y,
			dx,
			dy,
			precise: true,
			phase,
			momentum,
			mods: Modifiers::default(),
		});
		pane.pass(ms);
		pane.app.ui.run_callbacks();
		pane.app.ui.node(strip).scroll.x
	};
	assert_eq!(step((100.0, 0.0), Began, None, 16.0), 100.0);
	assert_eq!(step((0.0, -30.0), Changed, None, 16.0), 100.0, "a turn midway");
	assert_eq!(step((0.0, 0.0), Ended, None, 200.0), 100.0);
	assert_eq!(step((2.0, -30.0), None, Began, 16.0), 102.0, "its momentum");
	assert_eq!(step((0.0, -32.0), Began, None, 16.0), 70.0, "a new gesture");
	assert_eq!(step((30.0, 0.0), Changed, None, 16.0), 70.0, "a turn midway");

	// On the web a pause ends the gesture.
	assert_eq!(step((0.0, 0.0), Began, None, 16.0), 70.0);
	assert_eq!(step((30.0, 0.0), None, None, 16.0), 100.0);
	assert_eq!(step((0.0, -30.0), None, None, 200.0), 100.0, "the same gesture");
	assert_eq!(step((0.0, -30.0), None, None, 16.0), 70.0, "a new one after a pause");
}

/// A browser reports a mouse's notch as a trackpad step without phases, and a
/// slow one is shorter than the travel a gesture chooses its axis after.
#[test]
fn slow_wheel_notches_in_a_browser_scroll_job_tabs() {
	let (mut pane, strip, _) = job_tabs("0");
	let at = pane.app.ui.rect(strip).raw().center();
	let mut notch = |dx, dy, alt| {
		pane.app.ui.handle_input(InputEvent::Wheel {
			x: at.x,
			y: at.y,
			dx,
			dy,
			precise: true,
			phase: ScrollPhase::None,
			momentum: ScrollPhase::None,
			mods: Modifiers { alt, ..Modifiers::default() },
		});
		pane.pass(200.0);
		pane.app.ui.run_callbacks();
		pane.app.ui.node(strip).scroll.x
	};
	let down: Vec<_> = (0..10).map(|_| notch(0.0, 4.0, false)).collect();
	assert_eq!(down, [4.0, 8.0, 12.0, 16.0, 20.0, 24.0, 28.0, 32.0, 36.0, 40.0]);
	assert_eq!(notch(0.0, -4.0, false), 36.0, "a notch back");
	assert_eq!(notch(2.0, -3.0, false), 38.0, "a diagonal nudge goes sideways");
	assert_eq!(notch(0.0, 4.0, true), 58.0, "⌥ scrolls faster");
}

#[test]
fn a_tabs_strip_takes_a_vertical_wheel_only_while_it_holds_the_jobs_role() {
	for mounted in ["omp.jobs.tabs", "omp.ask.questions"] {
		let (mut pane, strip, _) = tabs_strip("0", mounted);
		for role in ["omp.ask.questions", "omp.jobs.tabs", "omp.ask.questions"] {
			pane.frame(json!([["set", "strip", {"role": role}]]));
			pane.sync();
			// Scrolls sideways under either role, so only the wheel tells them
			// apart.
			pane.app.ui.set_style(strip, "overflow-x:auto");
			pane.pass(16.0);
			assert!(pane.app.ui.user_scrollable(strip)[0], "{role} overflows");
			let by = wheel_strip(&mut pane, strip, (0.0, 40.0), false);
			let want = if role == "omp.jobs.tabs" { 40.0 } else { 0.0 };
			assert!((by - want).abs() < 1.0, "mounted as {mounted}, now {role}: scrolled by {by}");
		}
	}
}

#[test]
fn a_selected_job_tab_scrolls_clear_of_the_fading_ends() {
	let clear = |pane: &mut Pane, strip: NodeId, close: NodeId| {
		let (r, last) = (pane.app.ui.rect(strip).raw(), pane.app.ui.rect(close).raw());
		assert!(last.x > r.x && last.x + last.w <= r.x + r.w - 15.5, "{last:?} in {r:?}");
	};
	let (mut pane, strip, closes) = job_tabs("0");
	pane.frame(json!([["set", "strip", {"active": "11"}]]));
	pane.sync();
	clear(&mut pane, strip, closes[11]);
	let (mut pane, strip, closes) = job_tabs("11");
	clear(&mut pane, strip, closes[11]);
}

#[test]
fn no_scrollbar_takes_a_press_on_a_job_tab() {
	let (mut pane, strip, _) = job_tabs("0");
	let (r, tab) = (pane.app.ui.rect(strip).raw(), all(&pane, ".sf-tab")[1]);
	let t = pane.app.ui.rect(tab).raw();
	let at = Vec2::new(t.center().x, (t.y + t.h).min(r.y + r.h) - 3.0);
	pane.press(at, 1);
	pane.release(at);
	assert_eq!(pane.events(), [json!({"ev": "select", "id": "strip", "item": "1", "sf": "s1"})]);
}

#[test]
fn closing_a_tab_reports_its_id_without_selecting_it() {
	let mut pane = Pane::new();
	let settled = json!({"id": "done", "label": "Finished"});
	let running = json!({"id": "live", "label": "Running", "close": "Cancel job"});
	pane.main(&[json!({"id": "t", "k": "tabs", "p": {
		"active": "done", "items": [settled, running],
	}})]);
	let tabs = all(&pane, ".sf-tab");
	let close = all(&pane, ".kit-tab-close");
	assert_eq!(close.len(), 1);
	pane.click(close[0]);
	assert_eq!(pane.events(), [
		json!({"ev": "action", "id": "t", "act": "close-tab", "value": "live", "sf": "s1"})
	]);
	assert!(pane.app.ui.has_class(tabs[0], "on"));

	pane.frame(json!([["set", "t", {"items": [settled, {"id": "live", "label": "Cancelled"}]}]]));
	pane.sync();
	assert!(all(&pane, ".kit-tab-close").is_empty());
	pane.click(tabs[1]);
	assert_eq!(pane.events(), [json!({"ev": "select", "id": "t", "item": "live", "sf": "s1"})]);
}

#[test]
fn segmented_tabs_and_an_overlays_end_and_foot_children_draw_where_they_belong() {
	let mut pane = Pane::new();
	let tabs = |id: &str, variant: Option<&str>| {
		json!({"id": id, "k": "tabs", "p": {"variant": variant, "active": "a",
			"items": [{"id": "a", "label": "A"}, {"id": "b", "label": "B"}]}})
	};
	pane.main(&[tabs("seg", Some("segmented")), tabs("line", None)]);
	assert!(pane.app.ui.has_class(pane.el("seg").expect("drawn"), "seg"));
	assert!(
		!pane
			.app
			.ui
			.has_class(pane.el("line").expect("drawn"), "seg")
	);
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
		{"id": "ov", "k": "overlay", "p": {"head": "Deploy", "end": "x", "foot": "acts"}, "c": [
			{"id": "x", "k": "button", "p": {"icon": "x", "title": "Close", "variant": "quiet"}},
			{"id": "msg", "k": "text", "p": {"text": "Ship it?"}},
			{"id": "acts", "k": "button", "p": {"text": "Ship", "variant": "primary"}},
		]},
	]}]]));
	pane.sync();
	let ui = &pane.app.ui;
	let within = |id: &str, class: &str| ui.closest(pane.el(id).expect("drawn"), class).is_some();
	assert!(within("x", ".sf-ov-end") && within("x", ".sf-ov-head"));
	assert!(within("msg", ".sf-ov-body"));
	assert!(within("acts", ".sf-ov-foot"));
}

#[test]
fn a_builtin_action_with_nothing_to_act_on_reaches_the_program() {
	let mut pane = Pane::new();
	let button = |id: &str, act: &str, extra: Value| {
		let mut p = json!({"tag": "button", "text": id, "actions": {"click": act}});
		for (k, v) in extra.as_object().expect("props") {
			p[k] = v.clone();
		}
		el(id, p, &[])
	};
	pane.main(&[
		button("o", "open", json!({})),
		button("t", "toggle", json!({})),
		button("z", "zoom", json!({})),
		button("h", "open", json!({"href": "https://example.com"})),
	]);
	for (id, act) in [("o", "open"), ("t", "toggle"), ("z", "zoom")] {
		pane.click_id(id);
		assert_eq!(
			pane.view.take(),
			[Output::Event(json!({"ev": "action", "id": id, "act": act, "sf": "s1"}))],
			"{act} on a node it can't act on"
		);
	}
	pane.click_id("h");
	assert_eq!(pane.view.take(), [Output::Open {
		target: "https://example.com".into(),
		mods:   Modifiers::default(),
	}]);
}

#[test]
fn what_the_layer_draws_takes_clicks_and_the_rest_of_it_lets_them_through() {
	let mut pane = Pane::new();
	let button = |id: &str| {
		el(id, json!({"tag": "button", "text": id, "actions": {"click": format!("{id}-click")}}), &[])
	};
	pane.main(&[button("under"), button("below")]);
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
		button("sheet"),
		{"id": "ov", "k": "overlay", "p": {"anchor": "bottom", "size": "sm"},
			"c": [{"id": "toast", "k": "text", "p": {"text": "Saved"}}]},
	]}]]));
	pane.sync();
	for id in ["sheet", "below"] {
		pane.click_id(id);
		assert_eq!(
			pane.events(),
			[json!({"ev": "action", "id": id, "act": format!("{id}-click"), "sf": "s1"})],
			"a click on {id}"
		);
	}
}

#[test]
fn controls_of_a_closed_or_quiet_surface_do_not_flip() {
	let mut pane = Pane::new();
	pane.main(&[input("c", "checkbox", json!({}))]);
	pane
		.screen
		.feed(&apc("x", &json!({"id": "s1", "keep": true})));
	assert!(pane.screen.surfaces().live().is_none(), "closed");
	pane.sync();
	pane.click_id("c");
	assert!(!pane.checked("c"));
	assert_eq!(pane.events(), [] as [Value; 0]);

	let mut pane = Pane::new();
	pane
		.screen
		.feed(&apc("o", &json!({"id": "q", "mode": "inline", "listen": false})));
	pane.screen.feed(&apc(
		"f",
		&json!({"sf": "q", "s": 1, "ops": [
			["add", "main", "q", null, {"id": "main", "k": "col", "c": [input("c", "checkbox", json!({}))]}],
		]}),
	));
	pane.sync();
	pane.click_id("c");
	assert!(!pane.checked("c"));
	assert_eq!(pane.events(), [] as [Value; 0]);
}

#[test]
fn a_program_sheet_styles_its_surface_alone_until_removed() {
	let mut pane = Pane::new();
	pane.main(&[el("b", json!({"tag": "div", "class": "box", "text": "in"}), &[])]);
	let body = pane.app.ui.body();
	let outside = pane.app.ui.create(Tag::Div);
	pane.app.ui.add_class(outside, "box");
	pane.app.ui.append(body, outside);
	let hidden = |pane: &Pane, el: NodeId| {
		pane
			.app
			.ui
			.node(el)
			.style()
			.computed
			.is(Property::Display, Keyword::None)
	};
	pane.sheet("main", Some(".box { display: none }"));
	assert!(pane.sync(), "a sheet alone redraws");
	let inside = pane.el("b").expect("drawn");
	assert!(hidden(&pane, inside));
	assert!(!hidden(&pane, outside), "outside the surface");
	assert_eq!(pane.events(), [] as [Value; 0]);
	pane.sheet("main", None);
	pane.sync();
	assert!(!hidden(&pane, inside), "removed");
	pane.sheet("main", Some(".box { display: none }"));
	pane.sync();
	assert!(hidden(&pane, inside));
	let tsp = |ui: &Document| {
		ui.sheets()
			.iter()
			.filter(|s| s.name.starts_with("tsp:"))
			.count()
	};
	assert_eq!(tsp(&pane.app.ui), 1);
	let Pane { mut app, view, .. } = pane;
	assert_eq!(view.unmount(&mut app.ui), [] as [Output; 0], "no media slots");
	assert_eq!(tsp(&app.ui), 0, "unmounted");
}

#[test]
fn a_program_sheet_error_is_reported_once() {
	let mut pane = Pane::new();
	pane.main(&[]);
	pane.sheet("bad", Some(".a { background: url(x.png) }"));
	pane.sync();
	let events = pane.events();
	assert_eq!(events.len(), 1, "{events:?}");
	assert_eq!(events[0]["ev"], "error");
	assert_eq!(events[0]["sheet"], "bad");
	assert!(events[0]["msg"].as_str().is_some_and(|m| m.contains("url")), "{events:?}");
	pane.sheet("ok", Some(".a { color: red }"));
	pane.sync();
	assert_eq!(pane.events(), [] as [Value; 0], "an unchanged sheet is not parsed again");
}

#[test]
fn a_program_sheet_assembles_no_url_from_its_variables() {
	// Neither value spells `url(`: substitution pastes it together.
	const ASSEMBLED: &str = "--a: ur; --b: l(/evil.png); --c: none; background-image: \
	                         var(--a)var(--b); display: var(--c)";
	let mut pane = Pane::new();
	pane.main(&[el("b", json!({"tag": "div", "class": "box", "text": "in"}), &[])]);
	let body = pane.app.ui.body();
	let outside = pane.app.ui.create(Tag::Div);
	pane.app.ui.add_class(outside, "host");
	pane.app.ui.append(body, outside);
	// The `url()`s of an element's background, and whether the rule applied.
	let background = |pane: &Pane, el: NodeId| {
		let computed = &pane.app.ui.node(el).style().computed;
		assert!(computed.is(Property::Display, Keyword::None), "the rule's var() applies");
		computed.get(Property::BackgroundImage).to_string()
	};
	// In a sheet of the app's own, the text loads the image.
	pane
		.app
		.ui
		.add_sheet("host.css", &format!(".host {{ {ASSEMBLED} }}"));
	pane.sheet("main", Some(&format!(".box {{ {ASSEMBLED} }}")));
	pane.sync();
	assert!(background(&pane, outside).contains("/evil.png"));
	let inside = pane.el("b").expect("drawn");
	let image = background(&pane, inside);
	assert!(!image.contains("url("), "the program's sheet loads {image}");
}

#[test]
fn a_program_sheet_error_on_the_first_sync_names_its_surface() {
	let mut pane = Pane::new();
	pane.sheet("main", Some(".a { position: fixed }"));
	pane.main(&[]);
	let events = pane.events();
	assert_eq!(events.len(), 1, "{events:?}");
	assert_eq!(events[0]["ev"], "error");
	assert_eq!(events[0]["sf"], "s1", "{events:?}");
}

#[test]
fn adopting_with_a_new_role_renames_the_regions() {
	let roles = |pane: &Pane| -> Vec<String> {
		let ui = &pane.app.ui;
		ui.nodes
			.iter()
			.filter(|&(nid, _)| ui.is_attached(nid))
			.filter_map(|(nid, _)| {
				ui.attr(nid, "data-surface")
					.and_then(|v| v.text())
					.map(|v| v.into_owned())
			})
			.collect()
	};
	let mut pane = Pane::new();
	pane.screen.feed(&apc("x", &json!({"id": "s1"})));
	pane
		.screen
		.feed(&apc("o", &json!({"id": "s1", "mode": "inline", "adopt": true, "role": "omp.a"})));
	pane.main(&[]);
	assert_eq!(roles(&pane), ["omp.a"; 3]);
	pane.screen.feed(&apc("x", &json!({"id": "s1"})));
	pane
		.screen
		.feed(&apc("o", &json!({"id": "s1", "mode": "inline", "adopt": true, "role": "omp.b"})));
	pane.sync();
	assert_eq!(roles(&pane), ["omp.b"; 3]);
}

#[test]
fn a_collapsed_section_ignores_preview() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "s", "k": "section", "p": {"head": "Env", "collapsible": true, "collapsed": true, "preview": {"lines": 2}}, "c": [
			{"id": "body", "k": "text", "p": {"text": "PATH\nHOME\nUSER"}},
		]},
	]}]]));
	pane.sync();
	let section = pane.el("s").expect("section drawn");
	let ui = &pane.app.ui;
	assert!(ui.has_class(section, "collapsed"));
	assert!(ui.has_class(section, "nopreview"), "a section has no preview: its body hides");
	assert!(!ui.has_class(section, "clamped"));
}

#[test]
fn a_click_on_a_disabled_control_in_a_label_flips_nothing() {
	let mut pane = Pane::new();
	pane.main(&[el("l", json!({"tag": "label", "text": "Large"}), &[
		input("a", "checkbox", json!({})),
		input("b", "checkbox", json!({"disabled": true})),
	])]);
	pane.click_id("b");
	assert!(!pane.checked("a") && !pane.checked("b"), "neither control flips");
	assert_eq!(pane.events(), [] as [Value; 0]);
}

#[test]
fn a_disabled_page_opens_neither_from_its_nav_row_nor_its_search_heading() {
	let mut pane = Pane::new();
	let row = |id: &str| json!({"id": id, "label": id, "control": {"k": "switch", "value": false}});
	pane.main(&[json!({"id": "pf", "k": "prefs", "p": {
		"title": "Settings", "page": "a", "query": "x",
		"pages": [{"id": "a", "label": "A"}, {"id": "b", "label": "B", "disabled": "Needs a login"}],
		"sections": [
			{"id": "sa", "page": "a", "rows": [row("ra")]},
			{"id": "sb", "page": "b", "rows": [row("rb")]},
		],
	}})]);
	// The attached element with class `class` and `data-v` = `page`.
	let find = |pane: &Pane, class: &str, page: &str| {
		let ui = &pane.app.ui;
		ui.nodes
			.iter()
			.map(|(nid, _)| nid)
			.find(|&nid| {
				ui.is_attached(nid)
					&& ui.has_class(nid, class)
					&& ui.attr(nid, "data-v").and_then(|v| v.text()).as_deref() == Some(page)
			})
			.expect("drawn")
	};
	let heading = find(&pane, "pf-part-h", "b");
	assert!(pane.app.ui.has_class(heading, "off"), "marked off like its nav row");
	assert_eq!(
		pane
			.app
			.ui
			.attr(heading, "title")
			.and_then(|v| v.text())
			.as_deref(),
		Some("Needs a login")
	);
	for class in ["pf-part-h", "nav-row"] {
		let el = find(&pane, class, "b");
		pane.click(el);
		pane.sync();
		assert_eq!(pane.events(), [] as [Value; 0], "{class} of a disabled page");
		let el = find(&pane, class, "a");
		pane.click(el);
		pane.sync();
		assert_eq!(
			pane.events(),
			[json!({"ev": "action", "id": "pf", "act": "page", "value": "a", "sf": "s1"})],
			"{class} of an enabled page"
		);
	}
}

/// The first element with class `class` in the subtree of `id`'s element.
fn classed_under(pane: &Pane, id: &str, class: &str) -> NodeId {
	let ui = &pane.app.ui;
	let mut stack = vec![pane.el(id).expect("node drawn")];
	while let Some(n) = stack.pop() {
		if ui.has_class(n, class) {
			return n;
		}
		stack.extend(ui.children(n).iter().rev());
	}
	panic!("no .{class} under {id}");
}

#[test]
fn a_lang_editor_takes_no_markdown_code_block_look() {
	let mut pane = Pane::new();
	let pair = |id: &str, p: Value| {
		[
			json!({"id": id, "k": "editor", "p": p}),
			json!({"id": format!("{id}.after"), "k": "text", "p": {"text": "after"}}),
		]
	};
	let [plain, plain_after] = pair("plain", json!({"text": "let x = 1;"}));
	let [code, code_after] = pair("code", json!({"text": "let x = 1;", "lang": "rust"}));
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		plain, plain_after, code, code_after,
	]}]]));
	pane.sync();
	let [plain, code, plain_after, code_after] =
		["plain", "code", "plain.after", "code.after"].map(|id| pane.el(id).expect("node drawn"));
	let ui = &mut pane.app.ui;
	assert!(ui.has_class(code, "code") && !ui.has_class(plain, "code"));
	let mut gap = |field: NodeId, after: NodeId| {
		let field = ui.rect(field).raw();
		ui.rect(after).raw().y - (field.y + field.h)
	};
	let (code_gap, plain_gap) = (gap(code, code_after), gap(plain, plain_after));
	assert!(
		(code_gap - plain_gap).abs() < 0.5,
		"a lang editor leaves the same space below it as a plain one ({code_gap} vs {plain_gap})"
	);
	let ui = &pane.app.ui;
	let look = |el: NodeId| {
		let c = &ui.node(el).style().computed;
		[Property::BackgroundColor, Property::MarginTop, Property::MarginBottom, Property::BoxShadow]
			.map(|p| c.get(p).clone())
	};
	assert_eq!(
		look(code),
		look(plain),
		"a lang editor keeps the field's own fill, margins and ring"
	);
}

#[test]
fn vim_mode_looks_belong_to_omps_composer() {
	let mut pane = Pane::new();
	let editor = |id: &str, mode: &str| json!({"id": id, "k": "editor", "p": {"text": "word", "cursor": 0, "mode": mode}});
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		editor("ins", "INSERT"),
		editor("nor", "NORMAL"),
		editor("rep", "REPLACE"),
		{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
			editor("omp.ins", "INSERT"),
			editor("omp.nor", "NORMAL"),
		]},
	]}]]));
	pane.sync();
	let ui = &pane.app.ui;
	let chip = |id: &str| classed_under(&pane, id, "sf-ed-mode");
	let shown = |id: &str| {
		let c = &ui.node(chip(id)).style().computed;
		!c.is(Property::Display, Keyword::None) && !c.is(Property::Visibility, Keyword::Hidden)
	};
	assert!(shown("ins"), "an editor's insert chip shows outside omp's composer");
	assert!(!shown("omp.ins"), "omp's composer hides its insert chip");
	let ink = |id: &str| {
		ui.node(chip(id))
			.style()
			.computed
			.get(Property::Color)
			.clone()
	};
	assert_eq!(ink("nor"), ink("rep"), "a normal chip outside omp's composer is a plain chip");
	assert_ne!(ink("omp.nor"), ink("nor"), "omp's composer tints its normal chip");
	let [ins, nor, omp_ins, omp_nor] =
		["ins", "nor", "omp.ins", "omp.nor"].map(|id| classed_under(&pane, id, "sf-caret"));
	let [ins, nor, omp_ins, omp_nor] =
		[ins, nor, omp_ins, omp_nor].map(|c| pane.app.ui.rect(c).raw().w);
	assert!(
		(nor - ins).abs() < 0.5,
		"an editor keeps its beam caret in normal mode outside omp's composer ({nor} vs {ins})"
	);
	assert!(
		omp_nor > omp_ins + 2.0,
		"omp's composer draws a block caret in normal mode ({omp_nor} vs {omp_ins})"
	);
}

#[test]
fn a_meter_mark_with_an_act_sends_it_in_place_of_the_meters_click() {
	let mut pane = Pane::new();
	let meter = |act: Option<&str>| {
		let mut mark =
			json!({"at": 0.5, "icon": "context.shrink", "title": "Spotlight to <64k tokens on send"});
		if let Some(act) = act {
			mark["act"] = json!(act);
		}
		json!({"value": 0.8, "size": "lg", "marks": [mark], "actions": {"click": "status.context"}})
	};
	pane.main(&[json!({"id": "ctx", "k": "meter", "p": meter(Some("compaction.cancel"))})]);
	let action = |act: &str| json!({"ev": "action", "id": "ctx", "act": act, "sf": "s1"});
	let click_mark = |pane: &mut Pane| {
		let glyph = pane
			.app
			.ui
			.children(classed_under(pane, "ctx", "sf-mt-mark"))[0];
		pane.click(glyph);
		pane.sync();
		pane.events()
	};
	assert_eq!(click_mark(&mut pane), [action("compaction.cancel")]);
	// The rest of the track keeps the meter's own click.
	pane.click(classed_under(&pane, "ctx", "sf-mt-track"));
	pane.sync();
	assert_eq!(pane.events(), [action("status.context")]);
	// A mark that no longer acts is part of the meter again.
	pane.frame(json!([["set", "ctx", meter(None)]]));
	pane.sync();
	assert_eq!(click_mark(&mut pane), [action("status.context")]);
}

#[test]
fn a_ring_parts_start_eases_with_its_length() {
	let mut pane = Pane::new();
	let ring = |first: f64| json!({"style": "ring", "parts": [{"value": first}, {"value": 0.2}]});
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "ring", "k": "meter", "p": ring(0.2)},
	]}]]));
	pane.sync();
	pane.now = 1000.0;
	pane.sync();
	pane.frame(json!([["set", "ring", ring(0.6)]]));
	pane.sync();
	let second = {
		let ui = &pane.app.ui;
		let svg = classed_under(&pane, "ring", "sf-mt-ring");
		ui.children(svg)
			.iter()
			.copied()
			.filter(|&c| ui.has_class(c, "arc"))
			.nth(1)
			.expect("the second part's arc")
	};
	let offset = |pane: &Pane| match pane
		.app
		.ui
		.node(second)
		.style()
		.computed
		.get(Property::StrokeDashoffset)
	{
		stencil_ui::css::Value::Number(n) => *n,
		stencil_ui::css::Value::Length(l) => l.as_px().expect("a px offset"),
		v => panic!("stroke-dashoffset {v:?}"),
	};
	pane.app.ui.update(1200.0);
	let mid = offset(&pane);
	assert!(
		mid < -0.21 && mid > -0.59,
		"the second part's start eases from 0.2 to 0.6 with the first part's length, at {mid}"
	);
	pane.app.ui.update(2000.0);
	assert!((offset(&pane) + 0.6).abs() < 1e-3, "the start lands at 0.6");
}

#[test]
fn a_keycap_returns_to_its_chord_after_the_phones_substitute_glyph() {
	let mut pane = Pane::new();
	let chord = json!({"keys": ["ctrl", "o"], "actions": {"click": "send"}});
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "send", "k": "kbd", "p": chord},
	]}]]));
	pane.sync();
	let caps = |pane: &Pane| {
		let ui = &pane.app.ui;
		let send = pane.el("send").expect("kbd drawn");
		ui.children(send).iter().any(|&c| ui.has_class(c, "kbd"))
	};
	assert!(caps(&pane), "desktop draws the keycaps");
	// The device-mode change alone redraws the keycap: a phone replaces the
	// caps with its own substitute glyph (a button).
	pane.phone = true;
	pane.sync();
	assert!(
		pane
			.app
			.ui
			.has_class(pane.el("send").expect("kbd drawn"), "sf-kbd-tap"),
		"a tappable keycap is the phone's button"
	);
	assert!(!caps(&pane), "the substitute glyph stands in for the caps");
	// Back on the desktop with the same chord, the caps come back: the
	// retained chord must not hide the rebuild.
	pane.phone = false;
	pane.sync();
	assert!(caps(&pane), "the same chord draws its caps again");
}

#[test]
fn a_kept_status_segment_too_wide_for_its_box_ends_in_an_ellipsis() {
	// Fixed segments on the right beside a path that truncates to a min: the
	// path's text must end inside its own box (where its ellipsis draws), not
	// run under the errors segment, and the last one standing truncates below
	// its min to end inside the strip's row (which clips).
	let mut pane = Pane::new();
	let strip = |id: &str, props: Value| {
		let seg = |name: &str, p: Value| json!({"id": format!("{id}.{name}"), "k": "seg", "p": p});
		json!({"id": id, "k": "status", "p": props, "c": [
			seg("branch", json!({"icon": "branch", "text": "main", "priority": 3})),
			seg("path", json!({"spans": [{"t": "~/work/stencil/crates/surface", "s": "path"}],
				"min": {"w": "12ch"}, "priority": 5})),
			seg("errors", json!({"side": "right", "icon": "warn", "tone": "error", "text": "2", "priority": 4})),
			seg("clock", json!({"side": "right", "text": "14:32", "priority": 1})),
		]})
	};
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		strip("bar", json!({})),
		strip("narrow", json!({"max": {"w": 0.45}})),
	]}]]));
	for width in [300.0, 230.0] {
		pane.app.ui.set_viewport(width, 400.0, 1.0);
		pane.sync();
		pane.app.ui.update(pane.now);
		for strip in ["bar", "narrow"] {
			let mut prev: Option<(&str, f32)> = None;
			for name in ["branch", "path", "errors", "clock"] {
				let el = pane.el(&format!("{strip}.{name}")).expect("drawn");
				let t = pane.child(el, "sf-seg-t");
				let icon = pane.child(el, "sf-seg-ic");
				let ui = &mut pane.app.ui;
				if ui.has_class(el, "sf-drop") {
					continue;
				}
				let (seg, text) = (ui.rect(el).raw(), ui.rect(t).raw());
				let row = ui
					.parent(el)
					.and_then(|side| ui.parent(side))
					.expect("in a row");
				let row = ui.rect(row).raw();
				assert!(
					seg.x + seg.w <= row.x + row.w + 0.5,
					"{width}px {strip}.{name}: ends at {}, past the row's edge {}",
					seg.x + seg.w,
					row.x + row.w
				);
				// Padding is symmetric: the first drawn child sits one pad in.
				let first = if ui.has_class(icon, "sf-hidden") {
					text.x
				} else {
					ui.rect(icon).raw().x
				};
				let content_end = seg.x + seg.w - (first - seg.x);
				assert!(
					text.x + text.w <= content_end + 0.5,
					"{width}px {strip}.{name}: text ends at {}, past its box's content edge \
					 {content_end}",
					text.x + text.w
				);
				if let Some((before, end)) = prev {
					assert!(
						end <= seg.x + 0.5,
						"{width}px {strip}: {before} ends at {end}, over {name} starting at {}",
						seg.x
					);
				}
				prev = Some((name, seg.x + seg.w));
			}
		}
		if width == 300.0 {
			let ui = &pane.app.ui;
			let kept = ["branch", "path", "errors", "clock"]
				.map(|name| !ui.has_class(pane.el(&format!("bar.{name}")).expect("drawn"), "sf-drop"));
			assert_eq!(kept, [true; 4], "at 300px the path truncates to its min beside all three");
		}
	}
}

#[test]
fn timers_and_countdowns_keep_counting_through_unrelated_prop_patches() {
	/// The first element with `class` below `el`.
	fn below(ui: &Document, el: NodeId, class: &str) -> NodeId {
		fn find(ui: &Document, el: NodeId, class: &str) -> Option<NodeId> {
			ui.children(el).iter().find_map(|&c| {
				if ui.has_class(c, class) {
					Some(c)
				} else {
					find(ui, c, class)
				}
			})
		}
		find(ui, el, class).unwrap_or_else(|| panic!("no .{class}"))
	}
	let mut pane = Pane::new();
	let at = |pane: &mut Pane, ms: u32| {
		pane.screen.set_surface_clock(u64::from(ms));
		pane.now = f64::from(ms);
	};
	at(&mut pane, 1000);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "down", "k": "elapsed", "p": {"age": -10_000}},
		{"id": "a", "k": "agent", "p": {"name": "runner", "status": "running",
			"stats": {"age": 5000, "tools": 1}, "tool": {"name": "bash", "age": 1000}}},
		{"id": "r", "k": "agent", "p": {"name": "crawler", "status": "running",
			"stats": {"requests": 1}, "retry": {"delay": 30_000, "age": 2000}}},
	]}]]));
	pane.sync();
	let shown = |pane: &Pane| {
		let ui = &pane.app.ui;
		let (a, r) = (pane.el("a").expect("a"), pane.el("r").expect("r"));
		[
			ui.text_content(pane.el("down").expect("down")),
			ui.text_content(below(ui, below(ui, a, "sf-agent-stats"), "time")),
			ui.text_content(below(ui, below(ui, a, "sf-agent-now"), "time")),
			ui.text_content(below(ui, below(ui, r, "retry"), "time")),
		]
	};
	assert_eq!(shown(&pane), ["10.0s", "5.0s", "1.0s", "28.0s"]);
	// 3 s later every node gets a patch that leaves its age alone; `stats`
	// arrives again (a new tool count) with the same age.
	at(&mut pane, 4000);
	pane.frame(json!([
		["set", "down", {"title": "Retry"}],
		["set", "a", {"task": "Build", "stats": {"age": 5000, "tools": 2}}],
		["set", "r", {"task": "Fetch"}],
	]));
	pane.sync();
	assert_eq!(shown(&pane), ["7.0s", "8.0s", "4.0s", "25.0s"]);
	// Past its end a countdown rests at zero, redraws included.
	at(&mut pane, 12_000);
	pane.frame(json!([["set", "down", {"title": "Now"}]]));
	pane.sync();
	assert_eq!(pane.app.ui.text_content(pane.el("down").expect("down")), "0.0s");
}

/// Kit toasts up under `<body>`.
fn toasts(pane: &Pane) -> Vec<NodeId> {
	let ui = &pane.app.ui;
	ui.children(ui.body())
		.iter()
		.copied()
		.filter(|&n| ui.has_class(n, "toast"))
		.collect()
}

#[test]
fn a_toast_scrolled_back_into_the_window_does_not_show_again() {
	let mut pane = Pane::new();
	let mut blocks =
		vec![json!({"id": "n", "k": "toast", "p": {"text": "MCP: 3 servers connected"}})];
	blocks
		.extend((0..300).map(
			|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}")}}),
		));
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	pane.sync_range(0.0, 300.0);
	let first = toasts(&pane);
	assert_eq!(first.len(), 1, "a new toast shows");
	// It goes (its stay ended), then the window leaves it and comes back.
	pane.app.ui.remove(first[0]);
	let height = pane.view.height(&mut pane.app.ui);
	pane.sync_range(height - 300.0, height);
	pane.sync_range(height - 300.0, height);
	assert!(pane.el("t0").is_none(), "the window left the toast behind");
	pane.sync_range(0.0, 300.0);
	pane.sync_range(0.0, 300.0);
	assert!(pane.el("t0").is_some(), "the window is back at the top");
	assert!(toasts(&pane).is_empty(), "a remounted toast stays quiet");
	// Changed while out of the window, it shows again when remounted.
	let height = pane.view.height(&mut pane.app.ui);
	pane.sync_range(height - 300.0, height);
	pane.sync_range(height - 300.0, height);
	pane.frame(json!([["set", "n", {"text": "MCP: 4 servers connected"}]]));
	pane.sync_range(0.0, 300.0);
	pane.sync_range(0.0, 300.0);
	let shown = toasts(&pane);
	assert_eq!(shown.len(), 1);
	assert!(pane.app.ui.text_content(shown[0]).contains("4 servers"));
}

#[test]
fn a_passive_receipt_cannot_displace_or_dismiss_a_toast_action() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id":"undo","k":"toast","p":{"text":"Moved","action":"undo"}})]);
	pane.frame(json!([["add","receipt","main",null,
		{"id":"receipt","k":"toast","p":{"text":"Copied","ttl":50}}]]));
	pane.sync();
	pane.frame(json!([["del", "receipt"]]));
	pane.pass(500.0);
	let button = pane.child(toasts(&pane)[0], "toast-act");
	pane.click(button);
	pane.sync();
	assert_eq!(pane.events(), [json!({"ev":"action","id":"undo","act":"undo","sf":"s1"})]);
}

#[test]
fn changing_only_a_toast_action_never_dispatches_the_old_action() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id":"n","k":"toast","p":{"text":"Moved","action":"undo=1"}})]);
	pane.frame(json!([["set","n",{"action":"undo=2"}]]));
	pane.sync();
	pane.pass(500.0);
	let button = pane.child(toasts(&pane)[0], "toast-act");
	pane.click(button);
	pane.sync();
	assert_eq!(pane.events(), [json!({"ev":"action","id":"n","act":"undo","value":"2","sf":"s1"})]);
}

#[test]
fn a_toast_uses_its_remaining_lifetime_and_protects_a_warning_until_then() {
	let mut pane = Pane::new();
	pane.screen.set_surface_clock(1000);
	pane.main(&[json!({"id":"a","k":"text","p":{"text":"hello"}})]);
	pane.frame(json!([["add","warning","main",null,
		{"id":"warning","k":"toast","p":{"text":"Low space","tone":"warning","ttl":2000}}]]));
	pane.screen.set_surface_clock(2500);
	pane.sync();
	pane.frame(json!([["add","copy","main",null,{"id":"copy","k":"toast","p":{"text":"Copied"}}]]));
	pane.sync();
	assert!(
		pane
			.app
			.ui
			.text_content(toasts(&pane)[0])
			.contains("Low space")
	);
	pane.pass(550.0);
	pane.app.ui.run_callbacks();
	// The expiry starts the toast's exit, which the engine plays from the
	// next frame on: step the rest as a window's frames come.
	for _ in 0..4 {
		pane.pass(100.0);
		pane.app.ui.run_callbacks();
	}
	assert!(toasts(&pane).is_empty());
}

#[test]
fn toasts_rise_above_the_dock_and_update_in_place() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "a", "k": "text", "p": {"text": "hello"}},
		]}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "text", "p": {"text": "the composer"}},
		]}],
	]));
	pane.sync();
	pane.frame(
		json!([["add", "n", "main", null, {"id": "n", "k": "toast", "p": {"text": "MCP: connecting"}}]]),
	);
	pane.sync();
	let ed = pane.el("ed").expect("composer drawn");
	let up = toasts(&pane);
	assert_eq!(up.len(), 1);
	let toast = pane.app.ui.rect(up[0]).raw();
	let composer = pane.app.ui.rect(ed).raw();
	assert!(
		toast.y + toast.h <= composer.y,
		"the toast ({toast:?}) clears the composer ({composer:?})"
	);
	assert!(!pane.app.ui.has_class(up[0], "swap"), "a first toast animates in");
	// An update while it is up replaces it in place.
	pane.frame(json!([["set", "n", {"text": "MCP: 2 servers connected"}]]));
	pane.sync();
	let up = toasts(&pane);
	assert_eq!(up.len(), 1, "one toast at a time");
	assert!(pane.app.ui.has_class(up[0], "swap"), "an update does not animate in again");
	assert!(pane.app.ui.text_content(up[0]).contains("2 servers"));
}

#[test]
fn a_toast_a_host_anchors_at_the_top_keeps_its_height_over_the_dock() {
	let mut pane = Pane::new();
	// As Tern's phone places toasts: under its top bar.
	pane
		.app
		.ui
		.add_sheet("phone.css", "body>.toast{top:60px;bottom:auto}");
	toast_over_a_long_transcript(&mut pane);
	let up = toasts(&pane);
	assert_eq!(up.len(), 1, "a new toast shows");
	let toast = pane.app.ui.rect(up[0]).raw();
	assert!(toast.y < 100.0, "the toast ({toast:?}) stays at the top");
	assert!(toast.h < 60.0, "the toast ({toast:?}) is one line, not stretched to the dock");
}

/// Toast `n` heading a long transcript (`t0`…`t299`) beside a composer
/// (`ed`) docked at the window's bottom, as Tern lays out a pane; synced
/// with the window at the top.
fn toast_over_a_long_transcript(pane: &mut Pane) {
	let dock = pane.app.ui.children(pane.app.ui.body())[1];
	pane
		.app
		.ui
		.set_style(dock, "position:absolute;left:0;right:0;bottom:0");
	let mut blocks =
		vec![json!({"id": "n", "k": "toast", "p": {"text": "MCP: 3 servers connected"}})];
	blocks
		.extend((0..300).map(
			|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("block {i}")}}),
		));
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "text", "p": {"text": "the composer"}},
		]}],
	]));
	pane.sync_range(0.0, 300.0);
}

/// Asserts kit notice `toast` sits above node `top`, the dock's first row.
fn assert_clears(pane: &mut Pane, toast: NodeId, top: &str) {
	let top = pane.el(top).expect("dock row drawn");
	let toast = pane.app.ui.rect(toast).raw();
	let row = pane.app.ui.rect(top).raw();
	assert!(toast.y + toast.h <= row.y, "the toast ({toast:?}) clears the dock ({row:?})");
}

#[test]
fn a_toast_up_while_its_node_scrolls_away_follows_the_dock_and_goes_with_its_node() {
	let mut pane = Pane::new();
	toast_over_a_long_transcript(&mut pane);
	let up = toasts(&pane);
	assert_eq!(up.len(), 1, "a new toast shows");
	let notice = up[0];
	assert_clears(&mut pane, notice, "ed");
	// The window leaves the toast's node behind while its notice is up.
	let height = pane.view.height(&mut pane.app.ui);
	let bottom = (height - 300.0, height);
	pane.sync_range(bottom.0, bottom.1);
	pane.sync_range(bottom.0, bottom.1);
	assert!(pane.el("t0").is_none(), "the window left the toast behind");
	assert_eq!(toasts(&pane), vec![notice], "the notice stays up");
	// The composer grows meanwhile: the notice rises with it.
	let before = pane.app.ui.rect(notice).raw();
	let rows: Vec<Value> = (0..6)
		.map(
			|i| json!({"id": format!("r{i}"), "k": "text", "p": {"text": format!("draft line {i}")}}),
		)
		.collect();
	pane.frame(json!([["add", "draft", "dock", "ed", {"id": "draft", "k": "col", "c": rows}]]));
	pane.sync_range(bottom.0, bottom.1);
	let after = pane.app.ui.rect(notice).raw();
	assert!(after.y < before.y, "the notice ({after:?}) rose from {before:?}");
	assert_clears(&mut pane, notice, "r0");
	// Back in the window, the node neither shows it again nor lets go of it.
	pane.sync_range(0.0, 300.0);
	pane.sync_range(0.0, 300.0);
	assert!(pane.el("t0").is_some(), "the window is back at the top");
	assert_eq!(toasts(&pane), vec![notice], "a remounted toast keeps its notice");
	// Removed from the document, the node takes its notice down.
	pane.frame(json!([["del", "n"]]));
	pane.sync_range(0.0, 300.0);
	assert!(toasts(&pane).is_empty(), "a removed toast takes its notice down");
}

#[test]
fn a_toast_removed_out_of_the_window_goes_and_its_id_names_a_new_toast() {
	let mut pane = Pane::new();
	toast_over_a_long_transcript(&mut pane);
	assert_eq!(toasts(&pane).len(), 1, "a new toast shows");
	let height = pane.view.height(&mut pane.app.ui);
	let bottom = (height - 300.0, height);
	pane.sync_range(bottom.0, bottom.1);
	pane.sync_range(bottom.0, bottom.1);
	assert!(pane.el("t0").is_none(), "the window left the toast behind");
	pane.frame(json!([["del", "n"]]));
	pane.sync_range(bottom.0, bottom.1);
	assert!(toasts(&pane).is_empty(), "a toast removed out of the window takes its notice down");
	// The same id and props again: a new toast, shown once drawn.
	pane.frame(json!([["add", "n", "main", "t0",
		{"id": "n", "k": "toast", "p": {"text": "MCP: 3 servers connected"}}]]));
	pane.sync_range(bottom.0, bottom.1);
	pane.sync_range(0.0, 300.0);
	pane.sync_range(0.0, 300.0);
	assert!(pane.el("t0").is_some(), "the window is back at the top");
	assert_eq!(toasts(&pane).len(), 1, "a new toast under a used id shows");
}

/// Toasts that came with a restored snapshot (Tern starting, a phone
/// attaching or reconnecting) happened before the user was there: they stay
/// quiet until they change, and one added afterwards shows.
#[test]
fn a_toast_restored_from_a_snapshot_stays_quiet_until_it_changes() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "old", "k": "toast", "p": {"text": "Rewound 1 turn", "action": "undo"}},
		{"id": "a", "k": "text", "p": {"text": "hello"}},
	]}]]));
	let config = stencil_term::Config { surfaces: true, ..stencil_term::Config::default() };
	pane.screen = stencil_term::Screen::restore(&pane.screen.save(), config).expect("restores");
	pane.sync();
	assert!(pane.el("a").is_some(), "the restored transcript is drawn");
	assert!(toasts(&pane).is_empty(), "a restored toast stays quiet");
	pane.frame(json!([["add", "new", "main", null,
		{"id": "new", "k": "toast", "p": {"text": "MCP: 3 servers connected"}}]]));
	pane.sync();
	let shown = toasts(&pane);
	assert_eq!(shown.len(), 1, "a toast added after the restore shows");
	assert!(pane.app.ui.text_content(shown[0]).contains("3 servers"));
	pane.frame(json!([["set", "old", {"text": "Rewound 2 turns"}]]));
	pane.sync();
	let shown = toasts(&pane);
	assert_eq!(shown.len(), 1, "one toast at a time");
	assert!(
		pane.app.ui.text_content(shown[0]).contains("2 turns"),
		"a restored toast that changes shows"
	);
}

/// A screen restored under a mounted view (a window reattaching or
/// reconnecting) starts its stamps over: a table whose stamp in the new
/// document matches the one the view drew holds other rows, and the view
/// draws those, not the rows its state kept.
#[test]
fn a_table_restored_under_its_view_reads_the_new_rows() {
	let table = |ids: &[&str], n: usize| {
		let rows: Vec<Value> = ids
			.iter()
			.map(|id| json!({"id": id, "cells": {"name": id}}))
			.collect();
		json!({"cols": [{"id": "name", "head": "Name"}], "rows": rows, "empty": format!("none {n}")})
	};
	let revision = |pane: &Pane| {
		let doc = pane.screen.surfaces().live().expect("live").doc();
		doc.node_epoch(doc.get("t").expect("table"))
	};
	let rows = |pane: &Pane| {
		let mut rows: Vec<_> = attached_data_rows(pane, "sf-tbl-row")
			.into_iter()
			.map(|el| pane.app.ui.text_content(el))
			.collect();
		rows.sort();
		rows
	};
	let restore = |saved: &[u8]| {
		let config = stencil_term::Config { surfaces: true, ..stencil_term::Config::default() };
		stencil_term::Screen::restore(saved, config).expect("restores")
	};
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "t", "k": "table", "p": table(&["a"], 0)},
	]}]]));
	let one = pane.screen.save();
	pane.frame(json!([["set", "t", table(&["b", "c", "d"], 1)]]));
	let three = pane.screen.save();
	pane.screen = restore(&three);
	pane.sync();
	assert_eq!(rows(&pane), ["b", "c", "d"]);
	let drawn = revision(&pane);
	pane.screen = restore(&one);
	// Both replays stamp identical sequences (stencil-term pins that); the
	// revisions still differ, and none of the new instance was seen.
	let replayed = revision(&pane);
	assert_ne!(replayed, drawn);
	assert!(replayed.newer_than(Some(drawn)) && replayed.baseline(Some(drawn)).is_none());
	pane.fit();
	assert_eq!(rows(&pane), ["a"], "fit cannot reuse the other replay's row map");
	pane.frame(json!([["set", "t", table(&["e", "f"], 2)]]));
	pane.sync();
	assert_eq!(rows(&pane), ["e", "f"], "incremental edits follow the new instance");
}

#[test]
fn a_folded_call_updates_its_line_in_place_and_moves_with_it() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		bash("a", "Read", "done"),
		bash("b", "Build", "done"),
		bash("c", "Test", "done"),
		answer("reply"),
	]);
	let line = work_line(&pane, "Test");
	pane.frame(json!([["set", "c", {"intent": "verify release"}]]));
	pane.sync();
	assert_eq!(work_lines(&pane), ["Read", "Build", "Verify release"]);
	assert_eq!(work_line(&pane, "Verify release"), line);
	pane.frame(json!([["move", "c", "main", "b"]]));
	pane.sync();
	assert_eq!(work_lines(&pane), ["Read", "Verify release", "Build"]);
	assert_eq!(work_line(&pane, "Verify release"), line);
}

/// A window attaching to a host whose panes hold a run of omp's old status
/// toasts: the client restores the snapshot, then its clock starts, so the
/// old nodes arrive at that moment as far as the clock knows. None shows;
/// the next toast the program draws does.
#[test]
fn a_client_attaching_shows_no_toast_its_host_already_held() {
	let mut pane = Pane::new();
	let mut old: Vec<Value> = (0..40)
		.map(|i| {
			json!({"id": format!("tc{i}"), "k": "toast",
				"p": {"role": "omp.toast.status", "text": "Tool commands: added mcp__rumen_get_bead", "ttl": 2400}})
		})
		.collect();
	old.push(json!({"id": "rw", "k": "toast", "p": {"text": "Rewound 1 turn", "action": "undo"}}));
	old.push(json!({"id": "a", "k": "text", "p": {"text": "hello"}}));
	pane.screen.set_surface_clock(5_000);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": old}]]));
	let config = stencil_term::Config { surfaces: true, ..stencil_term::Config::default() };
	pane.screen = stencil_term::Screen::restore(&pane.screen.save(), config).expect("restores");
	pane.screen.set_surface_clock(900_000);
	pane.sync();
	assert!(pane.el("a").is_some(), "the restored transcript is drawn");
	assert!(toasts(&pane).is_empty(), "no toast the host held at attach shows");
	pane.screen.set_surface_clock(901_000);
	pane.frame(json!([["add", "new", "main", null,
		{"id": "new", "k": "toast", "p": {"role": "omp.toast.status", "text": "Rewound 2 turns", "ttl": 2400}}]]));
	pane.sync();
	let shown = toasts(&pane);
	assert_eq!(shown.len(), 1, "a toast drawn after the attach shows");
	assert!(pane.app.ui.text_content(shown[0]).contains("2 turns"));
}

/// A pane drawn out of sight (a hidden tab's picture, a phone's watch card)
/// shows none of its toasts over the pane on screen, and the toast stays
/// quiet once its pane comes into sight.
#[test]
fn a_toast_drawn_out_of_sight_stays_quiet() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "a", "k": "text", "p": {"text": "hello"}})]);
	pane.unseen = true;
	pane.frame(json!([["add", "t", "main", null,
		{"id": "t", "k": "toast", "p": {"text": "Rewound 1 turn", "action": "undo"}}]]));
	pane.sync();
	assert!(toasts(&pane).is_empty(), "a pane out of sight shows no toast");
	pane.unseen = false;
	pane.sync();
	assert!(toasts(&pane).is_empty(), "it stays quiet in sight");
	pane.frame(json!([["set", "t", {"text": "Rewound 2 turns"}]]));
	pane.sync();
	assert_eq!(toasts(&pane).len(), 1, "a change in sight shows");
}

/// A toast that arrived while its view drew nothing (its tab hidden, the
/// window away) shows when the view draws it within its stay, and not once
/// its stay (`ttl`, else the notice's own) ended.
#[test]
fn a_toast_drawn_after_its_stay_ended_stays_quiet() {
	let mut pane = Pane::new();
	pane.screen.set_surface_clock(10_000);
	pane.main(&[json!({"id": "a", "k": "text", "p": {"text": "hello"}})]);
	pane.frame(json!([
		["add", "act", "main", null, {"id": "act", "k": "toast", "p": {"text": "Rewound 1 turn", "action": "undo"}}],
		["add", "ttl", "main", null, {"id": "ttl", "k": "toast", "p": {"text": "Copied", "ttl": 2400}}],
	]));
	pane.screen.set_surface_clock(13_000);
	pane.sync();
	let shown = toasts(&pane);
	assert_eq!(shown.len(), 1, "one toast at a time");
	assert!(
		pane.app.ui.text_content(shown[0]).contains("Rewound"),
		"the action toast, 3 s into its 6 s, shows; the 2.4 s one after it does not"
	);
	pane.frame(json!([["add", "late", "main", null,
		{"id": "late", "k": "toast", "p": {"text": "Saved", "tone": "info"}}]]));
	pane.screen.set_surface_clock(19_000);
	pane.sync();
	let shown = toasts(&pane);
	assert!(
		shown
			.iter()
			.all(|&n| !pane.app.ui.text_content(n).contains("Saved")),
		"a toast drawn 6 s into its 5.2 s stays quiet"
	);
}

/// Elements in the document with class `class`, in document order: the
/// arena order of their ids says only when each was created.
fn with_class(pane: &Pane, class: &str) -> Vec<NodeId> {
	let ui = &pane.app.ui;
	let mut found = Vec::new();
	let mut stack = vec![ui.root()];
	while let Some(nid) = stack.pop() {
		if ui.has_class(nid, class) {
			found.push(nid);
		}
		stack.extend(ui.children(nid).iter().rev());
	}
	found
}

/// The clocks and spinners of a program lost for good stand still, in what it
/// had open and in what it had closed, and a redraw keeps the count.
#[test]
fn a_lost_programs_clocks_and_spinners_stand_still() {
	for closed in [false, true] {
		let mut pane = Pane::new();
		pane.screen.set_surface_clock(0);
		pane.frame(json!([
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				{"id": "call", "k": "tool", "p": {"name": "bash", "status": "running", "age": 5000}},
				{"id": "time", "k": "elapsed", "p": {"age": 3400}},
				{"id": "spin", "k": "spinner"}]}],
			["add", "dock", "s1", null, {"id": "dock", "k": "row", "c": [
				{"id": "docked", "k": "elapsed", "p": {"age": 1400}}]}],
		]));
		pane.sync();
		if closed {
			pane
				.screen
				.feed(&apc("x", &json!({"id": "s1", "keep": true})));
		}
		pane.screen.set_surface_clock(1000);
		pane.pass(1000.0);
		pane.screen.program_lost();
		pane.sync();
		let shown = |pane: &Pane| {
			["call", "time", "docked"].map(|id| pane.el(id).map(|el| pane.app.ui.text_content(el)))
		};
		let lost = shown(&pane);
		assert!(lost[0].as_deref().is_some_and(|t| t.contains("6.0s")), "{lost:?}");
		assert_eq!(lost[1].as_deref(), Some("4.4s"));
		assert_eq!(lost[2].as_deref(), (!closed).then_some("2.4s"));

		pane.pass(60_000.0);
		assert_eq!(shown(&pane), lost, "a minute later, closed={closed}");
		assert_eq!(pane.view.tick(&mut pane.app.ui, pane.now), None, "no text is due to change");
		pane.ui_font += 1.0;
		pane.sync();
		assert_eq!(shown(&pane), lost, "drawn again, closed={closed}");
		let strip = all(&pane, "[data-id='spin'] .strip")[0];
		let style = &pane.app.ui.node(strip).style().computed;
		assert_eq!(style.get(Property::AnimationPlayState).to_string(), "paused");
	}
}

/// A wide table a lost program left still follows its scroll: the first
/// column covers what goes under it, and the edge fade ends with the columns.
#[test]
fn a_lost_programs_wide_table_follows_its_scroll() {
	let mut pane = Pane::new();
	let row = |cell: &str| format!("|{}\n", format!(" {cell} |").repeat(12));
	let text = format!("{}{}{}", row(&"head".repeat(12)), row("---"), row(&"cell".repeat(12)));
	pane.main(&[json!({"id": "m", "k": "md", "p": {"text": text}})]);
	pane.sync();
	pane.screen.program_lost();
	pane.sync();
	pane.pass(16.0);
	let table = all(&pane, "[data-id='m'] .tbl")[0];
	let cell = all(&pane, "[data-id='m'] .tbl td")[0];
	let drawn = |pane: &Pane| {
		let get = |el, property| {
			let style = &pane.app.ui.node(el).style().computed;
			style.get(property).to_string()
		};
		(get(cell, Property::BackdropFilter), get(table, Property::MaskImage))
	};
	let rest = drawn(&pane);
	let ui = &mut pane.app.ui;
	let end = ui.scroll_size(table).w - ui.client_size(table).w;
	assert!(end > 100.0, "the table is wider than the pane");
	ui.scroll_to(table, end, 0.0, stencil_ui::ScrollBehavior::Instant);
	pane.pass(16.0);
	let scrolled = drawn(&pane);
	assert_ne!(scrolled.0, rest.0, "the pinned column covers the others");
	assert_ne!(scrolled.1, rest.1, "the last column is not faded");
}

/// Lets document time run `ms` and the view tick, as a host's frames do.
fn elapse(pane: &mut Pane, ms: f64) {
	pane.now += ms;
	pane.app.ui.update(pane.now);
	pane.view.tick(&mut pane.app.ui, pane.now);
	if let Some(beside) = &mut pane.beside {
		beside.tick(&mut pane.app.ui, pane.now);
	}
	pane.app.ui.update(pane.now);
}

#[test]
fn a_dock_node_with_an_exit_stays_inert_until_it_is_over_and_a_return_cancels_it() {
	let mut pane = Pane::new();
	let status = json!({"id": "act.status", "k": "col", "p": {"role": "omp.hud.status"}, "c": [
		{"id": "w", "k": "row", "p": {"role": "omp.working"}, "c": [
			{"id": "w.label", "k": "text", "p": {"text": "Diagnosing the refusal"}},
		]},
	]});
	let todo =
		json!({"id": "act.todo", "k": "text", "p": {"role": "omp.hud.todo", "text": "Plan 2/4"}});
	let line = |kids: Vec<Value>| json!({"id": "act", "k": "row", "p": {"role": "omp.hud.activity"}, "c": kids});
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [line(vec![status.clone(), todo.clone()])]}],
	]));
	pane.sync();
	let col = pane.el("act.status").expect("status drawn");
	let act = pane.el("act").expect("line drawn");
	// The turn ends: the status rows leave over their exit, in place, taking
	// no input and naming no node; the todo keeps its element.
	let todo_el = pane.el("act.todo").expect("todo drawn");
	pane.frame(json!([["del", "act.status"]]));
	pane.sync();
	assert_eq!(pane.el("act.status"), None, "the ghost is no node's element");
	assert_eq!(pane.el("act.todo"), Some(todo_el));
	let ui = &mut pane.app.ui;
	assert!(ui.is_attached(col) && ui.has_class(col, "sf-ghost"), "it stays, leaving");
	assert!(ui.attr(col, "inert").is_some() && ui.attr(col, "aria-hidden").is_some());
	assert!(ui.box_size(col).w > 0.0 && ui.box_size(col).h > 0.0, "still laid out where it was");
	let r = ui.rect(col).raw();
	let hit = ui.hit_test(r.x + 4.0, r.center().y);
	assert!(
		hit.is_none_or(|h| h != col && !ui.ancestors(h).any(|a| a == col)),
		"the pointer passes through it"
	);
	elapse(&mut pane, 60.0);
	assert!(pane.app.ui.is_attached(col), "mid-exit it still shows");
	elapse(&mut pane, 100.0);
	assert!(!pane.app.ui.contains(col), "gone once its exit is over");
	assert_eq!(pane.app.ui.children(act).len(), 1, "only the todo is left");

	// A turn that comes back mid-exit ends that exit at once: no ghost beside
	// the new rows.
	pane.frame(json!([["add", "act.status", "act", "act.todo", status]]));
	pane.sync();
	pane.frame(json!([["del", "act.status"]]));
	pane.sync();
	let ghost = with_class(&pane, "sf-ghost");
	assert_eq!(ghost.len(), 1, "the status rows leave again");
	elapse(&mut pane, 40.0);
	pane.frame(json!([["add", "act.status", "act", "act.todo", status]]));
	pane.sync();
	assert!(!pane.app.ui.contains(ghost[0]), "the return removes the ghost");
	assert!(with_class(&pane, "sf-ghost").is_empty());
	let back = pane.el("act.status").expect("status drawn again");
	assert_eq!(
		pane.app.ui.children(act),
		[back, todo_el],
		"the line holds the new rows and the todo"
	);

	// The line leaves (its kind changes to omp's empty slot): the old row
	// stays, its height held, while it fades; then it goes in one step (what
	// it held up glides on transforms alone). A return mid-exit takes over its
	// room: the ghost goes at once.
	let height = pane.app.ui.box_size(act).h;
	pane.frame(json!([["del", "act"], ["add", "act", "dock", null, {"id": "act", "k": "col"}]]));
	pane.sync();
	assert!(pane.app.ui.has_class(act, "sf-ghost"), "the old line leaves as a ghost");
	elapse(&mut pane, 60.0);
	assert_eq!(pane.app.ui.box_size(act).h, height, "its height holds while it fades");
	pane.frame(json!([["del", "act"], ["add", "act", "dock", null, line(vec![todo])]]));
	pane.sync();
	assert!(!pane.app.ui.contains(act), "the return removes the old line");
	assert!(with_class(&pane, "sf-ghost").is_empty(), "no ghost is left");
	let new = pane.el("act").expect("the new line");
	assert!(pane.app.ui.box_size(new).h >= 26.0, "it takes its full height at once");
	// Leaving for good: gone once its exit is over, height and all.
	pane.frame(json!([["del", "act"], ["add", "act", "dock", null, {"id": "act", "k": "col"}]]));
	pane.sync();
	elapse(&mut pane, 160.0);
	assert!(!pane.app.ui.contains(new), "gone once its exit is over");
}

#[test]
fn a_dock_node_without_an_exit_goes_at_once() {
	let mut pane = Pane::new();
	let line = json!({"id": "act", "k": "row", "p": {"role": "omp.hud.activity"}, "c": [
		{"id": "act.todo", "k": "text", "p": {"role": "omp.hud.todo", "text": "Plan"}},
		{"id": "note", "k": "text", "p": {"text": "no exit"}},
	]});
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [line]}],
	]));
	pane.sync();
	let note = pane.el("note").expect("note drawn");
	pane.frame(json!([["del", "note"]]));
	pane.sync();
	assert!(!pane.app.ui.contains(note), "an element without an exit goes at once");
}

#[test]
fn a_view_out_of_sight_shows_what_comes_to_and_leaves_its_dock_at_once() {
	let mut pane = Pane::new();
	let line = json!({"id": "act", "k": "row", "p": {"role": "omp.hud.activity"}, "c": [
		{"id": "act.todo", "k": "text", "p": {"role": "omp.hud.todo", "text": "Plan 2/4"}},
	]});
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "said", "k": "text", "p": {"text": "The transcript so far"}},
		]}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col"}],
	]));
	pane.sync();
	// Its pane leaves the screen, and a turn starts meanwhile: the activity
	// line comes to the dock.
	pane.app.ui.set_style(pane.host, "margin-top:240px");
	pane.hide(true);
	pane.unseen = true;
	pane.frame(json!([["add", "act", "dock", null, line]]));
	// The host lays the pane out where nothing sees it for a picture of it (a
	// thumbnail, a parked pane's face) and draws it there: `main` last showed
	// nowhere, and the picture is taken at once.
	pane.app.ui.style(pane.host).clear(Property::Display);
	pane.sync();
	elapse(&mut pane, 16.0);
	let region = pane.region();
	let shown = pane.app.ui.rect(region).raw().y;
	elapse(&mut pane, 2000.0);
	assert_eq!(
		shown,
		pane.app.ui.rect(region).raw().y,
		"the transcript shows in its place at once, not gliding there from the window's top"
	);
	// The turn ends: the line goes at once, leaving no ghost in the picture.
	let act = pane.el("act").expect("line drawn");
	pane.frame(json!([["del", "act"], ["add", "act", "dock", null, {"id": "act", "k": "col"}]]));
	pane.sync();
	assert!(!pane.app.ui.contains(act), "it does not stay to leave");
	assert!(with_class(&pane, "sf-ghost").is_empty());
}

#[test]
fn a_new_intent_keeps_the_old_text_over_it_until_it_has_left() {
	let mut pane = Pane::new();
	let label = |text: &str| json!({"spans": [{"t": text}], "role": "omp.working.label"});
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "act", "k": "row", "p": {"role": "omp.hud.activity"}, "c": [
				{"id": "w", "k": "row", "p": {"role": "omp.working"}, "c": [
					{"id": "w.label", "k": "shimmer", "p": label("Reading the frame loop")},
				]},
			]},
		]}],
	]));
	pane.sync();
	let shimmer = pane.el("w.label").expect("label drawn");
	pane.frame(json!([["set", "w.label", label("Wiring the service")]]));
	pane.sync();
	assert_eq!(pane.el("w.label"), Some(shimmer), "the label keeps its element");
	let was = with_class(&pane, "sf-was");
	assert_eq!(was.len(), 1, "the old text stays over the new while it leaves");
	assert_eq!(pane.app.ui.text_content(was[0]), "Reading the frame loop");
	assert_eq!(pane.app.ui.parent(was[0]), Some(shimmer));
	// A second change cuts the first one's exit short: one old text at a time.
	pane.frame(json!([["set", "w.label", label("Running the tests")]]));
	pane.sync();
	let was = with_class(&pane, "sf-was");
	assert_eq!(was.len(), 1);
	assert_eq!(pane.app.ui.text_content(was[0]), "Wiring the service");
	elapse(&mut pane, 200.0);
	assert!(with_class(&pane, "sf-was").is_empty(), "gone once it has left");
	assert_eq!(pane.app.ui.text_content(shimmer), "Running the tests");
}

#[test]
fn editor_line_decorations_never_enter_native_copy_or_cursor_offsets() {
	let text = "alpha\nβ😀\n";
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {
				"text": text,
				"cursor": 0,
				"gutter": ["1 ", "2 ", "3 "],
				"virt": [" hint", " diagnostic", "empty line hint"],
			}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let moved = pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::MoveDown { extend: false }))
		.expect("moving across a gutter applies");
	assert_eq!(moved.event.expect("caret event")["cursor"], 6);
	pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::SelectAll))
		.expect("select all applies");
	let copied = pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::Copy))
		.expect("copy applies");
	assert_eq!(copied.copy.as_ref().map(|c| c.text.as_str()), Some(text));
	let hints = with_class(&pane, "sf-ed-virt");
	let last = *hints.last().expect("trailing empty line has virtual text");
	assert_eq!(pane.app.ui.text_content(last), "empty line hint");
	// The edits redraw the flow (its spans anew, as ever): lay it out first.
	assert!(pane.app.ui.rect(last).raw().y > pane.app.ui.rect(hints[1]).raw().y);
}

/// omp draws a pasted image as a token whose `decor` range names the
/// image's blob: copying the token copies the picture, in HTML among the
/// text, or alone when it is all that is selected.
#[test]
fn copying_an_image_token_copies_the_image() {
	use stencil_encoding::base64::{Engine as _, STANDARD};

	let mut png = Vec::new();
	stencil_image::encode_png(3, 2, &[stencil_ui::color::Rgba8::new(9, 9, 9, 255); 6], &mut png)
		.expect("PNG");
	let (blob, wire) = image_blob(&png, "image/png");
	let token = "🖼 #1";
	let token16 = token.encode_utf16().count();
	let mut pane = Pane::new();
	pane.screen.feed(&wire);
	let field = |text: &str, from: usize, blob: &str| {
		json!({"text": text, "cursor": 0, "decor": [
			{"from": from, "to": from + token16, "s": "accent strong", "blob": blob},
		]})
	};
	let text = format!("a<b>\n{token} c");
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": field(&text, 5, &blob)},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let mixed = copy_all(&mut pane);
	assert_eq!(mixed.text.as_deref(), Some(text.as_str()), "the text as drawn");
	assert!(mixed.image.is_none(), "text around the image: no picture flavor");
	let html = mixed.html.expect("HTML with the image");
	let img = format!(r#"<img src="data:image/png;base64,{}""#, STANDARD.encode(&png));
	assert!(html.contains(&format!("a&lt;b&gt;<br>{img}")), "{html}");

	pane.frame(json!([["set", "ed", field(&format!(" {token}\n"), 1, &blob)]]));
	pane.sync();
	let alone = copy_all(&mut pane);
	assert_eq!(alone.text, None, "the picture alone, so apps paste it");
	assert_eq!(alone.image.map(|i| (i.width, i.height)), Some((3, 2)));
	assert!(alone.html.is_some_and(|html| html.contains(&img)));

	let missing = "0".repeat(64);
	pane.frame(json!([["set", "ed", field(&format!(" {token}\n"), 1, &missing)]]));
	pane.sync();
	let gone = copy_all(&mut pane);
	assert_eq!(
		gone.text.as_deref(),
		Some(format!(" {token}\n").as_str()),
		"a missing blob stays text"
	);
	assert!(gone.html.is_none() && gone.image.is_none());
}

#[test]
fn richtext_atom_motion_and_selection_snap_to_whole_chips() {
	for phone in [false, true] {
		let atom = json!({"type": "secret", "id": "", "ephemeral": true, "n": 1});
		let mut pane = Pane::new();
		pane.phone = phone;
		pane.frame(json!([
			["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
				{"id": "ed", "k": "editor", "p": {
					"text": "a#🔒1b", "cursor": 1, "decor": [
						{"from": 1, "to": 5, "atom": true, "richAtom": atom, "plain": ""},
					],
				}},
			]}],
			["focus", "ed"],
		]));
		pane.sync();

		let edit = |pane: &mut Pane, cmd| {
			pane
				.view
				.edit(&mut pane.app.ui, EditOp::Command(cmd))
				.expect("native edit")
		};
		let right = edit(&mut pane, EditCommand::MoveRight { extend: false });
		assert_eq!(right.event.expect("caret move")["cursor"], 5);
		let left = edit(&mut pane, EditCommand::MoveLeft { extend: false });
		assert_eq!(left.event.expect("caret move")["cursor"], 1);
		edit(&mut pane, EditCommand::MoveRight { extend: true });
		assert_eq!(pane.selected("ed"), "#🔒1");
		edit(&mut pane, EditCommand::MoveLeft { extend: true });
		assert_eq!(pane.selected("ed"), "");

		let tap = pane
			.view
			.host_select(&mut pane.app.ui, 4, 4)
			.expect("host moved the caret");
		assert_eq!(tap.event.expect("snapped caret")["cursor"], 5);
		pane
			.view
			.host_select(&mut pane.app.ui, 4, 2)
			.expect("host selected part of a chip");
		let cut = edit(&mut pane, EditCommand::Cut);
		let event = cut.event.expect("one replacement");
		assert_eq!(event["from"], 1);
		assert_eq!(event["to"], 5);
		let copied = pane
			.view
			.clipboard(cut.copy.expect("cut copied the chip"), pane.screen.surfaces());
		assert_eq!(copied.text.as_deref(), Some(""), "ephemeral chips have no plain fallback");
		assert_eq!(
			serde_json::from_slice::<Value>(&copied.custom[0].1).expect("RichText JSON"),
			json!({"v": 1, "parts": [atom]}),
		);
	}
}

#[test]
fn richtext_atom_deletion_uses_predicted_offsets_on_desktop_and_phone() {
	for phone in [false, true] {
		let mut pane = Pane::new();
		pane.phone = phone;
		pane.frame(json!([
			["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
				{"id": "ed", "k": "editor", "p": {
					"text": "a#🔒1#🔒2z", "cursor": 5, "decor": [
						{"from": 1, "to": 5, "atom": true},
						{"from": 5, "to": 9, "atom": true},
					],
				}},
			]}],
			["focus", "ed"],
		]));
		pane.sync();

		for (cmd, len) in [(EditCommand::DeleteBackward, 10), (EditCommand::DeleteForward, 6)] {
			let deleted = pane
				.view
				.edit(&mut pane.app.ui, EditOp::Command(cmd))
				.and_then(|edited| edited.event)
				.expect("atom at the caret is deleted natively");
			assert_eq!(
				deleted,
				json!({"ev": "edit", "sf": "s1", "id": "ed", "from": 1, "to": 5, "text": "", "cursor": 1, "len": len}),
			);
		}
	}
}

#[test]
fn richtext_legacy_delete_is_per_decoration_and_only_on_phone() {
	for phone in [false, true] {
		let mut pane = Pane::new();
		pane.phone = phone;
		pane.frame(json!([
			["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
				{"id": "ed", "k": "editor", "p": {
					"text": "old off #🔒1", "cursor": 3, "decor": [
						{"from": 0, "to": 3, "s": "strong"},
						{"from": 4, "to": 7, "s": "strong", "atom": false},
						{"from": 8, "to": 12, "s": "strong", "atom": true},
					],
				}},
			]}],
			["focus", "ed"],
		]));
		pane.sync();

		let backspace = EditOp::Command(EditCommand::DeleteBackward);
		assert_eq!(pane.view.accepts(&pane.app.ui, backspace), phone);
		pane.frame(json!([["set", "ed", {"cursor": 7}]]));
		pane.sync();
		assert!(!pane.view.accepts(&pane.app.ui, backspace), "explicit false opts out");
	}
}

#[test]
fn richtext_word_motion_word_deletion_and_paste_keep_atoms_whole() {
	for phone in [false, true] {
		let mut pane = Pane::new();
		pane.phone = phone;
		pane.frame(json!([
			["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
				{"id": "ed", "k": "editor", "p": {
					"text": "a one two b", "cursor": 2, "decor": [{"from": 2, "to": 9, "atom": true}],
				}},
			]}],
			["focus", "ed"],
		]));
		pane.sync();

		let edit = |pane: &mut Pane, op| {
			pane
				.view
				.edit(&mut pane.app.ui, op)
				.and_then(|e| e.event)
				.expect("a program edit")
		};
		let right = edit(&mut pane, EditOp::Command(EditCommand::MoveWordRight { extend: false }));
		assert_eq!(right["cursor"], 9);
		let left = edit(&mut pane, EditOp::Command(EditCommand::MoveWordLeft { extend: false }));
		assert_eq!(left["cursor"], 2);
		let deleted = edit(&mut pane, EditOp::Command(EditCommand::DeleteWordForward));
		assert_eq!((deleted["from"].as_u64(), deleted["to"].as_u64()), (Some(2), Some(9)));
		pane.frame(json!([["set", "ed", {"text": "a  b", "cursor": 2, "decor": []}]]));
		pane.sync();
		pane.frame(json!([["set", "ed", {
			"text": "a one two b", "cursor": 9, "decor": [{"from": 2, "to": 9, "atom": true}],
		}]]));
		pane.sync();
		let deleted = edit(&mut pane, EditOp::Command(EditCommand::DeleteWordBackward));
		assert_eq!((deleted["from"].as_u64(), deleted["to"].as_u64()), (Some(2), Some(9)));
		pane.frame(json!([["set", "ed", {"text": "a  b", "cursor": 2, "decor": []}]]));
		pane.sync();
		pane.frame(json!([["set", "ed", {
			"text": "a one two b", "cursor": 9, "decor": [{"from": 2, "to": 9, "atom": true}],
		}]]));
		pane.sync();
		pane
			.view
			.host_select(&mut pane.app.ui, 4, 6)
			.expect("select inside chip");
		let pasted = edit(&mut pane, EditOp::Insert("😀"));
		assert_eq!(
			pasted,
			json!({"ev": "edit", "sf": "s1", "id": "ed", "from": 2, "to": 9, "text": "😀", "cursor": 4, "len": 11}),
		);
	}
}

#[test]
fn richtext_pointer_selection_maps_through_a_pending_utf16_replacement() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {
				"text": "😀 xx one two Z", "cursor": 0, "decor": [
					{"from": 6, "to": 13, "s": "strong", "atom": true,
					 "richAtom": {"type": "secret", "id": "one-two"}, "plain": "@s:one-two"},
				],
			}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	pane
		.view
		.host_select(&mut pane.app.ui, 0, 5)
		.expect("selects before the chip");
	pane
		.view
		.edit(&mut pane.app.ui, EditOp::Insert("q"))
		.expect("pending replacement");
	let _ = pane.events();

	let chip = with_class(&pane, "sf-t-strong")[0];
	let rect = pane.app.ui.rect(chip).raw();
	let at = |fraction| Vec2::new(rect.x + rect.w * fraction, rect.center().y);
	pane.press(at(0.8), 1);
	pane.release(at(0.8));
	let events = pane.events();
	let caret = events
		.iter()
		.find(|event| event["ev"] == "edit")
		.expect("pointer caret");
	assert_eq!(caret["cursor"], 9, "pointer targets the expected end, not the old 13");
	assert_eq!(caret["len"], 11);

	pane.press(at(0.8), 1);
	pane.move_to(at(0.2));
	pane.release(at(0.2));
	assert_eq!(pane.selected("ed"), "one two");
	let copy = pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::Copy))
		.and_then(|e| e.copy)
		.expect("drag selected the whole atom");
	let clipboard = pane.view.clipboard(copy, pane.screen.surfaces());
	assert_eq!(clipboard.text.as_deref(), Some("@s:one-two"));
}

#[test]
fn copying_richtext_preserves_atoms_and_exposes_only_plain_projections() {
	use stencil_encoding::base64::{Engine as _, STANDARD};

	let mut png = Vec::new();
	stencil_image::encode_png(1, 1, &[stencil_ui::color::Rgba8::new(9, 9, 9, 255)], &mut png)
		.expect("PNG");
	let (blob, wire) = image_blob(&png, "image/png");
	let image = json!({"type": "image", "n": 1, "blob": blob});
	let secret = json!({"type": "secret", "id": "db"});
	let paste = json!({"type": "paste", "n": 1, "content": ["x<&\"", secret]});
	let mut pane = Pane::new();
	pane.screen.feed(&wire);
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {
				"text": "#📷1 #🔒db #📄1", "cursor": 0, "decor": [
					{"from": 0, "to": 4, "atom": true, "richAtom": image, "plain": ""},
					{"from": 5, "to": 10, "atom": true, "richAtom": secret, "plain": "@s:db"},
					{"from": 11, "to": 15, "atom": true, "richAtom": paste, "plain": "x<&\"@s:db"},
				],
			}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();

	let copied = copy_all(&mut pane);
	assert_eq!(copied.text.as_deref(), Some(" @s:db x<&\"@s:db"));
	assert!(copied.image.is_none(), "an image in mixed content is in HTML, not a bitmap");
	let [(flavor, bytes)] = copied.custom.as_slice() else {
		panic!("expected one RichText flavor");
	};
	assert_eq!(flavor, OMP_RICHTEXT_FLAVOR);
	assert_eq!(
		serde_json::from_slice::<Value>(bytes).expect("RichText JSON"),
		json!({"v": 1, "parts": [image, " ", secret, " ", paste]}),
	);
	let html = copied.html.expect("RichText in HTML");
	let src = STANDARD.encode(&png);
	assert!(html.contains(&format!(r#"<img src="data:image/png;base64,{src}" data-omp-atom="#)));
	assert!(html.contains(r#" alt="">"#));
	assert!(html.contains(">@s:db</span>"));
	assert!(html.contains(r#"data-omp-atom="{&quot;"#));
	assert!(html.contains(r"x&lt;&amp;\&quot;"), "quotes in the atom JSON are escaped: {html}");
	assert!(html.contains(">x&lt;&amp;\"@s:db</span>"));
	assert!(!html.contains("#🔒") && !html.contains("#📄") && !html.contains("#📷"));

	pane
		.view
		.host_select(&mut pane.app.ui, 1, 2)
		.expect("selecting inside the image");
	let copy = pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::Copy))
		.and_then(|edited| edited.copy)
		.expect("image copied");
	let alone = pane.view.clipboard(copy, pane.screen.surfaces());
	assert_eq!(alone.text, None);
	assert_eq!(alone.image.map(|i| (i.width, i.height)), Some((1, 1)));
}

#[test]
fn copying_richtext_with_missing_image_bytes_keeps_metadata_but_no_glyph() {
	let mut pane = Pane::new();
	let atom = json!({"type": "image", "n": 1, "blob": "absent"});
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {
				"text": "😀#📷1", "cursor": 0, "decor": [
					{"from": 2, "to": 6, "atom": true, "richAtom": atom},
					{"from": 0, "to": 1, "atom": true, "plain": "invalid surrogate offset"},
				],
			}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();

	let copy = copy_all(&mut pane);
	assert_eq!(copy.text.as_deref(), Some("😀"));
	assert!(copy.image.is_none());
	assert_eq!(
		serde_json::from_slice::<Value>(&copy.custom[0].1).expect("RichText JSON"),
		json!({"v": 1, "parts": ["😀", atom]}),
	);
	let html = copy.html.expect("structured HTML without image bytes");
	assert!(html.contains("😀<span data-omp-atom="));
	assert!(!html.contains("<img") && !html.contains("#📷"));
}

/// Selects all of the focused editor and copies it as the host would put it
/// on the clipboard.
fn copy_all(pane: &mut Pane) -> stencil_ui::ClipboardData {
	pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::SelectAll))
		.expect("select all applies");
	let copied = pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::Copy))
		.and_then(|edited| edited.copy)
		.expect("copy applies");
	pane.view.clipboard(copied, pane.screen.surfaces())
}

/// omp collapses a long paste into a token standing for it, its text on the
/// token's card in the composer's chips row: copying the token copies that
/// text, in the plain text and the HTML, while the same characters typed
/// outside a token stay as they are.
#[test]
fn copying_a_pasted_text_token_copies_its_text() {
	let mut png = Vec::new();
	stencil_image::encode_png(1, 1, &[stencil_ui::color::Rgba8::new(9, 9, 9, 255)], &mut png)
		.expect("PNG");
	let (blob, wire) = image_blob(&png, "image/png");
	let (paste, image) = ("📄 #1", "🖼 #1");
	// The `decor` range over the first `part` in `text`.
	let token = |text: &str, part: &str| {
		let from = text[..text.find(part).expect("in the text")]
			.encode_utf16()
			.count();
		json!({"from": from, "to": from + part.encode_utf16().count(), "s": "accent strong"})
	};
	let mut pane = Pane::new();
	pane.screen.feed(&wire);

	let text = format!("see {paste} not {paste}");
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "chips", "k": "row", "p": {"role": "omp.composer.chips"}, "c": [
					{"id": "c1", "k": "card", "p": {"role": "omp.composer.chip", "kind": "paste",
						"expansion": "one\n<two>", "head": [{"s": "strong", "t": paste}]}},
				]},
				{"id": "ed", "k": "editor", "p": {
					"text": text, "cursor": 0, "decor": [token(&text, paste)],
				}},
			]},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let copied = copy_all(&mut pane);
	assert_eq!(
		copied.text.as_deref(),
		Some(format!("see one\n<two> not {paste}").as_str()),
		"the token, not its look-alike, copies as the pasted text"
	);
	assert!(copied.html.is_none() && copied.image.is_none());

	let text = format!("{image} {paste}");
	let mut decor = token(&text, image);
	decor["blob"] = json!(blob);
	pane.frame(json!([["set", "ed", {
		"text": text, "cursor": 0, "decor": [decor, token(&text, paste)],
	}]]));
	pane.sync();
	let copied = copy_all(&mut pane);
	assert_eq!(copied.text.as_deref(), Some(format!("{image} one\n<two>").as_str()));
	let html = copied.html.expect("HTML with the image");
	assert!(html.ends_with("> one<br>&lt;two&gt;</div>"), "{html}");

	let mut decor = token(paste, paste);
	decor["plain"] = json!("");
	pane.frame(json!([["set", "ed", {"text": paste, "decor": [decor]}]]));
	pane.sync();
	let copied = copy_all(&mut pane);
	assert_eq!(
		copied.text.as_deref(),
		Some(""),
		"an explicit empty fallback overrides the legacy card"
	);
	assert!(copied.html.is_none() && copied.custom.is_empty(), "plain-only isn't structured");

	// A structured paste atom carrying a nested image embeds its hidden bitmap
	// in HTML while keeping secret atoms on their safe @s:<id> external plain
	// fallback.
	let lock = "🔒 #deploy";
	let mixed = format!("use {lock} {paste}");
	let mut lock_decor = token(&mixed, lock);
	lock_decor["atom"] = json!(true);
	lock_decor["richAtom"] = json!({"type": "secret", "id": "deploy"});
	lock_decor["plain"] = json!("@s:deploy");
	let mut paste_decor = token(&mixed, paste);
	paste_decor["atom"] = json!(true);
	paste_decor["richAtom"] = json!({
		"type": "paste",
		"n": 1,
		"wrapped": true,
		"content": ["inside ", {"type": "image", "n": 1, "blob": blob}],
	});
	paste_decor["plain"] = json!("inside ");
	pane.frame(json!([["set", "ed", {"text": mixed, "decor": [lock_decor, paste_decor]}]]));
	pane.sync();
	let copied = copy_all(&mut pane);
	assert_eq!(copied.text.as_deref(), Some("use @s:deploy inside "));
	assert!(copied.image.is_none());
	assert_eq!(copied.custom.len(), 1);
	assert_eq!(copied.custom[0].0, tern_surface::OMP_RICHTEXT_FLAVOR);
	let html = copied.html.expect("rich HTML flavor");
	assert!(html.contains("data-omp-atom="), "{html}");
	assert!(html.contains(r#"data-omp-image="1" hidden src="data:image/png;base64,"#), "{html}");
}

#[test]
fn gutters_share_a_column_and_follow_wrapped_lines() {
	let long = "abcdefghij ".repeat(30);
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(350.0, 600.0, 1.0);
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {
				"text": format!("{long}\ntail"), "cursor": 0,
				"gutter": ["1 ", "100 "],
			}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let ui = &pane.app.ui;
	let ed = pane.el("ed").expect("editor drawn");
	let flow = ui.children(ui.children(ed)[0])[0];
	let glyph = |pane: &Pane, text: &str| {
		let ui = &pane.app.ui;
		let node = ui
			.children(flow)
			.iter()
			.copied()
			.find(|&child| ui.text_content(child) == text)
			.expect("source text drawn");
		ui.caret_rect(TextPos::new(ui, node, 0))
			.expect("source glyph laid out")
	};
	let first = glyph(&pane, &long);
	let tail = glyph(&pane, "tail");
	assert!(tail.y - first.y > first.h * 2.0, "the source actually wraps");
	assert!((tail.x - first.x).abs() < 0.5, "every line has the same text column");
	for (gutter, row) in with_class(&pane, "sf-ed-gutter")
		.into_iter()
		.zip([first, tail])
	{
		let rect = ui.rect_now(gutter).raw();
		assert!((rect.y - row.y).abs() < 0.5, "gutter follows its source line");
		assert!(rect.h <= row.h + 0.5, "gutter never wraps");
		assert!(rect.x + rect.w <= row.x + 0.5, "gutter stays outside the source text");
	}

	pane.frame(json!([["set", "ed", {"anchor": 0, "cursor": 10}]]));
	pane.sync();
	let wrapped = stencil_ui::input::Preedit { text: long.clone().into(), cursor: None };
	pane.view.compose(&mut pane.app.ui, Some(&wrapped));
	pane.sync();
	let ui = &pane.app.ui;
	let gutter = with_class(&pane, "sf-ed-gutter")[0];
	assert!(glyph(&pane, &long[10..]).y > first.y + first.h, "replacement wraps before the suffix");
	assert!((ui.rect_now(gutter).raw().y - first.y).abs() < 0.5, "gutter stays on the first row");
	pane.view.compose(&mut pane.app.ui, None);

	pane.frame(json!([["set", "ed", {"anchor": 1, "cursor": long.len()}]]));
	pane.sync();
	let marked = stencil_ui::input::Preedit { text: "短".into(), cursor: None };
	for preedit in [Some(&marked), None] {
		pane.view.compose(&mut pane.app.ui, preedit);
		pane.sync();
		let ui = &pane.app.ui;
		let gutter = with_class(&pane, "sf-ed-gutter")[1];
		let row = glyph(&pane, "tail");
		assert!((ui.rect_now(gutter).raw().y - row.y).abs() < 0.5, "gutter follows its source line");
	}

	for (anchor, cursor) in [(1, 4), (0, 4), (4, 0)] {
		pane.frame(json!([["set", "ed", {
			"text": "ab\ncd\nef", "anchor": anchor, "cursor": cursor, "gutter": ["1", "100", "3"],
		}]]));
		pane.sync();
		let x = glyph(&pane, "ef").x;
		pane.view.compose(&mut pane.app.ui, Some(&marked));
		pane.sync();
		assert_eq!(glyph(&pane, "ef").x, x, "hidden label keeps its column width");
		let labels = with_class(&pane, "sf-ed-gutter")
			.into_iter()
			.map(|n| pane.app.ui.text_content(n))
			.collect::<Vec<_>>();
		assert_eq!(labels, ["1", "3"]);
		pane.view.compose(&mut pane.app.ui, None);
		pane.sync();
		assert_eq!(glyph(&pane, "ef").x, x, "cancelling keeps the column aligned");
	}

	pane.frame(json!([["set", "ed", {"text": "abc", "anchor": 0, "cursor": 0, "gutter": ["9"]}]]));
	pane.sync();
	pane.view.compose(&mut pane.app.ui, Some(&marked));
	pane.sync();
	let narrow = glyph(&pane, "abc").x;
	pane.frame(json!([["set", "ed", {"gutter": ["100"]}]]));
	pane.sync();
	assert!(glyph(&pane, "abc").x > narrow, "a wider label moves the text during composition");
	pane.frame(json!([["set", "ed", {"gutter": []}]]));
	pane.sync();
	assert!(glyph(&pane, "abc").x < narrow, "removing the gutter releases its padding");
	assert_eq!(with_class(&pane, "sf-ed-preedit").len(), 1);
}

#[test]
fn nowrap_clips_a_long_line_instead_of_wrapping_it() {
	let long = "x".repeat(300);
	let mut pane = Pane::new();
	let sizes = |pane: &Pane| {
		let ed = pane.el("ed").expect("editor drawn");
		let ui = &pane.app.ui;
		let scroll = ui.children(ed)[0];
		(ui.scroll_size(scroll).w, ui.client_size(scroll).w)
	};
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": long, "cursor": 0, "nowrap": true}},
		]}],
	]));
	pane.sync();
	let (wide, client) = sizes(&pane);
	assert!(wide > client + 1.0, "a nowrap line overflows sideways: {wide} in {client}");
	pane.frame(json!([["set", "ed", {"nowrap": false}]]));
	pane.sync();
	let (wide, client) = sizes(&pane);
	assert!(wide <= client + 1.0, "soft wrap keeps the line inside: {wide} in {client}");
}

#[test]
fn topline_scrolls_to_the_named_line_and_ignores_the_caret() {
	let text = (0..20)
		.map(|i| format!("line {i}"))
		.collect::<Vec<_>>()
		.join("\n");
	let mut pane = Pane::new();
	let editor = |id: &str, topline: Value| {
		json!({"id": id, "k": "editor", "p": {
			"text": text, "cursor": 0, "maxLines": 3, "topline": topline,
		}})
	};
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			editor("plain", Value::Null),
			editor("top", json!(8)),
		]}],
	]));
	pane.sync();
	pane.sync();
	fn scroll_top(pane: &Pane, id: &str) -> f32 {
		let ed = pane.el(id).expect("editor drawn");
		let ui = &pane.app.ui;
		ui.node(ui.children(ed)[0]).scroll[1]
	}
	let line = {
		let ed = pane.el("top").expect("editor drawn");
		let ui = &pane.app.ui;
		let flow = ui.children(ui.children(ed)[0])[0];
		ui.box_size(flow).h / 20.0
	};
	let top = scroll_top(&pane, "top");
	assert!(top > 0.0, "the topline scrolls the field");
	assert!(
		(top - 8.0 * line).abs() < 2.0,
		"line 8 sits at the top: {top} vs {} (line {line})",
		8.0 * line
	);
	assert_eq!(scroll_top(&pane, "plain"), 0.0, "the caret keeps the top line in view");
	pane.frame(json!([["set", "top", {"cursor": text.len()}]]));
	pane.sync();
	assert!(
		(scroll_top(&pane, "top") - 8.0 * line).abs() < 2.0,
		"the caret does not move a program-owned scroll"
	);
	pane.frame(json!([["set", "top", {"topline": null, "followCursor": false, "cursor": 0}]]));
	pane.sync();
	assert!(
		(scroll_top(&pane, "top") - top).abs() < 0.5,
		"disabling caret following preserves the existing scroll"
	);
	pane.frame(json!([["set", "top", {"followCursor": true}]]));
	pane.sync();
	assert_eq!(scroll_top(&pane, "top"), 0.0, "restoring caret following reveals the caret");
	pane.frame(json!([["set", "top", {"topline": 9999}]]));
	pane.sync();
	let ed = pane.el("top").expect("editor drawn");
	let ui = &pane.app.ui;
	let scroll = ui.children(ed)[0];
	let max = ui.scroll_size(scroll).h - ui.client_size(scroll).h;
	assert!((scroll_top(&pane, "top") - max).abs() < 0.5, "topline clamps at the end");
}

/// The elements matching `selector`.
fn all(pane: &Pane, selector: &str) -> Vec<NodeId> {
	pane.app.ui.query_all(selector).expect("selector")
}

/// The text of the one element matching `selector`.
fn only_text(pane: &Pane, selector: &str) -> String {
	let [el] = all(pane, selector)[..] else {
		panic!("one {selector}: {:?}", all(pane, selector))
	};
	pane.app.ui.text_content(el)
}

/// The word of the one Run button, an icon named by it.
fn run_word(pane: &Pane) -> String {
	let [run] = all(pane, ".code-run")[..] else {
		panic!("one Run button: {:?}", all(pane, ".code-run"))
	};
	attr(pane, run, "aria-label").expect("a named icon button")
}

/// Presses the one Run button and returns the run it asked the host for.
fn press_run(pane: &mut Pane) -> (RunId, Shell, String) {
	let [run] = all(pane, ".code-run")[..] else {
		panic!("one Run button: {:?}", all(pane, ".code-run"))
	};
	pane.click(run);
	pane.sync();
	let outs = pane.view.take();
	let [Output::Run { id, shell, code, .. }] = &outs[..] else {
		panic!("a run asked for: {outs:?}")
	};
	(*id, *shell, code.clone())
}

/// A transcript whose `md` node `m` in `main` holds `text`.
fn markdown(pane: &mut Pane, text: &str) {
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "m", "k": "md", "p": {"text": text}},
	]}]]));
	pane.sync();
}

#[test]
fn an_assistant_reply_keeps_the_prose_between_unclosed_svg_fences_as_it_streams() {
	let first = "```svg\n<svg viewBox=\"0 0 80 40\"><circle cx=\"40\" cy=\"20\" \
	             r=\"15\"/></svg>\n\n**Between**\n\n";
	let second = "\n<svg viewBox=\"0 0 120 40\"><rect width=\"120\" height=\"40\"/></svg>";
	let mut pane = Pane::new();
	pane.unseen = true; // Draw each append in full, without typing it out.
	pane.main(&[json!({"id": "reply", "k": "col", "p": {"role": "omp.assistant"}, "c": [
		{"id": "m", "k": "md", "p": {"text": first, "stream": true}},
	]})]);
	assert_eq!(only_text(&pane, ".md p strong"), "Between");
	for part in ["`", "`", "`", "s", "v", "g", second] {
		pane.frame(json!([["text", "m", "append", part]]));
		pane.sync();
		assert_eq!(only_text(&pane, ".md p strong"), "Between", "after appending {part:?}");
	}
	pane.frame(json!([
		["text", "m", "append", "\n\nAfter\n\n```\nplain code\n```"],
		["set", "m", {"stream": null}],
	]));
	pane.sync();
	let [circle, rect] = all(&pane, ".sfig-body > svg")[..] else {
		panic!("both figures draw")
	};
	assert_eq!(pane.app.ui.box_size(circle).w, 80.0);
	assert_eq!(pane.app.ui.box_size(rect).w, 120.0);
	let [between, after] = all(&pane, ".md p")[..] else {
		panic!("both paragraphs draw")
	};
	assert_eq!(pane.app.ui.text_content(between), "Between");
	assert_eq!(pane.app.ui.text_content(after), "After");
	assert_eq!(only_text(&pane, ".md pre > code"), "plain code");
	let r = pane.app.ui.rect(between).raw();
	drag_select(&mut pane, r.origin() + 1.0, r.max() - 1.0);
	assert_eq!(stencil_ui::input::selection_source(&pane.app.ui), "**Between**");

	// Outside a reply the second opener is still part of the first fence.
	let (plain, _) = markdown_pane(&format!("{first}```svg{second}"));
	assert_eq!(all(&plain, ".sfig").len(), 1);
	assert!(all(&plain, ".md p").is_empty());
}

#[test]
fn svg_transcripts_keep_their_height_when_remounted_and_resized() {
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(1000.0, 1200.0, 1.0);
	let source = format!(
		"```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 400 900\"><rect \
		 width=\"400\" height=\"900\"/></svg>\n```\n\n{}",
		"After the figure.\n\n".repeat(100),
	);
	let tail = format!(
		"```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 400 900\">\n{}<rect \
		 width=\"400\" height=\"900\"/></svg>\n```",
		"<!-- detail -->\n".repeat(420),
	);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "reply", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "m", "k": "md", "p": {"text": source}},
		]},
		{"id": "later", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "tail", "k": "md", "p": {"text": tail}},
		]},
	]}]]));
	pane.sync();
	let [svg] = all(&pane, "[data-id='m'] .sfig-body > svg")[..] else {
		panic!("the complete transcript draws the figure");
	};
	let md = pane.el("m").expect("Markdown mounted");
	let top = pane.app.ui.offset_in(svg, md)[1] + pane.app.ui.box_size(svg).h - 80.0;
	let height = pane.view.height(&mut pane.app.ui);
	pane.hide(true);
	pane.sync();
	pane.hide(false);
	for width in [1000.0, 960.0] {
		pane.app.ui.set_viewport(width, 1200.0, 1.0);
		for _ in 0..3 {
			pane.sync_range(top, top + 40.0);
			assert_eq!(
				all(&pane, "[data-id='m'] .sfig-body > svg").len(),
				1,
				"the figure remains visible"
			);
			let now = pane.view.height(&mut pane.app.ui);
			assert!((now - height).abs() < 1.0, "transcript height changed from {height} to {now}");
		}
	}
}

#[test]
fn nested_windows_keep_their_geometry_through_remounts_and_resizes() {
	// Children far taller than their one-line estimates: what a window
	// mounted is laid out once and must stay where it was however often the
	// column is unmounted, mounted again or rewrapped.
	let mut pane = Pane::new();
	pane
		.app
		.ui
		.add_sheet("tall.css", "[data-role=tall]{height:300px;margin:0}");
	let kids: Vec<Value> = (0..120)
		.map(|i| json!({"id": format!("t{i}"), "k": "text", "p": {"text": format!("child {i}"), "role": "tall"}}))
		.collect();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "reply", "k": "col", "p": {"role": "omp.assistant"}, "c": kids},
	]}]]));
	let geometry = |pane: &mut Pane| {
		pane.app.ui.update(pane.now);
		let reply = pane.el("reply").expect("the column is mounted");
		let t60 = pane.el("t60").expect("the read child is mounted");
		(pane.app.ui.offset_in(t60, reply)[1], pane.app.ui.box_size(reply).h)
	};
	// Read down to the middle the way a host scrolls: the window mounts and
	// measures the children on the way.
	let view = 400.0;
	let mut top = 0.0;
	for _ in 0..200 {
		if pane.el("t60").is_some() {
			break;
		}
		top += view;
		pane.sync_range(top, top + view);
	}
	for _ in 0..3 {
		let at = {
			let (offset, _) = geometry(&mut pane);
			offset
		};
		pane.sync_range(at, at + view);
	}
	let (offset, height) = geometry(&mut pane);
	let same = |pane: &mut Pane, why: &str| {
		let (o, h) = geometry(pane);
		assert!(
			(o - offset).abs() < 0.5 && (h - height).abs() < 0.5,
			"{why}: t60 at {o} of {h}, was {offset} of {height}"
		);
	};
	// Hidden (the tab out of sight) and shown again at the same place.
	pane.hide(true);
	pane.sync();
	pane.hide(false);
	for _ in 0..3 {
		pane.sync_range(offset, offset + view);
	}
	same(&mut pane, "a remount moves nothing");
	// A narrower pane: the children's heights are fixed, so nothing moves.
	pane.app.ui.set_viewport(700.0, 600.0, 1.0);
	for _ in 0..3 {
		pane.sync_range(offset, offset + view);
	}
	same(&mut pane, "a reflow moves nothing");
}

#[test]
fn run_is_offered_on_settled_shell_code_in_main_while_the_host_runs_code() {
	let text = "Stop it:\n\n```sh\npkill -P 99151\n```\n\n```rust\nfn main() {}\n```\n";
	let mut off = Pane::new();
	markdown(&mut off, text);
	assert!(all(&off, ".code-run").is_empty(), "a host that runs nothing offers no Run");
	let mut pane = Pane::new();
	pane.run = true;
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "m", "k": "md", "p": {"text": "Stop it:\n\n```sh\npkill -P 99151\n```\n\n", "stream": true}},
		]}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "d", "k": "md", "p": {"text": "```bash\nls\n```\n"}},
		]}],
	]));
	pane.sync();
	assert!(all(&pane, ".code-run").is_empty(), "the tail of a stream may still change");
	// The stream moves past the fence: it is complete while the rest streams
	// (and types out).
	pane.frame(json!([["set", "m", {"text": text}]]));
	pane.sync();
	for _ in 0..30 {
		elapse(&mut pane, 1000.0 / 30.0);
		pane.sync();
	}
	let [run] = all(&pane, ".code-run")[..] else {
		panic!("Run on the sh fence alone: {:?}", all(&pane, ".code-run"))
	};
	let ui = &pane.app.ui;
	let card = ui.closest(run, ".code").expect("in its code block");
	assert!(ui.text_content(card).contains("pkill -P 99151"));
	let (_, shell, code) = press_run(&mut pane);
	assert_eq!((shell, code.as_str()), (Shell::Sh, "pkill -P 99151"));
}

#[test]
fn console_copy_follows_the_phone_layout_on_an_existing_fence() {
	let mut pane = Pane::new();
	pane.chat = Chat::Console;
	pane.main(&[json!({"id":"m","k":"md","p":{"text":"```sh\npwd\n```"}})]);
	let copy = all(&pane, ".code-copy")[0];
	let ui = &mut pane.app.ui;
	let root = ui.root();
	ui.set_style(copy, "transition:none");
	for (phone, opacity) in [(false, 0.0), (true, 1.0), (false, 0.0)] {
		ui.toggle_class(root, "tn-phone", phone);
		ui.update(pane.now);
		assert_eq!(ui.node(copy).style().computed.number(Property::Opacity), Some(opacity));
	}
}

#[test]
fn markdown_copy_sticks_until_the_next_code_block() {
	let mut pane = Pane::new();
	let text = format!("```sh\n{}```", "pwd\n".repeat(60));
	pane.main(&[json!({"id":"box","k":"col","c":[
		{"id":"first","k":"md","p":{"text":text}},
		{"id":"next","k":"md","p":{"text":text}},
	]})]);
	let scroller = pane.el("box").unwrap();
	pane
		.app
		.ui
		.set_style(scroller, "height:200px;overflow-y:auto");
	pane.sync();
	let next = pane.el("next").unwrap();
	let [first_copy, next_copy] = all(&pane, ".code-copy")[..] else {
		panic!("one Copy per code block")
	};
	let boundary = pane.app.ui.offset_in(next, scroller)[1];
	let viewport = pane.app.ui.rect(scroller).raw();
	for (y, copy) in [(boundary / 2.0, first_copy), (boundary * 1.5, next_copy)] {
		pane.app.ui.set_scroll(scroller, 0.0, y);
		pane.sync();
		pane.move_to(viewport.center());
		let ui = &mut pane.app.ui;
		let button = ui.rect(copy).raw();
		let at = button.center();
		assert!((viewport.y..viewport.y + button.h).contains(&at.y));
		let hit = ui.hit_test(at.x, at.y).expect("a hit on Copy");
		assert_eq!(ui.closest(hit, ".code-copy"), Some(copy));
	}
	assert!(pane.app.ui.rect(first_copy).raw().max().y <= viewport.y);
}

/// An `md` node's props shape its code blocks: `cwd` goes with the run it
/// asks for, `icons` makes Run and Copy icons named by their words (`false`
/// keeps the words), `head = "always"` keeps the head shown, and `run = false`
/// offers no Run.
#[test]
fn md_props_set_the_run_folder_and_shape_the_code_head() {
	let mut pane = Pane::new();
	pane.run = true;
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "m", "k": "md", "p": {
			"text": "```sh\npwd\n```\n", "cwd": "/usr", "icons": true, "head": "always",
		}},
		{"id": "n", "k": "md", "p": {"text": "```sh\nls\n```\n", "run": false, "icons": false}},
	]}]]));
	pane.sync();
	let [run] = all(&pane, ".code-run")[..] else {
		panic!("Run on the first node's block alone: {:?}", all(&pane, ".code-run"))
	};
	let [copy] = all(&pane, ".head-icons .code-copy")[..] else {
		panic!("one icon head's Copy: {:?}", all(&pane, ".head-icons .code-copy"))
	};
	let ui = &pane.app.ui;
	let name = |el| {
		ui.attr(el, "aria-label")
			.and_then(|v| v.text())
			.map(|v| v.into_owned())
	};
	assert_eq!((ui.text_content(run), name(run).as_deref()), (String::new(), Some("Run")));
	assert_eq!((ui.text_content(copy), name(copy).as_deref()), (String::new(), Some("Copy")));
	let card = ui.closest(run, ".code").expect("in its code block");
	assert!(ui.has_class(card, "head-shown"), "its head always shows");
	pane.click(run);
	pane.sync();
	let outs = pane.view.take();
	let [Output::Run { cwd, .. }] = &outs[..] else {
		panic!("a run asked for: {outs:?}")
	};
	assert_eq!(cwd.as_deref(), Some("/usr"));
}

/// Reader and Spine draw a code block's language and Copy as icons, Console
/// spells them out, and a switch redraws the blocks on screen. A language
/// without an icon keeps its word in every style.
#[test]
fn code_heads_are_icons_in_reader_and_spine_and_words_in_console() {
	let mut pane = Pane::new();
	pane.chat = Chat::Reader;
	markdown(&mut pane, "```rust\nfn f() {}\n```\n\n```zzz\n1\n```\n\n```\nplain\n```\n");
	for chat in [Chat::Reader, Chat::Console, Chat::Spine] {
		pane.chat = chat;
		pane.sync();
		let icons = chat != Chat::Console;
		let [rust, unknown, plain] = all(&pane, ".code-head > span")[..] else {
			panic!("a language per code block")
		};
		let ui = &pane.app.ui;
		let shown = [rust, unknown, plain].map(|label| ui.text_content(label));
		let words = if icons {
			["", "zzz", ""]
		} else {
			["rust", "zzz", "text"]
		};
		assert_eq!(shown, words, "{chat:?}");
		assert_eq!(attr(&pane, rust, "title").as_deref(), icons.then_some("rust"));
		assert_eq!(attr(&pane, plain, "title").as_deref(), icons.then_some("text"));
		let tinted = [rust, unknown, plain].map(|label| ui.has_class(label, "tinted"));
		assert_eq!(tinted, [icons, false, false], "only a language wears a color");
		let copies: Vec<_> = all(&pane, ".code-copy")
			.into_iter()
			.map(|copy| ui.text_content(copy))
			.collect();
		assert_eq!(copies, [if icons { "" } else { "Copy" }; 3], "{chat:?}");
	}
}

#[test]
fn a_run_streams_its_output_under_the_code_and_says_how_it_ended() {
	let mut pane = Pane::new();
	pane.run = true;
	markdown(&mut pane, "```bash\nmake test\n```\n");
	let (id, shell, _) = press_run(&mut pane);
	assert_eq!(shell, Shell::Bash);
	assert_eq!(run_word(&pane), "Stop");
	assert_eq!(only_text(&pane, ".code-out-state"), "Running");
	let lines: Vec<String> = (1..=20).map(|i| format!("line {i}")).collect();
	let (head, tail) = lines.split_at(10);
	pane
		.view
		.ran(&mut pane.app.ui, id, Ran::Output(format!("{}\n", head.join("\n")).as_bytes()));
	pane
		.view
		.ran(&mut pane.app.ui, id, Ran::Output(tail.join("\n").as_bytes()));
	pane.sync();
	assert!(
		only_text(&pane, ".code-out .sf-ansi-more").starts_with("4 earlier lines"),
		"the tail shows; the rest waits behind the note"
	);
	let more = all(&pane, ".code-out .sf-ansi-more")[0];
	let clip = all(&pane, ".code-out .sf-term-clip")[0];
	let out = pane.app.ui.parent(clip).expect("in the output");
	let kids = pane.app.ui.children(out);
	let at = |el| {
		kids
			.iter()
			.position(|&k| k == el)
			.expect("a child of the output")
	};
	assert_eq!(at(more) + 1, at(clip), "the note sits over the tail it leaves out");
	pane
		.view
		.ran(&mut pane.app.ui, id, Ran::Exited { code: Some(2), ms: 1500.0 });
	pane.sync();
	assert_eq!(only_text(&pane, ".code-out-state"), "exit 2");
	assert_eq!(only_text(&pane, ".code-out-time"), "1.5s");
	assert_eq!(run_word(&pane), "Run");
	let card = all(&pane, ".code")[0];
	assert!(pane.app.ui.has_class(card, "failed"));
	assert!(!pane.app.ui.has_class(card, "running"));
	// Late reports of an ended run change nothing.
	pane
		.view
		.ran(&mut pane.app.ui, id, Ran::Exited { code: Some(0), ms: 10.0 });
	pane.sync();
	assert_eq!(only_text(&pane, ".code-out-state"), "exit 2");
}

#[test]
fn run_status_follows_the_footer_not_the_visible_code_header() {
	let mut pane = Pane::new();
	pane.run = true;
	markdown(&mut pane, "```sh\necho ok\n```\n");
	let (id, ..) = press_run(&mut pane);
	pane.view.ran(&mut pane.app.ui, id, Ran::Output(b"ok\n"));
	pane
		.view
		.ran(&mut pane.app.ui, id, Ran::Exited { code: Some(0), ms: 10.0 });
	pane.sync();
	assert_eq!(pane.view.run_status_visible(&mut pane.app.ui, id), Some(true));
	let foot = all(&pane, ".code-out-foot")[0];
	let height = pane.app.ui.rect(foot).raw().y - pane.app.ui.rect(pane.host).raw().y;
	pane.clip(height);
	assert_eq!(pane.view.run_status_visible(&mut pane.app.ui, id), Some(false));
	pane.scroll_end();
	assert_eq!(pane.view.run_status_visible(&mut pane.app.ui, id), Some(true));
}

#[test]
fn stop_interrupts_a_run_and_clear_takes_its_output_away() {
	let mut pane = Pane::new();
	pane.run = true;
	markdown(&mut pane, "```sh\nsleep 30\n```\n");
	let (id, ..) = press_run(&mut pane);
	let stop = all(&pane, ".code-run")[0];
	pane.click(stop);
	pane.sync();
	assert_eq!(pane.view.take(), [Output::Stop(id)]);
	assert_eq!(run_word(&pane), "Stopping…");
	pane.click(stop);
	pane.sync();
	assert_eq!(pane.view.take(), [], "pressing Stop again while it stops asks nothing more");
	pane
		.view
		.ran(&mut pane.app.ui, id, Ran::Exited { code: None, ms: 300.0 });
	pane.sync();
	assert_eq!(only_text(&pane, ".code-out-state"), "Stopped");
	assert!(!pane.app.ui.has_class(all(&pane, ".code")[0], "failed"), "a stop is no failure");
	let clear = all(&pane, ".code-out-clear")[0];
	pane.click(clear);
	pane.sync();
	assert!(all(&pane, ".code-out").is_empty(), "Clear takes the output away");
	assert_eq!(pane.view.run_status_visible(&mut pane.app.ui, id), None);
	assert_eq!(run_word(&pane), "Run");
	pane.view.ran(&mut pane.app.ui, id, Ran::Output(b"late"));
	pane.sync();
	assert!(all(&pane, ".code-out").is_empty(), "a cleared run takes no more output");
}

#[test]
fn a_run_follows_its_code_block_and_ends_when_the_code_does() {
	let mut pane = Pane::new();
	pane.run = true;
	markdown(&mut pane, "Stop it:\n\n```sh\npkill -P 99151\n```\n");
	let (id, ..) = press_run(&mut pane);
	pane
		.view
		.ran(&mut pane.app.ui, id, Ran::Output(b"no process found"));
	pane.sync();
	// Text before the block grows: the block's chunk moves, its run with it.
	pane.frame(
		json!([["set", "m", {"text": "Stop the old server first:\n\n```sh\npkill -P 99151\n```\n"}]]),
	);
	pane.sync();
	assert_eq!(only_text(&pane, ".code-out-state"), "Running");
	// The block is drawn anew at another width: the output shows again.
	pane.app.ui.set_viewport(500.0, 600.0, 1.0);
	pane.sync();
	assert_eq!(run_word(&pane), "Stop");
	assert_eq!(all(&pane, ".code-out").len(), 1);
	assert_eq!(pane.view.take(), []);
	// Other code in the block: the run that ran the old code ends.
	pane.frame(
		json!([["set", "m", {"text": "Stop the old server first:\n\n```sh\npkill -9 -P 99151\n```\n"}]]),
	);
	pane.sync();
	assert_eq!(pane.view.take(), [Output::Forget(id)]);
	assert!(all(&pane, ".code-out").is_empty());
	assert_eq!(run_word(&pane), "Run");
	// A block whose node leaves the document ends its run too.
	let (id, ..) = press_run(&mut pane);
	pane.frame(json!([["del", "m"]]));
	pane.sync();
	assert_eq!(pane.view.take(), [Output::Forget(id)]);
}

#[test]
fn a_fitter_observes_descendant_layout_becoming_available_while_offscreen() {
	// The status fitter reads its row and segment widths. Neither its own
	// box nor its exact visible interval changes when skipped contents gain
	// layout, and its only explicit FitWhen trigger is region width.
	let mut pane = Pane::new();
	pane.app.ui.set_lazy(true);
	pane.app.ui.add_sheet(
		"layout-observer.css",
		"[data-id=probe]{position:absolute;top:2000px;left:0;width:120px;height:40px;\
		 content-visibility:auto}[data-id=probe].prepared{content-visibility:\
		 visible}[data-id=probe] .sf-st-row{width:120px}[data-id=probe] \
		 .sf-seg{width:100px;flex:none}",
	);
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "probe", "k": "status", "c": [
				{"id": "first", "k": "seg", "p": {"text": "First", "priority": 2}},
				{"id": "second", "k": "seg", "p": {"text": "Second", "priority": 1}},
			]},
		]}],
	]));
	pane.sync();
	let probe = pane.el("probe").expect("status mounted");
	let row = pane.child(probe, "sf-st-row");
	let second = pane.el("second").expect("segment mounted");
	let size = pane.app.ui.box_size(probe);
	let sight = pane.app.ui.visible_part(probe);
	let revision = pane.app.ui.layout_revision(probe);
	assert!(!pane.app.ui.node(row).layout().has_box, "offscreen contents start skipped");
	assert!(!pane.app.ui.has_class(second, "sf-drop"), "zero-width segments initially fit");

	// Preparation can make offscreen content available before presentation.
	pane.app.ui.add_class(probe, "prepared");
	pane.app.ui.update(pane.now);
	assert!(pane.app.ui.node(row).layout().has_box);
	assert!(pane.app.ui.layout_revision(probe) > revision);
	assert_eq!(pane.app.ui.box_size(probe), size);
	assert_eq!(pane.app.ui.visible_part(probe), sight);
	pane.sync();
	assert!(pane.app.ui.has_class(second, "sf-drop"), "the fitter consumed real descendant widths");
	assert_eq!(pane.app.ui.visible_part(probe), sight, "no painting or visibility transition");
	let generation = pane.app.ui.generation();
	pane.sync();
	assert_eq!(pane.app.ui.generation(), generation, "stable fitter writes do not loop");
}

#[test]
fn fitting_a_new_revision_switches_region_classes_on_all_three_hosts() {
	let mut pane = Pane::new();
	pane.chat = Chat::Reader;
	pane.main(&[json!({"id": "t", "k": "text", "p": {"text": "first"}})]);
	pane.sync();
	for (chat, focused, text) in [(Chat::Console, false, "second"), (Chat::Reader, true, "third")] {
		pane.chat = chat;
		pane.focused = focused;
		pane.frame(json!([["set", "t", {"text": text}]]));
		pane.fit();
		for selector in [".sf-main", ".sf-dock", ".sf-layer"] {
			let region = all(&pane, selector)[0];
			assert_eq!(pane.app.ui.has_class(region, "sf-unfocused"), !focused);
			assert_eq!(pane.app.ui.has_class(region, "sf-chat-console"), chat == Chat::Console);
			assert_eq!(pane.app.ui.has_class(region, "sf-chat-reader"), chat == Chat::Reader);
		}
	}
}

#[test]
fn a_fit_with_nothing_changed_does_no_work() {
	// Fits of every trigger: a clamped code block (its box, width and rows
	// window), an output preview (its visible part) and the composer's bar.
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "c", "k": "code", "p": {"text": rust_lines(20), "preview": {"lines": 6}}},
			{"id": "out", "k": "ansi", "p": {"text": "one\ntwo\nthree\nfour", "preview": {"lines": 2}}},
		]}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
					{"id": "model", "k": "text", "p": {"text": "Opus"}},
				]},
			]},
		]}],
	]));
	for _ in 0..4 {
		pane.sync();
	}
	let generation = pane.app.ui.generation();
	let _ = pane.app.ui.take_flush_times();
	assert!(!pane.sync(), "nothing changed");
	let t = pane.app.ui.take_flush_times();
	assert_eq!((t.restyled, t.laid_out), (0, 0), "an idle fit restyles and lays out nothing");
	assert_eq!(pane.app.ui.generation(), generation, "an idle fit writes nothing");
	// A change fits again: the preview's note follows the longer output.
	pane.frame(json!([["set", "out", {"text": "one\ntwo\nthree\nfour\nfive"}]]));
	pane.sync();
	assert_eq!(pane.ansi_more("out").as_deref(), Some("3 more lines"));
}

#[test]
fn a_clamped_tool_lays_out_only_the_stacked_children_near_its_preview() {
	// omp's tool output: a collapsed tool's body holds a section of many
	// small blocks, and the clamp (the body's clip) shows the first lines.
	let chunk = |i: usize| {
		(0..10)
			.map(|l| format!("chunk{i}line{l}"))
			.collect::<Vec<_>>()
			.join("\n")
	};
	let codes: Vec<Value> = (0..30)
		.map(|i| json!({"id": format!("c{i}"), "k": "code", "p": {"text": chunk(i)}}))
		.collect();
	let mut pane = Pane::new();
	pane.clip(600.0);
	pane.main(&[json!({"id": "t", "k": "tool", "p": {"name": "edit", "title": "Edit",
		"status": "done", "collapsible": true, "collapsed": true, "preview": {"lines": 5}}, "c": [
		{"id": "s", "k": "section", "c": codes},
	]})]);
	pane.sync();
	pane.sync();
	let tool = pane.el("t").expect("tool drawn");
	assert!(pane.app.ui.has_class(tool, "clamped"), "the preview clamps the body");
	let skipped = |pane: &Pane, id: &str| {
		let el = pane.el(id).expect("child drawn");
		pane.app.ui.skips_contents(el)
	};
	assert!(!skipped(&pane, "c0") && laid_out(&pane, "chunk0line0"), "the first child shows");
	assert!(skipped(&pane, "c29"), "a child far below the clamp skips its contents");
	assert!(!laid_out(&pane, "chunk29line0"), "its lines have no layout");

	// Open, the body lays out the children its pane scrolls near.
	let head = pane.child(tool, "sf-tool-head");
	pane.click(head);
	pane.sync();
	assert!(!pane.app.ui.has_class(tool, "clamped"), "open, the body is whole");
	let height = pane.view.height(&mut pane.app.ui);
	pane.sync_range(height - 600.0, height);
	pane.sync_range(height - 600.0, height);
	assert!(
		!skipped(&pane, "c29") && laid_out(&pane, "chunk29line0"),
		"scrolled near, the last child shows"
	);
}

#[test]
fn a_wrapped_code_block_mounted_again_keeps_its_height() {
	let mut pane = Pane::new();
	// Wide characters wrap at twice the rows their count estimates.
	let text = (0..40).fold(String::new(), |mut text, i| {
		writeln!(text, "let line_{i} = \"{}\";", "漢字".repeat(30 * (i % 3 + 1))).expect("source");
		text
	});
	let mut blocks: Vec<Value> = (0..40)
		.map(|i| json!({"id": format!("f{i}"), "k": "text", "p": {"text": format!("filler {i}")}}))
		.collect();
	blocks.insert(
		20,
		json!({"id": "code", "k": "code", "p": {"text": text, "wrap": true, "lang": "rust"}}),
	);
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": blocks}]]));
	pane.sync();
	pane.sync_range(0.0, 300.0);
	let main = pane.region();
	let extent = |pane: &Pane| pane.app.ui.item_extent(main, 20).px;
	// Down through the block, every line laid out and highlighted on the
	// way (highlights landing repaint lines, not their height).
	let mut y = 0.0;
	loop {
		if y >= pane.app.ui.items_total(main) {
			break;
		}
		pane.scroll_to(y);
		pane.sync();
		stencil_highlight::settle();
		pane.app.ui.update(pane.now);
		pane.app.ui.run_callbacks();
		pane.sync();
		y += 100.0;
	}
	let laid_out = extent(&pane);
	// Away, then back onto its last lines: its first ones far from view.
	pane.scroll_to(0.0);
	pane.sync();
	assert!(pane.el("code").is_none(), "unmounted far from view");
	let top = pane.app.ui.item_top(main, 20);
	pane.scroll_to(top + laid_out - 150.0);
	pane.sync();
	pane.sync();
	assert!(pane.el("code").is_some());
	assert_eq!(extent(&pane), laid_out);
}

/// Custom property `name` of `el` as computed, as a number.
fn var_num(pane: &Pane, el: NodeId, name: &str) -> f64 {
	let text = pane
		.app
		.ui
		.node(el)
		.style()
		.computed
		.var(name)
		.expect("set");
	text.trim().parse().expect("a number")
}

/// The text of attribute `name` of `el`.
fn attr(pane: &Pane, el: NodeId, name: &str) -> Option<String> {
	pane
		.app
		.ui
		.attr(el, name)
		.and_then(|v| v.text())
		.map(|t| t.to_string())
}

#[test]
fn chart_marks_draw_across_the_bars_in_one_domain_with_their_tone_and_tooltip() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "ch", "k": "chart", "p": {"kind": "bars", "series": [
			{"value": 2, "title": "run 1"},
			{"value": 4, "tone": "error"},
			{"value": 9, "tone": "bogus"},
		], "marks": [
			{"value": 8, "tone": "success", "title": "target 8 req/s"},
			{"value": 20},
		]}},
		{"id": "fixed", "k": "chart", "p": {"kind": "spark", "min": 40, "max": 50,
			"series": [{"value": 38}, {"value": 45}, {"value": 52}],
			"marks": [{"value": 47.5}]}},
	]}]]));
	pane.sync();
	let ui = &pane.app.ui;
	let bars = pane.child(pane.el("ch").expect("chart drawn"), "bars");
	let of = |class: &str| -> Vec<NodeId> {
		ui.children(bars)
			.iter()
			.copied()
			.filter(|&c| ui.has_class(c, class))
			.collect()
	};
	let (b, mk) = (of("b"), of("mk"));
	// The domain reaches the highest mark: 0 to 20.
	let v = |els: &[NodeId]| -> Vec<f64> { els.iter().map(|&e| var_num(&pane, e, "--v")).collect() };
	assert_eq!(v(&b), [0.1, 0.2, 0.45]);
	assert_eq!(v(&mk), [0.4, 1.0]);
	let tones = |els: &[NodeId]| -> Vec<Option<String>> {
		els.iter().map(|&e| attr(&pane, e, "data-tone")).collect()
	};
	assert_eq!(tones(&b), [None, Some("error".to_owned()), None], "unknown tones are dropped");
	assert_eq!(tones(&mk), [Some("success".to_owned()), None]);
	assert_eq!(attr(&pane, b[0], "title").as_deref(), Some("run 1"));
	assert_eq!(attr(&pane, mk[0], "title").as_deref(), Some("target 8 req/s"));
	// The line sits at its value: 40% up the bars' box.
	let (area, line) = (ui.rect_now(bars).raw(), ui.rect_now(mk[0]).raw());
	let center = line.center().y;
	assert!((area.y + area.h * 0.6 - center).abs() < 2.0, "{center} in {area:?}");
	// `min` and `max` fix the domain; values outside clamp to its edges.
	let fixed = pane.child(pane.el("fixed").expect("spark drawn"), "bars");
	assert_eq!(v(ui.children(fixed)), [0.0, 0.5, 1.0, 0.75]);
}

/// A live series (a job's req/s every second) updates its bars in place:
/// rebuilding them replayed every bar's staggered entrance on each update,
/// so the newest bars never finished growing.
#[test]
fn a_chart_update_keeps_its_bars_and_lets_only_new_ones_enter() {
	let mut pane = Pane::new();
	let chart =
		|series: Value| json!({"id": "ch", "k": "chart", "p": {"kind": "bars", "series": series}});
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		chart(json!([{"value": 2, "tone": "error", "title": "t1"}, {"value": 4}])),
	]}]]));
	pane.sync();
	let bars = |pane: &Pane| -> Vec<NodeId> {
		let ui = &pane.app.ui;
		let box_ = pane.child(pane.el("ch").expect("chart drawn"), "bars");
		ui.children(box_)
			.iter()
			.copied()
			.filter(|&c| ui.has_class(c, "b"))
			.collect()
	};
	let before = bars(&pane);
	assert_eq!(
		before
			.iter()
			.map(|&b| var_num(&pane, b, "--x"))
			.collect::<Vec<_>>(),
		[0.0, 1.0]
	);

	pane.frame(json!([["set", "ch", {"series": [{"value": 4}, {"value": 8}, {"value": 6}]}]]));
	pane.sync();
	let after = bars(&pane);
	assert_eq!(after[..2], before[..], "the drawn bars are kept");
	assert_eq!(
		after
			.iter()
			.map(|&b| var_num(&pane, b, "--v"))
			.collect::<Vec<_>>(),
		[0.5, 1.0, 0.75]
	);
	// The added bar enters at once rather than after its index's stagger.
	assert_eq!(var_num(&pane, after[2], "--x"), 0.0);
	// A kept bar loses the tone and tooltip its old point had.
	assert_eq!(attr(&pane, after[0], "data-tone"), None);
	assert_eq!(attr(&pane, after[0], "title"), None);

	pane.frame(json!([["set", "ch", {"series": [{"value": 1}]}]]));
	pane.sync();
	assert_eq!(bars(&pane), after[..1], "bars past the series are dropped");
}

/// A dock pill with a hover card and a line of text over it in `main`.
fn hovercard_pane(card: Value) -> Pane {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "far", "k": "text", "p": {"text": "elsewhere"}},
		]}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "pill", "k": "text",
				"p": {"text": "2 jobs", "title": "2 jobs running", "hovercard": card}},
		]}],
	]));
	pane.sync();
	pane
}

/// A job card: its name and a spark of `n`.
fn job_card(name: &str, n: u32) -> Value {
	json!({"k": "col", "p": {"role": "omp.jobs.hovercard"}, "c": [
		{"k": "text", "p": {"text": name}},
		{"k": "chart", "p": {"kind": "spark", "series": [{"value": 1}, {"value": n}],
			"marks": [{"value": 4, "title": "target"}]}},
	]})
}

/// Points at the middle of node `id`, and the frame after the move ticks.
fn point_at(pane: &mut Pane, id: &str) {
	let el = pane.el(id).expect("drawn");
	point_at_el(pane, el);
}

/// Points at the middle of element `el`, and the frame after the move ticks.
fn point_at_el(pane: &mut Pane, el: NodeId) {
	let r = pane.app.ui.rect_now(el).raw();
	pane.move_to(r.center());
	wait(pane, 0.0);
}

/// Lets `ms` pass and draws what the view decided.
fn wait(pane: &mut Pane, ms: f64) {
	elapse(pane, ms);
	pane.sync();
}

#[test]
fn a_hovercard_opens_once_the_pointer_rests_on_its_node_and_closes_after_it_leaves() {
	let mut pane = hovercard_pane(job_card("bench", 3));
	let pill = pane.el("pill").expect("pill drawn");
	point_at(&mut pane, "pill");
	wait(&mut pane, 100.0);
	wait(&mut pane, 200.0);
	assert!(with_class(&pane, "sf-hovercard").is_empty(), "not before the pointer rests");
	wait(&mut pane, 100.0);
	let card = with_class(&pane, "sf-hovercard");
	assert_eq!(card.len(), 1, "open after resting");
	let card = card[0];
	let ui = &pane.app.ui;
	assert!(ui.text_content(card).contains("bench"));
	assert_eq!(attr(&pane, card, "role").as_deref(), Some("tooltip"));
	assert!(!ui.has_class(card, "unplaced"), "placed");
	// Its title gives way to the card, so no tooltip shows over it.
	assert!(ui.has_class(pill, "sf-hc-open"));
	assert_eq!(attr(&pane, pill, "title").as_deref(), Some(""));
	wait(&mut pane, 300.0);
	assert!(pane.app.ui.input().tooltip().is_none(), "no tooltip over the card");
	// Beside the pill, clear of it.
	let (p, c) = (pane.app.ui.rect_now(pill).raw(), pane.app.ui.rect_now(card).raw());
	assert!(c.y + c.h <= p.y + 0.5 || c.y >= p.y + p.h - 0.5, "{c:?} clear of {p:?}");
	assert!(c.w > 0.0 && c.h > 0.0);

	// A new tree redraws only what changed: the root keeps its element.
	let root = pane.el("pill::hovercard").expect("card root drawn");
	pane.frame(json!([["set", "pill", {"hovercard": job_card("bench · 2 models", 5)}]]));
	pane.sync();
	assert_eq!(pane.el("pill::hovercard"), Some(root));
	assert!(pane.app.ui.text_content(card).contains("bench · 2 models"));

	// Onto the card: still open. Away from both: open through the grace,
	// then closed, the title back.
	point_at(&mut pane, "pill::hovercard");
	wait(&mut pane, 400.0);
	assert_eq!(with_class(&pane, "sf-hovercard").len(), 1, "kept open over the card");
	point_at(&mut pane, "far");
	wait(&mut pane, 100.0);
	assert_eq!(with_class(&pane, "sf-hovercard").len(), 1, "open through the grace");
	wait(&mut pane, 100.0);
	assert!(with_class(&pane, "sf-hovercard").is_empty(), "closed after it");
	assert!(pane.el("pill::hovercard").is_none(), "its nodes go with it");
	assert!(!pane.app.ui.has_class(pill, "sf-hc-open"));
	assert_eq!(attr(&pane, pill, "title").as_deref(), Some("2 jobs running"));
}

/// The attached `a` linking to `href`.
fn link_to(pane: &Pane, href: &str) -> NodeId {
	let ui = &pane.app.ui;
	ui.nodes
		.iter()
		.find_map(|(id, node)| {
			(ui.is_attached(id)
				&& node.tag() == Some(Tag::A)
				&& node
					.attr("href".into())
					.and_then(|v| v.text())
					.is_some_and(|v| v == href))
			.then_some(id)
		})
		.expect("link drawn")
}

#[test]
fn a_link_to_a_picture_shows_the_picture_in_place_of_its_address() {
	let mut pane = Pane::new();
	// The host knows the picture's size once it read its header.
	let header = Rc::new(Cell::new(false));
	let asked = Rc::new(RefCell::new(Vec::<String>::new()));
	let images: OnImage = Rc::new({
		let (header, asked) = (Rc::clone(&header), Rc::clone(&asked));
		move |_: &mut Document, src: &str| -> Answer {
			asked.borrow_mut().push(src.to_owned());
			Picture::Loading { size: header.get().then(|| gfx::Size::new(320.0, 200.0)) }.into()
		}
	});
	pane.images = Some(images);
	let chart = "file:///tmp/out/chart.png";
	let guide = "https://x.dev/guide";
	pane.main(&[
		json!({"id": "far", "k": "text", "p": {"text": "elsewhere"}}),
		json!({"id": "a", "k": "md", "p": {"text": format!("See [chart.png]({chart}) and [the guide]({guide}).")}}),
	]);
	let link = link_to(&pane, chart);
	point_at_el(&mut pane, link);
	wait(&mut pane, 400.0);
	let cards = with_class(&pane, "sf-hovercard");
	assert_eq!(cards.len(), 1, "open after resting");
	let card = cards[0];
	assert!(pane.app.ui.has_class(card, "sf-picture"));
	assert_eq!(*asked.borrow(), [chart], "the host resolves the link's target");
	assert_eq!(attr(&pane, link, "title").as_deref(), Some(""), "no tooltip naming the file");
	assert_eq!(pane.app.ui.text_content(card), "chart.png", "named by the link while it loads");

	// The header read: the picture takes its size in place.
	header.set(true);
	pane.images_version += 1;
	pane.sync();
	let frames = with_class(&pane, "md-img-frame");
	assert_eq!(frames.len(), 1);
	assert_eq!(
		pane
			.app
			.ui
			.parent(pane.app.ui.parent(frames[0]).expect("slot")),
		Some(pane.app.ui.children(card)[0])
	);
	assert_eq!(pane.app.ui.box_size(frames[0]), gfx::Size::new(320.0, 200.0));

	// A link to a page has no picture: its address shows as its tooltip.
	let page = link_to(&pane, guide);
	point_at_el(&mut pane, page);
	wait(&mut pane, 400.0);
	assert!(with_class(&pane, "sf-hovercard").is_empty(), "no card for a page");
	assert_eq!(attr(&pane, link, "title").as_deref(), Some(chart), "the picture link's title back");
	wait(&mut pane, 200.0);
	assert_eq!(pane.app.ui.input().tooltip().map(|t| t.text.as_str()), Some(guide));
}

/// The stats the view asked of the host since the last take: id and path.
fn stats(pane: &mut Pane) -> Vec<(tern_surface::ReadId, String)> {
	pane
		.view
		.take()
		.into_iter()
		.filter_map(|out| match out {
			Output::StatFile { id, path } => Some((id, path)),
			_ => None,
		})
		.collect()
}

/// The link elements (`a`, `.sf-link`) whose text is `text`.
fn link_text(pane: &Pane, text: &str) -> NodeId {
	let ui = &pane.app.ui;
	ui.nodes
		.iter()
		.find_map(|(id, node)| {
			(ui.is_attached(id)
				&& (node.tag() == Some(Tag::A) || ui.has_class(id, "sf-link"))
				&& ui.text_content(id) == text)
				.then_some(id)
		})
		.expect("link drawn")
}

/// The class of link `el`'s icon's holder when it wears one.
fn icon_of(pane: &Pane, el: NodeId) -> Option<&'static str> {
	let ui = &pane.app.ui;
	let first = *ui.children(el).first()?;
	if !ui.has_class(first, "sf-file-ic") {
		return None;
	}
	Some(if ui.has_class(el, "sf-dir") {
		"dir"
	} else {
		"file"
	})
}

#[test]
fn windows_angle_paths_get_file_icons() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "a", "k": "md", "p": {"text": "see </C:/work/a.rs#L3>"}})]);
	let [(id, path)]: [_; 1] = stats(&mut pane).try_into().expect("one path");
	assert_eq!(path, "/C:/work/a.rs");
	pane.view.file_stat(id, tern_surface::FileKind::File);
	pane.sync();
	assert_eq!(icon_of(&pane, link_text(&pane, "/C:/work/a.rs#L3")), Some("file"));
}

#[test]
fn links_to_files_and_folders_the_host_finds_wear_their_icon() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "a", "k": "md", "p": {"text":
		"[lib](src/lib.rs#L3), `src/gone.rs`, [the docs](docs/), [site](https://x.dev/a.rs) and [chart](file:///tmp/a%20b.png)"}})]);
	let mut asked = stats(&mut pane);
	asked.sort_by(|a, b| a.1.cmp(&b.1));
	let paths: Vec<&str> = asked.iter().map(|(_, p)| p.as_str()).collect();
	assert_eq!(
		paths,
		["docs/", "file:///tmp/a%20b.png", "src/gone.rs", "src/lib.rs"],
		"a path each, its position aside; no address"
	);
	for (id, path) in &asked {
		let kind = match path.as_str() {
			"docs/" => tern_surface::FileKind::Dir,
			"src/gone.rs" => tern_surface::FileKind::Missing,
			_ => tern_surface::FileKind::File,
		};
		pane.view.file_stat(*id, kind);
	}
	pane.sync();
	assert_eq!(icon_of(&pane, link_text(&pane, "lib")), Some("file"));
	assert_eq!(icon_of(&pane, link_text(&pane, "chart")), Some("file"));
	assert_eq!(icon_of(&pane, link_text(&pane, "the docs")), Some("dir"));
	assert_eq!(icon_of(&pane, link_text(&pane, "src/gone.rs")), None, "nothing there");
	assert_eq!(icon_of(&pane, link_text(&pane, "site")), None, "an address");

	// Drawn again, a link takes its icon at once: each path is asked once.
	pane.frame(json!([["set", "a", {"text": "[lib](src/lib.rs) again, and [main](src/main.rs)"}]]));
	pane.sync();
	let asked = stats(&mut pane);
	assert_eq!(asked.iter().map(|(_, p)| p.as_str()).collect::<Vec<_>>(), ["src/main.rs"]);
	assert_eq!(icon_of(&pane, link_text(&pane, "lib")), Some("file"));
	assert_eq!(icon_of(&pane, link_text(&pane, "main")), None, "until the host answers");
}

#[test]
fn a_tool_file_row_links_the_whole_path_with_one_leading_icon() {
	let path = "crates/acp/src/launch.rs";
	let href = "file:///work/tern/crates/acp/src/launch.rs#L1";
	let mut pane = Pane::new();
	pane.main(&[json!({"id":"row","k":"row","p":{"role":"omp.tool.file"},"c":[
		{"id":"icon","k":"icon","p":{"name":"file"}},
		{"id":"label","k":"text","p":{"truncate":"middle","spans":[
			{"t":"crates/acp/src/","s":"dim"},{"t":"launch.rs","s":"strong","href":href},
			{"t":":1-200","s":"muted"}
		]}}
	]})]);
	let fallback = pane.el("icon").unwrap();
	let hidden = |pane: &Pane| {
		pane
			.app
			.ui
			.node(fallback)
			.style()
			.computed
			.is(Property::Display, Keyword::None)
	};
	let link = link_text(&pane, path);
	assert_eq!(attr(&pane, link, "data-href").as_deref(), Some(href));
	assert!(!hidden(&pane));
	for (id, _) in stats(&mut pane) {
		pane.view.file_stat(id, tern_surface::FileKind::File);
	}
	pane.sync();
	assert_eq!(icon_of(&pane, link_text(&pane, path)), Some("file"));
	assert!(hidden(&pane), "the file-type icon replaces the generic one");
	pane.frame(json!([["set", "icon", {"name":"x-circle"}]]));
	pane.sync();
	assert!(!hidden(&pane), "a status icon is not a file-type fallback");
}

#[test]
fn icon_bearing_chip_links_do_not_get_duplicate_file_icons() {
	let href = "file:///tmp/pasted-image.png";
	let audio_href = "file:///tmp/clip.mp3";
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "doc", "s1", null, {"id": "doc", "k": "col", "c": [
			// Unsplit Nerd-icon mark (as UserMessage's <md marks> sends it).
			{"id": "msg", "k": "md", "p": {
				"text": "\u{f03e} #1 and 📷 #2 and 🎵 #3",
				"marks": [
					{"t": "\u{f03e} #1", "from": 0, "to": 4, "s": "accent strong", "href": href},
					{"t": "📷 #2", "from": 9, "to": 14, "s": "accent strong", "href": href},
					{"t": "🎵 #3", "from": 19, "to": 24, "s": "accent strong", "href": audio_href},
				]
			}},
			// Pre-split Nerd-icon spans (as omp's normalizeIconSpans sends a chip head).
			{"id": "head", "k": "text", "p": {"spans": [
				{"t": "\u{f03e}", "s": "strong icon", "href": href},
				{"t": "#1", "s": "strong", "href": href},
			]}},
		]}],
	]));
	pane.sync();
	for (id, _) in stats(&mut pane) {
		pane.view.file_stat(id, tern_surface::FileKind::File);
	}
	pane.sync();
	let file_icons = pane
		.app
		.ui
		.query_all(".sf-file-ic")
		.expect("selector")
		.len();
	assert_eq!(file_icons, 0, "attachment chip links already carry their own icon");
}

#[test]
fn generic_icons_of_list_tree_and_table_rows_give_way_to_found_file_icons() {
	let link =
		|name: &str| json!([{"t": name, "s": "path", "href": format!("file:///work/x/{name}")}]);
	let mut pane = Pane::new();
	pane.main(&[
		json!({"id": "l", "k": "list", "c": [
			{"id": "file", "k": "item", "p": {"icon": "file", "label": link("a.rs")}},
			{"id": "status", "k": "item", "p": {"icon": "x-circle", "label": link("b.rs")}},
		]}),
		json!({"id": "tree", "k": "tree", "p": {"nodes": [
			{"id": "n", "icon": "folder", "label": link("src")},
		]}}),
		json!({"id": "t", "k": "table", "p": {
			"cols": [{"id": "name", "head": "Name", "grow": 1}],
			"rows": [{"id": "r", "cells": {"name": {"text": link("c.md"), "icon": "file"}}}],
		}}),
	]);
	let shown = |pane: &Pane, selector: &str| {
		all(pane, selector)
			.into_iter()
			.filter(|&el| {
				!pane
					.app
					.ui
					.node(el)
					.style()
					.computed
					.is(Property::Display, Keyword::None)
			})
			.count()
	};
	assert_eq!(shown(&pane, ".sf-entry-icon"), 3, "until the host answers");
	for (id, path) in stats(&mut pane) {
		let kind = if path.ends_with("/src") {
			tern_surface::FileKind::Dir
		} else {
			tern_surface::FileKind::File
		};
		pane.view.file_stat(id, kind);
	}
	pane.sync();
	assert_eq!(icon_of(&pane, link_text(&pane, "src")), Some("dir"));
	assert_eq!(shown(&pane, ".sf-entry-icon"), 0, "each link's file icon replaces the generic one");
	assert_eq!(shown(&pane, ".sf-item-ic"), 1, "a status icon stays");
}

#[test]
fn a_partial_path_leads_to_the_file_the_history_names() {
	let full = "file:///work/x/crates/x/src/view/peek.rs";
	let mut pane = Pane::new();
	pane.main(&[
		json!({"id": "t", "k": "text", "p": {"spans": [
			{"t": "Read "},
			{"t": "crates/x/src/view/peek.rs", "s": "path", "href": full},
		]}}),
		json!({"id": "a", "k": "md", "p": {"text": "It is drawn in `view/peek.rs:5`."}}),
	]);
	for (id, path) in stats(&mut pane) {
		let kind = if path == full {
			tern_surface::FileKind::File
		} else {
			assert_eq!(path, "view/peek.rs");
			tern_surface::FileKind::Missing
		};
		pane.view.file_stat(id, kind);
	}
	pane.sync();
	let short = link_text(&pane, "view/peek.rs:5");
	assert_eq!(icon_of(&pane, short), Some("file"), "the icon of the file it ends");
	assert_eq!(
		attr(&pane, short, "data-href").as_deref(),
		Some(format!("{full}#L5").as_str()),
		"it leads there, at its line"
	);
	assert!(stats(&mut pane).is_empty(), "the path found was known");
}

#[test]
fn a_partial_path_leads_to_the_file_an_edited_node_names() {
	let old = "file:///work/a/src/view/peek.rs";
	let new = "file:///work/b/src/view/peek.rs";
	let read = |href: &str| json!([{"t": "Read "}, {"t": "peek", "s": "path", "href": href}]);
	let mut pane = Pane::new();
	pane.main(&[
		json!({"id": "t", "k": "text", "p": {"spans": read(old)}}),
		json!({"id": "a", "k": "md", "p": {"text": "In `view/peek.rs`."}}),
	]);
	let answer = |pane: &mut Pane| {
		for (id, path) in stats(pane) {
			let kind = if path.starts_with("file:") {
				tern_surface::FileKind::File
			} else {
				tern_surface::FileKind::Missing
			};
			pane.view.file_stat(id, kind);
		}
		pane.sync();
	};
	answer(&mut pane);
	assert_eq!(attr(&pane, link_text(&pane, "view/peek.rs"), "data-href").as_deref(), Some(old));
	// The same nodes, one naming another file.
	pane.frame(json!([
		["set", "t", {"spans": read(new)}],
		["set", "a", {"text": "Now in `src/view/peek.rs`."}],
	]));
	pane.sync();
	answer(&mut pane);
	assert_eq!(attr(&pane, link_text(&pane, "src/view/peek.rs"), "data-href").as_deref(), Some(new));
}

#[test]
fn a_partial_path_in_a_paragraph_already_written_follows_the_history() {
	let old = "file:///work/a/src/view/peek.rs";
	let new = "file:///work/b/src/view/peek.rs";
	let read = |href: &str| json!([{"t": "Read "}, {"t": "peek", "s": "path", "href": href}]);
	let mut pane = Pane::new();
	pane.main(&[
		json!({"id": "t", "k": "text", "p": {"spans": read(old)}}),
		json!({"id": "a", "k": "md", "p": {"text": "In `view/peek.rs:5`.\n\nNext"}}),
	]);
	let answer = |pane: &mut Pane| {
		for (id, path) in stats(pane) {
			let kind = if path.starts_with("file:") {
				tern_surface::FileKind::File
			} else {
				tern_surface::FileKind::Missing
			};
			pane.view.file_stat(id, kind);
		}
		pane.sync();
	};
	answer(&mut pane);
	let link = link_text(&pane, "view/peek.rs:5");
	assert_eq!(attr(&pane, link, "data-href"), Some(format!("{old}#L5")));
	pane.frame(json!([
		["set", "t", {"spans": read(new)}],
		["set", "a", {"text": "In `view/peek.rs:5`.\n\nNext word"}],
	]));
	pane.sync();
	answer(&mut pane);
	let link = link_text(&pane, "view/peek.rs:5");
	assert_eq!(attr(&pane, link, "data-href"), Some(format!("{new}#L5")));
}

#[test]
fn a_link_to_a_file_previews_its_lines_around_the_linked_one() {
	let mut pane = Pane::new();
	pane.main(&[
		json!({"id": "far", "k": "text", "p": {"text": "elsewhere"}}),
		json!({"id": "a", "k": "md", "p": {
			"text": "See [the parser](src/parse.rs#L20) and [its tests](src/parse.rs#L30-L32).",
		}}),
	]);
	for (id, _) in stats(&mut pane) {
		pane.view.file_stat(id, tern_surface::FileKind::File);
	}
	pane.sync();
	let link = link_text(&pane, "the parser");
	point_at_el(&mut pane, link);
	wait(&mut pane, 400.0);
	let cards = with_class(&pane, "sf-hovercard");
	assert_eq!(cards.len(), 1, "open after resting");
	assert!(pane.app.ui.has_class(cards[0], "sf-peek"));
	assert_eq!(attr(&pane, link, "title").as_deref(), Some(""), "no tooltip under it");
	let reads: Vec<(tern_surface::ReadId, String, Option<u64>)> = pane
		.view
		.take()
		.into_iter()
		.filter_map(|out| match out {
			Output::ReadFile { id, path, limit } => Some((id, path, limit)),
			_ => None,
		})
		.collect();
	assert_eq!(reads.len(), 1);
	assert_eq!(reads[0].1, "src/parse.rs");
	assert_eq!(reads[0].2, Some(tern_surface::files::HEAD_BYTES), "its head alone");
	assert!(with_class(&pane, "sf-peek-ln").is_empty(), "the head alone while it reads");

	let text = (1..=40).fold(String::new(), |mut text, n| {
		let _ = writeln!(text, "fn f{n}() {{}}");
		text
	});
	pane.view.file_read(reads[0].0, Ok(text));
	pane.sync();
	let ui = &pane.app.ui;
	let lines = with_class(&pane, "sf-peek-ln");
	assert_eq!(lines.len(), tern_surface::files::LINES);
	let numbers: Vec<String> = lines
		.iter()
		.map(|&l| ui.text_content(ui.children(l)[0]))
		.collect();
	assert_eq!(numbers.first().map(String::as_str), Some("17"), "from a few lines before");
	let on = |pane: &Pane| -> Vec<String> {
		let ui = &pane.app.ui;
		with_class(pane, "sf-peek-ln")
			.into_iter()
			.filter(|&l| ui.has_class(l, "on"))
			.map(|l| ui.text_content(l))
			.collect()
	};
	assert_eq!(on(&pane), ["20fn f20() {}"], "the linked line marked");
	let head = with_class(&pane, "sf-peek-head");
	assert_eq!(pane.app.ui.text_content(head[0]), "src/parse.rs:20");

	// A link to a range marks its lines.
	let range = link_text(&pane, "its tests");
	point_at_el(&mut pane, range);
	wait(&mut pane, 400.0);
	assert_eq!(on(&pane), ["30fn f30() {}", "31fn f31() {}", "32fn f32() {}"]);
	let head = with_class(&pane, "sf-peek-head");
	assert_eq!(pane.app.ui.text_content(head[0]), "src/parse.rs:30-32");

	// Back on it later: the text read stays, nothing is asked again.
	point_at(&mut pane, "far");
	wait(&mut pane, 400.0);
	assert!(with_class(&pane, "sf-hovercard").is_empty());
	point_at_el(&mut pane, link);
	wait(&mut pane, 400.0);
	assert_eq!(with_class(&pane, "sf-peek-ln").len(), tern_surface::files::LINES);
	assert!(
		!pane
			.view
			.take()
			.iter()
			.any(|out| matches!(out, Output::ReadFile { .. })),
		"read once"
	);
}

#[test]
fn a_file_hover_highlights_from_the_shebang_even_outside_the_excerpt() {
	for (path, shebang, body, keyword) in [
		("deploy", "#!/usr/bin/env bash", "if true; then echo ready; fi", Some("if")),
		("task.rs", "#!/usr/bin/env bash", "fn main() {}", Some("fn")),
		("instructions", "#!/bin/unknown", "if true; then echo ready; fi", None),
	] {
		let mut pane = Pane::new();
		pane.main(&[json!({"id": "a", "k": "text", "p": {"spans": [
			{"t": path, "s": "path", "href": format!("file:///work/{path}#L8")},
		]}})]);
		for (id, _) in stats(&mut pane) {
			pane.view.file_stat(id, tern_surface::FileKind::File);
		}
		pane.sync();
		let link = link_text(&pane, path);
		point_at_el(&mut pane, link);
		wait(&mut pane, 400.0);
		let id = pane
			.view
			.take()
			.into_iter()
			.find_map(|out| match out {
				Output::ReadFile { id, .. } => Some(id),
				_ => None,
			})
			.expect("hover reads the file");

		pane
			.view
			.file_read(id, Ok(format!("{shebang}\n\n\n\n\n\n\n{body}\n")));
		pane.sync();
		stencil_highlight::settle();
		pane.app.ui.update(pane.now);
		pane.app.ui.run_callbacks();

		let ui = &pane.app.ui;
		let linked = all(&pane, ".sf-peek-ln.on .tx");
		assert_eq!(ui.text_content(linked[0]), body);
		let tokens = all(&pane, ".sf-peek-ln.on .tk-keyword");
		let first = tokens.first().map(|&el| ui.text_content(el));
		assert_eq!(first.as_deref(), keyword, "{path}");
	}
}

/// The commit lookups the view asked of the host: each request and hash.
fn commit_reads(pane: &mut Pane) -> Vec<(tern_surface::ReadId, String)> {
	pane
		.view
		.take()
		.into_iter()
		.filter_map(|out| match out {
			Output::ReadCommit { id, hash } => Some((id, hash)),
			_ => None,
		})
		.collect()
}

#[test]
fn a_commit_chip_shows_its_commit_once_the_host_found_it() {
	let mut pane = Pane::new();
	pane.main(&[
		json!({"id": "far", "k": "text", "p": {"text": "elsewhere"}}),
		json!({"id": "a", "k": "md", "p": {"text": "Fixed in `f474651040`, not in `cce6fa1490`."}}),
	]);
	let chips = all(&pane, "a.md-commit");
	assert_eq!(chips.len(), 2);
	point_at_el(&mut pane, chips[0]);
	wait(&mut pane, 400.0);
	let reads = commit_reads(&mut pane);
	let [(id, ref hash)] = reads[..] else {
		panic!("one lookup: {reads:?}")
	};
	assert_eq!(hash, "f474651040");
	assert!(with_class(&pane, "sf-hovercard").is_empty(), "no card while the host looks");

	let full = format!("f474651040{}", "0".repeat(30));
	let now = stencil_time::clock::now().as_second();
	pane.view.commit_read(
		id,
		Some(CommitCard {
			id:      full,
			author:  String::from("Ada"),
			time:    now - 2 * 3_600,
			subject: String::from("Fix the parser's lookahead"),
			files:   3,
			adds:    42,
			dels:    17,
		}),
	);
	pane.sync();
	let cards = with_class(&pane, "sf-hovercard");
	assert_eq!(cards.len(), 1, "it opens in place once found");
	assert!(pane.app.ui.has_class(cards[0], "sf-commit"));
	assert_eq!(only_text(&pane, ".sf-commit-head > .sha"), "f474651040");
	assert_eq!(only_text(&pane, ".sf-commit-head > .meta"), "Ada · 2 hours ago");
	assert_eq!(only_text(&pane, ".sf-commit-subject"), "Fix the parser's lookahead");
	let stat: Vec<String> = all(&pane, ".sf-commit-stat > span")
		.into_iter()
		.map(|s| pane.app.ui.text_content(s))
		.collect();
	assert_eq!(stat, ["3 files", "+42", "−17"]);
	assert_eq!(all(&pane, ".sf-commit-stat > .add").len(), 1);
	assert_eq!(all(&pane, ".sf-commit-stat > .del").len(), 1);

	// A hash the host does not know shows nothing, and is not asked again.
	point_at_el(&mut pane, chips[1]);
	wait(&mut pane, 400.0);
	let reads = commit_reads(&mut pane);
	let [(id, ref hash)] = reads[..] else {
		panic!("one lookup: {reads:?}")
	};
	assert_eq!(hash, "cce6fa1490");
	pane.view.commit_read(id, None);
	pane.sync();
	wait(&mut pane, 400.0);
	assert!(with_class(&pane, "sf-hovercard").is_empty(), "no card for an unknown commit");
	point_at(&mut pane, "far");
	wait(&mut pane, 400.0);
	point_at_el(&mut pane, chips[1]);
	wait(&mut pane, 400.0);
	assert!(with_class(&pane, "sf-hovercard").is_empty());
	assert!(commit_reads(&mut pane).is_empty(), "asked once");

	// Back on the known one: its card opens from what the host said.
	point_at_el(&mut pane, chips[0]);
	wait(&mut pane, 400.0);
	assert_eq!(with_class(&pane, "sf-commit").len(), 1);
	assert!(commit_reads(&mut pane).is_empty(), "asked once");
}

#[test]
fn clicking_a_commit_chip_opens_its_commit() {
	let (mut pane, _) = markdown_pane("Fixed in `f474651040`.");
	let chip = all(&pane, ".md a.md-commit")[0];
	pane.view.take();
	pane.click(chip);
	let out = pane.view.take();
	assert!(
		out.iter()
			.any(|o| matches!(o, Output::OpenCommit { hash } if hash == "f474651040")),
		"{out:?}"
	);
	assert!(!out.iter().any(|o| matches!(o, Output::Copy { .. })), "a click opens, not copies");
}

#[test]
fn a_link_previews_once_with_another_panes_chat_in_the_document() {
	let mut pane = Pane::new();
	pane.mount_beside();
	pane
		.main(&[json!({"id": "a", "k": "md", "p": {"text": "See [the parser](src/parse.rs#L20)."}})]);
	for (id, _) in stats(&mut pane) {
		pane.view.file_stat(id, tern_surface::FileKind::File);
	}
	let beside = pane.beside.as_mut().expect("mounted");
	for out in beside.take() {
		if let Output::StatFile { id, .. } = out {
			beside.file_stat(id, tern_surface::FileKind::File);
		}
	}
	pane.sync();
	let link = link_text(&pane, "the parser");
	point_at_el(&mut pane, link);
	wait(&mut pane, 400.0);
	assert_eq!(with_class(&pane, "sf-hovercard").len(), 1, "the link's own pane's card alone");
}

#[test]
fn an_svg_read_fills_its_tile_and_appears_in_folded_work_when_its_blob_arrives() {
	let svg = br#"<svg viewBox="0 0 16 16"><path stroke="currentColor" d="M1 14Q8 1 15 3"/></svg>"#;
	let (blob, wire) = image_blob(svg, "image/svg+xml");
	let reads = json!({"id": "g", "k": "col", "p": {"role": "omp.assistant"}, "c": [
		{"id": "g.r", "k": "col", "p": {"role": "omp.reads"}, "c": [
			{"id": "g.i", "k": "row", "p": {"role": "omp.reads.images"}, "c": [
				{"id": "i", "k": "image", "p": {"role": "omp.reads.image", "blob": blob, "alt": "curve.svg"}},
			]},
		]},
	]});
	let mut pane = Pane::new();
	pane.screen.feed(&wire);
	pane.main(std::slice::from_ref(&reads));
	let ui = &pane.app.ui;
	let picture = ui.children(pane.el("i").unwrap())[0];
	let size = ui.box_size(picture);
	assert!(size.w > 16.0 && size.h > 16.0, "gallery fits the icon to its tile: {size:?}");

	let mut folded = Pane::new();
	folded.work = true;
	folded.main(&[bash("t", "Inspect icons", "done"), reads, answer("a")]);
	let shot = with_class(&folded, "sf-work-shot")[0];
	assert!(!folded.app.ui.has_class(shot, "sf-thumb-ready"));
	folded.screen.feed(&wire);
	folded.sync();
	assert!(folded.app.ui.has_class(shot, "sf-thumb-ready"));
	let frame = *folded.app.ui.children(shot).last().expect("its picture");
	assert_eq!(folded.app.ui.box_size(frame), folded.app.ui.box_size(shot));
	folded.click(shot);
	folded.sync();
	assert!(
		folded
			.view
			.take()
			.iter()
			.any(|o| matches!(o, Output::Zoom { images, at: 0 } if images[0].name == "curve.svg"))
	);
}

#[test]
fn a_runs_picture_previews_larger_in_its_image_nodes_card() {
	let mut pane = Pane::new();
	pane.work = true;
	let (blob, wire) = image_png(160, 100);
	pane.screen.feed(&wire);
	let peek = json!({"k": "col", "p": {"role": "omp.reads.peek"}, "c": [
		{"k": "image", "p": {"blob": blob, "alt": "shot.png"}},
		{"k": "text", "p": {"text": "~/shots/shot.png"}},
	]});
	let reads = json!({"id": "g", "k": "col", "p": {"role": "omp.assistant"}, "c": [
		{"id": "g.r", "k": "col", "p": {"role": "omp.reads"}, "c": [
			{"id": "g.r.i", "k": "row", "p": {"role": "omp.reads.images"}, "c": [
				{"id": "i0", "k": "image", "p": {"role": "omp.reads.image", "blob": blob, "alt": "shot.png", "hovercard": peek}},
			]},
		]},
	]});
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Shoot it", "done"),
		reads,
		bash("t1", "Shoot again", "done"),
		answer("a"),
	]);
	let shots = with_class(&pane, "sf-work-shots");
	assert_eq!(shots.len(), 1);
	let shot = pane.app.ui.children(shots[0])[0];
	point_at_el(&mut pane, shot);
	wait(&mut pane, 400.0);
	let cards = with_class(&pane, "sf-hovercard");
	assert_eq!(cards.len(), 1, "its picture's card opens over the box");
	assert!(
		pane
			.app
			.ui
			.text_content(cards[0])
			.contains("~/shots/shot.png")
	);
	assert_eq!(attr(&pane, shot, "title").as_deref(), Some(""), "no tooltip over it");
	point_at(&mut pane, "q");
	wait(&mut pane, 200.0);
	assert!(with_class(&pane, "sf-hovercard").is_empty(), "closed once the pointer left");
	assert_eq!(attr(&pane, shot, "title").as_deref(), Some("shot.png"), "its name back");
}

/// omp labels a collapsed paste in a sent prompt (`📄 #1`) with a mark
/// carrying its text: a click on the label asks the host to show it.
#[test]
fn a_pasted_texts_label_shows_its_text_on_a_click() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "say", "k": "md", "p": {
			"text": "Read 📄 #1, then #2.",
			"marks": [
				{"t": "📄 #1", "s": "accent strong", "expansion": "line one\nline two",
					"hovercard": {"k": "text", "p": {"text": "Attachment #1 · 2 lines"}}},
				{"t": "#2", "s": "accent strong"},
			],
		}},
	]}]]));
	pane.sync();
	let chips = with_class(&pane, "sf-pasted");
	assert_eq!(chips.len(), 1, "only the mark with an expansion is a button");
	assert_eq!(pane.app.ui.text_content(chips[0]), "📄 #1");
	pane.view.take();
	pane.click(chips[0]);
	let shown: Vec<String> = pane
		.view
		.take()
		.into_iter()
		.filter_map(|o| match o {
			Output::Pasted { text, card: None } => Some(text),
			_ => None,
		})
		.collect();
	assert_eq!(shown, ["line one\nline two"], "the click asks the host to show the text");
}

#[test]
fn markdown_leading_icons_keep_the_text_and_fall_back_for_unknown_names() {
	let mut pane = Pane::new();
	let text = "Ask ✦ Astra, then ✦ Custom. Compare ✦ Pro and ✦ Pro.";
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "say", "k": "md", "p": {
			"text": text,
			"marks": [
				{"t": "✦ Astra", "leadingIcon": "provider:openai"},
				{"t": "✦ Custom", "leadingIcon": "provider:not-installed"},
				{"t": "✦ Pro", "leadingIcon": "provider:openai"},
				{"t": "✦ Pro", "leadingIcon": "provider:gemini"},
			],
		}},
	]}]]));
	pane.sync();
	let icons = with_class(&pane, "sf-leading-icon");
	assert_eq!(icons.len(), 1);
	assert_eq!(pane.app.ui.text_content(icons[0]), "✦");
	let message = pane.el("say").expect("message drawn");
	assert!(pane.app.ui.text_content(message).contains(text));
}

#[test]
fn a_leading_icon_keeps_the_path_label_and_line_number_inside_the_link() {
	let mut pane = Pane::new();
	let path = "✦src/lib.rs:42";
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "msg", "k": "md", "p": {
			"text": path, "marks": [{
				"t": path, "s": "path", "href": "file:///src/lib.rs:42", "leadingIcon": "provider:openai",
			}],
		}},
	]}]]));
	pane.sync();
	assert_eq!(only_text(&pane, ".sf-link .sf-leading-icon"), "✦");
	assert_eq!(only_text(&pane, ".sf-link .dir"), "src/");
	assert_eq!(only_text(&pane, ".sf-link .ln"), ":42");
	assert_eq!(only_text(&pane, ".sf-link"), path);
}

#[test]
fn markdown_marks_open_only_their_own_hovercard_and_forget_old_hosts() {
	let mut pane = Pane::new();
	let mark = |label, preview| {
		json!({"t": label, "s": "strong",
			"hovercard": {"k": "text", "p": {"text": preview}}
		})
	};
	let prose = mark("#prose", "preview A");
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "reply", "k": "md", "p": {
			"text": "Before #prose and `#code` after.",
			"marks": [prose, null, mark("#code", "preview B")]
		}}
	]}]]));
	pane.sync();

	let find = |pane: &Pane, label| {
		with_class(pane, "sf-t-strong")
			.into_iter()
			.find(|&el| pane.app.ui.text_content(el) == label)
			.expect("inline marked chip")
	};
	let a = find(&pane, "#prose");
	let b = find(&pane, "#code");
	point_at_el(&mut pane, a);
	wait(&mut pane, 300.0);
	assert!(with_class(&pane, "sf-hovercard").is_empty(), "ordinary hover delay");
	wait(&mut pane, 100.0);
	assert!(pane.el("reply::marks.0::hovercard").is_some());
	assert!(pane.el("reply::marks.2::hovercard").is_none());
	assert!(pane.app.ui.has_class(a, "sf-hc-open"));

	point_at_el(&mut pane, b);
	assert!(pane.el("reply::marks.0::hovercard").is_none());
	let preview = pane
		.el("reply::marks.2::hovercard")
		.expect("inline code's card");
	assert_eq!(pane.app.ui.text_content(preview), "preview B");
	assert!(pane.app.ui.has_class(b, "sf-hc-open"));

	pane.frame(json!([["set", "reply", {
		"marks": [prose, null, {"t": "#code", "s": "strong"}]
	}]]));
	pane.sync();
	assert!(with_class(&pane, "sf-hovercard").is_empty(), "old host's card closes on update");
	let b = find(&pane, "#code");
	point_at_el(&mut pane, b);
	wait(&mut pane, 400.0);
	assert!(with_class(&pane, "sf-hovercard").is_empty(), "the same label no longer has a card");
}

#[test]
fn a_press_closes_a_hovercard_until_the_pointer_comes_back() {
	let mut pane = hovercard_pane(job_card("bench", 3));
	point_at(&mut pane, "pill");
	wait(&mut pane, 360.0);
	assert_eq!(with_class(&pane, "sf-hovercard").len(), 1);
	let r = pane.app.ui.rect_now(pane.el("pill").expect("pill")).raw();
	pane.press(Vec2::new(r.x + 2.0, r.center().y), 1);
	pane.release(Vec2::new(r.x + 2.0, r.center().y));
	wait(&mut pane, 16.0);
	assert!(with_class(&pane, "sf-hovercard").is_empty(), "a press closes it at once");
	wait(&mut pane, 1000.0);
	assert!(with_class(&pane, "sf-hovercard").is_empty(), "and it stays closed over the pill");
	point_at(&mut pane, "far");
	point_at(&mut pane, "pill");
	wait(&mut pane, 360.0);
	assert_eq!(with_class(&pane, "sf-hovercard").len(), 1, "back on the pill, it opens again");
	// The card leaves with its host's prop.
	pane.frame(json!([["set", "pill", {"hovercard": null}]]));
	pane.sync();
	wait(&mut pane, 16.0);
	assert!(with_class(&pane, "sf-hovercard").is_empty());
	let pill = pane.el("pill").expect("pill");
	assert_eq!(attr(&pane, pill, "title").as_deref(), Some("2 jobs running"));
}

#[test]
fn an_agent_brief_card_opens_over_its_row_and_lets_the_pointer_through_to_the_next_row() {
	let mut pane = Pane::new();
	let agent = |id: &str, brief: &str, collapsed: bool| {
		json!({"id": id, "k": "agent", "p": {"name": id, "task": brief.replace('\n', " "),
			"status": "running", "collapsible": true, "collapsed": collapsed,
			"hovercard": {"k": "md", "p": {"text": brief}}},
			"c": [{"id": format!("{id}.brief"), "k": "md", "p": {"text": brief}}]})
	};
	let long =
		|name: &str| format!("# Target\n{name}\n\n# Change\n1. one\n2. two\n3. three\n4. four");
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			agent("A", &long("Alpha"), false),
			agent("B", &long("Bravo"), true),
			agent("C", &long("Charlie"), true),
		]}],
	]));
	pane.sync();
	let row = |pane: &Pane, id: &str| {
		let el = pane.el(id).expect("agent drawn");
		pane.app.ui.children(el)[0]
	};
	let rest_on = |pane: &mut Pane, el: NodeId| {
		let r = pane.app.ui.rect_now(el).raw();
		pane.move_to(Vec2::new(r.x + 40.0, r.center().y));
		wait(pane, 0.0);
	};
	let shown = |pane: &Pane| {
		let cards = with_class(pane, "sf-hovercard");
		assert!(cards.len() <= 1);
		cards.first().map(|&c| pane.app.ui.text_content(c))
	};
	// The task's tooltip gives way to the card.
	let task = with_class(&pane, "sf-agent-task")[0];
	assert_eq!(attr(&pane, task, "title"), None);

	// A's body (its brief, expanded) opens no card.
	point_at(&mut pane, "A.brief");
	wait(&mut pane, 400.0);
	assert_eq!(shown(&pane), None, "not over the children");

	let b = row(&pane, "B");
	rest_on(&mut pane, b);
	wait(&mut pane, 400.0);
	assert!(shown(&pane).is_some_and(|t| t.contains("Bravo")), "open over the row");
	let card = with_class(&pane, "sf-hovercard")[0];
	assert!(pane.app.ui.has_class(card, "prose"));

	// C's row lies under B's card; the pointer reaches it through the card.
	let c = row(&pane, "C");
	let (cr, kr) = (pane.app.ui.rect_now(c).raw(), pane.app.ui.rect_now(card).raw());
	assert!(kr.y < cr.center().y && cr.center().y < kr.y + kr.h, "{kr:?} covers {cr:?}");
	rest_on(&mut pane, c);
	wait(&mut pane, 16.0);
	assert!(shown(&pane).is_some_and(|t| t.contains("Charlie")), "switched to C's card");
}

/// The closed fold rows of drawn code node `id`, top to bottom.
fn fold_rows(pane: &Pane, id: &str) -> Vec<NodeId> {
	let ui = &pane.app.ui;
	code_rows(pane, id)
		.into_iter()
		.filter(|&n| ui.has_class(n, "sf-fold") && !ui.has_class(n, "open"))
		.collect()
}

#[test]
fn a_code_fold_row_hosts_its_folds_card_over_the_nodes_own() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "src", "k": "code", "p": {"text": "a\nb\nc\nd\ne\nf\ng\nh",
				"hovercard": {"k": "text", "p": {"text": "the whole file"}},
				"folds": [
					{"from": 2, "to": 4, "hovercard": {"k": "text", "p": {"text": "why cut"}}},
					{"from": 6, "to": 7},
				]}},
			{"id": "far", "k": "text", "p": {"text": "elsewhere"}},
		]}],
	]));
	pane.sync();
	let folds = fold_rows(&pane, "src");
	assert_eq!(folds.len(), 2, "two closed folds");
	let cut = folds[0];
	let first = code_rows(&pane, "src")[0];
	assert!(!pane.app.ui.has_class(first, "sf-fold"), "line 1 shows");
	let title = attr(&pane, cut, "title");
	let card_text = |pane: &Pane| {
		let cards = with_class(pane, "sf-hovercard");
		assert!(cards.len() <= 1, "one card at a time");
		cards.first().map(|&c| pane.app.ui.text_content(c))
	};

	// Resting on the fold row opens its fold's card, the row its host.
	point_at_el(&mut pane, cut);
	wait(&mut pane, 200.0);
	assert_eq!(card_text(&pane), None, "not before the pointer rests");
	wait(&mut pane, 200.0);
	assert_eq!(card_text(&pane).as_deref(), Some("why cut"));
	assert!(pane.el("src::folds.0::hovercard").is_some(), "the part card's root drawn");
	assert!(pane.app.ui.has_class(cut, "sf-hc-open"));
	assert_eq!(attr(&pane, cut, "title").as_deref(), Some(""));

	// Off the row onto a plain line: the node's own card, at once; the row
	// gets its title back.
	point_at_el(&mut pane, first);
	assert_eq!(card_text(&pane).as_deref(), Some("the whole file"));
	assert!(!pane.app.ui.has_class(cut, "sf-hc-open"));
	assert_eq!(attr(&pane, cut, "title"), title);
	// Back on the row, the nearer host wins.
	point_at_el(&mut pane, cut);
	assert_eq!(card_text(&pane).as_deref(), Some("why cut"));
	point_at(&mut pane, "far");
	wait(&mut pane, 400.0);
	assert_eq!(card_text(&pane), None, "closed after the pointer left");
	assert!(pane.el("src::folds.0::hovercard").is_none(), "its nodes go with it");

	// A fold without a card hosts none: the row is forgotten.
	pane.frame(json!([["set", "src", {"hovercard": null,
		"folds": [{"from": 2, "to": 4}, {"from": 6, "to": 7}]}]]));
	pane.sync();
	let cut = fold_rows(&pane, "src")[0];
	point_at_el(&mut pane, cut);
	wait(&mut pane, 400.0);
	assert_eq!(card_text(&pane), None, "no card over the row");
	assert!(!pane.app.ui.has_class(cut, "sf-hc-open"));
}

#[test]
fn a_hud_todo_popover_stays_in_the_pane_and_closes_from_outside() {
	let mut pane = Pane::new();
	// The dock sits 200px down the pane (the layer region covers it from 0).
	pane.app.ui.set_style(pane.host, "height:200px".to_owned());
	let items: Vec<Value> = (0..40)
		.map(|i| json!({"id": format!("0.{i}"), "text": format!("Step {i}"), "status": "pending"}))
		.collect();
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "todo", "k": "checklist", "p": {"mode": "hud", "role": "omp.hud.todo",
				"phases": [{"id": "0", "title": "Plan", "items": items}]}},
		]}],
	]));
	pane.sync();
	let root = pane.el("todo").expect("todo drawn");
	let pill = pane.child(root, "sf-ck-pill");
	pane.click(pill);
	pane.sync();
	assert!(pane.view.popover_open(&pane.app.ui));
	let pop = pane.child(root, "sf-ck-pop");
	let (p, b) = (pane.app.ui.rect(pop).raw(), pane.app.ui.rect(pill).raw());
	// A list taller than the room over the pill scrolls inside the popover,
	// which ends under the pane's top and never reaches the pill.
	assert!(p.y >= 7.5, "the popover stays in the pane: {p:?}");
	assert!(p.y + p.h <= b.y, "it opens over its pill: {p:?} {b:?}");
	pane.events();
	// A press inside it keeps it; a press elsewhere closes it, as its pill
	// does.
	// Clear of its rounded corners, which hit nothing.
	let inside = (p.center().x, p.y + 2.0);
	pane.press(Vec2::from(inside), 1);
	pane.release(Vec2::from(inside));
	pane.sync();
	assert!(pane.view.popover_open(&pane.app.ui), "a press inside keeps it");
	let h = pane.app.ui.rect(pane.host).raw();
	let outside = (h.x + h.w - 2.0, h.y + 2.0);
	pane.press(Vec2::from(outside), 1);
	pane.release(Vec2::from(outside));
	pane.sync();
	assert!(!pane.view.popover_open(&pane.app.ui));
	assert!(
		pane
			.app
			.ui
			.has_class(pane.child(root, "sf-ck-pop"), "sf-hidden")
	);
	let events = pane.events();
	assert!(
		events
			.iter()
			.any(|e| e["ev"] == "activate" && e["id"] == "todo" && e["item"] == "hud"),
		"{events:?}"
	);
	// Escape closes it too.
	pane.click(pill);
	pane.sync();
	assert!(pane.view.popover_open(&pane.app.ui));
	assert!(pane.view.dismiss(&mut pane.app.ui));
	assert!(!pane.view.dismiss(&mut pane.app.ui), "nothing left open");
}

/// The rows `code` node `id` draws, in line order.
fn code_rows(pane: &Pane, id: &str) -> Vec<NodeId> {
	let body = pane.child(pane.el(id).expect("code drawn"), "sf-code-body");
	pane
		.app
		.ui
		.children(pane.child(body, "sf-code-lines"))
		.to_vec()
}

#[test]
fn code_heat_marks_step_their_rows_and_draw_a_bar_only_with_a_tone() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "c", "k": "code", "p": {"text": "a\nb\nc\nd\ne", "numbers": true, "start": 10, "marks": [
			{"line": 10, "heat": 0.0},
			{"line": 11, "heat": 0.34},
			{"line": 12, "heat": 7, "tone": "accent"},
			{"line": 13, "tone": "error"},
		]}},
	]}]]));
	pane.sync();
	let rows = code_rows(&pane, "c");
	assert_eq!(rows.len(), 5);
	let ui = &pane.app.ui;
	let seen: Vec<(Option<String>, Option<String>, bool, bool)> = rows
		.iter()
		.map(|&r| {
			let (heat, tone) = (attr(&pane, r, "data-heat"), attr(&pane, r, "data-tone"));
			(heat, tone, ui.has_class(r, "mk"), ui.has_class(r, "wash"))
		})
		.collect();
	let s = |v: &str| Some(v.to_owned());
	// A heat of 0 steps its row but leaves it unwashed.
	assert_eq!(seen, [
		(s("0"), None, false, false),
		(s("3"), None, false, true),
		(s("10"), s("accent"), true, true),
		(None, s("error"), true, false),
		(None, None, false, false),
	]);
	assert!(ui.has_class(pane.el("c").expect("code drawn"), "matches"), "the accent mark");
	// A mark that loses its heat loses the step; a toneless mark gains the bar
	// once it has a tone.
	pane.frame(json!([["set", "c", {"marks": [{"line": 11, "tone": "warning"}]}]]));
	pane.sync();
	let rows = code_rows(&pane, "c");
	assert_eq!(attr(&pane, rows[0], "data-heat"), None);
	assert_eq!(attr(&pane, rows[1], "data-heat"), None);
	assert_eq!(attr(&pane, rows[1], "data-tone").as_deref(), Some("warning"));
	assert!(pane.app.ui.has_class(rows[1], "mk"));
	assert!(
		!pane
			.app
			.ui
			.has_class(pane.el("c").expect("code drawn"), "matches")
	);
}

#[test]
fn a_press_on_the_spotlight_sheets_backdrop_closes_it() {
	for (role, closes) in [("omp.overlay.spotlight", true), ("omp.overlay.ask", false)] {
		let mut pane = Pane::new();
		let side = |name: &str| {
			json!({"id": format!("{name}.col"), "k": "col", "c": [
				{"id": format!("{name}.label"), "k": "text", "p": {"text": name}},
				{"id": format!("{name}.code"), "k": "code", "p": {"text": rust_lines(80), "numbers": true}},
			]})
		};
		pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
			["add", "ov", "layer", null, {"id": "ov", "k": "overlay", "p": {
				"anchor": "center", "size": "lg", "modal": true, "role": role, "head": "Spotlight",
			}, "c": [{"id": "split", "k": "row", "p": {"role": "omp.spotlight.split"},
				"c": [side("original"), side("reduced")]}]}]]));
		pane.sync();
		let (a, b) =
			(pane.el("original.col").expect("drawn"), pane.el("reduced.col").expect("drawn"));
		let (a, b) = (pane.app.ui.rect(a).raw(), pane.app.ui.rect(b).raw());
		if closes {
			// Its two sides split the sheet evenly, side by side (up to float
			// rounding of the flex split).
			assert!(
				a.w > 100.0 && (a.w - b.w).abs() < 1.0 && a.x + a.w <= b.x + 0.01,
				"{a:?} | {b:?}"
			);
		}
		let dim = with_class(&pane, "sf-ov-dim")[0];
		let r = pane.app.ui.rect(dim).raw();
		pane.view.take();
		pane.press(r.origin() + 3.0, 1);
		pane.release(r.origin() + 3.0);
		let escaped = pane.view.take().iter().any(|o| matches!(o, Output::Escape));
		assert_eq!(escaped, closes, "{role}: a press at {r:?}");
	}
}

/// A read-only panel the program sends without a title (omp's Background
/// jobs) still closes from its phone sheet: the head shows, titled by its
/// `aria` label, with Done; off the phone the card has no head again.
#[test]
fn a_headless_jobs_sheet_on_a_phone_closes_with_done() {
	let mut pane = Pane::new();
	pane.phone = true;
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "ov", "layer", null, {"id": "ov", "k": "overlay", "p": {
			"anchor": "center", "size": "lg", "modal": true,
			"role": "omp.overlay.jobs", "aria": "Background jobs",
		}, "c": [{"id": "empty", "k": "text", "p": {"text": "No background jobs"}}]}]]));
	pane.sync();
	let done = all(&pane, ".sf-ov-done")[0];
	assert!(pane.shown(done), "Done shows on the phone sheet");
	let title = all(&pane, ".sf-ov-title")[0];
	assert_eq!(pane.app.ui.text_content(title), "Background jobs");
	pane.view.take();
	pane.click(done);
	assert!(pane.view.take().iter().any(|o| matches!(o, Output::Escape)), "Done closes it");

	pane.phone = false;
	pane.sync();
	assert!(!pane.shown(all(&pane, ".sf-ov-head")[0]), "no empty head on the desktop");
}

#[test]
fn spotlight_notes_fold_with_the_work_run_they_follow() {
	let mut pane = Pane::new();
	pane.work = true;
	let tool = |id: &str, title: &str| json!({"id": id, "k": "tool", "p": {"role": "omp.tool.bash", "title": title, "status": "done"}});
	let note = |id: &str| {
		json!({"id": id, "k": "text", "p": {"role": "omp.tool.spotlight", "tone": "muted",
			"text": "⭐ spotlight: passthrough"}})
	};
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "q", "k": "md", "p": {"text": "Why?"}},
		tool("t1", "Bash"), note("n1"),
		tool("t2", "Read"), note("n2"), note("n3"),
		{"id": "a", "k": "md", "p": {"text": "Because."}},
		tool("t3", "Bash"), note("n4"),
		{"id": "b", "k": "md", "p": {"text": "Done."}},
	]}]]));
	pane.sync();
	let heads = with_class(&pane, "sf-work-head");
	assert_eq!(heads.len(), 2, "one tool and its note make a run of their own");
	assert_eq!(work_lines(&pane), ["Bash", "Read", "Bash"], "a finished run reads its steps' lines");
	pane.click(heads[0]);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), ["Bash", "Read", "Bash"], "notes add no step");
	let ui = &pane.app.ui;
	for id in ["t1", "n1", "t2", "n2", "n3", "t3", "n4"] {
		assert!(folds(&pane, id), "{id} folds with its run");
	}
	for id in ["q", "a", "b"] {
		assert!(!ui.has_class(pane.el(id).expect("drawn"), "sf-work"), "{id} is no run's");
	}
}

#[test]
fn empty_replies_of_requests_that_only_called_tools_keep_the_work_run_whole() {
	let mut pane = Pane::new();
	pane.work = true;
	let reply = |id: &str, kids: Value| json!({"id": id, "k": "col", "p": {"role": "omp.assistant"}, "c": kids});
	let tool = |id: &str| json!({"id": id, "k": "tool", "p": {"role": "omp.tool.bash", "title": "Bash", "status": "done"}});
	let thought = json!([{"id": "r0.k0", "k": "section", "p": {"role": "omp.thinking",
		"head": "r0.k0/head", "collapsible": true, "collapsed": true}, "c": [
		{"id": "r0.k0/head", "k": "text", "p": {"text": "Thought"}},
		{"id": "r0.k0/body", "k": "md", "p": {"text": "Reasoning."}},
	]}]);
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		reply("r0", thought),
		tool("t0"),
		reply("r1", json!([])),
		tool("t1"),
		reply("r2", json!([])),
		tool("t2"),
		reply("a", json!([{"id": "a.md", "k": "md", "p": {"text": "Because."}}])),
	]);
	let heads = with_class(&pane, "sf-work-head");
	assert_eq!(heads.len(), 1, "an empty reply splits no run");
	let ui = &pane.app.ui;
	for id in ["r0", "t0", "r1", "t1", "r2", "t2"] {
		assert!(folds(&pane, id), "{id} folds with its run");
	}
	assert!(!ui.has_class(pane.el("a").expect("drawn"), "sf-work"), "the answer is no run's");
	pane.click(heads[0]);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane).len(), 4, "empty replies add no step, the thought is its own");
}

#[test]
fn a_prompts_hover_buttons_never_take_clicks_on_the_work_head_below() {
	let tool = |id: &str| json!({"id": id, "k": "tool", "p": {"role": "omp.tool.bash", "title": "Bash", "status": "done"}});
	let prompt = json!({"id": "p", "k": "card", "p": {"role": "omp.user"}, "c": [
		{"id": "p.tools", "k": "row", "p": {"role": "omp.user.tools", "align": "center"}, "c": [
			{"id": "p.copy", "k": "icon", "p": {"name": "copy", "role": "omp.user.tool",
				"actions": {"click": "copy-message"}}},
			{"id": "p.edit", "k": "icon", "p": {"name": "pencil", "role": "omp.user.tool",
				"actions": {"click": "edit-message"}}},
		]},
		{"id": "p.md", "k": "md", "p": {"text": "Build it"}},
	]});
	let empty = json!({"id": "r0", "k": "col", "p": {"role": "omp.assistant"}, "c": []});
	for chat in [Chat::Reader, Chat::Spine, Chat::Console] {
		let gap = |nodes: &[Value]| {
			let mut pane = Pane::new();
			pane.chat = chat;
			pane.work = true;
			pane.main(nodes);
			pane.pass(1000.0);
			let head = with_class(&pane, "sf-work-head")[0];
			let card = pane.el("p").expect("drawn");
			let ui = &mut pane.app.ui;
			let gap = ui.rect(head).raw().y - ui.rect(card).raw().max().y;
			(pane, head, card, gap)
		};
		let (.., plain) = gap(&[prompt.clone(), tool("t0"), tool("t1")]);
		let (mut pane, head, card, after_empty) =
			gap(&[prompt.clone(), empty.clone(), tool("t0"), tool("t1")]);
		assert!(
			(after_empty - plain).abs() < 0.5,
			"{chat:?}: an empty reply moves the head from {plain} to {after_empty} under the prompt"
		);

		let over = pane.app.ui.rect(card).raw().center();
		pane.move_to(over);
		pane.pass(1000.0);
		let edit = pane.el("p.edit").expect("drawn");
		let ui = &mut pane.app.ui;
		let x = ui.rect(edit).raw().center().x;
		let top = ui.rect(head).raw().y;
		let hit = ui.hit_test(x, top - 2.0).expect("a hit in the gap");
		assert_eq!(
			ui.closest(hit, "[data-role='omp.user.tool']"),
			Some(edit),
			"{chat:?}: Edit takes clicks in the gap"
		);
		let hit = ui.hit_test(x, top + 1.0).expect("a hit on the head");
		assert_eq!(
			ui.closest(hit, ".sf-work-head"),
			Some(head),
			"{chat:?}: the head takes clicks from its top edge"
		);
	}
}

/// Two turns as an agent draws them, each message with the footer its time is
/// in: prompts `p1` and `p2`, replies `a1` and `a2`.
fn timed_turns() -> Vec<Value> {
	let prompt = |id: &str| {
		json!({"id": id, "k": "card", "p": {"role": "omp.user"}, "c": [
			{"id": format!("{id}.foot"), "k": "row", "p": {"role": "omp.user.tools"}, "c": [
				{"id": format!("{id}.time"), "k": "text", "p": {"role": "omp.user.time", "text": "09:45 PM"}},
			]},
			{"id": format!("{id}.md"), "k": "md", "p": {"text": "Build it"}},
		]})
	};
	let reply = |id: &str| {
		json!({"id": id, "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": format!("{id}.md"), "k": "md", "p": {"text": "Done."}},
			{"id": format!("{id}.foot"), "k": "row", "p": {"role": "omp.turn.usage"}, "c": [
				{"id": format!("{id}.text"), "k": "text", "p": {"text": "12.4s · 09:46 PM"}},
			]},
		]})
	};
	vec![prompt("p1"), reply("a1"), prompt("p2"), reply("a2")]
}

/// The messages of [`timed_turns`] whose footer shows once it faded in.
fn timed(pane: &mut Pane) -> Vec<&'static str> {
	pane.sync();
	pane.pass(1000.0);
	["p1", "a1", "p2", "a2", "p3"]
		.into_iter()
		.filter(|id| {
			pane.el(&format!("{id}.foot")).is_some_and(|foot| {
				let style = pane.app.ui.node(foot).style();
				style.computed.number(Property::Opacity) == Some(1.0)
			})
		})
		.collect()
}

#[test]
fn a_fingers_tap_shows_one_messages_footer_until_the_next() {
	for phone in [false, true] {
		for chat in Chat::ALL {
			let mut pane = Pane::new();
			pane.chat = chat;
			pane.phone = phone;
			pane.main(&timed_turns());
			assert!(timed(&mut pane).is_empty(), "{chat:?}: none at rest");
			let tap = |pane: &mut Pane, id: &str| {
				let el = pane.el(id).expect("drawn");
				let at = pane.app.ui.rect(el).raw();
				pane.tap_at(Vec2::new(at.x + 8.0, at.center().y));
				timed(pane)
			};
			assert_eq!(tap(&mut pane, "a1.md"), ["a1"], "{chat:?}: a reply");
			assert_eq!(tap(&mut pane, "p2.md"), ["p2"], "{chat:?}: a prompt instead");
			assert_eq!(tap(&mut pane, "p2.md"), [""; 0], "{chat:?}: the same one again");
		}
	}
}

#[test]
fn a_short_prompts_footer_stays_in_the_column() {
	for chat in Chat::ALL {
		let mut pane = Pane::new();
		pane.chat = chat;
		pane.times = MessageTimes::Always;
		let mut main = timed_turns();
		main[0]["c"][1]["p"]["text"] = json!("y");
		pane.main(&main);
		let [card, foot] = ["p1", "p1.foot"].map(|id| {
			let el = pane.el(id).expect("drawn");
			pane.app.ui.rect(el).raw()
		});
		assert!(foot.x >= card.x - 0.5, "{chat:?}: {foot:?} starts before {card:?}");
		assert!(foot.right() <= card.right() + 0.5, "{chat:?}: {foot:?} runs off {card:?}");
	}
}

#[test]
fn a_mouse_click_keeps_no_footer_on_screen() {
	let mut pane = Pane::new();
	pane.main(&timed_turns());
	let reply = pane.el("a1.md").expect("drawn");
	pane.click(reply);
	pane.move_to(Vec2::new(799.0, 599.0));
	assert!(timed(&mut pane).is_empty());
}

#[test]
fn message_times_keep_the_last_turns_or_every_footer_on_screen() {
	let mut pane = Pane::new();
	pane.main(&timed_turns());
	pane.times = MessageTimes::Latest;
	assert_eq!(timed(&mut pane), ["p2", "a2"]);
	// A prompt not answered yet is the latest turn alone.
	let mut next = timed_turns().swap_remove(0);
	next["id"] = json!("p3");
	next["c"][0]["id"] = json!("p3.foot");
	next["c"][0]["c"][0]["id"] = json!("p3.time");
	next["c"][1]["id"] = json!("p3.md");
	pane.frame(json!([["add", "p3", "main", null, next]]));
	assert_eq!(timed(&mut pane), ["p3"]);
	pane.times = MessageTimes::Always;
	assert_eq!(timed(&mut pane), ["p1", "a1", "p2", "a2", "p3"]);
	pane.times = MessageTimes::OnDemand;
	assert!(timed(&mut pane).is_empty());
}

#[test]
fn a_long_press_tells_a_prompts_and_a_replys_time_in_the_same_place() {
	for (message, foot) in [("p1.md", "09:45 PM"), ("a1.md", "12.4s · 09:46 PM")] {
		let mut pane = Pane::new();
		pane.phone = true;
		let root = pane.app.ui.root();
		pane.app.ui.add_class(root, "tn-phone");
		pane.main(&timed_turns());
		let el = pane.el(message).expect("drawn");
		let at = pane.middle(el);
		pane.hold_at(at);
		pane.lift(at);
		pane.sync();
		assert_eq!(only_text(&pane, ".sf-hold-foot"), foot);
		assert_eq!(only_text(&pane, ".sf-hold-head"), "Turn 1 of 2");
	}
}

/// A pen's taps on a screen it touches show a reply's footer and hide it
/// again; the finger scrolling next finds no pen resting on the rows it moves.
#[test]
fn a_pen_tap_leaves_no_reply_footer_to_scrolling() {
	let mut pane = Pane::new();
	let mut config = *pane.app.ui.host_config();
	config.caps.direct_pens = true;
	pane.app.ui.set_host_config(config);
	let replies: Vec<Value> = (0..12)
		.map(|i| {
			json!({"id": format!("a{i}"), "k": "col", "p": {"role": "omp.assistant"}, "c": [
				{"id": format!("a{i}.md"), "k": "md", "p": {"text": "Because.\n\n".repeat(4)}},
				{"id": format!("a{i}.tu"), "k": "row", "p": {"role": "omp.turn.usage"}, "c": [
					{"id": format!("a{i}.tu.t"), "k": "text", "p": {"text": "6.2s this turn"}},
				]},
			]})
		})
		.collect();
	pane.main(&replies);
	pane.sync_range(0.0, 400.0);
	let revealed = |pane: &mut Pane| -> Vec<String> {
		pane.app.ui.update_hover();
		// Past the footer's rest delay and fade.
		for _ in 0..10 {
			pane.pass(100.0);
		}
		(0..12)
			.map(|i| format!("a{i}.tu"))
			.filter(|id| {
				pane.el(id).is_some_and(|el| {
					let style = &pane.app.ui.node(el).style().computed;
					style.number(Property::Opacity).unwrap_or(1.0) > 0.0
				})
			})
			.collect()
	};
	let reply = pane.el("a1").expect("drawn");
	let at = pane.middle(reply);
	let pen = Pointer { kind: PointerType::Pen, id: 7, pressure: 0.4, ..Pointer::MOUSE };
	let (button, mods) = (PointerButton::Primary, Modifiers::default());
	for shown in [&["a1.tu"][..], &[]] {
		let ui = &mut pane.app.ui;
		ui.handle_input(InputEvent::PointerDown {
			x: at.x,
			y: at.y,
			button,
			clicks: 1,
			pointer: pen,
			mods,
		});
		ui.handle_input(InputEvent::PointerUp { x: at.x, y: at.y, button, pointer: pen, mods });
		assert_eq!(revealed(&mut pane), shown);
	}
	for _ in 0..6 {
		pane.touch_down(Vec2::new(200.0, 350.0));
		pane.drag_to(Vec2::new(200.0, 150.0));
		pane.lift(Vec2::new(200.0, 150.0));
		let shown = revealed(&mut pane);
		assert!(shown.is_empty(), "scrolled to {}: {shown:?}", pane.scroll_top());
	}
}

/// A request interrupted before it answered (a model switch mid-turn, which
/// omp continues after) leaves a reply holding at most thoughts and the
/// turn's usage footer: the work on both sides is one run.
#[test]
fn a_reply_interrupted_before_it_answered_keeps_the_work_run_whole() {
	let footer = json!({"id": "r1.usage", "k": "row", "p": {"role": "omp.turn.usage"}, "c": [
		{"id": "r1.usage/text", "k": "text", "p": {"text": "29K tok · $0.11 this turn"}},
	]});
	let thought = json!({"id": "r1.k0", "k": "section", "p": {"role": "omp.thinking",
		"head": "r1.k0/head", "collapsible": true, "collapsed": true}, "c": [
		{"id": "r1.k0/head", "k": "text", "p": {"text": "Thought"}},
		{"id": "r1.k0/body", "k": "md", "p": {"text": "Reasoning."}},
	]});
	let lines = [vec!["Read it", "Find it", "Check it", "Grep it"], vec![
		"Read it", "Find it", "Thought", "Check it", "Grep it",
	]];
	for (kids, lines) in [json!([footer.clone()]), json!([thought, footer])]
		.into_iter()
		.zip(lines)
	{
		let mut pane = Pane::new();
		pane.work = true;
		pane.main(&[
			json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
			bash("t0", "Read it", "done"),
			bash("t1", "Find it", "done"),
			json!({"id": "r1", "k": "col", "p": {"role": "omp.assistant"}, "c": kids}),
			bash("t2", "Check it", "done"),
			bash("t3", "Grep it", "done"),
			answer("a"),
		]);
		let heads = with_class(&pane, "sf-work-head");
		assert_eq!(heads.len(), 1, "the interrupted reply splits no run");
		let ui = &pane.app.ui;
		assert!(folds(&pane, "r1"), "it folds with the run");
		assert!(!ui.has_class(pane.el("a").expect("drawn"), "sf-work"), "the answer is no run's");
		pane.click(heads[0]);
		pane.sync();
		assert_eq!(work_lines(&pane), lines, "the footer adds no step, a thought is its own");
	}
}

#[test]
fn usage_lines_fold_with_their_run_and_take_a_line_of_their_own_under_the_answer() {
	for chat in [Chat::Reader, Chat::Spine, Chat::Console] {
		let mut pane = Pane::new();
		pane.chat = chat;
		pane.work = true;
		let reply = |id: &str, kids: Value| json!({"id": id, "k": "col", "p": {"role": "omp.assistant"}, "c": kids});
		let tool = |id: &str| json!({"id": id, "k": "tool", "p": {"role": "omp.tool.bash", "title": "Bash", "status": "done"}});
		let usage = |id: &str| {
			json!({"id": id, "k": "col", "c": [
				{"id": format!("{id}.row"), "k": "row", "p": {"role": "omp.usage.turn", "gap": "none", "align": "baseline"}, "c": [
					{"id": format!("{id}.t"), "k": "text", "p": {"spans": [{"s": "dim", "t": "16:04 · Δ 6.2s · in 18K · out 640 · ttft 0.9s"}]}},
				]},
			]})
		};
		pane.main(&[
			json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
			reply("r0", json!([])),
			tool("t0"),
			tool("t1"),
			usage("u0"),
			reply("r1", json!([])),
			tool("t2"),
			usage("u1"),
			reply(
				"a",
				json!([
					{"id": "a.md", "k": "md", "p": {"text": "Because."}},
					{"id": "a.tu", "k": "row", "p": {"role": "omp.turn.usage"}, "c": [
						{"id": "a.tu.t", "k": "text", "p": {"text": "6.2s · 19K tok · $0.02 this turn"}},
					]},
				]),
			),
			usage("u2"),
			json!({"id": "next", "k": "md", "p": {"text": "Next."}}),
		]);
		let heads = with_class(&pane, "sf-work-head");
		assert_eq!(heads.len(), 1, "{chat:?}: a request's usage line splits no run");
		let ui = &pane.app.ui;
		for id in ["t0", "t1", "u0", "t2", "u1"] {
			assert!(folds(&pane, id), "{chat:?}: {id} folds with its run");
		}
		let ids = ["a", "u2", "u2.row", "a.tu", "next"].map(|id| pane.el(id).expect("drawn"));
		assert!(!ui.has_class(ids[1], "sf-work"), "{chat:?}: the answer's usage line is no run's");
		let ui = &mut pane.app.ui;
		let [answer, block, line, footer, next] = ids.map(|id| ui.rect(id).raw());
		assert!(
			line.h >= 14.0 && block.h >= line.h - 0.5,
			"{chat:?}: the line ({line:?}) takes its room"
		);
		assert!(line.y >= answer.y + answer.h - 0.5, "{chat:?}: the line sits under the answer");
		assert!(next.y >= line.y + line.h - 0.5, "{chat:?}: what follows starts under the line");
		assert!(
			footer.y >= line.y + line.h - 0.5,
			"{chat:?}: the turn footer ({footer:?}) hangs under the line ({line:?})"
		);
	}
}

#[test]
fn a_toast_during_an_answer_keeps_the_turn_footer_below_request_metrics() {
	for chat in Chat::ALL {
		let mut pane = Pane::new();
		pane.chat = chat;
		pane.main(&[
			json!({"id":"reply", "k":"col", "p":{"role":"omp.assistant"}, "c":[
				{"id":"answer", "k":"md", "p":{"text":"Because."}},
				{"id":"footer", "k":"row", "p":{"role":"omp.turn.usage"}, "c":[
					{"id":"copy", "k":"icon", "p":{"role":"omp.turn.copy", "name":"copy"}},
					{"id":"summary", "k":"text", "p":{"text":"6.2s this turn"}}
				]}
			]}),
			json!({"id":"notice", "k":"toast", "p":{"text":"Thinking blocks: hidden"}}),
			json!({"id":"second", "k":"toast", "p":{"text":"Agent finished"}}),
			json!({"id":"usage", "k":"col", "c":[
				{"id":"metrics", "k":"row", "p":{"role":"omp.usage.turn"}, "c":[
					{"id":"time", "k":"text", "p":{"text":"16:04 · in 18K · out 640"}}
				]}
			]}),
			json!({"id":"next", "k":"md", "p":{"text":"Next."}}),
		]);
		let [metrics, copy, next] = ["metrics", "copy", "next"].map(|id| {
			let el = pane.el(id).expect("drawn");
			pane.app.ui.rect(el).raw()
		});
		assert!(copy.y >= metrics.y + metrics.h - 0.5, "{chat:?}: {copy:?} covers {metrics:?}");
		assert!(copy.y + copy.h <= next.y + 0.5, "{chat:?}: {copy:?} covers {next:?}");
	}
}

/// omp's receipt `id` of background agent `name` ending in `status`, its
/// head reading `verb` and `meta`, its summary `line`.
fn receipt(id: &str, name: &str, status: &str, verb: &str, meta: &str, line: &str) -> Value {
	json!({"id": id, "k": "col", "p": {"role": "omp.fleet.receipt", "ref": name, "status": status,
		"gap": "xs", "aria": format!("{name} {verb} · {meta}, {line}")}, "c": [
		{"id": format!("{id}/head"), "k": "row", "p": {"role": "omp.fleet.receipt.head"}, "c": [
			{"id": format!("{id}/glyph"), "k": "text", "p": {"role": "omp.fleet.receipt.glyph", "text": "✓"}},
			{"id": format!("{id}/name"), "k": "text", "p": {"role": "omp.fleet.receipt.name", "text": name}},
			{"id": format!("{id}/verb"), "k": "text", "p": {"role": "omp.fleet.receipt.verb", "text": verb}},
			{"id": format!("{id}/meta"), "k": "text", "p": {"role": "omp.fleet.receipt.meta",
				"spans": [{"s": "dim", "t": meta}]}},
		]},
		{"id": format!("{id}/line"), "k": "text", "p": {"role": "omp.fleet.receipt.line", "text": line}},
		{"id": format!("{id}/acts"), "k": "row", "p": {"role": "omp.fleet.receipt.acts"}, "c": [
			{"id": format!("{id}/show"), "k": "button", "p": {"text": "Show", "size": "sm",
				"actions": {"click": format!("tray.open={name}")}}},
		]},
	]})
}

/// omp's card `id` of an IRC message `from` another agent saying `body`.
fn irc_in(id: &str, from: &str, body: &str) -> Value {
	json!({"id": id, "k": "card", "p": {"role": "omp.irc.incoming", "tone": "info", "collapsible": true,
		"head": [{"s": "toolTitle strong", "t": format!("IRC ← {from}")}, {"s": "muted", "t": " reply"}]}, "c": [
		{"id": format!("{id}.ago"), "k": "row", "p": {"gap": "xs"}, "c": [
			{"id": format!("{id}.e"), "k": "elapsed", "p": {"age": 4000, "format": "short"}},
			{"id": format!("{id}.t"), "k": "text", "p": {"spans": [{"s": "dim", "t": "ago"}]}},
		]},
		{"id": format!("{id}.md"), "k": "md", "p": {"text": body}},
	]})
}

/// `el`'s attribute `name`.
fn attr_of(pane: &Pane, el: NodeId, name: &str) -> Option<String> {
	pane
		.app
		.ui
		.attr(el, name)
		.and_then(|v| v.text())
		.map(String::from)
}

#[test]
fn a_receipt_between_tool_calls_is_a_step_of_their_run_reading_its_name_and_verb() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		receipt("r", "bg_9", "failed", "failed", "+38 −19 · 4m", "error[E0425] cpu.rs:652"),
		bash("t1", "Test it", "done"),
		answer("a"),
	]);
	let heads = with_class(&pane, "sf-work-head");
	assert_eq!(heads.len(), 1, "the receipt splits no run");
	assert!(
		pane
			.app
			.ui
			.has_class(pane.el("r").expect("drawn"), "sf-folded"),
		"it folds with the run"
	);
	assert!(
		pane
			.app
			.ui
			.has_class(pane.child(heads[0], "sf-work-counter"), "sf-hidden"),
		"the job's lines are not the run's"
	);
	pane.click(heads[0]);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), ["Build it", "bg_9 failed", "Test it"]);
	let line = work_line(&pane, "bg_9 failed");
	assert_eq!(attr_of(&pane, line, "data-kind").as_deref(), Some("receipt"));
	assert_eq!(attr_of(&pane, line, "data-state").as_deref(), Some("error"));
	let row = pane.child(line, "sf-work-row");
	assert_eq!(pane.child_text(row, "sf-work-cmd"), "error[E0425] cpu.rs:652");
	assert_eq!(pane.child_text(row, "add"), "+38");
	assert_eq!(pane.child_text(row, "del"), "\u{2212}19");
	pane.click(line);
	pane.sync();
	let ui = &pane.app.ui;
	let r = pane.el("r").expect("drawn");
	assert!(
		ui.has_class(r, "sf-work-open") && !ui.has_class(r, "sf-folded"),
		"a click shows it whole"
	);
}

#[test]
fn receipts_delivered_together_read_as_one_line_counting_how_they_ended_worst_first() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		json!({"id": "d", "k": "col", "p": {"role": "omp.activity"}, "c": [
			{"id": "d.s", "k": "col", "p": {"role": "omp.status-block"}, "c": [
				receipt("d.0", "bg_2", "done", "finished", "2m55s", "Parse test passes."),
				receipt("d.1", "bg_4", "failed", "failed", "6m12s · exit 101", "Windows clippy"),
				receipt("d.2", "bg_5", "done", "finished", "1m02s", "Docs build."),
				{"id": "d.n", "k": "row", "p": {"role": "omp.notice.warning", "tone": "warning"}, "c": [
					{"id": "d.n.t", "k": "text", "p": {"text": "Full output was not saved"}},
				]},
			]},
		]}),
		bash("t1", "Test it", "done"),
		answer("a"),
	]);
	pane.click(with_class(&pane, "sf-work-head")[0]);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), ["Build it", "1 failed, 2 finished", "Test it"]);
	let line = work_line(&pane, "1 failed, 2 finished");
	assert_eq!(
		attr_of(&pane, line, "data-state").as_deref(),
		Some("error"),
		"the worst status reads"
	);
	let row = pane.child(line, "sf-work-row");
	assert_eq!(
		pane.child_text(row, "sf-work-cmd"),
		"Parse test passes. · Windows clippy · Docs build."
	);
}

#[test]
fn thoughts_and_a_call_after_a_receipt_fold_with_it_under_one_head() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		receipt(
			"r",
			"UxSettings",
			"done",
			"finished",
			"+184 −41 · 11m24s · $0.580",
			"Added the settings page.",
		),
		json!({"id": "k", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "k.t", "k": "section", "p": {"role": "omp.thinking", "head": "k.t/head",
				"collapsible": true, "collapsed": true}, "c": [
				{"id": "k.t/head", "k": "text", "p": {"text": "Thought"}},
				{"id": "k.t/body", "k": "md", "p": {"text": "Check the page."}},
			]},
		]}),
		bash("t0", "Check it", "done"),
		answer("a"),
	]);
	assert_eq!(with_class(&pane, "sf-work-head").len(), 1, "the receipt and the work are one run");
	assert_eq!(
		work_lines(&pane),
		["UxSettings finished", "Thought", "Check it"],
		"the answer folds it to its lines"
	);
	let ui = &pane.app.ui;
	for id in ["r", "k", "t0"] {
		assert!(ui.has_class(pane.el(id).expect("drawn"), "sf-folded"), "{id} folds with its run");
	}
	assert!(!ui.has_class(pane.el("a").expect("drawn"), "sf-work"), "the answer is no run's");
}

#[test]
fn events_alone_make_no_run() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		receipt("r", "bg_9", "done", "finished", "2m", "Done."),
		answer("a"),
		receipt("r2", "bg_10", "stopped", "stopped", "1m", "Stopped."),
		irc_in("i", "Ux", "Ping."),
		answer("b"),
	]);
	assert_eq!(with_class(&pane, "sf-work-head").len(), 0, "a run of events gets no head");
	let ui = &pane.app.ui;
	for id in ["r", "r2", "i"] {
		let el = pane.el(id).expect("drawn");
		assert!(
			!ui.has_class(el, "sf-work") && !ui.has_class(el, "sf-folded"),
			"{id} shows as itself"
		);
	}
}

#[test]
fn an_incoming_irc_message_between_tool_calls_is_a_step_of_their_run() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		irc_in("i", "UxCharts", "Can you rebase?\nThe chart PR moved."),
		bash("t1", "Test it", "done"),
		answer("a"),
	]);
	let heads = with_class(&pane, "sf-work-head");
	assert_eq!(heads.len(), 1, "the message splits no run");
	assert!(
		pane
			.app
			.ui
			.has_class(pane.el("i").expect("drawn"), "sf-folded"),
		"it folds with the run"
	);
	pane.click(heads[0]);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), ["Build it", "IRC ← UxCharts", "Test it"]);
	let line = work_line(&pane, "IRC ← UxCharts");
	assert_eq!(attr_of(&pane, line, "data-kind").as_deref(), Some("irc"));
	let row = pane.child(line, "sf-work-row");
	assert_eq!(pane.child_text(row, "sf-work-cmd"), "Can you rebase? …");
}

/// Longer than the work fold's motion (`fold::MOTION_MS`): what closes has
/// folded or gone.
const FOLDED_MS: f64 = 300.0;

/// Whether `main`'s block `id` folds with its run: drawn as folded work, or
/// not drawn at all, as a folded block with nothing of its run seated
/// before it joins the item of the block before it.
fn folds(pane: &Pane, id: &str) -> bool {
	let ui = &pane.app.ui;
	pane
		.el(id)
		.is_none_or(|el| ui.has_class(el, "sf-work") && ui.has_class(el, "sf-folded"))
}

/// The texts of the work fold's lines shown in `main`, in order.
fn work_lines(pane: &Pane) -> Vec<String> {
	let ui = &pane.app.ui;
	ui.children(pane.region())
		.iter()
		.filter(|&&c| ui.has_class(c, "sf-work-line"))
		.map(|&c| pane.child_text(pane.child(c, "sf-work-row"), "sf-work-text"))
		.collect()
}

/// The work fold's line shown for step `text`.
fn work_line(pane: &Pane, text: &str) -> NodeId {
	let ui = &pane.app.ui;
	ui.children(pane.region())
		.iter()
		.copied()
		.find(|&c| {
			ui.has_class(c, "sf-work-line")
				&& pane.child_text(pane.child(c, "sf-work-row"), "sf-work-text") == text
		})
		.expect("line shown")
}

/// omp's bash call `id` with `intent` (none when empty) in `status`.
/// omp's answer `id`: a reply holding "Done.", which folds the run before it.
fn answer(id: &str) -> Value {
	json!({"id": id, "k": "col", "p": {"role": "omp.assistant"}, "c": [
		{"id": format!("{id}.md"), "k": "md", "p": {"text": "Done."}},
	]})
}

fn bash(id: &str, intent: &str, status: &str) -> Value {
	let mut p = json!({"role": "omp.tool.bash", "name": "bash", "title": "Bash", "status": status,
		"command": format!("make {id}")});
	if !intent.is_empty() {
		p["intent"] = json!(intent);
	}
	json!({"id": id, "k": "tool", "p": p})
}

/// [`bash`] with output under its head: its line opens it (one with nothing
/// to show is inert).
fn ran(id: &str, intent: &str, status: &str) -> Value {
	let mut call = bash(id, intent, status);
	call["c"] = json!([{"id": format!("{id}.output"), "k": "ansi", "p": {"text": "ok"}}]);
	call
}

/// An omp read call with the intent "Look". `props` override the defaults
/// (`null` removes one); `body` gives it output to unfold.
fn read_call(props: &Value, body: bool) -> Value {
	let mut p = json!({"role": "omp.tool.read", "name": "read", "title": "Read",
		"intent": "Look", "status": "done", "targetKind": "path"});
	for (key, value) in props.as_object().expect("props") {
		if value.is_null() {
			p.as_object_mut().expect("props").remove(key);
		} else {
			p[key] = value.clone();
		}
	}
	let mut call = json!({"id": "t0", "k": "tool", "p": p});
	if body {
		call["c"] = json!([{"id": "t0.output", "k": "ansi", "p": {"text": "ok"}}]);
	}
	call
}

/// A pane with a finished run: the [`read_call`] and a bash call, each folded
/// to its line.
fn folded_read(props: &Value, body: bool) -> Pane {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why is it so?"}}),
		read_call(props, body),
		bash("t1", "Test it", "done"),
		answer("a"),
	]);
	pane.pass(FOLDED_MS);
	pane.view.take();
	pane
}

/// The element holding the target's text on the line of step `text`.
fn line_target(pane: &Pane, text: &str) -> NodeId {
	let row = pane.child(work_line(pane, text), "sf-work-row");
	let cmd = pane.child(row, "sf-work-cmd");
	pane
		.app
		.ui
		.children(cmd)
		.first()
		.copied()
		.expect("missing inner command span")
}

/// Hovers `el` near its left edge, then clicks there holding `mods`.
fn hover_and_click(pane: &mut Pane, el: NodeId, mods: Modifiers) {
	let r = pane.app.ui.rect(el).raw();
	pane.move_to(Vec2::new(r.x + 4.0, r.center().y));
	pane.app.ui.update(pane.now);
	pane.click_with(el, mods);
	pane.sync();
}

/// Takes the queued outputs and returns the files they ask the host to open.
fn take_opened(pane: &mut Pane) -> Vec<(String, Modifiers)> {
	pane
		.view
		.take()
		.into_iter()
		.filter_map(|out| match out {
			Output::Open { target, mods } => Some((target, mods)),
			_ => None,
		})
		.collect()
}

#[test]
fn clicking_the_path_of_a_failed_read_without_a_body_opens_the_file() {
	let props = json!({"status": "error", "target": "work/shot.png",
		"note": "Vision model returned no text output."});
	let mut pane = folded_read(&props, false);
	let line = work_line(&pane, "Look");
	assert_eq!(attr_of(&pane, line, "role"), None, "the line itself is no button");
	let path = line_target(&pane, "Look");
	assert_eq!(pane.app.ui.text_content(path), "work/shot.png");
	let mods = Modifiers { primary: true, ..Modifiers::default() };
	for mods in [Modifiers::default(), mods] {
		hover_and_click(&mut pane, path, mods);
		assert_eq!(take_opened(&mut pane), [("work/shot.png".to_owned(), mods)]);
	}
	let text = pane.child(pane.child(line, "sf-work-row"), "sf-work-text");
	hover_and_click(&mut pane, text, Modifiers::default());
	assert_eq!(take_opened(&mut pane), []);
	assert!(folds(&pane, "t0"));
}

#[test]
fn clicking_the_path_opens_the_file_and_the_rest_of_the_line_toggles_the_step() {
	let mut pane = folded_read(&json!({"target": "src/a.rs"}), true);
	let path = line_target(&pane, "Look");
	hover_and_click(&mut pane, path, Modifiers::default());
	assert_eq!(take_opened(&mut pane), [("src/a.rs".to_owned(), Modifiers::default())]);
	assert!(folds(&pane, "t0"), "clicking the path leaves the step folded");
	// The empty space right of the path belongs to the line.
	let line = work_line(&pane, "Look");
	let row = pane.child(line, "sf-work-row");
	let end = pane.app.ui.rect(path).raw().max().x;
	let beside = Vec2::new(end + 20.0, pane.middle(row).y);
	pane.move_to(beside);
	pane.app.ui.update(pane.now);
	pane.press(beside, 1);
	pane.release(beside);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert!(!folds(&pane, "t0"));
	let text = pane.child(row, "sf-work-text");
	hover_and_click(&mut pane, text, Modifiers::default());
	pane.pass(FOLDED_MS);
	assert!(folds(&pane, "t0"));
	assert_eq!(take_opened(&mut pane), []);
}

#[test]
fn the_path_on_a_folded_line_opens_the_same_file_as_its_card() {
	for (props, file) in [
		(json!({"target": "shot.png?q=Describe a/b, at 10:30"}), "shot.png"),
		(json!({"target": "src/a.rs:3-9?q=why"}), "src/a.rs#L3-L9"),
		(json!({"target": "src/a.rs:3-9"}), "src/a.rs#L3-L9"),
		(json!({"target": "src/a.rs", "meta": [":12"]}), "src/a.rs#L12"),
		(json!({"target": "a.rs:7", "href": "file:///w/a.rs"}), "file:///w/a.rs#L7"),
		(json!({"target": "a?q=b.txt", "name": "write"}), "a?q=b.txt"),
		// Without a `name`, the role names the tool; with both, `name` wins.
		(json!({"target": "shot.png?q=why", "name": null}), "shot.png"),
		(json!({"target": "a?q=b.txt", "name": null, "role": "omp.tool.write"}), "a?q=b.txt"),
		(json!({"target": "a.txt?q=why", "role": "omp.tool.write"}), "a.txt"),
	] {
		// The card, before its run folds.
		let mut pane = Pane::new();
		pane.main(&[read_call(&props, false)]);
		let head = pane.child(pane.el("t0").expect("drawn"), "sf-tool-head");
		let target = pane.child(pane.child(head, "sf-tool-line"), "sf-tool-target");
		pane.click(target);
		assert_eq!(
			take_opened(&mut pane),
			[(file.to_owned(), Modifiers::default())],
			"card: {props}"
		);

		let mut pane = folded_read(&props, false);
		let path = line_target(&pane, "Look");
		assert_eq!(pane.app.ui.text_content(path), props["target"].as_str().expect("target"));
		hover_and_click(&mut pane, path, Modifiers::default());
		assert_eq!(
			take_opened(&mut pane),
			[(file.to_owned(), Modifiers::default())],
			"line: {props}"
		);
	}
}

#[test]
fn a_folded_line_without_a_path_target_has_no_link() {
	for props in [
		json!({"target": "fn main", "targetKind": "query"}),
		json!({"target": "3 files", "targetKind": "text"}),
		json!({"target": "make all", "targetKind": "command"}),
		json!({"target": "src/a.rs", "command": "cat src/a.rs"}),
	] {
		let mut pane = folded_read(&props, true);
		let target = line_target(&pane, "Look");
		assert_eq!(attr_of(&pane, target, "role"), None, "{props}");
		assert_eq!(attr_of(&pane, target, "tabindex"), None, "{props}");
		hover_and_click(&mut pane, target, Modifiers::default());
		pane.pass(FOLDED_MS);
		assert_eq!(take_opened(&mut pane), [], "{props}");
		assert!(!folds(&pane, "t0"), "{props}");
	}
}

#[test]
fn a_blank_path_target_is_no_link_on_the_line_or_the_card() {
	let is_link = |pane: &Pane, el| {
		attr_of(pane, el, "role").is_some() || attr_of(pane, el, "tabindex").is_some()
	};
	for target in ["", "  "] {
		let props = json!({"target": target, "href": "file:///w/a.rs"});
		let mut pane = Pane::new();
		pane.main(&[read_call(&props, false)]);
		let card = with_class(&pane, "sf-tool-target")
			.into_iter()
			.any(|el| is_link(&pane, el));

		let pane = folded_read(&props, false);
		let line = is_link(&pane, line_target(&pane, "Look"));
		assert_eq!((card, line), (false, false), "(card, line) for {target:?}");
	}
}

#[test]
fn enter_and_space_on_the_path_open_the_file_without_toggling_the_step() {
	let mut pane = folded_read(&json!({"target": "src/a.rs"}), true);
	let path = line_target(&pane, "Look");
	assert_eq!(attr_of(&pane, path, "role").as_deref(), Some("button"));
	let shown = |pane: &mut Pane| {
		pane.pass(FOLDED_MS);
		let cmd = pane.app.ui.parent(path).expect("in the line");
		let style = pane.app.ui.node(cmd).style();
		style.computed.number(Property::Opacity) != Some(0.0)
	};
	assert!(!shown(&mut pane), "hidden beside the intent");
	let line = work_line(&pane, "Look");
	pane.app.ui.focus(line);
	pane.key(stencil_ui::Key::Tab);
	assert_eq!(pane.app.ui.focused(), Some(path), "Tab goes from the line to its path");
	assert!(shown(&mut pane), "visible once focused");
	assert_eq!(pane.app.ui.accessibility_tree(None).focus, stencil_ui::a11y::node_id(path));
	for key in [stencil_ui::Key::Enter, stencil_ui::Key::Space] {
		pane.key(key);
		pane.sync();
		assert_eq!(take_opened(&mut pane), [("src/a.rs".to_owned(), Modifiers::default())]);
		assert!(folds(&pane, "t0"));
	}
	let line = work_line(&pane, "Look");
	pane.app.ui.focus(line);
	pane.key(stencil_ui::Key::Enter);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(take_opened(&mut pane), []);
	assert!(!folds(&pane, "t0"), "Enter on the line unfolds the step");
}

#[test]
fn tapping_where_the_path_is_hidden_toggles_the_step() {
	// Touch has no hover, so a line that shows its intent keeps the path hidden.
	let mut pane = folded_read(&json!({"target": "src/a.rs"}), true);
	let at = pane.middle(line_target(&pane, "Look"));
	pane.tap_at(at);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(take_opened(&mut pane), []);
	assert!(!folds(&pane, "t0"));
}

#[test]
fn tapping_an_always_visible_path_opens_the_file_and_tapping_the_title_toggles_the_step() {
	// Without an intent the path is always shown (`.sf-work-line.bare`), so a
	// tap on it opens the file without unfolding; tapping the title unfolds the
	// step.
	let mut pane = folded_read(&json!({"intent": null, "target": "src/a.rs"}), true);
	let line = work_line(&pane, "Read");
	let at = pane.middle(line_target(&pane, "Read"));
	pane.tap_at(at);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(take_opened(&mut pane), [("src/a.rs".to_owned(), Modifiers::default())]);
	assert!(folds(&pane, "t0"));

	let title = pane.child(pane.child(line, "sf-work-row"), "sf-work-text");
	let at = pane.middle(title);
	pane.tap_at(at);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(take_opened(&mut pane), []);
	assert!(!folds(&pane, "t0"));
}

/// omp's thought `id` in `role` (`omp.thinking`, or `omp.thinking.live`
/// while it streams), a second long, its body `text`.
fn thought(id: &str, role: &str, text: &str) -> Value {
	json!({"id": id, "k": "section", "p": {"role": role, "head": format!("{id}/head"),
		"collapsible": true, "collapsed": true, "took": 1_000}, "c": [
		{"id": format!("{id}/head"), "k": "text", "p": {"text": "Thought"}},
		{"id": format!("{id}/body"), "k": "md", "p": {"text": text}},
	]})
}

/// Whether each step on the rails of thought bodies `bodies` is open, in
/// order.
fn open_steps(pane: &Pane, bodies: &[&str]) -> Vec<bool> {
	let ui = &pane.app.ui;
	bodies
		.iter()
		.flat_map(|id| ui.children(pane.el(id).expect("drawn")).to_vec())
		.map(|step| ui.has_class(step, "sf-step-open"))
		.collect()
}

#[test]
fn a_runs_head_times_it_by_its_stamps_and_sums_the_lines_its_tools_changed() {
	let mut pane = Pane::new();
	pane.work = true;
	let edit = |id: &str, meta: &str| {
		json!({"id": id, "k": "tool", "p": {"role": "omp.tool.edit", "name": "edit", "title": "Edit",
			"status": "done", "took": 100, "at": 3_000, "meta": [meta]}})
	};
	let mut run = bash("t0", "Change it", "done");
	run["p"]["at"] = json!(1_000);
	run["p"]["took"] = json!(200);
	// A file the command changed shows as an edit card in it.
	run["c"] = json!([edit("t0.e", "+5 −2")]);
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		run,
		edit("e1", "+8 -1"),
		json!({"id": "a", "k": "col", "p": {"role": "omp.assistant", "at": 9_500}, "c": [
			{"id": "a.md", "k": "md", "p": {"text": "Done."}},
		]}),
	]);
	let head = with_class(&pane, "sf-work-head")[0];
	let label = pane.child_text(head, "sf-work-label");
	assert!(
		label.ends_with("8.5s"),
		"from the first step to the answer, not the steps' sum: {label}"
	);
	let counter = pane.child(head, "sf-work-counter");
	assert_eq!(pane.child_text(counter, "add"), "+13");
	assert_eq!(pane.child_text(counter, "del"), "\u{2212}3");
	// Each step's line reads its own.
	pane.click(head);
	pane.sync();
	let row = pane.child(work_line(&pane, "Edit"), "sf-work-row");
	assert_eq!(pane.child_text(row, "add"), "+8");
	assert_eq!(pane.child_text(row, "del"), "\u{2212}1");
	// The answer's stamp gone (a run a toast, an interrupt or a prompt
	// ends), it reads to where its last step ended: e1's 3s plus its 0.1s.
	pane.frame(json!([["set", "a", {"at": null}]]));
	pane.sync();
	let label = pane.child_text(with_class(&pane, "sf-work-head")[0], "sf-work-label");
	assert!(label.ends_with("2.1s"), "{label}");
	// The first step's stamp gone too, the steps' times sum.
	pane.frame(json!([["set", "t0", {"at": null}]]));
	pane.sync();
	let label = pane.child_text(with_class(&pane, "sf-work-head")[0], "sf-work-label");
	assert!(label.ends_with("0.3s"), "{label}");
}

/// A finished edit of `path`, its recorded patch `text`.
fn recorded_edit(id: &str, path: &str, text: &str) -> Value {
	json!({"id": id, "k": "tool", "p": {"name": "edit", "title": "Edit",
		"status": "done", "targetKind": "path", "target": path, "meta": ["+1 −1"]},
		"c": [{"id": format!("{id}.patch"), "k": "diff", "p": {"path": path, "text": text}}]})
}

/// A patch adding `lines` lines that read `word`.
fn added(word: &str, lines: usize) -> String {
	format!("@@ -0,0 +1,{lines} @@\n{}", format!("+{word}\n").repeat(lines))
}

/// Fits the open review until its scroll, rows and drawer rest.
fn settle_review(pane: &mut Pane) {
	for _ in 0..3 {
		wait(pane, 400.0);
		for _ in 0..8 {
			if !pane.fit() && !pane.view.window_pending(&pane.app.ui) {
				break;
			}
		}
	}
}

/// A pane `width` px wide reviewing one run of `edits`.
fn review(width: f32, edits: &[Value]) -> Pane {
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(width, 800.0, 1.0);
	pane.work = true;
	let mut nodes = vec![json!({"id": "q", "k": "md", "p": {"text": "Change"}})];
	nodes.extend_from_slice(edits);
	pane.main(&nodes);
	pane.sync();
	pane.pass(FOLDED_MS);
	pane.click(with_class(&pane, "sf-work-counter")[0]);
	settle_review(&mut pane);
	pane
}

/// The review's files in the order they stack, `false` for a folded one.
fn review_files(pane: &Pane) -> Vec<(String, bool)> {
	with_class(pane, "sf-wr-part")
		.into_iter()
		.map(|part| {
			(attr(pane, part, "aria-label").expect("named"), !pane.app.ui.has_class(part, "shut"))
		})
		.collect()
}

/// The review's current file, which its list must show as current too.
fn review_current(pane: &Pane) -> String {
	let on: Vec<_> = with_class(pane, "sf-wr-part")
		.into_iter()
		.filter(|&part| pane.app.ui.has_class(part, "on"))
		.map(|part| attr(pane, part, "aria-label").expect("named"))
		.collect();
	let listed: Vec<_> = with_class(pane, "sf-wr-file")
		.into_iter()
		.filter(|&row| pane.app.ui.has_class(row, "on"))
		.map(|row| attr(pane, row, "title").expect("titled"))
		.collect();
	assert_eq!(on.len(), 1);
	assert_eq!(on, listed, "the list follows the diff");
	on.into_iter().next().expect("one")
}

/// How far (px) the header of file `path` sits below the top of the diff.
fn header_offset(pane: &mut Pane, path: &str) -> f32 {
	let part = with_class(pane, "sf-wr-part")
		.into_iter()
		.find(|&part| attr(pane, part, "aria-label").as_deref() == Some(path))
		.expect("stacked");
	let header = pane.child(part, "sf-wr-fh");
	let viewport = with_class(pane, "sf-wr-viewport")[0];
	pane.app.ui.rect(header).raw().y - pane.app.ui.rect(viewport).raw().y
}

/// Whether the review's file list shows whole inside its card.
fn review_list_shown(pane: &mut Pane) -> bool {
	let (card, side) = (with_class(pane, "sf-wr-card")[0], with_class(pane, "sf-wr-side")[0]);
	let (card, side) = (pane.app.ui.rect(card).raw(), pane.app.ui.rect(side).raw());
	side.x + side.w <= card.x + card.w + 0.5
}

/// The row of file `path` in the review's list.
fn review_row(pane: &Pane, path: &str) -> NodeId {
	with_class(pane, "sf-wr-file")
		.into_iter()
		.find(|&row| attr(pane, row, "title").as_deref() == Some(path))
		.expect("listed")
}

/// A pane on a finished run's edit, `width` px wide, its review open.
fn edits_review(split_diffs: bool, width: f32) -> Pane {
	edits_review_at(split_diffs, width, 1.0)
}

/// [`edits_review`] with the interface's font `zoom` times its design size.
fn edits_review_at(split_diffs: bool, width: f32, zoom: f32) -> Pane {
	let mut pane = Pane::new();
	pane.ui_font *= zoom;
	pane.app.ui.set_viewport(width, 800.0, 1.0);
	pane.work = true;
	pane.split_diffs = split_diffs;
	pane.main(&[recorded_edit("a", "src/a.rs", "@@ -1 +1 @@\n-before\n+after"), answer("reply")]);
	pane.sync();
	pane.pass(FOLDED_MS);
	open_review(&mut pane);
	pane
}

fn open_review(pane: &mut Pane) {
	let head = with_class(pane, "sf-work-head")[0];
	let counter = pane.child(head, "sf-work-counter");
	pane.click(counter);
	settle_review(pane);
}

/// Whether the review draws side by side, as its toggle must say.
fn review_split(pane: &Pane) -> bool {
	let drawn = !all(pane, ".sf-wr-diff .sf-dr").is_empty();
	let on = with_class(pane, "kd-lay-s")[0];
	assert_eq!(pane.app.ui.has_class(on, "on"), drawn, "the toggle shows the layout drawn");
	drawn
}

#[test]
fn a_review_opens_in_the_edits_setting_where_it_fits() {
	assert!(!review_split(&edits_review(false, 1600.0)), "Inline");
	assert!(review_split(&edits_review(true, 1600.0)), "Split");
	assert!(!review_split(&edits_review(true, 700.0)), "Split without the width for it");
}

/// Its layout is the reader's from then on: neither a resize nor picking
/// the layout it already has lets the setting change it before it closes.
#[test]
fn an_open_review_keeps_its_layout_until_it_closes() {
	let resize = |pane: &mut Pane, width: f32| {
		pane.app.ui.set_viewport(width, 800.0, 1.0);
		pane.sync();
		settle_review(pane);
	};
	let mut pane = edits_review(true, 1600.0);
	resize(&mut pane, 700.0);
	assert!(review_split(&pane), "narrowed while open");

	let mut pane = edits_review(true, 700.0);
	let unified = with_class(&pane, "kd-lay-u")[0];
	pane.click(unified);
	settle_review(&mut pane);
	resize(&mut pane, 1600.0);
	assert!(!review_split(&pane), "Inline picked while it was Inline");
	pane.key(stencil_ui::Key::Escape);
	settle_review(&mut pane);
	open_review(&mut pane);
	assert!(review_split(&pane), "reopened at that width");
}

/// The width side by side takes is in code columns, which the interface's
/// font size leaves alone.
#[test]
fn a_larger_interface_font_does_not_split_a_review() {
	assert!(!review_split(&edits_review_at(true, 840.0, 1.0)));
	assert!(!review_split(&edits_review_at(true, 840.0, 2.0)));
}

#[test]
fn work_counter_previews_its_run_and_reviews_a_frozen_copy_without_unfolding() {
	use stencil_ui::Key;

	let mut pane = Pane::new();
	pane.app.ui.set_viewport(1280.0, 800.0, 1.0);
	pane.work = true;
	let edit = |id: &str, path: &str, after: &str| {
		recorded_edit(id, path, &format!("@@ -1 +1 @@\n-before\n+{after}"))
	};
	pane.main(&[
		edit("old", "unrelated.rs", "earlier turn"),
		answer("reply"),
		json!({"id": "q", "k": "md", "p": {"text": "Next change"}}),
		edit("a", "src/a.rs", "first edit"),
		edit("b", "src/b.rs", "second edit"),
	]);
	pane.frame(json!([["set", "a.patch", {"text": "@@ -1 +1 @@\n-before\n+first edit\n@@ -8 +8 @@ second hunk\n-old tail\n+new tail"}],
		["set", "a", {"meta": ["+2 −2"]}]]));
	pane.sync();
	pane.pass(FOLDED_MS);
	let heads = with_class(&pane, "sf-work-head");
	assert_eq!(heads.len(), 2);
	let counter = pane.child(heads[1], "sf-work-counter");
	point_at_el(&mut pane, counter);
	wait(&mut pane, 400.0);
	// A folder row keeps its stat slots, hidden: the files are the rows
	// showing one.
	let files = with_class(&pane, "sf-work-path")
		.into_iter()
		.filter(|&row| {
			pane.app.ui.children(row).iter().any(|&kid| {
				pane.app.ui.has_class(kid, "add") && !pane.app.ui.has_class(kid, "sf-hidden")
			})
		})
		.map(|row| {
			(
				pane.child_text(row, "sf-work-name"),
				pane.child_text(row, "add"),
				pane.child_text(row, "del"),
			)
		})
		.collect::<Vec<_>>();
	assert_eq!(files, [
		("a.rs".into(), "+2".into(), "−2".into()),
		("b.rs".into(), "+1".into(), "−1".into())
	]);

	pane.click(counter);
	settle_review(&mut pane);
	assert!(!pane.app.ui.has_class(heads[1], "open"));
	assert!(with_class(&pane, "sf-work-preview").is_empty());
	pane.click(with_class(&pane, "sf-wr-files")[0]);
	settle_review(&mut pane);
	let files = with_class(&pane, "sf-wr-file");
	assert_eq!(files.len(), 2, "the previous turn is not in this review");
	let folder = with_class(&pane, "sf-wr-folder")[0];
	pane.click(folder);
	settle_review(&mut pane);
	assert!(with_class(&pane, "sf-wr-file").is_empty(), "collapsing src hides its file rows");
	pane.click(with_class(&pane, "sf-wr-path-mode")[0]);
	settle_review(&mut pane);
	assert!(with_class(&pane, "sf-wr-folder").is_empty());
	assert_eq!(
		with_class(&pane, "sf-wr-file").len(),
		2,
		"flat mode keeps both files reachable despite the collapsed branch"
	);
	pane.key(Key::Escape);
	settle_review(&mut pane);
	let shown = |pane: &Pane| {
		pane
			.app
			.ui
			.text_content(with_class(pane, "sf-wr-viewport")[0])
	};
	let text = shown(&pane);
	assert!(
		text.contains("first edit") && text.contains("second edit"),
		"every file's diff is in the one scroll: {text}"
	);
	let card = with_class(&pane, "sf-wr-card")[0];
	let width = pane.app.ui.rect_now(card).raw().w;
	let zoom = with_class(&pane, "sf-wr-zoom")[0];
	let zoom_icon = |pane: &Pane| {
		use stencil_icons::IconHandle;
		let kids: Vec<_> = pane
			.app
			.ui
			.children(zoom)
			.iter()
			.copied()
			.filter(|&c| pane.app.ui.node(c).pseudo.is_none())
			.collect();
		assert_eq!(kids.len(), 1, "zoom button holds one icon, not stacked duplicates");
		IconHandle { root: kids[0] }.current(&pane.app.ui)
	};
	assert_eq!(zoom_icon(&pane), Some(tern_icons::Icon::Expand.any()));
	pane.app.ui.focus(zoom);
	pane.key(Key::Enter);
	settle_review(&mut pane);
	assert!(
		pane.app.ui.rect_now(card).raw().w > width,
		"Zoom expands the review without leaving it"
	);
	assert_eq!(zoom_icon(&pane), Some(tern_icons::Icon::Shrink.any()));
	pane.key(Key::Space);
	settle_review(&mut pane);
	assert_eq!(pane.app.ui.rect_now(card).raw().w, width, "Space restores the review");
	assert_eq!(zoom_icon(&pane), Some(tern_icons::Icon::Expand.any()));
	let position = |pane: &Pane| pane.app.ui.text_content(with_class(pane, "kd-hn")[0]);
	let next = with_class(&pane, "sf-wr-next")[0];
	assert_eq!(position(&pane), "1/3");
	pane.click(next);
	settle_review(&mut pane);
	assert_eq!((position(&pane).as_str(), review_current(&pane).as_str()), ("2/3", "src/a.rs"));
	pane.click(next);
	settle_review(&mut pane);
	assert_eq!(
		(position(&pane).as_str(), review_current(&pane).as_str()),
		("3/3", "src/b.rs"),
		"changes step on into the next file"
	);
	let split = |pane: &Pane| {
		with_class(pane, "sf-wr-diff")
			.into_iter()
			.map(|diff| pane.app.ui.has_class(diff, "split"))
			.collect::<Vec<_>>()
	};
	pane.click(with_class(&pane, "kd-lay-s")[0]);
	settle_review(&mut pane);
	assert_eq!(split(&pane), [true, true]);
	pane.click(with_class(&pane, "kd-lay-u")[0]);
	settle_review(&mut pane);
	assert_eq!(split(&pane), [false, false]);
	pane.frame(json!([["set", "b.patch", {"text": "@@ -1 +1 @@\n-before\n+later edit"}]]));
	pane.sync();
	settle_review(&mut pane);
	assert!(shown(&pane).contains("second edit"), "the review was frozen");
	pane.app.ui.focus(with_class(&pane, "sf-wr-viewport")[0]);
	pane.key(Key::Escape);
	pane.sync();
	assert!(with_class(&pane, "sf-work-review").is_empty());
	assert_eq!(pane.app.ui.focused(), Some(counter));
	pane.key(Key::Enter);
	settle_review(&mut pane);
	assert!(shown(&pane).contains("later edit"), "reopening takes a new snapshot");
	pane.key(Key::Escape);
	pane.sync();
	pane.click(pane.child(heads[0], "sf-work-counter"));
	settle_review(&mut pane);
	assert!(shown(&pane).contains("earlier turn"), "the completed run is still reviewable");
}

#[test]
fn a_reviews_file_list_waits_past_the_edge_until_asked_for() {
	use stencil_ui::Key;

	// However wide, the list never takes room from the diff.
	for width in [800.0, 1600.0] {
		let mut pane = review(width, &[
			recorded_edit("a", "src/a.rs", &added("alpha", 100)),
			recorded_edit("b", "src/b.rs", &added("beta", 100)),
		]);
		let viewport = with_class(&pane, "sf-wr-viewport")[0];
		let whole = pane.app.ui.rect(viewport).raw().w;
		assert!(!review_list_shown(&mut pane), "the list waits past the card's edge");
		assert_eq!(pane.app.ui.focused(), Some(viewport), "the diff takes the keyboard");

		let lip = with_class(&pane, "sf-wr-lip")[0];
		point_at_el(&mut pane, lip);
		settle_review(&mut pane);
		assert!(review_list_shown(&mut pane), "resting on the lip slides the list in");
		let r = pane.app.ui.rect(viewport).raw();
		pane.move_to(gfx::Vec2::new(r.x + 40.0, r.center().y));
		settle_review(&mut pane);
		assert!(!review_list_shown(&mut pane), "leaving it lets the list go");

		pane.key(Key::Right);
		settle_review(&mut pane);
		assert!(review_list_shown(&mut pane), "the keyboard in the list shows it");
		pane.key(Key::Escape);
		settle_review(&mut pane);
		assert!(
			!with_class(&pane, "sf-work-review").is_empty(),
			"Escape leaves the list, not the review"
		);
		assert_eq!(pane.app.ui.focused(), Some(viewport));
		assert!(!review_list_shown(&mut pane));

		let files = with_class(&pane, "sf-wr-files")[0];
		pane.click(files);
		settle_review(&mut pane);
		assert!(review_list_shown(&mut pane), "Files opens the list, pointed at or not");
		assert_eq!(pane.app.ui.rect(viewport).raw().w, whole, "over the diff, not beside it");
		pane.click(review_row(&pane, "src/b.rs"));
		settle_review(&mut pane);
		assert_eq!(review_current(&pane), "src/b.rs");
		assert_eq!(header_offset(&mut pane, "src/b.rs"), 0.0);
		assert!(review_list_shown(&mut pane), "it stays under the pointer, to jump again");
		pane.move_to(gfx::Vec2::new(r.x + 40.0, r.center().y));
		settle_review(&mut pane);
		assert!(!review_list_shown(&mut pane), "and goes once the pointer does");
	}
}

#[test]
fn a_reviews_files_stack_in_list_order_and_the_current_one_follows_the_scroll() {
	use stencil_ui::Key;

	let mut pane = review(1280.0, &[
		recorded_edit("r", "README.md", &added("read", 3)),
		recorded_edit("a", "src/a.rs", &added("alpha", 200)),
		recorded_edit("n", "src/deep/n.rs", &added("nested", 200)),
		recorded_edit("z", "src/z.rs", &added("zeta", 200)),
	]);
	let order = ["src/deep/n.rs", "src/a.rs", "src/z.rs", "README.md"];
	assert_eq!(review_files(&pane), order.map(|path| (path.to_owned(), true)));
	let listed: Vec<_> = with_class(&pane, "sf-wr-file")
		.into_iter()
		.map(|row| attr(&pane, row, "title").expect("titled"))
		.collect();
	assert_eq!(listed, order, "the list and the diff agree");
	assert!(
		!pane
			.app
			.ui
			.text_content(with_class(&pane, "sf-wr-viewport")[0])
			.contains("zeta"),
		"a file far below has no rows yet"
	);

	let viewport = with_class(&pane, "sf-wr-viewport")[0];
	assert_eq!(review_current(&pane), order[0]);
	for path in &order[1..3] {
		pane.key(Key::Char(']'));
		settle_review(&mut pane);
		assert_eq!(review_current(&pane), *path);
		assert_eq!(header_offset(&mut pane, path), 0.0, "{path} starts at the top");
	}
	// Its header stays while its own rows pass.
	let y = pane.app.ui.node(viewport).scroll.y;
	pane.app.ui.set_scroll(viewport, 0.0, y + 500.0);
	settle_review(&mut pane);
	assert_eq!(header_offset(&mut pane, order[2]), 0.0);
	assert_eq!(review_current(&pane), order[2]);

	// Three lines can't reach the top, and are current all the same...
	pane.key(Key::Char(']'));
	settle_review(&mut pane);
	assert!(header_offset(&mut pane, order[3]) > 0.0);
	assert_eq!(review_current(&pane), order[3]);
	// ...until the user scrolls.
	let y = pane.app.ui.node(viewport).scroll.y;
	pane.app.ui.set_scroll(viewport, 0.0, y - 60.0);
	settle_review(&mut pane);
	assert_eq!(review_current(&pane), order[2]);
	pane.key(Key::Home);
	settle_review(&mut pane);
	assert_eq!(review_current(&pane), order[0]);
}

#[test]
fn a_reviewed_file_folds_to_its_header_and_the_next_unread_one_comes_up() {
	use stencil_ui::Key;

	let mut pane = review(1280.0, &[
		recorded_edit("a", "a.rs", &added("alpha", 200)),
		recorded_edit("b", "b.rs", &added("beta", 200)),
		recorded_edit("c", "c.rs", &added("gamma", 200)),
	]);
	let open = |pane: &Pane| {
		review_files(pane)
			.into_iter()
			.map(|(_, open)| open)
			.collect::<Vec<_>>()
	};
	let viewport = with_class(&pane, "sf-wr-viewport")[0];
	// Ticked from deep inside it, the file folds under its header, which stays.
	pane.app.ui.set_scroll(viewport, 0.0, 1500.0);
	settle_review(&mut pane);
	pane.click(with_class(&pane, "sf-wr-fh")[0]);
	settle_review(&mut pane);
	assert_eq!(open(&pane), [false, true, true]);
	assert_eq!(header_offset(&mut pane, "a.rs"), 0.0);
	let height = pane.app.ui.rect(with_class(&pane, "sf-wr-fh")[0]).raw().h;
	assert_eq!(header_offset(&mut pane, "b.rs"), height, "the next file is right under it");
	pane.key(Key::Enter);
	settle_review(&mut pane);
	assert_eq!(open(&pane), [true, true, true], "Enter unfolds it again");

	pane.key(Key::Char('v'));
	settle_review(&mut pane);
	assert_eq!(open(&pane), [false, true, true]);
	assert_eq!(review_current(&pane), "b.rs");
	assert_eq!(header_offset(&mut pane, "b.rs"), 0.0);
	assert!(
		pane
			.app
			.ui
			.text_content(with_class(&pane, "gr-read")[0])
			.starts_with("1 of 3")
	);
	// Changes in folded files are passed over.
	pane.key(Key::Char(']'));
	settle_review(&mut pane);
	pane.key(Key::Char('v'));
	settle_review(&mut pane);
	assert_eq!(open(&pane), [false, true, false]);
	pane.click(with_class(&pane, "sf-wr-prev")[0]);
	settle_review(&mut pane);
	assert_eq!(review_current(&pane), "b.rs");
	assert!(attr(&pane, with_class(&pane, "sf-wr-prev")[0], "disabled").is_some());

	// Picked from the list, a reviewed file opens to be read, still reviewed.
	pane.click(with_class(&pane, "sf-wr-files")[0]);
	settle_review(&mut pane);
	pane.click(review_row(&pane, "a.rs"));
	settle_review(&mut pane);
	assert_eq!(open(&pane), [true, true, false]);
	assert_eq!(review_current(&pane), "a.rs");
	assert!(pane.app.ui.has_class(review_row(&pane, "a.rs"), "read"));
}

#[test]
fn what_the_reads_showed_rides_with_the_run_over_its_head_in_a_mosaic() {
	let mut pane = Pane::new();
	pane.work = true;
	// Shapes apart, each picture covers its cell.
	let pngs = [image_png(160, 100), image_png(300, 100), image_png(100, 300)];
	for (_, wire) in &pngs {
		pane.screen.feed(wire);
	}
	let image = |id: &str, blob: &str, name: &str| json!({"id": id, "k": "image", "p": {"role": "omp.reads.image", "blob": blob, "alt": name}});
	let reads = json!({"id": "g", "k": "col", "p": {"role": "omp.assistant"}, "c": [
		{"id": "g.r", "k": "col", "p": {"role": "omp.reads"}, "c": [
			{"id": "g.r.i", "k": "row", "p": {"role": "omp.reads.images"}, "c": [
				image("i0", &pngs[0].0, "t05.png"),
				image("i1", &pngs[1].0, "t35.png"),
				image("i2", &pngs[2].0, "t65.png"),
			]},
		]},
	]});
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Shoot it", "done"),
		reads,
		bash("t1", "Shoot again", "done"),
		answer("a"),
	]);
	let heads = with_class(&pane, "sf-work-head");
	assert_eq!(heads.len(), 1, "the gallery splits no run");
	let ui = &pane.app.ui;
	assert!(folds(&pane, "g"), "it folds with its step");
	let shots = with_class(&pane, "sf-work-shots");
	assert_eq!(shots.len(), 1);
	let titles: Vec<String> = ui
		.children(shots[0])
		.iter()
		.filter_map(|&b| ui.attr(b, "title").and_then(|v| v.text()).map(String::from))
		.collect();
	assert_eq!(titles, ["t05.png", "t35.png", "t65.png"], "a box per picture");
	let region = ui.children(ui.parent(heads[0]).expect("seated"));
	let at = |el: NodeId| region.iter().position(|&c| c == el);
	assert_eq!(at(heads[0]).map(|i| i + 1), at(shots[0]), "right under the head");
	let boxes = ui.children(shots[0]).to_vec();
	pane.app.ui.update(pane.now);
	// The first leads two 160×90 cells by two; the next two stack beside it.
	let cells = |pane: &Pane| -> Vec<gfx::Rect> {
		boxes
			.iter()
			.map(|&b| pane.app.ui.rect_now(b).raw())
			.collect()
	};
	let loading = cells(&pane);
	let sizes: Vec<gfx::Size> = loading.iter().map(|r| r.size()).collect();
	assert_eq!(sizes, [
		gfx::Size::new(326.0, 186.0),
		gfx::Size::new(160.0, 90.0),
		gfx::Size::new(160.0, 90.0)
	]);
	assert_eq!(loading[1].x, loading[0].x + 332.0, "beside the first");
	assert_eq!(loading[2].x, loading[1].x, "stacked");
	assert_eq!(loading[2].y, loading[1].y + 96.0);
	image_callbacks_until(&mut pane, |pane| {
		boxes
			.iter()
			.all(|&b| pane.app.ui.has_class(b, "sf-thumb-ready"))
	});
	pane.app.ui.update(pane.now);
	assert_eq!(cells(&pane), loading, "the cells stay put as the pictures land");
	for &b in &boxes {
		let ui = &pane.app.ui;
		let thumb = *ui.children(b).last().expect("its picture");
		assert_eq!(ui.box_size(thumb), ui.box_size(b), "each covers its cell");
	}
}

#[test]
fn a_runs_page_long_screenshots_fill_their_tiles_and_a_broken_one_reads_its_name() {
	let mut pane = Pane::new();
	pane.work = true;
	let blobs = [
		image_png(1200, 5440),
		image_png(5440, 300),
		image_blob(b"\x89PNG\r\n\x1a\nnot a valid PNG", "image/png"),
	];
	for (_, wire) in &blobs {
		pane.screen.feed(wire);
	}
	let image = |i: usize, name: &str| json!({"id": format!("i{i}"), "k": "image", "p": {"role": "omp.reads.image", "blob": blobs[i].0, "alt": name}});
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Shoot it", "done"),
		json!({"id": "g", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "g.r", "k": "col", "p": {"role": "omp.reads"}, "c": [
				{"id": "g.r.i", "k": "row", "p": {"role": "omp.reads.images"}, "c": [
					image(0, "page.png"),
					image(1, "strip.png"),
					image(2, "broken.png"),
				]},
			]},
		]}),
		bash("t1", "Shoot again", "done"),
		answer("a"),
	]);
	let tiles = with_class(&pane, "sf-work-shot");
	assert_eq!(tiles.len(), 3);
	let names = with_class(&pane, "sf-work-shot-ph");
	pane.app.ui.update(pane.now);
	let named = |pane: &Pane| -> Vec<bool> {
		names
			.iter()
			.map(|&n| pane.app.ui.box_size(n).h > 0.0)
			.collect()
	};
	assert_eq!(named(&pane), [false; 3], "quiet while they load");
	image_callbacks_until(&mut pane, |pane| {
		let has = |tile: NodeId, class: &str| pane.app.ui.has_class(tile, class);
		has(tiles[0], "sf-thumb-ready")
			&& has(tiles[1], "sf-thumb-ready")
			&& has(tiles[2], "sf-thumb-failed")
	});
	pane.app.ui.update(pane.now);
	assert_eq!(named(&pane), [false, false, true], "only what can't be drawn is named");
	// The folded gallery's own `image` nodes hold no full-size copies.
	let mut held: Vec<[u32; 2]> = pane
		.app
		.ui
		.images
		.values()
		.map(|image| image.size)
		.collect();
	held.sort_unstable();
	assert_eq!(held, [[768, 1536], [1200, 300]]);
}

/// The tiles go with the head as its run leaves the window; the decoded
/// picture stays, so scrolling back shows it at once.
#[test]
fn a_runs_pictures_show_at_once_when_it_scrolls_back() {
	let mut pane = Pane::new();
	pane.work = true;
	let (blob, wire) = image_png(160, 100);
	pane.screen.feed(&wire);
	let mut shoot = bash("t0", "Shoot it", "done");
	shoot["c"] = json!([{"id": "i0", "k": "image", "p": {"blob": blob, "alt": "shot.png"}}]);
	let mut nodes = vec![shoot, bash("t1", "Look at it", "done")];
	nodes.extend((0..200).map(|i| answer(&format!("a{i}"))));
	pane.clip(240.0);
	pane.main(&nodes);
	pane.scroll_to(0.0);
	pane.fit();
	let tile = with_class(&pane, "sf-work-shot")[0];
	image_callbacks_until(&mut pane, |pane| pane.app.ui.has_class(tile, "sf-thumb-ready"));
	pane.scroll_end();
	pane.fit();
	assert!(!pane.app.ui.contains(tile), "scrolled away");
	pane.scroll_to(0.0);
	pane.fit();
	let tiles = with_class(&pane, "sf-work-shot");
	assert_eq!(tiles.len(), 1);
	assert!(pane.app.ui.has_class(tiles[0], "sf-thumb-ready"), "no placeholder on the way back");
}

/// The lightbox steps through tool results and read galleries in transcript
/// order.
#[test]
fn a_runs_pictures_zoom_as_one_gallery_across_tools_and_replies() {
	let mut pane = Pane::new();
	pane.work = true;
	let pngs = [image_png(160, 100), image_png(300, 100), image_png(100, 300), image_png(80, 80)];
	for (_, wire) in &pngs {
		pane.screen.feed(wire);
	}
	let image = |i: usize| json!({"id": format!("i{i}"), "k": "image", "p": {"blob": pngs[i].0, "alt": format!("t{i}.png")}});
	let reads = |id: &str, i: usize| {
		json!({"id": id, "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": format!("{id}.r"), "k": "col", "p": {"role": "omp.reads"}, "c": [
				{"id": format!("{id}.r.i"), "k": "row", "p": {"role": "omp.reads.images"}, "c": [image(i)]},
			]},
		]})
	};
	let mut shell = bash("t0", "Shoot it", "done");
	shell["c"] = json!([image(0)]);
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		shell,
		reads("g0", 1),
		json!({"id": "t1", "k": "tool", "p": {"name": "eval", "status": "done"}, "c": [
			{"id": "out", "k": "col", "c": [image(2)]},
		]}),
		reads("g1", 3),
		bash("t2", "Compare", "done"),
		answer("a"),
	]);
	let shots = with_class(&pane, "sf-work-shots");
	assert_eq!(shots.len(), 1, "one strip for the run");
	let boxes = pane.app.ui.children(shots[0]).to_vec();
	assert_eq!(boxes.len(), 4);
	pane.app.ui.update(pane.now);
	for (at, &b) in boxes.iter().enumerate() {
		pane.click(b);
		pane.sync();
		let zooms: Vec<(Vec<String>, usize)> = pane
			.view
			.take()
			.into_iter()
			.filter_map(|o| match o {
				Output::Zoom { images, at } => Some((images.into_iter().map(|z| z.name).collect(), at)),
				_ => None,
			})
			.collect();
		let names: Vec<_> = (0..4).map(|i| format!("t{i}.png")).collect();
		assert_eq!(zooms, [(names, at)]);
	}
}

#[test]
fn an_omp_notice_rides_with_the_step_before_it() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		json!({"id": "n", "k": "col", "c": [
			{"id": "n.0", "k": "text", "p": {"role": "omp.notice.ttsr", "text": "Rule applied: rs-lazylock"}},
		]}),
		bash("t1", "Test it", "done"),
		answer("a"),
	]);
	assert_eq!(with_class(&pane, "sf-work-head").len(), 1, "the rule splits no run");
	assert!(folds(&pane, "n"));
}

#[test]
fn a_toast_between_steps_splits_no_run_and_still_shows_once_the_run_folds() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		json!({"id": "s", "k": "toast", "p": {"role": "omp.toast.status", "text": "Fast mode off"}}),
		bash("t1", "Test it", "done"),
		answer("a"),
	]);
	assert_eq!(with_class(&pane, "sf-work-head").len(), 1, "the toast splits no run");
	assert_eq!(toasts(&pane).len(), 1, "it shows over the view all the same");
}

/// Calls as omp sends those of one reply with `display.toolActivity: concise`:
/// in one gapless column.
fn compact(id: &str, calls: &[Value]) -> Value {
	json!({"id": id, "k": "col", "p": {"role": "omp.compact", "gap": "none"}, "c": calls})
}

/// The head and lines stand inside the column, which the window drops once
/// scrolled away.
#[test]
fn a_packed_runs_head_and_lines_come_back_with_its_column() {
	let bash = |id: &str, title: &str| {
		json!({"id": id, "k": "tool", "p": {
			"role": "omp.tool.bash", "title": title, "status": "done", "took": 2000
		}})
	};
	let mut nodes = vec![compact("c", &[bash("t1", "Build it"), bash("t2", "Test it")])];
	nodes.extend((0..200).map(
		|i| json!({"id": format!("a{i}"), "k": "md", "p": {"text": format!("Answer {i}\n\nLine two.")}}),
	));
	let mut pane = Pane::new();
	pane.work = true;
	pane.clip(240.0);
	pane.main(&nodes);
	let shown =
		|pane: &Pane| ["sf-work-head", "sf-work-line"].map(|class| with_class(pane, class).len());
	let first = shown(&pane);
	assert_eq!(first[0], 1, "{first:?}");
	pane.scroll_end();
	pane.fit();
	assert_eq!(shown(&pane), [0, 0], "scrolled away");
	pane.scroll_to(0.0);
	pane.fit();
	assert_eq!(shown(&pane), first, "scrolled back");
}
/// A window scrolled through a long chat holds the heads and lines of the
/// runs in it, not of every run it went past: letting go of the view, as a
/// reconnect does, then costs a window of them.
#[test]
fn runs_scrolled_away_leave_no_heads_or_lines_behind() {
	let nodes: Vec<Value> = (0..40)
		.flat_map(|run| {
			let steps = (0..4)
				.map(move |step| ran(&format!("t{run}.{step}"), &format!("Step {run}.{step}"), "done"));
			steps.chain([answer(&format!("a{run}"))])
		})
		.collect();
	let drawn = |pane: &Pane| {
		["sf-work-head", "sf-work-shots", "sf-work-more", "sf-work-line"]
			.map(|class| with_class(pane, class))
			.concat()
	};
	let mut pane = Pane::new();
	pane.work = true;
	pane.clip(240.0);
	pane.main(&nodes);
	pane.scroll_to(0.0);
	pane.fit();
	let opened = work_line(&pane, "Step 0.1");
	pane.click(opened);
	pane.sync();
	assert!(!folds(&pane, "t0.1"), "the line opens its step");
	let mut seen = Vec::new();
	let mut top = 0.0;
	while top < pane.app.ui.max_scroll(pane.host)[1] {
		pane.scroll_to(top);
		pane.fit();
		seen.extend(drawn(&pane));
		top += 200.0;
	}
	pane.scroll_end();
	pane.fit();
	let shown = drawn(&pane);
	let left = seen
		.iter()
		.filter(|&&el| pane.app.ui.contains(el) && !shown.contains(&el))
		.count();
	assert_eq!(left, 0, "heads and lines kept out of the window");
	// What the user opened is the run's, not its elements': it comes back.
	pane.scroll_to(0.0);
	pane.fit();
	assert!(!folds(&pane, "t0.1"), "the step opened stays open");
	let line = work_line(&pane, "Step 0.1");
	assert_ne!(line, opened, "drawn anew");
	pane.click(line);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert!(folds(&pane, "t0.1"), "a line drawn again folds its step back");
}

#[test]
fn calls_in_a_compact_column_are_steps_of_the_run_around_it() {
	let mut lint = bash("t2", "Lint it", "running");
	lint["c"] = json!([{"id": "t2.out", "k": "text", "p": {"text": "No warnings."}}]);
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		compact("c", &[
			bash("t1", "Test it", "done"),
			json!({"id": "n1", "k": "text", "p": {"role": "omp.tool.spotlight",
				"text": "spotlight: saved 1.2K toks"}}),
			lint,
		]),
	]);
	assert_eq!(with_class(&pane, "sf-work-head").len(), 1, "the column splits no run");
	assert_eq!(packed_lines(&pane), ["Build it", "Test it"]);
	// A call that joins the column is a step too, and so is what follows it.
	pane.frame(json!([
		["set", "t2", {"status": "done"}],
		["add", "t3", "c", null, bash("t3", "Ship it", "done")],
		["add", "t4", "main", null, bash("t4", "Watch it", "done")],
		["add", "a", "main", null, answer("a")],
	]));
	pane.sync();
	// The call that showed whole closes before it folds.
	pane.pass(FOLDED_MS);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(with_class(&pane, "sf-work-head").len(), 1);
	assert_eq!(packed_lines(&pane), ["Build it", "Test it", "Lint it", "Ship it", "Watch it"]);
	for id in ["t0", "t1", "n1", "t2", "t3", "t4"] {
		assert!(folds(&pane, id), "{id} folds with its run");
	}
	// A line opens its own call and no other of the column.
	let line = with_class(&pane, "sf-work-line")[2];
	pane.click(line);
	assert!(!folds(&pane, "t2") && folds(&pane, "t1") && folds(&pane, "t3"));
	// Folded to its head, the run leaves nothing of the column.
	pane.finished = true;
	pane.click(line);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert!(packed_lines(&pane).is_empty());
}

/// Reads as omp sends those of one group with `display.toolActivity: concise`:
/// a row each in one column, their bodies held back.
fn read_group(id: &str, reads: &[&str]) -> Value {
	let read = |id: &&str| {
		let mut call = read_call(
			&json!({"intent": format!("Read {id}"), "collapsible": true, "collapsed": true}),
			false,
		);
		call["id"] = json!(id);
		call
	};
	json!({"id": id, "k": "col", "p": {"role": "omp.tool.read"},
		"c": reads.iter().map(read).collect::<Vec<_>>()})
}

/// The texts of the work fold's lines, in or out of a column.
fn packed_lines(pane: &Pane) -> Vec<String> {
	with_class(pane, "sf-work-line")
		.into_iter()
		.map(|line| pane.child_text(pane.child(line, "sf-work-row"), "sf-work-text"))
		.collect()
}

#[test]
fn reads_in_a_group_column_are_steps_of_the_run_around_it() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		compact("c", &[bash("t1", "Test it", "done"), read_group("g", &["r1", "r2"])]),
		read_group("h", &["r3"]),
		bash("t2", "Ship it", "running"),
	]);
	assert_eq!(with_class(&pane, "sf-work-head").len(), 1, "no column splits the run");
	// A read joins the packed group while the run goes on.
	let joined = read_group("x", &["r5"])["c"][0].clone();
	pane.frame(json!([
		["add", "r5", "g", null, joined],
		["set", "t2", {"status": "done"}],
		["add", "a", "main", null, answer("a")],
	]));
	pane.sync();
	pane.pass(FOLDED_MS);
	pane.sync();
	pane.pass(FOLDED_MS);
	let head = with_class(&pane, "sf-work-head");
	assert_eq!(head.len(), 1);
	pane.click(head[0]);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(packed_lines(&pane), [
		"Build it", "Test it", "Read r1", "Read r2", "Read r5", "Read r3", "Ship it"
	]);
	for id in ["t0", "t1", "r1", "r2", "r5", "r3", "t2"] {
		assert!(folds(&pane, id), "{id} folds with its run");
		if let Some(el) = pane.el(id) {
			assert!(!pane.app.ui.node(el).layout().has_box, "{id} takes no room");
		}
	}
	// A packed read's line asks for its own body and shows it without the
	// read's head.
	pane.events();
	pane.click(with_class(&pane, "sf-work-line")[3]);
	pane.sync();
	assert_eq!(pane.events(), [json!({"ev": "toggle", "id": "r2", "collapsed": false, "sf": "s1"})]);
	assert!(!folds(&pane, "r2") && folds(&pane, "r1") && folds(&pane, "r5"));
	let tool = pane.el("r2").expect("drawn");
	let title = pane.child(tool, "sf-tool-head");
	pane.pass(FOLDED_MS);
	assert!(!pane.app.ui.node(title).layout().has_box, "the line is its head");
}

/// A run starting in a read group seats its head there, and a group omp hides
/// adds no step.
#[test]
fn a_run_starts_in_a_read_group_and_passes_over_a_hidden_one() {
	let mut hidden = read_group("h", &["r3"]);
	hidden["p"]["hidden"] = json!(true);
	for first in [
		read_group("g", &["r1", "r2"]),
		compact("c", &[read_group("g", &["r1", "r2"]), bash("t1", "Test it", "done")]),
	] {
		let packed = first["id"] == "c";
		let mut pane = Pane::new();
		pane.work = true;
		pane.main(&[
			json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
			first,
			hidden.clone(),
			bash("t2", "Ship it", "done"),
			answer("a"),
		]);
		assert_eq!(with_class(&pane, "sf-work-head").len(), 1);
		let mut lines = vec!["Read r1", "Read r2"];
		lines.extend(packed.then_some("Test it"));
		lines.push("Ship it");
		assert_eq!(packed_lines(&pane), lines);
	}
}

#[test]
fn a_line_asks_for_the_body_its_call_holds_back() {
	let mut pane = Pane::new();
	pane.work = true;
	let mut held = bash("t0", "Build it", "done");
	held["p"]["collapsible"] = json!(true);
	held["p"]["collapsed"] = json!(true);
	pane.main(&[held, bash("t1", "Test it", "done"), answer("a")]);
	let line = work_line(&pane, "Test it");
	pane.click(line);
	assert_eq!(pane.events(), Vec::<Value>::new(), "it has no more to show");
	let line = work_line(&pane, "Build it");
	pane.click(line);
	pane.sync();
	assert_eq!(pane.events(), [json!({"ev": "toggle", "id": "t0", "collapsed": false, "sf": "s1"})]);
	// The body the program sends shows under the line.
	pane.frame(json!([
		["set", "t0", {"collapsed": false}],
		["add", "t0.out", "t0", null, {"id": "t0.out", "k": "text", "p": {"text": "No warnings."}}],
	]));
	pane.sync();
	assert!(!folds(&pane, "t0") && pane.el("t0.out").is_some());
}

#[test]
fn a_reveal_shows_the_folded_step_it_scrolls_to() {
	// acpchat's roster jumps to a subagent's card in a finished run.
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		bash("t1", "Test it", "done"),
		answer("a"),
	]);
	let (t0, t1) = (pane.el("t0").expect("drawn"), pane.el("t1").expect("drawn"));
	assert!(pane.app.ui.has_class(t0, "sf-folded"));
	pane.frame(json!([["reveal", "t0", "start"]]));
	pane.sync();
	pane.pass(FOLDED_MS);
	let ui = &pane.app.ui;
	assert!(ui.has_class(t0, "sf-work-open") && !ui.has_class(t0, "sf-folded"));
	assert!(ui.has_class(t1, "sf-folded"), "only its step opens");
}

#[test]
fn opening_a_step_keeps_a_tools_preview_and_folding_it_back_closes_what_its_button_opened() {
	let mut pane = Pane::new();
	pane.work = true;
	let mut previewed = run_tool(true);
	previewed["p"]["intent"] = json!("Build it");
	let mut shut = bash("t1", "Test it", "done");
	shut["p"]["collapsible"] = json!(true);
	shut["p"]["collapsed"] = json!(true);
	shut["c"] = json!([{"id": "t1.out", "k": "ansi", "p": {"text": "ok"}}]);
	pane.main(&[json!({"id": "q", "k": "md", "p": {"text": "Why?"}}), previewed, shut, answer("a")]);
	pane.click(with_class(&pane, "sf-work-head")[0]);
	pane.sync();
	pane.pass(FOLDED_MS);
	let line = work_line(&pane, "Build it");
	pane.click(line);
	pane.sync();
	let tool = pane.el("t").expect("drawn");
	assert!(pane.app.ui.has_class(tool, "sf-work-open"));
	assert!(pane.app.ui.has_class(tool, "collapsed"), "a tool folded to its preview keeps it");
	assert!(pane.code_clamped("t.in"));
	assert_eq!(pane.ansi_more("t.out").as_deref(), Some("Expand"));
	pane.click(work_line(&pane, "Test it"));
	pane.sync();
	pane.pass(FOLDED_MS);
	let t1 = pane.el("t1").expect("drawn");
	assert!(!pane.app.ui.has_class(t1, "collapsed"), "one folded shut opens");
	// The preview's button opens the tool whole; folding the step closes it.
	let more = pane.child(pane.el("t.out").expect("drawn"), "sf-ansi-more");
	pane.click(more);
	pane.sync();
	assert!(!pane.app.ui.has_class(tool, "collapsed"));
	assert!(!pane.code_clamped("t.in") && pane.ansi_more("t.out").is_none());
	pane.click(line);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert!(pane.app.ui.has_class(tool, "sf-folded"));
	assert!(pane.app.ui.has_class(tool, "collapsed"), "the fold back closes it");
}

#[test]
fn rewind_opens_work_and_picks_its_items_individually() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.thoughts = false;
	let mut blocks: Vec<_> = (0..8)
		.map(|i| {
			let mut call = bash(&format!("t{i}"), &format!("Step {i}"), "done");
			call["p"]["actions"] = json!({"click":"rewind-pick"});
			call
		})
		.collect();
	let mut thinking =
		thought("thought", "omp.thinking", "**First**\n\nSome detail.\n\n**Second**\n\nMore detail.");
	thinking["p"]["mark"] = json!("pick");
	thinking["p"]["actions"] = json!({"click":"rewind-pick"});
	blocks.push(json!({"id":"reply","k":"col","p":{"role":"omp.assistant"},"c":[thinking,
		{"id":"answer","k":"md","p":{"text":"Done."}}]}));
	pane.main(&blocks);
	assert!(!all(&pane, ".sf-work-more").is_empty(), "the live chat groups its work");

	pane
		.screen
		.feed(&apc("o", &json!({"id":"s2","mode":"screen","role":"omp.rewind"})));
	pane.screen.feed(&apc(
		"f",
		&json!({"sf":"s2","s":1,"ops":[
			["add","main","s2",null,{"id":"main","k":"col","c":blocks}]
		]}),
	));
	pane.sync();
	assert!(all(&pane, ".sf-work-more, .sf-work-head").is_empty());
	let picks = |pane: &Pane| all(pane, "[data-mark='pick']");
	assert_eq!(picks(&pane), [pane.el("thought").unwrap()]);
	let body = pane.el("thought/body").unwrap();
	assert!(pane.app.ui.rect(body).raw().h > 0.0, "the recorded thought reads open");
	pane.click(body);
	pane.sync();
	assert!(
		pane
			.events()
			.iter()
			.any(|e| e["act"] == "rewind-pick" && e["id"] == "thought")
	);

	// A call that the live chat hid behind +N is a pickable target in rewind.
	pane.click_id("t1");
	assert!(
		pane
			.events()
			.iter()
			.any(|e| e["act"] == "rewind-pick" && e["id"] == "t1")
	);
	pane.screen.feed(&apc(
		"f",
		&json!({"sf":"s2","s":2,"ops":[
			["set","thought",{"mark":"drop"}],["set","t1",{"mark":"pick"}]
		]}),
	));
	pane.sync();
	assert_eq!(picks(&pane), [pane.el("t1").unwrap()]);
}

#[test]
fn a_cancelled_run_folds_its_last_step_at_once() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		bash("t1", "Test it", "running"),
	]);
	assert!(
		pane
			.app
			.ui
			.has_class(pane.el("t1").expect("drawn"), "sf-work-now"),
		"the call running shows whole"
	);
	// The user cancels: omp cuts the call and labels the abort.
	pane.frame(json!([
		["set", "t1", {"status": "cancelled"}],
		["add", "x", "main", null, {"id": "x", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "x.0", "k": "text", "p": {"role": "omp.assistant.abort",
				"spans": [{"t": "Operation aborted", "s": "error"}]}},
		]}],
	]));
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), ["Build it", "Test it"], "nothing works on it: it folds");
	let ui = &pane.app.ui;
	assert!(ui.has_class(pane.el("t1").expect("drawn"), "sf-folded"));
	let head = with_class(&pane, "sf-work-head")[0];
	assert!(!ui.has_class(head, "working"));
}

#[test]
fn archived_work_at_end_of_transcript_never_reads_as_working() {
	for status in ["done", "error"] {
		let mut pane = Pane::new();
		pane.work = true;
		pane.screen.feed(&apc(
			"o",
			&json!({"id": "s1", "mode": "inline", "role": "omp.session.archive", "chat": true}),
		));
		pane.main(&[bash("t0", "Verify it", status)]);
		let head = with_class(&pane, "sf-work-head")[0];
		assert_eq!(pane.child_text(head, "sf-work-label"), "Worked");
		assert!(!pane.app.ui.has_class(head, "working"));
		assert_eq!(work_lines(&pane), ["Verify it"]);
	}
}

#[test]
fn a_run_folds_once_its_answer_finishes_or_its_turn_is_cut_or_ends() {
	let mut pane = Pane::new();
	pane.work = true;
	// The last head's label, and whether it reads the agent still working.
	let reads = |pane: &Pane| {
		let head = *with_class(pane, "sf-work-head").last().expect("a head");
		(pane.child_text(head, "sf-work-label"), pane.app.ui.has_class(head, "working"))
	};
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		bash("t1", "Test it", "done"),
		json!({"id": "x", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "x.md", "k": "md", "p": {"text": "It", "stream": true}},
		]}),
	]);
	assert_eq!(work_lines(&pane), ["Build it"], "an answer still streaming folds nothing");
	assert_eq!(reads(&pane), ("Working".to_owned(), true), "the agent still works on it");
	pane.frame(json!([["set", "x.md", {"text": "It builds.", "stream": null}]]));
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(
		work_lines(&pane),
		["Build it", "Test it"],
		"the finished answer folds it to its lines"
	);
	assert_eq!(reads(&pane), ("Worked".to_owned(), false));
	assert!(
		pane
			.app
			.ui
			.has_class(pane.el("t1").expect("drawn"), "sf-folded")
	);
	// The next turn's answer is interrupted: omp draws no label, it marks the
	// reply, and the call the reply was writing stays cancelled.
	pane.frame(json!([
		["add", "p2", "main", null, {"id": "p2", "k": "card", "p": {"role": "omp.user"}, "c": [
			{"id": "p2.md", "k": "md", "p": {"text": "Ship it"}},
		]}],
		["add", "t2", "main", null, bash("t2", "Tag it", "done")],
		["add", "t3", "main", null, bash("t3", "Push it", "done")],
		["add", "y", "main", null, {"id": "y", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "y.md", "k": "md", "p": {"text": "Now the", "stream": true}},
		]}],
	]));
	pane.sync();
	assert_eq!(work_lines(&pane), ["Build it", "Test it", "Tag it"]);
	pane.frame(json!([
		["set", "y", {"interrupted": true}],
		["set", "y.md", {"stream": null}],
		["add", "t4", "main", null, bash("t4", "Write it", "cancelled")],
	]));
	pane.sync();
	pane.pass(FOLDED_MS);
	let cut = ["Build it", "Test it", "Tag it", "Push it", "Write it"];
	assert_eq!(
		work_lines(&pane),
		cut,
		"the interrupted run folds, and the call it cut is a run of its own, folded too"
	);
	assert_eq!(reads(&pane), ("Worked".to_owned(), false), "nothing works on the cut call");
	pane.frame(json!([["add", "p3", "main", null, {"id": "p3", "k": "card",
		"p": {"role": "omp.user"}, "c": [{"id": "p3.md", "k": "md", "p": {"text": "Go on"}}]}]]));
	pane.sync();
	assert_eq!(work_lines(&pane), cut, "the prompt changes none of it");
	// A lone call shows whole while it runs, under a head of its own.
	pane.frame(json!([["add", "t5", "main", null, bash("t5", "Push again", "running")]]));
	pane.sync();
	assert_eq!(work_lines(&pane), cut);
	assert_eq!(reads(&pane), ("Working".to_owned(), true));
	assert!(
		pane
			.app
			.ui
			.has_class(pane.el("t5").expect("drawn"), "sf-work-now")
	);
	// A turn ending on its calls leaves its footer in an empty reply: done.
	pane.frame(json!([
		["set", "t5", {"status": "done"}],
		["add", "z", "main", null, {"id": "z", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "z.usage", "k": "row", "p": {"role": "omp.turn.usage"}},
		]}],
	]));
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(reads(&pane), ("Worked".to_owned(), false), "the turn's footer ends it");
	assert!(work_lines(&pane).ends_with(&["Push again".to_owned()]), "its call folds to a line");
	assert!(
		pane
			.app
			.ui
			.has_class(pane.el("t5").expect("drawn"), "sf-folded")
	);
}

#[test]
fn a_lone_call_between_answers_shows_whole_while_it_runs_then_folds_under_its_head() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		answer("a0"),
		bash("t0", "Count it", "running"),
	]);
	let ui = &pane.app.ui;
	let call = pane.el("t0").expect("drawn");
	assert!(ui.has_class(call, "sf-work-now") && !ui.has_class(call, "sf-folded"));
	assert_eq!(with_class(&pane, "sf-work-head").len(), 1, "it heads a run of its own");
	pane.frame(json!([
		["set", "t0", {"status": "done"}],
		["add", "a1", "main", null, answer("a1")],
	]));
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), ["Count it"], "the agent went on: it folds to its line");
	assert!(pane.app.ui.has_class(call, "sf-folded"));
}

#[test]
fn a_run_holds_no_lone_step_under_its_head() {
	let mut pane = Pane::new();
	pane.work = true;
	let mut blocks = vec![json!({"id": "q", "k": "md", "p": {"text": "Why?"}})];
	blocks.extend((0..6).map(|i| bash(&format!("t{i}"), &format!("Step {i}"), "done")));
	blocks.push(answer("a"));
	pane.main(&blocks);
	let every: Vec<String> = (0..6).map(|i| format!("Step {i}")).collect();
	assert_eq!(work_lines(&pane), every, "holding one step would save no line");
	assert!(with_class(&pane, "sf-work-more").is_empty(), "no \"+1\"");
}

/// A question, `n` done bash calls ("Step 0", "Step 1", ...) and the answer
/// that ends their run.
fn finished_run(n: usize) -> Vec<Value> {
	let mut blocks = vec![json!({"id": "q", "k": "md", "p": {"text": "Why?"}})];
	blocks.extend((0..n).map(|i| bash(&format!("t{i}"), &format!("Step {i}"), "done")));
	blocks.push(answer("a"));
	blocks
}

#[test]
fn fold_finished_reads_a_finished_run_as_its_head_and_held_steps_until_the_head_lists_them() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.finished = true;
	let mut blocks = finished_run(10);
	// Step 1's line opens its output.
	blocks[2] = ran("t1", "Step 1", "done");
	pane.main(&blocks);
	let every: Vec<String> = (0..10).map(|i| format!("Step {i}")).collect();
	assert!(work_lines(&pane).is_empty(), "no step reads a line under a finished run");
	let head = with_class(&pane, "sf-work-head")[0];
	let more = with_class(&pane, "sf-work-more")[0];
	{
		let ui = &pane.app.ui;
		let region = ui.children(ui.parent(head).expect("seated"));
		let at = |el: NodeId| region.iter().position(|&c| c == el);
		assert_eq!(at(head).map(|i| i + 1), at(more), "its icons sit right under the head");
		assert_eq!(pane.child_text(more, "sf-work-more-count"), "+10");
		for i in 0..10 {
			assert!(folds(&pane, &format!("t{i}")), "t{i} folds into the head");
		}
	}
	// The head lists every step, and folds them back to itself.
	pane.click(head);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), every);
	assert!(pane.app.ui.parent(more).is_none(), "it holds nothing while every step shows");
	pane.click(head);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert!(work_lines(&pane).is_empty());
	assert!(pane.app.ui.parent(more).is_some(), "it holds every step again");
	assert_eq!(pane.child_text(more, "sf-work-more-count"), "+10");
	// A click on what it holds lists them too.
	pane.click(more);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), every);
	// A step the user opened stays open once the run folds back.
	pane.click(work_line(&pane, "Step 1"));
	pane.sync();
	pane.click(head);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), ["Step 1"]);
	assert_eq!(pane.child_text(more, "sf-work-more-count"), "+9");
	let tool = pane.el("t1").expect("drawn");
	let ui = &pane.app.ui;
	assert!(ui.has_class(tool, "sf-work-open") && !ui.has_class(tool, "sf-folded"));
}

#[test]
fn fold_finished_leaves_a_working_run_and_the_switch_off_as_they_were() {
	// Off, a finished run shows the lines of its last five steps.
	let mut off = Pane::new();
	off.work = true;
	off.main(&finished_run(7));
	assert_eq!(work_lines(&off), (2..7).map(|i| format!("Step {i}")).collect::<Vec<_>>());
	let more = with_class(&off, "sf-work-more")[0];
	assert_eq!(off.child_text(more, "sf-work-more-count"), "+2");
	// Turned on, it folds to its head at once.
	off.finished = true;
	off.sync();
	off.pass(FOLDED_MS);
	assert!(work_lines(&off).is_empty());
	let more = with_class(&off, "sf-work-more")[0];
	assert_eq!(off.child_text(more, "sf-work-more-count"), "+7");
	// On, a run the agent works on shows its last steps as before.
	let mut pane = Pane::new();
	pane.work = true;
	pane.finished = true;
	let mut blocks = vec![json!({"id": "q", "k": "md", "p": {"text": "Why?"}})];
	blocks.extend((0..6).map(|i| bash(&format!("t{i}"), &format!("Step {i}"), "done")));
	blocks.push(bash("t6", "Step 6", "running"));
	pane.main(&blocks);
	assert_eq!(work_lines(&pane), ["Step 2", "Step 3", "Step 4", "Step 5"]);
	assert!(
		pane
			.app
			.ui
			.has_class(pane.el("t6").expect("drawn"), "sf-work-now"),
		"the step running shows whole"
	);
	let more = with_class(&pane, "sf-work-more")[0];
	assert_eq!(pane.child_text(more, "sf-work-more-count"), "+2");
	// Once the agent answers, the run folds to its head.
	pane.frame(json!([
		["set", "t6", {"status": "done"}],
		["add", "a", "main", null, answer("a")],
	]));
	pane.sync();
	pane.pass(FOLDED_MS);
	assert!(work_lines(&pane).is_empty());
	assert_eq!(pane.child_text(more, "sf-work-more-count"), "+7");
}

#[test]
fn fold_finished_keeps_a_lone_step_as_its_line_and_a_reveal_still_shows_what_it_holds() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.finished = true;
	pane.main(&finished_run(1));
	assert_eq!(work_lines(&pane), ["Step 0"], "holding one step would save no line");
	assert!(with_class(&pane, "sf-work-more").is_empty(), "no \"+1\"");
	// With every step but one opened, the one left keeps its line too.
	let mut pane = Pane::new();
	pane.work = true;
	pane.finished = true;
	let mut blocks = finished_run(3);
	blocks[1] = ran("t0", "Step 0", "done");
	blocks[2] = ran("t1", "Step 1", "done");
	pane.main(&blocks);
	let head = with_class(&pane, "sf-work-head")[0];
	pane.click(head);
	pane.sync();
	pane.pass(FOLDED_MS);
	pane.click(work_line(&pane, "Step 0"));
	pane.sync();
	pane.click(work_line(&pane, "Step 1"));
	pane.sync();
	pane.click(head);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), ["Step 0", "Step 1", "Step 2"]);
	assert!(with_class(&pane, "sf-work-more").is_empty(), "no \"+1\"");
	let mut pane = Pane::new();
	pane.work = true;
	pane.finished = true;
	pane.main(&finished_run(2));
	assert!(folds(&pane, "t0") && folds(&pane, "t1"));
	pane.frame(json!([["reveal", "t0", "start"]]));
	pane.sync();
	pane.pass(FOLDED_MS);
	let t0 = pane.el("t0").expect("drawn");
	let ui = &pane.app.ui;
	assert!(ui.has_class(t0, "sf-work-open") && !ui.has_class(t0, "sf-folded"));
	assert!(folds(&pane, "t1"), "only its step opens");
	assert_eq!(work_lines(&pane), ["Step 0", "Step 1"], "the run lines up every step");
}

#[test]
fn a_growing_run_shows_its_last_step_whole_under_the_lines_of_the_four_before() {
	let mut pane = Pane::new();
	pane.work = true;
	let mut blocks = vec![json!({"id": "q", "k": "md", "p": {"text": "Why?"}})];
	blocks.extend((0..6).map(|i| bash(&format!("t{i}"), &format!("Step {i}"), "done")));
	// Step 1's line opens its output.
	blocks[2] = ran("t1", "Step 1", "done");
	blocks.push(bash("t6", "Step 6", "running"));
	pane.main(&blocks);
	assert_eq!(work_lines(&pane), ["Step 2", "Step 3", "Step 4", "Step 5"]);
	assert!(
		!pane.app.ui.nodes.iter().any(|(id, _)| {
			pane.app.ui.has_class(id, "sf-work-row") && !pane.app.ui.is_attached(id)
		}),
		"mounting a closed run must not build the rows its head holds out of sight"
	);
	// A line under the head says what it holds: one kind of step, two of them.
	let more = with_class(&pane, "sf-work-more")[0];
	{
		let ui = &pane.app.ui;
		let head = with_class(&pane, "sf-work-head")[0];
		let first = work_line(&pane, "Step 2");
		let region = ui.children(ui.parent(head).expect("seated"));
		let at = |el: NodeId| region.iter().position(|&c| c == el);
		assert_eq!(at(head).map(|i| i + 1), at(more), "right under the head");
		assert!(at(more) < at(first), "over the lines that show");
		assert_eq!(pane.child_text(more, "sf-work-more-count"), "+2");
		let kinds = ui
			.children(more)
			.iter()
			.filter(|&&c| ui.has_class(c, "sf-work-more-ic") && !ui.has_class(c, "sf-hidden"))
			.count();
		assert_eq!(kinds, 1);
		assert!(ui.has_class(pane.child(head, "sf-work-spot"), "sf-hidden"), "no note, no star");
	}
	{
		let ui = &pane.app.ui;
		let now = pane.el("t6").expect("drawn");
		assert!(!ui.has_class(now, "sf-folded"), "the step running shows whole");
		assert!(ui.has_class(now, "sf-work-now"));
		for i in 0..6 {
			assert!(folds(&pane, &format!("t{i}")), "t{i} shows as a line or not at all");
		}
	}
	// The head lines up every step.
	let head = with_class(&pane, "sf-work-head")[0];
	pane.click(head);
	pane.sync();
	assert_eq!(work_lines(&pane), (0..6).map(|i| format!("Step {i}")).collect::<Vec<_>>());
	assert!(pane.app.ui.parent(more).is_some(), "what it held closes where it stands");
	pane.pass(FOLDED_MS);
	assert!(pane.app.ui.parent(more).is_none(), "it holds nothing now, nor takes a line");
	// Folded back, a click on what the head holds lines it up too.
	pane.click(head);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), ["Step 2", "Step 3", "Step 4", "Step 5"]);
	assert!(pane.app.ui.parent(more).is_some(), "it holds two again");
	pane.click(more);
	pane.sync();
	assert_eq!(work_lines(&pane), (0..6).map(|i| format!("Step {i}")).collect::<Vec<_>>());
	pane.pass(FOLDED_MS);
	assert!(pane.app.ui.parent(more).is_none());
	// A line opens its step under it, and folds it back.
	pane.click(work_line(&pane, "Step 1"));
	pane.sync();
	let tool = pane.el("t1").expect("drawn");
	assert!(!pane.app.ui.has_class(tool, "sf-folded"), "the line opens its step");
	assert!(pane.app.ui.has_class(tool, "sf-work-open"));
	pane.click(work_line(&pane, "Step 1"));
	pane.sync();
	assert!(!pane.app.ui.has_class(tool, "sf-folded"), "it closes before it folds");
	pane.pass(FOLDED_MS);
	assert!(pane.app.ui.has_class(tool, "sf-folded"), "the line folds it back");
	// The next step arriving makes the one before it a line: shown whole, it
	// squishes into it before it folds.
	pane.frame(json!([["add", "t7", "main", null, bash("t7", "Step 7", "running")]]));
	pane.sync();
	assert!(work_lines(&pane).ends_with(&["Step 6".to_owned()]), "{:?}", work_lines(&pane));
	let squished = pane.el("t6").expect("drawn");
	assert!(!pane.app.ui.has_class(squished, "sf-folded"), "it does not just disappear");
	assert!(pane.app.ui.attr(squished, "inert").is_some(), "closing, it takes no input");
	pane.pass(FOLDED_MS);
	assert!(pane.app.ui.has_class(squished, "sf-folded"));
	assert!(pane.app.ui.attr(squished, "inert").is_none());
	// The head folds every step back to the last four.
	let head = with_class(&pane, "sf-work-head")[0];
	pane.click(head);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), ["Step 3", "Step 4", "Step 5", "Step 6"]);
	assert!(
		pane
			.app
			.ui
			.has_class(pane.el("t7").expect("drawn"), "sf-work-now")
	);
}

#[test]
fn lines_out_of_view_while_the_chat_style_changes_come_back_in_the_new_look() {
	let mut pane = Pane::new();
	pane.work = true;
	let mut blocks = vec![json!({"id": "q", "k": "md", "p": {"text": "Why?"}})];
	blocks.extend((0..6).map(|i| bash(&format!("t{i}"), &format!("Step {i}"), "done")));
	// Growing, the run shows lines for t1..t4; finished, it takes them out.
	pane.main(&blocks);
	pane.frame(json!([["add", "a", "main", null, answer("a")]]));
	pane.sync();
	pane.chat = Chat::Console;
	pane.sync();
	let head = with_class(&pane, "sf-work-head")[0];
	pane.click(head);
	pane.sync();
	let texts = work_lines(&pane);
	let ui = &mut pane.app.ui;
	let lines: Vec<NodeId> = ui
		.children(ui.children(pane.host)[0])
		.iter()
		.copied()
		.filter(|&c| ui.has_class(c, "sf-work-line"))
		.collect();
	let heights: Vec<f32> = lines.iter().map(|&l| ui.rect(l).raw().h).collect();
	assert_eq!(texts.len(), 6);
	assert!(heights.iter().all(|h| (h - heights[0]).abs() < 0.5), "{texts:?} {heights:?}");
}

#[test]
fn a_spotlight_note_reads_as_its_star_and_figure_on_its_steps_line() {
	let mut pane = Pane::new();
	pane.work = true;
	let note = |id: &str, saved: &str| {
		json!({"id": id, "k": "text", "p": {"role": "omp.tool.spotlight", "tone": "accent",
			"spans": [{"t": "\u{f005}", "s": "icon"}, {"t": format!("spotlight: saved {saved} toks")}]}})
	};
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		ran("t0", "Build it", "done"),
		note("n0", "374"),
		note("n1", "1.8K"),
		bash("t1", "Test it", "done"),
		answer("a"),
	]);
	pane.click(with_class(&pane, "sf-work-head")[0]);
	pane.sync();
	pane.pass(FOLDED_MS);
	let line = work_line(&pane, "Build it");
	let row = pane.child(line, "sf-work-row");
	assert_eq!(pane.child_text(row, "sf-work-spot"), "\u{f005}2.2k", "the step's notes sum");
	let other = pane.child(work_line(&pane, "Test it"), "sf-work-row");
	assert!(
		pane
			.app
			.ui
			.has_class(pane.child(other, "sf-work-spot"), "sf-hidden"),
		"no note, no figure"
	);
	// Opened, the step shows its card under the line, which keeps the figure.
	pane.click(line);
	pane.sync();
	let ui = &pane.app.ui;
	assert!(!ui.has_class(pane.el("t0").expect("drawn"), "sf-folded"));
	assert!(work_lines(&pane).contains(&"Build it".to_owned()));
	for id in ["n0", "n1"] {
		assert!(folds(&pane, id), "{id} stays folded");
	}
}

#[test]
fn the_work_heads_full_spotlight_total_changes_star_at_the_notice_threshold() {
	let mut pane = Pane::new();
	pane.work = true;
	let note = |id: &str, tone: &str, words: &str| {
		let mut spans = Vec::new();
		if tone == "accent" {
			spans.push(json!({"t": "\u{f005}", "s": "icon", "fx": "pulse"}));
		}
		spans.push(json!({"t": format!("spotlight: {words}")}));
		json!({"id": id, "k": "text", "p": {"role": "omp.tool.spotlight", "tone": tone,
			"spans": spans}})
	};
	let mut blocks = vec![json!({"id": "q", "k": "md", "p": {"text": "Why?"}})];
	for i in 0..7 {
		blocks.push(bash(&format!("t{i}"), &format!("Step {i}"), "done"));
		match i {
			0 => blocks.extend([
				note("n0", "muted", "held out · would save 374 toks"),
				note("n1", "accent", "saved 1.8K toks"),
			]),
			1 => blocks.push(note("n2", "accent", "saved 815 toks")),
			2 => blocks.push(note("n3", "accent", "reshaped, +15 toks")),
			3 => blocks.push(note("n4", "accent", "saved 7K toks")),
			_ => {},
		}
	}
	blocks.push(bash("t7", "Step 7", "running"));
	pane.main(&blocks);
	assert_eq!(work_lines(&pane), ["Step 3", "Step 4", "Step 5", "Step 6"]);
	let more = with_class(&pane, "sf-work-more")[0];
	assert_eq!(pane.child_text(more, "sf-work-more-count"), "+3");
	let head = with_class(&pane, "sf-work-head")[0];
	let spot = pane.child(head, "sf-work-spot");
	assert!(!pane.app.ui.has_class(spot, "sf-hidden"));
	// 1.8k + 815 − 15 from folded steps, plus 7k from a visible step. The held
	// out note saved nothing.
	assert_eq!(pane.child_text(head, "sf-work-spot"), "\u{f005}9.6k");
	assert_eq!(attr(&pane, spot, "data-tone").as_deref(), Some("accent"), "any applied");

	// Exactly 10k is still a regular star. Crossing it upgrades the glyph
	// even when the displayed count rounds to the same value.
	pane.frame(json!([["add", "n5", "main", null, note("n5", "accent", "saved 400 toks")]]));
	pane.sync();
	assert_eq!(pane.child_text(head, "sf-work-spot"), "\u{f005}10k");
	pane.frame(json!([["add", "n6", "main", null, note("n6", "accent", "saved 1 toks")]]));
	pane.sync();
	assert_eq!(pane.child_text(head, "sf-work-spot"), "\u{f1742}10k");
	pane.frame(json!([["add", "n7", "main", null, note("n7", "accent", "reshaped, +501 toks")]]));
	pane.sync();
	assert_eq!(pane.child_text(head, "sf-work-spot"), "\u{f005}9.5k");

	pane.frame(json!([["add", "a", "main", null, answer("a")]]));
	pane.sync();
	pane.click(head);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert!(with_class(&pane, "sf-work-more").is_empty(), "all steps show");
	assert_eq!(pane.child_text(head, "sf-work-spot"), "\u{f005}9.5k");
}

/// The notes are never mounted: the figure runs the note's action from the
/// document, not from a handler the note never got.
#[test]
fn a_click_on_a_spotlight_figure_runs_its_notes_action_and_keeps_the_step_open() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		ran("t0", "Build it", "done"),
		json!({"id": "n0", "k": "text", "p": {"role": "omp.tool.spotlight", "tone": "accent",
			"actions": {"click": "spotlight"},
			"spans": [{"t": "\u{f005}", "s": "icon"}, {"t": "spotlight: saved 441 toks"}]}}),
		bash("t1", "Test it", "done"),
		answer("a"),
	]);
	pane.click(with_class(&pane, "sf-work-head")[0]);
	pane.sync();
	pane.pass(FOLDED_MS);
	pane.click(work_line(&pane, "Build it"));
	pane.sync();
	pane.pass(FOLDED_MS);
	pane.events();
	let row = pane.child(work_line(&pane, "Build it"), "sf-work-row");
	pane.click(pane.child(row, "sf-work-spot"));
	pane.sync();
	assert_eq!(pane.events(), [json!({"ev": "action", "id": "n0", "act": "spotlight", "sf": "s1"})]);
	pane.pass(FOLDED_MS);
	let ui = &pane.app.ui;
	assert!(!ui.has_class(pane.el("t0").expect("drawn"), "sf-folded"), "the step stays open");
}

/// The role assistive technology can click `el` as, if any.
fn clickable_as(pane: &Pane, el: NodeId) -> Option<Role> {
	let id = a11y::node_id(el);
	let tree = pane.app.ui.accessibility_tree(None);
	let (_, node) = tree.nodes.iter().find(|(at, _)| *at == id)?;
	node.supports_action(Action::Click).then(|| node.role())
}

/// Step `t{i}` with its Spotlight note, keyed `spotlight:c{i}`, saying `words`
/// and offering `actions`.
fn spotlit(i: usize, words: &str, actions: &Value) -> [Value; 2] {
	[
		ran(&format!("t{i}"), &format!("Step {i}"), "done"),
		json!({"id": format!("n{i}"), "k": "text", "p": {"role": "omp.tool.spotlight",
			"tone": "accent", "key": format!("spotlight:c{i}"), "actions": actions,
			"spans": [{"t": "\u{f005}", "s": "icon"}, {"t": format!("spotlight: {words}")}]}}),
	]
}

#[test]
fn a_click_on_the_work_heads_spotlight_total_names_all_the_runs_notes() {
	let mut pane = Pane::new();
	pane.work = true;
	let run = json!({"click": "spotlight", "run": "spotlight.run"});
	let mut blocks = vec![json!({"id": "q", "k": "md", "p": {"text": "Why?"}})];
	// The first note's original is gone, the last has no figure to add.
	blocks.extend(spotlit(0, "saved 200 toks", &json!({"click": "spotlight"})));
	blocks.extend(spotlit(1, "saved 500 toks", &run));
	blocks.extend(spotlit(2, "reshaped, +100 toks", &run));
	blocks.extend(spotlit(3, "held out · would save 900 toks", &run));
	blocks.extend(spotlit(4, "held out", &run));
	blocks.push(answer("a"));
	pane.main(&blocks);
	pane.pass(FOLDED_MS);
	let head = with_class(&pane, "sf-work-head")[0];
	let spot = pane.child(head, "sf-work-spot");
	assert_eq!(pane.child_text(spot, "sf-work-spot-count"), "600", "what was held out is apart");
	assert_eq!(attr(&pane, spot, "role").as_deref(), Some("button"));
	assert_eq!(attr(&pane, spot, "aria-label").as_deref(), Some("Spotlight 600"));
	let label = pane.child(head, "sf-work-label");
	let name = attr(&pane, label, "aria-label").expect("named");
	assert!(!name.contains("Spotlight"), "the button alone says the count: {name}");
	let unfolded = |pane: &Pane| attr(pane, label, "aria-expanded");
	assert_eq!(unfolded(&pane).as_deref(), Some("false"));
	pane.events();

	let opened = json!({"ev": "action", "id": "n1", "act": "spotlight.run", "sf": "s1", "value":
		r#"["spotlight:c0","spotlight:c1","spotlight:c2","spotlight:c3","spotlight:c4"]"#});
	pane.click(spot);
	pane.sync();
	assert_eq!(pane.events(), std::slice::from_ref(&opened));
	pane.app.ui.focus(spot);
	pane.key(stencil_ui::Key::Enter);
	pane.sync();
	assert_eq!(pane.events(), [opened]);
	pane.pass(FOLDED_MS);
	assert_eq!(unfolded(&pane).as_deref(), Some("false"), "the run stays folded");

	pane.click(label);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(unfolded(&pane).as_deref(), Some("true"), "a click beside the star unfolds it");
	assert_eq!(pane.events(), [] as [Value; 0]);
}

/// A grouped read held out whole says no count, yet its comparisons open.
#[test]
fn a_run_whose_spotlight_notes_have_no_count_still_opens_its_results() {
	let mut pane = Pane::new();
	pane.work = true;
	let mut blocks = vec![json!({"id": "q", "k": "md", "p": {"text": "Why?"}})];
	blocks.extend(spotlit(0, "held out", &json!({"run": "spotlight.run"})));
	blocks.push(answer("a"));
	pane.main(&blocks);
	pane.pass(FOLDED_MS);
	let head = with_class(&pane, "sf-work-head")[0];
	let spot = pane.child(head, "sf-work-spot");
	assert!(!pane.app.ui.has_class(spot, "sf-hidden"));
	assert_eq!(pane.child_text(head, "sf-work-spot"), "\u{f005}", "a star without a number");
	assert_eq!(attr(&pane, spot, "aria-label").as_deref(), Some("Spotlight"));
	assert_eq!(clickable_as(&pane, spot), Some(Role::Button));
	pane.events();
	pane.click(spot);
	pane.sync();
	assert_eq!(pane.events(), [json!({"ev": "action", "id": "n0", "act": "spotlight.run",
		"sf": "s1", "value": r#"["spotlight:c0"]"#})]);

	pane.frame(json!([["set", "n0", {"actions": {}}]]));
	pane.sync();
	assert!(pane.app.ui.has_class(spot, "sf-hidden"), "nothing to say or open");
	pane.frame(json!([["set", "n0", {"actions": {"run": "spotlight.run"}}]]));
	pane.sync();
	assert!(!pane.app.ui.has_class(spot, "sf-hidden"));
	pane.events();
	pane.click(spot);
	pane.sync();
	assert_eq!(pane.events().len(), 1, "offered again, it opens them once");
}

/// omp's held-out notes say a count but bring no star of their own.
#[test]
fn a_run_whose_spotlight_results_were_all_held_out_shows_a_star_by_its_count() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		ran("t0", "Step 0", "done"),
		json!({"id": "n0", "k": "text", "p": {"role": "omp.tool.spotlight", "tone": "muted",
			"key": "spotlight:c0", "actions": {"click": "spotlight", "run": "spotlight.run"},
			"spans": [{"t": "spotlight: held out · would save 300 toks"}]}}),
		answer("a"),
	]);
	pane.pass(FOLDED_MS);
	let head = with_class(&pane, "sf-work-head")[0];
	let spot = pane.child(head, "sf-work-spot");
	assert_eq!(clickable_as(&pane, spot), Some(Role::Button));
	assert_eq!(pane.child_text(head, "sf-work-spot"), "\u{f005}300");
	let icon = pane.child(spot, "sf-work-spot-icon");
	assert!(!pane.app.ui.has_class(icon, "sf-hidden"), "the star shows");
}

/// A step can carry held-out and applied notes together: its line and the head
/// of a run without others count them alike.
#[test]
fn a_steps_spotlight_figure_leaves_out_what_was_held_out_as_the_heads_does() {
	for (second, figure) in [("saved 1.8K toks", "1.8k"), ("held out · would save 400 toks", "700")]
	{
		let mut pane = Pane::new();
		pane.work = true;
		let [step, held] = spotlit(0, "held out · would save 300 toks", &json!({}));
		let [_, second] = spotlit(1, second, &json!({}));
		pane.main(&[
			json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
			step,
			held,
			second,
			answer("a"),
		]);
		let head = with_class(&pane, "sf-work-head")[0];
		let row = pane.child(work_line(&pane, "Step 0"), "sf-work-row");
		for at in [head, row] {
			let spot = pane.child(at, "sf-work-spot");
			assert_eq!(pane.child_text(spot, "sf-work-spot-count"), figure);
		}
	}
}

#[test]
fn the_spotlight_total_adds_up_exact_counts_when_the_notes_have_them() {
	let mut pane = Pane::new();
	pane.work = true;
	let mut blocks = vec![json!({"id": "q", "k": "md", "p": {"text": "Why?"}})];
	for i in 0..2 {
		let [step, mut note] = spotlit(i, "saved 1.6K toks", &json!({}));
		note["p"]["aria"] = json!("spotlight: saved 1,550 toks");
		blocks.extend([step, note]);
	}
	blocks.push(answer("a"));
	pane.main(&blocks);
	let spot = pane.child(with_class(&pane, "sf-work-head")[0], "sf-work-spot");
	assert_eq!(pane.child_text(spot, "sf-work-spot-count"), "3.1k", "not 3.2k");
}

#[test]
fn the_spotlight_total_of_a_run_still_working_takes_clicks_as_notes_arrive() {
	let mut pane = Pane::new();
	pane.work = true;
	let run = json!({"click": "spotlight", "run": "spotlight.run"});
	let mut blocks = vec![json!({"id": "q", "k": "md", "p": {"text": "Why?"}})];
	for i in 0..8 {
		blocks.extend(spotlit(i, "saved 100 toks", &run));
	}
	blocks.push(bash("t8", "Step 8", "running"));
	pane.main(&blocks);
	let head = with_class(&pane, "sf-work-head")[0];
	assert!(pane.app.ui.has_class(head, "working"));
	let [_, late] = spotlit(8, "saved 50 toks", &run);
	pane.frame(json!([["add", "n8", "main", null, late]]));
	pane.sync();
	pane.events();
	pane.click(pane.child(head, "sf-work-spot"));
	pane.sync();
	let events = pane.events();
	let keys: Vec<String> = (0..9).map(|i| format!("spotlight:c{i}")).collect();
	assert_eq!(events.len(), 1);
	assert_eq!(events[0]["value"], json!(json!(keys).to_string()), "held steps' notes too");
}

/// An omp that offers no results for the run (older, or their originals are
/// gone) leaves the total a part of the head.
#[test]
fn a_spotlight_total_without_results_to_open_folds_with_the_head() {
	let mut pane = Pane::new();
	pane.work = true;
	let run = json!({"click": "spotlight", "run": "spotlight.run"});
	let mut blocks = vec![json!({"id": "q", "k": "md", "p": {"text": "Why?"}})];
	blocks.extend(spotlit(0, "saved 200 toks", &run));
	blocks.push(answer("a"));
	pane.main(&blocks);
	pane.pass(FOLDED_MS);
	let head = with_class(&pane, "sf-work-head")[0];
	let spot = pane.child(head, "sf-work-spot");
	assert!(pane.app.ui.has_class(spot, "sf-act"));
	assert_eq!(clickable_as(&pane, spot), Some(Role::Button));
	let label = pane.child(head, "sf-work-label");
	let named = |pane: &Pane| {
		attr(pane, label, "aria-label")
			.expect("named")
			.ends_with("Spotlight 200")
	};
	assert!(!named(&pane), "the button says the count");

	pane.frame(json!([["set", "n0", {"actions": {"click": "spotlight"}}]]));
	pane.sync();
	assert!(!pane.app.ui.has_class(spot, "sf-act"));
	assert_eq!(attr(&pane, spot, "role"), None);
	assert_eq!(clickable_as(&pane, spot), None, "no click target beside the head's");
	assert_eq!(clickable_as(&pane, label), Some(Role::Button));
	assert!(named(&pane), "the head says the same count now");
	let unfolded = |pane: &Pane| attr(pane, label, "aria-expanded");
	assert_eq!(unfolded(&pane).as_deref(), Some("false"));
	pane.events();
	pane.click(spot);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(unfolded(&pane).as_deref(), Some("true"), "the click unfolds the run");
	assert_eq!(pane.events(), [] as [Value; 0]);
}

#[test]
fn thoughts_closing_a_commentary_open_the_next_run_in_its_reply() {
	let commentary = |role: &str| {
		json!({"id": "c", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "c.md", "k": "md", "p": {"text": "Built; testing next."}},
			thought("c.k0", role, "**Picking the tests**"),
		]})
	};
	let mut pane = Pane::new();
	pane.work = true;
	// Still thinking past its words: the run before is done, the next works.
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		commentary("omp.thinking.live"),
	]);
	let heads = with_class(&pane, "sf-work-head");
	assert_eq!(heads.len(), 2, "the commentary ends one run and its thoughts open the next");
	let ui = &pane.app.ui;
	assert!(!ui.has_class(heads[0], "working") && ui.has_class(heads[1], "working"));
	// It thought, then went on with calls.
	let mut ops = vec![json!(["set", "c.k0", {"role": "omp.thinking"}])];
	ops.extend(
		[bash("t1", "Test it", "done"), bash("t2", "Lint it", "done"), answer("a")]
			.into_iter()
			.map(|node| json!(["add", node["id"].clone(), "main", null, node])),
	);
	pane.frame(Value::Array(ops));
	pane.sync();
	pane.pass(FOLDED_MS);
	let heads = with_class(&pane, "sf-work-head");
	assert_eq!(heads.len(), 2, "the calls after the thoughts join their run");
	let ui = &pane.app.ui;
	let reply = pane.el("c").expect("drawn");
	let kids = ui.children(reply);
	let at = |el: NodeId| kids.iter().position(|&k| k == el);
	let [words, thought] = ["c.md", "c.k0"].map(|id| pane.el(id).expect("drawn"));
	assert!(
		at(words) < at(heads[1]) && at(heads[1]) < at(thought),
		"the run's head sits in the reply between its words and the thoughts"
	);
	for id in ["c.k0", "t1", "t2"] {
		let el = pane.el(id).expect("drawn");
		assert!(ui.has_class(el, "sf-work") && ui.has_class(el, "sf-folded"), "{id} folds");
	}
	assert!(!ui.has_class(words, "sf-folded"), "the commentary shows");
	assert_eq!(work_lines(&pane), ["Build it", "Test it", "Lint it"]);
}

#[test]
fn the_thoughts_opening_the_answer_fold_with_the_run_and_intents_read_as_sentences() {
	let mut pane = Pane::new();
	pane.work = true;
	let answer = json!({"id": "a", "k": "col", "p": {"role": "omp.assistant"}, "c": [
		{"id": "a.k0", "k": "section", "p": {"role": "omp.thinking", "head": "a.k0/head",
			"collapsible": true, "collapsed": true, "took": 3_000}, "c": [
			{"id": "a.k0/head", "k": "text", "p": {"text": "Thought"}},
			{"id": "a.k0/body", "k": "md", "p": {"text": "Reasoning."}},
		]},
		{"id": "a.md", "k": "md", "p": {"text": "Because."}},
	]});
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "build it", "done"),
		answer,
	]);
	assert_eq!(
		with_class(&pane, "sf-work-head").len(),
		1,
		"the tool and the answer's thought are a run"
	);
	{
		let ui = &pane.app.ui;
		assert!(
			ui.has_class(pane.el("a.k0").expect("drawn"), "sf-folded"),
			"the thought folds in its reply"
		);
		assert!(!ui.has_class(pane.el("a").expect("drawn"), "sf-folded"), "the answer shows");
		assert!(!ui.has_class(pane.el("a.md").expect("drawn"), "sf-work"));
	}
	pane.click(with_class(&pane, "sf-work-head")[0]);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), ["Build it", "Thought for 3s"]);
	pane.click(work_line(&pane, "Thought for 3s"));
	pane.sync();
	let ui = &pane.app.ui;
	let section = pane.el("a.k0").expect("drawn");
	assert!(!ui.has_class(section, "sf-folded") && !ui.has_class(section, "collapsed"));
	assert!(ui.has_class(pane.el("a").expect("drawn"), "sf-work-lead"), "the reply meets its line");
}

#[test]
fn with_thoughts_expanded_a_thought_reads_inline_its_first_step_marked_by_the_brain() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.thoughts = true;
	let thought = json!({"id": "r0", "k": "col", "p": {"role": "omp.assistant"}, "c": [
		{"id": "r0.k0", "k": "section", "p": {"role": "omp.thinking", "head": "r0.k0/head",
			"collapsible": true, "collapsed": true, "took": 14_000}, "c": [
			{"id": "r0.k0/head", "k": "text", "p": {"text": "Thought"}},
			{"id": "r0.k0/body", "k": "md", "p": {
				"text": "**Checking the cache**\n\n**Reading the config**"}},
		]},
	]});
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		thought,
		bash("t1", "Test it", "done"),
		answer("a"),
	]);
	let reply = pane.el("r0").expect("drawn");
	assert_eq!(work_lines(&pane), ["Build it", "Test it"], "no line reads the thought");
	let ui = &pane.app.ui;
	assert!(
		ui.has_class(reply, "sf-work-inline") && !ui.has_class(reply, "sf-folded"),
		"it shows in place of a line"
	);
	let rail = pane.el("r0.k0/body").expect("drawn");
	let steps: Vec<NodeId> = ui
		.children(rail)
		.iter()
		.copied()
		.filter(|&c| ui.has_class(c, "sf-step"))
		.collect();
	assert_eq!(steps.len(), 2);
	let brain = |step: NodeId| {
		ui.children(step)
			.iter()
			.any(|&c| ui.has_class(c, "sf-step-ic"))
	};
	assert!(brain(steps[0]) && !brain(steps[1]), "the brain marks the first step alone");
}

#[test]
fn a_long_thought_read_inline_counts_its_rail_steps_so_its_head_folds_it() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.thoughts = true;
	let text = (0..8)
		.map(|i| format!("I'm checking part {i} of the cache."))
		.collect::<Vec<_>>()
		.join("\n\n");
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		json!({"id": "r0", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "r0.k0", "k": "section", "p": {"role": "omp.thinking", "head": "r0.k0/head",
				"collapsible": true, "collapsed": true, "took": 288_000}, "c": [
				{"id": "r0.k0/head", "k": "text", "p": {"text": "Thought"}},
				{"id": "r0.k0/body", "k": "md", "p": {"text": text}},
			]},
		]}),
		answer("a"),
	]);
	// The rail's steps shown, and whether the first of them holds the brain.
	let shown = |pane: &Pane| {
		let ui = &pane.app.ui;
		let rail = pane.el("r0.k0/body").expect("drawn");
		let steps: Vec<NodeId> = ui
			.children(rail)
			.iter()
			.copied()
			.filter(|&c| ui.has_class(c, "sf-step"))
			.collect();
		let brain = steps.first().is_some_and(|&s| {
			ui.children(s)
				.iter()
				.any(|&c| ui.has_class(c, "sf-step-ic"))
		});
		(steps.len(), brain)
	};
	assert_eq!(shown(&pane), (5, true), "one thought of eight steps shows its last five");
	let more = with_class(&pane, "sf-work-more")[0];
	assert_eq!(pane.child_text(more, "sf-work-more-count"), "+3");
	let head = with_class(&pane, "sf-work-head")[0];
	pane.click(head);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(shown(&pane), (8, true), "the head lines up every step");
	assert!(pane.app.ui.parent(more).is_none(), "it holds nothing");
	pane.click(head);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(shown(&pane), (5, true), "and folds them back to the last five");
}

#[test]
fn a_chain_read_inline_is_one_rail_with_the_brain_on_its_first_step_shown() {
	// One reply thinking three times, then `calls` calls.
	let run = |calls: usize| {
		let mut pane = Pane::new();
		pane.work = true;
		pane.thoughts = true;
		let mut blocks = vec![
			json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
			json!({"id": "r0", "k": "col", "p": {"role": "omp.assistant"}, "c": [
				thought("r0.k0", "omp.thinking", "**Reading the config**\n\n**Checking the cache**\n\n**Tracing it**"),
				thought("r0.k1", "omp.thinking", "**Scoping the fix**"),
				thought("r0.k2", "omp.thinking", "**Testing it**"),
			]}),
		];
		blocks.extend((0..calls).map(|i| bash(&format!("t{i}"), "Build it", "done")));
		blocks.push(answer("a"));
		pane.main(&blocks);
		pane
	};
	// Whether thought `id`'s first step shown wears the brain.
	let brain = |pane: &Pane, id: &str| {
		let ui = &pane.app.ui;
		let rail = pane.el(&format!("{id}/body")).expect("drawn");
		ui.children(rail).first().is_some_and(|&step| {
			ui.children(step)
				.iter()
				.any(|&c| ui.has_class(c, "sf-step-ic"))
		})
	};
	let mut pane = run(1);
	let [k0, k1, k2] = ["r0.k0", "r0.k1", "r0.k2"].map(|id| pane.el(id).expect("drawn"));
	let [k0, k1, k2] = [k0, k1, k2].map(|el| pane.app.ui.rect(el).raw());
	assert_eq!((k1.y, k2.y), (k0.y + k0.h, k1.y + k1.h), "the thoughts sit as one rail's steps");
	assert!(
		brain(&pane, "r0.k0") && !brain(&pane, "r0.k1") && !brain(&pane, "r0.k2"),
		"the brain marks the chain's first step alone"
	);
	assert_eq!(
		open_steps(&pane, &["r0.k0/body", "r0.k1/body", "r0.k2/body"]),
		[true, true, true, true, true],
		"with thinking unfolded, the next call folds no step"
	);
	// Three calls after it: the head holds the first thought's three steps.
	let mut pane = run(3);
	let more = with_class(&pane, "sf-work-more")[0];
	assert_eq!(pane.child_text(more, "sf-work-more-count"), "+3");
	let [k0, k1] = ["r0.k0", "r0.k1"].map(|id| pane.el(id).expect("drawn"));
	let [more, k0, k1] = [more, k0, k1].map(|el| pane.app.ui.rect(el).raw());
	assert_eq!(k0.h, 0.0, "a thought the head holds whole takes no room");
	assert_eq!(k1.y, more.y + more.h, "the next sits under the steps held");
	assert!(brain(&pane, "r0.k1") && !brain(&pane, "r0.k2"), "the brain marks the first step shown");
}

#[test]
fn a_chain_opened_from_its_line_reads_as_one_rail() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		json!({"id": "r0", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			thought("r0.k0", "omp.thinking", "**Reading the config**\n\n**Checking the cache**"),
			thought("r0.k1", "omp.thinking", "**Scoping the fix**"),
		]}),
		bash("t0", "Build it", "done"),
		answer("a"),
	]);
	pane.pass(FOLDED_MS);
	pane.click(work_line(&pane, "Thought for 2s"));
	pane.sync();
	pane.pass(FOLDED_MS);
	let [k0, k1] = ["r0.k0", "r0.k1"].map(|id| pane.el(id).expect("drawn"));
	let [k0, k1] = [k0, k1].map(|el| pane.app.ui.rect(el).raw());
	assert!(k1.h > 0.0, "the thoughts open under their line");
	assert_eq!(k1.y, k0.y + k0.h, "the second sits as the first's next step");
	assert_eq!(
		open_steps(&pane, &["r0.k0/body", "r0.k1/body"]),
		[false, false, false],
		"opening a historical rail shows its step titles without opening their details"
	);
}

#[test]
fn an_opened_thought_reads_under_its_line_which_folds_it_back() {
	let mut pane = Pane::new();
	pane.work = true;
	let thought = json!({"id": "r0", "k": "col", "p": {"role": "omp.assistant"}, "c": [
		{"id": "r0.k0", "k": "section", "p": {"role": "omp.thinking", "head": "r0.k0/head",
			"collapsible": true, "collapsed": true, "took": 14_000}, "c": [
			{"id": "r0.k0/head", "k": "text", "p": {"text": "Thought"}},
			{"id": "r0.k0/body", "k": "md", "p": {"text": "Reasoning."}},
		]},
	]});
	// No call follows the thought: it is a step of its own.
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		thought,
		answer("a"),
	]);
	pane.click(with_class(&pane, "sf-work-head")[0]);
	pane.sync();
	pane.pass(FOLDED_MS);
	let line = work_line(&pane, "Thought for 14s");
	pane.click(line);
	pane.sync();
	let ui = &pane.app.ui;
	let reply = pane.el("r0").expect("drawn");
	assert!(ui.has_class(reply, "sf-work-open") && !ui.has_class(reply, "sf-folded"));
	assert!(ui.has_class(line, "open"), "the line stays, as the thought's head");
	let section = pane.el("r0.k0").expect("drawn");
	assert!(!ui.has_class(section, "collapsed"), "opening the step opens the thought");
	pane.click(line);
	pane.sync();
	assert!(
		!pane.app.ui.has_class(section, "collapsed"),
		"the thought stays open while its step closes"
	);
	pane.pass(FOLDED_MS);
	let ui = &pane.app.ui;
	assert!(ui.has_class(reply, "sf-folded"), "the line folds it back");
	assert!(ui.has_class(section, "collapsed"), "and closes the thought it opened");
}

#[test]
fn a_finished_run_reads_its_last_lines_and_its_head_lines_up_every_step() {
	let mut pane = Pane::new();
	pane.work = true;
	let mut wrote = bash("t1", "", "done");
	wrote["p"]["access"] = json!("write");
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		wrote,
		bash("t2", "Step 2", "done"),
		bash("t3", "Step 3", "done"),
		bash("t4", "Step 4", "done"),
		bash("t5", "Step 5", "done"),
		bash("t6", "Step 6", "done"),
		answer("a"),
	]);
	let last = ["Step 2", "Step 3", "Step 4", "Step 5", "Step 6"];
	assert_eq!(work_lines(&pane), last, "the last steps read as lines, the last one too");
	for id in ["t0", "t1"] {
		assert!(folds(&pane, id), "{id} folds");
	}
	let head = with_class(&pane, "sf-work-head")[0];
	let answer_top = |pane: &mut Pane| {
		let el = pane.el("a").expect("drawn");
		pane.app.ui.rect(el).raw().y
	};
	let folded = answer_top(&mut pane);
	pane.click(head);
	pane.sync();
	let every = ["Build it", "Bash", "Step 2", "Step 3", "Step 4", "Step 5", "Step 6"];
	assert_eq!(work_lines(&pane), every, "without an intent a line reads the title");
	pane.pass(FOLDED_MS / 5.0);
	let opening = answer_top(&mut pane);
	pane.pass(FOLDED_MS);
	let open = answer_top(&mut pane);
	assert!(
		folded < opening && opening < open,
		"the answer moves down as the lines grow in: {folded} → {opening} → {open}"
	);
	let line = work_line(&pane, "Bash");
	assert!(pane.app.ui.has_class(line, "bare"), "its command reads beside the title");
	assert_eq!(pane.child_text(pane.child(line, "sf-work-row"), "sf-work-cmd"), "make t1");
	// A call that wrote files marks its icon; one without access, none.
	let access = |pane: &Pane, text: &str| {
		let icon = pane.child(pane.child(work_line(pane, text), "sf-work-row"), "sf-work-ic");
		pane
			.app
			.ui
			.attr(icon, "data-access")
			.and_then(|v| v.text())
			.map(String::from)
	};
	assert_eq!(access(&pane, "Bash").as_deref(), Some("write"));
	assert_eq!(access(&pane, "Build it"), None);
	pane.click(head);
	pane.sync();
	assert_eq!(work_lines(&pane), every, "the lines close where they stand");
	pane.pass(FOLDED_MS / 5.0);
	let closing = answer_top(&mut pane);
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), last, "a second click folds them back");
	let folded = answer_top(&mut pane);
	assert!(
		folded < closing && closing < open,
		"the answer rises as they close: {open} → {closing} → {folded}"
	);
}

#[test]
fn thoughts_opening_an_answer_with_no_work_before_get_a_head_and_fold_once_it_ends() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		json!({"id": "a", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "a.k0", "k": "section", "p": {"role": "omp.thinking", "head": "a.k0/head",
				"collapsible": true, "collapsed": true, "took": 3_000}, "c": [
				{"id": "a.k0/head", "k": "text", "p": {"text": "Thought"}},
				{"id": "a.k0/body", "k": "md", "p": {"text": "Reasoning."}},
			]},
			{"id": "a.md", "k": "md", "p": {"text": "Bec", "stream": true}},
		]}),
	]);
	let heads = with_class(&pane, "sf-work-head");
	assert_eq!(heads.len(), 1, "the thought is a run of its own");
	let section = pane.el("a.k0").expect("drawn");
	assert!(!pane.app.ui.has_class(section, "sf-folded"), "it shows while the answer is written");
	let reply = pane.el("a").expect("drawn");
	let head = pane.app.ui.rect(heads[0]).raw();
	assert_eq!(
		pane.app.ui.rect(reply).raw().y,
		head.y + head.h,
		"the reply sits right under the head, as a step shown whole does"
	);
	pane.frame(json!([["set", "a.md", {"text": "Because.", "stream": null}]]));
	pane.sync();
	pane.pass(FOLDED_MS);
	let ui = &pane.app.ui;
	assert!(ui.has_class(section, "sf-folded"), "the head holds it once the answer ends");
	assert!(!ui.has_class(pane.el("a").expect("drawn"), "sf-folded"), "the answer shows");
	assert!(!ui.has_class(pane.el("a.md").expect("drawn"), "sf-work"));
	assert_eq!(pane.child_text(heads[0], "sf-work-label"), "Worked for 3.0s");
}

/// A pane in Thinking mode `thoughts` (Inline), else Folded, whose run's
/// last step is a thought still streaming.
fn live_thought_pane(thoughts: bool) -> Pane {
	let mut pane = Pane::new();
	pane.work = true;
	pane.thoughts = thoughts;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		json!({"id": "r0", "k": "col", "p": {"role": "omp.assistant"}, "c": [
			{"id": "r0.k0", "k": "section", "p": {"role": "omp.thinking.live",
				"head": "r0.k0/head", "collapsible": true, "collapsed": false}, "c": [
				{"id": "r0.k0/head", "k": "text", "p": {"text": "Thinking…"}},
				{"id": "r0.k0/body", "k": "md", "p": {"text": "Checking", "stream": true}},
			]},
		]}),
	]);
	pane.pass(FOLDED_MS);
	pane
}

/// Asserts the live thought of [`live_thought_pane`] shows whole, open and
/// streaming, with no line of its own.
fn assert_live_thought_shows_whole(pane: &Pane) {
	let ui = &pane.app.ui;
	let reply = pane.el("r0").expect("drawn");
	assert!(!ui.has_class(reply, "sf-folded"), "the live thought shows");
	assert!(ui.has_class(reply, "sf-work-now"), "as the growing run's last step");
	assert!(!ui.has_class(pane.el("r0.k0").expect("drawn"), "collapsed"), "open");
	assert_eq!(work_lines(pane), ["Build it"], "with no line of its own");
}

#[test]
fn a_live_thought_ending_a_run_shows_whole_with_thoughts_folded() {
	assert_live_thought_shows_whole(&live_thought_pane(false));
}

#[test]
fn a_live_thought_ending_a_run_shows_whole_with_thoughts_inline() {
	assert_live_thought_shows_whole(&live_thought_pane(true));
}

#[test]
fn a_live_thought_a_call_follows_shows_whole_until_it_ends_and_folds_to_its_line() {
	let mut pane = live_thought_pane(false);
	pane.frame(json!([["add", "t1", "main", null, bash("t1", "Test it", "running")]]));
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_live_thought_shows_whole(&pane);
	pane.frame(json!([
		["set", "r0.k0", {"role": "omp.thinking", "collapsed": true, "took": 2_000}],
		["set", "r0.k0/body", {"text": "Checked.", "stream": null}],
		["set", "t1", {"status": "done"}],
		["add", "u", "main", null, bash("u", "Ship it", "running")],
	]));
	pane.sync();
	pane.pass(FOLDED_MS);
	let ui = &pane.app.ui;
	assert!(ui.has_class(pane.el("r0").expect("drawn"), "sf-folded"), "it folds once it ended");
	assert_eq!(work_lines(&pane), ["Build it", "Thought for 2s", "Test it"], "to its line");
}

/// A pane drawing `code` node `src`: `n` numbered lines with `props` over
/// them.
fn code_pane(n: usize, props: &Value) -> Pane {
	let mut p = json!({"text": rust_lines(n), "numbers": true});
	let extra = props.as_object().expect("props").clone();
	p.as_object_mut().expect("props").extend(extra);
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "src", "k": "code", "p": p},
	]}]]));
	pane.sync();
	pane
}

/// What code node `id`'s rows show: a line row its gutter number, a fold
/// head `fold`.
fn code_shown(pane: &Pane, id: &str) -> Vec<String> {
	code_rows(pane, id)
		.into_iter()
		.map(|row| {
			if pane.app.ui.has_class(row, "sf-fold") {
				"fold".to_owned()
			} else {
				pane.child_text(row, "sf-gut")
			}
		})
		.collect()
}

/// Gutter numbers `from..=to` as [`code_shown`] lists them.
fn numbered(from: usize, to: usize) -> Vec<String> {
	(from..=to).map(|n| n.to_string()).collect()
}

#[test]
fn code_nums_number_the_gutter_with_a_gap_row_where_they_jump() {
	let mut pane = code_pane(5, &json!({"nums": [9, 10, 40, 41, 90], "marks": [{"line": 40}]}));
	assert_eq!(code_shown(&pane, "src"), ["9", "10", "…", "40", "41", "…", "90"]);
	let rows = code_rows(&pane, "src");
	assert!(pane.app.ui.has_class(rows[3], "mk"), "a mark names its line by number");
	let gut = |pane: &mut Pane, row| {
		let gut = pane.child(row, "sf-gut");
		let r = pane.app.ui.rect(gut).raw();
		(r.x, r.w)
	};
	assert_eq!(gut(&mut pane, rows[2]), gut(&mut pane, rows[3]), "the gap sits in the gutter");

	// Numbers out of order count from `start` again, with no gaps.
	pane.frame(json!([["set", "src", {"nums": [9, 8, 40, 41, 90], "start": 3}]]));
	pane.sync();
	assert_eq!(code_shown(&pane, "src"), numbered(3, 7));
}

#[test]
fn code_search_hits_with_no_context_between_them_draw_no_gap_row() {
	let marks = json!([{"line": 3}, {"line": 9}, {"line": 20}, {"line": 30, "tone": "error"}]);
	let pane = code_pane(5, &json!({"nums": [3, 9, 10, 20, 30], "marks": marks}));
	assert_eq!(code_shown(&pane, "src"), ["3", "9", "10", "…", "20", "…", "30"]);
}

#[test]
fn a_code_fold_over_nums_keeps_the_gaps_around_its_head() {
	let mut pane =
		code_pane(5, &json!({"nums": [9, 10, 40, 41, 90], "folds": [{"from": 40, "to": 41}]}));
	assert_eq!(code_shown(&pane, "src"), ["9", "10", "…", "fold", "…", "90"]);
	let head = code_rows(&pane, "src")[3];
	assert_eq!(pane.child_text(head, "sf-fold-label"), "… [lines 40-41]");
	pane.click(head);
	pane.sync();
	assert_eq!(code_shown(&pane, "src"), ["9", "10", "…", "fold", "40", "41", "…", "90"]);
}

#[test]
fn a_code_folds_label_follows_its_lines_open_and_a_one_line_fold_names_its_line() {
	let mut pane = code_pane(
		10,
		&json!({"folds": [{"from": 2, "to": 4, "label": "… [3 lines: read artifact://7:2-4]"},
			{"from": 7, "to": 7}]}),
	);
	let rows = code_rows(&pane, "src");
	let (labelled, single) = (rows[1], rows[4]);
	assert_eq!(pane.child_text(labelled, "sf-fold-label"), "… [3 lines: read artifact://7:2-4]");
	assert_eq!(pane.child_text(single, "sf-fold-label"), "… [line 7]");
	assert_eq!(attr(&pane, single, "title").as_deref(), Some("Show line 7"));

	pane.click(labelled);
	pane.sync();
	assert_eq!(
		pane.child_text(labelled, "sf-fold-label"),
		"▾ lines 2–4 · … [3 lines: read artifact://7:2-4]",
		"open, the head names its lines, then what the program labelled them"
	);
}

#[test]
fn a_code_fold_draws_one_row_for_its_lines_and_a_click_opens_and_closes_it() {
	let mut pane = code_pane(40, &json!({"folds": [{"from": 5, "to": 20}]}));
	let mut closed = numbered(1, 4);
	closed.push("fold".to_owned());
	closed.extend(numbered(21, 40));
	assert_eq!(code_shown(&pane, "src"), closed, "one row in place of lines 5–20");
	let head = code_rows(&pane, "src")[4];
	let ui = &pane.app.ui;
	assert!(!ui.has_class(head, "open"));
	assert_eq!(pane.child_text(head, "sf-fold-label"), "… [lines 5-20]");
	assert_eq!(pane.child_text(head, "sf-fold-act"), "expand ▸");
	assert_eq!(attr(&pane, head, "role").as_deref(), Some("button"));
	assert_eq!(attr(&pane, head, "aria-expanded").as_deref(), Some("false"));
	assert_eq!(attr(&pane, head, "title").as_deref(), Some("Show lines 5–20"));
	// One spark bar per folded line.
	let spark = pane.child(head, "sf-fold-spark");
	assert_eq!(ui.children(spark).len(), 16);
	pane.events();

	pane.click(head);
	pane.sync();
	let rows = code_rows(&pane, "src");
	let mut open = numbered(1, 4);
	open.push("fold".to_owned());
	open.extend(numbered(5, 40));
	assert_eq!(code_shown(&pane, "src"), open, "the lines draw under their head");
	assert_eq!(rows[4], head, "the head keeps its element");
	let ui = &pane.app.ui;
	assert!(ui.has_class(head, "open"));
	assert_eq!(attr(&pane, head, "aria-expanded").as_deref(), Some("true"));
	assert_eq!(attr(&pane, head, "title").as_deref(), Some("Hide lines 5–20"));
	assert_eq!(pane.child_text(head, "sf-fold-label"), "▾ lines 5–20");
	assert_eq!(pane.child_text(head, "sf-fold-act"), "collapse ▾");
	for (i, &row) in rows.iter().enumerate() {
		assert_eq!(ui.has_class(row, "folded"), (5..21).contains(&i), "row {i}");
	}
	let events = pane.events();
	assert!(!events.iter().any(|e| e["id"] == "src"), "a fold toggles locally: {events:?}");

	pane.click(head);
	pane.sync();
	assert_eq!(code_shown(&pane, "src"), closed, "a second click folds it again");
	assert!(!pane.app.ui.has_class(head, "open"));
	assert_eq!(attr(&pane, head, "aria-expanded").as_deref(), Some("false"));
}

#[test]
fn code_folds_drop_bad_ones_and_keep_their_open_state_across_updates() {
	let mut pane = code_pane(
		40,
		&json!({"folds": [
			{"from": 5, "to": 10, "label": "… 6 lines", "tone": "error", "note": "1 hot line cut"},
			{"from": 8, "to": 12},
			{"from": 30, "to": 50},
			{"from": 15, "to": 14},
			{"from": 20, "to": 22, "open": true},
		]}),
	);
	let mut shown = numbered(1, 4);
	shown.push("fold".to_owned());
	shown.extend(numbered(11, 19));
	shown.push("fold".to_owned());
	shown.extend(numbered(20, 40));
	assert_eq!(code_shown(&pane, "src"), shown, "overlapping and out-of-range folds are dropped");
	let rows = code_rows(&pane, "src");
	let (first, second) = (rows[4], rows[14]);
	let ui = &pane.app.ui;
	assert_eq!(pane.child_text(first, "sf-fold-label"), "… 6 lines");
	assert_eq!(pane.child_text(first, "sf-fold-note"), "1 hot line cut");
	assert_eq!(attr(&pane, first, "data-tone").as_deref(), Some("error"));
	assert!(!ui.has_class(first, "open"));
	assert!(ui.has_class(second, "open"), "`open` draws a new fold open");

	pane.click(first);
	pane.sync();
	pane.frame(json!([["set", "src", {"text": rust_lines(41)}]]));
	pane.sync();
	let mut shown = numbered(1, 4);
	shown.push("fold".to_owned());
	shown.extend(numbered(5, 19));
	shown.push("fold".to_owned());
	shown.extend(numbered(20, 41));
	assert_eq!(code_shown(&pane, "src"), shown, "both folds stay open over the new text");
	let rows = code_rows(&pane, "src");
	assert!(pane.app.ui.has_class(rows[4], "open"));
	assert!(pane.app.ui.has_class(rows[20], "open"));
}

/// A code row's computed wash: the alphas of its background gradient's
/// stops, left to right, else of its background color alone.
fn wash_alphas(pane: &Pane, row: NodeId) -> Vec<f32> {
	let style = &pane.app.ui.node(row).style().computed;
	if let css::Value::Images(images) = style.get(Property::BackgroundImage)
		&& let Some(css::Image::Linear(gradient)) = images.first()
	{
		return gradient.stops.iter().map(|s| s.color.0[3]).collect();
	}
	match style.get(Property::BackgroundColor) {
		css::Value::Color(c) => vec![c.0[3]],
		other => panic!("a background color, not {other:?}"),
	}
}

#[test]
fn code_washes_run_their_scores_across_the_row_on_the_heat_ramp() {
	let mut pane = code_pane(
		6,
		&json!({"marks": [
			{"line": 2, "heat": 0.1, "wash": [0.9, 0.3]},
			{"line": 3, "wash": [0.6]},
			{"line": 4, "heat": 0.8, "wash": [0, 0]},
			{"line": 5, "wash": ["hot", 2]},
			{"line": 6, "heat": 0.6},
		]}),
	);
	let rows = code_rows(&pane, "src");
	let washed = |pane: &Pane, row: NodeId| pane.app.ui.has_class(row, "wash");
	assert!(!washed(&pane, rows[0]));
	assert_eq!(wash_alphas(&pane, rows[0]), [0.0], "an unmarked line stays bare");
	// Two scores: a gradient, hotter where the higher score sits; the
	// mark's own heat still steps the row (the overview's bar) without
	// washing it flat.
	let [left, right] = wash_alphas(&pane, rows[1])[..] else {
		panic!("two stops");
	};
	assert!(left > right && right > 0.0, "{left} > {right} > 0");
	assert_eq!(attr(&pane, rows[1], "data-heat").as_deref(), Some("1"));
	// One score washes flat; with no tone the mark draws no bar.
	let [flat] = wash_alphas(&pane, rows[2])[..] else {
		panic!("a flat wash");
	};
	assert!(flat > 0.0);
	assert!(!pane.app.ui.has_class(rows[2], "mk"));
	// Cold scores leave the row bare, over a hot `heat`.
	assert!(!washed(&pane, rows[3]));
	// A score that is no number reads as 0, one past 1 as 1.
	let [cold, hot] = wash_alphas(&pane, rows[4])[..] else {
		panic!("two stops");
	};
	assert!(cold == 0.0 && hot > left, "{cold}, {hot}");
	// `heat` alone washes its row flat, on the same ramp as a `wash` score.
	let heat = wash_alphas(&pane, rows[5]);
	pane.frame(json!([["set", "src", {"marks": [{"line": 6, "wash": [0.6]}]}]]));
	pane.sync();
	let rows = code_rows(&pane, "src");
	assert_eq!(wash_alphas(&pane, rows[5]), heat);
	assert!(!washed(&pane, rows[1]), "a mark that goes takes its wash");
}

#[test]
fn a_find_match_inside_a_closed_code_fold_opens_it() {
	let mut pane = code_pane(40, &json!({"folds": [{"from": 5, "to": 20}]}));
	assert!(!code_shown(&pane, "src").contains(&"12".to_owned()));
	let query = tern_surface::find::Query::new("x12 =").expect("query");
	pane.view.set_hit(
		&mut pane.app.ui,
		Some(tern_surface::find::Hit { id: "src".into(), occurrence: Some((query, 0)) }),
	);
	pane.sync();
	pane.sync();
	// The match's line draws as an open fold's.
	let shown = code_shown(&pane, "src");
	let at = shown
		.iter()
		.position(|n| n == "12")
		.expect("the match's line draws");
	assert!(pane.app.ui.has_class(code_rows(&pane, "src")[at], "folded"));

	// The fold stays open once the match goes.
	pane.view.set_hit(&mut pane.app.ui, None);
	pane.sync();
	pane.sync();
	let mut open = numbered(1, 4);
	open.push("fold".to_owned());
	open.extend(numbered(5, 40));
	assert_eq!(code_shown(&pane, "src"), open, "the fold stays open");
	let head = code_rows(&pane, "src")[4];
	assert!(pane.app.ui.has_class(head, "open"), "the fold opens");
	assert_eq!(attr(&pane, head, "aria-expanded").as_deref(), Some("true"));
}

#[test]
fn a_code_overview_follows_the_scroll_and_a_press_on_it_scrolls_there() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "src", "k": "code", "p": {"text": rust_lines(200), "numbers": true, "overview": true,
			"marks": [{"line": 150, "heat": 1.0, "tone": "error"}]}},
	]}]]));
	pane.clip(300.0);
	pane.sync();
	let el = pane.el("src").expect("code drawn");
	let map = pane.child(el, "sf-code-map");
	assert!(!pane.app.ui.has_class(map, "sf-hidden") && pane.shown(map), "the strip shows");
	let view = with_class(&pane, "sf-map-view")[0];

	pane.scroll_to(600.0);
	pane.sync();
	let near = var_num(&pane, view, "--a");
	pane.scroll_to(1800.0);
	pane.sync();
	let far = var_num(&pane, view, "--a");
	assert!(far > near, "the bracket moves down with the scroll: {near} → {far}");

	// Back at the top, where the strip shows: a press near its end scrolls
	// down there; dragging back scrolls up.
	pane.scroll_to(0.0);
	pane.sync();
	let r = pane.app.ui.rect(map).raw();
	let before = pane.scroll_top();
	let end = Vec2::new(r.x + r.w * 0.95, r.center().y);
	pane.press(end, 1);
	pane.sync();
	let pressed = pane.scroll_top();
	assert!(pressed > before, "a press scrolls towards its line: {before} → {pressed}");
	let start = Vec2::new(r.x + r.w * 0.05, r.center().y);
	pane.move_to(start);
	pane.release(start);
	pane.sync();
	assert!(pane.scroll_top() < pressed, "a drag follows the pointer");

	pane.frame(json!([["set", "src", {"overview": false}]]));
	pane.sync();
	assert!(pane.app.ui.has_class(map, "sf-hidden"), "without `overview` the strip hides");
}

#[test]
fn a_code_fold_with_a_hovercard_opens_it_while_the_pointer_rests_on_its_head() {
	let mut pane = code_pane(
		30,
		&json!({"folds": [
			{"from": 5, "to": 20, "hovercard": {"k": "text", "p": {"text": "3 hot lines cut"}}},
		]}),
	);
	let head = code_rows(&pane, "src")[4];
	assert!(pane.app.ui.has_class(head, "sf-fold"));
	let r = pane.app.ui.rect_now(head).raw();
	pane.move_to(r.center());
	wait(&mut pane, 0.0);
	assert!(with_class(&pane, "sf-hovercard").is_empty(), "not before the pointer rests");
	wait(&mut pane, 200.0);
	wait(&mut pane, 200.0);
	let cards = with_class(&pane, "sf-hovercard");
	assert_eq!(cards.len(), 1, "open after resting");
	assert!(
		pane
			.app
			.ui
			.text_content(cards[0])
			.contains("3 hot lines cut")
	);
	assert!(pane.app.ui.has_class(head, "sf-hc-open"));
}

#[test]
fn a_sans_open_sets_every_region_sans_and_keeps_code_on_the_grid() {
	for (font, sans) in [(None, false), (Some("serif"), false), (Some("sans"), true)] {
		let mut pane = Pane::new();
		let mut open = json!({"id": "s1", "mode": "inline"});
		if let Some(font) = font {
			open["font"] = font.into();
		}
		pane.screen.feed(&apc("o", &open));
		let items: Vec<Value> = (0..3)
			.map(|i| json!({"id": format!("i{i}"), "k": "item", "p": {"label": format!("row {i}")}}))
			.collect();
		pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "l", "k": "list", "c": items},
			{"id": "c", "k": "code", "p": {"text": "a\nb"}},
		]}]]));
		pane.sync();
		let ui = &pane.app.ui;
		let regions = ui.query_all(".sf-region").expect("selector");
		assert_eq!(regions.len(), 3);
		for el in regions {
			assert_eq!(ui.has_class(el, "sf-sans"), sans, "{font:?}");
		}
		let row = ui.query_all(".sf-item").expect("selector")[0];
		let line = ui.query_all(".sf-code .sf-ln").expect("selector")[0];
		let ui = &mut pane.app.ui;
		// One region text line + 6px: the sans line (18px) or the cell's.
		let want = if sans { 24.0 } else { 23.0 };
		assert!((ui.rect(row).raw().h - want).abs() < 0.5, "{font:?}: row {:?}", ui.rect(row).raw());
		// Code stays mono on the terminal's line either way.
		assert!(
			(ui.rect(line).raw().h - 17.0).abs() < 0.5,
			"{font:?}: line {:?}",
			ui.rect(line).raw()
		);
	}
}

#[test]
fn select_all_in_a_picker_selects_its_query_and_typing_replaces_it() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Switch Model", "size": "lg", "layout": "rows", "query": "opus", "cursor": 4,
		"items": [{"id": "opus", "label": "Opus"}], "selected": "opus",
	}}]]));
	pane.sync();
	let all = EditOp::Command(EditCommand::SelectAll);
	assert!(pane.view.accepts(&pane.app.ui, all), "select all takes the picker's query");
	assert!(
		!pane.view.accepts(&pane.app.ui, EditOp::Insert("x")),
		"typing stays the program's until the query is selected"
	);
	assert_eq!(pane.view.edit(&mut pane.app.ui, all), Some(Edited::default()));
	let selected = |pane: &Pane| {
		let ui = &pane.app.ui;
		ui.nodes
			.iter()
			.map(|(id, _)| id)
			.find(|&id| ui.is_attached(id) && ui.has_class(id, "q") && ui.has_class(id, "sel"))
			.map(|id| ui.text_content(id))
	};
	assert_eq!(selected(&pane).as_deref(), Some("opus"), "the query shows selected");
	// Typing over it clears the program's query, then goes on as typed.
	let typed = pane
		.view
		.edit(&mut pane.app.ui, EditOp::Insert("s"))
		.expect("taken");
	assert!(typed.pass, "the text still reaches the program");
	let event = typed.event.expect("an event");
	assert_eq!((event["ev"].as_str(), event["act"].as_str()), (Some("action"), Some("clear")));
	assert_eq!(selected(&pane), None, "the selection ends");
	// ⌫ over a selected query clears it alone.
	pane.view.edit(&mut pane.app.ui, all);
	let erased = pane
		.view
		.edit(&mut pane.app.ui, EditOp::Command(EditCommand::DeleteBackward))
		.expect("taken");
	assert!(!erased.pass && erased.event.is_some());
	// No query, nothing to select: Ctrl+A stays the program's.
	pane.frame(json!([["set", "pk", {"query": "", "cursor": 0}]]));
	pane.sync();
	assert!(!pane.view.accepts(&pane.app.ui, all));
}

#[test]
fn escape_leaves_a_subagent_only_from_an_empty_composer_with_nothing_over_it() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "focus", "k": "row", "p": {"role": "omp.composer.focus"}, "c": [
				{"id": "c1", "k": "text", "p": {"role": "omp.composer.crumb", "text": "AckAudit", "actions": {"click": "focus:AckAudit"}}},
				{"id": "a", "k": "text", "p": {"role": "omp.composer.agent", "text": "Scout"}},
				{"id": "x", "k": "row", "p": {"role": "omp.composer.exit", "actions": {"click": "focus:Main"}}},
			]},
			{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": ""}},
			]},
		]},
	]}], ["focus", "ed"]]));
	pane.sync();
	let leaves = |pane: &Pane| {
		pane
			.view
			.leaves_agent(&pane.app.ui, pane.screen.surfaces().live().expect("live"))
	};
	assert!(leaves(&pane), "a subagent, an empty draft: Escape goes back");
	assert!(
		pane
			.view
			.pop(pane.screen.surfaces().live().expect("live"), usize::MAX)
	);
	pane.sync();
	let acts: Vec<String> = pane
		.events()
		.into_iter()
		.map(|ev| ev["act"].as_str().expect("act").to_owned())
		.collect();
	assert_eq!(acts, ["focus:Main"], "to the main session, past every crumb");
	pane.frame(json!([["set", "ed", {"text": "half a thought"}]]));
	pane.sync();
	assert!(!leaves(&pane), "a draft keeps Escape the program's (it clears the draft)");
	pane.frame(json!([["set", "ed", {"text": ""}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {"title": "Agents", "items": []}}]]));
	pane.sync();
	assert!(!leaves(&pane), "a sheet over the chat takes Escape first");
	pane.frame(json!([["del", "pk"], ["del", "x"], ["del", "c1"], ["del", "a"]]));
	pane.sync();
	assert!(!leaves(&pane), "the main session has nowhere to go back to");
}

/// A pane whose program opens a chat (`chat: true`) and names its parts
/// without omp's roles.
fn chat_pane() -> Pane {
	let mut pane = Pane::new();
	pane
		.screen
		.feed(&apc("o", &json!({"id": "s1", "mode": "inline", "chat": true})));
	pane
}

#[test]
fn a_chat_without_omp_roles_folds_its_work_chains_its_thoughts_and_marks_its_prompts() {
	let mut pane = chat_pane();
	pane.work = true;
	let prompt = |id: &str, text: &str| {
		json!({"id": id, "k": "card", "p": {"chatPart": "prompt"}, "c": [
			{"id": format!("{id}.md"), "k": "md", "p": {"text": text}},
		]})
	};
	let thought = |id: &str, took: u32| {
		json!({"id": id, "k": "section", "p": {"chatPart": "thought", "head": format!("{id}/head"),
			"collapsible": true, "collapsed": true, "took": took}, "c": [
			{"id": format!("{id}/head"), "k": "text", "p": {"text": "Thought"}},
			{"id": format!("{id}/body"), "k": "md", "p": {"text": "Reasoning."}},
		]})
	};
	let reply =
		|id: &str, kids: Value| json!({"id": id, "k": "col", "p": {"chatPart": "reply"}, "c": kids});
	pane.main(&[
		prompt("p1", "Why?"),
		reply("a", json!([thought("a.k0", 1200)])),
		reply("b", json!([thought("b.k0", 1800)])),
		json!({"id": "t", "k": "tool", "p": {"title": "Bash", "status": "done"}}),
		json!({"id": "t2", "k": "tool", "p": {"title": "Read", "status": "done"}}),
		reply("c", json!([{"id": "c.md", "k": "md", "p": {"text": "Because."}}])),
		prompt("p2", "Thanks"),
	]);
	let heads = with_class(&pane, "sf-work-head");
	assert_eq!(heads.len(), 1, "the thought-only replies and the tools are one run");
	let label = pane.child_text(heads[0], "sf-work-label");
	assert!(label.starts_with("Worked for "), "{label}");
	pane.click(heads[0]);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(
		work_lines(&pane),
		["Thought for 3s", "Bash", "Read"],
		"the chained thoughts are one step"
	);
	{
		let ui = &pane.app.ui;
		let has = |id: &str, class: &str| ui.has_class(pane.el(id).expect("drawn"), class);
		for id in ["a", "t", "t2"] {
			assert!(has(id, "sf-work"), "{id} is work");
		}
		assert!(folds(&pane, "b"), "the chained reply folds with its step");
		for id in ["p1", "c", "p2"] {
			assert!(!has(id, "sf-work"), "{id} is no work");
		}
	}
	// A folded step mounts its first block as a lightweight stub and the
	// others not at all until opened; opening the step draws its replies and
	// marks their chained thoughts.
	pane.click(work_line(&pane, "Thought for 3s"));
	pane.sync();
	{
		let ui = &pane.app.ui;
		let has = |id: &str, class: &str| ui.has_class(pane.el(id).expect("drawn"), class);
		assert!(has("a.k0", "sf-thought-lead"), "the first thought leads the chain");
		assert!(has("b.k0", "sf-thought-more"), "the next reply's thought follows it");
	}
	let surface = pane.screen.surfaces().live().expect("live surface");
	let marks = pane
		.view
		.marks(&mut pane.app.ui, surface)
		.expect("first report");
	let labels: Vec<&str> = marks.iter().map(|m| &*m.label).collect();
	assert_eq!(labels, ["Why?", "Thanks"], "each prompt is a mark");
}

#[test]
fn a_chat_part_decides_over_the_omp_role_even_one_tern_does_not_know() {
	let mut pane = Pane::new();
	let card = |id: &str, p: Value| {
		json!({"id": id, "k": "card", "p": p, "c": [
			{"id": format!("{id}.md"), "k": "md", "p": {"text": id}},
		]})
	};
	pane.main(&[
		card("omp", json!({"role": "omp.user"})),
		card("notice", json!({"role": "omp.user", "chatPart": "notice"})),
		card("unknown", json!({"role": "omp.user", "chatPart": "banner"})),
		card("neutral", json!({"chatPart": "prompt"})),
	]);
	assert_eq!(pane.attr("omp", "data-chat-part").as_deref(), Some("prompt"));
	assert_eq!(pane.attr("notice", "data-chat-part").as_deref(), Some("notice"));
	assert_eq!(pane.attr("unknown", "data-chat-part"), None);
	let surface = pane.screen.surfaces().live().expect("live surface");
	let marks = pane
		.view
		.marks(&mut pane.app.ui, surface)
		.expect("first report");
	let labels: Vec<&str> = marks.iter().map(|m| &*m.label).collect();
	assert_eq!(labels, ["omp", "neutral"], "only the prompts are marks");
}

#[test]
fn a_picker_preview_follows_the_child_marked_focused_over_the_omp_role() {
	let mut pane = Pane::new();
	let prose = "A line of the answer, long enough to wrap in the preview.\n\n".repeat(30);
	let section = |id: String, text: String| json!({"id": id, "k": "md", "p": {"text": text}});
	let mut sections = vec![section("whole".to_owned(), prose)];
	sections.extend((0..4).map(|i| section(format!("b{i}"), format!("block {i}"))));
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": "Copy", "size": "lg", "layout": "timeline", "preview": "side",
		"items": [{"id": "t", "label": "Turn"}], "selected": "t", "focus": "list",
	}, "c": sections}]]));
	pane.sync();
	let pv = {
		let ui = &pane.app.ui;
		ui.nodes
			.iter()
			.map(|(id, _)| id)
			.find(|id| ui.is_attached(*id) && ui.has_class(*id, "pk-pv"))
			.expect("the preview is drawn")
	};
	let shown = |pane: &Pane, id: &str| {
		let ui = &pane.app.ui;
		let el = pane.el(id).expect("the block is drawn");
		let top = ui.offset_in(el, pv)[1] - ui.node(pv).scroll[1];
		top >= 0.0 && top + ui.box_size(el).h <= ui.client_size(pv).h + 0.5
	};
	assert!(!shown(&pane, "b3"), "the blocks start below the fold");
	pane.frame(json!([["set", "pk", {"focus": "preview"}],
		["set", "b0", {"role": "omp.picker.block.focused", "focused": false}],
		["set", "b3", {"focused": true}]]));
	pane.sync();
	assert!(shown(&pane, "b3"), "the child marked focused comes into view, not the role's");
}

#[test]
fn prefs_number_disables_both_steps_until_the_limits_are_valid() {
	let sections = |min: i32, max: i32| {
		json!([{"id": "s", "page": "a", "rows": [{
			"id": "size", "label": "Size",
			"control": {"k": "number", "value": 5, "unit": "px", "step": 2, "min": min, "max": max},
		}]}])
	};
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "pf", "k": "prefs", "p": {
		"title": "Settings", "page": "a", "pages": [{"id": "a", "label": "A"}],
		"sections": sections(10, 0),
	}})]);
	assert_eq!(only_text(&pane, ".pf-step .v"), "5 px");
	assert_eq!(all(&pane, ".pf-step button[disabled]").len(), 2);

	pane.frame(json!([["set", "pf", {"sections": sections(5, 6)}]]));
	pane.sync();
	let [increase] = all(&pane, ".pf-step button[data-act=step]")[..] else {
		panic!("only the increase button can step");
	};
	pane.click(increase);
	pane.sync();
	assert_eq!(pane.events(), [
		json!({"ev": "change", "sf": "s1", "id": "pf", "item": "size", "value": 6.0})
	]);
}

#[test]
fn prefs_switch_rows_mark_the_query_as_it_is_typed() {
	let sections = |on: bool| {
		json!([{"id": "s", "page": "a", "rows": [{
			"id": "hide", "label": "Hide thinking blocks", "hint": "Not shown to the user",
			"control": {"k": "switch", "on": on},
		}]}])
	};
	let marks = |pane: &Pane| -> Vec<String> {
		let ui = &pane.app.ui;
		ui.query_all("mark.pf-hit")
			.expect("a selector")
			.into_iter()
			.map(|el| ui.text_content(el))
			.collect()
	};
	let switches = |pane: &Pane| pane.app.ui.query_all(".pf-sw").expect("a selector");
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "pf", "k": "prefs", "p": {
		"title": "Settings", "page": "a", "pages": [{"id": "a", "label": "A"}],
		"query": "t", "sections": sections(false),
	}})]);
	assert_eq!(marks(&pane), ["t", "t", "t", "t"]);
	pane.frame(json!([["set", "pf", {"query": "thinking"}]]));
	pane.sync();
	assert_eq!(marks(&pane), ["thinking"], "the first letter's marks are gone");

	let before = switches(&pane);
	pane.frame(json!([["set", "pf", {"sections": sections(true)}]]));
	pane.sync();
	assert_eq!(switches(&pane), before, "a flip under a query keeps the knob's slide");
	assert!(pane.app.ui.has_class(before[0], "on"));

	pane.frame(json!([["set", "pf", {"query": ""}]]));
	pane.sync();
	assert_eq!(marks(&pane), [""; 0], "clearing the search clears its marks");
}

#[test]
fn prefs_search_marks_original_characters_when_lowercase_shifts_byte_offsets() {
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "pf", "k": "prefs", "p": {
		"title": "Settings", "page": "a", "pages": [{"id": "a", "label": "A"}],
		"query": "k", "sections": [{"id": "s", "page": "a", "rows": [{
			"id": "units", "label": "\u{212a}İİ", "hint": "İX", "control": {"k": "switch", "on": false},
		}]}],
	}})]);
	// The label and its lowercase form use seven bytes apiece.
	assert_eq!(only_text(&pane, "mark.pf-hit"), "\u{212a}");
	pane.frame(json!([["set", "pf", {"query": "i\u{307}i"}]]));
	pane.sync();
	assert_eq!(only_text(&pane, "mark.pf-hit"), "İİ");
	pane.frame(json!([["set", "pf", {"query": "x"}]]));
	pane.sync();
	assert_eq!(only_text(&pane, "mark.pf-hit"), "X");
}

#[test]
fn prefs_children_go_where_their_slot_says_over_their_omp_role() {
	let mut pane = Pane::new();
	let row = |id: &str| json!({"id": id, "label": id, "control": {"k": "switch", "value": false}});
	let text = |id: &str, p: Value| {
		let mut p = p;
		p["text"] = json!(id);
		json!({"id": id, "k": "text", "p": p})
	};
	pane.main(&[json!({"id": "pf", "k": "prefs", "p": {
		"title": "Settings", "page": "a",
		"pages": [{"id": "a", "label": "A"}],
		"sections": [
			{"id": "sx", "page": "a", "rows": [row("rx")]},
			{"id": "sy", "page": "a", "rows": []},
			{"id": "sz", "page": "a", "rows": []},
		],
	}, "c": [
		text("pv", json!({"slot": "section:sy"})),
		text("st", json!({"slot": "section:sx", "role": "omp.prefs.preview.status"})),
		text("ed", json!({"slot": "editor"})),
		text("ex", json!({"slot": "aside", "role": "omp.prefs.editor"})),
		json!({"id": "q", "k": "input", "p": {"text": "x", "role": "omp.prefs.search"}}),
	]})]);
	let ui = &pane.app.ui;
	let under =
		|id: &str, selector: &str| ui.closest(pane.el(id).expect("drawn"), selector).is_some();
	assert!(under("pv", "[data-sec=sy] .pf-preview"), "a preview draws its section without rows");
	assert!(under("st", "[data-sec=sx] .pf-preview"), "the slot beats omp's status role");
	assert!(under("ed", ".pf-editor"));
	assert!(under("ex", ".pf-extra"), "an unknown slot beats omp's editor role");
	assert!(
		under("q", ".pf-search.has-field .pf-field"),
		"omp's search field stands in for the drawn query"
	);
	let untargeted = ui.nodes.iter().any(|(nid, _)| {
		ui.is_attached(nid)
			&& ui.attr(nid, "data-sec").and_then(|v| v.text()).as_deref() == Some("sz")
	});
	assert!(!untargeted, "a section without rows or previews is skipped");
}

#[test]
fn a_reply_arriving_under_a_picker_shows_while_it_stays_open() {
	let mut pane = Pane::new();
	pane.main(&[answer("a0")]);
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
		{"id": "pk", "k": "picker", "p": {"size": "md", "items": [{"id": "a", "label": "Alpha"}]}},
	]}]]));
	pane.sync();
	let opacity = |pane: &Pane, id: &str| {
		let el = pane.el(id).expect("block drawn");
		pane
			.app
			.ui
			.node(el)
			.style()
			.computed
			.number(Property::Opacity)
			.unwrap_or(1.0)
	};
	pane.frame(json!([["add", "a1", "main", null, answer("a1")]]));
	pane.sync();
	pane.pass(400.0);
	assert_eq!(opacity(&pane, "a1"), 1.0, "covered, the reply shows as arrived");

	pane.frame(json!([["del", "pk"]]));
	pane.sync();
	pane.frame(json!([["add", "a2", "main", null, answer("a2")]]));
	pane.sync();
	assert!(opacity(&pane, "a2") < 1.0, "uncovered, a reply fades in again");
}

#[test]
fn a_block_joining_a_work_run_under_a_picker_stays_visible() {
	let mut pane = Pane::new();
	pane.main(&[answer("a0")]);
	pane.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
		{"id": "pk", "k": "picker", "p": {"size": "md", "items": [{"id": "a", "label": "Alpha"}]}},
	]}]]));
	pane.sync();
	pane.pass(400.0);
	let el = pane.el("a0").expect("block drawn");
	pane.app.ui.add_class(el, "sf-work");
	pane.pass(400.0);
	let opacity = pane
		.app
		.ui
		.node(el)
		.style()
		.computed
		.number(Property::Opacity)
		.unwrap_or(1.0);
	assert_eq!(
		opacity, 1.0,
		"a block that joins a work run under a sheet shows, not held at its first frame"
	);
}

#[test]
fn modeless_picker_does_not_cover_main_or_hijack_select_all() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "hello @foo", "cursor": 10}},
		]}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
			{"id": "pk", "k": "picker", "p": {
				"modal": false,
				"size": "md",
				"search": "none",
				"query": "foo",
				"cursor": 3,
				"items": [{"id": "a", "label": "Alpha"}],
				"selected": "a",
			}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let ui = &pane.app.ui;
	let pk = pane.el("pk").expect("picker drawn");
	assert!(ui.has_class(pk, "pk-inline"), "modeless picker has .pk-inline");
	assert!(ui.has_class(pk, "sq-none"), "search: none sets .sq-none");
	let dim = ui
		.nodes
		.iter()
		.map(|(id, _)| id)
		.find(|&id| ui.is_attached(id) && ui.has_class(id, "pk-dim"))
		.expect("pk-dim exists");
	assert!(ui.has_class(dim, "sf-hidden"), "modeless picker hides .pk-dim");
	let sheet = ui
		.nodes
		.iter()
		.map(|(id, _)| id)
		.find(|&id| ui.is_attached(id) && ui.has_class(id, "pk-sheet"))
		.expect("pk-sheet exists");
	assert!(ui.attr(sheet, "aria-modal").is_none(), "modeless picker omits aria-modal");
	assert!(
		!ui.nodes
			.iter()
			.any(|(id, _)| ui.is_attached(id) && ui.has_class(id, "sf-covered")),
		"modeless picker does not mark main/dock .sf-covered"
	);

	let all = EditOp::Command(EditCommand::SelectAll);
	// SelectAll must NOT be hijacked by the modeless picker's query.
	assert!(
		!ui.nodes
			.iter()
			.any(|(id, _)| ui.is_attached(id) && ui.has_class(id, "q") && ui.has_class(id, "sel")),
		"picker query is not selected"
	);
	let _ = pane.view.edit(&mut pane.app.ui, all);
	let ui = &pane.app.ui;
	assert!(
		!ui.nodes
			.iter()
			.any(|(id, _)| ui.is_attached(id) && ui.has_class(id, "q") && ui.has_class(id, "sel")),
		"modeless picker did not hijack SelectAll"
	);
	// ↑/↓ walk the list, and Shift+←/→ reach the program with no level slider
	// shown yet: the first step is what opts a model row into a thinking level.
	for cmd in [
		EditCommand::MoveUp { extend: false },
		EditCommand::MoveDown { extend: false },
		EditCommand::MoveLeft { extend: true },
		EditCommand::MoveRight { extend: true },
	] {
		assert!(!pane.view.accepts(ui, EditOp::Command(cmd)), "{cmd:?} is the program's");
	}
}

#[test]
fn scope_bar_holds_the_search_and_rows_the_scopes_after_the_active_one() {
	fn value(pane: &Pane, el: NodeId) -> Option<String> {
		pane
			.app
			.ui
			.attr(el, "data-v")
			.and_then(|v| v.text())
			.map(|v| v.into_owned())
	}
	/// The scopes shown as bubbles, left to right.
	fn row(pane: &mut Pane) -> Vec<String> {
		let mut shown: Vec<(f32, NodeId)> = Vec::new();
		for b in all(pane, ".pk-sb") {
			if !pane.app.ui.has_class(b, "off") {
				shown.push((pane.app.ui.rect(b).raw().x, b));
			}
		}
		shown.sort_by(|a, b| a.0.total_cmp(&b.0));
		shown.iter().filter_map(|&(_, b)| value(pane, b)).collect()
	}
	/// Lets the bar's opening or flow run out.
	fn settle(pane: &mut Pane) {
		pane.sync();
		pane.now += 2000.0;
		pane.app.ui.update(pane.now);
	}
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "@", "cursor": 1}},
			]},
		]}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
			{"id": "pk", "k": "picker", "p": {
				"modal": false,
				"size": "md",
				"search": "bar",
				"anchor": {"caret": "ed"},
				"query": "",
				"placeholder": "Search",
				"scopes": [
					{"id": "files", "label": "Files", "icon": "file", "count": 78},
					{"id": "models", "label": "Models", "icon": "cpu"},
					{"id": "agents", "label": "Agents", "icon": "users", "count": 2},
				],
				"items": [{"id": "a", "label": "main.rs"}],
				"selected": "a",
			}},
		]}],
		["focus", "ed"],
	]));
	settle(&mut pane);
	assert_eq!(row(&mut pane), ["files", "models", "agents"], "unscoped: every scope, in order");
	let pill = all(&pane, ".pk-sb-pill")[0];
	let first = all(&pane, ".pk-sb")[0];
	// The pill is the search: its placeholder, which gives way to the selected
	// item's label completing it.
	let ph = all(&pane, ".pk-sb-pill .ph")[0];
	assert_eq!(pane.app.ui.text_content(ph), "Search");
	assert!(!pane.shown(ph), "the completion takes the placeholder's place");
	assert_eq!(only_text(&pane, ".pk-sb-pill .pk-sb-gh.label"), "main.rs");
	let (bar, sheet) = (all(&pane, ".pk-sbar")[0], all(&pane, ".pk-sheet")[0]);
	let composer = pane.el("composer").expect("the composer");
	let ui = &mut pane.app.ui;
	assert!(ui.rect(pill).raw().right() <= ui.rect(first).raw().x, "the pill leads the bubbles");
	// The bar stands between the sheet and the composer it is anchored by.
	let (bar, sheet, composer) = (ui.rect(bar).raw(), ui.rect(sheet).raw(), ui.rect(composer).raw());
	assert!(bar.h > 0.0 && sheet.h > 0.0);
	let under = sheet.bottom() <= bar.y && bar.bottom() <= composer.y;
	let over = composer.bottom() <= bar.y && bar.bottom() <= sheet.y;
	assert!(under || over, "sheet {sheet:?}, bar {bar:?}, composer {composer:?}");

	// A scope picked: its icon leads the pill, its count ends it, and the
	// row starts with the scope after it, wrapping.
	pane.frame(json!([["set", "pk", {"scope": "agents", "placeholder": "Agents"}]]));
	settle(&mut pane);
	assert_eq!(row(&mut pane), ["files", "models"]);
	let lead = all(&pane, ".pk-sb-lead")[0];
	assert_eq!(value(&pane, lead).as_deref(), Some("agents"));
	assert_eq!(pane.app.ui.text_content(pill), "Agentsmain.rs2");

	// A bubble asks for its scope; the pill's icon gives the active one up.
	let files = all(&pane, ".pk-sb")[0];
	pane.click(files);
	pane.click(lead);
	let asked: Vec<Value> = pane
		.events()
		.into_iter()
		.filter(|ev| ev["ev"] == "action" && ev["act"] == "scope")
		.map(|ev| ev["value"].clone())
		.collect();
	assert_eq!(asked, [json!("files"), json!("agents")]);
}

#[test]
fn a_sheet_by_the_composer_hugs_the_rows_a_query_leaves() {
	fn rows(n: usize) -> Value {
		(0..n)
			.map(|i| json!({"id": format!("i{i}"), "label": format!("item {i}")}))
			.collect()
	}
	/// Lets the sheet's height ease out.
	fn settle(pane: &mut Pane) {
		pane.sync();
		pane.now += 2000.0;
		pane.app.ui.update(pane.now);
	}
	let mut pane = Pane::new();
	// Room for all twelve rows: a smaller pane caps the list at a few
	// (`sf-short-list`).
	pane.app.ui.set_viewport(1200.0, 700.0, 1.0);
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "@", "cursor": 1}},
			]},
		]}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
			{"id": "pk", "k": "picker", "p": {
				"modal": false,
				"size": "md",
				"search": "bar",
				"anchor": {"caret": "ed"},
				"query": "",
				"scopes": [
					{"id": "files", "label": "Files", "icon": "file"},
					{"id": "models", "label": "Models", "icon": "cpu"},
				],
				"items": rows(12),
				"selected": "i0",
			}},
		]}],
		["focus", "ed"],
	]));
	settle(&mut pane);
	let picker = pane.el("pk").expect("the picker");
	let sheet = all(&pane, ".pk-sheet")[0];
	let full = pane.app.ui.rect(sheet).raw();
	let drop = pane.app.ui.has_class(picker, "drop");

	// Two rows left: the sheet shrinks to them on the side it was on, its
	// edge by the composer where it was.
	pane.frame(json!([["set", "pk", {"query": "item 1", "items": rows(2), "selected": "i0"}]]));
	settle(&mut pane);
	let narrowed = pane.app.ui.rect(sheet).raw();
	assert!(narrowed.h < full.h / 2.0, "full {full:?}, narrowed {narrowed:?}");
	assert_eq!(pane.app.ui.has_class(picker, "drop"), drop);
	let edge = |r: gfx::Rect| if drop { r.y } else { r.bottom() };
	assert!((edge(narrowed) - edge(full)).abs() < 0.5, "full {full:?}, narrowed {narrowed:?}");

	// The query cleared: every row back, the sheet as tall as before.
	pane.frame(json!([["set", "pk", {"query": "", "items": rows(12), "selected": "i0"}]]));
	settle(&mut pane);
	assert!((pane.app.ui.rect(sheet).raw().h - full.h).abs() < 0.5);
}

/// Lets a model sheet place itself and its height ease out.
fn settle_model_sheet(pane: &mut Pane) {
	for _ in 0..3 {
		pane.sync();
		pane.now += 2000.0;
		pane.app.ui.update(pane.now);
	}
}

/// A model sheet (`pk`) of five rows by the composer under `lines` lines of
/// chat, with the slider `level`.
fn model_sheet(lines: usize, level: &Value) -> Pane {
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(1200.0, 700.0, 1.0);
	let chat: Vec<Value> = (0..lines)
		.map(|i| json!({"id": format!("m{i}"), "k": "text", "p": {"text": format!("line {i}")}}))
		.collect();
	let items: Vec<Value> = (0..5)
		.map(|i| json!({"id": format!("i{i}"), "label": format!("item {i}")}))
		.collect();
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": chat}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "", "cursor": 0}},
			]},
		]}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
			{"id": "pk", "k": "picker", "p": {"size": "md", "search": "list", "anchor": "composer",
				"query": "", "items": items, "selected": "i0", "level": level}},
		]}],
	]));
	settle_model_sheet(&mut pane);
	pane
}

/// Whether the model sheet hangs under the composer.
fn model_sheet_drops(pane: &Pane) -> bool {
	let picker = pane.el("pk").expect("the picker");
	pane.app.ui.has_class(picker, "drop")
}

/// A thinking slider at its first step, with a step per id.
fn thinking(ids: &[&str]) -> Value {
	let steps: Vec<Value> = ids
		.iter()
		.map(|id| json!({"id": id, "label": id}))
		.collect();
	json!({"label": "Thinking", "value": ids.first(), "steps": steps})
}

#[test]
fn a_model_sheet_stays_on_its_side_of_the_composer_as_its_slider_goes() {
	// The model switcher's slider goes while a model without thinking levels
	// is highlighted. Where only the sheet without it fits over the composer,
	// the shorter sheet jumped from under the composer to over it.
	let level = thinking(&["low", "high"]);
	let mut between = 0;
	// Each line of chat seats the composer lower.
	for lines in 1..20 {
		let mut pane = model_sheet(lines, &level);
		let side = model_sheet_drops(&pane);
		between += usize::from(side != model_sheet_drops(&model_sheet(lines, &Value::Null)));
		pane.frame(json!([["set", "pk", {"level": null, "selected": "i4"}]]));
		settle_model_sheet(&mut pane);
		assert_eq!(model_sheet_drops(&pane), side, "without the slider, {lines} lines");
		pane.frame(json!([["set", "pk", {"level": level, "selected": "i0"}]]));
		settle_model_sheet(&mut pane);
		assert_eq!(model_sheet_drops(&pane), side, "with it again, {lines} lines");
	}
	assert!(between > 0, "no seat where only the shorter sheet fits over the composer");
}

#[test]
fn a_model_sheet_stays_on_its_side_of_the_composer_as_its_slider_comes() {
	// Opened on a model without thinking levels, the sheet grows by the slider
	// of the next model highlighted: where only the shorter sheet fits over
	// the composer, it jumped under it.
	let level = thinking(&["low", "high"]);
	let mut between = 0;
	for lines in 1..20 {
		let mut pane = model_sheet(lines, &json!({"steps": []}));
		let side = model_sheet_drops(&pane);
		between += usize::from(side != model_sheet_drops(&model_sheet(lines, &level)));
		for (level, selected) in [(&level, "i4"), (&Value::Null, "i0"), (&level, "i4")] {
			pane.frame(json!([["set", "pk", {"level": level, "selected": selected}]]));
			settle_model_sheet(&mut pane);
			assert_eq!(model_sheet_drops(&pane), side, "level {level}, {lines} lines");
		}
	}
	assert!(between > 0, "no seat where only the shorter sheet fits over the composer");
}

#[test]
fn a_slider_drag_ends_when_its_steps_are_replaced() {
	// The keys move the highlight to another model while the pointer holds
	// the slider: the release indexed the new steps with the old step.
	/// Presses the slider's last step; returns where.
	fn press_top(pane: &mut Pane) -> Vec2 {
		let track = all(pane, ".pk-lv-track")[0];
		let r = pane.app.ui.rect(track).raw();
		let at = Vec2::new(r.right() - 2.0, r.center().y);
		pane.press(at, 1);
		assert!(pane.app.ui.has_class(all(pane, ".pk-level")[0], "drag"));
		at
	}
	/// The steps the slider sent.
	fn sent(pane: &mut Pane) -> Vec<Value> {
		pane
			.events()
			.into_iter()
			.filter(|ev| ev["act"] == "level")
			.map(|ev| ev["value"].clone())
			.collect()
	}
	let neon = thinking(&["low", "high", "xhigh"]);
	let mut pane = model_sheet(3, &neon);
	let at = press_top(&mut pane);
	pane.release(at);
	assert_eq!(sent(&mut pane), [json!("xhigh")]);

	for next in [
		thinking(&["low", "high"]),
		thinking(&["low", "medium", "max"]),
		json!({"steps": []}),
		Value::Null,
	] {
		let mut pane = model_sheet(3, &neon);
		let at = press_top(&mut pane);
		pane.frame(json!([["set", "pk", {"level": next, "selected": "i4"}]]));
		settle_model_sheet(&mut pane);
		pane.release(at);
		assert_eq!(sent(&mut pane), Vec::<Value>::new(), "{next}");
		assert!(!pane.app.ui.has_class(all(&pane, ".pk-level")[0], "drag"), "{next}");
		// Back on the first model the slider shows the program's step.
		pane.frame(json!([["set", "pk", {"level": neon, "selected": "i0"}]]));
		settle_model_sheet(&mut pane);
		assert_eq!(only_text(&pane, ".pk-lv-name"), "low", "{next}");
	}
}

#[test]
fn a_list_reading_up_names_each_group_under_its_items() {
	// omp's `@` list reads up from its bar, the first item by it: a group's
	// header over its items read as the whole list's. Each header sits under
	// its items instead, and the group of the bottom rows sticks to the
	// bottom while its header is scrolled away under it.
	fn settle(pane: &mut Pane) {
		pane.sync();
		pane.now += 2000.0;
		pane.app.ui.update(pane.now);
		pane.sync();
	}
	let ids = |p: &'static str| (0..20).map(move |i| format!("{p}{i}"));
	let items: Vec<Value> = ids("m")
		.chain(ids("f"))
		.map(|id| json!({"id": id, "label": id}))
		.collect();
	let order: Vec<Value> = iter::once(json!({"group": "models", "label": "Models"}))
		.chain(ids("m").map(Value::from))
		.chain([json!({"group": "files", "label": "Files"})])
		.chain(ids("f").map(Value::from))
		.collect();
	let mut pane = Pane::new();
	// As a pane lays the chat out: the composer at the bottom, the layer over
	// everything.
	let ui = &mut pane.app.ui;
	ui.set_viewport(1200.0, 700.0, 1.0);
	ui.set_style(pane.host, "height:560px".to_owned());
	let layer = ui.children(ui.body())[2];
	ui.set_style(layer, "position:absolute;left:0;top:0;width:1200px;height:700px".to_owned());
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "@", "cursor": 1}},
			]},
		]}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
			{"id": "pk", "k": "picker", "p": {
				"modal": false,
				"size": "md",
				"search": "bar",
				"flow": "up",
				"anchor": {"caret": "ed"},
				"query": "",
				"scopes": [
					{"id": "files", "label": "Files", "icon": "file"},
					{"id": "models", "label": "Models", "icon": "cpu"},
				],
				"items": items,
				"order": order,
				"selected": "m0",
			}},
		]}],
		["focus", "ed"],
	]));
	settle(&mut pane);
	let [scroll] = all(&pane, ".pk-scroll")[..] else {
		panic!("one list")
	};
	let [sticky] = all(&pane, ".pk-sticky")[..] else {
		panic!("one sticky header")
	};
	// The mounted rows top to bottom, headers as `[label]`.
	let rows = |pane: &Pane| {
		let ui = &pane.app.ui;
		let mut rows: Vec<(f32, String)> = all(pane, ".pk-rows > .pk-row")
			.into_iter()
			.map(|r| {
				let text = ui.text_content(r);
				(
					ui.rect_now(r).raw().y,
					if ui.has_class(r, "grp") {
						format!("[{text}]")
					} else {
						text
					},
				)
			})
			.collect();
		rows.sort_by(|a, b| a.0.total_cmp(&b.0));
		rows.into_iter().map(|(_, name)| name).collect::<Vec<_>>()
	};
	// The sticky header's label, or none while it hides.
	let stuck = |pane: &Pane| {
		let ui = &pane.app.ui;
		(!ui.has_class(sticky, "sf-hidden")).then(|| {
			let (s, list) = (ui.rect_now(sticky).raw(), ui.rect_now(scroll).raw());
			assert!((s.bottom() - list.bottom()).abs() < 0.5, "{s:?} holds {list:?}'s bottom");
			ui.text_content(sticky)
		})
	};
	let shown = rows(&pane);
	assert!(shown.ends_with(&["m1".into(), "m0".into(), "[Models]".into()]), "{shown:?}");
	assert_eq!(stuck(&pane), None, "every header in sight names its rows");

	// The list scrolled so `y` is the Files header's bottom less the view's.
	let scroll_by_files = |pane: &mut Pane, y: f32| {
		let ui = &mut pane.app.ui;
		let list = ui.children(scroll)[0];
		// The Files header is entry 20 reading up: 20 files over it.
		let bottom = ui.offset_in(list, scroll)[1] + ui.item_top(list, 21);
		let at = bottom - ui.client_size(scroll).h + y;
		ui.scroll_to(scroll, 0.0, at, ScrollBehavior::Instant);
		settle(pane);
	};
	// Its header 10px under the bottom: the files over it are named there.
	scroll_by_files(&mut pane, -10.0);
	assert_eq!(stuck(&pane).as_deref(), Some("Files"));
	let shown = rows(&pane);
	let files = shown
		.iter()
		.position(|r| r == "[Files]")
		.expect("the Files header mounted");
	assert!(shown[..files].iter().all(|r| r.starts_with('f')), "{shown:?}");
	assert!(
		shown[files + 1..]
			.iter()
			.all(|r| r.starts_with('m') || r == "[Models]"),
		"{shown:?}"
	);
	// The header two rows up: the models at the bottom are named there.
	scroll_by_files(&mut pane, 80.0);
	assert_eq!(stuck(&pane).as_deref(), Some("Models"));
	// The header just over the bottom edge names the files itself.
	scroll_by_files(&mut pane, 10.0);
	assert_eq!(stuck(&pane), None);
}

#[test]
fn a_sheet_rising_from_the_composer_clears_the_dialog_over_it() {
	let mut pane = Pane::new();
	// A long chat seats the composer at the pane's bottom, so the sheet rises.
	let chat: Vec<Value> = (0..60)
		.map(|i| json!({"id": format!("m{i}"), "k": "text", "p": {"text": format!("line {i}")}}))
		.collect();
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": chat}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "column", "k": "col", "c": [
				{"id": "dialog", "k": "col", "p": {"role": "omp.dock.dialog"}, "c": [
					{"id": "call", "k": "card", "p": {"role": "omp.app.live"}, "c": [
						{"id": "phase", "k": "text", "p": {"text": "listening"}},
					]},
				]},
				{"id": "composer", "k": "col", "p": {"role": "omp.editor", "folded": true}, "c": [
					{"id": "ed", "k": "editor", "p": {"text": "", "cursor": 0}},
				]},
			]},
		]}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
			{"id": "pk", "k": "picker", "p": {
				"size": "md",
				"anchor": "composer",
				"items": [{"id": "a", "label": "Alpha"}, {"id": "b", "label": "Beta"}],
				"selected": "a",
			}},
		]}],
	]));
	for _ in 0..3 {
		pane.sync();
		pane.now += 1000.0;
		pane.app.ui.update(pane.now);
	}
	let rect = |id: NodeId| pane.app.ui.rect_now(id).raw();
	let dialog = rect(pane.el("dialog").expect("the dialog"));
	let composer = rect(pane.el("composer").expect("the composer"));
	let sheet = rect(all(&pane, ".pk-sheet")[0]);
	assert!(dialog.h > 0.0 && dialog.bottom() <= composer.y, "{dialog:?} over {composer:?}");
	assert!(
		sheet.h > 0.0 && (sheet.bottom() <= dialog.y || sheet.y >= composer.bottom()),
		"sheet {sheet:?}, dialog {dialog:?}, composer {composer:?}"
	);
}

#[test]
fn a_scope_bar_takes_the_typed_query_and_the_caret_from_its_anchor_editor() {
	/// The picker node: its search as `search`, the query `query` typed as
	/// offsets 9.. of the editor's text.
	fn picker(search: &str, query: &str) -> Value {
		json!({"id": "pk", "k": "picker", "p": {
			"modal": false,
			"size": "md",
			"search": search,
			"anchor": {"caret": "ed", "query": [9, 9 + query.len()]},
			"query": query,
			"placeholder": "Search",
			"scopes": [
				{"id": "files", "label": "Files", "icon": "file"},
				{"id": "models", "label": "Models", "icon": "cpu"},
			],
			"items": [{"id": "a", "label": "main.rs"}],
			"selected": "a",
		}})
	}
	/// The text the editor leaves out of its drawing, and whether any of it
	/// is laid out.
	fn elided(pane: &Pane) -> (String, bool) {
		let spans = all(pane, ".sf-ed-elided");
		let text = spans.iter().map(|&s| pane.app.ui.text_content(s)).collect();
		(text, spans.iter().any(|&s| pane.shown(s)))
	}
	/// Whether the editor's caret is hidden.
	fn caret_hidden(pane: &Pane) -> bool {
		let caret = all(pane, ".sf-editor .sf-caret")[0];
		pane
			.app
			.ui
			.node(caret)
			.style()
			.computed
			.is(Property::Visibility, Keyword::Hidden)
	}
	/// The scope bubbles shown.
	fn bubbles(pane: &Pane) -> usize {
		all(pane, ".pk-sb")
			.into_iter()
			.filter(|&b| !pane.app.ui.has_class(b, "off"))
			.count()
	}
	/// Lets the bar's flow run out.
	fn settle(pane: &mut Pane) {
		pane.sync();
		pane.now += 2000.0;
		pane.app.ui.update(pane.now);
	}
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "look at @ma now", "cursor": 11}},
			]},
		]}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [picker("bar", "ma")]}],
		["focus", "ed"],
	]));
	settle(&mut pane);
	// The query is the pill's, with the caret; the editor's text is whole,
	// so every offset holds, but the query's part of it is laid out nowhere.
	assert_eq!(elided(&pane), ("ma".to_owned(), false));
	assert_eq!(only_text(&pane, ".sf-ed-text"), "look at @ma now");
	assert!(caret_hidden(&pane));
	// The selected item's label completes the query: the rest of it after.
	assert_eq!(only_text(&pane, ".pk-sb-pill:not(.pk-sb-hot)"), "main.rs");
	assert_eq!(only_text(&pane, ".pk-sb-pill .pk-sb-gh"), "in.rs");
	let caret = all(&pane, ".pk-sb-pill .caret")[0];
	assert!(pane.shown(caret), "the pill draws the caret");
	// While a query is typed the pill is the whole bar.
	assert_eq!(bubbles(&pane), 0);
	let (pill, bar) = (all(&pane, ".pk-sb-pill")[0], all(&pane, ".pk-sbar")[0]);
	let (pill, bar) = (pane.app.ui.rect(pill).raw(), pane.app.ui.rect(bar).raw());
	assert!((pill.w - bar.w).abs() < 0.5, "pill {pill:?} in bar {bar:?}");

	// Typed on: the range follows.
	pane.frame(json!([
		["set", "ed", {"text": "look at @main now", "cursor": 13}],
		["set", "pk", {"query": "main", "anchor": {"caret": "ed", "query": [9, 13]}}],
	]));
	pane.sync();
	assert_eq!(elided(&pane), ("main".to_owned(), false));
	assert_eq!(only_text(&pane, ".pk-sb-pill:not(.pk-sb-hot)"), "main.rs");
	assert_eq!(only_text(&pane, ".pk-sb-pill .pk-sb-gh"), ".rs");

	// The query emptied: nothing is left out but the caret, which stays the
	// pill's, and the scopes are back.
	pane.frame(json!([
		["set", "ed", {"text": "look at @ now", "cursor": 9}],
		["set", "pk", {"query": "", "anchor": {"caret": "ed", "query": [9, 9]}}],
	]));
	settle(&mut pane);
	assert_eq!(elided(&pane), (String::new(), false));
	assert!(caret_hidden(&pane));
	assert_eq!(bubbles(&pane), 2);

	// The picker gone, the editor draws its text and its caret again.
	pane.frame(json!([
		["set", "ed", {"text": "look at @ma now", "cursor": 11}],
		["set", "pk", {"query": "ma", "anchor": {"caret": "ed", "query": [9, 11]}}],
	]));
	pane.sync();
	assert_eq!(elided(&pane).0, "ma");
	pane.frame(json!([["del", "pk"]]));
	pane.sync();
	assert_eq!(elided(&pane), (String::new(), false));
	assert!(!caret_hidden(&pane));

	// A search in the sheet's head shows the query beside the editor's: the
	// editor keeps its own.
	pane.frame(json!([["add", "pk", "layer", null, picker("head", "ma")]]));
	pane.sync();
	assert_eq!(elided(&pane), (String::new(), false));
	assert!(!caret_hidden(&pane));
}

#[test]
fn tiles_light_the_selected_item_and_leave_the_arrows_to_the_program() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "ed", "k": "editor", "p": {"text": "@", "cursor": 1}},
		]}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
			{"id": "pk", "k": "picker", "p": {
				"modal": false,
				"size": "md",
				"search": "none",
				"layout": "tiles",
				"anchor": {"caret": "ed"},
				"columns": [{"id": "meta"}, {"id": "right"}],
				"items": [
					{"id": "ns:models", "label": "Models", "detail": "Tag a model", "icon": "cpu",
						"facts": {"meta": "@m:", "right": "25"}},
					{"id": "ns:agents", "label": "Agents", "detail": "Tag an agent", "icon": "users",
						"facts": {"meta": "@p2p:"}},
				],
				"selected": "ns:agents",
			}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	let tiles = all(&pane, ".pk-cell");
	let ui = &pane.app.ui;
	let ids: Vec<String> = tiles
		.iter()
		.filter_map(|&t| {
			ui.attr(t, "data-v")
				.and_then(|v| v.text())
				.map(|v| v.into_owned())
		})
		.collect();
	assert_eq!(ids, ["ns:models", "ns:agents"], "one tile per item, in order");
	let lit: Vec<bool> = tiles.iter().map(|&t| ui.has_class(t, "sel")).collect();
	assert_eq!(lit, [false, true]);
	let line = |pane: &Pane| pane.app.ui.text_content(all(pane, ".pk-tdesc")[0]);
	assert_eq!(line(&pane), "@p2p:Tag an agent", "the lit tile's short name and detail");

	// The pointer over another tile lights it and swaps the line, leaving the
	// selection to the program.
	let models = pane.app.ui.rect(tiles[0]).raw().center();
	pane.move_to(models);
	pane.sync();
	assert!(pane.app.ui.has_class(tiles[0], "hot"));
	assert_eq!(line(&pane), "@m:Tag a model");
	assert!(pane.events().is_empty(), "hovering sends nothing");

	pane.click(tiles[0]);
	let picked = pane.events();
	assert!(
		picked
			.iter()
			.any(|ev| ev["ev"] == "select" && ev["item"] == "ns:models"),
		"a click selects the tile: {picked:?}"
	);

	// ←/→ walk the tiles: they are the program's, not the caret's.
	let ui = &pane.app.ui;
	for cmd in [EditCommand::MoveLeft { extend: false }, EditCommand::MoveRight { extend: false }] {
		assert!(!pane.view.accepts(ui, EditOp::Command(cmd)));
	}
}

#[test]
fn snug_session_cards_animate_from_one_line_to_two_without_replaying_detail_reveal() {
	let mut pane = Pane::new();
	pane.app.ui.set_viewport(720.0, 520.0, 1.0);
	let base_items = json!([
		{"id": "s1", "label": "Diagnose glass depth"},
		{"id": "s2", "label": "Audit themes"},
	]);
	pane.frame(json!([
		["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
			"role": "omp.picker.sessions",
			"size": "lg",
			"layout": "cards",
			"density": "snug",
			"preview": "none",
			"query": "",
			"items": base_items,
			"order": ["s1", "s2"],
			"selected": "s1",
		}}]
	]));
	pane.sync();
	let row_box = |pane: &mut Pane, id: &str| {
		let node = all(pane, ".pk-row")
			.into_iter()
			.find(|&n| {
				pane
					.app
					.ui
					.attr(n, "data-v")
					.and_then(|v| v.text())
					.as_deref()
					== Some(id)
			})
			.expect("row mounted");
		(node, pane.app.ui.rect(node).raw())
	};
	let (_, r1_before) = row_box(&mut pane, "s1");
	let (_, r2_before) = row_box(&mut pane, "s2");
	let h1 = r1_before.h;
	assert!(h1 < 35.0, "one-line snug card starts compact: {h1}");
	assert!((r2_before.y - (r1_before.y + r1_before.h)).abs() < 1.0);

	// Searching adds a matching passage on s1: height transitions smoothly and
	// reveals detail once.
	pane.frame(json!([[
		"set", "pk", {
			"query": "apple",
			"items": [
				{"id": "s1", "label": "Diagnose glass depth", "detail": "go deeper into apple design"},
				{"id": "s2", "label": "Audit themes"},
			],
			"order": ["s1", "s2"],
		}
	]]));
	pane.sync();
	let (n1, _) = row_box(&mut pane, "s1");
	assert!(
		all(&pane, ".pk-detail")
			.iter()
			.any(|&d| pane.app.ui.has_class(d, "detail-in")),
		"first reveal marks detail-in"
	);
	// Mid-transition (35ms into the 200ms ease-out): s1 is mid-growth and s2 +
	// selbar follow flush.
	pane.now = 35.0;
	pane.app.ui.update(pane.now);
	pane.app.ui.update(pane.now);
	let (_, r1_mid) = row_box(&mut pane, "s1");
	let (_, r2_mid) = row_box(&mut pane, "s2");
	let selbar = all(&pane, ".pk-selbar")[0];
	let sel_mid = pane.app.ui.rect(selbar).raw();
	assert!(r1_mid.h > h1 + 2.0 && r1_mid.h < 48.0, "row is animating mid-transition: {}", r1_mid.h);
	assert!(
		(sel_mid.h - r1_mid.h).abs() < 1.5,
		"selection bar grows in lockstep with row: {} vs {}",
		sel_mid.h,
		r1_mid.h
	);
	assert!(
		(r2_mid.y - (r1_mid.y + r1_mid.h)).abs() < 1.5,
		"row below glides flush with growing row: {} vs {}",
		r2_mid.y,
		r1_mid.y + r1_mid.h
	);

	// Settled after 300ms: s1 reaches full 2-line height, s2 stays compact
	// 1-line.
	pane.now = 300.0;
	pane.app.ui.update(pane.now);
	pane.app.ui.update(pane.now);
	let (_, r1_after) = row_box(&mut pane, "s1");
	let (_, r2_after) = row_box(&mut pane, "s2");
	assert!(r1_after.h > h1 + 15.0, "settled two-line row grew: {} -> {}", h1, r1_after.h);
	assert!((r2_after.h - h1).abs() < 1.0, "title-only row stays compact: {}", r2_after.h);
	let _ = n1;

	// Refining the query while s1 already has a detail must NOT replay
	// detail-in.
	pane.frame(json!([[
		"set", "pk", {
			"query": "apple design",
			"items": [
				{"id": "s1", "label": "Diagnose glass depth", "detail": "go deeper into apple design guidelines"},
				{"id": "s2", "label": "Audit themes"},
			],
			"order": ["s1", "s2"],
		}
	]]));
	pane.sync();
	assert!(
		!all(&pane, ".pk-detail")
			.iter()
			.any(|&d| pane.app.ui.has_class(d, "detail-in")),
		"refining an already two-line row does not replay detail-in"
	);
}

/// Every attached element drawing node `id`, in creation order: one per view
/// showing it.
fn drawn_all(pane: &Pane, id: &str) -> Vec<NodeId> {
	let ui = &pane.app.ui;
	ui.nodes
		.iter()
		.filter_map(|(nid, node)| {
			(ui.is_attached(nid)
				&& node
					.attr("data-id".into())
					.and_then(|v| v.text())
					.is_some_and(|v| v == id))
			.then_some(nid)
		})
		.collect()
}

#[test]
fn a_hovercard_belongs_to_the_pane_under_the_pointer_and_leaves_the_one_it_left() {
	let mut pane = Pane::new();
	pane.mount_beside();
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "far", "k": "text", "p": {"text": "elsewhere"}},
		]}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "pill", "k": "text",
				"p": {"text": "2 jobs", "title": "2 jobs running", "hovercard": job_card("bench", 3)}},
		]}],
	]));
	pane.sync();
	let pills = drawn_all(&pane, "pill");
	assert_eq!(pills.len(), 2, "each pane draws the pill");
	point_at_el(&mut pane, pills[0]);
	wait(&mut pane, 400.0);
	let cards = with_class(&pane, "sf-hovercard");
	assert_eq!(cards.len(), 1, "the hovered pane's card alone");
	let first = cards[0];
	assert!(pane.app.ui.has_class(pills[0], "sf-hc-open"));
	// The pointer crosses into the other pane's chat, onto the same node
	// there: the first pane's hover is stale, so its card closes after its
	// grace and never stands for the other pane's pill.
	point_at_el(&mut pane, pills[1]);
	wait(&mut pane, 600.0);
	let cards = with_class(&pane, "sf-hovercard");
	assert_eq!(cards.len(), 1, "one card, the other pane's: {cards:?}");
	assert_ne!(cards[0], first, "the first pane's card closed");
	assert!(!pane.app.ui.contains(first) || !pane.app.ui.is_attached(first));
	assert!(!pane.app.ui.has_class(pills[0], "sf-hc-open"), "its title is back");
	assert!(pane.app.ui.has_class(pills[1], "sf-hc-open"));
}

#[test]
fn a_document_read_anew_at_the_same_sequence_redraws_what_the_view_derived() {
	let run = |intent: &str, ask: &str| {
		vec![
			json!({"id": "q", "k": "md", "p": {"text": ask}}),
			bash("t0", intent, "done"),
			bash("t1", "Test it", "done"),
			answer("a"),
		]
	};
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&run("Build it", "Why?"));
	let head = with_class(&pane, "sf-work-head")[0];
	pane.click(head);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), ["Build it", "Test it"]);
	// The same ops on another document (a session read anew): the same
	// sequence, another instance, other words. Nothing the view derived
	// from the first may stand for the second.
	let mut other = Pane::new();
	other.main(&run("Ship it", "How?"));
	assert_eq!(other.seq, pane.seq, "the same sequence");
	let config = stencil_term::Config { surfaces: true, ..stencil_term::Config::default() };
	pane.screen =
		std::mem::replace(&mut other.screen, stencil_term::Screen::with_config(10, 4, config));
	pane.sync();
	pane.pass(FOLDED_MS);
	let q = pane.el("q").expect("drawn");
	assert!(pane.app.ui.text_content(q).contains("How?"), "the block reads the new document");
	assert_eq!(work_lines(&pane), ["Ship it", "Test it"], "the fold read it anew");
	for id in ["t0", "t1"] {
		let el = pane.el(id).expect("drawn");
		assert!(pane.app.ui.has_class(el, "sf-folded"), "{id} folds under its line");
	}
}

#[test]
fn a_diff_fit_before_its_sync_never_mounts_rows_of_the_old_revision() {
	let text = |n: usize| {
		let mut added = String::new();
		for i in 0..n {
			let _ = writeln!(added, "+line {i}");
		}
		format!("@@ -0,0 +1,{n} @@\n{added}")
	};
	let mut pane = Pane::new();
	pane.main(&[json!({"id": "d", "k": "diff", "p": {"text": text(6), "mode": "unified"}})]);
	pane.sync();
	assert_eq!(all(&pane, "[data-id='d'] .sf-dl").len(), 6);
	// A new revision arrives and the host lays the pane out at a new width
	// and fits before the walk draws it: the fit takes the revision first.
	pane.frame(json!([["set", "d", {"text": text(3)}]]));
	pane.app.ui.set_viewport(640.0, 600.0, 1.0);
	pane.fit();
	assert!(!pane.view.crashed(), "the fit draws no row off the old layout");
	assert!(all(&pane, "[data-id='d'] .sf-dl").len() <= 3, "no row of the old revision");
	pane.sync();
	assert_eq!(all(&pane, "[data-id='d'] .sf-dl").len(), 3, "the new rows show");
}

#[test]
fn a_run_moved_by_a_block_before_it_keeps_its_lines_their_focus_and_the_selection() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.main(&[
		json!({"id": "q", "k": "md", "p": {"text": "Why?"}}),
		bash("t0", "Build it", "done"),
		// A line that opens something takes focus.
		ran("t1", "Test it", "done"),
		answer("a"),
	]);
	let head = with_class(&pane, "sf-work-head")[0];
	// Folded, a run this short lines up its steps' lines under its head.
	let folded = work_lines(&pane);
	pane.click(head);
	pane.sync();
	pane.pass(FOLDED_MS);
	let line = work_line(&pane, "Test it");
	let q = pane.el("q").expect("drawn");
	let r = pane.app.ui.rect(q).raw();
	// A drag selects the block's text (a press on it, like a browser's,
	// takes focus from the line), then the line takes focus back.
	drag_select(
		&mut pane,
		Vec2::new(r.x + 1.0, r.center().y),
		Vec2::new(r.x + r.w - 1.0, r.center().y),
	);
	pane.app.ui.focus(line);
	let selected = stencil_ui::input::selection_text(&pane.app.ui);
	assert!(selected.contains("Why"), "{selected:?}");
	// A block arrives before the run: everything after it moves down a
	// place in `main`.
	pane
		.frame(json!([["add", "p", "main", "q", {"id": "p", "k": "md", "p": {"text": "Earlier."}}]]));
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_line(&pane, "Test it"), line, "the line keeps its element");
	assert_eq!(pane.app.ui.focused(), Some(line), "and its focus");
	assert_eq!(pane.el("q"), Some(q), "the moved block keeps its element");
	assert_eq!(stencil_ui::input::selection_text(&pane.app.ui), selected, "and the selection");
	let kids = pane.app.ui.children(pane.region()).to_vec();
	let at = kids.iter().position(|&c| c == line).expect("seated");
	assert_eq!(kids.get(at + 1).copied(), pane.el("t1"), "right before its step's block");
	// The run folds back to its head: it shows as it did folded, its lines
	// where they stand, and its blocks fold.
	pane.click(head);
	pane.sync();
	pane.pass(FOLDED_MS);
	assert_eq!(work_lines(&pane), folded);
	assert_eq!(work_line(&pane, "Test it"), line, "the line keeps its element");
	let t1 = pane.el("t1").expect("drawn");
	assert!(pane.app.ui.has_class(t1, "sf-folded"));
	assert!(pane.app.ui.attr(t1, "inert").is_none(), "no closing is left behind");
}

#[test]
fn nerd_icon_normalized_composer_chips_still_match_draft_labels_and_unfold_pastes() {
	let mut pane = Pane::new();
	let pasted = "sooo\nI know\nline 3";
	pane.frame(json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "comp", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "chips", "k": "row", "p": {"role": "omp.composer.chips"}, "c": [
				{"id": "c_img", "k": "card", "p": {
					"role": "omp.composer.chip", "kind": "image",
					"head": [{"s": "strong icon", "t": "\u{f03e}"}, {"s": "strong", "t": "#1"}],
				}, "c": [
					{"id": "c_img_p", "k": "image", "p": {"blob": "b1", "alt": "\u{f03e} #1"}},
					{"id": "c_img_m", "k": "text", "p": {"spans": [{"t": "357x200", "s": "dim"}]}},
				]},
				{"id": "c_paste", "k": "card", "p": {
					"role": "omp.composer.chip", "kind": "paste",
					"head": [{"s": "strong icon", "t": "\u{f15c}"}, {"s": "strong", "t": "#1"}],
					"actions": {"click": "edit"},
				}, "c": [
					{"id": "c_paste_p", "k": "text", "p": {"spans": [{"t": "sooo\nI know", "s": "muted"}]}},
					{"id": "c_paste_m", "k": "text", "p": {"spans": [{"t": "+3 lines", "s": "dim"}]}},
				]},
			]},
			{"id": "ed", "k": "editor", "p": {
				"text": "\u{f03e} #1 \u{f15c} #1 ", "cursor": 10,
				"decor": [
					{"from": 0, "to": 4, "s": "accent strong", "atom": true,
						"richAtom": {"type": "image", "n": 1}},
					{"from": 5, "to": 9, "s": "accent strong", "atom": true,
						"richAtom": {"type": "paste", "n": 1, "content": pasted}, "plain": pasted},
				],
			}},
		]},
	]}]]));
	pane.sync();
	let surface = pane.screen.surfaces().live().expect("a live surface");
	let draft = pane.view.draft(&pane.app.ui, surface).expect("draft");
	assert_eq!(draft.attachments.len(), 2);
	assert_eq!(draft.attachments[0].label, "\u{f03e} #1");
	assert_eq!(draft.attachments[0].kind, AttachmentKind::Image);
	assert_eq!(draft.attachments[1].label, "\u{f15c} #1");
	assert_eq!(draft.attachments[1].kind, AttachmentKind::Text);
	assert_eq!(draft.attachments[1].expansion.as_deref(), Some(pasted));
}

#[test]
fn clicking_a_paste_card_or_inline_paste_atom_emits_edit_paste() {
	let mut pane = Pane::new();
	let pasted = "line one\nline two\nline three";
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "comp", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "chips", "k": "row", "p": {"role": "omp.composer.chips"}, "c": [
					{"id": "c_paste", "k": "card", "p": {
						"role": "omp.composer.chip", "kind": "paste",
						"head": [{"s": "strong icon", "t": "\u{f15c}"}, {"s": "strong", "t": "#1"}],
						"actions": {"click": "edit"},
					}},
				]},
				{"id": "ed", "k": "editor", "p": {
					"text": "\u{f15c} #1 ", "cursor": 5,
					"decor": [
						{"from": 0, "to": 4, "s": "accent strong", "atom": true,
							"richAtom": {"type": "paste", "n": 1, "content": pasted}, "plain": pasted},
					],
				}},
			]},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	pane.view.take();

	// Clicking the card emits EditPaste naming both the editor and the clickable
	// card.
	pane.click(pane.el("c_paste").unwrap());
	pane.sync();
	let want = Output::Pasted { text: pasted.into(), card: Some("c_paste".into()) };
	assert_eq!(pane.view.take(), [want.clone()]);

	// Clicking the inline paste atom emits the same editable Pasted, and no
	// action goes to the program.
	let inline = classed_under(&pane, "ed", "sf-ed-paste");
	pane.click(inline);
	pane.sync();
	assert_eq!(pane.view.take(), [want]);
}

/// Offscreen work runs keep only their lightweight model during rescan and
/// build their `.sf-work-head` DOM lazily when scrolled into the mounted
/// window.
#[test]
fn offscreen_work_runs_materialize_head_dom_lazily_on_scroll() {
	let mut pane = Pane::new();
	pane.work = true;
	pane.clip(240.0);
	let mut nodes = Vec::new();
	for turn in 0..40 {
		nodes.push(
			json!({"id": format!("q{turn}"), "k": "md", "p": {"text": format!("Question {turn}")}}),
		);
		nodes.push(json!({
			"id": format!("t{turn}"),
			"k": "tool",
			"p": {"role": "omp.tool.bash", "title": "Bash", "status": "done", "took": 2000}
		}));
		nodes.push(json!({
			"id": format!("a{turn}"),
			"k": "md",
			"p": {"text": format!("Answer {turn}\n\nLine two.\n\nLine three.")}
		}));
	}
	pane.main(&nodes);
	let initial_heads = with_class(&pane, "sf-work-head").len();
	assert!(
		initial_heads < 40,
		"offscreen runs must not eagerly build all 40 head DOM trees (got {initial_heads})"
	);
	assert!(initial_heads > 0, "visible runs still materialize their head DOM");

	// Scrolling to the end materializes the tail run's head with its label and
	// disclosure working normally.
	pane.scroll_end();
	pane.fit();
	let host = pane.app.ui.rect(pane.host).raw();
	let tail_heads = with_class(&pane, "sf-work-head");
	assert!(!tail_heads.is_empty(), "tail run materialized after scrolling to the end");
	// `with_class` iterates slotmap order and includes overscan heads
	// above/below the 240px scroll clip; pick a head actually visible inside
	// `pane.host`.
	let visible_head = tail_heads
		.into_iter()
		.find(|&h| {
			let r = pane.app.ui.rect(h).raw();
			r.h > 0.0 && r.center().y >= host.y && r.center().y <= host.y + host.h
		})
		.expect("at least one lazily materialized head sits inside the clipped viewport");
	let label = pane.child_text(visible_head, "sf-work-label");
	assert!(!label.is_empty(), "lazily materialized head paints its label");
	pane.click(visible_head);
	pane.sync();
	assert!(
		pane.app.ui.has_class(visible_head, "open"),
		"clicking a lazily materialized head toggles disclosure"
	);
}

/// ⇧⏎ in a list item of the prompt composer goes to the program as one
/// `edit`, measured against typing it has not shown yet; in any other field
/// the key is the program's.
#[test]
fn a_line_break_continues_a_numbered_list_in_the_prompt_composer_only() {
	let line_break = EditOp::Command(EditCommand::InsertNewline);
	let field = |kind: &str, part: serde_json::Value| {
		let mut pane = Pane::new();
		pane.frame(json!([
			["add", "dock", "s1", null, {"id": "dock", "k": "col", "p": part, "c": [
				{"id": "ed", "k": kind, "p": {"text": "1. on", "cursor": 5}},
			]}],
			["focus", "ed"],
		]));
		pane.sync();
		pane
	};
	let mut pane = field("editor", json!({"composerPart": "composer"}));
	pane.view.sent(&mut pane.app.ui, EditSent::Text("e"));
	let edited = pane
		.view
		.edit(&mut pane.app.ui, line_break)
		.expect("continues the list");
	assert_eq!(
		edited.event,
		Some(
			json!({"ev": "edit", "sf": "s1", "id": "ed", "from": 6, "to": 6, "text": "\n2. ", "cursor": 10, "len": 6})
		)
	);
	for (kind, part) in [("editor", json!({})), ("input", json!({"composerPart": "composer"}))] {
		let pane = field(kind, part);
		assert!(!pane.view.accepts(&pane.app.ui, line_break), "{kind}: the key is the program's");
	}
}

/// omp's composer turned to bash, Python or an answer keeps its row and
/// editor, and there a line break is omp's.
#[test]
fn a_line_break_is_omps_in_its_command_and_answer_editors() {
	let line_break = EditOp::Command(EditCommand::InsertNewline);
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "k", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
					{"id": "ed", "k": "editor", "p": {"text": "1. one", "cursor": 6}},
				]},
			]},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	assert!(pane.view.accepts(&pane.app.ui, line_break));
	for role in ["omp.editor.bash", "omp.editor.python", "omp.editor.ask"] {
		pane.frame(json!([["set", "k", {"role": role}]]));
		pane.sync();
		assert!(!pane.view.accepts(&pane.app.ui, line_break), "{role}");
	}
}

/// A program's composer holds code or an answer by its own props, with the
/// same editor in it; back to a prompt, a line break continues the list again.
#[test]
fn a_line_break_is_the_programs_while_its_composer_holds_code_or_an_answer() {
	let line_break = EditOp::Command(EditCommand::InsertNewline);
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "k", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "1. one", "cursor": 6}},
			]},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	assert!(pane.view.accepts(&pane.app.ui, line_break));
	for (id, on, off) in [
		("k", json!({"ask": true}), json!({"ask": false})),
		("k", json!({"markdown": false}), json!({"markdown": true})),
		("ed", json!({"lang": "sh"}), json!({"lang": ""})),
	] {
		pane.frame(json!([["set", id, on]]));
		pane.sync();
		assert!(!pane.view.accepts(&pane.app.ui, line_break), "{on}");
		pane.frame(json!([["set", id, off]]));
		pane.sync();
		assert!(pane.view.accepts(&pane.app.ui, line_break), "{off}");
	}
}

/// ⇧⏎ right after an arrow is the program's until its frame shows the caret
/// the arrow moved; the list then continues from there.
#[test]
fn a_line_break_waits_for_the_caret_an_arrow_moves() {
	let line_break = EditOp::Command(EditCommand::InsertNewline);
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "p": {"composerPart": "composer"}, "c": [
			{"id": "ed", "k": "editor", "p": {"text": "1. first", "cursor": 8}},
		]}],
		["focus", "ed"],
	]));
	pane.sync();
	assert!(pane.view.accepts(&pane.app.ui, line_break));
	pane.view.sent(&mut pane.app.ui, EditSent::Other);
	assert!(!pane.view.accepts(&pane.app.ui, line_break));
	assert!(pane.view.edit(&mut pane.app.ui, line_break).is_none());
	pane.frame(json!([["set", "ed", {"cursor": 7}]]));
	pane.sync();
	let edited = pane
		.view
		.edit(&mut pane.app.ui, line_break)
		.expect("continues the list");
	assert_eq!(
		edited.event,
		Some(
			json!({"ev": "edit", "sf": "s1", "id": "ed", "from": 7, "to": 7, "text": "\n2. ", "cursor": 11, "len": 8})
		)
	);
}
