#![allow(
	clippy::cast_possible_truncation,
	clippy::float_cmp,
	clippy::literal_string_with_formatting_args,
	reason = "tests round colors to channels, compare exact px values and embed CSS blocks"
)]

use std::{
	collections::HashMap,
	path::{Path, PathBuf},
	rc::Rc,
};

use stencil_color::Rgba;

use super::{
	ComputedStyle, SELECTION_PRUNE_MIN, font_smoothing, paragraph_style, restyle, text_style,
};
use crate::{
	Dirty, Document, ElementState, NodeId, NodeKind, Retention, SCOPE_ATTR, SheetOrigin, SvgElement,
	Tag,
	anim::{Keyframe, Timing},
	css::{DeclValue, Declaration, Keyword, Length, Property, PseudoElement, Scheme, Value},
	retention::{Recording, Styling},
	text,
};

/// Hidden descendants resolve during ordinary flushes.
const EAGER: Retention = Retention::NONE;
/// Hidden descendants keep their snapshots until shown.
const DEFERRED: Retention =
	Retention { recording: Recording::Inline, styling: Styling::Deferred };

/// A document with one author sheet (asserting it parses cleanly).
fn doc_with(css: &str) -> Document {
	let mut doc = Document::new();
	let errors = doc.add_sheet("test.css", css);
	assert!(errors.is_empty(), "{errors:?}");
	doc
}

/// Appends an element with classes to `parent`.
fn el(doc: &mut Document, parent: NodeId, tag: Tag, classes: &str) -> NodeId {
	let node = doc.create(tag);
	for class in classes.split_whitespace() {
		doc.add_class(node, class);
	}
	doc.append(parent, node);
	node
}

/// The node's computed style after a restyle.
fn style(doc: &mut Document, node: NodeId) -> Rc<ComputedStyle> {
	restyle(doc);
	Rc::clone(&doc.node(node).style.computed)
}

/// A color as 8-bit channels and alpha in hundredths.
fn rgba(c: Rgba) -> [i32; 4] {
	let [r, g, b] = c.to_rgba8().rgb().0.map(i32::from);
	[r, g, b, (c.a() * 100.0).round() as i32]
}

/// A length property in px (panics on non-lengths).
fn px(style: &ComputedStyle, p: Property) -> f32 {
	match style.get(p) {
		Value::Length(Length::Px(v)) => *v,
		other => panic!("{p:?} is not px: {other:?}"),
	}
}

/// Generated children of `host`, by kind.
fn generated(doc: &Document, host: NodeId, kind: PseudoElement) -> Option<NodeId> {
	doc.children(host)
		.iter()
		.copied()
		.find(|&c| doc.node(c).pseudo == Some(kind))
}

/// The base style of `node`.
fn base(doc: &Document, node: NodeId) -> Rc<ComputedStyle> {
	Rc::clone(&doc.node(node).style.base)
}

/// Text of a node's first child text node.
fn first_text(doc: &Document, node: NodeId) -> Option<String> {
	let &child = doc.children(node).first()?;
	match &doc.node(child).kind {
		NodeKind::Text(t) => Some(t.clone()),
		NodeKind::Element(_) => None,
	}
}

#[test]
fn compound_ids_must_all_match_and_each_adds_specificity() {
	let mut doc = doc_with(
		"#b#b { width: 12px } #b { width: 8px; height: 6px }
		 #a#b, #b#a { height: 24px }",
	);
	let body = doc.body();
	doc.set_attr(body, "id", "b");
	let computed = style(&mut doc, body);
	assert_eq!(px(&computed, Property::Height), 6.0);
	assert_eq!(px(&computed, Property::Width), 12.0);
}

#[test]
fn specificity_order_inline_and_important() {
	let mut doc = doc_with(
		"div.a{color:rgb(1,0,0)} .a{color:rgb(2,0,0)}
		 .b{color:rgb(3,0,0)} .b{color:rgb(4,0,0)}
		 .c{color:rgb(5,0,0)!important} #x{color:rgb(6,0,0)}",
	);
	let body = doc.body();
	let a = el(&mut doc, body, Tag::Div, "a");
	let b = el(&mut doc, body, Tag::Div, "b");
	let c = el(&mut doc, body, Tag::Div, "c");
	let x = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(x, "id", "x");
	doc.set_style(x, "color: rgb(7,0,0)");
	doc.set_style(c, "color: rgb(8,0,0)");
	assert_eq!(rgba(style(&mut doc, a).color(Property::Color))[0], 1, "specificity beats order");
	assert_eq!(rgba(style(&mut doc, b).color(Property::Color))[0], 4, "later rule wins a tie");
	assert_eq!(rgba(style(&mut doc, x).color(Property::Color))[0], 7, "inline beats #id");
	assert_eq!(rgba(style(&mut doc, c).color(Property::Color))[0], 5, "!important beats inline");
}

#[test]
fn an_override_sheet_beats_author_important_and_inline_styles() {
	let mut doc = doc_with(
		"#x.a{color:rgb(1,0,0)!important; background-color:var(--bg)}
		 .b{color:rgb(2,0,0)}",
	);
	let body = doc.body();
	let a = el(&mut doc, body, Tag::Div, "a");
	doc.set_attr(a, "id", "x");
	let b = el(&mut doc, body, Tag::Div, "b");
	let root = doc.root();
	doc.set_style(root, "--bg: rgb(0,0,1)");
	doc.set_style(b, "color: rgb(3,0,0)");
	let errors = doc.replace_sheet_in(
		"theme.css",
		"div{color:rgb(9,0,0)} :root{--bg:rgb(0,0,9)}",
		SheetOrigin::Override,
	);
	assert!(errors.is_empty(), "{errors:?}");
	let a_style = style(&mut doc, a);
	assert_eq!(rgba(a_style.color(Property::Color))[0], 9, "beats a more specific !important");
	assert_eq!(rgba(a_style.color(Property::BackgroundColor))[2], 9, "beats an inline variable");
	assert_eq!(rgba(style(&mut doc, b).color(Property::Color))[0], 9, "beats inline style");
	// Replaced, it stays an override; an inline !important still wins.
	doc.replace_sheet_in("theme.css", "div{color:rgb(8,0,0)}", SheetOrigin::Override);
	doc.set_style(b, "color: rgb(4,0,0) !important");
	assert_eq!(rgba(style(&mut doc, a).color(Property::Color))[0], 8);
	assert_eq!(rgba(style(&mut doc, b).color(Property::Color))[0], 4, "inline !important wins");
	// Back in the author origin, its rules cascade like any author sheet's.
	doc.replace_sheet_in("theme.css", "div{color:rgb(7,0,0)}", SheetOrigin::Author);
	assert_eq!(rgba(style(&mut doc, a).color(Property::Color))[0], 1);
}

#[test]
fn user_sheets_rank_below_authors_but_their_important_beats_inline_important() {
	let mut doc = doc_with(".a{color:rgb(1,0,0)} .b{color:rgb(2,0,0)!important}");
	let body = doc.body();
	let a = el(&mut doc, body, Tag::Div, "a");
	let b = el(&mut doc, body, Tag::Div, "b");
	doc.set_style(b, "color: rgb(3,0,0) !important");
	let errors = doc.replace_sheet_in(
		"user.css",
		"#none, div{color:rgb(5,0,0)} .b{background-color:rgb(6,0,0)!important}",
		SheetOrigin::User,
	);
	assert!(errors.is_empty(), "{errors:?}");
	assert_eq!(rgba(style(&mut doc, a).color(Property::Color))[0], 1, "author beats user");
	assert_eq!(rgba(style(&mut doc, b).color(Property::Color))[0], 3, "inline !important");
	doc.replace_sheet_in("user.css", ".b{color:rgb(5,0,0)!important}", SheetOrigin::User);
	assert_eq!(rgba(style(&mut doc, b).color(Property::Color))[0], 5, "user !important wins");
}

#[test]
fn layers_rank_in_declaration_order_below_unlayered_rules() {
	let mut doc = doc_with(
		"@layer base, theme;
		 @layer theme { #x { color: rgb(2,0,0) } .y { color: rgb(2,0,0) } }
		 @layer base { #x.a { color: rgb(1,0,0) } .y { color: rgb(1,0,0) !important } }
		 .a { color: rgb(3,0,0) }
		 @layer theme.dark { .z { color: rgb(4,0,0) } }
		 @layer theme { .z { color: rgb(5,0,0) } }",
	);
	let body = doc.body();
	let x = el(&mut doc, body, Tag::Div, "a");
	doc.set_attr(x, "id", "x");
	let y = el(&mut doc, body, Tag::Div, "y");
	let z = el(&mut doc, body, Tag::Div, "z");
	let w = el(&mut doc, body, Tag::Div, "w");
	assert_eq!(
		rgba(style(&mut doc, x).color(Property::Color))[0],
		3,
		"unlayered beats every layer, whatever the specificity"
	);
	assert_eq!(
		rgba(style(&mut doc, y).color(Property::Color))[0],
		1,
		"!important in the first layer beats the later layer"
	);
	assert_eq!(
		rgba(style(&mut doc, z).color(Property::Color))[0],
		5,
		"a layer's own rules beat its sublayers'"
	);
	// A later sheet joins the layers by name and adds new ones after them.
	doc.add_sheet(
		"more.css",
		"@layer late { .w { color: rgb(9,0,0) } } @layer base { .w { color: rgb(6,0,0) } }",
	);
	assert_eq!(rgba(style(&mut doc, w).color(Property::Color))[0], 9, "`late` comes after `base`");
	// Without the sheet that declared `base` first, `late` comes first.
	doc.remove_sheet("test.css");
	assert_eq!(rgba(style(&mut doc, w).color(Property::Color))[0], 6, "`base` now beats `late`");
	let cascade = doc.cascade(w);
	let layers: Vec<Option<&str>> = cascade.rules.iter().map(|r| r.layer.as_deref()).collect();
	assert!(layers.contains(&Some("late")) && layers.contains(&Some("base")), "{layers:?}");
}

#[test]
fn sibling_sublayers_rank_in_declaration_order_within_their_parent() {
	let mut doc = doc_with(
		"@layer a.first, a.second, b;
		 @layer b { .p { color: rgb(3,0,0) } }
		 @layer a.second { .p, .q { color: rgb(2,0,0) } }
		 @layer a.first { .p, .q { color: rgb(1,0,0) } }",
	);
	let body = doc.body();
	let p = el(&mut doc, body, Tag::Div, "p");
	let q = el(&mut doc, body, Tag::Div, "q");
	assert_eq!(rgba(style(&mut doc, p).color(Property::Color))[0], 3, "`b` beats all of `a`");
	assert_eq!(rgba(style(&mut doc, q).color(Property::Color))[0], 2, "`second` beats `first`");
}

#[test]
fn deep_layers_rank_in_constant_stack() {
	stencil_thread::Builder::new("deep-layers", stencil_thread::Qos::User)
		.stack_size(256 * 1024)
		.spawn(|| {
			let deep = vec!["a"; 20_000].join(".");
			let mut doc = doc_with(&format!(
				"@layer {deep} {{ .x {{ color: rgb(1,0,0) }} .y {{ color: rgb(1,0,0) !important }} }}
				 @layer a.a {{ .x, .y {{ color: rgb(2,0,0) }} }}"
			));
			let body = doc.body();
			let x = el(&mut doc, body, Tag::Div, "x");
			let y = el(&mut doc, body, Tag::Div, "y");
			assert_eq!(
				rgba(style(&mut doc, x).color(Property::Color))[0],
				2,
				"an outer layer beats the layers nested in it"
			);
			assert_eq!(
				rgba(style(&mut doc, y).color(Property::Color))[0],
				1,
				"!important in the innermost layer beats the outer one"
			);
		})
		.expect("spawning the layer thread")
		.join()
		.expect("ranking 20000 nested layers");
}

#[test]
fn text_fields_get_spelling_error_and_custom_highlight_styles() {
	let mut doc = doc_with(
		".f{color:rgb(1,0,0);--paint:rgb(0,0,7)}
		 .f::highlight(tag){color:var(--paint)}
		 .f::highlight(chip){background-color:rgb(0,5,0)}
		 .red::spelling-error{text-decoration-color:rgb(0,0,3)}
		 div::highlight(tag){color:red}",
	);
	let body = doc.body();
	let field = el(&mut doc, body, Tag::Textarea, "f");
	let plain = el(&mut doc, body, Tag::Textarea, "");
	let div = el(&mut doc, body, Tag::Div, "");
	restyle(&mut doc);
	let styles = &doc.node(field).style;
	assert!(
		styles.pseudo.spelling_error.is_none(),
		"no rule, no style: the marks keep the default red"
	);
	let tag = crate::css::HighlightName::new("tag");
	let chip = crate::css::HighlightName::new("chip");
	let names: Vec<_> = styles.pseudo.highlights.iter().map(|(h, _)| *h).collect();
	assert_eq!(names, [tag, chip]);
	let tag_style = &styles.pseudo.highlights[0].1;
	assert_eq!(rgba(tag_style.color(Property::Color))[2], 7, "vars come from the field");
	let chip_style = &styles.pseudo.highlights[1].1;
	assert!(chip_style.is(Property::Color, Keyword::CurrentColor), "unset: the text's own color");
	assert_eq!(rgba(chip_style.color(Property::BackgroundColor))[1], 5);
	assert!(doc.node(plain).style.pseudo.highlights.is_empty());
	assert_eq!(doc.node(div).style.pseudo.highlights.len(), 1, "for the text within it");

	doc.add_class(plain, "red");
	restyle(&mut doc);
	let spelling = doc
		.node(plain)
		.style
		.pseudo
		.spelling_error
		.clone()
		.expect("a ::spelling-error style");
	assert_eq!(rgba(spelling.color(Property::TextDecorationColor))[2], 3);
	doc.add_sheet("other.css", "textarea::spelling-error{color:blue}");
	restyle(&mut doc);
	let spelling = doc
		.node(field)
		.style
		.pseudo
		.spelling_error
		.clone()
		.expect("a ::spelling-error style");
	assert_eq!(
		spelling.color(Property::TextDecorationColor),
		crate::input::spelling::MARK_COLOR,
		"rules that leave the mark color alone keep the default red"
	);
}

#[test]
fn accent_color_inherits_and_defaults_to_auto() {
	let mut doc = doc_with(
		":root{--accent:light-dark(rgb(1,0,0),rgb(2,0,0));accent-color:var(--accent)}
		 .dark{color-scheme:dark;accent-color:var(--accent)}
		 .own{accent-color:rgb(0,0,9)}",
	);
	let body = doc.body();
	let plain = el(&mut doc, body, Tag::Div, "");
	let dark = el(&mut doc, body, Tag::Div, "dark");
	let own = el(&mut doc, dark, Tag::Span, "own");
	let inner = el(&mut doc, own, Tag::Span, "");
	let accent = |doc: &mut Document, node| rgba(style(doc, node).color(Property::AccentColor));
	assert_eq!(accent(&mut doc, plain)[0], 1, "inherited from the root");
	assert_eq!(accent(&mut doc, dark)[0], 2, "light-dark() picked under the element's scheme");
	assert_eq!(accent(&mut doc, inner)[2], 9, "inherits a declared color");
	let mut bare = Document::new();
	let body = bare.body();
	assert!(style(&mut bare, body).is(Property::AccentColor, Keyword::Auto));
}

#[test]
fn sheets_replace_and_drop() {
	let mut doc = Document::new();
	doc.add_sheet("base.css", ".a{color:rgb(1,0,0)}");
	doc.add_sheet("patch.css", ".a{color:rgb(2,0,0)}");
	let body = doc.body();
	let a = el(&mut doc, body, Tag::Div, "a");
	assert_eq!(rgba(style(&mut doc, a).color(Property::Color))[0], 2, "patch registered last");
	assert!(
		doc.sheets()
			.iter()
			.any(|s| s.name == "patch.css" && s.rules == 1 && s.source == ".a{color:rgb(2,0,0)}"),
		"the patch is listed with its rule"
	);

	// Replacing swaps the rules under the same name.
	assert!(
		doc.replace_sheet("patch.css", ".a{color:rgb(3,0,0)}")
			.is_empty()
	);
	assert_eq!(rgba(style(&mut doc, a).color(Property::Color))[0], 3);

	// A replacement that no longer matches drops the old rule entirely.
	doc.replace_sheet("patch.css", ".b{color:rgb(4,0,0)}");
	assert_eq!(rgba(style(&mut doc, a).color(Property::Color))[0], 1, "back to base");

	// Dropping the patch leaves the base sheet's rule, and is idempotent.
	assert_eq!(doc.remove_sheet("patch.css"), 1);
	assert_eq!(rgba(style(&mut doc, a).color(Property::Color))[0], 1);
	assert_eq!(doc.remove_sheet("patch.css"), 0);
}

#[test]
fn dropping_a_program_sheet_does_not_compare_every_rule_pair() {
	use std::fmt::Write as _;

	const PANES: usize = 32;
	const RULES: usize = 256;
	let mut css = String::new();
	for i in 0..RULES {
		writeln!(css, ".row-{i} {{ width: 23px }}").unwrap();
	}

	let mut doc = doc_with(".row-0 { width: 19px }");
	for i in 0..PANES {
		let pane = format!("pane-{i}");
		assert!(doc.replace_scoped_sheet(&pane, &css, &pane).is_empty());
	}
	let body = doc.body();
	let first = el(&mut doc, body, Tag::Div, "");
	let last = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(first, "data-scope", "pane-0");
	doc.set_attr(last, "data-scope", format!("pane-{}", PANES - 1));
	let removed = el(&mut doc, first, Tag::Div, "row-0");
	let kept = el(&mut doc, last, Tag::Div, "row-0");
	assert_eq!(px(&style(&mut doc, removed), Property::Width), 23.0);
	assert_eq!(px(&style(&mut doc, kept), Property::Width), 23.0);

	super::sheet::SHEET_REMOVAL_CHECKS.set(0);
	assert_eq!(doc.remove_sheet("pane-0"), 1);
	let checks = super::sheet::SHEET_REMOVAL_CHECKS.get();
	assert_eq!(px(&style(&mut doc, removed), Property::Width), 19.0);
	assert_eq!(px(&style(&mut doc, kept), Property::Width), 23.0);
	assert!(checks <= 2 * PANES * RULES, "removing one sheet made {checks} identity checks");
}

#[test]
fn removing_sheets_with_the_same_name_preserves_intervening_sheets() {
	let mut doc = doc_with(".row { width: 20px; height: 21px }");
	doc.add_sheet("drop.css", ".row { width: 24px }");
	doc.add_sheet("keep.css", ".row { width: 25px }");
	doc.add_sheet("drop.css", ".row { height: 26px }");
	let body = doc.body();
	let row = el(&mut doc, body, Tag::Div, "row");
	let before = style(&mut doc, row);
	assert_eq!(px(&before, Property::Width), 25.0);
	assert_eq!(px(&before, Property::Height), 26.0);

	assert_eq!(doc.remove_sheet("drop.css"), 2);
	let after = style(&mut doc, row);
	assert_eq!(px(&after, Property::Width), 25.0);
	assert_eq!(px(&after, Property::Height), 21.0);
	doc.remove_sheet("keep.css");
	assert_eq!(px(&style(&mut doc, row), Property::Width), 20.0);
}

#[test]
fn wide_nested_selector_list_keeps_specificity_across_reload() {
	// Each `&` expands to 256 parents. Only the last group, past index
	// 65535, can beat the later ID rule: even the div inherits #other's
	// specificity, and .on raises it above the earlier bare `&` matches.
	let css =
		format!("#other,{}div {{ {}&.on {{ width: 12px }} }}", "a,".repeat(254), "&,".repeat(256));
	let mut doc = Document::new();
	let errors = doc.load_sheet("wide.css", &css, "wide.css".into());
	assert!(errors.is_empty(), "{errors:?}");
	doc.add_sheet("later.css", "#subject { width: 8px }");
	let body = doc.body();
	let div = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(div, "id", "subject");
	assert_eq!(px(&style(&mut doc, div), Property::Width), 8.0);
	doc.add_class(div, "on");
	assert_eq!(px(&style(&mut doc, div), Property::Width), 12.0);

	doc.reload_sheets(|file| {
		(file == Path::new("wide.css"))
			.then(|| "div.on { height: 16px }".to_owned())
			.ok_or(())
	});
	let reloaded = style(&mut doc, div);
	assert_eq!(px(&reloaded, Property::Width), 8.0);
	assert_eq!(px(&reloaded, Property::Height), 16.0);
}

#[test]
fn later_sheets_win_ties_wherever_their_rules_sit() {
	let mut doc = Document::new();
	doc.add_sheet("first.css", "\n\n\n\n.a{color:rgb(1,0,0)}");
	doc.add_sheet("second.css", ".a{color:rgb(2,0,0)}");
	doc.add_sheet("third.css", ".x{color:rgb(9,0,0)}");
	let body = doc.body();
	let a = el(&mut doc, body, Tag::Div, "a");
	assert_eq!(
		rgba(style(&mut doc, a).color(Property::Color))[0],
		2,
		"the later sheet wins although its rule is on an earlier line"
	);

	// Restyling a sheet keeps its place: the first sheet still loses.
	doc.replace_sheet("first.css", ".a{color:rgb(3,0,0)}");
	assert_eq!(rgba(style(&mut doc, a).color(Property::Color))[0], 2);
	let names: Vec<_> = doc.sheets().into_iter().map(|s| s.name).collect();
	assert_eq!(names, ["ua.css", "first.css", "second.css", "third.css"]);

	// A new name goes after every sheet, and specificity still comes first.
	doc.replace_sheet("patch.css", ".a{color:rgb(4,0,0)}");
	assert_eq!(rgba(style(&mut doc, a).color(Property::Color))[0], 4);
	doc.replace_sheet("first.css", "div.a{color:rgb(5,0,0)}");
	assert_eq!(rgba(style(&mut doc, a).color(Property::Color))[0], 5);
}

#[test]
fn compiled_file_applies_without_source_and_reloads_from_the_workspace() {
	let sheet = crate::Sheet { css: "", ..crate::sheet!("example.css", "ua.css") };
	let mut doc = Document::new();
	doc.remove_sheet("ua.css");
	doc.add_style(sheet);
	let body = doc.body();
	let div = el(&mut doc, body, Tag::Div, "test");
	assert!(style(&mut doc, div).is(Property::Display, Keyword::Block));
	if cfg!(any(stencil_shipping, feature = "strip-css")) {
		assert_eq!(sheet.file(), None);
	} else {
		assert_eq!(sheet.file().as_deref(), Some(Path::new("lib/ui/src/style/ua.css")));
		doc.reload_sheets(|file| {
			assert_eq!(file, Path::new("lib/ui/src/style/ua.css"));
			Ok::<_, ()>("div { display: flex }".into())
		});
		assert!(style(&mut doc, div).is(Property::Display, Keyword::Flex));
	}
}

#[test]
fn confined_sheet_edit_keeps_program_boundary_and_escape_filter() {
	let mut doc = doc_with(".row{color:rgb(1,0,0)}");
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(host, "data-scope", "program");
	let inside = el(&mut doc, host, Tag::Div, "row");
	let outside = el(&mut doc, body, Tag::Div, "row");
	doc.replace_scoped_sheet("program.css", ".row{color:rgb(2,0,0)}", "program");
	let errors = doc.replace_sheet(
		"program.css",
		"@layer panel { @scope { .row{color:rgb(3,0,0) !important; position:fixed} } }",
	);
	assert_eq!(errors.len(), 1);
	assert_eq!(rgba(style(&mut doc, inside).color(Property::Color))[0], 3);
	assert_eq!(rgba(style(&mut doc, outside).color(Property::Color))[0], 1);
	assert!(!style(&mut doc, inside).is(Property::Position, Keyword::Fixed));
}

#[test]
fn native_scope_hops_limits_and_specificity() {
	let mut doc = doc_with(
		"@scope (.inner) { .row {color:rgb(3,0,0)} :scope > .row {height:17px} }
		@scope (#outer) to (.stop) { .row {color:rgb(2,0,0)} }
		.row {color:rgb(1,0,0)} .row.strong {color:rgb(4,0,0)}",
	);
	let body = doc.body();
	let outer = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(outer, "id", "outer");
	let b = el(&mut doc, outer, Tag::Div, "");
	let row = el(&mut doc, b, Tag::Div, "row");
	assert_eq!(rgba(style(&mut doc, row).color(Property::Color))[0], 2);
	doc.add_class(b, "stop");
	assert_eq!(rgba(style(&mut doc, row).color(Property::Color))[0], 1);
	doc.add_class(b, "inner");
	doc.remove_class(b, "stop");
	assert_eq!(
		rgba(style(&mut doc, row).color(Property::Color))[0],
		3,
		"nearer scope wins at equal specificity against later outer rule"
	);
	assert_eq!(px(&style(&mut doc, row), Property::Height), 17.);
	doc.remove_class(b, "inner");
	doc.add_class(row, "strong");
	assert_eq!(
		rgba(style(&mut doc, row).color(Property::Color))[0],
		4,
		"scope root's id adds no specificity"
	);
}

#[test]
fn cached_scope_roots_follow_nested_boundaries_and_moves() {
	let mut doc = doc_with(
		"@scope (.inner) { .row {color:rgb(3,0,0)} }
		 @scope (.outer) { .row {color:rgb(2,0,0)} }
		 .row {color:rgb(1,0,0)}",
	);
	let body = doc.body();
	let outer = el(&mut doc, body, Tag::Div, "outer");
	let inner = el(&mut doc, outer, Tag::Div, "inner");
	let branch = el(&mut doc, inner, Tag::Div, "");
	let first = el(&mut doc, branch, Tag::Div, "row");
	let second = el(&mut doc, branch, Tag::Div, "row");
	let colors = |doc: &mut Document| {
		[first, second].map(|row| rgba(style(doc, row).color(Property::Color))[0])
	};
	assert_eq!(colors(&mut doc), [3, 3]);
	doc.remove_class(inner, "inner");
	assert_eq!(colors(&mut doc), [2, 2]);
	doc.add_class(inner, "inner");
	doc.append(body, branch);
	assert_eq!(colors(&mut doc), [1, 1]);
	doc.append(inner, branch);
	assert_eq!(colors(&mut doc), [3, 3]);
}

#[test]
fn ancestor_change_before_scope_pseudo_invalidates_scoped_subjects() {
	let mut doc = doc_with(
		"@scope (#bar) {
			html.outline :scope#bar { padding-left: 4px }
			html.outline :scope#bar .item { margin-left: 6px }
			html.divided :scope#bar { padding-left: 8px }
			html.divided :scope#bar .item { margin-left: 12px }
			html.accent :scope#bar .item:not(:scope) { margin-top: 9px }
		}",
	);
	let html = doc.root();
	let body = doc.body();
	let bar = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(bar, "id", "bar");
	let item = el(&mut doc, bar, Tag::Div, "item");
	doc.add_class(html, "outline");

	assert_eq!(px(&style(&mut doc, bar), Property::PaddingLeft), 4.0);
	assert_eq!(px(&style(&mut doc, item), Property::MarginLeft), 6.0);
	assert_eq!(px(&style(&mut doc, item), Property::MarginTop), 0.0);

	// Switching directly between two ancestor classes whose rules all
	// contain `:scope` must re-match both the scope root and descendants.
	doc.remove_class(html, "outline");
	doc.add_class(html, "divided");
	assert_eq!(px(&style(&mut doc, bar), Property::PaddingLeft), 8.0);
	assert_eq!(px(&style(&mut doc, item), Property::MarginLeft), 12.0);

	doc.remove_class(html, "divided");
	doc.add_class(html, "outline");
	assert_eq!(px(&style(&mut doc, bar), Property::PaddingLeft), 4.0);
	assert_eq!(px(&style(&mut doc, item), Property::MarginLeft), 6.0);

	// `:not(:scope)` in an invalidation subject must not invert into `:not(*)`.
	doc.add_class(html, "accent");
	assert_eq!(px(&style(&mut doc, item), Property::MarginTop), 9.0);
	doc.remove_class(html, "accent");
	assert_eq!(px(&style(&mut doc, item), Property::MarginTop), 0.0);
}

#[test]
fn an_ancestor_change_re_matches_scope_roots_not_what_is_below() {
	let mut doc = doc_with(
		"@scope (.edge) {
			html.inactive :scope { margin-left: 4px }
		}
		@scope (.side .card, #pinned) to (.stop) {
			html.inactive :scope { margin-left: 6px }
			html.inactive :scope > .item { margin-top: 7px }
		}",
	);
	let html = doc.root();
	let body = doc.body();
	let edge = el(&mut doc, body, Tag::Div, "edge");
	let nested = el(&mut doc, edge, Tag::Div, "edge");
	let side = el(&mut doc, body, Tag::Div, "side");
	let card = el(&mut doc, side, Tag::Div, "card");
	let item = el(&mut doc, card, Tag::Div, "item");
	let pinned = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(pinned, "id", "pinned");
	let plain = el(&mut doc, body, Tag::Div, "log");
	for _ in 0..20 {
		el(&mut doc, plain, Tag::Span, "line");
	}
	let margins = |doc: &mut Document| {
		[
			px(&style(doc, edge), Property::MarginLeft),
			px(&style(doc, nested), Property::MarginLeft),
			px(&style(doc, card), Property::MarginLeft),
			px(&style(doc, item), Property::MarginTop),
			px(&style(doc, pinned), Property::MarginLeft),
		]
	};
	assert_eq!(margins(&mut doc), [0.0; 5]);

	let mut want = vec![html, edge, nested, card, item, pinned];
	want.sort();
	for on in [true, false] {
		let mut restyled = restyled_by(&mut doc, |doc| {
			doc.toggle_class(html, "inactive", on);
		});
		restyled.sort();
		assert_eq!(restyled, want, "only the roots and the items below them re-match");
		let values = if on {
			[4.0, 4.0, 6.0, 7.0, 6.0]
		} else {
			[0.0; 5]
		};
		assert_eq!(margins(&mut doc), values);
	}

	// An element that becomes a root while the class is on takes the rule,
	// and loses it with its class.
	doc.add_class(html, "inactive");
	doc.add_class(plain, "edge");
	assert_eq!(px(&style(&mut doc, plain), Property::MarginLeft), 4.0);
	doc.remove_class(plain, "edge");
	assert_eq!(px(&style(&mut doc, plain), Property::MarginLeft), 0.0);
}

#[test]
fn scope_change_restyles_many_rows_even_when_their_selector_starts_outside() {
	// Past 32 rows the lookup asks the row index, past 1,024 the walk tests
	// what is below the card.
	for (boundary, count) in [(".on", 33), ("[data-on]", 33), (".on", 1025), ("[data-on]", 1025)] {
		// The plain rule shares its `.outer .row` lookup with the scoped one.
		let mut doc = doc_with(&format!(
			"{boundary} .outer .row {{ margin-right:7px }}
			@scope ({boundary}) {{
				:scope.card {{ .row {{ margin-left:3px }} }}
				.outer .row {{ margin-top:5px }}
			}}",
		));
		let body = doc.body();
		let outer = el(&mut doc, body, Tag::Div, "outer");
		let card = el(&mut doc, outer, Tag::Div, "card");
		let rows: Vec<_> = (0..count)
			.map(|_| el(&mut doc, card, Tag::Div, "row"))
			.collect();
		restyle(&mut doc);
		for on in [true, false] {
			match (boundary, on) {
				(".on", _) => doc.toggle_class(card, "on", on),
				(_, true) => doc.set_attr(card, "data-on", ""),
				(_, false) => doc.remove_attr(card, "data-on"),
			}
			restyle(&mut doc);
			for &row in &rows {
				let style = &doc.node(row).style.computed;
				let margins = [Property::MarginLeft, Property::MarginTop].map(|p| px(style, p));
				let expected = if on { [3.0, 5.0] } else { [0.0, 0.0] };
				assert_eq!(margins, expected, "{boundary}, {count} rows, on: {on}");
			}
		}
	}
}

#[test]
fn a_class_change_skips_rows_only_the_changed_card_holds() {
	for (css, scoped) in [
		(".card.on .card .row { margin-left:1px }", false),
		("@scope (.card.on .card) { .row { margin-left:1px } }", true),
	] {
		let mut doc = doc_with(css);
		let body = doc.body();
		let outer = el(&mut doc, body, Tag::Div, "card");
		for _ in 0..40 {
			el(&mut doc, outer, Tag::Div, "row");
		}
		let inner = el(&mut doc, outer, Tag::Div, "card");
		let row = el(&mut doc, inner, Tag::Div, "row");
		// The nested card itself becomes or stops being a scope root.
		let expected = if scoped {
			vec![outer, inner, row]
		} else {
			vec![outer, row]
		};
		for on in [true, false] {
			let restyled = restyled_by(&mut doc, |doc| doc.toggle_class(outer, "on", on));
			assert_eq!(restyled, expected, "{css}: only the nested card's row can change");
			let style = &doc.node(row).style.computed;
			assert_eq!(px(style, Property::MarginLeft), if on { 1.0 } else { 0.0 });
		}
	}
}

#[test]
fn saturated_descendant_keys_keep_scope_matching_and_other_keys_precise() {
	let mut doc = doc_with(
		".gate *, [data-mode] *, #panel * { padding-right:1px }
		 @scope (.gate[data-mode=on]#panel) { .row { margin-left:3px } }
		 @scope (.gate[data-extra=yes]) { .row { margin-top:5px } }",
	);
	let body = doc.body();
	let root = el(&mut doc, body, Tag::Div, "");
	let row = el(&mut doc, root, Tag::Div, "row");
	fillers(&mut doc, root, 5);
	assert_eq!(px(&style(&mut doc, row), Property::MarginLeft), 0.0);

	doc.add_class(root, "gate");
	doc.set_attr(root, "id", "panel");
	doc.set_attr(root, "data-mode", "off");
	assert_eq!(px(&style(&mut doc, row), Property::MarginLeft), 0.0);
	doc.set_attr(root, "data-mode", "on");
	assert_eq!(px(&style(&mut doc, row), Property::MarginLeft), 3.0);

	let restyled = restyled_by(&mut doc, |doc| doc.set_attr(root, "data-extra", "yes"));
	assert_eq!(restyled, [root, row], "another attribute key stays precise");
	assert_eq!(px(&style(&mut doc, row), Property::MarginTop), 5.0);

	doc.set_attr(root, "id", "other");
	assert_eq!(px(&style(&mut doc, row), Property::MarginLeft), 0.0);
	doc.set_attr(root, "id", "panel");
	assert_eq!(px(&style(&mut doc, row), Property::MarginLeft), 3.0);
	doc.remove_class(root, "gate");
	let s = style(&mut doc, row);
	assert_eq!(px(&s, Property::MarginLeft), 0.0);
	assert_eq!(px(&s, Property::MarginTop), 0.0);
}

/// The chat sheets' shape: `[data-theme='dark'] :scope …` reaches past the
/// scope root to the document's theme while its subject stays in scope.
#[test]
fn a_compound_left_of_scope_matches_the_roots_ancestors() {
	let mut doc = doc_with(
		"@scope (.sf-chat-reader) { :scope .row {color:rgb(1,0,0)} [data-theme='dark'] :scope .row \
		 {color:rgb(2,0,0)} }",
	);
	let body = doc.body();
	let region = el(&mut doc, body, Tag::Div, "sf-chat-reader");
	let row = el(&mut doc, region, Tag::Div, "row");
	let outside = el(&mut doc, body, Tag::Div, "row");
	assert_eq!(rgba(style(&mut doc, row).color(Property::Color))[0], 1);
	let root = doc.root();
	doc.set_attr(root, "data-theme", "dark");
	assert_eq!(rgba(style(&mut doc, row).color(Property::Color))[0], 2);
	assert_eq!(rgba(style(&mut doc, outside).color(Property::Color))[0], 0, "out of scope");
}

/// The transcript, a later region sheet and a chat skin scope the same
/// region element: at equal specificity and proximity the later sheet wins,
/// as it did unscoped; an unscoped rule of equal specificity loses to them
/// all wherever it stands, so its overrides move into a scope too.
#[test]
fn a_later_same_specificity_scoped_override_wins_by_source_order() {
	let mut doc = doc_with(
		"@scope (.sf-main) { :scope .row {color:rgb(1,0,0); height:11px} }
		 .sf-main .row {color:rgb(9,0,0)}",
	);
	assert!(
		doc.add_sheet(
			"later.css",
			"@scope (.sf-region) { :scope.sf-dock .row, :scope .row {height:13px} }
			 @scope (.sf-chat-reader) { :scope .row {color:rgb(2,0,0)} }",
		)
		.is_empty()
	);
	let body = doc.body();
	let region = el(&mut doc, body, Tag::Div, "sf-region sf-main sf-chat-reader");
	let row = el(&mut doc, region, Tag::Div, "row");
	let s = style(&mut doc, row);
	assert_eq!(rgba(s.color(Property::Color))[0], 2, "the later skin sheet's rule");
	assert_eq!(px(&s, Property::Height), 13., "the later region sheet's rule");
	doc.remove_class(region, "sf-chat-reader");
	assert_eq!(
		rgba(style(&mut doc, row).color(Property::Color))[0],
		1,
		"the scoped transcript rule beats the later unscoped one of equal specificity"
	);
}

/// A chat skin is limited by the others: a console region nested in a
/// reader region takes none of the reader's rules, only its own.
#[test]
fn a_skin_scope_excludes_another_skins_region() {
	let mut doc = doc_with(
		"@scope (.sf-chat-reader) to (.sf-chat-spine, .sf-chat-console) { :scope .row \
		 {color:rgb(1,0,0); height:11px} }
		 @scope (.sf-chat-console) to (.sf-chat-reader, .sf-chat-spine) { :scope .row {color:rgb(2,0,0)} \
		 }",
	);
	let body = doc.body();
	let reader = el(&mut doc, body, Tag::Div, "sf-chat-reader");
	let row = el(&mut doc, reader, Tag::Div, "row");
	let console = el(&mut doc, reader, Tag::Div, "sf-chat-console");
	let inner = el(&mut doc, console, Tag::Div, "row");
	assert_eq!(rgba(style(&mut doc, row).color(Property::Color))[0], 1);
	assert_eq!(px(&style(&mut doc, row), Property::Height), 11.);
	let s = style(&mut doc, inner);
	assert_eq!(rgba(s.color(Property::Color))[0], 2);
	assert!(
		!matches!(s.get(Property::Height), Value::Length(Length::Px(h)) if *h == 11.0),
		"the reader's rule stops at the console region"
	);
}

/// Scopes with limits share roots across sheets, so the walk cache keys by
/// the whole chain: siblings, nested roots and limits below a root each
/// resolve as an isolated probe does.
#[test]
fn cached_scope_limits_agree_with_isolated_resolution() {
	let mut doc = doc_with(
		"@scope (.root) to (.stop) { .row {color:rgb(1,0,0)} }
		 @scope (.root) to (.halt) { .row {height:13px} }",
	);
	let body = doc.body();
	let root = el(&mut doc, body, Tag::Div, "root");
	let plain = el(&mut doc, root, Tag::Div, "row");
	let stopped = el(&mut doc, root, Tag::Div, "stop");
	let under_stop = el(&mut doc, stopped, Tag::Div, "row");
	let halted = el(&mut doc, root, Tag::Div, "halt");
	let under_halt = el(&mut doc, halted, Tag::Div, "row");
	let nested = el(&mut doc, stopped, Tag::Div, "root");
	let under_nested = el(&mut doc, nested, Tag::Div, "row");
	let stop_row = el(&mut doc, root, Tag::Div, "row stop");
	restyle(&mut doc);
	let color =
		|doc: &Document, n: NodeId| rgba(doc.node(n).style.computed.color(Property::Color))[0];
	let tall = |doc: &Document, n: NodeId| {
		matches!(
			doc.node(n).style.computed.get(Property::Height),
			Value::Length(Length::Px(h)) if *h == 13.0
		)
	};
	assert_eq!(color(&doc, plain), 1, "the root applies");
	assert_ne!(color(&doc, under_stop), 1, "a sibling's stop does not poison the cache");
	assert_eq!(color(&doc, under_nested), 1, "a root inside a limit still scopes its subtree");
	assert_ne!(color(&doc, stop_row), 1, "a limit on the subject excludes the root above");
	assert_eq!(color(&doc, under_halt), 1, "another sheet's limit does not apply");
	assert!(tall(&doc, plain), "the halt chain applies under the same root");
	assert!(tall(&doc, under_stop), "the halt chain resolves independently of the stop chain");
	assert!(!tall(&doc, under_halt), "a limit on the subject excludes the root above");
	assert!(tall(&doc, under_nested));
}

#[test]
fn scoped_limits_naming_scope_still_resolve_per_root() {
	let mut doc = doc_with("@scope (.outer) to (:scope > .stop) { .row {color:rgb(2,0,0)} }");
	let body = doc.body();
	let outer = el(&mut doc, body, Tag::Div, "outer");
	let good = el(&mut doc, outer, Tag::Div, "good");
	let ok = el(&mut doc, good, Tag::Div, "row");
	let stop = el(&mut doc, outer, Tag::Div, "stop");
	let stopped = el(&mut doc, stop, Tag::Div, "row");
	assert_eq!(rgba(style(&mut doc, ok).color(Property::Color))[0], 2);
	assert_ne!(rgba(style(&mut doc, stopped).color(Property::Color))[0], 2);
}

#[test]
fn component_parts_and_reload_keep_host_boundary() {
	let mut doc = doc_with(".card::part(label){color:rgb(5,0,0)}");
	const CARD: crate::Sheet = crate::Sheet {
		include: Some(("src/widget.rs", "card.css")),
		..crate::css!("card.css", ":host{padding:2px}.row{height:20px}.control{width:37px}")
	};
	const COMPACT: crate::Sheet = crate::css! { "compact.css" =>
		html.compact :host { padding: 1px }
		@scope (html.compact) { .row { height: 12px } }
	};
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "card");
	doc.attach_component_sheets(host, "card", &[CARD, COMPACT]);
	let own = el(&mut doc, host, Tag::Div, "row");
	doc.set_attr(own, "part", "icon label");
	let other = el(&mut doc, host, Tag::Div, "control");
	doc.set_attr(other, "data-component", "other");
	let private = el(&mut doc, other, Tag::Div, "row control");
	doc.set_attr(private, "part", "label");
	assert_eq!(px(&style(&mut doc, host), Property::PaddingLeft), 2.);
	assert_eq!(rgba(style(&mut doc, own).color(Property::Color))[0], 5);
	assert_ne!(rgba(style(&mut doc, private).color(Property::Color))[0], 5);
	assert_eq!(px(&style(&mut doc, own), Property::Height), 20.);
	assert_eq!(px(&style(&mut doc, other), Property::Width), 37.);
	assert!(style(&mut doc, private).is(Property::Width, Keyword::Auto));
	doc.use_sheet_reader(|file| {
		if file.ends_with("card.css") {
			Ok(".row{height:45px}".into())
		} else {
			Err(())
		}
	});
	assert_eq!(px(&style(&mut doc, own), Property::Height), 45.);
	let root = doc.root();
	doc.add_class(root, "compact");
	assert_eq!(px(&style(&mut doc, host), Property::PaddingLeft), 1.);
	assert_eq!(px(&style(&mut doc, own), Property::Height), 12.);
	assert!(style(&mut doc, private).is(Property::Height, Keyword::Auto));
	doc.remove_class(root, "compact");
	assert_eq!(px(&style(&mut doc, own), Property::Height), 45.);
	let late = el(&mut doc, body, Tag::Div, "row");
	doc.attach_component_sheets(late, "preview", &[CARD]);
	assert_eq!(px(&style(&mut doc, late), Property::Height), 45.);
}

#[test]
fn a_component_host_can_itself_be_an_exported_part() {
	const ROW: crate::Sheet = crate::css!("row.css", ".chord::part(key){width:17px}");
	let mut doc = Document::new();
	let body = doc.body();
	let row = el(&mut doc, body, Tag::Div, "");
	doc.attach_component_sheets(row, "row", &[ROW]);
	let chord = el(&mut doc, row, Tag::Span, "chord");
	doc.set_attr(chord, "data-component", "chord");
	let key = el(&mut doc, chord, Tag::Span, "");
	doc.set_attr(key, "data-component", "cap");
	doc.set_attr(key, "part", "key");
	let inside = el(&mut doc, key, Tag::Span, "");
	doc.set_attr(inside, "part", "key");
	assert_eq!(px(&style(&mut doc, key), Property::Width), 17.);
	assert!(style(&mut doc, inside).is(Property::Width, Keyword::Auto));
}

#[test]
fn container_size_does_not_read_queried_descendants() {
	let mut doc = doc_with(
		".outer{container: box / size; contain-intrinsic-height:40px;width:90px}
		.inner{container: box / inline-size;width:20px} .leaf{height:150px; opacity:.2}
		@container box (height:40px){.leaf{opacity:.7}}
		@container box (width > 30px){.leaf{height:300px}}",
	);
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "outer");
	let inner = el(&mut doc, host, Tag::Div, "inner");
	let child = el(&mut doc, inner, Tag::Div, "leaf");
	doc.update(doc.now);
	assert_eq!(doc.content_size(host).h, 40., "size containment ignores tall descendants");
	assert_eq!(
		doc.nodes[child].style.computed.number(Property::Opacity),
		Some(0.7),
		"height uses the outer eligible size container"
	);
	assert_eq!(doc.content_size(child).h, 150., "width uses the nearer inline-size container");
}

#[test]
fn container_bound_tracks_inherited_cell_length_and_local_width() {
	let mut doc = doc_with(
		".region { zoom: 2 }
		.diff { container: sf-diff / inline-size; width: 896px }
		.leaf { --sf-cw: 1px }
		@container sf-diff (width > calc(112 * var(--sf-cw))) { .leaf { opacity: .5 } }",
	);
	let body = doc.body();
	let region = el(&mut doc, body, Tag::Div, "region");
	let diff = el(&mut doc, region, Tag::Div, "diff");
	let leaf = el(&mut doc, diff, Tag::Div, "leaf");
	let cell = |px| crate::InlineStyle::new().with_var("--sf-cw", Length::Px(px));
	let opacity = |doc: &mut Document| {
		doc.update(doc.now);
		doc.nodes[leaf].style.computed.number(Property::Opacity)
	};
	assert_eq!(opacity(&mut doc), Some(1.), "a descendant cannot supply the bound");
	doc.set_style(region, cell(7.5));
	assert_eq!(opacity(&mut doc), Some(0.5));
	doc.set_style(region, cell(8.));
	assert_eq!(opacity(&mut doc), Some(1.), "strict comparison at exactly 112 cells");
	doc.set_style(diff, "width:897px");
	assert_eq!(opacity(&mut doc), Some(0.5), "resize uses the new threshold");
	doc.set_style(diff, "width:897px; --sf-cw:9px");
	assert_eq!(opacity(&mut doc), Some(1.), "container overrides the region");
	doc.set_style(diff, "width:897px; --sf-cw:var(--sf-cw)");
	assert_eq!(opacity(&mut doc), Some(1.), "an invalid bound cannot match");
	doc.set_style(diff, "width:897px");
	assert_eq!(opacity(&mut doc), Some(0.5), "recovery reads the inherited length again");
}

#[test]
fn container_bound_scales_a_unitless_extremum_by_a_length() {
	let mut doc = doc_with(
		".diff { container: c / inline-size; width: 200px; --cw: 10px; --tab: 4 }
		@container c (width > calc(max(2 * var(--tab) + 11, 3) * var(--cw))) { .leaf { opacity: .5 } }",
	);
	let body = doc.body();
	let diff = el(&mut doc, body, Tag::Div, "diff");
	let leaf = el(&mut doc, diff, Tag::Div, "leaf");
	let opacity = |doc: &mut Document| {
		doc.update(doc.now);
		doc.nodes[leaf].style.computed.number(Property::Opacity)
	};
	assert_eq!(opacity(&mut doc), Some(0.5), "19 cells of 10px fit in 200px");
	doc.set_style(diff, "--tab: 8");
	assert_eq!(opacity(&mut doc), Some(1.), "27 cells do not");
}

#[test]
fn container_nested_breakpoints_settle_and_resize() {
	let mut doc = doc_with(
		".query { container: pane / inline-size; width:4px; height:12px }
		@container pane (10px <= width < 100px) { .query {width:50px} .leaf {opacity:.25} }
		@container pane (height > 0px) { .leaf {opacity:.5} }",
	);
	let body = doc.body();
	let outer = el(&mut doc, body, Tag::Div, "query");
	doc.set_style(outer, "width:50px;zoom:2");
	let mut inner = outer;
	for _ in 0..7 {
		inner = el(&mut doc, inner, Tag::Div, "query");
	}
	let child = el(&mut doc, inner, Tag::Div, "leaf");
	doc.update(doc.now);
	assert_eq!(
		doc.nodes[child].style.computed.number(Property::Opacity),
		Some(0.25),
		"one flush settles all named queries; an inline-size container cannot answer a height query"
	);
	doc.set_style(outer, "width:100px;zoom:2");
	doc.update(doc.now);
	assert_eq!(doc.nodes[child].style.computed.number(Property::Opacity), Some(1.));
	doc.append(body, child);
	doc.remove(outer);
	doc.update(doc.now);
	assert_eq!(doc.nodes[child].style.computed.number(Property::Opacity), Some(1.));
}

/// A container whose own answer changes its width has no settled layout: a
/// flush ends anyway, on the same answer each time, and the container goes
/// on observing its size.
#[test]
fn container_query_that_resizes_its_container_ends_the_flush() {
	// Matched, the item takes the column's second line and halves its width.
	let mut doc = doc_with(
		".column { display:flex; flex-flow:column wrap; height:100px; width:400px }
		.first { height:50px }
		.item { container-type:inline-size }
		.leaf { height:10px }
		@container (width > 250px) { .leaf { height:60px } }",
	);
	let body = doc.body();
	let column = el(&mut doc, body, Tag::Div, "column");
	el(&mut doc, column, Tag::Div, "first");
	let item = el(&mut doc, column, Tag::Div, "item");
	let leaf = el(&mut doc, item, Tag::Div, "leaf");
	let height = |doc: &mut Document, width: &str| {
		doc.set_style(column, width);
		doc.update(doc.now);
		assert!(!doc.needs_flush(), "nothing is left for the next frame");
		doc.box_size(leaf).h
	};
	assert_eq!(height(&mut doc, "width:400px"), 10.);
	assert_eq!(height(&mut doc, "width:420px"), 10., "resized, it ends on the same answer");
	assert_eq!(height(&mut doc, "width:600px"), 60., "wide enough on a line of its own");
	assert_eq!(height(&mut doc, "width:200px"), 10., "too narrow either way");
}

/// Hiding and showing a query container re-matches its contents only when a
/// breakpoint they observe changed meanwhile, and they go on observing it.
#[test]
fn hidden_container_keeps_its_answers_until_one_changes() {
	const LEAVES: usize = 20;
	for retention in [EAGER, DEFERRED] {
		let mut doc = doc_with(
			".pane { container: pane / inline-size } .off { display: none }
			@container pane (width < calc(10 * var(--u))) { .leaf { opacity: .5 } }",
		);
		let body = doc.body();
		let pane = el(&mut doc, body, Tag::Div, "pane");
		doc.set_retention(pane, retention);
		doc.set_style(pane, "width: 200px; --u: 10px");
		let leaves: Vec<_> = (0..LEAVES)
			.map(|_| el(&mut doc, pane, Tag::Div, "leaf"))
			.collect();
		let opacity = |doc: &mut Document| {
			doc.update(doc.now);
			let style = &doc.nodes[leaves[LEAVES - 1]].style.computed;
			style.number(Property::Opacity).unwrap_or(1.)
		};
		// Hides the pane, restyles it as `style` meanwhile, shows it again;
		// the opacity its contents show with and the elements restyled.
		let blink = |doc: &mut Document, style: &str| {
			let before = doc.flush_times.restyled;
			doc.add_class(pane, "off");
			doc.update(doc.now);
			doc.set_style(pane, style);
			doc.update(doc.now);
			doc.remove_class(pane, "off");
			(opacity(doc), (doc.flush_times.restyled - before) as usize)
		};
		assert_eq!(opacity(&mut doc), 1.);

		let (shown, restyled) = blink(&mut doc, "width: 200px; --u: 10px");
		assert_eq!(shown, 1.);
		assert!(restyled < LEAVES, "{restyled} restyled, no breakpoint crossed");

		assert_eq!(blink(&mut doc, "width: 80px; --u: 10px").0, 0.5, "narrowed while hidden");
		let (shown, restyled) = blink(&mut doc, "width: 80px; --u: 10px");
		assert_eq!(shown, 0.5);
		assert!(restyled < LEAVES, "{restyled} restyled, a matched query still holds");

		doc.set_style(pane, "width: 200px; --u: 10px");
		assert_eq!(opacity(&mut doc), 1., "shown again, its size is still observed");
		assert_eq!(blink(&mut doc, "width: 200px; --u: 30px").0, 0.5, "the bound moved while hidden");
		assert_eq!(
			blink(&mut doc, "width: 200px; --u: 30px; display: contents").0,
			1.,
			"shown without a box, it answers no query"
		);
	}
}

#[test]
fn starting_style_restarts_on_ancestor_reveal() {
	let mut doc = doc_with(
		".row {opacity:1;transition:opacity 100ms linear;
		@starting-style {opacity:0}} .off {display:none}",
	);
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "");
	let row = el(&mut doc, host, Tag::Div, "row");
	doc.update(0.);
	doc.update(110.);
	doc.add_class(host, "off");
	doc.update(120.);
	doc.remove_class(host, "off");
	doc.update(130.);
	doc.update(180.);
	let opacity = doc.nodes[row]
		.style
		.computed
		.number(Property::Opacity)
		.unwrap();
	assert!((opacity - 0.5).abs() < 0.01, "revealing a clean subtree starts the transition");
}

#[test]
fn starting_style_only_supplies_first_transition() {
	let mut doc = doc_with(
		".row {opacity:1;transition:opacity 100ms linear;
		@starting-style { opacity:0 } } .row.dim {opacity:.5}",
	);
	let body = doc.body();
	let row = el(&mut doc, body, Tag::Div, "row");
	doc.update(0.);
	doc.update(50.);
	let opacity = |doc: &Document| {
		doc.nodes[row]
			.style
			.computed
			.number(Property::Opacity)
			.unwrap()
	};
	assert!((opacity(&doc) - 0.5).abs() < 0.01);
	doc.update(100.);
	assert_eq!(opacity(&doc), 1.);
	doc.add_class(row, "dim");
	doc.update(101.);
	doc.update(151.);
	assert!(
		(opacity(&doc) - 0.75).abs() < 0.01,
		"subsequent transitions start at the actual previous value"
	);
}

#[test]
fn reload_swaps_changed_files_in_place_and_keeps_unreadable_ones() {
	let mut doc = Document::new();
	doc.load_sheet("first.css", ".a{color:rgb(1,0,0)}", "first.css".into());
	doc.load_sheet("second.css", ".a{color:rgb(2,0,0)}", "second.css".into());
	doc.load_sheet("gone.css", ".b{color:rgb(9,0,0)}", "gone.css".into());
	doc.add_sheet("inline.css", ".c{color:rgb(9,0,0)}");
	let body = doc.body();
	let a = el(&mut doc, body, Tag::Div, "a");
	let b = el(&mut doc, body, Tag::Div, "b");
	// On disk: every file as loaded, but first.css edited and gone.css deleted.
	let mut disk: HashMap<PathBuf, String> = doc
		.sheets()
		.into_iter()
		.filter_map(|s| Some((s.file?.to_owned(), s.source.to_owned())))
		.collect();
	disk.remove(Path::new("gone.css"));
	let mut reload = |doc: &mut Document, first: &str| {
		disk.insert("first.css".into(), first.to_owned());
		doc.reload_sheets(|file| disk.get(file).cloned().ok_or(()))
			.into_iter()
			.map(|r| (r.name, r.outcome.is_ok()))
			.collect::<Vec<_>>()
	};

	// The edited sheet keeps its place: the later sheet still wins the tie.
	let changed = reload(&mut doc, ".a{color:rgb(3,0,0)}");
	assert_eq!(changed, [("first.css".to_owned(), true), ("gone.css".to_owned(), false)]);
	assert_eq!(rgba(style(&mut doc, a).color(Property::Color))[0], 2);
	assert_eq!(rgba(style(&mut doc, b).color(Property::Color))[0], 9, "unreadable stays");
	let names: Vec<_> = doc.sheets().into_iter().map(|s| s.name).collect();
	assert_eq!(names, ["ua.css", "first.css", "second.css", "gone.css", "inline.css"]);

	// Its new rules apply; an unchanged file is not reported again.
	let changed = reload(&mut doc, "div.a{color:rgb(4,0,0)}");
	assert_eq!(changed, [("first.css".to_owned(), true), ("gone.css".to_owned(), false)]);
	assert_eq!(rgba(style(&mut doc, a).color(Property::Color))[0], 4);
	let changed = reload(&mut doc, "div.a{color:rgb(4,0,0)}");
	assert_eq!(changed, [("gone.css".to_owned(), false)]);
}

#[test]
fn nested_rules_cascade_like_their_flat_selectors() {
	let mut doc = Document::new();
	doc.add_sheet(
		"t.css",
		".card{color:rgb(1,0,0);&.on{color:rgb(2,0,0)}.title{color:rgb(3,0,0)}color:rgb(4,0,0)}",
	);
	let body = doc.body();
	let card = el(&mut doc, body, Tag::Div, "card");
	let title = el(&mut doc, card, Tag::Span, "title");
	assert_eq!(rgba(style(&mut doc, title).color(Property::Color))[0], 3);
	assert_eq!(
		rgba(style(&mut doc, card).color(Property::Color))[0],
		4,
		"the trailing declaration comes after the first"
	);
	doc.add_class(card, "on");
	assert_eq!(rgba(style(&mut doc, card).color(Property::Color))[0], 2, "`&.on` outranks `.card`");
}

#[test]
fn var_substitution_and_dark_theme() {
	let mut doc = doc_with(
		":root{--accent-rgb:61,111,255;--t1:#1b1c20}
		 [data-theme=dark]{--accent-rgb:79,134,255;--t1:#ededed}
		 .x{background-color:rgba(var(--accent-rgb),.22);color:var(--t1)}
		 .y{color:var(--missing)}",
	);
	let body = doc.body();
	let x = el(&mut doc, body, Tag::Div, "x");
	let y = el(&mut doc, x, Tag::Div, "y");
	let s = style(&mut doc, x);
	assert_eq!(rgba(s.color(Property::BackgroundColor)), [61, 111, 255, 22]);
	assert_eq!(rgba(s.color(Property::Color)), [0x1b, 0x1c, 0x20, 100]);
	assert_eq!(s.var("--accent-rgb"), Some("61,111,255"));
	// Invalid at computed-value time: `color` behaves as `unset` (inherits).
	assert_eq!(rgba(style(&mut doc, y).color(Property::Color)), [0x1b, 0x1c, 0x20, 100]);

	let root = doc.root();
	doc.set_attr(root, "data-theme", "dark");
	let s = style(&mut doc, x);
	assert_eq!(rgba(s.color(Property::BackgroundColor)), [79, 134, 255, 22]);
	assert_eq!(rgba(s.color(Property::Color)), [0xed, 0xed, 0xed, 100]);
	assert_eq!(rgba(style(&mut doc, y).color(Property::Color)), [0xed, 0xed, 0xed, 100]);
}

#[test]
fn an_invalid_custom_property_leaves_its_readers_their_fallbacks() {
	let mut doc = doc_with(
		".x{--late:var(--b,no);--a:var(--missing);--b:var(--a,rgb(0,128,0));color:var(--b);
		    --off:initial;--c:var(--off,1px);--d:var(--d\\62,2px)}
		 .y{--self:var(--self,1px);--p:var(--q,2px);--q:var(--p,3px);--r:var(--p,4px);
		    --s:var(--ok,var(--s));--ok:5px;
		    --t:var(--missing) var(--u);--u:var(--t,6px);
		    --k:var(--l) var(--m);--l:var(--k,7px);--m:var(--l,8px)}",
	);
	let body = doc.body();
	let x = el(&mut doc, body, Tag::Div, "x");
	let s = style(&mut doc, x);
	assert_eq!(rgba(s.color(Property::Color)), [0, 128, 0, 100]);
	assert_eq!(s.var("--a"), None);
	assert_eq!(s.var("--late"), Some("rgb(0,128,0)"));
	assert_eq!(s.var("--c"), Some("1px"));
	assert_eq!(s.var("--d"), Some("2px"), "another name, escaped");

	let y = el(&mut doc, body, Tag::Div, "y");
	let s = style(&mut doc, y);
	// Every property of a cycle is invalid, whatever its own fallback.
	for name in ["--self", "--p", "--q", "--s", "--t", "--u", "--k", "--l", "--m"] {
		assert_eq!(s.var(name), None, "{name}");
	}
	assert_eq!(s.var("--r"), Some("4px"));
}

#[test]
fn comments_in_var_arguments_do_not_create_cycles_or_start_fallbacks() {
	let mut doc = doc_with(
		".x{--a:var(--missing /* (var(--a)) */,7px);
		    --b:var(--missing /* old, var(--b) */,9px);
		    margin-left:var(--a,1px);margin-top:var(--b,1px)}",
	);
	let body = doc.body();
	let x = el(&mut doc, body, Tag::Div, "x");
	let s = style(&mut doc, x);
	assert_eq!(px(&s, Property::MarginLeft), 7.0);
	assert_eq!(px(&s, Property::MarginTop), 9.0);
}

#[test]
fn a_long_chain_of_custom_properties_resolves_in_any_order() {
	const N: usize = 1000;
	let mut steps: Vec<_> = (0..N)
		.map(|k| format!("--v{k}:var(--v{});", k + 1))
		.collect();
	steps.push(format!("--v{N}:rgb(0,128,0);"));
	let down = steps.concat();
	steps.reverse();
	let up = steps.concat();
	// The last one reads the first: all of them are in the cycle.
	let ring = down.replace("rgb(0,128,0)", "var(--v0,1px)");
	let mut doc = doc_with(&format!(
		".x{{{down}color:var(--v63,red)}}.y{{{up}color:var(--v0,red)}}.z{{{ring}}}"
	));
	let body = doc.body();
	for class in ["x", "y"] {
		let el = el(&mut doc, body, Tag::Div, class);
		let s = style(&mut doc, el);
		assert_eq!(rgba(s.color(Property::Color)), [0, 128, 0, 100], "{class}");
		assert_eq!(s.var("--v0"), Some("rgb(0,128,0)"), "{class}");
	}
	let z = el(&mut doc, body, Tag::Div, "z");
	let s = style(&mut doc, z);
	assert_eq!([s.var("--v0"), s.var("--v500"), s.var("--v1000")], [None; 3]);
}

#[test]
fn custom_properties_doubling_at_every_step_stop_at_a_limit() {
	let steps: Vec<_> = (1..=22)
		.rev()
		.map(|k| format!("--v{k}:var(--v{0})var(--v{0});", k - 1))
		.collect();
	let mut doc = doc_with(&format!(".x{{{}--v0:x;--w:var(--v22,none)}}", steps.concat()));
	let body = doc.body();
	let x = el(&mut doc, body, Tag::Div, "x");
	let s = style(&mut doc, x);
	assert_eq!(s.var("--v4"), Some(&*"x".repeat(16)));
	assert!(s.var("--v22").is_none());
	assert_eq!(s.var("--w"), Some("none"));
}

#[test]
fn light_dark_follows_the_inherited_color_scheme() {
	let mut doc = doc_with(
		":root{color-scheme:light;--paint:light-dark(#1b1c20,#ededed)}
		 [data-theme=dark]{color-scheme:dark}
		 .x{color:var(--paint);background-color:rgb(from light-dark(#3d6fff,#5a8cff) r g b / 22%)}
		 .y{color-scheme:dark;border-top:1px solid light-dark(red,blue)}
		 .z{color:light-dark(red)}",
	);
	let body = doc.body();
	let x = el(&mut doc, body, Tag::Div, "x");
	let y = el(&mut doc, x, Tag::Div, "y x");
	let z = el(&mut doc, x, Tag::Div, "z");
	let s = style(&mut doc, x);
	assert_eq!(rgba(s.color(Property::Color)), [0x1b, 0x1c, 0x20, 100]);
	assert_eq!(rgba(s.color(Property::BackgroundColor)), [61, 111, 255, 22]);
	// An element's own `color-scheme` decides for its declarations, var() or
	// shorthand alike; a malformed call is invalid at computed-value time.
	let s = style(&mut doc, y);
	assert_eq!(rgba(s.color(Property::Color)), [0xed, 0xed, 0xed, 100]);
	assert_eq!(rgba(s.color(Property::BorderTopColor)), [0, 0, 255, 100]);
	assert_eq!(rgba(style(&mut doc, z).color(Property::Color)), [0x1b, 0x1c, 0x20, 100]);

	let root = doc.root();
	doc.set_attr(root, "data-theme", "dark");
	let s = style(&mut doc, x);
	assert_eq!(rgba(s.color(Property::Color)), [0xed, 0xed, 0xed, 100]);
	assert_eq!(rgba(s.color(Property::BackgroundColor)), [90, 140, 255, 22]);
	assert_eq!(rgba(style(&mut doc, z).color(Property::Color)), [0xed, 0xed, 0xed, 100]);
}

#[test]
fn inheritance_absolutizes_em() {
	let mut doc = doc_with(
		"body{color:#1b1c20;font-size:14px;letter-spacing:-.003em;line-height:1.5}
		 .big{font-size:2em;padding-left:1em;width:calc(50% - 1em)}
		 .pct{font-size:50%;line-height:150%}",
	);
	let body = doc.body();
	let span = el(&mut doc, body, Tag::Span, "big");
	let inner = el(&mut doc, span, Tag::Span, "pct");
	let s = style(&mut doc, span);
	assert_eq!(rgba(s.color(Property::Color)), [0x1b, 0x1c, 0x20, 100]);
	assert!((px(&s, Property::LetterSpacing) + 0.042).abs() < 1e-5, "inherits the body's px value");
	assert_eq!(px(&s, Property::FontSize), 28.0);
	assert_eq!(px(&s, Property::PaddingLeft), 28.0);
	assert_eq!(s.number(Property::LineHeight), Some(1.5), "numbers stay numbers");
	assert_eq!(s.px(Property::Width, 200.0), 100.0 - 28.0, "calc keeps % and converts em");
	let s = style(&mut doc, inner);
	assert_eq!(px(&s, Property::FontSize), 14.0);
	assert_eq!(px(&s, Property::LineHeight), 21.0);
}

#[test]
fn logical_sides_cascade_with_physical() {
	let mut doc = doc_with(
		".a{padding-inline:18px;padding-left:3px;margin-block:1px 2px;inset-inline-end:4px}
		 .b{padding-right:3px;padding-inline:5px 6px;margin-top:9px;margin-block-start:7px}",
	);
	let body = doc.body();
	let a = el(&mut doc, body, Tag::Div, "a");
	let b = el(&mut doc, body, Tag::Div, "b");
	let s = style(&mut doc, a);
	assert_eq!(px(&s, Property::PaddingLeft), 3.0, "later physical wins");
	assert_eq!(px(&s, Property::PaddingRight), 18.0);
	assert_eq!(px(&s, Property::MarginTop), 1.0);
	assert_eq!(px(&s, Property::MarginBottom), 2.0);
	assert_eq!(px(&s, Property::Right), 4.0, "inline-end is right in ltr");
	let s = style(&mut doc, b);
	assert_eq!(px(&s, Property::PaddingLeft), 5.0);
	assert_eq!(px(&s, Property::PaddingRight), 6.0, "later logical wins");
	assert_eq!(px(&s, Property::MarginTop), 7.0);
}

#[test]
fn inline_typed_insets_compete_with_logical_aliases_in_source_order() {
	use Property as P;
	let mut doc = doc_with(".vertical{writing-mode:vertical-rl;direction:rtl}");
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "host");
	let item = el(&mut doc, host, Tag::Div, "item");

	doc.set_style(item, "position:absolute;left:10px;inset-inline-start:20px");
	assert_eq!(px(&style(&mut doc, item), P::Left), 20.0);
	doc.set_style(item, "position:absolute;inset-inline-start:20px;left:10px");
	assert_eq!(px(&style(&mut doc, item), P::Left), 10.0);
	doc.add_class(host, "vertical");
	let vertical = style(&mut doc, item);
	assert_eq!(px(&vertical, P::Left), 10.0);
	assert_eq!(px(&vertical, P::Bottom), 20.0);

	doc.remove_class(host, "vertical");
	doc.set_style(item, "position:absolute;left:10px;inset-inline-start:20px");
	doc.style(item).set(P::Left, 10.0);
	assert_eq!(px(&style(&mut doc, item), P::Left), 10.0, "an equal setter can win by order");

	doc.set_style(item, "position:absolute;left:10px!important;inset-inline-start:20px");
	assert_eq!(px(&style(&mut doc, item), P::Left), 10.0);
	doc.set_style(item, "position:absolute;inset-inline-start:20px!important;left:10px!important");
	assert_eq!(px(&style(&mut doc, item), P::Left), 10.0);

	doc.set_style(item, "position:absolute;left:10px;--pair:20px 30px;inset-inline:var(--pair)");
	let deferred = style(&mut doc, item);
	assert_eq!(px(&deferred, P::Left), 20.0);
	assert_eq!(px(&deferred, P::Right), 30.0);

	doc.add_class(host, "vertical");
	doc.set_style(
		item,
		"left:10px;all:initial;position:absolute;writing-mode:inherit;inset-inline-start:20px",
	);
	let reset = style(&mut doc, item);
	assert!(reset.is(P::Left, Keyword::Auto));
	assert_eq!(px(&reset, P::Bottom), 20.0);
}

#[test]
fn logical_aliases_remap_again_when_inherited_axes_change() {
	let mut doc = doc_with(
		".vertical{writing-mode:vertical-rl;direction:rtl}.upright{text-orientation:upright}
		 .item{--m:11px;--pad:2px 6px;
		   margin-bottom:7px;margin-inline-start:var(--m);margin-left:3px;
		   padding-inline:var(--pad);padding-top:8px;
		   border-block:4px solid red;border-right-width:9px;
		   border-inline-start:3px dashed blue;border-start-start-radius:5px;
		   inline-size:23px;width:37px}",
	);
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "host");
	let item = el(&mut doc, host, Tag::Div, "item");
	let horizontal = style(&mut doc, item);
	assert_eq!(px(&horizontal, Property::MarginInlineStart), 3.0);
	assert_eq!(px(&horizontal, Property::MarginBottom), 7.0);
	assert_eq!(px(&horizontal, Property::PaddingLeft), 2.0);
	assert_eq!(px(&horizontal, Property::PaddingTop), 8.0);
	assert_eq!(px(&horizontal, Property::BorderLeftWidth), 3.0);
	assert_eq!(px(&horizontal, Property::BorderTopWidth), 4.0);
	assert_eq!(px(&horizontal, Property::InlineSize), 37.0);

	doc.add_class(host, "vertical");
	let vertical = style(&mut doc, item);
	assert_eq!(px(&vertical, Property::MarginInlineStart), 11.0);
	assert_eq!(px(&vertical, Property::MarginBottom), 11.0);
	assert_eq!(px(&vertical, Property::MarginLeft), 3.0);
	assert_eq!(px(&vertical, Property::PaddingBottom), 2.0);
	assert_eq!(px(&vertical, Property::PaddingTop), 8.0);
	assert_eq!(px(&vertical, Property::BorderBlockStartWidth), 9.0);
	assert_eq!(px(&vertical, Property::BorderRightWidth), 9.0);
	assert_eq!(px(&vertical, Property::BorderLeftWidth), 4.0);
	assert!(vertical.is(Property::BorderBottomStyle, Keyword::Dashed));
	assert_eq!(rgba(vertical.color(Property::BorderBottomColor))[2], 255);
	assert_ne!(
		vertical.get(Property::BorderBottomRightRadius),
		vertical.get(Property::BorderTopLeftRadius),
	);
	assert_eq!(px(&vertical, Property::Height), 23.0);
	assert_eq!(px(&vertical, Property::Width), 37.0);

	doc.add_class(host, "upright");
	let upright = style(&mut doc, item);
	assert!(upright.is(Property::Direction, Keyword::Rtl));
	assert_eq!(px(&upright, Property::MarginTop), 11.0);
	assert_eq!(px(&upright, Property::MarginBottom), 7.0);

	doc.remove_class(host, "vertical");
	assert_eq!(px(&style(&mut doc, item), Property::MarginBottom), 7.0);
}

#[test]
fn logical_inherit_uses_the_parents_axes_and_tracks_its_changes() {
	let mut doc = doc_with(
		".parent{direction:rtl;margin-right:12px}.parent.more{margin-right:17px}
		 .child{direction:ltr;margin-inline-start:inherit}",
	);
	let body = doc.body();
	let parent = el(&mut doc, body, Tag::Div, "parent");
	let child = el(&mut doc, parent, Tag::Div, "child");
	assert_eq!(px(&style(&mut doc, child), Property::MarginLeft), 12.0);
	doc.add_class(parent, "more");
	assert_eq!(px(&style(&mut doc, child), Property::MarginLeft), 17.0);
}

#[test]
fn all_unset_resets_to_inherited_or_initial() {
	let mut doc =
		doc_with("body{color:rgb(9,9,9)} .th{all:unset;display:inline-flex;cursor:pointer}");
	let body = doc.body();
	let button = el(&mut doc, body, Tag::Button, "th");
	let s = style(&mut doc, button);
	assert!(s.is(Property::Display, Keyword::InlineFlex));
	assert_eq!(px(&s, Property::PaddingLeft), 0.0, "UA padding is unset");
	assert_eq!(px(&s, Property::BorderTopWidth), 0.0, "UA border is unset");
	assert_eq!(rgba(s.color(Property::Color))[0], 9, "color inherits instead of UA black");
	assert!(s.is(Property::TextAlign, Keyword::Start), "inherited initial text-align");
	assert!(s.is(Property::Cursor, Keyword::Pointer), "later declarations still apply");
}

#[test]
fn font_smoothing_inherits_and_maps() {
	let mut doc = doc_with(
		"body{-webkit-font-smoothing:antialiased}
		 .none{-webkit-font-smoothing:NONE}
		 .sub{-webkit-font-smoothing:subpixel-antialiased}
		 .moz{-moz-osx-font-smoothing:grayscale}",
	);
	let root = doc.root();
	let body = doc.body();
	let child = el(&mut doc, body, Tag::Span, "moz");
	let none = el(&mut doc, body, Tag::Div, "none");
	let under_none = el(&mut doc, none, Tag::Span, "");
	let sub = el(&mut doc, body, Tag::Div, "sub");
	let smoothing = |doc: &mut Document, node| font_smoothing(&style(doc, node));
	assert_eq!(smoothing(&mut doc, root), text::FontSmoothing::Auto, "initial value");
	assert_eq!(
		smoothing(&mut doc, child),
		text::FontSmoothing::Antialiased,
		"inherits; -moz-osx-font-smoothing is ignored like Chrome"
	);
	assert_eq!(smoothing(&mut doc, under_none), text::FontSmoothing::None);
	assert_eq!(smoothing(&mut doc, sub), text::FontSmoothing::Auto, "no LCD text on macOS");
	let errors = doc.add_sheet("bad.css", ".sub{-webkit-font-smoothing:grayscale}");
	assert_eq!(errors.len(), 1, "grayscale is not a -webkit-font-smoothing value");
	assert_eq!(smoothing(&mut doc, sub), text::FontSmoothing::Auto);
}

#[test]
fn hover_state_restyles_descendants() {
	let mut doc = doc_with(".g:hover .c{opacity:.5} .c:hover{color:rgb(1,2,3)}");
	let body = doc.body();
	let g = el(&mut doc, body, Tag::Div, "g");
	let c = el(&mut doc, g, Tag::Div, "c");
	assert_eq!(style(&mut doc, c).number(Property::Opacity), Some(1.0));
	doc.node_mut(g).element_state.set(ElementState::HOVER, true);
	doc.mark_style(g);
	assert_eq!(style(&mut doc, c).number(Property::Opacity), Some(0.5));
	doc.node_mut(c).element_state.set(ElementState::HOVER, true);
	doc.mark_style(c);
	assert_eq!(rgba(style(&mut doc, c).color(Property::Color)), [1, 2, 3, 100]);
	doc.node_mut(g)
		.element_state
		.set(ElementState::HOVER, false);
	doc.mark_style(g);
	assert_eq!(style(&mut doc, c).number(Property::Opacity), Some(1.0));
}

#[test]
fn hover_state_restyles_the_next_sibling() {
	let mut doc = doc_with(".p:hover + .x{opacity:.5}");
	let body = doc.body();
	let row = el(&mut doc, body, Tag::Div, "");
	let p = el(&mut doc, row, Tag::Div, "p");
	let x = el(&mut doc, row, Tag::Div, "x");
	assert_eq!(style(&mut doc, x).number(Property::Opacity), Some(1.0));
	doc.node_mut(p).element_state.set(ElementState::HOVER, true);
	doc.mark_style(p);
	assert_eq!(style(&mut doc, x).number(Property::Opacity), Some(0.5));
	doc.node_mut(p)
		.element_state
		.set(ElementState::HOVER, false);
	doc.mark_style(p);
	assert_eq!(style(&mut doc, x).number(Property::Opacity), Some(1.0));
}

#[test]
fn a_later_sibling_follows_the_state_and_class_of_any_earlier_one() {
	let mut doc = doc_with(".p:hover ~ .x{opacity:.5} .i.on ~ .i{margin-left:5px}");
	let body = doc.body();
	let row = el(&mut doc, body, Tag::Div, "");
	let p = el(&mut doc, row, Tag::Div, "p i");
	let gap = el(&mut doc, row, Tag::Div, "i");
	let x = el(&mut doc, row, Tag::Div, "x i");
	assert_eq!(style(&mut doc, x).number(Property::Opacity), Some(1.0));
	doc.node_mut(p).element_state.set(ElementState::HOVER, true);
	doc.mark_style(p);
	assert_eq!(style(&mut doc, x).number(Property::Opacity), Some(0.5), "two siblings on");
	doc.node_mut(p)
		.element_state
		.set(ElementState::HOVER, false);
	doc.mark_style(p);
	assert_eq!(style(&mut doc, x).number(Property::Opacity), Some(1.0));
	// Only what comes after the `.on` one follows it.
	doc.add_class(gap, "on");
	assert_eq!(px(&style(&mut doc, p), Property::MarginLeft), 0.0);
	assert_eq!(px(&style(&mut doc, gap), Property::MarginLeft), 0.0);
	assert_eq!(px(&style(&mut doc, x), Property::MarginLeft), 5.0);
	doc.remove_class(gap, "on");
	assert_eq!(px(&style(&mut doc, x), Property::MarginLeft), 0.0);
}

#[test]
fn a_later_sibling_follows_earlier_ones_coming_going_and_moving() {
	// The `~` in a run of sibling steps (`.a ~ * + .c`), inside `:is()` and
	// before an ancestor compound all look past the previous sibling.
	let mut doc = doc_with(
		".a ~ .b{margin-left:1px} .a ~ .k + .c{margin-top:2px} :is(.a ~ .d){margin-right:3px} .a ~ \
		 .t .e{margin-bottom:4px}",
	);
	let body = doc.body();
	let row = el(&mut doc, body, Tag::Div, "");
	let k = el(&mut doc, row, Tag::Div, "k");
	let b = el(&mut doc, row, Tag::Div, "b");
	let k2 = el(&mut doc, row, Tag::Div, "k");
	let c = el(&mut doc, row, Tag::Div, "c");
	let d = el(&mut doc, row, Tag::Div, "d");
	let t = el(&mut doc, row, Tag::Div, "t");
	let e = el(&mut doc, t, Tag::Div, "e");
	let all = |doc: &mut Document| {
		[
			px(&style(doc, b), Property::MarginLeft),
			px(&style(doc, c), Property::MarginTop),
			px(&style(doc, d), Property::MarginRight),
			px(&style(doc, e), Property::MarginBottom),
		]
	};
	assert_eq!(all(&mut doc), [0.0; 4]);
	let a = el(&mut doc, row, Tag::Div, "a");
	assert_eq!(all(&mut doc), [0.0; 4], "an `.a` after them all");
	doc.detach(a);
	doc.insert_before(row, a, Some(k));
	assert_eq!(all(&mut doc), [1.0, 2.0, 3.0, 4.0], "moved to the front");
	doc.detach(a);
	doc.insert_before(row, a, Some(k2));
	assert_eq!(all(&mut doc), [0.0, 2.0, 3.0, 4.0], "now after the `.b`");
	doc.remove(a);
	assert_eq!(all(&mut doc), [0.0; 4], "gone");
}

#[test]
fn has_with_a_later_sibling_argument_follows_every_sibling_after_the_anchor() {
	let mut doc = doc_with(
		".b{margin-left:1px} .b:has(~ .b:hover){margin-left:5px} .b:has(~ .on > \
		 .dot){margin-top:2px} .b:has(+ .b ~ .end){margin-right:3px}",
	);
	let body = doc.body();
	let row = el(&mut doc, body, Tag::Div, "");
	let kids: Vec<NodeId> = (0..5).map(|_| el(&mut doc, row, Tag::Div, "b")).collect();
	let dot = el(&mut doc, kids[3], Tag::Span, "dot");
	let left = |doc: &mut Document, kids: &[NodeId]| -> Vec<f32> {
		kids
			.iter()
			.map(|&k| px(&style(doc, k), Property::MarginLeft))
			.collect()
	};
	assert_eq!(left(&mut doc, &kids), [1.0; 5]);
	doc.node_mut(kids[2])
		.element_state
		.set(ElementState::HOVER, true);
	doc.mark_style(kids[2]);
	assert_eq!(left(&mut doc, &kids), [5.0, 5.0, 1.0, 1.0, 1.0], "the ones before the hovered one");
	doc.node_mut(kids[2])
		.element_state
		.set(ElementState::HOVER, false);
	doc.node_mut(kids[4])
		.element_state
		.set(ElementState::HOVER, true);
	doc.mark_style(kids[2]);
	doc.mark_style(kids[4]);
	assert_eq!(left(&mut doc, &kids), [5.0, 5.0, 5.0, 5.0, 1.0], "the pointer moved on");
	doc.remove(kids[4]);
	assert_eq!(left(&mut doc, &kids[..4]), [1.0; 4], "the hovered one left");
	// A child of a later sibling, and a `~` after a `+` step.
	let top = |doc: &mut Document, k: NodeId| px(&style(doc, k), Property::MarginTop);
	assert_eq!(top(&mut doc, kids[0]), 0.0);
	doc.add_class(kids[3], "on");
	assert_eq!([top(&mut doc, kids[0]), top(&mut doc, kids[3])], [2.0, 0.0]);
	doc.remove(dot);
	assert_eq!(top(&mut doc, kids[0]), 0.0);
	let right = |doc: &mut Document, k: NodeId| px(&style(doc, k), Property::MarginRight);
	let end = el(&mut doc, row, Tag::Div, "end");
	assert_eq!(
		[right(&mut doc, kids[0]), right(&mut doc, kids[2]), right(&mut doc, kids[3])],
		[3.0, 3.0, 0.0],
		"`kids[3]` has no `.b` right after it"
	);
	doc.remove(end);
	assert_eq!(right(&mut doc, kids[0]), 0.0);
}

#[test]
fn media_query_follows_viewport() {
	let mut doc = doc_with("#s{width:244px} @media (max-width:1360px){#s{width:224px}}");
	let body = doc.body();
	let s = el(&mut doc, body, Tag::Aside, "");
	doc.set_attr(s, "id", "s");
	doc.set_viewport(1400.0, 900.0, 2.0);
	assert_eq!(px(&style(&mut doc, s), Property::Width), 244.0);
	doc.set_viewport(1300.0, 900.0, 2.0);
	assert_eq!(px(&style(&mut doc, s), Property::Width), 224.0);
}

#[test]
#[cfg(feature = "reduce-transparency")]
fn accessibility_media_preferences_recascade_in_both_directions() {
	let mut doc = doc_with(
		".a{width:10px;height:10px}
		 @media (prefers-reduced-transparency:reduce){.a{width:20px}}
		 @media (prefers-reduced-transparency:no-preference){.a{width:12px}}
		 @media (prefers-contrast:more){.a{height:30px}}
		 @media (prefers-contrast:no-preference){.a{height:14px}}",
	);
	let body = doc.body();
	let node = el(&mut doc, body, Tag::Div, "a");
	let current = style(&mut doc, node);
	assert_eq!(px(&current, Property::Width), 12.0);
	assert_eq!(px(&current, Property::Height), 14.0);
	doc.set_reduced_transparency(true);
	doc.set_increased_contrast(true);
	let current = style(&mut doc, node);
	assert_eq!(px(&current, Property::Width), 20.0);
	assert_eq!(px(&current, Property::Height), 30.0);
	doc.set_reduced_transparency(false);
	doc.set_increased_contrast(false);
	let current = style(&mut doc, node);
	assert_eq!(px(&current, Property::Width), 12.0);
	assert_eq!(px(&current, Property::Height), 14.0);
}

#[test]
fn color_scheme_media_follows_the_document_preferences() {
	let mut doc = doc_with(
		".a{width:10px}
		 @media (prefers-color-scheme:dark){.a{width:20px}}
		 @media (prefers-color-scheme:light){.a{height:14px}}",
	);
	let body = doc.body();
	let node = el(&mut doc, body, Tag::Div, "a");
	let current = style(&mut doc, node);
	assert_eq!(px(&current, Property::Width), 10.0);
	assert_eq!(px(&current, Property::Height), 14.0);
	doc.set_preferences(crate::Preferences { dark: true, ..doc.preferences() });
	let current = style(&mut doc, node);
	assert_eq!(px(&current, Property::Width), 20.0);
	assert_eq!(current.get(Property::Height), &Value::Keyword(Keyword::Auto));
	doc.set_color_scheme(crate::css::Scheme::Light);
	let current = style(&mut doc, node);
	assert_eq!(px(&current, Property::Width), 10.0);
	assert_eq!(px(&current, Property::Height), 14.0);
}

#[test]
fn resize_recascades_only_viewport_readers() {
	let mut doc = doc_with(
		".w{width:50vw} .v{--g:10vh} .u{margin-left:var(--g)} .f{width:10px}
		 @media (max-width:600px){.f{width:5px}}",
	);
	let body = doc.body();
	let w = el(&mut doc, body, Tag::Div, "w");
	let v = el(&mut doc, body, Tag::Div, "v");
	let u = el(&mut doc, v, Tag::Div, "u");
	let f = el(&mut doc, body, Tag::Div, "f");
	fillers(&mut doc, body, 3);
	doc.set_viewport(1000.0, 800.0, 1.0);
	assert_eq!(px(&style(&mut doc, u), Property::MarginLeft), 80.0);

	let restyled = restyled_by(&mut doc, |doc| doc.set_viewport(900.0, 700.0, 1.0));
	assert_eq!(restyled, [w, u], "`vw`/`vh` users, `var()` included; not the rest");
	assert_eq!(px(&style(&mut doc, w), Property::Width), 450.0);
	assert_eq!(px(&style(&mut doc, u), Property::MarginLeft), 70.0);

	let restyled = restyled_by(&mut doc, |doc| doc.set_viewport(500.0, 700.0, 1.0));
	assert_eq!(restyled, [w, u, f], "a flipped `@media` re-matches what its rules match");
	assert_eq!(px(&style(&mut doc, f), Property::Width), 5.0);
	assert_eq!(px(&style(&mut doc, w), Property::Width), 250.0);

	doc.set_viewport(700.0, 700.0, 1.0);
	assert_eq!(px(&style(&mut doc, f), Property::Width), 10.0, "and back");
}

#[test]
fn media_flip_restyles_only_what_flipped_rules_match() {
	let mut doc = doc_with(
		".w{width:50vw} #a .b{width:10px} :root{--side:244px}
		 .s{width:var(--side)}
		 @media (max-height:600px){.nothing{display:none}}
		 @media (max-width:600px){#a .b{width:5px}}
		 @media (max-width:500px){:root{--side:224px}}",
	);
	let body = doc.body();
	let w = el(&mut doc, body, Tag::Div, "w");
	let a = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(a, "id", "a");
	let mid = el(&mut doc, a, Tag::Div, "");
	let b = el(&mut doc, mid, Tag::Div, "b");
	let stray = el(&mut doc, body, Tag::Div, "b");
	let s = el(&mut doc, body, Tag::Div, "s");
	fillers(&mut doc, body, 3);
	doc.set_viewport(1000.0, 800.0, 1.0);
	assert_eq!(px(&style(&mut doc, b), Property::Width), 10.0);

	let restyled = restyled_by(&mut doc, |doc| doc.set_viewport(1000.0, 500.0, 1.0));
	assert_eq!(restyled, [w], "a flipped rule matching nothing adds no element");

	let restyled = restyled_by(&mut doc, |doc| doc.set_viewport(550.0, 500.0, 1.0));
	assert_eq!(restyled, [w, b], "`#a .b` re-matches under `#a` only");
	assert_eq!(px(&style(&mut doc, b), Property::Width), 5.0);
	assert!(!restyled.contains(&stray));

	assert_eq!(px(&style(&mut doc, s), Property::Width), 244.0);
	let restyled = restyled_by(&mut doc, |doc| doc.set_viewport(450.0, 500.0, 1.0));
	assert!(restyled.contains(&doc.root()) && restyled.contains(&s), "{restyled:?}");
	assert_eq!(
		px(&style(&mut doc, s), Property::Width),
		224.0,
		"`:root` vars reach `var()` readers"
	);
}

#[test]
fn scoped_media_flip_restyles_only_subjects_in_scope() {
	let mut doc = doc_with(
		".b{width:10px} @scope (.card) { @media (max-width:600px) { :scope .b{width:5px} } }",
	);
	let body = doc.body();
	let card = el(&mut doc, body, Tag::Div, "card");
	let mid = el(&mut doc, card, Tag::Div, "");
	let inside = el(&mut doc, mid, Tag::Div, "b");
	let late = el(&mut doc, body, Tag::Div, "");
	let joined = el(&mut doc, late, Tag::Div, "b");
	let outside = el(&mut doc, body, Tag::Div, "b");
	fillers(&mut doc, body, 3);
	doc.set_viewport(1000.0, 800.0, 1.0);

	// The resize walks a tree with a pending new scope root.
	let restyled = restyled_by(&mut doc, |doc| {
		doc.add_class(late, "card");
		doc.set_viewport(550.0, 800.0, 1.0);
	});
	assert!(restyled.contains(&inside), "{restyled:?}");
	assert!(!restyled.contains(&outside), "{restyled:?}");
	assert_eq!([inside, joined, outside].map(|n| px(&style(&mut doc, n), Property::Width)), [
		5.0, 5.0, 10.0
	]);

	let restyled = restyled_by(&mut doc, |doc| doc.set_viewport(1000.0, 800.0, 1.0));
	assert_eq!(restyled, [inside, joined]);
	assert_eq!(px(&style(&mut doc, inside), Property::Width), 10.0);

	doc.replace_sheet("test.css", "@media (max-width:600px) { .card > *{height:20px} }");
	let restyled = restyled_by(&mut doc, |doc| doc.set_viewport(550.0, 800.0, 1.0));
	assert_eq!(restyled, [mid, joined], "only the replacement rule still applies");
}

#[test]
fn changed_variables_recascade_only_their_readers() {
	let mut doc = doc_with(
		"body{--side:244px;--c:#010203} body.narrow{--side:224px}
		 .s{width:var(--side)} .p{color:var(--c)}
		 .w{--w:calc(var(--side) + 2px)} .x{width:var(--w)}",
	);
	let body = doc.body();
	let s = el(&mut doc, body, Tag::Div, "s");
	let p = el(&mut doc, body, Tag::Div, "p");
	let w = el(&mut doc, body, Tag::Div, "w");
	let x = el(&mut doc, w, Tag::Div, "x");
	fillers(&mut doc, p, 3);
	assert_eq!(px(&style(&mut doc, x), Property::Width), 246.0);

	let restyled = restyled_by(&mut doc, |doc| doc.add_class(body, "narrow"));
	assert_eq!(restyled, [body, s, x], "readers of `--side`, directly or through `--w`");
	assert_eq!(px(&style(&mut doc, s), Property::Width), 224.0);
	assert_eq!(px(&style(&mut doc, x), Property::Width), 226.0);
	assert_eq!(rgba(style(&mut doc, p).color(Property::Color)), [1, 2, 3, 100]);
	let filler = doc.children(p)[0];
	assert_eq!(
		style(&mut doc, filler).var("--side"),
		Some("224px"),
		"non-readers take the new variables"
	);
	assert_eq!(style(&mut doc, w).var("--w"), Some("calc(224px + 2px)"));
}

#[test]
fn border_widths_are_initial_only_under_a_visible_style() {
	let mut doc = doc_with(
		".solid{border-top-style:solid;outline-style:dashed}
		 .reset{border-top-style:solid;border-top-width:initial}
		 .hidden{border-top-width:5px;outline-width:4px}
		 .set{border-top-style:solid;border-top-width:5px}
		 .kid{border-top-style:solid;border-top-width:inherit}",
	);
	let body = doc.body();
	let [solid, reset, hidden, set] =
		["solid", "reset", "hidden", "set"].map(|c| el(&mut doc, body, Tag::Div, c));
	let kid = el(&mut doc, hidden, Tag::Div, "kid");
	let medium = px(&ComputedStyle::initial(), Property::BorderTopWidth);
	assert!(medium > 0.0);
	let s = style(&mut doc, solid);
	assert_eq!(px(&s, Property::BorderTopWidth), medium, "undeclared width under a style");
	assert_eq!(px(&s, Property::OutlineWidth), medium);
	assert_eq!(px(&s, Property::BorderLeftWidth), 0.0, "no style, no width");
	assert_eq!(px(&style(&mut doc, reset), Property::BorderTopWidth), medium);
	let s = style(&mut doc, hidden);
	assert_eq!(px(&s, Property::BorderTopWidth), 0.0, "declared width under `none`");
	assert_eq!(px(&s, Property::OutlineWidth), 0.0);
	assert_eq!(px(&style(&mut doc, set), Property::BorderTopWidth), 5.0);
	assert_eq!(px(&style(&mut doc, kid), Property::BorderTopWidth), 0.0, "inherits the computed 0");
}

#[test]
fn before_generates_and_removes_node() {
	let mut doc = doc_with(
		".p::before{content:\"\";position:absolute;inset:0;border-radius:inherit}
		 .p{border-radius:8px}
		 .n::after{content:\"#\" attr(data-n)}",
	);
	let body = doc.body();
	let p = el(&mut doc, body, Tag::Div, "p");
	el(&mut doc, p, Tag::Span, "");
	restyle(&mut doc);
	let before = generated(&doc, p, PseudoElement::Before).expect("::before node");
	assert_eq!(doc.children(p)[0], before, "::before is the first child");
	assert!(doc.children(before).is_empty(), "empty content has no text");
	let s = style(&mut doc, before);
	assert!(s.is(Property::Display, Keyword::Block), "absolute boxes blockify");
	assert_eq!(
		s.get(Property::BorderTopLeftRadius),
		&Value::Radius(Length::Px(8.0), Length::Px(8.0))
	);

	doc.remove_class(p, "p");
	restyle(&mut doc);
	assert!(generated(&doc, p, PseudoElement::Before).is_none());
	assert!(!doc.contains(before));

	let n = el(&mut doc, body, Tag::Div, "n");
	doc.set_attr(n, "data-n", "12");
	el(&mut doc, n, Tag::Span, "");
	restyle(&mut doc);
	let after = generated(&doc, n, PseudoElement::After).expect("::after node");
	assert_eq!(*doc.children(n).last().unwrap(), after, "::after is the last child");
	assert_eq!(first_text(&doc, after).as_deref(), Some("#12"));
	doc.set_attr(n, "data-n", "7");
	restyle(&mut doc);
	assert_eq!(first_text(&doc, after).as_deref(), Some("#7"));
}

#[test]
fn generated_children_updates_preserve_wide_sibling_walks() {
	let mut doc = doc_with(
		".on li::before{content:'x'} li:nth-child(even){margin-left:2px}
		 li+li{padding-left:3px}",
	);
	let body = doc.body();
	let list = el(&mut doc, body, Tag::Ol, "");
	let items: Vec<_> = (0..24).map(|_| el(&mut doc, list, Tag::Li, "")).collect();
	restyle(&mut doc);
	for on in [true, false] {
		if on {
			doc.add_class(list, "on");
		} else {
			doc.remove_class(list, "on");
		}
		restyle(&mut doc);
		for (i, &item) in items.iter().enumerate() {
			assert_eq!(generated(&doc, item, PseudoElement::Before).is_some(), on);
			let marker = generated(&doc, item, PseudoElement::Marker).expect("list marker");
			assert_eq!(first_text(&doc, marker), Some(format!("{}. ", i + 1)));
			let computed = &doc.node(item).style.computed;
			assert_eq!(px(computed, Property::MarginLeft), if i % 2 == 1 { 2.0 } else { 0.0 });
			assert_eq!(px(computed, Property::PaddingLeft), if i > 0 { 3.0 } else { 0.0 });
		}
	}
}

#[test]
fn animation_overlay_removal_restores_explicit_inheritance() {
	let mut doc = doc_with(
		".host{font-size:10px;width:10px;padding-left:var(--pad);
		 animation:grow 100ms linear,fade 200ms linear}
		 .child{width:inherit}
		 @keyframes grow{from{width:2em}to{width:4em}}
		 @keyframes fade{from{opacity:0}to{opacity:1}}",
	);
	let body = doc.body();
	doc.set_style(body, "--pad:1px");
	let host = el(&mut doc, body, Tag::Div, "host");
	let child = el(&mut doc, host, Tag::Div, "child");
	restyle(&mut doc);
	doc.now = 50.0;
	crate::anim::tick(&mut doc);
	restyle(&mut doc);
	assert_eq!(px(&doc.node(host).style.computed, Property::Width), 30.0);
	assert_eq!(px(&doc.node(child).style.computed, Property::Width), 30.0);
	assert_eq!(doc.node(host).style.computed.number(Property::Opacity), Some(0.25));

	// A base/custom-property change during animation must still compare
	// all longhands, not just those in the animation overlay.
	doc.set_style(body, "--pad:7px");
	restyle(&mut doc);
	assert_eq!(px(&doc.node(host).style.computed, Property::PaddingLeft), 7.0);
	assert_eq!(doc.node(child).style.computed.var("--pad"), Some("7px"));
	assert_eq!(px(&doc.node(child).style.computed, Property::Width), 30.0);

	// Width leaves the overlay while opacity continues. Its restoration
	// must reach explicit inheritors even though opacity never inherits.
	doc.now = 150.0;
	crate::anim::tick(&mut doc);
	restyle(&mut doc);
	assert_eq!(px(&doc.node(host).style.computed, Property::Width), 10.0);
	assert_eq!(px(&doc.node(child).style.computed, Property::Width), 10.0);
	assert_eq!(doc.node(host).style.computed.number(Property::Opacity), Some(0.75));
	doc.now = 250.0;
	crate::anim::tick(&mut doc);
	restyle(&mut doc);
	assert_eq!(doc.node(host).style.computed.number(Property::Opacity), Some(1.0));
}

#[test]
fn ordered_list_markers_number_items() {
	let mut doc = doc_with("li::marker{color:rgb(5,5,5)}");
	let body = doc.body();
	let ol = el(&mut doc, body, Tag::Ol, "");
	let items: Vec<NodeId> = (0..3).map(|_| el(&mut doc, ol, Tag::Li, "")).collect();
	doc.update(doc.now);
	for (i, &li) in items.iter().enumerate() {
		let marker = generated(&doc, li, PseudoElement::Marker).expect("marker node");
		assert_eq!(doc.children(li)[0], marker);
		assert_eq!(first_text(&doc, marker), Some(format!("{}. ", i + 1)));
		assert_eq!(rgba(doc.node(marker).style.computed.color(Property::Color))[0], 5);
	}
	let first = doc.create(Tag::Li);
	doc.insert_before(ol, first, Some(items[0]));
	doc.update(doc.now);
	let marker = generated(&doc, items[2], PseudoElement::Marker).unwrap();
	assert_eq!(first_text(&doc, marker).as_deref(), Some("4. "));
	doc.remove(first);
	doc.update(doc.now);
	assert_eq!(first_text(&doc, marker).as_deref(), Some("3. "));

	let ul = el(&mut doc, body, Tag::Ul, "");
	let li = el(&mut doc, ul, Tag::Li, "");
	doc.update(doc.now);
	let marker = generated(&doc, li, PseudoElement::Marker).unwrap();
	assert_eq!(first_text(&doc, marker).as_deref(), Some("\u{2022} "));
}

#[test]
fn first_child_follows_removal() {
	let mut doc = doc_with(".i{margin-left:-6px} .i:first-child{margin-left:0}");
	let body = doc.body();
	let row = el(&mut doc, body, Tag::Div, "");
	let a = el(&mut doc, row, Tag::Div, "i");
	let b = el(&mut doc, row, Tag::Div, "i");
	assert_eq!(px(&style(&mut doc, b), Property::MarginLeft), -6.0);
	doc.remove(a);
	assert_eq!(px(&style(&mut doc, b), Property::MarginLeft), 0.0);
}

#[test]
fn page_stylesheet_styles_nav_row() {
	let mut doc = Document::new();
	let errors = doc.add_sheet("page.css", include_str!("../../../css/tests/fixtures/page.css"));
	assert!(errors.is_empty(), "{errors:?}");
	assert!(doc.styles.keyframes("segIn").is_some());
	let body = doc.body();
	let sidebar = el(&mut doc, body, Tag::Aside, "");
	doc.set_attr(sidebar, "id", "sidebar");
	let group = el(&mut doc, sidebar, Tag::Div, "nav-group");
	let row = el(&mut doc, group, Tag::Button, "nav-row on");
	doc.append_text(row, "Canvas");

	let s = style(&mut doc, row);
	assert!(s.is(Property::Display, Keyword::Flex));
	assert_eq!(px(&s, Property::Height), 32.0);
	assert_eq!(
		s.get(Property::BorderTopLeftRadius),
		&Value::Radius(Length::Px(8.0), Length::Px(8.0))
	);
	assert_eq!(rgba(s.color(Property::Color)), [0x1b, 0x1c, 0x20, 100], "--t1 when on");
	assert_eq!(rgba(s.color(Property::BackgroundColor)), [255, 255, 255, 100], "card");
	assert_eq!(px(&s, Property::FontSize), 14.0);
	assert!((px(&s, Property::LetterSpacing) + 0.042).abs() < 1e-5);
	assert_eq!(px(&s, Property::PaddingLeft), 10.0);
	assert_eq!(px(&s, Property::BorderTopWidth), 0.0);
	assert!(s.is(Property::WhiteSpace, Keyword::Nowrap));
	assert!(s.is(Property::BoxSizing, Keyword::BorderBox));

	let t = text_style(&s);
	assert_eq!(t.families, vec![text::Family::Named("Geist".to_owned()), text::Family::SystemUi]);
	assert_eq!(t.weight, 400.0);
	assert_eq!(t.line_height, text::LineHeight::Number(1.5));
	assert_eq!(paragraph_style(&s).white_space, text::WhiteSpace::NoWrap);

	let side = style(&mut doc, sidebar);
	assert_eq!(px(&side, Property::Width), 224.0, "800px viewport matches max-width:1360px");
	assert!(doc.node(sidebar).style.pseudo.hide_scrollbar);
	let selection = doc
		.node(body)
		.style
		.pseudo
		.selection
		.clone()
		.expect("::selection style");
	assert_eq!(rgba(selection.color(Property::BackgroundColor)), [61, 111, 255, 22]);

	// `.nav-row` transitions `color` over .15s: the base style re-matches at
	// once, the effective style starts from the old value and ends on `--t2`.
	doc.toggle_class(row, "on", false);
	restyle(&mut doc);
	let base = Rc::clone(&doc.node(row).style.base);
	assert_eq!(rgba(base.color(Property::Color)), [0x55, 0x57, 0x5f, 100], "--t2");
	assert_eq!(rgba(doc.node(row).style.computed.color(Property::Color)), [0x1b, 0x1c, 0x20, 100]);
	doc.update(1000.0);
	assert_eq!(rgba(doc.node(row).style.computed.color(Property::Color)), [0x55, 0x57, 0x5f, 100]);
}

#[test]
fn selection_styles_follow_vars_without_retaining_old_ones() {
	let mut doc = doc_with(
		":root{--accent-rgb:61,111,255} .red{--accent-rgb:255,0,0} .on{--n:1}
		 ::selection{background:rgba(var(--accent-rgb),.22)}",
	);
	let body = doc.body();
	let selection = |doc: &Document, node: NodeId| {
		let style = doc.node(node).style.pseudo.selection.as_ref();
		rgba(
			style
				.expect("::selection style")
				.color(Property::BackgroundColor),
		)
	};
	let row = el(&mut doc, body, Tag::Div, "");
	// Every toggle and every new item declaring `--n` brings new custom
	// properties; the cache must not keep the superseded ones.
	for i in 0..300 {
		doc.toggle_class(row, "on", i % 2 == 0);
		let item = el(&mut doc, body, Tag::Div, "on");
		restyle(&mut doc);
		assert_eq!(selection(&doc, item), [61, 111, 255, 22]);
		assert_eq!(selection(&doc, row), [61, 111, 255, 22]);
		doc.remove(item);
		assert!(doc.styles.selection_cache.len() <= SELECTION_PRUNE_MIN, "iteration {i}");
	}

	let item = el(&mut doc, row, Tag::Span, "on");
	doc.toggle_class(row, "red", true);
	restyle(&mut doc);
	assert_eq!(selection(&doc, body), [61, 111, 255, 22], "the host's own vars only");
	assert_eq!(selection(&doc, row), [255, 0, 0, 22]);
	assert_eq!(selection(&doc, item), [255, 0, 0, 22], "inherited var change");
	doc.toggle_class(row, "red", false);
	doc.toggle_class(body, "red", true);
	restyle(&mut doc);
	assert_eq!(selection(&doc, row), [255, 0, 0, 22]);
	assert_eq!(selection(&doc, item), [255, 0, 0, 22]);
}

#[test]
fn pseudo_elements_pick_light_dark_by_the_originating_scheme() {
	let mut doc = doc_with(
		".dark{color-scheme:dark} :root{--sel:light-dark(red,blue)}
		 ::selection{background:light-dark(red,blue)} .v::selection{background:var(--sel)}
		 li::marker{color:light-dark(red,blue)} p::before{content:'x';color:light-dark(red,blue)}",
	);
	let body = doc.body();
	let dark = el(&mut doc, body, Tag::Div, "dark");
	let light = el(&mut doc, body, Tag::Div, "");
	let via_var = el(&mut doc, dark, Tag::Div, "v");
	let ul = el(&mut doc, dark, Tag::Ul, "");
	let li = el(&mut doc, ul, Tag::Li, "");
	let p = el(&mut doc, dark, Tag::P, "");
	restyle(&mut doc);
	let selection = |doc: &Document, node: NodeId| {
		rgba(
			doc.node(node)
				.style
				.pseudo
				.selection
				.as_ref()
				.unwrap()
				.color(Property::BackgroundColor),
		)
	};
	assert_eq!(selection(&doc, dark), [0, 0, 255, 100], "dark host paints the dark branch");
	assert_eq!(selection(&doc, light), [255, 0, 0, 100]);
	assert_eq!(selection(&doc, via_var), [0, 0, 255, 100], "through var()");
	let marker = generated(&doc, li, PseudoElement::Marker).unwrap();
	assert_eq!(rgba(doc.node(marker).style.computed.color(Property::Color)), [0, 0, 255, 100]);
	let before = generated(&doc, p, PseudoElement::Before).unwrap();
	assert_eq!(rgba(doc.node(before).style.computed.color(Property::Color)), [0, 0, 255, 100]);
	// A scheme flip on the host re-picks (the cache keys by scheme).
	doc.toggle_class(dark, "dark", false);
	restyle(&mut doc);
	assert_eq!(selection(&doc, dark), [255, 0, 0, 100]);
}

#[test]
fn structural_pseudo_classes_match_positions() {
	let mut doc = doc_with("");
	let body = doc.body();
	let list = el(&mut doc, body, Tag::Ul, "");
	let head = el(&mut doc, list, Tag::Div, "");
	let items: Vec<NodeId> = (0..4)
		.map(|i| el(&mut doc, list, Tag::Li, if i % 2 == 0 { "on" } else { "" }))
		.collect();
	doc.append_text(list, "text nodes do not count");
	let lone = el(&mut doc, head, Tag::Span, "");
	let matching = |doc: &Document, sel: &str| -> Vec<usize> {
		items
			.iter()
			.enumerate()
			.filter(|(_, n)| doc.matches(**n, sel))
			.map(|(i, _)| i)
			.collect()
	};
	assert_eq!(matching(&doc, ":nth-child(odd)"), [1, 3], "the div is child 1");
	assert_eq!(matching(&doc, "li:nth-of-type(odd)"), [0, 2]);
	assert_eq!(matching(&doc, ":nth-last-child(-n+2)"), [2, 3]);
	assert_eq!(matching(&doc, ":nth-last-of-type(2)"), [2]);
	assert_eq!(matching(&doc, ":first-of-type"), [0]);
	assert_eq!(matching(&doc, ":last-of-type"), [3]);
	assert_eq!(matching(&doc, ":nth-child(2 of .on)"), [2]);
	assert_eq!(matching(&doc, ":not(:nth-child(2n))"), [1, 3]);
	assert!(doc.matches(lone, ":only-child") && !doc.matches(items[0], ":only-child"));
	assert!(doc.matches(head, "div:first-child:first-of-type"));
}

#[test]
fn nth_child_restyles_siblings_on_insert_and_remove() {
	let mut doc = doc_with(
		".i{margin-left:1px} .i:nth-child(2){margin-left:2px} .i:nth-of-type(3){margin-left:3px}",
	);
	let body = doc.body();
	let row = el(&mut doc, body, Tag::Div, "");
	let a = el(&mut doc, row, Tag::Div, "i");
	let b = el(&mut doc, row, Tag::Div, "i");
	let c = el(&mut doc, row, Tag::Div, "i");
	assert_eq!(px(&style(&mut doc, b), Property::MarginLeft), 2.0);
	assert_eq!(px(&style(&mut doc, c), Property::MarginLeft), 3.0);

	let front = doc.create(Tag::Div);
	doc.insert_before(row, front, Some(a));
	assert_eq!(px(&style(&mut doc, a), Property::MarginLeft), 2.0);
	assert_eq!(px(&style(&mut doc, b), Property::MarginLeft), 3.0);
	assert_eq!(px(&style(&mut doc, c), Property::MarginLeft), 1.0);

	doc.remove(front);
	doc.remove(a);
	assert_eq!(px(&style(&mut doc, b), Property::MarginLeft), 1.0);
	assert_eq!(px(&style(&mut doc, c), Property::MarginLeft), 2.0);
}

#[test]
fn a_sibling_change_re_matches_the_siblings_not_their_subtrees() {
	let mut doc = doc_with(
		".c{margin-left:1px} .p:nth-child(odd){margin-left:1px} .q+.q .c,.r:nth-child(2) \
		 .c{margin-left:3px} .w>*+*{margin-top:1px} .off{opacity:.5}",
	);
	let body = doc.body();
	let mut kids = Vec::new();
	let panes: Vec<NodeId> = (0..4)
		.map(|_| {
			let p = el(&mut doc, body, Tag::Div, "p");
			kids.push(el(&mut doc, p, Tag::Div, "c"));
			for _ in 0..9 {
				el(&mut doc, p, Tag::Div, "");
			}
			p
		})
		.collect();
	// A sibling no structural selector can match.
	el(&mut doc, body, Tag::Div, "z");
	restyle(&mut doc);
	doc.flush_times = crate::FlushTimes::default();
	doc.add_class(panes[0], "off");
	restyle(&mut doc);
	assert_eq!(doc.flush_times.restyled, 1, "a class no sibling selector tests: the element alone");
	doc.flush_times = crate::FlushTimes::default();
	let front = doc.create(Tag::Div);
	doc.insert_before(body, front, Some(panes[0]));
	restyle(&mut doc);
	// The parent's own features did not change (it is only walked through),
	// so it keeps its match; `.z` matches no sibling-testing selector (`.w >
	// * + *` needs a `.w` parent, not just any previous sibling).
	assert_eq!(
		doc.flush_times.restyled, 5,
		"an insert: the new element and the four `.p` siblings, none of their subtrees"
	);

	// Selectors that test an ancestor's place still reach its subtree.
	doc.add_class(panes[1], "q");
	doc.add_class(panes[2], "q");
	assert_eq!(px(&style(&mut doc, kids[2]), Property::MarginLeft), 3.0);
	doc.remove_class(panes[1], "q");
	assert_eq!(px(&style(&mut doc, kids[2]), Property::MarginLeft), 1.0, "`+` from below");
	doc.add_class(panes[2], "r");
	assert_eq!(px(&style(&mut doc, kids[2]), Property::MarginLeft), 1.0);
	doc.remove(front);
	doc.remove(panes[0]);
	assert_eq!(px(&style(&mut doc, kids[2]), Property::MarginLeft), 3.0, "`:nth-child` from below");
}

/// A virtual-window splice may preserve both adjacent `:has()` results.
#[test]
fn adjacent_has_reaches_only_changed_transcript_blocks() {
	let mut doc = doc_with(
		".outside > * + * { margin-top:1px } .main > .reply:has(+ :not(.prompt)) { margin-top:2px } \
		 .main > .reply:has(+ .usage > .meter) { margin-top:3px } .main > .reply:has(> .footer) + \
		 .usage { margin-left:4px }",
	);
	let body = doc.body();
	let main = el(&mut doc, body, Tag::Div, "main");
	let reply = el(&mut doc, main, Tag::Div, "reply");
	let footer = el(&mut doc, reply, Tag::Div, "footer");
	doc.append_text(main, "text does not count");
	let tail = el(&mut doc, main, Tag::Div, "");
	el(&mut doc, tail, Tag::Div, "");
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, reply), Property::MarginTop), 2.0);

	let stub = doc.create(Tag::Div);
	doc.flush_times = crate::FlushTimes::default();
	doc.insert_before(main, stub, Some(tail));
	restyle(&mut doc);
	assert_eq!(doc.flush_times.restyled, 1, "only the inserted block");
	doc.flush_times = crate::FlushTimes::default();
	doc.remove(stub);
	restyle(&mut doc);
	assert_eq!(doc.flush_times.restyled, 0, "the adjacent matches still hold");

	let usage = doc.create(Tag::Div);
	doc.add_class(usage, "usage");
	el(&mut doc, usage, Tag::Div, "meter");
	doc.insert_before(main, usage, Some(tail));
	assert_eq!(px(&style(&mut doc, reply), Property::MarginTop), 3.0);
	assert_eq!(px(&style(&mut doc, usage), Property::MarginLeft), 4.0);

	doc.flush_times = crate::FlushTimes::default();
	doc.remove(footer);
	restyle(&mut doc);
	assert_eq!(doc.flush_times.restyled, 1, "only the subject after the reply");
	assert_eq!(px(&style(&mut doc, usage), Property::MarginLeft), 0.0);

	doc.remove(usage);
	assert_eq!(px(&style(&mut doc, reply), Property::MarginTop), 2.0);
}

#[test]
fn complex_is_where_and_not_arguments_follow_their_context() {
	let mut doc = doc_with(
		":where(table.x th){margin-left:1px} :is(.on .b) .c{margin-top:2px} :not(.off \
		 *).n{margin-right:3px} :is(.p:hover .k){opacity:.5}",
	);
	let body = doc.body();
	// A descendant context: the class on the table decides the cell.
	let table = el(&mut doc, body, Tag::Table, "x");
	let row = el(&mut doc, table, Tag::Tr, "");
	let th = el(&mut doc, row, Tag::Th, "");
	let stray = el(&mut doc, body, Tag::Th, "");
	assert_eq!(px(&style(&mut doc, th), Property::MarginLeft), 1.0);
	assert_eq!(px(&style(&mut doc, stray), Property::MarginLeft), 0.0, "outside a table.x");
	doc.remove_class(table, "x");
	assert_eq!(px(&style(&mut doc, th), Property::MarginLeft), 0.0, "the ancestor lost `.x`");
	// An `:is()` on an ancestor compound, its own context above it.
	let top = el(&mut doc, body, Tag::Div, "");
	let b = el(&mut doc, top, Tag::Div, "b");
	let c = el(&mut doc, b, Tag::Div, "c");
	assert_eq!(px(&style(&mut doc, c), Property::MarginTop), 0.0);
	doc.add_class(top, "on");
	assert_eq!(px(&style(&mut doc, c), Property::MarginTop), 2.0);
	// `:not()` of a context.
	let box_ = el(&mut doc, body, Tag::Div, "");
	let n = el(&mut doc, box_, Tag::Div, "n");
	assert_eq!(px(&style(&mut doc, n), Property::MarginRight), 3.0);
	doc.add_class(box_, "off");
	assert_eq!(px(&style(&mut doc, n), Property::MarginRight), 0.0);
	// A state in the context.
	let p = el(&mut doc, body, Tag::Div, "p");
	let k = el(&mut doc, p, Tag::Span, "k");
	assert_eq!(style(&mut doc, k).number(Property::Opacity), Some(1.0));
	doc.node_mut(p).element_state.set(ElementState::HOVER, true);
	doc.mark_style(p);
	assert_eq!(style(&mut doc, k).number(Property::Opacity), Some(0.5));
}

#[test]
fn ancestor_filter_rejects_unrelated_chat_roles_but_rematches_dynamic_ones() {
	use super::matching::{AncestorDeps, Bloom, CompiledSelector};

	const SELECTOR: &str =
		".reader :is([data-role='send'], :is([data-role='stop'], .live:has(> .on:hover))) *";
	let mut doc = doc_with(&format!("{SELECTOR}{{margin-left:4px}}"));
	let body = doc.body();
	let reader = el(&mut doc, body, Tag::Div, "reader");
	let composer = el(&mut doc, reader, Tag::Div, "");
	let child = el(&mut doc, composer, Tag::Span, "on");
	doc.set_attr(composer, "data-role", "message");

	let mut deps = AncestorDeps::default();
	let list = crate::css::parse_selectors(SELECTOR).unwrap();
	let selector = CompiledSelector::new(&list[0]);
	let filter = selector.ancestor_filter(&mut deps.bloom_values);
	let mut bloom = Bloom::default();
	bloom.ensure(deps.bloom_values);
	bloom.push(doc.node(reader));
	let before = bloom.push(doc.node(composer));
	assert!(!filter.admits(&bloom), "an unrelated role is not a witness");
	bloom.pop(before);

	for (role, left) in [("send", 4.0), ("stop", 4.0), ("message", 0.0)] {
		doc.set_attr(composer, "data-role", role);
		let before = bloom.push(doc.node(composer));
		assert_eq!(filter.admits(&bloom), left != 0.0);
		bloom.pop(before);
		assert_eq!(px(&style(&mut doc, child), Property::MarginLeft), left);
	}

	doc.add_class(composer, "live");
	assert_eq!(px(&style(&mut doc, child), Property::MarginLeft), 0.0);
	for (hover, left) in [(true, 4.0), (false, 0.0)] {
		doc.node_mut(child)
			.element_state
			.set(ElementState::HOVER, hover);
		doc.mark_style(child);
		assert_eq!(px(&style(&mut doc, child), Property::MarginLeft), left);
	}
}

#[test]
fn ancestor_filter_does_not_require_a_sibling_or_case_sensitive_value() {
	let mut doc = doc_with(
		":is(.side + *, .unused) > .probe{margin-left:2px}
		 :where([data-role='ready' i], [data-role='stop']) > .probe{margin-top:3px}",
	);
	let body = doc.body();
	let beside = el(&mut doc, body, Tag::Div, "side");
	let parent = el(&mut doc, body, Tag::Div, "");
	let probe = el(&mut doc, parent, Tag::Span, "probe");
	doc.set_attr(parent, "data-role", "READY");
	let before = style(&mut doc, probe);
	assert_eq!(px(&before, Property::MarginLeft), 2.0);
	assert_eq!(px(&before, Property::MarginTop), 3.0);
	doc.remove(beside);
	let after = style(&mut doc, probe);
	assert_eq!(px(&after, Property::MarginLeft), 0.0);
	assert_eq!(px(&after, Property::MarginTop), 3.0);
}

#[test]
fn has_matches_relative_to_its_anchor() {
	let mut doc = doc_with("");
	let body = doc.body();
	let card = el(&mut doc, body, Tag::Div, "card");
	let wrap = el(&mut doc, card, Tag::Div, "a");
	let img = el(&mut doc, wrap, Tag::Img, "");
	let next = el(&mut doc, body, Tag::Div, "x");
	let inner = el(&mut doc, next, Tag::Span, "b");
	let has = |doc: &Document, n, sel: &str| doc.matches(n, sel);
	assert!(has(&doc, card, ".card:has(img)"), "any descendant");
	assert!(!has(&doc, card, ":has(> img)") && has(&doc, card, ":has(> .a > img)"));
	assert!(!has(&doc, img, ":has(img)"), "not the anchor itself");
	assert!(has(&doc, card, ":has(+ .x)") && !has(&doc, card, ":has(+ * + .x)"));
	assert!(has(&doc, card, ":has(+ .x > .b)") && !has(&doc, card, ":has(+ .x > .a)"));
	assert!(!has(&doc, wrap, ":has(+ .x)"), "the sibling of an ancestor");
	// The argument's compounds stand below the anchor; an `:is()` inside may
	// look anywhere.
	assert!(has(&doc, card, ":has(.a img)") && !has(&doc, wrap, ":has(.a img)"));
	assert!(has(&doc, wrap, ":has(:is(.a img))"));
	assert!(!has(&doc, body, ":has(.card + .x .a)") && has(&doc, body, ":has(.card + .x .b)"));
	assert!(has(&doc, inner, ":not(:has(*))"));
	// Below the sibling its leading steps end at, not below one they skip.
	let last = el(&mut doc, body, Tag::Div, "y");
	let deep = el(&mut doc, last, Tag::Div, "c");
	el(&mut doc, deep, Tag::Span, "d");
	assert!(has(&doc, card, ":has(~ .x ~ .y .d)") && has(&doc, card, ":has(~ .x + .y > .c > .d)"));
	assert!(!has(&doc, card, ":has(~ .x ~ .y .b)") && !has(&doc, card, ":has(~ .x ~ .y > .d)"));
	assert!(!has(&doc, card, ":has(~ .y ~ .x)") && !has(&doc, card, ":has(~ .y .y)"));
	// A part belongs to the nearest host above it, here the sibling itself.
	doc.set_attr(last, "data-component", "y");
	doc.set_attr(deep, "part", "label");
	assert!(has(&doc, card, ":has(~ .y:is(body *)::part(label))"));
	doc.set_attr(deep, "data-component", "c");
	let nested = el(&mut doc, deep, Tag::Span, "");
	doc.set_attr(nested, "part", "inner");
	assert!(!has(&doc, card, ":has(~ .y:is(body *)::part(inner))"));
}

#[test]
fn has_anchor_indexes_follow_new_keys_and_empty_alternatives() {
	let mut doc = doc_with(
		":is(.a, .b):has(~ .detail:not(:empty)) { margin-left:3px }
		 [data-run] > :has(+ .detail:not(:empty)) { margin-right:4px }",
	);
	assert!(!doc.styles.deps.unkeyed_has_anchors());
	let body = doc.body();
	let row = el(&mut doc, body, Tag::Div, "");
	let a = el(&mut doc, row, Tag::Span, "");
	let b = el(&mut doc, row, Tag::Span, "");
	let detail = el(&mut doc, row, Tag::Span, "detail");
	restyle(&mut doc);
	let text = doc.append_text(detail, "first");
	restyle(&mut doc);
	doc.add_class(a, "a");
	doc.add_class(b, "b");
	doc.set_attr(row, "data-run", "yes");
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, a), Property::MarginLeft), 3.0);
	assert_eq!(px(&style(&mut doc, b), Property::MarginLeft), 3.0);
	assert_eq!(px(&style(&mut doc, b), Property::MarginRight), 4.0);
	doc.remove(text);
	assert_eq!(px(&style(&mut doc, a), Property::MarginLeft), 0.0);
	assert_eq!(px(&style(&mut doc, b), Property::MarginLeft), 0.0);
	assert_eq!(px(&style(&mut doc, b), Property::MarginRight), 0.0);
}

#[test]
fn has_leaf_invalidation_keeps_unkeyed_alternatives_and_stateful_descendants() {
	let mut doc = doc_with(
		":is(.named, :not(.off)):has(> .hit) { margin-top:2px }
		 .box:has(:focus-visible) { margin-left:3px }
		 .box:has(> :is(.left + .right)) { margin-right:4px }",
	);
	let body = doc.body();
	let boxed = el(&mut doc, body, Tag::Div, "box");
	let left = el(&mut doc, boxed, Tag::Span, "left");
	let right = el(&mut doc, boxed, Tag::Span, "right");
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, boxed), Property::MarginRight), 4.0);

	let between = doc.create(Tag::Span);
	doc.insert_before(boxed, between, Some(right));
	assert_eq!(px(&style(&mut doc, boxed), Property::MarginRight), 0.0);
	let hit = doc.create(Tag::Span);
	doc.add_class(hit, "hit");
	doc.node_mut(hit)
		.element_state
		.set(ElementState::FOCUS_VISIBLE, true);
	doc.append(left, hit);
	assert_eq!(px(&style(&mut doc, left), Property::MarginTop), 2.0);
	assert_eq!(px(&style(&mut doc, boxed), Property::MarginLeft), 3.0);
	doc.detach(hit);
	assert_eq!(px(&style(&mut doc, boxed), Property::MarginLeft), 0.0);
}

#[test]
fn has_anchors_in_tern_sheets_are_keyed() {
	let root = stencil_checkout::crate_dir!().join("../..");
	let mut doc = doc_with("");
	for package in ["app/tern", "app/tern-surface", "lib/kit", "lib/theme-geist"] {
		let mut dirs = vec![root.join(package).join("styles")];
		while let Some(dir) = dirs.pop() {
			for entry in std::fs::read_dir(dir).unwrap() {
				let path = entry.unwrap().path();
				if path.is_dir() {
					dirs.push(path);
					continue;
				}
				if path.extension().is_none_or(|ext| ext != "css") {
					continue;
				}
				let css = std::fs::read_to_string(&path).unwrap();
				if css.contains(":has(") {
					doc.add_sheet(path.to_str().unwrap(), &css);
					assert!(!doc.styles.deps.unkeyed_has_anchors(), "{}", path.display());
				}
			}
		}
	}
}

#[test]
fn first_has_sheet_tracks_matches_in_an_existing_tree() {
	let mut doc = Document::new();
	let body = doc.body();
	let card = el(&mut doc, body, Tag::Div, "card");
	let label = el(&mut doc, card, Tag::Span, "label");
	let item = el(&mut doc, card, Tag::Span, "");
	doc.add_classes(item, "item\tselected\u{2003}item");
	restyle(&mut doc);
	assert!(
		doc.add_sheet(
			"late.css",
			".card:has(> .selected){margin-left:1px} .label:has(+ .item){margin-right:2px}",
		)
		.is_empty()
	);
	assert_eq!(px(&style(&mut doc, card), Property::MarginLeft), 1.0);
	assert_eq!(px(&base(&doc, label), Property::MarginRight), 2.0);

	// Neither class had a `:has()` observer when the nodes were inserted.
	doc.remove_class(item, "selected");
	assert_eq!(px(&style(&mut doc, card), Property::MarginLeft), 0.0);
	doc.detach(item);
	assert_eq!(px(&style(&mut doc, label), Property::MarginRight), 0.0);
	doc.append(card, item);
	assert_eq!(px(&style(&mut doc, label), Property::MarginRight), 2.0);
}

#[test]
fn has_follows_changes_below_and_beside_its_anchor() {
	let mut doc = doc_with(
		".card:has(.on){margin-left:1px} .card:has(> .on) .title{margin-top:2px} li:has(+ \
		 li.sel){margin-right:3px} .a:has(.x) + .b{margin-bottom:4px} .box:has(:hover){opacity:.5} \
		 .slot:has(> :empty){padding-left:5px}",
	);
	let body = doc.body();
	let left = |doc: &mut Document, n| px(&style(doc, n), Property::MarginLeft);
	// A class deep below the anchor; the element leaving and coming back.
	let card = el(&mut doc, body, Tag::Div, "card");
	let title = el(&mut doc, card, Tag::Div, "title");
	let deep = el(&mut doc, title, Tag::Span, "");
	assert_eq!(left(&mut doc, card), 0.0);
	doc.add_class(deep, "on");
	assert_eq!(left(&mut doc, card), 1.0);
	doc.detach(deep);
	assert_eq!(left(&mut doc, card), 0.0, "removed");
	doc.append(title, deep);
	assert_eq!(left(&mut doc, card), 1.0, "inserted");
	// An ancestor compound's `:has()` decides for its descendants.
	let top = |doc: &mut Document| px(&style(doc, title), Property::MarginTop);
	assert_eq!(top(&mut doc), 0.0, "`.on` is no child of the card");
	let child = el(&mut doc, card, Tag::Span, "on");
	assert_eq!(top(&mut doc), 2.0);
	doc.remove_class(child, "on");
	assert_eq!(top(&mut doc), 0.0);
	// `+` steps: the anchor before the element that changed.
	let list = el(&mut doc, body, Tag::Ul, "");
	let items: Vec<NodeId> = (0..3).map(|_| el(&mut doc, list, Tag::Li, "")).collect();
	doc.add_class(items[2], "sel");
	let right = |doc: &mut Document, n| px(&style(doc, n), Property::MarginRight);
	assert_eq!([right(&mut doc, items[0]), right(&mut doc, items[1])], [0.0, 3.0]);
	let between = doc.create(Tag::Li);
	doc.insert_before(list, between, Some(items[2]));
	assert_eq!(right(&mut doc, items[1]), 0.0, "no longer before the selected one");
	assert_eq!(right(&mut doc, between), 3.0);
	// A sibling compound's `:has()` decides for the sibling after it.
	let a = el(&mut doc, body, Tag::Div, "a");
	let b = el(&mut doc, body, Tag::Div, "b");
	let x = el(&mut doc, a, Tag::Span, "");
	assert_eq!(px(&style(&mut doc, b), Property::MarginBottom), 0.0);
	doc.add_class(x, "x");
	assert_eq!(px(&style(&mut doc, b), Property::MarginBottom), 4.0);
	// State below the anchor, and `:empty` turning as text comes and goes.
	let boxed = el(&mut doc, body, Tag::Div, "box");
	let hovered = el(&mut doc, boxed, Tag::Span, "");
	doc.node_mut(hovered)
		.element_state
		.set(ElementState::HOVER, true);
	doc.mark_style(hovered);
	assert_eq!(style(&mut doc, boxed).number(Property::Opacity), Some(0.5));
	let slot = el(&mut doc, body, Tag::Div, "slot");
	let field = el(&mut doc, slot, Tag::Span, "");
	assert_eq!(px(&style(&mut doc, slot), Property::PaddingLeft), 5.0);
	doc.set_text(field, "full");
	assert_eq!(px(&style(&mut doc, slot), Property::PaddingLeft), 0.0);
}

#[test]
fn has_follows_trees_changed_off_the_document() {
	let mut doc = doc_with(".card:has(> .x){margin-left:1px}");
	let body = doc.body();
	let margin = |doc: &mut Document, n| px(&style(doc, n), Property::MarginLeft);
	// Built off the document, the `.x` arriving after its anchor.
	let fresh = doc.create(Tag::Div);
	let card = el(&mut doc, fresh, Tag::Div, "card");
	let x = el(&mut doc, card, Tag::Span, "x");
	doc.append(body, fresh);
	assert_eq!(margin(&mut doc, card), 1.0);
	doc.remove_class(x, "x");
	assert_eq!(margin(&mut doc, card), 0.0, "a change once inserted");
	// A styled tree changed while off the document, back under the same
	// parent: its anchor re-matches.
	doc.detach(fresh);
	doc.add_class(x, "x");
	doc.append(body, fresh);
	assert_eq!(margin(&mut doc, card), 1.0);
}

#[test]
fn has_follows_trees_built_in_place() {
	let mut doc = doc_with(
		".card:has(.x){margin-left:1px} li:has(+ .sel){margin-right:2px} .box:has(:is(.ctx ~ * \
		 .y)){margin-top:3px}",
	);
	let body = doc.body();
	let left = |doc: &mut Document, n| px(&style(doc, n), Property::MarginLeft);
	let card = el(&mut doc, body, Tag::Div, "card");
	assert_eq!(left(&mut doc, card), 0.0);
	// A root inserted first, then filled and given classes deep below.
	let root = el(&mut doc, card, Tag::Div, "");
	let mid = el(&mut doc, root, Tag::Div, "");
	let deep = el(&mut doc, mid, Tag::Span, "");
	doc.add_class(deep, "x");
	assert_eq!(left(&mut doc, card), 1.0, "a class given inside the new tree");
	// Once styled, changes in the tree search the anchors again.
	doc.remove_class(deep, "x");
	assert_eq!(left(&mut doc, card), 0.0, "the class removed after a style walk");
	let late = el(&mut doc, mid, Tag::I, "");
	restyle(&mut doc);
	doc.add_class(late, "x");
	assert_eq!(left(&mut doc, card), 1.0, "an element added after a walk, changed after the next");
	// A new root changed where it stands: the anchors beside it.
	let list = el(&mut doc, body, Tag::Ul, "");
	let first = el(&mut doc, list, Tag::Li, "");
	assert_eq!(px(&style(&mut doc, first), Property::MarginRight), 0.0);
	let second = el(&mut doc, list, Tag::Li, "");
	doc.add_class(second, "sel");
	assert_eq!(px(&style(&mut doc, first), Property::MarginRight), 2.0);
	// A new root turning into a context compound: the anchors it lets match
	// beside it.
	let boxed = el(&mut doc, body, Tag::Div, "box");
	el(&mut doc, boxed, Tag::Span, "y");
	assert_eq!(px(&style(&mut doc, boxed), Property::MarginTop), 0.0);
	let ctx = doc.create(Tag::Div);
	doc.insert_before(body, ctx, Some(boxed));
	doc.add_class(ctx, "ctx");
	assert_eq!(px(&style(&mut doc, boxed), Property::MarginTop), 3.0);
}

/// A class given to the root of a tree built in place keeps what changed
/// inside the tree before.
#[test]
fn has_follows_a_new_trees_contents_when_its_root_changes_after() {
	let mut doc = doc_with(".card:has(.x){margin-left:1px} .slot:has(> .y){margin-top:1px}");
	let body = doc.body();
	let card = el(&mut doc, body, Tag::Div, "card");
	let slot = el(&mut doc, card, Tag::Div, "slot");
	restyle(&mut doc);
	let root = el(&mut doc, slot, Tag::Div, "");
	let inner = el(&mut doc, root, Tag::Span, "");
	doc.add_class(inner, "x");
	doc.add_class(root, "y");
	assert_eq!(px(&style(&mut doc, slot), Property::MarginTop), 1.0, "the root's class");
	assert_eq!(px(&style(&mut doc, card), Property::MarginLeft), 1.0, "the class inside it");
}

#[test]
fn a_context_inside_has_reaches_anchors_below_it() {
	let mut doc = doc_with(".box:has(:is(.ctx .x)){margin-left:1px}");
	let body = doc.body();
	let outer = el(&mut doc, body, Tag::Div, "");
	let boxed = el(&mut doc, outer, Tag::Div, "box");
	el(&mut doc, boxed, Tag::Span, "x");
	assert_eq!(px(&style(&mut doc, boxed), Property::MarginLeft), 0.0);
	doc.add_class(outer, "ctx");
	assert_eq!(px(&style(&mut doc, boxed), Property::MarginLeft), 1.0, "a context above the anchor");
}

#[test]
fn a_sibling_step_inside_is_follows_the_previous_sibling() {
	let mut doc = doc_with(":is(.a + .b){margin-bottom:4px}");
	let body = doc.body();
	let first = el(&mut doc, body, Tag::Div, "");
	let second = el(&mut doc, body, Tag::Div, "b");
	assert_eq!(px(&style(&mut doc, second), Property::MarginBottom), 0.0);
	doc.add_class(first, "a");
	assert_eq!(px(&style(&mut doc, second), Property::MarginBottom), 4.0);
	doc.remove(first);
	assert_eq!(px(&style(&mut doc, second), Property::MarginBottom), 0.0, "no previous sibling");
	let front = el(&mut doc, body, Tag::Div, "a");
	doc.detach(front);
	doc.insert_before(body, front, Some(second));
	assert_eq!(px(&style(&mut doc, second), Property::MarginBottom), 4.0, "an `.a` inserted before");
}

#[test]
fn an_edge_selector_inside_where_concerns_only_the_elements_its_alternatives_match() {
	// Both forms test only rows: a list of other elements growing restyles
	// the new item, not every old item's subtree.
	let mut doc = doc_with(
		":where(tr.x:last-child)>:where(td.x){margin-left:1px} :where(table.x tr:last-child > \
		 td){margin-right:1px}",
	);
	let body = doc.body();
	let list = el(&mut doc, body, Tag::Div, "list");
	for _ in 0..20 {
		let item = el(&mut doc, list, Tag::Div, "item");
		for _ in 0..3 {
			el(&mut doc, item, Tag::Span, "");
		}
	}
	restyle(&mut doc);
	doc.flush_times = crate::FlushTimes::default();
	let last = el(&mut doc, list, Tag::Div, "item");
	el(&mut doc, last, Tag::Span, "");
	restyle(&mut doc);
	assert!(
		doc.flush_times.restyled <= 3,
		"the new item and its child (and the old last item), not every subtree: {}",
		doc.flush_times.restyled
	);
	// The rule still follows its rows.
	let table = el(&mut doc, body, Tag::Table, "x");
	let row = el(&mut doc, table, Tag::Tr, "x");
	let cell = el(&mut doc, row, Tag::Td, "x");
	assert_eq!(px(&style(&mut doc, cell), Property::MarginLeft), 1.0);
	assert_eq!(px(&style(&mut doc, cell), Property::MarginRight), 1.0);
	let next = el(&mut doc, table, Tag::Tr, "x");
	el(&mut doc, next, Tag::Td, "x");
	assert_eq!(px(&style(&mut doc, cell), Property::MarginLeft), 0.0, "no longer the last row");
	assert_eq!(px(&style(&mut doc, cell), Property::MarginRight), 0.0, "nor in the context form");
}

#[test]
fn removing_a_child_re_matches_only_its_next_sibling_for_a_leading_plus_selector() {
	// `.a + *` applies to any element after an `.a`: relaxed to its subject
	// it is `*`, so only the previous sibling may decide who re-matches.
	let mut doc = doc_with(".a+*{margin-left:2px}");
	let body = doc.body();
	let kids: Vec<NodeId> = (0..10)
		.map(|i| {
			let k = el(&mut doc, body, Tag::Div, if i == 2 { "a" } else { "k" });
			for _ in 0..5 {
				el(&mut doc, k, Tag::Span, "");
			}
			k
		})
		.collect();
	assert_eq!(px(&style(&mut doc, kids[3]), Property::MarginLeft), 2.0);
	doc.flush_times = crate::FlushTimes::default();
	doc.remove(kids[5]);
	restyle(&mut doc);
	assert_eq!(doc.flush_times.restyled, 1, "the removed child's next sibling, not the parent");
	doc.remove(kids[3]);
	assert_eq!(px(&style(&mut doc, kids[4]), Property::MarginLeft), 2.0, "now after the `.a`");
	doc.remove_class(kids[2], "a");
	assert_eq!(px(&style(&mut doc, kids[4]), Property::MarginLeft), 0.0, "the `.a` went");
}

#[test]
fn removing_a_has_sheet_stops_invalidating_earlier_siblings() {
	let mut doc = doc_with(".row > .inner { margin-left: 1px }");
	doc.add_sheet(
		"plugin.css",
		".row:has(~ .hit):not(:has(~ .row ~ .hit)) > .inner { margin-left: 4px }",
	);
	let body = doc.body();
	let list = el(&mut doc, body, Tag::Div, "list");
	let mut inners = Vec::new();
	for _ in 0..30 {
		let row = el(&mut doc, list, Tag::Div, "row");
		inners.push(el(&mut doc, row, Tag::Span, "inner"));
	}
	let hit = el(&mut doc, list, Tag::Div, "hit");
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, *inners.last().unwrap()), Property::MarginLeft), 4.0);
	assert_eq!(px(&style(&mut doc, inners[0]), Property::MarginLeft), 1.0);

	assert_eq!(doc.remove_sheet("plugin.css"), 1);
	restyle(&mut doc);
	assert!(!doc.styles.deps.tracks_has());
	assert_eq!(px(&style(&mut doc, *inners.last().unwrap()), Property::MarginLeft), 1.0);

	doc.flush_times = crate::FlushTimes::default();
	let extra = el(&mut doc, list, Tag::Div, "extra");
	restyle(&mut doc);
	assert_eq!(
		doc.flush_times.restyled, 1,
		"removed :has() sheet must not keep invalidating earlier siblings"
	);
	doc.remove(hit);
	doc.remove(extra);
	restyle(&mut doc);

	// Reintroducing a different :has() sheet after a rebuild must still
	// invalidate anchors without colliding with prior per-node :has() cache
	// generations.
	doc.add_sheet("plugin2.css", ".row:has(~ .other) > .inner { margin-right: 6px }");
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, inners[0]), Property::MarginRight), 0.0);
	let other = el(&mut doc, list, Tag::Div, "other");
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, inners[0]), Property::MarginRight), 6.0);
	doc.remove(other);
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, inners[0]), Property::MarginRight), 0.0);
}

#[test]
fn replacing_a_has_sheet_with_a_different_tested_attribute_reindexes_elements() {
	let mut doc = doc_with("");
	doc.replace_sheet("attrs.css", ".row:has(.x) [data-a='1'] { margin-left: 5px }");
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "host");
	for _ in 0..20 {
		el(&mut doc, host, Tag::Div, "plain");
	}
	let target = el(&mut doc, host, Tag::Span, "item");
	doc.set_attr(target, "data-b", "1");
	restyle(&mut doc);

	doc.replace_sheet("attrs.css", ".on [data-b='1'] { margin-left: 7px }");
	restyle(&mut doc);
	assert_eq!(
		doc.styles
			.elements
			.value(crate::Atom::new("data-b"), "1")
			.map(|carriers| carriers.iter().collect::<Vec<_>>()),
		Some(vec![target])
	);

	doc.flush_times = crate::FlushTimes::default();
	doc.add_class(host, "on");
	restyle(&mut doc);
	assert_eq!(doc.flush_times.restyled, 2);
	assert_eq!(px(&style(&mut doc, target), Property::MarginLeft), 7.0);
}

#[test]
fn removing_a_scoped_has_sheet_flushes_pending_has_changes_before_rebuild() {
	let mut doc = doc_with("");
	doc.replace_scoped_sheet("scoped.css", ".row:has(.a) { margin-left: 3px }", "s1");
	doc.add_sheet("late.css", ".card:has(.hit) { margin-left: 9px }");
	let body = doc.body();
	let scope = el(&mut doc, body, Tag::Div, "host");
	doc.set_attr(scope, "data-scope", "s1");
	let card = el(&mut doc, body, Tag::Div, "card");
	restyle(&mut doc);

	let hit = doc.create(Tag::Div);
	doc.append(card, hit);
	doc.add_class(hit, "hit");
	assert_eq!(doc.remove_sheet("scoped.css"), 1);
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, card), Property::MarginLeft), 9.0);
}

#[test]
fn removing_a_non_has_sheet_does_not_mark_deps_stale() {
	let mut doc = doc_with(".row:has(.a) { margin-left: 3px }");
	doc.replace_scoped_sheet("plain.css", ".q { margin-left: 4px }", "s1");
	restyle(&mut doc);
	assert!(!doc.styles.deps_stale);

	doc.replace_scoped_sheet("plain.css", ".q { margin-left: 6px }", "s1");
	assert!(!doc.styles.deps_stale);
	assert_eq!(doc.remove_sheet("plain.css"), 1);
	assert!(!doc.styles.deps_stale);

	// A sheet whose @scope boundary uses :has() still marks deps stale.
	doc.add_sheet("scoped-has.css", "@scope (.wrap:has(.b)) { .q { margin-left: 8px } }");
	restyle(&mut doc);
	assert_eq!(doc.remove_sheet("scoped-has.css"), 1);
	assert!(doc.styles.deps_stale);
}

#[test]
fn removing_a_scoped_has_sheet_drops_its_invalidation_before_full_restyle() {
	let mut doc = doc_with("");
	doc.replace_scoped_sheet("scoped.css", ".row:has(~ .hit) { margin-left: 3px }", "s1");
	let body = doc.body();
	let scope = el(&mut doc, body, Tag::Div, "host");
	doc.set_attr(scope, "data-scope", "s1");
	for _ in 0..20 {
		el(&mut doc, scope, Tag::Div, "row");
	}
	restyle(&mut doc);
	assert!(doc.styles.deps.tracks_has());

	assert_eq!(doc.remove_sheet("scoped.css"), 1);
	restyle(&mut doc);
	assert!(!doc.styles.deps.tracks_has());
	doc.flush_times = crate::FlushTimes::default();
	let _extra = el(&mut doc, scope, Tag::Div, "hit");
	restyle(&mut doc);
	assert_eq!(doc.flush_times.restyled, 1);
}

#[test]
fn nth_child_of_selector_follows_sibling_class_changes() {
	let mut doc = doc_with(".i{margin-left:1px} .i:nth-child(1 of .on){margin-left:5px}");
	let body = doc.body();
	let row = el(&mut doc, body, Tag::Div, "");
	let a = el(&mut doc, row, Tag::Div, "i");
	let b = el(&mut doc, row, Tag::Div, "i on");
	assert_eq!(px(&style(&mut doc, b), Property::MarginLeft), 5.0);
	doc.add_class(a, "on");
	assert_eq!(px(&style(&mut doc, a), Property::MarginLeft), 5.0);
	assert_eq!(px(&style(&mut doc, b), Property::MarginLeft), 1.0);
}

#[test]
fn is_empty_and_sibling_combinators_match() {
	let mut doc = doc_with("");
	let body = doc.body();
	let a = el(&mut doc, body, Tag::Div, "a");
	let b = el(&mut doc, body, Tag::Div, "b on");
	let c = el(&mut doc, body, Tag::Div, "c");
	assert!(doc.matches(a, ":is(.a,.on)") && doc.matches(b, ":is(.a,.on)"));
	assert!(!doc.matches(c, ":is(.a,.on)"));
	assert!(doc.matches(a, ":empty"));
	doc.append_text(a, "");
	assert!(doc.matches(a, ":empty"), "a zero-length text node does not count");
	doc.append_text(a, "x");
	assert!(!doc.matches(a, ":empty"));
	assert!(!doc.matches(body, ":empty"), "a, b and c are children");
	assert!(doc.matches(b, ".a + .b") && doc.matches(c, ".on + .c"));
	assert!(!doc.matches(c, ".a + .c"), "a is not c's previous sibling");
	assert!(doc.matches(c, ".a ~ .c") && doc.matches(c, ".a ~ .on ~ .c"));
	assert!(!doc.matches(a, ".c ~ .a") && !doc.matches(a, "* ~ .a"), "nothing before a");
	assert!(doc.matches(a, ":has(~ .c)") && !doc.matches(c, ":has(~ .a)"));
}

#[test]
fn next_sibling_selector_follows_sibling_class_changes() {
	let mut doc = doc_with(".i{margin-left:1px} .i.on + .i{margin-left:5px}");
	let body = doc.body();
	let row = el(&mut doc, body, Tag::Div, "");
	let a = el(&mut doc, row, Tag::Div, "i");
	let b = el(&mut doc, row, Tag::Div, "i");
	assert_eq!(px(&style(&mut doc, b), Property::MarginLeft), 1.0);
	doc.add_class(a, "on");
	assert_eq!(px(&style(&mut doc, b), Property::MarginLeft), 5.0);
	doc.remove_class(a, "on");
	assert_eq!(px(&style(&mut doc, b), Property::MarginLeft), 1.0);
}

/// Restyles, runs `change`, restyles again and returns the elements that
/// second restyle matched or cascaded, in document order.
fn restyled_by(doc: &mut Document, change: impl FnOnce(&mut Document)) -> Vec<NodeId> {
	restyle(doc);
	doc.work_trace = Some(crate::WorkTrace::default());
	change(doc);
	restyle(doc);
	doc.work_trace.take().expect("tracing").restyled
}

/// `count` classless children of `parent`, each with a span child.
fn fillers(doc: &mut Document, parent: NodeId, count: usize) {
	for _ in 0..count {
		let f = el(doc, parent, Tag::Div, "");
		el(doc, f, Tag::Span, "");
	}
}

#[test]
fn a_has_flip_before_a_later_sibling_subject_restyles_those_subjects_alone() {
	let mut doc = doc_with(
		".side:has(.x) ~ .panel{margin-left:7px} .side:has(.x) ~ .foot{margin-right:8px}
		 .row:has(~ .sel) ~ .row{margin-top:9px}",
	);
	let body = doc.body();
	let early = el(&mut doc, body, Tag::Div, "panel");
	let side = el(&mut doc, body, Tag::Div, "side");
	let flag = el(&mut doc, side, Tag::Span, "");
	let p1 = el(&mut doc, body, Tag::Div, "panel");
	fillers(&mut doc, p1, 3);
	let between = el(&mut doc, body, Tag::Div, "");
	fillers(&mut doc, between, 3);
	let p2 = el(&mut doc, body, Tag::Div, "panel");
	let foot = el(&mut doc, body, Tag::Div, "foot");
	let left = |doc: &mut Document, n| px(&style(doc, n), Property::MarginLeft);
	let right = |doc: &mut Document, n| px(&style(doc, n), Property::MarginRight);
	assert_eq!([left(&mut doc, p1), left(&mut doc, p2), right(&mut doc, foot)], [0.0; 3]);

	let restyled = restyled_by(&mut doc, |doc| doc.add_class(flag, "x"));
	assert_eq!(
		restyled,
		[flag, p1, p2, foot],
		"each rule's later subjects, not every element beside the anchor"
	);
	assert_eq!([left(&mut doc, p1), left(&mut doc, p2), right(&mut doc, foot)], [7.0, 7.0, 8.0]);
	assert_eq!(left(&mut doc, early), 0.0, "a `.panel` before the anchor is no subject");

	doc.remove_class(flag, "x");
	assert_eq!([left(&mut doc, p1), left(&mut doc, p2), right(&mut doc, foot)], [0.0; 3]);

	// An anchor beside the changed element, not above it, still decides.
	let list = el(&mut doc, body, Tag::Div, "");
	let rows: Vec<NodeId> = (0..4)
		.map(|_| el(&mut doc, list, Tag::Div, "row"))
		.collect();
	let top = |doc: &mut Document, n| px(&style(doc, n), Property::MarginTop);
	assert_eq!(top(&mut doc, rows[1]), 0.0);
	doc.add_class(rows[3], "sel");
	assert_eq!([top(&mut doc, rows[1]), top(&mut doc, rows[2]), top(&mut doc, rows[3])], [
		9.0, 9.0, 9.0
	]);
	assert_eq!(top(&mut doc, rows[0]), 0.0, "no `.row` before the first");
	doc.remove_class(rows[3], "sel");
	assert_eq!(top(&mut doc, rows[2]), 0.0);
}

/// A replacement subtree can acquire its classes and sibling order before
/// its first style walk, then lose a sibling after a demand read.
#[test]
fn remounted_rows_keep_sibling_and_ancestor_matches() {
	let mut doc = doc_with(".flag + .badge{margin-top:2px} .active .badge{margin-left:4px}");
	let body = doc.body();
	let list = el(&mut doc, body, Tag::Div, "");
	restyle(&mut doc);

	for _ in 0..2 {
		let row = doc.create(Tag::Div);
		let flag = doc.create(Tag::Span);
		doc.add_classes(flag, "lead\u{2003}flag");
		doc.append(row, flag);
		let badge = doc.create(Tag::Span);
		doc.add_classes(badge, "badge");
		doc.append(row, badge);
		doc.append(list, row);
		doc.resolve_pending_styles(badge);
		assert_eq!(px(&doc.node(badge).style.computed, Property::MarginTop), 2.0);

		doc.remove(flag);
		let current = style(&mut doc, badge);
		assert_eq!(px(&current, Property::MarginTop), 0.0);
		assert_eq!(px(&current, Property::MarginLeft), 0.0);
		doc.add_class(list, "active");
		assert_eq!(px(&style(&mut doc, badge), Property::MarginLeft), 4.0);

		doc.remove(row);
		doc.remove_class(list, "active");
		restyle(&mut doc);
	}
}

#[test]
fn an_ancestor_class_change_re_matches_only_descendants_its_selectors_can_reach() {
	let mut doc = doc_with(
		".a .b{margin-left:1px} .a>.b{margin-top:2px} .p:not(.a) .n{margin-left:3px}
		 :is(.x,.y)>.b{margin-right:4px} .a .q>.i{padding-left:1px}",
	);
	let body = doc.body();
	let p = el(&mut doc, body, Tag::Div, "p");
	let b1 = el(&mut doc, p, Tag::Div, "b");
	let b2 = el(&mut doc, b1, Tag::Div, "b");
	let n = el(&mut doc, b1, Tag::Div, "n");
	let q = el(&mut doc, p, Tag::Div, "q");
	let i1 = el(&mut doc, q, Tag::Div, "i");
	let i2 = el(&mut doc, p, Tag::Div, "i");
	fillers(&mut doc, p, 5);
	assert_eq!(px(&style(&mut doc, n), Property::MarginLeft), 3.0);

	let restyled = restyled_by(&mut doc, |doc| doc.add_class(p, "a"));
	assert_eq!(restyled, [p, b1, b2, n, i1], "what the selectors' rest reaches, not the rest");
	assert_eq!(px(&style(&mut doc, i1), Property::PaddingLeft), 1.0);
	assert_eq!(px(&style(&mut doc, i2), Property::PaddingLeft), 0.0, "not in a `.q`");
	let (s1, s2) = (style(&mut doc, b1), style(&mut doc, b2));
	assert_eq!((px(&s1, Property::MarginLeft), px(&s1, Property::MarginTop)), (1.0, 2.0));
	assert_eq!(
		(px(&s2, Property::MarginLeft), px(&s2, Property::MarginTop)),
		(1.0, 0.0),
		"`>` is one level"
	);
	assert_eq!(px(&style(&mut doc, n), Property::MarginLeft), 0.0, "`:not(.a)` no longer matches");

	doc.remove_class(p, "a");
	assert_eq!(px(&style(&mut doc, b1), Property::MarginLeft), 0.0);
	assert_eq!(px(&style(&mut doc, b1), Property::MarginTop), 0.0);
	assert_eq!(px(&style(&mut doc, n), Property::MarginLeft), 3.0);

	let restyled = restyled_by(&mut doc, |doc| doc.add_class(p, "y"));
	assert_eq!(restyled, [p, b1], "`:is()` keys each alternative; `>` reaches children only");
	assert_eq!(px(&style(&mut doc, b1), Property::MarginRight), 4.0);
	assert_eq!(px(&style(&mut doc, b2), Property::MarginRight), 0.0);
}

#[test]
fn moving_a_styled_subtree_keeps_its_descendants_reachable_by_later_selectors() {
	let mut doc = doc_with("");
	let body = doc.body();
	let left = el(&mut doc, body, Tag::Div, "");
	let right = el(&mut doc, body, Tag::Div, "");
	let rows = el(&mut doc, left, Tag::Div, "");
	let row = el(&mut doc, rows, Tag::Div, "");
	let badge = el(&mut doc, row, Tag::Span, "badge");
	// The subtree and its classes predate the selector.
	assert!(
		doc.add_sheet("late.css", ".busy .badge{opacity:.5}")
			.is_empty()
	);
	restyle(&mut doc);
	doc.lift(rows);
	doc.append(right, rows);
	restyle(&mut doc);
	doc.add_class(right, "busy");
	assert_eq!(style(&mut doc, badge).number(Property::Opacity), Some(0.5));
	doc.remove_class(right, "busy");
	assert_eq!(style(&mut doc, badge).number(Property::Opacity), Some(1.0));
}

#[test]
fn a_compound_losing_one_class_and_gaining_another_re_matches_below() {
	let mut doc = doc_with(".a.b .c{margin-left:1px}");
	let body = doc.body();
	let p = el(&mut doc, body, Tag::Div, "a b");
	let c = el(&mut doc, p, Tag::Div, "c");
	assert_eq!(px(&style(&mut doc, c), Property::MarginLeft), 1.0);
	// Each changed class's filter (the other class) holds only before.
	doc.remove_class(p, "a");
	doc.remove_class(p, "b");
	assert_eq!(px(&style(&mut doc, c), Property::MarginLeft), 0.0);
	// … and only after.
	doc.add_class(p, "b");
	doc.add_class(p, "a");
	assert_eq!(px(&style(&mut doc, c), Property::MarginLeft), 1.0);
	// One class swapped for another at once.
	doc.remove_class(p, "b");
	doc.add_class(p, "x");
	assert_eq!(px(&style(&mut doc, c), Property::MarginLeft), 0.0);
}

#[test]
fn ancestor_state_attribute_and_id_changes_re_match_their_subjects() {
	let mut doc =
		doc_with(".g:hover .c{opacity:.5} [data-x=y] .c{margin-left:1px} #k .c{margin-top:2px}");
	let body = doc.body();
	let g = el(&mut doc, body, Tag::Div, "g");
	let c = el(&mut doc, g, Tag::Div, "c");
	fillers(&mut doc, g, 5);

	let restyled = restyled_by(&mut doc, |doc| {
		doc.node_mut(g).element_state.set(ElementState::HOVER, true);
		doc.mark_style(g);
	});
	assert_eq!(restyled, [g, c]);
	assert_eq!(style(&mut doc, c).number(Property::Opacity), Some(0.5));
	doc.node_mut(g)
		.element_state
		.set(ElementState::HOVER, false);
	doc.mark_style(g);
	assert_eq!(style(&mut doc, c).number(Property::Opacity), Some(1.0));

	let restyled = restyled_by(&mut doc, |doc| doc.set_attr(g, "data-x", "y"));
	assert_eq!(restyled, [g, c]);
	assert_eq!(px(&style(&mut doc, c), Property::MarginLeft), 1.0);
	doc.set_attr(g, "data-x", "z");
	assert_eq!(px(&style(&mut doc, c), Property::MarginLeft), 0.0, "a changed value");

	let restyled = restyled_by(&mut doc, |doc| doc.set_attr(g, "id", "k"));
	assert_eq!(restyled, [g, c]);
	assert_eq!(px(&style(&mut doc, c), Property::MarginTop), 2.0);
	doc.remove_attr(g, "id");
	assert_eq!(px(&style(&mut doc, c), Property::MarginTop), 0.0);
}

#[test]
fn attribute_changes_only_restyle_elements_that_can_supply_the_selector_input() {
	let mut doc = doc_with(
		":where(.surface) :where(button, [role=button], [role=tab]):where([disabled], \
		 [aria-busy=true]) .cell { margin-left:3px }
		 .label::before { content:attr(aria-busy) }",
	);
	let body = doc.body();
	let surface = el(&mut doc, body, Tag::Div, "surface");
	let row = el(&mut doc, surface, Tag::Div, "");
	let cell = el(&mut doc, row, Tag::Span, "cell");
	doc.set_attr(row, "role", "row");
	for busy in [Some("true"), Some("false"), None] {
		let work = restyled_by(&mut doc, |doc| match busy {
			Some(busy) => doc.set_attr(row, "aria-busy", busy),
			None => doc.remove_attr(row, "aria-busy"),
		});
		assert!(work.is_empty(), "a row is neither a button nor a tab: {work:?}");
	}
	doc.set_attr(row, "role", "tab");
	for (busy, left) in [(Some("true"), 3.0), (Some("false"), 0.0), (Some("true"), 3.0), (None, 0.0)]
	{
		match busy {
			Some(busy) => doc.set_attr(row, "aria-busy", busy),
			None => doc.remove_attr(row, "aria-busy"),
		}
		assert_eq!(px(&style(&mut doc, cell), Property::MarginLeft), left);
	}

	let label = el(&mut doc, body, Tag::Div, "label");
	doc.set_attr(label, "aria-busy", "idle");
	restyle(&mut doc);
	let before = generated(&doc, label, PseudoElement::Before).unwrap();
	doc.set_attr(label, "aria-busy", "working");
	restyle(&mut doc);
	assert_eq!(first_text(&doc, before).as_deref(), Some("working"));
}

#[test]
fn attribute_guards_belong_to_the_element_a_relational_argument_tests() {
	let mut doc = doc_with(
		".panel:has(> .input:not([aria-invalid=true])) { padding-left:1px }
		 .output:not(.input[aria-busy=true] + .output) { margin-top:2px }
		 .output:nth-child(2 of [aria-current]) { margin-left:3px }",
	);
	let body = doc.body();
	let panel = el(&mut doc, body, Tag::Div, "panel");
	let input = el(&mut doc, panel, Tag::Div, "input");
	let output = el(&mut doc, panel, Tag::Div, "output");
	doc.set_attr(output, "aria-current", "true");
	for (attr, subject, property, off, on) in [
		("aria-invalid", panel, Property::PaddingLeft, 1.0, 0.0),
		("aria-busy", output, Property::MarginTop, 2.0, 0.0),
		("aria-current", output, Property::MarginLeft, 0.0, 3.0),
	] {
		assert_eq!(px(&style(&mut doc, subject), property), off, "{attr} initially absent");
		doc.set_attr(input, attr, "true");
		assert_eq!(px(&style(&mut doc, subject), property), on, "{attr} set");
		doc.remove_attr(input, attr);
		assert_eq!(px(&style(&mut doc, subject), property), off, "{attr} removed");
	}
}

#[test]
fn a_state_on_an_is_compound_is_tested_only_on_elements_meeting_an_alternative() {
	let mut doc = doc_with(":is(.a,[data-r]):hover{opacity:.5}.x :is(.b,span):hover{opacity:.25}");
	let body = doc.body();
	let a = el(&mut doc, body, Tag::Div, "a");
	let r = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(r, "data-r", "1");
	let x = el(&mut doc, body, Tag::Div, "x");
	let s = el(&mut doc, x, Tag::Span, "");
	let other = el(&mut doc, x, Tag::Div, "other");
	doc.update(doc.now);
	let tests = |doc: &Document, n| doc.styles.tests_state(doc.node(n), ElementState::HOVER);
	assert!(tests(&doc, a) && tests(&doc, r) && tests(&doc, s));
	// An element no alternative accepts is not restyled when hovered.
	assert!(!tests(&doc, other) && !tests(&doc, x) && !tests(&doc, body));
	let restyled = restyled_by(&mut doc, |doc| {
		doc.node_mut(s).element_state.set(ElementState::HOVER, true);
		doc.mark_style(s);
	});
	assert_eq!(restyled, [s]);
	assert_eq!(style(&mut doc, s).number(Property::Opacity), Some(0.25));
}

#[test]
fn a_universal_subject_re_matches_the_whole_subtree() {
	let mut doc = doc_with(".a *{padding-left:5px}");
	let body = doc.body();
	let p = el(&mut doc, body, Tag::Div, "");
	let q = el(&mut doc, p, Tag::Div, "");
	let deep = el(&mut doc, q, Tag::Span, "");
	let restyled = restyled_by(&mut doc, |doc| doc.add_class(p, "a"));
	assert_eq!(restyled, [p, q, deep]);
	assert_eq!(px(&style(&mut doc, deep), Property::PaddingLeft), 5.0);
	doc.remove_class(p, "a");
	assert_eq!(px(&style(&mut doc, deep), Property::PaddingLeft), 0.0);
}

#[test]
fn a_universal_subject_held_by_child_steps_re_matches_only_what_it_reaches() {
	let mut doc = doc_with(".a #s>*{padding-left:5px} .a .k>*>*{padding-top:2px}");
	let body = doc.body();
	let p = el(&mut doc, body, Tag::Div, "");
	let s = el(&mut doc, p, Tag::Div, "");
	doc.set_attr(s, "id", "s");
	let kid = el(&mut doc, s, Tag::Span, "");
	let grand = el(&mut doc, kid, Tag::Span, "");
	let k = el(&mut doc, p, Tag::Div, "k");
	let deep = el(&mut doc, k, Tag::Div, "");
	let deeper = el(&mut doc, deep, Tag::Div, "");
	let deepest = el(&mut doc, deeper, Tag::Span, "");
	fillers(&mut doc, p, 5);
	let restyled = restyled_by(&mut doc, |doc| doc.add_class(p, "a"));
	assert_eq!(restyled, [p, kid, deeper], "not the fillers, nor what the `>` steps skip");
	assert_eq!(px(&style(&mut doc, kid), Property::PaddingLeft), 5.0);
	assert_eq!(px(&style(&mut doc, grand), Property::PaddingLeft), 0.0);
	assert_eq!(px(&style(&mut doc, deeper), Property::PaddingTop), 2.0);
	for node in [deep, deepest] {
		assert_eq!(px(&style(&mut doc, node), Property::PaddingTop), 0.0);
	}
	let restyled = restyled_by(&mut doc, |doc| doc.remove_class(p, "a"));
	assert_eq!(restyled, [p, kid, deeper]);
	assert_eq!(px(&style(&mut doc, kid), Property::PaddingLeft), 0.0);
	assert_eq!(px(&style(&mut doc, deeper), Property::PaddingTop), 0.0);
}

#[test]
fn a_universal_subject_held_to_the_changed_element_by_child_steps_re_matches_only_what_it_reaches()
{
	let mut doc = doc_with(
		".a>*{padding-left:5px} .b:focus-within>*>*{padding-top:2px} .a .z{margin-left:3px}",
	);
	let body = doc.body();
	let p = el(&mut doc, body, Tag::Div, "b");
	let kid = el(&mut doc, p, Tag::Div, "");
	let grand = el(&mut doc, kid, Tag::Span, "");
	let deep = el(&mut doc, grand, Tag::Span, "");
	fillers(&mut doc, grand, 5);
	let far = el(&mut doc, deep, Tag::Span, "z");
	let restyled = restyled_by(&mut doc, |doc| doc.add_class(p, "a"));
	assert_eq!(restyled, [p, kid, far], "its children and, by the other rule, `.z` far below");
	assert_eq!(px(&style(&mut doc, kid), Property::PaddingLeft), 5.0);
	assert_eq!(px(&style(&mut doc, grand), Property::PaddingLeft), 0.0);
	assert_eq!(px(&style(&mut doc, far), Property::MarginLeft), 3.0);
	// A state every ancestor of the focused element gains at once.
	let restyled = restyled_by(&mut doc, |doc| {
		for node in [body, p, kid, grand, deep] {
			doc.node_mut(node)
				.element_state
				.set(ElementState::FOCUS_WITHIN, true);
			doc.mark_style(node);
		}
	});
	assert_eq!(restyled, [body, p, kid, grand, deep], "not the fillers below");
	assert_eq!(px(&style(&mut doc, grand), Property::PaddingTop), 2.0);
	assert_eq!(px(&style(&mut doc, deep), Property::PaddingTop), 0.0);
	doc.remove_class(p, "a");
	assert_eq!(px(&style(&mut doc, kid), Property::PaddingLeft), 0.0);
}

#[test]
fn an_is_subject_whose_alternatives_are_keyed_re_matches_only_what_they_accept() {
	let mut doc = doc_with(".a>:is(.h,[data-b])::before{content:\"x\"}");
	let body = doc.body();
	let p = el(&mut doc, body, Tag::Div, "");
	let h = el(&mut doc, p, Tag::Div, "h");
	let b = el(&mut doc, p, Tag::Div, "");
	doc.set_attr(b, "data-b", "");
	el(&mut doc, h, Tag::Div, "h");
	fillers(&mut doc, p, 3);
	let restyled = restyled_by(&mut doc, |doc| doc.add_class(p, "a"));
	assert_eq!(restyled, [p, h, b], "only the children an alternative accepts");
	assert!(generated(&doc, h, PseudoElement::Before).is_some());
	assert!(generated(&doc, b, PseudoElement::Before).is_some());
	doc.remove_class(p, "a");
	restyle(&mut doc);
	assert!(generated(&doc, h, PseudoElement::Before).is_none());
}

#[test]
fn is_and_root_subjects_reach_every_element_they_match() {
	let mut doc = doc_with(
		":is(.a,[data-b]){margin-left:1px} :is(.k,:first-child){margin-top:2px}
		 :is(nope,.n){margin-right:3px} :is(:is(.x,.y),p){padding-left:4px}
		 :root{padding-top:5px}",
	);
	let body = doc.body();
	let a = el(&mut doc, body, Tag::Div, "a k");
	let b = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(b, "data-b", "");
	let both = el(&mut doc, body, Tag::Div, "a");
	doc.set_attr(both, "data-b", "");
	let n = el(&mut doc, body, Tag::Div, "n y");
	let para = el(&mut doc, body, Tag::P, "");
	let lead = el(&mut doc, a, Tag::Div, "");
	let left = |doc: &mut Document, node| px(&style(doc, node), Property::MarginLeft);
	assert_eq!([a, b, both, n].map(|node| left(&mut doc, node)), [1.0, 1.0, 1.0, 0.0]);
	// An unkeyed alternative keeps the selector universal.
	assert_eq!(px(&style(&mut doc, lead), Property::MarginTop), 2.0, "`:first-child` alone");
	assert_eq!(px(&style(&mut doc, a), Property::MarginTop), 2.0);
	assert_eq!(px(&style(&mut doc, b), Property::MarginTop), 0.0);
	assert_eq!(px(&style(&mut doc, n), Property::MarginRight), 3.0, "an unknown tag adds nothing");
	for node in [n, para] {
		assert_eq!(px(&style(&mut doc, node), Property::PaddingLeft), 4.0, "nested `:is()`");
	}
	let root = doc.root();
	assert_eq!(px(&style(&mut doc, root), Property::PaddingTop), 5.0);
	assert_eq!(px(&style(&mut doc, body), Property::PaddingTop), 0.0, "`:root` is the root only");
}

#[test]
fn value_and_parent_keyed_rules_reach_every_element_they_match() {
	let mut doc = doc_with(
		"[data-r=on]{margin-left:1px} [data-r=ON i]{margin-top:2px} [data-n='3']{margin-right:3px}
		 .row>*{padding-left:4px} .row>:not(.x){padding-top:5px} :root>*{padding-right:6px}",
	);
	let body = doc.body();
	let a = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(a, "data-r", "on");
	let n = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(n, "data-n", 3.0);
	let s = |doc: &mut Document, node, p| px(&style(doc, node), p);
	assert_eq!(s(&mut doc, a, Property::MarginLeft), 1.0);
	assert_eq!(s(&mut doc, a, Property::MarginTop), 2.0, "`i` compares case-insensitively");
	assert_eq!(s(&mut doc, n, Property::MarginRight), 3.0, "a number by its decimal text");
	doc.set_attr(a, "data-r", "On");
	assert_eq!(s(&mut doc, a, Property::MarginLeft), 0.0);
	assert_eq!(s(&mut doc, a, Property::MarginTop), 2.0);
	assert_eq!(s(&mut doc, body, Property::PaddingRight), 6.0, "the root's children");
	assert_eq!(s(&mut doc, a, Property::PaddingRight), 0.0);
	let row = el(&mut doc, body, Tag::Div, "row");
	let kid = el(&mut doc, row, Tag::Span, "x");
	let deep = el(&mut doc, kid, Tag::Span, "");
	assert_eq!(s(&mut doc, kid, Property::PaddingLeft), 4.0);
	assert_eq!(s(&mut doc, kid, Property::PaddingTop), 0.0, "`:not(.x)` on the child");
	assert_eq!(s(&mut doc, deep, Property::PaddingLeft), 0.0, "children only");
	doc.append(row, deep);
	assert_eq!(s(&mut doc, deep, Property::PaddingTop), 5.0, "moved under the row");
	doc.remove_class(row, "row");
	assert_eq!(s(&mut doc, deep, Property::PaddingLeft), 0.0);
}

#[test]
fn ancestors_around_sibling_steps_re_match_below() {
	let mut doc = doc_with(".a .b + .c{margin-left:1px} .s + .t .d{margin-top:2px}");
	let body = doc.body();
	// `.a` is an ancestor of the `.c` (its previous sibling's parent).
	let p = el(&mut doc, body, Tag::Div, "");
	el(&mut doc, p, Tag::Div, "b");
	let c = el(&mut doc, p, Tag::Div, "c");
	doc.add_class(p, "a");
	assert_eq!(px(&style(&mut doc, c), Property::MarginLeft), 1.0);
	doc.remove_class(p, "a");
	assert_eq!(px(&style(&mut doc, c), Property::MarginLeft), 0.0);
	// `.s` is the previous sibling of an ancestor of the `.d`.
	let s = el(&mut doc, body, Tag::Div, "");
	let t = el(&mut doc, body, Tag::Div, "t");
	let d = el(&mut doc, t, Tag::Div, "d");
	doc.add_class(s, "s");
	assert_eq!(px(&style(&mut doc, d), Property::MarginTop), 2.0);
	doc.remove_class(s, "s");
	assert_eq!(px(&style(&mut doc, d), Property::MarginTop), 0.0);
}

#[test]
fn an_ancestor_change_updates_a_subjects_pseudo_elements() {
	let mut doc = doc_with(".a .h::before{content:\"x\"}");
	let body = doc.body();
	let p = el(&mut doc, body, Tag::Div, "");
	let h = el(&mut doc, p, Tag::Div, "h");
	fillers(&mut doc, p, 3);
	restyle(&mut doc);
	assert!(generated(&doc, h, PseudoElement::Before).is_none());
	let restyled = restyled_by(&mut doc, |doc| doc.add_class(p, "a"));
	assert_eq!(restyled, [p, h]);
	let before = generated(&doc, h, PseudoElement::Before).expect("a ::before box");
	assert_eq!(first_text(&doc, before).as_deref(), Some("x"));
	doc.remove_class(p, "a");
	restyle(&mut doc);
	assert!(generated(&doc, h, PseudoElement::Before).is_none());
}

#[test]
fn changes_no_selector_can_see_restyle_nothing() {
	let mut doc = doc_with(".on{opacity:.5} .row:focus-within .ico{opacity:.5}");
	let body = doc.body();
	let row = el(&mut doc, body, Tag::Div, "row");
	let ico = el(&mut doc, row, Tag::Div, "ico");
	let input = el(&mut doc, row, Tag::Input, "");
	let other = el(&mut doc, body, Tag::Div, "");
	let restyled = restyled_by(&mut doc, |doc| {
		let generation = doc.generation();
		doc.add_class(other, "untested");
		assert_ne!(doc.generation(), generation, "the tree still reports a change");
	});
	assert!(restyled.is_empty(), "{restyled:?}");
	assert_eq!(restyled_by(&mut doc, |doc| doc.add_class(other, "on")), [other]);
	// Focusing the input flips `:focus` on it and `:focus-within` on its
	// ancestors: only the `.row` is tested for either.
	let restyled = restyled_by(&mut doc, |doc| doc.focus(input));
	assert_eq!(restyled, [row, ico]);
	assert_eq!(style(&mut doc, ico).number(Property::Opacity), Some(0.5));
}

#[test]
fn an_inherited_change_skips_children_that_set_the_value_themselves() {
	let mut doc = doc_with(
		".p{color:rgb(1,0,0)} .p.on{color:rgb(2,0,0);width:10px}
		 .own{color:rgb(9,0,0);border-top-style:solid} .inh{color:inherit} .cur{color:currentcolor}
		 .un{color:rgb(9,0,0);color:unset} .wi{color:rgb(9,0,0);width:inherit}
		 .var{--c:rgb(9,0,0);color:var(--c)} .vcur{--k:currentcolor;color:var(--k)} \
		 .vbad{color:var(--none)}
		 .big{font-size:20px} .em{color:rgb(9,0,0);font-size:2em}",
	);
	let body = doc.body();
	let p = el(&mut doc, body, Tag::Div, "p");
	let own = el(&mut doc, p, Tag::Div, "own");
	let own_kid = el(&mut doc, own, Tag::Div, "");
	let plain = el(&mut doc, p, Tag::Div, "");
	let plain_kid = el(&mut doc, plain, Tag::Div, "");
	let inh = el(&mut doc, p, Tag::Div, "inh");
	let cur = el(&mut doc, p, Tag::Div, "cur");
	let un = el(&mut doc, p, Tag::Div, "un");
	let var = el(&mut doc, p, Tag::Div, "var");
	let vcur = el(&mut doc, p, Tag::Div, "vcur");
	let vbad = el(&mut doc, p, Tag::Div, "vbad");
	let wi = el(&mut doc, p, Tag::Div, "wi");
	let inline = el(&mut doc, p, Tag::Div, "");
	doc.set_style(inline, "color: rgb(8,0,0)");
	let em = el(&mut doc, p, Tag::Div, "em");
	let color = |doc: &mut Document, n: NodeId| rgba(style(doc, n).color(Property::Color))[0];

	let restyled = restyled_by(&mut doc, |doc| doc.add_class(p, "on"));
	assert_eq!(
		restyled,
		[p, inh, cur, un, vcur, vbad, wi],
		"not own, var, inline or em; plain children copy the color over"
	);
	for (n, want) in [(own, 9), (own_kid, 9), (plain, 2), (plain_kid, 2), (inh, 2), (cur, 2)] {
		assert_eq!(color(&mut doc, n), want);
	}
	for (n, want) in [(un, 2), (var, 9), (vcur, 2), (vbad, 2), (wi, 9), (inline, 8), (em, 9)] {
		assert_eq!(color(&mut doc, n), want);
	}
	assert_eq!(
		rgba(style(&mut doc, own).color(Property::BorderTopColor))[0],
		9,
		"`currentcolor` in another property reads the element's own color"
	);
	assert_eq!(px(&style(&mut doc, wi), Property::Width), 10.0);

	// A skipped child is still walked through for its own dirty descendants.
	let restyled = restyled_by(&mut doc, |doc| {
		doc.remove_class(p, "on");
		doc.add_class(own_kid, "inh");
	});
	assert!(restyled.contains(&own_kid) && !restyled.contains(&own), "{restyled:?}");
	assert_eq!(color(&mut doc, own_kid), 9);
	assert_eq!(color(&mut doc, plain_kid), 1);
	assert_eq!(style(&mut doc, wi).get(Property::Width), &Value::Keyword(Keyword::Auto));

	// A font-size change reaches every child: `em` reads the parent's.
	let restyled = restyled_by(&mut doc, |doc| doc.add_class(p, "big"));
	assert!(restyled.contains(&own) && restyled.contains(&em), "{restyled:?}");
	assert_eq!(px(&style(&mut doc, em), Property::FontSize), 40.0);
}

#[test]
fn an_independent_inherited_change_reaches_children_without_a_cascade() {
	let mut doc = doc_with(
		".p.glance{pointer-events:none;cursor:grab} .btn{cursor:pointer} \
		 .inh{pointer-events:inherit}
		 .hid{visibility:hidden} .p.ink{width:10px;color:rgb(1,2,3);cursor:move} .all{all:unset}",
	);
	let body = doc.body();
	let p = el(&mut doc, body, Tag::Div, "p");
	let plain = el(&mut doc, p, Tag::Div, "");
	let deep = el(&mut doc, plain, Tag::Span, "");
	let btn = el(&mut doc, p, Tag::Div, "btn");
	let btn_kid = el(&mut doc, btn, Tag::Span, "");
	let inh = el(&mut doc, p, Tag::Div, "inh");
	let hid = el(&mut doc, p, Tag::Div, "hid");
	let hid_kid = el(&mut doc, hid, Tag::Span, "");
	let all = el(&mut doc, p, Tag::Div, "all");
	let kw = |doc: &mut Document, n: NodeId, prop: Property| style(doc, n).keyword(prop);

	let restyled = restyled_by(&mut doc, |doc| doc.add_class(p, "glance"));
	// `.btn` keeps its own cursor and takes `pointer-events` over.
	assert_eq!(restyled, [p, inh, all], "the rest take the values over");
	for n in [plain, deep, btn, btn_kid, inh, all] {
		assert_eq!(kw(&mut doc, n, Property::PointerEvents), Some(Keyword::None), "{n:?}");
	}
	assert_eq!(kw(&mut doc, deep, Property::Cursor), Some(Keyword::Grab));
	assert_eq!(kw(&mut doc, btn_kid, Property::Cursor), Some(Keyword::Pointer), "its own wins");
	assert_eq!(kw(&mut doc, hid_kid, Property::Visibility), Some(Keyword::Hidden));

	doc.remove_class(p, "glance");
	assert_eq!(kw(&mut doc, deep, Property::PointerEvents), Some(Keyword::Auto));
	assert_eq!(kw(&mut doc, deep, Property::Cursor), Some(Keyword::Auto));
	assert_eq!(kw(&mut doc, btn_kid, Property::PointerEvents), Some(Keyword::Auto));

	// `color` is copied too (`currentcolor` stays a keyword elsewhere); a
	// reset value (`width`) does not reach children that do not declare it.
	let restyled = restyled_by(&mut doc, |doc| doc.add_class(p, "ink"));
	assert!(!restyled.contains(&deep), "{restyled:?}");
	assert_eq!(kw(&mut doc, deep, Property::Cursor), Some(Keyword::Move));
	assert_eq!(rgba(style(&mut doc, deep).color(Property::Color))[..3], [1, 2, 3]);
}

#[test]
fn a_scheme_flip_cascades_only_the_elements_that_pick_light_dark() {
	let mut doc = doc_with(
		":root{color-scheme:light;--paint:light-dark(#010101,#fefefe);--gap:3px;color:var(--paint)}
		 [data-theme=dark]{color-scheme:dark}
		 .card{padding:var(--gap);background:light-dark(#0a0a0a,#f0f0f0)}
		 .tok{border-top:1px solid var(--paint)}
		 .cur{color:currentcolor}",
	);
	let body = doc.body();
	let plain = el(&mut doc, body, Tag::Div, "");
	let span = el(&mut doc, plain, Tag::Span, "");
	let card = el(&mut doc, plain, Tag::Div, "card");
	let tok = el(&mut doc, card, Tag::Div, "tok");
	let under = el(&mut doc, tok, Tag::Span, "");
	let cur = el(&mut doc, card, Tag::Div, "cur");

	let root = doc.root();
	let restyled = restyled_by(&mut doc, |doc| doc.set_attr(root, "data-theme", "dark"));
	assert!(restyled.contains(&card) && restyled.contains(&tok), "{restyled:?}");
	for n in [body, plain, span, under] {
		assert!(!restyled.contains(&n), "{n:?} takes the scheme and color over: {restyled:?}");
	}
	assert!(restyled.contains(&cur), "`color: currentcolor` reads the parent's");
	for n in [body, span, under, cur] {
		let s = style(&mut doc, n);
		assert_eq!(s.scheme(), Scheme::Dark, "{n:?}");
		assert_eq!(rgba(s.color(Property::Color))[..3], [0xfe, 0xfe, 0xfe], "{n:?}");
	}
	assert_eq!(rgba(style(&mut doc, card).color(Property::BackgroundColor))[..3], [0xf0; 3]);
	assert_eq!(rgba(style(&mut doc, tok).color(Property::BorderTopColor))[..3], [0xfe; 3]);

	doc.set_attr(root, "data-theme", "light");
	assert_eq!(style(&mut doc, under).scheme(), Scheme::Light);
	assert_eq!(rgba(style(&mut doc, under).color(Property::Color))[..3], [1, 1, 1]);
	assert_eq!(rgba(style(&mut doc, tok).color(Property::BorderTopColor))[..3], [1, 1, 1]);
}

#[test]
fn deep_trees_restyle_in_constant_stack() {
	// Recursing per level, the walk overflowed a stack this size a hundred
	// levels down (Windows gives the UI thread 1 MiB by default).
	stencil_thread::Builder::new("deep-restyle", stencil_thread::Qos::User)
		.stack_size(256 * 1024)
		.spawn(|| {
			let mut doc = doc_with(".x{color:rgb(9,0,0)} body.big{font-size:20px}");
			let mut leaf = doc.body();
			for _ in 0..20_000 {
				leaf = el(&mut doc, leaf, Tag::Div, "x");
			}
			assert_eq!(rgba(style(&mut doc, leaf).color(Property::Color))[0], 9);
			let body = doc.body();
			doc.add_class(body, "big");
			assert_eq!(px(&style(&mut doc, leaf), Property::FontSize), 20.0, "inherited all the way");
		})
		.expect("spawning the restyle thread")
		.join()
		.expect("restyling 20000 levels");
}

#[test]
fn empty_tests_only_watch_their_alternatives_and_direct_parents() {
	let mut doc = doc_with(":is(.meta,.end):empty,.card > :not(:empty){margin-left:7px}");
	let body = doc.body();
	let cell = el(&mut doc, body, Tag::Div, "");
	let text = doc.append_text(cell, "cached");
	let meta = el(&mut doc, body, Tag::Div, "end");
	let card = el(&mut doc, body, Tag::Div, "card");
	let child = el(&mut doc, card, Tag::Span, "");
	assert!(restyled_by(&mut doc, |doc| doc.set_text(text, "")).is_empty());
	for value in ["full", ""] {
		doc.set_text(meta, value);
		doc.set_text(child, value);
		assert_eq!(
			px(&style(&mut doc, meta), Property::MarginLeft),
			if value.is_empty() { 7.0 } else { 0.0 }
		);
		assert_eq!(
			px(&style(&mut doc, child), Property::MarginLeft),
			if value.is_empty() { 0.0 } else { 7.0 }
		);
	}
}

#[test]
fn empty_follows_the_text_filling_and_emptying() {
	let mut doc = doc_with(".f{display:block} .f:empty{display:none}");
	let body = doc.body();
	let f = el(&mut doc, body, Tag::Span, "f");
	let shown = |doc: &mut Document| !style(doc, f).is(Property::Display, Keyword::None);
	assert!(!shown(&mut doc));
	doc.set_text(f, "Ln 1, Col 1");
	assert!(shown(&mut doc), "a text child fills it");
	doc.set_text(f, "Ln 212, Col 9");
	assert!(shown(&mut doc));
	doc.set_text(f, "");
	assert!(!shown(&mut doc), "its text emptied");
	doc.set_text(f, "Ln 3, Col 1");
	assert!(shown(&mut doc), "its text filled again");
	doc.set_text(f, "");
	assert!(!shown(&mut doc), "its content cleared");
	let child = el(&mut doc, f, Tag::Span, "");
	assert!(shown(&mut doc), "an element child fills it");
	doc.remove(child);
	assert!(!shown(&mut doc), "its element child removed");
}

#[test]
fn zoom_compounds_and_rescales_what_children_inherit() {
	let mut doc = doc_with(
		".z{zoom:2;font-size:10px;letter-spacing:1px;padding-top:3px}
		 .in{zoom:150%;padding-top:4px;margin-top:1em;width:calc(100% - 2px)}
		 .plain{padding-top:4px}",
	);
	let body = doc.body();
	let z = el(&mut doc, body, Tag::Div, "z");
	let inner = el(&mut doc, z, Tag::Div, "in");
	let plain = el(&mut doc, z, Tag::Div, "plain");
	let s = style(&mut doc, z);
	assert_eq!((s.zoom(), s.font_size(), px(&s, Property::PaddingTop)), (2.0, 20.0, 6.0));
	let s = style(&mut doc, inner);
	assert_eq!(s.zoom(), 3.0, "zoom multiplies the parent's");
	assert_eq!(s.font_size(), 30.0, "the inherited font size follows the new zoom");
	assert_eq!(px(&s, Property::LetterSpacing), 3.0);
	assert_eq!(px(&s, Property::PaddingTop), 12.0);
	assert_eq!(px(&s, Property::MarginTop), 30.0, "em reads the zoomed font size");
	assert_eq!(s.px(Property::Width, 100.0), 94.0, "percentages stay, px inside calc zoom");
	let s = style(&mut doc, plain);
	assert_eq!((s.zoom(), s.font_size(), px(&s, Property::PaddingTop)), (2.0, 20.0, 8.0));
}

#[test]
fn zoom_scales_transform_lengths_but_not_percentages() {
	let mut doc = doc_with(
		".pair{zoom:2;transform:translate(4px, 6px) scale(2)}
		 .mixed{zoom:2;font-size:10px;transform:translate(calc(20% - 4px), 1em)}",
	);
	let body = doc.body();
	for (class, expected) in [("pair", (8.0, 12.0)), ("mixed", (12.0, 20.0))] {
		let node = el(&mut doc, body, Tag::Div, class);
		let s = style(&mut doc, node);
		let Value::Transforms(list) = s.get(Property::Transform) else {
			panic!("missing transform for {class}");
		};
		let m = crate::css::transform_matrix(list, &s.length_context(0.0), 100.0, 50.0);
		assert_eq!((m.w_axis.x, m.w_axis.y), expected, "{class}");
	}
}

#[test]
fn changing_a_zoom_restyles_children_that_declare_their_lengths() {
	let mut doc = doc_with(".c{font-size:10px;line-height:14px}");
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "");
	let child = el(&mut doc, host, Tag::Div, "c");
	assert_eq!(style(&mut doc, child).font_size(), 10.0);
	doc.set_style(host, "zoom:1.5");
	let s = style(&mut doc, child);
	assert_eq!((s.font_size(), px(&s, Property::LineHeight)), (15.0, 21.0));
	doc.set_style(host, "");
	assert_eq!(style(&mut doc, child).font_size(), 10.0);
}

#[test]
fn typed_inline_writes_compute_with_their_units() {
	let mut doc = doc_with("");
	let body = doc.body();
	let n = el(&mut doc, body, Tag::Div, "");
	doc.style(n)
		.set(Property::Top, 12.0)
		.set(Property::Width, Length::Percent(50.0))
		.set(Property::LineHeight, 1.5)
		.set(Property::ZIndex, 3)
		.var("--w", Length::Px(224.0))
		.var("--d", 3)
		.var("--name", " a b ");
	let s = style(&mut doc, n);
	assert_eq!(px(&s, Property::Top), 12.0);
	assert_eq!(s.get(Property::Width), &Value::Length(Length::Percent(50.0)));
	assert_eq!(s.get(Property::LineHeight), &Value::Number(1.5), "unitless stays a number");
	assert_eq!(s.get(Property::ZIndex), &Value::Integer(3));
	assert_eq!(
		(s.var("--w"), s.var("--d"), s.var("--name")),
		(Some("224px"), Some("3"), Some("a b"))
	);
	doc.style(n).var("--w", Length::Px(9.6));
	assert_eq!(style(&mut doc, n).var("--w"), Some("9.6px"), "rewritten in place");
}

#[test]
fn typed_inline_writes_reject_non_finite_numbers_and_lengths() {
	let mut doc = doc_with("");
	let body = doc.body();
	let n = el(&mut doc, body, Tag::Div, "");
	doc.style(n)
		.set(Property::Top, 12.0)
		.set(Property::LineHeight, 1.5)
		.var("--w", Length::Px(4.0));
	doc.style(n)
		.set(Property::Top, f32::NAN)
		.set(Property::Width, Length::Px(f32::INFINITY))
		.set(Property::LineHeight, f32::NEG_INFINITY)
		.var("--w", Length::Px(f32::NAN))
		.var("--d", f32::INFINITY);
	let s = style(&mut doc, n);
	assert_eq!(px(&s, Property::Top), 12.0, "a rejected value leaves the slot as it was");
	assert_eq!(s.get(Property::LineHeight), &Value::Number(1.5));
	assert!(
		doc.node(n)
			.inline
			.as_ref()
			.is_some_and(|i| !i.slotted().any(|p| p == Property::Width)),
		"an infinite width is never held"
	);
	assert_eq!((s.var("--w"), s.var("--d")), (Some("4px"), None));
	doc.style(n)
		.set(Property::Top, 0.0)
		.set(Property::LineHeight, f32::MAX);
	let s = style(&mut doc, n);
	assert_eq!(px(&s, Property::Top), 0.0, "zero is finite");
	assert_eq!(s.get(Property::LineHeight), &Value::Number(f32::MAX));
}

#[test]
fn the_later_inline_declaration_wins() {
	let mut doc = doc_with("");
	let body = doc.body();
	let n = el(&mut doc, body, Tag::Div, "");
	doc.style(n)
		.set(Property::Top, 3.0)
		.text(Property::Inset, "0");
	assert_eq!(px(&style(&mut doc, n), Property::Top), 0.0, "a shorthand replaces the slot");

	doc.set_style(n, "");
	doc.style(n)
		.var("--x", "5px")
		.text(Property::Inset, "var(--x)")
		.set(Property::Top, 3.0);
	let s = style(&mut doc, n);
	assert_eq!(
		(px(&s, Property::Top), px(&s, Property::Left)),
		(3.0, 5.0),
		"a typed longhand beats earlier shorthand text"
	);

	doc.set_style(n, "top: 7px !important");
	doc.style(n).set(Property::Top, 3.0);
	assert_eq!(px(&style(&mut doc, n), Property::Top), 7.0, "`!important` outranks a typed value");
	doc.style(n).clear(Property::Top);
	assert!(doc.node(n).inline.is_none(), "clearing removes the important text too");
}

#[test]
fn clearing_the_last_inline_declaration_drops_the_style() {
	let mut doc = doc_with("");
	let body = doc.body();
	let n = el(&mut doc, body, Tag::Div, "");
	doc.style(n).set(Property::Top, 1.0).clear(Property::Top);
	assert!(doc.node(n).inline.is_none());
	doc.style(n)
		.text(Property::Inset, "var(--x)")
		.set(Property::Left, 2.0)
		.clear(Property::Inset);
	assert!(doc.node(n).inline.is_none(), "a shorthand clears its text and its longhands' slots");
	doc.style(n).var("--x", 1).clear_var("--x");
	assert!(doc.node(n).inline.is_none());
}

#[test]
fn unchanged_inline_writes_restyle_nothing() {
	let mut doc = doc_with("");
	let body = doc.body();
	let n = el(&mut doc, body, Tag::Div, "");
	let writes = |doc: &mut Document, top: f32| {
		doc.style(n)
			.set(Property::Top, top)
			.var("--x", Length::Px(top));
	};
	writes(&mut doc, 4.0);
	restyle(&mut doc);
	writes(&mut doc, 4.0);
	assert!(!doc.node(n).dirty.intersects(Dirty::STYLE | Dirty::CASCADE), "same values");
	writes(&mut doc, 5.0);
	let dirty = doc.node(n).dirty;
	assert!(
		dirty.contains(Dirty::CASCADE) && !dirty.contains(Dirty::STYLE),
		"changed values re-cascade without re-matching: {dirty:?}"
	);
	assert_eq!(px(&style(&mut doc, n), Property::Top), 5.0);
}

/// Typed `opacity` and `transform` writes replacing typed values patch the
/// base style without a cascade ([`super::cascade::patch_inline`]): they
/// compute what a cascade of the same declarations does, under a zoom, a
/// winning `!important` rule, and after an `em` transform.
#[test]
fn composite_inline_writes_compute_as_the_cascade_does() {
	use crate::css::Transform;
	let css =
		".z{zoom:2;font-size:10px} .imp{opacity:.25 !important;transform:rotate(1deg) !important}";
	let pose = |doc: &mut Document, n: NodeId, k: f32| {
		doc.style(n)
			.set(Property::Transform, Transform::translate(3.5 * k, 1.0))
			.set(Property::Opacity, 0.1 * k);
	};
	let page = |doc: &mut Document| {
		let body = doc.body();
		let z = el(doc, body, Tag::Div, "z");
		["", "imp", ""].map(|classes| el(doc, z, Tag::Div, classes))
	};
	let mut doc = doc_with(css);
	let nodes = page(&mut doc);
	doc.style(nodes[2])
		.text(Property::Transform, "translateX(1em)");
	for k in 1..4 {
		for n in nodes {
			pose(&mut doc, n, k as f32);
		}
		restyle(&mut doc);
	}
	let mut fresh = doc_with(css);
	let expected = page(&mut fresh);
	for n in expected {
		pose(&mut fresh, n, 3.0);
	}
	for (n, e) in nodes.into_iter().zip(expected) {
		assert_eq!(*style(&mut doc, n), *style(&mut fresh, e));
	}
	let Value::Transforms(list) = style(&mut doc, nodes[0]).get(Property::Transform).clone() else {
		panic!("a transform list");
	};
	assert_eq!(list, Transform::translate(21.0, 2.0), "px times the zoom");
}

/// Inheriting a reset longhand and keeping a CSSOM snapshot both see
/// the same results with a composite patch as with a full cascade.
#[test]
fn composite_patches_preserve_snapshots_and_explicit_inheritance() {
	use crate::css::Transform;
	let mut doc = doc_with(".child { opacity: inherit; transform: inherit }");
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "");
	let child = el(&mut doc, host, Tag::Span, "child");
	doc.append_text(host, "first");
	doc.append_text(host, "second");
	doc.style(host)
		.set(Property::Opacity, 1.0)
		.set(Property::Transform, Transform::translate(2.0, 3.0));
	let first = style(&mut doc, host);
	doc.style(host).set(Property::Opacity, 0.5);
	let second = style(&mut doc, child);
	assert_eq!(second.number(Property::Opacity), Some(0.5));
	assert_eq!(first.number(Property::Opacity), Some(1.0));
	doc.style(host)
		.set(Property::Transform, Transform::translate(8.0, 9.0))
		.set(Property::Opacity, 1.0);
	let last = style(&mut doc, host);
	for &node in doc.children(host) {
		let current = &doc.node(node).style.computed;
		assert_eq!(current.number(Property::Opacity), Some(1.0));
		assert_eq!(current.get(Property::Transform), last.get(Property::Transform));
	}
	assert_ne!(first.get(Property::Transform), last.get(Property::Transform));
	assert_eq!(first.get(Property::Transform), second.get(Property::Transform));
	assert_eq!(second.number(Property::Opacity), Some(0.5));
}

/// A patch stands only for the writes it was made of: after the element's
/// patched restyle, a parent's changed variable its declarations read
/// cascades it again.
#[test]
fn an_old_inline_patch_does_not_stand_in_for_a_later_cascade() {
	let mut doc = doc_with(".c{width:var(--w)}");
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "");
	let child = el(&mut doc, host, Tag::Div, "c");
	doc.style(host).var("--w", Length::Px(10.0));
	doc.style(child).set(Property::Opacity, 0.5);
	restyle(&mut doc);
	doc.style(child).set(Property::Opacity, 0.25);
	restyle(&mut doc);
	doc.style(host).var("--w", Length::Px(20.0));
	let s = style(&mut doc, child);
	assert_eq!((px(&s, Property::Width), s.get(Property::Opacity)), (20.0, &Value::Number(0.25)));
}

#[test]
fn inline_slots_spare_and_recascade_like_text() {
	// A slotted inherited longhand the element declares keeps its value when
	// the parent's changes; an undeclared one follows it.
	let mut doc = doc_with(".big{font-size:30px}");
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "");
	let own = el(&mut doc, host, Tag::Div, "");
	let plain = el(&mut doc, host, Tag::Div, "");
	doc.style(own).set(Property::FontSize, 12.0);
	restyle(&mut doc);
	doc.add_class(host, "big");
	assert_eq!(style(&mut doc, own).font_size(), 12.0);
	assert_eq!(style(&mut doc, plain).font_size(), 30.0);
	doc.style(own).clear(Property::FontSize);
	assert_eq!(style(&mut doc, own).font_size(), 30.0);
}

/// Revealed deferred styles and layout must agree with an eager document,
/// including generated children and inherited text styles.
fn assert_same_subtree(a: &Document, an: NodeId, b: &Document, bn: NodeId) {
	let (a_node, b_node) = (a.node(an), b.node(bn));
	assert_eq!(a_node.style.computed, b_node.style.computed);
	assert_eq!(a_node.pseudo, b_node.pseudo);
	assert_eq!(a.box_size(an), b.box_size(bn));
	assert_eq!(a_node.layout.has_box, b_node.layout.has_box);
	assert_eq!(a.children(an).len(), b.children(bn).len());
	for (&ac, &bc) in a.children(an).iter().zip(b.children(bn)) {
		assert_same_subtree(a, ac, b, bc);
	}
}

#[test]
fn deferred_warm_hide_show_keeps_clean_descendants_warm() {
	let mut doc = doc_with(
		".pane{display:flex}.pane.off{display:none}.changed{padding-left:7px}
		 .animated{animation:fade 1ms linear both}
		 @keyframes fade{from{opacity:0}to{opacity:1}}",
	);
	let body = doc.body();
	let pane = el(&mut doc, body, Tag::Div, "pane");
	let branch = el(&mut doc, pane, Tag::Div, "");
	let leaves: Vec<_> = (0..128)
		.map(|_| el(&mut doc, branch, Tag::Div, ""))
		.collect();
	let animated = el(&mut doc, branch, Tag::Div, "animated");
	doc.set_retention(pane, DEFERRED);
	restyle(&mut doc);
	doc.now = 2.0;
	crate::anim::tick(&mut doc);
	restyle(&mut doc);

	for _ in 0..3 {
		doc.work_trace = Some(crate::WorkTrace::default());
		doc.add_class(pane, "off");
		restyle(&mut doc);
		assert!(!doc.node(pane).style.cache.deferred_full);
		doc.remove_class(pane, "off");
		restyle(&mut doc);
		let trace = doc.work_trace.take().expect("trace");
		assert!(leaves.iter().all(|n| !trace.restyled.contains(n)));
		assert!(!trace.restyled.contains(&branch));
		assert!(!trace.restyled.contains(&animated), "a settled effect needs no replay");
		assert!(!doc.node(animated).anim.is_empty(), "the settled CSS effect stays attached");
		doc.now += 2.0;
		crate::anim::tick(&mut doc);
		restyle(&mut doc);
	}

	// Dirty descendants retain their sparse ancestor path across multiple
	// hidden passes, without promoting unrelated siblings into a full replay.
	doc.add_class(pane, "off");
	restyle(&mut doc);
	doc.add_class(leaves[3], "changed");
	restyle(&mut doc);
	doc.add_class(leaves[7], "changed");
	restyle(&mut doc);
	doc.work_trace = Some(crate::WorkTrace::default());
	doc.remove_class(pane, "off");
	restyle(&mut doc);
	let trace = doc.work_trace.take().expect("trace");
	assert!(trace.restyled.contains(&leaves[3]) && trace.restyled.contains(&leaves[7]));
	assert!(
		leaves
			.iter()
			.enumerate()
			.all(|(i, n)| i == 3 || i == 7 || !trace.restyled.contains(n))
	);
	assert_eq!(px(&doc.node(leaves[3]).style.computed, Property::PaddingLeft), 7.0);
	assert_eq!(px(&doc.node(leaves[7]).style.computed, Property::PaddingLeft), 7.0);
}

#[test]
fn deferred_hide_under_a_hover_change_re_matches_only_its_subjects_on_show() {
	const CSS: &str = ".pane{display:block}.pane.off{display:none}
		.pane:hover .btn{opacity:.5}.pane:hover>.head{margin-left:1px}
		.stage:hover .btn{margin-top:2px}";
	let fixture = |policy| {
		let mut doc = doc_with(CSS);
		let body = doc.body();
		let stage = el(&mut doc, body, Tag::Div, "stage");
		let pane = el(&mut doc, stage, Tag::Div, "pane");
		let head = el(&mut doc, pane, Tag::Div, "head");
		let btn = el(&mut doc, head, Tag::Div, "btn");
		fillers(&mut doc, pane, 40);
		doc.set_retention(pane, policy);
		for n in [stage, pane] {
			doc.node_mut(n).element_state.set(ElementState::HOVER, true);
			doc.mark_style(n);
		}
		doc.update(doc.now);
		(doc, [stage, pane, head, btn])
	};
	let (mut eager, e) = fixture(EAGER);
	let (mut deferred, d) = fixture(DEFERRED);
	assert_eq!(deferred.node(d[3]).style.computed.number(Property::Opacity), Some(0.5));
	// A tab switch under the pointer: the pane hides as it loses `:hover`,
	// then its ancestor loses it while it is hidden.
	for (doc, [stage, pane, ..]) in [(&mut eager, e), (&mut deferred, d)] {
		doc.add_class(pane, "off");
		doc.node_mut(pane)
			.element_state
			.set(ElementState::HOVER, false);
		doc.mark_style(pane);
		doc.update(doc.now);
		doc.node_mut(stage)
			.element_state
			.set(ElementState::HOVER, false);
		doc.mark_style(stage);
		doc.update(doc.now);
	}
	assert!(!deferred.node(d[1]).style.cache.deferred_full);

	deferred.work_trace = Some(crate::WorkTrace::default());
	for (doc, [_, pane, ..]) in [(&mut eager, e), (&mut deferred, d)] {
		doc.remove_class(pane, "off");
		doc.update(doc.now);
	}
	let trace = deferred.work_trace.take().expect("trace");
	assert_eq!(trace.restyled, [d[1], d[2], d[3]], "the pane and what its subjects reach");
	assert_same_subtree(&eager, e[0], &deferred, d[0]);
	let btn = &deferred.node(d[3]).style.computed;
	assert_eq!(btn.number(Property::Opacity), Some(1.0));
	assert_eq!(px(btn, Property::MarginTop), 0.0, "the ancestor's change while hidden");
	assert_eq!(px(&deferred.node(d[2]).style.computed, Property::MarginLeft), 0.0);
}

#[test]
fn an_inherited_change_while_hidden_reaches_the_subtree_on_show_without_restyling_it() {
	let mut doc =
		doc_with(".pane{display:block}.pane.off{display:none}.pane.still{pointer-events:none}");
	let body = doc.body();
	let pane = el(&mut doc, body, Tag::Div, "pane still");
	let leaf = el(&mut doc, pane, Tag::Div, "");
	let deep = el(&mut doc, leaf, Tag::Span, "");
	fillers(&mut doc, pane, 20);
	doc.set_retention(pane, DEFERRED);
	restyle(&mut doc);
	let events = |doc: &Document, n| doc.node(n).style.computed.keyword(Property::PointerEvents);
	assert_eq!(events(&doc, deep), Some(Keyword::None));
	// Hidden as the inherited value changes, then shown: one change to replay.
	doc.add_class(pane, "off");
	doc.remove_class(pane, "still");
	restyle(&mut doc);
	assert!(!doc.node(pane).style.cache.deferred_full);
	doc.work_trace = Some(crate::WorkTrace::default());
	doc.remove_class(pane, "off");
	restyle(&mut doc);
	let trace = doc.work_trace.take().expect("trace");
	assert_eq!(trace.restyled, [pane], "the subtree takes the value over");
	assert_eq!(events(&doc, leaf), Some(Keyword::Auto));
	assert_eq!(events(&doc, deep), Some(Keyword::Auto));
}

#[test]
fn a_retimed_subtree_times_like_an_important_rule_restyling_nothing() {
	const CSS: &str = ".pane{display:block}.pane.off{display:none}
		.fade{animation:fade 1s linear both}.spin{animation:fade 300ms linear 50ms infinite}
		@keyframes fade{from{opacity:0}to{opacity:1}}";
	let fixture = |still: &str| {
		let mut doc = doc_with(&format!("{CSS}{still}"));
		let body = doc.body();
		let pane = el(&mut doc, body, Tag::Div, "pane");
		let fade = el(&mut doc, pane, Tag::Div, "fade");
		let spin = el(&mut doc, fade, Tag::Div, "spin");
		fillers(&mut doc, pane, 20);
		doc.set_retention(pane, DEFERRED);
		restyle(&mut doc);
		(doc, [pane, fade, spin])
	};
	let (mut rule, r) = fixture(".pane.still *{animation-delay:-60s !important}");
	let (mut engine, e) = fixture("");
	let opacity = |doc: &Document, n: NodeId| doc.node(n).style.computed.number(Property::Opacity);
	// Runs `step` on both documents (told whether it is the engine's),
	// compares the animated values and returns what the engine's restyle
	// restyled and its fade's opacity.
	let mut run = |step: &dyn Fn(&mut Document, NodeId, bool)| {
		engine.work_trace = Some(crate::WorkTrace::default());
		for (doc, pane, retimes) in [(&mut rule, r[0], false), (&mut engine, e[0], true)] {
			step(doc, pane, retimes);
			crate::anim::tick(doc);
			restyle(doc);
		}
		for (&a, &b) in r[1..].iter().zip(&e[1..]) {
			assert_eq!(opacity(&rule, a), opacity(&engine, b));
		}
		(engine.work_trace.take().expect("trace").restyled, opacity(&engine, e[1]))
	};
	run(&|doc, _, _| doc.now = 100.0);
	let (restyled, fade) = run(&|doc, pane, retimes| {
		if retimes {
			doc.retime_subtree(pane, Some(-60_000.0));
		} else {
			doc.add_class(pane, "still");
		}
	});
	assert!(restyled.is_empty(), "nothing restyles: {restyled:?}");
	assert_eq!(fade, Some(1.0), "arrived");
	// Hidden as the still ends, shown again while the fade would still run.
	run(&|doc, pane, retimes| {
		if retimes {
			doc.retime_subtree(pane, None);
		} else {
			doc.remove_class(pane, "still");
		}
		doc.add_class(pane, "off");
	});
	let (restyled, fade) = run(&|doc, pane, _| {
		doc.now = 400.0;
		doc.remove_class(pane, "off");
	});
	assert_eq!(restyled, [e[0]], "the reveal retimes without restyling");
	assert!(fade.is_some_and(|o| o > 0.0 && o < 1.0), "running again: {fade:?}");
}

#[test]
fn reading_two_labels_during_sibling_changes_leaves_clean_rows_alone() {
	let mut doc = doc_with(".flag + .aside{opacity:.5}.busy{opacity:.8}.busy .hot{opacity:.25}");
	let body = doc.body();
	let before = el(&mut doc, body, Tag::Div, "");
	let panel = el(&mut doc, body, Tag::Div, "");
	let first = el(&mut doc, panel, Tag::Span, "");
	let second = el(&mut doc, panel, Tag::Span, "");
	let hot = el(&mut doc, panel, Tag::Div, "hot");
	fillers(&mut doc, panel, 128);
	let restyled = restyled_by(&mut doc, |doc| {
		doc.add_class(before, "flag");
		doc.add_class(panel, "busy");
		doc.resolve_pending_styles(first);
		doc.resolve_pending_styles(second);
		assert_eq!(doc.node(panel).style.computed.number(Property::Opacity), Some(0.8));
	});
	// The ancestor's actual class change must still reach its selector's
	// subject, not every row below the panel.
	assert_eq!(doc.node(hot).style.computed.number(Property::Opacity), Some(0.25));
	let unrelated = restyled
		.iter()
		.filter(|&&id| ![before, panel, first, second, hot].contains(&id))
		.count();
	assert_eq!(unrelated, 0, "reading a label rematched {unrelated} unrelated elements");
}

#[test]
fn demand_path_reads_live_selectors_and_inheritance_without_draining_siblings() {
	let mut doc = doc_with(
		".on{--size:27px}.panel{font-size:var(--size,13px)}.flag + .panel .leaf{opacity:.5}",
	);
	let body = doc.body();
	let before = el(&mut doc, body, Tag::Div, "");
	let panel = el(&mut doc, body, Tag::Div, "panel");
	let leaf = el(&mut doc, panel, Tag::Span, "leaf");
	let sibling = el(&mut doc, panel, Tag::Span, "leaf");
	restyle(&mut doc);

	doc.add_class(before, "flag");
	doc.add_class(body, "on");
	doc.resolve_pending_styles(leaf);
	let current = &doc.node(leaf).style.computed;
	assert_eq!(current.font_size(), 27.0);
	assert_eq!(current.number(Property::Opacity), Some(0.5));
	assert_eq!(doc.node(sibling).style.computed.font_size(), 13.0);

	// Reverting the adjacent selector before the frame restores even the
	// sampled leaf. The sibling still needs the inherited custom property.
	doc.remove_class(before, "flag");
	restyle(&mut doc);
	for id in [leaf, sibling] {
		let current = &doc.node(id).style.computed;
		assert_eq!(current.font_size(), 27.0);
		assert_eq!(current.number(Property::Opacity), Some(1.0));
	}
}

#[test]
fn deferred_display_demand_and_changed_display_publish_blockification() {
	let mut doc = doc_with(".pane{display:flex}.pane.off{display:none}.pane.block{display:block}");
	let body = doc.body();
	let pane = el(&mut doc, body, Tag::Div, "pane");
	let inline = el(&mut doc, pane, Tag::Span, "");
	doc.set_retention(pane, DEFERRED);
	restyle(&mut doc);
	assert!(
		doc.node(inline)
			.style
			.computed
			.is(Property::Display, Keyword::Block)
	);
	doc.add_class(pane, "off");
	restyle(&mut doc);
	let generation = doc.generation();
	doc.resolve_styles(inline);
	assert_eq!(doc.generation(), generation);
	assert!(
		doc.node(inline)
			.style
			.computed
			.is(Property::Display, Keyword::Inline)
	);
	doc.remove_class(pane, "off");
	restyle(&mut doc);
	assert!(
		doc.node(inline)
			.style
			.computed
			.is(Property::Display, Keyword::Block)
	);

	doc.add_class(pane, "off");
	restyle(&mut doc);
	doc.add_class(pane, "block");
	doc.remove_class(pane, "off");
	restyle(&mut doc);
	assert!(
		doc.node(inline)
			.style
			.computed
			.is(Property::Display, Keyword::Inline)
	);
}

#[test]
fn deferred_hidden_subtrees_replay_all_invalidation_on_show() {
	const CSS: &str = ".pane{display:flex;--gap:3px;font-size:10px}
		.pane.off{display:none}
		.theme .leaf{padding-left:var(--gap)}
		.theme [data-k=x]::before{content:'x';margin-left:2px}
		.row>.leaf:nth-child(even){margin-left:4px}
		.lead+.leaf{padding-right:5px}
		.foreign .leaf{margin-top:7px}
		.leaf{display:block;width:2em;height:10px;min-width:5vw}";
	let fixture = |defer| {
		let mut doc = doc_with(CSS);
		doc.set_viewport(320.0, 240.0, 1.0);
		let body = doc.body();
		let scope = el(&mut doc, body, Tag::Div, "");
		let pane = el(&mut doc, scope, Tag::Div, "pane");
		let row = el(&mut doc, pane, Tag::Div, "row");
		let a = el(&mut doc, row, Tag::Div, "leaf");
		let b = el(&mut doc, row, Tag::Div, "leaf");
		doc.append_text(b, "inherited");
		let foreign = el(&mut doc, pane, Tag::Div, "foreign");
		fillers(&mut doc, pane, 40);
		doc.set_retention(pane, if defer { DEFERRED } else { EAGER });
		doc.update(doc.now);
		(doc, [scope, pane, row, a, b, foreign])
	};
	let (mut eager, e) = fixture(false);
	let (mut deferred, d) = fixture(true);
	for (doc, ids) in [(&mut eager, e), (&mut deferred, d)] {
		doc.add_class(ids[1], "off");
		doc.update(doc.now);
	}
	let old = Rc::clone(&deferred.node(d[4]).style.computed);
	deferred.work_trace = Some(crate::WorkTrace::default());
	for (doc, ids) in [(&mut eager, e), (&mut deferred, d)] {
		doc.add_class(ids[0], "theme");
		doc.set_style(ids[1], "--gap:9px;color:rgb(4,5,6);font-size:20px");
		doc.add_class(ids[3], "lead");
		doc.set_attr(ids[4], "data-k", "x");
		doc.update(doc.now);
	}
	let trace = deferred.work_trace.take().expect("trace");
	assert!(!trace.restyled.contains(&d[3]) && !trace.restyled.contains(&d[4]));
	assert!(Rc::ptr_eq(&old, &deferred.node(d[4]).style.computed));
	assert!(deferred.node(d[1]).style.cache.deferred);
	assert!(!deferred.styles.dirty, "hidden work must not keep requesting style passes");

	// More hidden passes: existing descendant flags must not lose later
	// new nodes, sibling changes, moves, viewport units or sheet replacement.
	for (doc, ids) in [(&mut eager, e), (&mut deferred, d)] {
		let added = el(doc, ids[2], Tag::Div, "leaf");
		doc.append_text(added, "new");
		doc.append(ids[5], ids[4]);
		doc.update(doc.now);
		doc.replace_sheet("test.css", &format!("{CSS}.leaf{{margin-bottom:11px}}"));
		doc.set_viewport(640.0, 480.0, 1.0);
		doc.update(doc.now);
		doc.set_style(ids[4], "height:17px");
		doc.update(doc.now);
		assert!(!doc.styles.dirty);
		doc.remove_class(ids[1], "off");
		doc.update(doc.now);
	}
	assert_same_subtree(&eager, e[0], &deferred, d[0]);
	assert_eq!(px(&deferred.node(d[4]).style.computed, Property::PaddingLeft), 9.0);
	assert_eq!(px(&deferred.node(d[4]).style.computed, Property::Width), 40.0);
	assert!(generated(&deferred, d[4], PseudoElement::Before).is_some());
}

#[test]
fn deferred_reads_resolve_nested_roots_and_resume_deferral() {
	let mut doc = doc_with(".off{display:none}.leaf{width:var(--w);height:10px}");
	doc.set_viewport(300.0, 200.0, 1.0);
	let body = doc.body();
	let outer = el(&mut doc, body, Tag::Div, "off");
	let inner = el(&mut doc, outer, Tag::Div, "off");
	let leaf = el(&mut doc, inner, Tag::Div, "leaf");
	doc.set_style(outer, "--w:10px;zoom:2");
	doc.set_style(inner, "zoom:3");
	doc.set_retention(outer, DEFERRED);
	doc.set_retention(inner, DEFERRED);
	doc.update(doc.now);
	assert!(!doc.node(leaf).style.styled);
	let generation = doc.generation();
	doc.resolve_styles(leaf);
	assert_eq!(doc.generation(), generation, "a demand read is not a DOM change");
	assert_eq!(px(&doc.node(leaf).style.computed, Property::Width), 60.0);
	assert!(!doc.node(outer).style.cache.deferred);
	assert!(!doc.node(inner).style.cache.deferred);

	doc.set_style(outer, "--w:20px;zoom:4");
	doc.update(doc.now);
	assert!(doc.node(outer).style.cache.deferred);
	assert_eq!(px(&doc.node(leaf).style.computed, Property::Width), 60.0);
	assert_eq!(doc.current_zoom(leaf), 12.0, "measurement samples current hidden inheritance");
	assert_eq!(px(&doc.node(leaf).style.computed, Property::Width), 240.0);
	doc.set_style(outer, "--w:30px;zoom:4");
	doc.update(doc.now);
	assert!(doc.node(outer).style.cache.deferred, "demand resolution is not a permanent opt-out");

	// A root-wide inspection resolves nested hidden boundaries too.
	doc.resolve_styles(doc.body());
	assert_eq!(px(&doc.node(leaf).style.computed, Property::Width), 360.0);
}

#[test]
fn hidden_styles_remain_eager_by_default_and_opt_out_catches_up() {
	let mut doc = doc_with(".off{display:none}.leaf{width:var(--w)}");
	let body = doc.body();
	let pane = el(&mut doc, body, Tag::Div, "off");
	let leaf = el(&mut doc, pane, Tag::Div, "leaf");
	doc.set_style(pane, "--w:10px");
	restyle(&mut doc);
	assert_eq!(px(&doc.node(leaf).style.computed, Property::Width), 10.0);
	doc.set_retention(pane, DEFERRED);
	doc.set_style(pane, "--w:20px");
	restyle(&mut doc);
	assert_eq!(px(&doc.node(leaf).style.computed, Property::Width), 10.0);
	doc.set_retention(pane, EAGER);
	restyle(&mut doc);
	assert_eq!(px(&doc.node(leaf).style.computed, Property::Width), 20.0);
	assert!(!doc.node(pane).style.cache.deferred);
	assert!(!doc.styles.dirty);
}

#[test]
fn deferred_replay_observes_sibling_ancestors_and_hidden_root_display_changes() {
	let mut doc = doc_with(
		".pane.off{display:none}.trigger+.pane .leaf{margin-left:8px}
		 .empty:empty{display:none}.leaf{width:10px;height:10px}",
	);
	let body = doc.body();
	let sibling = el(&mut doc, body, Tag::Div, "");
	let pane = el(&mut doc, body, Tag::Div, "pane");
	let wrap = el(&mut doc, pane, Tag::Div, "");
	let leaf = el(&mut doc, wrap, Tag::Div, "leaf");
	doc.set_retention(pane, DEFERRED);
	restyle(&mut doc);
	doc.add_class(pane, "off");
	restyle(&mut doc);
	doc.add_class(sibling, "trigger");
	restyle(&mut doc);
	assert_eq!(px(&doc.node(leaf).style.computed, Property::MarginLeft), 0.0);
	doc.remove_class(pane, "off");
	restyle(&mut doc);
	assert_eq!(px(&doc.node(leaf).style.computed, Property::MarginLeft), 8.0);

	let empty = el(&mut doc, body, Tag::Div, "empty");
	doc.set_retention(empty, DEFERRED);
	restyle(&mut doc);
	assert!(
		doc.node(empty)
			.style
			.computed
			.is(Property::Display, Keyword::None)
	);
	let child = el(&mut doc, empty, Tag::Div, "leaf");
	restyle(&mut doc);
	assert!(
		!doc
			.node(empty)
			.style
			.computed
			.is(Property::Display, Keyword::None)
	);
	assert_eq!(px(&doc.node(child).style.computed, Property::Width), 10.0);
	doc.remove(child);
	restyle(&mut doc);
	assert!(
		doc.node(empty)
			.style
			.computed
			.is(Property::Display, Keyword::None)
	);
}

#[test]
fn moving_out_of_a_deferred_boundary_replays_ancestors_and_inheritance() {
	let fixture = |defer| {
		let mut doc = doc_with(
			".off{display:none}.source.hot .leaf{margin-left:9px}
			 .leaf{padding-left:var(--gap);width:2em;height:10px}",
		);
		doc.set_viewport(300.0, 200.0, 1.0);
		let body = doc.body();
		let source = el(&mut doc, body, Tag::Div, "source");
		let branch = el(&mut doc, source, Tag::Div, "");
		let leaf = el(&mut doc, branch, Tag::Div, "leaf");
		let dest = el(&mut doc, body, Tag::Div, "");
		doc.set_style(source, "--gap:3px;font-size:10px");
		doc.set_style(dest, "--gap:13px;font-size:30px");
		doc.set_retention(source, if defer { DEFERRED } else { EAGER });
		doc.update(doc.now);
		(doc, [source, branch, leaf, dest])
	};
	let (mut eager, e) = fixture(false);
	let (mut deferred, d) = fixture(true);
	for (doc, ids) in [(&mut eager, e), (&mut deferred, d)] {
		doc.add_class(ids[0], "off");
		doc.update(doc.now);
		doc.add_class(ids[0], "hot");
		doc.set_style(ids[0], "--gap:7px;font-size:20px");
		doc.update(doc.now);
		doc.lift(ids[1]);
		doc.append(ids[3], ids[1]);
		doc.update(doc.now);
	}
	assert_same_subtree(&eager, e[3], &deferred, d[3]);
	assert_eq!(px(&deferred.node(d[2]).style.computed, Property::MarginLeft), 0.0);
	assert_eq!(px(&deferred.node(d[2]).style.computed, Property::PaddingLeft), 13.0);
	assert_eq!(px(&deferred.node(d[2]).style.computed, Property::Width), 60.0);
}

#[test]
fn deferred_hidden_css_fills_and_paused_effects_do_not_block_pruning() {
	let mut doc = doc_with(
		".off{display:none}
		 .leaf{opacity:1;color:rgb(0,0,0);transition:color 1s linear;
		 animation:fade 100ms linear both}
		 .leaf.paused{animation-play-state:paused}.leaf.on{color:rgb(255,0,0)}
		 @keyframes fade{from{opacity:0}to{opacity:1}}",
	);
	let body = doc.body();
	let pane = el(&mut doc, body, Tag::Div, "");
	let leaf = el(&mut doc, pane, Tag::Div, "leaf");
	let paused = el(&mut doc, pane, Tag::Div, "leaf paused");
	doc.set_retention(pane, DEFERRED);
	restyle(&mut doc);
	doc.now = 150.0;
	crate::anim::tick(&mut doc);
	restyle(&mut doc);
	assert!(!doc.node(leaf).anim.is_empty(), "finished CSS fill is still attached");
	assert!(!doc.node(paused).anim.is_empty(), "paused CSS effect is still attached");
	doc.add_class(pane, "off");
	restyle(&mut doc);
	assert!(!doc.node(leaf).anim.is_empty(), "hiding keeps the finished fill");
	assert!(!doc.node(paused).anim.is_empty(), "hiding keeps the paused effect");
	assert!(doc.node(pane).style.cache.deferred);
	assert!(!doc.styles.dirty);

	doc.work_trace = Some(crate::WorkTrace::default());
	doc.add_class(leaf, "on");
	restyle(&mut doc);
	assert!(
		!doc
			.work_trace
			.take()
			.expect("trace")
			.restyled
			.contains(&leaf),
		"completed transcript entrance effects must not defeat hidden pruning"
	);
	doc.now = 500.0;
	doc.remove_class(pane, "off");
	restyle(&mut doc);
	assert_eq!(doc.node(leaf).style.computed.number(Property::Opacity), Some(1.0));
	assert_eq!(rgba(doc.node(leaf).style.computed.color(Property::Color))[0], 255);
	assert!(!doc.node(leaf).anim.animates(Property::Color), "hidden changes do not transition");
	doc.now = 550.0;
	crate::anim::tick(&mut doc);
	restyle(&mut doc);
	assert_eq!(doc.node(paused).style.computed.number(Property::Opacity), Some(0.0));
}

#[test]
fn deferred_hidden_effects_resume_where_the_timeline_is() {
	let mut doc = doc_with(
		".pane.off{display:none}
		 .arrive{animation:fade 200ms linear both}
		 .spin{animation:fade 1000ms linear infinite}
		 @keyframes fade{from{opacity:0}to{opacity:1}}",
	);
	let body = doc.body();
	let pane = el(&mut doc, body, Tag::Div, "pane");
	let settled = el(&mut doc, pane, Tag::Div, "arrive");
	let spin = el(&mut doc, pane, Tag::Div, "spin");
	doc.set_retention(pane, DEFERRED);
	restyle(&mut doc);
	doc.now = 1150.0;
	let late = el(&mut doc, pane, Tag::Div, "arrive");
	crate::anim::tick(&mut doc);
	restyle(&mut doc);
	doc.now = 1250.0;
	crate::anim::tick(&mut doc);
	restyle(&mut doc);
	let opacity = |doc: &Document, n| doc.node(n).style.computed.number(Property::Opacity);
	assert_eq!(opacity(&doc, settled), Some(1.0));
	assert_eq!(opacity(&doc, late), Some(0.5));
	assert_eq!(opacity(&doc, spin), Some(0.25));

	doc.add_class(pane, "off");
	restyle(&mut doc);
	doc.now = 2500.0;
	assert!(!crate::anim::tick(&mut doc), "a hidden view runs no frames");
	doc.remove_class(pane, "off");
	restyle(&mut doc);
	assert_eq!(opacity(&doc, settled), Some(1.0), "a settled entrance stays settled");
	assert_eq!(opacity(&doc, late), Some(1.0), "a cut-off entrance finished meanwhile");
	assert_eq!(opacity(&doc, spin), Some(0.5), "a loop resumes in phase");
	assert_eq!(doc.anim.running(), [spin]);
}

#[test]
fn hiding_one_of_many_deferred_boundaries_rechecks_only_it() {
	let mut doc = doc_with(
		".pane.off{display:none}
		 .spin{animation:fade 1000ms linear infinite}
		 @keyframes fade{from{opacity:0}to{opacity:1}}",
	);
	let body = doc.body();
	for _ in 0..50 {
		let idle = el(&mut doc, body, Tag::Div, "pane off");
		el(&mut doc, idle, Tag::Div, "spin");
		doc.set_retention(idle, DEFERRED);
	}
	let pane = el(&mut doc, body, Tag::Div, "pane");
	let spin = el(&mut doc, pane, Tag::Div, "spin");
	let other = el(&mut doc, body, Tag::Div, "");
	doc.set_retention(pane, DEFERRED);
	restyle(&mut doc);
	assert_eq!(doc.styles.hiding.len(), 50);
	doc.now = 250.0;
	crate::anim::tick(&mut doc);
	restyle(&mut doc);
	let opacity = |doc: &Document| doc.node(spin).style.computed.number(Property::Opacity);
	assert_eq!(opacity(&doc), Some(0.25));

	doc.styles.hiding_examined = 0;
	doc.add_class(other, "x");
	restyle(&mut doc);
	assert_eq!(doc.styles.hiding_examined, 0, "no boundary changed: none is re-checked");
	doc.add_class(pane, "off");
	restyle(&mut doc);
	assert_eq!(doc.styles.hiding_examined, 1, "only the boundary that hid is re-checked");
	assert_eq!(doc.styles.hiding.len(), 51);
	doc.now = 2500.0;
	assert!(!crate::anim::tick(&mut doc), "the hidden spinner runs no frames");
	doc.remove_class(pane, "off");
	restyle(&mut doc);
	assert_eq!(doc.styles.hiding_examined, 2);
	assert_eq!(doc.styles.hiding.len(), 50);
	assert_eq!(opacity(&doc), Some(0.5), "the spinner resumes in phase");
	assert_eq!(doc.anim.running(), [spin]);
}

#[test]
fn revealing_an_ancestor_starts_the_css_animations_below() {
	let mut doc = doc_with(
		".off{display:none}
		 .spin{animation:fade 1000ms linear infinite}
		 @keyframes fade{from{opacity:0}to{opacity:1}}",
	);
	let body = doc.body();
	let overlay = el(&mut doc, body, Tag::Div, "off");
	let wrap = el(&mut doc, overlay, Tag::Div, "");
	let spin = el(&mut doc, wrap, Tag::Div, "spin");
	restyle(&mut doc);
	doc.now = 400.0;
	assert!(!crate::anim::tick(&mut doc), "nothing runs while hidden");
	doc.remove_class(overlay, "off");
	restyle(&mut doc);
	let opacity = |doc: &Document| doc.node(spin).style.computed.number(Property::Opacity);
	assert_eq!(opacity(&doc), Some(0.0), "it starts at the reveal");
	doc.now = 650.0;
	assert!(crate::anim::tick(&mut doc), "and keeps running");
	restyle(&mut doc);
	assert_eq!(opacity(&doc), Some(0.25));
}

#[test]
fn hiding_an_ancestor_stops_the_css_animations_below_until_the_reveal_restarts_them() {
	let mut doc = doc_with(
		".off{display:none}
		 .spin{animation:fade 1000ms linear infinite}
		 .spin::after{content:'x';animation:fade 1000ms linear infinite}
		 @keyframes fade{from{opacity:0}to{opacity:1}}",
	);
	let body = doc.body();
	let overlay = el(&mut doc, body, Tag::Div, "");
	let wrap = el(&mut doc, overlay, Tag::Div, "");
	let spin = el(&mut doc, wrap, Tag::Div, "spin");
	restyle(&mut doc);
	let opacity =
		|doc: &Document, node: NodeId| doc.node(node).style.computed.number(Property::Opacity);
	let after = |doc: &Document| generated(doc, spin, PseudoElement::After).expect("::after node");
	doc.now = 250.0;
	crate::anim::tick(&mut doc);
	restyle(&mut doc);
	assert_eq!(opacity(&doc, spin), Some(0.25));
	assert_eq!(opacity(&doc, after(&doc)), Some(0.25));

	doc.add_class(overlay, "off");
	restyle(&mut doc);
	assert_eq!(opacity(&doc, spin), Some(1.0), "the hidden element's animation is canceled");
	assert_eq!(opacity(&doc, after(&doc)), Some(1.0), "and its pseudo-element's");
	doc.now = 400.0;
	assert!(!crate::anim::tick(&mut doc), "nothing runs while hidden");
	assert!(doc.anim.running().is_empty());

	doc.remove_class(overlay, "off");
	restyle(&mut doc);
	assert_eq!(opacity(&doc, spin), Some(0.0), "it restarts at the reveal");
	assert_eq!(opacity(&doc, after(&doc)), Some(0.0));
	doc.now = 650.0;
	assert!(crate::anim::tick(&mut doc), "and keeps running");
	restyle(&mut doc);
	assert_eq!(opacity(&doc, spin), Some(0.25));
	assert_eq!(opacity(&doc, after(&doc)), Some(0.25));
}

#[test]
fn deferred_waapi_keeps_time_and_new_keyframes_read_current_hidden_vars() {
	use crate::anim::{AnimPlayState, Fill, Keyframe, Timing};
	let mut doc = doc_with(".off{display:none}");
	let body = doc.body();
	let pane = el(&mut doc, body, Tag::Div, "");
	let leaf = el(&mut doc, pane, Tag::Div, "");
	doc.set_style(pane, "--end:1");
	doc.set_retention(pane, DEFERRED);
	restyle(&mut doc);
	let start = || Keyframe::new().at(0.0).set(Property::Opacity, 0.0);
	let end = || Keyframe::new().at(1.0);
	let timing = Timing { duration: 1000.0, fill: Fill::Forwards, ..Timing::default() };
	let first = doc.animate(leaf, vec![start(), end().set(Property::Opacity, 1.0)], timing);
	doc.add_class(pane, "off");
	restyle(&mut doc);
	doc.now = 200.0;
	crate::anim::tick(&mut doc);
	restyle(&mut doc);
	assert_eq!(doc.anim_state(first), Some(AnimPlayState::Running));
	doc.set_style(pane, "--end:.8");
	restyle(&mut doc);
	let second =
		doc.animate(leaf, vec![start(), end().text(Property::Opacity, "var(--end)")], timing);
	assert_eq!(doc.node(leaf).style.computed.var("--end"), Some(".8"));
	doc.now = 700.0;
	crate::anim::tick(&mut doc);
	restyle(&mut doc);
	doc.remove_class(pane, "off");
	restyle(&mut doc);
	assert_eq!(doc.anim_current_time(first), Some(700.0));
	assert_eq!(doc.anim_current_time(second), Some(500.0));
	assert_eq!(doc.anim_state(second), Some(AnimPlayState::Running));
	assert_eq!(doc.node(leaf).style.computed.number(Property::Opacity), Some(0.4));

	doc.now = 1300.0;
	crate::anim::tick(&mut doc);
	restyle(&mut doc);
	assert_eq!(doc.anim_state(second), Some(AnimPlayState::Finished));
	doc.add_class(pane, "off");
	restyle(&mut doc);
	assert!(doc.node(pane).style.cache.deferred, "finished WAAPI fill does not block pruning");
	assert_eq!(doc.anim_state(second), Some(AnimPlayState::Finished));
	doc.remove_class(pane, "off");
	restyle(&mut doc);
	assert_eq!(doc.node(leaf).style.computed.number(Property::Opacity), Some(0.8));
}

#[test]
fn text_and_field_properties_cascade_with_their_inheritance() {
	let mut doc =
		doc_with(".p{text-decoration-skip-ink:none;-stencil-ellipsis-at:path;field-sizing:content}");
	let body = doc.body();
	let p = el(&mut doc, body, Tag::Div, "p");
	let child = el(&mut doc, p, Tag::Textarea, "");
	let s = style(&mut doc, body);
	assert!(s.is(Property::TextDecorationSkipInk, Keyword::Auto), "initial auto");
	assert!(s.is(Property::StencilEllipsisAt, Keyword::End), "initial end");
	assert!(s.is(Property::FieldSizing, Keyword::Fixed), "initial fixed");
	let s = style(&mut doc, p);
	assert!(s.is(Property::StencilEllipsisAt, Keyword::Path));
	assert_eq!(super::paragraph_style(&s).ellipsis_at, crate::text::EllipsisAt::Path);
	let s = style(&mut doc, child);
	assert!(s.is(Property::TextDecorationSkipInk, Keyword::None), "skip-ink inherits");
	assert!(s.is(Property::StencilEllipsisAt, Keyword::End), "ellipsis-at does not");
	assert!(s.is(Property::FieldSizing, Keyword::Fixed), "field-sizing does not");
}

#[test]
fn font_variant_emoji_inherits_into_the_text_style() {
	let mut doc = doc_with(".t{font-variant-emoji:text} .e{font-variant-emoji:emoji}");
	let body = doc.body();
	let t = el(&mut doc, body, Tag::Div, "t");
	let child = el(&mut doc, t, Tag::Span, "");
	let e = el(&mut doc, t, Tag::Span, "e");
	assert!(style(&mut doc, body).is(Property::FontVariantEmoji, Keyword::Normal), "initial");
	let s = style(&mut doc, child);
	assert!(s.is(Property::FontVariantEmoji, Keyword::Text), "inherited");
	assert_eq!(super::text_style(&s).emoji, crate::text::EmojiVariant::Text);
	let s = style(&mut doc, e);
	assert_eq!(super::text_style(&s).emoji, crate::text::EmojiVariant::Emoji);
	assert_eq!(super::text_style(&style(&mut doc, body)).emoji, crate::text::EmojiVariant::Normal);
}

#[test]
fn font_kerning_inherits_and_font_shorthand_resets_it() {
	use crate::text::Kerning;

	let mut doc =
		doc_with(".none{font-kerning:none} .normal{font-kerning:normal} .reset{font:16px serif}");
	let body = doc.body();
	let parent = el(&mut doc, body, Tag::Div, "none");
	let inherited = el(&mut doc, parent, Tag::Span, "");
	let normal = el(&mut doc, parent, Tag::Span, "normal");
	let reset = el(&mut doc, parent, Tag::Span, "reset");
	for (node, expected) in [
		(body, Kerning::Auto),
		(inherited, Kerning::None),
		(normal, Kerning::Normal),
		(reset, Kerning::Auto),
	] {
		assert_eq!(super::text_style(&style(&mut doc, node)).kerning, expected);
	}
}

#[test]
fn font_instance_properties_inherit_and_longhands_can_reset_them() {
	let mut doc = doc_with(
		".styled{font-style:oblique -.025turn;font-stretch:85%;font-optical-sizing:none;		 \
		 font-variation-settings:'wght' 650;font-variant:small-caps tabular-nums}		 \
		 .reset{font-style:normal;font-variant-caps:normal;font-variation-settings:normal}",
	);
	let body = doc.body();
	let parent = el(&mut doc, body, Tag::Div, "styled");
	let child = el(&mut doc, parent, Tag::Span, "");
	let reset = el(&mut doc, parent, Tag::Span, "reset");
	let inherited = super::text_style(&style(&mut doc, child));
	assert!((inherited.oblique.unwrap() + 9.0).abs() < 1e-5);
	assert_eq!(inherited.width, 85.0);
	assert!(inherited.disable_optical_sizing && inherited.small_caps && inherited.tabular_nums);
	assert_eq!(inherited.variations.as_deref(), Some([(*b"wght", 650.0)].as_slice()));
	let reset = super::text_style(&style(&mut doc, reset));
	assert_eq!(reset.oblique, None);
	assert_eq!(reset.variations, None);
	assert!(!reset.small_caps && reset.tabular_nums);
}

#[test]
fn svg_content_keeps_user_units_under_zoom() {
	let mut doc = doc_with(".z{zoom:2} svg{stroke-width:3px} .p{stroke-dashoffset:2px}");
	let body = doc.body();
	let z = el(&mut doc, body, Tag::Div, "z");
	let svg = el(&mut doc, z, Tag::Svg, "");
	let path = el(&mut doc, svg, Tag::SvgElement(SvgElement::Path), "p");
	assert_eq!(px(&style(&mut doc, svg), Property::StrokeWidth), 6.0);
	let s = style(&mut doc, path);
	assert_eq!(s.zoom(), 1.0);
	assert_eq!(px(&s, Property::StrokeWidth), 3.0, "inherited back to user units");
	assert_eq!(px(&s, Property::StrokeDashoffset), 2.0);
}

/// The red channel of `node`'s color after a restyle.
fn red(doc: &mut Document, node: NodeId) -> i32 {
	rgba(style(doc, node).color(Property::Color))[0]
}

/// A body holding a `data-scope="s1"` root with a `.x` child, a `.x` outside
/// it and a `.x` under a `data-scope="s2"` root: `(root, inside, outside,
/// other)`.
fn scoped_tree(doc: &mut Document) -> (NodeId, NodeId, NodeId, NodeId) {
	let body = doc.body();
	let root = el(doc, body, Tag::Div, "x");
	doc.set_attr(root, crate::SCOPE_ATTR, "s1");
	let inside = el(doc, root, Tag::Div, "x");
	let outside = el(doc, body, Tag::Div, "x");
	let other_root = el(doc, body, Tag::Div, "");
	doc.set_attr(other_root, crate::SCOPE_ATTR, "s2");
	let other = el(doc, other_root, Tag::Div, "x");
	(root, inside, outside, other)
}

#[test]
fn scoped_rules_match_only_strict_descendants_of_their_scope_root() {
	let mut doc = Document::new();
	assert!(
		doc.replace_scoped_sheet("p", ".x{color:rgb(9,0,0)}", "s1")
			.is_empty()
	);
	let (root, inside, outside, other) = scoped_tree(&mut doc);
	assert_eq!(red(&mut doc, inside), 9);
	assert_eq!(red(&mut doc, root), 0, "the root itself is outside the scope");
	assert_eq!(red(&mut doc, outside), 0);
	assert_eq!(red(&mut doc, other), 0, "another scope value");

	// Re-scoping the root moves the rule's reach with it.
	doc.set_attr(root, crate::SCOPE_ATTR, "s2");
	assert_eq!(red(&mut doc, inside), 0);
	assert_eq!(red(&mut doc, other), 0);
	doc.set_attr(root, crate::SCOPE_ATTR, "s1");
	assert_eq!(red(&mut doc, inside), 9);
}

#[test]
fn scoped_sheets_keep_specificity_and_their_cascade_place() {
	let mut doc = Document::new();
	doc.replace_scoped_sheet("p", ".x{color:rgb(1,0,0)}", "s1");
	doc.add_sheet("later.css", ".x{color:rgb(2,0,0)}");
	let (_, inside, ..) = scoped_tree(&mut doc);
	assert_eq!(red(&mut doc, inside), 2, "an equal-specificity later sheet wins");

	// Replacing keeps the slot before the later sheet.
	doc.replace_scoped_sheet("p", ".x{color:rgb(3,0,0)}", "s1");
	assert_eq!(red(&mut doc, inside), 2);
	doc.replace_scoped_sheet("p", "div.x{color:rgb(3,0,0)}", "s1");
	assert_eq!(red(&mut doc, inside), 3, "more specific wins");

	// The scope root adds no specificity: a later scoped sheet wins a tie.
	doc.replace_scoped_sheet("q", "div.x{color:rgb(4,0,0)}", "s1");
	assert_eq!(red(&mut doc, inside), 4);
	doc.add_sheet("last.css", "div.x{color:rgb(5,0,0)}");
	assert_eq!(red(&mut doc, inside), 5);
	assert_eq!(doc.remove_sheet("p"), 1);
}

#[test]
fn scoped_keyframes_are_private_and_global_ones_resolve() {
	let mut doc = doc_with("@keyframes fade{from{opacity:0}to{opacity:1}}");
	let body = doc.body();
	let a_root = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(a_root, crate::SCOPE_ATTR, "a");
	let a = el(&mut doc, a_root, Tag::Div, "spin");
	let b_root = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(b_root, crate::SCOPE_ATTR, "b");
	let b = el(&mut doc, b_root, Tag::Div, "spin");
	let c = el(&mut doc, b_root, Tag::Div, "fade");
	let sheet = |w: u32| {
		format!(
			".spin{{animation:spin 100ms \
			 linear}}.fade{{animation-name:fade;animation-duration:100ms;animation-timing-function:\
			 linear}}@keyframes spin{{from{{width:0px}}to{{width:{w}px}}}}"
		)
	};
	assert!(
		doc.replace_scoped_sheet("a.css", &sheet(10), "a")
			.is_empty()
	);
	assert!(
		doc.replace_scoped_sheet("b.css", &sheet(20), "b")
			.is_empty()
	);
	restyle(&mut doc);
	doc.now = 50.0;
	crate::anim::tick(&mut doc);
	restyle(&mut doc);
	assert_eq!(px(&doc.node(a).style.computed, Property::Width), 5.0);
	assert_eq!(px(&doc.node(b).style.computed, Property::Width), 10.0);
	assert_eq!(doc.node(c).style.computed.number(Property::Opacity), Some(0.5));
	assert!(doc.styles.keyframes("spin").is_none(), "nothing leaks under the bare name");
}

#[test]
fn scoped_sheets_drop_urls_and_fixed_positions_with_errors() {
	let mut doc = Document::new();
	let errors = doc.replace_scoped_sheet(
		"p",
		".x{color:rgb(7,0,0);background-image:url(a.png);position:fixed;filter:url(#f);--u:url(b.\
		 png);width:3px}",
		"s1",
	);
	let messages: Vec<&str> = errors.iter().map(|e| e.message.as_str()).collect();
	assert_eq!(errors.len(), 4, "{messages:?}");
	assert!(errors.iter().all(|e| (e.line, e.column) == (1, 1)), "{errors:?}");
	assert!(messages.iter().any(|m| m.contains("position: fixed")), "{messages:?}");
	assert_eq!(messages.iter().filter(|m| m.contains("url()")).count(), 3, "{messages:?}");
	let (_, inside, ..) = scoped_tree(&mut doc);
	let computed = style(&mut doc, inside);
	assert_eq!(rgba(computed.color(Property::Color))[0], 7);
	assert_eq!(px(&computed, Property::Width), 3.0);
	assert_eq!(computed.get(Property::Position), &Value::Keyword(Keyword::Static));
	assert_eq!(computed.var("--u"), None);
}

/// Every `url()` in what `property` computed to, read from the value's CSS
/// text so that no kind of value is left out. The URLs of these tests hold
/// no `)`.
fn urls_of(computed: &ComputedStyle, property: Property) -> Vec<String> {
	let text = computed.get(property).to_string();
	text
		.split("url(")
		.skip(1)
		.map(|rest| {
			let url = rest.split(')').next().unwrap_or_default();
			url.trim_matches(['"', '\'']).to_owned()
		})
		.collect()
}

/// Every `url()` in what `computed` holds, whichever longhand holds it.
fn urls(computed: &ComputedStyle) -> Vec<String> {
	Property::all_longhands()
		.iter()
		.flat_map(|&property| urls_of(computed, property))
		.collect()
}

/// A document with the trusted sheet `host` and the sheet `program`: scoped
/// to `s1`, or trusted as well. Trusted is the control: there the same text
/// loads its `url()`, so where the scoped sheet loads none, confinement
/// dropped it and not a mistake in the test's CSS.
fn with_program(host: &str, program: &str, scoped: bool) -> Document {
	let mut doc = Document::new();
	if scoped {
		doc.add_sheet("host.css", host);
		doc.replace_scoped_sheet("p", program, "s1");
	} else {
		doc.add_sheet("host.css", &format!("{host}{program}"));
	}
	doc
}

/// The `url()`s on `node` halfway through its 100ms animation.
fn halfway(doc: &mut Document, node: NodeId) -> Vec<String> {
	restyle(doc);
	doc.now = 50.0;
	crate::anim::tick(doc);
	restyle(doc);
	urls(&doc.node(node).style.computed)
}

#[test]
fn scoped_sheets_drop_urls_that_var_substitution_assembles() {
	// A paint source and a filter function that take a `url()` argument.
	fn url_argument(input: &mut crate::css::Parser<'_>) -> crate::css::PResult<Vec<Value>> {
		Ok(vec![Value::Url(crate::css::grammar::url(input)?.into())])
	}
	crate::css::register_paint_name("scoped-url-test");
	crate::css::register_filter_fn("scoped-url-test", url_argument, None);
	// No declaration's own text spells `url(`: substitution pastes it together.
	for declaration in [
		"background-image:var(--a)var(--b)",
		"background:var(--a)var(--b)",
		// A paint reference with a fallback color.
		"fill:var(--a)var(--b) red",
		// An argument of `paint()` and of a registered filter function.
		"background-image:paint(scoped-url-test,var(--a)var(--b))",
		"filter:scoped-url-test(var(--a)var(--b))",
		"background-image:var(--no,ur)var(--no,l(/evil.png))",
		// An escape spells the `r`.
		"background-image:u\\72l(/evil.png),var(--no,none)",
		// Picking a `light-dark()` branch pastes it together.
		"background-image:light-dark(ur,ur)light-dark(l(/evil.png),l(/evil.png))",
	] {
		let sheet =
			format!(".x{{--a:ur;--b:l(/evil.png);--c:rgb(9,0,0);{declaration};color:var(--c)}}");
		let mut doc = with_program("", &sheet, false);
		let (_, inside, ..) = scoped_tree(&mut doc);
		assert_eq!(urls(&style(&mut doc, inside)), ["/evil.png"], "trusted: {declaration}");

		let mut doc = with_program("", &sheet, true);
		let (_, inside, ..) = scoped_tree(&mut doc);
		let computed = style(&mut doc, inside);
		let found = urls(&computed);
		assert!(found.is_empty(), "{declaration} loaded {found:?}");
		assert_eq!(rgba(computed.color(Property::Color))[0], 9, "a var() without a url() stays");
	}
}

#[test]
fn no_longhand_of_a_scoped_sheet_computes_to_a_url() {
	// One rule gives every longhand the assembled `url()`: a property that
	// learns to hold one is tried here without being listed.
	let names = Property::all_longhands()
		.iter()
		.map(|property| property.name());
	let declarations = names.collect::<Vec<_>>().join(":var(--a)var(--b);");
	let sheet = format!(".x{{--a:ur;--b:l(/evil.png);{declarations}:var(--a)var(--b)}}");
	// The longhands of `.x` that hold a `url()`.
	let holding = |scoped: bool| {
		let mut doc = with_program("", &sheet, scoped);
		let (_, inside, ..) = scoped_tree(&mut doc);
		let computed = style(&mut doc, inside);
		Property::all_longhands()
			.iter()
			.filter(|&&property| !urls_of(&computed, property).is_empty())
			.map(|property| property.name())
			.collect::<Vec<_>>()
	};
	let trusted = holding(false);
	assert!(trusted.contains(&"background-image") && trusted.len() > 1, "trusted: {trusted:?}");
	let scoped = holding(true);
	assert!(scoped.is_empty(), "{scoped:?} loaded a url()");
}

#[test]
fn a_scoped_sheets_rule_is_confined_wherever_it_stands() {
	// No variable of the sheet's is in scope, so only its rule's own
	// confinement keeps the `url()` out: in each place a rule can stand.
	const ASSEMBLED: &str = "mask-image:var(--no,ur)var(--no,l(/evil.png))";
	for sheet in [
		format!(".x{{{ASSEMBLED}}}"),
		format!(".x{{{ASSEMBLED}!important}}"),
		format!("@media all{{.x{{{ASSEMBLED}}}}}"),
		format!("@layer a{{.x{{{ASSEMBLED}}}}}"),
	] {
		let mut doc = with_program("", &sheet, false);
		let (_, inside, ..) = scoped_tree(&mut doc);
		assert_eq!(urls(&style(&mut doc, inside)), ["/evil.png"], "trusted: {sheet}");

		let mut doc = with_program("", &sheet, true);
		let (_, inside, ..) = scoped_tree(&mut doc);
		let found = urls(&style(&mut doc, inside));
		assert!(found.is_empty(), "{sheet} loaded {found:?}");
	}
}

#[test]
fn scoped_sheets_hand_no_assembled_url_to_another_sheets_rule() {
	// The `.y` child declares a variable of the host's, so its map is built
	// again below the program's.
	const READS_BG: &str = ".x,.y{background-image:var(--bg)} .y{--own:1}";
	// `inside` declares the variables and its `.y` child inherits them: the
	// `url()`s the host's rule loads on each.
	let loaded = |doc: &mut Document| {
		let (_, inside, ..) = scoped_tree(doc);
		let child = el(doc, inside, Tag::Div, "y");
		[inside, child].map(|node| urls(&style(doc, node)))
	};
	for (host, customs) in [
		(READS_BG, "--a:ur;--b:l(/evil.png);--bg:var(--a)var(--b)"),
		(READS_BG, "--bg:u\\72l(/evil.png)"),
		// Picked where the host's rule resolves.
		(READS_BG, "--bg:light-dark(ur,ur)light-dark(l(/evil.png),l(/evil.png))"),
		(
			READS_BG,
			"--d:light-dark(ur,ur);--e:light-dark(l(/evil.png),l(/evil.png));--bg:var(--d)var(--e)",
		),
		// Assembled only by the dark branches, on an element that is dark.
		(
			".x,.y{color-scheme:dark;background-image:var(--bg)}",
			"--bg:light-dark(x,ur)light-dark(y,l(/evil.png))",
		),
		// The substituted value still holds a `var(`: the reader substitutes
		// it again.
		(READS_BG, "--a:ur;--p:va;--bg:var(--p)r(--a)l(/evil.png)"),
		// A hex escape takes the host's space between two variables as its end.
		(".x,.y{background:var(--m) var(--n)}", "--m:u\\72;--n:l(/evil.png)"),
		// An unbalanced value closes the host's `light-dark(` early.
		(
			".x,.y{background:light-dark(var(--bg-3), var(--bg-6))}",
			"--bg-6:blue;--bg-3:ur,ur)l(/evil.png),linear-gradient(red",
		),
	] {
		// The rule is left open, for the end of the sheet to close: the last
		// row's value must not meet a `}` first.
		let customs = format!(".x{{{customs}");
		let mut doc = with_program(host, &customs, false);
		assert_eq!(loaded(&mut doc), [["/evil.png"], ["/evil.png"]], "trusted: {customs}");

		let mut doc = with_program(host, &customs, true);
		let found = loaded(&mut doc);
		assert!(found.iter().all(Vec::is_empty), "{customs} loaded {found:?}");
	}
}

#[test]
fn scoped_variables_hand_no_url_to_what_reads_them() {
	/// The program's variables: `--bg` substitutes to `url(/evil.png)`.
	const SPLIT: &str = ".x{--a:ur;--b:l(/evil.png);--bg:var(--a)var(--b)}";
	// Each reader is the host's: a host sheet, and what it loads on or below
	// `inside`.
	type Reader = (&'static str, fn(&mut Document, NodeId) -> Vec<String>);
	let readers: [Reader; 4] = [
		// A pseudo-element's rule.
		(".x::before{content:'';background-image:var(--bg)}", |doc, inside| {
			restyle(doc);
			let before = generated(doc, inside, PseudoElement::Before).expect("::before node");
			urls(&doc.node(before).style.computed)
		}),
		// An SVG presentation attribute.
		("", |doc, inside| {
			let svg = el(doc, inside, Tag::Svg, "");
			let path = el(doc, svg, Tag::SvgElement(SvgElement::Path), "");
			doc.set_attr(path, "fill", "var(--bg)");
			urls(&style(doc, path))
		}),
		// The host's `@keyframes`.
		(".x{animation:h 100ms linear}@keyframes h{from,to{background-image:var(--bg)}}", halfway),
		// A script animation.
		("", |doc, inside| {
			restyle(doc);
			let frame = || Keyframe {
				props: std::iter::once(Declaration {
					property:  Property::BackgroundImage,
					value:     DeclValue::Unresolved("var(--bg)".into()),
					important: false,
				})
				.collect(),
				..Keyframe::default()
			};
			doc.animate(inside, vec![frame(), frame()], Timing {
				duration: 100.0,
				..Timing::default()
			});
			halfway(doc, inside)
		}),
	];
	for (host, read) in readers {
		let mut doc = with_program(host, SPLIT, false);
		let (_, inside, ..) = scoped_tree(&mut doc);
		assert_eq!(read(&mut doc, inside), ["/evil.png"], "trusted: {host}");

		let mut doc = with_program(host, SPLIT, true);
		let (_, inside, ..) = scoped_tree(&mut doc);
		let found = read(&mut doc, inside);
		assert!(found.is_empty(), "{host} loaded {found:?}");
	}
}

#[test]
fn a_spared_restyle_keeps_a_scoped_url_dropped() {
	// `inside` declares an inherited longhand that resolves to a `url()`: it is
	// dropped, so `inside` takes its parent's, also the next one, where a
	// declared value would spare it the restyle.
	const PARENT: &str = ".p{list-style-image:url(/one.png)} .p.on{list-style-image:url(/two.png)}";
	for (host, program) in [
		// The scoped sheet's own rule, with no variable of its in scope.
		("", ".x{list-style-image:var(--no,ur)var(--no,l(/evil.png))}"),
		// The host's rule, reading the scoped sheet's variable.
		(".x{list-style-image:var(--li)}", ".x{--a:ur;--b:l(/evil.png);--li:var(--a)var(--b)}"),
	] {
		let mut doc = with_program(&format!("{host}{PARENT}"), program, true);
		let (root, inside, ..) = scoped_tree(&mut doc);
		doc.add_class(root, "p");
		assert_eq!(urls(&style(&mut doc, inside)), ["/one.png"], "{program}");
		doc.add_class(root, "on");
		assert_eq!(urls(&style(&mut doc, inside)), ["/two.png"], "{program}");
	}
}

#[test]
fn recomputed_variables_stay_confined() {
	// The pieces reach `inside` through its parent's variables after its
	// first cascade: it keeps its values and recomputes only `--bg`, which a
	// host rule reads below it.
	let mut doc = with_program(
		".on{--a:ur;--b:l(/evil.png)} .y{background-image:var(--bg)}",
		".x{--bg:var(--a,n)var(--b,one)}",
		true,
	);
	let (root, inside, ..) = scoped_tree(&mut doc);
	let reader = el(&mut doc, inside, Tag::Div, "y");
	assert_eq!(style(&mut doc, inside).var("--bg"), Some("none"));
	doc.add_class(root, "on");
	// The variable did change on this path: the test is not passing on a
	// stale `none`.
	assert_eq!(style(&mut doc, inside).var("--bg"), Some("url(/evil.png)"));
	let found = urls(&style(&mut doc, reader));
	assert!(found.is_empty(), "the host's rule loaded {found:?}");
}

#[test]
fn scoped_variables_leave_another_sheets_own_urls() {
	// `inside` and its `.y` child are styled by the scoped sheet and by a
	// trusted sheet: the `url()`s each loads.
	let loaded = |host: &str, program: &str| {
		let mut doc = with_program(host, program, true);
		let (_, inside, ..) = scoped_tree(&mut doc);
		let child = el(&mut doc, inside, Tag::Div, "y");
		[inside, child].map(|node| urls(&style(&mut doc, node)))
	};
	// A trusted variable holds a `url()`, and a trusted rule reads it.
	const ICON: &str = "[data-scope]{--icon:url(/a.svg)} .y{background-image:var(--icon)}";
	// The scoped sheet's own rule gets nothing from it.
	let [own, trusted] = loaded(ICON, ".x{background-image:var(--icon)}");
	assert!(own.is_empty(), "the scoped rule loaded {own:?}");
	assert_eq!(trusted, ["/a.svg"]);
	// Below a variable the scoped sheet declares, the trusted rule still
	// loads it: the sheet's variable gave it nothing.
	assert_eq!(loaded(ICON, ".x{--gap:4px}")[1], ["/a.svg"]);
	// Nor does it once the scoped sheet declares that variable itself.
	let found = loaded(ICON, ".x{--a:ur;--b:l(/evil.png);--icon:var(--a)var(--b)}");
	assert!(found.iter().all(Vec::is_empty), "the scoped --icon loaded {found:?}");
	// A trusted rule's own `url()` stays beside a token the scoped sheet
	// overrides, and beside a variable only the scoped sheet declares.
	for host in [
		"[data-scope]{--tone:red} .y{background:url(/a.svg) var(--tone)}",
		".y{background:url(/a.svg) var(--tone, red)}",
	] {
		assert_eq!(loaded(host, ".x{--tone:blue}")[1], ["/a.svg"], "{host}");
		// Unless that token brings a `url()` of its own.
		let found = loaded(host, ".x{--a:ur;--b:l(/evil.png);--tone:,var(--a)var(--b)}");
		assert!(found[1].is_empty(), "{host} loaded {found:?}");
	}
	// So does one beside a variable the trusted sheet declares on the reader
	// itself, below the scoped sheet's variables.
	let host = ".y{--tone:red;background:url(/a.svg) var(--tone)}";
	assert_eq!(loaded(host, ".x{--gap:4px}")[1], ["/a.svg"], "{host}");
	// A trusted declaration that only the scoped sheet's variable makes valid
	// has nothing to be compared with: its own `url()` goes with it.
	let found = loaded(".y{background:url(/a.svg) var(--tone)}", ".x{--tone:blue}");
	assert!(found[1].is_empty(), "nothing to compare with, yet loaded {found:?}");
}

#[test]
fn a_trusted_url_variable_follows_the_sheets_and_variables_around_it() {
	const ASSEMBLED: &str = ".x{--a:ur;--b:l(/evil.png);--icon:var(--a)var(--b)}";
	// A trusted rule on `reader` reads a trusted `url()` variable, below
	// `inside`, which only scoped sheets style.
	let mut doc = doc_with(
		"[data-scope]{--icon:url(/one.svg)} [data-scope].on{--icon:url(/two.svg)} \
		 .y{background-image:var(--icon)}",
	);
	let (root, inside, ..) = scoped_tree(&mut doc);
	let reader = el(&mut doc, inside, Tag::Div, "y");
	let loaded = |doc: &mut Document| urls(&style(doc, reader));
	assert_eq!(loaded(&mut doc), ["/one.svg"]);
	// A scoped sheet takes the variable over, is replaced by one that
	// declares another, takes it over again and is removed.
	doc.replace_scoped_sheet("p", ASSEMBLED, "s1");
	assert!(loaded(&mut doc).is_empty(), "the scoped --icon loaded");
	doc.replace_scoped_sheet("p", ".x{--gap:4px}", "s1");
	assert_eq!(loaded(&mut doc), ["/one.svg"]);
	// The trusted variable changes while a scoped one is in scope.
	doc.add_class(root, "on");
	assert_eq!(loaded(&mut doc), ["/two.svg"]);
	doc.replace_scoped_sheet("p", ASSEMBLED, "s1");
	assert!(loaded(&mut doc).is_empty(), "the scoped --icon loaded again");
	assert_eq!(doc.remove_sheet("p"), 1);
	assert_eq!(loaded(&mut doc), ["/two.svg"]);
}

#[test]
fn a_change_of_the_trusted_value_alone_restyles_what_reads_it() {
	// The scoped sheet overrides `--icon` with the `url()` the trusted sheet
	// names under `.on`, so it is allowed there only. Toggling `.on` changes
	// no value on `inside` or below it, only the map without the scoped
	// sheet's declarations.
	const PROGRAM: &str = ".x{--a:ur;--b:l(/two.svg);--icon:var(--a)var(--b)}";
	type Read = fn(&mut Document, NodeId) -> Vec<String>;
	let computed: Read = |doc, reader| urls(&style(doc, reader));
	for (host, read) in [
		// The trusted value itself changes.
		(
			"[data-scope]{--icon:url(/one.svg)} [data-scope].on{--icon:url(/two.svg)} \
			 .y{background-image:var(--icon)}",
			computed,
		),
		// Only its `light-dark()` picks another branch.
		(
			"[data-scope]{--icon:light-dark(url(/one.svg),url(/two.svg))} \
			 [data-scope].on{color-scheme:dark} .y{background-image:var(--icon)}",
			computed,
		),
		// Keyframe tracks, which an animation keeps while its variables are
		// equal.
		(
			"[data-scope]{--icon:url(/one.svg)} [data-scope].on{--icon:url(/two.svg)} .y{animation:h \
			 100ms linear} @keyframes h{from,to{background-image:var(--icon)}}",
			halfway as Read,
		),
	] {
		let mut doc = with_program(host, PROGRAM, true);
		let (root, inside, ..) = scoped_tree(&mut doc);
		let reader = el(&mut doc, inside, Tag::Div, "y");
		let found = read(&mut doc, reader);
		assert!(found.is_empty(), "{host} loaded {found:?}");
		doc.add_class(root, "on");
		assert_eq!(read(&mut doc, reader), ["/two.svg"], "on: {host}");
		doc.remove_class(root, "on");
		let found = read(&mut doc, reader);
		assert!(found.is_empty(), "off again, {host} loaded {found:?}");
	}
}

#[test]
fn a_scoped_variable_that_leaves_takes_its_trusted_map_along() {
	// A trusted rule's `url()` beside a variable that only the scoped sheet
	// declares is dropped: there is nothing to compare with. Then the scoped
	// sheet goes and the trusted sheet declares the same value, so no value
	// changes on `inside` or on the reader, which declares a variable too.
	let host = ".x.h{--tone:blue} .y{--own:1;background:url(/a.svg) var(--tone)}";
	let mut doc = with_program(host, ".x{--tone:blue}", true);
	let (_, inside, ..) = scoped_tree(&mut doc);
	let reader = el(&mut doc, inside, Tag::Div, "y");
	let found = urls(&style(&mut doc, reader));
	assert!(found.is_empty(), "beside the scoped --tone, loaded {found:?}");
	assert_eq!(doc.remove_sheet("p"), 1);
	doc.add_class(inside, "h");
	assert_eq!(urls(&style(&mut doc, reader)), ["/a.svg"]);
}

#[test]
fn scoped_keyframes_drop_urls_that_var_substitution_assembles() {
	// The name holds a space, as a scoped sheet's private names do: the
	// sheet's confinement decides, not the name. No variable of the sheet's
	// is in scope, so its keyframes alone are confined.
	const SHEET: &str = ".x{animation:k\\ f 100ms linear}@keyframes k\\ \
	                     f{from,to{background-image:var(--no,ur)var(--no,l(/evil.png))}}";
	let mut doc = with_program("", SHEET, false);
	let (_, inside, ..) = scoped_tree(&mut doc);
	assert_eq!(halfway(&mut doc, inside), ["/evil.png"], "trusted");

	let mut doc = with_program("", SHEET, true);
	let (_, inside, ..) = scoped_tree(&mut doc);
	let found = halfway(&mut doc, inside);
	assert!(found.is_empty(), "the keyframes loaded {found:?}");
}

#[test]
fn checked_and_disabled_follow_their_attributes() {
	let mut doc = doc_with(
		".x{color:rgb(1,0,0)}.x:checked{color:rgb(2,0,0)}.x:disabled{width:4px}:checked \
		 .y{color:rgb(3,0,0)}",
	);
	let body = doc.body();
	let x = el(&mut doc, body, Tag::Div, "x");
	let y = el(&mut doc, x, Tag::Div, "y");
	assert_eq!(red(&mut doc, x), 1);
	doc.set_attr(x, "checked", true);
	assert_eq!(red(&mut doc, x), 2);
	assert_eq!(red(&mut doc, y), 3, "descendants restyle too");
	doc.remove_attr(x, "checked");
	assert_eq!(red(&mut doc, x), 1);
	assert_eq!(red(&mut doc, y), 1, "inherits again");
	doc.set_attr(x, "disabled", true);
	assert_eq!(px(&style(&mut doc, x), Property::Width), 4.0);
	doc.remove_attr(x, "disabled");
	assert_ne!(style(&mut doc, x).get(Property::Width), &Value::Length(Length::Px(4.0)));
}

#[test]
fn tag_names_round_trip() {
	for tag in [
		Tag::Html,
		Tag::Body,
		Tag::Div,
		Tag::Span,
		Tag::A,
		Tag::Hr,
		Tag::Blockquote,
		Tag::Section,
		Tag::Header,
		Tag::Footer,
		Tag::Nav,
		Tag::Aside,
		Tag::Main,
		Tag::Article,
		Tag::Figure,
		Tag::Label,
		Tag::Button,
		Tag::I,
		Tag::B,
		Tag::Strong,
		Tag::Em,
		Tag::Del,
		Tag::Mark,
		Tag::P,
		Tag::Ul,
		Tag::Ol,
		Tag::Li,
		Tag::H1,
		Tag::H2,
		Tag::H3,
		Tag::H4,
		Tag::Pre,
		Tag::Code,
		Tag::Kbd,
		Tag::Table,
		Tag::Thead,
		Tag::Tbody,
		Tag::Tr,
		Tag::Th,
		Tag::Td,
		Tag::Dl,
		Tag::Dt,
		Tag::Dd,
		Tag::Input,
		Tag::Textarea,
		Tag::Img,
		Tag::Svg,
		Tag::SvgElement(SvgElement::G),
		Tag::SvgElement(SvgElement::Defs),
		Tag::SvgElement(SvgElement::LinearGradient),
		Tag::SvgElement(SvgElement::RadialGradient),
		Tag::SvgElement(SvgElement::Stop),
		Tag::SvgElement(SvgElement::Path),
		Tag::SvgElement(SvgElement::Circle),
		Tag::SvgElement(SvgElement::Ellipse),
		Tag::SvgElement(SvgElement::Line),
		Tag::SvgElement(SvgElement::Polyline),
		Tag::SvgElement(SvgElement::Polygon),
		Tag::SvgElement(SvgElement::Rect),
		Tag::SvgElement(SvgElement::ClipPath),
		Tag::SvgElement(SvgElement::Mask),
		Tag::SvgElement(SvgElement::Pattern),
		Tag::SvgElement(SvgElement::Use),
		Tag::SvgElement(SvgElement::Symbol),
		Tag::SvgElement(SvgElement::Text),
		Tag::SvgElement(SvgElement::Tspan),
		Tag::SvgElement(SvgElement::Marker),
	] {
		assert_eq!(Tag::from_name(tag.name()), Some(tag));
	}
	assert_eq!(Tag::from_name("blink"), None);
	assert_eq!(Tag::from_name("DIV"), None);
}

/// Identical fresh siblings take one cascade result; a sibling whose rules
/// differ, or that later changes them, gets its own.
#[test]
fn identical_siblings_share_one_style() {
	let mut doc = doc_with(".tk{color:rgb(1,0,0)} .kw{color:rgb(2,0,0)}");
	let body = doc.body();
	let line = el(&mut doc, body, Tag::Div, "");
	let a = el(&mut doc, line, Tag::Span, "tk");
	let b = el(&mut doc, line, Tag::Span, "tk");
	let c = el(&mut doc, line, Tag::Span, "tk kw");
	restyle(&mut doc);
	assert!(Rc::ptr_eq(&base(&doc, a), &base(&doc, b)), "identical siblings share");
	assert!(!Rc::ptr_eq(&base(&doc, a), &base(&doc, c)), "other rules, other style");
	assert_eq!(rgba(base(&doc, b).color(Property::Color))[0], 1);
	assert_eq!(rgba(base(&doc, c).color(Property::Color))[0], 2);
	doc.add_class(a, "kw");
	assert_eq!(rgba(style(&mut doc, a).color(Property::Color))[0], 2);
	assert!(!Rc::ptr_eq(&base(&doc, a), &base(&doc, b)), "a changed sibling stops sharing");
	assert_eq!(rgba(base(&doc, b).color(Property::Color))[0], 1, "the other keeps its style");
}

/// An element added in a later walk takes the style an identical earlier
/// one computed, but not one computed for another viewport.
#[test]
fn later_identical_elements_share_kept_styles() {
	let mut doc = doc_with(".tk{color:rgb(1,0,0)} .wide{width:10vw}");
	doc.set_viewport(1000.0, 800.0, 1.0);
	let body = doc.body();
	let line = el(&mut doc, body, Tag::Div, "");
	let a = el(&mut doc, line, Tag::Span, "tk");
	let wide = el(&mut doc, line, Tag::Span, "wide");
	assert_eq!(px(&style(&mut doc, wide), Property::Width), 100.0);
	let b = el(&mut doc, line, Tag::Span, "tk");
	restyle(&mut doc);
	assert!(Rc::ptr_eq(&base(&doc, a), &base(&doc, b)), "a later identical sibling shares");
	doc.remove(wide);
	doc.set_viewport(500.0, 800.0, 1.0);
	restyle(&mut doc);
	let later = el(&mut doc, line, Tag::Span, "wide");
	assert_eq!(px(&style(&mut doc, later), Property::Width), 50.0, "not the old viewport's");
}

/// Enough distinct cascades to split the shared style buckets. Revisiting
/// the same rules in reverse order must not alias styles or reuse lengths
/// computed at the old viewport.
#[test]
fn crowded_shared_styles_follow_their_rules_and_viewport() {
	use std::fmt::Write as _;

	let mut css = String::new();
	for i in 1..=80 {
		write!(css, ".s{i}{{width:{i}px;height:10vw}}").unwrap();
	}
	let mut doc = doc_with(&css);
	let body = doc.body();
	for (width, reverse) in [(1000.0, false), (1000.0, true), (500.0, true)] {
		doc.set_viewport(width, 800.0, 1.0);
		let rows: Vec<_> = (1..=80)
			.map(|i| {
				let n = if reverse { 81 - i } else { i };
				(el(&mut doc, body, Tag::Span, &format!("s{n}")), n)
			})
			.collect();
		restyle(&mut doc);
		for (row, n) in rows {
			let style = base(&doc, row);
			assert_eq!(px(&style, Property::Width), n as f32);
			assert_eq!(px(&style, Property::Height), width / 10.0);
		}
	}
}

/// A sibling with inline style, or with a running animation, runs its own
/// cascade even where its values equal its siblings'.
#[test]
fn inline_or_animated_siblings_never_share() {
	use crate::anim::{Fill, Keyframe, Timing};
	let mut doc = doc_with(".tk{margin-left:1px} .big{color:rgb(3,0,0)}");
	let body = doc.body();
	let line = el(&mut doc, body, Tag::Div, "");
	let plain = el(&mut doc, line, Tag::Span, "tk");
	let inline = el(&mut doc, line, Tag::Span, "tk");
	let moving = el(&mut doc, line, Tag::Span, "tk");
	doc.style(inline).set(Property::MarginLeft, 1.0);
	restyle(&mut doc);
	assert!(*base(&doc, plain) == *base(&doc, inline), "equal values");
	assert!(!Rc::ptr_eq(&base(&doc, plain), &base(&doc, inline)), "inline style never shares");
	assert!(Rc::ptr_eq(&base(&doc, plain), &base(&doc, moving)), "not animated yet");
	let frames = vec![
		Keyframe::new().at(0.0).set(Property::Opacity, 0.0),
		Keyframe::new().at(1.0).set(Property::Opacity, 1.0),
	];
	let timing = Timing { duration: 1000.0, fill: Fill::Forwards, ..Timing::default() };
	doc.animate(moving, frames, timing);
	doc.now = 500.0;
	crate::anim::tick(&mut doc);
	restyle(&mut doc);
	// The parent's inherited color changes: every sibling re-cascades.
	doc.add_class(line, "big");
	restyle(&mut doc);
	for node in [plain, inline, moving] {
		assert_eq!(rgba(base(&doc, node).color(Property::Color))[0], 3);
	}
	assert!(*base(&doc, plain) == *base(&doc, moving), "equal values");
	assert!(!Rc::ptr_eq(&base(&doc, plain), &base(&doc, moving)), "animated never shares");
	assert_eq!(doc.node(moving).style.computed.number(Property::Opacity), Some(0.5));
}

/// An inline write re-cascades with the cached matches; a non-inherited
/// change keeps the pseudo-element styles, while an inherited one or a
/// custom property reaches them and the descendants.
#[test]
fn inline_writes_recascade_without_rematching() {
	let mut doc = doc_with(
		".h{color:rgb(1,0,0)} .h::before{content:'x';margin-left:var(--x,0px)}
		 .c{margin-left:var(--x,0px)}",
	);
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "h");
	let child = el(&mut doc, host, Tag::Div, "c");
	doc.style(host).set(Property::Top, 1.0);
	restyle(&mut doc);
	let matched = doc.node(host).style.cache.matched.as_ptr();
	let Some(before) = doc.node(host).style.pseudo.before.clone() else {
		panic!("::before generates a box");
	};
	doc.style(host).set(Property::Top, 2.0);
	assert_eq!(px(&style(&mut doc, host), Property::Top), 2.0);
	assert_eq!(doc.node(host).style.cache.matched.as_ptr(), matched, "no re-match");
	let Some(kept) = doc.node(host).style.pseudo.before.clone() else {
		panic!("::before still generates a box");
	};
	assert!(Rc::ptr_eq(&kept, &before), "a non-inherited change keeps the pseudo-element style");
	assert_eq!(rgba(kept.color(Property::Color))[0], 1);

	doc.style(host).text(Property::Color, "rgb(5,0,0)");
	restyle(&mut doc);
	let Some(pseudo) = generated(&doc, host, PseudoElement::Before) else {
		panic!("::before node");
	};
	assert_eq!(rgba(doc.node(pseudo).style.computed.color(Property::Color))[0], 5);

	doc.style(host).var("--x", Length::Px(7.0));
	assert_eq!(px(&style(&mut doc, child), Property::MarginLeft), 7.0, "descendants read it");
	assert_eq!(px(&doc.node(pseudo).style.computed, Property::MarginLeft), 7.0);
	assert_eq!(doc.node(host).style.cache.matched.as_ptr(), matched, "still no re-match");
}

/// Base-level `resolve_kept` caching shares resolutions across elements with
/// unrelated custom-property deltas, yet never reuses a base entry when a
/// delta overrides a direct or fallback `var()` dependency.
#[test]
fn resolve_kept_base_memo_respects_direct_and_fallback_deltas() {
	let mut doc = doc_with(
		":root{--b:10px;--c:1px;--d:2px;--e:3px;--f:4px}
		 .box{margin-left:var(--a, var(--b))}",
	);
	let body = doc.body();
	let unrelated = el(&mut doc, body, Tag::Div, "box");
	doc.style(unrelated).var("--other", "1");
	let direct = el(&mut doc, body, Tag::Div, "box");
	doc.style(direct).var("--a", "20px");
	let fallback = el(&mut doc, body, Tag::Div, "box");
	doc.style(fallback).var("--b", "30px");
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, unrelated), Property::MarginLeft), 10.0);
	assert_eq!(px(&style(&mut doc, direct), Property::MarginLeft), 20.0);
	assert_eq!(px(&style(&mut doc, fallback), Property::MarginLeft), 30.0);
	// Mutating the base fallback variable invalidates base-cached entries.
	doc.style(doc.root()).var("--b", "40px");
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, unrelated), Property::MarginLeft), 40.0);
	assert_eq!(px(&style(&mut doc, direct), Property::MarginLeft), 20.0);
	assert_eq!(px(&style(&mut doc, fallback), Property::MarginLeft), 30.0);
}

/// Single-attribute selectors filed as proven (`[name]`, `[name=value]`) match
/// only matching attribute states, including boolean `false` and value edits.
#[test]
fn proven_attribute_buckets_match_exact_and_presence_states() {
	let mut doc = doc_with(
		"[data-mode=dark]{margin-left:12px}
		 [data-flag]{margin-top:8px}
		 [data-mode=dark i]{margin-right:4px}",
	);
	let body = doc.body();
	let a = el(&mut doc, body, Tag::Div, "");
	let b = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(a, "data-mode", "dark");
	doc.set_attr(a, "data-flag", true);
	doc.set_attr(b, "data-mode", "DARK");
	doc.set_attr(b, "data-flag", false);
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, a), Property::MarginLeft), 12.0);
	assert_eq!(px(&style(&mut doc, a), Property::MarginTop), 8.0);
	assert_eq!(px(&style(&mut doc, a), Property::MarginRight), 4.0);
	assert_eq!(px(&style(&mut doc, b), Property::MarginLeft), 0.0);
	assert_eq!(px(&style(&mut doc, b), Property::MarginTop), 0.0);
	assert_eq!(px(&style(&mut doc, b), Property::MarginRight), 4.0);
	doc.set_attr(a, "data-mode", "light");
	doc.set_attr(a, "data-flag", false);
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, a), Property::MarginLeft), 0.0);
	assert_eq!(px(&style(&mut doc, a), Property::MarginTop), 0.0);
	assert_eq!(px(&style(&mut doc, a), Property::MarginRight), 0.0);
}

/// Inserting unrelated siblings under a container with `span == 1` `:has(~
/// ...)` rules must not scan or dirty earlier siblings, while every real flip
/// (state, grouped sibling, descendant in a grouped subtree, and `span > 1`
/// sibling shifts) must agree with a full restyle.
#[test]
fn has_far_sibling_invalidation_skips_unrelated_and_matches_full_restyle() {
	let snapshot = |doc: &mut Document, nodes: &[NodeId]| -> Vec<[f32; 4]> {
		restyle(doc);
		nodes
			.iter()
			.map(|&n| {
				let s = style(doc, n);
				[
					px(&s, Property::MarginLeft),
					px(&s, Property::MarginTop),
					px(&s, Property::MarginRight),
					px(&s, Property::MarginBottom),
				]
			})
			.collect()
	};
	let assert_matches_full = |doc: &mut Document, nodes: &[NodeId], label: &str| {
		let inc = snapshot(doc, nodes);
		doc.styles.full = true;
		let full = snapshot(doc, nodes);
		assert_eq!(inc, full, "incremental `:has(~)` diverged from full restyle: {label}");
	};

	let css = ".row{margin-left:1px}
		 .row:has(~ :hover){margin-left:5px}
		 .row:has(~ .slider){margin-top:7px}
		 .row:has(~ .wrap > .target){margin-bottom:9px}";
	let mut doc = doc_with(css);
	let body = doc.body();
	let list = el(&mut doc, body, Tag::Div, "");
	let rows: Vec<NodeId> = (0..6)
		.map(|_| el(&mut doc, list, Tag::Div, "row"))
		.collect();
	restyle(&mut doc);

	// Appending an unrelated sibling leaves all earlier `.row` nodes clean.
	let noise = el(&mut doc, list, Tag::Div, "plain");
	for &r in &rows {
		assert!(
			!doc.node(r).dirty.contains(Dirty::STYLE),
			"unrelated sibling insertion must not dirty earlier `:has(~)` anchors"
		);
	}
	assert_matches_full(&mut doc, &rows, "after unrelated insert");

	// State flip on the trailing sibling flips `:has(~ :hover)`.
	doc.node_mut(noise)
		.element_state
		.set(ElementState::HOVER, true);
	doc.mark_style(noise);
	assert_matches_full(&mut doc, &rows, "hover on trailing sibling");

	// Grouped sibling inserted and removed.
	let slider = el(&mut doc, list, Tag::Div, "slider");
	assert_matches_full(&mut doc, &rows, "slider inserted");
	doc.remove(slider);
	assert_matches_full(&mut doc, &rows, "slider removed");

	// Prebuilt subtree containing a grouped descendant inserted at once.
	let wrap = doc.create(Tag::Div);
	doc.add_class(wrap, "wrap");
	let target = doc.create(Tag::Span);
	doc.add_class(target, "target");
	doc.append(wrap, target);
	doc.append(list, wrap);
	assert_matches_full(&mut doc, &rows, "subtree with grouped descendant inserted");
	doc.remove(wrap);
	assert_matches_full(&mut doc, &rows, "subtree removed");

	// `span > 1` (`:has(+ .mid ~ .end)`): inserting or removing any sibling
	// between an anchor and `.mid` shifts the `+` step, so `far_span_shift`
	// must conservatively keep incremental restyle identical to a full restyle.
	let mut shift_doc =
		doc_with(".row{margin-right:1px} .row:has(+ .mid ~ .end){margin-right:11px}");
	let shift_body = shift_doc.body();
	let shift_list = el(&mut shift_doc, shift_body, Tag::Div, "");
	let shift_rows: Vec<NodeId> = (0..6)
		.map(|_| el(&mut shift_doc, shift_list, Tag::Div, "row"))
		.collect();
	restyle(&mut shift_doc);

	let end = el(&mut shift_doc, shift_list, Tag::Div, "end");
	assert_matches_full(&mut shift_doc, &shift_rows, "end inserted without mid");
	let mid = shift_doc.create(Tag::Div);
	shift_doc.add_class(mid, "mid");
	shift_doc.insert_before(shift_list, mid, Some(shift_rows[3]));
	assert_matches_full(&mut shift_doc, &shift_rows, "mid inserted before row 3");
	// Inserting an unrelated sibling between row 2 and `.mid` breaks `+ .mid`.
	let spacer = shift_doc.create(Tag::Div);
	shift_doc.add_class(spacer, "plain");
	shift_doc.insert_before(shift_list, spacer, Some(mid));
	assert_matches_full(&mut shift_doc, &shift_rows, "unrelated sibling breaks + .mid");
	shift_doc.remove(spacer);
	assert_matches_full(&mut shift_doc, &shift_rows, "unrelated sibling removed restores + .mid");
	shift_doc.remove(mid);
	shift_doc.remove(end);
	assert_matches_full(&mut shift_doc, &shift_rows, "mid and end removed");
}

/// The rows of a list mounted at once do not each search the rows before them
/// for `:has(~ …)` anchors, whether the list fills off the document or in it.
#[test]
fn rows_mounted_together_search_earlier_has_anchors_once() {
	const ROWS: usize = 400;
	for in_place in [true, false] {
		let mut doc = doc_with(".row:has(~ .slot .leaf){margin-left:3px}");
		let body = doc.body();
		let list = doc.create(Tag::Div);
		if in_place {
			doc.append(body, list);
			restyle(&mut doc);
		}
		super::matching::HAS_SIBLINGS_TESTED.set(0);
		let rows: Vec<NodeId> = (0..ROWS)
			.map(|_| {
				let row = doc.create(Tag::Div);
				doc.append(list, row);
				doc.add_class(row, "row");
				doc.add_class(row, "slot");
				el(&mut doc, row, Tag::Span, "leaf");
				row
			})
			.collect();
		if !in_place {
			doc.append(body, list);
		}
		restyle(&mut doc);
		let tested = super::matching::HAS_SIBLINGS_TESTED.get();
		assert!(tested <= 8 * ROWS, "in place {in_place}: {ROWS} rows tested {tested} siblings");
		let margin = |row: NodeId| px(&doc.nodes[row].style.computed, Property::MarginLeft);
		assert_eq!(margin(rows[0]), 3.0);
		assert_eq!(margin(rows[ROWS - 1]), 0.0, "nothing after the last row");
	}
}

/// Trees that come in side by side between styled siblings still reach every
/// anchor any one of them flips: beside them, around them, and through a
/// context compound.
#[test]
fn trees_mounted_side_by_side_flip_the_styled_anchors_around_them() {
	let css = ".row:has(~ * .far){margin-left:3px}
		.row:has(+ * .near){margin-top:3px}
		.list:has(.inner){margin-right:3px}
		.row:has(:is(.ctx ~ * .y)){margin-bottom:3px}";
	// What the second of three new rows between the styled ones holds or is.
	for (row, leaf) in [("", "far"), ("", "near"), ("", "inner"), ("ctx", "")] {
		// Filled where they stand, or inside a wrapper off the document.
		for wrapped in [false, true] {
			let mut doc = doc_with(css);
			let body = doc.body();
			let list = el(&mut doc, body, Tag::Div, "list");
			let styled = [(); 4].map(|()| el(&mut doc, list, Tag::Div, "row"));
			for row in styled {
				el(&mut doc, row, Tag::Span, "y");
			}
			restyle(&mut doc);
			for (at, before) in [(1, styled[1]), (3, styled[3])] {
				for i in 0..3 {
					let new = doc.create(Tag::Div);
					if !wrapped {
						doc.insert_before(list, new, Some(before));
					}
					let branch = el(&mut doc, new, Tag::Div, "");
					let end = el(&mut doc, branch, Tag::Span, "");
					// The first of the later run is what `+` sees.
					if i == usize::from(at == 1) {
						if !leaf.is_empty() {
							doc.add_class(end, leaf);
						}
						if !row.is_empty() {
							doc.add_class(new, row);
						}
					}
					if wrapped {
						doc.insert_before(list, new, Some(before));
					}
				}
			}
			let margins = |doc: &mut Document| {
				restyle(doc);
				styled.map(|row| {
					let list = &doc.nodes[list].style.computed;
					let row = &doc.nodes[row].style.computed;
					[
						px(row, Property::MarginLeft),
						px(row, Property::MarginTop),
						px(row, Property::MarginBottom),
						px(list, Property::MarginRight),
					]
				})
			};
			let changed = margins(&mut doc);
			assert_ne!(changed, [[0.0; 4]; 4], "row `{row}` leaf `{leaf}` flips an anchor");
			doc.styles.full = true;
			let full = margins(&mut doc);
			assert_eq!(changed, full, "row `{row}` leaf `{leaf}` wrapped {wrapped}");
		}
	}
}

/// Removing large checklist sections must not invalidate earlier rows for
/// selectors that can only see the sections themselves, not their contents.
#[test]
fn sibling_has_ignores_removed_checklist_contents() {
	let mut doc = doc_with(
		".row:has(~ [data-role='slider']) { margin-left: 7px }
		 .hover-row:has(~ :hover) { margin-top: 5px }",
	);
	let body = doc.body();
	let list = el(&mut doc, body, Tag::Div, "");
	let rows: Vec<_> = (0..96)
		.map(|i| el(&mut doc, list, Tag::Div, if i % 2 == 0 { "row" } else { "hover-row" }))
		.collect();
	el(&mut doc, list, Tag::Div, "");
	let checklist = el(&mut doc, list, Tag::Div, "checklist");
	let item = el(&mut doc, checklist, Tag::Div, "item");
	doc.set_attr(item, "data-role", "slider");
	doc.node_mut(item)
		.element_state
		.set(ElementState::HOVER, true);
	for _ in 0..72 {
		el(&mut doc, checklist, Tag::Div, "item");
	}
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, rows[0]), Property::MarginLeft), 0.0);
	assert_eq!(px(&style(&mut doc, rows[1]), Property::MarginTop), 0.0);

	doc.detach(checklist);
	let dirty = rows
		.iter()
		.filter(|&&row| doc.node(row).dirty.contains(Dirty::STYLE))
		.count();
	assert_eq!(dirty, 0, "removing the checklist invalidated unrelated earlier rows");

	doc.set_attr(checklist, "data-role", "slider");
	doc.node_mut(checklist)
		.element_state
		.set(ElementState::HOVER, true);
	doc.append(list, checklist);
	assert_eq!(px(&style(&mut doc, rows[0]), Property::MarginLeft), 7.0);
	assert_eq!(px(&style(&mut doc, rows[1]), Property::MarginTop), 5.0);
	doc.remove(checklist);
	assert_eq!(px(&style(&mut doc, rows[0]), Property::MarginLeft), 0.0);
	assert_eq!(px(&style(&mut doc, rows[1]), Property::MarginTop), 0.0);
}

/// Separate sheets carrying the same `@scope (roots) to (limits)` share their
/// bounded scope cache key without colliding with other limits on the same
/// root.
#[test]
fn bounded_scope_cache_shares_identical_limits_across_sheets() {
	let mut doc = Document::new();
	doc.add_sheet("a.css", "@scope (.chat) to (.nested) { .line { margin-left: 4px } }");
	doc.add_sheet("b.css", "@scope (.chat) to (.nested) { .line { margin-top: 6px } }");
	doc.add_sheet("c.css", "@scope (.chat) to (.other) { .line { margin-right: 8px } }");
	let body = doc.body();
	let chat = el(&mut doc, body, Tag::Div, "chat");
	let a = el(&mut doc, chat, Tag::Div, "line");
	let nested = el(&mut doc, chat, Tag::Div, "nested");
	let b = el(&mut doc, nested, Tag::Div, "line");
	let other = el(&mut doc, chat, Tag::Div, "other");
	let c = el(&mut doc, other, Tag::Div, "line");
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, a), Property::MarginLeft), 4.0);
	assert_eq!(px(&style(&mut doc, a), Property::MarginTop), 6.0);
	assert_eq!(px(&style(&mut doc, a), Property::MarginRight), 8.0);
	assert_eq!(px(&style(&mut doc, b), Property::MarginLeft), 0.0);
	assert_eq!(px(&style(&mut doc, b), Property::MarginTop), 0.0);
	assert_eq!(px(&style(&mut doc, b), Property::MarginRight), 8.0);
	assert_eq!(px(&style(&mut doc, c), Property::MarginLeft), 4.0);
	assert_eq!(px(&style(&mut doc, c), Property::MarginTop), 6.0);
	assert_eq!(px(&style(&mut doc, c), Property::MarginRight), 0.0);
}

/// Nested content entering a long list must not resolve every surrounding
/// scope just to discover that it isn't the root or a direct child.
#[test]
fn scope_only_rules_skip_deep_descendants() {
	let mut doc = Document::new();
	for i in 0..32 {
		let css = format!(
			"@scope (.region, .extra{i}) {{
				:scope {{ margin-left: 4px }}
				:scope > * {{ margin-top: 6px }}
			}}"
		);
		assert!(doc.add_sheet(&format!("{i}.css"), &css).is_empty());
	}
	let body = doc.body();
	let region = el(&mut doc, body, Tag::Div, "region");
	let list = el(&mut doc, region, Tag::Div, "");
	let rows: Vec<_> = (0..100).map(|_| el(&mut doc, list, Tag::Div, "")).collect();
	let visits = || super::conditions::SCOPE_VISITS.with(std::cell::Cell::take);
	visits();
	restyle(&mut doc);
	let examined = visits();
	assert!(examined < 5 * rows.len(), "examined {examined} elements");
	assert_eq!(px(&style(&mut doc, region), Property::MarginLeft), 4.0);
	assert_eq!(px(&style(&mut doc, list), Property::MarginTop), 6.0);
	assert_eq!(px(&style(&mut doc, rows[0]), Property::MarginTop), 0.0);
	doc.add_class(rows[0], "extra31");
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, rows[0]), Property::MarginLeft), 4.0);
}

#[test]
fn nested_scope_uses_the_inner_roots_including_unkeyed_alternatives() {
	let mut doc = doc_with(
		"@scope (.outer) {
			@scope (.other, .inner.active) { :scope { margin-left: 8px } }
			@scope (.other, :first-child) { :scope > * { margin-top: 6px } }
		}",
	);
	let body = doc.body();
	let outer = el(&mut doc, body, Tag::Div, "outer");
	let inner = el(&mut doc, outer, Tag::Div, "inner");
	el(&mut doc, inner, Tag::Div, "");
	let child = el(&mut doc, inner, Tag::Div, "");
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, inner), Property::MarginLeft), 0.0);
	assert_eq!(px(&style(&mut doc, child), Property::MarginTop), 6.0);
	doc.add_class(inner, "active");
	restyle(&mut doc);
	assert_eq!(px(&style(&mut doc, inner), Property::MarginLeft), 8.0);
}

/// The `::before` children a walk generates or restyles mark the document
/// mid-walk. Scope resolution must still reuse the ancestors' memoized scope
/// state, not send every later element up all its ancestors (elements ×
/// depth): a first walk and a class flip re-matching every line both stay
/// linear in the elements.
#[test]
fn scope_resolution_stays_linear_while_the_walk_generates_children() {
	const DEPTH: usize = 64;
	const LINES: usize = 256;
	let visits = || super::conditions::SCOPE_VISITS.with(std::cell::Cell::take);
	let mut doc = doc_with(
		"@scope (.region) {
			.line { margin-left: 4px }
			.line::before { content: 'a' }
			.dark .line::before { content: 'b' }
		}",
	);
	let body = doc.body();
	let region = el(&mut doc, body, Tag::Div, "region");
	let outer = el(&mut doc, region, Tag::Div, "");
	let mut parent = outer;
	for _ in 1..DEPTH {
		parent = el(&mut doc, parent, Tag::Div, "");
	}
	let lines: Vec<NodeId> = (0..LINES)
		.map(|_| el(&mut doc, parent, Tag::Div, "line"))
		.collect();
	// The root, body, region, the nested divs and the lines.
	let elements = 3 + DEPTH + LINES;
	let last = lines[LINES - 1];

	visits();
	restyle(&mut doc);
	let first = visits();
	assert!(first <= 4 * elements, "the first walk examined {first} for {elements} elements");
	assert_eq!(px(&doc.node(last).style.computed, Property::MarginLeft), 4.0);
	let before = generated(&doc, last, PseudoElement::Before).expect("::before");
	assert_eq!(first_text(&doc, before).as_deref(), Some("a"));

	doc.add_class(outer, "dark");
	visits();
	restyle(&mut doc);
	let flip = visits();
	assert!(flip <= 4 * elements, "the class flip examined {flip} for {elements} elements");
	assert_eq!(px(&doc.node(last).style.computed, Property::MarginLeft), 4.0);
	let before = generated(&doc, last, PseudoElement::Before).expect("::before");
	assert_eq!(first_text(&doc, before).as_deref(), Some("b"));
}

/// `Document::aria_modals` tracks `aria-modal="true"` incrementally and agrees
/// with `query_all("[aria-modal=\"true\"]")` across mutations and detachments.
#[test]
fn aria_modals_index_matches_query_all_across_mutations() {
	let mut doc = Document::new();
	let body = doc.body();
	let a = el(&mut doc, body, Tag::Div, "");
	let b = el(&mut doc, body, Tag::Div, "");
	let c = el(&mut doc, a, Tag::Div, "");
	let check = |doc: &Document, label: &str| {
		let expected = doc.query_all("[aria-modal=\"true\"]").unwrap();
		assert_eq!(doc.aria_modals(), expected, "aria_modals mismatch: {label}");
	};
	check(&doc, "initial");
	doc.set_attr(b, "aria-modal", "true");
	doc.set_attr(c, "aria-modal", "true");
	check(&doc, "two modals in document order");
	doc.set_attr(b, "aria-modal", "false");
	check(&doc, "false removes from index");
	let detached = doc.create(Tag::Div);
	doc.set_attr(detached, "aria-modal", "true");
	check(&doc, "detached modal excluded");
	doc.append(body, detached);
	check(&doc, "attached modal included");
	doc.remove_attr(c, "aria-modal");
	check(&doc, "remove_attr removes from index");
	doc.remove(detached);
	check(&doc, "removed node dropped from index");
}

/// What the element index finds below a change is what a full restyle finds,
/// through random class, attribute, tree and visibility changes, some of them
/// made while a deferred boundary hides the elements.
#[test]
fn indexed_ancestor_changes_match_a_full_restyle() {
	const CSS: &str = ".on .a{margin-left:1px}.on [data-role^='x.']{margin-top:2px}
		.on .b>*{margin-right:3px}.on .a .c{margin-bottom:4px}.on>:not(.a){padding-right:5px}
		[data-role='y'] .c{padding-left:6px}.on :is(.b,[data-role='x.1']){padding-top:7px}
		.off{display:none}";
	const NODES: usize = 120;
	let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
	let mut below = |n: usize| {
		seed ^= seed << 13;
		seed ^= seed >> 7;
		seed ^= seed << 17;
		usize::try_from(seed % n as u64).expect("below a usize")
	};
	// The same changes to both, the second restyled in full every time.
	let mut docs = [doc_with(CSS), doc_with(CSS)];
	let mut nodes: [Vec<NodeId>; 2] = docs.each_ref().map(|doc| vec![doc.body()]);
	for i in 1..NODES {
		let parent = below(i);
		let class = ["a", "b", "c", ""][below(4)];
		for (doc, nodes) in docs.iter_mut().zip(&mut nodes) {
			let node = el(doc, nodes[parent], Tag::Div, class);
			nodes.push(node);
		}
	}
	for &node in nodes[0].iter().step_by(7).skip(1) {
		docs[0].set_retention(node, DEFERRED);
	}
	for step in 0..600 {
		for _ in 0..=below(3) {
			let (at, kind, value) = (1 + below(NODES - 1), below(8), below(5));
			// Never below itself: a node's parent always comes before it.
			let parent = below(at);
			for (doc, nodes) in docs.iter_mut().zip(&nodes) {
				let node = nodes[at];
				match kind {
					0..5 => doc.toggle_class(
						node,
						["on", "a", "b", "c", "off"][value],
						!doc.has_class(node, ["on", "a", "b", "c", "off"][value]),
					),
					5 if value == 4 => doc.remove_attr(node, "data-role"),
					5 | 6 => doc.set_attr(node, "data-role", ["x.1", "x.2", "y", "z", "x."][value]),
					_ => doc.append(nodes[parent], node),
				}
			}
		}
		docs[1].styles.full = true;
		docs.iter_mut().for_each(restyle);
		for (&a, &b) in nodes[0].iter().zip(&nodes[1]) {
			if docs[1]
				.inclusive_ancestors(b)
				.any(|n| docs[1].has_class(n, "off"))
			{
				continue;
			}
			let [found, full] = [(&docs[0], a), (&docs[1], b)].map(|(doc, node)| {
				let style = &doc.node(node).style.computed;
				[
					Property::MarginLeft,
					Property::MarginTop,
					Property::MarginRight,
					Property::MarginBottom,
					Property::PaddingRight,
					Property::PaddingLeft,
					Property::PaddingTop,
				]
				.map(|p| px(style, p))
			});
			assert_eq!(found, full, "step {step}, {a:?}");
		}
	}
}

/// A class toggled on a pane restyles the few elements its rules name, not
/// the ones beside them or in another pane, however many share a class.
#[test]
fn an_ancestor_change_restyles_only_what_its_rules_name() {
	let mut doc = doc_with(
		".pane.on [data-role='line']{margin-left:1px}.pane.on .git .icon{margin-top:2px}
		 .pane.on .card>*{margin-right:3px}",
	);
	let body = doc.body();
	let mut panes = [body; 2].map(|body| {
		let pane = el(&mut doc, body, Tag::Div, "pane");
		for _ in 0..60 {
			let row = el(&mut doc, pane, Tag::Div, "row");
			el(&mut doc, row, Tag::Span, "icon");
		}
		let line = el(&mut doc, pane, Tag::Div, "");
		doc.set_attr(line, "data-role", "line");
		let git = el(&mut doc, pane, Tag::Div, "git");
		let icon = el(&mut doc, git, Tag::Span, "icon");
		let card = el(&mut doc, pane, Tag::Div, "card");
		let child = el(&mut doc, card, Tag::Div, "");
		[pane, line, icon, child]
	});
	let named = panes[0];
	let restyled = restyled_by(&mut doc, |doc| doc.add_class(named[0], "on"));
	assert_eq!(restyled, named);
	panes.reverse();
	let restyled = restyled_by(&mut doc, |doc| {
		doc.remove_class(named[0], "on");
		doc.add_class(panes[0][0], "on");
	});
	assert_eq!(restyled, [named, panes[0]].concat());
}

/// Replacing or removing a program-scoped sheet (`Binding::Program`) only
/// restyles descendants of `[data-scope="<scope>"]`, never sibling panes, and
/// re-installing an identical clean sheet is a complete no-op.
#[test]
fn replace_scoped_sheet_restyles_only_its_scope_subtree() {
	let mut doc = Document::new();
	let body = doc.body();
	let build_pane = |doc: &mut Document, scope: &'static str| {
		let host = el(doc, body, Tag::Div, "pane");
		doc.set_attr(host, "data-scope", scope);
		let mut rows = Vec::new();
		for _ in 0..40 {
			let row = el(doc, host, Tag::Div, "row");
			el(doc, row, Tag::Span, "lbl");
			rows.push(row);
		}
		(host, rows)
	};
	let (s1, s1_rows) = build_pane(&mut doc, "s1");
	let (s2, s2_rows) = build_pane(&mut doc, "s2");
	let outside = el(&mut doc, body, Tag::Div, "row");
	restyle(&mut doc);

	let in_s2_or_outside = |nodes: &[NodeId]| {
		nodes
			.iter()
			.any(|&n| n == s2 || n == outside || s2_rows.contains(&n))
	};

	// First install: restyles only s1's subtree.
	let r1 = restyled_by(&mut doc, |d| {
		assert!(
			d.replace_scoped_sheet("prog.css", ".row { margin-left: 4px; }", "s1")
				.is_empty()
		);
	});
	assert!(!r1.is_empty());
	assert!(!in_s2_or_outside(&r1), "sibling scope and outside must stay untouched");
	assert_eq!(px(&doc.nodes[s1_rows[0]].style.computed, Property::MarginLeft), 4.0);
	assert_eq!(px(&doc.nodes[s2_rows[0]].style.computed, Property::MarginLeft), 0.0);
	assert_eq!(px(&doc.nodes[outside].style.computed, Property::MarginLeft), 0.0);

	// Identical clean re-install: complete no-op.
	let r_noop = restyled_by(&mut doc, |d| {
		assert!(
			d.replace_scoped_sheet("prog.css", ".row { margin-left: 4px; }", "s1")
				.is_empty()
		);
	});
	assert!(r_noop.is_empty(), "identical clean scoped sheet must not restyle");

	// Changed source: restyles only s1's subtree and resolves pending path
	// reads.
	assert!(
		doc.replace_scoped_sheet("prog.css", ".row { margin-left: 9px; }", "s1")
			.is_empty()
	);
	doc.resolve_pending_styles(s1_rows[0]);
	assert_eq!(px(&doc.nodes[s1_rows[0]].style.computed, Property::MarginLeft), 9.0);
	let r2 = restyled_by(&mut doc, |_| {});
	assert!(!in_s2_or_outside(&r2));
	assert_eq!(px(&doc.nodes[s1_rows[39]].style.computed, Property::MarginLeft), 9.0);
	assert_eq!(px(&doc.nodes[s2_rows[0]].style.computed, Property::MarginLeft), 0.0);

	// Removal: restyles only s1's subtree and clears its scoped declarations.
	let r3 = restyled_by(&mut doc, |d| {
		assert_eq!(d.remove_sheet("prog.css"), 1);
	});
	assert!(!r3.is_empty());
	assert!(!in_s2_or_outside(&r3));
	assert_eq!(px(&doc.nodes[s1_rows[0]].style.computed, Property::MarginLeft), 0.0);
	let _ = s1;
}

/// Toggling unrelated classes (`scrolled`, `far`, `live`, `caret-idle`) on
/// `.tv` during `grid_update` must not rematch the `.tv` pane's entire
/// descendant subtree, even when another rule has a `:has(:is(.tv:not(.covered)
/// > ...))` context compound; toggling `.covered` itself must still flip the
/// `:has()`.
#[test]
fn has_context_ignores_unrelated_class_toggles_on_tv() {
	let mut doc = doc_with(
		".nbo.scrolled { opacity: 0.5 }
		 .tv .tv-back.scrolled { display: inline-flex }
		 .tv .tv-back.far { opacity: 1 }
		 .tv.live .tv-back { margin-left: 2px }
		 .tv.caret-idle .sf-caret { opacity: 0.8 }
		 .tn-pane:has(:is(.tv:not(.covered) > .tv-dock, .tv.covered > .tv-cover) > .sf-dock .sf-place) > \
		 .tn-head .tn-cwd { display: none }",
	);
	let body = doc.body();
	let pane = el(&mut doc, body, Tag::Div, "tn-pane");
	let head = el(&mut doc, pane, Tag::Div, "tn-head");
	let cwd = el(&mut doc, head, Tag::Span, "tn-cwd");
	let tn_body = el(&mut doc, pane, Tag::Div, "tn-body");
	let tv = el(&mut doc, tn_body, Tag::Div, "tv");
	let grid = el(&mut doc, tv, Tag::Div, "tv-grid");
	let blocks = el(&mut doc, grid, Tag::Div, "tv-blocks");
	for _ in 0..100 {
		let row = el(&mut doc, blocks, Tag::Div, "sf-row");
		el(&mut doc, row, Tag::Span, "sf-text");
	}
	let pill = el(&mut doc, tv, Tag::Button, "tv-back");
	let dock = el(&mut doc, tv, Tag::Div, "tv-dock");
	let sf_dock = el(&mut doc, dock, Tag::Div, "sf-dock");
	el(&mut doc, sf_dock, Tag::Div, "sf-place");
	let _cover = el(&mut doc, tv, Tag::Div, "tv-cover");
	restyle(&mut doc);

	assert_eq!(doc.nodes[cwd].style.computed.keyword(Property::Display), Some(Keyword::None));

	for class in ["scrolled", "far", "live", "caret-idle"] {
		let on = restyled_by(&mut doc, |d| {
			d.toggle_class(tv, class, true);
			if matches!(class, "scrolled" | "far") {
				d.toggle_class(pill, class, true);
			}
		});
		assert!(
			on.len() <= 5,
			"toggling +{class} on .tv restyled {} nodes instead of O(affected controls)",
			on.len()
		);
		let off = restyled_by(&mut doc, |d| {
			d.toggle_class(tv, class, false);
			if matches!(class, "scrolled" | "far") {
				d.toggle_class(pill, class, false);
			}
		});
		assert!(
			off.len() <= 5,
			"toggling -{class} on .tv restyled {} nodes instead of O(affected controls)",
			off.len()
		);
	}

	// Toggling `.covered` (which the context compound tests) MUST still flip
	// `.tn-cwd`!
	doc.toggle_class(tv, "covered", true);
	restyle(&mut doc);
	assert_ne!(doc.nodes[cwd].style.computed.keyword(Property::Display), Some(Keyword::None));
	doc.toggle_class(tv, "covered", false);
	restyle(&mut doc);
	assert_eq!(doc.nodes[cwd].style.computed.keyword(Property::Display), Some(Keyword::None));
}

/// Comma-separated `:has()` (as in `stage.css`) matches identically to the
/// nested `:is()` form when `.covered` flips, and only restyles the affected
/// pane/header controls rather than the pane's whole chat subtree.
#[test]
fn comma_separated_pane_has_does_not_rematch_chat_subtree() {
	let mut doc = doc_with(
		".tn-pane:has(
			.tv:not(.covered) > .tv-dock > .sf-dock:not(.sf-folded, .sf-hidden) .sf-place:not(.sf-cut),
			.tv.covered > .tv-cover > .sf-dock:not(.sf-folded, .sf-hidden) .sf-place:not(.sf-cut)
		) > .tn-head .tn-cwd { display: none }",
	);
	let body = doc.body();
	let pane = el(&mut doc, body, Tag::Div, "tn-pane");
	let head = el(&mut doc, pane, Tag::Div, "tn-head");
	let cwd = el(&mut doc, head, Tag::Span, "tn-cwd");
	let tn_body = el(&mut doc, pane, Tag::Div, "tn-body");
	let tv = el(&mut doc, tn_body, Tag::Div, "tv");
	let blocks = el(&mut doc, tv, Tag::Div, "tv-blocks");
	for _ in 0..80 {
		let row = el(&mut doc, blocks, Tag::Div, "sf-row");
		el(&mut doc, row, Tag::Span, "sf-text");
	}
	let dock = el(&mut doc, tv, Tag::Div, "tv-dock");
	let sf_dock = el(&mut doc, dock, Tag::Div, "sf-dock");
	el(&mut doc, sf_dock, Tag::Div, "sf-place");
	let cover = el(&mut doc, tv, Tag::Div, "tv-cover");
	restyle(&mut doc);
	assert_eq!(doc.nodes[cwd].style.computed.keyword(Property::Display), Some(Keyword::None));

	let covered_on = restyled_by(&mut doc, |d| d.toggle_class(tv, "covered", true));
	assert!(covered_on.len() <= 5, "flipping covered restyled {} nodes", covered_on.len());
	assert_ne!(doc.nodes[cwd].style.computed.keyword(Property::Display), Some(Keyword::None));

	let cover_dock = el(&mut doc, cover, Tag::Div, "sf-dock");
	el(&mut doc, cover_dock, Tag::Div, "sf-place");
	restyle(&mut doc);
	assert_eq!(doc.nodes[cwd].style.computed.keyword(Property::Display), Some(Keyword::None));
}

/// Pruned `:has()` matching (subtree class bits + leading `>` narrowing +
/// deep fallback past 16 levels + sibling `~`/`+` chains) stays exact.
#[test]
fn pruned_has_matches_deep_and_sibling_selectors() {
	let mut doc = doc_with(
		".root:has(> .a > .b .deep-hit) { margin-left: 3px }
		 .sib-anchor:has(+ .mid > .sib-hit) { margin-top: 5px }
		 .sib-anchor:has(~ .later .far-hit) { margin-right: 7px }",
	);
	let body = doc.body();
	let root = el(&mut doc, body, Tag::Div, "root");
	let a = el(&mut doc, root, Tag::Div, "a");
	let b = el(&mut doc, a, Tag::Div, "b");
	// Nest 20 levels deep to exercise search_has_deep.
	let mut cur = b;
	for _ in 0..20 {
		cur = el(&mut doc, cur, Tag::Div, "wrap");
	}
	let leaf = el(&mut doc, cur, Tag::Span, "leaf");

	let anchor = el(&mut doc, body, Tag::Div, "sib-anchor");
	let mid = el(&mut doc, body, Tag::Div, "mid");
	let mid_child = el(&mut doc, mid, Tag::Span, "x");
	let later = el(&mut doc, body, Tag::Div, "later");
	let later_child = el(&mut doc, later, Tag::Span, "y");
	restyle(&mut doc);

	assert_eq!(px(&doc.nodes[root].style.computed, Property::MarginLeft), 0.0);
	assert_eq!(px(&doc.nodes[anchor].style.computed, Property::MarginTop), 0.0);
	assert_eq!(px(&doc.nodes[anchor].style.computed, Property::MarginRight), 0.0);

	doc.add_class(leaf, "deep-hit");
	doc.add_class(mid_child, "sib-hit");
	doc.add_class(later_child, "far-hit");
	restyle(&mut doc);
	assert_eq!(px(&doc.nodes[root].style.computed, Property::MarginLeft), 3.0);
	assert_eq!(px(&doc.nodes[anchor].style.computed, Property::MarginTop), 5.0);
	assert_eq!(px(&doc.nodes[anchor].style.computed, Property::MarginRight), 7.0);

	doc.remove_class(leaf, "deep-hit");
	doc.remove_class(mid_child, "sib-hit");
	doc.remove_class(later_child, "far-hit");
	restyle(&mut doc);
	assert_eq!(px(&doc.nodes[root].style.computed, Property::MarginLeft), 0.0);
	assert_eq!(px(&doc.nodes[anchor].style.computed, Property::MarginTop), 0.0);
	assert_eq!(px(&doc.nodes[anchor].style.computed, Property::MarginRight), 0.0);
}

/// Scoped buckets partition unscoped and per-ScopeMask rules cleanly across
/// matching and sheet removal.
#[test]
fn scoped_bucket_partition_matches_and_removes_cleanly() {
	let mut doc = Document::new();
	doc.add_sheet("base.css", ".item { margin-left: 1px }");
	doc.add_sheet(
		"scopes.css",
		"@scope (.sa) { :scope * { margin-top: 2px } :scope .item { margin-left: 4px } }
		 @scope (.sb) { :scope * { margin-top: 6px } }",
	);
	let body = doc.body();
	let plain = el(&mut doc, body, Tag::Div, "item");
	let sa = el(&mut doc, body, Tag::Div, "sa");
	let sa_item = el(&mut doc, sa, Tag::Div, "item");
	let sb = el(&mut doc, body, Tag::Div, "sb");
	let sb_item = el(&mut doc, sb, Tag::Div, "item");
	restyle(&mut doc);

	assert_eq!(px(&doc.nodes[plain].style.computed, Property::MarginLeft), 1.0);
	assert_eq!(px(&doc.nodes[plain].style.computed, Property::MarginTop), 0.0);
	assert_eq!(px(&doc.nodes[sa_item].style.computed, Property::MarginLeft), 4.0);
	assert_eq!(px(&doc.nodes[sa_item].style.computed, Property::MarginTop), 2.0);
	assert_eq!(px(&doc.nodes[sb_item].style.computed, Property::MarginLeft), 1.0);
	assert_eq!(px(&doc.nodes[sb_item].style.computed, Property::MarginTop), 6.0);

	assert_eq!(doc.remove_sheet("scopes.css"), 1);
	restyle(&mut doc);
	assert_eq!(px(&doc.nodes[sa_item].style.computed, Property::MarginLeft), 1.0);
	assert_eq!(px(&doc.nodes[sa_item].style.computed, Property::MarginTop), 0.0);
	assert_eq!(px(&doc.nodes[sb_item].style.computed, Property::MarginTop), 0.0);
}

/// Installing and dropping a program's sheets finds the scope's roots without
/// walking the document: a surface may bring many sheets, and all of them
/// come and go at once when its view remounts.
#[test]
fn scoped_sheets_come_and_go_without_walking_the_document() {
	let mut doc = Document::new();
	let (_, inside, outside, other) = scoped_tree(&mut doc);
	restyle(&mut doc);
	let walks = || crate::tree::NODE_WALKS.with(std::cell::Cell::take);
	let names: Vec<String> = (0..20).map(|i| format!("p{i}")).collect();

	walks();
	for (i, name) in names.iter().enumerate() {
		let css = format!(".x{{color:rgb({},0,0)}}", i + 1);
		assert!(doc.replace_scoped_sheet(name, &css, "s1").is_empty());
	}
	assert_eq!(walks(), 0, "installing scoped sheets walked every node");
	assert_eq!([inside, outside, other].map(|n| red(&mut doc, n)), [20, 0, 0]);

	walks();
	for name in &names {
		assert_eq!(doc.remove_sheet(name), 1);
	}
	assert_eq!(walks(), 0, "removing scoped sheets walked every node");
	assert_eq!([inside, outside, other].map(|n| red(&mut doc, n)), [0, 0, 0]);
}

/// A scoped sheet's change reaches the roots carrying its scope at that
/// moment, attached or not, and none that left it.
#[test]
fn a_scoped_sheets_change_follows_its_roots() {
	let mut doc = Document::new();
	let (root, inside, _, other) = scoped_tree(&mut doc);
	let other_root = doc.parent(other).expect("a scope root");
	let sheet = |doc: &mut Document, red: u8, scope: &str| {
		let css = format!(".x{{color:rgb({red},0,0)}}");
		assert!(doc.replace_scoped_sheet("p", &css, scope).is_empty());
	};
	sheet(&mut doc, 1, "s1");
	assert_eq!([inside, other].map(|n| red(&mut doc, n)), [1, 0]);

	// A second root joins the scope, then the first leaves it.
	doc.set_attr(other_root, crate::SCOPE_ATTR, "s1");
	restyle(&mut doc);
	sheet(&mut doc, 2, "s1");
	assert_eq!([inside, other].map(|n| red(&mut doc, n)), [2, 2]);
	doc.remove_attr(root, crate::SCOPE_ATTR);
	restyle(&mut doc);
	let restyled = restyled_by(&mut doc, |doc| sheet(doc, 3, "s1"));
	assert!(!restyled.contains(&inside), "a former root's content restyled");
	assert_eq!([inside, other].map(|n| red(&mut doc, n)), [0, 3]);

	// A root out of the document takes the change once it is back.
	let body = doc.body();
	doc.detach(other_root);
	sheet(&mut doc, 4, "s1");
	restyle(&mut doc);
	doc.append(body, other_root);
	assert_eq!(red(&mut doc, other), 4);

	// Freed roots are forgotten; an empty scope is one like any other.
	doc.remove(other_root);
	doc.set_attr(root, crate::SCOPE_ATTR, "");
	restyle(&mut doc);
	sheet(&mut doc, 5, "");
	assert_eq!(red(&mut doc, inside), 5);
	assert_eq!(doc.remove_sheet("p"), 1);
	assert_eq!(red(&mut doc, inside), 0);
}

/// Restyles a list of `count` rows after a class change on the list and, on
/// the first half of the rows, a class change and a flipped `:has()`, each
/// tested by `rules` rules that select the one `.leaf` in every row.
fn flip_rows(count: usize, rules: usize) {
	use std::fmt::Write as _;
	let mut css = String::new();
	for i in 0..rules {
		write!(
			css,
			".on .leaf:not(.x{i}){{margin-left:{i}px}}
			 .row:has(> .flag) .leaf:not(.y{i}){{margin-top:{i}px}}
			 .row.lit .leaf:not(.y{i}){{margin-right:{i}px}}"
		)
		.unwrap();
	}
	let mut doc = doc_with(&css);
	let body = doc.body();
	let list = el(&mut doc, body, Tag::Div, "");
	let rows: Vec<(NodeId, NodeId)> = (0..count)
		.map(|_| {
			let row = el(&mut doc, list, Tag::Div, "row");
			(row, el(&mut doc, row, Tag::Div, "leaf"))
		})
		.collect();
	restyle(&mut doc);

	// The rows after the first half keep their `:has()` as it is.
	let (flipped, kept) = rows.split_at(count / 2);
	doc.add_class(list, "on");
	for &(row, _) in flipped {
		el(&mut doc, row, Tag::Div, "flag");
		doc.add_class(row, "lit");
	}
	super::matching::SUBJECTS_SEARCHED.set(0);
	super::matching::CARRIERS_TESTED.set(0);
	restyle(&mut doc);

	let last = (rules - 1) as f32;
	let margins = |leaf: NodeId| {
		let style = &doc.nodes[leaf].style.computed;
		[Property::MarginLeft, Property::MarginTop, Property::MarginRight].map(|p| px(style, p))
	};
	for &(_, leaf) in flipped {
		assert_eq!(margins(leaf), [last; 3]);
	}
	for &(_, leaf) in kept {
		assert_eq!(margins(leaf), [last, 0.0, 0.0]);
	}
}

/// Every element whose `:has()` flips activates the selectors below it at a
/// cost of its own: the subjects its ancestors activated are not searched
/// again for each one.
#[test]
fn flipped_has_anchors_do_not_search_their_ancestors_subjects() {
	// More `.leaf`s than an index lookup takes: the walk keeps the subjects.
	const ROWS: usize = 1100;
	const RULES: usize = 40;
	flip_rows(ROWS, RULES);
	let searched = super::matching::SUBJECTS_SEARCHED.get();
	assert!(searched <= ROWS * RULES, "{ROWS} rows searched {searched} active subjects");
}

/// A changed element looks up what its subjects select among the elements
/// below it: the ones the rest of the document holds are not tested again
/// for each changed row.
#[test]
fn changed_rows_do_not_test_the_carriers_in_every_other_row() {
	// Few enough `.leaf`s for an index lookup.
	const ROWS: usize = 1000;
	const RULES: usize = 40;
	flip_rows(ROWS, RULES);
	let tested = super::matching::CARRIERS_TESTED.get();
	// The list's own lookups test every leaf once per rule.
	assert!(tested <= 2 * ROWS * RULES, "{ROWS} rows tested {tested} carriers");
}

/// Every pane's program brings a copy of its sheet: an element is tested
/// against the rules of its own program only, however many others are open.
#[test]
fn scoped_sheets_do_not_test_the_rules_of_other_scopes() {
	const ROWS: usize = 10;
	// More scopes than the index tells apart exactly (128).
	const MANY: usize = 150;
	let view = |doc: &mut Document, v: usize| {
		let scope = format!("s{v}");
		let body = doc.body();
		let region = el(doc, body, Tag::Div, "");
		doc.set_attr(region, SCOPE_ATTR, scope.clone());
		let rows = [(); ROWS].map(|()| el(doc, region, Tag::Div, "row"));
		let mut css = format!(".row {{ margin-left:{v}px }}");
		for i in 0..20 {
			css += &format!(".k{i} .row {{ margin-left:1000px }}");
		}
		assert!(doc.replace_scoped_sheet(&scope, &css, &scope).is_empty());
		(region, rows[0])
	};
	let tested = |doc: &mut Document| {
		doc.styles.invalidate_all();
		let root = doc.root();
		doc.mark_style(root);
		super::sheet::ENTRIES_TESTED.set(0);
		restyle(doc);
		super::sheet::ENTRIES_TESTED.get()
	};
	let margin =
		|doc: &Document, id: NodeId| px(&doc.nodes[id].style.computed, Property::MarginLeft);

	let mut doc = Document::new();
	let mut views = vec![view(&mut doc, 0)];
	let one = tested(&mut doc);
	views.extend((1..MANY).map(|v| view(&mut doc, v)));
	let many = tested(&mut doc);
	// Two scopes may share a bit past 128: at most twice the work for each.
	assert!(many <= 2 * MANY * one, "one view tested {one} entries, {MANY} views {many}");
	for (v, &(_, row)) in views.iter().enumerate() {
		assert_eq!(margin(&doc, row), v as f32);
	}

	// A region that changes its scope takes the other scope's rules, and a
	// scope that takes a removed one's place in the index only its own.
	doc.set_attr(views[1].0, SCOPE_ATTR, "s2");
	assert_eq!(doc.remove_sheet("s3"), 1);
	let (_, late) = view(&mut doc, MANY);
	restyle(&mut doc);
	assert_eq!(margin(&doc, views[1].1), 2.0);
	assert_eq!(margin(&doc, views[3].1), 0.0);
	assert_eq!(margin(&doc, late), MANY as f32);
}

/// A scope that starts at a small changed element re-matches a rule whose
/// other ancestor stands above it.
#[test]
fn a_small_scopes_change_re_matches_rules_that_reach_above_it() {
	let mut doc = doc_with(
		".row{color:rgb(1,0,0)}
		@scope (.on) { .outer .row { color:rgb(5,0,0) } }",
	);
	let body = doc.body();
	let outer = el(&mut doc, body, Tag::Div, "outer");
	let cards = [(); 2].map(|()| el(&mut doc, outer, Tag::Div, "card"));
	let rows = cards.map(|card| el(&mut doc, card, Tag::Div, "row"));
	restyle(&mut doc);
	for (on, want) in [(true, 5), (false, 1)] {
		doc.toggle_class(cards[0], "on", on);
		restyle(&mut doc);
		assert_eq!(red(&mut doc, rows[0]), want, "the scope's row");
		assert_eq!(red(&mut doc, rows[1]), 1, "the other card's row");
	}
}

/// A sheet may bring the first `:has()` after the tree was built: the first
/// change of a sibling that was hovered already ends the match it made.
#[test]
fn a_state_older_than_the_first_has_rule_still_clears_it() {
	let mut doc = doc_with(".row{color:rgb(1,0,0)}");
	let body = doc.body();
	let row = el(&mut doc, body, Tag::Div, "row");
	let hot = el(&mut doc, body, Tag::Div, "");
	el(&mut doc, hot, Tag::Div, "");
	let hover = |doc: &mut Document, on| {
		doc.node_mut(hot).element_state.set(ElementState::HOVER, on);
		doc.mark_style(hot);
	};
	hover(&mut doc, true);
	restyle(&mut doc);
	doc.add_sheet("late.css", ".row:has(~ :hover){color:rgb(2,0,0)}");
	restyle(&mut doc);
	assert_eq!(red(&mut doc, row), 2);
	hover(&mut doc, false);
	restyle(&mut doc);
	assert_eq!(red(&mut doc, row), 1);
}

/// A sheet with a new `:has()` argument starts a new generation of the
/// argument groups. Rows that stood there before it and leave still search
/// the anchors before them only for the arguments they match.
#[test]
fn rows_older_than_a_has_rule_leave_without_searching_every_sibling() {
	const COUNT: usize = 400;
	for moved in [false, true] {
		let mut doc = doc_with(
			".row{color:rgb(1,0,0)}
			.row:has(~ .mark){color:rgb(2,0,0)}",
		);
		let body = doc.body();
		let list = el(&mut doc, body, Tag::Div, "");
		let rows: Vec<NodeId> = (0..COUNT)
			.map(|_| el(&mut doc, list, Tag::Div, "row"))
			.collect();
		let mark = el(&mut doc, list, Tag::Div, "mark late");
		let first = |doc: &mut Document| {
			(red(doc, rows[0]), px(&doc.nodes[rows[0]].style.computed, Property::MarginLeft))
		};
		restyle(&mut doc);
		doc.add_sheet("late.css", ".row:has(~ .late){margin-left:3px}");
		restyle(&mut doc);
		assert_eq!(first(&mut doc), (2, 3.0));

		super::matching::HAS_SIBLINGS_TESTED.set(0);
		for &row in rows[1..].iter().rev() {
			if moved {
				doc.lift(row);
				doc.insert_before(list, row, Some(mark));
			} else {
				doc.remove(row);
			}
		}
		let tested = super::matching::HAS_SIBLINGS_TESTED.get();
		assert!(tested <= 4 * COUNT, "moved: {moved}, {COUNT} rows tested {tested} siblings");

		// The one that does match an argument still ends the match it made.
		doc.remove(mark);
		restyle(&mut doc);
		assert_eq!(first(&mut doc), (1, 0.0), "moved: {moved}");
	}
}

/// `+ *` is tested on every element, so finding the sibling before one must
/// not read the child list again for each: a paragraph of many inline runs
/// restyles in time linear in them.
#[test]
fn finding_the_previous_sibling_does_not_scan_a_long_child_list() {
	const COUNT: usize = 400;
	let mut doc = doc_with(
		".mark + * { margin-left: 3px }
		.i:has(+ .mark) { margin-top: 4px }",
	);
	let body = doc.body();
	let list = el(&mut doc, body, Tag::Div, "");
	let mut items: Vec<NodeId> = (0..COUNT)
		.map(|i| el(&mut doc, list, Tag::Span, if i % 7 == 0 { "i mark" } else { "i" }))
		.collect();
	let scanned = || super::matching::SIBLINGS_SCANNED.with(std::cell::Cell::take);
	let check = |doc: &mut Document, items: &[NodeId]| {
		let marked = |i: usize| items.get(i).is_some_and(|&n| doc.has_class(n, "mark"));
		let want: Vec<_> = (0..items.len())
			.map(|i| {
				let after = i > 0 && marked(i - 1);
				[if after { 3.0 } else { 0.0 }, if marked(i + 1) { 4.0 } else { 0.0 }]
			})
			.collect();
		let got: Vec<_> = items
			.iter()
			.map(|&n| {
				[Property::MarginLeft, Property::MarginTop].map(|p| px(&doc.nodes[n].style.computed, p))
			})
			.collect();
		assert_eq!(got, want);
	};

	scanned();
	restyle(&mut doc);
	let first = scanned();
	assert!(first <= 4 * COUNT, "{COUNT} siblings: compared {first} entries on the first style");
	check(&mut doc, &items);

	doc.styles.invalidate_all();
	doc.mark_style(body);
	restyle(&mut doc);
	let again = scanned();
	assert!(again <= 4 * COUNT, "{COUNT} siblings: compared {again} entries on a full restyle");
	check(&mut doc, &items);

	// Every index an earlier walk saw is off after changes at the front, in
	// the middle and across lists.
	let front = el(&mut doc, body, Tag::Span, "i mark");
	doc.insert_before(list, front, Some(items[0]));
	items.insert(0, front);
	restyle(&mut doc);
	check(&mut doc, &items);
	let gone = items.remove(COUNT / 2);
	doc.remove(gone);
	restyle(&mut doc);
	check(&mut doc, &items);
	let moved = items.remove(8);
	doc.insert_before(list, moved, Some(items[1]));
	items.insert(1, moved);
	restyle(&mut doc);
	check(&mut doc, &items);
	let other = el(&mut doc, body, Tag::Div, "");
	let left = items.remove(3);
	doc.append(other, left);
	restyle(&mut doc);
	check(&mut doc, &items);
	check(&mut doc, &[left]);
}

/// `count` rows with a child each and one live component `row`: a page a
/// component of another type then mounts in.
fn lived_in(doc: &mut Document, count: usize) -> (NodeId, NodeId) {
	const ROW: crate::Sheet = crate::css! { "row.css" => .x { margin-top: 3px } };
	let body = doc.body();
	fillers(doc, body, count);
	let row = el(doc, body, Tag::Div, "");
	let inside = el(doc, row, Tag::Span, "x");
	doc.attach_component_sheets(row, "row", &[ROW]);
	restyle(doc);
	(row, inside)
}

/// A component type's first mount registers its sheets, which select nothing
/// outside its hosts: the page around it keeps its styles without
/// re-matching.
#[test]
fn a_component_types_first_mount_restyles_nothing_around_it() {
	const CHIP: crate::Sheet = crate::css! { "chip.css" =>
		:host { margin-top: 5px }
		.x { margin-top: 7px }
	};
	const SKIN: crate::Sheet = crate::css! { "chip-skin.css" => .x { margin-top: 9px } };
	let mut doc = doc_with(".x:first-child{margin-left:1px} .x:nth-child(9){margin-left:2px}");
	let (row, inside) = lived_in(&mut doc, 50);
	let body = doc.body();
	let mut mounted = None;
	let restyled = restyled_by(&mut doc, |doc| {
		let host = el(doc, body, Tag::Div, "");
		let x = el(doc, host, Tag::Span, "x");
		doc.attach_component_sheets(host, "chip", &[CHIP]);
		mounted = Some((host, x));
	});
	let (host, x) = mounted.expect("mounted");
	let top = |doc: &Document, n: NodeId| px(&doc.nodes[n].style.computed, Property::MarginTop);
	assert_eq!([host, x, inside].map(|n| top(&doc, n)), [5.0, 7.0, 3.0]);
	assert!(
		restyled.iter().all(|&n| n == host || n == x),
		"{} elements outside the component restyled",
		restyled.iter().filter(|&&n| n != host && n != x).count()
	);

	// A skin registered later reaches the hosts that stand, and them alone.
	let detached = el(&mut doc, body, Tag::Div, "");
	let away = el(&mut doc, detached, Tag::Span, "x");
	doc.attach_component_sheets(detached, "chip", &[CHIP]);
	let removed = el(&mut doc, body, Tag::Div, "");
	doc.attach_component_sheets(removed, "chip", &[CHIP]);
	restyle(&mut doc);
	doc.detach(detached);
	doc.remove(removed);
	let restyled = restyled_by(&mut doc, |doc| {
		crate::tree::NODE_WALKS.take();
		assert!(doc.add_component_sheet("chip", &SKIN).is_empty());
		assert_eq!(crate::tree::NODE_WALKS.take(), 0, "finding the hosts walked every node");
	});
	assert_eq!([host, x, inside].map(|n| top(&doc, n)), [5.0, 9.0, 3.0]);
	assert!(!restyled.contains(&inside) && !restyled.contains(&row));
	doc.append(body, detached);
	restyle(&mut doc);
	assert_eq!(top(&doc, away), 9.0, "a host out of the document takes the skin once back");
}

/// Where no sheet counted siblings before, a component's that does still
/// follows changes beside its host: the page has recorded no places yet.
#[test]
fn a_component_sheet_first_to_test_places_follows_its_hosts_siblings() {
	const LAST: crate::Sheet = crate::css! { "last.css" =>
		:host { margin-top: 1px }
		:host(:last-child) { margin-top: 5px }
		:host(:nth-last-child(2)) { margin-top: 7px }
	};
	let mut doc = Document::new();
	doc.remove_sheet("ua.css");
	let body = doc.body();
	let list = el(&mut doc, body, Tag::Div, "");
	let host = el(&mut doc, list, Tag::Div, "");
	restyle(&mut doc);
	doc.attach_component_sheets(host, "last", &[LAST]);
	restyle(&mut doc);
	let top = |doc: &Document| px(&doc.nodes[host].style.computed, Property::MarginTop);
	assert_eq!(top(&doc), 5.0);
	el(&mut doc, list, Tag::Div, "");
	restyle(&mut doc);
	assert_eq!(top(&doc), 7.0);
	el(&mut doc, list, Tag::Div, "");
	restyle(&mut doc);
	assert_eq!(top(&doc), 1.0);
}

/// Layers a component's sheet is the first to declare rank after the ones
/// the document knows, also beside an SVG `<style>` that stays last.
#[test]
fn a_component_sheets_layers_keep_the_pages_order() {
	const LAYERS: crate::Sheet = crate::css! { "layers.css" =>
		@layer b, a, c;
		@layer c { .x { margin-top: 5px } }
		@layer a { .x { margin-top: 7px } }
	};
	let rules = "@layer a, b; @layer b{.x{margin-top:1px}} @layer a{.x{margin-top:2px}}";
	let top = |doc: &Document, n: NodeId| px(&doc.nodes[n].style.computed, Property::MarginTop);
	let page = |doc: &mut Document| {
		let body = doc.body();
		let outside = el(doc, body, Tag::Div, "x");
		let host = el(doc, body, Tag::Div, "");
		let inside = el(doc, host, Tag::Div, "x");
		restyle(doc);
		assert_eq!(top(doc, outside), 1.0);
		doc.attach_component_sheets(host, "layers", &[LAYERS]);
		restyle(doc);
		(outside, inside)
	};
	let mut doc = doc_with(rules);
	let (outside, inside) = page(&mut doc);
	assert_eq!([outside, inside].map(|n| top(&doc, n)), [1.0, 5.0]);

	let mut doc = Document::new();
	let root = doc.root();
	doc.set_svg_sheets([(root, rules.to_owned())]);
	let (outside, _) = page(&mut doc);
	assert_eq!(top(&doc, outside), 2.0, "the component's order of a and b comes first now");
}

/// Installing a sheet in one scope leaves the size queries watched elsewhere
/// in place.
#[test]
fn a_scoped_sheets_change_keeps_other_container_queries_watched() {
	let mut doc = doc_with(
		".pane{container-type:inline-size;width:200px}
		@container (width > 150px) { .leaf { margin-top: 5px } }",
	);
	scoped_tree(&mut doc);
	let body = doc.body();
	let pane = el(&mut doc, body, Tag::Div, "pane");
	let leaf = el(&mut doc, pane, Tag::Div, "leaf");
	doc.flush();
	let top = |doc: &Document| px(&doc.nodes[leaf].style.computed, Property::MarginTop);
	assert_eq!(top(&doc), 5.0);
	assert!(
		doc.replace_scoped_sheet("p", ".x{margin-left:7px}", "s1")
			.is_empty()
	);
	doc.flush();
	doc.set_style(pane, "width:100px");
	doc.flush();
	assert_eq!(top(&doc), 0.0);
}

/// The first scoped sheet to test an element's place, and the first to test a
/// feature of a sibling, follow later changes among their root's children.
#[test]
fn a_scoped_sheet_first_to_test_siblings_follows_its_roots_children() {
	let mut doc = Document::new();
	doc.remove_sheet("ua.css");
	let body = doc.body();
	let root = el(&mut doc, body, Tag::Div, "");
	doc.set_attr(root, crate::SCOPE_ATTR, "s1");
	let first = el(&mut doc, root, Tag::Div, "row");
	let second = el(&mut doc, root, Tag::Div, "row");
	restyle(&mut doc);
	assert!(
		doc.replace_scoped_sheet("last", ".row:last-child{margin-left:4px}", "s1")
			.is_empty()
	);
	restyle(&mut doc);
	let left = |doc: &Document, n: NodeId| px(&doc.nodes[n].style.computed, Property::MarginLeft);
	assert_eq!([first, second].map(|n| left(&doc, n)), [0.0, 4.0]);
	let third = el(&mut doc, root, Tag::Div, "row");
	restyle(&mut doc);
	assert_eq!([first, second, third].map(|n| left(&doc, n)), [0.0, 0.0, 4.0]);
}

/// As above, where other sheets counted siblings all along.
#[test]
fn a_scoped_sheet_first_to_test_a_siblings_class_follows_it() {
	for link in ["+", "~"] {
		let mut doc = doc_with(".p + .q, .p ~ .q { margin-top: 1px }");
		let body = doc.body();
		let root = el(&mut doc, body, Tag::Div, "");
		doc.set_attr(root, crate::SCOPE_ATTR, "s1");
		let first = el(&mut doc, root, Tag::Div, "on");
		let second = el(&mut doc, root, Tag::Div, "row");
		restyle(&mut doc);
		let css = format!(".on {link} .row{{margin-left:4px}}");
		assert!(doc.replace_scoped_sheet("on", &css, "s1").is_empty());
		restyle(&mut doc);
		let left = |doc: &Document| px(&doc.nodes[second].style.computed, Property::MarginLeft);
		assert_eq!(left(&doc), 4.0);
		doc.remove_class(first, "on");
		restyle(&mut doc);
		assert_eq!(left(&doc), 0.0, "{link}");
	}
}

/// A component's sheet may be the first to test a feature an element outside
/// its hosts took on before: losing it still reaches the hosts.
#[test]
fn a_component_sheet_first_to_test_an_ancestor_follows_it() {
	const HOST: crate::Sheet = crate::css! { "late.css" => .late :host { margin-top: 7px } };
	const CLASS: crate::Sheet = crate::css! { "late.css" => .late .x { margin-top: 7px } };
	const ATTR: crate::Sheet = crate::css! { "late.css" => [data-late] .x { margin-top: 7px } };
	const STATE: crate::Sheet = crate::css! { "late.css" => .page:active .x { margin-top: 7px } };
	let set = |doc: &mut Document, page: NodeId, sheet: &crate::Sheet, on: bool| {
		if *sheet.css == *ATTR.css {
			doc.set_attr(page, "data-late", on);
		} else if *sheet.css == *STATE.css {
			doc.node_mut(page)
				.element_state
				.set(ElementState::ACTIVE, on);
			if doc.styles.tests_state(doc.node(page), ElementState::ACTIVE) {
				doc.mark_style(page);
			}
		} else {
			doc.toggle_class(page, "late", on);
		}
	};
	for sheet in [HOST, CLASS, ATTR, STATE] {
		// Whether the host stands when the sheet comes, or mounts with it.
		for stands in [true, false] {
			let mut doc = doc_with("[data-component]{display:block}");
			let body = doc.body();
			let page = el(&mut doc, body, Tag::Div, "page");
			let host = el(&mut doc, page, Tag::Div, "");
			let inside = el(&mut doc, host, Tag::Div, "x");
			let subject = if *sheet.css == *HOST.css {
				host
			} else {
				inside
			};
			if stands {
				doc.set_attr(host, "data-component", "late");
			}
			restyle(&mut doc);
			set(&mut doc, page, &sheet, true);
			restyle(&mut doc);
			doc.attach_component_sheets(host, "late", std::slice::from_ref(&sheet));
			restyle(&mut doc);
			let top = |doc: &Document| px(&doc.nodes[subject].style.computed, Property::MarginTop);
			assert_eq!(top(&doc), 7.0, "{}", sheet.css);
			set(&mut doc, page, &sheet, false);
			restyle(&mut doc);
			assert_eq!(top(&doc), 0.0, "{}, host stood: {stands}", sheet.css);
		}
	}
}

/// As above, for a feature tested on a sibling of an element around the
/// hosts.
#[test]
fn a_component_sheet_first_to_test_an_outer_sibling_follows_it() {
	const AFTER: crate::Sheet = crate::css! { "after.css" => .late + .pane .x { margin-top: 9px } };
	let mut doc = doc_with("[data-component]{display:block} .p + .q{margin-left:1px}");
	let body = doc.body();
	let before = el(&mut doc, body, Tag::Div, "late");
	let pane = el(&mut doc, body, Tag::Div, "pane");
	let host = el(&mut doc, pane, Tag::Div, "");
	let x = el(&mut doc, host, Tag::Div, "x");
	doc.set_attr(host, "data-component", "after");
	restyle(&mut doc);
	doc.attach_component_sheets(host, "after", &[AFTER]);
	restyle(&mut doc);
	let top = |doc: &Document| px(&doc.nodes[x].style.computed, Property::MarginTop);
	assert_eq!(top(&doc), 9.0);
	doc.remove_class(before, "late");
	restyle(&mut doc);
	assert_eq!(top(&doc), 0.0);
}

/// A root that left its scope before the flush loses the scope's rules, also
/// when the sheet's change has the attributes selectors test filed again or
/// drops the last selector that told of them.
#[test]
fn a_scoped_sheets_change_reaches_a_root_that_just_left() {
	let old = ".x{margin-left:7px} .y:has(.z){margin-top:1px}";
	for (sheet, css) in [
		("p", Some("[data-new]{margin-left:9px}")),
		("p", None),
		("q", Some("[data-new]{margin-left:9px}")),
	] {
		for old in [".x{margin-left:7px}", old] {
			let mut doc = Document::new();
			let (root, inside, ..) = scoped_tree(&mut doc);
			assert!(doc.replace_scoped_sheet("p", old, "s1").is_empty());
			assert!(
				doc.replace_scoped_sheet("q", ".w{margin-left:1px}", "s2")
					.is_empty()
			);
			restyle(&mut doc);
			let left = |doc: &Document| px(&doc.nodes[inside].style.computed, Property::MarginLeft);
			assert_eq!(left(&doc), 7.0);
			doc.remove_attr(root, crate::SCOPE_ATTR);
			match css {
				Some(css) => {
					let scope = if sheet == "p" { "s1" } else { "s2" };
					assert!(doc.replace_scoped_sheet(sheet, css, scope).is_empty());
				},
				None => assert_eq!(doc.remove_sheet(sheet), 1),
			}
			restyle(&mut doc);
			assert_eq!(left(&doc), 0.0, "{sheet} became {css:?}, was {old}");
		}
	}
}

/// Every rule, invalidation entry, row and nested anchor testing a `:has()`
/// shares one search of what is below it: a restyle reads each element a
/// bounded number of times, not once per row and anchor around it.
#[test]
fn rows_rules_and_nested_anchors_share_one_has_search() {
	const ROWS: usize = 300;
	const DEPTH: usize = 20;
	let mut doc = doc_with(
		".pane:has([data-run]) .row { margin-left:1px }
		 .pane:has([data-run]) .cell { margin-left:2px }
		 .pane:has([data-run]) .tail { margin-left:3px }",
	);
	let mut at = doc.body();
	for _ in 0..DEPTH {
		at = el(&mut doc, at, Tag::Div, "pane");
	}
	let rows: Vec<(NodeId, NodeId)> = (0..ROWS)
		.map(|_| {
			let row = el(&mut doc, at, Tag::Div, "row");
			(row, el(&mut doc, row, Tag::Span, "cell"))
		})
		.collect();
	let tail = el(&mut doc, at, Tag::Div, "tail");
	let elements = DEPTH + 2 * ROWS + 1;
	let restyled = |doc: &mut Document, on: bool| {
		super::matching::HAS_SEARCHED.set(0);
		restyle(doc);
		let read = super::matching::HAS_SEARCHED.get();
		assert!(read <= 4 * elements, "on {on}: {elements} elements read {read} times");
		let left = |node: NodeId| px(&doc.nodes[node].style.computed, Property::MarginLeft);
		for &(row, cell) in &rows {
			assert_eq!([left(row), left(cell)], if on { [1.0, 2.0] } else { [0.0; 2] });
		}
		assert_eq!(left(tail), if on { 3.0 } else { 0.0 });
	};
	restyled(&mut doc, false);
	doc.set_attr(tail, "data-run", "yes");
	restyled(&mut doc, true);
	doc.remove_attr(tail, "data-run");
	restyled(&mut doc, false);
}

/// The answers a walk shares between anchors are those of each anchor
/// searched by itself, whichever of them it tests first.
#[test]
fn shared_has_answers_agree_with_a_search_of_each_anchor() {
	for selector in [
		".a:has(.x)",
		".a:has(.x) .leaf",
		".a:not(:has(.x)) > .leaf",
		".a:has([data-k]) .leaf",
		".a:has(.a .x) .leaf",
		".a:has(.a > .x) .leaf",
		".a:has(> .a .x) .leaf",
		".a:has(> .x) > .leaf",
		".a:has(.leaf + .x) > .leaf",
		".a:has(~ .a .x) > .leaf",
		".a:has(+ .a > .x) > .leaf",
		".a:has(:is(.b .x)) > .leaf",
		".a:has(.x, .y) > .leaf",
	] {
		let mut doc = doc_with(&format!("{selector} {{ margin-left:1px }}"));
		let body = doc.body();
		let b = el(&mut doc, body, Tag::Div, "b");
		// Three levels of anchors, each with a leaf and then a mark of its own.
		let mut nodes = Vec::new();
		let mut marks = Vec::new();
		let mut level = vec![b];
		for _ in 0..3 {
			let mut next = Vec::new();
			for parent in level {
				for _ in 0..2 {
					let a = el(&mut doc, parent, Tag::Div, "a");
					let leaf = el(&mut doc, a, Tag::Span, "leaf");
					let mark = el(&mut doc, a, Tag::Span, "");
					nodes.extend([a, leaf, mark]);
					marks.push(mark);
					next.push(a);
				}
			}
			level = next;
		}
		// A chain of anchors its one leaf tests from the innermost out.
		let mut inner = b;
		for _ in 0..3 {
			inner = el(&mut doc, inner, Tag::Div, "a");
			nodes.push(inner);
		}
		let leaf = el(&mut doc, inner, Tag::Span, "leaf");
		let mark = el(&mut doc, inner, Tag::Span, "");
		nodes.extend([leaf, mark]);
		marks.push(mark);
		let check = |doc: &mut Document, step: &str| {
			restyle(doc);
			for (i, &node) in nodes.iter().enumerate() {
				let styled = px(&doc.nodes[node].style.computed, Property::MarginLeft) == 1.0;
				assert_eq!(styled, doc.matches(node, selector), "{selector} {step}: node {i}");
			}
		};
		check(&mut doc, "without marks");
		for (i, &mark) in marks.iter().enumerate() {
			doc.add_class(mark, "x");
			doc.set_attr(mark, "data-k", "");
			check(&mut doc, &format!("mark {i} alone"));
			doc.add_class(marks[(i * 5 + 3) % marks.len()], "x");
			doc.styles.invalidate_all();
			check(&mut doc, &format!("mark {i} and another"));
			for &mark in &marks {
				doc.remove_class(mark, "x");
				doc.remove_attr(mark, "data-k");
			}
		}
		check(&mut doc, "marks gone");
	}
}

/// A `:has()` naming `:scope` is answered for each scope root by itself.
#[test]
fn a_has_naming_the_scope_is_searched_for_each_root() {
	let mut doc = doc_with("@scope (.card) { .pane:has(> :scope.on) .leaf { margin-left:1px } }");
	let body = doc.body();
	let pane = el(&mut doc, body, Tag::Div, "pane");
	let leaves = ["card on", "card", "card on"].map(|classes| {
		let card = el(&mut doc, pane, Tag::Div, classes);
		el(&mut doc, card, Tag::Span, "leaf")
	});
	assert_eq!(leaves.map(|leaf| px(&style(&mut doc, leaf), Property::MarginLeft)), [1.0, 0.0, 1.0]);
}

/// What an extension hook changes inside a walk decides the `:has()`s the
/// rest of that walk tests.
#[test]
fn a_hooks_change_inside_a_walk_reaches_later_has_tests() {
	use crate::{ElementExtension, ExtensionDesc, Interest, register_extension};

	struct Marker(Option<NodeId>);
	impl ElementExtension for Marker {
		fn style_changed(
			&mut self,
			doc: &mut Document,
			_node: NodeId,
			_style: &ComputedStyle,
		) -> Interest {
			if let Some(mark) = self.0.take() {
				doc.add_class(mark, "x");
			}
			Interest::Ignore
		}
	}

	let id = register_extension(ExtensionDesc {
		name:       "test-has-marker",
		properties: Vec::new(),
		paints:     None,
		transforms: None,
		prepare:    None,
		finish:     None,
		create:     |_| Box::new(Marker(None)),
	});
	// `.old` keeps the class bits from ruling the argument out before a search.
	let mut doc = doc_with(".a:has(.x:not(.old)) .leaf { margin-left:1px }");
	let body = doc.body();
	let a = el(&mut doc, body, Tag::Div, "a");
	let [first, next] = [(); 2].map(|()| el(&mut doc, a, Tag::Span, "leaf"));
	el(&mut doc, a, Tag::Span, "x old");
	let mark = el(&mut doc, a, Tag::Span, "");
	doc.track_extension(id, first);
	doc.with_extension::<Marker, _>(id, |marker, _| marker.0 = Some(mark));
	restyle(&mut doc);
	assert_eq!(px(&base(&doc, next), Property::MarginLeft), 1.0);
}
