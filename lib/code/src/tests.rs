//! The code view mounted headless on real layout, soft wrap on over lines
//! past the worker's long-line limit: the rows it shows follow their
//! line's rows as background measurements land (stand-ins, then the
//! worker's row starts), and an inline view of many such lines goes idle.

use std::{
	cell::RefCell,
	fmt::Write as _,
	rc::Rc,
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
	time::{Duration, Instant},
};

use stencil_math::Vec2;
use stencil_textbuf::{ChangeSet, EditKind, Rope, Selection, Selections, Transaction, encoding};
use stencil_thread::Wake;
use stencil_ui::{
	Document as UiDocument, EditCommand, HostRequest, InputEvent, Pointer, PointerButton,
	ScrollPhase,
	css::{Keyword as K, Property as P},
};

use super::{CodeView, Layout, WrapIndent, WrapMode};
use crate::{
	CodeAction, CodeHandle, Document, FileMeta, Kind, LineRange, limits, sticky::MAX_STICKY_LINES,
};

/// The host requests the view made since the last call.
fn requests(app: &mut App) -> Vec<HostRequest> {
	let mut out = Vec::new();
	app.ui.drain_host_requests(&mut out);
	out
}

/// The primary selection the view offered since the last call.
fn offered_primary(app: &mut App) -> Option<String> {
	requests(app).into_iter().rev().find_map(|r| match r {
		HostRequest::PrimarySelection(text) => Some(text),
		_ => None,
	})
}

/// A host with one code view over one document.
struct App {
	/// The UI document.
	ui:     UiDocument,
	/// The code view handle.
	code:   CodeHandle,
	/// The document.
	doc:    Rc<RefCell<Document>>,
	/// The atom hovers the view reported, in order.
	hovers: Rc<RefCell<Vec<Option<crate::AtomHover>>>>,
	/// The gutter runnables the view asked the host to execute, in order.
	runs:   Rc<RefCell<Vec<crate::Runnable>>>,
}

/// A code view laid out as `layout` over `text` named `path` in a `w`×`h`
/// viewport, and the count of the document's wakes.
fn app_as(path: &str, text: &str, layout: Layout, w: f32, h: f32) -> (App, Arc<AtomicU64>) {
	let wakes = Arc::new(AtomicU64::new(0));
	let counter = Arc::clone(&wakes);
	let waker: Wake = Wake::new(move || {
		counter.fetch_add(1, Ordering::Relaxed);
	});
	let meta = FileMeta::new(path, Kind::Code, text.len() as u64, encoding::Meta::default(), false);
	let doc = Rc::new(RefCell::new(Document::new(Rope::from(text), meta, &waker)));
	let mut ui = UiDocument::new();
	stencil_kit::install(&mut ui, &[&stencil_theme_geist::GEIST]);
	stencil_kit::add_sheets(&mut ui, &[stencil_highlight::SHEET, crate::SHEET]);
	<stencil_highlight::Highlight as stencil_ui::Plugin>::register();
	ui.set_viewport(w, h, 1.0);
	let body = ui.body();
	if layout == Layout::Block {
		ui.style(body).set(P::Display, K::Flex).set(P::Height, h);
	}
	let code = CodeHandle::mount(&mut ui, body, Rc::clone(&doc) as _, layout);
	let hovers = Rc::new(RefCell::new(Vec::new()));
	let runs = Rc::new(RefCell::new(Vec::new()));
	let hovers_out = Rc::clone(&hovers);
	let runs_out = Rc::clone(&runs);
	ui.on_action::<CodeAction>(code.root(), move |_, action| {
		match action {
			CodeAction::AtomHover(hover) => hovers_out.borrow_mut().push(hover.clone()),
			CodeAction::RunTarget(runnable) => runs_out.borrow_mut().push(runnable.clone()),
			_ => {},
		}
		true
	});
	(App { ui, code, doc, hovers, runs }, wakes)
}

/// A code view laid out as `layout` over `text` in a `w`×`h` viewport,
/// and the count of the document's wakes (background results landing).
fn app(text: &str, layout: Layout, w: f32, h: f32) -> (App, Arc<AtomicU64>) {
	// No grammar: the highlighter's background pass would wake it too.
	app_as("notes.dat", text, layout, w, h)
}

/// One frame: layout, the view's tick, layout again.
fn frame(app: &mut App, now: f64) {
	app.ui.update(now);
	app.code.tick(&mut app.ui, now, true);
	app.ui.update(now);
}

/// A real wheel event over the code text.
fn wheel(app: &mut App, dx: f32, dy: f32, precise: bool) {
	let text = app.code.view(&app.ui).expect("mounted").nodes.text;
	let rect = app.ui.rect(text).raw();
	app.ui.handle_input(InputEvent::Wheel {
		x: rect.x + rect.w * 0.5,
		y: rect.y + rect.h * 0.5,
		dx,
		dy,
		precise,
		phase: ScrollPhase::Changed,
		momentum: ScrollPhase::None,
		mods: Default::default(),
	});
}

#[test]
fn wheel_glides_both_axes_reverses_and_finishes_at_the_target() {
	let text = format!("{}\n", "wide ".repeat(80)).repeat(100);
	let (mut app, _) = app(&text, Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	frame(&mut app, 16.0);
	let travel = 3.0 * app.code.view(&app.ui).expect("mounted").row_h();
	wheel(&mut app, 80.0, 80.0, false);
	assert_eq!(app.code.view(&app.ui).expect("mounted").offset(), 0.0);
	frame(&mut app, 32.0);
	let view = app.code.view(&app.ui).expect("mounted");
	assert!(view.offset() > 0.0 && view.offset() < 2.0 * travel);
	assert!(view.scroll.x > 0.0 && view.scroll.x < 80.0);
	let reverse_x = (view.scroll.x - 10.0).max(0.0);
	wheel(&mut app, -10.0, -40.0, false);
	for now in (48..=400).step_by(16) {
		frame(&mut app, f64::from(now));
	}
	let view = app.code.view(&app.ui).expect("mounted");
	assert_eq!(view.offset(), 0.0, "reversal discards old travel and clamps to the top");
	assert!((view.scroll.x - reverse_x).abs() < 1e-9, "horizontal reversal discards old travel");
	assert!(!view.scroll.wheel_x.active() && !view.scroll.wheel_y.active());
	wheel(&mut app, 80.0, 40.0, false);
	for now in (416..=800).step_by(16) {
		frame(&mut app, f64::from(now));
	}
	let view = app.code.view(&app.ui).expect("mounted");
	assert!((view.offset() - travel).abs() < 1e-4, "three-row target");
	assert!((view.scroll.x - reverse_x - 80.0).abs() < 1e-9, "horizontal pixel target");
}

#[test]
fn wheel_keeps_travel_when_edits_arrive_before_the_next_frame() {
	let (mut app, _) = app(&"line\n".repeat(100), Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	frame(&mut app, 16.0);
	let insert = |app: &mut App| {
		let mut doc = app.doc.borrow_mut();
		let len = doc.text.len();
		doc.apply_remote(&ChangeSet::insert(len, len, "more\n"));
	};
	insert(&mut app);
	wheel(&mut app, 0.0, 40.0, false);
	insert(&mut app);
	for now in (32..=400).step_by(16) {
		frame(&mut app, f64::from(now));
	}
	let view = app.code.view(&app.ui).unwrap();
	assert!((view.offset() - 3.0 * view.row_h()).abs() < 1e-4);
}

#[test]
fn wrapped_paste_leaves_a_pending_deletion_below_the_last_line() {
	let (mut app, _) = app_as("paste.md", "# Title\nLast line", Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.focus(ui);
		view.set_wrap(ui, doc, WrapMode::Whitespace);
		let base = Rope::from("# Title\nDeleted line\nLast line");
		let hunks = crate::git::hunks(&base, &doc.text);
		view.set_git_diff(ui, doc, base, hunks);
		view.set_selections(ui, doc, Selections::single(Selection::new(0, doc.text.len())));
	});
	// Until the diff refreshes, the deletion above line two sits past EOF.
	app.ui.handle_input(InputEvent::Paste("Pasted".into()));
	frame(&mut app, 16.0);
	let view = app.code.view(&app.ui).expect("mounted");
	let painted = view.rows.frame.borrow();
	assert_eq!(painted.rows[0].text, "Pasted");
	assert_eq!(painted.rows[1].phantom_kind, crate::paint::PHANTOM_GIT);
	assert_eq!(painted.rows[1].text, "Deleted line");
}

#[test]
fn wheel_can_reach_deleted_lines_below_the_last_text_row() {
	let (mut app, _) = app("first", Layout::Block, 320.0, 200.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		let base = Rope::from("first\n".repeat(100).as_str());
		let hunk = crate::git::Hunk { kind: crate::git::Kind::Deleted, new: 1..1, old: 1..100 };
		view.set_git_inline(ui, doc, true);
		view.set_git_diff(ui, doc, base, vec![hunk]);
	});
	frame(&mut app, 0.0);
	frame(&mut app, 16.0);
	wheel(&mut app, 0.0, 400.0, true);
	assert_eq!(app.code.view(&app.ui).unwrap().offset(), 400.0);
}

#[test]
fn wheel_is_immediate_without_motion_and_cancels_for_precise_reveal_and_thumb_drag() {
	let text = format!("{}\n", "wide ".repeat(80)).repeat(100);
	let (mut app, _) = app(&text, Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	frame(&mut app, 16.0);
	let travel = 3.0 * app.code.view(&app.ui).expect("mounted").row_h();
	let mut host = *app.ui.host_config();
	host.prefs.smooth_scroll = false;
	app.ui.set_host_config(host);
	wheel(&mut app, 20.0, 40.0, false);
	assert!((app.code.view(&app.ui).expect("mounted").offset() - travel).abs() < 1e-4);
	let mut host = *app.ui.host_config();
	host.prefs.smooth_scroll = true;
	app.ui.set_host_config(host);
	wheel(&mut app, 80.0, 40.0, false);
	wheel(&mut app, 7.0, 5.0, true);
	let direct = app.code.view(&app.ui).expect("mounted").offset();
	frame(&mut app, 32.0);
	assert!((app.code.view(&app.ui).expect("mounted").offset() - direct).abs() < 1e-4);
	wheel(&mut app, 80.0, 40.0, false);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.reveal(ui, doc, 0, false);
		assert!(!view.scroll.wheel_x.active() && !view.scroll.wheel_y.active());
	});
	wheel(&mut app, 80.0, 40.0, false);
	let bar_el = app.code.view(&app.ui).expect("mounted").nodes.bar;
	let rect = app.ui.rect(bar_el).raw();
	let geometry = stencil_kit::rail::geometry(&mut app.ui, bar_el).expect("a rail");
	let (top, len) = geometry.thumb.expect("scrollbar");
	let (x, y) = (rect.x + rect.w * 0.5, top + len * 0.5);
	app.ui.handle_input(InputEvent::PointerDown {
		x,
		y,
		button: PointerButton::Primary,
		clicks: 1,
		pointer: Pointer::default(),
		mods: Default::default(),
	});
	assert!(stencil_kit::rail::held(&app.ui, bar_el));
	app.ui.handle_input(InputEvent::PointerMove {
		x,
		y: y + 30.0,
		pointer: Pointer::default(),
		mods: Default::default(),
	});
	app.ui.handle_input(InputEvent::PointerUp {
		x,
		y: y + 30.0,
		button: PointerButton::Primary,
		pointer: Pointer::default(),
		mods: Default::default(),
	});
	let dragged = app.code.view(&app.ui).expect("mounted").offset();
	assert!(dragged > 0.0, "the thumb drag moves the view");
	for now in (48..=400).step_by(16) {
		frame(&mut app, f64::from(now));
	}
	assert!((app.code.view(&app.ui).expect("mounted").offset() - dragged).abs() < 1e-4);
}

/// A railed view stands its rail beside the text (the text's box is the
/// view's) and marks the git changes on it; a press on one takes the caret
/// there and glides the view until the change sits centered.
#[test]
fn a_railed_view_marks_its_changes_and_a_press_goes_to_one() {
	let text: String = (0..200).fold(String::new(), |mut s, i| {
		let _ = writeln!(s, "line {i}");
		s
	});
	let base = Rope::from(text.replace("line 150\n", "old 150\n").as_str());
	let (mut app, _) = app(&text, Layout::Block, 320.0, 200.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.set_railed(ui, true);
		let hunks = crate::git::hunks(&base, &doc.text);
		view.set_git_diff(ui, doc, base, hunks);
	});
	frame(&mut app, 0.0);
	frame(&mut app, 16.0);
	let view = app.code.view(&app.ui).expect("mounted");
	let (root, text_el, bar_el, width) =
		(view.nodes.root, view.nodes.text, view.nodes.bar, view.text.size[0]);
	let text_w = app.ui.rect(text_el).raw().w;
	assert!(text_w < app.ui.rect(root).raw().w, "the text stops short of the rail");
	assert!((width - text_w).abs() < 0.5, "and is the view's box");
	let geometry = stencil_kit::rail::geometry(&mut app.ui, bar_el).expect("a rail");
	let &[(top, len)] = geometry.marks.as_slice() else {
		panic!("one change: {:?}", geometry.marks)
	};
	let rect = app.ui.rect(bar_el).raw();
	let (x, y) = (rect.x + rect.w * 0.5, top + len * 0.5);
	app.ui.handle_input(InputEvent::PointerDown {
		x,
		y,
		button: PointerButton::Primary,
		clicks: 1,
		pointer: Pointer::default(),
		mods: Default::default(),
	});
	app.ui.handle_input(InputEvent::PointerUp {
		x,
		y,
		button: PointerButton::Primary,
		pointer: Pointer::default(),
		mods: Default::default(),
	});
	let place = app
		.code
		.with(&mut app.ui, |_, view, doc| {
			assert_eq!(
				doc.text.byte_to_line(view.sels.primary().head),
				150,
				"the caret is on the change"
			);
			let head = view.sels.primary().head;
			let place = view.centered(doc, head);
			assert!(place > 0.0 && view.offset() == 0.0, "it glides from where the view was");
			place
		})
		.expect("mounted");
	let now = app.ui.now;
	frame(&mut app, now + 120.0);
	let mid = app.code.view(&app.ui).expect("mounted").offset();
	assert!(mid > 0.0 && mid < place, "{mid} on the way to {place}");
	frame(&mut app, now + 2000.0);
	let landed = app.code.view(&app.ui).expect("mounted").offset();
	assert!((landed - place).abs() < 0.5, "{landed} lands on {place}");
}

/// The minimap stands between the text and the scrollbar, railed or not:
/// the text keeps the rest of the view, and none of the three overlap.
#[test]
fn a_minimap_stands_between_the_text_and_the_scrollbar() {
	for railed in [true, false] {
		let (mut app, _) = app(&"some code\n".repeat(200), Layout::Block, 480.0, 200.0);
		app.code.with(&mut app.ui, |ui, view, doc| {
			view.set_railed(ui, railed);
			view.set_minimap(ui, doc, true);
		});
		frame(&mut app, 0.0);
		frame(&mut app, 16.0);
		let nodes = &app.code.view(&app.ui).expect("mounted").nodes;
		let [root, text, minimap, bar] =
			[nodes.root, nodes.text, nodes.minimap, nodes.bar].map(|n| app.ui.rect(n).raw());
		assert!(text.w > root.w * 0.75, "railed {railed}: the text is {} of {}", text.w, root.w);
		assert!(minimap.w >= 64.0, "railed {railed}: the minimap is {} wide", minimap.w);
		assert!(
			text.x + text.w <= minimap.x && minimap.x + minimap.w <= bar.x,
			"railed {railed}: text {text:?}, minimap {minimap:?}, scrollbar {bar:?}"
		);
	}
}

/// A range of lines is selected whole, the caret at its start: centered when
/// it fits, asked before the first layout or after, else from its first line,
/// clear of the scopes pinned over the top. What is past the end stops at it.
#[test]
fn a_range_of_lines_is_selected_and_shown() {
	range_is_shown(WrapMode::Never);
}

/// As one whose lines, and the lines over it, wrap: none is measured when it
/// is asked for.
#[test]
fn a_range_of_wrapped_lines_is_selected_and_shown() {
	range_is_shown(WrapMode::Whitespace);
}

fn range_is_shown(wrap: WrapMode) {
	let mut text = String::new();
	for n in 1..=200 {
		let _ = writeln!(text, "line {n} {}", "word ".repeat(n % 30));
	}
	let (mut app, _) = app(&text, Layout::Block, 320.0, 600.0);
	app.code
		.with(&mut app.ui, |ui, view, doc| view.set_wrap(ui, doc, wrap));
	// What is selected, and the px over it and under it in the view.
	let mut shown = |first: u32, last: u32| {
		app.code.with(&mut app.ui, |ui, view, doc| {
			view.goto_lines(ui, doc, LineRange::new(first, last));
		});
		for _ in 0..2 {
			let now = app.ui.now + 16.0;
			frame(&mut app, now);
		}
		app.code
			.with(&mut app.ui, |ui, view, doc| {
				let sel = view.sels.primary();
				assert_eq!(sel.head, sel.start(), "the caret is at its start");
				let port = ui.rect(view.nodes.text).raw();
				let end = doc.text.byte_to_line(sel.end().saturating_sub(1));
				let end = doc.text.line_range(end).end;
				let over = view.row_viewport(ui, doc, sel.start());
				let under = view.row_viewport(ui, doc, end);
				(
					doc.text.text(sel.range()).into_owned(),
					over.map(|(top, _)| top - port.y),
					under.map(|(_, bottom)| port.y + port.h - bottom),
				)
			})
			.expect("mounted")
	};
	let lines = |first: usize, last: usize| -> String {
		text
			.split_inclusive('\n')
			.skip(first - 1)
			.take(last - first + 1)
			.collect()
	};
	for (first, last) in [(50, 52), (120, 121)] {
		let (selected, over, under) = shown(first, last);
		assert_eq!(selected, lines(first as usize, last as usize));
		let (over, under) = (over.expect("its start shows"), under.expect("its end shows"));
		assert!((over - under).abs() < 1.0, "{over} over it, {under} under it");
	}
	let (selected, over, under) = shown(40, 150);
	assert_eq!(selected, lines(40, 150));
	assert_eq!(under, None, "too tall to fit");
	let over = over.expect("its start shows");
	assert_eq!(shown(195, 900).0, lines(195, 200));
	assert_eq!(shown(900, 950).0, "", "a caret at the end");
	let row = app.code.view(&app.ui).expect("mounted").row_h() as f32;
	let pinned = MAX_STICKY_LINES as f32 * row;
	assert!((over - pinned).abs() < 1.0, "{over} over it, {pinned} for the pinned scopes");
}

/// A goto with the open centers its line though the view ticks ahead of its
/// first layout, with no height yet to center in. A place asked after it is
/// where the view opens instead.
#[test]
fn a_goto_ticked_ahead_of_the_first_layout_waits_for_it() {
	let shown = |place: Option<(usize, f32)>, line: usize| {
		let (mut app, _) = app(&"line\n".repeat(200), Layout::Block, 320.0, 600.0);
		app.code
			.with(&mut app.ui, |ui, view, doc| view.goto(ui, doc, 100, None));
		app.code.tick(&mut app.ui, 0.0, true);
		app.code.with(&mut app.ui, |ui, view, doc| {
			if let Some((line, y)) = place {
				view.place(ui, doc, doc.text.line_to_byte(line - 1), y);
			}
		});
		frame(&mut app, 0.0);
		frame(&mut app, 16.0);
		app.code
			.with(&mut app.ui, |ui, view, doc| {
				let port = ui.rect(view.nodes.text).raw();
				let at = doc.text.line_to_byte(line - 1);
				let (top, bottom) = view.row_viewport(ui, doc, at).expect("the line shows");
				(top - port.y, port.y + port.h - bottom)
			})
			.expect("mounted")
	};
	let (over, under) = shown(None, 100);
	assert!((over - under).abs() < 1.0, "{over} over it, {under} under it");
	let (over, _) = shown(Some((150, 40.0)), 150);
	assert!((over - 40.0).abs() < 1.0, "{over} over it");
}

/// Every text row in the frame holds what the display map says that row
/// holds (its bytes, first column and indent), and a caret inside it
/// lands on it and hits back to itself.
fn assert_rows_agree(view: &mut CodeView, doc: &Document, when: &str) {
	let frame = Rc::clone(&view.rows.frame);
	let frame = frame.borrow();
	let text = &doc.text;
	for (i, row) in frame.rows.iter().enumerate() {
		if row.line == usize::MAX || row.ghost.is_some() {
			continue;
		}
		let (line, sub) = (row.line, row.sub);
		let base = text.line_to_byte(line);
		let vrow = frame.first + i as u64;
		assert_eq!(view.text.map.line_of(vrow), (line, sub), "{when}: visual row {vrow}");
		if view.text.map.line_rows(line) <= 1 {
			if !row.window {
				let whole = text.text(text.line_range(line));
				assert_eq!((row.byte0, row.text.as_str()), (0, &*whole), "{when}: line {line}");
			}
			continue;
		}
		let (start, next) = view.text.map.row(text, line, sub);
		assert_eq!(
			(row.byte0, row.col0, row.x0),
			(start.byte as usize, start.col, start.indent),
			"{when}: line {line} row {sub}"
		);
		let shown = text.text(base + start.byte as usize..base + next);
		assert_eq!(row.text, &*shown, "{when}: line {line} row {sub}");
		// The texts here are ASCII: every byte is a char.
		let at = base + usize::midpoint(start.byte as usize, next);
		let (l, r, x) = view.text.map.point(text, at);
		assert_eq!((l, r), (line, vrow), "{when}: a caret at {at} sits on its row");
		assert_eq!(view.text.map.hit(text, r, f64::from(x)), at, "{when}: hitting the caret at {at}");
	}
}

/// Pulls background measurements until `done` holds (60 s at most).
fn pull_until(view: &mut CodeView, doc: &Document, done: impl Fn(&CodeView) -> bool) {
	let start = Instant::now();
	while !done(view) {
		assert!(start.elapsed() < Duration::from_secs(60), "background measurement never landed");
		std::thread::sleep(Duration::from_millis(1));
		view.pull_measure(doc);
	}
}

#[test]
fn rows_shown_follow_their_line_as_its_rows_are_measured() {
	// One line past the worker's long-line limit: counted 1 row at first,
	// then by the background count (stand-in rows), then given the
	// worker's row starts, which keep that count but break elsewhere.
	let line = "word ".repeat(52_500);
	assert!(line.len() > limits::WRAP_SYNC_BYTES);
	let (mut app, _) = app(&format!("{line}\nshort\n"), Layout::Block, 1440.0, 900.0);
	frame(&mut app, 0.0);
	frame(&mut app, 16.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.set_wrap(ui, doc, WrapMode::Whitespace);
		assert_eq!(view.text.map.line_rows(0), 1, "not counted yet");
		assert_rows_agree(view, doc, "uncounted");
		// The background count lands first (the worker's row starts are
		// canceled to come after it).
		view.work.long_rows.clear();
		view.schedule_measure(doc);
		pull_until(view, doc, |v| v.work.measuring.is_none());
		view.layout(ui, doc);
		let n = view.text.map.line_rows(0);
		assert!(n > 100, "{n} rows");
		assert!(!view.text.map.touch_rows(0), "stand-in rows");
		assert_rows_agree(view, doc, "counted");
		// Then the worker's row starts: same count, rows broken at words.
		pull_until(view, doc, |v| v.work.long_rows.is_empty());
		view.layout(ui, doc);
		assert!(view.text.map.touch_rows(0), "the worker's row starts");
		assert_eq!(view.text.map.line_rows(0), n, "the count held");
		assert_rows_agree(view, doc, "measured");

		view.set_wrap_indent(ui, doc, WrapIndent::None);
		view.schedule_measure(doc);
		pull_until(view, doc, |v| v.work.measuring.is_none() && v.work.long_rows.is_empty());
		view.layout(ui, doc);
		assert!(view.text.map.touch_rows(0), "continuation starts were remeasured");
		assert_rows_agree(view, doc, "flat");
		assert_eq!(view.text.map.row(&doc.text, 0, 1).0.indent, 0);
	});
}

/// Sets the selections to the byte ranges `ranges` (the first primary).
fn select_ranges(app: &mut App, ranges: &[(usize, usize)]) {
	let sels: Vec<_> = ranges.iter().map(|&(a, b)| Selection::new(a, b)).collect();
	app.code
		.with(&mut app.ui, |ui, view, doc| view.set_selections(ui, doc, Selections::new(sels, 0)));
}

#[test]
fn a_lone_caret_boxes_the_pair_beside_or_around_it_and_several_carets_none() {
	// `{` at byte 7, `(` 12, `)` 14, `}` 17.
	let (mut app, _) = app("fn f() {\n  x(1);\n}\n", Layout::Block, 320.0, 200.0);
	let boxes = |app: &mut App, ranges: &[(usize, usize)], now: f64| {
		select_ranges(app, ranges);
		frame(app, now);
		app.code
			.view(&app.ui)
			.expect("mounted")
			.rows
			.frame
			.borrow()
			.brackets
			.to_vec()
	};
	frame(&mut app, 0.0);
	// Inside the body, beside no bracket: the braces around it.
	assert_eq!(boxes(&mut app, &[(11, 11)], 16.0), [(0, 7, 1), (2, 0, 1)]);
	// Beside `(`: its pair wins over the braces.
	assert_eq!(boxes(&mut app, &[(13, 13)], 32.0), [(1, 3, 1), (1, 5, 1)]);
	// A selection, or more than one caret: nothing.
	assert!(boxes(&mut app, &[(11, 12)], 48.0).is_empty());
	assert!(boxes(&mut app, &[(11, 11), (13, 13)], 64.0).is_empty());
}

#[test]
fn a_view_handed_a_document_changed_since_its_last_tick_follows_it_first() {
	// `日` is bytes 0..3: a byte inserted ahead puts the caret before `本`
	// (3) inside `日` until the view follows.
	let (mut app, _) = app("日本語\n", Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	select_ranges(&mut app, &[(3, 3)]);
	app.code.with(&mut app.ui, |ui, view, doc| {
		doc.apply_remote(&ChangeSet::insert(doc.text.len(), 0, "a"));
		// The file's git state lands before the next tick.
		view.set_git_bases(ui, doc, None);
		assert_eq!(view.selections().primary().head, 4, "the caret moved with the edit");
		let facts = view.facts(doc);
		assert_eq!((facts.line, facts.col), (1, 4), "past `a` and the wide `日`");
		// A position saved before the edit, now inside `日`.
		view.place(ui, doc, 2, 0.0);
		assert_eq!(view.offset(), 0.0);
	});
}

#[test]
fn a_held_place_follows_every_edit_of_its_document() {
	let (app, _) = app("one two three", Layout::Block, 320.0, 200.0);
	let doc = &mut *app.doc.borrow_mut();
	let (caret, word) = (doc.hold(4..4), doc.hold(4..7));
	let at = |doc: &Document, spot: &crate::document::Spot| {
		doc.text.text(spot.range().expect("held")).into_owned()
	};
	// More edits than the log keeps, before the place and right at it.
	for _ in 0..100 {
		doc.apply_remote(&ChangeSet::insert(doc.text.len(), 0, "0"));
	}
	assert_eq!((caret.range(), at(doc, &word)), (Some(104..104), String::from("two")));
	doc.apply_remote(&ChangeSet::insert(doc.text.len(), 107, "!"));
	assert_eq!(at(doc, &word), "two");
	doc.apply_remote(&ChangeSet::insert(doc.text.len(), 104, "x"));
	assert_eq!(caret.range(), Some(104..104), "what is typed at a caret comes after it");
	doc.apply_remote(&ChangeSet::delete(doc.text.len(), 50..doc.text.len()));
	assert_eq!((caret.range(), word.range()), (Some(50..50), Some(50..50)));
	doc.reset(Rope::from("new"));
	assert_eq!((caret.range(), word.range()), (None, None));
}

#[test]
fn a_focused_selection_becomes_the_primary_selection_once_it_settles() {
	let (mut app, _) = app("alpha beta\ngamma\n", Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	assert!(!app.code.view(&app.ui).expect("mounted").focused(&app.ui));
	select_ranges(&mut app, &[(0, 5)]);
	frame(&mut app, 16.0);
	frame(&mut app, 400.0);
	assert_eq!(offered_primary(&mut app), None, "an unfocused view offers nothing");
	app.code.focus(&mut app.ui);
	// Changing again before it settles restarts the wait: one copy, of the
	// last selections.
	select_ranges(&mut app, &[(0, 3)]);
	frame(&mut app, 416.0);
	select_ranges(&mut app, &[(0, 10), (11, 16)]);
	frame(&mut app, 480.0);
	frame(&mut app, 560.0);
	assert_eq!(offered_primary(&mut app), None, "not settled yet");
	frame(&mut app, 600.0);
	assert_eq!(offered_primary(&mut app).as_deref(), Some("alpha beta\ngamma"));
	// A caret leaves the primary selection as it was.
	select_ranges(&mut app, &[(3, 3)]);
	frame(&mut app, 616.0);
	frame(&mut app, 900.0);
	assert_eq!(offered_primary(&mut app), None);
}

/// Runs frames until no background result has landed for half a second
/// and none is in flight; false when that never happens within 30 s.
fn settle(app: &mut App, wakes: &AtomicU64, now: &mut f64) -> bool {
	let start = Instant::now();
	let (mut seen, mut quiet) = (u64::MAX, Instant::now());
	while start.elapsed() < Duration::from_secs(30) {
		*now += 1000.0 / 120.0;
		frame(app, *now);
		let woken = wakes.load(Ordering::Relaxed);
		let busy = app
			.code
			.view(&app.ui)
			.is_some_and(|v| v.work.measuring.is_some() || !v.work.long_rows.is_empty());
		if woken != seen || busy {
			(seen, quiet) = (woken, Instant::now());
		} else if quiet.elapsed() >= Duration::from_millis(500) {
			return true;
		}
		std::thread::sleep(Duration::from_millis(2));
	}
	false
}

#[test]
fn an_inline_view_of_many_long_lines_goes_idle() {
	// Front matter of 20 values past the worker's long-line limit, hanging
	// under their keys: shown narrow (the viewport holds part of the first)
	// and wide (it holds every one, more than the map keeps by default).
	let mut text = String::new();
	for i in 0..20 {
		let _ = write!(text, "k{i}: ");
		text.push_str(&"word ".repeat(52_500));
		text.push('\n');
	}
	for (w, h, all) in [(800.0, 600.0, false), (400_000.0, 4_000.0, true)] {
		let (mut app, wakes) = app(&text, Layout::Inline, w, h);
		app.code.with(&mut app.ui, |ui, view, doc| {
			view.set_range(ui, doc, 0..doc.text.len() - 1);
			view.set_wrap_indent(ui, doc, WrapIndent::Hanging);
			view.set_wrap(ui, doc, WrapMode::Whitespace);
			view.show(ui, doc);
		});
		let mut now = 0.0;
		assert!(settle(&mut app, &wakes, &mut now), "{w} px: the background work ends");
		let before = wakes.load(Ordering::Relaxed);
		for _ in 0..30 {
			now += 1000.0 / 120.0;
			frame(&mut app, now);
			std::thread::sleep(Duration::from_millis(5));
		}
		app.code.with(&mut app.ui, |_, view, doc| {
			assert_eq!(wakes.load(Ordering::Relaxed) - before, 0, "{w} px: idle once measured");
			assert!(view.work.long_rows.is_empty(), "{w} px: nothing measured again");
			let mut shown: Vec<usize> = view
				.rows
				.frame
				.borrow()
				.rows
				.iter()
				.filter(|r| r.line != usize::MAX)
				.map(|r| r.line)
				.collect();
			shown.dedup();
			if all {
				assert_eq!(shown.len(), 20, "the wide view shows every line");
			}
			for &line in &shown {
				assert!(
					view.text.map.touch_rows(line),
					"{w} px: line {line} shown with its row starts"
				);
			}
			assert_rows_agree(view, doc, if all { "wide" } else { "narrow" });
		});
	}
}

/// The primary head's (line, column, screen row) after `cmd`.
fn after(app: &mut App, cmd: EditCommand) -> (usize, u32, i64) {
	app.code.command(&mut app.ui, cmd);
	app.code
		.with(&mut app.ui, |_, view, doc| {
			let (line, row, col) = view.text.map.point(&doc.text, view.sels.primary().head);
			let top = (view.offset() / view.row_h()).round() as i64;
			(line, col, row as i64 - top)
		})
		.expect("mounted")
}

#[test]
fn page_keys_move_a_viewport_of_rows_keep_the_screen_row_and_stop_at_the_ends() {
	let text = (0..100)
		.map(|i| format!("line {i}"))
		.collect::<Vec<_>>()
		.join("\n");
	let (mut app, _) = app(&text, Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	frame(&mut app, 16.0);
	let rows = app
		.code
		.with(&mut app.ui, |ui, view, doc| {
			view.set_caret(ui, doc, 2);
			(f64::from(view.text.size[1]) / view.row_h()).floor() as usize - 1
		})
		.expect("mounted");
	assert!(rows > 3, "a viewport of several rows: {rows}");
	let down = EditCommand::PageDown { extend: false };
	let (line, col, screen) = after(&mut app, down);
	assert_eq!((line, col), (rows, 2), "a page less one row of overlap, at the goal column");
	assert_eq!(after(&mut app, down), (2 * rows, 2, screen), "the view scrolls with the caret");

	let anchor = app.code.view(&app.ui).expect("mounted").sels.primary().head;
	let (line, ..) = after(&mut app, EditCommand::PageUp { extend: true });
	let sel = app.code.view(&app.ui).expect("mounted").sels.primary();
	assert_eq!((sel.anchor, line), (anchor, rows), "⇧ keeps the anchor");

	let mut presses = 0;
	while after(&mut app, down).0 < 99 {
		presses += 1;
		assert!(presses < 20, "reaches the last line");
	}
	let head = app.code.view(&app.ui).expect("mounted").sels.primary().head;
	assert_eq!(
		head,
		app.doc.borrow().text.line_to_byte(99) + 2,
		"stops on the last line at the goal column"
	);
	after(&mut app, down);
	let head = app.code.view(&app.ui).expect("mounted").sels.primary().head;
	assert_eq!(head, text.len(), "then goes on to the document's end");
}

/// The mouse on real layout: picks, drag-and-drop of the selection, the
/// middle button.
mod pointer {
	use stencil_textbuf::{Selection, Selections};
	use stencil_ui::{Modifiers, PointerType};

	use super::*;

	/// A laid-out block view over `text`.
	fn mounted(text: &str) -> App {
		let (mut app, _) = app(text, Layout::Block, 480.0, 200.0);
		frame(&mut app, 0.0);
		frame(&mut app, 16.0);
		app
	}

	/// The viewport point a fifth into display cell `(row, col)` of the
	/// text: it hits the boundary before that cell.
	fn cell(app: &mut App, (row, col): (u32, u32)) -> Vec2 {
		let view = app.code.view(&app.ui).expect("mounted");
		let (text, m) = (view.nodes.text, view.font.metrics.expect("measured"));
		let rect = app.ui.rect(text).raw();
		let doc = app.doc.borrow();
		let left = rect.x + app.code.view(&app.ui).expect("mounted").gutter_cols(&doc) as f32 * m.w;
		Vec2::new(left + (col as f32 + 0.2) * m.w, rect.y + (row as f32 + 0.5) * m.h)
	}

	#[test]
	fn inlay_parts_and_adjacent_source_have_distinct_hover_boxes() {
		use crate::{InlayHint, InlayKind, InlayTooltip};

		let mut app = mounted("read(value)");
		let hints = vec![InlayHint {
			byte:          5,
			label:         "中:".into(),
			kind:          InlayKind::Parameter,
			padding_left:  true,
			padding_right: true,
			tooltips:      vec![InlayTooltip { range: 0..3, markdown: "wide".into() }, InlayTooltip {
				range:    0..4,
				markdown: "parameter".into(),
			}],
		}];
		app.code
			.with(&mut app.ui, |ui, view, doc| view.set_inlay_hints(ui, doc, hints));
		let at = |app: &mut App, col| {
			let point = cell(app, (0, col));
			app.code.with(&mut app.ui, |ui, view, doc| {
				let hover = view.hover_target(ui, doc, point)?;
				Some((hover.byte, hover.rect, hover.markdown.map(str::to_owned)))
			})?
		};
		let (_, wide, doc) = at(&mut app, 7).unwrap();
		assert_eq!(doc.as_deref(), Some("wide"));
		assert!(wide.contains(cell(&mut app, (0, 6))));
		assert!(!wide.contains(cell(&mut app, (0, 8))));
		assert_eq!(at(&mut app, 8).unwrap().2.as_deref(), Some("parameter"));
		let (byte, word, doc) = at(&mut app, 10).unwrap();
		assert_eq!((byte, doc), (5, None));
		assert!(word.contains(cell(&mut app, (0, 14))));
		assert!(!word.contains(cell(&mut app, (0, 9))));
		assert!(at(&mut app, 15).is_none());
		app.code
			.with(&mut app.ui, |ui, view, doc| view.set_inlay_hints(ui, doc, Vec::new()));
		assert_eq!(at(&mut app, 5).unwrap().0, 5);
		assert!(at(&mut app, 10).is_none());
	}

	/// Presses `button` over cell `at`.
	fn down(app: &mut App, at: (u32, u32), button: PointerButton, clicks: u32, mods: Modifiers) {
		let at = cell(app, at);
		let pointer = Pointer::MOUSE;
		let event = InputEvent::PointerDown { x: at.x, y: at.y, button, clicks, pointer, mods };
		app.ui.handle_input(event);
	}

	/// Moves the pointer over cell `at`.
	fn drag(app: &mut App, at: (u32, u32)) {
		let at = cell(app, at);
		let mods = Modifiers::default();
		let event = InputEvent::PointerMove { x: at.x, y: at.y, pointer: Pointer::MOUSE, mods };
		app.ui.handle_input(event);
	}

	/// Releases `button` over cell `at`.
	fn up(app: &mut App, at: (u32, u32), button: PointerButton, mods: Modifiers) {
		let at = cell(app, at);
		let event = InputEvent::PointerUp { x: at.x, y: at.y, button, pointer: Pointer::MOUSE, mods };
		app.ui.handle_input(event);
	}

	/// A primary click of `clicks` over cell `at`.
	fn click(app: &mut App, at: (u32, u32), clicks: u32, mods: Modifiers) {
		down(app, at, PointerButton::Primary, clicks, mods);
		up(app, at, PointerButton::Primary, mods);
	}

	#[test]
	fn vimrc_click_cancels_the_put_and_keeps_buffered_typing_at_the_old_caret() {
		let mut app = vim_editor("abcd", "set clipboard=unnamedplus\ninoremap jk <Esc>");
		let reads = vim_clipboard(&mut app);
		frame(&mut app, 16.0);
		vim_keys(&mut app, "p");
		click(&mut app, (0, 2), 1, Modifiers::default());
		assert_eq!(primary(&app), (2, 2));
		crate::vim::clipboard_ready(&mut app.ui, reads.borrow()[0], Some("STALE".into()));
		assert_eq!(text(&app), "abcd");
		vim_keys(&mut app, "pij");
		click(&mut app, (0, 0), 1, Modifiers::default());
		assert_eq!(text(&app), "abjcd");
		assert_eq!(primary(&app), (0, 0));
	}

	fn select(app: &mut App, anchor: usize, head: usize) {
		app.code.with(&mut app.ui, |ui, view, doc| {
			view.set_selections(ui, doc, Selections::single(Selection::new(anchor, head)));
		});
	}

	/// The primary selection as (anchor, head).
	fn primary(app: &App) -> (usize, usize) {
		let s = app.code.view(&app.ui).expect("mounted").sels.primary();
		(s.anchor, s.head)
	}

	fn text(app: &App) -> String {
		let doc = app.doc.borrow();
		doc.text.text(0..doc.text.len()).into_owned()
	}

	#[test]
	fn a_finger_pans_taps_the_caret_and_holds_to_select_a_word() {
		let finger = Pointer { kind: PointerType::Touch, id: 2, primary: true, ..Pointer::MOUSE };
		let (button, mods) = (PointerButton::Primary, Modifiers::default());
		let send = |app: &mut App, event: InputEvent| app.ui.handle_input(event);
		let down = |at: Vec2| InputEvent::PointerDown {
			x: at.x,
			y: at.y,
			button,
			clicks: 1,
			pointer: finger,
			mods,
		};
		let to = |at: Vec2| InputEvent::PointerMove { x: at.x, y: at.y, pointer: finger, mods };
		let up = |at: Vec2| InputEvent::PointerUp { x: at.x, y: at.y, button, pointer: finger, mods };

		// A drag scrolls the file; the caret stays where it was.
		let mut long = mounted(&"alpha beta gamma\n".repeat(400));
		let at = cell(&mut long, (10, 6));
		send(&mut long, down(at));
		for k in 1..=15u8 {
			send(&mut long, to(Vec2::new(at.x, f32::from(k).mul_add(-10.0, at.y))));
		}
		send(&mut long, up(Vec2::new(at.x, at.y - 150.0)));
		frame(&mut long, 32.0);
		let scrolled = long.code.view(&long.ui).expect("mounted").offset();
		assert!(scrolled >= 100.0, "the drag scrolled the file by {scrolled}");
		assert_eq!(primary(&long), (0, 0), "the drag selected nothing");

		// A tap puts the caret under the finger; a hold selects the word there.
		let mut short = mounted("alpha beta gamma\n");
		let at = cell(&mut short, (0, 8));
		send(&mut short, down(at));
		send(&mut short, up(at));
		frame(&mut short, 32.0);
		assert_eq!(primary(&short), (8, 8), "the tap placed the caret");
		select(&mut short, 0, 0);
		send(&mut short, down(at));
		short
			.ui
			.update(48.0 + stencil_ui::InputTuning::default().long_press_ms);
		short.ui.run_callbacks();
		send(&mut short, up(at));
		frame(&mut short, 600.0);
		assert_eq!(primary(&short), (6, 10), "the hold selected the word");
	}

	#[test]
	fn shift_click_extends_by_the_last_pick() {
		let mut app = mounted("one two three four\n");
		let none = Modifiers::default();
		let shift = Modifiers { shift: true, ..none };
		click(&mut app, (0, 5), 1, none);
		click(&mut app, (0, 5), 2, none);
		assert_eq!(primary(&app), (4, 7), "the word");
		click(&mut app, (0, 15), 1, shift);
		assert_eq!(primary(&app), (4, 18), "by words from it");
		click(&mut app, (0, 1), 1, shift);
		assert_eq!(primary(&app), (7, 0), "back past it, keeping it");
		// After a plain click, ⇧-double-click keeps the caret's side.
		click(&mut app, (0, 2), 1, none);
		click(&mut app, (0, 15), 1, shift);
		click(&mut app, (0, 15), 2, shift);
		assert_eq!(primary(&app), (2, 18));
		click(&mut app, (0, 9), 4, none);
		assert_eq!(primary(&app), (0, 19), "four clicks: everything");
	}

	#[test]
	fn a_line_pick_on_a_folded_header_takes_the_fold_along() {
		let mut app = mounted("fn a() {\n    one\n    two\n}\nfn b() {\n    three\n}\n");
		app.code.with(&mut app.ui, |ui, view, doc| {
			view.fold_chord(ui, doc, crate::keys::Chord::FoldAll);
		});
		click(&mut app, (0, 2), 3, Modifiers::default());
		let view = app.code.view(&app.ui).expect("mounted");
		assert_eq!(view.text.map.folds(), [(0, 3), (4, 6)], "no fold opened");
		assert_eq!(
			primary(&app),
			(0, app.doc.borrow().text.line_to_byte(4)),
			"through the hidden lines"
		);
	}

	#[test]
	fn vim_insert_ctrl_c_copies_mouse_selection_on_pc_and_cancels_without_one() {
		use stencil_ui::{Key, Keymap};

		use crate::VimMode;

		let mut app = mounted("alpha beta gamma\n");
		app.code.with(&mut app.ui, |ui, view, _| {
			view.focus(ui);
			view.set_vim_mode(ui, true);
		});
		let key = |app: &mut App, c, mods| {
			app.ui.handle_input(InputEvent::KeyDown {
				key: Key::Char(c),
				mods,
				repeat: false,
				physical: Default::default(),
			});
		};
		let mode = |app: &App| app.code.view(&app.ui).unwrap().vim_status().unwrap().mode;
		let copied = |app: &mut App| {
			requests(app).into_iter().find_map(|request| match request {
				HostRequest::Clipboard { text, .. } => Some(text),
				_ => None,
			})
		};
		let none = Modifiers::default();
		let pc = Keymap::HOST == Keymap::Pc;
		let ctrl = Modifiers { primary: pc, secondary: !pc, ..none };

		click(&mut app, (0, 6), 1, none);
		key(&mut app, 'i', none);
		assert_eq!(mode(&app), VimMode::Insert);
		key(&mut app, 'c', ctrl);
		assert_eq!(mode(&app), VimMode::Normal);
		assert_eq!(primary(&app), (5, 5), "the caret moves back on leaving Insert");
		assert_eq!(copied(&mut app), None, "no selection must not copy the line");

		key(&mut app, 'i', none);
		down(&mut app, (0, 6), PointerButton::Primary, 1, none);
		drag(&mut app, (0, 16));
		up(&mut app, (0, 16), PointerButton::Primary, none);
		assert_eq!(primary(&app), (6, 16));
		assert_eq!(mode(&app), VimMode::Insert);

		// Use the context menu's command as the baseline.
		app.code.command(&mut app.ui, EditCommand::Copy);
		let menu_copy = copied(&mut app);
		assert_eq!(menu_copy.as_deref(), Some("beta gamma"));

		key(&mut app, 'c', ctrl);
		if pc {
			assert_eq!(copied(&mut app), menu_copy, "Ctrl+C should match menu Copy");
			assert_eq!(mode(&app), VimMode::Insert);
			assert_eq!(primary(&app), (6, 16), "copy keeps the selection");

			// Copy breaks a mapping sequence without dropping its typed prefix.
			app.code.with_view(&mut app.ui, |ui, view| {
				view.set_vimrc(ui, Some(Arc::new(crate::Vimrc::parse("inoremap jk <Esc>"))));
			});
			vim_keys(&mut app, "j");
			key(&mut app, 'c', ctrl);
			assert_eq!(copied(&mut app), menu_copy);
			vim_keys(&mut app, "k");
			assert_eq!(text(&app), "alpha jk\n");
			assert_eq!(mode(&app), VimMode::Insert);
		} else {
			assert_eq!(copied(&mut app), None, "Apple uses Command+C for copy");
			assert_eq!(mode(&app), VimMode::Normal);
		}
	}

	#[test]
	fn dragging_the_selection_moves_its_text() {
		let mut app = mounted("alpha beta gamma\n");
		let none = Modifiers::default();
		select(&mut app, 0, 5);
		down(&mut app, (0, 1), PointerButton::Primary, 1, none);
		// Resting past the hold delay arms the drag.
		frame(&mut app, 16.0 + super::super::HOLD_MS);
		drag(&mut app, (0, 3));
		assert_eq!(primary(&app), (0, 5), "the selection stays while dragged");
		drag(&mut app, (0, 16));
		let drop = app
			.code
			.view(&app.ui)
			.expect("mounted")
			.rows
			.frame
			.borrow()
			.drop;
		assert_eq!(drop.map(|c| c.col), Some(16), "the drop caret follows");
		up(&mut app, (0, 16), PointerButton::Primary, none);
		assert_eq!(text(&app), " beta gammaalpha\n");
		assert_eq!(primary(&app), (11, 16), "the moved text selected");
		assert!(
			app.code
				.view(&app.ui)
				.expect("mounted")
				.rows
				.frame
				.borrow()
				.drop
				.is_none()
		);
		// A release where it was pressed is a click: a caret there.
		down(&mut app, (0, 13), PointerButton::Primary, 1, none);
		up(&mut app, (0, 13), PointerButton::Primary, none);
		assert_eq!(primary(&app), (13, 13));
	}

	#[test]
	fn a_quick_drag_in_the_selection_selects_from_the_press() {
		let mut app = mounted("alpha beta gamma\n");
		let none = Modifiers::default();
		select(&mut app, 0, 10);
		down(&mut app, (0, 2), PointerButton::Primary, 1, none);
		frame(&mut app, 16.0 + super::super::HOLD_MS - 50.0);
		drag(&mut app, (0, 14));
		assert_eq!(primary(&app), (2, 14), "a new selection from the press");
		assert!(
			app.code
				.view(&app.ui)
				.expect("mounted")
				.rows
				.frame
				.borrow()
				.drop
				.is_none(),
			"no drop caret"
		);
		up(&mut app, (0, 14), PointerButton::Primary, none);
		assert_eq!(text(&app), "alpha beta gamma\n", "nothing moved");
		assert_eq!(primary(&app), (2, 14));
		// Held, but released without motion: a caret at the press.
		select(&mut app, 0, 10);
		down(&mut app, (0, 4), PointerButton::Primary, 1, none);
		frame(&mut app, 1000.0);
		up(&mut app, (0, 4), PointerButton::Primary, none);
		assert_eq!(primary(&app), (4, 4));
	}

	#[test]
	fn the_middle_button_boxes_on_a_drag_and_pastes_on_a_click() {
		let mut app = mounted("abcdef\nabcdef\nabcdef\n");
		let none = Modifiers::default();
		down(&mut app, (1, 2), PointerButton::Auxiliary, 1, none);
		up(&mut app, (1, 2), PointerButton::Auxiliary, none);
		assert_eq!(primary(&app), (9, 9), "a caret at the click");
		assert!(
			requests(&mut app).contains(&HostRequest::PastePrimary),
			"the host pastes the primary selection there"
		);
		down(&mut app, (0, 1), PointerButton::Auxiliary, 1, none);
		drag(&mut app, (2, 4));
		up(&mut app, (2, 4), PointerButton::Auxiliary, none);
		let sels = &app.code.view(&app.ui).expect("mounted").sels;
		let boxed: Vec<_> = sels.iter().map(|s| (s.anchor, s.head)).collect();
		assert_eq!(boxed, [(1, 4), (8, 11), (15, 18)]);
		assert!(!requests(&mut app).contains(&HostRequest::PastePrimary), "a drag pastes nothing");
	}

	#[test]
	fn a_middle_click_scrolls_where_the_host_has_the_gesture_and_a_drag_still_boxes() {
		let mut app = mounted(&"abcdef\n".repeat(200));
		let mut config = *app.ui.host_config();
		config.caps.middle_scroll = true;
		app.ui.set_host_config(config);
		let none = Modifiers::default();
		down(&mut app, (0, 1), PointerButton::Auxiliary, 1, none);
		drag(&mut app, (2, 4));
		up(&mut app, (2, 4), PointerButton::Auxiliary, none);
		assert!(!app.ui.middle_scrolling());
		assert_eq!(app.code.view(&app.ui).expect("mounted").sels.iter().count(), 3);

		down(&mut app, (1, 2), PointerButton::Auxiliary, 1, none);
		up(&mut app, (1, 2), PointerButton::Auxiliary, none);
		assert!(app.ui.middle_scrolling());
		assert!(!requests(&mut app).contains(&HostRequest::PastePrimary));
		drag(&mut app, (7, 2));
		for i in 1..30 {
			frame(&mut app, 16.0 + f64::from(i) * 16.0);
			app.ui.run_callbacks();
		}
		assert!(app.code.view(&app.ui).expect("mounted").offset() > 0.0, "toward the pointer");
	}

	/// Atoms: labels edited and drawn whole.
	mod atoms {
		use super::*;
		use crate::{Atom, AtomKind};

		/// `see 📷 #1 here`: the atom is bytes 4..11, display cells 4..9.
		const TEXT: &str = "see 📷 #1 here\n";
		const ATOM: std::ops::Range<usize> = 4..11;

		fn mounted_with(labels: &[&str]) -> App {
			let mut app = mounted(TEXT);
			let atoms = labels
				.iter()
				.map(|l| Atom { label: (*l).to_owned(), kind: AtomKind::Image })
				.collect();
			app.code
				.with(&mut app.ui, |ui, view, doc| view.set_atoms(ui, doc, atoms));
			app
		}

		fn ranges(app: &App) -> Vec<std::ops::Range<usize>> {
			let view = app.code.view(&app.ui).expect("mounted");
			view.atom_ranges().map(|(r, _)| r).collect()
		}

		fn caret(app: &mut App, at: usize) {
			select(app, at, at);
		}

		fn head(app: &App) -> usize {
			primary(app).1
		}

		fn run(app: &mut App, cmd: EditCommand) {
			app.code.command(&mut app.ui, cmd);
		}

		#[test]
		fn atom_caret_steps_over_it_and_never_rests_inside() {
			let mut app = mounted_with(&["📷 #1"]);
			assert_eq!(ranges(&app), vec![ATOM]);
			caret(&mut app, 4);
			run(&mut app, EditCommand::MoveRight { extend: false });
			assert_eq!(head(&app), 11, "right from its start crosses it");
			run(&mut app, EditCommand::MoveLeft { extend: false });
			assert_eq!(head(&app), 4, "left from its end crosses it back");
			caret(&mut app, 8);
			assert_eq!(head(&app), 8 + 3, "a caret set inside goes to the nearer edge");
			for forward in [true, false] {
				caret(&mut app, if forward { 0 } else { TEXT.len() - 1 });
				for _ in 0..8 {
					let cmd = if forward {
						EditCommand::MoveWordRight { extend: false }
					} else {
						EditCommand::MoveWordLeft { extend: false }
					};
					run(&mut app, cmd);
					let h = head(&app);
					assert!(!(ATOM.start < h && h < ATOM.end), "word motion landed inside at {h}");
				}
			}
			// Extending over it covers it whole.
			caret(&mut app, 4);
			run(&mut app, EditCommand::MoveRight { extend: true });
			assert_eq!(primary(&app), (4, 11));
			run(&mut app, EditCommand::MoveLeft { extend: true });
			assert_eq!(primary(&app), (4, 4));
		}

		#[test]
		fn atom_backspace_and_delete_take_it_whole() {
			let mut app = mounted_with(&["📷 #1"]);
			caret(&mut app, 11);
			run(&mut app, EditCommand::DeleteBackward);
			assert_eq!(text(&app), "see  here\n");
			assert_eq!(head(&app), 4);
			assert!(ranges(&app).is_empty());
			let mut app = mounted_with(&["📷 #1"]);
			caret(&mut app, 4);
			run(&mut app, EditCommand::DeleteForward);
			assert_eq!(text(&app), "see  here\n");
			// A selection reaching into it takes it too.
			let mut app = mounted_with(&["📷 #1"]);
			select(&mut app, 1, 2);
			run(&mut app, EditCommand::MoveRight { extend: true });
			run(&mut app, EditCommand::MoveRight { extend: true });
			run(&mut app, EditCommand::MoveRight { extend: true });
			assert_eq!(primary(&app), (1, 11), "the third step crosses the atom");
			run(&mut app, EditCommand::DeleteBackward);
			assert_eq!(text(&app), "s here\n");
		}

		#[test]
		fn atom_drag_over_part_of_it_covers_it() {
			let mut app = mounted_with(&["📷 #1"]);
			let none = Modifiers::default();
			down(&mut app, (0, 2), PointerButton::Primary, 1, none);
			drag(&mut app, (0, 7));
			up(&mut app, (0, 7), PointerButton::Primary, none);
			assert_eq!(primary(&app), (2, 11));
			// From inside it, back over it.
			down(&mut app, (0, 7), PointerButton::Primary, 1, none);
			drag(&mut app, (0, 1));
			up(&mut app, (0, 1), PointerButton::Primary, none);
			let (anchor, head) = primary(&app);
			assert!(!(ATOM.start < anchor && anchor < ATOM.end), "anchor inside at {anchor}");
			assert_eq!(head, 1);
		}

		#[test]
		fn atom_typing_a_label_makes_one_and_splitting_one_unmakes_it() {
			let mut app = mounted_with(&["📷 #1", "📷 #2"]);
			caret(&mut app, TEXT.len() - 1);
			for s in ["📷", " ", "#", "2"] {
				crate::input::type_text(&mut app.ui, app.code.root(), s);
			}
			let end = TEXT.len() - 1;
			assert_eq!(ranges(&app), vec![ATOM, end..end + 7]);
			let view = app.code.view(&app.ui).expect("mounted");
			let label = view.atom_ranges().nth(1).map(|(_, a)| a.label.clone());
			assert_eq!(label.as_deref(), Some("📷 #2"));
			// An edit splitting the first label (a remote's: the caret can't).
			{
				let mut doc = app.doc.borrow_mut();
				let end = doc.text.len();
				doc.apply_remote(&ChangeSet::insert(end, 9, "x"));
			}
			frame(&mut app, 32.0);
			assert_eq!(ranges(&app), vec![end + 1..end + 8], "only the typed label is left");
		}

		#[test]
		fn atom_hover_reports_the_label_and_its_box() {
			let mut app = mounted_with(&["📷 #1"]);
			drag(&mut app, (0, 7));
			let Some(Some(hover)) = app.hovers.borrow().last().cloned() else {
				panic!("no hover: {:?}", app.hovers.borrow())
			};
			assert_eq!(hover.label, "📷 #1");
			assert_eq!(hover.kind, AtomKind::Image);
			let (first, last, past) =
				(cell(&mut app, (0, 4)), cell(&mut app, (0, 8)), cell(&mut app, (0, 9)));
			let r = hover.rect;
			let covers = |p: Vec2| r.x <= p.x && p.x < r.x + r.w && r.y <= p.y && p.y < r.y + r.h;
			assert!(covers(first) && covers(last) && !covers(past), "{r:?}");
			drag(&mut app, (0, 8));
			assert_eq!(app.hovers.borrow().len(), 1, "moving within it reports nothing");
			drag(&mut app, (0, 1));
			assert_eq!(app.hovers.borrow().last(), Some(&None), "leaving it reports none");
		}
	}
}

/// Folding on a mounted block view: the chords, carets leaving folds, edits
/// above a fold, reveals unfolding.
mod folding {
	use super::*;
	use crate::keys::Chord;

	const SRC: &str = "fn a() {\n    one\n    two\n}\nfn b() {\n    three\n}\n";

	#[test]
	fn fold_chords_hide_rows_and_carets_leave_the_hidden_lines() {
		let (mut app, _) = app(SRC, Layout::Block, 320.0, 200.0);
		frame(&mut app, 0.0);
		frame(&mut app, 16.0);
		app.code.with(&mut app.ui, |ui, view, doc| {
			let lines = doc.text.len_lines() as u64;
			view.set_caret(ui, doc, doc.text.line_to_byte(2) + 4);
			view.fold_chord(ui, doc, Chord::Fold);
			assert_eq!(view.text.map.folds(), [(0, 3)], "the innermost range around the caret");
			assert_eq!(view.sels.primary().head, doc.text.line_range(0).end, "at the header's end");
			assert_eq!(view.text.map.rows(), lines - 3);
			view.fold_chord(ui, doc, Chord::FoldAll);
			assert_eq!(view.text.map.folds(), [(0, 3), (4, 6)]);
			assert_eq!(view.text.map.rows(), lines - 5);
			view.fold_chord(ui, doc, Chord::ToggleFold);
			assert_eq!(view.text.map.folds(), [(4, 6)], "the caret's fold opened");
			view.fold_chord(ui, doc, Chord::UnfoldAll);
			assert!(view.text.map.folds().is_empty());
			assert_eq!(view.text.map.rows(), lines);
		});
	}

	#[test]
	fn typing_above_keeps_a_fold_and_revealing_inside_unfolds_it() {
		let (mut app, _) = app(SRC, Layout::Block, 320.0, 200.0);
		frame(&mut app, 0.0);
		frame(&mut app, 16.0);
		app.code.with(&mut app.ui, |ui, view, doc| {
			view.fold_chord(ui, doc, Chord::FoldAll);
			view.set_caret(ui, doc, 0);
			view.insert_text(ui, doc, "// x\n");
			assert_eq!(view.text.map.folds(), [(1, 4), (5, 7)], "both moved down a line");
			// Go to line 3 (inside the first fold): it opens, the other stays.
			view.goto(ui, doc, 3, None);
			assert_eq!(view.text.map.folds(), [(5, 7)]);
			assert_eq!(doc.text.byte_to_line(view.sels.primary().head), 2);
			// A caret placed inside the other (find, git changes) opens it.
			view.set_caret(ui, doc, doc.text.line_to_byte(6) + 2);
			assert!(view.text.map.folds().is_empty());
		});
	}

	#[test]
	fn a_range_unfolds_what_hides_its_ends() {
		let (mut app, _) = app(SRC, Layout::Block, 320.0, 200.0);
		frame(&mut app, 0.0);
		frame(&mut app, 16.0);
		app.code.with(&mut app.ui, |ui, view, doc| {
			view.fold_chord(ui, doc, Chord::FoldAll);
			view.goto_lines(ui, doc, LineRange::new(3, 6));
			assert!(view.text.map.folds().is_empty(), "each end was in a fold");
			view.fold_chord(ui, doc, Chord::FoldAll);
			view.goto_lines(ui, doc, LineRange::new(1, 6));
			assert_eq!(view.text.map.folds(), [(0, 3)], "one inside the range stays");
			assert_eq!(view.sels.primary().range(), 0..doc.text.line_to_byte(6));
		});
	}

	#[test]
	fn a_folded_bracket_shows_its_closer_after_the_chip_and_both_unfold() {
		let (mut app, _) = app(SRC, Layout::Block, 320.0, 200.0);
		frame(&mut app, 0.0);
		frame(&mut app, 16.0);
		app.code.with(&mut app.ui, |ui, view, doc| {
			view.set_caret(ui, doc, doc.text.line_to_byte(1) + 4);
			view.fold_chord(ui, doc, Chord::Fold);
			assert_eq!(view.text.map.folds(), [(0, 3)], "through the closer's line");
		});
		frame(&mut app, 32.0);
		app.code.with(&mut app.ui, |_, view, doc| {
			{
				let frame = view.rows.frame.borrow();
				let rows = frame.rows.iter().filter(|r| r.line != usize::MAX);
				let shown: Vec<_> = rows.map(|r| (r.line, r.chip, r.closer.as_str())).collect();
				assert_eq!(shown[..2], [(0, Some(8), "}"), (4, None, "")], "`fn a() {{⋯}}`");
			}
			// `fn a() {` ends at column 8: the chip, then the closer at 11.
			let row = view.text.map.row_of(0);
			assert_eq!(view.chip_at(doc, row, 9.5), Some(0), "on the chip");
			assert_eq!(view.chip_at(doc, row, 11.5), Some(0), "on the closer");
			assert_eq!(view.chip_at(doc, row, 12.5), None, "past it");
			assert_eq!(view.chip_at(doc, view.text.map.row_of(4), 9.5), None, "an unfolded line");
		});
	}
}

#[test]
fn replace_selects_the_next_match_once() {
	let (mut app, _) = app("foo foo foo", Layout::Block, 320.0, 200.0);
	app.code
		.with(&mut app.ui, |ui, view, doc| {
			view.search(ui, doc, "foo", true, false);
			ui.set_input_value(view.search.find.nodes().replace, "bar");
			view.find_replace(ui, doc, false).expect("first match");
			assert_eq!(view.selections().primary().range(), 4..7);

			ui.set_input_value(view.search.find.nodes().replace, "foobar");
			view.find_replace(ui, doc, false).expect("second match");
			assert_eq!(doc.text.text(0..doc.text.len()), "bar foobar foo");
			assert_eq!(view.selections().primary().range(), 11..14);
		})
		.expect("mounted");
}

#[test]
fn the_find_bar_offers_replace_only_where_text_can_change() {
	let (mut app, _) = app("foo foo", Layout::Block, 320.0, 200.0);
	let (more, row) = app
		.code
		.with(&mut app.ui, |ui, view, doc| {
			view.open_find(ui, doc, crate::find::Mode::Find, false);
			let row = view.search.find.nodes().replace_row;
			(ui.query_all(".find-more").expect("selector")[0], row)
		})
		.expect("mounted");
	frame(&mut app, 16.0);
	assert!(app.ui.rect(more).raw().w > 0.0, "the chevron shows");
	for shown in [true, false] {
		app.ui.click(more);
		frame(&mut app, 16.0);
		assert_eq!(app.ui.rect(row).raw().h > 0.0, shown);
	}
	app.code
		.with(&mut app.ui, |ui, view, doc| {
			doc.meta.read_only = Some("locked".to_owned());
			view.open_find(ui, doc, crate::find::Mode::Find, true);
		})
		.expect("mounted");
	frame(&mut app, 16.0);
	assert_eq!(app.ui.rect(more).raw().w, 0.0, "nothing to replace in read-only text");
	assert_eq!(app.ui.rect(row).raw().h, 0.0);
}

#[test]
fn replace_stays_in_the_selection_as_it_shrinks() {
	let (mut app, _) = app("foofoofoo", Layout::Block, 320.0, 200.0);
	app.code
		.with(&mut app.ui, |ui, view, doc| {
			view.set_selections(ui, doc, Selections::single(Selection::new(0, 6)));
			view.search.find.opts.within = true;
			view.search(ui, doc, "foo", true, false);
			view.find_step(ui, doc, false);
			assert_eq!(view.selections().primary().range(), 3..6);

			ui.set_input_value(view.search.find.nodes().replace, "");
			view.find_replace(ui, doc, false).expect("second match");
			assert_eq!(doc.text.text(0..doc.text.len()), "foofoo");
			assert_eq!(view.selections().primary().range(), 0..3, "3..6 was never selected");
		})
		.expect("mounted");
}

/// The selection find was opened on, while its matches take its place.
mod find_scope {
	use super::*;
	use crate::{
		find::{FindOption, Mode},
		keys::Chord,
	};

	/// Per row (first column, last column) of the tinted selection.
	fn tinted(app: &App) -> Vec<(usize, u32, u32)> {
		let frame = app.code.view(&app.ui).expect("mounted").rows.frame.borrow();
		let rows = frame.rows.iter().filter(|r| r.line != usize::MAX);
		rows
			.flat_map(|r| r.scope.iter().map(|&(a, b)| (r.line, a, b)))
			.collect()
	}

	/// `what` on six lines, the second to fourth selected, ⌘F pressed and
	/// `what` typed.
	fn finding() -> App {
		let (mut app, _) = app(&"what\n".repeat(6), Layout::Block, 600.0, 300.0);
		frame(&mut app, 0.0);
		select_ranges(&mut app, &[(5, 19)]);
		app.code.run_chord(&mut app.ui, Chord::Find(false));
		frame(&mut app, 16.0);
		assert!(tinted(&app).is_empty(), "the selection itself still shows");
		app.ui.handle_input(InputEvent::Text("what".into()));
		frame(&mut app, 32.0);
		app
	}

	fn selected(app: &App) -> std::ops::Range<usize> {
		let view = app.code.view(&app.ui).expect("mounted");
		view.selections().primary().range()
	}

	#[test]
	fn a_match_takes_the_selection_and_its_text_stays_tinted() {
		let mut app = finding();
		assert_eq!(selected(&app), 5..9);
		assert_eq!(tinted(&app), [(1, 0, 4), (2, 0, 4), (3, 0, 4)]);
		app.code
			.with(&mut app.ui, |ui, view, doc| view.close_find(ui, doc));
		frame(&mut app, 48.0);
		assert!(tinted(&app).is_empty(), "gone with the bar");
	}

	#[test]
	fn the_scope_tints_spaces_but_not_newline_markers() {
		let (mut app, _) = app("what\n\nwhat \nwhat\n", Layout::Block, 600.0, 300.0);
		frame(&mut app, 0.0);
		select_ranges(&mut app, &[(0, 11)]);
		app.code.run_chord(&mut app.ui, Chord::Find(false));
		frame(&mut app, 16.0);
		app.ui.handle_input(InputEvent::Text("what".into()));
		frame(&mut app, 32.0);
		assert_eq!(tinted(&app), [(0, 0, 4), (2, 0, 5)]);
	}

	#[test]
	fn the_replace_row_opens_without_narrowing_it_to_the_match() {
		let mut app = finding();
		app.code
			.with(&mut app.ui, |ui, view, doc| view.open_find(ui, doc, Mode::Find, true));
		frame(&mut app, 48.0);
		assert_eq!(tinted(&app), [(1, 0, 4), (2, 0, 4), (3, 0, 4)]);
		app.code.with(&mut app.ui, |ui, view, doc| {
			view.search.find.flip(ui, FindOption::Within);
			view.find_changed(ui, doc);
			view.find_step(ui, doc, true);
		});
		assert_eq!(selected(&app), 15..19, "back from its first match to its last");
	}

	#[test]
	fn an_edit_above_moves_it_along() {
		let mut app = finding();
		{
			let mut doc = app.doc.borrow_mut();
			let len = doc.text.len();
			doc.apply_remote(&ChangeSet::insert(len, 0, "new\n"));
		}
		frame(&mut app, 48.0);
		assert_eq!(tinted(&app), [(2, 0, 4), (3, 0, 4), (4, 0, 4)]);
	}

	#[test]
	fn a_selected_word_is_tinted_only_once_the_search_keeps_to_it() {
		let (mut app, _) = app("what what what", Layout::Block, 600.0, 300.0);
		frame(&mut app, 0.0);
		select_ranges(&mut app, &[(5, 9)]);
		app.code.run_chord(&mut app.ui, Chord::Find(false));
		app.code.run_chord(&mut app.ui, Chord::FindStep(false));
		frame(&mut app, 16.0);
		assert_eq!(selected(&app), 10..14);
		assert!(tinted(&app).is_empty(), "the word is the query, not a place to search");
	}
}

/// The clear button takes its room from the query's text: the bar and its
/// other controls stand where they stood while the field was empty.
#[test]
fn typing_a_query_moves_nothing_in_the_find_bar() {
	let (mut app, _) = app("what\nwhat\n", Layout::Block, 700.0, 300.0);
	frame(&mut app, 0.0);
	app.code
		.run_chord(&mut app.ui, crate::keys::Chord::Find(false));
	let places = |app: &mut App, now: f64| {
		frame(app, now);
		app.ui
			.query_all(".find-bar, .find-search, .find-toggle, .find-button")
			.expect("selector")
			.into_iter()
			.map(|n| app.ui.rect(n).raw())
			.collect::<Vec<_>>()
	};
	// Past its entrance.
	frame(&mut app, 16.0);
	frame(&mut app, 500.0);
	let empty = places(&mut app, 1_000.0);
	app.ui.handle_input(InputEvent::Text("what".into()));
	let typed = places(&mut app, 1_500.0);
	assert!(empty.len() > 8);
	assert_eq!(typed, empty);
}

#[test]
fn find_keeps_the_query_and_controls_in_view_when_a_split_narrows() {
	let (mut app, _) = app("what\nwhat\n", Layout::Block, 700.0, 300.0);
	frame(&mut app, 0.0);
	app.code
		.run_chord(&mut app.ui, crate::keys::Chord::Find(true));
	app.ui.handle_input(InputEvent::Text("what".into()));
	frame(&mut app, 16.0);
	let nodes = app.code.view(&app.ui).unwrap().search.find.nodes();
	let controls = app
		.ui
		.query_all(".find-in, .find-button, .find-toggle, .find-count, .find-replace-button, .fld-x")
		.expect("selector");
	let mut now = 16.0;
	for width in [311.0, 231.0, 180.0, 700.0] {
		app.ui.set_viewport(width, 300.0, 1.0);
		now += 500.0;
		frame(&mut app, now);
		let bar = app.ui.rect(nodes.root).raw();
		let query = app.ui.rect(nodes.query).raw();
		assert_eq!(app.ui.focused(), Some(nodes.query));
		assert!(query.w >= 40.0, "{width}px split leaves only {}px for the query", query.w);
		assert!(app.ui.rect(nodes.replace).raw().w >= 40.0, "Replace is clipped at {width}px");
		for &control in &controls {
			let rect = app.ui.rect(control).raw();
			assert!(rect.w > 0.0 && bar.contains_rect(&rect), "{width}px: {rect:?} outside {bar:?}");
		}
	}
}

#[test]
fn replace_goes_on_after_the_replacement_wherever_the_caret_is() {
	let (mut app, _) = app("x foo foo", Layout::Block, 320.0, 200.0);
	app.code
		.with(&mut app.ui, |ui, view, doc| {
			view.search(ui, doc, "foo", true, false);
			view.set_selections(ui, doc, Selections::single(Selection::new(0, 0)));
			ui.set_input_value(view.search.find.nodes().replace, "foobar");
			view.find_replace(ui, doc, false).expect("first match");
			assert_eq!(doc.text.text(0..doc.text.len()), "x foobar foo");
			assert_eq!(view.selections().primary().range(), 9..12);
		})
		.expect("mounted");
}

/// The selection's other occurrences on a mounted block view: tinted rows
/// at once, scrollbar ticks once the selection rests, nothing under find.
mod occurrences {
	use super::*;

	const SRC: &str = "let tags = 1;\nfn tags() {}\nlet tagsx = tags;\n";

	/// (line, start column, end column) of every tinted occurrence shown.
	fn tinted(app: &App) -> Vec<(usize, u32, u32)> {
		let frame = app.code.view(&app.ui).expect("mounted").rows.frame.borrow();
		let rows = frame.rows.iter().filter(|r| r.line != usize::MAX);
		rows
			.flat_map(|r| r.occur.iter().map(|&(a, b)| (r.line, a, b)))
			.collect()
	}

	/// Runs frames until the selection's occurrences are counted; false when
	/// that takes over 30 s.
	fn counted(app: &mut App, now: &mut f64) -> bool {
		let start = Instant::now();
		while start.elapsed() < Duration::from_secs(30) {
			*now += 16.0;
			frame(app, *now);
			if app
				.code
				.view(&app.ui)
				.expect("mounted")
				.search
				.occur
				.tick_starts(64)
				.next()
				.is_some()
			{
				return true;
			}
			std::thread::sleep(Duration::from_millis(1));
		}
		false
	}

	#[test]
	fn a_word_tints_whole_words_and_part_of_one_tints_substrings() {
		let (mut app, _) = app(SRC, Layout::Block, 320.0, 200.0);
		frame(&mut app, 0.0);
		select_ranges(&mut app, &[(4, 8)]);
		frame(&mut app, 16.0);
		assert_eq!(tinted(&app), [(1, 3, 7), (2, 12, 16)], "not itself, not `tagsx`");
		select_ranges(&mut app, &[(5, 7)]);
		frame(&mut app, 32.0);
		assert_eq!(tinted(&app), [(1, 4, 6), (2, 5, 7), (2, 13, 15)]);
		select_ranges(&mut app, &[(4, 8), (18, 22)]);
		frame(&mut app, 48.0);
		assert!(tinted(&app).is_empty(), "several selections");
	}

	#[test]
	fn a_resting_selection_ticks_the_scrollbar_and_typing_starts_over() {
		let (mut app, _) = app(SRC, Layout::Block, 320.0, 200.0);
		let mut now = 0.0;
		frame(&mut app, now);
		select_ranges(&mut app, &[(4, 8)]);
		frame(&mut app, 16.0);
		let view = app.code.view(&app.ui).expect("mounted");
		assert_eq!(view.search.occur.tick_starts(64).count(), 0, "nothing counted before the pause");
		now = 16.0;
		assert!(counted(&mut app, &mut now), "the count lands");
		let starts: Vec<_> = app
			.code
			.view(&app.ui)
			.expect("mounted")
			.search
			.occur
			.tick_starts(64)
			.collect();
		assert_eq!(starts, [4, 17, 39], "every whole-word occurrence, its own included");
		app.code
			.with(&mut app.ui, |ui, view, doc| view.insert_text(ui, doc, "x"));
		now += 16.0;
		frame(&mut app, now);
		let view = app.code.view(&app.ui).expect("mounted");
		assert!(
			tinted(&app).is_empty() && view.search.occur.tick_starts(64).next().is_none(),
			"a caret"
		);
		// `let x = 1;` now: the third line starts three bytes earlier.
		select_ranges(&mut app, &[(0, 3)]);
		now += 16.0;
		frame(&mut app, now);
		assert_eq!(tinted(&app), [(2, 0, 3)], "`let` in the edited text");
		assert!(counted(&mut app, &mut now), "counted again");
		let starts: Vec<_> = app
			.code
			.view(&app.ui)
			.expect("mounted")
			.search
			.occur
			.tick_starts(64)
			.collect();
		assert_eq!(starts, [0, 24]);
	}

	#[test]
	fn find_marks_take_over_from_the_occurrences() {
		let (mut app, _) = app(SRC, Layout::Block, 320.0, 200.0);
		let mut now = 0.0;
		frame(&mut app, now);
		select_ranges(&mut app, &[(4, 8)]);
		frame(&mut app, 16.0);
		now = 16.0;
		assert!(counted(&mut app, &mut now));
		app.code
			.with(&mut app.ui, |ui, view, doc| view.search(ui, doc, "tags", true, false));
		now += 16.0;
		frame(&mut app, now);
		let view = app.code.view(&app.ui).expect("mounted");
		assert!(tinted(&app).is_empty(), "find marks the matches instead");
		assert!(view.search.occur.tick_starts(64).next().is_none(), "and ticks them");
	}
}

mod kill_buffer {
	use super::*;
	use crate::keys::Chord;

	/// The document's text.
	fn text(app: &App) -> String {
		let doc = app.doc.borrow();
		doc.text.text(0..doc.text.len()).into_owned()
	}

	#[test]
	fn kills_in_a_row_add_up_and_a_caret_move_starts_over() {
		let (mut app, _) = app("one\ntwo\nthree\n", Layout::Block, 320.0, 200.0);
		frame(&mut app, 0.0);
		for _ in 0..3 {
			app.code.run_chord(&mut app.ui, Chord::KillLine);
		}
		assert_eq!(text(&app), "\nthree\n");
		app.code.run_chord(&mut app.ui, Chord::Yank);
		assert_eq!(text(&app), "one\ntwo\nthree\n", "one piece: what all three took");
		// The caret moved: the next kill replaces the buffer.
		app.code
			.command(&mut app.ui, EditCommand::MoveDown { extend: false });
		app.code.run_chord(&mut app.ui, Chord::KillLine);
		assert_eq!(text(&app), "one\ntwo\nthr\n");
		app.code.command(&mut app.ui, EditCommand::Yank);
		app.code.command(&mut app.ui, EditCommand::Yank);
		assert_eq!(text(&app), "one\ntwo\nthreeee\n");
	}
}

#[test]
fn a_hunk_bar_makes_blank_room_in_flow_under_its_hunks_first_line() {
	let (mut app, _) = app("a\nB\nC\nd\n", Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	let hunk = crate::git::Hunk { kind: crate::git::Kind::Modified, new: 1..3, old: 1..3 };
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.set_git_diff(ui, doc, Rope::from("a\nb\nc\nd\n"), vec![hunk])
	});
	frame(&mut app, 16.0);
	let rows_of = |app: &App| {
		let view = app.code.view(&app.ui).expect("mounted");
		(view.text.map.row_of(1), view.text.map.row_of(2), view.text.map.row_of(3))
	};
	let before = rows_of(&app);
	let opened = app
		.code
		.with(&mut app.ui, |ui, view, doc| view.tap_hunk(ui, doc, 0))
		.expect("mounted");
	assert!(opened, "a tap on a closed hunk opens its bar");
	frame(&mut app, 32.0);
	let room = app
		.code
		.view(&app.ui)
		.and_then(|v| v.input.hunk_bar.as_ref())
		.map(|b| b.rows)
		.expect("the bar is open");
	assert!(room >= 1);
	let (first, second, third) = rows_of(&app);
	assert_eq!(first, before.0, "the hunk's first line stays");
	assert_eq!(second, before.1 + u64::from(room), "the next line moves down by the room");
	assert_eq!(third, before.2 + u64::from(room));
	{
		let view = app.code.view(&app.ui).expect("mounted");
		let frame = view.rows.frame.borrow();
		let blank: Vec<_> = frame
			.rows
			.iter()
			.filter(|r| r.line == 2 && r.ghost.is_some())
			.collect();
		assert_eq!(blank.len(), room as usize, "the room's rows are shown");
		assert!(
			blank
				.iter()
				.all(|r| r.text.is_empty() && r.tint == 0 && r.git == 0)
		);
	}
	let opened = app
		.code
		.with(&mut app.ui, |ui, view, doc| view.tap_hunk(ui, doc, 0))
		.expect("mounted");
	assert!(!opened, "a second tap folds it");
	frame(&mut app, 48.0);
	assert_eq!(rows_of(&app), before, "the room is gone with the bar");
}

/// A view of `a B c` against `a b x y c`, "b" modified and "x y" deleted, its
/// changes in the gutter lane alone; `numbers`: with line numbers.
fn lane_only_app(numbers: crate::LineNumberMode) -> App {
	let (mut app, _) = app("a\nB\nc\nd\n", Layout::Block, 320.0, 400.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.set_line_number_mode(ui, numbers);
		view.set_git_inline(ui, doc, false);
		view.set_git_bases(
			ui,
			doc,
			Some(crate::git::Bases {
				index: Some(Rope::from("a\nb\nc\nx\ny\nd\n")),
				head:  None,
				stage: true,
			}),
		);
	});
	let mut now = 0.0;
	loop {
		frame(&mut app, now);
		let view = app.code.view(&app.ui).expect("mounted");
		if view.changes().settled(&app.doc.borrow()) && view.hunks().len() == 2 {
			break;
		}
		now += 16.0;
		assert!(now < 60_000.0, "the diff never landed");
		std::thread::yield_now();
	}
	frame(&mut app, now + 16.0);
	app
}

/// Where row `row`'s git marker is, in window px.
fn marker(app: &mut App, row: f32) -> stencil_math::Vec2 {
	let view = app.code.view(&app.ui).expect("mounted");
	let m = view.font.metrics.expect("measured");
	let lane = crate::paint::git_lane_x(view.gutter_cols(&app.doc.borrow()), m.w);
	let text = view.nodes.text;
	let text = app.ui.rect(text).raw();
	stencil_math::Vec2::new(text.x + lane + 1.0, (row + 0.5).mul_add(m.h, text.y))
}

#[test]
fn changes_in_the_gutter_alone_mark_lines_without_touching_the_text() {
	use crate::{LineNumberMode, paint};

	for numbers in [LineNumberMode::Absolute, LineNumberMode::Off] {
		let app = lane_only_app(numbers);
		let view = app.code.view(&app.ui).expect("mounted");
		let frame = view.rows.frame.borrow();
		let rows: Vec<_> = frame
			.rows
			.iter()
			.filter(|r| r.line != usize::MAX)
			.map(|r| (r.text.as_str(), r.ghost, r.git))
			.collect();
		assert_eq!(
			rows,
			[
				("a", None, 0),
				("B", None, paint::GIT_MOD),
				("c", None, 0),
				("d", None, paint::GIT_DEL),
				("", None, 0),
			],
			"{numbers:?}: the file's own rows, the deletion marked where it was"
		);
		assert!(frame.rows.iter().all(|r| r.tint == 0 && r.words.is_empty()));
		assert!(frame.gutter > paint::GUTTER_PAD, "{numbers:?}: the lane has room to paint");
	}
}

#[test]
fn a_gutter_marker_opens_its_change_and_the_text_stays_quiet() {
	let mut app = lane_only_app(crate::LineNumberMode::Off);
	let at = marker(&mut app, 3.0);
	let (pointer, mods) = (Pointer::MOUSE, stencil_ui::Modifiers::default());
	app.ui
		.handle_input(InputEvent::PointerMove { x: at.x + 60.0, y: at.y, pointer, mods });
	frame(&mut app, 70_000.0);
	assert!(app.ui.query_all(".ed-hunk").expect("a selector").is_empty());

	app.ui.handle_input(InputEvent::PointerDown {
		x: at.x,
		y: at.y,
		button: PointerButton::Primary,
		clicks: 1,
		pointer,
		mods,
	});
	app.ui.handle_input(InputEvent::PointerUp {
		x: at.x,
		y: at.y,
		button: PointerButton::Primary,
		pointer,
		mods,
	});
	frame(&mut app, 70_016.0);
	let old: Vec<_> = app
		.ui
		.query_all(".ed-peek-l")
		.expect("a selector")
		.into_iter()
		.map(|n| app.ui.text_content(n))
		.collect();
	assert_eq!(old, ["x", "y"], "the peek shows the deleted lines");

	let staged = Rc::new(RefCell::new(Vec::new()));
	let out = Rc::clone(&staged);
	app.ui
		.on_action::<CodeAction>(app.code.root(), move |_, action| {
			if let CodeAction::Stage(patch) = action {
				out.borrow_mut().push(patch.clone());
			}
			true
		});
	let stage = app.ui.query_all(".ed-peek .ed-hb").expect("a selector")[0];
	app.ui.click(stage);
	assert_eq!(staged.borrow().len(), 1, "the peek stages its change");
	assert!(staged.borrow()[0].contains("-x\n-y\n"));
	assert!(app.ui.query_all(".ed-peek").expect("a selector").is_empty());
}

#[test]
fn guide_levels_match_rope_scans_across_row_and_blank_boundaries() {
	use crate::paint::Row;

	for edge in ["", " \t edge"] {
		let mut source = format!("{edge}\r\n\t  first\r\n");
		for blanks in [63, 64, 129] {
			source.push_str(&" \t\r\n".repeat(blanks));
			source.push_str(" \t  next\r\n");
		}
		for indent in [4096, 4097] {
			source.push_str(&" ".repeat(indent));
			source.push_str("x\r\n");
		}
		source.push_str(" \t\u{a0}\r\n");
		source.push_str(edge);
		let (mut app, _) = app(&source, Layout::Block, 320.0, 200.0);
		app.code.with(&mut app.ui, |_, view, doc| {
			let text = &doc.text;
			for (tab, unit) in [(1, 0), (4, 3), (8, 4)] {
				view.text.map.set_tab(tab);
				view.rows.frame.borrow_mut().unit = unit;
				// The previous implementation, independent of each displayed row's
				// text.
				let level = |line: usize| {
					let mut col = 0u32;
					for c in text.chars_at(text.line_range(line).start) {
						match c {
							' ' => col += 1,
							'\t' => col += tab - col % tab,
							'\n' | '\r' => return None,
							_ => return Some((col / unit.max(1)) as u16),
						}
						if col > 4096 {
							break;
						}
					}
					None
				};
				let expected: Vec<_> = (0..text.len_lines())
					.map(|line| {
						level(line).unwrap_or_else(|| {
							let above = (line.saturating_sub(64)..line)
								.rev()
								.find_map(&level)
								.unwrap_or(0);
							let below = (line + 1..(line + 64).min(text.len_lines()))
								.find_map(&level)
								.unwrap_or(0);
							above.min(below)
						})
					})
					.collect();
				for variant in 0..5 {
					let mut rows = Vec::new();
					for line in 0..text.len_lines() {
						let mut ghost = Row::default();
						ghost.line = line;
						ghost.ghost = Some(0);
						ghost.text = "phantom".into();
						ghost.guides = u16::MAX;
						rows.push(ghost);
						let mut row = Row::default();
						row.line = line;
						row.text = text.text(text.line_range(line)).into_owned();
						let indent = row.text.len() - row.text.trim_start_matches([' ', '\t']).len();
						match variant {
							1 | 2 if indent > 0 => {
								if variant == 1 {
									let mut first = Row::default();
									first.line = line;
									first.text = row.text[..indent].into();
									rows.push(first);
								}
								// Also test a viewport starting at a continuation row.
								row.text.drain(..indent);
								row.byte0 = indent;
								row.sub = 1;
							},
							3 => {
								row.text.drain(..indent);
								row.byte0 = indent;
								row.window = true;
							},
							4 => {
								row.text.insert(0, 'x');
								row.preedit = Some((0, 1));
							},
							_ => {},
						}
						rows.push(row);
					}
					let mut invalid = Row::default();
					invalid.line = usize::MAX;
					invalid.guides = u16::MAX;
					rows.push(invalid);
					view.rows.frame.borrow_mut().rows = rows;
					view.guides(doc);
					for row in &view.rows.frame.borrow().rows {
						let want = if row.ghost.is_some() || row.line == usize::MAX {
							u16::MAX
						} else {
							expected[row.line]
						};
						assert_eq!(
							row.guides, want,
							"line {}, sub {}, variant {variant}, tab {tab}, unit {unit}",
							row.line, row.sub
						);
					}
				}
			}
		});
	}
}

#[test]
fn show_keeps_unchanged_rows_but_rebuilds_after_read_side_catch_up() {
	let (mut app, _) = app("日本語\n", Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		// An unchanged show must leave the shared painted frame untouched: layout
		// needs its exclusive borrow to refill rows and replace the marks.
		let painted = Rc::clone(&view.rows.frame);
		{
			let held = painted.borrow();
			view.show(ui, doc);
			assert_eq!(held.rows[0].text, "日本語");
		}
		for prefix in ["a", "b"] {
			doc.apply_remote(&ChangeSet::insert(doc.text.len(), 0, prefix));
			if prefix == "a" {
				view.facts(doc);
			} else {
				view.source_anchor(doc);
			}
			assert_eq!(view.rows.seen, Some(doc.version), "the getter already followed the edit");
			view.show(ui, doc);
			assert_eq!(painted.borrow().rows[0].text, doc.text.line(0).trim_end());
			assert!(!view.rows.stale);
		}
		// Detected indentation arrives after loading, without a new text version.
		doc.meta.indent = encoding::Indent::Spaces(2);
		view.show(ui, doc);
		assert_eq!(painted.borrow().unit, 2);
		view.set_line_numbers(ui, false);
		view.show(ui, doc);
		assert_eq!(painted.borrow().gutter, 0);
	});
}

#[cfg(native)]
#[test]
fn ast_folds_and_expand_shrink_selection_drive_code_view() {
	let src = "\
use std::fmt;
use std::io;

pub fn demo() {
    let msg = \"hello world\";
    println!(\"{msg}\");
}
";
	let (mut app, _) = app_as("demo.rs", src, Layout::Block, 480.0, 240.0);
	assert!(
		app.doc
			.borrow_mut()
			.ast_mut()
			.unwrap()
			.wait_for(0, Duration::from_secs(5))
	);
	frame(&mut app, 0.0);

	// AST FoldAll folds both the consecutive imports (0..=1) and `fn demo`
	// (3..=6).
	app.code.run_chord(&mut app.ui, crate::keys::Chord::FoldAll);
	frame(&mut app, 16.0);
	let folds = app.code.view(&app.ui).unwrap().text.map.folds().to_vec();
	assert!(folds.contains(&(0, 1)), "imports fold present: {folds:?}");
	assert!(folds.contains(&(3, 6)), "function fold present: {folds:?}");
	app.code
		.run_chord(&mut app.ui, crate::keys::Chord::UnfoldAll);

	// Smart AST expand & shrink selection starting inside `"hello world"`.
	let pos = src.find("hello").unwrap() + 1;
	app.code
		.with(&mut app.ui, |ui, view, doc| view.set_caret(ui, doc, pos));
	app.code.run_chord(&mut app.ui, crate::keys::Chord::Expand);
	let r1 = app
		.code
		.view(&app.ui)
		.unwrap()
		.selections()
		.primary()
		.range();
	assert_eq!(&src[r1.clone()], "hello");

	app.code.run_chord(&mut app.ui, crate::keys::Chord::Expand);
	let r2 = app
		.code
		.view(&app.ui)
		.unwrap()
		.selections()
		.primary()
		.range();
	assert_eq!(&src[r2.clone()], "hello world");

	app.code.run_chord(&mut app.ui, crate::keys::Chord::Expand);
	let r3 = app
		.code
		.view(&app.ui)
		.unwrap()
		.selections()
		.primary()
		.range();
	assert_eq!(&src[r3.clone()], "\"hello world\"");

	// Shrink retraces back to the inner string contents.
	app.code.run_chord(&mut app.ui, crate::keys::Chord::Shrink);
	let back = app
		.code
		.view(&app.ui)
		.unwrap()
		.selections()
		.primary()
		.range();
	assert_eq!(back, r2);
}

#[cfg(native)]
#[test]
fn sticky_scroll_pins_enclosing_scopes_and_click_jumps_to_header() {
	let mut src = String::from("mod engine {\n    impl Worker {\n        pub fn run(&self) {\n");
	for i in 0..40 {
		let _ = writeln!(src, "            let v{i} = {i};");
	}
	src.push_str("        }\n    }\n}\n");

	let (mut app, _) = app_as("engine.rs", &src, Layout::Block, 600.0, 260.0);
	assert!(
		app.doc
			.borrow_mut()
			.ast_mut()
			.unwrap()
			.wait_for(0, Duration::from_secs(5))
	);
	frame(&mut app, 0.0);

	// At top of file, no sticky rows are pinned.
	assert_eq!(
		app.code
			.view(&app.ui)
			.unwrap()
			.rows
			.frame
			.borrow()
			.sticky_len,
		0
	);

	// Scroll down inside `fn run` (past line 10).
	let row_h = app.code.view(&app.ui).unwrap().font.metrics.unwrap().h;
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.scroll_by(ui, doc, 0.0, f64::from(row_h) * 12.0);
	});
	frame(&mut app, 16.0);
	{
		let frame = app.code.view(&app.ui).unwrap().rows.frame.borrow();
		assert_eq!(frame.sticky_len, 3, "mod + impl + fn pinned");
		assert_eq!(frame.sticky[0].line, 0);
		assert_eq!(frame.sticky[1].line, 1);
		assert_eq!(frame.sticky[2].line, 2);
	}

	// Clicking the second sticky row (`impl Worker` at line 1) jumps caret to
	// line 1.
	let text_rect = app
		.ui
		.rect(app.code.view(&app.ui).unwrap().nodes.text)
		.raw();
	app.ui.handle_input(InputEvent::PointerDown {
		pointer: Pointer::MOUSE,
		x:       text_rect.x + 80.0,
		y:       text_rect.y + row_h * 1.5,
		button:  PointerButton::Primary,
		mods:    stencil_ui::Modifiers::default(),
		clicks:  1,
	});
	let caret_line = app
		.doc
		.borrow()
		.text
		.byte_to_line(app.code.view(&app.ui).unwrap().selections().primary().head);
	assert_eq!(caret_line, 1, "clicked sticky header jumps to impl Worker");

	// Disabling sticky scroll clears pinned rows.
	app.code
		.with_view(&mut app.ui, |ui, view| view.set_sticky_scroll(ui, false));
	frame(&mut app, 32.0);
	assert_eq!(
		app.code
			.view(&app.ui)
			.unwrap()
			.rows
			.frame
			.borrow()
			.sticky_len,
		0
	);
}

#[cfg(native)]
#[test]
fn gutter_runnable_play_button_invokes_host_run_target() {
	let src = "\
#[test]
fn adds_two() {
    assert_eq!(1 + 1, 2);
}
";
	let (mut app, _) = app_as("math.rs", src, Layout::Block, 480.0, 200.0);
	assert!(
		app.doc
			.borrow_mut()
			.ast_mut()
			.unwrap()
			.wait_for(0, Duration::from_secs(5))
	);
	frame(&mut app, 0.0);

	let (text_rect, m) = {
		let v = app.code.view(&app.ui).unwrap();
		let (node, m) = (v.nodes.text, v.font.metrics.unwrap());
		(app.ui.rect(node).raw(), m)
	};
	assert!(
		app.code.view(&app.ui).unwrap().rows.frame.borrow().rows[1].runnable,
		"fn adds_two row has gutter runnable marker"
	);

	// Click the `▶` play button in the leading gutter lane on line 1 (`fn
	// adds_two`).
	let click_x = text_rect.x + crate::paint::run_lane_x(m.w) + crate::paint::run_lane_w(m.w) * 0.5;
	let click_y = text_rect.y + m.h * 1.5;
	app.ui.handle_input(InputEvent::PointerDown {
		pointer: Pointer::MOUSE,
		x:       click_x,
		y:       click_y,
		button:  PointerButton::Primary,
		mods:    stencil_ui::Modifiers::default(),
		clicks:  1,
	});
	let runs = app.runs.borrow();
	assert_eq!(runs.len(), 1);
	assert_eq!(runs[0].kind, crate::RunnableKind::Test);
	assert_eq!(runs[0].symbol, "adds_two");
	assert_eq!(runs[0].command, "cargo test adds_two -- --exact --nocapture");
}

fn inlay(byte: usize, label: &str) -> crate::InlayHint {
	crate::InlayHint {
		byte,
		label: label.into(),
		kind: crate::InlayKind::Parameter,
		padding_left: false,
		padding_right: false,
		tooltips: Vec::new(),
	}
}

#[test]
fn inlay_gaps_exclude_source_marks_and_keep_tabs_on_source_stops() {
	let (mut app, _) = app("a\t=>z", Layout::Block, 480.0, 200.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.set_tab_width(ui, doc, 4);
		view.set_selections(ui, doc, Selections::single(Selection::new(0, 5)));
		view.set_diagnostics(ui, doc, vec![crate::Diagnostic::error(0..5, "invalid expression")]);
		let mut wide = inlay(1, "名");
		wide.padding_right = true;
		view.set_inlay_hints(ui, doc, vec![inlay(3, ":"), wide, inlay(1, "a:")]);
		{
			let painted = view.rows.frame.borrow();
			let row = &painted.rows[0];
			// Five label cells before the three-cell tab, one between '=' and '>'.
			assert_eq!(&row.sel[..], &[(0, 1, false), (6, 10, false), (11, 13, false)]);
			assert_eq!(&row.diags[..], &[(0, 1, 0), (6, 10, 0), (11, 13, 0)]);
			assert_eq!(painted.carets[0].col, 13);
		}
		view.set_inlay_hints(ui, doc, Vec::new());
		let painted = view.rows.frame.borrow();
		assert_eq!(&painted.rows[0].diags[..], &[(0, 7, 0)]);
		assert_eq!(painted.carets[0].col, 7);
	});
}

#[test]
fn inlay_reveal_reaches_the_last_glyph_even_on_wrapped_and_windowed_rows() {
	for (len, wrap) in [
		(4, WrapMode::Never),
		(4, WrapMode::Character),
		(limits::COLUMN_INDEX_BYTES + 32, WrapMode::Never),
	] {
		let (mut app, _) = app(&"a".repeat(len), Layout::Block, 260.0, 160.0);
		frame(&mut app, 0.0);
		app.code.with(&mut app.ui, |ui, view, doc| {
			view.set_wrap(ui, doc, wrap);
			view.set_inlay_hints(ui, doc, vec![inlay(1, &"b".repeat(300))]);
			view.set_caret(ui, doc, len);
			let text = ui.rect(view.nodes.text).raw();
			let last = view.byte_rect(ui, doc, len - 1).expect("last source glyph");
			assert!(last.x >= text.x && last.right() <= text.right(), "{len} {wrap:?}: {last:?}");
			let painted = view.rows.frame.borrow();
			assert_eq!(painted.carets[0].col, len as u32 + 300);
			drop(painted);
			assert_eq!(
				view.offset_at(ui, doc, last.x + last.w * 0.25, last.center().y),
				Some(len - 1)
			);
		});
	}
}

#[test]
fn preedit_caret_follows_complete_characters_before_commit() {
	let (mut app, _) = app("ab", Layout::Block, 480.0, 200.0);
	frame(&mut app, 0.0);
	app.code.focus(&mut app.ui);
	app.code
		.with(&mut app.ui, |ui, view, doc| view.set_caret(ui, doc, 1));
	for (now, byte, col) in [(16.0, 1, 1), (32.0, 3, 3), (48.0, 5, 3), (64.0, 8, 5)] {
		app.ui
			.handle_input(InputEvent::Preedit { text: "にほ".into(), cursor: Some((byte, byte)) });
		frame(&mut app, now);
		let view = app.code.view(&app.ui).unwrap();
		let painted = view.rows.frame.borrow();
		assert_eq!(painted.rows[0].text, "aにほb");
		assert_eq!(painted.carets[0].col, col);
	}
	assert_eq!(app.doc.borrow().text.to_string(), "ab");
	app.ui.handle_input(InputEvent::Text("日本".into()));
	frame(&mut app, 80.0);
	assert_eq!(app.doc.borrow().text.to_string(), "a日本b");
	let view = app.code.view(&app.ui).unwrap();
	assert_eq!(view.rows.frame.borrow().rows[0].text, "a日本b");
}

#[test]
fn ghost_text_single_line_pushes_trailing_chars_without_mutating_doc() {
	let (mut app, _) = app("fn foo() {}\n", Layout::Block, 480.0, 200.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.set_caret(ui, doc, 7); // between '(' and ')'
		view.set_ghost_text(ui, doc, Some("x: i32, y: i32"));
	});
	frame(&mut app, 16.0);
	// Document bytes must stay completely untouched while ghost text is shown.
	assert_eq!(app.doc.borrow().text.to_string(), "fn foo() {}\n");
	let view = app.code.view(&app.ui).expect("mounted");
	assert_eq!(view.ghost_text(), Some("x: i32, y: i32"));
	let painted = view.rows.frame.borrow();
	assert_eq!(painted.rows[0].text, "fn foo(x: i32, y: i32) {}");
	assert_eq!(painted.rows[0].ghost_inline, Some((7, 21)));
	// Caret sits right before the ghost suffix; trailing ')' shifts right
	// visually.
	assert_eq!(CodeView::col_in_row(&painted.rows[0], 0, 7, 4), Some(7));
	assert_eq!(CodeView::col_in_row(&painted.rows[0], 0, 8, 4), Some(22));
	assert_eq!(painted.carets.first().map(|c| c.col), Some(7));
}

#[test]
fn ghost_text_multiline_creates_phantom_rows_including_eof_without_shifting_doc_lines() {
	let (mut state, _) = app("fn main() {\n}\n", Layout::Block, 480.0, 240.0);
	frame(&mut state, 0.0);
	state.code.with(&mut state.ui, |ui, view, doc| {
		view.set_caret(ui, doc, 11); // end of line 0 ("fn main() {")
		view.set_ghost_text(ui, doc, Some("\n    let x = 1;\n    println!(\"{x}\");"));
	});
	frame(&mut state, 16.0);
	let view = state.code.view(&state.ui).expect("mounted");
	// 3 document lines + 2 continuation phantom rows = 5 visual rows.
	assert_eq!(view.text.map.rows(), 5);
	assert_eq!(view.text.map.slot(0), crate::Slot::Text(0, 0));
	assert_eq!(view.text.map.slot(1), crate::Slot::Phantom(1, 0));
	assert_eq!(view.text.map.slot(2), crate::Slot::Phantom(1, 1));
	assert_eq!(view.text.map.slot(3), crate::Slot::Text(1, 0));
	{
		let painted = view.rows.frame.borrow();
		assert_eq!(painted.rows[1].phantom_kind, crate::paint::PHANTOM_COMPLETION);
		assert_eq!(painted.rows[1].text, "    let x = 1;");
		assert_eq!(painted.rows[1].git, 0);
		assert_eq!(painted.rows[1].tint, 0);
		assert_eq!(painted.rows[2].phantom_kind, crate::paint::PHANTOM_COMPLETION);
		assert_eq!(painted.rows[2].text, "    println!(\"{x}\");");
		assert_eq!(painted.rows[3].line, 1);
		assert_eq!(painted.rows[3].text, "}");
	}

	// Also verify multi-line ghost text on the very last line of a single-line
	// file (EOF phantoms).
	let (mut eof_app, _) = app("let a = 1", Layout::Block, 480.0, 240.0);
	frame(&mut eof_app, 0.0);
	eof_app.code.with(&mut eof_app.ui, |ui, view, doc| {
		view.set_caret(ui, doc, 9);
		view.set_ghost_text(ui, doc, Some(";\nlet b = 2;\nlet c = 3;"));
	});
	frame(&mut eof_app, 16.0);
	let view = eof_app.code.view(&eof_app.ui).expect("mounted");
	assert_eq!(view.text.map.rows(), 3);
	assert_eq!(view.text.map.slot(0), crate::Slot::Text(0, 0));
	assert_eq!(view.text.map.slot(1), crate::Slot::Phantom(1, 0));
	assert_eq!(view.text.map.slot(2), crate::Slot::Phantom(1, 1));
	let painted = view.rows.frame.borrow();
	assert_eq!(painted.rows[0].text, "let a = 1;");
	assert_eq!(painted.rows[1].text, "let b = 2;");
	assert_eq!(painted.rows[2].text, "let c = 3;");
}

#[test]
fn ghost_text_prefix_typing_shrinks_seamlessly_and_mismatch_clears() {
	let (mut app, _) = app("let ", Layout::Block, 480.0, 200.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.focus(ui);
		view.set_caret(ui, doc, 4);
		view.set_ghost_text(ui, doc, Some("count = 42;"));
	});
	frame(&mut app, 16.0);
	// Type 'c' — matches prefix, so ghost shrinks without flickering/clearing.
	app.ui.handle_input(InputEvent::Text("c".into()));
	assert_eq!(app.doc.borrow().text.to_string(), "let c");
	assert_eq!(app.code.view(&app.ui).unwrap().ghost_text(), Some("ount = 42;"));
	// Type 'ou' — shrinks further.
	app.ui.handle_input(InputEvent::Text("ou".into()));
	assert_eq!(app.doc.borrow().text.to_string(), "let cou");
	assert_eq!(app.code.view(&app.ui).unwrap().ghost_text(), Some("nt = 42;"));
	// Type non-matching 'x' — clears ghost text.
	app.ui.handle_input(InputEvent::Text("x".into()));
	assert_eq!(app.doc.borrow().text.to_string(), "let coux");
	assert_eq!(app.code.view(&app.ui).unwrap().ghost_text(), None);
}

#[test]
fn ghost_text_accept_all_accept_word_cycle_dismiss_and_undo() {
	let (mut app, _) = app("let x = ", Layout::Block, 480.0, 200.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.focus(ui);
		view.set_caret(ui, doc, 8);
		view.set_ghost_candidates(ui, doc, vec![
			"alpha beta\n    gamma".into(),
			"delta epsilon".into(),
		]);
	});
	frame(&mut app, 16.0);
	// Cycle forward & backward through candidates.
	app.code.with(&mut app.ui, |ui, view, doc| {
		assert_eq!(view.ghost_text(), Some("alpha beta\n    gamma"));
		assert!(view.cycle_ghost_text(ui, doc, true));
		assert_eq!(view.ghost_text(), Some("delta epsilon"));
		assert!(view.cycle_ghost_text(ui, doc, false));
		assert_eq!(view.ghost_text(), Some("alpha beta\n    gamma"));
	});
	// Accept next word via MoveWordRight command (⌥→).
	app.code
		.command(&mut app.ui, EditCommand::MoveWordRight { extend: false });
	assert_eq!(app.doc.borrow().text.to_string(), "let x = alpha");
	assert_eq!(app.code.view(&app.ui).unwrap().ghost_text(), Some(" beta\n    gamma"));
	// Accept full remaining completion via InsertTab command (Tab).
	app.code.command(&mut app.ui, EditCommand::InsertTab);
	assert_eq!(app.doc.borrow().text.to_string(), "let x = alpha beta\n    gamma");
	assert_eq!(app.code.view(&app.ui).unwrap().ghost_text(), None);
	// Undo reverts the Tab accept cleanly in one step.
	assert!(app.doc.borrow_mut().undo().is_some());
	assert_eq!(app.doc.borrow().text.to_string(), "let x = alpha");

	// Esc dismisses ghost text without mutating text; Tab without ghost text
	// indents normally.
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.set_caret(ui, doc, doc.text.len());
		view.set_ghost_text(ui, doc, Some("_unused"));
	});
	app.code.command(&mut app.ui, EditCommand::Cancel);
	assert_eq!(app.code.view(&app.ui).unwrap().ghost_text(), None);
	assert_eq!(app.doc.borrow().text.to_string(), "let x = alpha");
	// Normal Tab inserts indentation when no ghost text is active.
	app.code.command(&mut app.ui, EditCommand::InsertTab);
	assert_ne!(app.doc.borrow().text.to_string(), "let x = alpha");
}

#[test]
fn inline_ai_streaming_diff_hunks_selective_accept_reject_and_single_undo() {
	let original = "fn a() {\n    let x = 1;\n    let y = 2;\n    let z = 3;\n}\n";
	let (mut app, _) = app(original, Layout::Block, 640.0, 320.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.set_selections(ui, doc, Selections::single(Selection::new(0, doc.text.len())));
		view.open_inline_ai(ui, doc, "Carly (@smol)");
		let req = view
			.submit_inline_ai(ui, doc, "update x and z")
			.expect("submits request");
		assert_eq!(req.selected_text, original);
		assert!(req.history.is_empty());
		// Stream chunks incrementally, including a fenced code block split across
		// chunks.
		view.push_inline_ai_chunk(ui, doc, "```rust\nfn a() {\n    let x = 10;\n");
		assert!(matches!(view.inline_ai().unwrap().status, crate::InlineAiStatus::Streaming));
		assert!(!view.inline_ai().unwrap().hunks.is_empty());
		view.push_inline_ai_chunk(ui, doc, "    let y = 2;\n    let z = 30;\n}\n```");
		view.finish_inline_ai(ui, doc);
	});
	frame(&mut app, 16.0);
	// Document must stay untouched during review while red/green inline diff
	// hunks display.
	assert_eq!(app.doc.borrow().text.to_string(), original);
	{
		let view = app.code.view(&app.ui).unwrap();
		let session = view.inline_ai().unwrap();
		assert_eq!(session.status, crate::InlineAiStatus::Review);
		assert_eq!(session.hunks.len(), 2);
		let painted = view.rows.frame.borrow();
		assert!(
			painted
				.rows
				.iter()
				.any(|r| r.ghost.is_none() && r.tint == crate::paint::TINT_DEL),
			"original deleted lines are tinted red"
		);
		assert!(
			painted.rows.iter().any(|r| {
				r.ghost.is_some()
					&& r.phantom_kind == crate::paint::PHANTOM_AI_ADD
					&& r.tint == crate::paint::TINT_ADD
					&& r.text == "    let x = 10;"
			}),
			"proposed inserted lines render as green phantom rows"
		);
	}
	// Accept hunk 0 (x = 10) and reject hunk 1 (keep z = 3).
	app.code.with(&mut app.ui, |ui, view, doc| {
		assert!(view.accept_inline_ai_hunk(ui, doc, 0).is_none(), "hunk 1 still pending");
		let tx = view
			.reject_inline_ai_hunk(ui, doc, 1)
			.expect("final hunk resolution commits accepted hunks as one Transaction");
		assert_eq!(tx.kind, stencil_textbuf::EditKind::Replace);
		assert!(!view.has_inline_ai());
	});
	assert_eq!(
		app.doc.borrow().text.to_string(),
		"fn a() {\n    let x = 10;\n    let y = 2;\n    let z = 3;\n}\n"
	);
	// One single undo step restores the entire original text.
	assert!(app.doc.borrow_mut().undo().is_some());
	assert_eq!(app.doc.borrow().text.to_string(), original);
}

#[test]
fn inline_ai_accept_all_followup_refinement_and_reject_all() {
	let original = "let v = 1;\n";
	let (mut app, _) = app(original, Layout::Block, 640.0, 240.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.open_inline_ai(ui, doc, "OpenAI");
		let _ = view.submit_inline_ai(ui, doc, "bump to 2");
		view.push_inline_ai_chunk(ui, doc, "let v = 2;\n");
		view.finish_inline_ai(ui, doc);
		// Follow-up refinement preserves prior turn in history.
		let followup = view
			.submit_inline_ai(ui, doc, "actually make it 3 and const")
			.expect("follow-up submits");
		assert_eq!(followup.history, vec![(String::from("bump to 2"), String::from("let v = 2;\n"))]);
		view.push_inline_ai_chunk(ui, doc, "const V: i32 = 3;\n");
		view.finish_inline_ai(ui, doc);
		let tx = view
			.accept_all_inline_ai(ui, doc)
			.expect("accept all commits");
		assert_eq!(tx.kind, stencil_textbuf::EditKind::Replace);
	});
	assert_eq!(app.doc.borrow().text.to_string(), "const V: i32 = 3;\n");
	// Reject all leaves document untouched.
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.open_inline_ai(ui, doc, "OpenAI");
		let _ = view.submit_inline_ai(ui, doc, "delete");
		view.push_inline_ai_chunk(ui, doc, "");
		view.finish_inline_ai(ui, doc);
		view.reject_all_inline_ai(ui, doc);
		assert!(!view.has_inline_ai());
	});
	assert_eq!(app.doc.borrow().text.to_string(), "const V: i32 = 3;\n");
}

#[test]
fn inline_ai_streaming_leaves_the_lines_it_has_not_reached_pending() {
	let original = "fn a() {\n    x();\n}\nfn b() {\n    y();\n}\n";
	let (mut app, _) = app(original, Layout::Block, 640.0, 320.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.set_selections(ui, doc, Selections::single(Selection::new(0, doc.text.len())));
		view.open_inline_ai(ui, doc, "Carly (@smol)");
		view.submit_inline_ai(ui, doc, "rename x").expect("submits");
		// The `}` closes `fn a`, not the file's last function; the unfinished
		// line is still retyping `fn b() {`.
		view.push_inline_ai_chunk(ui, doc, "fn a() {\n    x2();\n}\nfn b");
		let session = view.inline_ai().unwrap();
		assert_eq!(session.reached, 3);
		assert_eq!(session.hunks.len(), 1);
		assert_eq!(session.hunks[0].old_lines, 1..2);
	});
	frame(&mut app, 16.0);
	{
		let view = app.code.view(&app.ui).unwrap();
		let painted = view.rows.frame.borrow();
		let line = |l: usize| {
			painted
				.rows
				.iter()
				.find(|r| r.ghost.is_none() && r.line == l)
				.expect("the line shows")
		};
		for l in 3..6 {
			assert!(line(l).fade && line(l).tint == 0, "line {l} is pending, not deleted");
		}
		assert!(!line(0).fade && !line(2).fade);
		assert_eq!(line(1).tint, crate::paint::TINT_DEL);
		assert!(
			painted.rows.iter().any(|r| {
				r.ghost.is_some() && r.line == 0 && r.phantom_kind == crate::paint::PHANTOM_ROOM
			}),
			"the prompt block takes rows of room above the range"
		);
	}
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.push_inline_ai_chunk(ui, doc, "() {\n    y();\n}\n");
		view.finish_inline_ai(ui, doc);
		let session = view.inline_ai().unwrap();
		assert_eq!(session.reached, 6);
		assert_eq!(session.hunks.len(), 1, "only `x` changed");
	});
}

#[test]
fn inline_ai_stop_keeps_the_answer_so_far_and_the_lines_it_had_not_reached() {
	let original = "a\nb\nc\nd\n";
	let (mut app, _) = app(original, Layout::Block, 640.0, 240.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.set_selections(ui, doc, Selections::single(Selection::new(0, doc.text.len())));
		view.open_inline_ai(ui, doc, "OpenAI");
		view
			.submit_inline_ai(ui, doc, "capitalize b")
			.expect("submits");
		view.push_inline_ai_chunk(ui, doc, "a\nB\nc\n");
		view.stop_inline_ai(ui, doc);
		assert_eq!(view.inline_ai().unwrap().status, crate::InlineAiStatus::Review);
		view.accept_all_inline_ai(ui, doc).expect("accepts");
	});
	assert_eq!(app.doc.borrow().text.to_string(), "a\nB\nc\nd\n");
}

#[test]
fn vim_mode_updates_caret_shape_facts_and_edits() {
	use stencil_kit::caret::CaretShape;
	use stencil_ui::{Key, KeyPress, Modifiers};

	let (mut app, _) = app("alpha beta\ngamma delta\n", Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.focus(ui);
		view.set_vim_mode(ui, true);
		assert_eq!(view.effective_cursor_shape(), Some(CaretShape::Block));
		assert_eq!(view.rows.frame.borrow().shape, Some(CaretShape::Block));
		let f = view.facts(doc);
		assert_eq!(f.vim.as_ref().map(|v| v.mode), Some(crate::VimMode::Normal));
		assert!(view.summary().starts_with("NORMAL"));
	});

	// Send `dw` in Normal mode through Vim keydown handler.
	let press = |c: char| KeyPress::new(Key::Char(c), Modifiers::default());
	assert!(crate::vim::handle_keydown(&mut app.ui, app.code.root(), &press('d')));
	{
		let view = app.code.view(&app.ui).expect("view");
		assert_eq!(view.effective_cursor_shape(), Some(CaretShape::Underline));
		assert_eq!(view.vim_status().unwrap().pending, "d");
	}
	assert!(crate::vim::handle_keydown(&mut app.ui, app.code.root(), &press('w')));
	{
		let doc = app.doc.borrow();
		assert_eq!(doc.text.text(0..doc.text.len()), "beta\ngamma delta\n");
	}

	// Enter Insert mode (`i`) -> Bar caret; Escape -> Block caret.
	assert!(crate::vim::handle_keydown(&mut app.ui, app.code.root(), &press('i')));
	assert_eq!(app.code.view(&app.ui).unwrap().effective_cursor_shape(), Some(CaretShape::Bar));
	let esc = KeyPress::new(Key::Escape, Modifiers::default());
	assert!(crate::vim::handle_keydown(&mut app.ui, app.code.root(), &esc));
	assert_eq!(app.code.view(&app.ui).unwrap().effective_cursor_shape(), Some(CaretShape::Block));
}

fn vim_editor(text: &str, config: &str) -> App {
	let (mut app, _) = app(text, Layout::Block, 480.0, 200.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, _| {
		view.focus(ui);
		view.set_vim_mode(ui, true);
		view.set_vimrc(ui, Some(Arc::new(crate::Vimrc::parse(config))));
	});
	app
}

/// The window only commits text for keys the view didn't take.
fn vim_keys(app: &mut App, keys: &str) {
	use stencil_ui::{Key, Modifiers};

	for c in keys.chars() {
		let key = match c {
			' ' => Key::Space,
			'\x1b' => Key::Escape,
			_ => Key::Char(c.to_ascii_lowercase()),
		};
		if !app.ui.handle_input(InputEvent::KeyDown {
			key,
			mods: Modifiers { shift: c.is_ascii_uppercase(), ..Default::default() },
			repeat: false,
			physical: Default::default(),
		}) && !c.is_control()
		{
			app.ui.handle_input(InputEvent::Text(c.to_string()));
		}
	}
}

#[test]
fn vimrc_insert_mapping_releases_unmatched_keys_and_preserves_pastes() {
	let mut app = vim_editor("end", "inoremap jk <Esc>");
	vim_keys(&mut app, "ijxj");
	assert_eq!(app.doc.borrow().text.to_string(), "jxend");
	frame(&mut app, 1_100.0);
	app.ui.run_callbacks();
	assert_eq!(app.doc.borrow().text.to_string(), "jxjend");
	vim_keys(&mut app, "j");
	app.ui.handle_input(InputEvent::Paste("jk".into()));
	assert_eq!(app.doc.borrow().text.to_string(), "jxjjjkend");
	vim_keys(&mut app, "jjk");
	frame(&mut app, 2_300.0);
	app.ui.run_callbacks();
	assert_eq!(app.doc.borrow().text.to_string(), "jxjjjkjend");
	assert_eq!(app.code.view(&app.ui).unwrap().vim_status().unwrap().mode, crate::VimMode::Normal);
}

#[test]
fn vimrc_mode_specific_mappings_are_nonrecursive_and_respect_literal_arguments() {
	let mut app = vim_editor(
		"  abcd",
		r#"
let mapleader = " "
nnoremap x l
nnoremap l iZ<Esc>
vnoremap H ^
xnoremap <Leader>d "_d
set clipboard=unnamedplus
"#,
	);
	vim_keys(&mut app, "xx");
	assert_eq!(app.code.view(&app.ui).unwrap().primary_head(), 2);
	vim_keys(&mut app, "rx");
	assert_eq!(app.doc.borrow().text.to_string(), "  xbcd");
	vim_keys(&mut app, "$vH d");
	assert_eq!(app.doc.borrow().text.to_string(), "  ");
	assert!(
		!requests(&mut app)
			.iter()
			.any(|r| matches!(r, HostRequest::Clipboard { .. }))
	);
	vim_keys(&mut app, "0l");
	assert_eq!(app.doc.borrow().text.to_string(), "Z  ");
}

#[test]
fn vimrc_longest_match_wins_and_a_shorter_match_runs_on_timeout() {
	let mut app = vim_editor("abcd", "nnoremap m l\nnnoremap mm $");
	vim_keys(&mut app, "m");
	assert_eq!(app.code.view(&app.ui).unwrap().primary_head(), 0);
	frame(&mut app, 1_100.0);
	app.ui.run_callbacks();
	assert_eq!(app.code.view(&app.ui).unwrap().primary_head(), 1);
	vim_keys(&mut app, "mm");
	assert_eq!(app.code.view(&app.ui).unwrap().primary_head(), 3);
	vim_keys(&mut app, "0mh");
	assert_eq!(app.code.view(&app.ui).unwrap().primary_head(), 0);
}

#[test]
fn vimrc_mappings_survive_the_shift_press_before_a_capital() {
	use stencil_ui::{Code, Key, Modifiers};

	let mut app = vim_editor("abcd", "nnoremap mM $");
	vim_keys(&mut app, "m");
	app.ui.handle_input(InputEvent::KeyDown {
		key:      Key::Other(Code::ShiftLeft),
		mods:     Modifiers { shift: true, ..Default::default() },
		repeat:   false,
		physical: Default::default(),
	});
	vim_keys(&mut app, "M");
	assert_eq!(app.code.view(&app.ui).unwrap().primary_head(), 3);
}

#[test]
fn vimrc_a_mapped_zero_still_extends_a_count() {
	let mut app = vim_editor("  abcdefghijkl", "nnoremap 0 ^");
	vim_keys(&mut app, "10l");
	assert_eq!(app.code.view(&app.ui).unwrap().primary_head(), 10);
	vim_keys(&mut app, "0");
	assert_eq!(app.code.view(&app.ui).unwrap().primary_head(), 2);
}

/// Hold requests until the test chooses to answer them, if ever.
fn vim_clipboard(app: &mut App) -> Rc<RefCell<Vec<crate::vim::ClipboardRead>>> {
	let requests = Rc::new(RefCell::new(Vec::new()));
	let reads = Rc::clone(&requests);
	app.ui.provide(app.code.root(), crate::CodePolicy {
		clipboard_text: Some(Rc::new(move |_, read| reads.borrow_mut().push(read))),
		..Default::default()
	});
	requests
}

#[test]
fn vimrc_only_reads_on_put_and_resumes_the_rest_of_the_mapping() {
	let mut app = vim_editor("ab", "set clipboard=unnamedplus\nnnoremap z pA!<Esc>\nnnoremap A x");
	let reads = vim_clipboard(&mut app);
	vim_keys(&mut app, "lyyh");
	assert!(reads.borrow().is_empty());
	vim_keys(&mut app, "z");
	assert_eq!(reads.borrow().len(), 1);
	assert_eq!(app.doc.borrow().text.to_string(), "ab");
	crate::vim::clipboard_ready(&mut app.ui, reads.borrow()[0], Some("OTHER".into()));
	assert_eq!(app.doc.borrow().text.to_string(), "aOTHERb!");
	assert_eq!(app.code.view(&app.ui).unwrap().vim_status().unwrap().mode, crate::VimMode::Normal);
	vim_keys(&mut app, "0p");
	app.code
		.with_view(&mut app.ui, |ui, view| view.set_vimrc(ui, None));
	crate::vim::clipboard_ready(&mut app.ui, reads.borrow()[1], Some("STALE".into()));
	assert_eq!(app.doc.borrow().text.to_string(), "aOTHERb!");
	vim_keys(&mut app, "yyp");
	assert_eq!(reads.borrow().len(), 2);
	assert_eq!(app.doc.borrow().text.to_string(), "aOTHERb!\naOTHERb!");
}

#[test]
fn vimrc_typing_and_mappings_do_not_wait_for_a_clipboard_reply() {
	let mut app = vim_editor(
		"end",
		"set clipboard=unnamedplus\ninoremap jk <Esc>\nnnoremap z pA!<Esc>\nnnoremap zz $",
	);
	let reads = vim_clipboard(&mut app);
	vim_keys(&mut app, "piabc");
	assert_eq!(app.doc.borrow().text.to_string(), "abcend");
	assert_eq!(app.code.view(&app.ui).unwrap().vim_status().unwrap().mode, crate::VimMode::Insert);
	vim_keys(&mut app, "jk");
	assert_eq!(app.code.view(&app.ui).unwrap().vim_status().unwrap().mode, crate::VimMode::Normal);
	// `i` rules out `zz`, starting the shorter mapping's put in the same event.
	vim_keys(&mut app, "0ziXYZ");
	assert_eq!(reads.borrow().len(), 2);
	assert_eq!(app.doc.borrow().text.to_string(), "XYZabcend");
	crate::vim::clipboard_ready(&mut app.ui, reads.borrow()[1], Some("STALE".into()));
	assert_eq!(app.doc.borrow().text.to_string(), "XYZabcend");
}

#[test]
fn vimrc_escape_cancels_a_put_and_a_late_reply_cannot_take_a_newer_put() {
	let mut app = vim_editor("abc", "set clipboard=unnamedplus");
	let reads = vim_clipboard(&mut app);
	vim_keys(&mut app, "vlp\x1b");
	assert_eq!(app.code.view(&app.ui).unwrap().vim_status().unwrap().mode, crate::VimMode::Normal);
	assert_eq!(app.code.view(&app.ui).unwrap().primary_head(), 1);
	vim_keys(&mut app, "0p");
	assert_eq!(reads.borrow().len(), 2);
	crate::vim::clipboard_ready(&mut app.ui, reads.borrow()[0], Some("OLD".into()));
	assert_eq!(app.doc.borrow().text.to_string(), "abc");
	crate::vim::clipboard_ready(&mut app.ui, reads.borrow()[1], Some("NEW".into()));
	assert_eq!(app.doc.borrow().text.to_string(), "aNEWbc");
}

#[test]
fn vimrc_blur_interrupts_a_put_and_preserves_subsequent_typing_without_a_reply() {
	let mut app = vim_editor("end", "set clipboard=unnamedplus\ninoremap jk <Esc>");
	let reads = vim_clipboard(&mut app);
	vim_keys(&mut app, "p");
	app.ui.blur();
	app.ui.run_callbacks();
	app.code.focus(&mut app.ui);
	crate::vim::clipboard_ready(&mut app.ui, reads.borrow()[0], Some("STALE".into()));
	assert_eq!(app.doc.borrow().text.to_string(), "end");
	vim_keys(&mut app, "pitypej");
	app.ui.blur();
	app.ui.run_callbacks();
	assert_eq!(app.doc.borrow().text.to_string(), "typejend");
}

#[test]
fn vimrc_a_refused_edit_does_not_copy_but_a_read_only_yank_does() {
	let mut app = vim_editor("one\ntwo\n", "set clipboard=unnamedplus");
	app.doc.borrow_mut().meta.read_only = Some("locked".into());
	vim_keys(&mut app, "dd");
	assert_eq!(app.doc.borrow().text.to_string(), "one\ntwo\n");
	assert!(
		!requests(&mut app)
			.iter()
			.any(|r| matches!(r, HostRequest::Clipboard { .. }))
	);
	vim_keys(&mut app, "yy");
	assert!(
		requests(&mut app)
			.iter()
			.any(|r| { matches!(r, HostRequest::Clipboard { text, .. } if text == "one\n") })
	);
}

#[test]
fn a_pending_vim_block_surround_follows_edits_from_elsewhere() {
	use stencil_ui::{Key, KeyPress, Modifiers};

	let (mut app, _) = app("hello\nworld", Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.set_vim_mode(ui, true);
		view.set_caret(ui, doc, 0);
	});
	let press = |app: &mut App, c, mods| {
		assert!(crate::vim::handle_keydown(
			&mut app.ui,
			app.code.root(),
			&KeyPress::new(Key::Char(c), mods)
		));
	};
	// Ctrl is the shortcut key on PC keyboards and the other one on Apple's.
	let apple = stencil_ui::Keymap::HOST == stencil_ui::Keymap::Apple;
	press(&mut app, 'v', Modifiers { primary: !apple, secondary: apple, ..Default::default() });
	press(&mut app, 'j', Modifiers::default());
	press(&mut app, 's', Modifiers { shift: true, ..Default::default() });
	{
		let mut doc = app.doc.borrow_mut();
		let caret = Selections::caret(0);
		let changes = ChangeSet::insert(doc.text.len(), 0, "ab\n");
		doc.apply(&Transaction {
			after: caret.mapped(&changes),
			changes,
			before: caret,
			kind: EditKind::Other,
			at_ms: 0.0,
		});
	}
	press(&mut app, ')', Modifiers::default());
	assert_eq!(app.doc.borrow().text.to_string(), "ab\n(h)ello\n(w)orld");
}

#[test]
fn vim_shifted_insert_append_and_change_use_the_line_boundaries() {
	use stencil_ui::{Key, KeyPress, Modifiers};

	let text = "  alpha beta\nnext";
	for (key, head, expected) in [('i', 2, text), ('a', 12, text), ('c', 5, "  alp\nnext")] {
		let (mut app, _) = app(text, Layout::Block, 320.0, 200.0);
		frame(&mut app, 0.0);
		app.code.with(&mut app.ui, |ui, view, doc| {
			view.set_vim_mode(ui, true);
			view.set_caret(ui, doc, 5);
		});
		let press = KeyPress::new(Key::Char(key), Modifiers { shift: true, ..Default::default() });
		assert!(crate::vim::handle_keydown(&mut app.ui, app.code.root(), &press));
		let view = app.code.view(&app.ui).unwrap();
		assert_eq!(view.vim_status().unwrap().mode, crate::VimMode::Insert);
		assert_eq!(view.primary_head(), head);
		let doc = app.doc.borrow();
		assert_eq!(doc.text.text(0..doc.text.len()), expected);
	}
}

#[test]
fn completion_rejects_unsupported_transform_without_inserting_its_import() {
	let (mut app, _) = app("pr", Layout::Block, 320.0, 200.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		let tx = view.replace_completion(
			ui,
			doc,
			0..2,
			"${1/name/NAME/}",
			Some(&crate::SnippetEnv::default()),
			vec![(0..0, "use print;\n".into())],
		);
		assert!(tx.is_none());
		assert_eq!(doc.text.text(0..doc.text.len()), "pr");
		assert!(doc.undo().is_none());
	});
}

#[test]
fn completion_applies_import_and_snippet_as_one_undo_step() {
	let (mut app, _) = app("fn é() {\n  pr\n}\n", Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		let start = "fn é() {\n  ".len();
		let import = "use example::print;\n";
		view.set_selections(ui, doc, Selections::caret(start + 2));
		view
			.replace_completion(
				ui,
				doc,
				start..start + 2,
				"print(${1:é})$0",
				Some(&crate::SnippetEnv::default()),
				vec![(0..0, import.into())],
			)
			.expect("completion");
		assert_eq!(
			doc.text.text(0..doc.text.len()),
			"use example::print;\nfn é() {\n  print(é)\n}\n"
		);
		let stop = import.len() + start + "print(".len();
		assert_eq!(view.selections().primary().range(), stop..stop + "é".len());
		assert!(view.snippet_step(ui, doc, false));
		assert_eq!(view.primary_head(), stop + "é)".len());
		let undo = doc.undo().expect("undo");
		assert_eq!(doc.text.text(0..doc.text.len()), "fn é() {\n  pr\n}\n");
		assert_eq!(undo.after.primary().head, start + 2);
	});
}

#[test]
fn adjacent_choice_mirrors_stay_separate_across_cycles() {
	let (mut app, _) = app("", Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	app.code.with(&mut app.ui, |ui, view, doc| {
		view
			.insert_snippet(ui, doc, "${1|a,bee,|}$1", &crate::SnippetEnv::default())
			.expect("snippet");
		for (expected, selections) in [("beebee", 2), ("", 1), ("aa", 2)] {
			view.snippet_cycle_choice(ui, doc).expect("choice");
			assert_eq!(doc.text.text(0..doc.text.len()), expected);
			assert_eq!(view.selections().len(), selections);
		}
		assert!(view.snippet_step(ui, doc, false));
		assert_eq!(view.primary_head(), 2);
		assert!(!view.snippet_active());
	});
}

#[test]
fn snippet_session_mirrors_edits_and_steps_tabstops() {
	let (mut app, _) = app("", Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	let env = crate::SnippetEnv::default();
	app.code.with(&mut app.ui, |ui, view, doc| {
		let tx = view
			.insert_snippet(ui, doc, "<${1:div}>$2</$1>$0", &env)
			.expect("snippet tx");
		assert!(!tx.changes.is_empty());
		assert!(view.snippet_active());
		assert_eq!(doc.text.text(0..doc.text.len()), "<div></div>");
		// Both mirrored `$1` stops are selected simultaneously.
		assert_eq!(view.selections().len(), 2);

		// Typing replaces both mirrored occurrences at once.
		let ins = view.insert_text(ui, doc, "span").expect("mirror insert");
		assert!(!ins.changes.is_empty());
		assert_eq!(doc.text.text(0..doc.text.len()), "<span></span>");

		// Tab advances to `$2` inside the tags, then Tab again reaches `$0` and
		// exits snippet mode.
		assert!(view.snippet_step(ui, doc, false));
		assert!(view.snippet_active());
		assert_eq!(view.selections().primary().head, 6);
		assert!(view.snippet_step(ui, doc, false));
		assert!(!view.snippet_active());
		assert_eq!(view.selections().primary().head, 13);
	});
}

#[test]
fn an_unnamed_script_highlights_as_its_interpreter_line_names_but_a_named_file_keeps_its_type() {
	let waker = Wake::new(|| {});
	let open = |path: &str, text: &str| {
		let size = text.len() as u64;
		let meta = FileMeta::new(path, Kind::Code, size, encoding::Meta::default(), false);
		let mut doc = Document::new(Rope::from(text), meta, &waker);
		doc.detect_interpreter();
		doc
	};
	let script = open("bin/deploy", "#!/usr/bin/env bash\necho hi\n");
	assert_eq!(script.meta.language.as_deref(), Some("bash"));
	assert_eq!(script.ast_lang(), Some(stencil_ast::Lang::Bash));
	let notes = open("notes.txt", "#!/bin/sh\necho hi\n");
	assert_eq!(notes.meta.language, None);
}

#[test]
fn semantic_tokens_color_over_the_grammar_and_follow_edits() {
	use stencil_highlight::Token;

	use crate::paint::token_ink;

	let (mut app, _) = app("let x: Foo = bar.baz();\n", Layout::Block, 320.0, 200.0);
	frame(&mut app, 0.0);
	let spans = |app: &App| {
		app.code.view(&app.ui).unwrap().rows.frame.borrow().rows[0]
			.spans
			.to_vec()
	};
	app.code.with(&mut app.ui, |ui, view, doc| {
		view.set_semantic_tokens(ui, doc, vec![(Token::Type, 7..10), (Token::Function, 17..20)]);
	});
	frame(&mut app, 16.0);
	assert_eq!(spans(&app), [(token_ink(Token::Type), 7, 10), (token_ink(Token::Function), 17, 20)]);
	// Typing before `Foo` shifts both; typing inside `baz` drops it until
	// the server answers again.
	app.code.with(&mut app.ui, |ui, view, doc| {
		doc.apply_remote(&ChangeSet::insert(doc.text.len(), 7, "&"));
		doc.apply_remote(&ChangeSet::insert(doc.text.len(), 19, "_"));
		view.show(ui, doc);
	});
	frame(&mut app, 32.0);
	assert_eq!(spans(&app), [(token_ink(Token::Type), 8, 11)]);
}
