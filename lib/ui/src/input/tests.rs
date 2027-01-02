//! Dispatch, state-flag, focus, text-field, scrolling, gesture and touch
//! behavior with an injected hit test (geometry-independent; the scroll-snap,
//! smooth-scroll, swipe and touch-pan tests lay out a sheet for scroll
//! extents and snap positions).

use super::{scroll::apply, *};
use crate::{AttrValue, Dirty, Document, ElementState, InputTuning, NodeId, Tag};

#[derive(Clone, Default)]
struct Log(std::rc::Rc<std::cell::RefCell<Vec<String>>>);

impl Log {
	fn push(&self, entry: impl Into<String>) {
		self.0.borrow_mut().push(entry.into());
	}

	fn clear(&self) {
		self.0.borrow_mut().clear();
	}

	fn is_empty(&self) -> bool {
		self.0.borrow().is_empty()
	}

	fn len(&self) -> usize {
		self.0.borrow().len()
	}

	fn borrow(&self) -> std::cell::Ref<'_, Vec<String>> {
		self.0.borrow()
	}
}

impl std::fmt::Debug for Log {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		std::fmt::Debug::fmt(&*self.0.borrow(), f)
	}
}

impl<const N: usize> PartialEq<[&str; N]> for Log {
	fn eq(&self, other: &[&str; N]) -> bool {
		self.0.borrow().as_slice() == other.as_slice()
	}
}

impl PartialEq<&[&str]> for Log {
	fn eq(&self, other: &&[&str]) -> bool {
		self.0.borrow().as_slice() == *other
	}
}

impl PartialEq<Vec<String>> for Log {
	fn eq(&self, other: &Vec<String>) -> bool {
		*self.0.borrow() == *other
	}
}

impl PartialEq<Log> for Vec<String> {
	fn eq(&self, other: &Log) -> bool {
		*self == *other.0.borrow()
	}
}

fn push_log(doc: &Document, entry: impl Into<String>) {
	if let Some(log) = doc.state::<Log>(doc.root()) {
		log.push(entry);
	}
}

/// The input tuning test documents run with (their host config's default).
fn tuning() -> InputTuning {
	InputTuning::default()
}

struct App {
	ui:  Document,
	log: Log,
}

fn app() -> App {
	let mut ui = Document::new();
	let log = Log::default();
	let root = ui.root();
	ui.set_state(root, log.clone());
	App { ui, log }
}

fn el(app: &mut App, parent: NodeId, tag: Tag) -> NodeId {
	let node = app.ui.create(tag);
	app.ui.append(parent, node);
	node
}

/// Logs `label` whenever `kind` reaches `node`, checking `current`.
fn log(app: &mut App, node: NodeId, kind: EventKind, label: &'static str) {
	app.ui
		.on(node, kind, move |doc: &mut Document, event: &mut Event| {
			assert_eq!(event.current, node);
			push_log(doc, label.to_owned());
		});
}

fn handle(app: &mut App, event: InputEvent, hit_test: HitTest<'_>) -> bool {
	super::handle(&mut app.ui, event, hit_test)
}

fn update_hover(app: &mut App, hit_test: HitTest<'_>) -> bool {
	super::update_hover(&mut app.ui, hit_test)
}

/// Sends `event` with every point hitting `hit`.
fn send(app: &mut App, event: InputEvent, hit: Option<NodeId>) -> bool {
	handle(app, event, &move |_: &Document, _: f32, _: f32| Hits::both(hit))
}

fn down(clicks: u32) -> InputEvent {
	InputEvent::PointerDown {
		x: 1.0,
		y: 1.0,
		button: PointerButton::Primary,
		clicks,
		pointer: Pointer::MOUSE,
		mods: Modifiers::default(),
	}
}

fn up() -> InputEvent {
	InputEvent::PointerUp {
		x:       1.0,
		y:       1.0,
		button:  PointerButton::Primary,
		pointer: Pointer::MOUSE,
		mods:    Modifiers::default(),
	}
}

fn move_to() -> InputEvent {
	InputEvent::PointerMove {
		x:       1.0,
		y:       1.0,
		pointer: Pointer::MOUSE,
		mods:    Modifiers::default(),
	}
}

fn key(key: Key, shift: bool) -> InputEvent {
	InputEvent::KeyDown {
		key,
		mods: Modifiers { shift, ..Modifiers::default() },
		repeat: false,
		physical: Default::default(),
	}
}

fn state(app: &App, node: NodeId, flag: ElementState) -> bool {
	app.ui.node(node).element_state.contains(flag)
}

#[test]
fn bubbles_from_target_to_root_until_stopped() {
	let mut app = app();
	let body = app.ui.body();
	let outer = el(&mut app, body, Tag::Div);
	let inner = el(&mut app, outer, Tag::Span);
	log(&mut app, inner, EventKind::PointerDown, "inner");
	log(&mut app, outer, EventKind::PointerDown, "outer");
	log(&mut app, body, EventKind::PointerDown, "body");
	assert!(send(&mut app, down(1), Some(inner)));
	send(&mut app, up(), Some(inner));
	assert_eq!(app.log, ["inner", "outer", "body"]);

	app.log.clear();
	app.ui
		.on(outer, EventKind::PointerDown, |_: &mut Document, event: &mut Event| event.stop());
	send(&mut app, down(1), Some(inner));
	send(&mut app, up(), Some(inner));
	assert_eq!(app.log, ["inner", "outer"], "handlers on the stopping node all run");
}

#[test]
fn handler_removing_an_ancestor_ends_the_path() {
	let mut app = app();
	let body = app.ui.body();
	let outer = el(&mut app, body, Tag::Div);
	let inner = el(&mut app, outer, Tag::Span);
	app.ui
		.on(inner, EventKind::PointerDown, move |doc: &mut Document, _: &mut Event| {
			doc.remove(outer);
		});
	log(&mut app, outer, EventKind::PointerDown, "outer");
	log(&mut app, body, EventKind::PointerDown, "body");
	send(&mut app, down(1), Some(inner));
	assert_eq!(app.log, ["body"]);
}

/// Logs `label` whenever `kind` reaches `node` in the capture phase.
fn log_capture(app: &mut App, node: NodeId, kind: EventKind, label: &'static str) {
	app.ui
		.on_capture(node, kind, move |doc: &mut Document, event: &mut Event| {
			assert_eq!(event.current, node);
			push_log(doc, label.to_owned());
		});
}

#[test]
fn capture_runs_root_first_before_bubbling_and_outlives_a_stop_below() {
	let mut app = app();
	let body = app.ui.body();
	let outer = el(&mut app, body, Tag::Div);
	let inner = el(&mut app, outer, Tag::Span);
	log(&mut app, inner, EventKind::PointerDown, "inner");
	app.ui
		.on(inner, EventKind::PointerDown, |_: &mut Document, event: &mut Event| event.stop());
	log(&mut app, outer, EventKind::PointerDown, "outer");
	log_capture(&mut app, inner, EventKind::PointerDown, "inner capture");
	log_capture(&mut app, outer, EventKind::PointerDown, "outer capture");
	log_capture(&mut app, body, EventKind::PointerDown, "body capture");
	send(&mut app, down(1), Some(inner));
	send(&mut app, up(), Some(inner));
	assert_eq!(app.log, ["body capture", "outer capture", "inner capture", "inner"]);

	app.log.clear();
	app.ui
		.on_capture(outer, EventKind::PointerDown, |_: &mut Document, event: &mut Event| {
			event.stop()
		});
	send(&mut app, down(1), Some(inner));
	send(&mut app, up(), Some(inner));
	assert_eq!(app.log, ["body capture", "outer capture"], "a stop here keeps it from below");
}

#[test]
fn capture_sees_events_that_do_not_bubble_until_its_node_goes() {
	let mut app = app();
	let body = app.ui.body();
	let outer = el(&mut app, body, Tag::Div);
	let inner = el(&mut app, outer, Tag::Span);
	log(&mut app, inner, EventKind::Focus, "inner");
	log(&mut app, outer, EventKind::Focus, "outer");
	log_capture(&mut app, outer, EventKind::Focus, "outer capture");
	log_capture(&mut app, body, EventKind::Focus, "body capture");
	let focus = |app: &mut App| {
		dispatch::dispatch(&mut app.ui, &mut Event::new(EventKind::Focus, inner));
	};
	focus(&mut app);
	assert_eq!(app.log, ["body capture", "outer capture", "inner"], "no bubbling to outer");

	// Another node's capture handlers going leaves the rest in place.
	app.log.clear();
	app.ui.off(outer, EventKind::Focus);
	focus(&mut app);
	assert_eq!(app.log, ["body capture", "inner"]);
	app.log.clear();
	let side = el(&mut app, body, Tag::Div);
	log_capture(&mut app, side, EventKind::Focus, "side capture");
	app.ui.remove(side);
	focus(&mut app);
	assert_eq!(app.log, ["body capture", "inner"]);
}

#[test]
fn click_fires_once_at_common_ancestor_and_dblclick_on_second_click() {
	let mut app = app();
	let body = app.ui.body();
	let button = el(&mut app, body, Tag::Button);
	let icon = el(&mut app, button, Tag::Span);
	let label = el(&mut app, button, Tag::Span);
	let other = el(&mut app, body, Tag::Div);
	log(&mut app, button, EventKind::Click, "click");
	log(&mut app, button, EventKind::DblClick, "dblclick");

	send(&mut app, down(1), Some(icon));
	assert!(state(&app, button, ElementState::ACTIVE));
	send(&mut app, up(), Some(icon));
	assert!(!state(&app, button, ElementState::ACTIVE));
	assert_eq!(app.log, ["click"]);
	assert_eq!(app.ui.focused(), Some(button));
	assert!(
		!state(&app, button, ElementState::FOCUS_VISIBLE),
		"mouse focus on a button shows no ring"
	);

	app.log.clear();
	send(&mut app, down(1), Some(icon));
	send(&mut app, up(), Some(label));
	assert_eq!(app.log, ["click"], "press and release inside the button click it");

	app.log.clear();
	send(&mut app, down(1), Some(label));
	send(&mut app, up(), Some(other));
	assert!(app.log.is_empty(), "release outside clicks the common ancestor only");
	assert_eq!(app.ui.focused(), Some(button));

	app.log.clear();
	send(&mut app, down(2), Some(icon));
	send(&mut app, up(), Some(icon));
	assert_eq!(app.log, ["click", "dblclick"]);

	send(&mut app, down(1), Some(other));
	send(&mut app, up(), Some(other));
	assert_eq!(app.ui.focused(), None, "pressing a non-focusable element blurs");
}

#[test]
fn moves_and_release_go_to_the_press_target() {
	let mut app = app();
	let body = app.ui.body();
	let handle_el = el(&mut app, body, Tag::Div);
	let other = el(&mut app, body, Tag::Div);
	log(&mut app, handle_el, EventKind::PointerMove, "drag");
	log(&mut app, handle_el, EventKind::PointerUp, "up");
	log(&mut app, other, EventKind::PointerMove, "other");
	send(&mut app, down(1), Some(handle_el));
	send(&mut app, move_to(), Some(other));
	send(&mut app, up(), Some(other));
	send(&mut app, move_to(), Some(other));
	assert_eq!(app.log, ["drag", "up", "other"]);
}

#[test]
fn mixed_component_and_app_handlers_run_in_registration_order() {
	let mut app = app();
	let body = app.ui.body();
	let button = el(&mut app, body, Tag::Button);
	let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
	let before = log.clone();
	app.ui
		.on(button, EventKind::PointerDown, move |_, _| before.borrow_mut().push("before"));
	let component = log.clone();
	app.ui
		.on_event(button, EventKind::PointerDown, move |_, e| {
			component.borrow_mut().push("component");
			e.stop();
		});
	let after = log.clone();
	app.ui
		.on(button, EventKind::PointerDown, move |_, _| after.borrow_mut().push("after"));
	send(&mut app, down(1), Some(button));
	assert_eq!(log.borrow().as_slice(), ["before", "component", "after"]);
}

#[test]
fn keyed_transfer_preserves_press_capture_focus_and_release_path() {
	let mut app = app();
	let body = app.ui.body();
	let left = el(&mut app, body, Tag::Div);
	let right = el(&mut app, body, Tag::Div);
	let render = |ui: &mut Document, destination| {
		ui.reconcile_children(
			body,
			[(destination, 7_u8, ())],
			|doc, p, _, _| {
				let n = doc.create(Tag::Button);
				doc.append(p, n);
				n
			},
			|_, _, _, _| {},
		);
	};
	render(&mut app.ui, left);
	let row = app.ui.children(left)[0];
	log(&mut app, row, EventKind::PointerUp, "row");
	log(&mut app, right, EventKind::PointerUp, "destination");
	log(&mut app, body, EventKind::LostPointerCapture, "lost");
	send(&mut app, down(1), Some(row));
	app.ui.set_pointer_capture(row);
	app.ui.focus(row);
	render(&mut app.ui, right);
	assert_eq!(app.ui.focused(), Some(row));
	assert!(
		app.ui
			.node(right)
			.element_state
			.contains(ElementState::FOCUS_WITHIN)
	);
	assert!(
		!app
			.ui
			.node(left)
			.element_state
			.contains(ElementState::FOCUS_WITHIN)
	);
	send(&mut app, up(), Some(left));
	assert_eq!(app.log, ["row", "destination"]);
}

#[test]
fn removed_capture_target_reports_lost_capture_before_the_release() {
	let mut app = app();
	let root = app.ui.root();
	let body = app.ui.body();
	let row = el(&mut app, body, Tag::Div);
	let label = el(&mut app, row, Tag::Span);
	let other = el(&mut app, body, Tag::Div);
	log(&mut app, row, EventKind::PointerUp, "row up");
	log(&mut app, other, EventKind::PointerMove, "other move");
	log(&mut app, other, EventKind::PointerUp, "other up");
	log(&mut app, root, EventKind::LostPointerCapture, "lost");

	// A re-render replaces the pressed label mid-press: the release cannot
	// reach its row any more, so the document hears about it first.
	send(&mut app, down(1), Some(label));
	app.ui.remove(label);
	send(&mut app, move_to(), Some(other));
	send(&mut app, move_to(), Some(other));
	send(&mut app, up(), Some(other));
	assert_eq!(app.log, ["lost", "other move", "other move", "other up"], "reported once");

	// An explicit capture removed right before the release.
	app.log.clear();
	let ghost = el(&mut app, body, Tag::Div);
	send(&mut app, down(1), Some(row));
	app.ui.set_pointer_capture(ghost);
	app.ui.remove(ghost);
	send(&mut app, up(), Some(other));
	assert_eq!(app.log, ["lost", "other up"]);

	app.log.clear();
	send(&mut app, down(1), Some(row));
	send(&mut app, up(), Some(other));
	assert_eq!(app.log, ["row up"], "a capture target in place hears the release");
}

#[test]
fn enter_and_leave_follow_the_hovered_chain() {
	let mut app = app();
	let body = app.ui.body();
	let a = el(&mut app, body, Tag::Div);
	let a1 = el(&mut app, a, Tag::Span);
	let b = el(&mut app, body, Tag::Div);
	for (node, name) in [(a, "a"), (a1, "a1"), (b, "b")] {
		app.ui
			.on(node, EventKind::PointerEnter, move |doc: &mut Document, _: &mut Event| {
				push_log(doc, format!("enter {name}"));
			});
		app.ui
			.on(node, EventKind::PointerLeave, move |doc: &mut Document, _: &mut Event| {
				push_log(doc, format!("leave {name}"));
			});
	}
	send(&mut app, move_to(), Some(a1));
	assert_eq!(app.log, ["enter a", "enter a1"]);
	assert!(state(&app, a, ElementState::HOVER) && state(&app, body, ElementState::HOVER));

	app.log.clear();
	send(&mut app, move_to(), Some(a1));
	assert!(app.log.is_empty(), "moving inside the same element fires nothing");

	send(&mut app, move_to(), Some(b));
	assert_eq!(app.log, ["leave a1", "leave a", "enter b"]);
	assert!(!state(&app, a, ElementState::HOVER) && !state(&app, a1, ElementState::HOVER));
	assert!(state(&app, b, ElementState::HOVER) && state(&app, body, ElementState::HOVER));

	app.log.clear();
	send(&mut app, InputEvent::PointerLeave, None);
	assert_eq!(app.log, ["leave b"]);
	assert!(!state(&app, body, ElementState::HOVER));
}

#[test]
fn hover_restyles_only_elements_a_hover_rule_can_match() {
	let mut app = app();
	assert!(
		app.ui
			.add_sheet("hover.css", ".btn:hover { opacity: .5 } [data-role=go]:hover { opacity: .25 }",)
			.is_empty()
	);
	let body = app.ui.body();
	let pane = el(&mut app, body, Tag::Div);
	let inner = el(&mut app, pane, Tag::Span);
	let button = el(&mut app, pane, Tag::Div);
	app.ui.add_class(button, "btn");
	let hover = |app: &mut App, node: NodeId| {
		crate::style::restyle(&mut app.ui);
		app.ui.work_trace = Some(crate::WorkTrace::default());
		let generation = app.ui.generation();
		send(app, move_to(), Some(node));
		assert_ne!(app.ui.generation(), generation, "the hover chain changed");
		crate::style::restyle(&mut app.ui);
		app.ui.work_trace.take().expect("tracing").restyled
	};
	assert!(hover(&mut app, inner).is_empty(), "no `:hover` rule matches the chain");
	assert_eq!(hover(&mut app, button), [button]);
	assert_eq!(
		app.ui
			.node(button)
			.style
			.computed
			.number(crate::css::Property::Opacity),
		Some(0.5)
	);
	assert_eq!(hover(&mut app, inner), [button]);
	// An attribute-gated rule concerns only elements with the attribute.
	let go = el(&mut app, body, Tag::Div);
	assert!(hover(&mut app, go).is_empty(), "no element in the chain has a role…");
	app.ui.set_attr(go, "data-role", "go");
	assert_eq!(hover(&mut app, inner), [go], "…until one does");
}

#[test]
fn header_hover_restyles_its_anchors_and_adjacent_button_not_other_panes() {
	use crate::css::Property;

	let mut app = app();
	assert!(
		app.ui
			.add_sheet(
				"header.css",
				"
		.tn-pane:hover { opacity:.9 }
		.tn-head:has(> .tn-hb:hover) { margin-left:1px }
		.sq-hb:has(~ :hover) { margin-top:2px }
		.cy-pill:hover + .cy-close { margin-right:3px }
		.tn-hb:active { margin-bottom:4px }
		.tail:nth-child(even) { padding-left:1px }
	"
			)
			.is_empty()
	);
	let body = app.ui.body();
	let mut child = |parent, class| {
		let node = el(&mut app, parent, Tag::Div);
		app.ui.add_class(node, class);
		node
	};
	let pane = child(body, "tn-pane");
	let head = child(pane, "tn-head");
	let anchor = child(head, "sq-hb");
	let pill = child(head, "cy-pill");
	let close = child(head, "cy-close");
	let second = child(head, "cy-pill");
	let unrelated = child(head, "else");
	let content = child(pane, "content");
	let tail = child(body, "tail");
	app.ui.add_class(pill, "tn-hb");
	let move_over = |app: &mut App, node| {
		crate::style::restyle(&mut app.ui);
		app.ui.work_trace = Some(crate::WorkTrace::default());
		send(app, move_to(), Some(node));
		crate::style::restyle(&mut app.ui);
		app.ui.work_trace.take().unwrap().restyled
	};
	assert_eq!(move_over(&mut app, content), [pane]);
	assert!(app.ui.matches(body, ":hover") && app.ui.matches(content, ":hover"));
	assert_eq!(move_over(&mut app, pill), [head, anchor, pill, close]);
	let margin = |app: &App, n, p| app.ui.node(n).style.computed.px(p, 0.0);
	assert_eq!(margin(&app, head, Property::MarginLeft), 1.0);
	assert_eq!(margin(&app, anchor, Property::MarginTop), 2.0);
	assert_eq!(margin(&app, close, Property::MarginRight), 3.0);
	app.ui.work_trace = Some(crate::WorkTrace::default());
	set_flag(&mut app.ui, pill, ElementState::ACTIVE, true);
	crate::style::restyle(&mut app.ui);
	assert_eq!(app.ui.work_trace.take().unwrap().restyled, [pill], "active is not hover");
	let moved = move_over(&mut app, second);
	assert!(!moved.contains(&unrelated) && !moved.contains(&tail));
	assert_eq!(margin(&app, head, Property::MarginLeft), 0.0);
	assert_eq!(margin(&app, close, Property::MarginRight), 0.0);
	assert_eq!(margin(&app, anchor, Property::MarginTop), 2.0);
	app.ui.remove(second);
	crate::style::restyle(&mut app.ui);
	assert_eq!(margin(&app, anchor, Property::MarginTop), 0.0, "the hovered sibling left");
}

#[test]
fn has_state_input_may_be_an_outer_context_or_a_counted_sibling() {
	let mut app = app();
	assert!(
		app.ui
			.add_sheet(
				"contexts.css",
				"
		.box:has(:is(.ctx:active .x)) { margin-left:1px }
		.badge:has(+ .item:nth-child(2 of .fixed, :hover)) { margin-right:2px }
	"
			)
			.is_empty()
	);
	let body = app.ui.body();
	let ctx = el(&mut app, body, Tag::Div);
	let boxed = el(&mut app, ctx, Tag::Div);
	let x = el(&mut app, boxed, Tag::Div);
	let badge = el(&mut app, body, Tag::Div);
	let item = el(&mut app, body, Tag::Div);
	for (n, class) in
		[(ctx, "ctx"), (boxed, "box"), (x, "x"), (badge, "badge"), (item, "item"), (item, "fixed")]
	{
		app.ui.add_class(n, class);
	}
	crate::style::restyle(&mut app.ui);
	for (on, left, right) in [(true, 1.0, 2.0), (false, 0.0, 0.0)] {
		set_flag(&mut app.ui, ctx, ElementState::ACTIVE, on);
		crate::style::restyle(&mut app.ui);
		assert_eq!(
			app.ui
				.node(boxed)
				.style
				.computed
				.px(crate::css::Property::MarginLeft, 0.0),
			left
		);
		set_flag(&mut app.ui, ctx, ElementState::HOVER, on);
		crate::style::restyle(&mut app.ui);
		assert_eq!(
			app.ui
				.node(badge)
				.style
				.computed
				.px(crate::css::Property::MarginRight, 0.0),
			right
		);
	}
}

#[test]
fn content_moving_under_a_still_pointer_updates_hover() {
	let mut app = app();
	let body = app.ui.body();
	let a = el(&mut app, body, Tag::Div);
	let b = el(&mut app, body, Tag::Div);
	for (node, name) in [(a, "a"), (b, "b")] {
		app.ui
			.on(node, EventKind::PointerEnter, move |doc: &mut Document, _: &mut Event| {
				push_log(doc, format!("enter {name}"));
			});
		app.ui
			.on(node, EventKind::PointerLeave, move |doc: &mut Document, _: &mut Event| {
				push_log(doc, format!("leave {name}"));
			});
	}
	log(&mut app, b, EventKind::PointerMove, "move b");
	let at_b = |_: &Document, _: f32, _: f32| Hits::both(Some(b));
	send(&mut app, move_to(), Some(a));
	app.log.clear();

	assert!(!update_hover(&mut app, &at_b), "nothing moved: no re-hit-test");
	app.ui.mark_paint(a);
	assert!(!update_hover(&mut app, &at_b), "a repaint alone moves nothing");
	app.ui.input.moved(b);
	assert!(update_hover(&mut app, &at_b));
	assert_eq!(app.log, ["leave a", "enter b"], "boundary events only, no move");
	assert!(state(&app, b, ElementState::HOVER) && !state(&app, a, ElementState::HOVER));
	assert!(!update_hover(&mut app, &at_b), "unchanged target");

	app.log.clear();
	send(&mut app, down(1), Some(b));
	app.ui.input.moved(b);
	assert!(
		!update_hover(&mut app, &|_: &Document, _: f32, _: f32| Hits::both(Some(a))),
		"not while pressed"
	);
	send(&mut app, up(), Some(b));
	send(&mut app, InputEvent::PointerLeave, None);
	app.log.clear();
	app.ui.input.moved(b);
	assert!(!update_hover(&mut app, &at_b), "not outside the window");
	assert!(app.log.is_empty());

	// A drag released beyond the window's edge leaves the pointer there:
	// what moves meanwhile waits for it to come back.
	send(&mut app, move_to(), Some(a));
	app.ui.input.pointer = Some(gfx::Vec2::new(app.ui.viewport.w + 10.0, 1.0));
	app.ui.input.moved(b);
	assert!(!update_hover(&mut app, &at_b), "not beyond the window's edge");
	app.ui.input.pointer = Some(gfx::Vec2::new(1.0, 1.0));
	assert!(update_hover(&mut app, &at_b), "back inside");
	assert!(state(&app, b, ElementState::HOVER));
}

/// A wheel scroll holds hover still: content sliding under the pointer
/// flips it once the scroll pauses, in the frame the hold wakes for.
#[test]
fn wheel_scrolling_holds_hover_until_it_pauses() {
	let mut app = app();
	let body = app.ui.body();
	let a = el(&mut app, body, Tag::Div);
	let b = el(&mut app, body, Tag::Div);
	send(&mut app, move_to(), Some(a));
	let tick = wheel(10.0, ScrollPhase::None, ScrollPhase::None);
	send(&mut app, tick.clone(), Some(a));
	send(&mut app, tick, Some(b));
	assert!(state(&app, a, ElementState::HOVER), "a tick while scrolling keeps hover");
	let at_b = |_: &Document, _: f32, _: f32| Hits::both(Some(b));
	app.ui.input.moved(b);
	app.ui.update(16.0);
	assert!(!update_hover(&mut app, &at_b), "held while scrolling");
	assert!(state(&app, a, ElementState::HOVER));
	let due = app.ui.wake.expect("woken once the scroll pauses");
	app.ui.update(due);
	assert!(update_hover(&mut app, &at_b));
	assert!(state(&app, b, ElementState::HOVER) && !state(&app, a, ElementState::HOVER));
}

/// Hover hit-tests again only where something moved: rows streaming into a
/// clipping pane away from the pointer leave it be, rows in the pane under
/// it do not, and scrolling counts inside the scroller only. A blurred
/// window waits until it is key again. A restyle of values no hit test reads
/// (a color, a background sweep, a fade within one stacking context) does not
/// either.
#[test]
fn hover_hit_tests_only_where_content_moved() {
	let mut app = app();
	let errors = app.ui.add_sheet(
		"t.css",
		"body{margin:0}
		.pane{position:absolute;top:0;width:100px;height:100px;overflow:hidden}
		.far{left:200px;overflow:auto}
		.row{height:30px}",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let pane = |app: &mut App, class: &str| {
		let p = el(app, body, Tag::Div);
		app.ui.add_class(p, "pane");
		app.ui.add_class(p, class);
		p
	};
	let row = |app: &mut App, parent: NodeId| {
		let r = el(app, parent, Tag::Div);
		app.ui.add_class(r, "row");
		r
	};
	let near = pane(&mut app, "near");
	let far = pane(&mut app, "far");
	let a = row(&mut app, near);
	for _ in 0..5 {
		row(&mut app, far);
	}
	send(&mut app, move_to(), Some(a));
	let hits = std::cell::Cell::new(0);
	let counting = |_: &Document, _: f32, _: f32| {
		hits.update(|n| n + 1);
		Hits::both(Some(a))
	};
	let frame = |app: &mut App, now: f64| {
		app.ui.update(now);
		update_hover(app, &counting);
		hits.get()
	};

	row(&mut app, far);
	assert_eq!(frame(&mut app, 16.0), 0, "a row joining the far pane");
	let rows = &app.ui.children(far)[..2];
	let (first, second) = (rows[0], rows[1]);
	for _ in 0..1025 {
		app.ui.input.moved(first);
		app.ui.input.moved(second);
	}
	assert_eq!(frame(&mut app, 24.0), 0, "a burst remains confined to the far pane");
	app.ui.set_scroll(far, 0.0, 40.0);
	assert_eq!(frame(&mut app, 32.0), 0, "the far pane scrolling");
	row(&mut app, near);
	assert_eq!(frame(&mut app, 48.0), 1, "a row joining the pane under the pointer");
	assert_eq!(frame(&mut app, 64.0), 1, "nothing moved since");
	app.ui.set_style(a, "color:red");
	assert_eq!(frame(&mut app, 72.0), 1, "a color change under the pointer moves nothing");
	app.ui.set_style(a, "color:red;opacity:.5");
	assert_eq!(frame(&mut app, 73.0), 2, "fading from 1 makes a stacking context");
	app.ui.set_style(a, "color:red;opacity:.3");
	assert_eq!(frame(&mut app, 74.0), 2, "a fade within it moves nothing");
	app.ui
		.set_style(a, "color:red;opacity:.3;background-position:10px 0");
	assert_eq!(frame(&mut app, 75.0), 2, "a background sweep moves nothing");
	app.ui
		.set_style(a, "color:red;opacity:.3;background-position:10px 0;transform:translateX(1px)");
	assert_eq!(frame(&mut app, 76.0), 3, "a transform under the pointer");

	send(&mut app, InputEvent::WindowFocus(false), None);
	row(&mut app, near);
	assert_eq!(frame(&mut app, 80.0), 3, "blurred");
	send(&mut app, InputEvent::WindowFocus(true), None);
	assert_eq!(frame(&mut app, 96.0), 4, "key again");
}

#[test]
fn a_slotted_spinner_away_from_the_pointer_does_not_hit_test() {
	let mut app = app();
	let css = "body{margin:0}
		.pane{position:relative;width:240px;height:140px;overflow:hidden}
		.spinner{position:absolute;left:100px;top:60px;width:16px;height:16px;
			animation:spin 1s linear infinite}
		.spinner i{position:absolute;left:6px;top:0;width:4px;height:4px}
		@keyframes spin{to{transform:rotate(360deg)}}";
	assert!(app.ui.add_sheet("spinner.css", css).is_empty());
	let body = app.ui.body();
	let pane = el(&mut app, body, Tag::Div);
	app.ui.add_class(pane, "pane");
	let spinner = el(&mut app, pane, Tag::Div);
	app.ui.add_class(spinner, "spinner");
	let _ = el(&mut app, spinner, Tag::I);
	app.ui.update(0.0);
	app.ui.update(16.0);
	assert!(app.ui.anim.value_slots.forces_space(spinner));
	let allowance = crate::paint::emit::slot_allowance(&app.ui, spinner);
	app.ui.anim.value_slots.allow(spinner, allowance);
	send(&mut app, move_to(), Some(pane));

	let hits = std::cell::Cell::new(0);
	let probe = |doc: &Document, x, y| {
		hits.set(hits.get() + 1);
		crate::paint::hits(doc, x, y)
	};
	for t in [50.0, 90.0, 500.0] {
		app.ui.update(t);
		assert!(!update_hover(&mut app, &probe));
	}
	assert_eq!(hits.get(), 0, "all changes were inside the pane, but away from the pointer");
}

/// Crossing the scrollbar threshold changes the content of a stationary
/// port, not the area where the port itself may have moved.
#[test]
fn scroll_extent_changes_keep_hover_invalidation_inside_the_port() {
	let mut app = app();
	let errors = app.ui.add_sheet(
		"t.css",
		"body{margin:0}
		.pane{position:absolute;top:0;width:100px;height:100px;overflow:auto}
		.far{left:200px}
		.row{height:20px}",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let near = el(&mut app, body, Tag::Div);
	app.ui.add_class(near, "pane");
	let a = el(&mut app, near, Tag::Div);
	app.ui.add_class(a, "row");
	let far = el(&mut app, body, Tag::Div);
	app.ui.add_class(far, "pane");
	app.ui.add_class(far, "far");
	let b = el(&mut app, far, Tag::Div);
	app.ui.add_class(b, "row");
	send_real(&mut app, move_to());
	assert_eq!(app.ui.input.hovered, Some(a));
	let size = [app.ui.node(far).layout.width, app.ui.node(far).layout.height];
	let hits = std::cell::Cell::new(0);
	let counting = |doc: &Document, x: f32, y: f32| {
		hits.update(|n| n + 1);
		crate::paint::hits(doc, x, y)
	};
	let frame = |app: &mut App, now: f64| {
		app.ui.update(now);
		update_hover(app, &counting);
		hits.get()
	};

	app.ui.set_style(b, "height:240px");
	assert_eq!(frame(&mut app, 16.0), 0, "overflow appearing away from the pointer");
	assert_eq!([app.ui.node(far).layout.width, app.ui.node(far).layout.height], size);
	assert_eq!(crate::paint::hit_test(&app.ui, 201.0, 50.0), Some(b));
	app.ui.set_scroll(far, 0.0, 120.0);
	assert_eq!(frame(&mut app, 32.0), 0, "the far port scrolling");
	app.ui.set_style(b, "height:20px");
	assert_eq!(frame(&mut app, 48.0), 0, "overflow disappearing away from the pointer");
	assert_eq!(
		app.ui.node(far).scroll,
		gfx::Vec2::new(0.0, 0.0),
		"shrinking clamps the scroll offset"
	);
	assert_eq!(crate::paint::hit_test(&app.ui, 201.0, 50.0), Some(far));

	send_real(&mut app, move_at(201.0, 50.0));
	assert_eq!(app.ui.input.hovered, Some(far));
	app.ui.set_style(b, "height:240px");
	assert_eq!(frame(&mut app, 64.0), 1, "overflow appearing under the pointer");
	assert_eq!(app.ui.input.hovered, Some(b), "content now covers the pointer");
	app.ui.set_scroll(far, 0.0, 120.0);
	assert_eq!(frame(&mut app, 80.0), 2, "the port under the pointer scrolling");
	app.ui.set_style(b, "height:20px");
	assert_eq!(frame(&mut app, 96.0), 3, "overflow disappearing under the pointer");
	assert_eq!(app.ui.input.hovered, Some(far), "the content no longer covers the pointer");

	app.ui.set_style(far, "left:0px");
	assert_eq!(frame(&mut app, 112.0), 4, "the port itself moving still invalidates its old area");
	assert_ne!(app.ui.input.hovered, Some(far));
}

/// Cursor-only restyles and `set_cursor` refresh the cursor under a still
/// pointer without running a hit test; changes inside `display: none` subtrees
/// skip the hit test; and scrolling or relayout under a still pointer still
/// updates hover and fires boundary events.
#[test]
fn cursor_and_hidden_changes_skip_hit_test_while_scroll_and_relayout_update_hover() {
	let mut app = app();
	let errors = app.ui.add_sheet(
		"t.css",
		"body{margin:0}
		.port{position:absolute;left:0;top:0;width:120px;height:60px;overflow:auto}
		.row{height:60px;cursor:text}
		.row.link{cursor:pointer}
		.hidden{display:none}
		.mover{position:absolute;left:200px;top:0;width:120px;height:60px}",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let port = el(&mut app, body, Tag::Div);
	app.ui.add_class(port, "port");
	let r1 = el(&mut app, port, Tag::Div);
	app.ui.add_class(r1, "row");
	let r2 = el(&mut app, port, Tag::Div);
	app.ui.add_class(r2, "row");
	let hidden = el(&mut app, body, Tag::Div);
	app.ui.add_class(hidden, "hidden");
	let hidden_child = el(&mut app, hidden, Tag::Div);
	let mover = el(&mut app, body, Tag::Div);
	app.ui.add_class(mover, "mover");
	app.ui.update(0.0);

	send_real(&mut app, move_at(20.0, 20.0));
	assert_eq!(app.ui.input.hovered, Some(r1));
	assert_eq!(app.ui.input.cursor, Cursor::Text);

	let hits = std::cell::Cell::new(0);
	let counting = |doc: &Document, x: f32, y: f32| {
		hits.update(|n| n + 1);
		crate::paint::hits(doc, x, y)
	};
	let frame = |app: &mut App, now: f64| {
		app.ui.update(now);
		let changed = update_hover(app, &counting);
		(changed, hits.get())
	};

	// Unchanged frame skips hit testing.
	assert_eq!(frame(&mut app, 16.0), (false, 0));

	// Cursor-only class toggle refreshes cursor without a hit test.
	app.ui.add_class(r1, "link");
	assert_eq!(frame(&mut app, 32.0), (false, 0));
	assert_eq!(app.ui.input.cursor, Cursor::Pointer);

	// `set_cursor` refreshes cursor without a hit test.
	app.ui.set_cursor(r1, Some(Cursor::Grab));
	assert_eq!(frame(&mut app, 48.0), (false, 0));
	assert_eq!(app.ui.input.cursor, Cursor::Grab);
	app.ui.set_cursor(r1, None);
	assert_eq!(frame(&mut app, 64.0), (false, 0));
	assert_eq!(app.ui.input.cursor, Cursor::Pointer);

	// Mutations inside a `display: none` subtree skip hit testing.
	app.ui.set_style(hidden_child, "width:80px;height:40px");
	el(&mut app, hidden, Tag::Div);
	assert_eq!(frame(&mut app, 80.0), (false, 0));

	// Scrolling the port under the stationary pointer updates hover.
	app.ui.set_scroll(port, 0.0, 60.0);
	assert_eq!(frame(&mut app, 96.0), (true, 1));
	assert_eq!(app.ui.input.hovered, Some(r2));
	assert_eq!(app.ui.input.cursor, Cursor::Text);
	assert_eq!(frame(&mut app, 112.0), (false, 1), "settled after scroll");

	// Relayout moving a box over the stationary pointer updates hover.
	app.ui.set_style(mover, "left:0px");
	assert_eq!(frame(&mut app, 128.0), (true, 2));
	assert_eq!(app.ui.input.hovered, Some(mover));
	assert_eq!(frame(&mut app, 144.0), (false, 2), "settled after relayout");
}

/// A drag carrying one file entering at the injected hit.
fn drag_enter(allowed: DragOps) -> InputEvent {
	let kinds = DragKinds { files: 1, ..DragKinds::default() };
	InputEvent::DragEnter { x: 1.0, y: 1.0, kinds, allowed, mods: Modifiers::default() }
}

fn drag_over() -> InputEvent {
	InputEvent::DragOver {
		x:       1.0,
		y:       1.0,
		allowed: DragOps::ALL,
		mods:    Modifiers::default(),
	}
}

/// Logs `DragEnter`, `DragLeave` and `Drop` as they reach `node` from their
/// targets (`enter a` …), naming targets from `names`.
fn log_drags(app: &mut App, node: NodeId, names: &[(NodeId, &'static str)]) {
	for (kind, label) in
		[(EventKind::DragEnter, "enter"), (EventKind::DragLeave, "leave"), (EventKind::Drop, "drop")]
	{
		let names = names.to_vec();
		app.ui
			.on(node, kind, move |doc: &mut Document, event: &mut Event| {
				let name = names
					.iter()
					.find(|(n, _)| *n == event.target)
					.map_or("?", |(_, name)| name);
				push_log(doc, format!("{label} {name}"));
			});
	}
}

#[test]
fn drag_enter_and_leave_pair_as_the_target_changes() {
	let mut app = app();
	let body = app.ui.body();
	let outer = el(&mut app, body, Tag::Div);
	let inner = el(&mut app, outer, Tag::Span);
	let other = el(&mut app, body, Tag::Div);
	log_drags(&mut app, body, &[(outer, "outer"), (inner, "inner"), (other, "other")]);

	send(&mut app, drag_enter(DragOps::ALL), Some(inner));
	assert_eq!(app.log, ["enter inner"]);
	app.log.clear();
	send(&mut app, drag_over(), Some(inner));
	assert!(app.log.is_empty(), "moving inside the same element fires no enter/leave");
	send(&mut app, drag_over(), Some(outer));
	assert_eq!(app.log, ["enter outer", "leave inner"], "into the parent: enter first");
	app.log.clear();
	send(&mut app, drag_over(), Some(inner));
	send(&mut app, drag_over(), Some(other));
	assert_eq!(app.log, ["enter inner", "leave outer", "enter other", "leave inner"]);
	app.log.clear();
	send(&mut app, InputEvent::DragLeave, None);
	assert_eq!(app.log, ["leave other"], "leaving the window leaves the last target");
	app.log.clear();
	send(&mut app, InputEvent::DragLeave, None);
	assert!(app.log.is_empty(), "no drag, no leave");
	assert!(!state(&app, other, ElementState::HOVER), "drags do not hover");
}

#[test]
fn a_drop_reaches_only_an_accepting_target() {
	let mut app = app();
	let body = app.ui.body();
	let zone = el(&mut app, body, Tag::Div);
	let plain = el(&mut app, body, Tag::Div);
	log_drags(&mut app, body, &[(zone, "zone"), (plain, "plain")]);
	app.ui
		.on(zone, EventKind::DragOver, |_: &mut Document, event: &mut Event| {
			if event.kinds.files > 0 {
				event.set_drop_operation(Some(DropOp::Copy));
			}
		});
	app.ui
		.on(zone, EventKind::Drop, |doc: &mut Document, event: &mut Event| {
			let data = event.data.as_ref().expect("drop data");
			push_log(doc, format!("{:?} {:?}", data.files, event.drop_operation()));
		});
	let data = DragData { files: vec!["/tmp/a.png".into()], ..DragData::default() };
	let dropped = |data: &DragData| InputEvent::Drop {
		x:    1.0,
		y:    1.0,
		data: data.clone(),
		op:   DropOp::Copy,
	};

	send(&mut app, drag_enter(DragOps::ALL), Some(plain));
	assert_eq!(app.ui.input.drop_operation(), None, "unanswered: rejected");
	send(&mut app, dropped(&data), Some(plain));
	assert_eq!(app.log, ["enter plain", "leave plain"], "no drop on a rejecting target");

	app.log.clear();
	send(&mut app, drag_enter(DragOps::ALL), Some(zone));
	assert_eq!(app.ui.input.drop_operation(), Some(DropOp::Copy));
	send(&mut app, dropped(&data), Some(zone));
	assert_eq!(app.log, ["enter zone", "[\"/tmp/a.png\"] Some(Copy)", "drop zone", "leave zone"]);
	assert_eq!(app.ui.input.drop_operation(), None, "the drag is over");

	app.log.clear();
	send(&mut app, drag_enter(DragOps::MOVE), Some(zone));
	assert_eq!(app.ui.input.drop_operation(), None, "an operation the source forbids rejects");
}

#[test]
fn a_drop_whose_target_was_redrawn_goes_to_what_is_there_now() {
	let mut app = app();
	let body = app.ui.body();
	let zone = el(&mut app, body, Tag::Div);
	let plain = el(&mut app, body, Tag::Div);
	app.ui
		.on(zone, EventKind::DragOver, |_: &mut Document, event: &mut Event| {
			event.set_drop_operation(Some(DropOp::Copy));
		});
	let drop = || InputEvent::Drop {
		x:    1.0,
		y:    1.0,
		data: DragData { files: vec!["/tmp/a.png".into()], ..DragData::default() },
		op:   DropOp::Copy,
	};
	let old = el(&mut app, zone, Tag::Span);
	let new = el(&mut app, zone, Tag::Span);
	log_drags(&mut app, body, &[(zone, "zone"), (plain, "plain"), (old, "old"), (new, "new")]);

	send(&mut app, drag_enter(DragOps::ALL), Some(old));
	app.ui.remove(old);
	send(&mut app, drop(), Some(new));
	assert_eq!(app.log, ["enter old", "enter new", "drop new", "leave new"]);
	assert_eq!(app.ui.input.drop_operation(), None, "the drag is over");

	app.log.clear();
	send(&mut app, drag_enter(DragOps::ALL), Some(new));
	app.ui.remove(new);
	send(&mut app, drop(), Some(plain));
	assert_eq!(
		app.log,
		["enter new", "enter plain", "leave plain"],
		"what is there now never accepted the drag"
	);

	app.log.clear();
	let last = el(&mut app, zone, Tag::Span);
	send(&mut app, drag_enter(DragOps::ALL), Some(last));
	app.ui.remove(last);
	app.log.clear();
	send(&mut app, drop(), None);
	assert!(app.log.is_empty(), "nothing is there now");
	assert_eq!(app.ui.input.drop_operation(), None, "the drag is over");
}

#[test]
fn the_deepest_answering_handler_chooses_the_operation() {
	let mut app = app();
	let body = app.ui.body();
	let outer = el(&mut app, body, Tag::Div);
	let inner = el(&mut app, outer, Tag::Span);
	let quiet = el(&mut app, outer, Tag::Span);
	let answer = |app: &mut App, node: NodeId, op: Option<DropOp>| {
		app.ui
			.on(node, EventKind::DragOver, move |_: &mut Document, event: &mut Event| {
				event.set_drop_operation(op);
			});
	};
	answer(&mut app, inner, Some(DropOp::Move));
	answer(&mut app, outer, Some(DropOp::Copy));
	answer(&mut app, body, Some(DropOp::Link));

	send(&mut app, drag_enter(DragOps::ALL), Some(inner));
	assert_eq!(app.ui.input.drop_operation(), Some(DropOp::Move));
	send(&mut app, drag_over(), Some(quiet));
	assert_eq!(app.ui.input.drop_operation(), Some(DropOp::Copy), "unanswered: the parent decides");
	send(&mut app, drag_over(), Some(outer));
	assert_eq!(app.ui.input.drop_operation(), Some(DropOp::Copy));

	answer(&mut app, inner, None);
	send(&mut app, drag_over(), Some(inner));
	assert_eq!(
		app.ui.input.drop_operation(),
		None,
		"the node's own later handler rejects; ancestors cannot overrule it"
	);
}

#[test]
fn start_drag_ends_at_the_source_element() {
	let mut app = app();
	let body = app.ui.body();
	let row = el(&mut app, body, Tag::Div);
	let label = el(&mut app, row, Tag::Span);
	app.ui
		.on(row, EventKind::PointerDown, |doc: &mut Document, _: &mut Event| {
			let data = DragData { text: Some("row".into()), ..DragData::default() };
			doc.start_drag(data, None, DragOps::COPY.with(DropOp::Move));
		});
	log(&mut app, row, EventKind::Click, "click");
	app.ui
		.on(row, EventKind::DragEnd, |doc: &mut Document, event: &mut Event| {
			push_log(doc, format!("end {:?}", event.drop_operation()));
		});

	send(&mut app, down(1), Some(label));
	let request = app.ui.input.start_drag().expect("a request");
	assert_eq!(request.data.text.as_deref(), Some("row"));
	assert_eq!(request.source, label);
	assert!(app.ui.input.start_drag().is_none(), "handed to the host once");
	send(&mut app, up(), Some(label));
	assert!(app.log.is_empty(), "a press that dragged out does not click");
	assert!(app.ui.input.drag_out().is_some(), "in progress until the host reports its end");

	send(&mut app, InputEvent::DragEnd(Some(DropOp::Copy)), None);
	assert_eq!(app.log, ["end Some(Copy)"]);
	assert!(app.ui.input.drag_out().is_none());
	app.log.clear();
	send(&mut app, InputEvent::DragEnd(None), None);
	assert!(app.log.is_empty(), "no drag, no end");
}

/// A row that drags "row" out (copy or move) once pressed, logging its
/// pointer events, clicks and `DragEnd`; a zone that takes moves, logging
/// what is dropped; a plain element that answers nothing; a button. The
/// body logs drag events by target.
fn carried_app() -> (App, NodeId, NodeId, NodeId, NodeId) {
	let mut app = app();
	let body = app.ui.body();
	let row = el(&mut app, body, Tag::Div);
	let zone = el(&mut app, body, Tag::Div);
	let plain = el(&mut app, body, Tag::Div);
	let button = el(&mut app, body, Tag::Button);
	app.ui
		.on(row, EventKind::PointerDown, |doc: &mut Document, _: &mut Event| {
			let data = DragData { text: Some("row".into()), ..DragData::default() };
			doc.start_drag(data, None, DragOps::COPY.with(DropOp::Move));
		});
	log_presses(&mut app, row);
	app.ui
		.on(row, EventKind::DragEnd, |doc: &mut Document, event: &mut Event| {
			push_log(doc, format!("end {:?}", event.drop_operation()));
		});
	app.ui
		.on(zone, EventKind::DragOver, |_: &mut Document, event: &mut Event| {
			event.set_drop_operation(Some(DropOp::Move));
		});
	app.ui
		.on(zone, EventKind::Drop, |doc: &mut Document, event: &mut Event| {
			let text = event.data.as_ref().and_then(|d| d.text.clone());
			push_log(doc, format!("{text:?} {:?}", event.drop_operation()));
		});
	log_drags(&mut app, body, &[(zone, "zone"), (plain, "plain")]);
	log(&mut app, button, EventKind::Click, "click button");
	(app, row, zone, plain, button)
}

#[test]
fn a_carried_drag_follows_its_finger_and_drops_where_accepted() {
	let (mut app, row, zone, plain, button) = carried_app();
	send(&mut app, touch_down(1, 5.0, 5.0), Some(row));
	assert!(!app.ui.drag_inside(), "nothing runs until the finger moves");
	assert!(app.ui.input.start_drag().is_none(), "the document carries it, not the host");
	assert_eq!(app.ui.next_timer_due(), None, "a dragging finger opens no context menu");

	send(&mut app, touch_move(1, 5.0, 40.0), Some(plain));
	send(&mut app, touch_move(1, 5.0, 80.0), Some(zone));
	assert_eq!(app.ui.input.drop_operation(), Some(DropOp::Move));
	send(&mut app, touch_up(1, 5.0, 80.0), Some(zone));
	assert_eq!(app.log, [
		"down",
		"enter plain",
		"enter zone",
		"leave plain",
		"Some(\"row\") Some(Move)",
		"drop zone",
		"leave zone",
		"up",
		"end Some(Move)",
	]);
	assert!(app.ui.input.drag_out().is_none());

	app.log.clear();
	send(&mut app, touch_down(1, 5.0, 5.0), Some(button));
	send(&mut app, touch_up(1, 5.0, 5.0), Some(button));
	assert_eq!(app.log, ["click button"], "taps click again once the drag ended");
}

#[test]
fn a_carried_drag_abandoned_or_rejected_ends_with_no_operation() {
	for (end, logged) in [
		(touch_up(1, 5.0, 40.0), &["leave plain", "up", "end None"][..]),
		(InputEvent::PointerCancel { id: 1 }, &["leave plain", "cancel", "end None"]),
		(key(Key::Escape, false), &["leave plain", "end None"]),
	] {
		let (mut app, row, _, plain, _) = carried_app();
		send(&mut app, touch_down(1, 5.0, 5.0), Some(row));
		app.ui.drag_inside();
		send(&mut app, touch_move(1, 5.0, 40.0), Some(plain));
		app.log.clear();
		send(&mut app, end.clone(), Some(plain));
		assert_eq!(app.log, logged, "{end:?}");
		assert!(app.ui.input.drag_out().is_none(), "{end:?}");
	}

	// After Esc the finger moves on as a plain press that clicks nothing.
	let (mut app, row, _, plain, _) = carried_app();
	send(&mut app, touch_down(1, 5.0, 5.0), Some(row));
	app.ui.drag_inside();
	send(&mut app, key(Key::Escape, false), None);
	app.log.clear();
	send(&mut app, touch_move(1, 5.0, 60.0), Some(plain));
	send(&mut app, touch_up(1, 5.0, 5.0), Some(row));
	assert_eq!(app.log, ["move", "up"]);
}

#[test]
fn a_carried_drag_with_no_press_to_follow_ends_at_once() {
	let (mut app, ..) = carried_app();
	let root = app.ui.root();
	log(&mut app, root, EventKind::DragEnd, "end");
	app.ui.start_drag(
		DragData { text: Some("x".into()), ..DragData::default() },
		None,
		DragOps::COPY,
	);
	assert!(app.ui.drag_inside());
	assert_eq!(app.log, ["end"]);
	assert!(app.ui.input.drag_out().is_none());
}

/// The visible tooltip's anchor and text after a frame at `now`.
fn tip_at(app: &mut App, now: f64) -> Option<(NodeId, String)> {
	app.ui.update(now);
	app.ui
		.input
		.tooltip
		.as_ref()
		.map(|tip| (tip.anchor, tip.text.clone()))
}

/// Two titled buttons and an untitled gap.
fn tooltip_app() -> (App, NodeId, NodeId, NodeId) {
	let mut app = app();
	let body = app.ui.body();
	let a = el(&mut app, body, Tag::Button);
	let b = el(&mut app, body, Tag::Button);
	let gap = el(&mut app, body, Tag::Div);
	app.ui.set_attr(a, "title", "New branch  ⌘B");
	app.ui.set_attr(b, "title", "Undo  ⌘Z");
	(app, a, b, gap)
}

#[test]
fn tooltip_shows_once_the_pointer_rests_on_the_nearest_title() {
	let mut app = app();
	let body = app.ui.body();
	let row = el(&mut app, body, Tag::Div);
	let icon = el(&mut app, row, Tag::Span);
	let silent = el(&mut app, row, Tag::Span);
	app.ui.set_attr(row, "title", "Open run");
	app.ui.set_attr(silent, "title", "");
	send(&mut app, move_to(), Some(icon));
	assert_eq!(app.ui.input.tooltip_due(), Some(tuning().tooltip_delay_ms));
	assert_eq!(app.ui.next_timer_due(), Some(tuning().tooltip_delay_ms), "drivers wake for it");
	assert_eq!(tip_at(&mut app, 300.0), None);
	send(&mut app, move_to(), Some(icon));
	assert_eq!(tip_at(&mut app, 700.0), None, "moving restarts the rest");
	assert_eq!(tip_at(&mut app, 800.0), Some((row, "Open run".to_owned())));
	assert_eq!(app.ui.input.tooltip_due(), None);

	send(&mut app, move_to(), Some(silent));
	assert_eq!(tip_at(&mut app, 2000.0), None, "an empty title silences ancestors");
}

#[test]
fn tooltip_stays_warm_across_neighbors() {
	let (mut app, a, b, gap) = tooltip_app();
	send(&mut app, move_to(), Some(a));
	assert_eq!(tip_at(&mut app, 500.0).map(|t| t.0), Some(a));
	send(&mut app, move_to(), Some(b));
	assert_eq!(tip_at(&mut app, 516.0), Some((b, "Undo  ⌘Z".to_owned())), "switches at once");

	send(&mut app, move_to(), Some(gap));
	assert_eq!(tip_at(&mut app, 600.0), None);
	send(&mut app, move_to(), Some(a));
	assert_eq!(tip_at(&mut app, 616.0).map(|t| t.0), Some(a), "still warm after a gap");

	send(&mut app, move_to(), Some(gap));
	app.ui.update(700.0);
	app.ui.update(700.0 + tuning().tooltip_warm_ms + 1.0);
	send(&mut app, move_to(), Some(b));
	let cold = 700.0 + tuning().tooltip_warm_ms + 1.0;
	assert_eq!(tip_at(&mut app, cold + 16.0), None, "cooled down");
	assert_eq!(tip_at(&mut app, cold + tuning().tooltip_delay_ms).map(|t| t.0), Some(b));
}

#[test]
fn top_layer_escape_respects_tiers_and_returns_modal_focus() {
	use crate::top_layer::{InputTrap, LayerTier};
	let mut app = app();
	let body = app.ui.body();
	let opener = el(&mut app, body, Tag::Input);
	let modal = el(&mut app, body, Tag::Div);
	let field = el(&mut app, modal, Tag::Input);
	let menu = el(&mut app, modal, Tag::Div);
	let old_menu = el(&mut app, body, Tag::Div);
	app.ui
		.show_top_layer(old_menu, LayerTier::Menu, InputTrap::None);
	app.ui.focus(opener);
	app.ui
		.show_top_layer(modal, LayerTier::Modal, InputTrap::Modal);
	assert!(!app.ui.layer_allows(old_menu), "an earlier page menu cannot poke through a modal");
	assert_eq!(app.ui.top_layer(), Some(modal));
	app.ui.focus(field);
	app.ui
		.show_top_layer(menu, LayerTier::Menu, InputTrap::None);
	app.ui.focus(opener);
	assert_eq!(app.ui.focused(), Some(field));
	assert!(send(&mut app, key(Key::Escape, false), None));
	assert_eq!(app.ui.top_layer(), Some(modal));
	assert!(app.ui.attr(menu, "hidden").is_some());
	log(&mut app, body, EventKind::KeyDown, "background hotkey");
	send(&mut app, key(Key::Enter, false), None);
	assert!(app.log.is_empty(), "a modal shortcut must not escape to the window keymap");
	assert!(send(&mut app, key(Key::Escape, false), None));
	assert_eq!(app.ui.focused(), Some(opener));
}

#[test]
fn top_layer_outside_press_exempts_invoker_then_reaches_target() {
	use crate::top_layer::{InputTrap, LayerTier};
	let mut app = app();
	let body = app.ui.body();
	let opener = el(&mut app, body, Tag::Button);
	let other = el(&mut app, body, Tag::Button);
	let pop = el(&mut app, body, Tag::Div);
	app.ui
		.show_top_layer(pop, LayerTier::Popover, InputTrap::None);
	app.ui.set_layer_light_dismiss(pop, Some(opener));
	send(&mut app, down(1), Some(opener));
	assert_eq!(app.ui.top_layer(), Some(pop));
	send(&mut app, up(), Some(opener));
	log(&mut app, other, EventKind::PointerDown, "outside");
	send(&mut app, down(1), Some(other));
	assert!(app.ui.top_layer().is_none());
	assert_eq!(app.log, ["outside"]);
}

#[test]
fn press_key_and_scroll_dismiss_until_another_element() {
	let (mut app, a, b, _) = tooltip_app();
	send(&mut app, move_to(), Some(a));
	assert!(tip_at(&mut app, 500.0).is_some());
	send(&mut app, down(1), Some(a));
	assert_eq!(app.ui.input.tooltip, None, "hidden on press");
	send(&mut app, up(), Some(a));
	send(&mut app, move_to(), Some(a));
	assert_eq!(tip_at(&mut app, 2000.0), None, "silent while on the pressed element");

	send(&mut app, move_to(), Some(b));
	assert_eq!(tip_at(&mut app, 2016.0), None, "a press cools the warm state");
	assert_eq!(tip_at(&mut app, 2500.0).map(|t| t.0), Some(b));
	send(&mut app, key(Key::Tab, false), None);
	assert_eq!(tip_at(&mut app, 2516.0), None, "hidden on key press");

	send(&mut app, move_to(), Some(a));
	assert!(tip_at(&mut app, 3100.0).is_some());
	send(&mut app, wheel(40.0, ScrollPhase::None, ScrollPhase::None), Some(a));
	assert_eq!(tip_at(&mut app, 3116.0), None, "hidden on scroll");
}

#[test]
fn tooltip_hides_with_its_element_and_ignores_moves_while_pressed() {
	let (mut app, a, b, _) = tooltip_app();
	send(&mut app, move_to(), Some(a));
	assert!(tip_at(&mut app, 500.0).is_some());
	app.ui.remove(a);
	assert_eq!(tip_at(&mut app, 516.0), None);

	send(&mut app, down(1), Some(b));
	send(&mut app, move_to(), Some(b));
	assert_eq!(app.ui.input.tooltip_due(), None, "drags arm nothing");
	send(&mut app, InputEvent::PointerLeave, None);
	assert_eq!(tip_at(&mut app, 2000.0), None);
}

#[test]
fn icon_only_controls_use_their_aria_label() {
	let mut app = app();
	let body = app.ui.body();
	let icon = el(&mut app, body, Tag::Button);
	let glyph = el(&mut app, icon, Tag::Span);
	let labeled = el(&mut app, body, Tag::Button);
	let region = el(&mut app, body, Tag::Div);
	app.ui.set_attr(icon, "aria-label", "Fetch");
	app.ui.set_attr(labeled, "aria-label", "Push");
	app.ui.append_text(labeled, "Push");
	app.ui.set_attr(region, "aria-label", "Graph");
	send(&mut app, move_to(), Some(glyph));
	assert_eq!(tip_at(&mut app, 500.0), Some((icon, "Fetch".to_owned())));
	send(&mut app, move_to(), Some(labeled));
	assert_eq!(tip_at(&mut app, 1500.0), None, "visible text already names it");
	send(&mut app, move_to(), Some(region));
	assert_eq!(tip_at(&mut app, 2500.0), None, "not a control");
}

fn field_app() -> (App, NodeId) {
	let mut app = app();
	let body = app.ui.body();
	let input = el(&mut app, body, Tag::Input);
	log(&mut app, input, EventKind::Input, "input");
	app.ui.focus(input);
	(app, input)
}

#[test]
fn a_focused_fields_caret_blinks_on_a_timer_not_every_frame() {
	let (mut app, input) = field_app();
	assert!(!app.ui.update(100.0), "a blinking caret needs no frame on every refresh");
	assert_eq!(app.ui.next_timer_due(), Some(500.0), "drivers wake for its next phase");
	assert!(!app.ui.update(600.0));
	assert_eq!(app.ui.next_timer_due(), Some(1000.0));
	app.ui.set_style(input, "caret-color:transparent");
	app.ui.update(700.0);
	assert_eq!(app.ui.next_timer_due(), None, "a transparent caret has nothing to blink");
}

#[test]
fn a_click_into_the_focused_field_shows_its_caret_at_once() {
	let (mut app, input) = field_app();
	app.ui.update(700.0);
	assert_eq!(app.ui.next_timer_due(), Some(1000.0), "mid-blink, the caret is off");
	send(&mut app, down(1), Some(input));
	send(&mut app, up(), Some(input));
	app.ui.update(720.0);
	assert_eq!(app.ui.next_timer_due(), Some(1200.0), "the click at 700 restarted the blink");
}

#[test]
fn an_idle_fields_caret_holds_until_typing_or_the_window_coming_back() {
	let (mut app, _input) = field_app();
	app.ui.update(crate::CARET_BLINK_TIMEOUT_MS + 100.0);
	assert_eq!(app.ui.next_timer_due(), None, "idle past the timeout, nothing wakes");
	send(&mut app, InputEvent::Text("a".into()), None);
	app.ui.update(crate::CARET_BLINK_TIMEOUT_MS + 200.0);
	assert!(app.ui.next_timer_due().is_some(), "typing restarts it");
	send(&mut app, InputEvent::WindowFocus(false), None);
	app.ui.update(30_000.0);
	send(&mut app, InputEvent::WindowFocus(true), None);
	app.ui.update(30_100.0);
	assert_eq!(app.ui.next_timer_due(), Some(30_500.0), "the window back, it blinks again");
}

#[test]
fn a_wake_up_stays_a_timer_until_the_clock_reaches_it() {
	let mut app = app();
	app.ui.wake_at(300.0);
	app.ui.wake_at(200.0);
	assert_eq!(app.ui.next_timer_due(), Some(200.0), "the earliest wins");
	let frame = app.ui.begin_frame(200.0);
	assert_eq!(app.ui.next_timer_due(), Some(300.0), "the one reached goes, the later one stays");
	// A tick asks for its next wake-up after the frame's start; the
	// frame's update keeps it.
	app.ui.wake_at(730.0);
	app.ui.advance_frame(frame);
	assert_eq!(app.ui.next_timer_due(), Some(300.0));
	app.ui.update(300.0);
	assert_eq!(app.ui.next_timer_due(), Some(730.0));
}

fn command(app: &mut App, command: EditCommand) -> bool {
	send(app, InputEvent::Command(command), None)
}

fn caret(app: &App, input: NodeId) -> (usize, usize) {
	let state = app.ui.node(input).input.field();
	(state.anchor, state.caret)
}

#[test]
fn an_input_deletes_to_its_end_and_ignores_yank() {
	let (mut app, input) = field_app();
	send(&mut app, InputEvent::Text("hello world".into()), None);
	command(&mut app, EditCommand::MoveWordLeft { extend: false });
	command(&mut app, EditCommand::DeleteToLineEnd);
	assert_eq!(app.ui.input_value(input), "hello ");
	assert_eq!(caret(&app, input), (6, 6));
	assert!(!command(&mut app, EditCommand::Yank), "the kill buffer is the code view's");
	assert_eq!(app.ui.input_value(input), "hello ");
}

/// A drag selecting words in a field stops once the value changes under it
/// (the app clears it): its origin indexes text that is gone, and extending
/// to it left the selection past the value's end for the next edit.
#[test]
fn a_field_drag_stops_selecting_once_the_value_changes() {
	let (mut app, input) = field_app();
	send(&mut app, InputEvent::Text("hello world".into()), None);
	app.ui.update(0.0);
	send(&mut app, down(2), Some(input));
	assert_eq!(caret(&app, input), (0, 5), "the double click selects \"hello\"");
	app.ui.set_input_value(input, "");
	send(&mut app, move_to(), Some(input));
	assert_eq!(caret(&app, input), (0, 0));
	send(&mut app, InputEvent::Text("x".into()), None);
	assert_eq!(app.ui.input_value(input), "x");
}

/// The click that brought the window forward (macOS) focuses without moving
/// a field's caret; the next click places it.
#[test]
fn the_window_activating_click_leaves_a_fields_caret() {
	let (mut app, input) = field_app();
	send(&mut app, InputEvent::Text("hello".into()), None);
	app.ui.update(0.0);
	let click = |app: &mut App, activating: bool| {
		let pointer = Pointer { activating, ..Pointer::MOUSE };
		let button = PointerButton::Primary;
		let mods = Modifiers::default();
		send(
			app,
			InputEvent::PointerDown { x: 1.0, y: 1.0, button, clicks: 1, pointer, mods },
			Some(input),
		);
		send(app, InputEvent::PointerUp { x: 1.0, y: 1.0, button, pointer, mods }, Some(input));
	};
	click(&mut app, true);
	assert_eq!(caret(&app, input), (5, 5));
	assert_eq!(app.ui.focused(), Some(input));
	click(&mut app, false);
	assert_ne!(caret(&app, input), (5, 5), "a later click places the caret");
}

#[test]
fn replacement_matches_the_committed_suffix_across_grapheme_boundaries() {
	for (first, last, suffix, expected) in
		[("🇦", "🇧🇨", "🇨", "🇦🇧X"), ("a", "👍🏽", "👍🏽", "aX"), ("a", "e\u{301}", "\u{301}", "aeX")]
	{
		let (mut app, input) = field_app();
		send(&mut app, InputEvent::Text(first.into()), None);
		send(&mut app, InputEvent::Text(last.into()), None);
		let edit = InputEvent::ReplaceText { suffix: suffix.into(), text: "X".into() };
		assert!(send(&mut app, edit, None));
		assert_eq!(app.ui.input_value(input), expected);
		assert_eq!(caret(&app, input), (expected.len(), expected.len()));
		command(&mut app, EditCommand::Undo);
		assert_eq!(app.ui.input_value(input), format!("{first}{last}"));
	}
}

#[test]
fn field_typing_word_motion_and_grapheme_deletion() {
	let (mut app, input) = field_app();
	assert!(send(&mut app, InputEvent::Text("hello world".into()), None));
	assert_eq!(app.ui.input_value(input), "hello world");
	assert_eq!(app.log, ["input"]);
	assert!(state(&app, input, ElementState::FOCUS_VISIBLE), "text fields always show focus");

	command(&mut app, EditCommand::MoveWordLeft { extend: false });
	assert_eq!(caret(&app, input), (6, 6));
	command(&mut app, EditCommand::MoveWordLeft { extend: true });
	assert_eq!(caret(&app, input), (6, 0));
	command(&mut app, EditCommand::MoveRight { extend: false });
	assert_eq!(caret(&app, input), (6, 6), "a plain move collapses to the selection end");
	command(&mut app, EditCommand::MoveLineEnd { extend: false });

	send(&mut app, InputEvent::Text(" ae\u{301}👍🏽".into()), None);
	command(&mut app, EditCommand::DeleteBackward);
	assert_eq!(app.ui.input_value(input), "hello world ae\u{301}");
	command(&mut app, EditCommand::DeleteBackward);
	assert_eq!(app.ui.input_value(input), "hello world a");
	command(&mut app, EditCommand::DeleteWordBackward);
	assert_eq!(app.ui.input_value(input), "hello world ");

	command(&mut app, EditCommand::Undo);
	assert_eq!(app.ui.input_value(input), "hello world a");
	command(&mut app, EditCommand::Undo);
	assert_eq!(app.ui.input_value(input), "hello world ae\u{301}👍🏽", "backspaces coalesce");
	command(&mut app, EditCommand::Undo);
	assert_eq!(
		app.ui.input_value(input),
		"hello world",
		"typing after a caret move is its own step"
	);
	command(&mut app, EditCommand::Redo);
	command(&mut app, EditCommand::Redo);
	command(&mut app, EditCommand::Redo);
	assert_eq!(app.ui.input_value(input), "hello world ");
}

#[test]
fn a_lowered_undo_limit_drops_the_oldest_steps() {
	let (mut app, input) = field_app();
	for text in ["a", "b", "c", "d"] {
		send(&mut app, InputEvent::Text(text.into()), None);
		// A caret move ends the step.
		command(&mut app, EditCommand::MoveLineEnd { extend: false });
	}
	app.ui.host.tuning.undo_limit = 2;
	send(&mut app, InputEvent::Text("e".into()), None);
	for _ in 0..5 {
		command(&mut app, EditCommand::Undo);
	}
	assert_eq!(app.ui.input_value(input), "abc", "only the last two steps undo");
}

#[test]
fn field_select_all_copy_cut_and_paste() {
	let (mut app, input) = field_app();
	send(&mut app, InputEvent::Text("abc".into()), None);
	assert!(!command(&mut app, EditCommand::Copy), "nothing selected");
	command(&mut app, EditCommand::SelectAll);
	assert_eq!(caret(&app, input), (0, 3));
	assert!(command(&mut app, EditCommand::Copy));
	assert_eq!(app.ui.input.copied.as_deref(), Some("abc"));
	assert_eq!(app.ui.input_value(input), "abc");

	app.log.clear();
	command(&mut app, EditCommand::Cut);
	assert_eq!(app.ui.input_value(input), "");
	assert_eq!(app.log, ["input"]);

	send(&mut app, InputEvent::Paste("line\r\none\rtwo\n".into()), None);
	assert_eq!(
		app.ui.input_value(input),
		"line one two",
		"single-line fields take line breaks as spaces, dropping trailing ones"
	);
	assert!(!command(&mut app, EditCommand::Paste), "the host answers Paste with InputEvent::Paste");
}

/// Copy and Cut leave a password field's selection, and a field marked
/// secret, off the clipboard and in place; Paste and deleting still edit
/// it. A text field copies and cuts.
#[test]
fn a_secret_fields_copy_and_cut_do_nothing() {
	let (mut app, input) = field_app();
	app.ui.set_attr(input, "type", "password");
	// The author's role does not make it any less a password.
	app.ui.set_attr(input, "role", "textbox");
	send(&mut app, InputEvent::Text("hunter2".into()), None);
	command(&mut app, EditCommand::SelectAll);
	app.log.clear();
	assert!(command(&mut app, EditCommand::Copy), "the field keeps Copy");
	command(&mut app, EditCommand::Cut);
	assert_eq!(app.ui.input.copied, None);
	assert_eq!(app.ui.input_value(input), "hunter2");
	assert_eq!(caret(&app, input), (0, 7), "the selection stays");
	assert!(app.log.is_empty(), "no Input event");

	app.ui.remove_attr(input, "type");
	app.ui.set_secret(input, true);
	command(&mut app, EditCommand::Copy);
	command(&mut app, EditCommand::Cut);
	assert_eq!(app.ui.input.copied, None, "a field marked secret");
	assert_eq!(app.ui.input_value(input), "hunter2");

	send(&mut app, InputEvent::Paste("pass".into()), None);
	assert_eq!(app.ui.input_value(input), "pass", "Paste replaces the selection");
	command(&mut app, EditCommand::DeleteBackward);
	send(&mut app, InputEvent::Text("t".into()), None);
	assert_eq!(app.ui.input_value(input), "past");

	app.ui.set_secret(input, false);
	command(&mut app, EditCommand::SelectAll);
	command(&mut app, EditCommand::Cut);
	assert_eq!(app.ui.input.copied.as_deref(), Some("past"), "a text field cuts");
	assert_eq!(app.ui.input_value(input), "");
}

/// A `readonly` field keeps focus, moves its caret, selects and copies, but
/// no input changes its value: typing, IME text, Paste, Cut, deleting,
/// Undo. The app still sets it.
#[test]
fn a_read_only_field_refuses_every_edit_from_input() {
	let (mut app, input) = field_app();
	send(&mut app, InputEvent::Text("abc".into()), None);
	app.ui.set_attr(input, "readonly", "");
	app.log.clear();
	send(&mut app, InputEvent::Text("x".into()), None);
	send(&mut app, InputEvent::Paste("y".into()), None);
	command(&mut app, EditCommand::DeleteBackward);
	command(&mut app, EditCommand::DeleteWordBackward);
	command(&mut app, EditCommand::Undo);
	send(&mut app, InputEvent::Preedit { text: "ni".into(), cursor: None }, None);
	assert_eq!(app.ui.node(input).input.field().preedit, None, "no composition");
	send(&mut app, InputEvent::Preedit { text: String::new(), cursor: None }, None);
	send(&mut app, InputEvent::Text("你".into()), None);
	assert_eq!(app.ui.input_value(input), "abc");

	command(&mut app, EditCommand::MoveLeft { extend: true });
	assert_eq!(caret(&app, input), (3, 2), "the caret moves and selects");
	command(&mut app, EditCommand::Cut);
	assert_eq!(app.ui.input.copied, None, "Cut takes nothing from it");
	command(&mut app, EditCommand::DeleteForward);
	command(&mut app, EditCommand::SelectAll);
	send(&mut app, InputEvent::Text("z".into()), None);
	assert_eq!(app.ui.input_value(input), "abc");
	assert!(app.log.is_empty(), "no Input event");

	assert!(command(&mut app, EditCommand::Copy));
	assert_eq!(app.ui.input.copied.as_deref(), Some("abc"));
	assert_eq!(app.ui.focused(), Some(input));

	app.ui.set_input_value(input, "set");
	assert_eq!(app.ui.input_value(input), "set", "the app sets it");
}

/// A finger held in a focused text field asks the host for its edit menu
/// (Paste, Select All); Select All chosen from it shows it again with Copy
/// and Cut, a later Select All (after a press) does not.
#[test]
fn a_long_press_in_a_field_shows_its_edit_menu() {
	let (mut app, input) = field_app();
	app.ui.set_input_value(input, "hello");
	app.ui.update(0.0);
	send(&mut app, touch_down(1, 2.0, 5.0), Some(input));
	app.ui.update(tuning().long_press_ms);
	app.ui.run_callbacks();
	let menu = app
		.ui
		.input
		.edit_menu
		.take()
		.expect("the long press asks for the edit menu");
	assert!(menu.paste && menu.select_all, "{menu:?}");
	assert!(!menu.copy && !menu.cut, "nothing is selected: {menu:?}");
	send(&mut app, touch_up(1, 2.0, 5.0), Some(input));
	assert_eq!(app.ui.input.edit_menu, None, "the lift asks for nothing");

	command(&mut app, EditCommand::SelectAll);
	assert_eq!(caret(&app, input), (0, 5));
	let menu = app
		.ui
		.input
		.edit_menu
		.take()
		.expect("Select All from the menu shows it again");
	assert!(menu.copy && menu.cut && menu.paste && !menu.select_all, "{menu:?}");

	send(&mut app, touch_down(1, 2.0, 5.0), Some(input));
	send(&mut app, touch_up(1, 2.0, 5.0), Some(input));
	command(&mut app, EditCommand::SelectAll);
	assert_eq!(app.ui.input.edit_menu, None, "a tap ended the menu's turn");

	// A read-only field offers no Paste or Cut.
	app.ui.set_attr(input, "readonly", "");
	send(&mut app, touch_down(1, 2.0, 5.0), Some(input));
	app.ui.update(tuning().long_press_ms * 3.0);
	app.ui.run_callbacks();
	let menu = app
		.ui
		.input
		.edit_menu
		.take()
		.expect("a read-only field still selects");
	assert!(!menu.paste && !menu.cut, "{menu:?}");
}

#[test]
fn field_select_range_counts_chars_and_clamps() {
	let (mut app, input) = field_app();
	app.ui.set_input_value(input, "é-files.rs");
	app.ui.select_input_range(input, 0, 7);
	assert_eq!(caret(&app, input), (0, 8), "char offsets become byte offsets past 'é'");
	app.ui.select_input_range(input, 3, 99);
	assert_eq!(caret(&app, input), (4, 11), "the end clamps to the value");
	app.ui.select_input_range(input, 9, 2);
	assert_eq!(caret(&app, input), (3, 3), "a start past the end collapses to the end");
}

#[test]
fn ime_preedit_then_commit() {
	let (mut app, input) = field_app();
	send(&mut app, InputEvent::Text("ab".into()), None);
	app.log.clear();
	send(&mut app, InputEvent::Preedit { text: "ni".into(), cursor: Some((2, 2)) }, None);
	let state = app.ui.node(input).input.field();
	assert_eq!(state.value, "ab");
	assert_eq!(state.preedit, Some(Preedit { text: "ni".into(), cursor: Some((2, 2)) }));
	assert!(app.log.is_empty(), "composition does not change the value");
	assert!(
		!command(&mut app, EditCommand::DeleteBackward),
		"keys belong to the IME while composing"
	);

	send(&mut app, InputEvent::Preedit { text: String::new(), cursor: None }, None);
	send(&mut app, InputEvent::Text("你".into()), None);
	let state = app.ui.node(input).input.field();
	assert_eq!(state.value, "ab你");
	assert_eq!(state.preedit, None);
	assert_eq!((state.anchor, state.caret), (5, 5));
	assert_eq!(app.log, ["input"]);
}

#[test]
fn keys_go_to_the_focused_field_and_are_left_to_the_host_unless_prevented() {
	let (mut app, input) = field_app();
	let body = app.ui.body();
	log(&mut app, body, EventKind::KeyDown, "body");
	assert!(!send(&mut app, key(Key::Char('x'), false), None), "unprevented keys reach text input");
	app.ui
		.on(input, EventKind::KeyDown, |_: &mut Document, event: &mut Event| {
			if event.key == Some(Key::Enter) {
				event.prevent();
			}
		});
	assert!(send(&mut app, key(Key::Enter, false), None));
	assert_eq!(app.log, ["body", "body"]);

	send(&mut app, InputEvent::Preedit { text: "zh".into(), cursor: None }, None);
	assert!(
		!send(&mut app, key(Key::Enter, false), None),
		"while composing, Enter goes to the IME, not to handlers that would prevent it"
	);
	assert_eq!(app.log, ["body", "body"]);
	send(&mut app, InputEvent::Preedit { text: String::new(), cursor: None }, None);
	assert!(send(&mut app, key(Key::Enter, false), None), "handlers get Enter once it ends");
}

/// A Hangul input method ends its composition on Enter, then passes the key
/// on as `insertNewline:`: a terminal's field (it takes Enter itself, so the
/// program gets Return) sees the key, not a line break typed into it.
#[test]
fn a_key_the_ime_passes_back_after_committing_reaches_handlers() {
	let (mut app, area) = textarea_app("");
	app.ui
		.on(area, EventKind::KeyDown, |doc: &mut Document, event: &mut Event| {
			if event.key == Some(Key::Enter) {
				push_log(doc, "enter");
				event.prevent();
			}
		});
	let enter_up = InputEvent::KeyUp {
		key:      Key::Enter,
		mods:     Modifiers::default(),
		physical: Physical::default(),
	};
	send(&mut app, InputEvent::Preedit { text: "녀".into(), cursor: None }, None);
	assert!(!send(&mut app, key(Key::Enter, false), None), "the IME has it first");
	send(&mut app, InputEvent::Preedit { text: String::new(), cursor: None }, None);
	send(&mut app, InputEvent::Text("녀".into()), None);
	assert!(command(&mut app, EditCommand::InsertNewline), "the handler took it");
	assert_eq!(app.ui.input_value(area), "녀", "no line break typed");
	assert_eq!(app.log, ["input", "enter"]);
	send(&mut app, enter_up.clone(), None);

	app.log.clear();
	send(&mut app, InputEvent::Preedit { text: "가".into(), cursor: None }, None);
	send(&mut app, key(Key::Enter, false), None);
	command(&mut app, EditCommand::InsertNewline);
	assert!(app.log.is_empty(), "a command while it still composes stays the field's");

	app.log.clear();
	send(&mut app, InputEvent::Preedit { text: "다".into(), cursor: None }, None);
	send(&mut app, key(Key::Enter, false), None);
	send(&mut app, InputEvent::Text("다".into()), None);
	send(&mut app, enter_up, None);
	command(&mut app, EditCommand::InsertNewline);
	assert_eq!(app.log, ["input", "input"], "after its release the key is gone");
}

#[test]
fn handlers_tell_a_held_keys_repeats_from_a_press_through_the_ime_too() {
	let (mut app, area) = textarea_app("");
	app.ui
		.on(area, EventKind::KeyDown, |doc: &mut Document, event: &mut Event| {
			push_log(doc, if event.repeat { "repeat" } else { "press" });
			event.prevent();
		});
	let enter = |repeat| InputEvent::KeyDown {
		key: Key::Enter,
		mods: Modifiers::default(),
		repeat,
		physical: Physical::default(),
	};
	send(&mut app, enter(false), None);
	send(&mut app, enter(true), None);
	assert_eq!(app.log, ["press", "repeat"]);
	for (repeat, heard) in [(false, "press"), (true, "repeat")] {
		send(&mut app, InputEvent::Preedit { text: "녀".into(), cursor: None }, None);
		app.log.clear();
		send(&mut app, enter(repeat), None);
		assert!(app.log.is_empty(), "the IME has it first");
		send(&mut app, InputEvent::Preedit { text: String::new(), cursor: None }, None);
		command(&mut app, EditCommand::InsertNewline);
		assert_eq!(app.log, [heard]);
	}
}

/// While a native view has the keyboard, the app's handlers see its chords
/// first: one they prevent stays the app's, any other goes on to the view, ⌘C
/// too (it copies the page's selection, not one left in the document).
#[test]
fn keys_go_on_to_a_focused_page_unless_prevented() {
	let (mut app, first, second) = paragraphs_app();
	send(&mut app, down(2), Some(first));
	send(&mut app, up(), Some(first));
	let body = app.ui.body();
	app.ui
		.on(body, EventKind::KeyDown, |doc: &mut Document, event: &mut Event| {
			if let Some(Key::Char(c)) = event.key {
				push_log(doc, c.to_string());
			}
			if event.key == Some(Key::Char('t')) {
				event.prevent();
			}
		});
	let cmd = |c| InputEvent::KeyDown {
		key:      Key::Char(c),
		mods:     Modifiers { primary: true, ..Modifiers::default() },
		repeat:   false,
		physical: Default::default(),
	};
	/// A page.
	struct Page;
	impl crate::NativeView for Page {
		fn kind(&self) -> &'static str {
			"page"
		}
	}
	app.ui
		.native_slot_or_embed(second, || Box::new(Page))
		.keyboard = true;
	assert!(!send(&mut app, cmd('c'), None), "⌘C goes on to the page");
	assert_eq!(app.ui.input.copied, None, "the document's selection stays uncopied");
	assert!(!send(&mut app, cmd('a'), None), "an unprevented chord goes on to the page");
	assert!(send(&mut app, cmd('t'), None), "a prevented chord stays the app's");
	assert_eq!(app.log, ["c", "a", "t"], "the app's handlers see every chord");

	app.ui.native_slot_mut(second).expect("the slot").keyboard = false;
	assert!(send(&mut app, cmd('c'), None), "a page without keys: ⌘C is the document's");
	assert_eq!(app.ui.input.copied.as_deref(), Some("first"));
}

#[test]
fn focus_visible_follows_keys_and_hides_for_presses() {
	let mut app = app();
	let body = app.ui.body();
	let a = el(&mut app, body, Tag::Button);
	let b = el(&mut app, body, Tag::Div);
	app.ui.set_attr(b, "tabindex", 0);
	let visible = |app: &App, n| state(app, n, ElementState::FOCUS_VISIBLE);
	let chord = |key: Key, meta: bool, ctrl: bool| InputEvent::KeyDown {
		key,
		mods: Modifiers { primary: meta, secondary: ctrl, ..Modifiers::default() },
		repeat: false,
		physical: Default::default(),
	};

	app.ui.focus(b);
	assert!(visible(&app, b), "script focus before any click matches");

	send(&mut app, down(1), Some(a));
	send(&mut app, up(), Some(a));
	assert!(!visible(&app, a), "click focus does not match");
	send(&mut app, chord(Key::Char('c'), true, false), None);
	send(&mut app, chord(Key::Other(Code::ControlLeft), false, true), None);
	assert!(!visible(&app, a), "Command / Control chords do not count");
	let release = InputEvent::KeyUp {
		key:      Key::Char('a'),
		mods:     Modifiers::default(),
		physical: Default::default(),
	};
	send(&mut app, release, None);
	assert!(!visible(&app, a), "key releases do not count");
	send(&mut app, key(Key::Char('a'), false), None);
	assert!(visible(&app, a), "a plain key after the click matches");

	send(&mut app, down(1), Some(a));
	send(&mut app, up(), Some(a));
	assert!(!visible(&app, a), "clicking the focused element hides the ring again");

	send(&mut app, down(1), Some(b));
	send(&mut app, up(), Some(b));
	assert!(!visible(&app, b), "clicking another element resets the key flag");
	app.ui.focus(a);
	assert!(!visible(&app, a), "script focus keeps the last (mouse) focus type");
	send(&mut app, key(Key::Other(Code::ShiftLeft), true), None);
	assert!(visible(&app, a), "a lone Shift press counts");

	send(&mut app, InputEvent::WindowFocus(false), None);
	assert!(!visible(&app, a) && state(&app, a, ElementState::FOCUS), "inactive window: no ring");
	send(&mut app, InputEvent::WindowFocus(true), None);
	assert!(visible(&app, a));

	send(&mut app, key(Key::Tab, false), None);
	assert_eq!(app.ui.focused(), Some(b));
	assert!(visible(&app, b), "Tab focus matches");
}

#[test]
fn a_press_never_rings_what_its_own_handler_focuses() {
	let mut app = app();
	let body = app.ui.body();
	let other = el(&mut app, body, Tag::Button);
	let list = el(&mut app, body, Tag::Div);
	app.ui.set_attr(list, "tabindex", -1);
	let row = el(&mut app, list, Tag::Div);
	app.ui
		.on(list, EventKind::PointerDown, move |doc: &mut Document, ev: &mut Event| {
			doc.focus(list);
			ev.prevent();
		});
	let visible = |app: &App, n| state(app, n, ElementState::FOCUS_VISIBLE);

	send(&mut app, key(Key::Tab, false), None);
	assert!(visible(&app, other), "Tab focus matches");

	send(&mut app, down(1), Some(row));
	send(&mut app, up(), Some(row));
	assert_eq!(app.ui.focused(), Some(list));
	assert!(!visible(&app, list), "a prevented press whose handler focuses shows no ring");
	send(&mut app, key(Key::Char('j'), false), None);
	assert!(visible(&app, list), "the next key shows it");
	send(&mut app, down(1), Some(row));
	send(&mut app, up(), Some(row));
	assert!(!visible(&app, list), "a press inside the focused list hides it again");
}

#[test]
fn a_press_keeping_focus_leaves_it_where_a_handler_put_it() {
	let mut app = app();
	let body = app.ui.body();
	let pane = el(&mut app, body, Tag::Div);
	let input = el(&mut app, pane, Tag::Textarea);
	let content = el(&mut app, pane, Tag::Div);
	let button = el(&mut app, content, Tag::Button);
	app.ui
		.on(pane, EventKind::PointerDown, move |doc: &mut Document, ev: &mut Event| {
			doc.focus(input);
			if ev.mods.shift {
				ev.keep_focus();
			}
		});
	let press = |app: &mut App, hit, keep: bool| {
		let mods = Modifiers { shift: keep, ..Modifiers::default() };
		send(
			app,
			InputEvent::PointerDown {
				x: 1.0,
				y: 1.0,
				button: PointerButton::Primary,
				clicks: 1,
				pointer: Pointer::MOUSE,
				mods,
			},
			Some(hit),
		);
		send(app, up(), Some(hit));
	};

	press(&mut app, content, false);
	assert_eq!(app.ui.focused(), None, "the default blurs on unfocusable content");
	press(&mut app, content, true);
	assert_eq!(app.ui.focused(), Some(input));
	press(&mut app, button, true);
	assert_eq!(app.ui.focused(), Some(input), "a focusable target does not take it either");
	press(&mut app, button, false);
	assert_eq!(app.ui.focused(), Some(button));
}

/// Mounts a light-dismiss popup under `parent` toggled by `invoker`; its
/// dismissal logs `dismiss NAME` and removes it.
fn popup(app: &mut App, parent: NodeId, invoker: Option<NodeId>, name: &'static str) -> NodeId {
	use crate::top_layer::{InputTrap, LayerTier};
	let pop = el(app, parent, Tag::Div);
	app.ui
		.show_top_layer(pop, LayerTier::Popover, InputTrap::None);
	app.ui.set_layer_light_dismiss(pop, invoker);
	app.ui.on_layer_dismiss(pop, move |doc: &mut Document| {
		push_log(doc, format!("dismiss {name}"));
		doc.remove(pop);
	});
	pop
}

#[test]
fn a_press_outside_dismisses_a_popup_before_any_handler_can_keep_it() {
	let mut app = app();
	let body = app.ui.body();
	let canvas = el(&mut app, body, Tag::Div);
	let button = el(&mut app, body, Tag::Button);
	// A drawing surface keeps every press to itself.
	app.ui
		.on(canvas, EventKind::PointerDown, |doc: &mut Document, ev: &mut Event| {
			ev.prevent();
			ev.stop();
			ev.keep_focus();
			push_log(doc, "canvas down");
		});
	let menu = popup(&mut app, body, Some(button), "menu");
	let item = el(&mut app, menu, Tag::Button);

	send(&mut app, down(1), Some(item));
	send(&mut app, down(1), Some(button));
	assert!(app.ui.contains(menu), "presses inside it or on its invoker keep it");
	assert!(app.log.is_empty());
	let secondary = InputEvent::PointerDown {
		x:       1.0,
		y:       1.0,
		button:  PointerButton::Secondary,
		clicks:  1,
		pointer: Pointer::MOUSE,
		mods:    Modifiers::default(),
	};
	send(&mut app, secondary, Some(canvas));
	assert_eq!(app.log, ["dismiss menu", "canvas down"], "the press still reaches the canvas");
	assert!(!app.ui.contains(menu));
}

#[test]
fn a_menu_with_a_submenu_can_rearm_for_the_next_outside_press() {
	use crate::top_layer::{InputTrap, LayerTier};
	let mut app = app();
	let body = app.ui.body();
	let menu = el(&mut app, body, Tag::Div);
	let submenu = el(&mut app, menu, Tag::Div);
	app.ui
		.show_top_layer(menu, LayerTier::Menu, InputTrap::None);
	app.ui.set_layer_light_dismiss(menu, None);
	app.ui
		.show_top_layer(submenu, LayerTier::Menu, InputTrap::None);
	let log = app.log.clone();
	app.ui.on_layer_dismiss(menu, move |doc| {
		log.push("dismiss");
		if log.len() == 1 {
			doc.set_layer_light_dismiss(menu, None);
		} else {
			doc.remove(menu);
		}
	});
	send(&mut app, down(1), Some(body));
	assert_eq!(app.log, ["dismiss"]);
	send(&mut app, down(1), Some(body));
	assert!(!app.ui.contains(menu));
}

#[test]
fn input_inside_a_lower_popup_dismisses_only_those_above_it() {
	let mut app = app();
	let body = app.ui.body();
	let outside = el(&mut app, body, Tag::Div);
	let panel = popup(&mut app, body, None, "panel");
	let select = el(&mut app, panel, Tag::Button);
	let options = popup(&mut app, body, Some(select), "options");
	let option = el(&mut app, options, Tag::Div);

	send(&mut app, down(1), Some(option));
	assert!(app.log.is_empty(), "a press in the top popup keeps the one below too");
	send(&mut app, down(1), Some(panel));
	assert_eq!(app.log, ["dismiss options"]);
	assert!(app.ui.contains(panel));

	let options = popup(&mut app, body, Some(select), "options");
	app.log.clear();
	send(&mut app, down(1), Some(outside));
	assert_eq!(app.log, ["dismiss options", "dismiss panel"], "topmost first");
	assert!(!app.ui.contains(options));
	send(&mut app, down(1), None);
	assert_eq!(app.log.len(), 2, "a dismissed popup is no longer registered");
}

#[test]
fn only_the_start_of_a_scroll_or_pinch_outside_dismisses() {
	use ScrollPhase::{Began, Canceled, Changed, None as Unphased};
	let mut app = app();
	let body = app.ui.body();
	let outside = el(&mut app, body, Tag::Div);
	let pinch = |phase| InputEvent::Magnify { x: 1.0, y: 1.0, scale: 1.1, phase };
	// Each case: the events before the popup opens, then the one after it.
	for (before, event, dismisses) in [
		(vec![pad(0.0, 4.0, Began, Unphased)], pad(0.0, 4.0, Changed, Unphased), false),
		(vec![], pad(0.0, 4.0, Unphased, Began), false),
		(vec![], pinch(Changed), false),
		(vec![], pad(0.0, 4.0, Began, Unphased), true),
		(vec![], wheel(40.0, Unphased, Unphased), true),
		(vec![], pinch(Began), true),
		// Fingers resting on the trackpad (AppKit's `MayBegin`), as a
		// two-finger press that opened a context menu sends them, are no
		// scroll; their first move is its start.
		(vec![], pad(0.0, 0.0, Began, Unphased), false),
		(vec![], pad(0.0, 0.0, Canceled, Unphased), false),
		(vec![pad(0.0, 0.0, Began, Unphased)], pad(0.0, 4.0, Changed, Unphased), true),
	] {
		for e in before {
			send(&mut app, e, Some(outside));
		}
		let menu = popup(&mut app, body, None, "menu");
		send(&mut app, event.clone(), Some(outside));
		assert_eq!(app.ui.contains(menu), !dismisses, "{event:?}");
		app.ui.remove(menu);
		send(&mut app, pad(0.0, 0.0, Canceled, Unphased), Some(outside));
	}
}

#[test]
fn tab_moves_focus_in_tree_order() {
	let mut app = app();
	let body = app.ui.body();
	let a = el(&mut app, body, Tag::Button);
	let wrap = el(&mut app, body, Tag::Div);
	let b = el(&mut app, wrap, Tag::Input);
	let skipped = el(&mut app, body, Tag::Div);
	app.ui.set_attr(skipped, "tabindex", -1);
	let d = el(&mut app, body, Tag::Span);
	app.ui.set_attr(d, "tabindex", AttrValue::from("0"));
	app.ui.set_input_value(b, "xyz");
	log(&mut app, a, EventKind::Blur, "blur a");
	log(&mut app, b, EventKind::Focus, "focus b");

	assert!(send(&mut app, key(Key::Tab, false), None));
	assert_eq!(app.ui.focused(), Some(a));
	assert!(state(&app, a, ElementState::FOCUS_VISIBLE));
	send(&mut app, key(Key::Tab, false), None);
	assert_eq!(app.ui.focused(), Some(b));
	assert_eq!(app.log, ["blur a", "focus b"]);
	assert_eq!(caret(&app, b), (0, 3), "tabbing into a field selects its text");
	assert!(
		state(&app, wrap, ElementState::FOCUS_WITHIN)
			&& state(&app, body, ElementState::FOCUS_WITHIN)
	);
	assert!(!state(&app, a, ElementState::FOCUS));
	send(&mut app, key(Key::Tab, false), None);
	assert_eq!(app.ui.focused(), Some(d));
	assert!(!state(&app, wrap, ElementState::FOCUS_WITHIN));
	send(&mut app, key(Key::Tab, false), None);
	assert_eq!(app.ui.focused(), Some(a), "wraps around");
	send(&mut app, key(Key::Tab, true), None);
	assert_eq!(app.ui.focused(), Some(d));

	app.ui.focus(skipped);
	send(&mut app, key(Key::Tab, false), None);
	assert_eq!(app.ui.focused(), Some(d), "Tab from an element Tab skips goes on from it");
	app.ui.focus(skipped);
	send(&mut app, key(Key::Tab, true), None);
	assert_eq!(app.ui.focused(), Some(b), "and ⇧Tab back from it");
}

/// A focused, laid-out `<textarea>` with declarations `css` (monospace UA
/// font, no padding or border), logging its Input events. Without a
/// platform monospace font (the portable backend resolves the generics
/// through aliases) `monospace` is the Ioskeley Mono fixture, so widths
/// stay fixed-pitch everywhere.
fn textarea_app(css: &str) -> (App, NodeId) {
	let mut app = app();
	let fixtures = std::path::Path::new("../text/tests/fixtures");
	app.ui
		.fonts
		.add_face(
			"Ioskeley Mono Term",
			&fixtures.join("IoskeleyMonoTerm-Regular.ttf"),
			(400.0, 400.0),
			false,
		)
		.expect("the fixture face");
	app.ui
		.fonts
		.alias(crate::text::Family::Named("monospace".to_owned()), "Ioskeley Mono Term");
	let sheet = format!("html,body{{margin:0}}textarea{{padding:0;border:0;{css}}}");
	let errors = app.ui.add_sheet("textarea.css", &sheet);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let area = el(&mut app, body, Tag::Textarea);
	log(&mut app, area, EventKind::Input, "input");
	app.ui.focus(area);
	app.ui.update(0.0);
	(app, area)
}

/// Index of the visual line textarea `area`'s caret is on.
fn caret_line(app: &App, area: NodeId) -> usize {
	let n = app.ui.node(area);
	let para = &n.layout.inline.as_ref().expect("laid out").paragraph;
	let (_, y, _) = para.caret(0, n.input.field().caret);
	para
		.lines
		.iter()
		.position(|l| l.y == y)
		.expect("caret on a line")
}

#[test]
fn textarea_enter_inserts_line_breaks_and_tab_leaves() {
	let (mut app, area) = textarea_app("");
	let body = app.ui.body();
	let next = el(&mut app, body, Tag::Button);
	send(&mut app, InputEvent::Text("ab".into()), None);
	app.log.clear();
	assert!(send(&mut app, key(Key::Enter, false), None), "Enter is consumed");
	assert_eq!(app.ui.input_value(area), "ab\n");
	assert_eq!(app.log, ["input"]);
	assert!(command(&mut app, EditCommand::InsertNewline));
	assert_eq!(app.ui.input_value(area), "ab\n\n");
	assert_eq!(caret(&app, area), (4, 4));

	send(&mut app, InputEvent::Preedit { text: "ni".into(), cursor: None }, None);
	assert!(!send(&mut app, key(Key::Enter, false), None), "Enter commits the composition");
	send(&mut app, InputEvent::Preedit { text: String::new(), cursor: None }, None);
	assert_eq!(app.ui.input_value(area), "ab\n\n");

	send(&mut app, InputEvent::Paste("x\r\ny\rz".into()), None);
	assert_eq!(app.ui.input_value(area), "ab\n\nx\ny\nz", "paste keeps (normalized) line breaks");
	command(&mut app, EditCommand::Undo);
	assert_eq!(app.ui.input_value(area), "ab\n\n");

	assert!(!command(&mut app, EditCommand::InsertTab));
	send(&mut app, key(Key::Tab, false), None);
	assert_eq!(app.ui.focused(), Some(next), "Tab moves focus");
	assert_eq!(app.ui.input_value(area), "ab\n\n");
}

#[test]
fn textarea_set_value_normalizes_and_fires_nothing() {
	let (mut app, area) = textarea_app("");
	app.ui.set_input_value(area, "one\r\ntwo");
	assert_eq!(app.ui.input_value(area), "one\ntwo");
	assert_eq!(caret(&app, area), (7, 7));
	app.ui.update(16.0);
	assert!(app.log.is_empty(), "script values fire no Input");
	assert_eq!(caret_line(&app, area), 1, "the caret follows the value onto its second line");
}

#[test]
fn textarea_deletes_within_the_current_line_at_zero_line_height() {
	let (mut app, area) = textarea_app("width:300px;height:100px;line-height:0");
	app.ui.set_input_value(area, "abc\ndef");
	app.ui.update(16.0);
	command(&mut app, EditCommand::MoveDocStart { extend: false });
	command(&mut app, EditCommand::DeleteToLineStart);
	assert_eq!(app.ui.input_value(area), "abc\ndef");
	command(&mut app, EditCommand::DeleteToLineEnd);
	assert_eq!(app.ui.input_value(area), "\ndef");
}

#[test]
fn textarea_up_down_follow_explicit_lines_and_keep_the_goal_x() {
	let (mut app, area) = textarea_app("width:300px");
	app.ui.set_input_value(area, "abc\na\nabd");
	app.ui.update(16.0);
	command(&mut app, EditCommand::MoveDocStart { extend: false });
	command(&mut app, EditCommand::MoveRight { extend: false });
	command(&mut app, EditCommand::MoveRight { extend: false });
	assert_eq!(caret(&app, area), (2, 2));
	command(&mut app, EditCommand::MoveDown { extend: false });
	assert_eq!(caret(&app, area), (5, 5), "clamped to the short line's end");
	command(&mut app, EditCommand::MoveDown { extend: true });
	assert_eq!(caret(&app, area), (5, 8), "the goal x survives the short line; Shift extends");
	command(&mut app, EditCommand::MoveDown { extend: false });
	assert_eq!(caret(&app, area), (9, 9), "Down on the last line goes to the end");
	command(&mut app, EditCommand::MoveUp { extend: false });
	assert_eq!(caret_line(&app, area), 1);
	command(&mut app, EditCommand::MoveUp { extend: false });
	command(&mut app, EditCommand::MoveUp { extend: false });
	assert_eq!(caret(&app, area), (0, 0), "Up on the first line goes to the start");
	command(&mut app, EditCommand::MoveLineEnd { extend: false });
	assert_eq!(caret(&app, area), (3, 3), "End stops at the line break");
}

#[test]
fn field_metrics_count_soft_wraps_without_a_frame() {
	// Each 4-letter word fits the 50px content box alone, two do not.
	let (mut app, area) = textarea_app("width:50px;line-height:20px");
	let lines = |app: &mut App| app.ui.field_metrics(area).expect("a text field").lines;
	assert_eq!(lines(&mut app), 1, "empty shows one line");
	assert_eq!(app.ui.field_metrics(area).map(|m| m.line_height), Some(20.0));
	app.ui.set_input_value(area, "aaaa bbbb cccc");
	assert_eq!(lines(&mut app), 3, "wrapped before the next update");
	app.ui.set_input_value(area, "aaaa\n\nbbbb cccc\n");
	assert_eq!(lines(&mut app), 5, "breaks, wraps and the empty last line");
	let body = app.ui.body();
	assert_eq!(app.ui.field_metrics(body), None, "no text field");
}

#[test]
fn textarea_moves_by_soft_wrapped_lines() {
	// Each 4-letter word fits the 50px content box alone, two do not.
	let (mut app, area) = textarea_app("width:50px");
	app.ui.set_input_value(area, "aaaa bbbb cccc");
	app.ui.update(16.0);
	let lines = app
		.ui
		.node(area)
		.layout
		.inline
		.as_ref()
		.unwrap()
		.paragraph
		.lines
		.len();
	assert_eq!(lines, 3, "the value wraps at the content width");
	assert_eq!(caret_line(&app, area), 2);
	command(&mut app, EditCommand::MoveUp { extend: false });
	assert_eq!(caret(&app, area), (9, 9), "end of the middle line, before its hanging space");
	assert_eq!(caret_line(&app, area), 1);
	command(&mut app, EditCommand::MoveLineStart { extend: true });
	assert_eq!(caret(&app, area), (9, 5), "Home goes to the visual line start");
	command(&mut app, EditCommand::MoveUp { extend: false });
	assert_eq!(caret(&app, area), (0, 0));
	command(&mut app, EditCommand::MoveRight { extend: false });
	command(&mut app, EditCommand::MoveDown { extend: false });
	assert_eq!(caret(&app, area), (6, 6));
	command(&mut app, EditCommand::MoveLineEnd { extend: false });
	assert_eq!(caret(&app, area), (9, 9));
	assert_eq!(caret_line(&app, area), 1);
	command(&mut app, EditCommand::DeleteToLineStart);
	assert_eq!(app.ui.input_value(area), "aaaa  cccc");
}

#[test]
fn rtl_textarea_moves_the_caret_visually() {
	let (mut app, area) = textarea_app("width:300px");
	app.ui.set_attr(area, "dir", "rtl");
	// Hebrew alef 0..2, bet 2..4, a space, then "ab" 5..7: on screen
	// "ab", the space, bet, alef from the left.
	app.ui.set_input_value(area, "אב ab");
	app.ui.update(16.0);
	let para = &app
		.ui
		.node(area)
		.layout
		.inline
		.as_ref()
		.expect("laid out")
		.paragraph;
	assert!(para.is_bidi() && para.is_rtl(), "dir=rtl lays the value out right to left");
	assert!(para.caret(0, 0).0 > para.caret(0, 2).0, "the value starts on the right");
	assert!(para.caret(0, 0).0 > 200.0, "text-align: start is the right edge in a 300px box");
	command(&mut app, EditCommand::MoveDocStart { extend: false });
	let mut seen = Vec::new();
	for _ in 0..6 {
		command(&mut app, EditCommand::MoveLeft { extend: false });
		seen.push(caret(&app, area).1);
	}
	// Left walks the screen leftwards: through the Hebrew in reading order,
	// then the Latin word from its end; it stops at the left end.
	assert_eq!(seen, [2, 4, 7, 6, 5, 5]);
	command(&mut app, EditCommand::MoveRight { extend: true });
	assert_eq!(caret(&app, area), (5, 6), "Shift extends visually");
	command(&mut app, EditCommand::MoveLineStart { extend: false });
	assert_eq!(caret(&app, area), (0, 0), "Home goes to the logical start (the right)");
	command(&mut app, EditCommand::MoveLineEnd { extend: false });
	assert_eq!(caret(&app, area), (7, 7));
}

/// The glyphs (font, glyph id) laid-out text field `node` shows.
fn field_glyphs(app: &App, node: NodeId) -> Vec<(u32, u16)> {
	let para = &app
		.ui
		.node(node)
		.layout
		.inline
		.as_ref()
		.expect("laid out")
		.paragraph;
	para
		.lines
		.iter()
		.flat_map(|line| &line.runs)
		.flat_map(|run| run.glyphs.iter().map(|g| (run.font, g.glyph)))
		.collect()
}

/// The caret x of laid-out text field `node` at byte `at` of its shown text.
fn caret_x(app: &App, node: NodeId, at: usize) -> f32 {
	let para = &app
		.ui
		.node(node)
		.layout
		.inline
		.as_ref()
		.expect("laid out")
		.paragraph;
	para.caret(0, at).0
}

/// A password field lays out and paints one mask per character, never its
/// value, and measures the value's offsets on the masks: its caret, a press
/// placing the caret, and the same with a composition shown.
#[expect(clippy::literal_string_with_formatting_args, reason = "CSS braces, not format arguments")]
#[test]
fn a_password_field_shows_a_mask_per_character() {
	let mut app = app();
	let css = "html,body{margin:0}input{display:block;padding:0;border:0;width:300px}";
	let errors = app.ui.add_sheet("fields.css", css);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let masks = el(&mut app, body, Tag::Input);
	app.ui.set_input_value(masks, "••••••");
	let password = el(&mut app, body, Tag::Input);
	app.ui.set_attr(password, "type", "password");
	app.ui.focus(password);
	// Characters of 1, 3 (e and a combining acute), 4 and 1 bytes.
	let bounds = [0, 1, 4, 8, 9];
	send(&mut app, InputEvent::Text("ae\u{301}👍z".into()), None);
	app.ui.update(16.0);
	let mask = field_glyphs(&app, masks)[0];
	assert_eq!(field_glyphs(&app, password), [mask; 4], "four masks, none of the value");
	let mask_x = |app: &App, k: usize| caret_x(app, masks, k * '•'.len_utf8());
	assert_eq!(caret(&app, password), (9, 9));
	assert_eq!(caret_x(&app, password, 9), mask_x(&app, 4), "the caret after four masks");
	for (k, &at) in bounds.iter().enumerate() {
		assert_eq!(caret_x(&app, password, at), mask_x(&app, k), "boundary {k}");
	}

	let r = app.ui.rect_now(password).raw();
	let origin = app
		.ui
		.node(password)
		.layout
		.inline
		.as_ref()
		.expect("laid out")
		.origin;
	let y = r.y + r.h * 0.5;
	for (k, &at) in bounds[..4].iter().enumerate() {
		// A quarter into mask k: nearest its leading edge.
		let x = r.x + origin[0] + mask_x(&app, k) * 0.75 + mask_x(&app, k + 1) * 0.25;
		send_real(&mut app, InputEvent::PointerDown {
			x,
			y,
			button: PointerButton::Primary,
			clicks: 1,
			pointer: Pointer::MOUSE,
			mods: Modifiers::default(),
		});
		send_real(&mut app, InputEvent::PointerUp {
			x,
			y,
			button: PointerButton::Primary,
			pointer: Pointer::MOUSE,
			mods: Modifiers::default(),
		});
		assert_eq!(caret(&app, password), (at, at), "a press on mask {k}");
	}

	// Composing "xy" after the accented e shows "ae\u{301}", "xy", "👍z".
	app.ui.select_input_range(password, 3, 3);
	send(&mut app, InputEvent::Preedit { text: "xy".into(), cursor: None }, None);
	app.ui.update(32.0);
	assert_eq!(field_glyphs(&app, password), [mask; 6], "the preedit masked too");
	let shown = [0, 1, 4, 5, 6, 10, 11];
	for (k, &at) in shown.iter().enumerate() {
		assert_eq!(caret_x(&app, password, at), mask_x(&app, k), "shown boundary {k}");
	}
	let para = &app
		.ui
		.node(password)
		.layout
		.inline
		.as_ref()
		.expect("laid out")
		.paragraph;
	let line_y = para.lines[0].y + para.lines[0].height * 0.5;
	for (k, &at) in shown[..6].iter().enumerate() {
		let x = mask_x(&app, k) * 0.75 + mask_x(&app, k + 1) * 0.25;
		assert_eq!(para.hit(x, line_y).1, at, "a hit on shown mask {k}");
	}

	// Shown as text and hidden again (a reveal toggle), with no edit between.
	send(&mut app, InputEvent::Preedit { text: String::new(), cursor: None }, None);
	app.ui.set_attr(password, "type", "text");
	app.ui.update(48.0);
	assert!(!field_glyphs(&app, password).contains(&mask), "a text field shows its value");
	app.ui.set_attr(password, "type", "password");
	app.ui.update(64.0);
	assert_eq!(field_glyphs(&app, password), [mask; 4]);
}

#[test]
fn overwrite_mode_types_over_graphemes_up_to_the_line_break() {
	/// Overwrite mode, as an editor's Insert key toggles it.
	struct Overwrite;
	impl super::FieldBehavior for Overwrite {
		fn overwrite(&self) -> bool {
			true
		}
	}
	let (mut app, area) = textarea_app("");
	app.ui.set_input_value(area, "abc\ndef");
	app.ui.set_field_behavior(area, Some(Box::new(Overwrite)));
	app.ui.select_input_range(area, 1, 1);
	send(&mut app, InputEvent::Text("X".into()), None);
	assert_eq!(app.ui.input_value(area), "aXc\ndef");
	send(&mut app, InputEvent::Text("YZ".into()), None);
	assert_eq!(app.ui.input_value(area), "aXYZ\ndef", "a line break is never typed over");
	send(&mut app, InputEvent::Paste("p".into()), None);
	assert_eq!(app.ui.input_value(area), "aXYZp\ndef", "a paste inserts");

	app.ui.set_input_value(area, "e\u{301}f");
	app.ui.select_input_range(area, 0, 0);
	send(&mut app, InputEvent::Text("x".into()), None);
	assert_eq!(app.ui.input_value(area), "xf", "a grapheme cluster goes whole");
	app.ui.set_field_behavior(area, None);
	send(&mut app, InputEvent::Text("y".into()), None);
	assert_eq!(app.ui.input_value(area), "xyf", "insertion again");
}

#[test]
fn a_behaviors_bold_text_lays_out_heavier_in_the_values_offsets() {
	/// Bold bytes, undone with the edits.
	struct Heavy(Vec<std::ops::Range<usize>>);
	impl super::FieldBehavior for Heavy {
		fn bold(&self) -> &[std::ops::Range<usize>] {
			&self.0
		}

		fn save(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
			Some(Box::new(self.0.clone()))
		}

		fn restore(&mut self, saved: Option<Box<dyn std::any::Any + Send + Sync>>) {
			self.0 = *saved.expect("saved").downcast().expect("ranges");
		}
	}
	let (mut app, area) = textarea_app("font-family:Geist;width:600px");
	app.ui
		.fonts
		.add_face(
			"Geist",
			std::path::Path::new("../text/tests/fixtures/GeistVariable.ttf"),
			(100.0, 900.0),
			false,
		)
		.expect("the fixture face");
	let x = |app: &App, at: usize| {
		let inline = app.ui.node(area).layout.inline.as_ref().expect("laid out");
		inline.paragraph.caret(0, at).0
	};
	app.ui.set_input_value(area, "one mmm two");
	app.ui
		.set_field_behavior(area, Some(Box::new(Heavy(Vec::new()))));
	app.ui.update(16.0);
	let plain = [4, 7, 11].map(|at| x(&app, at));
	assert!(
		app.ui
			.edit_field_behavior(area, |heavy: &mut Heavy| heavy.0.push(4..7))
	);
	app.ui.update(32.0);
	let bold = [4, 7, 11].map(|at| x(&app, at));
	assert!((bold[0] - plain[0]).abs() < 0.1, "what is before stays: {plain:?} {bold:?}");
	assert!(bold[1] > plain[1] + 0.5 && bold[2] > plain[2] + 0.5, "{plain:?} {bold:?}");
	let inline = app.ui.node(area).layout.inline.as_ref().expect("laid out");
	let line = &inline.paragraph.lines[0];
	let hit = inline.paragraph.hit(bold[2], line.y + line.height * 0.5);
	assert_eq!(hit, (0, 11), "a hit after the bold text answers in the value");

	// A composition at its end is bold with it, and moves what follows.
	app.ui.select_input_range(area, 7, 7);
	send(&mut app, InputEvent::Preedit { text: "mm".into(), cursor: None }, None);
	app.ui.update(48.0);
	let shown = [7, 9].map(|at| x(&app, at));
	let em = (bold[1] - bold[0]) / 3.0;
	assert!((shown[1] - shown[0] - 2.0 * em).abs() < 0.2, "{shown:?}, an m is {em}");
	send(&mut app, InputEvent::Preedit { text: String::new(), cursor: None }, None);

	command(&mut app, EditCommand::Undo);
	app.ui.update(64.0);
	assert_eq!([4, 7, 11].map(|at| x(&app, at)), plain, "undo takes the bold back");
	assert_eq!(app.ui.input_value(area), "one mmm two");
}

#[test]
fn controlled_field_echo_preserves_composition_undo_and_selection() {
	let (mut app, area) = textarea_app("");
	app.ui.sync_input_value(area, Some("draft"), "ab");
	app.ui.update(1.0);
	let lines = app.ui.field_lines_key(area);
	let (value, selection) = app.ui.field_generations(area);
	app.ui.select_input_range(area, 1, 1);
	let (moved_value, moved_selection) = app.ui.field_generations(area);
	assert_eq!(value, moved_value);
	assert_ne!(selection, moved_selection);
	assert_eq!(lines, app.ui.field_lines_key(area), "only the insertion point moved");
	send(&mut app, InputEvent::Text("é".into()), None);
	app.ui.sync_input_value(area, Some("draft"), "ab");
	assert_eq!(app.ui.input_value(area), "aéb", "a stale render doesn't overwrite the user's edit");
	send(&mut app, InputEvent::Preedit { text: "ni".into(), cursor: None }, None);
	app.ui.sync_input_value(area, Some("draft"), "aéb");
	let f = app.ui.node(area).input.field();
	assert_eq!(f.caret, 3);
	assert_eq!(f.preedit.as_ref().map(|p| p.text.as_str()), Some("ni"));
	send(&mut app, InputEvent::Preedit { text: String::new(), cursor: None }, None);
	command(&mut app, EditCommand::Undo);
	assert_eq!(app.ui.input_value(area), "ab");
	app.ui.sync_input_value(area, Some("draft"), "!ab");
	assert_eq!(app.ui.node(area).input().caret(), 2, "model prefix insertion maps the caret");
}

#[test]
fn rekeying_a_focused_field_rejects_old_spans_and_undo() {
	let (mut app, area) = textarea_app("");
	app.ui.sync_input_value(area, Some("one"), "日本");
	app.ui.insert_input_text(area, "語");
	let old = app.ui.field_span(area, 0..3).unwrap();
	assert!(app.ui.field_span(area, 0..2).is_none());
	send(&mut app, InputEvent::Preedit { text: "ni".into(), cursor: None }, None);
	app.ui.sync_input_value(area, Some("two"), "日本語");
	assert_eq!(app.ui.focused(), Some(area));
	assert!(app.ui.node(area).input.field().preedit.is_none());
	assert!(!app.ui.replace_field_span(area, old, "x"), "prior identity even with identical bytes");
	command(&mut app, EditCommand::Undo);
	assert_eq!(app.ui.input_value(area), "日本語");
}

#[test]
fn viewport_resize_follows_an_active_caret_but_not_a_scrolled_draft() {
	let (mut app, area) = textarea_app("height:50vh;line-height:20px");
	app.ui.set_viewport(320.0, 180.0, 1.0);
	app.ui.set_input_value(area, &"a\n".repeat(16));
	app.ui.update(1.0);
	let old = scroll_top(&app, area);
	app.ui.set_viewport(320.0, 100.0, 1.0);
	app.ui.update(2.0);
	assert!(scroll_top(&app, area) > old, "keyboard resize while following");
	app.ui.set_scroll(area, 0.0, 20.0);
	app.ui.set_viewport(320.0, 80.0, 1.0);
	app.ui.update(3.0);
	assert_eq!(scroll_top(&app, area), 20.0, "keyboard resize after scrolling the draft");
}

#[test]
fn nonfinite_scroll_ingress_preserves_axes_or_normalizes_cssom() {
	let (mut doc, [outer, ..], _) = nested_doc("");
	doc.set_scroll(outer, 35.0, 45.0);
	doc.set_scroll(outer, f32::NAN, 55.0);
	doc.set_scroll(outer, 65.0, f32::INFINITY);
	assert_eq!(doc.node(outer).scroll, gfx::Vec2::new(65.0, 55.0));
	doc.scroll_to(outer, f32::NEG_INFINITY, f32::NAN, ScrollBehavior::Instant);
	assert_eq!(doc.node(outer).scroll, gfx::Vec2::ZERO);
}

#[test]
fn textarea_scrolls_to_keep_the_caret_visible() {
	let (mut app, area) = textarea_app("");
	app.ui.host.prefs.smooth_scroll = false;
	let height = app.ui.client_size(area).h;
	assert!(height > 0.0, "two lines tall by default");
	for line in ["1", "2", "3", "4", "5"] {
		send(&mut app, InputEvent::Text(line.into()), None);
		send(&mut app, key(Key::Enter, false), None);
	}
	let bottom = scroll_top(&app, area);
	assert!(bottom > 0.0, "typing past the bottom scrolls");
	assert_eq!(bottom, app.ui.max_scroll(area)[1], "the caret's last line is in view");
	let caret = app.ui.input.caret.expect("caret published");
	let (y, h) = (caret.y, caret.h);
	assert!(y >= 0.0 && y + h <= height + 0.01, "the IME caret rect follows the line: {y} {h}");

	command(&mut app, EditCommand::MoveDocStart { extend: false });
	assert_eq!(scroll_top(&app, area), 0.0);

	let hit = Some(area);
	send(&mut app, wheel(40.0, ScrollPhase::None, ScrollPhase::None), hit);
	let scrolled = scroll_top(&app, area);
	assert!(scrolled > 0.0, "the wheel scrolls an overflowing textarea");
	app.ui.update(32.0);
	assert_eq!(scroll_top(&app, area), scrolled, "the caret does not pull the view back");

	app.ui.set_input_value(area, "x");
	app.ui.update(48.0);
	assert_eq!(scroll_top(&app, area), 0.0, "shrinking content clamps the offset");
}

/// A document with `css` laid out: `.outer` (100px square, `overflow:
/// auto`, 200px to scroll on x and 100px on y) holding `.inner` (50px tall,
/// `overflow-y: auto`, 50px to scroll) holding `.deep`, then a wide, tall
/// `.after`. Returns it, `[outer, inner, deep]` and the wheel path from
/// `deep` outward.
fn nested_doc(css: &str) -> (Document, [NodeId; 3], Vec<NodeId>) {
	let mut doc = Document::new();
	let sheet = format!(
		"html,body{{margin:0}}.outer{{width:100px;height:100px;overflow:auto}}.inner{{height:50px;\
		 overflow-y:auto}}.deep{{height:100px}}.after{{width:300px;height:150px}}{css}"
	);
	let errors = doc.add_sheet("nested.css", &sheet);
	assert!(errors.is_empty(), "{errors:?}");
	let body = doc.body();
	let [outer, inner, deep, after] = [Tag::Div; 4].map(|tag| doc.create(tag));
	for (node, class) in [(outer, "outer"), (inner, "inner"), (deep, "deep"), (after, "after")] {
		doc.add_class(node, class);
	}
	doc.append(body, outer);
	doc.append(outer, inner);
	doc.append(inner, deep);
	doc.append(outer, after);
	doc.update(0.0);
	let path = doc.inclusive_ancestors(deep).collect();
	(doc, [outer, inner, deep], path)
}

#[test]
fn wheel_scroll_clamps_and_chains_unless_contained() {
	let (mut doc, [outer, inner, _], path) = nested_doc("");
	assert_eq!(
		(doc.max_scroll(outer), doc.max_scroll(inner)),
		(gfx::Vec2::new(200.0, 100.0), gfx::Vec2::new(0.0, 50.0))
	);
	doc.set_scroll(inner, 0.0, 40.0);
	doc.input.pending.clear();
	assert_eq!(
		apply(&mut doc, &path, gfx::Vec2::new(0.0, 30.0)),
		(Some(inner), gfx::Vec2::new(0.0, 0.0))
	);
	assert_eq!(doc.node(inner).scroll, gfx::Vec2::new(0.0, 50.0));
	assert_eq!(doc.node(outer).scroll, gfx::Vec2::new(0.0, 20.0), "the rest chains outward");
	let scrolled: Vec<_> = doc
		.input
		.pending
		.iter()
		.map(|e| (e.kind, e.target))
		.collect();
	assert_eq!(scrolled, [(EventKind::Scroll, inner), (EventKind::Scroll, outer)]);
	assert_eq!(
		apply(&mut doc, &path, gfx::Vec2::new(0.0, 500.0)),
		(Some(outer), gfx::Vec2::new(0.0, 420.0)),
		"what no box took is left"
	);
	assert_eq!(doc.node(outer).scroll, gfx::Vec2::new(0.0, 100.0), "clamped to the extent");
	apply(&mut doc, &path, gfx::Vec2::new(0.0, -1000.0));
	assert_eq!(
		(doc.node(inner).scroll, doc.node(outer).scroll),
		(gfx::Vec2::new(0.0, 0.0), gfx::Vec2::new(0.0, 0.0))
	);

	let (mut doc, [outer, inner, _], path) = nested_doc(".inner{overscroll-behavior:contain}");
	assert_eq!(
		apply(&mut doc, &path, gfx::Vec2::new(0.0, -10.0)),
		(None, gfx::Vec2::ZERO),
		"contain stops chaining at the edge"
	);
	assert_eq!(
		apply(&mut doc, &path, gfx::Vec2::new(0.0, 80.0)),
		(Some(inner), gfx::Vec2::new(0.0, 0.0))
	);
	assert_eq!(
		(doc.node(inner).scroll, doc.node(outer).scroll),
		(gfx::Vec2::new(0.0, 50.0), gfx::Vec2::new(0.0, 0.0))
	);
}

/// `overscroll-behavior` per axis, and the boxes it applies to, as Chrome 157
/// chains wheel scrolls (`tests/fixtures/chrome/overscroll-chaining.html`,
/// pairs named in the messages).
#[test]
fn overscroll_behavior_stops_chaining_per_axis_at_every_scroll_container() {
	// `x-contain-x-wheel`: x stops, y chains on.
	let (mut doc, [outer, inner, _], path) = nested_doc(".inner{overscroll-behavior-x:contain}");
	assert_eq!(
		apply(&mut doc, &path, gfx::Vec2::new(0.0, 80.0)),
		(Some(inner), gfx::Vec2::new(0.0, 0.0))
	);
	assert_eq!(
		doc.node(outer).scroll,
		gfx::Vec2::new(0.0, 30.0),
		"vertical travel passes x containment"
	);
	// `x-contain-no-x-overflow`: the inner box has nothing to scroll on x and
	// still stops x travel.
	assert_eq!(apply(&mut doc, &path, gfx::Vec2::new(40.0, 0.0)), (None, gfx::Vec2::new(0.0, 0.0)));
	assert_eq!(doc.node(outer).scroll, gfx::Vec2::new(0.0, 30.0));
	// `y-contain-x-wheel`: the other way round.
	let (mut doc, [outer, inner, _], path) = nested_doc(".inner{overscroll-behavior-y:none}");
	assert_eq!(
		apply(&mut doc, &path, gfx::Vec2::new(40.0, 0.0)),
		(Some(outer), gfx::Vec2::new(0.0, 0.0))
	);
	assert_eq!(
		doc.node(outer).scroll,
		gfx::Vec2::new(40.0, 0.0),
		"sideways travel passes y containment"
	);
	assert_eq!(
		apply(&mut doc, &path, gfx::Vec2::new(0.0, 80.0)),
		(Some(inner), gfx::Vec2::new(0.0, 0.0))
	);
	assert_eq!(doc.node(outer).scroll, gfx::Vec2::new(40.0, 0.0));
	// `diagonal-at-edge`: travel along both axes at a box that stops one of
	// them stops whole; `diagonal-at-edge-auto` passes on.
	assert_eq!(apply(&mut doc, &path, gfx::Vec2::new(30.0, 30.0)), (None, gfx::Vec2::new(0.0, 0.0)));
	assert_eq!(
		doc.node(outer).scroll,
		gfx::Vec2::new(40.0, 0.0),
		"the diagonal stops at the inner box"
	);
	let (mut doc, [outer, inner, _], path) = nested_doc("");
	doc.set_scroll(inner, 0.0, 50.0);
	assert_eq!(
		apply(&mut doc, &path, gfx::Vec2::new(30.0, 30.0)),
		(Some(outer), gfx::Vec2::new(0.0, 0.0))
	);
	assert_eq!(doc.node(outer).scroll, gfx::Vec2::new(30.0, 30.0));

	// `contain-nothing-to-scroll` and `hidden-contain` stop travel; boxes
	// that are no scroll container (`clip-contain`, `visible-contain`) do not.
	for (css, stops) in [
		(".inner{overscroll-behavior:contain}.deep{height:10px}", true),
		(".inner{overflow:hidden;overscroll-behavior:contain}", true),
		(".inner{overflow:clip;overscroll-behavior:contain}", false),
		(".inner{overflow:visible;overscroll-behavior:contain}", false),
	] {
		let (mut doc, [outer, ..], path) = nested_doc(css);
		apply(&mut doc, &path, gfx::Vec2::new(0.0, 30.0));
		let expected = if stops { 0.0 } else { 30.0 };
		assert_eq!(doc.node(outer).scroll, gfx::Vec2::new(0.0, expected), "{css}");
	}
}

#[test]
fn scroll_alignment_follows_cssom_view() {
	use super::scroll::align_axis;
	use crate::ScrollBlock::*;
	// View 0..100 at offset 50.
	assert_eq!(align_axis(10.0, 30.0, 0.0, 100.0, 50.0, Nearest), 50.0, "visible: stays");
	assert_eq!(align_axis(-20.0, 10.0, 0.0, 100.0, 50.0, Nearest), 30.0, "above: aligns start");
	assert_eq!(align_axis(90.0, 120.0, 0.0, 100.0, 50.0, Nearest), 70.0, "below: aligns end");
	assert_eq!(
		align_axis(90.0, 250.0, 0.0, 100.0, 50.0, Nearest),
		140.0,
		"taller, below: aligns start"
	);
	assert_eq!(
		align_axis(-10.0, 110.0, 0.0, 100.0, 50.0, Nearest),
		50.0,
		"overflows both sides: stays"
	);
	assert_eq!(align_axis(20.0, 40.0, 8.0, 92.0, 50.0, Start), 62.0, "start honors scroll-padding");
	assert_eq!(align_axis(20.0, 40.0, 8.0, 92.0, 50.0, End), -2.0, "clamped by the caller");
	assert_eq!(align_axis(20.0, 40.0, 0.0, 100.0, 50.0, Center), 30.0);
}

#[test]
fn scroll_extents_snap_like_blink() {
	use super::scroll::snap_size;
	assert_eq!(snap_size(876.72, 0.0), 877.0);
	assert_eq!(snap_size(752.0, 0.0), 752.0);
	assert_eq!(snap_size(10.2, 0.4), 11.0, "the start fraction joins the span");
	assert_eq!(snap_size(10.2, 0.2), 10.0);
	assert_eq!(snap_size(9.5, 0.0), 10.0, "halves round up");
}

#[test]
fn prevented_wheel_does_not_scroll() {
	let mut app = app();
	let body = app.ui.body();
	let canvas = el(&mut app, body, Tag::Div);
	app.ui
		.on(canvas, EventKind::Wheel, |doc: &mut Document, event: &mut Event| {
			event.prevent();
			push_log(doc, format!("{:?}", event.delta));
		});
	let wheel = InputEvent::Wheel {
		x:        1.0,
		y:        1.0,
		dx:       0.0,
		dy:       12.0,
		precise:  true,
		phase:    ScrollPhase::Began,
		momentum: ScrollPhase::None,
		mods:     Modifiers::default(),
	};
	assert!(send(&mut app, wheel, Some(canvas)));
	assert_eq!(app.log, ["Vec2(0.0, 12.0)"]);
	assert!(app.ui.input.pending.is_empty());
}

/// A laid-out app whose body holds a 100px-tall `.s` y-scroller of ten
/// 100px `.i` items, styled further by `css`.
fn scroller_app(css: &str) -> (App, NodeId, Vec<NodeId>) {
	let mut app = app();
	let sheet =
		format!("html,body{{margin:0}}.s{{height:100px;overflow-y:auto}}.i{{height:100px}}{css}");
	let errors = app.ui.add_sheet("scroll.css", &sheet);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let s = el(&mut app, body, Tag::Div);
	app.ui.add_class(s, "s");
	let items = (0..10)
		.map(|_| {
			let item = el(&mut app, s, Tag::Div);
			app.ui.add_class(item, "i");
			item
		})
		.collect();
	app.ui.update(0.0);
	(app, s, items)
}

/// A vertical wheel event; precise (trackpad) when it has a phase.
fn wheel(dy: f32, phase: ScrollPhase, momentum: ScrollPhase) -> InputEvent {
	InputEvent::Wheel {
		x: 1.0,
		y: 1.0,
		dx: 0.0,
		dy,
		precise: phase != ScrollPhase::None || momentum != ScrollPhase::None,
		phase,
		momentum,
		mods: Modifiers::default(),
	}
}

fn scroll_top(app: &App, node: NodeId) -> f32 {
	app.ui.node(node).scroll[1]
}

/// Takes the queued Scroll events at `node`, returning how many there were.
fn take_scroll_events(app: &mut App, node: NodeId) -> usize {
	let pending = std::mem::take(&mut app.ui.input.pending);
	pending
		.iter()
		.filter(|e| e.kind == EventKind::Scroll && e.target == node)
		.count()
}

/// Runs 16 ms frames from `t` until [`Document::update`] needs no more;
/// returns the last frame time.
fn run_frames(app: &mut App, mut t: f64) -> f64 {
	let end = t + 10_000.0;
	loop {
		t += 16.0;
		if !app.ui.update(t) {
			return t;
		}
		assert!(t < end, "frames never settle");
	}
}

#[test]
fn discrete_wheel_glides_are_on_by_default_and_preserve_exact_travel() {
	let (mut app, s, items) = scroller_app("");
	app.ui.host.prefs.smooth_scroll = false;
	send(&mut app, wheel(120.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	assert_eq!(scroll_top(&app, s), 120.0, "opting out of smoothing scrolls immediately");

	let (mut app, s, items) = scroller_app("");
	assert!(send(&mut app, wheel(120.0, ScrollPhase::None, ScrollPhase::None), Some(items[0])));
	assert_eq!(scroll_top(&app, s), 0.0, "the wheel reserves travel instead of jumping");
	assert_eq!(take_scroll_events(&mut app, s), 0);
	assert!(app.ui.update(8.0), "a glide requests another frame");
	let first = scroll_top(&app, s);
	assert!(first > 0.0 && first < 120.0, "{first}");
	assert_eq!(take_scroll_events(&mut app, s), 1, "a Scroll event for the moved frame");
	send(&mut app, wheel(120.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	assert_eq!(scroll_top(&app, s), first, "another step joins the pending glide");
	run_frames(&mut app, 8.0);
	assert_eq!(scroll_top(&app, s), 240.0);
	assert!(app.ui.input.wheels.is_empty());
}

#[test]
fn wheel_glides_use_the_input_timestamp_after_an_idle_frame_clock() {
	let (mut app, s, items) = scroller_app("");
	app.ui.set_input_time(1000.0);
	send(&mut app, wheel(120.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	app.ui.update(1008.0);
	let at = scroll_top(&app, s);
	assert!(at > 0.0 && at < 120.0, "an idle frame clock must not finish the glide: {at}");
	run_frames(&mut app, 1008.0);
	assert_eq!(scroll_top(&app, s), 120.0);
}

/// A glide leaving the edge its box rests at survives a first frame at the
/// wheel's own time, which moves it nothing yet.
#[test]
fn a_wheel_glide_leaving_an_edge_survives_a_frame_without_travel() {
	for (from, delta) in [(0.0, 120.0), (900.0, -120.0)] {
		let (mut app, s, items) = scroller_app("");
		app.ui.scroll_to(s, 0.0, from, ScrollBehavior::Instant);
		send(&mut app, wheel(delta, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
		app.ui.update(0.0);
		run_frames(&mut app, 0.0);
		assert_eq!(scroll_top(&app, s), from + delta, "from {from}");
	}
}

/// A 50px inner y-range inside the ordinary 900px outer range.
fn nested_wheel_app(css: &str) -> (App, NodeId, NodeId, NodeId) {
	let (mut app, outer, items) =
		scroller_app(&format!(".inner{{overflow-y:auto}}.deep{{height:150px}}{css}"));
	let inner = items[0];
	app.ui.add_class(inner, "inner");
	let deep = el(&mut app, inner, Tag::Div);
	app.ui.add_class(deep, "deep");
	app.ui.update(0.0);
	assert_eq!(app.ui.max_scroll(inner)[1], 50.0);
	(app, outer, inner, deep)
}

#[test]
fn smooth_wheel_chains_against_pending_targets_without_edge_debt() {
	let (mut app, outer, inner, deep) = nested_wheel_app("");
	app.ui.set_scroll(inner, 0.0, 40.0);
	for _ in 0..2 {
		send(&mut app, wheel(30.0, ScrollPhase::None, ScrollPhase::None), Some(deep));
	}
	assert_eq!(scroll_top(&app, inner), 40.0);
	assert_eq!(scroll_top(&app, outer), 0.0);
	assert_eq!(wheel_smooth::target(&app.ui, inner), Some(gfx::Vec2::new(0.0, 50.0)));
	assert_eq!(wheel_smooth::target(&app.ui, outer), Some(gfx::Vec2::new(0.0, 50.0)));
	app.ui.update(16.0);
	assert!(scroll_top(&app, inner) > 40.0 && scroll_top(&app, inner) < 50.0);
	assert!(scroll_top(&app, outer) > 0.0 && scroll_top(&app, outer) < 50.0);
	let t = run_frames(&mut app, 16.0);
	assert_eq!(scroll_top(&app, inner), 50.0);
	assert_eq!(scroll_top(&app, outer), 50.0, "exactly the 60px requested across both boxes");

	send(&mut app, wheel(-1.0, ScrollPhase::None, ScrollPhase::None), Some(deep));
	run_frames(&mut app, t);
	assert_eq!(scroll_top(&app, inner), 49.0, "one tick back has no clipped edge debt");
	assert_eq!(scroll_top(&app, outer), 50.0);
}

#[test]
fn smooth_wheel_reversal_cancels_opposite_motion_in_the_whole_chain() {
	let (mut app, outer, inner, deep) = nested_wheel_app("");
	app.ui.set_scroll(inner, 0.0, 40.0);
	send(&mut app, wheel(30.0, ScrollPhase::None, ScrollPhase::None), Some(deep));
	app.ui.update(16.0);
	let inner_at = scroll_top(&app, inner);
	let outer_at = scroll_top(&app, outer);
	assert!(outer_at > 0.0);
	send(&mut app, wheel(-5.0, ScrollPhase::None, ScrollPhase::None), Some(deep));
	run_frames(&mut app, 16.0);
	assert_eq!(scroll_top(&app, inner), inner_at - 5.0);
	assert_eq!(scroll_top(&app, outer), outer_at, "the ancestor must not keep moving forward");
}

#[test]
fn smooth_wheel_preserves_per_axis_chaining_and_overscroll_containment() {
	let (mut app, outer, inner, deep) =
		nested_wheel_app(".s{width:100px}.inner{overflow-x:auto}.deep{width:200px}");
	let event = InputEvent::Wheel {
		x:        1.0,
		y:        1.0,
		dx:       140.0,
		dy:       80.0,
		precise:  false,
		phase:    ScrollPhase::None,
		momentum: ScrollPhase::None,
		mods:     Modifiers::default(),
	};
	send(&mut app, event, Some(deep));
	run_frames(&mut app, 0.0);
	assert_eq!(app.ui.node(inner).scroll, gfx::Vec2::new(100.0, 50.0));
	assert_eq!(
		app.ui.node(outer).scroll,
		gfx::Vec2::new(0.0, 30.0),
		"only the y remainder reaches the page"
	);

	let (mut app, outer, inner, deep) = nested_wheel_app(".inner{overscroll-behavior:contain}");
	app.ui.set_scroll(inner, 0.0, 40.0);
	send(&mut app, wheel(100.0, ScrollPhase::None, ScrollPhase::None), Some(deep));
	let t = run_frames(&mut app, 0.0);
	assert_eq!(scroll_top(&app, inner), 50.0);
	assert_eq!(scroll_top(&app, outer), 0.0, "contain blocks excess pending travel");
	send(&mut app, wheel(-1.0, ScrollPhase::None, ScrollPhase::None), Some(deep));
	run_frames(&mut app, t);
	assert_eq!(scroll_top(&app, inner), 49.0, "contained excess is not stored as debt");
}

#[test]
fn precise_wheel_deltas_cancel_glides_and_remain_direct_even_without_phases() {
	for phase in [ScrollPhase::None, ScrollPhase::Began] {
		let (mut app, s, items) = scroller_app("");
		send(&mut app, wheel(120.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
		app.ui.update(16.0);
		let at = scroll_top(&app, s);
		send(&mut app, pad(0.0, 7.0, phase, ScrollPhase::None), Some(items[0]));
		assert_eq!(scroll_top(&app, s), at + 7.0, "precise deltas never enter the spring");
		assert!(app.ui.input.wheels.is_empty());
		run_frames(&mut app, 16.0);
		assert_eq!(scroll_top(&app, s), at + 7.0, "old wheel travel is discarded");
	}
}

#[test]
fn a_prevented_precise_gesture_still_catches_pending_wheel_motion() {
	let (mut app, s, items) = scroller_app("");
	send(&mut app, wheel(120.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	app.ui.update(16.0);
	let at = scroll_top(&app, s);
	app.ui
		.on(s, EventKind::Wheel, |_: &mut Document, event| event.prevent());
	send(&mut app, pad(0.0, 7.0, ScrollPhase::Began, ScrollPhase::None), Some(items[0]));
	assert!(app.ui.input.wheels.is_empty());
	run_frames(&mut app, 16.0);
	assert_eq!(scroll_top(&app, s), at, "prevention blocks the new delta, not cancellation");
}

#[test]
fn programmatic_scrolls_cancel_pending_wheel_travel_including_no_op_writes() {
	for behavior in [ScrollBehavior::Instant, ScrollBehavior::Smooth] {
		let (mut app, s, items) = scroller_app("");
		send(&mut app, wheel(120.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
		app.ui.update(16.0);
		let at = scroll_top(&app, s);
		app.ui.scroll_to(s, 0.0, at, behavior);
		assert!(app.ui.input.wheels.is_empty());
		run_frames(&mut app, 16.0);
		assert_eq!(scroll_top(&app, s), at);
	}

	let (mut app, s, items) = scroller_app("");
	send(&mut app, wheel(120.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	app.ui.set_scroll(s, 0.0, 0.0);
	assert!(app.ui.input.wheels.is_empty(), "set_scroll cancels even before the first frame");
	run_frames(&mut app, 0.0);
	assert_eq!(scroll_top(&app, s), 0.0);
}

#[test]
fn touch_and_scrollbar_grabs_cancel_pending_wheel_travel() {
	let (mut app, s, items) = scroller_app("");
	send(&mut app, wheel(120.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	app.ui.update(16.0);
	let at = scroll_top(&app, s);
	send(&mut app, touch_down(1, 1.0, 1.0), Some(items[0]));
	assert!(app.ui.input.wheels.is_empty(), "a finger catches the view where it is");
	send(&mut app, touch_up(1, 1.0, 1.0), Some(items[0]));
	let t = run_frames(&mut app, 16.0);
	assert_eq!(scroll_top(&app, s), at);

	send(&mut app, wheel(120.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	let bar = crate::paint::scrollbar::bars_local(&app.ui, s)[1].expect("vertical scrollbar");
	let local = bar.thumb.center();
	scrollbar::press(&mut app.ui, s, 1, bar, local);
	let grabbed = scroll_top(&app, s);
	assert!(app.ui.input.wheels.is_empty(), "a stationary thumb grab also cancels");
	run_frames(&mut app, t);
	assert_eq!(scroll_top(&app, s), grabbed);
}

#[test]
fn removing_or_detaching_a_scroller_cancels_its_wheel_motion() {
	let (mut app, s, items) = scroller_app("");
	send(&mut app, wheel(120.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	app.ui.remove(s);
	assert!(app.ui.input.wheels.is_empty(), "removal releases retained motion immediately");
	run_frames(&mut app, 0.0);

	let (mut app, s, items) = scroller_app("");
	send(&mut app, wheel(120.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	app.ui.update(16.0);
	let at = scroll_top(&app, s);
	app.ui.detach(s);
	app.ui.update(32.0);
	assert!(app.ui.input.wheels.is_empty());
	let body = app.ui.body();
	app.ui.append(body, s);
	run_frames(&mut app, 32.0);
	assert_eq!(scroll_top(&app, s), at, "reattaching does not revive old wheel travel");
}

#[test]
fn reduced_motion_or_disabling_smoothing_resolves_pending_distance_immediately() {
	for reduced in [false, true] {
		let (mut app, s, items) = scroller_app("");
		send(&mut app, wheel(120.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
		app.ui.update(16.0);
		assert!(scroll_top(&app, s) < 120.0);
		if reduced {
			app.ui.set_reduced_motion(true);
		} else {
			app.ui.host.prefs.smooth_scroll = false;
		}
		app.ui.update(16.0);
		assert_eq!(scroll_top(&app, s), 120.0, "all previously accepted travel is retained");
		assert!(app.ui.input.wheels.is_empty());
		send(&mut app, wheel(7.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
		assert_eq!(scroll_top(&app, s), 127.0, "subsequent wheel travel stays immediate");
	}
}

#[test]
fn preference_disable_resolves_wheel_travel_before_a_new_precise_gesture() {
	let (mut app, s, items) = scroller_app("");
	send(&mut app, wheel(120.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	app.ui.update(16.0);
	app.ui.host.prefs.smooth_scroll = false;
	send(&mut app, pad(0.0, 7.0, ScrollPhase::Began, ScrollPhase::None), Some(items[0]));
	assert_eq!(scroll_top(&app, s), 127.0, "the changed preference resolves the old target first");
	assert!(app.ui.input.wheels.is_empty());
}

#[test]
fn smooth_wheel_keeps_discrete_snap_selection_and_idle_settling() {
	let (mut app, s, items) = scroller_app(FEED);
	send(&mut app, wheel(100.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	assert!(app.ui.input.wheels.is_empty(), "snap ticks keep their existing snap curve");
	run_frames(&mut app, 0.0);
	assert_eq!(scroll_top(&app, s), 558.0, "one tick still selects one chapter");

	let (mut app, s, items) =
		scroller_app(".s{scroll-snap-type:y proximity}.i{height:300px;scroll-snap-align:start}");
	send(&mut app, wheel(20.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	app.ui.update(16.0);
	let at = scroll_top(&app, s);
	assert!(at > 0.0 && at < 20.0, "out-of-range snap ticks use the wheel spring");
	run_frames(&mut app, 16.0);
	assert_eq!(scroll_top(&app, s), 0.0, "idle proximity settling is preserved");
}

/// A mandatory y feed of 558px-tall `.i` chapters in a 558px scroller.
const FEED: &str =
	".s{height:558px;scroll-snap-type:y mandatory}.i{height:558px;scroll-snap-align:start}";

#[test]
fn wheel_ticks_animate_to_the_next_snap_position_in_their_direction() {
	let (mut app, s, items) = scroller_app(FEED);
	let tick = |dy: f32| wheel(dy, ScrollPhase::None, ScrollPhase::None);
	assert!(send(&mut app, tick(100.0), Some(items[0])));
	assert_eq!(scroll_top(&app, s), 0.0, "animates from the next frame");
	assert!(app.ui.update(16.0));
	take_scroll_events(&mut app, s);
	let t = run_frames(&mut app, 16.0);
	assert_eq!(scroll_top(&app, s), 558.0, "one tick moves one chapter, not back to the closest");
	assert!(take_scroll_events(&mut app, s) > 0, "the animation fires Scroll events");

	send(&mut app, tick(-100.0), Some(items[1]));
	let t = run_frames(&mut app, t);
	assert_eq!(scroll_top(&app, s), 0.0, "a tick back returns a chapter");

	send(&mut app, tick(100.0), Some(items[0]));
	app.ui.update(t + 16.0);
	app.ui.update(t + 32.0);
	let mid = scroll_top(&app, s);
	assert!(mid > 0.0 && mid < 558.0, "{mid}");
	send(&mut app, tick(100.0), Some(items[0]));
	run_frames(&mut app, t + 32.0);
	assert_eq!(scroll_top(&app, s), 1116.0, "a tick mid-animation continues from its target");

	let (mut app, s, items) = scroller_app(&format!("{FEED}.stop{{scroll-snap-stop:always}}"));
	app.ui.add_class(items[1], "stop");
	app.ui.update(0.0);
	send(&mut app, tick(1500.0), Some(items[0]));
	run_frames(&mut app, 0.0);
	assert_eq!(scroll_top(&app, s), 558.0, "a big tick does not pass an always-area");
}

#[test]
fn proximity_snaps_only_near_a_snap_position() {
	// Immediate wheel travel; glides are covered by
	// `smooth_wheel_keeps_discrete_snap_selection_and_idle_settling`.
	let scroller_app = |css| {
		let (mut app, s, items) = scroller_app(css);
		app.ui.host.prefs.smooth_scroll = false;
		(app, s, items)
	};
	let css = ".s{scroll-snap-type:y proximity}.i{height:300px;scroll-snap-align:start}";
	let (mut app, s, items) = scroller_app(css);
	send(&mut app, wheel(150.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	run_frames(&mut app, 0.0);
	assert_eq!(scroll_top(&app, s), 150.0, "150px from any position: no snap");

	let (mut app, s, items) = scroller_app(css);
	send(&mut app, wheel(280.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	run_frames(&mut app, 0.0);
	assert_eq!(scroll_top(&app, s), 300.0, "within a third of the scrollport: snaps");

	let (mut app, s, items) = scroller_app(css);
	send(&mut app, wheel(20.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	assert_eq!(scroll_top(&app, s), 20.0, "the next position is out of range: plain scroll");
	assert!(app.ui.update(16.0), "the idle wait needs frames");
	assert!(app.ui.update(200.0));
	assert_eq!(scroll_top(&app, s), 20.0, "still within the wheel idle wait");
	run_frames(&mut app, 200.0);
	assert_eq!(scroll_top(&app, s), 0.0, "settles back onto the near position when idle");
}

#[test]
fn trackpad_flings_prefer_the_direction_of_travel() {
	let trackpad = |app: &mut App, over: NodeId, events: &[(f32, ScrollPhase, ScrollPhase)]| {
		for &(dy, phase, momentum) in events {
			send(app, wheel(dy, phase, momentum), Some(over));
		}
	};
	let gesture = [
		(100.0, ScrollPhase::Began, ScrollPhase::None),
		(50.0, ScrollPhase::Changed, ScrollPhase::None),
		(0.0, ScrollPhase::Ended, ScrollPhase::None),
	];
	let (mut app, s, items) = scroller_app(FEED);
	trackpad(&mut app, items[0], &gesture);
	assert_eq!(scroll_top(&app, s), 150.0);
	run_frames(&mut app, 0.0);
	assert_eq!(scroll_top(&app, s), 0.0, "no momentum: the closest position");

	let (mut app, s, items) = scroller_app(FEED);
	trackpad(&mut app, items[0], &gesture);
	trackpad(&mut app, items[0], &[
		(30.0, ScrollPhase::None, ScrollPhase::Began),
		(0.0, ScrollPhase::None, ScrollPhase::Ended),
	]);
	run_frames(&mut app, 0.0);
	assert_eq!(scroll_top(&app, s), 558.0, "a fling prefers the position ahead");
}

#[test]
fn snap_stop_always_stops_a_long_trackpad_gesture() {
	let (mut app, s, items) = scroller_app(
		".s{scroll-snap-type:y mandatory}.i{scroll-snap-align:start}.stop{scroll-snap-stop:always}",
	);
	app.ui.add_class(items[3], "stop");
	app.ui.update(0.0);
	send(&mut app, wheel(100.0, ScrollPhase::Began, ScrollPhase::None), Some(items[0]));
	send(&mut app, wheel(300.0, ScrollPhase::Changed, ScrollPhase::None), Some(items[0]));
	send(&mut app, wheel(300.0, ScrollPhase::Changed, ScrollPhase::None), Some(items[0]));
	send(&mut app, wheel(0.0, ScrollPhase::Ended, ScrollPhase::None), Some(items[0]));
	send(&mut app, wheel(50.0, ScrollPhase::None, ScrollPhase::Began), Some(items[0]));
	for t in [16.0, 150.0, 300.0] {
		app.ui.update(t);
	}
	assert_eq!(scroll_top(&app, s), 750.0, "no settle while momentum runs");
	send(&mut app, wheel(0.0, ScrollPhase::None, ScrollPhase::Ended), Some(items[0]));
	run_frames(&mut app, 300.0);
	assert_eq!(scroll_top(&app, s), 300.0, "stops at the first always-area passed");
}

#[test]
fn smooth_scroll_to_eases_to_the_target() {
	let (mut app, s, _) = scroller_app("");
	app.ui.update(1000.0);
	app.ui.scroll_to(s, 0.0, 400.0, ScrollBehavior::Smooth);
	assert_eq!(scroll_top(&app, s), 0.0, "animates from the next frame");
	let mut t = 1000.0;
	let mut tops = vec![0.0];
	let mut events = 0;
	loop {
		t += 16.0;
		let running = app.ui.update(t);
		let top = scroll_top(&app, s);
		let moved = top != *tops.last().unwrap();
		assert_eq!(take_scroll_events(&mut app, s), usize::from(moved), "a Scroll event per move");
		events += usize::from(moved);
		tops.push(top);
		if !running {
			break;
		}
		assert!(top < 400.0, "running until the target: {top} at {t}");
	}
	assert_eq!(*tops.last().unwrap(), 400.0, "ends exactly on the target");
	assert!(tops[2..].is_sorted_by(|a, b| a < b), "strictly monotonic: {tops:?}");
	assert!(events > 10, "animated over many frames: {tops:?}");

	app.ui.scroll_to(s, 0.0, 50.0, ScrollBehavior::Instant);
	assert_eq!(scroll_top(&app, s), 50.0, "instant is immediate");
	assert_eq!(take_scroll_events(&mut app, s), 1);
	app.ui.scroll_to(s, 0.0, 5000.0, ScrollBehavior::Auto);
	assert_eq!(scroll_top(&app, s), 900.0, "auto with scroll-behavior:auto is immediate, clamped");

	let (mut app, s, _) = scroller_app(".s{scroll-behavior:smooth}");
	app.ui.scroll_to(s, 0.0, 200.0, ScrollBehavior::Auto);
	assert_eq!(scroll_top(&app, s), 0.0, "auto follows scroll-behavior:smooth");
	run_frames(&mut app, 0.0);
	assert_eq!(scroll_top(&app, s), 200.0);
}

#[test]
fn reduced_motion_sheet_makes_auto_scrolls_instant() {
	let (mut app, s, _) = scroller_app(
		".s{scroll-behavior:smooth}@media (prefers-reduced-motion: reduce){*{scroll-behavior:auto \
		 !important}}",
	);
	app.ui.set_reduced_motion(true);
	app.ui.scroll_to(s, 0.0, 300.0, ScrollBehavior::Auto);
	assert_eq!(scroll_top(&app, s), 300.0);
	app.ui.scroll_to(s, 0.0, 0.0, ScrollBehavior::Smooth);
	assert_eq!(scroll_top(&app, s), 300.0, "an explicit smooth scroll still animates");
	run_frames(&mut app, 0.0);
	assert_eq!(scroll_top(&app, s), 0.0);
}

#[test]
fn wheel_interrupts_a_smooth_scroll() {
	let (mut app, s, items) = scroller_app("");
	app.ui.host.prefs.smooth_scroll = false;
	app.ui.scroll_to(s, 0.0, 800.0, ScrollBehavior::Smooth);
	for t in [16.0, 32.0, 48.0, 64.0] {
		app.ui.update(t);
	}
	let mid = scroll_top(&app, s);
	assert!(mid > 0.0 && mid < 800.0, "{mid}");
	send(&mut app, wheel(-10.0, ScrollPhase::None, ScrollPhase::None), Some(items[0]));
	assert_eq!(scroll_top(&app, s), mid - 10.0);
	run_frames(&mut app, 64.0);
	assert_eq!(scroll_top(&app, s), mid - 10.0, "the animation stopped");
}

/// Vertical wheel travel over a box that scrolls only sideways (a wide
/// table) scrolls the page around it, from a mouse wheel and a trackpad
/// alike; only sideways travel scrolls the box.
#[test]
fn a_vertical_wheel_scrolls_the_page_past_a_wide_box() {
	let (mut app, s, items) = scroller_app(".x{overflow-x:auto}.wide{width:5000px;height:100px}");
	app.ui.host.prefs.smooth_scroll = false;
	let table = items[0];
	app.ui.add_class(table, "x");
	let wide = el(&mut app, table, Tag::Div);
	app.ui.add_class(wide, "wide");
	app.ui.update(16.0);
	let scrolls = |app: &App| (app.ui.node(table).scroll, scroll_top(app, s));

	send(&mut app, wheel(40.0, ScrollPhase::None, ScrollPhase::None), Some(wide));
	assert_eq!(scrolls(&app), (gfx::Vec2::new(0.0, 0.0), 40.0), "a mouse wheel");
	send(&mut app, pad(0.0, 20.0, ScrollPhase::Began, ScrollPhase::None), Some(wide));
	assert_eq!(scrolls(&app), (gfx::Vec2::new(0.0, 0.0), 60.0), "a trackpad");
	send(&mut app, pad(50.0, 0.0, ScrollPhase::Began, ScrollPhase::None), Some(wide));
	assert_eq!(scrolls(&app), (gfx::Vec2::new(50.0, 0.0), 60.0), "sideways travel scrolls the box");
}

/// A passive card whose body keeps only the wheel (`pointer-events:
/// -stencil-wheel`, inherited): the wheel reaches the content's handlers and
/// scrolls it, past an overlay in the body that lets everything through
/// (`none`), while hover stays with the card; `none` on the body gives the
/// wheel back to the card.
#[test]
fn the_wheel_reaches_passive_content_that_keeps_it() {
	let mut app = app();
	let errors = app.ui.add_sheet(
		"t.css",
		".card{position:absolute;left:0;top:0;width:200px;height:100px}
		.passive{position:relative;pointer-events:-stencil-wheel}
		.content{height:100px;overflow-y:auto}
		.i{height:100px}
		.rim{position:absolute;inset:0;pointer-events:none}",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let card = el(&mut app, body, Tag::Div);
	app.ui.add_class(card, "card");
	let passive = el(&mut app, card, Tag::Div);
	app.ui.add_class(passive, "passive");
	let content = el(&mut app, passive, Tag::Div);
	app.ui.add_class(content, "content");
	let item = el(&mut app, content, Tag::Div);
	app.ui.add_class(item, "i");
	let below = el(&mut app, content, Tag::Div);
	app.ui.add_class(below, "i");
	let rim = el(&mut app, passive, Tag::Div);
	app.ui.add_class(rim, "rim");
	log(&mut app, item, EventKind::Wheel, "item");
	app.ui.host.prefs.smooth_scroll = false;
	app.ui.update(0.0);
	let tick = wheel(40.0, ScrollPhase::None, ScrollPhase::None);

	send_real(&mut app, move_to());
	assert_eq!(app.ui.input.hovered, Some(card), "the pointer passes to the card");
	send_real(&mut app, tick.clone());
	assert_eq!(app.log, ["item"]);
	assert_eq!(scroll_top(&app, content), 40.0);
	assert_eq!(app.ui.input.hovered, Some(card), "hover stays with the card");

	app.ui.set_style(passive, "pointer-events:none");
	app.ui.update(1000.0);
	send_real(&mut app, tick);
	assert_eq!(app.log, ["item"], "the card takes the wheel");
	assert_eq!(scroll_top(&app, content), 40.0);
}

/// Mouse-wheel ticks form a transaction: while the pointer rests and ticks
/// keep coming, they go to the element the first one hit, without hit
/// testing, though content slid another under the pointer; a pointer move
/// or a pause ends it.
#[test]
fn mouse_wheel_ticks_stay_with_the_element_their_transaction_began_on() {
	let (mut app, _, items) = scroller_app("");
	let (a, b) = (items[0], items[1]);
	log(&mut app, a, EventKind::Wheel, "a");
	log(&mut app, b, EventKind::Wheel, "b");
	let tick = wheel(10.0, ScrollPhase::None, ScrollPhase::None);
	send(&mut app, tick.clone(), Some(a));
	send(&mut app, tick.clone(), Some(b));
	let no_hit = |_: &Document, _: f32, _: f32| -> Hits { panic!("a latched tick hit-tests") };
	handle(&mut app, tick.clone(), &no_hit);
	assert_eq!(app.log, ["a", "a", "a"], "the first tick's element keeps the ticks");

	send(&mut app, move_at(5.0, 5.0), Some(b));
	send(&mut app, tick.clone(), Some(b));
	assert_eq!(app.log, ["a", "a", "a", "b"], "a pointer move ends the transaction");
	app.ui.update(16.0);
	send(&mut app, tick.clone(), Some(a));
	assert_eq!(app.log, ["a", "a", "a", "b", "b"], "ticks keep coming");
	app.ui.update(1000.0);
	send(&mut app, tick, Some(a));
	assert_eq!(app.log, ["a", "a", "a", "b", "b", "a"], "a pause ends it");
}

/// A `Wheel` handler that rewrites the delta redirects the default scroll:
/// a strip that scrolls only sideways turns vertical travel sideways, the
/// page around it staying put, and travel its end leaves untaken never
/// turns into a navigation swipe.
#[test]
fn a_wheel_handler_redirects_vertical_travel_sideways() {
	use ScrollPhase::{Began, Changed};
	let (mut app, s, items) = scroller_app(".x{overflow-x:auto}.wide{width:860px;height:100px}");
	app.ui.host.prefs.smooth_scroll = false;
	let strip = items[0];
	app.ui.add_class(strip, "x");
	let wide = el(&mut app, strip, Tag::Div);
	app.ui.add_class(wide, "wide");
	app.ui
		.on(strip, EventKind::Wheel, |_: &mut Document, e: &mut Event| {
			e.delta = gfx::Vec2::new(e.delta[0] + e.delta[1], 0.0);
		});
	let body = app.ui.body();
	app.ui
		.on(body, EventKind::Swipe, |doc: &mut Document, e: &mut Event| {
			e.prevent();
			push_log(doc, format!("swipe {:?}", e.phase));
		});
	app.ui.update(16.0);
	let scrolls = |app: &App| (app.ui.node(strip).scroll, scroll_top(app, s));

	let mouse = wheel(40.0, ScrollPhase::None, ScrollPhase::None);
	send(&mut app, mouse.clone(), Some(wide));
	assert_eq!(scrolls(&app), (gfx::Vec2::new(40.0, 0.0), 0.0), "a mouse wheel");
	send(&mut app, mouse, Some(wide));
	assert_eq!(scrolls(&app), (gfx::Vec2::new(60.0, 0.0), 0.0), "up to the strip's end");
	for phase in [Began, Changed, Changed] {
		send(&mut app, pad(0.0, 30.0, phase, ScrollPhase::None), Some(wide));
	}
	assert_eq!(scrolls(&app), (gfx::Vec2::new(60.0, 0.0), 0.0), "a trackpad at the end");
	assert!(app.log.is_empty(), "{:?}", app.log);
}

/// A press targeting an inline element (not the block laying out its text)
/// still selects: a double click there takes the word under the pointer.
#[test]
fn double_click_on_an_inline_element_selects_its_word() {
	let mut app = app();
	let errors = app.ui.add_sheet("select.css", "html,body{ margin:0 }");
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let block = el(&mut app, body, Tag::Div);
	let span = el(&mut app, block, Tag::Span);
	app.ui.append_text(span, "hello world");
	app.ui.update(0.0);
	send(&mut app, down(2), Some(span));
	send(&mut app, up(), Some(span));
	assert_eq!(selection_text(&app.ui), "hello");
}

/// A laid-out app with two paragraphs, "first" and "second".
fn paragraphs_app() -> (App, NodeId, NodeId) {
	let mut app = app();
	let body = app.ui.body();
	let first = el(&mut app, body, Tag::P);
	app.ui.append_text(first, "first");
	let second = el(&mut app, body, Tag::P);
	app.ui.append_text(second, "second");
	app.ui.update(0.0);
	(app, first, second)
}

/// Replaces `node`'s text node with a new one, as an app re-rendering it does.
fn rerender(app: &mut App, node: NodeId) {
	let text = app.ui.text_content(node);
	let old = app.ui.children(node).first().copied();
	if let Some(old) = old {
		app.ui.remove(old);
	}
	app.ui.append_text(node, &text);
}

#[test]
fn a_drag_selection_follows_its_endpoints_when_paragraphs_trade_places() {
	let (mut app, first, second) = paragraphs_app();
	let body = app.ui.body();
	let tail = el(&mut app, body, Tag::Div);
	app.ui.set_copy_text(tail, Some("outside".into()));
	app.ui.update(1.0);
	let a = app.ui.children(first)[0];
	let b = app.ui.children(second)[0];
	let anchor = TextPos::new(&app.ui, a, 2);
	let focus = TextPos::new(&app.ui, b, 3);
	let start = app.ui.caret_rect(anchor).unwrap().center();
	let end = app.ui.caret_rect(focus).unwrap().center();
	send_real(&mut app, InputEvent::PointerDown {
		x:       start.x,
		y:       start.y,
		button:  PointerButton::Primary,
		clicks:  1,
		pointer: Pointer::MOUSE,
		mods:    Modifiers::default(),
	});
	send_real(&mut app, move_at(end.x, end.y));
	send_real(&mut app, InputEvent::PointerUp {
		x:       end.x,
		y:       end.y,
		button:  PointerButton::Primary,
		pointer: Pointer::MOUSE,
		mods:    Modifiers::default(),
	});
	assert_eq!(selection_text(&app.ui), "rst\nsec");

	app.ui.insert_before(body, first, Some(tail));
	app.ui.update(16.0);
	assert_eq!(app.ui.input.selection(), Some(Selection { anchor, focus }));
	assert_eq!(selection_range(&app.ui, b), Some((3, 6)));
	assert_eq!(selection_range(&app.ui, a), Some((0, 2)));
	assert_eq!(selection_text(&app.ui), "ond\nfi");
	assert_eq!(selection_source(&app.ui), "ond\nfi");
	assert!(send_real(&mut app, InputEvent::Command(EditCommand::Copy)));
	assert_eq!(app.ui.copied(), Some("ond\nfi"));

	app.ui.lift(second);
	assert!(selection_text(&app.ui).is_empty());
	app.ui.insert_before(body, second, Some(tail));
	app.ui.update(32.0);
	assert_eq!(selection_text(&app.ui), "rst\nsec");
}

/// A chip's text sits in a paragraph of its own inside the one around it: a
/// range over both covers what each of its texts covers alone.
#[test]
fn a_range_covers_the_text_before_in_and_after_an_inline_block() {
	let mut app = app();
	let body = app.ui.body();
	let p = el(&mut app, body, Tag::P);
	let mut texts = vec![app.ui.append_text(p, "one ")];
	for word in ["two", "three"] {
		let chip = el(&mut app, p, Tag::Span);
		app.ui.set_style(chip, "display:inline-block");
		texts.push(app.ui.append_text(chip, word));
		let bold = el(&mut app, p, Tag::B);
		texts.push(app.ui.append_text(bold, " and "));
	}
	let below = el(&mut app, body, Tag::P);
	texts.push(app.ui.append_text(below, "below"));
	app.ui.update(0.0);
	let ends = |app: &App, text: NodeId| {
		[0, app.ui.text_content(text).len()].map(|at| TextPos::new(&app.ui, text, at))
	};
	let covered = |rects: &[crate::gfx::Rect]| rects.iter().map(|r| r.w).sum::<f32>();
	let each: f32 = texts
		.iter()
		.map(|&text| {
			let [from, to] = ends(&app, text);
			covered(&app.ui.text_rects(from, to))
		})
		.sum();
	let [from, _] = ends(&app, texts[0]);
	let [_, to] = ends(&app, texts[texts.len() - 1]);
	let whole = app.ui.text_rects(from, to);
	assert!((covered(&whole) - each).abs() < 0.5, "{whole:?} covers {each}");
	app.ui.select_text(from, to);
	assert!((covered(&selection_rects(&app.ui)) - each).abs() < 0.5);
}

#[test]
fn detaching_an_endpoint_clears_the_selection_even_if_the_subtree_returns() {
	let (mut app, first, second) = paragraphs_app();
	let body = app.ui.body();
	let tail = el(&mut app, body, Tag::Div);
	app.ui.set_copy_text(tail, Some("outside".into()));
	select_between(&mut app, first, second);
	assert_eq!(selection_text(&app.ui), "first\nsecond");
	app.ui.detach(second);
	assert_eq!(app.ui.input.selection(), None);
	assert_eq!(selection_range(&app.ui, app.ui.children(first)[0]), None);
	assert!(selection_text(&app.ui).is_empty());
	assert!(selection_rects(&app.ui).is_empty());
	app.ui.append(body, second);
	app.ui.update(16.0);
	assert!(selection_source(&app.ui).is_empty());
}

/// [`select::Bounds::excludes_subtree`]: a subtree wholly before the
/// selection's start or after its end holds nothing selectable, while one
/// containing an endpoint or lying between the endpoints does.
#[test]
fn selection_bounds_exclude_subtrees_outside_the_selection() {
	let mut app = app();
	let body = app.ui.body();
	let blocks: Vec<NodeId> = ["pre", "start", "mid", "end", "post"]
		.iter()
		.map(|label| {
			let node = el(&mut app, body, Tag::Div);
			app.ui.append_text(node, label);
			node
		})
		.collect();
	let (pre, a, mid, b, post) = (blocks[0], blocks[1], blocks[2], blocks[3], blocks[4]);
	let start_text = app.ui.children(a)[0];
	let end_text = app.ui.children(b)[0];
	app.ui.update(0.0);
	{
		let selection = Some(Selection {
			anchor: TextPos::new(&app.ui, start_text, 0),
			focus:  TextPos::new(&app.ui, end_text, 3),
		});
		super::select::set_selection(&mut app.ui, selection);
	};
	let doc = &app.ui;
	let bounds = super::select::Bounds::new(doc).expect("the selection has bounds");
	assert!(bounds.excludes_subtree(doc, pre), "a subtree before the start");
	assert!(bounds.excludes_subtree(doc, post), "a subtree after the end");
	assert!(!bounds.excludes_subtree(doc, a), "a subtree containing the start");
	assert!(!bounds.excludes_subtree(doc, b), "a subtree containing the end");
	assert!(!bounds.excludes_subtree(doc, mid), "a subtree between the endpoints");
}

/// [`select::Bounds::range_in`] and [`select::Bounds::excludes_subtree`]
/// match brute-force ancestor-chain comparison on every node across wide
/// sibling containers, mixed nesting depths, ancestor/descendant endpoints,
/// non-selectable subtrees, and single-node selections.
#[test]
fn selection_bounds_match_brute_force_tree_order() {
	fn collect_nodes(doc: &Document, node: NodeId, out: &mut Vec<NodeId>) {
		out.push(node);
		for &child in doc.children(node) {
			collect_nodes(doc, child, out);
		}
	}

	fn ref_range_in(
		doc: &Document,
		start: TextPos,
		end: TextPos,
		node: NodeId,
	) -> Option<(usize, usize)> {
		let crate::NodeKind::Text(text) = &doc.node(node).kind else {
			return None;
		};
		let len = text.len();
		let from = if node == start.node {
			start.offset
		} else if super::select::cmp_nodes(doc, node, start.node) == std::cmp::Ordering::Greater {
			0
		} else {
			return None;
		};
		let to = if node == end.node {
			end.offset.min(len)
		} else if super::select::cmp_nodes(doc, node, end.node) == std::cmp::Ordering::Less {
			len
		} else {
			return None;
		};
		(from < to
			&& doc
				.parent(node)
				.is_some_and(|p| super::select::selectable(doc, p)))
		.then_some((from, to))
	}

	fn ref_excludes_subtree(doc: &Document, start: TextPos, end: TextPos, root: NodeId) -> bool {
		if root == start.node || root == end.node {
			return false;
		}
		let after_end = super::select::cmp_nodes(doc, root, end.node) == std::cmp::Ordering::Greater
			&& !doc.inclusive_ancestors(end.node).any(|a| a == root);
		let before_start = super::select::cmp_nodes(doc, root, start.node)
			== std::cmp::Ordering::Less
			&& !doc.inclusive_ancestors(start.node).any(|a| a == root);
		after_end || before_start
	}

	let mut app = app();
	let errors = app
		.ui
		.add_sheet("select.css", ".noselect{user-select:none}");
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let list = el(&mut app, body, Tag::Div);
	let mut items = Vec::new();
	let mut deep_texts = Vec::new();
	for i in 0..40 {
		let item = el(&mut app, list, Tag::Div);
		if i % 7 == 0 {
			app.ui.add_class(item, "noselect");
		}
		app.ui.append_text(item, &format!("item-{i}"));
		if i % 3 == 0 {
			let wrap = el(&mut app, item, Tag::Section);
			let inner = el(&mut app, wrap, Tag::Span);
			let leaf = app.ui.append_text(inner, &format!("deep-{i}"));
			deep_texts.push(leaf);
		}
		items.push(item);
	}
	// Detached subtree to cover disjoint-tree comparisons.
	let detached = app.ui.create(Tag::Div);
	let detached_text = app.ui.append_text(detached, "orphan");
	app.ui.update(0.0);

	let shallow_start = app.ui.children(items[5])[0];
	let deep_end = deep_texts[deep_texts.len() - 2];
	let deep_start = deep_texts[2];
	let shallow_end = app.ui.children(items[30])[0];
	let same_text = app.ui.children(items[12])[0];
	// Ancestor/descendant endpoint case: an element endpoint and a text
	// descendant inside its subtree.
	let ancestor_el = items[15];
	let descendant_text = app
		.ui
		.children(app.ui.children(app.ui.children(ancestor_el)[1])[0])[0];

	let cases = [
		(TextPos::new(&app.ui, shallow_start, 2), TextPos::new(&app.ui, deep_end, 4)),
		(TextPos::new(&app.ui, deep_start, 1), TextPos::new(&app.ui, shallow_end, 5)),
		(TextPos::new(&app.ui, same_text, 1), TextPos::new(&app.ui, same_text, 6)),
		(TextPos::new(&app.ui, ancestor_el, 0), TextPos::new(&app.ui, descendant_text, 4)),
	];

	for (anchor, focus) in cases {
		{
			let selection = Some(Selection { anchor, focus });
			super::select::set_selection(&mut app.ui, selection);
		};
		let doc = &app.ui;
		let bounds = super::select::Bounds::new(doc).expect("the selection has bounds");
		let (start, end) = bounds.ends();
		let mut all = Vec::new();
		collect_nodes(doc, doc.root(), &mut all);
		all.push(detached);
		all.push(detached_text);
		for node in all {
			assert_eq!(
				bounds.range_in(doc, node),
				ref_range_in(doc, start, end, node),
				"range_in mismatch for {node:?} with {start:?}..{end:?}",
			);
			assert_eq!(
				bounds.excludes_subtree(doc, node),
				ref_excludes_subtree(doc, start, end, node),
				"excludes_subtree mismatch for {node:?} with {start:?}..{end:?}",
			);
		}
	}
}

/// Clears every node's [`Dirty::PAINT`] bit as a paint build does, so a
/// following `set_selection` is judged from a clean baseline (an update alone
/// never builds the display list).
fn clear_paint(app: &mut App) {
	let mut stack = vec![app.ui.root()];
	while let Some(node) = stack.pop() {
		app.ui.node_mut(node).dirty.remove(Dirty::PAINT);
		let children = app.ui.children(node).to_vec();
		stack.extend(children);
	}
}

/// Extending a selection with the moving end repaints only the segment that
/// end added or dropped, while a selection moving to a disjoint range still
/// repaints both ranges whole.
#[test]
fn extending_a_selection_repaints_only_the_end_that_moved() {
	let mut app = app();
	let body = app.ui.body();
	let list = el(&mut app, body, Tag::Div);
	let texts: Vec<NodeId> = (0..40)
		.map(|i| {
			let row = el(&mut app, list, Tag::Div);
			app.ui.append_text(row, &format!("row-{i}"))
		})
		.collect();
	app.ui.update(0.0);

	let select = |app: &mut App, anchor: usize, focus: usize| {
		{
			let selection = Some(Selection {
				anchor: TextPos::new(&app.ui, texts[anchor], 0),
				focus:  TextPos::new(&app.ui, texts[focus], 0),
			});
			super::select::set_selection(&mut app.ui, selection);
		};
	};
	let marked = |app: &App, node: NodeId| app.ui.node(node).dirty.contains(Dirty::PAINT);

	select(&mut app, 2, 30);
	clear_paint(&mut app);

	select(&mut app, 2, 31);
	assert!(marked(&app, texts[30]), "the old focus's row is repainted");
	assert!(marked(&app, texts[31]), "the new focus's row is repainted");
	for (i, &text) in texts.iter().enumerate().take(25).skip(5) {
		assert!(!marked(&app, text), "row {i} is inside both ranges and unchanged");
	}

	clear_paint(&mut app);
	select(&mut app, 35, 38);
	assert!(marked(&app, texts[2]), "the disjoint old range is repainted whole");
	assert!(marked(&app, texts[15]), "the disjoint old range is repainted whole");
	assert!(marked(&app, texts[30]), "the disjoint old range is repainted whole");
	assert!(marked(&app, texts[35]), "the disjoint new range is repainted whole");
	assert!(marked(&app, texts[38]), "the disjoint new range is repainted whole");
}

/// Text re-rendered under a drag selection (a live view refreshing) takes
/// the selection's start with it: the drag selects nothing from then on.
#[test]
fn a_drag_whose_start_text_was_rerendered_selects_nothing() {
	let (mut app, first, second) = paragraphs_app();
	send(&mut app, down(1), Some(first));
	rerender(&mut app, first);
	send(&mut app, move_to(), Some(second));
	assert_eq!(selection_text(&app.ui), "");
}

/// Shift-click extends the selection from its anchor, or starts a new one
/// once the anchor's text was re-rendered away.
#[test]
fn shift_click_past_a_rerendered_anchor_starts_a_new_selection() {
	let (mut app, first, second) = paragraphs_app();
	send(&mut app, down(2), Some(first));
	send(&mut app, up(), Some(first));
	assert_eq!(selection_text(&app.ui), "first");
	rerender(&mut app, first);
	let shift_down = InputEvent::PointerDown {
		x:       1.0,
		y:       1.0,
		button:  PointerButton::Primary,
		clicks:  1,
		pointer: Pointer::MOUSE,
		mods:    Modifiers { shift: true, ..Modifiers::default() },
	};
	send(&mut app, shift_down, Some(second));
	send(&mut app, move_at(500.0, 1.0), Some(second));
	assert_eq!(selection_text(&app.ui), "second");
}

/// Dragging beside a block's nested blocks (a list item's indent, left of
/// its nested list) selects up to the nested line level with the pointer,
/// not back into the block's own first line.
#[test]
fn a_drag_beside_nested_blocks_selects_up_to_the_line_level_with_it() {
	let mut app = app();
	let errors = app.ui.add_sheet(
		"select.css",
		"html,body{margin:0;font:16px/20px sans-serif}p{margin:0}.nested{margin-left:40px}",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let item = el(&mut app, body, Tag::Div);
	app.ui.append_text(item, "head");
	let nested = el(&mut app, item, Tag::Div);
	app.ui.add_class(nested, "nested");
	for line in ["one", "two"] {
		let p = el(&mut app, nested, Tag::P);
		app.ui.append_text(p, line);
	}
	app.ui.update(0.0);
	send_real(&mut app, InputEvent::PointerDown {
		x:       1.0,
		y:       10.0,
		button:  PointerButton::Primary,
		clicks:  1,
		pointer: Pointer::MOUSE,
		mods:    Modifiers::default(),
	});
	send_real(&mut app, move_at(5.0, 50.0));
	assert_eq!(app.ui.input.hovered, Some(item), "the pointer is over the item, not its text");
	// No serializer: one line break between the lines.
	assert_eq!(selection_text(&app.ui), "head\none");
}

/// A pointer selection whose anchor lies in a `user-select: contain` block
/// stays inside it even when the drag leaves the block; a drag that starts
/// outside every contain root still reaches into one.
#[test]
fn a_contain_selection_stays_in_its_block() {
	let mut app = app();
	let errors = app.ui.add_sheet(
		"select.css",
		"html,body{margin:0;font:16px/20px sans-serif}p{margin:0}.contain{user-select:contain}",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let a = el(&mut app, body, Tag::P);
	app.ui.add_class(a, "contain");
	app.ui.append_text(a, "alpha");
	let b = el(&mut app, body, Tag::P);
	app.ui.append_text(b, "beta");
	app.ui.update(0.0);

	// A press at A's start dragged down past B's text ends at A's end.
	send_real(&mut app, InputEvent::PointerDown {
		x:       1.0,
		y:       10.0,
		button:  PointerButton::Primary,
		clicks:  1,
		pointer: Pointer::MOUSE,
		mods:    Modifiers::default(),
	});
	send_real(&mut app, move_at(300.0, 30.0));
	assert_eq!(selection_text(&app.ui), "alpha", "no text of B");
	send_real(&mut app, InputEvent::PointerUp {
		x:       300.0,
		y:       30.0,
		button:  PointerButton::Primary,
		pointer: Pointer::MOUSE,
		mods:    Modifiers::default(),
	});

	// A press in B dragged up over A selects into A: containment binds only
	// selections that start inside it.
	send_real(&mut app, InputEvent::PointerDown {
		x:       5.0,
		y:       30.0,
		button:  PointerButton::Primary,
		clicks:  1,
		pointer: Pointer::MOUSE,
		mods:    Modifiers::default(),
	});
	send_real(&mut app, move_at(1.0, 10.0));
	let text = selection_text(&app.ui);
	assert!(text.contains("alpha"), "selected into A: {text:?}");
}

/// A selected list copies one item per line, each headed by its marker
/// (laid out apart from the item's text), a nested list's items too,
/// indented by their parent item's marker.
#[test]
fn a_copied_list_keeps_each_marker_on_its_items_line() {
	let mut app = app();
	let body = app.ui.body();
	let ol = el(&mut app, body, Tag::Ol);
	let first = el(&mut app, ol, Tag::Li);
	app.ui.append_text(first, "one");
	let ul = el(&mut app, first, Tag::Ul);
	let nested = el(&mut app, ul, Tag::Li);
	app.ui.append_text(nested, "nested");
	let second = el(&mut app, ol, Tag::Li);
	app.ui.append_text(second, "two");
	app.ui.update(0.0);
	let doc = &app.ui;
	let marker = doc.node(first).children[0];
	let start = doc.node(marker).children[0];
	let end = *doc.node(second).children.last().expect("item text");
	{
		let selection = Some(Selection {
			anchor: TextPos::new(&app.ui, start, 0),
			focus:  TextPos::new(&app.ui, end, 3),
		});
		super::select::set_selection(&mut app.ui, selection);
	};
	assert_eq!(selection_text(&app.ui), "1. one\n   \u{25e6} nested\n2. two");
}

/// Selects from the start of `from`'s first text node to the end of `to`'s
/// last one.
fn select_between(app: &mut App, from: NodeId, to: NodeId) {
	let start = app.ui.children(from)[0];
	let end = *app.ui.children(to).last().expect("text");
	let len = app.ui.text_content(end).len();
	{
		let selection = Some(Selection {
			anchor: TextPos::new(&app.ui, start, 0),
			focus:  TextPos::new(&app.ui, end, len),
		});
		super::select::set_selection(&mut app.ui, selection);
	};
}

/// A selected table copies as tab-separated values: a tab between a row's
/// cells (one per empty cell skipped too, keeping columns aligned), a line
/// per row, a cell's blocks joined by a space.
#[test]
fn a_copied_table_is_tab_separated_rows() {
	let mut app = app();
	let body = app.ui.body();
	let before = el(&mut app, body, Tag::P);
	app.ui.append_text(before, "intro");
	let table = el(&mut app, body, Tag::Table);
	let rows = [["a", "b", "c"], ["", "2", "3"], ["x", "", "z"]];
	let mut cells = Vec::new();
	for row in rows {
		let tr = el(&mut app, table, Tag::Tr);
		for text in row {
			let td = el(&mut app, tr, Tag::Td);
			if !text.is_empty() {
				app.ui.append_text(td, text);
			}
			cells.push(td);
		}
	}
	let two = el(&mut app, cells[4], Tag::P);
	app.ui.append_text(two, "more");
	let after = el(&mut app, body, Tag::P);
	app.ui.append_text(after, "outro");
	app.ui.update(0.0);
	select_between(&mut app, cells[0], cells[8]);
	assert_eq!(selection_text(&app.ui), "a\tb\tc\n\t2 more\t3\nx\t\tz");
	select_between(&mut app, before, after);
	assert_eq!(selection_text(&app.ui), "intro\na\tb\tc\n\t2 more\t3\nx\t\tz\noutro");
}

/// A serializer sets blocks apart by blank lines, and a `::before` it calls
/// a marker heads its item's line (indenting nested items) like a
/// `::marker`.
#[test]
fn a_selection_serializer_spaces_blocks_and_names_markers() {
	/// Paragraphs apart; every `::before` a marker.
	struct Spaced;
	impl super::SelectionSerializer for Spaced {
		fn spaced(&self, doc: &Document, node: NodeId) -> bool {
			doc.node(node).tag() == Some(Tag::P)
		}

		fn before_is_marker(&self, _doc: &Document, _before: NodeId) -> bool {
			true
		}
	}
	let mut app = app();
	let errors = app.ui.add_sheet(
		"list.css",
		"html,body{margin:0;font:16px/20px \
		 sans-serif}p{margin:0}ul{list-style:none;padding-left:0;margin:0}li{position:relative;\
		 padding-left:16px}li::before{content:'-';position:absolute;left:0;top:0}ul ul \
		 li::before{content:'+'}",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let p = el(&mut app, body, Tag::P);
	app.ui.append_text(p, "intro");
	let ul = el(&mut app, body, Tag::Ul);
	let li = el(&mut app, ul, Tag::Li);
	let t = el(&mut app, li, Tag::Div);
	app.ui.append_text(t, "one");
	let nested = el(&mut app, li, Tag::Ul);
	let inner = el(&mut app, nested, Tag::Li);
	let last = el(&mut app, inner, Tag::Div);
	app.ui.append_text(last, "two");
	app.ui.update(0.0);
	select_between(&mut app, p, last);
	assert_eq!(
		selection_text(&app.ui),
		"intro\n-\none\n+\ntwo",
		"plain: a `::before` is a line of its own"
	);
	app.ui.set_selection_serializer(Some(Rc::new(Spaced)));
	assert_eq!(selection_text(&app.ui), "intro\n\n- one\n  + two");
}

/// A selection reaching into an element copying its source copies what the
/// source gives for the selection's ends in it (`None` for one outside),
/// set apart from the text around it by a blank line.
#[test]
fn an_element_copying_its_source_copies_it_as_a_block() {
	/// The ends it is given, as offsets in their text nodes.
	struct Ends;
	impl SourceCopy for Ends {
		fn copy(
			&self,
			_doc: &Document,
			from: Option<TextPos>,
			to: Option<TextPos>,
		) -> Option<String> {
			let end =
				|pos: Option<TextPos>| pos.map_or_else(|| "out".to_owned(), |p| p.offset.to_string());
			Some(format!("[{}..{}]", end(from), end(to)))
		}
	}
	let mut app = app();
	let body = app.ui.body();
	let before = el(&mut app, body, Tag::P);
	app.ui.append_text(before, "intro");
	let wrapper = el(&mut app, body, Tag::Div);
	let region = el(&mut app, wrapper, Tag::Div);
	let one = el(&mut app, region, Tag::P);
	app.ui.append_text(one, "one");
	let two = el(&mut app, region, Tag::P);
	app.ui.append_text(two, "two");
	let after = el(&mut app, body, Tag::P);
	app.ui.append_text(after, "outro");
	app.ui.set_copy_source(region, Some(Rc::new(Ends)));
	app.ui.update(0.0);
	select_between(&mut app, before, after);
	assert_eq!(selection_source(&app.ui), "intro\n\n[out..out]\n\noutro");
	// Plain copying gives what is drawn.
	assert_eq!(selection_text(&app.ui), "intro\n\none\ntwo\n\noutro");
	select_between(&mut app, one, after);
	assert_eq!(selection_source(&app.ui), "[0..out]\n\noutro");
	select_between(&mut app, before, two);
	assert_eq!(selection_source(&app.ui), "intro\n\n[out..3]");

	app.ui.set_style(wrapper, "display:none");
	app.ui.update(0.0);
	select_between(&mut app, before, after);
	assert_eq!(selection_text(&app.ui), "intro\noutro");
	assert_eq!(selection_source(&app.ui), "intro\noutro");
}

#[test]
fn copying_across_a_collapsed_list_skips_its_stored_rows() {
	let mut app = app();
	let body = app.ui.body();
	let before = el(&mut app, body, Tag::P);
	app.ui.append_text(before, "intro");
	let wrapper = el(&mut app, body, Tag::Div);
	let rows = el(&mut app, wrapper, Tag::Div);
	app.ui
		.set_uniform_items(rows, crate::ItemSelection::Stored, 1, 24.0);
	let after = el(&mut app, body, Tag::P);
	app.ui.append_text(after, "outro");
	app.ui.update(0.0);
	select_between(&mut app, before, after);
	app.ui.update(0.0);
	app.ui.set_item_text(rows, 0, Rc::from("cached"), false);
	assert_eq!(selection_text(&app.ui), "intro\ncached\noutro");

	app.ui.set_style(wrapper, "display:none");
	app.ui.update(0.0);
	assert_eq!(selection_text(&app.ui), "intro\noutro");
	assert_eq!(selection_source(&app.ui), "intro\noutro");
}

/// The stored text of a list's unmounted rows copies where its mounted rows'
/// text does: only while the nearest `user-select` around them allows it.
#[test]
fn stored_rows_copy_only_from_a_selectable_list() {
	for (outer, list, copied) in [
		("", "", true),
		("", "user-select:none", false),
		("user-select:none", "", false),
		("user-select:none", "user-select:text", true),
		("user-select:text", "user-select:none", false),
	] {
		let mut app = app();
		let body = app.ui.body();
		let before = el(&mut app, body, Tag::P);
		app.ui.append_text(before, "intro");
		let wrapper = el(&mut app, body, Tag::Div);
		app.ui.set_style(wrapper, outer);
		let rows = el(&mut app, wrapper, Tag::Div);
		app.ui.set_style(rows, list);
		app.ui
			.set_uniform_items(rows, crate::ItemSelection::Stored, 300, 24.0);
		let mounted: Vec<_> = (0..2)
			.map(|i| {
				let row = el(&mut app, rows, Tag::Div);
				app.ui.append_text(row, &format!("row {i}"));
				row
			})
			.collect();
		app.ui.set_mounted_items(rows, 0, &mounted);
		let after = el(&mut app, body, Tag::P);
		app.ui.append_text(after, "outro");
		app.ui.update(0.0);
		select_between(&mut app, before, after);
		app.ui.update(0.0);
		let missing = app.ui.missing_item_texts(rows);
		assert!(missing.contains(&299), "{missing:?}");
		for i in missing {
			app.ui
				.set_item_text(rows, i, Rc::from(format!("row {i}")), false);
		}
		let expected = if copied {
			let rows: Vec<_> = (0..300).map(|i| format!("row {i}")).collect();
			format!("intro\n{}\noutro", rows.join("\n"))
		} else {
			"intro\noutro".to_owned()
		};
		assert_eq!(selection_text(&app.ui), expected, "{outer:?} around {list:?}");
	}
}

/// A selection covering a typeset formula (an `svg` with no text) copies
/// its copy text in place: inline within its line, a block formula on a
/// line of its own; one covering an element with text copies its copy text
/// for all of it, one ending inside it its text.
#[test]
fn a_copied_formula_is_its_source() {
	let mut app = app();
	let errors = app.ui.add_sheet("math.css", ".block{ display:block }");
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let p = el(&mut app, body, Tag::P);
	app.ui.append_text(p, "area ");
	let inline = el(&mut app, p, Tag::Svg);
	app.ui.set_copy_text(inline, Some("$\\pi r^2$".into()));
	app.ui.set_style(inline, "width:20px;height:10px");
	app.ui.append_text(p, " here");
	let display = el(&mut app, body, Tag::Div);
	let block = el(&mut app, display, Tag::Svg);
	app.ui.add_class(block, "block");
	app.ui.set_copy_text(block, Some("$$e^{i\\pi}$$".into()));
	app.ui.set_style(block, "width:20px;height:10px");
	let after = el(&mut app, body, Tag::P);
	app.ui.append_text(after, "done");
	app.ui.update(0.0);
	select_between(&mut app, p, after);
	assert_eq!(selection_text(&app.ui), "area $\\pi r^2$ here\n$$e^{i\\pi}$$\ndone");
	app.ui.set_copy_text(after, Some("[done]".into()));
	select_between(&mut app, p, after);
	assert_eq!(
		selection_text(&app.ui),
		"area $\\pi r^2$ here\n$$e^{i\\pi}$$\ndone",
		"the selection ends inside it"
	);
	app.ui.set_copy_text(display, Some("[formula]".into()));
	assert_eq!(selection_text(&app.ui), "area $\\pi r^2$ here\n[formula]\ndone");
}

/// Selecting a whole element or paragraph takes the formulas at its ends,
/// inline or a block of their own, with a handle beside them; and a paragraph
/// the chips at its ends, from inside one too.
#[test]
fn selecting_the_whole_takes_the_formulas_at_its_ends() {
	let mut app = app();
	let sheet = ".block{ display:block } .chip{ display:inline-block }";
	let errors = app.ui.add_sheet("math.css", sheet);
	assert!(errors.is_empty(), "{errors:?}");
	let formula = |app: &mut App, parent: NodeId, tex: &str| {
		let svg = el(app, parent, Tag::Svg);
		app.ui.set_copy_text(svg, Some(tex.into()));
		app.ui.set_style(svg, "width:20px;height:10px");
		svg
	};
	let body = app.ui.body();
	let message = el(&mut app, body, Tag::Div);
	let p = el(&mut app, message, Tag::P);
	formula(&mut app, p, "$r$");
	let text = app.ui.append_text(p, " gives the area ");
	formula(&mut app, p, "$\\pi r^2$");
	let display = el(&mut app, message, Tag::Div);
	let block = formula(&mut app, display, "$$E = mc^2$$");
	app.ui.add_class(block, "block");
	app.ui.host.caps.selection_handles = crate::SelectionHandles::Lollipop;
	app.ui.update(0.0);
	super::handles::pressed(&mut app.ui, true);
	app.ui
		.select_text(TextPos::new(&app.ui, text, 1), TextPos::new(&app.ui, text, 6));
	assert_eq!(selection_text(&app.ui), "gives");

	let paragraph = "$r$ gives the area $\\pi r^2$";
	for _ in 0..2 {
		app.ui.select_paragraphs();
		assert_eq!(selection_text(&app.ui), paragraph);
		assert_eq!(super::handles::ends_shown(&app.ui), [true, true]);
	}
	let all = format!("{paragraph}\n$$E = mc^2$$");
	app.ui.select_all_in(message);
	assert_eq!(selection_text(&app.ui), all);
	assert_eq!(super::handles::ends_shown(&app.ui), [true, true]);
	app.ui.select_paragraphs();
	assert_eq!(selection_text(&app.ui), all, "the block formula is a paragraph of its own");

	let p = el(&mut app, body, Tag::P);
	let text = app.ui.append_text(p, "see ");
	let chip = el(&mut app, p, Tag::Code);
	app.ui.add_class(chip, "chip");
	let name = app.ui.append_text(chip, "main.rs");
	app.ui.update(16.0);
	for node in [text, name] {
		app.ui
			.select_text(TextPos::new(&app.ui, node, 0), TextPos::new(&app.ui, node, 2));
		app.ui.select_paragraphs();
		assert_eq!(selection_text(&app.ui), "see main.rs");
	}
}

/// Selecting a whole element starts and ends at displayed text, with a
/// handle at both ends, whatever a closed fold holds before or after it.
#[test]
fn selecting_the_whole_leaves_out_undisplayed_ends() {
	let mut app = app();
	let body = app.ui.body();
	let message = el(&mut app, body, Tag::Div);
	for (text, folded) in [("before", true), ("one", false), ("two", false), ("after", true)] {
		let block = el(&mut app, message, Tag::Div);
		if folded {
			app.ui.set_style(block, "display:none");
		}
		let p = el(&mut app, block, Tag::P);
		app.ui.append_text(p, text);
	}
	app.ui.host.caps.selection_handles = crate::SelectionHandles::Lollipop;
	app.ui.update(0.0);
	super::handles::pressed(&mut app.ui, true);
	app.ui.select_all_in(message);
	assert_eq!(selection_text(&app.ui), "one\ntwo");
	assert_eq!(super::handles::ends_shown(&app.ui), [true, true]);
}

/// An element's marks copy around all of its text, wherever the selection
/// ends, and on a side the selection runs out of; a part selected within it
/// copies without them.
#[test]
fn a_marked_element_copies_the_marks_the_selection_reaches() {
	let mut app = app();
	let body = app.ui.body();
	let p = el(&mut app, body, Tag::P);
	app.ui.append_text(p, "run ");
	let code = el(&mut app, p, Tag::Code);
	app.ui.append_text(code, "fmt");
	app.ui
		.set_copy_marks(code, Some(CopyMarks { open: "`` ".into(), close: " ``".into() }));
	app.ui.append_text(p, " now");
	app.ui.update(0.0);
	let before = app.ui.children(p)[0];
	let text = app.ui.children(code)[0];
	let after = app.ui.children(p)[2];
	for (from, to, copied) in [
		((text, 0), (text, 3), "`` fmt ``"),
		((text, 0), (text, 2), "fm"),
		((text, 1), (text, 3), "mt"),
		((before, 0), (after, 4), "run `` fmt `` now"),
		((before, 0), (text, 3), "run `` fmt ``"),
		((before, 0), (text, 2), "run `` fm"),
		((text, 0), (after, 4), "`` fmt `` now"),
		((text, 1), (after, 4), "mt `` now"),
	] {
		let selection = Selection {
			anchor: TextPos::new(&app.ui, from.0, from.1),
			focus:  TextPos::new(&app.ui, to.0, to.1),
		};
		super::select::set_selection(&mut app.ui, Some(selection));
		assert_eq!(selection_text(&app.ui), copied);
	}
}

/// Text an element paints itself takes part in the document selection: a
/// selection from the prose before it into it copies the prose and its text
/// up to the end there, one across it copies it whole between the prose,
/// the element highlights what is selected of it until the selection goes,
/// and a point over it is a position at its offset there.
#[test]
fn a_selection_runs_through_painted_text() {
	/// Lines painted as one string, offsets its bytes; logs what it shows.
	struct Lines(Rc<std::cell::RefCell<Vec<Option<(usize, usize)>>>>);
	const TEXT: &str = "a.txt\nb.txt";
	impl PaintedText for Lines {
		fn end(&self) -> usize {
			TEXT.len()
		}

		fn offset_at(&self, _doc: &Document, _pos: crate::gfx::Vec2) -> usize {
			2
		}

		fn word(&self, at: usize) -> (usize, usize) {
			(at, at)
		}

		fn line(&self, _at: usize) -> (usize, usize) {
			(0, TEXT.len())
		}

		fn text(&self, from: usize, to: usize) -> String {
			TEXT[from..to].to_owned()
		}

		fn rects(&self, _doc: &Document) -> Vec<crate::gfx::Rect> {
			Vec::new()
		}

		fn show(&self, _doc: &mut Document, range: Option<(usize, usize)>) {
			self.0.borrow_mut().push(range);
		}
	}
	let mut app = app();
	let body = app.ui.body();
	let before = el(&mut app, body, Tag::P);
	app.ui.append_text(before, "$ ls");
	let host = el(&mut app, body, Tag::Div);
	app.ui.set_style(host, "height:40px");
	let shown = Rc::new(std::cell::RefCell::new(Vec::new()));
	app.ui
		.set_painted_text(host, Some(Rc::new(Lines(Rc::clone(&shown)))));
	let after = el(&mut app, body, Tag::P);
	app.ui.append_text(after, "done");
	app.ui.update(0.0);
	let anchor = TextPos::new(&app.ui, app.ui.children(before)[0], 0);
	let focus = TextPos::new(&app.ui, host, 8);
	super::select::set_selection(&mut app.ui, Some(Selection { anchor, focus }));
	assert_eq!(selection_text(&app.ui), "$ ls\na.txt\nb.");
	assert_eq!(shown.borrow().last(), Some(&Some((0, 8))));
	select_between(&mut app, before, after);
	assert_eq!(selection_text(&app.ui), "$ ls\na.txt\nb.txt\ndone");
	assert_eq!(shown.borrow().last(), Some(&Some((0, TEXT.len()))));
	app.ui.clear_selection();
	assert_eq!(shown.borrow().last(), Some(&None));
	let r = app.ui.rect_now(host).raw();
	let at = app
		.ui
		.text_position_at(crate::gfx::Vec2::new(r.x + 5.0, r.y + 5.0));
	assert_eq!(at, Some(TextPos::new(&app.ui, host, 2)));
}

/// A laid-out app with one `.g` element in `<body>`, styled by `css`.
fn grip_app(css: &str) -> (App, NodeId) {
	let mut app = app();
	let errors = app
		.ui
		.add_sheet("grip.css", &format!("html,body{{margin:0}}{css}"));
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let grip = el(&mut app, body, Tag::Div);
	app.ui.add_class(grip, "g");
	app.ui.update(0.0);
	(app, grip)
}

/// Sends `event` hit tested against the laid-out document.
fn send_real(app: &mut App, event: InputEvent) -> bool {
	handle(app, event, &crate::paint::hits)
}

fn move_at(x: f32, y: f32) -> InputEvent {
	InputEvent::PointerMove { x, y, pointer: Pointer::MOUSE, mods: Modifiers::default() }
}

#[test]
fn every_css_cursor_keyword_reaches_the_host() {
	for &cursor in Cursor::ALL {
		let (mut app, _) = grip_app(&format!(".g{{height:20px;cursor:{}}}", cursor.name()));
		send_real(&mut app, move_at(5.0, 5.0));
		assert_eq!(app.ui.input.cursor, cursor, "cursor:{}", cursor.name());
	}
}

#[test]
fn a_generated_grip_strip_shows_its_own_cursor() {
	// The git inspector's edge: a zero-width host whose `::before` is the hit
	// strip either side of it.
	let (mut app, grip) = grip_app(
		".g{position:absolute;left:100px;top:0;width:0;height:100px;cursor:default}.\
		 g::before{content:\"\";position:absolute;top:0;bottom:0;left:-3px;width:7px;cursor:\
		 col-resize}",
	);
	send_real(&mut app, move_at(98.0, 50.0));
	assert_eq!(app.ui.input.hovered, Some(grip), "events go to the host");
	assert_eq!(app.ui.input.cursor, Cursor::ColResize);
	send_real(&mut app, move_at(120.0, 50.0));
	assert_eq!(app.ui.input.cursor, Cursor::Default, "off the strip");
}

#[test]
fn a_captured_resize_keeps_its_cursor_until_release() {
	let (mut app, grip) = grip_app(".g{width:7px;height:100px;cursor:row-resize}");
	app.ui
		.on(grip, EventKind::PointerDown, |doc: &mut Document, event: &mut Event| {
			doc.set_pointer_capture(event.current);
		});
	let press = |x, y| InputEvent::PointerDown {
		x,
		y,
		button: PointerButton::Primary,
		clicks: 1,
		pointer: Pointer::MOUSE,
		mods: Modifiers::default(),
	};
	send_real(&mut app, press(3.0, 50.0));
	assert_eq!(app.ui.input.cursor, Cursor::RowResize);
	send_real(&mut app, move_at(300.0, 400.0));
	assert_eq!(app.ui.input.cursor, Cursor::RowResize, "dragged off the grip");
	send_real(&mut app, InputEvent::PointerLeave);
	assert_eq!(app.ui.input.cursor, Cursor::RowResize, "dragged out of the window");
	send_real(&mut app, InputEvent::PointerUp {
		x:       300.0,
		y:       -20.0,
		button:  PointerButton::Primary,
		pointer: Pointer::MOUSE,
		mods:    Modifiers::default(),
	});
	assert_eq!(app.ui.input.cursor, Cursor::Default, "released off the grip");
}

#[test]
fn a_restyled_cursor_shows_under_a_still_pointer() {
	// A view switching its cursor on a modifier (a ⌘-hovered link's hand).
	let (mut app, grip) = grip_app(".g{height:20px;cursor:text}.g.link{cursor:pointer}");
	send_real(&mut app, move_at(5.0, 5.0));
	assert_eq!(app.ui.input.cursor, Cursor::Text);
	app.ui.add_class(grip, "link");
	app.ui.update(0.0);
	update_hover(&mut app, &crate::paint::hits);
	assert_eq!(app.ui.input.cursor, Cursor::Pointer);
}

#[test]
fn a_set_cursor_beats_css_under_a_still_pointer_until_cleared() {
	let (mut app, grip) = grip_app(".g{height:20px;cursor:text}");
	send_real(&mut app, move_at(5.0, 5.0));
	app.ui.set_cursor(grip, Some(Cursor::Grab));
	update_hover(&mut app, &crate::paint::hits);
	assert_eq!(app.ui.input.cursor, Cursor::Grab);
	app.ui.set_cursor(grip, None);
	update_hover(&mut app, &crate::paint::hits);
	assert_eq!(app.ui.input.cursor, Cursor::Text, "back to CSS");
}

/// A laid-out document for hover aim: a 400×400 `.box` holding a `.pill`
/// whose hover reveals the `-stencil-aim` `.x` 20px off its top-left corner,
/// a `.mid` on the diagonal between them and an `.other` below. Returns
/// `[box, pill, x, mid, other]`.
fn aim_app() -> (App, [NodeId; 5]) {
	let mut app = app();
	let errors = app.ui.add_sheet(
		"aim.css",
		"html,body{margin:0}
		.box{position:absolute;left:0;top:0;width:400px;height:400px}
		.box>*{position:absolute}
		.pill{left:100px;top:100px;width:200px;height:40px}
		.x{left:60px;top:60px;width:20px;height:20px;pointer-events:none;-stencil-aim:auto}
		.pill:hover+.x,.x:hover{pointer-events:auto}
		.mid{left:84px;top:84px;width:8px;height:8px}
		.other{left:100px;top:280px;width:200px;height:40px}",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let boxed = el(&mut app, body, Tag::Div);
	app.ui.add_class(boxed, "box");
	let [pill, x, mid, other] = ["pill", "x", "mid", "other"].map(|class| {
		let node = el(&mut app, boxed, Tag::Div);
		app.ui.add_class(node, class);
		node
	});
	app.ui.update(16.0);
	(app, [boxed, pill, x, mid, other])
}

/// Moves the pointer to `(x, y)` over the laid-out document, then restyles
/// as the next frame would, the clock standing still.
fn aim_to(app: &mut App, x: f32, y: f32) {
	send_real(app, move_at(x, y));
	let now = app.ui.now;
	app.ui.update(now);
}

#[test]
fn hover_holds_on_the_way_to_what_it_revealed() {
	let (mut app, [_, pill, x, mid, _]) = aim_app();
	log(&mut app, mid, EventKind::PointerEnter, "enter mid");
	log(&mut app, mid, EventKind::PointerMove, "move mid");
	log(&mut app, pill, EventKind::PointerLeave, "leave pill");
	aim_to(&mut app, 150.0, 120.0);
	assert_eq!(app.ui.input.hovered, Some(pill));
	aim_to(&mut app, 95.0, 95.0);
	assert_eq!(app.ui.input.hovered, Some(pill), "the gap toward the × keeps the pill hovered");
	assert!(state(&app, pill, ElementState::HOVER));
	aim_to(&mut app, 90.0, 90.0);
	assert_eq!(app.ui.input.hovered, Some(pill), "crossing another element on the way");
	assert!(app.log.is_empty(), "what it crosses sees nothing: {:?}", app.log);
	aim_to(&mut app, 70.0, 70.0);
	assert_eq!(app.ui.input.hovered, Some(x), "arrived");
	assert!(!state(&app, pill, ElementState::HOVER));
	assert_eq!(app.log, ["leave pill"]);
	assert_eq!(app.ui.input.aim_due(), None);
}

#[test]
fn a_hover_aim_lets_go_when_the_pointer_turns_away_or_dawdles() {
	let (mut app, [boxed, pill, _, _, other]) = aim_app();
	aim_to(&mut app, 150.0, 120.0);
	aim_to(&mut app, 150.0, 145.0);
	assert_eq!(app.ui.input.hovered, Some(boxed), "leaving away from the × holds nothing");

	aim_to(&mut app, 150.0, 120.0);
	aim_to(&mut app, 95.0, 95.0);
	assert_eq!(app.ui.input.hovered, Some(pill));
	aim_to(&mut app, 95.0, 200.0);
	assert_eq!(app.ui.input.hovered, Some(boxed), "turning out of the triangle lets go");

	aim_to(&mut app, 150.0, 120.0);
	aim_to(&mut app, 95.0, 95.0);
	let due = app.ui.input.aim_due().expect("held");
	assert_eq!(due, app.ui.now + tuning().aim_ms);
	assert!(app.ui.next_timer_due().is_some_and(|at| at <= due), "the driver wakes for it");
	aim_to(&mut app, 95.0, 95.0);
	assert_eq!(app.ui.input.aim_due(), Some(due), "no headway, no more patience");
	app.ui.update(due - 1.0);
	assert!(!update_hover(&mut app, &crate::paint::hits), "still patient");
	assert_eq!(app.ui.input.hovered, Some(pill));
	app.ui.update(due);
	assert!(update_hover(&mut app, &crate::paint::hits));
	assert_eq!(app.ui.input.hovered, Some(boxed), "a pointer resting short of the × lets go");
	assert_eq!(app.ui.input.aim_due(), None);

	aim_to(&mut app, 150.0, 300.0);
	assert_eq!(app.ui.input.hovered, Some(other));
	aim_to(&mut app, 95.0, 275.0);
	assert_eq!(app.ui.input.hovered, Some(boxed), "the × hidden: nothing to aim for");
}

#[test]
fn a_linked_overlay_holds_hover_on_its_host() {
	let (mut app, host) = grip_app(
		".g{position:absolute;left:0;top:0;width:100px;height:30px}
		.card{position:absolute;left:0;top:200px;width:200px;height:100px}",
	);
	let body = app.ui.body();
	let card = el(&mut app, body, Tag::Div);
	app.ui.add_class(card, "card");
	app.ui.update(16.0);
	aim_to(&mut app, 50.0, 15.0);
	aim_to(&mut app, 50.0, 40.0);
	assert_ne!(app.ui.input.hovered, Some(host), "unlinked: nothing to aim for");

	app.ui.set_aim_host(card, Some(host));
	aim_to(&mut app, 50.0, 15.0);
	aim_to(&mut app, 50.0, 40.0);
	assert_eq!(app.ui.input.hovered, Some(host), "on the way to its card");
	aim_to(&mut app, 50.0, 120.0);
	assert_eq!(app.ui.input.hovered, Some(host));
	aim_to(&mut app, 50.0, 210.0);
	assert_eq!(app.ui.input.hovered, Some(card), "arrived");

	app.ui.set_aim_host(card, None);
	aim_to(&mut app, 50.0, 15.0);
	aim_to(&mut app, 50.0, 40.0);
	assert_ne!(app.ui.input.hovered, Some(host), "unlinked again");
}

#[test]
fn a_custom_cursor_names_its_fallback_and_prints_its_id_and_angle() {
	let id = crate::register_cursor(crate::CursorImage {
		svg:      "<rect width='4' height='4'/>",
		hotspot:  stencil_math::Vec2::new(2.0, 2.0),
		size:     4,
		shadow:   false,
		fallback: Cursor::Crosshair,
	});
	let cursor = Cursor::Custom { id, angle: 45 };
	assert_eq!(cursor.keyword(), Cursor::Crosshair);
	assert_eq!(cursor.name(), "crosshair");
	assert!(cursor.to_string().ends_with(", 45deg)"), "{cursor}");
	let nested = crate::register_cursor(crate::CursorImage { fallback: cursor, ..id.image() });
	let nested = Cursor::Custom { id: nested, angle: 0 };
	assert_eq!(nested.keyword(), Cursor::Default, "a custom fallback falls back to the arrow");
}

#[test]
fn programmatic_scrolls_land_on_mandatory_snap_positions() {
	let (mut app, s, items) = scroller_app(
		".s{scroll-snap-type:y \
		 mandatory}.i{scroll-snap-align:center}.pad{padding-top:40px;height:60px}.c{height:10px}",
	);
	app.ui.scroll_to(s, 0.0, 240.0, ScrollBehavior::Instant);
	assert_eq!(scroll_top(&app, s), 200.0);
	app.ui.scroll_to(s, 0.0, 260.0, ScrollBehavior::Smooth);
	run_frames(&mut app, 0.0);
	assert_eq!(scroll_top(&app, s), 300.0);
	app.ui.add_class(items[7], "pad");
	let inner = el(&mut app, items[7], Tag::Div);
	app.ui.add_class(inner, "c");
	app.ui.scroll_into_view(inner, ScrollBlock::Start);
	assert_eq!(scroll_top(&app, s), 700.0, "scrollIntoView (740) lands on a snap position too");
}

/// Logs `kind` events reaching `node` as `label`, with `detail` of them.
fn log_with(
	app: &mut App,
	node: NodeId,
	kind: EventKind,
	label: &'static str,
	detail: fn(&Event) -> String,
) {
	app.ui
		.on(node, kind, move |doc: &mut Document, event: &mut Event| {
			let detail = detail(event);
			push_log(
				doc,
				if detail.is_empty() {
					label.to_owned()
				} else {
					format!("{label} {detail}")
				},
			);
		});
}

fn pointer_detail(event: &Event) -> String {
	let p = event.pointer;
	format!("{:?}#{} {} {:?}", p.kind, p.id, p.pressure, event.button)
}

#[test]
fn pointer_events_carry_their_pointer_and_mouse_pressure() {
	let mut app = app();
	let body = app.ui.body();
	let button = el(&mut app, body, Tag::Button);
	for (kind, label) in [
		(EventKind::PointerMove, "move"),
		(EventKind::PointerDown, "down"),
		(EventKind::PointerUp, "up"),
		(EventKind::Click, "click"),
	] {
		log_with(&mut app, button, kind, label, pointer_detail);
	}
	send(&mut app, move_to(), Some(button));
	send(&mut app, down(1), Some(button));
	send(&mut app, move_to(), Some(button));
	send(&mut app, up(), Some(button));
	assert_eq!(app.log, [
		"move Mouse#1 0 Primary",
		"down Mouse#1 0.5 Primary",
		"move Mouse#1 0.5 Primary",
		"up Mouse#1 0 Primary",
		"click Mouse#1 0 Primary",
	]);

	app.log.clear();
	let pen = Pointer {
		kind:       PointerType::Pen,
		id:         7,
		pressure:   0.3,
		tilt:       gfx::Vec2::new(10.0, -5.0),
		primary:    true,
		eraser:     false,
		activating: false,
	};
	let mods = Modifiers::default();
	let at = |pointer| InputEvent::PointerDown {
		x: 1.0,
		y: 1.0,
		button: PointerButton::Primary,
		clicks: 1,
		pointer,
		mods,
	};
	app.ui
		.on(button, EventKind::PointerDown, move |_: &mut Document, event: &mut Event| {
			assert_eq!(event.pointer, pen, "tilt and primary pass through");
		});
	send(&mut app, at(pen), Some(button));
	send(
		&mut app,
		InputEvent::PointerUp { x: 1.0, y: 1.0, button: PointerButton::Primary, pointer: pen, mods },
		Some(button),
	);
	assert_eq!(app.log, [
		"down Pen#7 0.3 Primary",
		"up Pen#7 0.3 Primary",
		"click Pen#7 0.3 Primary"
	]);
}

#[test]
fn pointer_cancel_ends_the_press_without_release_or_click() {
	let mut app = app();
	let body = app.ui.body();
	let button = el(&mut app, body, Tag::Button);
	let label = el(&mut app, button, Tag::Span);
	for (kind, name) in [
		(EventKind::PointerCancel, "cancel"),
		(EventKind::PointerUp, "up"),
		(EventKind::Click, "click"),
	] {
		log_with(&mut app, button, kind, name, pointer_detail);
	}
	let pen = Pointer { kind: PointerType::Pen, id: 7, ..Pointer::MOUSE };
	let press = InputEvent::PointerDown {
		x:       4.0,
		y:       6.0,
		button:  PointerButton::Primary,
		clicks:  1,
		pointer: pen,
		mods:    Modifiers::default(),
	};
	send(&mut app, press, Some(label));
	assert!(state(&app, button, ElementState::ACTIVE));
	assert_eq!(app.ui.input.pressed_pointer(), Some((pen, gfx::Vec2::new(4.0, 6.0))));
	assert!(!send(&mut app, InputEvent::PointerCancel { id: 9 }, Some(label)), "another pointer");
	assert!(app.ui.input.pressed().is_some());

	send(&mut app, InputEvent::PointerCancel { id: 7 }, Some(label));
	assert_eq!(app.log, ["cancel Pen#7 0 Primary"], "at the capture target, bubbling");
	assert!(!state(&app, button, ElementState::ACTIVE));
	assert_eq!(app.ui.input.pressed(), None);
}

#[test]
fn a_press_whose_release_never_came_is_canceled_by_the_next_press() {
	let mut app = app();
	let body = app.ui.body();
	let a = el(&mut app, body, Tag::Div);
	let b = el(&mut app, body, Tag::Div);
	for (node, labels) in [(a, ["a down", "a cancel", "a up"]), (b, ["b down", "b cancel", "b up"])]
	{
		let kinds = [EventKind::PointerDown, EventKind::PointerCancel, EventKind::PointerUp];
		for (kind, label) in kinds.into_iter().zip(labels) {
			log(&mut app, node, kind, label);
		}
	}
	// A dragged card holds the pointer; its release goes to another window.
	send(&mut app, down(1), Some(a));
	app.ui.set_pointer_capture(a);
	send(&mut app, down(1), Some(b));
	send(&mut app, up(), Some(b));
	assert_eq!(app.log, ["a down", "a cancel", "b down", "b up"]);

	// Another button's press leaves the held one alone.
	app.log.clear();
	send(&mut app, down(1), Some(a));
	let secondary = InputEvent::PointerDown {
		x:       1.0,
		y:       1.0,
		button:  PointerButton::Secondary,
		clicks:  1,
		pointer: Pointer::MOUSE,
		mods:    Modifiers::default(),
	};
	send(&mut app, secondary, Some(b));
	assert_eq!(app.log, ["a down", "b down"]);
}

#[test]
fn magnify_and_rotate_stay_with_the_element_their_gesture_began_on() {
	let mut app = app();
	let body = app.ui.body();
	let a = el(&mut app, body, Tag::Div);
	let b = el(&mut app, body, Tag::Div);
	let name = move |event: &Event| if event.target == a { "a" } else { "b" };
	app.ui
		.on(body, EventKind::Magnify, move |doc: &mut Document, e: &mut Event| {
			push_log(doc, format!("magnify {} {:?} {}", name(e), e.phase, e.scale));
		});
	app.ui
		.on(body, EventKind::Rotate, move |doc: &mut Document, e: &mut Event| {
			push_log(doc, format!("rotate {} {:?} {}", name(e), e.phase, e.rotation));
		});
	app.ui
		.on(body, EventKind::SmartMagnify, move |doc: &mut Document, e: &mut Event| {
			push_log(doc, format!("smart {} {},{}", name(e), e.x, e.y));
		});
	let magnify = |scale, phase| InputEvent::Magnify { x: 1.0, y: 1.0, scale, phase };
	let rotate = |degrees, phase| InputEvent::Rotate { x: 1.0, y: 1.0, degrees, phase };
	send(&mut app, magnify(1.1, ScrollPhase::Began), Some(a));
	send(&mut app, rotate(5.0, ScrollPhase::Began), Some(b));
	send(&mut app, magnify(1.2, ScrollPhase::Changed), Some(b));
	send(&mut app, rotate(-3.0, ScrollPhase::Changed), Some(a));
	send(&mut app, magnify(1.0, ScrollPhase::Ended), Some(b));
	send(&mut app, rotate(0.0, ScrollPhase::Ended), Some(a));
	send(&mut app, magnify(1.5, ScrollPhase::None), Some(b));
	send(&mut app, magnify(0.5, ScrollPhase::None), Some(a));
	send(&mut app, InputEvent::SmartMagnify { x: 3.0, y: 4.0 }, Some(a));
	assert_eq!(app.log, [
		"magnify a Began 1.1",
		"rotate b Began 5",
		"magnify a Changed 1.2",
		"rotate b Changed -3",
		"magnify a Ended 1",
		"rotate b Ended 0",
		"magnify b None 1.5",
		"magnify a None 0.5",
		"smart a 3,4",
	]);
}

#[test]
fn a_trackpad_gestures_wheels_stay_with_the_element_it_began_on() {
	use ScrollPhase::{Began, Changed, Ended};
	let mut app = app();
	let body = app.ui.body();
	let a = el(&mut app, body, Tag::Div);
	let b = el(&mut app, body, Tag::Div);
	log(&mut app, a, EventKind::Wheel, "a");
	log(&mut app, b, EventKind::Wheel, "b");
	for (phase, momentum, over) in [
		(Began, ScrollPhase::None, a),
		(Changed, ScrollPhase::None, b),
		(Ended, ScrollPhase::None, b),
		(ScrollPhase::None, Began, b),
		(ScrollPhase::None, Ended, b),
		(ScrollPhase::None, ScrollPhase::None, b),
		(Began, ScrollPhase::None, b),
		(Changed, ScrollPhase::None, a),
	] {
		send(&mut app, pad(0.0, 10.0, phase, momentum), Some(over));
	}
	assert_eq!(
		app.log,
		["a", "a", "a", "a", "a", "b", "b", "b"],
		"content sliding under the fingers"
	);
}

#[test]
fn wheel_handlers_see_the_gesture_and_momentum_phases() {
	use ScrollPhase::{Began, Changed, Ended};
	let mut app = app();
	let body = app.ui.body();
	app.ui
		.on(body, EventKind::Wheel, |doc: &mut Document, e: &mut Event| {
			push_log(doc, format!("{:?} {:?}", e.phase, e.momentum));
		});
	for (phase, momentum) in [
		(Began, ScrollPhase::None),
		(Ended, ScrollPhase::None),
		(ScrollPhase::None, Changed),
		(ScrollPhase::None, ScrollPhase::None),
	] {
		send(&mut app, pad(0.0, 1.0, phase, momentum), Some(body));
	}
	assert_eq!(app.log, ["Began None", "Ended None", "None Changed", "None None"]);
}

/// A trackpad scroll step.
fn pad(dx: f32, dy: f32, phase: ScrollPhase, momentum: ScrollPhase) -> InputEvent {
	InputEvent::Wheel {
		x: 1.0,
		y: 1.0,
		dx,
		dy,
		precise: true,
		phase,
		momentum,
		mods: Modifiers::default(),
	}
}

/// A vertical scroller whose body logs `Wheel`s and `Swipe`s, claiming
/// swipes when `claim`; returns the app, the scroller and an item in it.
fn swipe_app(claim: bool) -> (App, NodeId, NodeId) {
	swipe_app_with("", claim)
}

/// [`swipe_app`] with `css` added to its sheet.
fn swipe_app_with(css: &str, claim: bool) -> (App, NodeId, NodeId) {
	let (mut app, s, items) = scroller_app(css);
	let body = app.ui.body();
	app.ui
		.on(body, EventKind::Swipe, move |doc: &mut Document, e: &mut Event| {
			if claim && e.phase == ScrollPhase::Began {
				e.prevent();
			}
			let direction = e.swipe.expect("a swipe has a direction");
			let kind = e.swipe_kind;
			push_log(doc, format!("{kind:?} {direction:?} {:?} {:.2}", e.phase, e.progress));
		});
	log(&mut app, body, EventKind::Wheel, "wheel");
	(app, s, items[0])
}

#[test]
fn a_claimed_swipe_reports_progress_and_commits_or_springs_back() {
	use ScrollPhase::{Began, Changed, Ended};
	let (mut app, s, item) = swipe_app(true);
	for (step, phase) in [
		(gfx::Vec2::new(-6.0, 0.0), Began),
		(gfx::Vec2::new(-30.0, 2.0), Changed),
		(gfx::Vec2::new(-100.0, 5.0), Changed),
		(gfx::Vec2::new(-40.0, 0.0), Changed),
		(gfx::Vec2::new(0.0, 0.0), Ended),
	] {
		send(&mut app, pad(step.x, step.y, phase, ScrollPhase::None), Some(item));
	}
	assert_eq!(app.log, [
		"wheel",
		"wheel",
		"Scroll Right Began 0.00",
		"Scroll Right Changed 0.53",
		"Scroll Right Changed 0.69",
		"Scroll Right Ended 0.69",
	]);
	app.log.clear();
	for (dx, momentum) in [(-20.0, Began), (-5.0, Changed), (0.0, Ended)] {
		assert!(send(&mut app, pad(dx, 3.0, ScrollPhase::None, momentum), Some(item)));
	}
	assert!(app.log.is_empty(), "the momentum after a claimed swipe is swallowed: {:?}", app.log);
	assert_eq!(scroll_top(&app, s), 2.0, "only the step before the claim scrolled");

	// Slow and short: springs back.
	let (mut app, _, item) = swipe_app(true);
	for (dx, phase) in
		[(-6.0, Began), (-30.0, Changed), (-10.0, Changed), (-2.0, Changed), (0.0, Ended)]
	{
		send(&mut app, pad(dx, 0.0, phase, ScrollPhase::None), Some(item));
	}
	assert_eq!(app.log.borrow().last().map(String::as_str), Some("Scroll Right Canceled 0.19"));

	// Far, then a flick back: springs back too.
	let (mut app, _, item) = swipe_app(true);
	for (dx, phase) in
		[(6.0, Began), (30.0, Changed), (150.0, Changed), (-20.0, Changed), (0.0, Ended)]
	{
		send(&mut app, pad(dx, 0.0, phase, ScrollPhase::None), Some(item));
	}
	assert_eq!(app.log.borrow()[2..], [
		"Scroll Left Began 0.00",
		"Scroll Left Changed 0.73",
		"Scroll Left Changed 0.65",
		"Scroll Left Canceled 0.65"
	]);

	// A new gesture before the end cancels the claimed one.
	let (mut app, _, item) = swipe_app(true);
	for (dx, phase) in [(-6.0, Began), (-30.0, Changed), (-6.0, Began)] {
		send(&mut app, pad(dx, 0.0, phase, ScrollPhase::None), Some(item));
	}
	assert_eq!(app.log.borrow()[2..], [
		"Scroll Right Began 0.00",
		"Scroll Right Canceled 0.14",
		"wheel"
	]);
}

/// Chrome's Mac history swipe starts only when the overscroll's behavior
/// propagates x: `kNone` once a box cut the scroll chain, else the root
/// element's (`HistorySwiper -onOverscrolled`); which boxes cut it follows
/// `overscroll-chaining.html` (`x-contain-no-x-overflow`, `hidden-x-contain`,
/// `clip-contain`).
#[test]
fn overscroll_behavior_x_keeps_a_sideways_scroll_from_becoming_a_swipe() {
	use ScrollPhase::{Began, Changed};
	let offered = |css: &str| {
		let (mut app, _, item) = swipe_app_with(css, false);
		for (dx, phase) in [(-6.0, Began), (-30.0, Changed), (-100.0, Changed)] {
			send(&mut app, pad(dx, 0.0, phase, ScrollPhase::None), Some(item));
		}
		app.log
			.borrow()
			.iter()
			.any(|line| line.ends_with("Began 0.00"))
	};
	assert!(offered(""), "nothing stops the sideways travel");
	assert!(!offered(".s{overscroll-behavior-x:contain}"), "a scroller with nothing to scroll on x");
	assert!(!offered(".s{overscroll-behavior-x:none}"));
	assert!(offered(".s{overscroll-behavior-y:contain}"), "y containment leaves x travel alone");
	// A vertical list that keeps its wheel travel (`overflow-x: hidden`): the
	// y longhand leaves sideways swipes alone, the shorthand stops them.
	assert!(offered(".s{overflow-x:hidden;overscroll-behavior-y:contain}"), "y-only containment");
	assert!(!offered(".s{overflow-x:hidden;overscroll-behavior:contain}"), "both axes contained");
	assert!(!offered(".s{overflow:hidden;overscroll-behavior-x:contain}"), "overflow: hidden");
	assert!(offered(".s{overflow:clip;overscroll-behavior-x:contain}"), "no scroll container");
	assert!(!offered("html{overscroll-behavior-x:contain}"), "the root stands for the viewport");
}

#[test]
fn three_fingers_swipe_vertically_over_a_scroller_and_swallow_the_discrete_repeat() {
	use ScrollPhase::{Began, Canceled, Changed, Ended};
	let fingers = |dx, dy, phase| InputEvent::FingerSwipe { x: 1.0, y: 1.0, dx, dy, phase };
	let (mut app, s, item) = swipe_app(true);
	for (dy, phase) in [(0.0, Began), (4.0, Changed), (60.0, Changed), (80.0, Changed), (0.0, Ended)]
	{
		send(&mut app, fingers(0.0, dy, phase), Some(item));
	}
	assert_eq!(app.log, [
		"Fingers Down Began 0.00",
		"Fingers Down Changed 0.25",
		"Fingers Down Changed 0.56",
		"Fingers Down Ended 0.56",
	]);
	assert_eq!(scroll_top(&app, s), 0.0, "three fingers never scroll");
	app.log.clear();
	let discrete =
		InputEvent::Swipe { x: 1.0, y: 1.0, direction: SwipeDirection::Down };
	assert!(send(&mut app, discrete.clone(), Some(item)));
	assert!(app.log.is_empty(), "AppKit's repeat of the claimed swipe is swallowed: {:?}", app.log);
	send(&mut app, discrete, Some(item));
	assert_eq!(app.log, ["Fingers Down Ended 1.00"]);

	// Short, then lifted: springs back; a fourth finger cancels.
	let (mut app, _, item) = swipe_app(true);
	for (dy, phase) in [(0.0, Began), (-20.0, Changed), (-5.0, Changed), (0.0, Ended)] {
		send(&mut app, fingers(0.0, dy, phase), Some(item));
	}
	assert_eq!(app.log.borrow().last().map(String::as_str), Some("Fingers Up Canceled 0.10"));
	let (mut app, _, item) = swipe_app(true);
	for (dy, phase) in [(0.0, Began), (200.0, Changed), (0.0, Canceled)] {
		send(&mut app, fingers(0.0, dy, phase), Some(item));
	}
	assert_eq!(app.log.borrow().last().map(String::as_str), Some("Fingers Down Canceled 0.78"));

	// Unclaimed: offered once, then ignored.
	let (mut app, _, item) = swipe_app(false);
	for (dx, phase) in [(0.0, Began), (-30.0, Changed), (-30.0, Changed), (0.0, Ended)] {
		send(&mut app, fingers(dx, 0.0, phase), Some(item));
	}
	assert_eq!(app.log, ["Fingers Left Began 0.00"]);
}

#[test]
fn an_ended_three_finger_swipe_is_claimed_only_by_a_handler_preventing_it() {
	use ScrollPhase::{Began, Changed, Ended};
	let discrete = |direction| InputEvent::Swipe { x: 1.0, y: 1.0, direction };
	let (mut app, _, item) = swipe_app(true);
	let body = app.ui.body();
	app.ui
		.on(body, EventKind::Swipe, |_: &mut Document, e: &mut Event| {
			if e.swipe == Some(SwipeDirection::Left) {
				e.prevent();
			}
		});
	send(&mut app, discrete(SwipeDirection::Left), Some(item));
	assert!(app.ui.input().swipe_claimed());
	send(&mut app, discrete(SwipeDirection::Up), Some(item));
	assert!(!app.ui.input().swipe_claimed(), "nobody acted on it");
	for (dy, phase) in [(0.0, Began), (200.0, Changed), (0.0, Ended)] {
		send(&mut app, InputEvent::FingerSwipe { x: 1.0, y: 1.0, dx: 0.0, dy, phase }, Some(item));
	}
	assert!(app.ui.input().swipe_claimed(), "its `Began` was");
}

#[test]
fn three_touches_while_two_fingers_scroll_are_no_swipe() {
	use ScrollPhase::{Began, Changed, Ended};
	let fingers = |dy, phase| InputEvent::FingerSwipe { x: 1.0, y: 1.0, dx: 0.0, dy, phase };
	// A palm beside two scrolling fingers: the touches' centroid travels far.
	let (mut app, s, item) = swipe_app(true);
	for event in [
		pad(0.0, 6.0, Began, ScrollPhase::None),
		fingers(0.0, Began),
		pad(0.0, 30.0, Changed, ScrollPhase::None),
		fingers(30.0, Changed),
		pad(0.0, 60.0, Changed, ScrollPhase::None),
		fingers(60.0, Changed),
		fingers(0.0, Ended),
		pad(0.0, 0.0, Ended, ScrollPhase::None),
	] {
		send(&mut app, event, Some(item));
	}
	assert_eq!(app.log, ["wheel"; 4], "the scroll stays a scroll");
	assert_eq!(scroll_top(&app, s), 96.0);

	// The scroll starting after three touches landed stops them too.
	let (mut app, _, item) = swipe_app(true);
	for event in [
		fingers(0.0, Began),
		fingers(20.0, Changed),
		pad(0.0, 6.0, Began, ScrollPhase::None),
		fingers(20.0, Changed),
		fingers(20.0, Changed),
	] {
		send(&mut app, event, Some(item));
	}
	assert_eq!(app.log, ["wheel"]);

	// Once the scroll ended, or when two fingers only touched down, three
	// fingers swipe.
	for before in [pad(0.0, 0.0, Ended, ScrollPhase::None), pad(0.0, 0.0, Began, ScrollPhase::None)]
	{
		app.log.clear();
		send(&mut app, before, Some(item));
		for (dy, phase) in [(0.0, Began), (30.0, Changed)] {
			send(&mut app, fingers(dy, phase), Some(item));
		}
		assert_eq!(app.log, ["wheel", "Fingers Down Began 0.00", "Fingers Down Changed 0.12"]);
		send(&mut app, fingers(0.0, Ended), Some(item));
	}
}

#[test]
fn touches_two_fingers_scrolled_during_are_no_swipe_until_they_lift() {
	use ScrollPhase::{Began, Changed, Ended};
	let fingers = |dy, phase| InputEvent::FingerSwipe { x: 1.0, y: 1.0, dx: 0.0, dy, phase };
	// A palm beside two fingers that outran the scroll's start: the swipe
	// claimed by then springs back once they scroll, and the scroll scrolls.
	let (mut app, s, item) = swipe_app(true);
	for event in [
		fingers(0.0, Began),
		fingers(40.0, Changed),
		pad(0.0, 20.0, Began, ScrollPhase::None),
		fingers(40.0, Changed),
		pad(0.0, 30.0, Changed, ScrollPhase::None),
		fingers(0.0, Ended),
		pad(0.0, 0.0, Ended, ScrollPhase::None),
	] {
		send(&mut app, event, Some(item));
	}
	assert_eq!(app.log, [
		"Fingers Down Began 0.00",
		"Fingers Down Changed 0.16",
		"Fingers Down Canceled 0.16",
		"wheel",
		"wheel",
		"wheel",
	]);
	assert_eq!(scroll_top(&app, s), 50.0);

	// The scroll ended, the touches still down: still no swipe.
	let (mut app, _, item) = swipe_app(true);
	for event in [
		fingers(0.0, Began),
		pad(0.0, 10.0, Began, ScrollPhase::None),
		pad(0.0, 0.0, Ended, ScrollPhase::None),
		fingers(60.0, Changed),
		fingers(60.0, Changed),
	] {
		send(&mut app, event, Some(item));
	}
	assert_eq!(app.log, ["wheel", "wheel"], "no swipe until the touches lift");
	// Lifted and landed again: three fingers swipe.
	app.log.clear();
	for (dy, phase) in [(0.0, Ended), (0.0, Began), (30.0, Changed)] {
		send(&mut app, fingers(dy, phase), Some(item));
	}
	assert_eq!(app.log, ["Fingers Down Began 0.00", "Fingers Down Changed 0.12"]);

	// A discrete three-finger swipe while two fingers scroll is ignored.
	let (mut app, _, item) = swipe_app(true);
	send(&mut app, pad(0.0, 10.0, Began, ScrollPhase::None), Some(item));
	let discrete =
		InputEvent::Swipe { x: 1.0, y: 1.0, direction: SwipeDirection::Down };
	assert!(!send(&mut app, discrete, Some(item)));
	assert_eq!(app.log, ["wheel"]);
}

#[test]
fn three_fingers_are_judged_after_clear_travel_and_need_progress_to_flick() {
	use ScrollPhase::{Began, Changed, Ended};
	let fingers = |dx, dy, phase| InputEvent::FingerSwipe { x: 1.0, y: 1.0, dx, dy, phase };
	let swipe = |steps: &[(gfx::Vec2, ScrollPhase)]| {
		let (mut app, _, item) = swipe_app(true);
		for &(step, phase) in steps {
			send(&mut app, fingers(step.x, step.y, phase), Some(item));
		}
		app.log
	};
	// A brisk start that barely moved springs back.
	assert_eq!(
		swipe(&[
			(gfx::Vec2::new(0.0, 0.0), Began),
			(gfx::Vec2::new(0.0, 24.0), Changed),
			(gfx::Vec2::new(0.0, 0.0), Ended),
		]),
		["Fingers Down Began 0.00", "Fingers Down Changed 0.09", "Fingers Down Canceled 0.09"]
	);
	// Judged only after clear travel; a flick on past a tenth commits.
	assert_eq!(
		swipe(&[
			(gfx::Vec2::new(0.0, 0.0), Began),
			(gfx::Vec2::new(0.0, 10.0), Changed),
			(gfx::Vec2::new(0.0, 20.0), Changed),
			(gfx::Vec2::new(0.0, 0.0), Ended),
		]),
		["Fingers Down Began 0.00", "Fingers Down Changed 0.12", "Fingers Down Ended 0.12"]
	);
	// Diagonal: no swipe, however far the fingers go on.
	assert!(
		swipe(&[
			(gfx::Vec2::new(0.0, 0.0), Began),
			(gfx::Vec2::new(20.0, 25.0), Changed),
			(gfx::Vec2::new(0.0, 100.0), Changed),
		])
		.is_empty()
	);
	// Drifting a little across is still a swipe.
	assert_eq!(swipe(&[(gfx::Vec2::new(0.0, 0.0), Began), (gfx::Vec2::new(5.0, 30.0), Changed)]), [
		"Fingers Down Began 0.00",
		"Fingers Down Changed 0.12"
	]);
}

#[test]
fn finger_swipes_off_offers_only_two_finger_swipes() {
	use ScrollPhase::{Began, Changed, Ended};
	let (mut app, _, item) = swipe_app(true);
	app.ui.host.prefs.finger_swipes = false;
	for (dy, phase) in [(0.0, Began), (100.0, Changed), (100.0, Changed), (0.0, Ended)] {
		let fingers = InputEvent::FingerSwipe { x: 1.0, y: 1.0, dx: 0.0, dy, phase };
		send(&mut app, fingers, Some(item));
	}
	let discrete =
		InputEvent::Swipe { x: 1.0, y: 1.0, direction: SwipeDirection::Down };
	assert!(!send(&mut app, discrete, Some(item)));
	assert!(app.log.is_empty(), "three fingers do nothing: {:?}", app.log);
	for (dx, phase) in [(-6.0, Began), (-30.0, Changed)] {
		send(&mut app, pad(dx, 0.0, phase, ScrollPhase::None), Some(item));
	}
	assert_eq!(app.log, ["wheel", "wheel", "Scroll Right Began 0.00"]);
}

#[test]
fn a_claimed_swipe_whose_element_is_removed_goes_on_to_its_claimant() {
	use ScrollPhase::{Began, Changed, Ended};
	let fingers = |dx, dy, phase| InputEvent::FingerSwipe { x: 1.0, y: 1.0, dx, dy, phase };
	let (mut app, s, item) = swipe_app(true);
	send(&mut app, fingers(0.0, 0.0, Began), Some(item));
	send(&mut app, fingers(-40.0, 0.0, Changed), Some(item));
	app.ui.remove(item);
	for (dx, phase) in [(-100.0, Changed), (0.0, Ended)] {
		send(&mut app, fingers(dx, 0.0, phase), Some(s));
	}
	assert_eq!(app.log, [
		"Fingers Left Began 0.00",
		"Fingers Left Changed 0.16",
		"Fingers Left Changed 0.55",
		"Fingers Left Ended 0.55",
	]);

	// A two-finger swipe whose element is removed, then lifted short:
	// springs back at the claimant.
	let (mut app, _, item) = swipe_app(true);
	for (dx, phase) in [(-6.0, Began), (-30.0, Changed)] {
		send(&mut app, pad(dx, 0.0, phase, ScrollPhase::None), Some(item));
	}
	app.ui.remove(item);
	for (dx, phase) in [(-2.0, Changed), (0.0, Ended)] {
		send(&mut app, pad(dx, 0.0, phase, ScrollPhase::None), None);
	}
	assert_eq!(app.log.borrow()[2..], [
		"Scroll Right Began 0.00",
		"Scroll Right Changed 0.15",
		"Scroll Right Canceled 0.15",
	]);
}

#[test]
fn a_claimed_swipe_whose_end_never_comes_still_ends_at_its_claimant() {
	use ScrollPhase::{Began, Changed, Ended};
	let claim = |app: &mut App, item: NodeId, steps: &[(f32, ScrollPhase)]| {
		for &(dx, phase) in steps {
			send(app, pad(dx, 0.0, phase, ScrollPhase::None), Some(item));
		}
	};
	// The fingers lifted far (their `Ended` lost): momentum ends it as the
	// lift would have, and is swallowed.
	let (mut app, _, item) = swipe_app(true);
	claim(&mut app, item, &[(-6.0, Began), (-30.0, Changed), (-100.0, Changed)]);
	for (dx, momentum) in [(-20.0, Began), (-5.0, Changed), (0.0, Ended)] {
		assert!(send(&mut app, pad(dx, 0.0, ScrollPhase::None, momentum), Some(item)));
	}
	assert_eq!(app.log.borrow()[2..], [
		"Scroll Right Began 0.00",
		"Scroll Right Changed 0.53",
		"Scroll Right Ended 0.53"
	]);

	// Short: springs back.
	let (mut app, _, item) = swipe_app(true);
	claim(&mut app, item, &[(-6.0, Began), (-30.0, Changed), (-2.0, Changed)]);
	send(&mut app, pad(-1.0, 0.0, ScrollPhase::None, Began), Some(item));
	assert_eq!(app.log.borrow().last().map(String::as_str), Some("Scroll Right Canceled 0.15"));

	// A mouse wheel turning mid-swipe cancels it and scrolls.
	let (mut app, _, item) = swipe_app(true);
	claim(&mut app, item, &[(-6.0, Began), (-30.0, Changed)]);
	let wheel = InputEvent::Wheel {
		x:        1.0,
		y:        1.0,
		dx:       0.0,
		dy:       40.0,
		precise:  false,
		phase:    ScrollPhase::None,
		momentum: ScrollPhase::None,
		mods:     Modifiers::default(),
	};
	send(&mut app, wheel, Some(item));
	assert_eq!(app.log.borrow()[2..], [
		"Scroll Right Began 0.00",
		"Scroll Right Canceled 0.14",
		"wheel"
	]);

	// The window losing key focus mid-swipe cancels it; the rest coasts.
	let (mut app, _, item) = swipe_app(true);
	claim(&mut app, item, &[(-6.0, Began), (-30.0, Changed)]);
	send(&mut app, InputEvent::WindowFocus(false), None);
	assert!(send(&mut app, pad(-4.0, 0.0, ScrollPhase::None, Began), Some(item)));
	assert_eq!(app.log.borrow()[2..], ["Scroll Right Began 0.00", "Scroll Right Canceled 0.14"]);

	// Three fingers too.
	let fingers = |dx, dy, phase| InputEvent::FingerSwipe { x: 1.0, y: 1.0, dx, dy, phase };
	let (mut app, _, item) = swipe_app(true);
	send(&mut app, fingers(0.0, 0.0, Began), Some(item));
	send(&mut app, fingers(-40.0, 0.0, Changed), Some(item));
	send(&mut app, InputEvent::WindowFocus(false), None);
	send(&mut app, fingers(-40.0, 0.0, Changed), Some(item));
	send(&mut app, fingers(0.0, 0.0, Ended), Some(item));
	assert_eq!(app.log, [
		"Fingers Left Began 0.00",
		"Fingers Left Changed 0.16",
		"Fingers Left Canceled 0.16"
	]);
}

#[test]
fn unclaimed_prevented_or_vertical_scrolls_stay_scrolls() {
	use ScrollPhase::{Began, Changed, Ended};
	let gesture = |app: &mut App, item: NodeId, steps: &[(gfx::Vec2, ScrollPhase)]| {
		for &(step, phase) in steps {
			send(app, pad(step.x, step.y, phase, ScrollPhase::None), Some(item));
		}
	};
	let (mut app, _, item) = swipe_app(false);
	gesture(&mut app, item, &[
		(gfx::Vec2::new(-6.0, 0.0), Began),
		(gfx::Vec2::new(-30.0, 0.0), Changed),
		(gfx::Vec2::new(-100.0, 0.0), Changed),
		(gfx::Vec2::new(0.0, 0.0), Ended),
	]);
	assert_eq!(
		app.log,
		["wheel", "wheel", "Scroll Right Began 0.00", "wheel", "wheel"],
		"offered once"
	);

	// A canvas that pans on Wheel never sees a swipe.
	let (mut app, _, item) = swipe_app(true);
	app.ui
		.on(item, EventKind::Wheel, |_: &mut Document, event: &mut Event| event.prevent());
	gesture(&mut app, item, &[
		(gfx::Vec2::new(-6.0, 0.0), Began),
		(gfx::Vec2::new(-30.0, 0.0), Changed),
		(gfx::Vec2::new(-100.0, 0.0), Changed),
	]);
	assert_eq!(app.log, ["wheel", "wheel", "wheel"]);

	let (mut app, s, item) = swipe_app(true);
	gesture(&mut app, item, &[
		(gfx::Vec2::new(0.0, 6.0), Began),
		(gfx::Vec2::new(3.0, 30.0), Changed),
		(gfx::Vec2::new(-100.0, 0.0), Changed),
	]);
	assert_eq!(app.log, ["wheel", "wheel", "wheel"], "judged a scroll by its start");
	assert_eq!(scroll_top(&app, s), 36.0);

	let (mut app, _, item) = swipe_app(false);
	let discrete =
		InputEvent::Swipe { x: 1.0, y: 1.0, direction: SwipeDirection::Up };
	send(&mut app, discrete, Some(item));
	assert_eq!(app.log, ["Fingers Up Ended 1.00"], "a discrete swipe is a lone end");
}

#[test]
fn force_click_fires_once_per_press_and_prevented_takes_the_click() {
	let mut app = app();
	let body = app.ui.body();
	let plain = el(&mut app, body, Tag::Button);
	let deep = el(&mut app, body, Tag::Button);
	for node in [plain, deep] {
		log_with(&mut app, node, EventKind::ForceClick, "force", |e| {
			format!("{}", e.pointer.pressure)
		});
		log(&mut app, node, EventKind::Click, "click");
	}
	app.ui
		.on(deep, EventKind::ForceClick, |_: &mut Document, event: &mut Event| event.prevent());
	let pressure = |stage, pressure| InputEvent::Pressure { x: 1.0, y: 1.0, stage, pressure };
	assert!(!send(&mut app, pressure(2, 0.5), Some(plain)), "no press, no force click");
	send(&mut app, down(1), Some(plain));
	send(&mut app, pressure(1, 0.9), Some(plain));
	send(&mut app, pressure(2, 0.4), Some(plain));
	send(&mut app, pressure(1, 0.2), Some(plain));
	send(&mut app, pressure(2, 0.6), Some(plain));
	send(&mut app, up(), Some(plain));
	assert_eq!(app.log, ["force 0.4", "click"]);

	app.log.clear();
	send(&mut app, down(1), Some(deep));
	send(&mut app, pressure(2, 0.5), Some(deep));
	send(&mut app, up(), Some(deep));
	assert_eq!(app.log, ["force 0.5"]);
}

fn finger(id: u32) -> Pointer {
	Pointer { kind: PointerType::Touch, id, pressure: 0.5, primary: id == 1, ..Pointer::MOUSE }
}

fn touch_down(id: u32, x: f32, y: f32) -> InputEvent {
	InputEvent::PointerDown {
		x,
		y,
		button: PointerButton::Primary,
		clicks: 1,
		pointer: finger(id),
		mods: Modifiers::default(),
	}
}

fn touch_move(id: u32, x: f32, y: f32) -> InputEvent {
	InputEvent::PointerMove { x, y, pointer: finger(id), mods: Modifiers::default() }
}

fn touch_up(id: u32, x: f32, y: f32) -> InputEvent {
	InputEvent::PointerUp {
		x,
		y,
		button: PointerButton::Primary,
		pointer: finger(id),
		mods: Modifiers::default(),
	}
}

/// Logs the pointer events reaching `node` by name.
fn log_presses(app: &mut App, node: NodeId) {
	for (kind, label) in [
		(EventKind::PointerEnter, "enter"),
		(EventKind::PointerDown, "down"),
		(EventKind::PointerMove, "move"),
		(EventKind::PointerCancel, "cancel"),
		(EventKind::PointerUp, "up"),
		(EventKind::Click, "click"),
	] {
		log_with(app, node, kind, label, |e| {
			if e.button == PointerButton::Primary {
				String::new()
			} else {
				format!("{:?}", e.button)
			}
		});
	}
}

#[test]
fn a_tap_clicks_without_hover_tooltip_or_cursor() {
	let mut app = app();
	let body = app.ui.body();
	let button = el(&mut app, body, Tag::Button);
	app.ui.set_attr(button, "title", "Undo  ⌘Z");
	log_presses(&mut app, button);
	send(&mut app, touch_down(1, 5.0, 5.0), Some(button));
	assert!(state(&app, button, ElementState::ACTIVE));
	send(&mut app, touch_move(1, 9.0, 12.0), Some(button));
	send(&mut app, touch_up(1, 9.0, 12.0), Some(button));
	assert_eq!(app.log, ["down", "move", "up", "click"], "within the slop: a tap");
	assert!(!state(&app, button, ElementState::HOVER));
	assert!(!state(&app, button, ElementState::ACTIVE));
	assert_eq!(app.ui.focused(), Some(button));
	assert_eq!(app.ui.input.pointer(), None, "no hover position");
	assert_eq!(app.ui.input.tooltip_due(), None);
	assert_eq!(app.ui.input.cursor, Cursor::Default);
}

/// A second finger pinches even when the pan it interrupts lost its
/// scroller to a re-render.
#[test]
fn a_second_finger_pinches_after_the_panned_scroller_was_rerendered_away() {
	let (mut app, s, items) = scroller_app("");
	let body = app.ui.body();
	log(&mut app, body, EventKind::Magnify, "magnify");
	send(&mut app, touch_down(1, 50.0, 80.0), Some(items[0]));
	send(&mut app, touch_move(1, 50.0, 50.0), Some(items[0]));
	app.ui.remove(s);
	send(&mut app, touch_down(2, 80.0, 80.0), Some(body));
	assert_eq!(app.log, ["magnify"]);
}

/// A `PointerCancel` handler that re-renders the scroller away as a pan
/// takes the press leaves that finger panning nothing; the next touch taps.
#[test]
fn a_pan_whose_scroller_the_cancel_rerendered_pans_nothing() {
	let (mut app, s, items) = scroller_app("");
	app.ui
		.on(items[0], EventKind::PointerCancel, move |doc: &mut Document, _: &mut Event| {
			doc.remove(s);
		});
	send(&mut app, touch_down(1, 50.0, 80.0), Some(items[0]));
	send(&mut app, touch_move(1, 50.0, 50.0), Some(items[0]));
	send(&mut app, touch_move(1, 50.0, 20.0), None);
	send(&mut app, touch_up(1, 50.0, 20.0), None);
	let body = app.ui.body();
	let button = el(&mut app, body, Tag::Button);
	log_presses(&mut app, button);
	send(&mut app, touch_down(1, 5.0, 5.0), Some(button));
	send(&mut app, touch_up(1, 5.0, 5.0), Some(button));
	assert_eq!(app.log, ["down", "up", "click"]);
}

/// A sheet that starts following the finger on a move within the slop (its
/// own, smaller one) takes the touch from the row pressed under it, as a pan
/// would: the row lets go of `:active`, no long press, no click.
#[test]
fn a_move_handler_capturing_the_touch_lets_go_of_the_press() {
	let mut app = app();
	let body = app.ui.body();
	let sheet = el(&mut app, body, Tag::Div);
	let row = el(&mut app, sheet, Tag::Button);
	log_presses(&mut app, row);
	app.ui
		.on(sheet, EventKind::PointerMove, |doc: &mut Document, event: &mut Event| {
			if event.y >= 11.0 {
				doc.set_pointer_capture(event.current);
			}
		});
	send(&mut app, touch_down(1, 5.0, 5.0), Some(row));
	send(&mut app, touch_move(1, 5.0, 7.0), Some(row));
	assert!(state(&app, row, ElementState::ACTIVE), "a move nobody took keeps the press");
	send(&mut app, touch_move(1, 5.0, 11.0), Some(row));
	assert!(!state(&app, row, ElementState::ACTIVE), "the sheet took the touch");
	assert_eq!(app.ui.next_timer_due(), None, "no long press");
	send(&mut app, touch_move(1, 5.0, 12.0), Some(row));
	send(&mut app, touch_up(1, 5.0, 12.0), Some(row));
	assert_eq!(app.log, ["down", "move", "move", "cancel"], "losing row gets one cancel; no click");
	assert!(!state(&app, row, ElementState::ACTIVE));
}

#[test]
fn a_press_past_the_slop_lets_go_of_active_unless_kept_from_its_start() {
	let mut app = app();
	let body = app.ui.body();
	let button = el(&mut app, body, Tag::Button);
	send(&mut app, touch_down(1, 5.0, 5.0), Some(button));
	send(&mut app, touch_move(1, 5.0, 30.0), Some(button));
	assert!(!state(&app, button, ElementState::ACTIVE), "nothing pans, nothing will click");
	send(&mut app, touch_up(1, 5.0, 30.0), Some(button));

	// A control that runs its own drag from the press keeps its pressed look.
	app.ui
		.on(button, EventKind::PointerDown, |_: &mut Document, event: &mut Event| event.prevent());
	send(&mut app, touch_down(1, 5.0, 5.0), Some(button));
	send(&mut app, touch_move(1, 5.0, 30.0), Some(button));
	assert!(state(&app, button, ElementState::ACTIVE), "kept from its start");
	send(&mut app, touch_up(1, 5.0, 30.0), Some(button));
	assert!(!state(&app, button, ElementState::ACTIVE));
}

/// Hosts bring the software keyboard up on a tap: a finger's tap reports
/// itself, its pan does not.
#[test]
fn a_tap_reports_itself_to_the_host_and_a_pan_does_not() {
	let (mut app, s, items) = scroller_app("");
	send(&mut app, touch_down(1, 50.0, 80.0), Some(items[0]));
	send(&mut app, touch_up(1, 50.0, 80.0), Some(items[0]));
	assert_eq!(app.ui.input.tapped.take(), Some(PointerType::Touch));
	send(&mut app, touch_down(1, 50.0, 80.0), Some(items[0]));
	send(&mut app, touch_move(1, 50.0, 40.0), Some(items[0]));
	send(&mut app, touch_up(1, 50.0, 40.0), Some(items[0]));
	assert!(scroll_top(&app, s) > 0.0, "the finger panned");
	assert_eq!(app.ui.input.tapped, None, "a pan is no tap");
}

#[test]
fn a_touch_drag_pans_the_scroller_after_canceling_the_press() {
	let (mut app, s, items) = scroller_app("");
	log_presses(&mut app, items[0]);
	send(&mut app, touch_down(1, 50.0, 80.0), Some(items[0]));
	send(&mut app, touch_move(1, 50.0, 75.0), Some(items[0]));
	assert_eq!(scroll_top(&app, s), 0.0, "within the slop");
	send(&mut app, touch_move(1, 50.0, 50.0), Some(items[0]));
	assert_eq!(
		scroll_top(&app, s),
		30.0,
		"the content follows the finger from where it touched down"
	);
	send(&mut app, touch_move(1, 52.0, 20.0), Some(items[0]));
	assert_eq!(scroll_top(&app, s), 60.0);
	assert!(!state(&app, items[0], ElementState::ACTIVE));
	send(&mut app, touch_up(1, 52.0, 20.0), Some(items[0]));
	assert_eq!(app.log, ["down", "move", "cancel"]);
	run_frames(&mut app, 0.0);
	assert_eq!(scroll_top(&app, s), 60.0, "a finger at rest lifts without momentum");

	// A press the document claimed is not panned.
	let (mut app, s, items) = scroller_app("");
	log_presses(&mut app, items[0]);
	app.ui
		.on(items[0], EventKind::PointerDown, |_: &mut Document, event: &mut Event| event.prevent());
	send(&mut app, touch_down(1, 50.0, 80.0), Some(items[0]));
	send(&mut app, touch_move(1, 50.0, 20.0), Some(items[0]));
	send(&mut app, touch_up(1, 50.0, 20.0), Some(items[0]));
	assert_eq!(scroll_top(&app, s), 0.0);
	assert_eq!(app.log, ["down", "move", "up"], "moves go on; past the slop it is no tap");
}

#[test]
fn momentum_carries_a_flung_pan_on_and_decays_to_rest() {
	let (mut app, s, items) = scroller_app("");
	log(&mut app, s, EventKind::Scroll, "scroll");
	send(&mut app, touch_down(1, 50.0, 200.0), Some(items[0]));
	let mut t = 0.0;
	let mut y = 200.0;
	for _ in 0..8 {
		t += 8.0;
		y -= 6.0;
		app.ui.update(t);
		send(&mut app, touch_move(1, 50.0, y), Some(items[0]));
	}
	send(&mut app, touch_up(1, 50.0, y), Some(items[0]));
	let lifted = scroll_top(&app, s);
	assert_eq!(lifted, 48.0);
	app.log.clear();
	let mut tops = vec![lifted];
	while app.ui.update(t + 16.0) {
		t += 16.0;
		app.ui.run_callbacks();
		tops.push(scroll_top(&app, s));
		assert!(t < 10_000.0, "never settles");
	}
	let end = *tops.last().unwrap();
	assert!(end > lifted + 200.0 && end < 900.0, "flung on: {end}");
	let steps: Vec<f32> = tops.array_windows().map(|&[a, b]| b - a).collect();
	assert!(steps[0] > 5.0, "moves at the lift velocity at once: {steps:?}");
	assert!(steps.array_windows().all(|&[a, b]| b <= a + 1e-3), "decays: {steps:?}");
	assert!(app.log.len() > 10, "Scroll events arrive while it moves: {}", app.log.len());
	assert_eq!(app.ui.node(s).input.overscroll, gfx::Vec2::ZERO);
}

#[test]
fn wheel_scale_multiplies_the_travel_handlers_and_scrolling_see() {
	let (mut app, s, items) = scroller_app("");
	app.ui.host.prefs.wheel_scale = 2.5;
	log_with(&mut app, s, EventKind::Wheel, "wheel", |e| format!("{:.1}", e.delta[1]));
	app.ui.update(8.0);
	send(&mut app, pad(0.0, 6.0, ScrollPhase::Began, ScrollPhase::None), Some(items[0]));
	assert_eq!(app.log, ["wheel 15.0"]);
	assert_eq!(scroll_top(&app, s), 15.0);
}

/// A scroller app (kinetic wheel as given) whose scroller logs the deltas
/// of the Wheels reaching it, after a trackpad scroll of 6 px per 8 ms
/// lifted at 48 ms; returns the app, the scroller, an item and the time.
fn lifted_pad(kinetic: bool) -> (App, NodeId, NodeId, f64) {
	use ScrollPhase::{Began, Changed, Ended};
	let (mut app, s, items) = scroller_app("");
	app.ui.host.caps.kinetic_wheel = kinetic;
	log_with(&mut app, s, EventKind::Wheel, "wheel", |e| format!("{:.1}", e.delta[1]));
	let mut t = 0.0;
	for (dy, phase) in
		[(6.0, Began), (6.0, Changed), (6.0, Changed), (6.0, Changed), (6.0, Changed), (0.0, Ended)]
	{
		t += 8.0;
		app.ui.update(t);
		send(&mut app, pad(0.0, dy, phase, ScrollPhase::None), Some(items[0]));
	}
	assert_eq!(scroll_top(&app, s), 30.0);
	app.log.clear();
	(app, s, items[0], t)
}

#[test]
fn kinetic_wheel_coasts_a_lifted_trackpad_scroll_on_as_momentum_wheels() {
	let (mut app, s, _, mut t) = lifted_pad(true);
	let mut tops = vec![scroll_top(&app, s)];
	while app.ui.update(t + 16.0) {
		t += 16.0;
		app.ui.run_callbacks();
		tops.push(scroll_top(&app, s));
		assert!(t < 10_000.0, "never settles");
	}
	let end = *tops.last().unwrap();
	// 0.6 px/ms coasts (0.6 − fling_stop) / −ln fling_decay ≈ 290 px.
	assert!((300.0..340.0).contains(&end), "coasted on: {end}");
	let delta = |l: &String| l["wheel ".len()..].parse::<f32>().unwrap();
	let deltas: Vec<f32> = app.log.borrow().iter().map(delta).collect();
	assert!(deltas.len() > 50, "Wheel handlers see the momentum: {}", deltas.len());
	assert!((deltas[0] - 9.4).abs() < 0.2, "at the lift velocity at once: {deltas:?}");
	assert!(deltas.is_sorted_by(|a, b| a >= b), "decays: {deltas:?}");
	assert_eq!(deltas.last(), Some(&0.0), "ends with a still Ended");

	// Off (the platform supplies momentum): the scroll stops at the lift.
	let (mut app, s, _, t) = lifted_pad(false);
	run_frames(&mut app, t);
	app.ui.run_callbacks();
	assert_eq!((scroll_top(&app, s), app.log.len()), (30.0, 0));
}

#[test]
fn new_wheel_input_or_a_press_stops_the_kinetic_coast() {
	for interrupt in [pad(0.0, 2.0, ScrollPhase::Began, ScrollPhase::None), down(1)] {
		let (mut app, s, item, mut t) = lifted_pad(true);
		for _ in 0..3 {
			t += 16.0;
			app.ui.update(t);
			app.ui.run_callbacks();
		}
		let coasting = scroll_top(&app, s);
		assert!(coasting > 50.0, "{coasting}");
		app.log.clear();
		send(&mut app, interrupt, Some(item));
		assert_eq!(app.log.borrow()[0], "wheel 0.0", "its momentum is canceled first: {:?}", app.log);
		let stopped = scroll_top(&app, s);
		app.log.clear();
		while app.ui.update(t + 16.0) {
			t += 16.0;
			app.ui.run_callbacks();
			assert!(t < 10_000.0, "never settles");
		}
		assert_eq!((scroll_top(&app, s), app.log.len()), (stopped, 0), "no coast after it");
	}
}

#[test]
fn overscroll_stretches_with_resistance_and_springs_back() {
	let (mut app, s, items) = scroller_app("");
	send(&mut app, touch_down(1, 50.0, 20.0), Some(items[0]));
	send(&mut app, touch_move(1, 50.0, 80.0), Some(items[0]));
	let over = app.ui.node(s).input.overscroll[1];
	assert!(over < -20.0 && over > -60.0, "resisted: {over}");
	assert_eq!(scroll_top(&app, s), 0.0, "the offset stays in range");
	let painted = crate::paint::geometry::snap(over, app.ui.scale);
	assert_eq!(
		app.ui.node(s).painted_scroll(app.ui.scale),
		gfx::Vec2::new(0.0, painted),
		"whole device px"
	);
	assert!((app.ui.rect(items[0]).raw().y + painted).abs() < 1e-3, "painted pulled down");

	send(&mut app, touch_move(1, 50.0, 50.0), Some(items[0]));
	let back = app.ui.node(s).input.overscroll[1];
	assert!(back > over && back < 0.0, "moving back gives up the stretch: {back}");
	send(&mut app, touch_move(1, 50.0, 0.0), Some(items[0]));
	assert_eq!(
		(scroll_top(&app, s), app.ui.node(s).input.overscroll[1]),
		(20.0, 0.0),
		"then scrolls"
	);
	send(&mut app, touch_move(1, 50.0, 100.0), Some(items[0]));
	assert_eq!(scroll_top(&app, s), 0.0);
	send(&mut app, touch_up(1, 50.0, 100.0), Some(items[0]));
	let mut overs = vec![app.ui.node(s).input.overscroll[1]];
	assert!(overs[0] < 0.0);
	let mut t = 0.0;
	let mut settled = None;
	while app.ui.update(t + 16.0) {
		t += 16.0;
		let over = app.ui.node(s).input.overscroll[1];
		overs.push(over);
		if over == 0.0 {
			settled.get_or_insert(t);
		}
		assert!(t < 10_000.0, "never settles");
	}
	assert!(
		overs.array_windows().all(|&[a, b]| b >= a && b <= 0.0),
		"back to the edge, no bounce past it: {overs:?}"
	);
	assert_eq!((scroll_top(&app, s), *overs.last().unwrap()), (0.0, 0.0));
	assert!(settled.is_some_and(|at| at < 600.0), "springs back promptly: {settled:?}");

	// A fling into the end overshoots and settles on it.
	app.ui.scroll_to(s, 0.0, 800.0, ScrollBehavior::Instant);
	send(&mut app, touch_down(1, 50.0, 200.0), Some(items[0]));
	for y in [184.0, 168.0, 152.0, 136.0] {
		t += 8.0;
		app.ui.update(t);
		send(&mut app, touch_move(1, 50.0, y), Some(items[0]));
	}
	assert_eq!(app.ui.node(s).input.overscroll, gfx::Vec2::ZERO);
	send(&mut app, touch_up(1, 50.0, 136.0), Some(items[0]));
	let mut peak = 0.0_f32;
	while app.ui.update(t + 16.0) {
		t += 16.0;
		peak = peak.max(app.ui.node(s).input.overscroll[1]);
		assert!(t < 20_000.0, "never settles");
	}
	assert!(peak > 5.0, "overshot the end: {peak}");
	assert_eq!((scroll_top(&app, s), app.ui.node(s).input.overscroll), (900.0, gfx::Vec2::ZERO));
}

#[test]
fn rubber_band_off_stops_pans_and_flings_at_the_ends() {
	let (mut app, s, items) = scroller_app("");
	app.ui.host.prefs.rubber_band = false;
	send(&mut app, touch_down(1, 50.0, 20.0), Some(items[0]));
	send(&mut app, touch_move(1, 50.0, 80.0), Some(items[0]));
	assert_eq!((scroll_top(&app, s), app.ui.node(s).input.overscroll), (0.0, gfx::Vec2::ZERO));
	send(&mut app, touch_move(1, 50.0, 0.0), Some(items[0]));
	assert_eq!(scroll_top(&app, s), 80.0, "travel back scrolls at once");
	send(&mut app, touch_up(1, 50.0, 0.0), Some(items[0]));

	app.ui.scroll_to(s, 0.0, 800.0, ScrollBehavior::Instant);
	let mut t = 1_000.0;
	app.ui.update(t);
	send(&mut app, touch_down(1, 50.0, 200.0), Some(items[0]));
	for y in [184.0, 168.0, 152.0, 136.0] {
		t += 8.0;
		app.ui.update(t);
		send(&mut app, touch_move(1, 50.0, y), Some(items[0]));
	}
	send(&mut app, touch_up(1, 50.0, 136.0), Some(items[0]));
	while app.ui.update(t + 16.0) {
		t += 16.0;
		assert_eq!(app.ui.node(s).input.overscroll, gfx::Vec2::ZERO, "no overshoot");
		assert!(t < 20_000.0, "never settles");
	}
	assert_eq!(scroll_top(&app, s), 900.0);
}

/// `overscroll-behavior-y` per value on a pan pulled past the top, then on a
/// fling into the bottom: `none` turns the rubber band off on its axis,
/// `contain` keeps it (Chromium: `OverscrollBehavior::HasYLocalBorderEffects`
/// in `InputHandler::ScrollUpdate` and `ElasticOverscrollController`).
#[test]
fn overscroll_behavior_none_turns_the_rubber_band_off_on_its_axis() {
	for (css, bounces) in [
		(".s{overscroll-behavior-y:contain}", true),
		(".s{overscroll-behavior-y:none}", false),
		(".s{overscroll-behavior-x:none}", true),
	] {
		let (mut app, s, items) = scroller_app(css);
		send(&mut app, touch_down(1, 50.0, 20.0), Some(items[0]));
		send(&mut app, touch_move(1, 50.0, 80.0), Some(items[0]));
		assert_eq!(scroll_top(&app, s), 0.0, "{css}");
		assert_eq!(app.ui.node(s).input.overscroll[1] != 0.0, bounces, "{css}: the pan");
		send(&mut app, touch_up(1, 50.0, 80.0), Some(items[0]));
		run_frames(&mut app, 0.0);

		app.ui.scroll_to(s, 0.0, 800.0, ScrollBehavior::Instant);
		let mut t = 20_000.0;
		app.ui.update(t);
		send(&mut app, touch_down(1, 50.0, 200.0), Some(items[0]));
		for y in [184.0, 168.0, 152.0, 136.0] {
			t += 8.0;
			app.ui.update(t);
			send(&mut app, touch_move(1, 50.0, y), Some(items[0]));
		}
		send(&mut app, touch_up(1, 50.0, 136.0), Some(items[0]));
		let mut overshot = false;
		while app.ui.update(t + 16.0) {
			t += 16.0;
			overshot |= app.ui.node(s).input.overscroll[1] != 0.0;
			assert!(t < 40_000.0, "never settles");
		}
		assert_eq!(overshot, bounces, "{css}: the fling");
		assert_eq!(scroll_top(&app, s), 900.0);
	}
}

/// An app with `css`: `.o` (100px square, `overflow: auto`) holding the
/// sideways scroller `.x` (50px tall, `overflow-x: auto`, 100px to scroll
/// on x, nothing on y) holding `.xi`, then a 300px square. Returns the app,
/// `.o`, `.x` and `.xi`.
fn sideways_app(css: &str) -> (App, NodeId, NodeId, NodeId) {
	let mut app = app();
	let sheet = format!(
		"html,body{{margin:0}}.o{{width:100px;height:100px;overflow:auto}}.x{{height:50px;\
		 overflow-x:auto}}.xi{{width:200px;height:50px}}.after{{width:300px;height:300px}}{css}"
	);
	let errors = app.ui.add_sheet("sideways.css", &sheet);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let o = el(&mut app, body, Tag::Div);
	let x = el(&mut app, o, Tag::Div);
	let xi = el(&mut app, x, Tag::Div);
	let after = el(&mut app, o, Tag::Div);
	for (node, class) in [(o, "o"), (x, "x"), (xi, "xi"), (after, "after")] {
		app.ui.add_class(node, class);
	}
	app.ui.update(0.0);
	assert_eq!(
		(app.ui.max_scroll(o), app.ui.max_scroll(x)),
		(gfx::Vec2::new(200.0, 250.0), gfx::Vec2::new(100.0, 0.0))
	);
	(app, o, x, xi)
}

#[test]
fn a_sideways_scroller_containing_x_still_passes_vertical_wheel_travel() {
	let none = ScrollPhase::None;
	let (mut app, o, x, xi) = sideways_app(".x{overscroll-behavior-x:contain}");
	send(&mut app, pad(150.0, 0.0, none, none), Some(xi));
	assert_eq!(app.ui.node(x).scroll, gfx::Vec2::new(100.0, 0.0));
	assert_eq!(
		app.ui.node(o).scroll,
		gfx::Vec2::new(0.0, 0.0),
		"sideways travel stops at the sideways scroller"
	);
	send(&mut app, pad(40.0, 0.0, none, none), Some(xi));
	assert_eq!(app.ui.node(o).scroll, gfx::Vec2::new(0.0, 0.0), "also once it is at its end");
	send(&mut app, pad(0.0, 60.0, none, none), Some(xi));
	assert_eq!(
		app.ui.node(o).scroll,
		gfx::Vec2::new(0.0, 60.0),
		"vertical travel reaches the outer scroller"
	);

	// Without it the sideways rest chains out. (Chrome drops the rest of a
	// wheel event at the box it latched to even then, and chains only the
	// next event: fixture pair `auto`; the engine chains within the step.)
	let (mut app, o, x, xi) = sideways_app("");
	send(&mut app, pad(150.0, 0.0, none, none), Some(xi));
	assert_eq!(
		(app.ui.node(x).scroll, app.ui.node(o).scroll),
		(gfx::Vec2::new(100.0, 0.0), gfx::Vec2::new(50.0, 0.0))
	);
}

#[test]
fn a_touch_pan_stops_at_a_scroller_containing_its_axis_and_stretches_there() {
	let (mut app, o, x, xi) = sideways_app(".x{overscroll-behavior-x:contain}");
	app.ui.set_scroll(x, 100.0, 0.0);
	send(&mut app, touch_down(1, 80.0, 20.0), Some(xi));
	send(&mut app, touch_move(1, 40.0, 20.0), Some(xi));
	assert_eq!(
		app.ui.node(o).scroll,
		gfx::Vec2::new(0.0, 0.0),
		"the pan stays with the sideways scroller"
	);
	assert!(app.ui.node(x).input.overscroll[0] != 0.0, "which stretches");
	send(&mut app, touch_up(1, 40.0, 20.0), Some(xi));
	run_frames(&mut app, 0.0);
	assert_eq!(app.ui.node(x).input.overscroll, gfx::Vec2::ZERO);
	send(&mut app, touch_down(1, 50.0, 80.0), Some(xi));
	send(&mut app, touch_move(1, 50.0, 40.0), Some(xi));
	assert_eq!(
		app.ui.node(o).scroll,
		gfx::Vec2::new(0.0, 40.0),
		"a vertical pan reaches the outer scroller"
	);
	send(&mut app, touch_up(1, 50.0, 40.0), Some(xi));

	let (mut app, o, x, xi) = sideways_app("");
	app.ui.set_scroll(x, 100.0, 0.0);
	send(&mut app, touch_down(1, 80.0, 20.0), Some(xi));
	send(&mut app, touch_move(1, 40.0, 20.0), Some(xi));
	assert_eq!(
		app.ui.node(o).scroll,
		gfx::Vec2::new(40.0, 0.0),
		"without it the outer scroller pans"
	);
	send(&mut app, touch_up(1, 40.0, 20.0), Some(xi));
}

#[test]
fn a_long_press_opens_the_context_menu_instead_of_clicking() {
	let mut app = app();
	let body = app.ui.body();
	let button = el(&mut app, body, Tag::Button);
	log_presses(&mut app, button);
	send(&mut app, touch_down(1, 5.0, 5.0), Some(button));
	assert_eq!(app.ui.next_timer_due(), Some(tuning().long_press_ms), "drivers wake for it");
	app.ui.update(tuning().long_press_ms - 1.0);
	app.ui.run_callbacks();
	assert_eq!(app.log, ["down"]);
	app.ui.update(tuning().long_press_ms);
	app.ui.run_callbacks();
	assert_eq!(app.log, ["down", "down Secondary", "up Secondary"]);
	assert!(state(&app, button, ElementState::ACTIVE), "held until the finger lifts");
	assert_eq!(app.ui.next_timer_due(), None);
	send(&mut app, touch_up(1, 5.0, 5.0), Some(button));
	assert_eq!(app.log.borrow()[3..], ["up"], "no click");
	assert!(!state(&app, button, ElementState::ACTIVE));

	// Moving past the slop first (nothing to pan): no menu, no tap.
	app.log.clear();
	send(&mut app, touch_down(1, 5.0, 5.0), Some(button));
	send(&mut app, touch_move(1, 5.0, 30.0), Some(button));
	assert_eq!(app.ui.next_timer_due(), None);
	app.ui.update(tuning().long_press_ms * 3.0);
	app.ui.run_callbacks();
	send(&mut app, touch_up(1, 5.0, 30.0), Some(button));
	assert_eq!(app.log, ["down", "move", "up"]);
}

#[test]
fn a_lift_past_the_slop_without_a_move_is_no_tap() {
	let mut app = app();
	let body = app.ui.body();
	let button = el(&mut app, body, Tag::Button);
	log_presses(&mut app, button);
	let slop = tuning().touch_slop;
	send(&mut app, touch_down(1, 5.0, 5.0), Some(button));
	send(&mut app, touch_up(1, 5.0, 6.0 + slop), Some(button));
	assert_eq!(app.log, ["down", "up"]);

	app.log.clear();
	send(&mut app, touch_down(1, 5.0, 5.0), Some(button));
	send(&mut app, touch_up(1, 5.0, 4.0 + slop), Some(button));
	assert_eq!(app.log, ["down", "up", "click"]);
}

/// The scale `node`'s animations give it now (1 without one).
fn animated_scale(app: &App, node: NodeId) -> f32 {
	let overlay = app.ui.node(node).anim.overlay();
	match overlay
		.iter()
		.find(|(p, _)| *p == crate::css::Property::Scale)
	{
		None => 1.0,
		Some((_, crate::css::Value::Transforms(list))) if list.is_empty() => 1.0,
		Some((_, crate::css::Value::Transforms(list))) => list.as_scale().expect("scale").x,
		Some((_, other)) => panic!("unexpected scale {other:?}"),
	}
}

/// The highest [`animated_scale`] of `node` sampled every 10 ms from `from`
/// for a second.
fn peak_scale(app: &mut App, node: NodeId, from: f64) -> f32 {
	(1..=100)
		.map(|i| {
			app.ui.update(from + f64::from(i) * 10.0);
			animated_scale(app, node)
		})
		.fold(0.0, f32::max)
}

/// A finger held on an element declaring `-stencil-hold` presses it in
/// toward the declared scale over the long press; a handler taking the long
/// press pops it back past rest, and a finger lifting first lets it go
/// without overshoot.
#[test]
fn a_held_touch_presses_in_its_hold_and_lets_go() {
	let mut app = app();
	let errors = app.ui.add_sheet("hold.css", "button{ -stencil-hold: .9 }");
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let button = el(&mut app, body, Tag::Button);
	app.ui
		.on(button, EventKind::PointerDown, |_: &mut Document, event: &mut Event| {
			if event.button == PointerButton::Secondary {
				event.stop();
			}
		});
	app.ui.update(0.0);
	let long = tuning().long_press_ms;

	send(&mut app, touch_down(1, 5.0, 5.0), Some(button));
	app.ui.update(long / 2.0);
	let half = animated_scale(&app, button);
	assert!(half > 0.9 && half < 1.0, "pressing in: {half}");
	app.ui.update(long);
	app.ui.run_callbacks();
	assert!((animated_scale(&app, button) - 0.9).abs() < 1e-3, "at depth as it fires");
	let peak = peak_scale(&mut app, button, long);
	assert!(peak > 1.0, "the taken long press pops back past rest: {peak}");
	assert_eq!(animated_scale(&app, button), 1.0, "at rest once it settles");
	send(&mut app, touch_up(1, 5.0, 5.0), Some(button));

	let at = long + 2000.0;
	app.ui.update(at);
	send(&mut app, touch_down(1, 5.0, 5.0), Some(button));
	app.ui.update(at + long / 2.0);
	send(&mut app, touch_up(1, 5.0, 5.0), Some(button));
	let peak = peak_scale(&mut app, button, at + long / 2.0);
	assert!(peak <= 1.0, "a lift lets go without overshoot: {peak}");
	assert_eq!(animated_scale(&app, button), 1.0);
}

/// An element taller than the scroller showing it presses in about the
/// middle of its part on screen, so what is under the finger stays there.
#[expect(clippy::literal_string_with_formatting_args, reason = "CSS braces, not format arguments")]
#[test]
fn a_hold_taller_than_its_scroller_presses_in_about_the_part_showing() {
	let mut app = app();
	let sheet = "html,body{margin:0}.s{width:100px;height:100px;overflow:auto}.t{height:1000px;\
	             -stencil-hold:.9}";
	let errors = app.ui.add_sheet("tall.css", sheet);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let s = el(&mut app, body, Tag::Div);
	let t = el(&mut app, s, Tag::Div);
	app.ui.add_class(s, "s");
	app.ui.add_class(t, "t");
	app.ui.update(0.0);
	app.ui.set_scroll(s, 0.0, 900.0);
	app.ui.update(0.0);

	send(&mut app, touch_down(1, 50.0, 50.0), Some(t));
	app.ui.update(tuning().long_press_ms - 1.0);
	let r = app.ui.rect_now(t).raw();
	assert!(r.h < 950.0, "pressed in: {r:?}");
	// The middle of the part showing (950px down the element) is where it was.
	let middle = r.y + 950.0 * r.h / 1000.0;
	assert!((middle - 50.0).abs() < 0.5, "the part showing stays put: {middle}");
	send(&mut app, touch_up(1, 50.0, 50.0), Some(t));
}

/// A finger held on selectable text selects the word under it instead of
/// opening the context menu, its moves extend the selection by words, and
/// its lift offers Copy: the host's edit menu beside the selection, or,
/// without one, the context menu. A tap clears the selection.
#[test]
fn a_long_press_on_text_selects_its_word_and_offers_copy() {
	let mut app = app();
	let errors = app.ui.add_sheet("select.css", "html,body,p{ margin:0 }");
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let p = el(&mut app, body, Tag::P);
	app.ui.append_text(p, "hello brave new world");
	log_presses(&mut app, p);
	app.ui.update(0.0);
	app.ui.host.caps.edit_menus = true;
	send(&mut app, touch_down(1, 2.0, 5.0), Some(p));
	app.ui.update(tuning().long_press_ms);
	app.ui.run_callbacks();
	assert_eq!(selection_text(&app.ui), "hello");
	assert_eq!(app.log, ["down"], "no context menu");
	send(&mut app, touch_move(1, 500.0, 5.0), Some(p));
	assert_eq!(selection_text(&app.ui), "hello brave new world", "extended by words");
	assert_eq!(app.ui.input.edit_menu, None, "not while the finger is down");
	send(&mut app, touch_up(1, 500.0, 5.0), Some(p));
	let menu = app.ui.input.edit_menu.take().expect("the edit menu");
	assert!(menu.copy && !menu.cut && !menu.paste, "{menu:?}");
	assert!(menu.rect.w > 0.0 && menu.rect.h > 0.0, "beside the selection: {menu:?}");
	assert_eq!(app.log, ["down", "move", "up"], "no click");

	// Without an edit menu the lift opens the context menu.
	app.log.clear();
	app.ui.host.caps.edit_menus = false;
	send(&mut app, touch_down(1, 2.0, 5.0), Some(p));
	assert_eq!(selection_text(&app.ui), "", "a press clears the selection");
	app.ui.update(tuning().long_press_ms * 2.0);
	app.ui.run_callbacks();
	assert_eq!(selection_text(&app.ui), "hello");
	send(&mut app, touch_up(1, 2.0, 5.0), Some(p));
	assert_eq!(app.log, ["down", "up", "down Secondary", "up Secondary"]);
	assert_eq!(app.ui.input.edit_menu, None);
}

/// An end scrolled out of its scroll container shows no handle over what is
/// beside it, and takes no press there; scrolled back, it does.
#[test]
fn a_handle_scrolled_out_of_its_container_is_gone() {
	let mut app = app();
	let errors = app.ui.add_sheet(
		"select.css",
		"html,body,p{ margin:0 } .bar{ height:50px } .list{ height:100px; overflow-y:auto } .tail{ \
		 height:400px }",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let bar = el(&mut app, body, Tag::Div);
	app.ui.add_class(bar, "bar");
	let list = el(&mut app, body, Tag::Div);
	app.ui.add_class(list, "list");
	let p = el(&mut app, list, Tag::P);
	let text = app.ui.append_text(p, "hello brave new world");
	let tail = el(&mut app, list, Tag::Div);
	app.ui.add_class(tail, "tail");
	app.ui.host.caps.selection_handles = crate::SelectionHandles::Lollipop;
	app.ui.update(0.0);
	app.ui
		.select_text(super::TextPos::new(&app.ui, text, 0), super::TextPos::new(&app.ui, text, 5));
	super::handles::pressed(&mut app.ui, true);
	let shown = |app: &App| super::handles::ends_shown(&app.ui);
	assert_eq!(shown(&app), [true, true]);
	app.ui.node_mut(list).scroll[1] = 30.0;
	app.ui.update(16.0);
	assert_eq!(shown(&app), [false, false]);
}

/// Chrome at opacity 0 over a scroll container (a toolbar only hover shows)
/// covers no text: a selection's end under it keeps its handle, until the
/// chrome shows or something painted lies under it.
#[test]
fn a_handle_shows_under_transparent_chrome() {
	for buttons in [true, false] {
		let mut app = app();
		let errors = app.ui.add_sheet(
			"select.css",
			"html,body,p{ margin:0 } .list{ height:100px; overflow:auto } .over{ position:absolute; \
			 left:0; top:0; width:300px; height:50px; background:#fff } .head{ z-index:1; opacity:0 \
			 } .head.shown{ opacity:1 } .button{ height:50px }",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = app.ui.body();
		let list = el(&mut app, body, Tag::Div);
		app.ui.add_class(list, "list");
		let p = el(&mut app, list, Tag::P);
		let text = app.ui.append_text(p, "hello brave new world");
		let head = el(&mut app, body, Tag::Div);
		app.ui.add_class(head, "over");
		app.ui.add_class(head, "head");
		if buttons {
			let button = el(&mut app, head, Tag::Div);
			app.ui.add_class(button, "button");
		}
		app.ui.host.caps.selection_handles = crate::SelectionHandles::Lollipop;
		app.ui.update(0.0);
		let [from, to] = [0, 5].map(|at| super::TextPos::new(&app.ui, text, at));
		app.ui.select_text(from, to);
		super::handles::pressed(&mut app.ui, true);
		let at = app.ui.text_rects(from, to)[0].center();
		let hit = app.ui.hit_test(at.x, at.y).expect("a hit");
		assert!(app.ui.inclusive_ancestors(hit).any(|n| n == head), "the chrome is on top");
		let shown = |app: &App| super::handles::ends_shown(&app.ui);
		assert_eq!(shown(&app), [true, true], "buttons {buttons}: transparent");
		app.ui.add_class(head, "shown");
		app.ui.update(16.0);
		assert_eq!(shown(&app), [false, false], "buttons {buttons}: shown");
		app.ui.remove_class(head, "shown");
		let bar = el(&mut app, body, Tag::Div);
		app.ui.add_class(bar, "over");
		app.ui.update(32.0);
		assert_eq!(shown(&app), [false, false], "buttons {buttons}: over a bar");
	}
}

/// A gesture edge painting nothing (a strip a drawer is pulled in from, the
/// room around a drag handle) covers no text: a selection's end under it keeps
/// its handle, which takes the finger's press, until the edge is painted or a
/// bar lies there.
#[test]
fn a_handle_shows_under_an_unpainted_gesture_edge() {
	for (value, class) in [("right", "strip"), ("left", "strip"), ("outset", "knob")] {
		let mut app = app();
		let errors = app.ui.add_sheet(
			"select.css",
			"html,body,p{ margin:0 } .list{ height:100px; overflow:auto } .strip{ position:fixed; \
			 left:0; top:0; bottom:0; width:20px; z-index:2 } .knob{ position:fixed; left:0; top:0; \
			 width:20px; height:2px; z-index:2 } .knob::before{ content:''; position:absolute; \
			 left:0; top:0; width:20px; height:44px } .strip.solid, .knob.solid::before, .bar{ \
			 background:#fff } .bar{ position:absolute; left:0; top:0; width:20px; height:50px }",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = app.ui.body();
		let list = el(&mut app, body, Tag::Div);
		app.ui.add_class(list, "list");
		let p = el(&mut app, list, Tag::P);
		let text = app.ui.append_text(p, "hello brave new world");
		let edge = el(&mut app, body, Tag::Div);
		app.ui.add_class(edge, class);
		app.ui.set_attr(edge, "data-gesture-edge", value);
		app.ui.host.caps.selection_handles = crate::SelectionHandles::Lollipop;
		app.ui.update(0.0);
		let [from, to] = [0, 11].map(|at| super::TextPos::new(&app.ui, text, at));
		app.ui.select_text(from, to);
		super::handles::pressed(&mut app.ui, true);
		let start = app.ui.caret_rect(from).expect("laid out").center();
		let hit = app.ui.hit_test(start.x, start.y).expect("a hit");
		assert!(app.ui.inclusive_ancestors(hit).any(|n| n == edge), "{value}: the edge is on top");
		let shown = |app: &App| super::handles::ends_shown(&app.ui);
		assert_eq!(shown(&app), [true, true], "{value}: unpainted");
		app.ui.add_class(edge, "solid");
		app.ui.update(16.0);
		assert_eq!(shown(&app), [false, true], "{value}: painted");
		app.ui.remove_class(edge, "solid");
		let bar = el(&mut app, body, Tag::Div);
		app.ui.add_class(bar, "bar");
		app.ui.update(32.0);
		assert_eq!(shown(&app), [false, true], "{value}: over a bar");
		app.ui.remove(bar);
		app.ui.update(48.0);
		assert!(super::handles::grab(&mut app.ui, 1, start), "{value}: grabbed");
		let to = app
			.ui
			.caret_rect(super::TextPos::new(&app.ui, text, 6))
			.expect("laid out");
		super::handles::moved(&mut app.ui, 1, to.center());
		assert_eq!(super::selection_text(&app.ui), "brave", "{value}: dragged");
	}
}

/// Text overflowing a box that clips only the other axis is painted, and
/// keeps its handles; an end past the clipped edge has none.
#[test]
fn a_handle_shows_where_a_box_clips_only_the_other_axis() {
	let mut app = app();
	let errors = app.ui.add_sheet(
		"select.css",
		"html,body,p{ margin:0 } p{ white-space:nowrap } .tail{ height:100px } .box{ width:300px; \
		 height:2px; overflow-x:clip; overflow-y:visible } .moved{ transform:translate(40px, 30px) \
		 } .narrow{ width:10px }",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let clip = el(&mut app, body, Tag::Div);
	app.ui.add_class(clip, "box");
	let p = el(&mut app, clip, Tag::P);
	let text = app.ui.append_text(p, "hello brave new world");
	let tail = el(&mut app, body, Tag::Div);
	app.ui.add_class(tail, "tail");
	app.ui.host.caps.selection_handles = crate::SelectionHandles::Lollipop;
	app.ui.update(0.0);
	app.ui
		.select_text(super::TextPos::new(&app.ui, text, 0), super::TextPos::new(&app.ui, text, 5));
	super::handles::pressed(&mut app.ui, true);
	let shown = |app: &App| super::handles::ends_shown(&app.ui);
	assert_eq!(shown(&app), [true, true], "below the box");
	app.ui.add_class(clip, "moved");
	app.ui.update(16.0);
	assert_eq!(shown(&app), [true, true], "below the moved box");
	app.ui.add_class(clip, "narrow");
	app.ui.update(32.0);
	assert_eq!(shown(&app), [true, false], "past its side");
}

/// Handles stand where the text is painted: a window's top layer reaches past
/// the clipping box it was opened in, a layer scoped to a box ends at that
/// box, and a fixed box that is no layer at the clipping one.
#[test]
fn handles_follow_a_top_layer_out_of_the_box_that_opened_it() {
	use crate::top_layer::{InputTrap, LayerTier};
	for (layer, shows) in [("window", true), ("wide", true), ("narrow", false), ("none", false)] {
		let mut app = app();
		let errors = app.ui.add_sheet(
			"select.css",
			"html,body,p{ margin:0 } .pane{ width:100px; height:100px } .wide{ width:400px } .box{ \
			 width:100px; height:50px; overflow:hidden } .card{ position:fixed; left:150px; \
			 top:10px; width:200px }",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = app.ui.body();
		let pane = el(&mut app, body, Tag::Div);
		app.ui.add_class(pane, "pane");
		app.ui.toggle_class(pane, "wide", layer == "wide");
		let clip = el(&mut app, pane, Tag::Div);
		app.ui.add_class(clip, "box");
		let card = el(&mut app, clip, Tag::Div);
		app.ui.add_class(card, "card");
		let p = el(&mut app, card, Tag::P);
		let text = app.ui.append_text(p, "hello brave new world");
		match layer {
			"window" => app
				.ui
				.show_top_layer(card, LayerTier::Popover, InputTrap::None),
			"none" => {},
			_ => app.ui.show_scoped_layer(card, pane, LayerTier::Popover),
		}
		app.ui.host.caps.selection_handles = crate::SelectionHandles::Lollipop;
		app.ui.update(0.0);
		let [from, to] = [0, 5].map(|at| super::TextPos::new(&app.ui, text, at));
		app.ui.select_text(from, to);
		super::handles::pressed(&mut app.ui, true);
		let at = app.ui.text_rects(from, to)[0].center();
		let hit = app.ui.hit_test(at.x, at.y);
		assert_eq!(hit == Some(p), shows, "{layer}: painted");
		assert_eq!(super::handles::ends_shown(&app.ui), [shows; 2], "{layer}");
	}
}

/// Text redrawn under a dragged handle clears the selection; selected again,
/// the drag goes on moving the same end, from the other one.
#[test]
fn a_dragged_handle_goes_on_in_redrawn_text() {
	let mut app = app();
	let errors = app.ui.add_sheet("select.css", "html,body,p{ margin:0 }");
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let p = el(&mut app, body, Tag::P);
	let text = app.ui.append_text(p, "hello brave new world");
	app.ui.host.caps.selection_handles = crate::SelectionHandles::Lollipop;
	app.ui.update(0.0);
	let at = |app: &App, offset| super::TextPos::new(&app.ui, text, offset);
	let x = |app: &App, offset| app.ui.caret_rect(at(app, offset)).expect("laid out").x;
	app.ui.select_text(at(&app, 6), at(&app, 11));
	super::handles::pressed(&mut app.ui, true);
	let start = app.ui.caret_rect(at(&app, 6)).expect("laid out");
	let grip = gfx::Vec2::new(start.x, start.y - 5.0);
	send(&mut app, touch_down(1, grip[0], grip[1]), Some(p));
	let to = x(&app, 0);
	send(&mut app, touch_move(1, to, grip[1]), Some(p));
	assert_eq!(selection_text(&app.ui), "hello brave");

	app.ui.commit_text(text, "hello brave new world again");
	app.ui.update(16.0);
	assert_eq!(selection_text(&app.ui), "");
	send(&mut app, touch_move(1, to + 1.0, grip[1]), Some(p));
	assert_eq!(selection_text(&app.ui), "", "nothing to move an end of");
	app.ui.select_text(at(&app, 11), at(&app, 0));
	let to = x(&app, 6);
	send(&mut app, touch_move(1, to, grip[1]), Some(p));
	assert_eq!(selection_text(&app.ui), "brave");
	send(&mut app, touch_up(1, to, grip[1]), Some(p));
	let to = x(&app, 0);
	send(&mut app, touch_move(1, to, grip[1]), Some(p));
	assert_eq!(selection_text(&app.ui), "brave", "let go");
}

/// A view that takes the touch selection's moments shows its own menu: the
/// lift asks the host for none, a handle's drag tells it twice, and chrome
/// over the text (`data-preserve-focus`) keeps presses from the handles.
#[test]
fn a_view_can_answer_a_touch_selection_with_its_own_menu() {
	#[derive(Default)]
	struct Told(Vec<super::TouchText>);
	let mut app = app();
	let errors = app.ui.add_sheet(
		"select.css",
		"html,body,p{ margin:0 } div{ position:absolute; left:0; top:0; width:300px; height:200px }",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let p = el(&mut app, body, Tag::P);
	app.ui.append_text(p, "hello brave new world");
	app.ui.set_state(p, Told::default());
	app.ui
		.receive_action::<super::TouchText>(p, |doc, node, what| {
			doc.state_mut::<Told>(node).expect("told").0.push(*what);
			true
		});
	app.ui.update(0.0);
	app.ui.host.caps.edit_menus = true;
	app.ui.host.caps.selection_handles = crate::SelectionHandles::Lollipop;
	send(&mut app, touch_down(1, 2.0, 5.0), Some(p));
	app.ui.update(tuning().long_press_ms);
	app.ui.run_callbacks();
	send(&mut app, touch_up(1, 2.0, 5.0), Some(p));
	assert_eq!(app.ui.input.edit_menu, None);
	let end = app.ui.input.selection().expect("a selection").focus;
	let caret = app.ui.caret_rect(end).expect("laid out");
	let grip = gfx::Vec2::new(caret.x, caret.bottom() + 5.0);
	send(&mut app, touch_down(2, grip[0], grip[1]), Some(p));
	send(&mut app, touch_up(2, grip[0], grip[1]), Some(p));
	assert_eq!(app.ui.input.edit_menu, None);
	use super::TouchText::{Grabbed, Offered, Selected};
	assert_eq!(app.ui.state::<Told>(p).expect("told").0, [Selected, Offered, Grabbed, Offered]);

	let chrome = el(&mut app, body, Tag::Div);
	app.ui.set_attr(chrome, "data-preserve-focus", "");
	app.ui.update(tuning().long_press_ms * 2.0);
	send(&mut app, touch_down(3, grip[0], grip[1]), Some(chrome));
	send(&mut app, touch_up(3, grip[0], grip[1]), Some(chrome));
	assert_eq!(app.ui.state::<Told>(p).expect("told").0.len(), 4, "the press is the chrome's");
	assert_eq!(selection_text(&app.ui), "hello");
}

/// Dragging the end handle of a selection a long press made moves that end
/// to the text the handle aims at and keeps the start; the press reaches
/// nothing under the handle, the loupe follows the drag and goes with the
/// lift, which offers the edit menu.
#[test]
fn a_handle_drag_extends_a_touch_selection() {
	let mut app = app();
	let errors = app.ui.add_sheet("select.css", "html,body,p{ margin:0 }");
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let p = el(&mut app, body, Tag::P);
	app.ui.append_text(p, "hello brave new world");
	log_presses(&mut app, p);
	app.ui.update(0.0);
	app.ui.host.caps.edit_menus = true;
	app.ui.host.caps.selection_handles = crate::SelectionHandles::Teardrop;
	send(&mut app, touch_down(1, 2.0, 5.0), Some(p));
	app.ui.update(tuning().long_press_ms);
	app.ui.run_callbacks();
	send(&mut app, touch_up(1, 2.0, 5.0), Some(p));
	assert_eq!(selection_text(&app.ui), "hello");
	app.ui.input.edit_menu = None;
	app.log.clear();

	// The end's teardrop hangs below the caret after "hello".
	let end = app.ui.input.selection().expect("a selection").focus;
	let caret = app.ui.caret_rect(end).expect("laid out");
	let grip = gfx::Vec2::new(caret.x + 11.0, caret.bottom() + 11.0);
	send(&mut app, touch_down(2, grip[0], grip[1]), Some(p));
	assert!(
		matches!(std::mem::take(&mut app.ui.input.loupe), super::Loupe::Show(_)),
		"the loupe comes up"
	);
	send(&mut app, touch_move(2, 600.0, grip[1]), Some(p));
	assert_eq!(selection_text(&app.ui), "hello brave new world", "the end moved, the start stayed");
	assert!(
		matches!(std::mem::take(&mut app.ui.input.loupe), super::Loupe::Show(_)),
		"the loupe follows"
	);
	assert_eq!(app.ui.input.edit_menu, None, "not while dragging");
	send(&mut app, touch_up(2, 600.0, grip[1]), Some(p));
	assert_eq!(app.ui.input.loupe, super::Loupe::Hide, "the loupe goes");
	let menu = app.ui.input.edit_menu.take().expect("the edit menu");
	assert!(menu.copy && !menu.cut && !menu.paste, "{menu:?}");
	assert!(app.log.is_empty(), "the handle took the press: {:?}", app.log);
	assert_eq!(selection_text(&app.ui), "hello brave new world");
}

/// A selection handle held near the foot of a scroller that runs to the
/// screen's edge, where a finger cannot go past it, scrolls it on every
/// frame and the dragged end follows into the text scrolled in, so a
/// selection reaches past what shows; held in the middle, it stops.
#[test]
fn a_handle_held_near_a_scroller_edge_autoscrolls_it() {
	let mut app = app();
	let errors = app.ui.add_sheet(
		"handle-auto.css",
		"html,body{ margin:0 }.p{width:200px;height:200px;overflow-y:auto;white-space:pre}",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let p = el(&mut app, body, Tag::Div);
	app.ui.add_class(p, "p");
	let text: String = (0..80).map(|i| format!("line {i}\n")).collect();
	app.ui.append_text(p, &text);
	app.ui.update(0.0);
	app.ui.host.caps.selection_handles = crate::SelectionHandles::Teardrop;
	send(&mut app, touch_down(1, 2.0, 5.0), Some(p));
	let mut t = tuning().long_press_ms;
	app.ui.update(t);
	app.ui.run_callbacks();
	send(&mut app, touch_up(1, 2.0, 5.0), Some(p));
	assert_eq!(selection_text(&app.ui), "line");

	let end = app.ui.input.selection().expect("a selection").focus;
	let caret = app.ui.caret_rect(end).expect("laid out");
	let grip = gfx::Vec2::new(caret.x + 11.0, caret.bottom() + 11.0);
	send(&mut app, touch_down(2, grip[0], grip[1]), Some(p));
	// Into the bottom band, short of the box's edge.
	send(&mut app, touch_move(2, 40.0, 190.0), Some(p));
	let first = selection_text(&app.ui).len();
	assert_eq!(app.ui.node(p).scroll[1], 0.0, "nothing scrolled yet");
	for _ in 0..30 {
		t += 16.0;
		assert!(app.ui.update(t), "frames keep coming while held by the edge");
	}
	let y = app.ui.node(p).scroll[1];
	assert!(y > 0.0, "scrolled down");
	assert!(selection_text(&app.ui).len() > first, "the end followed into the text scrolled in");

	send(&mut app, touch_move(2, 40.0, 100.0), Some(p));
	t += 16.0;
	app.ui.update(t);
	t += 16.0;
	app.ui.update(t);
	assert_eq!(app.ui.node(p).scroll[1], y, "in the middle it stops");
	send(&mut app, touch_up(2, 40.0, 100.0), Some(p));
	assert!(selection_text(&app.ui).starts_with("line 0\n"), "the start stayed");
}

/// A draft can keep the text being composed when focus leaves; other
/// fields must not submit an unconfirmed candidate on blur.
#[test]
fn only_an_opted_in_field_commits_its_composition_on_blur() {
	let (mut app, first) = field_app();
	app.ui.set_attr(first, "data-commit-on-blur", true);
	let body = app.ui.body();
	let second = el(&mut app, body, Tag::Input);
	send(&mut app, InputEvent::Preedit { text: "10.0.0.4".into(), cursor: None }, Some(first));
	assert_eq!(app.ui.input_value(first), "", "shown as preedit before the commit");
	app.ui.focus(second);
	assert_eq!(app.ui.input_value(first), "10.0.0.4", "the field keeps what was composed");
	assert!(app.ui.node(first).input().preedit().is_none());
	app.ui.dispatch_pending();
	assert_eq!(app.log, ["input"], "the commit is an edit");
	let mut requests = Vec::new();
	app.ui.drain_host_requests(&mut requests);
	assert!(
		requests.contains(&crate::HostRequest::EndComposition),
		"the host drops its own composition: {requests:?}"
	);

	send(&mut app, InputEvent::Preedit { text: "ni".into(), cursor: None }, Some(second));
	app.ui.focus(first);
	assert_eq!(app.ui.input_value(second), "", "unconfirmed text is not an edit by default");
	assert!(app.ui.node(second).input().preedit().is_none());
}

/// Where selections show handles (Android), a finger held in a text field
/// focuses it and selects the word under it instead of opening its context
/// menu; the lift offers the field's edit menu over the word.
#[test]
fn a_long_press_in_a_field_selects_its_word_where_handles_show() {
	let (mut app, input) = field_app();
	app.ui.set_input_value(input, "hello brave");
	app.ui.blur();
	app.ui.update(0.0);
	app.ui.host.caps.edit_menus = true;
	app.ui.host.caps.selection_handles = crate::SelectionHandles::Teardrop;
	let body = app.ui.body();
	log_with(&mut app, body, EventKind::PointerDown, "down", |e| format!("{:?}", e.button));
	send(&mut app, touch_down(1, 2.0, 5.0), Some(input));
	assert_eq!(app.ui.focused(), Some(input));
	app.ui.update(tuning().long_press_ms);
	app.ui.run_callbacks();
	assert_eq!(caret(&app, input), (0, 5), "the word under the finger");
	assert_eq!(app.log, ["down Primary"], "no context menu press");
	assert_eq!(app.ui.input.edit_menu, None, "not while the finger is down");
	send(&mut app, touch_up(1, 2.0, 5.0), Some(input));
	let menu = app
		.ui
		.input
		.edit_menu
		.take()
		.expect("the field's edit menu");
	assert!(menu.copy && menu.cut && menu.paste && menu.select_all, "{menu:?}");
	assert_eq!(caret(&app, input), (0, 5));
}

/// Programmatic `focus` + `select_input_range` after tapping another control
/// (e.g. a Rename menu item) keeps Android teardrop handles hidden, while
/// touch double-tap and touch-active Select All show draggable handles.
#[test]
fn programmatic_field_selection_hides_handles_until_touch_selects() {
	let (mut app, input) = field_app();
	let body = app.ui.body();
	let button = el(&mut app, body, Tag::Button);
	app.ui.set_input_value(input, "218 extra");
	app.ui.blur();
	app.ui.update(0.0);
	app.ui.host.caps.edit_menus = true;
	app.ui.host.caps.selection_handles = crate::SelectionHandles::Teardrop;
	app.ui.host.caps.text_interaction = false;

	// (a) Tap a button, then programmatically focus and select the field.
	send(&mut app, touch_down(1, 2.0, 60.0), Some(button));
	send(&mut app, touch_up(1, 2.0, 60.0), Some(button));
	app.ui.focus(input);
	app.ui.select_input_range(input, 0, 3);
	app.ui.update(16.0);
	assert_eq!(caret(&app, input), (0, 3));

	let lines = app.ui.field_lines(input);
	let end_x = lines[0]
		.stops
		.iter()
		.find(|&&(at, _)| at == 3)
		.expect("stop at 3")
		.1;
	let grip = gfx::Vec2::new(end_x + 11.0, lines[0].rect.bottom() + 11.0);
	app.ui.input.loupe = super::Loupe::Unchanged;
	send(&mut app, touch_down(2, grip.x, grip.y), None);
	assert_eq!(
		app.ui.input.loupe,
		super::Loupe::Unchanged,
		"programmatic selection must not show or grab teardrop handles"
	);
	send(&mut app, touch_up(2, grip.x, grip.y), None);

	// (b) Touch double-tap inside the field selects the first word and shows
	// draggable teardrop handles.
	let word_at = gfx::Vec2::new(lines[0].rect.x + 2.0, lines[0].rect.center().y);
	send(
		&mut app,
		InputEvent::PointerDown {
			x:       word_at.x,
			y:       word_at.y,
			button:  PointerButton::Primary,
			clicks:  2,
			pointer: Pointer { kind: PointerType::Touch, id: 3, primary: true, ..Pointer::MOUSE },
			mods:    Modifiers::default(),
		},
		Some(input),
	);
	send(&mut app, touch_up(3, word_at.x, word_at.y), Some(input));
	assert_eq!(caret(&app, input), (0, 3));
	app.ui.input.loupe = super::Loupe::Unchanged;
	send(&mut app, touch_down(4, grip.x, grip.y), None);
	assert!(
		matches!(std::mem::take(&mut app.ui.input.loupe), super::Loupe::Show(_)),
		"touch double-tap arms the teardrop handle"
	);
	send(&mut app, touch_move(4, grip.x + 200.0, grip.y), None);
	send(&mut app, touch_up(4, grip.x + 200.0, grip.y), None);
	assert_eq!(caret(&app, input), (0, 9), "dragging the armed handle extends selection");

	// (c) EditCommand::SelectAll while touch-active also arms handles.
	app.ui.select_input_range(input, 0, 3);
	app.ui.update(32.0);
	send(&mut app, InputEvent::Command(EditCommand::SelectAll), None);
	assert_eq!(caret(&app, input), (0, 9));
	let all_end_x = lines[0].stops.last().expect("end stop").1;
	let all_grip = gfx::Vec2::new(all_end_x + 11.0, lines[0].rect.bottom() + 11.0);
	app.ui.input.loupe = super::Loupe::Unchanged;
	send(&mut app, touch_down(5, all_grip.x, all_grip.y), None);
	assert!(
		matches!(std::mem::take(&mut app.ui.input.loupe), super::Loupe::Show(_)),
		"touch-active SelectAll arms teardrop handles"
	);
	send(&mut app, touch_up(5, all_grip.x, all_grip.y), None);

	// (d) A PointerMove handler during a touch drag in `input` that moves
	// focus and programmatically selects `other` must not arm handles on
	// `other`.
	let other = el(&mut app, body, Tag::Input);
	app.ui.set_style(other, "margin-top:40px");
	app.ui.set_input_value(other, "other box");
	app.ui.update(48.0);
	let redirected = std::rc::Rc::new(std::cell::Cell::new(false));
	let redirected_flag = std::rc::Rc::clone(&redirected);
	app.ui
		.on(body, EventKind::PointerMove, move |doc: &mut Document, _: &mut Event| {
			if !redirected_flag.replace(true) {
				doc.focus(other);
				doc.select_input_range(other, 0, 5);
			}
		});
	send(
		&mut app,
		InputEvent::PointerDown {
			x:       word_at.x,
			y:       word_at.y,
			button:  PointerButton::Primary,
			clicks:  2,
			pointer: Pointer { kind: PointerType::Touch, id: 6, primary: true, ..Pointer::MOUSE },
			mods:    Modifiers::default(),
		},
		Some(input),
	);
	send(&mut app, touch_move(6, word_at.x + 40.0, word_at.y), Some(input));
	send(&mut app, touch_up(6, word_at.x + 40.0, word_at.y), Some(input));
	assert_eq!(app.ui.focused(), Some(other));
	assert_eq!(caret(&app, other), (0, 5));
	let other_lines = app.ui.field_lines(other);
	let other_end_x = other_lines[0]
		.stops
		.iter()
		.find(|&&(at, _)| at == 5)
		.expect("stop at 5")
		.1;
	let other_grip = gfx::Vec2::new(other_end_x + 11.0, other_lines[0].rect.bottom() + 11.0);
	app.ui.input.loupe = super::Loupe::Unchanged;
	send(&mut app, touch_down(7, other_grip.x, other_grip.y), None);
	assert_eq!(
		app.ui.input.loupe,
		super::Loupe::Unchanged,
		"drag in input must not arm handles on another field focused during PointerMove"
	);
	send(&mut app, touch_up(7, other_grip.x, other_grip.y), None);
}

/// A field inside an accessory (an address capsule, `data-preserve-focus`)
/// keeps its handles over the capsule; an accessory beside it takes its own
/// presses.
#[test]
fn a_field_in_an_accessory_keeps_its_handles() {
	let mut app = app();
	let body = app.ui.body();
	let capsule = el(&mut app, body, Tag::Div);
	app.ui.set_attr(capsule, "data-preserve-focus", "");
	let input = el(&mut app, capsule, Tag::Input);
	let chrome = el(&mut app, body, Tag::Div);
	app.ui.set_attr(chrome, "data-preserve-focus", "");
	app.ui.set_input_value(input, "hello brave");
	app.ui.update(0.0);
	app.ui.host.caps.selection_handles = crate::SelectionHandles::Teardrop;
	send(&mut app, touch_down(1, 2.0, 5.0), Some(input));
	app.ui.update(tuning().long_press_ms);
	app.ui.run_callbacks();
	send(&mut app, touch_up(1, 2.0, 5.0), Some(input));
	assert_eq!(caret(&app, input), (0, 5));
	let end = app.ui.input.caret().expect("the caret");
	let grip = gfx::Vec2::new(end.x + 11.0, end.bottom() + 11.0);
	send(&mut app, touch_down(2, grip[0], grip[1]), Some(chrome));
	assert_eq!(app.ui.input.loupe, super::Loupe::Unchanged, "the chrome's press");
	send(&mut app, touch_up(2, grip[0], grip[1]), Some(chrome));
	send(&mut app, touch_down(3, grip[0], grip[1]), Some(capsule));
	assert!(matches!(app.ui.input.loupe, super::Loupe::Show(_)), "the handle is grabbed");
	send(&mut app, touch_move(3, 600.0, grip[1]), Some(capsule));
	send(&mut app, touch_up(3, 600.0, grip[1]), Some(capsule));
	assert_eq!(caret(&app, input), (0, 11), "its end moved");
}

/// Where the host's text interaction edits the focused field (iOS), a
/// finger's press on it leaves the caret alone and arms no long press, and
/// the document paints no caret (no blink wakeups); the mouse still places
/// the caret.
#[test]
fn under_text_interaction_a_finger_leaves_the_fields_caret_to_the_host() {
	let (mut app, input) = field_app();
	app.ui.set_input_value(input, "hello");
	app.ui.update(0.0);
	app.ui.host.caps.text_interaction = true;
	assert_eq!(caret(&app, input), (5, 5));
	assert_eq!(caret_due(&app.ui), None, "the host draws the caret");
	send(&mut app, touch_down(1, 1.0, 5.0), Some(input));
	assert_eq!(caret(&app, input), (5, 5), "the press moved nothing");
	assert_eq!(app.ui.input.long_press_due(), None, "the host's long press");
	send(&mut app, touch_up(1, 1.0, 5.0), Some(input));
	assert_eq!(caret(&app, input), (5, 5));
	send(&mut app, down(1), Some(input));
	send(&mut app, up(), Some(input));
	assert_eq!(caret(&app, input), (0, 0), "the mouse places the caret");
}

/// The host's text interaction exists only once a field is focused, so it
/// never sees the touch that focuses one: that press places the caret, and
/// the next one on the field is the host's.
#[test]
fn under_text_interaction_the_tap_that_focuses_a_field_places_its_caret() {
	let (mut app, input) = field_app();
	app.ui.set_input_value(input, "hello");
	app.ui.blur();
	app.ui.update(0.0);
	app.ui.host.caps.text_interaction = true;
	send(&mut app, touch_down(1, 1.0, 5.0), Some(input));
	send(&mut app, touch_up(1, 1.0, 5.0), Some(input));
	assert_eq!(app.ui.focused(), Some(input));
	assert_eq!(caret(&app, input), (0, 0), "where the finger went down");
	send(&mut app, touch_down(2, 500.0, 5.0), Some(input));
	send(&mut app, touch_up(2, 500.0, 5.0), Some(input));
	assert_eq!(caret(&app, input), (0, 0), "the second tap is the host's");
}

/// A `PointerDown` handler focusing the field itself is still the touch
/// that focuses it: the host has not seen it either.
#[test]
fn under_text_interaction_a_handler_focusing_the_field_leaves_the_caret_to_the_press() {
	let (mut app, input) = field_app();
	app.ui.set_input_value(input, "hello");
	app.ui.blur();
	app.ui.update(0.0);
	app.ui.host.caps.text_interaction = true;
	app.ui
		.on(input, EventKind::PointerDown, move |doc: &mut Document, _: &mut Event| {
			doc.focus(input);
		});
	send(&mut app, touch_down(1, 1.0, 5.0), Some(input));
	send(&mut app, touch_up(1, 1.0, 5.0), Some(input));
	assert_eq!(caret(&app, input), (0, 0), "where the finger went down");
}

/// Dragging a handle of the focused input's host text tells the app the
/// new selection as `BeforeInput::Select`, keeping the other end.
#[test]
fn a_host_text_handle_drag_delivers_select() {
	let mut app = app();
	let body = app.ui.body();
	let area = el(&mut app, body, Tag::Textarea);
	app.ui.focus(area);
	app.ui.update(0.0);
	app.ui.host.caps.edit_menus = true;
	app.ui.host.caps.selection_handles = crate::SelectionHandles::Teardrop;
	// "hello world" on one 20 px line, 10 px per character.
	let text = "hello world";
	let lines = vec![FieldLine {
		rect:     gfx::Rect::new(0.0, 0.0, 110.0, 20.0),
		vertical: false,
		stops:    (0..=11_u16)
			.map(|i| (usize::from(i), f32::from(i) * 10.0))
			.collect(),
	}];
	app.ui.set_host_text(
		area,
		Some(HostText {
			element: area,
			text: text.into(),
			live: false,
			selection: (0, 5),
			frame: gfx::Rect::new(0.0, 0.0, 110.0, 20.0),
			caret: gfx::Rect::new(50.0, 0.0, 2.0, 20.0),
			lines,
		}),
	);
	app.ui
		.on(area, EventKind::BeforeInput, move |doc: &mut Document, e: &mut Event| {
			if let Some(BeforeInput::Select { anchor, focus }) = &e.before_input {
				let (anchor, focus) = (*anchor, *focus);
				push_log(doc, format!("select {anchor} {focus}"));
				let mut text = doc.host_text(area).cloned().expect("host text");
				text.selection = (anchor, focus);
				doc.set_host_text(area, Some(text));
			}
		});
	// A tap on the input: selections show handles from now on.
	send(&mut app, touch_down(1, 300.0, 300.0), Some(area));
	send(&mut app, touch_up(1, 300.0, 300.0), Some(area));
	assert_eq!(app.ui.focused(), Some(area));

	// The end's teardrop hangs below x 50; the finger drags it 3
	// characters on.
	send(&mut app, touch_down(2, 61.0, 31.0), None);
	send(&mut app, touch_move(2, 91.0, 31.0), None);
	assert_eq!(app.log, ["select 0 8"]);
	send(&mut app, touch_up(2, 91.0, 31.0), None);
	assert_eq!(app.ui.input.loupe, super::Loupe::Hide);
	let menu = app.ui.input.edit_menu.take().expect("the edit menu");
	assert!(menu.copy && menu.cut && menu.paste && menu.select_all, "{menu:?}");
	assert_eq!(menu.rect, gfx::Rect::new(0.0, 0.0, 80.0, 20.0), "over the selection");
}

/// A long press on a composer the app edits itself (a `role=textbox` it
/// reports as the focused input's host text) offers the field's edit menu
/// with Paste, as a text field's does.
#[test]
fn a_long_press_in_host_text_offers_paste() {
	let mut app = app();
	let body = app.ui.body();
	let area = el(&mut app, body, Tag::Textarea);
	let composer = el(&mut app, body, Tag::Div);
	app.ui.set_attr(composer, "role", "textbox");
	app.ui
		.on(composer, EventKind::PointerDown, |_: &mut Document, e: &mut Event| e.keep_focus());
	app.ui.focus(area);
	app.ui.update(0.0);
	app.ui.host.caps.edit_menus = true;
	app.ui.set_host_text(
		area,
		Some(HostText {
			element:   composer,
			text:      "hello".into(),
			live:      false,
			selection: (5, 5),
			frame:     gfx::Rect::new(0.0, 0.0, 110.0, 20.0),
			caret:     gfx::Rect::new(50.0, 0.0, 2.0, 20.0),
			lines:     Vec::new(),
		}),
	);
	send(&mut app, touch_down(1, 20.0, 10.0), Some(composer));
	app.ui.update(tuning().long_press_ms);
	app.ui.run_callbacks();
	send(&mut app, touch_up(1, 20.0, 10.0), Some(composer));
	assert_eq!(app.ui.focused(), Some(area));
	let menu = app.ui.input.edit_menu.take().expect("the edit menu");
	assert!(menu.paste && menu.select_all && !menu.copy && !menu.cut, "{menu:?}");
}

/// A menu over a composer the app edits itself takes the touches on it: the
/// host's text interaction leaves them (iOS), and a hold on a row selects no
/// word of the text beneath (Android). Beside the menu both go to the text.
#[test]
fn a_menu_over_host_text_takes_its_touches() {
	let mut app = app();
	let body = app.ui.body();
	let area = el(&mut app, body, Tag::Textarea);
	let composer = el(&mut app, body, Tag::Div);
	let menu = el(&mut app, body, Tag::Div);
	app.ui
		.set_style(composer, "position:fixed;left:0;top:0;width:110px;height:100px");
	app.ui
		.set_style(menu, "position:fixed;left:0;top:0;width:110px;height:50px");
	for node in [composer, menu] {
		app.ui
			.on(node, EventKind::PointerDown, |_: &mut Document, e: &mut Event| e.keep_focus());
	}
	app.ui.focus(area);
	app.ui.update(0.0);
	app.ui.host.caps.selection_handles = crate::SelectionHandles::Teardrop;
	let line = |y| FieldLine {
		rect:     gfx::Rect::new(0.0, y, 110.0, 50.0),
		vertical: false,
		stops:    vec![(0, 0.0), (5, 110.0)],
	};
	app.ui.set_host_text(
		area,
		Some(HostText {
			element:   composer,
			text:      "hello".into(),
			live:      false,
			selection: (5, 5),
			frame:     gfx::Rect::new(0.0, 0.0, 110.0, 100.0),
			caret:     gfx::Rect::new(110.0, 50.0, 2.0, 50.0),
			lines:     vec![line(50.0)],
		}),
	);
	app.ui
		.on(area, EventKind::BeforeInput, |doc: &mut Document, _: &mut Event| {
			push_log(doc, "select")
		});
	let (row, text) = (gfx::Vec2::new(20.0, 25.0), gfx::Vec2::new(20.0, 75.0));
	let mut now = 0.0;
	for (at, target, selects) in [(row, menu, false), (text, composer, true)] {
		send(&mut app, touch_down(1, at.x, at.y), Some(target));
		now += tuning().long_press_ms;
		app.ui.update(now);
		app.ui.run_callbacks();
		send(&mut app, touch_up(1, at.x, at.y), Some(target));
		assert_eq!(!app.log.is_empty(), selects, "a hold at {at:?}");
	}

	assert!(!app.ui.host_takes_touch(text), "a host without text interaction takes none");
	app.ui.host.caps.text_interaction = true;
	assert!(!app.ui.host_takes_touch(row), "the menu's");
	assert!(app.ui.host_takes_touch(text), "the text's");
	app.ui.remove(menu);
	assert!(app.ui.host_takes_touch(row), "the text's again");
}

/// Copy with a text field holding the keys but nothing selected in it (a
/// terminal's hidden input) copies the document selection.
#[test]
fn copy_in_a_field_without_a_selection_copies_the_document_selection() {
	let (mut app, first, _) = paragraphs_app();
	let body = app.ui.body();
	let field = el(&mut app, body, Tag::Textarea);
	app.ui.focus(field);
	assert_eq!(app.ui.focused(), Some(field));
	let text = app.ui.children(first)[0];
	{
		let selection = Some(Selection {
			anchor: TextPos::new(&app.ui, text, 0),
			focus:  TextPos::new(&app.ui, text, 5),
		});
		super::select::set_selection(&mut app.ui, selection);
	};
	assert!(command(&mut app, EditCommand::Copy));
	assert_eq!(app.ui.input.copied.as_deref(), Some("first"));
}

#[test]
fn two_fingers_pinch_and_rotate_about_their_centroid() {
	let mut app = app();
	let body = app.ui.body();
	let a = el(&mut app, body, Tag::Div);
	let b = el(&mut app, body, Tag::Div);
	log_presses(&mut app, a);
	let name = move |event: &Event| if event.target == a { "a" } else { "b" };
	app.ui
		.on(body, EventKind::Magnify, move |doc: &mut Document, e: &mut Event| {
			push_log(
				doc,
				format!("magnify {} {:?} {:.2} @{},{}", name(e), e.phase, e.scale, e.x, e.y),
			);
		});
	app.ui
		.on(body, EventKind::Rotate, move |doc: &mut Document, e: &mut Event| {
			push_log(
				doc,
				format!("rotate {} {:?} {:.1} @{},{}", name(e), e.phase, e.rotation, e.x, e.y),
			);
		});
	let send = |app: &mut App, event: InputEvent| {
		handle(app, event, &move |_: &Document, x: f32, _: f32| {
			Hits::both(Some(if x < 150.0 { a } else { b }))
		})
	};
	send(&mut app, touch_down(1, 100.0, 100.0));
	send(&mut app, touch_down(2, 200.0, 100.0));
	send(&mut app, touch_move(2, 300.0, 100.0));
	send(&mut app, touch_move(2, 100.0, 300.0));
	send(&mut app, touch_up(1, 100.0, 100.0));
	send(&mut app, touch_move(2, 120.0, 300.0));
	send(&mut app, touch_up(2, 120.0, 300.0));
	assert_eq!(app.log, [
		"down",
		"cancel",
		"magnify b Began 1.00 @150,100",
		"rotate b Began 0.0 @150,100",
		"magnify b Changed 2.00 @200,100",
		"rotate b Changed 90.0 @100,200",
		"magnify b Ended 1.00 @100,200",
		"rotate b Ended 0.0 @100,200",
	]);
}

/// Logs the pointer events (and pinches) reaching `node` with their pointer
/// ids: `down 1`, `magnify`.
fn log_contacts(app: &mut App, node: NodeId) {
	for (kind, label) in [
		(EventKind::PointerDown, "down"),
		(EventKind::PointerMove, "move"),
		(EventKind::PointerCancel, "cancel"),
		(EventKind::PointerUp, "up"),
		(EventKind::Click, "click"),
	] {
		log_with(app, node, kind, label, |e| e.pointer.id.to_string());
	}
	log(app, node, EventKind::Magnify, "magnify");
}

#[test]
fn independent_buttons_do_not_steal_each_others_hold_timer_or_click() {
	let mut app = app();
	let body = app.ui.body();
	let a = el(&mut app, body, Tag::Button);
	let b = el(&mut app, body, Tag::Button);
	log(&mut app, a, EventKind::Click, "tap a");
	app.ui.on(b, EventKind::PointerDown, |doc, ev| {
		if ev.button == PointerButton::Secondary {
			push_log(doc, "held b");
			ev.prevent();
		}
	});
	log(&mut app, b, EventKind::Click, "tap b");
	send(&mut app, touch_down(1, 1.0, 1.0), Some(a));
	assert!(app.ui.input.raw_touches(), "the platform must deliver the other control's pointer");
	send(&mut app, touch_down(2, 20.0, 1.0), Some(b));
	assert!(state(&app, a, ElementState::ACTIVE) && state(&app, b, ElementState::ACTIVE));
	send(&mut app, touch_up(1, 1.0, 1.0), Some(a));
	assert!(state(&app, b, ElementState::ACTIVE));
	app.ui.update(tuning().long_press_ms);
	app.ui.run_callbacks();
	send(&mut app, touch_up(2, 20.0, 1.0), Some(b));
	assert_eq!(app.log, ["tap a", "held b"]);
}

#[test]
fn axis_drag_cancels_the_nested_tap_and_long_press() {
	let mut app = app();
	let body = app.ui.body();
	let drag = el(&mut app, body, Tag::Div);
	app.ui.set_attr(drag, "data-gesture-drag", "x");
	let tap = el(&mut app, drag, Tag::Button);
	log(&mut app, tap, EventKind::PointerCancel, "cancel");
	log(&mut app, tap, EventKind::Click, "tap");
	log(&mut app, drag, EventKind::PointerMove, "drag");
	send(&mut app, touch_down(1, 5.0, 5.0), Some(tap));
	send(&mut app, touch_move(1, 36.0, 6.0), Some(tap));
	assert_eq!(app.ui.next_timer_due(), None);
	send(&mut app, touch_up(1, 36.0, 6.0), Some(tap));
	assert_eq!(app.log, ["cancel", "drag"]);
}

#[test]
fn passive_edge_preserves_a_tap_and_takes_only_an_outward_horizontal_drag() {
	let mut app = app();
	let body = app.ui.body();
	let button = el(&mut app, body, Tag::Button);
	let strip = el(&mut app, body, Tag::Div);
	app.ui
		.set_style(button, "position:absolute;left:0;top:0;width:100px;height:60px");
	app.ui
		.set_style(strip, "position:absolute;left:0;top:0;width:16px;height:60px;z-index:2");
	app.ui.set_attr(strip, "data-gesture-edge", "right");
	log(&mut app, button, EventKind::Click, "tap");
	log(&mut app, button, EventKind::PointerCancel, "cancel");
	log(&mut app, strip, EventKind::PointerDown, "edge");
	send(&mut app, touch_down(1, 8.0, 12.0), Some(strip));
	send(&mut app, touch_up(1, 8.0, 12.0), Some(strip));
	send(&mut app, touch_down(2, 8.0, 12.0), Some(strip));
	send(&mut app, touch_move(2, 8.0, 40.0), Some(strip));
	send(&mut app, touch_up(2, 8.0, 40.0), Some(strip));
	send(&mut app, touch_down(3, 8.0, 12.0), Some(strip));
	send(&mut app, touch_move(3, 40.0, 12.0), Some(button));
	send(&mut app, touch_up(3, 40.0, 12.0), Some(button));
	assert_eq!(app.log, ["tap", "cancel", "edge"]);
}

#[test]
fn a_drag_handles_outset_passes_taps_to_the_field_under_it() {
	let mut app = app();
	let body = app.ui.body();
	let field = el(&mut app, body, Tag::Input);
	let handle = el(&mut app, body, Tag::Button);
	app.ui
		.set_style(field, "position:absolute;top:10px;left:0;width:180px;height:44px");
	app.ui
		.set_style(handle, "position:absolute;top:0;left:0;width:44px;height:10px;z-index:2");
	app.ui.set_attr(handle, "data-gesture-edge", "outset");
	log(&mut app, handle, EventKind::PointerDown, "grab");
	log(&mut app, handle, EventKind::Click, "open");
	send(&mut app, touch_down(1, 20.0, 25.0), Some(handle));
	send(&mut app, touch_up(1, 20.0, 25.0), Some(handle));
	assert_eq!(app.ui.focused(), Some(field));
	send(&mut app, touch_down(2, 20.0, 25.0), Some(handle));
	send(&mut app, touch_move(2, 20.0, 60.0), Some(field));
	send(&mut app, touch_up(2, 20.0, 60.0), Some(field));
	assert_eq!(app.log, ["grab"]);
	send(&mut app, touch_down(3, 20.0, 5.0), Some(handle));
	send(&mut app, touch_up(3, 20.0, 5.0), Some(handle));
	assert_eq!(app.log, ["grab", "grab", "open"]);
}

#[test]
fn accessory_pointer_activation_preserves_the_field() {
	let mut app = app();
	let body = app.ui.body();
	let field = el(&mut app, body, Tag::Input);
	let button = el(&mut app, body, Tag::Button);
	app.ui.set_attr(button, "data-preserve-focus", "");
	app.ui.focus(field);
	log(&mut app, button, EventKind::Click, "accessory");
	send(&mut app, down(1), Some(button));
	send(&mut app, up(), Some(button));
	assert_eq!(app.ui.focused(), Some(field));
	assert_eq!(app.log, ["accessory"]);
}

#[test]
fn a_preserving_bar_keeps_the_editor_yet_its_own_field_takes_focus() {
	let mut app = app();
	let body = app.ui.body();
	let editor = el(&mut app, body, Tag::Textarea);
	let bar = el(&mut app, body, Tag::Div);
	app.ui.set_attr(bar, "data-preserve-focus", "");
	let key = el(&mut app, bar, Tag::Button);
	let label = el(&mut app, key, Tag::Span);
	let search = el(&mut app, bar, Tag::Input);
	app.ui.focus(editor);
	send(&mut app, down(1), Some(label));
	send(&mut app, up(), Some(label));
	assert_eq!(app.ui.focused(), Some(editor), "a control under the bar leaves the editor");
	send(&mut app, down(1), Some(search));
	send(&mut app, up(), Some(search));
	assert_eq!(app.ui.focused(), Some(search), "a true field in the bar is typed into");
}

#[test]
fn field_chrome_focuses_its_input_but_not_over_a_button() {
	let mut app = app();
	let body = app.ui.body();
	let label = el(&mut app, body, Tag::Label);
	let icon = el(&mut app, label, Tag::Span);
	let field = el(&mut app, label, Tag::Input);
	let button = el(&mut app, label, Tag::Button);
	let glyph = el(&mut app, button, Tag::Span);
	app.ui.set_viewport(390.0, 470.0, 1.0);
	app.ui.update(0.0);

	let tap = |app: &mut App, node| {
		send(app, touch_down(1, 25.0, 12.0), Some(node));
		send(app, touch_up(1, 25.0, 12.0), Some(node));
	};
	tap(&mut app, icon);
	assert_eq!(app.ui.focused(), Some(field));
	tap(&mut app, glyph);
	assert_eq!(app.ui.focused(), Some(button));
	tap(&mut app, label);
	assert_eq!(app.ui.focused(), Some(field));

	app.ui.blur();
	app.ui.set_attr(field, "disabled", true);
	tap(&mut app, icon);
	assert_ne!(app.ui.focused(), Some(field));
}

#[test]
fn a_mouse_drag_past_the_slop_goes_to_its_declared_owner_only_that_way() {
	let mut app = app();
	let body = app.ui.body();
	let card = el(&mut app, body, Tag::Div);
	app.ui.set_attr(card, "data-gesture-drag", "x");
	let button = el(&mut app, card, Tag::Button);
	log(&mut app, button, EventKind::PointerCancel, "cancel");
	log(&mut app, button, EventKind::Click, "click");
	let to = |x: f32, y: f32| InputEvent::PointerMove {
		x,
		y,
		pointer: Pointer::MOUSE,
		mods: Modifiers::default(),
	};
	send(&mut app, down(1), Some(button));
	send(&mut app, to(5.0, 1.0), Some(button));
	assert!(!app.ui.gesture_won(card), "within the slop it is still the button's");
	send(&mut app, to(40.0, 3.0), Some(button));
	assert!(app.ui.gesture_won(card), "sideways past it the card holds the press");
	send(&mut app, up(), Some(button));
	assert_eq!(app.log, ["cancel"], "the button lost it: no click");
	app.log.clear();
	send(&mut app, down(1), Some(button));
	send(&mut app, to(2.0, 40.0), Some(button));
	assert!(!app.ui.gesture_won(card), "an undeclared way stays the button's");
	send(&mut app, up(), Some(button));
	assert_eq!(app.log, ["click"]);
}

#[test]
fn a_row_declining_a_direction_leaves_it_to_the_owner_around_it() {
	let mut app = app();
	let body = app.ui.body();
	let pager = el(&mut app, body, Tag::Div);
	app.ui.set_attr(pager, "data-gesture-drag", "x");
	let row = el(&mut app, pager, Tag::Div);
	// Actions only on the right swipe, and a pull up.
	app.ui.set_attr(row, "data-gesture-drag", "right up");
	let button = el(&mut app, row, Tag::Button);
	let to = |x: f32, y: f32| InputEvent::PointerMove {
		x,
		y,
		pointer: Pointer::MOUSE,
		mods: Modifiers::default(),
	};
	let drag = |app: &mut App, x: f32, y: f32| {
		send(app, down(1), Some(button));
		send(app, to(x, y), Some(button));
		let won = (app.ui.gesture_won(row), app.ui.gesture_won(pager));
		send(app, up(), Some(button));
		won
	};
	assert_eq!(drag(&mut app, 40.0, 1.0), (true, false), "right: the row's");
	assert_eq!(drag(&mut app, -40.0, 1.0), (false, true), "left: declined, the pager's");
	assert_eq!(drag(&mut app, 1.0, -40.0), (true, false), "up: in the row's list");
	assert_eq!(drag(&mut app, 1.0, 40.0), (false, false), "down: nobody's");
}

#[test]
fn a_modal_accessory_click_keeps_the_composing_field() {
	use crate::top_layer::{InputTrap, LayerTier};
	let mut app = app();
	let body = app.ui.body();
	let layer = el(&mut app, body, Tag::Div);
	let field = el(&mut app, layer, Tag::Input);
	let strip = el(&mut app, body, Tag::Div);
	let tab = el(&mut app, strip, Tag::Button);
	let command = el(&mut app, strip, Tag::Input);
	app.ui
		.show_top_layer(layer, LayerTier::Modal, InputTrap::Modal);
	app.ui.set_layer_accessory(layer, Some(strip));
	app.ui.focus(field);
	send(&mut app, InputEvent::Preedit { text: "ni".into(), cursor: None }, None);
	log(&mut app, tab, EventKind::Click, "tab");
	send(&mut app, down(1), Some(tab));
	send(&mut app, up(), Some(tab));
	assert_eq!(app.log, ["tab"], "the accessory still activates");
	assert_eq!(app.ui.focused(), Some(field), "without taking focus");
	assert_eq!(
		app.ui.node(field).input.field().preedit,
		Some(Preedit { text: "ni".into(), cursor: None }),
		"nor ending the composition"
	);
	send(&mut app, down(1), Some(command));
	send(&mut app, up(), Some(command));
	assert_eq!(app.ui.focused(), Some(command), "text in the accessory still takes focus");
}

#[test]
fn nested_modals_trap_tab_both_ways_and_hand_focus_back() {
	use crate::top_layer::{InputTrap, LayerTier};
	let mut app = app();
	let body = app.ui.body();
	let page = el(&mut app, body, Tag::Button);
	let outer = el(&mut app, body, Tag::Div);
	let a = el(&mut app, outer, Tag::Button);
	let b = el(&mut app, outer, Tag::Button);
	let inner = el(&mut app, body, Tag::Div);
	let c = el(&mut app, inner, Tag::Button);
	let d = el(&mut app, inner, Tag::Input);
	app.ui
		.show_top_layer(outer, LayerTier::Modal, InputTrap::Modal);
	app.ui.focus(b);
	app.ui
		.show_top_layer(inner, LayerTier::Modal, InputTrap::Modal);
	assert!(!app.ui.layer_exposes_branch(page), "assistive tech sees only the front band");
	assert!(!app.ui.layer_exposes_branch(a));
	let tab = |app: &mut App, shift| {
		send(app, key(Key::Tab, shift), None);
		app.ui.focused()
	};
	assert_eq!(tab(&mut app, false), Some(c));
	assert_eq!(tab(&mut app, false), Some(d));
	assert_eq!(tab(&mut app, false), Some(c), "wraps inside the front modal");
	assert_eq!(tab(&mut app, true), Some(d), "and backwards");
	app.ui.focus(page);
	assert_eq!(app.ui.focused(), Some(d), "nothing behind takes focus");
	app.ui.hide_top_layer(inner);
	assert_eq!(app.ui.focused(), Some(b), "the opener in the modal under it");
	assert!(app.ui.layer_exposes_branch(a));
	assert_eq!(tab(&mut app, false), Some(a), "Tab wraps in the remaining band");
	assert_eq!(tab(&mut app, true), Some(b));
	// An opener that went away: the band under it takes its first stop.
	app.ui
		.show_top_layer(inner, LayerTier::Modal, InputTrap::Modal);
	app.ui.focus(c);
	app.ui.set_layer_return_focus(inner, Some(a));
	app.ui.remove(a);
	app.ui.hide_top_layer(inner);
	assert_eq!(app.ui.focused(), Some(b));
}

#[test]
fn a_focus_boundary_keeps_tab_and_its_keydown_inside() {
	let mut app = app();
	let body = app.ui.body();
	let grid = el(&mut app, body, Tag::Div);
	log(&mut app, grid, EventKind::KeyDown, "grid");
	let bar = el(&mut app, grid, Tag::Div);
	app.ui.set_focus_boundary(bar, true);
	let field = el(&mut app, bar, Tag::Input);
	let close = el(&mut app, bar, Tag::Button);
	el(&mut app, body, Tag::Button);
	app.ui.focus(close);
	send(&mut app, key(Key::Tab, false), None);
	assert_eq!(app.ui.focused(), Some(field), "wraps inside the bar");
	send(&mut app, key(Key::Tab, true), None);
	assert_eq!(app.ui.focused(), Some(close));
	assert!(app.log.is_empty(), "the grid holding the bar never sees its Tab");
	send(&mut app, key(Key::Escape, false), None);
	assert_eq!(app.log, ["grid"], "other keys still bubble");
	assert_eq!(app.ui.tab_stops(bar), [field, close]);
}

#[test]
fn touch_action_none_keeps_drags_and_further_fingers_raw() {
	let (mut app, s, items) = scroller_app(".i{touch-action:none}");
	log_contacts(&mut app, items[0]);
	send(&mut app, touch_down(1, 50.0, 80.0), Some(items[0]));
	assert!(app.ui.input.raw_touches(), "hosts deliver further fingers raw");
	send(&mut app, touch_move(1, 50.0, 20.0), Some(items[0]));
	assert_eq!(scroll_top(&app, s), 0.0, "nothing pans under touch-action: none");
	send(&mut app, touch_down(2, 60.0, 80.0), Some(items[0]));
	send(&mut app, touch_move(2, 90.0, 40.0), Some(items[1]));
	send(&mut app, touch_move(1, 50.0, 10.0), Some(items[0]));
	send(&mut app, touch_up(2, 90.0, 40.0), None);
	send(&mut app, touch_up(1, 50.0, 10.0), Some(items[0]));
	assert_eq!(app.log, ["down 1", "move 1", "down 2", "move 2", "move 1", "up 2", "up 1"]);
	assert!(!app.ui.input.raw_touches(), "every finger lifted");
	assert!(!state(&app, items[0], ElementState::ACTIVE));
}

#[test]
fn touch_action_pan_y_pans_but_does_not_pinch() {
	let (mut app, s, items) = scroller_app(".i{touch-action:pan-y}");
	log_contacts(&mut app, items[0]);
	send(&mut app, touch_down(1, 50.0, 80.0), Some(items[0]));
	send(&mut app, touch_move(1, 50.0, 50.0), Some(items[0]));
	assert_eq!(scroll_top(&app, s), 30.0, "pan-y lets the finger pan vertically");
	send(&mut app, touch_down(2, 60.0, 80.0), Some(items[0]));
	send(&mut app, touch_up(2, 60.0, 80.0), Some(items[0]));
	send(&mut app, touch_up(1, 50.0, 50.0), Some(items[0]));
	assert_eq!(app.log, ["down 1", "cancel 1", "down 2", "up 2"], "no pinch");
}

#[test]
fn touch_action_without_the_axis_keeps_the_press_and_still_pinches() {
	let (mut app, s, items) = scroller_app(".i{touch-action:pan-x pinch-zoom}");
	log_contacts(&mut app, items[0]);
	send(&mut app, touch_down(1, 50.0, 80.0), Some(items[0]));
	assert!(!app.ui.input.raw_touches());
	send(&mut app, touch_move(1, 50.0, 50.0), Some(items[0]));
	assert_eq!(scroll_top(&app, s), 0.0, "pan-x forbids the vertical pan");
	send(&mut app, touch_down(2, 50.0, 90.0), Some(items[0]));
	send(&mut app, touch_up(1, 50.0, 50.0), Some(items[0]));
	send(&mut app, touch_up(2, 50.0, 90.0), Some(items[0]));
	assert_eq!(app.log, ["down 1", "move 1", "cancel 1", "magnify", "magnify"]);
}

/// Pen 7's primary press, move and lift at `(x, y)`.
fn pen_down(x: f32, y: f32) -> InputEvent {
	InputEvent::PointerDown {
		x,
		y,
		button: PointerButton::Primary,
		clicks: 1,
		pointer: PEN,
		mods: Modifiers::default(),
	}
}

fn pen_move(x: f32, y: f32) -> InputEvent {
	InputEvent::PointerMove { x, y, pointer: PEN, mods: Modifiers::default() }
}

fn pen_up(x: f32, y: f32) -> InputEvent {
	InputEvent::PointerUp {
		x,
		y,
		button: PointerButton::Primary,
		pointer: PEN,
		mods: Modifiers::default(),
	}
}

const PEN: Pointer = Pointer { kind: PointerType::Pen, id: 7, pressure: 0.4, ..Pointer::MOUSE };

#[test]
fn a_finger_landing_during_a_pen_press_is_raw_and_leaves_the_press_alone() {
	for direct in [false, true] {
		let mut app = app();
		app.ui.host.caps.direct_pens = direct;
		let body = app.ui.body();
		let canvas = el(&mut app, body, Tag::Div);
		log_contacts(&mut app, canvas);
		send(&mut app, pen_down(5.0, 5.0), Some(canvas));
		send(&mut app, touch_down(1, 40.0, 40.0), Some(canvas));
		assert!(app.ui.input.raw_touches(), "direct {direct}");
		send(&mut app, touch_move(1, 80.0, 80.0), Some(canvas));
		send(&mut app, touch_up(1, 80.0, 80.0), Some(canvas));
		assert_eq!(
			app.ui.input.pressed_pointer().map(|(p, _)| p.id),
			Some(7),
			"the pen still presses (direct {direct})"
		);
		send(&mut app, pen_move(9.0, 9.0), None);
		send(&mut app, pen_up(9.0, 9.0), Some(canvas));
		assert_eq!(
			app.log,
			["down 7", "down 1", "move 1", "up 1", "move 7", "up 7", "click 7"],
			"direct {direct}"
		);
	}
}

#[test]
fn a_pen_pans_and_taps_like_a_finger_where_pens_touch_the_screen() {
	for direct in [false, true] {
		let (mut app, s, items) = scroller_app("");
		app.ui.host.caps.direct_pens = direct;
		log_presses(&mut app, items[0]);
		send(&mut app, pen_down(50.0, 80.0), Some(items[0]));
		send(&mut app, pen_move(50.0, 50.0), Some(items[0]));
		send(&mut app, pen_up(50.0, 50.0), Some(items[0]));
		if direct {
			assert_eq!(scroll_top(&app, s), 30.0, "the content follows the pen");
			assert_eq!(app.log, ["enter", "down", "cancel"]);
		} else {
			assert_eq!(scroll_top(&app, s), 0.0, "a tablet's pen drags like a mouse");
			assert_eq!(app.log, ["enter", "down", "move", "up", "click"]);
		}
	}

	let (mut app, _, items) = scroller_app("");
	app.ui.host.caps.direct_pens = true;
	log_presses(&mut app, items[1]);
	send(&mut app, pen_move(50.0, 50.0), Some(items[1]));
	assert!(state(&app, items[1], ElementState::HOVER), "a hovering pen hovers");
	send(&mut app, pen_down(50.0, 50.0), Some(items[1]));
	send(&mut app, pen_up(52.0, 54.0), Some(items[1]));
	assert_eq!(app.log, ["enter", "move", "down", "up", "click"], "within the slop: a tap");
	assert_eq!(app.ui.input.tapped, Some(PointerType::Pen));
}

#[test]
fn a_pen_that_touches_the_screen_hovers_nothing_once_its_contact_ends() {
	for direct in [false, true] {
		// A tap: the finger that scrolls next moves rows over where the pen was.
		let (mut app, s, items) = scroller_app("");
		app.ui.host.caps.direct_pens = direct;
		log_presses(&mut app, items[0]);
		log(&mut app, items[0], EventKind::PointerLeave, "leave");
		send_real(&mut app, pen_down(50.0, 50.0));
		assert!(state(&app, items[0], ElementState::HOVER), "the tip hovers while it is down");
		send_real(&mut app, pen_up(50.0, 50.0));
		if direct {
			assert_eq!(app.log, ["enter", "down", "up", "click", "leave"]);
			assert_eq!(app.ui.input.pointer(), None);
		}
		for (event, y) in [(touch_down as fn(u32, f32, f32) -> _, 90.0), (touch_move, 10.0)] {
			send_real(&mut app, event(1, 50.0, y));
		}
		send_real(&mut app, touch_up(1, 50.0, 10.0));
		assert!(scroll_top(&app, s) > 50.0, "the finger scrolled the next row there");
		app.ui.update(0.0);
		app.ui.update_hover();
		if direct {
			assert_eq!(app.ui.input.hovered(), None, "nothing points at the next row");
		} else {
			assert_eq!(app.ui.input.hovered(), Some(items[1]), "a tablet's pen still points");
		}
	}

	// A pan and a canceled press let go as a lift does.
	for end in [pen_move(50.0, 20.0), InputEvent::PointerCancel { id: PEN.id }] {
		let (mut app, _, items) = scroller_app("");
		app.ui.host.caps.direct_pens = true;
		send_real(&mut app, pen_down(50.0, 80.0));
		send_real(&mut app, end);
		assert!(!state(&app, items[0], ElementState::HOVER));
		assert_eq!(app.ui.input.pointer(), None);
	}
}

#[test]
fn pencil_gestures_reach_the_focused_element_and_bubble() {
	let (mut app, input) = field_app();
	app.ui.blur();
	let root = app.ui.root();
	app.ui
		.on(root, EventKind::Pencil, |doc: &mut Document, e: &mut Event| {
			let pencil = e.pencil.expect("pencil details");
			let at = e.target;
			push_log(
				doc,
				format!(
					"{:?} {:?} {:?} @{},{} focused:{}",
					pencil.gesture,
					pencil.preferred,
					e.phase,
					e.x,
					e.y,
					doc.focused() == Some(at)
				),
			);
		});
	let tap = Pencil {
		gesture:   PencilGesture::DoubleTap,
		preferred: PencilAction::SwitchEraser,
		hover:     None,
	};
	send(&mut app, InputEvent::Pencil { pencil: tap, phase: ScrollPhase::None }, None);
	app.ui.focus(input);
	let squeeze = Pencil {
		gesture:   PencilGesture::Squeeze,
		preferred: PencilAction::ShowContextualPalette,
		hover:     Some(gfx::Vec2::new(12.0, 34.0)),
	};
	send(&mut app, InputEvent::Pencil { pencil: squeeze, phase: ScrollPhase::Ended }, None);
	assert_eq!(app.log, [
		"DoubleTap SwitchEraser None @0,0 focused:false",
		"Squeeze ShowContextualPalette Ended @12,34 focused:true",
	]);
}

#[test]
fn predicted_samples_ride_on_the_next_moves_pointer_moves_only() {
	let mut app = app();
	let body = app.ui.body();
	let canvas = el(&mut app, body, Tag::Div);
	log_with(&mut app, canvas, EventKind::PointerMove, "move", |e| {
		e.predicted
			.iter()
			.map(|s| format!("{},{}@{}", s.x, s.y, s.time))
			.collect::<Vec<_>>()
			.join(" ")
	});
	let sample =
		|x: f32, time: f64| PointerSample { x, y: 1.0, pressure: 0.5, tilt: gfx::Vec2::ZERO, time };
	app.ui.set_input_time(100.0);
	app.ui
		.set_predicted(vec![sample(4.0, 108.0), sample(6.0, 116.0)]);
	send(&mut app, move_to(), Some(canvas));
	send(&mut app, move_to(), Some(canvas));
	assert_eq!(app.log, ["move 4,1@108 6,1@116", "move"]);
}

/// A primary press at viewport `(x, y)`.
fn press_at(x: f32, y: f32) -> InputEvent {
	InputEvent::PointerDown {
		x,
		y,
		button: PointerButton::Primary,
		clicks: 1,
		pointer: Pointer::MOUSE,
		mods: Modifiers::default(),
	}
}

/// A primary release at viewport `(x, y)`.
fn release_at(x: f32, y: f32) -> InputEvent {
	InputEvent::PointerUp {
		x,
		y,
		button: PointerButton::Primary,
		pointer: Pointer::MOUSE,
		mods: Modifiers::default(),
	}
}

/// The overlay scrollbar is held while the pointer is over its edge band; a
/// press there centers the thumb under the pointer and drags it, even past
/// the container, and reaches no element (no press, no click).
#[test]
fn a_press_on_an_overlay_scrollbar_drags_its_thumb() {
	// 200×100 over 1000px of content: the thumb runs 96px (2px insets) and
	// is 24px long, so 72px of travel maps onto 900px of scroll.
	let (mut app, s, _) = scroller_app(".s{width:200px}");
	log(&mut app, s, EventKind::PointerDown, "down");
	log(&mut app, s, EventKind::Click, "click");
	send_real(&mut app, move_at(100.0, 50.0));
	assert_eq!(app.ui.input.bar(), None, "away from the edge");
	send_real(&mut app, move_at(195.0, 50.0));
	assert_eq!(app.ui.input.bar(), Some(s), "over the edge band");
	assert_eq!(app.ui.input.cursor, Cursor::Default);

	send_real(&mut app, press_at(195.0, 50.0));
	assert_eq!(scroll_top(&app, s), 450.0, "the track press centers the thumb at the pointer");
	send_real(&mut app, move_at(400.0, 74.0));
	assert_eq!(scroll_top(&app, s), 750.0, "the thumb follows the pointer off the container");
	send_real(&mut app, move_at(400.0, 500.0));
	assert_eq!(scroll_top(&app, s), 900.0, "clamped to the end");
	send_real(&mut app, release_at(400.0, 500.0));
	assert!(app.log.is_empty(), "the page saw no press or click: {:?}", app.log);
	assert_eq!(app.ui.input.bar(), None, "released off the band");
}

/// A laid-out `textarea.t` at the top left: 100×50 content, 4px padding and a
/// 1px border (a 110×60 border box), styled further by `css`.
fn resizer_app(css: &str) -> (App, NodeId) {
	let mut app = app();
	let sheet = format!(
		"html,body{{margin:0}}.t{{display:block;width:100px;height:50px;padding:4px;border:1px \
		 solid}}{css}"
	);
	let errors = app.ui.add_sheet("resize.css", &sheet);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let t = el(&mut app, body, Tag::Textarea);
	app.ui.add_class(t, "t");
	app.ui.update(0.0);
	(app, t)
}

/// Drags from viewport `from` to `to` and releases there.
fn drag(app: &mut App, from: (f32, f32), to: (f32, f32)) {
	send_real(app, press_at(from.0, from.1));
	send_real(app, move_at(to.0, to.1));
	send_real(app, release_at(to.0, to.1));
	app.ui.update(16.0);
}

/// The grip in the padding box's bottom-right corner shows the resize
/// cursor; dragging it moves the border box's corner with the pointer by
/// setting the content-box `width` and `height`, and the textarea sees no
/// press or click.
#[test]
fn dragging_a_resizer_moves_the_box_corner_with_the_pointer() {
	let (mut app, t) = resizer_app(".t{resize:both}");
	log(&mut app, t, EventKind::PointerDown, "down");
	log(&mut app, t, EventKind::Click, "click");
	send_real(&mut app, move_at(50.0, 30.0));
	assert_eq!(app.ui.input.cursor, Cursor::Text, "over the text");
	send_real(&mut app, move_at(104.0, 54.0));
	assert_eq!(app.ui.input.cursor, Cursor::NwseResize, "over the grip");

	send_real(&mut app, press_at(104.0, 54.0));
	send_real(&mut app, move_at(300.0, 300.0));
	assert_eq!(app.ui.input.cursor, Cursor::NwseResize, "off the grip while resizing");
	send_real(&mut app, move_at(134.0, 74.0));
	send_real(&mut app, release_at(134.0, 74.0));
	app.ui.update(16.0);
	let size = app.ui.box_size(t);
	assert_eq!([size.w, size.h], [140.0, 80.0]);
	assert!(app.log.is_empty(), "the page saw no press or click: {:?}", app.log);
}

/// One-axis resizers leave the other size alone, `block` and `inline`
/// following the writing mode; no size goes below the padding and border
/// plus the 12px grip.
#[test]
fn resizers_keep_to_their_axes_and_a_least_size() {
	for (css, expected) in [
		("resize:horizontal", [140.0, 60.0]),
		("resize:vertical", [110.0, 80.0]),
		("resize:inline", [140.0, 60.0]),
		("resize:block", [110.0, 80.0]),
		("resize:block;writing-mode:vertical-rl", [140.0, 60.0]),
	] {
		let (mut app, t) = resizer_app(&format!(".t{{{css}}}"));
		drag(&mut app, (104.0, 54.0), (134.0, 74.0));
		let size = app.ui.box_size(t);
		assert_eq!([size.w, size.h], expected, "{css}");
	}
	let (mut app, t) = resizer_app(".t{resize:both}");
	drag(&mut app, (104.0, 54.0), (0.0, 0.0));
	let size = app.ui.box_size(t);
	assert_eq!([size.w, size.h], [22.0, 22.0], "10px of padding and border plus the grip");
}

/// Under `zoom`, the corner still follows the pointer in window px while
/// the sizes written are the element's own px.
#[test]
fn a_zoomed_resizer_follows_the_pointer() {
	let (mut app, t) = resizer_app(".t{resize:both;zoom:2;box-sizing:border-box}");
	// A 100×50 border box at zoom 2: 200×100 window px, grip by (198, 98).
	drag(&mut app, (192.0, 92.0), (222.0, 112.0));
	let size = app.ui.box_size(t);
	assert_eq!([size.w, size.h], [230.0, 120.0]);
}

/// Textareas don't resize unless a sheet says so, and `resize` takes only on
/// a scroll container: elsewhere the corner press reaches the element.
#[test]
fn resize_takes_only_where_set_on_a_scroll_container() {
	for css in ["", ".t{resize:both;overflow:visible}"] {
		let (mut app, t) = resizer_app(css);
		log(&mut app, t, EventKind::PointerDown, "down");
		send_real(&mut app, move_at(104.0, 54.0));
		assert_eq!(app.ui.input.cursor, Cursor::Text, "{css:?}");
		drag(&mut app, (104.0, 54.0), (134.0, 74.0));
		let size = app.ui.box_size(t);
		assert_eq!([size.w, size.h], [110.0, 60.0], "{css:?}");
		assert_eq!(app.log, ["down"], "{css:?}");
	}
}

/// Dragging a selection past the edge of a horizontal scroller scrolls it
/// on every frame, and the selection follows into the text scrolled in;
/// back inside, it stops.
#[test]
fn a_selection_drag_past_a_scroller_edge_autoscrolls_it() {
	let mut app = app();
	let errors = app.ui.add_sheet(
		"auto.css",
		"html,body{ margin:0 }.p{width:100px;overflow-x:auto;white-space:pre}",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let p = el(&mut app, body, Tag::Div);
	app.ui.add_class(p, "p");
	app.ui.append_text(p, &"0123456789".repeat(20));
	app.ui.update(0.0);
	send_real(&mut app, press_at(2.0, 5.0));
	send_real(&mut app, move_at(140.0, 5.0));
	let first = selection_text(&app.ui).len();
	let mut t = 0.0;
	for _ in 0..10 {
		t += 16.0;
		assert!(app.ui.update(t), "frames keep coming while past the edge");
	}
	let x = app.ui.node(p).scroll[0];
	assert!(x > 0.0, "scrolled right");
	assert!(selection_text(&app.ui).len() > first, "the selection grew into the scrolled-in text");

	send_real(&mut app, move_at(50.0, 5.0));
	t += 16.0;
	app.ui.update(t);
	t += 16.0;
	app.ui.update(t);
	assert_eq!(app.ui.node(p).scroll[0], x, "inside the edge it stops");
	send_real(&mut app, release_at(50.0, 5.0));
}

#[test]
fn a_long_press_selection_drag_autoscrolls_inside_the_scroller_edge() {
	let mut app = app();
	let errors = app.ui.add_sheet(
		"touch-auto.css",
		"html,body{margin:0}.p{width:200px;height:200px;overflow-y:auto;white-space:pre}",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let p = el(&mut app, body, Tag::Div);
	app.ui.add_class(p, "p");
	let text: String = (0..80).map(|i| format!("line {i}\n")).collect();
	app.ui.append_text(p, &text);
	app.ui.update(0.0);

	send_real(&mut app, touch_down(1, 4.0, 174.0));
	let mut t = tuning().long_press_ms;
	app.ui.update(t);
	app.ui.run_callbacks();
	assert_eq!(selection_text(&app.ui), "line");
	send_real(&mut app, touch_move(1, 4.0, 181.0));
	t += 200.0;
	app.ui.update(t);
	assert_eq!(app.ui.node(p).scroll[1], 0.0, "a nudge at the edge does not scroll");
	send_real(&mut app, touch_move(1, 4.0, 197.0));
	let first = selection_text(&app.ui).len();
	for _ in 0..20 {
		t += 16.0;
		app.ui.update(t);
	}
	let y = app.ui.node(p).scroll[1];
	assert!(y > 0.0, "a drag held inside the bottom edge scrolls");
	assert!(selection_text(&app.ui).len() > first, "the selection follows into new text");

	send_real(&mut app, touch_up(1, 4.0, 197.0));
	app.ui.update(t + 300.0);
	assert_eq!(app.ui.node(p).scroll[1], y, "lifting the finger stops scrolling");
}

/// Wheeling a scroller while a selection drag holds the button still extends
/// the selection to the text scrolled under the pointer, without a move.
#[test]
fn wheeling_during_a_selection_drag_extends_it_to_the_text_under_the_pointer() {
	let mut app = app();
	let errors = app.ui.add_sheet(
		"wheel-select.css",
		"html,body{ margin:0 }.p{width:200px;height:40px;overflow-y:auto;white-space:pre}",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let p = el(&mut app, body, Tag::Div);
	app.ui.add_class(p, "p");
	let text: String = (0..40).map(|i| format!("line {i}\n")).collect();
	app.ui.append_text(p, &text);
	app.ui.update(0.0);
	send_real(&mut app, press_at(2.0, 5.0));
	send_real(&mut app, move_at(30.0, 30.0));
	let before = selection_text(&app.ui).len();
	send_real(&mut app, InputEvent::Wheel {
		x:        30.0,
		y:        30.0,
		dx:       0.0,
		dy:       200.0,
		precise:  true,
		phase:    ScrollPhase::Changed,
		momentum: ScrollPhase::None,
		mods:     Modifiers::default(),
	});
	app.ui.update(16.0);
	assert!(app.ui.node(p).scroll[1] > 0.0, "the wheel scrolled the box");
	assert!(
		selection_text(&app.ui).len() > before,
		"the selection followed the text scrolled under the still pointer"
	);
	send_real(&mut app, release_at(30.0, 30.0));
}

#[test]
fn typed_views_match_their_kinds_and_wheel_writes_back() {
	let node = NodeId::default();
	let mut key = Event::new(EventKind::KeyDown, node);
	key.key = Some(Key::Enter);
	key.mods.shift = true;
	let view = key.as_key().expect("a KeyDown is a key event");
	assert_eq!((view.key, view.mods.shift), (Key::Enter, true));
	assert!(key.as_pointer().is_none() && key.as_drag().is_none() && key.as_wheel_mut().is_none());

	let mut click = Event::new(EventKind::Click, node);
	(click.x, click.y, click.clicks) = (3.0, 4.0, 2);
	let view = click.as_pointer().expect("a Click is a pointer event");
	assert_eq!((view.x, view.y, view.clicks), (3.0, 4.0, 2));
	assert!(click.as_key().is_none(), "no key view for a Click");

	let mut wheel = Event::new(EventKind::Wheel, node);
	wheel.delta = gfx::Vec2::new(0.0, 40.0);
	let view = wheel.as_wheel_mut().expect("a Wheel has a wheel view");
	*view.delta = gfx::Vec2::new(view.delta[1], 0.0);
	assert_eq!(wheel.delta, gfx::Vec2::new(40.0, 0.0), "the view writes the event's deltas");
	assert!(wheel.as_pointer().is_none());

	let drop = Event::new(EventKind::Drop, node);
	assert!(drop.as_drag().is_some_and(|d| d.data.is_none()));
	assert!(Event::new(EventKind::Focus, node).as_drag().is_none());
}

/// CSS transition and animation ends reach listeners on the element and its
/// ancestors with the property or animation name; with no listener nothing
/// is recorded.
#[test]
fn motion_ends_dispatch_only_with_listeners() {
	use crate::css::Property;
	let mut app = app();
	let errors = app.ui.add_sheet(
		"motion.css",
		".box{opacity:1;transition:opacity 100ms linear}
		.box.off{opacity:0}
		.box.spin{animation:spin 50ms linear}
		@keyframes spin{from{opacity:0}to{opacity:1}}",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let parent = el(&mut app, body, Tag::Div);
	let node = el(&mut app, parent, Tag::Div);
	app.ui.add_class(node, "box");
	app.ui.update(0.0);
	app.ui.add_class(node, "off");
	app.ui.update(10.0);
	app.ui.update(200.0);
	assert!(!app.ui.anim.motion.pending(), "nothing listens");

	let kinds = [
		EventKind::TransitionEnd,
		EventKind::TransitionCancel,
		EventKind::AnimationEnd,
		EventKind::AnimationCancel,
	];
	for kind in kinds {
		app.ui
			.on(parent, kind, move |doc: &mut Document, ev: &mut Event| {
				assert_eq!(ev.target, node);
				let name = ev.animation.as_deref().unwrap_or_default();
				let opacity = ev.property == Some(Property::Opacity);
				push_log(doc, format!("{} {opacity} {name}", ev.kind.dom_name()));
			});
	}
	app.ui.remove_class(node, "off");
	app.ui.update(210.0);
	app.ui.update(260.0);
	app.ui.add_class(node, "off");
	app.ui.update(270.0);
	app.ui.dispatch_pending();
	assert_eq!(app.log, ["transitioncancel true "], "retargeting cancels the running one");
	app.ui.update(400.0);
	app.ui.dispatch_pending();
	assert_eq!(app.log.borrow()[1..], ["transitionend true "]);
	app.ui.add_class(node, "spin");
	app.ui.update(410.0);
	app.ui.update(500.0);
	app.ui.dispatch_pending();
	assert_eq!(app.log.borrow()[2..], ["animationend false spin"]);
	app.ui.remove_class(node, "spin");
	app.ui.update(510.0);
	app.ui.dispatch_pending();
	assert_eq!(app.log.len(), 3, "a finished animation that goes is no cancel");
	app.ui.add_class(node, "spin");
	app.ui.update(520.0);
	app.ui.remove_class(node, "spin");
	app.ui.update(530.0);
	app.ui.dispatch_pending();
	assert_eq!(app.log.borrow()[3..], ["animationcancel false spin"]);
}

/// The runs of input `input`'s published line: whether it ends in an
/// ellipsis (a run without source text) and its width.
fn shown_line(app: &App, input: NodeId) -> (bool, f32) {
	let para = &app
		.ui
		.node(input)
		.layout
		.inline
		.as_ref()
		.expect("laid out")
		.paragraph;
	let line = &para.lines[0];
	let ellipsis = line
		.runs
		.last()
		.is_some_and(|run| run.text_range.is_empty() && !run.glyphs.is_empty());
	(ellipsis, line.width)
}

#[test]
#[expect(clippy::literal_string_with_formatting_args, reason = "test CSS contains braces")]
fn an_unfocused_input_ends_in_an_ellipsis_and_a_focused_one_scrolls() {
	let mut app = app();
	let errors = app.ui.add_sheet(
		"t.css",
		"html,body{margin:0}input{width:80px;padding:0;border:0;font:14px/20px \
		 sans-serif;text-overflow:ellipsis}",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let input = el(&mut app, body, Tag::Input);
	app.ui
		.set_input_value(input, "a value much too long for an eighty pixel field");
	app.ui.update(0.0);
	let (ellipsis, width) = shown_line(&app, input);
	assert!(ellipsis, "unfocused: the line ends in …");
	assert!(width <= 80.0 + 0.01, "cut to the field: {width}");
	assert_eq!(app.ui.node(input).input.scroll_x, 0.0);

	app.ui.focus(input);
	app.ui.update(16.0);
	let (ellipsis, width) = shown_line(&app, input);
	assert!(!ellipsis, "focused: the whole value");
	assert!(width > 80.0, "it overflows: {width}");
	assert!(app.ui.node(input).input.scroll_x > 0.0, "scrolled to the caret at the end");

	app.ui.blur();
	app.ui.update(32.0);
	assert!(shown_line(&app, input).0, "cut again once it loses focus");
	assert_eq!(app.ui.node(input).input.scroll_x, 0.0);

	// A value that fits shows whole, and `clip` never cuts.
	app.ui.set_input_value(input, "short");
	app.ui.update(48.0);
	assert!(!shown_line(&app, input).0);
	app.ui
		.set_input_value(input, "a value much too long for an eighty pixel field");
	app.ui.set_style(input, "text-overflow:clip");
	app.ui.update(64.0);
	assert!(!shown_line(&app, input).0, "clip: no ellipsis");
}

/// A scroller app on a host with middle-button scrolling, scrolled to 300,
/// and the scroller, an item in it and the time.
fn middle_app() -> (App, NodeId, NodeId, f64) {
	let (mut app, s, items) = scroller_app("");
	app.ui.host.caps.middle_scroll = true;
	app.ui.set_scroll(s, 0.0, 300.0);
	(app, s, items[3], 0.0)
}

fn middle_down(y: f32) -> InputEvent {
	button_down(y, PointerButton::Auxiliary)
}

fn button_down(y: f32, button: PointerButton) -> InputEvent {
	InputEvent::PointerDown {
		x: 50.0,
		y,
		button,
		clicks: 1,
		pointer: Pointer::MOUSE,
		mods: Modifiers::default(),
	}
}

fn middle_up(y: f32) -> InputEvent {
	InputEvent::PointerUp {
		x: 50.0,
		y,
		button: PointerButton::Auxiliary,
		pointer: Pointer::MOUSE,
		mods: Modifiers::default(),
	}
}

fn mouse_to(y: f32) -> InputEvent {
	InputEvent::PointerMove { x: 50.0, y, pointer: Pointer::MOUSE, mods: Modifiers::default() }
}

/// Plays `n` 16 ms frames from `t`; how far `s` scrolled in them.
fn play(app: &mut App, s: NodeId, t: &mut f64, n: usize) -> f32 {
	let from = scroll_top(app, s);
	for _ in 0..n {
		*t += 16.0;
		app.ui.update(*t);
		app.ui.run_callbacks();
	}
	scroll_top(app, s) - from
}

#[test]
fn a_middle_click_scrolls_toward_the_pointer_until_the_next_press() {
	let (mut app, s, item, mut t) = middle_app();
	log(&mut app, item, EventKind::PointerDown, "down");
	log(&mut app, item, EventKind::PointerMove, "move");
	send(&mut app, middle_down(50.0), Some(item));
	send(&mut app, middle_up(50.0), Some(item));
	assert_eq!(app.ui.input.cursor(), Cursor::AllScroll);
	send(&mut app, mouse_to(60.0), Some(item));
	// Past the fade of the scrollbar the pointer flashed.
	assert_eq!(play(&mut app, s, &mut t, 100), 0.0, "rests near the origin");
	assert!(!app.ui.update(t + 16.0), "and asks for no frames there");
	t += 16.0;

	send(&mut app, mouse_to(110.0), Some(item));
	assert_eq!(app.ui.input.cursor(), Cursor::SResize);
	let near = play(&mut app, s, &mut t, 20);
	send(&mut app, mouse_to(170.0), Some(item));
	let far = play(&mut app, s, &mut t, 20);
	assert!(near > 0.0 && far > 2.0 * near, "faster farther out: {near}, {far}");
	send(&mut app, mouse_to(-70.0), Some(item));
	assert_eq!(app.ui.input.cursor(), Cursor::NResize);
	assert!(play(&mut app, s, &mut t, 10) < 0.0, "back above the origin");

	app.log.clear();
	assert!(send(&mut app, button_down(-70.0, PointerButton::Primary), Some(item)));
	assert!(app.log.is_empty(), "the press only ends it: {:?}", app.log);
	assert_eq!(app.ui.input.cursor(), Cursor::Default);
	assert_eq!(play(&mut app, s, &mut t, 10), 0.0);
	send(&mut app, mouse_to(60.0), Some(item));
	assert_eq!(app.log, ["move"], "the pointer is the content's again");
}

#[test]
fn a_middle_button_held_while_scrolling_ends_with_its_release() {
	let (mut app, s, item, mut t) = middle_app();
	send(&mut app, middle_down(50.0), Some(item));
	send(&mut app, mouse_to(150.0), Some(item));
	assert!(play(&mut app, s, &mut t, 10) > 0.0);
	// Back at the origin, it was still a drag.
	send(&mut app, mouse_to(50.0), Some(item));
	send(&mut app, middle_up(50.0), Some(item));
	assert!(!app.ui.middle_scrolling());
	send(&mut app, mouse_to(150.0), Some(item));
	assert_eq!(play(&mut app, s, &mut t, 10), 0.0);
}

#[test]
fn a_rest_at_the_origin_does_not_make_up_for_its_time() {
	let (mut app, s, item, mut t) = middle_app();
	send(&mut app, middle_down(50.0), Some(item));
	send(&mut app, middle_up(50.0), Some(item));
	send(&mut app, mouse_to(110.0), Some(item));
	let moving = play(&mut app, s, &mut t, 10);
	send(&mut app, mouse_to(50.0), Some(item));
	t += 5000.0;
	send(&mut app, mouse_to(110.0), Some(item));
	let resumed = play(&mut app, s, &mut t, 10);
	assert!(resumed > 0.0 && resumed <= moving + 1.0, "{resumed} after {moving}");
}

#[test]
fn keys_the_wheel_and_a_blurred_window_end_a_middle_scroll_and_only_escape_is_taken() {
	let key = |key| InputEvent::KeyDown {
		key,
		mods: Modifiers::default(),
		repeat: false,
		physical: Physical::default(),
	};
	let cases = [
		(key(Key::Escape), 0),
		(key(Key::Char('a')), 1),
		(wheel(10.0, ScrollPhase::None, ScrollPhase::None), 1),
		(InputEvent::WindowFocus(false), 0),
	];
	for (event, seen) in cases {
		let (mut app, s, item, mut t) = middle_app();
		let body = app.ui.body();
		send(&mut app, middle_down(50.0), Some(item));
		send(&mut app, middle_up(50.0), Some(item));
		send(&mut app, mouse_to(110.0), Some(item));
		assert!(play(&mut app, s, &mut t, 5) > 0.0);
		log(&mut app, body, EventKind::KeyDown, "event");
		log_with(&mut app, body, EventKind::Wheel, "event", |e| {
			assert!(e.momentum == ScrollPhase::Ended || e.momentum == ScrollPhase::None);
			format!("{:?}", e.momentum)
		});
		let what = format!("{event:?}");
		let taken = send(&mut app, event, Some(item));
		assert!(!app.ui.middle_scrolling(), "{what}");
		let others = app
			.log
			.borrow()
			.iter()
			.filter(|l| *l != "event Ended")
			.count();
		assert_eq!(others, seen, "{what}: {:?}", app.log);
		assert!(taken || !what.contains("Escape"), "Escape is taken");
	}
}

#[test]
fn a_middle_press_scrolls_only_where_the_host_the_content_and_its_handlers_allow() {
	// The host has no such gesture.
	let (mut app, _, item, _) = middle_app();
	app.ui.host.caps.middle_scroll = false;
	send(&mut app, middle_down(50.0), Some(item));
	assert!(!app.ui.middle_scrolling());
	// Nothing around the press scrolls.
	let (mut app, ..) = middle_app();
	let body = app.ui.body();
	send(&mut app, middle_down(50.0), Some(body));
	assert!(!app.ui.middle_scrolling());
	// A handler takes the press (a tab closing).
	let (mut app, _, item, _) = middle_app();
	app.ui
		.on(item, EventKind::PointerDown, |_: &mut Document, ev: &mut Event| ev.prevent());
	send(&mut app, middle_down(50.0), Some(item));
	assert!(!app.ui.middle_scrolling());
	// The primary button never starts it.
	let (mut app, _, item, _) = middle_app();
	send(&mut app, button_down(50.0, PointerButton::Primary), Some(item));
	assert!(!app.ui.middle_scrolling());
}

#[test]
fn a_middle_scroll_outlives_its_element_and_ends_when_its_scroller_leaves() {
	let (mut app, s, item, mut t) = middle_app();
	send(&mut app, middle_down(50.0), Some(item));
	send(&mut app, middle_up(50.0), Some(item));
	send(&mut app, mouse_to(110.0), Some(item));
	play(&mut app, s, &mut t, 5);
	// As a virtual list unmounts a row scrolled out of view.
	app.ui.remove(item);
	play(&mut app, s, &mut t, 1);
	assert!(play(&mut app, s, &mut t, 5) > 0.0);
	assert!(app.ui.middle_scrolling());
	app.ui.remove(s);
	t += 16.0;
	app.ui.update(t);
	app.ui.run_callbacks();
	assert!(!app.ui.middle_scrolling());
}
