//! Tab icon sizing and the modifier-held number hints that replace them.

use stencil_harness::{Session, Viewport};
use stencil_window::Json;
use tern::view::Tern;

/// How much of its face an icon's ink spans (`deck::FACE_INK`).
const FACE_INK: f32 = 0.78;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

/// A fresh window `name` at 1000×300 px (device scale 1).
fn boot(name: &str) -> Session<Tern> {
	let args = vec![String::from("--dir"), std::env::temp_dir().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 1000.0, height: 300.0, scale: 1.0 };
	session
		.open(name, std::env::temp_dir().join(format!("stencil-{name}")), viewport, false, "")
		.expect("tern boots");
	session
}

/// Checks the strip's one session icon against its face at interface size
/// `px`: its ink's longer side spans [`FACE_INK`] of the face's side, its
/// center on the face's.
fn assert_fits(session: &mut Session<Tern>, px: u16) {
	let ui = &mut session.app().ui;
	let faces = ui.query_all(".tt .tn-face.g").expect("a selector");
	let &[face] = faces.as_slice() else {
		panic!("at {px} px: one session icon in the strip, not {faces:?}");
	};
	let stencil_ui::gfx::Size { w, h } = ui.box_size(face);
	let ink = ui.glyph_ink(face).expect("the icon's ink");
	let share = ink.w.max(ink.h) / w.min(h);
	let off = [ink.x + (ink.w - w) / 2.0, ink.y + (ink.h - h) / 2.0];
	assert!((share - FACE_INK).abs() < 0.01, "at {px} px: the icon spans {share} of its face");
	assert!(
		off.iter().all(|d| d.abs() < 0.25),
		"at {px} px: the icon sits {off:?} px off its face's center"
	);
}

#[test]
fn a_session_icon_fits_its_face_at_every_interface_size() {
	let mut session = boot("tab-faces");
	for line in ["ready", "layout float", "ui-font-size 10", "feed goldens/fixtures/park-rust.txt"] {
		run(&mut session, line);
	}
	assert_fits(&mut session, 10);
	// The fed pane shows no prompt the size change could wait on.
	run(&mut session, "tab new");
	run(&mut session, "ui-font-size 18");
	assert_fits(&mut session, 18);
}

/// Side rows with an activity line and rows without one mix in a list: their
/// titles share an edge, and no icon makes its row taller than its text does.
#[test]
fn side_tab_icons_keep_row_heights_and_line_up_titles() {
	let mut session = boot("tab-side-icons");
	for line in [
		"ready",
		"tabs vertical",
		"tabs activity on",
		"feed goldens/fixtures/status-working.txt",
		"tab new",
		"ready",
		"wait 800",
	] {
		run(&mut session, line);
	}
	let ui = &mut session.app().ui;
	let mut row = |kind: &str| {
		let [bounds, title, tile] = ["", " .lbl", " .tn-dk-c"].map(|part| {
			let selector = format!("#sidebar .tn-vt .nav-row{kind}{part}");
			let nodes = ui.query_all(&selector).expect("a selector");
			let &[node] = nodes.as_slice() else {
				panic!("one {selector}, not {nodes:?}");
			};
			ui.rect(node).raw()
		});
		(bounds, title, tile)
	};
	let (two_line, two_title, two_tile) = row(".act-on");
	let (one_line, one_title, one_tile) = row(":not(.act-on)");
	assert_eq!([two_line.h, one_line.h], [44.0, 30.0], "the rows' heights");
	assert_eq!(two_title.x, one_title.x, "the titles' leading edges");
	assert!(two_tile.h > one_tile.h, "the taller row has the larger icon");
}

#[test]
fn holding_tab_numbers_keeps_tab_and_title_positions() {
	let mut session = boot("tab-numbers");
	for _ in 1..10 {
		run(&mut session, "tab new");
	}
	run(&mut session, "tab 1");

	let primary = if session.app().session.settings.keyboard().is_pc() {
		"Meta+Shift"
	} else {
		"Meta"
	};
	for (layout, rows, title, modifier) in [
		("layout tiles", ".tb-tabs > .tt", ".nm", "Alt"),
		("layout studio", ".tb-tabs > .tt", ".nm", primary),
		("layout rail", ".tb-tabs > .tt", ".nm", "Alt"),
		("tabs vertical", ".tn-vt .nav-row", ".lbl", primary),
	] {
		run(&mut session, layout);
		run(&mut session, "wait 800");
		let ui = &mut session.app().ui;
		let tabs = ui.query_all(rows).expect("tab selector");
		assert_eq!(tabs.len(), 10);
		let titles = ui
			.query_all(&format!("{rows} {title}"))
			.expect("title selector");
		let caps = ui
			.query_all(&format!("{rows} .tn-num"))
			.expect("number selector");
		assert_eq!(caps.len(), 9);
		let bounds = |ui: &mut stencil_ui::Document| {
			tabs
				.iter()
				.chain(&titles)
				.map(|&node| ui.rect(node).raw())
				.collect::<Vec<_>>()
		};
		let before = bounds(ui);

		run(&mut session, &format!("keydown {modifier}"));
		run(&mut session, "wait 600");
		let ui = &mut session.app().ui;
		assert!(ui.rect(caps[0]).raw().w > 0.0, "{layout}: the first number shows");
		assert_eq!(bounds(ui), before, "{layout}: holding {modifier} moved the tabs or titles");

		run(&mut session, &format!("keyup {modifier}"));
		let ui = &mut session.app().ui;
		assert_eq!(ui.rect(caps[0]).raw().w, 0.0, "{layout}: the number hides on release");
		assert_eq!(bounds(ui), before, "{layout}: releasing {modifier} moved the tabs or titles");
	}
}
