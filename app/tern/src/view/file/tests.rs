//! Tests of file blocks: opening, loading, editing, saving and closing through
//! a real file hub.

use std::{
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicUsize, Ordering},
	},
	thread,
	time::{Duration, Instant},
};

use stencil_code::{CodeAction, CodeView};
#[cfg(all(desktop, unix))]
use stencil_math::Vec2;
#[cfg(all(desktop, unix))]
use stencil_platform::{Event, ScrollPhase, SwipeDirection};
#[cfg(all(desktop, unix))]
use stencil_ui::{Key, Modifiers, Pointer, PointerButton};

use super::{
	paths::{file_url_text, fold_posix, linked_path, page_url},
	predict::{DEBOUNCE_MS, PredictError, PredictProvider, PredictRequest},
	*,
};
use crate::{
	daemon::client::Update,
	session::{Session, hosts::LOCAL},
	settings::Settings,
};

#[cfg(desktop)]
#[test]
fn dropping_a_path_query_cancels_its_outstanding_rpc() {
	let dir = tempfile::tempdir().unwrap();
	let root = dir.path();
	std::fs::write(root.join("Cargo.toml"), "").unwrap();
	let file = root.join("query.rs");
	std::fs::write(&file, "fn main() {}").unwrap();
	let hub = hub();
	let mut app = Tern::new(Session::new(Settings::default(), root.to_owned(), true));
	app.files.client.in_process(LOCAL, &hub);
	app.files
		.client
		.set_lsp_config(crate::files::tests::mock_lsp());
	let query = app.files.lsp_query(
		file.display().to_string(),
		"hover",
		serde_json::json!({"line":1,"col":1}),
	);
	let wait_for = |app: &mut Tern, marker: &str| {
		let deadline = Instant::now() + Duration::from_secs(5);
		while !root.join(marker).exists() {
			assert!(Instant::now() < deadline, "no {marker}");
			poll(app);
			thread::sleep(Duration::from_millis(2));
		}
	};
	wait_for(&mut app, "hovering");
	drop(query);
	wait_for(&mut app, "canceled");
}

#[test]
fn go_to_definition_lists_uses_only_at_the_definition() {
	use stencil_ui::{Key, KeyPress, Modifiers};

	use crate::view::commands::Command;

	let dir = tempfile::tempdir().unwrap();
	let hub = hub();
	let (mut app, block) = window_on_source(&hub, dir.path(), "symbol example.rs");

	let definition = TWICE.find("twice").unwrap();
	let recursive = TWICE.find("    twice").unwrap() + 4;
	let unused = TWICE.find("unused").unwrap();
	let head = |app: &Tern| code_head(app, block);
	let set_head = |app: &mut Tern, at| set_code_head(app, block, at);
	let click = |app: &mut Tern, byte| {
		let mods = Modifiers { primary: true, ..Modifiers::default() };
		assert!(lsp::on_cmd_click(app, block, byte, mods, None));
	};
	let list = |app: &Tern| app.ui.get_element_by_id("tn-lsp-list");
	let pick_first = |app: &mut Tern| {
		assert!(lsp::on_key(app, block, &KeyPress::new(Key::Enter, Modifiers::default())));
		assert!(list(app).is_none());
	};
	let check_uses = |app: &mut Tern| {
		until(app, "references", |app| list(app).is_some());
		pick_first(app);
		assert_eq!(head(app), recursive, "the first reference is the recursive call");
	};

	click(&mut app, recursive + 1);
	until(&mut app, "jump to declaration from the function body", |app| head(app) == definition);
	assert!(list(&app).is_none());

	click(&mut app, definition + 1);
	check_uses(&mut app);

	set_head(&mut app, definition + 2);
	lsp::run_command(&mut app, Command::LspGoToDefinition);
	check_uses(&mut app);

	set_head(&mut app, definition + 2);
	lsp::run_command(&mut app, Command::LspFindReferences);
	until(&mut app, "explicit references", |app| list(app).is_some());
	pick_first(&mut app);
	assert_eq!(head(&app), definition, "explicit Find References still includes the declaration");

	set_head(&mut app, definition + "twice".len());
	lsp::run_command(&mut app, Command::LspGoToDefinition);
	until(&mut app, "jump from the exclusive end of the definition range", |app| {
		head(app) == definition
	});
	assert!(list(&app).is_none());

	click(&mut app, unused + 1);
	let empty = stencil_i18n::tr!("files_carly.editor.no_references");
	until(&mut app, "no references for the unused symbol", |app| {
		let ui = &app.ui;
		ui.children(ui.body()).iter().any(|&node| {
			ui.has_class(node, "toast") && ui.text_content(node).ends_with(empty.as_ref())
		})
	});
	assert!(list(&app).is_none());
	assert_eq!(head(&app), unused + 1);
}

#[test]
fn a_definitions_uses_give_way_to_what_the_user_did_since() {
	use stencil_ui::{Key, KeyPress, Modifiers};

	use crate::view::commands::Command;

	let dir = tempfile::tempdir().unwrap();
	let hub = hub();
	let (mut app, block) = window_on_source(&hub, dir.path(), "symbol example.rs");
	let definition = TWICE.find("twice").unwrap();
	let unused = TWICE.find("unused").unwrap();
	let ask = |app: &mut Tern| {
		set_code_head(app, block, definition + 2);
		lsp::run_command(app, Command::LspGoToDefinition);
		until(app, "the uses asked for", lsp::awaits_uses);
	};
	let list = |app: &Tern| app.ui.get_element_by_id("tn-lsp-list");

	ask(&mut app);
	set_code_head(&mut app, block, unused);
	until(&mut app, "the late answer", |app| !lsp::awaits_uses(app));
	assert!(list(&app).is_none(), "uses of a symbol the caret left");
	assert_eq!(code_head(&app, block), unused);

	ask(&mut app);
	lsp::run_command(&mut app, Command::LspFindReferences);
	assert!(!lsp::awaits_uses(&app), "the newer request replaces the older one");
	until(&mut app, "explicit references", |app| list(app).is_some());
	assert!(lsp::on_key(&mut app, block, &KeyPress::new(Key::Enter, Modifiers::default())));
	assert_eq!(code_head(&app, block), definition, "the list includes the declaration");
}

/// The server answers with a plain `Location` over the whole function, which
/// its recursive call is inside of too.
#[test]
fn a_use_inside_its_definitions_range_goes_to_the_definition() {
	use crate::view::commands::Command;

	let dir = tempfile::tempdir().unwrap();
	let hub = hub();
	let (mut app, block) = window_on_source(&hub, dir.path(), "enclosing.rs");
	let definition = TWICE.find("twice").unwrap();
	let recursive = TWICE.find("    twice").unwrap() + 4;
	let list = |app: &Tern| app.ui.get_element_by_id("tn-lsp-list");

	set_code_head(&mut app, block, recursive + 1);
	lsp::run_command(&mut app, Command::LspGoToDefinition);
	until(&mut app, "jump from the recursive call", |app| code_head(app, block) == definition);
	assert!(list(&app).is_none());

	set_code_head(&mut app, block, definition + 1);
	lsp::run_command(&mut app, Command::LspGoToDefinition);
	until(&mut app, "uses from the name itself", |app| list(app).is_some());
}

#[test]
fn a_renamed_files_text_knows_its_new_path() {
	let dir = tempfile::tempdir().unwrap();
	let hub = hub();
	let (mut app, block) = window_on(&hub, dir.path());
	let old = file_in(dir.path(), "old.txt", "text\n");
	open(&mut app, Open::new(old.clone(), Where::Replace(block))).expect("a block");
	until(&mut app, "loaded text", |app| text(app, block).as_deref() == Some("text\n"));
	let new = FileRef::local(old.path.with_file_name("new.txt"));
	std::fs::rename(&old.path, &new.path).unwrap();
	app.files.client.moved(&old, &new);
	until(&mut app, "the new path", |app| {
		app.files.doc_of_block(block).is_some_and(|d| {
			d.file == new
				&& d
					.text
					.as_ref()
					.is_some_and(|t| Path::new(&t.borrow().meta.path) == new.path)
		})
	});
}

#[test]
fn markdown_images_resolve_against_the_file() {
	let tmp = tempfile::tempdir().expect("a temporary folder");
	let repo = tmp.path().join("repo");
	std::fs::create_dir_all(repo.join(".git")).expect("a repository");
	std::fs::create_dir_all(repo.join("docs")).expect("a folder in it");
	std::fs::create_dir_all(repo.join("img")).expect("an image folder");
	std::fs::write(repo.join("img/a.png"), b"png").expect("an image");
	let shot = tmp.path().join("shot.png");
	std::fs::write(&shot, b"png").expect("an image outside the repository");
	let readme = FileRef { host: LOCAL, path: repo.join("docs/README.md") };
	// `/`-rooted: the repository's, as GitHub reads it, when it is there.
	assert_eq!(asset_path(&readme, "/img/a.png"), repo.join("img/a.png"));
	// Else the file system's: an absolute path written in a repository.
	assert_eq!(asset_path(&readme, &shot.to_string_lossy()), shot);
	assert_eq!(asset_path(&readme, "b.png"), repo.join("docs/b.png"));
	assert_eq!(asset_path(&readme, "./pics/my%20b.png?raw=1"), repo.join("docs/pics/my b.png"));
	assert_eq!(asset_path(&readme, "../img/a.png#gh-dark-mode-only"), repo.join("img/a.png"));
	let url = format!("file://{}", shot.to_string_lossy().replace(' ', "%20"));
	assert_eq!(asset_path(&readme, &url), shot);
	let outside = FileRef { host: LOCAL, path: tmp.path().join("notes.md") };
	assert_eq!(asset_path(&outside, "/img/a.png"), PathBuf::from("/img/a.png"));
	assert_eq!(asset_path(&outside, "~/a.png"), crate::session::home_dir().join("a.png"));
	// A note's own images are its hub's to find, on whichever host.
	let note = FileRef::note(7, "0a1b");
	assert_eq!(asset_path(&note, "0a1b-1.png"), PathBuf::from("note:0a1b-1.png"));
	assert_eq!(asset_path(&note, "/shots/0a1b-1.png"), PathBuf::from("/shots/0a1b-1.png"));
	assert_eq!(asset_path(&readme, "0a1b-1.png"), repo.join("docs/0a1b-1.png"));
}

/// The images the window's Markdown views hold, in order.
fn md_images(app: &Tern) -> Vec<NodeId> {
	md_images_in(app, app.ui.body())
}

/// [`md_images`] under `root`.
fn md_images_in(app: &Tern, root: NodeId) -> Vec<NodeId> {
	fn collect(ui: &stencil_ui::Document, id: NodeId, out: &mut Vec<NodeId>) {
		if ui.has_class(id, "md-img") {
			out.push(id);
		}
		for &c in ui.children(id) {
			collect(ui, c, out);
		}
	}
	let mut found = Vec::new();
	collect(&app.ui, root, &mut found);
	found
}

/// [`md_images`]' alternative texts, and whether each is drawn, missing or
/// still loading.
fn images_shown(app: &Tern) -> Vec<(String, &'static str)> {
	md_images(app)
		.into_iter()
		.map(|el| {
			let alt = app
				.ui
				.attr(el, "aria-label")
				.and_then(|a| a.text())
				.map_or_default(|a| a.into_owned());
			let state = if app.ui.has_class(el, "framed") {
				"drawn"
			} else if app.ui.has_class(el, "missing") {
				"missing"
			} else {
				"loading"
			};
			(alt, state)
		})
		.collect()
}

/// A frame: the hub's answers, the views' ticks (asking for images, landing
/// decodes) and the callbacks they queue.
fn frame(app: &mut Tern) {
	poll(app);
	app.render();
	crate::view::stage::tick(app);
	app.ui.run_callbacks();
	app.drain_deferred();
	app.ui.update(0.0);
}

/// A rendered Markdown file draws its images from disk through the file
/// hub (relative, absolute, `file://`, `data:`), a wide one scaled to the
/// column keeping its ratio, and a missing one as a chip with its alt text.
#[test]
fn a_rendered_markdown_file_shows_its_images() {
	let dir = tempfile::tempdir().expect("tmp");
	let dir = dir.path().canonicalize().expect("canonical");
	let png = |w: u32, h: u32| {
		let mut bytes = Vec::new();
		let pixel = stencil_color::Rgba8::new(40, 120, 220, 255);
		let pixels = vec![pixel; (w * h) as usize];
		stencil_image::encode_png(w, h, &pixels, &mut bytes).expect("encodes");
		bytes
	};
	std::fs::create_dir_all(dir.join("img")).expect("a folder");
	std::fs::write(dir.join("img/red box.png"), png(40, 30)).expect("an image");
	std::fs::write(dir.join("wide.png"), png(4000, 400)).expect("a wide image");
	let abs = dir.join("abs.png");
	std::fs::write(&abs, png(20, 20)).expect("an image");
	let data = {
		use stencil_encoding::base64::{Engine as _, STANDARD};
		STANDARD.encode(png(8, 8))
	};
	let text = format!(
		"![relative](img/red%20box.png)\n\n![wide](./wide.png)\n\n![gone](nope.png)\n\n\
		 ![absolute]({abs})\n\n![url](file://{abs})\n\n![inline](data:image/png;base64,{data})\n\n\
		 <img src=\"img/red%20box.png\" alt=\"html\">\n",
		abs = abs.display(),
	);
	let hub = hub();
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.clone(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.files.client.in_process(LOCAL, &hub);
	app.files.linked.push((LOCAL, None));
	app.files.local = true;
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.render();
	let file = file_in(&dir, "doc.md", &text);
	open(&mut app, Open::new(file, Where::Default)).expect("a block");

	let want = [
		("relative", "drawn"),
		("wide", "drawn"),
		("gone", "missing"),
		("absolute", "drawn"),
		("url", "drawn"),
		("inline", "drawn"),
		("html", "drawn"),
	]
	.map(|(alt, state)| (alt.to_owned(), state));
	frames_until(&mut app, "the images landing", |app| images_shown(app) == want);

	let found = md_images(&app);
	let wide = app.ui.rect(found[1]).raw();
	let column = app
		.ui
		.parent(found[1])
		.map(|p| app.ui.rect(p).raw())
		.expect("its paragraph");
	assert!(wide.w > 0.0 && wide.w <= column.w, "fits the column: {wide:?} in {column:?}");
	assert!((wide.w / wide.h - 10.0).abs() < 0.2, "keeps its ratio: {wide:?}");
	let gone = found[2];
	let label: String = app
		.ui
		.children(gone)
		.iter()
		.filter(|&&c| app.ui.has_class(c, "md-img-alt"))
		.map(|&c| app.ui.text_content(c))
		.collect();
	assert_eq!(label, "gone", "a missing image shows its alt text");
}

#[test]
fn a_system_open_reveals_the_existing_file_without_replacing_another() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, first) = window_on(&hub, dir.path());
	let other = file_in(dir.path(), "two.txt", "two");
	open_files(&mut app, std::slice::from_ref(&other.path));
	let second = app.session.focus_id().expect("new tab");
	assert_ne!(first, second);
	let tabs = app.session.tabs.len();
	open_files(&mut app, &[dir.path().join("block.md")]);
	assert_eq!(app.session.focus_id(), Some(first));
	assert_eq!(app.session.tabs.len(), tabs);
	assert_eq!(app.session.blocks_showing(&other), [second]);
}

#[test]
fn cpu_profiles_open_as_profiles_and_source_opens_as_a_file() {
	let dir = tempfile::tempdir().expect("tmp");
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.path().to_path_buf(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.session.set_wake(stencil_thread::Wake::Noop);
	let path = dir.path().join("capture.CPUPROFILE");
	let file = FileRef::local(&path);
	let id = open(&mut app, Open::new(file.clone(), Where::Tab)).expect("profile");
	until(&mut app, "profile block", |app| app.session.pane(id).and_then(Pane::profile).is_some());
	assert_eq!(
		app.session
			.pane(id)
			.and_then(Pane::profile)
			.map(|b| &b.path),
		Some(&path)
	);
	let source = open_source(&mut app, Open::new(file, Where::Tab)).expect("source");
	assert!(app.session.pane(source).and_then(Pane::file).is_some());
	assert_ne!(source, id);
	assert!(
		associations()
			.file_types
			.iter()
			.any(|f| f.extensions.iter().any(|e| e == "cpuprofile"))
	);
}

#[test]
fn a_local_page_from_the_files_pane_opens_in_a_browser_block() {
	let dir = tempfile::tempdir().expect("tmp");
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.path().to_path_buf(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	// Opens resolve this machine's paths to canonical ones (macOS's
	// `/var` is `/private/var`).
	let path = dir.path().canonicalize().expect("dir").join("index.html");
	std::fs::write(&path, "<h1>hi</h1>").expect("write");
	let url = stencil_os::path::file_url(&path).expect("url");
	app.session.set_wake(stencil_thread::Wake::Noop);
	let file = FileRef::local(&path);
	let page = open_from(&mut app, Open::new(file.clone(), Where::Tab), plugins::Origin::Files)
		.block()
		.expect("page");
	until(&mut app, "browser block", |app| app.session.browser_showing(&url) == Some(page));
	assert_eq!(app.session.browser_showing(&url), Some(page));
	assert!(app.session.pane(page).and_then(Pane::file).is_none());
	// A line asks for the source.
	let mut source = Open::new(file, Where::Tab);
	source.line = Some(1.into());
	let source = open_from(&mut app, source, plugins::Origin::Files)
		.block()
		.expect("source");
	assert!(app.session.pane(source).and_then(Pane::file).is_some());
}

const HTML: &str = "<!doctype html>\n<h1>hi</h1>\n";

/// Opens `file` as the Files pane does.
fn open_row(app: &mut Tern, file: &FileRef, how: Where) -> u64 {
	open_from(app, Open::new(file.clone(), how), plugins::Origin::Files)
		.block()
		.expect("a block")
}

/// Polls until block `id` shows `file`'s page.
fn until_page(app: &mut Tern, id: u64, file: &FileRef) {
	until(app, "the page", |app| app.session.page_file(id).as_ref() == Some(file));
}

/// Polls until block `id` shows `text` in its editor.
fn until_text(app: &mut Tern, id: u64, want: &str) {
	until(app, "the text", |app| {
		app.files
			.doc_of_block(id)
			.is_some_and(|d| d.load == Load::Ready)
			&& text(app, id).as_deref() == Some(want)
	});
}

/// ⌘E on the focused block.
fn toggle_source(app: &mut Tern) {
	crate::view::commands::Command::ToggleSource.run(app);
	app.render();
}

/// A click glimpses an HTML file's page; opened to stay before the page came
/// or after, the glimpse is kept as that page, not as source (#731) and not a
/// second time.
#[test]
fn a_glimpsed_page_opened_to_stay_is_kept_as_the_page() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	for (name, settle, how) in [
		("quick.html", false, Where::Default),
		("slow.html", true, Where::Default),
		("tab.xhtml", true, Where::Tab),
	] {
		let file = file_in(dir.path(), name, HTML);
		let glimpse = open_row(&mut app, &file, Where::Glimpse);
		if settle {
			until_page(&mut app, glimpse, &file);
			assert!(app.session.is_glimpse(glimpse));
		}
		if how == Where::Tab {
			assert_eq!(open_row(&mut app, &file, Where::Glimpse), glimpse, "another look");
			assert_eq!(app.session.page_file(glimpse), Some(file.clone()), "leaves the page be");
		}
		let kept = open_row(&mut app, &file, how);
		assert_eq!(kept, glimpse, "{name}");
		until_page(&mut app, kept, &file);
		assert!(!app.session.is_glimpse(kept));
		assert_eq!(app.session.focus_id(), Some(kept));
	}
}

/// Source and Rendered swap the text and the page in one block, which stays
/// the glimpse, and a glimpse switched to its source is kept as that.
#[test]
fn a_page_and_its_source_take_each_others_place() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let file = file_in(dir.path(), "page.html", HTML);
	let id = open_row(&mut app, &file, Where::Glimpse);
	until_page(&mut app, id, &file);
	let blocks = app.session.panes.len();
	app.session.focus(id);
	for _ in 0..2 {
		toggle_source(&mut app);
		until_text(&mut app, id, HTML);
		toggle_source(&mut app);
		until_page(&mut app, id, &file);
	}
	assert!(app.session.is_glimpse(id));
	assert_eq!(app.session.panes.len(), blocks);

	show_source(&mut app, id);
	until_text(&mut app, id, HTML);
	assert_eq!(open_row(&mut app, &file, Where::Default), id);
	app.render();
	until_text(&mut app, id, HTML);
	assert!(!app.session.is_glimpse(id));
}

/// A block's other tabs stay when it is asked for its page's source.
#[test]
fn the_source_of_a_page_among_tabs_opens_beside_them() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let file = file_in(dir.path(), "page.html", HTML);
	let page = open_row(&mut app, &file, Where::Tab);
	until_page(&mut app, page, &file);
	assert!(app.session.open_web_tab(page, "https://example.com/", 0));
	app.session
		.edit_tabs(page, stencil_kit::browser::TabEdit::Select(0));
	let blocks = app.session.panes.len();
	show_source(&mut app, page);
	until(&mut app, "the source", |app| app.session.panes.len() > blocks);
	let source = app.session.focus_id().expect("focus");
	assert_ne!(source, page);
	until_text(&mut app, source, HTML);
	let tabs = app.session.pane(page).and_then(Pane::tabs);
	assert_eq!(tabs.map(stencil_kit::browser::Tabs::len), Some(2));
}

/// Rendered never takes the place of unsaved text: the page opens beside it,
/// once, and a glimpse stays as a block to show both.
#[test]
fn unsaved_source_stays_and_its_page_opens_beside() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let file = file_in(dir.path(), "page.html", HTML);
	let source = open_row(&mut app, &file, Where::Glimpse);
	until_page(&mut app, source, &file);
	show_source(&mut app, source);
	until_text(&mut app, source, HTML);
	let h = open_document(&mut app, source, &file, false);
	replace_document(&mut app, h, "<p>mine</p>\n");

	let mut pages = Vec::new();
	for _ in 0..2 {
		app.session.focus(source);
		toggle_source(&mut app);
		pages.push(app.session.focus_id().expect("focus"));
	}
	assert_ne!(pages[0], source);
	assert_eq!(pages[1], pages[0], "the page already open beside it");
	assert_eq!(app.session.page_file(pages[0]), Some(file.clone()));
	assert!(!app.session.is_glimpse(source));
	until_text(&mut app, source, "<p>mine</p>\n");
	assert!(loses_text(&app, source), "still unsaved, still this block's");
	assert_eq!(std::fs::read_to_string(&file.path).expect("the file"), HTML);
}

/// Unsaved text a restart kept for an HTML file shows in the editor, not under
/// the page on disk, and stays when the look goes on to another file, be it
/// before the hub answered.
#[test]
fn a_look_at_an_html_file_shows_the_text_restored_for_it() {
	let dir = tempfile::tempdir().expect("tmp");
	let (file, hub) = restored_in(dir.path(), "page.html", HTML);
	let other = file_in(dir.path(), "other.txt", "other\n");
	let typed = format!("typed {HTML}");
	let (mut app, _) = window_on(&hub, dir.path());
	for heard in [false, true] {
		let look = open_row(&mut app, &file, Where::Glimpse);
		app.render();
		if heard {
			until_text(&mut app, look, &typed);
		}
		let next = open_row(&mut app, &other, Where::Glimpse);
		until_text(&mut app, next, "other\n");
		assert_eq!(left_by(&app, &hub, &file), typed, "heard: {heard}");
	}
}

/// Two source blocks can come to share one unsaved text (Rendered beside it,
/// then Source there): the first to close goes quietly, the last one asks,
/// whichever knew of the changes.
#[test]
fn the_last_block_on_unsaved_source_asks_before_it_closes() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let file = file_in(dir.path(), "page.html", HTML);
	let first = open_row(&mut app, &file, Where::Beside);
	until_page(&mut app, first, &file);
	show_source(&mut app, first);
	until_text(&mut app, first, HTML);
	let h = open_document(&mut app, first, &file, false);
	replace_document(&mut app, h, "mine\n");
	close_document(&mut app, h);

	app.session.focus(first);
	toggle_source(&mut app);
	let twin = app.session.focus_id().expect("the page");
	assert_ne!(twin, first);
	until_page(&mut app, twin, &file);
	toggle_source(&mut app);
	until_text(&mut app, twin, "mine\n");

	assert!(close_pane(&mut app, first), "the text still shows in the other");
	app.render();
	assert!(!close_pane(&mut app, twin), "the last one asks");
	assert_eq!(app.system.dialogs().count(), 1);
	until_text(&mut app, twin, "mine\n");
}

/// A glimpsed page loads in the private store, its source and back and the
/// next page in the card too; kept, it goes to the store new pages start in,
/// where one opened to stay starts.
#[test]
fn a_glimpsed_page_is_private_until_it_is_kept() {
	use stencil_webview::WebProfile;

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	app.session.settings.browser_data = crate::settings::BrowserData::Profile(String::from("Work"));
	let work = app.session.new_page_profile(dir.path(), LOCAL);
	let store = |app: &Tern, id: u64| {
		let page = app.session.pane(id).and_then(Pane::page);
		page.map(|page| page.profile.clone())
	};
	let file = |name: &str| file_in(dir.path(), name, HTML);
	let (one, two) = (file("one.html"), file("two.html"));

	let look = open_row(&mut app, &one, Where::Glimpse);
	until_page(&mut app, look, &one);
	assert_eq!(store(&app, look), Some(WebProfile::Private));
	app.session.focus(look);
	toggle_source(&mut app);
	until_text(&mut app, look, HTML);
	toggle_source(&mut app);
	until_page(&mut app, look, &one);
	assert_eq!(store(&app, look), Some(WebProfile::Private), "back from its source");
	assert_eq!(open_row(&mut app, &two, Where::Glimpse), look);
	until_page(&mut app, look, &two);
	assert_eq!(store(&app, look), Some(WebProfile::Private), "the next look");
	assert_eq!(open_row(&mut app, &two, Where::Default), look);
	assert_eq!(store(&app, look), Some(work.clone()), "kept");

	// Kept as source, the page it goes back to is no look either.
	let look = open_row(&mut app, &one, Where::Glimpse);
	until_page(&mut app, look, &one);
	show_source(&mut app, look);
	until_text(&mut app, look, HTML);
	assert_eq!(open_row(&mut app, &one, Where::Default), look);
	app.session.focus(look);
	toggle_source(&mut app);
	until_page(&mut app, look, &one);
	assert_eq!(store(&app, look), Some(work.clone()), "kept as source");

	// The user's own pick stays, through the source too.
	let three = file("three.html");
	let look = open_row(&mut app, &three, Where::Glimpse);
	until_page(&mut app, look, &three);
	let mine = WebProfile::Named(String::from("mine"));
	crate::view::webdata::switch(&mut app, look, mine.clone());
	app.session.focus(look);
	toggle_source(&mut app);
	until_text(&mut app, look, HTML);
	toggle_source(&mut app);
	until_page(&mut app, look, &three);
	crate::view::glimpse::keep(&mut app, Where::Tab);
	assert_eq!(store(&app, look), Some(mine), "picked");

	// Opened to stay, or kept before its page came.
	let four = file("four.html");
	let direct = open_row(&mut app, &four, Where::Tab);
	until_page(&mut app, direct, &four);
	assert_eq!(store(&app, direct), Some(work.clone()));
	let five = file("five.html");
	let quick = open_row(&mut app, &five, Where::Glimpse);
	assert_eq!(open_row(&mut app, &five, Where::Default), quick);
	until_page(&mut app, quick, &five);
	assert_eq!(store(&app, quick), Some(work));
}

/// Save As moves the text to another file, not the page of the first.
#[test]
fn save_as_leaves_the_page_of_the_file_it_was() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let file = file_in(dir.path(), "page.html", HTML);
	let copy = file.path.with_file_name("copy.html");
	let (mut app, block) = window_on(&hub, dir.path());
	let (mut other, other_block) = window_on(&hub, dir.path());
	let page = open_row(&mut app, &file, Where::Beside);
	until_page(&mut app, page, &file);
	let there = open_row(&mut other, &file, Where::Beside);
	until_page(&mut other, there, &file);
	let theirs = open_document(&mut other, other_block, &file, false);
	until(&mut other, "the text", |app| loaded(app, theirs));

	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the text", |app| loaded(app, h));
	save_document(&mut app, h, Some(copy.clone()), None, false);
	until(&mut app, "the copy", |_| copy.exists());
	until(&mut other, "the other window to follow", |app| {
		app.files
			.doc_of_handle(theirs)
			.is_some_and(|d| d.file.path == copy)
	});
	assert_eq!(app.session.page_file(page), Some(file.clone()));
	assert_eq!(other.session.page_file(there), Some(file));
}

/// A page goes where its file, or a folder around it, is moved, so its source
/// is the same file's; the source of a deleted one opens no new file.
#[test]
fn a_page_follows_its_file_and_a_deleted_one_has_no_source() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	std::fs::create_dir(dir.path().join("old")).expect("a folder");
	let file = file_in(&dir.path().join("old"), "page.html", HTML);
	let id = open_row(&mut app, &file, Where::Beside);
	until_page(&mut app, id, &file);

	let root = file
		.path
		.parent()
		.and_then(Path::parent)
		.expect("the folder")
		.to_path_buf();
	let mut at = file;
	for (from, to) in [("old", "new"), ("new/page.html", "new/renamed.html")] {
		let (from, to) = (FileRef::local(root.join(from)), FileRef::local(root.join(to)));
		std::fs::rename(&from.path, &to.path).expect("moved");
		super::moved(&mut app, &from, &to);
		at = app.session.page_file(id).expect("still a page");
		assert!(at.path.starts_with(&to.path), "{} under {}", at.path.display(), to.path.display());
	}
	show_source(&mut app, id);
	until_text(&mut app, id, HTML);
	toggle_source(&mut app);
	until_page(&mut app, id, &at);

	std::fs::remove_file(&at.path).expect("deleted");
	removed(&mut app, &at);
	show_source(&mut app, id);
	until(&mut app, "the lookup", |app| !looking_up(app));
	assert_eq!(app.session.page_file(id), Some(at), "the page stays");
}

/// A page's zoom and website data store outlast a look at its source.
#[test]
fn a_page_comes_back_from_its_source_as_it_was() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let file = file_in(dir.path(), "page.html", HTML);
	let id = open_row(&mut app, &file, Where::Beside);
	until_page(&mut app, id, &file);
	let work = stencil_webview::WebProfile::Named(String::from("work"));
	let page = app
		.session
		.pane_mut(id)
		.and_then(Pane::page_mut)
		.expect("a page");
	(page.zoom, page.profile) = (1.5, work.clone());
	app.session.focus(id);
	toggle_source(&mut app);
	until_text(&mut app, id, HTML);
	toggle_source(&mut app);
	until_page(&mut app, id, &file);
	let page = app.session.pane(id).and_then(Pane::page).expect("a page");
	assert_eq!((page.zoom, &page.profile), (1.5, &work));
}

/// `tern open --wait` waits while its block goes between the file's text and
/// its page, until the block closes.
#[cfg(unix)]
#[test]
fn a_waited_on_file_may_show_as_its_page() {
	use crate::daemon::open::{self as cli, Listener, Place, Request, Target};

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let file = file_in(dir.path(), "page.html", HTML);
	let request = Request {
		files:            vec![Target {
			path: file.path.to_string_lossy().into_owned(),
			line: None,
			col:  None,
		}],
		place:            Place::Default,
		pane:             None,
		wait:             true,
		database:         None,
		crash:            None,
		transfer:         None,
		feedback:         None,
		review:           None,
		activation_token: None,
	};
	let listener = Listener::start(stencil_thread::Wake::Noop).expect("listener");
	let socket = listener.socket().to_path_buf();
	let command = stencil_thread::Builder::new("test-tern-open", stencil_thread::Qos::User)
		.spawn(move || cli::in_window(&socket, &request))
		.expect("spawn");
	let deadline = Instant::now() + Duration::from_secs(10);
	let incoming = loop {
		if let Some(incoming) = listener.take().into_iter().next() {
			break incoming;
		}
		assert!(Instant::now() < deadline, "the request reaches the window");
		thread::sleep(Duration::from_millis(5));
	};
	crate::view::open::answer(&mut app, LOCAL, incoming);
	let id = app.session.focus_id().expect("the block");
	until_page(&mut app, id, &file);
	toggle_source(&mut app);
	until_text(&mut app, id, HTML);
	toggle_source(&mut app);
	until_page(&mut app, id, &file);
	thread::sleep(Duration::from_millis(100));
	assert!(!command.is_finished(), "still waiting on the page");
	assert!(close_pane(&mut app, id));
	app.render();
	let opened = command.join().expect("the command").expect("an answer");
	assert_eq!((opened.blocks, opened.discarded), (vec![id], false));
}

#[test]
fn owning_hub_routes_the_contents_not_the_suffix_and_never_promotes_markup() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let file = file_in(
		dir.path(),
		"report.sqlite",
		r#"{"cells":[],"nbformat":4,"nbformat_minor":5,"metadata":{}}"#,
	);
	let nb = open(&mut app, Open::new(file, Where::Tab)).expect("block");
	until(&mut app, "renamed notebook", |app| {
		app.stage
			.registered::<crate::view::notebook::NotebookView>(nb)
			.is_some()
	});

	let database = dir.path().join("report.ipynb");
	stencil_db::sqlite::conn::Conn::new()
		.open(stencil_db::sqlite::conn::Target::Create(database.clone()), &Default::default())
		.expect("create database");
	let file = FileRef::local(database.canonicalize().expect("canonical"));
	let db = open(&mut app, Open::new(file.clone(), Where::Tab)).expect("block");
	until(&mut app, "renamed database", |app| {
		app.stage
			.registered::<crate::view::sqlite::SqliteView>(db)
			.is_some()
			&& app
				.session
				.pane(db)
				.and_then(Pane::sqlite)
				.is_some_and(|b| b.target.path() == Some(&file.path))
	});

	for (name, text) in [
		("plain.txt", "<html><title>not a page</title></html>"),
		("vector.html", "<svg xmlns=\"http://www.w3.org/2000/svg\"/>"),
	] {
		let file = file_in(dir.path(), name, text);
		let id = open_from(&mut app, Open::new(file, Where::Tab), plugins::Origin::Files)
			.block()
			.expect("block");
		until(&mut app, "markup stays in a file block", |app| {
			app.files
				.doc_of_block(id)
				.is_some_and(|d| d.load == Load::Ready)
		});
		assert!(app.session.pane(id).and_then(Pane::file).is_some());
		assert!(!toggles_page(&app, id), "{name} has no page to switch to");
	}
}

/// A file dropped on a document links relative to the document's folder
/// when they share more than the root.
#[test]
fn dropped_files_link_relative_to_the_document() {
	let dir = Path::new("/Users/me/notes");
	let link = |p: &str| relative_link(dir, Path::new(p));
	assert_eq!(link("/Users/me/notes/img/cat photo.png").as_deref(), Some("img/cat photo.png"));
	assert_eq!(link("/Users/me/Desktop/a.pdf").as_deref(), Some("../Desktop/a.pdf"));
	assert_eq!(link("/Users/you/a.pdf").as_deref(), Some("../../you/a.pdf"));
	assert_eq!(link("/tmp/a.png"), None, "only the root in common");
	assert_eq!(relative_link(dir, Path::new("rel/a.png")), None);
}

#[test]
fn the_browser_buffers_video_instead_of_opening_a_host_path() {
	let remote = LOCAL + 1;
	for (host, revision) in [(LOCAL, false), (LOCAL, true), (remote, false), (remote, true)] {
		assert_eq!(ReadFrom::of(host, revision, Kind::Video, true), ReadFrom::Memory);
		for kind in [Kind::Audio, Kind::External] {
			assert_eq!(ReadFrom::of(host, revision, kind, true), ReadFrom::Nowhere);
		}
	}
	assert_eq!(ReadFrom::of(LOCAL, false, Kind::Video, false), ReadFrom::Disk);
	assert_eq!(ReadFrom::of(LOCAL, true, Kind::Video, false), ReadFrom::Copy);
	assert_eq!(ReadFrom::of(remote, false, Kind::Video, false), ReadFrom::Copy);
}

/// A Windows client opens the drive path every way tools write it, not a
/// path on the current drive that does not exist.
#[test]
fn windows_file_urls_keep_their_drive() {
	let text = |url: &str| file_url_text(url, true, |_| true).map(|(path, ..)| path);
	let memo = "C:/Users/山田/メモ.txt";
	for url in [
		"file:///C:/Users/%E5%B1%B1%E7%94%B0/%E3%83%A1%E3%83%A2.txt",
		"file://host/C:/Users/山田/メモ.txt",
		"file://C:/Users/山田/メモ.txt",
	] {
		assert_eq!(text(url).as_deref(), Some(memo), "{url}");
	}
	let eza = r"file://C:\Users\山田\メモ.txt";
	assert_eq!(text(eza).as_deref(), Some(r"C:\Users\山田\メモ.txt"));
	assert_eq!(text(r"file://host/C:\x").as_deref(), Some(r"C:\x"));
	let at = file_url_text("file:///C:/a.rs#L3C9", true, |_| true);
	assert_eq!(at, Some((String::from("C:/a.rs"), Some(3.into()), Some(9))));
	// Elsewhere the first segment is the host.
	let unix = file_url_text("file://C:/x", false, |_| true);
	assert_eq!(unix.map(|(path, ..)| path).as_deref(), Some("/x"));
}

/// The links Lens writes for Windows paths (`file_url_of`) open those
/// paths: a drive path, and a UNC share on its server rather than
/// `\share\…` on the current drive, escapes and all.
#[test]
fn windows_file_urls_round_trip_from_lens() {
	// `me` is this machine; any other name is a server.
	let open = |url: &str| file_url_text(url, true, |server| server != "me");
	let path = |p: &str| {
		let url = stencil_os::path::file_url_of(p.as_bytes(), stencil_os::path::PathStyle::Windows)?;
		open(&url).map(|(path, ..)| path)
	};
	let memo = "C:/Users/山田/メモ #1.txt";
	assert_eq!(path(memo).as_deref(), Some(memo));
	let share = path("//server/share/山田/メモ.txt");
	assert_eq!(share.as_deref(), Some(r"\\server\share\山田\メモ.txt"));
	assert_eq!(path("//サーバ/共有/a.txt").as_deref(), Some(r"\\サーバ\共有\a.txt"));
	let at = open("file://server/share/a.rs#L3");
	assert_eq!(at, Some((String::from(r"\\server\share\a.rs"), Some(3.into()), None)));
	// This machine's own name, `localhost` or none: a path here.
	for url in ["file://me/Users/x", "file://localhost/Users/x", "file:///Users/x"] {
		assert_eq!(open(url).map(|(path, ..)| path).as_deref(), Some("/Users/x"), "{url}");
	}
	// A remote host's pane on a Windows client: the name is that host.
	let remote = file_url_text("file://box/home/me/x", true, |_| false);
	assert_eq!(remote.map(|(path, ..)| path).as_deref(), Some("/home/me/x"));
}

/// A remote document's `~` link is the remote home, not this machine's,
/// and a `..` above it stays for the host's hub to resolve.
#[test]
fn remote_document_links_keep_the_hosts_home() {
	let (host, dir) = (3, Path::new("/home/me/docs"));
	assert_eq!(linked_path(host, dir, "~/notes.md"), Path::new("~/notes.md"));
	assert_eq!(linked_path(host, dir, "~/../file"), Path::new("~/../file"));
	assert_eq!(linked_path(host, dir, "~/a/../../file"), Path::new("~/../file"));
	assert_eq!(linked_path(host, dir, "../a.md"), Path::new("/home/me/a.md"));
	assert_eq!(linked_path(host, dir, "/etc/hosts"), Path::new("/etc/hosts"));
	// On this machine `~` is its home.
	let home = crate::session::home_dir();
	assert_eq!(linked_path(LOCAL, dir, "~/notes.md"), home.join("notes.md"));
}

/// A remote Windows host's path stays whole on a Mac, whose rules call
/// it relative, rather than going under the pane's directory.
#[test]
fn remote_windows_paths_are_absolute_on_any_client() {
	let (host, dir) = (3, Path::new(r"C:\Users\me\proj"));
	let shot = r"C:\Users\me\.cache\tern\attachments\00ab\shot.png";
	assert_eq!(linked_path(host, dir, shot), Path::new(shot));
	// omp's and `file:` URLs' form of a drive path.
	assert_eq!(linked_path(host, dir, "/C:/Users/me/a.png"), Path::new("C:/Users/me/a.png"));
	let unc = r"\\server\share\a.md";
	assert_eq!(linked_path(host, Path::new("/home/me"), unc), Path::new(unc));
	let link = file_url("file:///C:/Users/me/a.rs#L3", host, dir);
	assert_eq!(link, Some((PathBuf::from("C:/Users/me/a.rs"), Some(3.into()), None)));
	let eza = file_url(r"file://C:\Users\me\a.rs", host, dir).map(|(path, ..)| path);
	assert_eq!(eza, Some(PathBuf::from(r"C:\Users\me\a.rs")));
}

/// A page's address follows the paths of the host it is on, whichever
/// machine asks; what its pages cannot load there has none.
#[test]
fn a_remote_pages_address_follows_its_hosts_paths() {
	let url = |path: &str| page_url(&FileRef { host: 3, path: PathBuf::from(path) });
	assert_eq!(url("/home/me/a b.html").as_deref(), Some("file:///home/me/a%20b.html"));
	assert_eq!(url(r"C:\Users\me\r #1.html").as_deref(), Some("file:///C:/Users/me/r%20%231.html"));
	assert_eq!(url("C:/Users/me/r.html").as_deref(), Some("file:///C:/Users/me/r.html"));
	assert_eq!(url(r"\\server\share\r.html"), None);
	assert_eq!(url("~/r.html"), None);
}

/// A window whose daemon attaches after its first frames (one boot
/// started, a stale one replaced) shows the daemon's notes, not empty
/// ones of its own in-process hub.
#[test]
fn a_daemon_attaching_after_the_first_frames_serves_its_notes() {
	let dir = tempfile::tempdir().expect("tmp");
	let socket = crate::daemon::private_socket(dir.path());
	// The daemon's notes: `<socket>.state` → `<socket>.buffers` →
	// `<socket>.notes`.
	let journals = socket.with_added_extension("buffers");
	let notes = crate::files::hub::notes_dir(&journals);
	std::fs::create_dir_all(&notes).expect("notes dir");
	let id = "0123456789abcdef0123456789abcdef";
	std::fs::write(notes.join(format!("{id}.md")), "kept by the daemon\n").expect("note");
	let served = socket.clone();
	stencil_thread::Builder::new("tern-test-daemon", stencil_thread::Qos::User)
		.spawn(move || crate::daemon::serve(&served))
		.expect("daemon thread");

	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.path().to_path_buf(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	let deadline = Instant::now() + Duration::from_secs(5);
	let (client, welcome) = loop {
		match Client::connect_to(&socket) {
			Ok(attached) => break attached,
			Err(error) => assert!(Instant::now() < deadline, "no daemon: {error}"),
		}
		thread::sleep(Duration::from_millis(5));
	};
	app.session.attach(client, welcome);
	app.session.set_wake(stencil_thread::Wake::Noop);
	let block = open(&mut app, Open::new(FileRef::note(LOCAL, id), Where::Default))
		.expect("the note's block");

	let deadline = Instant::now() + Duration::from_secs(10);
	let text = loop {
		poll(&mut app);
		app.render();
		let doc = app.files.doc_of_block(block);
		if let Some(text) = doc
			.filter(|d| d.load == Load::Ready)
			.and_then(|d| d.text.clone())
		{
			break text.borrow().text.to_string();
		}
		assert!(Instant::now() < deadline, "the note never loaded");
		thread::sleep(Duration::from_millis(10));
	};
	assert_eq!(text, "kept by the daemon\n");
}

/// A window whose daemon connection was replaced (Restart session
/// daemon, a reattach) opens files through the new one, though the old
/// connection's loss reaches the file link only after.
#[test]
fn files_open_through_a_replaced_daemon_connection() {
	let dir = tempfile::tempdir().expect("tmp");
	let socket = crate::daemon::private_socket(dir.path());
	let served = socket.clone();
	stencil_thread::Builder::new("tern-test-daemon", stencil_thread::Qos::User)
		.spawn(move || crate::daemon::serve(&served))
		.expect("daemon thread");
	let path = dir.path().join("CHANGELOG.md");
	std::fs::write(&path, "# Changelog\n").expect("file");
	let connect = || {
		let deadline = Instant::now() + Duration::from_secs(5);
		loop {
			match Client::connect_to(&socket) {
				Ok(attached) => break attached,
				Err(error) => assert!(Instant::now() < deadline, "no daemon: {error}"),
			}
			thread::sleep(Duration::from_millis(5));
		}
	};

	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.path().to_path_buf(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	let (old, welcome) = connect();
	app.session.attach(old.clone(), welcome);
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.render();
	// The new connection takes over and the old one closes; its loss is
	// queued for the file link (it hears before the session does).
	let (new, welcome) = connect();
	app.session.attach(new, welcome);
	let deadline = Instant::now() + Duration::from_secs(5);
	while !old.updates().contains(&Update::Lost) {
		assert!(Instant::now() < deadline, "the old connection never closed");
		thread::sleep(Duration::from_millis(5));
	}
	app.render();
	poll(&mut app);

	let block = open(&mut app, Open::new(FileRef::local(&path), Where::Default)).expect("the block");
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		poll(&mut app);
		app.render();
		match app.files.doc_of_block(block).map(|d| &d.load) {
			Some(Load::Ready) => break,
			Some(Load::Failed(failure)) => panic!("the file did not open: {failure:?}"),
			_ => assert!(Instant::now() < deadline, "the file never loaded"),
		}
		thread::sleep(Duration::from_millis(10));
	}
}

/// Every block on a file shows it the one way its content settled: a
/// second block on a binary `.obj` (a compiler's object file) shows
/// hex as the first does, not the 3D view the name suggests.
#[test]
fn a_block_opened_on_an_open_file_shows_its_settled_kind() {
	let dir = tempfile::tempdir().expect("tmp");
	let path = dir.path().join("main.obj");
	std::fs::write(&path, b"\x64\x86\x01\0\0\0\0\0\0\0\0\0\0\0\0\0.text\0\0\0").expect("file");
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.path().to_path_buf(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.render();
	let shown = |app: &Tern, id: u64| {
		app.session
			.pane(id)
			.and_then(Pane::file)
			.map(|b| (b.kind, b.mode))
	};
	let file = FileRef::local(&path);
	let first = open(&mut app, Open::new(file.clone(), Where::Default)).expect("the block");
	let deadline = Instant::now() + Duration::from_secs(10);
	while shown(&app, first) != Some((Kind::Hex, Mode::Hex)) {
		assert!(Instant::now() < deadline, "never settled: {:?}", shown(&app, first));
		poll(&mut app);
		app.render();
		thread::sleep(Duration::from_millis(10));
	}

	let second = open(&mut app, Open::new(file, Where::Beside)).expect("a second block");
	app.render();
	assert_ne!(second, first);
	assert_eq!(shown(&app, second), Some((Kind::Hex, Mode::Hex)));
}

#[test]
fn a_text_named_mesh_uses_the_model_renderer_unless_source_was_chosen() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let ply = "ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nproperty float \
	           y\nproperty float z\nend_header\n0 0 0\n";
	for (name, source) in [("model.txt", false), ("source.txt", true)] {
		let file = file_in(dir.path(), name, ply);
		let req = Open::new(file, Where::Beside);
		let id = if source {
			open_source(&mut app, req)
		} else {
			open(&mut app, req)
		}
		.expect("block");
		until(&mut app, "mesh detection", |app| {
			app.session
				.pane(id)
				.and_then(Pane::file)
				.is_some_and(|b| b.kind == Kind::Model)
		});
		let view = super::views::file_handle(&app, id)
			.and_then(|h| h.view(&app.ui))
			.expect("file view");
		assert_eq!(view.mode(), if source { Mode::Text } else { Mode::Model });
	}
}

/// An image without any NUL is still bytes, not the Markdown buffer its
/// name and a text decoder might suggest.
#[test]
fn a_text_named_image_reaches_the_file_blocks_image_renderer() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let file = file_in(dir.path(), "notes.md", "P3\n2 1\n255\n255 0 0 0 0 255\n");
	let id = open(&mut app, Open::new(file, Where::Beside)).expect("image block");
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		poll(&mut app);
		app.render();
		views::tick(&mut app, &[id], true);
		if let Some(view) = super::views::file_handle(&app, id).and_then(|h| h.view(&app.ui))
			&& view.mode() == Mode::Image
			&& view
				.image_facts(&app.ui)
				.is_some_and(|f| (f.width, f.height) == (2, 1))
		{
			break;
		}
		assert!(Instant::now() < deadline, "the image renderer did not receive the pixels");
		thread::sleep(Duration::from_millis(5));
	}
}

/// The mounted peek reads past the signature window only after inspecting
/// it: even a local movie name or a remote text name can hold a picture.
#[test]
fn a_peek_renders_the_inspected_image_on_its_own_host() {
	use stencil_ui::gfx::Rect;

	use crate::view::quicklook;

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	let remote = 7;
	app.files.client.in_process(remote, &hub);
	let row = Rect::new(20.0, 120.0, 200.0, 22.0);
	let side = Rect::new(0.0, 0.0, 240.0, 800.0);
	let mut pixels = b"P6\n128 64\n255\n".to_vec();
	pixels.resize(pixels.len() + 128 * 64 * 3, 0x7f);
	for (host, name) in [(LOCAL, "movie.mp4"), (remote, "report.md")] {
		let path = dir.path().join(name);
		std::fs::write(&path, &pixels).expect("picture");
		let file = FileRef { host, path };
		assert!(quicklook::open_row(&mut app, &file, row, side, false));
		let deadline = Instant::now() + Duration::from_secs(10);
		loop {
			poll(&mut app);
			quicklook::tick(&mut app, true);
			if let Some(view) = quicklook::editor(&app).and_then(|h| h.view(&app.ui))
				&& view.mode() == Mode::Image
				&& view
					.image_facts(&app.ui)
					.is_some_and(|f| (f.width, f.height, f.bytes) == (128, 64, pixels.len() as u64))
			{
				break;
			}
			assert!(Instant::now() < deadline, "{name} did not render as the complete image");
			thread::sleep(Duration::from_millis(5));
		}
	}
}

/// A Mach-O executable padded to `len` bytes, last changed at 1e9 s.
fn write_macho(path: &Path, len: u64) {
	let words: [u32; 8] = [0xfeed_facf, 0x0100_000c, 0, 2, 0, 0, 0, 0];
	let header: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
	std::fs::write(path, header).expect("executable");
	let file = std::fs::File::options()
		.write(true)
		.open(path)
		.expect("executable");
	file.set_len(len).expect("sparse padding");
	file
		.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
		.expect("set mtime");
}

/// The values on the one metadata card the window shows.
fn card_values(app: &Tern) -> Vec<String> {
	app.ui
		.query_all(".ed-meta-dl dd")
		.expect("selector")
		.iter()
		.map(|&dd| app.ui.text_content(dd))
		.collect()
}

#[test]
fn a_peeked_executable_shows_its_facts_whatever_its_size_and_host() {
	use stencil_ui::gfx::Rect;

	use crate::view::quicklook;

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	let remote = 7;
	app.files.client.in_process(remote, &hub);
	let large = stencil_code::limits::FULL + 1;
	for (host, name, len) in [(LOCAL, "19.9.1", large), (remote, "19.9.2", 4096)] {
		let path = dir.path().join(name);
		write_macho(&path, len);
		assert!(quicklook::open_row(
			&mut app,
			&FileRef { host, path },
			Rect::new(20.0, 120.0, 200.0, 22.0),
			Rect::new(0.0, 0.0, 240.0, 800.0),
			false,
		));
		let size = stencil_editor::human_size(len);
		let want = ["Mach-O Executable", size.as_str(), "2001-09-09 01:46", "arm64"];
		let deadline = Instant::now() + Duration::from_secs(10);
		loop {
			poll(&mut app);
			quicklook::tick(&mut app, true);
			let values = card_values(&app);
			if values.iter().take(want.len()).eq(want) {
				break;
			}
			assert!(Instant::now() < deadline, "{name} shows {values:?}");
			thread::sleep(Duration::from_millis(5));
		}
	}
}

#[test]
fn the_explorer_inspector_shows_a_large_executables_facts() {
	use crate::view::explorer;

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let versions = dir.path().join("versions");
	std::fs::create_dir(&versions).expect("fixture directory");
	let path = versions.join("19.9.1");
	let large = stencil_code::limits::FULL + 1;
	write_macho(&path, large);

	let id = app.session.open_explorer(Some(versions), Where::Beside);
	app.session
		.update_explorer(id, |block| block.preview_open = true);
	app.render();
	app.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(id)
		.expect("Files pane")
		.pending_select = Some(path);
	let size = stencil_editor::human_size(large);
	let want = ["Mach-O Executable", size.as_str(), "2001-09-09 01:46", "arm64"];
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		poll(&mut app);
		explorer::poll(&mut app);
		explorer::sync(&mut app, id);
		let values = card_values(&app);
		if values.iter().take(want.len()).eq(want) {
			break;
		}
		assert!(Instant::now() < deadline, "the inspector shows {values:?}");
		thread::sleep(Duration::from_millis(5));
	}
}

#[test]
fn a_utf16_peek_shows_decoded_text_instead_of_hex() {
	use stencil_ui::gfx::Rect;

	use crate::view::quicklook;

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	let host = 7;
	app.files.client.in_process(host, &hub);
	let path = dir.path().join("notes.txt");
	let text = "雪と𐐷\r\nété";
	let mut bytes = vec![0xff, 0xfe];
	bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
	std::fs::write(&path, bytes).expect("UTF-16LE fixture");
	assert!(quicklook::open_row(
		&mut app,
		&FileRef { host, path },
		Rect::new(20.0, 120.0, 200.0, 22.0),
		Rect::new(0.0, 0.0, 240.0, 800.0),
		false,
	));
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		poll(&mut app);
		quicklook::tick(&mut app, true);
		if let Some(editor) = quicklook::editor(&app)
			&& editor.with(&mut app.ui, |_, view, doc| {
				let Some(doc) = doc else {
					return false;
				};
				assert_eq!(view.mode(), Mode::Text);
				assert_eq!(doc.text.text(0..doc.text.len()).as_ref(), text);
				true
			}) == Some(true)
		{
			break;
		}
		assert!(Instant::now() < deadline, "the preview never decoded UTF-16 text");
		thread::sleep(Duration::from_millis(5));
	}
}

#[test]
fn the_explorer_inspector_reads_a_text_named_picture_beyond_the_text_limit() {
	use crate::view::explorer;

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let gallery = dir.path().join("gallery");
	std::fs::create_dir(&gallery).expect("fixture directory");
	let path = gallery.join("drawing.txt");
	let mut bytes = b"P6\n640 600\n255\n".to_vec();
	bytes.resize(bytes.len() + 640 * 600 * 3, 0x7f);
	std::fs::write(&path, &bytes).expect("picture");

	let id = app.session.open_explorer(Some(gallery), Where::Beside);
	app.session
		.update_explorer(id, |block| block.preview_open = true);
	app.render();
	app.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(id)
		.expect("Files pane")
		.pending_select = Some(path);
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		poll(&mut app);
		explorer::poll(&mut app);
		explorer::sync(&mut app, id);
		if let Some(view) = explorer::editor(&app, id)
			&& view.mode() == Mode::Image
			&& view
				.image_facts(&app.ui)
				.is_some_and(|f| (f.width, f.height, f.bytes) == (640, 600, bytes.len() as u64))
		{
			break;
		}
		assert!(Instant::now() < deadline, "the inspector did not render the complete picture");
		thread::sleep(Duration::from_millis(5));
	}
}

/// The menu opened on the text an Explorer previews acts on that text.
#[test]
fn the_explorer_inspectors_menu_selects_the_text_it_shows() {
	use stencil_math::Vec2;
	use stencil_ui::{InputEvent, Pointer, PointerButton, css::Property};

	use crate::view::explorer;

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let notes = dir.path().join("notes");
	std::fs::create_dir(&notes).expect("fixture directory");
	let path = notes.join("todo.txt");
	let text = "first line\nsecond line";
	std::fs::write(&path, text).expect("text");

	let id = app.session.open_explorer(Some(notes), Where::Beside);
	app.session
		.update_explorer(id, |block| block.preview_open = true);
	app.render();
	app.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(id)
		.expect("Files pane")
		.pending_select = Some(path);
	let deadline = Instant::now() + Duration::from_secs(10);
	let preview = loop {
		poll(&mut app);
		explorer::poll(&mut app);
		explorer::sync(&mut app, id);
		if let Some(handle) = explorer::preview_handle(&app, id)
			&& handle.with(&mut app.ui, |_, view, doc| {
				view.mode() == Mode::Text && doc.is_some_and(|doc| doc.text.len() == text.len())
			}) == Some(true)
		{
			break handle;
		}
		assert!(Instant::now() < deadline, "the inspector did not show the text");
		thread::sleep(Duration::from_millis(5));
	};

	let at = MenuContext::Text {
		selection: false,
		target:    None,
		read_only: true,
		block:     false,
		diagram:   false,
	};
	menu(&mut app, id, 400.0, 300.0, &at);
	app.ui.update(2000.0);
	app.ui.update(2300.0);
	let rows = app.ui.query_all(".pop .mi").expect("selector");
	assert!(rows.len() > 1, "there are unchosen rows to observe");
	let row = rows
		.iter()
		.copied()
		.find(|&row| app.ui.text_content(row).contains("Select All"))
		.expect("Select All");
	let Vec2 { x, y } = app.ui.rect(row).raw().center();
	let (button, pointer, mods) = (PointerButton::Primary, Pointer::MOUSE, Modifiers::default());
	for ev in
		[InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods }, InputEvent::PointerUp {
			x,
			y,
			button,
			pointer,
			mods,
		}] {
		app.ui.handle_input(ev);
		app.drain_deferred();
	}
	for time in [2300.0, 2316.0, 2348.0] {
		app.ui.update(time);
		for &other in rows.iter().filter(|&&other| other != row) {
			let opacity = app
				.ui
				.node(other)
				.style()
				.computed
				.number(Property::Opacity);
			assert_eq!(opacity.unwrap_or(1.0), 1.0, "rows stay visible as the menu closes");
		}
	}
	let selected = preview.with(&mut app.ui, |ui, view, doc| {
		let code = view.code().expect("a code view");
		let doc = doc.expect("its text");
		code.with_data(ui, doc, |_, view, doc| view.facts(doc).selected)
	});
	assert_eq!(selected.flatten(), Some(text.chars().count()));
}

#[test]
fn a_disconnected_thumbnail_wakes_files_and_completes_without_a_pane() {
	let dir = tempfile::tempdir().unwrap();
	let mut app = Tern::new(Session::new(Settings::default(), dir.path().to_path_buf(), true));
	let (wake, woke) = flume::bounded(1);
	app.files.set_wake(stencil_thread::Wake::new(move || {
		let _ = wake.try_send(());
	}));
	let file = FileRef { host: 1, path: PathBuf::from("/photos/portrait.jpg") };
	for connected in [false, true] {
		if connected {
			app.files
				.client
				.connect(file.host, &Client::replaying(crate::daemon::wire::VERSION));
		}
		let (reply, result) = flume::bounded(1);
		fetch_thumbnail(&mut app, &file, move |_, png| reply.send(png).unwrap());
		if connected {
			app.files.client.disconnect(file.host);
		}
		woke
			.try_recv()
			.expect("a failed request wakes Files even without a hub reply");
		poll(&mut app);
		assert!(result.try_recv().expect("callback delivered").is_none());
	}
}

/// A file `name` holding `text` in `dir`, by its canonical path.
fn file_in(dir: &Path, name: &str, text: &str) -> FileRef {
	let path = dir.join(name);
	std::fs::write(&path, text).expect("fixture");
	FileRef::local(path.canonicalize().expect("canonical"))
}

/// A window whose files on this machine go to `hub` in process, and a
/// file block in it (on `block.md`) for documents to belong to.
fn window_on(hub: &Arc<crate::files::hub::Hub>, dir: &Path) -> (Tern, u64) {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.to_path_buf(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.files.client.in_process(LOCAL, hub);
	app.files.linked.push((LOCAL, None));
	app.files.local = true;
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.render();
	let file = file_in(dir, "block.md", "");
	let block = open(&mut app, Open::new(file, Where::Default)).expect("a block");
	until(&mut app, "bound document", |app| app.files.doc_of_block(block).is_some());
	(app, block)
}

/// A file opens and shows its text while its folder's `.editorconfig` is
/// slow to read (a sleeping disk, a network mount), then takes its indent.
#[test]
fn a_slow_editorconfig_does_not_hold_the_window() {
	use std::{ffi::CString, os::unix::ffi::OsStrExt as _};

	use stencil_textbuf::encoding::Indent;

	let dir = tempfile::tempdir().unwrap();
	let hub = hub();
	let (mut app, block) = window_on(&hub, dir.path());
	let slow = dir.path().join("slow");
	std::fs::create_dir(&slow).unwrap();
	let config = slow.join(".editorconfig");
	let name = CString::new(config.as_os_str().as_bytes()).unwrap();
	// Opening a FIFO blocks its reader until a writer comes.
	// SAFETY: `name` is a live, NUL-terminated path; mkfifo retains no
	// pointer.
	assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
	let (shown, answer) = flume::bounded::<()>(1);
	// Answers once the window shows the text, or after a while so that a
	// window stuck in the read fails instead of hanging.
	let disk = stencil_thread::Builder::new("slow-disk", stencil_thread::Qos::User)
		.spawn(move || {
			let in_time = answer.recv_timeout(Duration::from_secs(5)).is_ok();
			std::fs::write(&config, "root = true\n[*]\nindent_style = space\nindent_size = 3\n")
				.unwrap();
			in_time
		})
		.unwrap();

	let file = file_in(&slow, "main.rs", "fn main() {}\n");
	open(&mut app, Open::new(file.clone(), Where::Replace(block))).expect("a block");
	until(&mut app, "the text", |app| open_text(app, &file).is_some());
	let _ = shown.send(());
	assert!(disk.join().unwrap(), "the window waited for .editorconfig");
	until(&mut app, "the .editorconfig indent", |app| {
		open_text(app, &file)
			.is_some_and(|(_, meta)| meta.indent == Indent::Spaces(3) && meta.tab_width == 3)
	});
}

/// A followed link's file is looked up off the window's thread, so a disk or
/// mount slow to answer leaves the window running, and what it names is
/// opened from the link's pane once the answer lands.
#[cfg(all(desktop, unix))]
#[test]
fn a_followed_link_does_not_wait_for_the_disk() {
	let dir = tempfile::tempdir().expect("tmp");
	let root = dir.path().canonicalize().expect("dir");
	let (mut app, block) = window_on(&hub(), &root);
	let follow = |app: &mut Tern, target: &Path| {
		let target = target.to_string_lossy();
		let asked = Instant::now();
		crate::view::follow_link(
			app,
			block,
			&target,
			Modifiers::default(),
			true,
			crate::view::LinkOrigin::InApp,
		);
		asked.elapsed()
	};
	let shown = |app: &Tern, file: &FileRef| !app.session.blocks_showing(file).is_empty();

	let file = file_in(&root, "linked.txt", "linked");
	let alias = root.join("alias.txt");
	std::os::unix::fs::symlink(&file.path, &alias).expect("alias");
	let took = follow(&mut app, &alias);
	assert!(!shown(&app, &file), "looked up on the window's thread, which took {took:?}");
	until(&mut app, "the linked file", |app| shown(app, &file));

	let elsewhere = tempfile::tempdir().expect("tmp");
	let folder = elsewhere.path().canonicalize().expect("folder");
	follow(&mut app, &folder);
	until(&mut app, "the linked folder in the Files pane", |app| {
		app.session
			.files
			.root()
			.is_some_and(|r| r.key.path == folder)
	});

	let panes = app.session.panes.len();
	follow(&mut app, &root.join("gone.txt"));
	let missing = stencil_i18n::tr!("core.view.file_not_found");
	until(&mut app, "the missing file's toast", |app| {
		let ui = &app.ui;
		ui.children(ui.body())
			.iter()
			.any(|&n| ui.has_class(n, "toast") && ui.text_content(n).contains(missing.as_ref()))
	});
	assert_eq!(app.session.panes.len(), panes, "a missing file opens nothing");
}

/// A function that calls itself, one nobody calls and a call from outside,
/// where the mock language server expects them.
const TWICE: &str =
	"/*🙂*/ fn twice() {\n    twice();\n}\nfn unused() {}\nfn main() { twice(); }\n";

/// A window on a file `name` holding [`TWICE`] in `root`, focused and served
/// by the mock language server, which answers by the file's name.
fn window_on_source(hub: &Arc<crate::files::hub::Hub>, root: &Path, name: &str) -> (Tern, u64) {
	use crate::view::commands::Command;

	std::fs::write(root.join("Cargo.toml"), "").expect("fixture");
	let file = file_in(root, name, TWICE);
	let (mut app, block) = window_on(hub, root);
	app.session.settings.lsp.servers = crate::files::tests::mock_lsp().servers;
	app.session.settings.lsp.idle_timeout_secs = 0;
	open(&mut app, Open::new(file, Where::Replace(block))).expect("source editor");
	app.render();
	until(&mut app, "ready language server", |app| {
		lsp::supports(app, block, Command::LspGoToDefinition)
			&& views::code_handle(app, block).is_some()
	});
	views::code_handle(&app, block)
		.expect("a code view")
		.focus(&mut app.ui);
	(app, block)
}

/// The caret of file block `id`'s code view, in bytes.
fn code_head(app: &Tern, id: u64) -> usize {
	views::code_handle(app, id)
		.expect("a code view")
		.view(&app.ui)
		.expect("mounted")
		.primary_head()
}

/// Puts the caret of file block `id`'s code view at byte `at`.
fn set_code_head(app: &mut Tern, id: u64, at: usize) {
	let doc = app.files.doc_of_block(id).expect("a document");
	let text = doc.text.as_ref().expect("its text");
	views::code_handle(app, id)
		.expect("a code view")
		.with_view(&mut app.ui, |ui, view| view.set_caret(ui, &text.borrow(), at));
}

/// A hub without journals.
fn hub() -> Arc<crate::files::hub::Hub> {
	Arc::new(crate::files::hub::Hub::start(None).expect("hub"))
}

/// Polls `app` until `done` holds.
fn until(app: &mut Tern, what: &str, done: impl Fn(&Tern) -> bool) {
	let deadline = Instant::now() + Duration::from_secs(10);
	while !done(app) {
		assert!(Instant::now() < deadline, "gave up waiting for {what}");
		poll(app);
		app.render();
		thread::sleep(Duration::from_millis(5));
	}
}

/// Polls another window's `files` until it hears an event `done` accepts.
fn hear(files: &mut client::Files, what: &str, done: impl Fn(&FileEvent) -> bool) {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		let heard: Vec<FileEvent> = files.poll().collect();
		if heard.iter().any(&done) {
			return;
		}
		assert!(Instant::now() < deadline, "gave up waiting for {what}");
		thread::sleep(Duration::from_millis(5));
	}
}

/// Whether handle `h`'s document loaded.
fn loaded(app: &Tern, h: DocHandle) -> bool {
	document(app, h).is_some_and(|s| s.load == Load::Ready)
}

/// Handle `h`'s text.
fn text_of(app: &Tern, h: DocHandle) -> Option<String> {
	document(app, h)?.text.map(|t| t.to_string())
}

#[test]
fn plugin_commands_scoped_to_files_apply_in_the_editor_but_not_its_fields() {
	use stencil_ui::Tag;

	use crate::plugins::focused_block;

	let dir = tempfile::tempdir().unwrap();
	let (mut app, block) = window_on(&hub(), dir.path());
	until(&mut app, "loaded document", |app| {
		app.files
			.doc_of_block(block)
			.is_some_and(|doc| doc.load == Load::Ready)
	});
	for mode in [Mode::Source, Mode::Rendered] {
		app.session.set_file_mode(block, mode);
		app.render();
		crate::view::stage::focus_grid(&mut app);
		assert_eq!(focused_block(&app), Some("file"), "{mode:?}");
	}
	let root = app.stage.pane_root(block).unwrap();
	let field = app.ui.create(Tag::Input);
	app.ui.append(root, field);
	app.ui.focus(field);
	assert_eq!(focused_block(&app), None, "a text field in the block");
}

#[test]
fn plugin_keys_leave_a_files_typing_and_its_editors_own_keys_alone() {
	use std::cell::Cell;

	use stencil_ui::{EventKind, InputEvent, Key, Modifiers};

	use crate::view::keys;

	let dir = tempfile::tempdir().unwrap();
	let (mut app, block) = window_on(&hub(), dir.path());
	until(&mut app, "loaded document", |app| {
		app.files
			.doc_of_block(block)
			.is_some_and(|doc| doc.load == Load::Ready)
	});
	app.session.set_file_mode(block, Mode::Source);
	let plugin = tempfile::tempdir().unwrap();
	crate::plugins::load_entry(
		&mut app,
		plugin.path(),
		"probe",
		r#"
		local tern = require("tern")
		tern.command({id = "mark", title = "Mark", block = "file",
			keys = {"cmd+alt+shift+z", "ctrl+alt+shift+z"},
			run = function(cx) cx:toast("info", "marked") end})
	"#,
	);
	app.session
		.settings
		.keybinds
		.insert("j".into(), crate::settings::Binding::One("plugin.probe.mark".into()));
	keys::apply(&mut app);
	// Whether the key was taken from the host's text input, and whether the
	// command ran by now.
	let press = |app: &mut Tern, key: char, mods: Modifiers| {
		app.render();
		crate::view::stage::focus_grid(app);
		keys::publish(app);
		let taken = app.ui.handle_input(InputEvent::KeyDown {
			key: Key::Char(key),
			mods,
			repeat: false,
			physical: Default::default(),
		});
		app.drain_deferred();
		app.render();
		let ui = &app.ui;
		let ran = ui
			.children(ui.body())
			.iter()
			.any(|&node| ui.has_class(node, "toast") && ui.text_content(node) == "marked");
		(taken, ran)
	};
	assert_eq!(
		press(&mut app, 'j', Modifiers::default()),
		(false, false),
		"a recorded character is typed"
	);

	// A default key runs unless the block ran a key of its own on it; Vim's
	// Normal mode, which takes every key, has none on this one.
	let free = Modifiers { primary: true, alt: true, shift: true, ..Modifiers::default() };
	toggle_vim_mode(&mut app);
	let own = Rc::new(Cell::new(true));
	let root = app.stage.pane_root(block).unwrap();
	let owns = Rc::clone(&own);
	app.ui.on(root, EventKind::KeyDown, move |_, ev| {
		if owns.get() {
			ev.prevent();
		}
	});
	assert!(!press(&mut app, 'z', free).1, "the block's own key");
	own.set(false);
	assert_eq!(press(&mut app, 'z', free), (true, true));
}

#[test]
fn language_server_follows_the_focused_source_not_its_neighbours() {
	use lsp::{Status, focused_server};
	use stencil_lsp::ServerStatus;

	let dir = tempfile::tempdir().unwrap();
	let (mut app, left) = window_on(&hub(), dir.path());
	app.session.set_file_mode(left, Mode::Rendered);
	assert!(focused_server(&app).is_none());
	app.session.set_file_mode(left, Mode::Source);
	let doc = app.files.doc_of_block(left).unwrap().id;
	lsp::on_status(
		&mut app,
		doc,
		"marksman".into(),
		"markdown".into(),
		"/project".into(),
		ServerStatus::Error("server exited".into()),
		None,
	);

	// Focus moves before the second document is bound. Same language, same
	// host, but no report for this file yet.
	let other = FileRef::local(dir.path().join("two.MD"));
	let right = app
		.session
		.open_file(&Open::new(other, Where::Beside))
		.unwrap()
		.id;
	app.session.set_file_mode(right, Mode::Source);
	let waiting = focused_server(&app).unwrap();
	assert_eq!((waiting.block, waiting.state, waiting.server), (right, Status::Waiting, None));
	app.session.focus(left);
	let failed = focused_server(&app).unwrap();
	assert_eq!((failed.block, failed.host, failed.language), (left, LOCAL, "markdown"));
	assert_eq!(
		(failed.state, failed.server, failed.workspace, failed.error),
		(Status::Error, Some("marksman"), Some("/project"), Some("server exited"))
	);
	app.files.client.disconnect(LOCAL);
	let disconnected = focused_server(&app).unwrap();
	assert!(!disconnected.online);
	assert_eq!((disconnected.state, disconnected.error), (Status::Waiting, None));

	let unsupported = FileRef::local(dir.path().join("plain.txt"));
	app.session
		.open_file(&Open::new(unsupported, Where::Replace(left)))
		.unwrap();
	assert!(focused_server(&app).is_none());
}

#[test]
fn configured_language_server_can_jump_to_a_definition_in_its_package() {
	use stencil_ui::Modifiers;

	let dir = tempfile::tempdir().unwrap();
	let root = dunce::canonicalize(dir.path()).unwrap();
	let package = root.join("package");
	let sources = package.join("src");
	std::fs::create_dir_all(&sources).unwrap();
	std::fs::create_dir(root.join(".git")).unwrap();
	std::fs::write(package.join("package.blood"), "").unwrap();
	let source = file_in(&sources, "Main.BLOOD", "main()");
	let target = file_in(&package, "target.rs", "let  foo = 1;");
	let hub = hub();
	let (mut app, block) = window_on(&hub, &root);
	open(&mut app, Open::new(source, Where::Replace(block))).unwrap();
	app.session.set_file_mode(block, Mode::Source);
	until(&mut app, "open Blood source", |app| {
		app.files
			.doc_of_block(block)
			.is_some_and(|doc| doc.file.path == sources.join("Main.BLOOD") && doc.text.is_some())
	});
	assert!(lsp::focused_server(&app).is_none());

	let mut mock = crate::files::tests::mock_lsp();
	let launch = mock.servers.remove("rust").unwrap();
	app.session.settings.lsp = serde_json::from_value(serde_json::json!({
		"idle_timeout_secs": 0,
		"servers": {
			"rust": { "disabled": true },
			"blood": {
				"command": launch.command, "args": launch.args,
				"extensions": ["blood"], "root_markers": ["package.blood"]
			}
		}
	}))
	.unwrap();
	until(&mut app, "ready Blood language server", |app| {
		lsp::focused_server(app).is_some_and(|s| s.state == lsp::Status::Ready)
	});
	let server = lsp::focused_server(&app).unwrap();
	assert_eq!((server.language, server.workspace), ("blood", package.to_str()));
	let mods = Modifiers { primary: true, ..Default::default() };
	assert!(lsp::on_cmd_click(&mut app, block, 1, mods, None));
	until(&mut app, "definition choices", |app| app.ui.get_element_by_id("tn-lsp-list").is_some());
	assert!(lsp::on_key(
		&mut app,
		block,
		&stencil_ui::KeyPress::new(stencil_ui::Key::Down, Default::default())
	));
	assert!(lsp::on_key(
		&mut app,
		block,
		&stencil_ui::KeyPress::new(stencil_ui::Key::Enter, Default::default())
	));
	until(&mut app, "definition in the package", |app| {
		app.files
			.doc_of_block(block)
			.is_some_and(|doc| doc.file == target)
	});
}

#[test]
fn lsp_definition_lands_on_the_symbol_in_loaded_and_unopened_files() {
	use stencil_lsp::{
		types::{Location, Position, Range},
		uri::path_to_uri,
	};

	let dir = tempfile::tempdir().unwrap();
	let (mut app, origin) = window_on(&hub(), dir.path());
	let source = "\t/*🦀*/ int answer;\n\tint other;\n";
	let file = file_in(dir.path(), "symbols.txt", source);
	let location = |line, character| {
		let pos = Position::new(line, character);
		Location { uri: path_to_uri(&file.path), range: Range::new(pos, pos) }
	};
	let head = |app: &Tern, id| {
		super::views::code_handle(app, id)?
			.view(&app.ui)
			.map(|code| code.primary_head())
	};

	lsp::jump_to_location(&mut app, origin, LOCAL, &location(0, 12), false);
	let target = focused(&app).unwrap();
	until(&mut app, "definition in newly opened source", |app| {
		head(app, target) == source.find("answer")
	});
	assert_eq!(app.files.doc_of_block(target).unwrap().file, file);

	lsp::jump_to_location(&mut app, target, LOCAL, &location(1, 5), false);
	assert_eq!(head(&app, target), source.find("other"));
	lsp::jump_to_location(&mut app, target, LOCAL, &location(0, 12), true);
	let beside = focused(&app).unwrap();
	assert_ne!(beside, target);
	assert_eq!(head(&app, beside), source.find("answer"));
	assert_eq!(head(&app, target), source.find("other"));
}

/// A link to a range selects its lines: in a file still loading, in the one
/// it left open, and in a manifest, whose form gives way to its source. A
/// link to one line still puts a caret there.
#[test]
fn a_link_to_a_range_selects_its_lines() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, pane) = window_on(&hub(), dir.path());
	file_in(dir.path(), "notes.txt", "one\ntwo\nthree\nfour\nfive\n");
	file_in(dir.path(), "Cargo.toml", "[package]\nname = \"a\"\nversion = \"1.0.0\"\n");
	let follow = |app: &mut Tern, url: &str| {
		crate::view::open_url(app, pane, url, Modifiers::default());
		until(app, "the lookup", |app| !looking_up(app));
		focused(app).expect("the file's block")
	};
	let selected = |app: &Tern, id| {
		let sel = super::views::code_handle(app, id)?
			.view(&app.ui)?
			.selections()
			.primary();
		let doc = app.files.doc_of_block(id)?.text.as_ref()?.borrow();
		Some((doc.text.byte_to_line(sel.head) + 1, doc.text.text(sel.range()).into_owned()))
	};
	let lines = |first: usize, text: &str| Some((first, text.to_owned()));

	let notes = follow(&mut app, "notes.txt:3-4");
	until(&mut app, "the range in a file still loading", |app| {
		selected(app, notes) == lines(3, "three\nfour\n")
	});
	assert_eq!(follow(&mut app, "notes.txt#L1-L2"), notes, "the block it is open in");
	assert_eq!(selected(&app, notes), lines(1, "one\ntwo\n"));
	follow(&mut app, "notes.txt:5");
	assert_eq!(selected(&app, notes), lines(5, ""));

	let manifest = follow(&mut app, "Cargo.toml:2");
	let mode = |app: &Tern| {
		app.session
			.pane(manifest)
			.and_then(Pane::file)
			.map(|b| b.mode)
	};
	until(&mut app, "the manifest", |app| app.files.doc_of_block(manifest).is_some());
	assert_eq!(mode(&app), Some(Mode::Form), "one line is an entry of the form");
	assert_eq!(follow(&mut app, "Cargo.toml:2-3"), manifest);
	until(&mut app, "the range in its source", |app| {
		selected(app, manifest) == lines(2, "name = \"a\"\nversion = \"1.0.0\"\n")
	});
	assert_eq!(mode(&app), Some(Mode::Source));
}

/// Going back to a file shown as a picture shows the picture again: only a
/// link to one of its lines opens the source.
#[test]
fn going_back_to_a_picture_keeps_it_a_picture() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, pane) = window_on(&hub(), dir.path());
	file_in(dir.path(), "notes.txt", "one\ntwo\n");
	let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"\n  width=\"9\" height=\"9\"/>\n";
	let logo = file_in(dir.path(), "logo.svg", svg);
	let picture = open(&mut app, Open::new(logo, Where::Beside)).expect("the picture");
	let mode = |app: &Tern| {
		app.session
			.pane(picture)
			.and_then(Pane::file)
			.map(|b| b.mode)
	};
	assert_eq!(mode(&app), Some(Mode::Image));
	crate::view::open_url(&mut app, picture, "notes.txt:2", Modifiers {
		alt: true,
		..Default::default()
	});
	until(&mut app, "the lookup", |app| !looking_up(app));
	assert_ne!(focused(&app), Some(picture));
	assert!(nav::step(&mut app, false), "back to the picture");
	assert_eq!((focused(&app), mode(&app)), (Some(picture), Some(Mode::Image)));
	crate::view::open_url(&mut app, pane, "logo.svg:2", Modifiers::default());
	until(&mut app, "the lookup", |app| !looking_up(app));
	assert_eq!((focused(&app), mode(&app)), (Some(picture), Some(Mode::Source)));
}

/// The palette's Search scope finds a line through the hub, marks the
/// match and opens the file at it.
#[test]
fn project_search_lists_matching_lines_and_opens_the_file_at_one() {
	use super::super::palette::{self, Scope};

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	file_in(dir.path(), "notes.txt", "alpha\nbeta needle\n");
	palette::open_scope(&mut app, Scope::Search);
	palette::set_query(&mut app, "needle");
	let deadline = Instant::now() + Duration::from_secs(10);
	let rows = loop {
		poll(&mut app);
		let rows = palette::find(&mut app, Scope::Search, "needle");
		if !rows.is_empty() {
			break rows;
		}
		assert!(Instant::now() < deadline, "gave up waiting for the search");
		thread::sleep(Duration::from_millis(5));
	};
	let row = &rows[0];
	assert_eq!(rows.len(), 1);
	assert_eq!((row.group.as_str(), row.label.as_str()), ("notes.txt", "beta needle"));
	assert_eq!((row.sub.as_str(), &row.marks[..]), ("line 2", &[5, 6, 7, 8, 9, 10][..]));
	palette::run_found(&mut app, row, "needle");
	let opened = app
		.session
		.panes
		.iter()
		.filter_map(Pane::file)
		.find(|b| b.file.name() == "notes.txt")
		.expect("the file opened");
	assert_eq!(opened.goto, Some((2.into(), Some(6))));
}

/// Typing on in the palette's Search scope keeps the last rows listed
/// while the new search runs, then lists its own.
#[test]
fn palette_search_keeps_the_last_rows_until_the_next_search_ends() {
	use super::super::palette::{self, Scope};

	fn labels(app: &mut Tern) -> Vec<String> {
		palette::find(app, Scope::Search, "")
			.into_iter()
			.map(|row| row.label)
			.collect()
	}
	fn listed(app: &mut Tern, want: &[&str]) {
		let deadline = Instant::now() + Duration::from_secs(10);
		while labels(app) != want {
			assert!(Instant::now() < deadline, "gave up waiting for {want:?}");
			poll(app);
			thread::sleep(Duration::from_millis(5));
		}
	}

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	file_in(dir.path(), "engine.rs", "QuantumCore\nQuantumCell\n");
	palette::open_scope(&mut app, Scope::Search);
	palette::set_query(&mut app, "Quantum");
	listed(&mut app, &["QuantumCore", "QuantumCell"]);

	palette::set_query(&mut app, "QuantumCo");
	assert_eq!(labels(&mut app), ["QuantumCore", "QuantumCell"], "the last rows stay listed");
	listed(&mut app, &["QuantumCore"]);
}

/// The project search's Tab moves between the fields that show, wrapping
/// past the hidden filters, and each field's edits reach what it asks,
/// after the redraws its edits caused too.
#[test]
fn project_search_tab_cycles_the_shown_fields_and_routes_their_edits() {
	use stencil_ui::{InputEvent, Key, Modifiers};

	use super::super::search as search_view;

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	search_view::open(&mut app, Some("needle".into()));
	search_view::open_replace(&mut app);
	let replace = app.ui.focused().expect("Replace on a seeded search");
	app.ui.handle_input(InputEvent::Text("thread".into()));
	app.drain_deferred();
	let state = search_view::state(&app).expect("open");
	assert_eq!(state["replacement"], "thread");
	assert_eq!(state["query"], "needle");

	let tab = |app: &mut Tern, mods| {
		app.ui.handle_input(InputEvent::KeyDown {
			key: Key::Tab,
			mods,
			repeat: false,
			physical: Default::default(),
		});
		app.drain_deferred();
	};
	tab(&mut app, Modifiers::default());
	let query = app
		.ui
		.focused()
		.expect("Tab wraps past the closed glob fields");
	assert_eq!(app.ui.input_value(query), "needle");
	tab(&mut app, Modifiers { shift: true, ..Modifiers::default() });
	assert_eq!(app.ui.focused(), Some(replace));
	// Tab selects the field's text, so typing replaces it.
	app.ui.handle_input(InputEvent::Text("s".into()));
	app.drain_deferred();
	assert_eq!(search_view::state(&app).expect("open")["replacement"], "s");
}

/// The project search streams the matches in; ⏎ in the query opens the
/// first one at its line and puts the bar away.
#[test]
fn project_search_streams_matches_and_enter_opens_the_first() {
	use stencil_ui::{InputEvent, Key, Modifiers};

	use super::super::search as search_view;

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	file_in(
		dir.path(),
		"engine.rs",
		"pub struct QuantumCore {}\nimpl QuantumCore {\n\tpub fn ignite_core(&self) {}\n}\n",
	);
	search_view::open(&mut app, Some(String::from("QuantumCore")));
	until(&mut app, "project search results", |app| {
		search_view::state(app).is_some_and(|s| s["done"] == true)
	});
	let state = search_view::state(&app).expect("open");
	assert_eq!(state["query"], "QuantumCore");
	assert_eq!(state["matches"], 2);
	app.ui.handle_input(InputEvent::KeyDown {
		key:      Key::Enter,
		mods:     Modifiers::default(),
		repeat:   false,
		physical: Default::default(),
	});
	app.drain_deferred();
	assert!(!search_view::is_open(&app), "opening a match puts the bar away");
	let opened = app
		.session
		.panes
		.iter()
		.filter_map(Pane::file)
		.find(|b| b.file.name() == "engine.rs")
		.expect("engine.rs opened");
	assert_eq!(opened.goto, Some((1.into(), Some(12))), "at the first match");
}

/// Typing on in the project search keeps the last matches listed while
/// the new search runs, then lists its own, none included.
#[test]
fn project_search_keeps_the_last_matches_until_the_next_search_ends() {
	use super::super::search as search_view;

	let matches = |app: &Tern| search_view::state(app).expect("open")["matches"].as_u64();
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	file_in(dir.path(), "engine.rs", "QuantumCore\nQuantumCell\n");
	search_view::open(&mut app, Some(String::from("Quantum")));
	until(&mut app, "the first search", search_view::settled);
	assert_eq!(matches(&app), Some(2));

	search_view::open(&mut app, Some(String::from("QuantumCo")));
	assert!(!search_view::settled(&app));
	assert_eq!(matches(&app), Some(2), "the last matches stay listed");
	until(&mut app, "the second search", search_view::settled);
	assert_eq!(matches(&app), Some(1));

	search_view::open(&mut app, Some(String::from("QuantumX")));
	assert_eq!(matches(&app), Some(1), "the last matches stay listed");
	until(&mut app, "a search matching nothing", search_view::settled);
	assert_eq!(matches(&app), Some(0));
}

/// The palette's Workspace Symbols scope indexes symbols and opens the
/// file at the symbol.
#[test]
fn workspace_symbols_jump_to_the_symbol() {
	use super::super::palette::{self, Scope};

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	file_in(
		dir.path(),
		"engine.rs",
		"pub struct QuantumCore {}\nimpl QuantumCore {\n\tpub fn ignite_core(&self) {}\n}\n",
	);
	palette::open_scope(&mut app, Scope::WorkspaceSymbols);
	palette::set_query(&mut app, "ignite");
	let deadline = Instant::now() + Duration::from_secs(10);
	let rows = loop {
		poll(&mut app);
		let rows = palette::find(&mut app, Scope::WorkspaceSymbols, "ignite");
		if !rows.is_empty() {
			break rows;
		}
		assert!(Instant::now() < deadline, "gave up waiting for workspace symbols");
		thread::sleep(Duration::from_millis(5));
	};
	assert_eq!(rows[0].label, "ignite_core");
	palette::run_found(&mut app, &rows[0], "ignite");
	let opened = app
		.session
		.panes
		.iter()
		.filter_map(Pane::file)
		.find(|b| b.file.name() == "engine.rs")
		.expect("engine.rs opened");
	assert_eq!(opened.goto.map(|(line, _)| line), Some(3.into()));
}

/// One block holds a document on each of two files, each saving its
/// own file.
#[test]
fn a_block_holds_documents_on_two_files() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, block) = window_on(&hub, dir.path());
	let a = file_in(dir.path(), "a.md", "alpha\n");
	let b = file_in(dir.path(), "b.md", "beta\n");
	let ha = open_document(&mut app, block, &a, false);
	let hb = open_document(&mut app, block, &b, false);
	assert_ne!(ha, hb);
	assert_eq!(open_document(&mut app, block, &a, false), ha);
	until(&mut app, "both loads", |app| loaded(app, ha) && loaded(app, hb));
	assert_eq!(text_of(&app, ha).as_deref(), Some("alpha\n"));
	assert_eq!(text_of(&app, hb).as_deref(), Some("beta\n"));

	replace_document(&mut app, ha, "alpha 2\n");
	save_document(&mut app, ha, None, None, false);
	until(&mut app, "the save", |app| {
		document_save_state(app, ha) == SaveState::Saved { created: false }
	});
	assert_eq!(std::fs::read_to_string(&a.path).expect("a"), "alpha 2\n");
	assert_eq!(std::fs::read_to_string(&b.path).expect("b"), "beta\n");
	assert_eq!(document_save_state(&app, hb), SaveState::Idle);
	assert!(document(&app, ha).is_some_and(|s| s.clean));
}

/// A handle and a file block on one file share its document: the
/// handle's change shows in the block, without an undo entry there.
#[test]
fn a_handle_and_a_file_block_share_one_document() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, block) = window_on(&hub, dir.path());
	let file = file_in(dir.path(), "shared.md", "one\n");
	let shown = open(&mut app, Open::new(file.clone(), Where::Beside)).expect("a file block");
	let h = open_document(&mut app, block, &file, true);
	until(&mut app, "the load", |app| loaded(app, h));
	let doc = app.files.doc_of_handle(h).map(|d| d.id);
	assert!(doc.is_some());
	assert_eq!(app.files.doc_of_block(shown).map(|d| d.id), doc);

	let state = document(&app, h).expect("open");
	let changes = ChangeSet::insert(state.text.as_ref().map_or_default(Rope::len), 0, "zero\n");
	change_document(&mut app, h, state.version, &changes).expect("the change");
	assert!(
		change_document(&mut app, h, state.version, &changes).is_err(),
		"a change against an old version is refused"
	);
	let text = app
		.files
		.doc_of_block(shown)
		.and_then(|d| d.text.clone())
		.expect("the block's text");
	assert_eq!(text.borrow().text.to_string(), "zero\none\n");
	assert!(text.borrow_mut().undo().is_none(), "no undo entry in the block");
	assert!(!document(&app, h).expect("open").clean);
	assert!(
		app.session
			.pane(shown)
			.and_then(Pane::file)
			.is_some_and(|b| b.dirty)
	);
}

/// A handle's save over a change on disk reports `Changed` to the
/// handle alone (no Overwrite? box), and overwrites with its hash.
#[test]
fn a_save_over_an_outside_change_reports_changed() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, block) = window_on(&hub, dir.path());
	let file = file_in(dir.path(), "c.md", "x\n");
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the load", |app| loaded(app, h));
	replace_document(&mut app, h, "mine\nx\n");
	std::fs::write(&file.path, "theirs\n").expect("outside write");
	save_document(&mut app, h, None, None, false);
	assert_eq!(document_save_state(&app, h), SaveState::Saving);
	until(&mut app, "the save's answer", |app| document_save_state(app, h) != SaveState::Saving);
	let SaveState::Changed(disk) = document_save_state(&app, h) else {
		panic!("not a conflict: {:?}", document_save_state(&app, h));
	};
	assert!(app.files.asking.is_empty(), "no Overwrite? box for a handle's save");
	assert!(
		app.files
			.doc_of_handle(h)
			.is_some_and(|d| d.save_failed.is_none())
	);

	save_document(&mut app, h, None, Some(disk.hash), false);
	until(&mut app, "the overwrite", |app| {
		matches!(document_save_state(app, h), SaveState::Saved { .. })
	});
	assert_eq!(std::fs::read_to_string(&file.path).expect("read"), "mine\nx\n");
}

/// A second save can report a newer outside edit before the first question
/// is answered. Overwrite in the first must not authorize the newer edit.
#[test]
fn an_overwrite_answer_only_covers_the_disk_change_it_reported() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	let file = file_in(dir.path(), "note.md", "original\n");
	let shown = open(&mut app, Open::new(file.clone(), Where::Beside)).expect("a file block");
	let h = open_document(&mut app, shown, &file, false);
	until(&mut app, "the load", |app| loaded(app, h));
	replace_document(&mut app, h, "mine\n");
	until(&mut app, "the edit", |app| loses_text(app, shown));

	for outside in ["theirs\n", "a later edit\n"] {
		std::fs::write(&file.path, outside).expect("outside write");
		save_block(&mut app, shown).expect("a document");
		until(&mut app, "the save's answer", |app| !saving(app));
	}
	let first = app.system.dialogs().next().expect("an overwrite question");
	let overwrite = DialogResult::Message { button: 0, checked: false };
	stencil_window::system::answer_dialog(&mut app, first, overwrite);
	until(&mut app, "the overwrite's answer", |app| !saving(app));
	assert_eq!(std::fs::read_to_string(&file.path).expect("read"), "a later edit\n");
}

/// Another window's save reaches a handle as a disk change.
#[test]
fn another_windows_save_moves_the_disk_sequence() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, block) = window_on(&hub, dir.path());
	let file = file_in(dir.path(), "notes.md", "one\n");
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the load", |app| loaded(app, h));
	let seq = document(&app, h).expect("open").disk_seq;

	let mut other = client::Files::new();
	other.in_process(LOCAL, &hub);
	let doc = other.open(&file, false);
	hear(&mut other, "the other window's load", |e| matches!(e, FileEvent::Loaded { .. }));
	other.edit(doc, &ChangeSet::insert(4, 4, "two\n"));
	other.save(doc, None, None);
	hear(&mut other, "the other window's save", |e| matches!(e, FileEvent::Saved { .. }));

	until(&mut app, "the save here", |app| document(app, h).is_some_and(|s| s.disk_seq > seq));
	let state = document(&app, h).expect("open");
	assert_eq!(state.text.map(|t| t.to_string()).as_deref(), Some("one\ntwo\n"));
	assert!(state.clean);
	assert_eq!(document_save_state(&app, h), SaveState::Idle);
}

/// A hub that lost its buffers (a restart) reopens each file: the bar
/// shows only where the window's unsaved text and the disk both changed.
#[test]
fn a_reopened_file_raises_the_bar_only_over_a_real_conflict() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, block) = window_on(&hub(), dir.path());
	let names = ["same.md", "theirs.md", "mine.md", "both.md"];
	let files: Vec<FileRef> = names
		.iter()
		.map(|n| file_in(dir.path(), n, "x\n"))
		.collect();
	let handles: Vec<DocHandle> = files
		.iter()
		.map(|f| open_document(&mut app, block, f, false))
		.collect();
	until(&mut app, "the loads", |app| handles.iter().all(|&h| loaded(app, h)));
	replace_document(&mut app, handles[2], "mine\nx\n");
	replace_document(&mut app, handles[3], "mine\nx\n");
	let seqs: Vec<u64> = handles
		.iter()
		.map(|&h| document(&app, h).expect("open").disk_seq)
		.collect();
	app.files.client.disconnect(LOCAL);
	std::fs::write(&files[1].path, "theirs\n").expect("outside write");
	std::fs::write(&files[3].path, "theirs\n").expect("outside write");
	app.files.client.in_process(LOCAL, &hub());
	until(&mut app, "the reopens", |app| {
		handles.iter().zip(&seqs).all(|(&h, &seq)| {
			app.files
				.doc_of_handle(h)
				.is_some_and(|d| d.disk_seq > seq && d.mine.is_none() && d.load == Load::Ready)
		})
	});
	let seen: Vec<(String, Bar, bool, bool)> = handles
		.iter()
		.map(|&h| {
			let d = app.files.doc_of_handle(h).expect("open");
			let state = document(&app, h).expect("open");
			(text_of(&app, h).expect("text"), d.bar, state.clean, d.updated.is_some())
		})
		.collect();
	let expected = [
		(String::from("x\n"), Bar::None, true, false),
		(String::from("theirs\n"), Bar::None, true, true),
		(String::from("mine\nx\n"), Bar::None, false, false),
		(String::from("mine\nx\n"), Bar::Conflict, false, false),
	];
	assert_eq!(seen, expected, "{names:?}");
}

/// A document stays open while a file block or a handle binds it, and
/// closes with the last; a handle goes with its block.
#[test]
fn closing_the_last_binder_closes_the_document() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, block) = window_on(&hub, dir.path());
	let file = file_in(dir.path(), "kept.md", "kept\n");
	let shown = open(&mut app, Open::new(file.clone(), Where::Beside)).expect("a file block");
	// A block that stays, so the window keeps a pane.
	let rest = file_in(dir.path(), "rest.md", "");
	open(&mut app, Open::new(rest, Where::Beside)).expect("another block");
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the load", |app| loaded(app, h));
	let doc = app.files.doc_of_handle(h).map(|d| d.id).expect("bound");
	assert_eq!(app.files.doc_of_block(shown).map(|d| d.id), Some(doc));
	let open_doc = |app: &Tern| app.files.docs.iter().any(|d| d.id == doc);

	app.session.close_pane(shown);
	app.render();
	assert!(open_doc(&app), "the handle keeps it open");
	close_document(&mut app, h);
	assert!(!open_doc(&app), "closed with its last binder");
	assert!(document(&app, h).is_none());

	let again = open_document(&mut app, block, &file, false);
	until(&mut app, "the load again", |app| loaded(app, again));
	app.session.close_pane(block);
	app.render();
	assert!(document(&app, again).is_none(), "gone with its block");
	assert!(app.files.docs.iter().all(|d| d.file != file));
}

/// Closing a tab whose blocks hold unsaved text asks once about all of
/// them; Save writes each file, and the tab closes once they are written.
#[test]
fn closing_a_tab_writes_each_unsaved_file_before_it_closes() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	app.session.settings.confirm_close = crate::settings::ConfirmClose::Never;
	app.session.new_tab();
	let files = [file_in(dir.path(), "a.md", "alpha\n"), file_in(dir.path(), "b.md", "beta\n")];
	let mut handles = Vec::new();
	for file in &files {
		let shown = open(&mut app, Open::new(file.clone(), Where::Beside)).expect("a file block");
		handles.push(open_document(&mut app, shown, file, false));
	}
	until(&mut app, "the loads", |app| handles.iter().all(|&h| loaded(app, h)));
	for &h in &handles {
		replace_document(&mut app, h, "edited\n");
	}
	let tab = app.session.tab().map(|t| t.id).expect("the new tab");
	let open_tab = |app: &Tern| app.session.tabs.iter().any(|t| t.id == tab);

	assert_eq!(guard::close(&mut app, guard::Target::Tab(tab)), guard::Closing::Asking);
	let [id] = app.system.dialogs().collect::<Vec<_>>()[..] else {
		panic!("one question about both files");
	};
	assert!(open_tab(&app), "nothing closes before the answer");
	let save = DialogResult::Message { button: 0, checked: false };
	stencil_window::system::answer_dialog(&mut app, id, save);
	until(&mut app, "the tab closing once its files are written", |app| !open_tab(app));
	for file in &files {
		assert_eq!(std::fs::read_to_string(&file.path).expect("the file"), "edited\n");
	}
}

#[test]
fn closing_after_undo_to_disk_does_not_ask_to_save() {
	use stencil_ui::{EditCommand, InputEvent};

	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	app.session.settings.confirm_close = crate::settings::ConfirmClose::Never;
	let file = file_in(dir.path(), "sample.txt", "original\n");
	let block = open(&mut app, Open::new(file.clone(), Where::Beside)).expect("a file block");
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the load", |app| loaded(app, h) && views::code_handle(app, block).is_some());
	let root = views::file_handle(&app, block).expect("editor").root();
	let dirty_dot = |app: &Tern| {
		!app
			.ui
			.query_all_in(root, ".ed-dirty.on")
			.expect("selector")
			.is_empty()
	};

	let code = views::code_handle(&app, block).expect("a code view");
	code.focus(&mut app.ui);
	app.ui
		.handle_input(InputEvent::Text(String::from("edited")));
	app.drain_deferred();
	assert!(dirty_dot(&app), "different text needs saving");
	let command = |app: &mut Tern, command| {
		app.ui.handle_input(InputEvent::Command(command));
		app.drain_deferred();
	};
	command(&mut app, EditCommand::Undo);
	let state = document(&app, h).expect("open");
	assert!(state.text.is_some_and(|text| text == "original\n"));
	assert!(state.clean, "the replica is clean before the hub replies");
	assert!(!dirty_dot(&app), "Undo to disk clears the dirty marker");
	command(&mut app, EditCommand::Redo);
	assert!(dirty_dot(&app), "Redo restores unsaved text");
	command(&mut app, EditCommand::Undo);
	assert_eq!(guard::close(&mut app, guard::Target::Pane(block)), guard::Closing::Closed);
	assert!(app.session.pane(block).is_none());
	assert!(app.system.dialogs().next().is_none());
}

/// Closing an unsaved block again while it asks opens no second question;
/// another block has its own, though its file has the same name. Once
/// cancelled, closing asks again, and closing the tab instead takes over
/// the question: its answer closes the tab.
#[test]
fn closing_an_unsaved_block_again_keeps_its_one_question() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	app.session.settings.confirm_close = crate::settings::ConfirmClose::Never;
	let mut blocks = Vec::new();
	for folder in ["a", "b"] {
		std::fs::create_dir(dir.path().join(folder)).expect("a folder");
		app.session.new_tab();
		let file = file_in(&dir.path().join(folder), "same.md", "text\n");
		let shown = open(&mut app, Open::new(file.clone(), Where::Beside)).expect("a file block");
		let h = open_document(&mut app, shown, &file, false);
		until(&mut app, "the load", |app| loaded(app, h));
		replace_document(&mut app, h, "edited\n");
		blocks.push((shown, app.session.tab().map(|t| t.id).expect("the new tab")));
	}
	let [(a, tab_a), (b, _)] = blocks[..] else {
		panic!("two blocks");
	};
	until(&mut app, "the edits", |app| loses_text(app, a) && loses_text(app, b));
	let dialogs = |app: &Tern| app.system.dialogs().collect::<Vec<_>>();
	let press = |app: &mut Tern, id, button| {
		stencil_window::system::answer_dialog(app, id, DialogResult::Message {
			button,
			checked: false,
		});
	};

	for _ in 0..3 {
		assert_eq!(guard::close(&mut app, guard::Target::Pane(a)), guard::Closing::Asking);
	}
	let [first] = dialogs(&app)[..] else {
		panic!("one question for three requests");
	};
	for _ in 0..2 {
		assert_eq!(guard::close(&mut app, guard::Target::Pane(b)), guard::Closing::Asking);
	}
	let [_, other] = dialogs(&app)[..] else {
		panic!("the other block asks on its own");
	};

	press(&mut app, first, 2);
	assert_eq!(dialogs(&app), [other], "Cancel answers the first alone");
	assert!(app.session.pane(a).is_some(), "Cancel keeps the block");

	assert_eq!(guard::close(&mut app, guard::Target::Pane(a)), guard::Closing::Asking);
	assert_eq!(guard::close(&mut app, guard::Target::Tab(tab_a)), guard::Closing::Asking);
	let [_, again] = dialogs(&app)[..] else {
		panic!("closing asks again, once for the block and its tab");
	};
	press(&mut app, again, 1);
	assert!(app.session.tabs.iter().all(|t| t.id != tab_a), "the tab closes");
	assert!(app.session.pane(b).is_some(), "the other block still waits");
	press(&mut app, other, 1);
	assert!(app.session.pane(b).is_none());
	assert!(app.files.asking.is_empty(), "nothing is asked any more");
}

/// The close question where Tern draws it: closing again leaves the one on
/// screen, Esc takes it away so that closing asks afresh, and ⏎ saves, on a
/// button that isn't red.
#[test]
fn a_drawn_close_question_opens_once_and_again_after_esc() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	app.session.settings.confirm_close = crate::settings::ConfirmClose::Never;
	let file = file_in(dir.path(), "note.md", "text\n");
	let shown = open(&mut app, Open::new(file.clone(), Where::Beside)).expect("a file block");
	let h = open_document(&mut app, shown, &file, false);
	until(&mut app, "the load", |app| loaded(app, h));
	replace_document(&mut app, h, "edited\n");
	until(&mut app, "the edit", |app| loses_text(app, shown));
	let drawn = |app: &Tern| {
		let layers = app.ui.query_all(".mdl-layer").expect("selector");
		layers
			.into_iter()
			.filter(|&layer| !app.ui.is_exiting(layer))
			.count()
	};
	let press = |app: &mut Tern, key| {
		app.ui.handle_input(stencil_ui::InputEvent::KeyDown {
			key,
			mods: stencil_ui::Modifiers::default(),
			repeat: false,
			physical: Default::default(),
		});
		app.drain_deferred();
	};

	for key in [stencil_ui::Key::Escape, stencil_ui::Key::Enter] {
		assert_eq!(guard::close(&mut app, guard::Target::Pane(shown)), guard::Closing::Asking);
		let [question] = app.system.dialogs().collect::<Vec<_>>()[..] else {
			panic!("closing asks");
		};
		stencil_window::system::answer_dialog(&mut app, question, DialogResult::Unshown);
		app.render();
		for _ in 0..2 {
			assert_eq!(guard::close(&mut app, guard::Target::Pane(shown)), guard::Closing::Asking);
			app.render();
		}
		assert_eq!((drawn(&app), app.system.dialogs().count()), (1, 0), "one question");
		let save = app.ui.focused().expect("the default button");
		assert_eq!(app.ui.text_content(save), "Save");
		assert!(!app.ui.has_class(save, "bad"), "saving loses nothing");
		assert!(app.session.pane(shown).is_some());
		press(&mut app, key);
		assert_eq!(drawn(&app), 0);
	}
	until(&mut app, "the save and the close", |app| app.session.pane(shown).is_none());
	assert_eq!(std::fs::read_to_string(&file.path).expect("the file"), "edited\n");
	assert!(app.files.asking.is_empty(), "nothing is asked any more");
}

#[cfg(desktop)]
#[test]
fn the_last_panes_unsaved_file_keeps_the_window_open_until_saved() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	app.session.settings.confirm_close = crate::settings::ConfirmClose::Never;
	app.session.close_tab(0);
	let file = file_in(dir.path(), "last.md", "original\n");
	let pane = open(&mut app, Open::new(file.clone(), Where::Tab)).expect("an editor");
	let h = open_document(&mut app, pane, &file, false);
	until(&mut app, "the editor load", |app| {
		loaded(app, h)
			&& app
				.files
				.doc_of_block(pane)
				.is_some_and(|d| d.load == Load::Ready)
	});
	replace_document(&mut app, h, "edited\n");

	for button in [2, 0] {
		guard::close_focused(&mut app);
		let [id] = app.system.dialogs().collect::<Vec<_>>()[..] else {
			panic!("one unsaved-file question");
		};
		assert!(app.session.pane(pane).is_some());
		assert!(!app.close_window);
		stencil_window::system::answer_dialog(&mut app, id, DialogResult::Message {
			button,
			checked: false,
		});
	}
	until(&mut app, "the window closing after save", |app| app.close_window);
	assert!(app.session.pane(pane).is_none());
	assert_eq!(std::fs::read_to_string(&file.path).expect("the file"), "edited\n");
}

/// Save in a block's close question writes a file that does not exist
/// yet before the block closes.
#[test]
fn saving_a_new_file_on_close_writes_it_before_the_block_closes() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir.path());
	let path = dir.path().canonicalize().expect("canonical").join("new.md");
	let file = FileRef::local(&path);
	let shown = open(&mut app, Open::new(file.clone(), Where::Beside)).expect("a file block");
	let h = open_document(&mut app, shown, &file, true);
	// The handle's load and the block's own document arrive apart.
	until(&mut app, "the load of a file not on disk yet", |app| {
		loaded(app, h) && app.files.doc_of_block(shown).is_some_and(|d| d.new_file)
	});
	replace_document(&mut app, h, "fresh\n");

	assert!(!close_pane(&mut app, shown), "unsaved text asks first");
	let [id] = app.system.dialogs().collect::<Vec<_>>()[..] else {
		panic!("one close question");
	};
	let save = DialogResult::Message { button: 0, checked: false };
	stencil_window::system::answer_dialog(&mut app, id, save);
	until(&mut app, "the block closing once written", |app| app.session.pane(shown).is_none());
	assert_eq!(std::fs::read_to_string(&path).expect("the new file"), "fresh\n");
}

/// A note's `note:` name has no extension to sniff: it stays Markdown,
/// rendered, once its text loads.
#[test]
fn a_new_note_shows_rendered_markdown_once_loaded() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _) = window_on(&hub(), dir.path());
	let note = app.session.new_note().expect("a note block");
	until(&mut app, "the note loading", |app| {
		app.files
			.doc_of_block(note)
			.is_some_and(|d| d.load == Load::Ready)
	});
	app.render();
	let shown = app
		.session
		.pane(note)
		.and_then(Pane::file)
		.map(|b| (b.kind, b.mode));
	assert_eq!(shown, Some((Kind::Markdown, Mode::Rendered)));
	let view = super::views::file_handle(&app, note)
		.and_then(|h| h.view(&app.ui))
		.expect("file view");
	assert_eq!(view.mode(), Mode::Rendered);
}

/// A note typed into while its hub was replaced by one whose file moved on
/// keeps the file's text, and the window's opens as a note of its own. A
/// file changed under unsaved text shows the bar, and Keep mine writes it.
#[test]
fn a_note_in_conflict_keeps_both_texts_and_saves_only_when_asked() {
	let dir = tempfile::tempdir().expect("tmp");
	let start = |name: &str| {
		let journals = dir.path().join(name).join("buffers");
		let notes = crate::files::hub::notes_dir(&journals);
		std::fs::create_dir_all(&notes).expect("the notes' folder");
		(Arc::new(crate::files::hub::Hub::start(Some(journals)).expect("hub")), notes)
	};
	let (old, _) = start("old");
	let (new, notes) = start("new");
	let (mut app, _) = window_on(&old, dir.path());
	let note = app.session.new_note().expect("a note block");
	app.render();
	let file = app
		.session
		.pane(note)
		.and_then(Pane::file)
		.map(|b| b.file.clone())
		.expect("the note's file");
	let h = open_document(&mut app, note, &file, true);
	until(&mut app, "the note loading", |app| loaded(app, h));
	let name = file.path.to_string_lossy().replace("note:", "");
	let on_disk = notes.join(format!("{name}.md"));
	std::fs::write(&on_disk, "theirs\n").expect("the file moved on");
	replace_document(&mut app, h, "mine\n");
	app.files.client.in_process(LOCAL, &new);
	let holds = |app: &Tern, block: u64, text: &str| {
		app.files
			.doc_of_block(block)
			.filter(|d| d.load == Load::Ready)
			.and_then(|d| d.text.as_ref())
			.is_some_and(|t| t.borrow().text.to_string() == text)
	};
	until(&mut app, "the window's text as a note of its own", |app| {
		app.session
			.panes
			.iter()
			.any(|p| p.id != note && holds(app, p.id, "mine\n"))
	});
	assert!(holds(&app, note, "theirs\n"));
	new.flush().expect("written");
	assert_eq!(std::fs::read_to_string(&on_disk).expect("the note"), "theirs\n");
	// Nothing can be saved until another program's file is there.
	std::fs::remove_file(&on_disk).expect("removed");
	std::fs::create_dir(&on_disk).expect("in the way");
	std::fs::write(on_disk.join("in-the-way"), "").expect("in the way");
	replace_document(&mut app, h, "mine\n");
	new.flush().expect("journaled");
	std::fs::remove_dir_all(&on_disk).expect("removed");
	std::fs::write(&on_disk, "outside\n").expect("another program's");
	new.flush().expect("journaled");
	until(&mut app, "the conflict bar", |app| {
		app.files
			.doc_of_handle(h)
			.is_some_and(|d| d.bar == Bar::Conflict)
	});
	assert_eq!(std::fs::read_to_string(&on_disk).expect("the note"), "outside\n");
	action(&mut app, note, FileAction::KeepMine);
	until(&mut app, "the save", |_| {
		std::fs::read_to_string(&on_disk).is_ok_and(|text| text == "mine\n")
	});
}

/// The hub let go of a buffer with a change on its way: only this window has
/// that text, and a note of its own keeps it.
#[test]
fn text_only_the_window_has_goes_on_as_a_note() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, block) = window_on(&hub(), dir.path());
	let file = file_in(dir.path(), "a.txt", "text\n");
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the load", |app| loaded(app, h));
	let doc = app.files.doc_of_handle(h).expect("open").id;
	replace_document(&mut app, h, "typed\n");
	let gone = FileEvent::Changed { doc, disk: None, kind: wire::DiskChange::Binary, clean: false };
	super::events::apply(&mut app, gone, 0.0);
	until(&mut app, "a note with the text", |app| {
		app.session.panes.iter().any(|p| {
			p.file().is_some_and(|b| b.is_note())
				&& app
					.files
					.doc_of_block(p.id)
					.filter(|d| d.load == Load::Ready)
					.and_then(|d| d.text.as_ref())
					.is_some_and(|t| t.borrow().text.to_string() == "typed\n")
		})
	});
}

/// Closing a session's note keeps its file: no Undo runs out on it, and
/// the note comes back with its saved text.
#[test]
fn a_closed_session_note_reopens_with_its_text() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, block) = window_on(&hub, dir.path());
	let note = app.session.session_note().expect("the session's note");
	app.render();
	let file = app
		.session
		.pane(note)
		.and_then(Pane::file)
		.map(|b| b.file.clone())
		.expect("a note block");
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the note loading", |app| loaded(app, h));
	replace_document(&mut app, h, "Saleh Test\n");
	save_document(&mut app, h, None, None, false);
	until(&mut app, "the save", |app| {
		matches!(document_save_state(app, h), SaveState::Saved { .. })
	});
	close_document(&mut app, h);

	assert!(close_pane(&mut app, note));
	assert!(app.session.pane(note).is_none());
	assert!(app.files.closing.is_empty(), "no Undo deletes it later");
	// Quitting deletes the closed notes whose Undo is still up.
	quit(&mut app);
	let again = app.session.session_note().expect("the note again");
	app.render();
	assert_eq!(
		app.session
			.pane(again)
			.and_then(Pane::file)
			.map(|b| &b.file),
		Some(&file)
	);
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the note loading again", |app| loaded(app, h));
	assert_eq!(text_of(&app, h).as_deref(), Some("Saleh Test\n"));
}

/// An empty session note closed leaves no file behind, and its command
/// brings the same note back, empty.
#[test]
fn a_closed_empty_session_note_leaves_no_file() {
	let dir = tempfile::tempdir().expect("tmp");
	let journals = dir.path().join("buffers");
	let hub = Arc::new(crate::files::hub::Hub::start(Some(journals.clone())).expect("hub"));
	let (mut app, block) = window_on(&hub, dir.path());
	let note = app.session.session_note().expect("the session's note");
	app.render();
	let file = app
		.session
		.pane(note)
		.and_then(Pane::file)
		.map(|b| b.file.clone())
		.expect("a note block");
	let id = file
		.path
		.to_str()
		.and_then(|p| p.strip_prefix("note:"))
		.expect("a note id");
	let on_disk = crate::files::hub::notes_dir(&journals).join(format!("{id}.md"));
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the note loading", |app| loaded(app, h));
	until(&mut app, "the note's file", |_| on_disk.exists());
	close_document(&mut app, h);

	assert!(close_pane(&mut app, note));
	until(&mut app, "the empty note's file going", |_| !on_disk.exists());
	let again = app.session.session_note().expect("the note again");
	app.render();
	assert_eq!(
		app.session
			.pane(again)
			.and_then(Pane::file)
			.map(|b| &b.file),
		Some(&file)
	);
	let h = open_document(&mut app, block, &file, false);
	until(&mut app, "the note loading again", |app| loaded(app, h));
	assert_eq!(text_of(&app, h).as_deref(), Some(""));
}

/// Runs frames until `done` holds.
fn frames_until(app: &mut Tern, what: &str, done: impl Fn(&Tern) -> bool) {
	let deadline = Instant::now() + Duration::from_secs(20);
	while !done(app) {
		assert!(
			Instant::now() < deadline,
			"gave up waiting for {what}; images shown: {:?}",
			images_shown(app)
		);
		frame(app);
		thread::sleep(Duration::from_millis(5));
	}
}

/// Runs frames until block `block`'s document is loaded.
fn loaded_in(app: &mut Tern, block: u64) {
	frames_until(app, "the document loading", |app| {
		app.files
			.doc_of_block(block)
			.is_some_and(|d| d.load == Load::Ready)
	});
}

/// A hub keeping its notes under `dir`, and their folder.
fn notes_hub(dir: &Path) -> (Arc<crate::files::hub::Hub>, PathBuf) {
	let journals = dir.join("buffers");
	let hub = crate::files::hub::Hub::start(Some(journals.clone())).expect("hub");
	(Arc::new(hub), crate::files::hub::notes_dir(&journals))
}

/// A new note holding `Look`, the caret after it: its block and its id.
fn note_with_caret(app: &mut Tern) -> (u64, String) {
	let block = app.session.new_note().expect("a note block");
	app.render();
	loaded_in(app, block);
	crate::view::stage::focus_grid(app);
	app.ui
		.handle_input(stencil_ui::InputEvent::Text("Look".into()));
	deliver(app);
	assert_eq!(text(app, block).as_deref().map(str::trim_end), Some("Look"));
	let file = shown_note(app, block).expect("a note");
	let id = file.path.to_str().and_then(|p| p.strip_prefix("note:"));
	(block, id.expect("a note id").to_owned())
}

/// A clipboard image of `side` × `side` pixels: flat, or noise no PNG makes
/// smaller.
fn clipboard_image(side: u32, noise: bool) -> stencil_window::Image {
	let mut seed = 0x2545_f491_u32;
	let pixels = (0..side * side)
		.map(|_| {
			if noise {
				seed ^= seed << 13;
				seed ^= seed >> 17;
				seed ^= seed << 5;
			}
			let [r, g, b, a] = seed.to_le_bytes();
			stencil_color::Rgba8::new(r, g, b, a)
		})
		.collect();
	stencil_window::Image { width: side, height: side, scale: 1.0, pixels, template: false }
}

/// Ctrl+V (⌘V) with only `image` on the clipboard; whether Tern took it.
fn paste_image(app: &mut Tern, image: stencil_window::Image) -> bool {
	let clipboard = stencil_window::ClipboardData { image: Some(image), ..Default::default() };
	let took = stencil_window::Doc::paste(app, &clipboard);
	deliver(app);
	took
}

/// How many error messages show.
fn errors_shown(app: &Tern) -> usize {
	let ui = &app.ui;
	ui.children(ui.body())
		.iter()
		.filter(|&&node| ui.has_class(node, "toast") && ui.has_class(node, "err"))
		.count()
}

/// Takes the messages away: a new one replaces the one before it.
fn clear_toasts(app: &mut Tern) {
	for toast in app.ui.query_all_in(app.ui.body(), ".toast").unwrap() {
		app.ui.remove(toast);
	}
}

/// The PNG files in `dir`, sorted.
fn pngs_in(dir: &Path) -> Vec<String> {
	let mut names: Vec<String> = std::fs::read_dir(dir)
		.expect("a folder")
		.map(|entry| {
			entry
				.expect("an entry")
				.file_name()
				.into_string()
				.expect("UTF-8")
		})
		.filter(|name| name.ends_with(".png"))
		.collect();
	names.sort();
	names
}

/// An image pasted into a note goes to the note's hub and shows at the caret,
/// and shows again after the note closes and reopens and after its hub
/// restarts.
#[test]
fn an_image_pasted_into_a_note_shows_and_is_still_there_later() {
	let drawn = |n: usize| {
		move |app: &Tern| {
			let shown = images_shown(app);
			shown.len() == n && shown.iter().all(|(_, state)| *state == "drawn")
		}
	};
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, notes) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	let (block, id) = note_with_caret(&mut app);
	assert!(paste_image(&mut app, clipboard_image(40, false)));
	frames_until(&mut app, "the pasted image", drawn(1));
	assert!(paste_image(&mut app, clipboard_image(30, false)));
	frames_until(&mut app, "the second image", drawn(2));
	let linked = format!("Look![]({id}-1.png)![]({id}-2.png)");
	assert_eq!(text(&app, block).as_deref().map(str::trim_end), Some(linked.as_str()));
	assert_eq!(pngs_in(&notes), [format!("{id}-1.png"), format!("{id}-2.png")]);
	assert_eq!(errors_shown(&app), 0);

	assert!(close_pane(&mut app, block));
	assert!(app.session.pane(block).is_none());
	reopen_last_note(&mut app);
	let note = FileRef::note(LOCAL, &id);
	// Only its own: the closed block's view may still be on its way out.
	frames_until(&mut app, "the images of the reopened note", |app| {
		let shown = app.session.blocks_showing(&note);
		let Some(root) = shown.first().and_then(|&block| app.stage.pane_root(block)) else {
			return false;
		};
		let images = md_images_in(app, root);
		images.len() == 2 && images.iter().all(|&el| app.ui.has_class(el, "framed"))
	});

	drop(app);
	drop(hub);
	let (hub, _) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	open(&mut app, Open::new(note, Where::Beside)).expect("the note's block");
	frames_until(&mut app, "the images after a restart", drawn(2));
}

/// Save As of a note with an image: the block stays the note while it fails,
/// and shows the new file, its image beside it, once it is written.
#[test]
fn save_as_keeps_the_note_until_the_file_is_written() {
	let dir = tempfile::tempdir().expect("tmp");
	let out = dir.path().join("out");
	std::fs::create_dir(&out).expect("a folder");
	let out = dunce::canonicalize(out).expect("canonical");
	let (hub, notes) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	let (block, id) = note_with_caret(&mut app);
	assert!(paste_image(&mut app, clipboard_image(40, false)));
	let image = format!("{id}-1.png");
	let file = notes.join(format!("{id}.md"));
	frames_until(&mut app, "the note saving itself", |_| {
		std::fs::read_to_string(&file).is_ok_and(|text| text.contains(&image))
	});
	let to = out.join("kept.md");
	let save_as = |app: &mut Tern| {
		answer(app, Ask::SaveAs(block), &DialogResult::Save(Some(to.clone())));
	};

	std::fs::write(out.join(&image), "someone's").expect("another file");
	save_as(&mut app);
	frames_until(&mut app, "the failed save", |app| {
		app.files
			.doc_of_block(block)
			.is_some_and(|d| d.save_failed.is_some())
	});
	assert_eq!(shown_note(&app, block), Some(FileRef::note(LOCAL, &id)));
	assert!(!to.exists());

	// Closed before the answer: the note is still there to be saved, and
	// its own save of the text just typed leaves the message up.
	crate::view::stage::focus_grid(&mut app);
	app.ui
		.handle_input(stencil_ui::InputEvent::Text(" again".into()));
	deliver(&mut app);
	save_as(&mut app);
	close_pane(&mut app, block);
	frames_until(&mut app, "the note saving what was typed", |_| {
		std::fs::read_to_string(&file).is_ok_and(|text| text.contains("again"))
	});
	for _ in 0..20 {
		frame(&mut app);
		thread::sleep(Duration::from_millis(5));
	}
	assert_eq!(shown_note(&app, block), Some(FileRef::note(LOCAL, &id)));
	let failed = app
		.files
		.doc_of_block(block)
		.map(|d| d.save_failed.is_some());
	assert_eq!(failed, Some(true));
	assert!(app.files.closing.is_empty(), "nothing deletes the note later");

	std::fs::remove_file(out.join(&image)).expect("out of the way");
	save_as(&mut app);
	frames_until(&mut app, "the block showing the new file", |app| shown_note(app, block).is_none());
	let shown = app
		.session
		.pane(block)
		.and_then(Pane::file)
		.expect("a file");
	assert_eq!(shown.file, FileRef { host: LOCAL, path: to.clone() });
	assert_eq!(pngs_in(&out), [image]);

	// Read anew, the image comes from beside the file.
	assert!(close_pane(&mut app, block));
	frames_until(&mut app, "the note's image going", |_| pngs_in(&notes).is_empty());
	open(&mut app, Open::new(FileRef { host: LOCAL, path: to }, Where::Beside)).expect("a block");
	frames_until(&mut app, "the image beside the file", |app| {
		matches!(&images_shown(app)[..], [(_, "drawn")])
	});
}

/// A note closed before Save As is answered closes once the file is written,
/// with no Undo.
#[test]
fn a_note_closed_while_save_as_runs_goes_once_the_file_is_written() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, _) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	let (block, _) = note_with_caret(&mut app);
	let to = dir.path().join("kept.md");
	answer(&mut app, Ask::SaveAs(block), &DialogResult::Save(Some(to.clone())));
	close_pane(&mut app, block);
	assert!(shown_note(&app, block).is_some(), "it waits for the answer");
	frames_until(&mut app, "the block closing", |app| app.session.pane(block).is_none());
	assert_eq!(std::fs::read_to_string(&to).expect("the file").trim_end(), "Look");
	assert!(app.files.closing.is_empty());
}

/// An image on its way when Save As starts is linked, and goes beside the new
/// file.
#[test]
fn an_image_pasted_right_before_save_as_goes_with_the_file() {
	let dir = tempfile::tempdir().expect("tmp");
	let out = dir.path().join("out");
	std::fs::create_dir(&out).expect("a folder");
	let (hub, notes) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	let (block, id) = note_with_caret(&mut app);
	assert!(paste_image(&mut app, clipboard_image(8, false)));
	// No whole frames: one could take the hub's answer as well.
	let deadline = Instant::now() + Duration::from_secs(10);
	while !matches!(&app.files.note_images[..], [NoteImage { stage: NoteImageStage::Sent(_), .. }]) {
		assert!(Instant::now() < deadline, "the image was never sent");
		poll(&mut app);
		thread::sleep(Duration::from_millis(1));
	}
	let to = DialogResult::Save(Some(out.join("kept.md")));
	answer(&mut app, Ask::SaveAs(block), &to);
	let image = format!("{id}-1.png");
	let linked = format!("Look![]({image})");
	frames_until(&mut app, "the new file and the link", |app| {
		shown_note(app, block).is_none()
			&& text(app, block).as_deref().map(str::trim_end) == Some(linked.as_str())
	});
	assert_eq!(pngs_in(&out), [image]);
	assert_eq!(errors_shown(&app), 0);
	frames_until(&mut app, "the note's image going", |_| pngs_in(&notes).is_empty());
}

/// Another save of the note that fails is not the answer to its Save As: the
/// close waiting for that still waits.
#[test]
fn a_save_as_under_way_outlives_another_failed_save() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, _) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	let (block, _) = note_with_caret(&mut app);
	let to = dir.path().join("kept.md");
	answer(&mut app, Ask::SaveAs(block), &DialogResult::Save(Some(to.clone())));
	close_pane(&mut app, block);
	let doc = app.files.doc_of_block(block).expect("its document").id;
	let failure = wire::SaveFailure::Error(wire::Error::Denied);
	events::apply(&mut app, FileEvent::SaveFailed { doc, to: None, failure }, 0.0);
	let d = app.files.doc(doc).expect("its document");
	assert_eq!(d.save_as, SaveAs::Pending(to.clone()));
	assert_eq!(d.leaving.len(), 1);
	frames_until(&mut app, "the block closing", |app| app.session.pane(block).is_none());
	assert_eq!(std::fs::read_to_string(&to).expect("the file").trim_end(), "Look");
}

/// The buttons of a Save As that failed try that one again: Try again once the
/// folder is there, Create folders by making it.
#[test]
fn the_buttons_of_a_failed_save_as_save_to_its_path() {
	for button in [FileAction::Retry, FileAction::CreateFolders] {
		let dir = tempfile::tempdir().expect("tmp");
		let root = dunce::canonicalize(dir.path()).expect("canonical");
		let (hub, _) = notes_hub(&root);
		let (mut app, _) = window_on(&hub, &root);
		let (block, _) = note_with_caret(&mut app);
		let to = root.join("missing").join("kept.md");
		answer(&mut app, Ask::SaveAs(block), &DialogResult::Save(Some(to.clone())));
		let failed = |app: &Tern| {
			let doc = app.files.doc_of_block(block);
			doc.and_then(|d| d.save_failed.as_ref().map(|f| f.missing_parent))
		};
		frames_until(&mut app, "the failed save", |app| failed(app) == Some(true));
		if button == FileAction::Retry {
			std::fs::create_dir(root.join("missing")).expect("a folder");
		}
		editor_host::action(&mut app, block, button);
		frames_until(&mut app, "the block showing the file", |app| shown_note(app, block).is_none());
		assert_eq!(std::fs::read_to_string(&to).expect("the file").trim_end(), "Look");
		assert_eq!(failed(&app), None);
	}
}

/// The image goes to the hub of the note's own host, not this machine's.
#[test]
fn a_pasted_image_goes_to_the_notes_own_host() {
	let (here, there) = (tempfile::tempdir().expect("tmp"), tempfile::tempdir().expect("tmp"));
	let ((hub, notes), (far, far_notes)) = (notes_hub(here.path()), notes_hub(there.path()));
	let (mut app, _) = window_on(&hub, here.path());
	let (block, id) = note_with_caret(&mut app);
	let host = 7;
	app.files.client.in_process(host, &far);
	app.files.client.open(&FileRef::note(host, &id), true);
	until(&mut app, "the note on the other host", |_| far_notes.join(format!("{id}.md")).exists());
	app.session
		.pane_mut(block)
		.and_then(Pane::file_mut)
		.expect("a note block")
		.file
		.host = host;
	editor_host::paste_image_with(&mut app, block, clipboard_image(8, false));
	// No render: the session has no such host to draw the block for.
	let deadline = Instant::now() + Duration::from_secs(10);
	while pngs_in(&far_notes).is_empty() {
		assert!(Instant::now() < deadline, "the image never reached the note's host");
		poll(&mut app);
		thread::sleep(Duration::from_millis(5));
	}
	assert!(pngs_in(&notes).is_empty());
}

/// A paste the note cannot take says so and links nothing: over the size
/// limit, or on a host whose Tern keeps no images.
#[test]
fn an_image_that_cannot_be_kept_shows_an_error_and_no_link() {
	for too_large in [true, false] {
		let dir = tempfile::tempdir().expect("tmp");
		let (hub, notes) = notes_hub(dir.path());
		let (mut app, _) = window_on(&hub, dir.path());
		let (block, _) = note_with_caret(&mut app);
		let image = if too_large {
			clipboard_image(2400, true)
		} else {
			let older = crate::daemon::wire::NOTE_IMAGE_LEVEL - 1;
			app.files.client.connect(LOCAL, &Client::replaying(older));
			// The link it replaced is gone before the paste.
			poll(&mut app);
			clipboard_image(8, false)
		};
		assert!(paste_image(&mut app, image));
		frames_until(&mut app, "the error message", |app| errors_shown(app) == 1);
		assert_eq!(text(&app, block).as_deref().map(str::trim_end), Some("Look"));
		assert!(pngs_in(&notes).is_empty());
	}
}

/// This machine's hub played by the test: the window's link to it, and what
/// the window sent over it.
#[cfg(desktop)]
struct PlayedHub {
	link: Client,
	sent: Arc<parking_lot::Mutex<Vec<crate::daemon::wire::Request>>>,
}

#[cfg(desktop)]
impl PlayedHub {
	/// Links `app` to it in place of the hub that loaded its files.
	fn replacing(app: &mut Tern) -> Self {
		let level = crate::daemon::wire::VERSION;
		let (link, sent) = crate::daemon::client::recording(level, None);
		app.files.client.connect(LOCAL, &link);
		poll(app);
		Self { link, sent }
	}

	/// The images it was sent, in order: the request each answer names, and
	/// the image's width.
	fn images(&self) -> Vec<(u64, u32)> {
		let sent = self.sent.lock();
		sent
			.iter()
			.filter_map(|request| match request {
				crate::daemon::wire::Request::File(wire::Request::SaveNoteImage {
					id, png, ..
				}) => {
					let width = png[16..20].try_into().expect("a PNG's header");
					Some((*id, u32::from_be_bytes(width)))
				},
				_ => None,
			})
			.collect()
	}

	/// Runs frames until it was sent image number `n` (from 1): its request.
	fn image(&self, app: &mut Tern, n: usize) -> u64 {
		frames_until(app, "an image reaching the hub", |_| self.images().len() >= n);
		self.images()[n - 1].0
	}

	/// Answers request `id`: the image is kept as `name`, or it failed.
	fn answer(&self, id: u64, name: Option<&str>) {
		let reply = match name {
			Some(name) => wire::Reply::NoteImage { id, name: name.to_owned() },
			None => wire::Reply::Failed { id, error: wire::Error::Io(String::from("disk full")) },
		};
		self.link.replay(crate::daemon::wire::Reply::File(reply));
	}
}

/// Runs frames for as long as anything wrong would take to show.
#[cfg(desktop)]
fn settle(app: &mut Tern) {
	for _ in 0..40 {
		frame(app);
		thread::sleep(Duration::from_millis(5));
	}
}

/// Images pasted in a row reach the hub one at a time, each after the answer
/// to the one before, in the order pasted though the first takes longest to
/// encode.
#[cfg(desktop)]
#[test]
fn images_pasted_in_a_row_are_sent_one_at_a_time_in_order() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, _) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	let (block, _) = note_with_caret(&mut app);
	let hub = PlayedHub::replacing(&mut app);
	for side in [900, 9, 10] {
		assert!(paste_image(&mut app, clipboard_image(side, side == 900)));
	}
	for (n, name) in ["a-1.png", "a-2.png", "a-3.png"].into_iter().enumerate() {
		let asked = hub.image(&mut app, n + 1);
		settle(&mut app);
		assert_eq!(hub.images().len(), n + 1, "the next one waits for the answer");
		hub.answer(asked, Some(name));
	}
	let linked = "Look![](a-1.png)![](a-2.png)![](a-3.png)";
	frames_until(&mut app, "the three links", |app| {
		text(app, block).as_deref().map(str::trim_end) == Some(linked)
	});
	let widths: Vec<u32> = hub.images().iter().map(|(_, width)| *width).collect();
	assert_eq!(widths, [900, 9, 10]);
	assert_eq!(errors_shown(&app), 0);
}

/// A dropped link fails the image on its way and the one waiting: an error
/// message, and no link once it is back, even for an answer that still comes.
/// The next paste works.
#[cfg(desktop)]
#[test]
fn a_dropped_link_fails_every_pasted_image_and_the_next_paste_works() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, _) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	let (block, _) = note_with_caret(&mut app);
	let hub = PlayedHub::replacing(&mut app);
	assert!(paste_image(&mut app, clipboard_image(8, false)));
	assert!(paste_image(&mut app, clipboard_image(9, false)));
	let asked = hub.image(&mut app, 1);

	// Back before the window looks: a request sent again would go through.
	crate::daemon::client::drop_link(&hub.link);
	crate::daemon::client::restore_link(&hub.link);
	hub.answer(asked, Some("a-1.png"));
	frames_until(&mut app, "the error message", |app| errors_shown(app) == 1);
	settle(&mut app);
	assert_eq!(text(&app, block).as_deref().map(str::trim_end), Some("Look"));
	assert_eq!(hub.images().len(), 1, "the one waiting is not sent");

	// Pasted during an outage: refused at once.
	crate::daemon::client::drop_link(&hub.link);
	frame(&mut app);
	clear_toasts(&mut app);
	assert!(paste_image(&mut app, clipboard_image(9, false)));
	assert_eq!(errors_shown(&app), 1);
	crate::daemon::client::restore_link(&hub.link);
	settle(&mut app);
	assert_eq!(hub.images().len(), 1);

	assert!(paste_image(&mut app, clipboard_image(10, false)));
	let asked = hub.image(&mut app, 2);
	hub.answer(asked, Some("a-2.png"));
	frames_until(&mut app, "the next image's link", |app| {
		text(app, block).as_deref().map(str::trim_end) == Some("Look![](a-2.png)")
	});
}

/// An image the hub cannot keep fails alone: the one waiting behind it goes.
#[cfg(desktop)]
#[test]
fn an_image_that_fails_lets_the_next_one_go() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, _) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	let (block, _) = note_with_caret(&mut app);
	let hub = PlayedHub::replacing(&mut app);
	// The first is over the size limit, the second fails at the hub.
	assert!(paste_image(&mut app, clipboard_image(2400, true)));
	assert!(paste_image(&mut app, clipboard_image(8, false)));
	assert!(paste_image(&mut app, clipboard_image(9, false)));
	let asked = hub.image(&mut app, 1);
	assert_eq!(errors_shown(&app), 1);
	clear_toasts(&mut app);
	hub.answer(asked, None);
	let asked = hub.image(&mut app, 2);
	assert_eq!(errors_shown(&app), 1);
	hub.answer(asked, Some("a-1.png"));
	frames_until(&mut app, "the last image's link", |app| {
		text(app, block).as_deref().map(str::trim_end) == Some("Look![](a-1.png)")
	});
}

/// An image still waiting when Save As starts is not sent, and says so; the one
/// its hub kept is linked.
#[cfg(desktop)]
#[test]
fn an_image_waiting_when_save_as_starts_is_not_sent() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, _) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	let (block, _) = note_with_caret(&mut app);
	let hub = PlayedHub::replacing(&mut app);
	assert!(paste_image(&mut app, clipboard_image(8, false)));
	assert!(paste_image(&mut app, clipboard_image(9, false)));
	let asked = hub.image(&mut app, 1);
	let to = DialogResult::Save(Some(dir.path().join("kept.md")));
	answer(&mut app, Ask::SaveAs(block), &to);
	hub.answer(asked, Some("a-1.png"));
	frames_until(&mut app, "the error message", |app| errors_shown(app) == 1);
	settle(&mut app);
	assert_eq!(hub.images().len(), 1);
	let linked = "Look![](a-1.png)";
	assert_eq!(text(&app, block).as_deref().map(str::trim_end), Some(linked));
}

/// Runs edit command `command` where the keyboard is.
#[cfg(desktop)]
fn command(app: &mut Tern, command: stencil_ui::EditCommand) {
	app.ui
		.handle_input(stencil_ui::InputEvent::Command(command));
	deliver(app);
}

/// Types `typed` where the keyboard is.
#[cfg(desktop)]
fn type_in(app: &mut Tern, typed: &str) {
	app.ui
		.handle_input(stencil_ui::InputEvent::Text(typed.into()));
	deliver(app);
}

/// The hub's answer to image number `n` names it `a-<n>.png`; runs frames until
/// block `block`'s text is `want`.
#[cfg(desktop)]
fn answered(app: &mut Tern, hub: &PlayedHub, n: usize, block: u64, want: &str) {
	let asked = hub.image(app, n);
	hub.answer(asked, Some(&format!("a-{n}.png")));
	frames_until(app, "the link", |app| {
		text(app, block).as_deref().map(str::trim_end) == Some(want)
	});
}

/// Images go in where they were pasted, in that order, though the user typed
/// there and went on in another paragraph since; the caret stays with the user.
#[cfg(desktop)]
#[test]
fn an_image_goes_in_where_it_was_pasted() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, _) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	let (block, _) = note_with_caret(&mut app);
	let hub = PlayedHub::replacing(&mut app);
	assert!(paste_image(&mut app, clipboard_image(8, false)));
	assert!(paste_image(&mut app, clipboard_image(9, false)));
	type_in(&mut app, " here");
	press_enter(&mut app);
	type_in(&mut app, "Next");
	assert_eq!(text(&app, block).as_deref().map(str::trim_end), Some("Look here\n\nNext"));

	answered(&mut app, &hub, 1, block, "Look![](a-1.png) here\n\nNext");
	answered(&mut app, &hub, 2, block, "Look![](a-1.png)![](a-2.png) here\n\nNext");
	type_in(&mut app, " line");
	let want = "Look![](a-1.png)![](a-2.png) here\n\nNext line";
	assert_eq!(text(&app, block).as_deref().map(str::trim_end), Some(want));
}

/// An image pasted over selected text replaces it wherever the caret is by
/// then, and only while it is as it was.
#[cfg(desktop)]
#[test]
fn an_image_pasted_over_a_selection_replaces_what_was_selected() {
	use stencil_ui::EditCommand;
	for typed_over in [false, true] {
		let dir = tempfile::tempdir().expect("tmp");
		let (hub, _) = notes_hub(dir.path());
		let (mut app, _) = window_on(&hub, dir.path());
		let (block, _) = note_with_caret(&mut app);
		let hub = PlayedHub::replacing(&mut app);
		for _ in 0..2 {
			command(&mut app, EditCommand::MoveLeft { extend: true });
		}
		assert!(paste_image(&mut app, clipboard_image(8, false)));
		if typed_over {
			type_in(&mut app, "st");
			answered(&mut app, &hub, 1, block, "Lo![](a-1.png)st");
			type_in(&mut app, "!");
			assert_eq!(text(&app, block).as_deref().map(str::trim_end), Some("Lo![](a-1.png)st!"));
		} else {
			// To the selection's start, then before the `o`.
			for _ in 0..2 {
				command(&mut app, EditCommand::MoveLeft { extend: false });
			}
			answered(&mut app, &hub, 1, block, "Lo![](a-1.png)");
			type_in(&mut app, "!");
			assert_eq!(text(&app, block).as_deref().map(str::trim_end), Some("L!o![](a-1.png)"));
		}
	}
}

/// Paste held while the host is slow stops at an error message once the images
/// waiting fill their budget; the next one goes once there is room.
#[cfg(desktop)]
#[test]
fn images_pasted_faster_than_their_host_takes_them_are_refused() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, _) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	let (block, _) = note_with_caret(&mut app);
	let hub = PlayedHub::replacing(&mut app);
	// Four of these fit, as pixels and as PNGs.
	let image = clipboard_image(1400, true);
	for _ in 0..4 {
		assert!(paste_image(&mut app, image.clone()));
	}
	assert_eq!(errors_shown(&app), 0);
	for _ in 0..3 {
		clear_toasts(&mut app);
		assert!(paste_image(&mut app, image.clone()));
		assert_eq!(errors_shown(&app), 1);
	}
	assert_eq!(app.files.note_images.len(), 4);
	clear_toasts(&mut app);
	answered(&mut app, &hub, 1, block, "Look![](a-1.png)");
	assert!(paste_image(&mut app, image));
	assert_eq!(errors_shown(&app), 0);
	assert_eq!(app.files.note_images.len(), 4);
}

/// A note closed before the answer gets no link and no other block does; its
/// images still waiting are not sent, and another note's are.
#[cfg(desktop)]
#[test]
fn a_note_closed_before_the_answer_gets_no_image() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, _) = notes_hub(dir.path());
	let (mut app, file) = window_on(&hub, dir.path());
	let (other, _) = note_with_caret(&mut app);
	let (block, _) = note_with_caret(&mut app);
	let hub = PlayedHub::replacing(&mut app);
	assert!(paste_image(&mut app, clipboard_image(8, false)));
	assert!(paste_image(&mut app, clipboard_image(9, false)));
	let asked = hub.image(&mut app, 1);
	assert!(close_pane(&mut app, block));
	editor_host::paste_image_with(&mut app, other, clipboard_image(10, false));
	hub.answer(asked, Some("a-1.png"));

	let asked = hub.image(&mut app, 2);
	assert_eq!(hub.images()[1].1, 10, "the closed note's second image is not sent");
	assert_eq!(text(&app, other).as_deref().map(str::trim_end), Some("Look"));
	assert_eq!(text(&app, file).as_deref().map(str::trim_end), Some(""));
	assert_eq!(errors_shown(&app), 0);
	hub.answer(asked, Some("b-1.png"));
	frames_until(&mut app, "the other note's link", |app| {
		text(app, other).as_deref().map(str::trim_end) == Some("Look![](b-1.png)")
	});
}

/// Counts the PNG encodings of the thread it is the subscriber of.
#[cfg(desktop)]
struct EncodingsHere(Arc<AtomicU64>);

#[cfg(desktop)]
impl tracing::Subscriber for EncodingsHere {
	fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
		metadata.is_span() && metadata.name() == "encode_png"
	}

	fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
		self.0.fetch_add(1, Ordering::Relaxed);
		tracing::span::Id::from_u64(1)
	}

	fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

	fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

	fn event(&self, _: &tracing::Event<'_>) {}

	fn enter(&self, _: &tracing::span::Id) {}

	fn exit(&self, _: &tracing::span::Id) {}
}

/// A pasted image is encoded on another thread than the window's.
#[cfg(desktop)]
#[test]
fn a_pasted_image_is_encoded_off_the_windows_thread() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, _) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	note_with_caret(&mut app);
	let hub = PlayedHub::replacing(&mut app);
	let here = Arc::new(AtomicU64::new(0));
	tracing::subscriber::with_default(EncodingsHere(Arc::clone(&here)), || {
		// Counted on this thread. First, as tracing asks only the first thread
		// to reach the span whether anyone listens to it.
		let dot = [stencil_color::Rgba8::new(0, 0, 0, 255)];
		stencil_image::encode_png(1, 1, &dot, std::io::sink()).expect("a PNG");
		assert_eq!(here.load(Ordering::Relaxed), 1);

		assert!(paste_image(&mut app, clipboard_image(8, false)));
		hub.image(&mut app, 1);
		assert_eq!(here.load(Ordering::Relaxed), 1);
	});
}

/// A note showing its Markdown source, or one this window may not change,
/// refuses a pasted image with an error message.
#[test]
fn a_note_in_source_or_read_only_refuses_a_pasted_image() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, notes) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	let (block, _) = note_with_caret(&mut app);
	let refuses = |app: &mut Tern| {
		crate::view::stage::focus_grid(app);
		assert!(paste_image(app, clipboard_image(8, false)));
		assert_eq!(errors_shown(app), 1);
		assert_eq!(text(app, block).as_deref().map(str::trim_end), Some("Look"));
	};
	app.session.set_file_mode(block, Mode::Source);
	app.render();
	refuses(&mut app);

	clear_toasts(&mut app);
	app.session.set_file_mode(block, Mode::Rendered);
	app.render();
	let doc = app.files.doc_of_block(block).expect("its document");
	let shown = Rc::clone(doc.text.as_ref().expect("its text"));
	shown.borrow_mut().meta.read_only = Some(String::from("view only"));
	refuses(&mut app);
	for _ in 0..20 {
		frame(&mut app);
		thread::sleep(Duration::from_millis(5));
	}
	assert!(pngs_in(&notes).is_empty());
}

/// Drops `files` of this machine on the middle of block `block`.
fn drop_on(app: &mut Tern, block: u64, files: &[PathBuf]) {
	use stencil_ui::{DragData, DragOps, DropOp, InputEvent};
	frame(app);
	let pane = app.stage.pane_root(block).expect("the block's view");
	let stencil_math::Vec2 { x, y } = app.ui.rect(pane).raw().center();
	let data = DragData { files: files.to_vec(), ..DragData::default() };
	let (kinds, allowed, mods) = (data.kinds(), DragOps::ALL, Modifiers::default());
	app.ui
		.handle_input(InputEvent::DragEnter { x, y, kinds, allowed, mods });
	deliver(app);
	app.ui
		.handle_input(InputEvent::Drop { x, y, data, op: DropOp::Copy });
	deliver(app);
}

/// Writes a small PNG at each of `files`.
fn write_pngs(files: &[PathBuf]) {
	for path in files {
		let pixels = [stencil_color::Rgba8::new(40, 120, 220, 255); 400];
		let out = std::fs::File::create(path).expect("a file");
		stencil_image::encode_png(20, 20, &pixels, out).expect("a PNG");
	}
}

/// Images dropped on a note or a Markdown file of this machine show from
/// where they are, in order, whatever their names hold; nothing is copied.
#[cfg(unix)]
#[test]
fn dropped_images_show_from_where_they_are() {
	for in_note in [true, false] {
		let dir = tempfile::tempdir().expect("tmp");
		let root = dunce::canonicalize(dir.path()).expect("canonical");
		let (hub, notes) = notes_hub(&root);
		let (mut app, file) = window_on(&hub, &root);
		let pictures = root.join("pictures");
		std::fs::create_dir(&pictures).expect("a folder");
		let names = ["a#1?.png", "100%25 (b) [c].png"];
		let files = names.map(|name| pictures.join(name));
		write_pngs(&files);
		let (block, folder) = if in_note {
			(note_with_caret(&mut app).0, pictures.display().to_string())
		} else {
			loaded_in(&mut app, file);
			(file, String::from("pictures"))
		};

		drop_on(&mut app, block, &files);
		frames_until(&mut app, "the dropped images", |app| {
			let shown = images_shown(app);
			shown.len() == 2 && shown.iter().all(|(_, state)| *state == "drawn")
		});
		let links = stencil_markdown::targets(&text(&app, block).expect("its text"));
		let named = ["a%231%3F.png", "100%2525 (b) [c].png"].map(|name| format!("{folder}/{name}"));
		assert_eq!(links, named);
		assert!(!notes.exists() || pngs_in(&notes).is_empty());
		assert!(pngs_in(&root).is_empty());
		assert_eq!(pngs_in(&pictures).len(), 2);
		assert_eq!(errors_shown(&app), 0);
	}
}

/// A note on another host takes no image of this machine, nor what is dropped
/// with it, and says so; other files, and images dropped on a Markdown file
/// there, become links as before.
#[test]
fn a_note_on_another_host_refuses_dropped_images() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, notes) = notes_hub(dir.path());
	let (mut app, file) = window_on(&hub, dir.path());
	let (note, _) = note_with_caret(&mut app);
	loaded_in(&mut app, file);
	let host = app.session.stage_host("me@devbox").expect("a host");
	for block in [note, file] {
		app.session
			.pane_mut(block)
			.and_then(Pane::file_mut)
			.expect("a file block")
			.file
			.host = host;
	}
	let (image, paper) = (PathBuf::from("/shots/a.png"), PathBuf::from("/shots/paper.pdf"));

	drop_on(&mut app, note, &[paper.clone(), image.clone()]);
	assert_eq!(errors_shown(&app), 1);
	assert_eq!(text(&app, note).as_deref().map(str::trim_end), Some("Look"));
	assert!(pngs_in(&notes).is_empty());

	clear_toasts(&mut app);
	drop_on(&mut app, note, &[paper]);
	drop_on(&mut app, file, &[image]);
	assert_eq!(errors_shown(&app), 0);
	let links = |block| stencil_markdown::targets(&text(&app, block).expect("its text"));
	assert_eq!(links(note), ["/shots/paper.pdf"]);
	assert_eq!(links(file), ["/shots/a.png"]);
}

/// Types ` /image` at the caret, which opens the slash menu on **Image**.
fn type_slash_image(app: &mut Tern) {
	for text in [" ", "/image"] {
		app.ui
			.handle_input(stencil_ui::InputEvent::Text(text.into()));
		deliver(app);
	}
	frame(app);
}

/// Presses Enter, which chooses the slash menu's entry.
fn press_enter(app: &mut Tern) {
	app.ui.handle_input(stencil_ui::InputEvent::KeyDown {
		key:      stencil_ui::Key::Enter,
		mods:     Modifiers::default(),
		repeat:   false,
		physical: Default::default(),
	});
	deliver(app);
}

/// Answers the one open dialog with `files` (none: Cancel).
fn pick(app: &mut Tern, files: &[PathBuf]) {
	let [id] = app.system.dialogs().collect::<Vec<_>>()[..] else {
		panic!("one file dialog");
	};
	let picked = DialogResult::Open { files: files.to_vec(), blobs: Vec::new() };
	stencil_window::system::answer_dialog(app, id, picked);
	deliver(app);
}

/// The slash menu's Image links each picked file at the caret, by full path in
/// a note and relative to a Markdown file; Cancel changes nothing.
#[cfg(unix)]
#[test]
fn images_picked_from_the_slash_menu_are_linked_at_the_caret() {
	for in_note in [true, false] {
		let dir = tempfile::tempdir().expect("tmp");
		let root = dunce::canonicalize(dir.path()).expect("canonical");
		let (hub, notes) = notes_hub(&root);
		let (mut app, file) = window_on(&hub, &root);
		let pictures = root.join("pictures");
		std::fs::create_dir(&pictures).expect("a folder");
		let files = ["a#1.png", "b.png"].map(|name| pictures.join(name));
		write_pngs(&files);
		let (block, folder) = if in_note {
			(note_with_caret(&mut app).0, pictures.display().to_string())
		} else {
			loaded_in(&mut app, file);
			crate::view::stage::focus_grid(&mut app);
			app.ui
				.handle_input(stencil_ui::InputEvent::Text("Look".into()));
			deliver(&mut app);
			(file, String::from("pictures"))
		};

		type_slash_image(&mut app);
		press_enter(&mut app);
		pick(&mut app, &files);
		let want = ["a#1", "b"].map(|alt| (alt.to_owned(), "drawn"));
		frames_until(&mut app, "the picked images", |app| images_shown(app) == want);
		let linked = format!("Look ![a#1]({folder}/a%231.png)![b]({folder}/b.png)");
		assert_eq!(text(&app, block).as_deref().map(str::trim_end), Some(linked.as_str()));
		assert!(!notes.exists() || pngs_in(&notes).is_empty());

		type_slash_image(&mut app);
		press_enter(&mut app);
		let state = |app: &Tern| {
			let doc = app.files.doc_of_block(block).and_then(|d| d.text.clone());
			(text(app, block), doc.expect("its document").borrow().version)
		};
		let before = state(&app);
		pick(&mut app, &[]);
		assert_eq!(state(&app), before);
		assert_eq!(errors_shown(&app), 0);
	}
}

/// On another host no dialog of this machine's files opens, in a note or a
/// Markdown file: an image goes in whose path the user types.
#[test]
fn a_file_on_another_host_takes_an_image_by_a_typed_path() {
	for in_note in [true, false] {
		let dir = tempfile::tempdir().expect("tmp");
		let (hub, _) = notes_hub(dir.path());
		let (mut app, file) = window_on(&hub, dir.path());
		let block = if in_note {
			note_with_caret(&mut app).0
		} else {
			loaded_in(&mut app, file);
			crate::view::stage::focus_grid(&mut app);
			file
		};
		type_slash_image(&mut app);
		let host = app.session.stage_host("me@devbox").expect("a host");
		app.session
			.pane_mut(block)
			.and_then(Pane::file_mut)
			.expect("a file block")
			.file
			.host = host;
		frame(&mut app);
		press_enter(&mut app);
		assert_eq!(app.system.dialogs().count(), 0);
		assert_eq!(errors_shown(&app), 0);
		assert!(text(&app, block).expect("its text").contains("![]("));
	}
}

/// A note closed while the dialog is open takes no link, and says nothing.
#[test]
fn a_note_closed_while_images_are_picked_gets_no_link() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, _) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	let (block, id) = note_with_caret(&mut app);
	type_slash_image(&mut app);
	press_enter(&mut app);
	assert!(close_pane(&mut app, block));
	pick(&mut app, &[dir.path().join("a.png")]);
	frame(&mut app);
	assert_eq!(errors_shown(&app), 0);
	reopen_last_note(&mut app);
	let shown = app.session.blocks_showing(&FileRef::note(LOCAL, &id));
	let [again] = shown[..] else {
		panic!("the note in one block");
	};
	loaded_in(&mut app, again);
	let text = text(&app, again).expect("its text");
	assert!(text.starts_with("Look") && !text.contains("a.png"), "{text:?}");
}

/// A note switched to its source while the dialog is open takes no link, and
/// says so.
#[test]
fn a_note_in_source_gets_no_picked_image() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, _) = notes_hub(dir.path());
	let (mut app, _) = window_on(&hub, dir.path());
	let (block, _) = note_with_caret(&mut app);
	type_slash_image(&mut app);
	press_enter(&mut app);
	editor_host::mode(&mut app, block, Mode::Source);
	frame(&mut app);
	let before = text(&app, block);
	pick(&mut app, &[dir.path().join("a.png")]);
	assert_eq!(errors_shown(&app), 1);
	assert_eq!(text(&app, block), before);
}

/// The dialog takes several files, of types a link shows as an image.
#[test]
fn the_image_dialog_offers_the_types_tern_shows() {
	let dialog = crate::view::canvas::image_dialog();
	assert!(dialog.multiple);
	let [images] = &dialog.filters[..] else {
		panic!("one kind of file");
	};
	for ext in &images.extensions {
		let name = format!("a.{ext}");
		assert!(stencil_editor::markdown::is_image(Path::new(&name)), "{name}");
	}
	for ext in ["png", "jpg", "svg"] {
		assert!(images.extensions.iter().any(|e| e == ext), "{ext}");
	}
}

/// A Markdown file's pasted image is saved beside it and linked; its source
/// view takes none and says nothing.
#[test]
fn an_image_pasted_into_a_markdown_file_is_saved_beside_it() {
	let dir = tempfile::tempdir().expect("tmp");
	let (hub, notes) = notes_hub(dir.path());
	let (mut app, block) = window_on(&hub, dir.path());
	loaded_in(&mut app, block);
	crate::view::stage::focus_grid(&mut app);
	assert!(paste_markdown_image(&mut app, clipboard_image(8, false)));
	deliver(&mut app);
	let linked = "![](block-1.png)";
	assert_eq!(text(&app, block).as_deref().map(str::trim_end), Some(linked));
	assert_eq!(pngs_in(dir.path()), ["block-1.png"]);

	app.session.set_file_mode(block, Mode::Source);
	app.render();
	crate::view::stage::focus_grid(&mut app);
	paste_markdown_image(&mut app, clipboard_image(8, false));
	deliver(&mut app);
	assert_eq!(text(&app, block).as_deref().map(str::trim_end), Some(linked));
	assert_eq!(pngs_in(dir.path()), ["block-1.png"]);
	assert_eq!(errors_shown(&app), 0);
	assert!(!notes.exists() || pngs_in(&notes).is_empty());
}

/// A Linux host's path a Windows client folded keeps `/`, so the host
/// opens that file rather than a new, empty one named with `\`.
#[test]
fn remote_paths_fold_with_slashes() {
	assert_eq!(fold_posix(r"/home/me/proj\src\main.rs"), "/home/me/proj/src/main.rs");
	assert_eq!(fold_posix(r"\home\me\proj\..\notes.md"), "/home/me/notes.md");
	assert_eq!(fold_posix("/home/me/./a/../../.."), "/");
	assert_eq!(fold_posix("~/src/../notes.md"), "~/notes.md");
	// Above the host's home: its hub expands `~` first.
	assert_eq!(fold_posix("~/../file"), "~/../file");
	assert_eq!(fold_posix(r"~\a\..\..\file"), "~/../file");
	assert_eq!(fold_posix("/~/../file"), "/file");
}

/// Runs what an edit made straight on a code view emitted, as the window does
/// after an input event.
fn deliver(app: &mut Tern) {
	app.ui.drain_work();
	app.drain_deferred();
}

struct Reply {
	text:  &'static str,
	calls: Arc<AtomicUsize>,
}

impl Reply {
	fn new(text: &'static str) -> Self {
		Self { text, calls: Arc::new(AtomicUsize::new(0)) }
	}

	fn counted(text: &'static str, calls: Arc<AtomicUsize>) -> Self {
		Self { text, calls }
	}
}

impl PredictProvider for Reply {
	fn name(&self) -> &str {
		"reply"
	}

	fn predict(
		&self,
		_req: &PredictRequest,
		cancel: &AtomicBool,
	) -> Result<Vec<String>, PredictError> {
		self.calls.fetch_add(1, Ordering::SeqCst);
		if cancel.load(Ordering::Relaxed) {
			return Err(PredictError::Cancelled);
		}
		Ok(vec![self.text.to_owned()])
	}
}

struct Blocking {
	started: flume::Sender<()>,
	release: flume::Receiver<()>,
}

impl Blocking {
	fn new() -> (Self, flume::Receiver<()>, flume::Sender<()>) {
		let (started, started_rx) = flume::unbounded();
		let (release_tx, release) = flume::unbounded();
		(Self { started, release }, started_rx, release_tx)
	}
}

impl PredictProvider for Blocking {
	fn name(&self) -> &str {
		"blocking"
	}

	fn predict(
		&self,
		_req: &PredictRequest,
		cancel: &AtomicBool,
	) -> Result<Vec<String>, PredictError> {
		let _ = self.started.send(());
		if self.release.recv_timeout(Duration::from_secs(5)).is_err() {
			return Err(PredictError::Http(String::from("release timed out")));
		}
		if cancel.load(Ordering::Relaxed) {
			return Err(PredictError::Cancelled);
		}
		Ok(vec![String::from(" + 1")])
	}
}

fn code_fixture(dir: &Path, name: &str, contents: &str) -> (Tern, u64, stencil_code::CodeHandle) {
	code_fixture_in_mode(dir, name, contents, None)
}

fn code_fixture_in_mode(
	dir: &Path,
	name: &str,
	contents: &str,
	mode: Option<Mode>,
) -> (Tern, u64, stencil_code::CodeHandle) {
	let hub = hub();
	let (mut app, _) = window_on(&hub, dir);
	app.session.settings.files.edit_predictions = true;
	let file = file_in(dir, name, contents);
	let id = open(&mut app, Open::new(file, Where::Beside)).expect("the block");
	until(&mut app, "loaded text", |app| text(app, id).as_deref() == Some(contents));
	if let Some(mode) = mode {
		app.session.set_file_mode(id, mode);
		app.render();
	}
	until(&mut app, "code view", |app| {
		super::views::code_handle(app, id)
			.and_then(|code| code.view(&app.ui))
			.is_some()
	});
	let code = super::views::code_handle(&app, id).expect("code view");
	code
		.with(&mut app.ui, |ui, view, doc| {
			view.focus(ui);
			view.set_caret(ui, doc, doc.text.len());
		})
		.expect("mounted code view");
	(app, id, code)
}

/// A pause in typing asks the configured provider for a prediction and shows
/// its ghost text; the selection change each edit emits for its own caret
/// must not cancel the debounce, while moving the caret still does.
#[test]
fn typing_pause_shows_ghost_text_until_the_caret_moves() {
	use stencil_ui::EditCommand;

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, id, code) = code_fixture(dir.path(), "sum.rs", "let total = ");
	app.files
		.predict
		.set_provider(Some(Arc::new(Reply::new(" + 1"))));

	// Typing schedules a debounced prediction for the caret it leaves.
	code.type_text(&mut app.ui, "1");
	deliver(&mut app);
	assert_eq!(text(&app, id).as_deref(), Some("let total = 1"));
	assert!(code.view(&app.ui).is_some_and(|view| !view.has_ghost()));
	assert!(app.files.predict.has_pending());
	let typed_at = app.ui.now;
	app.ui.update(typed_at + DEBOUNCE_MS + 1.0);
	crate::view::stage::tick(&mut app);
	let deadline = Instant::now() + Duration::from_secs(5);
	loop {
		if code
			.view(&app.ui)
			.is_some_and(|view| view.ghost_text() == Some(" + 1"))
		{
			break;
		}
		assert!(Instant::now() < deadline, "no ghost text after the typing pause");
		crate::view::stage::tick(&mut app);
		thread::sleep(Duration::from_millis(5));
	}

	// A caret move before the pause elapses cancels the scheduled request.
	code.command(&mut app.ui, EditCommand::MoveLeft { extend: false });
	deliver(&mut app);
	assert!(code.view(&app.ui).is_some_and(|view| !view.has_ghost()));
	code.type_text(&mut app.ui, "2");
	deliver(&mut app);
	assert!(app.files.predict.has_pending());
	let typed_at = app.ui.now;
	code.command(&mut app.ui, EditCommand::MoveLeft { extend: false });
	deliver(&mut app);
	assert!(!app.files.predict.has_pending());
	app.ui.update(typed_at + DEBOUNCE_MS + 1.0);
	crate::view::stage::tick(&mut app);
	assert!(!app.files.predict.has_pending());
	assert!(code.view(&app.ui).is_some_and(|view| !view.has_ghost()));
}

/// An edit that keeps a ghost suggestion on screen (accepting one word or
/// typing through its prefix) leaves the rest of the suggestion alone instead
/// of asking the provider for a replacement once the pause elapses.
#[test]
fn ghost_preserving_edits_keep_the_suggestion_past_the_pause() {
	use stencil_ui::{EditCommand, InputEvent};

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, id, code) = code_fixture(dir.path(), "sum.rs", "let total = ");
	app.files
		.predict
		.set_provider(Some(Arc::new(Reply::new("alpha beta"))));

	// Type, wait out the pause, and let the ghost suggestion land.
	code.type_text(&mut app.ui, "1");
	deliver(&mut app);
	let typed_at = app.ui.now;
	app.ui.update(typed_at + DEBOUNCE_MS + 1.0);
	crate::view::stage::tick(&mut app);
	let deadline = Instant::now() + Duration::from_secs(5);
	loop {
		if code
			.view(&app.ui)
			.is_some_and(|view| view.ghost_text() == Some("alpha beta"))
		{
			break;
		}
		assert!(Instant::now() < deadline, "no ghost text after the typing pause");
		crate::view::stage::tick(&mut app);
		thread::sleep(Duration::from_millis(5));
	}

	// Accepting one word keeps the remainder without scheduling a request.
	code.command(&mut app.ui, EditCommand::MoveWordRight { extend: false });
	deliver(&mut app);
	assert_eq!(text(&app, id).as_deref(), Some("let total = 1alpha"));
	assert_eq!(code.view(&app.ui).and_then(|view| view.ghost_text()), Some(" beta"));
	assert!(!app.files.predict.has_pending());
	let typed_at = app.ui.now;
	app.ui.update(typed_at + DEBOUNCE_MS + 1.0);
	crate::view::stage::tick(&mut app);
	assert_eq!(code.view(&app.ui).and_then(|view| view.ghost_text()), Some(" beta"));

	// Typing through the prefix keeps shrinking the same suggestion.
	app.ui.handle_input(InputEvent::Text(" ".into()));
	deliver(&mut app);
	assert_eq!(text(&app, id).as_deref(), Some("let total = 1alpha "));
	assert_eq!(code.view(&app.ui).and_then(|view| view.ghost_text()), Some("beta"));
	assert!(!app.files.predict.has_pending());
	let typed_at = app.ui.now;
	app.ui.update(typed_at + DEBOUNCE_MS + 1.0);
	crate::view::stage::tick(&mut app);
	assert_eq!(code.view(&app.ui).and_then(|view| view.ghost_text()), Some("beta"));
}

/// A window with a remote host whose files a daemon in this process serves,
/// and the host's shell pane, the focused one.
#[cfg(all(desktop, unix))]
fn window_on_a_host(dir: &Path) -> (Tern, u64) {
	use crate::daemon::client::Client;
	let socket = crate::daemon::private_socket(dir);
	let path = socket.clone();
	stencil_thread::Builder::new("tern-daemon", stencil_thread::Qos::User)
		.spawn(move || crate::daemon::serve(&path))
		.expect("spawn");
	let deadline = Instant::now() + Duration::from_secs(5);
	// The first connection to a new daemon gets ids from 1; any later one's,
	// as this window's, are past 2^32.
	let _first = loop {
		match Client::connect_to(&socket) {
			Ok(attached) => break attached,
			Err(error) => assert!(Instant::now() < deadline, "no daemon: {error}"),
		}
		thread::sleep(Duration::from_millis(5));
	};
	let (client, welcome) = Client::connect_to(&socket).expect("a second connection");
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, dir.to_path_buf(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	let host = app
		.session
		.attach_client("box", client, welcome)
		.expect("the host attaches");
	app.session.switch_host(host);
	super::bind::link_hosts(&mut app);
	app.render();
	let pane = app.session.focus_id().expect("the host's pane");
	assert_eq!(crate::session::hosts::host_of(pane), host);
	assert!(app.files.reaches(host));
	(app, pane)
}

/// Host `event` as the window hands it over: to the extensions, then the
/// document.
#[cfg(all(desktop, unix))]
fn send(app: &mut Tern, event: Event) {
	let event = <Tern as stencil_window::App>::extensions::<Tern>()
		.host_event(None, stencil_window::Lent::new(app), event)
		.expect_err("no extension keeps input");
	if let Some(input) = stencil_window::translate(event) {
		app.ui.handle_input(input);
	}
	app.drain_deferred();
}

#[cfg(all(desktop, unix))]
const NONE: Modifiers = Modifiers {
	shift:     false,
	secondary: false,
	alt:       false,
	primary:   false,
	alt_right: false,
};

/// The `clicks`-th primary mouse press in a row, at `pos`.
#[cfg(all(desktop, unix))]
const fn down(pos: Vec2, clicks: u32, mods: Modifiers) -> Event {
	Event::PointerDown { pos, button: PointerButton::Primary, clicks, pointer: Pointer::MOUSE, mods }
}

#[cfg(all(desktop, unix))]
const fn up(pos: Vec2, mods: Modifiers) -> Event {
	Event::PointerUp { pos, button: PointerButton::Primary, pointer: Pointer::MOUSE, mods }
}

#[cfg(all(desktop, unix))]
const fn moved(pos: Vec2, mods: Modifiers) -> Event {
	Event::PointerMove { pos, pressed: false, pointer: Pointer::MOUSE, mods }
}

#[cfg(all(desktop, unix))]
const fn key_down(key: Key) -> Event {
	Event::Key {
		key,
		code: stencil_ui::Code::Unidentified,
		unshifted: None,
		chars: String::new(),
		mods: NONE,
		repeat: false,
		down: true,
	}
}

#[cfg(all(desktop, unix))]
fn preedit(text: &str) -> Event {
	Event::Preedit { text: text.to_owned(), cursor: None }
}

/// The window's browser block and its page.
#[cfg(all(desktop, unix))]
fn browser_page(app: &Tern) -> (u64, stencil_ui::NodeId) {
	let mut panes = app.session.panes.iter();
	let block = panes
		.find(|p| p.page().is_some())
		.expect("the browser block")
		.id;
	let page = crate::view::browser::web(app, block).and_then(|web| web.page(&app.ui));
	(block, page.expect("its page"))
}

/// The host reports that `page` took the keyboard.
#[cfg(all(desktop, unix))]
fn page_focused(app: &mut Tern, page: stencil_ui::NodeId) {
	let focus = stencil_webview::WebEvent::Focus(true);
	assert!(stencil_webview::deliver(&mut app.ui, page, focus));
	app.drain_deferred();
}

/// A link to an HTML file on a remote host opens its page there, as one on
/// this machine does: written as a `file:` address or from the host's home,
/// and a second time in the same block. A link to a line opens the source.
#[cfg(all(desktop, unix))]
#[test]
fn a_link_to_a_remote_page_opens_in_a_browser_block_on_its_host() {
	use crate::session::hosts::host_of;

	let dir = tempfile::tempdir().expect("tmp");
	let dir = dir.path().canonicalize().expect("canonical");
	let path = dir.join("page.html");
	std::fs::write(&path, "<h1>hi</h1>").expect("fixture");
	let url = stencil_os::path::file_url(&path).expect("absolute");
	let (mut app, pane) = window_on_a_host(&dir);
	let follow = |app: &mut Tern, link: &str| {
		let origin = crate::view::LinkOrigin::InApp;
		crate::view::follow_link(app, pane, link, Modifiers::default(), true, origin);
		app.session.focus_id().expect("a block")
	};

	let page = follow(&mut app, &url);
	until(&mut app, "browser block", |app| app.session.browser_showing(&url) == Some(page));
	assert_eq!(host_of(page), host_of(pane));
	assert_eq!(follow(&mut app, &url), page, "the block already showing it");

	let source = follow(&mut app, &format!("{url}#L1"));
	until(&mut app, "source", |app| app.files.doc_of_block(source).is_some());
	assert!(app.session.pane(source).and_then(Pane::file).is_some());

	app.session.close_pane(page);
	let home = crate::session::home_dir().canonicalize().expect("a home");
	let up = "../".repeat(home.components().count() - 1);
	let rooted = path.strip_prefix("/").expect("rooted").display();
	let page = follow(&mut app, &format!("~/{up}{rooted}"));
	until(&mut app, "page under the home", |app| app.session.browser_showing(&url) == Some(page));
}

/// An HTML file opened over a pane, as the phone opens files, goes back to
/// that pane from its browser block.
#[test]
fn a_page_opened_over_a_pane_goes_back_to_it() {
	use crate::view::phone_nav;

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, under) = window_on(&hub(), dir.path());
	assert!(phone_nav::crumbs(&app, under).is_empty());
	let file = file_in(dir.path(), "page.html", "<h1>hi</h1>");
	let page = open_from(&mut app, Open::new(file, Where::Over(under)), plugins::Origin::Link)
		.block()
		.expect("page");
	until(&mut app, "browser block", |app| {
		app.session.pane(page).is_some_and(|p| p.page().is_some())
	});
	assert_eq!(phone_nav::crumbs(&app, page).len(), 1);
	phone_nav::pop(&mut app, page, 1);
	assert!(app.session.pane(page).is_none());
	assert_eq!(app.session.focus_id(), Some(under));
}

/// Three fingers on the trackpad moving `dy` points, or lifting.
#[cfg(all(desktop, unix))]
fn fingers(app: &mut Tern, dy: f64, phase: ScrollPhase) {
	send(app, Event::FingerSwipe { pos: Vec2::new(640.0, 400.0), dx: 0.0, dy, phase });
}

/// Three fingers swiping down to the tab peek, not lifted yet.
#[cfg(all(desktop, unix))]
fn swiping(app: &mut Tern) {
	fingers(app, 0.0, ScrollPhase::Began);
	fingers(app, 300.0, ScrollPhase::Changed);
}

/// A discrete three-finger swipe `direction` over the window's page, whose
/// history goes back or not.
#[cfg(all(desktop, unix))]
fn swipe_page(app: &mut Tern, direction: SwipeDirection, back: bool) {
	let (_, page) = browser_page(app);
	let history = |app: &mut Tern, back| {
		let event = stencil_webview::WebEvent::History { back, forward: false };
		assert!(stencil_webview::deliver(&mut app.ui, page, event));
		app.drain_deferred();
	};
	history(app, back);
	let pos = app.ui.rect(page).raw().center();
	send(app, Event::Swipe { pos, direction });
	history(app, false);
}

/// Two fingers scrolling: a third touch is a palm, not a swipe.
#[cfg(all(desktop, unix))]
fn scrolled(app: &mut Tern) {
	for (dy, phase) in [(-10.0, ScrollPhase::Began), (0.0, ScrollPhase::Ended)] {
		send(app, Event::Scroll {
			pos: Vec2::new(640.0, 400.0),
			dx: 0.0,
			dy,
			precise: true,
			phase,
			momentum: ScrollPhase::None,
			mods: NONE,
		});
	}
}

/// ⌘-presses the path on `pane`'s top row, which waits for the host's answer;
/// where it is.
#[cfg(all(desktop, unix))]
fn press_path(app: &mut Tern, pane: u64, what: &str) -> Vec2 {
	const LINK: Modifiers = Modifiers { primary: true, ..NONE };
	app.session.focus(pane);
	app.render();
	// The frame that measures the grid's cells.
	stencil_window::Doc::tick(app, 16.0);
	stencil_window::update(app, 16.0);
	let cell = app
		.stage
		.grid(&app.ui, pane)
		.and_then(|grid| grid.cell_rect(&app.ui, 0, 1, 1))
		.expect("the first cell of the path");
	let at = Vec2::new(cell.x + 0.5, cell.center().y);
	send(app, down(at, 1, LINK));
	assert!(crate::view::termlinks::pending(app), "{what}: the click waits for the host");
	at
}

/// The block showing `file`.
#[cfg(all(desktop, unix))]
fn block_of(app: &Tern, file: &Path) -> Option<u64> {
	let mut panes = app.session.panes.iter();
	panes
		.find(|p| p.file().is_some_and(|f| f.file.path == file))
		.map(|p| p.id)
}

/// The id a remote host's daemon gave a pane or tab leads there from the
/// host's own output, whichever session it is in, and from the palette.
#[cfg(all(desktop, unix))]
#[test]
fn a_remote_panes_or_tabs_id_leads_to_it() {
	use crate::{
		session::hosts::native,
		view::{
			jump::Place,
			palette::{self, Scope},
		},
	};

	const LINK: Modifiers = Modifiers { primary: true, ..NONE };
	let dir = tempfile::tempdir().expect("tmp");
	let dir = dir.path().canonicalize().expect("canonical");
	let (mut app, pane) = window_on_a_host(&dir);
	app.session.set_wake(stencil_thread::Wake::Noop);
	let first = app.session.tab().expect("a tab").id;
	app.session.new_space(Some(String::from("away")));
	let there = app.session.focus_id().expect("the new session's pane");
	let tab = app.session.tab().expect("its tab").id;
	assert_eq!(crate::session::hosts::host_of(there), crate::session::hosts::host_of(pane));

	app.session.focus(pane);
	app.stage.reclaim_terms(&mut app.session);
	let mut screen = stencil_term::Screen::new(200, 24);
	let ids = format!("({}) {}\r\n(4294967295999)", native(there), native(tab));
	screen.feed(ids.as_bytes());
	app.session.pane_mut(pane).expect("the pane").term = Some(stencil_term::Terminal::remote(
		screen,
		crate::session::tests::Played,
		&stencil_term::Inbox::new(),
	));
	let digits = native(there).to_string().len() as u16;
	for (row, col, goes) in [
		(0, 1, Some(Place::Pane(there))),
		(0, digits, Some(Place::Pane(there))),
		(0, digits + 4, Some(Place::Tab(tab))),
		// The bracket, and an id nothing has.
		(0, 0, None),
		(1, 3, None),
	] {
		app.session.focus(pane);
		app.render();
		stencil_window::Doc::tick(&mut app, 16.0);
		stencil_window::update(&mut app, 16.0);
		let cell = app
			.stage
			.grid(&app.ui, pane)
			.and_then(|grid| grid.cell_rect(&app.ui, row, col, 1))
			.expect("the cell");
		let at = cell.center();
		send(&mut app, moved(at, LINK));
		let link = crate::view::termlinks::state(&app);
		let shown = goes.map(|place| match place {
			Place::Pane(id) => ("pane", id),
			Place::Tab(id) => ("tab", id),
		});
		if let Some((kind, id)) = shown {
			assert_eq!((&link["kind"], &link["id"]), (&kind.into(), &id.into()));
		}
		assert_eq!(link["underlined"] == true, goes.is_some(), "row {row}, column {col}");
		assert_eq!(app.session.focus_id(), Some(pane), "pointing goes nowhere");
		send(&mut app, down(at, 1, LINK));
		send(&mut app, up(at, LINK));
		let focus = if goes.is_some() { there } else { pane };
		assert_eq!(app.session.focus_id(), Some(focus), "row {row}, column {col}");
	}

	// A link without a host counts on the host of the pane that printed it.
	app.session.focus(there);
	crate::view::open_url(&mut app, pane, &format!("tern://tab/{}", native(first)), NONE);
	assert_eq!(app.session.focus_id(), Some(pane));

	for scope in [Scope::All, Scope::Panes] {
		for id in [there, tab] {
			app.session.focus(pane);
			let query = native(id).to_string();
			let found = palette::find(&mut app, scope, &query);
			palette::run_found(&mut app, &found[0], &query);
			assert_eq!(app.session.focus_id(), Some(there), "{scope:?}: {query}");
		}
	}
	assert!(palette::find(&mut app, Scope::Panes, "4294967295999").is_empty());
}

/// A ⌘-click on a path a remote host has not answered about yet opens nothing
/// once the user did something else.
#[cfg(all(desktop, unix))]
#[test]
fn a_waiting_path_click_ends_at_the_next_press_or_key() {
	const LINK: Modifiers = Modifiers { primary: true, ..NONE };
	const AWAY: Vec2 = Vec2::new(2.0, 2.0);
	/// What is done, with the path at the point, while the click waits.
	type Then = fn(&mut Tern, Vec2);
	/// How a swipe the answer came during ends.
	type End = fn(&mut Tern);
	let cases: [(&str, Then, bool); 26] = [
		("nothing", |_, _| {}, true),
		(
			"a double click",
			|app, at| {
				send(app, up(at, LINK));
				send(app, down(at, 2, LINK));
			},
			true,
		),
		(
			"a double click crossing the edge of the path",
			|app, at| {
				send(app, up(at, LINK));
				send(app, down(Vec2::new(at.x - 1.0, at.y), 2, LINK));
			},
			false,
		),
		(
			"a modifier key",
			|app, _| send(app, key_down(Key::Other(stencil_ui::Code::ShiftLeft))),
			true,
		),
		("a preedit that ends", |app, _| send(app, preedit("")), true),
		(
			"scrolling",
			|app, pos| {
				let phase = stencil_platform::ScrollPhase::default();
				let (dx, dy, precise, momentum, mods) = (0.0, -40.0, true, phase, NONE);
				send(app, Event::Scroll { pos, dx, dy, precise, phase, momentum, mods });
			},
			true,
		),
		("a plain double press", |app, at| send(app, down(at, 2, NONE)), false),
		("a link click elsewhere", |app, _| send(app, down(AWAY, 1, LINK)), false),
		("a key", |app, _| send(app, key_down(Key::Char('a'))), false),
		("Edit > Paste", |app, _| send(app, Event::Command(stencil_ui::EditCommand::Paste)), false),
		("text without a key", |app, _| send(app, Event::Text("a".into())), false),
		("a preedit", |app, _| send(app, preedit("に")), false),
		("a menu item", |app, _| send(app, Event::Menu(String::from("settings"))), false),
		(
			"a drop",
			|app, _| {
				let data = stencil_platform::DragData::default();
				send(app, Event::Drop { pos: AWAY, data, op: stencil_platform::DropOp::Copy });
			},
			false,
		),
		(
			"a clicked notification",
			|app, _| {
				use stencil_window::system::{HasSystem as _, SystemEvent};
				let id = String::from("another app's");
				app.system_event(&SystemEvent::NotificationClicked { id, action: None });
			},
			false,
		),
		(
			"a discrete swipe",
			|app, pos| {
				send(app, Event::Swipe { pos, direction: SwipeDirection::Down });
				crate::view::peek::show(app, crate::view::peek::Level::Closed);
			},
			false,
		),
		(
			"a discrete swipe with no peek to close",
			|app, pos| send(app, Event::Swipe { pos, direction: SwipeDirection::Up }),
			true,
		),
		(
			"a discrete swipe with no other tab",
			|app, pos| send(app, Event::Swipe { pos, direction: SwipeDirection::Left }),
			true,
		),
		(
			"a discrete swipe taking a page back",
			|app, _| swipe_page(app, SwipeDirection::Left, true),
			false,
		),
		(
			"a discrete swipe over a page with no history",
			|app, _| swipe_page(app, SwipeDirection::Left, false),
			true,
		),
		(
			"three fingers swiping",
			|app, _| {
				swiping(app);
				fingers(app, 0.0, ScrollPhase::Ended);
				crate::view::peek::show(app, crate::view::peek::Level::Closed);
			},
			false,
		),
		(
			"a palm moving before a scroll",
			|app, _| {
				swiping(app);
				scrolled(app);
				fingers(app, 0.0, ScrollPhase::Ended);
				crate::view::peek::show(app, crate::view::peek::Level::Closed);
			},
			true,
		),
		(
			"a swipe with nowhere to go",
			|app, _| {
				fingers(app, 0.0, ScrollPhase::Began);
				fingers(app, -300.0, ScrollPhase::Changed);
				fingers(app, 0.0, ScrollPhase::Ended);
			},
			true,
		),
		(
			"a press no element gets, on a scrollbar",
			|app, _| {
				let [list, rows] = [(); 2].map(|()| app.ui.create(stencil_ui::Tag::Div));
				app.ui.set_style(
					list,
					"position:fixed;right:0;bottom:0;width:100px;height:100px;z-index:9999;overflow-y:\
					 auto",
				);
				app.ui.set_style(rows, "height:1000px");
				app.ui.append(list, rows);
				let body = app.ui.body();
				app.ui.append(body, list);
				let bar = Vec2::new(1276.0, 750.0);
				send(app, down(bar, 1, NONE));
				assert_eq!(app.ui.input().bar(), Some(list), "the press holds the scrollbar");
				send(app, up(bar, NONE));
				app.ui.remove(list);
			},
			false,
		),
		// The page's native view takes the press; its focus is all the app hears.
		(
			"a press in a web page",
			|app, _| {
				let (block, page) = browser_page(app);
				assert_ne!(app.session.focus_id(), Some(block), "the terminal has focus");
				page_focused(app, page);
				assert_eq!(app.session.focus_id(), Some(block), "the page's block has focus");
			},
			false,
		),
		// The page reports the focus Tern gives it the same way.
		(
			"a web page Tern focused, following the pointer",
			|app, at| {
				use stencil_webview::WebDocument as _;
				app.session.settings.focus_follows_mouse = true;
				app.session.window_focused = true;
				let (block, page) = browser_page(app);
				let root = app.stage.pane_root(block).expect("the block's pane");
				let over = app.ui.rect(root).raw().center();
				send(app, up(at, NONE));
				send(app, moved(over, NONE));
				assert_eq!(app.session.focus_id(), Some(block), "focus follows the pointer");
				crate::view::browser::sync(app);
				assert!(app.ui.web_slot(page).expect("its web view").focused, "Tern asked");
				page_focused(app, page);
				app.session.settings.focus_follows_mouse = false;
			},
			true,
		),
	];
	let dir = tempfile::tempdir().expect("tmp");
	let dir = dir.path().canonicalize().expect("canonical");
	let file = dir.join("a.txt");
	std::fs::write(&file, "a").expect("fixture");
	let (mut app, pane) = window_on_a_host(&dir);
	app.stage.reclaim_terms(&mut app.session);
	let mut screen = stencil_term::Screen::new(200, 24);
	screen.feed(b" ");
	screen.feed(file.display().to_string().as_bytes());
	app.session.pane_mut(pane).expect("the pane").term = Some(stencil_term::Terminal::remote(
		screen,
		crate::session::tests::Played,
		&stencil_term::Inbox::new(),
	));
	app.session
		.new_browser("https://example.com/", Where::Beside);
	let mut wrong = Vec::new();
	for (what, then, opens) in cases {
		let at = press_path(&mut app, pane, what);
		then(&mut app, at);
		// Over the path again, whose answer is still to come.
		send(&mut app, up(at, LINK));
		send(&mut app, moved(at, LINK));
		assert!(crate::view::termlinks::pending(&app), "{what}: the host has not answered");
		until(&mut app, "the host's answer", |app| !crate::view::termlinks::pending(app));
		let opened = block_of(&app, &file);
		if opened.is_some() != opens {
			wrong.push(what);
		}
		// The next case starts over: the file closed, no composition, and the
		// link modifier up, so its click asks the host again.
		if let Some(block) = opened {
			app.session.close_pane(block);
		}
		send(&mut app, preedit(""));
		send(&mut app, moved(at, NONE));
	}
	assert!(wrong.is_empty(), "opened, or did not, against the rule: {wrong:?}");

	// The answer comes during a swipe, whose end decides.
	let ends: [(&str, End, bool); 4] = [
		("lifted", |app| fingers(app, 0.0, ScrollPhase::Ended), false),
		("a palm after all", scrolled, true),
		("the window losing the focus", |app| send(app, Event::WindowFocus(false)), true),
		(
			"a palm too late",
			|app| {
				let late = app.ui.now + 2000.0;
				stencil_window::Doc::tick(app, late);
				stencil_window::update(app, late);
				scrolled(app);
			},
			false,
		),
	];
	for (what, end, opens) in ends {
		let at = press_path(&mut app, pane, what);
		send(&mut app, up(at, LINK));
		swiping(&mut app);
		until(&mut app, "the host's answer", |app| !crate::view::termlinks::pending(app));
		assert_eq!(block_of(&app, &file), None, "{what}: opened during the swipe");
		end(&mut app);
		let opened = block_of(&app, &file);
		assert_eq!(opened.is_some(), opens, "{what}");
		if let Some(block) = opened {
			app.session.close_pane(block);
		}
		fingers(&mut app, 0.0, ScrollPhase::Ended);
		crate::view::peek::show(&mut app, crate::view::peek::Level::Closed);
		send(&mut app, moved(at, NONE));
	}

	// With another tab to go to, a discrete swipe sideways does something.
	let tab = app.session.nav.active;
	app.session.new_tab();
	let other = app.session.nav.active;
	app.session.select_tab(tab);
	let what = "a discrete swipe to another tab";
	let pos = press_path(&mut app, pane, what);
	send(&mut app, up(pos, LINK));
	send(&mut app, Event::Swipe { pos, direction: SwipeDirection::Left });
	assert_eq!(app.session.nav.active, other, "{what}: it shows");
	until(&mut app, "the host's answer", |app| !crate::view::termlinks::pending(app));
	assert_eq!(block_of(&app, &file), None, "{what}");
}

/// Losing focus cancels a pending prediction, and a window that lost focus does
/// not dispatch one when its pause elapses.
#[test]
fn focus_loss_cancels_pending_prediction() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _id, code) = code_fixture(dir.path(), "sum.rs", "let total = ");
	let calls = Arc::new(AtomicUsize::new(0));
	app.files
		.predict
		.set_provider(Some(Arc::new(Reply::counted(" + 1", Arc::clone(&calls)))));

	// Blurring the view cancels its pending debounce.
	code.type_text(&mut app.ui, "1");
	deliver(&mut app);
	assert!(app.files.predict.has_pending());
	code
		.with_view(&mut app.ui, |ui, _| ui.emit(code.root(), CodeAction::LspBlur))
		.expect("mounted code view");
	deliver(&mut app);
	assert!(!app.files.predict.has_pending());
	assert_eq!(calls.load(Ordering::SeqCst), 0, "blur never dispatched a request");

	// An inactive window does not dispatch the pending request.
	code.type_text(&mut app.ui, "2");
	deliver(&mut app);
	assert!(app.files.predict.has_pending());
	let typed_at = app.ui.now;
	app.session.set_window_focused(false);
	app.ui.update(typed_at + DEBOUNCE_MS + 1.0);
	crate::view::stage::tick(&mut app);
	assert!(!app.files.predict.has_pending());
	thread::sleep(Duration::from_millis(50));
	crate::view::stage::tick(&mut app);
	assert_eq!(calls.load(Ordering::SeqCst), 0, "inactive window dispatched no request");
	assert!(code.view(&app.ui).is_some_and(|view| !view.has_ghost()));
}

/// Synced selection echoes (edit echo / deferred reveal) keep the pending
/// prediction; a real selection change cancels it.
#[test]
fn synced_selection_keeps_prediction_but_selection_change_cancels() {
	let dir = tempfile::tempdir().expect("tmp");
	let hub = hub();
	let (mut app, other) = window_on(&hub, dir.path());
	app.session.settings.files.edit_predictions = true;
	let file = file_in(dir.path(), "sum.rs", "let total = ");
	let id = open(&mut app, Open::new(file, Where::Beside)).expect("the block");
	until(&mut app, "loaded text", |app| text(app, id).as_deref() == Some("let total = "));
	until(&mut app, "code view", |app| {
		super::views::code_handle(app, id)
			.and_then(|code| code.view(&app.ui))
			.is_some()
	});
	let code = super::views::code_handle(&app, id).expect("code view");
	code
		.with(&mut app.ui, |ui, view, doc| {
			view.focus(ui);
			view.set_caret(ui, doc, doc.text.len());
		})
		.expect("mounted code view");

	code.type_text(&mut app.ui, "1");
	deliver(&mut app);
	assert!(app.files.predict.has_pending(), "the edit's own echo kept the debounce");
	super::predict::on_selection_changed(&mut app, other);
	super::predict::on_blur(&mut app, other);
	assert!(app.files.predict.has_pending(), "another block's selection or blur does not cancel it");
	code
		.with_view(&mut app.ui, |ui, _| ui.emit(code.root(), CodeAction::SelectionSynced))
		.expect("mounted code view");
	deliver(&mut app);
	assert!(app.files.predict.has_pending(), "a synced echo keeps the prediction");
	code
		.with_view(&mut app.ui, |ui, _| ui.emit(code.root(), CodeAction::SelectionChanged))
		.expect("mounted code view");
	deliver(&mut app);
	assert!(!app.files.predict.has_pending(), "a real selection change cancels it");
}

/// Inserting a snippet starts an active tabstop session; predictions are not
/// scheduled or applied inside it.
#[test]
fn snippet_sessions_do_not_schedule_predictions() {
	use stencil_ui::{InputEvent, Key, Modifiers};

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, id, code) = code_fixture(dir.path(), "sum.rs", "let total = ");
	app.files
		.predict
		.set_provider(Some(Arc::new(Reply::new(" + 1"))));

	super::actions::insert_snippet(&mut app, id, "let x = $1; let y = $2;");
	deliver(&mut app);
	assert!(code.view(&app.ui).is_some_and(CodeView::snippet_active));
	assert!(!app.files.predict.has_pending());

	// Even if ghost text is present, Tab steps the snippet instead of
	// accepting it.
	code
		.with(&mut app.ui, |ui, view, doc| {
			view.set_ghost_candidates(ui, &doc, vec![String::from("GHOST")]);
		})
		.expect("mounted code view");
	assert!(code.view(&app.ui).is_some_and(CodeView::has_ghost));
	let before = code
		.view(&app.ui)
		.expect("code view")
		.selections()
		.primary()
		.head;
	app.ui.handle_input(InputEvent::KeyDown {
		key:      Key::Tab,
		mods:     Modifiers::default(),
		repeat:   false,
		physical: Default::default(),
	});
	deliver(&mut app);
	assert!(!text(&app, id).is_some_and(|text| text.contains("GHOST")));
	assert!(code.view(&app.ui).is_some_and(CodeView::snippet_active));
	let after = code
		.view(&app.ui)
		.expect("code view")
		.selections()
		.primary()
		.head;
	assert_ne!(before, after, "Tab advanced the snippet tabstop");

	// Ghost-only keys also stay off while the snippet is active.
	app.ui.handle_input(InputEvent::KeyDown {
		key:      Key::Right,
		mods:     Modifiers { alt: true, ..Modifiers::default() },
		repeat:   false,
		physical: Default::default(),
	});
	deliver(&mut app);
	assert!(!text(&app, id).is_some_and(|text| text.contains("GHOST")));
	assert!(code.view(&app.ui).is_some_and(CodeView::snippet_active));

	let typed_at = app.ui.now;
	app.ui.update(typed_at + DEBOUNCE_MS + 1.0);
	crate::view::stage::tick(&mut app);
	assert!(code.view(&app.ui).is_some_and(|view| !view.has_ghost()));
}

/// IME composition cancels a pending prediction and keeps predictions out
/// while it is active.
#[test]
fn preedit_cancels_and_blocks_predictions() {
	use stencil_ui::InputEvent;

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, id, code) = code_fixture(dir.path(), "sum.rs", "let total = ");
	app.files
		.predict
		.set_provider(Some(Arc::new(Reply::new(" + 1"))));

	code.type_text(&mut app.ui, "1");
	deliver(&mut app);
	assert!(app.files.predict.has_pending());

	app.ui
		.handle_input(InputEvent::Preedit { text: "ni".into(), cursor: None });
	deliver(&mut app);
	assert!(code.view(&app.ui).is_some_and(CodeView::has_preedit));
	assert!(!app.files.predict.has_pending());

	let typed_at = app.ui.now;
	app.ui.update(typed_at + DEBOUNCE_MS + 1.0);
	crate::view::stage::tick(&mut app);
	assert!(code.view(&app.ui).is_some_and(|view| !view.has_ghost()));

	// An edit while composing does not schedule a new request either.
	super::predict::on_edited(&mut app, id);
	deliver(&mut app);
	assert!(!app.files.predict.has_pending());

	// Clearing the composition repaints and lets predictions resume.
	app.ui
		.handle_input(InputEvent::Preedit { text: String::new(), cursor: None });
	deliver(&mut app);
	assert!(code.view(&app.ui).is_some_and(|view| !view.has_preedit()));

	// Losing focus clears the composition so predictions can resume later.
	app.ui
		.handle_input(InputEvent::Preedit { text: "ni".into(), cursor: None });
	deliver(&mut app);
	assert!(code.view(&app.ui).is_some_and(CodeView::has_preedit));
	app.ui.blur();
	app.ui.dispatch_pending();
	deliver(&mut app);
	assert!(code.view(&app.ui).is_some_and(|view| !view.has_preedit()));
}

/// Losing window focus clears ghost text but leaves an active composition to
/// the input method, like text fields.
#[test]
fn window_blur_keeps_preedit_and_clears_ghost() {
	use stencil_ui::InputEvent;

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _id, code) = code_fixture(dir.path(), "sum.rs", "let total = ");
	app.ui
		.handle_input(InputEvent::Preedit { text: "ni".into(), cursor: None });
	deliver(&mut app);
	assert!(code.view(&app.ui).is_some_and(CodeView::has_preedit));
	code
		.with(&mut app.ui, |ui, view, doc| {
			view.set_ghost_candidates(ui, &doc, vec![String::from("GHOST")]);
		})
		.expect("mounted code view");
	assert!(code.view(&app.ui).is_some_and(CodeView::has_ghost));

	app.session.set_window_focused(false);
	super::predict::on_window_blur(&mut app);
	assert!(code.view(&app.ui).is_some_and(CodeView::has_preedit));
	assert!(code.view(&app.ui).is_some_and(|view| !view.has_ghost()));
}

/// The Command Palette command triggers a prediction even after closing the
/// palette cleared widget focus.
#[test]
fn trigger_now_works_without_widget_focus() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _id, code) = code_fixture(dir.path(), "sum.rs", "let total = ");
	app.files
		.predict
		.set_provider(Some(Arc::new(Reply::new(" + 1"))));

	app.ui.blur();
	assert!(
		code
			.view(&app.ui)
			.is_some_and(|view| !view.focused(&app.ui))
	);
	super::predict::trigger_now(&mut app);
	let deadline = Instant::now() + Duration::from_secs(5);
	loop {
		crate::view::stage::tick(&mut app);
		if code
			.view(&app.ui)
			.is_some_and(|view| view.ghost_text() == Some(" + 1"))
		{
			break;
		}
		assert!(Instant::now() < deadline, "the command's ghost text did not land");
		thread::sleep(Duration::from_millis(5));
	}
}

/// Ghost keys run before host `keeps`, so PC Alt+→ accepts a word instead of
/// being swallowed by Tern's NavigateForward binding.
#[test]
fn ghost_keys_win_over_host_keeps() {
	use std::rc::Rc;

	use stencil_code::CodePolicy;
	use stencil_ui::{InputEvent, Key, Modifiers};

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, id, code) = code_fixture(dir.path(), "sum.rs", "let total = ");
	app.files
		.predict
		.set_provider(Some(Arc::new(Reply::new("alpha beta"))));

	code.type_text(&mut app.ui, "1");
	deliver(&mut app);
	let typed_at = app.ui.now;
	app.ui.update(typed_at + DEBOUNCE_MS + 1.0);
	crate::view::stage::tick(&mut app);
	let deadline = Instant::now() + Duration::from_secs(5);
	loop {
		if code
			.view(&app.ui)
			.is_some_and(|view| view.ghost_text() == Some("alpha beta"))
		{
			break;
		}
		assert!(Instant::now() < deadline, "no ghost text after the typing pause");
		crate::view::stage::tick(&mut app);
		thread::sleep(Duration::from_millis(5));
	}

	app.ui.provide(code.root(), CodePolicy {
		keeps: Some(Rc::new(|_, _, _| true)),
		..CodePolicy::default()
	});
	app.ui.handle_input(InputEvent::KeyDown {
		key:      Key::Right,
		mods:     Modifiers { alt: true, ..Modifiers::default() },
		repeat:   false,
		physical: Default::default(),
	});
	deliver(&mut app);
	assert_eq!(text(&app, id).as_deref(), Some("let total = 1alpha"));
	assert_eq!(code.view(&app.ui).and_then(|view| view.ghost_text()), Some(" beta"));
}

/// IME composition cancels an in-flight prediction as well as a pending one.
#[test]
fn preedit_cancels_in_flight_prediction() {
	use stencil_ui::InputEvent;

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _id, code) = code_fixture(dir.path(), "sum.rs", "let total = ");
	let (blocking, started_rx, release_tx) = Blocking::new();
	app.files.predict.set_provider(Some(Arc::new(blocking)));

	code.type_text(&mut app.ui, "1");
	deliver(&mut app);
	let typed_at = app.ui.now;
	app.ui.update(typed_at + DEBOUNCE_MS + 1.0);
	crate::view::stage::tick(&mut app);
	started_rx
		.recv_timeout(Duration::from_secs(5))
		.expect("worker started");
	assert!(app.files.predict.has_active());

	app.ui
		.handle_input(InputEvent::Preedit { text: "ni".into(), cursor: None });
	deliver(&mut app);
	assert!(!app.files.predict.has_active());
	assert!(!app.files.predict.has_pending());

	release_tx.send(()).expect("release worker");
	let deadline = Instant::now() + Duration::from_secs(5);
	while !app.files.predict.has_queued() {
		assert!(Instant::now() < deadline, "worker outcome did not arrive");
		thread::sleep(Duration::from_millis(2));
	}
	crate::view::stage::tick(&mut app);
	assert!(!app.files.predict.has_queued());
	assert!(code.view(&app.ui).is_some_and(|view| !view.has_ghost()));
}

/// The phone key strip (`type_text`) preserves a ghost suggestion across
/// matching prefix typing just like keyboard input does.
#[test]
fn phone_typing_through_ghost_keeps_the_suggestion() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, id, code) = code_fixture(dir.path(), "sum.rs", "let total = ");
	app.files
		.predict
		.set_provider(Some(Arc::new(Reply::new("alpha beta"))));

	code.type_text(&mut app.ui, "1");
	deliver(&mut app);
	let typed_at = app.ui.now;
	app.ui.update(typed_at + DEBOUNCE_MS + 1.0);
	crate::view::stage::tick(&mut app);
	let deadline = Instant::now() + Duration::from_secs(5);
	loop {
		if code
			.view(&app.ui)
			.is_some_and(|view| view.ghost_text() == Some("alpha beta"))
		{
			break;
		}
		assert!(Instant::now() < deadline, "no ghost text after the typing pause");
		crate::view::stage::tick(&mut app);
		thread::sleep(Duration::from_millis(5));
	}

	code.type_text(&mut app.ui, "alpha");
	deliver(&mut app);
	assert_eq!(text(&app, id).as_deref(), Some("let total = 1alpha"));
	assert_eq!(code.view(&app.ui).and_then(|view| view.ghost_text()), Some(" beta"));
	assert!(!app.files.predict.has_pending());
	let typed_at = app.ui.now;
	app.ui.update(typed_at + DEBOUNCE_MS + 1.0);
	crate::view::stage::tick(&mut app);
	assert_eq!(code.view(&app.ui).and_then(|view| view.ghost_text()), Some(" beta"));
}

/// A phone key-strip tap commits an active IME composition before inserting
/// the tapped key.
#[test]
fn phone_key_strip_commits_preedit_before_typing() {
	use stencil_ui::InputEvent;

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, id, code) = code_fixture(dir.path(), "sum.rs", "let total = ");
	app.ui
		.handle_input(InputEvent::Preedit { text: "ni".into(), cursor: None });
	deliver(&mut app);
	assert!(code.view(&app.ui).is_some_and(CodeView::has_preedit));

	code.type_text(&mut app.ui, "x");
	deliver(&mut app);
	assert_eq!(text(&app, id).as_deref(), Some("let total = nix"));
	assert!(!code.view(&app.ui).is_some_and(CodeView::has_preedit));
}

/// Direct selection changes (Select All, Go to Line) drop ghost text and
/// cancel pending predictions.
#[test]
fn direct_caret_jumps_drop_ghost_and_cancel_pending_prediction() {
	use stencil_ui::EditCommand;

	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, id, code) = code_fixture(dir.path(), "sum.rs", "let total = \nlet other = 1\n");
	code
		.with(&mut app.ui, |ui, view, doc| {
			view.set_caret(ui, doc, 12);
			view.set_ghost_candidates(ui, doc, vec![String::from(" + 1")]);
		})
		.expect("mounted code view");
	assert!(code.view(&app.ui).is_some_and(CodeView::has_ghost));

	code.command(&mut app.ui, EditCommand::SelectAll);
	assert!(!code.view(&app.ui).is_some_and(CodeView::has_ghost));
	assert!(
		code
			.view(&app.ui)
			.is_some_and(|view| !view.selections().primary().is_empty())
	);

	code
		.with(&mut app.ui, |ui, view, doc| {
			view.set_caret(ui, doc, 12);
			view.set_ghost_candidates(ui, doc, vec![String::from(" + 1")]);
		})
		.expect("mounted code view");
	assert!(code.view(&app.ui).is_some_and(CodeView::has_ghost));
	super::opening::goto(&mut app, id, 3.into(), None);
	assert!(!code.view(&app.ui).is_some_and(CodeView::has_ghost));

	// A pending debounce is cancelled by a direct caret jump too.
	code.type_text(&mut app.ui, "2");
	deliver(&mut app);
	assert!(app.files.predict.has_pending());
	super::opening::goto(&mut app, id, 2.into(), None);
	assert!(!app.files.predict.has_pending());
}

/// Changing prediction settings cancels pending work, clears ghosts and drops
/// recent cross-file context.
#[test]
fn prediction_settings_changes_cancel_and_clear_state() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, _id, code) = code_fixture(dir.path(), "sum.rs", "let total = ");

	code.type_text(&mut app.ui, "1");
	deliver(&mut app);
	assert!(app.files.predict.has_pending());
	assert!(!app.files.predict.recent_edits().is_empty());
	code
		.with(&mut app.ui, |ui, view, doc| {
			view.set_ghost_candidates(ui, doc, vec![String::from(" + 1")]);
		})
		.expect("mounted code view");
	assert!(code.view(&app.ui).is_some_and(CodeView::has_ghost));

	app.session.settings.files.edit_predictions = false;
	super::predict::settings_changed(&mut app);
	assert!(!app.files.predict.has_pending());
	assert!(app.files.predict.recent_edits().is_empty());
	assert!(!code.view(&app.ui).is_some_and(CodeView::has_ghost));
}

/// Recent-edit snippets are not recorded while predictions are disabled and
/// are dropped when their file closes.
#[test]
fn recent_edits_follow_open_prediction_files() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, id, code) = code_fixture(dir.path(), "sum.rs", "let total = ");

	code.type_text(&mut app.ui, "1");
	deliver(&mut app);
	assert!(!app.files.predict.recent_edits().is_empty());

	app.session.settings.files.edit_predictions = false;
	super::predict::settings_changed(&mut app);
	assert!(app.files.predict.recent_edits().is_empty());
	code.type_text(&mut app.ui, "2");
	deliver(&mut app);
	assert!(app.files.predict.recent_edits().is_empty());

	app.session.settings.files.edit_predictions = true;
	code.type_text(&mut app.ui, "3");
	deliver(&mut app);
	assert!(!app.files.predict.recent_edits().is_empty());
	super::close::close_now(&mut app, id);
	assert!(app.files.predict.recent_edits().is_empty());
}

/// Rendered Markdown does not expose prediction commands through its hidden
/// source code view.
#[test]
fn rendered_markdown_does_not_trigger_prediction() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, id, code) =
		code_fixture_in_mode(dir.path(), "note.md", "# Title\n\nbody\n", Some(Mode::Source));
	app.session.set_file_mode(id, Mode::Rendered);
	app.render();
	crate::view::stage::focus_grid(&mut app);
	app.session.set_window_focused(true);

	assert!(!super::inline_ai::available(&app));
	assert!(
		code
			.view(&app.ui)
			.is_some_and(|view| !view.focused(&app.ui))
	);
	super::predict::trigger_now(&mut app);
	assert!(!app.files.predict.has_pending());
	assert!(!app.files.predict.has_active());
	assert!(!app.files.predict.has_queued());
	assert!(
		code
			.view(&app.ui)
			.is_some_and(|view| !view.focused(&app.ui)),
		"triggering must not focus the hidden source view"
	);
	super::predict::on_edited(&mut app, id);
	assert!(!app.files.predict.has_pending());
	assert!(app.files.predict.recent_edits().is_empty());
}

/// An in-flight prediction is discarded when the block switches from Source
/// to Rendered before the worker finishes.
#[test]
fn in_flight_prediction_is_dropped_after_switching_to_rendered() {
	let dir = tempfile::tempdir().expect("tmp");
	let (mut app, id, code) =
		code_fixture_in_mode(dir.path(), "note.md", "# Title\n\nbody\n", Some(Mode::Source));
	let (blocking, started_rx, release_tx) = Blocking::new();
	app.files.predict.set_provider(Some(Arc::new(blocking)));
	code.type_text(&mut app.ui, "x");
	deliver(&mut app);
	let typed_at = app.ui.now;
	app.ui.update(typed_at + DEBOUNCE_MS + 1.0);
	crate::view::stage::tick(&mut app);
	started_rx
		.recv_timeout(Duration::from_secs(5))
		.expect("worker started");
	assert!(app.files.predict.has_active());

	app.session.set_file_mode(id, Mode::Rendered);
	app.render();
	release_tx.send(()).expect("release worker");
	let deadline = Instant::now() + Duration::from_secs(5);
	while !app.files.predict.has_queued() {
		assert!(Instant::now() < deadline, "worker outcome did not arrive");
		thread::sleep(Duration::from_millis(2));
	}
	crate::view::stage::tick(&mut app);
	assert!(!app.files.predict.has_queued());
	assert!(code.view(&app.ui).is_some_and(|view| !view.has_ghost()));
}

/// File `name` in `dir` holding `saved`, and a restarted hub that kept "typed "
/// before it, unsaved.
fn restored_in(dir: &Path, name: &str, saved: &str) -> (FileRef, Arc<crate::files::hub::Hub>) {
	let journals = dir.join("buffers");
	let file = file_in(dir, name, saved);
	let start = || Arc::new(crate::files::hub::Hub::start(Some(journals.clone())).expect("hub"));
	let old = start();
	let mut before = client::Files::new();
	before.in_process(LOCAL, &old);
	let doc = before.open(&file, true);
	hear(&mut before, "the load", |e| matches!(e, FileEvent::Loaded { .. }));
	before.edit(doc, &ChangeSet::insert(saved.len(), 0, "typed "));
	drop(before);
	drop(old);
	(file, start())
}

/// `:q!` drops unsaved text without a question, text a restart kept too.
#[test]
fn a_forced_vim_quit_discards_restored_text() {
	let dir = tempfile::tempdir().expect("tmp");
	let (file, hub) = restored_in(dir.path(), "a.txt", "saved\n");
	let (mut app, _) = window_on(&hub, dir.path());
	for shown in ["typed saved\n", "saved\n"] {
		let block = open(&mut app, Open::new(file.clone(), Where::Beside)).expect("a block");
		until(&mut app, "the text", |app| load(app, block) == Some(Load::Ready));
		assert_eq!(text(&app, block).as_deref(), Some(shown));
		code_host::vim_ex(&mut app, block, stencil_vim::ExCommand::Quit { force: true });
		assert!(app.session.pane(block).is_none(), "it closes");
	}
}

/// `:q!` while a restarted hub is still asked for the file: the text it brings
/// back came while the link was down, so the block never showed it.
#[test]
fn a_forced_vim_quit_keeps_restored_text_it_never_showed() {
	let dir = tempfile::tempdir().expect("tmp");
	let first = hub();
	let (mut app, _) = window_on(&first, dir.path());
	let shown = file_in(dir.path(), "a.txt", "saved\n");
	let block = open(&mut app, Open::new(shown, Where::Beside)).expect("a block");
	until(&mut app, "the text", |app| load(app, block) == Some(Load::Ready));
	app.files.client.disconnect(LOCAL);

	let (file, hub) = restored_in(dir.path(), "a.txt", "saved\n");
	app.files.client.in_process(LOCAL, &hub);
	assert_eq!(text(&app, block).as_deref(), Some("saved\n"));
	code_host::vim_ex(&mut app, block, stencil_vim::ExCommand::Quit { force: true });
	let other = file_in(dir.path(), "b.txt", "other\n");
	let other = open(&mut app, Open::new(other, Where::Beside)).expect("a block");
	until(&mut app, "the other file", |app| load(app, other) == Some(Load::Ready));
	assert_eq!(left_by(&app, &hub, &file), "typed saved\n");
}

/// The text shows in a file block, which asks nothing as it closes last, while
/// `:q!` in another window lets go of it.
#[test]
fn a_file_block_keeps_no_text_another_window_discards() {
	let dir = tempfile::tempdir().expect("tmp");
	let (file, hub) = restored_in(dir.path(), "a.txt", "saved\n");
	let show = |app: &mut Tern, file: &FileRef| {
		let block = open(app, Open::new(file.clone(), Where::Beside)).expect("a block");
		until(app, "the text", |app| load(app, block) == Some(Load::Ready));
		block
	};
	let (mut app, _) = window_on(&hub, dir.path());
	let (mut other, _) = window_on(&hub, dir.path());
	let block = show(&mut app, &file);
	assert_eq!(text(&app, block).as_deref(), Some("typed saved\n"));

	let there = show(&mut other, &file);
	code_host::vim_ex(&mut other, there, stencil_vim::ExCommand::Quit { force: true });
	assert!(other.session.pane(there).is_none(), "it closes");
	// The hub heard of the close by the time it answers this.
	show(&mut other, &file_in(dir.path(), "b.txt", "other\n"));

	assert!(close_pane(&mut app, block), "it asks nothing");
	let block = show(&mut app, &file);
	assert_eq!(text(&app, block).as_deref(), Some("saved\n"), "the text does not come back");
}

/// Polls the window, its blocks' files too, until `done`.
fn play(app: &mut Tern, what: &str, done: impl Fn(&Tern) -> bool) {
	let deadline = Instant::now() + Duration::from_secs(20);
	while !done(app) {
		assert!(Instant::now() < deadline, "gave up waiting for {what}");
		app.poll();
		app.render();
		thread::sleep(Duration::from_millis(5));
	}
}

/// Answers the one question that is open.
#[track_caller]
fn press(app: &mut Tern, button: usize) {
	let [question] = app.system.dialogs().collect::<Vec<_>>()[..] else {
		panic!("one question is open");
	};
	let result = DialogResult::Message { button, checked: false };
	stencil_window::system::answer_dialog(app, question, result);
}

/// File `name` holding `saved`, which `show` opens in a block. Another window
/// leaves `unsaved` in it and the hub restarts; the block asks whether to take
/// that text and is answered `keep`: it goes on with its own.
fn kept_beside(
	dir: &Path,
	(name, saved, unsaved): (&str, &str, &str),
	show: impl FnOnce(&mut Tern, &FileRef) -> u64,
	keep: usize,
) -> (Tern, u64, FileRef, Arc<crate::files::hub::Hub>) {
	let journals = dir.join("buffers");
	let start = || Arc::new(crate::files::hub::Hub::start(Some(journals.clone())).expect("hub"));
	let file = file_in(dir, name, saved);
	let old = start();
	let (mut app, _) = window_on(&old, dir);
	let id = show(&mut app, &file);

	let holds_unsaved = |app: &Tern| {
		app.files.doc_of(&file).is_some_and(|d| {
			d.load == Load::Ready
				&& d.mine.is_none()
				&& d
					.text
					.as_ref()
					.is_some_and(|text| text.borrow().text == unsaved)
		})
	};
	let mut other = client::Files::new();
	other.in_process(LOCAL, &old);
	let doc = other.open(&file, true);
	hear(&mut other, "the load", |e| matches!(e, FileEvent::Loaded { .. }));
	other.edit(doc, &ChangeSet::replace(saved.len(), 0..saved.len(), unsaved));
	play(&mut app, "the other window's text", holds_unsaved);
	drop(other);
	app.files.client.disconnect(LOCAL);
	drop(old);

	let hub = start();
	app.files.client.in_process(LOCAL, &hub);
	play(&mut app, "the question", |app| app.system.dialogs().count() == 1);
	press(&mut app, keep);
	play(&mut app, "the restored text", holds_unsaved);
	(app, id, file, hub)
}

/// What a new window on `hub` gets of `file`, which `app` let go of.
fn left_by(app: &Tern, hub: &Arc<crate::files::hub::Hub>, file: &FileRef) -> String {
	assert!(app.files.doc_of(file).is_none(), "the file is closed");
	let mut next = client::Files::new();
	next.in_process(LOCAL, hub);
	next.open(file, true);
	let deadline = Instant::now() + Duration::from_secs(10);
	let (mut left, mut loaded) = (String::new(), false);
	while !loaded {
		assert!(Instant::now() < deadline, "gave up waiting for the text");
		for event in next.poll() {
			match event {
				FileEvent::Chunk { text, .. } => left.push_str(&text.to_string()),
				FileEvent::Loaded { .. } => loaded = true,
				_ => {},
			}
		}
		thread::sleep(Duration::from_millis(5));
	}
	left
}

/// An SQL tab went on with its own text over the one a restart brought back:
/// Save As and Don't Save are not about that one, so it stays.
#[test]
fn an_sql_tab_lets_go_only_of_restored_text_it_showed() {
	use crate::{
		session::sqlite::{Start, Target},
		view::sqlite::{self, execute::Script},
	};

	const NO: usize = 2;
	const DONT_SAVE: usize = 1;
	type Leave = fn(&mut Tern, u64, &Path);
	let ways: [(&str, Leave); 3] = [
		("Save As", |app, id, dir| {
			let to = dir.join("b.sql");
			let save = Script::Save(to.to_string_lossy().into_owned());
			assert!(save.run(app, id).is_ok());
			play(app, "the tab's new place", |app| {
				sqlite::state(app)
					.to_string()
					.contains(r#""title":"b.sql""#)
			});
			assert_eq!(std::fs::read_to_string(to).expect("the new file"), "select 1;\n");
		}),
		("closing the tab", |app, id, _| {
			assert!(Script::Close.run(app, id).is_ok());
			press(app, DONT_SAVE);
		}),
		("closing the block", |app, id, _| {
			assert_eq!(guard::close(app, guard::Target::Pane(id)), guard::Closing::Asking);
			press(app, DONT_SAVE);
			play(app, "the close", |app| app.session.pane(id).is_none());
		}),
	];
	let mut lost = Vec::new();
	for (way, leave) in ways {
		let dir = tempfile::tempdir().expect("tmp");
		let show = |app: &mut Tern, file: &FileRef| {
			let path = dir.path().join("data.db");
			std::fs::write(&path, "").expect("an empty database");
			let target = Target::File { path, read_only: false };
			let id = app.session.new_sqlite(target, Start::Open, Where::Beside);
			play(app, "the database", |app| {
				sqlite::state(app).to_string().contains(r#""phase":"open""#)
			});
			let sql = Script::Open(file.path.to_string_lossy().into_owned());
			assert!(sql.run(app, id).is_ok());
			play(app, "the SQL file", |app| sqlite::state(app).to_string().contains("select 1;"));
			id
		};
		let texts = ("a.sql", "select 1;\n", "select 'typed';\n");
		let (mut app, id, file, hub) = kept_beside(dir.path(), texts, show, NO);
		leave(&mut app, id, dir.path());
		if left_by(&app, &hub, &file) != "select 'typed';\n" {
			lost.push(way);
		}
	}
	assert!(lost.is_empty(), "the restored text is gone after: {lost:?}");
}

/// Keep Mine in a notebook, then Don't Save: that is about its own cells, not
/// about the text a restart brought back.
#[test]
fn a_notebook_lets_go_only_of_restored_text_it_showed() {
	use crate::view::notebook::{
		self,
		world::{Script, Text},
	};

	const KEEP_MINE: usize = 1;
	const DONT_SAVE: usize = 1;
	let cell = |source: &str| {
		serde_json::json!({
			"cells": [{
				"cell_type": "markdown", "id": "one", "metadata": {}, "source": [source],
			}],
			"metadata": {}, "nbformat": 4, "nbformat_minor": 5,
		})
		.to_string()
	};
	let (saved, unsaved) = (cell("saved"), cell("typed"));
	let dir = tempfile::tempdir().expect("tmp");
	let show = |app: &mut Tern, file: &FileRef| {
		let id = notebook::open_file(app, file.clone(), Where::Beside).expect("a notebook");
		play(app, "the notebook", |app| notebook::state(app)[0]["phase"] == "ready");
		for script in [Script::Select(0), Script::Edit, Script::Type(Text(String::from("mine")))] {
			assert!(script.run(app).is_ok());
		}
		id
	};
	let texts = ("a.ipynb", saved.as_str(), unsaved.as_str());
	let (mut app, id, file, hub) = kept_beside(dir.path(), texts, show, KEEP_MINE);
	assert_eq!(guard::close(&mut app, guard::Target::Pane(id)), guard::Closing::Asking);
	press(&mut app, DONT_SAVE);
	play(&mut app, "the close", |app| app.session.pane(id).is_none());
	assert_eq!(left_by(&app, &hub, &file), unsaved);
}
