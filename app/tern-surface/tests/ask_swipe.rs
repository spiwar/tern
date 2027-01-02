//! Swiping between an ask's questions on a phone: a sideways swipe opens the
//! next or previous one, as a tap on its fold or tab would, and never sends
//! anything else. What goes sideways itself (code, a table, a slider, the card
//! deck) keeps its drags.

use serde_json::{Value, json};
use stencil_math::Vec2;
use stencil_ui::{InputEvent, Modifiers, Pointer, PointerButton};

use crate::support::{FINGER, Pane};

/// Longer than a thrown card's flight.
const FLOWN_MS: f64 = 400.0;

/// A folded question `n`.
fn fold(n: usize) -> Value {
	json!({"id": format!("q{n}"), "k": "col", "p": {"role": "omp.ask.fold",
		"actions": {"click": format!("open:{n}")}}, "c": [
		{"id": format!("q{n}/t"), "k": "text", "p": {"text": format!("Question {n}")}},
	]})
}

/// The inline ask with question `open` of three open, holding `extra`.
fn card(open: usize, extra: &[Value]) -> Value {
	let questions: Vec<Value> = (0..3)
		.map(|n| {
			if n != open {
				return fold(n);
			}
			let mut kids =
				vec![json!({"id": "ask", "k": "md", "p": {"text": "Which one should it be?"}})];
			kids.extend(extra.iter().cloned());
			json!({"id": format!("q{n}"), "k": "col", "p": {"role": "omp.ask.open"}, "c": kids})
		})
		.collect();
	json!({"id": "card", "k": "col", "p": {"role": "omp.ask.card"}, "c": [
		{"id": "body", "k": "col", "p": {"role": "omp.ask.card.body"}, "c": questions},
		{"id": "actions", "k": "row", "p": {"role": "omp.actions"}, "c": [
			{"id": "submit", "k": "button", "p": {"role": "omp.btn", "text": "Submit",
				"actions": {"click": "submit"}}},
		]},
	]})
}

fn phone(node: Value) -> Pane {
	let mut pane = Pane::new();
	pane.phone = true;
	pane.app.ui.set_viewport(320.0, 568.0, 1.0);
	let root = pane.app.ui.root();
	pane.app.ui.add_class(root, "tn-phone");
	pane.main(&[node]);
	pane.sync();
	pane.view.take();
	pane
}

/// A finger from `from` moving `by` in steps, then lifting.
fn swipe_from(pane: &mut Pane, from: Vec2, by: Vec2) {
	pane.touch_down(from);
	for step in 1..=8 {
		pane.app.ui.update(pane.now + 16.0);
		pane.now += 16.0;
		#[expect(clippy::cast_precision_loss, reason = "eight steps")]
		pane.drag_to(from + by * (step as f32 / 8.0));
	}
	pane.lift(from + by);
	pane.sync();
}

/// A finger from the middle of node `id`.
fn swipe(pane: &mut Pane, id: &str, by: Vec2) {
	let el = pane.el(id).expect("drawn");
	let from = pane.app.ui.rect(el).raw().center();
	swipe_from(pane, from, by);
}

const LEFT: Vec2 = Vec2::new(-130.0, 6.0);
const RIGHT: Vec2 = Vec2::new(130.0, 6.0);

fn opens(id: &str, n: usize) -> Vec<Value> {
	vec![json!({"ev": "action", "sf": "s1", "id": id, "act": format!("open:{n}")})]
}

#[test]
fn a_swipe_opens_the_question_beside_the_open_one() {
	let mut pane = phone(card(1, &[]));
	for plain in [false, true] {
		pane.plain_ask = plain;
		pane.sync();
		swipe(&mut pane, "ask", LEFT);
		assert_eq!(pane.events(), opens("q2", 2));
		swipe(&mut pane, "ask", RIGHT);
		assert_eq!(pane.events(), opens("q0", 0));
		// Over a folded question too, whose tap it is not.
		swipe(&mut pane, "q0", LEFT);
		assert_eq!(pane.events(), opens("q2", 2));
	}
}

#[test]
fn a_swipe_past_either_end_sends_nothing() {
	let mut pane = phone(card(2, &[]));
	swipe(&mut pane, "ask", LEFT);
	swipe(&mut pane, "submit", LEFT);
	assert_eq!(pane.events(), Vec::<Value>::new(), "past the last question");
	let mut pane = phone(card(0, &[]));
	swipe(&mut pane, "ask", RIGHT);
	assert_eq!(pane.events(), Vec::<Value>::new(), "before the first question");
}

#[test]
fn a_swipe_beside_a_filled_field_sends_its_step_and_no_edit() {
	let field = json!({"id": "field", "k": "input", "p": {"text": "eight frames", "cursor": 12}});
	let mut pane = phone(card(1, &[field]));
	pane.frame(json!([["focus", "field"]]));
	pane.sync();
	pane.events();
	swipe(&mut pane, "ask", LEFT);
	assert_eq!(pane.events(), opens("q2", 2));
}

#[test]
fn a_swipe_saves_an_open_note_before_it_opens_a_question() {
	let note = json!({"id": "note", "k": "editor", "p": {
		"text": "eight frames", "actions": {"outside": "save-note"}}});
	let save = json!({"ev": "action", "sf": "s1", "id": "note", "act": "save-note"});
	let mut pane = phone(card(1, std::slice::from_ref(&note)));
	swipe(&mut pane, "ask", LEFT);
	let mut saved_then_opened = vec![save.clone()];
	saved_then_opened.extend(opens("q2", 2));
	assert_eq!(pane.events(), saved_then_opened, "to a folded question");

	let mut pane =
		phone(json!({"id": "dock-ask", "k": "col", "p": {"role": "omp.editor.ask"}, "c": [
			{"id": "tabs", "k": "tabs", "p": {"role": "omp.ask.questions", "active": "t0", "items": [
				{"id": "t0", "label": "Policy"}, {"id": "t1", "label": "Tests"},
			]}},
			{"id": "ask", "k": "md", "p": {"role": "omp.ask.question", "text": "Which one should it be?"}},
			note,
		]}));
	swipe(&mut pane, "ask", LEFT);
	let select = json!({"ev": "select", "sf": "s1", "id": "tabs", "item": "t1"});
	assert_eq!(pane.events(), [save, select], "to a question's tab");

	let mut pane = phone(card(2, &[note]));
	swipe(&mut pane, "ask", LEFT);
	assert_eq!(pane.events(), Vec::<Value>::new(), "no question to open leaves the note open");
}

#[test]
fn a_drag_in_a_field_never_changes_the_question() {
	for kind in ["input", "editor"] {
		// Short enough that the field itself has nothing to scroll.
		let field = json!({"id": "field", "k": kind, "p": {"text": "eight frames", "cursor": 12}});
		let mut pane = phone(card(1, &[field]));
		pane.frame(json!([["focus", "field"]]));
		pane.sync();
		pane.events();
		for by in [LEFT, RIGHT] {
			swipe(&mut pane, "field", by);
			let opened = pane.events().into_iter().find(|ev| {
				ev["act"]
					.as_str()
					.is_some_and(|act| act.starts_with("open:"))
			});
			assert_eq!(opened, None, "a drag in the {kind} changed the question");
		}
	}
}

#[test]
fn two_fingers_on_an_ask_are_not_measured_from_each_others_press() {
	let mut pane =
		phone(json!({"id": "dock-ask", "k": "col", "p": {"role": "omp.editor.ask"}, "c": [
			{"id": "tabs", "k": "tabs", "p": {"role": "omp.ask.questions", "active": "t1", "items": [
				{"id": "t0", "label": "Policy"}, {"id": "t1", "label": "Tests"}, {"id": "t2", "label": "Docs"},
			]}},
			{"id": "options", "k": "list", "p": {"role": "omp.ask.options"}, "c": [
				{"id": "one", "k": "item", "p": {"role": "omp.ask.check", "label": "Unit tests"}},
				{"id": "two", "k": "item", "p": {"role": "omp.ask.check", "label": "Integration tests"}},
			]},
		]}));
	let at = |pane: &mut Pane, id: &str, x: f32| {
		let el = pane.el(id).expect("drawn");
		let row = pane.app.ui.rect(el).raw();
		Vec2::new(x, row.center().y)
	};
	let (first, second) = (at(&mut pane, "one", 60.0), at(&mut pane, "two", 250.0));
	let other = Pointer { id: 2, primary: false, ..FINGER };
	let (button, mods) = (PointerButton::Primary, Modifiers::default());
	pane.touch_down(first);
	pane.app.ui.handle_input(InputEvent::PointerDown {
		x: second.x,
		y: second.y,
		button,
		clicks: 1,
		pointer: other,
		mods,
	});
	// A little way right, then lifted: far short of a swipe.
	let nudged = first + Vec2::new(12.0, 0.0);
	pane.drag_to(nudged);
	pane.lift(nudged);
	pane.sync();
	assert_eq!(pane.events(), Vec::<Value>::new(), "a 12px drag opened a question");
	// The finger still down swipes on by its own way.
	let end = second + LEFT;
	pane
		.app
		.ui
		.handle_input(InputEvent::PointerMove { x: end.x, y: end.y, pointer: other, mods });
	pane.app.ui.handle_input(InputEvent::PointerUp {
		x: end.x,
		y: end.y,
		button,
		pointer: other,
		mods,
	});
	pane.sync();
	assert_eq!(pane.events(), [json!({"ev": "select", "sf": "s1", "id": "tabs", "item": "t2"})]);
}

#[test]
fn code_sliders_scrolling_and_the_screens_edge_keep_their_drags() {
	let code = json!({"id": "code", "k": "md", "p": {
		"text": "```rust\nlet frames = window.advance(credits).saturating_sub(parked.len() + dropped);\n```"}});
	let slider = json!({"id": "slider", "k": "slider", "p": {"value": 50, "min": 0, "max": 100}});
	let mut pane = phone(card(1, &[code, slider]));
	let opened = |pane: &mut Pane| {
		pane
			.events()
			.iter()
			.any(|ev| ev["act"].as_str().is_some_and(|a| a.starts_with("open:")))
	};
	for id in ["code", "slider"] {
		swipe(&mut pane, id, LEFT);
		assert!(!opened(&mut pane), "a drag on the {id} changed the question");
	}
	swipe(&mut pane, "ask", Vec2::new(-20.0, 120.0));
	assert!(!opened(&mut pane), "a scroll changed the question");
	let el = pane.el("ask").expect("drawn");
	let y = pane.app.ui.rect(el).raw().center().y;
	swipe_from(&mut pane, Vec2::new(10.0, y), RIGHT);
	assert!(!opened(&mut pane), "the system's Back swipe changed the question");
	// The same finger off the code does move on.
	swipe(&mut pane, "ask", LEFT);
	assert!(opened(&mut pane));
	// A `table` node, as omp sends a form's `<table>`.
	let table = json!({"id": "table", "k": "table", "p": {"role": "omp.ask.table",
	"cols": [{"id": "plan", "head": "Plan", "grow": 1}, {"id": "cost", "head": "Cost"}],
	"rows": [
		{"id": "r1", "cells": {"plan": "Small", "cost": "10"}},
		{"id": "r2", "cells": {"plan": "Large", "cost": "20"}},
	]}});
	let mut pane = phone(card(1, &[table]));
	for by in [LEFT, RIGHT] {
		swipe(&mut pane, "table", by);
		assert!(!opened(&mut pane), "a drag on the table changed the question");
	}
	swipe(&mut pane, "ask", LEFT);
	assert!(opened(&mut pane), "a swipe beside the table still moves on");
}

#[test]
fn a_held_press_selects_text_instead_of_moving_on() {
	let mut pane = phone(card(1, &[]));
	let el = pane.el("ask").expect("drawn");
	let at = pane.app.ui.rect(el).raw().center();
	pane.hold_at(at);
	pane.drag_to(at + LEFT);
	pane.lift(at + LEFT);
	pane.sync();
	assert_eq!(pane.events(), Vec::<Value>::new());
}

#[test]
fn a_swipe_that_starts_on_selected_text_keeps_the_question() {
	// In the dock: a hold on the chat's own text opens its menu instead.
	let mut pane = phone(json!({"id": "chat", "k": "col"}));
	let docked = json!({"id": "dock", "k": "col", "c": [
		{"id": "dock-ask", "k": "col", "p": {"role": "omp.editor.ask"}, "c": [
			{"id": "tabs", "k": "tabs", "p": {"role": "omp.ask.questions", "active": "t0", "items": [
				{"id": "t0", "label": "Policy"}, {"id": "t1", "label": "Tests"},
			]}},
			{"id": "ask", "k": "md", "p": {"role": "omp.ask.question", "text": "Which one should it be?"}},
		]},
	]});
	pane.frame(json!([["add", "dock", "s1", null, docked]]));
	pane.sync();
	let el = pane.el("ask").expect("drawn");
	let word = pane.app.ui.rect(el).raw().origin() + Vec2::new(60.0, 8.0);
	pane.hold_at(word);
	pane.lift(word);
	pane.sync();
	pane.events();
	let rects = stencil_ui::input::selection_rects(&pane.app.ui);
	let selected = rects.first().expect("the hold selects a word").center();
	swipe_from(&mut pane, selected, LEFT);
	assert_eq!(pane.events(), Vec::<Value>::new(), "from the selected word");
	// That press dropped the selection: the same swipe moves on now.
	assert!(stencil_ui::input::selection_rects(&pane.app.ui).is_empty());
	swipe_from(&mut pane, selected, LEFT);
	let select = json!({"ev": "select", "sf": "s1", "id": "tabs", "item": "t1"});
	assert_eq!(pane.events(), [select], "from the same text, no longer selected");
}

#[test]
fn the_docked_asks_swipe_picks_a_question_tab_but_never_the_review() {
	let docked = |active: &str| {
		json!({"id": "dock-ask", "k": "col", "p": {"role": "omp.editor.ask"}, "c": [
			{"id": "head", "k": "row", "p": {"role": "omp.ask.head"}, "c": [
				{"id": "tabs", "k": "tabs", "p": {"role": "omp.ask.questions", "active": active, "items": [
					{"id": "t0", "label": "Policy"}, {"id": "t1", "label": "Tests"},
					{"id": "review", "label": "Review"},
				]}},
			]},
			{"id": "ask", "k": "md", "p": {"role": "omp.ask.question", "text": "Which one should it be?"}},
		]})
	};
	let select = |item: &str| vec![json!({"ev": "select", "sf": "s1", "id": "tabs", "item": item})];
	let mut pane = phone(docked("t0"));
	swipe(&mut pane, "ask", LEFT);
	assert_eq!(pane.events(), select("t1"));
	let mut pane = phone(docked("t1"));
	swipe(&mut pane, "ask", LEFT);
	assert_eq!(pane.events(), Vec::<Value>::new(), "the last question stops the swipe");
	let mut pane = phone(docked("review"));
	swipe(&mut pane, "ask", RIGHT);
	assert_eq!(pane.events(), select("t1"), "back from the review");
}

#[test]
fn the_card_deck_still_answers_by_swipe() {
	let deck = json!({"id": "top", "k": "col", "p": {"role": "omp.swipe.card",
		"actions": {"swipe": {"left": "no", "right": "yes", "up": "skip"}}}, "c": [
		{"id": "copy", "k": "text", "p": {"text": "Dark mode by default?"}},
	]});
	let mut pane = phone(card(1, &[deck]));
	swipe(&mut pane, "copy", LEFT);
	pane.pass(FLOWN_MS);
	assert_eq!(pane.events(), [json!({"ev": "action", "sf": "s1", "id": "top", "act": "no"})]);
}

/// An omp deck, with custom answer labels, a following question and its footer.
fn verdicts() -> Value {
	let buttons: Vec<_> = [
		("undo", "↺", "Back  ↓"),
		("no", "✕", "Leave it  ←"),
		("note", "✎", "Note  ↑"),
		("yes", "♥", "Fix it  →"),
		("skip", "↑", "Skip  S"),
	]
	.into_iter()
	.map(|(id, text, title)| {
		json!({"id": id, "k": "button", "p": {"role": "omp.btn", "text": text,
			"title": title, "actions": {"click": id}}})
	})
	.collect();
	json!({"id":"ask", "k":"col", "p":{"role":"omp.ask.card"}, "c":[
		{"id":"body", "k":"col", "p":{"role":"omp.ask.card.body"}, "c":[
			{"id":"deck", "k":"col", "p":{"role":"omp.swipe.deck"}, "c":[
				{"id":"next", "k":"col", "p":{"role":"omp.swipe.next"}, "c":[
					{"id":"later", "k":"text", "p":{"text":"Change the default theme?"}},
				]},
				{"id":"top", "k":"col", "p":{"role":"omp.swipe.card",
					"actions":{"swipe":{"left":"no", "right":"yes", "up":"skip"}}}, "c":[
					{"id":"copy", "k":"text", "p":{"role":"omp.swipe.title", "text":"Fix the cache key?"}},
				]},
			]},
			{"id":"buttons", "k":"row", "p":{"role":"omp.swipe.buttons"}, "c":buttons},
		]},
		{"id":"actions", "k":"row", "p":{"role":"omp.actions"}, "c":[
			{"id":"send", "k":"button", "p":{"role":"omp.btn", "text":"Submit", "actions":{"click":"submit"}}},
		]},
	]})
}

#[test]
fn plain_ask_buttons_keep_the_decks_labels_and_actions() {
	for on_phone in [false, true] {
		let mut pane = if on_phone {
			phone(verdicts())
		} else {
			let mut pane = Pane::new();
			pane.main(&[verdicts()]);
			pane
		};
		let yes = pane.el("yes").unwrap();
		assert_eq!(pane.app.ui.text_content(yes), "♥");
		pane.plain_ask = true;
		pane.sync();
		assert!(!pane.app.ui.rect(pane.el("copy").unwrap()).raw().is_empty());
		assert!(pane.app.ui.rect(pane.el("next").unwrap()).raw().is_empty());
		for by in [LEFT, RIGHT, Vec2::new(0.0, -130.0)] {
			swipe(&mut pane, "copy", by);
			pane.pass(FLOWN_MS);
			assert!(pane.events().is_empty(), "a plain question drag must not answer");
		}
		for (id, label, action) in [
			("undo", "Back", "undo"),
			("no", "Leave it", "no"),
			("note", "Note", "note"),
			("yes", "Fix it", "yes"),
			("skip", "Skip", "skip"),
			("send", "Submit", "submit"),
		] {
			let el = pane.el(id).unwrap();
			assert_eq!(pane.app.ui.text_content(el), label);
			pane.click_id(id);
			assert_eq!(pane.events(), [json!({"ev":"action", "sf":"s1", "id":id, "act":action})]);
		}

		pane.plain_ask = false;
		pane.sync();
		assert_eq!(pane.app.ui.text_content(yes), "♥");
	}
}

#[test]
fn turning_off_swipe_cards_cancels_an_answer_that_has_not_been_sent() {
	let mut pane = phone(verdicts());
	swipe(&mut pane, "copy", RIGHT);
	assert!(pane.events().is_empty(), "the throw is still in flight");
	pane.plain_ask = true;
	pane.sync();
	pane.pass(FLOWN_MS);
	assert!(pane.events().is_empty());
	pane.click_id("no");
	assert_eq!(pane.events(), [json!({"ev":"action", "sf":"s1", "id":"no", "act":"no"})]);
}

/// A deck in one of several questions: its card still passes over the ask
/// card's edge, before a swipe between the questions and after it.
#[test]
fn a_deck_among_questions_is_not_cut_at_the_ask_cards_edge() {
	let deck = json!({"id": "top", "k": "col", "p": {"role": "omp.swipe.card",
		"actions": {"swipe": {"left": "no", "right": "yes"}}}, "c": [
		{"id": "copy", "k": "text", "p": {"text": "Dark mode by default?"}},
	]});
	let mut pane = phone(card(1, &[deck]));
	for when in ["at first", "after a swipe that sprang back"] {
		let ask = pane.el("card").expect("drawn");
		let ask = pane.app.ui.rect(ask).raw();
		let top = pane.el("top").expect("drawn");
		let from = pane.app.ui.rect(top).raw().center();
		pane.touch_down(from);
		for x in [40.0, 90.0, 130.0] {
			pane.drag_to(from + Vec2::new(x, 0.0));
		}
		pane.sync();
		let hit = pane.app.ui.hit_test(ask.x + ask.w + 4.0, from.y);
		let shows = hit.is_some_and(|hit| pane.app.ui.inclusive_ancestors(hit).any(|n| n == top));
		// Back where it was, it springs home.
		pane.drag_to(from);
		pane.pass(200.0);
		pane.lift(from);
		pane.pass(500.0);
		assert!(shows, "{when}: the card is cut at the ask card's edge");
		// Too short to open the next question.
		swipe(&mut pane, "ask", Vec2::new(-30.0, 0.0));
		pane.pass(500.0);
		pane.app.ui.run_callbacks();
	}
}
