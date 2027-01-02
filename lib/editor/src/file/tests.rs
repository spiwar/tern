use super::*;

#[test]
fn mode_control_follows_kind_and_mode() {
	// Another kind's options never linger: an image offers none, a
	// Markdown file its own, and hex steps the control aside.
	assert!(chrome(Kind::Image, Mode::Image, true).modes.is_empty());
	assert!(chrome(Kind::Image, Mode::Image, true).tools);
	assert_eq!(chrome(Kind::Markdown, Mode::Rendered, true).modes, &[Mode::Rendered, Mode::Source]);
	assert!(!chrome(Kind::Markdown, Mode::Rendered, true).tools);
	assert_eq!(chrome(Kind::Vector, Mode::Source, true).modes, &[Mode::Image, Mode::Source]);
	assert!(!chrome(Kind::Vector, Mode::Source, true).tools);
	assert!(chrome(Kind::Markdown, Mode::Hex, true).modes.is_empty());
	assert!(chrome(Kind::Code, Mode::Text, true).modes.is_empty());
	assert!(chrome(Kind::Pdf, Mode::Pdf, true).modes.is_empty());
	assert!(chrome(Kind::Pdf, Mode::Pdf, true).tools);
	assert_eq!(chrome(Kind::Markup, Mode::Rendered, true).modes, &[Mode::Rendered, Mode::Source]);
	assert_eq!(chrome(Kind::Markup, Mode::Source, false).modes, &[Mode::Source, Mode::Rendered]);
	assert!(!chrome(Kind::Markup, Mode::Rendered, true).tools);
	assert!(chrome(Kind::Markup, Mode::Hex, true).modes.is_empty());
	assert!(chrome(Kind::Archive, Mode::Archive, true).modes.is_empty());
	assert!(!chrome(Kind::Archive, Mode::Archive, true).tools);
	assert_eq!(chrome(Kind::Diagram, Mode::Diagram, true).modes, &[Mode::Diagram, Mode::Source]);
	assert_eq!(chrome(Kind::Diagram, Mode::Source, false).modes, &[Mode::Diagram, Mode::Source]);
	assert!(!chrome(Kind::Diagram, Mode::Diagram, true).tools);
	assert!(chrome(Kind::Diagram, Mode::Hex, true).modes.is_empty());
	assert!(chrome(Kind::Slides, Mode::Slides, true).modes.is_empty());
	assert!(chrome(Kind::Slides, Mode::Slides, true).tools);
	assert!(chrome(Kind::Slides, Mode::Hex, true).modes.is_empty());
	assert!(chrome(Kind::Font, Mode::Font, true).modes.is_empty());
	assert!(!chrome(Kind::Font, Mode::Font, true).tools);
	assert!(chrome(Kind::Font, Mode::Hex, true).modes.is_empty());
	assert!(chrome(Kind::Audio, Mode::Audio, true).modes.is_empty());
	assert!(!chrome(Kind::Audio, Mode::Audio, true).tools);
	assert!(chrome(Kind::Audio, Mode::Hex, true).modes.is_empty());
	assert!(chrome(Kind::Video, Mode::Video, true).modes.is_empty());
	assert!(!chrome(Kind::Video, Mode::Video, true).tools);
	assert!(chrome(Kind::Video, Mode::Hex, true).modes.is_empty());
}

#[test]
fn focusing_locked_markdown_does_not_begin_editing() {
	let mut ui = UiDocument::new();
	let body = ui.body();
	let mut meta =
		stencil_code::FileMeta::new("doc.md", Kind::Markdown, 4, Default::default(), false);
	meta.read_only = Some("locked".into());
	let doc = Document::new(Rope::from("Read"), meta, &Wake::Noop);
	let source = Rc::new(std::cell::RefCell::new(doc));
	let file = FileHandle::mount(&mut ui, body, Kind::Markdown, Mode::Rendered, false, source);
	file
		.with(&mut ui, |ui, view, doc| {
			view.set_touch(ui, true);
			view.show(ui, doc.as_deref());
			view.focus(ui);
			assert!(view.contains_focus(ui));
			assert!(!view.editing(ui));
		})
		.expect("mounted file");
}

#[test]
fn metadata_values_wrap_inside_the_preview_card() {
	use stencil_ui::{
		TextPos,
		css::{Keyword as K, Property as P},
	};

	let mut ui = UiDocument::new();
	stencil_kit::install(&mut ui, &[&stencil_theme_geist::GEIST]);
	stencil_kit::add_sheets(&mut ui, crate::SHEETS);
	ui.set_viewport(390.0, 844.0, 1.0);
	let body = ui.body();
	ui.style(body)
		.set(P::Display, K::Flex)
		.set(P::Height, 844.0);
	let source = Rc::new(std::cell::RefCell::new(None));
	let file = FileHandle::mount(&mut ui, body, Kind::Unsupported, Mode::Card, false, source);
	let path = "/System/Library/Frameworks/CoreFoundation.framework/Versions/A/CoreFoundation";
	file
		.with_view(&mut ui, |ui, view| {
			view.facts.sheet = Some(crate::facts::FactSheet {
				rows: vec![crate::facts::FactRow {
					label: "Linked libraries".into(),
					value: path.into(),
				}],
				..Default::default()
			});
			view.status(
				ui,
				&Status { path: "sample".into(), load: Load::Ready, ..Default::default() },
				0.0,
			);
		})
		.expect("mounted file");

	ui.update(0.0);
	ui.update(500.0);
	let card = ui.query_all(".ed-card .ed-meta").unwrap()[0];
	let values = ui.query_all(".ed-meta-dl dd").unwrap();
	let value = *values.last().expect("library path");
	let text = ui.children(value)[0];
	let bounds = ui.rect(card).raw();
	let lines = ui.text_rects(TextPos::new(&ui, text, 0), TextPos::new(&ui, text, path.len()));
	assert!(lines.len() > 1, "{lines:?}");
	for line in lines {
		assert!(line.x >= bounds.x && line.right() <= bounds.right(), "{line:?} outside {bounds:?}");
	}
}

#[test]
fn data_kinds_offer_their_views() {
	// The structured view leads; Source stays one click away; hex steps
	// the control aside.
	let both = &[Mode::Outline, Mode::Source];
	assert_eq!(chrome(Kind::Data, Mode::Source, false).modes, both);
	assert_eq!(chrome(Kind::Data, Mode::Outline, false).modes, both);
	assert!(chrome(Kind::Data, Mode::Hex, false).modes.is_empty());
	let manifest = &[Mode::Form, Mode::Outline, Mode::Source];
	assert_eq!(chrome(Kind::Manifest, Mode::Form, false).modes, manifest);
	assert_eq!(chrome(Kind::Manifest, Mode::Outline, false).modes, manifest);
	assert_eq!(chrome(Kind::Lockfile, Mode::Packages, false).modes, &[Mode::Packages, Mode::Source]);
	// Ignore and attributes files lead with their rules; hex is a `⋯` row.
	assert_eq!(chrome(Kind::Rules, Mode::Rules, false).modes, &[Mode::Rules, Mode::Source]);
	assert_eq!(chrome(Kind::Rules, Mode::Source, false).modes, &[Mode::Rules, Mode::Source]);
	assert!(chrome(Kind::Rules, Mode::Hex, false).modes.is_empty());
	// A justfile's Form is its recipes.
	assert_eq!(chrome(Kind::Tasks, Mode::Form, false).modes, &[Mode::Form, Mode::Source]);
	assert_eq!(mode_label(Kind::Tasks, Mode::Form), "Recipes");
	assert_eq!(mode_label(Kind::Manifest, Mode::Form), "Form");
	// Binary data has one everyday view: no control at all.
	assert!(
		chrome(Kind::BinaryData, Mode::Outline, false)
			.modes
			.is_empty()
	);
	assert!(chrome(Kind::BinaryData, Mode::Hex, false).modes.is_empty());
	for kind in
		[Kind::Data, Kind::Manifest, Kind::Lockfile, Kind::BinaryData, Kind::Tasks, Kind::Rules]
	{
		assert!(!chrome(kind, kind.default_mode(false), false).tools);
	}
}

#[test]
fn positions_split_off_paths() {
	assert_eq!(split_position("src/a.rs"), ("src/a.rs", None, None));
	assert_eq!(split_position("src/a.rs:12"), ("src/a.rs", Some(12.into()), None));
	assert_eq!(split_position("src/a.rs:12:4"), ("src/a.rs", Some(12.into()), Some(4)));
	assert_eq!(split_position(":120"), ("", Some(120.into()), None));
	assert_eq!(split_position(":120:8"), ("", Some(120.into()), Some(8)));
	// A Windows drive or a URL-ish colon stays in the path.
	assert_eq!(split_position("C:/x"), ("C:/x", None, None));
	// A range names its lines, backwards its first; a half one is no position.
	assert_eq!(split_position("src/a.rs:10-20"), ("src/a.rs", Some(LineRange::new(10, 20)), None));
	assert_eq!(split_position("src/a.rs:20-10"), ("src/a.rs", Some(20.into()), None));
	assert_eq!(split_position("src/a.rs:10-"), ("src/a.rs:10-", None, None));
	// A list names its first place, and a name may hold a colon and a comma.
	assert_eq!(split_position("src/a.rs:5-8,20"), ("src/a.rs", Some(LineRange::new(5, 8)), None));
	assert_eq!(split_position("data:1,x.csv"), ("data:1,x.csv", None, None));
}

#[test]
fn links_without_a_scheme_are_paths() {
	assert!(has_scheme("https://stencil.so"));
	assert!(has_scheme("mailto:a@b.c"));
	assert!(has_scheme("file:///a"));
	assert!(!has_scheme("C:/x"));
	assert!(!has_scheme("C:\\x\\y.md"));
	assert!(!has_scheme("./a.md"));
	assert!(!has_scheme("docs/x.md:12"));
	assert!(!has_scheme("~/x"));
	assert!(!has_scheme("a.md#L3"));
	// A file name with a position is a path, not a `notes.md:` scheme.
	assert!(!has_scheme("notes.md:3"));
	assert!(!has_scheme("a.rs:10:5"));
	assert!(!has_scheme("a.rs:10-20"));
	assert!(!has_scheme("a.rs:7#L9"));
	// Schemes with numbers or a dotted name with more than a position stay.
	assert!(has_scheme("tel:5551234"));
	assert!(has_scheme("com.example.app:open"));
	assert!(has_scheme("x.y:1/2"));
}

#[test]
fn path_links_carry_positions_and_escapes() {
	let link = |s| path_link(s);
	assert_eq!(link("./a.md"), ("./a.md".into(), None, None));
	assert_eq!(link("../b.md#L3"), ("../b.md".into(), Some(3.into()), None));
	assert_eq!(link("b.md#L3C4"), ("b.md".into(), Some(3.into()), Some(4)));
	assert_eq!(link("docs/x.md:12"), ("docs/x.md".into(), Some(12.into()), None));
	assert_eq!(link("docs/x.md:12:5"), ("docs/x.md".into(), Some(12.into()), Some(5)));
	assert_eq!(link("my%20docs/a%2Bb.md"), ("my docs/a+b.md".into(), None, None));
	assert_eq!(link("C:/x/y.md:7"), ("C:/x/y.md".into(), Some(7.into()), None));
	assert_eq!(link("C:\\x\\y.md"), ("C:\\x\\y.md".into(), None, None));
	// A heading slug is not a position, one that starts with a number neither.
	for heading in ["a.md#install", "a.md#3-setup", "a.md#2-10-ways"] {
		assert_eq!(link(heading), ("a.md".into(), None, None), "{heading}");
	}
	// The suffix wins over the fragment.
	assert_eq!(link("a.md:2#L9"), ("a.md".into(), Some(2.into()), None));
	// Ranges name their lines, whole.
	let range = Some(LineRange::new(10, 20));
	for href in ["a.rs:10-20", "a.rs#L10-L20", "a.rs#L10-20", "a.rs#10-20", "a.rs#L10C5-L20C7"] {
		assert_eq!(link(href), ("a.rs".into(), range, None), "{href}");
	}
	// From a line on, or backwards, it is the first.
	assert_eq!(link("a.rs#L50-L"), ("a.rs".into(), Some(50.into()), None));
	assert_eq!(link("a.rs#L20-L10"), ("a.rs".into(), Some(20.into()), None));
}

#[test]
fn file_url_drive_paths_lose_the_leading_slash() {
	assert_eq!(drive_path("/C:/Users/me"), "C:/Users/me");
	assert_eq!(drive_path("/c:"), "c:");
	assert_eq!(drive_path("/usr/bin"), "/usr/bin");
	assert_eq!(drive_path("/C:foo"), "/C:foo");
	assert_eq!(drive_path(r"/C:\Users\me"), r"C:\Users\me");
}

#[test]
fn sizes_read_like_finder() {
	assert_eq!(human_size(812), "812 B");
	assert_eq!(human_size(2_400), "2.4 KB");
	assert_eq!(human_size(18_000_000), "18 MB");
	assert_eq!(human_size(1_200_000_000), "1.2 GB");
}
