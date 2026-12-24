//! [`Chrome`] and the kit's sheets in headless sessions: the tooltip overlay
//! and chrome text selection.
#![cfg(native)]

use std::path::PathBuf;

use stencil_harness::{Harness, Session, Viewport, dump, scenario::NoWorld};
use stencil_kit::chrome::Chrome;
use stencil_platform::WindowOptions;
use stencil_ui::{Document, InlineStyle, Tag, css::Property as P};
use stencil_window::{App, Doc, Extensions, Mode};

/// A path longer than a tooltip is wide, with nowhere to wrap between words.
const LONG_PATH: &str = "packages/example/src/components/navigation/sidebar/__tests__/fixtures/\
                         nested_sections/renders_nested_sections_with_long_labels.ts";

/// Titled toolbar buttons on the kit, with the chrome.
struct Tools {
	/// The UI.
	ui: Document,
}

impl Doc for Tools {
	fn ui(&mut self) -> &mut Document {
		&mut self.ui
	}
}

impl Harness for Tools {
	type World = NoWorld<Self>;
}

impl App for Tools {
	const ID: &'static str = "com.example.tools";
	const NAME: &'static str = "tools";

	fn window() -> WindowOptions {
		WindowOptions::default()
	}

	fn boot(_: &[String], _: Mode) -> Result<Self, String> {
		let mut ui = Document::new();
		stencil_kit::install(&mut ui, &[&stencil_theme_geist::GEIST]);
		let body = ui.body();
		for (class, title, left) in [
			("a", "New branch  ⌘B".to_owned(), 40),
			("b", "Undo  ⌘Z".to_owned(), 80),
			("path", LONG_PATH.to_owned(), 120),
			("path-key", format!("{LONG_PATH}  ⌘B"), 160),
			("path-rows", format!("{LONG_PATH}\nModified"), 200),
		] {
			let button = ui.create(Tag::Button);
			ui.add_class(button, class);
			ui.set_attr(button, "title", title);
			let style = InlineStyle::from("position:absolute;top:20px;width:28px;height:28px");
			ui.set_style(button, style.with(P::Left, left));
			ui.append(body, button);
		}
		Ok(Self { ui })
	}

	fn extensions<D: Doc>() -> Extensions<D> {
		Extensions::default().with(Chrome::default())
	}
}

/// The tooltip overlay's keycaps (`None` while none shows).
fn shown_keys(session: &mut Session<Tools>) -> Option<Vec<String>> {
	let doc: &mut stencil_ui::Document = session.app().ui();
	let body = doc.body();
	let tip = doc
		.children(body)
		.iter()
		.copied()
		.find(|&n| doc.has_class(n, "tooltip"))?;
	let caps = dump::query(doc, ".tooltip .kbd").expect("selector");
	assert!(caps.iter().all(|&c| doc.ancestors(c).any(|a| a == tip)));
	Some(caps.iter().map(|&c| doc.text_content(c)).collect())
}

/// A kit chrome label over a kit content region (`.xp-scroll`).
struct Copyable {
	/// The UI.
	ui: Document,
}

impl Doc for Copyable {
	fn ui(&mut self) -> &mut Document {
		&mut self.ui
	}
}

impl Harness for Copyable {
	type World = NoWorld<Self>;
}

impl App for Copyable {
	const ID: &'static str = "com.example.copyable";
	const NAME: &'static str = "copyable";

	fn window() -> WindowOptions {
		WindowOptions::default()
	}

	fn boot(_: &[String], _: Mode) -> Result<Self, String> {
		let mut ui = Document::new();
		stencil_kit::install(&mut ui, &[&stencil_theme_geist::GEIST]);
		let body = ui.body();
		for (class, top) in [("nav-row", 20), ("xp-scroll", 80)] {
			let el = ui.create(Tag::Div);
			ui.add_class(el, class);
			let style = InlineStyle::from("position:absolute;left:20px;width:300px;height:30px");
			ui.set_style(el, style.with(P::Top, top));
			ui.append_text(el, "Some words to copy");
			ui.append(body, el);
		}
		Ok(Self { ui })
	}
}

#[test]
fn chrome_text_does_not_select_but_content_regions_do() {
	let mut session = Session::<Copyable>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 200.0, scale: 1.0 };
	session
		.open("copy", PathBuf::new(), viewport, false, "")
		.expect("boots");
	let drag = |session: &mut Session<Copyable>, y: u32| {
		for line in [format!("down 24 {y}"), format!("move 200 {y}"), format!("up 200 {y}")] {
			session.control(&line).0.expect(&line);
		}
		let doc: &stencil_ui::Document = session.app().ui();
		stencil_ui::input::selection_text(doc)
	};
	assert_eq!(drag(&mut session, 34), "", "a label drag selects nothing");
	assert!(!drag(&mut session, 94).is_empty(), "a content drag selects its text");
}

#[test]
fn tooltips_show_after_a_rest_switch_warm_and_hide_on_press() {
	let mut session = Session::<Tools>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 300.0, scale: 1.0 };
	session
		.open("tips", PathBuf::new(), viewport, false, "")
		.expect("boots");
	let run = |session: &mut Session<Tools>, line: &str| {
		session.control(line).0.expect(line);
	};

	run(&mut session, "hover .a");
	run(&mut session, "wait 400");
	assert_eq!(shown_keys(&mut session), None, "still resting");
	run(&mut session, "wait 200");
	assert_eq!(shown_keys(&mut session), Some(vec!["⌘B".to_owned()]));

	run(&mut session, "hover .b");
	run(&mut session, "wait 16");
	assert_eq!(shown_keys(&mut session), Some(vec!["⌘Z".to_owned()]), "warm");

	run(&mut session, "click .b");
	run(&mut session, "wait 1000");
	assert_eq!(shown_keys(&mut session), None, "a press dismisses it");
}

#[test]
fn a_path_longer_than_the_tooltip_breaks_inside_it() {
	let mut session = Session::<Tools>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 300.0, scale: 1.0 };
	session
		.open("tips", PathBuf::new(), viewport, false, "")
		.expect("boots");
	for anchor in [".path", ".path-key", ".path-rows"] {
		for line in [format!("hover {anchor}"), "wait 800".to_owned()] {
			session.control(&line).0.expect(&line);
		}
		let doc: &mut Document = session.app().ui();
		let mut rect = |selector: &str| {
			let node = dump::query(doc, selector).expect("selector")[0];
			doc.rect_now(node).raw()
		};
		let (tip, label) = (rect(".tooltip"), rect(".tooltip .tt-lbl"));
		assert!(
			label.x >= tip.x && label.x + label.w <= tip.x + tip.w,
			"{anchor}: label {label:?} leaves the tooltip {tip:?}"
		);
		assert!(label.h > 16.0, "{anchor}: the path takes several lines");
	}
}
