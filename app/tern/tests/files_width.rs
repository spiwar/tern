//! Files pane layout and scrolling in a headless window.

use stencil_harness::{Session, Viewport};
use tern::{
	filetree::FilesTab,
	settings::FilesSide,
	view::{Tern, commands::focus_dir, explorer, files as pane, quicklook},
};

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"));
}

/// A fresh window `name`, `width` px wide (device scale 1), with the Files
/// pane open on a small tree of its own.
///
/// The pane is pinned to the tree (`files root`) rather than following the
/// block's shell into it (`files fixture`), which waits for the shell to
/// report its directory: a login shell without Tern's integration (macOS's
/// bash 3.2, CI's runners' login shell) never does.
fn files(name: &str, width: f32) -> Session<Tern> {
	let mut session = window(name, width);
	// The session's own scratch directory: no other session sees it.
	let tree = tern::session::scratch_dir().join(name);
	for rel in ["src/main.rs", "docs/guide.md", "Cargo.toml", "README.md"] {
		let path = tree.join(rel);
		std::fs::create_dir_all(path.parent().expect("a folder")).expect("the tree's folders");
		std::fs::write(path, "").expect("the tree's files");
	}
	for line in ["ready", &format!("files root {}", tree.display()), "files wait"] {
		run(&mut session, line);
	}
	session
}

/// Opens an isolated headless window before choosing the Files pane's root.
fn window(name: &str, width: f32) -> Session<Tern> {
	let args = vec![String::from("--dir"), std::env::temp_dir().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width, height: 700.0, scale: 1.0 };
	session
		.open(name, std::env::temp_dir().join(format!("stencil-{name}")), viewport, false, "")
		.expect("tern boots");
	session
}

/// Whether the pane floats over the stage (`html.ft-over`).
fn floats(session: &mut Session<Tern>) -> bool {
	let ui = &session.app().ui;
	ui.has_class(ui.root(), "ft-over")
}

#[test]
fn virtual_rows_keep_each_icon_and_name_on_one_line() {
	let mut session = files("files-row-layout", 1280.0);
	let ui = &session.app().ui;
	let rows = ui.query_all(".ft-body .ft-row").unwrap();
	let [first, second, ..] = rows.as_slice() else {
		panic!("expected multiple file rows")
	};
	let row = ui.rect_now(*first).raw();
	let next = ui.rect_now(*second).raw();
	let part = |selector| {
		ui.rect_now(ui.query_all_in(*first, selector).unwrap()[0])
			.raw()
	};
	let icon = part(".ft-ic");
	let name = part(".lbl");
	assert!(row.h > 0.0 && row.bottom() <= next.y, "{row:?} overlaps {next:?}");
	assert!(icon.w > 0.0 && icon.right() <= name.x && name.w > 0.0, "{icon:?}, {name:?}");
	assert!(name.y <= icon.center().y && icon.center().y <= name.bottom(), "{icon:?}, {name:?}");
}

#[test]
fn default_files_block_view_applies_only_to_new_blocks() {
	let fixture = "files-block-default-view";
	let mut session = files(fixture, 1440.0);
	let open = format!("explorer open {:?}", tern::session::scratch_dir().join(fixture));
	let rows = |app: &Tern| {
		app.ui
			.query_all(".ft-body .ft-row")
			.unwrap()
			.into_iter()
			.map(|row| app.ui.text_content(row))
			.collect::<Vec<_>>()
	};
	let sidebar = rows(session.app());
	assert!(!sidebar.is_empty());

	run(&mut session, &open);
	let original = session.app().session.focus_id().unwrap();
	assert_eq!(explorer::read(session.app(), original)["mode"], "grid");

	for (index, mode) in [(2, "list"), (3, "columns"), (4, "gallery"), (1, "grid")] {
		run(&mut session, "prefs files");
		run(&mut session, "wait 500");
		run(
			&mut session,
			&format!(
				r#"click "[aria-label='Default Files block view'] [role=radio]:nth-child({index})""#,
			),
		);
		run(&mut session, "prefs close");
		run(&mut session, &open);
		let id = session.app().session.focus_id().unwrap();
		assert_ne!(original, id);
		assert_eq!(explorer::read(session.app(), id)["mode"], mode);
		assert_eq!(explorer::read(session.app(), original)["mode"], "grid");
		assert_eq!(rows(session.app()), sidebar);
	}
}

#[test]
fn wrapped_ignore_comments_stay_above_their_rules_in_the_files_preview() {
	let dir = tempfile::tempdir().expect("a folder");
	std::fs::write(
		dir.path().join(".prettierignore"),
		concat!(
			"# Ensure Prettier is not automatically run by editors on unwanted files\n*.*\n\n",
			"# Build\nbuild/\n\n",
			"# prettierConfigurationForAllGeneratedDocumentationAndExamplesInThisRepository\n",
			"vendor/\n",
		),
	)
	.expect("an ignore file");
	let mut session = window("files-preview-ignore", 1280.0);
	for line in [
		"ready",
		&format!("files root {:?}", dir.path()),
		"files wait",
		r#"hover ".ft-row[data-name='.prettierignore']""#,
		"wait 700",
		r#"expect-node ".tn-ql .ed-dr-sec""#,
	] {
		run(&mut session, line);
	}

	let ui = &session.app().ui;
	let rects = |selector| {
		ui.query_all(selector)
			.unwrap()
			.into_iter()
			.map(|node| ui.rect_now(node).raw())
			.collect::<Vec<_>>()
	};
	let sections = rects(".tn-ql .ed-dr-sec");
	let titles = rects(".tn-ql .ed-dr-sec > .t");
	let rows = rects(".tn-ql .ed-dr-row");
	let [sentence, short, unbroken] = titles[..] else {
		panic!("expected all three comment titles");
	};
	assert!(short.h > 0.0 && sentence.h > short.h && unbroken.h > short.h);
	assert_eq!(sections.len(), titles.len());
	assert_eq!(rows.len(), titles.len());
	for ((title, section), row) in titles.into_iter().zip(sections).zip(rows) {
		assert!(title.y >= section.y && title.right() <= section.right(), "{title:?} in {section:?}");
		assert!(title.bottom() <= row.y, "{title:?} overlaps {row:?}");
	}
}

#[test]
fn ignore_matches_stack_below_the_rules_on_narrow_screens() {
	use std::fmt::Write as _;

	let dir = tempfile::tempdir().expect("a folder");
	let path = dir.path().join(".prettierignore");
	let mut text = String::from(
		"# Ensure Prettier is not automatically run by editors on unwanted files\n*.*\n",
	);
	for n in 0..40 {
		writeln!(text, "build-{n}/").unwrap();
	}
	std::fs::write(&path, text).expect("an ignore file");

	let mut session = window("files-rules-compact", 1280.0);
	for line in ["ready", &format!("file open {path:?} tab"), "file wait"] {
		run(&mut session, line);
	}
	let rects = |session: &mut Session<Tern>| {
		let ui = &session.app().ui;
		[".ed-dr-main", ".ed-dr-side", ".ed-dr-row.on"]
			.map(|selector| ui.rect_now(ui.query_all(selector).unwrap()[0]).raw())
	};
	let [rules, matches, _] = rects(&mut session);
	assert!(rules.right() <= matches.x && rules.y == matches.y);

	for line in ["size 390 844", "phone"] {
		run(&mut session, line);
	}
	let [rules, matches, _] = rects(&mut session);
	assert!(rules.x == matches.x && rules.w == matches.w && rules.bottom() <= matches.y);
	assert!(matches.h > 0.0);

	run(&mut session, "click .ed-dr-row.on");
	run(&mut session, "key End");
	let [rules, _, selected] = rects(&mut session);
	assert!(rules.y <= selected.y && selected.bottom() <= rules.bottom());
	let ui = &session.app().ui;
	let heading = ui.query_all(".ed-dr-h .big").unwrap()[0];
	assert_eq!(ui.text_content(heading), "build-39/");
}

#[test]
fn scrolling_past_files_does_not_open_a_preview_for_each_row() {
	let mut session = files("files-scroll-preview", 1280.0);
	run(&mut session, "files model 10000");
	run(&mut session, "hover \".ft-row[data-name='file000_000006.rs']\"");
	run(&mut session, "wait 500");
	assert!(quicklook::row_card(session.app()).is_some(), "resting opens the preview");
	for _ in 0..4 {
		run(&mut session, "wheel 0 48");
		run(&mut session, "wait 30");
		assert!(quicklook::row_card(session.app()).is_none(), "the wheel dismissed the preview");
	}
	run(&mut session, "hover \".ft-row[data-name='file000_000017.rs']\"");
	run(&mut session, "wait 500");
	let (_, file) = quicklook::row_card(session.app()).expect("a new rest opens the new file");
	assert!(file.path.ends_with("file000_000017.rs"));
}

#[test]
fn switching_tabs_mid_drag_cancels_the_files_resize_for_both_tabs() {
	let mut session = files("files-switch-mid-drag", 1280.0);
	for line in ["files width 320", "tab new", "ready", "files width 440", "tab 1", "wait 600"] {
		run(&mut session, line);
	}
	let width = |session: &mut Session<Tern>| {
		let ui = &session.app().ui;
		ui.rect_now(ui.query_all(".ft.on").unwrap()[0]).raw().w
	};
	let ui = &session.app().ui;
	let handle = ui.query_all(".ft-grip").unwrap()[0];
	let grip = ui.rect_now(handle).raw().center();
	let (x, y) = (grip.x + 60.0, grip.y);
	run(&mut session, &format!("down {} {y}", grip.x));
	run(&mut session, &format!("move {x} {y}"));
	assert_eq!(width(&mut session), 380.0, "the grip moved before switching tabs");

	run(&mut session, "tab 2");
	assert_eq!(session.app().session.nav.active, 1, "switched tabs before releasing the grip");
	run(&mut session, &format!("up {x} {y}"));
	run(&mut session, "wait 600");
	assert_eq!(width(&mut session), 440.0, "release did not resize the destination tab");
	run(&mut session, "tab 1");
	run(&mut session, "wait 600");
	assert_eq!(width(&mut session), 320.0, "the original tab kept its saved width");
}

#[test]
fn widening_a_narrow_window_docks_the_pane() {
	let mut session = files("files-widen", 700.0);
	assert!(floats(&mut session), "a 700px window is narrow");
	run(&mut session, "size 1280 700");
	run(&mut session, "wait 50");
	assert!(!floats(&mut session), "a 1280px window has room for it beside the stage");
}

#[test]
fn narrowing_a_wide_window_floats_the_pane() {
	let mut session = files("files-narrow-down", 1280.0);
	assert!(!floats(&mut session));
	run(&mut session, "size 700 700");
	run(&mut session, "wait 50");
	assert!(floats(&mut session), "a 700px window is narrow");
}

#[test]
fn the_side_tabs_switcher_stands_beside_hide_and_leaves_the_name_room() {
	let mut session = window("files-side-room", 1280.0);
	for line in [
		"ready",
		"layout studio",
		"tabs vertical",
		"git open fixture",
		"files show",
		"files width 256",
	] {
		run(&mut session, line);
	}
	let mut at = Vec::new();
	for index in [2, 3, 1] {
		run(&mut session, &format!("click \".ft-fv:not(.out) .fv-b:nth-child({index})\""));
		run(&mut session, "wait 300");
		let ui = &session.app().ui;
		let rect = |selector: &str| ui.rect_now(ui.query_all(selector).unwrap()[0]).raw();
		let (views, hide) = (rect(".ft-fv"), rect(".ft-hide"));
		let gap = hide.x - (views.x + views.w);
		assert!((0.0..=8.0).contains(&gap), "view {index}: {gap}px before Hide");
		at.push(views.x);
		// The pointer is in the pane, so the Files tab shows its tools.
		if index == 1 {
			let more = rect(".ft-tools > .ft-rv:not(.ft-opt)");
			let room = more.x - rect(".ft-name").x;
			assert!(more.x + more.w <= views.x, "More stands before the views");
			assert!(room >= 56.0, "{room}px for the folder name");
		}
	}
	assert!(at.iter().all(|x| (x - at[0]).abs() < 0.5), "the views moved: {at:?}");
}

#[test]
fn the_focus_keys_enter_and_leave_the_pane_on_its_side() {
	for (word, side) in [("left", FilesSide::Left), ("right", FilesSide::Right)] {
		let mut session = files(&format!("files-focus-{word}"), 1280.0);
		run(&mut session, &format!("files side {word}"));
		run(&mut session, "wait 600");
		let app = session.app();
		focus_dir(app, side.dir().opposite());
		assert!(!pane::has_focus(app), "{word}: nothing to enter on the other side");
		focus_dir(app, side.dir());
		assert!(pane::has_focus(app), "{word}: into Files");
		focus_dir(app, side.dir().opposite());
		assert!(!pane::has_focus(app), "{word}: back to the block");
	}
}

#[test]
fn the_widget_bar_spans_the_blocks_beside_the_pane() {
	let mut session = files("files-widget-bar", 1280.0);
	run(&mut session, "layout tiles");
	run(&mut session, "widgets fixture");
	run(&mut session, "widgets set cwd spacer clock");
	for side in ["left", "right"] {
		run(&mut session, &format!("files side {side}"));
		run(&mut session, "wait 900");
		let ui = &session.app().ui;
		let rect = |selector: &str| ui.rect_now(ui.query_all(selector).unwrap()[0]).raw();
		let (stage, bar) = (rect(".tn-stage"), rect("#widgetbar"));
		assert!((bar.x - stage.x).abs() < 8.0, "{side}: {bar:?}, {stage:?}");
		assert!((bar.max().x - stage.max().x).abs() < 8.0, "{side}: {bar:?}, {stage:?}");
	}
}

#[test]
fn on_the_right_the_views_stand_in_the_panes_header() {
	let mut session = window("files-right-views", 1280.0);
	for line in [
		"ready",
		"layout tiles",
		"files side right",
		"git open fixture",
		"files show",
		"files width 320",
		"click \".ft-fv:not(.out) .fv-b:nth-child(2)\"",
	] {
		run(&mut session, line);
	}
	assert_eq!(session.app().session.files.tab, FilesTab::Changes);
	let ui = &session.app().ui;
	assert!(ui.query_all(".tb-fv:not(.out)").unwrap().is_empty(), "not in the title bar too");
}

#[test]
fn on_the_right_a_rows_preview_opens_over_the_stage() {
	let mut session = files("files-right-preview", 1280.0);
	run(&mut session, "files side right");
	run(&mut session, "wait 600");
	run(&mut session, "hover \".ft-row[data-name='readme.md']\"");
	run(&mut session, "wait 500");
	let (card, _) = quicklook::row_card(session.app()).expect("resting opens the preview");
	let ui = &session.app().ui;
	let rect = |selector: &str| ui.rect_now(ui.query_all(selector).unwrap()[0]).raw();
	let (stage, pane, card) = (rect(".tn-stage"), rect(".ft"), ui.rect_now(card).raw());
	assert!(stage.x <= card.x && card.max().x <= pane.x, "{stage:?}, {card:?}, {pane:?}");
}

#[test]
fn side_tabs_keep_the_files_view_when_the_switcher_moves_to_the_dropdown() {
	let mut session = window("files-side-views", 1280.0);
	for line in [
		"ready",
		"layout studio",
		"tabs vertical",
		"git open fixture",
		"files show",
		"files width 320",
	] {
		run(&mut session, line);
	}
	let ui = &session.app().ui;
	let buttons = ui.query_all(".ft-fv .fv-b").unwrap();
	let &[files, changes, refs] = buttons.as_slice() else {
		panic!("expected the three view buttons");
	};
	let [files, changes, refs] = [files, changes, refs].map(|n| ui.rect_now(n).raw().center());
	for (index, tab, point) in
		[(2, FilesTab::Changes, changes), (3, FilesTab::Refs, refs), (1, FilesTab::Files, files)]
	{
		run(&mut session, &format!("click {} {}", point.x, point.y));
		assert_eq!(session.app().session.files.tab, tab);
		let pressed = format!(".ft-fv:not(.out) .fv-b:nth-child({index})[aria-pressed=true]");
		assert_eq!(session.app().ui.query_all(&pressed).unwrap().len(), 1);
	}

	run(&mut session, "files width 180");
	run(&mut session, "click .ft-title");
	run(&mut session, "wait 400");
	run(&mut session, "click \".ft-views .ft-view:nth-child(2)\"");
	assert_eq!(session.app().session.files.tab, FilesTab::Changes);

	run(&mut session, "files width 320");
	let selected = ".ft-fv:not(.out) .fv-b:nth-child(2)[aria-pressed=true]";
	assert_eq!(session.app().ui.query_all(selected).unwrap().len(), 1);
	run(&mut session, &format!("click \"{selected}\""));
	assert!(!tern::view::files::is_open(session.app()), "clicking the active view hides Files");
	run(&mut session, "files show");

	let app = session.app();
	app.session.settings.file_tree.view_tabs = false;
	app.render();
	run(&mut session, "wait 50");
	run(&mut session, "click .ft-title");
	run(&mut session, "wait 400");
	run(&mut session, "click \".ft-views .ft-view:nth-child(3)\"");
	assert_eq!(session.app().session.files.tab, FilesTab::Refs);
}
